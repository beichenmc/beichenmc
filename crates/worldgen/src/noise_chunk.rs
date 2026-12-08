//! `NoiseChunk` cell interpolation (`NoiseChunk`).

use rustc_hash::FxHashMap;

use mc_data::block::BlockState;

use crate::aquifer::{
    disabled_substance, Aquifer, AquiferNoise, AquiferSampler, FluidPicker, NoiseBasedAquifer,
    SampleVolume,
};
use crate::blender::{BlendOutput, Blender, CarvingFilter};
use crate::density::{BinaryKind, BlendSamples, DensityFunction, FunctionContext, Node, UnaryKind};
use crate::mth;
use crate::random_state::RandomState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WrapKind {
    Identity,
    Interpolator(u16),
    CacheOnce(u16),
    UniformY(u16),
}

struct WrappedFn {
    df: DensityFunction,
    wraps: Vec<WrapKind>,
    root: u32,
}

/// `InterpolatedFunction.fillCell`'s value at in-cell `(in_x, in_y, in_z)` of one cell with corners `noiseXYZ`
/// (InterpolatedFunction): the z lerps, then the x lerps, then the step along y accumulated from the cell's
/// bottom (`value = v_0_ + valueStep * 0; value += valueStep` per block). The accumulation is what vanilla rounds with.
#[cfg(test)]
#[inline]
fn fill_cell_value(ip: &NoiseInterpolator, in_x: i32, in_y: i32, in_z: i32, xz_inv: f32, y_inv: f32) -> f32 {
    let az = in_z as f32 * xz_inv;
    let v00 = mth::lerp_f32(az, ip.noise000, ip.noise001);
    let v01 = mth::lerp_f32(az, ip.noise010, ip.noise011);
    let v10 = mth::lerp_f32(az, ip.noise100, ip.noise101);
    let v11 = mth::lerp_f32(az, ip.noise110, ip.noise111);
    let ax = in_x as f32 * xz_inv;
    let v_0 = mth::lerp_f32(ax, v00, v10);
    let v_1 = mth::lerp_f32(ax, v01, v11);
    let step = (v_1 - v_0) * y_inv;
    let mut value = v_0 + step * 0.0;
    for _ in 0..in_y {
        value += step;
    }
    value
}

/// 4×8 specialization of [`fill_interpolated_cell`], vectorized across the 4 contiguous `z` lanes.
#[inline(always)]
fn fill_interpolated_cell_4x8(ip: &mut NoiseInterpolator) {
    let dst = &mut ip.cell_values[..128];
    const AZ: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
    let mut v00 = [0.0f32; 4];
    let mut v01 = [0.0f32; 4];
    let mut v10 = [0.0f32; 4];
    let mut v11 = [0.0f32; 4];
    let (d00, d01, d10, d11) = (
        ip.noise001 - ip.noise000,
        ip.noise011 - ip.noise010,
        ip.noise101 - ip.noise100,
        ip.noise111 - ip.noise110,
    );
    for z in 0..4 {
        let az = AZ[z];
        v00[z] = ip.noise000 + az * d00;
        v01[z] = ip.noise010 + az * d01;
        v10[z] = ip.noise100 + az * d10;
        v11[z] = ip.noise110 + az * d11;
    }
    for x in 0..4usize {
        let ax = AZ[x];
        let mut val = [0.0f32; 4];
        let mut step = [0.0f32; 4];
        for z in 0..4 {
            let v_0 = v00[z] + ax * (v10[z] - v00[z]);
            let v_1 = v01[z] + ax * (v11[z] - v01[z]);
            let s = (v_1 - v_0) * 0.125f32;
            step[z] = s;
            val[z] = v_0 + s * 0.0;
        }
        let col_base = x * 4;
        for y in 0..8usize {
            let row = (7 - y) * 16 + col_base;
            dst[row..row + 4].copy_from_slice(&val);
            for z in 0..4 {
                val[z] += step[z];
            }
        }
    }
}

fn fill_interpolated_cell(ip: &mut NoiseInterpolator, width: i32, height: i32) {
    if width == 4 && height == 8 {
        fill_interpolated_cell_4x8(ip);
        return;
    }
    let xz_inv = 1.0f32 / width as f32;
    let y_inv = 1.0f32 / height as f32;
    for z in 0..width {
        let az = z as f32 * xz_inv;
        let v00 = mth::lerp_f32(az, ip.noise000, ip.noise001);
        let v01 = mth::lerp_f32(az, ip.noise010, ip.noise011);
        let v10 = mth::lerp_f32(az, ip.noise100, ip.noise101);
        let v11 = mth::lerp_f32(az, ip.noise110, ip.noise111);
        for x in 0..width {
            let ax = x as f32 * xz_inv;
            let v_0 = mth::lerp_f32(ax, v00, v10);
            let v_1 = mth::lerp_f32(ax, v01, v11);
            let step = (v_1 - v_0) * y_inv;
            let mut value = v_0 + step * 0.0;
            for y in 0..height {
                ip.cell_values[(((height - 1 - y) * width + x) * width + z) as usize] = value;
                value += step;
            }
        }
    }
}

struct NoiseInterpolator {
    fn_i: usize,
    inner: u32,
    // Z-major, with cell_count_y + 1 samples per column.
    slice0: Vec<f32>,
    slice1: Vec<f32>,
    noise000: f32,
    noise001: f32,
    noise100: f32,
    noise101: f32,
    noise010: f32,
    noise011: f32,
    noise110: f32,
    noise111: f32,
    cell_values: Vec<f32>,
}

struct CacheOnce {
    #[allow(dead_code)]
    fn_i: usize,
    inner: u32,
    last_counter: i64,
    last_array_counter: i64,
    last_value: f32,
    last_array: Vec<f32>,
}

struct UniformY {
    last: Option<((i32, i32), f32)>,
}

struct CacheAllInCell {
    fn_i: usize,
    inner: u32,
    values: Vec<f32>,
    /// [`cell_fillable`]: the subtree may be evaluated node-major over the whole cell.
    fillable: bool,
}

/// The blend of a chunk whose blender is not empty (`NoiseChunk`): the blender and its
/// alpha/offset buffer over the chunk volume. `NoiseInterp.blend` is `None` for every other chunk, so the
/// unblended path only pays one branch.
struct BlendState {
    blender: Blender,
    output: BlendOutput,
}

/// Mutable interpolation / cache state (`NoiseChunk`).
struct NoiseInterp {
    /// `Blender.CONTEXT_KEY` with its `ALPHA_KEY`/`OFFSET_KEY` samplers; `None` = empty blender.
    blend: Option<Box<BlendState>>,
    interpolators: Vec<NoiseInterpolator>,
    cell_caches: Vec<CacheAllInCell>,
    cache_once: Vec<CacheOnce>,
    uniform_y: Vec<UniformY>,
    // One temporary column per live RHS in a nested array addition.
    add_scratch: Vec<Vec<f32>>,
    interpolating: bool,
    filling_cell: bool,
    cell_start_block_x: i32,
    cell_start_block_y: i32,
    cell_start_block_z: i32,
    in_cell_x: i32,
    in_cell_y: i32,
    in_cell_z: i32,
    /// Flat cell-buffer offset of the latest [`NoiseChunk::update_for_z`].
    cell_index: usize,
    interpolation_counter: i64,
    array_interpolation_counter: i64,
    array_index: i32,
    cell_width: i32,
    cell_height: i32,
    cell_count_xz: i32,
    cell_count_y: i32,
    cell_noise_min_y: i32,
    first_cell_x: i32,
    first_cell_z: i32,
    /// Chunk-local front of `prelim_cache`; hits here take no lock.
    prelim_local: FxHashMap<i64, i32>,
    /// The in-cell offsets of a cell's points in `select_cell_yz`'s order ([`cell_point_order`]).
    cell_points: std::borrow::Cow<'static, [[i32; 3]]>,
}

/// `NoiseChunk` (`NoiseChunk`).
pub struct NoiseChunk {
    interp: NoiseInterp,
    fns: Vec<WrappedFn>,
    /// Unwrapped `chunk_surface_level`: neither `prelim_eval` nor `chunk_surface_level`
    /// uses `NoiseInterp` wrappers, so keeping it unwrapped avoids registering a dead
    /// `NoiseInterpolator` that `fill_slice` would evaluate 1,225 times per chunk.
    prelim_df: DensityFunction,
    /// Optional vanilla 26.3 Overworld AOT noise table (active when unblended 4x8).
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<std::sync::Arc<crate::random_state::OverworldAotNoises>>,
    /// Optional vanilla 26.3 Nether AOT noise table (active when unblended 4x8).
    #[cfg(feature = "vanilla-aot")]
    aot_nether: Option<std::sync::Arc<crate::random_state::NetherAotNoises>>,
    aquifer: Aquifer,
    full_cache: usize,
    /// `NoiseGeneratorSettings.defaultBlock` (`iterateNoiseColumn`'s fallback
    /// when the aquifer has no substance).
    default_block: BlockState,
    /// `(fn index, root)` of the wrapped `final_density` field, for the
    /// direct volume scan (`NoiseBasedChunkGenerator.iterateNoiseColumn`).
    final_field: (usize, u32),
    /// Direct `(fn_i, noise_idx, xz_scale, y_scale)` bindings for pure unshifted
    /// `Node::Noise` aquifer channels `[Barrier, Floodedness, Spread, Lava]`.
    direct_aquifer_noises: [Option<(usize, u32, f64, f64)>; 4],
    prelim_cache: std::sync::Arc<parking_lot::Mutex<FxHashMap<i64, i32>>>,
    /// The chunk's block box (`NoiseChunk.volume()`).
    volume: SampleVolume,
    /// `MaterialRuleContext.preliminarySurfaceBuffer` (`MaterialRuleContext`):
    /// `chunk_surface_level` over `volume`'s columns, row-major `[z][x]`, filled on first use.
    surface_levels: Option<Vec<f32>>,
    /// The final density of the last [`NoiseChunk::get_interpolated_state`] call, before the aquifer.
    last_density: f32,
}

fn column_as_long(x: i32, z: i32) -> i64 {
    // ColumnPos.asLong (`ColumnPos`)
    (x as u32 as i64) | ((z as u32 as i64) << 32)
}

impl NoiseInterp {
    fn ctx(&self) -> FunctionContext {
        FunctionContext {
            x: self.cell_start_block_x + self.in_cell_x,
            y: self.cell_start_block_y + self.in_cell_y,
            z: self.cell_start_block_z + self.in_cell_z,
        }
    }
}

fn eval_wrapped(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    match wraps[idx as usize] {
        WrapKind::Identity => eval_unwrapped(parts, df, wraps, idx, ctx),
        WrapKind::Interpolator(i) => interp_compute(parts, i as usize),
        WrapKind::CacheOnce(i) => cache_once_compute(parts, df, wraps, i as usize, ctx),
        WrapKind::UniformY(i) => uniform_y_compute(parts, df, wraps, i as usize, idx, ctx),
    }
}

fn eval_unwrapped(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    if parts.blend.is_some() {
        if let Some(v) = blend_point(parts, df, wraps, idx, ctx) {
            return v;
        }
    }
    df.eval_node(idx, ctx, &mut |child, point| eval_wrapped(parts, df, wraps, child, point))
}

/// `SliceFunction.YSampler` plus `SamplerContext.sampleValueCached`
/// (`SliceFunction`,
/// `SamplerContext`):
/// remove the unused Y axis before caching the column's point value.
fn uniform_y_compute(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    slot: usize,
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    let key = (ctx.x, ctx.z);
    if let Some((last, value)) = parts.uniform_y[slot].last {
        if last == key && !value.is_nan() {
            return value;
        }
    }
    let ctx = FunctionContext::new(ctx.x, 0, ctx.z);
    // A sliced point is not the current entry of a previously filled Y
    // array. Give its remaining 3D cache descendants a fresh point counter
    // and suppress array-index reuse while evaluating the normalized point.
    parts.interpolation_counter += 1;
    let array_index = std::mem::replace(&mut parts.array_index, -1);
    let value = eval_unwrapped(parts, df, wraps, idx, ctx);
    parts.array_index = array_index;
    parts.uniform_y[slot].last = Some((key, value));
    value
}

/// The blend nodes at one point, for a chunk with a blender: `BlendAlpha`/`BlendOffset` read the buffer
/// at the block column, `BlendDensity` blends its input at the block (`BlendDensityFunction:
/// 40-60`). `None` for every other node, so the caller evaluates it as before.
fn blend_point(parts: &mut NoiseInterp, df: &DensityFunction, wraps: &[WrapKind], idx: u32, ctx: FunctionContext) -> Option<f32> {
    match df.node(idx) {
        Node::BlendAlpha => {
            let st = parts.blend.as_deref()?;
            Some(st.output.alpha(&st.blender, ctx.x, ctx.z))
        }
        Node::BlendOffset => {
            let st = parts.blend.as_deref()?;
            Some(st.output.offset(&st.blender, ctx.x, ctx.z))
        }
        Node::BlendDensity(inner) => {
            let inner = *inner;
            let input = eval_wrapped(parts, df, wraps, inner, ctx);
            let st = parts.blend.as_deref()?;
            Some(st.blender.blend_density(ctx.x, ctx.y, ctx.z, input))
        }
        _ => None,
    }
}

/// [`blend_point`] over one y-slice of `out` (the fill form of the blend nodes). Returns `false` when
/// `idx` is not a blend node.
fn blend_fill(parts: &mut NoiseInterp, df: &DensityFunction, wraps: &[WrapKind], idx: u32, out: &mut [f32]) -> bool {
    match df.node(idx) {
        Node::BlendAlpha | Node::BlendOffset => {
            for i in 0..out.len() {
                let ctx = slice_for_index(parts, i as i32);
                out[i] = blend_point(parts, df, wraps, idx, ctx).unwrap_or(0.0);
            }
            true
        }
        Node::BlendDensity(inner) => {
            let inner = *inner;
            fill_wrapped(parts, df, wraps, inner, out);
            for i in 0..out.len() {
                let ctx = slice_for_index(parts, i as i32);
                if let Some(st) = parts.blend.as_deref() {
                    out[i] = st.blender.blend_density(ctx.x, ctx.y, ctx.z, out[i]);
                }
            }
            true
        }
        _ => false,
    }
}

fn slice_for_index(parts: &mut NoiseInterp, cell_y_index: i32) -> FunctionContext {
    parts.cell_start_block_y = (cell_y_index + parts.cell_noise_min_y) * parts.cell_height;
    parts.interpolation_counter += 1;
    parts.in_cell_y = 0;
    parts.array_index = cell_y_index;
    parts.ctx()
}

fn fill_directly(parts: &mut NoiseInterp, df: &DensityFunction, wraps: &[WrapKind], idx: u32, out: &mut [f32]) {
    for y in 0..out.len() as i32 {
        let ctx = slice_for_index(parts, y);
        out[y as usize] = eval_wrapped(parts, df, wraps, idx, ctx);
    }
}

