//! Low-level wire primitives shared across `beichen-via` translators.

use mc_nbt::Tag;
use mc_protocol::{Decode, DecodeError, Encode, VarInt, VarLong};
use uuid::Uuid;

pub type Vec3d = [f64; 3];

pub type WireResult<T> = Result<T, DecodeError>;

/// Maximum initial `Vec::with_capacity` pre-allocation from untrusted wire counts.
pub(crate) const MAX_INITIAL_CAP: usize = 4096;

/// Read a non-negative wire list length `0..=max`, rejecting negative or oversized counts.
#[inline]
pub(crate) fn read_count(r: &mut &[u8], max: i32) -> WireResult<usize> {
    let n = read_varint(r)?;
    if n < 0 || n > max {
        return Err(DecodeError::InvalidLength { len: n, max });
    }
    Ok(n as usize)
}

/// Safe initial `Vec::with_capacity` bound capped by remaining wire bytes and [`MAX_INITIAL_CAP`].
#[inline]
pub(crate) fn bounded_cap(n: usize, remaining: usize, min_elem_bytes: usize) -> usize {
    let by_wire = if min_elem_bytes <= 1 {
        remaining
    } else {
        remaining / min_elem_bytes
    };
    n.min(by_wire).min(MAX_INITIAL_CAP)
}

#[inline]
pub fn read_varint(r: &mut &[u8]) -> WireResult<i32> {
    Ok(VarInt::decode(r)?.0)
}

#[inline]
pub fn write_varint(out: &mut Vec<u8>, v: i32) {
    VarInt(v).encode(out);
}

#[inline]
pub fn read_varlong(r: &mut &[u8]) -> WireResult<i64> {
    Ok(VarLong::decode(r)?.0)
}

#[inline]
pub fn write_varlong(out: &mut Vec<u8>, v: i64) {
    VarLong(v).encode(out);
}

#[inline]
pub fn read_bool(r: &mut &[u8]) -> WireResult<bool> {
    bool::decode(r)
}

#[inline]
pub fn write_bool(out: &mut Vec<u8>, v: bool) {
    v.encode(out);
}

#[inline]
pub fn read_u8(r: &mut &[u8]) -> WireResult<u8> {
    u8::decode(r)
}

#[inline]
pub fn read_i8(r: &mut &[u8]) -> WireResult<i8> {
    i8::decode(r)
}

#[inline]
pub fn read_i16(r: &mut &[u8]) -> WireResult<i16> {
    i16::decode(r)
}

#[inline]
pub fn read_i32(r: &mut &[u8]) -> WireResult<i32> {
    i32::decode(r)
}

#[inline]
pub fn read_i64(r: &mut &[u8]) -> WireResult<i64> {
    i64::decode(r)
}

#[inline]
pub fn read_f32(r: &mut &[u8]) -> WireResult<f32> {
    f32::decode(r)
}

#[inline]
pub fn read_f64(r: &mut &[u8]) -> WireResult<f64> {
    f64::decode(r)
}

#[inline]
pub fn read_uuid(r: &mut &[u8]) -> WireResult<Uuid> {
    Uuid::decode(r)
}

#[inline]
pub fn read_str(r: &mut &[u8]) -> WireResult<String> {
    mc_protocol::read_utf8(r, 32767)
}

#[inline]
pub fn read_str_max(r: &mut &[u8], max_chars: usize) -> WireResult<String> {
    mc_protocol::read_utf8(r, max_chars)
}

#[inline]
pub fn write_str(out: &mut Vec<u8>, s: &str) {
    mc_protocol::write_utf8(out, s, 32767);
}

#[inline]
pub fn write_str_max(out: &mut Vec<u8>, s: &str, max_chars: usize) {
    mc_protocol::write_utf8(out, s, max_chars);
}

/// Copy a VarInt-prefixed UTF-8 string up to `max_chars` verbatim.
#[inline]
pub fn copy_str_max(r: &mut &[u8], out: &mut Vec<u8>, max_chars: usize) -> WireResult<()> {
    let s = read_str_max(r, max_chars)?;
    write_str_max(out, &s, max_chars);
    Ok(())
}

#[inline]
pub fn read_bytes<'a>(r: &mut &'a [u8], n: usize) -> WireResult<&'a [u8]> {
    mc_protocol::take(r, n)
}

