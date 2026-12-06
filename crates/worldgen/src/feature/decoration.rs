//! `ChunkGenerator.applyBiomeDecoration` (`ChunkGenerator`) —
//! the per-chunk decoration loop that walks `GenerationStep.Decoration` and,
//! for every step, the structure starts of that step followed by the
//! biome-union feature list from `FeatureSorter`.

use mc_data::math::{BlockPos, ChunkPos};

use crate::biome_source::BiomeSource;
use crate::climate::Sampler;
use crate::feature::FeatureRng;
use crate::feature::region::{FeatureRegion, OuterReads, RegionChunks};
use crate::feature::registry::DECORATION_STEPS;
use crate::feature::WorldgenContext;
use crate::structure::world::ChunkGeneratorAccess;
use crate::structure::{BoundingBox, Decoration, StructureStart};

/// Structure starts to place during one decoration pass, pre-resolved by the
/// caller: `StructureManager.startsForStructure(sectionPos, structure)` for
/// every structure of the chunk's step, grouped per `GenerationStep.Decoration`
/// and within a step per structure (registry order), the reference chunk keys in `LongOpenHashSet` iteration order
/// (`fillStartsForStructure` order, `structure::check::long_open_hash_set_order`).
#[derive(Default)]
pub struct StructurePlacement {
    /// Ascending decoration step → `(structure id, its starts)`.
    pub steps: Vec<(
        Decoration,
        Vec<(String, Vec<std::sync::Arc<parking_lot::Mutex<StructureStart>>>)>,
    )>,
    /// `StructureManager.shouldGenerateStructures()`
    /// (`WorldOptions.generateStructures`).
    pub generate: bool,
}

impl StructurePlacement {
    /// The structures to place at `step` (`structuresByStep.getOrDefault(step,
    /// emptyList)`).
    pub fn starts_at(
        &self,
        step: usize,
    ) -> &[(String, Vec<std::sync::Arc<parking_lot::Mutex<StructureStart>>>)] {
        self.steps
            .iter()
            .find(|(d, _)| *d as usize == step)
            .map(|(_, v)| v.as_slice())
            .unwrap_or(&[])
    }
}

/// `ChunkGenerator.applyBiomeDecoration(level, chunk, structureManager)`
/// (`ChunkGenerator`) without the structure half (structures are
/// placed by the staged variant below; vanilla's structure pass runs before
/// the features of each step and consumes the same absolute seeds, so feature
/// seeds are unaffected — `ChunkGenerator`).
///
/// Returns the first out-of-region access of the pass as an error instead of
/// panicking (vanilla throws a `ReportedException` out of the whole pass):
/// a live server logs it and keeps the partially decorated chunk, the
/// acceptance harness reports it as a decoration error. See
/// [`crate::feature::region::DecorationError`].
pub fn apply_biome_decoration(
    chunks: &mut dyn RegionChunks,
    center: (i32, i32),
    preset: &str,
    worldgen: WorldgenContext,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    registry: &crate::feature::registry::FeatureRegistry,
    data: Option<std::sync::Arc<crate::worldgen_data::WorldgenData>>,
) -> Result<(), crate::feature::region::DecorationError> {
    apply_biome_decoration_staged(
        chunks,
        center,
        preset,
        worldgen,
        biome_source,
        sampler,
        registry,
        None,
        None,
        None,
        None,
        data,
        None,
    )
}

