//! `ItemFrameItem` (`ItemFrameItem`) — the frame arms of
//! `HangingEntityItem.useOn` (`HangingEntityItem`): the frame
//! hangs at `clickedPos.relative(clickedFace)` facing away from the
//! clicked face (`ItemFrame`/`GlowItemFrame`), `mayPlace` is
//! the build-height gate only — so unlike paintings frames go
//! on floors and ceilings too (`ItemFrameItem`) — the stack
//! shrinks only on success, and a blocked placement cell is
//! `CONSUME`: nothing placed, nothing consumed.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "FrameBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn frames(srv: &TestServer) -> Vec<(BlockPos, u8, bool)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::ItemFrame { block_pos, facing, glow, .. } => {
                Some((*block_pos, *facing, *glow))
            }
            _ => None,
        })
        .collect()
}

/// Frame + glow frame place on the wall, frames also on a horizontal
/// face, and a blocked cell refuses without consuming.
#[test]
fn item_frame_places_on_wall_and_floor_and_refuses_blocked_cells() {
    let (mut srv, mut c) = boot();
    // 7x4 wall at z = 5 (x 2..8, y 201..204), open air in front (z >= 6).
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tick_n(2);

    // Item frame: south face of (4, 202, 5) → (4, 202, 6) facing south.
    srv.give(N, "item_frame", 4);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "item_frame");
    c.place(&mut srv, BlockPos::new(4, 202, 5), 3);
    c.sync(&mut srv, 2);
    let fs = frames(&srv);
    assert_eq!(fs.len(), 1, "one frame placed: {fs:?}");
    assert_eq!(fs[0], (BlockPos::new(4, 202, 6), 3, false), "hangs in front of the wall, facing away");
    assert_eq!(srv.count_item(N, "item_frame"), before - 1, "one frame consumed");

    // Glow frame: same rules, the glow flag rides the type
    // (`HangingEntityItem`).
    srv.give(N, "glow_item_frame", 4);
    c.hold(&mut srv, "glow_item_frame");
    c.sync(&mut srv, 2);
    let before_glow = srv.count_item(N, "glow_item_frame");
    c.place(&mut srv, BlockPos::new(6, 202, 5), 3);
    c.sync(&mut srv, 2);
    let fs = frames(&srv);
    assert_eq!(fs.len(), 2, "two frames placed: {fs:?}");
    assert_eq!(fs[1], (BlockPos::new(6, 202, 6), 3, true), "glow frame in front of the wall");
    assert_eq!(srv.count_item(N, "glow_item_frame"), before_glow - 1, "one glow frame consumed");

    // Horizontal face: `ItemFrameItem.mayPlace` (build height only) lets
    // a frame sit on top of the wall — the painting gate would FAIL here
    // (`HangingEntityItem`).
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "item_frame");
    c.place(&mut srv, BlockPos::new(4, 204, 5), 1);
    c.sync(&mut srv, 2);
    let fs = frames(&srv);
    assert_eq!(fs.len(), 3, "floor-mounted frame placed: {fs:?}");
    assert_eq!(fs[2], (BlockPos::new(4, 205, 5), 1, false), "sits on the wall top, facing up");
    assert_eq!(srv.count_item(N, "item_frame"), before - 1, "one frame consumed");

    // Blocked placement cell: the plaque box collides → `survives()`
    // false → CONSUME (`HangingEntityItem`): nothing placed,
    // nothing consumed.
    srv.cmd("setblock 5 202 6 minecraft:stone");
    srv.tick_n(2);
    let before = srv.count_item(N, "item_frame");
    c.place(&mut srv, BlockPos::new(5, 202, 5), 3);
    c.sync(&mut srv, 2);
    assert_eq!(frames(&srv).len(), 3, "blocked cell places nothing");
    assert_eq!(srv.count_item(N, "item_frame"), before, "CONSUME consumes nothing");
}