#[inline]
pub fn read_byte_array<'a>(r: &mut &'a [u8]) -> WireResult<&'a [u8]> {
    let n = read_varint(r)?;
    if !(0..=8_388_608).contains(&n) {
        return Err(DecodeError::InvalidLength { len: n, max: 8_388_608 });
    }
    mc_protocol::take(r, n as usize)
}

#[inline]
pub fn write_byte_array(out: &mut Vec<u8>, bytes: &[u8]) {
    write_varint(out, bytes.len() as i32);
    out.extend_from_slice(bytes);
}

/// Read an anonymous network NBT tag (1.20.2+ nameless root tag).
pub fn read_nbt(r: &mut &[u8]) -> WireResult<Tag> {
    let mut cur = *r;
    let tag = mc_nbt::read_network(&mut cur).map_err(|e| DecodeError::Nbt(e.to_string()))?;
    *r = cur;
    Ok(tag)
}

/// Read a wire NBT tag using `ver`'s exact framing:
/// - `1.20.1` (`763`): named root tag (`0x00` for null, else `tag_id + MUTF-8 name + payload`)
/// - `1.20.2+` (`764+`): anonymous/nameless network NBT (`0x00` for null, else `tag_id + payload`)
pub fn read_nbt_ver(r: &mut &[u8], ver: crate::ProtocolVersion) -> WireResult<Tag> {
    if ver.has_nameless_nbt() {
        read_nbt(r)
    } else {
        let mut cur = *r;
        let mut acc = mc_nbt::Accounter::default_quota();
        let (_name, tag) = mc_nbt::binary::read_named_with(&mut cur, &mut acc)
            .map_err(|e| DecodeError::Nbt(e.to_string()))?;
        *r = cur;
        Ok(tag)
    }
}

/// Write an anonymous network NBT tag, rolling back partial bytes on failure.
pub fn try_write_nbt(out: &mut Vec<u8>, tag: &Tag) -> WireResult<()> {
    let start = out.len();
    if let Err(e) = mc_nbt::write_network(tag, out) {
        out.truncate(start);
        return Err(DecodeError::Nbt(e.to_string()));
    }
    Ok(())
}

/// Write a wire NBT tag using `ver`'s exact framing (named empty root for `763`, nameless for `764+`).
pub fn try_write_nbt_ver(
    out: &mut Vec<u8>,
    tag: &Tag,
    ver: crate::ProtocolVersion,
) -> WireResult<()> {
    if ver.has_nameless_nbt() {
        return try_write_nbt(out, tag);
    }
    let start = out.len();
    let res = match tag {
        Tag::End => {
            out.push(0x00);
            Ok(())
        }
        Tag::Compound(c) => mc_nbt::write_named("", c, out),
        other => {
            // Rare non-compound root in legacy named form: tag_id + empty MUTF-8 name (0x00 0x00) + payload
            let mut tmp = Vec::new();
            mc_nbt::write_network(other, &mut tmp).map(|()| {
                if let Some((&id, payload)) = tmp.split_first() {
                    out.push(id);
                    out.extend_from_slice(&[0x00, 0x00]);
                    out.extend_from_slice(payload);
                }
            })
        }
    };
    if let Err(e) = res {
        out.truncate(start);
        return Err(DecodeError::Nbt(e.to_string()));
    }
    Ok(())
}

/// Copy one wire NBT tag from `src` framing to `dst` framing (zero-alloc when both use the same framing).
pub fn copy_nbt_ver(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: crate::ProtocolVersion,
    dst: crate::ProtocolVersion,
) -> WireResult<()> {
    if src.has_nameless_nbt() == dst.has_nameless_nbt() {
        let start = *r;
        let _ = read_nbt_ver(r, src)?;
        let consumed = start.len() - r.len();
        out.extend_from_slice(&start[..consumed]);
        Ok(())
    } else {
        let tag = read_nbt_ver(r, src)?;
        try_write_nbt_ver(out, &tag, dst)
    }
}

/// Write an anonymous network NBT tag (infallible convenience wrapper that rolls back
/// partial bytes and logs a warning if encoding fails; fallible translators should prefer
/// [`try_write_nbt`]).
pub fn write_nbt(out: &mut Vec<u8>, tag: &Tag) {
    if let Err(e) = try_write_nbt(out, tag) {
        tracing::warn!(error = %e, "write_nbt failed; rolled back partial NBT bytes");
    }
}

/// Skip/copy one anonymous network NBT tag directly to `out`.
pub fn copy_nbt(r: &mut &[u8], out: &mut Vec<u8>) -> WireResult<()> {
    let start = *r;
    let _ = read_nbt(r)?;
    let consumed = start.len() - r.len();
    out.extend_from_slice(&start[..consumed]);
    Ok(())
}

