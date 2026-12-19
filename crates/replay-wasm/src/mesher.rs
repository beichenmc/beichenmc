//! Chunk store, bidirectional block-delta scrubber, Y-cut cave slicer, and
//! face-culled AO + texture-atlas chunk section mesher.

use beichen_replay::{ArenaSnapshot, BlockDelta, SECTION_VOXELS};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::palette::{self, RenderDesc};

#[inline]
pub fn item_name(id: u16) -> String {
    palette::item_name(id)
}

pub const CLASS_AIR: u8 = 0;
pub const CLASS_OPAQUE: u8 = 1;
pub const CLASS_TRANSLUCENT: u8 = 2;
pub const CLASS_CUTOUT: u8 = 3;

pub(crate) const F_BIOME_GRASS: u16 = 1 << 0;
pub(crate) const F_BIOME_FOLIAGE: u16 = 1 << 1;
pub(crate) const F_BIOME_WATER: u16 = 1 << 2;
pub(crate) const F_EMISSIVE: u16 = 1 << 3;
pub(crate) const F_CROSS: u16 = 1 << 4;
pub(crate) const F_FLUID: u16 = 1 << 5;
pub(crate) const F_HALF_SLAB: u16 = 1 << 6;
pub(crate) const F_THIN_LAYER: u16 = 1 << 7;
/// Wall-hugging cutout geometry (vines, ladders, glow lichen, sculk vein, resin clump).
pub(crate) const F_WALL_HUG: u16 = 1 << 8;
/// Upper half-slab (`y0 + 0.5 .. y0 + 1.0`).
pub(crate) const F_TOP_SLAB: u16 = 1 << 9;
/// Narrow cross-billboard (torches, lanterns, chains, candles, spikes, rods).
pub(crate) const F_NARROW_CROSS: u16 = 1 << 10;
/// Wide cross-billboard (fire, soul fire).
pub(crate) const F_WIDE_CROSS: u16 = 1 << 11;
/// Wall-hugging block that can also cling to floors (glow lichen, sculk vein, resin clump).
pub(crate) const F_FLOOR_HUG: u16 = 1 << 12;

const PADDED_DIM: usize = 18;
const PADDED_STRIDE_Z: usize = PADDED_DIM;
const PADDED_STRIDE_Y: usize = PADDED_DIM * PADDED_DIM;
const PADDED_VOXELS: usize = PADDED_DIM * PADDED_DIM * PADDED_DIM; // 5832

#[inline]
fn desc_of_slice(table: &[RenderDesc], state: u16) -> RenderDesc {
    palette::render_desc_from_slice(table, state)
}

#[inline]
fn desc_of(state: u16) -> RenderDesc {
    palette::render_desc(state)
}

#[inline]
fn is_full_opaque_desc(d: RenderDesc) -> bool {
    d.class == CLASS_OPAQUE && (d.flags & (F_HALF_SLAB | F_TOP_SLAB | F_THIN_LAYER | F_FLUID)) == 0
}

const SOURCE_HEIGHT: f32 = 8.0 / 9.0;

/// Shared corner samples in +Y quad order (SW, SE, NE, NW). Adjacent cells
/// evaluate identical integer sums even across chunk seams. Columns touching
/// water above reach the ceiling; sources outweigh shallow flowing neighbors.
fn water_heights(at: impl Fn(i32, i32, i32) -> RenderDesc) -> [f32; 4] {
    if at(0, 1, 0).water() != 0 {
        return [1.0; 4];
    }
    let mut samples = [0u8; 9];
    for (i, sample) in samples.iter_mut().enumerate() {
        let x = i as i32 % 3 - 1;
        let z = i as i32 / 3 - 1;
        *sample = at(x, 0, z).water();
        if *sample != 0 && i != 4 && at(x, 1, z).water() != 0 {
            *sample = 9;
        }
    }
    [3usize, 4, 1, 0].map(|i| {
        let mut sum = 0u16;
        let mut weight = 0u16;
        for j in [i, i + 1, i + 3, i + 4] {
            let n = samples[j];
            if n == 9 {
                return 1.0;
            }
            if n != 0 {
                let w = if n == 8 { 10 } else { 1 };
                sum += u16::from(n) * w;
                weight += w;
            }
        }
        sum as f32 / (9 * weight) as f32
    })
}

/// Representative map RGB per block using its exact Minecraft `map_color` (plus biome tint).
#[inline]
fn desc_map_rgb(d: RenderDesc, tint: [u8; 3]) -> [u8; 3] {
    if (d.flags & (F_BIOME_GRASS | F_BIOME_FOLIAGE | F_BIOME_WATER)) != 0 {
        tint
    } else {
        [d.map_r, d.map_g, d.map_b]
    }
}

/// Cohesive vanilla biome tint (avoids artificial 4x4 checkerboard artifacts from
/// raw biome-ID modulo hashing while keeping grass, foliage, and water vibrant).
fn biome_tints(biome_id: u16) -> ([u8; 3], [u8; 3], [u8; 3]) {
    // Subtle natural variation across neighboring biomes; unified crisp vanilla ocean blue.
    match biome_id % 4 {
        0 => ([132, 188, 86], [104, 166, 54], [63, 118, 228]),
        1 => ([124, 184, 88], [96, 164, 56], [63, 118, 228]),
        2 => ([138, 190, 88], [108, 168, 56], [63, 118, 228]),
        _ => ([128, 186, 84], [100, 162, 52], [63, 118, 228]),
    }
}

/// Packed vertex: 7 `f32` words = 28 bytes:
/// `[x, y, z, local_u, local_v, tile_id_f32, rgba_packed_as_f32_bits]`
/// (`local_u`/`local_v` span `0..W` and `0..H` for greedy-merged quads; the
/// WebGL 2 fragment shader tiles inside `tile_id` using `textureGrad` + `fract`
/// for crisp mipmapped greedy quads with zero atlas bleed).
pub const FLOATS_PER_VERTEX: usize = 7;

pub struct SectionMesh {
    pub cx: i32,
    pub sy: i32,
    pub cz: i32,
    pub opaque_verts: Vec<f32>,
    pub opaque_indices: Vec<u32>,
    pub trans_verts: Vec<f32>,
    pub trans_indices: Vec<u32>,
}

pub struct WorldStore {
    pub origin_x: i32,
    pub origin_z: i32,
    pub cut_y: i32,
    /// `(cx, sy, cz)` -> 4096 `BlockState(u16)` in YZX order.
    sections: FxHashMap<(i32, i32, i32), Box<[u16; SECTION_VOXELS]>>,
    /// `(cx, cz)` -> 4x4 surface biomes.
    biomes: FxHashMap<(i32, i32), [u16; 16]>,
    pub dirty: FxHashSet<(i32, i32, i32)>,
    pub delta_cursor: usize,
    pub min_y: i32,
    pub max_y: i32,
    /// Reusable padded 18×18×18 voxel neighborhood scratch buffer (zero alloc per section).
    padded_scratch: Box<[u16; PADDED_VOXELS]>,
    /// Reusable 6×16×256 greedy meshing mask scratch buffer (zero alloc per section).
    greedy_scratch: Vec<u64>,
}

impl Default for WorldStore {
    fn default() -> Self {
        Self {
            origin_x: 0,
            origin_z: 0,
            cut_y: 320,
            sections: FxHashMap::default(),
            biomes: FxHashMap::default(),
            dirty: FxHashSet::default(),
            delta_cursor: 0,
            min_y: -64,
            max_y: 320,
            padded_scratch: Box::new([0u16; PADDED_VOXELS]),
            greedy_scratch: vec![0u64; 6 * 16 * 256],
        }
    }
}

impl WorldStore {
    pub fn load_arena(&mut self, arena: &ArenaSnapshot) {
        self.load_arena_for_dim(arena, 0);
    }

