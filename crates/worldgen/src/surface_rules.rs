//! Material rules.
//!
//! The `noise_settings.material_rule` document is parsed into [`RuleSource`]
//! and compiled per chunk into [`SurfaceRule`]. Conditions keep vanilla's
//! `LazyXZCondition`/`LazyYCondition` caching keyed on the context counters
//! `updateXZ` bumps *both* counters
//! so Y-keyed values cannot leak between columns.

use std::sync::Arc;

use mc_data::block::BlockState;
use serde_json::Value;

use mc_random::PositionalRandomFactory;

use crate::biome_source::BiomeSource;
use crate::chunk::{parse_state, ProtoChunkSections};
use crate::climate::Sampler;
use crate::feature::providers::{ANCHOR_MAX_Y, ANCHOR_MIN_Y};
use crate::mth;
use crate::noise_chunk::NoiseChunk;
use crate::random_state::RandomState;
use crate::surface_system::SurfaceSystem;
use crate::synth263::NoiseStack;

use crate::density_sampler::PointDensitySampler;

type NoiseSample = Option<(i64, f64)>;
type NoiseSlots = rustc_hash::FxHashMap<(String, bool), usize>;

/// `VerticalAnchor`.
#[derive(Clone, Copy, Debug)]
pub enum VerticalAnchor {
    AboveBottom(i32),
    Absolute(i32),
    BelowTop(i32),
    /// `VerticalAnchor.RelativeToSeaLevel`,
    /// new in 26.3: `resolveY` is `seaLevel + offset`.
    RelativeToSeaLevel(i32),
}

impl VerticalAnchor {
    /// `VerticalAnchor.CODEC`: an object with
    /// exactly one of `absolute` / `above_bottom` / `below_top`
    /// `relative_to_sea_level`, each a `Codec.intRange(MIN_Y, MAX_Y)` value
    /// (62-64,83-85,104-106`).
    ///
    /// A datapack `material_rule` is user data: an unknown anchor shape is
    /// reported, never panicked (`RegistryDataLoader` rejects the element).
    pub fn from_json(v: &Value) -> Result<Self, String> {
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
                if !(ANCHOR_MIN_Y..=ANCHOR_MAX_Y).contains(&offset) {
                    return Err(format!(
                        "vertical anchor `{key}`: {offset} is outside {ANCHOR_MIN_Y}..={ANCHOR_MAX_Y}"
                    ));
                }
                return Ok(wrap(offset as i32));
            }
        }
        Err(format!(
            "bad vertical anchor {v}: expected one of `absolute` / `above_bottom` / `below_top` \
             / `relative_to_sea_level` (`VerticalAnchor.CODEC`)"
        ))
    }

    /// `resolveY(WorldGenerationContext)`.
    /// `RelativeToSeaLevel` is `seaLevel() + offset`,
    /// so the generator's sea level is an input, not the world ceiling.
    pub fn resolve_y(self, min_y: i32, height: i32, sea_level: i32) -> i32 {
        match self {
            Self::AboveBottom(offset) => min_y + offset,
            Self::Absolute(y) => y,
            Self::BelowTop(offset) => height - 1 + min_y - offset,
            Self::RelativeToSeaLevel(offset) => sea_level + offset,
        }
    }
}

/// `CaveSurface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaveSurface {
    Floor,
    Ceiling,
}

/// `ConditionSource` — the parsed JSON form.
#[derive(Clone, Debug)]
pub enum ConditionSource {
    Biome(Vec<u16>),
    NoiseThreshold {
        noise: String,
        min_threshold: f64,
        max_threshold: f64,
        is_3d: bool,
    },
    VerticalGradient {
        random_name: String,
        true_at_and_below: VerticalAnchor,
        false_at_and_above: VerticalAnchor,
    },
    Y {
        anchor: VerticalAnchor,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    Water {
        offset: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    Temperature,
    Steep,
    Not(Box<ConditionSource>),
    Hole,
    AbovePreliminarySurface,
    StoneDepth {
        offset: i32,
        add_surface_depth: bool,
        secondary_depth_range: i32,
        surface_type: CaveSurface,
    },
}

/// `RuleSource` — the parsed JSON form.
#[derive(Clone, Debug)]
pub enum RuleSource {
    Bandlands,
    Block(BlockState),
    /// 26.3 `OreVeinRule`: a rule, not a fill-time
    /// pass. `density`/`richness`/`filler_gap` are `worldgen/density_function`
    /// ids.
    OreVein {
        ore_block: BlockState,
        raw_ore_block: BlockState,
        filler_block: BlockState,
        raw_ore_chance: f32,
        density: String,
        richness: String,
        filler_gap: String,
    },
    Sequence(Vec<RuleSource>),
    Condition {
        if_true: ConditionSource,
        then_run: Box<RuleSource>,
    },
}

/// Where a `material_rule` / `material_condition` document resolves its
/// holder references (`MaterialRule.CODEC`'s holder form) and its `biome_is` names.
pub struct RuleDocs<'a> {
    /// `namespace:path` (or bare path) → the overlaid biome id; `None` for a
    /// name the registry does not have.
    pub biome_id: &'a dyn Fn(&str) -> Option<u16>,
    /// `(layer, id)` → the document text (`"worldgen/material_rule"`, …).
    pub document: &'a dyn Fn(&str, &str) -> Option<String>,
}

impl RuleDocs<'_> {
    /// One referenced document of `layer`, parsed.
    fn resolve(&self, layer: &str, id: &str) -> Result<Value, String> {
        let text = (self.document)(layer, id).ok_or_else(|| format!("missing {layer} {id}"))?;
        serde_json::from_str(&text).map_err(|e| format!("{layer} {id}: {e}"))
    }
}

/// Extract the terminal unconditional `minecraft:block` fallback state from a
/// `noise_settings.material_rule` JSON value (following registry references in
/// `worldgen/material_rule`). Minecraft 26.4 removed `noise_settings.default_block`
/// and places the terrain fallback block (`stone`, `netherrack`, `end_stone`) as the
/// final entry of `material_rule`.
pub(crate) fn fallback_block_from_json(
    data: &crate::worldgen_data::WorldgenData,
    v: &Value,
) -> Option<BlockState> {
    fn walk(
        data: &crate::worldgen_data::WorldgenData,
        v: &Value,
        depth: usize,
    ) -> Option<BlockState> {
        if depth > 16 {
            return None;
        }
        if let Some(id) = v.as_str() {
            let doc = data.layer_json("worldgen/material_rule", &namespaced(id))?;
            let parsed: Value = serde_json::from_str(&doc).ok()?;
            return walk(data, &parsed, depth + 1);
        }
        let ty = v.get("type")?.as_str()?;
        let short = ty.strip_prefix("minecraft:").unwrap_or(ty);
        match short {
            "block" => {
                let state = crate::chunk::parse_state(v.get("result_state")?);
                (!state.is_air()).then_some(state)
            }
            "sequence" => {
                let last = v.get("sequence")?.as_array()?.last()?;
                walk(data, last, depth + 1)
            }
            _ => None,
        }
    }
    walk(data, v, 0)
}

/// Parse a `material_rule` document under the runtime worldgen data (W11):
/// surface-rule biome conditions resolve to the overlay's biome ids.
///
/// A datapack document is user data: a malformed rule is reported, never
/// panicked — `RegistryDataLoader` rejects the element and refuses to start
pub fn parse_rule_source_with(
    data: &crate::worldgen_data::WorldgenData,
    v: &Value,
) -> Result<RuleSource, String> {
    let biome_id = |name: &str| data.biome_id_checked(name);
    let document = |layer: &str, id: &str| data.layer_json(layer, id);
    parse_rule_source_with_resolver(
        v,
        &RuleDocs {
            biome_id: &biome_id,
            document: &document,
        },
    )
}

/// [`parse_rule_source_with`] over a bare registry set: the overlay load
/// validation (`Overlay::from_set`) runs before the `WorldgenData::Overlaid`
/// wrapper exists, so it resolves documents and biome ids from the set.
pub fn parse_rule_source_in_set(
    set: &mc_data::registry_set::RegistrySet,
    biome_ids: &rustc_hash::FxHashMap<String, u16>,
    v: &Value,
) -> Result<RuleSource, String> {
    let biome_id = |name: &str| biome_ids.get(&namespaced(name)).copied();
    let document = |layer: &str, id: &str| set.json(layer, id).map(str::to_string);
    parse_rule_source_with_resolver(
        v,
        &RuleDocs {
            biome_id: &biome_id,
            document: &document,
        },
    )
}

/// [`parse_condition_source`] over a bare registry set (see
/// [`parse_rule_source_in_set`]).
pub fn parse_condition_source_in_set(
    set: &mc_data::registry_set::RegistrySet,
    biome_ids: &rustc_hash::FxHashMap<String, u16>,
    v: &Value,
) -> Result<ConditionSource, String> {
    let biome_id = |name: &str| biome_ids.get(&namespaced(name)).copied();
    let document = |layer: &str, id: &str| set.json(layer, id).map(str::to_string);
    parse_condition_source_with_resolver(
        v,
        &RuleDocs {
            biome_id: &biome_id,
            document: &document,
        },
    )
}

/// `ResourceLocation` codec default: a bare name means `minecraft:name`.
fn namespaced(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}
/// A `material_rule` document may name another one by id
/// (`"then_run": "minecraft:overworld/under_biome_surface"`): 26.3 splits the
/// old single `surface_rule` tree into `worldgen/material_rule/*` documents
/// that reference each other through `MaterialRule.CODEC`'s holder form
/// `docs` resolves those.
fn parse_rule_source_with_resolver(v: &Value, docs: &RuleDocs<'_>) -> Result<RuleSource, String> {
    parse_rule_source_with_refs(v, docs, &mut Vec::new())
}

