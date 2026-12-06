//!  ports,
//! `CarvingMask`, and the 26.3 two-pass carve in
//! `NoiseBasedChunkGenerator.generateCarvers` / `applyCarvingMask`
//!
//! Pass one: every configured carver of every source chunk within 8 chunks only
//! marks a `CarvingMask` (`carveEllipsoid` → `CarverOutput.carve`); no block is
//! read or written. Pass two: `applyCarvingMask` walks the mask column by column,
//! top-down per contiguous run, skips `#minecraft:uncarvable` blocks (bedrock),
//! and replaces each remaining position with the aquifer substance (`null` keeps
//! the block). The 26.2 per-block `replaceable` list and the lava-level branch
//! are gone in 26.3.
//!
//! The carve pass runs on the SURFACE stage output.  Every block write goes
//! through `ProtoChunkSections::set_surface_block`, which updates both WG
//! heightmaps exactly like `ChunkAccess.setBlockState(..., false)`.

use mc_random::{RandomSource, WorldgenRandom};
use serde_json::Value;

use crate::biome_source::BiomeSource;
use crate::chunk::{BiomePaletteCache, ProtoChunkSections};
use crate::climate::Sampler;
use crate::mth;
use crate::noise_chunk::NoiseChunk;
use crate::random_state::RandomState;
use crate::surface_system::SurfaceSystem;

// ---------------------------------------------------------------- providers
// `util/valueproviders/{FloatProvider,IntProvider}` + `heightproviders/HeightProvider`
// + `levelgen/VerticalAnchor`.  Only the variants the vanilla carver JSONs use
// are implemented.

#[derive(Clone, Copy)]
pub enum VerticalAnchor {
    /// `VerticalAnchor.Absolute`.
    Absolute(i32),
    /// `VerticalAnchor.AboveBottom`.
    AboveBottom(i32),
    /// `VerticalAnchor.BelowTop`.
    BelowTop(i32),
    /// `VerticalAnchor.RelativeToSeaLevel`.
    RelativeToSeaLevel(i32),
}

