//! The density-function AST, parser and flat `Vec<Node>` evaluator, at 26.3.
//!
//! 26.3 replaced the whole density package (`docs/26.3-upgrade-diff.md` §7):
//! `levelgen/DensityFunctions` moved to `levelgen/densityfunction/` and split
//! into `DensityFunctions` (registry + factories), `densityfunction/{generator,
//! op}/*` (one class per node) and `densityfunction/{DensitySampler,
//! DensityVolume,SamplerContext,…}` (volume/point sampling). Every node samples
//! in **`float`** (`DensitySampler.sampleValue` returns `float`,
//! `DensitySampler`); `cache_once`/`cache_2d`/`cache_all_in_cell`/
//! `flat_cache` collapsed into one `cache` node (`CacheFunction`);
//! `shifted_noise` folded into `noise` with optional `shift_x`/`shift_z`
//! (`NoiseFunction`); `y_clamped_gradient` became `gradient` with an
//! `axis` (`GradientFunction`); `end_islands` became
//! `end_outer_islands` (`EndIslandFunction`); `invert` is a `div`/`sub`
//! composition; and `argument1`/`argument2` are `left`/`right`
//! (`BinaryFunction`).
//!
//! Our evaluator keeps the flat `Vec<Node>` design: one node per JSON object,
//! children by index, side tables for instantiated noise and for the argument
//! ranges vanilla tracks on `Interval`.

use rustc_hash::FxHashMap;
use serde_json::Value;

use mc_random::RandomSource;

use crate::mth;
use crate::synth263::{BlendedNoise, FbmSet, NoiseParameters, NoiseStack, NormalNoise, SimplexNoise};

/// The point a density function is sampled at — `DensitySampler.sampleValue`'s
/// `(blockX, blockY, blockZ)`.
#[derive(Clone, Copy, Debug)]
pub struct FunctionContext {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl FunctionContext {
    pub fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }
}

/// `UnaryFunction.Type` (`UnaryFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryKind {
    Abs,
    Square,
    Cube,
    Sqrt,
    HalfNegative,
    QuarterNegative,
    Reciprocal,
    Negate,
    Squeeze,
    Log,
    Sign,
}

impl UnaryKind {
    /// `UnaryFunction.LeakyReLUSampler.apply` (`UnaryFunction`).
    #[inline]
    fn leaky_relu(negative_factor: f32, input: f32) -> f32 {
        if input > 0.0 {
            input
        } else {
            input * negative_factor
        }
    }

    /// The point-sample body of each `UnaryFunction.*Sampler`.
    #[inline]
    pub fn apply(self, input: f32) -> f32 {
        match self {
            UnaryKind::Abs => input.abs(),
            UnaryKind::Square => input * input,
            // `Mth.cube` (`Mth`).
            UnaryKind::Cube => input * input * input,
            UnaryKind::Sqrt => input.sqrt(),
            UnaryKind::HalfNegative => Self::leaky_relu(0.5, input),
            UnaryKind::QuarterNegative => Self::leaky_relu(0.25, input),
            UnaryKind::Reciprocal => 1.0 / input,
            UnaryKind::Negate => -input,
            // `UnaryFunction.SqueezeSampler` (`UnaryFunction`).
            UnaryKind::Squeeze => {
                let clamped = input.clamp(-1.0, 1.0);
                clamped / 2.0 - clamped * clamped * clamped / 24.0
            }
            // `UnaryFunction.LogSampler` (`UnaryFunction`).
            UnaryKind::Log => {
                if input > 0.0 {
                    input.ln().max(0.0)
                } else {
                    0.0
                }
            }
            UnaryKind::Sign => {
                if input == 0.0 {
                    0.0
                } else if input > 0.0 {
                    1.0
                } else {
                    -1.0
                }
            }
        }
    }
}

/// `BinaryFunction.Type` (`BinaryFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryKind {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

/// `RoundFunction.Type` (`RoundFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoundKind {
    Floor,
    Round,
    Ceil,
    Truncate,
}

impl RoundKind {
    /// `RoundFunction.roundToInteger` (`RoundFunction`).
    #[inline]
    pub(crate) fn round_to_integer(self, input: f32) -> f32 {
        match self {
            RoundKind::Floor => input.floor(),
            // `Math.round(float)` rounds half up.
            RoundKind::Round => (input + 0.5).floor(),
            RoundKind::Ceil => input.ceil(),
            RoundKind::Truncate => {
                if input > 0.0 {
                    input.floor()
                } else {
                    input.ceil()
                }
            }
        }
    }
}

/// `DistanceMetric` (`DistanceMetric`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DistanceMetric {
    Euclidean,
    EuclideanSquared,
    Manhattan,
    Chebyshev,
}

impl DistanceMetric {
    fn from_name(name: &str) -> Self {
        match name {
            "euclidean" => DistanceMetric::Euclidean,
            "euclidean_squared" => DistanceMetric::EuclideanSquared,
            "manhattan" => DistanceMetric::Manhattan,
            "chebyshev" => DistanceMetric::Chebyshev,
            other => panic!("unknown distance metric {other}"),
        }
    }

    /// `DistanceMetric.compute(dx, dy, dz)` (`DistanceMetric`).
    #[inline]
    fn compute(self, dx: f32, dy: f32, dz: f32) -> f32 {
        match self {
            DistanceMetric::Euclidean => mth::sqrt_f32(dx * dx + dy * dy + dz * dz),
            DistanceMetric::EuclideanSquared => dx * dx + dy * dy + dz * dz,
            DistanceMetric::Manhattan => dx.abs() + dy.abs() + dz.abs(),
            DistanceMetric::Chebyshev => dx.abs().max(dy.abs()).max(dz.abs()),
        }
    }
}

/// `Direction.Axis`: the axis a `gradient` or `slice` varies along.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn from_name(name: &str) -> Self {
        match name {
            "x" => Axis::X,
            "y" => Axis::Y,
            "z" => Axis::Z,
            other => panic!("unknown axis {other}"),
        }
    }

    #[inline]
    fn choose(self, x: i32, y: i32, z: i32) -> i32 {
        match self {
            Axis::X => x,
            Axis::Y => y,
            Axis::Z => z,
        }
    }
}

/// `TilingMode` (`TilingMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TilingMode {
    ClampToEdge,
    Repeat,
    MirroredRepeat,
}

/// Contiguous arena representation of `CubicSpline<SplineFunction.Coordinate>`
/// (`FG5`: eliminates hundreds of nested `Box<Spline>` + `Vec` pointer chases per
/// evaluation while preserving exact IEEE-754 binary-search and Hermite arithmetic).
#[derive(Clone, Debug)]
pub(crate) struct FlatSplineHeader {
    pub coordinate: u32,
    pub offset: u32,
    pub len: u16,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum FlatSplineVal {
    Constant(f32),
    SubSpline(u32),
}

#[derive(Clone, Debug)]
pub(crate) struct FlatSpline {
    pub headers: Box<[FlatSplineHeader]>,
    pub locations: Box<[f32]>,
    pub derivatives: Box<[f32]>,
    pub values: Box<[FlatSplineVal]>,
}

impl FlatSpline {
    #[inline]
    pub(crate) fn eval(&self, get_coord: &mut (impl FnMut(u32) -> f32 + ?Sized)) -> f32 {
        self.eval_node(0, get_coord)
    }

    #[inline]
    fn eval_node(&self, hdr_idx: u32, get_coord: &mut (impl FnMut(u32) -> f32 + ?Sized)) -> f32 {
        let hdr = &self.headers[hdr_idx as usize];
        let input = get_coord(hdr.coordinate);
        let off = hdr.offset as usize;
        let len = hdr.len as usize;
        let locs = &self.locations[off..off + len];
        let ders = &self.derivatives[off..off + len];
        let vals = &self.values[off..off + len];
        let start = mth::binary_search(0, len as i32, |i| input < locs[i as usize]) - 1;
        let last = len as i32 - 1;
        if start < 0 {
            let base = match vals[0] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
            };
            let d = ders[0];
            return if d == 0.0 { base } else { base + d * (input - locs[0]) };
        }
        if start == last {
            let li = last as usize;
            let base = match vals[li] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
            };
            let d = ders[li];
            return if d == 0.0 { base } else { base + d * (input - locs[li]) };
        }
        let si = start as usize;
        let x1 = locs[si];
        let x2 = locs[si + 1];
        let t = (input - x1) / (x2 - x1);
        let y1 = match vals[si] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
        };
        let y2 = match vals[si + 1] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node(sub, get_coord),
        };
        let d1 = ders[si];
        let d2 = ders[si + 1];
        let a = d1 * (x2 - x1) - (y2 - y1);
        let b = -d2 * (x2 - x1) + (y2 - y1);
        mth::lerp_f32(t, y1, y2) + t * (1.0 - t) * mth::lerp_f32(t, a, b)
    }

    /// Evaluate directly against a precomputed table of node values (zero closure overhead).
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn eval_from_slice(&self, node_vals: &[f32]) -> f32 {
        self.eval_node_from_slice(0, node_vals)
    }

    #[inline]
    fn eval_node_from_slice(&self, hdr_idx: u32, node_vals: &[f32]) -> f32 {
        let hdr = &self.headers[hdr_idx as usize];
        let input = node_vals[hdr.coordinate as usize];
        let off = hdr.offset as usize;
        let len = hdr.len as usize;
        let locs = &self.locations[off..off + len];
        let ders = &self.derivatives[off..off + len];
        let vals = &self.values[off..off + len];
        let start = mth::binary_search(0, len as i32, |i| input < locs[i as usize]) - 1;
        let last = len as i32 - 1;
        if start < 0 {
            let base = match vals[0] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
            };
            let d = ders[0];
            return if d == 0.0 { base } else { base + d * (input - locs[0]) };
        }
        if start == last {
            let li = last as usize;
            let base = match vals[li] {
                FlatSplineVal::Constant(c) => c,
                FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
            };
            let d = ders[li];
            return if d == 0.0 { base } else { base + d * (input - locs[li]) };
        }
        let si = start as usize;
        let x1 = locs[si];
        let x2 = locs[si + 1];
        let t = (input - x1) / (x2 - x1);
        let y1 = match vals[si] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
        };
        let y2 = match vals[si + 1] {
            FlatSplineVal::Constant(c) => c,
            FlatSplineVal::SubSpline(sub) => self.eval_node_from_slice(sub, node_vals),
        };
        let d1 = ders[si];
        let d2 = ders[si + 1];
        let a = d1 * (x2 - x1) - (y2 - y1);
        let b = -d2 * (x2 - x1) + (y2 - y1);
        mth::lerp_f32(t, y1, y2) + t * (1.0 - t) * mth::lerp_f32(t, a, b)
    }

    pub(crate) fn bounds(&self) -> (f32, f32) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for v in self.values.iter() {
            if let FlatSplineVal::Constant(c) = *v {
                lo = lo.min(c);
                hi = hi.max(c);
            }
        }
        (lo, hi)
    }
}

/// One AST node.
#[derive(Clone, Debug)]
pub(crate) enum Node {
    /// `ConstantFunction` (`ConstantFunction`).
    Constant(f32),
    /// `UnaryFunction` (`UnaryFunction`).
    Unary(UnaryKind, u32),
    /// `BinaryFunction` (`BinaryFunction`).
    Binary(BinaryKind, u32, u32),
    /// The constant folds `BinaryFunction.compileSampler` produces
    /// (`BinaryFunction`): `value_is_left` says which side `c` was.
    BinaryConst(BinaryKind, u32, f32, bool),
    /// `ClampFunction` (`ClampFunction`).
    Clamp { input: u32, min: f32, max: f32 },
    /// `RoundFunction` (`RoundFunction`).
    Round {
        kind: RoundKind,
        input: u32,
        multiple: u32,
    },
    /// `PowFunction` (`PowFunction`).
    Pow { base: u32, exponent: u32 },
    /// `LerpFunction` (`LerpFunction`).
    Lerp {
        alpha: u32,
        first: u32,
        second: u32,
    },
    /// `GradientFunction` (`GradientFunction`).
    Gradient {
        axis: Axis,
        tiling: TilingMode,
        from_coordinate: i32,
        to_coordinate: i32,
        from_value: f32,
        to_value: f32,
    },
    /// `SliceFunction` (`SliceFunction`).
    Slice {
        axis: Axis,
        coordinate: i32,
        input: u32,
    },
    /// `NoiseFunction` (`NoiseFunction`); a `zero` shift compiles away
    /// (`NoiseFunction`).
    Noise {
        noise: u32,
        xz_scale: f64,
        y_scale: f64,
        shift_x: Option<u32>,
        shift_z: Option<u32>,
    },
    /// `ShiftNoiseFunction.Shift` / `.ShiftA` / `.ShiftB`
    /// (`ShiftNoiseFunction`).
    Shift { kind: ShiftKind, noise: u32 },
    /// `SimpleDensityFunction.BLEND_ALPHA` (`SimpleDensityFunction`).
    BlendAlpha,
    /// `SimpleDensityFunction.BLEND_OFFSET` (`SimpleDensityFunction`).
    BlendOffset,
    /// `SimpleDensityFunction.BEARDIFIER` (`SimpleDensityFunction`).
    Beardifier,
    /// `BlendDensityFunction` (`BlendDensityFunction`).
    BlendDensity(u32),
    /// `RangeChoiceFunction` (`RangeChoiceFunction`).
    RangeChoice {
        input: u32,
        min_inclusive: f32,
        max_exclusive: f32,
        when_in_range: u32,
        when_out_of_range: u32,
    },
    /// `IntervalSelectFunction` (`IntervalSelectFunction`).
    IntervalSelect {
        input: u32,
        thresholds: Vec<f32>,
        functions: Vec<u32>,
    },
    /// `SplineFunction` (`SplineFunction`).
    Spline(FlatSpline),
    /// `CacheFunction` (`CacheFunction`): a pass-through here; the
    /// marker survives for `NoiseChunk`'s cache assignment.
    Cache(u32),
    /// `InterpolatedFunction` (`InterpolatedFunction`).
    Interpolated {
        input: u32,
        cell_size_xz: i32,
        cell_size_y: i32,
    },
    /// `FindTopSurfaceFunction` (`FindTopSurfaceFunction`).
    FindTopSurface {
        density: u32,
        upper_bound: u32,
        lower_bound: i32,
        cell_height: i32,
    },
    /// `BlendedNoise` used as `old_blended_noise` (`BlendedNoise`).
    OldBlendedNoise(u32),
    /// `EndIslandFunction` (`EndIslandFunction`).
    EndIsland(u32),
    /// `DistanceToPointFunction` (`DistanceToPointFunction`).
    DistanceToPoint {
        x: i32,
        y: i32,
        z: i32,
        metric: DistanceMetric,
    },
}

/// `ShiftNoiseFunction` variants (`ShiftNoiseFunction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ShiftKind {
    Shift,
    ShiftA,
    ShiftB,
}

