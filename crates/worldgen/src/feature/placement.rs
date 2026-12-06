//! `world/level/levelgen/placement/**` ports
//! (`PlacementModifier`, `PlacedFeature`, `PlacementContext`).
//!
//! Vanilla threads the modifiers as a lazy `Stream<BlockPos>` chain, so the
//! RNG consumption of modifier *i+1* is interleaved with the positions
//! modifier *i* emits — and with the feature placements at the leaf. The port
//! keeps that order with an explicit LIFO stack of `(modifier index, pos)`
//! states: expanding one state fully drains its downstream before the next
//! position of the same level is pulled (`Stream.flatMap` semantics), while
//! each modifier's own outputs are produced in one call exactly like
//! `getPositions` does.

use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{is_air, is_block, HeightmapType};
use crate::feature::config::{ConfiguredRef, ConfiguredFeature};
use crate::feature::predicates::BlockPredicate;
use crate::feature::providers::{HeightProvider, IntProvider};
use crate::feature::registry::FeatureRegistry;
use crate::feature::{Direction, FeatureLevel, PosExt, Rng, WorldgenContext};
use crate::synth::PerlinSimplexNoise;

/// `Biome.BIOME_INFO_NOISE` (`Biome`):
/// `new PerlinSimplexNoise(new WorldgenRandom(new LegacyRandomSource(2345L)), [0])`
/// — a legacy-seeded source consumes the same values through `WorldgenRandom`.
static BIOME_INFO_NOISE: LazyLock<PerlinSimplexNoise> =
    LazyLock::new(|| PerlinSimplexNoise::new(&mut mc_random::RandomSource::create(2345), &[0]));

/// `PlacementContext` (`PlacementContext`).
pub struct PlacementContext<'a> {
    pub level: &'a mut dyn FeatureLevel,
    pub worldgen: &'a WorldgenContext,
    pub registry: &'a FeatureRegistry,
    /// `topFeature` (`PlacementContext`) — `Some(placed index)` when
    /// the chain is placed through `PlacedFeature.placeWithBiomeCheck`.
    pub top_feature: Option<u32>,
}

impl PlacementContext<'_> {
    /// `PlacementContext.getHeight` (`PlacementContext`).
    pub fn get_height(&mut self, map: HeightmapType, x: i32, z: i32) -> i32 {
        self.level.get_height(map, x, z)
    }

    /// `PlacementContext.getMinY` (`PlacementContext`).
    pub fn get_min_y(&self) -> i32 {
        self.worldgen.min_y
    }

    /// `PlacementContext.getBlockState` (`PlacementContext`).
    pub fn get_block_state(&self, pos: BlockPos) -> BlockState {
        self.level.get_block_state(pos)
    }
}

