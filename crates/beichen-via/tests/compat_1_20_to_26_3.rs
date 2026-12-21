//! Exhaustive multi-layer test suite for `beichen-via` covering ALL 15 Minecraft Java Edition
//! protocol versions from `1.20 / 1.20.1 (763)` through `26.3 (777)`:
//!
//! - Layer 1: Mappings (all 225 version pairs, renames, fallbacks, WASM `init_from_bytes`)
//! - Layer 2: Wire, Named (`763`) vs Nameless (`764+`) NBT, and 3-regime Text (JSON / camelCase / snake_case)
//! - Layer 3: Items (Legacy NBT `763..=765` <-> Data Components `766..=777`, 766/767/768 deltas, Merchants, HashedSlot)
//! - Layer 4: Chunks + Block Entities + Heightmaps, Particles, Brigadier Commands, Entity Metadata
//! - Layer 5: Login, Configuration (`763` virtual bridge, `764..=765` legacy codec), Play S2C & C2S
//! - Layer 6: Security / malformed input hardening for `763..=768`

use beichen_via::commands::{rewrite_commands_tree, translate_commands};
use beichen_via::config_phase::build_legacy_registry_codec_nbt;
use beichen_via::items::{translate_merchant_offers, translate_slot, translate_untrusted_slot};
use beichen_via::particles::{translate_particle, translate_particle_split};
use beichen_via::text::{copy_text_nbt, read_text_ver, write_text_ver};
use beichen_via::wire::*;
use beichen_via::{
    ConfigClientbound, ConfigServerbound, LoginClientbound, LoginServerbound, Phase,
    PlayClientbound, PlayServerbound, ProtocolVersion, RegistryKind, ViaMappings, ViaSession,
};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::Encode;
use uuid::Uuid;

macro_rules! require_via_mappings {
    () => {
        match ViaMappings::try_multi_version() {
            Ok(maps) => maps,
            Err(_) => {
                eprintln!(
                    "skipping test: optional runtime `via/mappings.bin.zlib` not present \
                     (generate locally via `python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib`)"
                );
                return;
            }
        }
    };
}

// ============================================================================
// LAYER 1: Mappings (all 15 versions, all 225 pairs, WASM init_from_bytes)
// ============================================================================

#[test]
fn layer1_mappings_all_15_versions_225_pairs_and_wasm_init_from_bytes() {
    // Exercise WASM/in-memory initialization path (`init_from_bytes` is idempotent if already loaded)
    let Ok(path) = ViaMappings::resolve_mappings_path() else {
        eprintln!(
            "skipping layer1 test: optional runtime `via/mappings.bin.zlib` not present              (generate locally via `python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib`)"
        );
        return;
    };
    let raw_bytes = std::fs::read(&path).expect("read resolved via/mappings.bin.zlib");
    ViaMappings::init_from_bytes(&raw_bytes).expect("init_from_bytes must succeed");
    let maps = require_via_mappings!();
    assert_eq!(ProtocolVersion::ALL.len(), 17);

    // Feature flags across every single version boundary
    for &v in &ProtocolVersion::ALL {
        assert_eq!(v.has_configuration_phase(), v >= ProtocolVersion::V1_20_2, "{v}");
        assert_eq!(v.has_nameless_nbt(), v >= ProtocolVersion::V1_20_2, "{v}");
        assert_eq!(v.has_nbt_text(), v >= ProtocolVersion::V1_20_3, "{v}");
        assert_eq!(v.has_data_components(), v >= ProtocolVersion::V1_20_5, "{v}");
    }

    // All 225 (src, dst) pairs: air=0, stone, grass<->short_grass, scute<->turtle_scute, boat<->oak_boat, attributes
    for &a in &ProtocolVersion::ALL {
        for &b in &ProtocolVersion::ALL {
            assert_eq!(maps.map_block_state(a, b, 0), 0, "air {a}->{b}");

            let stone_a = maps.registry_id_by_name(RegistryKind::Item, a, "minecraft:stone").unwrap();
            let stone_b = maps.registry_id_by_name(RegistryKind::Item, b, "minecraft:stone").unwrap();
            assert_eq!(
                maps.map_registry(RegistryKind::Item, a, b, stone_a),
                Some(stone_b),
                "stone item {a}->{b}"
            );

            let sword_a = maps
                .registry_id_by_name(RegistryKind::Item, a, "minecraft:diamond_sword")
                .unwrap();
            let sword_b = maps
                .registry_id_by_name(RegistryKind::Item, b, "minecraft:diamond_sword")
                .unwrap();
            assert_eq!(
                maps.map_registry(RegistryKind::Item, a, b, sword_a),
                Some(sword_b),
                "diamond_sword {a}->{b}"
            );

            // scute (<=765) <-> turtle_scute (>=766)
            let scute_name_a = if a <= ProtocolVersion::V1_20_3 {
                "minecraft:scute"
            } else {
                "minecraft:turtle_scute"
            };
            let scute_name_b = if b <= ProtocolVersion::V1_20_3 {
                "minecraft:scute"
            } else {
                "minecraft:turtle_scute"
            };
            let sc_a = maps.registry_id_by_name(RegistryKind::Item, a, scute_name_a).unwrap();
            let sc_b = maps.registry_id_by_name(RegistryKind::Item, b, scute_name_b).unwrap();
            assert_eq!(
                maps.map_registry(RegistryKind::Item, a, b, sc_a),
                Some(sc_b),
                "scute/turtle_scute {a}->{b}"
            );

            // boat (<=767) <-> oak_boat (>=768)
            let boat_a = if a <= ProtocolVersion::V1_21 {
                "minecraft:boat"
            } else {
                "minecraft:oak_boat"
            };
            let boat_b = if b <= ProtocolVersion::V1_21 {
                "minecraft:boat"
            } else {
                "minecraft:oak_boat"
            };
            let eb_a = maps.registry_id_by_name(RegistryKind::EntityType, a, boat_a).unwrap();
            let eb_b = maps.registry_id_by_name(RegistryKind::EntityType, b, boat_b).unwrap();
            assert_eq!(
                maps.map_registry(RegistryKind::EntityType, a, b, eb_a),
                Some(eb_b),
                "boat/oak_boat {a}->{b}"
            );

            // generic.max_health (<=767) <-> max_health (>=768)
            let mh_a = if a <= ProtocolVersion::V1_21 {
                "minecraft:generic.max_health"
            } else {
                "minecraft:max_health"
            };
            let mh_b = if b <= ProtocolVersion::V1_21 {
                "minecraft:generic.max_health"
            } else {
                "minecraft:max_health"
            };
            let am_a = maps.registry_id_by_name(RegistryKind::Attribute, a, mh_a).unwrap();
            let am_b = maps.registry_id_by_name(RegistryKind::Attribute, b, mh_b).unwrap();
            assert_eq!(
                maps.map_registry(RegistryKind::Attribute, a, b, am_a),
                Some(am_b),
                "max_health attribute {a}->{b}"
            );
        }
    }

    // Legacy RegistryCodec synthesis for 763, 764, 765
    for ver in [ProtocolVersion::V1_20, ProtocolVersion::V1_20_2, ProtocolVersion::V1_20_3] {
        let codec = build_legacy_registry_codec_nbt(ver);
        let root = codec.as_compound().expect("codec must be compound");
        assert!(root.get("minecraft:dimension_type").is_some(), "{ver} missing dimension_type");
        assert!(root.get("minecraft:worldgen/biome").is_some(), "{ver} missing biome");
        assert!(root.get("minecraft:damage_type").is_some(), "{ver} missing damage_type");
    }

    // Static Enchantment registry for 763..=766, synced enchantment registry for 767..=777
    for ver in [
        ProtocolVersion::V1_20,
        ProtocolVersion::V1_20_2,
        ProtocolVersion::V1_20_3,
        ProtocolVersion::V1_20_5,
    ] {
        assert!(
            maps.registry_id_by_name(RegistryKind::Enchantment, ver, "minecraft:sharpness")
                .is_some(),
            "{ver} must have static sharpness enchantment"
        );
    }
    for &ver in &ProtocolVersion::ALL {
        if ver >= ProtocolVersion::V1_21 {
            assert!(
                maps.synced_registry(ver, "minecraft:enchantment").is_some(),
                "{ver} must have synced minecraft:enchantment"
            );
        }
    }
}

// ============================================================================
// LAYER 2: Wire, Named (763) vs Nameless (764+) NBT, and 3-Regime Text
// ============================================================================

#[test]
fn layer2_wire_nbt_named_763_vs_nameless_764_plus_and_null_tag() {
    let mut comp = Compound::new();
    comp.put_str("k", "val");
    comp.put_int("n", 42);
    let tag = Tag::Compound(comp);

    // 763 named-root compound starts with 0x0A 0x00 0x00
    let mut b763 = Vec::new();
    try_write_nbt_ver(&mut b763, &tag, ProtocolVersion::V1_20).unwrap();
    assert_eq!(&b763[..3], &[0x0A, 0x00, 0x00], "763 must emit named-root compound");

    // 764+ nameless compound starts with 0x0A followed immediately by child tag (NOT 0x00 0x00)
    let mut b764 = Vec::new();
    try_write_nbt_ver(&mut b764, &tag, ProtocolVersion::V1_20_2).unwrap();
    assert_eq!(b764[0], 0x0A);
    assert_eq!(b763.len(), b764.len() + 2);

    // Roundtrip copy_nbt_ver across 763 <-> 764 <-> 777
    let mut out_764 = Vec::new();
    copy_nbt_ver(&mut b763.as_slice(), &mut out_764, ProtocolVersion::V1_20, ProtocolVersion::V1_20_2)
        .unwrap();
    assert_eq!(out_764, b764);

    let mut out_763 = Vec::new();
    copy_nbt_ver(&mut b764.as_slice(), &mut out_763, ProtocolVersion::V26_3, ProtocolVersion::V1_20)
        .unwrap();
    assert_eq!(out_763, b763);

    // Tag::End (null NBT) roundtrip
    let mut end763 = Vec::new();
    try_write_nbt_ver(&mut end763, &Tag::End, ProtocolVersion::V1_20).unwrap();
    assert_eq!(end763, &[0x00]);
    let mut r = end763.as_slice();
    assert_eq!(read_nbt_ver(&mut r, ProtocolVersion::V1_20).unwrap(), Tag::End);
    assert!(r.is_empty());
}

#[test]
fn layer2_text_three_regimes_json_camelcase_snakecase_all_15_versions() {
    // Build a 26.3 (snake_case NBT) rich text component with bold/italic booleans, click_event, hover_event
    let mut click = Compound::new();
    click.put_str("action", "open_url");
    click.put_str("url", "https://beichenmc.example");

    let mut hover = Compound::new();
    hover.put_str("action", "show_text");
    hover.insert("value", Tag::String("Click me!".into()));

    let mut root = Compound::new();
    root.put_str("text", "Hello ");
    root.put_byte("bold", 1);
    root.put_byte("italic", 0);
    root.put_str("color", "gold");
    root.insert("click_event", Tag::Compound(click));
    root.insert("hover_event", Tag::Compound(hover));
    let mut extra_child = Compound::new();
    extra_child.put_str("text", "Beichen");
    extra_child.put_byte("underlined", 1);
    root.insert("extra", Tag::List(List(vec![Tag::Compound(extra_child)])));
    let orig = Tag::Compound(root);

    let mut wire_263 = Vec::new();
    write_text_ver(&mut wire_263, &orig, ProtocolVersion::V26_3).unwrap();

    for &ver in &ProtocolVersion::ALL {
        let mut wire_v = Vec::new();
        copy_text_nbt(&mut wire_263.as_slice(), &mut wire_v, ProtocolVersion::V26_3, ver)
            .unwrap_or_else(|e| panic!("26.3 -> {ver} text failed: {e}"));

        // Verify 763/764 emit valid JSON string with real JSON booleans & camelCase events!
        if !ver.has_nbt_text() {
            let mut r = wire_v.as_slice();
            let json_str = read_str_max(&mut r, 262_144).expect("763/764 text must be JSON string");
            assert!(r.is_empty());
            let parsed: serde_json::Value = serde_json::from_str(&json_str)
                .unwrap_or_else(|e| panic!("{ver} invalid JSON `{json_str}`: {e}"));
            assert_eq!(parsed["bold"], serde_json::json!(true), "{ver} bold must be JSON bool");
            assert_eq!(parsed["italic"], serde_json::json!(false), "{ver} italic must be JSON bool");
            assert_eq!(parsed["clickEvent"]["action"], serde_json::json!("open_url"));
            assert_eq!(parsed["clickEvent"]["value"], serde_json::json!("https://beichenmc.example"));
            assert_eq!(parsed["hoverEvent"]["action"], serde_json::json!("show_text"));
            assert_eq!(parsed["extra"][0]["underlined"], serde_json::json!(true));
        } else {
            // 765..=769 must have camelCase clickEvent; 770+ must have snake_case click_event
            let mut r = wire_v.as_slice();
            let tag_v = read_text_ver(&mut r, ver).unwrap();
            let c = tag_v.as_compound().unwrap();
            if ver < ProtocolVersion::V1_21_5 {
                assert!(c.get("clickEvent").is_some(), "{ver} must use camelCase clickEvent");
                assert!(c.get("click_event").is_none(), "{ver} must not use snake_case click_event");
            } else {
                assert!(c.get("click_event").is_some(), "{ver} must use snake_case click_event");
                assert!(c.get("clickEvent").is_none(), "{ver} must not use camelCase clickEvent");
            }
        }

        // Roundtrip back to 26.3!
        let mut back_263 = Vec::new();
        copy_text_nbt(&mut wire_v.as_slice(), &mut back_263, ver, ProtocolVersion::V26_3)
            .unwrap_or_else(|e| panic!("{ver} -> 26.3 text failed: {e}"));
        let back_tag = read_text_ver(&mut back_263.as_slice(), ProtocolVersion::V26_3).unwrap();
        let bc = back_tag.as_compound().unwrap();
        assert_eq!(bc.get_str("text"), Some("Hello "), "{ver} text mismatch");
        assert_eq!(bc.get_byte("bold"), Some(1), "{ver} bold mismatch");
        assert_eq!(bc.get_byte("italic"), Some(0), "{ver} italic mismatch");
        let bclick = bc.get("click_event").and_then(|t| t.as_compound()).expect("click_event");
        assert_eq!(bclick.get_str("action"), Some("open_url"), "{ver} click action");
        assert_eq!(bclick.get_str("url"), Some("https://beichenmc.example"), "{ver} click url");
    }
}

// ============================================================================
// LAYER 3: Items (Legacy NBT 763..=765 <-> Data Components 766..=777, Deltas, Merchants)
// ============================================================================

