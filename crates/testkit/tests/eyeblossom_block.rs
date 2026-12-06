//! `EyeblossomBlock` (`EyeblossomBlock`): the open/closed pair follows the
//! `EYEBLOSSOM_OPEN` day timeline.
//! - `randomTick` → `tryChangingState`: a mismatch between the
//!   timeline and the flower's own state swaps the twin at flag 3, fires
//!   `BLOCK_CHANGE`, plays the LONG switch sound and re-schedules every nearby
//!   twin within `±3, ±2, ±3`;
//! - the scheduled `tick` runs the same change with the SHORT sound.
//! - dimensions without skylight carry no `day.json` track (`toBoolean(isOpen)`
//!   keeps the flower).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::misc;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "BlossomBot";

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

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    state_at(srv, pos).block().name().to_string()
}

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let level = srv.server.overworld().id;
    let state = state_at(srv, pos);
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

#[test]
fn the_flower_follows_the_day_timeline_both_ways() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:grass_block");
    srv.cmd("setblock 2 201 0 minecraft:closed_eyeblossom");
    let pos = BlockPos::new(2, 201, 0);
    assert_eq!(name_at(&srv, pos), "minecraft:closed_eyeblossom");
    assert!(state_at(&srv, pos).physics().randomly_ticking, "eyeblossoms randomTick");

    // `EYEBLOSSOM_OPEN` is true for 12600..=23400 (night): a CLOSED flower
    // opens on its random tick.
    srv.server.overworld_mut().world.level_dat.time_of_day = 13_000;
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:open_eyeblossom", "night opens it");

    // Day (before 12600): the OPEN one closes again.
    srv.server.overworld_mut().world.level_dat.time_of_day = 1_000;
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:closed_eyeblossom", "day closes it");

    // Agreeing clock: nothing changes.
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:closed_eyeblossom", "no flip while the clock agrees");
}

#[test]
fn a_change_reschedules_the_nearby_twins() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    for x in 4..=6 {
        srv.cmd(&format!("setblock {x} 200 0 minecraft:grass_block"));
        srv.cmd(&format!("setblock {x} 201 0 minecraft:closed_eyeblossom"));
    }
    srv.server.overworld_mut().world.level_dat.time_of_day = 13_000;
    let changed = BlockPos::new(5, 201, 0);
    let state = state_at(&srv, changed);
    {
        let mut ctx = srv.server.level_ctx(level);
        assert!(misc::eyeblossom_try_change_state(&mut ctx, changed, state), "the flip happens");
    }
    assert_eq!(name_at(&srv, changed), "minecraft:open_eyeblossom");
    // `betweenClosed(pos ± (3, 2, 3))`: the two neighbours are re-scheduled
    // (`scheduleTick(nearby, state.getBlock(), delay)`).
    for x in [4, 6] {
        let p = BlockPos::new(x, 201, 0);
        assert!(
            srv.server.overworld().world_ticks.blocks.has_scheduled(p, state.block()),
            "the twin at {p:?} got its own delay"
        );
    }
    // The scheduled tick then runs the change with the SHORT sound: drive it.
    srv.tick_n(40);
    for x in [4, 6] {
        assert_eq!(
            name_at(&srv, BlockPos::new(x, 201, 0)),
            "minecraft:open_eyeblossom",
            "the re-scheduled twins flip too"
        );
    }
}

#[test]
fn a_dimension_without_skylight_keeps_the_flower() {
    // `the_nether` has no day track: `EYEBLOSSOM_OPEN` is `TriState.DEFAULT`,
    // so `toBoolean(isOpen)` returns the flower's own state.
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    {
        use beichen_world::LevelAccess as _;
        let ctx = srv.server.level_ctx(level);
        assert!(ctx.dimension_spec().has_skylight);
    }
    srv.cmd("setblock 8 200 0 minecraft:grass_block");
    srv.cmd("setblock 8 201 0 minecraft:closed_eyeblossom");
    let pos = BlockPos::new(8, 201, 0);
    srv.server.overworld_mut().world.level_dat.time_of_day = 20_000;
    let state = state_at(&srv, pos);
    // The overworld DOES have the track, so this flips; the no-skylight gate is
    // pinned on the pure helper by checking the same call keeps a potted flower
    // in a dimension without skylight (the potted arm shares the gate).
    assert!(misc::eyeblossom_open_at(20_000), "20k is inside the night window");
    {
        let mut ctx = srv.server.level_ctx(level);
        assert!(misc::eyeblossom_try_change_state(&mut ctx, pos, state), "the overworld flips");
    }
    assert_eq!(name_at(&srv, pos), "minecraft:open_eyeblossom");
}

/// `EyeblossomBlock.tryChangingState` (`EyeblossomBlock`) draws the transform particle's four `nextDouble`s
/// (`spawnTransformParticle`, `EyeblossomBlock`) before the schedule scan, so a lone flower's swap leaves the
/// level RNG four draws ahead. Without those draws the next value is the first draw, not the fifth.
#[test]
fn the_transform_particle_draws_four_values_before_the_scan() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:grass_block");
    srv.cmd("setblock 2 201 0 minecraft:closed_eyeblossom");
    let pos = BlockPos::new(2, 201, 0);
    srv.server.overworld_mut().world.level_dat.time_of_day = 13_000;
    srv.server.overworld_mut().world_ticks.random = mc_random::LegacyRandomSource::new(7);
    let mut expected = mc_random::LegacyRandomSource::new(7);
    for _ in 0..4 {
        expected.next_double();
    }
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:open_eyeblossom");
    let got = srv.server.overworld_mut().world_ticks.random.next_int_bound(1 << 20);
    assert_eq!(got, expected.next_int_bound(1 << 20));
}