/// `PlacementModifier` (`PlacementModifier`).
#[derive(Clone, Debug)]
pub enum PlacementModifier {
    /// `CountPlacement` (`CountPlacement`).
    Count(IntProvider),
    /// `CountOnEveryLayerPlacement` (`CountOnEveryLayerPlacement`).
    CountOnEveryLayer(IntProvider),
    /// `NoiseThresholdCountPlacement` (`NoiseThresholdCountPlacement`).
    NoiseThresholdCount {
        noise_level: f64,
        below_noise: i32,
        above_noise: i32,
    },
    /// `NoiseBasedCountPlacement` (`NoiseBasedCountPlacement`).
    NoiseBasedCount {
        noise_to_count_ratio: i32,
        noise_factor: f64,
        noise_offset: f64,
    },
    /// `RarityFilter` (`RarityFilter`).
    RarityFilter(i32),
    /// `InSquarePlacement` (`InSquarePlacement`).
    InSquare,
    /// `OffsetPlacement` (`OffsetPlacement`), new in 26.3: each axis
    /// is an `IntProvider` sampled per placement.
    Offset {
        x: IntProvider,
        y: IntProvider,
        z: IntProvider,
    },
    /// `BiomeFilter` (`BiomeFilter`).
    Biome,
    /// `HeightRangePlacement` (`HeightRangePlacement`).
    HeightRange(HeightProvider),
    /// `HeightmapPlacement` (`HeightmapPlacement`).
    Heightmap(HeightmapType),
    /// `SurfaceRelativeThresholdFilter` (`SurfaceRelativeThresholdFilter`).
    SurfaceRelativeThresholdFilter {
        heightmap: HeightmapType,
        min_inclusive: i32,
        max_inclusive: i32,
    },
    /// `SurfaceWaterDepthFilter` (`SurfaceWaterDepthFilter`).
    SurfaceWaterDepthFilter(i32),
    /// `BlockPredicateFilter` (`BlockPredicateFilter`).
    BlockPredicate(BlockPredicate),
    /// `EnvironmentScanPlacement` (`EnvironmentScanPlacement`).
    EnvironmentScan {
        direction: Direction,
        target_condition: BlockPredicate,
        allowed_search_condition: BlockPredicate,
        max_steps: i32,
    },
    /// `FixedPlacement` (`FixedPlacement`).
    FixedPlacement(Vec<BlockPos>),
    /// `RandomChancePlacement` (`RandomChancePlacement`), registered
    /// as `random_chance` (`PlacementModifierTypes`).
    RandomChance(f32),
    /// `CuboidPlacement` (`CuboidPlacement`), registered as
    /// `cuboid` (`PlacementModifierTypes`).
    Cuboid {
        xz_size: IntProvider,
        y_size: IntProvider,
        include_edges: bool,
        include_interior: bool,
    },
    /// `RandomlySelectedPlacement` (`RandomlySelectedPlacement`):
    /// one of the nested modifiers, chosen uniformly.
    RandomlySelected(Vec<PlacementModifier>),
}

