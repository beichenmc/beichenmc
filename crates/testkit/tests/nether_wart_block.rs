//! `NetherWartBlock` (`minecraft:nether_wart`) — the nether wart crop over
//! `VegetationBlock`:
//! - `randomTick` (`NetherWartBlock`): `age < 3` and a 1/10 roll
//!   (`random.nextInt(10) == 0`) step `AGE` up one (`setBlock(..., 2)`);
//!   `isRandomlyTicking` is the per-state `randomly_ticking`
//!   data flag.
//! - `mayPlaceOn` (`NetherWartBlock`) over
//!   `VegetationBlock.canSurvive` (`VegetationBlock`):
//!   `#minecraft:supports_nether_wart` below (soul sand only) — no light
//!   gate.
//! - `VegetationBlock.updateShape`: air as soon as the support
//!   below is gone.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "WartBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn wart(age: u32) -> BlockState {
    named("minecraft:nether_wart").with_property("age", &age.to_string()).unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = state_at(srv, pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").unwrap_or("0").parse().unwrap()
}

#[test]
fn random_tick_grows_the_age_a_step_at_a_time_and_stops_at_three() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 200, 0);
    let cell = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:soul_sand"));
    set(&mut srv, cell, wart(0));

    // `random.nextInt(10) == 0` (`NetherWartBlock`): a growth step
    // is due well inside 500 random ticks (p(no step) ~ 1e-22).
    for age in 0..3u32 {
        for _ in 0..500 {
            random_tick(&mut srv, cell);
            if age_at(&srv, cell) != age {
                break;
            }
        }
        assert_eq!(age_at(&srv, cell), age + 1, "age {age} grows to {} one step", age + 1);
    }

    // `isRandomlyTicking` (age < 3) + the `age < 3` guard in the
    // body: full-grown wart never grows further.
    assert_eq!(age_at(&srv, cell), 3);
    for _ in 0..50 {
        random_tick(&mut srv, cell);
    }
    assert_eq!(age_at(&srv, cell), 3, "age 3 is the cap");
}

#[test]
fn survives_on_soul_sand_only_and_pops_when_the_support_is_gone() {
    let (mut srv, _c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    let cell = BlockPos::new(2, 201, 0);
    let level = srv.server.overworld().id;

    // `mayPlaceOn` (`NetherWartBlock`): soul sand holds, stone
    // does not (`VegetationBlock.canSurvive`).
    set(&mut srv, floor, named("minecraft:soul_sand"));
    set(&mut srv, cell, wart(0));
    let cell_state = state_at(&srv, cell);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            beichen_world::blocks::can_survive_state(&ctx, cell_state, cell),
            "wart survives on soul sand"
        );
    }
    set(&mut srv, floor, named("minecraft:stone"));
    let cell_state = state_at(&srv, cell);
    let floor_state = state_at(&srv, floor);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            !beichen_world::blocks::can_survive_state(&ctx, cell_state, cell),
            "wart cannot survive on stone"
        );
        // `VegetationBlock.updateShape` — air on the neighbour
        // change that removed the support.
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            cell,
            cell_state,
            0,
            floor,
            floor_state,
        );
        assert_eq!(out.block().name(), "minecraft:air", "the wart pops");
    }
}
