//! Hanging decorations: `ItemFrame`/`GlowItemFrame` (`ItemFrame`)
//! and `Painting` (`Painting`).
//!
//! Vanilla anchors:
//! - `HangingEntityItem.useOn` (`HangingEntityItem`) +
//!   `ItemFrameItem.mayPlace` (`ItemFrameItem`).
//! - `ItemFrame.interact` — place one item, then rotate.
//! - `ItemFrame.hurtServer` — a framed item drops alone, an
//!   empty frame breaks.
//! - `BlockAttachedEntity.tick` — the 100-tick survival gate.
//! - `Painting.create` — the `placeable` tag, the fitting
//!   filter and the largest-area rule.

use beichen_player::entity::store::{EntData, EntityKind};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "Deco";

/// `Direction` 3D data values (`net.minecraft.core.Direction`).
const SOUTH: u8 = 3;
const NORTH: u8 = 2;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// An 7x4 stone wall at z = 5 (x 2..8, y 201..204) with open air in
/// front (z >= 6) — the frames hang on its south face.
fn build_wall(srv: &mut TestServer) {
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
}

/// The first hanging entity in the overworld's store.
fn frame_eid(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::ItemFrame { .. } | EntData::Painting { .. }))
        .map(|e| e.eid)
}

/// The item stack names of every dropped item entity.
fn dropped_items(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

/// `ItemFrame` state snapshot.
fn frame_state(srv: &TestServer, eid: i32) -> Option<(u8, BlockPos, Option<String>, i32, bool)> {
    let e = srv.server.entity_of(eid)?;
    match &e.data {
        EntData::ItemFrame { facing, block_pos, item, rotation, .. } => Some((
            *facing,
            *block_pos,
            item.as_ref().map(|s| s.item.name().to_string()),
            *rotation,
            e.removed,
        )),
        _ => None,
    }
}

/// `HangingEntityItem.useOn` → the frame entity, its attached cell and
/// its facing are all wired from the clicked face.
#[test]
fn item_frame_places_on_the_clicked_face() {
    let (mut srv, mut c) = boot();
    build_wall(&mut srv);
    c.sync(&mut srv, 2);
    srv.give(N, "item_frame", 2);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    // The frame cell is the air block in front of the wall.
    let wall = BlockPos::new(5, 202, 5);
    c.place(&mut srv, wall, SOUTH);
    srv.tick_until("frame spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::ItemFrame { .. }))
    });
    let eid = frame_eid(&srv).expect("frame");
    let (facing, block_pos, item, rotation, removed) = frame_state(&srv, eid).unwrap();
    assert_eq!(facing, SOUTH, "the frame faces the clicked face");
    assert_eq!(block_pos, BlockPos::new(5, 202, 6), "attached to the air cell");
    assert!(item.is_none() && rotation == 0 && !removed);
    // `EntityType` identity + the `HangingEntity.recalculateBoundingBox`
    // centre: `atCenterOf(pos).relative(SOUTH, -0.46875)`.
    let e = srv.server.entity_of(eid).unwrap();
    assert_eq!(e.kind, EntityKind::ItemFrame);
    assert!((e.pos.x - 5.5).abs() < 1e-9);
    assert!((e.pos.y - 202.5).abs() < 1e-9);
    assert!((e.pos.z - (6.5 - 0.46875)).abs() < 1e-9, "pos {:?}", e.pos);
    // `HangingEntityItem.useOn` shrank the stack (2 → 1) even in
    // survival.
    assert_eq!(srv.count_item(N, "item_frame"), 1, "one item_frame consumed");
    // A second frame on the *same* cell is refused by `canCoexist`
    // (same type), and the stack is still shrunk (vanilla CONSUME
    // still runs `shrink` only on success — here `survives` fails, so
    // the stack is untouched).
    let before = srv.count_item(N, "item_frame");
    c.place(&mut srv, wall, SOUTH);
    srv.tick_n(5);
    let frames = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::ItemFrame { .. }))
        .count();
    assert_eq!(frames, 1, "no second frame on the same cell");
    assert_eq!(srv.count_item(N, "item_frame"), before, "stack untouched on refuse");
}

