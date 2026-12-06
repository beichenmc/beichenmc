//! The offline harness's old chunks (`--old-world DIR`): the world's region files read by the harness, behind the
//! same [`OldChunkSource`] trait the server implements over its own storage (beichen-world `old_chunks.rs`).
//!
//! Same semantics as the server's source, memoised per chunk for the harness's sweeps: `is_old_chunk` is the
//! chunk's blending record (`IOWorker.isOldChunk`), `blending_data` is
//! `getOrUpdateBlendingData` with the sides that face a chunk of the other generation.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use mc_data::math::ChunkPos;
use mc_world::chunk::HeightRange;
use mc_world::ChunkStore;
use mc_worldgen::blender::Blender;
use mc_worldgen::blending::BlendingData;
use mc_worldgen::old_chunks::{blender_for, calculate_blending_data, OldChunkSource, StoredOldChunk};

use beichen_world::old_chunks::ChunkOldView;

/// The old chunks of a pregen world, read from its region files.
pub struct OldBlend {
    store: Mutex<ChunkStore>,
    /// Whether the chunk at a position is old (has blending data), memoised.
    old: Mutex<HashMap<(i32, i32), bool>>,
    /// The calculated `BlendingData` of an old chunk, memoised.
    data: Mutex<HashMap<(i32, i32), Option<BlendingData>>>,
}

impl OldBlend {
    /// Opens the region files of `dir` (an overworld world directory).
    pub fn open(dir: &Path) -> Result<Self, String> {
        let store = ChunkStore::open(dir, HeightRange::OVERWORLD).map_err(|e| format!("open old world: {e}"))?;
        Ok(Self {
            store: Mutex::new(store),
            old: Mutex::new(HashMap::new()),
            data: Mutex::new(HashMap::new()),
        })
    }

    /// The stored chunk at `pos` when it is old (has blending data): a generated neighbour of the reference is
    /// not regenerated from the terrain, it is the stored final chunk (vanilla reads the chunk from storage).
    pub fn load_old(&self, pos: ChunkPos) -> Option<mc_world::Chunk> {
        if !self.is_old_chunk(pos) {
            return None;
        }
        self.store.lock().unwrap().load(pos).ok().flatten()
    }

    /// `Blender.of(region)` for the new chunk at `(cx, cz)` over this world's old chunks.
    pub fn blender_at(&self, cx: i32, cz: i32) -> Blender {
        blender_for(self, ChunkPos::new(cx, cz))
    }
}

impl OldChunkSource for OldBlend {
    fn is_old_chunk(&self, pos: ChunkPos) -> bool {
        let key = (pos.x, pos.z);
        if let Some(&v) = self.old.lock().unwrap().get(&key) {
            return v;
        }
        let v = self
            .store
            .lock()
            .unwrap()
            .load(pos)
            .ok()
            .flatten()
            .is_some_and(|c| c.blending.is_some());
        self.old.lock().unwrap().insert(key, v);
        v
    }

    fn stored_old_chunk(&self, pos: ChunkPos) -> Option<StoredOldChunk> {
        if !self.is_old_chunk(pos) {
            return None;
        }
        let chunk = self.store.lock().unwrap().load(pos).ok().flatten()?;
        let packed = chunk.blending.as_ref()?;
        let (min_section, max_section) = (packed.min_section, packed.max_section);
        let heights = packed.heights.clone();
        Some(StoredOldChunk {
            min_section,
            max_section,
            heights,
            content: Box::new(ChunkOldView(chunk)),
        })
    }

    fn blending_data(&self, pos: ChunkPos) -> Option<BlendingData> {
        let key = (pos.x, pos.z);
        if let Some(v) = self.data.lock().unwrap().get(&key) {
            return v.clone();
        }
        let value = calculate_blending_data(self, pos);
        self.data.lock().unwrap().insert(key, value.clone());
        value
    }
}