fn fill_wrapped(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    out: &mut [f32],
) {
    match wraps[idx as usize] {
        WrapKind::Identity => fill_identity(parts, df, wraps, idx, out),
        WrapKind::UniformY(i) => {
            let ctx = parts.ctx();
            let value = uniform_y_compute(parts, df, wraps, i as usize, idx, ctx);
            out.fill(value);
        }
        WrapKind::Interpolator(i) => {
            // NoiseInterpolator.fillArray: if fillingCell, fillAllDirectly (lerp3);
            // else wrapped().fillArray (`NoiseChunk`).
            if parts.filling_cell {
                fill_directly(parts, df, wraps, idx, out);
            } else {
                let inner = parts.interpolators[i as usize].inner;
                fill_wrapped(parts, df, wraps, inner, out);
            }
        }
        WrapKind::CacheOnce(i) => {
            let i = i as usize;
            let cache = &parts.cache_once[i];
            if cache.last_array_counter == parts.array_interpolation_counter
                && cache.last_array.len() == out.len()
            {
                out.copy_from_slice(&cache.last_array);
                return;
            }
            let inner = parts.cache_once[i].inner;
            fill_wrapped(parts, df, wraps, inner, out);
            let cache = &mut parts.cache_once[i];
            cache.last_array.clear();
            cache.last_array.extend_from_slice(out);
            cache.last_array_counter = parts.array_interpolation_counter;
        }
    }
}

fn fill_identity(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    out: &mut [f32],
) {
    if parts.blend.is_some() && blend_fill(parts, df, wraps, idx, out) {
        return;
    }
    match df.node(idx) {
        Node::Constant(v) => {
            out.fill(*v);
        }
        Node::BlendAlpha => out.fill(1.0),
        Node::BlendOffset => out.fill(0.0),
        Node::Beardifier => match df.beardifier() {
            None => out.fill(0.0),
            Some(b) => {
                for i in 0..out.len() {
                    let ctx = slice_for_index(parts, i as i32);
                    out[i] = b.compute(ctx.x, ctx.y, ctx.z) as f32;
                }
            }
        },
        Node::Binary(crate::density::BinaryKind::Add, a, b)
        | Node::Binary(crate::density::BinaryKind::Min, a, b)
        | Node::Binary(crate::density::BinaryKind::Max, a, b) => {
            let a = *a;
            let b = *b;
            let kind = match df.node(idx) {
                Node::Binary(crate::density::BinaryKind::Add, _, _) => 0,
                Node::Binary(crate::density::BinaryKind::Min, _, _) => 1,
                _ => 2,
            };
            fill_wrapped(parts, df, wraps, a, out);
            match kind {
                0 => {
                    let mut v2 = parts.add_scratch.pop().unwrap_or_default();
                    v2.resize(out.len(), 0.0);
                    fill_wrapped(parts, df, wraps, b, &mut v2);
                    for (o, x) in out.iter_mut().zip(v2.iter()) {
                        *o += *x;
                    }
                    parts.add_scratch.push(v2);
                }
                1 => {
                    let min = df.min_value(b);
                    for i in 0..out.len() {
                        let v = out[i];
                        out[i] = if v < min {
                            v
                        } else {
                            let ctx = slice_for_index(parts, i as i32);
                            v.min(eval_wrapped(parts, df, wraps, b, ctx))
                        };
                    }
                }
                _ => {
                    let max = df.max_value(b);
                    for i in 0..out.len() {
                        let v = out[i];
                        out[i] = if v > max {
                            v
                        } else {
                            let ctx = slice_for_index(parts, i as i32);
                            v.max(eval_wrapped(parts, df, wraps, b, ctx))
                        };
                    }
                }
            }
        }
        Node::BinaryConst(crate::density::BinaryKind::Add, a, c, false) => {
            let a = *a;
            let c = *c;
            fill_wrapped(parts, df, wraps, a, out);
            for o in out.iter_mut() {
                *o += c;
            }
        }
        Node::Binary(crate::density::BinaryKind::Mul, a, b) => {
            let a = *a;
            let b = *b;
            fill_wrapped(parts, df, wraps, a, out);
            for i in 0..out.len() {
                let v = out[i];
                out[i] = if v == 0.0 {
                    0.0
                } else {
                    let ctx = slice_for_index(parts, i as i32);
                    v * eval_wrapped(parts, df, wraps, b, ctx)
                };
            }
        }
        Node::BinaryConst(crate::density::BinaryKind::Mul, a, c, _) => {
            let a = *a;
            let c = *c;
            fill_wrapped(parts, df, wraps, a, out);
            for o in out.iter_mut() {
                *o = if *o == 0.0 { 0.0 } else { *o * c };
            }
        }
        Node::Unary(kind, a) => {
            let kind = *kind;
            let a = *a;
            fill_wrapped(parts, df, wraps, a, out);
            for o in out.iter_mut() {
                *o = kind.apply(*o);
            }
        }
        Node::Clamp { input, min, max } => {
            let input = *input;
            let min = *min;
            let max = *max;
            fill_wrapped(parts, df, wraps, input, out);
            for o in out.iter_mut() {
                *o = mth::clamp_f32(*o, min, max);
            }
        }
        Node::BlendDensity(inner) => {
            // 26.2 `NoiseChunk.wrapNew` (`NoiseChunk`): an empty blender replaces the
            // BlendDensity marker by its wrapped function, so there is no extra per-index forIndex
            // pass (the non-empty `BlendDensity.fillArray`, `NoiseChunk`, is not modelled).
            let inner = *inner;
            fill_wrapped(parts, df, wraps, inner, out);
        }
        Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => {
            let input = *input;
            let min = *min_inclusive;
            let max = *max_exclusive;
            let in_range = *when_in_range;
            let out_range = *when_out_of_range;
            fill_wrapped(parts, df, wraps, input, out);
            for i in 0..out.len() {
                let v = out[i];
                let ctx = slice_for_index(parts, i as i32);
                out[i] = if v >= min && v < max {
                    eval_wrapped(parts, df, wraps, in_range, ctx)
                } else {
                    eval_wrapped(parts, df, wraps, out_range, ctx)
                };
            }
        }
        Node::IntervalSelect {
            input,
            thresholds,
            functions,
        } => {
            // `IntervalSelect.fillArray` (`DensityFunctions`): fill the input, then pick
            // each point's branch from its own value and evaluate that branch at the point.
            let input = *input;
            fill_wrapped(parts, df, wraps, input, out);
            for i in 0..out.len() {
                let v = out[i];
                let ctx = slice_for_index(parts, i as i32);
                let sel = thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
                out[i] = eval_wrapped(parts, df, wraps, functions[sel], ctx);
            }
        }
        Node::Cache(input) => {
            let i = *input;
            fill_wrapped(parts, df, wraps, i, out);
        }
        Node::Interpolated { input, .. } => {
            let i = *input;
            fill_wrapped(parts, df, wraps, i, out);
        }
        Node::Noise {
            noise,
            xz_scale,
            y_scale,
            shift_x: None,
            shift_z: None,
        } => {
            // `eval_node`'s `Noise` arm (`NoiseFunction.Sampler`) for every point of the fill. x and z are fixed across
            // the array, so the stack hoists their terms; the per-point y is the one `slice_for_index` sets.
            let (noise, xz_scale, y_scale) = (*noise, *xz_scale, *y_scale);
            let here = parts.ctx();
            let x = here.x as f64 * xz_scale + 0.0;
            let z = here.z as f64 * xz_scale + 0.0;
            for i in 0..out.len() {
                slice_for_index(parts, i as i32);
            }
            let (min_y, height) = (parts.cell_noise_min_y, parts.cell_height);
            let ys = |i: usize| ((i as i32 + min_y) * height) as f64 * y_scale;
            df.noise_stack(noise).get_column(x, z, ys, out);
        }
        _ => fill_directly(parts, df, wraps, idx, out),
    }
}

fn interp_compute(parts: &NoiseInterp, i: usize) -> f32 {
    if !parts.interpolating {
        panic!("Trying to sample interpolator outside the interpolation loop");
    }
    let idx = if parts.filling_cell {
        (((parts.cell_height - 1 - parts.in_cell_y) * parts.cell_width + parts.in_cell_x)
            * parts.cell_width
            + parts.in_cell_z) as usize
    } else {
        parts.cell_index
    };
    parts.interpolators[i].cell_values[idx]
}

fn cache_once_compute(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    i: usize,
    ctx: FunctionContext,
) -> f32 {
    let cache = &parts.cache_once[i];
    if cache.last_array_counter == parts.array_interpolation_counter {
        if let Some(&v) = cache.last_array.get(parts.array_index as usize) {
            return v;
        }
    }
    if parts.cache_once[i].last_counter == parts.interpolation_counter {
        return parts.cache_once[i].last_value;
    }
    parts.cache_once[i].last_counter = parts.interpolation_counter;
    let inner = parts.cache_once[i].inner;
    let v = eval_wrapped(parts, df, wraps, inner, ctx);
    parts.cache_once[i].last_value = v;
    v
}

fn cell_compute(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    i: usize,
    ctx: FunctionContext,
) -> f32 {
    if !parts.interpolating {
        panic!("Trying to sample interpolator outside the interpolation loop");
    }
    let x = parts.in_cell_x;
    let y = parts.in_cell_y;
    let z = parts.in_cell_z;
    let w = parts.cell_width;
    let h = parts.cell_height;
    if x >= 0 && y >= 0 && z >= 0 && x < w && y < h && z < w {
        let idx = ((h - 1 - y) * w + x) * w + z;
        parts.cell_caches[i].values[idx as usize]
    } else {
        let inner = parts.cell_caches[i].inner;
        eval_wrapped(parts, df, wraps, inner, ctx)
    }
}

/// The in-cell offsets of a cell's points in `select_cell_yz`'s order: `y` descending, then `x`, then `z`.
/// Static zero-allocation tables for the standard 4×8 (Overworld/Nether) and 8×4 (End) cell shapes.
fn cell_point_order(width: i32, height: i32) -> std::borrow::Cow<'static, [[i32; 3]]> {
    fn build(width: i32, height: i32) -> Vec<[i32; 3]> {
        let mut points = Vec::with_capacity((width * width * height) as usize);
        for y in (0..height).rev() {
            for x in 0..width {
                for z in 0..width {
                    points.push([x, y, z]);
                }
            }
        }
        points
    }
    static POINTS_4X8: std::sync::LazyLock<Vec<[i32; 3]>> = std::sync::LazyLock::new(|| build(4, 8));
    static POINTS_8X4: std::sync::LazyLock<Vec<[i32; 3]>> = std::sync::LazyLock::new(|| build(8, 4));
    match (width, height) {
        (4, 8) => std::borrow::Cow::Borrowed(POINTS_4X8.as_slice()),
        (8, 4) => std::borrow::Cow::Borrowed(POINTS_8X4.as_slice()),
        _ => std::borrow::Cow::Owned(build(width, height)),
    }
}

/// Whether `select_cell_yz` may evaluate `idx` node-major over a whole cell ([`fill_cell_node`]). The subtree must be
/// pure and elementwise: constants, gradients, unblended blend markers, the beardifier, arithmetic, unary, clamp,
/// round, lerp, range-choice, interval-select, identity cache wrappers, and interpolated layers read from the cell
/// buffer. Stateful caches, active blenders, noise leaves and everything else keep the point walk.
fn cell_fillable(df: &DensityFunction, wraps: &[WrapKind], idx: u32, has_blend: bool) -> bool {
    match wraps[idx as usize] {
        WrapKind::Interpolator(_) => return true,
        WrapKind::Identity => {}
        WrapKind::CacheOnce(_) | WrapKind::UniformY(_) => return false,
    }
    match df.node(idx) {
        Node::Constant(_) | Node::Beardifier | Node::Gradient { .. } => true,
        Node::BlendAlpha | Node::BlendOffset => !has_blend,
        Node::BlendDensity(inner) => !has_blend && cell_fillable(df, wraps, *inner, has_blend),
        Node::Cache(inner) => cell_fillable(df, wraps, *inner, has_blend),
        Node::Binary(_, a, b) => {
            cell_fillable(df, wraps, *a, has_blend) && cell_fillable(df, wraps, *b, has_blend)
        }
        Node::BinaryConst(_, other, _, _) => cell_fillable(df, wraps, *other, has_blend),
        Node::Unary(_, a) => cell_fillable(df, wraps, *a, has_blend),
        Node::Clamp { input, .. } => cell_fillable(df, wraps, *input, has_blend),
        Node::Round { input, multiple, .. } => {
            cell_fillable(df, wraps, *input, has_blend) && cell_fillable(df, wraps, *multiple, has_blend)
        }
        Node::Lerp { alpha, first, second } => {
            cell_fillable(df, wraps, *alpha, has_blend)
                && cell_fillable(df, wraps, *first, has_blend)
                && cell_fillable(df, wraps, *second, has_blend)
        }
        Node::RangeChoice {
            input,
            when_in_range,
            when_out_of_range,
            ..
        } => {
            cell_fillable(df, wraps, *input, has_blend)
                && cell_fillable(df, wraps, *when_in_range, has_blend)
                && cell_fillable(df, wraps, *when_out_of_range, has_blend)
        }
        Node::IntervalSelect { input, functions, .. } => {
            cell_fillable(df, wraps, *input, has_blend)
                && functions.iter().all(|&f| cell_fillable(df, wraps, f, has_blend))
        }
        _ => false,
    }
}

