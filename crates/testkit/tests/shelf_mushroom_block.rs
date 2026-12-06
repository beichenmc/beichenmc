//! `ShelfMushroomBlock` (`ShelfMushroomBlock`): placement facing from the
//! one sturdy support, survival loss → air on the FACING support
//! and bonemeal `AGE < 1`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "ShelfBot";

// `Direction` ids: WEST = 4, UP = 1 (`dir.rs:7,10`).
const WEST: u8 = 4;
const UP: u8 = 1;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

#[test]
fn placed_against_a_single_sturdy_support_faces_away_from_it() {
    let (mut srv, mut c) = boot();
    // Only the east support (x=2) is sturdy, so the one surviving placement
    // is `FACING = west` (`ShelfMushroomBlock.getStateForPlacement`).
    srv.cmd("setblock 2 201 0 minecraft:stone");
    srv.tick_n(2);
    srv.give(N, "shelf_mushroom", 1);
    c.hold(&mut srv, "shelf_mushroom");
    c.sync(&mut srv, 2);

    c.place(&mut srv, BlockPos::new(2, 201, 0), WEST);
    c.sync(&mut srv, 4);

    let placed = state_at(&srv, BlockPos::new(1, 201, 0));
    assert_eq!(placed.block().name(), "minecraft:shelf_mushroom", "the mushroom is placed");
    assert_eq!(placed.property("facing"), Some("west"), "FACING is opposite the support side");
    assert_eq!(placed.property("age"), Some("0"), "placement starts at AGE 0");
}

#[test]
fn losing_the_facing_support_removes_the_mushroom() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:stone");
    srv.cmd("setblock 1 201 0 minecraft:shelf_mushroom[facing=west,age=0]");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, BlockPos::new(1, 201, 0)).block().name(), "minecraft:shelf_mushroom");

    // `updateShape` (`ShelfMushroomBlock`): the FACING support
    // (east, x=2) is gone → air.
    srv.cmd("setblock 2 201 0 minecraft:air");
    srv.tick_n(4);
    assert_eq!(state_at(&srv, BlockPos::new(1, 201, 0)).block().name(), "minecraft:air");
}

#[test]
fn bonemeal_ages_the_mushroom_once_then_stops() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:stone");
    srv.cmd("setblock 1 201 0 minecraft:shelf_mushroom[facing=west,age=0]");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    // `isValidBonemealTarget` (`ShelfMushroomBlock`): AGE 0 is valid;
    // `performBonemeal` sets AGE + 1.
    c.place(&mut srv, BlockPos::new(1, 201, 0), UP);
    c.sync(&mut srv, 4);
    assert_eq!(state_at(&srv, BlockPos::new(1, 201, 0)).property("age"), Some("1"), "AGE 0 → 1");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "a successful grow consumes one");

    // AGE 1 is not a valid target (`AGE < 1`), so the meal is not consumed.
    let after_first = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(1, 201, 0), UP);
    c.sync(&mut srv, 4);
    assert_eq!(state_at(&srv, BlockPos::new(1, 201, 0)).property("age"), Some("1"), "AGE stays 1");
    assert_eq!(srv.count_item(N, "bone_meal"), after_first, "an invalid target keeps the meal");
}
