//! `ComparatorBlock.getInputSignal`'s item-frame branch (`ComparatorBlock`):
//! with a redstone conductor in front of the comparator (the stone at `(4,201,5)`), the cell behind
//! it, `(3,201,5)`, may supply the reading through an item frame facing the comparator.
//! `ItemFrame.getAnalogOutput` (`ItemFrame`) is `rotation % 8 + 1` while the frame holds
//! an item, else 0. The comparator stores that as its `OutputSignal`.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "FrameReader";
/// Clicked face `Direction.WEST` on the stone: the frame at `(3,201,5)` faces west.
const WEST: u8 = 4;
const COMPARATOR: BlockPos = BlockPos::new(5, 201, 5);
const FRAME_CELL: BlockPos = BlockPos::new(3, 201, 5);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 4 201 5 minecraft:stone");
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    (srv, c)
}

fn output(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

/// The frame hung on the stone's west face, if any.
fn frame_eid(srv: &beichen_server::server::Server) -> Option<i32> {
    srv
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(&e.data, EntData::ItemFrame { block_pos, .. } if *block_pos == FRAME_CELL))
        .map(|e| e.eid)
}

fn frame_rotation(srv: &beichen_server::server::Server, eid: i32) -> i32 {
    match srv.entity_of(eid).map(|e| &e.data) {
        Some(EntData::ItemFrame { rotation, .. }) => *rotation,
        _ => -1,
    }
}

#[test]
fn an_empty_frame_behind_the_conductor_reads_zero_and_a_framed_item_reads_its_rotation() {
    let (mut srv, mut c) = boot();
    srv.give(N, "item_frame", 1);
    srv.give(N, "apple", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(4, 201, 5), WEST);
    c.until_server(&mut srv, "frame hung", 400, |s| frame_eid(s).is_some());
    let eid = frame_eid(&srv.server).expect("the frame hangs at (3,201,5)");
    srv.tick_n(4);
    assert_eq!(output(&srv), 0, "an empty frame reads 0 (ItemFrame.getAnalogOutput)");

    // Frame an apple, then turn it twice: rotation 2 reads 2 % 8 + 1 = 3.
    c.hold(&mut srv, "apple");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    c.until_server(&mut srv, "framed", 400, |s| {
        matches!(s.entity_of(eid).map(|e| &e.data), Some(EntData::ItemFrame { item: Some(_), .. }))
    });
    srv.tick_n(4);
    assert_eq!(output(&srv), 1, "a framed item at rotation 0 reads 1");

    for _ in 0..2 {
        c.interact_entity(&mut srv, eid, 0);
    }
    c.until_server(&mut srv, "rotated twice", 400, |s| frame_rotation(s, eid) == 2);
    srv.tick_n(4);
    assert_eq!(output(&srv), 3, "rotation 2 reads 2 % 8 + 1 = 3 (ItemFrame)");
}

/// `ComparatorBlock.getItemFrame` (`ComparatorBlock`): two frames facing the comparator in one
/// cell give no reading (`itemFrames.size() == 1` fails), so the output stays 0.
#[test]
fn two_frames_facing_the_comparator_in_one_cell_give_no_reading() {
    let (mut srv, _c) = boot();
    for rotation in [0, 2] {
        srv.cmd(&format!(
            "summon minecraft:item_frame 3.5 201.5 5.5 {{Facing:4b,Item:{{id:\"minecraft:apple\",count:1}},ItemRotation:{rotation}b}}"
        ));
    }
    srv.tick_n(4);
    let frames = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(&e.data, EntData::ItemFrame { block_pos, .. } if *block_pos == FRAME_CELL))
        .count();
    assert_eq!(frames, 2, "both summoned frames sit in the cell behind the stone");
    assert_eq!(output(&srv), 0, "two frames are not one: no frame reading");
}
