//! `HugeMushroomBlock` (`HugeMushroomBlock`) — brown and red mushroom
//! blocks and the mushroom stem, all six boolean faces (`down`, `up`, `north`,
//! `south`, `west`, `east`, default `true`):
//! - `getStateForPlacement`: a face is closed when the neighbour in
//!   that direction is the same block (`neighbour.is(this)`), so a brown block
//!   beside a red one keeps both faces open.
//! - `updateShape`: a same-type neighbour closes the face toward it;
//!   any other neighbour change leaves the state alone.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "MushBot";

/// Face numbers as `Direction` ordinals (`c.place` clicks this face).
const UP: u8 = 1;
const EAST: u8 = 5;

/// Brown block on the stone platform (y = 200).
const BROWN_A: BlockPos = BlockPos::new(4, 201, 0);
/// Brown block placed on A's east face.
const BROWN_B: BlockPos = BlockPos::new(5, 201, 0);
/// Red block placed on B's east face (not the same block as B).
const RED: BlockPos = BlockPos::new(6, 201, 0);
/// Stem placed on B's top face.
const STEM: BlockPos = BlockPos::new(5, 202, 0);
/// Brown block set by the world (no placement logic) on A's west face.
const WORLD: BlockPos = BlockPos::new(3, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

/// The face flag `key` of the mushroom block at `pos`.
fn face(srv: &TestServer, pos: BlockPos, key: &str) -> String {
    srv.server.overworld().world.block_state(pos).property(key).unwrap_or("?").to_string()
}

#[test]
fn huge_mushroom_faces_close_only_against_the_same_block() {
    let (mut srv, mut c) = boot();
    srv.give(N, "brown_mushroom_block", 4);
    srv.give(N, "red_mushroom_block", 1);
    srv.give(N, "mushroom_stem", 1);
    c.sync(&mut srv, 2);

    // Stone top (y = 200) → brown at A: stone is not the same block, all open.
    c.hold(&mut srv, "brown_mushroom_block");
    c.place(&mut srv, BlockPos::new(4, 200, 0), UP);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, BROWN_A), "minecraft:brown_mushroom_block");
    for key in ["down", "up", "north", "south", "west", "east"] {
        assert_eq!(face(&srv, BROWN_A, key), "true", "A.{key} open on stone");
    }

    // Brown on A's east face → B. `getStateForPlacement` closes B.west and the
    // `updateShape` of A closes A.east.
    c.place(&mut srv, BROWN_A, EAST);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, BROWN_B), "minecraft:brown_mushroom_block");
    assert_eq!(face(&srv, BROWN_B, "west"), "false", "B.west closed against brown A");
    assert_eq!(face(&srv, BROWN_B, "east"), "true", "B.east open (no neighbour)");
    assert_eq!(face(&srv, BROWN_A, "east"), "false", "A.east closed by brown B");
    assert_eq!(face(&srv, BROWN_A, "west"), "true", "A.west still open");

    // Red on B's east face: a different block type, so B.east stays open and
    // the red block's west face stays open too.
    c.hold(&mut srv, "red_mushroom_block");
    c.place(&mut srv, BROWN_B, EAST);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, RED), "minecraft:red_mushroom_block");
    assert_eq!(face(&srv, RED, "west"), "true", "red.west open against brown B");
    assert_eq!(face(&srv, BROWN_B, "east"), "true", "B.east open against red");

    // Stem on B's top face: B.up closes only if the stem is the same block.
    c.hold(&mut srv, "mushroom_stem");
    c.place(&mut srv, BROWN_B, UP);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, STEM), "minecraft:mushroom_stem");
    assert_eq!(face(&srv, STEM, "down"), "true", "stem.down open against brown B");
    assert_eq!(face(&srv, BROWN_B, "up"), "true", "B.up open against the stem");

    // A world write (no placement logic) updates the neighbour's shape:
    // `setblock` runs `updateShape` on A, closing A.west.
    srv.cmd("setblock 3 201 0 minecraft:brown_mushroom_block");
    srv.tick_n(2);
    assert_eq!(name_at(&srv, WORLD), "minecraft:brown_mushroom_block");
    assert_eq!(face(&srv, BROWN_A, "west"), "false", "A.west closed when a brown block lands beside it");
}