/// [`parse_rule_source_with_resolver`] with the `material_rule` chain open
/// above `v` in `refs`.
///
/// A reference cycle is expressible in a datapack: the holder form decodes to
/// `MaterialRule.HolderHolder`, which keeps the holder lazy
/// (32-40`), so vanilla loads such a registry and
/// only overflows the stack when the rule is compiled for a chunk
/// (`HolderHolder.compile` → `holder.value().compile`,
/// reached from `MaterialSystem.buildSurface`).
/// This parser inlines references at load, so the same document graph must be
/// a load error here instead of an unbounded recursion that aborts the boot.
fn parse_rule_source_with_refs(
    v: &Value,
    docs: &RuleDocs<'_>,
    refs: &mut Vec<String>,
) -> Result<RuleSource, String> {
    // A bare string is a reference to another `material_rule` document.
    if let Some(id) = v.as_str() {
        if let Some(why) = reference_cycle("worldgen/material_rule", refs, id) {
            return Err(why);
        }
        let doc = docs.resolve("worldgen/material_rule", id)?;
        refs.push(id.to_string());
        let parsed = parse_rule_source_with_refs(&doc, docs, refs);
        refs.pop();
        return parsed;
    }
    let ty = v["type"]
        .as_str()
        .ok_or_else(|| format!("rule without `type`: {v}"))?;
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    Ok(match ty {
        "bandlands" => RuleSource::Bandlands,
        "block" => RuleSource::Block(parse_state(&v["result_state"])),
        "sequence" => {
            let list = v["sequence"]
                .as_array()
                .ok_or_else(|| format!("sequence without `sequence` list: {v}"))?;
            let mut rules = Vec::with_capacity(list.len());
            for child in list {
                rules.push(parse_rule_source_with_refs(child, docs, refs)?);
            }
            RuleSource::Sequence(rules)
        }
        "ore_vein" => RuleSource::OreVein {
            ore_block: parse_state(&v["ore_block"]),
            raw_ore_block: parse_state(&v["raw_ore_block"]),
            filler_block: parse_state(&v["filler_block"]),
            raw_ore_chance: v["raw_ore_chance"].as_f64().unwrap_or(0.02) as f32,
            density: required_str(v, "density", "ore_vein")?,
            richness: required_str(v, "richness", "ore_vein")?,
            filler_gap: required_str(v, "filler_gap", "ore_vein")?,
        },
        "condition" => RuleSource::Condition {
            // A condition can only reference other conditions
            // (`MaterialCondition.CODEC`), so it opens a chain of its own: rule
            // ids staying on `refs` would be compared against condition ids.
            if_true: parse_condition_source_with_refs(&v["if_true"], docs, &mut Vec::new())?,
            then_run: Box::new(parse_rule_source_with_refs(&v["then_run"], docs, refs)?),
        },
        other => return Err(format!("unknown surface rule type {other}")),
    })
}

/// The cycle check for one open reference chain: `refs` are the document ids
/// being parsed, in reference order, and `id` is the document about to be
/// entered. `None` when `id` is not already open; otherwise the load error
/// naming the cycle (`reference cycle: minecraft:a -> minecraft:b -> minecraft:a`).
fn reference_cycle(layer: &str, refs: &[String], id: &str) -> Option<String> {
    refs.iter()
        .any(|open| open == id)
        .then(|| format!("{layer}: reference cycle: {} -> {id}", refs.join(" -> ")))
}

/// One required string field of a material rule/condition document.
fn required_str(v: &Value, key: &str, context: &str) -> Result<String, String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("{context}: `{key}` must be a string, got {}", &v[key]))
}

/// One required numeric field of a material rule/condition document.
fn required_f64(v: &Value, key: &str, context: &str) -> Result<f64, String> {
    v.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{context}: `{key}` must be a number, got {}", &v[key]))
}

/// One required integer field of a material rule/condition document.
fn required_i32(v: &Value, key: &str, context: &str) -> Result<i32, String> {
    v.get(key)
        .and_then(Value::as_i64)
        .map(|n| n as i32)
        .ok_or_else(|| format!("{context}: `{key}` must be an integer, got {}", &v[key]))
}

/// One required boolean field of a material rule/condition document.
fn required_bool(v: &Value, key: &str, context: &str) -> Result<bool, String> {
    v.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{context}: `{key}` must be a boolean, got {}", &v[key]))
}

/// `ConditionSource.CODEC` over the embedded
/// biome table.
pub fn parse_condition_source(v: &Value) -> Result<ConditionSource, String> {
    let biome_id = |name: &str| {
        let id = if name.contains(':') {
            name.to_string()
        } else {
            format!("minecraft:{name}")
        };
        mc_data::synced::biome_id(&id)
    };
    let document = |_layer: &str, _id: &str| None;
    parse_condition_source_with_resolver(
        v,
        &RuleDocs {
            biome_id: &biome_id,
            document: &document,
        },
    )
}

fn parse_condition_source_with_resolver(
    v: &Value,
    docs: &RuleDocs<'_>,
) -> Result<ConditionSource, String> {
    parse_condition_source_with_refs(v, docs, &mut Vec::new())
}

/// [`parse_condition_source_with_resolver`] with the `material_condition`
/// chain open above `v` in `refs`; the same expressible-cycle reasoning as
/// [`parse_rule_source_with_refs`] applies (31-39`).
fn parse_condition_source_with_refs(
    v: &Value,
    docs: &RuleDocs<'_>,
    refs: &mut Vec<String>,
) -> Result<ConditionSource, String> {
    // `MaterialCondition.CODEC`'s holder form.
    if let Some(id) = v.as_str() {
        if let Some(why) = reference_cycle("worldgen/material_condition", refs, id) {
            return Err(why);
        }
        let doc = docs.resolve("worldgen/material_condition", id)?;
        refs.push(id.to_string());
        let parsed = parse_condition_source_with_refs(&doc, docs, refs);
        refs.pop();
        return parsed;
    }
    let ty = v["type"]
        .as_str()
        .ok_or_else(|| format!("condition without `type`: {v}"))?;
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    Ok(match ty {
        "biome" => {
            // `ResourceKey.codec(BIOME).listOf()` — DFU list codecs accept a
            // bare element as well as a list.
            let entry = &v["biome_is"];
            let names: Vec<&str> = match entry {
                Value::Array(a) => a
                    .iter()
                    .map(|e| {
                        e.as_str()
                            .ok_or_else(|| format!("biome_is entry: expected a biome id, got {e}"))
                    })
                    .collect::<Result<_, _>>()?,
                Value::String(s) => vec![s.as_str()],
                other => {
                    return Err(format!("biome_is: expected a biome id or a list, got {other}"))
                }
            };
            let mut ids = Vec::with_capacity(names.len());
            for name in names {
                let id = (docs.biome_id)(name).ok_or_else(|| {
                    format!("biome {name} is not in the overlaid minecraft:worldgen/biome registry")
                })?;
                ids.push(id);
            }
            ConditionSource::Biome(ids)
        }
        "noise_threshold" => ConditionSource::NoiseThreshold {
            noise: required_str(v, "noise", "noise_threshold")?,
            min_threshold: required_f64(v, "min_threshold", "noise_threshold")?,
            max_threshold: v["max_threshold"].as_f64().unwrap_or(f64::MAX),
            is_3d: v["is_3d"].as_bool().unwrap_or(false),
        },
        "vertical_gradient" => ConditionSource::VerticalGradient {
            random_name: required_str(v, "random_name", "vertical_gradient")?,
            true_at_and_below: VerticalAnchor::from_json(&v["true_at_and_below"])?,
            false_at_and_above: VerticalAnchor::from_json(&v["false_at_and_above"])?,
        },
        "y_above" => ConditionSource::Y {
            anchor: VerticalAnchor::from_json(&v["anchor"])?,
            surface_depth_multiplier: required_i32(v, "surface_depth_multiplier", "y_above")?,
            add_stone_depth: required_bool(v, "add_stone_depth", "y_above")?,
        },
        "water" => ConditionSource::Water {
            offset: required_i32(v, "offset", "water")?,
            surface_depth_multiplier: required_i32(v, "surface_depth_multiplier", "water")?,
            add_stone_depth: required_bool(v, "add_stone_depth", "water")?,
        },
        "temperature" => ConditionSource::Temperature,
        "steep" => ConditionSource::Steep,
        "not" => ConditionSource::Not(Box::new(parse_condition_source_with_refs(
            &v["invert"],
            docs,
            refs,
        )?)),
        "hole" => ConditionSource::Hole,
        "above_preliminary_surface" => ConditionSource::AbovePreliminarySurface,
        "stone_depth" => ConditionSource::StoneDepth {
            offset: required_i32(v, "offset", "stone_depth")?,
            add_surface_depth: required_bool(v, "add_surface_depth", "stone_depth")?,
            secondary_depth_range: required_i32(v, "secondary_depth_range", "stone_depth")?,
            surface_type: match required_str(v, "surface_type", "stone_depth")?.as_str() {
                "ceiling" => CaveSurface::Ceiling,
                "floor" => CaveSurface::Floor,
                other => return Err(format!("stone_depth: unknown surface_type {other}")),
            },
        },
        other => return Err(format!("unknown surface condition type {other}")),
    })
}

/// `SurfaceRules.Context`.
pub struct Context<'a> {
    pub system: &'a SurfaceSystem,
    pub chunk: &'a mut ProtoChunkSections,
    pub noise_chunk: &'a mut NoiseChunk,
    pub gen_min_y: i32,
    pub gen_height: i32,
    /// `lastUpdateXZ` — starts at `Long.MIN_VALUE`.
    last_update_xz: i64,
    last_update_y: i64,
    block_x: i32,
    block_z: i32,
    surface_depth: i32,
    last_surface_depth2_update: i64,
    surface_secondary: f64,
    last_min_surface_level_update: i64,
    min_surface_level: i32,
    pub block_y: i32,
    pub water_height: i32,
    pub stone_depth_below: i32,
    pub stone_depth_above: i32,
    /// Cached bottom of the current stone run for lazy `stone_depth_below` (`i32::MAX` = uncomputed).
    next_ceiling_stone_y: i32,
    col_xz: usize,
    /// `MaterialRuleContext.getBiome` memoizes on first use after `updateY`
    biome: Option<u16>,
    /// Thresholds on the same noise share its sample, not only a boolean.
    noise_samples: &'a mut [NoiseSample],
    /// The `BiomeManager` inputs: `SurfaceSystem.buildSurface` passes
    /// `biomeManager::getBiome`, whose
    /// `NoiseBiomeSource` is `LevelReader.getNoiseBiome` — the chunk biome
    /// palette, falling back to the generator's `BiomeSource` for quart
    /// columns outside this chunk.
    pub biome_source: &'a BiomeSource,
    pub sampler: &'a Sampler,
    pub zoom_seed: i64,
    /// Neighbour palettes for quart columns outside this chunk
    /// (`LevelReader.getNoiseBiome`).
    pub biome_cache: &'a mut crate::chunk::BiomePaletteCache,
    /// The biome zoom's corner fiddles for the last parent cell ([`crate::biome_manager::zoom_quart_memo`]): the blocks
    /// of one 4×4×4 quart cell share them.
    zoom_memo: crate::biome_manager::ZoomFiddleMemo,
    /// Per-chunk table of zoom parent columns (3×3 interior, or 5×5 full-chunk when
    /// all 8 neighbour biome palettes are cached; see [`Self::uniform_biome`]).
    uniform_cells: Vec<u32>,
    /// Y slots per parent column of [`Self::uniform_cells`].
    uniform_ny: i32,
    /// When the chunk and its reachable 1-quart neighbour border contain only a single
    /// biome, `biome_at` returns it directly without zoom or cell lookup.
    single_biome: Option<u16>,
    /// Already-cached 3×3 neighbour biome palettes (`(dz + 1) * 3 + (dx + 1)`, center `[4]` unused).
    neighbor_palettes: [Option<Arc<Vec<[u16; 64]>>>; 9],
    /// True iff all 8 surrounding chunk biome palettes were present in cache at pass start.
    neighbors_cached: bool,
}