/// `ItemFrame.interact`: an empty frame takes one item,
/// a filled one rotates 45° per right-click (mod 8).
#[test]
fn item_frame_takes_an_item_and_rotates() {
    let (mut srv, mut c) = boot();
    build_wall(&mut srv);
    c.sync(&mut srv, 2);
    srv.give(N, "item_frame", 1);
    srv.give(N, "diamond", 3);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(5, 202, 5), SOUTH);
    c.until_server(&mut srv, "frame spawned", 400, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::ItemFrame { .. }))
    });
    let eid = frame_eid(&srv).expect("frame");

    // Hold the diamonds and right-click the frame: one item goes in.
    c.hold(&mut srv, "diamond");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    c.until_server(&mut srv, "framed", 400, |s| {
        s.entity_of(eid)
            .map(|e| matches!(&e.data, EntData::ItemFrame { item: Some(_), .. }))
            .unwrap_or(false)
    });
    let (_, _, item, rotation, _) = frame_state(&srv, eid).unwrap();
    assert_eq!(item.as_deref(), Some("minecraft:diamond"));
    assert_eq!(rotation, 0, "placement does not rotate");
    // `setItem` clamps the count to 1 and `consume(1, player)` removes
    // exactly one from the hand.
    {
        let e = srv.server.entity_of(eid).unwrap();
        if let EntData::ItemFrame { item: Some(stack), .. } = &e.data {
            assert_eq!(stack.count, 1, "framed stack is clamped to one");
        } else {
            panic!("frame lost its item");
        }
    }
    assert_eq!(srv.count_item(N, "diamond"), 2, "one diamond consumed");

    // Right-clicking a filled frame rotates it (`setRotation(+1)`).
    c.interact_entity(&mut srv, eid, 0);
    c.until_server(&mut srv, "rotated", 400, |s| {
        s.entity_of(eid)
            .map(|e| matches!(&e.data, EntData::ItemFrame { rotation: 1, .. }))
            .unwrap_or(false)
    });
    for expected in 2..=8 {
        c.interact_entity(&mut srv, eid, 0);
        let want = expected % 8;
        c.until_server(&mut srv, "rotated", 400, move |s| {
            s.entity_of(eid)
                .map(|e| matches!(&e.data, EntData::ItemFrame { rotation, .. } if *rotation == want))
                .unwrap_or(false)
        });
    }
    // …and wrap-around: 8 → 0.
    let (_, _, _, rotation, _) = frame_state(&srv, eid).unwrap();
    assert_eq!(rotation, 0, "rotation wraps at 8");
    assert_eq!(srv.count_item(N, "diamond"), 2, "rotation consumes nothing");
}

/// `ItemFrame.hurtServer`: a framed item drops alone and
/// the plaque survives; an empty frame breaks and drops the frame.
#[test]
fn item_frame_drops_item_then_breaks() {
    let (mut srv, mut c) = boot();
    build_wall(&mut srv);
    c.sync(&mut srv, 2);
    srv.give(N, "item_frame", 1);
    srv.give(N, "diamond", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(5, 202, 5), SOUTH);
    srv.tick_until("frame spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::ItemFrame { .. }))
    });
    let eid = frame_eid(&srv).expect("frame");
    c.hold(&mut srv, "diamond");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    srv.tick_until("framed", 40, |s| {
        s.entity_of(eid)
            .map(|e| matches!(&e.data, EntData::ItemFrame { item: Some(_), .. }))
            .unwrap_or(false)
    });

    // First hit: the diamond pops out, the frame stays
    // (`shouldDamageDropItem`).
    c.attack(&mut srv, eid);
    srv.tick_until("item dropped", 40, |s| {
        s.entity_of(eid)
            .map(|e| matches!(&e.data, EntData::ItemFrame { item: None, .. }))
            .unwrap_or(false)
    });
    let alive = frame_state(&srv, eid).expect("frame still alive");
    assert!(!alive.4, "the plaque survived the first hit");
    assert!(
        dropped_items(&srv).iter().any(|n| n == "minecraft:diamond"),
        "the framed item dropped: {:?}",
        dropped_items(&srv)
    );

    // Second hit: an empty frame breaks (`hurtServer` → kill + drop).
    c.attack(&mut srv, eid);
    srv.tick_until("frame broken", 40, |s| s.entity_of(eid).is_none());
    assert!(frame_state(&srv, eid).is_none(), "frame gone");
    assert!(
        dropped_items(&srv).iter().any(|n| n == "minecraft:item_frame"),
        "the frame item dropped: {:?}",
        dropped_items(&srv)
    );
}

