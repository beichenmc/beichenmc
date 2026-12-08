//! `beichen_world::pregen` — the bank export behind `beichen-pregen`: pregenerate
//! a Meetups arena bank with the live worldgen driver (plan W10: the Rust
//! replacement for `tools/arena_bank/arena_bank.py`).
//!
//! ## Why this module lives in `beichen-world`
//!
//! A bank needs three things together: the generation engine
//! (`mc-worldgen`'s live `chunkgen` driver — `GenCache`/`GenDriver`, wrapped
//! by the `ChunkGenerator` pool the server spawns), the platform conversion
//! `FeatureChunk → mc_world::Chunk` (`beichen_world::chunkgen::proto_to_chunk`,
//! the same conversion the live generator runs before delivery), and
//! the Anvil region writer (`mc-world`'s `ChunkStore`/`RegionFile`).
//! `beichen-world` is the only crate that already depends on both
//! `mc-worldgen` and `mc-world`, and it owns `proto_to_chunk` — a bin in
//! `crates/worldgen` cannot write region files (no `mc-world` dependency) and
//! a bin in `crates/server` would link the whole gameplay crate into a batch
//! tool.
//!
//! ## What it writes
//!
//! Cell geometry is `arena_bank.py` section 2 (meetups-core-spec): a
//! 200-block grid pitch over 24 columns, a play radius (`--pregen-radius`,
//! default 96) and a 7-chunk view margin, so a cell's generation rectangle
//! is the chunk range covering `center ± (radius + 112)` blocks (default
//! ± 208). For each cell the tool requests the
//! rectangle through the live pool in the order a vanilla
//! `forceload add` of that rectangle reaches `FEATURES`
//! (at
//! most 256 chunks per command, each walked `x` outer / `z` inner; mirrors
//! `xtask/src/worldgen_diff.rs::reference_rect_order`), receives packed
//! chunks (sections, the four FINAL heightmaps of
//! `ChunkStatus.CARVERS.heightmapsAfter`, block entities,
//! `ChunkSkyLightSources`), settles light over the cell window
//! (`ThreadedLevelLightEngine.initializeLight`/`lightChunk` semantics) and
//! persists with the region writer:
//!
//! * `<out>/dimensions/minecraft/overr.X.Z.mca` — chunks at
//!   `Status = minecraft:full` ('s full status), with the
//!   four heightmaps, the settled sky/block light rows and
//!   `isLightOn`.
//! * `<out>/dimensions/minecraft/over — the structure
//!   entities a chunk carries (`addWorldGenChunkEntities`), written only
//!   when non-empty.
//! * `<out>/level.dat` — `WorldGenSettings.seed` + `RandomSeed` + spawn, so
//!   the bank is self-describing (`read_level_dat` reads both seed tags).
//! * `<out>/arena_bank.json` — the same schema as `arena_bank.py`'s
//!   manifest (step 200, columns 24, pregen radius/gen half from
//!   `--pregen-radius` — defaults 96/208, cells
//!   with `play`/`gen` rects + `verified` counts, `cell_times`, `timing_s`,
//!   `chunks`).
//! * `<out>/worldgen_ref.json` — the cell rects for `cargo xtask
//!   worldgen-diff --build-mask` (`reference_manifest_rects`).
//!
//! Cells overlap (a 27-chunk-wide gen rect on a 12.5-chunk pitch), like in
//! `arena_bank.py`: a chunk is generated once — the first cell that covers
//! it. Each cell lights the fresh coverage and its neighbours, reloading
//! bounded context from earlier cells when the walk changes rows. The
//! vanilla bank additionally carries a 13-chunk
//! ring at `minecraft:structure_starts` (the forceload ticket propagation);
//! this tool writes the generation rectangles only, which is exactly the
//! view coverage of the play areas (radius + 7 chunks of view margin).
//!
//! ## What it deliberately does NOT generate: natural spawns
//!
//! `ChunkStatusTasks.generateSpawn` runs
//! `NaturalSpawner.spawnMobsForChunkGeneration` per chunk; that pass needs
//! the live entity store, `SpawnPlacements` rules, biome spawn-cost budgets
//! and the plugin `CreatureSpawn` seam, all of which live in
//! `beichen-server` (this bin cannot depend on it — the crate boundary is
//! documented above). A bank is a PvP arena and the pass would fill it with
//! passive animals nobody wants, so the tool writes the structure entities a
//! chunk carries and stops there. A pregenerated **survival** world must use
//! the server's own `/pregen` (`crates/pregen_cmds.rs`),
//! which walks chunks through `World::pregen_probe` → `on_gen_resp`
//! `Server::handle_ready_chunk` and therefore runs the same SPAWN step a
//! player-triggered generation does (the 2026-11-16 density run measured its
//! animals on the live server).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use mc_data::math::ChunkPos;
use mc_world::light::{LevelLightEngine, LightWorld};
use mc_world::{Chunk, ChunkStore, ReadScratch, RegionCache};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;

use std::sync::Arc;

use crate::chunkgen::{ChunkGenerator, GenResp, GenerateSpec, DEFAULT_CACHE_BUDGET_MB};
use mc_worldgen::chunkgen::driver::PHASE_ORDERED_CACHE_MARGIN;
use mc_worldgen::chunkgen::{DecoBounds, DecoOrder};

// ---------------------------------------------------------------------------
// Grid constants (`tools/arena_bank/arena_bank.py`, meetups-core-spec §2).
// ---------------------------------------------------------------------------

const STEP_BLOCKS: i32 = 200;
const COLUMNS: i32 = 24;
/// Play area half-extent in blocks — the `arena_bank.py` geometry and the
/// default for `--pregen-radius`.
pub const DEFAULT_PREGEN_RADIUS_BLOCKS: i32 = 96;
/// Deployed `view-distance`.
const VIEW_MARGIN_CHUNKS: i32 = 7;
/// `manager` level name of the arena world (`arena_bank.LEVEL_NAME`).
const LEVEL_NAME: &str = "arena_world";
/// `ForceloadCommand.MAX_CHUNK_LIMIT`.
const FORCELOAD_TILE_LIMIT: i64 = 256;
const TOOL: &str = "crates/beichen-world/src/bin/beichen-pregen.rs";
/// Region header timestamp stamp for the exported bank. The timestamp table
/// is write-only in vanilla ( stamp it,
/// `getTimestamp` is wall-clock; no reader consults
/// it), so a fixed value is vanilla-tolerated and the `.mca` bytes become
/// reproducible across runs.
const DETERMINISTIC_TIMESTAMP: i32 = 0;
/// Block and sky propagation lose at least one level per horizontal step
/// A new chunk can change only its immediate neighbours; settling those
/// neighbours from scratch needs another chunk of context.
const LIGHT_SAVE_MARGIN: i32 = 1;