impl VerticalAnchor {
    /// `VerticalAnchor.resolveY` (for
    /// `seaLevel() + offset`).
    fn resolve(&self, min_gen_y: i32, gen_depth: i32, sea_level: i32) -> i32 {
        match *self {
            Self::Absolute(y) => y,
            Self::AboveBottom(off) => min_gen_y + off,
            Self::BelowTop(off) => gen_depth - 1 + min_gen_y - off,
            Self::RelativeToSeaLevel(off) => sea_level + off,
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        for (key, wrap) in [
            ("absolute", Self::Absolute as fn(i32) -> Self),
            ("above_bottom", Self::AboveBottom),
            ("below_top", Self::BelowTop),
            ("relative_to_sea_level", Self::RelativeToSeaLevel),
        ] {
            if let Some(value) = v.get(key) {
                let Some(offset) = value.as_i64() else {
                    return Err(format!("vertical anchor `{key}`: expected an integer, got {value}"));
                };
                return Ok(wrap(offset as i32));
            }
        }
        Err(format!(
            "bad vertical anchor {v}: expected one of `absolute` / `above_bottom` / `below_top` \
             / `relative_to_sea_level` (`VerticalAnchor.CODEC`)"
        ))
    }
}

/// `FloatProvider`: a bare number decodes to
/// `ConstantFloat`; objects dispatch on `type`.
#[derive(Clone, Copy)]
pub enum FloatProvider {
    /// `ConstantFloat`.
    Constant(f32),
    /// `UniformFloat`: `randomBetween(min,max)`.
    Uniform { min: f32, max: f32 },
    /// `ClampedNormalFloat`: mean/deviation/
    /// [min,max]; used by some datapack carvers.
    ClampedNormal { mean: f32, deviation: f32, min: f32, max: f32 },
    /// `TrapezoidFloat`.
    Trapezoid { min: f32, max: f32, plateau: f32 },
}

impl FloatProvider {
    pub fn sample(&self, random: &mut WorldgenRandom) -> f32 {
        match *self {
            Self::Constant(v) => v,
            // `Mth.randomBetween`.
            Self::Uniform { min, max } => random.next_float() * (max - min) + min,
            Self::ClampedNormal { mean, deviation, min, max } => {
                // `ClampedNormalFloat.sample`.
                let value = mean + (random.next_float() * 2.0 - 1.0) * deviation;
                value.clamp(min, max)
            }
            Self::Trapezoid { min, max, plateau } => {
                // `TrapezoidFloat.sample`: the
                // first draw is scaled by `plateauEnd = range - plateauStart`,
                // the second by `plateauStart = (range - plateau) / 2`.
                let range = max - min;
                let plateau_start = (range - plateau) / 2.0;
                let plateau_end = range - plateau_start;
                min + random.next_float() * plateau_end + random.next_float() * plateau_start
            }
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        if v.is_null() {
            return Ok(Self::Constant(0.0));
        }
        if let Some(f) = v.as_f64() {
            return Ok(Self::Constant(f as f32));
        }
        Ok(match v["type"].as_str().unwrap_or("minecraft:constant") {
            "minecraft:constant" | "constant" => {
                Self::Constant(v["value"].as_f64().unwrap_or(0.0) as f32)
            }
            "minecraft:uniform" | "uniform" => Self::Uniform {
                min: number(v, "min_inclusive", "float_provider uniform")? as f32,
                max: number(v, "max_exclusive", "float_provider uniform")? as f32,
            },
            "minecraft:clamped_normal" | "clamped_normal" => Self::ClampedNormal {
                mean: number(v, "mean", "float_provider clamped_normal")? as f32,
                deviation: number(v, "deviation", "float_provider clamped_normal")? as f32,
                min: number(v, "min", "float_provider clamped_normal")? as f32,
                max: number(v, "max", "float_provider clamped_normal")? as f32,
            },
            "minecraft:trapezoid" | "trapezoid" => Self::Trapezoid {
                min: number(v, "min", "float_provider trapezoid")? as f32,
                max: number(v, "max", "float_provider trapezoid")? as f32,
                plateau: number(v, "plateau", "float_provider trapezoid")? as f32,
            },
            other => return Err(format!("unimplemented float_provider {other}")),
        })
    }
}

/// `IntProvider`: a bare number decodes to
/// `ConstantInt`; objects dispatch on `type`.
#[derive(Clone, Copy)]
pub enum IntProvider {
    /// `ConstantInt`.
    Constant(i32),
    /// `UniformInt`: `randomBetweenInclusive`.
    Uniform { min: i32, max: i32 },
    /// `VeryBiasedToBottomInt`.
    VeryBiasedToBottom { min: i32, max: i32 },
}

impl IntProvider {
    pub fn sample(&self, random: &mut WorldgenRandom) -> i32 {
        match *self {
            Self::Constant(v) => v,
            // `Mth.randomBetweenInclusive`.
            Self::Uniform { min, max } => random.next_int_bound(max - min + 1) + min,
            Self::VeryBiasedToBottom { min, max } => {
                // `VeryBiasedToBottomInt.sample`: min + nextInt(nextInt(nextInt(range) + 1) + 1).
                let a = random.next_int_bound(max - min + 1);
                let b = random.next_int_bound(a + 1);
                min + random.next_int_bound(b + 1)
            }
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        if let Some(c) = v.as_i64() {
            return Ok(Self::Constant(c as i32));
        }
        Ok(match v["type"].as_str().unwrap_or("") {
            "minecraft:constant" | "constant" => {
                Self::Constant(integer(v, "value", "int_provider constant")?)
            }
            "minecraft:uniform" | "uniform" => Self::Uniform {
                min: integer(v, "min_inclusive", "int_provider uniform")?,
                max: integer(v, "max_inclusive", "int_provider uniform")?,
            },
            "minecraft:very_biased_to_bottom" | "very_biased_to_bottom" => {
                Self::VeryBiasedToBottom {
                    min: integer(v, "min_inclusive", "int_provider very_biased_to_bottom")?,
                    max: integer(v, "max_inclusive", "int_provider very_biased_to_bottom")?,
                }
            }
            other => return Err(format!("unimplemented int_provider {other}")),
        })
    }
}

/// `HeightProvider`: a bare `VerticalAnchor`
/// decodes to `ConstantHeight`.
#[derive(Clone, Copy)]
pub enum HeightProvider {
    /// `ConstantHeight`.
    Constant(VerticalAnchor),
    /// `UniformHeight`.
    Uniform { min: VerticalAnchor, max: VerticalAnchor },
}

impl HeightProvider {
    pub fn sample(&self, random: &mut WorldgenRandom, min_gen_y: i32, gen_depth: i32, sea_level: i32) -> i32 {
        match *self {
            Self::Constant(a) => a.resolve(min_gen_y, gen_depth, sea_level),
            Self::Uniform { min, max } => {
                let lo = min.resolve(min_gen_y, gen_depth, sea_level);
                let hi = max.resolve(min_gen_y, gen_depth, sea_level);
                if lo > hi {
                    lo
                } else {
                    // `Mth.randomBetweenInclusive`.
                    random.next_int_bound(hi - lo + 1) + lo
                }
            }
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        if let Some(ty) = v["type"].as_str() {
            Ok(match ty {
                "minecraft:uniform" | "uniform" => Self::Uniform {
                    min: VerticalAnchor::parse(&v["min_inclusive"])?,
                    max: VerticalAnchor::parse(&v["max_inclusive"])?,
                },
                "minecraft:constant" | "constant" => {
                    Self::Constant(VerticalAnchor::parse(&v["value"])?)
                }
                other => return Err(format!("unimplemented height_provider {other}")),
            })
        } else {
            Ok(Self::Constant(VerticalAnchor::parse(v)?))
        }
    }
}

// ------------------------------------------------------------- configuration

/// `WorldGenerationContext`: the noise
/// band the carvers sample against (`NoiseBasedChunkGenerator.getMinY/getGenDepth`).
#[derive(Clone, Copy)]
pub struct WorldGenerationContext {
    pub min_gen_y: i32,
    pub gen_depth: i32,
    /// `WorldGenerationContext.seaLevel()`.
    pub sea_level: i32,
}

/// A 26.3 `worldgen/carver` document: `WorldCarver.DIRECT_CODEC` dispatches on
/// `type` and the carver's record fields sit flat beside it
/// (`CaveWorldCarver.MAP_CODEC`, `CanyonWorldCarver.MAP_CODEC`).
#[derive(Clone)]
pub struct ConfiguredCarver {
    pub probability: f32,
    pub y: HeightProvider,
    pub kind: CarverKind,
    /// Registry id (e.g. `minecraft:cave_extra_underground`) — trace/debug
    /// only; not part of the carver record.
    pub id: String,
}

#[derive(Clone)]
pub enum CarverKind {
    /// `CaveWorldCarver` (`type: minecraft:cave`; 26.3 also uses it for `nether_cave`).
    Cave(CaveCarver),
    /// `CanyonWorldCarver` (`type: minecraft:canyon`).
    Canyon(CanyonCarver),
}

/// `CaveWorldCarver`'s record fields.
#[derive(Clone)]
pub struct CaveCarver {
    pub count: IntProvider,
    pub thickness: FloatProvider,
    pub weird_thickness_bias: bool,
    pub room_vertical_radius_multiplier: FloatProvider,
    pub horizontal_radius_multiplier: FloatProvider,
    pub vertical_radius_multiplier: FloatProvider,
    /// Y scale of the first tunnel of each cave (`CaveWorldCarver.carve`).
    pub start_vertical_radius_multiplier: FloatProvider,
    pub floor_level: FloatProvider,
}

/// `CanyonWorldCarver`'s record fields.
#[derive(Clone)]
pub struct CanyonCarver {
    pub vertical_rotation: FloatProvider,
    pub shape: CanyonShape,
}

/// `CanyonWorldCarver.Shape`.
#[derive(Clone, Copy)]
pub struct CanyonShape {
    pub distance_factor: FloatProvider,
    pub thickness: FloatProvider,
    pub width_smoothness: i32,
    pub horizontal_radius_factor: FloatProvider,
    pub vertical_radius_default_factor: f32,
    pub vertical_radius_center_factor: f32,
    pub y_scale: FloatProvider,
}

/// A required numeric field of a carver document (`Codec.FLOAT`/`Codec.DOUBLE`
/// read them; vanilla's codecs have no default).
fn number(v: &Value, key: &str, context: &str) -> Result<f64, String> {
    v.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{context}: `{key}` must be a number, got {}", &v[key]))
}

/// A required integer field of a carver document (`Codec.INT`).
fn integer(v: &Value, key: &str, context: &str) -> Result<i32, String> {
    v.get(key)
        .and_then(Value::as_i64)
        .map(|n| n as i32)
        .ok_or_else(|| format!("{context}: `{key}` must be an integer, got {}", &v[key]))
}

fn float_provider(v: &Value, key: &str, context: &str) -> Result<FloatProvider, String> {
    FloatProvider::parse(&v[key]).map_err(|why| format!("{context} `{key}`: {why}"))
}

fn int_provider(v: &Value, key: &str, context: &str) -> Result<IntProvider, String> {
    IntProvider::parse(&v[key]).map_err(|why| format!("{context} `{key}`: {why}"))
}

/// Decode one flat 26.3 `worldgen/carver` document. A datapack document is
/// user data: a missing or malformed field is reported (`RegistryDataLoader`
/// rejects the element), never panicked.
pub fn parse_configured_carver(v: &Value) -> Result<ConfiguredCarver, String> {
    let ty_name = v["type"].as_str().unwrap_or("");
    let ctx = format!("carver {ty_name}");
    let probability = number(v, "probability", &ctx)? as f32;
    let y = HeightProvider::parse(&v["y"]).map_err(|why| format!("{ctx} `y`: {why}"))?;
    let kind = match ty_name {
        "minecraft:cave" | "cave" => CarverKind::Cave(CaveCarver {
            count: int_provider(v, "count", &ctx)?,
            thickness: float_provider(v, "thickness", &ctx)?,
            weird_thickness_bias: v["weird_thickness_bias"].as_bool().unwrap_or(false),
            room_vertical_radius_multiplier: float_provider(
                v,
                "room_vertical_radius_multiplier",
                &ctx,
            )?,
            horizontal_radius_multiplier: float_provider(
                v,
                "horizontal_radius_multiplier",
                &ctx,
            )?,
            vertical_radius_multiplier: float_provider(
                v,
                "vertical_radius_multiplier",
                &ctx,
            )?,
            start_vertical_radius_multiplier: if v["start_vertical_radius_multiplier"].is_null() {
                FloatProvider::Constant(1.0)
            } else {
                float_provider(v, "start_vertical_radius_multiplier", &ctx)?
            },
            floor_level: float_provider(v, "floor_level", &ctx)?,
        }),
        "minecraft:canyon" | "canyon" => {
            let shape = &v["shape"];
            let shape_ctx = format!("{ctx} `shape`");
            CarverKind::Canyon(CanyonCarver {
                vertical_rotation: float_provider(v, "vertical_rotation", &ctx)?,
                shape: CanyonShape {
                    distance_factor: float_provider(shape, "distance_factor", &shape_ctx)?,
                    thickness: float_provider(shape, "thickness", &shape_ctx)?,
                    width_smoothness: integer(shape, "width_smoothness", &shape_ctx)?,
                    horizontal_radius_factor: float_provider(
                        shape,
                        "horizontal_radius_factor",
                        &shape_ctx,
                    )?,
                    vertical_radius_default_factor: number(
                        shape,
                        "vertical_radius_default_factor",
                        &shape_ctx,
                    )? as f32,
                    vertical_radius_center_factor: number(
                        shape,
                        "vertical_radius_center_factor",
                        &shape_ctx,
                    )? as f32,
                    y_scale: float_provider(shape, "y_scale", &shape_ctx)?,
                },
            })
        }
        other => return Err(format!("unimplemented carver {other}")),
    };
    Ok(ConfiguredCarver { probability, y, kind, id: String::new() })
}

// -------------------------------------------------------------- carving mask

/// `CarvingMask`: one bit per (x, y, z) of the
/// carvable band `[minY, maxY]`, laid out column-major as
/// `y - minY + (z + (x << 4)) * height` with chunk-local `x`/`z`.
#[derive(Clone)]
pub struct CarvingMask {
    min_y: i32,
    max_y: i32,
    height: i32,
    bits: Vec<u64>,
    /// When `Some`, every `carve` call appends its packed index — trace-only,
    /// used by `worldgen-diff --carve-trace` to compare the exact sequence of
    /// mask writes against the vanilla probe.
    pub log: Option<Vec<i32>>,
}

impl CarvingMask {
    /// `new CarvingMask(minY, maxY)`.
    pub fn new(min_y: i32, max_y: i32) -> Self {
        let height = max_y - min_y + 1;
        // `new BitSet(256 * height)`; 256 is a multiple of 64, so no rounding.
        let n = (256 * height as usize) / 64;
        Self { min_y, max_y, height, bits: vec![0; n], log: None }
    }

