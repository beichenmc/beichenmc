//! Vanilla `HashOps.CRC32C_INSTANCE` component hashing for `1.21.5+` `HashedSlot` parity.
//!
//! When a `<= 1.21.4` client sends `ContainerClick` to a `1.21.5+` server, the server compares
//! each clicked/carried `HashedSlot`'s component CRC-32C hashes against its own `ItemStack`
//! components. Computing real Castagnoli CRC-32C persistent-codec hashes avoids forcing full
//! inventory resyncs on every click.

use mc_nbt::Tag;
use std::sync::LazyLock;

use crate::generated::ProtocolVersion;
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

fn write_hashed(v: &H, out: &mut Vec<u8>) {
    match v {
        H::Byte(x) => {
            out.push(TAG_BYTE);
            out.extend_from_slice(&x.to_be_bytes());
        }
        H::Short(x) => {
            out.push(TAG_SHORT);
            out.extend_from_slice(&x.to_be_bytes());
        }
        H::Int(x) => {
            out.push(TAG_INT);
            out.extend_from_slice(&x.to_be_bytes());
        }
        H::Long(x) => {
            out.push(TAG_LONG);
            out.extend_from_slice(&x.to_be_bytes());
        }
        H::Float(x) => {
            out.push(TAG_FLOAT);
            out.extend_from_slice(&x.to_be_bytes());
        }
        H::Double(x) => {
            out.push(TAG_DOUBLE);
            out.extend_from_slice(&x.to_be_bytes());
        }
        H::Str(s) => {
            out.push(TAG_STRING);
            let utf16_len = s.encode_utf16().count() as i32;
            out.extend_from_slice(&utf16_len.to_be_bytes());
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
        }
        H::Bool(b) => {
            out.push(TAG_BOOLEAN);
            out.push(u8::from(*b));
        }
        H::List(items) => {
            out.push(TAG_LIST_START);
            for item in items {
                out.extend_from_slice(&hash_u32(item).to_be_bytes());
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
                out.extend_from_slice(&k.to_be_bytes());
                out.extend_from_slice(&val.to_be_bytes());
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
                out.extend_from_slice(&i.to_be_bytes());
            }
            out.push(TAG_INT_ARRAY_END);
        }
        H::LongArray(a) => {
            out.push(TAG_LONG_ARRAY_START);
            for i in a {
                out.extend_from_slice(&i.to_be_bytes());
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

        _ => return None,
    };

    Some(hash_value(&h))
}