/// The point walk of [`eval_wrapped`] over every point of a cell at once, node-major: `out[k]` is the value at
/// `points[k]`, with the same arithmetic per point as `eval_node` (the `Min`/`Max` bound shortcuts included). Only
/// subtrees [`cell_fillable`] accepts reach here.
fn fill_cell_node(
    parts: &mut NoiseInterp,
    df: &DensityFunction,
    wraps: &[WrapKind],
    idx: u32,
    points: &[[i32; 3]],
    out: &mut [f32],
) {
    if let WrapKind::Interpolator(i) = wraps[idx as usize] {
        let values = &parts.interpolators[i as usize].cell_values;
        if out.len() == values.len() {
            // `cell_point_order` visits cells in the exact flat order of `cell_values`.
            out.copy_from_slice(values);
        } else {
            let (w, h) = (parts.cell_width, parts.cell_height);
            for (o, p) in out.iter_mut().zip(points) {
                *o = values[(((h - 1 - p[1]) * w + p[0]) * w + p[2]) as usize];
            }
        }
        return;
    }
    let (sx, sy, sz) = (parts.cell_start_block_x, parts.cell_start_block_y, parts.cell_start_block_z);
    match df.node(idx) {
        Node::Constant(v) => out.fill(*v),
        Node::BlendAlpha => out.fill(1.0),
        Node::BlendOffset => out.fill(0.0),
        Node::BlendDensity(inner) | Node::Cache(inner) => {
            fill_cell_node(parts, df, wraps, *inner, points, out);
        }
        Node::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } => {
            let (axis, tiling, from_c, to_c, from_v, to_v) = (
                *axis,
                *tiling,
                *from_coordinate,
                *to_coordinate,
                *from_value,
                *to_value,
            );
            let ww = (parts.cell_width * parts.cell_width) as usize;
            let h = parts.cell_height as usize;
            if matches!(axis, crate::density::Axis::Y) && out.len() == ww * h {
                // `cell_point_order` groups each Y slice (`y = h-1..0`) into `w*w` contiguous elements.
                for (slice_idx, slice) in out.chunks_exact_mut(ww).enumerate() {
                    let by = sy + (h - 1 - slice_idx) as i32;
                    let v = crate::density::gradient_at(
                        axis,
                        tiling,
                        from_c,
                        to_c,
                        from_v,
                        to_v,
                        FunctionContext::new(sx, by, sz),
                    );
                    slice.fill(v);
                }
            } else {
                for (o, p) in out.iter_mut().zip(points) {
                    *o = crate::density::gradient_at(
                        axis,
                        tiling,
                        from_c,
                        to_c,
                        from_v,
                        to_v,
                        FunctionContext::new(sx + p[0], sy + p[1], sz + p[2]),
                    );
                }
            }
        }
        Node::Round { kind, input, multiple } => {
            let (kind, input, multiple) = (*kind, *input, *multiple);
            fill_cell_node(parts, df, wraps, input, points, out);
            let mut mult = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, multiple, points, &mut mult);
            for (o, &m) in out.iter_mut().zip(&mult) {
                if m != 0.0 {
                    *o = kind.round_to_integer(*o / m) * m;
                }
            }
            give_back(parts, mult);
        }
        Node::Lerp { alpha, first, second } => {
            let (alpha, first, second) = (*alpha, *first, *second);
            let mut a_buf = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, alpha, points, &mut a_buf);
            let mut all_zero = true;
            let mut all_one = true;
            for &a in &a_buf {
                all_zero &= a == 0.0;
                all_one &= a == 1.0;
            }
            if all_zero {
                give_back(parts, a_buf);
                fill_cell_node(parts, df, wraps, first, points, out);
                return;
            }
            if all_one {
                give_back(parts, a_buf);
                fill_cell_node(parts, df, wraps, second, points, out);
                return;
            }
            let mut b_buf = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, first, points, out);
            fill_cell_node(parts, df, wraps, second, points, &mut b_buf);
            for ((o, &a), &s) in out.iter_mut().zip(&a_buf).zip(&b_buf) {
                if a == 1.0 {
                    *o = s;
                } else if a != 0.0 {
                    *o = mth::lerp_f32(a, *o, s);
                }
            }
            give_back(parts, b_buf);
            give_back(parts, a_buf);
        }
        Node::IntervalSelect { input, thresholds, functions } => {
            let input = *input;
            let mut sel_in = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, input, points, &mut sel_in);
            let pick = |v: f32| thresholds.iter().position(|t| v < *t).unwrap_or(thresholds.len());
            let first_idx = pick(sel_in[0]);
            if sel_in[1..].iter().all(|&v| pick(v) == first_idx) {
                let target = functions[first_idx];
                give_back(parts, sel_in);
                fill_cell_node(parts, df, wraps, target, points, out);
                return;
            }
            let mut branch_buf = take_scratch(parts, out.len());
            let mut used = [false; 32];
            if functions.len() <= used.len() {
                for &v in &sel_in {
                    used[pick(v)] = true;
                }
            }
            for (bi, &func) in functions.iter().enumerate() {
                if functions.len() <= used.len() && !used[bi] {
                    continue;
                }
                fill_cell_node(parts, df, wraps, func, points, &mut branch_buf);
                for ((o, &v), &bv) in out.iter_mut().zip(&sel_in).zip(&branch_buf) {
                    if pick(v) == bi {
                        *o = bv;
                    }
                }
            }
            give_back(parts, branch_buf);
            give_back(parts, sel_in);
        }
        Node::Beardifier => match df.beardifier() {
            None => out.fill(0.0),
            Some(b) => {
                for (o, p) in out.iter_mut().zip(points) {
                    *o = b.compute(sx + p[0], sy + p[1], sz + p[2]) as f32;
                }
            }
        },
        Node::Binary(kind, a, b) => {
            let (kind, a, b) = (*kind, *a, *b);
            let (bound_min, bound_max) = (df.min_value(b), df.max_value(b));
            fill_cell_node(parts, df, wraps, a, points, out);
            match kind {
                BinaryKind::Min if out.iter().all(|&l| l <= bound_min) => return,
                BinaryKind::Max if out.iter().all(|&l| l >= bound_max) => return,
                BinaryKind::Mul | BinaryKind::Div if out.iter().all(|&l| l == 0.0) => {
                    out.fill(0.0);
                    return;
                }
                _ => {}
            }
            let mut right = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, b, points, &mut right);
            match kind {
                BinaryKind::Add => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        *o += r;
                    }
                }
                BinaryKind::Sub => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        *o -= r;
                    }
                }
                BinaryKind::Mul => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        *o = if left == 0.0 { 0.0 } else { left * r };
                    }
                }
                BinaryKind::Div => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        *o = if left == 0.0 { 0.0 } else { left / r };
                    }
                }
                BinaryKind::Min => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        // `eval_node`'s `Min` shortcut: the right operand is not used past the bound.
                        *o = if left <= bound_min { left } else { left.min(r) };
                    }
                }
                BinaryKind::Max => {
                    for (o, &r) in out.iter_mut().zip(&right) {
                        let left = *o;
                        // `eval_node`'s `Max` shortcut: the right operand is not used past the bound.
                        *o = if left >= bound_max { left } else { left.max(r) };
                    }
                }
            }
            give_back(parts, right);
        }
        Node::BinaryConst(kind, other, c, value_is_left) => {
            let (kind, other, c, value_is_left) = (*kind, *other, *c, *value_is_left);
            fill_cell_node(parts, df, wraps, other, points, out);
            match (kind, value_is_left) {
                (BinaryKind::Add, true) => {
                    for o in out.iter_mut() {
                        *o = c + *o;
                    }
                }
                (BinaryKind::Add, false) => {
                    for o in out.iter_mut() {
                        *o += c;
                    }
                }
                (BinaryKind::Sub, true) => {
                    for o in out.iter_mut() {
                        *o = c - *o;
                    }
                }
                (BinaryKind::Sub, false) => {
                    for o in out.iter_mut() {
                        *o -= c;
                    }
                }
                (BinaryKind::Mul, true) => {
                    if c == 0.0 {
                        out.fill(0.0);
                    } else {
                        for o in out.iter_mut() {
                            *o = c * *o;
                        }
                    }
                }
                (BinaryKind::Mul, false) => {
                    for o in out.iter_mut() {
                        let v = *o;
                        *o = if v == 0.0 { 0.0 } else { v * c };
                    }
                }
                (BinaryKind::Div, true) => {
                    if c == 0.0 {
                        out.fill(0.0);
                    } else {
                        for o in out.iter_mut() {
                            *o = c / *o;
                        }
                    }
                }
                (BinaryKind::Div, false) => {
                    for o in out.iter_mut() {
                        let v = *o;
                        *o = if v == 0.0 { 0.0 } else { v / c };
                    }
                }
                (BinaryKind::Min, true) => {
                    for o in out.iter_mut() {
                        *o = c.min(*o);
                    }
                }
                (BinaryKind::Min, false) => {
                    for o in out.iter_mut() {
                        *o = (*o).min(c);
                    }
                }
                (BinaryKind::Max, true) => {
                    for o in out.iter_mut() {
                        *o = c.max(*o);
                    }
                }
                (BinaryKind::Max, false) => {
                    for o in out.iter_mut() {
                        *o = (*o).max(c);
                    }
                }
            }
        }
        Node::Unary(kind, a) => {
            let (kind, a) = (*kind, *a);
            fill_cell_node(parts, df, wraps, a, points, out);
            match kind {
                UnaryKind::Abs => {
                    for o in out.iter_mut() {
                        *o = o.abs();
                    }
                }
                UnaryKind::Square => {
                    for o in out.iter_mut() {
                        *o = *o * *o;
                    }
                }
                UnaryKind::Cube => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = x * x * x;
                    }
                }
                UnaryKind::Sqrt => {
                    for o in out.iter_mut() {
                        *o = o.sqrt();
                    }
                }
                UnaryKind::HalfNegative => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x > 0.0 { x } else { x * 0.5 };
                    }
                }
                UnaryKind::QuarterNegative => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x > 0.0 { x } else { x * 0.25 };
                    }
                }
                UnaryKind::Reciprocal => {
                    for o in out.iter_mut() {
                        *o = 1.0 / *o;
                    }
                }
                UnaryKind::Negate => {
                    for o in out.iter_mut() {
                        *o = -*o;
                    }
                }
                UnaryKind::Squeeze => {
                    for o in out.iter_mut() {
                        let c = o.clamp(-1.0, 1.0);
                        *o = c / 2.0 - c * c * c / 24.0;
                    }
                }
                UnaryKind::Log => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x > 0.0 { x.ln().max(0.0) } else { 0.0 };
                    }
                }
                UnaryKind::Sign => {
                    for o in out.iter_mut() {
                        let x = *o;
                        *o = if x == 0.0 { 0.0 } else if x > 0.0 { 1.0 } else { -1.0 };
                    }
                }
            }
        }
        Node::Clamp { input, min, max } => {
            let (input, min, max) = (*input, *min, *max);
            fill_cell_node(parts, df, wraps, input, points, out);
            for o in out.iter_mut() {
                *o = mth::clamp_f32(*o, min, max);
            }
        }
        Node::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => {
            let (input, min, max) = (*input, *min_inclusive, *max_exclusive);
            let (in_range, out_range) = (*when_in_range, *when_out_of_range);
            let mut selector = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, input, points, &mut selector);
            let mut any_in = false;
            let mut all_in = true;
            for &v in &selector {
                let in_r = v >= min && v < max;
                any_in |= in_r;
                all_in &= in_r;
            }
            if all_in {
                give_back(parts, selector);
                fill_cell_node(parts, df, wraps, in_range, points, out);
                return;
            }
            if !any_in {
                give_back(parts, selector);
                fill_cell_node(parts, df, wraps, out_range, points, out);
                return;
            }
            let mut taken = take_scratch(parts, out.len());
            fill_cell_node(parts, df, wraps, in_range, points, &mut taken);
            fill_cell_node(parts, df, wraps, out_range, points, out);
            for ((o, &v), &t) in out.iter_mut().zip(&selector).zip(&taken) {
                if v >= min && v < max {
                    *o = t;
                }
            }
            give_back(parts, taken);
            give_back(parts, selector);
        }
        other => panic!("cell_fillable admitted {other:?}"),
    }
}

fn take_scratch(parts: &mut NoiseInterp, len: usize) -> Vec<f32> {
    let mut v = parts.add_scratch.pop().unwrap_or_default();
    v.clear();
    v.resize(len, 0.0);
    v
}

fn give_back(parts: &mut NoiseInterp, v: Vec<f32>) {
    parts.add_scratch.push(v);
}

fn alloc_slice(cell_count_y: i32, cell_count_z: i32) -> Vec<f32> {
    let size_z = (cell_count_z + 1) as usize;
    let size_y = (cell_count_y + 1) as usize;
    vec![0.0; size_z * size_y]
}

fn wrap_df(parts: &mut NoiseInterp, df: DensityFunction, fn_i: usize) -> WrappedFn {
    let n = df.node_count();
    let mut wraps = vec![WrapKind::Identity; n];
    let root = df.root();
    for i in 0..n {
        // 26.3 collapsed the cache markers into one `cache` node
        // (`CacheFunction`, `docs/26.3-upgrade-diff.md` §5) and the
        // interpolator carries its own cell sizes
        // (`InterpolatedFunction`). A `cache` node is served from
        // the per-interpolation cache, an `interpolated` node installs an
        // interpolator; there is no separate flat/2D/all-in-cell marker.
        if (i as u32 == root || df.is_cache(i as u32))
            && crate::density_sampler::y_invariant(&df, i as u32)
        {
            let id = parts.uniform_y.len() as u16;
            parts.uniform_y.push(UniformY { last: None });
            wraps[i] = WrapKind::UniformY(id);
        } else if let Some(input) = df.cache_input(i as u32) {
            let id = parts.cache_once.len() as u16;
            parts.cache_once.push(CacheOnce {
                fn_i,
                inner: input,
                last_counter: 0,
                last_array_counter: i64::MIN,
                last_value: 0.0f32,
                last_array: Vec::new(),
            });
            wraps[i] = WrapKind::CacheOnce(id);
        } else if let Some((_cell_xz, _cell_y, inner)) = df.interpolated(i as u32) {
            let id = parts.interpolators.len() as u16;
            parts.interpolators.push(NoiseInterpolator {
                fn_i,
                inner,
                slice0: alloc_slice(parts.cell_count_y, parts.cell_count_xz),
                slice1: alloc_slice(parts.cell_count_y, parts.cell_count_xz),
                noise000: 0.0,
                noise001: 0.0,
                noise100: 0.0,
                noise101: 0.0,
                noise010: 0.0,
                noise011: 0.0,
                noise110: 0.0,
                noise111: 0.0,
                cell_values: vec![0.0; (parts.cell_width * parts.cell_width * parts.cell_height) as usize],
            });
            wraps[i] = WrapKind::Interpolator(id);
        }
    }
    WrappedFn { df, wraps, root }
}

impl NoiseChunk {
    /// `NoiseChunk` constructor (`NoiseChunk`) for a chunk: the
    /// origin is `(chunkX << 4, chunkZ << 4)` and the x/z cell count is
    /// `16 / cellWidth`.
    ///
    /// `beardifier` is `NoiseBasedChunkGenerator.createNoiseChunk`'s
    /// `Beardifier.forStructuresInChunk(structureManager, chunk.getPos())`
    /// (`NoiseBasedChunkGenerator`); `None` is the marker-only
    /// case (probes, column queries), which evaluates to 0.
    pub fn new(
        rs: &RandomState,
        chunk_x: i32,
        chunk_z: i32,
        min_y: i32,
        height: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    ) -> Self {
        Self::new_with_origin(
            rs,
            SampleVolume::chunk(chunk_x, chunk_z, min_y, height),
            16 / cell_width,
            cell_width,
            cell_height,
            aquifers,
            picker,
            default_block,
            beardifier,
        )
    }