/// [`Context::uniform_cells`] entry not computed yet.
const CELL_UNKNOWN: u32 = u32::MAX;
/// [`Context::uniform_cells`] entry whose eight corners do not all hold one biome.
const CELL_MIXED: u32 = u32::MAX - 1;

impl<'a> Context<'a> {
    pub fn new(
        system: &'a SurfaceSystem,
        chunk: &'a mut ProtoChunkSections,
        noise_chunk: &'a mut NoiseChunk,
        biome_source: &'a BiomeSource,
        sampler: &'a Sampler,
        zoom_seed: i64,
        gen_min_y: i32,
        gen_height: i32,
        biome_cache: &'a mut crate::chunk::BiomePaletteCache,
        noise_samples: &'a mut [NoiseSample],
    ) -> Self {
        Self {
            uniform_cells: Vec::new(),
            uniform_ny: 0,
            single_biome: None,
            neighbor_palettes: [const { None }; 9],
            neighbors_cached: false,
            system,
            chunk,
            noise_chunk,
            gen_min_y,
            gen_height,
            last_update_xz: i64::MIN,
            last_update_y: i64::MIN,
            block_x: 0,
            block_z: 0,
            surface_depth: 0,
            // `lastUpdateXZ - 1` in Java wraps at Long.MIN_VALUE; `!=` against
            // the (already bumped) counter recomputes on first use either way.
            last_surface_depth2_update: i64::MIN,
            surface_secondary: 0.0,
            last_min_surface_level_update: i64::MIN,
            min_surface_level: 0,
            block_y: 0,
            water_height: 0,
            stone_depth_below: 0,
            stone_depth_above: 0,
            next_ceiling_stone_y: i32::MAX,
            col_xz: 0,
            biome: None,
            noise_samples,
            biome_source,
            sampler,
            zoom_seed,
            biome_cache,
            zoom_memo: Default::default(),
        }
    }

    /// Turn on the biome shortcut for a full-chunk pass, returning
    /// `(present_biomes_mask, single_biome)` when all 8 neighbour biome palettes
    /// are already cached (always true during `GenDriver::Surface`, since
    /// `SURFACE` requires `BIOMES@1`).
    pub(crate) fn enable_uniform_biomes(&mut self) -> (Option<[u64; 4]>, Option<u16>) {
        let cx = self.chunk.chunk_x;
        let cz = self.chunk.chunk_z;
        let sec_count = self.chunk.section_count();
        let mut all_neighbors = true;
        for dz in -1..=1i32 {
            for dx in -1..=1i32 {
                if dx == 0 && dz == 0 {
                    continue;
                }
                let idx = ((dz + 1) * 3 + (dx + 1)) as usize;
                match self.biome_cache.get_cached_palette((cx + dx, cz + dz)) {
                    Some(p) if p.len() >= sec_count => self.neighbor_palettes[idx] = Some(p),
                    _ => {
                        all_neighbors = false;
                    }
                }
            }
        }
        self.neighbors_cached = all_neighbors;

        if all_neighbors {
            let mut present = [0u64; 4];
            let mut all_under_256 = true;
            let mut first_biome: Option<u16> = None;
            let mut single = true;
            let mut visit = |b: u16| {
                match first_biome {
                    None => first_biome = Some(b),
                    Some(fb) if fb != b => single = false,
                    _ => {}
                }
                let bi = b as usize;
                if bi < 256 {
                    present[bi >> 6] |= 1u64 << (bi & 63);
                } else {
                    all_under_256 = false;
                }
            };
            for s in 0..sec_count {
                for &b in self.chunk.biome_section(s) {
                    visit(b);
                }
            }
            // Scan the 1-quart reachable outer border across the 8 cached neighbours.
            // Palette pack order is `((qy << 2) | qz) << 2 | qx`.
            for dz in -1..=1i32 {
                for dx in -1..=1i32 {
                    if dx == 0 && dz == 0 {
                        continue;
                    }
                    let idx = ((dz + 1) * 3 + (dx + 1)) as usize;
                    let pal = self.neighbor_palettes[idx].as_ref().unwrap();
                    let xs: &[usize] = match dx {
                        -1 => &[3],
                        1 => &[0],
                        _ => &[0, 1, 2, 3],
                    };
                    let zs: &[usize] = match dz {
                        -1 => &[3],
                        1 => &[0],
                        _ => &[0, 1, 2, 3],
                    };
                    for sec in pal.iter().take(sec_count) {
                        for qy in 0..4usize {
                            let y_off = qy << 4;
                            for &qz in zs {
                                let yz_off = y_off | (qz << 2);
                                for &qx in xs {
                                    visit(sec[yz_off | qx]);
                                }
                            }
                        }
                    }
                }
            }
            if single {
                if let Some(fb) = first_biome {
                    self.single_biome = Some(fb);
                    return (all_under_256.then_some(present), Some(fb));
                }
            }
            self.uniform_ny = (self.chunk.height >> 2) + 1;
            self.uniform_cells = vec![CELL_UNKNOWN; 25 * self.uniform_ny as usize];
            return (all_under_256.then_some(present), None);
        }

        self.uniform_ny = (self.chunk.height >> 2) + 1;
        self.uniform_cells = vec![CELL_UNKNOWN; 9 * self.uniform_ny as usize];
        (None, None)
    }

    #[inline(always)]
    fn cached_quart_biome(&self, qx: i32, qy: i32, qz: i32) -> u16 {
        let dx = (qx >> 2) - self.chunk.chunk_x;
        let dz = (qz >> 2) - self.chunk.chunk_z;
        if dx == 0 && dz == 0 {
            self.chunk.get_noise_biome(qx, qy, qz)
        } else {
            let idx = ((dz + 1) * 3 + (dx + 1)) as usize;
            let pal = self.neighbor_palettes[idx].as_deref().unwrap();
            crate::chunk::palette_get_noise_biome(
                pal,
                self.chunk.min_y,
                self.chunk.height,
                qx,
                qy,
                qz,
            )
        }
    }

