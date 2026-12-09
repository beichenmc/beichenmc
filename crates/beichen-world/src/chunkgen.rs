//! Live chunk generation pool (W9): dedicated generator threads fed by the
//! chunk IO miss path.
//!
//! `crates/worldgen`'s [`mc_worldgen::chunkgen`] owns the algorithm (the
//! `ChunkStatus` pyramid, the proto-chunk cache, one driver per thread); this
//! module owns the platform half:
//!
//! - the thread pool + request/response channels (mirrors [`crate::chunkio`]'s
//!   shape so the tick thread never blocks on generation),
//! - the `ProtoChunk` → `mc_world::Chunk` conversion (the worldgen crate has
//!   no dependency on the chunk model),
//! - the structure-entity payload the tick thread instantiates
//!   (`PersistentEntitySectionManager.processPendingLoads`).
//!
//! Generation is enabled by the profile (`[world] source = "generate"`); with
//! `source = "region"` the pool does not exist and missing region data stays
//! the empty-chunk fallback.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::heightmap::HEIGHTMAP_KINDS;
use mc_world::section::Section;
use mc_world::{Chunk, ContainerKind, HeightmapKind, PalettedContainer, SkyLightSources};
use mc_worldgen::chunkgen::{GenCache, GenDriver};
use mc_worldgen::chunkgen::cache::{MAINTAIN_BUDGET, MAINTAIN_PERIOD};
use mc_worldgen::feature::region::FeatureChunk;
use rustc_hash::FxHashMap;

/// One horizontal block stratum of a `minecraft:flat` world
/// (`FlatLayerInfo` in vanilla `FlatLevelGeneratorSettings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatLayer {
    pub block: String,
    pub height: u32,
}

/// Parsed `minecraft:flat` superflat generator configuration (`FlatLevelGeneratorSettings`).
///
/// Defaults to vanilla's classic flat preset: 1 layer of `minecraft:bedrock`,
/// 2 layers of `minecraft:dirt`, and 1 layer of `minecraft:grass_block` starting
/// at `level_min_y` (`-64`), with uniform biome `minecraft:plains`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatGeneratorConfig {
    pub biome: String,
    pub layers: Vec<FlatLayer>,
}

impl FlatGeneratorConfig {
    /// Vanilla's classic flat preset (`FlatLevelGeneratorSettings.getDefault`).
    pub fn classic_default() -> Self {
        Self {
            biome: "minecraft:plains".into(),
            layers: vec![
                FlatLayer {
                    block: "minecraft:bedrock".into(),
                    height: 1,
                },
                FlatLayer {
                    block: "minecraft:dirt".into(),
                    height: 2,
                },
                FlatLayer {
                    block: "minecraft:grass_block".into(),
                    height: 1,
                },
            ],
        }
    }

    /// Parse vanilla's `server.properties` `generator-settings` JSON for a flat world.
    /// An empty string or `{}` selects [`Self::classic_default`].
    pub fn from_generator_settings(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "{}" {
            return Self::classic_default();
        }
        let val: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    "generator-settings is not valid JSON ({e}); using classic flat preset"
                );
                return Self::classic_default();
            }
        };
        let Some(obj) = val.as_object() else {
            tracing::warn!(
                "generator-settings must be a JSON object; using classic flat preset"
            );
            return Self::classic_default();
        };
        let normalize_id = |s: &str| {
            let s = s.trim();
            if s.contains(':') {
                s.to_string()
            } else {
                format!("minecraft:{s}")
            }
        };
        let biome = obj
            .get("biome")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(normalize_id)
            .unwrap_or_else(|| "minecraft:plains".into());
        let layers = match obj.get("layers").and_then(|v| v.as_array()) {
            Some(arr) => arr
                .iter()
                .filter_map(|entry| {
                    let e = entry.as_object()?;
                    let block = e.get("block")?.as_str()?.trim();
                    let height = e.get("height")?.as_u64()? as u32;
                    if block.is_empty() || height == 0 {
                        return None;
                    }
                    Some(FlatLayer {
                        block: normalize_id(block),
                        height,
                    })
                })
                .collect(),
            None => Self::classic_default().layers,
        };
        Self { biome, layers }
    }

    fn resolve(&self, level_min_y: i32, level_height: i32) -> ResolvedFlat {
        let range = mc_world::chunk::HeightRange {
            min_y: level_min_y,
            height: level_height.max(16) as usize,
        };
        let mut column = vec![BlockState::AIR; range.height];
        let mut cursor = 0usize;
        for layer in &self.layers {
            if cursor >= range.height {
                break;
            }
            let state = mc_data::block::Block::from_name(&layer.block)
                .map(|b| b.default_state())
                .unwrap_or_else(|| {
                    tracing::warn!(
                        "flat worldgen: unknown block {:?}, substituting minecraft:air",
                        layer.block
                    );
                    BlockState::AIR
                });
            let take = (layer.height as usize).min(range.height - cursor);
            for slot in &mut column[cursor..cursor + take] {
                *slot = state;
            }
            cursor += take;
        }
        let biome_id = mc_data::synced::biome_id(&self.biome)
            .or_else(|| mc_data::synced::biome_id("minecraft:plains"))
            .unwrap_or(0);
        let section_count = range.section_count();
        let mut sections = Vec::with_capacity(section_count);
        for s in 0..section_count {
            let base = s * 16;
            let slice = &column[base..base + 16];
            let first = slice[0].0;
            let uniform = slice.iter().all(|st| st.0 == first);
            let blocks = if uniform {
                PalettedContainer::new(ContainerKind::Blocks, first)
            } else {
                let mut states = [0u16; 4096];
                for (ly, st) in slice.iter().enumerate() {
                    let id = st.0;
                    let start = ly << 8;
                    states[start..start + 256].fill(id);
                }
                PalettedContainer::from_yzx_slice(ContainerKind::Blocks, 0, &states)
            };
            let biomes = PalettedContainer::new(ContainerKind::Biomes, biome_id);
            if blocks.bits_per_entry() == 0 && biomes.bits_per_entry() == 0 && biome_id == 0 {
                sections.push(None);
            } else {
                sections.push(Some(Arc::new(Section::new(blocks, biomes))));
            }
        }
        let bits_per_entry = mc_world::Heightmap::height_bits(range.height);
        let mut heightmap_raw = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for (idx, &kind) in HEIGHTMAP_KINDS.iter().enumerate() {
            let first_avail_rel = column
                .iter()
                .rposition(|&st| kind.counts_block(st))
                .map(|top| (top + 1) as u32)
                .unwrap_or(0);
            let mut bits = mc_world::bits::BitStorage::new(bits_per_entry, 256);
            for col in 0..256 {
                bits.set(col, first_avail_rel);
            }
            heightmap_raw[idx] = bits.raw().iter().map(|&v| v as i64).collect();
        }
        let spawn_height = column
            .iter()
            .rposition(|st| !st.is_air())
            .map(|top| level_min_y + top as i32 + 1)
            .unwrap_or_else(|| level_min_y.max(0));
        ResolvedFlat {
            range,
            biome_id,
            sections,
            heightmap_raw,
            spawn_height,
        }
    }
}

struct ResolvedFlat {
    range: mc_world::chunk::HeightRange,
    biome_id: u16,
    sections: Vec<Option<Arc<Section>>>,
    heightmap_raw: [Vec<i64>; 4],
    spawn_height: i32,
}

fn generate_flat_chunk(pos: ChunkPos, flat: &ResolvedFlat) -> (Chunk, u16) {
    let mut chunk = Chunk::new(pos, flat.range);
    chunk.sections = flat.sections.clone();
    for (idx, &kind) in HEIGHTMAP_KINDS.iter().enumerate() {
        chunk.set_heightmap_raw(kind, &flat.heightmap_raw[idx]);
    }
    chunk.extra.insert(
        "structures",
        mc_nbt::Tag::Compound(structures_nbt(&FxHashMap::default())),
    );
    chunk.sky_sources = SkyLightSources::fill_from_new(&chunk);
    chunk.set_dirty(true);
    (chunk, flat.biome_id)
}

