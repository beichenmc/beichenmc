//! Chunk-local point sampling. Retain the point evaluator's arithmetic while
//! reusing cache-marker values, interpolation corners and Y-invariant columns.

use rustc_hash::FxHashMap;

use crate::density::{Axis, DensityFunction, FunctionContext, Node, ShiftKind, Spline, SplineValue, TilingMode};

type Position = (i32, i32, i32);
type LerpMemo = (Position, [f32; 4]);

/// Dense corners for power-of-two cell sizes. A slice or another parent
/// can sample the same node off-grid: those points keep the map path.
#[derive(Clone, Debug)]
struct CornerGrid {
    shifts: [u32; 2],
    origin: Position,
    size: [usize; 3],
    values: Vec<f32>,
    overflow: FxHashMap<Position, f32>,
}

impl CornerGrid {
    fn new(shifts: [u32; 2]) -> Self {
        Self { shifts, origin: (0, 0, 0), size: [0; 3], values: Vec::new(), overflow: FxHashMap::default() }
    }

    fn reset(&mut self, min: Position, height: i32) {
        let [xz, y] = self.shifts;
        let (low_x, low_y, low_z) = ((1 << xz) - 1, (1 << y) - 1, (1 << xz) - 1);
        self.origin = (min.0 & !low_x, min.1 & !low_y, min.2 & !low_z);
        self.size = [
            (((min.0 & low_x) as usize + 15) >> xz) + 2,
            (((min.1 & low_y) as usize + height.saturating_sub(1).max(0) as usize) >> y) + 2,
            (((min.2 & low_z) as usize + 15) >> xz) + 2,
        ];
        self.values.clear();
        self.overflow.clear();
    }

    fn index(&self, p: Position) -> Option<usize> {
        let [xz, y] = self.shifts;
        let dx = p.0.checked_sub(self.origin.0)?;
        let dy = p.1.checked_sub(self.origin.1)?;
        let dz = p.2.checked_sub(self.origin.2)?;
        if (dx | dz) & ((1 << xz) - 1) != 0 || dy & ((1 << y) - 1) != 0 {
            return None;
        }
        let (ix, iy, iz) = ((dx >> xz) as usize, (dy >> y) as usize, (dz >> xz) as usize);
        let [nx, ny, nz] = self.size;
        (ix < nx && iy < ny && iz < nz).then(|| (iz * nx + ix) * ny + iy)
    }

    fn get(&self, p: Position) -> Option<f32> {
        if let Some(i) = self.index(p) {
            self.values.get(i).copied().filter(|v| !v.is_nan())
        } else {
            self.overflow.get(&p).copied()
        }
    }

    fn insert(&mut self, p: Position, value: f32) {
        if let Some(i) = self.index(p) {
            if self.values.is_empty() {
                self.values.resize(self.size.iter().product(), f32::NAN);
            }
            self.values[i] = value;
        } else {
            self.overflow.insert(p, value);
        }
    }
}

#[derive(Clone, Debug)]
enum SampleCache {
    Point(Option<(Position, f32)>),
    Corners(FxHashMap<Position, f32>),
    UniformY(Option<(Position, f32)>),
    Grid(Box<CornerGrid>),
    Lerps(Option<LerpMemo>),
}

#[cfg(feature = "vanilla-aot")]
#[derive(Clone, Debug)]
struct OreVeinAotState {
    noises: std::sync::Arc<crate::random_state::OverworldAotNoises>,
    sampler: worldgen_vanilla_aot::OreVeinAotSampler,
}

#[derive(Clone, Debug)]
pub(crate) struct PointDensitySampler {
    function: DensityFunction,
    slots: Vec<Option<usize>>,
    caches: Vec<SampleCache>,
    #[cfg(feature = "vanilla-aot")]
    aot_ore_vein: Option<OreVeinAotState>,
}