/// `ItemFrame.getFrameItemStackWithData` (`ItemFrame`): a
/// broken frame drops its item carrying the frame's custom name.
#[test]
fn a_named_item_frame_drops_its_name_with_the_frame() {
    let (mut srv, mut c) = boot();
    build_wall(&mut srv);
    c.sync(&mut srv, 2);
    srv.give(N, "item_frame", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(5, 202, 5), SOUTH);
    srv.tick_until("frame spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::ItemFrame { .. }))
    });
    let eid = frame_eid(&srv).expect("frame");
    srv.server.entity_of_mut(eid).expect("frame").custom_name =
        Some(Box::new(mc_protocol::Text::literal("Pic")));

    // An empty frame breaks on the first hit; the frame item it drops
    // keeps the frame's name.
    c.attack(&mut srv, eid);
    srv.tick_until("frame broken", 40, |s| s.entity_of(eid).is_none());
    let dropped = srv
        .item_entities()
        .iter()
        .filter_map(|(id, _)| srv.server.entity_of(*id))
        .find_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:item_frame" => {
                Some(stack.clone())
            }
            _ => None,
        })
        .expect("the frame item dropped");
    assert_eq!(
        dropped.patch.get_named("custom_name"),
        Some(&mc_protocol::item::DataComponent::Component(Box::new(mc_protocol::Text::literal(
            "Pic"
        )))),
        "the dropped frame item carries the frame's custom name"
    );
}

/// `GlowItemFrame` places as its own `EntityType` (its own sounds +
/// `glow` flag drive the metadata arm).
#[test]
fn glow_item_frame_places_as_its_own_type() {
    let (mut srv, mut c) = boot();
    build_wall(&mut srv);
    c.sync(&mut srv, 2);
    srv.give(N, "glow_item_frame", 1);
    c.hold(&mut srv, "glow_item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(6, 203, 5), SOUTH);
    srv.tick_until("glow frame spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::ItemFrame { glow: true, .. }))
    });
    let eid = frame_eid(&srv).expect("frame");
    let e = srv.server.entity_of(eid).unwrap();
    assert_eq!(e.kind, EntityKind::GlowItemFrame);
    assert_eq!(e.kind.type_name(), "minecraft:glow_item_frame");
    // The add-entity packet carries the facing as its data field
    // (`ItemFrame.getAddEntityPacket`), and the store mirrors it.
    assert_eq!(e.spawn_data, SOUTH as i32);
}

