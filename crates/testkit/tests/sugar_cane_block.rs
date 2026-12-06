//! `SugarCaneBlock` (`SugarCaneBlock`):
//! - `randomTick` (`SugarCaneBlock`) — no roll: while the cell
//!   above is empty and the column is under 3 tall, `AGE` steps 0→15
//!   (flag 260) and age 15 plants the next cane above (`setBlockAndUpdate`)
//!   and resets to 0.
//! - `canSurvive`: cane below, or a `supports_sugar_cane` cell
//!   below with `supports_sugar_cane_adjacently` water (fluid tag —
//!   waterlogged included — or the frosted-ice block tag) beside it.
//! - `updateShape` schedules the delay-1 support tick;
//!   `tick` destroys with drops (`tick_scheduled`'s
//!   `BelowSturdy` arm).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "CaneBot";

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

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = state_at(srv, pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").unwrap_or("0").parse().unwrap()
}

/// Sand at `(x, 201, 0)` with water beside it and a cane on top.
fn plant_cane(srv: &mut TestServer, x: i32) -> BlockPos {
    // The stone platform floor at y=200 is already there.
    set(srv, BlockPos::new(x, 201, 0), named("minecraft:sand"));
    set(srv, BlockPos::new(x, 201, 1), named("minecraft:water"));
    let cane = BlockPos::new(x, 202, 0);
    set(srv, cane, named("minecraft:sugar_cane"));
    cane
}

#[test]
fn random_tick_climbs_the_age_ladder_and_caps_at_three() {
    let (mut srv, _c) = boot();

    // 1 tall: `AGE` climbs 0→15 one step per random tick.
    let bottom = plant_cane(&mut srv, 2);
    for age in 0..15u32 {
        assert_eq!(age_at(&srv, bottom), age, "age starts at {age}");
        random_tick(&mut srv, bottom);
    }
    assert_eq!(age_at(&srv, bottom), 15, "age steps one at a time");

    // Age 15 plants the next cane above and resets.
    random_tick(&mut srv, bottom);
    let mid = BlockPos::new(2, 203, 0);
    assert_eq!(state_at(&srv, mid).block().name(), "minecraft:sugar_cane", "plants above");
    assert_eq!(age_at(&srv, bottom), 0, "the planted-from block resets");

    // A blocked top never grows (`isEmptyBlock(pos.above())`).
    let blocked_before = age_at(&srv, bottom);
    for _ in 0..20 {
        random_tick(&mut srv, bottom);
    }
    assert_eq!(age_at(&srv, bottom), blocked_before, "no growth under a full top");

    // 2 tall: the top climbs and plants a third block.
    for age in 0..15u32 {
        assert_eq!(age_at(&srv, mid), age);
        random_tick(&mut srv, mid);
    }
    random_tick(&mut srv, mid);
    let top = BlockPos::new(2, 204, 0);
    assert_eq!(state_at(&srv, top).block().name(), "minecraft:sugar_cane", "second plant");
    assert_eq!(age_at(&srv, mid), 0);

    // 3 tall: `height < 3` stops the column for good.
    for _ in 0..50 {
        random_tick(&mut srv, top);
    }
    assert_eq!(state_at(&srv, BlockPos::new(2, 205, 0)).block().name(), "minecraft:air", "3 is the cap");
    assert_eq!(age_at(&srv, top), 0, "a capped cane keeps its age");
}

#[test]
fn survives_on_cane_or_on_supported_soil_with_adjacent_water() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;

    // Cane over cane always survives.
    let bottom = plant_cane(&mut srv, 2);
    random_tick(&mut srv, bottom);
    let mid = BlockPos::new(2, 203, 0);
    let mid_state = state_at(&srv, mid);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(beichen_world::blocks::can_survive_state(&ctx, mid_state, mid), "cane on cane");
    }

    // Soil below with adjacent water (`supports_sugar_cane` +
    // `supports_sugar_cane_adjacently`).
    set(&mut srv, BlockPos::new(4, 201, 0), named("minecraft:sand"));
    set(&mut srv, BlockPos::new(4, 201, 1), named("minecraft:water"));
    set(&mut srv, BlockPos::new(4, 202, 0), named("minecraft:sugar_cane"));
    let state = state_at(&srv, BlockPos::new(4, 202, 0));
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            beichen_world::blocks::can_survive_state(&ctx, state, BlockPos::new(4, 202, 0)),
            "sand + water holds"
        );
    }

    // The frosted-ice block tag is the other `supports_sugar_cane_adjacently`
    // member (26.2 data).
    set(&mut srv, BlockPos::new(6, 201, 0), named("minecraft:sand"));
    set(&mut srv, BlockPos::new(6, 201, 1), named("minecraft:frosted_ice"));
    set(&mut srv, BlockPos::new(6, 202, 0), named("minecraft:sugar_cane"));
    let state = state_at(&srv, BlockPos::new(6, 202, 0));
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            beichen_world::blocks::can_survive_state(&ctx, state, BlockPos::new(6, 202, 0)),
            "frosted ice beside the soil holds"
        );
    }

    // Dry soil: no survival; the delayed support tick destroys with drops
    // (`updateShape` → `tick`).
    set(&mut srv, BlockPos::new(8, 201, 0), named("minecraft:sand"));
    set(&mut srv, BlockPos::new(8, 202, 0), named("minecraft:sugar_cane"));
    let pos = BlockPos::new(8, 202, 0);
    let state = state_at(&srv, pos);
    let floor = BlockPos::new(8, 201, 0);
    let floor_state = state_at(&srv, floor);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(!beichen_world::blocks::can_survive_state(&ctx, state, pos), "dry sand does not hold");
    }
    {
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            pos,
            state,
            0,
            floor,
            floor_state,
        );
        assert_eq!(out.block().name(), "minecraft:sugar_cane", "updateShape schedules, it does not pop");
    }
    {
        beichen_world::blocks::tick_scheduled(&mut srv.server.level_ctx(level), pos, state);
    }
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air", "the support tick destroys it");
}
