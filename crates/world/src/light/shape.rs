//! Face-occlusion shape math used by the light engine — a specialized port
//! of the `VoxelShape`/`Shapes` pieces that matter for lighting:
//!
//! - `BlockBehaviour.getOcclusionShape` → `mc_data`'s per-state AABB list
//!   (`BlockState::occlusion_shape()`).
//! - `VoxelShape.getFaceShape(direction)` → [`face_rects`]: the 2D coverage
//!   of the outermost shape slice on that face, as rectangles on the face
//!   plane (VoxelShape).
//! - `Shapes.faceShapeOccludes` → [`face_shape_occludes`]: does the union of
//!   two face coverages span the whole unit square (Shapes).
//! - `LightEngine.isEmptyShape` / `getOcclusionShape` / `shapeOccludes`
//!   (LightEngine).
//!
//! Vanilla performs the coverage test on the discrete voxel grid produced by
//! `IndexMerger` — equivalent to exact continuous coverage of the unit
//! square by the slice rectangles: any uncovered point must lie in an
//! uncovered arrangement cell (positive area), so sampling one midpoint per
//! merged-edge cell is exact.

use mc_data::block::BlockState;
use mc_data::math::Aabb;

/// `Shapes.EPSILON` (Shapes) — `fuzzyEquals` tolerance.
pub const EPSILON: f64 = 1.0E-7;

/// Direction ordinal matching `Direction.values()` order
/// (`Direction`): down=0, up=1, north=2, south=3, west=4, east=5.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Dir {
    Down = 0,
    Up = 1,
    North = 2,
    South = 3,
    West = 4,
    East = 5,
}

/// `Direction.values()` — propagation order in `PROPAGATION_DIRECTIONS`
/// (LightEngine).
pub const DIRS: [Dir; 6] = [Dir::Down, Dir::Up, Dir::North, Dir::South, Dir::West, Dir::East];

impl Dir {
    /// `getOpposite()` (Direction).
    #[inline]
    pub fn opposite(self) -> Dir {
        match self {
            Dir::Down => Dir::Up,
            Dir::Up => Dir::Down,
            Dir::North => Dir::South,
            Dir::South => Dir::North,
            Dir::West => Dir::East,
            Dir::East => Dir::West,
        }
    }

    /// `getStepX`/`getStepY`/`getStepZ`.
    #[inline]
    pub fn step(self) -> (i32, i32, i32) {
        match self {
            Dir::Down => (0, -1, 0),
            Dir::Up => (0, 1, 0),
            Dir::North => (0, 0, -1),
            Dir::South => (0, 0, 1),
            Dir::West => (-1, 0, 0),
            Dir::East => (1, 0, 0),
        }
    }

    /// `getAxis()` — the axis this face lies on (0=x, 1=y, 2=z).
    #[inline]
    pub fn axis(self) -> usize {
        match self {
            Dir::Down | Dir::Up => 1,
            Dir::North | Dir::South => 2,
            Dir::West | Dir::East => 0,
        }
    }

    /// `getAxisDirection() == POSITIVE`.
    #[inline]
    pub fn positive(self) -> bool {
        matches!(self, Dir::Up | Dir::South | Dir::East)
    }

    #[inline]
    pub fn ordinal(self) -> u8 {
        self as u8
    }
}

#[inline]
fn axis_min(b: &Aabb, axis: usize) -> f64 {
    [b.min_x, b.min_y, b.min_z][axis]
}

#[inline]
fn axis_max(b: &Aabb, axis: usize) -> f64 {
    [b.max_x, b.max_y, b.max_z][axis]
}

/// `LightEngine.isEmptyShape` (LightEngine): non-occluding states and
/// occluding states that don't opt into shaped occlusion contribute nothing.
#[inline]
pub fn is_empty_shape(state: BlockState) -> bool {
    let p = state.physics();
    !p.can_occlude || !p.use_shape_for_light_occlusion
}

/// A 2D rectangle on the face plane (the two axes perpendicular to the face
/// normal), in 0..1 shape space. (u, v) = the two axes in ascending axis
/// order (x<y<z minus the face axis).
#[derive(Clone, Copy, Debug)]
struct Rect {
    u_min: f64,
    v_min: f64,
    u_max: f64,
    v_max: f64,
}

/// Coverage of one face of a shape: the rectangles of
/// `VoxelShape.getFaceShape(direction)`. `full` caches whether the coverage
/// spans the entire unit square (`face == Shapes.block()`).
struct FaceCover {
    rects: Vec<Rect>,
    full: bool,
}

/// Sorted unique coordinate list of the AABB union along `axis`
/// (`ArrayVoxelShape`'s `getCoords`/`IndexMerger` coordinate list).
fn axis_coords(shape: &[Aabb], axis: usize) -> Vec<f64> {
    let mut coords = Vec::with_capacity(shape.len() * 2);
    for b in shape {
        coords.push(axis_min(b, axis));
        coords.push(axis_max(b, axis));
    }
    coords.sort_by(f64::total_cmp);
    coords.dedup();
    coords
}