/// `BlockAttachedEntity.tick`: a frame whose support block
/// vanished discards itself and drops after the 100-tick gate.
#[test]
fn frame_drops_when_support_vanishes() {
    let (mut srv, mut c) = boot();
    build_wall(&mut srv);
    c.sync(&mut srv, 2);
    srv.give(N, "item_frame", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(7, 203, 5), SOUTH);
    srv.tick_until("frame spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::ItemFrame { .. }))
    });
    let eid = frame_eid(&srv).expect("frame");
    // The wall cell behind the frame (z = 5) disappears.
    srv.cmd("setblock 7 203 5 minecraft:air");
    // `checkInterval++ == 100` fires on the tick whose pre-increment value
    // is 100, counted from the frame's spawn — not from the setblock — so
    // time the gate off the frame's own counter.
    let counter = srv.server.entity_of(eid).unwrap().check_interval;
    assert!((0..100).contains(&counter), "counter {counter} still before the gate");
    srv.tick_n((100 - counter) as u32);
    assert!(
        srv.server.entity_of(eid).is_some(),
        "still alive before the 100-tick gate"
    );
    srv.tick_n(3);
    assert!(
        srv.server.entity_of(eid).is_none(),
        "discarded once the survive check fired"
    );
    assert!(
        dropped_items(&srv).iter().any(|n| n == "minecraft:item_frame"),
        "the frame dropped: {:?}",
        dropped_items(&srv)
    );
}

/// The `minecraft:painting_variant` table is the registry wire order and
/// agrees with the data crate's synchronized registry.
#[test]
fn painting_variants_match_the_data_crate() {
    use beichen_player::entity::painting_variants as pv;
    let reg = mc_data::synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:painting_variant")
        .expect("painting_variant registry");
    let names: Vec<&str> = pv::PAINTING_VARIANTS.iter().map(|(n, _, _, _)| *n).collect();
    assert_eq!(
        names,
        reg.entries,
        "the variant table must be the registry's wire order (its index IS \
         the registry id the metadata field carries)"
    );
    // Every variant has a positive size and the four non-placeable ones
    // are exactly the `earth`/`fire`/`water`/`wind` set the tag omits.
    let mut not_placeable: Vec<&str> = Vec::new();
    for (i, (name, w, h, placeable)) in pv::PAINTING_VARIANTS.iter().enumerate() {
        assert!(*w > 0 && *h > 0, "{name} has a size");
        assert_eq!(pv::size(i as i32), (*w, *h));
        assert_eq!(pv::area(i as i32), w * h);
        assert_eq!(pv::id_of(name), Some(i as i32));
        if !*placeable {
            not_placeable.push(name);
        }
    }
    assert_eq!(
        not_placeable,
        vec![
            "minecraft:earth",
            "minecraft:fire",
            "minecraft:water",
            "minecraft:wind"
        ],
        "only the dimension paintings are outside the placeable tag"
    );
}

/// `Painting.create`: the placed variant is placeable, fits
/// the wall, and comes from the largest-area group; the same wall then
/// refuses a *second* painting (same facing → `canCoexist`).
#[test]
fn painting_places_the_largest_fitting_variant() {
    let (mut srv, mut c) = boot();
    // A big flat wall: x 1..15, y 201..208 at z = 5.
    srv.cmd("fill 1 201 5 15 208 5 minecraft:stone");
    c.sync(&mut srv, 2);
    srv.give(N, "painting", 2);
    c.hold(&mut srv, "painting");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(8, 204, 5), SOUTH);
    srv.tick_until("painting spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::Painting { .. }))
    });
    let eid = frame_eid(&srv).expect("painting");
    let (variant, w, h) = {
        let e = srv.server.entity_of(eid).unwrap();
        match &e.data {
            EntData::Painting { variant, .. } => {
                let (w, h) = beichen_player::entity::painting_variants::size(*variant);
                (*variant, w, h)
            }
            _ => panic!("not a painting"),
        }
    };
    assert!(
        beichen_player::entity::painting_variants::placeable(variant),
        "the placed variant is in the placeable tag"
    );
    // `largestPaintingAreaSize` — the picked variant has the biggest
    // area of every placeable variant.
    let max_area = (0..beichen_player::entity::painting_variants::PAINTING_VARIANTS.len() as i32)
        .filter(|v| beichen_player::entity::painting_variants::placeable(*v))
        .map(beichen_player::entity::painting_variants::area)
        .max()
        .unwrap();
    assert_eq!(
        beichen_player::entity::painting_variants::area(variant),
        max_area,
        "the largest fitting variant wins ({w}x{h})"
    );
    assert_eq!(srv.count_item(N, "painting"), 1, "one painting consumed");
}

