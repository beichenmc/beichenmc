//! `ArmorStand.hurtServer` and its break, kill and drop path
//! (`ArmorStand`), plus the `Health` save key
//! (`LivingEntity`).
//!
//! A survival melee hit only plays the hit sound; a second hit within five
//! ticks breaks the stand and drops its item (`brokenByPlayer`). A creative
//! attacker breaks it with no item. A blast breaks a visible stand without an
//! item, and an invisible one ignores the blast (`ignoreExplosion`). An arrow
//! kills it outright. Fire ignites it, `in_fire` scorches it for 0.15, and
//! `on_fire` takes 4.0 per hit down to half a heart.

use beichen_player::entity::nbt::{entity_to_nbt, get_num};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{entities, health};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_rules::explosion::BlockInteraction;

const N: &str = "StandBot";
const FEET_Y: f64 = 201.0;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, -1.5);
    // `ArmorStand.hurtServer` needs `mayBuild`: survival, not the harness default.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn summon_stand(srv: &mut TestServer, nbt: &str) -> i32 {
    srv.summon("minecraft:armor_stand", 0.5, FEET_Y, 0.5, nbt)
}

fn alive(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_some_and(|e| !e.removed)
}

fn health_of(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::ArmorStand { health, .. }) => *health,
        other => panic!("not an armor stand: {}", other.is_some()),
    }
}

/// Live item entities whose stack is `item`.
fn dropped(srv: &TestServer, item: &str) -> usize {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item == want))
        .count()
}

/// `Projectile` arrow fired by `owner` from `from` (store centre) toward `aim`.
fn fire_arrow(srv: &mut TestServer, owner: i32, from: Vec3, aim: Vec3, speed: f64) -> i32 {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let vel = Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed);
    beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 1,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: Some(owner),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        from,
        vel,
        0.0,
        0.0,
        Some(owner),
    )
}

/// The first hit only plays the hit sound (`ArmorStand`); a second
/// hit within five ticks breaks the stand and drops its item (
/// `brokenByPlayer`). The window is measured in game ticks, so the
/// hits here are direct calls with no tick between them: a client attack goes
/// through a barrier that can advance the clock by more than the window.
#[test]
fn second_hit_within_five_ticks_breaks_the_stand_and_drops_it() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);
    let pid = srv.player(N).eid;
    let before = dropped(&srv, "minecraft:armor_stand");
    let hit = health::mk_simple_source("minecraft:player_attack");

    // The first hit records `lastHit` and plays the hit sound.
    entities::hurt_armor_stand(&mut srv.server, eid, &hit, Some(pid));
    assert!(alive(&srv, eid), "the first hit only plays the hit sound");
    assert_eq!(dropped(&srv, "minecraft:armor_stand"), before, "no drop on the first hit");

    // Same tick: `time - lastHit` is 0, inside the window, so the stand breaks.
    entities::hurt_armor_stand(&mut srv.server, eid, &hit, Some(pid));
    assert!(!alive(&srv, eid), "a second hit within five ticks breaks the stand");
    assert_eq!(
        dropped(&srv, "minecraft:armor_stand"),
        before + 1,
        "the stand item drops (brokenByPlayer)"
    );
}

/// A client attack on a stand plays the hit sound and does nothing else on the
/// first hit (`ArmorStand`), through the attack packet
/// (`ServerboundAttackPacket` → `Player.attack` → `hurtServer`).
#[test]
fn client_first_hit_only_plays_the_hit_sound() {
    let (mut srv, mut c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);
    let before = dropped(&srv, "minecraft:armor_stand");
    c.attack(&mut srv, eid);
    assert!(alive(&srv, eid), "a client hit only plays the hit sound");
    assert_eq!(dropped(&srv, "minecraft:armor_stand"), before, "no drop on the first hit");
}

/// Past the window (`time - lastHit > 5`, `ArmorStand`) a hit only plays
/// the hit sound again and the stand stands.
#[test]
fn hit_after_the_five_tick_window_only_plays_the_sound() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);
    let pid = srv.player(N).eid;
    let hit = health::mk_simple_source("minecraft:player_attack");
    entities::hurt_armor_stand(&mut srv.server, eid, &hit, Some(pid));
    srv.tick_n(6);
    entities::hurt_armor_stand(&mut srv.server, eid, &hit, Some(pid));
    assert!(alive(&srv, eid), "six ticks later the hit is outside the window");
}