/// Copy one `Option<Tag>` (bool + anonymous NBT) verbatim.
pub fn copy_opt_nbt(r: &mut &[u8], out: &mut Vec<u8>) -> WireResult<()> {
    let present = read_bool(r)?;
    write_bool(out, present);
    if present {
        copy_nbt(r, out)?;
    }
    Ok(())
}

/// Copy a VarInt-prefixed string verbatim.
pub fn copy_str(r: &mut &[u8], out: &mut Vec<u8>) -> WireResult<()> {
    let s = read_str(r)?;
    write_str(out, &s);
    Ok(())
}

/// Copy `n` raw bytes.
pub fn copy_bytes(r: &mut &[u8], out: &mut Vec<u8>, n: usize) -> WireResult<()> {
    let b = read_bytes(r, n)?;
    out.extend_from_slice(b);
    Ok(())
}

/// Copy a VarInt-prefixed byte array.
pub fn copy_byte_array(r: &mut &[u8], out: &mut Vec<u8>) -> WireResult<()> {
    let b = read_byte_array(r)?;
    write_byte_array(out, b);
    Ok(())
}

/// Read `BitSet` in `1.21.4..26.2` format (`VarInt long_count | i64[]`) into `Vec<u64>`.
pub fn read_bitset_longs(r: &mut &[u8]) -> WireResult<Vec<u64>> {
    let n = read_varint(r)?;
    if n < 0 || n as usize > r.len() / 8 {
        return Err(DecodeError::InvalidLength { len: n, max: (r.len() / 8) as i32 });
    }
    let mut words = Vec::with_capacity(bounded_cap(n as usize, r.len(), 8));
    for _ in 0..n {
        words.push(read_i64(r)? as u64);
    }
    Ok(words)
}

/// Write `BitSet` in `1.21.4..26.2` format (`VarInt long_count | i64[]`).
pub fn write_bitset_longs(out: &mut Vec<u8>, words: &[u64]) {
    let mut len = words.len();
    while len > 0 && words[len - 1] == 0 {
        len -= 1;
    }
    write_varint(out, len as i32);
    for &w in &words[..len] {
        (w as i64).encode(out);
    }
}

/// Read `BitSet` in `26.3` format (`VarInt byte_count | little-endian bytes`) into `Vec<u64>`.
pub fn read_bitset_bytes(r: &mut &[u8]) -> WireResult<Vec<u64>> {
    let bytes = read_byte_array(r)?;
    let mut words = vec![0u64; bytes.len().div_ceil(8)];
    for (i, &b) in bytes.iter().enumerate() {
        words[i >> 3] |= (b as u64) << ((i & 7) * 8);
    }
    Ok(words)
}

/// Write `BitSet` in `26.3` format (`VarInt byte_count | little-endian bytes`, trailing zero bytes trimmed).
pub fn write_bitset_bytes(out: &mut Vec<u8>, words: &[u64]) {
    let mut bytes = Vec::with_capacity(words.len() * 8);
    for &w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    write_byte_array(out, &bytes);
}

const LP_DATA_BITS_MASK: i64 = 0x7fff;
const LP_MAX_QUANTIZED: f64 = 32766.0;
const LP_ABS_MAX: f64 = 1.717_986_918_3e10;
const LP_ABS_MIN: f64 = 3.051_944_088_384_301e-5;

pub fn read_lp_vec3(r: &mut &[u8]) -> WireResult<Vec3d> {
    let lowest = read_u8(r)? as i64;
    if lowest == 0 {
        return Ok([0.0, 0.0, 0.0]);
    }
    let middle = read_u8(r)? as i64;
    let highest = u32::decode(r)? as i64;
    let buffer = (highest << 16) | (middle << 8) | lowest;
    let mut scale = lowest & 3;
    if lowest & 4 == 4 {
        scale |= (read_varint(r)? as i64 & 0xffff_ffff) << 2;
    }
    let unpack = |bits: i64| -> f64 {
        let clamped = (bits & LP_DATA_BITS_MASK).min(LP_MAX_QUANTIZED as i64) as f64;
        (clamped * 2.0 / LP_MAX_QUANTIZED - 1.0) * (scale as f64)
    };
    Ok([unpack(buffer >> 3), unpack(buffer >> 18), unpack(buffer >> 33)])
}

