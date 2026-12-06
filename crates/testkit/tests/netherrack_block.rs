//! `NetherrackBlock` (`NetherrackBlock`)
//! — the nylium-spread bonemeal:
//! - `isValidBonemealTarget` (`NetherrackBlock`): skylight above
//!   (`propagatesSkylightDown`) and a `#nylium` block in the closed 3x3x3
//!   around the cell.
//! - `performBonemeal`: the cell becomes the nylium type found
//!   there — a `random.nextBoolean()` pick when both types are present
//!   (flag 3); `isBonemealSuccess` always true.

use beichen_server::gameplay::bonemeal;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, "NetherrackBot");
    srv.tp("NetherrackBot", 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

#[test]
fn netherrack_becomes_the_nearby_nylium_and_only_under_skylight() {
    let (mut srv, _c) = boot();
    let level = LevelId::OVERWORLD;

    // Crimson-only neighbourhood.
    let red = BlockPos::new(2, 201, 0);
    set(&mut srv, red, named("minecraft:netherrack"));
    set(&mut srv, BlockPos::new(3, 201, 0), named("minecraft:crimson_nylium"));
    assert!(bonemeal::grow_crop(&mut srv.server, level, red), "nylium in range is a target");
    assert_eq!(name_at(&srv, red), "minecraft:crimson_nylium", "it becomes the crimson type");

    // Warped-only neighbourhood.
    let blue = BlockPos::new(6, 201, 0);
    set(&mut srv, blue, named("minecraft:netherrack"));
    set(&mut srv, BlockPos::new(6, 200, 0), named("minecraft:warped_nylium"));
    assert!(bonemeal::grow_crop(&mut srv.server, level, blue));
    assert_eq!(name_at(&srv, blue), "minecraft:warped_nylium", "it becomes the warped type");

    // Both types in range: one of the two (`random.nextBoolean()`).
    let both = BlockPos::new(10, 201, 0);
    set(&mut srv, both, named("minecraft:netherrack"));
    set(&mut srv, BlockPos::new(11, 201, 0), named("minecraft:crimson_nylium"));
    set(&mut srv, BlockPos::new(9, 201, 0), named("minecraft:warped_nylium"));
    assert!(bonemeal::grow_crop(&mut srv.server, level, both));
    assert!(
        matches!(name_at(&srv, both), "minecraft:crimson_nylium" | "minecraft:warped_nylium"),
        "it becomes one of the two types"
    );

    // No nylium in range: not a target, the cell stays netherrack.
    let alone = BlockPos::new(14, 201, 0);
    set(&mut srv, alone, named("minecraft:netherrack"));
    assert!(!bonemeal::grow_crop(&mut srv.server, level, alone), "no nylium nearby, no target");
    assert_eq!(name_at(&srv, alone), "minecraft:netherrack");

    // Skylight blocked above: not a target.
    let shaded = BlockPos::new(18, 201, 0);
    set(&mut srv, shaded, named("minecraft:netherrack"));
    set(&mut srv, BlockPos::new(19, 201, 0), named("minecraft:crimson_nylium"));
    set(&mut srv, BlockPos::new(18, 202, 0), named("minecraft:stone"));
    assert!(!bonemeal::grow_crop(&mut srv.server, level, shaded), "no skylight, no target");
    assert_eq!(name_at(&srv, shaded), "minecraft:netherrack");
}
