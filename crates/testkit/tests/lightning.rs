//! `LightningBolt` (`LightningBolt`): the strike's 2-tick life, the
//! fire it starts (normal/hard), the rod it powers for 8 ticks and the
//! `thunderHit` pass (charged creepers + damage).
//!
//! Vanilla anchors:
//! - `LightningBolt` ctor + `tick`.
//! - `spawnFire` + `BaseFireBlock.canSurvive`.
//! - `powerLightningRod` + `LightningRodBlock.tick`
//!   (`LightningRodBlock`).
//! - `Entity.thunderHit` → 5.0 `lightning_bolt` damage;
//!   `Creeper.thunderHit` (`Creeper`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "Bolt";

/// A booted server with one connected player: `canSpreadFireAround` needs
/// a player inside the `fire_spread_radius_around_player` radius, and the
/// scheduled-tick section only runs for chunks near a player
/// (`tickable_chunks`).
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// Summon an entity so the harness gets its eid.
fn summon(srv: &mut TestServer, what: &str, x: f64, y: f64, z: f64) -> i32 {
    let (x, y, z) = (coord(x), coord(y), coord(z));
    let out = srv.cmd(&format!("summon {what} {x} {y} {z}"));
    assert!(out.contains("Summoned"), "summon {what} failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == format!("minecraft:{what}"))
        .map(|e| e.eid)
        .last()
        .unwrap_or_else(|| panic!("{what} missing after summon"))
}

fn creeper_state(srv: &TestServer, eid: i32) -> Option<(f32, bool)> {
    let e = srv.server.entity_of(eid)?;
    match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Creeper { powered, .. } => Some((m.living.health, *powered)),
            _ => None,
        },
        _ => None,
    }
}

fn block_at(srv: &TestServer, x: i32, y: i32, z: i32) -> String {
    srv.server
        .overworld()
        .world
        .block_state(BlockPos::new(x, y, z))
        .block()
        .name()
        .to_string()
}

/// `Entity.thunderHit`: the bolt's 3x3x6 damage box strikes every living
/// entity inside — a creeper charges and takes the 5.0 lightning damage.
#[test]
fn lightning_charges_and_damages_a_creeper() {
    let (mut srv, _c) = boot();
    let eid = summon(&mut srv, "creeper", 2.5, 201.0, 2.5);
    srv.tick_n(3);
    let (health_before, powered_before) = creeper_state(&srv, eid).expect("creeper");
    assert!(!powered_before, "a fresh creeper is unpowered");
    assert_eq!(health_before, 20.0, "creeper max health");

    // The bolt lands on the creeper's own block.
    summon(&mut srv, "lightning_bolt", 2.5, 201.5, 2.5);
    srv.tick_n(3);
    let (health_after, powered_after) = creeper_state(&srv, eid).expect("creeper");
    assert!(powered_after, "the strike charged the creeper");
    assert_eq!(
        health_after,
        health_before - 5.0,
        "`Entity.thunderHit` deals 5.0 lightning damage"
    );
}

/// The bolt lives through its flash sequence and then discards itself
/// (`LightningBolt.tick`: `life = 2`, `flashes = 1..=3`).
#[test]
fn lightning_bolt_flashes_then_discards() {
    let (mut srv, _c) = boot();
    let eid = summon(&mut srv, "lightning_bolt", 6.5, 205.0, 6.5);
    assert!(srv.server.entity_of(eid).is_some(), "bolt spawned");
    // `flashes` is 1..=3 and each flash costs `1 + random(10)` ticks on
    // top of the 2-tick life, so 2 + 4*11 ticks covers the worst case.
    srv.tick_until("bolt gone", 2 + 4 * 11, |s| {
        s.entity_of(eid).is_none_or(|e| e.removed)
    });
    assert!(
        srv.server.entity_of(eid).is_none_or(|e| e.removed),
        "the bolt discarded after its last flash"
    );
}