    /// `NoiseChunk` over the block box `volume` with an explicit x/z cell count
    /// (`NoiseChunk`). Chunk generation passes
    /// [`SampleVolume::chunk`]; base-height and base-column queries pass
    /// [`SampleVolume::column`], the `1 x height x 1` volume of
    /// `NoiseBasedChunkGenerator.iterateNoiseColumn`
    /// (`NoiseBasedChunkGenerator`). The aquifer window and its
    /// preliminary-surface scan come from `volume`, so a query's result does not
    /// depend on which columns were sampled before it.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_origin(
        rs: &RandomState,
        volume: SampleVolume,
        cell_count_xz: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
    ) -> Self {
        Self::new_with_origin_blended(
            rs,
            volume,
            cell_count_xz,
            cell_width,
            cell_height,
            aquifers,
            picker,
            default_block,
            beardifier,
            None,
        )
    }

    /// [`NoiseChunk::new`] of a chunk with its blender (`NoiseBasedChunkGenerator.createNoiseChunk`,
    /// NoiseBasedChunkGenerator). `None` is the unblended chunk.
    #[allow(clippy::too_many_arguments)]
    pub fn new_blended(
        rs: &RandomState,
        chunk_x: i32,
        chunk_z: i32,
        min_y: i32,
        height: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
        blender: Option<Blender>,
    ) -> Self {
        Self::new_with_origin_blended(
            rs,
            SampleVolume::chunk(chunk_x, chunk_z, min_y, height),
            16 / cell_width,
            cell_width,
            cell_height,
            aquifers,
            picker,
            default_block,
            beardifier,
            blender,
        )
    }

    /// [`NoiseChunk::new_with_origin`] with the chunk's blender. The blend is part of the chunk from its first
    /// query: the aquifer's preliminary surface level, computed below, goes through it (NoiseChunk).
    /// A blended chunk keeps its own preliminary cache; the shared one holds unblended values of other chunks.
    #[allow(clippy::too_many_arguments)]
    fn new_with_origin_blended(
        rs: &RandomState,
        volume: SampleVolume,
        cell_count_xz: i32,
        cell_width: i32,
        cell_height: i32,
        aquifers: bool,
        picker: FluidPicker,
        default_block: BlockState,
        beardifier: Option<std::sync::Arc<crate::structure::beardifier::Beardifier>>,
        blender: Option<Blender>,
    ) -> Self {
        let (min_block_x, min_block_z, min_y) = (volume.min_x, volume.min_z, volume.min_y);
        let height = volume.height();
        let cell_count_y = mth::floor_div(height, cell_height);
        let cell_noise_min_y = mth::floor_div(min_y, cell_height);
        let first_cell_x = mth::floor_div(min_block_x, cell_width);
        let first_cell_z = mth::floor_div(min_block_z, cell_width);
        let mut interp = NoiseInterp {
            blend: None,
            interpolators: Vec::new(),
            cell_caches: Vec::new(),
            cache_once: Vec::new(),
            uniform_y: Vec::new(),
            add_scratch: Vec::new(),
            interpolating: false,
            filling_cell: false,
            cell_start_block_x: 0,
            cell_start_block_y: 0,
            cell_start_block_z: 0,
            in_cell_x: 0,
            in_cell_y: 0,
            in_cell_z: 0,
            cell_index: 0,
            interpolation_counter: 0,
            array_interpolation_counter: 0,
            array_index: 0,
            cell_width,
            cell_height,
            cell_count_xz,
            cell_count_y,
            cell_noise_min_y,
            first_cell_x,
            first_cell_z,
            prelim_local: FxHashMap::default(),
            cell_points: cell_point_order(cell_width, cell_height),
        };

        let mut fns = Vec::new();
        let wrap_aquifer = |interp: &mut NoiseInterp, fns: &mut Vec<WrappedFn>, name: &str| -> (usize, u32) {
            let df = rs
                .aquifer_field(name)
                .unwrap_or_else(|| panic!("settings without an aquifers function {name}"))
                .clone();
            let fn_i = fns.len();
            let w = wrap_df(interp, df, fn_i);
            let root = w.root;
            fns.push(w);
            (fn_i, root)
        };

        // 26.3: `chunk_surface_level` replaced `preliminary_surface_level` in
        // the router (`NoiseRouter`) and the aquifer channels are the
        // `aquifers` sub-tree (`Aquifer`). Keeping `prelim_df` out
        // of `fns`/interpolators avoids registering unused `NoiseInterpolator`s.
        let prelim_df = rs.router_field("chunk_surface_level").clone();
        // `NoiseGeneratorSettings.aquifers` is `Optional`
        // (`NoiseGeneratorSettings`): the nether and end settings carry
        // no `aquifers` key at all, and vanilla then builds no
        // `NoiseBasedAquifer` (`NoiseChunk`), so their channels are never
        // sampled and the four `aquifers/*` documents need not exist.
        let (barrier, floodedness, spread, lava) = if aquifers {
            (
                Some(wrap_aquifer(&mut interp, &mut fns, "barrier")),
                Some(wrap_aquifer(&mut interp, &mut fns, "fluid_level_floodedness")),
                Some(wrap_aquifer(&mut interp, &mut fns, "fluid_level_spread")),
                Some(wrap_aquifer(&mut interp, &mut fns, "lava")),
            )
        } else {
            (None, None, None, None)
        };
        // `aquifers.exclusion` is sampled at points (`Aquifer.computeSurfaceLevel`), so it is
        // kept as the compiled function rather than wrapped in the cell caches.
        let exclusion = aquifers.then(|| {
            rs.aquifer_field("exclusion")
                .unwrap_or_else(|| panic!("settings without an aquifers function exclusion"))
                .clone()
        });
        let (blend, prelim_cache) = match blender.filter(|b| !b.is_empty()) {
            Some(blender) => {
                let output = blender.blend_offset_and_factor_volume(volume.min_x, volume.max_x, volume.min_z, volume.max_z);
                (
                    Some(Box::new(BlendState { blender, output })),
                    std::sync::Arc::new(parking_lot::Mutex::new(FxHashMap::default())),
                )
            }
            None => (None, rs.prelim_cache.clone()),
        };
        let has_blend = blend.is_some();
        // The full-noise density (`NoiseChunk`) is `cacheAllInCell(finalDensity)`. The router's
        // `final_density` already contains the `minecraft:beardifier` term (see `RandomState::final_density`); the
        // chunk's `beardifier` source is set here (0 when absent). The wrap below becomes the `CacheAllInCell`.
        let final_df = rs.final_density().clone().with_beardifier(beardifier);
        let final_fn = fns.len();
        let final_w = wrap_df(&mut interp, final_df, final_fn);
        let final_fillable = cell_fillable(&final_w.df, &final_w.wraps, final_w.root, has_blend);
        let final_d = (final_fn, final_w.root);
        fns.push(final_w);

        // Synthetic CacheAllInCell around wrapped final_density (`NoiseChunk`).
        let full_cache = interp.cell_caches.len();
        let len = (cell_width * cell_width * cell_height) as usize;
        interp.cell_caches.push(CacheAllInCell {
            fn_i: final_d.0,
            inner: final_d.1,
            values: vec![0.0f32; len],
            fillable: final_fillable,
        });
        interp.blend = blend;
        #[cfg(feature = "vanilla-aot")]
        let aot_overworld = if interp.blend.is_none()
            && cell_width == 4
            && cell_height == 8
            && interp.interpolators.len() == 5
        {
            rs.overworld_aot_noises()
        } else {
            None
        };
        #[cfg(feature = "vanilla-aot")]
        let aot_nether = if interp.blend.is_none()
            && cell_width == 4
            && cell_height == 8
            && interp.interpolators.len() == 1
        {
            rs.nether_aot_noises()
        } else {
            None
        };

        let (direct_aquifer_noises, barrier_max_abs, channels_pure) = if aquifers {
            let channels = [
                barrier.unwrap(),
                floodedness.unwrap(),
                spread.unwrap(),
                lava.unwrap(),
            ];
            let mut direct = [None; 4];
            let mut pure = true;
            for (ci, &(fn_i, root)) in channels.iter().enumerate() {
                let w = &fns[fn_i];
                let ch_pure = w
                    .wraps
                    .iter()
                    .all(|wk| matches!(wk, WrapKind::Identity | WrapKind::UniformY(_)));
                pure &= ch_pure;
                if matches!(
                    w.wraps[root as usize],
                    WrapKind::Identity | WrapKind::UniformY(_)
                ) {
                    if let Some((noise_idx, xz_scale, y_scale)) = w.df.pure_unshifted_noise(root) {
                        direct[ci] = Some((fn_i, noise_idx, xz_scale, y_scale));
                    }
                }
            }
            let b_max = direct[0].and_then(|(fn_i, noise_idx, _, _)| {
                fns[fn_i]
                    .df
                    .noise_stack(noise_idx)
                    .tight_perlin_abs_bound()
                    .map(f64::from)
            });
            (direct, b_max, pure)
        } else {
            ([None; 4], None, false)
        };

        let mut this = Self {
            interp,
            fns,
            prelim_df,
            #[cfg(feature = "vanilla-aot")]
            aot_overworld,
            #[cfg(feature = "vanilla-aot")]
            aot_nether,
            final_field: final_d,
            direct_aquifer_noises,
            default_block,
            aquifer: Aquifer::Disabled(picker),
            full_cache,
            prelim_cache,
            volume,
            surface_levels: None,
            last_density: 0.0,
        };

        if aquifers {
            let grid = volume.aquifer_grid();
            let [min_x, min_z, max_x, max_z] = grid.surface_scan_bounds();
            let max_prelim = this.max_preliminary_surface_level(min_x, min_z, max_x, max_z);
            this.aquifer = Aquifer::Noise(NoiseBasedAquifer::new(
                volume,
                rs.aquifer_random,
                picker,
                barrier.unwrap(),
                floodedness.unwrap(),
                spread.unwrap(),
                lava.unwrap(),
                exclusion.unwrap(),
                max_prelim,
                barrier_max_abs,
                channels_pure,
            ));
        }

        this
    }

    /// The blender of this chunk (`NoiseChunk`): a non-empty blender is sampled through its
    /// alpha/offset buffer over the chunk volume, and `BlendDensity` blends the final density. An empty
    /// blender leaves the chunk unblended.
    /// `Blender.getCarvingFilter()` of this chunk's blender: `None` for an unblended chunk, or a blender
    /// with no old neighbour (`NoiseBasedChunkGenerator.generateCarvers` passes it to `applyCarvingMask`).
    pub fn carving_filter(&self) -> Option<CarvingFilter> {
        self.interp.blend.as_deref().and_then(|b| b.blender.carving_filter().cloned())
    }

    pub fn cell_width(&self) -> i32 {
        self.interp.cell_width
    }
    pub fn cell_height(&self) -> i32 {
        self.interp.cell_height
    }
    pub fn cell_count_y(&self) -> i32 {
        self.interp.cell_count_y
    }
    pub fn cell_noise_min_y(&self) -> i32 {
        self.interp.cell_noise_min_y
    }
    pub fn should_schedule_fluid_update(&self) -> bool {
        self.aquifer.should_schedule_fluid_update()
    }
    /// `NoiseBasedChunkGenerator.iterateNoiseColumn`
    /// (`NoiseBasedChunkGenerator`): sample `final_density`
    /// directly at every block Y of one column (top down through a
    /// `1 x height x 1` volume), ask the aquifer for the substance and return
    /// `blockY + 1` for the first state the tester accepts.
    ///
    /// This is NOT the cell-interpolation path `get_interpolated_state` walks:
    /// vanilla's single-column queries take a height-1-wide volume, so the
    /// interpolator sees its `sizeXZ == 1` fast path and every block is a
    /// direct sample.
    /// [`Self::first_occupied_height`] plus the column it walked, for
    /// `ChunkGenerator.getBaseColumn`.
    pub fn base_column(
        &mut self,
        block_x: i32,
        block_z: i32,
        min_y: i32,
        height: i32,
        tester: &dyn Fn(BlockState) -> bool,
        needs_full_column: bool,
    ) -> (Option<i32>, Vec<BlockState>) {
        let mut column = vec![BlockState::AIR; height.max(0) as usize];
        if height <= 0 {
            return (None, column);
        }
        let (fn_i, root) = self.final_field;
        // One evaluation per cell corner, then a trilinear fill: this is
        // `InterpolatedFunction.Sampler.sampleVolume`'s block-step fast path
        // (`InterpolatedFunction`), which is what keeps vanilla's
        // `getBaseHeight` cheap.
        let ys: Vec<i32> = (min_y..min_y + height).collect();
        let samples = self.fns[fn_i]
            .df
            .sample_cell_column(self.fns[fn_i].df.layer_of(root), &[block_x], &ys, &[block_z]);
        let mut found = None;
        for (i, y) in ys.iter().enumerate().rev() {
            let ctx = FunctionContext::new(block_x, *y, block_z);
            let state = match self.aquifer_substance(ctx, samples[i]) {
                Some(base) => base,
                None => self.default_block,
            };
            column[(y - min_y) as usize] = state;
            if found.is_none() && tester(state) {
                found = Some(y + 1);
                // `iterateNoiseColumn` returns at the first hit; the rest of
                // the column is not needed for a height query.
                if !needs_full_column {
                    break;
                }
            }
        }
        (found, column)
    }

    pub fn first_occupied_height(
        &mut self,
        block_x: i32,
        block_z: i32,
        min_y: i32,
        height: i32,
        tester: &dyn Fn(BlockState) -> bool,
    ) -> Option<i32> {
        // `iterateNoiseColumn` returns at the first hit, so the column buffer
        // is filled only as far as the tester accepts.
        self.base_column(block_x, block_z, min_y, height, tester, false).0
    }

    /// `Aquifer.NoiseBasedAquifer.computeSubstance`
    /// (`Aquifer`):
    /// query the chunk's existing aquifer without moving its state per block.
    pub fn aquifer_substance(&mut self, ctx: FunctionContext, density: f32) -> Option<BlockState> {
        match &mut self.aquifer {
            Aquifer::Disabled(p) => crate::aquifer::disabled_substance(density as f64, ctx, *p),
            Aquifer::Noise(a) => {
                let mut host = AquiferHost {
                    interp: &mut self.interp,
                    fns: &self.fns,
                    barrier: a.barrier_fn,
                    flood: a.floodedness_fn,
                    spread: a.spread_fn,
                    lava: a.lava_fn,
                    direct: self.direct_aquifer_noises,
                    prelim_df: &self.prelim_df,
                    #[cfg(feature = "vanilla-aot")]
                    aot_overworld: self.aot_overworld.as_deref(),
                    prelim_cache: &self.prelim_cache,
                };
                a.compute_substance_generic(ctx, density as f64, &mut host)
            }
        }
    }


    /// `NoiseChunk.maxPreliminarySurfaceLevel` (`NoiseChunk`).
    pub fn max_preliminary_surface_level(
        &mut self,
        min_block_x: i32,
        min_block_z: i32,
        max_block_x: i32,
        max_block_z: i32,
    ) -> i32 {
        let mut max_y = i32::MIN;
        let mut z = min_block_z;
        while z <= max_block_z {
            let mut x = min_block_x;
            while x <= max_block_x {
                max_y = max_y.max(self.preliminary_surface_level(x, z));
                x += 4;
            }
            z += 4;
        }
        max_y
    }

    /// `NoiseChunk.preliminarySurfaceLevel` (`NoiseChunk`).
    pub fn preliminary_surface_level(&mut self, sample_x: i32, sample_z: i32) -> i32 {
        let qx = (sample_x >> 2) << 2;
        let qz = (sample_z >> 2) << 2;
        prelim_cached(
            &mut self.interp,
            &self.prelim_cache,
            &self.prelim_df,
            #[cfg(feature = "vanilla-aot")]
            self.aot_overworld.as_deref(),
            qx,
            qz,
        )
    }

    /// `MaterialRuleContext.getMinSurfaceLevel`'s sample of `chunk_surface_level`
    /// (`MaterialRuleContext`). A block inside `volume` reads the buffer
    /// vanilla fills by `sampleVolume` over the same columns (`MaterialRuleContext`,
    /// `InterpolatedFunction`). A block outside takes the point `sampleValue`
    /// (`MaterialRuleContext`).
    pub fn chunk_surface_level(&mut self, block_x: i32, block_z: i32) -> f32 {
        let v = self.volume;
        if block_x < v.min_x || block_x > v.max_x || block_z < v.min_z || block_z > v.max_z {
            let view = self.interp.blend.as_deref().map(BlendView);
            let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
            return self.prelim_df.compute_with(FunctionContext::new(block_x, 0, block_z), blend);
        }
        if self.surface_levels.is_none() {
            let view = self.interp.blend.as_deref().map(BlendView);
            let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
            let df = &self.prelim_df;
            let xs: Vec<i32> = (v.min_x..=v.max_x).collect();
            let zs: Vec<i32> = (v.min_z..=v.max_z).collect();
            self.surface_levels = Some(df.sample_cell_column_with(df.layer_of(df.root()), &xs, &[0], &zs, blend));
        }
        let width = (v.max_x - v.min_x + 1) as usize;
        let index = (block_z - v.min_z) as usize * width + (block_x - v.min_x) as usize;
        self.surface_levels.as_ref().expect("filled above")[index]
    }

    fn eval_fn(&mut self, fn_i: usize, idx: u32, ctx: FunctionContext) -> f32 {
        eval_fn_parts(&mut self.interp, &self.fns, fn_i, idx, ctx)
    }

    /// `NoiseChunk.initializeForFirstCellX` (`NoiseChunk`).
    pub fn initialize_for_first_cell_x(&mut self) {
        if self.interp.interpolating {
            panic!("Starting interpolation twice");
        }
        self.interp.interpolating = true;
        self.interp.interpolation_counter = 0;
        self.fill_slice(true, self.interp.first_cell_x);
    }

    /// `NoiseChunk.advanceCellX` (`NoiseChunk`).
    pub fn advance_cell_x(&mut self, cell_x_index: i32) {
        self.fill_slice(false, self.interp.first_cell_x + cell_x_index + 1);
        self.interp.cell_start_block_x =
            (self.interp.first_cell_x + cell_x_index) * self.interp.cell_width;
    }

    fn fill_slice(&mut self, slice0: bool, cell_x: i32) {
        self.interp.cell_start_block_x = cell_x * self.interp.cell_width;
        self.interp.in_cell_x = 0;
        let stride = (self.interp.cell_count_y + 1) as usize;
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = self.aot_overworld.as_deref() {
            let block_x = self.interp.cell_start_block_x;
            let y_start = self.interp.cell_noise_min_y * self.interp.cell_height;
            let y_step = self.interp.cell_height;
            let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_mut_slice() else {
                unreachable!("vanilla overworld always has 5 interpolators")
            };
            let (s0, s1, s2, s3, s4) = if slice0 {
                (&mut ip0.slice0, &mut ip1.slice0, &mut ip2.slice0, &mut ip3.slice0, &mut ip4.slice0)
            } else {
                (&mut ip0.slice1, &mut ip1.slice1, &mut ip2.slice1, &mut ip3.slice1, &mut ip4.slice1)
            };
            for cell_z_index in 0..=self.interp.cell_count_xz {
                let cell_z = self.interp.first_cell_z + cell_z_index;
                let block_z = cell_z * self.interp.cell_width;
                self.interp.cell_start_block_z = block_z;
                self.interp.in_cell_z = 0;
                self.interp.array_interpolation_counter += 1;
                let start = cell_z_index as usize * stride;
                fill_overworld_final_slice_dispatch(
                    aot,
                    block_x,
                    block_z,
                    y_start,
                    y_step,
                    &mut s0[start..start + stride],
                    &mut s1[start..start + stride],
                    &mut s2[start..start + stride],
                    &mut s3[start..start + stride],
                    &mut s4[start..start + stride],
                );
            }
            self.interp.array_interpolation_counter += 1;
            return;
        }
        #[cfg(feature = "vanilla-aot")]
        if let Some(aot) = self.aot_nether.as_deref() {
            let block_x = self.interp.cell_start_block_x;
            let y_start = self.interp.cell_noise_min_y * self.interp.cell_height;
            let y_step = self.interp.cell_height;
            let [ip0] = self.interp.interpolators.as_mut_slice() else {
                unreachable!("vanilla nether always has 1 interpolator")
            };
            let s0 = if slice0 { &mut ip0.slice0 } else { &mut ip0.slice1 };
            for cell_z_index in 0..=self.interp.cell_count_xz {
                let cell_z = self.interp.first_cell_z + cell_z_index;
                let block_z = cell_z * self.interp.cell_width;
                self.interp.cell_start_block_z = block_z;
                self.interp.in_cell_z = 0;
                self.interp.array_interpolation_counter += 1;
                let start = cell_z_index as usize * stride;
                fill_nether_final_slice_dispatch(
                    aot,
                    block_x,
                    block_z,
                    y_start,
                    y_step,
                    &mut s0[start..start + stride],
                );
            }
            self.interp.array_interpolation_counter += 1;
            return;
        }
        for cell_z_index in 0..=self.interp.cell_count_xz {
            let cell_z = self.interp.first_cell_z + cell_z_index;
            self.interp.cell_start_block_z = cell_z * self.interp.cell_width;
            self.interp.in_cell_z = 0;
            self.interp.array_interpolation_counter += 1;
            let start = cell_z_index as usize * stride;
            let n_interp = self.interp.interpolators.len();
            for i in 0..n_interp {
                let ip = &mut self.interp.interpolators[i];
                let (fn_i, inner) = (ip.fn_i, ip.inner);
                // Array evaluation can read the interpolator's current
                // value and cell buffer, but never either corner slice.
                let mut slice = if slice0 {
                    std::mem::take(&mut ip.slice0)
                } else {
                    std::mem::take(&mut ip.slice1)
                };
                fill_wrapped(
                    &mut self.interp,
                    &self.fns[fn_i].df,
                    &self.fns[fn_i].wraps,
                    inner,
                    &mut slice[start..start + stride],
                );
                let ip = &mut self.interp.interpolators[i];
                if slice0 {
                    ip.slice0 = slice;
                } else {
                    ip.slice1 = slice;
                }
            }
        }
        self.interp.array_interpolation_counter += 1;
    }

    /// `NoiseChunk.selectCellYZ` (`NoiseChunk`).
    pub fn select_cell_yz(&mut self, cell_y_index: i32, cell_z_index: i32) {
        let stride = (self.interp.cell_count_y + 1) as usize;
        let z0 = cell_z_index as usize * stride + cell_y_index as usize;
        let z1 = z0 + stride;
        for ip in &mut self.interp.interpolators {
            ip.noise000 = ip.slice0[z0];
            ip.noise001 = ip.slice0[z1];
            ip.noise100 = ip.slice1[z0];
            ip.noise101 = ip.slice1[z1];
            ip.noise010 = ip.slice0[z0 + 1];
            ip.noise011 = ip.slice0[z1 + 1];
            ip.noise110 = ip.slice1[z0 + 1];
            ip.noise111 = ip.slice1[z1 + 1];
            fill_interpolated_cell(ip, self.interp.cell_width, self.interp.cell_height);
        }
        self.interp.filling_cell = true;
        self.interp.cell_start_block_y =
            (cell_y_index + self.interp.cell_noise_min_y) * self.interp.cell_height;
        self.interp.cell_start_block_z =
            (self.interp.first_cell_z + cell_z_index) * self.interp.cell_width;
        self.interp.array_interpolation_counter += 1;

        let w = self.interp.cell_width;
        let h = self.interp.cell_height;
        let n_caches = self.interp.cell_caches.len();
        #[cfg(feature = "vanilla-aot")]
        if self.aot_overworld.is_some() && n_caches == 1 {
            let fn_i = self.interp.cell_caches[0].fn_i;
            let bx0 = self.interp.cell_start_block_x;
            let by0 = self.interp.cell_start_block_y;
            let bz0 = self.interp.cell_start_block_z;
            let beard = self.fns[fn_i]
                .df
                .beardifier()
                .filter(|b| b.overlaps_box(bx0, by0, bz0, bx0 + w - 1, by0 + h - 1, bz0 + w - 1));
            let [ip0, ip1, ip2, ip3, ip4] = self.interp.interpolators.as_slice() else {
                unreachable!("vanilla overworld always has 5 interpolators")
            };
            let dst = &mut self.interp.cell_caches[0].values;
            match beard {
                None => fill_overworld_final_cell_no_beardifier_dispatch(
                    &ip0.cell_values,
                    &ip1.cell_values,
                    &ip2.cell_values,
                    &ip3.cell_values,
                    &ip4.cell_values,
                    dst,
                ),
                Some(b) => worldgen_vanilla_aot::fill_overworld_final_cell_with_beardifier(
                    &ip0.cell_values,
                    &ip1.cell_values,
                    &ip2.cell_values,
                    &ip3.cell_values,
                    &ip4.cell_values,
                    self.interp.cell_start_block_x,
                    self.interp.cell_start_block_y,
                    self.interp.cell_start_block_z,
                    w,
                    h,
                    |bx, by, bz| b.compute(bx, by, bz) as f32,
                    dst,
                ),
            }
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_y = 0;
            self.interp.in_cell_z = w - 1;
            self.interp.array_index = dst.len() as i32 - 1;
            self.interp.array_interpolation_counter += 1;
            self.interp.filling_cell = false;
            return;
        }
        #[cfg(feature = "vanilla-aot")]
        if self.aot_nether.is_some() && n_caches == 1 {
            let fn_i = self.interp.cell_caches[0].fn_i;
            let bx0 = self.interp.cell_start_block_x;
            let by0 = self.interp.cell_start_block_y;
            let bz0 = self.interp.cell_start_block_z;
            let beard = self.fns[fn_i]
                .df
                .beardifier()
                .filter(|b| b.overlaps_box(bx0, by0, bz0, bx0 + w - 1, by0 + h - 1, bz0 + w - 1));
            let [ip0] = self.interp.interpolators.as_slice() else {
                unreachable!("vanilla nether always has 1 interpolator")
            };
            let dst = &mut self.interp.cell_caches[0].values;
            match beard {
                None => fill_nether_final_cell_no_beardifier_dispatch(
                    &ip0.cell_values,
                    dst,
                ),
                Some(b) => worldgen_vanilla_aot::fill_nether_final_cell_with_beardifier(
                    &ip0.cell_values,
                    self.interp.cell_start_block_x,
                    self.interp.cell_start_block_y,
                    self.interp.cell_start_block_z,
                    w,
                    h,
                    |bx, by, bz| b.compute(bx, by, bz) as f32,
                    dst,
                ),
            }
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_y = 0;
            self.interp.in_cell_z = w - 1;
            self.interp.array_index = dst.len() as i32 - 1;
            self.interp.array_interpolation_counter += 1;
            self.interp.filling_cell = false;
            return;
        }
        for c in 0..n_caches {
            let fn_i = self.interp.cell_caches[c].fn_i;
            let inner = self.interp.cell_caches[c].inner;
            let fillable = self.interp.cell_caches[c].fillable;
            // This cache wraps an acyclic field; only its descendants can
            // be sampled while the output storage is detached.
            let mut values = std::mem::take(&mut self.interp.cell_caches[c].values);
            if fillable {
                // Node-major over the cell: the same values as the point walk below (`cell_fillable`).
                let points = std::mem::replace(
                    &mut self.interp.cell_points,
                    std::borrow::Cow::Borrowed(&[]),
                );
                let w_fn = &self.fns[fn_i];
                fill_cell_node(&mut self.interp, &w_fn.df, &w_fn.wraps, inner, &points, &mut values);
                if let Some(&[x, y, z]) = points.last() {
                    self.interp.in_cell_x = x;
                    self.interp.in_cell_y = y;
                    self.interp.in_cell_z = z;
                    self.interp.array_index = points.len() as i32 - 1;
                }
                self.interp.cell_points = points;
            } else {
                let mut array_index = 0i32;
                for y in (0..h).rev() {
                    self.interp.in_cell_y = y;
                    for x in 0..w {
                        self.interp.in_cell_x = x;
                        for z in 0..w {
                            self.interp.in_cell_z = z;
                            self.interp.array_index = array_index;
                            let ctx = self.interp.ctx();
                            values[array_index as usize] = self.eval_fn(fn_i, inner, ctx);
                            array_index += 1;
                        }
                    }
                }
            }
            self.interp.cell_caches[c].values = values;
        }

        self.interp.array_interpolation_counter += 1;
        self.interp.filling_cell = false;
    }

    /// `NoiseChunk.updateForY` (`NoiseChunk`).
    /// `NoiseChunk.updateForY` (`NoiseChunk`): records the in-cell y. The interpolated value is taken at
    /// [`NoiseChunk::update_for_z`], which has all three in-cell offsets.
    pub fn update_for_y(&mut self, pos_y: i32) {
        self.interp.in_cell_y = pos_y - self.interp.cell_start_block_y;
    }

    /// `NoiseChunk.updateForX` (`NoiseChunk`): records the in-cell x.
    pub fn update_for_x(&mut self, pos_x: i32) {
        self.interp.in_cell_x = pos_x - self.interp.cell_start_block_x;
    }

    /// Record the in-cell Z offset and flat cell index for [`Self::get_interpolated_state`] and any interpolator
    /// sampled inside the block walk (`NoiseChunk`).
    #[inline]
    pub fn update_for_z(&mut self, pos_z: i32) {
        self.interp.in_cell_z = pos_z - self.interp.cell_start_block_z;
        self.interp.interpolation_counter += 1;
        self.interp.cell_index = (((self.interp.cell_height - 1 - self.interp.in_cell_y)
            * self.interp.cell_width
            + self.interp.in_cell_x)
            * self.interp.cell_width
            + self.interp.in_cell_z) as usize;
    }

    /// `NoiseChunk.stopInterpolation` (`NoiseChunk`).
    pub fn stop_interpolation(&mut self) {
        if !self.interp.interpolating {
            panic!("Starting interpolation twice");
        }
        self.interp.interpolating = false;
    }

    /// `NoiseChunk.swapSlices` (`NoiseChunk`).
    pub fn swap_slices(&mut self) {
        for ip in &mut self.interp.interpolators {
            std::mem::swap(&mut ip.slice0, &mut ip.slice1);
        }
    }

    /// Diagnostic: the eight input corners of every cell of the final density's interpolated layer over the chunk
    /// volume (`fillCell`'s v000..v111 per cell origin).
    pub fn final_cell_corners(&self) -> Vec<((i32, i32, i32), [f32; 8])> {
        let v = self.volume;
        let xs: Vec<i32> = (v.min_x..=v.max_x).collect();
        let ys: Vec<i32> = (v.min_y..=v.max_y).collect();
        let zs: Vec<i32> = (v.min_z..=v.max_z).collect();
        let (fn_i, root) = self.final_field;
        let df = &self.fns[fn_i].df;
        let view = self.interp.blend.as_deref().map(BlendView);
        let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
        df.cell_corners(df.layer_of(root), &xs, &ys, &zs, blend)
    }

    /// The final density over the whole chunk volume through the volume path (`sampleVolume`,
    /// `InterpolatedFunction`: corners, then `fillCell`'s trilinear fill), in the order
    /// `doFill` reads its buffer (z, then x, then y). Diagnostic: the generator's `doFill` uses the per-block path,
    /// which is about 40% faster for the same blocks (the volume path evaluates every corner of the chunk).
    pub fn final_density_volume_grid(&self) -> Vec<f32> {
        let v = self.volume;
        let xs: Vec<i32> = (v.min_x..=v.max_x).collect();
        let ys: Vec<i32> = (v.min_y..=v.max_y).collect();
        let zs: Vec<i32> = (v.min_z..=v.max_z).collect();
        let (fn_i, root) = self.final_field;
        let df = &self.fns[fn_i].df;
        let view = self.interp.blend.as_deref().map(BlendView);
        let blend = view.as_ref().map(|b| b as &dyn BlendSamples);
        df.sample_cell_column_with(df.layer_of(root), &xs, &ys, &zs, blend)
    }

    /// The final density (`doFill`'s `densityBuffer` value: after the blend and the interpolation, before
    /// the aquifer) of the block the last [`NoiseChunk::get_interpolated_state`] call computed.
    pub fn last_density(&self) -> f32 {
        self.last_density
    }

    /// `NoiseBasedChunkGenerator.doFill` (`NoiseBasedChunkGenerator`):
    /// read final density and reuse one chunk aquifer across every block.
    #[inline]
    pub fn get_interpolated_state(&mut self) -> Option<BlockState> {
        let p = &self.interp;
        let ctx = p.ctx();
        let x = p.in_cell_x;
        let y = p.in_cell_y;
        let z = p.in_cell_z;
        let w = p.cell_width;
        let h = p.cell_height;
        let density = if p.interpolating
            && (x as u32) < (w as u32)
            && (y as u32) < (h as u32)
            && (z as u32) < (w as u32)
        {
            let idx = (((h - 1 - y) * w + x) * w + z) as usize;
            p.cell_caches[self.full_cache].values[idx]
        } else {
            let c = self.full_cache;
            let fn_i = self.interp.cell_caches[c].fn_i;
            cell_compute(
                &mut self.interp,
                &self.fns[fn_i].df,
                &self.fns[fn_i].wraps,
                c,
                ctx,
            )
        };
        self.last_density = density;
        match &mut self.aquifer {
            Aquifer::Disabled(p) => disabled_substance(density as f64, ctx, *p),
            Aquifer::Noise(a) => {
                let mut host = AquiferHost {
                    interp: &mut self.interp,
                    fns: &self.fns,
                    barrier: a.barrier_fn,
                    flood: a.floodedness_fn,
                    spread: a.spread_fn,
                    lava: a.lava_fn,
                    direct: self.direct_aquifer_noises,
                    prelim_df: &self.prelim_df,
                    #[cfg(feature = "vanilla-aot")]
                    aot_overworld: self.aot_overworld.as_deref(),
                    prelim_cache: &self.prelim_cache,
                };
                a.compute_substance_generic(ctx, density as f64, &mut host)
            }
        }
    }

    /// Direct-section cell fill for `fill_into`, handling all-air sky cells,
    /// all-solid cells, and mixed cells without per-block wrapper dispatch.
    /// Returns `false` if cell geometry crosses a section boundary or exceeds
    /// the 256-block stack buffer so the caller falls back to the generic loop.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn fill_selected_cell_fast(
        &mut self,
        out: &mut crate::chunk::ProtoChunkSections,
        cell_start_x: i32,
        cell_base_y: i32,
        cell_start_z: i32,
        default_block: BlockState,
        default_not_air: bool,
        default_blocks_motion: bool,
        default_has_fluid: bool,
    ) -> bool {
        let p = &self.interp;
        if !p.interpolating {
            return false;
        }
        let w = p.cell_width;
        let h = p.cell_height;
        let vals_len = (w * w * h) as usize;
        if vals_len == 0 || vals_len > 256 {
            return false;
        }
        let cell_top_y = cell_base_y + h - 1;
        let Some(sec_idx) = out.section_index_of(cell_base_y) else {
            return false;
        };
        if out.section_index_of(cell_top_y) != Some(sec_idx) {
            return false;
        }
        let vals = &p.cell_caches[self.full_cache].values;
        if vals.len() < vals_len {
            return false;
        }
        let vals = &vals[..vals_len];

        let air_cutoff_y = match &self.aquifer {
            Aquifer::Noise(a) => a.skip_sampling_above_y().max(a.global.sea_level - 1),
            Aquifer::Disabled(fp) => fp.sea_level - 1,
        };

        // Scan cell density signs once (128 floats = 512 B, hot in L1).
        let mut any_pos = false;
        let mut all_pos = true;
        for &d in vals {
            let pos = d > 0.0;
            any_pos |= pos;
            all_pos &= pos;
        }

        let base_counter = self.interp.interpolation_counter;
        let last_d = vals[vals_len - 1];

        // Fast path 1: all-air sky cell above aquifer and sea level.
        if !any_pos && cell_base_y > air_cutoff_y {
            self.interp.in_cell_y = 0;
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_z = w - 1;
            self.interp.cell_index = vals_len - 1;
            self.interp.interpolation_counter = base_counter + vals_len as i64;
            self.last_density = last_d;
            if let Aquifer::Noise(a) = &mut self.aquifer {
                a.clear_should_schedule();
            }
            return true;
        }

        let lx0 = (cell_start_x & 15) as usize;
        let lz0 = (cell_start_z & 15) as usize;
        let ly0 = (cell_base_y & 15) as usize;
        let w_u = w as usize;
        let h_u = h as usize;
        let min_y = out.min_y;
        let air = BlockState::AIR;

        // Fast path 2: all-solid cell (every block is `default_block`, no fluid schedule).
        if all_pos {
            if default_block != air {
                let raw = default_block.0;
                let sec = out.section_mut(sec_idx);
                for ly in ly0..ly0 + h_u {
                    let y_off = ly << 8;
                    for lz in lz0..lz0 + w_u {
                        let row = y_off | (lz << 4) | lx0;
                        sec[row..row + w_u].fill(raw);
                    }
                }
                for lz in lz0..lz0 + w_u {
                    let col_base = lz << 4;
                    for lx in lx0..lx0 + w_u {
                        let col = col_base + lx;
                        crate::chunk::heightmap_update(
                            &mut out.world_surface_wg[col],
                            min_y,
                            cell_top_y,
                            default_not_air,
                        );
                        crate::chunk::heightmap_update(
                            &mut out.ocean_floor_wg[col],
                            min_y,
                            cell_top_y,
                            default_blocks_motion,
                        );
                    }
                }
            }
            self.interp.in_cell_y = 0;
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_z = w - 1;
            self.interp.cell_index = vals_len - 1;
            self.interp.interpolation_counter = base_counter + vals_len as i64;
            self.last_density = last_d;
            if let Aquifer::Noise(a) = &mut self.aquifer {
                a.clear_should_schedule();
            }
            return true;
        }

        // Fast path 2B/2C/2D: certify whether every `d <= 0.0` block in this cell
        // has a Y-only fluid state with `should_schedule == false` (no barriers,
        // no fluid updates). Covers Disabled (Nether/End), cells above
        // `skip_sampling_above_y` (oceans/coastal sky), cells below deep lava
        // cutoff, and single-anchor Voronoi-certified uniform cells.
        enum UniformFluid {
            Global(FluidPicker),
            Fixed(crate::aquifer::FluidStatus),
            Lava(BlockState),
        }
        impl UniformFluid {
            #[inline(always)]
            fn state_at(&self, pos_y: i32, air: BlockState) -> BlockState {
                match *self {
                    UniformFluid::Global(fp) => fp.compute_fluid(0, pos_y, 0).at(pos_y, air),
                    UniformFluid::Fixed(s) => s.at(pos_y, air),
                    UniformFluid::Lava(lava) => lava,
                }
            }
        }

        let uniform_fluid = match &mut self.aquifer {
            Aquifer::Disabled(fp) => Some(UniformFluid::Global(*fp)),
            Aquifer::Noise(a) => {
                if cell_base_y > a.skip_sampling_above_y() {
                    Some(UniformFluid::Global(a.global))
                } else if cell_top_y < (-54).min(a.global.sea_level) {
                    Some(UniformFluid::Lava(a.global.lava))
                } else {
                    let mut host = AquiferHost {
                        interp: &mut self.interp,
                        fns: &self.fns,
                        barrier: a.barrier_fn,
                        flood: a.floodedness_fn,
                        spread: a.spread_fn,
                        lava: a.lava_fn,
                        direct: self.direct_aquifer_noises,
                        prelim_df: &self.prelim_df,
                        #[cfg(feature = "vanilla-aot")]
                        aot_overworld: self.aot_overworld.as_deref(),
                        prelim_cache: &self.prelim_cache,
                    };
                    a.try_uniform_cell_status(
                        cell_start_x,
                        cell_base_y,
                        cell_start_z,
                        w,
                        h,
                        &mut host,
                    )
                    .map(UniformFluid::Fixed)
                }
            }
        };

        if let Some(uf) = uniform_fluid {
            if !any_pos {
                // Entire cell has `d <= 0.0`: bulk-fill per Y-layer and update
                // heightmaps at most once per column.
                let mut top_not_air = i32::MIN;
                let mut top_blocks_motion = i32::MIN;
                {
                    let sec = out.section_mut(sec_idx);
                    for y_in_cell in (0..h).rev() {
                        let pos_y = cell_base_y + y_in_cell;
                        let state = uf.state_at(pos_y, air);
                        if state != air {
                            let raw = state.0;
                            let y_off = ((pos_y as usize) & 15) << 8;
                            for lz in lz0..lz0 + w_u {
                                let row = y_off | (lz << 4) | lx0;
                                sec[row..row + w_u].fill(raw);
                            }
                            if top_not_air == i32::MIN && !state.is_air() {
                                top_not_air = pos_y;
                            }
                            if top_blocks_motion == i32::MIN && state.physics().blocks_motion {
                                top_blocks_motion = pos_y;
                            }
                        }
                    }
                }
                if top_not_air != i32::MIN {
                    for lz in lz0..lz0 + w_u {
                        let col_base = lz << 4;
                        for lx in lx0..lx0 + w_u {
                            crate::chunk::heightmap_update(
                                &mut out.world_surface_wg[col_base + lx],
                                min_y,
                                top_not_air,
                                true,
                            );
                        }
                    }
                }
                if top_blocks_motion != i32::MIN {
                    for lz in lz0..lz0 + w_u {
                        let col_base = lz << 4;
                        for lx in lx0..lx0 + w_u {
                            crate::chunk::heightmap_update(
                                &mut out.ocean_floor_wg[col_base + lx],
                                min_y,
                                top_blocks_motion,
                                true,
                            );
                        }
                    }
                }
            } else {
                // Mixed cell with certified Y-only fluid (`should_schedule == false`):
                // zero `compute_substance` calls.
                let vals = &self.interp.cell_caches[self.full_cache].values[..vals_len];
                let mut idx = 0usize;
                for y_in_cell in (0..h).rev() {
                    let pos_y = cell_base_y + y_in_cell;
                    let y_off = ((pos_y as usize) & 15) << 8;
                    let fluid_state = uf.state_at(pos_y, air);
                    let fluid_non_air = fluid_state != air;
                    let (fluid_not_air, fluid_blocks_motion) = if fluid_non_air {
                        if fluid_state == default_block {
                            (default_not_air, default_blocks_motion)
                        } else {
                            let ph = fluid_state.physics();
                            (!fluid_state.is_air(), ph.blocks_motion)
                        }
                    } else {
                        (false, false)
                    };
                    for x_in_cell in 0..w {
                        let lx = ((cell_start_x + x_in_cell) & 15) as usize;
                        for z_in_cell in 0..w {
                            let d = vals[idx];
                            idx += 1;
                            if d > 0.0 {
                                if default_block != air {
                                    let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                                    out.section_mut(sec_idx)[y_off | (lz << 4) | lx] =
                                        default_block.0;
                                    let col = lx + (lz << 4);
                                    crate::chunk::heightmap_update(
                                        &mut out.world_surface_wg[col],
                                        min_y,
                                        pos_y,
                                        default_not_air,
                                    );
                                    crate::chunk::heightmap_update(
                                        &mut out.ocean_floor_wg[col],
                                        min_y,
                                        pos_y,
                                        default_blocks_motion,
                                    );
                                }
                            } else if fluid_non_air {
                                let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                                out.section_mut(sec_idx)[y_off | (lz << 4) | lx] = fluid_state.0;
                                let col = lx + (lz << 4);
                                crate::chunk::heightmap_update(
                                    &mut out.world_surface_wg[col],
                                    min_y,
                                    pos_y,
                                    fluid_not_air,
                                );
                                crate::chunk::heightmap_update(
                                    &mut out.ocean_floor_wg[col],
                                    min_y,
                                    pos_y,
                                    fluid_blocks_motion,
                                );
                            }
                        }
                    }
                }
            }
            self.interp.in_cell_y = 0;
            self.interp.in_cell_x = w - 1;
            self.interp.in_cell_z = w - 1;
            self.interp.cell_index = vals_len - 1;
            self.interp.interpolation_counter = base_counter + vals_len as i64;
            self.last_density = last_d;
            if let Aquifer::Noise(a) = &mut self.aquifer {
                a.clear_should_schedule();
            }
            return true;
        }

        // Fast path 3: non-uniform Aquifer::Noise cell — copy densities to stack
        // and hoist AquiferHost + AVX2 dispatch outside the 128-block loop.
        let mut cell_vals = [0.0f32; 256];
        cell_vals[..vals_len].copy_from_slice(&self.interp.cell_caches[self.full_cache].values[..vals_len]);

        let Aquifer::Noise(a) = &mut self.aquifer else {
            unreachable!("Aquifer::Disabled handled by uniform_fluid fast path");
        };
        let mut host = AquiferHost {
            interp: &mut self.interp,
            fns: &self.fns,
            barrier: a.barrier_fn,
            flood: a.floodedness_fn,
            spread: a.spread_fn,
            lava: a.lava_fn,
            direct: self.direct_aquifer_noises,
            prelim_df: &self.prelim_df,
            #[cfg(feature = "vanilla-aot")]
            aot_overworld: self.aot_overworld.as_deref(),
            prelim_cache: &self.prelim_cache,
        };
        #[cfg(target_arch = "x86_64")]
        let use_avx512 = crate::has_fast_avx512();
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = {
            #[cfg(target_feature = "avx2")]
            {
                true
            }
            #[cfg(not(target_feature = "avx2"))]
            {
                std::arch::is_x86_feature_detected!("avx2")
            }
        };

        let mut idx = 0usize;
        for y_in_cell in (0..h).rev() {
            let pos_y = cell_base_y + y_in_cell;
            let y_off = ((pos_y as usize) & 15) << 8;
            for x_in_cell in 0..w {
                let pos_x = cell_start_x + x_in_cell;
                let lx = (pos_x & 15) as usize;
                for z_in_cell in 0..w {
                    let d = cell_vals[idx];
                    idx += 1;
                    if d > 0.0 {
                        if default_block != air {
                            let lz = ((cell_start_z + z_in_cell) & 15) as usize;
                            out.section_mut(sec_idx)[y_off | (lz << 4) | lx] = default_block.0;
                            let col = lx + (lz << 4);
                            crate::chunk::heightmap_update(
                                &mut out.world_surface_wg[col],
                                min_y,
                                pos_y,
                                default_not_air,
                            );
                            crate::chunk::heightmap_update(
                                &mut out.ocean_floor_wg[col],
                                min_y,
                                pos_y,
                                default_blocks_motion,
                            );
                        }
                        continue;
                    }
                    if pos_y > air_cutoff_y {
                        continue;
                    }
                    let pos_z = cell_start_z + z_in_cell;
                    host.interp.in_cell_y = y_in_cell;
                    host.interp.in_cell_x = x_in_cell;
                    host.interp.in_cell_z = z_in_cell;
                    host.interp.cell_index = idx - 1;
                    host.interp.interpolation_counter = base_counter + idx as i64;
                    let ctx = FunctionContext::new(pos_x, pos_y, pos_z);
                    #[cfg(target_arch = "x86_64")]
                    let state_opt = if use_avx512 {
                        unsafe { a.compute_substance_avx512_generic(ctx, d as f64, &mut host) }
                    } else if use_avx2 {
                        unsafe { a.compute_substance_avx2_generic(ctx, d as f64, &mut host) }
                    } else {
                        a.compute_substance_scalar_generic(ctx, d as f64, &mut host)
                    };
                    #[cfg(not(target_arch = "x86_64"))]
                    let state_opt = a.compute_substance_scalar_generic(ctx, d as f64, &mut host);
                    let schedule = a.should_schedule_fluid_update();
                    let state = state_opt.unwrap_or(default_block);
                    if state != air {
                        let lz = (pos_z & 15) as usize;
                        out.section_mut(sec_idx)[y_off | (lz << 4) | lx] = state.0;
                        let col = lx + (lz << 4);
                        let (not_air, blocks_motion, has_fluid) = if state == default_block {
                            (default_not_air, default_blocks_motion, default_has_fluid)
                        } else {
                            let ph = state.physics();
                            (!state.is_air(), ph.blocks_motion, ph.has_fluid)
                        };
                        crate::chunk::heightmap_update(
                            &mut out.world_surface_wg[col],
                            min_y,
                            pos_y,
                            not_air,
                        );
                        crate::chunk::heightmap_update(
                            &mut out.ocean_floor_wg[col],
                            min_y,
                            pos_y,
                            blocks_motion,
                        );
                        if schedule && has_fluid {
                            out.post_processing.push((pos_x, pos_y, pos_z));
                        }
                    }
                }
            }
        }
        host.interp.in_cell_y = 0;
        host.interp.in_cell_x = w - 1;
        host.interp.in_cell_z = w - 1;
        host.interp.cell_index = vals_len - 1;
        host.interp.interpolation_counter = base_counter + vals_len as i64;
        self.last_density = last_d;
        if last_d > 0.0 || cell_base_y > air_cutoff_y {
            a.clear_should_schedule();
        }
        true
    }
}

