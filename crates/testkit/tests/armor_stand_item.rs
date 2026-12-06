//! `ArmorStandItem` (`ArmorStandItem`) — a used armor stand
//! places a stand in the placement cell, settled on the ground and snapped
//! to the player-facing 45° yaw step; a blocked box FAILs (consumed click,
//! nothing placed) and every placement shrinks the stack — `shrink`, not
//! `consume` (`ArmorStandItem`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{Aabb, BlockPos, Vec3};

const N: &str = "StandBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn stands(srv: &TestServer) -> Vec<(i32, Vec3, f32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::ArmorStand { marker: false, .. } => Some((e.eid, e.pos, e.y_rot)),
            _ => None,
        })
        .collect()
}

/// Place → one stand at the cell, box free, one item consumed; a second
/// place into the same cell FAILs (the stand's own box is occupied) and a
/// down-face click FAILs before any placement.
#[test]
fn armor_stand_places_consumes_and_fails_on_occupied_box() {
    let (mut srv, mut c) = boot();
    srv.give(N, "armor_stand", 8);
    c.hold(&mut srv, "armor_stand");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "armor_stand");

    // Click the platform top (face 1) away from the player: the placement
    // cell is the clicked cell above the stone (2, 201, 0). (A cell
    // overlapping the player FAILs — `getEntities` sees players too.)
    c.place(&mut srv, BlockPos::new(2, 200, 0), 1);
    c.sync(&mut srv, 4);
    let placed = stands(&srv);
    assert_eq!(placed.len(), 1, "one stand placed: {placed:?}");
    let (eid, pos, y_rot) = placed[0];
    assert!((pos.x - 2.5).abs() < 1e-9 && (pos.z - 0.5).abs() < 1e-9, "cell centre: {pos:?}");
    // Settled on the platform top (y=201), stored CENTER = bottom + 0.9875.
    assert!((pos.y - (201.0 + 0.9875)).abs() < 1e-6, "settled on the surface: {pos:?}");
    // `floor((wrapDegrees(yaw - 180) + 22.5) / 45) * 45` — a 45° step.
    assert_eq!(y_rot % 45.0, 0.0, "45° yaw step: {y_rot}");
    assert_eq!(srv.count_item(N, "armor_stand"), before - 1, "one stand consumed");

    // Same cell again: the placed stand's box blocks it — FAIL, nothing
    // placed, nothing consumed.
    c.place(&mut srv, BlockPos::new(2, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(stands(&srv).len(), 1, "the occupied cell refuses a second stand");
    assert_eq!(srv.count_item(N, "armor_stand"), before - 1, "FAIL consumes nothing");

    // A down-face click FAILs before any placement check.
    c.place(&mut srv, BlockPos::new(2, 204, 0), 0);
    c.sync(&mut srv, 4);
    assert_eq!(stands(&srv).len(), 1, "down-face places nothing");
    assert_eq!(srv.count_item(N, "armor_stand"), before - 1);

    // The stand's box is exactly the vanilla 0.5 x 1.975 one.
    let e = srv.server.entity_of(eid).expect("stand");
    let (w, h) = e.kind.dims();
    assert_eq!((w, h), (0.5, 1.975));
    let f = e.feet_pos();
    let bb = Aabb::new(f.x - 0.25, f.y, f.z - 0.25, f.x + 0.25, f.y + 1.975, f.z + 0.25);
    assert!((bb.min_y - 201.0).abs() < 1e-6, "box bottom on the surface: {bb:?}");
}