#[test]
fn layer3_legacy_nbt_items_763_765_bidirectional_with_modern_components() {
    let maps = require_via_mappings!();
    let sword_263 = maps
        .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_3, "minecraft:diamond_sword")
        .unwrap();
    let cid_name = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_3, "minecraft:custom_name")
        .unwrap();
    let cid_lore = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_3, "minecraft:lore")
        .unwrap();
    let cid_dmg = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_3, "minecraft:damage")
        .unwrap();
    let cid_unb = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_3, "minecraft:unbreakable")
        .unwrap();
    let cid_cmd = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_3, "minecraft:custom_model_data")
        .unwrap();
    let cid_ench = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_3, "minecraft:enchantments")
        .unwrap();
    let sharp_263 = maps
        .synced_registry(ProtocolVersion::V26_3, "minecraft:enchantment")
        .unwrap()
        .entries
        .iter()
        .position(|(k, _)| k == "minecraft:sharpness")
        .unwrap() as i32;

    // Encode a rich 26.3 Diamond Sword slot
    let mut slot_263 = Vec::new();
    write_varint(&mut slot_263, 1); // count
    write_varint(&mut slot_263, sword_263);
    write_varint(&mut slot_263, 6); // added components
    write_varint(&mut slot_263, 0); // removed
    // 1. custom_name
    write_varint(&mut slot_263, cid_name);
    write_nbt(&mut slot_263, &Tag::String("Excalibur".into()));
    // 2. lore
    write_varint(&mut slot_263, cid_lore);
    write_varint(&mut slot_263, 1);
    write_nbt(&mut slot_263, &Tag::String("Forged in Beichen".into()));
    // 3. damage
    write_varint(&mut slot_263, cid_dmg);
    write_varint(&mut slot_263, 17);
    // 4. unbreakable (empty in 26.3)
    write_varint(&mut slot_263, cid_unb);
    // 5. custom_model_data (26.3: floats, flags, strings, colors)
    write_varint(&mut slot_263, cid_cmd);
    write_varint(&mut slot_263, 1);
    777.0f32.encode(&mut slot_263);
    write_varint(&mut slot_263, 0);
    write_varint(&mut slot_263, 0);
    write_varint(&mut slot_263, 0);
    // 6. enchantments (26.3: count + [id, lvl])
    write_varint(&mut slot_263, cid_ench);
    write_varint(&mut slot_263, 1);
    write_varint(&mut slot_263, sharp_263);
    write_varint(&mut slot_263, 5);

    // Translate to ALL 15 versions and roundtrip back to 26.3!
    for &ver in &ProtocolVersion::ALL {
        let mut out_v = Vec::new();
        translate_slot(&mut slot_263.as_slice(), &mut out_v, ProtocolVersion::V26_3, ver)
            .unwrap_or_else(|e| panic!("slot 26.3 -> {ver} failed: {e}"));

        // For 763..=765, inspect the legacy NBT structure directly!
        if !ver.has_data_components() {
            let mut r = out_v.as_slice();
            assert!(read_bool(&mut r).unwrap(), "{ver}: slot present");
            let item_v = read_varint(&mut r).unwrap();
            assert_eq!(
                item_v,
                maps.registry_id_by_name(RegistryKind::Item, ver, "minecraft:diamond_sword")
                    .unwrap()
            );
            assert_eq!(read_u8(&mut r).unwrap(), 1); // count
            let nbt = read_nbt_ver(&mut r, ver).expect("legacy slot NBT");
            assert!(r.is_empty(), "{ver}: trailing bytes after legacy slot");
            let c = nbt.as_compound().expect("legacy slot compound");
            assert_eq!(c.get_int("Damage"), Some(17), "{ver} Damage");
            assert_eq!(c.get_byte("Unbreakable"), Some(1), "{ver} Unbreakable");
            assert_eq!(c.get_int("CustomModelData"), Some(777), "{ver} CustomModelData");
            let disp = c.get("display").and_then(|t| t.as_compound()).expect("display");
            assert!(disp.get_str("Name").unwrap().contains("Excalibur"), "{ver} display.Name");
            let enchs = match c.get("Enchantments") {
                Some(Tag::List(l)) => l,
                _ => panic!("{ver} missing Enchantments list"),
            };
            assert_eq!(enchs.0.len(), 1);
            let e0 = enchs.0[0].as_compound().unwrap();
            assert_eq!(e0.get_str("id"), Some("minecraft:sharpness"));
            assert_eq!(e0.get_short("lvl"), Some(5));
        }

        // Roundtrip back to 26.3!
        let mut back = Vec::new();
        translate_slot(&mut out_v.as_slice(), &mut back, ver, ProtocolVersion::V26_3)
            .unwrap_or_else(|e| panic!("slot {ver} -> 26.3 failed: {e}"));
        let mut br = back.as_slice();
        assert_eq!(read_varint(&mut br).unwrap(), 1, "{ver} back count");
        assert_eq!(read_varint(&mut br).unwrap(), sword_263, "{ver} back item");
        let added = read_varint(&mut br).unwrap();
        assert!(added >= 6, "{ver} back added components ({added})");
    }
}

#[test]
fn layer3_component_deltas_766_767_768_769_and_legacy_potions() {
    let maps = require_via_mappings!();
    let apple_766 = maps
        .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V1_20_5, "minecraft:apple")
        .unwrap();

    // 1. 1.20.5 (766) slot with: food (766 layout), fire_resistant, attribute_modifiers (UUID+name), custom_model_data (VarInt), enchantments (static)
    let c_food = maps.registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V1_20_5, "minecraft:food").unwrap();
    let c_fr = maps.registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V1_20_5, "minecraft:fire_resistant").unwrap();
    let c_attr = maps.registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V1_20_5, "minecraft:attribute_modifiers").unwrap();
    let c_cmd = maps.registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V1_20_5, "minecraft:custom_model_data").unwrap();
    let c_ench = maps.registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V1_20_5, "minecraft:enchantments").unwrap();
    let sharp_766 = maps.registry_id_by_name(RegistryKind::Enchantment, ProtocolVersion::V1_20_5, "minecraft:sharpness").unwrap();
    let mh_766 = maps.registry_id_by_name(RegistryKind::Attribute, ProtocolVersion::V1_20_5, "minecraft:generic.max_health").unwrap();

    let mut slot_766 = Vec::new();
    write_varint(&mut slot_766, 1);
    write_varint(&mut slot_766, apple_766);
    write_varint(&mut slot_766, 5); // 5 added
    write_varint(&mut slot_766, 0); // 0 removed
    // food (766): nutrition, saturation, can_always_eat, eat_seconds, 0 effects
    write_varint(&mut slot_766, c_food);
    write_varint(&mut slot_766, 4);
    2.4f32.encode(&mut slot_766);
    write_bool(&mut slot_766, true);
    1.6f32.encode(&mut slot_766);
    write_varint(&mut slot_766, 0);
    // fire_resistant (empty in 766)
    write_varint(&mut slot_766, c_fr);
    // attribute_modifiers (766): 1 entry (attr_id, uuid, name, amount, op, slot) + show_in_tooltip
    write_varint(&mut slot_766, c_attr);
    write_varint(&mut slot_766, 1);
    write_varint(&mut slot_766, mh_766);
    Uuid::new_v4().encode(&mut slot_766);
    write_str(&mut slot_766, "bonus_hp");
    4.0f64.encode(&mut slot_766);
    write_varint(&mut slot_766, 0);
    write_varint(&mut slot_766, 1); // mainhand
    write_bool(&mut slot_766, true); // show_in_tooltip
    // custom_model_data (766): VarInt(123)
    write_varint(&mut slot_766, c_cmd);
    write_varint(&mut slot_766, 123);
    // enchantments (766): 1 static ench + show_in_tooltip
    write_varint(&mut slot_766, c_ench);
    write_varint(&mut slot_766, 1);
    write_varint(&mut slot_766, sharp_766);
    write_varint(&mut slot_766, 3);
    write_bool(&mut slot_766, true);

    for target in [
        ProtocolVersion::V1_20,
        ProtocolVersion::V1_20_2,
        ProtocolVersion::V1_20_3,
        ProtocolVersion::V1_21,
        ProtocolVersion::V1_21_2,
        ProtocolVersion::V1_21_4,
        ProtocolVersion::V1_21_5,
        ProtocolVersion::V26_3,
    ] {
        let mut out = Vec::new();
        translate_slot(&mut slot_766.as_slice(), &mut out, ProtocolVersion::V1_20_5, target)
            .unwrap_or_else(|e| panic!("766 delta slot -> {target} failed: {e}"));
        assert!(!out.is_empty(), "766 -> {target} empty");
        // Verify decoding back into 26.3 succeeds without trailing garbage
        let mut back = Vec::new();
        let mut r = out.as_slice();
        translate_slot(&mut r, &mut back, target, ProtocolVersion::V26_3)
            .unwrap_or_else(|e| panic!("delta slot {target} -> 26.3 failed: {e}"));
        assert!(r.is_empty(), "{target} -> 26.3 left {} trailing bytes", r.len());
    }

    // 2. Potion CustomPotionEffects (763) vs custom_potion_effects (764/765) -> 26.3 potion_contents
    let potion_763 = maps.registry_id_by_name(RegistryKind::Item, ProtocolVersion::V1_20, "minecraft:potion").unwrap();
    let mut eff = Compound::new();
    eff.put_byte("Id", 1); // speed
    eff.put_byte("Amplifier", 1);
    eff.put_int("Duration", 600);
    let mut ptag = Compound::new();
    ptag.put_str("Potion", "minecraft:swiftness");
    ptag.put_int("CustomPotionColor", 0x00FF88);
    ptag.insert("CustomPotionEffects", Tag::List(List(vec![Tag::Compound(eff)])));

    let mut pslot_763 = Vec::new();
    write_bool(&mut pslot_763, true);
    write_varint(&mut pslot_763, potion_763);
    pslot_763.push(1);
    try_write_nbt_ver(&mut pslot_763, &Tag::Compound(ptag), ProtocolVersion::V1_20).unwrap();

    for target in [ProtocolVersion::V1_20_2, ProtocolVersion::V1_20_5, ProtocolVersion::V1_21_2, ProtocolVersion::V26_3] {
        let mut out = Vec::new();
        translate_slot(&mut pslot_763.as_slice(), &mut out, ProtocolVersion::V1_20, target)
            .unwrap_or_else(|e| panic!("potion 763 -> {target} failed: {e}"));
        let mut back = Vec::new();
        let mut r = out.as_slice();
        translate_slot(&mut r, &mut back, target, ProtocolVersion::V1_20)
            .unwrap_or_else(|e| panic!("potion {target} -> 763 failed: {e}"));
        assert!(r.is_empty());
    }
}

#[test]
fn layer3_merchant_offers_and_container_click_hashed_slots_all_15_versions() {
    let maps = require_via_mappings!();
    let emerald_263 = maps.registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_3, "minecraft:emerald").unwrap();
    let bread_263 = maps.registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_3, "minecraft:bread").unwrap();

    // 26.3 MerchantOffers: container_id=1, 1 offer (1 emerald -> 3 bread)
    let mut mo_263 = Vec::new();
    write_varint(&mut mo_263, 1); // container_id
    write_varint(&mut mo_263, 1); // 1 offer
    // input_a (ItemCost): item, count, 0 exact predicates
    write_varint(&mut mo_263, emerald_263);
    write_varint(&mut mo_263, 1);
    write_varint(&mut mo_263, 0);
    // output (Slot): count=3, bread, 0 added, 0 removed
    write_varint(&mut mo_263, 3);
    write_varint(&mut mo_263, bread_263);
    write_varint(&mut mo_263, 0);
    write_varint(&mut mo_263, 0);
    // no input_b
    write_bool(&mut mo_263, false);
    // out_of_stock, uses, max_uses, xp, special_price, price_mult, demand
    write_bool(&mut mo_263, false);
    0i32.encode(&mut mo_263);
    12i32.encode(&mut mo_263);
    2i32.encode(&mut mo_263);
    0i32.encode(&mut mo_263);
    0.05f32.encode(&mut mo_263);
    0i32.encode(&mut mo_263);
    // villager_level, villager_xp, show_progress, can_restock
    write_varint(&mut mo_263, 1);
    write_varint(&mut mo_263, 10);
    write_bool(&mut mo_263, true);
    write_bool(&mut mo_263, true);

    for &ver in &ProtocolVersion::ALL {
        let mut out_v = Vec::new();
        translate_merchant_offers(&mut mo_263.as_slice(), &mut out_v, ProtocolVersion::V26_3, ver)
            .unwrap_or_else(|e| panic!("MerchantOffers 26.3 -> {ver} failed: {e}"));
        let mut back = Vec::new();
        let mut r = out_v.as_slice();
        translate_merchant_offers(&mut r, &mut back, ver, ProtocolVersion::V26_3)
            .unwrap_or_else(|e| panic!("MerchantOffers {ver} -> 26.3 failed: {e}"));
        assert!(r.is_empty(), "MerchantOffers {ver} -> 26.3 trailing bytes");
        assert_eq!(back, mo_263, "MerchantOffers roundtrip mismatch via {ver}");
    }

    // ContainerClick across Legacy Slot (763..=765), Component Slot (766..=769), HashedSlot (770..=777)
    for &client_v in &ProtocolVersion::ALL {
        let mut sess = ViaSession::new(client_v, ProtocolVersion::V26_3);
        let click_id = maps.play_c2s(client_v, PlayServerbound::ContainerClick).unwrap();
        let stone_v = maps.registry_id_by_name(RegistryKind::Item, client_v, "minecraft:stone").unwrap();

        let mut body = Vec::new();
        if client_v <= ProtocolVersion::V1_21 {
            body.push(0u8); // u8 container_id
        } else {
            write_varint(&mut body, 0); // VarInt container_id
        }
        write_varint(&mut body, 5); // state_id
        36i16.encode(&mut body); // slot
        0i8.encode(&mut body); // button
        write_varint(&mut body, 0); // mode
        write_varint(&mut body, 1); // 1 changed slot
        36i16.encode(&mut body);
        if !client_v.has_data_components() {
            write_bool(&mut body, true);
            write_varint(&mut body, stone_v);
            body.push(16);
            body.push(0x00); // Tag::End
            // carried empty
            write_bool(&mut body, false);
        } else if client_v < ProtocolVersion::V1_21_5 {
            write_varint(&mut body, 16);
            write_varint(&mut body, stone_v);
            write_varint(&mut body, 0);
            write_varint(&mut body, 0);
            write_varint(&mut body, 0); // carried empty
        } else {
            write_bool(&mut body, true);
            write_varint(&mut body, stone_v);
            write_varint(&mut body, 16);
            write_varint(&mut body, 0);
            write_varint(&mut body, 0);
            write_bool(&mut body, false); // carried empty
        }

        let out = sess
            .translate_serverbound(Phase::Play, click_id, &body)
            .unwrap_or_else(|e| panic!("ContainerClick {client_v} -> 26.3 failed: {e}"));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, maps.play_c2s(ProtocolVersion::V26_3, PlayServerbound::ContainerClick).unwrap());
    }
}

// ============================================================================
// LAYER 4: Chunks + Block Entities, Particles, Commands, Entity Metadata
// ============================================================================

#[test]
fn layer4_chunks_with_block_entities_and_heightmaps_all_15_versions() {
    let maps = require_via_mappings!();
    let sign_be_263 = maps
        .registry_id_by_name(RegistryKind::BlockEntityType, ProtocolVersion::V26_3, "minecraft:sign")
        .unwrap();

    // Build 26.3 chunk with heightmap, non-air block, AND sign block entity NBT
    let mut body_263 = Vec::new();
    3i32.encode(&mut body_263); // cx
    (-2i32).encode(&mut body_263); // cz
    write_varint(&mut body_263, 1); // 1 heightmap
    write_varint(&mut body_263, 4); // MOTION_BLOCKING
    write_varint(&mut body_263, 1);
    0x1234_5678i64.encode(&mut body_263);

    // 1 chunk section: single-valued stone (1) & biome 0
    let mut sec = Vec::new();
    4096i16.encode(&mut sec);
    0i16.encode(&mut sec);
    sec.push(0);
    write_varint(&mut sec, 1); // stone
    sec.push(0);
    write_varint(&mut sec, 0);
    write_byte_array(&mut body_263, &sec);

    // 1 block entity with compound NBT
    write_varint(&mut body_263, 1);
    body_263.push(0x34); // packed xz (3, 4)
    64i16.encode(&mut body_263);
    write_varint(&mut body_263, sign_be_263);
    let mut be_nbt = Compound::new();
    be_nbt.put_str("id", "minecraft:sign");
    be_nbt.put_byte("is_waxed", 1);
    write_nbt(&mut body_263, &Tag::Compound(be_nbt));

    // Light data (26.3 byte-array BitSets, canonical empty)
    for _ in 0..4 {
        write_byte_array(&mut body_263, &[]);
    }
    write_varint(&mut body_263, 0);
    write_varint(&mut body_263, 0);

    let id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::LevelChunkWithLight).unwrap();
    for &ver in &ProtocolVersion::ALL {
        let mut down = ViaSession::new(ver, ProtocolVersion::V26_3);
        down.play.current_sections = 1;
        let res = down
            .translate_clientbound(Phase::Play, id_263, &body_263)
            .unwrap_or_else(|e| panic!("Chunk 26.3 -> {ver} failed: {e}"));
        assert_eq!(res.len(), 1);

        // Verify 763 heightmaps compound starts with named root [0x0A, 0x00, 0x00] right after cx, cz (8 bytes)
        if ver == ProtocolVersion::V1_20 {
            assert_eq!(
                &res[0].1[8..11],
                &[0x0A, 0x00, 0x00],
                "763 chunk heightmaps must use named-root NBT"
            );
        }

        let mut up = ViaSession::new(ProtocolVersion::V26_3, ver);
        up.play.current_sections = 1;
        let back = up
            .translate_clientbound(Phase::Play, res[0].0, &res[0].1)
            .unwrap_or_else(|e| panic!("Chunk {ver} -> 26.3 failed: {e}"));
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].1, body_263, "Chunk+BE roundtrip mismatch via {ver}");
    }
}