/// Compiled density function. The node and side tables are `Arc`-shared, so a
/// clone (one per `NoiseChunk` field) copies no table data.
#[derive(Clone, Debug)]
pub struct DensityFunction {
    nodes: std::sync::Arc<[Node]>,
    root: u32,
    noises: std::sync::Arc<[NoiseStack]>,
    blended: std::sync::Arc<[(BlendedNoise, FbmSet)]>,
    islands: std::sync::Arc<[SimplexNoise]>,
    /// Per-node argument range (`Interval.min`/`max`), used by `Min`/`Max`
    /// short-circuits and by the callers that bound a field.
    pub(crate) min_v: std::sync::Arc<[f32]>,
    pub(crate) max_v: std::sync::Arc<[f32]>,
    /// Precomputed per-node Y-invariance table (computed once at compile time in O(N),
    /// replacing repeated recursive tree walks per chunk in `NoiseChunk::wrap_df`).
    y_inv: std::sync::Arc<[bool]>,
    /// The chunk's `Beardifier` (`Beardifier.CONTEXT_KEY`); `None` is
    /// `Beardifier.EMPTY` (0).
    beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    /// Optional AOT ore-vein fast path for vanilla 26.3 Overworld.
    #[cfg(feature = "vanilla-aot")]
    aot_ore_vein: Option<(worldgen_vanilla_aot::OreVeinKind, std::sync::Arc<crate::random_state::OverworldAotNoises>)>,
}

impl DensityFunction {
    pub fn beardifier(&self) -> Option<&crate::structure::beardifier::Beardifier> {
        self.beardifier.as_deref()
    }

    #[must_use]
    pub fn with_beardifier(
        mut self,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    ) -> Self {
        self.beardifier = beardifier;
        self
    }

    #[cfg(feature = "vanilla-aot")]
    pub(crate) fn with_aot_ore_vein(
        mut self,
        aot: Option<(worldgen_vanilla_aot::OreVeinKind, std::sync::Arc<crate::random_state::OverworldAotNoises>)>,
    ) -> Self {
        self.aot_ore_vein = aot;
        self
    }

    #[cfg(feature = "vanilla-aot")]
    pub(crate) fn aot_ore_vein(
        &self,
    ) -> Option<(worldgen_vanilla_aot::OreVeinKind, std::sync::Arc<crate::random_state::OverworldAotNoises>)> {
        self.aot_ore_vein.clone()
    }

    pub fn root(&self) -> u32 {
        self.root
    }