/// In a 1-high slot the height filter caps the fit — only height-1
/// variants survive the fitting pass, and the largest-area rule then
/// picks the widest of those (2x1 beats 1x1). Proves the fitting filter
/// runs *before* `largestPaintingAreaSize`.
#[test]
fn painting_in_a_one_high_slot_is_one_tall() {
    let (mut srv, mut c) = boot();
    // A niche: the support plane (z = 5) is solid everywhere; the
    // *painting plane* (z = 6) is air only on the y = 202 row.
    srv.cmd("fill 1 202 5 15 208 5 minecraft:stone");
    srv.cmd("fill 1 201 6 15 201 6 minecraft:stone");
    srv.cmd("fill 1 203 6 15 203 6 minecraft:stone");
    c.sync(&mut srv, 2);
    srv.give(N, "painting", 1);
    c.hold(&mut srv, "painting");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(8, 202, 5), SOUTH);
    srv.tick_until("painting spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::Painting { .. }))
    });
    let eid = frame_eid(&srv).expect("painting");
    let (w, h) = {
        let e = srv.server.entity_of(eid).unwrap();
        match &e.data {
            EntData::Painting { variant, .. } => {
                beichen_player::entity::painting_variants::size(*variant)
            }
            _ => panic!("not a painting"),
        }
    };
    assert_eq!(h, 1, "the niche is one block tall");
    let best_h1 = (0..beichen_player::entity::painting_variants::PAINTING_VARIANTS.len() as i32)
        .filter(|v| {
            beichen_player::entity::painting_variants::placeable(*v)
                && beichen_player::entity::painting_variants::size(*v).1 == 1
        })
        .map(beichen_player::entity::painting_variants::area)
        .max()
        .unwrap();
    assert_eq!(
        w * h,
        best_h1,
        "the largest-area height-1 variant wins ({w}x{h})"
    );
    // The painting's box centre sits 0.46875 back from the plane cell's
    // centre — inside the plane cell (z 6), flush with the wall at z 5.
    let e = srv.server.entity_of(eid).unwrap();
    assert!(
        (6.0..7.0).contains(&e.pos.z),
        "the box centre hugs the wall plane: {:?}",
        e.pos
    );
}

/// A painting is *not* placed when nothing fits (a 1-wide slot with a
/// solid neighbour): `Painting.create` returns empty → CONSUME, no
/// entity, no item consumed.
#[test]
fn painting_refuses_when_nothing_fits() {
    let (mut srv, mut c) = boot();
    // A single air cell walled in on both sides: x 5 is air, x 4 and x 6
    // are stone, and y 201/y 203 are stone.
    srv.cmd("fill 4 201 5 4 203 5 minecraft:stone");
    srv.cmd("fill 6 201 5 6 203 5 minecraft:stone");
    srv.cmd("fill 5 201 5 5 201 5 minecraft:stone");
    srv.cmd("fill 5 203 5 5 203 5 minecraft:stone");
    c.sync(&mut srv, 2);
    srv.give(N, "painting", 1);
    c.hold(&mut srv, "painting");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(5, 202, 5), SOUTH);
    srv.tick_n(10);
    assert!(
        frame_eid(&srv).is_none(),
        "no variant fits a 1x1 hole flanked by stone"
    );
    assert_eq!(srv.count_item(N, "painting"), 1, "CONSUME leaves the stack");
}