    /// Load only chunks matching `dim` (`0 = Overworld, 1 = Nether, 2 = End, 3 = Lobby`).
    pub fn load_arena_for_dim(&mut self, arena: &ArenaSnapshot, dim: u8) {
        self.sections.clear();
        self.biomes.clear();
        self.dirty.clear();
        self.delta_cursor = 0;
        self.origin_x = arena.origin_x;
        self.origin_z = arena.origin_z;
        self.min_y = 320;
        self.max_y = -64;

        for ch in &arena.chunks {
            if ch.dim != dim {
                continue;
            }
            self.biomes.insert((ch.cx, ch.cz), ch.biomes_4x4);
            for sec in &ch.sections {
                let sy = sec.sy as i32;
                let voxels = Box::new(sec.to_voxels());
                let key = (ch.cx, sy, ch.cz);
                self.sections.insert(key, voxels);
                self.dirty.insert(key);
                self.min_y = self.min_y.min(sy * 16);
                self.max_y = self.max_y.max(sy * 16 + 15);
            }
        }
        if self.min_y > self.max_y {
            self.min_y = 0;
            self.max_y = 128;
        }
        self.cut_y = self.max_y + 1;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    #[inline]
    pub fn biomes_empty(&self) -> bool {
        self.biomes.is_empty()
    }

    #[inline]
    pub fn loaded_chunk_count(&self) -> u32 {
        self.biomes.len() as u32
    }

    /// Incrementally merge an 8×8-chunk region tile `.bcarena` into the active
    /// `WorldStore` without discarding previously loaded tiles, then replay any
    /// already-applied `deltas_prefix` inside the newly added chunks so streamed
    /// tiles match the exact current scrub tick.
    pub fn merge_arena_tile(
        &mut self,
        arena: &ArenaSnapshot,
        dim: u8,
        deltas_prefix: &[BlockDelta],
    ) -> u32 {
        let was_empty = self.sections.is_empty() && self.biomes.is_empty();
        let was_uncut = self.cut_y > self.max_y;
        if was_empty {
            self.origin_x = arena.origin_x;
            self.origin_z = arena.origin_z;
            self.min_y = 320;
            self.max_y = -64;
        }
        let mut newly_added: FxHashSet<(i32, i32)> = FxHashSet::default();
        for ch in &arena.chunks {
            if ch.dim != dim {
                continue;
            }
            let ckey = (ch.cx, ch.cz);
            if self.biomes.contains_key(&ckey) {
                continue;
            }
            self.biomes.insert(ckey, ch.biomes_4x4);
            newly_added.insert(ckey);
            for sec in &ch.sections {
                let sy = sec.sy as i32;
                let voxels = Box::new(sec.to_voxels());
                let key = (ch.cx, sy, ch.cz);
                self.sections.insert(key, voxels);
                self.dirty.insert(key);
                self.min_y = self.min_y.min(sy * 16);
                self.max_y = self.max_y.max(sy * 16 + 15);
            }
        }
        if newly_added.is_empty() {
            return 0;
        }
        if self.min_y > self.max_y {
            self.min_y = 0;
            self.max_y = 128;
        }
        if was_uncut || was_empty {
            self.cut_y = self.max_y + 1;
        }
        // Dirty neighboring already-loaded chunks along newly added chunk seams
        // so cross-tile face culling and ambient occlusion update cleanly.
        for &(cx, cz) in &newly_added {
            for (nx, nz) in [
                (cx - 1, cz), (cx + 1, cz), (cx, cz - 1), (cx, cz + 1),
                (cx - 1, cz - 1), (cx - 1, cz + 1), (cx + 1, cz - 1), (cx + 1, cz + 1),
            ] {
                if !newly_added.contains(&(nx, nz)) && self.biomes.contains_key(&(nx, nz)) {
                    self.mark_chunk_dirty(nx, nz);
                }
            }
        }
        // Replay already-applied block deltas falling inside the newly loaded chunks.
        for d in deltas_prefix {
            if d.dim != dim {
                continue;
            }
            if newly_added.contains(&(d.x >> 4, d.z >> 4)) {
                self.set_block(d.x, d.y as i32, d.z, d.new_state);
            }
        }
        newly_added.len() as u32
    }

    /// Reconcile only the newly streamed chunks with recorded block history.
    /// Seed regeneration can differ from the original terrain even at tick zero.
    pub fn merge_arena_tile_indexed(
        &mut self,
        arena: &ArenaSnapshot,
        dim: u8,
        all_deltas: &[BlockDelta],
        delta_cursor: usize,
        deltas_by_chunk: &FxHashMap<(u8, i32, i32), Vec<u32>>,
    ) -> u32 {
        // An unrelated tile must not change an empty world's origin or height bounds.
        if !arena.chunks.iter().any(|ch| ch.dim == dim) {
            return 0;
        }
        let was_empty = self.sections.is_empty() && self.biomes.is_empty();
        let was_uncut = self.cut_y > self.max_y;
        if was_empty {
            self.origin_x = arena.origin_x;
            self.origin_z = arena.origin_z;
            self.min_y = 320;
            self.max_y = -64;
        }
        let mut newly_added: FxHashSet<(i32, i32)> = FxHashSet::default();
        for ch in &arena.chunks {
            if ch.dim != dim {
                continue;
            }
            let ckey = (ch.cx, ch.cz);
            if self.biomes.contains_key(&ckey) {
                continue;
            }
            self.biomes.insert(ckey, ch.biomes_4x4);
            newly_added.insert(ckey);
            for sec in &ch.sections {
                let sy = sec.sy as i32;
                let voxels = Box::new(sec.to_voxels());
                let key = (ch.cx, sy, ch.cz);
                self.sections.insert(key, voxels);
                self.dirty.insert(key);
                self.min_y = self.min_y.min(sy * 16);
                self.max_y = self.max_y.max(sy * 16 + 15);
            }
        }
        if newly_added.is_empty() {
            return 0;
        }
        if self.min_y > self.max_y {
            self.min_y = 0;
            self.max_y = 128;
        }
        if was_uncut || was_empty {
            self.cut_y = self.max_y + 1;
        }
        for &(cx, cz) in &newly_added {
            for (nx, nz) in [
                (cx - 1, cz), (cx + 1, cz), (cx, cz - 1), (cx, cz + 1),
                (cx - 1, cz - 1), (cx - 1, cz + 1), (cx + 1, cz - 1), (cx + 1, cz + 1),
            ] {
                if !newly_added.contains(&(nx, nz)) && self.biomes.contains_key(&(nx, nz)) {
                    self.mark_chunk_dirty(nx, nz);
                }
            }
        }
        self.reconcile_chunks(dim, newly_added.iter().copied(), all_deltas, delta_cursor, deltas_by_chunk);
        newly_added.len() as u32
    }

    pub(crate) fn reconcile_chunks(
        &mut self,
        dim: u8,
        chunks: impl Iterator<Item = (i32, i32)>,
        all_deltas: &[BlockDelta],
        delta_cursor: usize,
        deltas_by_chunk: &FxHashMap<(u8, i32, i32), Vec<u32>>,
    ) {
        // At each position the last applied change wins. If none has happened
        // yet, the first future change tells us what was there before it.
        // Never patch the cached seed tile: another replay may use the same seed.
        let mut resolved = FxHashSet::default();
        for (cx, cz) in chunks {
            let Some(indices) = deltas_by_chunk.get(&(dim, cx, cz)) else {
                continue;
            };
            let split = indices.partition_point(|&i| (i as usize) < delta_cursor);
            let (past, future) = indices.split_at(split);
            resolved.clear();
            for &i in past.iter().rev().chain(future) {
                let d = &all_deltas[i as usize];
                let y = i32::from(d.y);
                let local = (y << 8) | ((d.z & 15) << 4) | (d.x & 15);
                if !resolved.insert(local) {
                    continue;
                }
                let state = if (i as usize) < delta_cursor {
                    d.new_state
                } else {
                    d.old_state
                };
                if self.get_block_raw(d.x, y, d.z) != state {
                    self.set_block(d.x, y, d.z, state);
                }
            }
        }
    }

    /// Evict chunks outside `max_dist` (circular Euclidean) from `(center_cx, center_cz)`
    /// to keep browser RAM bounded during long 2000×2000 UHC sessions.
    pub fn evict_far_chunks(&mut self, center_cx: i32, center_cz: i32, max_dist: i32) -> u32 {
        let max_d = max_dist.max(4) as i64;
        let max_d2 = max_d * max_d;
        let before = self.biomes.len();
        self.biomes.retain(|&(cx, cz), _| {
            let dx = (cx - center_cx) as i64;
            let dz = (cz - center_cz) as i64;
            dx * dx + dz * dz <= max_d2
        });
        let evicted = before.saturating_sub(self.biomes.len());
        if evicted == 0 {
            return 0;
        }
        self.sections.retain(|&(cx, _, cz), _| {
            let dx = (cx - center_cx) as i64;
            let dz = (cz - center_cz) as i64;
            dx * dx + dz * dz <= max_d2
        });
        self.dirty.retain(|&(cx, _, cz)| {
            let dx = (cx - center_cx) as i64;
            let dz = (cz - center_cz) as i64;
            dx * dx + dz * dz <= max_d2
        });
        evicted as u32
    }

    /// Mutate a block only if its `(cx, cz)` chunk is currently loaded in this store
    /// (prevents allocating ghost air sections for tiles that haven't streamed in yet).
    #[inline]
    pub fn set_block_in_loaded_chunk(&mut self, wx: i32, wy: i32, wz: i32, state: u16) {
        if !self.biomes.contains_key(&(wx >> 4, wz >> 4)) {
            return;
        }
        self.set_block(wx, wy, wz, state);
    }

    /// Build a lightweight distant heightmap LOD skirt (`[x, y, z, rgba_bits]`
    /// matching `SOLID_VS`/`SOLID_FS`) covering all loaded chunks at 2×2 cells
    /// per chunk (8×8 blocks/quad), inset by -0.35 Y so detailed chunk meshes
    /// win depth testing cleanly while far terrain forms a seamless horizon.
    pub fn build_lod_skirt(&self, is_nether: bool) -> (Vec<f32>, Vec<u32>) {
        let n_chunks = self.biomes.len();
        if n_chunks == 0 {
            return (Vec::new(), Vec::new());
        }
        let mut verts = Vec::with_capacity(n_chunks * 4 * 4 * 4);
        let mut idxs = Vec::with_capacity(n_chunks * 4 * 6);
        let top_scan = if is_nether {
            74.min(self.max_y).min(self.cut_y)
        } else {
            self.max_y.min(self.cut_y)
        };
        let bot_scan = self.min_y.max(if is_nether { 24 } else { -64 });

        for (&(cx, cz), &biome_arr) in &self.biomes {
            let base_wx = cx * 16;
            let base_wz = cz * 16;
            let rel_ox = (base_wx - self.origin_x) as f32;
            let rel_oz = (base_wz - self.origin_z) as f32;

            for sz in 0..2i32 {
                for sx in 0..2i32 {
                    let wx = base_wx + sx * 8 + 4;
                    let wz = base_wz + sz * 8 + 4;
                    let mut y = top_scan;
                    if is_nether {
                        while y > bot_scan {
                            if self.get_block_raw(wx, y, wz) == 0 {
                                break;
                            }
                            y -= 1;
                        }
                    }
                    let mut hit_st = 0u16;
                    let mut hit_y = bot_scan;
                    while y >= bot_scan {
                        let st = self.get_block_raw(wx, y, wz);
                        if st != 0 {
                            let d = desc_of(st);
                            // Skip leaves and thin/cross vegetation so distant LOD follows ground level
                            // rather than floating treetop plateaus.
                            let skip_canopy = d.class == CLASS_AIR
                                || d.top == 20
                                || d.top == 21
                                || (d.flags & (F_CROSS | F_THIN_LAYER)) != 0;
                            if !skip_canopy {
                                hit_st = st;
                                hit_y = y;
                                break;
                            }
                        }
                        y -= 1;
                    }
                    if hit_st == 0 {
                        continue;
                    }
                    let d = desc_of(hit_st);
                    let biome_id = biome_arr[((sz * 2) * 4 + (sx * 2)) as usize];
                    let (b_grass, b_fol, b_wat) = biome_tints(biome_id);
                    let tint = if (d.flags & F_BIOME_GRASS) != 0 {
                        b_grass
                    } else if (d.flags & F_BIOME_FOLIAGE) != 0 {
                        b_fol
                    } else if (d.flags & F_BIOME_WATER) != 0 {
                        b_wat
                    } else {
                        [d.r, d.g, d.b]
                    };
                    let rgb = desc_map_rgb(d, tint);
                    // Subtle elevation tinting adds distant terrain depth without per-block normals.
                    let elev_shade = (0.86 + ((hit_y - 48).clamp(-32, 64) as f32) * 0.0022).clamp(0.76, 1.04);
                    let col = pack_rgba_shade(rgb, elev_shade, 255);

                    let x0 = rel_ox + (sx * 8) as f32;
                    let z0 = rel_oz + (sz * 8) as f32;
                    let y0 = hit_y as f32 + 0.15;
                    let base = (verts.len() / 4) as u32;
                    verts.extend_from_slice(&[
                        x0, y0, z0 + 8.0, col,
                        x0 + 8.0, y0, z0 + 8.0, col,
                        x0 + 8.0, y0, z0, col,
                        x0, y0, z0, col,
                    ]);
                    idxs.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
                }
            }
        }
        (verts, idxs)
    }

    pub fn mark_all_dirty(&mut self) {
        self.dirty.clear();
        self.dirty.extend(self.sections.keys().copied());
    }

    pub fn mark_chunk_dirty(&mut self, cx: i32, cz: i32) {
        let min_sy = (self.min_y >> 4).max(-8);
        let max_sy = (self.max_y >> 4).min(24);
        for sy in min_sy..=max_sy {
            let key = (cx, sy, cz);
            if self.sections.contains_key(&key) {
                self.dirty.insert(key);
            }
        }
    }

    pub fn set_cut_y(&mut self, new_cut_y: i32) {
        if self.cut_y == new_cut_y {
            return;
        }
        let lo = self.cut_y.min(new_cut_y) >> 4;
        let hi = self.cut_y.max(new_cut_y) >> 4;
        self.cut_y = new_cut_y;
        // Only sections intersecting the swept Y band need re-meshing!
        for &key @ (_, sy, _) in self.sections.keys() {
            if sy >= lo - 1 && sy <= hi + 1 {
                self.dirty.insert(key);
            }
        }
    }

    #[inline]
    pub fn get_block(&self, wx: i32, wy: i32, wz: i32) -> u16 {
        if wy > self.cut_y {
            return 0;
        }
        let cx = wx >> 4;
        let sy = wy >> 4;
        let cz = wz >> 4;
        let Some(sec) = self.sections.get(&(cx, sy, cz)) else {
            return 0;
        };
        let lx = (wx & 15) as usize;
        let ly = (wy & 15) as usize;
        let lz = (wz & 15) as usize;
        sec[(ly << 8) | (lz << 4) | lx]
    }

    pub(crate) fn contains_water(&self, x: f32, y: f32, z: f32) -> bool {
        // Add the integral origin after flooring: large world offsets would
        // otherwise round away the sub-block position near a chunk boundary.
        let wx = self.origin_x + x.floor() as i32;
        let wy = y.floor() as i32;
        let wz = self.origin_z + z.floor() as i32;
        palette::with_block_render(|table| {
            let at = |dx, dy, dz| desc_of_slice(table, self.get_block(wx + dx, wy + dy, wz + dz));
            let d = at(0, 0, 0);
            let fy = y - y.floor();
            if d.water() == 0 || (d.flags & F_HALF_SLAB != 0 && fy < 0.5) {
                return false;
            }
            if d.flags & F_TOP_SLAB != 0 {
                return fy < 0.5;
            }
            let [sw, se, ne, nw] = water_heights(at);
            let u = x - x.floor();
            let v = z - z.floor();
            // The same SW–NE diagonal as push_quad(..., flip=false).
            let h = if u + v <= 1.0 {
                nw + u * (ne - nw) + v * (sw - nw)
            } else {
                se + (1.0 - u) * (sw - se) + (1.0 - v) * (ne - se)
            };
            y < wy as f32 + h
        })
    }

    pub fn set_block(&mut self, wx: i32, wy: i32, wz: i32, state: u16) {
        let cx = wx >> 4;
        let sy = wy >> 4;
        let cz = wz >> 4;
        let lx = (wx & 15) as usize;
        let ly = (wy & 15) as usize;
        let lz = (wz & 15) as usize;
        let key = (cx, sy, cz);
        // Generated tiles omit all-air sections. A recorded block can extend
        // the vertical mesh range, but must not override an explicit cave cut.
        if state != 0 && (wy < self.min_y || wy > self.max_y) {
            let uncut = self.cut_y > self.max_y;
            self.min_y = self.min_y.min(sy * 16);
            self.max_y = self.max_y.max(sy * 16 + 15);
            if uncut {
                self.cut_y = self.max_y + 1;
            }
        }
        let sec = self
            .sections
            .entry(key)
            .or_insert_with(|| Box::new([0u16; SECTION_VOXELS]));
        let idx = (ly << 8) | (lz << 4) | lx;
        if sec[idx] == state {
            return;
        }
        let old = sec[idx];
        sec[idx] = state;
        self.dirty.insert(key);

        // A replayed roof edit can change skylight below the edited section.
        // Stop at the next opaque voxel; do not remesh a whole chunk per delta.
        palette::with_block_render(|table| {
            let blocks_sky = |id| is_full_opaque_desc(desc_of_slice(table, id));
            if blocks_sky(old) == blocks_sky(state) {
                return;
            }
            for s in ((self.min_y >> 4)..=sy).rev() {
                let Some(column) = self.sections.get(&(cx, s, cz)) else { continue };
                if s < sy {
                    self.dirty.insert((cx, s, cz));
                }
                let end = if s == sy { ly } else { 16 };
                if (0..end).any(|y| blocks_sky(column[y * 256 + lz * 16 + lx])) {
                    break;
                }
            }
        });

        // AO and fluid corners depend on diagonal cells as well as face neighbors.
        for dx in -i32::from(lx == 0)..=i32::from(lx == 15) {
            for dy in -i32::from(ly == 0)..=i32::from(ly == 15) {
                for dz in -i32::from(lz == 0)..=i32::from(lz == 15) {
                    if (dx, dy, dz) != (0, 0, 0) {
                        self.mark_if_present((cx + dx, sy + dy, cz + dz));
                    }
                }
            }
        }
    }

    #[inline]
    fn mark_if_present(&mut self, key: (i32, i32, i32)) {
        if self.sections.contains_key(&key) {
            self.dirty.insert(key);
        }
    }

    /// Bidirectionally scrub `deltas` to exact `target_tick`.
    pub fn seek_tick(&mut self, deltas: &[BlockDelta], target_tick: u32) -> usize {
        // Step forward
        while self.delta_cursor < deltas.len() && deltas[self.delta_cursor].tick <= target_tick {
            let d = deltas[self.delta_cursor];
            self.set_block(d.x, d.y as i32, d.z, d.new_state);
            self.delta_cursor += 1;
        }
        // Step backward
        while self.delta_cursor > 0 && deltas[self.delta_cursor - 1].tick > target_tick {
            self.delta_cursor -= 1;
            let d = deltas[self.delta_cursor];
            self.set_block(d.x, d.y as i32, d.z, d.old_state);
        }
        self.dirty.len()
    }

    /// Render a crisp top-down Minecraft-map-style RGBA overview of the loaded arena
    /// (`size x size` covering `[origin - half .. origin + half]`), with height-step
    /// shading and Nether roof skip so the 2D minimap shows real forests, water, beaches,
    /// lava seas, and crimson/warped biomes!
    pub fn render_minimap_rgba(&self, size: usize, half_extent: i32, is_nether: bool) -> Vec<u8> {
        let mut out = vec![0u8; size * size * 4];
        let half = half_extent.max(16) as f32;
        let span = half * 2.0;
        let top_scan = if is_nether { 74.min(self.max_y) } else { self.max_y };
        let bot_scan = self.min_y.max(if is_nether { 24 } else { -64 });

        let mut prev_h = vec![64i32; size];

        for py in 0..size {
            let wz = self.origin_z + (((py as f32 + 0.5) / size as f32) * span - half).floor() as i32;
            for px in 0..size {
                let wx = self.origin_x + (((px as f32 + 0.5) / size as f32) * span - half).floor() as i32;
                let mut hit_y = bot_scan;
                let mut hit_st = 0u16;
                let mut water_depth = 0u32;

                // Scan downward for highest visible block (in Nether, skip solid upper overhang if starting inside rock)
                let mut y = top_scan;
                if is_nether {
                    while y > bot_scan {
                        let st = self.get_block_raw(wx, y, wz);
                        if st == 0 {
                            break;
                        }
                        y -= 1;
                    }
                }
                while y >= bot_scan {
                    let st = self.get_block_raw(wx, y, wz);
                    if st != 0 {
                        let d = desc_of(st);
                        if (d.flags & F_BIOME_WATER) != 0 {
                            water_depth += 1;
                            if hit_st == 0 {
                                hit_st = st;
                                hit_y = y;
                            }
                            if water_depth >= 8 {
                                break;
                            }
                        } else if d.class != CLASS_AIR {
                            if hit_st == 0 {
                                hit_st = st;
                                hit_y = y;
                            }
                            break;
                        }
                    }
                    y -= 1;
                }

                let idx = (py * size + px) * 4;
                if hit_st == 0 {
                    // Leave unloaded chunks transparent so the full Cubiomes biome map
                    // shines through cleanly underneath streamed 3D terrain!
                    out[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                    prev_h[px] = hit_y;
                    continue;
                }
                let d = desc_of(hit_st);
                let biome_tint = if (d.flags & F_BIOME_GRASS) != 0 {
                    [126, 184, 84]
                } else if (d.flags & F_BIOME_FOLIAGE) != 0 {
                    [96, 158, 52]
                } else {
                    [d.r, d.g, d.b]
                };
                let mut rgb = desc_map_rgb(d, biome_tint);
                if (d.flags & F_BIOME_WATER) != 0 {
                    let depth_f = (1.0 - (water_depth.min(8) as f32) * 0.055).max(0.55);
                    rgb = [
                        (52.0 * depth_f) as u8,
                        (116.0 * depth_f) as u8,
                        (218.0 * depth_f) as u8,
                    ];
                } else {
                    // Classic Minecraft map height-step shading from north neighbor
                    let dh = hit_y - prev_h[px];
                    let shade = if dh > 0 { 1.12 } else if dh < 0 { 0.86 } else { 1.0 };
                    rgb = [
                        ((rgb[0] as f32) * shade).clamp(0.0, 255.0) as u8,
                        ((rgb[1] as f32) * shade).clamp(0.0, 255.0) as u8,
                        ((rgb[2] as f32) * shade).clamp(0.0, 255.0) as u8,
                    ];
                }
                prev_h[px] = hit_y;
                out[idx] = rgb[0];
                out[idx + 1] = rgb[1];
                out[idx + 2] = rgb[2];
                out[idx + 3] = 255;
            }
        }
        out
    }

    #[inline]
    fn get_block_raw(&self, wx: i32, wy: i32, wz: i32) -> u16 {
        let Some(sec) = self.sections.get(&(wx >> 4, wy >> 4, wz >> 4)) else {
            return 0;
        };
        sec[(((wy & 15) as usize) << 8) | (((wz & 15) as usize) << 4) | ((wx & 15) as usize)]
    }

    /// True if there is a real solid terrain roof (ignoring leaves & current `cut_y`)
    /// directly above `(wx, wy, wz)` — used by Auto Y-Cut so valleys/oceans never
    /// false-trigger cave slicing while caves/tunnels slice cleanly!
    pub fn has_ceiling(&self, wx: i32, wy: i32, wz: i32) -> bool {
        let mut solid_above = 0u32;
        let top = (wy + 28).min(self.max_y);
        for y in (wy + 3)..=top {
            let cx = wx >> 4;
            let sy = y >> 4;
            let cz = wz >> 4;
            let Some(sec) = self.sections.get(&(cx, sy, cz)) else {
                continue;
            };
            let st = sec[(((y & 15) as usize) << 8) | (((wz & 15) as usize) << 4) | ((wx & 15) as usize)];
            if st == 0 {
                continue;
            }
            let d = desc_of(st);
            if d.class == CLASS_OPAQUE && (d.flags & F_FLUID) == 0 {
                solid_above += 1;
                if solid_above >= 2 {
                    return true;
                }
            }
        }
        false
    }

    /// Auto-detect `"nether"`, `"end"`, or `"overworld"` from sampled terrain tiles.
    pub fn detect_dimension(&self) -> &'static str {
        let mut nether: u32 = 0;
        let mut end: u32 = 0;
        let mut overworld: u32 = 0;
        for sec in self.sections.values() {
            for &st in sec.iter().step_by(32) {
                if st == 0 {
                    continue;
                }
                let d = desc_of(st);
                match d.top {
                    // Netherrack, soul sand, basalt, nether brick, crimson/warped nylium, blackstone, soul soil, wart blocks
                    42 | 43 | 44 | 54 | 82 | 84 | 86 | 87 | 88 | 89 | 90 | 91 | 94 | 95 | 96 | 97 => nether += 1,
                    // End stone
                    45 => end += 1,
                    // Grass, dirt, stone, deepslate, sand, water, leaves
                    0 | 1 | 2 | 3 | 5 | 7 | 8 | 20 | 22 | 66 => overworld += 1,
                    _ => {}
                }
            }
        }
        if nether > overworld && nether >= end {
            "nether"
        } else if end > overworld && end > nether {
            "end"
        } else {
            "overworld"
        }
    }

    /// Mesh up to `budget` dirty sections and drain them from the dirty set.
    pub fn mesh_dirty(&mut self, budget: usize) -> Vec<SectionMesh> {
        let mut keys: Vec<(i32, i32, i32)> = self.dirty.iter().copied().take(budget).collect();
        keys.sort_unstable();
        for &k in &keys {
            self.dirty.remove(&k);
        }
        palette::with_block_render(|render_table| {
            keys.into_iter()
                .map(|k| self.mesh_section_with_table(k, render_table))
                .collect()
        })
    }

    /// Mesh up to `budget` dirty sections within circular Euclidean radius `max_dist`
    /// chunks of `(center_cx, center_cz)`, prioritized closest-first.
    pub fn mark_section_dirty(&mut self, cx: i32, sy: i32, cz: i32) {
        let k = (cx, sy, cz);
        if self.sections.contains_key(&k) {
            self.dirty.insert(k);
        }
    }

    pub fn mesh_dirty_near(
        &mut self,
        center_cx: i32,
        center_cz: i32,
        max_dist: i32,
        budget: usize,
    ) -> Vec<SectionMesh> {
        self.mesh_dirty_near_smart(center_cx, center_cz, max_dist, i32::MIN, max_dist, budget)
    }

    /// Potato-friendly subsurface-culled meshing (delegates to [`Self::mesh_dirty_near_focus`]
    /// anchored at surface section `sy = 4`).
    pub fn mesh_dirty_near_smart(
        &mut self,
        center_cx: i32,
        center_cz: i32,
        max_dist: i32,
        min_sy: i32,
        near_full_dist: i32,
        budget: usize,
    ) -> Vec<SectionMesh> {
        self.mesh_dirty_near_focus(center_cx, 4, center_cz, max_dist, min_sy, near_full_dist, budget)
    }

    /// Focus-prioritized, subsurface-culled meshing:
    /// - All visible surface/focus sections (`sy >= min_sy`) mesh strictly BEFORE deep
    ///   subsurface caves (`sy < min_sy`, penalized by `+100_000_000`).
    /// - Within a tier, sections radiate strictly outward by chunk `dist_sq` (`0, 1, 2, 4, ...`)
    ///   starting directly beneath the player's feet.
    /// - Within the same chunk, sections closest vertically to `center_sy` (preferring
    ///   `sy <= center_sy`, i.e. the ground under the player's feet) mesh first.
    /// - Empty/solid-occluded sections still clear from `dirty` without consuming visible
    ///   geometry budget (up to `3 * budget` sections scanned per call).
    pub fn mesh_dirty_near_focus(
        &mut self,
        center_cx: i32,
        center_sy: i32,
        center_cz: i32,
        max_dist: i32,
        min_sy: i32,
        near_full_dist: i32,
        budget: usize,
    ) -> Vec<SectionMesh> {
        if self.dirty.is_empty() || budget == 0 {
            return Vec::new();
        }
        let max_d = max_dist.max(1) as i64;
        let max_d2 = max_d * max_d;
        let near_d = near_full_dist.max(0) as i64;
        let near_d2 = near_d * near_d;
        let mut candidates: Vec<(i64, (i32, i32, i32))> = self
            .dirty
            .iter()
            .copied()
            .filter_map(|k @ (cx, sy, cz)| {
                let dx = (cx - center_cx) as i64;
                let dz = (cz - center_cz) as i64;
                let dist_sq = dx * dx + dz * dz;
                if dist_sq > max_d2 {
                    return None;
                }
                if dist_sq > near_d2 && sy < min_sy {
                    return None;
                }
                let dy = (sy - center_sy).abs() as i64;
                let below_bonus = if sy <= center_sy { 0i64 } else { 1i64 };
                let vert_prio = (dy * 2 + below_bonus).min(63);
                let tier_offset = if sy < min_sy { 100_000_000i64 } else { 0i64 };
                let prio = tier_offset + dist_sq * 64 + vert_prio;
                Some((prio, k))
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        let scan_cap = budget.saturating_mul(3).min(candidates.len());
        if candidates.len() > scan_cap {
            candidates.select_nth_unstable_by_key(scan_cap, |&(p, k)| (p, k));
            candidates.truncate(scan_cap);
        }
        candidates.sort_unstable_by_key(|&(p, k)| (p, k));
        palette::with_block_render(|render_table| {
            let mut out = Vec::with_capacity(budget.min(candidates.len()));
            let mut non_empty = 0usize;
            for (_, k) in candidates {
                self.dirty.remove(&k);
                let mesh = self.mesh_section_with_table(k, render_table);
                let has_geom = !mesh.opaque_indices.is_empty() || !mesh.trans_indices.is_empty();
                out.push(mesh);
                if has_geom {
                    non_empty += 1;
                    if non_empty >= budget {
                        break;
                    }
                }
            }
            out
        })
    }

    pub fn mesh_section(&mut self, key: (i32, i32, i32)) -> SectionMesh {
        palette::with_block_render(|render_table| self.mesh_section_with_table(key, render_table))
    }

    /// Populate `self.padded_scratch` (18×18×18) with `(cx, sy, cz)` plus its 1-block
    /// border from up to 26 adjacent sections (≤27 HashMap lookups ONCE instead of
    /// ~100,000 per section!). Returns `(any_non_air, all_full_opaque_center)`.
    fn fill_padded_neighborhood(
        &mut self,
        cx: i32,
        sy: i32,
        cz: i32,
        render_table: &[RenderDesc],
    ) -> (bool, bool) {
        let base_wy = sy * 16;
        let cut_y = self.cut_y;
        let pad = self.padded_scratch.as_mut();
        pad.fill(0);

        let mut any_non_air = false;
        let mut all_full_opaque = true;

        // 1) Copy center 16×16×16 into pad[1..=16, 1..=16, 1..=16]
        if let Some(sec) = self.sections.get(&(cx, sy, cz)) {
            for ly in 0..16usize {
                let wy = base_wy + ly as i32;
                if wy > cut_y {
                    all_full_opaque = false;
                    continue;
                }
                let py = (ly + 1) * PADDED_STRIDE_Y;
                let sy_off = ly << 8;
                for lz in 0..16usize {
                    let dst_off = py + (lz + 1) * PADDED_STRIDE_Z + 1;
                    let src_off = sy_off | (lz << 4);
                    let row = &sec[src_off..src_off + 16];
                    pad[dst_off..dst_off + 16].copy_from_slice(row);
                    for &st in row {
                        if st == 0 {
                            all_full_opaque = false;
                        } else {
                            any_non_air = true;
                            if all_full_opaque && !is_full_opaque_desc(desc_of_slice(render_table, st)) {
                                all_full_opaque = false;
                            }
                        }
                    }
                }
            }
        }
        if !any_non_air {
            return (false, false);
        }

        // 2) Populate 6 face borders + 12 edge borders + 8 corners from neighbor sections
        //    (only 26 HashMap lookups max; skipped for missing sections which stay 0 = air).
        for dy in -1i32..=1 {
            let py_range: (usize, usize) = match dy {
                -1 => (0, 15),
                0 => (1, 0),
                _ => (17, 0),
            };
            let y_count = if dy == 0 { 16usize } else { 1usize };
            for dz in -1i32..=1 {
                let pz_range: (usize, usize) = match dz {
                    -1 => (0, 15),
                    0 => (1, 0),
                    _ => (17, 0),
                };
                let z_count = if dz == 0 { 16usize } else { 1usize };
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 && dz == 0 {
                        continue;
                    }
                    let Some(nsec) = self.sections.get(&(cx + dx, sy + dy, cz + dz)) else {
                        continue;
                    };
                    let (px0, sx0) = match dx {
                        -1 => (0usize, 15usize),
                        0 => (1usize, 0usize),
                        _ => (17usize, 0usize),
                    };
                    let x_count = if dx == 0 { 16usize } else { 1usize };
                    let n_base_wy = (sy + dy) * 16;
                    for iy in 0..y_count {
                        let sly = py_range.1 + iy;
                        if n_base_wy + sly as i32 > cut_y {
                            continue;
                        }
                        let dst_y = (py_range.0 + iy) * PADDED_STRIDE_Y;
                        let src_y = sly << 8;
                        for iz in 0..z_count {
                            let slz = pz_range.1 + iz;
                            let dst_yz = dst_y + (pz_range.0 + iz) * PADDED_STRIDE_Z + px0;
                            let src_yz = src_y | (slz << 4) | sx0;
                            if x_count == 16 {
                                pad[dst_yz..dst_yz + 16].copy_from_slice(&nsec[src_yz..src_yz + 16]);
                            } else {
                                pad[dst_yz] = nsec[src_yz];
                            }
                        }
                    }
                }
            }
        }
        (true, all_full_opaque)
    }

    /// Recordings contain block states, not lightmaps. Seed direct skylight
    /// from the loaded roof (including roofs above the cave cut) and block
    /// emission, then spread through open cells in two ordered sweeps.
    fn section_light(&self, cx: i32, sy: i32, cz: i32, table: &[RenderDesc], light: &mut [u8]) {
        let pad = &self.padded_scratch;
        for col in 0..PADDED_STRIDE_Y {
            let x = cx * 16 + (col % PADDED_DIM) as i32 - 1;
            let z = cz * 16 + (col / PADDED_DIM) as i32 - 1;
            let mut sky = 15u8;
            let top = sy * 16 + 16;
            // Group vertical probes by section, skipping absent air sections.
            let start = (top.min(self.cut_y) + 1).max(self.min_y);
            'roof: for s in (start >> 4)..=(self.max_y >> 4) {
                let Some(sec) = self.sections.get(&(x >> 4, s, z >> 4)) else { continue };
                let base = ((z & 15) * 16 + (x & 15)) as usize;
                for y in (start - s * 16).max(0) as usize..16 {
                    let st = sec[base + y * 256];
                    if st != 0 && is_full_opaque_desc(desc_of_slice(table, st)) {
                        sky = 0;
                        break 'roof;
                    }
                }
            }
            for py in (0..PADDED_DIM).rev() {
                let i = py * PADDED_STRIDE_Y + col;
                let d = desc_of_slice(table, pad[i]);
                if is_full_opaque_desc(d) {
                    sky = 0;
                    light[i] = 128 | d.light();
                } else {
                    if d.water() != 0 {
                        sky = sky.saturating_sub(1);
                    }
                    light[i] = sky.max(d.light());
                }
            }
        }
        // Only relax interior cells. The one-cell halo supplies boundary
        // conditions; never wrap the last x of one row onto the next row.
        for reverse in [false, true] {
            for y in 1..=16 {
                for z in 1..=16 {
                    let row = y * PADDED_STRIDE_Y + z * PADDED_STRIDE_Z;
                    for x in 1..=16 {
                        let i = if reverse { PADDED_VOXELS - 1 - row - x } else { row + x };
                        if light[i] >= 14 {
                            continue;
                        }
                        let neighbor = |step: usize| light[if reverse { i + step } else { i - step }] & 15;
                        let n = neighbor(1).max(neighbor(PADDED_STRIDE_Z)).max(neighbor(PADDED_STRIDE_Y));
                        light[i] = light[i].max(n.saturating_sub(2));
                    }
                }
            }
        }
    }

    fn mesh_section_with_table(&mut self, (cx, sy, cz): (i32, i32, i32), render_table: &[RenderDesc]) -> SectionMesh {
        let mut opaque_verts = Vec::new();
        let mut opaque_indices = Vec::new();
        let mut trans_verts = Vec::new();
        let mut trans_indices = Vec::new();

        if !self.sections.contains_key(&(cx, sy, cz)) {
            return SectionMesh {
                cx,
                sy,
                cz,
                opaque_verts,
                opaque_indices,
                trans_verts,
                trans_indices,
            };
        }

        let (any_non_air, all_full_opaque) =
            self.fill_padded_neighborhood(cx, sy, cz, render_table);
        if !any_non_air {
            return SectionMesh {
                cx,
                sy,
                cz,
                opaque_verts,
                opaque_indices,
                trans_verts,
                trans_indices,
            };
        }

        let pad = self.padded_scratch.as_ref();
        // Fast buried-section cull: if every voxel in this section is solid full-opaque
        // AND every single voxel on all 6 adjacent 16x16 neighbor planes is also solid
        // full-opaque, 0 faces can possibly be visible! (Massive speedup underground!)
        if all_full_opaque {
            let mut completely_buried = true;
            'bury: for a in 1..=16usize {
                for b in 1..=16usize {
                    let s_top = pad[17 * PADDED_STRIDE_Y + a * PADDED_STRIDE_Z + b];
                    let s_bot = pad[0 * PADDED_STRIDE_Y + a * PADDED_STRIDE_Z + b];
                    let s_px = pad[a * PADDED_STRIDE_Y + b * PADDED_STRIDE_Z + 17];
                    let s_nx = pad[a * PADDED_STRIDE_Y + b * PADDED_STRIDE_Z + 0];
                    let s_pz = pad[a * PADDED_STRIDE_Y + 17 * PADDED_STRIDE_Z + b];
                    let s_nz = pad[a * PADDED_STRIDE_Y + 0 * PADDED_STRIDE_Z + b];
                    if s_top == 0
                        || s_bot == 0
                        || s_px == 0
                        || s_nx == 0
                        || s_pz == 0
                        || s_nz == 0
                        || !is_full_opaque_desc(desc_of_slice(render_table, s_top))
                        || !is_full_opaque_desc(desc_of_slice(render_table, s_bot))
                        || !is_full_opaque_desc(desc_of_slice(render_table, s_px))
                        || !is_full_opaque_desc(desc_of_slice(render_table, s_nx))
                        || !is_full_opaque_desc(desc_of_slice(render_table, s_pz))
                        || !is_full_opaque_desc(desc_of_slice(render_table, s_nz))
                    {
                        completely_buried = false;
                        break 'bury;
                    }
                }
            }
            if completely_buried {
                return SectionMesh {
                    cx,
                    sy,
                    cz,
                    opaque_verts,
                    opaque_indices,
                    trans_verts,
                    trans_indices,
                };
            }
        }

        let base_wx = cx * 16;
        let base_wy = sy * 16;
        let base_wz = cz * 16;
        let rel_ox = (base_wx - self.origin_x) as f32;
        let rel_oz = (base_wz - self.origin_z) as f32;
        let biome_arr = self.biomes.get(&(cx, cz)).copied().unwrap_or([0; 16]);

        // Local inline helpers operating directly on L1-hot `pad` & `render_table` (zero HashMap, zero RefCell!)
        let pad_at = |px: usize, py: usize, pz: usize| -> u16 {
            pad[py * PADDED_STRIDE_Y + pz * PADDED_STRIDE_Z + px]
        };
        let is_occ = |px: usize, py: usize, pz: usize| -> u8 {
            let st = pad[py * PADDED_STRIDE_Y + pz * PADDED_STRIDE_Z + px];
            if st == 0 {
                0
            } else {
                is_full_opaque_desc(desc_of_slice(render_table, st)) as u8
            }
        };
        let ao_pad = |bx: usize,
                      by: usize,
                      bz: usize,
                      s1: (isize, isize, isize),
                      s2: (isize, isize, isize),
                      c: (isize, isize, isize)|
         -> u8 {
            let a = is_occ(
                (bx as isize + s1.0) as usize,
                (by as isize + s1.1) as usize,
                (bz as isize + s1.2) as usize,
            );
            let b = is_occ(
                (bx as isize + s2.0) as usize,
                (by as isize + s2.1) as usize,
                (bz as isize + s2.2) as usize,
            );
            if a != 0 && b != 0 {
                0
            } else {
                let corner = is_occ(
                    (bx as isize + c.0) as usize,
                    (by as isize + c.1) as usize,
                    (bz as isize + c.2) as usize,
                );
                3 - (a + b + corner)
            }
        };

        let mut light = [0u8; PADDED_VOXELS];
        self.section_light(cx, sy, cz, render_table, &mut light);
        let brightness = |i: usize| 0.56 + (light[i] & 15) as f32 * (0.44 / 15.0);

        // Reuse greedy_scratch across sections; track dirty slices with a 6x16-bit bitmask!
        let greedy_masks = &mut self.greedy_scratch;
        let mut dirty_slices = [0u16; 6];

        for ly in 0..16i32 {
            let wy = base_wy + ly;
            if wy > self.cut_y {
                continue;
            }
            let py = (ly + 1) as usize;
            for lz in 0..16i32 {
                let wz = base_wz + lz;
                let pz = (lz + 1) as usize;
                let row_base = py * PADDED_STRIDE_Y + pz * PADDED_STRIDE_Z;
                for lx in 0..16i32 {
                    let px = (lx + 1) as usize;
                    let st = pad[row_base + px];
                    if st == 0 {
                        continue;
                    }
                    let desc = desc_of_slice(render_table, st);
                    if desc.class == CLASS_AIR && desc.water() == 0 {
                        continue;
                    }
                    let wx = base_wx + lx;
                    let biome_id = biome_arr[((lz >> 2) * 4 + (lx >> 2)) as usize];
                    let (b_grass, b_fol, b_wat) = biome_tints(biome_id);

                    let base_rgb = if (desc.flags & F_BIOME_GRASS) != 0 {
                        b_grass
                    } else if (desc.flags & F_BIOME_FOLIAGE) != 0 {
                        b_fol
                    } else if (desc.flags & F_BIOME_WATER) != 0 {
                        b_wat
                    } else {
                        [desc.r, desc.g, desc.b]
                    };

                    let x0 = rel_ox + lx as f32;
                    let y0 = wy as f32;
                    let z0 = rel_oz + lz as f32;
                    let is_trans = desc.class == CLASS_TRANSLUCENT;

                    let local_light = brightness(row_base + px);
                    // Water is independent of its host: emit the fluid first, then
                    // keep the plant, slab, grating, etc. in its normal pass.
                    if desc.water() != 0 {
                        let at = |dx: i32, dy: i32, dz: i32| {
                            desc_of_slice(render_table, pad_at(
                                (px as i32 + dx) as usize,
                                (py as i32 + dy) as usize,
                                (pz as i32 + dz) as usize,
                            ))
                        };
                        let above = at(0, 1, 0);
                        let below = at(0, -1, 0);
                        let top = above.water() == 0 && desc.flags & F_TOP_SLAB == 0;
                        let bottom = below.water() == 0 && !is_full_opaque_desc(below)
                            && desc.flags & F_HALF_SLAB == 0;
                        let sides = [at(1, 0, 0), at(-1, 0, 0), at(0, 0, 1), at(0, 0, -1)]
                            .map(|n| n.water() == 0 && !is_full_opaque_desc(n));
                        if top || bottom || sides.contains(&true) {
                            let h = if desc.flags & F_TOP_SLAB != 0 {
                                [0.5; 4]
                            } else {
                                water_heights(at)
                            };
                            let floor = if desc.flags & F_HALF_SLAB != 0 { 0.5 } else { 0.0 };
                            let corners = [[x0, z0 + 1.0], [x0 + 1.0, z0 + 1.0],
                                           [x0 + 1.0, z0], [x0, z0]];
                            let pos = |i: usize, height: f32| [corners[i][0], y0 + height, corners[i][1]];
                            let mut quad = |points, uv, shade| {
                                let color = pack_rgba_shade(b_wat, local_light * shade, 220);
                                push_quad(&mut trans_verts, &mut trans_indices, points, uv,
                                    palette::TILE_WATER as f32, [color; 4], false);
                            };
                            let uv = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
                            if top {
                                if h == [SOURCE_HEIGHT; 4] && desc.flags & (F_BIOME_WATER | F_CROSS) != 0 {
                                    let color = pack_rgba_shade(b_wat, local_light, 220);
                                    greedy_masks[(ly * 256 + lz * 16 + lx) as usize] =
                                        pack_greedy_cell(palette::TILE_WATER, color.to_bits(), true, true);
                                    dirty_slices[0] |= 1 << ly;
                                } else {
                                    quad([0, 1, 2, 3].map(|i| pos(i, h[i])), uv, 1.0);
                                }
                            }
                            if bottom {
                                quad([3, 2, 1, 0].map(|i| pos(i, floor)), uv, 0.76);
                            }
                            for (visible, (a, b)) in sides.into_iter().zip([(1, 2), (3, 0), (0, 1), (2, 3)]) {
                                if visible {
                                    quad([pos(a, floor), pos(b, floor), pos(b, h[b]), pos(a, h[a])],
                                        [[0.0, 1.0 - floor], [1.0, 1.0 - floor],
                                         [1.0, 1.0 - h[b]], [0.0, 1.0 - h[a]]], 0.88);
                                }
                            }
                        }
                        if desc.flags & F_BIOME_WATER != 0 || desc.class == CLASS_AIR {
                            continue;
                        }
                    }

                    // Wall-hugging cutout geometry (vines, ladders, glow_lichen, sculk_vein, resin_clump)
                    if (desc.flags & F_WALL_HUG) != 0 {
                        let tile_f = desc.side as f32;
                        let shade = if (desc.flags & F_EMISSIVE) != 0 { 1.0 } else { 0.90 * local_light };
                        let col = pack_rgba_shade(base_rgb, shade, 255);
                        let (verts, idxs) = (&mut opaque_verts, &mut opaque_indices);
                        let unit_uv = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
                        let eps = 0.04f32;
                        let is_wall = |nx: usize, ny: usize, nz: usize| -> bool {
                            let nst = pad_at(nx, ny, nz);
                            if nst == 0 {
                                return false;
                            }
                            let nd = desc_of_slice(render_table, nst);
                            nd.class == CLASS_OPAQUE
                                || (nd.class == CLASS_CUTOUT
                                    && (nd.flags & (F_CROSS | F_THIN_LAYER | F_WALL_HUG)) == 0)
                        };
                        let mut any_wall = false;
                        // +X east wall
                        if is_wall(px + 1, py, pz) {
                            any_wall = true;
                            let xw = x0 + 1.0 - eps;
                            let q = [[xw, y0, z0], [xw, y0, z0 + 1.0], [xw, y0 + 1.0, z0 + 1.0], [xw, y0 + 1.0, z0]];
                            push_quad(verts, idxs, q, unit_uv, tile_f, [col; 4], false);
                            push_quad(verts, idxs, [q[1], q[0], q[3], q[2]], unit_uv, tile_f, [col; 4], false);
                        }
                        // -X west wall
                        if is_wall(px - 1, py, pz) {
                            any_wall = true;
                            let xw = x0 + eps;
                            let q = [[xw, y0, z0 + 1.0], [xw, y0, z0], [xw, y0 + 1.0, z0], [xw, y0 + 1.0, z0 + 1.0]];
                            push_quad(verts, idxs, q, unit_uv, tile_f, [col; 4], false);
                            push_quad(verts, idxs, [q[1], q[0], q[3], q[2]], unit_uv, tile_f, [col; 4], false);
                        }
                        // +Z south wall
                        if is_wall(px, py, pz + 1) {
                            any_wall = true;
                            let zw = z0 + 1.0 - eps;
                            let q = [[x0 + 1.0, y0, zw], [x0, y0, zw], [x0, y0 + 1.0, zw], [x0 + 1.0, y0 + 1.0, zw]];
                            push_quad(verts, idxs, q, unit_uv, tile_f, [col; 4], false);
                            push_quad(verts, idxs, [q[1], q[0], q[3], q[2]], unit_uv, tile_f, [col; 4], false);
                        }
                        // -Z north wall
                        if is_wall(px, py, pz - 1) {
                            any_wall = true;
                            let zw = z0 + eps;
                            let q = [[x0, y0, zw], [x0 + 1.0, y0, zw], [x0 + 1.0, y0 + 1.0, zw], [x0, y0 + 1.0, zw]];
                            push_quad(verts, idxs, q, unit_uv, tile_f, [col; 4], false);
                            push_quad(verts, idxs, [q[1], q[0], q[3], q[2]], unit_uv, tile_f, [col; 4], false);
                        }
                        // Floor (-Y) for glow_lichen / sculk_vein / resin_clump
                        if (desc.flags & F_FLOOR_HUG) != 0 && is_wall(px, py - 1, pz) {
                            any_wall = true;
                            let yf = y0 + eps;
                            let q = [[x0, yf, z0 + 1.0], [x0 + 1.0, yf, z0 + 1.0], [x0 + 1.0, yf, z0], [x0, yf, z0]];
                            push_quad(verts, idxs, q, unit_uv, tile_f, [col; 4], false);
                        }
                        // Ceiling (+Y)
                        if is_wall(px, py + 1, pz) {
                            any_wall = true;
                            let yc = y0 + 1.0 - eps;
                            let q = [[x0, yc, z0], [x0 + 1.0, yc, z0], [x0 + 1.0, yc, z0 + 1.0], [x0, yc, z0 + 1.0]];
                            push_quad(verts, idxs, q, unit_uv, tile_f, [col; 4], false);
                            push_quad(verts, idxs, [q[3], q[2], q[1], q[0]], unit_uv, tile_f, [col; 4], false);
                        }
                        if !any_wall {
                            // Free-hanging vine fallback: thin centered vertical sheet
                            let xm = x0 + 0.5;
                            let q = [[xm, y0, z0 + 0.08], [xm, y0, z0 + 0.92], [xm, y0 + 1.0, z0 + 0.92], [xm, y0 + 1.0, z0 + 0.08]];
                            push_quad(verts, idxs, q, unit_uv, tile_f, [col; 4], false);
                            push_quad(verts, idxs, [q[1], q[0], q[3], q[2]], unit_uv, tile_f, [col; 4], false);
                        }
                        continue;
                    }

                    // Crossed billboards (tall grass, flowers, cobweb, fire, torches, saplings, spikes, crops)
                    if (desc.flags & F_CROSS) != 0 {
                        let tile_f = desc.side as f32;
                        let is_wide = (desc.flags & F_WIDE_CROSS) != 0;
                        let is_narrow = (desc.flags & F_NARROW_CROSS) != 0;
                        let inset = if is_wide {
                            0.06f32
                        } else if is_narrow {
                            0.26f32
                        } else {
                            0.15f32
                        };
                        let hi_x = 1.0 - inset;
                        let hi_y = if desc.water() != 0 {
                            1.0
                        } else if is_wide {
                            0.98f32
                        } else if is_narrow {
                            0.84f32
                        } else {
                            0.96f32
                        };
                        let shade = if (desc.flags & F_EMISSIVE) != 0 { 1.0 } else { 0.92 * local_light };
                        let col = pack_rgba_shade(base_rgb, shade, 255);
                        let (verts, idxs) = (&mut opaque_verts, &mut opaque_indices);
                        let unit_uv = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
                        // Diagonal 1 (both sides)
                        push_quad(
                            verts,
                            idxs,
                            [
                                [x0 + inset, y0, z0 + inset],
                                [x0 + hi_x, y0, z0 + hi_x],
                                [x0 + hi_x, y0 + hi_y, z0 + hi_x],
                                [x0 + inset, y0 + hi_y, z0 + inset],
                            ],
                            unit_uv,
                            tile_f,
                            [col; 4],
                            false,
                        );
                        push_quad(
                            verts,
                            idxs,
                            [
                                [x0 + hi_x, y0, z0 + hi_x],
                                [x0 + inset, y0, z0 + inset],
                                [x0 + inset, y0 + hi_y, z0 + inset],
                                [x0 + hi_x, y0 + hi_y, z0 + hi_x],
                            ],
                            unit_uv,
                            tile_f,
                            [col; 4],
                            false,
                        );
                        // Diagonal 2 (both sides)
                        push_quad(
                            verts,
                            idxs,
                            [
                                [x0 + hi_x, y0, z0 + inset],
                                [x0 + inset, y0, z0 + hi_x],
                                [x0 + inset, y0 + hi_y, z0 + hi_x],
                                [x0 + hi_x, y0 + hi_y, z0 + inset],
                            ],
                            unit_uv,
                            tile_f,
                            [col; 4],
                            false,
                        );
                        push_quad(
                            verts,
                            idxs,
                            [
                                [x0 + inset, y0, z0 + hi_x],
                                [x0 + hi_x, y0, z0 + inset],
                                [x0 + hi_x, y0 + hi_y, z0 + inset],
                                [x0 + inset, y0 + hi_y, z0 + hi_x],
                            ],
                            unit_uv,
                            tile_f,
                            [col; 4],
                            false,
                        );
                        continue;
                    }

                    // Height shaping for fluids, bottom/top slabs, thin snow/carpets/rails/petals
                    let is_top_slab = (desc.flags & F_TOP_SLAB) != 0;
                    let is_cutout_flat = !is_top_slab && desc.class == CLASS_CUTOUT && (desc.flags & F_THIN_LAYER) != 0;
                    let mut fluid_top_low = false;
                    let y_bot = if is_top_slab { y0 + 0.5 } else { y0 };
                    let y_top = if is_top_slab {
                        y0 + 1.0
                    } else if is_cutout_flat {
                        y0 + 0.03
                    } else if (desc.flags & F_THIN_LAYER) != 0 {
                        y0 + 0.125
                    } else if (desc.flags & F_HALF_SLAB) != 0 {
                        y0 + 0.5
                    } else if (desc.flags & F_FLUID) != 0 {
                        let above = pad_at(px, py + 1, pz);
                        if above != 0 && desc_of_slice(render_table, above).top == desc.top {
                            y0 + 1.0
                        } else {
                            fluid_top_low = true;
                            y0 + 0.86
                        }
                    } else {
                        y0 + 1.0
                    };
                    let is_full_height =
                        (desc.flags & (F_HALF_SLAB | F_TOP_SLAB | F_THIN_LAYER)) == 0 && !fluid_top_low;

                    let (verts, idxs) = if is_trans {
                        (&mut trans_verts, &mut trans_indices)
                    } else {
                        (&mut opaque_verts, &mut opaque_indices)
                    };
                    let alpha = if is_trans { 220u8 } else { 255u8 };
                    let emissive = (desc.flags & F_EMISSIVE) != 0;

                    // 6 faces: +Y, -Y, +X, -X, +Z, -Z
                    const FACES: [(isize, isize, isize, f32); 6] = [
                        (0, 1, 0, 1.00),  // +Y top
                        (0, -1, 0, 0.56), // -Y bottom
                        (1, 0, 0, 0.85),  // +X east
                        (-1, 0, 0, 0.82), // -X west
                        (0, 0, 1, 0.74),  // +Z south
                        (0, 0, -1, 0.76), // -Z north
                    ];

                    for (fi, &(dx, dy, dz, dir_shade)) in FACES.iter().enumerate() {
                        if is_cutout_flat && fi != 0 {
                            continue;
                        }
                        let nb = pad_at(
                            (px as isize + dx) as usize,
                            (py as isize + dy) as usize,
                            (pz as isize + dz) as usize,
                        );
                        if nb != 0 {
                            let nd = desc_of_slice(render_table, nb);
                            let nb_full = (nd.flags
                                & (F_HALF_SLAB | F_TOP_SLAB | F_THIN_LAYER | F_FLUID | F_CROSS | F_WALL_HUG))
                                == 0;
                            if desc.class == CLASS_OPAQUE && nd.class == CLASS_OPAQUE && nb_full {
                                continue;
                            }
                            if (desc.flags & F_FLUID) != 0 && (nd.flags & F_FLUID) != 0 && desc.top == nd.top {
                                continue;
                            }
                            if is_trans && nd.class == CLASS_TRANSLUCENT {
                                continue;
                            }
                            if is_trans && nd.class == CLASS_OPAQUE && nb_full {
                                continue;
                            }
                        }

                        // Select face tile & tint (grass_block side is pre-colored so don't double-tint side/bottom!)
                        let (tile, face_rgb) = match fi {
                            0 => (desc.top, base_rgb),
                            1 => (
                                desc.bottom,
                                if desc.top != desc.bottom && (desc.flags & F_BIOME_GRASS) != 0 {
                                    [255, 255, 255]
                                } else {
                                    base_rgb
                                },
                            ),
                            _ => (
                                desc.side,
                                if desc.top != desc.side && (desc.flags & F_BIOME_GRASS) != 0 {
                                    [255, 255, 255]
                                } else {
                                    base_rgb
                                },
                            ),
                        };

                        let ao_levels = match fi {
                            0 => [
                                ao_pad(px, py + 1, pz, (-1, 0, 0), (0, 0, 1), (-1, 0, 1)),
                                ao_pad(px, py + 1, pz, (1, 0, 0), (0, 0, 1), (1, 0, 1)),
                                ao_pad(px, py + 1, pz, (1, 0, 0), (0, 0, -1), (1, 0, -1)),
                                ao_pad(px, py + 1, pz, (-1, 0, 0), (0, 0, -1), (-1, 0, -1)),
                            ],
                            1 => [
                                ao_pad(px, py - 1, pz, (-1, 0, 0), (0, 0, -1), (-1, 0, -1)),
                                ao_pad(px, py - 1, pz, (1, 0, 0), (0, 0, -1), (1, 0, -1)),
                                ao_pad(px, py - 1, pz, (1, 0, 0), (0, 0, 1), (1, 0, 1)),
                                ao_pad(px, py - 1, pz, (-1, 0, 0), (0, 0, 1), (-1, 0, 1)),
                            ],
                            2 => [
                                ao_pad(px + 1, py, pz, (0, -1, 0), (0, 0, 1), (0, -1, 1)),
                                ao_pad(px + 1, py, pz, (0, -1, 0), (0, 0, -1), (0, -1, -1)),
                                ao_pad(px + 1, py, pz, (0, 1, 0), (0, 0, -1), (0, 1, -1)),
                                ao_pad(px + 1, py, pz, (0, 1, 0), (0, 0, 1), (0, 1, 1)),
                            ],
                            3 => [
                                ao_pad(px - 1, py, pz, (0, -1, 0), (0, 0, -1), (0, -1, -1)),
                                ao_pad(px - 1, py, pz, (0, -1, 0), (0, 0, 1), (0, -1, 1)),
                                ao_pad(px - 1, py, pz, (0, 1, 0), (0, 0, 1), (0, 1, 1)),
                                ao_pad(px - 1, py, pz, (0, 1, 0), (0, 0, -1), (0, 1, -1)),
                            ],
                            4 => [
                                ao_pad(px, py, pz + 1, (-1, 0, 0), (0, -1, 0), (-1, -1, 0)),
                                ao_pad(px, py, pz + 1, (1, 0, 0), (0, -1, 0), (1, -1, 0)),
                                ao_pad(px, py, pz + 1, (1, 0, 0), (0, 1, 0), (1, 1, 0)),
                                ao_pad(px, py, pz + 1, (-1, 0, 0), (0, 1, 0), (-1, 1, 0)),
                            ],
                            _ => [
                                ao_pad(px, py, pz - 1, (1, 0, 0), (0, -1, 0), (1, -1, 0)),
                                ao_pad(px, py, pz - 1, (-1, 0, 0), (0, -1, 0), (-1, -1, 0)),
                                ao_pad(px, py, pz - 1, (-1, 0, 0), (0, 1, 0), (-1, 1, 0)),
                                ao_pad(px, py, pz - 1, (1, 0, 0), (0, 1, 0), (1, 1, 0)),
                            ],
                        };

                        let outside = (row_base + px) as isize + dx
                            + dy * PADDED_STRIDE_Y as isize + dz * PADDED_STRIDE_Z as isize;
                        let face_light = brightness(outside as usize).max(local_light);
                        const AO_CURVE: [f32; 4] = [0.64, 0.76, 0.89, 1.00];
                        let cols = [0, 1, 2, 3].map(|i| {
                            let s = if emissive {
                                1.0
                            } else {
                                dir_shade * face_light * AO_CURVE[ao_levels[i] as usize]
                            };
                            pack_rgba_shade(face_rgb, s, alpha)
                        });

                        let uniform_ao = ao_levels[0] == ao_levels[1]
                            && ao_levels[1] == ao_levels[2]
                            && ao_levels[2] == ao_levels[3];
                        let is_hollow_cage = tile == 118 || tile == 119 || tile == 120;
                        let can_greedy = uniform_ao
                            && !is_hollow_cage
                            && (is_full_height || (fi == 0 && fluid_top_low));

                        if can_greedy {
                            let (slice_d, u, v) = match fi {
                                0 | 1 => (ly as usize, lx as usize, lz as usize),
                                2 | 3 => (lx as usize, lz as usize, ly as usize),
                                _ => (lz as usize, lx as usize, ly as usize),
                            };
                            let cell = pack_greedy_cell(
                                tile,
                                cols[0].to_bits(),
                                is_trans,
                                fi == 0 && fluid_top_low,
                            );
                            greedy_masks[(fi * 16 + slice_d) * 256 + v * 16 + u] = cell;
                            dirty_slices[fi] |= 1u16 << slice_d;
                            continue;
                        }

                        // Non-uniform AO or special block geometry -> exact 1×1 quad
                        let tile_f = tile as f32;
                        let (pos, uvs) = match fi {
                            0 => {
                                let base_uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
                                let rot = if matches!(
                                    tile,
                                    0 | 2 | 3 | 5 | 6 | 7 | 8 | 9 | 23 | 24 | 42 | 43 | 45 | 50
                                        | 58 | 59 | 60 | 61 | 62 | 63 | 66 | 82 | 84 | 91 | 94
                                        | 95 | 96 | 97
                                ) {
                                    let h = (wx.wrapping_mul(374_761_393))
                                        ^ (wy.wrapping_mul(668_265_263))
                                        ^ (wz.wrapping_mul(1_274_126_177));
                                    ((h >> 16) & 3) as usize
                                } else {
                                    0
                                };
                                (
                                    [
                                        [x0, y_top, z0 + 1.0],
                                        [x0 + 1.0, y_top, z0 + 1.0],
                                        [x0 + 1.0, y_top, z0],
                                        [x0, y_top, z0],
                                    ],
                                    [
                                        base_uvs[rot],
                                        base_uvs[(rot + 1) & 3],
                                        base_uvs[(rot + 2) & 3],
                                        base_uvs[(rot + 3) & 3],
                                    ],
                                )
                            }
                            1 => (
                                [
                                    [x0, y_bot, z0],
                                    [x0 + 1.0, y_bot, z0],
                                    [x0 + 1.0, y_bot, z0 + 1.0],
                                    [x0, y_bot, z0 + 1.0],
                                ],
                                [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                            ),
                            2 => (
                                [
                                    [x0 + 1.0, y_bot, z0 + 1.0],
                                    [x0 + 1.0, y_bot, z0],
                                    [x0 + 1.0, y_top, z0],
                                    [x0 + 1.0, y_top, z0 + 1.0],
                                ],
                                [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
                            ),
                            3 => (
                                [
                                    [x0, y_bot, z0],
                                    [x0, y_bot, z0 + 1.0],
                                    [x0, y_top, z0 + 1.0],
                                    [x0, y_top, z0],
                                ],
                                [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
                            ),
                            4 => (
                                [
                                    [x0, y_bot, z0 + 1.0],
                                    [x0 + 1.0, y_bot, z0 + 1.0],
                                    [x0 + 1.0, y_top, z0 + 1.0],
                                    [x0, y_top, z0 + 1.0],
                                ],
                                [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
                            ),
                            _ => (
                                [
                                    [x0 + 1.0, y_bot, z0],
                                    [x0, y_bot, z0],
                                    [x0, y_top, z0],
                                    [x0 + 1.0, y_top, z0],
                                ],
                                [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
                            ),
                        };

                        let flip = (ao_levels[0] + ao_levels[2]) < (ao_levels[1] + ao_levels[3]);
                        push_quad(verts, idxs, pos, uvs, tile_f, cols, flip);

                        // Hollow cutout cages (spawner / trial_spawner): also emit a slightly inset
                        // inward-facing quad so the opposite interior cage bars show through the gaps.
                        if is_hollow_cage {
                            let in_shift = 0.004f32;
                            let in_pos = [
                                [pos[0][0] - dx as f32 * in_shift, pos[0][1] - dy as f32 * in_shift, pos[0][2] - dz as f32 * in_shift],
                                [pos[3][0] - dx as f32 * in_shift, pos[3][1] - dy as f32 * in_shift, pos[3][2] - dz as f32 * in_shift],
                                [pos[2][0] - dx as f32 * in_shift, pos[2][1] - dy as f32 * in_shift, pos[2][2] - dz as f32 * in_shift],
                                [pos[1][0] - dx as f32 * in_shift, pos[1][1] - dy as f32 * in_shift, pos[1][2] - dz as f32 * in_shift],
                            ];
                            let in_uvs = [uvs[0], uvs[3], uvs[2], uvs[1]];
                            let in_col = pack_rgba_shade(face_rgb, dir_shade * face_light * 0.72, alpha);
                            push_quad(verts, idxs, in_pos, in_uvs, tile_f, [in_col; 4], false);
                        }
                    }
                }
            }
        }

        // Pass B: 2D greedy rectangle expansion over ONLY non-empty slices via bitmask!
        for fi in 0..6usize {
            let mut smask = dirty_slices[fi];
            while smask != 0 {
                let d = smask.trailing_zeros() as usize;
                smask &= smask - 1;
                let slice_off = (fi * 16 + d) * 256;
                for v in 0..16usize {
                    let mut u = 0usize;
                    while u < 16 {
                        let cell = greedy_masks[slice_off + v * 16 + u];
                        if cell == 0 {
                            u += 1;
                            continue;
                        }
                        // Expand width along u
                        let mut w = 1usize;
                        while u + w < 16 && greedy_masks[slice_off + v * 16 + u + w] == cell {
                            w += 1;
                        }
                        // Expand height along v
                        let mut h = 1usize;
                        'expand_h: while v + h < 16 {
                            let row = slice_off + (v + h) * 16;
                            for du in 0..w {
                                if greedy_masks[row + u + du] != cell {
                                    break 'expand_h;
                                }
                            }
                            h += 1;
                        }
                        // Clear consumed rectangle (keeps reusable scratch zeroed for next section!)
                        for dv in 0..h {
                            let row = slice_off + (v + dv) * 16;
                            for du in 0..w {
                                greedy_masks[row + u + du] = 0;
                            }
                        }

                        let (tile, col_bits, is_trans, fluid_top_low) = unpack_greedy_cell(cell);
                        let col = f32::from_bits(col_bits);
                        let tile_f = tile as f32;
                        let wf = w as f32;
                        let hf = h as f32;
                        let (verts, idxs) = if is_trans {
                            (&mut trans_verts, &mut trans_indices)
                        } else {
                            (&mut opaque_verts, &mut opaque_indices)
                        };

                        let (pos, uvs) = match fi {
                            0 => {
                                let x0 = rel_ox + u as f32;
                                let z0 = rel_oz + v as f32;
                                let height = if !fluid_top_low {
                                    1.0
                                } else if tile == palette::TILE_WATER {
                                    SOURCE_HEIGHT
                                } else {
                                    0.86
                                };
                                let yt = (base_wy + d as i32) as f32 + height;
                                (
                                    [
                                        [x0, yt, z0 + hf],
                                        [x0 + wf, yt, z0 + hf],
                                        [x0 + wf, yt, z0],
                                        [x0, yt, z0],
                                    ],
                                    [[0.0, hf], [wf, hf], [wf, 0.0], [0.0, 0.0]],
                                )
                            }
                            1 => {
                                let x0 = rel_ox + u as f32;
                                let z0 = rel_oz + v as f32;
                                let y0 = (base_wy + d as i32) as f32;
                                (
                                    [
                                        [x0, y0, z0],
                                        [x0 + wf, y0, z0],
                                        [x0 + wf, y0, z0 + hf],
                                        [x0, y0, z0 + hf],
                                    ],
                                    [[0.0, 0.0], [wf, 0.0], [wf, hf], [0.0, hf]],
                                )
                            }
                            2 => {
                                let x1 = rel_ox + d as f32 + 1.0;
                                let z0 = rel_oz + u as f32;
                                let y0 = (base_wy + v as i32) as f32;
                                (
                                    [
                                        [x1, y0, z0 + wf],
                                        [x1, y0, z0],
                                        [x1, y0 + hf, z0],
                                        [x1, y0 + hf, z0 + wf],
                                    ],
                                    [[0.0, hf], [wf, hf], [wf, 0.0], [0.0, 0.0]],
                                )
                            }
                            3 => {
                                let x0 = rel_ox + d as f32;
                                let z0 = rel_oz + u as f32;
                                let y0 = (base_wy + v as i32) as f32;
                                (
                                    [
                                        [x0, y0, z0],
                                        [x0, y0, z0 + wf],
                                        [x0, y0 + hf, z0 + wf],
                                        [x0, y0 + hf, z0],
                                    ],
                                    [[0.0, hf], [wf, hf], [wf, 0.0], [0.0, 0.0]],
                                )
                            }
                            4 => {
                                let x0 = rel_ox + u as f32;
                                let y0 = (base_wy + v as i32) as f32;
                                let z1 = rel_oz + d as f32 + 1.0;
                                (
                                    [
                                        [x0, y0, z1],
                                        [x0 + wf, y0, z1],
                                        [x0 + wf, y0 + hf, z1],
                                        [x0, y0 + hf, z1],
                                    ],
                                    [[0.0, hf], [wf, hf], [wf, 0.0], [0.0, 0.0]],
                                )
                            }
                            _ => {
                                let x0 = rel_ox + u as f32;
                                let y0 = (base_wy + v as i32) as f32;
                                let z0 = rel_oz + d as f32;
                                (
                                    [
                                        [x0 + wf, y0, z0],
                                        [x0, y0, z0],
                                        [x0, y0 + hf, z0],
                                        [x0 + wf, y0 + hf, z0],
                                    ],
                                    [[0.0, hf], [wf, hf], [wf, 0.0], [0.0, 0.0]],
                                )
                            }
                        };
                        push_quad(verts, idxs, pos, uvs, tile_f, [col; 4], false);
                        u += w;
                    }
                }
            }
        }

        SectionMesh {
            cx,
            sy,
            cz,
            opaque_verts,
            opaque_indices,
            trans_verts,
            trans_indices,
        }
    }
}

#[inline]
fn pack_greedy_cell(tile: u16, col_bits: u32, is_trans: bool, fluid_top_low: bool) -> u64 {
    (col_bits as u64)
        | ((tile as u64) << 32)
        | ((is_trans as u64) << 48)
        | ((fluid_top_low as u64) << 49)
        | (1u64 << 63)
}

#[inline]
fn unpack_greedy_cell(cell: u64) -> (u16, u32, bool, bool) {
    let col_bits = cell as u32;
    let tile = ((cell >> 32) & 0xFFFF) as u16;
    let is_trans = ((cell >> 48) & 1) != 0;
    let fluid_top_low = ((cell >> 49) & 1) != 0;
    (tile, col_bits, is_trans, fluid_top_low)
}

#[inline]
fn pack_rgba_shade(rgb: [u8; 3], shade: f32, alpha: u8) -> f32 {
    let r = ((rgb[0] as f32 * shade).round().clamp(0.0, 255.0)) as u32;
    let g = ((rgb[1] as f32 * shade).round().clamp(0.0, 255.0)) as u32;
    let b = ((rgb[2] as f32 * shade).round().clamp(0.0, 255.0)) as u32;
    let packed = r | (g << 8) | (b << 16) | ((alpha as u32) << 24);
    f32::from_bits(packed)
}

#[inline]
fn push_quad(
    verts: &mut Vec<f32>,
    idxs: &mut Vec<u32>,
    pos: [[f32; 3]; 4],
    uvs: [[f32; 2]; 4],
    tile_f: f32,
    cols: [f32; 4],
    flip: bool,
) {
    let base = (verts.len() / FLOATS_PER_VERTEX) as u32;
    for i in 0..4 {
        verts.push(pos[i][0]);
        verts.push(pos[i][1]);
        verts.push(pos[i][2]);
        verts.push(uvs[i][0]);
        verts.push(uvs[i][1]);
        verts.push(tile_f);
        verts.push(cols[i]);
    }
    if flip {
        idxs.extend_from_slice(&[base, base + 1, base + 3, base + 1, base + 2, base + 3]);
    } else {
        idxs.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn water_world() -> WorldStore {
        palette::load_blocks_json(br#"{
            "state_fields":["props","light","solid_render","blocks_motion","air","map_color","emissive","fluid"],
            "blocks":[
                {"name":"minecraft:air","state_min":0,"state_max":0},
                {"name":"minecraft:water","property_keys":["level"],"property_values":[["7","0","8"]],"state_min":1,"state_max":3},
                {"name":"minecraft:seagrass","state_min":4,"state_max":4},
                {"name":"minecraft:kelp_plant","state_min":5,"state_max":5},
                {"name":"minecraft:oak_slab","property_keys":["waterlogged","type"],"property_values":[["false","true"],["bottom","top"]],"state_min":6,"state_max":8},
                {"name":"minecraft:lava","state_min":9,"state_max":9},
                {"name":"minecraft:stone","state_min":10,"state_max":10}
            ],
            "states":[
                [[],0,false,false,true,0,false,"minecraft:empty"],
                [[0],0,false,false,false,0,false,["minecraft:flowing_water",1,false,false,false,true]],
                [[1],0,false,false,false,0,false,["minecraft:water",8,true,false,false,true]],
                [[2],0,false,false,false,0,false,["minecraft:flowing_water",8,false,true,false,true]],
                [[],0,false,false,false,0,false,"minecraft:water"],
                [[],0,false,false,false,0,false,"minecraft:water"],
                [[0,0],0,false,true,false,0,false,"minecraft:empty"],
                [[1,0],0,false,true,false,0,false,"minecraft:water"],
                [[1,1],0,false,true,false,0,false,"minecraft:water"],
                [[],15,false,false,false,0,false,["minecraft:lava",8,true,false,false,false]],
                [[],0,true,true,false,0,false,"minecraft:empty"]
            ]
        }"#).unwrap();
        WorldStore::default()
    }

    #[test]
    fn probe_matches_sloping_water_across_chunk_boundary_and_large_origin() {
        let mut world = water_world();
        world.origin_x = 20_000_000;
        world.origin_z = -20_000_000;
        let (x, z) = (world.origin_x, world.origin_z);
        world.set_block(x - 1, 0, z, 2);
        world.set_block(x, 0, z, 1);
        assert!(world.contains_water(-0.02, 0.8, 0.1));
        assert!(world.contains_water(0.02, 0.75, 0.1));
        assert!(!world.contains_water(0.98, 0.2, 0.1));
        let mesh = world.mesh_section((x >> 4, 0, z >> 4));
        for q in mesh.trans_verts.chunks_exact(4 * FLOATS_PER_VERTEX) {
            assert!(!q.chunks_exact(FLOATS_PER_VERTEX).all(|p| p[0] == 0.0));
        }
        world.set_block(x, 1, z, 3);
        assert!(world.contains_water(0.98, 0.99, 0.1));
        assert!(world.contains_water(0.98, 1.8, 0.1));
        assert!(!world.contains_water(0.98, 1.9, 0.1));
    }

    #[test]
    fn plants_keep_cutouts_and_share_one_unbroken_water_surface() {
        let mut world = water_world();
        for (x, id) in [(0, 2), (1, 4), (2, 5)] {
            world.set_block(x, 0, 0, id);
            assert!(world.contains_water(x as f32 + 0.5, 0.85, 0.5));
        }
        let mesh = world.mesh_section((0, 0, 0));
        assert_eq!(mesh.opaque_indices.len(), 2 * 4 * 6);
        assert!(mesh.trans_verts.chunks_exact(4 * FLOATS_PER_VERTEX).any(|q| {
            q.chunks_exact(FLOATS_PER_VERTEX).all(|p| p[1] == SOURCE_HEIGHT)
                && q[0] == 0.0 && q[FLOATS_PER_VERTEX] == 3.0
        }));
    }

    #[test]
    fn waterlogged_slab_excludes_solid_half_and_lava_is_not_water() {
        let mut world = water_world();
        for (id, low, high) in [(6, false, false), (7, false, true), (8, true, false), (9, false, false)] {
            world.set_block(0, 0, 0, id);
            assert_eq!(world.contains_water(0.5, 0.25, 0.5), low);
            assert_eq!(world.contains_water(0.5, 0.75, 0.5), high);
        }
    }

    #[test]
    fn cave_cut_keeps_roof_shade_and_lava_lights_adjacent_floor() {
        let mut world = water_world();
        world.set_block(8, 0, 8, 10);
        let floor = |w: &mut WorldStore| {
            let mesh = w.mesh_section((0, 0, 0));
            mesh.opaque_verts.chunks_exact(4 * FLOATS_PER_VERTEX)
                .find(|q| q.chunks_exact(FLOATS_PER_VERTEX).all(|p| p[1] == 1.0))
                .unwrap()[6].to_bits() as u8
        };
        let open = floor(&mut world);
        for x in 0..16 {
            for z in 0..16 {
                world.set_block(x, 20, z, 10);
            }
        }
        world.set_cut_y(5);
        let cave = floor(&mut world);
        assert!(cave < open);
        world.set_block(9, 1, 8, 9);
        assert!(floor(&mut world) > cave);
    }
}
