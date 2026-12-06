//! `ChestBlock.getStateForPlacement` (`ChestBlock`): a sneaking player who places a
//! chest against the side of a single chest pairs with it. The partner's facing wins over the
//! player's, and the type is LEFT or RIGHT from that facing. Without the sneak the chest keeps
//! the player's facing and takes its type from the neighbours.
//!
//! Layout: a single chest `minecraft:chest[facing=north,type=single]` at `(1,201,0)`. The player
//! looks west, so the new chest's facing from the player is EAST. The new chest is placed at
//! `(0,201,0)` by clicking the west face of the existing chest (clicked face WEST,
//! looks at `pos.relative(EAST)` = the existing chest).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "ChestPlacer";
/// `Direction.WEST` as the clicked face of the existing chest.
const WEST: u8 = 4;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // Within `block_interaction_range` + 1.0 of the chest at (1,201,0)
    // (`handleUseItemOn`): a real player clicks from beside the
    // block. The facing the test asserts comes from the player's rotation
    // (`look_at`), not from where it stands.
    srv.tp(N, -1.5, 201.0, 4.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd("setblock 1 201 0 minecraft:chest[facing=north,type=single]");
    srv.give(N, "chest", 1);
    c.hold(&mut srv, "chest");
    c.sync(&mut srv, 4);
    // Look west (yaw 90): the player's facing is WEST, so the placed chest's facing is EAST.
    c.look_at(&mut srv, Vec3::new(-9.5, 201.0, 4.5));
    c.sync(&mut srv, 2);
    (srv, c)
}

fn chest_state(srv: &TestServer, pos: BlockPos) -> (String, String) {
    let st = srv.server.overworld().world.block_state(pos);
    (
        st.property("facing").unwrap_or("").to_string(),
        st.property("type").unwrap_or("").to_string(),
    )
}

#[test]
fn a_sneaking_player_pairs_the_new_chest_with_the_single_beside_it() {
    let (mut srv, mut c) = boot();
    c.input_move(&mut srv, false, false, false, false, false, true, false);
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(1, 201, 0), WEST);
    c.sync(&mut srv, 4);

    let (facing, ty) = chest_state(&srv, BlockPos::new(0, 201, 0));
    assert_eq!(facing, "north", "the partner's facing (ChestBlock), not the player's east");
    assert_eq!(ty, "left", "counter-clockwise(north) = west, not the opposite of the clicked face");
}

#[test]
fn without_the_sneak_the_chest_keeps_the_players_facing_and_stands_alone() {
    let (mut srv, mut c) = boot();
    // Without the sneak, clicking the chest itself opens it (its `useWithoutItem`) rather than
    // placing against it, so the placement is made on the floor beside it (clicked face UP).
    c.place(&mut srv, BlockPos::new(0, 200, 0), 1);
    c.sync(&mut srv, 4);

    let (facing, ty) = chest_state(&srv, BlockPos::new(0, 201, 0));
    assert_eq!(facing, "east", "the player's facing (ChestBlock)");
    assert_eq!(ty, "single", "no neighbour pairs it (ChestBlock)");
}

/// A player with an empty hand facing a single chest at `(1,201,0)`: a right click opens the chest.
fn open_boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // Within `block_interaction_range` + 1.0 of the chest at (1,201,0)
    // (`handleUseItemOn`): a real player clicks from beside the
    // block. The facing the test asserts comes from the player's rotation
    // (`look_at`), not from where it stands.
    srv.tp(N, -1.5, 201.0, 4.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 1 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    c.sync(&mut srv, 4);
    c.look_at(&mut srv, Vec3::new(-9.5, 201.0, 4.5));
    c.sync(&mut srv, 2);
    (srv, c)
}

/// `ChestBlock.useWithoutItem` → `getMenuProvider` → `combine` with `isChestBlockedAt` (`ChestBlock`,
/// `DoubleBlockCombiner`): a conductor above the chest, or a cat sitting above it, gives no menu.
#[test]
fn a_blocked_chest_gives_no_menu_and_a_clear_one_opens() {
    let (mut srv, mut c) = open_boot();
    srv.cmd("setblock 1 202 0 minecraft:stone");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_none(), "a conductor above the chest blocks the menu");

    srv.cmd("setblock 1 202 0 minecraft:air");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "a clear chest opens");
}

#[test]
fn a_cat_sitting_above_the_chest_gives_no_menu() {
    let (mut srv, mut c) = open_boot();
    srv.cmd("summon minecraft:cat 1.5 202.0 0.5 {Sitting:1b}");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_none(), "a sitting cat above the chest blocks the menu (ChestBlock.isCatSittingOnChest)");
}