/// `VoxelShape.isCubeLikeAlong(axis)` (VoxelShape): the shape spans
/// 0..1 along the axis with a single voxel interval.
fn cube_like_along(coords: &[f64], axis_len: usize) -> bool {
    coords.len() == 2
        && (coords[0]).abs() < EPSILON
        && (coords[1] - 1.0).abs() < EPSILON
        && {
            let _ = axis_len;
            true
        }
}

/// `VoxelShape.findIndex` (VoxelShape): index of the voxel cell
/// containing `coord` — `binarySearch`-equivalent on the sorted coord list:
/// first index with `coord < coords[i]`, minus 1. Returns `usize::MAX` for
/// the vanilla `-1` out-of-range result.
fn find_index(coords: &[f64], coord: f64) -> Option<usize> {
    // First index i in [0, coords.len()) where coord < coords[i].
    let i = coords.partition_point(|&c| coord >= c);
    if i == 0 {
        // coord < coords[0] → vanilla index -1 → empty slice.
        return None;
    }
    let p = i - 1;
    // Cells are [0, coords.len()-1); index == coords.len()-1 is out of range.
    if p >= coords.len() - 1 {
        return None;
    }
    Some(p)
}

/// Face coverage of an occlusion shape (`state.occlusion_shape()`) on
/// `dir`. Empty shape → empty coverage.
fn face_cover(shape: &[Aabb], dir: Dir) -> FaceCover {
    let axis = dir.axis();
    let (u_axis, v_axis) = match axis {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    };
    let coords = axis_coords(shape, axis);
    let mut rects = Vec::new();

    if cube_like_along(&coords, shape.len()) {
        // `calculateFace` returns `this` — coverage = the projection of every
        // box onto the face plane (VoxelShape).
        for b in shape {
            rects.push(Rect {
                u_min: axis_min(b, u_axis),
                v_min: axis_min(b, v_axis),
                u_max: axis_max(b, u_axis),
                v_max: axis_max(b, v_axis),
            });
        }
    } else {
        // Slice at the face boundary: positive → cell containing 1-eps,
        // negative → cell containing 0+eps (VoxelShape).
        let coord = if dir.positive() { 1.0 - EPSILON } else { EPSILON };
        let Some(p) = find_index(&coords, coord) else {
            return FaceCover { rects, full: false };
        };
        let lo = coords[p];
        let hi = coords[p + 1];
        // A box fills the slice row when it spans the whole slice voxel
        // along the face axis (closed-interval containment, matching
        // `BitSetDiscreteVoxelShape.isFullWide` on the voxel grid).
        for b in shape {
            if axis_min(b, axis) <= lo && axis_max(b, axis) >= hi {
                rects.push(Rect {
                    u_min: axis_min(b, u_axis),
                    v_min: axis_min(b, v_axis),
                    u_max: axis_max(b, u_axis),
                    v_max: axis_max(b, v_axis),
                });
            }
        }
    }

    let full = covers_unit_square(rects.iter().copied());
    FaceCover { rects, full }
}

/// Exact test: do `rects` cover the closed unit square? Evaluated on the
/// arrangement of all rect edges — coverage within each grid cell is
/// constant, so sampling midpoints decides it (equivalent to vanilla's
/// `joinIsNotEmpty` over the merged voxel grid).
fn covers_unit_square(rects: impl Iterator<Item = Rect>) -> bool {
    let rects: Vec<Rect> = rects.collect();
    if rects.is_empty() {
        return false;
    }
    let mut us = vec![0.0, 1.0];
    let mut vs = vec![0.0, 1.0];
    for r in &rects {
        us.push(r.u_min.clamp(0.0, 1.0));
        us.push(r.u_max.clamp(0.0, 1.0));
        vs.push(r.v_min.clamp(0.0, 1.0));
        vs.push(r.v_max.clamp(0.0, 1.0));
    }
    us.sort_by(f64::total_cmp);
    us.dedup();
    vs.sort_by(f64::total_cmp);
    vs.dedup();
    for w in us.windows(2) {
        for h in vs.windows(2) {
            let mu = (w[0] + w[1]) * 0.5;
            let mv = (h[0] + h[1]) * 0.5;
            if mu < EPSILON || mv < EPSILON || mu > 1.0 - EPSILON || mv > 1.0 - EPSILON {
                // Degenerate sliver cell (possible when an edge sits ~exactly
                // on the boundary); coverage of measure-zero cells cannot be
                // observed by the discrete grid either — skip.
                continue;
            }
            let covered = rects.iter().any(|r| {
                r.u_min <= mu && r.u_max >= mu && r.v_min <= mv && r.v_max >= mv
            });
            if !covered {
                return false;
            }
        }
    }
    true
}