    /// The biome `biome_at` returns when the zoom cannot matter: the block's parent cell has all eight corner quarts
    /// holding one biome, so whichever corner wins the fiddled-distance race resolves to that biome. Covers all 256
    /// columns when the 8 neighbour palettes are cached (5×5 parent grid), or the 144 interior columns (3×3) otherwise.
    #[inline]
    fn uniform_biome(&mut self, x: i32, y: i32, z: i32) -> Option<u16> {
        if let Some(b) = self.single_biome {
            return Some(b);
        }
        let parent_x = x.wrapping_sub(2) >> 2;
        let parent_z = z.wrapping_sub(2) >> 2;
        let local_x = parent_x.wrapping_sub(self.chunk.chunk_x << 2);
        let local_z = parent_z.wrapping_sub(self.chunk.chunk_z << 2);
        let parent_y = y.wrapping_sub(2) >> 2;
        let slot = parent_y.wrapping_sub((self.chunk.min_y >> 2) - 1);
        if (slot as u32) >= self.uniform_ny as u32 {
            return None;
        }
        let index = if self.neighbors_cached {
            let gx = local_x + 1;
            let gz = local_z + 1;
            if (gx as u32) > 4 || (gz as u32) > 4 {
                return None;
            }
            ((gz * 5 + gx) * self.uniform_ny + slot) as usize
        } else {
            if (local_x as u32) > 2 || (local_z as u32) > 2 {
                return None;
            }
            ((local_z * 3 + local_x) * self.uniform_ny + slot) as usize
        };
        let mut entry = self.uniform_cells[index];
        if entry == CELL_UNKNOWN {
            let first = if self.neighbors_cached {
                self.cached_quart_biome(parent_x, parent_y, parent_z)
            } else {
                self.chunk.get_noise_biome(parent_x, parent_y, parent_z)
            };
            let mut uniform = true;
            if self.neighbors_cached {
                'corners_n: for dx in 0..2 {
                    for dy in 0..2 {
                        for dz in 0..2 {
                            if self.cached_quart_biome(parent_x + dx, parent_y + dy, parent_z + dz) != first {
                                uniform = false;
                                break 'corners_n;
                            }
                        }
                    }
                }
            } else {
                let chunk = &*self.chunk;
                'corners: for dx in 0..2 {
                    for dy in 0..2 {
                        for dz in 0..2 {
                            if chunk.get_noise_biome(parent_x + dx, parent_y + dy, parent_z + dz) != first {
                                uniform = false;
                                break 'corners;
                            }
                        }
                    }
                }
            }
            entry = if uniform { first as u32 } else { CELL_MIXED };
            self.uniform_cells[index] = entry;
        }
        (entry != CELL_MIXED).then_some(entry as u16)
    }

    /// Forget the cached interior cells; only needed by code that rewrites the chunk's biome palette mid-pass.
    #[cfg(test)]
    fn invalidate_biome_cells(&mut self) {
        self.single_biome = None;
        self.uniform_cells.fill(CELL_UNKNOWN);
    }

    /// `BiomeManager.getBiome` through `LevelReader.getNoiseBiome`
    /// zoom to quart
    /// coords, use this chunk's palette when in range (with the vanilla
    /// quart-Y clamp) and the neighbour chunk's
    /// palette otherwise.
    pub fn biome_at(&mut self, x: i32, y: i32, z: i32) -> u16 {
        if let Some(biome) = self.uniform_biome(x, y, z) {
            return biome;
        }
        self.zoom_biome(x, y, z)
    }

    /// [`Self::biome_at`] through the zoom, without the interior-cell shortcut.
    fn zoom_biome(&mut self, x: i32, y: i32, z: i32) -> u16 {
        let (qx, qy, qz) = crate::biome_manager::zoom_quart_memo(&mut self.zoom_memo, self.zoom_seed, x, y, z);
        // The quart-Y clamp is the *chunk's* range (`ChunkAccess.getNoiseBiome`) — the level height, not the surface
        // context's noise band.
        let quart_min_y = self.chunk.min_y >> 2;
        let quart_max_y = quart_min_y + (self.chunk.height >> 2) - 1;
        let qy = qy.clamp(quart_min_y, quart_max_y);
        if (qx >> 2) == self.chunk.chunk_x && (qz >> 2) == self.chunk.chunk_z {
            self.chunk.get_noise_biome(qx, qy, qz)
        } else {
            // Vanilla reads the *neighbour chunk's stored palette* here; the
            // cache fills those palettes in vanilla order (see
            // `BiomePaletteCache`).
            self.biome_cache.get_noise_biome(
                self.biome_source,
                self.sampler,
                self.chunk.min_y,
                self.chunk.height,
                qx,
                qy,
                qz,
            )
        }
    }

    /// `Context.updateXZ` using a pre-computed `surface_depth` (from batched 16×16 SIMD
    /// `surface_noise` in `SurfaceSystem::build_surface`, `EG7`).
    #[inline]
    pub(crate) fn update_xz_with_depth(&mut self, block_x: i32, block_z: i32, surface_depth: i32) {
        self.last_update_xz += 1;
        self.last_update_y += 1;
        self.block_x = block_x;
        self.block_z = block_z;
        self.surface_depth = surface_depth;
    }

    /// `Context.updateXZ`.
    pub fn update_xz(&mut self, block_x: i32, block_z: i32) {
        self.last_update_xz += 1;
        self.last_update_y += 1;
        self.block_x = block_x;
        self.block_z = block_z;
        self.surface_depth = self.system.get_surface_depth(block_x, block_z);
    }

    /// `MaterialRuleContext.updateY`
    /// invalidate the biome supplier without resolving a biome for unused rules.
    pub fn update_y(&mut self, stone_depth_above: i32, stone_depth_below: i32, water_height: i32, block_y: i32) {
        self.last_update_y += 1;
        self.biome = None;
        self.block_y = block_y;
        self.water_height = water_height;
        self.stone_depth_below = stone_depth_below;
        self.stone_depth_above = stone_depth_above;
    }

    /// Like [`Self::update_y`], deferring `stone_run_bottom` until a ceiling `StoneDepth`
    /// condition actually reads `stone_depth_below`.
    #[inline(always)]
    pub(crate) fn update_y_lazy(&mut self, stone_depth_above: i32, water_height: i32, block_y: i32) {
        self.last_update_y += 1;
        self.biome = None;
        self.block_y = block_y;
        self.water_height = water_height;
        self.stone_depth_above = stone_depth_above;
        self.stone_depth_below = -1;
    }

    #[inline(always)]
    pub(crate) fn reset_ceiling_run(&mut self, col_xz: usize) {
        self.col_xz = col_xz;
        self.next_ceiling_stone_y = i32::MAX;
    }

    #[inline(always)]
    pub(crate) fn invalidate_ceiling_run(&mut self) {
        self.next_ceiling_stone_y = i32::MAX;
    }

    #[inline]
    fn get_stone_depth_below(&mut self) -> i32 {
        if self.stone_depth_below >= 0 {
            return self.stone_depth_below;
        }
        let y = self.block_y;
        if self.next_ceiling_stone_y >= y {
            self.next_ceiling_stone_y = crate::surface_system::stone_run_bottom(self.chunk, self.col_xz, y - 1);
        }
        let d = y - self.next_ceiling_stone_y + 1;
        self.stone_depth_below = d;
        d
    }

    /// `MaterialRuleContext.getBiome`
    fn get_biome(&mut self) -> u16 {
        if let Some(biome) = self.biome {
            return biome;
        }
        let biome = self.biome_at(self.block_x, self.block_y, self.block_z);
        self.biome = Some(biome);
        biome
    }

    /// `MaterialRuleContext.getNoiseSampler`, `createNoiseSampler2d` and
    /// `createNoiseSampler3d`
    /// Slots are distinct for 2D and 3D sampling of the same noise.
    fn sample_noise(&mut self, slot: usize, noise: &NoiseStack, is_3d: bool) -> f64 {
        let (update, y) = if is_3d {
            (self.last_update_y, self.block_y)
        } else {
            (self.last_update_xz, 0)
        };
        let sample = &mut self.noise_samples[slot];
        if let Some((last_update, value)) = *sample {
            if last_update == update {
                return value;
            }
        }
        let value = noise.get(self.block_x as f64, y as f64, self.block_z as f64) as f64;
        *sample = Some((update, value));
        value
    }

    /// `Context.getSurfaceSecondary`.
    fn get_surface_secondary(&mut self) -> f64 {
        if self.last_surface_depth2_update != self.last_update_xz {
            self.last_surface_depth2_update = self.last_update_xz;
            self.surface_secondary = self.system.get_surface_secondary(self.block_x, self.block_z);
        }
        self.surface_secondary
    }

    /// Return `Some(min_surface_level)` once computed for this `(x, z)` column.
    #[inline(always)]
    pub(crate) fn cached_min_surface_level(&self) -> Option<i32> {
        (self.last_min_surface_level_update == self.last_update_xz).then_some(self.min_surface_level)
    }

    /// `Context.getMinSurfaceLevel`.
    pub fn get_min_surface_level(&mut self) -> i32 {
        if self.last_min_surface_level_update != self.last_update_xz {
            self.last_min_surface_level_update = self.last_update_xz;
            let preliminary_surface_level = self.noise_chunk.chunk_surface_level(self.block_x, self.block_z);
            self.min_surface_level = mth::floor_f32(preliminary_surface_level) + self.surface_depth - 8;
        }
        self.min_surface_level
    }

    /// `WorldGenerationContext.getMinGenY`.
    pub fn get_min_gen_y(&self) -> i32 {
        self.gen_min_y
    }

    /// `WorldGenerationContext.getGenDepth`.
    pub fn get_gen_depth(&self) -> i32 {
        self.gen_height
    }

    pub fn get_sea_level(&self) -> i32 {
        self.system.get_sea_level()
    }
}

/// Which context counter a `LazyCondition` is keyed on
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LazyKind {
    Xz,
    /// Vanilla's `LazyYCondition`. Every node of the compiled tree is tested at most once per `updateY` (a `Test` is
    /// visited once per block, and `updateXZ` bumps the Y counter as well), so a Y-keyed memo can never hit; the
    /// expensive shared inputs (biome, noise samples, preliminary surface) are memoized in the [`Context`] itself.
    /// The result is therefore computed straight from the context, skipping the stamp compare and the result store.
    Y,
}

/// `Condition`.
#[derive(Clone, Debug)]
pub enum ConditionKind {
    /// `BiomeConditionSource`.
    Biome(Box<[u64]>),
    /// `NoiseThresholdConditionSource`; `is_3d` selects the
    /// 3D sampler keyed on `blockY` (26.2).
    NoiseThreshold {
        noise_slot: usize,
        noise: NoiseStack,
        min_threshold: f64,
        max_threshold: f64,
        is_3d: bool,
    },
    /// `VerticalGradientConditionSource`.
    VerticalGradient {
        true_at_and_below: i32,
        false_at_and_above: i32,
        random_factory: PositionalRandomFactory,
    },
    /// `YConditionSource`.
    Y {
        anchor_y: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    /// `WaterConditionSource`.
    Water {
        offset: i32,
        surface_depth_multiplier: i32,
        add_stone_depth: bool,
    },
    /// `TemperatureHelperCondition`.
    Temperature,
    /// `SteepMaterialCondition`.
    Steep,
    /// `NotCondition`.
    Not(Box<LazyCondition>),
    /// `HoleCondition`.
    Hole,
    /// `AbovePreliminarySurfaceCondition`.
    AbovePreliminarySurface,
    /// `StoneDepthCondition`.
    StoneDepth {
        offset: i32,
        add_surface_depth: bool,
        secondary_depth_range: i32,
        ceiling: bool,
    },
}

/// `LazyCondition` wrapper: recomputes only when
/// the keyed context counter changed.
#[derive(Clone, Debug)]
pub struct LazyCondition {
    kind: ConditionKind,
    lazy: LazyKind,
    last_update: i64,
    result: Option<bool>,
}

impl LazyCondition {
    fn new(kind: ConditionKind) -> Self {
        let lazy = match &kind {
            ConditionKind::NoiseThreshold { is_3d: true, .. } => LazyKind::Y,
            ConditionKind::NoiseThreshold { is_3d: false, .. } | ConditionKind::Steep => LazyKind::Xz,
            // `Not` wraps a target that has its own cache; the Y counter also
            // advances on every XZ update, so it is always a safe key
            _ => LazyKind::Y,
        };
        Self {
            kind,
            lazy,
            last_update: i64::MIN,
            result: None,
        }
    }

    fn reset(&mut self) {
        self.result = None;
        if let ConditionKind::Not(target) = &mut self.kind {
            target.reset();
        }
    }

