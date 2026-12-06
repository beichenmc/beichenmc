//! `ServerExplosion`: a living target's explosion knockback is
//! scaled by `(1 - explosion_knockback_resistance)`. Blast protection adds
//! `0.15 * level` to that attribute through its enchant effect
//! (`rules/src/explosion.rs:476-477`), so level IV leaves 40% of the knockback
//! a plain target receives at the same distance. Players and mobs share the
//! factor; the test compares a protected target with an unprotected one on the
//! opposite side of the same blast.

use beichen_player::entity::living::SLOT_HEAD;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::{DataComponent, ItemStack};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::explosion::BlockInteraction;

const PROTECTED: &str = "KbProt";
const PLAIN: &str = "KbPlain";

/// Vanilla blast protection IV: `0.15 * 4 = 0.6` resistance, so `0.4` of the
/// plain knockback.
const EXPECTED_RATIO: f64 = 0.4;

fn centre() -> Vec3 {
    Vec3::new(0.5, 201.0, 0.5)
}

/// Both targets sit 5 blocks from the centre on opposite sides, so distance
/// and exposure match and only the resistance differs.
fn boot_players() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut prot = FakeClient::connect(&mut srv, PROTECTED);
    let plain = FakeClient::connect(&mut srv, PLAIN);
    for (name, x) in [(PROTECTED, 5.5), (PLAIN, -4.5)] {
        srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
        srv.tp(name, x, 201.0, 0.5);
    }
    srv.cmd(&format!(
        "give {PROTECTED} minecraft:diamond_chestplate[enchantments={{blast_protection:4}}] 1"
    ));
    prot.sync(&mut srv, 4);
    prot.equip_armor(&mut srv, "diamond_chestplate", 6);
    prot.sync(&mut srv, 4);
    (srv, prot, plain)
}

#[test]
fn player_blast_protection_scales_explosion_knockback() {
    let (mut srv, _prot, _plain) = boot_players();
    let before_prot = srv.player(PROTECTED).delta;
    let before_plain = srv.player(PLAIN).delta;
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    let kb_prot = (srv.player(PROTECTED).delta.x - before_prot.x).abs();
    let kb_plain = (srv.player(PLAIN).delta.x - before_plain.x).abs();
    assert!(kb_plain > 0.0, "the plain player must be knocked back");
    let ratio = kb_prot / kb_plain;
    assert!(
        (ratio - EXPECTED_RATIO).abs() < 1e-3,
        "blast protection IV: expected knockback ratio {EXPECTED_RATIO}, got {ratio} \
         (protected {kb_prot}, plain {kb_plain})"
    );
}

/// A stationary, unequipped zombie `{NoAI:1b}` at `x` (riptide.rs pattern).
fn summon_zombie(srv: &mut TestServer, x: f64) -> i32 {
    let x = coord(x);
    let out = srv.cmd(&format!("summon minecraft:zombie {x} 201.0 0.5 {{NoAI:1b}}"));
    assert!(out.contains("Summoned"), "summon zombie failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .map(|e| e.eid)
        .last()
        .expect("zombie missing after summon")
}

/// Put a blast-protection IV helmet on a mob's head (advancements_predicates.rs
/// `wear_head` pattern). The enchant reaches the mob's attributes on the next
/// tick through `mob_equipment_attributes`.
fn wear_blast_helmet(srv: &mut TestServer, mob: i32) {
    let bp = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:blast_protection")
        .expect("blast protection is in the enchantment registry");
    let mut stack = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:diamond_helmet").expect("diamond helmet"),
        count: 1,
        patch: Default::default(),
    };
    stack
        .patch
        .set_named("enchantments", DataComponent::Enchantments(vec![(i32::from(bp), 4)]));
    let e = srv.server.entity_of_mut(mob).expect("the mob is alive");
    let EntData::Mob(m) = &mut e.data else {
        panic!("not a mob")
    };
    m.living.equipment[SLOT_HEAD] = stack;
}

fn vel_x(srv: &TestServer, eid: i32) -> f64 {
    srv.server.entity_of(eid).expect("live zombie").vel.x
}

