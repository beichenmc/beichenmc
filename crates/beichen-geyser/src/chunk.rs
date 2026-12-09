//! Java 26.4 `LevelChunkWithLight` -> Bedrock Edition `LevelChunk` subchunk translator.
//!
//! Translates Java 26.4's 16x16x16 `PalettedContainer` block & biome sections (YZX order:
//! `(y << 8) | (z << 4) | x`) into Bedrock Version 9 subchunks (XZY order:
//! `(x << 8) | (z << 4) | y`, packed into little-endian `u32` words with NO bit-spanning
//! across words) + optional layer-1 waterlogging + 3D paletted biome sections + border byte
//! + Bedrock Network LE-VarInt NBT block entities.

use anyhow::{bail, Result};
use beichen_bedrock::bridge::convert_java_block_entity_nbt;
use mc_nbt::Compound;
use mc_protocol::{Decode, VarInt};
use rustc_hash::FxHashMap;

use crate::mapping::BedrockMappings;
use crate::proto::io::{BedrockBlockPos, BedrockWriter};
use crate::proto::nbt::write_network_nbt_compound;

/// Decoded Bedrock `LevelChunk` payload ready for `encode_level_chunk`.
#[derive(Debug, Clone)]
pub struct EncodedBedrockChunk {
    pub sub_chunk_count: u32,
    pub payload: Vec<u8>,
}

/// Decoded Java initial-chunk block entity `(world_pos, block_entity_type_id, tag)`.
#[derive(Debug, Clone)]
pub struct JavaChunkBlockEntity {
    pub pos: BedrockBlockPos,
    pub entity_type: i32,
    pub tag: Compound,
}

/// Translate raw Java 26.4 `chunk_sections` bytes (from `LevelChunkWithLight.chunk_data`)
/// into a Bedrock `LevelChunk` payload with no trailing block entities.
///
/// `section_count`: 24 for Overworld (`y = -64..320`, `min_section_y = -4`),
/// 16 for Nether/End (`y = 0..256`, `min_section_y = 0`).
pub fn translate_java_chunk_to_bedrock(
    java_sections: &[u8],
    section_count: usize,
    min_section_y: i8,
) -> Result<EncodedBedrockChunk> {
    translate_java_chunk_to_bedrock_with_entities(java_sections, section_count, min_section_y, &[])
}