#[test]
fn layer4_particles_and_level_particles_all_15_versions() {
    let maps = require_via_mappings!();
    let dust_263 = maps.registry_id_by_name(RegistryKind::ParticleType, ProtocolVersion::V26_3, "minecraft:dust").unwrap();
    let dct_263 = maps.registry_id_by_name(RegistryKind::ParticleType, ProtocolVersion::V26_3, "minecraft:dust_color_transition").unwrap();
    let ee_263 = maps.registry_id_by_name(RegistryKind::ParticleType, ProtocolVersion::V26_3, "minecraft:entity_effect").unwrap();
    let vib_263 = maps.registry_id_by_name(RegistryKind::ParticleType, ProtocolVersion::V26_3, "minecraft:vibration").unwrap();

    // 1. dust (26.3: i32 color + f32 scale)
    let mut p_dust = Vec::new();
    write_varint(&mut p_dust, dust_263);
    0x00FF_0000i32.encode(&mut p_dust); // red
    1.5f32.encode(&mut p_dust);

    // 2. dust_color_transition (26.3: i32 from, i32 to, f32 scale)
    let mut p_dct = Vec::new();
    write_varint(&mut p_dct, dct_263);
    0x00FF_0000i32.encode(&mut p_dct);
    0x0000_00FFi32.encode(&mut p_dct);
    2.0f32.encode(&mut p_dct);

    // 3. entity_effect (26.3: i32 argb)
    let mut p_ee = Vec::new();
    write_varint(&mut p_ee, ee_263);
    (0xFF00_FF00u32 as i32).encode(&mut p_ee);

    // 4. vibration (26.3: VarInt(0) block pos + i64 pos + VarInt ticks)
    let mut p_vib = Vec::new();
    write_varint(&mut p_vib, vib_263);
    write_varint(&mut p_vib, 0);
    0i64.encode(&mut p_vib);
    write_varint(&mut p_vib, 20);

    for &ver in &ProtocolVersion::ALL {
        for (label, raw) in [("dust", &p_dust), ("dct", &p_dct), ("ee", &p_ee), ("vib", &p_vib)] {
            let mut mid = Vec::new();
            translate_particle(&mut raw.as_slice(), &mut mid, ProtocolVersion::V26_3, ver)
                .unwrap_or_else(|e| panic!("particle {label} 26.3 -> {ver} failed: {e}"));
            let mut back = Vec::new();
            let mut r = mid.as_slice();
            translate_particle(&mut r, &mut back, ver, ProtocolVersion::V26_3)
                .unwrap_or_else(|e| panic!("particle {label} {ver} -> 26.3 failed: {e}"));
            assert!(r.is_empty(), "particle {label} {ver} trailing bytes");
        }

        // Test split particle helper for 763..=765 LevelParticles
        let mut r = p_dct.as_slice();
        let pid = read_varint(&mut r).unwrap();
        let (mapped_id, _extra_v) = translate_particle_split(pid, &mut r, ProtocolVersion::V26_3, ver).unwrap();
        assert!(mapped_id >= 0);

        // Full LevelParticles packet roundtrip
        let lp_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::LevelParticles).unwrap();
        let mut lp_body = Vec::new();
        write_bool(&mut lp_body, true); // override_limiter
        write_bool(&mut lp_body, false); // always_show
        10.0f64.encode(&mut lp_body);
        64.0f64.encode(&mut lp_body);
        (-5.0f64).encode(&mut lp_body);
        0.5f32.encode(&mut lp_body);
        0.5f32.encode(&mut lp_body);
        0.5f32.encode(&mut lp_body);
        0.1f32.encode(&mut lp_body);
        5i32.encode(&mut lp_body);
        lp_body.extend_from_slice(&p_dust);

        let mut down = ViaSession::new(ver, ProtocolVersion::V26_3);
        let res = down.translate_clientbound(Phase::Play, lp_263, &lp_body).unwrap();
        assert_eq!(res.len(), 1);
        let mut up = ViaSession::new(ProtocolVersion::V26_3, ver);
        let back = up.translate_clientbound(Phase::Play, res[0].0, &res[0].1).unwrap();
        assert_eq!(back.len(), 1);
    }
}

#[test]
fn layer4_brigadier_commands_and_entity_metadata_all_15_versions() {
    let maps = require_via_mappings!();

    // 1. Brigadier Commands tree: root(0) -> literal "hub"(1) -> argument "target" string(2)
    let str_arg_263 = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, ProtocolVersion::V26_3, "brigadier:string")
        .unwrap();
    let mut tree_263 = Vec::new();
    write_varint(&mut tree_263, 3); // 3 nodes
    // Node 0: root, child [1]
    tree_263.push(0);
    write_varint(&mut tree_263, 1);
    write_varint(&mut tree_263, 1);
    // Node 1: literal "hub", executable, child [2]
    tree_263.push(1 | 0x04);
    write_varint(&mut tree_263, 1);
    write_varint(&mut tree_263, 2);
    write_str(&mut tree_263, "hub");
    // Node 2: argument "target" (brigadier:string SINGLE_WORD), executable
    tree_263.push(2 | 0x04);
    write_varint(&mut tree_263, 0);
    write_str(&mut tree_263, "target");
    write_varint(&mut tree_263, str_arg_263);
    write_varint(&mut tree_263, 0);
    write_varint(&mut tree_263, 0); // root index

    for &ver in &ProtocolVersion::ALL {
        let mut out_v = Vec::new();
        translate_commands(&mut tree_263.as_slice(), &mut out_v, ProtocolVersion::V26_3, ver)
            .unwrap_or_else(|e| panic!("Commands 26.3 -> {ver} failed: {e}"));
        let rewritten = rewrite_commands_tree(&out_v, ver, |_| true, &["server"])
            .unwrap_or_else(|e| panic!("rewrite_commands_tree {ver} failed: {e}"));
        assert!(rewritten.len() > out_v.len(), "{ver}: injecting /server must grow tree");
    }

    // 2. Entity Metadata: Player shoulder empty compound (763 named-root vs 764..=773 nameless vs 774+ OptInt)
    //    AND LivingEntity index 10 Particles (766+) <-> Int (<=765)
    let meta_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetEntityData).unwrap();
    let ee_263 = maps
        .registry_id_by_name(RegistryKind::ParticleType, ProtocolVersion::V26_3, "minecraft:entity_effect")
        .unwrap();

    // LivingEntity (zombie) with index 10 = Particles([entity_effect(0xFF112233)])
    let mut zombie_263 = Vec::new();
    write_varint(&mut zombie_263, 200);
    zombie_263.push(10);
    write_varint(&mut zombie_263, 17); // Particles serializer in 777
    write_varint(&mut zombie_263, 1); // 1 particle
    write_varint(&mut zombie_263, ee_263);
    (0xFF11_2233u32 as i32).encode(&mut zombie_263);
    zombie_263.push(0xFF);

    for &ver in &ProtocolVersion::ALL {
        let mut sess = ViaSession::new(ver, ProtocolVersion::V26_3);
        sess.play.entity_types.insert(200, "minecraft:zombie".into());
        let out = sess
            .translate_clientbound(Phase::Play, meta_263, &zombie_263)
            .unwrap_or_else(|e| panic!("Zombie metadata 26.3 -> {ver} failed: {e}"));
        let mut r = out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 200);
        assert_eq!(read_u8(&mut r).unwrap(), 10);
        let ser_id = read_varint(&mut r).unwrap();
        if ver <= ProtocolVersion::V1_20_3 {
            assert_eq!(ser_id, 1, "{ver}: LivingEntity idx 10 must be Int (1)");
            assert_eq!(read_varint(&mut r).unwrap(), 0x0011_2233, "{ver}: RGB potion color");
        }
    }

    // Player shoulder parrot OptionalInt (26.3 index 19) -> 763 named-root empty compound [0x0A, 0x00, 0x00, 0x00]
    let mut p_263 = Vec::new();
    write_varint(&mut p_263, 300);
    p_263.push(19);
    write_varint(&mut p_263, 19); // OptionalUnsignedInt in 777
    write_varint(&mut p_263, 0); // absent
    p_263.push(0xFF);

    let mut sess_763 = ViaSession::new(ProtocolVersion::V1_20, ProtocolVersion::V26_3);
    sess_763.play.entity_types.insert(300, "minecraft:player".into());
    let out_763 = sess_763.translate_clientbound(Phase::Play, meta_263, &p_263).unwrap();
    let mut r = out_763[0].1.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 300);
    assert_eq!(read_u8(&mut r).unwrap(), 19);
    let ser = read_varint(&mut r).unwrap();
    assert_eq!(ser, 16, "763 CompoundTag serializer id");
    // Named-root empty compound = 0x0A 0x00 0x00 0x00
    assert_eq!(read_nbt_ver(&mut r, ProtocolVersion::V1_20).unwrap(), Tag::Compound(Compound::new()));
    assert_eq!(read_u8(&mut r).unwrap(), 0xFF);
}

// ============================================================================
// LAYER 5: Login, Configuration (763 virtual + 764..=765 legacy codec), Play S2C & C2S
// ============================================================================

#[test]
fn layer5_login_and_configuration_virtual_763_and_legacy_764_765() {
    let maps = require_via_mappings!();

    // 1. LoginServerbound::Hello 763 (opt-UUID) <-> 26.3 (always UUID)
    let hello_c2s_763 = maps.login_c2s(ProtocolVersion::V1_20, LoginServerbound::Hello).unwrap();
    let mut h763 = Vec::new();
    write_str(&mut h763, "Steve");
    write_bool(&mut h763, false); // no UUID
    let mut sess = ViaSession::new(ProtocolVersion::V1_20, ProtocolVersion::V26_3);
    let out = sess.translate_serverbound(Phase::Login, hello_c2s_763, &h763).unwrap();
    assert_eq!(out.len(), 1);
    let mut r = out[0].1.as_slice();
    assert_eq!(read_str(&mut r).unwrap(), "Steve");
    // Exact Mojang offline UUID for "OfflinePlayer:Steve"
    assert_eq!(
        read_uuid(&mut r).unwrap().to_string(),
        "c0a391a6-070b-3ca8-8647-24919f87cf40"
    );

    // 2. LoginFinished across 763, 766 (strict_error_handling), 768, 777 (session_id)
    let fin_263 = maps.login_s2c(ProtocolVersion::V26_3, LoginClientbound::LoginFinished).unwrap();
    let mut f263 = Vec::new();
    Uuid::nil().encode(&mut f263);
    write_str(&mut f263, "Alex");
    write_varint(&mut f263, 0);
    Uuid::new_v4().encode(&mut f263); // 26.2+ session_id
    for &ver in &ProtocolVersion::ALL {
        let mut s = ViaSession::new(ver, ProtocolVersion::V26_3);
        let res = s.translate_clientbound(Phase::Login, fin_263, &f263).unwrap();
        assert_eq!(res.len(), 1);
        let expected_extra = if ver >= ProtocolVersion::V26_4 {
            17
        } else if ver >= ProtocolVersion::V26_2 {
            16
        } else if matches!(ver, ProtocolVersion::V1_20_5 | ProtocolVersion::V1_21) {
            1
        } else {
            0
        };
        assert_eq!(res[0].1.len(), f263.len() - 16 + expected_extra, "LoginFinished len for {ver}");
    }

    // 3. Virtual Configuration absorption for 763 client <-> 26.3 backend
    let mut v763 = ViaSession::new(ProtocolVersion::V1_20, ProtocolVersion::V26_3);
    let skp_263 = maps.config_s2c(ProtocolVersion::V26_3, ConfigClientbound::SelectKnownPacks).unwrap();
    let reg_263 = maps.config_s2c(ProtocolVersion::V26_3, ConfigClientbound::RegistryData).unwrap();
    let tags_263 = maps.config_s2c(ProtocolVersion::V26_3, ConfigClientbound::UpdateTags).unwrap();
    let ping_263 = maps.config_s2c(ProtocolVersion::V26_3, ConfigClientbound::Ping).unwrap();
    let fin_cfg_263 = maps.config_s2c(ProtocolVersion::V26_3, ConfigClientbound::FinishConfiguration).unwrap();

    // SelectKnownPacks -> queued empty C2S SelectKnownPacks
    assert!(v763.translate_clientbound(Phase::Configuration, skp_263, &[0u8]).unwrap().is_empty());
    let pending1 = v763.drain_pending_backend_config_packets();
    assert_eq!(pending1.len(), 1);
    assert_eq!(pending1[0].0, maps.config_c2s(ProtocolVersion::V26_3, ConfigServerbound::SelectKnownPacks).unwrap());
    assert_eq!(pending1[0].1, vec![0u8]);

    // RegistryData (dimension_type) -> absorbed into ConfigState
    let mut dim_reg = Vec::new();
    write_str(&mut dim_reg, "minecraft:dimension_type");
    write_varint(&mut dim_reg, 1);
    write_str(&mut dim_reg, "minecraft:overworld");
    write_bool(&mut dim_reg, false);
    assert!(v763.translate_clientbound(Phase::Configuration, reg_263, &dim_reg).unwrap().is_empty());
    assert_eq!(v763.config.dimension_name_for_id(ProtocolVersion::V26_3, 0), "minecraft:overworld");

    // UpdateTags -> buffered into deferred_play_update_tags
    let mut ut = Vec::new();
    write_varint(&mut ut, 1);
    write_str(&mut ut, "minecraft:block");
    write_varint(&mut ut, 1);
    write_str(&mut ut, "minecraft:mineable/pickaxe");
    write_varint(&mut ut, 1);
    write_varint(&mut ut, 1);
    assert!(v763.translate_clientbound(Phase::Configuration, tags_263, &ut).unwrap().is_empty());
    assert!(v763.config.deferred_play_update_tags.is_some());

    // Ping & FinishConfiguration -> auto-replied in pending_backend_packets
    assert!(v763.translate_clientbound(Phase::Configuration, ping_263, &42i32.to_be_bytes()).unwrap().is_empty());
    assert!(v763.translate_clientbound(Phase::Configuration, fin_cfg_263, &[]).unwrap().is_empty());
    let pending2 = v763.drain_pending_backend_config_packets();
    assert_eq!(pending2.len(), 2);
    assert_eq!(pending2[0].0, maps.config_c2s(ProtocolVersion::V26_3, ConfigServerbound::Pong).unwrap());
    assert_eq!(pending2[1].0, maps.config_c2s(ProtocolVersion::V26_3, ConfigServerbound::FinishConfiguration).unwrap());

    // 4. Play Login from 26.3 -> 763 must emit [Play Login (with embedded named codec), Play UpdateTags]!
    let login_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::Login).unwrap();
    let mut lb = Vec::new();
    1i32.encode(&mut lb); // entity_id
    write_bool(&mut lb, false); // hardcore
    write_varint(&mut lb, 1); // 1 dimension
    write_str(&mut lb, "minecraft:overworld");
    write_varint(&mut lb, 100); // max_players
    write_varint(&mut lb, 10); // view_distance
    write_varint(&mut lb, 10); // sim_distance
    write_bool(&mut lb, false); // reduced_debug
    write_bool(&mut lb, true); // respawn_screen
    write_bool(&mut lb, false); // do_limited_crafting
    write_varint(&mut lb, 0); // dim_type_id
    write_str(&mut lb, "minecraft:overworld");
    0i64.encode(&mut lb); // hashed_seed
    write_varint(&mut lb, 0); // game_mode (26.3: VarInt)
    write_varint(&mut lb, 0); // prev_game_mode (26.3: VarInt 0 = None)
    write_bool(&mut lb, false); // is_debug
    write_bool(&mut lb, false); // is_flat
    write_bool(&mut lb, false); // no death pos
    write_varint(&mut lb, 0); // portal_cooldown
    write_varint(&mut lb, 63); // sea_level
    write_bool(&mut lb, false); // online_mode (26.2+)
    write_bool(&mut lb, false); // enforces_secure_chat

    let login_out_763 = v763.translate_clientbound(Phase::Play, login_263, &lb).unwrap();
    assert_eq!(login_out_763.len(), 2, "763 Play Login must emit Login + deferred UpdateTags");
    assert_eq!(login_out_763[0].0, maps.play_s2c(ProtocolVersion::V1_20, PlayClientbound::Login).unwrap());
    assert_eq!(login_out_763[1].0, maps.play_s2c(ProtocolVersion::V1_20, PlayClientbound::UpdateTags).unwrap());

    // Roundtrip Play Login across ALL 15 versions (`26.3 -> ver -> 26.3`)
    for &ver in &ProtocolVersion::ALL {
        let mut down = ViaSession::new(ver, ProtocolVersion::V26_3);
        let out_v = down.translate_clientbound(Phase::Play, login_263, &lb)
            .unwrap_or_else(|e| panic!("Play Login 26.3 -> {ver} failed: {e}"));
        assert_eq!(out_v.len(), 1);
        let mut up = ViaSession::new(ProtocolVersion::V26_3, ver);
        let back = up.translate_clientbound(Phase::Play, out_v[0].0, &out_v[0].1)
            .unwrap_or_else(|e| panic!("Play Login {ver} -> 26.3 failed: {e}"));
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].1, lb, "Play Login roundtrip mismatch via {ver}");
        if ver == ProtocolVersion::V1_20 {
            assert!(
                !up.config.biome_map().is_empty(),
                "1.20.1 backend Play Login must ingest RegistryCodec into ConfigState biome_map"
            );
        }
    }

    // 5. Legacy 764 (1.20.2) Configuration: SelectKnownPacks auto-replied, single RegistryCodec emitted on FinishConfiguration
    let mut v764 = ViaSession::new(ProtocolVersion::V1_20_2, ProtocolVersion::V26_3);
    assert!(v764.translate_clientbound(Phase::Configuration, skp_263, &[0u8]).unwrap().is_empty());
    assert_eq!(v764.drain_pending_backend_config_packets().len(), 1);
    assert!(v764.translate_clientbound(Phase::Configuration, reg_263, &dim_reg).unwrap().is_empty());
    let fin_pkts_764 = v764.translate_clientbound(Phase::Configuration, fin_cfg_263, &[]).unwrap();
    assert_eq!(fin_pkts_764.len(), 2, "764 FinishConfiguration must prepend legacy RegistryCodec");
    assert_eq!(fin_pkts_764[0].0, maps.config_s2c(ProtocolVersion::V1_20_2, ConfigClientbound::RegistryData).unwrap());
    assert_eq!(fin_pkts_764[1].0, maps.config_s2c(ProtocolVersion::V1_20_2, ConfigClientbound::FinishConfiguration).unwrap());
}