/// `ChunkGenerator.applyBiomeDecoration` with the structure half: for every
/// `GenerationStep.Decoration` index, place the step's structure starts
/// (`structureManager.startsForStructure` → `StructureStart.placeInChunk`,
/// `ChunkGenerator`) before the step's features.
///
/// `decorated_before` is the light model of the pass (see
/// [`crate::feature::region::FeatureRegion::set_decorated_before`]): the 3×3 chunks whose decoration
/// finished before this one started. `None` models no light term (every column answers lit).
#[allow(clippy::too_many_arguments)]
pub fn apply_biome_decoration_staged(
    chunks: &mut dyn RegionChunks,
    center: (i32, i32),
    preset: &str,
    worldgen: WorldgenContext,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    registry: &crate::feature::registry::FeatureRegistry,
    structures: Option<&StructurePlacement>,
    generator: Option<&dyn ChunkGeneratorAccess>,
    outer: Option<&dyn OuterReads>,
    shape_updater: Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>>,
    data: Option<std::sync::Arc<crate::worldgen_data::WorldgenData>>,
    decorated_before: Option<rustc_hash::FxHashSet<(i32, i32)>>,
) -> Result<(), crate::feature::region::DecorationError> {
    let step_data = registry.step_features(preset);
    // The decorated chunk's level height accessor: `getWritableArea` and the
    // origin take the *level* range (`ChunkAccess.getHeightAccessorForGeneration`
    // returns the chunk itself, `ChunkAccess`; the level's
    // min_y/height is its `DimensionType`), which is taller than the noise
    // settings band in the nether/end.
    let (level_min_y, level_height) = {
        let center_chunk = chunks.chunk(center.0, center.1);
        (center_chunk.sections.min_y, center_chunk.sections.height)
    };

    // `SectionPos.of(centerPos, level.getMinSectionY()).origin()` — the origin
    // at the bottom of the chunk (`ChunkGenerator`).
    let origin = BlockPos::new(center.0 << 4, level_min_y, center.1 << 4);
    // `WorldgenRandom(new XoroshiroRandomSource(RandomSupport.generateUniqueSeed()))`
    // (`ChunkGenerator`) — `setDecorationSeed` reseeds it from the
    // world seed, so the unique-seed draw is unobservable.
    let mut random = FeatureRng::new(mc_random::WorldgenRandom::new(
        mc_random::RandomSource::xoroshiro(0),
    ));
    let decoration_seed = random.set_decoration_seed(worldgen.seed, origin.x, origin.z);

    // `possibleBiomes` is the union of the 3×3 chunks' biome palettes,
    // retained by the biome source's possible biomes
    // (`ChunkGenerator`).
    let mut biome_mask = [0u64; 4];
    let mut biome_overflow: Vec<u16> = Vec::new();
    for dz in -1..=1 {
        for dx in -1..=1 {
            let (cx, cz) = (center.0 + dx, center.1 + dz);
            let chunk = chunks.chunk(cx, cz);
            let section_count = chunk.sections.section_count();
            for section_index in 0..section_count {
                let section = chunk.sections.biome_section(section_index);
                for &biome in section {
                    let b = biome as usize;
                    let w = b >> 6;
                    if w < biome_mask.len() {
                        biome_mask[w] |= 1u64 << (b & 63);
                    } else if !biome_overflow.contains(&biome) {
                        biome_overflow.push(biome);
                    }
                }
            }
        }
    }
    let vanilla_source = data
        .as_deref()
        .is_none_or(|d| matches!(d, crate::worldgen_data::WorldgenData::Vanilla));
    let mut possible_biomes: Vec<u16> = Vec::with_capacity(8);
    if vanilla_source {
        if let Some(src_mask) = registry.preset_possible_mask(preset) {
            for (wi, words) in biome_mask.iter_mut().enumerate() {
                let allow = src_mask.get(wi).copied().unwrap_or(0);
                let mut m = *words & allow;
                *words = m;
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    m &= m - 1;
                    possible_biomes.push(((wi << 6) | bit) as u16);
                }
            }
            for &b in &biome_overflow {
                let bi = b as usize;
                if src_mask.get(bi >> 6).is_some_and(|w| (*w & (1u64 << (bi & 63))) != 0) {
                    possible_biomes.push(b);
                }
            }
        } else {
            let source_possible = crate::feature::registry::possible_biomes(biome_source);
            for (wi, &words) in biome_mask.iter().enumerate() {
                let mut m = words;
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let b = ((wi << 6) | bit) as u16;
                    if source_possible.contains(&b) {
                        possible_biomes.push(b);
                    }
                }
            }
            for &b in &biome_overflow {
                if source_possible.contains(&b) {
                    possible_biomes.push(b);
                }
            }
        }
    } else {
        let source_possible = crate::feature::registry::possible_biomes(biome_source);
        for (wi, &words) in biome_mask.iter().enumerate() {
            let mut m = words;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let b = ((wi << 6) | bit) as u16;
                if source_possible.contains(&b) {
                    possible_biomes.push(b);
                }
            }
        }
        for &b in &biome_overflow {
            if source_possible.contains(&b) {
                possible_biomes.push(b);
            }
        }
    }

    let mut region =
        FeatureRegion::new_with_outer(chunks, center, worldgen.clone(), biome_source, sampler, outer, data);
    region.set_shape_updater(shape_updater);
    region.set_decorated_before(decorated_before);

    // `ChunkGenerator.getWritableArea(chunk)` (`ChunkGenerator`):
    // the decorated chunk's column, `heightAccessor.getMinY() + 1 ..
    // heightAccessor.getMaxY()` — the level's band (nether/end 1..=255).
    let writable_area = BoundingBox::new(
        origin.x,
        level_min_y + 1,
        origin.z,
        origin.x + 15,
        level_min_y + level_height - 1,
        origin.z + 15,
    );
    let center_pos = ChunkPos::new(center.0, center.1);

    // `int generationSteps = Math.max(GenerationStep.Decoration.values().length, featureStepCount)`
    // (`ChunkGenerator`).
    let generation_steps = DECORATION_STEPS.max(step_data.len());

    crate::feature::trace::begin_chunk(
        center.0,
        center.1,
        decoration_seed,
        step_data.len(),
    );

    for step_index in 0..generation_steps {
        // Structures of this step (`ChunkGenerator`): one
        // feature seed per *structure* (the `index` counter), every start of
        // that structure placed with it.
        if let (Some(placement), Some(generator)) = (structures, generator) {
            if placement.generate {
                for (index, (id, starts)) in placement.starts_at(step_index).iter().enumerate() {
                    // `random.setFeatureSeed(decorationSeed, index, stepIndex)`.
                    random.set_feature_seed(decoration_seed, index as i32, step_index as i32);
                    for start in starts {
                        crate::feature::trace::begin_structure(id);
                        start.lock().place_in_chunk(
                            &mut region,
                            generator,
                            random.worldgen_random_mut(),
                            &writable_area,
                            center_pos,
                        );
                        crate::feature::trace::end_structure();
                    }
                }
            }
        }

        if step_index >= step_data.len() {
            continue;
        }
        // `possibleFeaturesThisStep` (`ChunkGenerator`).
        let step = &step_data[step_index];
        let mut feat_mask = [0u64; 4];
        let need_words = step.features.len().div_ceil(64);
        let mut feat_overflow: Vec<u64> = if need_words > feat_mask.len() {
            vec![0u64; need_words]
        } else {
            Vec::new()
        };
        let mask_slice: &mut [u64] = if feat_overflow.is_empty() {
            &mut feat_mask[..need_words]
        } else {
            &mut feat_overflow
        };
        for &biome in &possible_biomes {
            if let Some(positions) = step.biome_positions.get(biome as usize) {
                for &pos in positions {
                    let p = pos as usize;
                    mask_slice[p >> 6] |= 1u64 << (p & 63);
                }
            }
        }
        for (wi, &word) in mask_slice.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let position = ((wi << 6) | bit) as u32;
                // Vanilla's `ReportedException` unwinds out of the whole pass the
                // moment a feature leaves the region; the port stops at the next
                // feature boundary and reports the recorded error
                // (`RegionChunks`/`FeatureRegion::record_out_of_region`).
                if region.has_error() {
                    crate::feature::trace::end_chunk(random.count());
                    return Err(region.error().expect("has_error"));
                }
                // `random.setFeatureSeed(decorationSeed, globalIndexOfFeature, stepIndex)`
                // (`ChunkGenerator`).
                random.set_feature_seed(decoration_seed, position as i32, step_index as i32);
                let feature_index = step.features[position as usize];
                let feature = registry.placed(feature_index);
                let id = registry.placed_id(feature_index);
                region.set_current_feature(Some(id));
                crate::feature::trace::begin_feature(
                    step_index as i32,
                    position,
                    id,
                    random.count(),
                );
                let placed = feature.place_with_biome_check(
                    &mut region,
                    &worldgen,
                    registry,
                    &mut random,
                    origin,
                );
                region.set_current_feature(None);
                crate::feature::trace::end_feature(
                    step_index as i32,
                    position,
                    placed,
                    random.count(),
                );
            }
        }
    }
    crate::feature::trace::end_chunk(random.count());
    if let Some(err) = region.error() {
        return Err(err);
    }
    Ok(())
}
