//! Port of `ChunkSkyLightSources`
//! (ChunkSkyLightSources): the
//! per-column "lowest sky source Y" map that drives sky-light seeding.
//!
//! `lowest_source_y[x + z*16]` = the lowest y of the sky-lit run — the edge
//! between (x,y,z) and (x,y-1,z) is the first occluding one from the top.
//! Vanilla stores it in a `BitStorage` of `ceil_log2(height + 2)` bits with
//! an `i32::MIN` sentinel meaning "source below the world"; we store raw
//! i16s (any dimension range fits) and keep the sentinel in the accessor.
//! The sentinel is per level: `minY = level.getMinY() - 1`
//! (ChunkSkyLightSources), so the overworld's is -65 and the
//! nether/end's -1.

use mc_data::block::BlockState;
use crate::chunk::{Chunk, HeightRange};
use crate::light::shape::edge_occludes;

/// `ChunkSkyLightSources.NEGATIVE_INFINITY` — "source extends below world".
pub const NEG_INF: i32 = i32::MIN;

/// Per-chunk sky-source heightmap. Raw value `min_y` (the level floor - 1)
/// means "below the world" (→ `NEG_INF` through `lowest_source_y`,
/// ChunkSkyLightSources).
#[derive(Clone, Debug)]
pub struct SkyLightSources {
    data: Box<[i16; 256]>,
    /// `minY = level.getMinY() - 1` (ChunkSkyLightSources).
    min_y: i32,
    /// `level.getMaxY() + 1` — the highest storable edge.
    max_y: i32,
}

impl SkyLightSources {
    /// `new ChunkSkyLightSources(level)` — fresh storage reads as all
    /// `minY` (`SimpleBitStorage` zero-fills; `get(i)` returns `0 + minY`),
    /// i.e. fully sky-lit columns.
    pub fn new(range: HeightRange) -> Self {
        let min_y = range.min_y - 1;
        Self { data: Box::new([min_y as i16; 256]), min_y, max_y: range.max_y() }
    }

    /// Raw 256-column slice of stored Y values for lossless snapshot serialization.
    #[inline]
    pub fn raw_slice(&self) -> &[i16; 256] {
        &self.data
    }

    /// Construct directly from a raw 256-column slice previously read via [`Self::raw_slice`].
    pub fn from_raw_slice(range: HeightRange, raw: [i16; 256]) -> Self {
        Self {
            data: Box::new(raw),
            min_y: range.min_y - 1,
            max_y: range.max_y(),
        }
    }

    #[inline]
    fn idx(x: usize, z: usize) -> usize {
        x + z * 16
    }

    /// Raw stored y (no sentinel translation).
    #[inline]
    fn get_raw(&self, x: usize, z: usize) -> i32 {
        self.data[Self::idx(x, z)] as i32
    }

    /// `fillFrom` as a constructor (avoids the `&mut`/`&` borrow conflict
    /// when building sources from an already-built chunk).
    pub fn fill_from_new(chunk: &Chunk) -> Self {
        let mut s = Self::new(chunk.range);
        s.fill_from(chunk);
        s
    }

    #[inline]
    fn set_raw(&mut self, x: usize, z: usize, y: i32) {
        debug_assert!(y >= self.min_y && y <= self.max_y);
        self.data[Self::idx(x, z)] = y as i16;
    }

    /// `extendSourcesBelowWorld` (ChunkSkyLightSources).
    #[inline]
    fn extend(&self, v: i32) -> i32 {
        if v == self.min_y { NEG_INF } else { v }
    }

    /// `getLowestSourceY(x, z)` — section-local x/z.
    #[inline]
    pub fn lowest_source_y(&self, x: usize, z: usize) -> i32 {
        self.extend(self.get_raw(x, z))
    }

    /// `getHighestLowestSourceY` — max raw + sentinel translation
    /// (ChunkSkyLightSources).
    pub fn highest_lowest_source_y(&self) -> i32 {
        let max = self.data.iter().copied().max().unwrap_or(self.min_y as i16) as i32;
        self.extend(max)
    }