/// Translate raw Java 26.4 `chunk_sections` bytes plus initial-chunk block entities
/// into a Bedrock `LevelChunk` payload.
pub fn translate_java_chunk_to_bedrock_with_entities(
    java_sections: &[u8],
    section_count: usize,
    min_section_y: i8,
    block_entities: &[JavaChunkBlockEntity],
) -> Result<EncodedBedrockChunk> {
    let maps = BedrockMappings::global();
    let mut r = java_sections;
    // (sub_y, layer0_blocks_xzy, optional_layer1_water_xzy, bedrock_biomes_xzy)
    let mut sections: Vec<(i8, Vec<u32>, Option<Vec<u32>>, Vec<u32>)> =
        Vec::with_capacity(section_count);

    for idx in 0..section_count {
        if r.is_empty() {
            break;
        }
        // Java 26.1+/26.4 ChunkSection wire format:
        // `non_empty_block_count: i16`, `fluid_count: i16`,
        // `blocks: PalettedContainer(4096, max_indirect=8)`,
        // `biomes: PalettedContainer(4096, max_indirect=8)`.
        let _non_empty = i16::decode(&mut r).map_err(|e| anyhow::anyhow!("chunk non_empty: {e}"))?;
        let _fluid_count =
            i16::decode(&mut r).map_err(|e| anyhow::anyhow!("chunk fluid_count: {e}"))?;
        let java_blocks = decode_java_paletted_container(&mut r, 4096, 8)?;
        let java_biomes = decode_java_paletted_container(&mut r, 4096, 8)?;

        // Re-index Java YZX `(y<<8)|(z<<4)|x` -> Bedrock XZY `(x<<8)|(z<<4)|y`
        let mut bedrock_blocks = vec![maps.air_runtime_id; 4096];
        let mut bedrock_water: Option<Vec<u32>> = None;
        let mut bedrock_biomes = vec![1u32; 4096];
        for y in 0..16usize {
            let y_yzx = y << 8;
            for z in 0..16usize {
                let yz_yzx = y_yzx | (z << 4);
                let z_xzy = z << 4;
                for x in 0..16usize {
                    let java_idx = yz_yzx | x;
                    let bedrock_idx = (x << 8) | z_xzy | y;
                    let (rid, is_waterlogged) =
                        maps.java_block_state_to_bedrock_full(java_blocks[java_idx]);
                    bedrock_blocks[bedrock_idx] = rid;
                    if is_waterlogged {
                        let layer1 = bedrock_water
                            .get_or_insert_with(|| vec![maps.air_runtime_id; 4096]);
                        layer1[bedrock_idx] = maps.water_runtime_id;
                    }
                    let jbiome = java_biomes[java_idx].max(0) as u32;
                    bedrock_biomes[bedrock_idx] = maps.java_biome_id_to_bedrock(jbiome);
                }
            }
        }
        sections.push((
            min_section_y.wrapping_add(idx as i8),
            bedrock_blocks,
            bedrock_water,
            bedrock_biomes,
        ));
    }

    // Trim trailing all-air (and non-waterlogged) sections from the top to minimize wire bandwidth.
    let mut non_empty_sections = sections.len();
    while non_empty_sections > 0 {
        let (_, ref blocks, ref water, _) = sections[non_empty_sections - 1];
        let all_air = water.is_none() && blocks.iter().all(|&b| b == maps.air_runtime_id);
        if all_air {
            non_empty_sections -= 1;
        } else {
            break;
        }
    }

    let mut w = BedrockWriter::with_capacity(
        non_empty_sections * 512 + section_count * 16 + block_entities.len() * 64 + 64,
    );

    // 1. Subchunks (Version 9: `[version=9][num_storages=1|2][sub_y: i8][layer0][optional layer1]`)
    for (sub_y, blocks, water, _) in sections.iter().take(non_empty_sections) {
        w.write_u8(9); // Subchunk version 9
        w.write_u8(if water.is_some() { 2 } else { 1 });
        w.write_i8(*sub_y);
        encode_bedrock_paletted_storage(&mut w, blocks);
        if let Some(layer1) = water {
            encode_bedrock_paletted_storage(&mut w, layer1);
        }
    }

    // 2. 3D Paletted Biomes (one 4096-entry paletted storage per dimension section;
    //    `encode_bedrock_paletted_storage` collapses uniform sections to single-valued `0x01`).
    let biome_sections = section_count.max(1);
    let default_biome = maps.java_biome_name_to_bedrock("minecraft:plains");
    for i in 0..biome_sections {
        if let Some((_, _, _, biomes)) = sections.get(i) {
            encode_bedrock_paletted_storage(&mut w, biomes);
        } else {
            w.write_u8(0x01);
            w.write_var_i32(default_biome as i32);
        }
    }

    // 3. Border blocks count = 0 (Education Edition feature, required byte)
    w.write_u8(0);

    // 4. Initial-chunk Bedrock block entities (consecutive Network LE-VarInt NBT root compounds).
    for be in block_entities {
        let bedrock_nbt = convert_java_block_entity_nbt(be.pos, be.entity_type, &be.tag, maps);
        write_network_nbt_compound(&mut w, "", &bedrock_nbt);
    }

    Ok(EncodedBedrockChunk {
        sub_chunk_count: non_empty_sections as u32,
        payload: w.into_bytes(),
    })
}

