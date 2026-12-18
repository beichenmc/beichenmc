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

/// N7 regression:
/// (a) Right-clicking an empty Item Frame / Glow Item Frame with an item places
///     1 copy into the frame, syncs `SetEntityData` index 9 (`DATA_ITEM`) to
///     clients, plays `add_item`, consumes 1 in Survival and 0 in Creative;
///     right-clicking a filled frame rotates it and syncs index 10 (`DATA_ROTATION`).
/// (b) Placing Item Frames / Glow Item Frames in Creative mode does NOT consume
///     the held stack.
#[test]
fn item_frame_creative_placement_and_item_insert_sync_metadata() {
    use mc_protocol::metadata::EntityDataValue;
    use mc_protocol::packets::play_clientbound_world as wp;
    use mc_protocol::packets::play_serverbound as sb;

    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tp(N, 4.5, 201.0, 7.5);
    c.sync(&mut srv, 4);

    // 1. Creative placement must NOT consume item_frame or glow_item_frame.
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 2);
    srv.give(N, "item_frame", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(4, 202, 5), 3);
    c.sync(&mut srv, 2);
    assert_eq!(frames(&srv).len(), 1, "creative placed item_frame");
    assert_eq!(
        srv.count_item(N, "item_frame"),
        1,
        "creative placement must not consume item_frame"
    );

    srv.give(N, "glow_item_frame", 1);
    c.hold(&mut srv, "glow_item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(6, 202, 5), 3);
    c.sync(&mut srv, 2);
    assert_eq!(frames(&srv).len(), 2, "creative placed glow_item_frame");
    assert_eq!(
        srv.count_item(N, "glow_item_frame"),
        1,
        "creative placement must not consume glow_item_frame"
    );

    let frame_eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::ItemFrame { glow: false, .. }))
        .expect("placed item_frame entity")
        .eid;

    // 2. Right-clicking empty frame in Creative puts item in WITHOUT consuming stack,
    //    and broadcasts SetEntityData(index=9) with the framed item.
    srv.give(N, "diamond", 3);
    c.hold(&mut srv, "diamond");
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.send(
        sb::Interact::ID,
        &sb::Interact {
            entity_id: frame_eid,
            hand: 0,
            location: mc_data::math::Vec3::ZERO,
            using_secondary_action: false,
        },
    );
    c.sync(&mut srv, 4);

    assert_eq!(
        srv.count_item(N, "diamond"),
        3,
        "creative inserting into item frame must not consume diamond"
    );
    let saw_item_meta = c.all::<wp::SetEntityData>().into_iter().any(|pkt| {
        pkt.id == frame_eid
            && pkt.items.iter().any(|it| {
                it.index == 9
                    && matches!(
                        &it.value,
                        EntityDataValue::ItemStack(slot)
                            if slot.0.as_ref().is_some_and(|s| s.item.name() == "minecraft:diamond" && s.count == 1)
                    )
            })
    });
    assert!(
        saw_item_meta,
        "inserting item into ItemFrame must emit SetEntityData(index=9, diamond x1)"
    );

    // 3. Right-clicking filled frame rotates it and syncs SetEntityData(index=10, 1).
    c.clear_journal();
    c.send(
        sb::Interact::ID,
        &sb::Interact {
            entity_id: frame_eid,
            hand: 0,
            location: mc_data::math::Vec3::ZERO,
            using_secondary_action: false,
        },
    );
    c.sync(&mut srv, 4);
    let saw_rot_meta = c.all::<wp::SetEntityData>().into_iter().any(|pkt| {
        pkt.id == frame_eid
            && pkt
                .items
                .iter()
                .any(|it| it.index == 10 && matches!(it.value, EntityDataValue::Int(1)))
    });
    assert!(
        saw_rot_meta,
        "rotating filled ItemFrame must emit SetEntityData(index=10, 1)"
    );

    // 4. Survival insertion into glow_item_frame consumes 1 and syncs index 9.
    let glow_eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::ItemFrame { glow: true, .. }))
        .expect("placed glow_item_frame entity")
        .eid;
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "diamond");
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.send(
        sb::Interact::ID,
        &sb::Interact {
            entity_id: glow_eid,
            hand: 0,
            location: mc_data::math::Vec3::ZERO,
            using_secondary_action: false,
        },
    );
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.count_item(N, "diamond"),
        2,
        "survival inserting into glow item frame must consume 1 diamond"
    );
    let saw_glow_meta = c.all::<wp::SetEntityData>().into_iter().any(|pkt| {
        pkt.id == glow_eid
            && pkt.items.iter().any(|it| {
                it.index == 9
                    && matches!(
                        &it.value,
                        EntityDataValue::ItemStack(slot)
                            if slot.0.as_ref().is_some_and(|s| s.item.name() == "minecraft:diamond" && s.count == 1)
                    )
            })
    });
    assert!(
        saw_glow_meta,
        "survival insert into GlowItemFrame must emit SetEntityData(index=9, diamond x1)"
    );
}