    /// `LazyCondition.test`.
    #[inline]
    pub fn test(&mut self, ctx: &mut Context) -> bool {
        if self.lazy == LazyKind::Y {
            return compute_condition(&mut self.kind, ctx);
        }
        let last = ctx.last_update_xz;
        if last == self.last_update {
            if let Some(r) = self.result {
                return r;
            }
        }
        self.last_update = last;
        let r = compute_condition(&mut self.kind, ctx);
        self.result = Some(r);
        r
    }
}

/// Biome, noise and temperature consumers of the context's shared suppliers:
/// `BiomeCondition.compile`, `NoiseThresholdCondition.compile`, `TemperatureCondition.compile`
fn compute_condition(kind: &mut ConditionKind, ctx: &mut Context) -> bool {
    match kind {
        ConditionKind::Biome(biomes) => {
            let id = ctx.get_biome() as usize;
            biomes.get(id / 64).is_some_and(|word| word & (1 << (id % 64)) != 0)
        }
        ConditionKind::NoiseThreshold {
            noise_slot,
            noise,
            min_threshold,
            max_threshold,
            is_3d,
        } => {
            let value = ctx.sample_noise(*noise_slot, noise, *is_3d);
            value >= *min_threshold && value <= *max_threshold
        }
        ConditionKind::VerticalGradient {
            true_at_and_below,
            false_at_and_above,
            random_factory,
        } => {
            let block_y = ctx.block_y;
            if block_y <= *true_at_and_below {
                return true;
            }
            if block_y >= *false_at_and_above {
                return false;
            }
            gradient_random(ctx, *true_at_and_below, *false_at_and_above, random_factory)
        }
        ConditionKind::Y {
            anchor_y,
            surface_depth_multiplier,
            add_stone_depth,
        } => {
            ctx.block_y
                + if *add_stone_depth { ctx.stone_depth_above } else { 0 }
                >= *anchor_y + ctx.surface_depth * *surface_depth_multiplier
        }
        ConditionKind::Water {
            offset,
            surface_depth_multiplier,
            add_stone_depth,
        } => {
            ctx.water_height == i32::MIN
                || ctx.block_y + if *add_stone_depth { ctx.stone_depth_above } else { 0 }
                    >= ctx.water_height + *offset + ctx.surface_depth * *surface_depth_multiplier
        }
        ConditionKind::Temperature => {
            let biome = ctx.get_biome();
            ctx.system.cold_enough_to_snow(biome, ctx.block_x, ctx.block_y, ctx.block_z)
        }
        ConditionKind::Steep => steep(ctx),
        ConditionKind::Not(target) => !target.test(ctx),
        ConditionKind::Hole => ctx.surface_depth <= 0,
        ConditionKind::AbovePreliminarySurface => ctx.block_y >= ctx.get_min_surface_level(),
        ConditionKind::StoneDepth {
            offset,
            add_surface_depth,
            secondary_depth_range,
            ceiling,
        } => {
            let stone_depth = if *ceiling {
                ctx.get_stone_depth_below()
            } else {
                ctx.stone_depth_above
            };
            let surface_depth = if *add_surface_depth { ctx.surface_depth } else { 0 };
            let secondary_surface_depth = if *secondary_depth_range == 0 {
                0
            } else {
                mth::map(
                    ctx.get_surface_secondary(),
                    -1.0,
                    1.0,
                    0.0,
                    *secondary_depth_range as f64,
                ) as i32
            };
            stone_depth <= 1 + *offset + surface_depth + secondary_surface_depth
        }
    }
}

/// The in-between band of `VerticalGradientConditionSource`: a positional random decides
#[inline(never)]
fn gradient_random(ctx: &Context, true_at_and_below: i32, false_at_and_above: i32, random_factory: &PositionalRandomFactory) -> bool {
    let block_y = ctx.block_y;
    let probability = mth::map(
        block_y as f64,
        true_at_and_below as f64,
        false_at_and_above as f64,
        1.0,
        0.0,
    );
    let mut random = random_factory.at(ctx.block_x, block_y, ctx.block_z);
    (random.next_float() as f64) < probability
}

/// `SteepMaterialCondition`.
#[inline(never)]
fn steep(ctx: &Context) -> bool {
    let chunk_block_x = (ctx.block_x & 15) as usize;
    let chunk_block_z = (ctx.block_z & 15) as usize;
    let z_north = chunk_block_z.saturating_sub(1);
    let z_south = (chunk_block_z + 1).min(15);
    let height_north = ctx.chunk.world_surface_wg[chunk_block_x + z_north * 16];
    let height_south = ctx.chunk.world_surface_wg[chunk_block_x + z_south * 16];
    if height_south >= height_north + 4 {
        return true;
    }
    let x_west = chunk_block_x.saturating_sub(1);
    let x_east = (chunk_block_x + 1).min(15);
    let height_west = ctx.chunk.world_surface_wg[x_west + chunk_block_z * 16];
    let height_east = ctx.chunk.world_surface_wg[x_east + chunk_block_z * 16];
    height_west >= height_east + 4
}

impl ConditionSource {
    /// `NoiseThresholdCondition.compile`
    /// resolve noises and per-name random factories from `RandomState`.
    fn compile(
        &self,
        rs: &mut RandomState,
        gen_min_y: i32,
        gen_height: i32,
        sea_level: i32,
        slots: &mut NoiseSlots,
    ) -> LazyCondition {
        let kind = match self {
            ConditionSource::Biome(biomes) => {
                // Unlike the vanilla preset, datapack biome IDs can exceed 127.
                let n = biomes.iter().max().map_or(0, |&id| id as usize / 64 + 1);
                let mut words = vec![0; n].into_boxed_slice();
                for &id in biomes {
                    let id = id as usize;
                    words[id / 64] |= 1 << (id % 64);
                }
                ConditionKind::Biome(words)
            }
            ConditionSource::NoiseThreshold {
                noise,
                min_threshold,
                max_threshold,
                is_3d,
            } => {
                let id = if noise.contains(':') { noise.clone() } else { format!("minecraft:{noise}") };
                let next = slots.len();
                ConditionKind::NoiseThreshold {
                    noise_slot: *slots.entry((id, *is_3d)).or_insert(next),
                    noise: rs.get_or_create_noise263(noise).clone(),
                    min_threshold: *min_threshold,
                    max_threshold: *max_threshold,
                    is_3d: *is_3d,
                }
            }
            ConditionSource::VerticalGradient {
                random_name,
                true_at_and_below,
                false_at_and_above,
            } => ConditionKind::VerticalGradient {
                true_at_and_below: true_at_and_below.resolve_y(gen_min_y, gen_height, sea_level),
                false_at_and_above: false_at_and_above.resolve_y(gen_min_y, gen_height, sea_level),
                random_factory: rs.get_or_create_random_factory(random_name),
            },
            ConditionSource::Y {
                anchor,
                surface_depth_multiplier,
                add_stone_depth,
            } => ConditionKind::Y {
                anchor_y: anchor.resolve_y(gen_min_y, gen_height, sea_level),
                surface_depth_multiplier: *surface_depth_multiplier,
                add_stone_depth: *add_stone_depth,
            },
            ConditionSource::Water {
                offset,
                surface_depth_multiplier,
                add_stone_depth,
            } => ConditionKind::Water {
                offset: *offset,
                surface_depth_multiplier: *surface_depth_multiplier,
                add_stone_depth: *add_stone_depth,
            },
            ConditionSource::Temperature => ConditionKind::Temperature,
            ConditionSource::Steep => ConditionKind::Steep,
            ConditionSource::Not(target) => {
                ConditionKind::Not(Box::new(target.compile(rs, gen_min_y, gen_height, sea_level, slots)))
            }
            ConditionSource::Hole => ConditionKind::Hole,
            ConditionSource::AbovePreliminarySurface => ConditionKind::AbovePreliminarySurface,
            ConditionSource::StoneDepth {
                offset,
                add_surface_depth,
                secondary_depth_range,
                surface_type,
            } => ConditionKind::StoneDepth {
                offset: *offset,
                add_surface_depth: *add_surface_depth,
                secondary_depth_range: *secondary_depth_range,
                ceiling: *surface_type == CaveSurface::Ceiling,
            },
        };
        LazyCondition::new(kind)
    }
}

/// `SurfaceRule`, compiled to a flat program.
///
/// The vanilla tree (`SequenceRule`, `TestRule`, `StateRule`, ...) is laid out in depth-first order, one [`Op`] per
/// leaf or test. A failed test continues at the end of its followup — which is exactly where the tree evaluation
/// goes on, the next sibling of the test (or of the nearest enclosing sequence element) — so the first rule that
/// yields a state wins, conditions are tested in the same order, and no recursion is needed. A program that falls off
/// its end yields no state.
/// Structurally-verified fast descriptor for Overworld chunks whose live
/// underground rule chain (below `min_surface_level`) is exactly:
/// `bedrock_gradient -> copper_vein -> iron_vein -> deepslate_gradient -> None`.
/// Computed strictly by inspecting the chunk-pruned live `ops`, so any datapack
/// edit or chunk containing `sulfur_caves` automatically falls back to generic `try_apply`.
#[derive(Clone, Copy, Debug)]
struct OverworldUndergroundFast {
    bedrock_true_below: i32,
    bedrock_false_above: i32,
    bedrock_rng: PositionalRandomFactory,
    bedrock_state: BlockState,
    copper_op: usize,
    copper_y_start: i32,
    copper_y_end: i32,
    iron_op: usize,
    iron_y_start: i32,
    iron_y_end: i32,
    deepslate_true_below: i32,
    deepslate_false_above: i32,
    deepslate_rng: PositionalRandomFactory,
    deepslate_state: BlockState,
    /// Optional trailing unconditional fallback block (e.g. `minecraft:stone` in 26.4 `overworld.json`).
    fallback_state: Option<BlockState>,
}

#[derive(Clone, Debug)]
pub struct SurfaceRule {
    ops: Vec<Op>,
    /// Per-chunk jump table with dead biome branches pruned out.
    start_pc: usize,
    next_true: Vec<u32>,
    next_false: Vec<u32>,
    /// Reusable scratch for `specialize_for_biomes` (zero per-chunk allocs).
    resolve_scratch: Vec<u32>,
    /// Structurally-verified Overworld underground fast path for the current chunk.
    ow_underground: Option<OverworldUndergroundFast>,
}

/// One instruction of a [`SurfaceRule`] program.
#[derive(Clone, Debug)]
enum Op {
    /// `TestRule`: when the condition fails, control continues at `skip`.
    Test { condition: LazyCondition, skip: u32 },
    /// `StateRule`.
    State(BlockState),
    /// `Bandlands`.
    Bandlands,
    /// 26.3 `OreVeinRule`, carrying its compiled density samplers and the
    /// `PositionalRandomFactory` for `ore`. Yields no state, so control falls through to the next op.
    OreVein(Box<OreVeinEvaluator>),
}

/// `OreVeinRule.compile`'s captured state.
#[derive(Clone)]
pub struct OreVeinEvaluator {
    pub ore_block: BlockState,
    pub raw_ore_block: BlockState,
    pub filler_block: BlockState,
    pub raw_ore_chance: f32,
    density: PointDensitySampler,
    positive_y_band: Option<std::ops::Range<i32>>,
    richness: PointDensitySampler,
    filler_gap: PointDensitySampler,
    pub random: PositionalRandomFactory,
}

impl std::fmt::Debug for OreVeinEvaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OreVeinEvaluator").finish_non_exhaustive()
    }
}