/// `spawnFire(4)` at `Difficulty.NORMAL`: the bolt's own block catches fire
/// and the 4 extra sources roll random neighbours.
///
/// The cell is `LightningBolt.spawnFire`'s `this.blockPosition()`
/// (`LightningBolt`): `floor` of the bolt position
/// (`Entity`), **not** `getStrikePosition()`'s 1e-6
/// step-down. A bolt at y 203.0 writes y 203, so the flammable
/// support goes at y 202 with air above it.
#[test]
fn lightning_sets_fire_on_normal_difficulty() {
    let (mut srv, _c) = boot();
    // `spawnFire` needs a non-peaceful difficulty.
    srv.server.core.config.difficulty = "normal".into();
    // `setup_platform`'s surface is y = 200. Put the flammable support
    // directly under the bolt's block, y 202, so `BaseFireBlock.canSurvive`
    // accepts the fire at y 203 (where `spawnFire` writes it).
    srv.cmd("setblock 3 202 3 minecraft:grass_block");
    summon(&mut srv, "lightning_bolt", 3.5, 203.0, 3.5);
    srv.tick_n(3);
    assert_eq!(
        block_at(&srv, 3, 203, 3),
        "minecraft:fire",
        "the bolt's own block caught fire (blockPosition, not getStrikePosition)"
    );
    // The bolt itself is fire-immune in the table but never burns anyway
    // (2-tick life); the strike is what matters here.
    assert!(
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| e.kind.type_name() == "minecraft:lightning_bolt")
            .count()
            <= 1,
        "one bolt"
    );
}

/// `Difficulties.PEACEFUL`/`EASY` start no fire **from the initial strike**
/// (`LightningBolt`: only `NORMAL`/`HARD` call `spawnFire(4)`),
/// while a later flash still calls `spawnFire(0)` — that call sits outside the
/// difficulty gate.
///
/// The fire cell is the bolt's `blockPosition()`, i.e. `floor` of its
/// position (`Entity`), *not* `getStrikePosition()`
/// (the 1e-6 step-down, used only by `powerLightningRod` and the
/// copper clear). A bolt summoned at y 203.0 therefore lights y 203, never
/// y 202. Oracle probe over 100 strikes per difficulty: fire at
/// `blockPosition()` 100/100 on NORMAL, never at the strike position.
///
/// The bolt is pinned to `flashes = 1` so the flash arm is the one under test
/// and neither arm can be reached by luck of the ctor roll
/// (`flashes = random.nextInt(3) + 1`): with `flashes = 0` there is
/// no flash at all, with `flashes = 1` there is exactly one.
#[test]
fn lightning_starts_no_fire_on_easy_difficulty() {
    // Arm 1: the initial strike. `flashes = 0` removes the flash arm, so any
    // fire here would come from the gated `spawnFire(4)`.
    let (mut srv, _c) = boot();
    srv.server.core.config.difficulty = "easy".into();
    srv.cmd("setblock 3 202 3 minecraft:grass_block");
    let eid = summon(&mut srv, "lightning_bolt", 3.5, 203.0, 3.5);
    zero_flashes(&mut srv, eid);
    srv.tick_n(3);
    assert_ne!(
        block_at(&srv, 3, 203, 3),
        "minecraft:fire",
        "easy/peaceful: the initial strike starts no fire"
    );
    assert_ne!(
        block_at(&srv, 3, 202, 3),
        "minecraft:fire",
        "the support block never catches fire either"
    );

    // Control: on NORMAL the same strike does light `blockPosition()`.
    let (mut srv, _c) = boot();
    srv.server.core.config.difficulty = "normal".into();
    srv.cmd("setblock 3 202 3 minecraft:grass_block");
    let eid = summon(&mut srv, "lightning_bolt", 3.5, 203.0, 3.5);
    zero_flashes(&mut srv, eid);
    srv.tick_n(3);
    assert_eq!(
        block_at(&srv, 3, 203, 3),
        "minecraft:fire",
        "normal: the initial strike lights the bolt's own block"
    );

    // Arm 2: a flash. `LightningBolt` calls `spawnFire(0)` with
    // no difficulty test, so EASY must still allow the flash's fire.
    let (mut srv, _c) = boot();
    srv.server.core.config.difficulty = "easy".into();
    srv.cmd("setblock 3 202 3 minecraft:grass_block");
    let eid = summon(&mut srv, "lightning_bolt", 3.5, 203.0, 3.5);
    one_flash(&mut srv, eid);
    srv.tick_n(20);
    assert_eq!(
        block_at(&srv, 3, 203, 3),
        "minecraft:fire",
        "easy: a flash fires outside the difficulty gate (vanilla)"
    );
}

/// Pin `LightningBolt.flashes` to 0: the bolt never flashes, so only
/// the initial `spawnFire(4)` arm can light anything.
fn zero_flashes(srv: &mut TestServer, eid: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Lightning { flashes, .. } = &mut e.data {
            *flashes = 0;
        }
    }
}

/// Pin `flashes` to 1 so exactly one flash cycle runs — the arm
/// that calls `spawnFire(0)` regardless of difficulty.
fn one_flash(srv: &mut TestServer, eid: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Lightning { flashes, .. } = &mut e.data {
            *flashes = 1;
        }
    }
}

