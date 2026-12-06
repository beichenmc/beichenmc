//! A piston sweep breaks a hanging entity instead of sliding it: `BlockAttachedEntity.move`
//! (`BlockAttachedEntity`) kills and drops any entity that receives a non-zero
//! move, and `moveCollidedEntities` calls `entity.move(PISTON)` on everything in its slab
//! (`PistonMovingBlockEntity`).
//!
//! Layout: the platform floor is stone at y=200. A wall of stone stands at `(7,203,8)`; an
//! item frame hangs on its east face in cell `(8,203,8)`. A piston at `(8,201,8)` facing up
//! pushes the stone at `(8,202,8)` to `(8,203,8)`, so its sweep is `[203, 203.5]` in y over the
//! cell `(8..9, 8..9)`, which the frame's box meets.

use beichen_player::entity::hanging::box_of;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "PistonFrame";
/// Clicked face `Direction.EAST`: the frame hangs on the east face of the wall block.
const EAST: u8 = 5;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 5.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn frame_eid(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::ItemFrame { .. }))
        .map(|e| e.eid)
}

/// Live item entities whose stack is `item`.
fn dropped(srv: &TestServer, item: &str) -> usize {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item == want))
        .count()
}

#[test]
fn piston_breaks_an_item_frame_in_its_path_and_drops_it() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 7 203 8 minecraft:stone");
    srv.cmd("setblock 8 202 8 minecraft:stone");
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    // Hang the frame on the wall's east face: the frame cell is `(8,203,8)`, in the sweep.
    srv.give(N, "item_frame", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(7, 203, 8), EAST);
    c.sync(&mut srv, 2);
    let eid = frame_eid(&srv).expect("the item frame is hung on the wall");
    assert_eq!(dropped(&srv, "minecraft:item_frame"), 0, "nothing dropped yet");

    // The frame's box must sit in the sweep `[203, 203.5]` over the cell, or this test proves nothing.
    let b = box_of(&srv.server.entity_of(eid).expect("frame").data);
    assert!(
        b.min_y < 203.5 && b.max_y > 203.0 && b.min_x < 9.0 && b.max_x > 8.0,
        "the frame box {b:?} meets the sweep"
    );

    // Power the piston from the side: the redstone block next to its base.
    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    srv.tick_n(12);

    assert!(
        frame_eid(&srv).is_none(),
        "BlockAttachedEntity.move kills the frame the piston reaches"
    );
    assert_eq!(
        dropped(&srv, "minecraft:item_frame"),
        1,
        "the killed frame drops its item (BlockAttachedEntity.dropItem)"
    );
    assert_eq!(srv.block_name(BlockPos::new(8, 203, 8)), "minecraft:stone", "the stone still reaches its cell");
}

/// `PistonHeadBlock.playerWillDestroy` (`PistonHeadBlock`): a player who
/// prevents block drops (creative, not sneaking) breaking an extended head destroys its
/// base with no drops. The survival path (`affectNeighborsAfterRemoval`)
/// drops the base instead, which the frame test above exercises.
#[test]
fn a_creative_break_of_a_piston_head_takes_its_base_with_it() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 8 202 8 minecraft:stone");
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    srv.tick_n(12);
    assert_eq!(srv.block_name(BlockPos::new(8, 202, 8)), "minecraft:piston_head", "the piston is extended");
    assert_eq!(srv.block_name(BlockPos::new(8, 201, 8)), "minecraft:piston", "the base is still there");

    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let pid = srv.eid(N);
    beichen_server::gameplay::blocks::break_block_for_test(&mut srv.server, pid, BlockPos::new(8, 202, 8));
    srv.tick_n(2);
    assert_eq!(srv.block_name(BlockPos::new(8, 202, 8)), "minecraft:air", "the head is gone");
    assert_eq!(
        srv.block_name(BlockPos::new(8, 201, 8)),
        "minecraft:air",
        "the base is destroyed with the head (playerWillDestroy)"
    );
    assert_eq!(dropped(&srv, "minecraft:piston"), 0, "a creative break drops nothing");
}