fn eval_fn_parts(
    interp: &mut NoiseInterp,
    fns: &[WrappedFn],
    fn_i: usize,
    idx: u32,
    ctx: FunctionContext,
) -> f32 {
    let w = &fns[fn_i];
    eval_wrapped(interp, &w.df, &w.wraps, idx, ctx)
}

fn prelim_eval(
    interp: &mut NoiseInterp,
    prelim_df: &DensityFunction,
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<&crate::random_state::OverworldAotNoises>,
    qx: i32,
    qz: i32,
) -> i32 {
    #[cfg(feature = "vanilla-aot")]
    if interp.blend.is_none() {
        if let Some(aot) = aot_overworld {
            return mth::floor_f32(worldgen_vanilla_aot::eval_overworld_preliminary_surface_level(
                aot, qx, qz,
            ));
        }
    }
    // The aquifer's `surface_level` is the raw `preliminary_surface_level` input,
    // not the `interpolated` wrapper (`aquifers.surface_level`, `Aquifer`).
    // `compute_volume` strips the `interpolated` node (`eval_volume`), so this is the
    // raw point sample that `Mth.floor(sampleValue(...))` takes there. The chunk's blend
    // applies (the preliminary surface is a sampler of the same context, NoiseChunk).
    let view = interp.blend.as_deref().map(BlendView);
    let blend = view.as_ref().map(|v| v as &dyn BlendSamples);
    mth::floor_f32(prelim_df.compute_volume_with(FunctionContext::new(qx, 0, qz), blend))
}

