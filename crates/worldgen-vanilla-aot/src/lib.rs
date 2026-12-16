//! Ahead-of-time transpiled vanilla 26.3 Overworld and Nether density evaluators.
//!
//! Leaf crate with zero runtime dependencies. Compiled once from the embedded
//! vanilla Overworld JSON assets and cached by Cargo across all edits to
//! `crates/worldgen`, `crates/world`, and `crates/server`.

use std::collections::HashMap;

/// Runtime noise oracle supplied by `mc-worldgen`'s `RandomState`.
pub trait OverworldNoises {
    /// Column-hoisted state for a single 3D `NoiseStack` at fixed `(x, z)`.
    type Col;
    /// Column-hoisted state for `old_blended_noise` at fixed `(x, z)`.
    type BlendedCol;

    /// Point sample `NoiseStack::get(x, y, z)`.
    fn noise(&self, id: usize, x: f64, y: f64, z: f64) -> f32;

    /// Prepare column-hoisted Perlin state for `NoiseStack` `id` at scaled `(x, z)`.
    fn prepare_col(&self, id: usize, x: f64, z: f64) -> Self::Col;

    /// Sample `NoiseStack` `id` at scaled `y` using column-hoisted state.
    fn sample_col(&self, id: usize, col: &Self::Col, y: f64) -> f32;

    /// Batch sample `NoiseStack` `id` at scaled `(x, z)` for `y = (y_start + i * y_step) * y_scale`.
    fn noise_column(
        &self,
        id: usize,
        x: f64,
        z: f64,
        y_start: i32,
        y_step: i32,
        y_scale: f64,
        out: &mut [f32],
    );

    /// Prepare column-hoisted state for `overworld/base_3d_noise` (`old_blended_noise`).
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol;

    /// Sample `old_blended_noise` at block `y` using column-hoisted state.
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32;
}

#[inline(always)]
fn clamp_f32(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

#[inline(always)]
fn lerp_f32(alpha: f32, p0: f32, p1: f32) -> f32 {
    p0 + alpha * (p1 - p0)
}

#[inline(always)]
fn floor_f32(v: f32) -> i32 {
    let i = v as i32;
    if i != i32::MIN && (i as f32) > v {
        i - 1
    } else {
        i
    }
}

#[inline(always)]
fn squeeze_f32(input: f32) -> f32 {
    let clamped = input.clamp(-1.0, 1.0);
    clamped / 2.0 - clamped * clamped * clamped / 24.0
}

/// Runtime noise oracle supplied by `mc-worldgen`'s `RandomState` for Nether.
pub trait NetherNoises {
    /// Column-hoisted state for `nether/base_3d_noise` (`old_blended_noise`).
    type BlendedCol;

    /// Prepare column-hoisted state for `nether/base_3d_noise` (`old_blended_noise`).
    fn prepare_blended_col(&self, x: i32, z: i32) -> Self::BlendedCol;

    /// Sample `old_blended_noise` at block `y` using column-hoisted state.
    fn sample_blended_col(&self, col: &mut Self::BlendedCol, y: i32) -> f32;
}

include!(concat!(env!("OUT_DIR"), "/overworld_aot.rs"));
include!(concat!(env!("OUT_DIR"), "/nether_aot.rs"));

// ---------------------------------------------------------------------------
// Vanilla 26.3 Overworld ore-vein point samplers (Target C)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OreVeinKind {
    Toggle,
    Mask,
    CopperDensity,
    IronDensity,
    Richness,
    Gap,
}

type Pos = (i32, i32, i32);
type LerpMemo = (Pos, [f32; 4], f32, f32);

/// Dense (4, 8) corner grid matching `crates/worldgen/src/density_sampler.rs::CornerGrid`.
#[derive(Clone, Debug)]
struct CornerGrid4x8 {
    origin: Pos,
    size: [usize; 3],
    values: Vec<f32>,
    overflow: HashMap<Pos, f32>,
}

impl CornerGrid4x8 {
    fn new() -> Self {
        Self {
            origin: (0, 0, 0),
            size: [0; 3],
            values: Vec::new(),
            overflow: HashMap::new(),
        }
    }

    fn reset(&mut self, min: Pos, height: i32) {
        self.origin = (min.0 & !3, min.1 & !7, min.2 & !3);
        self.size = [
            (((min.0 & 3) as usize + 15) >> 2) + 2,
            (((min.1 & 7) as usize + height.saturating_sub(1).max(0) as usize) >> 3) + 2,
            (((min.2 & 3) as usize + 15) >> 2) + 2,
        ];
        self.values.clear();
        self.overflow.clear();
    }

