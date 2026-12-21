//! Item frames as the client sees them, and their survival (`ItemFrame`,
//! `HangingEntity`, `BlockAttachedEntity`).
//!
//! - The `AddEntity` position is the attached cell: `ItemFrame.getAddEntityPacket` passes
//!   `this.getPos()` (`ItemFrame`), and the client rebuilds the box from that cell
//!   (`BlockAttachedEntity.setPos`, `BlockAttachedEntity`). A frame on a floor
//!   (facing UP) must therefore arrive at its own cell, not in the block below.
//! - A DOWN-facing frame's plaque is flush against the block above it and stays.
//! - A frame whose support is removed is discarded by the 100-tick survival check
//!   (`BlockAttachedEntity.tick`).
//! - Every item kind goes into an empty frame; a filled frame rotates (`ItemFrame.interact`,
//!   `ItemFrame`).

use beichen_player::entity::hanging::box_of;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "FrameWire";
/// `Direction` 3D data values (`net.minecraft.core.Direction`).
const DOWN: u8 = 0;
const UP: u8 = 1;
const SOUTH: u8 = 3;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Every live item frame eid in the overworld.
fn frame_eids(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::ItemFrame { .. }))
        .map(|e| e.eid)
        .collect()
}

/// The attached cell and facing of a frame.
fn cell_and_facing(srv: &TestServer, eid: i32) -> (BlockPos, u8) {
    match &srv.server.entity_of(eid).expect("frame").data {
        EntData::ItemFrame { block_pos, facing, .. } => (*block_pos, *facing),
        _ => panic!("entity {eid} is not an item frame"),
    }
}

/// The item a frame holds, by name.
fn framed_item(srv: &TestServer, eid: i32) -> Option<String> {
    match &srv.server.entity_of(eid)?.data {
        EntData::ItemFrame { item, .. } => item.as_ref().map(|s| s.item.name().to_string()),
        _ => None,
    }
}

fn hold_new_frame(srv: &mut TestServer, c: &mut FakeClient, count: i32) {
    srv.give(N, "item_frame", count);
    c.hold(srv, "item_frame");
    c.sync(srv, 2);
}

/// Clicking the top face of a floor attaches a frame to the air cell above it. The frame's
/// `AddEntity` must carry that cell: the server's centre is `cell.y + 0.03125`, and the old
/// wire position (centre minus half the 0.5 entity height) fell into `cell.y - 1`.
#[test]
fn a_floor_frame_is_sent_at_its_attached_cell() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 200 2 8 200 8 minecraft:stone");
    srv.tick_n(2);
    hold_new_frame(&mut srv, &mut c, 1);
    c.place(&mut srv, BlockPos::new(5, 200, 5), UP);
    srv.tick_n(4);
    let eid = *frame_eids(&srv).first().expect("the floor frame spawned");
    let (cell, facing) = cell_and_facing(&srv, eid);
    assert_eq!((cell, facing), (BlockPos::new(5, 201, 5), UP), "attached to the air cell above the floor");
    c.sync(&mut srv, 4);
    let wire = c.entities.get(&eid).expect("the client received the frame").pos;
    assert_eq!(
        (wire.x, wire.y, wire.z),
        (5.0, 201.0, 5.0),
        "ItemFrame.getAddEntityPacket sends getPos(), the attached cell (wire {wire:?})"
    );
}

/// A DOWN-facing frame (on a ceiling) has its plaque flush against the ceiling and keeps its
/// cell through the survival check.
#[test]
fn a_frame_on_a_ceiling_has_a_flush_box_and_stays() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 205 2 8 205 8 minecraft:stone");
    srv.tick_n(2);
    hold_new_frame(&mut srv, &mut c, 1);
    c.place(&mut srv, BlockPos::new(5, 205, 5), DOWN);
    srv.tick_n(4);
    let eid = *frame_eids(&srv).first().expect("the ceiling frame spawned");
    let (cell, facing) = cell_and_facing(&srv, eid);
    assert_eq!((cell, facing), (BlockPos::new(5, 204, 5), DOWN));
    let bb = box_of(&srv.server.entity_of(eid).expect("frame").data);
    assert!((bb.max_y - 205.0).abs() < 1e-9, "the plaque touches the ceiling: {bb:?}");
    assert!((bb.min_y - 204.9375).abs() < 1e-9, "a 1/16 plaque hangs below the ceiling: {bb:?}");
    c.sync(&mut srv, 4);
    let wire = c.entities.get(&eid).expect("the client received the frame").pos;
    assert_eq!((wire.x, wire.y, wire.z), (5.0, 204.0, 5.0));
    // Three survival checks (101 ticks each) with the ceiling intact: the frame stays.
    srv.tick_n(310);
    assert_eq!(frame_eids(&srv), vec![eid], "a supported ceiling frame is not discarded");
}