/// `source.isCreativePlayer()` breaks the stand at once with no item
/// (`ArmorStand`).
#[test]
fn creative_hit_breaks_the_stand_with_no_item() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);
    let before = dropped(&srv, "minecraft:armor_stand");

    c.attack(&mut srv, eid);
    c.sync(&mut srv, 2);
    assert!(!alive(&srv, eid), "a creative hit breaks the stand at once");
    assert_eq!(dropped(&srv, "minecraft:armor_stand"), before, "creative break drops no stand item");
}

/// A blast breaks a visible stand (`IS_EXPLOSION`, `ArmorStand`)
/// and drops nothing: `brokenByAnything` pops only equipment, and the stand's
/// loot table is empty.
#[test]
fn blast_breaks_a_visible_stand_and_drops_nothing() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);
    let before = dropped(&srv, "minecraft:armor_stand");

    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, FEET_Y + 1.0, 2.5),
        4.0,
        "minecraft:explosion",
        // `Destroy` is block-affecting, so `ignoreExplosion` (`ArmorStand`) does not skip the stand.
        BlockInteraction::Destroy,
    );
    srv.tick_n(2);
    assert!(!alive(&srv, eid), "the blast breaks the stand");
    assert_eq!(dropped(&srv, "minecraft:armor_stand"), before, "a blasted stand drops nothing");
}

/// `ArmorStand.ignoreExplosion`: with block-affecting blasts, an
/// invisible stand is ignored.
#[test]
fn blast_ignores_an_invisible_stand() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{Invisible:1b}");
    srv.tick_n(2);

    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, FEET_Y + 1.0, 2.5),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Destroy,
    );
    srv.tick_n(2);
    assert!(alive(&srv, eid), "an invisible stand ignores the blast");
}

/// An arrow carries `always_kills_armor_stands`: `shouldKill` skips the
/// hit-sound branch, so the stand takes the `else` path:
/// `brokenByPlayer` drops the stand item, then the stand is killed.
#[test]
fn arrow_kills_the_stand_outright() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);
    let owner = srv.eid(N);
    let before = dropped(&srv, "minecraft:armor_stand");
    let centre = srv.server.entity_of(eid).expect("stand").pos;

    fire_arrow(&mut srv, owner, Vec3::new(-6.5, centre.y, centre.z), centre, 3.0);
    srv.tick_n(6);
    assert!(!alive(&srv, eid), "an arrow kills the stand");
    assert_eq!(dropped(&srv, "minecraft:armor_stand"), before + 1, "the arrow kill runs brokenByPlayer");
}

/// `in_fire` ignites an unlit stand for five seconds (`igniteForSeconds(5.0)`,
/// ); a burning stand then takes 0.15 (`causeDamage`).
#[test]
fn fire_ignites_then_scorches_the_stand_by_a_fraction_of_a_heart() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);

    entities::hurt_armor_stand(&mut srv.server, eid, &health::mk_simple_source("minecraft:in_fire"), None);
    let fire = srv.server.entity_of(eid).expect("stand").remaining_fire_ticks;
    assert_eq!(fire, 100, "igniteForSeconds(5.0) is 100 ticks");
    assert!(alive(&srv, eid));

    entities::hurt_armor_stand(&mut srv.server, eid, &health::mk_simple_source("minecraft:in_fire"), None);
    let scorched = health_of(&srv, eid);
    assert!((scorched - 19.85).abs() < 1e-4, "burning stand takes 0.15: {scorched}");
}

/// `on_fire` takes 4.0 per hit while the stand has more than half a heart
/// the hit that leaves it at or under half a heart breaks it
/// (`causeDamage`).
#[test]
fn burning_takes_four_per_hit_until_half_a_heart_breaks_it() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    srv.tick_n(2);
    let burn = health::mk_simple_source("minecraft:on_fire");
    for _ in 0..4 {
        entities::hurt_armor_stand(&mut srv.server, eid, &burn, None);
    }
    assert!(alive(&srv, eid), "four burns leave the stand standing");
    assert!((health_of(&srv, eid) - 4.0).abs() < 1e-6, "20 - 4 * 4 = 4");

    entities::hurt_armor_stand(&mut srv.server, eid, &burn, None);
    assert!(!alive(&srv, eid), "the fifth burn breaks it");
}