/// Decode a Java 26.4 (`1.21.5+`, omitted long-array length) `PalettedContainer`.
///
/// - `bpe == 0`: single-valued (`VarInt` id, zero data longs).
/// - `1..=max_indirect`: indirect palette (`VarInt` len + entries) packed at `bpe` bits/entry.
/// - `bpe > max_indirect`: global/direct palette packed at the wire `bpe` bits/entry (never hardcoded).
fn decode_java_paletted_container(
    r: &mut &[u8],
    entries: usize,
    max_indirect: u8,
) -> Result<Vec<i32>> {
    if r.is_empty() {
        bail!("EOF reading Java PalettedContainer bits_per_entry");
    }
    let bpe = r[0];
    *r = &r[1..];

    if bpe == 0 {
        let val = VarInt::decode(r)
            .map_err(|e| anyhow::anyhow!("single palette value: {e}"))?
            .0;
        return Ok(vec![val; entries]);
    }
    if bpe > 32 {
        bail!("invalid Java PalettedContainer bits_per_entry {bpe}");
    }

    let (eff_bpe, palette) = if bpe <= max_indirect {
        let pal_len = VarInt::decode(r)
            .map_err(|e| anyhow::anyhow!("palette len: {e}"))?
            .0;
        if !(0..=4096).contains(&pal_len) {
            bail!("invalid Java palette length {pal_len}");
        }
        let mut pal = Vec::with_capacity(pal_len as usize);
        for _ in 0..pal_len {
            pal.push(
                VarInt::decode(r)
                    .map_err(|e| anyhow::anyhow!("palette entry: {e}"))?
                    .0,
            );
        }
        (bpe as usize, Some(pal))
    } else {
        // Direct/global palette: honor exact wire `bpe` (e.g. 16 for 26.4 blocks, 7+ for biomes).
        (bpe as usize, None)
    };

    let entries_per_long = 64 / eff_bpe;
    let long_count = entries.div_ceil(entries_per_long);
    let mask = if eff_bpe == 64 {
        u64::MAX
    } else {
        (1u64 << eff_bpe) - 1
    };
    let mut out = Vec::with_capacity(entries);

    for _ in 0..long_count {
        let word = u64::decode(r).map_err(|e| anyhow::anyhow!("palette data word: {e}"))?;
        for slot in 0..entries_per_long {
            if out.len() >= entries {
                break;
            }
            let raw = ((word >> (slot * eff_bpe)) & mask) as usize;
            let mapped = match &palette {
                Some(pal) => pal.get(raw).copied().unwrap_or(0),
                None => raw as i32,
            };
            out.push(mapped);
        }
    }
    Ok(out)
}

/// Encode 4096 Bedrock block/biome runtime IDs (already in XZY order) into Bedrock network paletted storage.
pub fn encode_bedrock_paletted_storage(w: &mut BedrockWriter, blocks: &[u32]) {
    let mut palette: Vec<u32> = Vec::with_capacity(16);
    let mut index_map: FxHashMap<u32, u32> = FxHashMap::default();
    let mut indices: Vec<u32> = Vec::with_capacity(blocks.len());

    for &rid in blocks {
        let idx = *index_map.entry(rid).or_insert_with(|| {
            let next = palette.len() as u32;
            palette.push(rid);
            next
        });
        indices.push(idx);
    }

    if palette.len() <= 1 {
        // Single-valued network palette: header = `(0 << 1) | 1 = 0x01`, followed by single ZigZag runtime ID.
        w.write_u8(0x01);
        let single = palette.first().copied().unwrap_or(0) as i32;
        w.write_var_i32(single);
        return;
    }

    // Choose smallest legal Bedrock bits-per-block (`1, 2, 3, 4, 5, 6, 8, 16`).
    let bpb: u8 = match palette.len() {
        2 => 1,
        3..=4 => 2,
        5..=8 => 3,
        9..=16 => 4,
        17..=32 => 5,
        33..=64 => 6,
        65..=256 => 8,
        _ => 16,
    };

    // Header byte: `(bpb << 1) | 1` (LSB 1 = network runtime IDs, 0 = persistence NBT)
    w.write_u8((bpb << 1) | 1);

    let blocks_per_word = 32usize / usize::from(bpb);
    let word_count = indices.len().div_ceil(blocks_per_word);
    let bpb_usize = usize::from(bpb);

    for word_idx in 0..word_count {
        let mut word = 0u32;
        let base = word_idx * blocks_per_word;
        for slot in 0..blocks_per_word {
            if let Some(&pal_idx) = indices.get(base + slot) {
                word |= pal_idx << (slot * bpb_usize);
            }
        }
        w.write_u32_le(word);
    }

    // Network palette: `VarInt32(count)` followed by `count` ZigZag `VarInt32` runtime IDs.
    w.write_var_i32(palette.len() as i32);
    for rid in palette {
        w.write_var_i32(rid as i32);
    }
}
