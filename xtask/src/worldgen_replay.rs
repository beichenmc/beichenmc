//! Promotion replay for the worldgen-diff harness.
//!
//! Vanilla runs `LevelChunk.postProcessGeneration`
//! when a proto chunk is promoted to a full chunk, so a saved reference chunk
//! holds the neighbour-shape updates of every mark worldgen recorded. The
//! harness runs the same replay (`beichen_world::offline::OfflineLevel` +
//! `post_process_generation`) over the decorated chunks before it compares,
//! so the diff measures what a FULL chunk holds.

use std::collections::HashMap;
use std::time::Instant;

use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_worldgen::feature::region::FeatureChunk;

use beichen_world::offline::OfflineLevel;

/// Promote every chunk of `chunks` (rect plus ring) in position order, then
/// write the replayed block states of the `rect` chunks back into them with
/// their live heightmaps. Returns the number of block cells the replay
/// changed; prints the replay cost to stderr.
pub fn promote_chunks(
    chunks: &mut HashMap<(i32, i32), FeatureChunk>,
    rect: [i32; 4],
    dimension: &str,
) -> Result<u64, String> {
    let Some(sample) = chunks.values().next() else {
        return Ok(0);
    };
    let range = HeightRange {
        min_y: sample.sections.min_y,
        height: sample.sections.height as usize,
    };
    let mut level = OfflineLevel::new(range, dimension)?;
    let mut keys: Vec<(i32, i32)> = chunks.keys().copied().collect();
    keys.sort_unstable();
    for &(cx, cz) in &keys {
        let pos = ChunkPos::new(cx, cz);
        level.insert_proto(pos, &chunks[&(cx, cz)]);
    }
    // Vanilla only promotes a chunk after `initializeLight`/`lightChunk`
    // (`ChunkStatus.LIGHT`), so the shape pass at promotion reads real light.
    level.init_light();

    let t0 = Instant::now();
    level.promote_all(keys.iter().map(|&(cx, cz)| ChunkPos::new(cx, cz)));
    let replay_us = t0.elapsed().as_micros();

    let [cx0, cz0, cx1, cz1] = rect;
    let mut changed = 0u64;
    let mut rect_chunks = 0u64;
    for cz in cz0..=cz1 {
        for cx in cx0..=cx1 {
            let Some(fc) = chunks.get_mut(&(cx, cz)) else {
                continue;
            };
            rect_chunks += 1;
            for y in range.min_y..range.max_y() {
                for lz in 0..16usize {
                    for lx in 0..16usize {
                        let pos = BlockPos::new(cx * 16 + lx as i32, y, cz * 16 + lz as i32);
                        let replayed = level.world.block_state(pos);
                        if fc.sections.get(lx, y, lz) != replayed {
                            fc.sections.set(lx, y, lz, replayed);
                            fc.heightmaps.maintain_after_write(&fc.sections, lx, lz, y, replayed);
                            changed += 1;
                        }
                    }
                }
            }
        }
    }
    let marks: usize = keys.iter().map(|k| chunks[k].sections.post_processing.len()).sum();
    eprintln!(
        "promotion replay: {} chunks ({rect_chunks} in rect), {marks} marks, {:.3} ms ({:.1} us/chunk), {changed} cells changed",
        keys.len(),
        replay_us as f64 / 1000.0,
        replay_us as f64 / keys.len().max(1) as f64,
    );
    Ok(changed)
}
