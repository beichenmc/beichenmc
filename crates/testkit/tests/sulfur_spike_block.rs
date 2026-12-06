//! `SulfurSpikeBlock` (`SulfurSpikeBlock`) over the shared
//! `SpeleothemBlock` (`SpeleothemBlock`, B4 C3):
//! - `getStateForPlacement` (`SpeleothemBlock`): the tip
//!   direction (`calculateTipDirection`) and thickness
//!   (`calculateSpeleothemThickness`);
//! - `updateShape` thickness recompute + the support-loss
//!   fall schedule and `tick` the stalagmite pop / the
//!   `spawnFallingStalactite` vein (tip
//!   `setHurtsEntities(1.0F * size, 40)`);
//! - `growStalactiteOrStalagmiteIfPossible` with
//!   `SulfurSpikeBlock.getMaxGrowthLength` 2 (`SulfurSpikeBlock`)
//!   over `canGrow`'s sulfur gate (`SpeleothemBlock`).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{dripstone, PlaceContext};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "SpikeBot";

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

fn spike(dir: &str, thickness: &str) -> BlockState {
    named("minecraft:sulfur_spike")
        .with_property("vertical_direction", dir)
        .unwrap()
        .with_property("thickness", thickness)
        .unwrap()
        .with_property("waterlogged", "false")
        .unwrap()
}

/// A `PlaceContext` looking down at `pos` (tip direction UP).
fn place_ctx(pos: BlockPos) -> PlaceContext {
    PlaceContext {
        pos,
        clicked_pos: pos,
        replacing_clicked: true,
        clicked_face: beichen_world::blocks::dir::UP,
        cursor: (0.5, 1.0, 0.5),
        yaw: 0.0,
        x_rot: 45.0,
        item: mc_data::item::Item::from_name("minecraft:sulfur_spike").expect("item"),
        block: Block::from_name("minecraft:sulfur_spike").expect("block"),
        secondary_use: true,
    }
}

#[test]
fn placement_picks_the_tip_direction_and_the_thickness() {
    let (mut srv, _c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, floor, named("minecraft:stone"));
    let level = srv.server.overworld().id;
    let placed = {
        let ctx = &mut srv.server.level_ctx(level);
        dripstone::speleothem_place(ctx, named("minecraft:sulfur_spike"), &place_ctx(pos)).expect("placement")
    };
    // `getNearestLookingVerticalDirection().getOpposite()`:
    // looking down places a stalagmite tip.
    assert_eq!(placed.property("vertical_direction"), Some("up"), "tip up on the floor");
    assert_eq!(placed.property("thickness"), Some("tip"), "a lone cell is a TIP");
    let (floor_ok, air_ok) = {
        let ctx = &srv.server.level_ctx(level);
        (
            dripstone::speleothem_survives(ctx, placed, pos),
            dripstone::speleothem_survives(ctx, placed, BlockPos::new(2, 205, 0)),
        )
    };
    assert!(floor_ok, "canSurvive over stone");
    assert!(!air_ok, "no support in the air");
}

#[test]
fn update_shape_recomputes_the_thickness_down_the_column() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:stone"));
    set(&mut srv, pos, spike("up", "tip"));
    // A second cell stacked on the tip: the lower one becomes `frustum`
    // (`calculateSpeleothemThickness`).
    set(&mut srv, BlockPos::new(2, 202, 0), spike("up", "tip"));
    let level = srv.server.overworld().id;
    let lower = srv.server.overworld().world.block_state(pos);
    let next = {
        let ctx = &mut srv.server.level_ctx(level);
        beichen_world::blocks::update_shape(ctx, pos, lower, 1, pos, lower)
    };
    assert_eq!(next.property("thickness"), Some("frustum"), "the tip under a tip becomes a FRUSTUM");
}

#[test]
fn an_unsupported_stalagmite_pops_with_drops() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    // Float it: the harness world has a floor at y=200.
    set(&mut srv, BlockPos::new(2, 200, 0), BlockState::AIR);
    set(&mut srv, pos, spike("up", "tip"));
    let level = srv.server.overworld().id;
    // `SpeleothemBlock.tick`: a stalagmite that cannot
    // survive is destroyed with drops.
    let state = srv.server.overworld().world.block_state(pos);
    {
        let ctx = &mut srv.server.level_ctx(level);
        dripstone::speleothem_tick(ctx, pos, state);
    }
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air", "the floating stalagmite pops");
}

#[test]
fn the_vein_falls_with_the_hurting_tip() {
    let (mut srv, mut c) = boot();
    // A one-cell free-hanging stalactite tip under a sulfur block.
    let pos = BlockPos::new(2, 202, 0);
    set(&mut srv, BlockPos::new(2, 203, 0), named("minecraft:sulfur"));
    set(&mut srv, pos, spike("down", "tip"));
    let level = srv.server.overworld().id;
    let state = srv.server.overworld().world.block_state(pos);
    assert!(dripstone::is_free_hanging_stalactite(state), "the tip hangs free");
    {
        let ctx = &mut srv.server.level_ctx(level);
        dripstone::speleothem_tick(ctx, pos, state);
    }
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air", "the cell is cleared for the fall");
    c.sync(&mut srv, 2);
    // `setHurtsEntities(1.0F * size, 40)`: one tip cell →
    // `size = max(1, 6) = 6`.
    let falls: Vec<(f32, i32, bool)> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:falling_block" && !e.removed)
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::FallingBlock {
                fall_damage_per_dist,
                max_damage,
                hurt_entities,
                ..
            } => Some((*fall_damage_per_dist, *max_damage, *hurt_entities)),
            _ => None,
        })
        .collect();
    assert_eq!(falls, vec![(6.0, 40, true)], "the falling tip carries setHurtsEntities(6.0, 40)");
}

#[test]
fn growth_extends_the_tip_toward_air() {
    let (mut srv, _c) = boot();
    // The sulfur block the spike grows on (`canGrow`) with a
    // free-hanging tip below it.
    set(&mut srv, BlockPos::new(2, 203, 0), named("minecraft:sulfur"));
    let pos = BlockPos::new(2, 202, 0);
    set(&mut srv, pos, spike("down", "tip"));
    let level = srv.server.overworld().id;
    let state = srv.server.overworld().world.block_state(pos);
    // `growStalactiteOrStalagmiteIfPossible` with
    // `random.nextBoolean() == true` → `grow(tipPos, DOWN)`.
    {
        let ctx = &mut srv.server.level_ctx(level);
        dripstone::grow_stalactite_or_stalagmite(ctx, state, pos, true);
    }
    let grown = state_at(&srv, BlockPos::new(2, 201, 0));
    assert_eq!(grown.block().name(), "minecraft:sulfur_spike", "a new tip cell grows below");
    assert_eq!(grown.property("thickness"), Some("tip"), "grown as a TIP");
    assert_eq!(grown.property("vertical_direction"), Some("down"), "still hanging downward");
}