impl OreVeinEvaluator {
    /// `OreVeinRule`.
    #[inline]
    fn apply(&mut self, ctx: &mut Context) -> Option<BlockState> {
        if self.positive_y_band.as_ref().is_some_and(|band| !band.contains(&ctx.block_y)) {
            return None;
        }
        let ctx_pos = crate::density::FunctionContext::new(ctx.block_x, ctx.block_y, ctx.block_z);
        let density = self.density.sample(ctx_pos);
        if density <= 0.0 {
            return None;
        }
        let mut random = self.random.at(ctx.block_x, ctx.block_y, ctx.block_z);
        if random.next_float() > density {
            return None;
        }
        let richness = self.richness.sample(ctx_pos);
        if random.next_float() < richness && self.filler_gap.sample(ctx_pos) < 0.0 {
            return Some(if random.next_float() < self.raw_ore_chance {
                self.raw_ore_block
            } else {
                self.ore_block
            });
        }
        Some(self.filler_block)
    }
}

#[inline(always)]
fn biome_mask_outcome(words: &[u64], present: &[u64; 4], single: Option<u16>) -> Option<bool> {
    if let Some(b) = single {
        let bi = b as usize;
        let hit = words.get(bi >> 6).is_some_and(|w| (w & (1u64 << (bi & 63))) != 0);
        return Some(hit);
    }
    let any = words
        .iter()
        .enumerate()
        .any(|(i, &w)| i < 4 && (w & present[i]) != 0);
    if !any {
        Some(false)
    } else {
        None
    }
}

#[inline(always)]
fn static_condition_outcome(
    kind: &ConditionKind,
    present: &[u64; 4],
    single: Option<u16>,
) -> Option<bool> {
    match kind {
        ConditionKind::Biome(words) => biome_mask_outcome(words, present, single),
        ConditionKind::Not(inner) => {
            static_condition_outcome(&inner.kind, present, single).map(|b| !b)
        }
        _ => None,
    }
}

impl SurfaceRule {
    fn reset(&mut self, origin: (i32, i32, i32), height: i32) {
        let n = self.ops.len();
        self.start_pc = 0;
        for (i, op) in self.ops.iter_mut().enumerate() {
            self.next_true[i] = (i + 1) as u32;
            match op {
                Op::Test { condition, skip } => {
                    condition.reset();
                    self.next_false[i] = *skip;
                }
                Op::OreVein(vein) => {
                    vein.density.reset(origin, height);
                    vein.richness.reset(origin, height);
                    vein.filler_gap.reset(origin, height);
                    self.next_false[i] = (i + 1) as u32;
                }
                Op::State(_) | Op::Bandlands => {
                    self.next_false[i] = (i + 1) as u32;
                }
            }
        }
        self.ow_underground = None;
        if n == 0 {
            self.start_pc = 0;
        }
    }

    /// Prune biome branches that cannot match any biome present in this chunk (and fold
    /// biome branches that always match on single-biome chunks) into `next_true`/`next_false`.
    pub(crate) fn specialize_for_biomes(
        &mut self,
        present: Option<[u64; 4]>,
        single: Option<u16>,
    ) {
        let Some(present) = present else {
            return;
        };
        let n = self.ops.len();
        if n == 0 {
            return;
        }
        self.resolve_scratch.resize(n + 1, n as u32);
        self.resolve_scratch[n] = n as u32;
        for i in (0..n).rev() {
            self.resolve_scratch[i] = match &self.ops[i] {
                Op::Test { condition, skip } => {
                    match static_condition_outcome(&condition.kind, &present, single) {
                        Some(false) => self.resolve_scratch[(*skip as usize).min(n)],
                        Some(true) => self.resolve_scratch[i + 1],
                        None => i as u32,
                    }
                }
                _ => i as u32,
            };
        }
        self.start_pc = self.resolve_scratch[0] as usize;
        for i in 0..n {
            self.next_true[i] = self.resolve_scratch[i + 1];
            if let Op::Test { skip, .. } = &self.ops[i] {
                self.next_false[i] = self.resolve_scratch[(*skip as usize).min(n)];
            }
        }
        self.ow_underground = self.detect_overworld_underground();
    }

    /// Structurally match the chunk-pruned op sequence against Overworld's exact
    /// underground rule chain (`bedrock -> copper -> iron -> above_prelim -> deepslate -> END`).
    fn detect_overworld_underground(&self) -> Option<OverworldUndergroundFast> {
        let n = self.ops.len();
        let p0 = self.start_pc;
        if p0 >= n {
            return None;
        }
        // 1. VerticalGradient(bedrock) -> State(bedrock)
        let (bedrock_true_below, bedrock_false_above, bedrock_rng) = match &self.ops[p0] {
            Op::Test { condition, .. } => match &condition.kind {
                ConditionKind::VerticalGradient {
                    true_at_and_below,
                    false_at_and_above,
                    random_factory,
                } => (*true_at_and_below, *false_at_and_above, *random_factory),
                _ => return None,
            },
            _ => return None,
        };
        let p0_t = self.next_true[p0] as usize;
        let bedrock_state = match self.ops.get(p0_t) {
            Some(Op::State(s)) => *s,
            _ => return None,
        };
        // 2. OreVein #1 (copper)
        let p1 = self.next_false[p0] as usize;
        let (copper_y_start, copper_y_end) = match self.ops.get(p1) {
            Some(Op::OreVein(v)) => {
                let r = v.positive_y_band.as_ref()?;
                (r.start, r.end)
            }
            _ => return None,
        };
        // 3. OreVein #2 (iron)
        let p2 = self.next_true[p1] as usize;
        let (iron_y_start, iron_y_end) = match self.ops.get(p2) {
            Some(Op::OreVein(v)) => {
                let r = v.positive_y_band.as_ref()?;
                (r.start, r.end)
            }
            _ => return None,
        };
        // 4. AbovePreliminarySurface -> [surface] ; on false -> p4
        let p3 = self.next_true[p2] as usize;
        match self.ops.get(p3) {
            Some(Op::Test { condition, .. })
                if matches!(condition.kind, ConditionKind::AbovePreliminarySurface) => {}
            _ => return None,
        }
        // 5. Below preliminary surface: VerticalGradient(deepslate) -> State(deepslate), on false -> END
        let p4 = self.next_false[p3] as usize;
        let (deepslate_true_below, deepslate_false_above, deepslate_rng) = match self.ops.get(p4) {
            Some(Op::Test { condition, .. }) => match &condition.kind {
                ConditionKind::VerticalGradient {
                    true_at_and_below,
                    false_at_and_above,
                    random_factory,
                } => (*true_at_and_below, *false_at_and_above, *random_factory),
                _ => return None,
            },
            _ => return None,
        };
        let p4_t = self.next_true[p4] as usize;
        let deepslate_state = match self.ops.get(p4_t) {
            Some(Op::State(s)) => *s,
            _ => return None,
        };
        let p5 = self.next_false[p4] as usize;
        let fallback_state = if p5 >= n {
            None
        } else {
            // `Op::State` is unconditionally terminal in `try_apply`, so any
            // `Op::State` reached on the false branch is the exact fallback.
            match self.ops.get(p5) {
                Some(Op::State(s)) => Some(*s),
                _ => return None,
            }
        };
        Some(OverworldUndergroundFast {
            bedrock_true_below,
            bedrock_false_above,
            bedrock_rng,
            bedrock_state,
            copper_op: p1,
            copper_y_start,
            copper_y_end,
            iron_op: p2,
            iron_y_start,
            iron_y_end,
            deepslate_true_below,
            deepslate_false_above,
            deepslate_rng,
            deepslate_state,
            fallback_state,
        })
    }

    #[inline(always)]
    pub(crate) fn has_overworld_underground_fast(&self) -> bool {
        self.ow_underground.is_some()
    }

