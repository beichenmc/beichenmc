//! `setblock` and `fill` write with `block.place(level, pos, 2 | (strict ? 816 : 256))` (`SetBlockCommand`,
//! `FillCommand`). `816` carries `UPDATE_KNOWN_SHAPE`, and `Level.setBlock` then skips the shape pass over the
//! neighbours (`Level`), so a strict write leaves an adjacent fence's connections as they were.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "StrictFlags";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    assert!(c.joined, "{N} did not reach play: {:?}", c.kicked);
    (srv, c)
}

/// The `east` connection of the fence at `pos`.
fn east_of(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).property("east").unwrap_or("?").to_string()
}

#[test]
fn a_non_strict_setblock_reshapes_the_neighbouring_fence() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 201 0 minecraft:oak_fence");
    srv.cmd("setblock 1 201 0 minecraft:oak_fence");
    assert_eq!(east_of(&srv, BlockPos::new(0, 201, 0)), "true", "the shape pass connects the first fence (flags 258)");
}

#[test]
fn a_strict_setblock_leaves_the_neighbouring_fence_alone() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 201 0 minecraft:oak_fence");
    srv.cmd("setblock 1 201 0 minecraft:oak_fence strict");
    assert_eq!(east_of(&srv, BlockPos::new(0, 201, 0)), "false", "UPDATE_KNOWN_SHAPE skips the shape pass (flags 818)");
}

#[test]
fn a_non_strict_fill_reshapes_the_neighbouring_fence() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 201 0 minecraft:oak_fence");
    srv.cmd("fill 1 201 0 2 201 0 minecraft:oak_fence");
    assert_eq!(east_of(&srv, BlockPos::new(0, 201, 0)), "true", "a non-strict fill runs the shape pass (flags 258)");
}

#[test]
fn a_strict_fill_leaves_the_neighbouring_fence_alone() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 201 0 minecraft:oak_fence");
    srv.cmd("fill 1 201 0 2 201 0 minecraft:oak_fence strict");
    assert_eq!(east_of(&srv, BlockPos::new(0, 201, 0)), "false", "a strict fill skips the shape pass (flags 818)");
}