/// `powerLightningRod` + `LightningRodBlock.tick`: the rod under the
/// strike powers for 8 ticks and then resets.
#[test]
fn lightning_powers_a_rod_for_eight_ticks() {
    let (mut srv, _c) = boot();
    // The rod sits on the platform surface (y = 201), the bolt above it.
    srv.cmd("setblock 5 201 5 minecraft:lightning_rod");
    assert_eq!(block_at(&srv, 5, 201, 5), "minecraft:lightning_rod");
    summon(&mut srv, "lightning_bolt", 5.5, 202.0, 5.5);
    srv.tick_n(2);
    let powered = srv
        .server
        .overworld()
        .world
        .block_state(BlockPos::new(5, 201, 5))
        .property("powered")
        .map(|p| p.to_string());
    assert_eq!(powered.as_deref(), Some("true"), "the rod powered up");
    // The scheduled 8-tick reset (`scheduleTick(pos, this, 8)`).
    srv.tick_n(10);
    let powered = srv
        .server
        .overworld()
        .world
        .block_state(BlockPos::new(5, 201, 5))
        .property("powered")
        .map(|p| p.to_string());
    assert_eq!(powered.as_deref(), Some("false"), "the rod reset");
}

/// `visualOnly` bolts do no damage (`ServerLevel.spawnLightning(visualOnly)`).
#[test]
fn visual_only_bolt_spares_entities() {
    let (mut srv, _c) = boot();
    let eid = summon(&mut srv, "creeper", 2.5, 201.0, 2.5);
    srv.tick_n(3);
    let before = creeper_state(&srv, eid).expect("creeper");
    // Spawn the bolt through the runtime API with `visual_only`.
    let pos = srv.server.entity_of(eid).unwrap().pos;
    let lvl = srv.server.overworld().id;
    beichen_server::gameplay::lightning::spawn_lightning(
        &mut srv.server,
        lvl,
        mc_data::math::Vec3::new(pos.x, pos.y, pos.z),
        true,
        None,
    );
    srv.tick_n(3);
    let after = creeper_state(&srv, eid).expect("creeper");
    assert_eq!(after, before, "a visual-only bolt does nothing");
}

/// The bolt is not attackable and takes no damage
/// (`LightningBolt.hurtServer` → false, `isAttackable` → false).
#[test]
fn lightning_bolt_ignores_damage() {
    let (mut srv, _c) = boot();
    let eid = summon(&mut srv, "lightning_bolt", 6.5, 205.0, 6.5);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    let hurt = beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 100.0, None);
    assert!(!hurt, "the bolt is not a mob and cannot be hurt");
    assert!(srv.server.entity_of(eid).is_some(), "still alive");
}

/// Strike the copper cell under a bolt at (0, 201, 0): `LightningBolt.tick` reads `getStrikePosition()` = (0, 200, 0).
fn strike_copper_at_origin(srv: &mut TestServer) {
    srv.cmd("fill -2 199 -2 2 199 2 minecraft:stone");
    let lid = srv.server.player_level(srv.eid(N));
    beichen_server::gameplay::lightning::debug_spawn(
        &mut srv.server,
        lid,
        mc_data::math::Vec3::new(0.5, 201.0, 0.5),
        None,
    );
    srv.tick_n(12);
}

/// `clearCopperOnLightningStrike` (`LightningBolt`): the struck oxidized copper is set back to the
/// unaffected copper block (`WeatheringCopper.getFirst`, `setBlockAndUpdate`).
#[test]
fn a_strike_on_oxidized_copper_restores_it_to_unaffected() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 200 0 minecraft:oxidized_copper");
    strike_copper_at_origin(&mut srv);
    let lid = srv.server.player_level(srv.eid(N));
    let struck = srv.server.level(lid).world.block_state(BlockPos::new(0, 200, 0));
    assert_eq!(struck.block().name(), "minecraft:copper_block");
}

/// Waxed copper is not a `WeatheringCopper`: the strike walks from it but leaves its stage and its wax alone.
#[test]
fn a_strike_on_waxed_copper_keeps_the_wax_and_the_stage() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 200 0 minecraft:waxed_oxidized_copper");
    strike_copper_at_origin(&mut srv);
    let lid = srv.server.player_level(srv.eid(N));
    let struck = srv.server.level(lid).world.block_state(BlockPos::new(0, 200, 0));
    assert_eq!(struck.block().name(), "minecraft:waxed_oxidized_copper");
}