    /// Bulk 8-block Y-span underground evaluator for Overworld columns strictly below
    /// `ctx.min_surface_level` (`EG6`): once `y < msl`, `y` monotonically decreases down to
    /// `end_y` and `try_apply_overworld_underground` never reads biome/depth/water_height.
    /// Uses `RuntimeOreVeinFast::cell_can_have_vein` once per 8-block cell to skip no-op
    /// stone cells in O(1) and bulk-convert `default_block -> deepslate` in `[-59, 0]`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_overworld_underground_column_tail(
        &mut self,
        ctx: &mut Context,
        col: usize,
        start_y: i32,
        end_y: i32,
        default_block: BlockState,
        clear_unmatched: bool,
        only_default_stone: bool,
    ) {
        let f = self.ow_underground.unwrap();
        let bx = ctx.block_x;
        let bz = ctx.block_z;
        let default_raw = default_block.0;
        let deepslate_raw = f.deepslate_state.0;
        let no_op_above_deepslate =
            f.fallback_state == Some(default_block) || (!clear_unmatched && f.fallback_state.is_none());

        let mut y = start_y;
        while y >= end_y {
            let section_y = (y - end_y) >> 4;
            let sec_bottom = end_y + (section_y << 4);
            let cell_y0 = y & !7;
            let span_lo = cell_y0.max(sec_bottom);

            // Fast span 1: strictly above deepslate (`span_lo >= f.deepslate_false_above`) and
            // strictly above iron/bedrock. Only copper vein can mutate `default_block`.
            if no_op_above_deepslate
                && only_default_stone
                && span_lo >= f.deepslate_false_above
                && span_lo >= f.bedrock_false_above
                && span_lo >= f.iron_y_end
            {
                let copper_possible = if y >= f.copper_y_start && span_lo < f.copper_y_end {
                    match &mut self.ops[f.copper_op] {
                        Op::OreVein(vein) => vein.density.cell_can_have_vein(bx, cell_y0, bz).unwrap_or(true),
                        _ => true,
                    }
                } else {
                    false
                };
                if !copper_possible {
                    y = span_lo - 1;
                    continue;
                }
            }

            // Fast span 2: guaranteed deepslate band (`y <= f.deepslate_true_below && span_lo >= f.bedrock_false_above`)
            // with no active iron (or copper) vein in `[cell_y0, cell_y0 + 8)`: bulk-convert `default_block -> deepslate`.
            if y <= f.deepslate_true_below && span_lo >= f.bedrock_false_above && only_default_stone {
                let iron_possible = if y >= f.iron_y_start && span_lo < f.iron_y_end {
                    match &mut self.ops[f.iron_op] {
                        Op::OreVein(vein) => vein.density.cell_can_have_vein(bx, cell_y0, bz).unwrap_or(true),
                        _ => true,
                    }
                } else {
                    false
                };
                let copper_possible = if !iron_possible && y >= f.copper_y_start && span_lo < f.copper_y_end {
                    match &mut self.ops[f.copper_op] {
                        Op::OreVein(vein) => vein.density.cell_can_have_vein(bx, cell_y0, bz).unwrap_or(true),
                        _ => true,
                    }
                } else {
                    false
                };
                if !iron_possible && !copper_possible {
                    let sec = ctx.chunk.section_mut(section_y as usize);
                    let mut cy = y;
                    while cy >= span_lo {
                        let idx = col | (((cy as usize) & 15) << 8);
                        if sec[idx] == default_raw {
                            sec[idx] = deepslate_raw;
                        }
                        cy -= 1;
                    }
                    y = span_lo - 1;
                    continue;
                }
            }

            // General underground blocks inside `[span_lo..=y]` (bedrock band, deepslate gradient,
            // active ore vein cell, or eroded-badlands terracotta columns).
            let mut cy = y;
            while cy >= span_lo {
                let idx = col | (((cy as usize) & 15) << 8);
                let old_raw = ctx.chunk.section(section_y as usize)[idx];
                if old_raw == default_raw {
                    ctx.block_y = cy;
                    if let Some(state) = self.try_apply_overworld_underground(ctx) {
                        if state.0 != old_raw {
                            ctx.chunk.section_mut(section_y as usize)[idx] = state.0;
                        }
                    } else if clear_unmatched {
                        ctx.chunk.set_column_block(bx, cy, bz, BlockState::AIR);
                    }
                } else {
                    let old = BlockState(old_raw);
                    if !old.is_air() && !old.physics().has_fluid {
                        ctx.block_y = cy;
                        if let Some(state) = self.try_apply_overworld_underground(ctx) {
                            if state != old {
                                ctx.chunk.set_column_block(bx, cy, bz, state);
                            }
                        } else if clear_unmatched {
                            ctx.chunk.set_column_block(bx, cy, bz, BlockState::AIR);
                        }
                    }
                }
                cy -= 1;
            }
            y = span_lo - 1;
        }
    }

    /// Structurally-verified zero-loop underground evaluator for blocks strictly below
    /// `ctx.min_surface_level`. Bit-identical to `try_apply(ctx)`.
    #[inline]
    pub(crate) fn try_apply_overworld_underground(&mut self, ctx: &mut Context) -> Option<BlockState> {
        let f = self.ow_underground.unwrap();
        let y = ctx.block_y;
        // 1. Bedrock floor
        if y < f.bedrock_false_above {
            if y <= f.bedrock_true_below
                || gradient_random(ctx, f.bedrock_true_below, f.bedrock_false_above, &f.bedrock_rng)
            {
                return Some(f.bedrock_state);
            }
        }
        // 2. Copper ore vein
        if y >= f.copper_y_start && y < f.copper_y_end {
            if let Op::OreVein(vein) = &mut self.ops[f.copper_op] {
                if let Some(s) = vein.apply(ctx) {
                    return Some(s);
                }
            }
        }
        // 3. Iron ore vein
        if y >= f.iron_y_start && y < f.iron_y_end {
            if let Op::OreVein(vein) = &mut self.ops[f.iron_op] {
                if let Some(s) = vein.apply(ctx) {
                    return Some(s);
                }
            }
        }
        // 4. AbovePreliminarySurface is known FALSE here -> straight to deepslate
        if y < f.deepslate_false_above {
            if y <= f.deepslate_true_below
                || gradient_random(ctx, f.deepslate_true_below, f.deepslate_false_above, &f.deepslate_rng)
            {
                return Some(f.deepslate_state);
            }
        }
        f.fallback_state
    }

    /// Material-rule evaluation, including `OreVeinRule.compile`'s ordered
    /// short circuits and random draws
    #[inline]
    pub fn try_apply(&mut self, ctx: &mut Context) -> Option<BlockState> {
        let ops = &mut self.ops[..];
        let next_true = &self.next_true[..];
        let next_false = &self.next_false[..];
        let n = ops.len();
        let mut pc = self.start_pc;
        while pc < n {
            match &mut ops[pc] {
                Op::Test { condition, .. } => {
                    let pass = match &mut condition.kind {
                        ConditionKind::VerticalGradient {
                            true_at_and_below,
                            false_at_and_above,
                            random_factory,
                        } => {
                            let y = ctx.block_y;
                            if y <= *true_at_and_below {
                                true
                            } else if y >= *false_at_and_above {
                                false
                            } else {
                                gradient_random(ctx, *true_at_and_below, *false_at_and_above, random_factory)
                            }
                        }
                        ConditionKind::AbovePreliminarySurface => {
                            ctx.block_y >= ctx.get_min_surface_level()
                        }
                        ConditionKind::StoneDepth {
                            offset,
                            add_surface_depth,
                            secondary_depth_range,
                            ceiling,
                        } => {
                            let stone_depth = if *ceiling {
                                ctx.get_stone_depth_below()
                            } else {
                                ctx.stone_depth_above
                            };
                            let surface_depth = if *add_surface_depth { ctx.surface_depth } else { 0 };
                            let secondary = if *secondary_depth_range == 0 {
                                0
                            } else {
                                mth::map(
                                    ctx.get_surface_secondary(),
                                    -1.0,
                                    1.0,
                                    0.0,
                                    *secondary_depth_range as f64,
                                ) as i32
                            };
                            stone_depth <= 1 + *offset + surface_depth + secondary
                        }
                        _ => condition.test(ctx),
                    };
                    pc = if pass { next_true[pc] as usize } else { next_false[pc] as usize };
                }
                Op::State(state) => return Some(*state),
                Op::Bandlands => return Some(ctx.system.get_band(ctx.block_x, ctx.block_y, ctx.block_z)),
                Op::OreVein(vein) => {
                    if vein.positive_y_band.as_ref().map_or(true, |b| b.contains(&ctx.block_y)) {
                        if let Some(state) = vein.apply(ctx) {
                            return Some(state);
                        }
                    }
                    pc = next_true[pc] as usize;
                }
            }
        }
        None
    }
}

/// A driver's compiled material tree and its reusable per-chunk scratch.
pub struct CompiledSurfaceRule {
    rule: SurfaceRule,
    noise_samples: Box<[NoiseSample]>,
}

impl CompiledSurfaceRule {
    pub(crate) fn start_pass(&mut self, chunk: &ProtoChunkSections) -> (&mut SurfaceRule, &mut [NoiseSample]) {
        self.rule.reset((chunk.chunk_x << 4, chunk.min_y, chunk.chunk_z << 4), chunk.height);
        self.noise_samples.fill(None);
        (&mut self.rule, &mut self.noise_samples)
    }
}

impl RuleSource {
    /// Compile material rules, including `OreVeinRule.compile`'s density
    /// samplers.
    pub fn apply(&self, ctx_min_y: i32, ctx_height: i32, sea_level: i32, rs: &mut RandomState) -> CompiledSurfaceRule {
        let mut slots = NoiseSlots::default();
        let rule = self.compile(ctx_min_y, ctx_height, sea_level, rs, &mut slots);
        CompiledSurfaceRule { rule, noise_samples: vec![None; slots.len()].into_boxed_slice() }
    }

    fn compile(
        &self, ctx_min_y: i32, ctx_height: i32, sea_level: i32, rs: &mut RandomState, slots: &mut NoiseSlots,
    ) -> SurfaceRule {
        let mut ops = Vec::new();
        self.emit(ctx_min_y, ctx_height, sea_level, rs, slots, &mut ops);
        let n = ops.len();
        let next_true: Vec<u32> = (0..n).map(|i| (i + 1) as u32).collect();
        let next_false: Vec<u32> = ops
            .iter()
            .enumerate()
            .map(|(i, op)| match op {
                Op::Test { skip, .. } => *skip,
                _ => (i + 1) as u32,
            })
            .collect();
        SurfaceRule {
            ops,
            start_pc: 0,
            next_true,
            next_false,
            resolve_scratch: Vec::with_capacity(n + 1),
            ow_underground: None,
        }
    }