#[test]
fn layer5_play_s2c_and_c2s_packet_translations_all_15_versions() {
    let maps = require_via_mappings!();

    // 1. ForgetLevelChunk: 763 (x, z) <-> 764+ (z, x)
    let flc_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::ForgetLevelChunk).unwrap();
    let mut b_flc = Vec::new();
    77i32.encode(&mut b_flc); // z
    11i32.encode(&mut b_flc); // x
    let mut s763 = ViaSession::new(ProtocolVersion::V1_20, ProtocolVersion::V26_3);
    let out = s763.translate_clientbound(Phase::Play, flc_263, &b_flc).unwrap();
    let mut r = out[0].1.as_slice();
    assert_eq!(read_i32(&mut r).unwrap(), 11, "763 ForgetLevelChunk first i32 must be x");
    assert_eq!(read_i32(&mut r).unwrap(), 77, "763 ForgetLevelChunk second i32 must be z");

    // 2. AddEntity(player) 26.3 <-> AddPlayer 763
    let ae_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::AddEntity).unwrap();
    let player_ty_263 = maps.registry_id_by_name(RegistryKind::EntityType, ProtocolVersion::V26_3, "minecraft:player").unwrap();
    let mut ae = Vec::new();
    write_varint(&mut ae, 55); // entity_id
    let puuid = Uuid::new_v4();
    puuid.encode(&mut ae);
    write_varint(&mut ae, player_ty_263);
    10.0f64.encode(&mut ae);
    64.0f64.encode(&mut ae);
    (-20.0f64).encode(&mut ae);
    // 26.3 LpVec3 velocity = [0u8]
    ae.push(0u8);
    12i8.encode(&mut ae); // pitch
    34i8.encode(&mut ae); // yaw
    56i8.encode(&mut ae); // head_yaw
    write_varint(&mut ae, 0); // data
    let ap_out = s763.translate_clientbound(Phase::Play, ae_263, &ae).unwrap();
    assert_eq!(ap_out.len(), 2, "AddEntity(player) with non-zero head_yaw emits AddPlayer + RotateHead for 1.20.1");
    assert_eq!(ap_out[0].0, maps.play_s2c(ProtocolVersion::V1_20, PlayClientbound::AddPlayer).unwrap());
    assert_eq!(ap_out[1].0, maps.play_s2c(ProtocolVersion::V1_20, PlayClientbound::RotateHead).unwrap());
    {
        let mut rh_r = ap_out[1].1.as_slice();
        assert_eq!(read_varint(&mut rh_r).unwrap(), 55);
        assert_eq!(read_i8(&mut rh_r).unwrap(), 56);
    }
    let mut up = ViaSession::new(ProtocolVersion::V26_3, ProtocolVersion::V1_20);
    let ae_back = up.translate_clientbound(Phase::Play, ap_out[0].0, &ap_out[0].1).unwrap();
    assert_eq!(ae_back[0].0, ae_263);

    // 3. EntityPositionSync (26.3) -> TeleportEntity (<=767)
    let eps_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::EntityPositionSync).unwrap();
    let mut eps = Vec::new();
    write_varint(&mut eps, 99);
    1.5f64.encode(&mut eps);
    65.0f64.encode(&mut eps);
    (-2.5f64).encode(&mut eps);
    0.0f64.encode(&mut eps);
    0.0f64.encode(&mut eps);
    0.0f64.encode(&mut eps);
    90.0f32.encode(&mut eps);
    15.0f32.encode(&mut eps);
    write_bool(&mut eps, true);
    for ver in [ProtocolVersion::V1_20, ProtocolVersion::V1_20_5, ProtocolVersion::V1_21] {
        let mut s = ViaSession::new(ver, ProtocolVersion::V26_3);
        let out = s.translate_clientbound(Phase::Play, eps_263, &eps).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, maps.play_s2c(ver, PlayClientbound::TeleportEntity).unwrap());
    }

    // 4. SetPlayerInventory & SetCursorItem (26.3) -> ContainerSetSlot (<=767)
    let spi_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetPlayerInventory).unwrap();
    let sci_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetCursorItem).unwrap();
    let mut spi = Vec::new();
    write_varint(&mut spi, 0); // hotbar slot 0 -> container slot 36
    write_varint(&mut spi, 0); // empty slot
    let mut sci = Vec::new();
    write_varint(&mut sci, 0); // empty slot
    for ver in [ProtocolVersion::V1_20, ProtocolVersion::V1_20_5, ProtocolVersion::V1_21] {
        let mut s = ViaSession::new(ver, ProtocolVersion::V26_3);
        let css_id = maps.play_s2c(ver, PlayClientbound::ContainerSetSlot).unwrap();
        let o1 = s.translate_clientbound(Phase::Play, spi_263, &spi).unwrap();
        assert_eq!(o1[0].0, css_id);
        let mut r1 = o1[0].1.as_slice();
        assert_eq!(read_i8(&mut r1).unwrap(), -2); // vanilla PLAYER_INVENTORY window_id
        let _state = read_varint(&mut r1).unwrap();
        assert_eq!(read_i16(&mut r1).unwrap(), 0); // direct player inventory slot 0

        let o2 = s.translate_clientbound(Phase::Play, sci_263, &sci).unwrap();
        assert_eq!(o2[0].0, css_id);
        let mut r2 = o2[0].1.as_slice();
        assert_eq!(read_i8(&mut r2).unwrap(), -1); // cursor
        let _state = read_varint(&mut r2).unwrap();
        assert_eq!(read_i16(&mut r2).unwrap(), -1);
    }

    // 5. Explode across ALL 15 versions
    let exp_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::Explode).unwrap();
    let mut exp = Vec::new();
    10.0f64.encode(&mut exp);
    64.0f64.encode(&mut exp);
    20.0f64.encode(&mut exp);
    4.0f32.encode(&mut exp);
    5i32.encode(&mut exp); // block_count
    write_bool(&mut exp, true);
    0.1f64.encode(&mut exp);
    0.5f64.encode(&mut exp);
    (-0.2f64).encode(&mut exp);
    // particle (explosion_emitter = 0)
    write_varint(&mut exp, 0);
    // sound holder (ref id 1)
    write_varint(&mut exp, 1);
    // block_particles count = 0
    write_varint(&mut exp, 0);
    // play_sound (added in 26.3)
    write_bool(&mut exp, true);
    for &ver in &ProtocolVersion::ALL {
        let mut s = ViaSession::new(ver, ProtocolVersion::V26_3);
        let out = s.translate_clientbound(Phase::Play, exp_263, &exp)
            .unwrap_or_else(|e| panic!("Explode 26.3 -> {ver} failed: {e}"));
        assert_eq!(out.len(), if ver >= ProtocolVersion::V26_4 { 2 } else { 1 });
        let mut u = ViaSession::new(ProtocolVersion::V26_3, ver);
        let back = u.translate_clientbound(Phase::Play, out[0].0, &out[0].1)
            .unwrap_or_else(|e| panic!("Explode {ver} -> 26.3 failed: {e}"));
        assert_eq!(back.len(), 1);
    }

    // 6. UpdateAttributes across ALL 15 versions (string+UUID <=765, VarInt+UUID 766, VarInt+id >=767)
    let ua_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::UpdateAttributes).unwrap();
    let mh_263 = maps.registry_id_by_name(RegistryKind::Attribute, ProtocolVersion::V26_3, "minecraft:max_health").unwrap();
    let mut ua = Vec::new();
    write_varint(&mut ua, 7); // entity_id
    write_varint(&mut ua, 1); // 1 attribute
    write_varint(&mut ua, mh_263);
    20.0f64.encode(&mut ua);
    write_varint(&mut ua, 1); // 1 modifier
    write_str(&mut ua, "minecraft:armor_bonus");
    4.0f64.encode(&mut ua);
    0u8.encode(&mut ua);
    for &ver in &ProtocolVersion::ALL {
        let mut s = ViaSession::new(ver, ProtocolVersion::V26_3);
        let out = s.translate_clientbound(Phase::Play, ua_263, &ua)
            .unwrap_or_else(|e| panic!("UpdateAttributes 26.3 -> {ver} failed: {e}"));
        assert_eq!(out.len(), 1);
        let mut u = ViaSession::new(ProtocolVersion::V26_3, ver);
        let back = u.translate_clientbound(Phase::Play, out[0].0, &out[0].1)
            .unwrap_or_else(|e| panic!("UpdateAttributes {ver} -> 26.3 failed: {e}"));
        assert_eq!(back.len(), 1);
    }

    // 7. SetTime, PlayerPosition, UpdateMobEffect, SetDisplayObjective, ResetScore, SetHeldSlot, Cooldown
    let st_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetTime).unwrap();
    let mut st = Vec::new();
    1000i64.encode(&mut st); // game_time
    write_varint(&mut st, 1); // 1 clock
    write_varint(&mut st, 0); // overworld clock
    write_varlong(&mut st, 6000); // total_ticks
    0.0f32.encode(&mut st);
    1.0f32.encode(&mut st); // rate = 1.0 (advancing)

    let pp_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::PlayerPosition).unwrap();
    let mut pp = Vec::new();
    write_varint(&mut pp, 9); // tp_id
    1.0f64.encode(&mut pp);
    64.0f64.encode(&mut pp);
    2.0f64.encode(&mut pp);
    0.0f64.encode(&mut pp);
    0.0f64.encode(&mut pp);
    0.0f64.encode(&mut pp);
    45.0f32.encode(&mut pp);
    10.0f32.encode(&mut pp);
    0i32.encode(&mut pp);

    let ume_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::UpdateMobEffect).unwrap();
    let mut ume = Vec::new();
    write_varint(&mut ume, 12); // entity_id
    write_varint(&mut ume, 0); // speed
    write_varint(&mut ume, 1); // amp
    write_varint(&mut ume, 200); // duration
    0x02u8.encode(&mut ume); // flags

    let sdo_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetDisplayObjective).unwrap();
    let mut sdo = Vec::new();
    write_varint(&mut sdo, 1); // sidebar
    write_str(&mut sdo, "sb");

    let rs_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::ResetScore).unwrap();
    let mut rs = Vec::new();
    write_str(&mut rs, "Steve");
    write_bool(&mut rs, true);
    write_str(&mut rs, "sb");

    let shs_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetHeldSlot).unwrap();
    let mut shs = Vec::new();
    write_varint(&mut shs, 3);

    for &ver in &ProtocolVersion::ALL {
        for (name, pid, body) in [
            ("SetTime", st_263, &st),
            ("PlayerPosition", pp_263, &pp),
            ("UpdateMobEffect", ume_263, &ume),
            ("SetDisplayObjective", sdo_263, &sdo),
            ("ResetScore", rs_263, &rs),
            ("SetHeldSlot", shs_263, &shs),
        ] {
            let mut s = ViaSession::new(ver, ProtocolVersion::V26_3);
            let out = s.translate_clientbound(Phase::Play, pid, body)
                .unwrap_or_else(|e| panic!("{name} 26.3 -> {ver} failed: {e}"));
            assert_eq!(out.len(), 1, "{name} 26.3 -> {ver} count");
        }
    }

    // 8. Play C2S packets across all 15 versions -> 26.3:
    //    UseItem, UseItemOn, MovePlayerPos, MoveVehicle, PlayerInput, ClientInformation, ChatCommand
    for &client_v in &ProtocolVersion::ALL {
        let mut s = ViaSession::new(client_v, ProtocolVersion::V26_3);

        // UseItem
        let ui_id = maps.play_c2s(client_v, PlayServerbound::UseItem).unwrap();
        let mut ui = Vec::new();
        write_varint(&mut ui, 0);
        write_varint(&mut ui, 1);
        if client_v >= ProtocolVersion::V1_21 {
            0.0f32.encode(&mut ui);
            0.0f32.encode(&mut ui);
        }
        assert_eq!(s.translate_serverbound(Phase::Play, ui_id, &ui).unwrap().len(), 1);

        // UseItemOn
        let uio_id = maps.play_c2s(client_v, PlayServerbound::UseItemOn).unwrap();
        let mut uio = Vec::new();
        write_varint(&mut uio, 0);
        0i64.encode(&mut uio);
        write_varint(&mut uio, 1);
        0.5f32.encode(&mut uio);
        0.5f32.encode(&mut uio);
        0.5f32.encode(&mut uio);
        write_bool(&mut uio, false);
        if client_v >= ProtocolVersion::V1_21_2 {
            write_bool(&mut uio, false);
        }
        write_varint(&mut uio, 2);
        assert_eq!(s.translate_serverbound(Phase::Play, uio_id, &uio).unwrap().len(), 1);

        // MoveVehicle
        let mv_id = maps.play_c2s(client_v, PlayServerbound::MoveVehicle).unwrap();
        let mut mv = Vec::new();
        1.0f64.encode(&mut mv);
        64.0f64.encode(&mut mv);
        2.0f64.encode(&mut mv);
        0.0f32.encode(&mut mv);
        0.0f32.encode(&mut mv);
        if client_v >= ProtocolVersion::V1_21_4 {
            write_bool(&mut mv, true);
        }
        assert_eq!(s.translate_serverbound(Phase::Play, mv_id, &mv).unwrap().len(), 1);

        // PlayerInput (SteerVehicle <=767 vs bitmask >=768)
        let pi_id = maps.play_c2s(client_v, PlayServerbound::PlayerInput).unwrap();
        let mut pi = Vec::new();
        if client_v >= ProtocolVersion::V1_21_2 {
            pi.push(0x01); // forward
        } else {
            0.0f32.encode(&mut pi);
            1.0f32.encode(&mut pi);
            pi.push(0x01); // jump
        }
        assert_eq!(s.translate_serverbound(Phase::Play, pi_id, &pi).unwrap().len(), 1);

        // ClientInformation
        let ci_id = maps.play_c2s(client_v, PlayServerbound::ClientInformation).unwrap();
        let mut ci = Vec::new();
        write_str(&mut ci, "en_us");
        ci.push(10);
        write_varint(&mut ci, 0);
        ci.push(1);
        ci.push(0x7F);
        write_varint(&mut ci, 1);
        ci.push(0);
        ci.push(1);
        if client_v >= ProtocolVersion::V1_21_2 {
            write_varint(&mut ci, 0);
        }
        assert_eq!(s.translate_serverbound(Phase::Play, ci_id, &ci).unwrap().len(), 1);

        // ChatCommand
        let cc_id = maps.play_c2s(client_v, PlayServerbound::ChatCommand).unwrap();
        let mut cc = Vec::new();
        write_str(&mut cc, "help");
        if client_v <= ProtocolVersion::V1_20_3 {
            0i64.encode(&mut cc); // timestamp
            0i64.encode(&mut cc); // salt
            write_varint(&mut cc, 0); // 0 arg sigs
            write_varint(&mut cc, 0); // msg count
            cc.extend_from_slice(&[0u8; 3]); // ack bitset
        }
        let cc_out = s.translate_serverbound(Phase::Play, cc_id, &cc).unwrap();
        assert_eq!(cc_out.len(), 1);
        let mut cr = cc_out[0].1.as_slice();
        assert_eq!(read_str(&mut cr).unwrap(), "help");
    }
}

// ============================================================================
// LAYER 6: Security & Malformed Input Hardening for 763..=768
// ============================================================================