#[test]
fn mob_blast_protection_scales_explosion_knockback() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let protected = summon_zombie(&mut srv, 5.5);
    let plain = summon_zombie(&mut srv, -4.5);
    wear_blast_helmet(&mut srv, protected);
    // One tick runs `mob_equipment_attributes`, which applies the enchant
    // modifier that `explode_at` reads.
    srv.tick();
    let before_prot = vel_x(&srv, protected);
    let before_plain = vel_x(&srv, plain);
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    let kb_prot = (vel_x(&srv, protected) - before_prot).abs();
    let kb_plain = (vel_x(&srv, plain) - before_plain).abs();
    assert!(kb_plain > 0.0, "the plain zombie must be knocked back");
    let ratio = kb_prot / kb_plain;
    assert!(
        (ratio - EXPECTED_RATIO).abs() < 1e-3,
        "mob blast protection IV: expected knockback ratio {EXPECTED_RATIO}, got {ratio} \
         (protected {kb_prot}, plain {kb_plain})"
    );
}

/// `ServerExplosion`: a mob's knockback runs from `getEyePosition()`, not its feet. The zombie's feet sit on
/// the blast's `y`, so a feet origin would push it purely along x; its eye (`EntityType.ZOMBIE` eye height 1.74) lifts
/// the push, so `dy / dx` is `1.74 / 5.0` (the zombie is 5 blocks out along x).
#[test]
fn mob_knockback_is_directed_from_its_eye() {
    const ZOMBIE_EYE_HEIGHT: f64 = 1.74;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let zombie = summon_zombie(&mut srv, 5.5);
    let before = srv.server.entity_of(zombie).expect("live zombie").vel;
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    let after = srv.server.entity_of(zombie).expect("live zombie").vel;
    let (dx, dy) = (after.x - before.x, after.y - before.y);
    assert!(dx > 0.0, "the zombie is pushed away from the centre along x, got {dx}");
    assert!(dy > 0.0, "the zombie's knockback origin is its eye, above the blast centre, got dy {dy}");
    let expected = ZOMBIE_EYE_HEIGHT / 5.0;
    assert!(
        (dy / dx - expected).abs() < 1e-4,
        "knockback direction runs from the eye: expected dy/dx {expected}, got {}",
        dy / dx
    );
}

/// Every `SetEntityMotion` naming `eid` that this client received.
fn motions_of(c: &FakeClient, eid: i32) -> usize {
    c.all::<wp::SetEntityMotion>().into_iter().filter(|p| p.id == eid).count()
}

/// A dead player's explosion push goes out on the tracker pass and the respawn does not repeat it. The blast kills V
/// (2 blocks from TNT, `ServerExplosion.hurtEntities` hurts it, then `pushFromExplosion` runs, `ServerExplosion:
/// 191-200`). V's client then respawns (`PlayerList.respawn`), which re-pairs V with a fresh `ServerEntity` whose
/// `lastSentMovement` is its delta and whose `needsSync` is false (`ServerEntity`). So the watcher gets
/// no motion for V after the respawn: the count stops at what the blast sent. Before the fix the re-pair's pass
/// compared the gravity residue against a zero baseline and sent it, one extra `set_entity_motion` per watcher.
#[test]
fn a_respawned_victims_motion_is_not_resent_to_watchers() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut v = FakeClient::connect(&mut srv, V_RESPAWN);
    let mut w = FakeClient::connect(&mut srv, W_RESPAWN);
    srv.player_mut(V_RESPAWN).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(V_RESPAWN, 2.5, 201.0, 0.5);
    srv.tp(W_RESPAWN, 4.5, 201.0, -3.5);
    v.sync(&mut srv, 6);
    w.sync(&mut srv, 6);
    let veid = srv.eid(V_RESPAWN);
    srv.player_mut(V_RESPAWN).health = 1.0;
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    w.sync(&mut srv, 6);
    assert!(srv.player(V_RESPAWN).dead, "the blast must kill the victim for this test");
    let before = motions_of(&w, veid);
    v.respawn(&mut srv);
    w.sync(&mut srv, 10);
    v.sync(&mut srv, 10);
    assert_eq!(
        motions_of(&w, veid) - before,
        0,
        "a respawn re-pairs the victim with a fresh ServerEntity: no further motion reaches the watcher"
    );
}

const V_RESPAWN: &str = "KbRespawnV";
const W_RESPAWN: &str = "KbRespawnW";