    /// Append this rule's ops (see [`SurfaceRule`] for the layout).
    fn emit(
        &self,
        ctx_min_y: i32,
        ctx_height: i32,
        sea_level: i32,
        rs: &mut RandomState,
        slots: &mut NoiseSlots,
        ops: &mut Vec<Op>,
    ) {
        match self {
            RuleSource::Bandlands => ops.push(Op::Bandlands),
            RuleSource::Block(state) => ops.push(Op::State(*state)),
            RuleSource::Sequence(sequence) => {
                for rule in sequence {
                    rule.emit(ctx_min_y, ctx_height, sea_level, rs, slots, ops);
                }
            }
            RuleSource::OreVein {
                ore_block,
                raw_ore_block,
                filler_block,
                raw_ore_chance,
                density,
                richness,
                filler_gap,
            } => {
                let vein_density = PointDensitySampler::for_surface(rs.named_density(density)
                    .unwrap_or_else(|| panic!("ore vein density {density}")));
                ops.push(Op::OreVein(Box::new(OreVeinEvaluator {
                    ore_block: *ore_block,
                    raw_ore_block: *raw_ore_block,
                    filler_block: *filler_block,
                    raw_ore_chance: *raw_ore_chance,
                    positive_y_band: vein_density.positive_y_band(),
                    density: vein_density,
                    richness: PointDensitySampler::for_surface(rs.named_density(richness)
                        .unwrap_or_else(|| panic!("ore vein richness {richness}"))),
                    filler_gap: PointDensitySampler::for_surface(rs.named_density(filler_gap)
                        .unwrap_or_else(|| panic!("ore vein filler_gap {filler_gap}"))),
                    random: rs.ore_random,
                })));
            }
            RuleSource::Condition { if_true, then_run } => {
                let at = ops.len();
                ops.push(Op::Test {
                    condition: if_true.compile(rs, ctx_min_y, ctx_height, sea_level, slots),
                    skip: 0,
                });
                then_run.emit(ctx_min_y, ctx_height, sea_level, rs, slots, ops);
                let end = ops.len() as u32;
                if let Op::Test { skip, .. } = &mut ops[at] {
                    *skip = end;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `NoiseThresholdConditionSource` `is_3d` (26.2): the flag is
    /// optional and defaults to the 2D sampler.
    #[test]
    fn noise_threshold_reads_optional_is_3d_flag() {
        let three_d = json!({"type": "minecraft:noise_threshold", "noise": "minecraft:surface",
            "min_threshold": -0.4, "max_threshold": -0.1, "is_3d": true});
        let two_d = json!({"type": "minecraft:noise_threshold", "noise": "minecraft:surface",
            "min_threshold": -0.4, "max_threshold": -0.1});
        match parse_condition_source(&three_d).expect("condition") {
            ConditionSource::NoiseThreshold { is_3d, .. } => assert!(is_3d),
            other => panic!("unexpected {other:?}"),
        }
        match parse_condition_source(&two_d).expect("condition") {
            ConditionSource::NoiseThreshold { is_3d, .. } => assert!(!is_3d),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn compiled_rule_shares_noise_slots_and_resets_between_passes() {
        let mut rs = RandomState::create("minecraft:overworld", 20260930);
        let condition = |id: &str, is_3d| ConditionSource::NoiseThreshold {
            noise: id.to_owned(), min_threshold: -0.4, max_threshold: -0.1, is_3d,
        };
        let rule = |if_true| RuleSource::Condition {
            if_true, then_run: Box::new(RuleSource::Block(BlockState::AIR)),
        };
        let source = RuleSource::Sequence(vec![
            rule(condition("surface", false)),
            rule(condition("minecraft:surface", false)),
            rule(ConditionSource::Not(Box::new(condition("surface", true)))),
        ]);
        let mut compiled = source.apply(-64, 384, 63, &mut rs);
        let chunk = ProtoChunkSections::new(-64, 384, 0, 0);
        let (tree, samples) = compiled.start_pass(&chunk);
        assert_eq!(samples.len(), 2);
        let noise_slot = |condition: &LazyCondition| match &condition.kind {
            ConditionKind::NoiseThreshold { noise_slot, .. } => *noise_slot,
            other => panic!("unexpected condition: {other:?}"),
        };
        // Flat program: `Test, State` per rule of the sequence.
        assert_eq!(tree.ops.len(), 6);
        for at in [0, 2] {
            let Op::Test { condition, skip } = &tree.ops[at] else { panic!("expected test") };
            assert_eq!(noise_slot(condition), 0);
            assert_eq!(*skip as usize, at + 2, "a failed test skips its followup");
        }
        let Op::Test { condition, skip } = &mut tree.ops[4] else { panic!("expected test") };
        assert_eq!(*skip, 6);
        let ConditionKind::Not(inner) = &mut condition.kind else { panic!("expected not") };
        assert_eq!(noise_slot(inner), 1);
        condition.result = Some(false);
        inner.result = Some(true);
        samples[0] = Some((i64::MIN, 0.1));
        let samples_ptr = samples.as_ptr();
        let (tree, samples) = compiled.start_pass(&chunk);
        assert_eq!(samples, &[None, None]);
        assert_eq!(samples.as_ptr(), samples_ptr);
        let Op::Test { condition, .. } = &tree.ops[4] else { panic!("expected test") };
        let ConditionKind::Not(inner) = &condition.kind else { panic!("expected not") };
        assert_eq!((condition.result, inner.result), (None, None));
    }

    fn with_context(test: impl FnOnce(&mut Context<'_>)) {
        let mut rs = RandomState::create("minecraft:overworld", 20260930);
        let settings = crate::chunk::noise_settings_for(&rs);
        let mut noise = crate::chunk::noise_chunk_for(&rs, &settings, 0, 0, None);
        let sampler = Sampler::from_router(rs.router());
        let source = BiomeSource::from_preset("minecraft:overworld");
        let system = SurfaceSystem::new(&mut rs, settings.default_block, settings.sea_level);
        let mut chunk = ProtoChunkSections::new(-64, 384, 0, 0);
        let mut biomes = crate::chunk::BiomePaletteCache::new();
        let mut samples = [None; 2];
        let mut ctx = Context::new(&system, &mut chunk, &mut noise, &source, &sampler,
            crate::biome_manager::obfuscate_seed(rs.seed), -64, 384, &mut biomes, &mut samples);
        test(&mut ctx);
    }

    #[test]
    fn biome_supplier_is_lazy_and_memoized_until_update_y() {
        with_context(|ctx| {
            ctx.enable_uniform_biomes();
            ctx.update_xz(8, 8);
            ctx.update_y(1, 1, i32::MIN, 64);
            assert_eq!(ctx.biome, None, "stone blocks whose rules ignore the biome do no lookup");
            let biome = ctx.get_biome();
            let (qx, qy, qz) = crate::biome_manager::zoom_quart(ctx.zoom_seed, 8, 64, 8);
            let replacement = crate::biome_source::biome_id_for("minecraft:desert");
            ctx.chunk.set_biome_quart(((qy << 2) - ctx.chunk.min_y) as usize >> 4,
                (qx & 3) as usize, (qy & 3) as usize, (qz & 3) as usize, replacement);
            ctx.invalidate_biome_cells();
            assert_eq!(ctx.get_biome(), biome, "all consumers at one Y share the supplier");
            ctx.update_y(1, 1, i32::MIN, 64);
            assert_eq!(ctx.get_biome(), replacement);
        });
    }

    /// The interior-cell shortcut (`Context::uniform_biome`) answers exactly what the full zoom does, for every
    /// block it answers, over chunks with real climate biomes (several seeds' worth of cave and surface biomes).
    #[test]
    fn uniform_biome_shortcut_matches_the_zoom() {
        for (seed, cx, cz) in [(20260930, 0, 0), (332303982, -7, 12), (-123456789, 31, -40)] {
            let mut rs = RandomState::create("minecraft:overworld", seed);
            let settings = crate::chunk::noise_settings_for(&rs);
            let mut noise = crate::chunk::noise_chunk_for(&rs, &settings, cx, cz, None);
            let sampler = Sampler::from_router(rs.router());
            let source = BiomeSource::from_preset("minecraft:overworld");
            let system = SurfaceSystem::new(&mut rs, settings.default_block, settings.sea_level);
            let mut chunk = ProtoChunkSections::new(-64, 384, cx, cz);
            chunk.fill_biomes_from_noise(&source, &sampler, None);
            let mut biomes = crate::chunk::BiomePaletteCache::new();
            let mut samples = [None; 2];
            let mut ctx = Context::new(&system, &mut chunk, &mut noise, &source, &sampler,
                crate::biome_manager::obfuscate_seed(rs.seed), -64, 384, &mut biomes, &mut samples);
            ctx.enable_uniform_biomes();
            let (mut answered, mut mixed_or_edge) = (0usize, 0usize);
            for x in cx * 16..cx * 16 + 16 {
                for z in cz * 16..cz * 16 + 16 {
                    for y in -70..330 {
                        match ctx.uniform_biome(x, y, z) {
                            // Only answered blocks are compared: the zoom of an edge column would fill neighbour
                            // palettes, which the shortcut deliberately never touches.
                            Some(biome) => {
                                assert_eq!(biome, ctx.zoom_biome(x, y, z), "seed {seed} at ({x}, {y}, {z})");
                                answered += 1;
                            }
                            None => mixed_or_edge += 1,
                        }
                    }
                }
            }
            assert!(answered > 0, "seed {seed}: shortcut answered {answered}, declined {mixed_or_edge}");
        }
    }

    #[test]
    fn threshold_noise_samples_are_shared_and_invalidated_on_the_right_axis() {
        let mut rs = RandomState::create("minecraft:overworld", 20260930);
        let noise = rs.get_or_create_noise263("minecraft:surface").clone();
        let empty = NoiseStack::default();
        with_context(|ctx| {
            ctx.update_xz(8, 8);
            ctx.update_y(1, 1, i32::MIN, 64);
            let two_d = noise.get(8.0, 0.0, 8.0) as f64;
            let three_d = noise.get(8.0, 64.0, 8.0) as f64;
            assert_ne!(two_d, 0.0);
            assert_ne!(three_d, 0.0);
            assert_eq!(ctx.sample_noise(0, &noise, false), two_d);
            assert_eq!(ctx.sample_noise(1, &noise, true), three_d);
            // A zero-valued sentinel sampler proves that a second threshold
            // reads the shared value rather than sampling its own noise again.
            assert_eq!(ctx.sample_noise(0, &empty, false), two_d);
            assert_eq!(ctx.sample_noise(1, &empty, true), three_d);
            ctx.update_y(1, 1, i32::MIN, 63);
            assert_eq!(ctx.sample_noise(0, &empty, false), two_d);
            assert_eq!(ctx.sample_noise(1, &empty, true), 0.0);
            ctx.update_xz(9, 8);
            assert_eq!(ctx.sample_noise(0, &empty, false), 0.0);
            // updateXZ also advances the Y key, even if blockY did not change.
            assert_eq!(ctx.sample_noise(1, &noise, true),
                noise.get(9.0, 63.0, 8.0) as f64);
        });
    }
}

#[cfg(test)]
mod anchor_sea_level_tests {
    use super::*;
    use serde_json::json;

    /// `VerticalAnchor.RelativeToSeaLevel.resolveY` is `seaLevel() + offset`
    /// Before the fix the ceiling form
    /// `height - 1 + min_y + offset` gave 314 here.
    #[test]
    fn relative_to_sea_level_resolves_against_sea_level() {
        let anchor = VerticalAnchor::from_json(&serde_json::json!({"relative_to_sea_level": -5}))
            .expect("anchor");
        assert_eq!(anchor.resolve_y(-64, 384, 63), 58);
    }

    /// A `y_above` condition with an unknown anchor shape is a reported error,
    /// not a panic. Before the fix
    /// `VerticalAnchor::from_json` panicked ("bad vertical anchor").
    #[test]
    fn bad_anchor_in_a_condition_is_reported() {
        let condition = json!({"type": "minecraft:y_above", "anchor": {"absolute_typo": 5},
            "surface_depth_multiplier": 0, "add_stone_depth": false});
        let why = parse_condition_source(&condition).expect_err("an unknown anchor shape is an error");
        assert!(why.contains("vertical anchor"), "reason: {why}");
    }
}