/// The blend of one chunk as the density trees read it (`density::BlendSamples`).
struct BlendView<'a>(&'a BlendState);

impl BlendSamples for BlendView<'_> {
    fn alpha(&self, x: i32, z: i32) -> f32 {
        self.0.output.alpha(&self.0.blender, x, z)
    }

    fn offset(&self, x: i32, z: i32) -> f32 {
        self.0.output.offset(&self.0.blender, x, z)
    }

    fn density(&self, x: i32, y: i32, z: i32, input: f32) -> f32 {
        self.0.blender.blend_density(x, y, z, input)
    }
}

/// Entries before the shared `prelim_cache` is cleared. The values are pure,
/// so a clear only costs recomputation.
const PRELIM_CACHE_CAP: usize = 1 << 18;

/// `NoiseChunk.preliminarySurfaceLevel` (`NoiseChunk`) through
/// the two-level cache. The chunk's own map is checked first without a lock.
/// Then the shared map is checked under one short lock. A miss computes
/// `prelim_eval` with no lock held and inserts under one lock. Every hit is
/// copied into the chunk's own map.
fn prelim_cached(
    interp: &mut NoiseInterp,
    shared: &parking_lot::Mutex<FxHashMap<i64, i32>>,
    prelim_df: &DensityFunction,
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<&crate::random_state::OverworldAotNoises>,
    qx: i32,
    qz: i32,
) -> i32 {
    let key = column_as_long(qx, qz);
    if let Some(&v) = interp.prelim_local.get(&key) {
        return v;
    }
    let cached = shared.lock().get(&key).copied();
    let v = match cached {
        Some(v) => v,
        None => {
            let v = prelim_eval(
                interp,
                prelim_df,
                #[cfg(feature = "vanilla-aot")]
                aot_overworld,
                qx,
                qz,
            );
            let mut map = shared.lock();
            if map.len() >= PRELIM_CACHE_CAP {
                map.clear();
            }
            map.insert(key, v);
            v
        }
    };
    interp.prelim_local.insert(key, v);
    v
}