// ---------------------------------------------------------------------------
// Export arguments (`beichen-pregen` parses them; `export_bank` takes them).
// ---------------------------------------------------------------------------

pub struct Args {
    pub seed: i64,
    pub cells: usize,
    pub out: PathBuf,
    /// Directories passed with `--datapack` (repeatable). Each is either one
    /// pack (has `pack.mcmeta`) or a directory of packs (e.g. `run/datapacks`).
    pub datapack: Vec<PathBuf>,
    pub threads: usize,
    /// Play-area half-extent per cell (`--pregen-radius`).
    pub pregen_radius: i32,
}

// ---------------------------------------------------------------------------
// Cell geometry (`arena_bank.py`).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Rect {
    x0: i32,
    x1: i32,
    z0: i32,
    z1: i32,
}

impl Rect {
    fn count(&self) -> i64 {
        (self.x1 - self.x0 + 1) as i64 * (self.z1 - self.z0 + 1) as i64
    }

    fn contains(&self, p: ChunkPos) -> bool {
        p.x >= self.x0 && p.x <= self.x1 && p.z >= self.z0 && p.z <= self.z1
    }

    fn at(pos: ChunkPos) -> Self {
        Self { x0: pos.x, x1: pos.x, z0: pos.z, z1: pos.z }
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            x1: self.x1.max(other.x1),
            z0: self.z0.min(other.z0),
            z1: self.z1.max(other.z1),
        }
    }

    fn grow(self, margin: i32) -> Self {
        Self {
            x0: self.x0 - margin,
            x1: self.x1 + margin,
            z0: self.z0 - margin,
            z1: self.z1 + margin,
        }
    }

    fn positions(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        (self.z0..=self.z1).flat_map(move |z| (self.x0..=self.x1).map(move |x| ChunkPos::new(x, z)))
    }
}

struct Cell {
    index: usize,
    col: i32,
    row: i32,
    center: (i32, i32),
    play: Rect,
    /// The generation rectangle (`gen` in the manifest schema; `gen` is a
    /// reserved keyword in edition 2024).
    generation: Rect,
}

/// `arena_bank.py cell_col_row`.
fn cell_col_row(index: usize) -> (i32, i32) {
    let i = index as i32;
    (i % COLUMNS, i / COLUMNS)
}

/// `arena_bank.py chunk_range` — inclusive chunk range covering
/// `[center - half, center + half]` blocks (floor division, negative-safe).
fn chunk_range(center_block: i32, half_blocks: i32) -> (i32, i32) {
    (
        (center_block - half_blocks).div_euclid(16),
        (center_block + half_blocks).div_euclid(16),
    )
}

/// Generation half-extent in blocks: play radius + view margin.
fn gen_half_blocks(pregen_radius: i32) -> i32 {
    pregen_radius + VIEW_MARGIN_CHUNKS * 16
}

/// `arena_bank.py cell_chunks`.
fn build_cells(n: usize, pregen_radius: i32) -> Vec<Cell> {
    let gen_half = gen_half_blocks(pregen_radius);
    (0..n)
        .map(|index| {
            let (col, row) = cell_col_row(index);
            let center = (col * STEP_BLOCKS, row * STEP_BLOCKS);
            let (px0, px1) = chunk_range(center.0, pregen_radius);
            let (pz0, pz1) = chunk_range(center.1, pregen_radius);
            let (gx0, gx1) = chunk_range(center.0, gen_half);
            let (gz0, gz1) = chunk_range(center.1, gen_half);
            Cell {
                index,
                col,
                row,
                center,
                play: Rect { x0: px0, x1: px1, z0: pz0, z1: pz1 },
                generation: Rect { x0: gx0, x1: gx1, z0: gz0, z1: gz1 },
            }
        })
        .collect()
}

/// The order a vanilla `forceload add` of `rect` reaches `FEATURES`.
///
/// `forceload add` accepts at most 256 chunks and
/// walks each accepted rectangle `for x { for z }` (169-181`); `arena_bank.py tile_rect` splits a larger rectangle LIFO into
/// such pieces. Decorations write across chunk borders (radius 1), so the
/// piece order decides which neighbour write lands last. Mirrors
/// `xtask/src/worldgen_diff.rs::reference_rect_order`.
fn forceload_order(rect: Rect) -> Vec<ChunkPos> {
    let mut rects = vec![(rect.x0, rect.z0, rect.x1, rect.z1)];
    let mut pieces = Vec::new();
    while let Some((a0, b0, a1, b1)) = rects.pop() {
        let (w, h) = ((a1 - a0 + 1) as i64, (b1 - b0 + 1) as i64);
        if w * h <= FORCELOAD_TILE_LIMIT {
            pieces.push((a0, b0, a1, b1));
            continue;
        }
        if w >= h {
            let mid = a0 + (w / 2) as i32;
            rects.push((a0, b0, mid - 1, b1));
            rects.push((mid, b0, a1, b1));
        } else {
            let mid = b0 + (h / 2) as i32;
            rects.push((a0, b0, a1, mid - 1));
            rects.push((a0, mid, a1, b1));
        }
    }
    let mut order = Vec::new();
    for (a0, b0, a1, b1) in pieces {
        for x in a0..=a1 {
            for z in b0..=b1 {
                order.push(ChunkPos::new(x, z));
            }
        }
    }
    order
}

// ---------------------------------------------------------------------------
// Manifest (`arena_bank.py cmd_generate` schema).
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct Manifest {
    tool: &'static str,
    game_version: &'static str,
    protocol_version: i32,
    data_version: i32,
    pack_version_data: &'static str,
    level_name: &'static str,
    seed: i64,
    grid: GridJson,
    pregen_radius_blocks: i32,
    view_margin_chunks: i32,
    gen_half_blocks: i32,
    cells: Vec<CellJson>,
    cell_times: Vec<CellTime>,
    datapack: DatapackJson,
    timing_s: TimingJson,
    chunks: ChunksJson,
}

#[derive(Serialize)]
struct GridJson {
    step_blocks: i32,
    columns: i32,
}

#[derive(Serialize)]
struct CenterJson {
    x: i32,
    z: i32,
}

#[derive(Serialize)]
struct RectJson {
    x0: i32,
    x1: i32,
    z0: i32,
    z1: i32,
    count: i64,
}

#[derive(Serialize)]
struct CountJson {
    present: i64,
    full: i64,
    expected: i64,
}

