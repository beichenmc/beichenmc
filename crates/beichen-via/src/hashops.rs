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
    read_bool, read_count, read_f32, read_f64, read_i32, read_i64, read_nbt, read_str, read_uuid,
    read_varint,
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

fn firework_explosion_wire_to_h(r: &mut &[u8]) -> Option<H> {
    let shape = match read_varint(r).ok()? {
        0 => "small_ball",
        1 => "large_ball",
        2 => "star",
        3 => "creeper",
        4 => "burst",
        _ => return None,
    };
    let nc = read_count(r, 65536).ok()?;
    let mut colors = Vec::with_capacity(nc.min(32));
    for _ in 0..nc {
        colors.push(read_i32(r).ok()?);
    }
    let nf = read_count(r, 65536).ok()?;
    let mut fade_colors = Vec::with_capacity(nf.min(32));
    for _ in 0..nf {
        fade_colors.push(read_i32(r).ok()?);
    }
    let has_trail = read_bool(r).ok()?;
    let has_twinkle = read_bool(r).ok()?;

    let mut entries = Vec::with_capacity(5);
    entries.push(("shape".to_string(), H::Str(shape.to_string())));
    if !colors.is_empty() {
        entries.push(("colors".to_string(), H::IntArray(colors)));
    }
    if !fade_colors.is_empty() {
        entries.push(("fade_colors".to_string(), H::IntArray(fade_colors)));
    }
    if has_trail {
        entries.push(("has_trail".to_string(), H::Bool(true)));
    }
    if has_twinkle {
        entries.push(("has_twinkle".to_string(), H::Bool(true)));
    }
    Some(H::Map(entries))
}

fn uuid_to_h_int_array(u: uuid::Uuid) -> H {
    let b = u.as_bytes();
    H::IntArray(vec![
        i32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        i32::from_be_bytes([b[4], b[5], b[6], b[7]]),
        i32::from_be_bytes([b[8], b[9], b[10], b[11]]),
        i32::from_be_bytes([b[12], b[13], b[14], b[15]]),
    ])
}

fn read_profile_props_to_h(r: &mut &[u8]) -> Option<Vec<H>> {
    let n = read_count(r, 64).ok()?;
    let mut props = Vec::with_capacity(n.min(8));
    for _ in 0..n {
        let name = read_str(r).ok()?;
        let value = read_str(r).ok()?;
        let sig = if read_bool(r).ok()? {
            Some(read_str(r).ok()?)
        } else {
            None
        };
        let mut p = Vec::with_capacity(3);
        p.push(("name".to_string(), H::Str(name)));
        p.push(("value".to_string(), H::Str(value)));
        if let Some(s) = sig {
            p.push(("signature".to_string(), H::Str(s)));
        }
        props.push(H::Map(p));
    }
    Some(props)
}

fn profile_wire_to_h(r: &mut &[u8], dst: ProtocolVersion) -> Option<H> {
    let (name, uuid, props, body, cape, elytra, model) = if dst >= ProtocolVersion::V1_21_9 {
        let kind = read_varint(r).ok()?;
        let (nm, u, ps) = if kind == 1 {
            let u = read_uuid(r).ok()?;
            let nm = read_str(r).ok()?;
            let ps = read_profile_props_to_h(r)?;
            (Some(nm), Some(u), ps)
        } else if kind == 0 {
            let nm = if read_bool(r).ok()? { Some(read_str(r).ok()?) } else { None };
            let u = if read_bool(r).ok()? { Some(read_uuid(r).ok()?) } else { None };
            let ps = read_profile_props_to_h(r)?;
            (nm, u, ps)
        } else {
            return None;
        };
        let body = if read_bool(r).ok()? { Some(read_str(r).ok()?) } else { None };
        let cape = if read_bool(r).ok()? { Some(read_str(r).ok()?) } else { None };
        let elytra = if read_bool(r).ok()? { Some(read_str(r).ok()?) } else { None };
        let model = if read_bool(r).ok()? { Some(read_varint(r).ok()?) } else { None };
        (nm, u, ps, body, cape, elytra, model)
    } else {
        let nm = if read_bool(r).ok()? { Some(read_str(r).ok()?) } else { None };
        let u = if read_bool(r).ok()? { Some(read_uuid(r).ok()?) } else { None };
        let ps = read_profile_props_to_h(r)?;
        (nm, u, ps, None, None, None, None)
    };

    let mut entries = Vec::with_capacity(7);
    if let Some(nm) = name {
        entries.push(("name".to_string(), H::Str(nm)));
    }
    if let Some(u) = uuid {
        entries.push(("id".to_string(), uuid_to_h_int_array(u)));
    }
    if !props.is_empty() {
        entries.push(("properties".to_string(), H::List(props)));
    }
    if let Some(tex) = body {
        entries.push(("texture".to_string(), H::Str(tex)));
    }
    if let Some(c) = cape {
        entries.push(("cape".to_string(), H::Str(c)));
    }
    if let Some(e) = elytra {
        entries.push(("elytra".to_string(), H::Str(e)));
    }
    if let Some(m) = model {
        let m_str = match m {
            0 => "wide",
            1 => "slim",
            _ => return None,
        };
        entries.push(("model".to_string(), H::Str(m_str.to_string())));
    }
    Some(H::Map(entries))
}