    /// If `idx` is a plain unshifted `Node::Noise` (`shift_x == None && shift_z == None`)
    /// with finite scales, returns `(noise_idx, xz_scale, y_scale)`.
    pub(crate) fn pure_unshifted_noise(&self, idx: u32) -> Option<(u32, f64, f64)> {
        match self.nodes.get(idx as usize)? {
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x: None,
                shift_z: None,
            } if xz_scale.is_finite() && y_scale.is_finite() => Some((*noise, *xz_scale, *y_scale)),
            _ => None,
        }
    }

    /// True iff this density function's value never depends on `ctx.y` (2D XZ-only field).
    /// Conservative: returns `false` for any node that may observe `ctx.y`.
    pub fn is_y_independent(&self) -> bool {
        fn spline_y_indep(sp: &FlatSpline, nodes: &[Node], memo: &mut [u8]) -> bool {
            sp.headers.iter().all(|h| node_y_indep(h.coordinate, nodes, memo))
        }
        fn node_y_indep(idx: u32, nodes: &[Node], memo: &mut [u8]) -> bool {
            let i = idx as usize;
            if memo[i] != 0 {
                return memo[i] == 2;
            }
            let ok = match &nodes[i] {
                Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset | Node::EndIsland(_) => true,
                Node::Unary(_, a)
                | Node::BinaryConst(_, a, _, _)
                | Node::Clamp { input: a, .. }
                | Node::BlendDensity(a)
                | Node::Cache(a) => node_y_indep(*a, nodes, memo),
                Node::Binary(_, a, b)
                | Node::Round { input: a, multiple: b, .. }
                | Node::Pow { base: a, exponent: b } => {
                    node_y_indep(*a, nodes, memo) && node_y_indep(*b, nodes, memo)
                }
                Node::Lerp { alpha, first, second } => {
                    node_y_indep(*alpha, nodes, memo)
                        && node_y_indep(*first, nodes, memo)
                        && node_y_indep(*second, nodes, memo)
                }
                Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                    node_y_indep(*input, nodes, memo)
                        && node_y_indep(*when_in_range, nodes, memo)
                        && node_y_indep(*when_out_of_range, nodes, memo)
                }
                Node::IntervalSelect { input, functions, .. } => {
                    node_y_indep(*input, nodes, memo)
                        && functions.iter().all(|&f| node_y_indep(f, nodes, memo))
                }
                Node::Gradient { axis, .. } => *axis != Axis::Y,
                Node::Slice { axis, input, .. } => *axis == Axis::Y || node_y_indep(*input, nodes, memo),
                Node::Noise { y_scale, shift_x, shift_z, .. } => {
                    *y_scale == 0.0
                        && shift_x.map_or(true, |s| node_y_indep(s, nodes, memo))
                        && shift_z.map_or(true, |s| node_y_indep(s, nodes, memo))
                }
                Node::Shift { kind, .. } => matches!(kind, ShiftKind::ShiftA | ShiftKind::ShiftB),
                Node::Spline(sp) => spline_y_indep(sp, nodes, memo),
                Node::Beardifier
                | Node::Interpolated { .. }
                | Node::FindTopSurface { .. }
                | Node::OldBlendedNoise(_)
                | Node::DistanceToPoint { .. } => false,
            };
            memo[i] = if ok { 2 } else { 1 };
            ok
        }
        let mut memo = vec![0u8; self.nodes.len()];
        node_y_indep(self.root, &self.nodes, &mut memo)
    }

    /// True iff subgraph rooted at `root` never depends on `ctx.y`.
    pub(crate) fn is_node_y_independent(&self, root: u32) -> bool {
        fn node_y_indep(idx: u32, nodes: &[Node], memo: &mut [u8]) -> bool {
            let i = idx as usize;
            if memo[i] != 0 {
                return memo[i] == 2;
            }
            let ok = match &nodes[i] {
                Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset | Node::EndIsland(_) => true,
                Node::Unary(_, a)
                | Node::BinaryConst(_, a, _, _)
                | Node::Clamp { input: a, .. }
                | Node::BlendDensity(a)
                | Node::Cache(a) => node_y_indep(*a, nodes, memo),
                Node::Binary(_, a, b)
                | Node::Round { input: a, multiple: b, .. }
                | Node::Pow { base: a, exponent: b } => {
                    node_y_indep(*a, nodes, memo) && node_y_indep(*b, nodes, memo)
                }
                Node::Lerp { alpha, first, second } => {
                    node_y_indep(*alpha, nodes, memo)
                        && node_y_indep(*first, nodes, memo)
                        && node_y_indep(*second, nodes, memo)
                }
                Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                    node_y_indep(*input, nodes, memo)
                        && node_y_indep(*when_in_range, nodes, memo)
                        && node_y_indep(*when_out_of_range, nodes, memo)
                }
                Node::IntervalSelect { input, functions, .. } => {
                    node_y_indep(*input, nodes, memo)
                        && functions.iter().all(|&f| node_y_indep(f, nodes, memo))
                }
                Node::Gradient { axis, .. } => *axis != Axis::Y,
                Node::Slice { axis, input, .. } => *axis == Axis::Y || node_y_indep(*input, nodes, memo),
                Node::Noise { y_scale, shift_x, shift_z, .. } => {
                    *y_scale == 0.0
                        && shift_x.map_or(true, |s| node_y_indep(s, nodes, memo))
                        && shift_z.map_or(true, |s| node_y_indep(s, nodes, memo))
                }
                Node::Shift { kind, .. } => matches!(kind, ShiftKind::ShiftA | ShiftKind::ShiftB),
                Node::Spline(sp) => sp.headers.iter().all(|h| node_y_indep(h.coordinate, nodes, memo)),
                Node::Beardifier
                | Node::Interpolated { .. }
                | Node::FindTopSurface { .. }
                | Node::OldBlendedNoise(_)
                | Node::DistanceToPoint { .. } => false,
            };
            memo[i] = if ok { 2 } else { 1 };
            ok
        }
        let mut memo = vec![0u8; self.nodes.len()];
        node_y_indep(root, &self.nodes, &mut memo)
    }

    /// Match `Add(Gradient(Y), y_inv)` or `Add(y_inv, Gradient(Y))` (peeling `Cache`),
    /// returning `(tiling, from_c, to_c, from_v, to_v, y_inv_node, grad_is_left)`.
    /// Used by `PaletteSampler` (`EG7`) to batch Overworld `depth` across 16 quart columns.
    #[allow(clippy::type_complexity)]
    pub(crate) fn match_y_gradient_plus_yinv(
        &self,
    ) -> Option<(TilingMode, i32, i32, f32, f32, u32, bool)> {
        let peel = |mut idx: u32| -> u32 {
            while let Node::Cache(inner) = self.nodes[idx as usize] {
                idx = inner;
            }
            idx
        };
        let Node::Binary(BinaryKind::Add, a, b) = self.nodes[peel(self.root) as usize] else {
            return None;
        };
        let a_p = peel(a);
        let b_p = peel(b);
        if let Node::Gradient {
            axis: Axis::Y,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } = self.nodes[a_p as usize]
        {
            if self.is_node_y_independent(b_p) {
                return Some((tiling, from_coordinate, to_coordinate, from_value, to_value, b_p, true));
            }
        }
        if let Node::Gradient {
            axis: Axis::Y,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } = self.nodes[b_p as usize]
        {
            if self.is_node_y_independent(a_p) {
                return Some((tiling, from_coordinate, to_coordinate, from_value, to_value, a_p, false));
            }
        }
        None
    }

    /// Batch-evaluate subgraph `root` at 16 `(xs[k], y0, zs[k])` points in one bottom-up
    /// topological pass, using 16-wide AVX-512 / 8-wide AVX2 `NoiseStack::get_xz_batch` (`EG7`).
    /// Returns `true` if all reachable nodes are supported; otherwise leaves `out` untouched
    /// and returns `false` so callers fall back cleanly to scalar evaluation.
    pub(crate) fn try_eval_node_batch16(
        &self,
        root: u32,
        xs: &[i32; 16],
        y0: i32,
        zs: &[i32; 16],
        out: &mut [f32; 16],
    ) -> bool {
        let len = (root as usize) + 1;
        if len > self.nodes.len() {
            return false;
        }
        // Mark reachable nodes from `root` (top-down over topological order `child < parent`).
        let mut live_stack = [false; 128];
        let mut live_vec = Vec::new();
        let live: &mut [bool] = if len <= 128 {
            &mut live_stack[..len]
        } else {
            live_vec.resize(len, false);
            &mut live_vec[..]
        };
        live[root as usize] = true;
        for idx in (0..len).rev() {
            if !live[idx] {
                continue;
            }
            match &self.nodes[idx] {
                Node::Constant(_)
                | Node::BlendAlpha
                | Node::BlendOffset
                | Node::Gradient { .. }
                | Node::Shift { .. } => {}
                Node::Unary(_, a)
                | Node::BinaryConst(_, a, _, _)
                | Node::Clamp { input: a, .. }
                | Node::BlendDensity(a)
                | Node::Cache(a) => {
                    live[*a as usize] = true;
                }
                Node::Binary(_, a, b)
                | Node::Round { input: a, multiple: b, .. }
                | Node::Pow { base: a, exponent: b } => {
                    live[*a as usize] = true;
                    live[*b as usize] = true;
                }
                Node::Lerp { alpha, first, second } => {
                    live[*alpha as usize] = true;
                    live[*first as usize] = true;
                    live[*second as usize] = true;
                }
                Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                    live[*input as usize] = true;
                    live[*when_in_range as usize] = true;
                    live[*when_out_of_range as usize] = true;
                }
                Node::IntervalSelect { input, functions, .. } => {
                    live[*input as usize] = true;
                    for &f in functions {
                        live[f as usize] = true;
                    }
                }
                Node::Noise { shift_x, shift_z, .. } => {
                    if let Some(sx) = *shift_x {
                        live[sx as usize] = true;
                    }
                    if let Some(sz) = *shift_z {
                        live[sz as usize] = true;
                    }
                }
                Node::Spline(sp) => {
                    for h in &sp.headers {
                        live[h.coordinate as usize] = true;
                    }
                }
                Node::Slice { .. }
                | Node::Beardifier
                | Node::Interpolated { .. }
                | Node::FindTopSurface { .. }
                | Node::OldBlendedNoise(_)
                | Node::EndIsland(_)
                | Node::DistanceToPoint { .. } => return false,
            }
        }

        thread_local! {
            static BATCH16_SCRATCH: std::cell::RefCell<Vec<[f32; 16]>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        BATCH16_SCRATCH.with(|cell| {
            let mut vals = cell.borrow_mut();
            if vals.len() < len {
                vals.resize(len, [0.0f32; 16]);
            }
            let mut x_buf = [0.0f64; 16];
            let mut z_buf = [0.0f64; 16];
            for idx in 0..len {
                if !live[idx] {
                    continue;
                }
                let row: [f32; 16] = match &self.nodes[idx] {
                    Node::Constant(c) => [*c; 16],
                    Node::BlendAlpha => [1.0f32; 16],
                    Node::BlendOffset => [0.0f32; 16],
                    Node::Cache(a) | Node::BlendDensity(a) => vals[*a as usize],
                    Node::Unary(kind, a) => {
                        let src = vals[*a as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = kind.apply(src[k]);
                        }
                        r
                    }
                    Node::Binary(kind, a, b) => {
                        let va = vals[*a as usize];
                        let vb = vals[*b as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = binary(*kind, va[k], || vb[k]);
                        }
                        r
                    }
                    Node::BinaryConst(kind, a, c, const_is_left) => {
                        let va = vals[*a as usize];
                        let mut r = [0.0f32; 16];
                        if *const_is_left {
                            for k in 0..16 {
                                r[k] = binary(*kind, *c, || va[k]);
                            }
                        } else {
                            for k in 0..16 {
                                r[k] = binary(*kind, va[k], || *c);
                            }
                        }
                        r
                    }
                    Node::Clamp { input, min, max } => {
                        let src = vals[*input as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = mth::clamp_f32(src[k], *min, *max);
                        }
                        r
                    }
                    Node::Round { kind, input, multiple } => {
                        let vi = vals[*input as usize];
                        let vm = vals[*multiple as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = if vm[k] == 0.0 {
                                vi[k]
                            } else {
                                kind.round_to_integer(vi[k] / vm[k]) * vm[k]
                            };
                        }
                        r
                    }
                    Node::Pow { base, exponent } => {
                        let vb = vals[*base as usize];
                        let ve = vals[*exponent as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = (vb[k] as f64).powf(ve[k] as f64) as f32;
                        }
                        r
                    }
                    Node::Lerp { alpha, first, second } => {
                        let va = vals[*alpha as usize];
                        let vf = vals[*first as usize];
                        let vs = vals[*second as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            let a = va[k];
                            r[k] = if a == 0.0 {
                                vf[k]
                            } else if a == 1.0 {
                                vs[k]
                            } else {
                                mth::lerp_f32(a, vf[k], vs[k])
                            };
                        }
                        r
                    }
                    Node::Gradient {
                        axis,
                        tiling,
                        from_coordinate,
                        to_coordinate,
                        from_value,
                        to_value,
                    } => {
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = gradient_at(
                                *axis,
                                *tiling,
                                *from_coordinate,
                                *to_coordinate,
                                *from_value,
                                *to_value,
                                FunctionContext::new(xs[k], y0, zs[k]),
                            );
                        }
                        r
                    }
                    Node::RangeChoice {
                        input,
                        min_inclusive,
                        max_exclusive,
                        when_in_range,
                        when_out_of_range,
                    } => {
                        let vi = vals[*input as usize];
                        let vin = vals[*when_in_range as usize];
                        let vout = vals[*when_out_of_range as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            let v = vi[k];
                            r[k] = if v >= *min_inclusive && v < *max_exclusive {
                                vin[k]
                            } else {
                                vout[k]
                            };
                        }
                        r
                    }
                    Node::IntervalSelect { input, thresholds, functions } => {
                        let vi = vals[*input as usize];
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            let v = vi[k];
                            let fi = thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
                            r[k] = vals[functions[fi] as usize][k];
                        }
                        r
                    }
                    Node::Noise { noise, xz_scale, y_scale, shift_x, shift_z } => {
                        match (*shift_x, *shift_z) {
                            (Some(sx), Some(sz)) => {
                                let vsx = vals[sx as usize];
                                let vsz = vals[sz as usize];
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale + vsx[k] as f64;
                                    z_buf[k] = zs[k] as f64 * *xz_scale + vsz[k] as f64;
                                }
                            }
                            (Some(sx), None) => {
                                let vsx = vals[sx as usize];
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale + vsx[k] as f64;
                                    z_buf[k] = zs[k] as f64 * *xz_scale;
                                }
                            }
                            (None, Some(sz)) => {
                                let vsz = vals[sz as usize];
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale;
                                    z_buf[k] = zs[k] as f64 * *xz_scale + vsz[k] as f64;
                                }
                            }
                            (None, None) => {
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * *xz_scale;
                                    z_buf[k] = zs[k] as f64 * *xz_scale;
                                }
                            }
                        }
                        let mut r = [0.0f32; 16];
                        self.noises[*noise as usize].get_xz_batch(
                            &x_buf,
                            y0 as f64 * *y_scale,
                            &z_buf,
                            &mut r,
                        );
                        r
                    }
                    Node::Shift { kind, noise } => {
                        let n = &self.noises[*noise as usize];
                        let mut r = [0.0f32; 16];
                        match kind {
                            ShiftKind::Shift => {
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * 0.25;
                                    z_buf[k] = zs[k] as f64 * 0.25;
                                }
                                n.get_xz_batch(&x_buf, y0 as f64 * 0.25, &z_buf, &mut r);
                                for v in &mut r {
                                    *v *= 4.0;
                                }
                            }
                            ShiftKind::ShiftA => {
                                for k in 0..16 {
                                    x_buf[k] = xs[k] as f64 * 0.25;
                                    z_buf[k] = zs[k] as f64 * 0.25;
                                }
                                n.get_xz_batch(&x_buf, 0.0, &z_buf, &mut r);
                                for v in &mut r {
                                    *v *= 4.0;
                                }
                            }
                            ShiftKind::ShiftB => {
                                for k in 0..16 {
                                    r[k] = 4.0 * n.get(zs[k] as f64 * 0.25, xs[k] as f64 * 0.25, 0.0);
                                }
                            }
                        }
                        r
                    }
                    Node::Spline(sp) => {
                        let mut r = [0.0f32; 16];
                        for k in 0..16 {
                            r[k] = sp.eval(&mut |coord| vals[coord as usize][k]);
                        }
                        r
                    }
                    _ => unreachable!(),
                };
                vals[idx] = row;
            }
            *out = vals[root as usize];
        });
        true
    }

    /// Convenience wrapper over [`Self::try_eval_node_batch16`] at `self.root`.
    #[inline]
    pub(crate) fn try_eval_batch16(
        &self,
        xs: &[i32; 16],
        y0: i32,
        zs: &[i32; 16],
        out: &mut [f32; 16],
    ) -> bool {
        self.try_eval_node_batch16(self.root, xs, y0, zs, out)
    }

    /// The root's interpolated layer `(cell_size_xz, cell_size_y)` (`layer_of`, the node under `squeeze`/`min`/`add`
    /// that the fill interpolates). `None` when no `interpolated` node is reached.
    pub fn interpolated_cell_size(&self) -> Option<(i32, i32)> {
        match &self.nodes[self.layer_of(self.root) as usize] {
            Node::Interpolated {
                cell_size_xz,
                cell_size_y,
                ..
            } => Some((*cell_size_xz, *cell_size_y)),
            _ => None,
        }
    }

    /// The noise stack a `Noise` node samples (`NoiseFunction`'s table index).
    #[inline(always)]
    pub(crate) fn noise_stack(&self, noise: u32) -> &NoiseStack {
        &self.noises[noise as usize]
    }

    /// The `BlendedNoise` + `FbmSet` pair an `OldBlendedNoise` node samples.
    #[inline(always)]
    pub(crate) fn blended_noise(&self, idx: u32) -> &(BlendedNoise, FbmSet) {
        &self.blended[idx as usize]
    }

    /// True when peeling `Interpolated`/`Cache` wrappers from `root` lands on a
    /// `Node::FindTopSurface` (which always returns an exact integer `f32` value).
    pub(crate) fn is_find_top_surface_inner(&self) -> bool {
        let mut idx = self.root;
        loop {
            match self.nodes[idx as usize] {
                Node::Cache(inner) | Node::Interpolated { input: inner, .. } => idx = inner,
                Node::FindTopSurface { .. } => return true,
                _ => return false,
            }
        }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn min_value(&self, idx: u32) -> f32 {
        self.min_v[idx as usize]
    }

    pub fn max_value(&self, idx: u32) -> f32 {
        self.max_v[idx as usize]
    }

    /// O(1) lookup of precomputed Y-invariance for node `idx` (matching `density_sampler::y_invariant`).
    #[inline]
    pub(crate) fn is_y_invariant_node(&self, idx: u32) -> bool {
        self.y_inv[idx as usize]
    }

    pub(crate) fn node(&self, idx: u32) -> &Node {
        &self.nodes[idx as usize]
    }

    /// `(cell_size_xz, cell_size_y, input)` when `idx` is an `interpolated`
    /// node (`InterpolatedFunction`).
    pub fn interpolated(&self, idx: u32) -> Option<(i32, i32, u32)> {
        match self.nodes[idx as usize] {
            Node::Interpolated {
                input,
                cell_size_xz,
                cell_size_y,
            } => Some((cell_size_xz, cell_size_y, input)),
            _ => None,
        }
    }

    /// The innermost `interpolated` layer at or below `idx`, or `idx` itself —
    /// the node whose cell grid governs a column scan.
    /// Walk `idx` down to the innermost `interpolated` layer, unwrapping the
    /// nodes that a column scan must not let swallow the cell structure
    /// (`cache`/`interpolated`/`binary`/`unary`/`clamp`/`round`) and stop at
    /// the first node whose sampling is per-cell. `sample_cell_column` then
    /// evaluates that layer's input on the cell grid.
    ///
    /// `NoiseChunk`'s `final_density` is `add(min(postProcess(...), noodle),
    /// beardifier)` whose left arm is `squeeze(interpolated(...))`, so the
    /// innermost layer is two levels below the root.
    pub fn layer_of(&self, idx: u32) -> u32 {
        let mut cur = idx;
        for _ in 0..64 {
            match &self.nodes[cur as usize] {
                Node::Interpolated { .. } => return cur,
                Node::Cache(inner) | Node::BlendDensity(inner) => cur = *inner,
                Node::Unary(_, inner) => cur = *inner,
                Node::Binary(_, a, _) | Node::BinaryConst(_, a, _, _) => cur = *a,
                Node::Clamp { input, .. } => cur = *input,
                Node::Round { input, .. } => cur = *input,
                _ => return cur,
            }
        }
        cur
    }

    /// `true` when `idx` is a `cache` node (`CacheFunction`).
    pub fn is_cache(&self, idx: u32) -> bool {
        matches!(self.nodes[idx as usize], Node::Cache(_))
    }

    /// The `cache` node's input, when `idx` is one.
    pub fn cache_input(&self, idx: u32) -> Option<u32> {
        match self.nodes[idx as usize] {
            Node::Cache(input) => Some(input),
            _ => None,
        }
    }

    /// One point sample (`DensitySampler.sampleValue`).
    pub fn compute(&self, ctx: FunctionContext) -> f32 {
        self.eval(self.root, ctx)
    }

    /// [`DensityFunction::compute`] with the blender's samples for the blend nodes (`None` = unblended).
    pub fn compute_with(&self, ctx: FunctionContext, blend: Option<&dyn BlendSamples>) -> f32 {
        self.eval_with(self.root, ctx, blend)
    }

    /// [`DensityFunction::compute_volume`] with the blender's samples for the blend nodes (`None` = unblended).
    pub fn compute_volume_with(&self, ctx: FunctionContext, blend: Option<&dyn BlendSamples>) -> f32 {
        self.eval_volume_with(self.root, ctx.x, ctx.y, ctx.z, blend)
    }

    pub fn fill_array(&self, out: &mut [f32], points: &[FunctionContext]) {
        for (slot, ctx) in out.iter_mut().zip(points.iter()) {
            *slot = self.compute(*ctx);
        }
    }

    /// One sample through the *volume* path (`DensitySampler.sampleVolume` for
    /// a single-cell volume): `Noise` leaves use `Noise.addToVolume`
    /// (`NoiseFunction`) and an `interpolated` node collapses to its
    /// input, which is vanilla's `sizeX/sizeZ == 1` fast path
    /// (`InterpolatedFunction`). This is what
    /// `NoiseBasedChunkGenerator.iterateNoiseColumn` samples
    /// (`NoiseBasedChunkGenerator`).
    pub fn compute_volume(&self, ctx: FunctionContext) -> f32 {
        self.eval_volume(self.root, ctx.x, ctx.y, ctx.z)
    }

    /// `InterpolatedFunction.Sampler.sampleVolume`'s cell-grid fast path
    /// (`InterpolatedFunction`, `sampleWithBlockStep` +
    /// `fillCell`): sample the `interpolated` node's input on its cell grid
    /// only — one evaluation per `cellSizeXz x cellSizeY x cellSizeXz` cell
    /// corner, not one per block — then trilinearly fill every block. That is
    /// the ~1/32 cost difference between vanilla and a naive per-block scan.
    ///
    /// `xs` / `zs` are block coordinates inside one column, `ys` the block
    /// range; the returned grid is `[size_z][size_x][size_y]` with the same
    /// block-index mapping as the caller's volume.
    ///
    /// This is `InterpolatedFunction.Sampler.sampleVolume` followed by the
    /// parents of the layer being evaluated per block
    /// (`InterpolatedFunction`): vanilla fills the interpolated
    /// layer's *buffer*, so every node above it — `squeeze`, `add`, the
    /// beardifier — still runs once per block on the interpolated value.
    pub fn sample_cell_column(
        &self,
        layer: u32,
        xs: &[i32],
        ys: &[i32],
        zs: &[i32],
    ) -> Vec<f32> {
        self.sample_cell_column_with(layer, xs, ys, zs, None)
    }

    /// [`Self::sample_cell_column`] with the blender's samples for the blend nodes below `layer`.
    /// The corner grid of `layer`'s input over the cells of `xs`/`ys`/`zs`, the values `fillCell` interpolates
    /// (`InterpolatedFunction`): one input value per cell corner, with one extra cell on an axis whose
    /// last block is not cell-aligned.
    fn corner_grid(&self, layer: u32, xs: &[i32], ys: &[i32], zs: &[i32], blend: Option<&dyn BlendSamples>) -> CornerGrid {
        let (cell_xz, cell_y, input) = self.interpolated(layer).unwrap_or((4, 8, self.root));
        let min_cell_x = xs[0].div_euclid(cell_xz);
        let min_cell_y = ys[0].div_euclid(cell_y);
        let min_cell_z = zs[0].div_euclid(cell_xz);
        let max_cell_x = xs[xs.len() - 1].div_euclid(cell_xz);
        let max_cell_y = ys[ys.len() - 1].div_euclid(cell_y);
        let max_cell_z = zs[zs.len() - 1].div_euclid(cell_xz);
        let aligned = |b: i32, c: i32| b.rem_euclid(c) == 0;
        let count_x = max_cell_x - min_cell_x + 1 + if aligned(xs[xs.len() - 1], cell_xz) { 0 } else { 1 };
        let count_y = max_cell_y - min_cell_y + 1 + if aligned(ys[ys.len() - 1], cell_y) { 0 } else { 1 };
        let count_z = max_cell_z - min_cell_z + 1 + if aligned(zs[zs.len() - 1], cell_xz) { 0 } else { 1 };
        let gi = |cx: i32, cy: i32, cz: i32| (cy + (cx + cz * count_x) * count_y) as usize;
        let mut grid = vec![0.0f32; (count_x * count_y * count_z) as usize];
        for cz in 0..count_z {
            for cx in 0..count_x {
                for cy in 0..count_y {
                    let (bx, by, bz) = ((min_cell_x + cx) * cell_xz, (min_cell_y + cy) * cell_y, (min_cell_z + cz) * cell_xz);
                    grid[gi(cx, cy, cz)] = self.eval_volume_with(input, bx, by, bz, blend);
                }
            }
        }
        CornerGrid {
            grid,
            count_x,
            count_y,
            count_z,
            min_cell: (min_cell_x, min_cell_y, min_cell_z),
            cell: (cell_xz, cell_y),
        }
    }

    /// Diagnostic: the eight corner values of every cell of `layer`'s grid over `xs`/`ys`/`zs`, as `(cell origin,
    /// [v000, v100, v010, v110, v001, v101, v011, v111])` in `fillCell`'s argument order.
    pub fn cell_corners(&self, layer: u32, xs: &[i32], ys: &[i32], zs: &[i32], blend: Option<&dyn BlendSamples>) -> Vec<((i32, i32, i32), [f32; 8])> {
        let g = self.corner_grid(layer, xs, ys, zs, blend);
        let gi = |cx: i32, cy: i32, cz: i32| (cy + (cx + cz * g.count_x) * g.count_y) as usize;
        let (cell_xz, cell_y) = g.cell;
        let mut out = Vec::new();
        for cz in 0..g.count_z - 1 {
            for cx in 0..g.count_x - 1 {
                for cy in 0..g.count_y - 1 {
                    let origin = (
                        (g.min_cell.0 + cx) * cell_xz,
                        (g.min_cell.1 + cy) * cell_y,
                        (g.min_cell.2 + cz) * cell_xz,
                    );
                    let v = |dx: i32, dy: i32, dz: i32| g.grid[gi(cx + dx, cy + dy, cz + dz)];
                    out.push((origin, [v(0, 0, 0), v(1, 0, 0), v(0, 1, 0), v(1, 1, 0), v(0, 0, 1), v(1, 0, 1), v(0, 1, 1), v(1, 1, 1)]));
                }
            }
        }
        out
    }

    pub fn sample_cell_column_with(
        &self,
        layer: u32,
        xs: &[i32],
        ys: &[i32],
        zs: &[i32],
        blend: Option<&dyn BlendSamples>,
    ) -> Vec<f32> {
        // `layer` is the innermost `interpolated` node (`layer_of`); its cell
        // size governs the grid.
        // `InterpolatedFunction`: the corner grid (see `corner_grid`).
        let CornerGrid {
            grid,
            count_x,
            count_y,
            count_z,
            min_cell: (min_cell_x, min_cell_y, min_cell_z),
            cell: (cell_xz, cell_y),
        } = self.corner_grid(layer, xs, ys, zs, blend);
        let gi = |cx: i32, cy: i32, cz: i32| (cy + (cx + cz * count_x) * count_y) as usize;

        // `Mth.lerp` in the order `fillCell` uses (`InterpolatedFunction`),
        // then the parents of the layer, per block.
        let cell_xz_inv = 1.0f32 / cell_xz as f32;
        let cell_y_inv = 1.0f32 / cell_y as f32;
        let mut out = Vec::with_capacity(xs.len() * ys.len() * zs.len());
        for &z in zs {
            let cz = (z.div_euclid(cell_xz) - min_cell_z) as usize;
            let nz = (cz + 1).min(count_z as usize - 1);
            let alpha_z = z.rem_euclid(cell_xz) as f32 * cell_xz_inv;
            for &x in xs {
                let cx = (x.div_euclid(cell_xz) - min_cell_x) as usize;
                let nx = (cx + 1).min(count_x as usize - 1);
                let alpha_x = x.rem_euclid(cell_xz) as f32 * cell_xz_inv;
                // `fillCell` walks y ascending *within a cell*, starting from
                // `v_0_ + valueStep * y0` and accumulating with `value +=
                // valueStep` (`InterpolatedFunction`). Reproduce
                // that accumulation rather than a `lerp`: the two differ in the
                // last bits, and the height oracle is bit-exact.
                let mut last_cy: Option<i32> = None;
                let mut ramp = 0.0f32;
                let mut value_step = 0.0f32;
                for &y in ys {
                    let cy = y.div_euclid(cell_y);
                    let cy_idx = (cy - min_cell_y) as usize;
                    let ny = (cy_idx + 1).min(count_y as usize - 1);
                    let offset = y.rem_euclid(cell_y) as f32;
                    let v000 = grid[gi(cx as i32, cy_idx as i32, cz as i32)];
                    let v100 = grid[gi(nx as i32, cy_idx as i32, cz as i32)];
                    let v010 = grid[gi(cx as i32, ny as i32, cz as i32)];
                    let v110 = grid[gi(nx as i32, ny as i32, cz as i32)];
                    let v001 = grid[gi(cx as i32, cy_idx as i32, nz as i32)];
                    let v101 = grid[gi(nx as i32, cy_idx as i32, nz as i32)];
                    let v011 = grid[gi(cx as i32, ny as i32, nz as i32)];
                    let v111 = grid[gi(nx as i32, ny as i32, nz as i32)];
                    let v00_ = mth::lerp_f32(alpha_z, v000, v001);
                    let v01_ = mth::lerp_f32(alpha_z, v010, v011);
                    let v10_ = mth::lerp_f32(alpha_z, v100, v101);
                    let v11_ = mth::lerp_f32(alpha_z, v110, v111);
                    let v_0_ = mth::lerp_f32(alpha_x, v00_, v10_);
                    let v_1_ = mth::lerp_f32(alpha_x, v01_, v11_);
                    if last_cy != Some(cy) {
                        last_cy = Some(cy);
                        value_step = (v_1_ - v_0_) * cell_y_inv;
                        ramp = v_0_ + value_step * offset;
                    } else {
                        ramp += value_step;
                    }
                    let full = self.eval_with_layer(self.root, FunctionContext::new(x, y, z), layer, ramp);
                    out.push(full);
                }
            }
        }
        out
    }

    /// The oracle-exact column: the whole tree evaluated at every block, with no
    /// interpolation. `InterpolatedFunction` only ever *replaces* corner values,
    /// so any nested layer inside `layer`'s input must interpolate on its own
    /// grid; until `sample_cell_column` models that, this is what the height
    /// query uses, and it matches vanilla bit-for-bit (see
    /// `--test structures base_height_matches`).
    pub fn sample_column_exact(&self, ys: &[i32], x: i32, z: i32) -> Vec<f32> {
        ys.iter()
            .map(|&y| self.eval_volume(self.root, x, y, z))
            .collect()
    }

    /// Evaluate `idx`, returning `subst` instead of the `layer` node's own
    /// value — the parents of an `interpolated` layer still run per block
    /// (`InterpolatedFunction`).
    fn eval_with_layer(&self, idx: u32, ctx: FunctionContext, layer: u32, subst: f32) -> f32 {
        if idx == layer {
            return subst;
        }
        self.eval_node(idx, ctx, &mut |cidx, cctx| {
            self.eval_with_layer(cidx, cctx, layer, subst)
        })
    }

    fn eval_volume(&self, idx: u32, x: i32, y: i32, z: i32) -> f32 {
        self.eval_volume_with(idx, x, y, z, None)
    }

    /// The volume evaluator with the blender's samples: the blend nodes read `blend` (BlendAlpha and
    /// BlendOffset at the block column, BlendDensity blends its input at the block, `Blender`);
    /// `None` evaluates them as an unblended tree (alpha 1, offset 0, density unchanged).
    fn eval_volume_with(&self, idx: u32, x: i32, y: i32, z: i32, blend: Option<&dyn BlendSamples>) -> f32 {
        match &self.nodes[idx as usize] {
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x: None,
                shift_z: None,
            } => {
                return self.noises[*noise as usize].add_to_volume(x, y, z, *xz_scale, *y_scale, 1.0)
            }
            Node::Interpolated { input, .. } => return self.eval_volume_with(*input, x, y, z, blend),
            Node::FindTopSurface { .. } => {
                return self.eval_find_top_surface_memo(idx, x, y, z, blend, true);
            }
            Node::BlendAlpha => {
                if let Some(b) = blend {
                    return b.alpha(x, z);
                }
            }
            Node::BlendOffset => {
                if let Some(b) = blend {
                    return b.offset(x, z);
                }
            }
            Node::BlendDensity(inner) => {
                if let Some(b) = blend {
                    let input = self.eval_volume_with(*inner, x, y, z, blend);
                    return b.density(x, y, z, input);
                }
            }
            _ => {}
        }
        self.eval_node(idx, FunctionContext::new(x, y, z), &mut |cidx, cctx| {
            self.eval_volume_with(cidx, cctx.x, cctx.y, cctx.z, blend)
        })
    }

    fn eval(&self, idx: u32, ctx: FunctionContext) -> f32 {
        self.eval_with(idx, ctx, None)
    }

    /// The point evaluator with the blender's samples (see [`Self::eval_volume_with`]).
    fn eval_with(&self, idx: u32, ctx: FunctionContext, blend: Option<&dyn BlendSamples>) -> f32 {
        match &self.nodes[idx as usize] {
            Node::FindTopSurface { .. } => {
                return self.eval_find_top_surface_memo(idx, ctx.x, ctx.y, ctx.z, blend, false);
            }
            Node::BlendAlpha => {
                if let Some(b) = blend {
                    return b.alpha(ctx.x, ctx.z);
                }
            }
            Node::BlendOffset => {
                if let Some(b) = blend {
                    return b.offset(ctx.x, ctx.z);
                }
            }
            Node::BlendDensity(inner) => {
                if let Some(b) = blend {
                    let input = self.eval_with(*inner, ctx, blend);
                    return b.density(ctx.x, ctx.y, ctx.z, input);
                }
            }
            _ => {}
        }
        self.eval_node(idx, ctx, &mut |cidx, cctx| self.eval_with(cidx, cctx, blend))
    }

    /// Evaluate a `Node::FindTopSurface` with a TLS `y_inv` stamp memo so all Y-invariant
    /// subtrees (`shift_x/z`, `continents`, `erosion`, `ridges`, `offset`/`factor` splines)
    /// are computed at most once across `upper_bound` and all `probe_y` iterations (`FG3`).
    fn eval_find_top_surface_memo(
        &self,
        idx: u32,
        x: i32,
        y: i32,
        z: i32,
        blend: Option<&dyn BlendSamples>,
        volume_mode: bool,
    ) -> f32 {
        YINV_COL_MEMO.with(|cell| {
            let Ok(mut memo) = cell.try_borrow_mut() else {
                return self.eval_node(idx, FunctionContext::new(x, y, z), &mut |cidx, cctx| {
                    if volume_mode {
                        self.eval_volume_with(cidx, cctx.x, cctx.y, cctx.z, blend)
                    } else {
                        self.eval_with(cidx, cctx, blend)
                    }
                });
            };
            memo.begin(self.nodes.len());
            self.eval_memo_node(idx, FunctionContext::new(x, y, z), x, z, blend, volume_mode, &mut memo)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_memo_node(
        &self,
        idx: u32,
        ctx: FunctionContext,
        col_x: i32,
        col_z: i32,
        blend: Option<&dyn BlendSamples>,
        volume_mode: bool,
        memo: &mut YInvColMemo,
    ) -> f32 {
        let i = idx as usize;
        let cacheable = ctx.x == col_x && ctx.z == col_z && self.y_inv[i];
        if cacheable && memo.stamps[i] == memo.stamp {
            return memo.values[i];
        }
        let val = match &self.nodes[i] {
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x: None,
                shift_z: None,
            } if volume_mode => {
                self.noises[*noise as usize].add_to_volume(ctx.x, ctx.y, ctx.z, *xz_scale, *y_scale, 1.0)
            }
            Node::Interpolated { input, .. } if volume_mode => {
                self.eval_memo_node(*input, ctx, col_x, col_z, blend, volume_mode, memo)
            }
            Node::BlendAlpha => blend.map_or(1.0, |b| b.alpha(ctx.x, ctx.z)),
            Node::BlendOffset => blend.map_or(0.0, |b| b.offset(ctx.x, ctx.z)),
            Node::BlendDensity(inner) => {
                let v = self.eval_memo_node(*inner, ctx, col_x, col_z, blend, volume_mode, memo);
                blend.map_or(v, |b| b.density(ctx.x, ctx.y, ctx.z, v))
            }
            _ => self.eval_node(idx, ctx, &mut |cidx, cctx| {
                self.eval_memo_node(cidx, cctx, col_x, col_z, blend, volume_mode, memo)
            }),
        };
        if cacheable {
            memo.stamps[i] = memo.stamp;
            memo.values[i] = val;
        }
        val
    }

    /// Evaluate node `idx`; children go through `intercept` so `NoiseChunk` can
    /// substitute interpolators. The sampler's callback stays monomorphic
    /// through child and spline evaluation.
    pub fn eval_node(
        &self,
        idx: u32,
        ctx: FunctionContext,
        intercept: &mut (impl FnMut(u32, FunctionContext) -> f32 + ?Sized),
    ) -> f32 {
        match &self.nodes[idx as usize] {
            Node::Constant(v) => *v,
            Node::Unary(kind, input) => kind.apply(intercept(*input, ctx)),
            Node::Binary(kind, left, right) => {
                let a = intercept(*left, ctx);
                // `MinSampler`/`MaxSampler.sampleValue` (`BinaryFunction`)
                // skip the right operand entirely when the left is already
                // beyond its bound, so the right side is never evaluated.
                match kind {
                    BinaryKind::Min if a <= self.min_v[*right as usize] => return a,
                    BinaryKind::Max if a >= self.max_v[*right as usize] => return a,
                    _ => {}
                }
                // (short-circuits above use our derived Interval bounds)
                binary(*kind, a, || intercept(*right, ctx))
            }
            Node::BinaryConst(kind, other, c, value_is_left) => {
                let v = intercept(*other, ctx);
                let (left, right) = if *value_is_left { (*c, v) } else { (v, *c) };
                binary(*kind, left, || right)
            }
            Node::Clamp { input, min, max } => mth::clamp_f32(intercept(*input, ctx), *min, *max),
            Node::Round {
                kind,
                input,
                multiple,
            } => {
                let input_value = intercept(*input, ctx);
                let multiple_value = intercept(*multiple, ctx);
                // `RoundFunction.Sampler.apply` (`RoundFunction`).
                if multiple_value == 0.0 {
                    input_value
                } else {
                    kind.round_to_integer(input_value / multiple_value) * multiple_value
                }
            }
            Node::Pow { base, exponent } => {
                let b = intercept(*base, ctx) as f64;
                let e = intercept(*exponent, ctx) as f64;
                b.powf(e) as f32
            }
            Node::Lerp {
                alpha,
                first,
                second,
            } => {
                // `LerpFunction.Sampler.sampleValue` (`LerpFunction`):
                // alpha 0 and 1 return a branch untouched — the branch is NOT
                // evaluated through `lerp`, which matters in f32.
                let a = intercept(*alpha, ctx);
                if a == 0.0 {
                    return intercept(*first, ctx);
                }
                if a == 1.0 {
                    return intercept(*second, ctx);
                }
                mth::lerp_f32(a, intercept(*first, ctx), intercept(*second, ctx))
            }
            Node::Gradient {
                axis,
                tiling,
                from_coordinate,
                to_coordinate,
                from_value,
                to_value,
            } => gradient_at(
                *axis,
                *tiling,
                *from_coordinate,
                *to_coordinate,
                *from_value,
                *to_value,
                ctx,
            ),
            Node::Slice {
                axis,
                coordinate,
                input,
            } => {
                let mut sample = ctx;
                match axis {
                    Axis::X => sample.x = *coordinate,
                    Axis::Y => sample.y = *coordinate,
                    Axis::Z => sample.z = *coordinate,
                }
                intercept(*input, sample)
            }
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift_x,
                shift_z,
            } => {
                // `NoiseFunction.Sampler` / `ShiftedXzSampler.sampleValue`
                // (`NoiseFunction`).
                let x =
                    ctx.x as f64 * *xz_scale + shift_x.map_or(0.0, |s| intercept(s, ctx) as f64);
                let y = ctx.y as f64 * *y_scale;
                let z =
                    ctx.z as f64 * *xz_scale + shift_z.map_or(0.0, |s| intercept(s, ctx) as f64);
                self.noises[*noise as usize].get(x, y, z)
            }
            Node::Shift { kind, noise } => {
                let n = &self.noises[*noise as usize];
                match kind {
                    // `Shift`: `NoiseFunction(noise, .25, .25)`, then `* 4`.
                    ShiftKind::Shift => {
                        4.0 * n.get(ctx.x as f64 * 0.25, ctx.y as f64 * 0.25, ctx.z as f64 * 0.25)
                    }
                    // `ShiftA`: `NoiseFunction(noise, .25, 0.0)`, then `* 4`.
                    ShiftKind::ShiftA => 4.0 * n.get(ctx.x as f64 * 0.25, 0.0, ctx.z as f64 * 0.25),
                    // `ShiftB`: `noise.get(z*.25, x*.25, 0) * 4`.
                    ShiftKind::ShiftB => 4.0 * n.get(ctx.z as f64 * 0.25, ctx.x as f64 * 0.25, 0.0),
                }
            }
            Node::BlendAlpha => 1.0,
            Node::BlendOffset => 0.0,
            Node::Beardifier => self
                .beardifier
                .as_ref()
                .map_or(0.0, |b| b.compute(ctx.x, ctx.y, ctx.z) as f32),
            Node::BlendDensity(inner) => intercept(*inner, ctx),
            Node::RangeChoice {
                input,
                min_inclusive,
                max_exclusive,
                when_in_range,
                when_out_of_range,
            } => {
                let v = intercept(*input, ctx);
                if v >= *min_inclusive && v < *max_exclusive {
                    intercept(*when_in_range, ctx)
                } else {
                    intercept(*when_out_of_range, ctx)
                }
            }
            Node::IntervalSelect {
                input,
                thresholds,
                functions,
            } => {
                // `IntervalSelectFunction.selectSamplerIndex`
                // (`IntervalSelectFunction`): the first threshold
                // above the input, else the last function.
                let v = intercept(*input, ctx);
                let i = thresholds
                    .iter()
                    .position(|t| v < *t)
                    .unwrap_or(thresholds.len());
                intercept(functions[i], ctx)
            }
            Node::Spline(s) => s.eval(&mut |coord| intercept(coord, ctx)),
            // `CacheFunction` is a compile-time dedup marker and samples as its
            // input. `InterpolatedFunction.Sampler.sampleValue`
            // (`InterpolatedFunction`) is NOT the identity at a
            // point: it trilinearly interpolates the cell the point sits in
            // from the cell's eight corners. That matters for
            // `chunk_surface_level`, which 26.3 wraps in
            // `interpolated(…, 16, 1)`.
            Node::Cache(input) => intercept(*input, ctx),
            Node::Interpolated {
                input,
                cell_size_xz,
                cell_size_y,
            } => {
                let cell_xz = *cell_size_xz;
                let cell_y = *cell_size_y;
                let x_in_cell = ctx.x.rem_euclid(cell_xz);
                let y_in_cell = ctx.y.rem_euclid(cell_y);
                let z_in_cell = ctx.z.rem_euclid(cell_xz);
                if x_in_cell == 0 && y_in_cell == 0 && z_in_cell == 0 {
                    return intercept(*input, ctx);
                }
                let base_x = ctx.x - x_in_cell;
                let base_y = ctx.y - y_in_cell;
                let base_z = ctx.z - z_in_cell;
                let mut corner = |dx: i32, dy: i32, dz: i32| {
                    intercept(
                        *input,
                        FunctionContext::new(
                            base_x + dx * cell_xz,
                            base_y + dy * cell_y,
                            base_z + dz * cell_xz,
                        ),
                    )
                };
                let v000 = corner(0, 0, 0);
                let v100 = corner(1, 0, 0);
                let v010 = corner(0, 1, 0);
                let v110 = corner(1, 1, 0);
                let v001 = corner(0, 0, 1);
                let v101 = corner(1, 0, 1);
                let v011 = corner(0, 1, 1);
                let v111 = corner(1, 1, 1);
                mth::lerp3_f32(
                    x_in_cell as f32 / cell_xz as f32,
                    y_in_cell as f32 / cell_y as f32,
                    z_in_cell as f32 / cell_xz as f32,
                    v000, v100, v010, v110, v001, v101, v011, v111,
                )
            }
            Node::FindTopSurface {
                density,
                upper_bound,
                lower_bound,
                cell_height,
            } => {
                // `FindTopSurfaceFunction.findSurfaceFrom`
                // (`FindTopSurfaceFunction`).
                let upper = intercept(*upper_bound, ctx);
                let top_y = mth::floor_f32(upper / *cell_height as f32) * *cell_height;
                if top_y <= *lower_bound {
                    return *lower_bound as f32;
                }
                // Zero-asset runtime algebraic fast path (`FG3`): match
                // `c_outer * QuarterNegative((gradient_y + offset_yinv) * factor_yinv)`
                // (standard Overworld `initial_density_without_jaggedness`), hoisting
                // `offset` and `factor` out of the `probe_y` loop and jumping directly
                // to the linear crossing verified in exact `f32`.
                if let Some(pat) = self.match_find_top_surface_linear(*density) {
                    let probe_ctx = FunctionContext::new(ctx.x, top_y, ctx.z);
                    let off = intercept(pat.offset_node, probe_ctx);
                    let fac = intercept(pat.factor_node, probe_ctx);
                    let eval_y = |py: i32| -> f32 {
                        let g = gradient_at(
                            Axis::Y,
                            TilingMode::ClampToEdge,
                            pat.from_c,
                            pat.to_c,
                            pat.from_v,
                            pat.to_v,
                            FunctionContext::new(ctx.x, py, ctx.z),
                        );
                        let sum = if pat.grad_is_left { g + off } else { off + g };
                        let prod = if pat.sum_is_left {
                            binary(BinaryKind::Mul, sum, || fac)
                        } else {
                            binary(BinaryKind::Mul, fac, || sum)
                        };
                        let q = UnaryKind::QuarterNegative.apply(prod);
                        if pat.c_is_left {
                            binary(BinaryKind::Mul, pat.c_outer, || q)
                        } else {
                            binary(BinaryKind::Mul, q, || pat.c_outer)
                        }
                    };
                    let step = *cell_height;
                    let lo_y = *lower_bound;
                    // Monotone decreasing gradient (`to_v < from_v`, `from_c < to_c`, `fac > 0`, `c_outer > 0`):
                    // compute linear crossing and verify exact f32 boundary (`probe_y + step <= 0 && probe_y > 0`).
                    if fac > 0.0
                        && pat.c_outer > 0.0
                        && pat.from_c < pat.to_c
                        && pat.to_v < pat.from_v
                        && step > 0
                        && off.is_finite()
                        && fac.is_finite()
                    {
                        let slope = (pat.to_v - pat.from_v) / (pat.to_c - pat.from_c) as f32;
                        let y_cross = pat.from_c as f32 + (-off - pat.from_v) / slope;
                        if y_cross.is_finite() {
                            // Align `cand` to `top_y - k * step` just above `y_cross`.
                            let raw_start = (y_cross.ceil() as i32).saturating_add(step);
                            let mut probe_y = if raw_start >= top_y {
                                top_y
                            } else {
                                let rem = (top_y - raw_start).rem_euclid(step);
                                (raw_start + rem).min(top_y)
                            };
                            // Verify we didn't jump below an already-positive step.
                            if probe_y >= top_y || eval_y(probe_y) <= 0.0 {
                                while probe_y >= lo_y {
                                    if eval_y(probe_y) > 0.0 {
                                        return probe_y as f32;
                                    }
                                    probe_y -= step;
                                }
                                return lo_y as f32;
                            }
                        }
                    }
                    let mut probe_y = top_y;
                    while probe_y >= lo_y {
                        if eval_y(probe_y) > 0.0 {
                            return probe_y as f32;
                        }
                        probe_y -= step;
                    }
                    return lo_y as f32;
                }
                let mut probe_y = top_y;
                while probe_y >= *lower_bound {
                    let sample = FunctionContext::new(ctx.x, probe_y, ctx.z);
                    if intercept(*density, sample) > 0.0 {
                        return probe_y as f32;
                    }
                    probe_y -= *cell_height;
                }
                *lower_bound as f32
            }
            Node::OldBlendedNoise(i) => {
                let (blended, fbm) = &self.blended[*i as usize];
                blended.compute(fbm, ctx.x, ctx.y, ctx.z)
            }
            // `EndIslandFunction.Sampler.sampleValue`
            // (`EndIslandFunction`).
            Node::EndIsland(i) => {
                let n = &self.islands[*i as usize];
                (end_height(n, ctx.x / 8, ctx.z / 8) - 8.0) / 128.0
            }
            Node::DistanceToPoint { x, y, z, metric } => {
                metric.compute((*x - ctx.x) as f32, (*y - ctx.y) as f32, (*z - ctx.z) as f32)
            }
        }
    }
}