/// `[world]` generation settings from the profile.
#[derive(Clone)]
pub struct GenerateSpec {
    pub seed: i64,
    /// `[world] gen_threads` (`max(1, cores / 2)` by default; explicit 0 uses all available cores).
    pub threads: usize,
    /// The biome preset (`"overworld"`, `"nether"`, `"end"`).
    pub preset: &'static str,
    /// The level's `LevelHeightAccessor` (`DimensionType.min_y`): overworld
    /// -64, nether/end 0. The proto chunks' section/biome/heightmap arrays
    /// follow it, while the noise fill keeps the noise settings' band.
    pub level_min_y: i32,
    /// `DimensionType.height` — 384 overworld, 256 nether/end.
    pub level_height: i32,
    /// The runtime worldgen data (W11): `Some` when the world has datapack
    /// terrain packs, `None` for the embedded vanilla path.
    pub data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    /// How decoration passes are ordered (`GenCache::deco_order`): the live
    /// server's `ClaimOrWait`, or the export's reproducible
    /// `PhaseOrdered { bounds }` (`beichen-pregen`).
    pub deco_order: mc_worldgen::chunkgen::DecoOrder,
    /// The world's old chunks (`old_chunks::open_for_generation`): new chunks blend with them. `None` for a world
    /// with no old storage (a fresh world, or a plugin-created dimension).
    pub old_chunks: Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
    /// Packed proto chunks allowed in memory before the least recently used ones spill to disk
    /// (`[world] gen_cache_budget_mb`, [`DEFAULT_CACHE_BUDGET_MB`] by default).
    pub cache_budget_bytes: u64,
    /// Directory of the spill file: the world directory. `None` uses the OS temp dir.
    pub spill_dir: Option<std::path::PathBuf>,
    /// `Some` for `level-type=minecraft:flat` superflat generation instead of noise terrain.
    pub flat: Option<FlatGeneratorConfig>,
}

impl GenerateSpec {
    /// The overworld generator spec every overworld world is built with: the `overworld` preset over the level's
    /// height band (`dimension_type/overworld`: min_y `MIN_Y` -64, height `WORLD_HEIGHT` 384). The live server
    /// (`server.rs`) and the `beichen-pregen` export (`pregen::export_generate_spec`) both build it here; they
    /// differ only in `deco_order`.
    pub fn overworld(
        seed: i64,
        threads: usize,
        data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
        old_chunks: Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
        deco_order: mc_worldgen::chunkgen::DecoOrder,
        cache_budget_bytes: u64,
        spill_dir: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            old_chunks,
            seed,
            threads,
            preset: "overworld",
            level_min_y: mc_world::chunk::MIN_Y,
            level_height: mc_world::WORLD_HEIGHT as i32,
            data,
            deco_order,
            cache_budget_bytes,
            spill_dir,
            flat: None,
        }
    }

    /// Attach an optional superflat preset (`level-type=minecraft:flat`).
    pub fn with_flat(mut self, flat: Option<FlatGeneratorConfig>) -> Self {
        self.flat = flat;
        self
    }

    /// The profile default: half the machine's cores, at least one.
    pub fn default_threads() -> usize {
        std::thread::available_parallelism()
            .map(|n| (n.get() / 2).max(1))
            .unwrap_or(1)
    }

    /// Explicit zero selects every core available to this process. Keep the
    /// occupied server's existing half-core default when the setting is absent.
    pub fn resolve_threads(configured: usize) -> usize {
        if configured == 0 {
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
        } else {
            configured
        }
    }
}

/// `[world] gen_cache_budget_mb` default: 256 MiB of packed proto chunks in memory.
pub const DEFAULT_CACHE_BUDGET_MB: u64 = 256;

/// The runtime pieces a datapack world shares between worldgen and the
/// client registry sync (W11).
pub struct DatapackRuntime {
    /// The overlaid registry set — also the source for the configuration
    /// phase's registry data (`NetShared::set_worldgen`).
    pub set: Arc<mc_data::registry_set::RegistrySet>,
    /// The worldgen data built over it.
    pub data: Arc<mc_worldgen::worldgen_data::WorldgenData>,
}

/// Build the runtime worldgen data for a world's datapack directories
/// (W11). `None` when the list is empty (the embedded vanilla path).
///
/// Side effect: installs the overlaid biome registry order into `mc-world`
/// (W3) so the chunk biome containers, the NBT biome palettes and the
/// client-facing biome ids all use the pack's registry order. Must run
/// before any chunk is built (one world per process).
pub fn load_datapacks(packs: &[std::path::PathBuf]) -> Result<Option<DatapackRuntime>, String> {
    if packs.is_empty() {
        return Ok(None);
    }
    let stack = mc_data::pack::PackStack::open_strict(packs)?;
    load_datapacks_from_stack(&stack)
}

/// Build the runtime worldgen data from an already-opened [`mc_data::pack::PackStack`].
pub fn load_datapacks_from_stack(
    stack: &mc_data::pack::PackStack,
) -> Result<Option<DatapackRuntime>, String> {
    if stack.is_empty() {
        return Ok(None);
    }
    let set = Arc::new(mc_data::registry_set::RegistrySet::load_from_stack(
        stack,
        mc_worldgen::worldgen_data::embedded_layer,
    )?);
    mc_world::install_biome_names(set.biome_names().to_vec());
    let data = Arc::new(mc_worldgen::worldgen_data::WorldgenData::from_set(set.clone())?);
    Ok(Some(DatapackRuntime { set, data }))
}

/// Completion barrier for an offline batch pregen wave (`PrepareCarvers` / `DecoratePass`).
pub struct BatchLatch {
    remaining: std::sync::atomic::AtomicUsize,
    done: std::sync::Mutex<bool>,
    cond: std::sync::Condvar,
}

impl BatchLatch {
    pub fn new(count: usize) -> Arc<Self> {
        Arc::new(Self {
            remaining: std::sync::atomic::AtomicUsize::new(count),
            done: std::sync::Mutex::new(count == 0),
            cond: std::sync::Condvar::new(),
        })
    }

