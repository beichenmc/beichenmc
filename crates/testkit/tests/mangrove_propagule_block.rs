//! `MangrovePropaguleBlock` (`MangrovePropaguleBlock`) over
//! `SaplingBlock` + `SimpleWaterloggedBlock`:
//! - `getStateForPlacement`: the placed propagule arrives fully
//!   grown (`AGE = 4`) and waterlogs into a water source cell;
//! - `randomTick`: hanging cycles `AGE` up one per tick until 4,
//!   standing rolls 1/7 for `advanceTree` (no brightness gate);
//! - `canSurvive`/`updateShape`: hanging needs
//!   `#supports_hanging_mangrove_propagule` (mangrove leaves) above,
//!   standing `#supports_mangrove_propagule` below — else the cell pops to
//!   air (`VegetationBlock.updateShape`, `VegetationBlock`);
//! - bonemeal: hanging grows `AGE`, standing defers to
//!   `SaplingBlock` (tree growth).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "PropaguleBot";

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

fn propagule(stage: u32, age: u32, hanging: bool) -> BlockState {
    named("minecraft:mangrove_propagule")
        .with_property("stage", &stage.to_string())
        .unwrap()
        .with_property("age", &age.to_string())
        .unwrap()
        .with_property("hanging", if hanging { "true" } else { "false" })
        .unwrap()
        .with_property("waterlogged", "false")
        .unwrap()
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

#[test]
fn placing_a_propagule_arrives_fully_grown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let floor = BlockPos::new(2, 200, 0);
    let cell = BlockPos::new(2, 201, 0);
    set(&mut srv, floor, named("minecraft:mud"));
    srv.give(N, "mangrove_propagule", 1);
    c.place(&mut srv, floor, 1);
    c.sync(&mut srv, 2);
    let state = state_at(&srv, cell);
    assert_eq!(state.block().name(), "minecraft:mangrove_propagule", "the propagule lands");
    // `getStateForPlacement` (`MangrovePropaguleBlock`).
    assert_eq!(state.property("age"), Some("4"), "a placed propagule is fully grown");
    assert_eq!(state.property("hanging"), Some("false"), "a placed propagule stands");
}

#[test]
fn random_ticks_grow_hanging_and_advance_standing() {
    let (mut srv, _c) = boot();
    let cell = BlockPos::new(2, 201, 0);

    // Hanging under mangrove leaves: one `AGE` step per random tick until 4
    // .
    set(&mut srv, BlockPos::new(2, 202, 0), named("minecraft:mangrove_leaves"));
    set(&mut srv, cell, propagule(0, 0, true));
    for want in 1..=4u32 {
        random_tick(&mut srv, cell);
        assert_eq!(age_at(&srv, cell), want, "hanging age steps one per tick");
    }
    random_tick(&mut srv, cell);
    assert_eq!(age_at(&srv, cell), 4, "fully grown hanging propagules hold");

    // Standing on mud: `random.nextInt(7) == 0` → `advanceTree` cycles
    // `STAGE` 0 → 1 ( + `SaplingBlock.advanceTree`).
    set(&mut srv, BlockPos::new(4, 200, 0), named("minecraft:mud"));
    let stand = BlockPos::new(4, 201, 0);
    set(&mut srv, stand, propagule(0, 4, false));
    for _ in 0..500 {
        random_tick(&mut srv, stand);
        if state_at(&srv, stand).property("stage") == Some("1") {
            break;
        }
    }
    assert_eq!(
        state_at(&srv, stand).property("stage"),
        Some("1"),
        "a standing propagule advances its stage"
    );
}

#[test]
fn hanging_needs_leaves_above_and_standing_needs_soil_below() {
    let (mut srv, _c) = boot();
    let leaves = BlockPos::new(2, 202, 0);
    let hang = BlockPos::new(2, 201, 0);
    let floor = BlockPos::new(4, 200, 0);
    let stand = BlockPos::new(4, 201, 0);
    set(&mut srv, leaves, named("minecraft:mangrove_leaves"));
    set(&mut srv, hang, propagule(0, 0, true));
    set(&mut srv, floor, named("minecraft:mud"));
    set(&mut srv, stand, propagule(0, 4, false));
    let level = srv.server.overworld().id;
    let hang_state = state_at(&srv, hang);
    let stand_state = state_at(&srv, stand);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            beichen_world::blocks::can_survive_state(&ctx, hang_state, hang),
            "hanging survives under leaves"
        );
        assert!(
            beichen_world::blocks::can_survive_state(&ctx, stand_state, stand),
            "standing survives on mud"
        );
    }
    // Remove the leaves / swap the mud — `updateShape` pops both.
    set(&mut srv, leaves, BlockState::AIR);
    set(&mut srv, floor, named("minecraft:stone"));
    for (pos, state) in [(hang, hang_state), (stand, stand_state)] {
        let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
        let above_state = state_at(&srv, above);
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            pos,
            state,
            0,
            above,
            above_state,
        );
        assert_eq!(out.block().name(), "minecraft:air", "the propagule pops at {pos:?}");
    }
}

#[test]
fn bonemeal_grows_hanging_age_and_rejects_a_full_one() {
    let (mut srv, _c) = boot();
    let leaves = BlockPos::new(2, 202, 0);
    let hang = BlockPos::new(2, 201, 0);
    set(&mut srv, leaves, named("minecraft:mangrove_leaves"));
    set(&mut srv, hang, propagule(0, 0, true));
    let level = srv.server.overworld().id;

    // `performBonemeal`: hanging cycles `AGE` deterministically.
    assert!(
        beichen_server::gameplay::bonemeal::grow_crop(&mut srv.server, level, hang),
        "a young hanging propagule is a bonemeal target"
    );
    assert_eq!(age_at(&srv, hang), 1, "bonemeal grows the hanging age");
    // `isValidBonemealTarget`: fully grown hanging is not.
    set(&mut srv, hang, propagule(0, 4, true));
    assert!(
        !beichen_server::gameplay::bonemeal::grow_crop(&mut srv.server, level, hang),
        "a fully grown hanging propagule is not a target"
    );
    assert_eq!(age_at(&srv, hang), 4);
}