/// `BinaryFunction`'s point-sample bodies (`BinaryFunction`): `MUL`/`DIV`
/// short-circuit a zero left operand.
#[inline]
pub(crate) fn binary(kind: BinaryKind, left: f32, right: impl FnOnce() -> f32) -> f32 {
    match kind {
        BinaryKind::Add => left + right(),
        BinaryKind::Sub => left - right(),
        BinaryKind::Mul => {
            if left == 0.0 {
                0.0
            } else {
                left * right()
            }
        }
        BinaryKind::Div => {
            if left == 0.0 {
                0.0
            } else {
                left / right()
            }
        }
        BinaryKind::Min => left.min(right()),
        BinaryKind::Max => left.max(right()),
    }
}

/// `GradientFunction.compute` per `TilingMode` (`GradientFunction`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn gradient_at(
    axis: Axis,
    tiling: TilingMode,
    from_coordinate: i32,
    to_coordinate: i32,
    from_value: f32,
    to_value: f32,
    ctx: FunctionContext,
) -> f32 {
    let coordinate_range = to_coordinate - from_coordinate;
    let coordinate_factor = (to_value - from_value) / coordinate_range as f32;
    let coordinate = axis.choose(ctx.x, ctx.y, ctx.z);
    match tiling {
        TilingMode::ClampToEdge => {
            let min_coordinate = from_coordinate.min(to_coordinate);
            let max_coordinate = from_coordinate.max(to_coordinate);
            let relative = coordinate.clamp(min_coordinate, max_coordinate) - from_coordinate;
            from_value + relative as f32 * coordinate_factor
        }
        TilingMode::Repeat => {
            let relative = coordinate - from_coordinate;
            from_value + relative.rem_euclid(coordinate_range) as f32 * coordinate_factor
        }
        TilingMode::MirroredRepeat => {
            let relative = coordinate - from_coordinate;
            let tile_index = relative.div_euclid(coordinate_range);
            let local = relative - tile_index * coordinate_range;
            if tile_index & 1 == 0 {
                from_value + local as f32 * coordinate_factor
            } else {
                from_value + (coordinate_range - local) as f32 * coordinate_factor
            }
        }
    }
}