    /// `CarverOutput.minY`.
    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    /// `CarverOutput.maxY`.
    pub fn max_y(&self) -> i32 {
        self.max_y
    }

    /// The packed words, one bit per position (the cache's packed image reads them without copying).
    pub fn words(&self) -> &[u64] {
        &self.bits
    }

    /// Rebuilds a mask from [`Self::words`], `max_y`/`min_y` and the trace log.
    /// Panics unless `bits` has the length [`Self::new`] allocates for the band.
    pub fn from_raw_parts(min_y: i32, max_y: i32, bits: Vec<u64>, log: Option<Vec<i32>>) -> Self {
        let height = max_y - min_y + 1;
        assert_eq!(
            bits.len(),
            (256 * height as usize) / 64,
            "carving mask words do not match the band [{min_y}, {max_y}]"
        );
        Self { min_y, max_y, height, bits, log }
    }

    #[inline]
    fn index(&self, x: i32, y: i32, z: i32) -> usize {
        // `CarvingMask.getIndex`.
        (y - self.min_y + (z + (x << 4)) * self.height) as usize
    }

    /// `CarverOutput.carve`: mark a position.
    #[inline]
    pub fn carve(&mut self, x: i32, y: i32, z: i32) {
        let i = self.index(x, y, z);
        if let Some(log) = &mut self.log {
            log.push(i as i32);
        }
        self.bits[i >> 6] |= 1u64 << (i & 63);
    }

    /// `BitSet.nextSetBit` over the flat index space.
    fn next_set_bit(&self, from: usize) -> Option<usize> {
        let mut w = from >> 6;
        if w >= self.bits.len() {
            return None;
        }
        let mut word = self.bits[w] & (!0u64 << (from & 63));
        loop {
            if word != 0 {
                return Some(w * 64 + word.trailing_zeros() as usize);
            }
            w += 1;
            if w >= self.bits.len() {
                return None;
            }
            word = self.bits[w];
        }
    }

    /// `BitSet.nextClearBit` over the flat index space; the logical size
    /// (`256 * height`) when every bit from `from` on is set.
    fn next_clear_bit(&self, from: usize) -> usize {
        let total = self.bits.len() * 64;
        let mut w = from >> 6;
        if w >= self.bits.len() {
            return total;
        }
        let mut word = !self.bits[w] & (!0u64 << (from & 63));
        loop {
            if word != 0 {
                return w * 64 + word.trailing_zeros() as usize;
            }
            w += 1;
            if w >= self.bits.len() {
                return total;
            }
            word = !self.bits[w];
        }
    }

    /// `CarvingMask.isEmpty`.
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|w| *w == 0)
    }

