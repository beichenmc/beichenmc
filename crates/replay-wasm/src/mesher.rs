//! Chunk store, bidirectional block-delta scrubber, Y-cut cave slicer, and
//! face-culled AO + texture-atlas chunk section mesher.

use beichen_replay::{ArenaSnapshot, BlockDelta, SECTION_VOXELS};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::palette;

#[inline]
pub fn item_name(id: u16) -> String {
    palette::item_name(id)
}

pub const CLASS_AIR: u8 = 0;
pub const CLASS_OPAQUE: u8 = 1;
pub const CLASS_TRANSLUCENT: u8 = 2;
pub const CLASS_CUTOUT: u8 = 3;

pub(crate) const F_BIOME_GRASS: u8 = 1 << 0;
pub(crate) const F_BIOME_FOLIAGE: u8 = 1 << 1;
pub(crate) const F_BIOME_WATER: u8 = 1 << 2;
pub(crate) const F_EMISSIVE: u8 = 1 << 3;
pub(crate) const F_CROSS: u8 = 1 << 4;
pub(crate) const F_FLUID: u8 = 1 << 5;
pub(crate) const F_HALF_SLAB: u8 = 1 << 6;
pub(crate) const F_THIN_LAYER: u8 = 1 << 7;

#[derive(Clone, Copy)]
struct RenderDesc {
    class: u8,
    top: u8,
    side: u8,
    bottom: u8,
    r: u8,
    g: u8,
    b: u8,
    flags: u8,
}

#[inline]
fn desc_of(state: u16) -> RenderDesc {
    let raw = palette::packed_desc(state);
    RenderDesc {
        class: (raw & 0xFF) as u8,
        top: ((raw >> 8) & 0xFF) as u8,
        side: ((raw >> 16) & 0xFF) as u8,
        bottom: ((raw >> 24) & 0xFF) as u8,
        r: ((raw >> 32) & 0xFF) as u8,
        g: ((raw >> 40) & 0xFF) as u8,
        b: ((raw >> 48) & 0xFF) as u8,
        flags: ((raw >> 56) & 0xFF) as u8,
    }
}

/// Representative map RGB per atlas tile for the crisp 2D top-down minimap.
fn tile_map_rgb(tile: u8, tint: [u8; 3]) -> [u8; 3] {
    let base: [u8; 3] = match tile {
        0 => [102, 168, 66],      // grass
        1 | 2 => [134, 96, 67],   // dirt
        3 | 4 | 61 => [128, 128, 130], // stone/cobble/andesite
        5 | 65 | 66 => [78, 78, 86],   // deepslate
        6 => [54, 54, 58],        // bedrock
        7 | 10 => [219, 206, 152],// sand/sandstone
        8 => [198, 114, 54],      // red sand
        9 => [138, 134, 132],     // gravel
        12..=19 => [156, 122, 74],// planks/logs
        20 => [66, 132, 46],      // leaves
        21 => [226, 162, 186],    // cherry leaves
        22 => [56, 118, 224],     // water
        23 => [236, 108, 28],     // lava
        24 => [236, 242, 248],    // snow
        25 => [156, 196, 242],    // ice
        26 | 103 => [36, 24, 56], // obsidian
        42 | 86 | 87 => [118, 46, 46], // netherrack
        43 | 94 => [86, 66, 52],  // soul sand/soil
        44 | 90 | 91 | 93 | 95 => [66, 64, 72], // basalt/blackstone
        45 => [216, 212, 156],    // end stone
        46 | 102 => [236, 178, 82], // glowstone/shroomlight
        50 => [92, 140, 48],      // moss
        54 | 117 => [68, 30, 36], // nether brick
        81 => [162, 72, 34],      // magma
        82 | 83 | 96 | 98 | 99 => [152, 32, 42], // crimson
        84 | 85 | 97 | 100 | 101 => [36, 146, 134], // warped
        118 | 119 | 120 => [48, 62, 74], // spawner / trial spawner
        121 => [148, 102, 62],           // leaf litter
        122 => [124, 174, 72],           // wildflowers
        123 => [226, 162, 186],          // pink petals
        124 => [112, 78, 44],            // podzol top
        125 => [162, 136, 84],           // dirt path top
        126 => [118, 84, 58],            // coarse dirt
        127 => [66, 132, 46],            // lily pad
        _ => [180, 180, 180],
    };
    [
        ((base[0] as u16 * tint[0] as u16) / 255) as u8,
        ((base[1] as u16 * tint[1] as u16) / 255) as u8,
        ((base[2] as u16 * tint[2] as u16) / 255) as u8,
    ]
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
        }
    }
}