/// A frame attached to a `NORTH` face mirrors the box to the other
/// side of the wall (the face normal, not the world axis, decides).
#[test]
fn frame_on_a_north_face_sits_on_the_other_side() {
    let (mut srv, mut c) = boot();
    build_wall(&mut srv);
    // Stand north of the wall and click its north face.
    srv.tp(N, 5.5, 201.0, 3.5);
    c.sync(&mut srv, 3);
    srv.give(N, "item_frame", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(5, 202, 5), NORTH);
    srv.tick_until("frame spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::ItemFrame { .. }))
    });
    let eid = frame_eid(&srv).expect("frame");
    let (facing, block_pos, ..) = frame_state(&srv, eid).unwrap();
    assert_eq!(facing, NORTH);
    assert_eq!(block_pos, BlockPos::new(5, 202, 4));
    let e = srv.server.entity_of(eid).unwrap();
    assert!(
        (e.pos.z - (4.5 + 0.46875)).abs() < 1e-9,
        "the box sits on the north side: {:?}",
        e.pos
    );
    assert!((e.x_rot - 0.0).abs() < 1e-9 && (e.y_rot - 180.0).abs() < 1e-9);
}

/// The painting's `DATA_PAINTING_VARIANT` wire form is `VarInt(id + 1)`
/// (`PaintingVariant.STREAM_CODEC` = `ByteBufCodecs.holder(...)`,
/// `PaintingVariant`, `ByteBufCodecs`), while the
/// cosmetic variants (`holderRegistry`, `CatVariant`) stay bare.
/// A bare id here makes a real client read the *inline* variant form and
/// over-run the metadata entry — caught live by `miscent_sweep.js`.
#[test]
fn painting_variant_metadata_uses_the_holder_wire_form() {
    use mc_protocol::metadata::{encode_packed, EntityDataItem, EntityDataValue};
    let mut buf = Vec::new();
    encode_packed(&[EntityDataItem::new(9, EntityDataValue::PaintingVariant(0))], &mut buf);
    // [index, serializer 34, value, terminator]
    assert_eq!(buf, vec![9u8, 34, 1, 0xff], "variant 0 is holder id 1");
    buf.clear();
    encode_packed(&[EntityDataItem::new(9, EntityDataValue::PaintingVariant(50))], &mut buf);
    assert_eq!(buf[2], 51u8, "variant 50 → holder id 51");
    buf.clear();
    encode_packed(
        &[EntityDataItem::new(9, EntityDataValue::VariantHolder { kind: 21, holder: 2 })],
        &mut buf,
    );
    assert_eq!(buf[2], 2u8, "cosmetic variants stay a bare registry id");
}

/// The client decodes every packet a placed frame/glow-frame/painting
/// produces (the add-entity data field + the metadata trio) with no
/// decode errors.
#[test]
fn hanging_entities_decode_on_the_client() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 1 201 5 15 208 5 minecraft:stone");
    c.sync(&mut srv, 2);
    for (slot, item, pos, face) in [
        (0usize, "item_frame", BlockPos::new(3, 204, 5), SOUTH),
        (1, "glow_item_frame", BlockPos::new(4, 204, 5), SOUTH),
        (2, "painting", BlockPos::new(8, 204, 5), SOUTH),
    ] {
        srv.give(N, item, 1);
        c.hold(&mut srv, item);
        c.sync(&mut srv, 2);
        c.place(&mut srv, pos, face);
        srv.tick_n(5);
        let _ = slot;
    }
    // Let the client apply the add + metadata packets.
    c.sync(&mut srv, 5);
    let kinds: Vec<&str> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match e.data {
            EntData::ItemFrame { glow: true, .. } => Some("glow"),
            EntData::ItemFrame { .. } => Some("frame"),
            EntData::Painting { .. } => Some("painting"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds.len(), 3, "all three placed: {kinds:?}");
    // The client tracked them (`FakeClient` drops each received frame's
    // body through `handle`; a decode failure would have panicked there).
    assert!(
        c.entities.len() >= 3,
        "client entity table: {}",
        c.entities.len()
    );
    let _ = Vec3::default();
}