/// Per-thread stamp buffer for Y-invariant node memoization inside `FindTopSurface`.
struct YInvColMemo {
    stamp: u32,
    stamps: Vec<u32>,
    values: Vec<f32>,
}

impl YInvColMemo {
    fn new() -> Self {
        Self {
            stamp: 0,
            stamps: Vec::new(),
            values: Vec::new(),
        }
    }

    #[inline]
    fn begin(&mut self, node_count: usize) {
        if self.stamps.len() < node_count {
            self.stamps.resize(node_count, 0);
            self.values.resize(node_count, 0.0);
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.stamps.fill(0);
            self.stamp = 1;
        }
    }
}

thread_local! {
    static YINV_COL_MEMO: std::cell::RefCell<YInvColMemo> =
        std::cell::RefCell::new(YInvColMemo::new());
}

struct FindTopSurfaceLinear {
    c_outer: f32,
    c_is_left: bool,
    from_c: i32,
    to_c: i32,
    from_v: f32,
    to_v: f32,
    offset_node: u32,
    factor_node: u32,
    grad_is_left: bool,
    sum_is_left: bool,
}

impl DensityFunction {
    #[inline]
    fn peel_cache_idx(&self, mut idx: u32) -> u32 {
        while let Node::Cache(inner) = self.nodes[idx as usize] {
            idx = inner;
        }
        idx
    }

    fn match_find_top_surface_linear(&self, root: u32) -> Option<FindTopSurfaceLinear> {
        let Node::BinaryConst(BinaryKind::Mul, q_node, c_outer, c_is_left) =
            self.nodes[self.peel_cache_idx(root) as usize]
        else {
            return None;
        };
        let Node::Unary(UnaryKind::QuarterNegative, prod_node) =
            self.nodes[self.peel_cache_idx(q_node) as usize]
        else {
            return None;
        };
        let Node::Binary(BinaryKind::Mul, ma, mb) =
            self.nodes[self.peel_cache_idx(prod_node) as usize]
        else {
            return None;
        };
        let (sum_node, factor_node, sum_is_left) = if self.y_inv[mb as usize] {
            (ma, mb, true)
        } else if self.y_inv[ma as usize] {
            (mb, ma, false)
        } else {
            return None;
        };
        let Node::Binary(BinaryKind::Add, aa, ab) =
            self.nodes[self.peel_cache_idx(sum_node) as usize]
        else {
            return None;
        };
        let match_grad = |idx: u32| -> Option<(i32, i32, f32, f32)> {
            match self.nodes[self.peel_cache_idx(idx) as usize] {
                Node::Gradient {
                    axis: Axis::Y,
                    tiling: TilingMode::ClampToEdge,
                    from_coordinate,
                    to_coordinate,
                    from_value,
                    to_value,
                } => Some((from_coordinate, to_coordinate, from_value, to_value)),
                _ => None,
            }
        };
        if let Some((from_c, to_c, from_v, to_v)) = match_grad(aa)
            && self.y_inv[ab as usize]
        {
            return Some(FindTopSurfaceLinear {
                c_outer,
                c_is_left,
                from_c,
                to_c,
                from_v,
                to_v,
                offset_node: ab,
                factor_node,
                grad_is_left: true,
                sum_is_left,
            });
        }
        if let Some((from_c, to_c, from_v, to_v)) = match_grad(ab)
            && self.y_inv[aa as usize]
        {
            return Some(FindTopSurfaceLinear {
                c_outer,
                c_is_left,
                from_c,
                to_c,
                from_v,
                to_v,
                offset_node: aa,
                factor_node,
                grad_is_left: false,
                sum_is_left,
            });
        }
        None
    }
}

/// ABA-safe identity fingerprint of a `SimplexNoise` for TLS caching (`FG9`).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct IslandKey {
    perms_head: u64,
    offset_x: u64,
    offset_y: u64,
}

impl IslandKey {
    #[inline]
    fn of(island: &SimplexNoise) -> Self {
        let head = u64::from_le_bytes([
            island.base.perms[0],
            island.base.perms[1],
            island.base.perms[2],
            island.base.perms[3],
            island.base.perms[4],
            island.base.perms[5],
            island.base.perms[6],
            island.base.perms[7],
        ]);
        Self {
            perms_head: head,
            offset_x: island.base.offset_x.to_bits(),
            offset_y: island.base.offset_y.to_bits(),
        }
    }
}

const END_HEIGHT_CACHE_LEN: usize = 128;
const END_THRESH_CACHE_LEN: usize = 1024;

struct EndIslandTlsCache {
    height_keys: [(IslandKey, i32, i32, bool); END_HEIGHT_CACHE_LEN],
    height_vals: [f32; END_HEIGHT_CACHE_LEN],
    thresh_keys: [(IslandKey, i64, i64, bool); END_THRESH_CACHE_LEN],
    thresh_vals: [bool; END_THRESH_CACHE_LEN],
}

impl EndIslandTlsCache {
    fn new() -> Self {
        Self {
            height_keys: [(IslandKey::default(), 0, 0, false); END_HEIGHT_CACHE_LEN],
            height_vals: [0.0; END_HEIGHT_CACHE_LEN],
            thresh_keys: [(IslandKey::default(), 0, 0, false); END_THRESH_CACHE_LEN],
            thresh_vals: [false; END_THRESH_CACHE_LEN],
        }
    }
}

thread_local! {
    static END_ISLAND_CACHE: std::cell::RefCell<EndIslandTlsCache> =
        std::cell::RefCell::new(EndIslandTlsCache::new());
}