impl PointDensitySampler {
    /// `CachingDensitySampler.sampleValue` and `SamplerContext.sampleValueCached`
    /// (`CachingDensitySampler`,
    /// `SamplerContext`):
    /// cache markers share a point value. Interpolation input grids are retained
    /// for the chunk instead of resampling eight corners at every stone block
    /// (`InterpolatedFunction`).
    /// Unlike a volume substitution, this memo leaves point-sample rounding intact.
    pub(crate) fn new(function: DensityFunction) -> Self {
        let mut slots = vec![None; function.node_count()];
        let mut caches = Vec::new();
        for i in 0..function.node_count() {
            if function.is_cache(i as u32) {
                slots[i] = Some(caches.len());
                caches.push(SampleCache::Point(None));
            }
        }
        for i in 0..function.node_count() {
            if let Some((_, _, input)) = function.interpolated(i as u32) {
                if let Some(slot) = slots[input as usize] {
                    caches[slot] = SampleCache::Corners(FxHashMap::default());
                } else {
                    slots[input as usize] = Some(caches.len());
                    caches.push(SampleCache::Corners(FxHashMap::default()));
                }
            }
        }
        Self {
            function,
            slots,
            caches,
            #[cfg(feature = "vanilla-aot")]
            aot_ore_vein: None,
        }
    }

    pub(crate) fn for_surface(function: DensityFunction) -> Self {
        #[cfg(feature = "vanilla-aot")]
        if let Some((kind, noises)) = function.aot_ore_vein() {
            return Self {
                function,
                slots: Vec::new(),
                caches: Vec::new(),
                aot_ore_vein: Some(OreVeinAotState {
                    noises,
                    sampler: worldgen_vanilla_aot::OreVeinAotSampler::new(kind),
                }),
            };
        }
        let mut sampler = Self::new(function);
        for idx in 0..sampler.function.node_count() {
            let Some((xz, y, input)) = sampler.function.interpolated(idx as u32) else { continue };
            if xz <= 0 || y <= 0 || !(xz as u32).is_power_of_two() || !(y as u32).is_power_of_two() {
                continue;
            }
            let child = sampler.slots[input as usize].expect("interpolator input cache");
            if matches!(sampler.caches[child], SampleCache::Corners(_)) {
                sampler.caches[child] = SampleCache::Grid(Box::new(CornerGrid::new([
                    xz.trailing_zeros(), y.trailing_zeros(),
                ])));
            }
            // An interpolator that is itself a cached corner remains on
            // the generic evaluator: that node's corner memo takes precedence.
            if sampler.slots[idx].is_none() {
                sampler.slots[idx] = Some(sampler.caches.len());
                sampler.caches.push(SampleCache::Lerps(None));
            }
        }
        sampler
    }

    /// A direct range choice on an exact clamped Y ramp, with nonpositive
    /// output on the other branch. Unknown datapack expressions keep the
    /// ordinary evaluator rather than assuming the built-in vein windows.
    pub(crate) fn positive_y_band(&self) -> Option<std::ops::Range<i32>> {
        let df = &self.function;
        let Node::RangeChoice { input, min_inclusive, max_exclusive, when_out_of_range, .. } =
            *df.node(df.root())
        else { return None };
        if !matches!(df.node(when_out_of_range), Node::Constant(v) if *v <= 0.0) {
            return None;
        }
        let Node::Gradient {
            axis: Axis::Y, tiling: TilingMode::ClampToEdge,
            from_coordinate, to_coordinate, from_value, to_value,
        } = *df.node(input) else { return None };
        // Keep both endpoints and the subtraction/sampled relative Y exact
        // as f32 integers and the gradient's scale exactly 1.0.
        const LIMIT: i32 = 1 << 23;
        if -LIMIT <= from_coordinate && from_coordinate < to_coordinate && to_coordinate <= LIMIT
            && from_value == from_coordinate as f32 && to_value == to_coordinate as f32
            && from_value < min_inclusive && min_inclusive < max_exclusive && max_exclusive <= to_value
        {
            Some(min_inclusive.ceil() as i32..max_exclusive.ceil() as i32)
        } else {
            None
        }
    }

