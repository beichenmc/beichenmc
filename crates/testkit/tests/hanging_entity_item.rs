//! `HangingEntityItem` (`HangingEntityItem`) — the painting
//! arm of `useOn`: the painting hangs at `clickedPos.relative(clickedFace)`
//! with the clicked face as its facing (`Painting.create`
//! `Painting` picks the largest `placeable` variant that
//! `survives()`), the stack shrinks only on success (`HangingEntityItem`),
//! and the failure answers consume nothing: a blocked placement cell is
//! `CONSUME` and a vertical clicked face is `FAIL`
//! (`HangingEntityItem.mayPlace` — paintings hang on walls only).

use beichen_player::entity::painting_variants;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "PaintBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn paintings(srv: &TestServer) -> Vec<(BlockPos, u8, i32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Painting { block_pos, facing, variant } => {
                Some((*block_pos, *facing, *variant))
            }
            _ => None,
        })
        .collect()
}

/// Place → one painting in the cell in front of the wall, facing away
/// from it, placeable variant, one item consumed; then the two refusal
/// shapes place and consume nothing.
#[test]
fn painting_places_on_a_wall_and_refuses_blocked_or_vertical_spots() {
    let (mut srv, mut c) = boot();
    // 7x4 wall at z = 5 (x 2..8, y 201..204), open air in front (z >= 6).
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tick_n(2);
    srv.give(N, "painting", 8);
    c.hold(&mut srv, "painting");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "painting");

    // South face of (4, 202, 5) → the painting hangs at (4, 202, 6).
    c.place(&mut srv, BlockPos::new(4, 202, 5), 3);
    let ps = paintings(&srv);
    assert_eq!(ps.len(), 1, "one painting placed: {ps:?}");
    let (bp, facing, variant) = ps[0];
    assert_eq!(bp, BlockPos::new(4, 202, 6), "hangs in the cell in front of the wall");
    assert_eq!(facing, 3, "faces away from the wall");
    assert!(painting_variants::placeable(variant), "placeable variant: {variant}");
    assert_eq!(srv.count_item(N, "painting"), before - 1, "one painting consumed");

    // Blocked placement cell: every variant's plaque box collides →
    // `Painting.create` empty → CONSUME, nothing placed, nothing consumed.
    srv.cmd("setblock 5 202 6 minecraft:stone");
    srv.tick_n(2);
    c.place(&mut srv, BlockPos::new(5, 202, 5), 3);
    assert_eq!(paintings(&srv).len(), 1, "blocked cell places nothing");
    assert_eq!(srv.count_item(N, "painting"), before - 1, "CONSUME consumes nothing");

    // Vertical face: `mayPlace` FAILs before any variant roll.
    c.place(&mut srv, BlockPos::new(4, 203, 5), 1);
    assert_eq!(paintings(&srv).len(), 1, "top-face places nothing");
    assert_eq!(srv.count_item(N, "painting"), before - 1, "FAIL consumes nothing");
}