/// `EndIslandFunction.getHeightValue` (`EndIslandFunction`) with ABA-safe TLS caching
/// of both `(section_x, section_z)` results and `island.get_2d(tx, tz) < -0.9` tiles (`FG9`).
fn end_height(island: &SimplexNoise, section_x: i32, section_z: i32) -> f32 {
    let key = IslandKey::of(island);
    let h_slot = ((section_x.wrapping_mul(31) ^ section_z.wrapping_mul(131)) as usize)
        & (END_HEIGHT_CACHE_LEN - 1);
    END_ISLAND_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let entry = cache.height_keys[h_slot];
        if entry.3 && entry.0 == key && entry.1 == section_x && entry.2 == section_z {
            return cache.height_vals[h_slot];
        }
        let chunk_x = section_x / 2;
        let chunk_z = section_z / 2;
        let sub_x = section_x % 2;
        let sub_z = section_z % 2;
        let mut doffs = -100.0f32;
        for xo in -12..=12i32 {
            for zo in -12..=12i32 {
                let total_x = chunk_x as i64 + xo as i64;
                let total_z = chunk_z as i64 + zo as i64;
                if total_x * total_x + total_z * total_z > 4096 {
                    let t_slot = (((total_x as usize).wrapping_mul(73856093))
                        ^ ((total_z as usize).wrapping_mul(19349663)))
                        & (END_THRESH_CACHE_LEN - 1);
                    let te = cache.thresh_keys[t_slot];
                    let has_island = if te.3 && te.0 == key && te.1 == total_x && te.2 == total_z {
                        cache.thresh_vals[t_slot]
                    } else {
                        let v = island.get_2d(total_x as f64, total_z as f64) < -0.9;
                        cache.thresh_keys[t_slot] = (key, total_x, total_z, true);
                        cache.thresh_vals[t_slot] = v;
                        v
                    };
                    if has_island {
                        let island_size = (mth::abs_f32(total_x as f32) * 3439.0
                            + mth::abs_f32(total_z as f32) * 147.0)
                            % 13.0
                            + 9.0;
                        let xd = sub_x as f32 - xo as f32 * 2.0;
                        let zd = sub_z as f32 - zo as f32 * 2.0;
                        let new_doffs = mth::clamp_f32(
                            100.0 - mth::sqrt_f32(xd * xd + zd * zd) * island_size,
                            -100.0,
                            80.0,
                        );
                        doffs = mth::java_max_f32(doffs, new_doffs);
                    }
                }
            }
        }
        cache.height_keys[h_slot] = (key, section_x, section_z, true);
        cache.height_vals[h_slot] = doffs;
        doffs
    })
}

fn ty_name(s: &str) -> &str {
    s.strip_prefix("minecraft:").unwrap_or(s)
}

fn canon(s: &str) -> String {
    if s.contains(':') {
        s.to_string()
    } else {
        format!("minecraft:{s}")
    }
}

/// Structural hash-consing key for pure, cache-free AST nodes so identical
/// inline sub-expressions share one DAG node (never merging `Cache` or `Interpolated`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PureNodeKey {
    Constant(u32),
    Unary(UnaryKind, u32),
    Binary(BinaryKind, u32, u32),
    BinaryConst(BinaryKind, u32, u32, bool),
    Clamp { input: u32, min: u32, max: u32 },
    Round { kind: RoundKind, input: u32, multiple: u32 },
    Pow { base: u32, exponent: u32 },
    Lerp { alpha: u32, first: u32, second: u32 },
    Gradient {
        axis: Axis,
        tiling: TilingMode,
        from_coordinate: i32,
        to_coordinate: i32,
        from_value: u32,
        to_value: u32,
    },
    Slice { axis: Axis, coordinate: i32, input: u32 },
    Noise {
        noise: u32,
        xz_scale: u64,
        y_scale: u64,
        shift_x: Option<u32>,
        shift_z: Option<u32>,
    },
    Shift { kind: ShiftKind, noise: u32 },
    BlendAlpha,
    BlendOffset,
    Beardifier,
    BlendDensity(u32),
    RangeChoice {
        input: u32,
        min_inclusive: u32,
        max_exclusive: u32,
        when_in_range: u32,
        when_out_of_range: u32,
    },
    DistanceToPoint { x: i32, y: i32, z: i32, metric: DistanceMetric },
}

fn pure_node_key(node: &Node) -> Option<PureNodeKey> {
    Some(match *node {
        Node::Constant(v) => PureNodeKey::Constant(v.to_bits()),
        Node::Unary(k, a) => PureNodeKey::Unary(k, a),
        Node::Binary(k, a, b) => PureNodeKey::Binary(k, a, b),
        Node::BinaryConst(k, o, c, l) => PureNodeKey::BinaryConst(k, o, c.to_bits(), l),
        Node::Clamp { input, min, max } => PureNodeKey::Clamp {
            input,
            min: min.to_bits(),
            max: max.to_bits(),
        },
        Node::Round { kind, input, multiple } => PureNodeKey::Round { kind, input, multiple },
        Node::Pow { base, exponent } => PureNodeKey::Pow { base, exponent },
        Node::Lerp { alpha, first, second } => PureNodeKey::Lerp { alpha, first, second },
        Node::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } => PureNodeKey::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value: from_value.to_bits(),
            to_value: to_value.to_bits(),
        },
        Node::Slice { axis, coordinate, input } => PureNodeKey::Slice { axis, coordinate, input },
        Node::Noise { noise, xz_scale, y_scale, shift_x, shift_z } => PureNodeKey::Noise {
            noise,
            xz_scale: xz_scale.to_bits(),
            y_scale: y_scale.to_bits(),
            shift_x,
            shift_z,
        },
        Node::Shift { kind, noise } => PureNodeKey::Shift { kind, noise },
        Node::BlendAlpha => PureNodeKey::BlendAlpha,
        Node::BlendOffset => PureNodeKey::BlendOffset,
        Node::Beardifier => PureNodeKey::Beardifier,
        Node::BlendDensity(inner) => PureNodeKey::BlendDensity(inner),
        Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => PureNodeKey::RangeChoice {
            input,
            min_inclusive: min_inclusive.to_bits(),
            max_exclusive: max_exclusive.to_bits(),
            when_in_range,
            when_out_of_range,
        },
        Node::DistanceToPoint { x, y, z, metric } => PureNodeKey::DistanceToPoint { x, y, z, metric },
        Node::Cache(_)
        | Node::Interpolated { .. }
        | Node::IntervalSelect { .. }
        | Node::Spline(_)
        | Node::FindTopSurface { .. }
        | Node::OldBlendedNoise(_)
        | Node::EndIsland(_) => return None,
    })
}

fn spline_y_inv(spline: &FlatSpline, y_inv: &[bool]) -> bool {
    spline.headers.iter().all(|h| y_inv[h.coordinate as usize])
}

/// Compiles one density document into a [`DensityFunction`].
pub struct Compiler<'a> {
    pub density_json: &'a FxHashMap<String, Value>,
    pub noise_params: &'a FxHashMap<String, NoiseParameters>,
    pub seed: i64,
    pub use_legacy: bool,
    pub positional: mc_random::PositionalRandomFactory,
    nodes: Vec<Node>,
    cse: FxHashMap<PureNodeKey, u32>,
    named: FxHashMap<String, u32>,
    noise_by_id: FxHashMap<String, u32>,
    noises: Vec<NoiseStack>,
    blended: Vec<(BlendedNoise, FbmSet)>,
    islands: Vec<SimplexNoise>,
}

impl<'a> Compiler<'a> {
    pub fn new(
        density_json: &'a FxHashMap<String, Value>,
        noise_params: &'a FxHashMap<String, NoiseParameters>,
        seed: i64,
        use_legacy: bool,
        positional: mc_random::PositionalRandomFactory,
    ) -> Self {
        Self {
            density_json,
            noise_params,
            seed,
            use_legacy,
            positional,
            nodes: Vec::new(),
            cse: FxHashMap::default(),
            named: FxHashMap::default(),
            noise_by_id: FxHashMap::default(),
            noises: Vec::new(),
            blended: Vec::new(),
            islands: Vec::new(),
        }
    }

    fn push(&mut self, n: Node) -> u32 {
        if let Some(key) = pure_node_key(&n) {
            if let Some(&existing) = self.cse.get(&key) {
                return existing;
            }
            let i = self.nodes.len() as u32;
            self.nodes.push(n);
            self.cse.insert(key, i);
            return i;
        }
        let i = self.nodes.len() as u32;
        self.nodes.push(n);
        i
    }

    #[inline]
    fn const_val(&self, idx: u32) -> Option<f32> {
        match self.nodes[idx as usize] {
            Node::Constant(v) => Some(v),
            _ => None,
        }
    }

