//! Vanilla `HashOps.CRC32C_INSTANCE` component hashing for `1.21.5+` `HashedSlot` parity.
//!
//! When a `<= 1.21.4` client sends `ContainerClick` to a `1.21.5+` server, the server compares
//! each clicked/carried `HashedSlot`'s component CRC-32C hashes against its own `ItemStack`
//! components. Computing real Castagnoli CRC-32C persistent-codec hashes avoids forcing full
//! inventory resyncs on every click.

use mc_nbt::Tag;
use std::sync::LazyLock;

use crate::generated::{ProtocolVersion, RegistryKind};
use crate::mappings::ViaMappings;
use crate::wire::{
    read_bool, read_count, read_f32, read_i32, read_nbt, read_str, read_varint,
};

// Castagnoli CRC-32C (reflected polynomial 0x82F63B78).
static CRC_TABLE: LazyLock<[u32; 256]> = LazyLock::new(|| {
    let mut t = [0u32; 256];
    for (i, e) in t.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x82F6_3B78
            } else {
                c >> 1
            };
        }
        *e = c;
    }
    t
});

/// Compute the Castagnoli CRC-32C checksum of `bytes`.
pub fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

const TAG_EMPTY: u8 = 1;
const TAG_MAP_START: u8 = 2;
const TAG_MAP_END: u8 = 3;
const TAG_LIST_START: u8 = 4;
const TAG_LIST_END: u8 = 5;
const TAG_BYTE: u8 = 6;
const TAG_SHORT: u8 = 7;
const TAG_INT: u8 = 8;
const TAG_LONG: u8 = 9;
const TAG_FLOAT: u8 = 10;
const TAG_DOUBLE: u8 = 11;
const TAG_STRING: u8 = 12;
const TAG_BOOLEAN: u8 = 13;
const TAG_BYTE_ARRAY_START: u8 = 14;
const TAG_BYTE_ARRAY_END: u8 = 15;
const TAG_INT_ARRAY_START: u8 = 16;
const TAG_INT_ARRAY_END: u8 = 17;
const TAG_LONG_ARRAY_START: u8 = 18;
const TAG_LONG_ARRAY_END: u8 = 19;