    /// `DfRewriteRule.SliceUniformAxes` (`DfRewriteRule`)
    /// slices a Y-invariant sampler at Y=0. `SamplerContext.sampleValueCached`
    /// (`SamplerContext`)
    /// then reuses its last point for a whole column in Y-inner volume order.
    /// Slice the unused axis before evaluation, keeping point arithmetic.
    pub(crate) fn for_quart_columns(function: DensityFunction) -> Self {
        let mut sampler = Self::new(function);
        for i in 0..sampler.function.node_count() {
            let idx = i as u32;
            if (idx == sampler.function.root() || sampler.function.is_cache(idx))
                && y_invariant(&sampler.function, idx)
            {
                let cache = SampleCache::UniformY(None);
                if let Some(slot) = sampler.slots[i] {
                    sampler.caches[slot] = cache;
                } else {
                    sampler.slots[i] = Some(sampler.caches.len());
                    sampler.caches.push(cache);
                }
            }
        }
        sampler
    }

    /// `OreVeinRule.compile`'s density getters
    /// (`OreVeinRule`).
    /// A sampler's cache is never shared across worlds or seeds.
    pub(crate) fn sample(&mut self, ctx: FunctionContext) -> f32 {
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = &mut self.aot_ore_vein {
            return sample_ore_vein_aot(&mut aot.sampler, aot.noises.as_ref(), ctx.x, ctx.y, ctx.z);
        }
        sample_node(&self.function, &self.slots, &mut self.caches, self.function.root(), ctx)
    }

    pub(crate) fn reset(&mut self, origin: Position, height: i32) {
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = &mut self.aot_ore_vein {
            aot.sampler.reset(origin, height);
            return;
        }
        for cache in &mut self.caches {
            match cache {
                SampleCache::Point(last) | SampleCache::UniformY(last) => *last = None,
                SampleCache::Corners(values) => values.clear(),
                SampleCache::Grid(grid) => grid.reset(origin, height),
                SampleCache::Lerps(last) => *last = None,
            }
        }
    }
}

// Conservative point-sampler dependency analysis. In particular, interpolation
// and height-search nodes keep their original evaluation path. A Y slice
// removes dependence even when its input contains genuinely 3D noise.
pub(crate) fn y_invariant(function: &DensityFunction, idx: u32) -> bool {
    let child = |idx| y_invariant(function, idx);
    match function.node(idx) {
        Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset | Node::EndIsland(_) => true,
        Node::Gradient { axis, .. } => !matches!(axis, Axis::Y),
        Node::Slice { axis: Axis::Y, .. } => true,
        Node::Slice { input, .. } | Node::Cache(input) | Node::Unary(_, input)
        | Node::BinaryConst(_, input, _, _) | Node::Clamp { input, .. } => child(*input),
        Node::Binary(_, a, b) | Node::Pow { base: a, exponent: b }
        | Node::Round { input: a, multiple: b, .. } => child(*a) && child(*b),
        Node::Lerp { alpha, first, second } => child(*alpha) && child(*first) && child(*second),
        Node::Noise { y_scale, shift_x, shift_z, .. } => {
            *y_scale == 0.0 && shift_x.is_none_or(child) && shift_z.is_none_or(child)
        }
        Node::Shift { kind, .. } => !matches!(kind, ShiftKind::Shift),
        Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
            child(*input) && child(*when_in_range) && child(*when_out_of_range)
        }
        Node::IntervalSelect { input, functions, .. } => child(*input) && functions.iter().all(|i| child(*i)),
        Node::Spline(spline) => spline_y_invariant(function, spline),
        _ => false,
    }
}

fn spline_y_invariant(function: &DensityFunction, spline: &Spline) -> bool {
    y_invariant(function, spline.coordinate) && spline.values.iter().all(|value| match value {
        SplineValue::Constant(_) => true,
        SplineValue::Multi(spline) => spline_y_invariant(function, spline),
    })
}


