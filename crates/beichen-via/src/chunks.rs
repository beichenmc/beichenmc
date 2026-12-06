//! Chunk, light, biome, and block packet translators for protocols 763..=777.
//!
//! Handles every wire difference across `1.20.1..=26.3`:
//! - Heightmaps: `1.20.1` named NBT <-> `1.20.2..=1.21.4` anonymous NBT <-> `1.21.5+` structured list
//! - `PalettedContainer`: `1.20.1..=1.21.4` `VarInt long_count` prefix <-> `1.21.5+` omitted count
//! - Block states (SingleValued, Indirect palette, and Direct 15-bit packed u64s)
//! - Biomes (SingleValued, Indirect palette, and Direct 6-bit packed u64s) with dynamic ID map
//! - Block entities (`block_entity_type` ID remap + named/nameless NBT framing)
//! - Light masks: `1.20.1..=26.2` `BitSet` long-array <-> `26.3` `BitSet` byte-array

use mc_nbt::{Compound, Tag};
use mc_protocol::{DecodeError, Encode};

use crate::generated::{ProtocolVersion, RegistryKind};
use crate::mappings::ViaMappings;
use crate::wire::*;

const HEIGHTMAP_NAMES: [(i32, &str); 6] = [
    (0, "WORLD_SURFACE_WG"),
    (1, "WORLD_SURFACE"),
    (2, "OCEAN_FLOOR_WG"),
    (3, "OCEAN_FLOOR"),
    (4, "MOTION_BLOCKING"),
    (5, "MOTION_BLOCKING_NO_LEAVES"),
];

fn heightmap_id_to_name(id: i32) -> &'static str {
    HEIGHTMAP_NAMES
        .iter()
        .find(|&&(k, _)| k == id)
        .map(|&(_, v)| v)
        .unwrap_or("MOTION_BLOCKING")
}

fn heightmap_name_to_id(name: &str) -> Option<i32> {
    HEIGHTMAP_NAMES
        .iter()
        .find(|&&(_, v)| v == name)
        .map(|&(k, _)| k)
}

/// Translate `ClientboundLevelChunkWithLightPacket` body (`x: i32 | z: i32 | heightmaps | chunk_data | block_entities | light_data`).
pub fn translate_level_chunk_with_light(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    section_count: usize,
    biome_map: &[i32],
) -> WireResult<()> {
    // Chunk X, Z
    copy_bytes(r, out, 8)?;

    // 1. Heightmaps
    translate_heightmaps(r, out, src, dst)?;

    // 2. Chunk sections buffer (`ByteArray`)
    let chunk_bytes = read_byte_array(r)?;
    let mut chunk_out = Vec::with_capacity(chunk_bytes.len() + 64);
    translate_chunk_sections(chunk_bytes, &mut chunk_out, src, dst, section_count, biome_map)?;
    write_byte_array(out, &chunk_out);

    // 3. Block entities
    let maps = ViaMappings::global();
    let be_count = read_count(r, 65536)?;
    let mut kept_bes: Vec<(u8, i16, i32, Vec<u8>)> =
        Vec::with_capacity(bounded_cap(be_count, r.len(), 5));
    for _ in 0..be_count {
        let packed_xz = read_u8(r)?;
        let y = read_i16(r)?;
        let be_type = read_varint(r)?;
        let mut nbt_bytes = Vec::new();
        copy_nbt_ver(r, &mut nbt_bytes, src, dst)?;
        if let Some(mapped_type) = maps.map_registry(RegistryKind::BlockEntityType, src, dst, be_type) {
            kept_bes.push((packed_xz, y, mapped_type, nbt_bytes));
        }
    }
    write_varint(out, kept_bes.len() as i32);
    for (xz, y, ty, nbt_bytes) in kept_bes {
        xz.encode(out);
        y.encode(out);
        write_varint(out, ty);
        out.extend_from_slice(&nbt_bytes);
    }

    // 4. Light data (4 BitSets + sky updates + block updates)
    translate_light_data(r, out, src, dst)
}