#[derive(Serialize)]
struct VerifiedJson {
    play: CountJson,
    #[serde(rename = "gen")]
    generation: CountJson,
}

#[derive(Serialize)]
struct CellJson {
    index: usize,
    col: i32,
    row: i32,
    center: CenterJson,
    play: RectJson,
    #[serde(rename = "gen")]
    generation: RectJson,
    verified: VerifiedJson,
}

#[derive(Serialize)]
struct CellTime {
    index: usize,
    batches: i64,
    add_s: f64,
    wait_s: f64,
    full: i64,
}

#[derive(Serialize)]
struct DatapackJson {
    used: bool,
    /// Pack directory names, in application order (W11).
    packs: Vec<String>,
}

#[derive(Serialize)]
struct TimingJson {
    boot: f64,
    finalize: f64,
    copy: f64,
    total: f64,
}

#[derive(Serialize)]
struct ChunksJson {
    expected_distinct_gen: i64,
    full_verified_distinct: i64,
}

impl RectJson {
    fn of(r: Rect) -> Self {
        Self { x0: r.x0, x1: r.x1, z0: r.z0, z1: r.z1, count: r.count() }
    }
}

// ---------------------------------------------------------------------------
// Light world (mc-world `LightWorld` over the in-memory window).
// ---------------------------------------------------------------------------

struct ChunkWorld<'a> {
    chunks: &'a mut FxHashMap<ChunkPos, Chunk>,
}

impl LightWorld for ChunkWorld<'_> {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&pos)
    }

    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&pos)
    }
}

/// Settle a bounded light window and return the rectangle that can change on
/// disk. A row wrap can need chunks saved many cells ago, not just chunks
/// from the previous cell. Loading their final blocks is cheaper than
/// keeping the entire earlier row resident.
fn relight(
    resident: &mut FxHashMap<ChunkPos, Chunk>,
    store: &mut ChunkStore,
    requested: &FxHashSet<ChunkPos>,
    fresh: Rect,
) -> Result<Rect> {
    let save = fresh.grow(LIGHT_SAVE_MARGIN);
    let context = save.grow(LIGHT_SAVE_MARGIN);
    resident.retain(|p, _| context.contains(*p));
    for pos in context.positions() {
        if let std::collections::hash_map::Entry::Vacant(entry) = resident.entry(pos)
            && requested.contains(&pos)
            && let Some(chunk) = store.load(pos).with_context(|| format!("reload light context {pos:?}"))?
        {
            entry.insert(chunk);
        }
    }

    // Rebuild each layer: a previous solve may have used different boundary
    // conditions. Do this before initializing any chunk, because initialization
    // also creates layers in neighbouring chunks.
    for chunk in resident.values_mut().filter(|c| c.light_correct) {
        chunk.light.fill_with(Default::default);
    }
    let mut world = ChunkWorld { chunks: resident };
    let mut light = LevelLightEngine::new(true, true);
    // (z, x) order is deterministic, independent of the map's hash order.
    for pos in context.positions() {
        if world.chunks.contains_key(&pos) {
            light.initialize_chunk(&mut world, pos, false);
        }
    }
    while light.has_light_work() {
        light.run_updates(&mut world);
    }
    // `ThreadedLevelLightEngine.lightChunk`
    // marks `isLightOn` only after propagation settles.
    for chunk in world.chunks.values_mut() {
        chunk.light_correct = true;
    }
    Ok(save)
}

/// Reverse suffix extents. A future row can go back to the first column:
/// only positions outside the two-axis footprint of all remaining cells
/// can be evicted.
fn suffix_bounds(cells: &[Cell]) -> Vec<Rect> {
    let mut suffix = Vec::with_capacity(cells.len());
    let Some(last) = cells.last() else { return suffix };
    let mut bounds = last.generation;
    for cell in cells.iter().rev() {
        bounds = bounds.union(cell.generation);
        suffix.push(bounds);
    }
    suffix
}

// ---------------------------------------------------------------------------
// Run
// ---------------------------------------------------------------------------

fn log(msg: &str) {
    use std::sync::LazyLock;
    static LOG_START: LazyLock<Instant> = LazyLock::new(Instant::now);
    println!("[pregen +{:>7.1}s] {msg}", LOG_START.elapsed().as_secs_f64());
}

/// The export's generator spec: the overworld spec every live world is built with (`GenerateSpec::overworld`),
/// with the export's reproducible deco order. Two runs with the same seed decorate in the same phase order, so they
/// write byte-identical region files.
fn export_generate_spec(
    seed: i64,
    threads: usize,
    data: Option<Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    bounds: DecoBounds,
) -> GenerateSpec {
    GenerateSpec::overworld(
        seed,
        threads,
        data,
        None,
        DecoOrder::PhaseOrdered { bounds },
        DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
        None,
    )
}

/// The pack directories a `--datapack` argument resolves to: the directory
/// itself when it is a pack (`pack.mcmeta`), else its immediate
/// subdirectories that are packs (name-sorted — datapack priority order).
fn discover_packs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if dir.join("pack.mcmeta").is_file() {
            out.push(dir.clone());
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("pack.mcmeta").is_file())
            .collect();
        found.sort();
        out.extend(found);
    }
    out
}

/// Run one bank export for parsed `args`: writes the region files, `level.dat`, `arena_bank.json` and
/// `worldgen_ref.json` under `args.out`, then reads every rect chunk back and checks it is `minecraft:full`.
pub fn export_bank(args: Args) -> Result<()> {
    let cells = build_cells(args.cells, args.pregen_radius);
    export_cells(args, &cells)
}