impl PlacementModifier {
    /// `PlacementModifier.getPositions` (`PlacementModifier`).
    ///
    /// Outputs are appended in vanilla emission order; the caller pushes them
    /// onto the work stack reversed.
    pub fn expand(
        &self,
        ctx: &mut PlacementContext,
        random: &mut dyn Rng,
        origin: BlockPos,
        out: &mut Vec<BlockPos>,
    ) {
        match self {
            // `RepeatingPlacement.getPositions` (`RepeatingPlacement`).
            PlacementModifier::Count(count) => {
                let n = count.sample(random);
                for _ in 0..n {
                    out.push(origin);
                }
            }
            // `CountOnEveryLayerPlacement.getPositions`
            // (`CountOnEveryLayerPlacement`) — the `Stream.builder`
            // list is built completely before the downstream pulls.
            PlacementModifier::CountOnEveryLayer(count) => {
                let mut layer = 0;
                loop {
                    let mut found_any = false;
                    // Vanilla re-evaluates `this.count.sample(random)` inside the
                    // `for` condition on EVERY iteration
                    // (`CountOnEveryLayerPlacement`): a random
                    // IntProvider draws once per loop check (sampled+1 draws per
                    // layer) rather than once per layer.
                    let mut i = 0;
                    while i < count.sample(random) {
                        i += 1;
                        let x = random.next_int_bound(16) + origin.x;
                        let z = random.next_int_bound(16) + origin.z;
                        let start_y = ctx.get_height(HeightmapType::MotionBlocking, x, z);
                        let y = find_on_ground_y_position(ctx, x, start_y, z, layer);
                        if y != i32::MAX {
                            out.push(BlockPos::new(x, y, z));
                            found_any = true;
                        }
                    }
                    layer += 1;
                    if !found_any {
                        break;
                    }
                }
            }
            // `NoiseThresholdCountPlacement.count` (`NoiseThresholdCountPlacement`).
            PlacementModifier::NoiseThresholdCount {
                noise_level,
                below_noise,
                above_noise,
            } => {
                let flower_noise =
                    BIOME_INFO_NOISE.get_value(origin.x as f64 / 200.0, origin.z as f64 / 200.0, false);
                let n = if flower_noise < *noise_level {
                    *below_noise
                } else {
                    *above_noise
                };
                for _ in 0..n {
                    out.push(origin);
                }
            }
            // `NoiseBasedCountPlacement.count` (`NoiseBasedCountPlacement`).
            PlacementModifier::NoiseBasedCount {
                noise_to_count_ratio,
                noise_factor,
                noise_offset,
            } => {
                let flower_noise = BIOME_INFO_NOISE.get_value(
                    origin.x as f64 / noise_factor,
                    origin.z as f64 / noise_factor,
                    false,
                );
                let n = ((flower_noise + noise_offset) * *noise_to_count_ratio as f64).ceil() as i32;
                for _ in 0..n {
                    out.push(origin);
                }
            }
            // `RarityFilter.shouldPlace` (`RarityFilter`).
            PlacementModifier::RarityFilter(chance) => {
                if random.next_float() < 1.0 / *chance as f32 {
                    out.push(origin);
                }
            }
            // `InSquarePlacement.getPositions` (`InSquarePlacement`).
            PlacementModifier::InSquare => {
                let x = random.next_int_bound(16) + origin.x;
                let z = random.next_int_bound(16) + origin.z;
                out.push(BlockPos::new(x, origin.y, z));
            }
            // `OffsetPlacement.modify` (`OffsetPlacement`): one
            // position, offset by the three sampled amounts, in x-y-z order.
            PlacementModifier::Offset { x, y, z } => {
                let dx = x.sample(random);
                let dy = y.sample(random);
                let dz = z.sample(random);
                out.push(BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz));
            }
            // `BiomeFilter.shouldPlace` (`BiomeFilter`).
            PlacementModifier::Biome => {
                let placed = ctx.top_feature.expect(
                    "Tried to biome check an unregistered feature, or a feature that should not restrict the biome",
                );
                let biome = ctx.level.get_biome(origin);
                if ctx.registry.biome_has_feature(biome, placed) {
                    out.push(origin);
                }
            }
            // `HeightRangePlacement.getPositions` (`HeightRangePlacement`).
            PlacementModifier::HeightRange(height) => {
                let y = height.sample(random, ctx.worldgen.min_y, ctx.worldgen.gen_depth, ctx.worldgen.sea_level);
                out.push(origin.at_y(y));
            }
            // `HeightmapPlacement.getPositions` (`HeightmapPlacement`).
            PlacementModifier::Heightmap(map) => {
                let height = ctx.get_height(*map, origin.x, origin.z);
                if height > ctx.get_min_y() {
                    out.push(BlockPos::new(origin.x, height, origin.z));
                }
            }
            // `SurfaceRelativeThresholdFilter.shouldPlace`
            // (`SurfaceRelativeThresholdFilter`).
            PlacementModifier::SurfaceRelativeThresholdFilter {
                heightmap,
                min_inclusive,
                max_inclusive,
            } => {
                let surface_y = ctx.get_height(*heightmap, origin.x, origin.z) as i64;
                let min_y = surface_y + *min_inclusive as i64;
                let max_y = surface_y + *max_inclusive as i64;
                if min_y <= origin.y as i64 && (origin.y as i64) <= max_y {
                    out.push(origin);
                }
            }
            // `SurfaceWaterDepthFilter.shouldPlace` (`SurfaceWaterDepthFilter`).
            PlacementModifier::SurfaceWaterDepthFilter(max_water_depth) => {
                let y_ocean_floor = ctx.get_height(HeightmapType::OceanFloor, origin.x, origin.z);
                let y_surface_floor = ctx.get_height(HeightmapType::WorldSurface, origin.x, origin.z);
                if y_surface_floor - y_ocean_floor <= *max_water_depth {
                    out.push(origin);
                }
            }
            // `BlockPredicateFilter.shouldPlace` (`BlockPredicateFilter`).
            PlacementModifier::BlockPredicate(predicate) => {
                if predicate.test(ctx.level, origin) {
                    out.push(origin);
                }
            }
            // `EnvironmentScanPlacement.getPositions` (`EnvironmentScanPlacement`).
            PlacementModifier::EnvironmentScan {
                direction,
                target_condition,
                allowed_search_condition,
                max_steps,
            } => {
                let mut pos = origin;
                if !allowed_search_condition.test(ctx.level, pos) {
                    return;
                }
                for _ in 0..*max_steps {
                    if target_condition.test(ctx.level, pos) {
                        out.push(pos);
                        return;
                    }
                    pos = pos.relative(*direction);
                    if ctx.level.is_outside_build_height(pos.y) {
                        return;
                    }
                    if !allowed_search_condition.test(ctx.level, pos) {
                        break;
                    }
                }
                if target_condition.test(ctx.level, pos) {
                    out.push(pos);
                }
            }
            // `FixedPlacement.getPositions` (`FixedPlacement`).
            // `RandomChancePlacement.shouldPlace`
            // (`RandomChancePlacement`): a filter, no output itself.
            PlacementModifier::RandomChance(chance) => {
                if random.next_float() < *chance {
                    out.push(origin);
                }
            }
            // `CuboidPlacement.modify` (`CuboidPlacement`): the three
            // sizes are sampled in y-then-xz-then-xz order, and the loops run
            // x, y, z with the edge/interior predicate from the source.
            PlacementModifier::Cuboid {
                xz_size,
                y_size,
                include_edges,
                include_interior,
            } => {
                let height = y_size.sample(random);
                let width = xz_size.sample(random);
                let length = xz_size.sample(random);
                for x in 0..=width {
                    for y in 0..=height {
                        for z in 0..=length {
                            let edge_ok = (*include_edges
                                || x != 0 && x != width
                                || y != 0 && y != height)
                                && (*include_edges
                                    || z != 0 && z != length
                                    || y != 0 && y != height)
                                && (*include_edges
                                    || x != 0 && x != width
                                    || z != 0 && z != length);
                            let interior_ok = *include_interior
                                || x == 0
                                || x == width
                                || y == 0
                                || y == height
                                || z == 0
                                || z == length;
                            if edge_ok && interior_ok {
                                out.push(BlockPos::new(
                                    origin.x + x,
                                    origin.y + y,
                                    origin.z + z,
                                ));
                            }
                        }
                    }
                }
            }
            // `RandomlySelectedPlacement.modify`
            // (`RandomlySelectedPlacement`): `Util.getRandom` is one
            // `nextInt(size)` draw, then that modifier runs.
            PlacementModifier::RandomlySelected(placements) => {
                let index = random.next_int_bound(placements.len() as i32) as usize;
                placements[index].expand(ctx, random, origin, out);
            }
            PlacementModifier::FixedPlacement(positions) => {
                let chunk_x = origin.x >> 4;
                let chunk_z = origin.z >> 4;
                let has_positions = positions
                    .iter()
                    .any(|p| is_same_chunk(chunk_x, chunk_z, *p));
                if has_positions {
                    for pos in positions {
                        if is_same_chunk(chunk_x, chunk_z, *pos) {
                            out.push(*pos);
                        }
                    }
                }
            }
        }
    }

    /// `PlacementModifier.CODEC` dispatch (`PlacementModifier`).
    pub fn parse(v: &Value) -> PlacementModifier {
        let ty = v["type"]
            .as_str()
            .unwrap_or_else(|| panic!("placement modifier needs a type: {v}"));
        // `ResourceLocation` codec default: a bare type is `minecraft:<type>`.
        let normalized;
        let ty = if ty.contains(':') {
            ty
        } else {
            normalized = format!("minecraft:{ty}");
            normalized.as_str()
        };
        match ty {
            "minecraft:count" => PlacementModifier::Count(IntProvider::parse(&v["count"])),
            "minecraft:count_on_every_layer" => {
                PlacementModifier::CountOnEveryLayer(IntProvider::parse(&v["count"]))
            }
            "minecraft:noise_threshold_count" => PlacementModifier::NoiseThresholdCount {
                noise_level: v["noise_level"].as_f64().unwrap(),
                below_noise: v["below_noise"].as_i64().unwrap() as i32,
                above_noise: v["above_noise"].as_i64().unwrap() as i32,
            },
            "minecraft:noise_based_count" => PlacementModifier::NoiseBasedCount {
                noise_to_count_ratio: v["noise_to_count_ratio"].as_i64().unwrap() as i32,
                noise_factor: v["noise_factor"].as_f64().unwrap(),
                noise_offset: v["noise_offset"].as_f64().unwrap_or(0.0),
            },
            "minecraft:rarity_filter" => {
                PlacementModifier::RarityFilter(v["chance"].as_i64().unwrap() as i32)
            }
            "minecraft:in_square" => PlacementModifier::InSquare,
            "minecraft:biome" => PlacementModifier::Biome,
            "minecraft:height_range" => {
                // Panic-on-error is the parser convention; a pack document is
                // checked by `validate_placement_list` first (which runs the
                // same `HeightProvider::parse`, so the shapes cannot drift).
                PlacementModifier::HeightRange(
                    HeightProvider::parse(&v["height"])
                        .unwrap_or_else(|why| panic!("height_range: {why}")),
                )
            }
            "minecraft:heightmap" => {
                PlacementModifier::Heightmap(HeightmapType::parse(v["heightmap"].as_str().unwrap()))
            }
            // `OffsetPlacement.CODEC` (`OffsetPlacement`).
            "minecraft:offset" => PlacementModifier::Offset {
                x: IntProvider::parse(&v["x"]),
                y: IntProvider::parse(&v["y"]),
                z: IntProvider::parse(&v["z"]),
            },
            "minecraft:surface_relative_threshold_filter" => {
                PlacementModifier::SurfaceRelativeThresholdFilter {
                    heightmap: HeightmapType::parse(v["heightmap"].as_str().unwrap()),
                    min_inclusive: v["min_inclusive"].as_i64().unwrap_or(i32::MIN as i64) as i32,
                    max_inclusive: v["max_inclusive"].as_i64().unwrap_or(i32::MAX as i64) as i32,
                }
            }
            "minecraft:surface_water_depth_filter" => {
                PlacementModifier::SurfaceWaterDepthFilter(v["max_water_depth"].as_i64().unwrap() as i32)
            }
            "minecraft:block_predicate_filter" => {
                PlacementModifier::BlockPredicate(BlockPredicate::parse(&v["predicate"]))
            }
            "minecraft:environment_scan" => PlacementModifier::EnvironmentScan {
                direction: Direction::parse(v["direction_of_search"].as_str().unwrap()),
                target_condition: BlockPredicate::parse(&v["target_condition"]),
                allowed_search_condition: v
                    .get("allowed_search_condition")
                    .map(BlockPredicate::parse)
                    .unwrap_or(BlockPredicate::AlwaysTrue),
                max_steps: v["max_steps"].as_i64().unwrap() as i32,
            },
            // `RandomChancePlacement.shouldPlace`
            // (`RandomChancePlacement`).
            "minecraft:random_chance" => {
                PlacementModifier::RandomChance(v["chance"].as_f64().unwrap_or(0.0) as f32)
            }
            "minecraft:cuboid" => PlacementModifier::Cuboid {
                xz_size: IntProvider::parse(&v["xz_size"]),
                y_size: IntProvider::parse(&v["y_size"]),
                include_edges: v["include_edges"].as_bool().unwrap_or(true),
                include_interior: v["include_interior"].as_bool().unwrap_or(true),
            },
            "minecraft:randomly_selected" => PlacementModifier::RandomlySelected(
                v["placements"]
                    .as_array()
                    .unwrap_or_else(|| panic!("randomly_selected without placements: {v}"))
                    .iter()
                    .map(PlacementModifier::parse)
                    .collect(),
            ),
            "minecraft:fixed_placement" => PlacementModifier::FixedPlacement(
                v["positions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| {
                        let arr = p.as_array().unwrap();
                        BlockPos::new(
                            arr[0].as_i64().unwrap() as i32,
                            arr[1].as_i64().unwrap() as i32,
                            arr[2].as_i64().unwrap() as i32,
                        )
                    })
                    .collect(),
            ),
            other => panic!("unimplemented placement modifier {other}"),
        }
    }
}