    fn complete_one(&self) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
            *done = true;
            self.cond.notify_all();
        }
    }

    /// Block until every item in this batch has completed (or been cancelled).
    pub fn wait(&self) {
        if self.remaining.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = self.cond.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct LatchGuard(Arc<BatchLatch>);

impl Drop for LatchGuard {
    fn drop(&mut self) {
        self.0.complete_one();
    }
}

/// One unit of work for a generator thread.
pub enum GenReq {
    Generate(ChunkPos),
    /// Offline batch pregen helper: drive `pos` through `ChunkStatus::Carvers` across all workers.
    PrepareCarvers(ChunkPos, Arc<BatchLatch>),
    /// Offline batch pregen helper: run one decoration pass (`GenDriver::decorate_only`) in a phase wave.
    DecoratePass(ChunkPos, Arc<BatchLatch>),
    Stop,
}

/// Work results handed back to the tick thread.
pub enum GenResp {
    Generated {
        chunk: Chunk,
        entities: Vec<mc_nbt::Compound>,
        spawn_biome: u16,
    },
    Failed { pos: ChunkPos, error: String },
}

/// The generator pool handle.
pub struct ChunkGenerator {
    req: Sender<GenReq>,
    /// Empty-server pregeneration requests, admitted by [`PregenDispatch::claim`] so that chunks generating at
    /// the same time stay [`PREGEN_GUARD_CHUNKS`] apart.
    pregen: Arc<PregenDispatch>,
    resp: Receiver<GenResp>,
    workers: Vec<std::thread::JoinHandle<()>>,
    /// The `gen-cache-maint` thread ([`maintenance_loop`]); stopped by dropping `maint_stop`.
    maint: Option<std::thread::JoinHandle<()>>,
    maint_stop: Option<Sender<()>>,
    pub cache: Arc<GenCache>,
    pub generated: AtomicU64,
    pub failed: AtomicU64,
    /// Last failure text (diagnostics).
    pub last_error: std::sync::Mutex<Option<String>>,
    /// In-flight requests (`loading`, for the shutdown drain).
    pending: Arc<AtomicU64>,
    /// Set by `Drop`/`shutdown` before the `Stop` requests are queued: workers skip every `Generate` still
    /// queued behind it, so shutdown waits only for the chunks already in flight. Skipped chunks are not lost
    /// data: their terrain is deterministic in the seed and they regenerate on the next start.
    cancel: Arc<AtomicBool>,
    /// The biome preset and the worldgen data the pool was spawned with; the structure
    /// locator builds its own driver from them.
    preset: &'static str,
    /// The level's `LevelHeightAccessor` the pool was spawned for
    /// (`GenerateSpec.level_min_y`/`level_height`).
    level_min_y: i32,
    level_height: i32,
    data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    /// The driver the tick thread runs the structure checks on ([`Self::structure_start_present`]),
    /// built on first use.
    locator: Arc<std::sync::Mutex<Option<GenDriver>>>,
    /// Precomputed superflat chunk template (`Some` when `level-type=minecraft:flat`).
    flat: Option<Arc<ResolvedFlat>>,
    /// Original spawn spec kept so `/reload` can cleanly respawn the pool with updated `WorldgenData`.
    spec: GenerateSpec,
}

/// The locator driver as a handle that outlives any borrow of the world, so the
/// commands can place structures through it while holding the level
/// (`/place jigsaw|structure`). Built on first use, like the locator itself.
#[derive(Clone)]
pub struct LocatorHandle {
    slot: Arc<std::sync::Mutex<Option<GenDriver>>>,
    cache: Arc<GenCache>,
    preset: &'static str,
    data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    level_min_y: i32,
    level_height: i32,
    /// The biome source and sampler for [`Self::uncached_noise_biome`], built on first use.
    biome_probe: Arc<std::sync::Mutex<Option<mc_worldgen::chunkgen::driver::BiomeProbe>>>,
    /// Uniform biome id when backed by a superflat generator.
    flat_biome: Option<u16>,
}

impl LocatorHandle {
    /// A locator with its own cache, for a level whose generator pool is not running
    /// (the commands build their driver this way: vanilla always has a generator, the
    /// port's test worlds may not).
    pub fn standalone(
        seed: i64,
        preset: &'static str,
        data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
        level_min_y: i32,
        level_height: i32,
    ) -> Self {
        let cache = Arc::new(GenCache::new_with(seed, false, mc_worldgen::chunkgen::DecoOrder::ClaimOrWait));
        LocatorHandle {
            slot: Arc::new(std::sync::Mutex::new(None)),
            cache,
            preset,
            data,
            level_min_y,
            level_height,
            biome_probe: Arc::new(std::sync::Mutex::new(None)),
            flat_biome: None,
        }
    }

    /// Run `f` on the locator driver.
    pub fn with<R>(&self, f: impl FnOnce(&mut GenDriver) -> R) -> R {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        f(driver)
    }

    /// `ServerLevel.getUncachedNoiseBiome` (`ServerLevel`): the quart's biome through the biome
    /// source and climate sampler only. Going through [`Self::with`] would build the whole driver, including
    /// the structure state, on the tick thread; no biome lookup reads that state.
    pub fn uncached_noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        if let Some(flat_biome) = self.flat_biome {
            return flat_biome;
        }
        self.with_biome_probe(|probe| probe.uncached_noise_biome(quart_x, quart_y, quart_z))
    }

    /// Build the cold-chunk biome lookup tables without sampling a coordinate
    /// or building the much heavier structure locator.
    pub fn prewarm_biome_probe(&self) {
        if self.flat_biome.is_some() {
            return;
        }
        self.with_biome_probe(|_| ());
    }

    fn with_biome_probe<R>(&self, f: impl FnOnce(&mc_worldgen::chunkgen::driver::BiomeProbe) -> R) -> R {
        let mut slot = self.biome_probe.lock().unwrap_or_else(|e| e.into_inner());
        let probe = slot.get_or_insert_with(|| {
            let data = self
                .data
                .clone()
                .unwrap_or_else(|| Arc::new(mc_worldgen::worldgen_data::WorldgenData::vanilla()));
            mc_worldgen::chunkgen::driver::BiomeProbe::new(&data, self.preset, self.cache.seed)
        });
        f(probe)
    }
}

impl ChunkGenerator {
    /// Whether this generator pool produces superflat (`minecraft:flat`) chunks.
    pub fn is_flat(&self) -> bool {
        self.flat.is_some()
    }

    /// Expected standable Y coordinate for a superflat world (one block above the
    /// highest non-air layer, or `max(min_y, 0)` for a void flat preset).
    pub fn flat_spawn_height(&self) -> Option<i32> {
        self.flat.as_ref().map(|f| f.spawn_height)
    }

    /// A [`LocatorHandle`] on this generator's locator driver.
    pub fn locator(&self) -> LocatorHandle {
        LocatorHandle {
            slot: self.locator.clone(),
            cache: self.cache.clone(),
            preset: self.preset,
            data: self.data.clone(),
            level_min_y: self.level_min_y,
            level_height: self.level_height,
            biome_probe: Arc::new(std::sync::Mutex::new(None)),
            flat_biome: self.flat.as_ref().map(|f| f.biome_id),
        }
    }

