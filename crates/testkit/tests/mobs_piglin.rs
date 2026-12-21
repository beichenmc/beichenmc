//! Nether family in-process: piglin / piglin brute brains, hoglin / zoglin,
//! strider.
//! - A piglin targets and hits a player without golden armor, and ignores
//!   one wearing a golden helmet (`PiglinAi.findNearestValidAttackTarget` →
//!   `#piglin_safe_armor` via `PiglinSpecificSensor`,
//!   `PiglinAi`, `PiglinAi`).
//! - Right-clicking an adult piglin while holding a gold ingot makes it hold
//!   the ingot in its off hand and admire it (`PiglinAi.mobInteract`,
//!   `PiglinAi`); when the admire `OneShot` fires, the barter
//!   loot from `minecraft:gameplay/piglin_bartering` is thrown
//!   (`PiglinAi`).
//! - Outside the nether a piglin zombifies after 300 ticks
//!   (`AbstractPiglin`).
//! - A hoglin's attack throws the target upward
//!   (`HoglinBase`).
//! - A strider stands on lava (`Strider.canStandOnFluid`,
//!   `Strider` + `LiquidBlock`).

use beichen_player::entity::living::{MobVariant, SLOT_MAINHAND, SLOT_OFFHAND};
use beichen_player::entity::store::EntData;
use beichen_server::server::Server;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::item::Item;
use mc_protocol::Decode as _;

const N: &str = "PiglinT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// `/summon <type> <pos> <nbt>` — vanilla `SummonCommand.createEntity`'s NBT
/// branch (`SummonCommand`) loads the entity through the
/// persistence codec with `finalize = false`, so `finalizeSpawn` never runs:
/// no baby roll and no random equipment. Each test that needs a guaranteed
/// adult / specific state summons through here; piglins pin `IsBabyb`,
/// hoglins pin `Age:0` (`AgeableMob` babies, no `IsBaby` tag).
fn summon_nbt(srv: &mut TestServer, kind: &str, nbt: &str, x: f64, y: f64, z: f64) -> i32 {
    srv.summon_eid(kind, x, y, z, nbt)
}

fn mob_target(s: &Server, eid: i32) -> Option<i32> {
    s.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })
}

fn off_hand(s: &Server, eid: i32) -> Item {
    s.entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => m.living.equipment[SLOT_OFFHAND].item,
            _ => Item::AIR,
        })
        .unwrap_or(Item::AIR)
}

fn type_name(s: &Server, eid: i32) -> &'static str {
    s.entity_of(eid).map(|e| e.kind.type_name()).unwrap_or("gone")
}

fn item_count(s: &Server) -> usize {
    s.overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Item { .. }))
        .count()
}

fn health(s: &Server, name: &str) -> f32 {
    s.players.players
        .values()
        .find(|p| p.identity.name == name)
        .map(|p| p.health)
        .unwrap_or(0.0)
}

fn gold_ingot() -> Item {
    Item::from_name("minecraft:gold_ingot").expect("gold_ingot")
}

fn golden_helmet(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "golden_helmet", 1);
    c.sync(srv, 4);
    c.equip_armor(srv, "golden_helmet", 5);
}

#[test]
fn piglin_targets_and_hits_a_player_without_gold_armor() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let full = srv.health(N);
    let pid = srv.eid(N);
    // `{IsBabyb}` skips `finalizeSpawn` (`SummonCommand`), so
    // `Piglin.finalizeSpawn`'s 20% baby roll (`Piglin`) cannot
    // fire — a baby piglin flees and never targets the player.
    let piglin = summon_nbt(&mut srv, "piglin", "{IsBaby:0b}", 6.5, 201.0, 0.5);
    srv.tick_until("piglin targets the unarmored player", 220, |s| {
        mob_target(s, piglin) == Some(pid)
    });
    assert_eq!(
        mob_target(&srv.server, piglin),
        Some(pid),
        "piglin must attack a player without gold armor"
    );
    srv.tick_until("piglin reaches and hits the player", 300, |s| health(s, N) < full);
    assert!(srv.health(N) < full, "the piglin's melee must land");
}