fn attribute_modifiers_wire_to_h(r: &mut &[u8], dst: ProtocolVersion) -> Option<H> {
    let maps = ViaMappings::global();
    let n = read_count(r, 4096).ok()?;
    let mut mods = Vec::with_capacity(n.min(16));
    for _ in 0..n {
        let attr_id = read_varint(r).ok()?;
        let attr_name = maps.registry_name(RegistryKind::Attribute, dst, attr_id)?;
        let mod_id = read_str(r).ok()?;
        let amount = read_f64(r).ok()?;
        let op = match read_varint(r).ok()? {
            0 => "add_value",
            1 => "add_multiplied_base",
            2 => "add_multiplied_total",
            _ => return None,
        };
        let slot_id = read_varint(r).ok()?;
        let slot = match slot_id {
            0 => "any",
            1 => "mainhand",
            2 => "offhand",
            3 => "hand",
            4 => "feet",
            5 => "legs",
            6 => "chest",
            7 => "head",
            8 => "armor",
            9 => "body",
            10 => "saddle",
            _ => return None,
        };
        let mut entry = Vec::with_capacity(6);
        entry.push(("type".to_string(), H::Str(attr_name.to_string())));
        entry.push(("id".to_string(), H::Str(mod_id)));
        entry.push(("amount".to_string(), H::Double(amount)));
        entry.push(("operation".to_string(), H::Str(op.to_string())));
        if slot_id != 0 {
            entry.push(("slot".to_string(), H::Str(slot.to_string())));
        }
        if dst >= ProtocolVersion::V1_21_6 {
            match read_varint(r).ok()? {
                0 => {}
                1 => {
                    entry.push((
                        "display".to_string(),
                        H::Map(vec![("type".to_string(), H::Str("hidden".to_string()))]),
                    ));
                }
                2 => {
                    let tag = read_nbt(r).ok()?;
                    entry.push((
                        "display".to_string(),
                        H::Map(vec![
                            ("type".to_string(), H::Str("override".to_string())),
                            ("value".to_string(), tag_to_h(&tag)),
                        ]),
                    ));
                }
                _ => return None,
            }
        }
        mods.push(H::Map(entry));
    }
    Some(H::List(mods))
}