fn export_cells(args: Args, cells: &[Cell]) -> Result<()> {
    // Discover the terrain packs (`--datapack <dir>`: one pack or a dir of
    // packs) and build the runtime worldgen overlay once.
    let packs = discover_packs(&args.datapack);
    let data = if packs.is_empty() {
        None
    } else {
        log(&format!(
            "datapacks: {}",
            packs
                .iter()
                .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        crate::chunkgen::load_datapacks(&packs)
            .map_err(|e| anyhow!("datapack load: {e}"))?
            .map(|rt| rt.data)
    };

    let t_all = Instant::now();
    // Output layout: `<out>/dimensions/minecraft/overworld/{region,entities}`
    // — the 26.1 dimension layout `World::open`/`ChunkIo` read. `arena_bank.py`
    // removes a previous export the same way.
    if args.out.exists() {
        log(&format!("removing previous output {}", args.out.display()));
        std::fs::remove_dir_all(&args.out)
            .with_context(|| format!("remove {}", args.out.display()))?;
    }
    let overworld = args.out.join("dimensions").join("minecraft").join("overworld");
    let region_dir = overworld.join("region");
    let entity_dir = overworld.join("entities");
    std::fs::create_dir_all(&region_dir)
        .with_context(|| format!("create {}", region_dir.display()))?;
    std::fs::create_dir_all(&entity_dir)
        .with_context(|| format!("create {}", entity_dir.display()))?;

    // The live generator pool: `crate::chunkgen::ChunkGenerator` spawns
    // one `mc_worldgen::chunkgen::GenDriver` per thread over one shared
    // `GenCache` — the server's exact generation path (`World::open` with
    // `source = "generate"`).
    // Every pass that can ever run is `requested ⊕ 1`
    // (`GenDriver::decorate_neighbourhood`), and `requested` is the union of
    // the cell generation rects (`forceload_order` below) — grown by one here
    // as `DecoOrder::PhaseOrdered` requires. Passes outside this box never
    // run and are pruned from the ordered-deco recursion.
    let mut remaining_bounds = suffix_bounds(cells);
    let bounds = remaining_bounds.pop().expect(">= 1 cell").grow(1);
    let bounds = DecoBounds { x0: bounds.x0, x1: bounds.x1, z0: bounds.z0, z1: bounds.z1 };
    let t_boot = Instant::now();
    let pool = ChunkGenerator::spawn_for_pregen(export_generate_spec(args.seed, args.threads, data.clone(), bounds));
    let boot_s = t_boot.elapsed().as_secs_f64();
    let encode_threads = pool.threads().max(1);
    log(&format!(
        "seed {} cells {} pregen-radius {} threads {} → {}",
        args.seed,
        args.cells,
        args.pregen_radius,
        args.threads,
        args.out.display()
    ));

    let mut store = ChunkStore::open(
        &overworld,
        mc_world::chunk::HeightRange::OVERWORLD,
    )
        .map_err(|e| anyhow!("open region store {}: {e}", overworld.display()))?;
    // Deterministic `.mca` bytes: fixed header timestamps (see
    // `DETERMINISTIC_TIMESTAMP`) and a fixed (z, x) write-out order.
    store.set_fixed_timestamp(Some(DETERMINISTIC_TIMESTAMP));
    let mut entity_files = RegionCache::new(&entity_dir);

    let mut requested: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut resident: FxHashMap<ChunkPos, Chunk> = FxHashMap::default();
    // Structure entities delivered by the pool, waiting for their save pass.
    let mut pending_entities: FxHashMap<ChunkPos, Vec<mc_nbt::Compound>> = FxHashMap::default();
    let mut cell_times: Vec<CellTime> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut generated_total = 0usize;
    let mut finalize_s = 0f64;

    // Pre-compute each cell's distinct fresh chunks, their `±2` terrain (`Carvers`) support
    // sets, and their `±1` decoration centres partitioned into the 16 non-conflicting
    // `PhaseOrdered` waves (`DECO_PHASE_MODULUS = 4`).
    //
    // Why stage-wave instead of `request_pregen`:
    //   1. `PregenDispatch`'s `PREGEN_GUARD_CHUNKS = 9` caps active workers at 6–9 inside a
    //      `13×27` or `27×27` cell, starving threads 7..16.
    //   2. Launching mixed-phase chunks lets `PhaseOrdered` recursion collide across workers
    //      inside `wait_decoration()`.
    // Running `Carvers` across all workers in strided order, then `deco_phase = 0..16` waves
    // (each wave's centres are strictly > `DECO_CONFLICT_RADIUS` apart), then parallel chunk
    // conversion saturates 16+ threads while keeping `.mca` bytes 100% bit-identical.
    let mut seen_req: FxHashSet<ChunkPos> = FxHashSet::default();
    let cell_fresh: Vec<Vec<ChunkPos>> = cells
        .iter()
        .map(|cell| {
            forceload_order(cell.generation)
                .into_iter()
                .filter(|p| seen_req.insert(*p))
                .collect()
        })
        .collect();

    const NUM_DECO_PHASES: usize =
        (mc_worldgen::chunkgen::DECO_PHASE_MODULUS * mc_worldgen::chunkgen::DECO_PHASE_MODULUS) as usize;
    let mut seen_carvers: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut seen_deco: FxHashSet<ChunkPos> = FxHashSet::default();
    let cell_carvers: Vec<Vec<ChunkPos>> = cell_fresh
        .iter()
        .map(|fresh| {
            let mut list: Vec<ChunkPos> = Vec::new();
            for p in fresh {
                for dz in -2..=2 {
                    for dx in -2..=2 {
                        let q = ChunkPos::new(p.x + dx, p.z + dz);
                        if seen_carvers.insert(q) {
                            list.push(q);
                        }
                    }
                }
            }
            // Stride by mod-4 phase so concurrent workers land on disjoint structure/biome neighbourhoods.
            list.sort_unstable_by_key(|p| {
                (mc_worldgen::chunkgen::deco_phase(*p), p.z, p.x)
            });
            list
        })
        .collect();
    let cell_deco_waves: Vec<[Vec<ChunkPos>; NUM_DECO_PHASES]> = cell_fresh
        .iter()
        .map(|fresh| {
            let mut waves: [Vec<ChunkPos>; NUM_DECO_PHASES] = std::array::from_fn(|_| Vec::new());
            for p in fresh {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        let c = ChunkPos::new(p.x + dx, p.z + dz);
                        if seen_deco.insert(c) {
                            waves[mc_worldgen::chunkgen::deco_phase(c) as usize].push(c);
                        }
                    }
                }
            }
            // Within each phase, order stride-8 parity buckets first so concurrent 5×5 footprints are disjoint.
            for wave in &mut waves {
                wave.sort_unstable_by_key(|c| {
                    let px = c.x.div_euclid(mc_worldgen::chunkgen::DECO_PHASE_MODULUS) & 1;
                    let pz = c.z.div_euclid(mc_worldgen::chunkgen::DECO_PHASE_MODULUS) & 1;
                    ((px << 1) | pz, c.z, c.x)
                });
            }
            waves
        })
        .collect();

    // Kick off cell 0's parallel terrain (`Carvers`) wave immediately.
    let mut next_carvers_latch = cell_carvers
        .first()
        .map(|list| pool.dispatch_carvers(list));

    for (ci, cell) in cells.iter().enumerate() {
        let fresh = &cell_fresh[ci];
        for p in fresh {
            requested.insert(*p);
        }
        let t_gen = Instant::now();
        // 1. Wait for this cell's parallel `Carvers` wave (already started ahead of relight/save).
        if let Some(latch) = next_carvers_latch.take() {
            latch.wait();
        }
        // 2. Run this cell's 16 non-conflicting `PhaseOrdered` decoration waves in ascending phase order.
        for wave in &cell_deco_waves[ci] {
            if !wave.is_empty() {
                pool.dispatch_decorate(wave).wait();
            }
        }
        // 3. Deliver every chunk in `fresh` in parallel (terrain + 3×3 decoration are already done).
        for p in fresh {
            pool.request(*p);
        }
        let mut remaining = fresh.len();
        let mut delivered_here = 0usize;
        let mut changed: Option<Rect> = None;
        let mut last_progress = Instant::now();
        while remaining > 0 {
            let batch = {
                let ready = pool.drain();
                if !ready.is_empty() {
                    ready
                } else {
                    pool.drain_blocking(Duration::from_millis(50))
                }
            };
            for resp in batch {
                remaining -= 1;
                match resp {
                    GenResp::Generated { chunk, entities, .. } => {
                        let pos = chunk.pos;
                        if !entities.is_empty() {
                            pending_entities.insert(pos, entities);
                        }
                        resident.insert(pos, chunk);
                        let here = Rect::at(pos);
                        changed = Some(changed.map_or(here, |rect| rect.union(here)));
                        delivered_here += 1;
                    }
                    GenResp::Failed { pos, error } => {
                        failures.push(format!("chunk {pos:?}: {error}"));
                    }
                }
            }
            if remaining > 0 && last_progress.elapsed() > Duration::from_secs(5) {
                log(&format!(
                    "cell {}: {}/{} chunks",
                    cell.index,
                    fresh.len() - remaining,
                    fresh.len()
                ));
                last_progress = Instant::now();
            }
        }
        let wait_s = t_gen.elapsed().as_secs_f64();
        generated_total += delivered_here;

        // Every request for `cell` has answered. Evict proto data outside remaining
        // cells' reach, then immediately overlap the next cell's parallel terrain wave with
        // this cell's relight + save!
        if let Some(bounds) = remaining_bounds.pop() {
            let keep = bounds.grow(PHASE_ORDERED_CACHE_MARGIN);
            pool.cache.evict_outside(|pos| keep.contains(pos));
        }
        if let Some(next_carvers) = cell_carvers.get(ci + 1) {
            next_carvers_latch = Some(pool.dispatch_carvers(next_carvers));
        }

        // Light the fresh coverage plus its neighbours before persisting it.
        let t_light = Instant::now();
        let save = changed.map(|rect| relight(&mut resident, &mut store, &requested, rect)).transpose()?;
        let light_s = t_light.elapsed().as_secs_f64();

        // Persist only the fresh coverage and the band that its light can change.
        // Encode + zlib-compress chunks in parallel, then write region sectors in
        // exact deterministic `(z, x)` order so `.mca` bytes stay bit-identical.
        let t_save = Instant::now();
        let save_positions: Vec<ChunkPos> = save.iter().flat_map(Rect::positions).collect();
        let to_encode: Vec<(usize, &Chunk)> = save_positions
            .iter()
            .enumerate()
            .filter_map(|(i, pos)| resident.get(pos).map(|c| (i, c)))
            .collect();
        let mut encoded: Vec<Option<Vec<u8>>> = vec![None; save_positions.len()];
        if encode_threads <= 1 || to_encode.len() < 16 {
            for &(idx, chunk) in &to_encode {
                let bytes = ChunkStore::encode_chunk_compressed(chunk)
                    .with_context(|| format!("encode chunk {:?}", chunk.pos))?;
                encoded[idx] = Some(bytes);
            }
        } else {
            let next_job = std::sync::atomic::AtomicUsize::new(0);
            let n_workers = encode_threads.min(to_encode.len());
            let mut results: Vec<Result<Vec<(usize, Vec<u8>)>>> = Vec::with_capacity(n_workers);
            std::thread::scope(|s| {
                let handles: Vec<_> = (0..n_workers)
                    .map(|_| {
                        s.spawn(|| -> Result<Vec<(usize, Vec<u8>)>> {
                            let mut local = Vec::new();
                            loop {
                                let k = next_job.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                if k >= to_encode.len() {
                                    break;
                                }
                                let (idx, chunk) = to_encode[k];
                                let bytes = ChunkStore::encode_chunk_compressed(chunk)
                                    .with_context(|| format!("encode chunk {:?}", chunk.pos))?;
                                local.push((idx, bytes));
                            }
                            Ok(local)
                        })
                    })
                    .collect();
                for h in handles {
                    results.push(h.join().expect("encode worker panicked"));
                }
            });
            for res in results {
                for (idx, bytes) in res? {
                    encoded[idx] = Some(bytes);
                }
            }
        }
        for (i, pos) in save_positions.iter().enumerate() {
            if let Some(bytes) = encoded[i].as_deref() {
                store
                    .save_compressed(*pos, bytes)
                    .with_context(|| format!("save chunk {pos:?}"))?;
                if let Some(chunk) = resident.get_mut(pos) {
                    chunk.set_dirty(false);
                }
            }
            if let Some(entities) = pending_entities.remove(pos) {
                let tag = crate::entityio::chunk_entities_nbt(*pos, entities);
                let mut buf = Vec::with_capacity(1024);
                mc_nbt::write_named("", &tag, &mut buf)
                    .map_err(|e| anyhow!("entity NBT {pos:?}: {e}"))?;
                crate::entityio::save_entity_chunk(
                    &mut entity_files,
                    *pos,
                    Some(&buf),
                    Some(DETERMINISTIC_TIMESTAMP),
                )
                .map_err(|e| anyhow!("save entity chunk {pos:?}: {e}"))?;
            }
        }
        if save.is_some() {
            store.flush().map_err(|e| anyhow!("flush regions: {e}"))?;
        }
        let save_s = t_save.elapsed().as_secs_f64();
        finalize_s += light_s + save_s;

        log(&format!(
            "cell {}: {} gen chunks in {:.1}s ({:.1} chunks/s), light {:.1}s, save {:.1}s",
            cell.index,
            delivered_here,
            wait_s,
            if wait_s > 0.0 { delivered_here as f64 / wait_s } else { 0.0 },
            light_s,
            save_s
        ));
        cell_times.push(CellTime {
            index: cell.index,
            batches: if fresh.is_empty() { 0 } else { 1 },
            add_s: 0.0,
            wait_s: (wait_s * 10.0).round() / 10.0,
            full: delivered_here as i64,
        });
    }

    // Generator stats before the pool is dropped.
    let stats = &pool.cache.stats;
    let entries = pool.cache.entry_count();
    let status_ns: Vec<(usize, u64)> = stats
        .status_ns
        .iter()
        .enumerate()
        .map(|(i, v)| (i, v.load(std::sync::atomic::Ordering::Relaxed)))
        .collect();
    let decoration_passes = stats.decoration_passes.load(std::sync::atomic::Ordering::Relaxed);
    let outside_footprint = stats.outer_reads_outside_footprint.load(std::sync::atomic::Ordering::Relaxed);
    let footprint_wait_ns = stats.footprint_wait_ns.load(std::sync::atomic::Ordering::Relaxed);
    let bodies = stats.status_bodies.load(std::sync::atomic::Ordering::Relaxed);
    // Join the generator pool and close the write handles before the
    // read-back verification opens the same region files.
    drop(pool);
    drop(entity_files);
    drop(store);

    // Persist the seed + spawn so the bank is self-describing (the live
    // `read_level_dat` reads both `WorldGenSettings.seed` and `RandomSeed`).
    write_level_dat(&args.out, args.seed)
        .with_context(|| format!("write {}/level.dat", args.out.display()))?;

    // Final verification straight from the exported world, like
    // `arena_bank.py cmd_generate`'s `scan_cells` — every rect chunk is read
    // back from the region files and its `Status` checked.
    let t_verify = Instant::now();
    let (cells_json, expected_distinct, full_distinct) = verify_bank(&overworld, cells, encode_threads)?;
    finalize_s += t_verify.elapsed().as_secs_f64();

    let manifest = Manifest {
        tool: TOOL,
        game_version: mc_data::GAME_VERSION,
        protocol_version: mc_data::PROTOCOL_VERSION,
        data_version: mc_data::DATA_VERSION,
        pack_version_data: mc_data::PACK_VERSION_DATA,
        level_name: LEVEL_NAME,
        seed: args.seed,
        grid: GridJson { step_blocks: STEP_BLOCKS, columns: COLUMNS },
        pregen_radius_blocks: args.pregen_radius,
        view_margin_chunks: VIEW_MARGIN_CHUNKS,
        gen_half_blocks: gen_half_blocks(args.pregen_radius),
        cells: cells_json,
        cell_times,
        datapack: DatapackJson {
            used: !packs.is_empty(),
            packs: packs
                .iter()
                .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                .collect(),
        },
        timing_s: TimingJson {
            boot: boot_s,
            finalize: finalize_s,
            copy: 0.0,
            total: (t_all.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        },
        chunks: ChunksJson {
            expected_distinct_gen: expected_distinct,
            full_verified_distinct: full_distinct,
        },
    };
    let manifest_path = args.out.join("arena_bank.json");
    write_atomic(&manifest_path, (serde_json::to_string_pretty(&manifest)? + "\n").as_bytes())?;

    // The cell rects, so `worldgen-diff --build-mask`/`--ref` pick them up
    // (`xtask/src/worldgen_diff.rs::reference_manifest_rects`).
    let ref_manifest = serde_json::json!({
        "stage": "full",
        "seed": args.seed,
        "settings": "minecraft:overworld",
        "rects": cells.iter().map(|c| [c.generation.x0, c.generation.z0, c.generation.x1, c.generation.z1]).collect::<Vec<_>>(),
        "note": "generated by crates/beichen-world/src/bin/beichen-pregen.rs (W10); \
                 rect chunks at minecraft:full, no structure_starts ring",
    });
    let ref_path = args.out.join("worldgen_ref.json");
    write_atomic(&ref_path, (serde_json::to_string_pretty(&ref_manifest)? + "\n").as_bytes())?;

    let total_s = t_all.elapsed().as_secs_f64();
    log(&format!(
        "{} cells, {} distinct gen chunks ({} generated) in {:.1}s = {:.1} chunks/s",
        cells.len(),
        expected_distinct,
        generated_total,
        total_s,
        if total_s > 0.0 { generated_total as f64 / total_s } else { 0.0 }
    ));
    log(&format!(
        "generator: {entries} cache entries, {bodies} status bodies, {decoration_passes} decoration passes, {outside_footprint} reads outside the footprint, footprint wait {:.1} s",
        footprint_wait_ns as f64 / 1e9
    ));
    let mut statuses: Vec<(usize, u64)> = status_ns;
    statuses.sort_by_key(|(_, ns)| std::cmp::Reverse(*ns));
    for (i, ns) in statuses.iter().take(6) {
        if *ns == 0 {
            continue;
        }
        log(&format!(
            "  status {:>16}: {:>8.1}s",
            mc_worldgen::chunkgen::ChunkStatus::ALL[*i].name(),
            *ns as f64 / 1e9
        ));
    }
    log(&format!(
        "verified: {}/{} distinct gen chunks at minecraft:full; wrote {}",
        full_distinct,
        expected_distinct,
        manifest_path.display()
    ));

    if !failures.is_empty() {
        for f in failures.iter().take(10) {
            eprintln!("beichen-pregen: generation failed: {f}");
        }
        bail!("{} chunk generation(s) failed", failures.len());
    }
    if full_distinct != expected_distinct {
        bail!(
            "bank incomplete: {full_distinct}/{expected_distinct} distinct gen chunks are minecraft:full"
        );
    }
    Ok(())
}

/// Replace `path` with `bytes` durably: write `<path>.tmp`, `sync_data` it, rename it over `path`, then `sync_all`
/// the directory so a power loss cannot keep the rename and lose the data (the fs-writer's `write_atomic_now`
/// discipline, run inline — this bin has no tick thread and every write is a one-shot at exit).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_data()?;
        std::fs::rename(&tmp, path)
    };
    write().with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        let dir = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        std::fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .with_context(|| format!("sync {}", dir.display()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// level.dat
// ---------------------------------------------------------------------------

/// Write a minimal `level.dat` carrying the seed (`WorldGenSettings.seed` +
/// `RandomSeed`) and an explicit spawn at (0, 80, 0), marked `initialized`
/// so the server never runs `setInitialSpawn` on the bank (the meetups mode
/// sets its own spawn at runtime).
fn write_level_dat(out: &Path, seed: i64) -> Result<()> {
    let mut wgs = mc_nbt::Compound::default();
    wgs.put_long("seed", seed);
    wgs.put_byte("generate_features", 1);

    let mut data = mc_nbt::Compound::default();
    data.put_int("DataVersion", mc_data::DATA_VERSION);
    data.put_int("version", 19133);
    data.insert("WorldGenSettings", mc_nbt::Tag::Compound(wgs));
    data.put_long("RandomSeed", seed);
    data.put_long("Time", 6000);
    data.put_long("DayTime", 6000);
    data.put_byte("initialized", 1);
    // `PrimaryLevelData` `spawn` (`RespawnData.CODEC`): overworld, (0, 80, 0), facing 0/0.
    let mut spawn = mc_nbt::Compound::default();
    spawn.put_str("dimension", "minecraft:overworld");
    spawn.insert("pos", mc_nbt::Tag::IntArray(vec![0, 80, 0]));
    spawn.put_float("yaw", 0.0);
    spawn.put_float("pitch", 0.0);
    data.insert("spawn", mc_nbt::Tag::Compound(spawn));

    let mut root = mc_nbt::Compound::default();
    root.insert("Data", mc_nbt::Tag::Compound(data));
    let bytes = mc_nbt::write_gzip_named("", &root).map_err(|e| anyhow!("level.dat NBT: {e}"))?;
    write_atomic(&out.join("level.dat"), &bytes)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Read-back verification (`arena_bank.py scan_cells` / `chunk_status`).
// ---------------------------------------------------------------------------

/// Read every `play`/`gen` rect chunk back from the written region files:
/// `present` = a region entry exists, `full` = its `Status` is
/// `minecraft:full`. Returns the manifest cells (with `verified` filled) plus
/// the distinct rect counts.
fn verify_bank(overworld: &Path, cells: &[Cell], threads: usize) -> Result<(Vec<CellJson>, i64, i64)> {
    let region_dir = overworld.join("region");
    // Deduplicate chunk reads across overlapping play/generation rects and cells,
    // then verify each distinct chunk (full zlib inflate + NBT decode) in parallel
    // grouped by region file.
    let mut distinct: FxHashSet<ChunkPos> = FxHashSet::default();
    for cell in cells {
        for pos in cell.play.positions() {
            distinct.insert(pos);
        }
        for pos in cell.generation.positions() {
            distinct.insert(pos);
        }
    }
    let mut by_region: FxHashMap<(i32, i32), Vec<ChunkPos>> = FxHashMap::default();
    for pos in distinct {
        by_region.entry((pos.x >> 5, pos.z >> 5)).or_default().push(pos);
    }
    let batches: Vec<Vec<ChunkPos>> = by_region.into_values().collect();
    let n_workers = threads.max(1).min(batches.len().max(1));
    let mut status_map: FxHashMap<ChunkPos, Option<String>> = FxHashMap::default();
    if n_workers <= 1 {
        let mut files = RegionCache::new(&region_dir);
        let mut scratch = ReadScratch::new();
        for batch in &batches {
            for &pos in batch {
                let status = read_status(&mut files, pos, &mut scratch)
                    .with_context(|| format!("read {pos:?}"))?;
                status_map.insert(pos, status);
            }
        }
    } else {
        let next_batch = std::sync::atomic::AtomicUsize::new(0);
        let mut worker_results: Vec<Result<Vec<(ChunkPos, Option<String>)>>> =
            Vec::with_capacity(n_workers);
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..n_workers)
                .map(|_| {
                    let region_dir = &region_dir;
                    let batches = &batches;
                    let next_batch = &next_batch;
                    s.spawn(move || -> Result<Vec<(ChunkPos, Option<String>)>> {
                        let mut files = RegionCache::new(region_dir);
                        let mut scratch = ReadScratch::new();
                        let mut local = Vec::new();
                        loop {
                            let idx = next_batch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if idx >= batches.len() {
                                break;
                            }
                            for &pos in &batches[idx] {
                                let status = read_status(&mut files, pos, &mut scratch)
                                    .with_context(|| format!("read {pos:?}"))?;
                                local.push((pos, status));
                            }
                        }
                        Ok(local)
                    })
                })
                .collect();
            for h in handles {
                worker_results.push(h.join().expect("verify worker panicked"));
            }
        });
        for res in worker_results {
            for (pos, status) in res? {
                status_map.insert(pos, status);
            }
        }
    }

    let mut out = Vec::with_capacity(cells.len());
    let mut expected: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut full_distinct: FxHashSet<ChunkPos> = FxHashSet::default();
    for cell in cells {
        let count = |rect: &Rect| -> CountJson {
            let mut present = 0i64;
            let mut full = 0i64;
            for pos in rect.positions() {
                if let Some(Some(status)) = status_map.get(&pos) {
                    present += 1;
                    if status == "minecraft:full" {
                        full += 1;
                    }
                }
            }
            CountJson { present, full, expected: rect.count() }
        };
        let play = count(&cell.play);
        let gen_counts = count(&cell.generation);
        for pos in cell.generation.positions() {
            expected.insert(pos);
            if status_map.get(&pos).and_then(|s| s.as_deref()) == Some("minecraft:full") {
                full_distinct.insert(pos);
            }
        }
        out.push(CellJson {
            index: cell.index,
            col: cell.col,
            row: cell.row,
            center: CenterJson { x: cell.center.0, z: cell.center.1 },
            play: RectJson::of(cell.play),
            generation: RectJson::of(cell.generation),
            verified: VerifiedJson { play, generation: gen_counts },
        });
    }
    Ok((out, expected.len() as i64, full_distinct.len() as i64))
}