    #[inline(always)]
    fn index(&self, p: Pos) -> Option<usize> {
        let dx = p.0.checked_sub(self.origin.0)?;
        let dy = p.1.checked_sub(self.origin.1)?;
        let dz = p.2.checked_sub(self.origin.2)?;
        if (dx | dz) & 3 != 0 || dy & 7 != 0 {
            return None;
        }
        let (ix, iy, iz) = ((dx >> 2) as usize, (dy >> 3) as usize, (dz >> 2) as usize);
        let [nx, ny, nz] = self.size;
        (ix < nx && iy < ny && iz < nz).then(|| (iz * nx + ix) * ny + iy)
    }

    #[inline(always)]
    fn get_or_eval(&mut self, p: Pos, eval: impl FnOnce(Pos) -> f32) -> f32 {
        if let Some(i) = self.index(p) {
            if let Some(&v) = self.values.get(i) {
                if !v.is_nan() {
                    return v;
                }
            }
            let v = eval(p);
            if self.values.is_empty() {
                self.values.resize(self.size[0] * self.size[1] * self.size[2], f32::NAN);
            }
            self.values[i] = v;
            v
        } else if let Some(&v) = self.overflow.get(&p) {
            v
        } else {
            let v = eval(p);
            self.overflow.insert(p, v);
            v
        }
    }
}

#[derive(Clone, Debug)]
struct Interp4x8Cache {
    grid: CornerGrid4x8,
    lerps: Option<LerpMemo>,
}

impl Interp4x8Cache {
    fn new() -> Self {
        Self {
            grid: CornerGrid4x8::new(),
            lerps: None,
        }
    }

    fn reset(&mut self, origin: Pos, height: i32) {
        self.grid.reset(origin, height);
        self.lerps = None;
    }

    #[inline(always)]
    fn sample(&mut self, x: i32, y: i32, z: i32, mut eval_corner: impl FnMut(Pos) -> f32) -> f32 {
        let (rx, ry, rz) = (x & 3, y & 7, z & 3);
        if (rx | ry | rz) == 0 {
            return self.grid.get_or_eval((x, y, z), eval_corner);
        }
        let (x0, y0, z0) = (x - rx, y - ry, z - rz);
        let key = (x, y0, z0);
        let [v00, v10, v01, v11] = match self.lerps {
            Some((old, vals, _, _)) if old == key => vals,
            _ => {
                let ax = rx as f32 * 0.25f32;
                let c000 = self.grid.get_or_eval((x0, y0, z0), &mut eval_corner);
                let c100 = self.grid.get_or_eval((x0 + 4, y0, z0), &mut eval_corner);
                let c010 = self.grid.get_or_eval((x0, y0 + 8, z0), &mut eval_corner);
                let c110 = self.grid.get_or_eval((x0 + 4, y0 + 8, z0), &mut eval_corner);
                let c001 = self.grid.get_or_eval((x0, y0, z0 + 4), &mut eval_corner);
                let c101 = self.grid.get_or_eval((x0 + 4, y0, z0 + 4), &mut eval_corner);
                let c011 = self.grid.get_or_eval((x0, y0 + 8, z0 + 4), &mut eval_corner);
                let c111 = self.grid.get_or_eval((x0 + 4, y0 + 8, z0 + 4), &mut eval_corner);
                let vals = [
                    lerp_f32(ax, c000, c100),
                    lerp_f32(ax, c010, c110),
                    lerp_f32(ax, c001, c101),
                    lerp_f32(ax, c011, c111),
                ];
                let lo = vals[0].min(vals[1]).min(vals[2].min(vals[3]));
                let hi = vals[0].max(vals[1]).max(vals[2].max(vals[3]));
                self.lerps = Some((key, vals, lo, hi));
                vals
            }
        };
        let ay = ry as f32 * 0.125f32;
        let az = rz as f32 * 0.25f32;
        lerp_f32(az, lerp_f32(ay, v00, v10), lerp_f32(ay, v01, v11))
    }

    /// Returns `Some((lo, hi))` conservative bounds for the cached `(x, y0, z0)` slice
    /// when `(x, y, z)` is inside it, allowing callers to skip trilinear interpolation
    /// when the entire slice is strictly below/above a threshold.
    #[inline(always)]
    fn cached_slice_bounds(&self, x: i32, y: i32, z: i32) -> Option<(f32, f32)> {
        let (rx, ry, rz) = (x & 3, y & 7, z & 3);
        if (rx | ry | rz) == 0 {
            return None;
        }
        let key = (x, y - ry, z - rz);
        match self.lerps {
            Some((old, _, lo, hi)) if old == key => Some((lo, hi)),
            _ => None,
        }
    }
}