/// A ghast fireball that hits V (`LargeFireball.onHitEntity`, LargeFireball) hurts it with a full hit: the
/// hit's knockback runs along the fireball's delta (`LivingEntity.dealDefaultKnockback`, LivingEntity,
/// `Projectile.calculateHorizontalHurtKnockbackDirection`, Projectile), so V gets one `hurt_animation`
/// (`indicateDamage`, ServerPlayer), one velocity to itself, and each watcher gets the victim's motion twice
/// (the velocity tail and the `needsSync` diff). Before the fix the owner-less fireball used `on_fire`, which is in
/// the `no_knockback` tag, so V got no knockback and no hurt animation. `mob_griefing` is off: `LargeFireball.onHit` passes
/// it as the explosion's fire flag (LargeFireball), and `ServerExplosion.createFire` places fire on each block
/// with `level.random.nextInt(3) == 0` (ServerExplosion, 246). A fire cell at V's feet burns it every tick
/// (`in_fire` hurts, each a `markHurt` that sends a velocity tail to V), and whether the blast lights one depends on the
/// level random stream, which async chunk loads shift from run to run. The test is about the hit, so it runs without fire.
#[test]
fn a_fireball_hit_knocks_back_and_flinches_its_victim() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("gamerule mob_griefing false");
    srv.setup_platform();
    let mut v = FakeClient::connect(&mut srv, V_FIRE);
    let mut w = FakeClient::connect(&mut srv, W_FIRE);
    srv.player_mut(V_FIRE).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(V_FIRE, 2.5, 201.0, 0.5);
    srv.tp(W_FIRE, 4.5, 201.0, -3.5);
    v.sync(&mut srv, 6);
    w.sync(&mut srv, 6);
    let veid = srv.eid(V_FIRE);
    let (v_before, w_before) = (motions_of(&v, veid), motions_of(&w, veid));
    let flinch_before = v.count(wp::HurtAnimation::ID);
    srv.summon("minecraft:fireball", 6.5, 201.5, 0.5, "{Motion:[-0.5d,0.0d,0.0d],power:[-0.1d,0.0d,0.0d]}");
    v.sync(&mut srv, 30);
    w.sync(&mut srv, 2);
    // The victim's own connection only: `ServerPlayer.indicateDamage` sends `hurt_animation` to that player.
    assert_eq!(v.count(wp::HurtAnimation::ID) - flinch_before, 1, "the fireball's full hit flinches its victim once");
    assert_eq!(motions_of(&v, veid) - v_before, 1, "the victim's own client gets its knockback velocity once");
    assert_eq!(motions_of(&w, veid) - w_before, 2, "a watcher gets the victim's motion twice (tail + needsSync)");
}

const V_FIRE: &str = "KbFireV";
const W_FIRE: &str = "KbFireW";

/// Whether the last explode packet `c` received carries a player knockback (`Explode::encode`: centre, radius,
/// block count, then the `Optional<Vec3>` presence byte; explosion_hit_players.rs reads it the same way).
fn last_explode_has_knockback(c: &FakeClient) -> bool {
    let (_, body) = c
        .packets()
        .into_iter()
        .rev()
        .find(|(id, _)| *id == wp::Explode::ID)
        .expect("the client received an explode packet");
    body[3 * 8 + 4 + 4] != 0
}

/// A living victim 6 blocks from a radius-4 blast (`ServerExplosion.hurtEntities`, ServerExplosion). The hit
/// leaves V alive with a damage event and no hurt animation (explosions are `no_knockback`, so no `indicateDamage`,
/// LivingEntity), and `markHurt` still runs because explosions are not `no_impact` (LivingEntity).
/// So V gets its explode packet with the knockback and one velocity tail for itself. A watcher gets the victim's motion
/// twice: the `needsSync` diff from `Entity.push` (Entity, ServerEntity), then the tail. The
/// bot oracle records the same counts for this geometry (`tools/bots/recipient_diff.js`, `tnt_far`). The victim is not
/// sent its push twice: the explode packet and the tail are the only two packets, and the tail carries the absolute delta.
#[test]
fn a_living_victim_of_a_tnt_blast_gets_its_push_once_and_each_watcher_twice() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut v = FakeClient::connect(&mut srv, V_BLAST);
    let mut w = FakeClient::connect(&mut srv, W_BLAST);
    srv.player_mut(V_BLAST).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(V_BLAST, 6.5, 201.0, 0.5);
    srv.tp(W_BLAST, 4.5, 201.0, -3.5);
    v.sync(&mut srv, 6);
    w.sync(&mut srv, 6);
    let veid = srv.eid(V_BLAST);
    let (v_before, w_before) = (motions_of(&v, veid), motions_of(&w, veid));
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    v.sync(&mut srv, 4);
    w.sync(&mut srv, 4);
    assert!(!srv.player(V_BLAST).dead, "the blast must leave the victim alive for this test");
    assert!(last_explode_has_knockback(&v), "the victim's explode packet carries its knockback");
    assert_eq!(motions_of(&v, veid) - v_before, 1, "the victim gets its own velocity tail once");
    assert_eq!(motions_of(&w, veid) - w_before, 2, "a watcher gets the victim's motion twice (needsSync diff + tail)");
}