/// `SamplerContext.sampleValueCached`
/// (`SamplerContext`).
fn sample_node(function: &DensityFunction, slots: &[Option<usize>], caches: &mut [SampleCache], idx: u32, ctx: FunctionContext) -> f32 {
    let ctx = match slots[idx as usize].map(|slot| &caches[slot]) {
        Some(SampleCache::UniformY(_)) => FunctionContext::new(ctx.x, 0, ctx.z),
        _ => ctx,
    };
    let pos = (ctx.x, ctx.y, ctx.z);
    if let Some(slot) = slots[idx as usize] {
        let cached = match &caches[slot] {
            SampleCache::Point(Some((key, value))) if *key == pos && !value.is_nan() => Some(*value),
            SampleCache::Corners(values) => values.get(&pos).copied(),
            SampleCache::Grid(grid) => grid.get(pos),
            SampleCache::Lerps(last) => {
                let last = *last;
                return sample_interpolated(function, slots, caches, idx, ctx, slot, last);
            }
            SampleCache::UniformY(Some((key, value)))
                if *key == (ctx.x, 0, ctx.z) && !value.is_nan() => Some(*value),
            _ => None,
        };
        if let Some(value) = cached {
            return value;
        }
    }
    let value = function.eval_node(idx, ctx, &mut |child, point| sample_node(function, slots, caches, child, point));
    if let Some(slot) = slots[idx as usize] {
        match &mut caches[slot] {
            SampleCache::Point(last) => *last = Some((pos, value)),
            SampleCache::Corners(values) => { values.insert(pos, value); }
            SampleCache::UniformY(last) => *last = Some(((ctx.x, 0, ctx.z), value)),
            SampleCache::Grid(grid) => grid.insert(pos, value),
            SampleCache::Lerps(_) => unreachable!("the interpolator was handled above"),
        }
    }
    value
}