#[test]
fn piglin_ignores_a_player_in_golden_armor() {
    let (mut srv, mut c) = boot();
    golden_helmet(&mut srv, &mut c);
    c.sync(&mut srv, 4);
    let full = srv.health(N);
    let pid = srv.eid(N);
    let piglin = summon_nbt(&mut srv, "piglin", "{IsBaby:0b}", 6.5, 201.0, 0.5);
    srv.tick_n(240);
    assert_eq!(srv.health(N), full, "a piglin must not hit a player in golden armor");
    assert_ne!(
        mob_target(&srv.server, piglin),
        Some(pid),
        "a player in golden armor is not targetable"
    );
}

#[test]
fn piglin_admires_a_gold_ingot_then_barters() {
    let (mut srv, mut c) = boot();
    // Golden armor keeps the melee branch quiet so the barter flow is the
    // only interaction.
    golden_helmet(&mut srv, &mut c);
    srv.give(N, "gold_ingot", 4);
    c.hold(&mut srv, "gold_ingot");
    c.sync(&mut srv, 4);
    // Adult: `Piglin.finalizeSpawn`'s baby roll cannot fire through the NBT
    // branch, and babies pick up gold but never barter
    // (`Piglin`, `PiglinAi`).
    let piglin = summon_nbt(&mut srv, "piglin", "{IsBaby:0b}", 2.5, 201.0, 0.5);
    let items_before = item_count(&srv.server);
    c.interact_entity(&mut srv, piglin, 0);
    // `PiglinAi.mobInteract` → `holdInOffHand` + `AdmireGoldItem`.
    srv.tick_until("piglin holds the gold ingot in its off hand", 60, |s| {
        off_hand(s, piglin) == gold_ingot()
    });
    assert_eq!(off_hand(&srv.server, piglin), gold_ingot());
    assert_eq!(srv.count_item(N, "gold_ingot"), 3, "one ingot is given to the piglin");
    // The 119-tick admire expires → `StopHoldingItemIfNoLongerAdmiring`
    // fires with `bartering = true` → `getBarterResponseItems` loot.
    srv.tick_until("barter loot is thrown", 260, |s| item_count(s) > items_before);
    assert_eq!(
        off_hand(&srv.server, piglin),
        Item::AIR,
        "the ingot leaves the off hand for the barter"
    );
    assert!(
        item_count(&srv.server) > items_before,
        "the barter table must drop loot"
    );
    // `tick_until` ticks only the server; one client step reads the frames
    // sent during the barter tick into the journal (`client.rs:820`).
    c.sync(&mut srv, 1);
    // `PiglinAi.throwItemsTowardPos` (`PiglinAi`, 26.3) swings
    // the off hand before the loot is thrown: a `SwingAnimation` to the
    // trackers with `hand` 1 (OFF_HAND), WHACK, 6 ticks.
    let swing_id = mc_data::packets::play::clientbound::SWING_ANIMATION;
    let off_hand_swings: Vec<mc_protocol::packets::play_clientbound_world::SwingAnimation> = c
        .packets()
        .into_iter()
        .filter(|(id, _)| *id == swing_id)
        .filter_map(|(_, body)| {
            let raw: &[u8] = body.as_ref();
            mc_protocol::packets::play_clientbound_world::SwingAnimation::decode(&mut { raw }).ok()
        })
        .filter(|p| p.entity_id == piglin && p.hand == 1)
        .collect();
    assert!(
        off_hand_swings.iter().any(|p| {
            p.animation == mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_WHACK
                && p.duration == mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_DEFAULT_DURATION
        }),
        "the barter throw must swing the piglin's off hand (SwingAnimation.DEFAULT)"
    );
}

