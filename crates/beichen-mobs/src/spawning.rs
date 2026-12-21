//! Natural spawning (plan item M3) — a port of
//! `NaturalSpawner` (26.1.2) plus the classes
//! it drives:
//!
//! - `NaturalSpawner` — `SpawnState` (per-category counts + the
//!   `PotentialCalculator` charge field), `getFilteredSpawningCategories`,
//!   `spawnForChunk`, `spawnCategoryForChunk`/`spawnCategoryForPosition`
//!   (pack spawning), `isValidSpawnPostitionForType`, `isValidPositionForMob`,
//!   `isValidEmptySpawnBlock`, `getRandomPosWithin`,
//!   `spawnMobsForChunkGeneration`, `getTopNonCollidingPos`.
//! - `SpawnPlacements` + `SpawnPlacementTypes` — the per-type
//!   placement/heightmap table and `checkSpawnRules`.
//! - `Mob.checkMobSpawnRules` (`Mob`), `Monster.check*SpawnRules`
//!   (`Monster`), `Animal.checkAnimalSpawnRules`
//!   (`Animal`), `Slime.checkSlimeSpawnRules`
//!   (`cubemob/Slime`).
//! - `PotentialCalculator`, `LocalMobCapCalculator`.
//! - `ServerChunkCache.tickChunks`/`tickSpawningChunk`
//!   (`ServerChunkCache`) — the per-tick driver: spawnable-chunk
//!   count, category filter, `Util.shuffle` of the candidate chunks, then
//!   `spawnForChunk` per chunk.
//! - `ChunkMap.collectSpawningChunks` (`ChunkMap`) /
//!   `playerIsCloseEnoughForSpawning` and
//!   `DistanceManager.getNaturalSpawnChunkCount` (`DistanceManager`)
//!   for the chunk sets.
//! - `Level.updateSkyBrightness` (`Level`) + the
//!   `minecraft:gameplay/sky_light_level` timeline track
//!   (`data/minecraft/timeline/day.json`) for `skyDarken`.
//! - `DifficultyInstance` (`getSpecialMultiplier`) for `finalizeSpawn`.
//!
//! Paper/CraftBukkit knobs (all read through [`spawn_knobs`], one accessor):
//! per-player mob counts (`0027-Optional-per-player-mob-spawns.patch`),
//! `bukkit.yml` `spawn-limits` / `ticks-per` (`NaturalSpawner`
//! `getFilteredSpawningCategories`), spigot `mob-spawn-range`. Until the
//! Phase-7 knob wiring lands (`Server.knobs`) the accessor returns the
//! vanilla values, which is exactly vanilla behavior.
//!
//! Deliberate divergences (all documented at the site):
//! - `Level.getBiome` (the 3x3x3 zoomed `BiomeManager` biome) is read from the
//!   chunk's stored biome instead of re-sampling multi-noise; identical except
//!   within ~4 blocks of a biome border.
//! - Structure spawn lists come from the generation cache's published starts
//!   (`mc_worldgen::chunkgen::mobs_at`), so they exist only while the generator
//!   pool holds that chunk: `[world] source = "region"` worlds without
//!   `generate_missing` have no starts and fall back to the biome list, which
//!   is also what a structure chunk this process never generated answers.
//! - Types the M0 living model does not create yet (`MobData::new` → `None`)
//!   are skipped at the `getMobForSpawn` step, exactly where vanilla would
//!   fail to construct them; each type is logged once and counted
//!   ([`spawn_stats`]) so tests can report the coverage gap.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use mc_data::block::BlockState;
use mc_data::entity::EntityType;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_random::LegacyRandomSource;
pub use mc_worldgen::mob_spawns::{MobCategory, MobSpawnSettings};
use mc_worldgen::mob_spawns::{
    mob_spawns_for_biome, weighted_random, SpawnerData, MOB_CATEGORY_COUNT,
};
use rustc_hash::{FxHashMap, FxHashSet};
use tracing::debug;

use beichen_player::entity::store::EntData;
use beichen_world::poi::Occupancy;

use beichen_state::features::Feature;
use crate::mobs;
use crate::raids;
use beichen_state::level::{Level, LevelId};
use beichen_world::gamerules::{self, rules};
use beichen_world::World;

// ---------------------------------------------------------------------------
// Constants (`NaturalSpawner`)
// ---------------------------------------------------------------------------

/// `MIN_SPAWN_DISTANCE` = 24 blocks (`NaturalSpawner`).
const MIN_SPAWN_DISTANCE_SQR: f64 = 576.0;
/// `SPAWN_DISTANCE_CHUNK` (`NaturalSpawner`).
pub const SPAWN_DISTANCE_CHUNK: i32 = 8;
/// `SPAWN_DISTANCE_BLOCK` (`NaturalSpawner`).
pub const SPAWN_DISTANCE_BLOCK: i32 = 128;
/// `MAGIC_NUMBER = (int)Math.pow(17.0, 2.0)` = 289 (`NaturalSpawner`).
const MAGIC_NUMBER: i32 = 289;

/// `NaturalSpawner.SpawnState.canSpawnForCategoryGlobal`'s cap (`NaturalSpawner`):
/// `mobCategory.getMaxInstancesPerChunk() * spawnableChunkCount / MAGIC_NUMBER`, with `limit` the per-category maximum
/// (CraftBukkit's `limit` parameter, `NaturalSpawner`).
pub fn global_mob_cap(limit: i32, spawnable_chunk_count: i32) -> i32 {
    limit * spawnable_chunk_count / MAGIC_NUMBER
}

/// `ChunkMap.playerIsCloseEnoughForSpawning` — `distanceToChunk < 16384.0`
/// (128², `ChunkMap`).
const SPAWN_CHUNK_RANGE_SQR: f64 = 16384.0;
/// `Level.getMinY()` — the level's build floor (nether/end 0, overworld -64).
#[inline]
fn min_y(level: &Level) -> i32 {
    level.spec.min_y
}

// ---------------------------------------------------------------------------
// Per-category spawn counters / inert-type accounting
// ---------------------------------------------------------------------------

static SPAWNED_BY_CATEGORY: [AtomicU64; MOB_CATEGORY_COUNT] =
    [const { AtomicU64::new(0) }; MOB_CATEGORY_COUNT];
static INERT_SKIPS: AtomicU64 = AtomicU64::new(0);
/// Spawn-eligible chunks visited by the per-tick pass.
static CHUNKS_TRIED: AtomicU64 = AtomicU64::new(0);
/// Candidate positions the pack loop evaluated.
static CANDIDATES_TRIED: AtomicU64 = AtomicU64::new(0);
/// Candidates that passed the ≥24-block player/respawn distance gate.
static PASSED_DISTANCE: AtomicU64 = AtomicU64::new(0);
/// Candidates that passed `isValidSpawnPostitionForType`.
static PASSED_VALIDITY: AtomicU64 = AtomicU64::new(0);
/// Candidates that reached `getMobForSpawn` (i.e. passed the `SpawnState`
/// charge test too).
static PASSED_CHARGE: AtomicU64 = AtomicU64::new(0);
/// Per-stage rejection counters for `isValidSpawnPostitionForType`.
static VALIDITY_FAILS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
/// Stage names for [`SpawnStats::validity_fails`].
pub const VALIDITY_STAGES: [&str; 7] = [
    "category",
    "far-from-player",
    "can-summon",
    "biome-list",
    "placement",
    "spawn-rules",
    "collision",
];
static INERT_TYPES: LazyLock<Mutex<FxHashSet<u16>>> = LazyLock::new(|| Mutex::new(FxHashSet::default()));

/// Snapshot of the module's process-wide spawn counters. Tests read this to
/// report the per-category spawn counts and the coverage gap (types the M0
/// living model cannot create yet).
#[derive(Clone, Debug, Default)]
pub struct SpawnStats {
    /// Spawns per [`MobCategory`] index.
    pub spawned: [u64; MOB_CATEGORY_COUNT],
    /// Spawn attempts dropped because the type has no `MobData` yet.
    pub inert_skips: u64,
    /// Those types' registry names, sorted.
    pub inert_types: Vec<&'static str>,
    /// Spawn-eligible chunks visited.
    pub chunks_tried: u64,
    /// Pack-loop candidate positions evaluated.
    pub candidates_tried: u64,
    /// Candidates that passed the player-distance gate.
    pub passed_distance: u64,
    /// Candidates that passed the placement/light/collision checks.
    pub passed_validity: u64,
    /// Candidates that passed the biome spawn-charge test (reached
    /// `getMobForSpawn`).
    pub passed_charge: u64,
    /// Rejections per `isValidSpawnPostitionForType` stage (see
    /// `VALIDITY_STAGES`).
    pub validity_fails: [u64; 7],
}

/// [`SpawnStats`] for this process.
pub fn spawn_stats() -> SpawnStats {
    let mut spawned = [0u64; MOB_CATEGORY_COUNT];
    for (i, c) in SPAWNED_BY_CATEGORY.iter().enumerate() {
        spawned[i] = c.load(Ordering::Relaxed);
    }
    let mut inert_types: Vec<&'static str> = INERT_TYPES
        .lock()
        .expect("inert type set")
        .iter()
        .map(|id| EntityType(*id).name())
        .collect();
    inert_types.sort_unstable();
    SpawnStats {
        spawned,
        inert_skips: INERT_SKIPS.load(Ordering::Relaxed),
        inert_types,
        chunks_tried: CHUNKS_TRIED.load(Ordering::Relaxed),
        candidates_tried: CANDIDATES_TRIED.load(Ordering::Relaxed),
        passed_distance: PASSED_DISTANCE.load(Ordering::Relaxed),
        passed_validity: PASSED_VALIDITY.load(Ordering::Relaxed),
        passed_charge: PASSED_CHARGE.load(Ordering::Relaxed),
        validity_fails: std::array::from_fn(|i| VALIDITY_FAILS[i].load(Ordering::Relaxed)),
    }
}

/// Reset [`spawn_stats`] (tests).
pub fn reset_spawn_stats() {
    for c in SPAWNED_BY_CATEGORY.iter() {
        c.store(0, Ordering::Relaxed);
    }
    INERT_SKIPS.store(0, Ordering::Relaxed);
    INERT_TYPES.lock().expect("inert type set").clear();
    CHUNKS_TRIED.store(0, Ordering::Relaxed);
    CANDIDATES_TRIED.store(0, Ordering::Relaxed);
    PASSED_DISTANCE.store(0, Ordering::Relaxed);
    PASSED_VALIDITY.store(0, Ordering::Relaxed);
    PASSED_CHARGE.store(0, Ordering::Relaxed);
    for c in VALIDITY_FAILS.iter() {
        c.store(0, Ordering::Relaxed);
    }
}

/// One spawn attempt reached `getMobForSpawn` and the type has no M0 model.
fn note_inert_type(type_id: u16) {
    INERT_SKIPS.fetch_add(1, Ordering::Relaxed);
    let first = INERT_TYPES.lock().expect("inert type set").insert(type_id);
    if first {
        debug!(
            "natural spawning: {} has no living model yet; skipping its spawns (coverage inert)",
            EntityType(type_id).name()
        );
    }
}

fn note_spawn(category: MobCategory) {
    SPAWNED_BY_CATEGORY[category.index()].fetch_add(1, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Optional fleet-profile instrumentation (feature `fleet-profile`)
// ---------------------------------------------------------------------------
//
// Coarse-grained only: timers are taken at tick / 64-chunk-batch boundaries
// and counts are accumulated in plain locals (or per-batch fields) and flushed
// to the atomics below once per tick, chunk-category call, or batch — never
// per candidate, and never from a worker thread (workers fill batch-local
// fields the tick thread folds in at join). With the feature off every use
// site compiles out. The serial
// path interleaves candidate evaluation with summon/finalize inside
// `spawn_category_for_position`, so its finalize time is included in
// `serial_candidates`; `join_finalize` is the parallel path's distinct serial
// join (live cap re-check, `summon_mob_raw` entity insertion, finalize).
#[cfg(feature = "fleet-profile")]
mod spawn_profile {
    use super::{AtomicU64, Ordering};
    use std::time::Instant;

    pub(crate) const SETUP_STATE: usize = 0;
    pub(crate) const GATHER: usize = 1;
    pub(crate) const SERIAL_CANDIDATES: usize = 2;
    pub(crate) const FORK_CANDIDATES: usize = 3;
    pub(crate) const FORK_WORKER_CPU: usize = 4;
    pub(crate) const JOIN_FINALIZE: usize = 5;
    pub(crate) const CAPS_CHECKED: usize = 6;
    pub(crate) const CANDIDATES: usize = 7;
    pub(crate) const ACCEPTED: usize = 8;
    pub(crate) const CHUNKS_TRIED_COUNT: usize = 9;

    pub(crate) const NAMES: [&str; 10] = [
        "setup_state",
        "gather",
        "serial_candidates",
        "fork_candidates",
        "fork_worker_elapsed",
        "join_finalize",
        "caps_checked",
        "candidates",
        "accepted",
        "chunks_tried",
    ];

    static CALLS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
    static NS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

    pub(crate) fn add(stage: usize, calls: u64, ns: u64) {
        if calls > 0 {
            CALLS[stage].fetch_add(calls, Ordering::Relaxed);
        }
        if ns > 0 {
            NS[stage].fetch_add(ns, Ordering::Relaxed);
        }
    }

    pub(crate) fn take() -> Vec<(&'static str, u64, u64)> {
        NAMES
            .iter()
            .enumerate()
            .map(|(i, name)| {
                (
                    *name,
                    CALLS[i].swap(0, Ordering::Relaxed),
                    NS[i].swap(0, Ordering::Relaxed),
                )
            })
            .collect()
    }

    /// Scoped coarse timer; dropping (explicit, at scope end, or on an early
    /// return) records one timed interval.
    pub(crate) struct Timer {
        stage: usize,
        start: Instant,
    }

    impl Timer {
        pub(crate) fn start(stage: usize) -> Self {
            Self {
                stage,
                start: Instant::now(),
            }
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            add(self.stage, 1, self.start.elapsed().as_nanos() as u64);
        }
    }

    /// Plain-local counts flushed once when the scope ends (a chunk/category
    /// call, or a whole serial tick pass) — one atomic add per nonzero field.
    pub(crate) struct Counts {
        pub(crate) caps: u64,
        pub(crate) candidates: u64,
        pub(crate) accepted: u64,
        pub(crate) chunks: u64,
    }

    impl Counts {
        pub(crate) fn new() -> Self {
            Self {
                caps: 0,
                candidates: 0,
                accepted: 0,
                chunks: 0,
            }
        }
    }

    impl Drop for Counts {
        fn drop(&mut self) {
            add(CAPS_CHECKED, self.caps, 0);
            add(CANDIDATES, self.candidates, 0);
            add(ACCEPTED, self.accepted, 0);
            add(CHUNKS_TRIED_COUNT, self.chunks, 0);
        }
    }
}

/// Drain the `fleet-profile` natural-spawn stage totals since the last take:
/// `(name, calls-or-count, cumulative wall ns)`. Timer stages report calls =
/// timed intervals and ns = wall time (`fork_worker_elapsed` sums elapsed
/// time across batches, not CPU time). Count stages report ns = 0.
#[cfg(feature = "fleet-profile")]
pub fn spawn_profile_take() -> Vec<(&'static str, u64, u64)> {
    spawn_profile::take()
}

// ---------------------------------------------------------------------------
// Paper / CraftBukkit knobs — the single accessor
// ---------------------------------------------------------------------------

/// Spawn knobs resolved for one tick. `SpawnKnobs::vanilla()` is bit-for-bit
/// vanilla: caps equal `MobCategory.getMaxInstancesPerChunk`, `ticks-per`
/// equal CraftBukkit's defaults (`CraftSpawnCategory.getDefaultTicksPerSpawn`,
/// i.e. animals 400, everything else 1), `mob-spawn-range` 8 and per-player
/// mob counts off (`LocalMobCapCalculator`, the vanilla path).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpawnKnobs {
    /// `bukkit.yml` `spawn-limits` per category (`SpawnLimits`).
    pub spawn_limits: [i32; MOB_CATEGORY_COUNT],
    /// `bukkit.yml` `ticks-per` per category: a category is attempted only
    /// when `gameTime % ticks_per == 0` (`NaturalSpawner`).
    pub ticks_per: [i64; MOB_CATEGORY_COUNT],
    /// Spigot `mob-spawn-range` in chunks (`SpigotWorldConfig.mobSpawnRange`,
    /// capped at 8 like the Paper patch does at
    /// `ServerChunkCache`).
    pub mob_spawn_range: i32,
    /// Paper `entities.spawning.per-player-mob-spawns`. `false` = the vanilla
    /// `LocalMobCapCalculator` + global-cap path.
    pub per_player_mob_spawns: bool,
}

impl SpawnKnobs {
    /// Vanilla / CraftBukkit defaults (see the struct docs).
    pub const fn vanilla() -> Self {
        let mut spawn_limits = [0i32; MOB_CATEGORY_COUNT];
        let mut ticks_per = [1i64; MOB_CATEGORY_COUNT];
        let mut i = 0;
        while i < MOB_CATEGORY_COUNT {
            spawn_limits[i] = MobCategory::ALL[i].max_instances_per_chunk();
            i += 1;
        }
        // `CraftSpawnCategory.getDefaultTicksPerSpawn`: ANIMAL (CREATURE) 400,
        // every other valid category 1.
        ticks_per[MobCategory::Creature.index()] = 400;
        Self {
            spawn_limits,
            ticks_per,
            mob_spawn_range: SPAWN_DISTANCE_CHUNK,
            per_player_mob_spawns: false,
        }
    }
}

/// The one place the spawner reads Paper/CraftBukkit knobs
/// (`beichen_paper::Knobs`: caps and ticks-per from `bukkit` are server-wide;
/// `mob-spawn-range` and `per-player-mob-spawns` come from the level's knobs).
///
/// Mapping (`CraftSpawnCategory.toBukkit` / `getConfigNameSpawnLimit` /
/// `getConfigNameTicksPerSpawn`):
/// - `bukkit.spawn_limits` -> `MobCategory.getMaxInstancesPerChunk` override;
/// - `bukkit.ticks_per.monster_spawns`/`animal_spawns` -> the per-category
///   cadence, every other category keeps CraftBukkit's default of 1
///   (`CraftSpawnCategory.getDefaultTicksPerSpawn`);
/// - `spigot.mob_spawn_range` -> the reduced spawn radius used when
///   collecting spawn chunks, capped at 8 and at the player's view distance
///   exactly as the Paper patch does (`ServerChunkCache`,
///   `ChunkMap`);
/// - `paper_world.per_player_mob_spawns` -> `LocalMobCapCalculator` vs the
///   per-player mob-count path (`0027-Optional-per-player-mob-spawns.patch`).
pub fn spawn_knobs(server: &beichen_state::ServerState, level: LevelId) -> SpawnKnobs {
    let k = &server.core().knobs;
    let lk = server.level_knobs(level);
    let l = &k.bukkit.spawn_limits;
    let pl = &lk.paper_world.spawn_limits;
    let pick_limit = |paper: i32, bukkit: i32| if paper >= 0 { paper } else { bukkit };
    let mut spawn_limits = [0i32; MOB_CATEGORY_COUNT];
    spawn_limits[MobCategory::Monster.index()] = pick_limit(pl.monster, l.monsters);
    spawn_limits[MobCategory::Creature.index()] = pick_limit(pl.creature, l.animals);
    spawn_limits[MobCategory::WaterCreature.index()] = pick_limit(pl.water_creature, l.water_animals);
    spawn_limits[MobCategory::WaterAmbient.index()] = pick_limit(pl.water_ambient, l.water_ambient);
    spawn_limits[MobCategory::UndergroundWaterCreature.index()] =
        pick_limit(pl.underground_water_creature, l.water_underground_creature);
    spawn_limits[MobCategory::Axolotls.index()] = pick_limit(pl.axolotls, l.axolotls);
    spawn_limits[MobCategory::Ambient.index()] = pick_limit(pl.ambient, l.ambient);
    spawn_limits[MobCategory::Misc.index()] = -1;

    let bt = &k.bukkit.ticks_per;
    let pt = &lk.paper_world.ticks_per_spawn;
    let pick_ticks = |paper: i32, bukkit: i32| (if paper >= 0 { paper } else { bukkit }) as i64;
    let mut ticks_per = [1i64; MOB_CATEGORY_COUNT];
    ticks_per[MobCategory::Monster.index()] = pick_ticks(pt.monster, bt.monster_spawns);
    ticks_per[MobCategory::Creature.index()] = pick_ticks(pt.creature, bt.animal_spawns);
    ticks_per[MobCategory::WaterCreature.index()] = pick_ticks(pt.water_creature, bt.water_spawns);
    ticks_per[MobCategory::WaterAmbient.index()] =
        pick_ticks(pt.water_ambient, bt.water_ambient_spawns);
    ticks_per[MobCategory::UndergroundWaterCreature.index()] =
        pick_ticks(pt.underground_water_creature, bt.water_underground_creature_spawns);
    ticks_per[MobCategory::Axolotls.index()] = pick_ticks(pt.axolotls, bt.axolotl_spawns);
    ticks_per[MobCategory::Ambient.index()] = pick_ticks(pt.ambient, bt.ambient_spawns);
    SpawnKnobs {
        spawn_limits,
        ticks_per,
        mob_spawn_range: lk.spigot.mob_spawn_range.min(SPAWN_DISTANCE_CHUNK),
        per_player_mob_spawns: lk.paper_world.per_player_mob_spawns,
    }
}

// ---------------------------------------------------------------------------
// PotentialCalculator (`PotentialCalculator`)
// ---------------------------------------------------------------------------

/// `PotentialCalculator` — the charge field used by biome `spawn_costs`
/// (soul sand valley / warped forest in 26.1.2).
#[derive(Default)]
pub struct PotentialCalculator {
    charges: Vec<(BlockPos, f64)>,
}

impl PotentialCalculator {
    /// `addCharge` — zero charges are not stored (`PotentialCalculator`).
    pub fn add_charge(&mut self, pos: BlockPos, charge: f64) {
        if charge != 0.0 {
            self.charges.push((pos, charge));
        }
    }

    /// `getPotentialEnergyChange` (`PotentialCalculator`).
    pub fn potential_energy_change(&self, pos: BlockPos, charge: f64) -> f64 {
        if charge == 0.0 {
            return 0.0;
        }
        let mut change = 0.0;
        for (p, c) in &self.charges {
            let dx = (p.x - pos.x) as f64;
            let dy = (p.y - pos.y) as f64;
            let dz = (p.z - pos.z) as f64;
            let dist_sqr = dx * dx + dy * dy + dz * dz;
            change += if dist_sqr == 0.0 { f64::INFINITY } else { c / dist_sqr.sqrt() };
        }
        change * charge
    }
}

// ---------------------------------------------------------------------------
// LocalMobCapCalculator (`LocalMobCapCalculator`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NearPlayers {
    /// Bit `i` is set iff `players[i]` is within the 128-block spawning sphere of the chunk.
    Mask(u128),
    /// Overflow fallback when `players.len() > 128`: slice `start..end` inside `near_indices`.
    Span(u32, u32),
}

/// `LocalMobCapCalculator` — the vanilla per-chunk player-adjacent cap.
/// `players_near_chunk` caches `ChunkMap.getPlayersCloseForSpawning` per
/// chunk; `player_mob_counts` is indexed by slot in `players` (since the snapshot
/// slice is immutable within a spawn pass).
#[derive(Default)]
pub struct LocalMobCapCalculator {
    players_near_chunk: FxHashMap<(i32, i32), NearPlayers>,
    near_indices: Vec<usize>,
    player_mob_counts: Vec<[i32; MOB_CATEGORY_COUNT]>,
    /// Per-player vanilla counts-entry existence: `addMob` creates the entry
    /// (`computeIfAbsent`) for every player close to the added mob, and
    /// `canSpawn` treats a player with NO entry as always under cap. The
    /// distinction is observable only for `MISC` (cap `-1`): an entry with
    /// count 0 fails `0 < -1`, a missing entry passes.
    player_counted: Vec<bool>,
}

impl LocalMobCapCalculator {
    fn near_set(&mut self, pos: ChunkPos, players: &[PlayerSnapshot]) -> NearPlayers {
        if let Some(&near) = self.players_near_chunk.get(&(pos.x, pos.z)) {
            return near;
        }
        // `getPlayersCloseForSpawning` uses the plain 128-block radius (`ChunkMap`).
        let near = if players.len() <= 128 {
            let mut mask = 0u128;
            for (idx, p) in players.iter().enumerate() {
                if player_close_enough_for_spawning(p, pos, SPAWN_CHUNK_RANGE_SQR) {
                    mask |= 1u128 << idx;
                }
            }
            NearPlayers::Mask(mask)
        } else {
            let start = self.near_indices.len() as u32;
            for (idx, p) in players.iter().enumerate() {
                if player_close_enough_for_spawning(p, pos, SPAWN_CHUNK_RANGE_SQR) {
                    self.near_indices.push(idx);
                }
            }
            NearPlayers::Span(start, self.near_indices.len() as u32)
        };
        self.players_near_chunk.insert((pos.x, pos.z), near);
        near
    }

    fn mark_counted(&mut self, idx: usize) {
        if self.player_counted.len() <= idx {
            self.player_counted.resize(idx + 1, false);
        }
        self.player_counted[idx] = true;
    }

    /// Vanilla `canSpawn` per-player test: no counts entry yet always passes;
    /// with an entry the category count must be under its cap.
    fn player_under_cap(&self, idx: usize, cat_idx: usize, limit: i32) -> bool {
        !self.player_counted.get(idx).copied().unwrap_or(false)
            || self.player_mob_counts.get(idx).is_none_or(|c| c[cat_idx] < limit)
    }

    /// `addMob(pos, category)` (`LocalMobCapCalculator`).
    pub fn add_mob(&mut self, pos: ChunkPos, category: MobCategory, players: &[PlayerSnapshot]) {
        let mut counts = [0; MOB_CATEGORY_COUNT];
        counts[category.index()] = 1;
        self.add_mobs(pos, &counts, players);
    }

    /// Counts commute: distribute a resident chunk's census once, not once per mob.
    fn add_mobs(&mut self, pos: ChunkPos, counts: &[i32; MOB_CATEGORY_COUNT], players: &[PlayerSnapshot]) {
        if self.player_mob_counts.len() < players.len() {
            self.player_mob_counts.resize(players.len(), [0; MOB_CATEGORY_COUNT]);
        }
        match self.near_set(pos, players) {
            NearPlayers::Mask(mut mask) => {
                while mask != 0 {
                    let idx = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let target = &mut self.player_mob_counts[idx];
                    for (t, c) in target.iter_mut().zip(counts) {
                        *t += c;
                    }
                    self.mark_counted(idx);
                }
            }
            NearPlayers::Span(start, end) => {
                for i in start..end {
                    let idx = self.near_indices[i as usize];
                    let target = &mut self.player_mob_counts[idx];
                    for (t, c) in target.iter_mut().zip(counts) {
                        *t += c;
                    }
                    self.mark_counted(idx);
                }
            }
        }
    }

    /// `canSpawn(category, pos)` (`LocalMobCapCalculator`).
    pub fn can_spawn(
        &mut self,
        category: MobCategory,
        pos: ChunkPos,
        players: &[PlayerSnapshot],
    ) -> bool {
        let limit = category.max_instances_per_chunk();
        let cat_idx = category.index();
        match self.near_set(pos, players) {
            NearPlayers::Mask(mut mask) => {
                while mask != 0 {
                    let idx = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if self.player_under_cap(idx, cat_idx, limit) {
                        return true;
                    }
                }
            }
            NearPlayers::Span(start, end) => {
                for &idx in &self.near_indices[start as usize..end as usize] {
                    if self.player_under_cap(idx, cat_idx, limit) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Distribute a chunk's mob census using a flat `u64` bitset slice from
    /// [`SpawningProximityIndex`], avoiding per-chunk `O(players)` scans.
    fn add_mobs_words(
        &mut self,
        words: &[u64],
        counts: &[i32; MOB_CATEGORY_COUNT],
        num_players: usize,
    ) {
        if self.player_mob_counts.len() < num_players {
            self.player_mob_counts.resize(num_players, [0; MOB_CATEGORY_COUNT]);
        }
        for (wi, &w) in words.iter().enumerate() {
            let mut bits = w;
            let base = wi << 6;
            while bits != 0 {
                let idx = base + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let target = &mut self.player_mob_counts[idx];
                for (t, c) in target.iter_mut().zip(counts) {
                    *t += c;
                }
                self.mark_counted(idx);
            }
        }
    }

    /// Increment one spawned mob's category for a single player index.
    #[inline]
    fn add_mob_player(
        &mut self,
        idx: usize,
        category: MobCategory,
        num_players: usize,
    ) {
        if self.player_mob_counts.len() < num_players {
            self.player_mob_counts.resize(num_players, [0; MOB_CATEGORY_COUNT]);
        }
        self.player_mob_counts[idx][category.index()] += 1;
        self.mark_counted(idx);
    }

    /// Accumulate a per-player category-count slice produced by parallel census.
    fn add_player_counts(&mut self, counts: &[[i32; MOB_CATEGORY_COUNT]]) {
        if self.player_mob_counts.len() < counts.len() {
            self.player_mob_counts.resize(counts.len(), [0; MOB_CATEGORY_COUNT]);
        }
        for (idx, src) in counts.iter().enumerate() {
            if src.iter().all(|&count| count == 0) {
                continue;
            }
            for (dst, count) in self.player_mob_counts[idx].iter_mut().zip(src) {
                *dst += count;
            }
            self.mark_counted(idx);
        }
    }

    /// Increment one spawned mob's category for every player in `words`.
    fn add_mob_words(
        &mut self,
        words: &[u64],
        category: MobCategory,
        num_players: usize,
    ) {
        if self.player_mob_counts.len() < num_players {
            self.player_mob_counts.resize(num_players, [0; MOB_CATEGORY_COUNT]);
        }
        let cat_idx = category.index();
        for (wi, &w) in words.iter().enumerate() {
            let mut bits = w;
            let base = wi << 6;
            while bits != 0 {
                let idx = base + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.player_mob_counts[idx][cat_idx] += 1;
                self.mark_counted(idx);
            }
        }
    }

    /// Read-only `canSpawn(category, pos)` using a flat `u64` bitset slice from
    /// [`SpawningProximityIndex`].
    #[inline]
    fn can_spawn_readonly_words(&self, category: MobCategory, words: &[u64]) -> bool {
        let limit = category.max_instances_per_chunk();
        let cat_idx = category.index();
        for (wi, &w) in words.iter().enumerate() {
            let mut bits = w;
            let base = wi << 6;
            while bits != 0 {
                let idx = base + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if self.player_under_cap(idx, cat_idx, limit) {
                    return true;
                }
            }
        }
        false
    }

    /// Fast bitmask-accelerated read-only `canSpawn(category, pos)` when the caller
    /// already computed the exact `u128` bitmask of players within 128 blocks of `pos`.
    #[inline]
    pub fn can_spawn_readonly_masked(
        &self,
        category: MobCategory,
        near_mask: u128,
    ) -> bool {
        let words = [near_mask as u64, (near_mask >> 64) as u64];
        self.can_spawn_readonly_words(category, &words)
    }

    /// Read-only `canSpawn(category, pos)` for Tier 2 parallel candidate filtering.
    /// Uses cached chunk membership when present, otherwise checks `players` directly
    /// with zero heap allocation or mutation.
    pub fn can_spawn_readonly(
        &self,
        category: MobCategory,
        pos: ChunkPos,
        players: &[PlayerSnapshot],
    ) -> bool {
        let limit = category.max_instances_per_chunk();
        let cat_idx = category.index();
        if let Some(&near) = self.players_near_chunk.get(&(pos.x, pos.z)) {
            match near {
                NearPlayers::Mask(mut mask) => {
                    while mask != 0 {
                        let idx = mask.trailing_zeros() as usize;
                        mask &= mask - 1;
                        if self.player_under_cap(idx, cat_idx, limit) {
                            return true;
                        }
                    }
                }
                NearPlayers::Span(start, end) => {
                    for &idx in &self.near_indices[start as usize..end as usize] {
                        if self.player_under_cap(idx, cat_idx, limit) {
                            return true;
                        }
                    }
                }
            }
            return false;
        }
        let cx = (pos.x << 4) as f64 + 8.0;
        let cz = (pos.z << 4) as f64 + 8.0;
        for (idx, p) in players.iter().enumerate() {
            let dx = cx - p.pos.x;
            if dx.abs() >= 128.0 {
                continue;
            }
            let dz = cz - p.pos.z;
            if dz.abs() >= 128.0 {
                continue;
            }
            if dx * dx + dz * dz < SPAWN_CHUNK_RANGE_SQR
                && self.player_under_cap(idx, cat_idx, limit)
            {
                return true;
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Player snapshot + chunk-set helpers
// ---------------------------------------------------------------------------

/// The per-level player view the spawner needs: position, chunk, view
/// distance and (per-player mode) the per-category mob counts.
#[derive(Clone, Copy, Debug)]
pub struct PlayerSnapshot {
    pub eid: i32,
    pub pos: Vec3,
    pub chunk: ChunkPos,
    /// `ServerPlayer.requestedViewDistance` (`player.view.view_distance`).
    pub view_distance: i32,
    /// Paper per-player mob counts (`ServerPlayer.mobCounts`).
    pub mob_counts: [i32; MOB_CATEGORY_COUNT],
}

/// `ChunkMap.playerIsCloseEnoughForSpawning` (`ChunkMap`):
/// spectators never count; otherwise the euclidean distance from the chunk's
/// centre (`SectionPos.sectionToBlockCoord(c, 8)` = `c*16+8`) to the player
/// must be < 128 blocks.
#[inline]
fn player_close_enough_for_spawning(
    p: &PlayerSnapshot,
    pos: ChunkPos,
    range_sqr: f64,
) -> bool {
    let cx = (pos.x << 4) as f64 + 8.0;
    let cz = (pos.z << 4) as f64 + 8.0;
    let dx = cx - p.pos.x;
    let dz = cz - p.pos.z;
    dx * dx + dz * dz < range_sqr
}

/// `ChunkMap.anyPlayerCloseEnoughForSpawning(pos)`: a non-spectator player in the level within the
/// plain 128-block radius of the chunk's centre (`ChunkMap`).
pub fn any_player_close_enough_for_spawning(server: &beichen_state::ServerState, level: LevelId, pos: ChunkPos) -> bool {
    server.players().players.values().any(|p| {
        p.level == level && p.gamemode != beichen_player::GAMEMODE_SPECTATOR && {
            let cx = (pos.x << 4) as f64 + 8.0;
            let cz = (pos.z << 4) as f64 + 8.0;
            let dx = cx - p.pos.x;
            let dz = cz - p.pos.z;
            dx * dx + dz * dz < SPAWN_CHUNK_RANGE_SQR
        }
    })
}

/// The reduced spawn radius Paper uses when collecting spawn chunks:
/// `min(mob-spawn-range, player view distance, 8)` chunks, squared in blocks
/// (`ServerChunkCache`, `ChunkMap`).
/// With the vanilla knob (8) this is the vanilla `16384.0` (128²).
#[cfg(test)]
#[inline]
fn reduced_range_sqr(p: &PlayerSnapshot, mob_spawn_range: i32) -> f64 {
    let chunks = mob_spawn_range.min(p.view_distance).min(SPAWN_DISTANCE_CHUNK);
    let blocks = (chunks << 4) as f64;
    blocks * blocks
}

/// `ChunkPos.containing(pos)`.
#[inline]
fn chunk_of(pos: BlockPos) -> ChunkPos {
    ChunkPos::new(pos.x >> 4, pos.z >> 4)
}

/// `DistanceManager.getNaturalSpawnChunkCount` (`DistanceManager`): the chunks within
/// [`SPAWN_DISTANCE_CHUNK`] of any player's chunk, as `naturalSpawnChunkCounter` (a
/// `FixedPlayerDistanceChunkTracker(8)`, `DistanceManager`) holds them. The tracker follows player positions,
/// not loaded chunks, so a chunk counts whether or not it is resident. A spectator is tracked unless
/// `spectators_generate_chunks` is off (`ChunkMap.skipPlayer`, `ChunkMap`).
pub fn spawnable_chunk_count(server: &beichen_state::ServerState, level_id: LevelId) -> i32 {
    let spectators_generate =
        gamerules::get_bool(&server.core().gamerules, rules::SPECTATORS_GENERATE_CHUNKS);
    let mut player_chunks: Vec<ChunkPos> = server
        .players().players
        .values()
        .filter(|p| {
            p.level == level_id
                && (spectators_generate || p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
        })
        .map(|p| p.chunk_pos())
        .collect();
    player_chunks.sort_unstable_by_key(|c| (c.x, c.z));
    player_chunks.dedup();
    let mut memo = SPAWNABLE_CHUNK_MEMO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((rule, chunks, count)) = memo.get(&level_id) {
        if *rule == spectators_generate && *chunks == player_chunks {
            return *count;
        }
    }
    let count = player_box_union_count(&player_chunks);
    memo.insert(level_id, (spectators_generate, player_chunks, count));
    count
}

/// The number of chunks in the union of the [`SPAWN_DISTANCE_CHUNK`] boxes around `player_chunks` (sorted, distinct).
fn player_box_union_count(player_chunks: &[ChunkPos]) -> i32 {
    const R: i32 = SPAWN_DISTANCE_CHUNK;
    const SPAN: i32 = 2 * R;
    const BOX_AREA: i32 = (2 * R + 1) * (2 * R + 1);
    let n = player_chunks.len();
    if n == 0 {
        return 0;
    }
    if n == 1 {
        return BOX_AREA;
    }
    // Since `player_chunks` is sorted by `(x, z)`, any player whose box can
    // overlap another must have a neighbor with `|dx| <= 2*R && |dz| <= 2*R`.
    // Disjoint players contribute an exact `BOX_AREA` (289) without touching a HashSet.
    let mut isolated_count = 0i32;
    let mut overlapping: Vec<ChunkPos> = Vec::new();
    for i in 0..n {
        let c = player_chunks[i];
        let mut overlaps = false;
        let mut j = i;
        while j > 0 {
            j -= 1;
            let o = player_chunks[j];
            if c.x - o.x > SPAN {
                break;
            }
            if (c.z - o.z).abs() <= SPAN {
                overlaps = true;
                break;
            }
        }
        if !overlaps {
            let mut k = i + 1;
            while k < n {
                let o = player_chunks[k];
                if o.x - c.x > SPAN {
                    break;
                }
                if (o.z - c.z).abs() <= SPAN {
                    overlaps = true;
                    break;
                }
                k += 1;
            }
        }
        if overlaps {
            overlapping.push(c);
        } else {
            isolated_count += BOX_AREA;
        }
    }
    if overlapping.is_empty() {
        return isolated_count;
    }
    let mut covered: FxHashSet<ChunkPos> =
        FxHashSet::with_capacity_and_hasher(overlapping.len() * (BOX_AREA as usize), Default::default());
    for c in overlapping {
        for dx in -R..=R {
            for dz in -R..=R {
                covered.insert(ChunkPos::new(c.x + dx, c.z + dz));
            }
        }
    }
    isolated_count + covered.len() as i32
}

/// The last [`spawnable_chunk_count`] answer per level and the input it was computed from: the spectator rule and the
/// sorted, distinct tracked player chunks. The count is a pure function of that input, so the 289-chunk box union is
/// rebuilt only when a player changes chunk, joins, leaves, or changes gamemode, not on every natural-spawn pass and
/// global-cap read. Keyed by the full input, a stale entry can never answer for another state.
static SPAWNABLE_CHUNK_MEMO: LazyLock<Mutex<FxHashMap<LevelId, (bool, Vec<ChunkPos>, i32)>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

/// Dense-grid sentinel values for [`SpawningProximityIndex::grid`].
const GRID_UNVISITED: u32 = u32::MAX;
const GRID_UNLOADED: u32 = u32::MAX - 1;
/// Maximum bitplane words (`stride * grid_w * grid_h <= 131_072` -> `<= 1 MiB` total).
/// Covers ~5,800×5,800 blocks at `n <= 64` (`stride = 1`) and ~2,048×2,048 blocks at
/// `n = 512` (`stride = 8`). Beyond this span, falls back to reusable `chunk_ids`.
const PROXIMITY_BITPLANE_MAX_WORDS: usize = 131_072;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChunkNearLookup {
    /// Chunk is loaded and indexed at dense `chunk_id` in `mask_words`.
    Indexed(u32),
    /// Chunk lies strictly within an isolated player's 128-block radius (no other
    /// player can be within 128 blocks of this chunk).
    SinglePlayer(usize),
    /// Provably zero players within 128 blocks of this chunk.
    Empty,
    /// Chunk was not loaded (skipped during index build) and may have players
    /// within 128 blocks — caller falls back to an exact player scan.
    UnloadedMayHaveNear,
}

/// Exact integer interval `[cz_lo, cz_hi]` of chunks satisfying
/// `dx_sq + ((cz << 4) as f64 + 8.0 - pz)^2 < range_sqr`.
///
/// Tightens both endpoints with the exact IEEE-754 predicate so the inner `cz`
/// loop requires zero floating-point math or per-chunk branches.
#[inline]
fn exact_cz_interval(dx_sq: f64, pz: f64, range_sqr: f64) -> Option<(i32, i32)> {
    if dx_sq >= range_sqr {
        return None;
    }
    let span = (range_sqr - dx_sq).sqrt();
    let center = pz - 8.0;
    let mut lo = ((center - span) * (1.0 / 16.0)).floor() as i32;
    let mut hi = ((center + span) * (1.0 / 16.0)).ceil() as i32;
    while lo <= hi {
        let dz_b = ((lo << 4) as f64 + 8.0) - pz;
        if dx_sq + dz_b * dz_b < range_sqr {
            break;
        }
        lo += 1;
    }
    while hi >= lo {
        let dz_b = ((hi << 4) as f64 + 8.0) - pz;
        if dx_sq + dz_b * dz_b < range_sqr {
            break;
        }
        hi -= 1;
    }
    if lo <= hi { Some((lo, hi)) } else { None }
}

/// Reusable per-pass 128-block (`SPAWN_CHUNK_RANGE_SQR`) player proximity index
/// backed by flat `u64` bitset words (`stride = players.len().div_ceil(64)`).
///
/// Design highlights:
/// - **Grid-direct bitplane fill (common case)**: when `stride * grid_w * grid_h <= 1 MiB`,
///   fills contiguous word-major bitplanes (`bitplanes[wi * cells + cell] |= bit`) over
///   exact `[cz_lo..=cz_hi]` row slices (auto-vectorizable, zero per-chunk floats/branches/
///   hashing), then compacts touched loaded chunks in raster `(cx, cz)` order directly into
///   `mask_words` and `eligible_chunks` — already sorted by `(x, z)` with **zero sort**!
/// - **Single-pass eligibility decoupling**: `elig_bits` records reduced-radius eligibility
///   in the same player pass (`elig_row[elo..=ehi].fill(1)`), eliminating any second pass
///   for `mob_spawn_range < 8` or mixed `view_distance < 8`.
/// - **Wide-spread fallback**: when players span beyond [`PROXIMITY_BITPLANE_MAX_WORDS`],
///   uses the reusable `chunk_ids: FxHashMap<ChunkPos, u32>` with the same flat `mask_words`.
/// - **Zero per-tick heap allocations**: checked out via [`ProximityGuard`] from
///   [`PROXIMITY_SCRATCH`] and borrowed `&self` (`Sync`) read-only by Tier 2 workers.
#[derive(Default)]
struct SpawningProximityIndex {
    /// Word-major scratch bitplanes (`stride * grid_w * grid_h`) used during grid build.
    bitplanes: Vec<u64>,
    /// Per-cell eligibility scratch flags (`grid_w * grid_h`) used when `!all_eligible`.
    elig_bits: Vec<u8>,
    /// Dense bounding-box grid (`grid_w * grid_h`) mapping `(cx, cz) -> chunk_id`
    /// (`GRID_UNVISITED` / `GRID_UNLOADED` sentinels).
    grid: Vec<u32>,
    grid_min_x: i32,
    grid_min_z: i32,
    grid_w: usize,
    grid_h: usize,
    use_grid: bool,
    /// Fallback map when player spread exceeds [`PROXIMITY_BITPLANE_MAX_WORDS`].
    chunk_ids: FxHashMap<ChunkPos, u32>,
    /// Flat bitset storage: chunk `id` owns `mask_words[id * stride .. (id + 1) * stride]`.
    mask_words: Vec<u64>,
    /// Parallel array: `chunk_pos[id]` is the `ChunkPos` for `id`.
    chunk_pos: Vec<ChunkPos>,
    /// Parallel array: if chunk `id` has exactly one player within 128 blocks,
    /// that player's index; otherwise `u32::MAX`.
    chunk_single_player: Vec<u32>,
    /// Per-player exact minimum horizontal distance to any OTHER player in the
    /// level (`f64::INFINITY` when `num_players <= 1`), used for O(1) triangle-
    /// inequality nearest-player proofs without binary-search fallback.
    min_other_dist: Vec<f64>,
    /// Minimum and maximum Y across all non-spectator players in the level.
    min_player_y: f64,
    max_player_y: f64,
    /// Parallel array (HashMap fallback only): `eligible[id] != 0` iff eligible.
    eligible: Vec<u8>,
    /// Reusable sorted `(ChunkPos, chunk_id)` output buffer for eligible chunks.
    eligible_chunks: Vec<(ChunkPos, u32)>,
    /// Packed SoA player coordinates for cache-friendly nearest-player checks & exact fallback.
    xs: Vec<f64>,
    ys: Vec<f64>,
    zs: Vec<f64>,
    /// Players sorted by ascending `x`: `(x, y, z, player_idx)` for O(log N + k)
    /// nearest-player fallback queries instead of O(N) scans.
    sorted_x: Vec<(f64, f64, f64, usize)>,
    /// Scratch isolation flags (wide-spread mode): `isolated_flags[p_idx]` is true iff
    /// player `p_idx`'s 128-block chunk disk cannot overlap any other player's.
    isolated_flags: Vec<bool>,
    /// Isolated players sorted by ascending `x`: `(x, z, player_idx)` for O(log N)
    /// `lookup_chunk` without populating `chunk_ids`.
    isolated_sorted_x: Vec<(f64, f64, usize)>,
    /// True in wide-spread mode when at least one player overlaps another's 128-block disk.
    has_overlapping_players: bool,
    /// Number of `u64` words per chunk (`num_players.div_ceil(64)`).
    stride: usize,
    /// Number of players (`xs.len()`).
    num_players: usize,
    /// Valid-bit mask for the final word (`(1u64 << rem) - 1`, or `u64::MAX` when `rem == 0`).
    last_word_mask: u64,
    /// True iff every player has `min(mob_spawn_range, p.view_distance) >= 8`.
    all_eligible: bool,
}

static PROXIMITY_SCRATCH: LazyLock<Mutex<Option<SpawningProximityIndex>>> =
    LazyLock::new(|| Mutex::new(None));

/// RAII guard that checks out the reusable [`SpawningProximityIndex`] scratch
/// buffer for the duration of one spawn pass and returns it on drop (zero lock
/// held during build, census, or parallel candidate evaluation).
struct ProximityGuard(Option<SpawningProximityIndex>);

impl ProximityGuard {
    fn take() -> Self {
        let mut slot = PROXIMITY_SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
        Self(Some(slot.take().unwrap_or_default()))
    }
}

impl std::ops::Deref for ProximityGuard {
    type Target = SpawningProximityIndex;
    #[inline]
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("proximity guard active")
    }
}

impl std::ops::DerefMut for ProximityGuard {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("proximity guard active")
    }
}

impl Drop for ProximityGuard {
    fn drop(&mut self) {
        if let Some(idx) = self.0.take() {
            let mut slot = PROXIMITY_SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(idx);
        }
    }
}

impl SpawningProximityIndex {
    /// Populate the 128-block proximity bitsets and per-chunk eligibility in a
    /// single pass over `players`, indexing only loaded chunks in `loaded`.
    fn build<V>(
        &mut self,
        loaded: &beichen_world::chunk_map::ChunkMap<V>,
        players: &[PlayerSnapshot],
        mob_spawn_range: i32,
    ) {
        let n = players.len();
        self.num_players = n;
        self.stride = n.div_ceil(64);
        let rem = n & 63;
        self.last_word_mask = if n == 0 {
            0
        } else if rem == 0 {
            u64::MAX
        } else {
            (1u64 << rem) - 1
        };

        self.xs.clear();
        self.ys.clear();
        self.zs.clear();
        self.sorted_x.clear();
        self.isolated_sorted_x.clear();
        self.has_overlapping_players = false;
        self.chunk_pos.clear();
        self.chunk_single_player.clear();
        self.min_other_dist.clear();
        self.min_player_y = f64::INFINITY;
        self.max_player_y = f64::NEG_INFINITY;
        self.eligible.clear();
        self.mask_words.clear();
        self.eligible_chunks.clear();

        if n == 0 || loaded.is_empty() {
            self.use_grid = false;
            self.chunk_ids.clear();
            self.all_eligible = true;
            for (p_idx, p) in players.iter().enumerate() {
                self.xs.push(p.pos.x);
                self.ys.push(p.pos.y);
                self.zs.push(p.pos.z);
                self.sorted_x.push((p.pos.x, p.pos.y, p.pos.z, p_idx));
            }
            self.sorted_x.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            return;
        }

        self.xs.reserve(n);
        self.ys.reserve(n);
        self.zs.reserve(n);
        self.sorted_x.reserve(n);

        let mut min_cx = i32::MAX;
        let mut max_cx = i32::MIN;
        let mut min_cz = i32::MAX;
        let mut max_cz = i32::MIN;
        let mut min_py = f64::INFINITY;
        let mut max_py = f64::NEG_INFINITY;
        let mut all_full = mob_spawn_range >= SPAWN_DISTANCE_CHUNK;
        for (p_idx, p) in players.iter().enumerate() {
            self.xs.push(p.pos.x);
            self.ys.push(p.pos.y);
            self.zs.push(p.pos.z);
            min_py = min_py.min(p.pos.y);
            max_py = max_py.max(p.pos.y);
            self.sorted_x.push((p.pos.x, p.pos.y, p.pos.z, p_idx));
            let hx = (p.pos.x.floor() as i32) >> 4;
            let hz = (p.pos.z.floor() as i32) >> 4;
            min_cx = min_cx.min(hx);
            max_cx = max_cx.max(hx);
            min_cz = min_cz.min(hz);
            max_cz = max_cz.max(hz);
            if p.view_distance < SPAWN_DISTANCE_CHUNK {
                all_full = false;
            }
        }
        self.min_player_y = min_py;
        self.max_player_y = max_py;
        self.sorted_x.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        self.min_other_dist.resize(n, f64::INFINITY);
        if n > 1 {
            let sx = &self.sorted_x;
            for i in 0..n {
                let (xi, _, zi, pi) = sx[i];
                let mut best_sq = f64::INFINITY;
                let mut r = i + 1;
                while r < n {
                    let (xj, _, zj, _) = sx[r];
                    let dx = xj - xi;
                    let dx_sq = dx * dx;
                    if dx_sq >= best_sq {
                        break;
                    }
                    let dz = zj - zi;
                    let d_sq = dx_sq + dz * dz;
                    if d_sq < best_sq {
                        best_sq = d_sq;
                    }
                    r += 1;
                }
                let mut l = i;
                while l > 0 {
                    l -= 1;
                    let (xj, _, zj, _) = sx[l];
                    let dx = xi - xj;
                    let dx_sq = dx * dx;
                    if dx_sq >= best_sq {
                        break;
                    }
                    let dz = zi - zj;
                    let d_sq = dx_sq + dz * dz;
                    if d_sq < best_sq {
                        best_sq = d_sq;
                    }
                }
                self.min_other_dist[pi] = best_sq.sqrt();
            }
        }
        self.all_eligible = all_full;

        let stride = self.stride;
        let span_x = (max_cx as i64) - (min_cx as i64) + (2 * SPAWN_DISTANCE_CHUNK as i64 + 1);
        let span_z = (max_cz as i64) - (min_cz as i64) + (2 * SPAWN_DISTANCE_CHUNK as i64 + 1);
        let grid_cells = span_x
            .checked_mul(span_z)
            .and_then(|c| {
                let c_us = usize::try_from(c).ok()?;
                let total_words = c_us.checked_mul(stride)?;
                (c_us > 0 && total_words <= PROXIMITY_BITPLANE_MAX_WORDS).then_some(c_us)
            });

        if let Some(cells) = grid_cells {
            self.use_grid = true;
            self.grid_min_x = min_cx - SPAWN_DISTANCE_CHUNK;
            self.grid_min_z = min_cz - SPAWN_DISTANCE_CHUNK;
            self.grid_w = span_x as usize;
            self.grid_h = span_z as usize;

            let total_words = stride * cells;
            self.bitplanes.clear();
            self.bitplanes.resize(total_words, 0);
            if !all_full {
                self.elig_bits.clear();
                self.elig_bits.resize(cells, 0);
            }
            if self.grid.len() < cells {
                self.grid.resize(cells, GRID_UNVISITED);
            }

            let gx0 = self.grid_min_x;
            let gz0 = self.grid_min_z;
            let gw = self.grid_w;
            let gh = self.grid_h;

            // Phase 1: fill contiguous word-major bitplanes over exact `[cz_lo..=cz_hi]`
            // row slices (zero per-chunk float ops, branches, or hashing).
            for (p_idx, p) in players.iter().enumerate() {
                let plane_base = (p_idx >> 6) * cells;
                let bit = 1u64 << (p_idx & 63);
                let r_elig = mob_spawn_range.min(p.view_distance).min(SPAWN_DISTANCE_CHUNK);
                let full_elig = r_elig >= SPAWN_DISTANCE_CHUNK;
                let elig_range_sqr = if r_elig <= 0 {
                    0.0
                } else {
                    let b = (r_elig << 4) as f64;
                    b * b
                };
                let home_x = (p.pos.x.floor() as i32) >> 4;
                for dx in -SPAWN_DISTANCE_CHUNK..=SPAWN_DISTANCE_CHUNK {
                    let cx = home_x + dx;
                    let dx_b = ((cx << 4) as f64 + 8.0) - p.pos.x;
                    let dx_sq = dx_b * dx_b;
                    let Some((cz_lo, cz_hi)) = exact_cz_interval(dx_sq, p.pos.z, SPAWN_CHUNK_RANGE_SQR) else {
                        continue;
                    };
                    let row_off = (cx - gx0) as usize * gh;
                    let lo_off = (cz_lo - gz0) as usize;
                    let hi_off = (cz_hi - gz0) as usize;
                    let slice = &mut self.bitplanes[plane_base + row_off + lo_off..=plane_base + row_off + hi_off];
                    for cell in slice {
                        *cell |= bit;
                    }
                    if !all_full {
                        if full_elig {
                            self.elig_bits[row_off + lo_off..=row_off + hi_off].fill(1);
                        } else if let Some((elo, ehi)) = exact_cz_interval(dx_sq, p.pos.z, elig_range_sqr) {
                            let elo_off = (elo - gz0) as usize;
                            let ehi_off = (ehi - gz0) as usize;
                            self.elig_bits[row_off + elo_off..=row_off + ehi_off].fill(1);
                        }
                    }
                }
            }

            // Phase 2: raster-order compaction `(cx, cz)`. Emits `eligible_chunks`
            // ALREADY sorted by `(cp.x, cp.z)` (zero sort needed) and checks
            // `loaded.contains_key(&cp)` at most once per touched chunk.
            if stride == 1 {
                for rx in 0..gw {
                    let cx = gx0 + rx as i32;
                    let row_base = rx * gh;
                    for rz in 0..gh {
                        let cell_idx = row_base + rz;
                        let w0 = self.bitplanes[cell_idx];
                        if w0 == 0 {
                            self.grid[cell_idx] = GRID_UNVISITED;
                            continue;
                        }
                        let cp = ChunkPos::new(cx, gz0 + rz as i32);
                        if loaded.contains_key(&cp) {
                            let id = self.chunk_pos.len() as u32;
                            self.grid[cell_idx] = id;
                            self.chunk_pos.push(cp);
                            self.chunk_single_player.push(if w0.is_power_of_two() {
                                w0.trailing_zeros()
                            } else {
                                u32::MAX
                            });
                            self.mask_words.push(w0);
                            if all_full || self.elig_bits[cell_idx] != 0 {
                                self.eligible_chunks.push((cp, id));
                            }
                        } else {
                            self.grid[cell_idx] = GRID_UNLOADED;
                        }
                    }
                }
            } else {
                for rx in 0..gw {
                    let cx = gx0 + rx as i32;
                    let row_base = rx * gh;
                    for rz in 0..gh {
                        let cell_idx = row_base + rz;
                        let mut any = 0u64;
                        for wi in 0..stride {
                            any |= self.bitplanes[wi * cells + cell_idx];
                        }
                        if any == 0 {
                            self.grid[cell_idx] = GRID_UNVISITED;
                            continue;
                        }
                        let cp = ChunkPos::new(cx, gz0 + rz as i32);
                        if loaded.contains_key(&cp) {
                            let id = self.chunk_pos.len() as u32;
                            self.grid[cell_idx] = id;
                            self.chunk_pos.push(cp);
                            let mut single = u32::MAX;
                            let mut bits_total = 0u32;
                            for wi in 0..stride {
                                let w = self.bitplanes[wi * cells + cell_idx];
                                self.mask_words.push(w);
                                if w != 0 {
                                    let c = w.count_ones();
                                    bits_total += c;
                                    if bits_total == 1 {
                                        single = ((wi as u32) << 6) + w.trailing_zeros();
                                    }
                                }
                            }
                            self.chunk_single_player.push(if bits_total == 1 { single } else { u32::MAX });
                            if all_full || self.elig_bits[cell_idx] != 0 {
                                self.eligible_chunks.push((cp, id));
                            }
                        } else {
                            self.grid[cell_idx] = GRID_UNLOADED;
                        }
                    }
                }
            }
            return;
        }

        // Wide player spread (> PROXIMITY_BITPLANE_MAX_WORDS):
        // Identify isolated players whose 128-block chunk disks cannot overlap any other
        // player's (`|dx| < 256 && |dz| < 256`). Isolated players skip `chunk_ids`
        // lookups & inserts entirely, eliminating ~40k HashMap operations/tick at 100
        // scattered players while `lookup_chunk` resolves them via O(log N) binary search.
        self.use_grid = false;
        self.chunk_ids.clear();
        self.isolated_flags.clear();
        self.isolated_flags.resize(n, true);
        let sx = &self.sorted_x;
        for i in 0..n {
            let (xi, _, zi, pi) = sx[i];
            let mut j = i + 1;
            while j < n {
                let (xj, _, zj, pj) = sx[j];
                if xj - xi >= 256.0 {
                    break;
                }
                if (zj - zi).abs() < 256.0 {
                    self.isolated_flags[pi] = false;
                    self.isolated_flags[pj] = false;
                }
                j += 1;
            }
        }
        let mut has_overlap = false;
        for &(x, _, z, p_idx) in sx {
            if self.isolated_flags[p_idx] {
                self.isolated_sorted_x.push((x, z, p_idx));
            } else {
                has_overlap = true;
            }
        }
        self.has_overlapping_players = has_overlap;

        let est_chunks = (n * 204).min(loaded.len());
        self.chunk_pos.reserve(est_chunks);
        self.chunk_single_player.reserve(est_chunks);
        self.mask_words.reserve(est_chunks * stride);
        if !all_full {
            self.eligible.reserve(est_chunks);
        }

        // Visit players in ascending `x` order so isolated players' chunks are already
        // mostly sorted in `(cx, cz)`, speeding up `collect_eligible_sorted`.
        for idx_in_sorted in 0..n {
            let p_idx = self.sorted_x[idx_in_sorted].3;
            let p = &players[p_idx];
            let is_isolated = self.isolated_flags[p_idx];
            let word_off = p_idx >> 6;
            let bit = 1u64 << (p_idx & 63);
            let r_elig = mob_spawn_range.min(p.view_distance).min(SPAWN_DISTANCE_CHUNK);
            let full_elig = r_elig >= SPAWN_DISTANCE_CHUNK;
            let elig_range_sqr = if r_elig <= 0 {
                0.0
            } else {
                let b = (r_elig << 4) as f64;
                b * b
            };
            let home_x = (p.pos.x.floor() as i32) >> 4;
            for dx in -SPAWN_DISTANCE_CHUNK..=SPAWN_DISTANCE_CHUNK {
                let cx = home_x + dx;
                let dx_b = ((cx << 4) as f64 + 8.0) - p.pos.x;
                let dx_sq = dx_b * dx_b;
                let Some((cz_lo, cz_hi)) = exact_cz_interval(dx_sq, p.pos.z, SPAWN_CHUNK_RANGE_SQR) else {
                    continue;
                };
                let elig_interval = if all_full || full_elig {
                    Some((cz_lo, cz_hi))
                } else {
                    exact_cz_interval(dx_sq, p.pos.z, elig_range_sqr)
                };
                if is_isolated {
                    for cz in cz_lo..=cz_hi {
                        let cp = ChunkPos::new(cx, cz);
                        if loaded.contains_key(&cp) {
                            self.chunk_pos.push(cp);
                            self.chunk_single_player.push(p_idx as u32);
                            if !all_full {
                                let is_elig = match elig_interval {
                                    Some((elo, ehi)) => cz >= elo && cz <= ehi,
                                    None => false,
                                };
                                self.eligible.push(u8::from(is_elig));
                            }
                            let base = self.mask_words.len();
                            for _ in 0..stride {
                                self.mask_words.push(0);
                            }
                            self.mask_words[base + word_off] = bit;
                        }
                    }
                } else {
                    for cz in cz_lo..=cz_hi {
                        let is_elig = match elig_interval {
                            Some((elo, ehi)) => cz >= elo && cz <= ehi,
                            None => false,
                        };
                        let cp = ChunkPos::new(cx, cz);
                        if let Some(&id) = self.chunk_ids.get(&cp) {
                            let id_us = id as usize;
                            self.mask_words[id_us * stride + word_off] |= bit;
                            self.chunk_single_player[id_us] = u32::MAX;
                            if !all_full && is_elig && self.eligible[id_us] == 0 {
                                self.eligible[id_us] = 1;
                            }
                        } else if loaded.contains_key(&cp) {
                            let id = self.chunk_pos.len() as u32;
                            self.chunk_ids.insert(cp, id);
                            self.chunk_pos.push(cp);
                            self.chunk_single_player.push(p_idx as u32);
                            if !all_full {
                                self.eligible.push(u8::from(is_elig));
                            }
                            let base = self.mask_words.len();
                            for _ in 0..stride {
                                self.mask_words.push(0);
                            }
                            self.mask_words[base + word_off] = bit;
                        }
                    }
                }
            }
        }
    }

    /// Ensure `self.eligible_chunks` is populated and sorted by `(x, z)` so
    /// `Util.shuffle` draws the exact same permutation.
    ///
    /// In grid mode (`use_grid == true`), raster compaction already materialized
    /// `eligible_chunks` in exact `(x, z)` order, so this is a zero-cost no-op.
    fn collect_eligible_sorted(&mut self) {
        if self.use_grid {
            return;
        }
        self.eligible_chunks.clear();
        self.eligible_chunks.reserve(self.chunk_pos.len());
        if self.all_eligible {
            for (id, &cp) in self.chunk_pos.iter().enumerate() {
                self.eligible_chunks.push((cp, id as u32));
            }
        } else {
            for (id, (&cp, &elig)) in self.chunk_pos.iter().zip(self.eligible.iter()).enumerate() {
                if elig != 0 {
                    self.eligible_chunks.push((cp, id as u32));
                }
            }
        }
        self.eligible_chunks.sort_unstable_by_key(|&(c, _)| (c.x, c.z));
    }

    /// Flat `u64` bitset slice for indexed chunk `chunk_id`.
    #[inline]
    fn chunk_words(&self, chunk_id: u32) -> &[u64] {
        let start = chunk_id as usize * self.stride;
        &self.mask_words[start..start + self.stride]
    }

    /// Look up `cp`'s indexed bitset, distinguishing provably-empty chunks from
    /// unloaded chunks that may still have players within 128 blocks.
    #[inline]
    fn lookup_chunk(&self, cp: ChunkPos, is_loaded: impl FnOnce() -> bool) -> ChunkNearLookup {
        if self.use_grid {
            let rx = cp.x as i64 - self.grid_min_x as i64;
            let rz = cp.z as i64 - self.grid_min_z as i64;
            if rx < 0 || rx >= self.grid_w as i64 || rz < 0 || rz >= self.grid_h as i64 {
                return ChunkNearLookup::Empty;
            }
            let slot = self.grid[rx as usize * self.grid_h + rz as usize];
            if slot < GRID_UNLOADED {
                ChunkNearLookup::Indexed(slot)
            } else if slot == GRID_UNVISITED {
                ChunkNearLookup::Empty
            } else {
                ChunkNearLookup::UnloadedMayHaveNear
            }
        } else {
            if self.has_overlapping_players {
                if let Some(&id) = self.chunk_ids.get(&cp) {
                    return ChunkNearLookup::Indexed(id);
                }
            }
            if !self.isolated_sorted_x.is_empty() {
                let cx = (cp.x << 4) as f64 + 8.0;
                let cz = (cp.z << 4) as f64 + 8.0;
                let iso = &self.isolated_sorted_x;
                let start = iso.partition_point(|&(px, _, _)| px <= cx - 128.0);
                for &(px, pz, p_idx) in &iso[start..] {
                    let dx = cx - px;
                    if dx <= -128.0 {
                        break;
                    }
                    let dz = cz - pz;
                    if dz.abs() < 128.0 && dx * dx + dz * dz < SPAWN_CHUNK_RANGE_SQR {
                        return ChunkNearLookup::SinglePlayer(p_idx);
                    }
                }
            }
            if !self.has_overlapping_players || is_loaded() {
                ChunkNearLookup::Empty
            } else {
                ChunkNearLookup::UnloadedMayHaveNear
            }
        }
    }

    #[inline]
    fn for_each_near_id(&self, chunk_id: u32, mut f: impl FnMut(usize)) {
        for (wi, &w) in self.chunk_words(chunk_id).iter().enumerate() {
            let mut bits = w;
            let base = wi << 6;
            while bits != 0 {
                let idx = base + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                f(idx);
            }
        }
    }

    /// Exact nearest non-spectator player squared distance for natural spawn
    /// candidate `(x, y, z)` generated from indexed chunk `(cp, chunk_id)`.
    ///
    /// Accelerates queries via the chunk's exact 128-block player bitset:
    /// 1. **24-block early reject**: if any player in the bitset has `d <= 576.0`
    ///    (`MIN_SPAWN_DISTANCE_SQR`), `is_right_distance_to_player_and_spawn_point`
    ///    is guaranteed to reject the candidate (`<= 576.0`), so we return `Some(d)`
    ///    immediately. Full 64-player words (`w == u64::MAX`) scan contiguous SoA
    ///    slices for SIMD auto-vectorization and check early reject per 64-player block.
    /// 2. **Complete-set shortcut**: if all `num_players` bits are set in this
    ///    chunk's bitset, `best` is immediately exact with zero fallback.
    /// 3. **Dynamic triangle inequality (L1 fast-path + exact Euclidean)**: every
    ///    omitted player has horizontal distance `>= 128.0` from chunk center
    ///    `C = (cp.x*16+8, cp.z*16+8)`, hence 3D distance `>= 128.0 - ||Q_xz - C||_2`
    ///    from `Q = (x, y, z)`. Tests the conservative zero-`sqrt` L1 bound
    ///    `128.0 - (|dx_c| + |dz_c|) - 1e-6` first, then the exact Euclidean bound
    ///    `128.0 - sqrt(dx_c^2 + dz_c^2) - 1e-6`, provably exact for ANY pack walk.
    /// 4. **SoA exact fallback**: otherwise scans packed `xs`/`ys`/`zs` with
    ///    exact IEEE-754 arithmetic (`dx*dx + dy*dy + dz*dz`).
    #[inline]
    fn nearest_player_distance_sqr_for_spawn(
        &self,
        cp: ChunkPos,
        chunk_id: u32,
        x: f64,
        y: f64,
        z: f64,
    ) -> Option<f64> {
        let n = self.num_players;
        if n == 0 {
            return None;
        }
        // O(1) single-owner chunk fast path: compute distance to the sole near player
        // and prove optimality via the exact triangle inequality against `min_other_dist[idx]`
        // (eliminating all `partition_point` binary-search fallbacks on scattered UHC players,
        // even when `best > 128^2` such as high-altitude players).
        let single = self.chunk_single_player[chunk_id as usize];
        if single != u32::MAX {
            let idx = single as usize;
            let dx = self.xs[idx] - x;
            let dy = self.ys[idx] - y;
            let dz = self.zs[idx] - z;
            let d = dx * dx + dy * dy + dz * dz;
            if d <= MIN_SPAWN_DISTANCE_SQR || n == 1 {
                return Some(d);
            }
            let gap = self.min_other_dist[idx];
            let l1 = gap - (dx.abs() + dz.abs()) - 1e-6;
            if l1 > 0.0 && d < l1 * l1 {
                return Some(d);
            }
            let eucl = gap - (dx * dx + dz * dz).sqrt() - 1e-6;
            if eucl > 0.0 && d < eucl * eucl {
                return Some(d);
            }
            return self.nearest_player_distance_sqr_all_for_spawn_with_bound(x, y, z, d);
        }
        let mut best = f64::INFINITY;
        let checked_all = if self.stride == 1 {
            let w = self.mask_words[chunk_id as usize];
            let mut bits = w;
            while bits != 0 {
                let idx = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let dx = self.xs[idx] - x;
                let dy = self.ys[idx] - y;
                let dz = self.zs[idx] - z;
                let d = dx * dx + dy * dy + dz * dz;
                if d <= MIN_SPAWN_DISTANCE_SQR {
                    return Some(d);
                }
                if d < best {
                    best = d;
                }
            }
            w == self.last_word_mask
        } else {
            let words = self.chunk_words(chunk_id);
            let last_wi = words.len() - 1;
            let mut all = true;
            for (wi, &w) in words.iter().enumerate() {
                let expected = if wi == last_wi {
                    self.last_word_mask
                } else {
                    u64::MAX
                };
                if w != expected {
                    all = false;
                }
                if w == 0 {
                    continue;
                }
                let base = wi << 6;
                if w == u64::MAX {
                    // Full 64-player block: contiguous SoA scan (SIMD-friendly).
                    let xs = &self.xs[base..base + 64];
                    let ys = &self.ys[base..base + 64];
                    let zs = &self.zs[base..base + 64];
                    for i in 0..64 {
                        let dx = xs[i] - x;
                        let dy = ys[i] - y;
                        let dz = zs[i] - z;
                        let d = dx * dx + dy * dy + dz * dz;
                        if d < best {
                            best = d;
                        }
                    }
                    if best <= MIN_SPAWN_DISTANCE_SQR {
                        return Some(best);
                    }
                } else {
                    let mut bits = w;
                    while bits != 0 {
                        let idx = base + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let dx = self.xs[idx] - x;
                        let dy = self.ys[idx] - y;
                        let dz = self.zs[idx] - z;
                        let d = dx * dx + dy * dy + dz * dz;
                        if d <= MIN_SPAWN_DISTANCE_SQR {
                            return Some(d);
                        }
                        if d < best {
                            best = d;
                        }
                    }
                }
            }
            all
        };
        if checked_all {
            return Some(best);
        }
        let cx_b = (cp.x << 4) as f64 + 8.0;
        let cz_b = (cp.z << 4) as f64 + 8.0;
        let dx_c = x - cx_b;
        let dz_c = z - cz_b;
        let l1_margin = 128.0 - (dx_c.abs() + dz_c.abs()) - 1e-6;
        if l1_margin > 0.0 && best < l1_margin * l1_margin {
            return Some(best);
        }
        let cand_dist = (dx_c * dx_c + dz_c * dz_c).sqrt();
        let safe_margin = 128.0 - cand_dist - 1e-6;
        if safe_margin > 0.0 && best < safe_margin * safe_margin {
            return Some(best);
        }
        self.nearest_player_distance_sqr_all_for_spawn_with_bound(x, y, z, best)
    }

    /// O(log N + k) exact nearest-player scan using `sorted_x` pruned by `best`
    /// (with the same 24-block early reject and exact IEEE-754 distance formula).
    #[inline]
    fn nearest_player_distance_sqr_all_for_spawn_with_bound(
        &self,
        x: f64,
        y: f64,
        z: f64,
        mut best: f64,
    ) -> Option<f64> {
        let sx = &self.sorted_x;
        let n = sx.len();
        if n == 0 {
            return None;
        }
        let mid = sx.partition_point(|&(px, _, _, _)| px < x);
        // Expand right from `mid`, stopping as soon as `(px - x)^2 >= best`.
        let mut r = mid;
        while r < n {
            let (px, py, pz, _) = sx[r];
            let dx = px - x;
            let dx_sq = dx * dx;
            if dx_sq >= best {
                break;
            }
            let dy = py - y;
            let dz = pz - z;
            let d = dx_sq + dy * dy + dz * dz;
            if d <= MIN_SPAWN_DISTANCE_SQR {
                return Some(d);
            }
            if d < best {
                best = d;
            }
            r += 1;
        }
        // Expand left from `mid - 1`, stopping as soon as `(px - x)^2 >= best`.
        let mut l = mid;
        while l > 0 {
            l -= 1;
            let (px, py, pz, _) = sx[l];
            let dx = px - x;
            let dx_sq = dx * dx;
            if dx_sq >= best {
                break;
            }
            let dy = py - y;
            let dz = pz - z;
            let d = dx_sq + dy * dy + dz * dz;
            if d <= MIN_SPAWN_DISTANCE_SQR {
                return Some(d);
            }
            if d < best {
                best = d;
            }
        }
        Some(best)
    }
}

#[cfg(test)]
fn collect_spawning_chunks<V>(
    loaded: &beichen_world::chunk_map::ChunkMap<V>,
    players: &[PlayerSnapshot],
    mob_spawn_range: i32,
) -> Vec<ChunkPos> {
    let mut prox = SpawningProximityIndex::default();
    prox.build(loaded, players, mob_spawn_range);
    prox.collect_eligible_sorted();
    prox.eligible_chunks.iter().map(|&(cp, _)| cp).collect()
}

/// `Util.shuffle(list, random)` = `Collections.shuffle`:
/// `for (i = size; i > 1; i--) swap(i-1, random.nextInt(i))`.
fn shuffle<T>(list: &mut [T], random: &mut LegacyRandomSource) {
    let mut i = list.len();
    while i > 1 {
        let j = random.next_int_bound(i as i32) as usize;
        list.swap(i - 1, j);
        i -= 1;
    }
}

// ---------------------------------------------------------------------------
// SpawnState (`NaturalSpawner.SpawnState`)
// ---------------------------------------------------------------------------

/// `NaturalSpawner.SpawnState` (`NaturalSpawner`).
pub struct SpawnState {
    spawnable_chunk_count: i32,
    mob_category_counts: [i32; MOB_CATEGORY_COUNT],
    spawn_potential: PotentialCalculator,
    /// `null` in the per-player mode (`0027-Optional-per-player-mob-spawns`).
    local_mob_cap_calculator: Option<LocalMobCapCalculator>,
    last_checked_pos: Option<BlockPos>,
    last_checked_type: Option<u16>,
    last_charge: f64,
    /// Per-player mode only: the per-player counts built by `createState`
    /// (Paper `ServerPlayer.mobCounts`).
    player_mob_counts: FxHashMap<i32, [i32; MOB_CATEGORY_COUNT]>,
    /// Dense mirror of `player_mob_counts` indexed by `players` slice index (`0..players.len()`),
    /// eliminating per-chunk HashMap probes in the hot spawn loop (`EE9`).
    player_mob_counts_dense: Vec<[i32; MOB_CATEGORY_COUNT]>,
}

impl SpawnState {
    /// `NaturalSpawner.createState` (`NaturalSpawner`) — walks every
    /// non-persistent entity of the level and accumulates the category counts,
    /// the biome spawn-cost charges and (vanilla path) the local mob caps.
    /// Entities already marked removed are out of `level.getAllEntities()`
    /// (`EntityLookup`, `PersistentEntitySectionManager`),
    /// so the walk skips them here too.
    ///
    /// `per_player` selects the Paper per-player mode
    /// (`0027-Optional-per-player-mob-spawns.patch`): the local calculator is
    /// `null` and each counted entity instead increments the counts of the
    /// players `ChunkMap.getPlayersCloseForSpawning` resolves for its chunk —
    /// the euclidean 128-block radius around the chunk centre
    /// (`ChunkMap`), the same set the per-chunk cap reads.
    pub fn create(
        level: &Level,
        spawnable_chunk_count: i32,
        players: &[PlayerSnapshot],
        per_player: bool,
    ) -> SpawnState {
        Self::create_with_pool(level, spawnable_chunk_count, players, per_player, None)
    }

    /// Parallel-capable [`Self::create`]: when `pool` is `Some` and the level holds
    /// at least 256 entities, fans out the read-only entity census across `pool` in
    /// 256-entity slices and merges counts + potential charges in exact slice order.
    pub fn create_with_pool(
        level: &Level,
        spawnable_chunk_count: i32,
        players: &[PlayerSnapshot],
        per_player: bool,
        pool: Option<&beichen_world::fork_join::ForkJoinPool>,
    ) -> SpawnState {
        Self::create_with_pool_and_proximity(
            level,
            spawnable_chunk_count,
            players,
            per_player,
            pool,
            None,
        )
    }

    fn create_with_pool_and_proximity(
        level: &Level,
        spawnable_chunk_count: i32,
        players: &[PlayerSnapshot],
        per_player: bool,
        pool: Option<&beichen_world::fork_join::ForkJoinPool>,
        proximity: Option<&SpawningProximityIndex>,
    ) -> SpawnState {
        let mut spawn_potential = PotentialCalculator::default();
        let mut mob_counts = [0i32; MOB_CATEGORY_COUNT];
        let mut local = if per_player {
            None
        } else {
            Some(LocalMobCapCalculator::default())
        };
        let mut player_mob_counts_dense: Vec<[i32; MOB_CATEGORY_COUNT]> = if per_player {
            vec![[0; MOB_CATEGORY_COUNT]; players.len()]
        } else {
            Vec::new()
        };
        let mut chunk_counts: FxHashMap<ChunkPos, [i32; MOB_CATEGORY_COUNT]> = FxHashMap::default();
        let types = &*SPAWN_TYPE_DATA;
        let biome_seed = mc_worldgen::biome_manager::obfuscate_seed(level.world.level_dat.seed);

        let entries = level.entities.entries();
        if let Some(pool) = pool
            && entries.len() >= 256
        {
            if let Some(prox) = proximity {
                // Fast parallel census with direct per-player accumulation: each worker
                // resolves `prox.lookup_chunk(cp)` read-only into a tiny L1 `Vec<[i32; 7]>`
                // (`players.len() * 28 B`), eliminating all worker `FxHashMap` allocations
                // and serial `chunk_counts` HashMap merges.
                struct DirectCensusSlice {
                    mob_counts: [i32; MOB_CATEGORY_COUNT],
                    player_counts: Vec<[i32; MOB_CATEGORY_COUNT]>,
                    unloaded_fallback: Vec<(ChunkPos, u8)>,
                    charges: Vec<(BlockPos, f64)>,
                }
                let n_players = players.len();
                let num_slices = pool.num_threads().min(entries.len().div_ceil(256)).max(1);
                let slice_len = entries.len().div_ceil(num_slices);
                let slices: Vec<DirectCensusSlice> = pool.map_indexed(num_slices, |si| {
                    let start = si * slice_len;
                    let slice = &entries[start..(start + slice_len).min(entries.len())];
                    let mut local_mob_counts = [0i32; MOB_CATEGORY_COUNT];
                    let mut local_player_counts = vec![[0i32; MOB_CATEGORY_COUNT]; n_players];
                    let mut local_unloaded: Vec<(ChunkPos, u8)> = Vec::new();
                    let mut local_charges: Vec<(BlockPos, f64)> = Vec::new();
                    let cached = beichen_world::state::CachedWorld4x4::new(&level.world);
                    let mut zoom_memo = mc_worldgen::biome_manager::ZoomFiddleMemo::default();
                    for e in slice {
                        if e.removed {
                            continue;
                        }
                        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else {
                            continue;
                        };
                        if mobs::is_persistent(e, mob) {
                            continue;
                        }
                        let type_id = mob.type_id();
                        let (category, has_cost) = types[type_id as usize];
                        let Some(category) = category else {
                            continue;
                        };
                        if category == MobCategory::Misc {
                            continue;
                        }
                        let pos = BlockPos::new(
                            e.pos.x.floor() as i32,
                            e.pos.y.floor() as i32,
                            e.pos.z.floor() as i32,
                        );
                        let cp = chunk_of(pos);
                        if has_cost {
                            let cost_biomes = &*BIOME_HAS_SPAWN_COST;
                            let may_have_cost = if let Some(lc) = cached.chunk(cp) {
                                let lx = (pos.x & 15) as usize;
                                let ly = (pos.y & 15) as usize;
                                let lz = (pos.z & 15) as usize;
                                let inside = (2..=13).contains(&lx)
                                    && (2..=13).contains(&ly)
                                    && (2..=13).contains(&lz);
                                if inside {
                                    lc.chunk
                                        .section_index(pos.y)
                                        .and_then(|si| lc.chunk.sections[si].as_deref())
                                        .is_some_and(|sec| {
                                            sec.biomes.maybe_has(|b| {
                                                cost_biomes.get(b as usize).copied().unwrap_or(false)
                                            })
                                        })
                                } else {
                                    true
                                }
                            } else {
                                true
                            };
                            if may_have_cost {
                                let biome = full_resolution_biome_cached(
                                    level,
                                    &cached,
                                    &mut zoom_memo,
                                    pos,
                                    biome_seed,
                                );
                                if let Some(cost) = mob_spawns_for_biome(biome).mob_spawn_cost(type_id) {
                                    if cost.charge != 0.0 {
                                        local_charges.push((pos, cost.charge));
                                    }
                                }
                            }
                        }
                        let cat_idx = category.index();
                        local_mob_counts[cat_idx] += 1;
                        match prox.lookup_chunk(cp, || cached.chunk(cp).is_some()) {
                            ChunkNearLookup::Indexed(chunk_id) => {
                                prox.for_each_near_id(chunk_id, |p_idx| {
                                    local_player_counts[p_idx][cat_idx] += 1;
                                });
                            }
                            ChunkNearLookup::SinglePlayer(p_idx) => {
                                local_player_counts[p_idx][cat_idx] += 1;
                            }
                            ChunkNearLookup::Empty => {}
                            ChunkNearLookup::UnloadedMayHaveNear => {
                                local_unloaded.push((cp, cat_idx as u8));
                            }
                        }
                    }
                    DirectCensusSlice {
                        mob_counts: local_mob_counts,
                        player_counts: local_player_counts,
                        unloaded_fallback: local_unloaded,
                        charges: local_charges,
                    }
                });
                for slice in slices {
                    for (dst, src) in mob_counts.iter_mut().zip(slice.mob_counts) {
                        *dst += src;
                    }
                    for (pos, charge) in slice.charges {
                        spawn_potential.add_charge(pos, charge);
                    }
                    if let Some(local) = local.as_mut() {
                        local.add_player_counts(&slice.player_counts);
                    }
                    if per_player {
                        for (dst, src) in player_mob_counts_dense.iter_mut().zip(slice.player_counts.iter()) {
                            for (d, s) in dst.iter_mut().zip(src.iter()) {
                                *d += *s;
                            }
                        }
                    }
                    for (cp, cat_idx) in slice.unloaded_fallback {
                        chunk_counts.entry(cp).or_insert([0; MOB_CATEGORY_COUNT])[cat_idx as usize] += 1;
                    }
                }
            } else {
                struct CensusSlice {
                    mob_counts: [i32; MOB_CATEGORY_COUNT],
                    chunk_counts: FxHashMap<ChunkPos, [i32; MOB_CATEGORY_COUNT]>,
                    charges: Vec<(BlockPos, f64)>,
                }
                let num_slices = pool.num_threads().min(entries.len().div_ceil(256)).max(1);
                let slice_len = entries.len().div_ceil(num_slices);
                let slices: Vec<CensusSlice> = pool.map_indexed(num_slices, |si| {
                    let start = si * slice_len;
                    let slice = &entries[start..(start + slice_len).min(entries.len())];
                    let mut local_mob_counts = [0i32; MOB_CATEGORY_COUNT];
                    let mut local_chunk_counts: FxHashMap<ChunkPos, [i32; MOB_CATEGORY_COUNT]> =
                        FxHashMap::default();
                    let mut local_charges: Vec<(BlockPos, f64)> = Vec::new();
                    let cached = beichen_world::state::CachedWorld4x4::new(&level.world);
                    let mut zoom_memo = mc_worldgen::biome_manager::ZoomFiddleMemo::default();
                    for e in slice {
                        if e.removed {
                            continue;
                        }
                        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else {
                            continue;
                        };
                        if mobs::is_persistent(e, mob) {
                            continue;
                        }
                        let type_id = mob.type_id();
                        let (category, has_cost) = types[type_id as usize];
                        let Some(category) = category else {
                            continue;
                        };
                        if category == MobCategory::Misc {
                            continue;
                        }
                        let pos = BlockPos::new(
                            e.pos.x.floor() as i32,
                            e.pos.y.floor() as i32,
                            e.pos.z.floor() as i32,
                        );
                        let cp = chunk_of(pos);
                        if has_cost {
                            let cost_biomes = &*BIOME_HAS_SPAWN_COST;
                            let may_have_cost = if let Some(lc) = cached.chunk(cp) {
                                let lx = (pos.x & 15) as usize;
                                let ly = (pos.y & 15) as usize;
                                let lz = (pos.z & 15) as usize;
                                let inside = (2..=13).contains(&lx)
                                    && (2..=13).contains(&ly)
                                    && (2..=13).contains(&lz);
                                if inside {
                                    lc.chunk
                                        .section_index(pos.y)
                                        .and_then(|si| lc.chunk.sections[si].as_deref())
                                        .is_some_and(|sec| {
                                            sec.biomes.maybe_has(|b| {
                                                cost_biomes.get(b as usize).copied().unwrap_or(false)
                                            })
                                        })
                                } else {
                                    true
                                }
                            } else {
                                true
                            };
                            if may_have_cost {
                                let biome = full_resolution_biome_cached(
                                    level,
                                    &cached,
                                    &mut zoom_memo,
                                    pos,
                                    biome_seed,
                                );
                                if let Some(cost) = mob_spawns_for_biome(biome).mob_spawn_cost(type_id) {
                                    if cost.charge != 0.0 {
                                        local_charges.push((pos, cost.charge));
                                    }
                                }
                            }
                        }
                        local_chunk_counts
                            .entry(cp)
                            .or_insert([0; MOB_CATEGORY_COUNT])[category.index()] += 1;
                        local_mob_counts[category.index()] += 1;
                    }
                    CensusSlice {
                        mob_counts: local_mob_counts,
                        chunk_counts: local_chunk_counts,
                        charges: local_charges,
                    }
                });
                for slice in slices {
                    for (dst, src) in mob_counts.iter_mut().zip(slice.mob_counts) {
                        *dst += src;
                    }
                    for (pos, charge) in slice.charges {
                        spawn_potential.add_charge(pos, charge);
                    }
                    for (cp, counts) in slice.chunk_counts {
                        let entry = chunk_counts.entry(cp).or_insert([0; MOB_CATEGORY_COUNT]);
                        for (dst, src) in entry.iter_mut().zip(counts) {
                            *dst += src;
                        }
                    }
                }
            }
        } else {
            for e in entries {
                // `level.getAllEntities()` is the *visible* entity lookup
                // (`ServerLevel.getAllEntities` → `LevelEntityGetterAdapter.getAll`
                // → `EntityLookup.getAllEntities`), and `Entity.setRemoved` drops an
                // entity from it at marking time (`PersistentEntitySectionManager
                // .EntityCallbacks.onRemove` → `stopTracking` → `visibleEntityStorage
                // .remove`, `PersistentEntitySectionManager`).
                // A game hook that discards a mob in `GAME_HOOK` must therefore not
                // leave it in next tick's census: the store row is swept only by the
                // later `ENTITIES` phase, while `NATURAL_SPAWN` runs before it
                // (`ServerChunkCache.tickChunks` runs inside `chunkSource.tick`,
                // `ServerLevel`, ahead of the entity loop).
                if e.removed {
                    continue;
                }
                // Every non-`Mob` `EntData` variant (items, orbs, arrows, …) is
                // `MobCategory.MISC` in vanilla, so the loop only looks at mobs.
                let beichen_player::entity::store::EntData::Mob(mob) = &e.data else {
                    continue;
                };
                // `entity instanceof Mob mob && (mob.isPersistenceRequired() ||
                // mob.requiresCustomPersistence())` (`NaturalSpawner`): the
                // predicate the despawn check shares (`mobs::is_persistent`).
                if mobs::is_persistent(e, mob) {
                    continue;
                }
                let type_id = mob.type_id();
                let (category, has_cost) = types[type_id as usize];
                let Some(category) = category else {
                    continue;
                };
                if category == MobCategory::Misc {
                    continue;
                }
                let pos = BlockPos::new(
                    e.pos.x.floor() as i32,
                    e.pos.y.floor() as i32,
                    e.pos.z.floor() as i32,
                );
                let cp = chunk_of(pos);
                // Most types have no cost in ANY biome. Resolving a zoomed biome
                // (or sampling unloaded terrain) cannot change that answer.
                if has_cost {
                    let biome = full_resolution_biome_with_seed(level, pos, biome_seed);
                    if let Some(cost) = mob_spawns_for_biome(biome).mob_spawn_cost(type_id) {
                        spawn_potential.add_charge(pos, cost.charge);
                    }
                }
                chunk_counts.entry(cp).or_insert([0; MOB_CATEGORY_COUNT])[category.index()] += 1;
                mob_counts[category.index()] += 1;
            }
        }
        // Vanilla's entity census is still performed once each tick. Only
        // the repeated chunk/player membership work is aggregated; potential
        // charges above keep entity iteration order (floating-point sums).
        for (cp, counts) in chunk_counts {
            if let Some(prox) = proximity {
                match prox.lookup_chunk(cp, || level.world.chunks.contains_key(&cp)) {
                    ChunkNearLookup::Indexed(chunk_id) => {
                        let words = prox.chunk_words(chunk_id);
                        if let Some(local) = local.as_mut() {
                            local.add_mobs_words(words, &counts, players.len());
                        }
                        if per_player {
                            prox.for_each_near_id(chunk_id, |p_idx| {
                                let target = &mut player_mob_counts_dense[p_idx];
                                for (target, count) in target.iter_mut().zip(counts) {
                                    *target += count;
                                }
                            });
                        }
                        continue;
                    }
                    ChunkNearLookup::SinglePlayer(p_idx) => {
                        if let Some(local) = local.as_mut() {
                            if local.player_mob_counts.len() < players.len() {
                                local.player_mob_counts.resize(players.len(), [0; MOB_CATEGORY_COUNT]);
                            }
                            let target = &mut local.player_mob_counts[p_idx];
                            for (t, c) in target.iter_mut().zip(counts) {
                                *t += c;
                            }
                        }
                        if per_player {
                            let target = &mut player_mob_counts_dense[p_idx];
                            for (target, count) in target.iter_mut().zip(counts) {
                                *target += count;
                            }
                        }
                        continue;
                    }
                    ChunkNearLookup::Empty => continue,
                    ChunkNearLookup::UnloadedMayHaveNear => {
                        // Rare entity in an unloaded chunk within 128 blocks of a player:
                        // fall through to the exact player scan below.
                    }
                }
            }
            if let Some(local) = local.as_mut() {
                local.add_mobs(cp, &counts, players);
            }
            if per_player {
                // `ChunkMap.updatePlayerMobTypeMap` counts a mob for the
                // players the chunk map resolves for its chunk — the same
                // `getPlayersCloseForSpawning` set the per-player cap reads
                // (`Optional-per-player-mob-spawns.patch`: the `NearbyPlayers`
                // lookup is the chunk's player set, never a view-distance
                // box), and that set is the euclidean 128-block radius around
                // the chunk centre (`ChunkMap.playerIsCloseEnoughForSpawning`,
                // `ChunkMap`). A Chebyshev view-distance box
                // counts players at the corners that vanilla does not.
                let cx = (cp.x << 4) as f64 + 8.0;
                let cz = (cp.z << 4) as f64 + 8.0;
                for (p_idx, p) in players.iter().enumerate() {
                    let dx = cx - p.pos.x;
                    if dx.abs() >= 128.0 {
                        continue;
                    }
                    let dz = cz - p.pos.z;
                    if dz.abs() >= 128.0 {
                        continue;
                    }
                    if dx * dx + dz * dz < SPAWN_CHUNK_RANGE_SQR {
                        let target = &mut player_mob_counts_dense[p_idx];
                        for (target, count) in target.iter_mut().zip(counts) {
                            *target += count;
                        }
                    }
                }
            }
        }
        let player_mob_counts: FxHashMap<i32, [i32; MOB_CATEGORY_COUNT]> = if per_player {
            players
                .iter()
                .enumerate()
                .map(|(i, p)| (p.eid, player_mob_counts_dense[i]))
                .collect()
        } else {
            FxHashMap::default()
        };

        SpawnState {
            spawnable_chunk_count,
            mob_category_counts: mob_counts,
            spawn_potential,
            local_mob_cap_calculator: local,
            last_checked_pos: None,
            last_checked_type: None,
            last_charge: 0.0,
            player_mob_counts,
            player_mob_counts_dense,
        }
    }

    /// `SpawnState.getSpawnableChunkCount`.
    pub fn spawnable_chunk_count(&self) -> i32 {
        self.spawnable_chunk_count
    }

    /// `SpawnState.getMobCategoryCounts`.
    pub fn mob_category_counts(&self) -> &[i32; MOB_CATEGORY_COUNT] {
        &self.mob_category_counts
    }

    /// Paper's per-player counters (`ServerPlayer.mobCounts`); empty in the
    /// vanilla `LocalMobCapCalculator` path.
    pub fn player_mob_counts(&self) -> &FxHashMap<i32, [i32; MOB_CATEGORY_COUNT]> {
        &self.player_mob_counts
    }

    /// Read-only `SpawnState.canSpawn` for Tier 2 parallel candidate filtering.
    fn can_spawn_readonly_cached(
        &self,
        type_id: u16,
        test_pos: BlockPos,
        level: &Level,
        cached: &beichen_world::state::CachedWorld4x4<'_>,
        zoom_memo: &mut mc_worldgen::biome_manager::ZoomFiddleMemo,
        biome_seed: i64,
    ) -> bool {
        if !SPAWN_TYPE_DATA[type_id as usize].1 {
            return true;
        }
        let biome = full_resolution_biome_cached(level, cached, zoom_memo, test_pos, biome_seed);
        match mob_spawns_for_biome(biome).mob_spawn_cost(type_id) {
            None => true,
            Some(cost) => {
                self.spawn_potential.potential_energy_change(test_pos, cost.charge)
                    <= cost.energy_budget
            }
        }
    }

    /// Read-only local/per-player capacity check using the indexed chunk's
    /// 128-block bitset from [`SpawningProximityIndex`].
    #[inline]
    fn chunk_cap_readonly_near(
        &self,
        category: MobCategory,
        chunk_id: u32,
        proximity: &SpawningProximityIndex,
        knobs: &SpawnKnobs,
    ) -> (bool, i32) {
        let single = proximity.chunk_single_player[chunk_id as usize];
        if single != u32::MAX {
            let idx = single as usize;
            let cat = category.index();
            if knobs.per_player_mob_spawns {
                let limit = knobs.spawn_limits[cat];
                let count = self
                    .player_mob_counts_dense
                    .get(idx)
                    .map(|c| c[cat])
                    .unwrap_or(0);
                let diff = limit - count;
                return (diff > 0, diff);
            } else {
                let limit = category.max_instances_per_chunk();
                let can = self
                    .local_mob_cap_calculator
                    .as_ref()
                    .map(|l| l.player_under_cap(idx, cat, limit))
                    .unwrap_or(true);
                return (can, i32::MAX);
            }
        }
        let words = proximity.chunk_words(chunk_id);
        if knobs.per_player_mob_spawns {
            let limit = knobs.spawn_limits[category.index()];
            let cat = category.index();
            let mut min_diff = i32::MAX;
            for (wi, &w) in words.iter().enumerate() {
                let mut bits = w;
                let base = wi << 6;
                while bits != 0 {
                    let idx = base + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let count = self
                        .player_mob_counts_dense
                        .get(idx)
                        .map(|c| c[cat])
                        .unwrap_or(0);
                    min_diff = min_diff.min(limit - count);
                }
            }
            let max = if min_diff == i32::MAX { 0 } else { min_diff };
            (max > 0, max)
        } else {
            let can = self
                .local_mob_cap_calculator
                .as_ref()
                .map(|l| l.can_spawn_readonly_words(category, words))
                .unwrap_or(true);
            (can, i32::MAX)
        }
    }

    #[cfg(test)]
    fn chunk_cap_readonly(
        &self,
        category: MobCategory,
        cp: ChunkPos,
        knobs: &SpawnKnobs,
        players: &[PlayerSnapshot],
    ) -> (bool, i32) {
        if knobs.per_player_mob_spawns {
            let limit = knobs.spawn_limits[category.index()];
            let cat = category.index();
            let mut min_diff = i32::MAX;
            for (idx, p) in players.iter().enumerate() {
                if player_close_enough_for_spawning(p, cp, SPAWN_CHUNK_RANGE_SQR) {
                    let count = self
                        .player_mob_counts_dense
                        .get(idx)
                        .map(|c| c[cat])
                        .unwrap_or(0);
                    min_diff = min_diff.min(limit - count);
                }
            }
            let max = if min_diff == i32::MAX { 0 } else { min_diff };
            (max > 0, max)
        } else {
            let can = self
                .local_mob_cap_calculator
                .as_ref()
                .map(|l| l.can_spawn_readonly(category, cp, players))
                .unwrap_or(true);
            (can, i32::MAX)
        }
    }

    /// The `extraTest` predicate (`SpawnState.canSpawn`,
    /// `NaturalSpawner`).
    fn can_spawn(&mut self, type_id: u16, test_pos: BlockPos, level: &Level) -> bool {
        self.last_checked_pos = Some(test_pos);
        self.last_checked_type = Some(type_id);
        match spawn_cost_at(level, type_id, test_pos) {
            None => {
                self.last_charge = 0.0;
                true
            }
            Some(cost) => {
                self.last_charge = cost.charge;
                let change = self.spawn_potential.potential_energy_change(test_pos, cost.charge);
                change <= cost.energy_budget
            }
        }
    }

    /// The `spawnCallback` (`SpawnState.afterSpawn`,
    /// `NaturalSpawner`).
    pub fn after_spawn(
        &mut self,
        type_id: u16,
        pos: BlockPos,
        level: &Level,
        players: &[PlayerSnapshot],
    ) {
        self.after_spawn_with_proximity(type_id, pos, level, players, None);
    }

    fn after_spawn_with_proximity(
        &mut self,
        type_id: u16,
        pos: BlockPos,
        level: &Level,
        players: &[PlayerSnapshot],
        proximity: Option<&SpawningProximityIndex>,
    ) {
        let charge = if Some(pos) == self.last_checked_pos && Some(type_id) == self.last_checked_type {
            self.last_charge
        } else {
            spawn_cost_at(level, type_id, pos)
                .map(|c| c.charge)
                .unwrap_or(0.0)
        };
        self.spawn_potential.add_charge(pos, charge);
        let Some(category) = category_of_type(type_id) else {
            return;
        };
        self.mob_category_counts[category.index()] += 1;
        let cp = chunk_of(pos);
        let mut handled = false;
        if let Some(prox) = proximity {
            match prox.lookup_chunk(cp, || level.world.chunks.contains_key(&cp)) {
                ChunkNearLookup::Indexed(chunk_id) => {
                    let words = prox.chunk_words(chunk_id);
                    if let Some(local) = self.local_mob_cap_calculator.as_mut() {
                        local.add_mob_words(words, category, players.len());
                    } else {
                        let cat = category.index();
                        prox.for_each_near_id(chunk_id, |idx| {
                            if let Some(counts) = self.player_mob_counts_dense.get_mut(idx) {
                                counts[cat] += 1;
                            }
                            if let Some(counts) = self.player_mob_counts.get_mut(&players[idx].eid) {
                                counts[cat] += 1;
                            }
                        });
                    }
                    handled = true;
                }
                ChunkNearLookup::SinglePlayer(idx) => {
                    if let Some(local) = self.local_mob_cap_calculator.as_mut() {
                        local.add_mob_player(idx, category, players.len());
                    } else {
                        let cat = category.index();
                        if let Some(counts) = self.player_mob_counts_dense.get_mut(idx) {
                            counts[cat] += 1;
                        }
                        if let Some(counts) = self.player_mob_counts.get_mut(&players[idx].eid) {
                            counts[cat] += 1;
                        }
                    }
                    handled = true;
                }
                ChunkNearLookup::Empty => {
                    handled = true;
                }
                ChunkNearLookup::UnloadedMayHaveNear => {}
            }
        }
        if !handled {
            if let Some(local) = self.local_mob_cap_calculator.as_mut() {
                local.add_mob(cp, category, players);
            } else {
                // Paper per-player mode: `trackEntity.accept(entity)` →
                // `ChunkMap.updatePlayerMobTypeMap` — a spawn counts toward every
                // nearby player's `mobCounts` at once, so the later chunks of the
                // same pass see the reduced capacity (`limit - mobCounts`). Left
                // out, a pass kept reading the census from the tick's start and
                // could add up to `maxSpawns` in every chunk of the spawn set.
                for (idx, p) in players.iter().enumerate() {
                    if player_close_enough_for_spawning(p, cp, SPAWN_CHUNK_RANGE_SQR) {
                        if let Some(counts) = self.player_mob_counts_dense.get_mut(idx) {
                            counts[category.index()] += 1;
                        }
                        if let Some(counts) = self.player_mob_counts.get_mut(&p.eid) {
                            counts[category.index()] += 1;
                        }
                    }
                }
            }
        }
        note_spawn(category);
    }

    /// `SpawnState.canSpawnForCategoryGlobal(category, limit)`
    /// (`NaturalSpawner`, CraftBukkit `limit` parameter).
    fn can_spawn_for_category_global(&self, category: MobCategory, limit: i32) -> bool {
        let max_mob_count = global_mob_cap(limit, self.spawnable_chunk_count);
        self.mob_category_counts[category.index()] < max_mob_count
    }
}

/// Immutable registry facts, not world state. The cost bit is derived from
/// the same biome tables used by the spawn-cost lookup, never a type allowlist.
static SPAWN_TYPE_DATA: LazyLock<Box<[(Option<MobCategory>, bool)]>> = LazyLock::new(|| {
    (0..EntityType::count())
        .map(|id| {
            let type_id = id as u16;
            let category = MobCategory::from_name(EntityType(type_id).record().category);
            let has_cost = mc_worldgen::mob_spawns::biome_mob_spawns()
                .iter()
                .any(|settings| settings.mob_spawn_cost(type_id).is_some());
            (category, has_cost)
        })
        .collect()
});

/// Data-driven per-category flag: true iff ANY biome-table naturally-spawnable
/// entity type in that category has `can_spawn_far_from_player == true`.
///
/// Only `Creature` animals have `can_spawn_far_from_player == true` in biome
/// tables (`pillager` only appears in `pillager_outpost` structure overrides),
/// so on worlds without structure starts — and on every chunk without structure
/// references — `Monster` and every ambient/water category can reject out-of-range
/// positions before any block read, biome zoom, or pack walk.
static BIOME_CAT_HAS_FAR_SPAWNER: LazyLock<[bool; MOB_CATEGORY_COUNT]> = LazyLock::new(|| {
    let mut flags = [false; MOB_CATEGORY_COUNT];
    for settings in mc_worldgen::mob_spawns::biome_mob_spawns() {
        for cat in MobCategory::SPAWNING_CATEGORIES {
            if flags[cat.index()] {
                continue;
            }
            if settings.mobs(cat).iter().any(|sd| {
                if !EntityType(sd.type_id).record().can_spawn_far_from_player {
                    return false;
                }
                // Cross-category biome entries (e.g. `minecraft:ocelot`, whose
                // `EntityType` category is `Creature`, listed in `jungle`'s
                // `Monster` table) are validated against `mobsAt(actual_cat)`
                // by `is_valid_spawn_position_for_type`; unless `actual_cat`'s
                // table also contains `sd`, the entry can never pass validation
                // without a structure override.
                match category_of_type(sd.type_id) {
                    Some(actual_cat) if actual_cat == cat => true,
                    Some(actual_cat) => settings.mobs(actual_cat).iter().any(|e| e == sd),
                    None => false,
                }
            }) {
                flags[cat.index()] = true;
            }
        }
    }
    flags
});

static BIOME_HAS_SPAWN_COST: LazyLock<Box<[bool]>> = LazyLock::new(|| {
    mc_worldgen::mob_spawns::biome_mob_spawns()
        .iter()
        .map(|s| {
            SPAWN_TYPE_DATA
                .iter()
                .enumerate()
                .any(|(id, &(_, has_cost))| has_cost && s.mob_spawn_cost(id as u16).is_some())
        })
        .collect::<Vec<_>>()
        .into_boxed_slice()
});

fn spawn_cost_at(level: &Level, type_id: u16, pos: BlockPos) -> Option<mc_worldgen::mob_spawns::MobSpawnCost> {
    if !SPAWN_TYPE_DATA[type_id as usize].1 {
        return None;
    }
    mob_spawns_for_biome(full_resolution_biome_at(level, pos)).mob_spawn_cost(type_id)
}

/// `entity.getType().getCategory()`.
#[inline]
pub fn category_of_type(type_id: u16) -> Option<MobCategory> {
    SPAWN_TYPE_DATA[type_id as usize].0
}

// ---------------------------------------------------------------------------
// Category filtering (`getFilteredSpawningCategories`)
// ---------------------------------------------------------------------------

/// Whether a category with cadence `ticks` gets a spawn attempt this tick.
///
/// Paper's gate is `ticksPerSpawnCategory.getLong(ANIMAL) != 0L && gameTime %
/// ticksPerSpawnCategory.getLong(ANIMAL) == 0L` (`ServerChunkCache`) and
/// CraftBukkit substitutes the category default for every negative value at load
/// (`CraftServer`), so a negative never reaches the modulo. `> 0` keeps it that
/// way for any path that bypasses the loader: `rem_euclid(-1) == 0` on every tick would turn
/// `-1` (the CraftBukkit "use the default" sentinel) into 400x the intended animal spawns.
#[inline]
fn spawn_cadence_due(ticks: i64, game_time: i64) -> bool {
    ticks > 0 && game_time.rem_euclid(ticks) == 0
}

/// `NaturalSpawner.getFilteredSpawningCategories` with the CraftBukkit
/// per-world limits/ticks-per gate (`NaturalSpawner`).
/// 26.2 drops the `spawnFriendlies` parameter (`NaturalSpawner`):
/// the `(spawnFriendlies || !isFriendly())` clause is gone — the vanilla call
/// passed `true` (`ServerChunkCache` 26.1.2), so vanilla behaviour is
/// unchanged; the per-world Paper toggle has no vanilla source anymore.
pub fn get_filtered_spawning_categories(
    state: &SpawnState,
    spawn_enemies: bool,
    spawn_persistent: bool,
    game_time: i64,
    knobs: &SpawnKnobs,
    per_player: bool,
) -> Vec<MobCategory> {
    let mut out = Vec::with_capacity(MobCategory::SPAWNING_CATEGORIES.len());
    for category in MobCategory::SPAWNING_CATEGORIES {
        let ticks = knobs.ticks_per[category.index()];
        let limit = knobs.spawn_limits[category.index()];
        if !spawn_cadence_due(ticks, game_time) || limit == 0 {
            continue;
        }
        if (spawn_enemies || category.is_friendly())
            && (spawn_persistent || !category.is_persistent())
            && (per_player || state.can_spawn_for_category_global(category, limit))
        {
            out.push(category);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The tick driver (`ServerChunkCache.tickChunks` / `tickSpawningChunk`)
// ---------------------------------------------------------------------------

/// The `NATURAL_SPAWN` system (`Feature::NaturalSpawning`).
pub fn natural_spawn_tick(server: &mut beichen_state::ServerState) {
    if !server.core().features.contains(Feature::NaturalSpawning) {
        return;
    }
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        let knobs = spawn_knobs(server, id);
        // `Level.random` is `Copy` (a legacy LCG); the tick borrows it for the
        // whole level pass and writes the advanced state back, the same
        // split-borrow trick `beichen_world::ticks` uses.
        let mut random = server.level(id).world_ticks.random;
        tick_level(server, id, &knobs, &mut random);
        // `ServerLevel.tickCustomSpawners` (`ServerLevel`) walks the level's custom-spawner list in
        // order. The overworld's list is `PhantomSpawner, PatrolSpawner, CatSpawner, VillageSiege,
        // WanderingTraderSpawner` (`MinecraftServer`); the nether and the end are built with an
        // empty list (`ImmutableList.of()` in their `new ServerLevel(...)`), so phantoms and patrols run in the
        // overworld only. Both share the level's random, so the phantom tick must come first.
        // Their flag is `ServerChunkCache.spawnEnemies` = `ServerLevel.isSpawningMonsters` (`ServerLevel`).
        let spawn_enemies = gamerules::get_bool(&server.core().gamerules, rules::SPAWN_MOBS);
        if id == LevelId::OVERWORLD {
            // The walks and the mob finalizers draw from `world_ticks.random`, so the local copy is flushed
            // before them and reloaded after.
            server.level_mut(id).world_ticks.random = random;
            let mut phantoms = std::mem::take(&mut server.worlds_mut().phantom_spawner);
            phantoms.tick(server, id, spawn_enemies);
            server.worlds_mut().phantom_spawner = phantoms;
            if !server.level_knobs(id).paper_world.disable_pillager_patrols {
                let mut patrol = std::mem::take(&mut server.worlds_mut().patrol_spawner);
                patrol.tick(server, id, spawn_enemies);
                server.worlds_mut().patrol_spawner = patrol;
            }
            random = server.level(id).world_ticks.random;
            // `CatSpawner` (`CatSpawner`) and `VillageSiege` (`VillageSiege`) follow the walks in the
            // overworld's custom-spawner list (`MinecraftServer`). The nether and the end get an empty list
            // (`MinecraftServer`), so neither runs there. `CatSpawner` ignores `spawnEnemies`.
            let mut cats = std::mem::take(&mut server.worlds_mut().cat_spawner);
            cats.tick(server, id, &mut random, spawn_enemies);
            server.worlds_mut().cat_spawner = cats;
            let mut siege = std::mem::take(&mut server.worlds_mut().village_siege);
            siege.tick(server, id, &mut random, spawn_enemies);
            server.worlds_mut().village_siege = siege;
        }
        server.level_mut(id).world_ticks.random = random;
    }
}

/// `CatSpawner` (`world/entity/npc/CatSpawner`) — village and
/// swamp-hut cats.
///
/// Vanilla keeps one instance per level in `ServerLevel`'s custom-spawner
/// list, and its `tick` runs whatever `spawnEnemies` says (the class ignores
/// the flag), so the port ticks it unconditionally from
/// `natural_spawn_tick`'s custom-spawner section.
///
/// Behaviour: every `TICK_DELAY` (1200) ticks pick a random player,
/// an offset `(8 + nextInt(24))` on each axis with a random sign, then — once
/// the `10`-block chunk window and `SpawnPlacements.isSpawnPositionOk(CAT, …)`
/// pass — a village try (`isCloseToVillage(spawnPos, 2)`) or a hut try
/// (`getStructureWithPieceAt(…, StructureTags.CATS_SPAWN_IN)`).
///
/// `spawnInVillage`: more than 4 occupied HOME POIs within 48
/// blocks AND fewer than 5 cats in the `48 × 8 × 48` box around the position.
/// `spawnInHut`: no cat in the `16 × 8 × 16` box.
///
/// `CATS_SPAWN_IN` is `#minecraft:cats_spawn_in` — the swamp hut only
/// (`tags/structure/cats_spawn_in.json`), so the hut arm asks
/// `structure_piece_at` for `minecraft:swamp_hut`; the tag is embedded data,
/// so the check names the structure the tag contains.
pub use beichen_state::misc_state::CatSpawner;

#[allow(dead_code)]
pub trait CatSpawnerExt {
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
        spawn_enemies: bool,
    );
    fn spawn_in_village(&self, server: &mut beichen_state::ServerState, level_id: LevelId, spawn_pos: BlockPos);
    fn spawn_in_hut(&self, server: &mut beichen_state::ServerState, level_id: LevelId, spawn_pos: BlockPos);
}

impl CatSpawnerExt for CatSpawner {

    /// `CatSpawner.tick(level, spawnEnemies)` (`CatSpawner`).
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
        spawn_enemies: bool,
    ) {
        // The vanilla class takes `spawnEnemies` and never reads it; the port
        // keeps the parameter for the uniform custom-spawner signature and
        // stays explicit about that.
        let _ = spawn_enemies;
        self.next_tick -= 1;
        if self.next_tick > 0 {
            return;
        }
        self.next_tick = CAT_SPAWN_DELAY;
        // `level.getRandomPlayer()` (`Level` → a random non-spectator
        // player of the level).
        let mut players: Vec<(i32, BlockPos)> = server
            .players().players
            .values()
            .filter(|p| p.level == level_id && p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
            .map(|p| {
                (
                    p.eid,
                    BlockPos::new(
                        p.pos.x.floor() as i32,
                        p.pos.y.floor() as i32,
                        p.pos.z.floor() as i32,
                    ),
                )
            })
            .collect();
        if players.is_empty() {
            return;
        }
        players.sort_unstable_by_key(|(eid, _)| *eid);
        let (_, player_pos) = players[random.next_int_bound(players.len() as i32) as usize];
        // `int x = (8 + random.nextInt(24)) * (random.nextBoolean() ? -1 : 1)`:
        // the offset is drawn before its sign, x before z.
        let x = (8 + random.next_int_bound(24)) * if random.next_boolean() { -1 } else { 1 };
        let z = (8 + random.next_int_bound(24)) * if random.next_boolean() { -1 } else { 1 };
        let spawn_pos = BlockPos::new(player_pos.x + x, player_pos.y, player_pos.z + z);
        // `level.hasChunksAt(x - 10, z - 10, x + 10, z + 10)`.
        for cx in (spawn_pos.x - 10)..=(spawn_pos.x + 10) {
            for cz in (spawn_pos.z - 10)..=(spawn_pos.z + 10) {
                if server
                    .level(level_id)
                    .world
                    .chunk(mc_data::math::ChunkPos::new(cx >> 4, cz >> 4))
                    .is_none()
                {
                    return;
                }
            }
        }
        let cat_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:cat")
            .unwrap_or(0) as u16;
        // `SpawnPlacements.isSpawnPositionOk(CAT, level, spawnPos)`.
        if !is_spawn_position_ok(server, level_id, cat_id, spawn_pos) {
            return;
        }
        // `spawn_cat` finalizes through the level's stream, so the caller's copy is handed over and taken back.
        server.level_mut(level_id).world_ticks.random = *random;
        if crate::raids::is_close_to_village(server, level_id, spawn_pos, 2) {
            self.spawn_in_village(server, level_id, spawn_pos);
        } else if structure_has_swamp_hut(server, level_id, spawn_pos) {
            self.spawn_in_hut(server, level_id, spawn_pos);
        }
        *random = server.level(level_id).world_ticks.random;
    }

    /// `CatSpawner.spawnInVillage`.
    fn spawn_in_village(&self, server: &mut beichen_state::ServerState, level_id: LevelId, spawn_pos: BlockPos) {
        // `getCountInRange(p -> p.is(HOME), spawnPos, 48, IS_OCCUPIED) > 4`
        // .
        let homes = server.level_mut(level_id).poi.get_count_in_range(
            |t: &'static beichen_world::poi::PoiTypeDef| t.name == "minecraft:home",
            spawn_pos,
            48,
            Occupancy::IsOccupied,
        );
        if homes <= 4 {
            return;
        }
        // `getEntitiesOfClass(Cat.class, new AABB(spawnPos).inflate(48, 8, 48))`
        //  — five or more cats means no spawn.
        if cats_near(server, level_id, spawn_pos, 48, 8) >= 5 {
            return;
        }
        crate::mobs::spawn_cat(server, level_id, spawn_pos, false);
    }

    /// `CatSpawner.spawnInHut`.
    fn spawn_in_hut(&self, server: &mut beichen_state::ServerState, level_id: LevelId, spawn_pos: BlockPos) {
        if cats_near(server, level_id, spawn_pos, 16, 8) == 0 {
            crate::mobs::spawn_cat(server, level_id, spawn_pos, true);
        }
    }
}

/// `CatSpawner.TICK_DELAY` (`CatSpawner`).
const CAT_SPAWN_DELAY: i32 = 1200;

/// `getEntitiesOfClass(Cat.class, new AABB(pos).inflate(dx, dy, dz)).size()` —
/// the live cats of the level inside the box, in the port's entity store.
fn cats_near(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    pos: BlockPos,
    horizontal: i32,
    vertical: i32,
) -> usize {
    let level = server.level(level_id);
    level
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:cat")
        .filter(|e| {
            (e.pos.x - (pos.x as f64 + 0.5)).abs() <= horizontal as f64
                && (e.pos.z - (pos.z as f64 + 0.5)).abs() <= horizontal as f64
                && (e.pos.y - (pos.y as f64 + 0.5)).abs() <= vertical as f64
        })
        .count()
}

/// `structureManager.getStructureWithPieceAt(pos, StructureTags.CATS_SPAWN_IN)
/// .isValid()`. The tag holds the swamp hut alone, and the port's
/// structure lookup is generator-side (`structure_piece_at`), so the check
/// names that structure directly.
pub fn structure_has_swamp_hut(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> bool {
    server
        .level(level_id)
        .world
        .generator
        .as_ref()
        .is_some_and(|g| g.structure_piece_at(pos, &|id| id == "minecraft:swamp_hut"))
}

/// `VillageSiege` (`world/entity/ai/village/VillageSiege`) — the
/// night-time zombie siege.
///
/// `tick`: only while the level is NOT bright outside and
/// `spawnEnemies`; at the clock's `ROLL_VILLAGE_SIEGE` marker (18000,
/// `Timelines`) the state rolls `nextInt(10) == 0` for
/// `SIEGE_TONIGHT`. A live siege sets up once (`tryToSetupSiege`, :
/// the first non-spectator player in a village whose biome is not
/// `#without_zombie_sieges`, then up to 10 ring samples at radius 32 until
/// `findRandomSpawnPos` finds ground), then spawns one zombie every 3 ticks
/// (`nextSpawnTime = 2` down to 0) until `zombiesToSpawn` (20)
/// runs out. Daylight, or `spawnEnemies` false, ends it.
///
/// `findRandomSpawnPos`: up to 10 draws of `nextInt(16) - 8` per
/// horizontal axis, the surface height at that column, then
/// `isVillage(pos) && checkMonsterSpawnRules(ZOMBIE, EVENT, …)`.
pub use beichen_state::misc_state::VillageSiege;

/// `VillageSiege.State.SIEGE_DONE` (`VillageSiege`).
const SIEGE_DONE: u8 = 2;
/// `VillageSiege.State.SIEGE_TONIGHT`.
const SIEGE_TONIGHT: u8 = 1;
/// `ClockTimeMarkers.ROLL_VILLAGE_SIEGE`'s clock value
/// (`Timelines`: `addTimeMarker(ROLL_VILLAGE_SIEGE, 18000)`).
const ROLL_VILLAGE_SIEGE_TIME: i64 = 18000;

#[allow(dead_code)]
pub trait VillageSiegeExt {
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
        spawn_enemies: bool,
    );
    fn try_to_setup_siege(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
    ) -> bool;
    fn try_spawn(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
    );
    fn find_random_spawn_pos(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        pos: BlockPos,
        random: &mut LegacyRandomSource,
    ) -> Option<BlockPos>;
}

impl VillageSiegeExt for VillageSiege {

    /// `VillageSiege.tick(level, spawnEnemies)`.
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
        spawn_enemies: bool,
    ) {
        // `!level.isBrightOutside() && spawnEnemies`.
        let bright = sky_darken_of(&server.level(level_id).world) < 4;
        if bright || !spawn_enemies {
            self.siege_state = SIEGE_DONE;
            self.has_setup_siege = false;
            return;
        }
        // `level.clockManager().isAtTimeMarker(defaultClock,
        // ROLL_VILLAGE_SIEGE)` — the marker sits at 18000
        // (`Timelines`), i.e. the tick the day time equals it.
        let day_time = server.level(level_id).world.level_dat.time_of_day;
        if day_time.rem_euclid(24000) == ROLL_VILLAGE_SIEGE_TIME {
            self.siege_state = if random.next_int_bound(10) == 0 {
                SIEGE_TONIGHT
            } else {
                SIEGE_DONE
            };
        }
        if self.siege_state == SIEGE_DONE {
            return;
        }
        if !self.has_setup_siege {
            if !self.try_to_setup_siege(server, level_id, random) {
                return;
            }
            self.has_setup_siege = true;
        }
        if self.next_spawn_time > 0 {
            self.next_spawn_time -= 1;
            return;
        }
        self.next_spawn_time = 2;
        if self.zombies_to_spawn > 0 {
            self.try_spawn(server, level_id, random);
            self.zombies_to_spawn -= 1;
        } else {
            self.siege_state = SIEGE_DONE;
        }
    }

    /// `VillageSiege.tryToSetupSiege`.
    fn try_to_setup_siege(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
    ) -> bool {
        let mut players: Vec<(i32, BlockPos)> = server
            .players().players
            .values()
            .filter(|p| p.level == level_id && p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
            .map(|p| {
                (
                    p.eid,
                    BlockPos::new(
                        p.pos.x.floor() as i32,
                        p.pos.y.floor() as i32,
                        p.pos.z.floor() as i32,
                    ),
                )
            })
            .collect();
        players.sort_unstable_by_key(|(eid, _)| *eid);
        for (_, center) in players {
            if !crate::raids::is_village(server, level_id, center) {
                continue;
            }
            // `!level.getBiome(center).is(BiomeTags.WITHOUT_ZOMBIE_SIEGES)`
            // .
            if biome_in_tag(server, level_id, center, "minecraft:without_zombie_sieges") {
                continue;
            }
            for _ in 0..10 {
                // `angle = random.nextFloat() * 6.2831855F`.
                let angle = random.next_float() * 6.283_185_5;
                // `Mth.floor(Mth.cos(angle) * 32.0F)`.
                self.spawn_x = center.x + (mc_worldgen::mth::cos(angle as f64) * 32.0).floor() as i32;
                self.spawn_y = center.y;
                self.spawn_z = center.z + (mc_worldgen::mth::sin(angle as f64) * 32.0).floor() as i32;
                let probe = BlockPos::new(self.spawn_x, self.spawn_y, self.spawn_z);
                if self.find_random_spawn_pos(server, level_id, probe, random).is_some() {
                    self.next_spawn_time = 0;
                    self.zombies_to_spawn = 20;
                    break;
                }
            }
            return true;
        }
        false
    }

    /// `VillageSiege.trySpawn`.
    fn try_spawn(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        random: &mut LegacyRandomSource,
    ) {
        let probe = BlockPos::new(self.spawn_x, self.spawn_y, self.spawn_z);
        let Some(pos) = self.find_random_spawn_pos(server, level_id, probe, random) else {
            return;
        };
        let feet = Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
        let yaw = random.next_float() * 360.0;
        // `spawn_mob_event` finalizes through the level's stream, so the caller's copy is handed over and taken back.
        server.level_mut(level_id).world_ticks.random = *random;
        crate::mobs::spawn_mob_event(server, level_id, "minecraft:zombie", feet, yaw);
        *random = server.level(level_id).world_ticks.random;
    }

    /// `VillageSiege.findRandomSpawnPos`.
    fn find_random_spawn_pos(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        pos: BlockPos,
        random: &mut LegacyRandomSource,
    ) -> Option<BlockPos> {
        let zombie_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:zombie")? as u16;
        for _ in 0..10 {
            let x = pos.x + random.next_int_bound(16) - 8;
            let z = pos.z + random.next_int_bound(16) - 8;
            // `level.getHeight(Heightmap.Types.WORLD_SURFACE, x, z)`.
            let y = column_top(&server.level(level_id).world, x, z);
            let offset = BlockPos::new(x, y, z);
            if crate::raids::is_village(server, level_id, offset)
                && check_spawn_rules(server, level_id, zombie_id, offset, random, SpawnReason::Event)
            {
                return Some(offset);
            }
        }
        None
    }
}

/// `PhantomSpawner` (`world/level/levelgen/PhantomSpawner`): the
/// insomnia spawner. Every 60-120 s of eligible night it walks the level's
/// players; a player whose `minecraft:custom` `time_since_rest` is high enough
/// (`random.nextInt(value) >= 72000`) gets a phantom group 20-34 blocks up.
pub use beichen_state::misc_state::PhantomSpawner;

/// One player as the custom spawners read it, in `level.players()` order.
#[derive(Clone, Copy, Debug)]
pub struct SpawnerPlayer {
    pub eid: i32,
    /// `player.blockPosition()`.
    pub pos: BlockPos,
    pub spectator: bool,
    /// `stats.getValue(Stats.CUSTOM.get(TIME_SINCE_REST))`, before `Mth.clamp(…, 1, Integer.MAX_VALUE)`.
    pub time_since_rest: i32,
}

/// The level reads and effects of the custom spawners (`PhantomSpawner`, `PatrolSpawner`). [`ServerSpawnerLevel`]
/// answers from the live server; the parity probe answers from an in-memory level, so the walks are the code under
/// test (`tools/parity/test_spawner_parity.py`).
pub trait CustomSpawnerLevel {
    /// `level.players()`: join order (the port approximates it by entity id), spectators included.
    fn players(&self) -> Vec<SpawnerPlayer>;
    /// The level's random (`world_ticks.random`): the walks and the mob finalizers draw from one stream, in vanilla's order.
    fn random(&mut self) -> &mut LegacyRandomSource;
    /// `Level.getSkyDarken()`.
    fn sky_darken(&self) -> i32;
    /// `Level.getSeaLevel()`.
    fn sea_level(&self) -> i32;
    /// `Level.canSeeSky(pos)`.
    fn can_see_sky(&self, pos: BlockPos) -> bool;
    /// `Level.getCurrentDifficultyAt(pos)`.
    fn difficulty_at(&self, pos: BlockPos) -> DifficultyInstance;
    /// `NaturalSpawner.isValidEmptySpawnBlock(level, pos, state, fluid, type)`.
    fn is_valid_empty_spawn_block(&self, pos: BlockPos, type_id: u16) -> bool;
    /// One phantom of a group: `create(NATURAL)`, `snapTo(pos, 0, 0)`, `finalizeSpawn`, `addFreshEntityWithPassengers`.
    fn add_phantom(&mut self, pos: BlockPos);
    /// `Level.isBrightOutside()` (`Level`).
    fn is_bright_outside(&self) -> bool;
    /// `Level.isCloseToVillage(pos, sections)`.
    fn is_close_to_village(&mut self, pos: BlockPos, sections: i32) -> bool;
    /// `Level.hasChunksAt(minX, minZ, maxX, maxZ)`.
    fn has_chunks_at(&self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) -> bool;
    /// `CAN_PILLAGER_PATROL_SPAWN` at `pos` (the environment attribute, `PatrolSpawner`).
    fn can_pillager_patrol_spawn(&self, pos: BlockPos) -> bool;
    /// `Level.getHeightmapPos(MOTION_BLOCKING_NO_LEAVES, pos).getY()` for the column `(x, z)`.
    fn motion_blocking_no_leaves_y(&self, x: i32, z: i32) -> i32;
    /// `Level.getBrightness(LightLayer.BLOCK, pos)`.
    fn block_light(&self, pos: BlockPos) -> i32;
    /// `Mob.checkMobSpawnRules` for a non-spawner reason: `level.getBlockState(pos.below()).isValidSpawn(...)`.
    fn is_valid_spawn_below(&self, pos: BlockPos, type_id: u16) -> bool;
    /// The pillager of a patrol: `create(PATROL)`, leader setup, `setPos`, `finalizeSpawn`, `addFreshEntityWithPassengers`.
    /// `false` when `create` gives null (`PatrolSpawner`).
    fn add_patrol_member(&mut self, pos: BlockPos, is_leader: bool) -> bool;
}

/// [`CustomSpawnerLevel`] over the live server.
pub struct ServerSpawnerLevel<'a> {
    pub server: &'a mut beichen_state::ServerState,
    pub level_id: LevelId,
}

impl CustomSpawnerLevel for ServerSpawnerLevel<'_> {
    fn players(&self) -> Vec<SpawnerPlayer> {
        let mut out: Vec<SpawnerPlayer> = self
            .server
            .players().players
            .iter()
            .filter(|(_, p)| p.level == self.level_id)
            .map(|(eid, p)| SpawnerPlayer {
                eid: *eid,
                pos: BlockPos::new(p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32),
                spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                time_since_rest: p.stats.get(beichen_world::stats::TIME_SINCE_REST),
            })
            .collect();
        out.sort_unstable_by_key(|p| p.eid);
        out
    }
    fn random(&mut self) -> &mut LegacyRandomSource {
        &mut self.server.level_mut(self.level_id).world_ticks.random
    }
    fn sky_darken(&self) -> i32 {
        sky_darken_of(&self.server.level(self.level_id).world)
    }
    fn sea_level(&self) -> i32 {
        self.server.level(self.level_id).spec.sea_level
    }
    fn can_see_sky(&self, pos: BlockPos) -> bool {
        can_see_sky(self.server, self.level_id, pos)
    }
    fn difficulty_at(&self, pos: BlockPos) -> DifficultyInstance {
        difficulty_instance(self.server, self.level_id, pos)
    }
    fn is_valid_empty_spawn_block(&self, pos: BlockPos, type_id: u16) -> bool {
        is_valid_empty_spawn_block(self.server, self.level_id, pos, type_id)
    }
    fn add_phantom(&mut self, pos: BlockPos) {
        // `phantom.snapTo(spawnPos, 0.0F, 0.0F)` puts the phantom on the block centre.
        let mut tag = mc_nbt::Compound::new();
        tag.put_str("id", "minecraft:phantom");
        crate::mobs::spawn_mob_from_spawner(
            self.server,
            self.level_id,
            &tag,
            "minecraft:phantom",
            Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5),
            0.0,
            true,
        );
    }
    fn is_bright_outside(&self) -> bool {
        sky_darken_of(&self.server.level(self.level_id).world) < 4
    }
    fn is_close_to_village(&mut self, pos: BlockPos, sections: i32) -> bool {
        raids::is_close_to_village(self.server, self.level_id, pos, sections)
    }
    fn has_chunks_at(&self, min_x: i32, min_z: i32, max_x: i32, max_z: i32) -> bool {
        let world = &self.server.level(self.level_id).world;
        for cx in (min_x >> 4)..=(max_x >> 4) {
            for cz in (min_z >> 4)..=(max_z >> 4) {
                if world.chunk(mc_data::math::ChunkPos::new(cx, cz)).is_none() {
                    return false;
                }
            }
        }
        true
    }
    fn can_pillager_patrol_spawn(&self, pos: BlockPos) -> bool {
        let dimension = self.server.level(self.level_id).dimension.to_string();
        let biome = biome_name_at(self.server, self.level_id, pos);
        let game_time = self.server.level(self.level_id).world_ticks.game_time();
        beichen_world::environment::pillager_patrols_spawn(&dimension, biome, game_time)
    }
    fn motion_blocking_no_leaves_y(&self, x: i32, z: i32) -> i32 {
        column_top(&self.server.level(self.level_id).world, x, z)
    }
    fn block_light(&self, pos: BlockPos) -> i32 {
        light_at_of(&self.server.level(self.level_id).world, pos, false)
    }
    fn is_valid_spawn_below(&self, pos: BlockPos, type_id: u16) -> bool {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        let state = self.server.level(self.level_id).world.block_state(below);
        is_valid_spawn_block(self.server, self.level_id, state, below, type_id)
    }
    fn add_patrol_member(&mut self, pos: BlockPos, is_leader: bool) -> bool {
        let feet = Vec3::new(pos.x as f64, pos.y as f64, pos.z as f64);
        crate::mobs::spawn_mob_patrol(self.server, self.level_id, "minecraft:pillager", feet, 0.0, is_leader)
            .is_some()
    }
}

#[allow(dead_code)]
pub trait PhantomSpawnerExt {
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        spawn_enemies: bool,
    );
    fn walk<L: CustomSpawnerLevel>(&mut self, level: &mut L);
}

impl PhantomSpawnerExt for PhantomSpawner {

    /// `PhantomSpawner.tick(level, spawnEnemies)` (`PhantomSpawner`) for the live server: the flag and
    /// gamerule gates, then [`Self::walk`].
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        spawn_enemies: bool,
    ) {
        if !spawn_enemies || !gamerules::get_bool(&server.core().gamerules, rules::SPAWN_PHANTOMS) {
            return;
        }
        self.walk(&mut ServerSpawnerLevel { server, level_id });
    }

    /// The body of `PhantomSpawner.tick` after its gates: the cadence (`PhantomSpawner`), the sky gate
    /// then the player walk. Players are walked in `level.players()` order; a spectator draws
    /// nothing.
    fn walk<L: CustomSpawnerLevel>(&mut self, level: &mut L) {
        self.next_tick -= 1;
        if self.next_tick > 0 {
            return;
        }
        self.next_tick += (60 + level.random().next_int_bound(60)) * 20;
        if level.sky_darken() < 5 {
            return;
        }
        let sea_level = level.sea_level();
        for player in level.players() {
            // `!player.isSpectator()` (`PhantomSpawner`).
            if player.spectator {
                continue;
            }
            let pos = player.pos;
            // `playerPos.getY() >= level.getSeaLevel() && level.canSeeSky(playerPos)` (`PhantomSpawner`).
            if pos.y < sea_level || !level.can_see_sky(pos) {
                continue;
            }
            let difficulty = level.difficulty_at(pos);
            // `difficulty.isHarderThan(random.nextFloat() * 3.0F)`.
            if !difficulty.is_harder_than(level.random().next_float() * 3.0) {
                continue;
            }
            // `Mth.clamp(stats.getValue(TIME_SINCE_REST), 1, Integer.MAX_VALUE)`.
            let value = player.time_since_rest.clamp(1, i32::MAX);
            // `if (random.nextInt(value) >= 72000)`: a player asleep or freshly rested never reaches the threshold.
            if level.random().next_int_bound(value) < 72_000 {
                continue;
            }
            // `playerPos.above(20 + random.nextInt(15)).east(-10 + random.nextInt(21)).south(-10 + random.nextInt(21))`
            // (`PhantomSpawner`): Java evaluates the receiver chain left to right.
            let dy = 20 + level.random().next_int_bound(15);
            let dx = -10 + level.random().next_int_bound(21);
            let dz = -10 + level.random().next_int_bound(21);
            let spawn_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            // `NaturalSpawner.isValidEmptySpawnBlock(level, spawnPos, blockState, fluidState, EntityTypes.PHANTOM)`.
            let phantom_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:phantom").unwrap_or(0) as u16;
            if !level.is_valid_empty_spawn_block(spawn_pos, phantom_id) {
                continue;
            }
            // `1 + random.nextInt(difficulty.getDifficulty().getId() + 1)` (`PhantomSpawner`).
            let group_size = 1 + level.random().next_int_bound(difficulty.difficulty_id() + 1);
            for _ in 0..group_size {
                level.add_phantom(spawn_pos);
            }
        }
    }
}

/// `PatrolSpawner` (`world/level/levelgen/PatrolSpawner`): pillager patrols near players.
pub use beichen_state::misc_state::PatrolSpawner;

#[allow(dead_code)]
pub trait PatrolSpawnerExt {
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        spawn_enemies: bool,
    );
    fn walk<L: CustomSpawnerLevel>(&mut self, level: &mut L);
    fn spawn_patrol_member<L: CustomSpawnerLevel>(&self, level: &mut L, pos: BlockPos, is_leader: bool) -> bool;
}

impl PatrolSpawnerExt for PatrolSpawner {

    /// `PatrolSpawner.tick(level, spawnEnemies)` (`PatrolSpawner`) for the live server: the flag and gamerule
    /// gates, then [`Self::walk`].
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level_id: LevelId,
        spawn_enemies: bool,
    ) {
        if !spawn_enemies || !gamerules::get_bool(&server.core().gamerules, rules::SPAWN_PATROLS) {
            return;
        }
        self.walk(&mut ServerSpawnerLevel { server, level_id });
    }

    /// The body of `PatrolSpawner.tick` after its gates (`PatrolSpawner`).
    fn walk<L: CustomSpawnerLevel>(&mut self, level: &mut L) {
        self.next_tick -= 1;
        if self.next_tick > 0 {
            return;
        }
        self.next_tick += 12000 + level.random().next_int_bound(1200);
        // `level.isBrightOutside()` (`Level`).
        if !level.is_bright_outside() {
            return;
        }
        // `random.nextInt(5) == 0` (`PatrolSpawner`).
        if level.random().next_int_bound(5) != 0 {
            return;
        }
        // `playerCount >= 1`, then `players().get(random.nextInt(playerCount))` (`PatrolSpawner`). The
        // pick happens before the spectator check.
        let players = level.players();
        if players.is_empty() {
            return;
        }
        let player = players[level.random().next_int_bound(players.len() as i32) as usize];
        if player.spectator {
            return;
        }
        // `!level.isCloseToVillage(player.blockPosition(), 2)` (`PatrolSpawner`).
        if level.is_close_to_village(player.pos, 2) {
            return;
        }
        // `int x = (24 + random.nextInt(24)) * (random.nextBoolean() ? -1 : 1)`: each offset is drawn before its
        // sign, and x comes before z.
        let x = (24 + level.random().next_int_bound(24)) * if level.random().next_boolean() { -1 } else { 1 };
        let z = (24 + level.random().next_int_bound(24)) * if level.random().next_boolean() { -1 } else { 1 };
        // `player.blockPosition().mutable().move(x, 0, z)`: the player's y stays.
        let mut spawn_pos = BlockPos::new(player.pos.x + x, player.pos.y, player.pos.z + z);
        // `level.hasChunksAt(x - 10, z - 10, x + 10, z + 10)` (`PatrolSpawner`).
        if !level.has_chunks_at(spawn_pos.x - 10, spawn_pos.z - 10, spawn_pos.x + 10, spawn_pos.z + 10) {
            return;
        }
        // `CAN_PILLAGER_PATROL_SPAWN` at the spawn position (`PatrolSpawner`).
        if !level.can_pillager_patrol_spawn(spawn_pos) {
            return;
        }
        // `(int)Math.ceil(level.getCurrentDifficultyAt(spawnPos).getEffectiveDifficulty()) + 1`.
        let group_size = (level.difficulty_at(spawn_pos).effective().ceil() as i32) + 1;
        for i in 0..group_size {
            // `spawnPos.setY(level.getHeightmapPos(MOTION_BLOCKING_NO_LEAVES, spawnPos).getY())`.
            spawn_pos.y = level.motion_blocking_no_leaves_y(spawn_pos.x, spawn_pos.z);
            let is_leader = i == 0;
            // `PatrolSpawner`: only a failed leader ends the group; followers' results are ignored.
            let placed = self.spawn_patrol_member(level, spawn_pos, is_leader);
            if is_leader && !placed {
                break;
            }
            // `spawnPos.setX(getX() + random.nextInt(5) - random.nextInt(5))`, then Z (`PatrolSpawner`).
            spawn_pos.x += level.random().next_int_bound(5) - level.random().next_int_bound(5);
            spawn_pos.z += level.random().next_int_bound(5) - level.random().next_int_bound(5);
        }
    }

    /// `PatrolSpawner.spawnPatrolMember` (`PatrolSpawner`): the empty-block check, then
    /// `PatrollingMonster.checkPatrollingMonsterSpawnRules` (block light, then `checkAnyLightMonsterSpawnRules`,
    /// `PatrollingMonster`), then the pillager itself. The pillager's `create` gate and finalize live in
    /// [`CustomSpawnerLevel::add_patrol_member`]. No yaw is drawn: vanilla only calls `setPos`.
    fn spawn_patrol_member<L: CustomSpawnerLevel>(&self, level: &mut L, pos: BlockPos, is_leader: bool) -> bool {
        let pillager_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:pillager").unwrap_or(0) as u16;
        if !level.is_valid_empty_spawn_block(pos, pillager_id) {
            return false;
        }
        // `level.getBrightness(LightLayer.BLOCK, pos) > 8 ? false : ...` (`PatrollingMonster`). Block light
        // only: outdoors at daytime the sky light is 15, so a combined value would refuse every patrol.
        if level.block_light(pos) > 8 {
            return false;
        }
        // `checkAnyLightMonsterSpawnRules` → `Mob.checkMobSpawnRules` (`Mob`): PATROL is no spawner
        // reason, so the block below must be `isValidSpawn` for the pillager.
        if !level.is_valid_spawn_below(pos, pillager_id) {
            return false;
        }
        level.add_patrol_member(pos, is_leader)
    }
}

/// `Heightmap.Types.MOTION_BLOCKING_NO_LEAVES` first available height.
fn column_top(world: &World, x: i32, z: i32) -> i32 {
    match world.chunk(mc_data::math::ChunkPos::new(x >> 4, z >> 4)) {
        Some(lc) => lc.chunk.heightmaps
            [mc_world::heightmap::HeightmapKind::MotionBlockingNoLeaves as usize]
            .first_available((x & 15) as usize, (z & 15) as usize),
        None => world.range.min_y,
    }
}

fn tick_level(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    knobs: &SpawnKnobs,
    random: &mut LegacyRandomSource,
) {
    #[cfg(feature = "fleet-profile")]
    let _prof_setup = spawn_profile::Timer::start(spawn_profile::SETUP_STATE);
    let per_player = knobs.per_player_mob_spawns;
    let game_time = server.level(level_id).world_ticks.game_time();
    let do_mob_spawning = gamerules::get_bool(&server.core().gamerules, rules::SPAWN_MOBS);
    // `ServerLevel.isSpawningMonsters` (`ServerLevel`, 26.2):
    // `SPAWN_MOBS && SPAWN_MONSTERS` — the 26.1.2 `difficulty != PEACEFUL`
    // term moved into `EntityType.canSpawn`/`SpawnPlacements.checkSpawnRules`
    // (the create/rules gates below). `spawn_monsters` exists in
    // `beichen_world::gamerules::RULES`, so the third term is live: without it
    // `gamerule spawn_monsters false` had no effect at all and natural hostile
    // spawns kept arriving.
    let spawn_enemies =
        do_mob_spawning && gamerules::get_bool(&server.core().gamerules, rules::SPAWN_MONSTERS);
    // CraftBukkit: `doMobSpawning && !level.players().isEmpty()`
    // (`ServerChunkCache`).
    let players = player_snapshots(server, level_id);
    if !do_mob_spawning || players.is_empty() {
        return;
    }

    let spawnable = spawnable_chunk_count(server, level_id);
    let tier2_pool = server.tier2().pool_arc();
    let mut proximity = ProximityGuard::take();
    proximity.build(&server.level(level_id).world.chunks, &players, knobs.mob_spawn_range);
    let mut state = SpawnState::create_with_pool_and_proximity(
        server.level(level_id),
        spawnable,
        &players,
        per_player,
        tier2_pool.as_deref(),
        Some(&proximity),
    );
    let spawn_persistent = spawn_cadence_due(knobs.ticks_per[MobCategory::Creature.index()], game_time);
    let categories = get_filtered_spawning_categories(
        &state,
        spawn_enemies,
        spawn_persistent,
        game_time,
        knobs,
        per_player,
    );
    if categories.is_empty() {
        return;
    }
    #[cfg(feature = "fleet-profile")]
    drop(_prof_setup);

    #[cfg(feature = "fleet-profile")]
    let _prof_gather = spawn_profile::Timer::start(spawn_profile::GATHER);
    proximity.collect_eligible_sorted();
    // Paper skips the shuffle in per-player mode
    // (Paper per-player mob spawns); the vanilla path shuffles every tick.
    if !per_player {
        shuffle(&mut proximity.eligible_chunks, random);
    }
    #[cfg(feature = "fleet-profile")]
    drop(_prof_gather);
    let prox_ref: &SpawningProximityIndex = &proximity;
    if let Some(pool) = tier2_pool
        && prox_ref.eligible_chunks.len() >= 64
    {
        tick_level_parallel(
            server,
            level_id,
            &prox_ref.eligible_chunks,
            prox_ref,
            &mut state,
            &categories,
            knobs,
            &players,
            random,
            &pool,
        );
        return;
    }
    #[cfg(feature = "fleet-profile")]
    let mut prof_counts = spawn_profile::Counts::new();
    #[cfg(feature = "fleet-profile")]
    let _prof_serial = spawn_profile::Timer::start(spawn_profile::SERIAL_CANDIDATES);
    for &(cp, chunk_id) in &prox_ref.eligible_chunks {
        if !can_spawn_entities_in_chunk(server, level_id, cp) {
            continue;
        }
        CHUNKS_TRIED.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "fleet-profile")]
        {
            prof_counts.chunks += 1;
        }
        spawn_for_chunk(
            server,
            level_id,
            cp,
            chunk_id,
            &mut state,
            &categories,
            knobs,
            &players,
            prox_ref,
            random,
        );
    }
}

/// Read-only view of server state needed by natural-spawn candidate evaluation.
/// Implemented for any [`MobHost`] (serial path) and [`SpawnEnv`] (`Copy + Sync`,
/// shared across Rayon workers in [`tick_level_parallel`]).
trait SpawnHost {
    fn host_level(&self, id: LevelId) -> &Level;
    fn host_spawn_block(&self) -> BlockPos;
    fn host_players(&self) -> &FxHashMap<i32, beichen_player::Player>;
    fn host_weather_thunder(&self) -> bool;
    fn host_peaceful(&self) -> bool;
    fn host_overworld_clock(&self) -> i64;
    fn host_despawn_ranges(&self, id: LevelId) -> beichen_paper::DespawnRanges;
}

impl SpawnHost for beichen_state::ServerState {
    #[inline]
    fn host_level(&self, id: LevelId) -> &Level {
        self.level(id)
    }
    #[inline]
    fn host_spawn_block(&self) -> BlockPos {
        self.spawn_block()
    }
    #[inline]
    fn host_players(&self) -> &FxHashMap<i32, beichen_player::Player> {
        &self.players().players
    }
    #[inline]
    fn host_weather_thunder(&self) -> bool {
        self.core().weather_thunder
    }
    #[inline]
    fn host_peaceful(&self) -> bool {
        self.core().config.difficulty_id() == 0
    }
    #[inline]
    fn host_overworld_clock(&self) -> i64 {
        self.overworld().world.level_dat.time_of_day
    }
    #[inline]
    fn host_despawn_ranges(&self, id: LevelId) -> beichen_paper::DespawnRanges {
        self.level_knobs(id).paper_world.despawn_ranges
    }
}

#[derive(Clone, Copy)]
struct SpawnEnv<'a> {
    level: &'a Level,
    spawn_block: BlockPos,
    players: &'a FxHashMap<i32, beichen_player::Player>,
    weather_thunder: bool,
    peaceful: bool,
    overworld_clock: i64,
    despawn_ranges: beichen_paper::DespawnRanges,
    biome_seed: i64,
    sky_darken: i32,
    hard_despawn_dist: [f64; MOB_CATEGORY_COUNT],
    hard_despawn_dist_sq: [f64; MOB_CATEGORY_COUNT],
    cat_has_far: [bool; MOB_CATEGORY_COUNT],
    has_structure_starts: bool,
}

impl<'a> SpawnEnv<'a> {
    fn from_host(server: &'a beichen_state::ServerState, level_id: LevelId) -> Self {
        let level = server.level(level_id);
        let despawn_ranges = server.level_knobs(level_id).paper_world.despawn_ranges;
        let mut hard_despawn_dist = [0.0f64; MOB_CATEGORY_COUNT];
        let mut hard_despawn_dist_sq = [0.0f64; MOB_CATEGORY_COUNT];
        for cat in MobCategory::ALL {
            let d = despawn_ranges.hard_distance(cat.name(), cat.despawn_distance() as f64);
            hard_despawn_dist[cat.index()] = d;
            hard_despawn_dist_sq[cat.index()] = d * d;
        }
        let mut has_structure_starts = false;
        let mut cat_has_far = *BIOME_CAT_HAS_FAR_SPAWNER;
        if let Some(g) = level.world.generator.as_ref() {
            if g.cache.has_nonempty_refs() {
                let registry = level.worldgen_data.structure_registry();
                g.cache.with_published_ref_ids(|ref_ids| {
                    if ref_ids.contains("minecraft:fortress") {
                        has_structure_starts = true;
                        if mc_worldgen::structure::structures::nether_fortress::fortress_enemies()
                            .iter()
                            .any(|sd| EntityType(sd.type_id).record().can_spawn_far_from_player)
                        {
                            cat_has_far[MobCategory::Monster.index()] = true;
                        }
                    }
                    for id in ref_ids {
                        if let Some(entry) = registry.structure(id) {
                            for cat in MobCategory::SPAWNING_CATEGORIES {
                                if let Some(over) = entry.settings.spawn_override(cat) {
                                    has_structure_starts = true;
                                    if !cat_has_far[cat.index()]
                                        && over.spawns.iter().any(|sd| {
                                            EntityType(sd.type_id).record().can_spawn_far_from_player
                                        })
                                    {
                                        cat_has_far[cat.index()] = true;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        }
        Self {
            level,
            spawn_block: server.spawn_block(),
            players: &server.players().players,
            weather_thunder: server.core().weather_thunder,
            peaceful: server.core().config.difficulty_id() == 0,
            overworld_clock: server.overworld().world.level_dat.time_of_day,
            despawn_ranges,
            biome_seed: mc_worldgen::biome_manager::obfuscate_seed(level.world.level_dat.seed),
            sky_darken: sky_darken_of(&level.world),
            hard_despawn_dist,
            hard_despawn_dist_sq,
            cat_has_far,
            has_structure_starts,
        }
    }
}

impl SpawnHost for SpawnEnv<'_> {
    #[inline]
    fn host_level(&self, _id: LevelId) -> &Level {
        self.level
    }
    #[inline]
    fn host_spawn_block(&self) -> BlockPos {
        self.spawn_block
    }
    #[inline]
    fn host_players(&self) -> &FxHashMap<i32, beichen_player::Player> {
        self.players
    }
    #[inline]
    fn host_weather_thunder(&self) -> bool {
        self.weather_thunder
    }
    #[inline]
    fn host_peaceful(&self) -> bool {
        self.peaceful
    }
    #[inline]
    fn host_overworld_clock(&self) -> i64 {
        self.overworld_clock
    }
    #[inline]
    fn host_despawn_ranges(&self, _id: LevelId) -> beichen_paper::DespawnRanges {
        self.despawn_ranges
    }
}

/// A natural-spawn candidate that cleared every read-only world/light/biome/
/// collision/obstruction/charge check during the Tier 2 parallel fork.
struct ParallelSpawnCandidate {
    cp: ChunkPos,
    chunk_id: u32,
    category: MobCategory,
    group_idx: u8,
    data: SpawnerData,
    pos: BlockPos,
    nearest: f64,
    _yaw: f32,
}

/// Tier 2 fork-join natural spawner.
///
/// Fans out the read-only per-chunk candidate walk across `pool` in 64-chunk
/// batches with deterministic per-chunk `LegacyRandomSource` streams and
/// batch-local stat counters (eliminating per-candidate atomic contention),
/// then joins on the tick thread in exact chunk order to re-check live mobcaps
/// and spawn-cost charges and summon/finalize the surviving candidates.
#[allow(clippy::too_many_arguments)]
fn tick_level_parallel(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    chunks: &[(ChunkPos, u32)],
    proximity: &SpawningProximityIndex,
    state: &mut SpawnState,
    categories: &[MobCategory],
    knobs: &SpawnKnobs,
    players: &[PlayerSnapshot],
    random: &mut LegacyRandomSource,
    pool: &beichen_world::fork_join::ForkJoinPool,
) {

    // Derive a deterministic base seed from the level stream so the stream
    // advances every tick and each chunk gets an independent stream.
    let lo = random.next_int_bound(i32::MAX) as u64;
    let hi = random.next_int_bound(i32::MAX) as u64;
    let base_seed = ((hi << 32) | lo) as i64;

    #[cfg(feature = "fleet-profile")]
    let _prof_fork = spawn_profile::Timer::start(spawn_profile::FORK_CANDIDATES);
    let num_batches = chunks.len().div_ceil(64);
    let num_workers = pool.num_threads().max(1);
    struct SpawnWorkerAcc {
        chunks_tried: u64,
        candidates_tried: u64,
        passed_distance: u64,
        passed_validity: u64,
        passed_charge: u64,
        #[cfg(feature = "fleet-profile")]
        caps_checked: u64,
        validity_fails: [u64; 7],
        #[cfg(feature = "fleet-profile")]
        fork_ns: u64,
        #[cfg(feature = "fleet-profile")]
        tiles_run: u64,
        candidates: Vec<ParallelSpawnCandidate>,
        spans: Vec<(usize, usize, usize)>,
    }
    let worker_results: Vec<std::sync::Mutex<Option<SpawnWorkerAcc>>> =
        (0..num_workers).map(|_| std::sync::Mutex::new(None)).collect();

    {
        let env = SpawnEnv::from_host(server, level_id);
        let state_ref: &SpawnState = &*state;
        let level_min_y = min_y(env.level);

        struct SpawnWorkerState<'a> {
            worker_id: usize,
            cached: beichen_world::state::CachedWorld4x4<'a>,
            zoom_memo: mc_worldgen::biome_manager::ZoomFiddleMemo,
            et_cache: [(ChunkPos, bool); 4],
            et_cursor: usize,
            acc: Option<SpawnWorkerAcc>,
            out_slots: &'a [std::sync::Mutex<Option<SpawnWorkerAcc>>],
        }
        impl Drop for SpawnWorkerState<'_> {
            fn drop(&mut self) {
                if let Some(acc) = self.acc.take() {
                    *self.out_slots[self.worker_id]
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(acc);
                }
            }
        }

        pool.for_each_index_with_init(
            num_batches,
            |worker_id| SpawnWorkerState {
                worker_id,
                cached: beichen_world::state::CachedWorld4x4::new(&env.level.world),
                zoom_memo: mc_worldgen::biome_manager::ZoomFiddleMemo::default(),
                et_cache: [(ChunkPos::new(i32::MIN, i32::MIN), false); 4],
                et_cursor: 0,
                acc: Some(SpawnWorkerAcc {
                    chunks_tried: 0,
                    candidates_tried: 0,
                    passed_distance: 0,
                    passed_validity: 0,
                    passed_charge: 0,
                    #[cfg(feature = "fleet-profile")]
                    caps_checked: 0,
                    validity_fails: [0; 7],
                    #[cfg(feature = "fleet-profile")]
                    fork_ns: 0,
                    #[cfg(feature = "fleet-profile")]
                    tiles_run: 0,
                    candidates: Vec::new(),
                    spans: Vec::new(),
                }),
                out_slots: &worker_results,
            },
            |ws, batch_idx| {
                #[cfg(feature = "fleet-profile")]
                let prof_batch_t0 = std::time::Instant::now();
                let base_chunk_idx = batch_idx * 64;
                let batch = &chunks[base_chunk_idx..(base_chunk_idx + 64).min(chunks.len())];
                let cached = &ws.cached;
                let zoom_memo = &mut ws.zoom_memo;
                let et_cache = &mut ws.et_cache;
                let et_cursor = &mut ws.et_cursor;
                let out = ws.acc.as_mut().expect("active spawn worker acc");
                let cand_start = out.candidates.len();
                let mut active: [std::mem::MaybeUninit<(
                    usize,
                    ChunkPos,
                    u32,
                    &beichen_world::state::LoadedChunk,
                )>; 64] = [const { std::mem::MaybeUninit::uninit() }; 64];
                let mut active_len = 0usize;
                for (local_idx, &(cp, chunk_id)) in batch.iter().enumerate() {
                    let cx0 = cp.x << 4;
                    let cz0 = cp.z << 4;
                    if !env.level.border.is_within(BlockPos::new(cx0, 0, cz0))
                        || !env.level.border.is_within(BlockPos::new(cx0 + 15, 0, cz0 + 15))
                    {
                        continue;
                    }
                    if !env.level.world.is_entity_ticking(cp) {
                        continue;
                    }
                    let Some(lc) = env.level.world.chunk(cp) else {
                        continue;
                    };
                    if !lc.is_ticking() {
                        continue;
                    }
                    #[cfg(target_arch = "x86_64")]
                    unsafe {
                        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
                        let hm_ptr = lc.chunk.heightmaps[heightmaps::WORLD_SURFACE]
                            .raw()
                            .as_ptr() as *const i8;
                        _mm_prefetch(hm_ptr, _MM_HINT_T0);
                        let sec_ptr = lc.chunk.sections.as_ptr() as *const i8;
                        _mm_prefetch(sec_ptr, _MM_HINT_T0);
                    }
                    active[active_len].write((local_idx, cp, chunk_id, lc));
                    active_len += 1;
                }
                for slot in &active[..active_len] {
                    // SAFETY: `active[0..active_len]` were initialized above.
                    let &(local_idx, cp, chunk_id, lc) = unsafe { slot.assume_init_ref() };
                    let home_chunk = &lc.chunk;
                    let world_surface = &home_chunk.heightmaps[heightmaps::WORLD_SURFACE];
                    out.chunks_tried += 1;
                    let chunk_seed = base_seed.wrapping_add(
                        ((base_chunk_idx + local_idx) as i64)
                            .wrapping_mul(0x517c_c1b7_2722_0a95u64 as i64),
                    );
                    let mut chunk_rng = LegacyRandomSource::new(chunk_seed);
                    let cat_has_far = &env.cat_has_far;
                    let single_player = proximity.chunk_single_player[chunk_id as usize];

                    for &category in categories {
                        #[cfg(feature = "fleet-profile")]
                        {
                            out.caps_checked += 1;
                        }
                        let (can_spawn, max_spawns) = state_ref.chunk_cap_readonly_near(
                            category, chunk_id, proximity, knobs,
                        );
                        if !can_spawn {
                            continue;
                        }
                        let start = random_pos_within(level_min_y, cp, world_surface, &mut chunk_rng);
                        if start.y < level_min_y + 1 {
                            continue;
                        }
                        let cat_idx = category.index();
                        let y_start = start.y;
                        let y_start_f = y_start as f64;
                        let has_far = cat_has_far[cat_idx];
                        let hard_d = env.hard_despawn_dist[cat_idx];
                        let hard_d_sq = env.hard_despawn_dist_sq[cat_idx];
                        if !has_far {
                            if y_start_f < proximity.min_player_y - hard_d
                                || y_start_f > proximity.max_player_y + hard_d
                            {
                                continue;
                            }
                            if single_player != u32::MAX {
                                let sp = single_player as usize;
                                if proximity.min_other_dist[sp] > 192.0 + hard_d {
                                    let dy_s = proximity.ys[sp] - y_start_f;
                                    if dy_s.abs() > hard_d {
                                        continue;
                                    }
                                    let dx_s = ((proximity.xs[sp] - (start.x as f64 + 0.5)).abs() - 20.0).max(0.0);
                                    let dz_s = ((proximity.zs[sp] - (start.z as f64 + 0.5)).abs() - 20.0).max(0.0);
                                    if dx_s * dx_s + dy_s * dy_s + dz_s * dz_s > hard_d_sq {
                                        continue;
                                    }
                                }
                            }
                        }
                        let sec_y_opt = home_chunk
                            .section_index(y_start)
                            .and_then(|i| home_chunk.sections.get(i))
                            .and_then(|s| s.as_deref());
                        let start_state = match sec_y_opt {
                            Some(sec) => sec.get_block(
                                (start.x & 15) as usize,
                                (y_start & 15) as usize,
                                (start.z & 15) as usize,
                            ),
                            None => BlockState::AIR,
                        };
                        if start_state.physics().is_redstone_conductor {
                            continue;
                        }
                        let sec_below_opt = if (y_start - 1) >> 4 == y_start >> 4 {
                            sec_y_opt
                        } else {
                            home_chunk
                                .section_index(y_start - 1)
                                .and_then(|i| home_chunk.sections.get(i))
                                .and_then(|s| s.as_deref())
                        };
                        let mut cluster_size = 0;
                        'groups: for group_idx in 0u8..3 {
                            let mut x = start.x;
                            let mut z = start.z;
                            let mut current: Option<SpawnerData> = None;
                            let mut max = mth_ceil(chunk_rng.next_float() * 4.0);
                            let mut ll = 0;
                            while ll < max {
                                ll += 1;
                                x += chunk_rng.next_int_bound(6) - chunk_rng.next_int_bound(6);
                                z += chunk_rng.next_int_bound(6) - chunk_rng.next_int_bound(6);
                                let pos = BlockPos::new(x, y_start, z);
                                out.candidates_tried += 1;
                                let xx = x as f64 + 0.5;
                                let zz = z as f64 + 0.5;
                                let Some(nearest) = proximity.nearest_player_distance_sqr_for_spawn(
                                    cp,
                                    chunk_id,
                                    xx,
                                    y_start_f,
                                    zz,
                                ) else {
                                    continue;
                                };
                                if nearest <= MIN_SPAWN_DISTANCE_SQR {
                                    continue;
                                }
                                if !has_far && nearest > hard_d_sq {
                                    out.validity_fails[1] += 1;
                                    continue;
                                }
                                if !is_right_distance_to_player_and_spawn_point_cached(
                                    &env, cached, et_cache, et_cursor, level_id, cp, pos, nearest,
                                ) {
                                    continue;
                                }
                                out.passed_distance += 1;
                                let mut picked_here = false;
                                if current.is_none() {
                                    let Some(next) = get_random_spawn_mob_at_cached(
                                        &env,
                                        cached,
                                        zoom_memo,
                                        cp,
                                        home_chunk,
                                        category,
                                        pos,
                                        &mut chunk_rng,
                                    ) else {
                                        break;
                                    };
                                    current = Some(next);
                                    max = sample_spawner_count(&next, &mut chunk_rng);
                                    picked_here = true;
                                }
                                let data = current.expect("spawner data");
                                if let Err(stage) = is_valid_spawn_position_for_type_cached(
                                    &env,
                                    cached,
                                    zoom_memo,
                                    level_id,
                                    cp,
                                    home_chunk,
                                    sec_y_opt,
                                    sec_below_opt,
                                    category,
                                    &data,
                                    pos,
                                    nearest,
                                    &mut chunk_rng,
                                    picked_here,
                                ) {
                                    out.validity_fails[stage] += 1;
                                    continue;
                                }
                                out.passed_validity += 1;
                                if !state_ref.can_spawn_readonly_cached(
                                    data.type_id,
                                    pos,
                                    env.level,
                                    cached,
                                    zoom_memo,
                                    env.biome_seed,
                                ) {
                                    continue;
                                }
                                out.passed_charge += 1;
                                let yaw = chunk_rng.next_float() * 360.0;
                                let feet = Vec3::new(xx, y_start_f, zz);
                                if !mob_instance_check_spawn_rules_cached(
                                    &env,
                                    cached,
                                    cp,
                                    home_chunk,
                                    data.type_id,
                                    pos,
                                ) || !check_spawn_obstruction_cached(
                                    &env,
                                    cached,
                                    data.type_id,
                                    feet,
                                    true,
                                ) {
                                    continue;
                                }
                                out.candidates.push(ParallelSpawnCandidate {
                                    cp,
                                    chunk_id,
                                    category,
                                    group_idx,
                                    data,
                                    pos,
                                    nearest,
                                    _yaw: yaw,
                                });
                                cluster_size += 1;
                                if cluster_size >= max_spawn_cluster_size(data.type_id)
                                    || cluster_size >= max_spawns
                                {
                                    break 'groups;
                                }
                            }
                        }
                    }
                }
                let cand_end = out.candidates.len();
                if cand_end > cand_start {
                    out.spans.push((batch_idx, cand_start, cand_end));
                }
                #[cfg(feature = "fleet-profile")]
                {
                    out.fork_ns += prof_batch_t0.elapsed().as_nanos() as u64;
                    out.tiles_run += 1;
                }
            },
        );
    }

    // Serial join: fold stats and summon surviving candidates in exact tile / chunk order
    // while enforcing live local / per-player mobcaps and spawn-cost charges.
    let mut chunks_tried = 0u64;
    let mut candidates_tried = 0u64;
    let mut passed_distance = 0u64;
    let mut passed_validity = 0u64;
    let mut passed_charge = 0u64;
    let mut validity_fails = [0u64; 7];

    #[cfg(feature = "fleet-profile")]
    drop(_prof_fork);
    #[cfg(feature = "fleet-profile")]
    let _prof_join = spawn_profile::Timer::start(spawn_profile::JOIN_FINALIZE);
    #[cfg(feature = "fleet-profile")]
    let mut prof_accepted: u64 = 0;
    let mut cur_key: Option<(ChunkPos, MobCategory)> = None;
    let mut cur_group: u8 = u8::MAX;
    let mut group_data: Option<GroupData> = None;
    let mut cluster_size = 0i32;
    let mut group_size = 0i32;
    let mut max_spawns_cur = 0i32;
    let mut chunk_cat_ok = false;
    let mut group_stopped = false;

    let worker_accs: Vec<Option<SpawnWorkerAcc>> = worker_results
        .into_iter()
        .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()))
        .collect();
    let mut ordered_spans: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (wid, acc_opt) in worker_accs.iter().enumerate() {
        let Some(acc) = acc_opt else {
            continue;
        };
        #[cfg(feature = "fleet-profile")]
        {
            spawn_profile::add(spawn_profile::CAPS_CHECKED, acc.caps_checked, 0);
            spawn_profile::add(spawn_profile::CANDIDATES, acc.candidates_tried, 0);
            spawn_profile::add(spawn_profile::CHUNKS_TRIED_COUNT, acc.chunks_tried, 0);
            spawn_profile::add(spawn_profile::FORK_WORKER_CPU, acc.tiles_run, acc.fork_ns);
        }
        chunks_tried += acc.chunks_tried;
        candidates_tried += acc.candidates_tried;
        passed_distance += acc.passed_distance;
        passed_validity += acc.passed_validity;
        passed_charge += acc.passed_charge;
        for i in 0..7 {
            validity_fails[i] += acc.validity_fails[i];
        }
        for &(batch_idx, s, e) in &acc.spans {
            ordered_spans.push((batch_idx, wid, s, e));
        }
    }
    ordered_spans.sort_unstable_by_key(|&(batch_idx, _, _, _)| batch_idx);

    for (_batch_idx, wid, s, e) in ordered_spans {
        let cands = &worker_accs[wid].as_ref().expect("worker acc").candidates[s..e];
        for cand in cands {
            let key = (cand.cp, cand.category);
            if cur_key != Some(key) {
                cur_key = Some(key);
                cur_group = u8::MAX;
                group_data = None;
                cluster_size = 0;
                group_size = 0;
                group_stopped = false;
                let (ok, max_spawns) =
                    state.chunk_cap_readonly_near(cand.category, cand.chunk_id, proximity, knobs);
                chunk_cat_ok = ok;
                max_spawns_cur = max_spawns;
            }
            if !chunk_cat_ok {
                continue;
            }
            if cand.group_idx != cur_group {
                cur_group = cand.group_idx;
                group_data = None;
                group_size = 0;
                group_stopped = false;
            }
            if group_stopped
                || cluster_size >= max_spawn_cluster_size(cand.data.type_id)
                || cluster_size >= max_spawns_cur
            {
                continue;
            }
            if !state.can_spawn(cand.data.type_id, cand.pos, server.level(level_id)) {
                continue;
            }
            let feet = Vec3::new(
                cand.pos.x as f64 + 0.5,
                cand.pos.y as f64,
                cand.pos.z as f64 + 0.5,
            );
            let type_name = cand.data.type_name();
            let Some(eid) = mobs::summon_mob_raw(server, level_id, type_name, feet) else {
                note_inert_type(cand.data.type_id);
                chunk_cat_ok = false;
                continue;
            };
            // `mob_instance_check_spawn_rules` and `check_spawn_obstruction` were
            // already verified at this exact read-only position in `fork_candidates`;
            // natural spawns do not mutate world blocks, so only the entity-specific
            // `remove_when_far_away` check remains.
            if !is_valid_far_distance_for_mob(server, level_id, eid, cand.data.type_id, cand.nearest) {
                server.remove_entity(eid);
                continue;
            }
            let difficulty = difficulty_instance(server, level_id, cand.pos);
            server.level_mut(level_id).world_ticks.random = *random;
            group_data = finalize_spawn(server, eid, &difficulty, group_data);
            *random = server.level(level_id).world_ticks.random;
            cluster_size += 1;
            group_size += 1;
            #[cfg(feature = "fleet-profile")]
            {
                prof_accepted += 1;
            }
            state.after_spawn_with_proximity(
                cand.data.type_id,
                cand.pos,
                server.level(level_id),
                players,
                Some(proximity),
            );
            if is_max_group_size_reached(server, eid, cand.data.type_id, group_size) {
                group_stopped = true;
            }
        }
    }

    if chunks_tried > 0 {
        CHUNKS_TRIED.fetch_add(chunks_tried, Ordering::Relaxed);
    }
    if candidates_tried > 0 {
        CANDIDATES_TRIED.fetch_add(candidates_tried, Ordering::Relaxed);
    }
    if passed_distance > 0 {
        PASSED_DISTANCE.fetch_add(passed_distance, Ordering::Relaxed);
    }
    if passed_validity > 0 {
        PASSED_VALIDITY.fetch_add(passed_validity, Ordering::Relaxed);
    }
    if passed_charge > 0 {
        PASSED_CHARGE.fetch_add(passed_charge, Ordering::Relaxed);
    }
    for (slot, count) in validity_fails.iter().enumerate() {
        if *count > 0 {
            VALIDITY_FAILS[slot].fetch_add(*count, Ordering::Relaxed);
        }
    }
    #[cfg(feature = "fleet-profile")]
    {
        spawn_profile::add(spawn_profile::ACCEPTED, prof_accepted, 0);
    }
}

/// `ServerLevel.canSpawnEntitiesInChunk` (`ServerLevel`):
/// the chunk must be entity-ticking and inside the world border.
fn can_spawn_entities_in_chunk<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    cp: ChunkPos,
) -> bool {
    let level = server.host_level(level_id);
    let cx = cp.x << 4;
    let cz = cp.z << 4;
    let border_ok = level.border.is_within(BlockPos::new(cx, 0, cz))
        && level.border.is_within(BlockPos::new(cx + 15, 0, cz + 15));
    if !border_ok {
        return false;
    }
    // `entityManager.canPositionTick(pos)`
    // (`PersistentEntitySectionManager`) is
    // `chunkVisibility.get(pack).isTicking()`: `Visibility.TICKING`, which
    // `Visibility.fromFullChunkStatus` only produces for
    // `FullChunkStatus.ENTITY_TICKING` (`Visibility`,
    // `ChunkLevel`). So a chunk can spawn mobs only when
    // 1. it is resident and ticking at `Full` (a halo/undecorated chunk never
    //    reaches `prepareTickingChunk`), **and**
    // 2. its simulation ticket level is ≤ 31
    //    (`World::is_entity_ticking`), i.e. it is inside a player's
    //    `simulation_distance` square or holds another simulating ticket.
    level.world.is_ticking(cp) && level.world.is_entity_ticking(cp)
}

/// `NaturalSpawner.globalLimitForCategory(level, category, spawnableChunkCount)`
/// (`NaturalSpawner`) — the per-category cap for the
/// current tick: `limit * spawnableChunks / 289`. Also what a `/mobcaps`
/// command would report.
pub fn global_cap_for_category(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    category: MobCategory,
) -> i32 {
    let knobs = spawn_knobs(server, level_id);
    let limit = knobs.spawn_limits[category.index()];
    if limit < 1 {
        return limit;
    }
    global_mob_cap(limit, spawnable_chunk_count(server, level_id))
}

/// The per-level player snapshot (spectators excluded — vanilla's
/// `EntitySelector.NO_SPECTATORS`).
fn player_snapshots(server: &beichen_state::ServerState, level_id: LevelId) -> Vec<PlayerSnapshot> {
    let mut out = Vec::new();
    for p in server.players().players.values() {
        if p.level != level_id || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        out.push(PlayerSnapshot {
            eid: p.eid,
            pos: p.pos,
            chunk: p.chunk_pos(),
            view_distance: p.view.view_distance,
            mob_counts: [0; MOB_CATEGORY_COUNT],
        });
    }
    out.sort_unstable_by_key(|p| p.eid);
    out
}

/// `NaturalSpawner.spawnForChunk` (`NaturalSpawner`).
#[allow(clippy::too_many_arguments)]
fn spawn_for_chunk(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    cp: ChunkPos,
    chunk_id: u32,
    state: &mut SpawnState,
    categories: &[MobCategory],
    knobs: &SpawnKnobs,
    players: &[PlayerSnapshot],
    proximity: &SpawningProximityIndex,
    random: &mut LegacyRandomSource,
) {
    #[cfg(feature = "fleet-profile")]
    let mut prof_counts = spawn_profile::Counts::new();
    for &category in categories {
        #[cfg(feature = "fleet-profile")]
        {
            prof_counts.caps += 1;
        }
        // Vanilla local cap, or Paper's per-player `maxSpawns`
        // (`0027-...patch`): the remaining capacity is
        // `limit - mobCounts[category]` of every player the chunk map resolves
        // for this chunk (`getPlayersCloseForSpawning`, the euclidean
        // 128-block rule), and the attempt stops when the smallest one is
        // used up.
        let (can_spawn, max_spawns) =
            state.chunk_cap_readonly_near(category, chunk_id, proximity, knobs);
        if can_spawn {
            spawn_category_for_chunk(
                server, level_id, category, cp, chunk_id, state, max_spawns, players, proximity, random,
            );
        }
    }
}

/// `NaturalSpawner.spawnCategoryForChunk` (`NaturalSpawner`).
#[allow(clippy::too_many_arguments)]
fn spawn_category_for_chunk(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    category: MobCategory,
    cp: ChunkPos,
    chunk_id: u32,
    state: &mut SpawnState,
    max_spawns: i32,
    players: &[PlayerSnapshot],
    proximity: &SpawningProximityIndex,
    random: &mut LegacyRandomSource,
) {
    let Some(start) = get_random_pos_within(server.level(level_id), cp, random) else {
        return;
    };
    if start.y >= min_y(server.level(level_id)) + 1 {
        spawn_category_for_position(
            server, level_id, category, cp, chunk_id, start, state, max_spawns, players, proximity, random,
        );
    }
}

/// `NaturalSpawner.getRandomPosWithin` (`NaturalSpawner`): a random column of the chunk, then a random Y
/// from the level's bottom to `chunk.getHeight(WORLD_SURFACE, x, z) + 1`.
fn get_random_pos_within(
    level: &Level,
    cp: ChunkPos,
    random: &mut LegacyRandomSource,
) -> Option<BlockPos> {
    let chunk = level.world.chunk(cp)?;
    Some(random_pos_within(
        min_y(level),
        cp,
        &chunk.chunk.heightmaps[heightmaps::WORLD_SURFACE],
        random,
    ))
}

/// [`get_random_pos_within`] over one chunk's WORLD_SURFACE heightmap. Draw order: x, z, then Y
/// (`Mth.randomBetweenInclusive`). `ChunkAccess.getHeight` is the heightmap's first-available cell minus one
/// (`ChunkAccess`), so the highest Y drawn is the first-available cell itself.
pub fn random_pos_within(
    min_y: i32,
    cp: ChunkPos,
    world_surface: &mc_world::heightmap::Heightmap,
    random: &mut LegacyRandomSource,
) -> BlockPos {
    let x = (cp.x << 4) + random.next_int_bound(16);
    let z = (cp.z << 4) + random.next_int_bound(16);
    let height = world_surface.first_available((x & 15) as usize, (z & 15) as usize) - 1;
    let top_empty_y = height + 1;
    let y = mth_random_between_inclusive(random, min_y, top_empty_y);
    BlockPos::new(x, y, z)
}

/// `Mth.randomBetweenInclusive(random, min, maxInclusive)`
/// (`Mth`).
#[inline]
fn mth_random_between_inclusive(random: &mut LegacyRandomSource, min: i32, max: i32) -> i32 {
    random.next_int_bound(max - min + 1) + min
}

/// `SpawnerData.count().sample(random)`. `ConstantInt.sample` returns its value
/// with no draw (`ConstantInt`); `UniformInt.sample` draws
/// `Mth.randomBetweenInclusive` (`UniformInt`). The 26.3 biome data
/// has 605 constant and 206 uniform counts, none uniform with `min == max`, so
/// `min == max` identifies a constant.
#[inline]
fn sample_spawner_count(data: &SpawnerData, random: &mut LegacyRandomSource) -> i32 {
    if data.min_count == data.max_count {
        data.min_count
    } else {
        mth_random_between_inclusive(random, data.min_count, data.max_count)
    }
}

/// `Mth.ceil(float)` — `f32::ceil` is the IEEE `ceilf` (exact, no table
/// needed).
#[inline]
fn mth_ceil(f: f32) -> i32 {
    f.ceil() as i32
}

/// `Heightmap.getFirstAvailable(x & 15, z & 15)` (`Heightmap`): the Y of the first cell above the column's
/// top. `mc_world`'s heightmap folds the map's min-Y offset in.
#[inline]
fn chunk_first_available(chunk: &mc_world::Chunk, heightmap: usize, x: i32, z: i32) -> i32 {
    chunk.heightmaps[heightmap].first_available((x & 15) as usize, (z & 15) as usize)
}

/// `Heightmap.Types` indices in `mc_world::Chunk::heightmaps` order
/// (`mc_world::heightmap::HEIGHTMAP_KINDS`).
mod heightmaps {
    pub const WORLD_SURFACE: usize = 0;
    pub const MOTION_BLOCKING: usize = 2;
    pub const MOTION_BLOCKING_NO_LEAVES: usize = 3;
}

/// `NaturalSpawner.spawnCategoryForPosition` (`NaturalSpawner`).
#[allow(clippy::too_many_arguments)]
fn spawn_category_for_position(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    category: MobCategory,
    cp: ChunkPos,
    chunk_id: u32,
    start: BlockPos,
    state: &mut SpawnState,
    max_spawns: i32,
    players: &[PlayerSnapshot],
    proximity: &SpawningProximityIndex,
    random: &mut LegacyRandomSource,
) {
    #[cfg(feature = "fleet-profile")]
    let mut prof_counts = spawn_profile::Counts::new();
    let y_start = start.y;
    let start_state = server.level(level_id).world.block_state(start);
    // `state.isRedstoneConductor(chunk, start)` — the per-state constant.
    if start_state.physics().is_redstone_conductor {
        return;
    }
    let mut cluster_size = 0;
    for _group in 0..3 {
        // `SpawnGroupData groupData = null` is declared inside the group loop (`NaturalSpawner`).
        let mut group_data: Option<GroupData> = None;
        let mut x = start.x;
        let mut z = start.z;
        let mut current: Option<SpawnerData> = None;
        // `int max = Mth.ceil(level.random.nextFloat() * 4.0F)` — the bound is
        // reassigned once a spawner entry is picked, so this is a while loop.
        let mut max = mth_ceil(random.next_float() * 4.0);
        let mut group_size = 0;
        let mut ll = 0;
        while ll < max {
            ll += 1;
            x += random.next_int_bound(6) - random.next_int_bound(6);
            z += random.next_int_bound(6) - random.next_int_bound(6);
            let pos = BlockPos::new(x, y_start, z);
            CANDIDATES_TRIED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "fleet-profile")]
            {
                prof_counts.candidates += 1;
            }
            let xx = x as f64 + 0.5;
            let zz = z as f64 + 0.5;
            let Some(nearest) = proximity.nearest_player_distance_sqr_for_spawn(
                cp,
                chunk_id,
                xx,
                y_start as f64,
                zz,
            ) else {
                continue;
            };
            if !is_right_distance_to_player_and_spawn_point(server, level_id, cp, pos, nearest) {
                continue;
            }
            PASSED_DISTANCE.fetch_add(1, Ordering::Relaxed);
            let mut picked_here = false;
            if current.is_none() {
                let Some(next) = get_random_spawn_mob_at(server, level_id, category, pos, random)
                else {
                    break;
                };
                current = Some(next);
                max = sample_spawner_count(&next, random);
                picked_here = true;
            }
            let data = current.expect("spawner data");
            if !is_valid_spawn_position_for_type(
                server, level_id, category, &data, pos, nearest, random, picked_here,
            ) {
                continue;
            }
            PASSED_VALIDITY.fetch_add(1, Ordering::Relaxed);
            if server.level(level_id).world.chunk(cp).is_none() {
                continue;
            }
            if !state.can_spawn(data.type_id, pos, server.level(level_id)) {
                continue;
            }
            PASSED_CHARGE.fetch_add(1, Ordering::Relaxed);
            let feet = Vec3::new(xx, y_start as f64, zz);
            let type_name = data.type_name();
            let Some(eid) = mobs::summon_mob_raw(server, level_id, type_name, feet) else {
                // `getMobForSpawn` returned null: the type has no model in
                // this build (`MobData::new`) — vanilla would have failed the
                // same way for an unregistered type.
                note_inert_type(data.type_id);
                return;
            };
            // `mob.snapTo(xx, yStart, zz, random.nextFloat() * 360.0F, 0.0F)`
            // — M0 keeps yaw on the entity row, so the draw still happens.
            let _yaw = random.next_float() * 360.0;
            if !is_valid_position_for_mob(server, level_id, eid, data.type_id, nearest) {
                // Vanilla creates the mob, snaps it and only then calls
                // `addFreshEntityWithPassengers` — a rejected position leaves
                // no entity behind, so the probe entity is removed here.
                server.remove_entity(eid);
                continue;
            }
            let difficulty = difficulty_instance(server, level_id, pos);
            server.level_mut(level_id).world_ticks.random = *random;
            group_data = finalize_spawn(server, eid, &difficulty, group_data);
            *random = server.level(level_id).world_ticks.random;
            cluster_size += 1;
            group_size += 1;
            #[cfg(feature = "fleet-profile")]
            {
                prof_counts.accepted += 1;
            }
            state.after_spawn_with_proximity(
                data.type_id,
                pos,
                server.level(level_id),
                players,
                Some(proximity),
            );
            if cluster_size >= max_spawn_cluster_size(data.type_id) || cluster_size >= max_spawns {
                return;
            }
            if is_max_group_size_reached(server, eid, data.type_id, group_size) {
                break;
            }
        }
    }
}

/// `NaturalSpawner.isRightDistanceToPlayerAndSpawnPoint`
/// (`NaturalSpawner`).
fn is_right_distance_to_player_and_spawn_point<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    chunk: ChunkPos,
    pos: BlockPos,
    nearest_player_distance_sqr: f64,
) -> bool {
    if nearest_player_distance_sqr <= MIN_SPAWN_DISTANCE_SQR {
        return false;
    }
    // `respawnData.dimension() == level.dimension() && respawnData.pos()
    // .closerToCenterThan(…, 24.0)` (`NaturalSpawner`): the
    // server-wide respawn point only keeps spawns away in its own level. Ours
    // is the overworld's `level.dat` spawn (`Server.spawn_block`; this port
    // has no respawn dimension, `/setworldspawn` always writes the
    // overworld's), so other levels skip the check.
    if level_id == LevelId::OVERWORLD {
        let spawn = server.host_spawn_block();
        // `Vec3i.distToCenterSqr` (`Vec3i`): the respawn block's
        // centre, x/y/z + 0.5, against `(x + 0.5, y, z + 0.5)`.
        let dx = spawn.x as f64 + 0.5 - (pos.x as f64 + 0.5);
        let dy = spawn.y as f64 + 0.5 - pos.y as f64;
        let dz = spawn.z as f64 + 0.5 - (pos.z as f64 + 0.5);
        if dx * dx + dy * dy + dz * dz < MIN_SPAWN_DISTANCE_SQR {
            return false;
        }
    }
    let pos_chunk = chunk_of(pos);
    pos_chunk == chunk || can_spawn_entities_in_chunk(server, level_id, pos_chunk)
}

/// `NaturalSpawner.getRandomSpawnMobAt` (`NaturalSpawner`).
fn get_random_spawn_mob_at<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    category: MobCategory,
    pos: BlockPos,
    random: &mut LegacyRandomSource,
) -> Option<SpawnerData> {
    // `mobCategory == WATER_AMBIENT && biome.is(REDUCED_WATER_AMBIENT_SPAWNS)
    // && random.nextFloat() < 0.98F` (`NaturalSpawner`).
    if category == MobCategory::WaterAmbient
        && biome_is_host(server, level_id, pos, "minecraft:reduced_water_ambient_spawns")
        && random.next_float() < 0.98
    {
        return None;
    }
    // `mobsAt(...).getRandom(random)` (`NaturalSpawner`): one
    // `nextInt(totalWeight)` over the fortress list, a structure override list
    // or the biome's — and none at all for an empty list.
    weighted_random(spawn_candidates_at_host(server, level_id, category, pos), random).copied()
}

/// `NaturalSpawner.isValidSpawnPostitionForType` (`NaturalSpawner`).
#[allow(clippy::too_many_arguments)]
fn is_valid_spawn_position_for_type(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    expected_category: MobCategory,
    data: &SpawnerData,
    pos: BlockPos,
    nearest_player_distance_sqr: f64,
    random: &mut LegacyRandomSource,
    skip_same_pos_pick: bool,
) -> bool {
    match is_valid_spawn_position_for_type_stage(
        server,
        level_id,
        expected_category,
        data,
        pos,
        nearest_player_distance_sqr,
        random,
        skip_same_pos_pick,
    ) {
        Ok(()) => true,
        Err(stage) => {
            VALIDITY_FAILS[stage].fetch_add(1, Ordering::Relaxed);
            false
        }
    }
}

/// Pure, counter-free core of [`is_valid_spawn_position_for_type`] returning
/// `Err(stage_idx)` on rejection so parallel batches accumulate stats locally.
#[allow(clippy::too_many_arguments)]
fn is_valid_spawn_position_for_type_stage<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    expected_category: MobCategory,
    data: &SpawnerData,
    pos: BlockPos,
    nearest_player_distance_sqr: f64,
    random: &mut LegacyRandomSource,
    skip_same_pos_pick: bool,
) -> Result<(), usize> {
    let type_id = data.type_id;
    let rec = EntityType(type_id).record();
    let Some(category) = category_of_type(type_id) else {
        return Err(0);
    };
    if category == MobCategory::Misc {
        return Err(0);
    }
    if !rec.can_spawn_far_from_player {
        let d = server
            .host_despawn_ranges(level_id)
            .hard_distance(category.name(), category.despawn_distance() as f64);
        if nearest_player_distance_sqr > d * d {
            return Err(1);
        }
    }
    if !rec.can_summon {
        return Err(2);
    }
    if !(skip_same_pos_pick && category == expected_category)
        && !can_spawn_mob_at(server, level_id, category, data, pos)
    {
        return Err(3);
    }
    if !is_spawn_position_ok_host(server, level_id, type_id, pos) {
        return Err(4);
    }
    if !check_spawn_rules(server, level_id, type_id, pos, random, SpawnReason::Natural) {
        return Err(5);
    }
    if no_collision_in_world(
        &server.host_level(level_id).world,
        spawn_aabb(type_id, pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5),
    ) {
        Ok(())
    } else {
        Err(6)
    }
}

/// `NaturalSpawner.canSpawnMobAt` (`NaturalSpawner`): the list
/// `mobsAt` answers with must contain the picked entry. Vanilla re-reads the
/// structure lookups here, which is why the test repeats them rather than
/// caching the pick's list.
fn can_spawn_mob_at<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    category: MobCategory,
    data: &SpawnerData,
    pos: BlockPos,
) -> bool {
    spawn_candidates_at_host(server, level_id, category, pos)
        .iter()
        .any(|e| e == data)
}

/// `NaturalSpawner.mobsAt` (`NaturalSpawner`): the weighted list
/// the spawner picks from at `pos` —
/// `isInNetherFortressBounds(pos, level, category, structureManager)
/// ? FORTRESS_ENEMIES : generator.getMobsAt(biome, structureManager, category, pos)`.
///
/// Borrowed from the level's structure registry (the embedded tables or the
/// world's datapack overlay), so the spawner's pick costs no allocation: the
/// list it reads is the one the registry owns.
pub fn spawn_candidates_at<'s>(
    server: &'s beichen_state::ServerState,
    level_id: LevelId,
    category: MobCategory,
    pos: BlockPos,
) -> &'s [SpawnerData] {
    spawn_candidates_at_host(server, level_id, category, pos)
}

fn spawn_candidates_at_host<'s, H: SpawnHost + ?Sized>(
    server: &'s H,
    level_id: LevelId,
    category: MobCategory,
    pos: BlockPos,
) -> &'s [SpawnerData] {
    if is_in_nether_fortress_bounds(server, level_id, category, pos) {
        // `? NetherFortressStructure.FORTRESS_ENEMIES`
        // (`NaturalSpawner`).
        return mc_worldgen::structure::structures::nether_fortress::fortress_enemies();
    }
    let level = server.host_level(level_id);
    let biome = full_resolution_biome_at(level, pos);
    match level.world.generator.as_ref() {
        // `generator.getMobsAt(biome, structureManager, mobCategory, pos)`.
        Some(generator) => mc_worldgen::chunkgen::mobs_at::get_mobs_at(
            &generator.cache,
            Some(&level.worldgen_data),
            biome,
            category,
            pos,
        ),
        // No generator pool (`[world] source = "region"` without
        // `generate_missing`): there are no structure starts, so
        // `getMobsAt`'s biome fallback is the whole answer.
        None => mob_spawns_for_biome(biome).mobs(category),
    }
}

/// `NaturalSpawner.isInNetherFortressBounds`
/// (`NaturalSpawner`):
/// `category == MONSTER && level.getBlockState(pos.below()).is(NETHER_BRICKS)
/// && structureManager.getStructureAt(pos, FORTRESS).isValid()`.
///
/// The block test is the cheap half and short-circuits first, exactly as
/// vanilla's `&&` does, so the structure lookup (a chunk-reference map hit and
/// one start lock) runs only on nether-brick floors of monster checks — the
/// nether's own floors, never the overworld's.
fn is_in_nether_fortress_bounds<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    category: MobCategory,
    pos: BlockPos,
) -> bool {
    if category != MobCategory::Monster {
        return false;
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let level = server.host_level(level_id);
    let below_state = level.world.block_state(below);
    if spawn_block_flags(below_state) & SBF_NETHER_BRICKS == 0 {
        return false;
    }
    // `structureManager.registryAccess().lookupOrThrow(Registries.STRUCTURE)
    // .getValue(BuiltinStructures.FORTRESS)` — the registry always holds the
    // fortress, so vanilla's `fortress == null` never fires here.
    match level.world.generator.as_ref() {
        Some(generator) => {
            mc_worldgen::chunkgen::mobs_at::structure_at(&generator.cache, pos, "minecraft:fortress")
        }
        None => false,
    }
}

/// Cached worker variant of [`is_right_distance_to_player_and_spawn_point`].
#[inline]
fn is_right_distance_to_player_and_spawn_point_cached(
    env: &SpawnEnv<'_>,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    et_cache: &mut [(ChunkPos, bool); 4],
    et_cursor: &mut usize,
    level_id: LevelId,
    chunk: ChunkPos,
    pos: BlockPos,
    nearest_player_distance_sqr: f64,
) -> bool {
    if nearest_player_distance_sqr <= MIN_SPAWN_DISTANCE_SQR {
        return false;
    }
    if level_id == LevelId::OVERWORLD {
        let spawn = env.spawn_block;
        let dx = spawn.x as f64 + 0.5 - (pos.x as f64 + 0.5);
        let dy = spawn.y as f64 + 0.5 - pos.y as f64;
        let dz = spawn.z as f64 + 0.5 - (pos.z as f64 + 0.5);
        if dx * dx + dy * dy + dz * dz < MIN_SPAWN_DISTANCE_SQR {
            return false;
        }
    }
    let pos_chunk = chunk_of(pos);
    if pos_chunk == chunk {
        return true;
    }
    for &(c, ok) in et_cache.iter() {
        if c == pos_chunk {
            return ok;
        }
    }
    let cx = pos_chunk.x << 4;
    let cz = pos_chunk.z << 4;
    let ok = env.level.border.is_within(BlockPos::new(cx, 0, cz))
        && env.level.border.is_within(BlockPos::new(cx + 15, 0, cz + 15))
        && env.level.world.is_entity_ticking(pos_chunk)
        && cached.chunk(pos_chunk).is_some_and(|lc| lc.is_ticking());
    et_cache[*et_cursor & 3] = (pos_chunk, ok);
    *et_cursor = et_cursor.wrapping_add(1);
    ok
}

#[inline]
pub(crate) fn chunk_biome_at(chunk: &mc_world::Chunk, pos: BlockPos) -> Option<u16> {
    let idx = chunk.section_index(pos.y)?;
    let Some(section) = chunk.sections.get(idx)?.as_ref() else {
        return Some(mc_world::biome_plains());
    };
    Some(section.biomes.get(
        (pos.x & 15) as usize,
        (pos.y & 15) as usize,
        (pos.z & 15) as usize,
    ))
}

#[inline]
fn biome_at_cached(
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    pos: BlockPos,
) -> u16 {
    let cp = chunk_of(pos);
    let chunk = if cp == home_cp {
        Some(home_chunk)
    } else {
        cached.chunk(cp).map(|lc| &lc.chunk)
    };
    chunk
        .and_then(|c| chunk_biome_at(c, pos))
        .unwrap_or_else(plains_biome)
}

const BIOME_TAG_REDUCED_WATER_AMBIENT: u8 = 1 << 0;
const BIOME_TAG_SURFACE_SLIME: u8 = 1 << 1;
const BIOME_TAG_MORE_DROWNED: u8 = 1 << 2;

static BIOME_SPAWN_TAGS: LazyLock<Box<[u8]>> = LazyLock::new(|| {
    let mut max_id = 0usize;
    let tags = [
        ("minecraft:reduced_water_ambient_spawns", BIOME_TAG_REDUCED_WATER_AMBIENT),
        ("minecraft:allows_surface_slime_spawns", BIOME_TAG_SURFACE_SLIME),
        ("minecraft:more_frequent_drowned_spawns", BIOME_TAG_MORE_DROWNED),
    ];
    for (tag, _) in tags {
        if let Some(ids) = mc_data::tags::sorted("minecraft:worldgen/biome", tag) {
            if let Some(&last) = ids.last() {
                max_id = max_id.max(last as usize + 1);
            }
        }
    }
    let mut table = vec![0u8; max_id.max(256)];
    for (tag, bit) in tags {
        if let Some(ids) = mc_data::tags::sorted("minecraft:worldgen/biome", tag) {
            for &id in ids {
                table[id as usize] |= bit;
            }
        }
    }
    table.into_boxed_slice()
});

#[inline]
fn biome_has_spawn_tag_cached(
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    pos: BlockPos,
    bit: u8,
) -> bool {
    let biome = biome_at_cached(cached, home_cp, home_chunk, pos) as usize;
    BIOME_SPAWN_TAGS.get(biome).is_some_and(|&f| f & bit != 0)
}

#[inline]
fn spawn_candidates_at_cached<'s>(
    env: &'s SpawnEnv<'s>,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    zoom_memo: &mut mc_worldgen::biome_manager::ZoomFiddleMemo,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    category: MobCategory,
    pos: BlockPos,
) -> &'s [SpawnerData] {
    if env.has_structure_starts {
        if let Some(generator) = env.level.world.generator.as_ref() {
            if category == MobCategory::Monster {
                let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
                let below_state = if chunk_of(below) == home_cp {
                    home_chunk.get_block(below)
                } else {
                    cached.block_state(below)
                };
                if spawn_block_flags(below_state) & SBF_NETHER_BRICKS != 0
                    && mc_worldgen::chunkgen::mobs_at::structure_at(
                        &generator.cache,
                        pos,
                        "minecraft:fortress",
                    )
                {
                    return mc_worldgen::structure::structures::nether_fortress::fortress_enemies();
                }
            }
            let biome = full_resolution_biome_cached_home(
                env.level,
                cached,
                zoom_memo,
                home_cp,
                home_chunk,
                pos,
                env.biome_seed,
            );
            return mc_worldgen::chunkgen::mobs_at::get_mobs_at(
                &generator.cache,
                Some(&env.level.worldgen_data),
                biome,
                category,
                pos,
            );
        }
    }
    let biome = full_resolution_biome_cached_home(
        env.level,
        cached,
        zoom_memo,
        home_cp,
        home_chunk,
        pos,
        env.biome_seed,
    );
    mob_spawns_for_biome(biome).mobs(category)
}

#[inline]
fn get_random_spawn_mob_at_cached(
    env: &SpawnEnv<'_>,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    zoom_memo: &mut mc_worldgen::biome_manager::ZoomFiddleMemo,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    category: MobCategory,
    pos: BlockPos,
    random: &mut LegacyRandomSource,
) -> Option<SpawnerData> {
    if category == MobCategory::WaterAmbient
        && biome_has_spawn_tag_cached(
            cached,
            home_cp,
            home_chunk,
            pos,
            BIOME_TAG_REDUCED_WATER_AMBIENT,
        )
        && random.next_float() < 0.98
    {
        return None;
    }
    weighted_random(
        spawn_candidates_at_cached(env, cached, zoom_memo, home_cp, home_chunk, category, pos),
        random,
    )
    .copied()
}

#[allow(clippy::too_many_arguments)]
fn is_valid_spawn_position_for_type_cached(
    env: &SpawnEnv<'_>,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    zoom_memo: &mut mc_worldgen::biome_manager::ZoomFiddleMemo,
    level_id: LevelId,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    home_sec_y: Option<&mc_world::section::Section>,
    home_sec_below: Option<&mc_world::section::Section>,
    expected_category: MobCategory,
    data: &SpawnerData,
    pos: BlockPos,
    nearest_player_distance_sqr: f64,
    random: &mut LegacyRandomSource,
    skip_same_pos_pick: bool,
) -> Result<(), usize> {
    let type_id = data.type_id;
    let Some(category) = category_of_type(type_id) else {
        return Err(0);
    };
    if category == MobCategory::Misc {
        return Err(0);
    }
    let meta = entity_spawn_meta(type_id);
    if !meta.can_spawn_far && nearest_player_distance_sqr > env.hard_despawn_dist_sq[category.index()]
    {
        return Err(1);
    }
    if !meta.can_summon {
        return Err(2);
    }
    // Check cheap block placement BEFORE the expensive biome-zoom + structure
    // lookup (`spawn_candidates_at_cached`). Neither draws RNG or mutates state,
    // and placement rejects ~63% of candidates vs ~0.1% for biome-list mismatch.
    let placement_data = placement_of(type_id);
    let pos_cp = chunk_of(pos);
    let in_home = pos_cp == home_cp;
    let pos_chunk = if in_home {
        Some(home_chunk)
    } else {
        cached.chunk(pos_cp).map(|lc| &lc.chunk)
    };
    let mut cached_below: Option<BlockState> = None;
    let mut valid_spawn_below_checked = false;
    match placement_data.placement {
        Placement::NoRestrictions => {}
        Placement::InWater => {
            if !env.level.border.is_within(pos) {
                return Err(4);
            }
            let sec_y = if in_home {
                home_sec_y
            } else {
                pos_chunk.and_then(|c| c.section_index(pos.y).and_then(|i| c.sections[i].as_deref()))
            };
            // Section-level O(1) dry-section fast reject: if the section has 0 fluid
            // blocks, no cell in it can be waterlogged (zero BitStorage DRAM reads).
            let Some(sec_y) = sec_y else {
                return Err(4);
            };
            if sec_y.fluid_count == 0 {
                return Err(4);
            }
            let st = sec_y.get_block(
                (pos.x & 15) as usize,
                (pos.y & 15) as usize,
                (pos.z & 15) as usize,
            );
            if !st.physics().waterlogged {
                return Err(4);
            }
            let above = if (pos.y + 1) >> 4 == pos.y >> 4 {
                sec_y.get_block(
                    (pos.x & 15) as usize,
                    ((pos.y + 1) & 15) as usize,
                    (pos.z & 15) as usize,
                )
            } else {
                pos_chunk
                    .map(|c| c.get_block(BlockPos::new(pos.x, pos.y + 1, pos.z)))
                    .unwrap_or(BlockState::AIR)
            };
            if above.physics().is_redstone_conductor {
                return Err(4);
            }
        }
        Placement::InLava => {
            if !env.level.border.is_within(pos) {
                return Err(4);
            }
            let sec_y = if in_home {
                home_sec_y
            } else {
                pos_chunk.and_then(|c| c.section_index(pos.y).and_then(|i| c.sections[i].as_deref()))
            };
            let Some(sec_y) = sec_y else {
                return Err(4);
            };
            if sec_y.fluid_count == 0 {
                return Err(4);
            }
            let st = sec_y.get_block(
                (pos.x & 15) as usize,
                (pos.y & 15) as usize,
                (pos.z & 15) as usize,
            );
            let fluid = st.physics().fluid_type;
            if !(fluid == lava_fluid_id() || fluid == flowing_lava_fluid_id()) {
                return Err(4);
            }
        }
        Placement::OnGround => {
            if !env.level.border.is_within(pos) {
                return Err(4);
            }
            let sec_below = if in_home {
                home_sec_below
            } else {
                pos_chunk.and_then(|c| {
                    c.section_index(pos.y - 1)
                        .and_then(|i| c.sections[i].as_deref())
                })
            };
            // Section-level O(1) empty-section fast reject: an all-air section below
            // can never hold a valid spawn floor block.
            let Some(sec_below) = sec_below else {
                return Err(4);
            };
            if sec_below.non_empty_block_count == 0 {
                return Err(4);
            }
            let lx = (pos.x & 15) as usize;
            let lz = (pos.z & 15) as usize;
            let below_state = sec_below.get_block(lx, ((pos.y - 1) & 15) as usize, lz);
            if !is_valid_spawn_block_fast(below_state, type_id) {
                return Err(4);
            }
            let sec_y = if in_home {
                home_sec_y
            } else if (pos.y >> 4) == ((pos.y - 1) >> 4) {
                Some(sec_below)
            } else {
                pos_chunk.and_then(|c| c.section_index(pos.y).and_then(|i| c.sections[i].as_deref()))
            };
            let at_state = match sec_y {
                Some(sec) if sec.non_empty_block_count > 0 => {
                    sec.get_block(lx, (pos.y & 15) as usize, lz)
                }
                _ => BlockState::AIR,
            };
            if !is_valid_empty_spawn_state(at_state, type_id) {
                return Err(4);
            }
            let above_state = if (pos.y + 1) >> 4 == pos.y >> 4 {
                match sec_y {
                    Some(sec) if sec.non_empty_block_count > 0 => {
                        sec.get_block(lx, ((pos.y + 1) & 15) as usize, lz)
                    }
                    _ => BlockState::AIR,
                }
            } else {
                pos_chunk
                    .map(|c| c.get_block(BlockPos::new(pos.x, pos.y + 1, pos.z)))
                    .unwrap_or(BlockState::AIR)
            };
            if !is_valid_empty_spawn_state(above_state, type_id) {
                return Err(4);
            }
            cached_below = Some(below_state);
            valid_spawn_below_checked = true;
        }
    }
    if !(skip_same_pos_pick && category == expected_category)
        && !spawn_candidates_at_cached(env, cached, zoom_memo, home_cp, home_chunk, category, pos)
            .iter()
            .any(|e| e == data)
    {
        return Err(3);
    }
    if !check_spawn_rules_cached(
        env,
        cached,
        level_id,
        home_cp,
        home_chunk,
        pos_chunk,
        type_id,
        meta,
        placement_data.rule,
        pos,
        cached_below,
        valid_spawn_below_checked,
        random,
    ) {
        return Err(5);
    }
    let aabb = spawn_aabb(type_id, pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
    if !mc_physics::box_collides(aabb, cached, &[], None) {
        Ok(())
    } else {
        Err(6)
    }
}

#[allow(clippy::too_many_arguments)]
fn check_spawn_rules_cached(
    env: &SpawnEnv<'_>,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    level_id: LevelId,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    pos_chunk: Option<&mc_world::Chunk>,
    type_id: u16,
    meta: EntitySpawnMeta,
    rule: SpawnRule,
    pos: BlockPos,
    cached_below: Option<BlockState>,
    valid_spawn_below_checked: bool,
    random: &mut LegacyRandomSource,
) -> bool {
    if !meta.allowed_in_peaceful && env.peaceful {
        return false;
    }
    let level = env.level;
    let get_below = || {
        cached_below.unwrap_or_else(|| {
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            pos_chunk.map(|c| c.get_block(below)).unwrap_or(BlockState::AIR)
        })
    };
    let check_mob_below = || {
        valid_spawn_below_checked || is_valid_spawn_block_fast(get_below(), type_id)
    };
    let light_pair = || match pos_chunk {
        Some(chunk) => chunk_light_pair_fast(&level.world, chunk, pos),
        None => (
            beichen_world::blocks::misc::sky_light_of(&level.world, pos),
            beichen_world::blocks::misc::block_light_of(&level.world, pos),
        ),
    };
    let dark_enough = |random: &mut LegacyRandomSource| {
        let (sky, block) = light_pair();
        dark_enough_to_spawn(
            &level.spec,
            sky,
            block,
            env.weather_thunder,
            env.sky_darken,
            |darkening| block.max(sky - darkening),
            random,
        )
    };
    match rule {
        SpawnRule::Mob => check_mob_below(),
        SpawnRule::Monster => dark_enough(random) && check_mob_below(),
        SpawnRule::AnyLightMonster => check_mob_below(),
        SpawnRule::SurfaceMonster => {
            dark_enough(random)
                && check_mob_below()
                && pos_chunk.is_some_and(|c| {
                    chunk_first_available(c, heightmaps::MOTION_BLOCKING, pos.x, pos.z) <= pos.y
                })
        }
        SpawnRule::Animal => {
            (spawn_block_flags(get_below()) & SBF_ANIMALS_SPAWNABLE_ON != 0) && {
                let (sky, block) = light_pair();
                block.max(sky) > 8
            }
        }
        SpawnRule::Ocelot => random.next_int_bound(3) != 0,
        SpawnRule::Bat => {
            let below_surf = pos_chunk.is_some_and(|c| {
                pos.y < chunk_first_available(c, heightmaps::WORLD_SURFACE, pos.x, pos.z)
            });
            if !below_surf || random.next_boolean() {
                return false;
            }
            let (sky, block) = light_pair();
            if block.max(sky - env.sky_darken) > random.next_int_bound(4) {
                return false;
            }
            (spawn_block_flags(get_below()) & SBF_BATS_SPAWNABLE_ON != 0) && check_mob_below()
        }
        SpawnRule::Slime => {
            if env.peaceful {
                return false;
            }
            if biome_has_spawn_tag_cached(
                cached,
                home_cp,
                home_chunk,
                pos,
                BIOME_TAG_SURFACE_SLIME,
            ) && pos.y > 50
                && pos.y < 70
            {
                let chance = if level_id == LevelId::OVERWORLD {
                    beichen_world::environment::timeline_float(
                        "minecraft:moon",
                        "gameplay/surface_slime_spawn_chance",
                        env.overworld_clock,
                        0.0,
                    )
                } else {
                    0.0
                };
                if random.next_float() < chance {
                    let (sky, block) = light_pair();
                    if block.max(sky - env.sky_darken) <= random.next_int_bound(8) {
                        return check_mob_below();
                    }
                }
            }
            let seed = level.world.level_dat.seed;
            let is_slime = slime_chunk(seed, chunk_of(pos));
            if random.next_int_bound(10) == 0 && is_slime && pos.y < 40 {
                return check_mob_below();
            }
            false
        }
        SpawnRule::Drowned => {
            let water_below = mc_ai::world::is_water_fluid(get_below().physics().fluid_type);
            if !water_below {
                return false;
            }
            let can_monster_spawn = !env.peaceful
                && dark_enough(random)
                && mc_ai::world::is_water_fluid(
                    pos_chunk
                        .map(|c| c.get_block(pos))
                        .unwrap_or(BlockState::AIR)
                        .physics()
                        .fluid_type,
                );
            if biome_has_spawn_tag_cached(
                cached,
                home_cp,
                home_chunk,
                pos,
                BIOME_TAG_MORE_DROWNED,
            ) {
                random.next_int_bound(15) == 0 && can_monster_spawn
            } else {
                let sea_level = level.spec.sea_level;
                random.next_int_bound(40) == 0 && pos.y < sea_level - 5 && can_monster_spawn
            }
        }
        SpawnRule::Ghast => !env.peaceful && random.next_int_bound(20) == 0 && check_mob_below(),
        SpawnRule::NotNetherWart => spawn_block_flags(get_below()) & SBF_NETHER_WART_BLOCK == 0,
        SpawnRule::ZombifiedPiglin => {
            !env.peaceful && (spawn_block_flags(get_below()) & SBF_NETHER_WART_BLOCK == 0)
        }
        SpawnRule::MagmaCube => !env.peaceful,
        SpawnRule::Silverfish => {
            check_mob_below() && !player_within(env, level_id, pos, 5.0)
        }
    }
}

/// Distance-only half of [`is_valid_position_for_mob`] used in parallel join where
/// `mob_instance_check_spawn_rules` and `check_spawn_obstruction` already passed.
fn is_valid_far_distance_for_mob(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    eid: i32,
    type_id: u16,
    nearest_player_distance_sqr: f64,
) -> bool {
    let Some(e) = server.entity_of(eid) else {
        return false;
    };
    let category = category_of_type(type_id).unwrap_or(MobCategory::Misc);
    let d = server
        .host_despawn_ranges(level_id)
        .hard_distance(category.name(), category.despawn_distance() as f64);
    if nearest_player_distance_sqr <= d * d {
        return true;
    }
    let remove_when_far = match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => {
            mob.remove_when_far_away(e.tick_count(), nearest_player_distance_sqr, e.custom_name.is_some())
        }
        _ => false,
    };
    !remove_when_far
}

/// `NaturalSpawner.isValidPositionForMob` (`NaturalSpawner`).
fn is_valid_position_for_mob(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    eid: i32,
    type_id: u16,
    nearest_player_distance_sqr: f64,
) -> bool {
    let Some(e) = server.entity_of(eid) else {
        return false;
    };
    let category = category_of_type(type_id).unwrap_or(MobCategory::Misc);
    let d = server
        .host_despawn_ranges(level_id)
        .hard_distance(category.name(), category.despawn_distance() as f64);
    let remove_when_far = match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => {
            mob.remove_when_far_away(e.tick_count(), nearest_player_distance_sqr, e.custom_name.is_some())
        }
        _ => false,
    };
    if nearest_player_distance_sqr > d * d && remove_when_far {
        return false;
    }
    // `mob.checkSpawnRules(level, NATURAL) && mob.checkSpawnObstruction(level)` (`NaturalSpawner`): the
    // instance walk-target half first (`PathfinderMob.checkSpawnRules`), then the obstruction box, built from the
    // entity's feet (`NonPlayerEntity.pos` is the centre).
    let feet = e.feet_pos();
    let block = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    mob_instance_check_spawn_rules(server, level_id, type_id, block)
        && check_spawn_obstruction(server, level_id, type_id, feet)
}

/// `Mob.checkSpawnObstruction` (`Mob`):
/// `!level.containsAnyLiquid(box) && level.isUnobstructed(mob)`, plus the per-type
/// overrides that narrow it (`Ocelot.checkSpawnObstruction`,
/// `animal/feline/Ocelot`).
///
/// Public for the testkit (the `_pub` convention of `data_cmds::count_matching_pub`); the
/// spawner drivers call it directly.
pub fn check_spawn_obstruction(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    pos: Vec3,
) -> bool {
    check_spawn_obstruction_host(server, level_id, type_id, pos)
}

fn check_spawn_obstruction_host<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    type_id: u16,
    pos: Vec3,
) -> bool {
    let level = server.host_level(level_id);
    let cached = beichen_world::state::CachedWorld4x4::new(&level.world);
    check_spawn_obstruction_with_cached(level, &cached, type_id, pos, false)
}

fn check_spawn_obstruction_cached(
    env: &SpawnEnv<'_>,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    type_id: u16,
    pos: Vec3,
    collision_already_checked: bool,
) -> bool {
    check_spawn_obstruction_with_cached(env.level, cached, type_id, pos, collision_already_checked)
}

fn check_spawn_obstruction_with_cached(
    level: &Level,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    type_id: u16,
    pos: Vec3,
    collision_already_checked: bool,
) -> bool {
    let meta = entity_spawn_meta(type_id);
    let box_ = entity_aabb(type_id, pos);
    let liquid_test = meta.obstruction_mode != OBSTRUCTION_COLLISION_ONLY;
    let collision_test = !collision_already_checked && meta.obstruction_mode != OBSTRUCTION_LIQUID_ONLY;
    if (liquid_test && contains_any_liquid_cached(cached, box_))
        || (collision_test && mc_physics::box_collides(box_, cached, &[], None))
    {
        return false;
    }
    if meta.is_ocelot {
        // `Ocelot.checkSpawnObstruction` (`animal/feline/Ocelot`): above sea
        // level, and the block BELOW is a grass block or leaves (`#leaves`).
        if (pos.y.floor() as i32) < level.spec.sea_level {
            return false;
        }
        let below = BlockPos::new(
            pos.x.floor() as i32,
            pos.y.floor() as i32 - 1,
            pos.z.floor() as i32,
        );
        let flags = spawn_block_flags(cached.block_state(below));
        if flags & (SBF_GRASS_BLOCK | SBF_LEAVES_TAG) == 0 {
            return false;
        }
    }
    true
}

/// `Level.containsAnyLiquid(AABB)`.
pub fn contains_any_liquid(server: &beichen_state::ServerState, level_id: LevelId, box_: Aabb) -> bool {
    contains_any_liquid_in_world(&server.level(level_id).world, box_)
}

fn contains_any_liquid_in_world(world: &World, box_: Aabb) -> bool {
    let cached = beichen_world::state::CachedWorld4x4::new(world);
    contains_any_liquid_cached(&cached, box_)
}

#[inline]
fn contains_any_liquid_cached(cached: &beichen_world::state::CachedWorld4x4<'_>, box_: Aabb) -> bool {
    let min = BlockPos::new(
        box_.min_x.floor() as i32,
        box_.min_y.floor() as i32,
        box_.min_z.floor() as i32,
    );
    let max = BlockPos::new(
        box_.max_x.floor() as i32,
        box_.max_y.floor() as i32,
        box_.max_z.floor() as i32,
    );
    for x in min.x..=max.x {
        for y in min.y..=max.y {
            for z in min.z..=max.z {
                if cached.block_state(BlockPos::new(x, y, z)).physics().has_fluid {
                    return true;
                }
            }
        }
    }
    false
}

/// The REINFORCEMENT spawn checks for a zombie-family summon (`Zombie`): `isSpawnPositionOk`, then
/// `SpawnPlacements.checkSpawnRules(type, level, REINFORCEMENT, pos, level.getRandom())`, then
/// `isUnobstructed && noCollision && (canSpawnInLiquids || !containsAnyLiquid)`.
///
/// `checkSpawnRules` is `Monster.checkMonsterSpawnRules` for these types: `isDarkEnoughToSpawn` runs for every reason
/// except `TRIAL_SPAWNER` (`Monster`, `EntitySpawnReason`), so a reinforcement needs the light
/// too. The dark roll draws from the level stream, which is written back here. The obstruction is the port's
/// `no_collision`, the same approximation as [`check_spawn_obstruction`]. Only Drowned can spawn in liquids
/// (`Drowned`); Zombie's default is false (`Zombie`).
pub fn reinforcement_spot_ok(server: &mut beichen_state::ServerState, level_id: LevelId, type_name: &str, feet: Vec3) -> bool {
    let Some(type_id) = mc_data::registry::protocol_id("minecraft:entity_type", type_name).map(|id| id as u16) else {
        return false;
    };
    let pos = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    if !is_spawn_position_ok(server, level_id, type_id, pos) {
        return false;
    }
    if !EntityType(type_id).record().allowed_in_peaceful && difficulty_is_peaceful(server) {
        return false;
    }
    let mut random = server.level(level_id).world_ticks.random;
    let dark = is_dark_enough_to_spawn(server, level_id, pos, &mut random);
    server.level_mut(level_id).world_ticks.random = random;
    if !dark || !check_mob_spawn_rules(server, level_id, type_id, pos) {
        return false;
    }
    let aabb = spawn_aabb(type_id, feet.x, feet.y, feet.z);
    if !no_collision(server, level_id, aabb) {
        return false;
    }
    type_name == "minecraft:drowned" || !contains_any_liquid(server, level_id, aabb)
}

/// `CollisionGetter.noCollision(AABB)` — via `mc_physics::box_collides`.
pub fn no_collision(server: &beichen_state::ServerState, level_id: LevelId, box_: Aabb) -> bool {
    no_collision_in_world(&server.level(level_id).world, box_)
}

/// [`no_collision`] over one level's world, for callers that hold a `LevelCtx` rather than the `Server`.
pub fn no_collision_in_world(world: &beichen_world::World, box_: Aabb) -> bool {
    let cached = beichen_world::state::CachedWorld4x4::new(world);
    !mc_physics::box_collides(box_, &cached, &[], None)
}

/// `EntityType.getSpawnAABB(x, y, z)` (`EntityType`).
pub fn spawn_aabb(type_id: u16, x: f64, y: f64, z: f64) -> Aabb {
    let rec = EntityType(type_id).record();
    let half_w = rec.width as f64 / 2.0;
    Aabb::new(
        x - half_w,
        y,
        z - half_w,
        x + half_w,
        y + rec.height as f64,
        z + half_w,
    )
}

/// `Entity.getBoundingBox()` for a spawned entity at `pos` (feet).
fn entity_aabb(type_id: u16, pos: Vec3) -> Aabb {
    spawn_aabb(type_id, pos.x, pos.y, pos.z)
}

/// The nearest non-spectator player's squared distance (brute-force reference
/// oracle for differential parity tests).
#[cfg(test)]
fn nearest_player_distance_sqr(
    players: &[PlayerSnapshot],
    x: f64,
    y: f64,
    z: f64,
) -> Option<f64> {
    let mut best: Option<f64> = None;
    for p in players {
        let dx = p.pos.x - x;
        let dy = p.pos.y - y;
        let dz = p.pos.z - z;
        let d = dx * dx + dy * dy + dz * dz;
        if best.map(|b| d < b).unwrap_or(true) {
            best = Some(d);
        }
    }
    best
}

/// `Level.getNearestPlayer(x, y, z, range, filterOutCreative = true)`
/// (`EntityGetter` with `EntitySelector.NO_CREATIVE_OR_SPECTATOR`):
/// whether a non-creative, non-spectator player of the level stands within
/// `range` of `pos` — the `Silverfish.checkSilverfishSpawnRules` gate.
fn player_within<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    pos: BlockPos,
    range: f64,
) -> bool {
    let range_sqr = range * range;
    server.host_players().values().any(|p| {
        p.level == level_id
            && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
            && p.gamemode != beichen_player::GAMEMODE_CREATIVE
            && {
                let dx = p.pos.x - (pos.x as f64 + 0.5);
                let dy = p.pos.y - (pos.y as f64 + 0.5);
                let dz = p.pos.z - (pos.z as f64 + 0.5);
                dx * dx + dy * dy + dz * dz < range_sqr
            }
    })
}

// ---------------------------------------------------------------------------
// Biome access
// ---------------------------------------------------------------------------

/// `Level.getBiome(pos)` — the chunk's stored biome (MC 26.4 block-resolution storage).
fn biome_at<H: SpawnHost + ?Sized>(server: &H, level_id: LevelId, pos: BlockPos) -> u16 {
    server
        .host_level(level_id)
        .world
        .biome_at(pos)
        .unwrap_or_else(plains_biome)
}

/// `Level.getBiome(pos)` as its registry name, for the biome-keyed villager
/// type lookups (`VillagerType.byBiome`).
pub fn biome_name_at(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> &'static str {
    mc_world::biome_name(biome_at(server, level_id, pos)).unwrap_or("minecraft:plains")
}

/// `ChunkAccess.getNoiseBiome(quartX, quartY, quartZ)`: samples the section's
/// 16×16×16 biome palette at the quart's origin block, falling back to plains
/// when the section is absent.
pub fn chunk_noise_biome(chunk: &mc_world::Chunk, qx: i32, qy: i32, qz: i32) -> u16 {
    let section_y = qy << 2;
    match chunk.section_index(section_y)
        .and_then(|i| chunk.sections.get(i))
        .and_then(|s| s.as_ref())
    {
        Some(section) => section.biomes.get(
            ((qx & 3) * 4) as usize,
            ((qy & 3) * 4) as usize,
            ((qz & 3) * 4) as usize,
        ),
        None => plains_biome(),
    }
}

/// `BiomeManager.getBiome(x, y, z)` (`BiomeManager`) over the
/// stored chunk biomes: the 3×3×3 quart zoom (`zoom_quart`), then
/// `LevelReader.getNoiseBiome` of the winning quart (`LevelReader`).
/// `EnvironmentAttributeSystem` reads this for `fullResolutionBiomes`
/// attributes such as `NATURAL_MOB_SPAWNS`
/// (`EnvironmentAttributeSystem`); the 26.2
/// `NaturalSpawner.getRoughBiome` read the unzoomed quart instead.
///
/// `LevelReader.getNoiseBiome` (`LevelReader`) picks the source: the stored chunk's
/// quart palette when the chunk at the quart's section is loaded, else the uncached noise source
/// `ServerLevel.getUncachedNoiseBiome` (`ServerLevel`), i.e. the level's biome source
/// through its climate sampler (`Level::uncached_noise_biome`).
pub fn full_resolution_biome_at(level: &beichen_state::level::Level, pos: BlockPos) -> u16 {
    let seed = mc_worldgen::biome_manager::obfuscate_seed(level.world.level_dat.seed);
    full_resolution_biome_with_seed(level, pos, seed)
}

fn full_resolution_biome_with_seed(level: &Level, pos: BlockPos, seed: i64) -> u16 {
    let (qx, qy, qz) = mc_worldgen::biome_manager::zoom_quart(seed, pos.x, pos.y, pos.z);
    match level.world.chunk(chunk_of(BlockPos::new(qx << 2, qy << 2, qz << 2))) {
        Some(lc) => chunk_noise_biome(&lc.chunk, qx, qy, qz),
        None => level.uncached_noise_biome(qx, qy, qz),
    }
}

#[inline]
fn uniform_section_biome_at_y(chunk: &mc_world::Chunk, y: i32) -> Option<u16> {
    let idx = chunk.section_index(y)?;
    match chunk.sections.get(idx).and_then(|s| s.as_deref()) {
        Some(sec) => sec.biomes.single_value(),
        None => Some(plains_biome()),
    }
}

#[inline]
fn full_resolution_biome_cached_home(
    level: &Level,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    zoom_memo: &mut mc_worldgen::biome_manager::ZoomFiddleMemo,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    pos: BlockPos,
    seed: i64,
) -> u16 {
    let lx = pos.x & 15;
    let lz = pos.z & 15;
    if (2..=13).contains(&lx) && (2..=13).contains(&lz) {
        let cp = chunk_of(pos);
        let chunk_opt = if cp == home_cp {
            Some(home_chunk)
        } else {
            cached.chunk(cp).map(|lc| &lc.chunk)
        };
        if let Some(chunk) = chunk_opt {
            let qy_lo = (pos.y - 2) >> 2;
            let qy_hi = qy_lo + 1;
            let y_lo = qy_lo << 2;
            let y_hi = qy_hi << 2;
            if let Some(b0) = uniform_section_biome_at_y(chunk, y_lo) {
                if (y_lo >> 4) == (y_hi >> 4) {
                    return b0;
                }
                if uniform_section_biome_at_y(chunk, y_hi) == Some(b0) {
                    return b0;
                }
            }
        }
    }
    let (qx, qy, qz) = mc_worldgen::biome_manager::zoom_quart_memo(zoom_memo, seed, pos.x, pos.y, pos.z);
    let qcp = ChunkPos::new(qx >> 2, qz >> 2);
    if qcp == home_cp {
        return chunk_noise_biome(home_chunk, qx, qy, qz);
    }
    match cached.chunk(qcp) {
        Some(lc) => chunk_noise_biome(&lc.chunk, qx, qy, qz),
        None => level.uncached_noise_biome(qx, qy, qz),
    }
}

#[inline]
fn full_resolution_biome_cached(
    level: &Level,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    zoom_memo: &mut mc_worldgen::biome_manager::ZoomFiddleMemo,
    pos: BlockPos,
    seed: i64,
) -> u16 {
    // Interior uniform-biome fast path: for `(pos.x & 15) in 2..=13` and
    // `(pos.z & 15) in 2..=13`, all 8 Voronoi corners `(parent..=parent+1)` lie
    // strictly inside `chunk_of(pos)`. If the 1 or 2 vertical sections spanned
    // by `qy_lo..=qy_hi` share a single uniform biome, that biome is provably
    // the exact zoomed result without evaluating 8 corner fiddles.
    let lx = pos.x & 15;
    let lz = pos.z & 15;
    if (2..=13).contains(&lx) && (2..=13).contains(&lz) {
        if let Some(lc) = cached.chunk(chunk_of(pos)) {
            let chunk = &lc.chunk;
            let qy_lo = (pos.y - 2) >> 2;
            let qy_hi = qy_lo + 1;
            let y_lo = qy_lo << 2;
            let y_hi = qy_hi << 2;
            if let Some(b0) = uniform_section_biome_at_y(chunk, y_lo) {
                if (y_lo >> 4) == (y_hi >> 4) {
                    return b0;
                }
                if uniform_section_biome_at_y(chunk, y_hi) == Some(b0) {
                    return b0;
                }
            }
        }
    }
    let (qx, qy, qz) = mc_worldgen::biome_manager::zoom_quart_memo(zoom_memo, seed, pos.x, pos.y, pos.z);
    let qcp = ChunkPos::new(qx >> 2, qz >> 2);
    match cached.chunk(qcp) {
        Some(lc) => chunk_noise_biome(&lc.chunk, qx, qy, qz),
        None => level.uncached_noise_biome(qx, qy, qz),
    }
}

/// Fast chunk-direct `(sky_light, block_light)` read avoiding `ChunkMap` hash
/// lookups when the chunk already holds populated light nibbles for `pos.y >> 4`.
/// Falls back to the exact `World` light engine query when a section's layer is
/// absent (e.g., above terrain or deferred).
#[inline]
pub(crate) fn chunk_light_pair_fast(
    world: &World,
    chunk: &mc_world::Chunk,
    pos: BlockPos,
) -> (i32, i32) {
    let sy = pos.y >> 4;
    let idx = sy - chunk.range.min_light_section();
    let light_slot = if idx >= 0 { chunk.light.get(idx as usize) } else { None };
    let lx = (pos.x & 15) as usize;
    let ly = (pos.y & 15) as usize;
    let lz = (pos.z & 15) as usize;
    let sky = if !world.has_sky_light() {
        0
    } else if let Some(slot) = light_slot
        && slot.sky.exists()
    {
        slot.sky.get(lx, ly, lz) as i32
    } else {
        beichen_world::blocks::misc::sky_light_of(world, pos)
    };
    let block = if let Some(slot) = light_slot
        && slot.block.exists()
    {
        slot.block.get(lx, ly, lz) as i32
    } else {
        beichen_world::blocks::misc::block_light_of(world, pos)
    };
    (sky, block)
}

#[inline]
pub(crate) fn cached_light_pair_fast(
    world: &World,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    pos: BlockPos,
) -> (i32, i32) {
    if let Some(lc) = cached.chunk(chunk_of(pos)) {
        chunk_light_pair_fast(world, &lc.chunk, pos)
    } else {
        (
            beichen_world::blocks::misc::sky_light_of(world, pos),
            beichen_world::blocks::misc::block_light_of(world, pos),
        )
    }
}

fn plains_biome() -> u16 {
    mc_data::synced::biome_id("minecraft:plains").expect("plains biome")
}

/// `Holder.is(tag)` for the biome at `pos` — `mc_data::tags` holds the
/// `minecraft:worldgen/biome` tags.
pub fn biome_is(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos, tag: &str) -> bool {
    biome_is_host(server, level_id, pos, tag)
}

fn biome_is_host<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    pos: BlockPos,
    tag: &str,
) -> bool {
    let biome = biome_at(server, level_id, pos);
    mc_data::tags::sorted("minecraft:worldgen/biome", tag)
        .map(|ids| ids.binary_search(&biome).is_ok())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// SpawnPlacements (`SpawnPlacements` + `SpawnPlacementTypes`)
// ---------------------------------------------------------------------------

/// `SpawnPlacementType` (`SpawnPlacementTypes`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Placement {
    /// `NO_RESTRICTIONS` — always ok.
    NoRestrictions,
    /// `IN_WATER` — water at the position, not a redstone conductor above,
    /// inside the border.
    InWater,
    /// `IN_LAVA` — lava at the position, inside the border.
    InLava,
    /// `ON_GROUND` — the block below is a valid spawn block, the position and
    /// the block above are empty spawn blocks, inside the border.
    OnGround,
}

/// The per-type `checkSpawnRules` predicate. The types with living models
/// carry their specialized vanilla predicates; a type whose predicate is not
/// ported yet uses the closest generic form.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpawnRule {
    /// `Mob::checkMobSpawnRules` (`Mob`).
    Mob,
    /// `Monster::checkMonsterSpawnRules` (`Monster`).
    Monster,
    /// `Monster::checkAnyLightMonsterSpawnRules` (`Monster`).
    AnyLightMonster,
    /// `Monster::checkSurfaceMonstersSpawnRules` (`Monster`).
    SurfaceMonster,
    /// `Animal::checkAnimalSpawnRules` (`Animal`).
    Animal,
    /// `Bat::checkBatSpawnRules` (`ambient/Bat`).
    Bat,
    /// `Slime::checkSlimeSpawnRules` (`cubemob/Slime`).
    Slime,
    /// `Ocelot::checkOcelotSpawnRules` (`animal/feline/Ocelot`): the only
    /// chunk-generation (CREATURE-category) predicate that draws from the `RandomSource`,
    /// so it is what pins the SPAWN step's region random (`WorldGenRegion.getRandom`).
    Ocelot,
    /// `Drowned.checkDrownedSpawnRules` (`monster/zombie/Drowned`) +
    /// `isDeepEnoughToSpawn`: water below (spawners excepted), the
    /// monster rule, then the biome odds (`nextInt(15)` in
    /// `#more_frequent_drowned_spawns`, else `nextInt(40)` and deeper than
    /// `seaLevel - 5`).
    Drowned,
    /// `Ghast.checkGhastSpawnRules` (`monster/Ghast`): `!= PEACEFUL`,
    /// `random.nextInt(20) == 0`, then `checkMobSpawnRules` (its spawner bypass included).
    Ghast,
    /// `Piglin.checkPiglinSpawnRules` (`monster/piglin/Piglin`) and
    /// `Hoglin.checkHoglinSpawnRules` (`monster/hoglin/Hoglin`): the
    /// `!below.is(Blocks.NETHER_WART_BLOCK)` test alone.
    NotNetherWart,
    /// `ZombifiedPiglin.checkZombifiedPiglinSpawnRules`
    /// (`monster/zombie/ZombifiedPiglin`): `!= PEACEFUL` and the nether-wart test.
    ZombifiedPiglin,
    /// `MagmaCube.checkMagmaCubeSpawnRules` (`monster/cubemob/MagmaCube`):
    /// `!= PEACEFUL` only, with no light test and no `checkMobSpawnRules`; the position
    /// checks are the placement type's.
    MagmaCube,
    /// `Silverfish.checkSilverfishSpawnRules` (`monster/Silverfish`):
    /// `checkAnyLightMonsterSpawnRules` plus, off-spawner, no creative or
    /// survival player within 5.0 of the position.
    Silverfish,
}

/// One `SpawnPlacements.register` row.
#[derive(Clone, Copy, Debug)]
pub struct PlacementData {
    pub placement: Placement,
    /// `Heightmap.Types` index into `mc_world::Chunk::heightmaps`.
    pub heightmap: usize,
    pub rule: SpawnRule,
}

/// `SpawnPlacements.DATA_BY_TYPE` — the vanilla registration table
/// (`SpawnPlacements`), keyed by entity type id.
pub fn placements() -> &'static FxHashMap<u16, PlacementData> {
    static TABLE: LazyLock<FxHashMap<u16, PlacementData>> = LazyLock::new(build_placements);
    &TABLE
}

/// Flat O(1) placement table indexed by `EntityType.0` (fits in L1 cache).
static PLACEMENT_TABLE: LazyLock<Box<[PlacementData]>> = LazyLock::new(|| {
    let map = placements();
    let default = PlacementData {
        placement: Placement::NoRestrictions,
        heightmap: heightmaps::MOTION_BLOCKING_NO_LEAVES,
        rule: SpawnRule::Mob,
    };
    (0..EntityType::count())
        .map(|id| map.get(&(id as u16)).copied().unwrap_or(default))
        .collect()
});

/// `SpawnPlacements.getPlacementType` / `getHeightmapType` — the defaults for
/// unregistered types are `NO_RESTRICTIONS` / `MOTION_BLOCKING_NO_LEAVES`
/// (`SpawnPlacements`).
#[inline]
pub fn placement_of(type_id: u16) -> PlacementData {
    PLACEMENT_TABLE
        .get(type_id as usize)
        .copied()
        .unwrap_or(PlacementData {
            placement: Placement::NoRestrictions,
            heightmap: heightmaps::MOTION_BLOCKING_NO_LEAVES,
            rule: SpawnRule::Mob,
        })
}

const OBSTRUCTION_LIQUID_AND_COLLISION: u8 = 0;
const OBSTRUCTION_COLLISION_ONLY: u8 = 1;
const OBSTRUCTION_LIQUID_ONLY: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstanceSpawnRule {
    AlwaysTrue,
    Monster,
    Animal,
    Guardian,
    Silverfish,
    Giant,
    Mooshroom,
    Turtle,
}

#[derive(Clone, Copy)]
struct EntitySpawnMeta {
    max_cluster_size: i32,
    obstruction_mode: u8,
    instance_rule: InstanceSpawnRule,
    is_ocelot: bool,
    is_ocelot_or_parrot: bool,
    is_tropical_fish: bool,
    fire_immune: bool,
    can_summon: bool,
    can_spawn_far: bool,
    allowed_in_peaceful: bool,
}

static ENTITY_SPAWN_META: LazyLock<Box<[EntitySpawnMeta]>> = LazyLock::new(|| {
    (0..EntityType::count())
        .map(|id| {
            let et = EntityType(id as u16);
            let name = et.name();
            let rec = et.record();
            let max_cluster_size = match name {
                "minecraft:ghast" | "minecraft:pillager" | "minecraft:happy_ghast" => 1,
                "minecraft:horse"
                | "minecraft:donkey"
                | "minecraft:mule"
                | "minecraft:skeleton_horse"
                | "minecraft:zombie_horse"
                | "minecraft:camel"
                | "minecraft:llama"
                | "minecraft:trader_llama" => 6,
                "minecraft:wolf"
                | "minecraft:cod"
                | "minecraft:tropical_fish"
                | "minecraft:pufferfish"
                | "minecraft:tadpole" => 8,
                "minecraft:salmon" => 5,
                _ => 4,
            };
            let obstruction_mode = match name {
                "minecraft:ravager" => OBSTRUCTION_LIQUID_ONLY,
                "minecraft:axolotl"
                | "minecraft:squid"
                | "minecraft:glow_squid"
                | "minecraft:dolphin"
                | "minecraft:cod"
                | "minecraft:salmon"
                | "minecraft:pufferfish"
                | "minecraft:tropical_fish"
                | "minecraft:tadpole"
                | "minecraft:nautilus"
                | "minecraft:zombie_nautilus"
                | "minecraft:guardian"
                | "minecraft:elder_guardian"
                | "minecraft:strider"
                | "minecraft:drowned" => OBSTRUCTION_COLLISION_ONLY,
                _ => OBSTRUCTION_LIQUID_AND_COLLISION,
            };
            let instance_rule = match name {
                "minecraft:guardian" | "minecraft:elder_guardian" => InstanceSpawnRule::Guardian,
                "minecraft:silverfish" => InstanceSpawnRule::Silverfish,
                "minecraft:giant" => InstanceSpawnRule::Giant,
                "minecraft:mooshroom" => InstanceSpawnRule::Mooshroom,
                "minecraft:turtle" => InstanceSpawnRule::Turtle,
                "minecraft:bee"
                | "minecraft:happy_ghast"
                | "minecraft:hoglin"
                | "minecraft:strider"
                | "minecraft:axolotl"
                | "minecraft:nautilus"
                | "minecraft:zombie_nautilus"
                | "minecraft:enderman"
                | "minecraft:pillager"
                | "minecraft:warden"
                | "minecraft:creaking" => InstanceSpawnRule::AlwaysTrue,
                // The cube family (`AbstractCubeMob extends AgeableMob
                // extends PathfinderMob`, `cubemob/AbstractCubeMob`): no
                // `getWalkTargetValue` override, so the instance half of
                // `PathfinderMob.checkSpawnRules` is the default `0 >= 0`
                // pass — never the `Monster` light cost. Slime light is
                // already handled (or waived) by `Slime.checkSlimeSpawnRules`
                // itself; applying the monster cost here refused every
                // slime chunk spawn over roughly raw-brightness 7, lit
                // slime farms included.
                "minecraft:slime" | "minecraft:magma_cube" | "minecraft:sulfur_cube" => {
                    InstanceSpawnRule::AlwaysTrue
                }
                _ if mc_data::entity::is_monster(name) => InstanceSpawnRule::Monster,
                _ if mc_data::entity::is_animal(name) => InstanceSpawnRule::Animal,
                _ => InstanceSpawnRule::AlwaysTrue,
            };
            EntitySpawnMeta {
                max_cluster_size,
                obstruction_mode,
                instance_rule,
                is_ocelot: name == "minecraft:ocelot",
                is_ocelot_or_parrot: name == "minecraft:ocelot" || name == "minecraft:parrot",
                is_tropical_fish: name == "minecraft:tropical_fish",
                fire_immune: rec.fire_immune,
                can_summon: rec.can_summon,
                can_spawn_far: rec.can_spawn_far_from_player,
                allowed_in_peaceful: rec.allowed_in_peaceful,
            }
        })
        .collect()
});

#[inline]
fn entity_spawn_meta(type_id: u16) -> EntitySpawnMeta {
    ENTITY_SPAWN_META[type_id as usize]
}

const SBF_VALID_SPAWN_GENERAL: u16 = 1 << 0;
const SBF_IS_LEAVES_SUFFIX: u16 = 1 << 1;
const SBF_EMPTY_BASE_OK: u16 = 1 << 2;
const SBF_DANGEROUS_NON_FIRE_IMMUNE: u16 = 1 << 3;
const SBF_NETHER_BRICKS: u16 = 1 << 4;
const SBF_NETHER_WART_BLOCK: u16 = 1 << 5;
const SBF_ANIMALS_SPAWNABLE_ON: u16 = 1 << 6;
const SBF_BATS_SPAWNABLE_ON: u16 = 1 << 7;
const SBF_GRASS_BLOCK: u16 = 1 << 8;
const SBF_MYCELIUM: u16 = 1 << 9;
const SBF_SAND_TAG: u16 = 1 << 10;
const SBF_LEAVES_TAG: u16 = 1 << 11;
const SBF_SILVERFISH_HOST: u16 = 1 << 12;

/// Precomputed per-`BlockState` spawn predicates (~54 KB total, L1/L2-resident),
/// eliminating all per-candidate block name string matching, `.ends_with()`,
/// `.property("lit")`, and tag binary searches in the hot natural-spawn loop.
static SPAWN_BLOCK_FLAGS: LazyLock<Box<[u16]>> = LazyLock::new(|| {
    (0..BlockState::count())
        .map(|id| {
            let state = BlockState(id as u16);
            let name = state.block().name();
            let phys = state.physics();
            let mut flags = 0u16;

            // `is_valid_spawn_block`
            let is_never = name.ends_with("_trapdoor")
                || name.ends_with("_stained_glass")
                || matches!(
                    name,
                    "minecraft:bedrock"
                        | "minecraft:glass"
                        | "minecraft:tinted_glass"
                        | "minecraft:moving_piston"
                        | "minecraft:barrier"
                        | "minecraft:chorus_flower"
                        | "minecraft:scaffolding"
                        | "minecraft:copper_grate"
                        | "minecraft:waxed_copper_grate"
                );
            if !is_never {
                if matches!(
                    name,
                    "minecraft:soul_sand"
                        | "minecraft:carved_pumpkin"
                        | "minecraft:jack_o_lantern"
                        | "minecraft:redstone_lamp"
                        | "minecraft:mud"
                ) {
                    flags |= SBF_VALID_SPAWN_GENERAL;
                } else if name.ends_with("_leaves") {
                    flags |= SBF_IS_LEAVES_SUFFIX;
                } else if phys.sturdy_faces & 0b10 != 0 && phys.light_emission < 14 {
                    flags |= SBF_VALID_SPAWN_GENERAL;
                }
            }

            // `is_valid_empty_spawn_state` base
            if !phys.is_collision_shape_full_block
                && !is_signal_source(state)
                && !phys.has_fluid
                && !state.is_in_tag("minecraft:prevent_mob_spawning_inside")
            {
                flags |= SBF_EMPTY_BASE_OK;
            }

            // `is_block_dangerous` (for non-fire-immune entities)
            let is_danger = name == "minecraft:fire"
                || name == "minecraft:soul_fire"
                || name == "minecraft:lava"
                || name == "minecraft:magma_block"
                || name == "minecraft:lava_cauldron"
                || (name.ends_with("campfire") && state.property("lit") == Some("true"))
                || matches!(
                    name,
                    "minecraft:wither_rose"
                        | "minecraft:sweet_berry_bush"
                        | "minecraft:cactus"
                        | "minecraft:powder_snow"
                );
            if is_danger {
                flags |= SBF_DANGEROUS_NON_FIRE_IMMUNE;
            }

            if name == "minecraft:nether_bricks" {
                flags |= SBF_NETHER_BRICKS;
            }
            if name == "minecraft:nether_wart_block" {
                flags |= SBF_NETHER_WART_BLOCK;
            }
            if state.is_in_tag("minecraft:animals_spawnable_on") {
                flags |= SBF_ANIMALS_SPAWNABLE_ON;
            }
            if state.is_in_tag("minecraft:bats_spawnable_on") {
                flags |= SBF_BATS_SPAWNABLE_ON;
            }
            if name == "minecraft:grass_block" {
                flags |= SBF_GRASS_BLOCK;
            }
            if name == "minecraft:mycelium" {
                flags |= SBF_MYCELIUM;
            }
            if state.is_in_tag("minecraft:sand") {
                flags |= SBF_SAND_TAG;
            }
            if state.is_in_tag("minecraft:leaves") {
                flags |= SBF_LEAVES_TAG;
            }
            if mobs::silverfish::is_compatible_host(state) {
                flags |= SBF_SILVERFISH_HOST;
            }
            flags
        })
        .collect()
});

#[inline]
fn spawn_block_flags(state: BlockState) -> u16 {
    SPAWN_BLOCK_FLAGS[state.0 as usize]
}

/// `Mob.getMaxSpawnClusterSize()` (`Mob`) and its overrides: 1 for ghasts (`Ghast`),
/// pillagers (`Pillager`) and happy ghasts (`HappyGhast`); 6 for `AbstractHorse`
/// (`AbstractHorse`), which the camel extends (`Camel`), and `AbstractChestedHorse`'s llamas
/// (`Llama`, trader llamas included); 8 for `AbstractFish` (`AbstractFish`: pufferfish,
/// tadpoles), wolves (`Wolf`), and the schooling fish's `getMaxSchoolSize`
/// (`AbstractSchoolingFish`: cod and tropical fish); salmon's `getMaxSchoolSize` is 5 (`Salmon`).
/// Everything else keeps the default 4.
#[inline]
pub fn max_spawn_cluster_size(type_id: u16) -> i32 {
    entity_spawn_meta(type_id).max_cluster_size
}

/// `Mob.isMaxGroupSizeReached(groupSize)` (`Mob`): false except `TropicalFish`
/// (`TropicalFish`), which stops once a fish has left the school (`!isSchool`).
fn is_max_group_size_reached(server: &beichen_state::ServerState, eid: i32, type_id: u16, _group_size: i32) -> bool {
    if !entity_spawn_meta(type_id).is_tropical_fish {
        return false;
    }
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(mob))
            if matches!(&mob.variant, beichen_player::entity::living::MobVariant::TropicalFish { is_school: false, .. })
    )
}

/// `TropicalFish.COMMON_VARIANTS` (`TropicalFish`), packed by `packVariant` (`TropicalFish`):
/// `pattern & 0xFFFF | base << 16 | patternColor << 24`. Dye ids are `DyeColor.getId()` (`DyeColor`).
const TROPICAL_COMMON_VARIANTS: [i32; 22] = [
    pack_tropical_variant(STRIPEY, 1, 7),
    pack_tropical_variant(FLOPPER, 7, 7),
    pack_tropical_variant(FLOPPER, 7, 11),
    pack_tropical_variant(CLAYFISH, 0, 7),
    pack_tropical_variant(SUNSTREAK, 11, 7),
    pack_tropical_variant(KOB, 1, 0),
    pack_tropical_variant(SPOTTY, 6, 3),
    pack_tropical_variant(BLOCKFISH, 10, 4),
    pack_tropical_variant(CLAYFISH, 0, 14),
    pack_tropical_variant(SPOTTY, 0, 4),
    pack_tropical_variant(GLITTER, 0, 7),
    pack_tropical_variant(CLAYFISH, 0, 1),
    pack_tropical_variant(DASHER, 9, 6),
    pack_tropical_variant(BRINELY, 5, 3),
    pack_tropical_variant(BETTY, 14, 0),
    pack_tropical_variant(SNOOPER, 7, 14),
    pack_tropical_variant(BLOCKFISH, 14, 0),
    pack_tropical_variant(FLOPPER, 0, 4),
    pack_tropical_variant(KOB, 14, 0),
    pack_tropical_variant(SUNSTREAK, 7, 0),
    pack_tropical_variant(DASHER, 9, 4),
    pack_tropical_variant(FLOPPER, 4, 4),
];
/// `TropicalFish.Pattern` packed ids (`TropicalFish`: `base.id | index << 8`), in `Pattern.values()` order.
const KOB: i32 = 0;
const SUNSTREAK: i32 = 256;
const SNOOPER: i32 = 512;
const DASHER: i32 = 768;
const BRINELY: i32 = 1024;
const SPOTTY: i32 = 1280;
const FLOPPER: i32 = 1;
const STRIPEY: i32 = 257;
const GLITTER: i32 = 513;
const BLOCKFISH: i32 = 769;
const BETTY: i32 = 1025;
const CLAYFISH: i32 = 1281;
const TROPICAL_PATTERNS: [i32; 12] = [KOB, SUNSTREAK, SNOOPER, DASHER, BRINELY, SPOTTY, FLOPPER, STRIPEY, GLITTER, BLOCKFISH, BETTY, CLAYFISH];

/// `TropicalFish.packVariant` (`TropicalFish`).
const fn pack_tropical_variant(pattern: i32, base: i32, pattern_color: i32) -> i32 {
    (pattern & 0xFFFF) | ((base & 0xFF) << 16) | ((pattern_color & 0xFF) << 24)
}

/// `TropicalFish.finalizeSpawn` (`TropicalFish`), after `AbstractSchoolingFish.finalizeSpawn` has made the
/// group. A fish whose group already picked a variant takes it; otherwise 90% of the time it picks one of the common
/// variants (`nextInt(22)`) and starts that group, and 10% it leaves the school (`isSchool = false`) with a random
/// pattern (`nextInt(12)`) and two random dye colours (`nextInt(16)` twice).
fn finalize_tropical_fish(server: &mut beichen_state::ServerState, eid: i32, group_data: &mut Option<GroupData>) {
    let mut rng = server.game_rng();
    let (packed, is_school) = match group_data.as_ref().and_then(|g| g.tropical_variant) {
        Some(packed) => (packed, true),
        None if rng.next_f32() < 0.9 => {
            let index = rng.next_int(TROPICAL_COMMON_VARIANTS.len() as i32).max(0) as usize;
            let packed = TROPICAL_COMMON_VARIANTS[index];
            group_data.get_or_insert_with(GroupData::default).tropical_variant = Some(packed);
            (packed, true)
        }
        None => {
            let pattern = TROPICAL_PATTERNS[rng.next_int(TROPICAL_PATTERNS.len() as i32).max(0) as usize];
            let base = rng.next_int(16).max(0);
            let pattern_color = rng.next_int(16).max(0);
            (pack_tropical_variant(pattern, base, pattern_color), false)
        }
    };
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let beichen_player::entity::living::MobVariant::TropicalFish { variant, is_school: school, .. } =
            &mut mob.variant
        {
            *variant = packed;
            *school = is_school;
        }
    }
}

fn build_placements() -> FxHashMap<u16, PlacementData> {
    use Placement::{InLava, InWater, NoRestrictions, OnGround};
    use SpawnRule::{
        Animal, AnyLightMonster, Bat, Drowned, Ghast, MagmaCube, Mob, Monster, NotNetherWart,
        Ocelot, Silverfish, Slime, SurfaceMonster, ZombifiedPiglin,
    };
    const NO_LEAVES: usize = heightmaps::MOTION_BLOCKING_NO_LEAVES;
    const MOTION: usize = heightmaps::MOTION_BLOCKING;
    let mut m: FxHashMap<u16, PlacementData> = FxHashMap::default();
    // `register(EntityType.X, placement, heightmap, predicate)` rows. The
    // first four columns are transcribed from `SpawnPlacements`;
    // `rule` is the vanilla predicate (see `SpawnRule` docs for the two
    // specialized predicates that fall back to a generic one).
    let rows: &[(&str, Placement, usize, SpawnRule)] = &[
        ("minecraft:axolotl", InWater, NO_LEAVES, Mob),
        ("minecraft:cod", InWater, NO_LEAVES, Mob),
        ("minecraft:dolphin", InWater, NO_LEAVES, Mob),
        ("minecraft:drowned", InWater, NO_LEAVES, Drowned),
        ("minecraft:guardian", InWater, NO_LEAVES, Monster),
        ("minecraft:pufferfish", InWater, NO_LEAVES, Mob),
        ("minecraft:salmon", InWater, NO_LEAVES, Mob),
        ("minecraft:squid", InWater, NO_LEAVES, Mob),
        ("minecraft:tropical_fish", InWater, NO_LEAVES, Mob),
        ("minecraft:armadillo", OnGround, NO_LEAVES, Animal),
        ("minecraft:bat", OnGround, NO_LEAVES, Bat),
        ("minecraft:blaze", OnGround, NO_LEAVES, AnyLightMonster),
        ("minecraft:bogged", OnGround, NO_LEAVES, Monster),
        ("minecraft:breeze", OnGround, NO_LEAVES, AnyLightMonster),
        ("minecraft:camel", OnGround, NO_LEAVES, Animal),
        ("minecraft:camel_husk", OnGround, NO_LEAVES, SurfaceMonster),
        ("minecraft:cave_spider", OnGround, NO_LEAVES, Monster),
        ("minecraft:chicken", OnGround, NO_LEAVES, Animal),
        ("minecraft:cow", OnGround, NO_LEAVES, Animal),
        ("minecraft:creeper", OnGround, NO_LEAVES, Monster),
        ("minecraft:donkey", OnGround, NO_LEAVES, Animal),
        ("minecraft:enderman", OnGround, NO_LEAVES, Monster),
        ("minecraft:endermite", OnGround, NO_LEAVES, Monster),
        ("minecraft:ender_dragon", OnGround, NO_LEAVES, Mob),
        ("minecraft:frog", OnGround, NO_LEAVES, Animal),
        ("minecraft:ghast", OnGround, NO_LEAVES, Ghast),
        ("minecraft:happy_ghast", OnGround, NO_LEAVES, Animal),
        ("minecraft:giant", OnGround, NO_LEAVES, Monster),
        ("minecraft:glow_squid", InWater, NO_LEAVES, Mob),
        ("minecraft:goat", OnGround, NO_LEAVES, Animal),
        ("minecraft:horse", OnGround, NO_LEAVES, Animal),
        ("minecraft:husk", OnGround, NO_LEAVES, SurfaceMonster),
        ("minecraft:iron_golem", OnGround, NO_LEAVES, Mob),
        ("minecraft:llama", OnGround, NO_LEAVES, Animal),
        ("minecraft:magma_cube", OnGround, NO_LEAVES, MagmaCube),
        // `SulfurCube::checkSulfurCubeSpawnRules` (`cubemob/SulfurCube`)
        // is `true`. The type now has a living model (`MobData::new`), so its
        // biome spawner entry (`sulfur_caves`, weight 100, 2–4) actually spawns.
        ("minecraft:sulfur_cube", OnGround, NO_LEAVES, Mob),
        ("minecraft:mooshroom", OnGround, NO_LEAVES, Animal),
        ("minecraft:mule", OnGround, NO_LEAVES, Animal),
        ("minecraft:nautilus", InWater, NO_LEAVES, Mob),
        ("minecraft:ocelot", OnGround, MOTION, Ocelot),
        ("minecraft:parrot", OnGround, MOTION, Mob),
        ("minecraft:pig", OnGround, NO_LEAVES, Animal),
        ("minecraft:hoglin", OnGround, NO_LEAVES, NotNetherWart),
        ("minecraft:piglin", OnGround, NO_LEAVES, NotNetherWart),
        ("minecraft:pillager", OnGround, NO_LEAVES, Monster),
        ("minecraft:polar_bear", OnGround, NO_LEAVES, Animal),
        ("minecraft:rabbit", OnGround, NO_LEAVES, Animal),
        ("minecraft:sheep", OnGround, NO_LEAVES, Animal),
        ("minecraft:silverfish", OnGround, NO_LEAVES, Silverfish),
        ("minecraft:skeleton", OnGround, NO_LEAVES, Monster),
        ("minecraft:skeleton_horse", OnGround, NO_LEAVES, Monster),
        ("minecraft:slime", OnGround, NO_LEAVES, Slime),
        ("minecraft:snow_golem", OnGround, NO_LEAVES, Mob),
        ("minecraft:spider", OnGround, NO_LEAVES, Monster),
        ("minecraft:stray", OnGround, NO_LEAVES, Monster),
        ("minecraft:parched", OnGround, NO_LEAVES, SurfaceMonster),
        ("minecraft:strider", InLava, NO_LEAVES, Mob),
        ("minecraft:turtle", OnGround, NO_LEAVES, Animal),
        ("minecraft:villager", OnGround, NO_LEAVES, Mob),
        ("minecraft:witch", OnGround, NO_LEAVES, Monster),
        ("minecraft:wither", OnGround, NO_LEAVES, Monster),
        ("minecraft:wither_skeleton", OnGround, NO_LEAVES, Monster),
        ("minecraft:wolf", OnGround, NO_LEAVES, Animal),
        ("minecraft:zoglin", OnGround, NO_LEAVES, AnyLightMonster),
        ("minecraft:creaking", OnGround, NO_LEAVES, Monster),
        ("minecraft:frostbite", OnGround, NO_LEAVES, Monster),
        ("minecraft:zombie", OnGround, NO_LEAVES, Monster),
        ("minecraft:zombie_horse", OnGround, NO_LEAVES, Monster),
        ("minecraft:zombified_piglin", OnGround, NO_LEAVES, ZombifiedPiglin),
        ("minecraft:zombie_villager", OnGround, NO_LEAVES, Monster),
        ("minecraft:cat", OnGround, NO_LEAVES, Animal),
        ("minecraft:elder_guardian", InWater, NO_LEAVES, Monster),
        ("minecraft:evoker", NoRestrictions, NO_LEAVES, Monster),
        ("minecraft:fox", NoRestrictions, NO_LEAVES, Animal),
        ("minecraft:illusioner", NoRestrictions, NO_LEAVES, Monster),
        ("minecraft:panda", NoRestrictions, NO_LEAVES, Animal),
        ("minecraft:phantom", NoRestrictions, NO_LEAVES, Mob),
        ("minecraft:ravager", OnGround, NO_LEAVES, Monster),
        ("minecraft:shulker", NoRestrictions, NO_LEAVES, Mob),
        ("minecraft:trader_llama", NoRestrictions, NO_LEAVES, Animal),
        ("minecraft:vex", NoRestrictions, NO_LEAVES, Monster),
        ("minecraft:vindicator", NoRestrictions, NO_LEAVES, Monster),
        ("minecraft:wandering_trader", OnGround, NO_LEAVES, Mob),
        ("minecraft:warden", NoRestrictions, NO_LEAVES, Monster),
    ];
    for (name, placement, heightmap, rule) in rows {
        let Some(id) = EntityType::from_name(name) else {
            continue;
        };
        m.insert(
            id.0,
            PlacementData {
                placement: *placement,
                heightmap: *heightmap,
                rule: *rule,
            },
        );
    }
    m
}

/// A spawn placement reads one vertical column. Borrow the chunk and current
/// section once; only a section boundary needs a second section lookup.
struct SpawnColumn<'a> {
    chunk: Option<&'a mc_world::Chunk>,
    section: Option<&'a mc_world::section::Section>,
    pos: BlockPos,
}

impl<'a> SpawnColumn<'a> {
    fn new(chunk: Option<&'a mc_world::Chunk>, pos: BlockPos) -> Self {
        let section = chunk.and_then(|chunk| {
            chunk.section_index(pos.y).and_then(|i| chunk.sections[i].as_deref())
        });
        Self { chunk, section, pos }
    }

    fn block(&self, y: i32) -> BlockState {
        if y >> 4 == self.pos.y >> 4 {
            self.section.map(|section| {
                section.get_block(self.pos.x as usize & 15, y as usize & 15, self.pos.z as usize & 15)
            }).unwrap_or(BlockState::AIR)
        } else {
            self.chunk.map(|chunk| chunk.get_block(BlockPos::new(self.pos.x, y, self.pos.z)))
                .unwrap_or(BlockState::AIR)
        }
    }
}

/// `SpawnPlacements.isSpawnPositionOk` (`SpawnPlacements`).
pub fn is_spawn_position_ok(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
) -> bool {
    is_spawn_position_ok_host(server, level_id, type_id, pos)
}

fn is_spawn_position_ok_host<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
) -> bool {
    let level = server.host_level(level_id);
    match placement_of(type_id).placement {
        Placement::NoRestrictions => true,
        Placement::InWater => {
            if !level.border.is_within(pos) {
                return false;
            }
            let column = SpawnColumn::new(level.world.chunk(chunk_of(pos)).map(|lc| &lc.chunk), pos);
            column.block(pos.y).physics().waterlogged
                && !column.block(pos.y + 1).physics().is_redstone_conductor
        }
        Placement::InLava => {
            if !level.border.is_within(pos) {
                return false;
            }
            // `getFluidState(pos).is(FluidTags.LAVA)`.
            let fluid = level.world.block_state(pos).physics().fluid_type;
            fluid == lava_fluid_id() || fluid == flowing_lava_fluid_id()
        }
        Placement::OnGround => {
            if !level.border.is_within(pos) {
                return false;
            }
            let column = SpawnColumn::new(level.world.chunk(chunk_of(pos)).map(|lc| &lc.chunk), pos);
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            let below_state = column.block(pos.y - 1);
            if !is_valid_spawn_block(server, level_id, below_state, below, type_id) {
                return false;
            }
            is_valid_empty_spawn_state(column.block(pos.y), type_id)
                && is_valid_empty_spawn_state(column.block(pos.y + 1), type_id)
        }
    }
}

/// `BlockState.isValidSpawn(level, pos, type)` (`BlockBehaviour`,
/// default `isFaceSturdy(UP) && getLightEmission() < 14`,
/// `BlockBehaviour`, with the `Blocks` overrides).
/// Test seam: whether `pos` is a valid floor for a generic land monster
/// (`SpawnPlacements`' block predicates + `NaturalSpawner
/// .isSpawnableSpace`).
pub fn is_valid_spawn_floor_for_test(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> bool {
    let zombie = mc_data::entity::EntityType::from_name("minecraft:zombie")
        .map(|t| t.0)
        .unwrap_or(0);
    let state = server.level(level_id).world.block_state(pos);
    is_valid_spawn_block(server, level_id, state, pos, zombie)
        && is_valid_empty_spawn_block(server, level_id, BlockPos::new(pos.x, pos.y + 1, pos.z), zombie)
        && is_valid_empty_spawn_block(server, level_id, BlockPos::new(pos.x, pos.y + 2, pos.z), zombie)
}

/// Test seam: the natural-spawn predicate (`SpawnPlacements.checkSpawnRules` with
/// `EntitySpawnReason.NATURAL`, `NaturalSpawner`) for `type_id` at `pos`, drawing from a
/// `LegacyRandomSource` seeded with `seed`. The `isSpawnPositionOk` floor check is not included.
pub fn natural_spawn_rules_for_test(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
    seed: i64,
) -> bool {
    let mut random = LegacyRandomSource::new(seed);
    check_spawn_rules(server, level_id, type_id, pos, &mut random, SpawnReason::Natural)
}

#[inline]
fn is_valid_spawn_block_fast(state: BlockState, type_id: u16) -> bool {
    let flags = spawn_block_flags(state);
    (flags & SBF_VALID_SPAWN_GENERAL != 0)
        || (flags & SBF_IS_LEAVES_SUFFIX != 0 && entity_spawn_meta(type_id).is_ocelot_or_parrot)
}

#[inline]
fn is_valid_spawn_block<H: SpawnHost + ?Sized>(
    _server: &H,
    _level_id: LevelId,
    state: BlockState,
    _pos: BlockPos,
    type_id: u16,
) -> bool {
    is_valid_spawn_block_fast(state, type_id)
}

/// `NaturalSpawner.isValidEmptySpawnBlock` (`NaturalSpawner`).
fn is_valid_empty_spawn_block(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    pos: BlockPos,
    type_id: u16,
) -> bool {
    is_valid_empty_spawn_state(server.level(level_id).world.block_state(pos), type_id)
}

#[inline]
fn is_valid_empty_spawn_state(state: BlockState, type_id: u16) -> bool {
    let flags = spawn_block_flags(state);
    (flags & SBF_EMPTY_BASE_OK != 0)
        && (entity_spawn_meta(type_id).fire_immune || (flags & SBF_DANGEROUS_NON_FIRE_IMMUNE == 0))
}

/// `BlockState.isSignalSource()` — the redstone feature is out of scope, but
/// the block set is small and fixed (`Blocks` `isSignalSource`), so the
/// spawn-block check stays exact. Signal sources are redstone components,
/// which are never full collision blocks in practice; the check is kept for
/// parity with the vanilla predicate.
fn is_signal_source(state: BlockState) -> bool {
    matches!(
        state.block().name(),
        "minecraft:redstone_wire"
            | "minecraft:repeater"
            | "minecraft:comparator"
            | "minecraft:redstone_torch"
            | "minecraft:redstone_wall_torch"
            | "minecraft:lever"
            | "minecraft:light_weighted_pressure_plate"
            | "minecraft:heavy_weighted_pressure_plate"
            | "minecraft:stone_pressure_plate"
            | "minecraft:polished_blackstone_pressure_plate"
            | "minecraft:daylight_detector"
            | "minecraft:sculk_sensor"
            | "minecraft:calibrated_sculk_sensor"
            | "minecraft:lightning_rod"
            | "minecraft:tripwire_hook"
            | "minecraft:tripwire"
            | "minecraft:target"
            | "minecraft:trapped_chest"
            | "minecraft:detector_rail"
            | "minecraft:redstone_block"
            | "minecraft:observer"
    )
}


/// `EntitySpawnReason` subset the placement predicates branch on
/// (`EntitySpawnReason`): `isSpawner` covers SPAWNER +
/// TRIAL_SPAWNER (both skip the `isValidSpawn` half of
/// `checkMobSpawnRules`), `ignoresLightRequirements` is TRIAL_SPAWNER only.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpawnReason {
    Natural,
    Spawner,
    TrialSpawner,
    /// `EntitySpawnReason.EVENT` — the raid wave spawns, the village siege
    /// (`VillageSiege`) and the evoker's vexes.
    Event,
}

impl SpawnReason {
    #[inline]
    fn is_spawner(self) -> bool {
        matches!(self, Self::Spawner | Self::TrialSpawner)
    }
    #[inline]
    fn ignores_light(self) -> bool {
        self == Self::TrialSpawner
    }
}

/// `SpawnPlacements.checkSpawnRules` (`SpawnPlacements`, 26.2).
///
/// 26.2 hoists the PEACEFUL gate into this entry (`SpawnPlacements`)
/// and out of the monster predicates (`Monster` lost its
/// `!= Difficulty.PEACEFUL` clauses): a type whose `allowedInPeaceful` flag
/// (`EntityType`) is false never passes its rules on PEACEFUL,
/// whatever the registered predicate is (the `Slime` predicate keeps its own
/// clause, `cubemob/Slime` — dead here, the gate returns first).
///
/// `reason` selects the `EntitySpawnReason` semantics: spawner reasons skip
/// `checkMobSpawnRules`' `isValidSpawn` half, and TRIAL_SPAWNER additionally
/// skips the light test (`ignoresLightRequirements`). `canSeeSky` is skipped
/// for surface monsters under either spawner reason.
/// `level.getBiome(pos).is(BiomeTags.X)` — this port's biomes come from the
/// chunk's stored biome, so the tag lookup takes the biome's synced id.
fn biome_in_tag(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos, tag: &str) -> bool {
    let name = biome_name_at(server, level_id, pos);
    let Some(id) = mc_data::synced::entry_id("minecraft:worldgen/biome", &name) else {
        return false;
    };
    mc_data::tags::contains("minecraft:worldgen/biome", tag, id)
}

/// The `RandomSource` surface a `SpawnPlacements.SpawnPredicate` draws from
/// (`SpawnPlacements` takes a
/// `RandomSource`). The server's random types share these methods but no trait, and
/// `RandomSource` is an enum held by value — wrapping a `Copy` source in it would draw
/// from a copy and never advance the original — so this bridges them by reference.
/// Vanilla passes whatever the level exposes: `ServerLevel.getRandom()` (a legacy
/// stream, the natural spawner) and `WorldGenRegion.getRandom()`
/// (`WorldGenRegion`) for the chunk-generation pass, which is a Xoroshiro
/// stream on the default overworld generator settings
/// (`NoiseGeneratorSettings.legacyRandomSource` = false).
pub trait SpawnRng {
    fn next_int_bound(&mut self, bound: i32) -> i32;
    fn next_boolean(&mut self) -> bool;
    fn next_float(&mut self) -> f32;
}

impl SpawnRng for mc_random::LegacyRandomSource {
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        mc_random::LegacyRandomSource::next_int_bound(self, bound)
    }
    fn next_boolean(&mut self) -> bool {
        mc_random::LegacyRandomSource::next_boolean(self)
    }
    fn next_float(&mut self) -> f32 {
        mc_random::LegacyRandomSource::next_float(self)
    }
}

impl SpawnRng for mc_random::SingleThreadedRandomSource {
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        mc_random::SingleThreadedRandomSource::next_int_bound(self, bound)
    }
    fn next_boolean(&mut self) -> bool {
        mc_random::SingleThreadedRandomSource::next_boolean(self)
    }
    fn next_float(&mut self) -> f32 {
        mc_random::SingleThreadedRandomSource::next_float(self)
    }
}

impl SpawnRng for mc_random::XoroshiroRandomSource {
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        mc_random::XoroshiroRandomSource::next_int_bound(self, bound)
    }
    fn next_boolean(&mut self) -> bool {
        mc_random::XoroshiroRandomSource::next_boolean(self)
    }
    fn next_float(&mut self) -> f32 {
        mc_random::XoroshiroRandomSource::next_float(self)
    }
}

impl SpawnRng for mc_random::RandomSource {
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        mc_random::RandomSource::next_int_bound(self, bound)
    }
    fn next_boolean(&mut self) -> bool {
        mc_random::RandomSource::next_boolean(self)
    }
    fn next_float(&mut self) -> f32 {
        mc_random::RandomSource::next_float(self)
    }
}

fn check_spawn_rules<H: SpawnHost + ?Sized, R: SpawnRng + ?Sized>(
    server: &H,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
    random: &mut R,
    reason: SpawnReason,
) -> bool {
    let peaceful = server.host_peaceful();
    if !EntityType(type_id).record().allowed_in_peaceful && peaceful {
        return false;
    }
    let level = server.host_level(level_id);
    let rule = placement_of(type_id).rule;
    match rule {
        SpawnRule::Mob => reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos),
        SpawnRule::Monster => {
            (reason.ignores_light() || is_dark_enough_to_spawn(server, level_id, pos, random))
                && (reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos))
        }
        SpawnRule::AnyLightMonster => {
            reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos)
        }
        SpawnRule::SurfaceMonster => {
            (reason.ignores_light() || is_dark_enough_to_spawn(server, level_id, pos, random))
                && (reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos))
                // `(EntitySpawnReason.isSpawner(reason) || level.canSeeSky(pos))`.
                && (reason.is_spawner() || can_see_sky_of(&level.world, pos))
        }
        SpawnRule::Animal => {
            // `Animal.checkAnimalSpawnRules` (`Animal`): `ignoresLightRequirements(reason) ||
            // isBrightEnoughToSpawn` (raw brightness above 8, `Animal`), and `#animals_spawnable_on` below.
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            let below_state = level.world.block_state(below);
            below_state.is_in_tag("minecraft:animals_spawnable_on")
                && (reason.ignores_light() || raw_brightness_of(&level.world, pos, 0) > 8)
        }
        // `Ocelot::checkOcelotSpawnRules` (`animal/feline/Ocelot`):
        // `random.nextInt(3) != 0` — one draw from the level's random, whatever the reason
        // (`EntitySpawnReason` is not consulted). Nothing else: the position checks live in
        // the placement type and the obstruction override below.
        SpawnRule::Ocelot => random.next_int_bound(3) != 0,
        SpawnRule::Bat => {
            // `Bat.checkBatSpawnRules` (`Bat`), in vanilla's order: under the
            // WORLD_SURFACE heightmap (no draw), `nextBoolean`, the raw brightness against
            // `nextInt(4)`, then `#bats_spawnable_on` below and `Mob.checkMobSpawnRules`. The
            // predicate itself has no spawner bypass; only that last check does.
            if !below_world_surface(server, level_id, pos) || random.next_boolean() {
                return false;
            }
            if max_local_raw_brightness_of(&level.world, pos) > random.next_int_bound(4) {
                return false;
            }
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            level.world.block_state(below).is_in_tag("minecraft:bats_spawnable_on")
                && (reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos))
        }
        SpawnRule::Slime => {
            if peaceful {
                return false;
            }
            // `if (EntitySpawnReason.isSpawner(spawnReason)) return checkMobSpawnRules(...)` (`Slime`): for a
            // spawner `Mob.checkMobSpawnRules` is true (`Mob`) and no random is drawn.
            if reason.is_spawner() {
                return true;
            }
            let biome = biome_at(server, level_id, pos);
            let settings = mob_spawns_for_biome(biome);
            let _ = settings;
            if biome_is_host(server, level_id, pos, "minecraft:allows_surface_slime_spawns")
                && pos.y > 50
                && pos.y < 70
            {
                // `EnvironmentAttributes.SURFACE_SLIME_SPAWN_CHANCE` on the overworld moon timeline
                // (`Timelines`, a `MAXIMUM` modifier over the moon phases). The attribute is
                // sampled on the overworld clock, and a dimension without the moon track reads its default,
                // 0.0 (`EnvironmentAttributes`), then `getMaxLocalRawBrightness(pos) <=
                // random.nextInt(8)`.
                let chance = if level_id == LevelId::OVERWORLD {
                    beichen_world::environment::timeline_float(
                        "minecraft:moon",
                        "gameplay/surface_slime_spawn_chance",
                        server.host_overworld_clock(),
                        0.0,
                    )
                } else {
                    0.0
                };
                if random.next_float() < chance
                    && max_local_raw_brightness_of(&level.world, pos) <= random.next_int_bound(8)
                {
                    return reason.is_spawner()
                        || check_mob_spawn_rules(server, level_id, type_id, pos);
                }
            }
            // `WorldgenRandom.seedSlimeChunk(chunkX, chunkZ, seed, 987234911L)`
            // — slime chunks (requires the level seed).
            let seed = level.world.level_dat.seed;
            let slime_chunk = slime_chunk(seed, chunk_of(pos));
            if random.next_int_bound(10) == 0 && slime_chunk && pos.y < 40 {
                return reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos);
            }
            false
        }
        SpawnRule::Drowned => {
            // `Drowned.checkDrownedSpawnRules` (`monster/zombie/Drowned`), in
            // vanilla's draw order. `EntitySpawnReason.REINFORCEMENT` rides the spawner
            // arm in vanilla; the port's reinforcement path checks obstruction
            // only, so no reason reaches this predicate with those semantics.
            let water_below = mc_ai::world::is_water_fluid(
                level
                    .world
                    .block_state(BlockPos::new(pos.x, pos.y - 1, pos.z))
                    .physics()
                    .fluid_type,
            );
            if !water_below && !reason.is_spawner() {
                return false;
            }
            // `level.getDifficulty() != PEACEFUL` comes first, so a peaceful draw skips the light test.
            let can_monster_spawn = !peaceful
                && (reason.ignores_light() || is_dark_enough_to_spawn(server, level_id, pos, random))
                && (reason.is_spawner()
                    || mc_ai::world::is_water_fluid(
                        level.world.block_state(pos).physics().fluid_type,
                    ));
            if !can_monster_spawn || !reason.is_spawner() {
                return if biome_is_host(
                    server,
                    level_id,
                    pos,
                    "minecraft:more_frequent_drowned_spawns",
                ) {
                    random.next_int_bound(15) == 0 && can_monster_spawn
                } else {
                    // `isDeepEnoughToSpawn` — `pos.getY() < seaLevel - 5`.
                    let sea_level = level.spec.sea_level;
                    random.next_int_bound(40) == 0 && pos.y < sea_level - 5 && can_monster_spawn
                };
            }
            true
        }
        SpawnRule::Ghast => {
            // `Ghast.checkGhastSpawnRules` (`monster/Ghast`): `!= PEACEFUL`, then
            // `nextInt(20)` for every attempt (spawners included), then `checkMobSpawnRules`.
            !peaceful
                && random.next_int_bound(20) == 0
                && (reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos))
        }
        SpawnRule::NotNetherWart => {
            // `Piglin.checkPiglinSpawnRules` / `Hoglin.checkHoglinSpawnRules`: no other clause.
            !below_is_nether_wart(server, level_id, pos)
        }
        SpawnRule::ZombifiedPiglin => {
            // `ZombifiedPiglin.checkZombifiedPiglinSpawnRules` (`ZombifiedPiglin`).
            !peaceful && !below_is_nether_wart(server, level_id, pos)
        }
        SpawnRule::MagmaCube => {
            // `MagmaCube.checkMagmaCubeSpawnRules` (`MagmaCube`): `!= PEACEFUL` only.
            !peaceful
        }
        SpawnRule::Silverfish => {
            // `Silverfish.checkSilverfishSpawnRules` (`Silverfish`):
            // `checkAnyLightMonsterSpawnRules`, then — off-spawner —
            // `getNearestPlayer(…, 5.0, true)` must find nobody (creative and
            // spectator are filtered; only non-creative non-spectator blocks it).
            if !(reason.is_spawner() || check_mob_spawn_rules(server, level_id, type_id, pos)) {
                return false;
            }
            reason.is_spawner() || !player_within(server, level_id, pos, 5.0)
        }
    }
}

/// [`check_spawn_rules`] as the SPAWN step runs it (`EntitySpawnReason.CHUNK_GENERATION`,
/// whose checks match `Natural` in this port: neither is a spawner reason and neither
/// ignores light), with the caller supplying the `RandomSource`. Test-only surface (the
/// `_pub` convention of `data_cmds::count_matching_pub`): the chunk-generation pass feeds
/// the `WorldGenRegion` random here (`NaturalSpawner`), and a test cannot build
/// that stream from a server boot, so it hands its own.
pub fn check_chunk_generation_spawn_rules(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
    random: &mut mc_random::RandomSource,
) -> bool {
    check_spawn_rules(server, level_id, type_id, pos, random, SpawnReason::Natural)
}

/// [`check_spawn_rules`] with `EntitySpawnReason.SPAWNER` — the `BaseSpawner`
/// entry point (`BaseSpawner`).
pub fn spawner_check_spawn_rules<R: SpawnRng + ?Sized>(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
    random: &mut R,
) -> bool {
    check_spawn_rules(server, level_id, type_id, pos, random, SpawnReason::Spawner)
}

/// [`check_spawn_rules`] with `EntitySpawnReason.TRIAL_SPAWNER` — the
/// `TrialSpawner.spawnMob` entry point (`TrialSpawner`).
pub fn trial_check_spawn_rules<R: SpawnRng + ?Sized>(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
    random: &mut R,
) -> bool {
    check_spawn_rules(server, level_id, type_id, pos, random, SpawnReason::TrialSpawner)
}

/// `Mob.checkMobSpawnRules` (`Mob`): `isSpawner(reason) ||
/// level.getBlockState(pos.below()).isValidSpawn(level, pos.below(), type)`.
fn check_mob_spawn_rules<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let state = server.host_level(level_id).world.block_state(below);
    is_valid_spawn_block(server, level_id, state, below, type_id)
}

/// The `level.getBlockState(pos.below()).is(Blocks.NETHER_WART_BLOCK)` test shared by the
/// piglin, hoglin and zombified piglin predicates.
fn below_is_nether_wart<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    pos: BlockPos,
) -> bool {
    server
        .host_level(level_id)
        .world
        .block_state(BlockPos::new(pos.x, pos.y - 1, pos.z))
        .block()
        .name()
        == "minecraft:nether_wart_block"
}

/// `Monster.isDarkEnoughToSpawn` (`Monster`) over the readings it takes. `sky` and `block` are
/// `getBrightness(SKY|BLOCK, pos)`; `raw(darkening)` is `getMaxLocalRawBrightness(pos, darkening)`; `sky_darken` is
/// `getSkyDarken()`, which the one-argument overload passes (`LevelReader`); `thundering` selects the
/// 10-darkening variant (`Monster`).
pub fn dark_enough_to_spawn<R: SpawnRng + ?Sized>(
    spec: &beichen_world::dimension::DimensionSpec,
    sky: i32,
    block: i32,
    thundering: bool,
    sky_darken: i32,
    raw: impl Fn(i32) -> i32,
    random: &mut R,
) -> bool {
    if sky > random.next_int_bound(32) {
        return false;
    }
    // `DimensionType.monsterSpawnBlockLightLimit` (`Monster`) —
    // overworld/end 0 (the check runs), nether 15 (the check is skipped).
    let block_light_limit = spec.monster_spawn_block_light_limit;
    if block_light_limit < 15 && block > block_light_limit {
        return false;
    }
    let brightness = if thundering { raw(10) } else { raw(sky_darken) };
    // `monsterSpawnLightTest().sample(random)` (`Monster`) —
    // overworld/end `uniform(0, 7)` (`nextInt(8)`), nether constant 7.
    let sample = if spec.monster_spawn_light_max_exclusive == spec.monster_spawn_light_min + 1 {
        spec.monster_spawn_light_min
    } else {
        spec.monster_spawn_light_min
            + random.next_int_bound(spec.monster_spawn_light_max_exclusive - spec.monster_spawn_light_min)
    };
    brightness <= sample
}

/// `Monster.isDarkEnoughToSpawn` (`Monster`) for the level at `pos`.
fn is_dark_enough_to_spawn<H: SpawnHost + ?Sized, R: SpawnRng + ?Sized>(
    server: &H,
    level_id: LevelId,
    pos: BlockPos,
    random: &mut R,
) -> bool {
    let level = server.host_level(level_id);
    dark_enough_to_spawn(
        &level.spec,
        light_at_of(&level.world, pos, true),
        light_at_of(&level.world, pos, false),
        server.host_weather_thunder(),
        sky_darken_of(&level.world),
        |darkening| raw_brightness_of(&level.world, pos, darkening),
        random,
    )
}

/// `entity.getType().getCategory().isFriendly()` — `BaseSpawner`
/// (`!isFriendly() && difficulty == PEACEFUL` → skip the attempt).
pub fn category_is_friendly(type_id: u16) -> bool {
    category_of_type(type_id).map(|c| c.is_friendly()).unwrap_or(true)
}

/// `PathfinderMob.checkSpawnRules` (`PathfinderMob`): `getWalkTargetValue(blockPosition(), level) >= 0`, the
/// instance half of `Mob.checkSpawnRules` (`Mob`, true for a class without a walk target). The natural
/// pass runs it on the mob it just created (`NaturalSpawner`, through `isValidPositionForMob`), the
/// chunk-generation pass before the obstruction check (`NaturalSpawner`), and `BaseSpawner` for
/// spawner mobs without custom rules.
///
/// A `PathfinderMob` without an override answers 0 (`PathfinderMob`), which passes. `Monster` and its
/// subclasses answer `-getPathfindingCostFromLightLevels` (`Monster`), so they need the cost `<= 0`. An
/// `Animal` answers 10 above grass and the cost otherwise (`Animal`), so it needs grass or `cost >= 0`.
/// The overrides are the vanilla bodies. `Strider.isInLava` (`Strider`), the hoglin repellent memory
/// (`HoglinAi`) and the turtle's `goingHome` flag take their values for a freshly created entity.
pub fn mob_instance_check_spawn_rules(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
) -> bool {
    mob_instance_check_spawn_rules_host(server, level_id, type_id, pos)
}

fn mob_instance_check_spawn_rules_host<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    type_id: u16,
    pos: BlockPos,
) -> bool {
    let level = server.host_level(level_id);
    let cached = beichen_world::state::CachedWorld4x4::new(&level.world);
    let sky_darken = sky_darken_of(&level.world);
    mob_instance_check_spawn_rules_with_cached(level, &cached, sky_darken, None, type_id, pos)
}

fn mob_instance_check_spawn_rules_cached(
    env: &SpawnEnv<'_>,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    home_cp: ChunkPos,
    home_chunk: &mc_world::Chunk,
    type_id: u16,
    pos: BlockPos,
) -> bool {
    let hint = (chunk_of(pos) == home_cp).then_some(home_chunk);
    mob_instance_check_spawn_rules_with_cached(env.level, cached, env.sky_darken, hint, type_id, pos)
}

#[inline]
fn mob_instance_check_spawn_rules_with_cached(
    level: &Level,
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    sky_darken: i32,
    home_hint: Option<&mc_world::Chunk>,
    type_id: u16,
    pos: BlockPos,
) -> bool {
    let rule = entity_spawn_meta(type_id).instance_rule;
    if rule == InstanceSpawnRule::AlwaysTrue {
        return true;
    }
    let chunk_ref = || home_hint.or_else(|| cached.chunk(chunk_of(pos)).map(|lc| &lc.chunk));
    let cost = || {
        let (sky, block) = match chunk_ref() {
            Some(chunk) => chunk_light_pair_fast(&level.world, chunk, pos),
            None => (
                beichen_world::blocks::misc::sky_light_of(&level.world, pos),
                beichen_world::blocks::misc::block_light_of(&level.world, pos),
            ),
        };
        let v = block.max(sky - sky_darken) as f32 / 15.0;
        let curved = v / (4.0 - 3.0 * v);
        let ambient = level.spec.ambient_light;
        let magic = curved + ambient * (1.0 - curved);
        magic - 0.5
    };
    let below_state = || {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        match home_hint {
            Some(c) => c.get_block(below),
            None => cached.block_state(below),
        }
    };
    let water_at_pos = || {
        let st = match home_hint {
            Some(c) => c.get_block(pos),
            None => cached.block_state(pos),
        };
        mc_ai::world::is_water_fluid(st.physics().fluid_type)
    };
    match rule {
        InstanceSpawnRule::AlwaysTrue => true,
        InstanceSpawnRule::Monster => cost() <= 0.0,
        InstanceSpawnRule::Animal => {
            (spawn_block_flags(below_state()) & SBF_GRASS_BLOCK != 0) || cost() >= 0.0
        }
        InstanceSpawnRule::Guardian => water_at_pos() || cost() <= 0.0,
        InstanceSpawnRule::Silverfish => {
            (spawn_block_flags(below_state()) & SBF_SILVERFISH_HOST != 0) || cost() <= 0.0
        }
        InstanceSpawnRule::Giant => cost() >= 0.0,
        InstanceSpawnRule::Mooshroom => {
            (spawn_block_flags(below_state()) & SBF_MYCELIUM != 0) || cost() >= 0.0
        }
        InstanceSpawnRule::Turtle => {
            water_at_pos()
                || (spawn_block_flags(below_state()) & SBF_SAND_TAG != 0)
                || cost() >= 0.0
        }
    }
}


/// `Level.getBrightness(LightLayer, pos)` — the stored light layer value.
fn sky_light(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> i32 {
    light_at(server, level_id, pos, true)
}

pub fn block_light(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> i32 {
    light_at(server, level_id, pos, false)
}

/// `Level.getEffectiveSkyBrightness(pos)` (`Level`,
/// `SpawnData.CustomSpawnRules.isValidPosition` reads it): the stored sky
/// light minus the current sky darken.
pub fn effective_sky_brightness(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> i32 {
    sky_light(server, level_id, pos) - sky_darken_of(&server.level(level_id).world)
}

fn light_at(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos, sky: bool) -> i32 {
    light_at_of(&server.level(level_id).world, pos, sky)
}

/// `&World` core of [`light_at`] (shared with the mob-AI world view).
pub fn light_at_of(world: &World, pos: BlockPos, sky: bool) -> i32 {
    // `Level.getLightEngine().getLayerListener(layer).getLightValue(pos)`:
    // `SkyLightSectionStorage.getLightValue` walks up to the first stored sky
    // layer above a section without one, and the block layer reads 0 for an
    // absent row (`SkyLightSectionStorage`,
    // `BlockLightSectionStorage`). Both are the world crate's
    // brightness helpers, the same ones every block reads through
    // `ShapeContext` (`beichen-world/src/access.rs`).
    if sky {
        beichen_world::blocks::misc::sky_light_of(world, pos)
    } else {
        beichen_world::blocks::misc::block_light_of(world, pos)
    }
}

/// `LevelReader.getMaxLocalRawBrightness(pos)` (`LevelReader`)
/// = `getRawBrightness(pos, getSkyDarken())`.
pub fn max_local_raw_brightness(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> i32 {
    max_local_raw_brightness_of(&server.level(level_id).world, pos)
}

/// `&World` core of [`max_local_raw_brightness`] (shared with the mob-AI
/// world view).
pub fn max_local_raw_brightness_of(world: &World, pos: BlockPos) -> i32 {
    raw_brightness_of(world, pos, sky_darken_of(world))
}

/// `LevelLightEngine.getRawBrightness(pos, skyDampen)`
/// (`LevelLightEngine`): `max(blockLight, skyLight - skyDampen)`.
#[allow(dead_code)]
fn raw_brightness(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos, sky_dampen: i32) -> i32 {
    raw_brightness_of(&server.level(level_id).world, pos, sky_dampen)
}

/// `&World` core of [`raw_brightness`] (shared with the mob-AI world view).
pub fn raw_brightness_of(world: &World, pos: BlockPos, sky_dampen: i32) -> i32 {
    let b = light_at_of(world, pos, false);
    let s = light_at_of(world, pos, true) - sky_dampen;
    b.max(s)
}

/// `Level.skyDarken` — the keyframes live on `World::sky_darken`
/// (`beichen-world/src/state.rs`), shared with the block code that answers
/// `getMaxLocalRawBrightness` (`FrostedIceBlock.tick`). Kept as this alias
/// for the mob-spawning call sites.

pub fn sky_darken_of(world: &World) -> i32 {
    world.sky_darken()
}

/// `Level.canSeeSky(pos)` — the heightmap check: nothing above the column.
#[allow(dead_code)]
fn can_see_sky(server: &beichen_state::ServerState, level_id: LevelId, pos: BlockPos) -> bool {
    can_see_sky_of(&server.level(level_id).world, pos)
}

/// `&World` core of [`can_see_sky`] (shared with the mob-AI world view).
pub fn can_see_sky_of(world: &World, pos: BlockPos) -> bool {
    match world.chunk(chunk_of(pos)) {
        Some(lc) => {
            chunk_first_available(&lc.chunk, heightmaps::MOTION_BLOCKING, pos.x, pos.z) <= pos.y
        }
        None => false,
    }
}

/// `pos.getY() < level.getHeightmapPos(Heightmap.Types.WORLD_SURFACE, pos).getY()` (`Bat`):
/// the column's first-available y is the air block above its top non-air block. An unloaded chunk refuses.
fn below_world_surface<H: SpawnHost + ?Sized>(
    server: &H,
    level_id: LevelId,
    pos: BlockPos,
) -> bool {
    match server.host_level(level_id).world.chunk(chunk_of(pos)) {
        Some(lc) => pos.y < chunk_first_available(&lc.chunk, heightmaps::WORLD_SURFACE, pos.x, pos.z),
        None => false,
    }
}

/// `Level.getDifficulty() == Difficulty.PEACEFUL` (0 = peaceful).
pub fn difficulty_is_peaceful(server: &beichen_state::ServerState) -> bool {
    server.core().config.difficulty_id() == 0
}

/// `ServerLevel.isSpawningMonsters()` (`ServerLevel`, 26.3):
/// `SPAWN_MOBS && SPAWN_MONSTERS`. Difficulty is not part of it; the
/// peaceful check lives in `EntityType.canSpawn`/`SpawnPlacements`.
pub fn is_spawning_monsters(server: &beichen_state::ServerState) -> bool {
    gamerules::get_bool(&server.core().gamerules, rules::SPAWN_MOBS)
        && gamerules::get_bool(&server.core().gamerules, rules::SPAWN_MONSTERS)
}

/// `WorldgenRandom.seedSlimeChunk(chunkX, chunkZ, seed, 987234911L).nextInt(10)
/// == 0` (`cubemob/Slime`).
fn slime_chunk(seed: i64, cp: ChunkPos) -> bool {
    // `WorldgenRandom` (a `LegacyRandomSource` subclass with a positional
    // seed): `setSeed(seed + (long)x * x * 4987142 + (long)x * 5947611 +
    // (long)z * z * 4392871L + (long)z * 389711 ^ salt)`.
    // `(long)(chunkX * chunkX * 4987142)` — int multiplication (wrapping)
    // widened to long, exactly as Java evaluates it.
    let a = (cp.x.wrapping_mul(cp.x).wrapping_mul(4987142)) as i64;
    let b = (cp.x.wrapping_mul(5947611)) as i64;
    let c = (cp.z.wrapping_mul(cp.z).wrapping_mul(4392871)) as i64;
    let d = (cp.z.wrapping_mul(389711)) as i64;
    let s = (seed.wrapping_add(a).wrapping_add(b).wrapping_add(c).wrapping_add(d)) ^ 987234911i64;
    let mut r = LegacyRandomSource::new(s);
    r.next_int_bound(10) == 0
}

// ---------------------------------------------------------------------------
// finalizeSpawn (`Mob.finalizeSpawn` + the per-type overrides)
// ---------------------------------------------------------------------------

/// `SpawnGroupData` — the per-group state vanilla threads through
/// `finalizeSpawn`. Zombie group data (`Zombie.ZombieGroupData`) and the
/// `AgeableMob.AgeableMobGroupData` group counter (`AgeableMob`)
/// are stateful in 26.2.
#[derive(Clone, Copy, Debug, Default)]
pub struct GroupData {
    /// `Zombie.ZombieGroupData.isBaby`.
    pub zombie_baby: bool,
    /// `Zombie.ZombieGroupData.canSpawnJockey`.
    pub zombie_can_spawn_jockey: bool,
    /// `AgeableMob.AgeableMobGroupData.getGroupSize()` — the baby roll only
    /// fires after the group's first spawn (`AgeableMob`).
    pub ageable_group_size: i32,
    /// `Llama.LlamaGroupData.variant` (`Llama`): the llama
    /// variant every member of one pack shares.
    pub llama_variant: Option<i32>,
    /// `Horse.HorseGroupData.variant` (`Horse`): the coat
    /// variant (`0..7`) every member of one pack shares.
    pub horse_variant: Option<i32>,
    /// `Spider.SpiderEffectsGroupData.effect` (`Spider`): the hard-mode effect every spider of one pack
    /// takes, by registry name; `None` for no effect.
    pub spider_effect: Option<&'static str>,
    /// `TropicalFish.TropicalFishGroupData.variant` (`TropicalFish`): the common variant the group of
    /// fish picked, packed; `None` until a fish of the group takes the 90% branch.
    pub tropical_variant: Option<i32>,
    /// `Axolotl.AxolotlGroupData.types` (`Axolotl`): the two common variants the group rolled when its
    /// first axolotl spawned; every member takes `types[nextInt(2)]`.
    pub axolotl_variants: Option<[i32; 2]>,
}

/// `DimensionType.MOON_BRIGHTNESS_PER_PHASE` (`DimensionType`), indexed by `MoonPhase.index()`
/// (`MoonPhase`: full moon first, waxing gibbous last).
const MOON_BRIGHTNESS_PER_PHASE: [f32; 8] = [1.0, 0.75, 0.5, 0.25, 0.0, 0.25, 0.5, 0.75];

/// `Level.getOverworldClockTime()` (`Level`): the overworld clock's time, which drives the
/// overworld timelines (`Timelines`) and the total-time term of `DifficultyInstance`. This is
/// the level's day time, not `Level.getGameTime`.
pub fn overworld_clock_time(server: &beichen_state::ServerState) -> i64 {
    server.overworld().world.level_dat.time_of_day
}

/// The serialized `MoonPhase` names in index order (`MoonPhase`), as the overworld moon
/// timeline's `visual/moon_phase` track stores them (`Timelines`).
const MOON_PHASE_NAMES: [&str; 8] = [
    "full_moon",
    "waning_gibbous",
    "third_quarter",
    "waning_crescent",
    "new_moon",
    "waxing_crescent",
    "first_quarter",
    "waxing_gibbous",
];

/// `ServerLevel.getMoonBrightness(pos)` (`ServerLevel`): the `MOON_PHASE` attribute's phase
/// index into `MOON_BRIGHTNESS_PER_PHASE`, read from the overworld moon timeline at the overworld clock
/// (`beichen_world::environment::moon_phase`). Other dimensions have no moon track, so the attribute
/// reads its default, `FULL_MOON` (`EnvironmentAttributes`), which is brightness 1.0. A missing
/// track also reads `FULL_MOON`.
pub fn moon_brightness(server: &beichen_state::ServerState, level_id: LevelId) -> f32 {
    if level_id != LevelId::OVERWORLD {
        return MOON_BRIGHTNESS_PER_PHASE[0];
    }
    let index = beichen_world::environment::moon_phase(overworld_clock_time(server))
        .and_then(|name| MOON_PHASE_NAMES.iter().position(|&n| n == name))
        .unwrap_or(0);
    MOON_BRIGHTNESS_PER_PHASE[index]
}

/// `ServerLevel.getCurrentDifficultyAt(pos)` (`ServerLevel`): the total term is the overworld
/// clock time (`getOverworldClockTime`, `ServerLevel`), the local term the chunk's inhabited time
/// and the moon term `getMoonBrightness(pos)`, both read only from a loaded chunk.
pub fn difficulty_instance(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    pos: BlockPos,
) -> DifficultyInstance {
    let level = server.level(level_id);
    // `ServerLevel.getCurrentDifficultyAt` (`ServerLevel`): the inhabited time and the
    // moon brightness are both read inside `getChunk(..., FULL, false) != null`. An unloaded chunk
    // reads `localTime = 0` and `moonBrightness = 0.0F`, so the moon term never leaks into it.
    let (local_time, moon_brightness) = match level.world.chunk(chunk_of(pos)) {
        Some(lc) => (lc.chunk.inhabited_time, moon_brightness(server, level_id)),
        None => (0, 0.0),
    };
    DifficultyInstance::new(
        server.core().config.difficulty_id() as i32,
        overworld_clock_time(server),
        local_time,
        moon_brightness,
    )
}

/// `DifficultyInstance` (`DifficultyInstance`).
#[derive(Clone, Copy, Debug)]
pub struct DifficultyInstance {
    effective: f32,
    /// `getDifficulty().getId()` — the group-size term of the phantom spawner
    /// (`PhantomSpawner`).
    base_id: i32,
}

impl DifficultyInstance {
    /// `DifficultyInstance(base, totalGameTime, localGameTime, moonBrightness)`.
    pub fn new(base_id: i32, total_game_time: i64, local_game_time: i64, moon_brightness: f32) -> Self {
        if base_id == 0 {
            return Self { effective: 0.0, base_id };
        }
        let is_hard = base_id == 3;
        let mut scale = 0.75f32;
        let global_scale =
            (((total_game_time as f32) + -72000.0) / 1440000.0).clamp(0.0, 1.0) * 0.25;
        scale += global_scale;
        let mut local_scale = 0.0f32;
        local_scale += ((local_game_time as f32) / 3600000.0).clamp(0.0, 1.0)
            * if is_hard { 1.0 } else { 0.75 };
        local_scale += (moon_brightness * 0.25).clamp(0.0, global_scale);
        if base_id == 1 {
            local_scale *= 0.5;
        }
        scale += local_scale;
        Self {
            effective: base_id as f32 * scale,
            base_id,
        }
    }

    /// `DifficultyInstance.isHarderThan(difficulty)` (`DifficultyInstance`):
    /// `effectiveDifficulty > difficulty`.
    pub fn is_harder_than(&self, difficulty: f32) -> bool {
        self.effective > difficulty
    }

    /// `getDifficulty().getId()` — peaceful 0 … hard 3.
    pub fn difficulty_id(&self) -> i32 {
        self.base_id
    }

    /// `getEffectiveDifficulty`.
    pub fn effective(&self) -> f32 {
        self.effective
    }

    /// `getSpecialMultiplier` (`DifficultyInstance`).
    pub fn special_multiplier(&self) -> f32 {
        if self.effective < 2.0 {
            0.0
        } else if self.effective > 4.0 {
            1.0
        } else {
            (self.effective - 2.0) / 2.0
        }
    }
}

/// `Zombie.setBaby` (`Zombie`) for the whole zombie family (the
/// five arms share the synched `DATA_BABY_ID`).
fn set_zombie_baby(variant: &mut beichen_player::entity::living::MobVariant, baby: bool) -> bool {
    use beichen_player::entity::living::MobVariant;
    match variant {
        MobVariant::Zombie { baby: b, .. }
        | MobVariant::Husk { baby: b }
        | MobVariant::Drowned { baby: b }
        | MobVariant::ZombieVillager { baby: b, .. }
        | MobVariant::ZombifiedPiglin { baby: b, .. } => {
            *b = baby;
            true
        }
        _ => false,
    }
}

/// `Piglin.setBaby` (`Piglin`) and `Zoglin.setBaby` (`Zoglin`)
/// own their synched `DATA_BABY_ID` slots. `Hoglin` has no `setBaby` override: a baby
/// Hoglin is `AgeableMob.setAge(-24000)` (`Hoglin`). Only the piglin adds a
/// speed modifier (the zombie block in `finalize_spawn`, below).
fn set_nether_baby(mob: &mut beichen_player::entity::living::MobData, baby: bool) {
    use beichen_player::entity::living::MobVariant;
    match &mut mob.variant {
        MobVariant::Piglin { baby: b, .. } => {
            *b = baby;
        }
        // `Zoglin.setBaby` (`Zoglin`): a baby also takes 0.5 attack damage.
        MobVariant::Zoglin { baby: b } => {
            *b = baby;
            if baby {
                crate::mobs::set_zoglin_baby_attack_damage(mob);
            }
        }
        MobVariant::Hoglin { .. } => {
            mob.age = if baby { -24000 } else { 0 };
        }
        _ => {}
    }
}

/// `Mob.finalizeSpawn` + the per-type overrides
/// (`Mob`, `Zombie`, `Husk`,
/// `AbstractSkeleton`, `WitherSkeleton`,
/// `cubemob/AbstractCubeMob`, `Sheep`, `Cow`,
/// `Pig`).
///
/// The RNG draws happen in vanilla order in one pass (they all consume
/// `Level.random`), then the resulting state is applied to the entity.
///
/// Deliberate simplifications, all documented at the site:
/// - `populateDefaultEquipmentEnchantments` is ported for the zombie family only
///   (`Zombie.finalizeSpawn`, incl. husk and zombie villager); the skeleton, piglin,
///   pillager, vindicator and vex spawn paths still skip it, and drowned and
///   zombified piglin (own overrides, `Drowned`, `ZombifiedPiglin`)
///   still take the zombie iron roll. The shared RNG stream diverges from the
///   oracle's after those points (only the per-mob state is compared in the acceptance runs);
/// - the Halloween head roll (`SpecialDates.isHalloween`) is date-based and
///   not ported.
pub fn finalize_spawn(
    server: &mut beichen_state::ServerState,
    eid: i32,
    difficulty: &DifficultyInstance,
    group_data: Option<GroupData>,
) -> Option<GroupData> {
    finalize_spawn_for_reason(server, eid, difficulty, group_data, "natural")
}

/// [`finalize_spawn`] with the `EntitySpawnReason` the mob was created with.
/// `PatrollingMonster.finalizeSpawn` skips its 6% leader roll for
/// `PATROL`, `EVENT` and `STRUCTURE`
/// (`PatrollingMonster`), so the reason decides whether the roll
/// is drawn at all — a patrol's followers must not be able to roll
/// themselves a second leader.
/// `AgeableMob.finalizeSpawn`'s baby chance for a type, from the
/// `AgeableMobGroupData` its own `finalizeSpawn` installs:
///
/// * no override → `new AgeableMobGroupData(true)` = 5%
///   (`AgeableMob`);
/// * `Dolphin` 0.1 (`Dolphin`), `Squid` 0.05
///   (`Squid`), `AbstractHorse` 0.2 (`AbstractHorse`,
///   inherited by Horse/Donkey/Mule/SkeletonHorse/ZombieHorse), `Panda` 0.2
///   (`Panda`), `Strider` 0.5 (`Strider`), `Ocelot` 1.0
///   (`Ocelot`), `PolarBear` 1.0 (`PolarBear`);
/// * `shouldSpawnBaby = false` (never a roll-baby): `TraderLlama`,
///   `Parrot`, `Slime`, `MagmaCube`, `AbstractVillager`;
/// * `None` = no `AgeableMob` roll at all this way: `Fox` rolls from the
///   GROUP SIZE instead (`Fox`), and `SulfurCube` keeps its own
///   arm below.
fn ageable_baby_chance_for(name: &str) -> Option<f32> {
    Some(match name {
        "minecraft:trader_llama"
        | "minecraft:parrot"
        | "minecraft:slime"
        | "minecraft:magma_cube"
        | "minecraft:villager"
        | "minecraft:wandering_trader"
        | "minecraft:sulfur_cube"
        | "minecraft:fox" => return None,
        "minecraft:dolphin" => 0.1,
        "minecraft:squid" | "minecraft:glow_squid" => 0.05,
        "minecraft:horse"
        | "minecraft:donkey"
        | "minecraft:mule"
        | "minecraft:skeleton_horse"
        | "minecraft:zombie_horse" => 0.2,
        "minecraft:panda" => 0.2,
        "minecraft:strider" => 0.5,
        "minecraft:ocelot" | "minecraft:polar_bear" => 1.0,
        "minecraft:cow" | "minecraft:mooshroom" | "minecraft:pig" | "minecraft:chicken"
        | "minecraft:sheep" | "minecraft:rabbit" | "minecraft:wolf" | "minecraft:cat"
        | "minecraft:llama" | "minecraft:goat" | "minecraft:camel" | "minecraft:turtle"
        | "minecraft:armadillo" | "minecraft:frog"
        | "minecraft:allay" | "minecraft:bee" | "minecraft:sniffer" | "minecraft:bat" => 0.05,
        _ => return None,
    })
}

/// `Spider.finalizeSpawn`'s skeleton jockey (`Spider`): a skeleton created at the
/// spider's position and yaw (`snapTo(..., getYRot(), 0.0F)`), finalized with the spider's own spawn
/// reason (`skeleton.finalizeSpawn(level, difficulty, spawnReason, null)`), then mounted on it
/// (`startRiding(this, false, false)`). The skeleton's finalize draws from the level stream, so the
/// caller has written the spider's stream back first.
fn spawn_skeleton_jockey(server: &mut beichen_state::ServerState, spider: i32, difficulty: &DifficultyInstance, reason: &str) {
    let Some(e) = server.entity_of(spider) else {
        return;
    };
    let (level, feet, yaw) = (e.level, e.feet_pos(), e.y_rot);
    let Some(rider) = mobs::summon_mob_raw(server, level, "minecraft:skeleton", feet) else {
        return;
    };
    if let Some(r) = server.entity_of_mut(rider) {
        r.y_rot = yaw;
        r.x_rot = 0.0;
    }
    finalize_spawn_for_reason(server, rider, difficulty, None, reason);
    beichen_gameplay_world::passengers::mount(server, rider, spider);
}

/// The baby zombie's chicken jockey draw (`Zombie`).
#[derive(Clone, Copy)]
enum ZombieJockey {
    /// The first 5% draw: ride a free chicken within `inflate(5, 3, 5)` of the zombie.
    NearbyChicken,
    /// The second 5% draw: a new chicken jockey at the zombie's position.
    NewChicken,
}

/// Places the baby zombie's chicken (`Zombie`): a nearby chicken not already ridden is marked a jockey and
/// the zombie rides it; a new chicken is finalized as a jockey, marked, mounted and added.
fn spawn_zombie_chicken_jockey(server: &mut beichen_state::ServerState, zombie: i32, jockey: ZombieJockey, reason: &str) {
    let Some(e) = server.entity_of(zombie) else { return };
    let (level, feet, yaw) = (e.level, e.feet_pos(), e.y_rot);
    let chicken = match jockey {
        ZombieJockey::NearbyChicken => {
            let r = mc_data::math::Vec3::new(5.0, 3.0, 5.0);
            let zb = feet_box(e);
            let search = mc_data::math::Aabb::new(
                zb.min_x - r.x,
                zb.min_y - r.y,
                zb.min_z - r.z,
                zb.max_x + r.x,
                zb.max_y + r.y,
                zb.max_z + r.z,
            );
            let found = server.level(level).entities.iter().find_map(|c| {
                let EntData::Mob(m) = &c.data else { return None };
                let is_chicken = matches!(m.variant, beichen_player::entity::living::MobVariant::Chicken { .. });
                (is_chicken && c.passengers.is_empty() && !c.removed && feet_box(c).intersects(&search))
                    .then_some(c.eid)
            });
            match found {
                Some(c) => c,
                None => return,
            }
        }
        ZombieJockey::NewChicken => {
            let Some(c) = mobs::spawn_mob_with_reason(server, level, "minecraft:chicken", feet, reason) else { return };
            if let Some(ce) = server.entity_of_mut(c) {
                ce.y_rot = yaw;
                ce.x_rot = 0.0;
            }
            c
        }
    };
    if let Some(EntData::Mob(m)) = server.entity_of_mut(chicken).map(|e| &mut e.data) {
        if let beichen_player::entity::living::MobVariant::Chicken { jockey, .. } = &mut m.variant {
            *jockey = true;
        }
    }
    beichen_gameplay_world::passengers::mount(server, zombie, chicken);
}

/// `Drowned.finalizeSpawn`'s zombie-nautilus jockey (`Drowned`): a `zombie_nautilus` created at the
/// drowned's feet with its yaw and a zero pitch (`snapTo(..., getYRot(), 0.0F)`), given its biome variant
/// (`ZombieNautilus.finalizeSpawn`, `ZombieNautilus`), finalized with the drowned's own spawn reason
/// (`zombieNautilus.finalizeSpawn(level, difficulty, spawnReason, null)`), made persistent for a structure spawn,
/// then mounted by the drowned (`this.startRiding(zombieNautilus, false, false)`). The variant and the finalize draw
/// from the level stream, so the caller has written the drowned's stream back first.
fn spawn_drowned_nautilus_jockey(server: &mut beichen_state::ServerState, drowned: i32, difficulty: &DifficultyInstance, reason: &str) {
    let Some(e) = server.entity_of(drowned) else {
        return;
    };
    let (level, feet, yaw) = (e.level, e.feet_pos(), e.y_rot);
    let Some(rider) = mobs::summon_mob_raw(server, level, "minecraft:zombie_nautilus", feet) else {
        return;
    };
    if let Some(r) = server.entity_of_mut(rider) {
        r.y_rot = yaw;
        r.x_rot = 0.0;
    }
    // `VariantUtils.selectVariantToSpawn(SpawnContext.create(level, blockPosition()), ZOMBIE_NAUTILUS_VARIANT)`
    // (`ZombieNautilus`) runs before `super.finalizeSpawn`.
    let block_pos = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    let mut random = server.level(level).world_ticks.random;
    let variant = crate::mobs::sounds::pick_biome_variant(server, level, block_pos, "minecraft:zombie_nautilus", &mut random);
    server.level_mut(level).world_ticks.random = random;
    crate::mobs::sounds::set_visual_variant(server, rider, variant.map(str::to_string));
    finalize_spawn_for_reason(server, rider, difficulty, None, reason);
    if reason == "structure"
        && let Some(EntData::Mob(m)) = server.entity_of_mut(rider).map(|e| &mut e.data)
    {
        // `zombieNautilus.setPersistenceRequired()` (`Drowned`).
        m.persistence_required = true;
    }
    // `this.startRiding(zombieNautilus, false, false)`: the drowned is the passenger.
    beichen_gameplay_world::passengers::mount(server, drowned, rider);
}

/// A store mob's box at its feet: its own width and height (`Entity.getBoundingBox`).
fn feet_box(e: &beichen_player::entity::store::NonPlayerEntity) -> mc_data::math::Aabb {
    let (w, h) = match &e.data {
        EntData::Mob(m) => {
            let (w, h) = m.dims();
            (f64::from(w), f64::from(h))
        }
        _ => (0.5, 0.5),
    };
    let f = e.feet_pos();
    mc_data::math::Aabb::new(f.x - w / 2.0, f.y, f.z - w / 2.0, f.x + w / 2.0, f.y + h, f.z + w / 2.0)
}

/// `Spider.SpiderEffectsGroupData.setRandomEffect` (`Spider`) and the hard-mode gate
/// (`Spider`): `nextFloat() < 0.1F * specialMultiplier` on hard difficulty, then
/// `nextInt(5)` picks speed (0-1), strength (2), regeneration (3) or invisibility (4). The caller stores the
/// name on the pack's group and applies it to every member (`Spider`).
fn roll_spider_effect(server: &mut beichen_state::ServerState, level: LevelId, special: f32) -> Option<&'static str> {
    let mut random = server.level(level).world_ticks.random;
    if random.next_float() >= 0.1 * special {
        server.level_mut(level).world_ticks.random = random;
        return None;
    }
    let name = match random.next_int_bound(5) {
        0 | 1 => "minecraft:speed",
        2 => "minecraft:strength",
        3 => "minecraft:regeneration",
        _ => "minecraft:invisibility",
    };
    server.level_mut(level).world_ticks.random = random;
    Some(name)
}

/// The rider a strider's `finalizeSpawn` picked (`Strider`).
#[derive(Clone, Copy)]
enum StriderJockey {
    /// A zombified piglin; `baby` is the `ZombieGroupData` roll already drawn (`Zombie.getSpawnAsBabyOdds`).
    ZombifiedPiglin { baby: bool },
    /// A baby strider (`setAge(-24000)`, `Strider`).
    Baby,
}

/// `Strider.spawnJockey` (`Strider`) plus the zombie branch's equipment
/// (`Strider`): the rider is created at the strider's feet with its yaw and a zero
/// pitch (`snapTo`), finalized with reason `JOCKEY`, mounted, and the zombie branch then gives it
/// a warped fungus on a stick and the strider a guaranteed-drop saddle. The rider's finalize draws
/// from the level stream, so the caller has written the strider's stream back first.
fn spawn_strider_jockey(server: &mut beichen_state::ServerState, strider: i32, difficulty: &DifficultyInstance, jockey: StriderJockey) {
    let Some(e) = server.entity_of(strider) else {
        return;
    };
    let (level, feet, yaw) = (e.level, e.feet_pos(), e.y_rot);
    let (name, group, baby_age) = match jockey {
        StriderJockey::ZombifiedPiglin { baby } => (
            "minecraft:zombified_piglin",
            Some(GroupData {
                zombie_baby: baby,
                zombie_can_spawn_jockey: false,
                ageable_group_size: 0,
                llama_variant: None,
                horse_variant: None,
                spider_effect: None,
                tropical_variant: None,
                axolotl_variants: None,
            }),
            None,
        ),
        // `jockey.setAge(-24000)` before `spawnJockey(..., null)` (`Strider`).
        StriderJockey::Baby => ("minecraft:strider", None, Some(-24_000)),
    };
    let Some(rider) = mobs::summon_mob_raw(server, level, name, feet) else {
        return;
    };
    // The rider is paired by `summon_mob_raw` before the jockey state below
    // (baby age, finalize, fungus stick) is written; one diff covers it all.
    // The strider's saddle is resent by the strider's own (enclosing)
    // `finalize_spawn_for_reason`.
    let rider_before = mobs::MobSyncSnapshot::capture(server, rider);
    if let Some(r) = server.entity_of_mut(rider) {
        r.y_rot = yaw;
        r.x_rot = 0.0;
        if let (Some(age), EntData::Mob(m)) = (baby_age, &mut r.data) {
            m.age = age;
        }
    }
    finalize_spawn_unsynced(server, rider, difficulty, group, "jockey");
    beichen_gameplay_world::passengers::mount(server, rider, strider);
    if let StriderJockey::ZombifiedPiglin { .. } = jockey {
        // `jockey.setItemSlot(MAINHAND, WARPED_FUNGUS_ON_A_STICK)` (`Strider`).
        let stick = mc_data::item::Item::from_name("minecraft:warped_fungus_on_a_stick");
        let saddle = mc_data::item::Item::from_name("minecraft:saddle");
        if let (Some(stick), Some(saddle)) = (stick, saddle) {
            if let Some(r) = server.entity_of_mut(rider)
                && let EntData::Mob(m) = &mut r.data
            {
                m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = mc_protocol::item::ItemStack {
                    item: stick,
                    count: 1,
                    patch: Default::default(),
                };
            }
            // `setItemSlot(SADDLE, SADDLE)` + `setGuaranteedDrop(SADDLE)` (`Strider`);
            // a guaranteed drop is drop chance 2.0 (`Mob.setGuaranteedDrop`).
            if let Some(s) = server.entity_of_mut(strider)
                && let EntData::Mob(m) = &mut s.data
            {
                m.living.equipment[beichen_player::entity::living::SLOT_SADDLE] = mc_protocol::item::ItemStack {
                    item: saddle,
                    count: 1,
                    patch: Default::default(),
                };
                m.living.drop_chances[beichen_player::entity::living::SLOT_SADDLE] = 2.0;
            }
        }
    }
    if let Some(before) = rider_before {
        mobs::sync_mob_since(server, rider, &before);
    }
}

/// `Mob.finalizeSpawn` for a mob that is already in the store (and usually
/// already paired with nearby players by `summon_mob_raw`). Everything the
/// per-type finalize writes after pairing (baby flag and age, villager type,
/// sheep colour, llama/axolotl/tropical-fish variants, slime size, spawn gear,
/// …) would otherwise stay invisible to every tracking client until it
/// re-paired, so the synched state is snapshotted first and the difference is
/// resent at the end ([`mobs::sync_mob_since`]: one metadata diff plus one
/// `SetEquipment` with only the changed slots, nothing when nothing changed).
pub fn finalize_spawn_for_reason(
    server: &mut beichen_state::ServerState,
    eid: i32,
    difficulty: &DifficultyInstance,
    group_data: Option<GroupData>,
    reason: &str,
) -> Option<GroupData> {
    let before = mobs::MobSyncSnapshot::capture(server, eid);
    let out = finalize_spawn_unsynced(server, eid, difficulty, group_data, reason);
    if let Some(before) = before {
        mobs::sync_mob_since(server, eid, &before);
    }
    out
}

/// [`finalize_spawn_for_reason`] without the trailing client resync, for a
/// caller that snapshots the mob itself because it keeps mutating it after the
/// finalize (one diff instead of two packets).
pub(crate) fn finalize_spawn_unsynced(
    server: &mut beichen_state::ServerState,
    eid: i32,
    difficulty: &DifficultyInstance,
    group_data: Option<GroupData>,
    reason: &str,
) -> Option<GroupData> {
    let special = difficulty.special_multiplier();
    let hard = server.core().config.difficulty == "hard";
    let Some(e) = server.entity_of(eid) else {
        return group_data;
    };
    // `Axolotl.finalizeSpawn` (`Axolotl`) returns the group data untouched for BUCKET: no variant or baby
    // roll, no `Mob.finalizeSpawn`, no RNG draw. The bucket's own components and tag supply the state.
    if reason == "bucket" && matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:axolotl") {
        return group_data;
    }
    let level_id = e.level;
    let pos = BlockPos::new(
        e.pos.x.floor() as i32,
        e.pos.y.floor() as i32,
        e.pos.z.floor() as i32,
    );
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else {
        return group_data;
    };
    let name = mob.type_name();
    // `Villager.finalizeSpawn` → `finalizeVillagerType` (`Villager`,
    // `VillagerDataHolder`): an unfinalized villager takes the type
    // of the biome at its feet and is finalized. The lookup draws no RNG.
    let villager_type = match &mob.variant {
        beichen_player::entity::living::MobVariant::Villager { finalized: false, .. } => Some(
            crate::mobs::villagers::villager_type_for_biome(biome_name_at(server, level_id, pos)),
        ),
        _ => None,
    };

    // `Mob.finalizeSpawn`: `random.triangle(0.0, 0.11485000000000001)` for the
    // FOLLOW_RANGE spawn bonus (ADD_MULTIPLIED_BASE) and
    // `setLeftHanded(random.nextFloat() < 0.05F)`.
    let mut random = server.level(level_id).world_ticks.random;
    let bonus = 0.11485000000000001 * (random.next_double() - random.next_double());
    let left_handed = random.next_float() < 0.05;
    if let Some(EntData::Mob(m)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        m.left_handed = left_handed;
    }

    let mut out = group_data;
    let mut baby: Option<bool> = None;
    let mut slime_size: Option<i32> = None;
    let mut sheep_color: Option<u8> = None;
    let mut pick_up_loot: Option<bool> = None;
    let mut can_break_doors: Option<bool> = None;
    let mut main_hand: Option<&'static str> = None;
    // Spawn gear `[main hand, head, chest, legs, feet]`: built and enchanted by each type's
    // populate and enchant passes in vanilla order, applied after the other equipment writes.
    let mut spawn_gear: Option<[Option<mc_protocol::item::ItemStack>; 5]> = None;
    // `Drowned.finalizeSpawn`'s nautilus shell in the empty offhand (`Drowned`).
    let mut spawn_offhand = false;
    // `Zombie.handleAttributes` (`Zombie`) draws.
    let mut zombie_attrs: Option<(f64, f64, f64, Option<(f64, f64)>)> = None;
    // `Horse.randomizeAttributes` (`Horse`): the health/speed/jump
    // triple, drawn after the shared `Mob.finalizeSpawn` rolls.
    let mut horse_attrs: Option<(f64, f64, f64)> = None;
    // `Horse.finalizeSpawn` packed coat & markings roll (`coat & 0xFF | markings << 8`).
    let mut horse_variant: Option<i32> = None;
    // `Llama.finalizeSpawn` strength and variant roll, applied to the mob below.
    let mut llama_roll: Option<(i32, i32)> = None;
    // Piglin-family `finalizeSpawn` state (`Piglin`,
    // `PiglinBrute`, `Hoglin`,
    // `Zoglin`, `Strider`).
    let mut piglin_armor: Option<[Option<&'static str>; 4]> = None;
    let mut piglin_hunted_ttl: Option<i64> = None;
    let mut brute_home = false;
    // The illager family's `PatrollingMonster.finalizeSpawn` 6% leader roll
    // (applied by `mobs::illager::finalize_spawn`).
    let mut patrol_leader_roll: Option<bool> = None;
    // `AgeableMob.finalizeSpawn`'s baby roll — resolved BEFORE the per-type
    // arm, because vanilla runs `super.finalizeSpawn` LAST in every subclass
    // chain (so `Goat`'s `!this.isBaby()` horn roll and `Fox`'s group-size
    // check already see the final age) and because the draw must land in the
    // shared stream where the super call makes it.
    //
    // Chances from each subclass's `AgeableMobGroupData`; see
    // [`ageable_baby_chance_for`].
    let ageable_baby_chance: Option<f32> = ageable_baby_chance_for(name);
    // `Vex`'s iron sword drops nothing (`Vex`).
    let mut vex_sword = false;
    // `Raider.finalizeSpawn` (`Raider`) for the ravager, which
    // is a raider but not an `AbstractIllager`: `setCanJoinRaid(true)`.
    let mut raider_can_join = false;
    // `Goat.finalizeSpawn`'s rolls run in its own module after the generic
    // body has applied its fields (they need the final `MobVariant`).
    let mut goat_finalize = false;
    // `Frog.finalizeSpawn`'s biome variant (`Frog`).
    let mut frog_finalize = false;
    // `Axolotl.finalizeSpawn`'s variant/baby group roll
    // (`Axolotl`).
    let mut axolotl_finalize = false;
    let mut tropical_finalize = false;
    // `Husk.finalizeSpawn`'s camel-husk pass is due (`Husk`).
    let mut camel_rider = false;
    // `Drowned.finalizeSpawn`'s zombie-nautilus jockey roll (`Drowned`), spawned after the RNG
    // write-back below.
    let mut drowned_nautilus_jockey = false;
    // `Strider.finalizeSpawn`'s jockey roll (`Strider`), spawned after the RNG
    // write-back below.
    let mut strider_jockey: Option<StriderJockey> = None;
    // `Spider.finalizeSpawn`'s jockey roll (`Spider`) and effect roll gate (`groupData == null`,
    // ): the skeleton spawns after the RNG write-back below, the effect roll after it.
    let mut spider_jockey = false;
    let mut spider_effect_roll = false;
    // The effect the spider's group carries (`SpiderEffectsGroupData.effect`, `Spider`).
    let mut spider_group_effect: Option<&'static str> = None;
    // `Zombie.finalizeSpawn`'s baby jockey roll (`Zombie`), placed after the RNG write-back below.
    let mut zombie_jockey: Option<ZombieJockey> = None;
    // `setSoundVariant(pickRandomSoundVariant(level.getRandom()))` (`Cow`, `Pig`, `Chicken`,
    // `Wolf`, `Cat`): the index into the family's synced sound-variant registry.
    let mut sound_variant_pick: Option<i32> = None;
    // The biome variant (`VariantUtils.selectVariantToSpawn`), set on the animal arm below.
    let mut visual_variant_pick: Option<&'static str> = None;
    match name {
        // `Frostbite` (26.4): the zombie finalize pass (baby and
        // jockey rolls, pick-up-loot, door breaking, the attribute
        // rolls) with its own equipment pass — 25% spawn holding an
        // ice ball, no armour or iron-tool roll.
        "minecraft:frostbite" => {
            let conversion = reason == "conversion";
            let loot = !conversion && random.next_float() < 0.55 * special;
            let group = out.unwrap_or(GroupData {
                zombie_baby: random.next_float() < 0.05,
                zombie_can_spawn_jockey: true,
                ageable_group_size: 0,
                llama_variant: None,
                horse_variant: None,
                spider_effect: None,
                tropical_variant: None,
                axolotl_variants: None,
            });
            out = Some(group);
            if group.zombie_baby && group.zombie_can_spawn_jockey {
                zombie_jockey = if random.next_float() < 0.05 {
                    Some(ZombieJockey::NearbyChicken)
                } else if random.next_float() < 0.05 {
                    Some(ZombieJockey::NewChicken)
                } else {
                    None
                };
            }
            let doors = random.next_float() < special * 0.1;
            if !conversion {
                if random.next_float() > 0.75 {
                    main_hand = Some("minecraft:ice_ball");
                }
                let mut gear = crate::mobs::equipment::gear_of(main_hand, [None; 4]);
                crate::mobs::equipment::enchant_spawn_equipment(&mut gear, &mut random, special);
                spawn_gear = Some(gear);
            }
            let zombie_roll = server.entity_random(eid).map(|er| {
                let reinforcements = er.next_f64() * 0.10000000149011612;
                let knockback_res = er.next_f64() * 0.05000000074505806;
                let follow_bonus = er.next_f64() * 1.5 * special as f64;
                let leader = (er.next_f32() < special * 0.05)
                    .then(|| (er.next_f64() * 0.25 + 0.5, er.next_f64() * 3.0 + 1.0));
                (reinforcements, knockback_res, follow_bonus, leader)
            });
            zombie_attrs = zombie_roll;
            baby = group.zombie_baby.then_some(true);
            if !conversion {
                pick_up_loot = Some(loot);
            }
            can_break_doors = Some(doors);
        }
        // `Zombie.finalizeSpawn` (`Zombie`) for the whole family
        // (`Husk`/`Drowned`/`ZombieVillager`/`ZombifiedPiglin` inherit it).
        "minecraft:zombie"
        | "minecraft:husk"
        | "minecraft:drowned"
        | "minecraft:zombie_villager"
        | "minecraft:zombified_piglin" => {
            // `Zombie.finalizeSpawn` (`Zombie`): a `CONVERSION` (a cured zombie villager) rolls no
            // pick-up flag, skips the equipment pass below.
            let conversion = reason == "conversion";
            let loot = !conversion && random.next_float() < 0.55 * special;
            let group = out.unwrap_or(GroupData {
                zombie_baby: random.next_float() < 0.05,
                zombie_can_spawn_jockey: true,
                ageable_group_size: 0,
                llama_variant: None,
                horse_variant: None,
                spider_effect: None,
                tropical_variant: None,
                axolotl_variants: None,
            });
            out = Some(group);
            // `if (zombieData.isBaby) { setBaby(true); if (canSpawnJockey) { … } }` (`Zombie`): the 5% draw
            // rides a nearby free chicken; otherwise a second 5% draw spawns a chicken jockey. The chicken is placed after
            // the RNG write-back below, as the other jockeys are.
            if group.zombie_baby && group.zombie_can_spawn_jockey {
                zombie_jockey = if random.next_float() < 0.05 {
                    Some(ZombieJockey::NearbyChicken)
                } else if random.next_float() < 0.05 {
                    Some(ZombieJockey::NewChicken)
                } else {
                    None
                };
            }
            let doors = random.next_float() < special * 0.1;
            // `Zombie.populateDefaultEquipmentSlots` (`Zombie`), per override.
            // Zombie, Husk and ZombieVillager call `super` (the `Mob` armour roll)
            // and then the iron-tool roll; Drowned (`Drowned`) and ZombifiedPiglin
            // (`ZombifiedPiglin`) replace the whole method.
            // `Zombie`: a conversion runs neither the populate nor the enchant pass.
            if !conversion {
                let armour = if name == "minecraft:drowned" {
                    // `nextFloat() > 0.9` → trident when `nextInt(16) < 10`, else a fishing rod.
                    if random.next_float() > 0.9 {
                        main_hand = Some(if random.next_int_bound(16) < 10 {
                            "minecraft:trident"
                        } else {
                            "minecraft:fishing_rod"
                        });
                    }
                    [None; 4]
                } else if name == "minecraft:zombified_piglin" {
                    main_hand = Some(if random.next_int_bound(20) == 0 {
                        "minecraft:golden_spear"
                    } else {
                        "minecraft:golden_sword"
                    });
                    [None; 4]
                } else {
                    let armour = crate::mobs::equipment::populate_default_armour(&mut random, special, hard);
                    // `Zombie`: the iron-tool roll.
                    let chance = if hard { 0.05 } else { 0.01 };
                    if random.next_float() < chance {
                        main_hand = Some(match random.next_int_bound(6) {
                            0 => "minecraft:iron_sword",
                            1 => "minecraft:iron_spear",
                            _ => "minecraft:iron_shovel",
                        });
                    }
                    armour
                };
                // `Zombie.populateDefaultEquipmentEnchantments` (`Zombie`) →
                // `Mob.populateDefaultEquipmentEnchantments` (`Mob`).
                let mut gear = crate::mobs::equipment::gear_of(main_hand, armour);
                crate::mobs::equipment::enchant_spawn_equipment(&mut gear, &mut random, special);
                spawn_gear = Some(gear);
            }
            // `Zombie.handleAttributes` (`Zombie`) draws from `this.random`, the zombie's own stream, not the
            // level's: the reinforcement chance, the knockback bonus, the follow-range bonus, then the leader roll
            // (`difficultyModifier * 0.05F`) and its two bonuses. A leader heals to full and breaks doors.
            let zombie_roll = server.entity_random(eid).map(|er| {
                let reinforcements = er.next_f64() * 0.10000000149011612;
                let knockback_res = er.next_f64() * 0.05000000074505806;
                let follow_bonus = er.next_f64() * 1.5 * special as f64;
                let leader = (er.next_f32() < special * 0.05)
                    .then(|| (er.next_f64() * 0.25 + 0.5, er.next_f64() * 3.0 + 1.0));
                (reinforcements, knockback_res, follow_bonus, leader)
            });
            zombie_attrs = zombie_roll;
            // `Drowned.finalizeSpawn` (`Drowned`), after `super`: an empty offhand takes a nautilus
            // shell with a guaranteed drop, at a 3% roll.
            if !conversion && name == "minecraft:drowned" && random.next_float() < 0.03 {
                spawn_offhand = true;
            }
            // `Drowned.finalizeSpawn`'s zombie-nautilus jockey roll (`Drowned`): a
            // NATURAL/STRUCTURE drowned whose main hand is a trident rolls 50% for a
            // `zombie_nautilus` mount — never a baby, never inside
            // `#more_frequent_drowned_spawns`. Vanilla's `getMainHandItem()` reads
            // the slot AFTER `populateDefaultEquipmentSlots`, so a rolled main_hand
            // wins; an empty roll leaves whatever the spawn NBT already equipped.
            if !conversion && name == "minecraft:drowned" && matches!(reason, "natural" | "structure") {
                let holds_trident = match main_hand {
                    Some(item) => item == "minecraft:trident",
                    None => server.entity_of(eid).is_some_and(|e| {
                        matches!(
                            &e.data,
                            EntData::Mob(m)
                                if m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND]
                                    .item
                                    .name()
                                    == "minecraft:trident"
                        )
                    }),
                };
                let will_be_baby = group.zombie_baby
                    || server.entity_of(eid).is_some_and(|e| {
                        matches!(&e.data, EntData::Mob(m) if m.variant.is_baby())
                    });
                if holds_trident
                    && random.next_float() < 0.5
                    && !will_be_baby
                    && !biome_is(server, level_id, pos, "minecraft:more_frequent_drowned_spawns")
                {
                    drowned_nautilus_jockey = true;
                }
            }
            // `if (zombieData.isBaby) setBaby(true)` (`Zombie`): the flag is only ever raised, so a
            // converted baby (`convertCommon` already copied it) or an NBT-set baby stays one.
            baby = group.zombie_baby.then_some(true);
            if !conversion {
                pick_up_loot = Some(loot);
            }
            can_break_doors = Some(doors);
            if name == "minecraft:husk" {
                // `Husk.finalizeSpawn` (`Husk`) re-rolls the loot
                // flag before its camel-husk pass.
                pick_up_loot = Some(random.next_float() < 0.55 * special);
                // `Husk`: `triedToSpawnCamelHusk` is `reason != NATURAL`, so only a
                // natural husk tries; it needs `level.noCollision(CAMEL_HUSK.getSpawnAABB(
                // blockX + 0.5, blockY, blockZ + 0.5))`, then a 10% roll.
                if reason == "natural" {
                    if let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) {
                        let camel_type = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:camel_husk")
                            .unwrap_or(0) as u16;
                        let block_y = feet.y.floor();
                        let aabb = spawn_aabb(
                            camel_type,
                            feet.x.floor() + 0.5,
                            block_y,
                            feet.z.floor() + 0.5,
                        );
                        if no_collision(server, level_id, aabb) && random.next_float() < 0.1 {
                            camel_rider = true;
                            // `setItemSlot(MAINHAND, IRON_SPEAR)` (`Husk`).
                            main_hand = Some("minecraft:iron_spear");
                        }
                    }
                }
            }
        }
        // `AbstractSkeleton.finalizeSpawn` (`AbstractSkeleton`):
        // `populateDefaultEquipmentSlots` (a bow) + `setCanPickUpLoot`.
        // `Parched` is an `AbstractSkeleton` too (26.3), so it takes the bow and armour pass.
        "minecraft:skeleton" | "minecraft:stray" | "minecraft:bogged" | "minecraft:parched" => {
            // `AbstractSkeleton.populateDefaultEquipmentSlots` (`AbstractSkeleton`):
            // `super` (the armour roll), then the bow; the enchant pass follows, then
            // `setCanPickUpLoot`.
            let armour = crate::mobs::equipment::populate_default_armour(&mut random, special, hard);
            let mut gear = crate::mobs::equipment::gear_of(Some("minecraft:bow"), armour);
            crate::mobs::equipment::enchant_spawn_equipment(&mut gear, &mut random, special);
            spawn_gear = Some(gear);
            pick_up_loot = Some(random.next_float() < 0.55 * special);
        }
        // `WitherSkeleton.finalizeSpawn` (`WitherSkeleton`) — the
        // inherited skeleton pass with a stone sword and ATTACK_DAMAGE 4.0.
        "minecraft:wither_skeleton" => {
            main_hand = Some("minecraft:stone_sword");
            pick_up_loot = Some(random.next_float() < 0.55 * special);
        }
        // `Vindicator.finalizeSpawn` (`Vindicator`) — the axe,
        // the door-navigation flag (not modelled) and the equipment
        // enchantments (providers not modelled); `Pillager.finalizeSpawn`
        // (`Pillager`) — the crossbow;
        // `Illusioner.finalizeSpawn` (`Illusioner`) — the bow.
        // `PatrollingMonster.finalizeSpawn` (`PatrollingMonster`):
        // the 6% patrol-leader roll + banner (applied below).
        "minecraft:vindicator"
        | "minecraft:pillager"
        | "minecraft:evoker"
        | "minecraft:illusioner" => {
            // `PatrollingMonster.finalizeSpawn`'s 6% leader roll; the
            // equipment/banner writes run in the apply block below
            // (`illager::finalize_spawn`). The roll is only DRAWN for the
            // other reasons — `PatrolSpawner.spawnPatrolMember` creates with
            // `EntitySpawnReason.PATROL`, so a patrol's members never roll
            // (`PatrollingMonster`), which keeps the patrol's
            // leader the single one `PatrolSpawner` itself marks.
            let patrol_reason = matches!(reason, "patrol" | "event" | "structure");
            patrol_leader_roll = Some(if patrol_reason { false } else { random.next_float() < 0.06 });
            // `populateDefaultEquipmentSlots` and `populateDefaultEquipmentEnchantments` for the
            // natural and command spawns (the raid path runs `illager::finalize_spawn`).
            // `Pillager`: a crossbow with the weapon pass and the 1-in-300 crossbow
            // enchant. `Vindicator`: an iron axe unless `getCurrentRaid() != null`;
            // a raid raider is joined before its finalize (`Raid`), so the raid path
            // never reaches this arm.
            match name {
                "minecraft:pillager" => {
                    let mut gear = crate::mobs::equipment::gear_of(Some("minecraft:crossbow"), [None; 4]);
                    crate::mobs::equipment::enchant_pillager_crossbow(&mut gear, &mut random, special);
                    spawn_gear = Some(gear);
                }
                "minecraft:vindicator" => {
                    let mut gear = crate::mobs::equipment::gear_of(Some("minecraft:iron_axe"), [None; 4]);
                    crate::mobs::equipment::enchant_spawn_equipment(&mut gear, &mut random, special);
                    spawn_gear = Some(gear);
                }
                _ => {}
            }
        }
        // `Ravager.finalizeSpawn` inherits `Raider.finalizeSpawn`
        // (`Raider`): joinable for every spawn reason.
        "minecraft:ravager" => {
            raider_can_join = true;
        }
        // `Vex.populateDefaultEquipmentSlots` (`Vex`): an iron
        // sword with drop chance 0.
        "minecraft:vex" => {
            vex_sword = true;
            // `Vex.populateDefaultEquipmentSlots` (`Vex`) then the weapon pass
            // (`Vex`). The drop chance 0 is set in `illager::finalize_spawn`.
            let mut gear = crate::mobs::equipment::gear_of(Some("minecraft:iron_sword"), [None; 4]);
            crate::mobs::equipment::enchant_spawn_equipment(&mut gear, &mut random, special);
            spawn_gear = Some(gear);
        }
        "minecraft:slime" | "minecraft:magma_cube" => {
            // `AbstractCubeMob.setSpawnSize` (26.2 hoists the roll out of
            // `Slime.finalizeSpawn`; values identical — `nextInt(3)`,
            // `0.5F * difficulty.getSpecialMultiplier()`, `1 << sizeScale`,
            // `cubemob/AbstractCubeMob`). Both cube mobs draw it
            // (`MagmaCube` inherited the roll in 26.1.2 and gets the hoisted
            // pass in 26.2, `cubemob/MagmaCube`); drawing it for
            // magma cubes keeps the shared stream aligned.
            let mut size_scale = random.next_int_bound(3);
            if size_scale < 2 && random.next_float() < 0.5 * special {
                size_scale += 1;
            }
            slime_size = Some(1 << size_scale);
        }
        "minecraft:sulfur_cube" => {
            // `AgeableMob.finalizeSpawn` (`AgeableMob`) threads
            // `AgeableMobGroupData` through the spawn pack: the first spawn
            // has group size 0 and never rolls, later ones roll the 5%
            // `getBabySpawnChance()` (`AgeableMobGroupData`'s default).
            // `SulfurCube.setSpawnSize` (`SulfurCube`) reads
            // `isBaby()` (NBT-loaded age OR the roll below) and sets size 1
            // (baby) / 2 (adult) — NO `AbstractCubeMob.setSpawnSize` size
            // roll, so no RNG draw here; the size is derived in the apply
            // block once the age is final.
            let mut group = out.unwrap_or_default();
            let is_baby = group.ageable_group_size > 0 && random.next_float() <= 0.05;
            group.ageable_group_size += 1;
            out = Some(group);
            baby = Some(is_baby);
        }
        "minecraft:sheep" => {
            // `Sheep.finalizeSpawn` → `getRandomSheepColor` → the biome's
            // `SheepColorSpawnRules` weighted list.
            sheep_color = Some(random_sheep_color(server, level_id, pos, &mut random));
        }
        // `Horse.randomizeAttributes` (`Horse`) and
        // `SkeletonHorse.randomizeAttributes` (`SkeletonHorse`):
        // health from `generateMaxHealth(random::nextInt)` (two `nextInt`
        // draws, 8 then 9), speed from `generateSpeed(random::nextDouble)`
        // and jump from `generateJumpStrength(random::nextDouble)` — three
        // `nextDouble` draws each, in that order (`AbstractHorse`).
        // `AbstractChestedHorse.randomizeAttributes`
        // (`AbstractChestedHorse`) draws only the health pair, and
        // `ZombieHorse`/`SkeletonHorse` keep their own generators.
        "minecraft:horse" => {
            horse_attrs = Some((
                f64::from(15.0
                    + random.next_int_bound(8) as f32
                    + random.next_int_bound(9) as f32),
                (0.449_999_988_079_071_04
                    + random.next_double() * 0.3
                    + random.next_double() * 0.3
                    + random.next_double() * 0.3)
                    * 0.25,
                0.400_000_005_960_464_5
                    + random.next_double() * 0.2
                    + random.next_double() * 0.2
                    + random.next_double() * 0.2,
            ));
            let coat = match out.and_then(|g| g.horse_variant) {
                Some(c) => c,
                None => random.next_int_bound(7),
            };
            let markings = random.next_int_bound(5);
            horse_variant = Some((coat & 0xFF) | ((markings & 0xFF) << 8));
            out = Some(GroupData {
                horse_variant: Some(coat),
                ..out.unwrap_or_default()
            });
        }
        "minecraft:skeleton_horse" => {
            // `SkeletonHorse.randomizeAttributes` (`SkeletonHorse`)
            // re-rolls ONLY the jump strength: it does not call
            // `AbstractHorse`'s health/speed.randomization. Speed and health
            // therefore keep the base attributes
            // (`Animal.createAnimalAttributes` + the skeleton-horse set).
            let jump = 0.400_000_005_960_464_5
                + random.next_double() * 0.2
                + random.next_double() * 0.2
                + random.next_double() * 0.2;
            horse_attrs = Some((0.0, 0.0, jump));
        }
        "minecraft:donkey" | "minecraft:mule" | "minecraft:llama" | "minecraft:trader_llama" => {
            // `Llama.finalizeSpawn` (`Llama`), inherited by
            // `TraderLlama`: `setRandomStrength` (a 4% roll for max 5,
            // else 3, then `1 + nextInt(max)`), then the variant reused from the
            // pack's `LlamaGroupData` or rolled with `Util.getRandom` over
            // `Variant.values()` (4 entries, `Llama`).
            if matches!(name, "minecraft:llama" | "minecraft:trader_llama") {
                let max_strength = if random.next_float() < 0.04 { 5 } else { 3 };
                let strength = 1 + random.next_int_bound(max_strength);
                let variant = match out.and_then(|g| g.llama_variant) {
                    Some(v) => v,
                    None => random.next_int_bound(4),
                };
                llama_roll = Some((strength, variant));
                out = Some(GroupData {
                    llama_variant: Some(variant),
                    ..out.unwrap_or_default()
                });
            }
            // `AbstractChestedHorse.randomizeAttributes`: health
            // only, the same two `nextInt` draws.
            horse_attrs = Some((
                f64::from(15.0
                    + random.next_int_bound(8) as f32
                    + random.next_int_bound(9) as f32),
                0.0,
                0.0,
            ));
        }
        "minecraft:zombie_horse" => {
            // `ZombieHorse.randomizeAttributes` (`ZombieHorse`):
            // jump strength then speed, three `nextDouble` draws each — NO
            // health (`generateZombieHorseJumpStrength`,
            // `generateZombieHorseSpeed`).
            let jump = 0.5
                + random.next_double() * 0.066_666_666_666_666_67
                + random.next_double() * 0.066_666_666_666_666_67
                + random.next_double() * 0.066_666_666_666_666_67;
            let speed = (9.0
                + random.next_double() * 1.0
                + random.next_double() * 1.0
                + random.next_double() * 1.0)
                / 42.159_999_847_412_11;
            horse_attrs = Some((0.0, speed, jump));
        }
        "minecraft:cow" | "minecraft:pig" | "minecraft:chicken" | "minecraft:wolf" | "minecraft:cat" => {
            // `VariantUtils.selectVariantToSpawn` (`Cow`, `Pig`, `Chicken`, `Wolf`, `Cat`): the biome
            // variant for this position's biome, drawn before the sound variant (`sounds::pick_biome_variant`).
            visual_variant_pick = crate::mobs::sounds::pick_biome_variant(server, level_id, pos, name, &mut random);
            // `pickRandomSoundVariant(level.getRandom())` (`Cow`): `list.get(nextInt(size))` over the family's
            // synced sound-variant registry.
            let family = crate::mobs::sounds::sound_variant_family(name);
            let count = crate::mobs::sounds::sound_variant_count(family);
            if count > 0 {
                sound_variant_pick = Some(random.next_int_bound(count));
            }
        }
        // `Piglin.finalizeSpawn` (`Piglin`): a non-structure
        // spawn rolls 20% baby; a non-baby then draws `createSpawnWeapon`
        // (`Piglin`: 50% crossbow, else 1-in-10 golden spear,
        // else golden sword — that roll is on the entity-local RNG in
        // vanilla, the level random is used here), `PiglinAi.initMemories`
        // (`PiglinAi`: `HUNTED_RECENTLY` for
        // `TIME_BETWEEN_HUNTS.sample`, 600-2400 ticks), and
        // `populateDefaultEquipmentSlots` (`Piglin`: adults wear
        // gold helmet/chest/legs/boots, 10% each, in that order).
        // `PiglinBrute.finalizeSpawn` (`PiglinBrute`):
        // `PiglinBruteAi.initMemories` (HOME at the spawn position) + golden
        // axe. `Hoglin.finalizeSpawn` (`Hoglin`) and
        // `Zoglin.finalizeSpawn` (`Zoglin`): 20% baby.
        // `Strider.finalizeSpawn` (`Strider`): an adult draws
        // 1-in-30 for a zombified-piglin jockey — riding is out of scope, so
        // the draw is consumed and discarded to keep the stream aligned.
        // `Goat.finalizeSpawn` (`Goat`): the 2% screaming roll,
        // the 10% one-horn roll and `GoatAi.initMemories`.
        "minecraft:goat" => {
            goat_finalize = true;
            baby = Some(false);
        }
        // `Frog.finalizeSpawn` (`Frog`): the variant from the
        // biome's warm/cold frog tags.
        "minecraft:frog" => {
            frog_finalize = true;
        }
        // `TropicalFish.finalizeSpawn` (`TropicalFish`).
        "minecraft:tropical_fish" => {
            tropical_finalize = true;
        }
        // `Axolotl.finalizeSpawn` (`Axolotl`).
        "minecraft:axolotl" => {
            axolotl_finalize = true;
        }
        // `Spider.finalizeSpawn` (`Spider`). `CaveSpider` overrides it to return the
        // group data alone (`CaveSpider`), so only `minecraft:spider` rolls here: the
        // skeleton-jockey roll (`nextInt(100) == 0`) then the hard-mode effect roll on a
        // fresh group (`groupData == null`).
        "minecraft:spider" => {
            spider_jockey = random.next_int_bound(100) == 0;
            spider_effect_roll = out.is_none();
            // `groupData` is the pack's `SpiderEffectsGroupData` (`Spider`): a member that joins a pack takes
            // its effect; the first spider creates the group (the roll comes after the write-back below).
            spider_group_effect = out.as_ref().and_then(|g| g.spider_effect);
            out = Some(out.unwrap_or_default());
        }
        "minecraft:piglin" | "minecraft:piglin_brute" | "minecraft:hoglin" | "minecraft:zoglin" | "minecraft:strider" => {
            match name {
                "minecraft:piglin" => {
                    // `if (spawnReason != STRUCTURE) { if (nextFloat < 0.2F) setBaby(true); else if (isAdult()) weapon }`
                    // (`Piglin`): a structure piglin draws neither, and is an adult.
                    let structure = reason == "structure";
                    let b = !structure && random.next_float() < 0.2;
                    if !structure {
                        baby = Some(b);
                    }
                    if !b && !structure {
                        let weapon = if random.next_float() < 0.5 {
                            "minecraft:crossbow"
                        } else if random.next_int_bound(10) == 0 {
                            "minecraft:golden_spear"
                        } else {
                            "minecraft:golden_sword"
                        };
                        main_hand = Some(weapon);
                    }
                    // `PiglinAi.initMemories` runs for babies too.
                    let (lo, hi) = crate::mobs::piglin::TIME_BETWEEN_HUNTS;
                    piglin_hunted_ttl = Some((lo + random.next_int_bound(hi - lo + 1)) as i64);
                    if !b {
                        // `populateDefaultEquipmentSlots` — adults only.
                        let items = [
                            "minecraft:golden_helmet",
                            "minecraft:golden_chestplate",
                            "minecraft:golden_leggings",
                            "minecraft:golden_boots",
                        ];
                        let mut armor: [Option<&'static str>; 4] = [None; 4];
                        for (slot, item) in armor.iter_mut().zip(items) {
                            if random.next_float() < 0.1 {
                                *slot = Some(item);
                            }
                        }
                        piglin_armor = Some(armor);
                        // `Piglin.finalizeSpawn` → `populateDefaultEquipmentEnchantments`
                        // (`Piglin`): the weapon pass, then the armour pass.
                        let mut gear = crate::mobs::equipment::gear_of(main_hand, armor);
                        crate::mobs::equipment::enchant_spawn_equipment(&mut gear, &mut random, special);
                        spawn_gear = Some(gear);
                    }
                }
                "minecraft:piglin_brute" => {
                    // `PiglinBruteAi.initMemories` (`PiglinBruteAi`).
                    brute_home = true;
                    main_hand = Some("minecraft:golden_axe");
                }
                "minecraft:hoglin" | "minecraft:zoglin" => {
                    baby = Some(random.next_float() < 0.2);
                }
                _ => {
                    // `Strider.finalizeSpawn` (`Strider`, 26.3). A baby strider
                    // (`isBaby()` on entry, set by a jockey spawn) returns `super` at once
                    // . Otherwise `nextInt(30) == 0 && isSpawningMonsters()` picks a
                    // zombified-piglin jockey, whose `getSpawnAsBabyOdds` roll
                    // (`Zombie`) is drawn right here; else `nextInt(10) == 0` picks a
                    // baby strider. The rider is spawned after the RNG write-back.
                    let baby_on_entry = server
                        .entity_of(eid)
                        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if mobs::mob_is_baby(m)));
                    if !baby_on_entry {
                        let spawning_monsters = is_spawning_monsters(server);
                        if random.next_int_bound(30) == 0 && spawning_monsters {
                            let baby = random.next_float() < 0.05;
                            strider_jockey = Some(StriderJockey::ZombifiedPiglin { baby });
                        } else if random.next_int_bound(10) == 0 {
                            strider_jockey = Some(StriderJockey::Baby);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    // `AgeableMob.finalizeSpawn` (`AgeableMob`): with group data
    // present (the first spawn of a pack always creates it, so only a
    // standalone spawn with no group has size 0), a group that already has a
    // member and a roll at or below the chance makes this one a baby; the
    // group size then grows by one either way.
    let ageable_rolled_baby = if let Some(chance) = ageable_baby_chance {
        let mut group = out.unwrap_or_default();
        let is_baby = group.ageable_group_size > 0 && random.next_float() <= chance;
        group.ageable_group_size += 1;
        out = Some(group);
        Some(is_baby)
    } else {
        None
    };
    server.level_mut(level_id).world_ticks.random = random;
    if let Some(jockey) = strider_jockey {
        spawn_strider_jockey(server, eid, difficulty, jockey);
    }
    // `Spider.finalizeSpawn`: the skeleton jockey, then the effect roll,
    // both on the level stream after the write-back, in vanilla's order.
    if spider_jockey {
        spawn_skeleton_jockey(server, eid, difficulty, reason);
    }
    if let Some(jockey) = zombie_jockey {
        spawn_zombie_chicken_jockey(server, eid, jockey, reason);
    }
    if drowned_nautilus_jockey {
        spawn_drowned_nautilus_jockey(server, eid, difficulty, reason);
    }
    if let Some(index) = sound_variant_pick {
        let family = crate::mobs::sounds::sound_variant_family(name);
        crate::mobs::sounds::set_sound_variant(server, eid, family, index);
    }
    if let Some(variant) = visual_variant_pick {
        crate::mobs::sounds::set_visual_variant(server, eid, Some(variant.to_string()));
    }
    if spider_effect_roll {
        // `if (groupData == null) { … if (HARD && nextFloat < 0.1 * special) setRandomEffect(random) }` (`Spider`):
        // the fresh group keeps the roll, and the spider it was made for applies it below.
        let rolled = if hard { roll_spider_effect(server, level_id, special) } else { None };
        spider_group_effect = rolled;
        out = out.map(|g| GroupData { spider_effect: rolled, ..g });
    }
    // `if (effect != null) this.addEffect(new MobEffectInstance(effect, -1))` (`Spider`), for every member.
    if let Some(name) = spider_group_effect {
        if let Some(effect) = mc_rules::effects::MobEffect::from_name(name) {
            let instance = mc_rules::effects::MobEffectInstance::new(effect, -1);
            crate::mobs::apply_effect_to(server, eid, instance);
        }
    }
    // The per-type arms above may already have decided the age (zombie/piglin
    // families roll their own 20%, `sulfur_cube` its own 5%, and the ones
    // that `setAge` directly). `AgeableMob`'s roll only applies where nothing
    // else spoke, and never turns an adult back into a baby.
    if baby.is_none()
        && let Some(true) = ageable_rolled_baby
    {
        baby = Some(true);
    }

    if camel_rider {
        crate::mobs::zombie::spawn_camel_husk_rider(server, eid, reason);
    }
    if tropical_finalize {
        // The group data the fish finalize reads and writes is the one this call returns (`out`), so the next fish of the
        // pack sees the variant the first one picked (`TropicalFishGroupData`, `TropicalFish`).
        finalize_tropical_fish(server, eid, &mut out);
    }
    if axolotl_finalize {
        // `finalize_spawn` carries no spawn-reason string on this path: the `BUCKET` return is taken at the top of
        // `finalize_spawn_for_reason`, and a bucket-spawned axolotl never reaches here.
        // `AxolotlGroupData` is its own group data (`shouldSpawnBaby = false`, so no `AgeableMob` roll ran for it):
        // the group size and variants live in `out`.
        crate::mobs::axolotl::finalize_spawn(server, eid, "", &mut out);
    }
    if frog_finalize {
        crate::mobs::frog::finalize_spawn(server, eid);
    }
    if goat_finalize {
        let is_baby = server
            .entity_of(eid)
            .map(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => m.age < 0,
                _ => false,
            })
            .unwrap_or(false);
        crate::mobs::goat::finalize_spawn(server, eid, is_baby);
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            // `Mob.finalizeSpawn` (`Mob`): the follow-range bonus is an ADD_MULTIPLIED_BASE modifier, and the
            // state's follow range is the attribute's value.
            mob.living.attributes.ensure(&mc_rules::attributes::FOLLOW_RANGE).add_or_replace_permanent_modifier(
                mc_rules::attributes::AttributeModifier {
                    id: "minecraft:random_spawn_bonus".to_string(),
                    amount: bonus,
                    operation: mc_rules::attributes::ModifierOp::AddMultipliedBase,
                },
            );
            mob.ai.state.follow_range = mob.living.attributes.value_now("follow_range");
            // The illager family's equipment + banner
            // (`Vindicator.finalizeSpawn`, `PatrollingMonster.finalizeSpawn`).
            if let Some(roll) = patrol_leader_roll {
                crate::mobs::illager::finalize_spawn(mob, roll);
            }
            if vex_sword {
                crate::mobs::illager::finalize_spawn(mob, false);
            }
            if raider_can_join
                && let Some(r) = crate::raids::raider_mut(mob)
            {
                r.can_join_raid = true;
            }
            // `finalizeVillagerType` (`VillagerDataHolder`).
            if let Some(t) = villager_type {
                if let beichen_player::entity::living::MobVariant::Villager { kind, finalized, .. } =
                    &mut mob.variant
                {
                    *kind = t.to_string();
                    *finalized = true;
                }
            }
            if let Some(b) = baby {
                let zombie_family = set_zombie_baby(&mut mob.variant, b);
                set_nether_baby(mob, b);
                // `AgeableMob.finalizeSpawn`'s `setAge(getBabyStartAge())`
                // (`AgeableMob`) — only fires on a positive roll;
                // an NBT-loaded age (`/summon {Age:-24000}`) is kept.
                // `AgeableMob.setAge(this.getBabyStartAge())`
                // (`AgeableMob`, `BABY_START_AGE` -24000) applies
                // to EVERY ageable type — this used to be sulfur-cube-only,
                // so a rolled baby cow stayed an adult.
                if b && mob.is_ageable() {
                    mob.age = -24000;
                }
                // `Zombie.setBaby` (`Zombie`) and `Piglin.setBaby`
                // (`Piglin`): babies carry the transient `minecraft:baby`
                // speed modifier, `ADD_MULTIPLIED_BASE` +0.5 for the zombie family and
                // +0.2 for piglins. `Zoglin` and `Hoglin` add none. The baby dimensions
                // live in `dims()`.
                if b {
                    if zombie_family {
                        crate::mobs::add_baby_speed_modifier(mob, 0.5);
                    } else if matches!(mob.variant, beichen_player::entity::living::MobVariant::Piglin { .. }) {
                        crate::mobs::add_baby_speed_modifier(mob, 0.20000000298023224);
                    }
                }
            }
            // `X.randomizeAttributes(random)` (`Horse`,
            // `AbstractChestedHorse`, `SkeletonHorse`,
            // `ZombieHorse`): `setBaseValue` on the attribute map,
            // so the health bonus follows the new maximum.
            if let Some((health, speed, jump)) = horse_attrs {
                use mc_rules::attributes as attr;
                if health > 0.0 {
                    mob.living.attributes.ensure(&attr::MAX_HEALTH).set_base_value(health);
                    mob.living.health = health as f32;
                }
                if speed > 0.0 {
                    mob.living.attributes.ensure(&attr::MOVEMENT_SPEED).set_base_value(speed);
                }
                if jump > 0.0 {
                    mob.living.attributes.ensure(&attr::JUMP_STRENGTH).set_base_value(jump);
                }
                mob.attr_idx = beichen_player::entity::living::AttrIdx::from_map(&mob.living.attributes);
            }
            if let Some(packed) = horse_variant {
                if let beichen_player::entity::living::MobVariant::Horse { variant, .. } = &mut mob.variant {
                    *variant = packed;
                }
            }
            // `Llama.setStrength`/`setVariant` (`Llama`,
            // ): the roll taken in the arm above.
            if let Some((strength, variant)) = llama_roll {
                if let beichen_player::entity::living::MobVariant::Llama { strength: s, llama_variant: v, .. }
                | beichen_player::entity::living::MobVariant::TraderLlama { strength: s, llama_variant: v, .. } =
                    &mut mob.variant
                {
                    *s = strength;
                    *v = variant;
                }
            }
            if let Some(loot) = pick_up_loot {
                mob.can_pick_up_loot = loot;
            }
            if let Some(doors) = can_break_doors {
                crate::mobs::zombie::set_can_break_doors(mob, doors);
            }
            if let Some(item_name) = main_hand {
                if let Some(item) = mc_data::item::Item::from_name(item_name) {
                    mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] =
                        mc_protocol::item::ItemStack {
                            item,
                            count: 1,
                            patch: Default::default(),
                        };
                }
            }
            if name == "minecraft:wither_skeleton" {
                crate::mobs::skeleton::wither_finalize_spawn(mob);
            }
            if name == "minecraft:dolphin" {
                crate::mobs::water::dolphin_finalize_spawn(mob);
            }
            // Piglin-family spawn state (`Piglin.finalizeSpawn` /
            // `PiglinBrute.finalizeSpawn`, see the draw arm above).
            if let Some(armor) = piglin_armor {
                use beichen_player::entity::living::{SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS};
                let slots = [SLOT_HEAD, SLOT_CHEST, SLOT_LEGS, SLOT_FEET];
                for (slot, item_name) in slots.into_iter().zip(armor.into_iter()) {
                    if let Some(item_name) = item_name {
                        if let Some(item) = mc_data::item::Item::from_name(item_name) {
                            mob.living.equipment[slot] = mc_protocol::item::ItemStack {
                                item,
                                count: 1,
                                patch: Default::default(),
                            };
                        }
                    }
                }
            }
            // Spawn gear from the type's populate and enchant passes. Applied after the armour
            // writes above so the enchanted pieces survive.
            if let Some(gear) = spawn_gear {
                use beichen_player::entity::living::{SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND};
                for (slot, stack) in [SLOT_MAINHAND, SLOT_HEAD, SLOT_CHEST, SLOT_LEGS, SLOT_FEET].into_iter().zip(gear) {
                    if let Some(stack) = stack {
                        mob.living.equipment[slot] = stack;
                    }
                }
            }
            if spawn_offhand {
                if let Some(stack) = crate::mobs::equipment::stack_of("minecraft:nautilus_shell") {
                    // `setItemSlot(OFFHAND, NAUTILUS_SHELL)` + `setGuaranteedDrop(OFFHAND)` (`Drowned`).
                    mob.living.equipment[beichen_player::entity::living::SLOT_OFFHAND] = stack;
                    mob.living.drop_chances[beichen_player::entity::living::SLOT_OFFHAND] = 2.0;
                }
            }
            if let Some(ttl) = piglin_hunted_ttl {
                if let Some(brain) = &mut mob.ai.brain {
                    brain.set_with_expiry(
                        mc_ai::brain::MemoryModuleType::HuntedRecently,
                        mc_ai::brain::MemoryValue::Bool(true),
                        ttl,
                    );
                }
            }
            if brute_home {
                crate::mobs::piglin::init_memories_brute(mob, pos);
            }
            if let Some((reinforcements, knockback_res, follow_bonus, leader)) = zombie_attrs {
                use mc_rules::attributes as attr;
                use mc_rules::attributes::{AttributeModifier, ModifierOp};
                // `Zombie.handleAttributes` (`Zombie`): the chance is the base (`randomizeReinforcementsChance`,
                // ); the knockback bonus is ADD_VALUE, the follow bonus ADD_MULTIPLIED_TOTAL,
                // the leader's chance bonus ADD_VALUE and health bonus ADD_MULTIPLIED_TOTAL, all
                // `addOrReplacePermanentModifier` by id. A leader heals to its new max health unless the reason is
                // CONVERSION, LOAD or DIMENSION_TRAVEL, and breaks doors.
                let modifier = |id: &str, amount: f64, operation: ModifierOp| AttributeModifier {
                    id: id.to_string(),
                    amount,
                    operation,
                };
                mob.living
                    .attributes
                    .ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE)
                    .set_base_value(reinforcements);
                mob.living.attributes.ensure(&attr::KNOCKBACK_RESISTANCE).add_or_replace_permanent_modifier(modifier(
                    "minecraft:random_spawn_bonus",
                    knockback_res,
                    ModifierOp::AddValue,
                ));
                if follow_bonus > 1.0 {
                    mob.living.attributes.ensure(&attr::FOLLOW_RANGE).add_or_replace_permanent_modifier(modifier(
                        "minecraft:zombie_random_spawn_bonus",
                        follow_bonus,
                        ModifierOp::AddMultipliedTotal,
                    ));
                    mob.ai.state.follow_range = mob.living.attributes.value_now("follow_range");
                }
                if let Some((chance_bonus, health_bonus)) = leader {
                    mob.living.attributes.ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE).add_or_replace_permanent_modifier(
                        modifier("minecraft:leader_zombie_bonus", chance_bonus, ModifierOp::AddValue),
                    );
                    mob.living.attributes.ensure(&attr::MAX_HEALTH).add_or_replace_permanent_modifier(modifier(
                        "minecraft:leader_zombie_bonus",
                        health_bonus,
                        ModifierOp::AddMultipliedTotal,
                    ));
                    if !matches!(reason, "conversion" | "load" | "dimension_travel") {
                        mob.living.health = mob.living.attributes.value_now("max_health") as f32;
                    }
                    crate::mobs::zombie::set_can_break_doors(mob, true);
                }
            }
            // `SulfurCube.setSpawnSize` (`SulfurCube`): size 1
            // for `isBaby()` (NBT-loaded age or the group roll above) and 2
            // otherwise — no RNG draw.
            if matches!(mob.variant, beichen_player::entity::living::MobVariant::SulfurCube { .. }) {
                let size = if mob.age < 0 { 1 } else { 2 };
                if let beichen_player::entity::living::MobVariant::SulfurCube { size: s, .. } =
                    &mut mob.variant
                {
                    *s = size;
                }
                crate::mobs::cubemob::apply_size_attributes(
                    crate::mobs::cubemob::CubeKind::SulfurCube,
                    mob,
                    size,
                    size,
                );
            }
            if let Some(c) = sheep_color {
                if let beichen_player::entity::living::MobVariant::Sheep { color, .. } = &mut mob.variant {
                    *color = c;
                }
            }
        }
    }
    // `Slime`/`MagmaCube` natural spawns: `setSize` (`AbstractCubeMob.setSize`, `Slime.setSize`, `MagmaCube.setSize`), which
    // also gives a magma cube its ARMOR (`MagmaCube`) and keeps the feet while the box changes size.
    if let Some(size) = slime_size {
        crate::mobs::cubemob::set_size(server, eid, size);
    }
    // Metadata and equipment written here are broadcast once by the outer
    // `finalize_spawn_for_reason` (or the caller's own `sync_mob_since` diff).
    out
}

/// `SheepColorSpawnRules.getSheepColor` — the biome's temperature class picks
/// one of three configurations (`SheepColorSpawnRules`), each a
/// 100-weight list whose 82-weight entry is a nested 499:1 pick of a default
/// colour and pink.
fn random_sheep_color(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    pos: BlockPos,
    random: &mut LegacyRandomSource,
) -> u8 {
    let warm = biome_is(server, level_id, pos, "minecraft:spawns_warm_variant_farm_animals");
    let cold = biome_is(server, level_id, pos, "minecraft:spawns_cold_variant_farm_animals");
    // `(DyeColor id, weight)`; index 4 is the 82-weight `commonColors` entry.
    const TEMPERATE: &[(u8, i32)] = &[
        (15, 5),  // black
        (7, 5),   // gray
        (8, 5),   // light_gray
        (12, 3),  // brown
        (0, 82),  // white
    ];
    const WARM: &[(u8, i32)] = &[
        (7, 5),   // gray
        (8, 5),   // light_gray
        (0, 5),   // white
        (15, 3),  // black
        (12, 82), // brown
    ];
    const COLD: &[(u8, i32)] = &[
        (8, 5),   // light_gray
        (7, 5),   // gray
        (0, 5),   // white
        (12, 3),  // brown
        (15, 82), // black
    ];
    let table = if warm {
        WARM
    } else if cold {
        COLD
    } else {
        TEMPERATE
    };
    let default_color = table[4].0;
    let mut selection = random.next_int_bound(100);
    let mut chosen = default_color;
    for (color, weight) in table {
        selection -= weight;
        if selection < 0 {
            chosen = *color;
            break;
        }
    }
    if chosen == default_color && random.next_int_bound(500) == 0 {
        return 6; // pink
    }
    chosen
}

// ---------------------------------------------------------------------------
// spawnMobsForChunkGeneration (exposed for W9)
// ---------------------------------------------------------------------------

/// `NaturalSpawner.spawnMobsForChunkGeneration` (`NaturalSpawner`)
/// — the creature pass the chunk generator runs for a newly generated chunk
/// (`ChunkStatus.SPAWN` → `spawnOriginalMobs`). Exposed for the worldgen item
/// (W9); the region-loaded profiles never call it.
pub fn spawn_mobs_for_chunk_generation(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    biome: u16,
    cp: ChunkPos,
    random: &mut LegacyRandomSource,
    region_random: &mut mc_random::RandomSource,
) {
    let settings = mob_spawns_for_biome(biome);
    let mobs = settings.mobs(MobCategory::Creature);
    if mobs.is_empty() || !gamerules::get_bool(&server.core().gamerules, rules::SPAWN_MOBS) {
        return;
    }
    let xo = cp.x << 4;
    let zo = cp.z << 4;
    while random.next_float() < settings.creature_spawn_probability {
        let Some(data) = weighted_random(mobs, random).copied() else {
            break;
        };
        // `spawnerData.count().sample(random)` (`NaturalSpawner`): a
        // `ConstantInt.sample` consumes no draw (`ConstantInt`), so
        // the constant-count case must not burn a `nextInt(1)` — one extra
        // 31-bit draw per herd shifted every later pick in the chunk away from
        // vanilla's (type, count, position) sequence.
        let count = sample_spawner_count(&data, random);
        let mut group_data: Option<GroupData> = None;
        let mut x = xo + random.next_int_bound(16);
        let mut z = zo + random.next_int_bound(16);
        let start_x = x;
        let start_z = z;
        for _ in 0..count {
            let mut success = false;
            let mut attempts = 0;
            while !success && attempts < 4 {
                attempts += 1;
                let pos = get_top_non_colliding_pos(server, level_id, data.type_id, x, z);
                let rec = EntityType(data.type_id).record();
                if rec.can_summon && is_spawn_position_ok(server, level_id, data.type_id, pos) {
                    let width = rec.width as f64;
                    let fx = (x as f64).clamp(xo as f64 + width, xo as f64 + 16.0 - width);
                    let fz = (z as f64).clamp(zo as f64 + width, zo as f64 + 16.0 - width);
                    let aabb = spawn_aabb(data.type_id, fx, pos.y as f64, fz);
                    if no_collision(server, level_id, aabb)
                        && check_spawn_rules(
                            server,
                            level_id,
                            data.type_id,
                            BlockPos::new(fx as i32, pos.y, fz as i32),
                            // `SpawnPlacements.checkSpawnRules(..., level.getRandom())` (`NaturalSpawner
                            //  Java`): the WorldGenRegion's own random (`WorldGenRegion`),
                            // NOT the decoration `random` this pass also holds. Drawing the rules off the
                            // decoration stream shifted every later herd/type/position pick in the chunk
                            // (and left the region stream unadvanced, so the next rule read vanilla's
                            // earlier value).
                            region_random,
                            SpawnReason::Natural,
                        )
                    {
                        let feet = Vec3::new(fx, pos.y as f64, fz);
                        let _yaw = random.next_float() * 360.0;
                        if let Some(eid) =
                            mobs::summon_mob_raw(server, level_id, data.type_name(), feet)
                        {
                            // `mob.checkSpawnRules(CHUNK_GENERATION) && mob.checkSpawnObstruction(level)`
                            // (`NaturalSpawner`): the instance walk-target half at the mob's block
                            // position, then the obstruction box. A rejection leaves no entity behind, as in vanilla.
                            let block =
                                BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
                            if mob_instance_check_spawn_rules(server, level_id, data.type_id, block)
                                && check_spawn_obstruction(server, level_id, data.type_id, feet)
                            {
                                let difficulty = difficulty_instance(server, level_id, pos);
                                server.level_mut(level_id).world_ticks.random = *random;
                                group_data = finalize_spawn(server, eid, &difficulty, group_data);
                                *random = server.level(level_id).world_ticks.random;
                                success = true;
                            } else {
                                server.remove_entity(eid);
                            }
                        } else {
                            note_inert_type(data.type_id);
                        }
                    }
                }
                x += random.next_int_bound(5) - random.next_int_bound(5);
                z += random.next_int_bound(5) - random.next_int_bound(5);
                while x < xo || x >= xo + 16 || z < zo || z >= zo + 16 {
                    z = start_z + random.next_int_bound(5) - random.next_int_bound(5);
                    x = start_x + random.next_int_bound(5) - random.next_int_bound(5);
                }
            }
        }
    }
}

/// `NaturalSpawner.getTopNonCollidingPos` (`NaturalSpawner`).
fn get_top_non_colliding_pos(
    server: &beichen_state::ServerState,
    level_id: LevelId,
    type_id: u16,
    x: i32,
    z: i32,
) -> BlockPos {
    let level = server.level(level_id);
    let heightmap = placement_of(type_id).heightmap;
    let Some(lc) = level.world.chunk(ChunkPos::new(x >> 4, z >> 4)) else {
        return BlockPos::new(x, min_y(level), z);
    };
    let mut y = chunk_first_available(&lc.chunk, heightmap, x, z);
    // `dimensionType().hasCeiling()` — the overworld has no ceiling.
    if level.dimension_type == ceiling_dimension_type() {
        while !level.world.block_state(BlockPos::new(x, y, z)).is_air() {
            y -= 1;
        }
        while level.world.block_state(BlockPos::new(x, y, z)).is_air() && y > min_y(level) {
            y -= 1;
        }
    }
    // `SpawnPlacementTypes.ON_GROUND.adjustSpawnPosition`
    // (`SpawnPlacementTypes`): move down when the block below is
    // `isPathfindable(LAND)`. The extractor has no `isPathfindable` column
    // yet, so this uses the equivalent check for the LAND-pathfindable block
    // families that matter here (air/fluids/leaves; `BlockBehaviour
    // .isPathfindable` defaults to false and the plant/redstone overrides are
    // not LAND-pathfindable). Only reachable from the chunk-generation path.
    if placement_of(type_id).placement == Placement::OnGround {
        let below = BlockPos::new(x, y - 1, z);
        let below_state = level.world.block_state(below);
        let pathfindable_land = below_state.is_air()
            || below_state.physics().has_fluid
            || below_state.block().name().ends_with("_leaves");
        if pathfindable_land {
            return below;
        }
    }
    BlockPos::new(x, y, z)
}

/// `minecraft:lava` / `minecraft:flowing_lava` fluid registry ids.
fn lava_fluid_id() -> u16 {
    mc_data::registry::protocol_id("minecraft:fluid", "minecraft:lava").unwrap_or(u16::MAX as i32)
        as u16
}

fn flowing_lava_fluid_id() -> u16 {
    // 26.4 unified `minecraft:flowing_lava` into `minecraft:lava`.
    lava_fluid_id()
}

/// `DimensionType.hasCeiling()` — true for the nether (Phase 10). The
/// dimension_type registry is synced on the wire — resolve the send-order
/// id (`mc_data::synced`), not the static dump which lacks this registry.
fn ceiling_dimension_type() -> i32 {
    mc_data::synced::entry_id("minecraft:dimension_type", "minecraft:the_nether")
        .map(|i| i as i32)
        .unwrap_or(-1)
}

#[cfg(test)]
mod spawn_chunk_selection_tests {
    use super::*;
    use beichen_world::chunk_map::ChunkMap;
    use std::time::Instant;

    pub fn snapshot(eid: i32, x: f64, z: f64, view_distance: i32) -> PlayerSnapshot {
        let pos = Vec3::new(x, 64.0, z);
        PlayerSnapshot {
            eid,
            pos,
            chunk: chunk_of(BlockPos::new(x.floor() as i32, 64, z.floor() as i32)),
            view_distance,
            mob_counts: [0; MOB_CATEGORY_COUNT],
        }
    }

    /// The walk this change replaced, kept as the oracle: every loaded chunk tested against every player's range, with
    /// the per-player radius hoisted out of the chunk loop exactly as that walk had it.
    fn collect_scan_reference<V>(loaded: &ChunkMap<V>, players: &[PlayerSnapshot], mob_spawn_range: i32) -> Vec<ChunkPos> {
        let ranges: Vec<(f64, f64, f64)> =
            players.iter().map(|p| (p.pos.x, p.pos.z, reduced_range_sqr(p, mob_spawn_range))).collect();
        let mut out: Vec<ChunkPos> = loaded
            .keys()
            .copied()
            .filter(|cp| {
                let cx = (cp.x << 4) as f64 + 8.0;
                let cz = (cp.z << 4) as f64 + 8.0;
                ranges.iter().any(|&(px, pz, range_sqr)| {
                    let dx = cx - px;
                    let dz = cz - pz;
                    dx * dx + dz * dz < range_sqr
                })
            })
            .collect();
        out.sort_unstable_by_key(|c| (c.x, c.z));
        out
    }

    /// Loaded chunks in the square `lo..hi` on both axes; with `hole > 0`, about one chunk in `hole` is left unloaded.
    fn loaded(lo: i32, hi: i32, hole: i32) -> ChunkMap<()> {
        let mut map = ChunkMap::default();
        for x in lo..hi {
            for z in lo..hi {
                if hole == 0 || (x * 31 + z * 17).rem_euclid(hole) != 0 {
                    map.insert(ChunkPos::new(x, z), ());
                }
            }
        }
        map
    }

    /// Players on the box and circle edges: off-centre, negative, exact chunk boundaries, mixed view distances.
    fn edge_players() -> Vec<PlayerSnapshot> {
        vec![
            snapshot(1, 0.5, 0.5, 10),
            snapshot(2, 100.5, 0.5, 2),
            snapshot(3, 0.5, 200.5, 6),
            snapshot(4, -300.5, -300.5, 10),
            snapshot(5, 13.75, -77.25, 7),
            snapshot(6, -0.001, 15.999, 8),
            snapshot(7, 16.0, -16.0, 3),
        ]
    }

    /// The selection is the old walk's for every loaded field, radius and player set: the box enumeration may neither
    /// drop a chunk the walk keeps nor keep one it drops, and an unloaded chunk is never selected.
    #[test]
    fn collect_matches_loaded_scan() {
        let players = edge_players();
        for field in [loaded(-30, 30, 0), loaded(-30, 30, 3), loaded(-10, 70, 4)] {
            for mob_spawn_range in [8, 4, 3, 1] {
                let want = collect_scan_reference(&field, &players, mob_spawn_range);
                let got = collect_spawning_chunks(&field, &players, mob_spawn_range);
                assert_eq!(got, want, "mob_spawn_range {mob_spawn_range}");
                assert!(!want.is_empty(), "the fixture must select something");
            }
        }
    }

    /// The reach is 128 blocks from the chunk centre (`ChunkMap`): from a player at (0.5, 0.5), chunk
    /// x = 7 (centre 120) is in and x = 9 (centre 152) is out, and a chunk that is not loaded is skipped.
    #[test]
    fn reach_is_128_blocks_and_unloaded_chunks_are_skipped() {
        let players = vec![snapshot(1, 0.5, 0.5, 10)];
        let mut map = ChunkMap::default();
        for x in [-8, 0, 7, 9] {
            map.insert(ChunkPos::new(x, 0), ());
        }
        let want = vec![ChunkPos::new(-8, 0), ChunkPos::new(0, 0), ChunkPos::new(7, 0)];
        assert_eq!(collect_spawning_chunks(&map, &players, SPAWN_DISTANCE_CHUNK), want);
        map.remove(&ChunkPos::new(0, 0));
        let want = vec![ChunkPos::new(-8, 0), ChunkPos::new(7, 0)];
        assert_eq!(collect_spawning_chunks(&map, &players, SPAWN_DISTANCE_CHUNK), want);
    }

    /// Timing probe, not a gate: `cargo test -p beichen-server --lib collect_spawning_chunks_timing -- --ignored --nocapture`.
    /// 50 players spread over 100 x 100 loaded chunks.
    #[test]
    #[ignore = "timing probe"]
    fn collect_spawning_chunks_timing() {
        let field = loaded(-50, 50, 0);
        let players: Vec<PlayerSnapshot> = (0..50)
            .map(|i| {
                let x = ((i % 10) * 160 - 720) as f64 + 0.37 * i as f64;
                let z = ((i / 10) * 160 - 320) as f64 + 0.61 * i as f64;
                snapshot(i, x, z, 6 + i % 5)
            })
            .collect();
        let iters = 2000;
        let want = collect_scan_reference(&field, &players, SPAWN_DISTANCE_CHUNK);
        assert_eq!(collect_spawning_chunks(&field, &players, SPAWN_DISTANCE_CHUNK), want);
        let t = Instant::now();
        let mut n = 0;
        for _ in 0..iters {
            n += std::hint::black_box(collect_scan_reference(&field, &players, SPAWN_DISTANCE_CHUNK)).len();
        }
        let scan_us = t.elapsed().as_secs_f64() * 1e6 / iters as f64;
        let t = Instant::now();
        for _ in 0..iters {
            n += std::hint::black_box(collect_spawning_chunks(&field, &players, SPAWN_DISTANCE_CHUNK)).len();
        }
        let box_us = t.elapsed().as_secs_f64() * 1e6 / iters as f64;
        println!(
            "players {} loaded {} selected {}: walk {scan_us:.1} us/tick ({} loaded x players checks); \
             box {box_us:.1} us/tick ({} x 289 checks) (n={n})",
            players.len(),
            field.len(),
            want.len(),
            field.len() * players.len(),
            players.len(),
        );
    }
}

#[cfg(test)]
mod spawn_state_hotpath_tests {
    use super::*;

    /// CraftBukkit substitutes a category's default for a negative `bukkit.ticks-per.*`
    /// (`CraftServer`) before the spawn loop reads it, and Paper's gate is
    /// `ticksPerSpawnCategory.getLong(category) != 0L && gameTime % … == 0L`
    /// (`ServerChunkCache`). A `-1` that bypassed the loader used to invert the
    /// dose — `rem_euclid(-1) == 0` on every tick — so animals spawned every tick instead of
    /// every 400. Fail-before: the `ticks != 0` spelling returned `true` for every
    /// `game_time` at `ticks == -1`.
    #[test]
    fn negative_spawn_cadence_never_fires() {
        for game_time in 0..64 {
            assert!(!spawn_cadence_due(-1, game_time), "ticks -1 must never be due (tick {game_time})");
            assert!(!spawn_cadence_due(-400, game_time), "ticks -400 must never be due (tick {game_time})");
        }
        assert!(!spawn_cadence_due(0, 0), "0 disables the category (ServerChunkCache `ticks != 0L && ...`)");
        assert!(spawn_cadence_due(1, 7), "ticks 1 = every tick, the monster default");
        assert!(spawn_cadence_due(400, 800) && !spawn_cadence_due(400, 801), "ticks 400 = every 400 ticks");
    }

    /// The cube family (`AbstractCubeMob extends AgeableMob extends
    /// PathfinderMob`) has no `getWalkTargetValue` override, so its instance
    /// spawn check is the default pass, not the `Monster` light cost a
    /// category-wide `is_monster` fallback would assign. Misclassifying the
    /// slime refused every lit slime-chunk spawn (the `smp_farm_spawn_bounds`
    /// glowstone farm) at `isValidPositionForMob`, in both the serial and
    /// Tier 2 paths, which share this table. A true `Monster` keeps the cost.
    #[test]
    fn cube_mobs_have_no_monster_walk_target_cost() {
        let rule = |name: &str| {
            let type_id = EntityType::from_name(name).expect(name).0;
            entity_spawn_meta(type_id).instance_rule
        };
        assert!(rule("minecraft:slime") == InstanceSpawnRule::AlwaysTrue);
        assert!(rule("minecraft:magma_cube") == InstanceSpawnRule::AlwaysTrue);
        assert!(rule("minecraft:sulfur_cube") == InstanceSpawnRule::AlwaysTrue);
        assert!(rule("minecraft:zombie") == InstanceSpawnRule::Monster);
    }

    #[test]
    fn registry_shortcuts_match_every_biome_cost_and_category() {
        for (id, &(category, has_cost)) in SPAWN_TYPE_DATA.iter().enumerate() {
            let type_id = id as u16;
            assert_eq!(category, MobCategory::from_name(EntityType(type_id).record().category));
            assert_eq!(has_cost, mc_worldgen::mob_spawns::biome_mob_spawns()
                .iter().any(|settings| settings.mob_spawn_cost(type_id).is_some()));
        }
        let cow = EntityType::from_name("minecraft:cow").unwrap().0;
        let enderman = EntityType::from_name("minecraft:enderman").unwrap().0;
        assert!(!SPAWN_TYPE_DATA[cow as usize].1);
        assert!(SPAWN_TYPE_DATA[enderman as usize].1);
    }

    #[test]
    fn cached_column_matches_chunk_reads_at_section_and_build_boundaries() {
        let cp = ChunkPos::new(-2, 3);
        let range = mc_world::chunk::HeightRange::OVERWORLD;
        let mut chunk = mc_world::Chunk::new(cp, range);
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let water = mc_data::block::Block::from_name("minecraft:water").unwrap().default_state();
        for y in [range.min_y, -49, -48, -47, -1, 0, 15, 16, 31, 32, range.max_y() - 1] {
            chunk.set_block(BlockPos::new(-25, y, 55), if y & 1 == 0 { stone } else { water });
        }
        for y in (range.min_y - 1)..=range.max_y() {
            let pos = BlockPos::new(-25, y, 55);
            let column = SpawnColumn::new(Some(&chunk), pos);
            for yy in [y - 1, y, y + 1] {
                assert_eq!(column.block(yy), chunk.get_block(BlockPos::new(pos.x, yy, pos.z)));
                assert_eq!(SpawnColumn::new(None, pos).block(yy), BlockState::AIR);
            }
        }
        // A new borrow must observe edits; the cache never survives a placement check.
        let pos = BlockPos::new(-25, 16, 55);
        chunk.set_block(pos, water);
        assert_eq!(SpawnColumn::new(Some(&chunk), pos).block(pos.y), water);
    }

    #[test]
    fn chunk_census_matches_per_mob_local_caps_without_cloning_players() {
        let players = [
            spawn_chunk_selection_tests::snapshot(1, 0.5, 0.5, 8),
            spawn_chunk_selection_tests::snapshot(2, 128.0, 8.0, 3),
            spawn_chunk_selection_tests::snapshot(3, -200.0, -200.0, 2),
        ];
        let mut reference = LocalMobCapCalculator::default();
        let mut grouped = LocalMobCapCalculator::default();
        for cp in [ChunkPos::new(0, 0), ChunkPos::new(7, 0), ChunkPos::new(-8, -8)] {
            let mut counts = [0; MOB_CATEGORY_COUNT];
            for (category, count) in [(MobCategory::Monster, 72), (MobCategory::Creature, 11)] {
                counts[category.index()] = count;
                for _ in 0..count {
                    reference.add_mob(cp, category, &players);
                }
            }
            grouped.add_mobs(cp, &counts, &players);
        }
        assert_eq!(grouped.player_mob_counts, reference.player_mob_counts);
        for x in -10..=10 {
            for z in -10..=10 {
                let cp = ChunkPos::new(x, z);
                for category in [MobCategory::Monster, MobCategory::Creature, MobCategory::Ambient] {
                    assert_eq!(grouped.can_spawn(category, cp, &players),
                        reference.can_spawn(category, cp, &players));
                }
            }
        }
    }

    #[test]
    fn local_mob_cap_overflow_span_matches_mask_over_128_players() {
        let players: Vec<PlayerSnapshot> = (0..140)
            .map(|i| {
                let x = if i < 130 { 8.0 } else { 500.0 };
                spawn_chunk_selection_tests::snapshot(i + 1, x, 8.0, 8)
            })
            .collect();
        let mut calc = LocalMobCapCalculator::default();
        let cp = ChunkPos::new(0, 0);
        assert!(calc.can_spawn(MobCategory::Monster, cp, &players));
        let limit = MobCategory::Monster.max_instances_per_chunk();
        let mut counts = [0; MOB_CATEGORY_COUNT];
        counts[MobCategory::Monster.index()] = limit;
        calc.add_mobs(cp, &counts, &players);
        assert!(!calc.can_spawn(MobCategory::Monster, cp, &players));
        assert_eq!(calc.player_mob_counts[135][MobCategory::Monster.index()], 0);
        assert!(!calc.can_spawn(MobCategory::Monster, ChunkPos::new(100, 100), &players));
    }

    /// Vanilla `LocalMobCapCalculator.canSpawn` for `MISC` (cap `-1`): a near
    /// player with NO counts entry yet (never near an `addMob`) passes; once
    /// `addMob` creates the entry the 0 count fails `0 < -1`. An `addMob` far
    /// from every player creates no entry and does not flip the result
    /// (parity case 2732/2028 of `test_spawn_parity.py`).
    #[test]
    fn misc_can_spawn_requires_a_missing_counts_entry() {
        let players = vec![spawn_chunk_selection_tests::snapshot(1, 8.0, 8.0, 8)];
        let cp = ChunkPos::new(0, 0);
        let mut calc = LocalMobCapCalculator::default();
        assert!(calc.can_spawn(MobCategory::Misc, cp, &players), "no entry yet");
        calc.add_mob(ChunkPos::new(100, 100), MobCategory::Monster, &players);
        assert!(calc.can_spawn(MobCategory::Misc, cp, &players), "a far add creates no entry");
        calc.add_mob(cp, MobCategory::Monster, &players);
        assert!(!calc.can_spawn(MobCategory::Misc, cp, &players), "entry exists: 0 < -1 is false");
        assert!(calc.can_spawn(MobCategory::Monster, cp, &players), "other categories unaffected");
    }

    /// The per-player set is `ChunkMap.getPlayersCloseForSpawning`: the
    /// euclidean 128-block radius around the chunk centre
    /// (`ChunkMap`), never the player's view-distance box.
    /// A player 112 blocks out counts with a 2-chunk view; one 144 blocks out
    /// does not count with a 10-chunk view — the view box would say the
    /// opposite in both cases.
    #[test]
    fn per_player_set_is_the_128_block_chunk_rule() {
        let cp = ChunkPos::new(0, 0); // centre (8, 8)
        let near = spawn_chunk_selection_tests::snapshot(1, 120.5, 0.5, 2);
        let far = spawn_chunk_selection_tests::snapshot(2, 152.5, 0.5, 10);
        assert!(
            player_close_enough_for_spawning(&near, cp, SPAWN_CHUNK_RANGE_SQR),
            "112 blocks from the chunk centre is inside the spawn set"
        );
        assert!(
            !player_close_enough_for_spawning(&far, cp, SPAWN_CHUNK_RANGE_SQR),
            "144 blocks from the chunk centre is outside the spawn set"
        );
        assert!(
            (near.chunk.x - cp.x).abs() > near.view_distance,
            "precondition: the view box excludes the near player"
        );
        assert!(
            (far.chunk.x - cp.x).abs() <= far.view_distance,
            "precondition: the view box includes the far player"
        );
    }

    /// `SpawnerData.count().sample(random)` (`NaturalSpawner`):
    /// `ConstantInt.sample` returns its value with **no** draw
    /// (`ConstantInt`), so the chunk-generation herd loop must not
    /// burn a `nextInt(1)` for a constant count — one extra 31-bit draw per
    /// herd shifted every later pick in the chunk off vanilla's sequence.
    #[test]
    fn constant_spawner_counts_take_no_draw() {
        let constant = SpawnerData { type_id: 0, min_count: 3, max_count: 3, weight: 1 };
        let uniform = SpawnerData { type_id: 0, min_count: 1, max_count: 4, weight: 1 };
        let mut drawn = LegacyRandomSource::new(7);
        let mut untouched = LegacyRandomSource::new(7);
        assert_eq!(sample_spawner_count(&constant, &mut drawn), 3);
        // A constant entry leaves the stream where it was …
        assert_eq!(drawn.next_int_bound(1000), untouched.next_int_bound(1000));
        // … while a uniform one draws `nextInt(max - min + 1) + min`.
        let v = sample_spawner_count(&uniform, &mut untouched);
        assert!((1..=4).contains(&v), "uniform count in range (got {v})");
    }
}

#[cfg(test)]
mod proximity_index_parity_tests {
    use super::*;
    use beichen_world::chunk_map::ChunkMap;

    const PLAYER_COUNTS: [usize; 6] = [50, 100, 128, 129, 200, 512];

    #[derive(Clone, Copy, Debug)]
    enum Layout {
        DistributedUhc,
        DeathmatchCluster,
        WideSpreadHashMap,
    }

    #[derive(Clone, Copy, Debug)]
    enum ViewProfile {
        AllTen,
        SingleSix,
        Mixed,
    }

    fn snapshot_3d(eid: i32, x: f64, y: f64, z: f64, view_distance: i32) -> PlayerSnapshot {
        PlayerSnapshot {
            eid,
            pos: Vec3::new(x, y, z),
            chunk: chunk_of(BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32)),
            view_distance,
            mob_counts: [0; MOB_CATEGORY_COUNT],
        }
    }

    fn make_players(count: usize, layout: Layout, view_profile: ViewProfile, seed: u64) -> Vec<PlayerSnapshot> {
        let mut s = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut next_u64 = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            s
        };
        let mut next_f64 = |lo: f64, hi: f64| -> f64 {
            let u = (next_u64() >> 11) as f64 / ((1u64 << 53) as f64);
            lo + u * (hi - lo)
        };
        let mut players = Vec::with_capacity(count);
        for i in 0..count {
            let (x, y, z) = match layout {
                Layout::DistributedUhc => {
                    // Spread across [-800, 800] (uses dense bitplane grid across 50..512 players).
                    let x = next_f64(-800.0, 800.0);
                    let z = next_f64(-800.0, 800.0);
                    let y = next_f64(32.0, 110.0);
                    (x, y, z)
                }
                Layout::DeathmatchCluster => {
                    // Concentrated core inside [-48, 48] + 10% ring-edge players around 115..145 blocks.
                    if i % 10 == 0 {
                        let angle = next_f64(0.0, std::f64::consts::TAU);
                        let radius = next_f64(110.0, 150.0);
                        (radius * angle.cos(), next_f64(58.0, 74.0), radius * angle.sin())
                    } else {
                        (next_f64(-48.0, 48.0), next_f64(60.0, 72.0), next_f64(-48.0, 48.0))
                    }
                }
                Layout::WideSpreadHashMap => {
                    // Two far-apart clusters (>10,000 blocks apart) forcing HashMap fallback mode.
                    let base = if i & 1 == 0 { -10_000.0 } else { 10_000.0 };
                    (
                        base + next_f64(-160.0, 160.0),
                        next_f64(40.0, 90.0),
                        base + next_f64(-160.0, 160.0),
                    )
                }
            };
            let view_distance = match view_profile {
                ViewProfile::AllTen => 10,
                ViewProfile::SingleSix => {
                    if i == count / 2 {
                        6
                    } else {
                        10
                    }
                }
                ViewProfile::Mixed => match i % 7 {
                    0 => 0,
                    1 => 2,
                    2 => 6,
                    3 => 7,
                    4 => 8,
                    5 => 10,
                    _ => 12,
                },
            };
            players.push(snapshot_3d(i as i32 + 1, x, y, z, view_distance));
        }
        players
    }

    fn loaded_around_players(players: &[PlayerSnapshot], hole_mod: i32) -> ChunkMap<()> {
        let mut map = ChunkMap::default();
        for p in players {
            let hx = (p.pos.x.floor() as i32) >> 4;
            let hz = (p.pos.z.floor() as i32) >> 4;
            for dx in -9..=9 {
                for dz in -9..=9 {
                    let cp = ChunkPos::new(hx + dx, hz + dz);
                    if hole_mod == 0 || (cp.x.wrapping_mul(31) ^ cp.z.wrapping_mul(17)).rem_euclid(hole_mod) != 0 {
                        map.insert(cp, ());
                    }
                }
            }
        }
        map
    }

    fn bruteforce_eligible<V>(
        loaded: &ChunkMap<V>,
        players: &[PlayerSnapshot],
        mob_spawn_range: i32,
    ) -> Vec<ChunkPos> {
        let mut out: Vec<ChunkPos> = loaded
            .keys()
            .copied()
            .filter(|&cp| {
                players.iter().any(|p| {
                    let r_sqr = reduced_range_sqr(p, mob_spawn_range);
                    player_close_enough_for_spawning(p, cp, r_sqr)
                })
            })
            .collect();
        out.sort_unstable_by_key(|c| (c.x, c.z));
        out
    }

    fn bruteforce_near_indices(players: &[PlayerSnapshot], cp: ChunkPos) -> Vec<usize> {
        players
            .iter()
            .enumerate()
            .filter(|(_, p)| player_close_enough_for_spawning(p, cp, SPAWN_CHUNK_RANGE_SQR))
            .map(|(i, _)| i)
            .collect()
    }

    fn collect_near_vec(prox: &SpawningProximityIndex, chunk_id: u32) -> Vec<usize> {
        let mut v = Vec::new();
        prox.for_each_near_id(chunk_id, |idx| v.push(idx));
        v
    }

    fn assert_nearest_spawn_parity(
        prox: &SpawningProximityIndex,
        players: &[PlayerSnapshot],
        cp: ChunkPos,
        chunk_id: u32,
        x: f64,
        y: f64,
        z: f64,
        ctx: &str,
    ) {
        let want = nearest_player_distance_sqr(players, x, y, z);
        let got = prox.nearest_player_distance_sqr_for_spawn(cp, chunk_id, x, y, z);
        match (want, got) {
            (None, None) => {}
            (Some(w), Some(g)) if w <= MIN_SPAWN_DISTANCE_SQR => {
                assert!(
                    g <= MIN_SPAWN_DISTANCE_SQR,
                    "{ctx}: expected <= {MIN_SPAWN_DISTANCE_SQR} early reject (want {w}), got {g}"
                );
            }
            (Some(w), Some(g)) => {
                assert_eq!(
                    g.to_bits(),
                    w.to_bits(),
                    "{ctx}: expected bit-exact {w}, got {g}"
                );
            }
            _ => panic!("{ctx}: option mismatch want={want:?} got={got:?}"),
        }
    }

    /// Differential parity of chunk eligibility (exact sorted order) and 128-block
    /// bitset membership across 50..512 players, UHC + deathmatch + wide-spread
    /// HashMap fallback, mixed view distances (including a single `view_distance = 6`
    /// player), and `mob_spawn_range` in {6, 8}, reusing a single index across builds.
    #[test]
    fn proximity_index_matches_bruteforce_eligibility_and_near_sets() {
        let mut prox = SpawningProximityIndex::default();
        for &count in &PLAYER_COUNTS {
            for layout in [Layout::DistributedUhc, Layout::DeathmatchCluster, Layout::WideSpreadHashMap] {
                for view_profile in [ViewProfile::AllTen, ViewProfile::SingleSix, ViewProfile::Mixed] {
                    let players = make_players(count, layout, view_profile, count as u64 * 17 + 3);
                    let loaded = loaded_around_players(&players, 5);

                    for mob_spawn_range in [6, 8] {
                        prox.build(&loaded, &players, mob_spawn_range);
                        prox.collect_eligible_sorted();
                        match layout {
                            Layout::WideSpreadHashMap => assert!(!prox.use_grid, "expected HashMap fallback"),
                            _ => assert!(prox.use_grid, "expected dense grid"),
                        }
                        assert_eq!(prox.stride, count.div_ceil(64));

                        let want_chunks = bruteforce_eligible(&loaded, &players, mob_spawn_range);
                        let got_chunks: Vec<ChunkPos> =
                            prox.eligible_chunks.iter().map(|&(cp, _)| cp).collect();
                        assert_eq!(
                            got_chunks, want_chunks,
                            "eligible chunk mismatch: count={count} layout={layout:?} view={view_profile:?} range={mob_spawn_range}"
                        );

                        // Sample up to 64 eligible chunks and verify exact 128-block bitset membership.
                        let step = (prox.eligible_chunks.len() / 64).max(1);
                        for &(cp, chunk_id) in prox.eligible_chunks.iter().step_by(step) {
                            let got_near = collect_near_vec(&prox, chunk_id);
                            let want_near = bruteforce_near_indices(&players, cp);
                            assert_eq!(
                                got_near, want_near,
                                "near-set mismatch at {cp:?}: count={count} layout={layout:?} view={view_profile:?} range={mob_spawn_range}"
                            );
                        }
                    }

                    // Also verify `lookup_chunk` on loaded annulus, unloaded, and far chunks.
                    let p0 = &players[0];
                    let hx = (p0.pos.x.floor() as i32) >> 4;
                    let hz = (p0.pos.z.floor() as i32) >> 4;
                    for (dx, dz) in [(7, 0), (-8, 0), (0, 8), (6, 6), (9, 0), (100, 100)] {
                        let cp = ChunkPos::new(hx + dx, hz + dz);
                        let want_near = bruteforce_near_indices(&players, cp);
                        match prox.lookup_chunk(cp, || loaded.contains_key(&cp)) {
                            ChunkNearLookup::Indexed(id) => {
                                assert!(loaded.contains_key(&cp));
                                assert_eq!(collect_near_vec(&prox, id), want_near);
                            }
                            ChunkNearLookup::SinglePlayer(idx) => {
                                assert_eq!(want_near, vec![idx]);
                            }
                            ChunkNearLookup::Empty => {
                                assert!(
                                    want_near.is_empty(),
                                    "lookup_chunk returned Empty but brute-force found {want_near:?} at {cp:?}"
                                );
                            }
                            ChunkNearLookup::UnloadedMayHaveNear => {
                                assert!(
                                    !loaded.contains_key(&cp),
                                    "UnloadedMayHaveNear must only occur for unloaded chunks"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Explicit regression test for the exact `max = 4` pack-walk counterexample
    /// where the old static `best < 96^2` threshold returned the wrong nearest
    /// player, plus large displacements (40, 60, 130, 200 blocks), exact 24-block
    /// early-rejection boundaries, and full-word (`u64::MAX`) SIMD blocks.
    #[test]
    fn nearest_player_dynamic_triangle_inequality_handles_large_displacements() {
        let cp = ChunkPos::new(0, 0);
        let mut loaded_origin = ChunkMap::default();
        loaded_origin.insert(cp, ());

        // 1. Exact `max = 4` counterexample:
        //    Chunk (0, 0) center (8, 8); candidate (35.5, 64, 35.5) -> cand_dist = 38.89.
        //    Player A at (-30, 64, -30): dist_center = 53.7 < 128 (masked), dist_cand = 92.63 < 96.
        //    Player B at (99, 64, 99):   dist_center = 128.69 >= 128 (unmasked), dist_cand = 89.80 < 92.63!
        let players = vec![
            snapshot_3d(1, -30.0, 64.0, -30.0, 10),
            snapshot_3d(2, 99.0, 64.0, 99.0, 10),
        ];
        let mut prox = SpawningProximityIndex::default();
        prox.build(&loaded_origin, &players, 8);
        let ChunkNearLookup::Indexed(chunk_id) = prox.lookup_chunk(cp, || true) else {
            panic!("player A is within 128 blocks");
        };
        assert_eq!(collect_near_vec(&prox, chunk_id), vec![0]);
        let got = prox
            .nearest_player_distance_sqr_for_spawn(cp, chunk_id, 35.5, 64.0, 35.5)
            .unwrap();
        let want = nearest_player_distance_sqr(&players, 35.5, 64.0, 35.5).unwrap();
        assert_eq!(got.to_bits(), want.to_bits(), "must find closer unmasked player B");
        assert!(got < 90.0 * 90.0, "player B distance ~89.80");

        // 2. Exact 24-block early-reject boundary (d <= 576.0 vs d > 576.0).
        let boundary_players = vec![
            snapshot_3d(1, 32.0, 64.0, 8.0, 10),   // exactly 24.0 blocks from (8, 64, 8)
            snapshot_3d(2, 10.0, 64.0, 8.0, 10),   // 2.0 blocks from (8, 64, 8)
            snapshot_3d(3, 500.0, 64.0, 500.0, 10), // unmasked
        ];
        prox.build(&loaded_origin, &boundary_players, 8);
        let ChunkNearLookup::Indexed(id_b) = prox.lookup_chunk(cp, || true) else {
            panic!("origin indexed");
        };
        assert_nearest_spawn_parity(&prox, &boundary_players, cp, id_b, 8.0, 64.0, 8.0, "exact-24-with-closer");

        let p_edge = vec![
            snapshot_3d(1, 32.0, 64.0, 8.0, 10),
            snapshot_3d(2, 500.0, 64.0, 8.0, 10),
        ];
        prox.build(&loaded_origin, &p_edge, 8);
        let ChunkNearLookup::Indexed(id_e) = prox.lookup_chunk(cp, || true) else {
            panic!("origin indexed");
        };
        assert_nearest_spawn_parity(&prox, &p_edge, cp, id_e, 8.0, 64.0, 8.0, "exact-24.0");
        assert_nearest_spawn_parity(&prox, &p_edge, cp, id_e, 8.0 - 1e-5, 64.0, 8.0, "just-over-24.0");
        assert_nearest_spawn_parity(&prox, &p_edge, cp, id_e, 8.0 + 1e-5, 64.0, 8.0, "just-under-24.0");

        // 3. Large displacements (0, 16, 32, 40, 60, 100, 127.5, 130, 200) across all scales & layouts.
        let offsets: [(f64, f64, f64); 12] = [
            (0.0, 0.0, 0.0),
            (16.0, 5.0, -12.0),
            (28.0, -10.0, 28.0),   // 39.6 blocks
            (40.0, 0.0, 0.0),      // 40 blocks
            (-40.0, 20.0, 40.0),   // 56.6 blocks
            (60.0, 0.0, 0.0),      // 60 blocks
            (0.0, -30.0, -60.0),   // 60 blocks
            (70.0, 0.0, 70.0),     // 99.0 blocks
            (127.5, 0.0, 0.0),     // right at 128-block edge
            (130.0, 0.0, 0.0),     // > 128 blocks (safe_margin <= 0)
            (-130.0, 15.0, 130.0), // 183.8 blocks
            (200.0, -20.0, 0.0),   // 200 blocks
        ];
        for &count in &PLAYER_COUNTS {
            for layout in [Layout::DistributedUhc, Layout::DeathmatchCluster] {
                let players = make_players(count, layout, ViewProfile::SingleSix, count as u64 * 31 + 9);
                let loaded = loaded_around_players(&players, 0);
                prox.build(&loaded, &players, 8);
                prox.collect_eligible_sorted();
                let step = (prox.eligible_chunks.len() / 24).max(1);
                for &(chunk, cid) in prox.eligible_chunks.iter().step_by(step) {
                    let cx_b = (chunk.x << 4) as f64 + 8.0;
                    let cz_b = (chunk.z << 4) as f64 + 8.0;
                    for &(ox, oy, oz) in &offsets {
                        assert_nearest_spawn_parity(
                            &prox,
                            &players,
                            chunk,
                            cid,
                            cx_b + ox,
                            64.0 + oy,
                            cz_b + oz,
                            &format!("count={count} layout={layout:?} cp={chunk:?} off=({ox},{oy},{oz})"),
                        );
                    }
                }
            }
        }

        // 4. `checked_all` + full-word SIMD (`w == u64::MAX`) fast paths for n=1, 64, 128, 200, 512.
        for n in [1usize, 64, 128, 200, 512] {
            let players: Vec<PlayerSnapshot> = (0..n)
                .map(|i| snapshot_3d(i as i32 + 1, 8.0 + (i % 10) as f64, 64.0, 8.0 + ((i / 10) % 10) as f64, 10))
                .collect();
            prox.build(&loaded_origin, &players, 8);
            let ChunkNearLookup::Indexed(cid) = prox.lookup_chunk(cp, || true) else {
                panic!("origin indexed");
            };
            assert_nearest_spawn_parity(&prox, &players, cp, cid, 180.0, 64.0, 180.0, &format!("checked_all far n={n}"));
            assert_nearest_spawn_parity(&prox, &players, cp, cid, 12.0, 64.0, 12.0, &format!("checked_all near n={n}"));
        }
    }

    /// Differential parity for mobcap census (including unloaded-chunk mob fallback),
    /// `chunk_cap_readonly_near`, and simulated `after_spawn` updates in both
    /// `per_player_mob_spawns = true` and `false` modes across 50..512 players,
    /// UHC + deathmatch, mixed view distances, and `mob_spawn_range` in {6, 8}.
    #[test]
    fn mobcap_parity_per_player_and_local_across_scales() {
        let mut prox = SpawningProximityIndex::default();
        for &count in &PLAYER_COUNTS {
            for layout in [Layout::DistributedUhc, Layout::DeathmatchCluster] {
                let players = make_players(count, layout, ViewProfile::SingleSix, count as u64 * 53 + 11);
                let loaded = loaded_around_players(&players, 4);

                // Synthesize mob census across loaded near chunks, unloaded holes, annulus, and far chunks.
                let mut census: Vec<(ChunkPos, [i32; MOB_CATEGORY_COUNT])> = Vec::new();
                for (i, p) in players.iter().enumerate().step_by((count / 24).max(1)) {
                    let hx = (p.pos.x.floor() as i32) >> 4;
                    let hz = (p.pos.z.floor() as i32) >> 4;
                    for (dx, dz) in [(0, 0), (5, 0), (7, 1), (-6, 5), (10, 10)] {
                        let cp = ChunkPos::new(hx + dx, hz + dz);
                        let mut counts = [0i32; MOB_CATEGORY_COUNT];
                        counts[MobCategory::Monster.index()] = ((i * 13 + 7) % 25) as i32;
                        counts[MobCategory::Creature.index()] = ((i * 5 + 3) % 6) as i32;
                        counts[MobCategory::Ambient.index()] = ((i * 7 + 1) % 8) as i32;
                        counts[MobCategory::WaterAmbient.index()] = ((i * 3 + 2) % 9) as i32;
                        census.push((cp, counts));
                    }
                }

                for mob_spawn_range in [6, 8] {
                    prox.build(&loaded, &players, mob_spawn_range);
                    prox.collect_eligible_sorted();

                    for per_player in [false, true] {
                        let mut ref_local = if per_player { None } else { Some(LocalMobCapCalculator::default()) };
                        let mut opt_local = if per_player { None } else { Some(LocalMobCapCalculator::default()) };
                        let mut ref_dense = if per_player { vec![[0; MOB_CATEGORY_COUNT]; count] } else { Vec::new() };
                        let mut opt_dense = if per_player { vec![[0; MOB_CATEGORY_COUNT]; count] } else { Vec::new() };

                        for &(cp, ref counts) in &census {
                            if let Some(l) = ref_local.as_mut() {
                                l.add_mobs(cp, counts, &players);
                            }
                            if per_player {
                                for (idx, p) in players.iter().enumerate() {
                                    if player_close_enough_for_spawning(p, cp, SPAWN_CHUNK_RANGE_SQR) {
                                        for (t, c) in ref_dense[idx].iter_mut().zip(counts) {
                                            *t += c;
                                        }
                                    }
                                }
                            }
                            match prox.lookup_chunk(cp, || loaded.contains_key(&cp)) {
                                ChunkNearLookup::Indexed(cid) => {
                                    let words = prox.chunk_words(cid);
                                    if let Some(l) = opt_local.as_mut() {
                                        l.add_mobs_words(words, counts, count);
                                    }
                                    if per_player {
                                        prox.for_each_near_id(cid, |idx| {
                                            for (t, c) in opt_dense[idx].iter_mut().zip(counts) {
                                                *t += c;
                                            }
                                        });
                                    }
                                }
                                ChunkNearLookup::SinglePlayer(idx) => {
                                    if let Some(l) = opt_local.as_mut() {
                                        if l.player_mob_counts.len() < count {
                                            l.player_mob_counts.resize(count, [0; MOB_CATEGORY_COUNT]);
                                        }
                                        for (t, c) in l.player_mob_counts[idx].iter_mut().zip(counts) {
                                            *t += c;
                                        }
                                    }
                                    if per_player {
                                        for (t, c) in opt_dense[idx].iter_mut().zip(counts) {
                                            *t += c;
                                        }
                                    }
                                }
                                ChunkNearLookup::Empty => {}
                                ChunkNearLookup::UnloadedMayHaveNear => {
                                    if let Some(l) = opt_local.as_mut() {
                                        l.add_mobs(cp, counts, &players);
                                    }
                                    if per_player {
                                        for (idx, p) in players.iter().enumerate() {
                                            if player_close_enough_for_spawning(p, cp, SPAWN_CHUNK_RANGE_SQR) {
                                                for (t, c) in opt_dense[idx].iter_mut().zip(counts) {
                                                    *t += c;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Simulate live `after_spawn` increments (including shifted neighbor chunks).
                        for (cp, _) in census.iter().step_by(3) {
                            let shifted = ChunkPos::new(cp.x + 1, cp.z - 1);
                            let cat = MobCategory::Monster;
                            if let Some(l) = ref_local.as_mut() {
                                l.add_mob(shifted, cat, &players);
                            }
                            if per_player {
                                for (idx, p) in players.iter().enumerate() {
                                    if player_close_enough_for_spawning(p, shifted, SPAWN_CHUNK_RANGE_SQR) {
                                        ref_dense[idx][cat.index()] += 1;
                                    }
                                }
                            }
                            match prox.lookup_chunk(shifted, || loaded.contains_key(&shifted)) {
                                ChunkNearLookup::Indexed(cid) => {
                                    let words = prox.chunk_words(cid);
                                    if let Some(l) = opt_local.as_mut() {
                                        l.add_mob_words(words, cat, count);
                                    }
                                    if per_player {
                                        prox.for_each_near_id(cid, |idx| {
                                            opt_dense[idx][cat.index()] += 1;
                                        });
                                    }
                                }
                                ChunkNearLookup::SinglePlayer(idx) => {
                                    if let Some(l) = opt_local.as_mut() {
                                        l.add_mob_player(idx, cat, count);
                                    }
                                    if per_player {
                                        opt_dense[idx][cat.index()] += 1;
                                    }
                                }
                                ChunkNearLookup::Empty => {}
                                ChunkNearLookup::UnloadedMayHaveNear => {
                                    if let Some(l) = opt_local.as_mut() {
                                        l.add_mob(shifted, cat, &players);
                                    }
                                    if per_player {
                                        for (idx, p) in players.iter().enumerate() {
                                            if player_close_enough_for_spawning(p, shifted, SPAWN_CHUNK_RANGE_SQR) {
                                                opt_dense[idx][cat.index()] += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        let make_state = |local, dense: Vec<[i32; MOB_CATEGORY_COUNT]>| SpawnState {
                            spawnable_chunk_count: 289,
                            mob_category_counts: [0; MOB_CATEGORY_COUNT],
                            spawn_potential: PotentialCalculator::default(),
                            local_mob_cap_calculator: local,
                            last_checked_pos: None,
                            last_checked_type: None,
                            last_charge: 0.0,
                            player_mob_counts: FxHashMap::default(),
                            player_mob_counts_dense: dense,
                        };
                        let ref_state = make_state(ref_local, ref_dense);
                        let opt_state = make_state(opt_local, opt_dense);

                        let mut knobs = SpawnKnobs::vanilla();
                        knobs.mob_spawn_range = mob_spawn_range;
                        knobs.per_player_mob_spawns = per_player;

                        let step = (prox.eligible_chunks.len() / 48).max(1);
                        for &(cp, cid) in prox.eligible_chunks.iter().step_by(step) {
                            for &cat in &MobCategory::SPAWNING_CATEGORIES {
                                let want = ref_state.chunk_cap_readonly(cat, cp, &knobs, &players);
                                let got = opt_state.chunk_cap_readonly_near(cat, cid, &prox, &knobs);
                                assert_eq!(
                                    got, want,
                                    "mobcap mismatch: count={count} layout={layout:?} per_player={per_player} range={mob_spawn_range} cp={cp:?} cat={cat:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Focused check: a single player with `view_distance = 6` does NOT make chunks
    /// at 96..128 blocks eligible on their own, yet MUST still be included in the
    /// chunk's 128-block bitset (and thus mobcaps + nearest-player checks) for chunks
    /// within 128 blocks made eligible by another player — for both `<= 128` and
    /// `> 128` player counts.
    #[test]
    fn single_low_view_distance_player_decouples_eligibility_from_proximity() {
        let mut prox = SpawningProximityIndex::default();
        for total_players in [50usize, 150usize] {
            let mut players = Vec::with_capacity(total_players);
            // Player 0: view_distance = 10 at (0, 64, 0) -> covers chunk (6, 0) center (104, 8) at dist 104.3 < 128.
            players.push(snapshot_3d(1, 0.0, 64.0, 0.0, 10));
            // Player 1: view_distance = 6 (reduced radius = 96) at (210, 64, 8):
            //   - To chunk (6, 0) center (104, 8): dist = 106.0 -> >= 96 (NOT eligible from P1), < 128 (IN proximity of P1!).
            //   - To chunk (20, 0) center (328, 8): dist = 118.0 -> >= 96 (NOT eligible from P1), < 128 (IN proximity of P1!).
            players.push(snapshot_3d(2, 210.0, 64.0, 8.0, 6));
            // Remaining players far away at x = 2000..
            for i in 2..total_players {
                players.push(snapshot_3d(i as i32 + 1, 2000.0 + (i as f64) * 32.0, 64.0, 0.0, 10));
            }

            let mut loaded = ChunkMap::default();
            let shared_cp = ChunkPos::new(6, 0);   // eligible from P0, within 128 of P0 & P1
            let p1_annulus = ChunkPos::new(20, 0); // only within 128 of P1, outside P1's 96-block view
            loaded.insert(shared_cp, ());
            loaded.insert(p1_annulus, ());

            prox.build(&loaded, &players, 8);
            prox.collect_eligible_sorted();
            assert_eq!(prox.eligible_chunks.len(), 1, "only shared_cp should be eligible (total={total_players})");
            assert_eq!(prox.eligible_chunks[0].0, shared_cp);
            let cid = prox.eligible_chunks[0].1;
            assert_eq!(
                collect_near_vec(&prox, cid),
                vec![0, 1],
                "P1 (view_distance=6) must still be in shared_cp's bitset (total={total_players})"
            );

            // Candidate at (130.5, 64.0, 8.5) in shared_cp: closer to P1 (dist 79.5) than P0 (dist 130.8)!
            assert_nearest_spawn_parity(
                &prox,
                &players,
                shared_cp,
                cid,
                130.5,
                64.0,
                8.5,
                &format!("low-vd-nearest total={total_players}"),
            );

            // If P1 is at monster cap (70) while P0 has 0, per-player cap for shared_cp must reject!
            let mut dense = vec![[0i32; MOB_CATEGORY_COUNT]; total_players];
            dense[1][MobCategory::Monster.index()] = 70;
            let state = SpawnState {
                spawnable_chunk_count: 289,
                mob_category_counts: [0; MOB_CATEGORY_COUNT],
                spawn_potential: PotentialCalculator::default(),
                local_mob_cap_calculator: None,
                last_checked_pos: None,
                last_checked_type: None,
                last_charge: 0.0,
                player_mob_counts: FxHashMap::default(),
                player_mob_counts_dense: dense,
            };
            let mut knobs = SpawnKnobs::vanilla();
            knobs.per_player_mob_spawns = true;
            assert_eq!(
                state.chunk_cap_readonly_near(MobCategory::Monster, cid, &prox, &knobs),
                (false, 0),
                "P1's cap must still block shared_cp in per-player mode (total={total_players})"
            );
        }
    }
}