fn custom_model_data_wire_to_h(r: &mut &[u8]) -> Option<H> {
    let nf = read_count(r, 65536).ok()?;
    let mut floats = Vec::with_capacity(nf.min(16));
    for _ in 0..nf {
        floats.push(H::Float(read_f32(r).ok()?));
    }
    let nb = read_count(r, 65536).ok()?;
    let mut flags = Vec::with_capacity(nb.min(16));
    for _ in 0..nb {
        flags.push(H::Bool(read_bool(r).ok()?));
    }
    let ns = read_count(r, 65536).ok()?;
    let mut strings = Vec::with_capacity(ns.min(16));
    for _ in 0..ns {
        strings.push(H::Str(read_str(r).ok()?));
    }
    let nc = read_count(r, 65536).ok()?;
    let mut colors = Vec::with_capacity(nc.min(16));
    for _ in 0..nc {
        colors.push(H::Int(read_i32(r).ok()?));
    }
    let mut entries = Vec::with_capacity(4);
    if !floats.is_empty() {
        entries.push(("floats".to_string(), H::List(floats)));
    }
    if !flags.is_empty() {
        entries.push(("flags".to_string(), H::List(flags)));
    }
    if !strings.is_empty() {
        entries.push(("strings".to_string(), H::List(strings)));
    }
    if !colors.is_empty() {
        entries.push(("colors".to_string(), H::List(colors)));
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

        "potion_duration_scale" => H::Float(read_f32(&mut r).ok()?),

        "custom_model_data" => custom_model_data_wire_to_h(&mut r)?,

        "firework_explosion" => firework_explosion_wire_to_h(&mut r)?,

        "fireworks" => {
            let flight_duration = read_varint(&mut r).ok()?;
            let n = read_count(&mut r, 256).ok()?;
            let mut explosions = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                explosions.push(firework_explosion_wire_to_h(&mut r)?);
            }
            let mut entries = Vec::with_capacity(2);
            if flight_duration != 0 {
                entries.push(("flight_duration".to_string(), H::Byte(flight_duration as i8)));
            }
            if !explosions.is_empty() {
                entries.push(("explosions".to_string(), H::List(explosions)));
            }
            H::Map(entries)
        }

        "lodestone_tracker" => {
            let mut entries = Vec::with_capacity(2);
            if read_bool(&mut r).ok()? {
                let dim = read_str(&mut r).ok()?;
                let packed = read_i64(&mut r).ok()?;
                let x = (packed >> 38) as i32;
                let z = ((packed << 26) >> 38) as i32;
                let y = ((packed << 52) >> 52) as i32;
                entries.push((
                    "target".to_string(),
                    H::Map(vec![
                        ("dimension".to_string(), H::Str(dim)),
                        ("pos".to_string(), H::IntArray(vec![x, y, z])),
                    ]),
                ));
            }
            let tracked = read_bool(&mut r).ok()?;
            if !tracked {
                entries.push(("tracked".to_string(), H::Bool(false)));
            }
            H::Map(entries)
        }

        "suspicious_stew_effects" => {
            let maps = ViaMappings::global();
            let n = read_count(&mut r, 256).ok()?;
            let mut effects = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                let eff = read_varint(&mut r).ok()?;
                let dur = read_varint(&mut r).ok()?;
                let name = maps.registry_name(RegistryKind::MobEffect, dst, eff)?;
                let mut e = Vec::with_capacity(2);
                e.push(("id".to_string(), H::Str(name.to_string())));
                if dur != 160 {
                    e.push(("duration".to_string(), H::Int(dur)));
                }
                effects.push(H::Map(e));
            }
            H::List(effects)
        }

        "writable_book_content" => {
            let n = read_count(&mut r, 256).ok()?;
            let mut pages = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                let raw = read_str(&mut r).ok()?;
                if read_bool(&mut r).ok()? {
                    let filtered = read_str(&mut r).ok()?;
                    pages.push(H::Map(vec![
                        ("raw".to_string(), H::Str(raw)),
                        ("filtered".to_string(), H::Str(filtered)),
                    ]));
                } else {
                    pages.push(H::Str(raw));
                }
            }
            let mut entries = Vec::with_capacity(1);
            if !pages.is_empty() {
                entries.push(("pages".to_string(), H::List(pages)));
            }
            H::Map(entries)
        }

        "written_book_content" => {
            let title_raw = read_str(&mut r).ok()?;
            let title = if read_bool(&mut r).ok()? {
                let title_filtered = read_str(&mut r).ok()?;
                H::Map(vec![
                    ("raw".to_string(), H::Str(title_raw)),
                    ("filtered".to_string(), H::Str(title_filtered)),
                ])
            } else {
                H::Str(title_raw)
            };
            let author = read_str(&mut r).ok()?;
            let generation = read_varint(&mut r).ok()?;
            let n = read_count(&mut r, 256).ok()?;
            let mut pages = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                let raw = read_nbt(&mut r).ok()?;
                if read_bool(&mut r).ok()? {
                    let filtered = read_nbt(&mut r).ok()?;
                    pages.push(H::Map(vec![
                        ("raw".to_string(), tag_to_h(&raw)),
                        ("filtered".to_string(), tag_to_h(&filtered)),
                    ]));
                } else {
                    pages.push(tag_to_h(&raw));
                }
            }
            let resolved = read_bool(&mut r).ok()?;
            let mut entries = Vec::with_capacity(5);
            entries.push(("title".to_string(), title));
            entries.push(("author".to_string(), H::Str(author)));
            if generation != 0 {
                entries.push(("generation".to_string(), H::Int(generation)));
            }
            if !pages.is_empty() {
                entries.push(("pages".to_string(), H::List(pages)));
            }
            if resolved {
                entries.push(("resolved".to_string(), H::Bool(true)));
            }
            H::Map(entries)
        }

        "banner_patterns" => {
            let reg = ViaMappings::global().synced_registry(dst, "minecraft:banner_pattern");
            let n = read_count(&mut r, 256).ok()?;
            let mut layers = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                let h = read_varint(&mut r).ok()?;
                let pattern = if h == 0 {
                    let asset_id = read_str(&mut r).ok()?;
                    let translation_key = read_str(&mut r).ok()?;
                    H::Map(vec![
                        ("asset_id".to_string(), H::Str(asset_id)),
                        ("translation_key".to_string(), H::Str(translation_key)),
                    ])
                } else if h > 0 {
                    let (pname, _) = reg?.entries.get((h - 1) as usize)?;
                    H::Str(pname.clone())
                } else {
                    return None;
                };
                let color = dye_color_name(read_varint(&mut r).ok()?)?;
                layers.push(H::Map(vec![
                    ("pattern".to_string(), pattern),
                    ("color".to_string(), H::Str(color.to_string())),
                ]));
            }
            H::List(layers)
        }

        "trim" => {
            let maps = ViaMappings::global();
            let mat_h = read_varint(&mut r).ok()?;
            if mat_h <= 0 {
                return None;
            }
            let pat_h = read_varint(&mut r).ok()?;
            if pat_h <= 0 {
                return None;
            }
            let mat_reg = maps.synced_registry(dst, "minecraft:trim_material")?;
            let pat_reg = maps.synced_registry(dst, "minecraft:trim_pattern")?;
            let (mat_name, _) = mat_reg.entries.get((mat_h - 1) as usize)?;
            let (pat_name, _) = pat_reg.entries.get((pat_h - 1) as usize)?;
            H::Map(vec![
                ("material".to_string(), H::Str(mat_name.clone())),
                ("pattern".to_string(), H::Str(pat_name.clone())),
            ])
        }

        "jukebox_playable" => {
            let maps = ViaMappings::global();
            let song_name = if dst < ProtocolVersion::V26_1 {
                if read_bool(&mut r).ok()? {
                    let h = read_varint(&mut r).ok()?;
                    if h <= 0 {
                        return None;
                    }
                    let reg = maps.synced_registry(dst, "minecraft:jukebox_song")?;
                    reg.entries.get((h - 1) as usize)?.0.clone()
                } else {
                    read_str(&mut r).ok()?
                }
            } else {
                let h = read_varint(&mut r).ok()?;
                if h <= 0 {
                    return None;
                }
                let reg = maps.synced_registry(dst, "minecraft:jukebox_song")?;
                reg.entries.get((h - 1) as usize)?.0.clone()
            };
            H::Str(song_name)
        }

        "attribute_modifiers" => attribute_modifiers_wire_to_h(&mut r, dst)?,

        "profile" => profile_wire_to_h(&mut r, dst)?,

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

    #[test]
    fn extended_components_hash_to_exact_persistent_codec_trees() {
        let maps = ViaMappings::global();
        let dst = ProtocolVersion::V26_4;

        // 1. potion_duration_scale
        let mut w = Vec::new();
        0.5f32.encode(&mut w);
        assert_eq!(
            hash_wire_component("potion_duration_scale", &w, dst),
            Some(hash_value(&H::Float(0.5)))
        );

        // 2. custom_model_data (with empty flags omitted)
        w.clear();
        write_varint(&mut w, 1);
        42.0f32.encode(&mut w);
        write_varint(&mut w, 0);
        write_varint(&mut w, 1);
        write_str(&mut w, "blade");
        write_varint(&mut w, 1);
        0xFF00AAi32.encode(&mut w);
        assert_eq!(
            hash_wire_component("custom_model_data", &w, dst),
            Some(hash_value(&H::Map(vec![
                ("floats".to_string(), H::List(vec![H::Float(42.0)])),
                ("strings".to_string(), H::List(vec![H::Str("blade".to_string())])),
                ("colors".to_string(), H::List(vec![H::Int(0xFF00AA)])),
            ])))
        );

        // 3. fireworks + firework_explosion
        w.clear();
        write_varint(&mut w, 2); // flight_duration
        write_varint(&mut w, 1); // 1 explosion
        write_varint(&mut w, 2); // star
        write_varint(&mut w, 1);
        0x00FF_0000i32.encode(&mut w);
        write_varint(&mut w, 0); // no fade_colors
        write_bool(&mut w, true); // has_trail
        write_bool(&mut w, false); // has_twinkle (default omitted)
        assert_eq!(
            hash_wire_component("fireworks", &w, dst),
            Some(hash_value(&H::Map(vec![
                ("flight_duration".to_string(), H::Byte(2)),
                (
                    "explosions".to_string(),
                    H::List(vec![H::Map(vec![
                        ("shape".to_string(), H::Str("star".to_string())),
                        ("colors".to_string(), H::IntArray(vec![0x00FF_0000])),
                        ("has_trail".to_string(), H::Bool(true)),
                    ])])
                ),
            ])))
        );

        // 4. lodestone_tracker
        w.clear();
        write_bool(&mut w, true);
        write_str(&mut w, "minecraft:overworld");
        let packed = ((10i64 & 0x3FF_FFFF) << 38)
            | ((-20i64 & 0x3FF_FFFF) << 12)
            | (64i64 & 0xFFF);
        packed.encode(&mut w);
        write_bool(&mut w, false); // tracked = false
        assert_eq!(
            hash_wire_component("lodestone_tracker", &w, dst),
            Some(hash_value(&H::Map(vec![
                (
                    "target".to_string(),
                    H::Map(vec![
                        ("dimension".to_string(), H::Str("minecraft:overworld".to_string())),
                        ("pos".to_string(), H::IntArray(vec![10, 64, -20])),
                    ])
                ),
                ("tracked".to_string(), H::Bool(false)),
            ])))
        );

        // 5. suspicious_stew_effects (default 160 omitted)
        let speed = maps
            .registry_id_by_name(RegistryKind::MobEffect, dst, "minecraft:speed")
            .expect("speed effect");
        w.clear();
        write_varint(&mut w, 2);
        write_varint(&mut w, speed);
        write_varint(&mut w, 160);
        write_varint(&mut w, speed);
        write_varint(&mut w, 240);
        assert_eq!(
            hash_wire_component("suspicious_stew_effects", &w, dst),
            Some(hash_value(&H::List(vec![
                H::Map(vec![("id".to_string(), H::Str("minecraft:speed".to_string()))]),
                H::Map(vec![
                    ("id".to_string(), H::Str("minecraft:speed".to_string())),
                    ("duration".to_string(), H::Int(240)),
                ]),
            ])))
        );

        // 6. writable_book_content & written_book_content
        w.clear();
        write_varint(&mut w, 1);
        write_str(&mut w, "Hello");
        write_bool(&mut w, false);
        assert_eq!(
            hash_wire_component("writable_book_content", &w, dst),
            Some(hash_value(&H::Map(vec![(
                "pages".to_string(),
                H::List(vec![H::Str("Hello".to_string())])
            )])))
        );

        w.clear();
        write_str(&mut w, "Chronicle");
        write_bool(&mut w, false);
        write_str(&mut w, "Steve");
        write_varint(&mut w, 1); // generation
        write_varint(&mut w, 1); // 1 page
        write_nbt(&mut w, &Tag::String("Page 1".to_string()));
        write_bool(&mut w, false);
        write_bool(&mut w, true); // resolved
        assert_eq!(
            hash_wire_component("written_book_content", &w, dst),
            Some(hash_value(&H::Map(vec![
                ("title".to_string(), H::Str("Chronicle".to_string())),
                ("author".to_string(), H::Str("Steve".to_string())),
                ("generation".to_string(), H::Int(1)),
                ("pages".to_string(), H::List(vec![H::Str("Page 1".to_string())])),
                ("resolved".to_string(), H::Bool(true)),
            ])))
        );

        // 7. attribute_modifiers (with 1.21.6+ hidden display)
        let attr_id = maps
            .registry_id_by_name(RegistryKind::Attribute, dst, "minecraft:attack_damage")
            .expect("attack_damage");
        w.clear();
        write_varint(&mut w, 1);
        write_varint(&mut w, attr_id);
        write_str(&mut w, "minecraft:base_attack_damage");
        7.0f64.encode(&mut w);
        write_varint(&mut w, 0); // add_value
        write_varint(&mut w, 1); // mainhand
        write_varint(&mut w, 1); // hidden display
        assert_eq!(
            hash_wire_component("attribute_modifiers", &w, dst),
            Some(hash_value(&H::List(vec![H::Map(vec![
                ("type".to_string(), H::Str("minecraft:attack_damage".to_string())),
                ("id".to_string(), H::Str("minecraft:base_attack_damage".to_string())),
                ("amount".to_string(), H::Double(7.0)),
                ("operation".to_string(), H::Str("add_value".to_string())),
                ("slot".to_string(), H::Str("mainhand".to_string())),
                (
                    "display".to_string(),
                    H::Map(vec![("type".to_string(), H::Str("hidden".to_string()))])
                ),
            ])])))
        );

        // 8. profile (26.4 static kind=1 with UUID, name, property, slim model)
        let u = uuid::Uuid::from_u128(0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10);
        w.clear();
        write_varint(&mut w, 1); // static
        u.encode(&mut w);
        write_str(&mut w, "Alex");
        write_varint(&mut w, 1);
        write_str(&mut w, "textures");
        write_str(&mut w, "e30=");
        write_bool(&mut w, false);
        write_bool(&mut w, false); // body
        write_bool(&mut w, false); // cape
        write_bool(&mut w, false); // elytra
        write_bool(&mut w, true);
        write_varint(&mut w, 1); // slim
        assert_eq!(
            hash_wire_component("profile", &w, dst),
            Some(hash_value(&H::Map(vec![
                ("name".to_string(), H::Str("Alex".to_string())),
                ("id".to_string(), uuid_to_h_int_array(u)),
                (
                    "properties".to_string(),
                    H::List(vec![H::Map(vec![
                        ("name".to_string(), H::Str("textures".to_string())),
                        ("value".to_string(), H::Str("e30=".to_string())),
                    ])])
                ),
                ("model".to_string(), H::Str("slim".to_string())),
            ])))
        );

        // 9. banner_patterns (registered holder + dye color)
        let bp_reg = maps
            .synced_registry(dst, "minecraft:banner_pattern")
            .expect("banner_pattern registry");
        let first_bp = bp_reg.entries[0].0.clone();
        w.clear();
        write_varint(&mut w, 1);
        write_varint(&mut w, 1); // holder id 0 + 1
        write_varint(&mut w, 14); // red
        assert_eq!(
            hash_wire_component("banner_patterns", &w, dst),
            Some(hash_value(&H::List(vec![H::Map(vec![
                ("pattern".to_string(), H::Str(first_bp)),
                ("color".to_string(), H::Str("red".to_string())),
            ])])))
        );

        // 10. trim (registered material & pattern)
        let tm_reg = maps
            .synced_registry(dst, "minecraft:trim_material")
            .expect("trim_material registry");
        let tp_reg = maps
            .synced_registry(dst, "minecraft:trim_pattern")
            .expect("trim_pattern registry");
        w.clear();
        write_varint(&mut w, 1);
        write_varint(&mut w, 1);
        assert_eq!(
            hash_wire_component("trim", &w, dst),
            Some(hash_value(&H::Map(vec![
                ("material".to_string(), H::Str(tm_reg.entries[0].0.clone())),
                ("pattern".to_string(), H::Str(tp_reg.entries[0].0.clone())),
            ])))
        );

        // 11. jukebox_playable (26.4 holder vs 1.21.5 EitherHolder)
        let jb_reg = maps
            .synced_registry(dst, "minecraft:jukebox_song")
            .expect("jukebox_song registry");
        w.clear();
        write_varint(&mut w, 1);
        assert_eq!(
            hash_wire_component("jukebox_playable", &w, dst),
            Some(hash_value(&H::Str(jb_reg.entries[0].0.clone())))
        );
        w.clear();
        write_bool(&mut w, false);
        write_str(&mut w, "minecraft:cat");
        assert_eq!(
            hash_wire_component("jukebox_playable", &w, ProtocolVersion::V1_21_5),
            Some(hash_value(&H::Str("minecraft:cat".to_string())))
        );
    }
}
