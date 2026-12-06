//! `execute positioned over <heightmap>` (`ExecuteCommand`): the source's x and z are kept and y is
//! `level.getHeight(type, floor x, floor z)` of a loaded column (`argument.pos.unloaded` otherwise), with the heightmap name
//! a lower-case `HeightmapTypeArgument`.

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "PosOverAlex";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // A known column at 0,0: solid gold at y=200, oak leaves above it at y=205.
    srv.cmd("fill 0 190 0 0 260 0 minecraft:air");
    srv.cmd("setblock 0 200 0 minecraft:gold_block");
    srv.cmd("setblock 0 205 0 minecraft:oak_leaves");
    (srv, c)
}

#[test]
fn world_surface_is_the_first_block_above_the_top_non_air_block() {
    let (mut srv, _c) = boot();
    // The leaves at 205 are non-air, so world_surface is 206 (`NOT_AIR`, Heightmap). The block one below
    // the positioned y is the leaves.
    assert_eq!(
        srv.cmd("execute positioned 0.5 250 0.5 positioned over world_surface if block ~ ~-1 ~ minecraft:oak_leaves"),
        "Test passed"
    );
    assert_eq!(
        srv.cmd("execute positioned 0.5 250 0.5 positioned over world_surface if block ~ ~-1 ~ minecraft:gold_block"),
        "Test failed"
    );
}

#[test]
fn the_source_x_and_z_are_kept_while_y_becomes_the_height() {
    let (mut srv, _c) = boot();
    // Remove the leaves: the column's top solid block is the gold at 200, so motion_blocking is 201.
    srv.cmd("setblock 0 205 0 minecraft:air");
    assert_eq!(
        srv.cmd("execute positioned 0.5 250 0.5 positioned over motion_blocking if block ~ ~-1 ~ minecraft:gold_block"),
        "Test passed"
    );
    // The x and z are the source's own (0.5 0.5, not the column's origin): a different column is not the gold.
    assert_eq!(
        srv.cmd("execute positioned 5.5 250 5.5 positioned over motion_blocking if block ~ ~-1 ~ minecraft:gold_block"),
        "Test failed"
    );
}

#[test]
fn an_unloaded_column_is_refused() {
    let (mut srv, _c) = boot();
    assert_eq!(
        srv.cmd("execute positioned 100000 250 100000 positioned over world_surface if block ~ ~ ~ minecraft:air"),
        "That position is not loaded"
    );
}

#[test]
fn an_unknown_heightmap_is_refused() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("execute positioned over nope if block ~ ~ ~ minecraft:air");
    assert!(out.starts_with("Invalid value 'nope'"), "{out}");
}