/// `FixedPlacement.isSameChunk` (`FixedPlacement`).
fn is_same_chunk(chunk_x: i32, chunk_z: i32, pos: BlockPos) -> bool {
    chunk_x == pos.x >> 4 && chunk_z == pos.z >> 4
}

/// `CountOnEveryLayerPlacement.findOnGroundYPosition`
/// (`CountOnEveryLayerPlacement`).
fn find_on_ground_y_position(
    ctx: &mut PlacementContext,
    x_start: i32,
    y_start: i32,
    z_start: i32,
    layer_to_place_on: i32,
) -> i32 {
    let mut pos = BlockPos::new(x_start, y_start, z_start);
    let mut current_layer = 0;
    let mut current_block = ctx.get_block_state(pos);
    let mut y = y_start;
    while y >= ctx.get_min_y() + 1 {
        pos = pos.at_y(y - 1);
        let below_block = ctx.get_block_state(pos);
        if !is_empty(below_block) && is_empty(current_block) && !is_block(below_block, "minecraft:bedrock") {
            if current_layer == layer_to_place_on {
                return pos.y + 1;
            }
            current_layer += 1;
        }
        current_block = below_block;
        y -= 1;
    }
    i32::MAX
}

/// `CountOnEveryLayerPlacement.isEmpty` (`CountOnEveryLayerPlacement`).
fn is_empty(state: BlockState) -> bool {
    is_air(state) || is_block(state, "minecraft:water") || is_block(state, "minecraft:lava")
}