    /// `CarvingMask.visit`, collected: every
    /// contiguous run of set bits, split per column, as
    /// `(localX, localZ, bottomY, topY)`, in ascending column order (x-major).
    pub fn column_runs(&self) -> Vec<(i32, i32, i32, i32)> {
        let height = self.height as usize;
        let mut runs = Vec::new();
        let mut start = self.next_set_bit(0);
        while let Some(s) = start {
            let e = self.next_clear_bit(s) - 1;
            for column in (s / height)..=(e / height) {
                let base = column * height;
                let bottom = s.max(base) - base;
                let top = e.min(base + height - 1) - base;
                let column = column as i32;
                runs.push((
                    (column >> 4) & 15,
                    column & 15,
                    bottom as i32 + self.min_y,
                    top as i32 + self.min_y,
                ));
            }
            start = self.next_set_bit(e + 1);
        }
        runs
    }

    /// `CarvingMask.toArray`: the packed words, for trace dumps.
    pub fn to_array(&self) -> Vec<u64> {
        self.bits.clone()
    }
}

/// One `(source chunk, carver index)` decision in `apply_carvers`, mirroring
/// the `carver_runs` rows of `Probe carve` (per-run mask delta in packed
/// `CarvingMask` bit indices).
#[derive(Clone, Debug)]
pub struct CarveRun {
    pub source_x: i32,
    pub source_z: i32,
    pub index: i32,
    pub carver: String,
    pub started: bool,
    pub carved: bool,
    pub mask_added: Vec<i32>,
    /// Every `mask.carve` call in order (packed indices) — only filled when
    /// tracing; lets a probe diff localise the first ellipsoid step whose
    /// bounds differ.
    pub mask_set_order: Vec<i32>,
}

// ------------------------------------------------------------ carver shared

/// `ChunkPos.getMiddleBlockX/Z`, for `(chunkX, chunkZ)`.
#[inline]
fn chunk_middle(chunk_pos: (i32, i32)) -> (f64, f64) {
    ((chunk_pos.0 * 16 + 8) as f64, (chunk_pos.1 * 16 + 8) as f64)
}

/// `WorldCarver.carveEllipsoid` (26.3): marks every
/// position of the ellipsoid that the skip checker does not reject.
#[allow(clippy::too_many_arguments)]
fn carve_ellipsoid(
    mask: &mut CarvingMask,
    chunk_pos: (i32, i32),
    x: f64,
    y: f64,
    z: f64,
    horizontal_radius: f64,
    vertical_radius: f64,
    skip: &dyn Fn(f64, f64, f64, i32) -> bool,
) {
    let (center_x, center_z) = chunk_middle(chunk_pos);
    let max_delta = 16.0 + horizontal_radius * 2.0;
    if (x - center_x).abs() > max_delta || (z - center_z).abs() > max_delta {
        return;
    }
    let chunk_min_x = chunk_pos.0 * 16;
    let chunk_min_z = chunk_pos.1 * 16;
    let min_x_index = (mth::floor(x - horizontal_radius) - chunk_min_x - 1).max(0);
    let max_x_index = (mth::floor(x + horizontal_radius) - chunk_min_x).min(15);
    let min_y = (mth::floor(y - vertical_radius) - 1).max(mask.min_y());
    let max_y = (mth::floor(y + vertical_radius) + 1).min(mask.max_y());
    let min_z_index = (mth::floor(z - horizontal_radius) - chunk_min_z - 1).max(0);
    let max_z_index = (mth::floor(z + horizontal_radius) - chunk_min_z).min(15);

    for x_index in min_x_index..=max_x_index {
        let world_x = chunk_min_x + x_index;
        let xd = (world_x as f64 + 0.5 - x) / horizontal_radius;
        for z_index in min_z_index..=max_z_index {
            let world_z = chunk_min_z + z_index;
            let zd = (world_z as f64 + 0.5 - z) / horizontal_radius;
            if xd * xd + zd * zd >= 1.0 {
                continue;
            }
            let mut world_y = max_y;
            while world_y > min_y {
                let yd = (world_y as f64 - 0.5 - y) / vertical_radius;
                if !skip(xd, yd, zd, world_y) {
                    mask.carve(x_index, world_y, z_index);
                }
                world_y -= 1;
            }
        }
    }
}

/// `WorldCarver.canReach` (26.3).
fn can_reach(
    chunk_pos: (i32, i32),
    x: f64,
    z: f64,
    current_step: i32,
    total_steps: i32,
    thickness: f32,
) -> bool {
    let (x_mid, z_mid) = chunk_middle(chunk_pos);
    let xd = x - x_mid;
    let zd = z - z_mid;
    let remaining = (total_steps - current_step) as f64;
    let rr = thickness as f64 + 2.0 + 16.0;
    xd * xd + zd * zd - remaining * remaining <= rr * rr
}

// -------------------------------------------------------------- cave carvers

/// `CaveWorldCarver.getRange` default (`WorldCarver.getRange`): 4 sections.
const RANGE: i32 = 4;

/// `CaveWorldCarver.carve` (26.3).
fn cave_carve(
    config: &ConfiguredCarver,
    cave: &CaveCarver,
    ctx: WorldGenerationContext,
    random: &mut WorldgenRandom,
    chunk_pos: (i32, i32),
    source: (i32, i32),
    mask: &mut CarvingMask,
) -> bool {
    // `SectionPos.sectionToBlockCoord(getRange() * 2 - 1)`.
    let max_distance = (RANGE * 2 - 1) * 16;
    let cave_count = cave.count.sample(random);

    for _ in 0..cave_count {
        let x = (source.0 * 16 + random.next_int_bound(16)) as f64;
        let y = config.y.sample(random, ctx.min_gen_y, ctx.gen_depth, ctx.sea_level) as f64;
        let z = (source.1 * 16 + random.next_int_bound(16)) as f64;
        let horizontal_radius_multiplier = cave.horizontal_radius_multiplier.sample(random) as f64;
        let vertical_radius_multiplier = cave.vertical_radius_multiplier.sample(random) as f64;
        let start_vertical_radius_multiplier =
            cave.start_vertical_radius_multiplier.sample(random) as f64;
        let floor_level = cave.floor_level.sample(random) as f64;
        // `CaveWorldCarver.shouldSkip`.
        let skip = move |xd: f64, yd: f64, zd: f64, _y: i32| {
            yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0
        };
        let mut tunnels = 1;
        if random.next_int_bound(4) == 0 {
            let y_scale = cave.room_vertical_radius_multiplier.sample(random) as f64;
            let thickness = 1.0 + random.next_float() * 6.0;
            create_room(mask, chunk_pos, x, y, z, thickness, y_scale, &skip);
            tunnels += random.next_int_bound(4);
        }

        for _ in 0..tunnels {
            let horizontal_rotation = random.next_float() * 6.283_185_5;
            let vertical_rotation = (random.next_float() - 0.5) / 4.0;
            let thickness = cave_thickness(cave, random);
            let distance = max_distance - random.next_int_bound(max_distance / 4);
            let seed = random.next_long();
            create_tunnel(
                mask,
                chunk_pos,
                seed,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                thickness,
                horizontal_rotation,
                vertical_rotation,
                0,
                distance,
                start_vertical_radius_multiplier,
                floor_level,
            );
        }
    }
    true
}

/// `CaveWorldCarver.getThickness` (26.3).
fn cave_thickness(cave: &CaveCarver, random: &mut WorldgenRandom) -> f32 {
    let mut thickness = cave.thickness.sample(random);
    if cave.weird_thickness_bias && random.next_int_bound(10) == 0 {
        thickness *= random.next_float() * random.next_float() * 3.0 + 1.0;
    }
    thickness
}

/// `CaveWorldCarver.createRoom` (26.3).
#[allow(clippy::too_many_arguments)]
fn create_room(
    mask: &mut CarvingMask,
    chunk_pos: (i32, i32),
    x: f64,
    y: f64,
    z: f64,
    thickness: f32,
    y_scale: f64,
    skip: &dyn Fn(f64, f64, f64, i32) -> bool,
) {
    let horizontal_radius = 1.5 + (mth::sin(1.570_796_370_506_286_6) * thickness) as f64;
    let vertical_radius = horizontal_radius * y_scale;
    carve_ellipsoid(mask, chunk_pos, x + 1.0, y, z, horizontal_radius, vertical_radius, skip);
}

/// `CaveWorldCarver.createTunnel` (26.3).
#[allow(clippy::too_many_arguments)]
fn create_tunnel(
    mask: &mut CarvingMask,
    chunk_pos: (i32, i32),
    tunnel_seed: i64,
    mut x: f64,
    mut y: f64,
    mut z: f64,
    horizontal_radius_multiplier: f64,
    vertical_radius_multiplier: f64,
    thickness: f32,
    mut horizontal_rotation: f32,
    mut vertical_rotation: f32,
    step: i32,
    dist: i32,
    y_scale: f64,
    floor_level: f64,
) {
    // `RandomSource.createThreadLocalInstance`.
    let mut random = WorldgenRandom::new(RandomSource::SingleThreaded(
        mc_random::SingleThreadedRandomSource::new(tunnel_seed),
    ));
    let split_point = random.next_int_bound(dist / 2) + dist / 4;
    let steep = random.next_int_bound(6) == 0;
    let mut y_rota = 0.0f32;
    let mut x_rota = 0.0f32;
    let skip = move |xd: f64, yd: f64, zd: f64, _y: i32| {
        yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0
    };

    for current_step in step..dist {
        let horizontal_radius = 1.5
            + (mth::sin((3.141_592_7_f32 * current_step as f32 / dist as f32) as f64) * thickness)
                as f64;
        let vertical_radius = horizontal_radius * y_scale;
        let cos_x = mth::cos(vertical_rotation as f64);
        x += (mth::cos(horizontal_rotation as f64) * cos_x) as f64;
        y += mth::sin(vertical_rotation as f64) as f64;
        z += (mth::sin(horizontal_rotation as f64) * cos_x) as f64;
        vertical_rotation *= if steep { 0.92 } else { 0.7 };
        vertical_rotation += x_rota * 0.1;
        horizontal_rotation += y_rota * 0.1;
        x_rota *= 0.9;
        y_rota *= 0.75;
        x_rota += (random.next_float() - random.next_float()) * random.next_float() * 2.0;
        y_rota += (random.next_float() - random.next_float()) * random.next_float() * 4.0;
        if current_step == split_point && thickness > 1.0 {
            let seed1 = random.next_long();
            // Java evaluates the two createTunnel arg lists in order, so the
            // draws interleave: long, float, long, float.
            let t1 = random.next_float() * 0.5 + 0.5;
            let seed2 = random.next_long();
            let t2 = random.next_float() * 0.5 + 0.5;
            create_tunnel(
                mask,
                chunk_pos,
                seed1,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                t1,
                horizontal_rotation - 1.570_796_4,
                vertical_rotation / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            create_tunnel(
                mask,
                chunk_pos,
                seed2,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                t2,
                horizontal_rotation + 1.570_796_4,
                vertical_rotation / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            return;
        }
        if random.next_int_bound(4) == 0 {
            continue;
        }
        if !can_reach(chunk_pos, x, z, current_step, dist, thickness) {
            return;
        }
        carve_ellipsoid(
            mask,
            chunk_pos,
            x,
            y,
            z,
            horizontal_radius * horizontal_radius_multiplier,
            vertical_radius * vertical_radius_multiplier,
            &skip,
        );
    }
}

// ------------------------------------------------------------- canyon carver

/// `CanyonWorldCarver.initWidthFactors` (26.3).
fn init_width_factors(
    width_smoothness: i32,
    gen_depth: i32,
    random: &mut WorldgenRandom,
) -> Vec<f32> {
    let mut out = vec![0.0f32; gen_depth as usize];
    let mut width_factor = 1.0f32;
    for (i, slot) in out.iter_mut().enumerate() {
        if i == 0 || random.next_int_bound(width_smoothness) == 0 {
            width_factor = 1.0 + random.next_float() * random.next_float();
        }
        *slot = width_factor * width_factor;
    }
    out
}

/// `CanyonWorldCarver.updateVerticalRadius` (26.3).
fn update_vertical_radius(
    shape: &CanyonShape,
    random: &mut WorldgenRandom,
    vertical_radius: f64,
    distance: f32,
    current_step: f32,
) -> f64 {
    let vertical_multiplier = 1.0 - (0.5 - current_step / distance).abs() * 2.0;
    let factor = shape.vertical_radius_default_factor
        + shape.vertical_radius_center_factor * vertical_multiplier;
    factor as f64 * vertical_radius * (0.75 + random.next_float() * 0.25) as f64
}

/// `CanyonWorldCarver.doCarve` (26.3).
#[allow(clippy::too_many_arguments)]
fn canyon_do_carve(
    ctx: WorldGenerationContext,
    shape: &CanyonShape,
    chunk_pos: (i32, i32),
    tunnel_seed: i64,
    mut x: f64,
    mut y: f64,
    mut z: f64,
    thickness: f32,
    mut horizontal_rotation: f32,
    mut vertical_rotation: f32,
    step: i32,
    distance: i32,
    y_scale: f64,
    mask: &mut CarvingMask,
) {
    let mut random = WorldgenRandom::new(RandomSource::SingleThreaded(
        mc_random::SingleThreadedRandomSource::new(tunnel_seed),
    ));
    let width_factors = init_width_factors(shape.width_smoothness, ctx.gen_depth, &mut random);
    let mut y_rota = 0.0f32;
    let mut x_rota = 0.0f32;

    for current_step in step..distance {
        let mut horizontal_radius = 1.5
            + (mth::sin((current_step as f32 * 3.141_592_7 / distance as f32) as f64) * thickness)
                as f64;
        let mut vertical_radius = horizontal_radius * y_scale;
        horizontal_radius *= shape.horizontal_radius_factor.sample(&mut random) as f64;
        vertical_radius = update_vertical_radius(
            shape,
            &mut random,
            vertical_radius,
            distance as f32,
            current_step as f32,
        );
        let xc = mth::cos(vertical_rotation as f64);
        let xs = mth::sin(vertical_rotation as f64);
        x += (mth::cos(horizontal_rotation as f64) * xc) as f64;
        y += xs as f64;
        z += (mth::sin(horizontal_rotation as f64) * xc) as f64;
        vertical_rotation *= 0.7;
        vertical_rotation += x_rota * 0.05;
        horizontal_rotation += y_rota * 0.05;
        x_rota *= 0.8;
        y_rota *= 0.5;
        x_rota += (random.next_float() - random.next_float()) * random.next_float() * 2.0;
        y_rota += (random.next_float() - random.next_float()) * random.next_float() * 4.0;
        if random.next_int_bound(4) == 0 {
            continue;
        }
        if !can_reach(chunk_pos, x, z, current_step, distance, thickness) {
            return;
        }
        let min_gen_y = ctx.min_gen_y;
        let wf = &width_factors;
        // `CanyonWorldCarver.shouldSkip` (26.3).
        carve_ellipsoid(
            mask,
            chunk_pos,
            x,
            y,
            z,
            horizontal_radius,
            vertical_radius,
            &move |xd: f64, yd: f64, zd: f64, world_y: i32| {
                let width = wf[(world_y - min_gen_y - 1) as usize] as f64;
                (xd * xd + zd * zd) * width + yd * yd / 6.0 >= 1.0
            },
        );
    }
}

/// `CanyonWorldCarver.carve` (26.3).
fn canyon_carve(
    config: &ConfiguredCarver,
    canyon: &CanyonCarver,
    ctx: WorldGenerationContext,
    random: &mut WorldgenRandom,
    chunk_pos: (i32, i32),
    source: (i32, i32),
    mask: &mut CarvingMask,
) -> bool {
    let max_distance = (RANGE * 2 - 1) * 16;
    let x = (source.0 * 16 + random.next_int_bound(16)) as f64;
    let y = config.y.sample(random, ctx.min_gen_y, ctx.gen_depth, ctx.sea_level) as f64;
    let z = (source.1 * 16 + random.next_int_bound(16)) as f64;
    let horizontal_rotation = random.next_float() * 6.283_185_5;
    let vertical_rotation = canyon.vertical_rotation.sample(random);
    let y_scale = canyon.shape.y_scale.sample(random) as f64;
    let thickness = canyon.shape.thickness.sample(random);
    let distance = (max_distance as f32 * canyon.shape.distance_factor.sample(random)) as i32;
    let seed = random.next_long();
    canyon_do_carve(
        ctx,
        &canyon.shape,
        chunk_pos,
        seed,
        x,
        y,
        z,
        thickness,
        horizontal_rotation,
        vertical_rotation,
        0,
        distance,
        y_scale,
        mask,
    );
    true
}

impl ConfiguredCarver {
    /// `WorldCarver.isStartChunk`:
    /// `nextFloat <= probability`.
    pub fn is_start_chunk(&self, random: &mut WorldgenRandom) -> bool {
        random.next_float() <= self.probability
    }

    /// `WorldCarver.carve(context, random, chunkPos, sourceChunkPos, output)`.
    pub fn carve(
        &self,
        ctx: WorldGenerationContext,
        random: &mut WorldgenRandom,
        chunk_pos: (i32, i32),
        source: (i32, i32),
        mask: &mut CarvingMask,
    ) -> bool {
        match &self.kind {
            CarverKind::Cave(cave) => {
                cave_carve(self, cave, ctx, random, chunk_pos, source, mask)
            }
            CarverKind::Canyon(canyon) => {
                canyon_carve(self, canyon, ctx, random, chunk_pos, source, mask)
            }
        }
    }
}

// ------------------------------------------------------------ apply_carvers

/// Everything `applyCarvingMask` needs from the generator, kept as plain
/// references so the borrow layout stays simple (`CarvingContext`, minus the registry access).
pub struct CarvingEnv<'a> {
    pub rs: &'a mut RandomState,
    pub system: &'a SurfaceSystem,
    /// The generator's already-compiled surface rule, shared with the
    /// SURFACE step. `topMaterial` resets it per call (vanilla compiles a
    /// fresh evaluator per call — — so every memo
    /// starts cold either way); compiling it per carved block cloned every
    /// noise stack and density sampler of the tree.
    pub compiled: &'a mut crate::surface_rules::CompiledSurfaceRule,
    pub biome_source: &'a BiomeSource,
    pub sampler: &'a Sampler,
    pub biome_cache: &'a mut BiomePaletteCache,
    pub noise_chunk: &'a mut NoiseChunk,
}

/// `NoiseBasedChunkGenerator.applyCarvingMask` (26.3): per masked column run, top-down; `#minecraft:uncarvable` blocks are kept;
/// the aquifer decides the substance (`null` keeps the block).
fn apply_carving_mask(
    env: &mut CarvingEnv<'_>,
    chunk: &mut ProtoChunkSections,
    mask: &CarvingMask,
) {
    let chunk_min_x = chunk.chunk_x * 16;
    let chunk_min_z = chunk.chunk_z * 16;
    // `#minecraft:uncarvable` as a hoisted dense bitset and the grass/mycelium/
    // dirt checks as pre-resolved block ids (`Blocks.GRASS_BLOCK`/`MYCELIUM`/
    // `DIRT`): the per-block forms
    // hashed the tag name and compared registry strings in the inner loop.
    let uncarvable = mc_data::tags::block_bitset("minecraft:uncarvable")
        .expect("minecraft:uncarvable block tag");
    let grass_block = mc_data::block::Block::from_name("minecraft:grass_block").expect("grass_block");
    let mycelium = mc_data::block::Block::from_name("minecraft:mycelium").expect("mycelium");
    let dirt = mc_data::block::Block::from_name("minecraft:dirt").expect("dirt");
    // `NoiseBasedChunkGenerator.applyCarvingMask`: a blended chunk
    // only carves where the blender's filter accepts the (chunk-local x, world y, chunk-local z) block.
    let filter = env.noise_chunk.carving_filter();
    for (x, z, bottom_y, top_y) in mask.column_runs() {
        let world_x = chunk_min_x + x;
        let world_z = chunk_min_z + z;
        let mut has_grass = false;
        for world_y in (bottom_y..=top_y).rev() {
            if filter.as_ref().is_some_and(|f| !f.test(x, world_y, z)) {
                continue;
            }
            let old = chunk.get(x as usize, world_y, z as usize);
            if mc_data::tags::bitset_contains(uncarvable, old.block().0) {
                continue;
            }
            if old.block() == grass_block || old.block() == mycelium {
                has_grass = true;
            }
            let Some(state) = env.noise_chunk.aquifer_substance(
                crate::density::FunctionContext::new(world_x, world_y, world_z),
                0.0,
            ) else {
                continue;
            };
            chunk.set_surface_block(world_x, world_y, world_z, state);
            if env.noise_chunk.should_schedule_fluid_update() && state.physics().has_fluid {
                chunk.post_processing.push((world_x, world_y, world_z));
            }
            if has_grass {
                let below_y = world_y - 1;
                let below = chunk.get(x as usize, below_y, z as usize);
                if below.block() == dirt {
                    // `SurfaceSystem.topMaterial`.
                    let under_fluid = state.physics().has_fluid;
                    if let Some(top) = env.system.top_material(
                        env.rs,
                        env.biome_source,
                        env.sampler,
                        chunk,
                        env.noise_chunk,
                        env.compiled,
                        world_x,
                        below_y,
                        world_z,
                        under_fluid,
                        env.biome_cache,
                    ) {
                        chunk.set_surface_block(world_x, below_y, world_z, top);
                        if top.physics().has_fluid {
                            chunk.post_processing.push((world_x, below_y, world_z));
                        }
                    }
                }
            }
        }
    }
}

/// `NoiseBasedChunkGenerator.applyCarvers` (226-306`, 26.3). `carvers_by_biome` is the per-biome carver table indexed
/// by (overlaid) synced biome id — `WorldgenData::carvers_table` — and
/// `compiled` the generator's already-compiled surface rule (reused by
/// `topMaterial`; see `CarvingEnv::compiled`).
#[allow(clippy::too_many_arguments)]
pub fn apply_carvers(
    rs: &mut RandomState,
    seed: i64,
    chunk: &mut ProtoChunkSections,
    noise_chunk: &mut NoiseChunk,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    compiled: &mut crate::surface_rules::CompiledSurfaceRule,
    system: &SurfaceSystem,
    biome_cache: &mut BiomePaletteCache,
    carvers_by_biome: &[Vec<ConfiguredCarver>],
) {
    apply_carvers_traced(
        rs,
        seed,
        chunk,
        noise_chunk,
        biome_source,
        sampler,
        compiled,
        system,
        biome_cache,
        carvers_by_biome,
        None,
    );
}

/// `apply_carvers` with per-run instrumentation for the probe diff: when
/// `trace` is provided each `(source chunk, carver index)` records whether
/// `isStartChunk` fired and which mask bits the run added (packed
/// `CarvingMask` indices, matching `Probe carve`'s `mask_added`).  Returns
/// the final mask as well (`ProtoChunk.getOrCreateCarvingMask` ownership).
#[allow(clippy::too_many_arguments)]
pub fn apply_carvers_traced(
    rs: &mut RandomState,
    seed: i64,
    chunk: &mut ProtoChunkSections,
    noise_chunk: &mut NoiseChunk,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    compiled: &mut crate::surface_rules::CompiledSurfaceRule,
    system: &SurfaceSystem,
    biome_cache: &mut BiomePaletteCache,
    carvers_by_biome: &[Vec<ConfiguredCarver>],
    trace: Option<&mut Vec<CarveRun>>,
) -> CarvingMask {
    let mut random = WorldgenRandom::new(RandomSource::create(0));
    let ctx = WorldGenerationContext { min_gen_y: chunk.gen_min_y, gen_depth: chunk.gen_depth, sea_level: system.get_sea_level() };
    // `new CarvingMask(context.getMinGenY() + 1, maxY)` with
    // `maxY = minGenY + genDepth - 1 - protectedBlocksOnTop` and
    // `protectedBlocksOnTop = chunk.isUpgrading()? 0: 7`
    // (generated chunks are never upgrading).
    let max_y = ctx.min_gen_y + ctx.gen_depth - 1 - 7;
    let mut mask = CarvingMask::new(ctx.min_gen_y + 1, max_y);
    let pos_x = chunk.chunk_x;
    let pos_z = chunk.chunk_z;
    let mut trace = trace;

    for dx in -8..=8 {
        for dz in -8..=8 {
            let source_x = pos_x + dx;
            let source_z = pos_z + dz;
            // `carverCenterChunk.carverBiome` (250-251`): biome at the source chunk's min-block quart, y=0.
            // The table is indexed directly by the (overlaid) synced biome id:
            // cloning the 17×17 lookups' lists cost one `Vec` (and the string
            // hash of the biome name) per source chunk.
            let biome = biome_cache.source_noise_biome(biome_source, sampler, source_x * 4, 0, source_z * 4);
            // The biome id indexes the dense table directly: it comes from the
            // same (overlaid) synced registry the table is sized to, so an
            // out-of-range id is an id-space mismatch — a port bug, not data.
            // Fail loudly in tests instead of silently carving nothing
            // ( reads the biome's own
            // list; vanilla's registry id space and biome source can never
            // disagree). Release output is unchanged.
            debug_assert!(
                (biome as usize) < carvers_by_biome.len(),
                "carver biome id {biome} outside the dense table of {} rows",
                carvers_by_biome.len()
            );
            let carvers = carvers_by_biome.get(biome as usize).map_or(&[][..], Vec::as_slice);
            for (index, carver) in carvers.iter().enumerate() {
                random.set_large_feature_seed(seed + index as i64, source_x, source_z);
                if carver.is_start_chunk(&mut random) {
                    let before = trace.as_ref().map(|_| mask.to_array());
                    mask.log = trace.as_ref().map(|_| Vec::new());
                    let carved = carver.carve(
                        ctx,
                        &mut random,
                        (pos_x, pos_z),
                        (source_x, source_z),
                        &mut mask,
                    );
                    if let (Some(t), Some(before)) = (trace.as_mut(), before) {
                        let after = mask.to_array();
                        let mut added = Vec::new();
                        for (w, (b, a)) in before.iter().zip(after.iter()).enumerate() {
                            let mut diff = a & !b;
                            while diff != 0 {
                                let bit = diff.trailing_zeros() as i32;
                                diff &= diff - 1;
                                added.push((w * 64) as i32 + bit);
                            }
                        }
                        t.push(CarveRun {
                            source_x,
                            source_z,
                            index: index as i32,
                            carver: carver.id.clone(),
                            started: true,
                            carved,
                            mask_added: added,
                            mask_set_order: mask.log.take().unwrap_or_default(),
                        });
                    }
                } else if let Some(t) = trace.as_mut() {
                    t.push(CarveRun {
                        source_x,
                        source_z,
                        index: index as i32,
                        carver: carver.id.clone(),
                        started: false,
                        carved: false,
                        mask_added: Vec::new(),
                        mask_set_order: Vec::new(),
                    });
                }
            }
        }
    }

    // `if (!mask.isEmpty())`. The blender's
    // carving filter is null without old chunks, so every masked position applies.
    if !mask.is_empty() {
        let mut env = CarvingEnv {
            rs,
            system,
            compiled,
            biome_source,
            sampler,
            biome_cache,
            noise_chunk,
        };
        apply_carving_mask(&mut env, chunk, &mask);
    }
    mask
}

// --------------------------------------------------------- embedded table

/// `Biome.getCarvers` for every vanilla biome as a dense table indexed by
/// the synced biome id, from the embedded `worldgen/biome` +
/// `worldgen/carver` assets (the no-datapack case; a datapack overlay (W11)
/// builds the same dense table in `Overlay::from_set`). `applyCarvers` reads
/// the source biome's list for every chunk of the 17×17 neighborhood, so the
/// table is indexed, never re-cloned.
pub fn embedded_carver_table() -> &'static [Vec<ConfiguredCarver>] {
    static TABLE: std::sync::LazyLock<Vec<Vec<ConfiguredCarver>>> = std::sync::LazyLock::new(|| {
        let names = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced minecraft:worldgen/biome missing");
        let mut table = vec![Vec::new(); names.len()];
        for name in crate::biome_source::biome_ids() {
            let carvers = crate::biome_source::biome_carver_ids(name)
                .iter()
                .filter_map(|id| {
                    let json = crate::biome_source::configured_carver_json(id)?;
                    let v: Value = serde_json::from_str(json).ok()?;
                    // Embedded assets are build-time data: a parse failure
                    // here is a port bug, not a datapack error.
                    Some(parse_configured_carver(&v).unwrap_or_else(|why| {
                        panic!("embedded carver {id}: {why}")
                    }))
                })
                .collect::<Vec<_>>();
            let index = mc_data::synced::biome_id(name).expect("embedded biome in synced registry");
            table[index as usize] = carvers;
        }
        table
    });
    &TABLE
}

#[cfg(test)]
mod anchor_sea_level_tests {
    use super::*;
    use mc_random::RandomSource;

