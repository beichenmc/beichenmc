//! Version-parameterized `Slot`, `ItemStackTemplate`, `HashedSlot`, `DataComponentPatch`,
//! `SlotDisplay`, `RecipeDisplay`, and `MerchantOffers` wire translators for 763..=778.

use mc_protocol::{DecodeError, Encode};
use uuid::Uuid;

use crate::config_phase::{ConfigState, DynamicMapView};
use crate::generated::{ProtocolVersion, RegistryKind};
use crate::legacy_items;
use crate::mappings::ViaMappings;
use crate::wire::*;

/// Maximum nesting depth for recursive item/component/potion/slot-display translation.
pub(crate) const MAX_ITEM_DEPTH: usize = 52;

/// Maximum byte length of a single length-delimited component payload in `SetCreativeModeSlot`.
const MAX_UNTRUSTED_COMPONENT_BYTES: i32 = 262_144;

/// Maximum cumulative translated payload size of an untrusted creative `DataComponentPatch`.
const MAX_UNTRUSTED_PATCH_BYTES: usize = 524_288;

#[inline]
fn check_depth(depth: usize) -> WireResult<usize> {
    if depth >= MAX_ITEM_DEPTH {
        return Err(DecodeError::Other(format!(
            "beichen-via: item/component nesting depth exceeds {MAX_ITEM_DEPTH}"
        )));
    }
    Ok(depth + 1)
}

#[inline]
fn non_negative_f32(v: f32) -> bool {
    v.is_finite() && !v.is_sign_negative()
}

#[inline]
fn positive_f32(v: f32) -> bool {
    v.is_finite() && v > 0.0
}

#[inline]
fn unit_f32(v: f32) -> bool {
    non_negative_f32(v) && v <= 1.0
}

#[inline]
fn is_non_network_synced_component(short: &str) -> bool {
    matches!(
        short,
        "recipes"
            | "map_decorations"
            | "container_loot"
            | "lock"
            | "debug_stick_state"
            | "intangible_projectile"
    )
}

pub(crate) fn validate_untrusted_item_id_pub(
    maps: &ViaMappings,
    ver: ProtocolVersion,
    item_id: i32,
) -> WireResult<()> {
    validate_untrusted_item_id(maps, ver, item_id)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_single_component_pub(
    short: &str,
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    emit: bool,
    untrusted: bool,
    depth: usize,
    cfg: Option<&ConfigState>,
) -> WireResult<bool> {
    translate_single_component(
        short,
        r,
        out,
        src,
        dst,
        emit,
        untrusted,
        depth,
        cfg.map(DynamicMapView::forward),
    )
}

fn validate_untrusted_item_id(
    maps: &ViaMappings,
    ver: ProtocolVersion,
    item_id: i32,
) -> WireResult<()> {
    let len = maps.registry_len(RegistryKind::Item, ver);
    if item_id <= 0 || (item_id as usize) >= len {
        return Err(DecodeError::Other(format!(
            "bad creative item registry id {item_id} in {ver} (registry len {len})"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotForm {
    /// Standard optional `Slot`: `count == 0` -> empty; else `item_id | patch`.
    Slot,
    /// `26.1+` non-empty `ItemStackTemplate`: `item_id | count | patch`.
    ItemStackTemplate,
}

/// Translate a `Slot` (optional stack: `VarInt count`, if `> 0`: `VarInt item_id`, `DataComponentPatch`).
pub fn translate_slot(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_slot_inner(r, out, src, dst, false, 0, None)
}

/// Translate a `Slot` with optional `ConfigState` for synced-registry ID remapping (e.g. `minecraft:enchantment`).
pub fn translate_slot_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    translate_slot_inner(r, out, src, dst, false, 0, cfg.map(DynamicMapView::forward))
}

/// Translate a `Slot` using an explicit directional [`DynamicMapView`] (forward for S2C, reverse for C2S).
pub(crate) fn translate_slot_with_view(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    translate_slot_inner(r, out, src, dst, false, 0, cfg)
}

fn translate_slot_inner(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    untrusted: bool,
    depth: usize,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    match (src.has_data_components(), dst.has_data_components()) {
        (false, false) => return legacy_items::translate_legacy_to_legacy(r, out, src, dst, untrusted),
        (false, true) => {
            return legacy_items::translate_legacy_to_components(
                r,
                out,
                src,
                dst,
                SlotForm::Slot,
                false,
                untrusted,
                next,
                cfg.map(DynamicMapView::raw),
            );
        }
        (true, false) => {
            return legacy_items::translate_components_to_legacy(
                r,
                out,
                src,
                dst,
                SlotForm::Slot,
                false,
                untrusted,
                next,
                cfg.map(DynamicMapView::raw),
            );
        }
        (true, true) => {}
    }
    let count = read_varint(r)?;
    if count == 0 {
        write_varint(out, 0);
        return Ok(());
    }
    if count < 0 {
        if untrusted {
            return Err(DecodeError::InvalidLength { len: count, max: 99 });
        }
        write_varint(out, 0);
        return Ok(());
    }
    if untrusted && count > 99 {
        return Err(DecodeError::InvalidLength { len: count, max: 99 });
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    if untrusted {
        validate_untrusted_item_id(maps, src, src_item)?;
    }
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .filter(|&id| !untrusted || id > 0)
        .unwrap_or(1);
    write_varint(out, count);
    write_varint(out, dst_item);
    translate_component_patch_inner(r, out, src, dst, false, false, untrusted, next, cfg)
}

/// Translate an untrusted creative `Slot` (`ServerboundSetCreativeModeSlotPacket`).
///
/// Handles the `1.21.5+` length-delimited per-component wire framing (`DELIMITED_STREAM_CODEC`)
/// vs `1.21.4` non-delimited framing, and enforces vanilla `ItemStack.validatedStreamCodec` /
/// `Slot::decode_untrusted` invariants (`count` in `1..=99` when non-empty, valid non-air item
/// registry IDs, unknown/forbidden component rejection, size caps, and persistent value bounds).
pub fn translate_untrusted_slot(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_untrusted_slot_with_view(r, out, src, dst, None)
}

/// Translate an untrusted creative `Slot` using an explicit directional [`DynamicMapView`]
/// (pass `DynamicMapView::reverse(cfg)` for client -> backend creative slots).
pub(crate) fn translate_untrusted_slot_with_view(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let src_delimited = src >= ProtocolVersion::V1_21_5;
    let dst_delimited = dst >= ProtocolVersion::V1_21_5;
    match (src.has_data_components(), dst.has_data_components()) {
        (false, false) => return legacy_items::translate_legacy_to_legacy(r, out, src, dst, true),
        (false, true) => {
            return legacy_items::translate_legacy_to_components(
                r,
                out,
                src,
                dst,
                SlotForm::Slot,
                dst_delimited,
                true,
                0,
                cfg.map(DynamicMapView::raw),
            );
        }
        (true, false) => {
            return legacy_items::translate_components_to_legacy(
                r,
                out,
                src,
                dst,
                SlotForm::Slot,
                src_delimited,
                true,
                0,
                cfg.map(DynamicMapView::raw),
            );
        }
        (true, true) => {}
    }
    let count = read_varint(r)?;
    if count == 0 {
        write_varint(out, 0);
        return Ok(());
    }
    if !(1..=99).contains(&count) {
        return Err(DecodeError::InvalidLength { len: count, max: 99 });
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    validate_untrusted_item_id(maps, src, src_item)?;
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .filter(|&id| id > 0)
        .unwrap_or(1);
    write_varint(out, count);
    write_varint(out, dst_item);
    let src_delimited = src >= ProtocolVersion::V1_21_5;
    let dst_delimited = dst >= ProtocolVersion::V1_21_5;
    translate_component_patch_inner(r, out, src, dst, src_delimited, dst_delimited, true, 0, cfg)
}

/// Translate between `Slot` and `ItemStackTemplate` (handles both directions cleanly).
pub fn translate_item_template_or_slot(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_form: SlotForm,
    dst_form: SlotForm,
) -> WireResult<()> {
    translate_item_template_or_slot_inner(r, out, src, dst, src_form, dst_form, false, 0, None)
}

/// Translate between `Slot` and `ItemStackTemplate` with optional `ConfigState`.
pub fn translate_item_template_or_slot_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_form: SlotForm,
    dst_form: SlotForm,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    translate_item_template_or_slot_inner(
        r,
        out,
        src,
        dst,
        src_form,
        dst_form,
        false,
        0,
        cfg.map(DynamicMapView::forward),
    )
}

#[allow(clippy::too_many_arguments)]
fn translate_item_template_or_slot_inner(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_form: SlotForm,
    dst_form: SlotForm,
    untrusted: bool,
    depth: usize,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    match (src.has_data_components(), dst.has_data_components()) {
        (false, false) => return legacy_items::translate_legacy_to_legacy(r, out, src, dst, untrusted),
        (false, true) => {
            return legacy_items::translate_legacy_to_components(
                r,
                out,
                src,
                dst,
                dst_form,
                false,
                untrusted,
                next,
                cfg.map(DynamicMapView::raw),
            );
        }
        (true, false) => {
            return legacy_items::translate_components_to_legacy(
                r,
                out,
                src,
                dst,
                src_form,
                false,
                untrusted,
                next,
                cfg.map(DynamicMapView::raw),
            );
        }
        (true, true) => {}
    }
    let maps = ViaMappings::global();
    let (count, src_item) = match src_form {
        SlotForm::Slot => {
            let count = read_varint(r)?;
            if untrusted {
                if !(1..=99).contains(&count) {
                    return Err(DecodeError::InvalidLength { len: count, max: 99 });
                }
            } else if count <= 0 {
                match dst_form {
                    SlotForm::Slot => {
                        write_varint(out, 0);
                        return Ok(());
                    }
                    SlotForm::ItemStackTemplate => {
                        // Non-empty template fallback (stone x1)
                        write_varint(out, 1);
                        write_varint(out, 1);
                        write_varint(out, 0);
                        write_varint(out, 0);
                        return Ok(());
                    }
                }
            }
            let item = read_varint(r)?;
            (count, item)
        }
        SlotForm::ItemStackTemplate => {
            let item = read_varint(r)?;
            let count = read_varint(r)?;
            if untrusted {
                if !(1..=99).contains(&count) {
                    return Err(DecodeError::InvalidLength { len: count, max: 99 });
                }
                (count, item)
            } else {
                (count.max(1), item)
            }
        }
    };

    if untrusted {
        validate_untrusted_item_id(maps, src, src_item)?;
    }

    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1)
        .max(1);
    match dst_form {
        SlotForm::Slot => {
            write_varint(out, count);
            write_varint(out, dst_item);
        }
        SlotForm::ItemStackTemplate => {
            write_varint(out, dst_item);
            write_varint(out, count);
        }
    }
    translate_component_patch_inner(r, out, src, dst, false, false, untrusted, next, cfg)
}

/// Translate `Option<ItemStackTemplate>` (`26.1+`) <-> `Slot` (`<= 1.21.11`).
pub fn translate_opt_template_or_slot(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_opt_template_or_slot_inner(r, out, src, dst, false, 0, None)
}

fn translate_opt_template_or_slot_inner(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    untrusted: bool,
    depth: usize,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    let src_tmpl = src >= ProtocolVersion::V26_1;
    let dst_tmpl = dst >= ProtocolVersion::V26_1;
    match (src_tmpl, dst_tmpl) {
        (false, false) => translate_slot_inner(r, out, src, dst, untrusted, next, cfg),
        (true, true) => {
            let present = read_bool(r)?;
            write_bool(out, present);
            if present {
                translate_item_template_or_slot_inner(
                    r,
                    out,
                    src,
                    dst,
                    SlotForm::ItemStackTemplate,
                    SlotForm::ItemStackTemplate,
                    untrusted,
                    next,
                    cfg,
                )?;
            }
            Ok(())
        }
        (true, false) => {
            let present = read_bool(r)?;
            if !present {
                write_varint(out, 0);
                Ok(())
            } else {
                translate_item_template_or_slot_inner(
                    r,
                    out,
                    src,
                    dst,
                    SlotForm::ItemStackTemplate,
                    SlotForm::Slot,
                    untrusted,
                    next,
                    cfg,
                )
            }
        }
        (false, true) => {
            if !src.has_data_components() {
                let present = read_bool(r)?;
                write_bool(out, present);
                if !present {
                    return Ok(());
                }
                let maps = ViaMappings::global();
                let src_item = read_varint(r)?;
                if untrusted {
                    validate_untrusted_item_id(maps, src, src_item)?;
                }
                let count = read_i8(r)? as i32;
                if untrusted && !(1..=99).contains(&count) {
                    return Err(DecodeError::InvalidLength { len: count, max: 99 });
                }
                let nbt_tag = read_nbt_ver(r, src)?;
                let mut legacy_buf = Vec::new();
                write_bool(&mut legacy_buf, true);
                write_varint(&mut legacy_buf, src_item);
                (count.clamp(1, 127) as i8).encode(&mut legacy_buf);
                try_write_nbt_ver(&mut legacy_buf, &nbt_tag, src)?;
                let mut cur = legacy_buf.as_slice();
                return legacy_items::translate_legacy_to_components(
                    &mut cur,
                    out,
                    src,
                    dst,
                    SlotForm::ItemStackTemplate,
                    false,
                    untrusted,
                    next,
                    cfg.map(DynamicMapView::raw),
                );
            }
            let count = read_varint(r)?;
            if count == 0 {
                write_bool(out, false);
                Ok(())
            } else if count < 0 {
                if untrusted {
                    return Err(DecodeError::InvalidLength { len: count, max: 99 });
                }
                write_bool(out, false);
                Ok(())
            } else {
                if untrusted && count > 99 {
                    return Err(DecodeError::InvalidLength { len: count, max: 99 });
                }
                let maps = ViaMappings::global();
                let src_item = read_varint(r)?;
                if untrusted {
                    validate_untrusted_item_id(maps, src, src_item)?;
                }
                let dst_item = maps
                    .map_registry(RegistryKind::Item, src, dst, src_item)
                    .unwrap_or(1)
                    .max(1);
                write_bool(out, true);
                write_varint(out, dst_item);
                write_varint(out, count);
                translate_component_patch_inner(r, out, src, dst, false, false, untrusted, next, cfg)
            }
        }
    }
}

/// Translate a `1.21.5+` `Option<HashedSlot>` (`bool`, if true: `item_id | count | added(id, i32 hash) | removed(id)`).
pub fn translate_hashed_slot(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let present = read_bool(r)?;
    write_bool(out, present);
    if !present {
        return Ok(());
    }
    let src_item = read_varint(r)?;
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1);
    let count = read_varint(r)?;
    write_varint(out, dst_item);
    write_varint(out, count);

    let added_len = read_count(r, 512)?;
    let mut added = Vec::with_capacity(bounded_cap(added_len, r.len(), 5));
    for _ in 0..added_len {
        let cid = read_varint(r)?;
        let hash = read_i32(r)?;
        if let Some(mcid) = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid) {
            added.push((mcid, hash));
        }
    }
    write_varint(out, added.len() as i32);
    for (mcid, hash) in added {
        write_varint(out, mcid);
        hash.encode(out);
    }

    let rem_len = read_count(r, 512)?;
    let mut removed = Vec::with_capacity(bounded_cap(rem_len, r.len(), 1));
    for _ in 0..rem_len {
        let cid = read_varint(r)?;
        if let Some(mcid) = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid) {
            removed.push(mcid);
        }
    }
    write_varint(out, removed.len() as i32);
    for mcid in removed {
        write_varint(out, mcid);
    }
    Ok(())
}

/// Convert `<= 1.21.4` `Slot` -> `1.21.5+` `Option<HashedSlot>` (used in `ContainerClick`).
pub fn translate_slot_to_hashed(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    if !src.has_data_components() {
        return legacy_items::translate_legacy_to_hashed(r, out, src, dst);
    }
    let count = read_varint(r)?;
    if count <= 0 {
        write_bool(out, false);
        return Ok(());
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1);

    let mut comp_buf = Vec::new();
    let added_cnt = read_count(r, 512)?;
    let rem_cnt = read_count(r, 512)?;
    let mut added_hashes: Vec<(i32, i32)> = Vec::with_capacity(bounded_cap(added_cnt, r.len(), 1));
    for _ in 0..added_cnt {
        let cid = read_varint(r)?;
        let cname = maps
            .registry_name(RegistryKind::DataComponentType, src, cid)
            .unwrap_or("");
        let short = cname.strip_prefix("minecraft:").unwrap_or(cname);
        let mapped_cid = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid);
        comp_buf.clear();
        let dropped = translate_single_component(
            short,
            r,
            &mut comp_buf,
            src,
            dst,
            mapped_cid.is_some(),
            false,
            1,
            None,
        )?;
        if !dropped && let Some(mcid) = mapped_cid {
            let dst_name = maps
                .registry_name(RegistryKind::DataComponentType, dst, mcid)
                .unwrap_or(short);
            let dst_short = dst_name.strip_prefix("minecraft:").unwrap_or(dst_name);
            let hash = crate::hashops::hash_wire_component(dst_short, &comp_buf, dst).unwrap_or(0);
            added_hashes.push((mcid, hash));
        }
    }
    let mut rem_ids = Vec::with_capacity(bounded_cap(rem_cnt, r.len(), 1));
    for _ in 0..rem_cnt {
        let cid = read_varint(r)?;
        if let Some(mcid) = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid) {
            rem_ids.push(mcid);
        }
    }

    write_bool(out, true);
    write_varint(out, dst_item);
    write_varint(out, count);
    write_varint(out, added_hashes.len() as i32);
    for (mcid, hash) in added_hashes {
        write_varint(out, mcid);
        hash.encode(out);
    }
    write_varint(out, rem_ids.len() as i32);
    for mcid in rem_ids {
        write_varint(out, mcid);
    }
    Ok(())
}