pub fn write_lp_vec3(out: &mut Vec<u8>, v: Vec3d) {
    let sanitize = |c: f64| if c.is_nan() { 0.0 } else { c.clamp(-LP_ABS_MAX, LP_ABS_MAX) };
    let x = sanitize(v[0]);
    let y = sanitize(v[1]);
    let z = sanitize(v[2]);
    let chessboard = x.abs().max(y.abs()).max(z.abs());
    if chessboard < LP_ABS_MIN {
        out.push(0);
        return;
    }
    let scale = chessboard.ceil() as i64;
    let partial = (scale & 3) != scale;
    let markers: i64 = if partial { (scale & 3) | 4 } else { scale };
    let pack = |c: f64| -> i64 { ((c * 0.5 + 0.5) * LP_MAX_QUANTIZED).round() as i64 };
    let buffer: i64 = markers
        | (pack(x / scale as f64) << 3)
        | (pack(y / scale as f64) << 18)
        | (pack(z / scale as f64) << 33);
    out.push(buffer as u8);
    out.push((buffer >> 8) as u8);
    out.extend_from_slice(&((buffer >> 16) as u32).to_be_bytes());
    if partial {
        write_varint(out, (scale >> 2) as i32);
    }
}

/// Convert legacy velocity `vec3i16` (units of `1/8000` blocks/tick) to `Vec3d`.
#[inline]
pub fn read_vec3i16_velocity(r: &mut &[u8]) -> WireResult<Vec3d> {
    let vx = read_i16(r)?;
    let vy = read_i16(r)?;
    let vz = read_i16(r)?;
    Ok([vx as f64 / 8000.0, vy as f64 / 8000.0, vz as f64 / 8000.0])
}

/// Convert `Vec3d` velocity to legacy `vec3i16` (clamped to `[-3.9, 3.9]` * 8000).
#[inline]
pub fn write_vec3i16_velocity(out: &mut Vec<u8>, v: Vec3d) {
    let clamp = |c: f64| -> i16 { (c.clamp(-3.9, 3.9) * 8000.0).round() as i16 };
    clamp(v[0]).encode(out);
    clamp(v[1]).encode(out);
    clamp(v[2]).encode(out);
}

/// Remap a vanilla inline `SoundEvent` identifier from `src` to `dst` when `src != dst`,
/// preserving custom/resource-pack sound namespaces and unknown identifiers untouched.
pub fn remap_inline_sound_name<'a>(
    name: &'a str,
    src: crate::ProtocolVersion,
    dst: crate::ProtocolVersion,
) -> std::borrow::Cow<'a, str> {
    if src == dst {
        return std::borrow::Cow::Borrowed(name);
    }
    let canon = if name.contains(':') {
        if !name.starts_with("minecraft:") {
            return std::borrow::Cow::Borrowed(name);
        }
        std::borrow::Cow::Borrowed(name)
    } else {
        std::borrow::Cow::Owned(format!("minecraft:{name}"))
    };
    let maps = crate::ViaMappings::global();
    if let Some(sid) = maps.registry_id_by_name(crate::RegistryKind::SoundEvent, src, &canon)
        && let Some(did) = maps.map_registry(crate::RegistryKind::SoundEvent, src, dst, sid)
        && let Some(dst_name) = maps.registry_name(crate::RegistryKind::SoundEvent, dst, did)
    {
        return std::borrow::Cow::Owned(dst_name.to_owned());
    }
    std::borrow::Cow::Borrowed(name)
}

/// Write a `SoundEvent` holder as a compact `Holder::Reference` (`VarInt(id + 1)`) when `name`
/// exists in `dst`'s `minecraft:sound_event` registry, falling back to an inline `SoundEvent`
/// (`VarInt(0) + Identifier + has_fixed_range=false`) only if unresolved.
///
/// Returns `true` when emitted as a registry reference, `false` when emitted inline.
pub fn write_sound_holder_named_or_inline(
    out: &mut Vec<u8>,
    dst: crate::ProtocolVersion,
    name: &str,
) -> bool {
    let canon = if name.contains(':') {
        std::borrow::Cow::Borrowed(name)
    } else {
        std::borrow::Cow::Owned(format!("minecraft:{name}"))
    };
    let maps = crate::ViaMappings::global();
    if let Some(id) = maps.registry_id_by_name(crate::RegistryKind::SoundEvent, dst, &canon)
        && let Some(wire) = id.checked_add(1).filter(|&v| v > 0)
    {
        write_varint(out, wire);
        return true;
    }
    write_varint(out, 0);
    write_str(out, name);
    write_bool(out, false);
    false
}