fn translate_heightmaps(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let src_nbt = src <= ProtocolVersion::V1_21_4;
    let dst_nbt = dst <= ProtocolVersion::V1_21_4;
    match (src_nbt, dst_nbt) {
        (true, true) => copy_nbt_ver(r, out, src, dst),
        (false, false) => {
            let count = read_count(r, 64)?;
            write_varint(out, count as i32);
            for _ in 0..count {
                write_varint(out, read_varint(r)?);
                let n = read_count(r, 4096)?;
                let byte_len = n
                    .checked_mul(8)
                    .ok_or(DecodeError::InvalidLength { len: n as i32, max: 4096 })?;
                write_varint(out, n as i32);
                copy_bytes(r, out, byte_len)?;
            }
            Ok(())
        }
        (false, true) => {
            // 1.21.5+ structured heightmaps -> <=1.21.4 NBT compound
            let count = read_count(r, 64)?;
            let mut comp = Compound::new();
            for _ in 0..count {
                let ty = read_varint(r)?;
                let n = read_count(r, 4096)?;
                let mut longs = Vec::with_capacity(bounded_cap(n, r.len(), 8));
                for _ in 0..n {
                    longs.push(read_i64(r)?);
                }
                comp.insert(heightmap_id_to_name(ty).to_owned(), Tag::LongArray(longs));
            }
            try_write_nbt_ver(out, &Tag::Compound(comp), dst)?;
            Ok(())
        }
        (true, false) => {
            // <=1.21.4 NBT compound -> 1.21.5+ structured heightmaps
            let tag = read_nbt_ver(r, src)?;
            let mut entries: Vec<(i32, Vec<i64>)> = Vec::new();
            if let Tag::Compound(c) = tag {
                for (k, v) in c.into_iter() {
                    if let (Some(id), Tag::LongArray(longs)) = (heightmap_name_to_id(&k), v) {
                        entries.push((id, longs));
                    }
                }
            }
            write_varint(out, entries.len() as i32);
            for (id, longs) in entries {
                write_varint(out, id);
                write_varint(out, longs.len() as i32);
                for l in longs {
                    l.encode(out);
                }
            }
            Ok(())
        }
    }
}

/// Translate `ClientboundLightUpdatePacket` body (`chunk_x: VarInt | chunk_z: VarInt | light_data`).
pub fn translate_light_update(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    write_varint(out, read_varint(r)?);
    write_varint(out, read_varint(r)?);
    translate_light_data(r, out, src, dst)
}

fn translate_light_data(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let src_bytes_bs = src >= ProtocolVersion::V26_3;
    let dst_bytes_bs = dst >= ProtocolVersion::V26_3;
    for _ in 0..4 {
        let words = if src_bytes_bs {
            read_bitset_bytes(r)?
        } else {
            read_bitset_longs(r)?
        };
        if dst_bytes_bs {
            write_bitset_bytes(out, &words);
        } else {
            write_bitset_longs(out, &words);
        }
    }
    // Sky updates + block updates (unchanged across 769..=777)
    for _ in 0..2 {
        let n = read_count(r, 4096)?;
        write_varint(out, n as i32);
        for _ in 0..n {
            copy_byte_array(r, out)?;
        }
    }
    Ok(())
}

/// Translate all chunk sections inside a `LevelChunkWithLight` `chunk_data` buffer.
fn translate_chunk_sections(
    data: &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    section_count: usize,
    biome_map: &[i32],
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let src_has_len = src <= ProtocolVersion::V1_21_4;
    let dst_has_len = dst <= ProtocolVersion::V1_21_4;
    let src_has_fluid = src >= ProtocolVersion::V26_1;
    let dst_has_fluid = dst >= ProtocolVersion::V26_1;
    let mut r = data;

    // Loop until exhausted (bounded by section_count if exact, or full buffer if dimension height differed)
    let mut parsed = 0usize;
    while !r.is_empty() && parsed < section_count.max(64) {
        // non_empty_block_count: i16
        copy_bytes(&mut r, out, 2)?;
        // 26.1+ (proto 775..777) added `fluid_count: i16` per section!
        let fluid_count = if src_has_fluid { read_i16(&mut r)? } else { 0i16 };
        if dst_has_fluid {
            fluid_count.encode(out);
        }
        // Block states PalettedContainer (4096 entries, indirect max_bits = 8, direct = 15)
        translate_paletted_container(
            &mut r,
            out,
            4096,
            8,
            15,
            src_has_len,
            dst_has_len,
            |id| maps.map_block_state(src, dst, id),
        )?;
        // Biomes PalettedContainer (64 entries, indirect max_bits = 3, direct = 6)
        translate_paletted_container(
            &mut r,
            out,
            64,
            3,
            6,
            src_has_len,
            dst_has_len,
            |id| map_biome(biome_map, id),
        )?;
        parsed += 1;
    }
    Ok(())
}