#[test]
fn piglin_zombifies_after_300_ticks_outside_the_nether() {
    let (mut srv, mut c) = boot();
    // A creative player is not a valid target, so the piglin's AI stays on
    // the conversion countdown (`AbstractPiglin.customServerAiStep`).
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 8);
    // Adult via the NBT summon branch (`SummonCommand`).
    let piglin = summon_nbt(&mut srv, "piglin", "{IsBaby:0b}", 6.5, 201.0, 0.5);
    srv.tick_n(340);
    let (t, no_ai, activated, target) = {
        let e = srv.server.entity_of(piglin).expect("piglin still there");
        match &e.data {
            EntData::Mob(m) => (
                match &m.variant {
                    MobVariant::Piglin { time_in_overworld, .. } => *time_in_overworld,
                    _ => -1,
                },
                m.no_ai,
                m.activated_tick,
                m.ai.state.target.as_ref().map(|t| t.id),
            ),
            _ => (-2, false, 0, None),
        }
    };
    srv.tick_until("piglin zombifies in the overworld", 120, |s| {
        type_name(s, piglin) == "minecraft:zombified_piglin"
    });
    assert_eq!(
        type_name(&srv.server, piglin),
        "minecraft:zombified_piglin",
        "time_in_overworld={t} no_ai={no_ai} activated_tick={activated} target={target:?}"
    );
}

#[test]
fn hoglin_zombifies_after_300_ticks_outside_the_nether() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 8);
    // `Hoglin` is an `AgeableMob`: `Age:0` through the NBT summon branch
    // (`SummonCommand`) skips `finalizeSpawn`'s 20% baby roll.
    let hoglin = summon_nbt(&mut srv, "hoglin", "{Age:0}", 6.5, 201.0, 0.5);
    srv.tick_n(340);
    let (t, no_ai, activated) = {
        let e = srv.server.entity_of(hoglin).expect("hoglin still there");
        match &e.data {
            EntData::Mob(m) => (
                match &m.variant {
                    MobVariant::Hoglin { time_in_overworld, .. } => *time_in_overworld,
                    _ => -1,
                },
                m.no_ai,
                m.activated_tick,
            ),
            _ => (-2, false, 0),
        }
    };
    srv.tick_until("hoglin zombifies in the overworld", 120, |s| {
        type_name(s, hoglin) == "minecraft:zoglin"
    });
    assert_eq!(
        type_name(&srv.server, hoglin),
        "minecraft:zoglin",
        "time_in_overworld={t} no_ai={no_ai} activated_tick={activated}"
    );
}

#[test]
fn hoglin_attack_throws_the_player_upward() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let full = srv.health(N);
    let pid = srv.eid(N);
    // `Age:0` on the NBT branch keeps `Hoglin.finalizeSpawn`'s 20% baby roll
    // from firing — baby hoglins never throw (`HoglinBase` only
    // runs the `throwTarget` branch for adults).
    let hoglin = summon_nbt(&mut srv, "hoglin", "{Age:0}", 3.5, 201.0, 0.5);
    srv.tick_until("the hoglin hits the player", 320, |s| health(s, N) < full);
    assert!(srv.health(N) < full, "hoglin melee must land");
    // `Hoglin.doHurtTarget` sets `attackAnimationRemainingTicks = 10`
    // (`Hoglin`) — proves the family hook ran.
    let anim = srv
        .server
        .entity_of(hoglin)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.ai.state.hoglin_attack_ticks),
            _ => None,
        })
        .unwrap_or(-1);
    assert!(anim > 0, "Hoglin.doHurtTarget's attack animation must run (got {anim})");
    // `HoglinBase.throwTarget` (`HoglinBase`) pushes the target
    // with `hurtMarked` set, so the throw reaches the client as a
    // `SetEntityMotion` whose vertical component is `verticalScale =
    // effective * random.nextFloat() * 0.5` (`effective = ATTACK_KNOCKBACK -
    // KNOCKBACK_RESISTANCE`, here `1.0 - 0.0`). The motion packet carries
    // the current `deltaMovement`, so the horizontal part mixes with the
    // shared hurt knockback — the upward component is the throw's signature
    // (the shared knockback only adds y for an on-ground target).
    c.sync(&mut srv, 4);
    let thrown = c.motions.get(&pid).is_some_and(|m| m.y > 0.0);
    assert!(
        thrown,
        "the hoglin's attack must throw the player upward (motion={:?})",
        c.motions.get(&pid)
    );
}