/// With `mobGriefing` off, a mob source cannot break a stand.
#[test]
fn mob_source_is_refused_when_mob_griefing_is_off() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule mob_griefing false");
    let eid = summon_stand(&mut srv, "{}");
    let zombie = srv.summon("minecraft:zombie", 3.5, FEET_Y, 0.5, "{}");
    srv.tick_n(2);

    let hit = entities::hurt_armor_stand(
        &mut srv.server,
        eid,
        &health::mk_simple_source("minecraft:mob_attack"),
        Some(zombie),
    );
    assert!(!hit, "a mob hit is refused");
    assert!(alive(&srv, eid), "the stand is untouched");
}

/// `LivingEntity.addAdditionalSaveData` writes `Health` and
/// `readAdditionalSaveData` reads it back, clamped to `[0, 20]`
/// (`LivingEntity`).
#[test]
fn health_round_trips_through_the_save_key() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{Health:7.5f}");
    assert!((health_of(&srv, eid) - 7.5).abs() < 1e-6, "Health is read on load");
    let tag = entity_to_nbt(srv.server.entity_of(eid).expect("stand"));
    assert_eq!(get_num(&tag, "Health"), Some(7.5), "Health is written on save");
}

/// `ArmorStand.brokenByAnything` (`ArmorStand`): the stand's equipment is popped as well as the stand item.
#[test]
fn breaking_the_stand_pops_its_equipment() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{equipment:{head:{id:\"minecraft:iron_helmet\",count:1}}}");
    srv.tick_n(2);
    let hit = health::mk_simple_source("minecraft:player_attack");
    let pid = srv.player(N).eid;
    entities::hurt_armor_stand(&mut srv.server, eid, &hit, Some(pid));
    entities::hurt_armor_stand(&mut srv.server, eid, &hit, Some(pid));
    assert!(!alive(&srv, eid), "the second hit breaks the stand");
    assert_eq!(dropped(&srv, "minecraft:iron_helmet"), 1, "the head piece pops out");
}

/// `LivingEntity.addAdditionalSaveData` / `readAdditionalSaveData` (`LivingEntity`): `equipment` is
/// written under its slot name and read back.
#[test]
fn equipment_round_trips_through_the_save_key() {
    let (mut srv, _c) = boot();
    let eid = summon_stand(&mut srv, "{equipment:{head:{id:\"minecraft:iron_helmet\",count:1}}}");
    let equipment = match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::ArmorStand { equipment, .. }) => equipment.clone(),
        _ => panic!("not an armor stand"),
    };
    assert_eq!(equipment[beichen_player::entity::living::SLOT_HEAD].item.name(), "minecraft:iron_helmet", "read on load");
    let tag = entity_to_nbt(srv.server.entity_of(eid).expect("stand"));
    let head = tag.get_compound("equipment").and_then(|e| e.get_compound("head"));
    assert!(head.is_some(), "the head piece is written under equipment.head");
}

/// `Player.attack` sets `lastHurtMob` after the hit, and only when it landed (`Player`). A survival hit on a
/// stand lands: the first hit plays the sound and `ArmorStand.hurtServer` returns true (`ArmorStand`). The
/// stand is the player's last hurt mob, and it is recorded with the player's tick count.
#[test]
fn a_landed_melee_hit_makes_the_stand_the_last_hurt_mob() {
    let (mut srv, mut c) = boot();
    let eid = summon_stand(&mut srv, "{}");
    c.sync(&mut srv, 2);
    c.attack(&mut srv, eid);
    srv.tick_n(2);
    assert_eq!(
        srv.player(N).last_hurt_mob.map(|(id, _)| id),
        Some(eid),
        "the landed hit makes the stand the last hurt mob"
    );
}