#[test]
fn layer6_security_malformed_inputs_rejected_cleanly_for_763_to_768() {
    let maps = require_via_mappings!();

    for ver in [
        ProtocolVersion::V1_20,
        ProtocolVersion::V1_20_2,
        ProtocolVersion::V1_20_3,
        ProtocolVersion::V1_20_5,
        ProtocolVersion::V1_21,
        ProtocolVersion::V1_21_2,
    ] {
        // 1. Untrusted SetCreativeModeSlot rejects invalid item_id, count <= 0, count > 99, truncated NBT
        let mut bad_count = Vec::new();
        if !ver.has_data_components() {
            write_bool(&mut bad_count, true);
            write_varint(&mut bad_count, 1);
            bad_count.push(120); // > 99!
            bad_count.push(0x00);
        } else {
            write_varint(&mut bad_count, 120);
            write_varint(&mut bad_count, 1);
            write_varint(&mut bad_count, 0);
            write_varint(&mut bad_count, 0);
        }
        let mut out = Vec::new();
        assert!(
            translate_untrusted_slot(&mut bad_count.as_slice(), &mut out, ver, ProtocolVersion::V26_3)
                .is_err(),
            "{ver}: untrusted slot count=120 must be rejected"
        );

        let mut bad_item = Vec::new();
        if !ver.has_data_components() {
            write_bool(&mut bad_item, true);
            write_varint(&mut bad_item, 999_999); // unknown item id
            bad_item.push(1);
            bad_item.push(0x00);
        } else {
            write_varint(&mut bad_item, 1);
            write_varint(&mut bad_item, 999_999);
            write_varint(&mut bad_item, 0);
            write_varint(&mut bad_item, 0);
        }
        out.clear();
        assert!(
            translate_untrusted_slot(&mut bad_item.as_slice(), &mut out, ver, ProtocolVersion::V26_3)
                .is_err(),
            "{ver}: untrusted slot invalid item_id must be rejected"
        );

        // 2. Oversized ContainerClick changed-slot count must fail without OOM
        let mut sess = ViaSession::new(ver, ProtocolVersion::V26_3);
        let click_id = maps.play_c2s(ver, PlayServerbound::ContainerClick).unwrap();
        for bad in [i32::MAX, i32::MIN, -1, 100_000] {
            let mut body = Vec::new();
            if ver <= ProtocolVersion::V1_21 {
                body.push(0u8);
            } else {
                write_varint(&mut body, 0);
            }
            write_varint(&mut body, 0);
            0i16.encode(&mut body);
            0i8.encode(&mut body);
            write_varint(&mut body, 0);
            write_varint(&mut body, bad);
            assert!(
                sess.translate_serverbound(Phase::Play, click_id, &body).is_err(),
                "{ver}: ContainerClick count={bad} must fail cleanly"
            );
        }

        // 3. Truncated / corrupted UpdateAttributes & PlayerInfoUpdate (both directions) must return Err, never panic
        let mut fwd_sess = ViaSession::new(ProtocolVersion::V26_3, ver);
        let ua_id_ver = maps.play_s2c(ver, PlayClientbound::UpdateAttributes).unwrap();
        let mut ua_bad = Vec::new();
        write_varint(&mut ua_bad, 1);
        write_varint(&mut ua_bad, i32::MAX);
        assert!(fwd_sess.translate_clientbound(Phase::Play, ua_id_ver, &ua_bad).is_err());

        let ua_id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::UpdateAttributes).unwrap();
        assert!(sess.translate_clientbound(Phase::Play, ua_id_263, &ua_bad).is_err());

        let pi_id_ver = maps.play_s2c(ver, PlayClientbound::PlayerInfoUpdate).unwrap();
        let mut pi_bad = Vec::new();
        pi_bad.push(0x01); // ADD_PLAYER
        write_varint(&mut pi_bad, i32::MAX);
        assert!(fwd_sess.translate_clientbound(Phase::Play, pi_id_ver, &pi_bad).is_err());

        let pi_id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::PlayerInfoUpdate).unwrap();
        assert!(sess.translate_clientbound(Phase::Play, pi_id_263, &pi_bad).is_err());
    }

    // 4. Malformed JSON in 763/764 text component must not panic
    let mut bad_json = Vec::new();
    write_str(&mut bad_json, "{not valid json!!!");
    let mut out = Vec::new();
    let res = copy_text_nbt(
        &mut bad_json.as_slice(),
        &mut out,
        ProtocolVersion::V1_20,
        ProtocolVersion::V26_3,
    );
    // Fallback to plain literal string is valid & safe (no panic!)
    assert!(res.is_ok());

    // 5. Legacy NBT slot with corrupted/truncated compound must return Err
    let mut trunc_763 = Vec::new();
    write_bool(&mut trunc_763, true);
    write_varint(&mut trunc_763, 1);
    trunc_763.push(1);
    trunc_763.extend_from_slice(&[0x0A, 0x00, 0x00, 0x08]); // truncated TAG_String inside compound
    let mut out = Vec::new();
    assert!(
        translate_slot(&mut trunc_763.as_slice(), &mut out, ProtocolVersion::V1_20, ProtocolVersion::V26_3)
            .is_err()
    );
}

#[test]
fn layer5_chat_scoreboard_playerinfo_respawn_cooldown_serverdata_all_15_versions() {
    let maps = require_via_mappings!();

    // 1. DisguisedChat (ChatType Holder >=767 vs VarInt <=766, JSON <=764 vs NBT >=765)
    let dc_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::DisguisedChat).unwrap();
    let mut dc = Vec::new();
    write_nbt(&mut dc, &Tag::String("Hello everyone!".into()));
    write_varint(&mut dc, 1); // Holder ref id 0 (1-based)
    write_nbt(&mut dc, &Tag::String("Steve".into()));
    write_bool(&mut dc, false); // no target

    // 2. PlayerInfoUpdate (ADD_PLAYER | UPDATE_LISTED | UPDATE_DISPLAY_NAME | UPDATE_LIST_ORDER | UPDATE_HAT)
    let piu_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::PlayerInfoUpdate).unwrap();
    let mut piu = Vec::new();
    piu.push(0x01 | 0x08 | 0x20 | 0x40 | 0x80);
    write_varint(&mut piu, 1); // 1 player
    Uuid::new_v4().encode(&mut piu);
    write_str(&mut piu, "BeichenHero");
    write_varint(&mut piu, 0); // 0 properties
    write_bool(&mut piu, true); // listed
    write_bool(&mut piu, true); // has display_name
    write_nbt(&mut piu, &Tag::String("[VIP] BeichenHero".into()));
    write_varint(&mut piu, 10); // list_order (768+)
    write_bool(&mut piu, true); // show_hat (769+)

    // 3. Respawn (including 763 data_to_keep ordering)
    let resp_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::Respawn).unwrap();
    let mut resp = Vec::new();
    write_varint(&mut resp, 0); // dim_type_id
    write_str(&mut resp, "minecraft:overworld");
    999i64.encode(&mut resp); // hashed_seed
    write_varint(&mut resp, 1); // creative
    write_varint(&mut resp, 0); // no prev
    write_bool(&mut resp, false); // is_debug
    write_bool(&mut resp, false); // is_flat
    write_bool(&mut resp, false); // no death pos
    write_varint(&mut resp, 0); // portal_cooldown
    write_varint(&mut resp, 63); // sea_level
    0x03u8.encode(&mut resp); // data_to_keep

    // 4. SetObjective & SetScore (number_format >=765, JSON <=764 vs NBT >=765)
    let so_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetObjective).unwrap();
    let mut so = Vec::new();
    write_str(&mut so, "kills");
    0i8.encode(&mut so); // CREATE
    write_nbt(&mut so, &Tag::String("Kills".into()));
    write_varint(&mut so, 0); // integer
    write_bool(&mut so, true); // has number_format
    write_varint(&mut so, 0); // blank

    let ss_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetScore).unwrap();
    let mut ss = Vec::new();
    write_str(&mut ss, "Steve");
    write_str(&mut ss, "kills");
    write_varint(&mut ss, 42);
    write_bool(&mut ss, false); // no display_name
    write_bool(&mut ss, false); // no number_format

    // 5. ServerData (enforces_secure_chat in <=765, JSON motd in <=764)
    let sd_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::ServerData).unwrap();
    let mut sd = Vec::new();
    write_nbt(&mut sd, &Tag::String("BeichenMC Network".into()));
    write_bool(&mut sd, false); // no icon

    // 6. Cooldown (item_id <=767 vs cooldown_group String >=768)
    let cd_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::Cooldown).unwrap();
    let mut cd = Vec::new();
    write_str(&mut cd, "minecraft:ender_pearl");
    write_varint(&mut cd, 20);

    for &ver in &ProtocolVersion::ALL {
        for (label, pid, body) in [
            ("DisguisedChat", dc_263, &dc),
            ("PlayerInfoUpdate", piu_263, &piu),
            ("Respawn", resp_263, &resp),
            ("SetObjective", so_263, &so),
            ("SetScore", ss_263, &ss),
            ("ServerData", sd_263, &sd),
            ("Cooldown", cd_263, &cd),
        ] {
            let mut down = ViaSession::new(ver, ProtocolVersion::V26_3);
            let out = down
                .translate_clientbound(Phase::Play, pid, body)
                .unwrap_or_else(|e| panic!("{label} 26.3 -> {ver} failed: {e}"));
            assert_eq!(out.len(), 1, "{label} 26.3 -> {ver}");

            let mut up = ViaSession::new(ProtocolVersion::V26_3, ver);
            let back = up
                .translate_clientbound(Phase::Play, out[0].0, &out[0].1)
                .unwrap_or_else(|e| panic!("{label} {ver} -> 26.3 failed: {e}"));
            assert_eq!(back.len(), 1, "{label} {ver} -> 26.3");
        }
    }
}

/// Wire-level regression suite for Java 1.21.6 (protocol 771) joining & playing on native
/// 26.2 (776) and 26.3 (777) servers — covering every 1.21.6..1.21.11 protocol delta.
#[test]
fn layer7_java_1_21_6_join_and_play_from_26_2_and_26_3() {
    let maps = require_via_mappings!();

    for backend in [ProtocolVersion::V26_2, ProtocolVersion::V26_3] {
        let mut sess = ViaSession::new(ProtocolVersion::V1_21_6, backend);

        // 1. Login: LoginFinished strips 26.2+ session_id
        let lf_src = maps.login_s2c(backend, LoginClientbound::LoginFinished).unwrap();
        let mut lf_body = Vec::new();
        Uuid::from_u128(0x11223344).encode(&mut lf_body);
        write_str(&mut lf_body, "ArenaPlayer");
        write_varint(&mut lf_body, 0);
        Uuid::from_u128(0x55667788).encode(&mut lf_body); // session_id
        let lf_out = sess.translate_clientbound(Phase::Login, lf_src, &lf_body).unwrap();
        assert_eq!(lf_out.len(), 1);
        assert_eq!(lf_out[0].1.len(), lf_body.len() - 16);

        // 2. Configuration: SelectKnownPacks + CodeOfConduct auto-ack
        let skp_s2c = maps.config_s2c(backend, ConfigClientbound::SelectKnownPacks).unwrap();
        let mut skp_body = Vec::new();
        write_varint(&mut skp_body, 1);
        write_str(&mut skp_body, "minecraft");
        write_str(&mut skp_body, "core");
        write_str(&mut skp_body, backend.pack_version());
        let skp_out = sess.translate_clientbound(Phase::Configuration, skp_s2c, &skp_body).unwrap();
        assert_eq!(skp_out.len(), 1);
        let mut r = skp_out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 1);
        assert_eq!(read_str(&mut r).unwrap(), "minecraft");
        assert_eq!(read_str(&mut r).unwrap(), "core");
        assert_eq!(read_str(&mut r).unwrap(), "1.21.6");

        let coc_s2c = maps.config_s2c(backend, ConfigClientbound::CodeOfConduct).unwrap();
        let mut coc_body = Vec::new();
        write_str(&mut coc_body, "Play fair");
        let coc_out = sess.translate_clientbound(Phase::Configuration, coc_s2c, &coc_body).unwrap();
        assert!(coc_out.is_empty(), "CodeOfConduct must be dropped for 1.21.6");
        let pending = sess.drain_pending_backend_config_packets();
        assert_eq!(pending.len(), 1, "AcceptCodeOfConduct must be auto-queued");

        // 3. Configuration: RegistryData
        // 3a. Custom worldgen/biome with 1.21.11+ hex-string colors -> TAG_Int in 1.21.6
        let rd_src = maps.config_s2c(backend, ConfigClientbound::RegistryData).unwrap();
        let mut biome_eff = Compound::new();
        biome_eff.put_str("water_color", "#3f76e4");
        biome_eff.put_str("grass_color", "#91bd59");
        biome_eff.put_str("foliage_color", "#77ab2f");
        biome_eff.put_str("dry_foliage_color", "#7b5334");
        let mut biome_attrs = Compound::new();
        biome_attrs.put_str("minecraft:visual/fog_color", "#c0d8ff");
        biome_attrs.put_str("minecraft:visual/sky_color", "#78a7ff");
        biome_attrs.put_str("minecraft:visual/water_fog_color", "#050533");
        let mut biome_nbt = Compound::new();
        biome_nbt.put_byte("has_precipitation", 1);
        biome_nbt.put_float("temperature", 0.8);
        biome_nbt.put_float("downfall", 0.4);
        biome_nbt.insert("effects", Tag::Compound(biome_eff));
        biome_nbt.insert("attributes", Tag::Compound(biome_attrs));

        let mut rd_biome = Vec::new();
        write_str(&mut rd_biome, "minecraft:worldgen/biome");
        write_varint(&mut rd_biome, 1);
        write_str(&mut rd_biome, "arena:custom_plains");
        write_bool(&mut rd_biome, true);
        write_nbt(&mut rd_biome, &Tag::Compound(biome_nbt));
        let rd_biome_out = sess.translate_clientbound(Phase::Configuration, rd_src, &rd_biome).unwrap();
        assert_eq!(rd_biome_out.len(), 1);
        let mut r = rd_biome_out[0].1.as_slice();
        assert_eq!(read_str(&mut r).unwrap(), "minecraft:worldgen/biome");
        assert_eq!(read_varint(&mut r).unwrap(), 1);
        assert_eq!(read_str(&mut r).unwrap(), "arena:custom_plains");
        assert!(read_bool(&mut r).unwrap());
        let Tag::Compound(out_biome) = read_nbt(&mut r).unwrap() else {
            panic!("expected compound");
        };
        assert!(!out_biome.contains_key("attributes"));
        let Tag::Compound(out_eff) = out_biome.get("effects").unwrap() else {
            panic!("expected effects compound");
        };
        assert_eq!(out_eff.get_int("water_color"), Some(0x3f76e4));
        assert_eq!(out_eff.get_int("grass_color"), Some(0x91bd59));
        assert_eq!(out_eff.get_int("foliage_color"), Some(0x77ab2f));
        assert_eq!(out_eff.get_int("dry_foliage_color"), Some(0x7b5334));
        assert_eq!(out_eff.get_int("fog_color"), Some(0xc0d8ff));
        assert_eq!(out_eff.get_int("sky_color"), Some(0x78a7ff));
        assert_eq!(out_eff.get_int("water_fog_color"), Some(0x050533));

        // 3b. 1.21.11+ registries (`timeline`, `zombie_nautilus_variant`) dropped for 1.21.6
        for dropped_reg in ["minecraft:timeline", "minecraft:zombie_nautilus_variant"] {
            let mut body = Vec::new();
            write_str(&mut body, dropped_reg);
            write_varint(&mut body, 0);
            let out = sess.translate_clientbound(Phase::Configuration, rd_src, &body).unwrap();
            assert!(out.is_empty(), "{dropped_reg} must be dropped for 1.21.6");
        }

        // 3c. ServerLinks & ShowDialog with 1.21.9+ `{"type":"object", ...}` text component
        let mut obj_text = Compound::new();
        obj_text.put_str("type", "object");
        obj_text.put_str("object", "atlas");
        obj_text.put_str("sprite", "minecraft:items/diamond_sword");
        obj_text.put_str("fallback", "Arena Link");

        let sl_cfg = maps.config_s2c(backend, ConfigClientbound::ServerLinks).unwrap();
        let mut sl_body = Vec::new();
        write_varint(&mut sl_body, 1);
        write_bool(&mut sl_body, false); // custom label
        write_nbt(&mut sl_body, &Tag::Compound(obj_text.clone()));
        write_str(&mut sl_body, "https://example.invalid");
        let sl_out = sess.translate_clientbound(Phase::Configuration, sl_cfg, &sl_body).unwrap();
        assert_eq!(sl_out.len(), 1);
        let mut r = sl_out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 1);
        assert!(!read_bool(&mut r).unwrap());
        let Tag::Compound(label_c) = read_nbt(&mut r).unwrap() else {
            panic!("expected compound label");
        };
        assert!(!label_c.contains_key("type"), "1.21.6 rejects type=object");
        assert!(!label_c.contains_key("object"));
        assert_eq!(label_c.get_str("text"), Some("Arena Link"));
        assert_eq!(read_str(&mut r).unwrap(), "https://example.invalid");

        let sd_cfg = maps.config_s2c(backend, ConfigClientbound::ShowDialog).unwrap();
        let mut dlg = Compound::new();
        dlg.put_str("type", "minecraft:notice");
        dlg.insert("title", Tag::Compound(obj_text.clone()));
        let mut sd_body = Vec::new();
        write_nbt(&mut sd_body, &Tag::Compound(dlg));
        let sd_out = sess.translate_clientbound(Phase::Configuration, sd_cfg, &sd_body).unwrap();
        assert_eq!(sd_out.len(), 1);
        let mut r = sd_out[0].1.as_slice();
        let Tag::Compound(out_dlg) = read_nbt(&mut r).unwrap() else {
            panic!("expected dialog compound");
        };
        let Tag::Compound(out_title) = out_dlg.get("title").unwrap() else {
            panic!("expected title compound");
        };
        assert!(!out_title.contains_key("type"));
        assert_eq!(out_title.get_str("text"), Some("Arena Link"));

        // 4. Play: SystemChat with `{"type": "object", ...}` -> `"type"` stripped!
        let chat_src = maps.play_s2c(backend, PlayClientbound::SystemChat).unwrap();
        let mut chat_body = Vec::new();
        write_nbt(&mut chat_body, &Tag::Compound(obj_text.clone()));
        write_bool(&mut chat_body, false);
        let chat_out = sess.translate_clientbound(Phase::Play, chat_src, &chat_body).unwrap();
        assert_eq!(chat_out.len(), 1);
        let mut r = chat_out[0].1.as_slice();
        let Tag::Compound(chat_c) = read_nbt(&mut r).unwrap() else {
            panic!("expected chat compound");
        };
        assert!(!chat_c.contains_key("type"), "SystemChat must strip type=object for 1.21.6");
        assert_eq!(chat_c.get_str("text"), Some("Arena Link"));
        assert!(!read_bool(&mut r).unwrap());
        assert!(r.is_empty());

        // 5. Play: SetDefaultSpawnPosition (GlobalPos + yaw + pitch -> BlockPos + angle)
        let dsp_src = maps.play_s2c(backend, PlayClientbound::SetDefaultSpawnPosition).unwrap();
        let mut dsp_body = Vec::new();
        write_str(&mut dsp_body, "minecraft:overworld");
        0x0011223344556677i64.encode(&mut dsp_body);
        90.0f32.encode(&mut dsp_body);
        15.0f32.encode(&mut dsp_body);
        let dsp_out = sess.translate_clientbound(Phase::Play, dsp_src, &dsp_body).unwrap();
        assert_eq!(dsp_out.len(), 1);
        let mut r = dsp_out[0].1.as_slice();
        assert_eq!(read_i64(&mut r).unwrap(), 0x0011223344556677);
        assert_eq!(read_f32(&mut r).unwrap(), 90.0);
        assert!(r.is_empty());

        // 6. Play: AddEntity (player + mannequin) with LpVec3 -> vec3i16 + SetEntityData
        let add_src = maps.play_s2c(backend, PlayClientbound::AddEntity).unwrap();
        let man_et = maps
            .registry_id_by_name(RegistryKind::EntityType, backend, "minecraft:mannequin")
            .unwrap();
        let mut add_body = Vec::new();
        write_varint(&mut add_body, 500);
        Uuid::from_u128(0xABCD).encode(&mut add_body);
        write_varint(&mut add_body, man_et);
        1.0f64.encode(&mut add_body);
        64.0f64.encode(&mut add_body);
        2.0f64.encode(&mut add_body);
        write_lp_vec3(&mut add_body, [0.25, 0.5, -0.25]);
        10i8.encode(&mut add_body);
        20i8.encode(&mut add_body);
        30i8.encode(&mut add_body);
        write_varint(&mut add_body, 0);
        let add_out = sess.translate_clientbound(Phase::Play, add_src, &add_body).unwrap();
        assert_eq!(add_out.len(), 1);
        let mut r = add_out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 500);
        let _ = read_uuid(&mut r).unwrap();
        let _mapped_et = read_varint(&mut r).unwrap();
        let _ = (read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap());
        assert_eq!(read_i8(&mut r).unwrap(), 10);
        assert_eq!(read_i8(&mut r).unwrap(), 20);
        assert_eq!(read_i8(&mut r).unwrap(), 30);
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        let vel = read_vec3i16_velocity(&mut r).unwrap();
        assert!((vel[1] - 0.5).abs() < 0.01);
        assert!(r.is_empty());

        // Mannequin metadata index 15 (HumanoidArm) + 16 (Byte) + 17 (ResolvableProfile) must all be dropped for 1.21.6
        let sed_src = maps.play_s2c(backend, PlayClientbound::SetEntityData).unwrap();
        let mut sed_body = Vec::new();
        write_varint(&mut sed_body, 500);
        sed_body.push(15);
        write_varint(&mut sed_body, 42); // HumanoidArm
        write_varint(&mut sed_body, 1);
        sed_body.push(16);
        write_varint(&mut sed_body, 0); // Byte
        0x7fi8.encode(&mut sed_body);
        sed_body.push(0xFF);
        let sed_out = sess.translate_clientbound(Phase::Play, sed_src, &sed_body).unwrap();
        assert_eq!(sed_out.len(), 1);
        let mut r = sed_out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 500);
        assert_eq!(read_u8(&mut r).unwrap(), 0xFF, "mannequin >=15 metadata must be dropped");
        assert!(r.is_empty());

        // 7. Play: Items — consumable SPEAR (11) clamped to 0 for 1.21.6, entity_data TypedEntityData injects `"id"`
        let slot_src = maps.play_s2c(backend, PlayClientbound::SetCursorItem).unwrap();
        let cons_cid = maps
            .registry_id_by_name(RegistryKind::DataComponentType, backend, "minecraft:consumable")
            .unwrap();
        let ed_cid = maps
            .registry_id_by_name(RegistryKind::DataComponentType, backend, "minecraft:entity_data")
            .unwrap();
        let pig_et = maps
            .registry_id_by_name(RegistryKind::EntityType, backend, "minecraft:pig")
            .unwrap();

        let mut item_body = Vec::new();
        write_varint(&mut item_body, 1); // count
        write_varint(&mut item_body, 1); // stone
        write_varint(&mut item_body, 2); // 2 added components
        write_varint(&mut item_body, 0); // 0 removed
        // consumable with anim=11 (SPEAR, added in 1.21.11)
        write_varint(&mut item_body, cons_cid);
        1.6f32.encode(&mut item_body);
        write_varint(&mut item_body, 11); // SPEAR
        write_varint(&mut item_body, 1); // sound holder
        write_bool(&mut item_body, true);
        write_varint(&mut item_body, 0); // 0 consume effects
        // entity_data (1.21.9+ TypedEntityData: VarInt pig + NBT {CustomName:"P"})
        write_varint(&mut item_body, ed_cid);
        write_varint(&mut item_body, pig_et);
        let mut ed_nbt = Compound::new();
        ed_nbt.put_byte("NoAI", 1);
        write_nbt(&mut item_body, &Tag::Compound(ed_nbt));

        let item_out = sess.translate_clientbound(Phase::Play, slot_src, &item_body).unwrap();
        assert_eq!(item_out.len(), 1);
        let mut r = item_out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 1); // count
        let _ = read_varint(&mut r).unwrap(); // item_id
        assert_eq!(read_varint(&mut r).unwrap(), 2); // 2 added
        assert_eq!(read_varint(&mut r).unwrap(), 0); // 0 removed
        let dst_cons_cid = maps
            .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V1_21_6, "minecraft:consumable")
            .unwrap();
        assert_eq!(read_varint(&mut r).unwrap(), dst_cons_cid);
        assert_eq!(read_f32(&mut r).unwrap(), 1.6);
        assert_eq!(read_varint(&mut r).unwrap(), 0, "SPEAR animation (11) must clamp to 0 for 1.21.6");
        let _ = read_varint(&mut r).unwrap(); // sound holder
        assert!(read_bool(&mut r).unwrap());
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        let dst_ed_cid = maps
            .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V1_21_6, "minecraft:entity_data")
            .unwrap();
        assert_eq!(read_varint(&mut r).unwrap(), dst_ed_cid);
        let Tag::Compound(out_ed) = read_nbt(&mut r).unwrap() else {
            panic!("expected entity_data compound");
        };
        assert_eq!(out_ed.get_str("id"), Some("minecraft:pig"));
        assert_eq!(out_ed.get_byte("NoAI"), Some(1));
        assert!(r.is_empty());
    }

    // 8. 26.3 direct-palette (16-bit) chunk section repacks to 15-bit direct palette for 1.21.6
    let mut chunk_sess = ViaSession::new(ProtocolVersion::V1_21_6, ProtocolVersion::V26_3);
    chunk_sess.play.current_sections = 1;
    let chunk_id = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::LevelChunkWithLight).unwrap();
    let mut chunk_263 = Vec::new();
    0i32.encode(&mut chunk_263); // x
    0i32.encode(&mut chunk_263); // z
    write_varint(&mut chunk_263, 0); // 0 heightmaps
    let mut sec = Vec::new();
    4096i16.encode(&mut sec); // non_empty_block_count
    0i16.encode(&mut sec); // fluid_count (26.1+)
    sec.push(16); // direct 16-bit block palette in 26.3 (4 entries/long => 1024 longs)
    // Pack state 1 (stone) in every slot (16-bit lanes: 0x0001_0001_0001_0001)
    let word_16: u64 = 1u64 | (1u64 << 16) | (1u64 << 32) | (1u64 << 48);
    for _ in 0..1024 {
        (word_16 as i64).encode(&mut sec);
    }
    sec.push(0); // single-valued biome
    write_varint(&mut sec, 0);
    write_byte_array(&mut chunk_263, &sec);
    write_varint(&mut chunk_263, 0); // 0 block entities
    for _ in 0..4 {
        write_byte_array(&mut chunk_263, &[]);
    }
    write_varint(&mut chunk_263, 0);
    write_varint(&mut chunk_263, 0);

    let chunk_out = chunk_sess
        .translate_clientbound(Phase::Play, chunk_id, &chunk_263)
        .unwrap();
    assert_eq!(chunk_out.len(), 1);
    let mut r = chunk_out[0].1.as_slice();
    let _ = (read_i32(&mut r).unwrap(), read_i32(&mut r).unwrap());
    assert_eq!(read_varint(&mut r).unwrap(), 0); // 0 heightmaps
    let out_sec = read_byte_array(&mut r).unwrap();
    let mut sr = out_sec;
    assert_eq!(read_i16(&mut sr).unwrap(), 4096);
    assert_eq!(read_u8(&mut sr).unwrap(), 15, "26.3 16-bit direct palette must repack to 15-bit for 1.21.6");
    let first_word = read_i64(&mut sr).unwrap() as u64;
    let stone_771 = maps.map_block_state(ProtocolVersion::V26_3, ProtocolVersion::V1_21_6, 1) as u64;
    let expected_word_15 =
        stone_771 | (stone_771 << 15) | (stone_771 << 30) | (stone_771 << 45);
    assert_eq!(first_word, expected_word_15);
}