    pub fn finish(self, root: u32) -> DensityFunction {
        let n = self.nodes.len();
        let mut min_v = vec![0.0f32; n];
        let mut max_v = vec![0.0f32; n];
        let mut y_inv = vec![false; n];
        for i in 0..n {
            let (lo, hi) = node_bounds(
                &self.nodes[i],
                &min_v,
                &max_v,
                &self.noises,
                &self.blended,
            );
            min_v[i] = lo;
            max_v[i] = hi;
            y_inv[i] = match &self.nodes[i] {
                Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset | Node::EndIsland(_) => true,
                Node::Gradient { axis, .. } => !matches!(axis, Axis::Y),
                Node::Slice { axis: Axis::Y, .. } => true,
                Node::Slice { input, .. }
                | Node::Cache(input)
                | Node::Unary(_, input)
                | Node::BinaryConst(_, input, _, _)
                | Node::Clamp { input, .. } => y_inv[*input as usize],
                Node::Binary(_, a, b)
                | Node::Pow { base: a, exponent: b }
                | Node::Round { input: a, multiple: b, .. } => {
                    y_inv[*a as usize] && y_inv[*b as usize]
                }
                Node::Lerp { alpha, first, second } => {
                    y_inv[*alpha as usize] && y_inv[*first as usize] && y_inv[*second as usize]
                }
                Node::Noise { y_scale, shift_x, shift_z, .. } => {
                    *y_scale == 0.0
                        && shift_x.is_none_or(|s| y_inv[s as usize])
                        && shift_z.is_none_or(|s| y_inv[s as usize])
                }
                Node::Shift { kind, .. } => !matches!(kind, ShiftKind::Shift),
                Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                    y_inv[*input as usize]
                        && y_inv[*when_in_range as usize]
                        && y_inv[*when_out_of_range as usize]
                }
                Node::IntervalSelect { input, functions, .. } => {
                    y_inv[*input as usize] && functions.iter().all(|&f| y_inv[f as usize])
                }
                Node::Spline(spline) => spline_y_inv(spline, &y_inv),
                _ => false,
            };
        }
        DensityFunction {
            nodes: self.nodes.into(),
            root,
            noises: self.noises.into(),
            blended: self.blended.into(),
            islands: self.islands.into(),
            min_v: min_v.into(),
            max_v: max_v.into(),
            y_inv: y_inv.into(),
            beardifier: None,
            #[cfg(feature = "vanilla-aot")]
            aot_ore_vein: None,
        }
    }

    /// `DensityFunctions.DIRECT_CODEC` is `either(NOISE_VALUE_CODEC, full)`, so
    /// a bare number is a `constant` (`DensityFunctions`).
    pub fn compile_value(&mut self, v: &Value) -> u32 {
        if let Some(n) = v.as_f64() {
            return self.push(Node::Constant(n as f32));
        }
        if let Some(s) = v.as_str() {
            return self.compile_named(&canon(s));
        }
        let obj = v
            .as_object()
            .unwrap_or_else(|| panic!("bad density json: {v}"));
        if let Some(t) = obj.get("type").and_then(|t| t.as_str()) {
            return self.compile_typed(ty_name(t), v);
        }
        panic!("density object missing type: {v}");
    }

    pub fn compile_named(&mut self, name: &str) -> u32 {
        if let Some(&idx) = self.named.get(name) {
            return idx;
        }
        let json = self
            .density_json
            .get(name)
            .unwrap_or_else(|| panic!("unknown density function {name}"))
            .clone();
        let idx = self.compile_value(&json);
        self.named.insert(name.to_string(), idx);
        idx
    }

    fn compile_typed(&mut self, ty: &str, v: &Value) -> u32 {
        match ty {
            "constant" => self.push(Node::Constant(v["value"].as_f64().unwrap() as f32)),
            "abs" => self.unary(UnaryKind::Abs, v),
            "square" => self.unary(UnaryKind::Square, v),
            "cube" => self.unary(UnaryKind::Cube, v),
            "sqrt" => self.unary(UnaryKind::Sqrt, v),
            "half_negative" => self.unary(UnaryKind::HalfNegative, v),
            "quarter_negative" => self.unary(UnaryKind::QuarterNegative, v),
            "reciprocal" => self.unary(UnaryKind::Reciprocal, v),
            "negate" => self.unary(UnaryKind::Negate, v),
            "squeeze" => self.unary(UnaryKind::Squeeze, v),
            "log" => self.unary(UnaryKind::Log, v),
            "sign" => self.unary(UnaryKind::Sign, v),
            "add" => self.binary(BinaryKind::Add, v),
            "sub" => self.binary(BinaryKind::Sub, v),
            "mul" => self.binary(BinaryKind::Mul, v),
            "div" => self.binary(BinaryKind::Div, v),
            "min" => self.binary(BinaryKind::Min, v),
            "max" => self.binary(BinaryKind::Max, v),
            "clamp" => {
                let input = self.compile_value(&v["input"]);
                let min = v["min"].as_f64().unwrap() as f32;
                let max = v["max"].as_f64().unwrap() as f32;
                if let Some(val) = self.const_val(input) {
                    return self.push(Node::Constant(mth::clamp_f32(val, min, max)));
                }
                self.push(Node::Clamp { input, min, max })
            }
            "floor" => self.round(RoundKind::Floor, v),
            "round" => self.round(RoundKind::Round, v),
            "ceil" => self.round(RoundKind::Ceil, v),
            "truncate" => self.round(RoundKind::Truncate, v),
            "pow" => {
                let base = self.compile_value(&v["base"]);
                let exponent = self.compile_value(&v["exponent"]);
                self.push(Node::Pow { base, exponent })
            }
            "lerp" => {
                let alpha = self.compile_value(&v["alpha"]);
                let first = self.compile_value(&v["first"]);
                let second = self.compile_value(&v["second"]);
                if let Some(a) = self.const_val(alpha) {
                    if a == 0.0 {
                        return first;
                    }
                    if a == 1.0 {
                        return second;
                    }
                    if let (Some(f), Some(s)) = (self.const_val(first), self.const_val(second)) {
                        return self.push(Node::Constant(mth::lerp_f32(a, f, s)));
                    }
                }
                self.push(Node::Lerp {
                    alpha,
                    first,
                    second,
                })
            }
            "gradient" => self.push(Node::Gradient {
                axis: Axis::from_name(v["axis"].as_str().unwrap()),
                tiling: match v.get("tiling").and_then(|t| t.as_str()) {
                    None | Some("clamp_to_edge") => TilingMode::ClampToEdge,
                    Some("repeat") => TilingMode::Repeat,
                    Some("mirrored_repeat") => TilingMode::MirroredRepeat,
                    Some(other) => panic!("unknown tiling mode {other}"),
                },
                from_coordinate: v["from_coordinate"].as_i64().unwrap() as i32,
                to_coordinate: v["to_coordinate"].as_i64().unwrap() as i32,
                from_value: v["from_value"].as_f64().unwrap() as f32,
                to_value: v["to_value"].as_f64().unwrap() as f32,
            }),
            "slice" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Slice {
                    axis: Axis::from_name(v["axis"].as_str().unwrap()),
                    coordinate: v["coordinate"].as_i64().unwrap() as i32,
                    input,
                })
            }
            "interpolated" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: v["cell_size_xz"].as_i64().unwrap() as i32,
                    cell_size_y: v["cell_size_y"].as_i64().unwrap() as i32,
                })
            }
            "upscale" => {
                let input = self.compile_value(&v["input"]);
                let cx = v["x"]["cell_size"].as_i64().unwrap() as i32;
                let cy = v["y"]["cell_size"].as_i64().unwrap() as i32;
                let cz = v["z"]["cell_size"].as_i64().unwrap() as i32;
                assert_eq!(cx, cz, "asymmetric upscale x/z cell_size unsupported yet");
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: cx,
                    cell_size_y: cy,
                })
            }
            "cache" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Cache(input))
            }
            "blend_alpha" => self.push(Node::BlendAlpha),
            "blend_offset" => self.push(Node::BlendOffset),
            "blend_density" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::BlendDensity(input))
            }
            "beardifier" => self.push(Node::Beardifier),
            "noise" => {
                let noise = self.instantiate_noise(&v["noise"]);
                let xz_scale = v["xz_scale"].as_f64().unwrap();
                let y_scale = v["y_scale"].as_f64().unwrap();
                let shift_x = self.optional_shift(v.get("shift_x"));
                let shift_z = self.optional_shift(v.get("shift_z"));
                self.push(Node::Noise {
                    noise,
                    xz_scale,
                    y_scale,
                    shift_x,
                    shift_z,
                })
            }
            "shift" => {
                let noise = self.instantiate_noise(&v["noise"]);
                self.push(Node::Shift {
                    kind: ShiftKind::Shift,
                    noise,
                })
            }
            "shift_a" => {
                let noise = self.instantiate_noise(&v["noise"]);
                self.push(Node::Shift {
                    kind: ShiftKind::ShiftA,
                    noise,
                })
            }
            "shift_b" => {
                let noise = self.instantiate_noise(&v["noise"]);
                self.push(Node::Shift {
                    kind: ShiftKind::ShiftB,
                    noise,
                })
            }
            "interval_select" => {
                let input = self.compile_value(&v["input"]);
                let thresholds = v["thresholds"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t.as_f64().unwrap() as f32)
                    .collect();
                let functions = v["functions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| self.compile_value(f))
                    .collect();
                self.push(Node::IntervalSelect {
                    input,
                    thresholds,
                    functions,
                })
            }
            "range_choice" => {
                let input = self.compile_value(&v["input"]);
                let when_in_range = self.compile_value(&v["when_in_range"]);
                let when_out_of_range = self.compile_value(&v["when_out_of_range"]);
                let min_inclusive = v["min_inclusive"].as_f64().unwrap() as f32;
                let max_exclusive = v["max_exclusive"].as_f64().unwrap() as f32;
                if let Some(val) = self.const_val(input) {
                    return if val >= min_inclusive && val < max_exclusive {
                        when_in_range
                    } else {
                        when_out_of_range
                    };
                }
                self.push(Node::RangeChoice {
                    input,
                    min_inclusive,
                    max_exclusive,
                    when_in_range,
                    when_out_of_range,
                })
            }
            "spline" => {
                let spline = self.compile_flat_spline(&v["spline"]);
                self.push(Node::Spline(spline))
            }
            "old_blended_noise" => {
                let blended = BlendedNoise::from_json(v);
                // `CompileContext.createRandom(NOISE_SEED)`
                // (`BlendedNoise`, `RandomState`):
                //   `useLegacyRandom && seed.equals(BlendedNoise.NOISE_SEED)
                //      ? new LegacyRandomSource(seed + 0)
                //      : this.random.fromHashOf(seed)`
                // `NOISE_SEED` is `Identifier.withDefaultNamespace("terrain")`
                // (`BlendedNoise`), so only the *legacy* source takes
                // the seed-offset path and only for that exact id.
                let mut terrain = if self.use_legacy {
                    RandomSource::create(self.seed)
                } else {
                    self.positional.from_hash_of_id("minecraft:terrain")
                };
                let fbm = blended.create_fbm_set(&mut terrain);
                let i = self.blended.len() as u32;
                self.blended.push((blended, fbm));
                self.push(Node::OldBlendedNoise(i))
            }
            "end_outer_islands" => {
                // `CompileContext.createEndIslandRandom` + `EndIslandFunction
                // .compileSampler` (`RandomState`,
                // `EndIslandFunction`).
                let mut island_random = mc_random::LegacyRandomSource::new(self.seed);
                island_random.consume_count(17292);
                let island = SimplexNoise::with_offset(&mut RandomSource::Legacy(island_random), true);
                let i = self.islands.len() as u32;
                self.islands.push(island);
                self.push(Node::EndIsland(i))
            }
            "find_top_surface" => {
                let density = self.compile_value(&v["density"]);
                let upper_bound = self.compile_value(&v["upper_bound"]);
                self.push(Node::FindTopSurface {
                    density,
                    upper_bound,
                    lower_bound: v["lower_bound"].as_i64().unwrap() as i32,
                    cell_height: v["cell_height"].as_i64().unwrap() as i32,
                })
            }
            "distance_to_point" => {
                let point = &v["point"];
                self.push(Node::DistanceToPoint {
                    x: point[0].as_i64().unwrap() as i32,
                    y: point[1].as_i64().unwrap() as i32,
                    z: point[2].as_i64().unwrap() as i32,
                    metric: DistanceMetric::from_name(v["metric"].as_str().unwrap()),
                })
            }
            other => panic!("unknown density type {other}"),
        }
    }

    /// `NoiseFunction.CODEC`'s optional `shift_x`/`shift_z`
    /// (`NoiseFunction`); a `zero` reference compiles away
    /// (`NoiseFunction`).
    fn optional_shift(&mut self, v: Option<&Value>) -> Option<u32> {
        let v = v?;
        if is_zero_reference(v) {
            return None;
        }
        let idx = self.compile_value(v);
        match self.nodes[idx as usize] {
            Node::Constant(c) if c == 0.0 => None,
            _ => Some(idx),
        }
    }

    fn unary(&mut self, kind: UnaryKind, v: &Value) -> u32 {
        let input = self.compile_value(&v["input"]);
        if let Some(val) = self.const_val(input) {
            return self.push(Node::Constant(kind.apply(val)));
        }
        self.push(Node::Unary(kind, input))
    }

    /// `BinaryFunction.compileSampler`'s constant folds
    /// (`BinaryFunction`), plus bit-exact constant folding for named/folded constants.
    fn binary(&mut self, kind: BinaryKind, v: &Value) -> u32 {
        let left_v = &v["left"];
        let right_v = &v["right"];
        let left_const = left_v.as_f64();
        let right_const = right_v.as_f64();
        match (left_const, right_const) {
            (Some(c), _) => {
                let c = c as f32;
                let other = self.compile_value(right_v);
                if let Some(r) = self.const_val(other) {
                    return self.push(Node::Constant(binary(kind, c, || r)));
                }
                self.push(Node::BinaryConst(kind, other, c, true))
            }
            (None, Some(c)) => {
                let c = c as f32;
                let other = self.compile_value(left_v);
                // A constant divisor folds to a multiply by the reciprocal
                // (`BinaryFunction`).
                if kind == BinaryKind::Div {
                    let recip = 1.0 / c;
                    if let Some(l) = self.const_val(other) {
                        return self.push(Node::Constant(binary(BinaryKind::Mul, l, || recip)));
                    }
                    return self.push(Node::BinaryConst(BinaryKind::Mul, other, recip, false));
                }
                if let Some(l) = self.const_val(other) {
                    return self.push(Node::Constant(binary(kind, l, || c)));
                }
                self.push(Node::BinaryConst(kind, other, c, false))
            }
            (None, None) => {
                let a = self.compile_value(left_v);
                let b = self.compile_value(right_v);
                match (self.const_val(a), self.const_val(b)) {
                    (Some(av), Some(bv)) => self.push(Node::Constant(binary(kind, av, || bv))),
                    (Some(av), None)
                        if matches!(
                            kind,
                            BinaryKind::Add | BinaryKind::Sub | BinaryKind::Mul | BinaryKind::Div
                        ) =>
                    {
                        self.push(Node::BinaryConst(kind, b, av, true))
                    }
                    (None, Some(bv))
                        if matches!(
                            kind,
                            BinaryKind::Add | BinaryKind::Sub | BinaryKind::Mul | BinaryKind::Div
                        ) =>
                    {
                        self.push(Node::BinaryConst(kind, a, bv, false))
                    }
                    _ => self.push(Node::Binary(kind, a, b)),
                }
            }
        }
    }

    fn round(&mut self, kind: RoundKind, v: &Value) -> u32 {
        let input = self.compile_value(&v["input"]);
        let multiple = self.compile_value(&v["multiple"]);
        self.push(Node::Round {
            kind,
            input,
            multiple,
        })
    }

    fn compile_flat_spline(&mut self, v: &Value) -> FlatSpline {
        let mut headers = Vec::new();
        let mut locations = Vec::new();
        let mut derivatives = Vec::new();
        let mut values = Vec::new();
        self.compile_flat_spline_into(v, &mut headers, &mut locations, &mut derivatives, &mut values);
        FlatSpline {
            headers: headers.into_boxed_slice(),
            locations: locations.into_boxed_slice(),
            derivatives: derivatives.into_boxed_slice(),
            values: values.into_boxed_slice(),
        }
    }

    fn compile_flat_spline_into(
        &mut self,
        v: &Value,
        headers: &mut Vec<FlatSplineHeader>,
        locations: &mut Vec<f32>,
        derivatives: &mut Vec<f32>,
        values: &mut Vec<FlatSplineVal>,
    ) -> u32 {
        let coord = self.compile_value(&v["coordinate"]);
        let points = v["points"].as_array().unwrap();
        let hdr_idx = headers.len() as u32;
        let off = locations.len() as u32;
        let len = points.len();
        headers.push(FlatSplineHeader {
            coordinate: coord,
            offset: off,
            len: len as u16,
        });
        locations.reserve(len);
        derivatives.reserve(len);
        values.reserve(len);
        // Reserve contiguous slots for this spline's points BEFORE recursing into sub-splines
        // so `[off..off + len]` stays contiguous for binary search.
        let base_idx = values.len();
        for p in points {
            locations.push(p["location"].as_f64().unwrap() as f32);
            derivatives.push(p["derivative"].as_f64().unwrap() as f32);
            values.push(FlatSplineVal::Constant(0.0));
        }
        for (k, p) in points.iter().enumerate() {
            let value = &p["value"];
            if value.is_object() && value.get("coordinate").is_some() {
                let sub = self.compile_flat_spline_into(value, headers, locations, derivatives, values);
                values[base_idx + k] = FlatSplineVal::SubSpline(sub);
            } else {
                values[base_idx + k] = FlatSplineVal::Constant(value.as_f64().unwrap() as f32);
            }
        }
        hdr_idx
    }

    /// `DensityFunction.CompileContext.createNoiseSampler`
    /// (`RandomState`): the two legacy nether channels use
    /// `createForLegacyNetherBiome`, everything else the shared `Noise`.
    fn instantiate_noise(&mut self, v: &Value) -> u32 {
        let id = if let Some(s) = v.as_str() {
            canon(s)
        } else {
            panic!("inline noise parameters are not used in vanilla worldgen json: {v}")
        };
        if let Some(&idx) = self.noise_by_id.get(&id) {
            return idx;
        }
        let params = self
            .noise_params
            .get(&id)
            .unwrap_or_else(|| panic!("unknown noise {id}"))
            .clone();
        let normal = NormalNoise::new(params);
        let noise = if id == "minecraft:nether/temperature" {
            normal.create_for_legacy_nether_biome(&mut RandomSource::create(self.seed))
        } else if id == "minecraft:nether/vegetation" {
            normal.create_for_legacy_nether_biome(&mut RandomSource::create(
                self.seed.wrapping_add(1),
            ))
        } else {
            normal.create(&mut self.positional.from_hash_of_id(&id))
        };
        let idx = self.noises.len() as u32;
        self.noises.push(noise);
        self.noise_by_id.insert(id, idx);
        idx
    }
}

/// A JSON value that is the `minecraft:zero` density function reference or the
/// literal `0`.
fn is_zero_reference(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.strip_prefix("minecraft:").unwrap_or(s) == "zero",
        _ => false,
    }
}

fn node_bounds(
    n: &Node,
    min_v: &[f32],
    max_v: &[f32],
    noises: &[NoiseStack],
    blended: &[(BlendedNoise, FbmSet)],
) -> (f32, f32) {
    let inf = f32::INFINITY;
    match n {
        Node::Constant(v) => (*v, *v),
        Node::Unary(kind, input) => {
            unary_bounds(*kind, min_v[*input as usize], max_v[*input as usize])
        }
        Node::Binary(kind, a, b) => binary_bounds(
            *kind,
            min_v[*a as usize],
            max_v[*a as usize],
            min_v[*b as usize],
            max_v[*b as usize],
        ),
        Node::BinaryConst(kind, other, c, value_is_left) => {
            if *value_is_left {
                binary_bounds(*kind, *c, *c, min_v[*other as usize], max_v[*other as usize])
            } else {
                binary_bounds(*kind, min_v[*other as usize], max_v[*other as usize], *c, *c)
            }
        }
        Node::Clamp { input, min, max } => (
            min_v[*input as usize].max(*min).min(*max),
            max_v[*input as usize].max(*min).min(*max),
        ),
        // `RoundFunction.range` (`RoundFunction`) —
        // `mul(mapMonotonic(div(input, multiple)), multiple)`.
        Node::Round {
            input, multiple, ..
        } => mul_bounds(
            min_v[*input as usize],
            max_v[*input as usize],
            min_v[*multiple as usize].min(1.0),
            max_v[*multiple as usize].max(1.0),
        ),
        Node::Pow { base, exponent } => {
            let lo = min_v[*base as usize].powf(max_v[*exponent as usize]);
            let hi = max_v[*base as usize].powf(max_v[*exponent as usize]);
            (lo.min(hi), lo.max(hi))
        }
        // `Interval.lerp` (`Interval`): the hull of the two branches.
        Node::Lerp { first, second, .. } => (
            min_v[*first as usize].min(min_v[*second as usize]),
            max_v[*first as usize].max(max_v[*second as usize]),
        ),
        // `Interval.encapsulating(fromValue, toValue)`
        // (`GradientFunction`).
        Node::Gradient {
            from_value,
            to_value,
            ..
        } => (from_value.min(*to_value), from_value.max(*to_value)),
        Node::Slice { input, .. } => (min_v[*input as usize], max_v[*input as usize]),
        Node::Noise { noise, .. } => {
            let m = noises[*noise as usize].range_max();
            (-m, m)
        }
        // `Interval.mul(noise.range, 4)` (`ShiftNoiseFunction`).
        Node::Shift { noise, .. } => {
            let m = noises[*noise as usize].range_max() * 4.0;
            (-m, m)
        }
        // `Interval.of(0.0F, 1.0F)` (`SimpleDensityFunction`).
        Node::BlendAlpha => (0.0, 1.0),
        // `Interval.INFINITE` (`SimpleDensityFunction`).
        Node::BlendOffset => (-inf, inf),
        // `Beardifier.RANGE` (`SimpleDensityFunction`).
        Node::Beardifier => (-inf, inf),
        Node::BlendDensity(input) => (min_v[*input as usize], max_v[*input as usize]),
        Node::RangeChoice {
            when_in_range,
            when_out_of_range,
            ..
        } => (
            min_v[*when_in_range as usize].min(min_v[*when_out_of_range as usize]),
            max_v[*when_in_range as usize].max(max_v[*when_out_of_range as usize]),
        ),
        Node::IntervalSelect { functions, .. } => (
            functions.iter().map(|f| min_v[*f as usize]).fold(inf, f32::min),
            functions
                .iter()
                .map(|f| max_v[*f as usize])
                .fold(f32::NEG_INFINITY, f32::max),
        ),
        Node::Spline(s) => s.bounds(),
        Node::Cache(input) | Node::Interpolated { input, .. } => {
            (min_v[*input as usize], max_v[*input as usize])
        }
        Node::FindTopSurface { lower_bound, .. } => (*lower_bound as f32, inf),
        Node::OldBlendedNoise(i) => {
            let m = blended[*i as usize].0.range_max();
            (-m, m)
        }
        // `Interval.of(-0.84375F, 0.5625F)` (`EndIslandFunction`).
        Node::EndIsland(_) => (-0.84375, 0.5625),
        // `Interval.of(0.0F, 1.0F / 0.0F)`
        // (`DistanceToPointFunction`).
        Node::DistanceToPoint { .. } => (0.0, inf),
    }
}