/// `PlacedFeature` (`PlacedFeature`).
#[derive(Clone, Debug)]
pub struct PlacedFeature {
    /// Registry index (`u32::MAX` = inline entry; `PlacedFeature.CODEC` is a
    /// `RegistryFileCodec`, so a nested config may inline the whole object).
    pub index: u32,
    /// `feature` (`PlacedFeature`).
    pub feature: ConfiguredRef,
    /// `placement` (`PlacedFeature`).
    pub placement: Vec<PlacementModifier>,
}

impl PlacementModifier {
    /// Fast path for [`PlacedFeature::place_with_context`]: returns the first
    /// emitted position directly (pushing any trailing positions onto `stack`
    /// in reverse LIFO order) without allocating or touching `out` on 0/1-output
    /// modifiers and `Count`.
    #[inline]
    fn expand_fast(
        &self,
        ctx: &mut PlacementContext,
        random: &mut dyn Rng,
        origin: BlockPos,
        next_index: usize,
        stack: &mut Vec<(usize, BlockPos)>,
        out: &mut Vec<BlockPos>,
    ) -> Option<BlockPos> {
        match self {
            PlacementModifier::Count(provider) => {
                let n = provider.sample(random);
                if n <= 0 {
                    return None;
                }
                if n > 1 {
                    stack.reserve((n - 1) as usize);
                    for _ in 1..n {
                        stack.push((next_index, origin));
                    }
                }
                Some(origin)
            }
            PlacementModifier::NoiseThresholdCount {
                noise_level,
                below_noise,
                above_noise,
            } => {
                let flower_noise =
                    BIOME_INFO_NOISE.get_value(origin.x as f64 / 200.0, origin.z as f64 / 200.0, false);
                let n = if flower_noise < *noise_level {
                    *below_noise
                } else {
                    *above_noise
                };
                if n <= 0 {
                    return None;
                }
                for _ in 1..n {
                    stack.push((next_index, origin));
                }
                Some(origin)
            }
            PlacementModifier::NoiseBasedCount {
                noise_to_count_ratio,
                noise_factor,
                noise_offset,
            } => {
                let flower_noise = BIOME_INFO_NOISE.get_value(
                    origin.x as f64 / noise_factor,
                    origin.z as f64 / noise_factor,
                    false,
                );
                let n = ((flower_noise + noise_offset) * *noise_to_count_ratio as f64).ceil() as i32;
                if n <= 0 {
                    return None;
                }
                for _ in 1..n {
                    stack.push((next_index, origin));
                }
                Some(origin)
            }
            PlacementModifier::RarityFilter(chance) => {
                if random.next_float() < 1.0 / *chance as f32 {
                    Some(origin)
                } else {
                    None
                }
            }
            PlacementModifier::InSquare => {
                let x = random.next_int_bound(16) + origin.x;
                let z = random.next_int_bound(16) + origin.z;
                Some(BlockPos::new(x, origin.y, z))
            }
            PlacementModifier::Offset { x, y, z } => {
                let dx = x.sample(random);
                let dy = y.sample(random);
                let dz = z.sample(random);
                Some(BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz))
            }
            PlacementModifier::Biome => {
                let placed = ctx.top_feature.expect(
                    "Tried to biome check an unregistered feature, or a feature that should not restrict the biome",
                );
                let biome = ctx.level.get_biome(origin);
                if ctx.registry.biome_has_feature(biome, placed) {
                    Some(origin)
                } else {
                    None
                }
            }
            PlacementModifier::HeightRange(height) => {
                let y = height.sample(random, ctx.worldgen.min_y, ctx.worldgen.gen_depth, ctx.worldgen.sea_level);
                Some(origin.at_y(y))
            }
            PlacementModifier::Heightmap(map) => {
                let height = ctx.get_height(*map, origin.x, origin.z);
                if height > ctx.get_min_y() {
                    Some(BlockPos::new(origin.x, height, origin.z))
                } else {
                    None
                }
            }
            PlacementModifier::SurfaceRelativeThresholdFilter {
                heightmap,
                min_inclusive,
                max_inclusive,
            } => {
                let surface_y = ctx.get_height(*heightmap, origin.x, origin.z) as i64;
                let min_y = surface_y + *min_inclusive as i64;
                let max_y = surface_y + *max_inclusive as i64;
                if min_y <= origin.y as i64 && (origin.y as i64) <= max_y {
                    Some(origin)
                } else {
                    None
                }
            }
            PlacementModifier::SurfaceWaterDepthFilter(max_water_depth) => {
                let y_ocean_floor = ctx.get_height(HeightmapType::OceanFloor, origin.x, origin.z);
                let y_surface_floor = ctx.get_height(HeightmapType::WorldSurface, origin.x, origin.z);
                if y_surface_floor - y_ocean_floor <= *max_water_depth {
                    Some(origin)
                } else {
                    None
                }
            }
            PlacementModifier::BlockPredicate(predicate) => {
                if predicate.test(ctx.level, origin) {
                    Some(origin)
                } else {
                    None
                }
            }
            PlacementModifier::EnvironmentScan {
                direction,
                target_condition,
                allowed_search_condition,
                max_steps,
            } => {
                let mut pos = origin;
                if !allowed_search_condition.test(ctx.level, pos) {
                    return None;
                }
                for _ in 0..*max_steps {
                    if target_condition.test(ctx.level, pos) {
                        return Some(pos);
                    }
                    pos = pos.relative(*direction);
                    if ctx.level.is_outside_build_height(pos.y) {
                        return None;
                    }
                    if !allowed_search_condition.test(ctx.level, pos) {
                        break;
                    }
                }
                if target_condition.test(ctx.level, pos) {
                    Some(pos)
                } else {
                    None
                }
            }
            PlacementModifier::RandomChance(chance) => {
                if random.next_float() < *chance {
                    Some(origin)
                } else {
                    None
                }
            }
            PlacementModifier::RandomlySelected(placements) => {
                let index = random.next_int_bound(placements.len() as i32) as usize;
                placements[index].expand_fast(ctx, random, origin, next_index, stack, out)
            }
            _ => {
                out.clear();
                self.expand(ctx, random, origin, out);
                let first = out.first().copied();
                if out.len() > 1 {
                    stack.reserve(out.len() - 1);
                    for p in out[1..].iter().rev() {
                        stack.push((next_index, *p));
                    }
                }
                first
            }
        }
    }
}

