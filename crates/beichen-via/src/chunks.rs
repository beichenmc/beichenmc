//! Chunk, light, biome, and block packet translators for protocols 763..=778.
//!
//! Handles every wire difference across `1.20.1..=26.4`:
//! - Heightmaps: `1.20.1` named NBT <-> `1.20.2..=1.21.4` anonymous NBT <-> `1.21.5+` structured list
//! - `PalettedContainer`: `1.20.1..=1.21.4` `VarInt long_count` prefix <-> `1.21.5+` omitted count
//! - Block states (SingleValued, Indirect palette, and Direct 15/16-bit packed u64s)
//! - Biomes: `1.20.1..=26.3` 4×4×4 (64 entries, indirect up to 3 bits) <-> `26.4+` 16×16×16
//!   (4096 entries, indirect up to 8 bits) with dynamic ID map
//! - Block entities (`block_entity_type` ID remap + named/nameless NBT framing)
//! - Light masks: `1.20.1..=26.2` `BitSet` long-array <-> `26.3+` `BitSet` byte-array

use mc_nbt::{Compound, List, Tag};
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
    let default_min_y = if section_count >= 24 { -64 } else { 0 };
    translate_level_chunk_with_light_with_min_y(
        r,
        out,
        src,
        dst,
        section_count,
        default_min_y,
        biome_map,
    )
}

