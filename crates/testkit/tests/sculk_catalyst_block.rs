//! `SculkCatalystBlock` + `SculkCatalystBlockEntity` — a mob dying near a
//! catalyst blooms it, and the sculk spreader starts at the death site.
//!
//! Traced chain (the platform top is stone at y 200; the catalyst sits at
//! (0,201,0), the skeleton dies at (3.5,201,0.5)):
//!   1. the death posts `ENTITY_DIE` from `mobs::die`; the catalyst listens
//!      within 8 blocks (`SculkCatalystBlockEntity`),
//!      and the first hit consumes the experience (`LivingEntity`);
//!   2. the catalyst blooms: PULSE on (`bloom`);
//!   3. the experience becomes cursors at `containing(sourcePos + (0, 0.5, 0))`
//!      = (3,201,0), the death cell, not the catalyst;
//!   4. the first cursor update is `DEFAULT.attemptSpreadVein` with null
//!      facings: the same-space spreader places a vein on the air cell at
//!      (3,201,0), facing down onto the stone (`SculkSpreader`,
//!      `SculkBehaviour`, `SculkVeinBlock.canAttachTo`).
//!
//! A skeleton is used because `/summon zombie` rolls a random baby
//! (`Zombie.finalizeSpawn`), and an adult keeps `shouldDropExperience`
//! deterministic (`LivingEntity`). Nothing else in the chain
//! draws a random number before the vein is placed.

use beichen_server::gameplay::{health, mobs};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelAccess as _;
use beichen_world::update::flags;
use mc_data::block::Block;
use mc_data::math::BlockPos;

const N: &str = "CatalystBot";
const CATALYST: BlockPos = BlockPos::new(0, 201, 0);
/// The skeleton's death cell (`containing(3.5, 201, 0.5)`), where the cursors start.
const DEATH_CELL: BlockPos = BlockPos::new(3, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -6.5, 201.0, 0.5);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let catalyst = Block::from_name("minecraft:sculk_catalyst").expect("catalyst").default_state();
        ctx.set_block(CATALYST, catalyst, flags::UPDATE_ALL);
    }
    (srv, c)
}

fn block_name(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

fn bloom(srv: &TestServer) -> Option<&'static str> {
    srv.server.overworld().world.block_state(CATALYST).property("bloom")
}

/// Summon an adult skeleton and return its eid (the `lightning.rs` helper's
/// pattern).
fn summon_skeleton(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`: a plain skeleton rolls armour, a bow and
    // enchantments (`AbstractSkeleton`), which change its health
    // budget and drops around the catalyst kill.
    srv.summon_plain("minecraft:skeleton", x, y, z)
}

/// A player attack kills the skeleton (`mobs::hurt_mob` → `mobs::die`).
fn kill_skeleton_near_catalyst(srv: &mut TestServer, player: i32) {
    let mob = summon_skeleton(srv, 3.5, 201.0, 0.5);
    let src = health::mk_simple_source("minecraft:player_attack");
    assert!(mobs::hurt_mob(&mut srv.server, mob, &src, 100.0, Some(player)), "the skeleton takes the killing blow");
}

#[test]
fn mob_death_near_a_catalyst_blooms_it_and_sculk_spreads_from_the_death_cell() {
    let (mut srv, _client) = boot();
    let player = srv.eid(N);
    assert_eq!(block_name(&srv, DEATH_CELL), "minecraft:air");

    kill_skeleton_near_catalyst(&mut srv, player);

    // The catalyst blooms on the death (`CatalystListener.bloom`).
    assert_eq!(bloom(&srv), Some("true"), "the catalyst blooms on a mob death nearby");
    // The experience became cursors (`addCursors`).
    let cursors = srv
        .server
        .overworld()
        .world
        .sculk_catalysts
        .iter()
        .map(|(_, c)| c.cursors.len())
        .sum::<usize>();
    assert!(cursors > 0, "the mob's experience must seed the catalyst's spreader");

    // Sculk appears under the death cell: the stone at (3,200,0) becomes sculk
    // and veins hang off the stone beside it (`SculkVeinBlock`/`SculkBlock`
    // spread). Both are observed within 20 ticks.
    let floor = BlockPos::new(3, 200, 0);
    let beside = BlockPos::new(2, 201, 0);
    let mut ticks = 0;
    while !(block_name(&srv, floor) == "minecraft:sculk" && block_name(&srv, beside) == "minecraft:sculk_vein")
        && ticks < 20
    {
        srv.tick();
        ticks += 1;
    }
    assert_eq!(block_name(&srv, floor), "minecraft:sculk", "sculk must appear under the death cell");
    assert_eq!(block_name(&srv, beside), "minecraft:sculk_vein", "a vein must spread beside the death cell");
    let vein = srv.server.overworld().world.block_state(beside);
    assert_eq!(vein.property("down"), Some("true"), "the vein hangs off the stone below");
}

#[test]
fn bloom_pulse_clears_after_eight_ticks() {
    let (mut srv, _client) = boot();
    let player = srv.eid(N);
    kill_skeleton_near_catalyst(&mut srv, player);
    assert_eq!(bloom(&srv), Some("true"));
    // `level.scheduleTick(pos, state.getBlock(), 8)` → PULSE off.
    for _ in 0..12 {
        srv.tick();
    }
    assert_eq!(bloom(&srv), Some("false"), "PULSE_TICKS = 8 then the bloom clears");
}