/// Removing the support leaves the frame until the next survival check, which is at most 101
/// ticks away (`BlockAttachedEntity.tick`: `checkInterval++ == 100`), then discards it.
#[test]
fn removing_the_support_discards_the_frame_within_one_survival_interval() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tick_n(2);
    hold_new_frame(&mut srv, &mut c, 1);
    c.place(&mut srv, BlockPos::new(5, 202, 5), SOUTH);
    srv.tick_n(4);
    assert_eq!(frame_eids(&srv).len(), 1, "the frame hangs on the wall");
    srv.cmd("fill 5 202 5 5 202 5 minecraft:air");
    srv.tick_until("the unsupported frame is discarded", 101, |s| {
        !s.overworld().entities.iter().any(|e| !e.removed && matches!(e.data, EntData::ItemFrame { .. }))
    });
    assert!(frame_eids(&srv).is_empty());
}

/// Each item kind goes into an empty frame (`ItemFrame.interact`): a block item, a tool, a banner
/// and a plain item. The first insert keeps rotation 0, and a second right-click on a filled frame
/// rotates it instead of replacing the item.
#[test]
fn every_item_kind_goes_into_an_empty_frame() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tick_n(2);
    let items = ["oak_planks", "diamond_pickaxe", "white_banner", "diamond"];
    hold_new_frame(&mut srv, &mut c, items.len() as i32);
    for x in 3..3 + items.len() as i32 {
        c.place(&mut srv, BlockPos::new(x, 202, 5), SOUTH);
    }
    srv.tick_n(4);
    let mut eids = frame_eids(&srv);
    eids.sort_unstable();
    assert_eq!(eids.len(), items.len(), "one frame per placement");
    for (eid, item) in eids.iter().zip(items) {
        srv.give(N, item, 1);
        c.hold(&mut srv, item);
        c.sync(&mut srv, 2);
        c.interact_entity(&mut srv, *eid, 0);
        let want = format!("minecraft:{item}");
        assert_eq!(framed_item(&srv, *eid).as_deref(), Some(want.as_str()), "{item} goes into the empty frame");
    }
    // A filled frame rotates on the next right-click and keeps its item.
    c.interact_entity(&mut srv, eids[0], 0);
    let rotation = match &srv.server.entity_of(eids[0]).expect("frame").data {
        EntData::ItemFrame { rotation, .. } => *rotation,
        _ => unreachable!(),
    };
    assert_eq!(rotation, 1, "a filled frame rotates by one step");
    assert_eq!(framed_item(&srv, eids[0]).as_deref(), Some("minecraft:oak_planks"));
}

#[test]
fn summoned_item_frame_sets_facing_spawn_data_and_yaw() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 4 202 0 minecraft:stone");
    srv.cmd("setblock -4 202 0 minecraft:stone");
    srv.tp(N, 0.5, 201.0, 4.5);
    c.sync(&mut srv, 4);

    let frame = srv.summon_eid("minecraft:item_frame", 3.5, 202.5, 0.5, "{Facing:4b}");
    let glow = srv.summon_eid("minecraft:glow_item_frame", -2.5, 202.5, 0.5, "{Facing:5b}");
    c.sync(&mut srv, 4);

    let ef = srv.server.entity_of(frame).expect("item_frame");
    let eg = srv.server.entity_of(glow).expect("glow_item_frame");
    assert_eq!(ef.spawn_data, 4, "item_frame AddEntity data must carry Facing=4 (west)");
    assert_eq!(eg.spawn_data, 5, "glow_item_frame AddEntity data must carry Facing=5 (east)");
    assert!((ef.y_rot - 90.0).abs() < 1e-3, "west-facing item_frame yaw must be 90, got {}", ef.y_rot);
    assert!((eg.y_rot - 270.0).abs() < 1e-3, "east-facing glow_item_frame yaw must be 270, got {}", eg.y_rot);
    assert!((ef.pos.x - 3.96875).abs() < 1e-3 && (ef.pos.y - 202.5).abs() < 1e-3 && (ef.pos.z - 0.5).abs() < 1e-3);
    assert!((eg.pos.x - -2.96875).abs() < 1e-3 && (eg.pos.y - 202.5).abs() < 1e-3 && (eg.pos.z - 0.5).abs() < 1e-3);

    let adds = c.all::<wp::AddEntity>();
    let af = adds.iter().find(|p| p.id == frame).expect("AddEntity item_frame");
    let ag = adds.iter().find(|p| p.id == glow).expect("AddEntity glow_item_frame");
    assert_eq!(af.data, 4, "wire AddEntity data for west item_frame must be 4");
    assert_eq!(ag.data, 5, "wire AddEntity data for east glow_item_frame must be 5");
    assert_eq!(af.y_rot.0, ((90.0f32 * 256.0 / 360.0).floor() as i32) as u8, "wire yaw for west frame");
    assert_eq!(ag.y_rot.0, ((270.0f32 * 256.0 / 360.0).floor() as i32) as u8, "wire yaw for east glow frame");
}
