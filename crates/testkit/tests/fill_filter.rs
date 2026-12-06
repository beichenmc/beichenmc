//! `/fill … [replace|keep] <filter>` (`FillCommand`).
//!
//! Vanilla's `fill` has a `replace` and a `keep` literal, each with an
//! optional `BlockPredicateArgument.blockPredicate(context)` child that
//! narrows the cells the fill touches. The port parsed only the bare mode
//! literals, so `fill … replace minecraft:stone` was "Unknown or incomplete
//! command" and the fill overwrote every cell in the box.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "FillBot";

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.cmd(&format!("op {N}"));
    srv.cmd("fill 0 201 0 2 201 2 minecraft:air");
    srv
}

/// A bare block-id filter replaces only the matching cells.
#[test]
fn a_block_id_filter_narrows_the_fill() {
    let mut srv = boot();
    srv.cmd("setblock 1 201 1 minecraft:stone");
    assert_eq!(
        srv.cmd("fill 0 201 0 2 201 2 minecraft:diamond_block replace minecraft:stone"),
        "Successfully filled 1 block(s)"
    );
    assert_eq!(
        srv.block_name(BlockPos::new(1, 201, 1)),
        "minecraft:diamond_block",
        "the matching cell was written"
    );
    assert_eq!(
        srv.block_name(BlockPos::new(0, 201, 0)),
        "minecraft:air",
        "a non-matching cell was left alone"
    );
}

/// The `BlockPredicateArgument` state form with properties (`BlockPredicateArgument`): the
/// predicate's `[k=v]` must match the cell's properties, not only its block.
#[test]
fn a_state_block_predicate_filter_matches_properties() {
    let mut srv = boot();
    srv.cmd("setblock 1 201 1 minecraft:oak_log[axis=x]");
    srv.cmd("setblock 2 201 2 minecraft:oak_log[axis=y]");
    assert_eq!(
        srv.cmd("fill 0 201 0 2 201 2 minecraft:gold_block replace minecraft:oak_log[axis=x]"),
        "Successfully filled 1 block(s)"
    );
    assert_eq!(
        srv.block_name(BlockPos::new(1, 201, 1)),
        "minecraft:gold_block"
    );
    assert_eq!(srv.block_name(BlockPos::new(2, 201, 2)), "minecraft:oak_log");
}

/// A tag filter matches every block in the tag.
#[test]
fn a_tag_filter_matches_the_whole_tag() {
    let mut srv = boot();
    srv.cmd("fill 0 201 0 2 201 2 minecraft:stone");
    srv.cmd("setblock 1 201 1 minecraft:andesite");
    // `#minecraft:base_stone_overworld` holds stone and andesite.
    let out = srv.cmd("fill 0 201 0 2 201 2 minecraft:glass replace #base_stone_overworld");
    assert!(out.contains("Successfully filled"), "{out}");
}