    /// A carver height written as `{"relative_to_sea_level": n}` samples
    /// `seaLevel() + n`; before the fix the
    /// parser panicked on it.
    #[test]
    fn relative_to_sea_level_height_provider_samples_sea_level() {
        let provider = HeightProvider::parse(&serde_json::json!({"relative_to_sea_level": 4}))
            .expect("anchor");
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        assert_eq!(provider.sample(&mut random, -64, 384, 63), 67);
    }

    /// `ConfiguredCarver` carries no `Debug`; a small helper reports the error.
    fn carver_error(doc: &serde_json::Value) -> String {
        match parse_configured_carver(doc) {
            Ok(_) => panic!("expected a load error, got a parsed carver"),
            Err(why) => why,
        }
    }

    /// A carver document with an unknown anchor shape is a reported error, not
    /// a panic.
    #[test]
    fn bad_anchor_in_a_carver_document_is_reported() {
        let doc = serde_json::json!({
            "type": "minecraft:cave",
            "probability": 0.15,
            "y": {"bogus_anchor": 5},
            "count": 2,
            "thickness": 1.0,
            "room_vertical_radius_multiplier": 1.0,
            "horizontal_radius_multiplier": 1.0,
            "vertical_radius_multiplier": 1.0,
            "floor_level": 0.7
        });
        let why = carver_error(&doc);
        assert!(why.contains("vertical anchor"), "reason names the field: {why}");
        assert!(why.contains("`y`"), "reason names the field: {why}");
    }