fn unary_bounds(kind: UnaryKind, lo: f32, hi: f32) -> (f32, f32) {
    let inf = f32::INFINITY;
    match kind {
        UnaryKind::Abs => {
            let a = lo.abs();
            let b = hi.abs();
            if lo <= 0.0 && hi >= 0.0 {
                (0.0, a.max(b))
            } else {
                (a.min(b), a.max(b))
            }
        }
        UnaryKind::Square => {
            let a = lo * lo;
            let b = hi * hi;
            if lo <= 0.0 && hi >= 0.0 {
                (0.0, a.max(b))
            } else {
                (a.min(b), a.max(b))
            }
        }
        UnaryKind::Cube => (lo * lo * lo, hi * hi * hi),
        UnaryKind::Sqrt => {
            let a = lo.max(0.0).sqrt();
            let b = hi.max(0.0).sqrt();
            (a.min(b), a.max(b))
        }
        UnaryKind::HalfNegative => (lo.min(lo * 0.5), hi.max(hi * 0.5)),
        UnaryKind::QuarterNegative => (lo.min(lo * 0.25), hi.max(hi * 0.25)),
        UnaryKind::Reciprocal => (-inf, inf),
        UnaryKind::Negate => (-hi, -lo),
        UnaryKind::Squeeze => {
            let a = UnaryKind::Squeeze.apply(lo);
            let b = UnaryKind::Squeeze.apply(hi);
            (a.min(b), a.max(b))
        }
        UnaryKind::Log => (UnaryKind::Log.apply(lo), UnaryKind::Log.apply(hi)),
        UnaryKind::Sign => (-1.0, 1.0),
    }
}

fn binary_bounds(kind: BinaryKind, min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    match kind {
        BinaryKind::Add => (min1 + min2, max1 + max2),
        BinaryKind::Sub => (min1 - max2, max1 - min2),
        BinaryKind::Mul => mul_bounds(min1, max1, min2, max2),
        BinaryKind::Div => {
            if min2 > 0.0 || max2 < 0.0 {
                mul_bounds(min1, max1, 1.0 / max2, 1.0 / min2)
            } else {
                (f32::NEG_INFINITY, f32::INFINITY)
            }
        }
        BinaryKind::Min => (min1.min(min2), max1.min(max2)),
        BinaryKind::Max => (min1.max(min2), max1.max(max2)),
    }
}

fn mul_bounds(min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    // `Interval.mul`.
    let lo = (min1 * min2).min(min1 * max2).min(max1 * min2).min(max1 * max2);
    let hi = (min1 * min2).max(min1 * max2).max(max1 * min2).max(max1 * max2);
    (lo, hi)
}

/// The blender's per-block samples that a density tree reads at its blend nodes
/// (`Blender.OutputBuffer.getAlpha`/`getOffset`, `Blender.blendDensity`). Implemented by the chunk's blender.
/// A corner grid of one interpolated layer's input (see `DensityFunction::corner_grid`).
struct CornerGrid {
    grid: Vec<f32>,
    count_x: i32,
    count_y: i32,
    count_z: i32,
    min_cell: (i32, i32, i32),
    cell: (i32, i32),
}

pub trait BlendSamples {
    /// The alpha of the quart column at block `(x, z)` (`BlendAlpha`).
    fn alpha(&self, x: i32, z: i32) -> f32;
    /// The height offset of the quart column at block `(x, z)` (`BlendOffset`).
    fn offset(&self, x: i32, z: i32) -> f32;
    /// The blended density of block `(x, y, z)` from the tree's value there (`BlendDensity`).
    fn density(&self, x: i32, y: i32, z: i32, input: f32) -> f32;
}

/// Density types `compile_typed` compiles (bare names; the `minecraft:` prefix is optional).
const DENSITY_TYPES: &[&str] = &[
    "constant", "abs", "square", "cube", "sqrt", "half_negative", "quarter_negative", "reciprocal",
    "negate", "squeeze", "log", "sign", "add", "sub", "mul", "div", "min", "max", "clamp", "floor",
    "round", "ceil", "truncate", "pow", "lerp", "gradient", "slice", "interpolated", "upscale", "cache",
    "blend_alpha", "blend_offset", "blend_density", "beardifier", "noise", "shift", "shift_a",
    "shift_b", "interval_select", "range_choice", "spline", "old_blended_noise", "end_outer_islands",
    "find_top_surface", "distance_to_point",
];

/// One field a density node's codec reads, mirroring the `unwrap()`s in
/// `Compiler::compile_typed`.
#[derive(Clone, Copy)]
enum NodeField {
    /// A `Codec.FLOAT`/`Codec.DOUBLE` scalar.
    Number(&'static str),
    /// A `Codec.INT` scalar.
    Integer(&'static str),
    /// A nested `DensityFunction` document (the walker recurses into it).
    Child(&'static str),
    /// `Direction.Axis` (`"x"`, `"y"`, `"z"`).
    Axis(&'static str),
    /// `DistanceMetric` (`euclidean`, `euclidean_squared`, `manhattan`, `chebyshev`).
    Metric(&'static str),
    /// `Vec3i.CODEC`: exactly three integers.
    Vec3(&'static str),
    /// `Codec.FLOAT.listOf()`.
    Numbers(&'static str),
    /// `DensityFunction.CODEC.listOf()`.
    Children(&'static str),
    /// `CubicSpline.CODEC` (`coordinate` + `points`).
    Spline(&'static str),
}

/// The fields each density-function node reads, mirroring
/// `Compiler::compile_typed`. A pack document that omits or mistypes one of
/// them would panic a chunkgen worker (`xz_scale`, `point[0]`, …), so it is a
/// load error naming the field instead (`RegistryDataLoader`).
fn node_fields(bare: &str) -> &'static [NodeField] {
    const UNARY: &[NodeField] = &[NodeField::Child("input")];
    const BINARY: &[NodeField] = &[NodeField::Child("left"), NodeField::Child("right")];
    const ROUND: &[NodeField] = &[NodeField::Child("input"), NodeField::Child("multiple")];
    match bare {
        "constant" => &[NodeField::Number("value")],
        "abs" | "square" | "cube" | "sqrt" | "half_negative" | "quarter_negative" | "reciprocal"
        | "negate" | "squeeze" | "log" | "sign" | "cache" | "blend_density" => UNARY,
        "add" | "sub" | "mul" | "div" | "min" | "max" => BINARY,
        "clamp" => &[
            NodeField::Child("input"),
            NodeField::Number("min"),
            NodeField::Number("max"),
        ],
        "floor" | "round" | "ceil" | "truncate" => ROUND,
        "pow" => &[NodeField::Child("base"), NodeField::Child("exponent")],
        "lerp" => &[
            NodeField::Child("alpha"),
            NodeField::Child("first"),
            NodeField::Child("second"),
        ],
        "gradient" => &[
            NodeField::Axis("axis"),
            NodeField::Integer("from_coordinate"),
            NodeField::Integer("to_coordinate"),
            NodeField::Number("from_value"),
            NodeField::Number("to_value"),
        ],
        "slice" => &[
            NodeField::Child("input"),
            NodeField::Axis("axis"),
            NodeField::Integer("coordinate"),
        ],
        "interpolated" => &[
            NodeField::Child("input"),
            NodeField::Integer("cell_size_xz"),
            NodeField::Integer("cell_size_y"),
        ],
        "upscale" => &[NodeField::Child("input")],
        "noise" => &[NodeField::Number("xz_scale"), NodeField::Number("y_scale")],
        // `noise` is checked by the registry walk (`noise_known`).
        "shift" | "shift_a" | "shift_b" | "blend_alpha" | "blend_offset" | "beardifier"
        | "old_blended_noise" | "end_outer_islands" => &[],
        "interval_select" => &[
            NodeField::Child("input"),
            NodeField::Numbers("thresholds"),
            NodeField::Children("functions"),
        ],
        "range_choice" => &[
            NodeField::Child("input"),
            NodeField::Number("min_inclusive"),
            NodeField::Number("max_exclusive"),
            NodeField::Child("when_in_range"),
            NodeField::Child("when_out_of_range"),
        ],
        "spline" => &[NodeField::Spline("spline")],
        "find_top_surface" => &[
            NodeField::Child("density"),
            NodeField::Child("upper_bound"),
            NodeField::Integer("lower_bound"),
            NodeField::Integer("cell_height"),
        ],
        "distance_to_point" => &[NodeField::Vec3("point"), NodeField::Metric("metric")],
        _ => &[],
    }
}

fn density_field(path: &str, key: &str) -> String {
    if path.is_empty() {
        format!("/{key}")
    } else {
        format!("{path}.{key}")
    }
}

/// One node's own fields, as `Compiler::compile_typed` reads them.
fn validate_node_fields(v: &Value, bare: &str, path: &str) -> Result<(), String> {
    for need in node_fields(bare) {
        let (at, ok) = match need {
            NodeField::Number(key) => (density_field(path, key), v.get(*key).and_then(Value::as_f64).is_some()),
            NodeField::Integer(key) => (density_field(path, key), v.get(*key).and_then(Value::as_i64).is_some()),
            NodeField::Child(key) => (density_field(path, key), v.get(*key).is_some_and(|c| !c.is_null())),
            NodeField::Axis(key) => (
                density_field(path, key),
                matches!(v.get(*key).and_then(Value::as_str), Some("x" | "y" | "z")),
            ),
            NodeField::Metric(key) => (
                density_field(path, key),
                matches!(
                    v.get(*key).and_then(Value::as_str),
                    Some("euclidean" | "euclidean_squared" | "manhattan" | "chebyshev")
                ),
            ),
            NodeField::Vec3(key) => {
                let point = &v[*key];
                let ints = point.as_array().is_some_and(|a| {
                    a.len() == 3 && a.iter().all(|n| n.as_i64().is_some())
                });
                (density_field(path, key), ints)
            }
            NodeField::Numbers(key) => {
                let list = &v[*key];
                let nums = list
                    .as_array()
                    .is_some_and(|a| a.iter().all(|n| n.as_f64().is_some()));
                (density_field(path, key), nums)
            }
            NodeField::Children(key) => {
                let list = &v[*key];
                let docs = list
                    .as_array()
                    .is_some_and(|a| a.iter().all(|n| n.is_object()));
                (density_field(path, key), docs)
            }
            NodeField::Spline(key) => {
                validate_spline_node(&v[*key], &density_field(path, key))?;
                continue;
            }
        };
        if !ok {
            return Err(format!("density type {bare}: `{at}` is missing or has the wrong type"));
        }
    }
    Ok(())
}

/// `CubicSpline.CODEC` (`CubicSpline`): `coordinate` (a
/// `DensityFunction`) plus `points`, each `{location, derivative, value}` with
/// `value` either a number or a nested spline.
fn validate_spline_node(v: &Value, path: &str) -> Result<(), String> {
    let points = v
        .get("points")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{path}: a spline needs a `points` list"))?;
    for (i, point) in points.iter().enumerate() {
        let here = format!("{path}.points[{i}]");
        if point.get("location").and_then(Value::as_f64).is_none() {
            return Err(format!("{here}: `location` must be a number"));
        }
        if point.get("derivative").and_then(Value::as_f64).is_none() {
            return Err(format!("{here}: `derivative` must be a number"));
        }
        let value = &point["value"];
        if value.get("coordinate").is_some() {
            validate_spline_node(value, &format!("{here}.value"))?;
        } else if value.as_f64().is_none() {
            return Err(format!("{here}: `value` must be a number or a spline"));
        }
    }
    Ok(())
}

/// Checks a density document from pack input before it reaches the compiler: every `old_blended_noise` node
/// must carry the scales `BlendedNoise::try_from_json` reads, every density type must be one the compiler
/// knows, and every field the compiler `unwrap()`s must be present with its codec's type.
/// Returns the reason for the first bad node.
pub fn validate_density_document(v: &Value) -> Result<(), String> {
    validate_density_document_with(v, &|_| true)
}

/// [`validate_density_document`] plus the registry check the compiler would otherwise panic on: a noise node's
/// `noise` must name a `worldgen/noise` entry, for which `noise_known` answers true. Inline noise parameters are
/// refused: vanilla resolves a noise holder by its registry key and throws without one
/// (`RandomState`, `parameters.unwrapKey().orElseThrow()`), so a pack cannot use them either.
pub fn validate_density_document_with(v: &Value, noise_known: &dyn Fn(&str) -> bool) -> Result<(), String> {
    validate_density_at(v, noise_known, "")
}

fn validate_density_at(
    v: &Value,
    noise_known: &dyn Fn(&str) -> bool,
    path: &str,
) -> Result<(), String> {
    match v {
        Value::Object(map) => {
            if let Some(ty) = map.get("type").and_then(Value::as_str) {
                let bare = ty.strip_prefix("minecraft:").unwrap_or(ty);
                if !DENSITY_TYPES.contains(&bare) {
                    return Err(format!("unknown density type {ty}"));
                }
                if matches!(bare, "noise" | "shift" | "shift_a" | "shift_b") {
                    match map.get("noise") {
                        Some(Value::String(id)) if noise_known(&canon(id)) => {}
                        Some(Value::String(id)) => return Err(format!("unknown noise {id}")),
                        Some(_) => {
                            return Err(format!(
                                "density type {ty}: inline noise parameters are not supported, reference a noise by id"
                            ))
                        }
                        None => return Err(format!("density type {ty} has no noise")),
                    }
                }
                if bare == "old_blended_noise" {
                    crate::synth263::BlendedNoise::try_from_json(v)?;
                }
                validate_node_fields(v, bare, path)?;
            }
            for (key, child) in map {
                validate_density_at(child, noise_known, &density_field(path, key))?;
            }
            Ok(())
        }
        Value::Array(items) => items.iter().enumerate().try_for_each(|(i, child)| {
            validate_density_at(child, noise_known, &format!("{path}[{i}]"))
        }),
        _ => Ok(()),
    }
}