/// `LightEngine.getOcclusionShape` (LightEngine) as a face coverage:
/// `isEmptyShape` → empty, else the face slice of `occlusion_shape()`.
fn occlusion_face(state: BlockState, dir: Dir) -> FaceCover {
    if is_empty_shape(state) {
        return FaceCover { rects: Vec::new(), full: false };
    }
    face_cover(state.occlusion_shape(), dir)
}

/// `LightEngine.shapeOccludes` (LightEngine) =
/// `Shapes.faceShapeOccludes(fromFace, toFace)` where `fromFace` is the
/// `dir` face of `from` and `toFace` the `dir.opposite()` face of `to`.
pub fn shape_occludes(from: BlockState, to: BlockState, dir: Dir) -> bool {
    let from_empty = is_empty_shape(from);
    let to_empty = is_empty_shape(to);
    // Two empty shapes (air↔air, the bulk of a sky/cave flood) contribute no
    // face coverage at all: `faceShapeOccludes(empty, empty)` is false.
    if from_empty && to_empty {
        return false;
    }
    // Fast path (Shapes): a full-cube occlusion shape on either
    // side spans the shared face alone — no arrangement math needed. This is
    // the common terrain case (stone↔stone, deepslate↔…, dirt↔…) and avoids
    // ~6 small allocations per propagation step.
    if !from_empty && is_full_cube(from.occlusion_shape()) {
        return true;
    }
    if !to_empty && is_full_cube(to.occlusion_shape()) {
        return true;
    }
    let a = occlusion_face(from, dir);
    let b = occlusion_face(to, dir.opposite());
    // Shapes.faceShapeOccludes (Shapes):
    //   shape == block() || occluder == block() → true
    //   both empty → false
    //   else union covers the unit square.
    if a.full || b.full {
        return true;
    }
    if a.rects.is_empty() && b.rects.is_empty() {
        return false;
    }
    covers_unit_square(a.rects.iter().copied().chain(b.rects.iter().copied()))
}

/// `LightEngine.getLightDampeningInto` (`LightEngine`): the
/// dampening a light ray pays crossing the `dir` face between `from` and
/// `to` — `simple_opacity` (the `to` state's `getLightDampening`) when the
/// merged face leaves the plane open, 16 when it occludes. The
/// `Shapes.mergedFaceOccludes` trim (`Shapes`) zeroes a side
/// detached from the shared plane, which is exactly that side's empty face
/// slice — so the test is [`shape_occludes`].
#[inline]
pub fn light_dampening_into(
    from: BlockState,
    to: BlockState,
    dir: Dir,
    simple_opacity: i32,
) -> i32 {
    if is_empty_shape(from) && is_empty_shape(to) {
        simple_opacity
    } else if shape_occludes(from, to, dir) {
        16
    } else {
        simple_opacity
    }
}

/// Is `shape` a single unit-cube AABB (`Shapes.block()`)? Compared with a
/// small epsilon slack — generator AABBs are exact 0/1 floats.
#[inline]
fn is_full_cube(shape: &[Aabb]) -> bool {
    matches!(
        shape,
        [b] if b.min_x <= 0.0
            && b.min_y <= 0.0
            && b.min_z <= 0.0
            && b.max_x >= 1.0
            && b.max_y >= 1.0
            && b.max_z >= 1.0
    )
}
/// `LightEngine.hasDifferentLightProperties` (LightEngine).
#[inline]
pub fn has_different_light_properties(old: BlockState, new: BlockState) -> bool {
    if new == old {
        return false;
    }
    let o = old.physics();
    let n = new.physics();
    n.light_dampening != o.light_dampening
        || n.light_emission != o.light_emission
        || n.use_shape_for_light_occlusion
        || o.use_shape_for_light_occlusion
}

/// `LightEngine.getOpacity` (LightEngine).
#[inline]
pub fn opacity(state: BlockState) -> i32 {
    (state.physics().light_dampening as i32).max(1)
}

/// `ChunkSkyLightSources.isEdgeOccluded` (ChunkSkyLightSources):
/// the edge between `top` and `bottom` blocks sky light when `bottom` has
/// nonzero dampening or the facing faces tile the shared square.
pub fn edge_occludes(top: BlockState, bottom: BlockState) -> bool {
    if bottom.physics().light_dampening != 0 {
        return true;
    }
    let a = occlusion_face(top, Dir::Down);
    let b = occlusion_face(bottom, Dir::Up);
    if a.full || b.full {
        return true;
    }
    if a.rects.is_empty() && b.rects.is_empty() {
        return false;
    }
    covers_unit_square(a.rects.iter().copied().chain(b.rects.iter().copied()))
}