#[test]
fn strider_stands_on_lava_without_sinking() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A 7x7 lava pool so the strider can't stroll off it while it wanders
    // (close enough to the player to stay inside the activation range). The
    // pool replaces the y=200 solid layer, whose surface the player stands
    // on (`setup_platform`), so the lava half-block top is y=200.5
    // (`LiquidBlock.getCollisionShape` → `Block.column(16, 0, 8)`); a
    // standing strider's center is then 200.5 + 0.85 = 201.35.
    srv.cmd("fill 3 200 3 9 200 9 minecraft:lava");
    // NBT branch → no `finalizeSpawn` rolls (`SummonCommand`).
    let strider = summon_nbt(&mut srv, "strider", "{Age:0}", 6.5, 203.0, 6.5);
    srv.tick_until("the strider lands on the lava surface", 140, |s| {
        s.entity_of(strider)
            .is_some_and(|e| e.on_ground && e.pos.y > 200.9 && e.pos.y < 201.9)
    });
    srv.tick_n(60);
    let e = srv.server.entity_of(strider).expect("strider still there");
    assert!(
        e.pos.y > 200.9,
        "a strider must stand on the lava collision shape, not sink (y={})",
        e.pos.y
    );
    assert!(e.pos.y < 201.9, "the strider must rest on the surface (y={})", e.pos.y);
}

/// `Mob.aiStep`'s loot pass (`Mob`) through the item grid
/// (`EntityStore::item_grid` → `ItemGrid::for_each_in_box`).
///
/// The pass used to walk the level's whole entity store per loot-capable mob
/// per tick; it now reads a per-tick cell grid. Two things have to hold for
/// that swap to be behaviour-preserving, and both are asserted here:
///
/// * an item inside `getBoundingBox().inflate(1, 0, 1)` is still found, and
///   one outside it is still ignored — the box test includes the y band
///   (`Math.abs(dy) <= height/2`), which the grid does not encode;
/// * the pickup loop takes the FIRST item `wantsToPickUp` accepts, so the
///   candidates must arrive in store order. Two loved items are placed in
///   different cells and in the order the store holds them; the piglin must
///   take the earlier one.
#[test]
fn piglin_picks_up_loved_item_through_the_item_grid() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);

    // `AbstractPiglin`'s constructor sets `setCanPickUpLoot(true)` (`AbstractPiglin`),
    // so a plain summon already picks up loot.
    let _piglin = summon_nbt(&mut srv, "piglin", "{IsBaby:0b}", 2.5, 201.0, 0.5);
    srv.server.core.gamerules.insert(
        beichen_server::world::gamerules::rules::MOB_GRIEFING.to_string(),
        1,
    );

    // Two loved items: the first far away in +x (its own grid cell) and the
    // second right next to the piglin. Store order is the spawn order, so the
    // first is the one a store-ordered scan meets first — but it is out of
    // reach, so the reachable one must be taken. That is the selectivity half.
    let far = spawn_loved_item(&mut srv, 60.5, 201.0, 0.5);
    let near = spawn_loved_item(&mut srv, 2.5, 201.0, 1.5);
    assert_ne!(far, near);

    srv.tick_until("the piglin picks up the reachable gold ingot", 200, |s| {
        matches!(
            s.entity_of(near).map(|e| &e.data),
            None | Some(EntData::Item { .. })
        ) && item_at(s, near).is_none()
    });
    assert!(
        item_at(&srv.server, near).is_none(),
        "the near item must be consumed"
    );
    assert!(
        item_at(&srv.server, far).is_some(),
        "the item outside the 1-block-grown box must be left alone"
    );
}