#[test]
fn layer8_264_to_263_commands_resource_keys_fluid_tags_env_attr_and_block_transformer() {
    let maps = require_via_mappings!();

    // 1. 26.4 `Commands` containing merged `resource_or_tag(minecraft:worldgen/structure)`,
    //    `resource(minecraft:worldgen/template_pool)`, `resource(minecraft:worldgen/biome)`,
    //    `resource(minecraft:world_clock)`, and `minecraft:integer` -> 26.3 & 1.21.4!
    let res_264 = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, ProtocolVersion::V26_4, "minecraft:resource")
        .unwrap();
    let res_tag_264 = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, ProtocolVersion::V26_4, "minecraft:resource_or_tag")
        .unwrap();
    let int_264 = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, ProtocolVersion::V26_4, "minecraft:integer")
        .unwrap();

    let mut cmd_body = Vec::new();
    write_varint(&mut cmd_body, 6); // root + 5 arg nodes
    // Node 0: root -> children [1, 2, 3, 4, 5]
    cmd_body.push(0x00);
    write_varint(&mut cmd_body, 5);
    for c in 1..=5 {
        write_varint(&mut cmd_body, c);
    }
    // Node 1: `structure` resource_or_tag("minecraft:worldgen/structure") (server-only!)
    cmd_body.push(0x02 | 0x04);
    write_varint(&mut cmd_body, 0);
    write_str(&mut cmd_body, "structure");
    write_varint(&mut cmd_body, res_tag_264);
    write_str(&mut cmd_body, "minecraft:worldgen/structure");
    // Node 2: `pool` resource("minecraft:worldgen/template_pool") (server-only!)
    cmd_body.push(0x02 | 0x04);
    write_varint(&mut cmd_body, 0);
    write_str(&mut cmd_body, "pool");
    write_varint(&mut cmd_body, res_264);
    write_str(&mut cmd_body, "minecraft:worldgen/template_pool");
    // Node 3: `biome` resource("minecraft:worldgen/biome") (client-known synced registry)
    cmd_body.push(0x02 | 0x04);
    write_varint(&mut cmd_body, 0);
    write_str(&mut cmd_body, "biome");
    write_varint(&mut cmd_body, res_264);
    write_str(&mut cmd_body, "minecraft:worldgen/biome");
    // Node 4: `clock` resource("minecraft:world_clock") (synced in 26.1+, absent in 1.21.4!)
    cmd_body.push(0x02 | 0x04);
    write_varint(&mut cmd_body, 0);
    write_str(&mut cmd_body, "clock");
    write_varint(&mut cmd_body, res_264);
    write_str(&mut cmd_body, "minecraft:world_clock");
    // Node 5: `amount` minecraft:integer(min=1) -> brigadier:integer(min=1)
    cmd_body.push(0x02 | 0x04);
    write_varint(&mut cmd_body, 0);
    write_str(&mut cmd_body, "amount");
    write_varint(&mut cmd_body, int_264);
    cmd_body.push(0x01); // min flag
    1i32.encode(&mut cmd_body);
    // root index
    write_varint(&mut cmd_body, 0);

    let cmd_264_id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::Commands).unwrap();
    for (dst_ver, expect_clock_parser) in [
        (ProtocolVersion::V26_3, "minecraft:resource"),
        (ProtocolVersion::V1_21_4, "minecraft:resource_key"),
    ] {
        let mut sess = ViaSession::new(dst_ver, ProtocolVersion::V26_4);
        let out = sess.translate_clientbound(Phase::Play, cmd_264_id, &cmd_body).unwrap();
        assert_eq!(out.len(), 1);
        let mut r = out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 6);
        // Skip root
        assert_eq!(read_u8(&mut r).unwrap(), 0);
        assert_eq!(read_varint(&mut r).unwrap(), 5);
        for _ in 0..5 {
            let _ = read_varint(&mut r).unwrap();
        }
        let mut parsers = Vec::new();
        for _ in 0..5 {
            let flags = read_u8(&mut r).unwrap();
            assert_eq!(flags & 0x03, 2);
            assert_eq!(read_varint(&mut r).unwrap(), 0);
            let nm = read_str(&mut r).unwrap();
            let pid = read_varint(&mut r).unwrap();
            let pname = maps
                .registry_name(RegistryKind::CommandArgumentType, dst_ver, pid)
                .expect("valid dst parser id");
            let prop = match pname {
                "minecraft:resource"
                | "minecraft:resource_key"
                | "minecraft:resource_or_tag"
                | "minecraft:resource_or_tag_key" => read_str(&mut r).unwrap(),
                "brigadier:integer" => {
                    assert_eq!(read_u8(&mut r).unwrap(), 0x01);
                    format!("min={}", read_i32(&mut r).unwrap())
                }
                other => panic!("{dst_ver}: unexpected parser `{other}` for arg `{nm}`"),
            };
            parsers.push((nm, pname, prop));
        }
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        assert!(r.is_empty(), "{dst_ver}: trailing bytes in Commands");
        assert_eq!(
            parsers,
            vec![
                ("structure".into(), "minecraft:resource_or_tag_key", "minecraft:worldgen/structure".into()),
                ("pool".into(), "minecraft:resource_key", "minecraft:worldgen/template_pool".into()),
                ("biome".into(), "minecraft:resource", "minecraft:worldgen/biome".into()),
                ("clock".into(), expect_clock_parser, "minecraft:world_clock".into()),
                ("amount".into(), "brigadier:integer", "min=1".into()),
            ]
        );
    }

    // 2. `UpdateTags` remaps `minecraft:fluid` (26.4: 1=water, 2=lava <-> 26.3: 1,2=water, 3,4=lava)
    //    and `minecraft:point_of_interest_type` (19 <-> 20 swap) in both directions!
    let tags_264_id = maps.config_s2c(ProtocolVersion::V26_4, ConfigClientbound::UpdateTags).unwrap();
    let mut tags_264 = Vec::new();
    write_varint(&mut tags_264, 2);
    write_str(&mut tags_264, "minecraft:fluid");
    write_varint(&mut tags_264, 2);
    write_str(&mut tags_264, "minecraft:water");
    write_varint(&mut tags_264, 1);
    write_varint(&mut tags_264, 1);
    write_str(&mut tags_264, "minecraft:lava");
    write_varint(&mut tags_264, 1);
    write_varint(&mut tags_264, 2);
    write_str(&mut tags_264, "minecraft:point_of_interest_type");
    write_varint(&mut tags_264, 1);
    write_str(&mut tags_264, "minecraft:acquirable_job_site");
    write_varint(&mut tags_264, 2);
    write_varint(&mut tags_264, 19);
    write_varint(&mut tags_264, 20);

    let mut cfg_down = ViaSession::new(ProtocolVersion::V26_3, ProtocolVersion::V26_4);
    let tags_263 = cfg_down
        .translate_clientbound(Phase::Configuration, tags_264_id, &tags_264)
        .unwrap();
    assert_eq!(tags_263.len(), 1);
    let mut r = tags_263[0].1.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 2);
    assert_eq!(read_str(&mut r).unwrap(), "minecraft:fluid");
    assert_eq!(read_varint(&mut r).unwrap(), 2);
    assert_eq!(read_str(&mut r).unwrap(), "minecraft:water");
    assert_eq!(read_varint(&mut r).unwrap(), 2);
    assert_eq!((read_varint(&mut r).unwrap(), read_varint(&mut r).unwrap()), (1, 2));
    assert_eq!(read_str(&mut r).unwrap(), "minecraft:lava");
    assert_eq!(read_varint(&mut r).unwrap(), 2);
    assert_eq!((read_varint(&mut r).unwrap(), read_varint(&mut r).unwrap()), (3, 4));
    assert_eq!(read_str(&mut r).unwrap(), "minecraft:point_of_interest_type");
    assert_eq!(read_varint(&mut r).unwrap(), 1);
    assert_eq!(read_str(&mut r).unwrap(), "minecraft:acquirable_job_site");
    assert_eq!(read_varint(&mut r).unwrap(), 2);
    assert_eq!((read_varint(&mut r).unwrap(), read_varint(&mut r).unwrap()), (20, 19));
    assert!(r.is_empty());

    // Roundtrip 26.3 -> 26.4 deduplicates [1,2] -> [1] and [3,4] -> [2]!
    let tags_263_id = maps.config_s2c(ProtocolVersion::V26_3, ConfigClientbound::UpdateTags).unwrap();
    let mut cfg_up = ViaSession::new(ProtocolVersion::V26_4, ProtocolVersion::V26_3);
    let back_264 = cfg_up
        .translate_clientbound(Phase::Configuration, tags_263_id, &tags_263[0].1)
        .unwrap();
    assert_eq!(back_264[0].1, tags_264);

    // 3. Custom `dimension_type` NBT strips `minecraft:visual/has_sky_occluder` for `<= 26.3`
    let mut attrs = Compound::new();
    attrs.put_byte("minecraft:visual/has_sky_occluder", 1);
    attrs.put_str("minecraft:visual/sky_color", "#78a7ff");
    let mut dim_root = Compound::new();
    dim_root.insert("attributes", Tag::Compound(attrs));
    let mut dim_tag = Tag::Compound(dim_root);
    beichen_via::config_phase::sanitize_registry_entry_nbt(
        "minecraft:dimension_type",
        &mut dim_tag,
        ProtocolVersion::V26_4,
        ProtocolVersion::V26_3,
    );
    let Tag::Compound(cleaned) = dim_tag else { unreachable!() };
    let Some(Tag::Compound(cleaned_attrs)) = cleaned.get("attributes") else {
        panic!("expected attributes compound");
    };
    assert!(cleaned_attrs.get("minecraft:visual/has_sky_occluder").is_none());
    assert!(cleaned_attrs.get("minecraft:visual/sky_color").is_some());

    // 4. `block_transformer` item component remaps through synced `minecraft:block_transformer` IDs
    //    (26.4 inserted `minecraft:honeycomb`, shifting `minecraft:shovel`).
    let cfg_state = beichen_via::config_phase::build_config_state_between(
        ProtocolVersion::V26_4,
        ProtocolVersion::V26_3,
    );
    let bt_264_entries = &maps
        .synced_registry(ProtocolVersion::V26_4, "minecraft:block_transformer")
        .unwrap()
        .entries;
    let bt_263_entries = &maps
        .synced_registry(ProtocolVersion::V26_3, "minecraft:block_transformer")
        .unwrap()
        .entries;
    let shovel_264 = bt_264_entries
        .iter()
        .position(|(k, _)| k == "minecraft:shovel")
        .unwrap() as i32;
    let shovel_263 = bt_263_entries
        .iter()
        .position(|(k, _)| k == "minecraft:shovel")
        .unwrap() as i32;
    assert_ne!(
        shovel_264, shovel_263,
        "26.4 honeycomb insertion must shift minecraft:shovel index vs 26.3"
    );
    let bt_cid_264 = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_4, "minecraft:block_transformer")
        .unwrap();
    let bt_cid_263 = maps
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_3, "minecraft:block_transformer")
        .unwrap();
    let mut patch_264 = Vec::new();
    write_varint(&mut patch_264, 1); // 1 added
    write_varint(&mut patch_264, 0); // 0 removed
    write_varint(&mut patch_264, bt_cid_264);
    write_varint(&mut patch_264, shovel_264);
    let mut patch_263 = Vec::new();
    beichen_via::items::translate_component_patch_with_cfg(
        &mut patch_264.as_slice(),
        &mut patch_263,
        ProtocolVersion::V26_4,
        ProtocolVersion::V26_3,
        Some(&cfg_state),
    )
    .unwrap();
    let mut pr = patch_263.as_slice();
    assert_eq!(read_varint(&mut pr).unwrap(), 1);
    assert_eq!(read_varint(&mut pr).unwrap(), 0);
    assert_eq!(read_varint(&mut pr).unwrap(), bt_cid_263);
    assert_eq!(read_varint(&mut pr).unwrap(), shovel_263);
    assert!(pr.is_empty());
}