/// Convert `1.21.5+` `Option<HashedSlot>` -> `<= 1.21.4` `Slot` (used in `ContainerClick` when upgrading).
pub fn translate_hashed_to_slot(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    if !dst.has_data_components() {
        return legacy_items::translate_hashed_to_legacy(r, out, src, dst);
    }
    let present = read_bool(r)?;
    if !present {
        write_varint(out, 0);
        return Ok(());
    }
    let maps = ViaMappings::global();
    let src_item = read_varint(r)?;
    let dst_item = maps
        .map_registry(RegistryKind::Item, src, dst, src_item)
        .unwrap_or(1);
    let count = read_varint(r)?;
    let added_len = read_count(r, 512)?;
    for _ in 0..added_len {
        let _cid = read_varint(r)?;
        let _hash = read_i32(r)?;
    }
    let rem_len = read_count(r, 512)?;
    let mut rem_ids = Vec::with_capacity(bounded_cap(rem_len, r.len(), 1));
    for _ in 0..rem_len {
        let cid = read_varint(r)?;
        if let Some(mcid) = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid) {
            rem_ids.push(mcid);
        }
    }
    write_varint(out, count);
    write_varint(out, dst_item);
    write_varint(out, 0);
    write_varint(out, rem_ids.len() as i32);
    for mcid in rem_ids {
        write_varint(out, mcid);
    }
    Ok(())
}

/// Translate `DataComponentPatch`: `VarInt added_count | VarInt removed_count | added[] | removed[]`.
pub fn translate_component_patch(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_component_patch_inner(r, out, src, dst, false, false, false, 0, None)
}

/// Translate `DataComponentPatch` with optional `ConfigState` for dynamic registry remapping.
pub fn translate_component_patch_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    translate_component_patch_inner(
        r,
        out,
        src,
        dst,
        false,
        false,
        false,
        0,
        cfg.map(DynamicMapView::forward),
    )
}

#[allow(clippy::too_many_arguments)]
fn translate_component_patch_inner(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_delimited: bool,
    dst_delimited: bool,
    untrusted: bool,
    depth: usize,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    let maps = ViaMappings::global();
    let added_count = read_count(r, 512)?;
    let removed_count = read_count(r, 512)?;

    let mut out_added: Vec<(i32, Vec<u8>)> =
        Vec::with_capacity(bounded_cap(added_count, r.len(), 2));
    let mut hide_tooltip_1214 = false;
    let mut saw_hide_tooltip_1215 = false;
    let mut saw_hide_additional_1215 = false;
    let mut total_bytes: usize = 0;

    for _ in 0..added_count {
        let cid = read_varint(r)?;
        let cname_opt = maps.registry_name(RegistryKind::DataComponentType, src, cid);
        if untrusted && cname_opt.is_none() {
            return Err(DecodeError::UnknownComponent(cid));
        }
        let cname = cname_opt.unwrap_or("");
        let short = cname.strip_prefix("minecraft:").unwrap_or(cname);

        if src <= ProtocolVersion::V1_21_4 && dst >= ProtocolVersion::V1_21_5 && short == "hide_tooltip" {
            saw_hide_tooltip_1215 = true;
            if let Some(td_id) =
                maps.registry_id_by_name(RegistryKind::DataComponentType, dst, "minecraft:tooltip_display")
            {
                let mut buf = Vec::new();
                if dst >= ProtocolVersion::V26_4 {
                    write_bool(&mut buf, true); // split_lines
                }
                write_bool(&mut buf, true);
                write_varint(&mut buf, 0);
                out_added.push((td_id, buf));
            }
            continue;
        }
        if src <= ProtocolVersion::V1_21_4 && dst >= ProtocolVersion::V1_21_5 && short == "hide_additional_tooltip" {
            saw_hide_additional_1215 = true;
            continue;
        }
        if src <= ProtocolVersion::V1_21 && dst >= ProtocolVersion::V1_21_2 && short == "fire_resistant" {
            // `fire_resistant` (unit) -> `damage_resistant`: TagKey in 1.21.2..=1.21.11, HolderSet in 26.1+
            if let Some(dr_id) =
                maps.registry_id_by_name(RegistryKind::DataComponentType, dst, "minecraft:damage_resistant")
            {
                let mut buf = Vec::new();
                if dst >= ProtocolVersion::V26_1 {
                    write_varint(&mut buf, 0); // HolderSet::NamedTag
                }
                write_str(&mut buf, "minecraft:is_fire");
                out_added.push((dr_id, buf));
            }
            continue;
        }
        if src >= ProtocolVersion::V1_21_2 && dst <= ProtocolVersion::V1_21 && short == "damage_resistant" {
            let is_fire = if src_delimited {
                let comp_len = read_varint(r)?;
                if comp_len < 0 || comp_len > MAX_UNTRUSTED_COMPONENT_BYTES {
                    return Err(DecodeError::InvalidLength {
                        len: comp_len,
                        max: MAX_UNTRUSTED_COMPONENT_BYTES,
                    });
                }
                let mut cs = read_bytes(r, comp_len as usize)?;
                read_damage_resistant_is_fire(&mut cs, src)?
            } else {
                read_damage_resistant_is_fire(r, src)?
            };
            if is_fire {
                if let Some(fr_id) =
                    maps.registry_id_by_name(RegistryKind::DataComponentType, dst, "minecraft:fire_resistant")
                {
                    out_added.push((fr_id, Vec::new()));
                }
            }
            continue;
        }

        let mapped_cid = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid);
        let emit = mapped_cid.is_some();
        let mut comp_buf = Vec::new();
        let mut keep_component = true;
        let extra_hide = if src_delimited {
            let comp_len = read_varint(r)?;
            if comp_len < 0 || comp_len > MAX_UNTRUSTED_COMPONENT_BYTES {
                return Err(DecodeError::InvalidLength {
                    len: comp_len,
                    max: MAX_UNTRUSTED_COMPONENT_BYTES,
                });
            }
            let mut comp_slice = read_bytes(r, comp_len as usize)?;
            match translate_single_component(
                short,
                &mut comp_slice,
                &mut comp_buf,
                src,
                dst,
                emit,
                untrusted,
                next,
                cfg,
            ) {
                Ok(h) => h,
                Err(_) if !untrusted => {
                    // For trusted length-delimited patches, the component's exact bytes were
                    // already consumed via `comp_slice`, so an unknown future component can be
                    // dropped cleanly instead of failing the entire packet.
                    keep_component = false;
                    false
                }
                Err(e) => return Err(e),
            }
        } else {
            translate_single_component(
                short,
                r,
                &mut comp_buf,
                src,
                dst,
                emit,
                untrusted,
                next,
                cfg,
            )?
        };
        if extra_hide {
            hide_tooltip_1214 = true;
        }
        if untrusted {
            total_bytes = total_bytes.saturating_add(comp_buf.len());
            if total_bytes > MAX_UNTRUSTED_PATCH_BYTES {
                return Err(DecodeError::InvalidLength {
                    len: total_bytes.min(i32::MAX as usize) as i32,
                    max: MAX_UNTRUSTED_PATCH_BYTES as i32,
                });
            }
        }
        if keep_component && let Some(dcid) = mapped_cid {
            if untrusted {
                if let Some(slot) = out_added.iter_mut().find(|(id, _)| *id == dcid) {
                    slot.1 = comp_buf;
                } else {
                    out_added.push((dcid, comp_buf));
                }
            } else {
                out_added.push((dcid, comp_buf));
            }
        }
    }

    if hide_tooltip_1214
        && dst <= ProtocolVersion::V1_21_4
        && let Some(ht_id) =
            maps.registry_id_by_name(RegistryKind::DataComponentType, dst, "minecraft:hide_tooltip")
    {
        out_added.push((ht_id, Vec::new()));
    }

    let mut out_removed: Vec<i32> = Vec::with_capacity(bounded_cap(removed_count, r.len(), 1));
    for _ in 0..removed_count {
        let cid = read_varint(r)?;
        if untrusted && maps.registry_name(RegistryKind::DataComponentType, src, cid).is_none() {
            return Err(DecodeError::UnknownComponent(cid));
        }
        if let Some(dcid) = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid) {
            if !untrusted || !out_removed.contains(&dcid) {
                out_removed.push(dcid);
            }
        }
    }

    // Translate `<=1.21.4` `hide_additional_tooltip` into `>=1.21.5` `tooltip_display.hidden_components`,
    // excluding any components that were explicitly removed in this patch.
    if saw_hide_additional_1215
        && !saw_hide_tooltip_1215
        && dst >= ProtocolVersion::V1_21_5
        && let Some(td_id) =
            maps.registry_id_by_name(RegistryKind::DataComponentType, dst, "minecraft:tooltip_display")
    {
        const ADDITIONAL_TOOLTIP_COMPS: [&str; 17] = [
            "minecraft:banner_patterns",
            "minecraft:bees",
            "minecraft:block_entity_data",
            "minecraft:block_state",
            "minecraft:bundle_contents",
            "minecraft:charged_projectiles",
            "minecraft:container",
            "minecraft:container_loot",
            "minecraft:firework_explosion",
            "minecraft:fireworks",
            "minecraft:instrument",
            "minecraft:map_id",
            "minecraft:pot_decorations",
            "minecraft:potion_contents",
            "minecraft:written_book_content",
            "minecraft:ominous_bottle_amplifier",
            "minecraft:jukebox_playable",
        ];
        let mut hidden: Vec<i32> = Vec::with_capacity(ADDITIONAL_TOOLTIP_COMPS.len());
        for name in ADDITIONAL_TOOLTIP_COMPS {
            if let Some(dcid) = maps.registry_id_by_name(RegistryKind::DataComponentType, dst, name)
                && !out_removed.contains(&dcid)
            {
                hidden.push(dcid);
            }
        }
        let mut buf = Vec::with_capacity(2 + hidden.len() * 2);
        if dst >= ProtocolVersion::V26_4 {
            write_bool(&mut buf, true); // split_lines
        }
        write_bool(&mut buf, false);
        write_varint(&mut buf, hidden.len() as i32);
        for dcid in hidden {
            write_varint(&mut buf, dcid);
        }
        if let Some(slot) = out_added.iter_mut().find(|(id, _)| *id == td_id) {
            slot.1 = buf;
        } else {
            out_added.push((td_id, buf));
        }
    }

    write_varint(out, out_added.len() as i32);
    write_varint(out, out_removed.len() as i32);
    for (dcid, bytes) in out_added {
        write_varint(out, dcid);
        if dst_delimited {
            let len = i32::try_from(bytes.len()).map_err(|_| DecodeError::InvalidLength {
                len: i32::MAX,
                max: MAX_UNTRUSTED_COMPONENT_BYTES,
            })?;
            write_varint(out, len);
        }
        out.extend_from_slice(&bytes);
    }
    for dcid in out_removed {
        write_varint(out, dcid);
    }
    Ok(())
}

