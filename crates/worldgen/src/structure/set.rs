//! `StructureSet` (`StructureSet`) and the structure-placement state
//! `ChunkGeneratorStructureState` (`ChunkGeneratorStructureState`, 217
//! lines), including stronghold ring positions, plus the
//! `BiomeSource.findBiomeHorizontal` search the rings use
//! (`BiomeSource`).

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, WorldgenRandom};
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::biome_source::BiomeSource;
use crate::climate::Sampler;
use crate::structure::placement::{ConcentricRingsStructurePlacement, StructurePlacement};
use crate::mth;

/// `StructureSet.StructureSelectionEntry` (`StructureSet`).
#[derive(Clone, Debug)]
pub struct StructureSelectionEntry {
    /// The referenced structure id.
    pub structure: String,
    pub weight: i32,
}

/// `StructureSet` (`StructureSet`).
#[derive(Clone, Debug)]
pub struct StructureSet {
    pub id: String,
    pub structures: Vec<StructureSelectionEntry>,
    pub placement: StructurePlacement,
}

impl StructureSet {
    /// `StructureSet.DIRECT_CODEC` (`StructureSet`).
    pub fn from_json(id: &str, v: &Value) -> Result<Self, String> {
        let structures = v
            .get("structures")
            .and_then(Value::as_array)
            .ok_or("structure_set without `structures`")?
            .iter()
            .map(|entry| {
                Ok(StructureSelectionEntry {
                    structure: entry
                        .get("structure")
                        .and_then(Value::as_str)
                        .ok_or("structure entry without `structure`")?
                        .to_string(),
                    weight: entry.get("weight").and_then(Value::as_i64).unwrap_or(1) as i32,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let placement = StructurePlacement::from_json(
            v.get("placement").ok_or("structure_set without `placement`")?,
        )?;
        Ok(Self {
            id: id.to_string(),
            structures,
            placement,
        })
    }
}

/// Ring positions per concentric-rings structure set
/// (`ChunkGeneratorStructureState.ringPositions`).
#[derive(Default, Debug)]
pub struct RingPositions {
    by_set: FxHashMap<String, Vec<ChunkPos>>,
}

impl RingPositions {
    pub fn contains(&self, set_id: &str, x: i32, z: i32) -> bool {
        self.by_set
            .get(set_id)
            .is_some_and(|positions| positions.contains(&ChunkPos::new(x, z)))
    }

    pub fn get(&self, set_id: &str) -> Option<&[ChunkPos]> {
        self.by_set.get(set_id).map(Vec::as_slice)
    }

    pub fn insert(&mut self, set_id: String, positions: Vec<ChunkPos>) {
        self.by_set.insert(set_id, positions);
    }
}

/// One possible structure set: the parsed set plus a stable placement index
/// (`ChunkGeneratorStructureState.possibleStructureSets`).
#[derive(Clone, Debug)]
pub struct StructureStateEntry {
    pub set: StructureSet,
}

/// `ChunkGeneratorStructureState` (`ChunkGeneratorStructureState`).
pub struct StructureState {
    pub level_seed: i64,
    pub concentric_rings_seed: i64,
    /// Filtered by `hasBiomesForStructureSet`, in registry order
    /// (`ChunkGeneratorStructureState`).
    pub possible_structure_sets: Vec<StructureStateEntry>,
    /// `placementsForStructure` (`ChunkGeneratorStructureState`).
    pub placements_for_structure: FxHashMap<String, Vec<StructurePlacement>>,
    /// Resolved `biomes` holder set per structure id (the registry owns the
    /// JSON; this state only needs the id sets).
    pub structure_biomes: FxHashMap<String, Vec<u16>>,
    pub ring_positions: RingPositions,
    pub has_generated_positions: bool,
}

impl StructureState {
    /// `ChunkGeneratorStructureState.createForNormal`
    /// (`ChunkGeneratorStructureState`).
    ///
    /// `sets` are the parsed `worldgen/structure_set/*.json` entries in
    /// registry (file) order; `structures` resolves a structure id to its
    /// biome id set.
    pub fn create_for_normal(
        sets: &[StructureSet],
        structure_biomes: &dyn Fn(&str) -> Option<Vec<u16>>,
        biome_source: &BiomeSource,
        level_seed: i64,
    ) -> Self {
        Self::create_for_normal_with(None, sets, structure_biomes, biome_source, level_seed)
    }

    /// [`Self::create_for_normal`] under the runtime worldgen data (W11):
    /// `TheEndBiomeSource`'s biome ids resolve through the overlay.
    pub fn create_for_normal_with(
        data: Option<&crate::worldgen_data::WorldgenData>,
        sets: &[StructureSet],
        structure_biomes: &dyn Fn(&str) -> Option<Vec<u16>>,
        biome_source: &BiomeSource,
        level_seed: i64,
    ) -> Self {
        let possible_biomes = match data {
            Some(d) => possible_biomes_with(d, biome_source),
            None => possible_biomes(biome_source),
        };
        let mut biome_map: FxHashMap<String, Vec<u16>> = FxHashMap::default();
        for set in sets {
            for entry in &set.structures {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    biome_map.entry(entry.structure.clone())
                {
                    if let Some(biomes) = structure_biomes(&entry.structure) {
                        slot.insert(biomes);
                    }
                }
            }
        }
        let possible_structure_sets = sets
            .iter()
            .filter(|set| {
                has_biomes_for_structure_set(set, structure_biomes, &possible_biomes)
            })
            .cloned()
            .map(|set| StructureStateEntry { set })
            .collect();
        Self {
            level_seed,
            concentric_rings_seed: level_seed,
            possible_structure_sets,
            placements_for_structure: FxHashMap::default(),
            structure_biomes: biome_map,
            ring_positions: RingPositions::default(),
            has_generated_positions: false,
        }
    }

    /// `ChunkGeneratorStructureState.ensureStructuresGenerated`
    /// (`ChunkGeneratorStructureState`).
    pub fn ensure_structures_generated(
        &mut self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
    ) {
        if self.has_generated_positions {
            return;
        }
        self.generate_positions(biome_source, sampler);
        self.has_generated_positions = true;
    }

    /// `ChunkGeneratorStructureState.generatePositions`
    /// (`ChunkGeneratorStructureState`).
    fn generate_positions(&mut self, biome_source: &BiomeSource, sampler: &Sampler) {
        let possible = possible_biomes(biome_source);
        let mut rings: Vec<(String, ConcentricRingsStructurePlacement)> = Vec::new();
        for entry in &self.possible_structure_sets {
            let set = &entry.set;
            let mut has_any_placeable_structures = false;
            for selection in &set.structures {
                // `structure.biomes().stream().anyMatch(possibleBiomes::contains)`
                // (`ChunkGeneratorStructureState`).
                let hit = self
                    .structure_biomes
                    .get(&selection.structure)
                    .is_some_and(|biomes| biomes.iter().any(|b| possible.contains(b)));
                if hit {
                    self.placements_for_structure
                        .entry(selection.structure.clone())
                        .or_default()
                        .push(set.placement.clone());
                    has_any_placeable_structures = true;
                }
            }
            if has_any_placeable_structures {
                if let StructurePlacement::ConcentricRings(rings_placement) = &set.placement {
                    rings.push((set.id.clone(), rings_placement.clone()));
                }
            }
        }
        for (set_id, placement) in rings {
            let positions = generate_ring_positions(
                &set_id,
                &placement,
                biome_source,
                sampler,
                self.concentric_rings_seed,
            );
            self.ring_positions.insert(set_id, positions);
        }
    }

    /// `ChunkGeneratorStructureState.getRingPositionsFor`
    /// (`ChunkGeneratorStructureState`).
    pub fn ring_positions_for(&self, set_id: &str) -> Option<&[ChunkPos]> {
        self.ring_positions.get(set_id)
    }

    /// Index of a set by id inside `possible_structure_sets`.
    pub fn set_index(&self, set_id: &str) -> Option<usize> {
        self.possible_structure_sets
            .iter()
            .position(|e| e.set.id == set_id)
    }

    /// `StructurePlacement.isStructureChunk` (`StructurePlacement`)
    /// for the set at `set_index`. Lazily generates the concentric-ring
    /// positions on first use; the live generator calls
    /// [`Self::is_structure_chunk_at_cached`] instead (its shared state is
    /// prepared once at pool creation).
    pub fn is_structure_chunk_at(
        &mut self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        set_index: usize,
        source_x: i32,
        source_z: i32,
    ) -> bool {
        self.ensure_structures_generated(biome_source, sampler);
        self.is_structure_chunk_at_cached(set_index, source_x, source_z)
    }

    /// [`Self::is_structure_chunk_at`] over already-generated ring positions
    /// (`&self`: workers share one `StructureState`).
    pub fn is_structure_chunk_at_cached(
        &self,
        set_index: usize,
        source_x: i32,
        source_z: i32,
    ) -> bool {
        let set_id = &self.possible_structure_sets[set_index].set.id;
        let placement = &self.possible_structure_sets[set_index].set.placement;
        if !placement.is_placement_chunk(
            &self.ring_positions,
            set_id,
            self.level_seed,
            source_x,
            source_z,
        ) || !placement.apply_additional_chunk_restrictions(source_x, source_z, self.level_seed)
        {
            return false;
        }
        match placement.base().exclusion_zone.as_ref() {
            None => true,
            Some(zone) => !self.has_structure_chunk_in_range_cached(
                &zone.other_set,
                source_x,
                source_z,
                zone.chunk_count,
            ),
        }
    }

    /// `ChunkGeneratorStructureState.hasStructureChunkInRange`
    /// (`ChunkGeneratorStructureState`).
    pub fn has_structure_chunk_in_range(
        &mut self,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        set_id: &str,
        source_x: i32,
        source_z: i32,
        range: i32,
    ) -> bool {
        self.ensure_structures_generated(biome_source, sampler);
        self.has_structure_chunk_in_range_cached(set_id, source_x, source_z, range)
    }

    /// [`Self::has_structure_chunk_in_range`] over cached positions (`FG7`).
    /// For `RandomSpread`, checks at most `<= 4` spacing-grid cells instead of scanning
    /// `(2*range + 1)^2` chunks (e.g. 441 chunks for Pillager Outpost exclusion around Villages).
    pub fn has_structure_chunk_in_range_cached(
        &self,
        set_id: &str,
        source_x: i32,
        source_z: i32,
        range: i32,
    ) -> bool {
        let Some(set_index) = self.set_index(set_id) else {
            return false;
        };
        let min_x = source_x - range;
        let max_x = source_x + range;
        let min_z = source_z - range;
        let max_z = source_z + range;
        let placement = &self.possible_structure_sets[set_index].set.placement;
        match placement {
            StructurePlacement::RandomSpread(p) => {
                let gx0 = min_x.div_euclid(p.spacing);
                let gx1 = max_x.div_euclid(p.spacing);
                let gz0 = min_z.div_euclid(p.spacing);
                let gz1 = max_z.div_euclid(p.spacing);
                for gx in gx0..=gx1 {
                    for gz in gz0..=gz1 {
                        let cand = p.potential_chunk_in_grid(self.level_seed, gx, gz);
                        if cand.x >= min_x
                            && cand.x <= max_x
                            && cand.z >= min_z
                            && cand.z <= max_z
                            && placement.apply_additional_chunk_restrictions(
                                cand.x,
                                cand.z,
                                self.level_seed,
                            )
                        {
                            let excluded = match placement.base().exclusion_zone.as_ref() {
                                None => false,
                                Some(zone) => self.has_structure_chunk_in_range_cached(
                                    &zone.other_set,
                                    cand.x,
                                    cand.z,
                                    zone.chunk_count,
                                ),
                            };
                            if !excluded {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            StructurePlacement::ConcentricRings(_) => {
                let Some(positions) = self.ring_positions.get(set_id) else {
                    return false;
                };
                for &pos in positions {
                    if pos.x >= min_x
                        && pos.x <= max_x
                        && pos.z >= min_z
                        && pos.z <= max_z
                        && placement.apply_additional_chunk_restrictions(
                            pos.x,
                            pos.z,
                            self.level_seed,
                        )
                    {
                        let excluded = match placement.base().exclusion_zone.as_ref() {
                            None => false,
                            Some(zone) => self.has_structure_chunk_in_range_cached(
                                &zone.other_set,
                                pos.x,
                                pos.z,
                                zone.chunk_count,
                            ),
                        };
                        if !excluded {
                            return true;
                        }
                    }
                }
                false
            }
        }
    }
}

/// `ChunkGeneratorStructureState.hasBiomesForStructureSet`
/// (`ChunkGeneratorStructureState`).
fn has_biomes_for_structure_set(
    set: &StructureSet,
    structure_biomes: &dyn Fn(&str) -> Option<Vec<u16>>,
    possible_biomes: &[u16],
) -> bool {
    set.structures.iter().any(|entry| {
        structure_biomes(&entry.structure).is_some_and(|biomes| {
            biomes.iter().any(|b| possible_biomes.contains(b))
        })
    })
}

/// `BiomeSource.possibleBiomes()` (`BiomeSource`): the
/// distinct biome ids the source can produce.
pub fn possible_biomes(source: &BiomeSource) -> Vec<u16> {
    possible_biomes_resolved(source, None)
}

/// [`possible_biomes`] with the overlay's biome ids (W11): the
/// `TheEndBiomeSource`'s five fixed names resolve through the overlay.
pub fn possible_biomes_with(data: &crate::worldgen_data::WorldgenData, source: &BiomeSource) -> Vec<u16> {
    possible_biomes_resolved(source, Some(data))
}

fn possible_biomes_resolved(
    source: &BiomeSource,
    data: Option<&crate::worldgen_data::WorldgenData>,
) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    match source {
        // `MultiNoiseBiomeSource.collectPossibleBiomes`
        // (`MultiNoiseBiomeSource`).
        BiomeSource::MultiNoise(s) => {
            for (_, biome) in s.parameters().values() {
                if !out.contains(biome) {
                    out.push(*biome);
                }
            }
        }
        // `TheEndBiomeSource.collectPossibleBiomes`
        // (`TheEndBiomeSource`).
        BiomeSource::TheEnd(_) => {
            for name in [
                "minecraft:the_end",
                "minecraft:end_highlands",
                "minecraft:end_midlands",
                "minecraft:small_end_islands",
                "minecraft:end_barrens",
            ] {
                out.push(match data {
                    Some(d) => d.biome_id(name),
                    None => crate::biome_source::biome_id_for(name),
                });
            }
        }
    }
    out
}

/// `BiomeSource.findBiomeHorizontal(x, y, z, searchRadius, allowed, random, sampler)`
/// (`BiomeSource`) → the `skipSteps = 1`, `findClosest = false`
/// overload (`BiomeSource`).
pub fn find_biome_horizontal(
    source: &BiomeSource,
    sampler: &Sampler,
    origin_x: i32,
    origin_y: i32,
    origin_z: i32,
    search_radius: i32,
    allowed: &dyn Fn(u16) -> bool,
    random: &mut RandomSource,
) -> Option<(BlockPos, u16)> {
    let noise_center_x = origin_x >> 2;
    let noise_center_z = origin_z >> 2;
    let noise_radius = search_radius >> 2;
    let noise_y = origin_y >> 2;
    let mut result: Option<(BlockPos, u16)> = None;
    let mut found = 0;
    let mut current_radius = noise_radius;
    while current_radius <= noise_radius {
        let mut z = -current_radius;
        while z <= current_radius {
            let mut x = -current_radius;
            while x <= current_radius {
                let noise_x = noise_center_x + x;
                let noise_z = noise_center_z + z;
                let biome = source.get_noise_biome(noise_x, noise_y, noise_z, sampler);
                if allowed(biome) {
                    if result.is_none() || random.next_int_bound(found + 1) == 0 {
                        let result_pos = BlockPos::new(noise_x << 2, origin_y, noise_z << 2);
                        result = Some((result_pos, biome));
                    }
                    found += 1;
                }
                x += 1;
            }
            z += 1;
        }
        current_radius += 1;
    }
    result
}

/// `ChunkGeneratorStructureState.generateRingPositions`
/// (`ChunkGeneratorStructureState`).
pub fn generate_ring_positions(
    set_id: &str,
    placement: &ConcentricRingsStructurePlacement,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    concentric_rings_seed: i64,
) -> Vec<ChunkPos> {
    if placement.count == 0 {
        return Vec::new();
    }
    let distance = placement.distance;
    let count = placement.count;
    let mut spread = placement.spread;
    let preferred = &placement.preferred_biomes;
    let allowed = move |biome: u16| preferred.contains(&biome);
    let mut random = RandomSource::create(0);
    random.set_seed(concentric_rings_seed);
    let mut angle = random.next_double() * std::f64::consts::PI * 2.0;
    let mut position_in_circle = 0;
    let mut circle = 0;
    let mut tasks: Vec<ChunkPos> = Vec::with_capacity(count as usize);
    for i in 0..count {
        let dist = 4.0 * distance as f64
            + (distance as f64) * (circle as f64) * 6.0
            + (random.next_double() - 0.5) * (distance as f64 * 2.5);
        // `Math.round(double)` is `floor(x + 0.5)`, not Rust's round-half-away.
        let initial_x = mth::floor(libm::cos(angle) * dist + 0.5);
        let initial_z = mth::floor(libm::sin(angle) * dist + 0.5);
        let mut biome_search_generator = random.fork();
        let found = find_biome_horizontal(
            biome_source,
            sampler,
            (initial_x << 4) + 8,
            0,
            (initial_z << 4) + 8,
            112,
            &allowed,
            &mut biome_search_generator,
        );
        // `Util.sequence` preserves task order, so results line up with the
        // ring order even though vanilla runs them on an executor.
        match found {
            Some((position, _)) => tasks.push(ChunkPos::new(position.x >> 4, position.z >> 4)),
            None => tasks.push(ChunkPos::new(initial_x, initial_z)),
        }
        angle += std::f64::consts::PI * 2.0 / spread as f64;
        position_in_circle += 1;
        if position_in_circle == spread {
            circle += 1;
            position_in_circle = 0;
            spread += 2 * spread / (circle + 1);
            spread = spread.min(count - i);
            angle += random.next_double() * std::f64::consts::PI * 2.0;
        }
    }
    let _ = set_id;
    tasks
}

/// `ChunkGenerator.createStructures`' weighted structure selection
/// (`ChunkGenerator`): `WorldgenRandom(new LegacyRandomSource(0L))`
/// + `setLargeFeatureSeed(levelSeed, x, z)`, one entry at a time, dropping the
/// previous entry when its generation failed.
pub struct WeightedSelector {
    random: WorldgenRandom,
    options: Vec<usize>,
    total: i32,
    last: Option<usize>,
    single: bool,
}

impl WeightedSelector {
    pub fn new(
        structures: &[StructureSelectionEntry],
        level_seed: i64,
        source_x: i32,
        source_z: i32,
    ) -> Self {
        if structures.len() == 1 {
            return Self {
                random: WorldgenRandom::new(RandomSource::create(0)),
                options: vec![0],
                total: structures[0].weight,
                last: None,
                single: true,
            };
        }
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        random.set_large_feature_seed(level_seed, source_x, source_z);
        Self {
            random,
            options: (0..structures.len()).collect(),
            total: structures.iter().map(|s| s.weight).sum(),
            last: None,
            single: false,
        }
    }

    /// The next entry vanilla would try, dropping the previous (failed) one.
    pub fn next_candidate(&mut self, structures: &[StructureSelectionEntry]) -> Option<usize> {
        if self.single {
            return match self.last {
                None => {
                    self.last = Some(0);
                    Some(0)
                }
                Some(_) => None,
            };
        }
        if let Some(previous) = self.last.take() {
            if let Some(pos) = self.options.iter().position(|i| *i == previous) {
                self.options.remove(pos);
            }
            self.total -= structures[previous].weight;
        }
        if self.options.is_empty() {
            return None;
        }
        let mut choice = self.random.next_int_bound(self.total);
        let mut index = 0usize;
        for &option in &self.options {
            choice -= structures[option].weight;
            if choice < 0 {
                break;
            }
            index += 1;
        }
        if index >= self.options.len() {
            index = self.options.len() - 1;
        }
        let selected = self.options[index];
        self.last = Some(selected);
        Some(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::placement::{
        ExclusionZone, FrequencyReductionMethod, PlacementBase, RandomSpreadStructurePlacement,
        RandomSpreadType,
    };

    fn make_set(
        id: &str,
        spacing: i32,
        separation: i32,
        spread_type: RandomSpreadType,
        salt: i32,
        frequency: f32,
        exclusion_zone: Option<ExclusionZone>,
    ) -> StructureStateEntry {
        StructureStateEntry {
            set: StructureSet {
                id: id.to_string(),
                structures: vec![StructureSelectionEntry {
                    structure: format!("{id}_s"),
                    weight: 1,
                }],
                placement: StructurePlacement::RandomSpread(RandomSpreadStructurePlacement {
                    base: PlacementBase {
                        locate_offset: (0, 0, 0),
                        frequency_reduction_method: FrequencyReductionMethod::Default,
                        frequency,
                        salt,
                        exclusion_zone,
                    },
                    spacing,
                    separation,
                    spread_type,
                }),
            },
        }
    }

    #[test]
    fn has_structure_chunk_in_range_grid_scan_matches_brute_force() {
        let state = StructureState {
            level_seed: 20_260_930,
            concentric_rings_seed: 20_260_930,
            possible_structure_sets: vec![
                make_set(
                    "minecraft:villages",
                    34,
                    8,
                    RandomSpreadType::Linear,
                    10387312,
                    1.0,
                    None,
                ),
                make_set(
                    "minecraft:pillager_outposts",
                    32,
                    8,
                    RandomSpreadType::Triangular,
                    165745296,
                    0.2,
                    Some(ExclusionZone {
                        other_set: "minecraft:villages".to_string(),
                        chunk_count: 10,
                    }),
                ),
                make_set(
                    "minecraft:small_grid",
                    5,
                    1,
                    RandomSpreadType::Linear,
                    42,
                    0.5,
                    None,
                ),
            ],
            placements_for_structure: FxHashMap::default(),
            structure_biomes: FxHashMap::default(),
            ring_positions: RingPositions::default(),
            has_generated_positions: true,
        };

        let brute_force = |set_id: &str, sx: i32, sz: i32, range: i32| -> bool {
            let idx = state.set_index(set_id).unwrap();
            for x in (sx - range)..=(sx + range) {
                for z in (sz - range)..=(sz + range) {
                    if state.is_structure_chunk_at_cached(idx, x, z) {
                        return true;
                    }
                }
            }
            false
        };

        for (set_id, range) in [
            ("minecraft:villages", 10),
            ("minecraft:pillager_outposts", 10),
            ("minecraft:small_grid", 7),
        ] {
            for sx in (-60..=60).step_by(7) {
                for sz in (-60..=60).step_by(7) {
                    assert_eq!(
                        state.has_structure_chunk_in_range_cached(set_id, sx, sz, range),
                        brute_force(set_id, sx, sz, range),
                        "mismatch for {set_id} at ({sx},{sz}) r={range}"
                    );
                }
            }
        }
    }
}
