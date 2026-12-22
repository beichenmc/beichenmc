//! Bidirectional Legacy Item NBT (`1.20.1..=1.20.4` / `763..=765`) <-> Data Component Patch
//! (`1.20.5..=26.3` / `766..=777`) item stack translator.
//!
//! Legacy `Slot` wire layout (`763..=765`):
//! - `present: bool`
//! - if `present`:
//!   - `item_id: VarInt`
//!   - `count: i8`
//!   - `nbt: Tag` (named empty-root NBT in `763`, anonymous network NBT in `764..=765`; `0x00` = no tag)

use mc_nbt::{Compound, List, Tag};
use mc_protocol::{DecodeError, Encode};
use uuid::Uuid;

use crate::config_phase::ConfigState;
use crate::generated::{ProtocolVersion, RegistryKind};
use crate::items::{
    translate_single_component_pub, validate_untrusted_item_id_pub, SlotForm, MAX_ITEM_DEPTH,
};
use crate::mappings::ViaMappings;
use crate::text::{normalize_text_tag_for, text_nbt_to_json};
use crate::wire::*;

const MAX_UNTRUSTED_COMPONENT_BYTES: i32 = 262_144;

const LEGACY_MAP_DECORATIONS: [&str; 27] = [
    "minecraft:player",
    "minecraft:frame",
    "minecraft:red_marker",
    "minecraft:blue_marker",
    "minecraft:target_x",
    "minecraft:target_point",
    "minecraft:player_off_map",
    "minecraft:player_off_limits",
    "minecraft:mansion",
    "minecraft:monument",
    "minecraft:banner_white",
    "minecraft:banner_orange",
    "minecraft:banner_magenta",
    "minecraft:banner_light_blue",
    "minecraft:banner_yellow",
    "minecraft:banner_lime",
    "minecraft:banner_pink",
    "minecraft:banner_gray",
    "minecraft:banner_light_gray",
    "minecraft:banner_cyan",
    "minecraft:banner_purple",
    "minecraft:banner_blue",
    "minecraft:banner_brown",
    "minecraft:banner_green",
    "minecraft:banner_red",
    "minecraft:banner_black",
    "minecraft:red_x",
];

fn map_decoration_name_to_legacy_byte(name: &str) -> i8 {
    let normalized = if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    };
    LEGACY_MAP_DECORATIONS
        .iter()
        .position(|&s| s == normalized)
        .map(|i| i as i8)
        .unwrap_or(26) // `minecraft:red_x` fallback for newer explorer icons
}

fn legacy_byte_to_map_decoration_name(id: i8) -> &'static str {
    LEGACY_MAP_DECORATIONS
        .get(id as usize)
        .copied()
        .unwrap_or("minecraft:red_x")
}

/// Translate a legacy `763..=765` Slot to another legacy `763..=765` Slot.
pub fn translate_legacy_to_legacy(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    untrusted: bool,
) -> WireResult<()> {
    let present = read_bool(r)?;
    write_bool(out, present);
    if !present {
        return Ok(());
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    if untrusted {
        validate_untrusted_item_id_pub(maps, src, src_item)?;
    }
    let count = read_i8(r)?;
    if untrusted && !(1..=64).contains(&count) {
        return Err(DecodeError::InvalidLength {
            len: count as i32,
            max: 64,
        });
    }
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .filter(|&id| !untrusted || id > 0)
        .unwrap_or(1);
    write_varint(out, dst_item);
    count.encode(out);
    copy_nbt_ver(r, out, src, dst)
}

/// Convert a `766..=777` Data-Component `Slot` or `ItemStackTemplate` into a `763..=765` Legacy NBT `Slot`.
#[allow(clippy::too_many_arguments)]
pub fn translate_components_to_legacy(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_form: SlotForm,
    src_delimited: bool,
    untrusted: bool,
    depth: usize,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    if depth >= MAX_ITEM_DEPTH {
        return Err(DecodeError::Other(format!(
            "beichen-via: item nesting depth exceeds {MAX_ITEM_DEPTH}"
        )));
    }
    let maps = ViaMappings::global();
    let (count, src_item) = match src_form {
        SlotForm::Slot => {
            let count = read_varint(r)?;
            if count == 0 {
                write_bool(out, false);
                return Ok(());
            }
            if count < 0 || (untrusted && count > 99) {
                if untrusted {
                    return Err(DecodeError::InvalidLength { len: count, max: 99 });
                }
                write_bool(out, false);
                return Ok(());
            }
            let item = read_varint(r)?;
            (count, item)
        }
        SlotForm::ItemStackTemplate => {
            let item = read_varint(r)?;
            let count = read_varint(r)?;
            if untrusted && !(1..=99).contains(&count) {
                return Err(DecodeError::InvalidLength { len: count, max: 99 });
            }
            (count.max(1), item)
        }
    };

    if untrusted {
        validate_untrusted_item_id_pub(maps, src, src_item)?;
    }

    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .filter(|&id| !untrusted || id > 0)
        .unwrap_or(1);

    let nbt = read_patch_into_legacy_nbt(r, src, dst, src_delimited, untrusted, depth + 1, cfg)?;

    write_bool(out, true);
    write_varint(out, dst_item);
    (count.clamp(1, 127) as i8).encode(out);
    if nbt.is_empty() {
        out.push(0x00); // Tag::End (no NBT)
    } else {
        try_write_nbt_ver(out, &Tag::Compound(nbt), dst)?;
    }
    Ok(())
}

/// Convert a `766..=777` `ExactComponentMatcher` (`ItemCost`: `item_id, count, matcher`) into a `763..=765` Legacy NBT `Slot`.
pub fn translate_item_cost_to_legacy(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    let count = read_varint(r)?;
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1);
    let nbt = read_exact_matcher_into_legacy_nbt(r, src, dst, 1, cfg)?;
    write_bool(out, true);
    write_varint(out, dst_item);
    (count.clamp(1, 127) as i8).encode(out);
    if nbt.is_empty() {
        out.push(0x00);
    } else {
        try_write_nbt_ver(out, &Tag::Compound(nbt), dst)?;
    }
    Ok(())
}