/// Translate `ExactComponentMatcher` (`VarInt count | (cid, value)[]`).
pub fn translate_exact_component_matcher(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_exact_component_matcher_inner(r, out, src, dst, false, 0, None)
}

fn translate_exact_component_matcher_inner(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    untrusted: bool,
    depth: usize,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    let maps = ViaMappings::global();
    let count = read_count(r, 512)?;
    let mut kept = Vec::with_capacity(bounded_cap(count, r.len(), 1));
    for _ in 0..count {
        let cid = read_varint(r)?;
        let cname_opt = maps.registry_name(RegistryKind::DataComponentType, src, cid);
        if untrusted && cname_opt.is_none() {
            return Err(DecodeError::UnknownComponent(cid));
        }
        let cname = cname_opt.unwrap_or("");
        let short = cname.strip_prefix("minecraft:").unwrap_or(cname);
        let mapped = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid);
        let mut buf = Vec::new();
        let _ = translate_single_component(
            short,
            r,
            &mut buf,
            src,
            dst,
            mapped.is_some(),
            untrusted,
            next,
            cfg,
        )?;
        if let Some(dcid) = mapped {
            kept.push((dcid, buf));
        }
    }
    write_varint(out, kept.len() as i32);
    for (dcid, buf) in kept {
        write_varint(out, dcid);
        out.extend_from_slice(&buf);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn translate_single_component(
    short: &str,
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    emit: bool,
    untrusted: bool,
    depth: usize,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<bool> {
    let next = check_depth(depth)?;
    if untrusted && is_non_network_synced_component(short) {
        return Err(DecodeError::Other(format!(
            "beichen-via: forbidden non-network-synced creative component `{short}`"
        )));
    }
    let maps = ViaMappings::global();
    let mut tmp = Vec::new();
    let w: &mut Vec<u8> = if emit { out } else { &mut tmp };

    match short {
        "creative_slot_lock"
        | "glider"
        | "hide_tooltip"
        | "hide_additional_tooltip"
        | "waxed"
        | "fire_resistant" => {}
        "unbreakable" => {
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(r)?
            } else {
                true
            };
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(w, show);
            }
        }
        "custom_name" | "item_name" => {
            crate::text::copy_text_nbt(r, w, src, dst)?;
        }
        "custom_data"
        | "intangible_projectile"
        | "debug_stick_state"
        | "bucket_entity_data"
        | "recipes"
        | "container_loot"
        | "dispense_behavior" => {
            copy_nbt(r, w)?;
        }
        "map_decorations" => {
            translate_map_decorations_component(r, w, src, dst, maps)?;
        }
        "lock" => {
            translate_lock_component(r, w, src, dst, maps)?;
        }
        "entity_data" => {
            translate_typed_entity_data(r, w, src, dst, RegistryKind::EntityType, "minecraft:pig", maps)?;
        }
        "block_entity_data" => {
            translate_typed_entity_data(
                r,
                w,
                src,
                dst,
                RegistryKind::BlockEntityType,
                "minecraft:chest",
                maps,
            )?;
        }
        "max_stack_size"
        | "max_damage"
        | "damage"
        | "rarity"
        | "repair_cost"
        | "enchantable"
        | "map_id"
        | "map_post_processing"
        | "ominous_bottle_amplifier"
        | "additional_trade_cost"
        | "villager_food"
        | "base_color"
        | "dye"
        | "villager/variant"
        | "wolf/collar"
        | "fox/variant"
        | "salmon/size"
        | "parrot/variant"
        | "tropical_fish/pattern"
        | "tropical_fish/base_color"
        | "tropical_fish/pattern_color"
        | "mooshroom/variant"
        | "rabbit/variant"
        | "horse/variant"
        | "llama/variant"
        | "axolotl/variant"
        | "cat/collar"
        | "sheep/color"
        | "shulker/color"
        | "cushion/color" => {
            let v = read_varint(r)?;
            if untrusted {
                match short {
                    "max_stack_size" if !(1..=99).contains(&v) => {
                        return Err(DecodeError::Other(format!(
                            "Value must be within range [1;99]: {v}"
                        )));
                    }
                    "max_damage" | "villager_food" if v < 1 => {
                        return Err(DecodeError::Other(format!("Value must be positive: {v}")));
                    }
                    "damage" | "repair_cost" if v < 0 => {
                        return Err(DecodeError::Other(format!("Value must be non-negative: {v}")));
                    }
                    "ominous_bottle_amplifier" if !(0..=4).contains(&v) => {
                        return Err(DecodeError::Other(format!(
                            "Value must be within range [0;4]: {v}"
                        )));
                    }
                    _ => {}
                }
            }
            write_varint(w, v);
        }
        "wolf/variant"
        | "wolf/sound_variant"
        | "pig/variant"
        | "pig/sound_variant"
        | "cow/variant"
        | "cow/sound_variant"
        | "frog/variant"
        | "cat/variant"
        | "cat/sound_variant"
        | "chicken/sound_variant"
        | "provides_pottery_pattern"
        | "block_transformer" => {
            let v = read_varint(r)?;
            let reg_name = match short {
                "wolf/variant" => "minecraft:wolf_variant",
                "wolf/sound_variant" => "minecraft:wolf_sound_variant",
                "pig/variant" => "minecraft:pig_variant",
                "pig/sound_variant" => "minecraft:pig_sound_variant",
                "cow/variant" => "minecraft:cow_variant",
                "cow/sound_variant" => "minecraft:cow_sound_variant",
                "frog/variant" => "minecraft:frog_variant",
                "cat/variant" => "minecraft:cat_variant",
                "cat/sound_variant" => "minecraft:cat_sound_variant",
                "chicken/sound_variant" => "minecraft:chicken_sound_variant",
                "provides_pottery_pattern" => "minecraft:decorated_pot_pattern",
                "block_transformer" => "minecraft:block_transformer",
                _ => unreachable!(),
            };
            let mapped = cfg.map_or(v, |c| c.map_dynamic(reg_name, v));
            write_varint(w, mapped);
        }
        "chicken/variant" | "zombie_nautilus/variant" => {
            // `EitherHolder` (`bool` + `holderRegistry` VarInt / `ResourceKey` String) in 1.21.5..=1.21.11;
            // plain `holderRegistry` VarInt in 26.1+.
            let reg_name = if short == "chicken/variant" {
                "minecraft:chicken_variant"
            } else {
                "minecraft:zombie_nautilus_variant"
            };
            let src_either = src < ProtocolVersion::V26_1;
            let dst_either = dst < ProtocolVersion::V26_1;
            if src_either {
                let has_holder = read_bool(r)?;
                if has_holder {
                    let id = read_varint(r)?;
                    let mapped = cfg.map_or(id, |c| c.map_dynamic(reg_name, id));
                    if dst_either {
                        write_bool(w, true);
                    }
                    write_varint(w, mapped);
                } else {
                    let key = read_str(r)?;
                    if dst_either {
                        write_bool(w, false);
                        write_str(w, &key);
                    } else {
                        let resolved = resolve_synced_key_id(maps, dst, reg_name, &key).unwrap_or(0);
                        write_varint(w, resolved);
                    }
                }
            } else {
                let id = read_varint(r)?;
                let mapped = cfg.map_or(id, |c| c.map_dynamic(reg_name, id));
                if dst_either {
                    write_bool(w, true);
                }
                write_varint(w, mapped);
            }
        }
        "enchantment_glint_override" => {
            write_bool(w, read_bool(r)?);
        }
        "potion_duration_scale" | "minimum_attack_charge" => {
            let f = read_f32(r)?;
            if untrusted {
                if short == "minimum_attack_charge" && !unit_f32(f) {
                    return Err(DecodeError::Other(format!(
                        "Value must be within range [0.0;1.0]: {f}"
                    )));
                }
                if short == "potion_duration_scale" && !non_negative_f32(f) {
                    return Err(DecodeError::Other(format!("Value must be non-negative: {f}")));
                }
            }
            f.encode(w);
        }
        "map_color" => {
            copy_bytes(r, w, 4)?;
        }
        "dyed_color" => {
            copy_bytes(r, w, 4)?;
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(r)?
            } else {
                true
            };
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(w, show);
            }
        }
        "item_model" | "tooltip_style" | "note_block_sound" => {
            copy_str(r, w)?;
        }
        "damage_resistant" => {
            translate_tag_or_holder_set(
                r,
                w,
                src,
                dst,
                "minecraft:damage_type",
                "minecraft:is_fire",
                cfg,
            )?;
        }
        "provides_banner_patterns" => {
            translate_tag_or_holder_set(
                r,
                w,
                src,
                dst,
                "minecraft:banner_pattern",
                "minecraft:no_item_required",
                cfg,
            )?;
        }
        "lore" => {
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                crate::text::copy_text_nbt(r, w, src, dst)?;
            }
        }
        "enchantments" | "stored_enchantments" => {
            let n = read_count(r, 256)?;
            let mut entries = Vec::with_capacity(bounded_cap(n, r.len(), 2));
            let cross_static_dynamic =
                (src <= ProtocolVersion::V1_20_5) != (dst <= ProtocolVersion::V1_20_5);
            for _ in 0..n {
                let eid = read_varint(r)?;
                let lvl = read_varint(r)?;
                let mapped = if cross_static_dynamic {
                    legacy_items::resolve_enchantment_name(maps, src, eid, cfg.map(DynamicMapView::raw))
                        .and_then(|nm| legacy_items::resolve_enchantment_id(maps, dst, &nm, cfg.map(DynamicMapView::raw)))
                } else if src <= ProtocolVersion::V1_20_5 {
                    maps.map_registry(RegistryKind::Enchantment, src, dst, eid)
                } else {
                    match cfg {
                        Some(c) => c.map_dynamic_strict("minecraft:enchantment", eid),
                        None => Some(eid),
                    }
                };
                if let Some(meid) = mapped {
                    entries.push((meid, lvl));
                }
            }
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(r)?
            } else {
                true
            };
            write_varint(w, entries.len() as i32);
            for (meid, lvl) in entries {
                write_varint(w, meid);
                write_varint(w, lvl);
            }
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(w, show);
            }
        }
        "can_place_on" | "can_break" => {
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                translate_block_predicate(r, w, src, dst, untrusted, next)?;
            }
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(r)?
            } else {
                true
            };
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(w, show);
            }
        }
        "attribute_modifiers" => {
            let n = read_count(r, 4096)?;
            let mut entries = Vec::with_capacity(bounded_cap(n, r.len(), 12));
            for _ in 0..n {
                let attr_id = read_varint(r)?;
                let (uuid_opt, mod_id) = if src == ProtocolVersion::V1_20_5 {
                    let u = read_uuid(r)?;
                    let nm = read_str(r)?;
                    (Some(u), nm)
                } else {
                    (None, read_str(r)?)
                };
                let amount = read_f64(r)?;
                let op = read_varint(r)?;
                let slot = read_varint(r)?;
                let mut disp_type = 0i32;
                let mut disp_nbt = Vec::new();
                if src >= ProtocolVersion::V1_21_6 {
                    disp_type = read_varint(r)?;
                    if disp_type == 2 {
                        crate::text::copy_text_nbt(r, &mut disp_nbt, src, dst)?;
                    }
                }
                if let Some(mapped_attr) =
                    maps.map_registry(RegistryKind::Attribute, src, dst, attr_id)
                {
                    let mapped_slot =
                        if dst <= ProtocolVersion::V1_21_4 && slot >= 10 { 0 } else { slot };
                    entries.push((
                        mapped_attr,
                        uuid_opt,
                        mod_id,
                        amount,
                        op,
                        mapped_slot,
                        disp_type,
                        disp_nbt,
                    ));
                }
            }
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(r)?
            } else {
                true
            };
            write_varint(w, entries.len() as i32);
            for (aid, uopt, mid, amt, op, slot, dt, dnbt) in entries {
                write_varint(w, aid);
                if dst == ProtocolVersion::V1_20_5 {
                    let u = uopt
                        .or_else(|| {
                            mid.strip_prefix("beichen:mod_")
                                .and_then(|hex| Uuid::parse_str(hex).ok())
                        })
                        .unwrap_or_else(|| Uuid::new_v3(&Uuid::NAMESPACE_OID, mid.as_bytes()));
                    u.encode(w);
                    write_str(w, &mid);
                } else {
                    let valid_rl = mid.contains(':')
                        && mid.split_once(':').is_some_and(|(ns, path)| {
                            !ns.is_empty()
                                && !path.is_empty()
                                && ns.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
                                && path.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'/'))
                        });
                    let id = if valid_rl {
                        mid
                    } else if let Some(u) = uopt {
                        format!("beichen:mod_{}", u.simple())
                    } else {
                        let sanitized: String = mid
                            .to_ascii_lowercase()
                            .chars()
                            .map(|ch| {
                                if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '-' | '.' | '/') {
                                    ch
                                } else {
                                    '_'
                                }
                            })
                            .collect();
                        if sanitized.is_empty() {
                            "beichen:mod_attr".to_owned()
                        } else {
                            format!("minecraft:{sanitized}")
                        }
                    };
                    write_str(w, &id);
                }
                amt.encode(w);
                write_varint(w, op);
                write_varint(w, slot);
                if dst >= ProtocolVersion::V1_21_6 {
                    write_varint(w, dt);
                    if dt == 2 {
                        w.extend_from_slice(&dnbt);
                    }
                }
            }
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(w, show);
            }
        }
        "custom_model_data" => {
            let src_int = src <= ProtocolVersion::V1_21_2;
            let dst_int = dst <= ProtocolVersion::V1_21_2;
            match (src_int, dst_int) {
                (true, true) => {
                    write_varint(w, read_varint(r)?);
                }
                (true, false) => {
                    let v = read_varint(r)?;
                    write_varint(w, 1);
                    (v as f32).encode(w);
                    write_varint(w, 0);
                    write_varint(w, 0);
                    write_varint(w, 0);
                }
                (false, true) => {
                    let nf = read_count(r, 65536)?;
                    let mut first = 0i32;
                    for i in 0..nf {
                        let f = read_f32(r)?;
                        if i == 0 {
                            first = f as i32;
                        }
                    }
                    let nb = read_count(r, 65536)?;
                    let _ = read_bytes(r, nb)?;
                    let ns = read_count(r, 65536)?;
                    for _ in 0..ns {
                        let _ = read_str(r)?;
                    }
                    let nc = read_count(r, 65536)?;
                    let cbytes = nc
                        .checked_mul(4)
                        .ok_or(DecodeError::InvalidLength { len: nc as i32, max: 65536 })?;
                    let _ = read_bytes(r, cbytes)?;
                    write_varint(w, first);
                }
                (false, false) => {
                    for elem_size in [4usize, 1usize] {
                        let n = read_count(r, 65536)?;
                        let byte_len = n
                            .checked_mul(elem_size)
                            .ok_or(DecodeError::InvalidLength { len: n as i32, max: 65536 })?;
                        write_varint(w, n as i32);
                        copy_bytes(r, w, byte_len)?;
                    }
                    let ns = read_count(r, 65536)?;
                    write_varint(w, ns as i32);
                    for _ in 0..ns {
                        copy_str(r, w)?;
                    }
                    let nc = read_count(r, 65536)?;
                    let byte_len = nc
                        .checked_mul(4)
                        .ok_or(DecodeError::InvalidLength { len: nc as i32, max: 65536 })?;
                    write_varint(w, nc as i32);
                    copy_bytes(r, w, byte_len)?;
                }
            }
        }
        "tooltip_display" => {
            let split_lines = if src >= ProtocolVersion::V26_4 {
                read_bool(r)?
            } else {
                true
            };
            let hide = read_bool(r)?;
            let n = read_count(r, 512)?;
            let mut hidden = Vec::with_capacity(bounded_cap(n, r.len(), 1));
            for _ in 0..n {
                let cid = read_varint(r)?;
                if let Some(mcid) = maps.map_registry(RegistryKind::DataComponentType, src, dst, cid) {
                    hidden.push(mcid);
                }
            }
            if dst >= ProtocolVersion::V1_21_5 {
                if dst >= ProtocolVersion::V26_4 {
                    write_bool(w, split_lines);
                }
                write_bool(w, hide);
                write_varint(w, hidden.len() as i32);
                for h in hidden {
                    write_varint(w, h);
                }
            }
            return Ok(hide);
        }
        "food" => {
            let nutrition = read_varint(r)?;
            if untrusted && nutrition < 0 {
                return Err(DecodeError::Other(format!(
                    "Value must be non-negative: {nutrition}"
                )));
            }
            write_varint(w, nutrition);
            copy_bytes(r, w, 5)?; // saturation: f32 + can_always_eat: bool
            let eat_seconds = if src <= ProtocolVersion::V1_21 {
                read_f32(r)?
            } else {
                1.6f32
            };
            let mut converts_to = Vec::new();
            if src == ProtocolVersion::V1_21 && read_bool(r)? {
                translate_slot_inner(r, &mut converts_to, src, dst, untrusted, next, cfg)?;
            }
            let mut effs_buf = Vec::new();
            let mut n_effs = 0i32;
            if src <= ProtocolVersion::V1_21 {
                let ne = read_count(r, 256)?;
                let mut tmp = Vec::with_capacity(32);
                for _ in 0..ne {
                    tmp.clear();
                    let kept = translate_potion_effect(r, &mut tmp, src, dst, next)?;
                    let prob = read_bytes(r, 4)?; // probability: f32
                    if kept {
                        effs_buf.extend_from_slice(&tmp);
                        effs_buf.extend_from_slice(prob);
                        n_effs += 1;
                    }
                }
            }
            if dst <= ProtocolVersion::V1_21 {
                eat_seconds.encode(w);
                if dst == ProtocolVersion::V1_21 {
                    if converts_to.is_empty() {
                        write_bool(w, false);
                    } else {
                        write_bool(w, true);
                        w.extend_from_slice(&converts_to);
                    }
                }
                write_varint(w, n_effs);
                w.extend_from_slice(&effs_buf);
            }
        }
        "consumable" => {
            let seconds = read_f32(r)?;
            if untrusted && !non_negative_f32(seconds) {
                return Err(DecodeError::Other(format!(
                    "Value must be non-negative: {seconds}"
                )));
            }
            seconds.encode(w);
            let anim = read_varint(r)?;
            let mapped_anim = if (dst <= ProtocolVersion::V1_21_4 && anim >= 10)
                || (dst < ProtocolVersion::V1_21_11 && anim >= 11)
            {
                0
            } else {
                anim
            };
            write_varint(w, mapped_anim);
            translate_sound_holder(r, w, src, dst)?;
            write_bool(w, read_bool(r)?);
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                translate_consume_effect(r, w, src, dst, untrusted, next)?;
            }
        }
        "use_remainder" => {
            let sf = if src >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };
            let df = if dst >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };
            translate_item_template_or_slot_inner(r, w, src, dst, sf, df, untrusted, next, cfg)?;
        }
        "use_cooldown" => {
            let seconds = read_f32(r)?;
            if untrusted && !positive_f32(seconds) {
                return Err(DecodeError::Other(format!("Value must be positive: {seconds}")));
            }
            seconds.encode(w);
            let has = read_bool(r)?;
            write_bool(w, has);
            if has {
                copy_str(r, w)?;
            }
        }
        "tool" => {
            let n = read_count(r, 1024)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                translate_id_set(r, w, src, dst, Some(RegistryKind::Block))?;
                let hs = read_bool(r)?;
                write_bool(w, hs);
                if hs {
                    let speed = read_f32(r)?;
                    if untrusted && !positive_f32(speed) {
                        return Err(DecodeError::Other(format!("Value must be positive: {speed}")));
                    }
                    speed.encode(w);
                }
                let hc = read_bool(r)?;
                write_bool(w, hc);
                if hc {
                    write_bool(w, read_bool(r)?);
                }
            }
            copy_bytes(r, w, 4)?;
            let dpb = read_varint(r)?;
            if untrusted && dpb < 0 {
                return Err(DecodeError::Other(format!("Value must be non-negative: {dpb}")));
            }
            write_varint(w, dpb);
            let can_creative = if src >= ProtocolVersion::V1_21_5 { read_bool(r)? } else { true };
            if dst >= ProtocolVersion::V1_21_5 {
                write_bool(w, can_creative);
            }
        }
        "weapon" => {
            let dmg = read_varint(r)?;
            let disable = read_f32(r)?;
            if untrusted {
                if dmg < 0 {
                    return Err(DecodeError::Other(format!("Value must be non-negative: {dmg}")));
                }
                if !non_negative_f32(disable) {
                    return Err(DecodeError::Other(format!(
                        "Value must be non-negative: {disable}"
                    )));
                }
            }
            write_varint(w, dmg);
            disable.encode(w);
        }
        "use_effects" => {
            copy_bytes(r, w, 6)?;
        }
        "attack_range" => {
            copy_bytes(r, w, 24)?;
        }
        "equippable" => {
            let slot = read_varint(r)?;
            write_varint(w, if dst <= ProtocolVersion::V1_21_4 && slot >= 7 { 0 } else { slot });
            translate_sound_holder(r, w, src, dst)?;
            let hm = read_bool(r)?;
            write_bool(w, hm);
            if hm {
                copy_str(r, w)?;
            }
            let hc = read_bool(r)?;
            write_bool(w, hc);
            if hc {
                copy_str(r, w)?;
            }
            let ha = read_bool(r)?;
            write_bool(w, ha);
            if ha {
                translate_id_set(r, w, src, dst, Some(RegistryKind::EntityType))?;
            }
            copy_bytes(r, w, 3)?;
            let equip_on_interact = if src >= ProtocolVersion::V1_21_5 { read_bool(r)? } else { false };
            if dst >= ProtocolVersion::V1_21_5 {
                write_bool(w, equip_on_interact);
            }
            let shearable = if src >= ProtocolVersion::V1_21_6 { read_bool(r)? } else { false };
            let mut shear_sound = Vec::new();
            if src >= ProtocolVersion::V1_21_6 {
                translate_sound_holder(r, &mut shear_sound, src, dst)?;
            }
            if dst >= ProtocolVersion::V1_21_6 {
                write_bool(w, shearable);
                if shear_sound.is_empty() {
                    write_varint(w, 1);
                } else {
                    w.extend_from_slice(&shear_sound);
                }
            }
        }
        "repairable" => {
            translate_id_set(r, w, src, dst, Some(RegistryKind::Item))?;
        }
        "death_protection" => {
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                translate_consume_effect(r, w, src, dst, untrusted, next)?;
            }
        }
        "blocks_attacks" => {
            let block_delay = read_f32(r)?;
            let disable_scale = read_f32(r)?;
            if untrusted && (!non_negative_f32(block_delay) || !non_negative_f32(disable_scale)) {
                return Err(DecodeError::Other(
                    "blocks_attacks delay/scale must be non-negative".into(),
                ));
            }
            block_delay.encode(w);
            disable_scale.encode(w);
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                let angle = read_f32(r)?;
                if untrusted && !positive_f32(angle) {
                    return Err(DecodeError::Other(format!("Value must be positive: {angle}")));
                }
                angle.encode(w);
                let ht = read_bool(r)?;
                write_bool(w, ht);
                if ht {
                    translate_dynamic_id_set(r, w, "minecraft:damage_type", cfg)?;
                }
                copy_bytes(r, w, 8)?;
            }
            let threshold = read_f32(r)?;
            if untrusted && !non_negative_f32(threshold) {
                return Err(DecodeError::Other(format!(
                    "Value must be non-negative: {threshold}"
                )));
            }
            threshold.encode(w);
            copy_bytes(r, w, 8)?;
            let hb = read_bool(r)?;
            write_bool(w, hb);
            if hb {
                translate_tag_or_holder_set(
                    r,
                    w,
                    src,
                    dst,
                    "minecraft:damage_type",
                    "minecraft:bypasses_shield",
                    cfg,
                )?;
            }
            for _ in 0..2 {
                let hs = read_bool(r)?;
                write_bool(w, hs);
                if hs {
                    translate_sound_holder(r, w, src, dst)?;
                }
            }
        }
        "piercing_weapon" => {
            copy_bytes(r, w, 2)?;
            for _ in 0..2 {
                let hs = read_bool(r)?;
                write_bool(w, hs);
                if hs {
                    translate_sound_holder(r, w, src, dst)?;
                }
            }
        }
        "kinetic_weapon" => {
            let contact = read_varint(r)?;
            let delay = read_varint(r)?;
            if untrusted && (contact < 0 || delay < 0) {
                return Err(DecodeError::Other("Value must be non-negative".into()));
            }
            write_varint(w, contact);
            write_varint(w, delay);
            for _ in 0..3 {
                let hc = read_bool(r)?;
                write_bool(w, hc);
                if hc {
                    let max_dur = read_varint(r)?;
                    if untrusted && max_dur < 0 {
                        return Err(DecodeError::Other(format!(
                            "Value must be non-negative: {max_dur}"
                        )));
                    }
                    write_varint(w, max_dur);
                    copy_bytes(r, w, 8)?;
                }
            }
            copy_bytes(r, w, 8)?;
            for _ in 0..2 {
                let hs = read_bool(r)?;
                write_bool(w, hs);
                if hs {
                    translate_sound_holder(r, w, src, dst)?;
                }
            }
        }
        "swing_animation" | "attack_animation" | "interact_animation" => {
            let anim = read_varint(r)?;
            let dur = read_varint(r)?;
            if untrusted && dur < 0 {
                return Err(DecodeError::Other(format!("Value must be non-negative: {dur}")));
            }
            write_varint(w, anim);
            write_varint(w, dur);
        }
        "damage_type" => {
            // 1.21.11: `EitherHolder<DamageType>` (`bool` + `Holder` or `ResourceKey` String);
            // 26.1+: plain `holderRegistry` VarInt (`0..N-1`).
            let src_either = src < ProtocolVersion::V26_1;
            let dst_either = dst < ProtocolVersion::V26_1;
            if !src_either && !dst_either {
                let id = read_varint(r)?;
                let mapped = cfg.map_or(id, |c| c.map_dynamic("minecraft:damage_type", id));
                write_varint(w, mapped);
            } else if !src_either {
                let id = read_varint(r)?;
                let mapped = cfg.map_or(id, |c| c.map_dynamic("minecraft:damage_type", id));
                write_bool(w, true);
                write_varint(w, mapped.saturating_add(1).max(1));
            } else {
                let has_holder = read_bool(r)?;
                if has_holder {
                    let h = read_varint(r)?;
                    if h == 0 {
                        let mut inline_buf = Vec::new();
                        copy_str(r, &mut inline_buf)?;
                        write_varint(&mut inline_buf, read_varint(r)?);
                        copy_bytes(r, &mut inline_buf, 4)?;
                        write_varint(&mut inline_buf, read_varint(r)?);
                        write_varint(&mut inline_buf, read_varint(r)?);
                        if dst_either {
                            write_bool(w, true);
                            write_varint(w, 0);
                            w.extend_from_slice(&inline_buf);
                        } else {
                            write_varint(w, 0);
                        }
                    } else {
                        let mapped_id = cfg.map_or(h - 1, |c| c.map_dynamic("minecraft:damage_type", h - 1));
                        if dst_either {
                            write_bool(w, true);
                            write_varint(w, mapped_id.saturating_add(1).max(1));
                        } else {
                            write_varint(w, mapped_id);
                        }
                    }
                } else {
                    let key = read_str(r)?;
                    if dst_either {
                        write_bool(w, false);
                        write_str(w, &key);
                    } else {
                        let resolved = resolve_synced_key_id(maps, dst, "minecraft:damage_type", &key).unwrap_or(0);
                        write_varint(w, resolved);
                    }
                }
            }
        }
        "charged_projectiles" | "bundle_contents" => {
            let sf = if src >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };
            let df = if dst >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                translate_item_template_or_slot_inner(r, w, src, dst, sf, df, untrusted, next, cfg)?;
            }
        }
        "container" => {
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                translate_opt_template_or_slot_inner(r, w, src, dst, untrusted, next, cfg)?;
            }
        }
        "potion_contents" => {
            let hp = read_bool(r)?;
            write_bool(w, hp);
            if hp {
                let pid = read_varint(r)?;
                let mapped = maps.map_registry(RegistryKind::Potion, src, dst, pid).unwrap_or(0);
                write_varint(w, mapped);
            }
            let hc = read_bool(r)?;
            write_bool(w, hc);
            if hc {
                copy_bytes(r, w, 4)?;
            }
            let ne = read_count(r, 1024)?;
            let mut effs_buf = Vec::new();
            let mut kept_ne = 0i32;
            let mut tmp = Vec::with_capacity(32);
            for _ in 0..ne {
                tmp.clear();
                if translate_potion_effect(r, &mut tmp, src, dst, next)? {
                    effs_buf.extend_from_slice(&tmp);
                    kept_ne += 1;
                }
            }
            write_varint(w, kept_ne);
            w.extend_from_slice(&effs_buf);
            let custom_name = if src >= ProtocolVersion::V1_21_2 {
                if read_bool(r)? { Some(read_str(r)?) } else { None }
            } else {
                None
            };
            if dst >= ProtocolVersion::V1_21_2 {
                write_bool(w, custom_name.is_some());
                if let Some(cn) = custom_name {
                    write_str(w, &cn);
                }
            }
        }
        "suspicious_stew_effects" => {
            let n = read_count(r, 256)?;
            let mut kept = Vec::with_capacity(bounded_cap(n, r.len(), 2));
            for _ in 0..n {
                let eff = read_varint(r)?;
                let dur = read_varint(r)?;
                if let Some(mapped) = maps.map_registry(RegistryKind::MobEffect, src, dst, eff) {
                    kept.push((mapped, dur));
                }
            }
            write_varint(w, kept.len() as i32);
            for (mapped, dur) in kept {
                write_varint(w, mapped);
                write_varint(w, dur);
            }
        }
        "writable_book_content" => {
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                copy_str(r, w)?;
                let hf = read_bool(r)?;
                write_bool(w, hf);
                if hf {
                    copy_str(r, w)?;
                }
            }
        }
        "written_book_content" => {
            copy_str(r, w)?;
            let hft = read_bool(r)?;
            write_bool(w, hft);
            if hft {
                copy_str(r, w)?;
            }
            copy_str(r, w)?;
            write_varint(w, read_varint(r)?);
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                crate::text::copy_text_nbt(r, w, src, dst)?;
                crate::text::copy_opt_text_nbt(r, w, src, dst)?;
            }
            write_bool(w, read_bool(r)?);
        }
        "trim" => {
            translate_trim_material_holder(r, w, src, dst, cfg)?;
            translate_trim_pattern_holder(r, w, src, dst, cfg)?;
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(r)?
            } else {
                true
            };
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(w, show);
            }
        }
        "provides_trim_material" => {
            // 1.21.5..=1.21.11: `EitherHolder<TrimMaterial>`; 26.1+: `Holder<TrimMaterial>`
            let src_either = src < ProtocolVersion::V26_1;
            let dst_either = dst < ProtocolVersion::V26_1;
            if src_either {
                let hh = read_bool(r)?;
                if hh {
                    if dst_either {
                        write_bool(w, true);
                    }
                    translate_trim_material_holder(r, w, src, dst, cfg)?;
                } else {
                    let key = read_str(r)?;
                    if dst_either {
                        write_bool(w, false);
                        write_str(w, &key);
                    } else {
                        let resolved = resolve_synced_key_id(maps, dst, "minecraft:trim_material", &key)
                            .map(|id| id + 1)
                            .unwrap_or(1);
                        write_varint(w, resolved);
                    }
                }
            } else {
                if dst_either {
                    write_bool(w, true);
                }
                translate_trim_material_holder(r, w, src, dst, cfg)?;
            }
        }
        "instrument" => {
            // 1.20.5..=1.21.4 & 26.1+: `Holder<Instrument>`; 1.21.5..=1.21.11: `EitherHolder<Instrument>`
            let src_either =
                src >= ProtocolVersion::V1_21_5 && src < ProtocolVersion::V26_1;
            let dst_either =
                dst >= ProtocolVersion::V1_21_5 && dst < ProtocolVersion::V26_1;
            if src_either {
                let hh = read_bool(r)?;
                if hh {
                    if dst_either {
                        write_bool(w, true);
                    }
                    translate_instrument_holder(r, w, src, dst, cfg)?;
                } else {
                    let s = read_str(r)?;
                    if dst_either {
                        write_bool(w, false);
                        write_str(w, &s);
                    } else {
                        let resolved = resolve_synced_key_id(maps, dst, "minecraft:instrument", &s)
                            .map(|id| id + 1)
                            .unwrap_or(1);
                        write_varint(w, resolved);
                    }
                }
            } else {
                if dst_either {
                    write_bool(w, true);
                }
                translate_instrument_holder(r, w, src, dst, cfg)?;
            }
        }
        "jukebox_playable" => {
            // 1.21..=1.21.11: `EitherHolder<JukeboxSong>` (+ `show_in_tooltip` in <=1.21.4);
            // 26.1+: `Holder<JukeboxSong>` (no `bool` prefix).
            let src_either = src < ProtocolVersion::V26_1;
            let dst_either = dst < ProtocolVersion::V26_1;
            if src_either {
                let hh = read_bool(r)?;
                if hh {
                    if dst_either {
                        write_bool(w, true);
                    }
                    translate_jukebox_holder(r, w, src, dst, cfg)?;
                } else {
                    let key = read_str(r)?;
                    if dst_either {
                        write_bool(w, false);
                        write_str(w, &key);
                    } else {
                        let resolved = resolve_synced_key_id(maps, dst, "minecraft:jukebox_song", &key)
                            .map(|id| id + 1)
                            .unwrap_or(1);
                        write_varint(w, resolved);
                    }
                }
            } else {
                if dst_either {
                    write_bool(w, true);
                }
                translate_jukebox_holder(r, w, src, dst, cfg)?;
            }
            let show = if src <= ProtocolVersion::V1_21_4 {
                read_bool(r)?
            } else {
                true
            };
            if dst <= ProtocolVersion::V1_21_4 {
                write_bool(w, show);
            }
        }
        "lodestone_tracker" => {
            let hg = read_bool(r)?;
            write_bool(w, hg);
            if hg {
                copy_str(r, w)?;
                copy_bytes(r, w, 8)?;
            }
            write_bool(w, read_bool(r)?);
        }
        "firework_explosion" => {
            copy_firework_explosion(r, w)?;
        }
        "fireworks" => {
            write_varint(w, read_varint(r)?);
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                copy_firework_explosion(r, w)?;
            }
        }
        "profile" => {
            translate_resolvable_profile(r, w, src, dst)?;
        }
        "banner_patterns" => {
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                let h = read_varint(r)?;
                let mapped_h = if h > 0 {
                    cfg.map_or(h, |c| c.map_dynamic("minecraft:banner_pattern", h - 1) + 1)
                } else {
                    0
                };
                write_varint(w, mapped_h);
                if h == 0 {
                    copy_str(r, w)?;
                    copy_str(r, w)?;
                }
                write_varint(w, read_varint(r)?);
            }
        }
        "pot_decorations" => {
            if src >= ProtocolVersion::V26_3 && dst >= ProtocolVersion::V26_3 {
                for _ in 0..4 {
                    translate_opt_template_or_slot_inner(r, w, src, dst, untrusted, next, cfg)?;
                }
            } else if src < ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_3 {
                let n = read_count(r, 64)?;
                write_varint(w, n as i32);
                for _ in 0..n {
                    let iid = read_varint(r)?;
                    if untrusted {
                        validate_untrusted_item_id(maps, src, iid)?;
                    }
                    let mapped = maps.map_registry(RegistryKind::Item, src, dst, iid).unwrap_or(1);
                    write_varint(w, mapped);
                }
            } else if src >= ProtocolVersion::V26_3 {
                let mut ids = Vec::with_capacity(4);
                let mut sink = Vec::new();
                for _ in 0..4 {
                    if read_bool(r)? {
                        let iid = read_varint(r)?;
                        let cnt = read_varint(r)?;
                        if untrusted {
                            validate_untrusted_item_id(maps, src, iid)?;
                            if !(1..=99).contains(&cnt) {
                                return Err(DecodeError::InvalidLength { len: cnt, max: 99 });
                            }
                        }
                        sink.clear();
                        translate_component_patch_inner(
                            r, &mut sink, src, dst, false, false, untrusted, next, cfg,
                        )?;
                        if let Some(m) = maps.map_registry(RegistryKind::Item, src, dst, iid) {
                            ids.push(m);
                        }
                    }
                }
                write_varint(w, ids.len() as i32);
                for id in ids {
                    write_varint(w, id);
                }
            } else {
                let n = read_count(r, 64)?;
                let mut ids = Vec::with_capacity(bounded_cap(n, r.len(), 1));
                for _ in 0..n {
                    let iid = read_varint(r)?;
                    if untrusted {
                        validate_untrusted_item_id(maps, src, iid)?;
                    }
                    ids.push(maps.map_registry(RegistryKind::Item, src, dst, iid).unwrap_or(1));
                }
                for i in 0..4 {
                    if let Some(&id) = ids.get(i) {
                        write_bool(w, true);
                        write_varint(w, id);
                        write_varint(w, 1);
                        write_varint(w, 0);
                        write_varint(w, 0);
                    } else {
                        write_bool(w, false);
                    }
                }
            }
        }
        "block_state" => {
            let n = read_count(r, 1024)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                copy_str(r, w)?;
                copy_str(r, w)?;
            }
        }
        "bees" => {
            let n = read_count(r, 256)?;
            write_varint(w, n as i32);
            for _ in 0..n {
                // 1.21.9+ switched BeeOccupant.entityData from CustomData (NBT) to TypedEntityData (EntityType + NBT).
                translate_typed_entity_data(r, w, src, dst, RegistryKind::EntityType, "minecraft:bee", maps)?;
                write_varint(w, read_varint(r)?);
                write_varint(w, read_varint(r)?);
            }
        }
        "sulfur_cube_content" => {
            translate_item_template_or_slot_inner(
                r,
                w,
                src,
                dst,
                SlotForm::ItemStackTemplate,
                SlotForm::ItemStackTemplate,
                untrusted,
                next,
                cfg,
            )?;
        }
        "break_sound" => {
            translate_sound_holder(r, w, src, dst)?;
        }
        "mob_visibility" => {
            translate_id_set(r, w, src, dst, Some(RegistryKind::EntityType))?;
            copy_bytes(r, w, 4)?;
        }
        "painting/variant" => {
            let h = read_varint(r)?;
            let mapped_h = if h > 0 {
                cfg.map_or(h, |c| c.map_dynamic("minecraft:painting_variant", h - 1) + 1)
            } else {
                0
            };
            write_varint(w, mapped_h);
            if h == 0 {
                write_varint(w, read_varint(r)?); // width
                write_varint(w, read_varint(r)?); // height
                copy_str(r, w)?; // asset_id
                crate::text::copy_opt_text_nbt(r, w, src, dst)?; // title
                crate::text::copy_opt_text_nbt(r, w, src, dst)?; // author
            }
        }
        "sign_text_front" | "sign_text_back" => {
            for _ in 0..4 {
                crate::text::copy_text_nbt(r, w, src, dst)?;
            }
            let has_filt = read_bool(r)?;
            write_bool(w, has_filt);
            if has_filt {
                for _ in 0..4 {
                    crate::text::copy_text_nbt(r, w, src, dst)?;
                }
            }
            write_varint(w, read_varint(r)?);
            write_bool(w, read_bool(r)?);
        }
        "compostable" => {
            copy_resolvable_i32(r, w)?;
        }
        "cooking_fuel" | "brewing_fuel" => {
            copy_resolvable_i32(r, w)?;
            copy_resolvable_f32(r, w)?;
        }
        other => {
            return Err(DecodeError::Other(format!(
                "beichen-via: unknown component `{other}` in {src}"
            )));
        }
    }
    Ok(false)
}