/// Persistent-codec value tree hashed by `HashOps.CRC32C_INSTANCE`.
#[derive(Debug, Clone)]
pub enum H {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Str(String),
    Bool(bool),
    List(Vec<H>),
    Map(Vec<(String, H)>),
    ByteArray(Vec<i8>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
    Empty,
}

fn hash_u32(v: &H) -> u32 {
    let mut buf = Vec::with_capacity(24);
    write_hashed(v, &mut buf);
    crc32c(&buf)
}

/// Serialize `v` in HashOps framing. Guava primitive writes and 32-bit
/// `HashCode.asBytes()` child hashes are both little-endian.
fn write_hashed(v: &H, out: &mut Vec<u8>) {
    match v {
        H::Byte(x) => {
            out.push(TAG_BYTE);
            out.push(*x as u8);
        }
        H::Short(x) => {
            out.push(TAG_SHORT);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Int(x) => {
            out.push(TAG_INT);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Long(x) => {
            out.push(TAG_LONG);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Float(x) => {
            out.push(TAG_FLOAT);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Double(x) => {
            out.push(TAG_DOUBLE);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Str(s) => {
            out.push(TAG_STRING);
            let utf16_len = s.encode_utf16().count() as i32;
            out.extend_from_slice(&utf16_len.to_le_bytes());
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
        }
        H::Bool(b) => {
            out.push(TAG_BOOLEAN);
            out.push(u8::from(*b));
        }
        H::List(items) => {
            out.push(TAG_LIST_START);
            for item in items {
                out.extend_from_slice(&hash_u32(item).to_le_bytes());
            }
            out.push(TAG_LIST_END);
        }
        H::Map(entries) => {
            out.push(TAG_MAP_START);
            let mut hashed: Vec<(u32, u32)> = entries
                .iter()
                .map(|(k, val)| (hash_u32(&H::Str(k.clone())), hash_u32(val)))
                .collect();
            hashed.sort_by(|a, b| {
                (a.0 as u64)
                    .cmp(&(b.0 as u64))
                    .then((a.1 as u64).cmp(&(b.1 as u64)))
            });
            for (k, val) in hashed {
                out.extend_from_slice(&k.to_le_bytes());
                out.extend_from_slice(&val.to_le_bytes());
            }
            out.push(TAG_MAP_END);
        }
        H::ByteArray(a) => {
            out.push(TAG_BYTE_ARRAY_START);
            out.extend(a.iter().map(|b| *b as u8));
            out.push(TAG_BYTE_ARRAY_END);
        }
        H::IntArray(a) => {
            out.push(TAG_INT_ARRAY_START);
            for i in a {
                out.extend_from_slice(&i.to_le_bytes());
            }
            out.push(TAG_INT_ARRAY_END);
        }
        H::LongArray(a) => {
            out.push(TAG_LONG_ARRAY_START);
            for i in a {
                out.extend_from_slice(&i.to_le_bytes());
            }
            out.push(TAG_LONG_ARRAY_END);
        }
        H::Empty => out.push(TAG_EMPTY),
    }
}

/// Top-level signed 32-bit `HashOps.CRC32C_INSTANCE` hash of `v`.
pub fn hash_value(v: &H) -> i32 {
    hash_u32(v) as i32
}

/// Convert an `mc_nbt::Tag` into its `HashOps` tree.
pub fn tag_to_h(tag: &Tag) -> H {
    match tag {
        Tag::End => H::Empty,
        Tag::Byte(v) => H::Byte(*v),
        Tag::Short(v) => H::Short(*v),
        Tag::Int(v) => H::Int(*v),
        Tag::Long(v) => H::Long(*v),
        Tag::Float(v) => H::Float(*v),
        Tag::Double(v) => H::Double(*v),
        Tag::ByteArray(v) => H::ByteArray(v.clone()),
        Tag::String(s) => H::Str(s.clone()),
        Tag::List(l) => H::List(l.0.iter().map(tag_to_h).collect()),
        Tag::Compound(c) => H::Map(
            c.iter()
                .map(|(k, v)| (k.to_string(), tag_to_h(v)))
                .collect(),
        ),
        Tag::IntArray(v) => H::IntArray(v.clone()),
        Tag::LongArray(v) => H::LongArray(v.clone()),
    }
}

fn dye_color_name(id: i32) -> Option<&'static str> {
    Some(match id {
        0 => "white",
        1 => "orange",
        2 => "magenta",
        3 => "light_blue",
        4 => "yellow",
        5 => "lime",
        6 => "pink",
        7 => "gray",
        8 => "light_gray",
        9 => "cyan",
        10 => "purple",
        11 => "blue",
        12 => "brown",
        13 => "green",
        14 => "red",
        15 => "black",
        _ => return None,
    })
}

/// Decode one wire `MobEffectInstance` into its persistent-codec hash tree.
/// `with_id` is false for the nested `hidden_effect`, whose details codec carries no effect id.
fn potion_effect_wire_to_h(
    r: &mut &[u8],
    dst: ProtocolVersion,
    depth: usize,
    with_id: bool,
) -> Option<H> {
    if depth >= 16 {
        return None;
    }
    let maps = ViaMappings::global();
    let mut entries = Vec::with_capacity(8);
    if with_id {
        let effect = read_varint(r).ok()?;
        let name = maps.registry_name(RegistryKind::MobEffect, dst, effect)?;
        entries.push(("id".to_string(), H::Str(name.to_string())));
    }
    let amplifier = read_varint(r).ok()?;
    let duration = read_varint(r).ok()?;
    let ambient = read_bool(r).ok()?;
    let show_particles = read_bool(r).ok()?;
    let show_icon = read_bool(r).ok()?;
    if amplifier != 0 {
        entries.push(("amplifier".to_string(), H::Int(amplifier)));
    }
    if duration != 0 {
        entries.push(("duration".to_string(), H::Int(duration)));
    }
    if ambient {
        entries.push(("ambient".to_string(), H::Bool(true)));
    }
    if !show_particles {
        entries.push(("show_particles".to_string(), H::Bool(false)));
    }
    entries.push(("show_icon".to_string(), H::Bool(show_icon)));
    if read_bool(r).ok()? {
        let hidden = potion_effect_wire_to_h(r, dst, depth + 1, false)?;
        entries.push(("hidden_effect".to_string(), hidden));
    }
    Some(H::Map(entries))
}

/// Decode a wire `potion_contents` component into its persistent-codec hash tree:
/// optional potion identifier, optional RGB color, non-empty custom effect list,
/// and optional custom name. Defaults omitted by the persistent codec stay absent.
fn potion_contents_wire_to_h(r: &mut &[u8], dst: ProtocolVersion) -> Option<H> {
    let maps = ViaMappings::global();
    let mut entries = Vec::with_capacity(4);
    if read_bool(r).ok()? {
        let potion = read_varint(r).ok()?;
        let name = maps.registry_name(RegistryKind::Potion, dst, potion)?;
        entries.push(("potion".to_string(), H::Str(name.to_string())));
    }
    if read_bool(r).ok()? {
        entries.push(("custom_color".to_string(), H::Int(read_i32(r).ok()?)));
    }
    let effect_count = read_count(r, 1024).ok()?;
    if effect_count != 0 {
        let mut effects = Vec::with_capacity(effect_count.min(16));
        for _ in 0..effect_count {
            effects.push(potion_effect_wire_to_h(r, dst, 0, true)?);
        }
        entries.push(("custom_effects".to_string(), H::List(effects)));
    }
    if dst >= ProtocolVersion::V1_21_2 && read_bool(r).ok()? {
        entries.push(("custom_name".to_string(), H::Str(read_str(r).ok()?)));
    }
    Some(H::Map(entries))
}

/// Hash a `1.21.5+` wire-encoded component payload using `HashOps.CRC32C_INSTANCE`.
///
/// `short_name` is the component name without the `"minecraft:"` prefix.
/// Returns `None` for components whose persistent codec is not modeled here (callers fall back
/// to `0`, which safely triggers a server slot resync without false positives).
pub fn hash_wire_component(short_name: &str, wire: &[u8], dst: ProtocolVersion) -> Option<i32> {
    let mut r = wire;
    let h = match short_name {
        "max_stack_size"
        | "max_damage"
        | "damage"
        | "repair_cost"
        | "map_id"
        | "ominous_bottle_amplifier"
        | "additional_trade_cost" => H::Int(read_varint(&mut r).ok()?),

        "enchantable" => H::Map(vec![("value".to_string(), H::Int(read_varint(&mut r).ok()?))]),

        "rarity" => {
            let v = read_varint(&mut r).ok()?;
            let name = match v {
                0 => "common",
                1 => "uncommon",
                2 => "rare",
                3 => "epic",
                _ => return None,
            };
            H::Str(name.to_string())
        }

        "enchantment_glint_override" => H::Bool(read_bool(&mut r).ok()?),

        "unbreakable" | "glider" | "creative_slot_lock" => H::Map(Vec::new()),

        "intangible_projectile" => {
            if r.is_empty() {
                H::Map(Vec::new())
            } else {
                let tag = read_nbt(&mut r).ok()?;
                tag_to_h(&tag)
            }
        }

        "map_color" | "dyed_color" => H::Int(read_i32(&mut r).ok()?),

        "base_color" | "dye" => {
            let id = read_varint(&mut r).ok()?;
            H::Str(dye_color_name(id)?.to_string())
        }

        "item_model" | "tooltip_style" | "note_block_sound" => H::Str(read_str(&mut r).ok()?),

        "custom_name" | "item_name" => {
            let tag = read_nbt(&mut r).ok()?;
            tag_to_h(&tag)
        }

        "lore" => {
            let n = read_count(&mut r, 256).ok()?;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                let tag = read_nbt(&mut r).ok()?;
                items.push(tag_to_h(&tag));
            }
            H::List(items)
        }

        "custom_data"
        | "bucket_entity_data"
        | "entity_data"
        | "block_entity_data"
        | "debug_stick_state"
        | "map_decorations"
        | "recipes"
        | "container_loot" => {
            let tag = read_nbt(&mut r).ok()?;
            tag_to_h(&tag)
        }

        "enchantments" | "stored_enchantments" => {
            let n = read_count(&mut r, 256).ok()?;
            let reg = ViaMappings::global().synced_registry(dst, "minecraft:enchantment")?;
            let mut entries = Vec::with_capacity(n);
            for _ in 0..n {
                let eid = read_varint(&mut r).ok()?;
                let lvl = read_varint(&mut r).ok()?;
                if eid < 0 {
                    return None;
                }
                let (ename, _) = reg.entries.get(eid as usize)?;
                entries.push((ename.clone(), H::Int(lvl)));
            }
            H::Map(entries)
        }

        "food" => {
            let nutrition = read_varint(&mut r).ok()?;
            let saturation = read_f32(&mut r).ok()?;
            let can_always_eat = read_bool(&mut r).ok()?;
            let mut entries = Vec::with_capacity(3);
            entries.push(("nutrition".to_string(), H::Int(nutrition)));
            entries.push(("saturation".to_string(), H::Float(saturation)));
            if can_always_eat {
                entries.push(("can_always_eat".to_string(), H::Bool(true)));
            }
            H::Map(entries)
        }

        "use_cooldown" => {
            let seconds = read_f32(&mut r).ok()?;
            let mut entries = Vec::with_capacity(2);
            entries.push(("seconds".to_string(), H::Float(seconds)));
            if read_bool(&mut r).ok()? {
                let group = read_str(&mut r).ok()?;
                entries.push(("cooldown_group".to_string(), H::Str(group)));
            }
            H::Map(entries)
        }

        "potion_contents" => potion_contents_wire_to_h(&mut r, dst)?,

        _ => return None,
    };

    Some(hash_value(&h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{read_bool, write_bool, write_nbt, write_str, write_varint};
    use mc_nbt::{Compound, Tag};
    use mc_protocol::Encode;

    #[test]
    fn hashops_uses_little_endian_guava_payloads() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(hash_value(&H::Int(42)), 0x1E13_2948u32 as i32);
        assert_eq!(hash_value(&H::Bool(true)), 0xC336_CEC2u32 as i32);
        assert_eq!(hash_value(&H::Map(Vec::new())), 0xC574_B4C8u32 as i32);
        assert_eq!(
            hash_value(&H::Str("minecraft:swiftness".to_string())),
            0xBCA8_2B14u32 as i32
        );
    }

    #[test]
    fn potion_contents_hashes_persistent_potion_color_effects_and_name() {
        let maps = ViaMappings::global();
        let dst = ProtocolVersion::V26_4;
        let swiftness = maps
            .registry_id_by_name(RegistryKind::Potion, dst, "minecraft:swiftness")
            .expect("swiftness potion");
        let speed = maps
            .registry_id_by_name(RegistryKind::MobEffect, dst, "minecraft:speed")
            .expect("speed effect");

        let mut wire = Vec::new();
        write_bool(&mut wire, true);
        write_varint(&mut wire, swiftness);
        write_bool(&mut wire, true);
        0x0011_2233i32.encode(&mut wire);
        write_varint(&mut wire, 1); // one custom effect
        write_varint(&mut wire, speed);
        write_varint(&mut wire, 1); // amplifier
        write_varint(&mut wire, 200); // duration
        write_bool(&mut wire, false); // ambient
        write_bool(&mut wire, true); // show_particles (default, omitted persistently)
        write_bool(&mut wire, true); // show_icon
        write_bool(&mut wire, false); // no hidden_effect
        write_bool(&mut wire, true);
        write_str(&mut wire, "Rush");

        let got = hash_wire_component("potion_contents", &wire, dst).expect("potion hash");
        let expected = H::Map(vec![
            ("potion".to_string(), H::Str("minecraft:swiftness".to_string())),
            ("custom_color".to_string(), H::Int(0x0011_2233)),
            (
                "custom_effects".to_string(),
                H::List(vec![H::Map(vec![
                    ("id".to_string(), H::Str("minecraft:speed".to_string())),
                    ("amplifier".to_string(), H::Int(1)),
                    ("duration".to_string(), H::Int(200)),
                    ("show_icon".to_string(), H::Bool(true)),
                ])]),
            ),
            ("custom_name".to_string(), H::Str("Rush".to_string())),
        ]);
        assert_eq!(got, hash_value(&expected));
        assert_ne!(got, 0, "translated legacy potions must not fall back to the zero hash");

        let strength = maps
            .registry_id_by_name(RegistryKind::Potion, dst, "minecraft:strength")
            .expect("strength potion");
        let mut plain_swiftness = Vec::new();
        write_bool(&mut plain_swiftness, true);
        write_varint(&mut plain_swiftness, swiftness);
        write_bool(&mut plain_swiftness, false);
        write_varint(&mut plain_swiftness, 0);
        write_bool(&mut plain_swiftness, false);
        let mut plain_strength = Vec::new();
        write_bool(&mut plain_strength, true);
        write_varint(&mut plain_strength, strength);
        write_bool(&mut plain_strength, false);
        write_varint(&mut plain_strength, 0);
        write_bool(&mut plain_strength, false);
        assert_ne!(
            hash_wire_component("potion_contents", &plain_swiftness, dst),
            hash_wire_component("potion_contents", &plain_strength, dst),
            "distinct potion identities must not share a component hash"
        );
    }

    #[test]
    fn legacy_nbt_potion_receives_real_potion_contents_hash() {
        let maps = ViaMappings::global();
        let src = ProtocolVersion::V1_20_2;
        let dst = ProtocolVersion::V26_4;
        let potion_item = maps
            .registry_id_by_name(RegistryKind::Item, src, "minecraft:potion")
            .expect("potion item");
        let mut legacy_nbt = Compound::new();
        legacy_nbt.put_str("Potion", "minecraft:swiftness");

        let mut slot = Vec::new();
        write_bool(&mut slot, true);
        write_varint(&mut slot, potion_item);
        1i8.encode(&mut slot);
        write_nbt(&mut slot, &Tag::Compound(legacy_nbt));

        let mut hashed = Vec::new();
        let mut r = slot.as_slice();
        crate::items::translate_slot_to_hashed(&mut r, &mut hashed, src, dst)
            .expect("legacy slot translates");
        assert!(r.is_empty());

        let mut hr = hashed.as_slice();
        assert!(read_bool(&mut hr).unwrap());
        let _item = read_varint(&mut hr).unwrap();
        assert_eq!(read_varint(&mut hr).unwrap(), 1);
        let added = read_count(&mut hr, 512).unwrap();
        let mut potion_hash = None;
        for _ in 0..added {
            let component = read_varint(&mut hr).unwrap();
            let hash = read_i32(&mut hr).unwrap();
            if maps.registry_name(RegistryKind::DataComponentType, dst, component)
                == Some("minecraft:potion_contents")
            {
                potion_hash = Some(hash);
            }
        }
        let expected = H::Map(vec![
            ("potion".to_string(), H::Str("minecraft:swiftness".to_string())),
        ]);
        assert_eq!(potion_hash, Some(hash_value(&expected)));
        assert_ne!(potion_hash, Some(0));
    }
}