/// The creeper's blast (`Creeper.explodeCreeper` → `Level.explode`, radius 3, so the hit reaches 6 blocks). A living
/// victim 4 blocks out takes the same path as TNT: one velocity tail for itself, and two motions for each watcher.
#[test]
fn a_living_victim_of_a_creeper_blast_gets_its_push_once_and_each_watcher_twice() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut v = FakeClient::connect(&mut srv, V_BLAST);
    let mut w = FakeClient::connect(&mut srv, W_BLAST);
    srv.player_mut(V_BLAST).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(V_BLAST, 4.5, 201.0, 0.5);
    srv.tp(W_BLAST, 4.5, 201.0, -3.5);
    v.sync(&mut srv, 6);
    w.sync(&mut srv, 6);
    let veid = srv.eid(V_BLAST);
    let (v_before, w_before) = (motions_of(&v, veid), motions_of(&w, veid));
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        3.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    v.sync(&mut srv, 4);
    w.sync(&mut srv, 4);
    assert!(!srv.player(V_BLAST).dead, "the blast must leave the victim alive for this test");
    assert!(last_explode_has_knockback(&v), "the victim's explode packet carries its knockback");
    assert_eq!(motions_of(&v, veid) - v_before, 1, "the victim gets its own velocity tail once");
    assert_eq!(motions_of(&w, veid) - w_before, 2, "a watcher gets the victim's motion twice (needsSync diff + tail)");
}

const V_BLAST: &str = "KbBlastV";
const W_BLAST: &str = "KbBlastW";

/// `ServerExplosion.hurtEntities` (`ServerExplosion`): `entity.pushFromExplosion(knockback)` runs for every
/// entity in the blast, and only the `hitPlayers` map depends on the creative-flying gate. A TNT blast
/// (entity-based calculator, `ExplosionDamageCalculator.getKnockbackMultiplier` = 1.0, `ExplosionDamageCalculator`)
/// therefore pushes a creative flyer. A wind burst (`SimpleExplosionDamageCalculator.getKnockbackMultiplier`,
/// `SimpleExplosionDamageCalculator`) zeroes it.
#[test]
fn creative_flyer_is_pushed_by_tnt_but_not_by_a_wind_burst() {
    const FLYER: &str = "KbFlyer";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut client = FakeClient::connect(&mut srv, FLYER);
    srv.player_mut(FLYER).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.tp(FLYER, 2.5, 201.0, 0.5);
    srv.player_mut(FLYER).is_flying = true;
    client.sync(&mut srv, 4);
    let before = srv.player(FLYER).delta.x;
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    let tnt_push = srv.player(FLYER).delta.x - before;
    assert!(tnt_push > 0.0, "a TNT blast pushes a creative flyer (pushFromExplosion, ServerExplosion); got {tnt_push}");

    let before = srv.player(FLYER).delta.x;
    let level = srv.server.overworld().id;
    entities::explode_at_owned_fx(
        &mut srv.server,
        level,
        centre(),
        1.2,
        "minecraft:explosion",
        BlockInteraction::Keep,
        None,
        None,
        false,
        mc_rules::explosion::WIND_CHARGE_CALCULATOR,
        entities::WIND_CHARGE_FX,
    );
    let wind_push = srv.player(FLYER).delta.x - before;
    assert_eq!(
        wind_push, 0.0,
        "a wind burst gives a creative flyer no knockback (SimpleExplosionDamageCalculator)"
    );
}