/// `Player.attack` on a `LivingEntity` target that registers a hit (`ArmorStand.hurtServer` returns true even on the
/// first, sound-only hit) runs `causeExtraKnockback`, `itemAttackInteraction` (`hurtEnemy`/`postHurtEnemy` wear the
/// weapon, `Player`) and `causeFoodExhaustion(0.1)` (`Player`). A sprinting full-strength swing
/// pushes the stand and drops the sprint.
#[test]
fn a_landed_melee_hit_wears_the_weapon_charges_exhaustion_and_pushes_the_stand() {
    let (mut srv, mut c) = boot();
    srv.give(N, "iron_sword", 1);
    c.hold(&mut srv, "iron_sword");
    let eid = summon_stand(&mut srv, "{}");
    c.sync(&mut srv, 15);
    c.look_at(&mut srv, Vec3::new(0.5, 202.0, 0.5));
    let pid = srv.player(N).eid;
    srv.player_mut(N).food_data.exhaustion_level = 0.0;
    health::set_sprinting(&mut srv.server, pid, true);
    c.attack_queued(eid);
    srv.tick();
    let sword = srv.player(N).inventory.slots[36].0.clone().expect("sword");
    assert_eq!(beichen_menu::damage(&sword), 1, "hurtEnemy/postHurtEnemy wear the sword by item_damage_per_attack");
    let e = srv.player(N).food_data.exhaustion_level;
    assert!((e - 0.1).abs() < 1e-3, "a landed hit costs EXHAUSTION_ATTACK, got {e}");
    let vel = srv.server.entity_of(eid).expect("stand").vel;
    assert!(vel.z > 0.1, "the sprint knockback pushes the stand away from the attacker (vel {vel:?})");
    let flags = srv.player(N).shared_flag_bits;
    assert_eq!(flags & beichen_player::shared_flags::SPRINTING, 0, "causeExtraKnockback drops the sprint");
}

/// `EnchantmentHelper.doPostAttackEffectsWithItemSource` walks the victim's equipment (`EnchantmentHelper`):
/// Thorns on an armor stand's armour hurts the attacker when the hit lands, while an identical stand without Thorns
/// does not.
#[test]
fn thorns_on_a_stands_armour_hurts_the_attacker() {
    let (mut srv, mut c) = boot();
    let plain = srv.summon("minecraft:armor_stand", 1.5, FEET_Y, 0.5, "{equipment:{chest:{id:\"minecraft:diamond_chestplate\",count:1}}}");
    let thorny = srv.summon(
        "minecraft:armor_stand",
        -0.5,
        FEET_Y,
        0.5,
        "{equipment:{chest:{id:\"minecraft:diamond_chestplate\",count:1,components:{enchantments:{\"minecraft:thorns\":10}}}}}",
    );
    c.sync(&mut srv, 15);
    let before = srv.health(N);
    c.attack_queued(plain);
    srv.tick();
    assert_eq!(srv.health(N), before, "control: no Thorns, no damage to the attacker");
    c.sync(&mut srv, 15);
    c.attack_queued(thorny);
    srv.tick();
    assert!(srv.health(N) < before, "Thorns on the stand's chestplate hurts the attacker (health {})", srv.health(N));
}

/// `doSweepAttack` (`Player`) after a landed hit on a stand: a sweeping sword hit also hurts the living
/// entities around the stand's box.
#[test]
fn a_sweeping_hit_on_a_stand_hurts_a_mob_beside_it() {
    let (mut srv, mut c) = boot();
    srv.give(N, "iron_sword", 1);
    c.hold(&mut srv, "iron_sword");
    let stand = summon_stand(&mut srv, "{}");
    // A husk: a zombie burning in daylight would sit inside its own hurt-invulnerability window.
    let zombie = srv.summon("minecraft:husk", 1.5, FEET_Y, 0.5, "{NoAI:1b,PersistenceRequired:1b}");
    c.sync(&mut srv, 20);
    c.look_at(&mut srv, Vec3::new(0.5, 202.0, 0.5));
    let hp = |srv: &TestServer| match srv.server.entity_of(zombie).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("the zombie is gone"),
    };
    let before = hp(&srv);
    c.attack_queued(stand);
    srv.tick();
    assert!(hp(&srv) < before, "the sweep hurt the zombie beside the stand ({} -> {})", before, hp(&srv));
}