struct PlacementScratch {
    stack: Vec<(usize, BlockPos)>,
    out: Vec<BlockPos>,
}

thread_local! {
    static PLACEMENT_SCRATCH: std::cell::RefCell<PlacementScratch> = const {
        std::cell::RefCell::new(PlacementScratch {
            stack: Vec::new(),
            out: Vec::new(),
        })
    };
}

impl PlacedFeature {
    /// `PlacedFeature.place` (`PlacedFeature`).
    pub fn place(
        &self,
        level: &mut dyn FeatureLevel,
        worldgen: &WorldgenContext,
        registry: &FeatureRegistry,
        random: &mut dyn Rng,
        origin: BlockPos,
    ) -> bool {
        self.place_with_context(
            &mut PlacementContext {
                level,
                worldgen,
                registry,
                top_feature: None,
            },
            random,
            origin,
        )
    }

    /// `PlacedFeature.placeWithBiomeCheck` (`PlacedFeature`).
    pub fn place_with_biome_check(
        &self,
        level: &mut dyn FeatureLevel,
        worldgen: &WorldgenContext,
        registry: &FeatureRegistry,
        random: &mut dyn Rng,
        origin: BlockPos,
    ) -> bool {
        self.place_with_context(
            &mut PlacementContext {
                level,
                worldgen,
                registry,
                top_feature: Some(self.index),
            },
            random,
            origin,
        )
    }

