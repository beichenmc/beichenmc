use super::{Arena, CapturedLiveChunk};
use base64::{Engine, engine::general_purpose::STANDARD};
use beichen_replay::{ArenaChunk, ArenaSection, ArenaSnapshot, SECTION_VOXELS};
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Tile {
    dim: u8,
    cx: i32,
    cz: i32,
    pub(super) data: String,
}

/// Snapshot exactly one resident chunk. Clip partial boundary chunks before
/// constructing the palette, so even unused entries cannot describe other areas.
pub(super) fn encode(chunk: CapturedLiveChunk, arena: Arena) -> anyhow::Result<Tile> {
    let (dim, cx, cz) = (chunk.dim, chunk.cx, chunk.cz);
    let mut sections = Vec::new();
    let mut biomes_4x4 = [0; 16];
    let mut columns = Vec::with_capacity(256);
    for z in 0..16 {
        for x in 0..16 {
            if arena.contains((cx * 16 + x) as f64, (cz * 16 + z) as f64) {
                columns.push((x as usize, z as usize));
            }
        }
    }
    let mut voxels = [0; SECTION_VOXELS];
    for (index, section) in chunk.sections.into_iter().enumerate() {
        let Some(section) = section else { continue };
        if section.has_only_air() { continue; }
        for &(x, z) in &columns {
            if x % 4 == 0 && z % 4 == 0 {
                biomes_4x4[z + x / 4] = section.biomes.get(x, 0, z);
            }
            for y in 0..16 {
                voxels[(y << 8) | (z << 4) | x] = section.get_block(x, y, z).0;
            }
        }
        let sy = i8::try_from((chunk.min_y >> 4) + index as i32)?;
        if let Some(section) = ArenaSection::from_voxels(sy, &voxels) {
            sections.push(section);
        }
    }
    let snapshot = ArenaSnapshot {
        mc_data_version: mc_world::DATA_VERSION as u32,
        origin_x: 0, origin_z: 0,
        min_cx: cx, max_cx: cx, min_cz: cz, max_cz: cz,
        chunks: vec![ArenaChunk { dim, cx, cz, biomes_4x4, sections }],
    };
    let bytes = snapshot.encode_gzip().map_err(|e| anyhow::anyhow!("tile encoding failed: {e:?}"))?;
    Ok(Tile { dim, cx, cz, data: STANDARD.encode(bytes) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::BlockState;
    use mc_world::section::Section;
    use std::sync::Arc;

    #[test]
    fn negative_boundary_tile_excludes_private_voxels_and_palette_entries() {
        let mut section = Section::empty();
        section.set_block(14, 2, 0, BlockState(14)); // x = -2, outside
        section.set_block(15, 2, 0, BlockState(1));  // x = -1, inside
        let chunk = CapturedLiveChunk {
            dim: 3, cx: -1, cz: 0, min_y: -64, captured_at_tick: 10,
            sections: vec![Some(Arc::new(section))],
        };
        let tile = encode(chunk, Arena(3, 0., 0., 1.)).unwrap();
        let arena = ArenaSnapshot::decode_gzip(&STANDARD.decode(tile.data).unwrap()).unwrap();
        let decoded = &arena.chunks[0];
        assert_eq!((decoded.dim, decoded.cx, decoded.cz), (3, -1, 0));
        let section = &decoded.sections[0];
        assert_eq!(section.sy, -4);
        assert!(!section.palette.contains(&14));
        let voxels = section.to_voxels();
        assert_eq!(voxels[(2 << 8) | 14], 0);
        assert_eq!(voxels[(2 << 8) | 15], 1);
    }
}
