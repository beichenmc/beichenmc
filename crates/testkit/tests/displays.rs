//! `Display` (`Display`) + `BlockDisplay`/`ItemDisplay`/`TextDisplay` —
//! the plugin-facing render entities: the shared transformation /
//! interpolation / billboard / brightness / shadow / glow metadata, the
//! per-kind payload and the NBT round trip.
//!
//! Vanilla anchors: `defineSynchedData` (`Display`),
//! `addAdditionalSaveData`/`readAdditionalSaveData`, the
//! subclass payloads (`BlockDisplay`, `ItemDisplay`,
//! `TextDisplay`) and `TextDisplay`'s style flags.
//!
//! A display is data-only on the server: `Display.tick` never calls
//! `super.tick()`, so a display's own counters do not advance and its
//! metadata is exactly what `/summon`/plugins wrote.

use beichen_player::entity::store::{DisplayKind, EntData};
use beichen_testkit::TestServer;
use mc_protocol::metadata::EntityDataValue;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn summon_nbt(srv: &mut TestServer, what: &str, nbt: &str) -> i32 {
    let out = srv.cmd(&format!("summon {what} 2.5 202 2.5 {nbt}"));
    assert!(out.contains("Summoned"), "summon {what} {nbt} failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == format!("minecraft:{what}"))
        .map(|e| e.eid)
        .last()
        .unwrap_or_else(|| panic!("{what} missing after summon"))
}

fn meta_at(srv: &TestServer, eid: i32, index: u8) -> Option<EntityDataValue> {
    let e = srv.server.entity_of(eid)?;
    e.full_meta()
        .iter()
        .find(|i| i.index == index)
        .map(|i| i.value.clone())
}

/// `BlockDisplay`: `block_state`(23) plus the shared transformation.
#[test]
fn block_display_metadata_and_nbt() {
    let mut srv = boot();
    let out = srv.cmd(
        "summon minecraft:block_display 2.5 202 2.5 \
         {block_state:{Name:\"minecraft:gold_block\"},translation:[1.0f,2.0f,3.0f],\
          scale:[2.0f,2.0f,2.0f],billboard:\"center\",view_range:2.0f,width:1.5f,height:2.5f,\
          glow_color_override:16711680,brightness:{block:15,sky:8},interpolation_duration:20}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Display { .. }))
        .map(|e| e.eid)
        .expect("display");
    // The shared set at indices 11/12/15/17/20/21/22 and the payload at 23.
    assert!(matches!(meta_at(&srv, eid, 11), Some(EntityDataValue::Vector3(x, y, z))
        if (x - 1.0).abs() < 1e-6 && (y - 2.0).abs() < 1e-6 && (z - 3.0).abs() < 1e-6));
    assert!(matches!(meta_at(&srv, eid, 12), Some(EntityDataValue::Vector3(x, _, _)) if (x - 2.0).abs() < 1e-6));
    assert!(matches!(meta_at(&srv, eid, 15), Some(EntityDataValue::Byte(3))), "billboard center");
    assert!(matches!(meta_at(&srv, eid, 17), Some(EntityDataValue::Float(v)) if (v - 2.0).abs() < 1e-6));
    assert!(matches!(meta_at(&srv, eid, 20), Some(EntityDataValue::Float(v)) if (v - 1.5).abs() < 1e-6));
    assert!(matches!(meta_at(&srv, eid, 21), Some(EntityDataValue::Float(v)) if (v - 2.5).abs() < 1e-6));
    assert!(matches!(meta_at(&srv, eid, 22), Some(EntityDataValue::Int(16711680))));
    // `DATA_TRANSFORMATION_INTERPOLATION_DURATION_ID` is index 9 (`Display`).
    assert!(matches!(meta_at(&srv, eid, 9), Some(EntityDataValue::Int(20))), "interpolation_duration");
    match meta_at(&srv, eid, 23) {
        Some(EntityDataValue::BlockState(s)) => {
            assert_eq!(s.block().name(), "minecraft:gold_block");
        }
        other => panic!("index 23 is the block state: {other:?}"),
    }
    // The NBT round trip keeps the block state and the shared fields.
    let e = srv.server.entity_of(eid).unwrap();
    let tag = beichen_player::entity::nbt::entity_to_nbt(e);
    let reloaded = beichen_player::entity::nbt::entity_from_nbt(&tag);
    match reloaded {
        beichen_player::entity::nbt::EntityLoad::Live(l) => match &l.data {
            EntData::Display { kind, billboard, view_range, width, .. } => {
                match &**kind {
                    DisplayKind::Block(s) => {
                        assert_eq!(s.block().name(), "minecraft:gold_block")
                    }
                    _ => panic!("reloaded as another display kind"),
                }
                assert_eq!(*billboard, 3);
                assert!((view_range - 2.0).abs() < 1e-6);
                assert!((width - 1.5).abs() < 1e-6);
            }
            _ => panic!("reloaded as another entity"),
        },
        _ => panic!("not live"),
    }
}

/// `ItemDisplay`: `item`(23) + `item_display`(24).
#[test]
fn item_display_metadata_and_nbt() {
    let mut srv = boot();
    let out = srv.cmd(
        "summon minecraft:item_display 3.5 202 3.5 \
         {item:{id:\"minecraft:diamond_sword\",count:1},item_display:\"head\",\
          shadow_radius:0.5f,shadow_strength:0.75f}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Display { .. }))
        .map(|e| e.eid)
        .expect("display");
    match meta_at(&srv, eid, 23) {
        Some(EntityDataValue::ItemStack(slot)) => {
            let stack = slot.0.expect("item stack present");
            assert_eq!(stack.item.name(), "minecraft:diamond_sword");
        }
        other => panic!("index 23 is the item stack: {other:?}"),
    }
    assert!(
        matches!(meta_at(&srv, eid, 24), Some(EntityDataValue::Byte(5))),
        "item_display head = 5"
    );
    assert!(matches!(meta_at(&srv, eid, 18), Some(EntityDataValue::Float(v)) if (v - 0.5).abs() < 1e-6));
    assert!(matches!(meta_at(&srv, eid, 19), Some(EntityDataValue::Float(v)) if (v - 0.75).abs() < 1e-6));
}

/// `TextDisplay`: `text`(23), `line_width`(24), `background`(25),
/// `text_opacity`(26) and the style flags(27).
#[test]
fn text_display_metadata_and_style_flags() {
    let mut srv = boot();
    let out = srv.cmd(
        "summon minecraft:text_display 4.5 202 4.5 \
         {text:'{\"text\":\"hello\"}',line_width:120,background:0,text_opacity:-1b,\
          shadow:0b,see_through:1b,default_background:1b,alignment:\"left\"}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Display { .. }))
        .map(|e| e.eid)
        .expect("display");
    match meta_at(&srv, eid, 23) {
        Some(EntityDataValue::Component(text)) => match &text.content {
            mc_protocol::text::TextContent::Text(s) => assert_eq!(s, "hello"),
            other => panic!("component content: {other:?}"),
        },
        other => panic!("index 23 is the component: {other:?}"),
    }
    assert!(matches!(meta_at(&srv, eid, 24), Some(EntityDataValue::Int(120))));
    assert!(matches!(meta_at(&srv, eid, 25), Some(EntityDataValue::Int(0))));
    assert!(matches!(meta_at(&srv, eid, 26), Some(EntityDataValue::Byte(-1))));
    // shadow OFF (bit 1 clear), see_through ON (bit 2), default_background
    // ON (bit 4), alignment left (1 << 3) → 0 | 2 | 4 | 8 = 14.
    assert!(
        matches!(meta_at(&srv, eid, 27), Some(EntityDataValue::Byte(14))),
        "style flags: {:?}",
        meta_at(&srv, eid, 27)
    );
    // The round trip keeps the text and the flags.
    let e = srv.server.entity_of(eid).unwrap();
    let tag = beichen_player::entity::nbt::entity_to_nbt(e);
    let reloaded = beichen_player::entity::nbt::entity_from_nbt(&tag);
    match reloaded {
        beichen_player::entity::nbt::EntityLoad::Live(l) => match &l.data {
            EntData::Display { kind, .. } => match &**kind {
                DisplayKind::Text { line_width, style_flags, .. } => {
                    assert_eq!(*line_width, 120);
                    assert_eq!(*style_flags, 14);
                }
                _ => panic!("reloaded as another kind"),
            },
            _ => panic!("reloaded as another kind"),
        },
        _ => panic!("not live"),
    }
    let _ = summon_nbt(&mut srv, "text_display", "{}");
}

/// The debug `/summon` arms exist for all three kinds (no NBT needed).
#[test]
fn display_debug_summons_work() {
    let mut srv = boot();
    for what in ["block_display", "item_display", "text_display"] {
        let out = srv.cmd(&format!("summon minecraft:{what} 1.5 205 1.5"));
        assert!(out.contains("Summoned"), "{what}: {out}");
    }
    let count = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Display { .. }))
        .count();
    assert_eq!(count, 3, "all three displays exist");
}
