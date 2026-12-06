//! The four rows the coverage pass left inert, now ported:
//!
//! - `EyeblossomBlock` (`EyeblossomBlock`): the `EYEBLOSSOM_OPEN`
//!   state machine — randomTick swaps to the twin + the long switch sound and
//!   schedules nearby same flowers; tick plays the short sound;
//! - `SporeBlossomBlock.canSurvive` and
//!   `HangingRootsBlock.canSurvive`/`updateShape`: a lost ceiling
//!   pops the block to air, a sturdy ceiling keeps it.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::misc;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "RowBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn set_time(srv: &mut TestServer, time: i64) {
    srv.server.overworld_mut().world.level_dat.time_of_day = time;
}

/// `EyeblossomBlock.randomTick` at night opens the closed flower
/// (`EYEBLOSSOM_OPEN` true for ticks 12600..=23400).
#[test]
fn closed_eyeblossom_opens_at_night() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let pos = BlockPos::new(2, 201, 0);
    let _ = srv.cmd("setblock 2 200 0 minecraft:grass_block");
    let _ = srv.cmd("setblock 2 201 0 minecraft:closed_eyeblossom");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:closed_eyeblossom");

    // Midnight (18000) — `EYEBLOSSOM_OPEN` is true.
    set_time(&mut srv, 18000);
    let st = state_at(&srv, pos);
    misc::eyeblossom_random_tick(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    assert_eq!(
        state_at(&srv, pos).block().name(),
        "minecraft:open_eyeblossom",
        "the flower opens at night"
    );

    // Daylight (1000) closes it again.
    set_time(&mut srv, 1000);
    let st = state_at(&srv, pos);
    misc::eyeblossom_random_tick(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    assert_eq!(
        state_at(&srv, pos).block().name(),
        "minecraft:closed_eyeblossom",
        "the flower closes by day"
    );
}

/// A flower whose state already matches the attribute is left alone.
#[test]
fn eyeblossom_matching_the_time_is_untouched() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let pos = BlockPos::new(4, 201, 0);
    let _ = srv.cmd("setblock 4 200 0 minecraft:grass_block");
    let _ = srv.cmd("setblock 4 201 0 minecraft:open_eyeblossom");
    set_time(&mut srv, 18000); // night: open is correct
    let st = state_at(&srv, pos);
    misc::eyeblossom_random_tick(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:open_eyeblossom");
}

/// `SporeBlossomBlock.canSurvive`/`updateShape`: a ceiling support
/// keeps it, removing the ceiling pops it to air.
#[test]
fn spore_blossom_needs_a_ceiling() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let pos = BlockPos::new(6, 201, 0);
    let _ = srv.cmd("setblock 6 202 0 minecraft:stone");
    let _ = srv.cmd("setblock 6 201 0 minecraft:spore_blossom");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:spore_blossom");
    let st = state_at(&srv, pos);
    let survives = beichen_world::blocks::can_survive_state(
        &mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD),
        st,
        pos,
    );
    assert!(survives, "a stone ceiling supports the blossom");
    // Remove the ceiling, then run the UP shape update.
    let _ = srv.cmd("setblock 6 202 0 minecraft:air");
    let state = state_at(&srv, pos);
    let next = beichen_world::blocks::update_shape(
        &mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD),
        pos,
        state,
        beichen_world::blocks::dir::UP,
        BlockPos::new(pos.x, pos.y + 1, pos.z),
        BlockState::AIR,
    );
    assert_eq!(next.block().name(), "minecraft:air", "a lost ceiling pops it");
}

/// `HangingRootsBlock.canSurvive`/`updateShape`: same ceiling rule,
/// waterlogged or not.
#[test]
fn hanging_roots_need_a_ceiling() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let pos = BlockPos::new(8, 201, 0);
    let _ = srv.cmd("setblock 8 202 0 minecraft:stone");
    let _ = srv.cmd("setblock 8 201 0 minecraft:hanging_roots");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:hanging_roots");
    let st = state_at(&srv, pos);
    let survives = beichen_world::blocks::can_survive_state(
        &mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD),
        st,
        pos,
    );
    assert!(survives, "a stone ceiling supports the roots");
    let _ = srv.cmd("setblock 8 202 0 minecraft:air");
    let state = state_at(&srv, pos);
    let next = beichen_world::blocks::update_shape(
        &mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD),
        pos,
        state,
        beichen_world::blocks::dir::UP,
        BlockPos::new(pos.x, pos.y + 1, pos.z),
        BlockState::AIR,
    );
    assert_eq!(next.block().name(), "minecraft:air", "a lost ceiling pops it");
}

/// `MultifaceBlock`'s face model (`multiface.rs`): the six direction properties
/// are independent, so a resin clump can carry any subset.
#[test]
fn multiface_reports_and_adds_faces() {
    let base = mc_data::block::Block::from_name("minecraft:resin_clump")
        .expect("resin_clump")
        .default_state();
    // A fresh clump has no faces.
    for face in 0..6u8 {
        assert!(!beichen_world::multiface::has_face(base, face), "face {face} clear");
    }
    let one = beichen_world::multiface::add_face(base, 1);
    assert!(beichen_world::multiface::has_face(one, 1));
    for face in [0u8, 2, 3, 4, 5] {
        assert!(!beichen_world::multiface::has_face(one, face), "face {face} still clear");
    }
}