#[inline]
fn map_biome(biome_map: &[i32], id: i32) -> i32 {
    if biome_map.is_empty() || id < 0 {
        return id.max(0);
    }
    biome_map.get(id as usize).copied().unwrap_or(0)
}

/// Maximum allowed bits-per-entry in an indirect or direct `PalettedContainer`.
/// (`0` is SingleValued; vanilla blocks use <=15 bits, biomes <=6 bits, registry IDs are `i32`.)
const MAX_PALETTE_BPE: u8 = 32;

/// Compute how many entries fit in one 64-bit word for `bpe` in `1..=MAX_PALETTE_BPE`.
pub(crate) fn paletted_entries_per_long(bpe: u8) -> WireResult<usize> {
    if bpe == 0 || bpe > MAX_PALETTE_BPE {
        return Err(DecodeError::Other(format!(
            "beichen-via: invalid paletted container bits_per_entry {bpe}"
        )));
    }
    64usize
        .checked_div(bpe as usize)
        .filter(|&p| p > 0)
        .ok_or_else(|| {
            DecodeError::Other(format!(
                "beichen-via: invalid paletted container bits_per_entry {bpe}"
            ))
        })
}

/// Translate one `PalettedContainer` (block states or biomes).
#[allow(clippy::too_many_arguments)]
fn translate_paletted_container<F: Fn(i32) -> i32>(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    entries: usize,
    max_indirect_bits: u8,
    direct_bits: u8,
    src_has_len: bool,
    dst_has_len: bool,
    remap: F,
) -> WireResult<()> {
    let bpe = read_u8(r)?;

    if bpe == 0 {
        // SingleValued
        out.push(bpe);
        let val = read_varint(r)?;
        write_varint(out, remap(val));
        if src_has_len {
            let n = read_count(r, 4096)?;
            if n > 0 {
                let byte_len = n
                    .checked_mul(8)
                    .ok_or(DecodeError::InvalidLength { len: n as i32, max: 4096 })?;
                let _ = read_bytes(r, byte_len)?;
            }
        }
        if dst_has_len {
            write_varint(out, 0);
        }
        return Ok(());
    }

    let per_long = paletted_entries_per_long(bpe)?;
    let expected_longs = entries.div_ceil(per_long);
    out.push(bpe);

    if bpe <= max_indirect_bits {
        // Indirect palette: remap palette entries, copy packed u64 array verbatim!
        let pal_len = read_count(r, 65536)?;
        write_varint(out, pal_len as i32);
        for _ in 0..pal_len {
            let entry = read_varint(r)?;
            write_varint(out, remap(entry));
        }
        let longs_len = if src_has_len {
            read_count(r, 65536)?
        } else {
            expected_longs
        };
        let byte_len = longs_len
            .checked_mul(8)
            .ok_or(DecodeError::InvalidLength { len: longs_len as i32, max: 65536 })?;
        if dst_has_len {
            write_varint(out, longs_len as i32);
        }
        copy_bytes(r, out, byte_len)?;
    } else {
        // Direct palette (global IDs packed directly into u64 words): unpack, remap, repack!
        let eff_bits = bpe.max(direct_bits);
        let per_long = paletted_entries_per_long(eff_bits)?;
        let mask: u64 = 1u64
            .checked_shl(eff_bits as u32)
            .and_then(|v| v.checked_sub(1))
            .ok_or_else(|| {
                DecodeError::Other(format!(
                    "beichen-via: invalid direct bits_per_entry {eff_bits}"
                ))
            })?;
        let longs_len = if src_has_len {
            read_count(r, 65536)?
        } else {
            entries.div_ceil(per_long)
        };
        let byte_len = longs_len
            .checked_mul(8)
            .ok_or(DecodeError::InvalidLength { len: longs_len as i32, max: 65536 })?;
        if byte_len > r.len() {
            return Err(DecodeError::UnexpectedEof {
                needed: byte_len,
                remaining: r.len(),
            });
        }
        if dst_has_len {
            write_varint(out, longs_len as i32);
        }
        let mut remaining = entries;
        for _ in 0..longs_len {
            let mut word = read_i64(r)? as u64;
            let mut new_word = 0u64;
            let count_in_word = remaining.min(per_long);
            for slot in 0..count_in_word {
                let id = (word & mask) as i32;
                word >>= eff_bits;
                let mapped = (remap(id) as u64) & mask;
                new_word |= mapped << (slot * eff_bits as usize);
            }
            remaining = remaining.saturating_sub(count_in_word);
            (new_word as i64).encode(out);
        }
    }
    Ok(())
}