fn sample_interpolated(
    function: &DensityFunction,
    slots: &[Option<usize>],
    caches: &mut [SampleCache],
    idx: u32,
    ctx: FunctionContext,
    slot: usize,
    last: Option<LerpMemo>,
) -> f32 {
    use crate::mth::lerp_f32;

    let (xz, y, input) = function.interpolated(idx).expect("compiled interpolator");
    // for_surface builds this cache only for positive powers of two.
    let (rx, ry, rz) = (ctx.x & (xz - 1), ctx.y & (y - 1), ctx.z & (xz - 1));
    // The point evaluator returns an exact corner without any lerps there.
    if rx == 0 && ry == 0 && rz == 0 {
        return sample_node(function, slots, caches, input, ctx);
    }
    let (x0, y0, z0) = (ctx.x - rx, ctx.y - ry, ctx.z - rz);
    let key = (ctx.x, y0, z0);
    let [v00, v10, v01, v11] = match last {
        Some((old, values)) if old == key => values,
        _ => {
            let mut corner = |dx: i32, dy: i32, dz: i32| {
                sample_node(function, slots, caches, input, FunctionContext::new(
                    x0 + dx * xz, y0 + dy * y, z0 + dz * xz,
                ))
            };
            let ax = rx as f32 / xz as f32;
            // Preserve Mth.lerp3's X-pair order, then lerp Y and Z below.
            let values = [
                lerp_f32(ax, corner(0, 0, 0), corner(1, 0, 0)),
                lerp_f32(ax, corner(0, 1, 0), corner(1, 1, 0)),
                lerp_f32(ax, corner(0, 0, 1), corner(1, 0, 1)),
                lerp_f32(ax, corner(0, 1, 1), corner(1, 1, 1)),
            ];
            caches[slot] = SampleCache::Lerps(Some((key, values)));
            values
        }
    };
    let ay = ry as f32 / y as f32;
    let az = rz as f32 / xz as f32;
    lerp_f32(az, lerp_f32(ay, v00, v10), lerp_f32(ay, v01, v11))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RandomState, sample_points};

    #[test]
    fn interpolation_corners_are_reused_without_changing_point_bits() {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        let function = rs.named_density("minecraft:overworld/ore_vein/toggle").unwrap();
        let mut sampler = PointDensitySampler::new(function.clone());
        for x in -4..0 {
            for z in -4..0 {
                for y in (-8..0).rev() {
                    let point = FunctionContext::new(x, y, z);
                    assert_eq!(sampler.sample(point).to_bits(), function.compute(point).to_bits());
                }
            }
        }
        let corners: usize = sampler.caches.iter().map(|cache| match cache {
            SampleCache::Corners(values) => values.len(),
            _ => 0,
        }).sum();
        assert_eq!(corners, 8, "128 blocks must sample only the cell's eight distinct corners");
    }

    #[test]
    fn surface_corners_and_x_lerps_keep_point_bits_across_chunks() {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        #[allow(unused_mut)]
        let mut df = rs.named_density("minecraft:overworld/ore_vein/toggle").unwrap();
        #[cfg(feature = "vanilla-aot")]
        {
            df = df.with_aot_ore_vein(None);
        }
        let mut sampler = PointDensitySampler::for_surface(df.clone());
        let mut allocation = None;
        for (cx, cz) in [(-16, -16), (0, 16), (-16, -16)] {
            sampler.reset((cx, -64, cz), 384);
            for x in cx..cx + 4 {
                for z in cz..cz + 4 {
                    for y in (-8..0).rev() {
                        let p = FunctionContext::new(x, y, z);
                        assert_eq!(sampler.sample(p).to_bits(), df.compute(p).to_bits(), "{p:?}");
                    }
                }
            }
            let grid = sampler.caches.iter().find_map(|cache| match cache {
                SampleCache::Grid(grid) => Some(grid),
                _ => None,
            }).unwrap();
            assert_eq!(grid.values.len(), 1225);
            assert_eq!(grid.values.iter().filter(|x| !x.is_nan()).count(), 8);
            assert!(grid.overflow.is_empty());
            assert_eq!(*allocation.get_or_insert(grid.values.as_ptr()), grid.values.as_ptr());
            assert!(sampler.caches.iter().any(|c| matches!(c, SampleCache::Lerps(Some(_)))));
            let outside = FunctionContext::new(cx - 7, -17, cz - 1);
            assert_eq!(sampler.sample(outside).to_bits(), df.compute(outside).to_bits());
        }
    }

    #[test]
    fn ore_y_gates_only_reject_nonpositive_point_samples() {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        for (field, band) in [("copper_density", 0..50), ("iron_density", -60..-8)] {
            let df = rs.named_density(&format!("minecraft:overworld/ore_vein/{field}")).unwrap();
            let sampler = PointDensitySampler::for_surface(df.clone());
            assert_eq!(sampler.positive_y_band().as_ref(), Some(&band));
            for y in (-64..64).chain([-4065, 4063]).filter(|y| !band.contains(y)) {
                assert!(df.compute(FunctionContext::new(17, y, 19)) <= 0.0);
            }
        }
    }

    #[test]
    fn material_density_samplers_match_vanilla_263_fixtures() {
        // Probe density-all on the pinned 26.3 jar: six ore fields, 250 points,
        // four seeds, the same oracle fixtures tests/density.rs compares.
        let fields = [
            ("vein_toggle", "toggle"), ("vein_gap", "gap"),
            ("vein_richness", "richness"), ("vein_mask", "mask"),
            ("vein_copper_density", "copper_density"), ("vein_iron_density", "iron_density"),
        ];
        let mut compared = 0;
        for seed in [20260930, 0, -1, 123456789] {
            let rs = RandomState::create("minecraft:overworld", seed);
            let path = format!("{}/tests/fixtures/density-{seed}.json", env!("CARGO_MANIFEST_DIR"));
            let fixture: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            for (field, name) in fields {
                let function = rs.named_density(&format!("minecraft:overworld/ore_vein/{name}")).unwrap();
                let mut sampler = PointDensitySampler::new(function);
                let mut surface = PointDensitySampler::for_surface(sampler.function.clone());
                for (i, (x, y, z)) in sample_points(250).into_iter().enumerate() {
                    let expected = u32::from_str_radix(fixture["minecraft:overworld"][field][i].as_str().unwrap(), 16).unwrap();
                    let actual = sampler.sample(FunctionContext::new(x as i32, y as i32, z as i32));
                    assert_eq!(actual.to_bits(), expected, "{field} @{seed} point {i}");
                    let point = FunctionContext::new(x as i32, y as i32, z as i32);
                    surface.reset((point.x & !15, -64, point.z & !15), 384);
                    assert_eq!(surface.sample(point).to_bits(), expected, "{field} optimized @{seed} point {i}");
                    compared += 1;
                }
            }
        }
        assert_eq!(compared, 6000);
        eprintln!("material density vanilla 26.3: {compared}/6000 point bits match");
    }

    #[test]
    fn quart_column_climate_matches_vanilla_263_fixtures() {
        let mut compared = 0;
        for seed in [20260930, 0, -1, 123456789] {
            let path = format!("{}/tests/fixtures/density-{seed}.json", env!("CARGO_MANIFEST_DIR"));
            let fixture: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            for preset in ["minecraft:overworld", "minecraft:nether", "minecraft:end"] {
                let rs = RandomState::create(preset, seed);
                for field in ["temperature", "vegetation", "continents", "erosion", "depth", "ridges"] {
                    let function = rs.router_field(field);
                    let mut sampler = PointDensitySampler::for_quart_columns(function.clone());
                    for (i, (x, y, z)) in sample_points(250).into_iter().enumerate() {
                        let expected = u32::from_str_radix(fixture[preset][field][i].as_str().unwrap(), 16).unwrap();
                        let actual = sampler.sample(FunctionContext::new(x as i32, y as i32, z as i32));
                        assert_eq!(actual.to_bits(), expected, "{preset}.{field} @{seed} point {i}");
                        compared += 1;
                    }
                }
            }
        }
        assert_eq!(compared, 18000);
        eprintln!("quart-column climate vanilla 26.3: {compared}/18000 point bits match");
    }

    #[test]
    fn quart_column_climate_reuses_xz_without_reordering_biomes() {
        use crate::{BiomeSource, Sampler};
        for preset in ["minecraft:overworld", "minecraft:nether"] {
            let rs = RandomState::create(preset, 332303982);
            let sampler = Sampler::from_router(rs.router());
            let source = BiomeSource::from_preset(preset);
            // Independent RTrees keep last-result warm starts separate, while
            // section -> x -> y -> z order remains LevelChunkSection.
            let reference_source = BiomeSource::from_preset(preset);
            for cx in [-2, 0, 17] {
                let cached = crate::chunk::fill_palette_from_noise(&source, &sampler, cx, -1, -64, 384, None);
                for section in 0..24 {
                    for x in 0..4 {
                        for y in 0..4 {
                            for z in 0..4 {
                                let qx = cx * 4 + x as i32;
                                let qy = -16 + section as i32 * 4 + y as i32;
                                let qz = -4 + z as i32;
                                let expected = reference_source.get_noise_biome(qx, qy, qz, &sampler);
                                assert_eq!(cached[section][(y * 4 + z) * 4 + x], expected);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn neighbouring_chunk_interleave_preserves_fresh_climate_point_bits() {
        // Each biome resolver owns its buffers (MultiNoiseBiomeSource);
        // NoiseChunk likewise creates a context-local sampler set.
        // Keep A alive while sampling B, then revisit A. Also deliberately reuse
        // one point sampler across both chunks to exercise the full coordinate
        // tags (the old sixteen-slot layout collides at these chunk boundaries).
        for seed in [20260930, 332303982] {
            for preset in ["minecraft:overworld", "minecraft:nether"] {
                let rs = RandomState::create(preset, seed);
                for field in ["temperature", "vegetation", "continents", "erosion", "depth", "ridges"] {
                    let function = rs.router_field(field);
                    let mut a = PointDensitySampler::for_quart_columns(function.clone());
                    let mut b = PointDensitySampler::for_quart_columns(function.clone());
                    let mut shared = PointDensitySampler::for_quart_columns(function.clone());
                    for x in [0, 12] {
                        for z in [0, 12] {
                            for y in [-64, -4, 0, 64, 128, 316] {
                                let point_a = FunctionContext::new(-16 + x, y, z);
                                let point_b = FunctionContext::new(x, y, z);
                                for (in_a, point) in [(true, point_a), (false, point_b), (true, point_a)] {
                                    let sampler = if in_a { &mut a } else { &mut b };
                                    let expected = function.compute(point).to_bits();
                                    assert_eq!(sampler.sample(point).to_bits(), expected,
                                        "{preset}.{field} @{seed} local {point:?}");
                                    assert_eq!(shared.sample(point).to_bits(), expected,
                                        "{preset}.{field} @{seed} shared {point:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn quart_column_cache_normalizes_only_uniform_y_dependencies() {
        let rs = RandomState::create("minecraft:overworld", 0);
        let noises = FxHashMap::default();
        let empty = FxHashMap::default();
        let gradient = serde_json::json!({
            "type": "minecraft:gradient", "axis": "y",
            "from_coordinate": -64, "to_coordinate": 320,
            "from_value": 1.5, "to_value": -1.5
        });
        for document in [
            serde_json::json!({"type":"minecraft:cache", "input":gradient}),
            serde_json::json!({"type":"minecraft:slice", "axis":"y", "coordinate":17, "input":gradient}),
            serde_json::json!({
                "type":"minecraft:cache", "input":{
                    "type":"minecraft:gradient", "axis":"x",
                    "from_coordinate":-64, "to_coordinate":320,
                    "from_value":1.5, "to_value":-1.5
                }
            }),
        ] {
            let mut compiler = crate::density::Compiler::new(&empty, &noises, 0, false, rs.positional);
            let root = compiler.compile_value(&document);
            let function = compiler.finish(root);
            let mut sampler = PointDensitySampler::for_quart_columns(function.clone());
            for x in [-32, 0, 16, 1, -31, 0] {
                for y in [-64, 0, 128, 319] {
                    let ctx = FunctionContext::new(x, y, -4);
                    assert_eq!(sampler.sample(ctx).to_bits(), function.compute(ctx).to_bits());
                }
            }
        }
    }
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn sample_ore_vein_aot_avx512(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y: i32,
    z: i32,
) -> f32 {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(noises);
    sampler.sample(&wrapped, x, y, z)
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn sample_ore_vein_aot_avx2(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y: i32,
    z: i32,
) -> f32 {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(noises);
    sampler.sample(&wrapped, x, y, z)
}

#[cfg(feature = "vanilla-aot")]
#[inline(always)]
fn sample_ore_vein_aot(
    sampler: &mut worldgen_vanilla_aot::OreVeinAotSampler,
    noises: &crate::random_state::OverworldAotNoises,
    x: i32,
    y: i32,
    z: i32,
) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            return unsafe { sample_ore_vein_aot_avx512(sampler, noises, x, y, z) };
        }
        #[cfg(target_feature = "avx2")]
        {
            return unsafe { sample_ore_vein_aot_avx2(sampler, noises, x, y, z) };
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { sample_ore_vein_aot_avx2(sampler, noises, x, y, z) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(noises);
        return sampler.sample(&wrapped, x, y, z);
    }
    #[allow(unreachable_code)]
    sampler.sample(noises, x, y, z)
}