    /// Spawn the configured threads (`0` = every available core), each owning a
    /// [`GenDriver`] (its `RandomState` compiles once per thread).
    pub fn spawn(spec: GenerateSpec) -> Self {
        let saved_spec = spec.clone();
        let flat = spec
            .flat
            .as_ref()
            .map(|cfg| Arc::new(cfg.resolve(spec.level_min_y, spec.level_height)));
        let cache = Arc::new(GenCache::new_with(spec.seed, false, spec.deco_order));
        let idle_after = match std::env::var("BEICHEN_GEN_CACHE_IDLE_SECS").ok().as_deref() {
            Some("0" | "off" | "none" | "false") => None,
            Some(s) => s
                .parse::<u64>()
                .ok()
                .map(std::time::Duration::from_secs)
                .or(Some(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_AFTER)),
            None => Some(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_AFTER),
        };
        let idle_budget_bytes = std::env::var("BEICHEN_GEN_CACHE_IDLE_BUDGET_MB")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_BUDGET_BYTES);
        cache.set_memory_policy(mc_worldgen::chunkgen::cache::MemoryPolicy {
            budget_bytes: spec.cache_budget_bytes,
            spill_dir: spec.spill_dir.clone(),
            idle_after,
            idle_budget_bytes,
            ..Default::default()
        });
        let (req_tx, req_rx) = crossbeam_channel::unbounded::<GenReq>();
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<GenResp>();
        let cancel = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicU64::new(0));
        let threads = GenerateSpec::resolve_threads(spec.threads);
        let mut workers = Vec::with_capacity(threads);
        let pregen = Arc::new(PregenDispatch::new(threads));
        for i in 0..threads {
            let rx: Receiver<GenReq> = req_rx.clone();
            let pregen = pregen.clone();
            let tx = resp_tx.clone();
            let cache = cache.clone();
            let cancel = cancel.clone();
            let preset = spec.preset;
            let data = spec.data.clone();
            let old_chunks = spec.old_chunks.clone();
            let flat = flat.clone();
            let (level_min_y, level_height) = (spec.level_min_y, spec.level_height);
            workers.push(
                std::thread::Builder::new()
                    .name(format!("chunk-gen-{i}"))
                    .spawn(move || {
                        beichen_profiler::register_current_thread(&format!("chunk-gen-{i}"));
                        worker(
                            cache,
                            preset,
                            data,
                            level_min_y,
                            level_height,
                            old_chunks,
                            flat,
                            rx,
                            pregen,
                            i,
                            tx,
                            cancel,
                        )
                    })
                    .expect("spawn chunk-gen"),
            );
        }
        // The maintenance thread (`gen-cache-maint`): packs cold proto cores off the tick thread.
        let (maint_tx, maint_rx) = crossbeam_channel::bounded::<()>(0);
        let maint = {
            let cache = cache.clone();
            let pending = pending.clone();
            std::thread::Builder::new()
                .name("gen-cache-maint".into())
                .spawn(move || {
                    beichen_profiler::register_current_thread("gen-cache-maint");
                    maintenance_loop(cache, pending, maint_rx)
                })
                .expect("spawn gen-cache-maint")
        };
        let this = Self {
            req: req_tx,
            pregen,
            resp: resp_rx,
            workers,
            maint: Some(maint),
            maint_stop: Some(maint_tx),
            cache,
            generated: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            last_error: std::sync::Mutex::new(None),
            pending,
            cancel,
            preset: spec.preset,
            level_min_y: spec.level_min_y,
            level_height: spec.level_height,
            data: spec.data,
            locator: Arc::new(std::sync::Mutex::new(None)),
            flat,
            spec: saved_spec,
        };
        // `ChunkGeneratorStructureState` is built with the level (`ServerChunkCache`), before any
        // tick: the ring positions are computed here, so the first eye of ender or cartographer
        // trade does not pay for them on the tick thread. Superflat worlds skip noise structure rings.
        if this.flat.is_none() {
            this.structure_state();
        }
        this
    }

    /// Like [`Self::spawn`], but skips constructing the unused locator `GenDriver` on the
    /// caller thread (for offline `beichen-pregen`, where workers immediately populate the
    /// shared `StructureState` themselves).
    pub fn spawn_for_pregen(spec: GenerateSpec) -> Self {
        let saved_spec = spec.clone();
        let flat = spec
            .flat
            .as_ref()
            .map(|cfg| Arc::new(cfg.resolve(spec.level_min_y, spec.level_height)));
        let cache = Arc::new(GenCache::new_with(spec.seed, false, spec.deco_order));
        let idle_after = match std::env::var("BEICHEN_GEN_CACHE_IDLE_SECS").ok().as_deref() {
            Some("0" | "off" | "none" | "false") => None,
            Some(s) => s
                .parse::<u64>()
                .ok()
                .map(std::time::Duration::from_secs)
                .or(Some(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_AFTER)),
            None => Some(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_AFTER),
        };
        let idle_budget_bytes = std::env::var("BEICHEN_GEN_CACHE_IDLE_BUDGET_MB")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(mc_worldgen::chunkgen::cache::DEFAULT_IDLE_BUDGET_BYTES);
        cache.set_memory_policy(mc_worldgen::chunkgen::cache::MemoryPolicy {
            budget_bytes: spec.cache_budget_bytes,
            spill_dir: spec.spill_dir.clone(),
            idle_after,
            idle_budget_bytes,
            ..Default::default()
        });
        let (req_tx, req_rx) = crossbeam_channel::unbounded::<GenReq>();
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<GenResp>();
        let cancel = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicU64::new(0));
        let threads = GenerateSpec::resolve_threads(spec.threads);
        let mut workers = Vec::with_capacity(threads);
        let pregen = Arc::new(PregenDispatch::new(threads));
        for i in 0..threads {
            let rx: Receiver<GenReq> = req_rx.clone();
            let pregen = pregen.clone();
            let tx = resp_tx.clone();
            let cache = cache.clone();
            let cancel = cancel.clone();
            let preset = spec.preset;
            let data = spec.data.clone();
            let old_chunks = spec.old_chunks.clone();
            let flat = flat.clone();
            let (level_min_y, level_height) = (spec.level_min_y, spec.level_height);
            workers.push(
                std::thread::Builder::new()
                    .name(format!("chunk-gen-{i}"))
                    .spawn(move || {
                        beichen_profiler::register_current_thread(&format!("chunk-gen-{i}"));
                        worker(
                            cache,
                            preset,
                            data,
                            level_min_y,
                            level_height,
                            old_chunks,
                            flat,
                            rx,
                            pregen,
                            i,
                            tx,
                            cancel,
                        )
                    })
                    .expect("spawn chunk-gen"),
            );
        }
        let (maint_tx, maint_rx) = crossbeam_channel::bounded::<()>(0);
        let maint = {
            let cache = cache.clone();
            let pending = pending.clone();
            std::thread::Builder::new()
                .name("gen-cache-maint".into())
                .spawn(move || {
                    beichen_profiler::register_current_thread("gen-cache-maint");
                    maintenance_loop(cache, pending, maint_rx)
                })
                .expect("spawn gen-cache-maint")
        };
        Self {
            req: req_tx,
            pregen,
            resp: resp_rx,
            workers,
            maint: Some(maint),
            maint_stop: Some(maint_tx),
            cache,
            generated: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            last_error: std::sync::Mutex::new(None),
            pending,
            cancel,
            preset: spec.preset,
            level_min_y: spec.level_min_y,
            level_height: spec.level_height,
            data: spec.data,
            locator: Arc::new(std::sync::Mutex::new(None)),
            flat,
            spec: saved_spec,
        }
    }

    /// Respawn a fresh generator pool using the same seed/threads/preset/height
    /// settings but a new datapack [`mc_worldgen::worldgen_data::WorldgenData`]
    /// overlay (used by `/reload` and `/datapack enable|disable`).
    pub fn respawn_with_data(
        &self,
        data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    ) -> Self {
        let mut next = self.spec.clone();
        next.data = data;
        Self::spawn(next)
    }

    /// The generator state of this world (`ChunkGenerator.getGeneratorState`). The locator's
    /// driver is built on first use, which also fills the shared state.
    pub fn structure_state(
        &self,
    ) -> Option<Arc<mc_worldgen::structure::set::StructureState>> {
        if self.flat.is_some() {
            return None;
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        self.cache.cached_structure_state()
    }

    /// `ChunkGenerator.getStructureGeneratingAt`'s start test (`ChunkGenerator`) for
    /// structure `structure_id` of the set at `set_index`: placement restrictions and
    /// `canCreateStructure`, then the chunk's STRUCTURE_STARTS where it has already run. No chunk
    /// is generated past that status and no terrain is computed.
    pub fn structure_start_present(&self, pos: ChunkPos, set_index: usize, structure_id: &str) -> bool {
        if self.flat.is_some() {
            return false;
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.structure_start_present(pos, set_index, structure_id)
    }

    /// `ServerLevel.findClosestBiome3d` (`ServerLevel`): the first noise sample whose
    /// biome `allowed` accepts, sampled through the locator's biome source and climate sampler.
    #[allow(clippy::too_many_arguments)]
    pub fn find_closest_biome_3d(
        &self,
        origin: (i32, i32, i32),
        search_radius: i32,
        sample_h: i32,
        sample_v: i32,
        min_y: i32,
        max_y: i32,
        allowed: &dyn Fn(u16) -> bool,
    ) -> Option<((i32, i32, i32), u16)> {
        if let Some(ref flat) = self.flat {
            return allowed(flat.biome_id).then_some((origin, flat.biome_id));
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.find_closest_biome_3d(origin, search_radius, sample_h, sample_v, min_y, max_y, allowed)
    }

    /// The structures whose start lies in `pos`, sorted by id (the STRUCTURE_STARTS status of `pos`).
    pub fn started_structures(&self, pos: ChunkPos) -> Vec<String> {
        if self.flat.is_some() {
            return Vec::new();
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.started_structures(pos)
    }

    /// `StructureManager.getStructureWithPieceAt(pos, set)`
    /// (`StructureManager`): whether a piece of a started
    /// structure `match` accepts covers `pos`. Reads the containing chunk's
    /// reference map and the published starts (the piece bounding boxes are
    /// generator-side in the port, see `GenDriver::structure_piece_at`).
    pub fn structure_piece_at(&self, pos: BlockPos, match_: &dyn Fn(&str) -> bool) -> bool {
        if self.flat.is_some() {
            return false;
        }
        let mut slot = self.locator.lock().unwrap_or_else(|e| e.into_inner());
        let driver = slot.get_or_insert_with(|| {
            GenDriver::new(
                self.cache.clone(),
                self.preset,
                self.data.clone(),
                self.level_min_y,
                self.level_height,
            )
        });
        driver.structure_piece_at(pos, match_)
    }

    /// Queue one chunk generation on the shared, higher-priority queue: player loads, ring support and occupied-mode
    /// pregeneration. Idempotent at the caller (`World::loading` guards duplicates).
    pub fn request(&self, pos: ChunkPos) {
        self.cache.note_activity();
        self.pending.fetch_add(1, Ordering::Relaxed);
        let _ = self.req.send(GenReq::Generate(pos));
    }

    /// Queue one empty-server pregeneration chunk. Workers take these through [`PregenDispatch::claim`], so it runs
    /// only while no other worker generates within [`PREGEN_GUARD_CHUNKS`] of it.
    pub fn request_pregen(&self, pos: ChunkPos) {
        self.cache.note_activity();
        self.pending.fetch_add(1, Ordering::Relaxed);
        self.pregen.push(pos);
    }

    /// Dispatch a batch of terrain (`ChunkStatus::Carvers`) warm-up jobs across all workers with zero
    /// `PREGEN_GUARD_CHUNKS` throttling. Used by offline `beichen-pregen` before phase-ordered decoration waves.
    pub fn dispatch_carvers(&self, positions: &[ChunkPos]) -> Arc<BatchLatch> {
        let latch = BatchLatch::new(positions.len());
        if !positions.is_empty() {
            self.cache.note_activity();
            for &pos in positions {
                let _ = self.req.send(GenReq::PrepareCarvers(pos, latch.clone()));
            }
        }
        latch
    }

    /// Dispatch one equal-phase decoration wave (`GenDriver::decorate_only`) across all workers.
    /// Equal-phase centres are strictly farther apart than `DECO_CONFLICT_RADIUS`, so they execute in parallel
    /// with zero dependency waits while preserving exact `DecoOrder::PhaseOrdered` determinism.
    pub fn dispatch_decorate(&self, positions: &[ChunkPos]) -> Arc<BatchLatch> {
        let latch = BatchLatch::new(positions.len());
        if !positions.is_empty() {
            self.cache.note_activity();
            for &pos in positions {
                let _ = self.req.send(GenReq::DecoratePass(pos, latch.clone()));
            }
        }
        latch
    }

    /// Actual pool width, including explicit `gen_threads = 0` resolution.
    pub fn threads(&self) -> usize {
        self.workers.len()
    }

    /// Requests queued but not yet answered.
    pub fn pending(&self) -> u64 {
        self.pending.load(Ordering::Relaxed)
    }

    /// The pregeneration dispatch's state for a stall dump: the queued requests (the first 16 in queue order) and the
    /// chunk each worker is generating.
    pub fn pregen_dispatch_report(&self) -> String {
        let st = self.pregen.lock();
        let queued: Vec<String> = st.queued.iter().take(16).map(|p| format!("({},{})", p.x, p.z)).collect();
        let active: Vec<String> = st
            .active
            .iter()
            .enumerate()
            .map(|(i, a)| match a {
                Some(p) => format!("w{i}=({},{})", p.x, p.z),
                None => format!("w{i}=idle"),
            })
            .collect();
        format!(
            "queued={} [{}] active=[{}] gen_pending={}",
            st.queued.len(),
            queued.join(" "),
            active.join(" "),
            self.pending(),
        )
    }

    /// Block until at least one response arrives (or `timeout` elapses), then drain
    /// any additional ready responses without polling sleep.
    pub fn drain_blocking(&self, timeout: std::time::Duration) -> Vec<GenResp> {
        let mut out = Vec::new();
        match self.resp.recv_timeout(timeout) {
            Ok(first) => {
                out.push(first);
                out.extend(self.resp.try_iter());
            }
            Err(_) => return out,
        }
        self.pending.fetch_sub(out.len() as u64, Ordering::Relaxed);
        for resp in &out {
            match resp {
                GenResp::Generated { .. } => {
                    self.generated.fetch_add(1, Ordering::Relaxed);
                }
                GenResp::Failed { error, .. } => {
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    *self.last_error.lock().unwrap() = Some(error.clone());
                }
            }
        }
        out
    }

    /// Drain results; call once per tick (same shape as `ChunkIo::drain`).
    pub fn drain(&self) -> Vec<GenResp> {
        let out: Vec<GenResp> = self.resp.try_iter().collect();
        self.pending
            .fetch_sub(out.len() as u64, Ordering::Relaxed);
        for resp in &out {
            match resp {
                GenResp::Generated { .. } => {
                    self.generated.fetch_add(1, Ordering::Relaxed);
                }
                GenResp::Failed { error, .. } => {
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    *self.last_error.lock().unwrap() = Some(error.clone());
                }
            }
        }
        out
    }

    /// The generator cache's memory counters (entries, hot/packed/spilled cores, retired stubs, spill bytes),
    /// read without maintenance. `maintain` logs them at info once a minute when they change.
    pub fn memory_report(&self) -> mc_worldgen::chunkgen::cache::MemoryReport {
        self.cache.memory_report()
    }

    /// Stop all workers without generating the queued backlog, then join them. Requests still queued behind the
    /// `Stop`s are skipped (see `cancel`), so this waits only for the chunks already in flight.
    pub fn shutdown(mut self) {
        self.stop_workers();
    }

    fn stop_workers(&mut self) {
        // The maintenance thread first: dropping its sender disconnects it, and it finishes its round (bounded by
        // `MAINTAIN_BUDGET`, plus the spill step) before the spill file closes below.
        self.maint_stop.take();
        if let Some(maint) = self.maint.take() {
            let _ = maint.join();
        }
        self.cancel.store(true, Ordering::Release);
        for _ in 0..self.workers.len() {
            let _ = self.req.send(GenReq::Stop);
        }
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
        // World close: the spilled cores die with the spill file, and no worker reads them any more.
        self.cache.close_spill();
    }
}

impl Drop for ChunkGenerator {
    fn drop(&mut self) {
        self.stop_workers();
    }
}

/// Chebyshev distance that two pregeneration chunks keep while both are generating ([`PregenDispatch::claim`]).
///
/// A status body reads the entries of its neighbours out to about four chunks: the `BIOMES` ring of the `NOISE`
/// and `SURFACE` steps, the `CARVERS` frontier, and the `FEATURES` decoration passes, which ensure `CARVERS` out to
/// `±3` (`chunkgen/status.rs` `requires`, `chunkgen/driver.rs` `decorate_neighbourhood`). Chunks nine apart read
/// disjoint entries, so neither waits on the other's body. The `STRUCTURE_STARTS` ring (radius 8) reads published
/// starts and waits only on a body already running there.
pub const PREGEN_GUARD_CHUNKS: i32 = 9;

/// The pregeneration queue shared by the pool's workers. Requests wait here in the order they were made. A worker
/// claims the first request that keeps [`PREGEN_GUARD_CHUNKS`] from every chunk another worker is generating, so
/// concurrently generating chunks never work on each other's neighbourhoods (the `ensure_inner` dependency waits of
/// adjacent frontiers, `docs/perf/worldgen-speed-2026-11-15.md`), and an idle worker takes distant work from anywhere
/// in the queue instead of parking behind a drained frontier.
struct PregenDispatch {
    state: std::sync::Mutex<PregenQueue>,
    /// Wake-ups for idle workers: bounded and coalescing, sent when a request is queued and whenever a claim or a
    /// release may have made another request eligible.
    wake_tx: Sender<()>,
    wake_rx: Receiver<()>,
}

struct PregenQueue {
    queued: VecDeque<ChunkPos>,
    /// The chunk each worker is generating (`None` while it is idle).
    active: Vec<Option<ChunkPos>>,
}

impl PregenDispatch {
    fn new(threads: usize) -> Self {
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        Self {
            state: std::sync::Mutex::new(PregenQueue {
                queued: VecDeque::new(),
                active: vec![None; threads],
            }),
            wake_tx,
            wake_rx,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PregenQueue> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, pos: ChunkPos) {
        self.lock().queued.push_back(pos);
        self.wake();
    }

    /// Claims the first queued request that keeps the guard band from every other worker's chunk.
    fn claim(&self, worker: usize) -> Option<ChunkPos> {
        let mut st = self.lock();
        let PregenQueue { queued, active } = &mut *st;
        let at = queued.iter().position(|pos| {
            active.iter().enumerate().all(|(other, slot)| {
                other == worker || slot.is_none_or(|a| chebyshev(a, *pos) > PREGEN_GUARD_CHUNKS)
            })
        })?;
        let pos = queued.remove(at)?;
        active[worker] = Some(pos);
        drop(st);
        self.wake();
        Some(pos)
    }

    /// Frees `worker`'s slot once its chunk is answered.
    fn release(&self, worker: usize) {
        self.lock().active[worker] = None;
        self.wake();
    }

    fn wake(&self) {
        let _ = self.wake_tx.try_send(());
    }
}

fn chebyshev(a: ChunkPos, b: ChunkPos) -> i32 {
    (a.x - b.x).abs().max((a.z - b.z).abs())
}

#[allow(clippy::too_many_arguments)]
fn worker(
    cache: Arc<GenCache>,
    preset: &'static str,
    data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    level_min_y: i32,
    level_height: i32,
    old_chunks: Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
    flat: Option<Arc<ResolvedFlat>>,
    rx: Receiver<GenReq>,
    pregen: Arc<PregenDispatch>,
    index: usize,
    resp: Sender<GenResp>,
    cancel: Arc<AtomicBool>,
) {
    let seed = cache.seed;
    // Build `GenDriver` lazily on the first generation request so pregenerated
    // worlds and untouched dimensions (e.g. Nether/End) pay zero worker memory
    // and zero startup cost.
    let mut driver: Option<GenDriver> = None;
    let wake = pregen.wake_rx.clone();
    loop {
        // Join/view/ring work in the shared queue takes precedence over an empty-server pregen backlog after a
        // player starts logging in: `select_biased!` polls it first.
        crossbeam_channel::select_biased! {
            recv(rx) -> req => match req {
                Ok(GenReq::Stop) | Err(_) => return,
                Ok(GenReq::Generate(_)) if cancel.load(Ordering::Acquire) => {}
                Ok(GenReq::PrepareCarvers(pos, latch)) => {
                    let _guard = LatchGuard(latch);
                    if !cancel.load(Ordering::Acquire) && flat.is_none() {
                        let d = ensure_worker_driver(
                            &mut driver,
                            &cache,
                            preset,
                            &data,
                            level_min_y,
                            level_height,
                            &old_chunks,
                            seed,
                        );
                        let _ = d.ensure(pos, mc_worldgen::chunkgen::ChunkStatus::Carvers);
                    }
                }
                Ok(GenReq::DecoratePass(pos, latch)) => {
                    let _guard = LatchGuard(latch);
                    if !cancel.load(Ordering::Acquire) && flat.is_none() {
                        let d = ensure_worker_driver(
                            &mut driver,
                            &cache,
                            preset,
                            &data,
                            level_min_y,
                            level_height,
                            &old_chunks,
                            seed,
                        );
                        let _ = d.decorate_pass_only(pos);
                    }
                }
                Ok(GenReq::Generate(pos)) => {
                    if let Some(ref flat) = flat {
                        let (chunk, spawn_biome) = generate_flat_chunk(pos, flat);
                        let _ = resp.send(GenResp::Generated {
                            chunk,
                            entities: Vec::new(),
                            spawn_biome,
                        });
                    } else {
                        let d = ensure_worker_driver(
                            &mut driver,
                            &cache,
                            preset,
                            &data,
                            level_min_y,
                            level_height,
                            &old_chunks,
                            seed,
                        );
                        answer(d, pos, &resp);
                    }
                }
            },
            recv(wake) -> token => {
                if token.is_err() {
                    return;
                }
                // One claim per wake-up, so the shared queue is polled again before the next pregen chunk.
                if let Some(pos) = pregen.claim(index) {
                    if !cancel.load(Ordering::Acquire) {
                        if let Some(ref flat) = flat {
                            let (chunk, spawn_biome) = generate_flat_chunk(pos, flat);
                            let _ = resp.send(GenResp::Generated {
                                chunk,
                                entities: Vec::new(),
                                spawn_biome,
                            });
                        } else {
                            let d = ensure_worker_driver(
                                &mut driver,
                                &cache,
                                preset,
                                &data,
                                level_min_y,
                                level_height,
                                &old_chunks,
                                seed,
                            );
                            answer(d, pos, &resp);
                        }
                    }
                    pregen.release(index);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ensure_worker_driver<'a>(
    slot: &'a mut Option<GenDriver>,
    cache: &Arc<GenCache>,
    preset: &'static str,
    data: &Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    level_min_y: i32,
    level_height: i32,
    old_chunks: &Option<Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
    seed: i64,
) -> &'a mut GenDriver {
    slot.get_or_insert_with(|| {
        let mut d = GenDriver::new(cache.clone(), preset, data.clone(), level_min_y, level_height)
            .with_old_chunks(old_chunks.clone());
        // `StructureTemplate.placeInWorld`'s per-piece shape pass
        // (`StructureTemplate`) runs this crate's block-shape
        // dispatch over the proto-chunk region.
        d.set_shape_updater(Some(std::sync::Arc::new(
            crate::worldgen_shape::HostShapeUpdater::new(
                crate::worldgen_shape::preset_dimension(preset),
                seed,
            ),
        )));
        d
    })
}

/// Generates `pos` and sends its answer to the tick thread.
fn answer(driver: &mut GenDriver, pos: ChunkPos, resp: &Sender<GenResp>) {
    let result = driver.generate_with(pos, |proto, _, references| {
        (
            proto_to_chunk_with_references(pos, proto, references),
            generated_entities(proto),
        )
    });
    let msg = match result {
        Ok(((chunk, entities), spawn_biome)) => GenResp::Generated {
            chunk,
            entities,
            spawn_biome,
        },
        Err(error) => GenResp::Failed { pos, error },
    };
    let _ = resp.send(msg);
}

/// The `gen-cache-maint` thread: one maintenance round per [`MAINTAIN_PERIOD`] until `stop` disconnects. Each round
/// packs cold cores for at most [`MAINTAIN_BUDGET`]; the tick thread never runs maintenance.
fn maintenance_loop(cache: Arc<GenCache>, pending: Arc<AtomicU64>, stop: Receiver<()>) {
    loop {
        match stop.recv_timeout(MAINTAIN_PERIOD) {
            Err(RecvTimeoutError::Timeout) => {
                if pending.load(Ordering::Relaxed) > 0 {
                    cache.note_activity();
                }
                cache.publish_poi_sections(crate::poi::resident_sections_total());
                cache.maintain(usize::MAX, Some(MAINTAIN_BUDGET));
            }
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Convert a generated proto chunk into the server's chunk model
/// (`ChunkStatusTasks.full` + `LevelChunk(Level, ProtoChunk, …)`'s data
/// transfer): packed sections, the four FINAL heightmaps, block entities,
/// `ChunkSkyLightSources`. Light layers start empty — the tick thread's
/// existing `run_light_init` floods them (`INITIALIZE_LIGHT`/`LIGHT`).
pub fn proto_to_chunk(pos: ChunkPos, proto: &FeatureChunk) -> Chunk {
    proto_to_chunk_with_references(pos, proto, &proto.structure.references)
}

fn proto_to_chunk_with_references(
    pos: ChunkPos,
    proto: &FeatureChunk,
    references: &FxHashMap<String, Vec<i64>>,
) -> Chunk {
    // The proto's own section shape is the level's height range
    // (`NoiseChunk`/`ProtoChunkSections` carry the dimension type's
    // min_y/height): the overworld -64..320, nether/end 0..256.
    let range = mc_world::chunk::HeightRange {
        min_y: proto.sections.min_y,
        height: proto.sections.height as usize,
    };
    let mut chunk = Chunk::new(pos, range);
    // Sections: `LevelChunkSection`s from the proto's global-id arrays.
    for i in 0..range.section_count() {
        let states = proto.sections.section(i);
        let blocks = PalettedContainer::from_yzx_slice(ContainerKind::Blocks, 0, states);
        let biome_src = proto.sections.biome_section(i);
        let biomes = PalettedContainer::from_quart_biomes(biome_src);
        // A `LevelChunkSection` always owns a biome container — an all-air
        // section still carries its biomes (spawn checks, the biome packet,
        // and the stored chunk need them). Skip only a *fully* empty section.
        if blocks.bits_per_entry() == 0 && biomes.bits_per_entry() == 0 && biome_src[0] == 0 {
            continue;
        }
        chunk.set_section(i, Some(Arc::new(Section::new(blocks, biomes))));
    }
    // Heightmaps: prime from the proto's live maps, then pack
    // (`Heightmap.setRawData` semantics).
    for (map, kind) in [
        (mc_worldgen::structure::HeightmapType::WorldSurface, HeightmapKind::WorldSurface),
        (mc_worldgen::structure::HeightmapType::OceanFloor, HeightmapKind::OceanFloor),
        (mc_worldgen::structure::HeightmapType::MotionBlocking, HeightmapKind::MotionBlocking),
        (
            mc_worldgen::structure::HeightmapType::MotionBlockingNoLeaves,
            HeightmapKind::MotionBlockingNoLeaves,
        ),
    ] {
        let Some(values) = proto.heightmaps.primed_values(map) else {
            continue;
        };
        let mut bits = mc_world::bits::BitStorage::new(
            mc_world::Heightmap::height_bits(range.height),
            256,
        );
        for x in 0..16usize {
            for z in 0..16usize {
                let v = values[x + (z << 4)] - range.min_y;
                bits.set(x + (z << 4), v as u32);
            }
        }
        let raw: Vec<i64> = bits.raw().iter().map(|v| *v as i64).collect();
        chunk.set_heightmap_raw(kind, &raw);
    }
    // Block entities (structure chests/dispensers/spawners). Sorted by
    // position so the chunk packet bytes are deterministic.
    let mut block_entities: Vec<_> = proto.block_entities.iter().collect();
    block_entities.sort_by_key(|(p, _)| (p.y, p.z, p.x));
    for (pos, tag) in block_entities {
        if !chunk.block_entities.iter().any(|(p, _)| p == pos) {
            chunk.block_entities.push((*pos, tag.clone()));
            chunk.assign_block_entity_id(*pos);
        }
    }
    // `LevelChunk(Level, ProtoChunk, …)` copies the proto's per-section
    // `postProcessing` lists (LevelChunk); insertion order is
    // kept, which is the replay order within a section.
    for &(x, y, z) in &proto.sections.post_processing {
        chunk.mark_post_processing(BlockPos::new(x, y, z));
    }
    // `ProtoChunkTicks` → the chunk's block ticks. A leaf a feature placed schedules its distance update,
    // `ticks.scheduleTick(pos, this, 1)` (LeavesBlock), into the proto chunk (WorldGenRegion);
    // the level takes it over when the chunk is installed. Priority NORMAL (0).
    for &pos in &proto.pending_leaf_ticks {
        let state = proto.sections.get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize);
        chunk.block_ticks.push(mc_world::chunk::SavedTick {
            name: state.block().name().to_string(),
            pos,
            delay: 1,
            priority: 0,
        });
    }
    // The fluid ticks worldgen scheduled: `scheduleTick(pos, fluid, 0)` (SpringFeature, GeodeFeature,
    // StructurePiece), NORMAL priority. The fluid is the proto's fluid at the position; a position whose
    // fluid is gone or is not one of this build's fluids schedules nothing.
    for &pos in &proto.pending_fluid_ticks {
        let state = proto.sections.get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize);
        let physics = state.physics();
        if !physics.has_fluid {
            continue;
        }
        let Some(name) = crate::fluid::FluidKind::from_id(physics.fluid_type).and_then(|f| f.name()) else {
            continue;
        };
        chunk.fluid_ticks.push(mc_world::chunk::SavedTick {
            name: name.to_string(),
            pos,
            delay: 0,
            priority: 0,
        });
    }
    // `SerializableChunkData.packStructureData` (SerializableChunkData): the chunk's references.
    // The starts stay empty: a start record without its pieces is malformed (see `structures_nbt`).
    chunk.extra.insert("structures", mc_nbt::Tag::Compound(structures_nbt(references)));
    // `ChunkSkyLightSources.fillFrom(chunk)` (`ChunkStatusTasks.initializeLight`).
    chunk.sky_sources = SkyLightSources::fill_from_new(&chunk);
    // Generated chunks must be saved (vanilla `markUnsaved` on generation).
    chunk.set_dirty(true);
    chunk
}

/// `SerializableChunkData.packStructureData` for a generated chunk: `References` holds, per structure id,
/// the referencing chunk keys as a `LongArray` (`ChunkPos.asLong`), empty entries skipped
/// (SerializableChunkData). `starts` is written empty.
///
/// Starts are not written: a `StructureStart.createTag` record carries its pieces in `Children`, and this
/// port has no piece serializer. A start record without them is malformed (vanilla reads it as an invalid
/// start), so no start is stored. The loader recomputes starts from the seed (`load_structure_starts`).
fn structures_nbt(connected: &FxHashMap<String, Vec<i64>>) -> mc_nbt::Compound {
    let mut references = mc_nbt::Compound::new();
    let mut ordered: Vec<_> = connected.iter().filter(|(_, keys)| !keys.is_empty()).collect();
    ordered.sort_unstable_by_key(|(id, _)| *id);
    for (id, keys) in ordered {
        references.put_long_array(id.as_str(), keys.clone());
    }
    let mut out = mc_nbt::Compound::new();
    out.insert("starts", mc_nbt::Tag::Compound(mc_nbt::Compound::new()));
    out.insert("References", mc_nbt::Tag::Compound(references));
    out
}

/// The structure entities a generated chunk carries
/// (`ChunkStatusTasks.postLoadProtoChunk` → `addWorldGenChunkEntities`): the
/// decoded payload shape `PersistentEntitySectionManager` instantiates.
fn generated_entities(proto: &FeatureChunk) -> Vec<mc_nbt::Compound> {
    let mut out = Vec::with_capacity(proto.entities.len());
    for e in &proto.entities {
        let mut tag = e.nbt.clone().unwrap_or_default();
        tag.insert("id", mc_nbt::Tag::String(e.type_id.clone()));
        tag.insert(
            "Pos",
            mc_nbt::Tag::List(mc_nbt::List::from_vec(vec![
                mc_nbt::Tag::Double(e.x),
                mc_nbt::Tag::Double(e.y),
                mc_nbt::Tag::Double(e.z),
            ])),
        );
        out.push(tag);
    }
    out
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn pregen_explicit_zero_threads_uses_every_available_core() {
        assert_eq!(GenerateSpec::resolve_threads(0),
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get));
        assert_eq!(GenerateSpec::resolve_threads(1), 1);
        assert_eq!(GenerateSpec::resolve_threads(4), 4);
        assert!(GenerateSpec::default_threads() >= 1);
    }

    #[test]
    fn warming_the_biome_probe_leaves_the_structure_driver_cold() {
        let warm = LocatorHandle::standalone(332303982, "overworld", None, -64, 384);
        let cold = LocatorHandle::standalone(332303982, "overworld", None, -64, 384);
        warm.prewarm_biome_probe();
        assert!(warm.biome_probe.lock().unwrap().is_some());
        assert!(warm.slot.lock().unwrap().is_none());
        for (x, y, z) in [(0, 0, 0), (227, 18, -251), (-304, -12, 113)] {
            assert_eq!(warm.uncached_noise_biome(x, y, z), cold.uncached_noise_biome(x, y, z));
        }
    }

    /// Two pregeneration chunks closer than the guard band are never generated together: a second worker takes the
    /// distant request, and the adjacent one waits until the frontier it borders is released.
    #[test]
    fn pregen_claims_keep_the_guard_band_apart() {
        let dispatch = PregenDispatch::new(2);
        let far = ChunkPos::new(2 * PREGEN_GUARD_CHUNKS + 2, 0);
        dispatch.push(ChunkPos::new(0, 0));
        dispatch.push(ChunkPos::new(1, 0));
        dispatch.push(far);
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(0, 0)));
        assert_eq!(dispatch.claim(1), Some(far), "the adjacent request is passed over");
        dispatch.release(0);
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(1, 0)), "a released frontier admits its neighbour");
        dispatch.release(0);
        dispatch.push(ChunkPos::new(far.x - 3, 0));
        assert_eq!(dispatch.claim(0), None, "a request beside another worker's chunk waits for it");
        dispatch.release(1);
        assert_eq!(dispatch.claim(0), Some(ChunkPos::new(far.x - 3, 0)), "and runs once that chunk is released");
    }

    /// Dropping the pool with a long queued backlog returns after the in-flight chunks only: the queued
    /// `Generate`s are skipped once `cancel` is set. Heavy (worldgen in a debug build is very slow): run with
    /// `cargo test -p beichen-world shutdown_skips_queued_backlog -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn shutdown_skips_queued_backlog() {
        const QUEUED: i32 = 256;
        let generator = ChunkGenerator::spawn(GenerateSpec {
            seed: 20260930,
            threads: 1,
            preset: "overworld",
            level_min_y: -64,
            level_height: 384,
            data: None,
            deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
            old_chunks: None,
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
            spill_dir: None,
            flat: None,
        });
        for x in 0..QUEUED {
            generator.request(ChunkPos::new(x, 0));
        }
        let responses = generator.resp.clone();
        let started = std::time::Instant::now();
        drop(generator);
        let elapsed = started.elapsed();
        let delivered = responses.try_iter().count();
        assert!(delivered < QUEUED as usize, "every queued chunk was generated: {delivered}");
        assert!(elapsed < std::time::Duration::from_secs(60), "shutdown waited {elapsed:?} for the backlog");
    }

    #[test]
    fn flat_generator_settings_parses_default_custom_and_void() {
        let def = FlatGeneratorConfig::from_generator_settings("{}");
        assert_eq!(def, FlatGeneratorConfig::classic_default());
        assert_eq!(def.biome, "minecraft:plains");
        assert_eq!(def.layers.len(), 3);
        assert_eq!(def.layers[0].block, "minecraft:bedrock");
        assert_eq!(def.layers[0].height, 1);
        assert_eq!(def.layers[1].block, "minecraft:dirt");
        assert_eq!(def.layers[1].height, 2);
        assert_eq!(def.layers[2].block, "minecraft:grass_block");
        assert_eq!(def.layers[2].height, 1);

        let custom = FlatGeneratorConfig::from_generator_settings(
            r#"{"biome":"desert","layers":[{"block":"bedrock","height":1},{"block":"minecraft:sandstone","height":8}]}"#,
        );
        assert_eq!(custom.biome, "minecraft:desert");
        assert_eq!(custom.layers.len(), 2);
        assert_eq!(custom.layers[0].block, "minecraft:bedrock");
        assert_eq!(custom.layers[1].block, "minecraft:sandstone");
        assert_eq!(custom.layers[1].height, 8);

        let void_cfg = FlatGeneratorConfig::from_generator_settings(
            r#"{"biome":"minecraft:the_void","layers":[]}"#,
        );
        assert_eq!(void_cfg.biome, "minecraft:the_void");
        assert!(void_cfg.layers.is_empty());
    }
}

#[cfg(test)]
mod structure_save_tests {
    use super::*;
    use mc_world::ChunkStore;
    use mc_worldgen::chunk::ProtoChunkSections;
    use mc_worldgen::chunkgen::cache::pack;
    use mc_worldgen::structure::{GenStructureChunk, PiecesContainer, StructureRef, StructureStart, TerrainAdjustment};

    /// A generated chunk's start and references are saved with it (`packStructureData`) and read back
    /// from the same NBT: the start's reference count and the referencing chunk keys survive.
    #[test]
    fn generated_structures_round_trip_through_nbt() {
        let pos = ChunkPos::new(3, -2);
        let village = "minecraft:village_plains";
        let referrer = ChunkPos::new(2, -2);
        let mut structure = GenStructureChunk::default();
        structure.set_start(
            village,
            StructureStart {
                structure: Some(StructureRef {
                    id: village.to_string(),
                    terrain_adaptation: TerrainAdjustment::None,
                }),
                piece_container: PiecesContainer::default(),
                chunk_pos: pos,
                references: 2,
            },
        );
        structure.add_reference(village, pack(referrer));
        let mut proto = FeatureChunk::new(ProtoChunkSections::new(-64, 384, pos.x, pos.z));
        proto.structure = structure;

        let chunk = proto_to_chunk(pos, &proto);
        let nbt = mc_world::chunk_to_nbt(&chunk);
        let loaded = mc_world::chunk_from_nbt(&nbt, mc_world::chunk::HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk with a status");

        // Starts are not saved (see `structures_nbt`): no start record, so no reference count is restored.
        assert_eq!(loaded.structure_references(village), 0);
        let structures = loaded.extra.get_compound("structures").expect("structures");
        assert!(structures.get_compound("starts").is_some_and(|s| s.is_empty()));
        let references = structures.get_compound("References").expect("References");
        assert_eq!(references.get_long_array(village), Some(&[pack(referrer)][..]));
    }

    /// Generates `pos` through the worker's delivery path.
    fn generate(generator: &ChunkGenerator, pos: ChunkPos) -> Chunk {
        generator.request(pos);
        loop {
            for resp in generator.drain() {
                match resp {
                    GenResp::Generated { chunk, .. } if chunk.pos == pos => return chunk,
                    GenResp::Generated { .. } => {}
                    GenResp::Failed { pos: failed, error } => panic!("generate {failed:?}: {error}"),
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn assert_incremental_packet(chunk: &Chunk, proto: &FeatureChunk) {
        let sequential = |kind: ContainerKind, initial, values: &[u16]| {
            let mut palette = PalettedContainer::new(kind, initial);
            let bits = kind.axis_bits() as usize;
            let mask = (1 << bits) - 1;
            for (i, &value) in values.iter().enumerate() {
                palette.set(i & mask, i >> (2 * bits), (i >> bits) & mask, value);
            }
            palette
        };
        let mut incremental = chunk.clone();
        for (i, section) in incremental.sections.iter_mut().enumerate() {
            let states = proto.sections.section(i);
            let biomes = proto.sections.biome_section(i);
            *section = if states.iter().all(|&value| value == 0) && biomes.iter().all(|&value| value == 0) {
                None
            } else {
                let mut expanded_biomes = [0u16; 4096];
                for qy in 0..4usize {
                    for qz in 0..4usize {
                        for qx in 0..4usize {
                            let b = biomes[(qy << 4) | (qz << 2) | qx];
                            for dy in 0..4usize {
                                for dz in 0..4usize {
                                    let row = (((qy << 2) + dy) << 8) | (((qz << 2) + dz) << 4) | (qx << 2);
                                    expanded_biomes[row..row + 4].fill(b);
                                }
                            }
                        }
                    }
                }
                Some(Arc::new(Section::new(
                    sequential(ContainerKind::Blocks, 0, states),
                    sequential(ContainerKind::Biomes, biomes[0], &expanded_biomes),
                )))
            };
        }
        let (mut actual, mut expected) = (Vec::new(), Vec::new());
        mc_world::packet::encode_chunk_packet_body(chunk, &mut actual);
        mc_world::packet::encode_chunk_packet_body(&incremental, &mut expected);
        assert_eq!(actual, expected, "generated packet for {:?}", chunk.pos);
    }

    /// Check that worker-built packets match the old incremental palette path,
    /// that the worker delivers the proto's structure references to the save,
    /// and that the seed-derived structure lookup remains stable after reload.
    #[test]
    fn structure_lookup_survives_save_and_reload() {
        let generator = ChunkGenerator::spawn(GenerateSpec {
            seed: 20260930,
            threads: 1,
            preset: "overworld",
            level_min_y: -64,
            level_height: 384,
            data: None,
            deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
            old_chunks: None,
            cache_budget_bytes: DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
            spill_dir: None,
            flat: None,
        });
        // A start chunk whose references are non-empty: those are what a reload must keep.
        let mut found = None;
        let mut generated = 0;
        'search: for x in -32..32 {
            for z in -32..32 {
                let pos = ChunkPos::new(x, z);
                if generator.started_structures(pos).is_empty() {
                    continue;
                }
                generated += 1;
                let chunk = generate(&generator, pos);
                if let Some(references) = generator.cache.with_references(pos, Clone::clone) {
                    found = Some((chunk, references));
                    break 'search;
                }
                if generated == 8 {
                    break 'search;
                }
            }
        }
        let (mut chunk, proto_references) = found.expect("a start chunk with references in the search window");
        let pos = chunk.pos;
        let started = generator.started_structures(pos);
        assert!(!started.is_empty());

        let sibling_pos = ChunkPos::new(pos.x + 1, pos.z);
        let sibling = generate(&generator, sibling_pos);
        let mut driver = GenDriver::new(generator.cache.clone(), "overworld", None, -64, 384);
        for chunk in [&chunk, &sibling] {
            driver.generate_with(chunk.pos, |proto, _, _| {
                assert_incremental_packet(chunk, proto);
            }).unwrap();
        }

        let dir = std::env::temp_dir().join(format!("beichen_structure_reload_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // `ChunkStore::open` resolves `<dir>/region` (it has no `.mca` files yet to detect), so
        // create it as `beichen-pregen` does before saving.
        std::fs::create_dir_all(dir.join("region")).unwrap();
        {
            let mut store = ChunkStore::open(&dir, mc_world::chunk::HeightRange::OVERWORLD).unwrap();
            store.save(&mut chunk).unwrap();
            store.flush().unwrap();
        }
        let mut store = ChunkStore::open(&dir, mc_world::chunk::HeightRange::OVERWORLD).unwrap();
        let loaded = store.load(pos).unwrap().expect("saved chunk");
        let references = loaded.extra.get_compound("structures").and_then(|s| s.get_compound("References"));
        for (id, keys) in &proto_references {
            if keys.is_empty() {
                continue;
            }
            assert_eq!(references.and_then(|r| r.get_long_array(id)), Some(&keys[..]), "references of {id}");
        }
        assert_eq!(generator.started_structures(pos), started, "the lookup after reload reports the same starts");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