impl WorldStore {
    pub fn load_arena(&mut self, arena: &ArenaSnapshot) {
        self.load_arena_for_dim(arena, 0);
    }

    /// Load only chunks matching `dim` (`0 = Overworld, 1 = Nether, 2 = End`).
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
            for (nx, nz) in [(cx - 1, cz), (cx + 1, cz), (cx, cz - 1), (cx, cz + 1)] {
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

    /// Evict chunks outside `max_dist` (Chebyshev) from `(center_cx, center_cz)`
    /// to keep browser RAM bounded during long 2000×2000 UHC sessions.
    pub fn evict_far_chunks(&mut self, center_cx: i32, center_cz: i32, max_dist: i32) -> u32 {
        let max_d = max_dist.max(4);
        let before = self.biomes.len();
        self.biomes.retain(|&(cx, cz), _| {
            (cx - center_cx).abs().max((cz - center_cz).abs()) <= max_d
        });
        let evicted = before.saturating_sub(self.biomes.len());
        if evicted == 0 {
            return 0;
        }
        self.sections.retain(|&(cx, _, cz), _| {
            (cx - center_cx).abs().max((cz - center_cz).abs()) <= max_d
        });
        self.dirty.retain(|&(cx, _, cz)| {
            (cx - center_cx).abs().max((cz - center_cz).abs()) <= max_d
        });
        evicted as u32
    }

    /// Mutate a block only if its `(cx, cz)` chunk is currently loaded in this store
    /// (prevents allocating ghost air sections for tiles that haven't streamed in yet).
    #[inline]
    pub fn set_block_in_loaded_chunk(&mut self, wx: i32, wy: i32, wz: i32, state: u16) {
        if !self.biomes.is_empty() && !self.biomes.contains_key(&(wx >> 4, wz >> 4)) {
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
                    let rgb = tile_map_rgb(d.top, tint);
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

    pub fn set_block(&mut self, wx: i32, wy: i32, wz: i32, state: u16) {
        let cx = wx >> 4;
        let sy = wy >> 4;
        let cz = wz >> 4;
        let lx = (wx & 15) as usize;
        let ly = (wy & 15) as usize;
        let lz = (wz & 15) as usize;
        let key = (cx, sy, cz);
        let sec = self
            .sections
            .entry(key)
            .or_insert_with(|| Box::new([0u16; SECTION_VOXELS]));
        let idx = (ly << 8) | (lz << 4) | lx;
        if sec[idx] == state {
            return;
        }
        sec[idx] = state;
        self.dirty.insert(key);

        // Also dirty adjacent sections when touching a 16-block boundary (face culling & AO)
        if lx == 0 {
            self.mark_if_present((cx - 1, sy, cz));
        } else if lx == 15 {
            self.mark_if_present((cx + 1, sy, cz));
        }
        if ly == 0 {
            self.mark_if_present((cx, sy - 1, cz));
        } else if ly == 15 {
            self.mark_if_present((cx, sy + 1, cz));
        }
        if lz == 0 {
            self.mark_if_present((cx, sy, cz - 1));
        } else if lz == 15 {
            self.mark_if_present((cx, sy, cz + 1));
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
                let mut rgb = tile_map_rgb(d.top, [d.r, d.g, d.b]);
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
        keys.into_iter().map(|k| self.mesh_section(k)).collect()
    }

    /// Mesh up to `budget` dirty sections within `max_dist` chunks (Chebyshev) of
    /// `(center_cx, center_cz)`, prioritized closest-first for large 2000×2000 UHC worlds.
    pub fn mesh_dirty_near(
        &mut self,
        center_cx: i32,
        center_cz: i32,
        max_dist: i32,
        budget: usize,
    ) -> Vec<SectionMesh> {
        if self.dirty.is_empty() || budget == 0 {
            return Vec::new();
        }
        let max_d = max_dist.max(1);
        let mut candidates: Vec<(i64, (i32, i32, i32))> = self
            .dirty
            .iter()
            .copied()
            .filter_map(|k @ (cx, _, cz)| {
                let dx = cx - center_cx;
                let dz = cz - center_cz;
                if dx.abs().max(dz.abs()) <= max_d {
                    let dist_sq = (dx as i64) * (dx as i64) + (dz as i64) * (dz as i64);
                    Some((dist_sq, k))
                } else {
                    None
                }
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        if candidates.len() > budget {
            candidates.select_nth_unstable_by_key(budget, |&(d, k)| (d, k));
            candidates.truncate(budget);
        }
        candidates.sort_unstable_by_key(|&(d, k)| (d, k));
        let mut out = Vec::with_capacity(candidates.len());
        for (_, k) in candidates {
            self.dirty.remove(&k);
            out.push(self.mesh_section(k));
        }
        out
    }

    pub fn mesh_section(&self, (cx, sy, cz): (i32, i32, i32)) -> SectionMesh {
        let mut opaque_verts = Vec::new();
        let mut opaque_indices = Vec::new();
        let mut trans_verts = Vec::new();
        let mut trans_indices = Vec::new();

        let Some(sec) = self.sections.get(&(cx, sy, cz)) else {
            return SectionMesh {
                cx,
                sy,
                cz,
                opaque_verts,
                opaque_indices,
                trans_verts,
                trans_indices,
            };
        };

        let base_wx = cx * 16;
        let base_wy = sy * 16;
        let base_wz = cz * 16;
        let rel_ox = (base_wx - self.origin_x) as f32;
        let rel_oz = (base_wz - self.origin_z) as f32;
        let biome_arr = self.biomes.get(&(cx, cz)).copied().unwrap_or([0; 16]);

        // 2D greedy-meshing masks for all 6 face directions × 16 slices × 16×16 cells.
        // Cell == 0 means empty; non-zero packs (col_bits | tile | is_trans | fluid_top | present).
        let mut greedy_masks = vec![0u64; 6 * 16 * 256];

        for ly in 0..16i32 {
            let wy = base_wy + ly;
            if wy > self.cut_y {
                continue;
            }
            for lz in 0..16i32 {
                let wz = base_wz + lz;
                for lx in 0..16i32 {
                    let st = sec[((ly as usize) << 8) | ((lz as usize) << 4) | (lx as usize)];
                    if st == 0 {
                        continue;
                    }
                    let desc = desc_of(st);
                    if desc.class == CLASS_AIR {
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

                    // Crossed billboards (tall grass, flowers, cobweb, fire, torches)
                    if (desc.flags & F_CROSS) != 0 {
                        let tile_f = desc.side as f32;
                        let is_fire_tile = desc.side == 48 || desc.side == 112;
                        let inset = if is_fire_tile { 0.06f32 } else { 0.15f32 };
                        let hi_x = 1.0 - inset;
                        let hi_y = if is_fire_tile { 0.98f32 } else { 0.92f32 };
                        let shade = if (desc.flags & F_EMISSIVE) != 0 { 1.0 } else { 0.92 };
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

                    // Height shaping for fluids, slabs, thin snow/carpets/glow_lichen
                    let is_cutout_flat = desc.class == CLASS_CUTOUT && (desc.flags & F_THIN_LAYER) != 0;
                    let mut fluid_top_low = false;
                    let y_top = if is_cutout_flat {
                        y0 + 0.03
                    } else if (desc.flags & F_THIN_LAYER) != 0 {
                        y0 + 0.125
                    } else if (desc.flags & F_HALF_SLAB) != 0 {
                        y0 + 0.5
                    } else if (desc.flags & F_FLUID) != 0 {
                        let above = self.get_block(wx, wy + 1, wz);
                        if above != 0 && (desc_of(above).flags & F_FLUID) != 0 {
                            y0 + 1.0
                        } else {
                            fluid_top_low = true;
                            y0 + 0.86
                        }
                    } else {
                        y0 + 1.0
                    };
                    let is_full_height = (desc.flags & (F_HALF_SLAB | F_THIN_LAYER)) == 0 && !fluid_top_low;

                    let (verts, idxs) = if is_trans {
                        (&mut trans_verts, &mut trans_indices)
                    } else {
                        (&mut opaque_verts, &mut opaque_indices)
                    };
                    let alpha = if is_trans { 220u8 } else { 255u8 };
                    let emissive = (desc.flags & F_EMISSIVE) != 0;

                    // 6 faces: +Y, -Y, +X, -X, +Z, -Z
                    const FACES: [(i32, i32, i32, f32); 6] = [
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
                        let nb = self.get_block(wx + dx, wy + dy, wz + dz);
                        if nb != 0 {
                            let nd = desc_of(nb);
                            let nb_full = (nd.flags & (F_HALF_SLAB | F_THIN_LAYER | F_FLUID | F_CROSS)) == 0;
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
                                self.ao(wx, wy + 1, wz, (-1, 0, 0), (0, 0, 1), (-1, 0, 1)),
                                self.ao(wx, wy + 1, wz, (1, 0, 0), (0, 0, 1), (1, 0, 1)),
                                self.ao(wx, wy + 1, wz, (1, 0, 0), (0, 0, -1), (1, 0, -1)),
                                self.ao(wx, wy + 1, wz, (-1, 0, 0), (0, 0, -1), (-1, 0, -1)),
                            ],
                            1 => [3, 3, 3, 3],
                            2 => [
                                self.ao(wx + 1, wy, wz, (0, -1, 0), (0, 0, 1), (0, -1, 1)),
                                self.ao(wx + 1, wy, wz, (0, -1, 0), (0, 0, -1), (0, -1, -1)),
                                self.ao(wx + 1, wy, wz, (0, 1, 0), (0, 0, -1), (0, 1, -1)),
                                self.ao(wx + 1, wy, wz, (0, 1, 0), (0, 0, 1), (0, 1, 1)),
                            ],
                            3 => [
                                self.ao(wx - 1, wy, wz, (0, -1, 0), (0, 0, -1), (0, -1, -1)),
                                self.ao(wx - 1, wy, wz, (0, -1, 0), (0, 0, 1), (0, -1, 1)),
                                self.ao(wx - 1, wy, wz, (0, 1, 0), (0, 0, 1), (0, 1, 1)),
                                self.ao(wx - 1, wy, wz, (0, 1, 0), (0, 0, -1), (0, 1, -1)),
                            ],
                            4 => [
                                self.ao(wx, wy, wz + 1, (-1, 0, 0), (0, -1, 0), (-1, -1, 0)),
                                self.ao(wx, wy, wz + 1, (1, 0, 0), (0, -1, 0), (1, -1, 0)),
                                self.ao(wx, wy, wz + 1, (1, 0, 0), (0, 1, 0), (1, 1, 0)),
                                self.ao(wx, wy, wz + 1, (-1, 0, 0), (0, 1, 0), (-1, 1, 0)),
                            ],
                            _ => [
                                self.ao(wx, wy, wz - 1, (1, 0, 0), (0, -1, 0), (1, -1, 0)),
                                self.ao(wx, wy, wz - 1, (-1, 0, 0), (0, -1, 0), (-1, -1, 0)),
                                self.ao(wx, wy, wz - 1, (-1, 0, 0), (0, 1, 0), (-1, 1, 0)),
                                self.ao(wx, wy, wz - 1, (1, 0, 0), (0, 1, 0), (1, 1, 0)),
                            ],
                        };

                        const AO_CURVE: [f32; 4] = [0.54, 0.72, 0.86, 1.00];
                        let cols = [0, 1, 2, 3].map(|i| {
                            let s = if emissive {
                                1.0
                            } else {
                                dir_shade * AO_CURVE[ao_levels[i] as usize]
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
                                    [x0, y0, z0],
                                    [x0 + 1.0, y0, z0],
                                    [x0 + 1.0, y0, z0 + 1.0],
                                    [x0, y0, z0 + 1.0],
                                ],
                                [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                            ),
                            2 => (
                                [
                                    [x0 + 1.0, y0, z0 + 1.0],
                                    [x0 + 1.0, y0, z0],
                                    [x0 + 1.0, y_top, z0],
                                    [x0 + 1.0, y_top, z0 + 1.0],
                                ],
                                [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
                            ),
                            3 => (
                                [
                                    [x0, y0, z0],
                                    [x0, y0, z0 + 1.0],
                                    [x0, y_top, z0 + 1.0],
                                    [x0, y_top, z0],
                                ],
                                [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
                            ),
                            4 => (
                                [
                                    [x0, y0, z0 + 1.0],
                                    [x0 + 1.0, y0, z0 + 1.0],
                                    [x0 + 1.0, y_top, z0 + 1.0],
                                    [x0, y_top, z0 + 1.0],
                                ],
                                [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
                            ),
                            _ => (
                                [
                                    [x0 + 1.0, y0, z0],
                                    [x0, y0, z0],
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
                            let in_col = pack_rgba_shade(face_rgb, dir_shade * 0.72, alpha);
                            push_quad(verts, idxs, in_pos, in_uvs, tile_f, [in_col; 4], false);
                        }
                    }
                }
            }
        }

        // Pass B: 2D greedy rectangle expansion over all 6 face directions × 16 slices.
        for fi in 0..6usize {
            for d in 0..16usize {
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
                        // Clear consumed rectangle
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
                                let yt = (base_wy + d as i32) as f32
                                    + if fluid_top_low { 0.86 } else { 1.0 };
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

    #[inline]
    fn is_opaque_occluder(&self, wx: i32, wy: i32, wz: i32) -> u8 {
        let st = self.get_block(wx, wy, wz);
        if st == 0 {
            return 0;
        }
        let d = desc_of(st);
        (d.class == CLASS_OPAQUE && (d.flags & (F_HALF_SLAB | F_THIN_LAYER | F_FLUID)) == 0) as u8
    }

    #[inline]
    fn ao(
        &self,
        bx: i32,
        by: i32,
        bz: i32,
        s1: (i32, i32, i32),
        s2: (i32, i32, i32),
        c: (i32, i32, i32),
    ) -> u8 {
        let a = self.is_opaque_occluder(bx + s1.0, by + s1.1, bz + s1.2);
        let b = self.is_opaque_occluder(bx + s2.0, by + s2.1, bz + s2.2);
        if a != 0 && b != 0 {
            0
        } else {
            let corner = self.is_opaque_occluder(bx + c.0, by + c.1, bz + c.2);
            3 - (a + b + corner)
        }
    }
}

#[inline]
fn pack_greedy_cell(tile: u8, col_bits: u32, is_trans: bool, fluid_top_low: bool) -> u64 {
    (col_bits as u64)
        | ((tile as u64) << 32)
        | ((is_trans as u64) << 40)
        | ((fluid_top_low as u64) << 41)
        | (1u64 << 63)
}

#[inline]
fn unpack_greedy_cell(cell: u64) -> (u8, u32, bool, bool) {
    let col_bits = cell as u32;
    let tile = ((cell >> 32) & 0xFF) as u8;
    let is_trans = ((cell >> 40) & 1) != 0;
    let fluid_top_low = ((cell >> 41) & 1) != 0;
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