/// Copy a `SoundEvent` holder (`VarInt id_plus_1`; if `0`, inline `Identifier + Option<f32>`),
/// remapping the registry ID when `id_plus_1 > 0` and remapping vanilla inline identifiers.
/// Vanilla inline sounds without a `fixed_range` are promoted to `Holder::Reference` when present
/// in `dst`'s sound registry for compact wire encoding and older client decoder compatibility.
///
/// Returns `Ok(true)` if a sound was written to `out`, or `Ok(false)` if the source sound ID
/// has no mapping in `dst` (callers for standalone sound packets should drop the packet instead
/// of emitting ID `0` = `minecraft:entity.allay.ambient_with_item`).
pub fn try_translate_sound_holder(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: crate::ProtocolVersion,
    dst: crate::ProtocolVersion,
) -> WireResult<bool> {
    let raw = read_varint(r)?;
    if raw == 0 {
        let name = read_str(r)?;
        let mapped = remap_inline_sound_name(&name, src, dst);
        let has_range = read_bool(r)?;
        if has_range {
            write_varint(out, 0);
            write_str(out, &mapped);
            write_bool(out, true);
            copy_bytes(r, out, 4)?;
        } else {
            let canon = if mapped.contains(':') {
                std::borrow::Cow::Borrowed(mapped.as_ref())
            } else {
                std::borrow::Cow::Owned(format!("minecraft:{mapped}"))
            };
            if canon.starts_with("minecraft:") {
                write_sound_holder_named_or_inline(out, dst, &canon);
            } else {
                write_varint(out, 0);
                write_str(out, &mapped);
                write_bool(out, false);
            }
        }
        return Ok(true);
    }
    let id = raw
        .checked_sub(1)
        .filter(|&v| v >= 0)
        .ok_or(DecodeError::InvalidLength { len: raw, max: i32::MAX })?;
    let maps = crate::ViaMappings::global();
    if let Some(mapped) = maps.map_registry(crate::RegistryKind::SoundEvent, src, dst, id) {
        let wire = mapped
            .checked_add(1)
            .filter(|&v| v > 0)
            .ok_or(DecodeError::InvalidLength { len: mapped, max: i32::MAX - 1 })?;
        write_varint(out, wire);
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Copy a `SoundEvent` holder inside an embedded struct where a valid wire value must be written.
/// Unmapped sounds fall back to a silent inline `minecraft:intentionally_empty` sound (NEVER ID `0`).
pub fn translate_sound_holder(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: crate::ProtocolVersion,
    dst: crate::ProtocolVersion,
) -> WireResult<()> {
    if !try_translate_sound_holder(r, out, src, dst)? {
        write_varint(out, 0);
        write_str(out, "minecraft:intentionally_empty");
        write_bool(out, false);
    }
    Ok(())
}

/// Copy a `HolderSet` (IDSet): `VarInt type`; if `0` -> tag `Identifier`; else `type - 1` VarInt IDs remapped by `kind`.
pub fn translate_id_set(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: crate::ProtocolVersion,
    dst: crate::ProtocolVersion,
    kind: Option<crate::RegistryKind>,
) -> WireResult<()> {
    let tag_or_len = read_varint(r)?;
    if tag_or_len == 0 {
        write_varint(out, 0);
        copy_str(r, out)?;
    } else {
        let count_i32 = tag_or_len
            .checked_sub(1)
            .filter(|&c| (0..=65536).contains(&c))
            .ok_or(DecodeError::InvalidLength { len: tag_or_len, max: 65536 })?;
        let count = count_i32 as usize;
        let maps = crate::ViaMappings::global();
        let mut mapped = Vec::with_capacity(bounded_cap(count, r.len(), 1));
        for _ in 0..count {
            let id = read_varint(r)?;
            if let Some(k) = kind {
                if let Some(m) = maps.map_registry(k, src, dst, id) {
                    mapped.push(m);
                }
            } else {
                mapped.push(id);
            }
        }
        let wire_len = i32::try_from(mapped.len())
            .ok()
            .and_then(|v| v.checked_add(1))
            .ok_or(DecodeError::InvalidLength { len: i32::MAX, max: 65536 })?;
        write_varint(out, wire_len);
        for id in mapped {
            write_varint(out, id);
        }
    }
    Ok(())
}
