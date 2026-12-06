//! `MultifaceBlock` placement rules (`MultifaceBlock`), the last piece the
//! glow lichen, the sculk vein and the resin clump share:
//! - `getStateForPlacement`: the nearest looking direction with a
//!   free face that attaches (`canAttachTo`) wins; the face property
//!   turns on; a water source cell starts waterlogged; the cell's
//!   existing multiface state is extended (`oldState.is(this)`);
//! - `canSurvive`: at least one face, every set face attached;
//! - `canBeReplaced`: the same item replaces while a face is free.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{dir, state_for_placement, PlaceContext};
use beichen_world::multiface;
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;

const N: &str = "LichenBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

#[test]
fn lichen_placed_against_a_stone_side_takes_that_face_and_attaches() {
    let (mut srv, mut c) = boot();
    let wall = BlockPos::new(2, 201, 0);
    set(&mut srv, wall, named("minecraft:stone"));
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "glow_lichen", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "glow_lichen");
    // Click the wall's east side: the lichen lands east of it and its west face attaches.
    c.place(&mut srv, wall, dir::EAST);
    c.sync(&mut srv, 4);
    let placed = BlockPos::new(3, 201, 0);
    let st = state_at(&srv, placed);
    assert_eq!(st.block().name(), "minecraft:glow_lichen", "the lichen landed on the clicked side");
    assert_eq!(st.property("west"), Some("true"), "the face toward the wall is set");
    assert_eq!(st.property("waterlogged"), Some("false"));
    let ctx = srv.server.level_ctx(srv.server.overworld().id);
    assert!(multiface::can_survive(&ctx, st, placed), "a face against the stone survives");
}

#[test]
fn a_second_placement_adds_a_face_to_the_existing_state() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let pos = BlockPos::new(6, 201, 0);
    // A floor under the cell and a wall west of it: two attachable faces.
    set(&mut srv, BlockPos::new(6, 200, 0), named("minecraft:stone"));
    set(&mut srv, BlockPos::new(5, 201, 0), named("minecraft:stone"));
    set(&mut srv, pos, named("minecraft:air"));
    let block = Block::from_name("minecraft:glow_lichen").unwrap();

    let ctx = srv.server.level_ctx(level);
    let first = multiface::placement_state(&ctx, named("minecraft:air"), pos, block, [dir::WEST, dir::DOWN, dir::EAST, dir::UP, dir::NORTH, dir::SOUTH])
        .expect("west face attaches to the wall");
    assert_eq!(first.property("west"), Some("true"));
    set(&mut srv, pos, first);

    // `oldState.is(this)` keeps the set faces and only adds the new one.
    let ctx = srv.server.level_ctx(level);
    let second = multiface::placement_state(&ctx, first, pos, block, [dir::WEST, dir::DOWN, dir::EAST, dir::UP, dir::NORTH, dir::SOUTH])
        .expect("the down face attaches to the floor");
    assert_eq!(second.property("west"), Some("true"), "the existing face stays");
    assert_eq!(second.property("down"), Some("true"), "the new face is added");
}

#[test]
fn a_water_source_cell_starts_the_lichen_waterlogged() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let pos = BlockPos::new(8, 201, 0);
    set(&mut srv, BlockPos::new(9, 201, 0), named("minecraft:stone"));
    set(&mut srv, pos, named("minecraft:water"));
    let block = Block::from_name("minecraft:glow_lichen").unwrap();
    let ctx = srv.server.level_ctx(level);
    let placed = multiface::placement_state(
        &ctx,
        named("minecraft:water"),
        pos,
        block,
        [dir::EAST, dir::WEST, dir::DOWN, dir::UP, dir::NORTH, dir::SOUTH],
    )
    .expect("east face attaches to the stone");
    assert_eq!(placed.property("waterlogged"), Some("true"), "placed in a water source");
    assert_eq!(placed.property("east"), Some("true"));
}

#[test]
fn the_same_item_replaces_while_a_face_is_free_and_a_lost_support_pops_the_face() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let pos = BlockPos::new(10, 201, 0);
    let wall = BlockPos::new(11, 201, 0);
    set(&mut srv, wall, named("minecraft:stone"));
    let lichen = Block::from_name("minecraft:glow_lichen").unwrap();
    let item = Item::from_name("minecraft:glow_lichen").unwrap();
    let one_face = named("minecraft:glow_lichen").with_property("east", "true").unwrap();
    set(&mut srv, pos, one_face);

    // Five faces are still free, so the same item may replace it.
    assert!(multiface::can_be_replaced(one_face, item), "a free face keeps the cell replaceable");
    assert!(state_for_placement(
        &mut srv.server.level_ctx(level),
        &PlaceContext {
            pos,
            clicked_pos: pos,
            replacing_clicked: true,
            clicked_face: dir::EAST,
            cursor: (0.5, 0.5, 0.5),
            yaw: 0.0,
            x_rot: 0.0,
            item,
            block: lichen,
            secondary_use: false,
        }
    )
    .is_some(), "the replacement resolves to the existing state plus a face");

    // A full six-face state cannot take another face of the same item.
    let mut full = named("minecraft:glow_lichen");
    for f in dir::ALL {
        full = full.with_property(dir::name(f), "true").unwrap();
    }
    assert!(!multiface::can_be_replaced(full, item), "no free face: the same item no longer replaces");

    // The support goes away: `updateShape` removes the face, and with no face left the cell is air.
    let ctx = srv.server.level_ctx(level);
    assert!(multiface::can_survive(&ctx, one_face, pos), "the east face has its wall");
    set(&mut srv, wall, named("minecraft:air"));
    let ctx = srv.server.level_ctx(level);
    assert!(!multiface::can_survive(&ctx, one_face, pos), "the lost wall invalidates the face");
}