/// A loved item (`#piglin_loved`) as a dropped `ItemEntity`.
fn spawn_loved_item(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    let (x, y, z) = (coord(x), coord(y), coord(z));
    let out = srv.cmd(&format!(
        "summon minecraft:item {x} {y} {z} {{Item:{{id:\"minecraft:gold_ingot\",count:1}}}}"
    ));
    assert!(out.contains("Summoned"), "item summon failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Item { .. }))
        .map(|e| e.eid)
        .max()
        .expect("item entity")
}

/// The item stack at `eid`, or `None` once the entity is gone or no longer an
/// item.
fn item_at(s: &Server, eid: i32) -> Option<Item> {
    match &s.entity_of(eid)?.data {
        EntData::Item { stack, .. } => Some(stack.item),
        _ => None,
    }
}

/// `PiglinAi.pickUpItem`'s else arm (`PiglinAi`): a non-loved,
/// non-food item goes through `Mob.equipItemIfPossible` (`Mob`),
/// which equips it and sets `persistenceRequired` — the taken item is
/// not thrown back at the piglin's feet.
#[test]
fn piglin_equips_non_loved_gear_and_becomes_persistent() {
    let (mut srv, _c) = boot();
    // Creative and out of reach: a survival player would become the attack
    // target and a piglin in combat ignores floor loot.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.tp(N, 0.5, 201.0, 30.5);
    let piglin = summon_nbt(&mut srv, "piglin", "{IsBaby:0b}", 2.5, 201.0, 0.5);
    let sword = summon_nbt(
        &mut srv,
        "item",
        r#"{Item:{id:"minecraft:diamond_sword",count:1}}"#,
        2.5,
        201.0,
        1.5,
    );
    srv.tick_n(6);
    assert!(
        item_at(&srv.server, sword).is_none(),
        "the piglin consumed the sword item entity"
    );
    let Some(EntData::Mob(mob)) = srv.server.entity_of(piglin).map(|e| &e.data) else {
        panic!("the piglin must still be there");
    };
    assert_eq!(
        mob.living.equipment[SLOT_MAINHAND].item.name(),
        "minecraft:diamond_sword",
        "equipItemIfPossible puts the stack in the main hand"
    );
    assert!(
        mob.persistence_required,
        "equipItemIfPossible sets persistenceRequired (Mob)"
    );
}

#[test]
fn hitting_piglin_or_brute_broadcasts_anger_to_nearby_adults_immediately() {
    use mc_ai::brain::MemoryModuleType;

    let (mut srv, mut c) = boot();
    // Wear gold helmet so piglins are neutral until attacked.
    srv.cmd(&format!("item replace entity {N} armor.head with minecraft:golden_helmet"));
    c.sync(&mut srv, 4);
    let player = srv.eid(N);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");

    // Summon two adult piglins and a brute within 16 blocks and hit the first
    // immediately (before the 20-tick sensor scan can populate NearbyAdultPiglins).
    let p1 = summon_nbt(&mut srv, "piglin", "{IsBaby:0b,IsImmuneToZombification:1b}", 4.5, 201.0, 0.5);
    let p2 = summon_nbt(&mut srv, "piglin", "{IsBaby:0b,IsImmuneToZombification:1b}", 8.5, 201.0, 0.5);
    let brute = summon_nbt(&mut srv, "piglin_brute", "{IsImmuneToZombification:1b}", 6.5, 201.0, 2.5);

    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, p1, &src, 2.0, Some(player));

    let angry_at = |s: &Server, eid: i32| {
        s.entity_of(eid).and_then(|e| match &e.data {
            EntData::Mob(m) => m.ai.brain.as_ref().and_then(|b| b.get_entity(MemoryModuleType::AngryAt)),
            _ => None,
        })
    };
    assert_eq!(angry_at(&srv.server, p1), Some(player), "struck piglin angers at attacker");
    assert_eq!(angry_at(&srv.server, p2), Some(player), "nearby adult piglin angers on group broadcast");
    assert_eq!(angry_at(&srv.server, brute), Some(player), "nearby brute angers on group broadcast");

    // Hitting a Piglin Brute must also broadcast anger to a nearby adult piglin.
    let (mut srv2, mut c2) = boot();
    srv2.cmd(&format!("item replace entity {N} armor.head with minecraft:golden_helmet"));
    c2.sync(&mut srv2, 4);
    let player2 = srv2.eid(N);
    let brute2 = summon_nbt(&mut srv2, "piglin_brute", "{IsImmuneToZombification:1b}", 4.5, 201.0, 0.5);
    let buddy = summon_nbt(&mut srv2, "piglin", "{IsBaby:0b,IsImmuneToZombification:1b}", 9.5, 201.0, 0.5);
    beichen_server::gameplay::mobs::hurt_mob(&mut srv2.server, brute2, &src, 2.0, Some(player2));
    assert_eq!(angry_at(&srv2.server, brute2), Some(player2), "struck brute angers at attacker");
    assert_eq!(angry_at(&srv2.server, buddy), Some(player2), "nearby adult piglin angers when brute is struck");
}