    /// A carver document missing a required field is reported, not asserted on
    /// (vanilla's codecs have no default).
    #[test]
    fn missing_carver_field_is_reported() {
        let doc = serde_json::json!({"type": "minecraft:cave", "probability": 0.15});
        let why = carver_error(&doc);
        assert!(why.contains("`y`") || why.contains("`count`"), "reason: {why}");
    }

    /// Item-2 regression: the dense `embedded_carver_table` answers exactly
    /// what the name-keyed lookup answered — for every synced biome id, the
    /// same carver ids in the same order as the biome's `carvers` JSON list.
    #[test]
    fn embedded_carver_table_matches_per_biome_json_lists() {
        let table = embedded_carver_table();
        let names = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced biome registry");
        assert_eq!(table.len(), names.len());
        let mut non_empty = 0;
        for (index, name) in names.iter().enumerate() {
            // Oracle: the biome's `carvers` id list re-parsed entry by entry
            // (`probability` is the one plain scalar every carver document
            // carries; `.to_bits()` equality pins row order and content).
            let expected: Vec<f32> = crate::biome_source::biome_carver_ids(name)
                .iter()
                .filter_map(|id| {
                    let json = crate::biome_source::configured_carver_json(id)?;
                    let v: Value = serde_json::from_str(json).ok()?;
                    Some(parse_configured_carver(&v).ok()?.probability)
                })
                .collect();
            let got: Vec<f32> = table[index].iter().map(|c| c.probability).collect();
            assert_eq!(
                got.iter().map(|p| p.to_bits()).collect::<Vec<_>>(),
                expected.iter().map(|p| p.to_bits()).collect::<Vec<_>>(),
                "biome {name}"
            );
            non_empty += usize::from(!got.is_empty());
        }
        assert!(non_empty > 10, "overworld biomes carry carvers: {non_empty} non-empty rows");
    }

    /// Item-2-note regression: every synced biome id — every value
    /// `source_noise_biome` can return in the vanilla id space — is inside the
    /// dense carver table, so the `debug_assert!` in `apply_carvers_traced`
    /// never fires for real data.
    #[test]
    fn every_synced_biome_id_is_inside_the_dense_carver_table() {
        let table = embedded_carver_table();
        let names = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced biome registry");
        for name in crate::biome_source::biome_ids() {
            let id = mc_data::synced::biome_id(name).expect("embedded biome in synced registry");
            assert!(
                (id as usize) < table.len(),
                "biome {name} id {id} outside the dense table of {} rows",
                table.len()
            );
        }
        assert_eq!(table.len(), names.len(), "the table covers the whole synced id space");
    }
}