/// Convert a `763..=765` Legacy NBT `Slot` into a `766..=777` Data-Component `Slot` or `ItemStackTemplate`.
#[allow(clippy::too_many_arguments)]
pub fn translate_legacy_to_components(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    dst_form: SlotForm,
    dst_delimited: bool,
    untrusted: bool,
    depth: usize,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    if depth >= MAX_ITEM_DEPTH {
        return Err(DecodeError::Other(format!(
            "beichen-via: item nesting depth exceeds {MAX_ITEM_DEPTH}"
        )));
    }
    let present = read_bool(r)?;
    if !present {
        match dst_form {
            SlotForm::Slot => {
                write_varint(out, 0);
            }
            SlotForm::ItemStackTemplate => {
                // Non-empty template fallback (stone x1)
                write_varint(out, 1);
                write_varint(out, 1);
                write_varint(out, 0);
                write_varint(out, 0);
            }
        }
        return Ok(());
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    if untrusted {
        validate_untrusted_item_id_pub(maps, src, src_item)?;
    }
    let count = read_i8(r)? as i32;
    if untrusted && !(1..=99).contains(&count) {
        return Err(DecodeError::InvalidLength { len: count, max: 99 });
    }
    let nbt_tag = read_nbt_ver(r, src)?;

    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .filter(|&id| !untrusted || id > 0)
        .unwrap_or(1)
        .max(1);

    match dst_form {
        SlotForm::Slot => {
            write_varint(out, count.max(1));
            write_varint(out, dst_item);
        }
        SlotForm::ItemStackTemplate => {
            write_varint(out, dst_item);
            write_varint(out, count.max(1));
        }
    }

    let comp = match nbt_tag {
        Tag::Compound(c) => Some(c),
        _ => None,
    };
    write_legacy_nbt_as_component_patch(
        comp.as_ref(),
        out,
        src,
        dst,
        dst_delimited,
        false,
        depth + 1,
        cfg,
    )
}

/// Convert a `763..=765` Legacy NBT `Slot` into a `766..=777` `Option<ItemCost>` (`write_opt_bool` controls
/// whether a leading presence bool is emitted for `inputItem2`).
pub fn translate_legacy_to_item_cost(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    write_opt_bool: bool,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    let present = read_bool(r)?;
    if !present {
        if write_opt_bool {
            write_bool(out, false);
        } else {
            // Required inputItem1 fallback: stone x1, 0 components
            write_varint(out, 1);
            write_varint(out, 1);
            write_varint(out, 0);
        }
        return Ok(());
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    let count = (read_i8(r)? as i32).max(1);
    let nbt_tag = read_nbt_ver(r, src)?;
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1)
        .max(1);
    if write_opt_bool {
        write_bool(out, true);
    }
    write_varint(out, dst_item);
    write_varint(out, count);
    let comp = match nbt_tag {
        Tag::Compound(c) => Some(c),
        _ => None,
    };
    write_legacy_nbt_as_component_patch(comp.as_ref(), out, src, dst, false, true, 1, cfg)
}

/// Convert a `763..=765` Legacy NBT `Slot` into a `1.21.5+` `Option<HashedSlot>` (`ContainerClick`).
pub fn translate_legacy_to_hashed(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let present = read_bool(r)?;
    if !present {
        write_bool(out, false);
        return Ok(());
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    let count = (read_i8(r)? as i32).max(1);
    let nbt = read_nbt_ver(r, src)?;
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1);
    let comps = match nbt {
        Tag::Compound(c) if !c.is_empty() => {
            legacy_nbt_to_component_entries(&c, src, dst, 1, None)?
        }
        _ => Vec::new(),
    };
    write_bool(out, true);
    write_varint(out, dst_item);
    write_varint(out, count);
    write_varint(out, comps.len() as i32);
    for (dcid, bytes) in comps {
        let dst_name = maps
            .registry_name(RegistryKind::DataComponentType, dst, dcid)
            .unwrap_or("");
        let dst_short = dst_name.strip_prefix("minecraft:").unwrap_or(dst_name);
        let hash = crate::hashops::hash_wire_component(dst_short, &bytes, dst).unwrap_or(0);
        write_varint(out, dcid);
        hash.encode(out);
    }
    write_varint(out, 0); // removed ids
    Ok(())
}

/// Convert a `1.21.5+` `Option<HashedSlot>` into a `763..=765` Legacy NBT `Slot`.
pub fn translate_hashed_to_legacy(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let present = read_bool(r)?;
    if !present {
        write_bool(out, false);
        return Ok(());
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    let count = read_varint(r)?;
    let added_len = read_count(r, 512)?;
    for _ in 0..added_len {
        let _cid = read_varint(r)?;
        let _hash = read_i32(r)?;
    }
    let rem_len = read_count(r, 512)?;
    for _ in 0..rem_len {
        let _cid = read_varint(r)?;
    }
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1);
    write_bool(out, true);
    write_varint(out, dst_item);
    (count.clamp(1, 127) as i8).encode(out);
    out.push(0x00); // empty NBT
    Ok(())
}

// ---------------------------------------------------------------------------
// DataComponentPatch (766..=777) -> Legacy NBT Compound (763..=765)
// ---------------------------------------------------------------------------

fn read_patch_into_legacy_nbt(
    r: &mut &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_delimited: bool,
    untrusted: bool,
    depth: usize,
    cfg: Option<&ConfigState>,
) -> WireResult<Compound> {
    let added_count = read_count(r, 512)?;
    let removed_count = read_count(r, 512)?;
    let mut nbt = Compound::new();
    let mut hide_flags: i32 = 0;

    for _ in 0..added_count {
        let cid = read_varint(r)?;
        read_one_component_into_nbt(
            cid,
            r,
            src,
            dst,
            src_delimited,
            untrusted,
            depth,
            cfg,
            &mut nbt,
            &mut hide_flags,
        )?;
    }
    for _ in 0..removed_count {
        let cid = read_varint(r)?;
        if untrusted
            && ViaMappings::global()
                .registry_name(RegistryKind::DataComponentType, src, cid)
                .is_none()
        {
            return Err(DecodeError::UnknownComponent(cid));
        }
    }

    if hide_flags != 0 {
        nbt.put_int("HideFlags", hide_flags);
    }
    Ok(nbt)
}

fn read_exact_matcher_into_legacy_nbt(
    r: &mut &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
    cfg: Option<&ConfigState>,
) -> WireResult<Compound> {
    let count = read_count(r, 512)?;
    let mut nbt = Compound::new();
    let mut hide_flags: i32 = 0;
    for _ in 0..count {
        let cid = read_varint(r)?;
        read_one_component_into_nbt(
            cid,
            r,
            src,
            dst,
            false,
            false,
            depth,
            cfg,
            &mut nbt,
            &mut hide_flags,
        )?;
    }
    if hide_flags != 0 {
        nbt.put_int("HideFlags", hide_flags);
    }
    Ok(nbt)
}

#[allow(clippy::too_many_arguments)]
fn read_one_component_into_nbt(
    cid: i32,
    r: &mut &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_delimited: bool,
    untrusted: bool,
    depth: usize,
    cfg: Option<&ConfigState>,
    nbt: &mut Compound,
    hide_flags: &mut i32,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let cname_opt = maps.registry_name(RegistryKind::DataComponentType, src, cid);
    if untrusted && cname_opt.is_none() {
        return Err(DecodeError::UnknownComponent(cid));
    }
    let cname = cname_opt.unwrap_or("");
    let short = cname.strip_prefix("minecraft:").unwrap_or(cname);

    let mut slice_storage: &[u8];
    let cur: &mut &[u8] = if src_delimited {
        let comp_len = read_varint(r)?;
        if comp_len < 0 || comp_len > MAX_UNTRUSTED_COMPONENT_BYTES {
            return Err(DecodeError::InvalidLength {
                len: comp_len,
                max: MAX_UNTRUSTED_COMPONENT_BYTES,
            });
        }
        slice_storage = read_bytes(r, comp_len as usize)?;
        &mut slice_storage
    } else {
        r
    };

    match short {
        "custom_name" => {
            let mut tag = read_nbt(cur)?;
            normalize_text_tag_for(&mut tag, dst);
            let json = serde_json::to_string(&text_nbt_to_json(&tag, 0))
                .unwrap_or_else(|_| "\"\"".to_owned());
            get_or_insert_compound(nbt, "display").put_str("Name", json);
        }
        "item_name" => {
            let mut tag = read_nbt(cur)?;
            normalize_text_tag_for(&mut tag, dst);
            let display = get_or_insert_compound(nbt, "display");
            if !display.contains_key("Name") {
                let mut val = text_nbt_to_json(&tag, 0);
                if let serde_json::Value::String(s) = val {
                    val = serde_json::json!({ "text": s, "italic": false });
                } else if let serde_json::Value::Object(ref mut m) = val {
                    m.entry("italic".to_owned())
                        .or_insert(serde_json::Value::Bool(false));
                }
                let json = serde_json::to_string(&val).unwrap_or_else(|_| "\"\"".to_owned());
                display.put_str("Name", json);
            }
        }
        "lore" => {
            let n = read_count(cur, 256)?;
            let mut lore = Vec::with_capacity(bounded_cap(n, cur.len(), 2));
            for _ in 0..n {
                let mut tag = read_nbt(cur)?;
                normalize_text_tag_for(&mut tag, dst);
                let json = serde_json::to_string(&text_nbt_to_json(&tag, 0))
                    .unwrap_or_else(|_| "\"\"".to_owned());
                lore.push(Tag::String(json));
            }
            get_or_insert_compound(nbt, "display").insert("Lore", Tag::List(List(lore)));
        }
        "damage" => {
            let d = read_varint(cur)?;
            if d != 0 {
                nbt.put_int("Damage", d);
            }
        }
        "unbreakable" => {
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(cur)?
            } else {
                true
            };
            nbt.put_byte("Unbreakable", 1);
            if !show {
                *hide_flags |= 4;
            }
        }
        "repair_cost" => {
            let rc = read_varint(cur)?;
            if rc != 0 {
                nbt.put_int("RepairCost", rc);
            }
        }
        "custom_model_data" => {
            let val = if src <= ProtocolVersion::V1_21_2 {
                read_varint(cur)?
            } else {
                // 1.21.4+: floats, flags, strings, colors
                let nf = read_count(cur, 65536)?;
                let mut first = 0i32;
                for i in 0..nf {
                    let f = read_f32(cur)?;
                    if i == 0 {
                        first = f as i32;
                    }
                }
                let nb = read_count(cur, 65536)?;
                let _ = read_bytes(cur, nb)?;
                let ns = read_count(cur, 65536)?;
                for _ in 0..ns {
                    let _ = read_str(cur)?;
                }
                let nc = read_count(cur, 65536)?;
                let cbytes = nc
                    .checked_mul(4)
                    .ok_or(DecodeError::InvalidLength { len: nc as i32, max: 65536 })?;
                let _ = read_bytes(cur, cbytes)?;
                first
            };
            if val != 0 {
                nbt.put_int("CustomModelData", val);
            }
        }
        "dyed_color" => {
            let rgb = read_i32(cur)?;
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(cur)?
            } else {
                true
            };
            get_or_insert_compound(nbt, "display").put_int("color", rgb & 0x00FF_FFFF);
            if !show {
                *hide_flags |= 64;
            }
        }
        "map_id" => {
            nbt.put_int("map", read_varint(cur)?);
        }
        "map_color" => {
            let rgb = read_i32(cur)?;
            get_or_insert_compound(nbt, "display").put_int("MapColor", rgb & 0x00FF_FFFF);
        }
        "map_decorations" => {
            if let Tag::Compound(decos) = read_nbt(cur)? {
                let mut list = Vec::with_capacity(decos.len());
                for (id, entry) in decos.iter() {
                    if let Tag::Compound(ec) = entry {
                        let ty_name = ec.get_str("type").unwrap_or("minecraft:red_x");
                        let x = ec.get_double("x").unwrap_or(0.0);
                        let z = ec.get_double("z").unwrap_or(0.0);
                        let rot = ec
                            .get_float("rotation")
                            .map(f64::from)
                            .or_else(|| ec.get_double("rotation"))
                            .unwrap_or(0.0);
                        let mut leg = Compound::new();
                        leg.put_str("id", id);
                        leg.put_byte("type", map_decoration_name_to_legacy_byte(ty_name));
                        leg.put_double("x", x);
                        leg.put_double("z", z);
                        leg.put_double("rot", rot);
                        list.push(Tag::Compound(leg));
                    }
                }
                if !list.is_empty() {
                    nbt.insert("Decorations", Tag::List(List(list)));
                }
            }
        }
        "enchantments" | "stored_enchantments" => {
            let n = read_count(cur, 256)?;
            let mut list = Vec::with_capacity(bounded_cap(n, cur.len(), 2));
            for _ in 0..n {
                let eid = read_varint(cur)?;
                let lvl = read_varint(cur)?;
                if let Some(ename) = resolve_enchantment_name(maps, src, eid, cfg) {
                    let mut ec = Compound::new();
                    ec.put_str("id", ename);
                    ec.put_short("lvl", lvl.clamp(i16::MIN as i32, i16::MAX as i32) as i16);
                    list.push(Tag::Compound(ec));
                }
            }
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(cur)?
            } else {
                true
            };
            if !list.is_empty() {
                let key = if short == "stored_enchantments" {
                    "StoredEnchantments"
                } else {
                    "Enchantments"
                };
                nbt.insert(key, Tag::List(List(list)));
            }
            if !show {
                *hide_flags |= if short == "stored_enchantments" { 32 } else { 1 };
            }
        }
        "potion_contents" => {
            if read_bool(cur)? {
                let pid = read_varint(cur)?;
                if let Some(pname) = maps.registry_name(RegistryKind::Potion, src, pid) {
                    nbt.put_str("Potion", pname);
                }
            }
            if read_bool(cur)? {
                nbt.put_int("CustomPotionColor", read_i32(cur)?);
            }
            let ne = read_count(cur, 1024)?;
            let mut effects = Vec::with_capacity(bounded_cap(ne, cur.len(), 6));
            for _ in 0..ne {
                let eff_id = read_varint(cur)?;
                let (amp, dur, amb, show_p, show_i) = read_potion_detail_fields(cur, depth)?;
                let eff_name = maps.registry_name(RegistryKind::MobEffect, src, eff_id);
                let dst_eff_id = maps.map_registry(RegistryKind::MobEffect, src, dst, eff_id);
                if dst >= ProtocolVersion::V1_20_2 {
                    if let Some(en) = eff_name {
                        let mut ec = Compound::new();
                        ec.put_str("id", en);
                        ec.put_byte("amplifier", amp.clamp(0, 127) as i8);
                        ec.put_int("duration", dur);
                        ec.put_byte("ambient", i8::from(amb));
                        ec.put_byte("show_particles", i8::from(show_p));
                        ec.put_byte("show_icon", i8::from(show_i));
                        effects.push(Tag::Compound(ec));
                    }
                } else if let Some(deid) = dst_eff_id {
                    // 1.20.1 uses 1-based numeric MobEffect IDs (`Id: Byte`, `Amplifier: Byte`, `Duration: Int`, ...)
                    let mut ec = Compound::new();
                    ec.put_byte("Id", ((deid + 1).clamp(1, 127)) as i8);
                    ec.put_byte("Amplifier", amp.clamp(0, 127) as i8);
                    ec.put_int("Duration", dur);
                    ec.put_byte("Ambient", i8::from(amb));
                    ec.put_byte("ShowParticles", i8::from(show_p));
                    ec.put_byte("ShowIcon", i8::from(show_i));
                    effects.push(Tag::Compound(ec));
                }
            }
            if src >= ProtocolVersion::V1_21_2 && read_bool(cur)? {
                let _custom_name = read_str(cur)?;
            }
            if !effects.is_empty() {
                let key = if dst >= ProtocolVersion::V1_20_2 {
                    "custom_potion_effects"
                } else {
                    "CustomPotionEffects"
                };
                nbt.insert(key, Tag::List(List(effects)));
            }
        }
        "profile" => {
            let (name, uuid, props) = read_profile_any(cur, src)?;
            let mut skull = Compound::new();
            if let Some(nm) = name {
                skull.put_str("Name", nm);
            }
            if let Some(u) = uuid {
                let bytes = u.as_bytes();
                let ints = vec![
                    i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                    i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
                    i32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
                    i32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
                ];
                skull.insert("Id", Tag::IntArray(ints));
            }
            if !props.is_empty() {
                let mut pmap = Compound::new();
                let mut textures = Vec::new();
                for (k, v, sig) in props {
                    if k == "textures" {
                        let mut tc = Compound::new();
                        tc.put_str("Value", v);
                        if let Some(s) = sig {
                            tc.put_str("Signature", s);
                        }
                        textures.push(Tag::Compound(tc));
                    }
                }
                if !textures.is_empty() {
                    pmap.insert("textures", Tag::List(List(textures)));
                    skull.insert("Properties", Tag::Compound(pmap));
                }
            }
            if !skull.is_empty() {
                nbt.insert("SkullOwner", Tag::Compound(skull));
            }
        }
        "firework_explosion" => {
            let exp = read_firework_explosion_nbt(cur)?;
            nbt.insert("Explosion", Tag::Compound(exp));
        }
        "fireworks" => {
            let flight = read_varint(cur)?;
            let n = read_count(cur, 256)?;
            let mut exps = Vec::with_capacity(bounded_cap(n, cur.len(), 4));
            for _ in 0..n {
                exps.push(Tag::Compound(read_firework_explosion_nbt(cur)?));
            }
            let mut fw = Compound::new();
            fw.put_byte("Flight", flight.clamp(i8::MIN as i32, i8::MAX as i32) as i8);
            if !exps.is_empty() {
                fw.insert("Explosions", Tag::List(List(exps)));
            }
            nbt.insert("Fireworks", Tag::Compound(fw));
        }
        "writable_book_content" => {
            let n = read_count(cur, 256)?;
            let mut pages = Vec::with_capacity(bounded_cap(n, cur.len(), 2));
            for _ in 0..n {
                let raw = read_str(cur)?;
                if read_bool(cur)? {
                    let _filtered = read_str(cur)?;
                }
                pages.push(Tag::String(raw));
            }
            nbt.insert("pages", Tag::List(List(pages)));
        }
        "written_book_content" => {
            let title = read_str(cur)?;
            if read_bool(cur)? {
                let _filt = read_str(cur)?;
            }
            let author = read_str(cur)?;
            let generation = read_varint(cur)?;
            let n = read_count(cur, 256)?;
            let mut pages = Vec::with_capacity(bounded_cap(n, cur.len(), 2));
            for _ in 0..n {
                let mut page = read_nbt(cur)?;
                normalize_text_tag_for(&mut page, dst);
                if read_bool(cur)? {
                    let _filt = read_nbt(cur)?;
                }
                let json = serde_json::to_string(&text_nbt_to_json(&page, 0))
                    .unwrap_or_else(|_| "\"\"".to_owned());
                pages.push(Tag::String(json));
            }
            let resolved = read_bool(cur)?;
            nbt.put_str("title", title);
            nbt.put_str("author", author);
            nbt.put_int("generation", generation);
            nbt.put_byte("resolved", i8::from(resolved));
            nbt.insert("pages", Tag::List(List(pages)));
        }
        "block_state" => {
            let n = read_count(cur, 1024)?;
            let mut bs = Compound::new();
            for _ in 0..n {
                let k = read_str(cur)?;
                let v = read_str(cur)?;
                bs.put_str(k, v);
            }
            if !bs.is_empty() {
                nbt.insert("BlockStateTag", Tag::Compound(bs));
            }
        }
        "custom_data" => {
            if let Tag::Compound(c) = read_nbt(cur)? {
                for (k, v) in c {
                    if !nbt.contains_key(&k) {
                        nbt.insert(k, v);
                    }
                }
            }
        }
        "hide_tooltip" => {
            *hide_flags |= 0xFF;
        }
        "hide_additional_tooltip" => {
            *hide_flags |= 32;
        }
        "tooltip_display" => {
            if src >= ProtocolVersion::V26_4 {
                let _split_lines = read_bool(cur)?;
            }
            let hide = read_bool(cur)?;
            let n = read_count(cur, 512)?;
            for _ in 0..n {
                let hcid = read_varint(cur)?;
                if let Some(hname) = maps.registry_name(RegistryKind::DataComponentType, src, hcid) {
                    let hshort = hname.strip_prefix("minecraft:").unwrap_or(hname);
                    match hshort {
                        "enchantments" => *hide_flags |= 1,
                        "attribute_modifiers" => *hide_flags |= 2,
                        "unbreakable" => *hide_flags |= 4,
                        "can_break" => *hide_flags |= 8,
                        "can_place_on" => *hide_flags |= 16,
                        "dyed_color" => *hide_flags |= 64,
                        "trim" => *hide_flags |= 128,
                        "potion_contents"
                        | "stored_enchantments"
                        | "banner_patterns"
                        | "fireworks"
                        | "firework_explosion"
                        | "written_book_content"
                        | "bundle_contents"
                        | "ominous_bottle_amplifier"
                        | "jukebox_playable"
                        | "instrument" => *hide_flags |= 32,
                        _ => {}
                    }
                }
            }
            if hide {
                *hide_flags |= 0xFF;
            }
        }
        "trim" => {
            let mat_h = read_varint(cur)?;
            let mat_key: Option<String> = if mat_h > 0 {
                maps.synced_registry(src, "minecraft:trim_material")
                    .and_then(|s| s.entries.get((mat_h - 1) as usize))
                    .map(|(k, _)| k.clone())
            } else {
                let raw_id = read_str(cur)?;
                if src <= ProtocolVersion::V1_21_4 {
                    let _ing = read_varint(cur)?;
                }
                if src <= ProtocolVersion::V1_21_2 {
                    let _idx = read_f32(cur)?;
                }
                if src < ProtocolVersion::V26_3 {
                    let n = read_count(cur, 256)?;
                    for _ in 0..n {
                        let _ = read_str(cur)?;
                        let _ = read_str(cur)?;
                    }
                }
                let _desc = read_nbt(cur)?;
                let asset = raw_id.rsplit('/').next().unwrap_or(&raw_id);
                Some(if asset.contains(':') {
                    asset.to_owned()
                } else {
                    format!("minecraft:{asset}")
                })
            };
            let pat_h = read_varint(cur)?;
            let pat_key: Option<String> = if pat_h > 0 {
                maps.synced_registry(src, "minecraft:trim_pattern")
                    .and_then(|s| s.entries.get((pat_h - 1) as usize))
                    .map(|(k, _)| k.clone())
            } else {
                let asset = read_str(cur)?;
                if src <= ProtocolVersion::V1_21_4 {
                    let _tpl = read_varint(cur)?;
                }
                let _desc = read_nbt(cur)?;
                let _decal = read_bool(cur)?;
                Some(if asset.contains(':') {
                    asset
                } else {
                    format!("minecraft:{asset}")
                })
            };
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(cur)?
            } else {
                true
            };
            if !show {
                *hide_flags |= 128;
            }
            // Only emit legacy `Trim` when both material and pattern exist in `dst` (drops
            // 1.20.5+ `flow`/`bolt` patterns and 1.21.4+ `resin` material for <=1.20.4 clients).
            if let (Some(mk), Some(pk)) = (mat_key, pat_key) {
                let mat_ok = maps
                    .synced_registry(dst, "minecraft:trim_material")
                    .is_some_and(|s| s.key_to_pool.contains_key(&mk));
                let pat_ok = maps
                    .synced_registry(dst, "minecraft:trim_pattern")
                    .is_some_and(|s| s.key_to_pool.contains_key(&pk));
                if mat_ok && pat_ok {
                    let mut trim = Compound::new();
                    trim.put_str("material", mk);
                    trim.put_str("pattern", pk);
                    nbt.insert("Trim", Tag::Compound(trim));
                }
            }
        }
        "attribute_modifiers" => {
            let n = read_count(cur, 4096)?;
            let mut mods = Vec::with_capacity(bounded_cap(n, cur.len(), 12));
            for _ in 0..n {
                let attr_id = read_varint(cur)?;
                let (uuid, mod_name) = if src == ProtocolVersion::V1_20_5 {
                    let u = read_uuid(cur)?;
                    let nm = read_str(cur)?;
                    (u, nm)
                } else {
                    let id = read_str(cur)?;
                    let u = id
                        .strip_prefix("beichen:mod_")
                        .and_then(|hex| Uuid::parse_str(hex).ok())
                        .unwrap_or_else(|| Uuid::new_v3(&Uuid::NAMESPACE_OID, id.as_bytes()));
                    (u, id)
                };
                let amt = read_f64(cur)?;
                let op = read_varint(cur)?;
                let slot = read_varint(cur)?;
                if src >= ProtocolVersion::V1_21_6 {
                    let dt = read_varint(cur)?;
                    if dt == 2 {
                        let _ = read_nbt(cur)?;
                    }
                }
                if let Some(dst_attr) = maps
                    .map_registry(RegistryKind::Attribute, src, dst, attr_id)
                    .and_then(|aid| maps.registry_name(RegistryKind::Attribute, dst, aid))
                {
                    let mut mc = Compound::new();
                    mc.put_str("AttributeName", dst_attr);
                    mc.put_str("Name", mod_name);
                    mc.put_double("Amount", amt);
                    mc.put_int("Operation", op);
                    let ub = uuid.as_bytes();
                    mc.insert(
                        "UUID",
                        Tag::IntArray(vec![
                            i32::from_be_bytes([ub[0], ub[1], ub[2], ub[3]]),
                            i32::from_be_bytes([ub[4], ub[5], ub[6], ub[7]]),
                            i32::from_be_bytes([ub[8], ub[9], ub[10], ub[11]]),
                            i32::from_be_bytes([ub[12], ub[13], ub[14], ub[15]]),
                        ]),
                    );
                    if let Some(slot_str) = slot_group_to_legacy_str(slot) {
                        mc.put_str("Slot", slot_str);
                    }
                    mods.push(Tag::Compound(mc));
                }
            }
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(cur)?
            } else {
                true
            };
            if !mods.is_empty() {
                nbt.insert("AttributeModifiers", Tag::List(List(mods)));
            }
            if !show {
                *hide_flags |= 2;
            }
        }
        "block_entity_data" => {
            if src >= ProtocolVersion::V1_21_9 {
                let _ = read_varint(cur)?;
            }
            if let Tag::Compound(c) = read_nbt(cur)? {
                nbt.insert("BlockEntityTag", Tag::Compound(c));
            }
        }
        "entity_data" => {
            if src >= ProtocolVersion::V1_21_9 {
                let _ = read_varint(cur)?;
            }
            if let Tag::Compound(c) = read_nbt(cur)? {
                nbt.insert("EntityTag", Tag::Compound(c));
            }
        }
        "lodestone_tracker" => {
            if read_bool(cur)? {
                let dim = read_str(cur)?;
                let pos = read_i64(cur)?;
                let (x, y, z) = unpack_block_pos(pos);
                nbt.put_str("LodestoneDimension", dim);
                let mut pc = Compound::new();
                pc.put_int("X", x);
                pc.put_int("Y", y);
                pc.put_int("Z", z);
                nbt.insert("LodestonePos", Tag::Compound(pc));
            }
            nbt.put_byte("LodestoneTracked", i8::from(read_bool(cur)?));
        }
        _ => {
            // Consume exact wire bytes of any other component cleanly without emitting legacy NBT
            let mut sink = Vec::new();
            let _ = translate_single_component_pub(
                short,
                cur,
                &mut sink,
                src,
                src,
                false,
                untrusted,
                depth,
                cfg,
            )?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Legacy NBT Compound (763..=765) -> DataComponentPatch / ExactComponentMatcher (766..=777)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn write_legacy_nbt_as_component_patch(
    nbt: Option<&Compound>,
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    dst_delimited: bool,
    as_exact_matcher: bool,
    depth: usize,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    let Some(c) = nbt else {
        write_varint(out, 0);
        if !as_exact_matcher {
            write_varint(out, 0);
        }
        return Ok(());
    };
    let comps = legacy_nbt_to_component_entries(c, src, dst, depth, cfg)?;
    write_varint(out, comps.len() as i32);
    if !as_exact_matcher {
        write_varint(out, 0); // removed_count = 0
    }
    for (dcid, bytes) in comps {
        write_varint(out, dcid);
        if dst_delimited {
            write_varint(out, bytes.len() as i32);
        }
        out.extend_from_slice(&bytes);
    }
    Ok(())
}

fn legacy_nbt_to_component_entries(
    c: &Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    _depth: usize,
    cfg: Option<&ConfigState>,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    let maps = ViaMappings::global();
    let mut comps: Vec<(i32, Vec<u8>)> = Vec::new();
    let hide_flags = c.get_int("HideFlags").unwrap_or(0);
    let mut consumed_keys: rustc_hash::FxHashSet<&str> = rustc_hash::FxHashSet::default();

    let mut push_comp = |name: &str, buf: Vec<u8>| {
        if let Some(cid) = maps.registry_id_by_name(RegistryKind::DataComponentType, dst, name) {
            comps.push((cid, buf));
        }
    };

    // 1. display.{Name, Lore, color, MapColor}
    if let Some(disp) = c.get_compound("display") {
        consumed_keys.insert("display");
        if let Some(name_json) = disp.get_str("Name") {
            let mut tag = parse_json_text(name_json);
            normalize_text_tag_for(&mut tag, dst);
            let mut buf = Vec::new();
            try_write_nbt(&mut buf, &tag)?;
            push_comp("minecraft:custom_name", buf);
        }
        if let Some(lore_list) = disp.get_list("Lore") {
            let mut buf = Vec::new();
            let mut lines = Vec::new();
            for item in &lore_list.0 {
                if let Tag::String(s) = item {
                    let mut t = parse_json_text(s);
                    normalize_text_tag_for(&mut t, dst);
                    lines.push(t);
                }
            }
            write_varint(&mut buf, lines.len() as i32);
            for line in &lines {
                try_write_nbt(&mut buf, line)?;
            }
            push_comp("minecraft:lore", buf);
        }
        if let Some(color) = disp.get_int("color") {
            let mut buf = Vec::with_capacity(5);
            color.encode(&mut buf);
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(&mut buf, (hide_flags & 64) == 0);
            }
            push_comp("minecraft:dyed_color", buf);
        }
        if let Some(mc) = disp.get_int("MapColor") {
            let mut buf = Vec::with_capacity(4);
            mc.encode(&mut buf);
            push_comp("minecraft:map_color", buf);
        }
    }

    // 2. Damage
    if let Some(dmg) = c.get_int("Damage") {
        consumed_keys.insert("Damage");
        let mut buf = Vec::new();
        write_varint(&mut buf, dmg.max(0));
        push_comp("minecraft:damage", buf);
    }

    // 3. Unbreakable
    if c.get_byte("Unbreakable").is_some_and(|b| b != 0) {
        consumed_keys.insert("Unbreakable");
        let mut buf = Vec::new();
        if dst <= ProtocolVersion::V1_21_4 {
            write_bool(&mut buf, (hide_flags & 4) == 0);
        }
        push_comp("minecraft:unbreakable", buf);
    }

    // 4. RepairCost
    if let Some(rc) = c.get_int("RepairCost") {
        consumed_keys.insert("RepairCost");
        let mut buf = Vec::new();
        write_varint(&mut buf, rc.max(0));
        push_comp("minecraft:repair_cost", buf);
    }

    // 5. CustomModelData
    if let Some(cmd) = c.get_int("CustomModelData") {
        consumed_keys.insert("CustomModelData");
        let mut buf = Vec::new();
        if dst <= ProtocolVersion::V1_21_2 {
            write_varint(&mut buf, cmd);
        } else {
            write_varint(&mut buf, 1);
            (cmd as f32).encode(&mut buf);
            write_varint(&mut buf, 0);
            write_varint(&mut buf, 0);
            write_varint(&mut buf, 0);
        }
        push_comp("minecraft:custom_model_data", buf);
    }

    // 6. map & legacy map Decorations
    if let Some(mid) = c.get_int("map") {
        consumed_keys.insert("map");
        let mut buf = Vec::new();
        write_varint(&mut buf, mid);
        push_comp("minecraft:map_id", buf);
    }
    if let Some(list) = c.get_list("Decorations") {
        consumed_keys.insert("Decorations");
        let mut decos = Compound::new();
        for (idx, item) in list.0.iter().enumerate() {
            if let Tag::Compound(leg) = item {
                let id = leg
                    .get_str("id")
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("deco_{idx}"));
                let ty_byte = leg
                    .get_byte("type")
                    .or_else(|| leg.get_int("type").map(|v| v as i8))
                    .unwrap_or(26);
                let x = leg.get_double("x").unwrap_or(0.0);
                let z = leg.get_double("z").unwrap_or(0.0);
                let rot = leg
                    .get_double("rot")
                    .map(|v| v as f32)
                    .or_else(|| leg.get_float("rot"))
                    .unwrap_or(0.0);
                let mut entry = Compound::new();
                entry.put_str("type", legacy_byte_to_map_decoration_name(ty_byte));
                entry.put_double("x", x);
                entry.put_double("z", z);
                entry.put_float("rotation", rot);
                decos.insert(id, Tag::Compound(entry));
            }
        }
        if !decos.is_empty() {
            let mut buf = Vec::new();
            try_write_nbt(&mut buf, &Tag::Compound(decos))?;
            push_comp("minecraft:map_decorations", buf);
        }
    }

    // 7. Enchantments & StoredEnchantments
    for (nbt_key, comp_name, hide_bit) in [
        ("Enchantments", "minecraft:enchantments", 1),
        ("StoredEnchantments", "minecraft:stored_enchantments", 32),
    ] {
        if let Some(list) = c.get_list(nbt_key) {
            consumed_keys.insert(nbt_key);
            let mut entries = Vec::new();
            for item in &list.0 {
                if let Tag::Compound(ec) = item
                    && let Some(ename) = ec.get_str("id")
                {
                    let lvl = ec
                        .get_short("lvl")
                        .map(i32::from)
                        .or_else(|| ec.get_int("lvl"))
                        .unwrap_or(1)
                        .clamp(1, 255);
                    if let Some(eid) = resolve_enchantment_id(maps, dst, ename, cfg) {
                        entries.push((eid, lvl));
                    }
                }
            }
            if !entries.is_empty() {
                let mut buf = Vec::new();
                write_varint(&mut buf, entries.len() as i32);
                for (eid, lvl) in entries {
                    write_varint(&mut buf, eid);
                    write_varint(&mut buf, lvl);
                }
                if dst <= ProtocolVersion::V1_21_4 {
                    write_bool(&mut buf, (hide_flags & hide_bit) == 0);
                }
                push_comp(comp_name, buf);
            }
        }
    }

    // 8. Potion / CustomPotionColor / custom_potion_effects / CustomPotionEffects
    let pot_str = c.get_str("Potion");
    let pot_col = c.get_int("CustomPotionColor");
    let pot_effs = c
        .get_list("custom_potion_effects")
        .or_else(|| c.get_list("CustomPotionEffects"));
    if pot_str.is_some() || pot_col.is_some() || pot_effs.is_some() {
        consumed_keys.insert("Potion");
        consumed_keys.insert("CustomPotionColor");
        consumed_keys.insert("custom_potion_effects");
        consumed_keys.insert("CustomPotionEffects");
        let mut buf = Vec::new();
        let pid = pot_str.and_then(|s| maps.registry_id_by_name(RegistryKind::Potion, dst, s));
        write_bool(&mut buf, pid.is_some());
        if let Some(id) = pid {
            write_varint(&mut buf, id);
        }
        write_bool(&mut buf, pot_col.is_some());
        if let Some(col) = pot_col {
            col.encode(&mut buf);
        }
        let mut parsed_effs = Vec::new();
        if let Some(list) = pot_effs {
            for item in &list.0 {
                if let Tag::Compound(ec) = item {
                    let eff_id = ec
                        .get_str("id")
                        .and_then(|nm| maps.registry_id_by_name(RegistryKind::MobEffect, dst, nm))
                        .or_else(|| {
                            ec.get_byte("Id").and_then(|b| {
                                let src_id = (b as i32).checked_sub(1)?;
                                maps.map_registry(RegistryKind::MobEffect, src, dst, src_id)
                            })
                        });
                    if let Some(eid) = eff_id {
                        let amp = ec
                            .get_byte("amplifier")
                            .or_else(|| ec.get_byte("Amplifier"))
                            .unwrap_or(0) as i32;
                        let dur = ec
                            .get_int("duration")
                            .or_else(|| ec.get_int("Duration"))
                            .unwrap_or(0);
                        let amb = ec
                            .get_byte("ambient")
                            .or_else(|| ec.get_byte("Ambient"))
                            .unwrap_or(0)
                            != 0;
                        let sp = ec
                            .get_byte("show_particles")
                            .or_else(|| ec.get_byte("ShowParticles"))
                            .unwrap_or(1)
                            != 0;
                        let si = ec
                            .get_byte("show_icon")
                            .or_else(|| ec.get_byte("ShowIcon"))
                            .unwrap_or(1)
                            != 0;
                        parsed_effs.push((eid, amp, dur, amb, sp, si));
                    }
                }
            }
        }
        write_varint(&mut buf, parsed_effs.len() as i32);
        for (eid, amp, dur, amb, sp, si) in parsed_effs {
            write_varint(&mut buf, eid);
            write_varint(&mut buf, amp);
            write_varint(&mut buf, dur);
            write_bool(&mut buf, amb);
            write_bool(&mut buf, sp);
            write_bool(&mut buf, si);
            write_bool(&mut buf, false); // no hidden_effect
        }
        if dst >= ProtocolVersion::V1_21_2 {
            write_bool(&mut buf, false); // no custom_name
        }
        push_comp("minecraft:potion_contents", buf);
    }

    // 9. SkullOwner -> minecraft:profile
    if let Some(skull_tag) = c.get("SkullOwner") {
        consumed_keys.insert("SkullOwner");
        let (name, uuid, props) = match skull_tag {
            Tag::String(s) => (Some(s.clone()), None, Vec::new()),
            Tag::Compound(sc) => {
                let nm = sc.get_str("Name").map(str::to_owned);
                let uu = match sc.get("Id") {
                    Some(Tag::IntArray(arr)) if arr.len() == 4 => {
                        let mut b = [0u8; 16];
                        for i in 0..4 {
                            b[i * 4..(i + 1) * 4].copy_from_slice(&arr[i].to_be_bytes());
                        }
                        Some(Uuid::from_bytes(b))
                    }
                    _ => None,
                };
                let mut props = Vec::new();
                if let Some(pmap) = sc.get_compound("Properties")
                    && let Some(tex) = pmap.get_list("textures")
                {
                    for item in &tex.0 {
                        if let Tag::Compound(tc) = item
                            && let Some(v) = tc.get_str("Value")
                        {
                            let sig = tc.get_str("Signature").map(str::to_owned);
                            props.push(("textures".to_owned(), v.to_owned(), sig));
                        }
                    }
                }
                (nm, uu, props)
            }
            _ => (None, None, Vec::new()),
        };
        if name.is_some() || uuid.is_some() || !props.is_empty() {
            let mut buf = Vec::new();
            write_profile_for(&mut buf, dst, name.as_deref(), uuid, &props);
            push_comp("minecraft:profile", buf);
        }
    }

    // 10. Explosion / Fireworks
    if let Some(exp) = c.get_compound("Explosion") {
        consumed_keys.insert("Explosion");
        let mut buf = Vec::new();
        write_firework_explosion_from_nbt(&mut buf, exp);
        push_comp("minecraft:firework_explosion", buf);
    }
    if let Some(fw) = c.get_compound("Fireworks") {
        consumed_keys.insert("Fireworks");
        let mut buf = Vec::new();
        let flight = fw.get_byte("Flight").unwrap_or(1) as i32;
        write_varint(&mut buf, flight);
        let exps: Vec<&Compound> = fw
            .get_list("Explosions")
            .map(|l| {
                l.0.iter()
                    .filter_map(|t| t.as_compound())
                    .collect()
            })
            .unwrap_or_default();
        write_varint(&mut buf, exps.len() as i32);
        for exp in exps {
            write_firework_explosion_from_nbt(&mut buf, exp);
        }
        push_comp("minecraft:fireworks", buf);
    }

    // 11. Written / Writable book
    if c.contains_key("title") || c.contains_key("author") {
        consumed_keys.insert("title");
        consumed_keys.insert("author");
        consumed_keys.insert("generation");
        consumed_keys.insert("resolved");
        consumed_keys.insert("pages");
        let mut buf = Vec::new();
        write_str(&mut buf, c.get_str("title").unwrap_or(""));
        write_bool(&mut buf, false);
        write_str(&mut buf, c.get_str("author").unwrap_or(""));
        write_varint(&mut buf, c.get_int("generation").unwrap_or(0));
        let pages: Vec<&str> = c
            .get_list("pages")
            .map(|l| {
                l.0.iter()
                    .filter_map(|t| match t {
                        Tag::String(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        write_varint(&mut buf, pages.len() as i32);
        for p in pages {
            let mut tag = parse_json_text(p);
            normalize_text_tag_for(&mut tag, dst);
            try_write_nbt(&mut buf, &tag)?;
            write_bool(&mut buf, false);
        }
        write_bool(&mut buf, c.get_byte("resolved").unwrap_or(0) != 0);
        push_comp("minecraft:written_book_content", buf);
    } else if let Some(pages_list) = c.get_list("pages") {
        consumed_keys.insert("pages");
        let mut buf = Vec::new();
        let pages: Vec<&str> = pages_list
            .0
            .iter()
            .filter_map(|t| match t {
                Tag::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        write_varint(&mut buf, pages.len() as i32);
        for p in pages {
            write_str(&mut buf, p);
            write_bool(&mut buf, false);
        }
        push_comp("minecraft:writable_book_content", buf);
    }

    // 12. BlockStateTag
    if let Some(bs) = c.get_compound("BlockStateTag") {
        consumed_keys.insert("BlockStateTag");
        let mut pairs = Vec::new();
        for (k, v) in bs.iter() {
            let s = match v {
                Tag::String(s) => s.clone(),
                Tag::Int(i) => i.to_string(),
                Tag::Byte(b) => b.to_string(),
                _ => continue,
            };
            pairs.push((k, s));
        }
        if !pairs.is_empty() {
            let mut buf = Vec::new();
            write_varint(&mut buf, pairs.len() as i32);
            for (k, v) in pairs {
                write_str(&mut buf, k);
                write_str(&mut buf, &v);
            }
            push_comp("minecraft:block_state", buf);
        }
    }

    // 13. AttributeModifiers
    if let Some(list) = c.get_list("AttributeModifiers") {
        consumed_keys.insert("AttributeModifiers");
        let mut mods = Vec::new();
        for item in &list.0 {
            if let Tag::Compound(mc) = item
                && let Some(aname) = mc.get_str("AttributeName")
            {
                let src_aid = maps.registry_id_by_name(RegistryKind::Attribute, src, aname);
                let dst_aid = src_aid
                    .and_then(|aid| maps.map_registry(RegistryKind::Attribute, src, dst, aid))
                    .or_else(|| maps.registry_id_by_name(RegistryKind::Attribute, dst, aname));
                if let Some(aid) = dst_aid {
                    let mod_name = mc.get_str("Name").unwrap_or("beichen:modifier").to_owned();
                    let amt = mc.get_double("Amount").unwrap_or(0.0);
                    let op = mc.get_int("Operation").unwrap_or(0).clamp(0, 2);
                    let slot = mc.get_str("Slot").map(legacy_str_to_slot_group).unwrap_or(0);
                    let uuid = match mc.get("UUID") {
                        Some(Tag::IntArray(arr)) if arr.len() == 4 => {
                            let mut b = [0u8; 16];
                            for i in 0..4 {
                                b[i * 4..(i + 1) * 4].copy_from_slice(&arr[i].to_be_bytes());
                            }
                            Uuid::from_bytes(b)
                        }
                        _ => Uuid::new_v3(&Uuid::NAMESPACE_OID, mod_name.as_bytes()),
                    };
                    mods.push((aid, uuid, mod_name, amt, op, slot));
                }
            }
        }
        if !mods.is_empty() {
            let mut buf = Vec::new();
            write_varint(&mut buf, mods.len() as i32);
            for (aid, uuid, mod_name, amt, op, slot) in mods {
                write_varint(&mut buf, aid);
                if dst == ProtocolVersion::V1_20_5 {
                    uuid.encode(&mut buf);
                    write_str(&mut buf, &mod_name);
                } else {
                    let id = if mod_name.contains(':') {
                        mod_name
                    } else {
                        format!("beichen:mod_{}", uuid.simple())
                    };
                    write_str(&mut buf, &id);
                }
                amt.encode(&mut buf);
                write_varint(&mut buf, op);
                write_varint(&mut buf, slot);
                if dst >= ProtocolVersion::V1_21_6 {
                    write_varint(&mut buf, 0); // default display
                }
            }
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(&mut buf, (hide_flags & 2) == 0);
            }
            push_comp("minecraft:attribute_modifiers", buf);
        }
    }

    // 14. Trim (`Trim: { material, pattern }` -> `minecraft:trim`)
    if let Some(trim) = c.get_compound("Trim") {
        consumed_keys.insert("Trim");
        if let (Some(raw_mat), Some(raw_pat)) = (trim.get_str("material"), trim.get_str("pattern")) {
            let mat_key = if raw_mat.contains(':') {
                raw_mat.to_owned()
            } else {
                format!("minecraft:{raw_mat}")
            };
            let pat_key = if raw_pat.contains(':') {
                raw_pat.to_owned()
            } else {
                format!("minecraft:{raw_pat}")
            };
            let mat_idx = maps
                .synced_registry(dst, "minecraft:trim_material")
                .and_then(|s| s.entries.iter().position(|(k, _)| k == &mat_key));
            let pat_idx = maps
                .synced_registry(dst, "minecraft:trim_pattern")
                .and_then(|s| s.entries.iter().position(|(k, _)| k == &pat_key));
            if let (Some(mi), Some(pi)) = (mat_idx, pat_idx) {
                let mut buf = Vec::new();
                write_varint(&mut buf, (mi as i32) + 1);
                write_varint(&mut buf, (pi as i32) + 1);
                if dst <= ProtocolVersion::V1_21_4 {
                    write_bool(&mut buf, (hide_flags & 128) == 0);
                }
                push_comp("minecraft:trim", buf);
            }
        }
    }

    // 15. HideFlags -> hide_tooltip / hide_additional_tooltip / tooltip_display
    if hide_flags != 0 {
        consumed_keys.insert("HideFlags");
        if (hide_flags & 0x7F) == 0x7F {
            if dst <= ProtocolVersion::V1_21_4 {
                push_comp("minecraft:hide_tooltip", Vec::new());
            } else {
                let mut buf = Vec::new();
                if dst >= ProtocolVersion::V26_4 {
                    write_bool(&mut buf, true); // split_lines
                }
                write_bool(&mut buf, true);
                write_varint(&mut buf, 0);
                push_comp("minecraft:tooltip_display", buf);
            }
        } else if dst <= ProtocolVersion::V1_21_4 {
            if (hide_flags & 32) != 0 {
                push_comp("minecraft:hide_additional_tooltip", Vec::new());
            }
        } else {
            let mut hidden = Vec::new();
            let mut add_hidden = |name: &str| {
                if let Some(dcid) = maps.registry_id_by_name(RegistryKind::DataComponentType, dst, name)
                    && !hidden.contains(&dcid)
                {
                    hidden.push(dcid);
                }
            };
            if (hide_flags & 1) != 0 {
                add_hidden("minecraft:enchantments");
            }
            if (hide_flags & 2) != 0 {
                add_hidden("minecraft:attribute_modifiers");
            }
            if (hide_flags & 4) != 0 {
                add_hidden("minecraft:unbreakable");
            }
            if (hide_flags & 8) != 0 {
                add_hidden("minecraft:can_break");
            }
            if (hide_flags & 16) != 0 {
                add_hidden("minecraft:can_place_on");
            }
            if (hide_flags & 32) != 0 {
                for n in [
                    "minecraft:potion_contents",
                    "minecraft:stored_enchantments",
                    "minecraft:banner_patterns",
                    "minecraft:fireworks",
                    "minecraft:firework_explosion",
                    "minecraft:written_book_content",
                    "minecraft:bundle_contents",
                ] {
                    add_hidden(n);
                }
            }
            if (hide_flags & 64) != 0 {
                add_hidden("minecraft:dyed_color");
            }
            if (hide_flags & 128) != 0 {
                add_hidden("minecraft:trim");
            }
            if !hidden.is_empty() {
                let mut buf = Vec::with_capacity(2 + hidden.len() * 2);
                if dst >= ProtocolVersion::V26_4 {
                    write_bool(&mut buf, true); // split_lines
                }
                write_bool(&mut buf, false);
                write_varint(&mut buf, hidden.len() as i32);
                for dcid in hidden {
                    write_varint(&mut buf, dcid);
                }
                push_comp("minecraft:tooltip_display", buf);
            }
        }
    }

    // 15. Remaining unrecognized keys -> `minecraft:custom_data`
    let mut custom = Compound::new();
    for (k, v) in c.iter() {
        if !consumed_keys.contains(k) {
            custom.insert(k.to_owned(), v.clone());
        }
    }
    if !custom.is_empty() {
        let mut buf = Vec::new();
        try_write_nbt(&mut buf, &Tag::Compound(custom))?;
        push_comp("minecraft:custom_data", buf);
    }

    Ok(comps)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn get_or_insert_compound<'a>(c: &'a mut Compound, key: &str) -> &'a mut Compound {
    if !matches!(c.get(key), Some(Tag::Compound(_))) {
        c.insert(key, Tag::Compound(Compound::new()));
    }
    match c.get_mut(key) {
        Some(Tag::Compound(inner)) => inner,
        _ => unreachable!(),
    }
}

fn parse_json_text(raw: &str) -> Tag {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(val) => mc_nbt::json_to_nbt(&val),
        Err(_) => Tag::String(raw.to_owned()),
    }
}

/// Resolve an enchantment wire ID in `ver` (`766` static or `767+` synced) to its resource name.
pub fn resolve_enchantment_name(
    maps: &ViaMappings,
    ver: ProtocolVersion,
    eid: i32,
    _cfg: Option<&ConfigState>,
) -> Option<String> {
    if eid < 0 {
        return None;
    }
    if ver <= ProtocolVersion::V1_20_5 {
        maps.registry_name(RegistryKind::Enchantment, ver, eid)
            .map(str::to_owned)
    } else {
        maps.synced_registry(ver, "minecraft:enchantment")
            .and_then(|spec| spec.entries.get(eid as usize))
            .map(|(k, _)| k.clone())
    }
}

/// Resolve an enchantment resource name (e.g. `"minecraft:sharpness"`) to its wire ID in `ver`.
pub fn resolve_enchantment_id(
    maps: &ViaMappings,
    ver: ProtocolVersion,
    name: &str,
    _cfg: Option<&ConfigState>,
) -> Option<i32> {
    if ver <= ProtocolVersion::V1_20_5 {
        maps.registry_id_by_name(RegistryKind::Enchantment, ver, name)
    } else {
        let key = if name.contains(':') {
            name.to_owned()
        } else {
            format!("minecraft:{name}")
        };
        maps.synced_registry(ver, "minecraft:enchantment")
            .and_then(|spec| spec.entries.iter().position(|(k, _)| k == &key))
            .map(|i| i as i32)
    }
}

fn read_potion_detail_fields(
    r: &mut &[u8],
    depth: usize,
) -> WireResult<(i32, i32, bool, bool, bool)> {
    if depth >= MAX_ITEM_DEPTH {
        return Err(DecodeError::Other("potion hidden chain depth exceeded".into()));
    }
    let amp = read_varint(r)?;
    let dur = read_varint(r)?;
    let amb = read_bool(r)?;
    let show_p = read_bool(r)?;
    let show_i = read_bool(r)?;
    if read_bool(r)? {
        let _ = read_potion_detail_fields(r, depth + 1)?;
    }
    Ok((amp, dur, amb, show_p, show_i))
}

fn read_profile_any(
    r: &mut &[u8],
    ver: ProtocolVersion,
) -> WireResult<(Option<String>, Option<Uuid>, Vec<(String, String, Option<String>)>)> {
    if ver >= ProtocolVersion::V1_21_9 {
        let kind = read_varint(r)?;
        let (name, uuid) = if kind == 1 {
            let u = read_uuid(r)?;
            let nm = read_str(r)?;
            (Some(nm), Some(u))
        } else {
            let nm = if read_bool(r)? { Some(read_str(r)?) } else { None };
            let u = if read_bool(r)? { Some(read_uuid(r)?) } else { None };
            (nm, u)
        };
        let props = read_profile_props_local(r)?;
        for _ in 0..3 {
            if read_bool(r)? {
                let _ = read_str(r)?;
            }
        }
        if read_bool(r)? {
            let _ = read_varint(r)?;
        }
        Ok((name, uuid, props))
    } else {
        let nm = if read_bool(r)? { Some(read_str(r)?) } else { None };
        let u = if read_bool(r)? { Some(read_uuid(r)?) } else { None };
        let props = read_profile_props_local(r)?;
        Ok((nm, u, props))
    }
}

fn write_profile_for(
    w: &mut Vec<u8>,
    ver: ProtocolVersion,
    name: Option<&str>,
    uuid: Option<Uuid>,
    props: &[(String, String, Option<String>)],
) {
    if ver >= ProtocolVersion::V1_21_9 {
        if let (Some(nm), Some(u)) = (name, uuid)
            && !nm.is_empty()
            && nm.chars().count() <= 16
        {
            write_varint(w, 1); // complete (GameProfile: uuid, name, properties)
            u.encode(w);
            write_str(w, nm);
            write_varint(w, props.len() as i32);
            for (k, v, sig) in props {
                write_str(w, k);
                write_str(w, v);
                write_bool(w, sig.is_some());
                if let Some(s) = sig {
                    write_str(w, s);
                }
            }
            write_bool(w, false);
            write_bool(w, false);
            write_bool(w, false);
            write_bool(w, false);
            return;
        }
        write_varint(w, 0); // partial
    }
    write_bool(w, name.is_some());
    if let Some(nm) = name {
        write_str(w, nm);
    }
    write_bool(w, uuid.is_some());
    if let Some(u) = uuid {
        u.encode(w);
    }
    write_varint(w, props.len() as i32);
    for (k, v, sig) in props {
        write_str(w, k);
        write_str(w, v);
        write_bool(w, sig.is_some());
        if let Some(s) = sig {
            write_str(w, s);
        }
    }
    if ver >= ProtocolVersion::V1_21_9 {
        write_bool(w, false);
        write_bool(w, false);
        write_bool(w, false);
        write_bool(w, false);
    }
}

fn read_profile_props_local(r: &mut &[u8]) -> WireResult<Vec<(String, String, Option<String>)>> {
    let n = read_count(r, 64)?;
    let mut out = Vec::with_capacity(bounded_cap(n, r.len(), 3));
    for _ in 0..n {
        let k = read_str(r)?;
        let v = read_str(r)?;
        let sig = if read_bool(r)? { Some(read_str(r)?) } else { None };
        out.push((k, v, sig));
    }
    Ok(out)
}

fn read_firework_explosion_nbt(r: &mut &[u8]) -> WireResult<Compound> {
    let shape = read_varint(r)?;
    let nc = read_count(r, 65536)?;
    let mut colors = Vec::with_capacity(bounded_cap(nc, r.len(), 4));
    for _ in 0..nc {
        colors.push(read_i32(r)?);
    }
    let nf = read_count(r, 65536)?;
    let mut fades = Vec::with_capacity(bounded_cap(nf, r.len(), 4));
    for _ in 0..nf {
        fades.push(read_i32(r)?);
    }
    let trail = read_bool(r)?;
    let flicker = read_bool(r)?;
    let mut c = Compound::new();
    c.put_byte("Type", shape.clamp(0, 4) as i8);
    c.insert("Colors", Tag::IntArray(colors));
    if !fades.is_empty() {
        c.insert("FadeColors", Tag::IntArray(fades));
    }
    if trail {
        c.put_byte("Trail", 1);
    }
    if flicker {
        c.put_byte("Flicker", 1);
    }
    Ok(c)
}

fn write_firework_explosion_from_nbt(w: &mut Vec<u8>, c: &Compound) {
    let shape = c.get_byte("Type").unwrap_or(0) as i32;
    write_varint(w, shape);
    let colors: &[i32] = match c.get("Colors") {
        Some(Tag::IntArray(v)) => v,
        _ => &[],
    };
    write_varint(w, colors.len() as i32);
    for &col in colors {
        col.encode(w);
    }
    let fades: &[i32] = match c.get("FadeColors") {
        Some(Tag::IntArray(v)) => v,
        _ => &[],
    };
    write_varint(w, fades.len() as i32);
    for &col in fades {
        col.encode(w);
    }
    write_bool(w, c.get_byte("Trail").unwrap_or(0) != 0);
    write_bool(w, c.get_byte("Flicker").unwrap_or(0) != 0);
}

fn slot_group_to_legacy_str(slot: i32) -> Option<&'static str> {
    match slot {
        1 => Some("mainhand"),
        2 => Some("offhand"),
        4 => Some("feet"),
        5 => Some("legs"),
        6 => Some("chest"),
        7 => Some("head"),
        _ => None,
    }
}

fn legacy_str_to_slot_group(s: &str) -> i32 {
    match s {
        "mainhand" => 1,
        "offhand" => 2,
        "feet" => 4,
        "legs" => 5,
        "chest" => 6,
        "head" => 7,
        _ => 0,
    }
}

fn unpack_block_pos(val: i64) -> (i32, i32, i32) {
    let x = (val >> 38) as i32;
    let y = ((val << 52) >> 52) as i32;
    let z = ((val << 26) >> 38) as i32;
    (x, y, z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_map_decorations_roundtrip_and_unknown_icon_fallback() {
        let maps = ViaMappings::global();
        let modern = ProtocolVersion::V26_4;
        let legacy = ProtocolVersion::V1_20_2;

        let map_modern = maps
            .registry_id_by_name(RegistryKind::Item, modern, "minecraft:filled_map")
            .expect("modern filled_map");
        let deco_comp_id = maps
            .registry_id_by_name(
                RegistryKind::DataComponentType,
                modern,
                "minecraft:map_decorations",
            )
            .expect("map_decorations component");

        // Build a 26.4 filled_map slot with one known decoration (mansion) and one newer icon.
        let mut decos = Compound::new();
        let mut mansion = Compound::new();
        mansion.put_str("type", "minecraft:mansion");
        mansion.put_double("x", 128.5);
        mansion.put_double("z", -64.25);
        mansion.put_float("rotation", 90.0);
        decos.insert("+", Tag::Compound(mansion));

        let mut newer = Compound::new();
        newer.put_str("type", "minecraft:trial_chambers");
        newer.put_double("x", 300.0);
        newer.put_double("z", 400.0);
        newer.put_float("rotation", 180.0);
        decos.insert("tc", Tag::Compound(newer));

        let mut modern_slot = Vec::new();
        write_varint(&mut modern_slot, 1); // count
        write_varint(&mut modern_slot, map_modern);
        write_varint(&mut modern_slot, 1); // 1 added component
        write_varint(&mut modern_slot, 0); // 0 removed components
        write_varint(&mut modern_slot, deco_comp_id);
        try_write_nbt(&mut modern_slot, &Tag::Compound(decos)).unwrap();

        // Downgrade 26.4 -> 1.20.4 legacy NBT
        let mut legacy_slot = Vec::new();
        let mut r = modern_slot.as_slice();
        translate_components_to_legacy(
            &mut r,
            &mut legacy_slot,
            modern,
            legacy,
            SlotForm::Slot,
            false,
            false,
            0,
            None,
        )
        .expect("26.4 -> 1.20.4 filled_map");
        assert!(r.is_empty());

        // Inspect legacy NBT
        let mut lr = legacy_slot.as_slice();
        assert!(read_bool(&mut lr).unwrap());
        let _leg_item = read_varint(&mut lr).unwrap();
        assert_eq!(read_i8(&mut lr).unwrap(), 1);
        let Tag::Compound(leg_nbt) = read_nbt_ver(&mut lr, legacy).unwrap() else {
            panic!("expected legacy compound");
        };
        let list = leg_nbt.get_list("Decorations").expect("Decorations list");
        assert_eq!(list.0.len(), 2);
        let mut saw_mansion = false;
        let mut saw_fallback = false;
        for entry in &list.0 {
            let Tag::Compound(ec) = entry else { panic!("expected compound") };
            match ec.get_str("id") {
                Some("+") => {
                    assert_eq!(ec.get_byte("type"), Some(8)); // mansion
                    assert_eq!(ec.get_double("x"), Some(128.5));
                    assert_eq!(ec.get_double("z"), Some(-64.25));
                    assert_eq!(ec.get_double("rot"), Some(90.0));
                    saw_mansion = true;
                }
                Some("tc") => {
                    assert_eq!(ec.get_byte("type"), Some(26)); // red_x fallback
                    saw_fallback = true;
                }
                other => panic!("unexpected id {other:?}"),
            }
        }
        assert!(saw_mansion && saw_fallback);

        // Upgrade 1.20.4 legacy NBT -> 26.4 component slot
        let mut roundtripped = Vec::new();
        let mut ur = legacy_slot.as_slice();
        translate_legacy_to_components(
            &mut ur,
            &mut roundtripped,
            legacy,
            modern,
            SlotForm::Slot,
            false,
            false,
            0,
            None,
        )
        .expect("1.20.4 -> 26.4 filled_map");
        assert!(ur.is_empty());

        let mut rr = roundtripped.as_slice();
        assert_eq!(read_varint(&mut rr).unwrap(), 1);
        assert_eq!(read_varint(&mut rr).unwrap(), map_modern);
        let added = read_varint(&mut rr).unwrap();
        let _removed = read_varint(&mut rr).unwrap();
        assert_eq!(added, 1);
        assert_eq!(read_varint(&mut rr).unwrap(), deco_comp_id);
        let Tag::Compound(rt_decos) = read_nbt(&mut rr).unwrap() else {
            panic!("expected map_decorations compound");
        };
        let Tag::Compound(rt_mansion) = rt_decos.get("+").expect("+ deco") else {
            panic!("expected + compound");
        };
        assert_eq!(rt_mansion.get_str("type"), Some("minecraft:mansion"));
        assert_eq!(rt_mansion.get_double("x"), Some(128.5));
        assert_eq!(rt_mansion.get_float("rotation"), Some(90.0));
        let Tag::Compound(rt_tc) = rt_decos.get("tc").expect("tc deco") else {
            panic!("expected tc compound");
        };
        assert_eq!(rt_tc.get_str("type"), Some("minecraft:red_x"));
    }
}