// ============================================================================
// PLAYTEST 2026-12-12 (#9 mining, #21 trades, #22 axe animation): 769 -> 778
// ============================================================================

#[test]
fn playtest_769_mining_sequence_attack_swing_and_select_trade() {
    let maps = require_via_mappings!();
    let backend = ProtocolVersion::V26_4;
    let mut sess = ViaSession::new(ProtocolVersion::V1_21_4, backend);

    let id_action_769 = maps.play_c2s(ProtocolVersion::V1_21_4, PlayServerbound::PlayerAction).unwrap();
    let id_action_778 = maps.play_c2s(backend, PlayServerbound::PlayerAction).unwrap();
    let id_swing_769 = maps.play_c2s(ProtocolVersion::V1_21_4, PlayServerbound::Swing).unwrap();
    let id_punch_778 = maps.play_c2s(backend, PlayServerbound::Punch).unwrap();
    let id_interact_769 = maps.play_c2s(ProtocolVersion::V1_21_4, PlayServerbound::Interact).unwrap();
    let id_attack_778 = maps.play_c2s(backend, PlayServerbound::Attack).unwrap();
    let id_select_769 = maps.play_c2s(ProtocolVersion::V1_21_4, PlayServerbound::SelectTrade).unwrap();
    let id_select_778 = maps.play_c2s(backend, PlayServerbound::SelectTrade).unwrap();

    let action_body = |action: i32, sequence: i32| {
        let mut b = Vec::new();
        write_varint(&mut b, action);
        0x0102_0304_0506_0708i64.encode(&mut b); // BlockPos-packed i64
        b.push(1u8); // direction UP
        write_varint(&mut b, sequence);
        b
    };
    let swing_body = |hand: i32| {
        let mut b = Vec::new();
        write_varint(&mut b, hand);
        b
    };
    let assert_action = |out: &Vec<(i32, Vec<u8>)>, want: i32, tail_seq: i32| {
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, id_action_778);
        let mut r = out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), want, "778 PlayerAction ordinal");
        let _pos = read_i64(&mut r).unwrap();
        assert_eq!(r[0], 1, "direction byte preserved");
        let mut r2 = &r[1..];
        assert_eq!(read_varint(&mut r2).unwrap(), tail_seq, "sequence preserved after the remapped action");
        assert!(r2.is_empty());
    };

    // Mining sequence: START (769 ordinal 0 -> 778 ordinal 0). The periodic
    // mining swing right after START must not become a Punch.
    let out = sess
        .translate_serverbound(Phase::Play, id_action_769, &action_body(0, 41))
        .unwrap();
    assert_action(&out, 0, 41);
    let out = sess.translate_serverbound(Phase::Play, id_swing_769, &swing_body(0)).unwrap();
    assert!(out.is_empty(), "periodic mining swing must not synthesize a Punch");

    // STOP (769 ordinal 2 -> 778 ordinal 3, shifted by CHANGE_DESTROY_DIRECTION).
    let out = sess
        .translate_serverbound(Phase::Play, id_action_769, &action_body(2, 42))
        .unwrap();
    assert_action(&out, 3, 42);
    // The STOP companion swing is suppressed exactly once.
    let out = sess.translate_serverbound(Phase::Play, id_swing_769, &swing_body(0)).unwrap();
    assert!(out.is_empty(), "the STOP companion swing is suppressed");

    // Axe attack: 769 Interact(mode=1 ATTACK) becomes the 778 Attack packet,
    // and its companion main-hand Swing becomes the Punch the backend needs
    // to broadcast the swing (its melee path never swings itself).
    let mut attack_body = Vec::new();
    write_varint(&mut attack_body, 77); // target entity
    write_varint(&mut attack_body, 1); // mode ATTACK
    write_bool(&mut attack_body, false); // sneaking
    let out = sess
        .translate_serverbound(Phase::Play, id_interact_769, &attack_body)
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, id_attack_778);
    let mut r = out[0].1.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 77);
    assert!(r.is_empty());
    let out = sess.translate_serverbound(Phase::Play, id_swing_769, &swing_body(0)).unwrap();
    assert_eq!(out.len(), 1, "the attack companion swing must forward as a Punch");
    assert_eq!(out[0].0, id_punch_778);
    assert!(out[0].1.is_empty(), "Punch has an empty body");

    // A standalone air swing after the attack also forwards.
    let out = sess.translate_serverbound(Phase::Play, id_swing_769, &swing_body(0)).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, id_punch_778);

    // Off-hand swings never become a (main-hand-only) Punch.
    let out = sess.translate_serverbound(Phase::Play, id_swing_769, &swing_body(1)).unwrap();
    assert!(out.is_empty(), "off-hand swing is dropped, not turned into a main-hand Punch");

    // Trade selection: the 769->778 SelectTrade body is the raw offer index.
    let mut sel = Vec::new();
    write_varint(&mut sel, 1);
    let out = sess.translate_serverbound(Phase::Play, id_select_769, &sel).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, id_select_778);
    assert_eq!(out[0].1, sel, "SelectTrade index body is preserved byte-for-byte");

    // ABORT (769 ordinal 1 -> 778 ordinal 2), then its companion swing is suppressed.
    let out = sess
        .translate_serverbound(Phase::Play, id_action_769, &action_body(1, 43))
        .unwrap();
    assert_action(&out, 2, 43);
    let out = sess.translate_serverbound(Phase::Play, id_swing_769, &swing_body(0)).unwrap();
    assert!(out.is_empty(), "the ABORT companion swing is suppressed");
}

#[test]
fn playtest_778_swing_animation_to_769_animate() {
    let maps = require_via_mappings!();
    let mut sess = ViaSession::new(ProtocolVersion::V1_21_4, ProtocolVersion::V26_4);
    let swing_778 = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::SwingAnimation).unwrap();
    let animate_769 = maps.play_s2c(ProtocolVersion::V1_21_4, PlayClientbound::Animate).unwrap();

    let swing_body = |hand: i32, anim: i32| {
        let mut b = Vec::new();
        write_varint(&mut b, 55); // entity
        write_varint(&mut b, hand);
        write_varint(&mut b, anim);
        write_varint(&mut b, 6); // duration
        b
    };

    // WHACK main hand -> Animate SWING_MAIN_HAND (action byte 0).
    let out = sess
        .translate_clientbound(Phase::Play, swing_778, &swing_body(0, 1))
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, animate_769);
    let mut r = out[0].1.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 55);
    assert_eq!(read_u8(&mut r).unwrap(), 0, "SWING_MAIN_HAND");
    assert!(r.is_empty());

    // WHACK off hand -> Animate SWING_OFF_HAND (action byte 3).
    let out = sess
        .translate_clientbound(Phase::Play, swing_778, &swing_body(1, 1))
        .unwrap();
    assert_eq!(out.len(), 1);
    let mut r = out[0].1.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 55);
    assert_eq!(read_u8(&mut r).unwrap(), 3, "SWING_OFF_HAND");

    // NONE animation plays no swing on a <=26.2 client.
    let out = sess
        .translate_clientbound(Phase::Play, swing_778, &swing_body(0, 0))
        .unwrap();
    assert!(out.is_empty(), "SWING_ANIMATION_NONE is dropped for <=26.2 clients");
}