fn remap_item_predicate_id(
    raw: &str,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    maps: &ViaMappings,
) -> String {
    if raw.starts_with('#') || src == dst {
        return raw.to_owned();
    }
    let full = if raw.contains(':') {
        std::borrow::Cow::Borrowed(raw)
    } else {
        std::borrow::Cow::Owned(format!("minecraft:{raw}"))
    };
    maps.registry_id_by_name(RegistryKind::Item, src, &full)
        .and_then(|sid| maps.map_registry(RegistryKind::Item, src, dst, sid))
        .and_then(|did| maps.registry_name(RegistryKind::Item, dst, did))
        .map(str::to_owned)
        .unwrap_or_else(|| raw.to_owned())
}

/// Downgrade unknown newer `minecraft:map_decoration_type` identifiers inside
/// `minecraft:map_decorations` NBT (e.g. 26.3 explorer map icons or 1.21 `trial_chambers`)
/// to `"minecraft:target_x"` when `dst` does not know the decoration type.
fn translate_map_decorations_component(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    maps: &ViaMappings,
) -> WireResult<()> {
    if dst >= src {
        return copy_nbt(r, w);
    }
    let mut tag = read_nbt(r)?;
    if let mc_nbt::Tag::Compound(ref mut root) = tag {
        for (_k, v) in root.iter_mut() {
            if let mc_nbt::Tag::Compound(entry) = v
                && let Some(mc_nbt::Tag::String(ty)) = entry.get_mut("type")
            {
                let canon = if ty.contains(':') {
                    ty.clone()
                } else {
                    format!("minecraft:{ty}")
                };
                if maps
                    .registry_id_by_name(RegistryKind::MapDecorationType, dst, &canon)
                    .is_none()
                {
                    *ty = "minecraft:target_x".to_string();
                }
            }
        }
    }
    try_write_nbt(w, &tag)
}