struct AquiferHost<'a> {
    interp: &'a mut NoiseInterp,
    fns: &'a [WrappedFn],
    barrier: (usize, u32),
    flood: (usize, u32),
    spread: (usize, u32),
    lava: (usize, u32),
    direct: [Option<(usize, u32, f64, f64)>; 4],
    prelim_df: &'a DensityFunction,
    #[cfg(feature = "vanilla-aot")]
    aot_overworld: Option<&'a crate::random_state::OverworldAotNoises>,
    prelim_cache: &'a std::sync::Arc<parking_lot::Mutex<FxHashMap<i64, i32>>>,
}

impl AquiferSampler for AquiferHost<'_> {
    #[inline(always)]
    fn eval(&mut self, which: AquiferNoise, ctx: FunctionContext) -> f32 {
        let ch = match which {
            AquiferNoise::Barrier => 0,
            AquiferNoise::Floodedness => 1,
            AquiferNoise::Spread => 2,
            AquiferNoise::Lava => 3,
        };
        if let Some((fn_i, noise_idx, xz_scale, y_scale)) = self.direct[ch] {
            return self.fns[fn_i].df.noise_stack(noise_idx).get(
                ctx.x as f64 * xz_scale,
                ctx.y as f64 * y_scale,
                ctx.z as f64 * xz_scale,
            );
        }
        let (fn_i, idx) = match which {
            AquiferNoise::Barrier => self.barrier,
            AquiferNoise::Floodedness => self.flood,
            AquiferNoise::Spread => self.spread,
            AquiferNoise::Lava => self.lava,
        };
        eval_fn_parts(self.interp, self.fns, fn_i, idx, ctx)
    }

    fn prelim(&mut self, x: i32, z: i32) -> i32 {
        let qx = (x >> 2) << 2;
        let qz = (z >> 2) << 2;
        prelim_cached(
            self.interp,
            self.prelim_cache,
            self.prelim_df,
            #[cfg(feature = "vanilla-aot")]
            self.aot_overworld,
            qx,
            qz,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolation_reuses_corner_cell_and_addition_buffers() {
        let rs = RandomState::create("minecraft:overworld", 332303982);
        let mut noise = NoiseChunk::new(
            &rs, -1, 0, -64, 384, 4, 8, false,
            FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
        );
        let slices: Vec<_> = noise.interp.interpolators.iter()
            .map(|i| (i.slice0.as_ptr(), i.slice1.as_ptr())).collect();
        let cell = noise.interp.cell_caches[noise.full_cache].values.as_ptr();
        noise.initialize_for_first_cell_x();
        for x in 0..4 {
            noise.advance_cell_x(x);
            for y in 0..48 {
                noise.select_cell_yz(y, 2);
                assert_eq!(noise.interp.cell_caches[noise.full_cache].values.as_ptr(), cell);
            }
        }
        assert!(!slices.is_empty());
        for (i, (before0, before1)) in noise.interp.interpolators.iter().zip(slices) {
            assert_eq!((i.slice0.as_ptr(), i.slice1.as_ptr()), (before0, before1));
        }
        noise.stop_interpolation();

        let named = FxHashMap::default();
        let params = FxHashMap::default();
        let mut compiler = crate::density::Compiler::new(&named, &params, 0, false, rs.positional);
        let gradient = |axis| serde_json::json!({"type": "minecraft:gradient", "axis": axis,
            "from_coordinate": -64, "to_coordinate": 320, "from_value": -1.0, "to_value": 1.0});
        let root = compiler.compile_value(&serde_json::json!({
            "type": "minecraft:cache", "input": {
                "type": "minecraft:add", "left": gradient("x"), "right": {
                    "type": "minecraft:add", "left": gradient("z"), "right": gradient("y")
                }
            }
        }));
        let f = wrap_df(&mut noise.interp, compiler.finish(root), 0);
        let WrapKind::CacheOnce(c) = f.wraps[root as usize] else { panic!("3D cache") };
        let mut out = [0.0; 49];
        let mut before = None;
        for x in [-16, -12, -8] {
            noise.interp.cell_start_block_x = x;
            noise.interp.cell_start_block_z = 0;
            noise.interp.in_cell_x = 0;
            noise.interp.in_cell_z = 0;
            noise.interp.array_interpolation_counter += 1;
            fill_wrapped(&mut noise.interp, &f.df, &f.wraps, root, &mut out);
            for (i, v) in out.iter().enumerate() {
                let ctx = FunctionContext::new(x, -64 + i as i32 * 8, 0);
                assert_eq!(v.to_bits(), f.df.compute(ctx).to_bits());
            }
            let pool = &noise.interp.add_scratch;
            assert!(pool.len() >= 2, "both live RHS buffers must return to the pool");
            let reuse = (
                pool[pool.len() - 1].as_ptr(),
                pool[pool.len() - 2].as_ptr(),
                noise.interp.cache_once[c as usize].last_array.as_ptr(),
            );
            // The two scratch entries may swap their stack positions as nested fills return.
            let mut rhs = [reuse.0, reuse.1];
            rhs.sort_unstable();
            assert_eq!(*before.get_or_insert((rhs, reuse.2)), (rhs, reuse.2));
        }
    }

    #[test]
    fn buffered_interpolation_preserves_every_cell_value_bit() {
        // Compare the source-shaped fill against the old random-access
        // accumulation, including signed zero and large cancellation.
        for (width, height) in [(4, 8), (8, 4), (4, 12)] {
            for corners in [
                [0.0, -0.0, -0.0, 0.0, 0.0, -0.0, 0.0, -0.0],
                [1.0, -1.0, 0.1, -0.1, 1.0e10, -1.0e10, 0.3, -0.3],
                [0.1234567, -0.7654321, 0.3456789, 0.9876543, -0.5555555, 0.1111111, 0.7777777, -0.9999999],
            ] {
                let mut ip = NoiseInterpolator {
                    fn_i: 0, inner: 0, slice0: Vec::new(), slice1: Vec::new(),
                    noise000: corners[0], noise001: corners[1],
                    noise100: corners[2], noise101: corners[3],
                    noise010: corners[4], noise011: corners[5],
                    noise110: corners[6], noise111: corners[7],
                    cell_values: vec![0.0; (width * width * height) as usize],
                };
                fill_interpolated_cell(&mut ip, width, height);
                for y in 0..height {
                    for x in 0..width {
                        for z in 0..width {
                            let expected = fill_cell_value(&ip, x, y, z, 1.0 / width as f32, 1.0 / height as f32);
                            let index = (((height - 1 - y) * width + x) * width + z) as usize;
                            assert_eq!(ip.cell_values[index].to_bits(), expected.to_bits(), "{width}/{height} {x}/{y}/{z}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn noise_uniform_y_columns_match_fresh_point_bits() {
        for seed in [0, 332303982] {
            let rs = RandomState::create("minecraft:overworld", seed);
            let mut noise = NoiseChunk::new(
                &rs, -1, 0, -64, 384, 4, 8, false,
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            );
            for field in ["temperature", "vegetation", "continents", "erosion", "ridges"] {
                let df = rs.router_field(field).clone();
                let wrapped = wrap_df(&mut noise.interp, df.clone(), 0);
                assert!(matches!(wrapped.wraps[wrapped.root as usize], WrapKind::UniformY(_)));
                for (x, z) in [(-16, 0), (0, 16), (-16, 0), (12, -4)] {
                    noise.interp.cell_start_block_x = x;
                    noise.interp.cell_start_block_z = z;
                    noise.interp.in_cell_x = 0;
                    noise.interp.in_cell_z = 0;
                    let mut values = [0.0; 49];
                    fill_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, wrapped.root, &mut values);
                    for (index, value) in values.into_iter().enumerate() {
                        let ctx = FunctionContext::new(x, -64 + index as i32 * 8, z);
                        assert_eq!(value.to_bits(), df.compute(ctx).to_bits(), "{field} @{seed} {ctx:?}");
                        assert_eq!(eval_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, wrapped.root, ctx).to_bits(),
                            value.to_bits());
                    }
                }
            }
        }
    }

    #[test]
    fn uniform_y_slice_does_not_reuse_an_unsliced_cache_point() {
        let rs = RandomState::create("minecraft:overworld", 0);
        let mut noise = NoiseChunk::new(
            &rs, -1, 0, -64, 384, 4, 8, false,
            FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
        );
        let empty = FxHashMap::default();
        let noises = FxHashMap::default();
        let mut compiler = crate::density::Compiler::new(&empty, &noises, 0, false, rs.positional);
        let root = compiler.compile_value(&serde_json::json!({
            "type": "minecraft:slice", "axis": "y", "coordinate": 17,
            "input": {"type": "minecraft:cache", "input": {
                "type": "minecraft:add",
                "left": {"type": "minecraft:gradient", "axis": "x",
                    "from_coordinate": -64, "to_coordinate": 64, "from_value": -1.0, "to_value": 1.0},
                "right": {"type": "minecraft:gradient", "axis": "y",
                    "from_coordinate": -64, "to_coordinate": 64, "from_value": -1.0, "to_value": 1.0}
            }}
        }));
        let df = compiler.finish(root);
        let wrapped = wrap_df(&mut noise.interp, df.clone(), 0);
        // Leave a valid but unsliced Y-array in the legacy cache first.
        // Sampling the Y=17 slice must not read its last array index.
        for (index, wrap) in wrapped.wraps.iter().enumerate() {
            if matches!(wrap, WrapKind::CacheOnce(_)) {
                let mut column = [0.0; 49];
                fill_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, index as u32, &mut column);
            }
        }
        for x in [-16, 0, 12, -16] {
            let ctx = FunctionContext::new(x, 80, 4);
            assert_eq!(eval_wrapped(&mut noise.interp, &wrapped.df, &wrapped.wraps, wrapped.root, ctx).to_bits(),
                df.compute(ctx).to_bits());
        }
    }

    #[test]
    fn cell_fill_matches_point_walk_bits() {
        let rs = RandomState::create("minecraft:overworld", 332303982);
        let make = || {
            NoiseChunk::new(
                &rs, -1, 0, -64, 384, 4, 8, false,
                FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
            )
        };
        let mut fast = make();
        let mut walk = make();
        assert!(fast.interp.cell_caches[fast.full_cache].fillable);
        walk.interp.cell_caches[walk.full_cache].fillable = false;
        fast.initialize_for_first_cell_x();
        walk.initialize_for_first_cell_x();
        for x in 0..4 {
            fast.advance_cell_x(x);
            walk.advance_cell_x(x);
            for z in 0..4 {
                for y in 0..48 {
                    fast.select_cell_yz(y, z);
                    walk.select_cell_yz(y, z);
                    let a = &fast.interp.cell_caches[fast.full_cache].values;
                    let b = &walk.interp.cell_caches[walk.full_cache].values;
                    assert!(
                        a.iter().zip(b).all(|(p, q)| p.to_bits() == q.to_bits()),
                        "cell ({x}, {y}, {z}) differs"
                    );
                }
            }
        }
    }

    #[cfg(feature = "vanilla-aot")]
    #[test]
    fn overworld_aot_matches_dynamic_interpreter_bit_for_bit() {
        for seed in [332303982i64, 20261127, -123456789] {
            let rs = RandomState::create("minecraft:overworld", seed);
            for (cx, cz) in [(0, 0), (-7, 13), (21, -9)] {
                let mut aot = NoiseChunk::new(
                    &rs, cx, cz, -64, 384, 4, 8, true,
                    FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
                );
                let mut dyn_nc = NoiseChunk::new(
                    &rs, cx, cz, -64, 384, 4, 8, true,
                    FluidPicker::new(63, BlockState::AIR), BlockState::AIR, None,
                );
                assert!(aot.aot_overworld.is_some());
                dyn_nc.aot_overworld = None;

                // Preliminary surface level parity across quart grid
                for z in (cz * 16 - 16..=cz * 16 + 32).step_by(4) {
                    for x in (cx * 16 - 16..=cx * 16 + 32).step_by(4) {
                        assert_eq!(
                            aot.preliminary_surface_level(x, z),
                            dyn_nc.preliminary_surface_level(x, z),
                            "prelim mismatch seed={seed} ({x},{z})"
                        );
                    }
                }

                // Full slice + cell parity across all 4x4x48 cells
                aot.initialize_for_first_cell_x();
                dyn_nc.initialize_for_first_cell_x();
                for x in 0..4 {
                    aot.advance_cell_x(x);
                    dyn_nc.advance_cell_x(x);
                    for i in 0..5 {
                        assert_eq!(
                            aot.interp.interpolators[i].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            dyn_nc.interp.interpolators[i].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            "slice0 mismatch seed={seed} chunk=({cx},{cz}) x={x} interp={i}"
                        );
                        assert_eq!(
                            aot.interp.interpolators[i].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            dyn_nc.interp.interpolators[i].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                            "slice1 mismatch seed={seed} chunk=({cx},{cz}) x={x} interp={i}"
                        );
                    }
                    for z in 0..4 {
                        for y in 0..48 {
                            aot.select_cell_yz(y, z);
                            dyn_nc.select_cell_yz(y, z);
                            let av = &aot.interp.cell_caches[aot.full_cache].values;
                            let dv = &dyn_nc.interp.cell_caches[dyn_nc.full_cache].values;
                            for k in 0..av.len() {
                                assert_eq!(
                                    av[k].to_bits(),
                                    dv[k].to_bits(),
                                    "cell mismatch seed={seed} chunk=({cx},{cz}) cell=({x},{y},{z}) k={k}: aot={} dyn={}",
                                    av[k], dv[k]
                                );
                            }
                        }
                    }
                    aot.swap_slices();
                    dyn_nc.swap_slices();
                }
                aot.stop_interpolation();
                dyn_nc.stop_interpolation();
            }
        }
    }

    #[cfg(feature = "vanilla-aot")]
    #[test]
    fn nether_aot_matches_dynamic_interpreter_bit_for_bit() {
        use crate::structure::beardifier::{Beardifier, Rigid};
        use crate::structure::bounding_box::BoundingBox;
        use crate::structure::TerrainAdjustment;

        for seed in [332303982i64, 20261127, -123456789] {
            let rs = RandomState::create("minecraft:nether", seed);
            for (cx, cz, with_beard) in [(0, 0, false), (-7, 13, false), (21, -9, true)] {
                let beard = with_beard.then(|| {
                    let b = BoundingBox::new(cx * 16 + 2, 48, cz * 16 + 2, cx * 16 + 13, 64, cz * 16 + 13);
                    std::sync::Arc::new(Beardifier::from_parts(
                        vec![Rigid {
                            box_: b,
                            terrain_adjustment: TerrainAdjustment::BeardThin,
                            ground_level_delta: 0,
                        }],
                        Vec::new(),
                        Some(b.inflated_by(12)),
                    ))
                });
                let mut aot = NoiseChunk::new(
                    &rs, cx, cz, 0, 128, 4, 8, false,
                    FluidPicker::new(32, BlockState::AIR), BlockState::AIR, beard.clone(),
                );
                let mut dyn_nc = NoiseChunk::new(
                    &rs, cx, cz, 0, 128, 4, 8, false,
                    FluidPicker::new(32, BlockState::AIR), BlockState::AIR, beard,
                );
                assert!(aot.aot_nether.is_some());
                assert!(aot.aot_overworld.is_none());
                dyn_nc.aot_nether = None;

                aot.initialize_for_first_cell_x();
                dyn_nc.initialize_for_first_cell_x();
                for x in 0..4 {
                    aot.advance_cell_x(x);
                    dyn_nc.advance_cell_x(x);
                    assert_eq!(
                        aot.interp.interpolators[0].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        dyn_nc.interp.interpolators[0].slice0.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "nether slice0 mismatch seed={seed} chunk=({cx},{cz}) x={x}"
                    );
                    assert_eq!(
                        aot.interp.interpolators[0].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        dyn_nc.interp.interpolators[0].slice1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "nether slice1 mismatch seed={seed} chunk=({cx},{cz}) x={x}"
                    );
                    for z in 0..4 {
                        for y in 0..16 {
                            aot.select_cell_yz(y, z);
                            dyn_nc.select_cell_yz(y, z);
                            let av = &aot.interp.cell_caches[aot.full_cache].values;
                            let dv = &dyn_nc.interp.cell_caches[dyn_nc.full_cache].values;
                            for k in 0..av.len() {
                                assert_eq!(
                                    av[k].to_bits(),
                                    dv[k].to_bits(),
                                    "nether cell mismatch seed={seed} chunk=({cx},{cz}) cell=({x},{y},{z}) k={k}: aot={} dyn={}",
                                    av[k], dv[k]
                                );
                            }
                        }
                    }
                    aot.swap_slices();
                    dyn_nc.swap_slices();
                }
                aot.stop_interpolation();
                dyn_nc.stop_interpolation();
            }
        }
    }

}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn fill_overworld_final_slice_avx512(
    aot: &crate::random_state::OverworldAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    let wrapped = crate::random_state::OverworldAotNoisesAvx512(aot);
    worldgen_vanilla_aot::fill_overworld_final_slice(
        &wrapped, x, z, y_start, y_step, out0, out1, out2, out3, out4,
    );
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn fill_overworld_final_slice_avx2(
    aot: &crate::random_state::OverworldAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    let wrapped = crate::random_state::OverworldAotNoisesAvx2(aot);
    worldgen_vanilla_aot::fill_overworld_final_slice(
        &wrapped, x, z, y_start, y_step, out0, out1, out2, out3, out4,
    );
}

#[cfg(feature = "vanilla-aot")]
#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_overworld_final_slice_dispatch(
    aot: &crate::random_state::OverworldAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
    out1: &mut [f32],
    out2: &mut [f32],
    out3: &mut [f32],
    out4: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe {
                fill_overworld_final_slice_avx512(
                    aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
                );
            }
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe {
                fill_overworld_final_slice_avx2(
                    aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
                );
            }
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe {
                fill_overworld_final_slice_avx2(
                    aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
                );
            }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::OverworldAotNoisesNeon(aot);
        worldgen_vanilla_aot::fill_overworld_final_slice(
            &wrapped, x, z, y_start, y_step, out0, out1, out2, out3, out4,
        );
        return;
    }
    #[allow(unreachable_code)]
    worldgen_vanilla_aot::fill_overworld_final_slice(
        aot, x, z, y_start, y_step, out0, out1, out2, out3, out4,
    );
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn fill_nether_final_slice_avx512(
    aot: &crate::random_state::NetherAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
) {
    let wrapped = crate::random_state::NetherAotNoisesAvx512(aot);
    worldgen_vanilla_aot::fill_nether_final_slice(&wrapped, x, z, y_start, y_step, out0);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_nether_final_slice_avx2(
    aot: &crate::random_state::NetherAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
) {
    let wrapped = crate::random_state::NetherAotNoisesAvx2(aot);
    worldgen_vanilla_aot::fill_nether_final_slice(&wrapped, x, z, y_start, y_step, out0);
}

#[cfg(feature = "vanilla-aot")]
#[inline]
fn fill_nether_final_slice_dispatch(
    aot: &crate::random_state::NetherAotNoises,
    x: i32,
    z: i32,
    y_start: i32,
    y_step: i32,
    out0: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_nether_final_slice_avx512(aot, x, z, y_start, y_step, out0) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_nether_final_slice_avx2(aot, x, z, y_start, y_step, out0) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { fill_nether_final_slice_avx2(aot, x, z, y_start, y_step, out0) };
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let wrapped = crate::random_state::NetherAotNoisesNeon(aot);
        worldgen_vanilla_aot::fill_nether_final_slice(&wrapped, x, z, y_start, y_step, out0);
        return;
    }
    #[allow(unreachable_code)]
    worldgen_vanilla_aot::fill_nether_final_slice(aot, x, z, y_start, y_step, out0);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn fill_overworld_final_cell_no_beardifier_avx512(
    i0: &[f32],
    i1: &[f32],
    i2: &[f32],
    i3: &[f32],
    i4: &[f32],
    out: &mut [f32],
) {
    worldgen_vanilla_aot::fill_overworld_final_cell_no_beardifier(i0, i1, i2, i3, i4, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_overworld_final_cell_no_beardifier_avx2(
    i0: &[f32],
    i1: &[f32],
    i2: &[f32],
    i3: &[f32],
    i4: &[f32],
    out: &mut [f32],
) {
    worldgen_vanilla_aot::fill_overworld_final_cell_no_beardifier(i0, i1, i2, i3, i4, out);
}

#[cfg(feature = "vanilla-aot")]
#[inline]
fn fill_overworld_final_cell_no_beardifier_dispatch(
    i0: &[f32],
    i1: &[f32],
    i2: &[f32],
    i3: &[f32],
    i4: &[f32],
    out: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_overworld_final_cell_no_beardifier_avx512(i0, i1, i2, i3, i4, out) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_overworld_final_cell_no_beardifier_avx2(i0, i1, i2, i3, i4, out) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { fill_overworld_final_cell_no_beardifier_avx2(i0, i1, i2, i3, i4, out) };
            return;
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    worldgen_vanilla_aot::fill_overworld_final_cell_no_beardifier(i0, i1, i2, i3, i4, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq,avx2")]
unsafe fn fill_nether_final_cell_no_beardifier_avx512(i0: &[f32], out: &mut [f32]) {
    worldgen_vanilla_aot::fill_nether_final_cell_no_beardifier(i0, out);
}

#[cfg(all(target_arch = "x86_64", feature = "vanilla-aot"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_nether_final_cell_no_beardifier_avx2(i0: &[f32], out: &mut [f32]) {
    worldgen_vanilla_aot::fill_nether_final_cell_no_beardifier(i0, out);
}

#[cfg(feature = "vanilla-aot")]
#[inline]
fn fill_nether_final_cell_no_beardifier_dispatch(i0: &[f32], out: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::has_fast_avx512() {
            unsafe { fill_nether_final_cell_no_beardifier_avx512(i0, out) };
            return;
        }
        #[cfg(target_feature = "avx2")]
        {
            unsafe { fill_nether_final_cell_no_beardifier_avx2(i0, out) };
            return;
        }
        #[cfg(not(target_feature = "avx2"))]
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe { fill_nether_final_cell_no_beardifier_avx2(i0, out) };
            return;
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "avx2")))]
    worldgen_vanilla_aot::fill_nether_final_cell_no_beardifier(i0, out);
}