    /// `fillFrom(chunk)` (ChunkSkyLightSources).
    pub fn fill_from(&mut self, chunk: &Chunk) {
        // `getHighestFilledSectionIndex`: highest section that isn't all air.
        let top_section_index = (0..chunk.range.section_count())
            .rev()
            .find(|&i| chunk.sections[i].as_ref().map_or(false, |s| !s.has_only_air()));

        let Some(top_idx) = top_section_index else {
            // All-air column → sources reach the world's bottom.
            self.data.fill(self.min_y as i16);
            return;
        };

        for z in 0..16 {
            for x in 0..16 {
                let y = self.find_lowest_source_y(chunk, top_idx, x, z).max(self.min_y);
                self.set_raw(x, z, y);
            }
        }
    }

    /// `findLowestSourceY` (ChunkSkyLightSources): walk the column
    /// down from `topY = sectionToBlockCoord(topSectionY + 1)`; the source
    /// bottom is the `topPos` at the first occluding edge.
    fn find_lowest_source_y(&self, chunk: &Chunk, top_section_index: usize, x: usize, z: usize) -> i32 {
        let min_section = chunk.range.min_section();
        let mut top_y = (min_section + top_section_index as i32 + 1) * 16;
        let mut top_state = BlockState::AIR;
        for section_index in (0..=top_section_index).rev() {
            match &chunk.sections[section_index] {
                Some(section) if !section.has_only_air() => {
                    for y in (0..16).rev() {
                        let bottom_state = section.get_block(x, y, z);
                        if edge_occludes(top_state, bottom_state) {
                            return top_y;
                        }
                        top_state = bottom_state;
                        top_y -= 1;
                    }
                }
                _ => {
                    top_state = BlockState::AIR;
                    top_y = (min_section + section_index as i32) * 16;
                }
            }
        }
        self.min_y
    }

    /// `update(x, y, z, get)` (ChunkSkyLightSources): maintain the
    /// edges around a changed block at column-local `x`,`z` / world `y`.
    /// `get` resolves a *world* position to a block state — the engine
    /// passes the owning chunk's `get_block` so `self` stays borrowable
    /// (a `&Chunk` argument would fight the `&mut self` slot inside the
    /// chunk; the previous `mem::take` workaround allocated a 512-byte
    /// fresh map per block write).
    pub fn update(&mut self, x: usize, y: i32, z: usize, get: &mut dyn FnMut(i32, i32, i32) -> BlockState) -> bool {
        let upper_edge_y = y + 1;
        let current = self.get_raw(x, z);
        if upper_edge_y < current {
            return false;
        }

        let top_state = get(x as i32, y + 1, z as i32);
        let middle_state = get(x as i32, y, z as i32);
        if self.update_edge(x, z, current, y + 1, top_state, y, middle_state, get) {
            return true;
        }

        let bottom_state = get(x as i32, y - 1, z as i32);
        self.update_edge(x, z, current, y, middle_state, y - 1, bottom_state, get)
    }

    /// `updateEdge` (ChunkSkyLightSources).
    fn update_edge(
        &mut self,
        x: usize,
        z: usize,
        old_edge_y: i32,
        top_y: i32,
        top_state: BlockState,
        bottom_y: i32,
        bottom_state: BlockState,
        get: &mut dyn FnMut(i32, i32, i32) -> BlockState,
    ) -> bool {
        if edge_occludes(top_state, bottom_state) {
            if top_y > old_edge_y {
                self.set_raw(x, z, top_y);
                return true;
            }
        } else if top_y == old_edge_y {
            let v = self.find_lowest_source_below(x, z, bottom_y, bottom_state, get);
            self.set_raw(x, z, v);
            return true;
        }
        false
    }

    /// `findLowestSourceBelow` (ChunkSkyLightSources).
    fn find_lowest_source_below(
        &self,
        x: usize,
        z: usize,
        start_y: i32,
        start_state: BlockState,
        get: &mut dyn FnMut(i32, i32, i32) -> BlockState,
    ) -> i32 {
        let mut top_y = start_y;
        let mut top_state = start_state;
        let mut bottom_y = start_y - 1;
        while bottom_y >= self.min_y {
            let bottom_state = get(x as i32, bottom_y, z as i32);
            if edge_occludes(top_state, bottom_state) {
                return top_y;
            }
            top_state = bottom_state;
            top_y = bottom_y;
            bottom_y -= 1;
        }
        self.min_y
    }
}

/// The overworld shape (`LevelLightEngine`'s derived `Default` only).
impl Default for SkyLightSources {
    fn default() -> Self {
        Self::new(HeightRange::OVERWORLD)
    }
}
