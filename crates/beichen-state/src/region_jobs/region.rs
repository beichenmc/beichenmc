//! Cuboid selections. Cell order matches Sponge schematics (`index = x +
//! z*W + y*W*L`): x is the fastest axis, then z, then y. Jobs iterate by
//! cursor over this order, so progress survives across ticks.

use mc_data::math::{BlockPos, ChunkPos};

use super::chunk_columns;

/// Inclusive box: `min` corner plus extents (`w`, `h`, `l` ≥ 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub min: BlockPos,
    pub w: i32,
    pub h: i32,
    pub l: i32,
}

impl Region {
    /// `CuboidRegion` from two corner positions in any order. `None` when the
    /// span of an axis does not fit an `i32` extent (`max - min + 1` beyond
    /// `i32::MAX`): the wrapping extents that used to come out of such a box
    /// slid under the `max_blocks` cap, and `chunks()` then allocated a
    /// column entry for most of the 32-bit range (audit BMC-09).
    pub fn from_corners(a: BlockPos, b: BlockPos) -> Option<Self> {
        let span = |lo: i32, hi: i32| -> Option<i32> {
            let min = i64::from(lo.min(hi));
            let max = i64::from(lo.max(hi));
            let extent = max - min + 1;
            if extent > i64::from(i32::MAX) {
                return None;
            }
            Some(extent as i32)
        };
        Some(Self {
            min: BlockPos::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z)),
            w: span(a.x, b.x)?,
            h: span(a.y, b.y)?,
            l: span(a.z, b.z)?,
        })
    }

    /// Inclusive maximum corner.
    pub fn max(&self) -> BlockPos {
        BlockPos::new(self.min.x + self.w - 1, self.min.y + self.h - 1, self.min.z + self.l - 1)
    }

    /// Number of cells (blocks), saturating at `u64::MAX` rather than
    /// wrapping: a wrapped small volume slid under the `max_blocks` cap for a
    /// box of crafted extents (audit BMC-09). Every construction path caps
    /// the volume before allocating, so the saturated value only ever reaches
    /// a comparison.
    pub fn volume(&self) -> u64 {
        u64::from(self.w as u32)
            .checked_mul(u64::from(self.h as u32))
            .and_then(|v| v.checked_mul(u64::from(self.l as u32)))
            .unwrap_or(u64::MAX)
    }

    /// Cell `i` in Sponge order.
    pub fn pos_at(&self, i: u64) -> BlockPos {
        let w = u64::from(self.w as u32);
        let l = u64::from(self.l as u32);
        let x = i % w;
        let z = (i / w) % l;
        let y = i / (w * l);
        BlockPos::new(self.min.x + x as i32, self.min.y + y as i32, self.min.z + z as i32)
    }

    /// Cell offset of `pos` from the minimum corner.
    pub fn rel(&self, pos: BlockPos) -> BlockPos {
        BlockPos::new(pos.x - self.min.x, pos.y - self.min.y, pos.z - self.min.z)
    }

    /// Clip the vertical extent to `[min_y, max_y)` (level build height).
    /// `None` when nothing is left.
    pub fn clamp_y(self, min_y: i32, max_y: i32) -> Option<Self> {
        let lo = self.min.y.max(min_y);
        let hi = (self.min.y + self.h - 1).min(max_y - 1);
        if hi < lo {
            return None;
        }
        Some(Self { min: BlockPos::new(self.min.x, lo, self.min.z), w: self.w, h: hi - lo + 1, l: self.l })
    }

    /// Every chunk column the box touches.
    pub fn chunks(&self) -> Vec<ChunkPos> {
        chunk_columns(self.min, self.max())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_order_is_sponge_order() {
        let r = Region::from_corners(BlockPos::new(0, 10, 0), BlockPos::new(2, 11, 1)).expect("in range");
        assert_eq!((r.w, r.h, r.l), (3, 2, 2));
        // x fastest, then z, then y.
        assert_eq!(r.pos_at(0), BlockPos::new(0, 10, 0));
        assert_eq!(r.pos_at(1), BlockPos::new(1, 10, 0));
        assert_eq!(r.pos_at(3), BlockPos::new(0, 10, 1));
        assert_eq!(r.pos_at(6), BlockPos::new(0, 11, 0));
        assert_eq!(r.pos_at(11), BlockPos::new(2, 11, 1));
        assert_eq!(r.volume(), 12);
    }

    #[test]
    fn clamp_y_to_level() {
        let r = Region::from_corners(BlockPos::new(0, -70, 0), BlockPos::new(0, 10, 0)).expect("in range");
        let c = r.clamp_y(-64, 320).expect("non-empty");
        assert_eq!((c.min.y, c.h), (-64, 75));
        assert!(Region::from_corners(BlockPos::new(0, 400, 0), BlockPos::new(0, 410, 0))
            .expect("in range")
            .clamp_y(-64, 320)
            .is_none());
    }

    /// Audit BMC-09a: a box spanning more than `i32::MAX` on an axis has no
    /// `i32` extent. Before the fix `max - min + 1` wrapped negative/zero, so
    /// the volume read as small, the `max_blocks` cap passed, and `chunks()`
    /// covered most of the 32-bit range.
    #[test]
    fn corners_spanning_the_i32_range_are_rejected() {
        assert!(Region::from_corners(BlockPos::new(i32::MIN, 0, 0), BlockPos::new(i32::MAX, 0, 0)).is_none());
        assert!(Region::from_corners(BlockPos::new(0, 0, i32::MIN), BlockPos::new(0, 0, i32::MAX)).is_none());
        assert!(Region::from_corners(BlockPos::new(0, i32::MIN, 0), BlockPos::new(0, i32::MAX, 0)).is_none());
    }

    /// A small box in the middle of nowhere still reports its exact volume
    /// and chunks.
    #[test]
    fn a_normal_box_is_unaffected() {
        let r = Region::from_corners(BlockPos::new(-8, -60, -8), BlockPos::new(8, 100, 8)).expect("in range");
        assert_eq!(r.volume(), 17 * 161 * 17);
        assert_eq!(r.chunks().len(), 4);
    }

    /// Audit BMC-09a: the volume saturates instead of wrapping to a small
    /// value (which slid under `max_blocks`).
    #[test]
    fn volume_saturates_instead_of_wrapping() {
        let huge = Region { min: BlockPos::ZERO, w: i32::MAX, h: i32::MAX, l: i32::MAX };
        assert_eq!(huge.volume(), u64::MAX);
    }
}