/// Chunk-local AOT sampler for vanilla Overworld `ore_vein/*` functions.
/// Matches `PointDensitySampler::for_surface` bit-for-bit with zero AST dispatch.
#[derive(Clone, Debug)]
pub struct OreVeinAotSampler {
    kind: OreVeinKind,
    toggle_interp: Interp4x8Cache,
    vein_a_interp: Interp4x8Cache,
    vein_b_interp: Interp4x8Cache,
    last_toggle: Option<(Pos, f32)>,
    last_mask: Option<(Pos, f32)>,
}

impl OreVeinAotSampler {
    pub fn new(kind: OreVeinKind) -> Self {
        Self {
            kind,
            toggle_interp: Interp4x8Cache::new(),
            vein_a_interp: Interp4x8Cache::new(),
            vein_b_interp: Interp4x8Cache::new(),
            last_toggle: None,
            last_mask: None,
        }
    }

    pub fn reset(&mut self, origin: Pos, height: i32) {
        self.toggle_interp.reset(origin, height);
        self.vein_a_interp.reset(origin, height);
        self.vein_b_interp.reset(origin, height);
        self.last_toggle = None;
        self.last_mask = None;
    }

    /// Conservative check whether ANY block in the 8-block Y cell `[y0, y0 + 8)`
    /// (`y0 = y & !7`) at `(x, z)` can produce a positive ore-vein density.
    ///
    /// Mirrors `RuntimeOreVeinFast::cell_can_have_vein` (`EG6`) for vanilla
    /// Overworld `CopperDensity` and `IronDensity`; returns `None` for other kinds.
    /// Returns `Some(false)` only when guaranteed negative for all 8 Y levels.
    #[inline]
    pub fn cell_can_have_vein<N: OverworldNoises>(
        &mut self,
        noises: &N,
        x: i32,
        y0: i32,
        z: i32,
    ) -> Option<bool> {
        debug_assert_eq!(y0 & 7, 0);
        let (is_iron, y_min, y_max) = match self.kind {
            OreVeinKind::CopperDensity => (false, 0.0f32, 50.0f32),
            OreVeinKind::IronDensity => (true, -60.0f32, -8.0f32),
            _ => return None,
        };
        let y_lo_f = y0.clamp(-4064, 4062) as f32;
        let y_hi_f = (y0 + 7).clamp(-4064, 4062) as f32;
        if y_hi_f < y_min || y_lo_f >= y_max {
            return Some(false);
        }
        let z0 = z & !3;
        let key = (x, y0, z0);
        let (lo, hi) = match self.toggle_interp.lerps {
            Some((old, _, lo, hi)) if old == key => (lo, hi),
            _ => {
                // Force-populate `toggle_interp.lerps` via `y0 + 1` (guaranteed non-corner
                // because `y0 & 7 == 0`, so all 4 X-interpolated edges for `[y0, y0 + 8)` are cached).
                let _ = self.sample_toggle(noises, x, y0 + 1, z);
                match self.toggle_interp.lerps {
                    Some((old, _, lo, hi)) if old == key => (lo, hi),
                    _ => return Some(true),
                }
            }
        };
        Some(if !is_iron { hi >= 0.399f32 } else { lo <= -0.399f32 })
    }