/// Translate `ClientboundLevelChunkWithLightPacket` body with explicit dimension `min_y`
/// (used to synthesize `minecraft:bed` block entities at exact world Y coordinates when
/// downgrading `>= 26.2 -> <= 26.1.2`).
pub fn translate_level_chunk_with_light_with_min_y(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    section_count: usize,
    min_y: i32,
    biome_map: &[i32],
) -> WireResult<()> {
    // Chunk X, Z
    copy_bytes(r, out, 8)?;

    // 1. Heightmaps
    translate_heightmaps(r, out, src, dst)?;

    // Determine whether we must synthesize `minecraft:bed` block entities (removed in 26.2,
    // required by `BedRenderer` on `<= 26.1.2` clients).
    let maps = ViaMappings::global();
    let bed_synth: Option<(i32, i32, i32)> = if src >= ProtocolVersion::V26_2
        && dst < ProtocolVersion::V26_2
    {
        maps.registry_id_by_name(RegistryKind::BlockEntityType, dst, "minecraft:bed")
            .and_then(|be_id| {
                // In 26.4, the 16 colored beds (`white_bed..=black_bed`) occupy the contiguous
                // state range `2030..=2285` (256 states), mapping to a contiguous 256-state range
                // in every protocol `1.20.1..=26.1.2`.
                let lo = maps.map_block_state(ProtocolVersion::V26_4, dst, 2030);
                let hi = maps.map_block_state(ProtocolVersion::V26_4, dst, 2285);
                if lo > 0 && hi == lo + 255 {
                    Some((be_id, lo, hi))
                } else {
                    None
                }
            })
    } else {
        None
    };
    let bed_range = bed_synth.map(|(_, lo, hi)| (lo, hi));
    let mut synthesized_beds: Vec<(u8, i16)> = Vec::new();

    // 2. Chunk sections buffer (`ByteArray`)
    let chunk_bytes = read_byte_array(r)?;
    let mut chunk_out = Vec::with_capacity(chunk_bytes.len() + 64);
    translate_chunk_sections(
        chunk_bytes,
        &mut chunk_out,
        src,
        dst,
        section_count,
        min_y,
        biome_map,
        bed_range,
        &mut synthesized_beds,
    )?;
    write_byte_array(out, &chunk_out);

    // 3. Block entities
    let be_count = read_count(r, 65536)?;
    let mut kept_bes: Vec<(u8, i16, i32, Vec<u8>)> =
        Vec::with_capacity(bounded_cap(be_count, r.len(), 5) + synthesized_beds.len());
    for _ in 0..be_count {
        let packed_xz = read_u8(r)?;
        let y = read_i16(r)?;
        let be_type = read_varint(r)?;
        if let Some(mapped_type) = maps.map_registry(RegistryKind::BlockEntityType, src, dst, be_type) {
            let mut nbt_bytes = Vec::new();
            if src == dst {
                copy_nbt_ver(r, &mut nbt_bytes, src, dst)?;
            } else {
                let mut tag = read_nbt_ver(r, src)?;
                let be_name = maps
                    .registry_name(RegistryKind::BlockEntityType, src, be_type)
                    .unwrap_or("");
                translate_block_entity_nbt(be_name, &mut tag, src, dst);
                try_write_nbt_ver(&mut nbt_bytes, &tag, dst)?;
            }
            kept_bes.push((packed_xz, y, mapped_type, nbt_bytes));
        } else {
            let _ = read_nbt_ver(r, src)?;
        }
    }
    if let Some((bed_be_type, _, _)) = bed_synth
        && !synthesized_beds.is_empty()
    {
        let mut empty_nbt = Vec::new();
        try_write_nbt_ver(&mut empty_nbt, &Tag::Compound(Compound::new()), dst)?;
        for (xz, y) in synthesized_beds {
            if !kept_bes.iter().any(|(exz, ey, _, _)| *exz == xz && *ey == y) {
                kept_bes.push((xz, y, bed_be_type, empty_nbt.clone()));
            }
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
#[allow(clippy::too_many_arguments)]
fn translate_chunk_sections(
    data: &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    section_count: usize,
    min_y: i32,
    biome_map: &[i32],
    bed_range: Option<(i32, i32)>,
    synthesized_beds: &mut Vec<(u8, i16)>,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let src_has_len = src <= ProtocolVersion::V1_21_4;
    let dst_has_len = dst <= ProtocolVersion::V1_21_4;
    let src_has_fluid = src >= ProtocolVersion::V26_1;
    let dst_has_fluid = dst >= ProtocolVersion::V26_1;
    let mut r = data;

    let mut biome_scratch = BiomeScratch::default();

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
        // Block states PalettedContainer (4096 entries, indirect max_bits = 8, direct = 15 in <=26.2 / 16 in 26.3)
        let src_block_direct = if src >= ProtocolVersion::V26_3 { 16 } else { 15 };
        let dst_block_direct = if dst >= ProtocolVersion::V26_3 { 16 } else { 15 };
        if let Some((bed_lo, bed_hi)) = bed_range {
            let section_base_y = min_y + (parsed as i32) * 16;
            translate_block_container_with_bed_scan(
                &mut r,
                out,
                src_block_direct,
                dst_block_direct,
                src_has_len,
                dst_has_len,
                section_base_y,
                bed_lo,
                bed_hi,
                synthesized_beds,
                |id| maps.map_block_state(src, dst, id),
            )?;
        } else {
            translate_paletted_container(
                &mut r,
                out,
                4096,
                8,
                src_block_direct,
                dst_block_direct,
                src_has_len,
                dst_has_len,
                |id| maps.map_block_state(src, dst, id),
            )?;
        }
        // Biomes PalettedContainer:
        // - <=26.3: 4×4×4 (64 entries, indirect max_bits = 3, direct = 6 in <=26.2 / 7 in 26.3)
        // - 26.4+: 16×16×16 (4096 entries, indirect max_bits = 8, direct = 7+)
        translate_biome_container(
            &mut r,
            out,
            src,
            dst,
            src_has_len,
            dst_has_len,
            &mut biome_scratch,
            |id| map_biome(biome_map, id),
        )?;
        parsed += 1;
    }
    Ok(())
}

/// Translate one 4096-entry block-state `PalettedContainer` while recording local `(packed_xz, y)`
/// coordinates of any mapped state in `bed_lo..=bed_hi` for `minecraft:bed` block entity synthesis.
/// Sections containing no beds take the exact zero-scan fast path.
#[allow(clippy::too_many_arguments)]
fn translate_block_container_with_bed_scan<F: Fn(i32) -> i32>(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src_direct_bits: u8,
    dst_direct_bits: u8,
    src_has_len: bool,
    dst_has_len: bool,
    section_base_y: i32,
    bed_lo: i32,
    bed_hi: i32,
    beds: &mut Vec<(u8, i16)>,
    remap: F,
) -> WireResult<()> {
    const ENTRIES: usize = 4096;
    const MAX_INDIRECT_BITS: u8 = 8;
    let bpe = read_u8(r)?;

    if bpe == 0 {
        out.push(bpe);
        let mapped = remap(read_varint(r)?);
        write_varint(out, mapped);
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
        if (bed_lo..=bed_hi).contains(&mapped) {
            for cell in 0..ENTRIES {
                let lx = (cell & 0xF) as u8;
                let lz = ((cell >> 4) & 0xF) as u8;
                let ly = (cell >> 8) as i32;
                beds.push(((lx << 4) | lz, (section_base_y + ly) as i16));
            }
        }
        return Ok(());
    }

    let per_long = paletted_entries_per_long(bpe)?;
    let expected_longs = ENTRIES.div_ceil(per_long);

    if bpe <= MAX_INDIRECT_BITS {
        out.push(bpe);
        let pal_len = read_count(r, 65536)?;
        write_varint(out, pal_len as i32);
        let mut bed_pal = [false; 256];
        let mut any_bed = false;
        for idx in 0..pal_len {
            let mapped = remap(read_varint(r)?);
            write_varint(out, mapped);
            if idx < 256 && (bed_lo..=bed_hi).contains(&mapped) {
                bed_pal[idx] = true;
                any_bed = true;
            }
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
        let raw_longs = read_bytes(r, byte_len)?;
        out.extend_from_slice(raw_longs);
        if any_bed {
            let mask = (1u64 << bpe) - 1;
            let mut cell = 0usize;
            for chunk in raw_longs.chunks_exact(8) {
                let mut word = u64::from_be_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                let count = (ENTRIES - cell).min(per_long);
                for _ in 0..count {
                    let pal_idx = (word & mask) as usize;
                    word >>= bpe;
                    if pal_idx < 256 && bed_pal[pal_idx] {
                        let lx = (cell & 0xF) as u8;
                        let lz = ((cell >> 4) & 0xF) as u8;
                        let ly = (cell >> 8) as i32;
                        beds.push(((lx << 4) | lz, (section_base_y + ly) as i16));
                    }
                    cell += 1;
                }
            }
        }
        return Ok(());
    }

    // Direct palette: unpack, remap, scan for beds, and repack.
    let src_bits = bpe.max(src_direct_bits);
    let dst_bits = if src_direct_bits != dst_direct_bits {
        dst_direct_bits
    } else {
        src_bits
    };
    out.push(dst_bits);
    let src_per_long = paletted_entries_per_long(src_bits)?;
    let dst_per_long = paletted_entries_per_long(dst_bits)?;
    let src_mask: u64 = 1u64
        .checked_shl(src_bits as u32)
        .and_then(|v| v.checked_sub(1))
        .ok_or_else(|| {
            DecodeError::Other(format!("beichen-via: invalid direct bits_per_entry {src_bits}"))
        })?;
    let dst_mask: u64 = 1u64
        .checked_shl(dst_bits as u32)
        .and_then(|v| v.checked_sub(1))
        .ok_or_else(|| {
            DecodeError::Other(format!("beichen-via: invalid direct bits_per_entry {dst_bits}"))
        })?;
    let src_longs_len = if src_has_len {
        read_count(r, 65536)?
    } else {
        ENTRIES.div_ceil(src_per_long)
    };
    let byte_len = src_longs_len
        .checked_mul(8)
        .ok_or(DecodeError::InvalidLength { len: src_longs_len as i32, max: 65536 })?;
    if byte_len > r.len() {
        return Err(DecodeError::UnexpectedEof {
            needed: byte_len,
            remaining: r.len(),
        });
    }
    let dst_longs_len = ENTRIES.div_ceil(dst_per_long);
    if dst_has_len {
        write_varint(out, dst_longs_len as i32);
    }
    let mut dst_word = 0u64;
    let mut dst_slot = 0usize;
    let mut cell = 0usize;
    for _ in 0..src_longs_len {
        let mut word = read_i64(r)? as u64;
        let count_in_word = (ENTRIES - cell).min(src_per_long);
        for _ in 0..count_in_word {
            let id = (word & src_mask) as i32;
            word >>= src_bits;
            let mapped = remap(id);
            if (bed_lo..=bed_hi).contains(&mapped) {
                let lx = (cell & 0xF) as u8;
                let lz = ((cell >> 4) & 0xF) as u8;
                let ly = (cell >> 8) as i32;
                beds.push(((lx << 4) | lz, (section_base_y + ly) as i16));
            }
            dst_word |= ((mapped as u64) & dst_mask) << (dst_slot * dst_bits as usize);
            dst_slot += 1;
            if dst_slot == dst_per_long {
                (dst_word as i64).encode(out);
                dst_word = 0;
                dst_slot = 0;
            }
            cell += 1;
        }
    }
    if dst_slot > 0 {
        (dst_word as i64).encode(out);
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
    src_direct_bits: u8,
    dst_direct_bits: u8,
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

    if bpe <= max_indirect_bits {
        out.push(bpe);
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
        let src_bits = bpe.max(src_direct_bits);
        let dst_bits = if src_direct_bits != dst_direct_bits {
            dst_direct_bits
        } else {
            src_bits
        };
        out.push(dst_bits);
        let src_per_long = paletted_entries_per_long(src_bits)?;
        let dst_per_long = paletted_entries_per_long(dst_bits)?;
        let src_mask: u64 = 1u64
            .checked_shl(src_bits as u32)
            .and_then(|v| v.checked_sub(1))
            .ok_or_else(|| {
                DecodeError::Other(format!(
                    "beichen-via: invalid direct bits_per_entry {src_bits}"
                ))
            })?;
        let dst_mask: u64 = 1u64
            .checked_shl(dst_bits as u32)
            .and_then(|v| v.checked_sub(1))
            .ok_or_else(|| {
                DecodeError::Other(format!(
                    "beichen-via: invalid direct bits_per_entry {dst_bits}"
                ))
            })?;
        let src_longs_len = if src_has_len {
            read_count(r, 65536)?
        } else {
            entries.div_ceil(src_per_long)
        };
        let byte_len = src_longs_len
            .checked_mul(8)
            .ok_or(DecodeError::InvalidLength { len: src_longs_len as i32, max: 65536 })?;
        if byte_len > r.len() {
            return Err(DecodeError::UnexpectedEof {
                needed: byte_len,
                remaining: r.len(),
            });
        }
        if src_bits == dst_bits {
            if dst_has_len {
                write_varint(out, src_longs_len as i32);
            }
            let mut remaining = entries;
            for _ in 0..src_longs_len {
                let mut word = read_i64(r)? as u64;
                let mut new_word = 0u64;
                let count_in_word = remaining.min(src_per_long);
                for slot in 0..count_in_word {
                    let id = (word & src_mask) as i32;
                    word >>= src_bits;
                    let mapped = (remap(id) as u64) & dst_mask;
                    new_word |= mapped << (slot * dst_bits as usize);
                }
                remaining = remaining.saturating_sub(count_in_word);
                (new_word as i64).encode(out);
            }
        } else {
            // Repack across different direct bit widths (e.g. 26.3 16-bit <-> <=26.2 15-bit)
            let dst_longs_len = entries.div_ceil(dst_per_long);
            if dst_has_len {
                write_varint(out, dst_longs_len as i32);
            }
            let mut dst_word = 0u64;
            let mut dst_slot = 0usize;
            let mut remaining = entries;
            for _ in 0..src_longs_len {
                let mut word = read_i64(r)? as u64;
                let count_in_word = remaining.min(src_per_long);
                for _ in 0..count_in_word {
                    let id = (word & src_mask) as i32;
                    word >>= src_bits;
                    let mapped = (remap(id) as u64) & dst_mask;
                    dst_word |= mapped << (dst_slot * dst_bits as usize);
                    dst_slot += 1;
                    if dst_slot == dst_per_long {
                        (dst_word as i64).encode(out);
                        dst_word = 0;
                        dst_slot = 0;
                    }
                }
                remaining = remaining.saturating_sub(count_in_word);
            }
            if dst_slot > 0 {
                (dst_word as i64).encode(out);
            }
        }
    }
    Ok(())
}

/// Minimum bit count needed to represent `n` distinct values (`ceil(log2(n))`).
#[inline]
fn ceil_log2(n: usize) -> u8 {
    if n <= 1 {
        0
    } else {
        (usize::BITS - (n - 1).leading_zeros()) as u8
    }
}

#[inline]
fn biome_direct_bits(ver: ProtocolVersion) -> u8 {
    // 1.20.1..=1.21.2 have 64 vanilla biomes (6 bits); 1.21.4..=26.4 have 65..=68 biomes (7 bits).
    // Compute dynamically from the loaded biome registry when available so datapacks/future versions stay exact.
    if let Ok(maps) = ViaMappings::try_global()
        && let Some(spec) = maps.synced_registry(ver, "minecraft:worldgen/biome")
        && !spec.entries.is_empty()
    {
        return ceil_log2(spec.entries.len()).max(6);
    }
    if ver >= ProtocolVersion::V1_21_4 { 7 } else { 6 }
}

/// Reusable scratch buffers for cross-grid biome translation (`26.4` 16×16×16 <-> `<=26.3` 4×4×4).
/// Allocates lazily on the first non-uniform section and is reused across all sections in a chunk.
#[derive(Default)]
struct BiomeScratch {
    src_vals: Vec<i32>,
    palette: Vec<i32>,
    indices: Vec<u32>,
}

/// Translate one biome `PalettedContainer`, handling MC 26.4's transition from
/// 4×4×4 (64 entries, indirect up to 3 bits) to 16×16×16 (4096 entries, indirect
/// up to 8 bits).
#[allow(clippy::too_many_arguments)]
fn translate_biome_container<F: Fn(i32) -> i32>(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    src_has_len: bool,
    dst_has_len: bool,
    scratch: &mut BiomeScratch,
    remap: F,
) -> WireResult<()> {
    let src_is_264 = src >= ProtocolVersion::V26_4;
    let dst_is_264 = dst >= ProtocolVersion::V26_4;
    let src_direct = biome_direct_bits(src);
    let dst_direct = biome_direct_bits(dst);

    if src_is_264 == dst_is_264 {
        let (entries, max_indirect) = if src_is_264 { (4096, 8) } else { (64, 3) };
        return translate_paletted_container(
            r,
            out,
            entries,
            max_indirect,
            src_direct,
            dst_direct,
            src_has_len,
            dst_has_len,
            remap,
        );
    }

    // Cross-grid translation (26.4 4096-entry <-> <=26.3 64-entry).
    let bpe = read_u8(r)?;
    if bpe == 0 {
        // SingleValued fast path: uniform across every cell regardless of 64 vs 4096.
        out.push(0);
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

    let (src_entries, src_max_indirect) = if src_is_264 { (4096, 8) } else { (64, 3) };
    read_remapped_paletted_values(
        r,
        bpe,
        src_entries,
        src_max_indirect,
        src_direct,
        src_has_len,
        &mut scratch.src_vals,
        &mut scratch.palette,
        remap,
    )?;

    if src_is_264 {
        // 26.4 (16×16×16, 4096) -> <=26.3 (4×4×4, 64): sample each quart origin (qx*4, qy*4, qz*4).
        let mut quarts = [0i32; 64];
        for qy in 0..4usize {
            let y_off = (qy << 2) << 8;
            for qz in 0..4usize {
                let yz_off = y_off | ((qz << 2) << 4);
                for qx in 0..4usize {
                    quarts[(qy << 4) | (qz << 2) | qx] = scratch.src_vals[yz_off | (qx << 2)];
                }
            }
        }
        write_compact_biome_container(
            out,
            &quarts,
            3,
            dst_direct,
            dst_has_len,
            &mut scratch.palette,
            &mut scratch.indices,
        )
    } else {
        // <=26.3 (4×4×4, 64) -> 26.4 (16×16×16, 4096): expand each quart into its 4×4×4 cube.
        let mut expanded = [0i32; 4096];
        for qy in 0..4usize {
            let y_base = qy << 2;
            for qz in 0..4usize {
                let z_base = qz << 2;
                for qx in 0..4usize {
                    let biome = scratch.src_vals[(qy << 4) | (qz << 2) | qx];
                    let x_base = qx << 2;
                    for dy in 0..4usize {
                        let y_off = (y_base + dy) << 8;
                        for dz in 0..4usize {
                            let row = y_off | ((z_base + dz) << 4) | x_base;
                            expanded[row..row + 4].fill(biome);
                        }
                    }
                }
            }
        }
        write_compact_biome_container(
            out,
            &expanded,
            8,
            dst_direct,
            dst_has_len,
            &mut scratch.palette,
            &mut scratch.indices,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn read_remapped_paletted_values<F: Fn(i32) -> i32>(
    r: &mut &[u8],
    bpe: u8,
    entries: usize,
    max_indirect_bits: u8,
    src_direct_bits: u8,
    src_has_len: bool,
    vals: &mut Vec<i32>,
    palette: &mut Vec<i32>,
    remap: F,
) -> WireResult<()> {
    vals.clear();
    vals.resize(entries, 0);
    if bpe <= max_indirect_bits {
        let per_long = paletted_entries_per_long(bpe)?;
        let pal_len = read_count(r, 65536)?;
        palette.clear();
        palette.reserve(bounded_cap(pal_len, r.len(), 1));
        for _ in 0..pal_len {
            palette.push(remap(read_varint(r)?));
        }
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
        let mask = (1u64 << bpe) - 1;
        let mut out_idx = 0usize;
        for _ in 0..longs_len {
            let mut word = read_i64(r)? as u64;
            let count = (entries - out_idx).min(per_long);
            for _ in 0..count {
                let id = (word & mask) as usize;
                word >>= bpe;
                vals[out_idx] = palette.get(id).copied().unwrap_or(0);
                out_idx += 1;
            }
        }
    } else {
        let src_bits = bpe.max(src_direct_bits);
        let per_long = paletted_entries_per_long(src_bits)?;
        let mask: u64 = 1u64
            .checked_shl(src_bits as u32)
            .and_then(|v| v.checked_sub(1))
            .ok_or_else(|| {
                DecodeError::Other(format!(
                    "beichen-via: invalid direct bits_per_entry {src_bits}"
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
        let mut out_idx = 0usize;
        for _ in 0..longs_len {
            let mut word = read_i64(r)? as u64;
            let count = (entries - out_idx).min(per_long);
            for _ in 0..count {
                let id = (word & mask) as i32;
                word >>= src_bits;
                vals[out_idx] = remap(id);
                out_idx += 1;
            }
        }
    }
    Ok(())
}

fn write_compact_biome_container(
    out: &mut Vec<u8>,
    values: &[i32],
    max_indirect_bits: u8,
    direct_bits: u8,
    has_len: bool,
    palette: &mut Vec<i32>,
    indices: &mut Vec<u32>,
) -> WireResult<()> {
    let first = values.first().copied().unwrap_or(0);
    if values.iter().all(|&v| v == first) {
        out.push(0);
        write_varint(out, first);
        if has_len {
            write_varint(out, 0);
        }
        return Ok(());
    }

    let max_indirect_entries = 1usize << max_indirect_bits;
    palette.clear();
    indices.clear();
    indices.reserve(values.len());
    let mut overflowed = false;
    let mut last_val = i32::MIN;
    let mut last_idx = 0u32;

    for &v in values {
        if v == last_val {
            indices.push(last_idx);
            continue;
        }
        if let Some(pos) = palette.iter().position(|&p| p == v) {
            last_val = v;
            last_idx = pos as u32;
            indices.push(last_idx);
        } else if palette.len() < max_indirect_entries {
            last_val = v;
            last_idx = palette.len() as u32;
            palette.push(v);
            indices.push(last_idx);
        } else {
            overflowed = true;
            break;
        }
    }

    if !overflowed {
        let bpe = ceil_log2(palette.len()).max(1);
        out.push(bpe);
        write_varint(out, palette.len() as i32);
        for &entry in palette.iter() {
            write_varint(out, entry);
        }
        write_packed_u32_longs(out, indices, bpe, has_len)
    } else {
        let max_id = values.iter().copied().max().unwrap_or(0).max(0) as usize;
        let bpe = ceil_log2(max_id + 1)
            .max(direct_bits)
            .max(max_indirect_bits + 1);
        out.push(bpe);
        indices.clear();
        indices.extend(values.iter().map(|&v| v.max(0) as u32));
        write_packed_u32_longs(out, indices, bpe, has_len)
    }
}

fn write_packed_u32_longs(
    out: &mut Vec<u8>,
    values: &[u32],
    bpe: u8,
    has_len: bool,
) -> WireResult<()> {
    let per_long = paletted_entries_per_long(bpe)?;
    let mask = (1u64 << bpe) - 1;
    let longs_len = values.len().div_ceil(per_long);
    if has_len {
        write_varint(out, longs_len as i32);
    }
    let mut word = 0u64;
    let mut slot = 0usize;
    for &v in values {
        word |= ((v as u64) & mask) << (slot * bpe as usize);
        slot += 1;
        if slot == per_long {
            (word as i64).encode(out);
            word = 0;
            slot = 0;
        }
    }
    if slot > 0 {
        (word as i64).encode(out);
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
    let mut biome_scratch = BiomeScratch::default();
    let mut buf = Vec::new();
    for _ in 0..n {
        copy_bytes(r, out, 8)?; // packed chunk pos
        let raw = read_byte_array(r)?;
        let mut cur = raw;
        buf.clear();
        buf.reserve(raw.len() + 32);
        while !cur.is_empty() {
            translate_biome_container(
                &mut cur,
                &mut buf,
                src,
                dst,
                src_has_len,
                dst_has_len,
                &mut biome_scratch,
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
/// Returns `Ok(false)` when the block has no mapping in `dst` so the caller drops the packet
/// instead of emitting block `0` (`minecraft:air`).
pub fn translate_block_event(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<bool> {
    let header = read_bytes(r, 10)?;
    let bid = read_varint(r)?;
    let Some(mapped) = ViaMappings::global().map_registry(RegistryKind::Block, src, dst, bid) else {
        return Ok(false);
    };
    out.extend_from_slice(header);
    write_varint(out, mapped);
    Ok(true)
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
    let maps = ViaMappings::global();
    let Some(mapped) = maps.map_registry(RegistryKind::BlockEntityType, src, dst, be_type) else {
        let _ = read_nbt_ver(r, src)?;
        return Ok(false);
    };
    out.extend_from_slice(pos);
    write_varint(out, mapped);
    if src == dst {
        copy_nbt_ver(r, out, src, dst)?;
    } else {
        let mut tag = read_nbt_ver(r, src)?;
        let be_name = maps
            .registry_name(RegistryKind::BlockEntityType, src, be_type)
            .unwrap_or("");
        translate_block_entity_nbt(be_name, &mut tag, src, dst);
        try_write_nbt_ver(out, &tag, dst)?;
    }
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
    let packets = translate_level_event_packets(r, src, dst, None)?;
    if let Some(first) = packets.into_iter().next() {
        out.extend_from_slice(&first);
    }
    Ok(())
}

/// Translate `ClientboundLevelEventPacket` into zero, one, or two translated packet bodies:
/// - Remaps block state IDs for `2001` / `2008`.
/// - Translates jukebox play/stop events (`1010`/`1011`) across `<=1.20.6` (item ID / 0=stop)
///   and `>=1.21` (`minecraft:jukebox_song` synced ID / `1011`=stop).
/// - Synthesizes 26.3 splash-potion sound events (`1053`/`1054`) when upgrading `2002`/`2007`
///   from `<=26.2 -> 26.3`, and drops `1053`/`1054` when downgrading `26.3 -> <=26.2`.
pub fn translate_level_event_packets(
    r: &mut &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&crate::config_phase::ConfigState>,
) -> WireResult<Vec<Vec<u8>>> {
    let maps = ViaMappings::global();
    let event = read_i32(r)?;
    let pos_bytes = read_bytes(r, 8)?;
    let data = read_i32(r)?;
    let global = read_u8(r)?;

    let encode_evt = |ev: i32, d: i32| {
        let mut buf = Vec::with_capacity(17);
        ev.encode(&mut buf);
        buf.extend_from_slice(pos_bytes);
        d.encode(&mut buf);
        buf.push(global);
        buf
    };

    // 26.3 split splash potion break sounds (`1053` normal, `1054` instant) out of `2002`/`2007`.
    if (event == 1053 || event == 1054) && src >= ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_3 {
        return Ok(Vec::new());
    }
    if (event == 2002 || event == 2007) && src < ProtocolVersion::V26_3 && dst >= ProtocolVersion::V26_3 {
        let sound_ev = if event == 2007 { 1054 } else { 1053 };
        return Ok(vec![encode_evt(event, data), encode_evt(sound_ev, 0)]);
    }

    // Jukebox stop (`1011` in >=1.21 <-> `1010` with data=0 in <=1.20.6).
    if event == 1011 && src >= ProtocolVersion::V1_21 && dst < ProtocolVersion::V1_21 {
        return Ok(vec![encode_evt(1010, 0)]);
    }
    if event == 1010 {
        let src_song = src >= ProtocolVersion::V1_21;
        let dst_song = dst >= ProtocolVersion::V1_21;
        match (src_song, dst_song) {
            (true, true) => {
                let mapped = cfg.map_or(data, |c| c.map_dynamic("minecraft:jukebox_song", data));
                return Ok(vec![encode_evt(1010, mapped)]);
            }
            (false, false) => {
                if data == 0 {
                    return Ok(vec![encode_evt(1010, 0)]);
                }
                let Some(mapped) = maps.map_registry(RegistryKind::Item, src, dst, data) else {
                    return Ok(Vec::new());
                };
                return Ok(vec![encode_evt(1010, mapped)]);
            }
            (true, false) => {
                // `minecraft:jukebox_song` entry `"minecraft:<song>"` -> item `"minecraft:music_disc_<song>"`
                let item_id = maps
                    .synced_registry(src, "minecraft:jukebox_song")
                    .and_then(|spec| spec.entries.get(data.max(0) as usize))
                    .and_then(|(song_key, _)| {
                        let bare = song_key.strip_prefix("minecraft:").unwrap_or(song_key);
                        let disc = format!("minecraft:music_disc_{bare}");
                        maps.registry_id_by_name(RegistryKind::Item, dst, &disc)
                    });
                return match item_id {
                    Some(id) => Ok(vec![encode_evt(1010, id)]),
                    None => Ok(Vec::new()),
                };
            }
            (false, true) => {
                if data == 0 {
                    return Ok(vec![encode_evt(1011, 0)]);
                }
                let song_id = maps
                    .registry_name(RegistryKind::Item, src, data)
                    .and_then(|iname| {
                        let bare = iname.strip_prefix("minecraft:").unwrap_or(iname);
                        let song = bare.strip_prefix("music_disc_")?;
                        let full = format!("minecraft:{song}");
                        maps.synced_registry(dst, "minecraft:jukebox_song")?
                            .entries
                            .iter()
                            .position(|(k, _)| k == &full)
                            .map(|i| i as i32)
                    });
                return match song_id {
                    Some(id) => Ok(vec![encode_evt(1010, id)]),
                    None => Ok(Vec::new()),
                };
            }
        }
    }

    let mapped = if event == 2001 || event == 2008 {
        maps.map_block_state(src, dst, data)
    } else {
        data
    };
    Ok(vec![encode_evt(event, mapped)])
}

#[allow(dead_code)]
fn _err_marker(_: DecodeError) {}

// ============================================================================
// Block Entity NBT Translation (`1.20.1 ..= 26.3`)
// ============================================================================

const DYE_COLORS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

const BANNER_PATTERNS: [(&str, &str); 41] = [
    ("b", "minecraft:base"),
    ("bl", "minecraft:square_bottom_left"),
    ("br", "minecraft:square_bottom_right"),
    ("tl", "minecraft:square_top_left"),
    ("tr", "minecraft:square_top_right"),
    ("bs", "minecraft:stripe_bottom"),
    ("ts", "minecraft:stripe_top"),
    ("ls", "minecraft:stripe_left"),
    ("rs", "minecraft:stripe_right"),
    ("cs", "minecraft:stripe_center"),
    ("ms", "minecraft:stripe_middle"),
    ("drs", "minecraft:stripe_downright"),
    ("dls", "minecraft:stripe_downleft"),
    ("ss", "minecraft:small_stripes"),
    ("cr", "minecraft:cross"),
    ("sc", "minecraft:straight_cross"),
    ("bt", "minecraft:triangle_bottom"),
    ("tt", "minecraft:triangle_top"),
    ("bts", "minecraft:triangles_bottom"),
    ("tts", "minecraft:triangles_top"),
    ("ld", "minecraft:diagonal_left"),
    ("rd", "minecraft:diagonal_up_right"),
    ("lud", "minecraft:diagonal_up_left"),
    ("rud", "minecraft:diagonal_right"),
    ("mc", "minecraft:circle"),
    ("mr", "minecraft:rhombus"),
    ("vh", "minecraft:half_vertical"),
    ("hh", "minecraft:half_horizontal"),
    ("vhr", "minecraft:half_vertical_right"),
    ("hhb", "minecraft:half_horizontal_bottom"),
    ("bo", "minecraft:border"),
    ("cbo", "minecraft:curly_border"),
    ("gra", "minecraft:gradient"),
    ("gru", "minecraft:gradient_up"),
    ("bri", "minecraft:bricks"),
    ("glb", "minecraft:globe"),
    ("cre", "minecraft:creeper"),
    ("sku", "minecraft:skull"),
    ("flo", "minecraft:flower"),
    ("moj", "minecraft:mojang"),
    ("pig", "minecraft:piglin"),
];

fn canon_id(raw: &str) -> String {
    if raw.contains(':') {
        raw.to_owned()
    } else {
        format!("minecraft:{raw}")
    }
}

/// Translate an embedded block-entity text field between `<=1.21.4` JSON string and `>=1.21.5`
/// structured NBT text component, applying full `crate::text::translate_text_tag` rewriting.
fn translate_embedded_text_field(tag: &mut Tag, src: ProtocolVersion, dst: ProtocolVersion) {
    let src_nbt = src >= ProtocolVersion::V1_21_5;
    let dst_nbt = dst >= ProtocolVersion::V1_21_5;
    if !src_nbt && !dst_nbt && !crate::text::needs_text_rewrite(src, dst) {
        return;
    }
    let mut parsed = if src_nbt {
        tag.clone()
    } else if let Tag::String(raw) = tag {
        match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(v) => mc_nbt::json_to_nbt(&v),
            Err(_) => Tag::String(raw.clone()),
        }
    } else {
        tag.clone()
    };

    crate::text::translate_text_tag(&mut parsed, src, dst);

    if dst_nbt {
        *tag = parsed;
    } else {
        let val = crate::text::text_nbt_to_json(&parsed, 0);
        let json = serde_json::to_string(&val).unwrap_or_else(|_| "\"\"".to_owned());
        *tag = Tag::String(json);
    }
}

/// Translate a block-entity NBT compound in-place across protocol versions `src -> dst`
/// (shared between `LevelChunkWithLight` and `BlockEntityData`).
pub fn translate_block_entity_nbt(
    be_name: &str,
    tag: &mut Tag,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) {
    if src == dst {
        return;
    }
    let Tag::Compound(c) = tag else {
        return;
    };
    if c.is_empty() {
        return;
    }

    // 1. Universal text fields (`CustomName` on containers/banners/beacons, `LastOutput` on command blocks)
    if let Some(cn) = c.get_mut("CustomName") {
        translate_embedded_text_field(cn, src, dst);
    }
    if let Some(lo) = c.get_mut("LastOutput") {
        translate_embedded_text_field(lo, src, dst);
    }

    // 2. Signs & hanging signs (`front_text` / `back_text` messages & filtered_messages)
    let bare = be_name.strip_prefix("minecraft:").unwrap_or(be_name);
    if matches!(bare, "sign" | "hanging_sign") || c.contains_key("front_text") || c.contains_key("back_text") {
        for side in ["front_text", "back_text"] {
            if let Some(Tag::Compound(sc)) = c.get_mut(side) {
                for field in ["messages", "filtered_messages"] {
                    if let Some(Tag::List(msgs)) = sc.get_mut(field) {
                        for msg in &mut msgs.0 {
                            translate_embedded_text_field(msg, src, dst);
                        }
                    }
                }
            }
        }
    }

    // 3. Skull profile (`SkullOwner` <=1.20.4 <-> `profile` >=1.20.5)
    if bare == "skull" || c.contains_key("SkullOwner") || c.contains_key("profile") {
        translate_skull_profile_in_compound(c, "SkullOwner", "profile", src, dst);
    }

    // 4. Banner patterns (`Patterns` <=1.20.4 <-> `patterns` >=1.20.5)
    if bare == "banner" || c.contains_key("Patterns") || c.contains_key("patterns") {
        translate_banner_patterns(c, src, dst);
    }

    // 5. Beacon effects (`Primary`/`Secondary` int IDs <=1.20.4 <-> `primary_effect`/`secondary_effect` names >=1.20.5)
    if bare == "beacon" {
        translate_beacon_effects(c, src, dst);
    }

    // 6. Decorated pot sherds
    if let Some(Tag::List(sherds)) = c.get_mut("sherds") {
        for s in &mut sherds.0 {
            if let Tag::String(id) = s {
                *id = remap_item_name(id, src, dst, "minecraft:brick");
            }
        }
    }

    // 7. Contained / visible item stacks (campfires, shelves, chiseled bookshelves, brushable blocks,
    //    decorated pots, lecterns, jukeboxes, vaults, containers)
    if let Some(Tag::List(items)) = c.get_mut("Items") {
        for it in &mut items.0 {
            if let Tag::Compound(ic) = it {
                translate_nbt_item_stack(ic, src, dst, 0);
            }
        }
    }
    for single_key in ["item", "Item", "Book", "RecordItem"] {
        if let Some(Tag::Compound(ic)) = c.get_mut(single_key) {
            translate_nbt_item_stack(ic, src, dst, 0);
        }
    }
    if let Some(Tag::Compound(sd)) = c.get_mut("shared_data")
        && let Some(Tag::Compound(di)) = sd.get_mut("display_item")
    {
        translate_nbt_item_stack(di, src, dst, 0);
    }

    // 8. Mob spawner / trial spawner entity IDs
    for sp_key in ["SpawnData", "spawn_data"] {
        if let Some(Tag::Compound(sd)) = c.get_mut(sp_key) {
            remap_spawner_entity_compound(sd, src, dst);
        }
    }
    for pot_key in ["SpawnPotentials", "spawn_potentials"] {
        if let Some(Tag::List(pots)) = c.get_mut(pot_key) {
            for p in &mut pots.0 {
                if let Tag::Compound(pc) = p
                    && let Some(Tag::Compound(data)) = pc.get_mut("data")
                {
                    remap_spawner_entity_compound(data, src, dst);
                }
            }
        }
    }
}

fn remap_spawner_entity_compound(sd: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    let maps = ViaMappings::global();
    if let Some(Tag::Compound(ent)) = sd.get_mut("entity")
        && let Some(raw) = ent.get_str("id").map(str::to_owned)
    {
        let canon = canon_id(&raw);
        if maps.registry_id_by_name(RegistryKind::EntityType, dst, &canon).is_none() {
            let mapped = maps
                .registry_id_by_name(RegistryKind::EntityType, src, &canon)
                .and_then(|sid| maps.map_registry(RegistryKind::EntityType, src, dst, sid))
                .and_then(|did| maps.registry_name(RegistryKind::EntityType, dst, did))
                .unwrap_or("minecraft:pig");
            ent.put_str("id", mapped);
        }
    }
}

fn remap_item_name(raw: &str, src: ProtocolVersion, dst: ProtocolVersion, fallback: &str) -> String {
    let canon = canon_id(raw);
    if canon == "minecraft:air" {
        return canon;
    }
    let maps = ViaMappings::global();
    if maps.registry_id_by_name(RegistryKind::Item, dst, &canon).is_some() {
        return canon;
    }
    maps.registry_id_by_name(RegistryKind::Item, src, &canon)
        .and_then(|sid| maps.map_registry(RegistryKind::Item, src, dst, sid))
        .and_then(|did| maps.registry_name(RegistryKind::Item, dst, did))
        .unwrap_or(fallback)
        .to_owned()
}

fn translate_skull_profile_in_compound(
    c: &mut Compound,
    legacy_key: &str,
    modern_key: &str,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) {
    let src_mod = src.has_data_components();
    let dst_mod = dst.has_data_components();
    if src_mod == dst_mod {
        return;
    }
    if src_mod {
        // >=1.20.5 `profile` -> <=1.20.4 `SkullOwner`
        let Some(prof) = c.remove(modern_key) else {
            return;
        };
        let converted = match prof {
            Tag::String(s) => Tag::String(s),
            Tag::Compound(pc) => {
                let mut out = Compound::new();
                if let Some(name) = pc.get_str("name") {
                    out.put_str("Name", name);
                }
                if let Some(id) = pc.get("id") {
                    out.insert("Id", id.clone());
                }
                if let Some(Tag::List(props)) = pc.get("properties") {
                    let mut grouped = Compound::new();
                    for p in &props.0 {
                        if let Tag::Compound(pcomp) = p
                            && let Some(pname) = pcomp.get_str("name")
                        {
                            let mut entry = Compound::new();
                            if let Some(v) = pcomp.get_str("value") {
                                entry.put_str("Value", v);
                            }
                            if let Some(sig) = pcomp.get_str("signature") {
                                entry.put_str("Signature", sig);
                            }
                            if let Some(Tag::List(existing)) = grouped.get_mut(pname) {
                                existing.0.push(Tag::Compound(entry));
                            } else {
                                grouped.insert(pname.to_owned(), Tag::List(List(vec![Tag::Compound(entry)])));
                            }
                        }
                    }
                    if !grouped.is_empty() {
                        out.insert("Properties", Tag::Compound(grouped));
                    }
                }
                Tag::Compound(out)
            }
            other => other,
        };
        c.insert(legacy_key, converted);
    } else {
        // <=1.20.4 `SkullOwner` -> >=1.20.5 `profile`
        let Some(owner) = c.remove(legacy_key) else {
            return;
        };
        let converted = match owner {
            Tag::String(s) => Tag::String(s),
            Tag::Compound(oc) => {
                let mut out = Compound::new();
                if let Some(name) = oc.get_str("Name") {
                    out.put_str("name", name);
                }
                if let Some(id) = oc.get("Id") {
                    out.insert("id", id.clone());
                }
                if let Some(Tag::Compound(props)) = oc.get("Properties") {
                    let mut flat = Vec::new();
                    for (pname, plist) in props.iter() {
                        if let Tag::List(entries) = plist {
                            for e in &entries.0 {
                                if let Tag::Compound(ec) = e {
                                    let mut pentry = Compound::new();
                                    pentry.put_str("name", pname);
                                    if let Some(v) = ec.get_str("Value") {
                                        pentry.put_str("value", v);
                                    }
                                    if let Some(sig) = ec.get_str("Signature") {
                                        pentry.put_str("signature", sig);
                                    }
                                    flat.push(Tag::Compound(pentry));
                                }
                            }
                        }
                    }
                    if !flat.is_empty() {
                        out.insert("properties", Tag::List(List(flat)));
                    }
                }
                Tag::Compound(out)
            }
            other => other,
        };
        c.insert(modern_key, converted);
    }
}

fn translate_banner_patterns(c: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    let src_mod = src.has_data_components();
    let dst_mod = dst.has_data_components();
    if src_mod == dst_mod {
        return;
    }
    if src_mod {
        let Some(Tag::List(pats)) = c.remove("patterns") else {
            return;
        };
        let mut out = Vec::with_capacity(pats.0.len());
        for p in pats.0 {
            let Tag::Compound(pc) = p else {
                continue;
            };
            let Some(pat_name) = pc.get_str("pattern") else {
                continue;
            };
            let canon = canon_id(pat_name);
            let Some(&(code, _)) = BANNER_PATTERNS.iter().find(|&&(_, id)| id == canon) else {
                continue;
            };
            let color_idx = pc
                .get_str("color")
                .and_then(|cn| DYE_COLORS.iter().position(|&d| d == cn))
                .unwrap_or(0) as i32;
            let mut lc = Compound::new();
            lc.put_str("Pattern", code);
            lc.put_int("Color", color_idx);
            out.push(Tag::Compound(lc));
        }
        c.insert("Patterns", Tag::List(List(out)));
    } else {
        let Some(Tag::List(pats)) = c.remove("Patterns") else {
            return;
        };
        let mut out = Vec::with_capacity(pats.0.len());
        for p in pats.0 {
            let Tag::Compound(pc) = p else {
                continue;
            };
            let Some(code) = pc.get_str("Pattern") else {
                continue;
            };
            let Some(&(_, id)) = BANNER_PATTERNS.iter().find(|&&(k, _)| k == code) else {
                continue;
            };
            let color_idx = pc.get_int("Color").unwrap_or(0).clamp(0, 15) as usize;
            let mut mc = Compound::new();
            mc.put_str("pattern", id);
            mc.put_str("color", DYE_COLORS[color_idx]);
            out.push(Tag::Compound(mc));
        }
        c.insert("patterns", Tag::List(List(out)));
    }
}

fn translate_beacon_effects(c: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    let src_mod = src.has_data_components();
    let dst_mod = dst.has_data_components();
    if src_mod == dst_mod {
        return;
    }
    let maps = ViaMappings::global();
    if src_mod {
        for (modern, legacy) in [("primary_effect", "Primary"), ("secondary_effect", "Secondary")] {
            if let Some(name) = c.remove(modern).and_then(|t| t.as_str().map(str::to_owned)) {
                let canon = canon_id(&name);
                if let Some(id) = maps.registry_id_by_name(RegistryKind::MobEffect, dst, &canon) {
                    // Legacy beacon effect IDs were 1-based on <=1.20.4 (`speed` = 1)
                    c.put_int(legacy, id + 1);
                }
            }
        }
    } else {
        for (legacy, modern) in [("Primary", "primary_effect"), ("Secondary", "secondary_effect")] {
            if let Some(raw_id) = c.remove(legacy).and_then(|t| match t {
                Tag::Int(i) if i > 0 => Some(i),
                _ => None,
            }) && let Some(name) = maps.registry_name(RegistryKind::MobEffect, src, raw_id - 1)
            {
                c.put_str(modern, name);
            }
        }
    }
}

const MAX_NBT_ITEM_DEPTH: usize = 8;

/// Translate an NBT-serialized item stack inside a block entity across `<=1.20.4` (`Count`/`tag`)
/// and `>=1.20.5` (`count`/`components`), remapping item IDs and sanitizing versioned components.
fn translate_nbt_item_stack(
    ic: &mut Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) {
    if depth >= MAX_NBT_ITEM_DEPTH || ic.is_empty() {
        return;
    }
    if let Some(raw_id) = ic.get_str("id").map(str::to_owned) {
        let mapped = remap_item_name(&raw_id, src, dst, "minecraft:stone");
        ic.put_str("id", mapped);
    }

    let src_mod = src.has_data_components();
    let dst_mod = dst.has_data_components();

    match (src_mod, dst_mod) {
        (true, false) => {
            // >=1.20.5 -> <=1.20.4
            let cnt = ic
                .remove("count")
                .and_then(|t| match t {
                    Tag::Int(v) => Some(v),
                    Tag::Byte(v) => Some(v as i32),
                    _ => None,
                })
                .unwrap_or(1)
                .clamp(1, 127) as i8;
            if ic.contains_key("id") {
                ic.put_byte("Count", cnt);
            }
            if let Some(Tag::Compound(mut comps)) = ic.remove("components") {
                let tag_c = components_nbt_to_legacy_tag(&mut comps, src, dst);
                if !tag_c.is_empty() {
                    ic.insert("tag", Tag::Compound(tag_c));
                }
            }
        }
        (false, true) => {
            // <=1.20.4 -> >=1.20.5
            if let Some(cnt) = ic.remove("Count").and_then(|t| match t {
                Tag::Byte(v) => Some(v as i32),
                Tag::Int(v) => Some(v),
                _ => None,
            }) {
                ic.put_int("count", cnt.max(1));
            }
            if let Some(Tag::Compound(mut legacy)) = ic.remove("tag") {
                let comps = legacy_tag_to_components_nbt(&mut legacy, src, dst);
                if !comps.is_empty() {
                    ic.insert("components", Tag::Compound(comps));
                }
            }
        }
        (true, true) => {
            if let Some(Tag::Compound(comps)) = ic.get_mut("components") {
                sanitize_modern_components_nbt(comps, src, dst, depth);
            }
        }
        (false, false) => {
            if let Some(Tag::Compound(legacy)) = ic.get_mut("tag")
                && let Some(Tag::Compound(disp)) = legacy.get_mut("display")
            {
                if let Some(name) = disp.get_mut("Name") {
                    translate_embedded_text_field(name, src, dst);
                }
                if let Some(Tag::List(lore)) = disp.get_mut("Lore") {
                    for line in &mut lore.0 {
                        translate_embedded_text_field(line, src, dst);
                    }
                }
            }
        }
    }
}

fn components_nbt_to_legacy_tag(
    comps: &mut Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> Compound {
    let mut tag = Compound::new();
    let mut display = Compound::new();

    if let Some(mut cn) = comps
        .remove("minecraft:custom_name")
        .or_else(|| comps.remove("minecraft:item_name"))
    {
        translate_embedded_text_field(&mut cn, src, dst);
        display.insert("Name", cn);
    }
    if let Some(Tag::List(mut lore)) = comps.remove("minecraft:lore") {
        for line in &mut lore.0 {
            translate_embedded_text_field(line, src, dst);
        }
        display.insert("Lore", Tag::List(lore));
    }
    if let Some(dc) = comps.remove("minecraft:dyed_color") {
        let rgb = match dc {
            Tag::Int(v) => Some(v),
            Tag::Compound(c) => c.get_int("rgb"),
            _ => None,
        };
        if let Some(v) = rgb {
            display.put_int("color", v);
        }
    }
    if !display.is_empty() {
        tag.insert("display", Tag::Compound(display));
    }
    if let Some(Tag::Int(dmg)) = comps.remove("minecraft:damage") {
        tag.put_int("Damage", dmg);
    }
    if let Some(cmd) = comps.remove("minecraft:custom_model_data") {
        let val = match cmd {
            Tag::Int(v) => Some(v),
            Tag::Compound(c) => c
                .get("floats")
                .and_then(Tag::as_list)
                .and_then(|l| l.0.first())
                .and_then(Tag::as_f64)
                .map(|f| f as i32),
            _ => None,
        };
        if let Some(v) = val {
            tag.put_int("CustomModelData", v);
        }
    }
    if comps.remove("minecraft:unbreakable").is_some() {
        tag.put_byte("Unbreakable", 1);
    }
    for (comp_key, legacy_key) in [
        ("minecraft:enchantments", "Enchantments"),
        ("minecraft:stored_enchantments", "StoredEnchantments"),
    ] {
        if let Some(Tag::Compound(ec)) = comps.remove(comp_key) {
            let levels = ec.get("levels").and_then(Tag::as_compound).unwrap_or(&ec);
            let mut list = Vec::new();
            for (ename, lvl_tag) in levels.iter() {
                if let Some(lvl) = match lvl_tag {
                    Tag::Int(v) => Some(*v as i16),
                    Tag::Short(v) => Some(*v),
                    _ => None,
                } {
                    let mut entry = Compound::new();
                    entry.put_str("id", canon_id(ename));
                    entry.put_short("lvl", lvl);
                    list.push(Tag::Compound(entry));
                }
            }
            if !list.is_empty() {
                tag.insert(legacy_key, Tag::List(List(list)));
            }
        }
    }
    if let Some(Tag::Compound(pc)) = comps.remove("minecraft:potion_contents") {
        if let Some(p) = pc.get_str("potion") {
            tag.put_str("Potion", canon_id(p));
        }
        if let Some(col) = pc.get_int("custom_color") {
            tag.put_int("CustomPotionColor", col);
        }
    }
    if let Some(prof) = comps.remove("minecraft:profile") {
        let mut tmp = Compound::new();
        tmp.insert("profile", prof);
        translate_skull_profile_in_compound(&mut tmp, "SkullOwner", "profile", src, dst);
        if let Some(so) = tmp.remove("SkullOwner") {
            tag.insert("SkullOwner", so);
        }
    }
    if let Some(Tag::Compound(cd)) = comps.remove("minecraft:custom_data") {
        for (k, v) in cd.into_map() {
            if !tag.contains_key(&k) {
                tag.insert(k, v);
            }
        }
    }
    tag
}

fn legacy_tag_to_components_nbt(
    legacy: &mut Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> Compound {
    let mut comps = Compound::new();
    if let Some(Tag::Compound(mut disp)) = legacy.remove("display") {
        if let Some(mut name) = disp.remove("Name") {
            translate_embedded_text_field(&mut name, src, dst);
            comps.insert("minecraft:custom_name", name);
        }
        if let Some(Tag::List(mut lore)) = disp.remove("Lore") {
            for line in &mut lore.0 {
                translate_embedded_text_field(line, src, dst);
            }
            comps.insert("minecraft:lore", Tag::List(lore));
        }
        if let Some(Tag::Int(col)) = disp.remove("color") {
            if dst >= ProtocolVersion::V1_21_5 {
                comps.put_int("minecraft:dyed_color", col);
            } else {
                let mut dc = Compound::new();
                dc.put_int("rgb", col);
                comps.insert("minecraft:dyed_color", Tag::Compound(dc));
            }
        }
    }
    if let Some(Tag::Int(dmg)) = legacy.remove("Damage") {
        comps.put_int("minecraft:damage", dmg);
    }
    if let Some(Tag::Int(cmd)) = legacy.remove("CustomModelData") {
        if dst >= ProtocolVersion::V1_21_4 {
            let mut cmc = Compound::new();
            cmc.insert("floats", Tag::List(List(vec![Tag::Float(cmd as f32)])));
            comps.insert("minecraft:custom_model_data", Tag::Compound(cmc));
        } else {
            comps.put_int("minecraft:custom_model_data", cmd);
        }
    }
    if legacy.remove("Unbreakable").is_some() {
        comps.insert("minecraft:unbreakable", Tag::Compound(Compound::new()));
    }
    for (legacy_key, comp_key) in [
        ("Enchantments", "minecraft:enchantments"),
        ("StoredEnchantments", "minecraft:stored_enchantments"),
    ] {
        if let Some(Tag::List(elist)) = legacy.remove(legacy_key) {
            let mut lvls = Compound::new();
            for e in elist.0 {
                if let Tag::Compound(ec) = e
                    && let Some(id) = ec.get_str("id")
                {
                    let lvl = ec
                        .get_short("lvl")
                        .map(i32::from)
                        .or_else(|| ec.get_int("lvl"))
                        .unwrap_or(1);
                    lvls.put_int(canon_id(id), lvl);
                }
            }
            if !lvls.is_empty() {
                if dst >= ProtocolVersion::V1_21_5 {
                    comps.insert(comp_key, Tag::Compound(lvls));
                } else {
                    let mut wrap = Compound::new();
                    wrap.insert("levels", Tag::Compound(lvls));
                    comps.insert(comp_key, Tag::Compound(wrap));
                }
            }
        }
    }
    if let Some(pot) = legacy.remove("Potion") {
        let mut pc = Compound::new();
        pc.insert("potion", pot);
        if let Some(Tag::Int(col)) = legacy.remove("CustomPotionColor") {
            pc.put_int("custom_color", col);
        }
        comps.insert("minecraft:potion_contents", Tag::Compound(pc));
    }
    if let Some(so) = legacy.remove("SkullOwner") {
        let mut tmp = Compound::new();
        tmp.insert("SkullOwner", so);
        translate_skull_profile_in_compound(&mut tmp, "SkullOwner", "profile", src, dst);
        if let Some(prof) = tmp.remove("profile") {
            comps.insert("minecraft:profile", prof);
        }
    }
    if !legacy.is_empty() {
        comps.insert("minecraft:custom_data", Tag::Compound(std::mem::take(legacy)));
    }
    comps
}

fn sanitize_modern_components_nbt(
    comps: &mut Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) {
    let maps = ViaMappings::global();

    // Remove components that do not exist in `dst` (including `!removed` negation keys)
    let unsupported: Vec<String> = comps
        .keys()
        .filter(|k| {
            let stripped = k.strip_prefix('!').unwrap_or(k.as_str());
            let canon = canon_id(stripped);
            maps.registry_id_by_name(RegistryKind::DataComponentType, dst, &canon)
                .is_none()
        })
        .cloned()
        .collect();
    for k in unsupported {
        comps.remove(&k);
    }

    for text_key in ["minecraft:custom_name", "minecraft:item_name"] {
        if let Some(t) = comps.get_mut(text_key) {
            translate_embedded_text_field(t, src, dst);
        }
    }
    if let Some(Tag::List(lore)) = comps.get_mut("minecraft:lore") {
        for line in &mut lore.0 {
            translate_embedded_text_field(line, src, dst);
        }
    }

    // `enchantments` / `stored_enchantments`: `{levels: {...}}` (<=1.21.4) <-> flat `{...}` (>=1.21.5)
    let src_flat_ench = src >= ProtocolVersion::V1_21_5;
    let dst_flat_ench = dst >= ProtocolVersion::V1_21_5;
    if src_flat_ench != dst_flat_ench {
        for key in ["minecraft:enchantments", "minecraft:stored_enchantments"] {
            if let Some(Tag::Compound(mut ec)) = comps.remove(key) {
                if src_flat_ench {
                    let mut wrap = Compound::new();
                    wrap.insert("levels", Tag::Compound(ec));
                    comps.insert(key, Tag::Compound(wrap));
                } else if let Some(levels) = ec.remove("levels") {
                    comps.insert(key, levels);
                } else {
                    comps.insert(key, Tag::Compound(ec));
                }
            }
        }
    }

    // `custom_model_data`: Int (<=1.21.3) <-> `{floats: [f]}` (>=1.21.4)
    if src >= ProtocolVersion::V1_21_4 && dst < ProtocolVersion::V1_21_4 {
        if let Some(Tag::Compound(c)) = comps.remove("minecraft:custom_model_data")
            && let Some(f) = c
                .get("floats")
                .and_then(Tag::as_list)
                .and_then(|l| l.0.first())
                .and_then(Tag::as_f64)
        {
            comps.put_int("minecraft:custom_model_data", f as i32);
        }
    } else if src < ProtocolVersion::V1_21_4 && dst >= ProtocolVersion::V1_21_4
        && let Some(Tag::Int(v)) = comps.remove("minecraft:custom_model_data")
    {
        let mut c = Compound::new();
        c.insert("floats", Tag::List(List(vec![Tag::Float(v as f32)])));
        comps.insert("minecraft:custom_model_data", Tag::Compound(c));
    }

    // `dyed_color`: `{rgb: i32}` (<=1.21.4) <-> `Int` (>=1.21.5)
    if src >= ProtocolVersion::V1_21_5 && dst < ProtocolVersion::V1_21_5 {
        if let Some(Tag::Int(v)) = comps.remove("minecraft:dyed_color") {
            let mut c = Compound::new();
            c.put_int("rgb", v);
            comps.insert("minecraft:dyed_color", Tag::Compound(c));
        }
    } else if src < ProtocolVersion::V1_21_5 && dst >= ProtocolVersion::V1_21_5
        && let Some(Tag::Compound(c)) = comps.remove("minecraft:dyed_color")
        && let Some(v) = c.get_int("rgb")
    {
        comps.put_int("minecraft:dyed_color", v);
    }

    // Nested container/bundle items inside block-entity items
    for list_key in ["minecraft:container", "minecraft:bundle_contents", "minecraft:charged_projectiles"] {
        if let Some(Tag::List(list)) = comps.get_mut(list_key) {
            for entry in &mut list.0 {
                if let Tag::Compound(ec) = entry {
                    if let Some(Tag::Compound(inner)) = ec.get_mut("item") {
                        translate_nbt_item_stack(inner, src, dst, depth + 1);
                    } else {
                        translate_nbt_item_stack(ec, src, dst, depth + 1);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_entity_nbt_translates_signs_items_skulls_banners_and_spawners() {
        if ViaMappings::try_multi_version().is_err() {
            return;
        }

        // 1. Sign (26.3 NBT text -> 1.21.4 JSON string -> 26.3 NBT text)
        let mut sign = Compound::new();
        let mut front = Compound::new();
        let mut line0 = Compound::new();
        line0.put_str("text", "Hello");
        line0.put_str("color", "gold");
        front.insert(
            "messages",
            Tag::List(List(vec![Tag::Compound(line0), Tag::String("World".into())])),
        );
        sign.insert("front_text", Tag::Compound(front));
        let mut sign_tag = Tag::Compound(sign);
        translate_block_entity_nbt(
            "minecraft:sign",
            &mut sign_tag,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_4,
        );
        let msgs_1214 = sign_tag
            .as_compound()
            .unwrap()
            .get("front_text")
            .unwrap()
            .as_compound()
            .unwrap()
            .get("messages")
            .unwrap()
            .as_list()
            .unwrap();
        let s0 = msgs_1214.get_str(0).unwrap();
        assert!(s0.contains("\"text\":\"Hello\"") && s0.contains("\"color\":\"gold\""));
        assert_eq!(msgs_1214.get_str(1), Some("\"World\""));

        // Upgrade back 1.21.4 -> 26.3
        translate_block_entity_nbt(
            "minecraft:sign",
            &mut sign_tag,
            ProtocolVersion::V1_21_4,
            ProtocolVersion::V26_3,
        );
        let msgs_263 = sign_tag
            .as_compound()
            .unwrap()
            .get("front_text")
            .unwrap()
            .as_compound()
            .unwrap()
            .get("messages")
            .unwrap()
            .as_list()
            .unwrap();
        assert_eq!(msgs_263.get_compound(0).unwrap().get_str("text"), Some("Hello"));
        assert_eq!(msgs_263.get_str(1), Some("World"));

        // 2. Campfire visible items (26.3 -> 1.20.1 -> 26.3, and 26.3 -> 1.21.4)
        let mut camp = Compound::new();
        let mut item = Compound::new();
        item.put_str("id", "minecraft:beef");
        item.put_int("count", 1);
        let mut comps = Compound::new();
        comps.put_str("minecraft:custom_name", "Steak");
        comps.put_int("minecraft:damage", 2);
        let mut enchs = Compound::new();
        enchs.put_int("minecraft:sharpness", 3);
        comps.insert("minecraft:enchantments", Tag::Compound(enchs));
        comps.put_str("minecraft:swing_animation", "whack"); // 26.3-only component
        item.insert("components", Tag::Compound(comps));
        camp.insert("Items", Tag::List(List(vec![Tag::Compound(item)])));

        // 26.3 -> 1.21.4 (strips 26.3-only component, wraps enchantments in `levels`, converts custom_name to JSON)
        let mut camp_1214 = Tag::Compound(camp.clone());
        translate_block_entity_nbt(
            "minecraft:campfire",
            &mut camp_1214,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_4,
        );
        let ic_1214 = camp_1214
            .as_compound()
            .unwrap()
            .get("Items")
            .unwrap()
            .as_list()
            .unwrap()
            .get_compound(0)
            .unwrap();
        let cc_1214 = ic_1214.get("components").unwrap().as_compound().unwrap();
        assert!(!cc_1214.contains_key("minecraft:swing_animation"));
        assert_eq!(cc_1214.get_str("minecraft:custom_name"), Some("\"Steak\""));
        assert!(cc_1214
            .get("minecraft:enchantments")
            .unwrap()
            .as_compound()
            .unwrap()
            .contains_key("levels"));

        // 26.3 -> 1.20.1 (converts `count`/`components` -> `Count`/`tag`)
        let mut camp_1201 = Tag::Compound(camp);
        translate_block_entity_nbt(
            "minecraft:campfire",
            &mut camp_1201,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_20,
        );
        let ic_1201 = camp_1201
            .as_compound()
            .unwrap()
            .get("Items")
            .unwrap()
            .as_list()
            .unwrap()
            .get_compound(0)
            .unwrap();
        assert_eq!(ic_1201.get_byte("Count"), Some(1));
        assert!(!ic_1201.contains_key("components"));
        let tag_1201 = ic_1201.get("tag").unwrap().as_compound().unwrap();
        assert_eq!(tag_1201.get_int("Damage"), Some(2));
        assert_eq!(
            tag_1201.get("display").unwrap().as_compound().unwrap().get_str("Name"),
            Some("\"Steak\"")
        );

        // 3. Skull profile & Banner patterns (26.3 -> 1.20.1 -> 26.3)
        let mut skull = Compound::new();
        let mut prof = Compound::new();
        prof.put_str("name", "Notch");
        skull.insert("profile", Tag::Compound(prof));
        let mut skull_tag = Tag::Compound(skull);
        translate_block_entity_nbt(
            "minecraft:skull",
            &mut skull_tag,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_20,
        );
        assert_eq!(
            skull_tag
                .as_compound()
                .unwrap()
                .get("SkullOwner")
                .unwrap()
                .as_compound()
                .unwrap()
                .get_str("Name"),
            Some("Notch")
        );

        let mut banner = Compound::new();
        let mut pat = Compound::new();
        pat.put_str("pattern", "minecraft:stripe_bottom");
        pat.put_str("color", "red");
        banner.insert("patterns", Tag::List(List(vec![Tag::Compound(pat)])));
        let mut banner_tag = Tag::Compound(banner);
        translate_block_entity_nbt(
            "minecraft:banner",
            &mut banner_tag,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_20,
        );
        let lp = banner_tag
            .as_compound()
            .unwrap()
            .get("Patterns")
            .unwrap()
            .as_list()
            .unwrap()
            .get_compound(0)
            .unwrap();
        assert_eq!(lp.get_str("Pattern"), Some("bs"));
        assert_eq!(lp.get_int("Color"), Some(14));

        // 4. Mob spawner unknown 26.3 entity -> safe fallback on 1.20.1
        let mut sp = Compound::new();
        let mut sd = Compound::new();
        let mut ent = Compound::new();
        ent.put_str("id", "minecraft:cushion");
        sd.insert("entity", Tag::Compound(ent));
        sp.insert("SpawnData", Tag::Compound(sd));
        let mut sp_tag = Tag::Compound(sp);
        translate_block_entity_nbt(
            "minecraft:mob_spawner",
            &mut sp_tag,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_20,
        );
        let mapped_ent = sp_tag
            .as_compound()
            .unwrap()
            .get("SpawnData")
            .unwrap()
            .as_compound()
            .unwrap()
            .get("entity")
            .unwrap()
            .as_compound()
            .unwrap()
            .get_str("id")
            .unwrap();
        assert_ne!(mapped_ent, "minecraft:cushion");
        assert!(ViaMappings::global()
            .registry_id_by_name(RegistryKind::EntityType, ProtocolVersion::V1_20, mapped_ent)
            .is_some());
    }
}