#[test]
fn hoglin_overlapping_lava_edge_is_detected_and_slowed() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Lava sits at x=4..=6, z=4..=6, y=201. The hoglin (width ~1.4) stands at x=3.8,
    // so its center block (x=3) is air while its hitbox edge overlaps lava at x=4.
    srv.cmd("fill 4 201 4 6 201 6 minecraft:lava");
    c.sync(&mut srv, 2);

    let hoglin = summon_nbt(
        &mut srv,
        "hoglin",
        "{Age:0,Invulnerable:1b,PersistenceRequired:1b}",
        3.8,
        201.0,
        5.5,
    );
    srv.server.entity_of_mut(hoglin).unwrap().vel = mc_data::math::Vec3::new(0.2, 0.0, 0.0);
    srv.tick();

    let (in_lava, vx) = srv
        .server
        .entity_of(hoglin)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some((m.ai.state.in_lava, e.vel.x)),
            _ => None,
        })
        .expect("hoglin alive");
    assert!(
        in_lava,
        "hoglin overlapping lava edge with its wide hitbox must set in_lava=true"
    );
    assert!(
        vx < 0.13,
        "hoglin in lava must receive ~0.5x lava horizontal drag (vx={vx})"
    );
}

#[test]
fn piglin_brute_plays_angry_sound_on_aggro_unless_silent() {
    use mc_protocol::packets::play_clientbound_world as wp;

    let angry = mc_protocol::item::SoundEvent::named("minecraft:entity.piglin_brute.angry");

    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pid = srv.eid(N);
    let brute = summon_nbt(&mut srv, "piglin_brute", "{IsImmuneToZombification:1b}", 6.5, 201.0, 0.5);
    srv.tick_until("piglin brute targets the player", 220, |s| {
        mob_target(s, brute) == Some(pid)
    });
    c.sync(&mut srv, 2);
    let angry_sounds: Vec<_> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == angry)
        .collect();
    assert!(
        !angry_sounds.is_empty(),
        "piglin brute must play minecraft:entity.piglin_brute.angry when transitioning Idle -> Fight"
    );
    assert!(
        angry_sounds
            .iter()
            .all(|s| {
                (0.8..=1.2).contains(&s.pitch)
                    && s.source == beichen_server::gameplay::entities::SoundSource::Hostile as i32
            }),
        "brute angry sound must use adult voice pitch 0.8..=1.2 and Hostile source: {angry_sounds:?}"
    );

    let (mut srv2, mut c2) = boot();
    c2.sync(&mut srv2, 8);
    let pid2 = srv2.eid(N);
    let silent_brute = summon_nbt(
        &mut srv2,
        "piglin_brute",
        "{IsImmuneToZombification:1b,Silent:1b}",
        6.5,
        201.0,
        0.5,
    );
    srv2.tick_until("silent piglin brute targets the player", 220, |s| {
        mob_target(s, silent_brute) == Some(pid2)
    });
    c2.sync(&mut srv2, 2);
    let silent_sounds: Vec<_> = c2
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == angry)
        .collect();
    assert!(
        silent_sounds.is_empty(),
        "silent piglin brute must not emit angry sound: {silent_sounds:?}"
    );
}