    #[inline(always)]
    fn sample_toggle<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        let pos = (x, y, z);
        if let Some((k, v)) = self.last_toggle {
            if k == pos && !v.is_nan() {
                return v;
            }
        }
        let v = self.toggle_interp.sample(x, y, z, |(cx, cy, cz)| {
            let yf = cy.clamp(-4064, 4062) as f32;
            if yf >= -64.0f32 && yf < 57.0f32 {
                noises.noise(NOISE_ORE_VEININESS, cx as f64 * 1.5, cy as f64 * 1.5, cz as f64 * 1.5)
            } else {
                0.0f32
            }
        });
        self.last_toggle = Some((pos, v));
        v
    }

    #[inline(always)]
    fn sample_vein_a<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        self.vein_a_interp.sample(x, y, z, |(cx, cy, cz)| {
            let yf = cy.clamp(-4064, 4062) as f32;
            if yf >= -64.0f32 && yf < 57.0f32 {
                noises.noise(NOISE_ORE_VEIN_A, cx as f64 * 4.0, cy as f64 * 4.0, cz as f64 * 4.0)
            } else {
                1.0f32
            }
        })
    }

    #[inline(always)]
    fn sample_vein_b<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        self.vein_b_interp.sample(x, y, z, |(cx, cy, cz)| {
            let yf = cy.clamp(-4064, 4062) as f32;
            if yf >= -64.0f32 && yf < 57.0f32 {
                noises.noise(NOISE_ORE_VEIN_B, cx as f64 * 4.0, cy as f64 * 4.0, cz as f64 * 4.0)
            } else {
                1.0f32
            }
        })
    }

    #[inline(always)]
    fn sample_mask<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        let pos = (x, y, z);
        if let Some((k, v)) = self.last_mask {
            if k == pos && !v.is_nan() {
                return v;
            }
        }
        let t = self.sample_toggle(noises, x, y, z);
        let v = if t >= -0.4f32 && t < 0.4f32 {
            -1.0f32
        } else {
            let a = self.sample_vein_a(noises, x, y, z).abs();
            let b = self.sample_vein_b(noises, x, y, z).abs();
            0.08f32 - a.max(b)
        };
        self.last_mask = Some((pos, v));
        v
    }

    #[inline]
    pub fn sample<N: OverworldNoises>(&mut self, noises: &N, x: i32, y: i32, z: i32) -> f32 {
        match self.kind {
            OreVeinKind::Toggle => self.sample_toggle(noises, x, y, z),
            OreVeinKind::Mask => self.sample_mask(noises, x, y, z),
            OreVeinKind::CopperDensity => {
                let yf = y.clamp(-4064, 4062) as f32;
                if !(yf >= 0.0f32 && yf < 50.0f32) {
                    return -1.0f32;
                }
                if let Some((_, hi)) = self.toggle_interp.cached_slice_bounds(x, y, z) {
                    if hi < 0.399f32 {
                        return -1.0f32;
                    }
                }
                let t = self.sample_toggle(noises, x, y, z);
                let edge = clamp_f32((50.0f32 - yf).min(yf - 0.0f32), 0.0f32, 20.0f32);
                let mul = if edge == 0.0f32 { 0.0f32 } else { edge * 0.01f32 };
                let score = (t - 0.4f32) + (mul + -0.2f32);
                if !(score >= 0.0f32 && score < 1_000_000.0f32) {
                    return -1.0f32;
                }
                // score >= 0.0 already guarantees t >= 0.4 (outside [-0.4, 0.4)),
                // and if |vein_a| > 0.08 then 0.08 - max(|a|, |b|) < 0.0 without touching vein_b.
                let a = self.sample_vein_a(noises, x, y, z).abs();
                if 0.08f32 - a < 0.0f32 {
                    return -1.0f32;
                }
                let b = self.sample_vein_b(noises, x, y, z).abs();
                let m = 0.08f32 - a.max(b);
                if m >= 0.0f32 && m < 1_000_000.0f32 {
                    0.7f32
                } else {
                    -1.0f32
                }
            }
            OreVeinKind::IronDensity => {
                let yf = y.clamp(-4064, 4062) as f32;
                if !(yf >= -60.0f32 && yf < -8.0f32) {
                    return -1.0f32;
                }
                if let Some((lo, _)) = self.toggle_interp.cached_slice_bounds(x, y, z) {
                    if lo > -0.399f32 {
                        return -1.0f32;
                    }
                }
                let t = self.sample_toggle(noises, x, y, z);
                let edge = clamp_f32((-8.0f32 - yf).min(yf - -60.0f32), 0.0f32, 20.0f32);
                let mul = if edge == 0.0f32 { 0.0f32 } else { edge * 0.01f32 };
                let score = (-t - 0.4f32) + (mul + -0.2f32);
                if !(score >= 0.0f32 && score < 1_000_000.0f32) {
                    return -1.0f32;
                }
                let a = self.sample_vein_a(noises, x, y, z).abs();
                if 0.08f32 - a < 0.0f32 {
                    return -1.0f32;
                }
                let b = self.sample_vein_b(noises, x, y, z).abs();
                let m = 0.08f32 - a.max(b);
                if m >= 0.0f32 && m < 1_000_000.0f32 {
                    0.7f32
                } else {
                    -1.0f32
                }
            }
            OreVeinKind::Richness => {
                let c = clamp_f32(self.sample_toggle(noises, x, y, z).abs(), 0.4f32, 0.6f32);
                let p = if c == 0.0f32 { 0.0f32 } else { c * 1.0f32 };
                p + -0.3f32
            }
            OreVeinKind::Gap => {
                -0.3f32 - noises.noise(NOISE_ORE_GAP, x as f64, y as f64, z as f64)
            }
        }
    }
}