/// One chunk's stored `Status`, `None` when the region entry is absent.
fn read_status(
    files: &mut RegionCache,
    pos: ChunkPos,
    scratch: &mut ReadScratch,
) -> Result<Option<String>> {
    let key = (pos.x >> 5, pos.z >> 5);
    let Some(rf) = files.get_or_open(key, false).map_err(|e| anyhow!("open {key:?}: {e}"))? else {
        return Ok(None);
    };
    let Some(bytes) = rf.read_chunk(pos, scratch).map_err(|e| anyhow!("read {pos:?}: {e}"))? else {
        return Ok(None);
    };
    let (_name, tag) = mc_nbt::read_named(bytes).map_err(|e| anyhow!("nbt {pos:?}: {e}"))?;
    Ok(tag.get_str("Status").map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::{block::state_from_name_and_props, math::BlockPos};
    use mc_world::chunk::HeightRange;
    use mc_worldgen::chunkgen::GenCache;

    struct TempBank(PathBuf);

    impl TempBank {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pregen-{name}-{}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempBank {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn row_wrap_reloads_light_sources_and_does_not_resave_the_far_cell() {
        let cells = build_cells(25, DEFAULT_PREGEN_RADIUS_BLOCKS);
        let north = ChunkPos::new(0, cells[0].generation.z1);
        let south = ChunkPos::new(north.x, north.z + 1);
        let east = ChunkPos::new(cells[23].generation.x1, north.z);
        assert_eq!((north.z, south.z), (13, 14));
        assert!(cells[24].play.contains(north) && cells[24].play.contains(south));
        assert!(!cells[23].generation.contains(north));

        let tmp = TempBank::new("row-wrap");
        let mut store = ChunkStore::open(&tmp.0, HeightRange::OVERWORLD).unwrap();
        std::fs::create_dir(store.region_dir()).unwrap();
        let mut source = Chunk::new(north, HeightRange::OVERWORLD);
        source.set_block(
            BlockPos { x: 8, y: 64, z: south.z * 16 - 1 },
            state_from_name_and_props("minecraft:glowstone", &[]).unwrap(),
        );
        source.light_correct = true;
        store.save(&mut source).unwrap();
        let mut resident = FxHashMap::from_iter([
            (east, Chunk::new(east, HeightRange::OVERWORLD)),
            (south, Chunk::new(south, HeightRange::OVERWORLD)),
        ]);
        let requested = [north, south, east].into_iter().collect();
        let save = relight(&mut resident, &mut store, &requested, Rect::at(south)).unwrap();
        assert!(save.contains(north) && save.contains(south));
        assert!(!save.contains(east));
        let lit = &resident[&south];
        let index = (4 - lit.range.min_light_section()) as usize;
        assert_eq!(lit.light[index].block.get(8, 0, 0), 14);
    }

    #[test]
    fn cache_eviction_keeps_the_row_wrap_and_the_generation_halo() {
        let cells = build_cells(25, DEFAULT_PREGEN_RADIUS_BLOCKS);
        let mut suffix = suffix_bounds(&cells);
        let cache = GenCache::new(0, false);
        let wrap = ChunkPos::new(0, 13);
        let halo = ChunkPos::new(cells[24].generation.x0 - 8, cells[24].generation.z0 - 8);
        let mut stale = halo;
        stale.z = cells[24].generation.z0 - PHASE_ORDERED_CACHE_MARGIN - 1;
        let wrap_entry = cache.entry(wrap);
        for pos in [wrap, halo, stale] {
            cache.entry(pos);
            assert!(cache.claim_decoration(pos));
            cache.finish_decoration(pos);
        }
        let _ = suffix.pop();
        for window in suffix.into_iter().rev() {
            let keep = window.grow(PHASE_ORDERED_CACHE_MARGIN);
            cache.evict_outside(|pos| keep.contains(pos));
            assert!(Arc::ptr_eq(&wrap_entry, &cache.entry(wrap)));
            assert!(!cache.claim_decoration(wrap));
            assert!(!cache.claim_decoration(halo));
        }
        assert_eq!(cache.entry_count(), 2);
        assert!(cache.claim_decoration(stale));
    }

    #[test]
    fn two_row_export_blocks_and_light_match_single_pass() {
        // Compact real worldgen fixture: a 2×2 arena layout wrapping at z=13/14.
        // The left edge of row one is no longer resident after the top-right cell.
        let tmp = TempBank::new("two-rows");
        let make_cell = |index, col, row| {
            let rect = Rect { x0: col * 4, x1: col * 4 + 4, z0: row * 4 + 9, z1: row * 4 + 13 };
            Cell { index, col, row, center: (rect.x0 * 16, rect.z0 * 16), play: rect, generation: rect }
        };
        let cells = [make_cell(0, 0, 0), make_cell(1, 1, 0), make_cell(2, 0, 1), make_cell(3, 1, 1)];
        let area = cells[0].generation.union(cells[3].generation);
        let reference = [Cell { play: area, generation: area, ..make_cell(0, 0, 0) }];
        let run = |name, cells: &[Cell]| {
            let out = tmp.0.join(name);
            export_cells(
                Args { seed: 20_260_930, cells: cells.len(), out, datapack: vec![], threads: 1, pregen_radius: 96 },
                cells,
            )
            .unwrap();
            RegionCache::new(&tmp.0.join(name).join("dimensions/minecraft/overworld/region"))
        };
        let mut tiled = run("cells", &cells);
        let mut single = run("single", &reference);
        let mut scratch = ReadScratch::new();
        let mut read = |files: &mut RegionCache, pos: ChunkPos| {
            let file = files.get_or_open((pos.x >> 5, pos.z >> 5), false).unwrap().unwrap();
            let bytes = file.read_chunk(pos, &mut scratch).unwrap().unwrap();
            mc_nbt::read_named(bytes).unwrap().1
        };
        for pos in area.positions() {
            let actual = read(&mut tiled, pos);
            let expected = read(&mut single, pos);
            // Includes the block-state palettes and exact packed SkyLight and BlockLight bytes.
            assert!(actual.get("sections") == expected.get("sections"), "sections differ at {pos:?}");
            assert_eq!(actual.get("isLightOn"), expected.get("isLightOn"), "{pos:?}");
        }
    }

    /// The export and the live server build their overworld generator through `GenerateSpec::overworld`
    /// (`export_generate_spec` here, `server.rs`'s world spec there). They may differ only in deco order:
    /// the export's reproducible `PhaseOrdered`, the live `ClaimOrWait`.
    #[test]
    fn export_and_live_overworld_specs_differ_only_in_deco_order() {
        let bounds = DecoBounds { x0: -40, x1: 40, z0: -40, z1: 40 };
        let cache = DEFAULT_CACHE_BUDGET_MB * 1024 * 1024;
        let export = export_generate_spec(332_303_982, 2, None, bounds);
        let live = GenerateSpec::overworld(332_303_982, 2, None, None, DecoOrder::ClaimOrWait, cache, None);
        assert_eq!(export.seed, live.seed);
        assert_eq!(export.threads, live.threads);
        assert_eq!(export.preset, "overworld");
        assert_eq!(export.preset, live.preset);
        assert_eq!(export.level_min_y, -64);
        assert_eq!(export.level_min_y, live.level_min_y);
        assert_eq!(export.level_height, 384);
        assert_eq!(export.level_height, live.level_height);
        assert_eq!(export.cache_budget_bytes, live.cache_budget_bytes);
        assert_eq!(export.spill_dir, live.spill_dir);
        assert!(export.old_chunks.is_none() && live.old_chunks.is_none());
        assert!(matches!(export.deco_order, DecoOrder::PhaseOrdered { .. }));
        assert!(matches!(live.deco_order, DecoOrder::ClaimOrWait));
    }
}