fn translate_lock_component(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    maps: &ViaMappings,
) -> WireResult<()> {
    let src_pred = src >= ProtocolVersion::V1_21_2;
    let dst_pred = dst >= ProtocolVersion::V1_21_2;
    if src == dst {
        return copy_nbt(r, w);
    }
    let mut tag = read_nbt(r)?;
    match (src_pred, dst_pred) {
        (true, true) => {
            if let mc_nbt::Tag::Compound(ref mut c) = tag {
                if let Some(items_tag) = c.get_mut("items") {
                    match items_tag {
                        mc_nbt::Tag::String(s) => {
                            *s = remap_item_predicate_id(s, src, dst, maps);
                        }
                        mc_nbt::Tag::List(list) => {
                            for entry in list.iter_mut() {
                                if let mc_nbt::Tag::String(s) = entry {
                                    *s = remap_item_predicate_id(s, src, dst, maps);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(mc_nbt::Tag::Compound(comps)) = c.get_mut("components") {
                    if let Some(cname) = comps.get_mut("minecraft:custom_name") {
                        crate::text::translate_text_tag(cname, src, dst);
                    } else if let Some(cname) = comps.get_mut("custom_name") {
                        crate::text::translate_text_tag(cname, src, dst);
                    }
                }
            }
            try_write_nbt(w, &tag)
        }
        (false, false) => try_write_nbt(w, &tag),
        (false, true) => {
            // <=1.21.1 String key -> 1.21.2+ ItemPredicate compound
            let mut pred = mc_nbt::Compound::new();
            if let mc_nbt::Tag::String(key) = tag
                && !key.is_empty()
            {
                let mut comps = mc_nbt::Compound::new();
                if dst >= ProtocolVersion::V1_21_5 {
                    comps.put_str("minecraft:custom_name", key);
                } else {
                    let json = serde_json::to_string(&key).unwrap_or_else(|_| "\"\"".to_owned());
                    comps.put_str("minecraft:custom_name", json);
                }
                pred.insert("components", mc_nbt::Tag::Compound(comps));
            }
            try_write_nbt(w, &mc_nbt::Tag::Compound(pred))
        }
        (true, false) => {
            // 1.21.2+ ItemPredicate compound -> <=1.21.1 String key
            let mut extracted = String::new();
            if let mc_nbt::Tag::Compound(ref c) = tag
                && let Some(mc_nbt::Tag::Compound(comps)) = c.get("components")
                && let Some(cname) = comps
                    .get("minecraft:custom_name")
                    .or_else(|| comps.get("custom_name"))
            {
                match cname {
                    mc_nbt::Tag::String(s) => {
                        if src <= ProtocolVersion::V1_21_4 {
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(s) {
                                if let Some(plain) = val.as_str() {
                                    extracted = plain.to_owned();
                                } else if let Some(t) = val.get("text").and_then(|v| v.as_str()) {
                                    extracted = t.to_owned();
                                } else {
                                    extracted = s.clone();
                                }
                            } else {
                                extracted = s.clone();
                            }
                        } else {
                            extracted = s.clone();
                        }
                    }
                    mc_nbt::Tag::Compound(tc) => {
                        if let Some(t) = tc.get("text").and_then(|v| v.as_str()) {
                            extracted = t.to_owned();
                        }
                    }
                    _ => {}
                }
            }
            try_write_nbt(w, &mc_nbt::Tag::String(extracted))
        }
    }
}

fn translate_typed_entity_data(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    kind: RegistryKind,
    fallback_name: &str,
    maps: &ViaMappings,
) -> WireResult<()> {
    let src_typed = src >= ProtocolVersion::V1_21_9;
    let dst_typed = dst >= ProtocolVersion::V1_21_9;
    match (src_typed, dst_typed) {
        (true, true) => {
            let id = read_varint(r)?;
            let fallback_id = maps.registry_id_by_name(kind, dst, fallback_name).unwrap_or(0);
            let mapped = maps.map_registry(kind, src, dst, id).unwrap_or(fallback_id);
            write_varint(w, mapped);
            copy_nbt(r, w)
        }
        (false, false) => copy_nbt(r, w),
        (true, false) => {
            // 1.21.9+ TypedEntityData -> <=1.21.8 CustomData: inject `"id"` into NBT compound.
            let id = read_varint(r)?;
            let dst_name = maps
                .map_registry(kind, src, dst, id)
                .and_then(|did| maps.registry_name(kind, dst, did))
                .unwrap_or(fallback_name);
            let mut tag = read_nbt(r)?;
            if let mc_nbt::Tag::Compound(ref mut c) = tag
                && !c.contains_key("id")
            {
                c.put_str("id", dst_name);
            }
            try_write_nbt(w, &tag)
        }
        (false, true) => {
            // <=1.21.8 CustomData -> 1.21.9+ TypedEntityData: extract `"id"` into VarInt prefix.
            let mut tag = read_nbt(r)?;
            let raw_id = if let mc_nbt::Tag::Compound(ref mut c) = tag {
                c.remove("id").and_then(|t| t.as_str().map(str::to_owned))
            } else {
                None
            };
            let fallback_id = maps.registry_id_by_name(kind, dst, fallback_name).unwrap_or(0);
            let dst_id = raw_id
                .as_deref()
                .and_then(|nm| {
                    let full = if nm.contains(':') {
                        std::borrow::Cow::Borrowed(nm)
                    } else {
                        std::borrow::Cow::Owned(format!("minecraft:{nm}"))
                    };
                    maps.registry_id_by_name(kind, src, &full)
                        .and_then(|sid| maps.map_registry(kind, src, dst, sid))
                        .or_else(|| maps.registry_id_by_name(kind, dst, &full))
                })
                .unwrap_or(fallback_id);
            write_varint(w, dst_id);
            try_write_nbt(w, &tag)
        }
    }
}

fn copy_resolvable_i32(r: &mut &[u8], w: &mut Vec<u8>) -> WireResult<()> {
    let is_const = read_bool(r)?;
    write_bool(w, is_const);
    if is_const {
        copy_bytes(r, w, 4)?;
    } else {
        copy_str(r, w)?;
    }
    Ok(())
}

fn copy_resolvable_f32(r: &mut &[u8], w: &mut Vec<u8>) -> WireResult<()> {
    let is_const = read_bool(r)?;
    write_bool(w, is_const);
    if is_const {
        copy_bytes(r, w, 4)?;
    } else {
        copy_str(r, w)?;
    }
    Ok(())
}

fn copy_firework_explosion(r: &mut &[u8], w: &mut Vec<u8>) -> WireResult<()> {
    write_varint(w, read_varint(r)?);
    let nc = read_count(r, 65536)?;
    let nc_bytes = nc
        .checked_mul(4)
        .ok_or(DecodeError::InvalidLength { len: nc as i32, max: 65536 })?;
    write_varint(w, nc as i32);
    copy_bytes(r, w, nc_bytes)?;
    let nf = read_count(r, 65536)?;
    let nf_bytes = nf
        .checked_mul(4)
        .ok_or(DecodeError::InvalidLength { len: nf as i32, max: 65536 })?;
    write_varint(w, nf as i32);
    copy_bytes(r, w, nf_bytes)?;
    copy_bytes(r, w, 2)?;
    Ok(())
}

/// Translate one `MobEffectInstance`. Always consumes the full source wire entry;
/// returns `Ok(true)` if the `MobEffect` exists in `dst` and was written to `w`,
/// or `Ok(false)` if unmapped (so callers omit it instead of injecting `minecraft:speed` = ID 0).
fn translate_potion_effect(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) -> WireResult<bool> {
    let next = check_depth(depth)?;
    let maps = ViaMappings::global();
    let eid = read_varint(r)?;
    if let Some(mapped) = maps.map_registry(RegistryKind::MobEffect, src, dst, eid) {
        write_varint(w, mapped);
        copy_potion_detail(r, w, next)?;
        Ok(true)
    } else {
        let mut sink = Vec::new();
        copy_potion_detail(r, &mut sink, next)?;
        Ok(false)
    }
}

fn copy_potion_detail(r: &mut &[u8], w: &mut Vec<u8>, depth: usize) -> WireResult<()> {
    let next = check_depth(depth)?;
    write_varint(w, read_varint(r)?);
    write_varint(w, read_varint(r)?);
    copy_bytes(r, w, 3)?;
    let has_hidden = read_bool(r)?;
    write_bool(w, has_hidden);
    if has_hidden {
        copy_potion_detail(r, w, next)?;
    }
    Ok(())
}

fn translate_consume_effect(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    untrusted: bool,
    depth: usize,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    let ty = read_varint(r)?;
    write_varint(w, ty);
    match ty {
        0 => {
            let n = read_count(r, 1024)?;
            let mut effs_buf = Vec::new();
            let mut kept_n = 0i32;
            let mut tmp = Vec::with_capacity(32);
            for _ in 0..n {
                tmp.clear();
                if translate_potion_effect(r, &mut tmp, src, dst, next)? {
                    effs_buf.extend_from_slice(&tmp);
                    kept_n += 1;
                }
            }
            write_varint(w, kept_n);
            w.extend_from_slice(&effs_buf);
            let prob = read_f32(r)?;
            if untrusted && !unit_f32(prob) {
                return Err(DecodeError::Other(format!(
                    "Value must be within range [0.0;1.0]: {prob}"
                )));
            }
            prob.encode(w);
        }
        1 => translate_id_set(r, w, src, dst, Some(RegistryKind::MobEffect))?,
        2 => {}
        3 => {
            let diameter = read_f32(r)?;
            if untrusted && !positive_f32(diameter) {
                return Err(DecodeError::Other(format!(
                    "Value must be positive: {diameter}"
                )));
            }
            // 26.3 added `directional_particles: bool` (default true) to `TeleportRandomlyConsumeEffect`.
            let directional_particles = if src >= ProtocolVersion::V26_3 {
                read_bool(r)?
            } else {
                true
            };
            diameter.encode(w);
            if dst >= ProtocolVersion::V26_3 {
                write_bool(w, directional_particles);
            }
        }
        4 => translate_sound_holder(r, w, src, dst)?,
        _ => {}
    }
    Ok(())
}

fn read_damage_resistant_is_fire(r: &mut &[u8], src: ProtocolVersion) -> WireResult<bool> {
    if src >= ProtocolVersion::V26_1 {
        let tag_or_len = read_varint(r)?;
        if tag_or_len == 0 {
            let tag = read_str(r)?;
            Ok(tag == "minecraft:is_fire" || tag == "#minecraft:is_fire")
        } else {
            let count = tag_or_len
                .checked_sub(1)
                .filter(|&c| (0..=65536).contains(&c))
                .ok_or(DecodeError::InvalidLength { len: tag_or_len, max: 65536 })?;
            for _ in 0..count {
                let _ = read_varint(r)?;
            }
            Ok(false)
        }
    } else {
        let tag = read_str(r)?;
        Ok(tag == "minecraft:is_fire" || tag == "#minecraft:is_fire")
    }
}

fn translate_dynamic_id_set(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    reg_name: &str,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let tag_or_len = read_varint(r)?;
    if tag_or_len == 0 {
        write_varint(w, 0);
        copy_str(r, w)?;
    } else {
        let count_i32 = tag_or_len
            .checked_sub(1)
            .filter(|&c| (0..=65536).contains(&c))
            .ok_or(DecodeError::InvalidLength { len: tag_or_len, max: 65536 })?;
        let count = count_i32 as usize;
        write_varint(w, tag_or_len);
        for _ in 0..count {
            let id = read_varint(r)?;
            let mapped = cfg.map_or(id, |c| c.map_dynamic(reg_name, id));
            write_varint(w, mapped);
        }
    }
    Ok(())
}

fn translate_tag_or_holder_set(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    reg_name: &str,
    fallback_tag: &str,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let src_hs = src >= ProtocolVersion::V26_1;
    let dst_hs = dst >= ProtocolVersion::V26_1;
    match (src_hs, dst_hs) {
        (true, true) => translate_dynamic_id_set(r, w, reg_name, cfg),
        (false, false) => copy_str(r, w),
        (false, true) => {
            let raw = read_str(r)?;
            let tag = raw.strip_prefix('#').unwrap_or(&raw);
            write_varint(w, 0);
            write_str(w, tag);
            Ok(())
        }
        (true, false) => {
            let tag_or_len = read_varint(r)?;
            if tag_or_len == 0 {
                let raw = read_str(r)?;
                let tag = raw.strip_prefix('#').unwrap_or(&raw);
                write_str(w, tag);
            } else {
                let count = tag_or_len
                    .checked_sub(1)
                    .filter(|&c| (0..=65536).contains(&c))
                    .ok_or(DecodeError::InvalidLength { len: tag_or_len, max: 65536 })?;
                for _ in 0..count {
                    let _ = read_varint(r)?;
                }
                write_str(w, fallback_tag);
            }
            Ok(())
        }
    }
}

fn resolve_synced_key_id(
    maps: &ViaMappings,
    ver: ProtocolVersion,
    reg_name: &str,
    key: &str,
) -> Option<i32> {
    let spec = maps.synced_registry(ver, reg_name)?;
    let full = if key.contains(':') {
        std::borrow::Cow::Borrowed(key)
    } else {
        std::borrow::Cow::Owned(format!("minecraft:{key}"))
    };
    spec.entries
        .iter()
        .position(|(k, _)| k == full.as_ref())
        .map(|i| i as i32)
}

fn translate_jukebox_holder(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let h = read_varint(r)?;
    let mapped_h = if h > 0 {
        cfg.map_or(h, |c| c.map_dynamic("minecraft:jukebox_song", h - 1) + 1)
    } else {
        0
    };
    write_varint(w, mapped_h);
    if h == 0 {
        translate_sound_holder(r, w, src, dst)?;
        crate::text::copy_text_nbt(r, w, src, dst)?;
        copy_bytes(r, w, 4)?;
        write_varint(w, read_varint(r)?);
    }
    Ok(())
}

fn translate_trim_material_holder(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let h = read_varint(r)?;
    let mapped_h = if h > 0 {
        cfg.map_or(h, |c| c.map_dynamic("minecraft:trim_material", h - 1) + 1)
    } else {
        0
    };
    write_varint(w, mapped_h);
    if h == 0 {
        // 26.3 replaced `asset_name` + `override_armor_assets` with a single `palette_id: Identifier` + `description: Text`.
        let src_263 = src >= ProtocolVersion::V26_3;
        let dst_263 = dst >= ProtocolVersion::V26_3;
        let raw_id = read_str(r)?;
        let out_id = match (src_263, dst_263) {
            (true, false) => raw_id.rsplit('/').next().unwrap_or(&raw_id).to_owned(),
            (false, true) => {
                if raw_id.contains(':') {
                    raw_id
                } else {
                    format!("minecraft:trims/color_palettes/{raw_id}")
                }
            }
            _ => raw_id,
        };
        write_str(w, &out_id);
        let ing = if src <= ProtocolVersion::V1_21_4 {
            let src_ing = read_varint(r)?;
            ViaMappings::global()
                .map_registry(RegistryKind::Item, src, dst, src_ing)
                .unwrap_or(1)
        } else {
            1
        };
        if dst <= ProtocolVersion::V1_21_4 {
            write_varint(w, ing);
        }
        let model_idx = if src <= ProtocolVersion::V1_21_2 {
            read_f32(r)?
        } else {
            0.0f32
        };
        if dst <= ProtocolVersion::V1_21_2 {
            model_idx.encode(w);
        }
        let mut overrides: Vec<(String, String)> = Vec::new();
        if !src_263 {
            let n = read_count(r, 256)?;
            overrides.reserve(bounded_cap(n, r.len(), 2));
            for _ in 0..n {
                overrides.push((read_str(r)?, read_str(r)?));
            }
        }
        if !dst_263 {
            write_varint(w, overrides.len() as i32);
            for (k, v) in overrides {
                write_str(w, &k);
                write_str(w, &v);
            }
        }
        crate::text::copy_text_nbt(r, w, src, dst)?;
    }
    Ok(())
}

fn translate_trim_pattern_holder(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let h = read_varint(r)?;
    let mapped_h = if h > 0 {
        cfg.map_or(h, |c| c.map_dynamic("minecraft:trim_pattern", h - 1) + 1)
    } else {
        0
    };
    write_varint(w, mapped_h);
    if h == 0 {
        copy_str(r, w)?;
        let tpl = if src <= ProtocolVersion::V1_21_4 {
            let src_tpl = read_varint(r)?;
            ViaMappings::global()
                .map_registry(RegistryKind::Item, src, dst, src_tpl)
                .unwrap_or(1)
        } else {
            1
        };
        if dst <= ProtocolVersion::V1_21_4 {
            write_varint(w, tpl);
        }
        crate::text::copy_text_nbt(r, w, src, dst)?;
        write_bool(w, read_bool(r)?);
    }
    Ok(())
}

fn translate_instrument_holder(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let h = read_varint(r)?;
    let mapped_h = if h > 0 {
        cfg.map_or(h, |c| c.map_dynamic("minecraft:instrument", h - 1) + 1)
    } else {
        0
    };
    write_varint(w, mapped_h);
    if h == 0 {
        translate_sound_holder(r, w, src, dst)?;
        let use_dur_f32 = if src <= ProtocolVersion::V1_21 {
            read_varint(r)? as f32 / 20.0
        } else {
            read_f32(r)?
        };
        let range = read_f32(r)?;
        let mut desc = Vec::new();
        if src >= ProtocolVersion::V1_21_2 {
            crate::text::copy_text_nbt(r, &mut desc, src, dst)?;
        }
        if dst <= ProtocolVersion::V1_21 {
            write_varint(w, (use_dur_f32 * 20.0).round() as i32);
            range.encode(w);
        } else {
            use_dur_f32.encode(w);
            range.encode(w);
            if desc.is_empty() {
                try_write_nbt(w, &mc_nbt::Tag::String(String::new()))?;
            } else {
                w.extend_from_slice(&desc);
            }
        }
    }
    Ok(())
}

fn translate_block_predicate(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    untrusted: bool,
    depth: usize,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    let hb = read_bool(r)?;
    write_bool(w, hb);
    if hb {
        translate_id_set(r, w, src, dst, Some(RegistryKind::Block))?;
    }
    let hp = read_bool(r)?;
    write_bool(w, hp);
    if hp {
        let n = read_count(r, 256)?;
        write_varint(w, n as i32);
        for _ in 0..n {
            copy_str(r, w)?;
            let exact = read_bool(r)?;
            write_bool(w, exact);
            if exact {
                copy_str(r, w)?;
            } else {
                let min_v = if src >= ProtocolVersion::V26_3 {
                    if read_bool(r)? { Some(read_str(r)?) } else { None }
                } else {
                    Some(read_str(r)?)
                };
                let max_v = if src >= ProtocolVersion::V26_3 {
                    if read_bool(r)? { Some(read_str(r)?) } else { None }
                } else {
                    Some(read_str(r)?)
                };
                if dst >= ProtocolVersion::V26_3 {
                    write_bool(w, min_v.is_some());
                    if let Some(s) = min_v {
                        write_str(w, &s);
                    }
                    write_bool(w, max_v.is_some());
                    if let Some(s) = max_v {
                        write_str(w, &s);
                    }
                } else {
                    write_str(w, min_v.as_deref().unwrap_or(""));
                    write_str(w, max_v.as_deref().unwrap_or(""));
                }
            }
        }
    }
    copy_opt_nbt(r, w)?;
    if src >= ProtocolVersion::V1_21_5 {
        let mut dm = Vec::new();
        translate_exact_component_matcher_inner(r, &mut dm, src, dst, untrusted, next, None)?;
        let np = read_count(r, 512)?;
        let mut partials = Vec::with_capacity(bounded_cap(np, r.len(), 1));
        for _ in 0..np {
            partials.push(read_varint(r)?);
        }
        if dst >= ProtocolVersion::V1_21_5 {
            w.extend_from_slice(&dm);
            write_varint(w, partials.len() as i32);
            for p in partials {
                write_varint(w, p);
            }
        }
    } else if dst >= ProtocolVersion::V1_21_5 {
        write_varint(w, 0);
        write_varint(w, 0);
    }
    Ok(())
}

/// Translate `ResolvableProfile` (`1.21.9+`) <-> legacy `GameProfile` (`1.21.4..1.21.8`).
pub fn translate_resolvable_profile(
    r: &mut &[u8],
    w: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    if src >= ProtocolVersion::V1_21_9 {
        let kind = read_varint(r)?;
        let (name, uuid, props) = if kind == 1 {
            let u = read_uuid(r)?;
            let nm = read_str(r)?;
            let ps = read_profile_props(r)?;
            (Some(nm), Some(u), ps)
        } else {
            let nm = if read_bool(r)? { Some(read_str(r)?) } else { None };
            let u = if read_bool(r)? { Some(read_uuid(r)?) } else { None };
            let ps = read_profile_props(r)?;
            (nm, u, ps)
        };
        let body = if read_bool(r)? { Some(read_str(r)?) } else { None };
        let cape = if read_bool(r)? { Some(read_str(r)?) } else { None };
        let elytra = if read_bool(r)? { Some(read_str(r)?) } else { None };
        let model = if read_bool(r)? { Some(read_varint(r)?) } else { None };

        if dst >= ProtocolVersion::V1_21_9 {
            write_varint(w, kind);
            if kind == 1 {
                uuid.unwrap().encode(w);
                write_str(w, name.as_deref().unwrap_or(""));
            } else {
                write_bool(w, name.is_some());
                if let Some(nm) = &name {
                    write_str(w, nm);
                }
                write_bool(w, uuid.is_some());
                if let Some(u) = &uuid {
                    u.encode(w);
                }
            }
            write_profile_props(w, &props);
            for opt in [&body, &cape, &elytra] {
                write_bool(w, opt.is_some());
                if let Some(s) = opt {
                    write_str(w, s);
                }
            }
            write_bool(w, model.is_some());
            if let Some(m) = model {
                write_varint(w, m);
            }
        } else {
            let safe_name = name
                .as_deref()
                .filter(|nm| !nm.is_empty() && nm.chars().count() <= 16);
            write_bool(w, safe_name.is_some());
            if let Some(nm) = safe_name {
                write_str(w, nm);
            }
            write_bool(w, uuid.is_some());
            if let Some(u) = &uuid {
                u.encode(w);
            }
            write_profile_props(w, &props);
        }
    } else {
        let nm = if read_bool(r)? { Some(read_str(r)?) } else { None };
        let u = if read_bool(r)? { Some(read_uuid(r)?) } else { None };
        let ps = read_profile_props(r)?;
        if dst >= ProtocolVersion::V1_21_9 {
            if let (Some(s), Some(id)) = (&nm, &u)
                && !s.is_empty()
                && s.chars().count() <= 16
            {
                write_varint(w, 1); // complete (GameProfile: uuid, name, properties)
                id.encode(w);
                write_str(w, s);
            } else {
                write_varint(w, 0);
                write_bool(w, nm.is_some());
                if let Some(s) = &nm {
                    write_str(w, s);
                }
                write_bool(w, u.is_some());
                if let Some(id) = &u {
                    id.encode(w);
                }
            }
            write_profile_props(w, &ps);
            write_bool(w, false);
            write_bool(w, false);
            write_bool(w, false);
            write_bool(w, false);
        } else {
            write_bool(w, nm.is_some());
            if let Some(s) = &nm {
                write_str(w, s);
            }
            write_bool(w, u.is_some());
            if let Some(id) = &u {
                id.encode(w);
            }
            write_profile_props(w, &ps);
        }
    }
    Ok(())
}

fn read_profile_props(r: &mut &[u8]) -> WireResult<Vec<(String, String, Option<String>)>> {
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

fn write_profile_props(w: &mut Vec<u8>, props: &[(String, String, Option<String>)]) {
    write_varint(w, props.len() as i32);
    for (k, v, sig) in props {
        write_str(w, k);
        write_str(w, v);
        write_bool(w, sig.is_some());
        if let Some(s) = sig {
            write_str(w, s);
        }
    }
}

/// Translate `SlotDisplay` (recursive recipe preview item).
pub fn translate_slot_display(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_slot_display_inner(r, out, src, dst, 0, None)
}

/// Translate `SlotDisplay` with optional `ConfigState` for synced registry remapping.
pub fn translate_slot_display_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    translate_slot_display_inner(r, out, src, dst, 0, cfg.map(DynamicMapView::forward))
}

fn translate_slot_display_inner(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
    cfg: Option<DynamicMapView<'_>>,
) -> WireResult<()> {
    let next = check_depth(depth)?;
    let maps = ViaMappings::global();
    let ty = read_varint(r)?;
    let name = maps
        .registry_name(RegistryKind::SlotDisplay, src, ty)
        .unwrap_or("minecraft:empty");
    let short = name.strip_prefix("minecraft:").unwrap_or(name);

    let mapped_ty = maps.map_registry(RegistryKind::SlotDisplay, src, dst, ty);
    let dst_ty = mapped_ty.unwrap_or(0);

    match short {
        "empty" | "any_fuel" => {
            write_varint(out, dst_ty);
        }
        "item" => {
            let iid = read_varint(r)?;
            let mapped_item = maps.map_registry(RegistryKind::Item, src, dst, iid).unwrap_or(1);
            write_varint(out, dst_ty);
            write_varint(out, mapped_item);
        }
        "item_stack" => {
            write_varint(out, dst_ty);
            let sf = if src >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };
            let df = if dst >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };
            translate_item_template_or_slot_inner(r, out, src, dst, sf, df, false, next, cfg)?;
        }
        "tag" => {
            // 26.3 changed `TagSlotDisplay` from bare `TagKey` (String) to `HolderSet<Item>`!
            let src_hs = src >= ProtocolVersion::V26_3;
            let dst_hs = dst >= ProtocolVersion::V26_3;
            match (src_hs, dst_hs) {
                (false, false) => {
                    let tag = read_str(r)?;
                    write_varint(out, dst_ty);
                    write_str(out, &tag);
                }
                (true, true) => {
                    write_varint(out, dst_ty);
                    translate_id_set(r, out, src, dst, Some(RegistryKind::Item))?;
                }
                (false, true) => {
                    let tag = read_str(r)?;
                    write_varint(out, dst_ty);
                    write_varint(out, 0); // HolderSet::Named(tag)
                    write_str(out, &tag);
                }
                (true, false) => {
                    let tag_or_len = read_varint(r)?;
                    if tag_or_len == 0 {
                        let tag = read_str(r)?;
                        if tag.is_empty() {
                            write_varint(out, 0); // minecraft:empty
                        } else {
                            write_varint(out, dst_ty);
                            write_str(out, &tag);
                        }
                    } else {
                        let cnt_i32 = tag_or_len
                            .checked_sub(1)
                            .filter(|&c| (0..=65536).contains(&c))
                            .ok_or(DecodeError::InvalidLength {
                                len: tag_or_len,
                                max: 65536,
                            })?;
                        let cnt = cnt_i32 as usize;
                        let mut items = Vec::with_capacity(bounded_cap(cnt, r.len(), 1));
                        for _ in 0..cnt {
                            let iid = read_varint(r)?;
                            if let Some(m) = maps.map_registry(RegistryKind::Item, src, dst, iid) {
                                items.push(m);
                            }
                        }
                        if let (Some(comp_ty), Some(item_ty)) = (
                            maps.registry_id_by_name(RegistryKind::SlotDisplay, dst, "minecraft:composite"),
                            maps.registry_id_by_name(RegistryKind::SlotDisplay, dst, "minecraft:item"),
                        ) {
                            write_varint(out, comp_ty);
                            write_varint(out, items.len() as i32);
                            for iid in items {
                                write_varint(out, item_ty);
                                write_varint(out, iid);
                            }
                        } else {
                            // `minecraft:empty` takes 0 bytes; never write child entries onto fallback ID 0!
                            write_varint(out, 0);
                        }
                    }
                }
            }
        }
        "smithing_trim" => {
            let mut base = Vec::new();
            let mut mat = Vec::new();
            translate_slot_display_inner(r, &mut base, src, dst, next, cfg)?;
            translate_slot_display_inner(r, &mut mat, src, dst, next, cfg)?;
            if src <= ProtocolVersion::V1_21_4 {
                let mut pat = Vec::new();
                translate_slot_display_inner(r, &mut pat, src, dst, next, cfg)?;
                write_varint(out, dst_ty);
                out.extend_from_slice(&base);
                out.extend_from_slice(&mat);
                if dst <= ProtocolVersion::V1_21_4 {
                    out.extend_from_slice(&pat);
                } else {
                    write_varint(out, 1);
                }
            } else {
                let mut pat_holder = Vec::new();
                translate_trim_pattern_holder(r, &mut pat_holder, src, dst, cfg)?;
                write_varint(out, dst_ty);
                out.extend_from_slice(&base);
                out.extend_from_slice(&mat);
                if dst <= ProtocolVersion::V1_21_4 {
                    write_varint(out, 0);
                } else {
                    out.extend_from_slice(&pat_holder);
                }
            }
        }
        "with_remainder" => {
            write_varint(out, dst_ty);
            translate_slot_display_inner(r, out, src, dst, next, cfg)?;
            translate_slot_display_inner(r, out, src, dst, next, cfg)?;
        }
        "composite" => {
            let n = read_count(r, 4096)?;
            write_varint(out, dst_ty);
            write_varint(out, n as i32);
            for _ in 0..n {
                translate_slot_display_inner(r, out, src, dst, next, cfg)?;
            }
        }
        "dyed" => {
            let mut a = Vec::new();
            let mut b = Vec::new();
            translate_slot_display_inner(r, &mut a, src, dst, next, cfg)?;
            translate_slot_display_inner(r, &mut b, src, dst, next, cfg)?;
            if mapped_ty.is_some() {
                write_varint(out, dst_ty);
                out.extend_from_slice(&a);
                out.extend_from_slice(&b);
            } else {
                out.extend_from_slice(&b);
            }
        }
        "with_any_potion" => {
            let mut inner = Vec::new();
            translate_slot_display_inner(r, &mut inner, src, dst, next, cfg)?;
            if mapped_ty.is_some() {
                write_varint(out, dst_ty);
                out.extend_from_slice(&inner);
            } else {
                out.extend_from_slice(&inner);
            }
        }
        "only_with_component" => {
            let mut inner = Vec::new();
            translate_slot_display_inner(r, &mut inner, src, dst, next, cfg)?;
            let cid = read_varint(r)?;
            if let (Some(dt), Some(dcid)) = (
                mapped_ty,
                maps.map_registry(RegistryKind::DataComponentType, src, dst, cid),
            ) {
                write_varint(out, dt);
                out.extend_from_slice(&inner);
                write_varint(out, dcid);
            } else {
                out.extend_from_slice(&inner);
            }
        }
        _ => {
            write_varint(out, 0);
        }
    }
    Ok(())
}

/// Translate `RecipeDisplay` (`RecipeBookAdd`).
pub fn translate_recipe_display(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_recipe_display_with_cfg(r, out, src, dst, None)
}

/// Translate `RecipeDisplay` (`RecipeBookAdd`) with optional `ConfigState`.
pub fn translate_recipe_display_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    let ty = read_varint(r)?;
    write_varint(out, ty);
    match ty {
        0 => {
            let n = read_count(r, 4096)?;
            write_varint(out, n as i32);
            for _ in 0..n {
                translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
            }
            translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
            translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
        }
        1 => {
            write_varint(out, read_varint(r)?);
            write_varint(out, read_varint(r)?);
            let n = read_count(r, 4096)?;
            write_varint(out, n as i32);
            for _ in 0..n {
                translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
            }
            translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
            translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
        }
        2 => {
            for _ in 0..4 {
                translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
            }
            write_varint(out, read_varint(r)?);
            copy_bytes(r, out, 4)?;
        }
        3 => {
            for _ in 0..3 {
                translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
            }
        }
        4 => {
            for _ in 0..5 {
                translate_slot_display_with_cfg(r, out, src, dst, cfg)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Translate `MerchantOffers` (`ClientboundMerchantOffersPacket`) across 763..=777.
pub fn translate_merchant_offers(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_merchant_offers_with_cfg(r, out, src, dst, None)
}

/// Translate `MerchantOffers` with optional `ConfigState` for synced registry remapping.
pub fn translate_merchant_offers_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    write_varint(out, read_varint(r)?); // container_id
    let n = read_count(r, 1024)?;
    write_varint(out, n as i32);
    let src_comp = src.has_data_components();
    let dst_comp = dst.has_data_components();
    for _ in 0..n {
        match (src_comp, dst_comp) {
            (true, true) => {
                translate_item_cost(r, out, src, dst, cfg)?;
                translate_slot_with_cfg(r, out, src, dst, cfg)?;
                let has_b = read_bool(r)?;
                write_bool(out, has_b);
                if has_b {
                    translate_item_cost(r, out, src, dst, cfg)?;
                }
            }
            (false, false) => {
                translate_slot_with_cfg(r, out, src, dst, cfg)?;
                translate_slot_with_cfg(r, out, src, dst, cfg)?;
                translate_slot_with_cfg(r, out, src, dst, cfg)?;
            }
            (true, false) => {
                legacy_items::translate_item_cost_to_legacy(r, out, src, dst, cfg)?;
                translate_slot_with_cfg(r, out, src, dst, cfg)?;
                if read_bool(r)? {
                    legacy_items::translate_item_cost_to_legacy(r, out, src, dst, cfg)?;
                } else {
                    write_bool(out, false);
                }
            }
            (false, true) => {
                legacy_items::translate_legacy_to_item_cost(r, out, src, dst, false, cfg)?;
                translate_slot_with_cfg(r, out, src, dst, cfg)?;
                legacy_items::translate_legacy_to_item_cost(r, out, src, dst, true, cfg)?;
            }
        }
        copy_bytes(r, out, 1 + 4 + 4 + 4 + 4 + 4 + 4)?;
    }
    write_varint(out, read_varint(r)?);
    write_varint(out, read_varint(r)?);
    copy_bytes(r, out, 2)?;
    Ok(())
}

fn translate_item_cost(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let item_id = read_varint(r)?;
    let mapped = maps.map_registry(RegistryKind::Item, src, dst, item_id).unwrap_or(1);
    let count = read_varint(r)?;
    write_varint(out, mapped);
    write_varint(out, count);
    translate_exact_component_matcher_inner(
        r,
        out,
        src,
        dst,
        false,
        0,
        cfg.map(DynamicMapView::forward),
    )
}

#[cfg(test)]
mod potion_contents_tests {
    use super::*;
    use crate::mappings::ViaMappings;
    use mc_protocol::Encode;

    fn potion_slot(
        maps: &ViaMappings,
        ver: ProtocolVersion,
        potion: &str,
        color: Option<i32>,
        custom_name: Option<&str>,
    ) -> Vec<u8> {
        let item = maps
            .registry_id_by_name(RegistryKind::Item, ver, "minecraft:potion")
            .expect("potion item");
        let pc = maps
            .registry_id_by_name(RegistryKind::DataComponentType, ver, "minecraft:potion_contents")
            .expect("potion_contents component");
        let pid = maps
            .registry_id_by_name(RegistryKind::Potion, ver, potion)
            .expect("potion registry entry");
        let mut payload = Vec::new();
        write_bool(&mut payload, true);
        write_varint(&mut payload, pid);
        write_bool(&mut payload, color.is_some());
        if let Some(c) = color {
            c.encode(&mut payload);
        }
        write_varint(&mut payload, 0); // no custom effects
        write_bool(&mut payload, custom_name.is_some());
        if let Some(n) = custom_name {
            write_str(&mut payload, n);
        }
        let mut slot = Vec::new();
        write_varint(&mut slot, 1); // count
        write_varint(&mut slot, item);
        write_varint(&mut slot, 1); // 1 added
        write_varint(&mut slot, 0); // 0 removed
        write_varint(&mut slot, pc);
        slot.extend_from_slice(&payload);
        slot
    }

    fn read_potion_of(maps: &ViaMappings, ver: ProtocolVersion, slot: &[u8]) -> (String, Option<i32>, Option<String>) {
        let mut r = slot;
        assert_eq!(read_varint(&mut r).unwrap(), 1);
        let item = read_varint(&mut r).unwrap();
        assert_eq!(
            maps.registry_name(RegistryKind::Item, ver, item),
            Some("minecraft:potion")
        );
        assert_eq!(read_varint(&mut r).unwrap(), 1);
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        let cid = read_varint(&mut r).unwrap();
        assert_eq!(
            maps.registry_name(RegistryKind::DataComponentType, ver, cid),
            Some("minecraft:potion_contents")
        );
        assert!(read_bool(&mut r).unwrap());
        let pid = read_varint(&mut r).unwrap();
        let name = maps
            .registry_name(RegistryKind::Potion, ver, pid)
            .expect("potion name")
            .to_string();
        let color = if read_bool(&mut r).unwrap() { Some(read_i32(&mut r).unwrap()) } else { None };
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        let custom_name = if read_bool(&mut r).unwrap() { Some(read_str(&mut r).unwrap()) } else { None };
        assert!(r.is_empty(), "all slot bytes consumed");
        (name, color, custom_name)
    }

    /// Every potion registry entry maps by name from 26.4 to older clients; only
    /// the 26.4-only potions have no equivalent and fall back to water.
    #[test]
    fn potion_registry_ids_map_by_name_across_versions() {
        let maps = ViaMappings::global();
        for dst in [ProtocolVersion::V26_3, ProtocolVersion::V1_21_11] {
            for id in 0..maps.registry_len(RegistryKind::Potion, ProtocolVersion::V26_4) as i32 {
                let src_name = maps
                    .registry_name(RegistryKind::Potion, ProtocolVersion::V26_4, id)
                    .expect("26.4 potion name")
                    .to_string();
                let mapped = maps
                    .map_registry(RegistryKind::Potion, ProtocolVersion::V26_4, dst, id)
                    .expect("potion mapping");
                let dst_name = maps
                    .registry_name(RegistryKind::Potion, dst, mapped)
                    .expect("dst potion name");
                if src_name == "minecraft:freezing" || src_name == "minecraft:long_freezing" {
                    assert_eq!(dst_name, "minecraft:water", "{src_name} has no <=26.3 equivalent");
                } else {
                    assert_eq!(dst_name, src_name, "potion {src_name} (id {id}) changed name");
                    assert_eq!(mapped, id, "potion {src_name} (id {id}) moved on {dst}");
                }
            }
        }
    }

    /// `potion_contents` keeps its potion identity, color, and custom name across
    /// 26.4 -> 26.3/1.21.11 and back: distinct potions never collapse to water.
    #[test]
    fn potion_contents_roundtrip_26_4_to_older_clients() {
        let maps = ViaMappings::global();
        for dst in [ProtocolVersion::V26_3, ProtocolVersion::V1_21_11, ProtocolVersion::V26_1, ProtocolVersion::V1_21_4] {
            for potion in [
                "minecraft:water",
                "minecraft:swiftness",
                "minecraft:long_swiftness",
                "minecraft:strength",
                "minecraft:strong_healing",
                "minecraft:harming",
                "minecraft:slowness",
                "minecraft:turtle_master",
            ] {
                let slot_264 = potion_slot(&maps, ProtocolVersion::V26_4, potion, Some(0x123456), Some("Test"));
                let mut out = Vec::new();
                let mut r = slot_264.as_slice();
                translate_slot(&mut r, &mut out, ProtocolVersion::V26_4, dst).unwrap();
                assert!(r.is_empty());
                let (name, color, custom_name) = read_potion_of(&maps, dst, &out);
                assert_eq!(name, potion, "26.4 -> {dst} changed the potion");
                assert_eq!(color, Some(0x123456));
                assert_eq!(custom_name.as_deref(), Some("Test"));
                let mut back = Vec::new();
                let mut rb = out.as_slice();
                translate_slot(&mut rb, &mut back, dst, ProtocolVersion::V26_4).unwrap();
                assert!(rb.is_empty());
                let (name2, color2, custom_name2) = read_potion_of(&maps, ProtocolVersion::V26_4, &back);
                assert_eq!(name2, potion, "{dst} -> 26.4 changed the potion");
                assert_eq!(color2, Some(0x123456));
                assert_eq!(custom_name2.as_deref(), Some("Test"));
            }
        }
    }

    /// A 26.3/1.21.11 `ContainerClick` changed-slot hash for a potion stays
    /// intact (and its component id is remapped) on the way to 26.4.
    #[test]
    fn hashed_potion_slot_keeps_hash_and_remaps_component_ids() {
        let maps = ViaMappings::global();
        for src in [ProtocolVersion::V1_21_11, ProtocolVersion::V26_3] {
            let item = maps
                .registry_id_by_name(RegistryKind::Item, src, "minecraft:splash_potion")
                .expect("splash potion");
            let pc = maps
                .registry_id_by_name(RegistryKind::DataComponentType, src, "minecraft:potion_contents")
                .expect("potion_contents component");
            let mut hashed = Vec::new();
            write_bool(&mut hashed, true);
            write_varint(&mut hashed, item);
            write_varint(&mut hashed, 1); // count
            write_varint(&mut hashed, 1); // 1 added
            write_varint(&mut hashed, pc);
            0x0BAD_F00Di32.encode(&mut hashed);
            write_varint(&mut hashed, 0); // 0 removed

            let mut out = Vec::new();
            let mut r = hashed.as_slice();
            translate_hashed_slot(&mut r, &mut out, src, ProtocolVersion::V26_4).unwrap();
            assert!(r.is_empty());
            let mut rr = out.as_slice();
            assert!(read_bool(&mut rr).unwrap());
            let dst_item = read_varint(&mut rr).unwrap();
            assert_eq!(
                maps.registry_name(RegistryKind::Item, ProtocolVersion::V26_4, dst_item),
                Some("minecraft:splash_potion")
            );
            assert_eq!(read_varint(&mut rr).unwrap(), 1);
            assert_eq!(read_varint(&mut rr).unwrap(), 1);
            let dst_cid = read_varint(&mut rr).unwrap();
            assert_eq!(
                maps.registry_name(RegistryKind::DataComponentType, ProtocolVersion::V26_4, dst_cid),
                Some("minecraft:potion_contents")
            );
            assert_eq!(read_i32(&mut rr).unwrap(), 0x0BAD_F00Du32 as i32, "hash must be preserved");
            assert_eq!(read_varint(&mut rr).unwrap(), 0);
            assert!(rr.is_empty());
        }
    }
}