    /// `PlacedFeature.placeWithContext` (`PlacedFeature`).
    fn place_with_context(
        &self,
        ctx: &mut PlacementContext,
        random: &mut dyn Rng,
        origin: BlockPos,
    ) -> bool {
        PLACEMENT_SCRATCH.with(|cell| match cell.try_borrow_mut() {
            Ok(mut guard) => {
                let s = &mut *guard;
                self.place_with_scratch(ctx, random, origin, &mut s.stack, &mut s.out)
            }
            Err(_) => {
                let mut stack = Vec::new();
                let mut out = Vec::new();
                self.place_with_scratch(ctx, random, origin, &mut stack, &mut out)
            }
        })
    }

    fn place_with_scratch(
        &self,
        ctx: &mut PlacementContext,
        random: &mut dyn Rng,
        origin: BlockPos,
        stack: &mut Vec<(usize, BlockPos)>,
        out: &mut Vec<BlockPos>,
    ) -> bool {
        let feature = self.feature.get(ctx.registry);
        let mut placed_any = false;
        stack.clear();
        let mut cur = Some((0usize, origin));
        while let Some((index, pos)) = cur {
            // Trace: vanilla's lazy `Stream.flatMap` chain delivers each
            // position to stage `index` exactly here (see `trace.rs`).
            crate::feature::trace::position(
                index as i32,
                pos,
                random.draw_count().unwrap_or(-1),
            );
            match self.placement.get(index) {
                None => {
                    let mut feature_ctx = crate::feature::FeaturePlaceContext {
                        top_feature: ctx.top_feature,
                        level: &mut *ctx.level,
                        worldgen: ctx.worldgen,
                        registry: ctx.registry,
                        random,
                        origin: pos,
                    };
                    if feature.place(&mut feature_ctx) {
                        placed_any = true;
                    }
                    cur = stack.pop();
                }
                Some(modifier) => {
                    cur = modifier
                        .expand_fast(ctx, random, pos, index + 1, stack, out)
                        .map(|p| (index + 1, p))
                        .or_else(|| stack.pop());
                }
            }
        }
        placed_any
    }

    /// `PlacedFeature.getFeatures` (`PlacedFeature`).
    pub fn get_features<'a>(
        &'a self,
        registry: &'a FeatureRegistry,
    ) -> Vec<&'a ConfiguredFeature> {
        let feature = self.feature.get(registry);
        let mut all = vec![feature];
        all.extend(feature.get_sub_features(registry));
        all
    }
}

/// `PlacedFeature.DIRECT_CODEC` (`PlacedFeature`).
pub fn parse_direct(v: &Value) -> PlacedFeature {
    PlacedFeature {
        index: u32::MAX,
        feature: ConfiguredRef::parse(&v["feature"]),
        placement: v["placement"]
            .as_array()
            .map(|arr| arr.iter().map(PlacementModifier::parse).collect())
            .unwrap_or_default(),
    }
}