#[test]
fn playtest_778_merchant_offers_two_offers_with_p4_round_trip_via_769() {
    let maps = require_via_mappings!();
    let v778 = ProtocolVersion::V26_4;
    let v769 = ProtocolVersion::V1_21_4;
    let item778 = |name: &str| {
        maps.registry_id_by_name(RegistryKind::Item, v778, name).unwrap()
    };
    let emerald = item778("minecraft:emerald");
    let bookshelf = item778("minecraft:bookshelf");
    let cobbled = item778("minecraft:cobbled_deepslate");
    let book = item778("minecraft:enchanted_book");
    let stored_ench_cid = maps
        .registry_id_by_name(RegistryKind::DataComponentType, v778, "minecraft:stored_enchantments")
        .unwrap();
    let damage_cid = maps
        .registry_id_by_name(RegistryKind::DataComponentType, v778, "minecraft:damage")
        .unwrap();
    // Protection IV in the 778 synced enchantment registry (any id round-trips
    // through the no-cfg translator; resolve the real one when present).
    let protection = maps
        .synced_registry(v778, "minecraft:enchantment")
        .and_then(|spec| spec.entries.iter().position(|(k, _)| k == "minecraft:protection"))
        .unwrap_or(0) as i32;

    let mut mo = Vec::new();
    write_varint(&mut mo, 7); // container_id
    write_varint(&mut mo, 2); // two offers: bookshelf first, P4 second
    // Offer 0: emerald x9 -> bookshelf, no second cost.
    write_varint(&mut mo, emerald);
    write_varint(&mut mo, 9);
    write_varint(&mut mo, 0); // empty exact matcher
    write_varint(&mut mo, 1); // result count
    write_varint(&mut mo, bookshelf);
    write_varint(&mut mo, 0); // 0 added components
    write_varint(&mut mo, 0); // 0 removed components
    write_bool(&mut mo, false); // no cost_b
    write_bool(&mut mo, false); // not exhausted
    1i32.encode(&mut mo); // uses
    12i32.encode(&mut mo); // max_uses
    2i32.encode(&mut mo); // xp
    3i32.encode(&mut mo); // special_price_diff
    0.05f32.encode(&mut mo); // price_multiplier
    4i32.encode(&mut mo); // demand
    // Offer 1 (P4): cobbled_deepslate x3 (matcher: damage=5) + emerald x2
    // -> enchanted book with stored Protection IV.
    write_varint(&mut mo, cobbled);
    write_varint(&mut mo, 3);
    write_varint(&mut mo, 1); // matcher entries
    write_varint(&mut mo, damage_cid);
    write_varint(&mut mo, 5);
    write_varint(&mut mo, 1); // result count
    write_varint(&mut mo, book);
    write_varint(&mut mo, 1); // 1 added component
    write_varint(&mut mo, 0); // 0 removed components
    write_varint(&mut mo, stored_ench_cid);
    write_varint(&mut mo, 1); // 1 stored enchantment
    write_varint(&mut mo, protection);
    write_varint(&mut mo, 4); // Protection IV
    write_bool(&mut mo, true); // cost_b present
    write_varint(&mut mo, emerald);
    write_varint(&mut mo, 2);
    write_varint(&mut mo, 0); // empty exact matcher
    write_bool(&mut mo, false); // not exhausted
    0i32.encode(&mut mo); // uses
    4i32.encode(&mut mo); // max_uses
    10i32.encode(&mut mo); // xp
    (-1i32).encode(&mut mo); // special_price_diff
    0.2f32.encode(&mut mo); // price_multiplier
    2i32.encode(&mut mo); // demand
    // villager_level, villager_xp, show_progress, can_restock
    write_varint(&mut mo, 5);
    write_varint(&mut mo, 99);
    write_bool(&mut mo, true);
    write_bool(&mut mo, false);

    let mut mo_769 = Vec::new();
    translate_merchant_offers(&mut mo.as_slice(), &mut mo_769, v778, v769)
        .expect("MerchantOffers 778 -> 769");
    let mut back = Vec::new();
    let mut r = mo_769.as_slice();
    translate_merchant_offers(&mut r, &mut back, v769, v778)
        .expect("MerchantOffers 769 -> 778");
    assert!(r.is_empty(), "no trailing bytes after the 769 MerchantOffers decode");
    assert_eq!(
        back, mo,
        "two-offer MerchantOffers (bookshelf, then P4 with cost_b + stored enchantments) round-trips 778 -> 769 -> 778 byte-for-byte"
    );
}
#[test]
fn layer8_264_command_context_vector_properties_downgrade_rewrite_and_upgrade() {
    let maps = require_via_mappings!();

    let specs: [(&str, &str); 10] = [
        ("v2", "minecraft:vec2"),
        ("v3", "minecraft:vec3"),
        ("cf", "minecraft:context_float_provider"),
        ("ci", "minecraft:context_int_provider"),
        ("mod", "minecraft:loot_modifier"),
        ("pred", "minecraft:loot_predicate"),
        ("tbl", "minecraft:loot_table"),
        ("slot", "minecraft:slot_source"),
        ("t", "minecraft:time"),
        ("ent", "minecraft:entity"),
    ];

    fn encode_tree<F>(specs: &[(&str, &str)], arg: F) -> Vec<u8>
    where
        F: Fn(usize) -> (i32, Vec<u8>, Option<Vec<u8>>),
    {
        let n = specs.len() as i32;
        let mut out = Vec::new();
        write_varint(&mut out, 1 + n * 2);
        out.push(0x00);
        write_varint(&mut out, n);
        for i in 0..n {
            write_varint(&mut out, 1 + i * 2);
        }
        for (i, (lit, _)) in specs.iter().enumerate() {
            out.push(0x01);
            write_varint(&mut out, 1);
            write_varint(&mut out, 2 + i as i32 * 2);
            write_str(&mut out, lit);
            let (parser_id, mut props, suggestion) = arg(i);
            let mut flags = 0x02 | 0x04;
            if suggestion.is_some() {
                flags |= 0x10;
            }
            out.push(flags);
            write_varint(&mut out, 0);
            write_str(&mut out, &format!("{lit}_arg"));
            write_varint(&mut out, parser_id);
            out.append(&mut props);
            if let Some(s) = suggestion {
                out.extend_from_slice(&s);
            }
        }
        write_varint(&mut out, 0); // root index
        out
    }

    let pid = |ver: ProtocolVersion, name: &str| -> i32 {
        maps.registry_id_by_name(RegistryKind::CommandArgumentType, ver, name)
            .unwrap_or_else(|| panic!("missing command argument parser {name} in {ver}"))
    };

    let build_264_actual = || {
        encode_tree(&specs, |i| {
            let name = specs[i].1;
            let mut props = Vec::new();
            match name {
                "minecraft:vec2" => write_bool(&mut props, true),
                "minecraft:vec3" => write_bool(&mut props, false),
                "minecraft:context_float_provider" => write_varint(&mut props, 7),
                "minecraft:context_int_provider" => write_varint(&mut props, 8),
                "minecraft:loot_modifier" => write_varint(&mut props, 4),
                "minecraft:loot_predicate" => write_varint(&mut props, 3),
                "minecraft:loot_table" => write_varint(&mut props, 11),
                "minecraft:slot_source" => write_varint(&mut props, 5),
                "minecraft:time" => {
                    props.push(0x03);
                    1i32.encode(&mut props);
                    10i32.encode(&mut props);
                }
                "minecraft:entity" => props.push(0x01),
                other => panic!("unexpected parser {other}"),
            }
            let suggestion = (i == 7).then(|| {
                let mut s = Vec::new();
                write_varint(&mut s, 2);
                s
            });
            (pid(ProtocolVersion::V26_4, name), props, suggestion)
        })
    };

    let build_263 = || {
        encode_tree(&specs, |i| {
            let name = specs[i].1;
            let mut props = Vec::new();
            match name {
                "minecraft:time" => 1i32.encode(&mut props),
                "minecraft:entity" => props.push(0x01),
                _ => {}
            }
            let suggestion = (i == 7).then(|| {
                let mut s = Vec::new();
                write_str(&mut s, "minecraft:summonable_entities");
                s
            });
            (pid(ProtocolVersion::V26_3, name), props, suggestion)
        })
    };

    let build_120 = || {
        encode_tree(&specs, |i| {
            let name = specs[i].1;
            let mut props = Vec::new();
            let parser_id = match name {
                "minecraft:vec2" | "minecraft:vec3" | "minecraft:time" | "minecraft:entity" => {
                    pid(ProtocolVersion::V1_20, name)
                }
                _ => {
                    write_varint(&mut props, 0); // brigadier:string SINGLE_WORD fallback
                    pid(ProtocolVersion::V1_20, "brigadier:string")
                }
            };
            if name == "minecraft:time" {
                1i32.encode(&mut props);
            } else if name == "minecraft:entity" {
                props.push(0x01);
            }
            let suggestion = (i == 7).then(|| {
                let mut s = Vec::new();
                write_str(&mut s, "minecraft:summonable_entities");
                s
            });
            (parser_id, props, suggestion)
        })
    };

    let build_264_defaults = || {
        encode_tree(&specs, |i| {
            let name = specs[i].1;
            let mut props = Vec::new();
            match name {
                "minecraft:vec2" | "minecraft:vec3" => write_bool(&mut props, true),
                "minecraft:context_float_provider"
                | "minecraft:context_int_provider" => write_varint(&mut props, 6),
                "minecraft:loot_modifier" => write_varint(&mut props, 4),
                "minecraft:loot_predicate" => write_varint(&mut props, 3),
                "minecraft:loot_table" => write_varint(&mut props, 2),
                "minecraft:slot_source" => write_varint(&mut props, 5),
                "minecraft:time" => {
                    props.push(0x01);
                    1i32.encode(&mut props);
                }
                "minecraft:entity" => props.push(0x01),
                other => panic!("unexpected parser {other}"),
            }
            let suggestion = (i == 7).then(|| {
                let mut s = Vec::new();
                write_varint(&mut s, 2);
                s
            });
            (pid(ProtocolVersion::V26_4, name), props, suggestion)
        })
    };

    let body_264 = build_264_actual();
    let body_263 = build_263();
    let body_120 = build_120();
    let body_264_defaults = build_264_defaults();

    let mut out = Vec::new();
    translate_commands(
        &mut body_264.as_slice(),
        &mut out,
        ProtocolVersion::V26_4,
        ProtocolVersion::V26_4,
    )
    .expect("26.4 -> 26.4 commands");
    assert_eq!(
        out, body_264,
        "26.4 -> 26.4 must preserve vector flags, context-key VarInts and suggestions byte-for-byte"
    );

    let mut out = Vec::new();
    translate_commands(
        &mut body_264.as_slice(),
        &mut out,
        ProtocolVersion::V26_4,
        ProtocolVersion::V26_3,
    )
    .expect("26.4 -> 26.3 commands");
    assert_eq!(
        out, body_263,
        "26.4 -> 26.3 must strip 26.4-only parser properties while keeping mixed nodes aligned"
    );

    let mut out = Vec::new();
    translate_commands(
        &mut body_264.as_slice(),
        &mut out,
        ProtocolVersion::V26_4,
        ProtocolVersion::V1_20,
    )
    .expect("26.4 -> 1.20 commands");
    assert_eq!(
        out, body_120,
        "26.4 -> 1.20 must consume properties even when degrading missing parsers to brigadier:string"
    );

    let mut out = Vec::new();
    translate_commands(
        &mut body_263.as_slice(),
        &mut out,
        ProtocolVersion::V26_3,
        ProtocolVersion::V26_4,
    )
    .expect("26.3 -> 26.4 commands");
    assert_eq!(
        out, body_264_defaults,
        "26.3 -> 26.4 must synthesize safe 26.4 parser property defaults"
    );

    assert_eq!(
        rewrite_commands_tree(&body_264, ProtocolVersion::V26_4, |_| true, &[])
            .expect("26.4 rewrite"),
        body_264,
        "26.4 rewrite must preserve every mixed-node parser property and node boundary"
    );
    assert_eq!(
        rewrite_commands_tree(&body_263, ProtocolVersion::V26_3, |_| true, &[])
            .expect("26.3 rewrite"),
        body_263,
        "26.3 rewrite must keep stripped mixed nodes aligned"
    );
}

#[test]
fn death_packet_bundle_v26_4_translates_cleanly_to_1_21_4_1_21_11_and_26_3() {
    let maps = require_via_mappings!();
    let src = ProtocolVersion::V26_4;

    let custom_name_id = maps
        .registry_id_by_name(RegistryKind::DataComponentType, src, "minecraft:custom_name")
        .expect("custom_name component id in 26.4");
    let lore_id = maps
        .registry_id_by_name(RegistryKind::DataComponentType, src, "minecraft:lore")
        .expect("lore component id in 26.4");
    let tooltip_display_id = maps
        .registry_id_by_name(RegistryKind::DataComponentType, src, "minecraft:tooltip_display")
        .expect("tooltip_display component id in 26.4");
    let sword_id = maps
        .registry_id_by_name(RegistryKind::Item, src, "minecraft:diamond_sword")
        .expect("diamond_sword item id in 26.4");

    // 1) PlayerCombatKill with team prefix/suffix, custom-named weapon hover, and show_entity hover
    let mut killer_hover = Compound::new();
    killer_hover.insert("action", Tag::String("show_entity".into()));
    killer_hover.insert("id", Tag::String("minecraft:player".into()));
    killer_hover.insert("uuid", Tag::IntArray(vec![1, 2, 3, 4]));
    let mut killer_name = Compound::new();
    killer_name.insert("text", Tag::String("Killer".into()));
    killer_hover.insert("name", Tag::Compound(killer_name));

    let mut team_prefix = Compound::new();
    team_prefix.insert("text", Tag::String("[Red] ".into()));
    let mut killer_comp = Compound::new();
    killer_comp.insert("text", Tag::String("Killer".into()));
    killer_comp.insert("hover_event", Tag::Compound(killer_hover));
    let mut team_suffix = Compound::new();
    team_suffix.insert("text", Tag::String(" [MVP]".into()));

    let mut weapon_hover = Compound::new();
    weapon_hover.insert("action", Tag::String("show_item".into()));
    weapon_hover.insert("id", Tag::String("minecraft:diamond_sword".into()));
    let mut weapon_comp = Compound::new();
    weapon_comp.insert("text", Tag::String("Excalibur".into()));
    weapon_comp.insert("hover_event", Tag::Compound(weapon_hover));

    let mut kill_msg = Compound::new();
    kill_msg.insert("translate", Tag::String("death.attack.player.item".into()));
    kill_msg.insert(
        "with",
        Tag::List(List::from_vec(vec![
            Tag::Compound({
                let mut victim = Compound::new();
                victim.insert("text", Tag::String("Victim".into()));
                victim
            }),
            Tag::Compound({
                let mut killer_full = Compound::new();
                killer_full.insert("text", Tag::String("".into()));
                killer_full.insert(
                    "extra",
                    Tag::List(List::from_vec(vec![
                        Tag::Compound(team_prefix),
                        Tag::Compound(killer_comp),
                        Tag::Compound(team_suffix),
                    ])),
                );
                killer_full
            }),
            Tag::Compound(weapon_comp),
        ])),
    );

    let mut kill_pkt = Vec::new();
    write_varint(&mut kill_pkt, 42); // player_id
    write_text_ver(&mut kill_pkt, &Tag::Compound(kill_msg), src).expect("encode kill text");

    // 2) SetHealth(0.0)
    let mut set_health_pkt = Vec::new();
    set_health_pkt.extend_from_slice(&0.0f32.to_be_bytes()); // health
    write_varint(&mut set_health_pkt, 20); // food
    set_health_pkt.extend_from_slice(&5.0f32.to_be_bytes()); // saturation

    // 3) EntityEvent(DEATH = 3)
    let mut entity_event_pkt = Vec::new();
    entity_event_pkt.extend_from_slice(&42i32.to_be_bytes()); // entity_id
    entity_event_pkt.push(3u8); // DEATH

    // 4) ContainerSetContent with a custom-named sword + lore + tooltip_display (26.4 split_lines bool!)
    let mut content_pkt = Vec::new();
    write_varint(&mut content_pkt, 0); // container_id = player inventory
    write_varint(&mut content_pkt, 7); // state_id
    write_varint(&mut content_pkt, 2); // 2 slots
    // Slot 0: diamond_sword with 3 components
    write_varint(&mut content_pkt, 1); // count
    write_varint(&mut content_pkt, sword_id);
    write_varint(&mut content_pkt, 3); // added_count
    write_varint(&mut content_pkt, 0); // removed_count
    // custom_name
    write_varint(&mut content_pkt, custom_name_id);
    let mut cname = Compound::new();
    cname.insert("text", Tag::String("Excalibur".into()));
    write_text_ver(&mut content_pkt, &Tag::Compound(cname), src).expect("encode custom_name");
    // lore
    write_varint(&mut content_pkt, lore_id);
    write_varint(&mut content_pkt, 1);
    let mut lore_line = Compound::new();
    lore_line.insert("text", Tag::String("Sharp edge".into()));
    write_text_ver(&mut content_pkt, &Tag::Compound(lore_line), src).expect("encode lore");
    // tooltip_display (26.4 wire: split_lines bool, hide_tooltip bool, hidden VarInt[])
    write_varint(&mut content_pkt, tooltip_display_id);
    write_bool(&mut content_pkt, true); // split_lines
    write_bool(&mut content_pkt, false); // hide_tooltip
    write_varint(&mut content_pkt, 1); // 1 hidden component
    write_varint(&mut content_pkt, lore_id);
    // Slot 1: empty
    write_varint(&mut content_pkt, 0);
    // Carried: empty
    write_varint(&mut content_pkt, 0);

    // 5) PlayerCombatEnd
    let mut combat_end_pkt = Vec::new();
    write_varint(&mut combat_end_pkt, 100); // duration

    // 6) Respawn (real 26.4 CommonPlayerSpawnInfo wire: no hashed_seed, no is_debug, VarInt modes)
    let mut respawn_pkt = Vec::new();
    write_varint(&mut respawn_pkt, 0); // dimension_type registry id
    write_str(&mut respawn_pkt, "minecraft:overworld"); // dimension_name
    write_varint(&mut respawn_pkt, 0); // game_mode = survival
    write_varint(&mut respawn_pkt, 0); // previous_game_mode = none (0 => None, v+1 => Some(v))
    write_bool(&mut respawn_pkt, false); // is_flat
    write_bool(&mut respawn_pkt, false); // has_death_location
    write_varint(&mut respawn_pkt, 0); // portal_cooldown
    write_varint(&mut respawn_pkt, 63); // sea_level
    respawn_pkt.push(0u8); // data_kept

    let bundle: &[(PlayClientbound, &[u8])] = &[
        (PlayClientbound::PlayerCombatKill, &kill_pkt),
        (PlayClientbound::SetHealth, &set_health_pkt),
        (PlayClientbound::EntityEvent, &entity_event_pkt),
        (PlayClientbound::ContainerSetContent, &content_pkt),
        (PlayClientbound::PlayerCombatEnd, &combat_end_pkt),
        (PlayClientbound::Respawn, &respawn_pkt),
    ];

    for dst in [
        ProtocolVersion::V1_21_4,
        ProtocolVersion::V1_21_11,
        ProtocolVersion::V26_3,
    ] {
        let mut via = ViaSession::new(dst, src);
        for (kind, body) in bundle {
            let src_id = maps
                .play_s2c(src, *kind)
                .unwrap_or_else(|| panic!("src id missing for {kind:?}"));
            let out_pkts = via
                .translate_clientbound(Phase::Play, src_id, body)
                .unwrap_or_else(|e| panic!("failed {kind:?} {src} -> {dst}: {e}"));
            assert_eq!(out_pkts.len(), 1, "expected 1 output packet for {kind:?} {src} -> {dst}");
            let (dst_id, out_body) = &out_pkts[0];
            let expected_dst_id = maps
                .play_s2c(dst, *kind)
                .unwrap_or_else(|| panic!("dst id missing for {kind:?} in {dst}"));
            assert_eq!(*dst_id, expected_dst_id, "dst id mismatch for {kind:?} {src} -> {dst}");

            // Assert full byte decode of target packet body (no trailing garbage or truncation).
            let mut r = out_body.as_slice();
            match kind {
                PlayClientbound::PlayerCombatKill => {
                    assert_eq!(read_varint(&mut r).expect("player_id"), 42);
                    let _ = read_text_ver(&mut r, dst).expect("kill text decode");
                }
                PlayClientbound::SetHealth => {
                    assert_eq!(read_f32(&mut r).expect("health"), 0.0);
                    assert_eq!(read_varint(&mut r).expect("food"), 20);
                    assert_eq!(read_f32(&mut r).expect("saturation"), 5.0);
                }
                PlayClientbound::EntityEvent => {
                    assert_eq!(read_i32(&mut r).expect("entity_id"), 42);
                    assert_eq!(read_u8(&mut r).expect("event"), 3);
                }
                PlayClientbound::ContainerSetContent => {
                    assert_eq!(read_varint(&mut r).expect("cid"), 0);
                    assert_eq!(read_varint(&mut r).expect("state_id"), 7);
                    assert_eq!(read_varint(&mut r).expect("slot count"), 2);
                    // Round-trip translate back from dst -> dst to validate every byte of slot 0, slot 1, carried.
                    let mut check = Vec::new();
                    translate_slot(&mut r, &mut check, dst, dst).expect("slot 0 decode");
                    translate_slot(&mut r, &mut check, dst, dst).expect("slot 1 decode");
                    translate_slot(&mut r, &mut check, dst, dst).expect("carried decode");
                }
                PlayClientbound::PlayerCombatEnd => {
                    assert_eq!(read_varint(&mut r).expect("duration"), 100);
                }
                PlayClientbound::Respawn => {
                    let _ = read_varint(&mut r).expect("dim_type");
                    assert_eq!(read_str(&mut r).expect("dim_name"), "minecraft:overworld");
                    assert_eq!(read_i64(&mut r).expect("seed"), 0); // synthesized when translating from 26.4
                    if dst >= ProtocolVersion::V26_3 {
                        assert_eq!(read_varint(&mut r).expect("gamemode"), 0);
                        assert_eq!(read_varint(&mut r).expect("prev_gamemode"), 0);
                    } else {
                        assert_eq!(read_u8(&mut r).expect("gamemode"), 0);
                        assert_eq!(read_i8(&mut r).expect("prev_gamemode"), -1);
                    }
                    let _ = read_bool(&mut r).expect("is_debug");
                    let _ = read_bool(&mut r).expect("is_flat");
                    assert!(!read_bool(&mut r).expect("has_death_loc"));
                    assert_eq!(read_varint(&mut r).expect("portal_cooldown"), 0);
                    assert_eq!(read_varint(&mut r).expect("sea_level"), 63);
                    assert_eq!(read_u8(&mut r).expect("data_kept"), 0);
                }
                other => panic!("unexpected packet {other:?}"),
            }
            assert!(
                r.is_empty(),
                "trailing bytes after decoding {kind:?} {src} -> {dst}: {} bytes left",
                r.len()
            );
        }
    }
}