/// Translate `ClientboundChunksBiomesPacket`.
pub fn translate_chunks_biomes(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    biome_map: &[i32],
) -> WireResult<()> {
    let src_has_len = src <= ProtocolVersion::V1_21_4;
    let dst_has_len = dst <= ProtocolVersion::V1_21_4;
    let n = read_count(r, 4096)?;
    write_varint(out, n as i32);
    for _ in 0..n {
        copy_bytes(r, out, 8)?; // packed chunk pos
        let raw = read_byte_array(r)?;
        let mut cur = raw;
        let mut buf = Vec::with_capacity(raw.len() + 32);
        while !cur.is_empty() {
            translate_paletted_container(
                &mut cur,
                &mut buf,
                64,
                3,
                6,
                src_has_len,
                dst_has_len,
                |id| map_biome(biome_map, id),
            )?;
        }
        write_byte_array(out, &buf);
    }
    Ok(())
}

/// Translate `ClientboundBlockUpdatePacket` (`position: i64 | block_state: VarInt`).
pub fn translate_block_update(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    copy_bytes(r, out, 8)?;
    let st = read_varint(r)?;
    write_varint(out, ViaMappings::global().map_block_state(src, dst, st));
    Ok(())
}

/// Translate `ClientboundSectionBlocksUpdatePacket` (`section_pos: i64 | blocks: Vec<VarLong((state << 12) | local)>`).
pub fn translate_section_blocks_update(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    copy_bytes(r, out, 8)?;
    let n = read_count(r, 4096)?;
    write_varint(out, n as i32);
    for _ in 0..n {
        let packed = read_varlong(r)?;
        let local = packed & 0xFFF;
        let state = (packed >> 12) as i32;
        let mapped = maps.map_block_state(src, dst, state) as i64;
        write_varlong(out, (mapped << 12) | local);
    }
    Ok(())
}

/// Translate `ClientboundBlockEventPacket` (`pos: i64 | b0: u8 | b1: u8 | block_id: VarInt`).
pub fn translate_block_event(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    copy_bytes(r, out, 10)?;
    let bid = read_varint(r)?;
    let mapped = ViaMappings::global()
        .map_registry(RegistryKind::Block, src, dst, bid)
        .unwrap_or(0);
    write_varint(out, mapped);
    Ok(())
}

/// Translate `ClientboundBlockEntityDataPacket` (`pos: i64 | type: VarInt | nbt`).
/// Returns `Ok(false)` if the block entity type does not exist in `dst` (caller should drop packet).
pub fn translate_block_entity_data(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<bool> {
    let pos = read_bytes(r, 8)?;
    let be_type = read_varint(r)?;
    let Some(mapped) = ViaMappings::global().map_registry(RegistryKind::BlockEntityType, src, dst, be_type) else {
        let _ = read_nbt_ver(r, src)?;
        return Ok(false);
    };
    out.extend_from_slice(pos);
    write_varint(out, mapped);
    copy_nbt_ver(r, out, src, dst)?;
    Ok(true)
}

/// Translate `ClientboundLevelEventPacket` (`event: i32 | pos: i64 | data: i32 | global: bool`).
/// Event `2001` (block break) and `2008` carry a block state ID in `data`.
pub fn translate_level_event(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let event = read_i32(r)?;
    event.encode(out);
    copy_bytes(r, out, 8)?;
    let data = read_i32(r)?;
    let mapped = if event == 2001 || event == 2008 {
        ViaMappings::global().map_block_state(src, dst, data)
    } else {
        data
    };
    mapped.encode(out);
    copy_bytes(r, out, 1)?;
    Ok(())
}

#[allow(dead_code)]
fn _err_marker(_: DecodeError) {}
