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
use mc_data::block::{state_from_name_and_props, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::item::ItemStack;
use mc_protocol::Identifier;
use mc_world::chunk::HeightRange;
use mc_world::{Chunk, ChunkStore, ReadScratch, RegionCache};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;

use std::sync::Arc;

use crate::access::{LevelAccess, PlayerProbe};
use crate::blocks::{BehaviorGates, BlockBehaviors};
use crate::chunkgen::{
    collect_tile_waves, relight_chunk_window, ChunkGenerator, GenResp, GenerateSpec,
    DEFAULT_CACHE_BUDGET_MB,
};
use crate::game_event::SourceFlags;
use crate::spawn::EntitySpawnRequest;
use crate::state::World;
use crate::ticks::WorldTicks;
use crate::update::{flags, EntityId};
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
/// Region dimension in chunks (`r.<x>.<z>.mca` covers 32×32 chunks).
const REGION_CHUNKS: i32 = 32;
/// Cells whose width and height are both at most this stay on the single-tile
/// fast path (e.g. Meetups `27×27` cells and `r=16` probes). Larger cells are
/// partitioned into region-aligned `STREAM_TILE_DIM×STREAM_TILE_DIM` sub-tiles
/// so RAM stays well below 500 MiB regardless of world size.
const STREAM_THRESHOLD_MAX_DIM: i32 = REGION_CHUNKS;
/// Sub-tile dimension in chunks for large cells (`16` divides `REGION_CHUNKS = 32`,
/// so every tile maps 1:1 to a single `.mca` file while bounding the active
/// `Carvers`/`resident`/`encoded` working set to `<= 20×20 = 400` chunks).
const STREAM_TILE_DIM: i32 = 16;
/// Per-axis proto-entry retention halo for tile-streamed single-rect exports:
/// `Carvers` (`±2`) requires `Biomes` (`±1`) which requires `StructureStarts`
/// (`±8`), giving max reach `2 + 1 + 8 = 11` chunks; `Decorate` (`±1`) reads
/// `CacheReads`/`StructureStarts` at `±8` (`9` chunks) and `note_delivered`
/// touches `±8`. `+1` margin = `12`. Completed decoration claims stay cached
/// over the wider `PHASE_ORDERED_CACHE_MARGIN` so predecessor recursion stops
/// immediately at already-decorated neighbours without touching evicted entries.
const STREAM_ENTRY_CACHE_MARGIN: i32 = 12;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x0: i32,
    x1: i32,
    z0: i32,
    z1: i32,
}

impl Rect {
    fn width(&self) -> i32 {
        self.x1 - self.x0 + 1
    }

    fn height(&self) -> i32 {
        self.z1 - self.z0 + 1
    }

    fn count(&self) -> i64 {
        self.width() as i64 * self.height() as i64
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
// Headless deterministic post-processing host (`post_process_generation`)
// ---------------------------------------------------------------------------

/// Deterministic headless [`LevelAccess`] host for pregeneration post-processing.
///
/// Reuses one prebuilt [`BlockBehaviors`] table across tiles and temporarily moves
/// `resident` chunks into an inert [`World::tombstone`] (zero I/O threads, zero disk
/// touches) to replay [`crate::postprocess::post_process_generation`] over chunks
/// whose full 3×3 neighborhood is resident, then moves them straight back with any
/// newly scheduled block/fluid ticks appended to their saved tick lists.
struct PregenLevel<'a> {
    world: World,
    behaviors: &'a BlockBehaviors,
    ticks: WorldTicks,
    dimension: Identifier,
    dimension_name: &'static str,
    range: HeightRange,
    neighbor_queue: crate::neighbor::NeighborQueue,
    /// Chunks whose block state changed during replay.
    changed_blocks: FxHashSet<ChunkPos>,
}

impl<'a> PregenLevel<'a> {
    fn new(behaviors: &'a BlockBehaviors, seed: i64, range: HeightRange) -> Self {
        Self {
            world: World::tombstone(PathBuf::new(), range, true),
            behaviors,
            ticks: WorldTicks::seeded(seed as u64, 0),
            dimension: Identifier::vanilla("overworld"),
            dimension_name: "minecraft:overworld",
            range,
            neighbor_queue: Default::default(),
            changed_blocks: FxHashSet::default(),
        }
    }

    /// Reset transient per-tile state while reusing the inert [`World::tombstone`]
    /// and its allocated chunk/hash capacities across tiles.
    fn reset_for_tile(&mut self, seed: i64) {
        debug_assert!(self.world.chunks.is_empty());
        self.ticks = WorldTicks::seeded(seed as u64, 0);
        self.neighbor_queue = Default::default();
        self.changed_blocks.clear();
    }

    /// Deterministically seed the level RNG from `(world_seed, pos)` before
    /// replaying `pos` so RNG draws do not depend on tile/cell walk order.
    fn reseed_chunk_rng(&mut self, world_seed: i64, pos: ChunkPos) {
        let chunk_seed = (world_seed as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ ((pos.x as u32 as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9))
            ^ ((pos.z as u32 as u64).wrapping_mul(0x94D0_49BB_1331_11EB));
        let (game_time, _, sub_tick, _, _) = self.ticks.snapshot_scalars();
        self.ticks.random = mc_random::LegacyRandomSource::new(chunk_seed as i64);
        self.ticks.restore_scalars(game_time, chunk_seed as i32, sub_tick, chunk_seed, 0);
    }
}

impl LevelAccess for PregenLevel<'_> {
    fn neighbor_queue(&mut self) -> &mut crate::neighbor::NeighborQueue {
        &mut self.neighbor_queue
    }

    fn world(&self) -> &World {
        &self.world
    }

    fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    fn behaviors(&self) -> &BlockBehaviors {
        self.behaviors
    }

    fn world_ticks(&self) -> &WorldTicks {
        &self.ticks
    }

    fn world_ticks_mut(&mut self) -> &mut WorldTicks {
        &mut self.ticks
    }

    fn get_block(&self, pos: BlockPos) -> BlockState {
        self.world.block_state(pos)
    }

    fn hot_chunk(&self, cp: ChunkPos) -> Option<&Chunk> {
        self.world.chunk(cp).map(|lc| &lc.chunk)
    }

    fn dimension(&self) -> &Identifier {
        &self.dimension
    }

    fn dimension_name(&self) -> &str {
        self.dimension_name
    }

    fn min_y(&self) -> i32 {
        self.range.min_y
    }

    fn max_y(&self) -> i32 {
        self.range.max_y()
    }

    fn game_rng(&mut self) -> mc_random::GameRng {
        self.ticks.game_rng()
    }

    fn set_block(&mut self, pos: BlockPos, state: BlockState, update_flags: u32) -> Option<BlockState> {
        let old = self.world.block_state(pos);
        if !self.world.set_block(pos, state) {
            return None;
        }
        if old != state {
            self.changed_blocks.insert(ChunkPos::new(pos.x >> 4, pos.z >> 4));
        }
        crate::behavior::on_state_replaced(self, pos, old, state, update_flags);
        if self.world.block_state(pos) != state {
            return Some(old);
        }
        if update_flags & flags::UPDATE_NEIGHBORS != 0 {
            crate::behavior::update_neighbors_at(self, pos, old.block());
            if crate::blocks::analog::has_analog_output(state) {
                crate::behavior::update_neighbour_for_output_signal(self, pos, state.block());
            }
        }
        if update_flags & flags::UPDATE_KNOWN_SHAPE == 0 {
            let nf = update_flags & !33;
            crate::behavior::update_indirect_neighbour_shapes(self, pos, old, nf);
            crate::behavior::update_neighbour_shapes(self, pos, state, nf, flags::UPDATE_LIMIT - 1);
            crate::behavior::update_indirect_neighbour_shapes(self, pos, state, nf);
        }
        Some(old)
    }

    fn destroy_block(&mut self, pos: BlockPos, _drop: bool, _breaker: Option<EntityId>) -> bool {
        let old = self.get_block(pos);
        if old.is_air() {
            return false;
        }
        let replacement = match old.block().name() {
            "minecraft:lava" => state_from_name_and_props("minecraft:lava", &[("level", "0")]),
            "minecraft:water" => state_from_name_and_props("minecraft:water", &[("level", "0")]),
            _ if old.property("waterlogged") == Some("true") => {
                state_from_name_and_props("minecraft:water", &[("level", "0")])
            }
            _ => Some(BlockState::AIR),
        }
        .unwrap_or(BlockState::AIR);
        self.set_block(pos, replacement, flags::UPDATE_ALL);
        true
    }

    fn broadcast_level_event_at(&mut self, _event: i32, _pos: BlockPos, _data: i32) {}

    fn broadcast_sound_at(&mut self, _pos: BlockPos, _sound: &'static str, _volume: f32, _pitch: f32) {}

    fn broadcast_sound_vec(&mut self, _pos: mc_data::math::Vec3, _sound: &'static str, _volume: f32, _pitch: f32) {}

    fn spawn_item_entity_at(&mut self, _pos: BlockPos, _stack: ItemStack) {}

    fn drop_item_stack_at(&mut self, _pos: BlockPos, _stack: ItemStack) {}

    fn push_spawn_request(&mut self, _req: EntitySpawnRequest) {}

    fn gamerule_int(&self, rule: &str) -> i64 {
        crate::gamerules::default_int(rule)
    }

    fn difficulty(&self) -> &str {
        "normal"
    }

    fn simulation_distance(&self) -> i32 {
        10
    }

    fn any_player(&self, _f: &mut dyn FnMut(&PlayerProbe) -> bool) -> bool {
        false
    }

    fn for_each_player_chunk(&self, _f: &mut dyn FnMut(ChunkPos)) {}

    fn game_event_source(&self, _eid: EntityId) -> Option<SourceFlags> {
        None
    }

    fn entity_eid_by_uuid(&self, _uuid: uuid::Uuid) -> Option<EntityId> {
        None
    }
}

fn pregen_behaviors() -> BlockBehaviors {
    BlockBehaviors::build(BehaviorGates {
        fluids: true,
        fire: true,
        falling: true,
        scheduled_ticks: true,
    })
}

fn has_full_3x3(resident: &FxHashMap<ChunkPos, Chunk>, pos: ChunkPos) -> bool {
    for dz in -1..=1 {
        for dx in -1..=1 {
            if !resident.contains_key(&ChunkPos::new(pos.x + dx, pos.z + dz)) {
                return false;
            }
        }
    }
    true
}

/// Only mushroom survival checks read light during `update_shape`. Pre-initializing
/// light on the offline world only when a mushroom carries a post-processing mark
/// keeps cave-mushroom survival exact without doubling light work on every tile.
fn has_marked_mushroom(chunk: &Chunk) -> bool {
    let min_section = chunk.range.min_section();
    for section in 0..chunk.range.section_count() {
        let marks = chunk.post_processing_section(section);
        if marks.is_empty() {
            continue;
        }
        let section_y = min_section + section as i32;
        for &packed in marks {
            let p = packed as i32;
            let bp = BlockPos::new(
                chunk.pos.x * 16 + (p & 15),
                section_y * 16 + ((p >> 4) & 15),
                chunk.pos.z * 16 + ((p >> 8) & 15),
            );
            let name = chunk.get_block(bp).block().name();
            if name == "minecraft:brown_mushroom" || name == "minecraft:red_mushroom" {
                return true;
            }
        }
    }
    false
}

/// Compact 1-byte per-`BlockState` tag table for offline leaf-distance settling:
/// `0 = other`, `1 = #minecraft:prevents_nearby_leaf_decay` (logs), `2 = #minecraft:leaves`.
/// Eliminates millions of string-hash tag lookups inside `exact_leaf_distance`.
fn leaf_tag_lut() -> &'static [u8] {
    static LUT: std::sync::LazyLock<Box<[u8]>> = std::sync::LazyLock::new(|| {
        let count = BlockState::count();
        let mut table = vec![0u8; count];
        for id in 0..count {
            let st = BlockState(id as u16);
            if st.is_in_tag("minecraft:prevents_nearby_leaf_decay") {
                table[id] = 1;
            } else if st.is_in_tag("minecraft:leaves") {
                table[id] = 2;
            }
        }
        table.into_boxed_slice()
    });
    &LUT
}

/// Precomputed `[state.0][dist - 1]` -> target `BlockState` LUT for leaves so
/// `leaf_state_with_distance` never parses/allocates property strings.
fn leaf_dist_state_lut() -> &'static [[u16; 7]] {
    static LUT: std::sync::LazyLock<Box<[[u16; 7]]>> = std::sync::LazyLock::new(|| {
        const NAMES: [&str; 7] = ["1", "2", "3", "4", "5", "6", "7"];
        let tags = leaf_tag_lut();
        let count = BlockState::count();
        let mut table = vec![[0u16; 7]; count];
        for id in 0..count {
            if tags[id] == 2 {
                let st = BlockState(id as u16);
                for (d, &name) in NAMES.iter().enumerate() {
                    table[id][d] = st.with_property("distance", name).unwrap_or(st).0;
                }
            }
        }
        table.into_boxed_slice()
    });
    &LUT
}

/// Purely local, order-independent shortest-path distance (`1..=7`) from `origin`
/// through `#minecraft:leaves` blocks to the nearest `#minecraft:prevents_nearby_leaf_decay`
/// block (logs), bounded to Manhattan radius `<= 6` (< 1 chunk = 16 blocks).
///
/// Because this depends ONLY on block tags (`#leaves` / `#prevents_nearby_leaf_decay`)
/// within 6 blocks and never reads unsettled `distance` properties of neighboring
/// chunks, any chunk whose 3×3 neighborhood is resident computes the exact unique
/// vanilla fixed-point distance independently of tile or cell walk order.
fn exact_leaf_distance(cached: &crate::state::CachedWorld4x4<'_>, tags: &[u8], origin: BlockPos) -> u32 {
    const FACE_OFFSETS: [(i32, i32, i32); 6] = [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ];
    // Fast path (depth 1): check the 6 immediate face neighbors with zero allocation.
    let mut frontier: [(BlockPos, u8); 256] = [(BlockPos::new(0, 0, 0), 0); 256];
    let mut head = 0usize;
    let mut tail = 0usize;
    for (dx, dy, dz) in FACE_OFFSETS {
        let nb = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
        let tag = tags[cached.block_state(nb).0 as usize];
        if tag == 1 {
            return 1;
        }
        if tag == 2 {
            frontier[tail] = (nb, 1);
            tail += 1;
        }
    }
    if tail == 0 {
        return 7;
    }
    // Packed local offset visited bitset over [-6..=6]^3 (13×13×13 = 2197 bits = 35 u64s).
    let mut visited = [0u64; 35];
    let mark_visited = |visited: &mut [u64; 35], p: BlockPos| -> bool {
        let dx = p.x - origin.x + 6;
        let dy = p.y - origin.y + 6;
        let dz = p.z - origin.z + 6;
        if !(0..=12).contains(&dx) || !(0..=12).contains(&dy) || !(0..=12).contains(&dz) {
            return false;
        }
        let idx = ((dy * 13 + dz) * 13 + dx) as usize;
        let word = &mut visited[idx >> 6];
        let mask = 1u64 << (idx & 63);
        if (*word & mask) != 0 {
            return false;
        }
        *word |= mask;
        true
    };
    mark_visited(&mut visited, origin);
    for i in 0..tail {
        mark_visited(&mut visited, frontier[i].0);
    }
    let mut overflow: Vec<(BlockPos, u8)> = Vec::new();
    let mut ov_head = 0usize;
    while head < tail || ov_head < overflow.len() {
        let (cur, dist) = if head < tail {
            let item = frontier[head];
            head += 1;
            item
        } else {
            let item = overflow[ov_head];
            ov_head += 1;
            item
        };
        let next_dist = dist + 1;
        for (dx, dy, dz) in FACE_OFFSETS {
            let nb = BlockPos::new(cur.x + dx, cur.y + dy, cur.z + dz);
            if !mark_visited(&mut visited, nb) {
                continue;
            }
            let tag = tags[cached.block_state(nb).0 as usize];
            if tag == 1 {
                return u32::from(next_dist);
            }
            if next_dist < 6 && tag == 2 {
                if tail < frontier.len() {
                    frontier[tail] = (nb, next_dist);
                    tail += 1;
                } else {
                    overflow.push((nb, next_dist));
                }
            }
        }
    }
    7
}

#[inline]
fn leaf_state_with_distance(dist_lut: &[[u16; 7]], state: BlockState, dist: u32) -> BlockState {
    let idx = dist.clamp(1, 7) as usize - 1;
    let next = dist_lut[state.0 as usize][idx];
    if next == 0 { state } else { BlockState(next) }
}

/// Returns `true` when `chunk` has any `delay == 1` saved block tick that
/// targets a leaf block (candidate for offline distance settling).
fn has_delay1_leaf_tick(chunk: &Chunk) -> bool {
    chunk
        .block_ticks
        .iter()
        .any(|t| t.delay == 1 && t.name.ends_with("_leaves"))
}

/// Returns `true` when `tick` is a provably no-op `delay == 1` leaf-distance tick:
/// the live block at `tick.pos` is that exact leaf block, all 6 orthogonal face
/// neighbors are resident in `level`, and `LeavesBlock.updateDistance` already
/// agrees with the stored state (`leaf_distance == state`). Executing such a tick
/// on the live server mutates zero blocks, schedules zero neighbor ticks, consumes
/// zero RNG, and emits zero packets.
fn is_noop_leaf_tick(level: &PregenLevel<'_>, tags: &[u8], tick: &mc_world::chunk::SavedTick) -> bool {
    if tick.delay != 1 {
        return false;
    }
    let pos = tick.pos;
    let state = level.get_block(pos);
    if tags[state.0 as usize] != 2 || state.block().name() != tick.name {
        return false;
    }
    let cx = pos.x >> 4;
    let cz = pos.z >> 4;
    let lx = pos.x & 15;
    let lz = pos.z & 15;
    if lx == 0 && !level.world.chunks.contains_key(&ChunkPos::new(cx - 1, cz)) {
        return false;
    }
    if lx == 15 && !level.world.chunks.contains_key(&ChunkPos::new(cx + 1, cz)) {
        return false;
    }
    if lz == 0 && !level.world.chunks.contains_key(&ChunkPos::new(cx, cz - 1)) {
        return false;
    }
    if lz == 15 && !level.world.chunks.contains_key(&ChunkPos::new(cx, cz + 1)) {
        return false;
    }
    crate::blocks::leaves::leaf_distance(level, state, pos) == state
}

struct SettleOutcome {
    /// Deterministic `(z, x)` chunk positions in `save = fresh.grow(1)` to persist now.
    /// Every chunk here has its full 3×3 neighborhood in `context = save.grow(1)`, so
    /// its light is guaranteed exact.
    save_positions: Vec<ChunkPos>,
    /// Mutated chunks in `context \ save` (block edits or newly scheduled ticks) whose
    /// outer neighbors were outside `context`. Extracted from `resident` before trimming
    /// so they are persisted in the rim pass.
    rim_dirty_chunks: FxHashMap<ChunkPos, Chunk>,
    /// Deterministic `(z, x)` chunks outside `save` that must be relit (with full 3×3
    /// context) and saved after the main pass because a block changed in `cp.grow(1)`.
    rim_relight_save_positions: Vec<ChunkPos>,
    /// Deterministic `(z, x)` chunks in `context \ save` that ONLY gained newly
    /// scheduled ticks (no block change in their 3×3, so stored light is already exact)
    /// and can be re-encoded and saved directly without reloading 3×3 or relighting.
    rim_ticks_only_save_positions: Vec<ChunkPos>,
    /// Number of chunks that replayed `post_process_generation`.
    replayed: usize,
}

/// Reload missing `context` chunks from `store`, replay `post_process_generation`
/// across all chunks in `save` whose full 3×3 neighborhood is resident (in
/// deterministic `(z, x)` order), then settle light across the window.
///
/// Chunks on the outer edge of the full pregen rect (missing a 3×3 neighbor) keep
/// their marks until a neighbor is later generated or live-loaded.
#[cfg(test)]
fn settle_and_relight(
    resident: &mut FxHashMap<ChunkPos, Chunk>,
    store: &mut ChunkStore,
    requested: &FxHashSet<ChunkPos>,
    fresh: Rect,
    seed: i64,
    behaviors: &BlockBehaviors,
) -> Result<SettleOutcome> {
    let mut level = PregenLevel::new(behaviors, seed, HeightRange::OVERWORLD);
    settle_and_relight_with_level(resident, store, requested, fresh, seed, &mut level)
}

fn settle_and_relight_with_level(
    resident: &mut FxHashMap<ChunkPos, Chunk>,
    store: &mut ChunkStore,
    requested: &FxHashSet<ChunkPos>,
    fresh: Rect,
    seed: i64,
    level: &mut PregenLevel<'_>,
) -> Result<SettleOutcome> {
    let save = fresh.grow(LIGHT_SAVE_MARGIN);
    let context = save.grow(LIGHT_SAVE_MARGIN);
    resident.retain(|p, _| context.contains(*p));
    let order: Vec<ChunkPos> = context.positions().collect();
    for &pos in &order {
        if let std::collections::hash_map::Entry::Vacant(entry) = resident.entry(pos)
            && requested.contains(&pos)
            && let Some(chunk) = store.load(pos).with_context(|| format!("reload light context {pos:?}"))?
        {
            entry.insert(chunk);
        }
    }

    let replay_targets: Vec<ChunkPos> = save
        .positions()
        .filter(|&pos| {
            resident
                .get(&pos)
                .is_some_and(|c| c.has_post_processing() && has_full_3x3(resident, pos))
        })
        .collect();
    let leaf_settle_targets: Vec<ChunkPos> = save
        .positions()
        .filter(|&pos| {
            resident.get(&pos).is_some_and(|c| {
                has_full_3x3(resident, pos) && (c.has_post_processing() || has_delay1_leaf_tick(c))
            })
        })
        .collect();

    let mut rim_dirty_set: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut rim_relight_save_set: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut rim_ticks_only_set: FxHashSet<ChunkPos> = FxHashSet::default();
    let replayed = replay_targets.len();

    if !replay_targets.is_empty() || !leaf_settle_targets.is_empty() {
        // Only chunks carrying a marked cave mushroom need pre-light before
        // `post_process_generation`. Light attenuates >= 1/block (max 15 < 16),
        // so lighting ONLY the deduplicated 3×3 neighborhood of mushroom chunks
        // yields 100% exact brightness without double-lighting all 400 tile chunks.
        let mut pre_light_set: FxHashSet<ChunkPos> = FxHashSet::default();
        for &pos in &replay_targets {
            if resident.get(&pos).is_some_and(has_marked_mushroom) {
                for n in Rect::at(pos).grow(LIGHT_SAVE_MARGIN).positions() {
                    if resident.contains_key(&n) {
                        pre_light_set.insert(n);
                    }
                }
            }
        }
        let mut pre_light_positions: Vec<ChunkPos> = pre_light_set.iter().copied().collect();
        pre_light_positions.sort_unstable_by_key(|p| (p.z, p.x));

        level.reset_for_tile(seed);
        let moved: Vec<ChunkPos> = order
            .iter()
            .copied()
            .filter(|pos| resident.contains_key(pos))
            .collect();
        for &pos in &moved {
            if let Some(mut chunk) = resident.remove(&pos) {
                if pre_light_set.contains(&pos) && chunk.light_correct {
                    chunk.light.fill_with(Default::default);
                }
                level.world.insert_offline_chunk(chunk);
            }
        }
        if !pre_light_positions.is_empty() {
            level.world.initialize_offline_light_subset(&pre_light_positions, true);
        }
        for &pos in &replay_targets {
            level.reseed_chunk_rng(seed, pos);
            crate::postprocess::post_process_generation(level, pos);
        }
        let changed_blocks = std::mem::take(&mut level.changed_blocks);

        // Settle `delay == 1` leaf-distance ticks in place for all chunks in `save`
        // whose full 3×3 neighborhood is resident using `exact_leaf_distance` (pure
        // <= 6-hop BFS from logs through `#leaves`, zero dependency on unsettled
        // neighbor `distance` properties, so single-pass and tiled exports match bit-for-bit).
        let leaf_tags = leaf_tag_lut();
        let leaf_dist_lut = leaf_dist_state_lut();
        let leaf_settle_set: FxHashSet<ChunkPos> = leaf_settle_targets.iter().copied().collect();
        let mut leaf_positions: Vec<(BlockPos, BlockState)> = Vec::new();
        let mut leaf_seen: FxHashSet<BlockPos> = FxHashSet::default();
        let mut leaf_mutated_chunks: FxHashSet<ChunkPos> = FxHashSet::default();
        let mut ticks_per_chunk: FxHashMap<
            ChunkPos,
            (Vec<mc_world::chunk::SavedTick>, Vec<mc_world::chunk::SavedTick>),
        > = FxHashMap::default();
        let mut initial_tick_lens: FxHashMap<ChunkPos, (usize, usize)> = FxHashMap::default();
        for &pos in &moved {
            let Some(lc) = level.world.chunks.get(&pos) else { continue };
            let before_bt = lc.chunk.block_ticks.len();
            let before_ft = lc.chunk.fluid_ticks.len();
            let has_live = !level.ticks.blocks.is_empty() || !level.ticks.fluids.is_empty();
            let check_leaves = leaf_settle_set.contains(&pos);
            if !check_leaves && !has_live {
                continue;
            }
            let mut bt = lc.chunk.block_ticks.clone();
            let mut ft = lc.chunk.fluid_ticks.clone();
            if has_live {
                level.ticks.append_saved_ticks_into(pos, &mut bt, &mut ft);
            }
            if check_leaves {
                for t in &bt {
                    if t.delay == 1 {
                        let st = lc.chunk.get_block(t.pos);
                        if leaf_tags[st.0 as usize] == 2
                            && st.block().name() == t.name
                            && leaf_seen.insert(t.pos)
                        {
                            leaf_positions.push((t.pos, st));
                        }
                    }
                }
            }
            if check_leaves || bt.len() > before_bt || ft.len() > before_ft {
                initial_tick_lens.insert(pos, (before_bt, before_ft));
                ticks_per_chunk.insert(pos, (bt, ft));
            }
        }
        // Compute exact shortest-path leaf distances via CachedWorld4x4 + 1-byte tag LUT
        // (zero writes while scanning so CachedWorld4x4 stays valid), then apply only the
        // changed states directly to the owning chunks (no light updates needed since leaf
        // distance never affects opacity or luminance).
        let mut leaf_updates: Vec<(BlockPos, BlockState)> = Vec::new();
        {
            let cached = crate::state::CachedWorld4x4::new(&level.world);
            for (bp, state) in leaf_positions {
                let dist = exact_leaf_distance(&cached, leaf_tags, bp);
                let next = leaf_state_with_distance(leaf_dist_lut, state, dist);
                if next != state {
                    leaf_updates.push((bp, next));
                }
            }
        }
        for (bp, next) in leaf_updates {
            let cp = ChunkPos::new(bp.x >> 4, bp.z >> 4);
            if let Some(lc) = level.world.chunks.get_mut(&cp)
                && lc.chunk.set_block(bp, next).is_some()
            {
                leaf_mutated_chunks.insert(cp);
            }
        }

        // Drop all settled `delay == 1` real leaf ticks inside `leaf_settle_set`,
        // and prune any provably no-op `delay == 1` leaf ticks elsewhere.
        for (&pos, (bt, ft)) in ticks_per_chunk.iter_mut() {
            let settled_here = leaf_settle_set.contains(&pos);
            bt.retain(|t| {
                if t.delay != 1 {
                    return true;
                }
                if settled_here {
                    let st = level.get_block(t.pos);
                    if leaf_tags[st.0 as usize] == 2 && st.block().name() == t.name {
                        return false;
                    }
                }
                !is_noop_leaf_tick(level, leaf_tags, t)
            });
            if let Some(&(before_bt, before_ft)) = initial_tick_lens.get(&pos)
                && !save.contains(pos)
                && requested.contains(&pos)
                && (bt.len() > before_bt || ft.len() > before_ft)
            {
                rim_dirty_set.insert(pos);
                rim_ticks_only_set.insert(pos);
            }
        }

        for &cp in &changed_blocks {
            if !save.contains(cp) && requested.contains(&cp) {
                rim_dirty_set.insert(cp);
                rim_relight_save_set.insert(cp);
            }
            if !fresh.contains(cp) {
                for pos in Rect::at(cp).grow(LIGHT_SAVE_MARGIN).positions() {
                    if requested.contains(&pos) && !save.contains(pos) {
                        rim_relight_save_set.insert(pos);
                    }
                }
            }
        }
        for &cp in &rim_relight_save_set {
            rim_ticks_only_set.remove(&cp);
        }

        let replayed_set: FxHashSet<ChunkPos> = replay_targets.iter().copied().collect();
        for &pos in &moved {
            if let Some(mut lc) = level.world.chunks.remove(&pos) {
                if let Some((bt, ft)) = ticks_per_chunk.remove(&pos) {
                    lc.chunk.block_ticks = bt;
                    lc.chunk.fluid_ticks = ft;
                }
                if pre_light_set.contains(&pos) {
                    lc.chunk.light.fill_with(Default::default);
                }
                if replayed_set.contains(&pos)
                    || changed_blocks.contains(&pos)
                    || leaf_mutated_chunks.contains(&pos)
                {
                    if changed_blocks.contains(&pos) {
                        lc.chunk.sky_sources = mc_world::light::SkyLightSources::fill_from_new(&lc.chunk);
                    }
                    lc.chunk.compact();
                }
                resident.insert(pos, lc.chunk);
            }
        }
    }

    // (z, x) order is deterministic, independent of the map's hash order.
    relight_chunk_window(resident, &order, true);

    // Clone out any mutated `context \ save` chunks (typically 0-4 chunks) so they
    // survive the post-save `resident` trim without being saved under incomplete light.
    let mut rim_dirty_chunks: FxHashMap<ChunkPos, Chunk> = FxHashMap::default();
    for &cp in &rim_dirty_set {
        if let Some(chunk) = resident.get(&cp) {
            rim_dirty_chunks.insert(cp, chunk.clone());
        }
    }
    let mut rim_relight_save_positions: Vec<ChunkPos> = rim_relight_save_set.into_iter().collect();
    rim_relight_save_positions.sort_unstable_by_key(|p| (p.z, p.x));
    let mut rim_ticks_only_save_positions: Vec<ChunkPos> = rim_ticks_only_set.into_iter().collect();
    rim_ticks_only_save_positions.sort_unstable_by_key(|p| (p.z, p.x));

    Ok(SettleOutcome {
        save_positions: save.positions().collect(),
        rim_dirty_chunks,
        rim_relight_save_positions,
        rim_ticks_only_save_positions,
        replayed,
    })
}

/// Relight and persist outer-rim chunks (`context \ save`) that were mutated by
/// post-processing or border a block-mutated chunk outside `fresh`. Chunks in
/// `rim_ticks_only_save` (no block change in their 3×3) skip 3×3 reload and
/// relighting and persist their updated tick lists directly.
fn relight_and_save_rim_neighbors(
    resident: &mut FxHashMap<ChunkPos, Chunk>,
    store: &mut ChunkStore,
    requested: &FxHashSet<ChunkPos>,
    mut rim_dirty_chunks: FxHashMap<ChunkPos, Chunk>,
    rim_relight_save: &[ChunkPos],
    rim_ticks_only_save: &[ChunkPos],
    keep_resident: Option<Rect>,
) -> Result<()> {
    // Fast path for chunks that only received new scheduled ticks (no block/light change):
    // persist them directly with their already-exact stored light from disk.
    if !rim_ticks_only_save.is_empty() {
        let mut encoded: Vec<(ChunkPos, Vec<u8>)> = Vec::with_capacity(rim_ticks_only_save.len());
        let mut to_keep: Vec<(ChunkPos, Chunk)> = Vec::new();
        for &pos in rim_ticks_only_save {
            let chunk_opt = rim_dirty_chunks.remove(&pos);
            if let Some(mut chunk) = chunk_opt {
                // Reload exact stored light from disk because `relight_chunk_window`
                // on `context` did not have `pos`'s outer 3×3 neighbors.
                if let Some(disk_chunk) = store
                    .load(pos)
                    .with_context(|| format!("reload rim tick-only light {pos:?}"))?
                {
                    chunk.light = disk_chunk.light;
                    chunk.light_correct = disk_chunk.light_correct;
                }
                let bytes = ChunkStore::encode_chunk_compressed(&chunk)
                    .with_context(|| format!("encode rim tick-only chunk {pos:?}"))?;
                chunk.set_dirty(false);
                encoded.push((pos, bytes));
                if keep_resident.is_some_and(|r| r.contains(pos)) {
                    to_keep.push((pos, chunk));
                }
            }
        }
        if !encoded.is_empty() {
            let batch: Vec<(ChunkPos, &[u8])> = encoded
                .iter()
                .map(|(pos, bytes)| (*pos, bytes.as_slice()))
                .collect();
            store
                .save_compressed_batch(&batch)
                .with_context(|| format!("save rim tick-only batch ({} chunks)", batch.len()))?;
        }
        for (pos, chunk) in to_keep {
            resident.insert(pos, chunk);
        }
    }

    if rim_relight_save.is_empty() {
        return Ok(());
    }
    let mut rim_ctx_set: FxHashSet<ChunkPos> = FxHashSet::default();
    for &pos in rim_relight_save {
        for n in Rect::at(pos).grow(LIGHT_SAVE_MARGIN).positions() {
            if requested.contains(&n) {
                rim_ctx_set.insert(n);
            }
        }
    }
    let mut rim_order: Vec<ChunkPos> = rim_ctx_set.into_iter().collect();
    rim_order.sort_unstable_by_key(|p| (p.z, p.x));

    let mut rim_resident: FxHashMap<ChunkPos, Chunk> = FxHashMap::with_capacity_and_hasher(
        rim_order.len(),
        Default::default(),
    );
    let mut from_resident: Vec<ChunkPos> = Vec::new();
    for &pos in &rim_order {
        if let Some(chunk) = rim_dirty_chunks.remove(&pos) {
            if resident.remove(&pos).is_some() {
                from_resident.push(pos);
            }
            rim_resident.insert(pos, chunk);
        } else if let Some(chunk) = resident.remove(&pos) {
            from_resident.push(pos);
            rim_resident.insert(pos, chunk);
        } else if let Some(chunk) =
            store.load(pos).with_context(|| format!("reload rim light context {pos:?}"))?
        {
            rim_resident.insert(pos, chunk);
        }
    }

    relight_chunk_window(&mut rim_resident, &rim_order, true);

    let mut encoded: Vec<(ChunkPos, Vec<u8>)> = Vec::with_capacity(rim_relight_save.len());
    for &pos in rim_relight_save {
        if let Some(chunk) = rim_resident.get(&pos) {
            let bytes = ChunkStore::encode_chunk_compressed(chunk)
                .with_context(|| format!("encode rim chunk {pos:?}"))?;
            encoded.push((pos, bytes));
        }
    }
    let batch: Vec<(ChunkPos, &[u8])> = encoded
        .iter()
        .map(|(pos, bytes)| (*pos, bytes.as_slice()))
        .collect();
    store
        .save_compressed_batch(&batch)
        .with_context(|| format!("save rim batch ({} chunks)", batch.len()))?;
    for &(pos, _) in &encoded {
        if let Some(chunk) = rim_resident.get_mut(&pos) {
            chunk.set_dirty(false);
        }
    }

    // Return chunks needed by the next tile to `resident`.
    let from_set: FxHashSet<ChunkPos> = from_resident.into_iter().collect();
    for (pos, chunk) in rim_resident {
        if from_set.contains(&pos) || keep_resident.is_some_and(|r| r.contains(pos)) {
            resident.insert(pos, chunk);
        }
    }
    Ok(())
}

/// Settle a bounded light window and return the rectangle that can change on
/// disk. A row wrap can need chunks saved many cells ago, not just chunks
/// from the previous cell. Loading their final blocks is cheaper than
/// keeping the entire earlier row resident.
#[cfg(test)]
fn relight(
    resident: &mut FxHashMap<ChunkPos, Chunk>,
    store: &mut ChunkStore,
    requested: &FxHashSet<ChunkPos>,
    fresh: Rect,
) -> Result<Rect> {
    let save = fresh.grow(LIGHT_SAVE_MARGIN);
    let context = save.grow(LIGHT_SAVE_MARGIN);
    resident.retain(|p, _| context.contains(*p));
    let order: Vec<ChunkPos> = context.positions().collect();
    for &pos in &order {
        if let std::collections::hash_map::Entry::Vacant(entry) = resident.entry(pos)
            && requested.contains(&pos)
            && let Some(chunk) = store.load(pos).with_context(|| format!("reload light context {pos:?}"))?
        {
            entry.insert(chunk);
        }
    }
    // (z, x) order is deterministic, independent of the map's hash order.
    relight_chunk_window(resident, &order, true);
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

/// The pack paths a `--datapack` argument resolves to: the path itself when it
/// is a pack (directory with `pack.mcmeta` or `.zip` archive with root
/// `pack.mcmeta`), else its immediate children that are packs (name-sorted —
/// datapack priority order).
fn discover_packs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        out.extend(mc_data::pack::expand_pack_arg(dir));
    }
    out
}

/// One work unit of `export_cells`: either a full small cell (`<= 32×32`) or one
/// region-aligned `<= 32×32` tile of a large cell.
struct WorkTile {
    cell_index: usize,
    tile_in_cell: usize,
    tiles_in_cell: usize,
    rect: Rect,
    /// Exact disjoint decomposition of all chunks still remaining in this cell
    /// *after* this tile completes (at most 2 rects: the remainder of the current
    /// column North of this tile, plus all remaining columns West of this tile).
    remaining_in_cell: [Option<Rect>; 2],
    is_last_in_cell: bool,
}

/// Partition `cell.generation` into deterministic work tiles.
///
/// Small cells (`<= 32×32` chunks) stay a single tile (unchanged fast path).
/// Larger cells are split along `16×16` region-aligned boundaries (exact quarter-regions,
/// so every tile still maps 1:1 to one `r.<rx>.<rz>.mca` file) and walked East-to-West
/// (`qx` descending), South-to-North (`qz` descending): `deco_phase(x, z) = (x mod 4) * 4
/// + (z mod 4)` chains at most 3 chunks West and 15 chunks North (vs. 45 chunks South / 9
/// chunks East), minimizing speculative lookahead into future tiles while keeping peak
/// working set bounded to `<= 20×20` chunks.
fn partition_cell_tiles_with_dims(
    cell_index: usize,
    rect: Rect,
    threshold_dim: i32,
    tile_dim: i32,
) -> Vec<WorkTile> {
    let tile_dim = tile_dim.max(1);
    if rect.width() <= threshold_dim && rect.height() <= threshold_dim {
        return vec![WorkTile {
            cell_index,
            tile_in_cell: 0,
            tiles_in_cell: 1,
            rect,
            remaining_in_cell: [None, None],
            is_last_in_cell: true,
        }];
    }
    let rx0 = rect.x0.div_euclid(tile_dim);
    let rx1 = rect.x1.div_euclid(tile_dim);
    let rz0 = rect.z0.div_euclid(tile_dim);
    let rz1 = rect.z1.div_euclid(tile_dim);
    let mut tiles = Vec::with_capacity(((rx1 - rx0 + 1) * (rz1 - rz0 + 1)) as usize);
    for rx in (rx0..=rx1).rev() {
        let tx0 = rect.x0.max(rx * tile_dim);
        let tx1 = rect.x1.min(rx * tile_dim + (tile_dim - 1));
        for rz in (rz0..=rz1).rev() {
            let tz0 = rect.z0.max(rz * tile_dim);
            let tz1 = rect.z1.min(rz * tile_dim + (tile_dim - 1));
            let tile_rect = Rect { x0: tx0, x1: tx1, z0: tz0, z1: tz1 };
            let col_rest = (tz0 > rect.z0).then_some(Rect {
                x0: tx0,
                x1: tx1,
                z0: rect.z0,
                z1: tz0 - 1,
            });
            let west_rest = (tx0 > rect.x0).then_some(Rect {
                x0: rect.x0,
                x1: tx0 - 1,
                z0: rect.z0,
                z1: rect.z1,
            });
            tiles.push(WorkTile {
                cell_index,
                tile_in_cell: 0,
                tiles_in_cell: 0,
                rect: tile_rect,
                remaining_in_cell: [col_rest, west_rest],
                is_last_in_cell: false,
            });
        }
    }
    let total = tiles.len();
    for (i, tile) in tiles.iter_mut().enumerate() {
        tile.tile_in_cell = i;
        tile.tiles_in_cell = total;
    }
    if let Some(last) = tiles.last_mut() {
        last.is_last_in_cell = true;
    }
    tiles
}

struct PreparedTile {
    fresh: Vec<ChunkPos>,
    carvers: Vec<ChunkPos>,
    deco: Vec<ChunkPos>,
}

fn prepare_tile(
    tile: &WorkTile,
    seen_req: &mut FxHashSet<ChunkPos>,
    seen_carvers: &mut FxHashSet<ChunkPos>,
    seen_deco: &mut FxHashSet<ChunkPos>,
) -> PreparedTile {
    let fresh: Vec<ChunkPos> = forceload_order(tile.rect)
        .into_iter()
        .filter(|p| seen_req.insert(*p))
        .collect();
    let (carvers_raw, deco_raw) = collect_tile_waves(&fresh);
    let carvers = carvers_raw
        .into_iter()
        .filter(|q| seen_carvers.insert(*q))
        .collect();
    let deco = deco_raw
        .into_iter()
        .filter(|c| seen_deco.insert(*c))
        .collect();
    PreparedTile { fresh, carvers, deco }
}

#[derive(Debug, Default, Clone, Copy)]
struct ExportMetrics {
    tiles_run: usize,
    peak_cache_entries: usize,
    peak_hot_cores: u64,
    peak_resident_chunks: usize,
}

/// Run one bank export for parsed `args`: writes the region files, `level.dat`, `arena_bank.json` and
/// `worldgen_ref.json` under `args.out`, then reads every rect chunk back and checks it is `minecraft:full`.
pub fn export_bank(args: Args) -> Result<()> {
    let cells = build_cells(args.cells, args.pregen_radius);
    export_cells(args, &cells)
}

fn export_cells(args: Args, cells: &[Cell]) -> Result<()> {
    export_cells_with_tile_dims(args, cells, STREAM_THRESHOLD_MAX_DIM, STREAM_TILE_DIM).map(|_| ())
}

fn export_cells_with_tile_dims(
    args: Args,
    cells: &[Cell],
    threshold_dim: i32,
    tile_dim: i32,
) -> Result<ExportMetrics> {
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
    let full_bounds = remaining_bounds.pop().expect(">= 1 cell");
    let bounds = full_bounds.grow(1);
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

    let behaviors = pregen_behaviors();
    let mut pregen_level = PregenLevel::new(&behaviors, args.seed, HeightRange::OVERWORLD);
    let mut requested: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut resident: FxHashMap<ChunkPos, Chunk> = FxHashMap::default();
    // Structure entities delivered by the pool, waiting for their save pass.
    let mut pending_entities: FxHashMap<ChunkPos, Vec<mc_nbt::Compound>> = FxHashMap::default();
    let mut cell_times: Vec<CellTime> = Vec::with_capacity(cells.len());
    let mut failures: Vec<String> = Vec::new();
    let mut generated_total = 0usize;
    let mut replayed_total = 0usize;
    let mut finalize_s = 0f64;
    let mut gen_s = 0f64;
    let mut metrics = ExportMetrics::default();

    // Partition each cell into deterministic work tiles: small cells (`<= 32×32`) stay a
    // single tile, while large cells stream in `32×32` region-aligned tiles so `pool.cache`,
    // `resident`, and `encoded` remain strictly bounded regardless of total world area.
    let mut tiles: Vec<WorkTile> = Vec::with_capacity(cells.len());
    for (ci, cell) in cells.iter().enumerate() {
        tiles.extend(partition_cell_tiles_with_dims(ci, cell.generation, threshold_dim, tile_dim));
    }
    metrics.tiles_run = tiles.len();
    let any_streamed = tiles.iter().any(|t| t.tiles_in_cell > 1);
    // When a single cell covers `bounds` with no interior gaps, every point in `bounds`
    // belongs either to completed tiles (`Past ⊕ 1`, kept in `cache.deco`) or to remaining
    // tiles (`Future ⊕ 1`), so heavy proto entries only need `STREAM_ENTRY_CACHE_MARGIN` (12).
    let entry_margin = if cells.len() == 1 {
        STREAM_ENTRY_CACHE_MARGIN
    } else {
        PHASE_ORDERED_CACHE_MARGIN
    };

    // Prepare tiles on demand (1-tile lookahead for Carvers overlap) instead of materializing
    // wave lists for the entire world up front.
    let mut seen_req: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut seen_carvers: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut seen_deco: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut current_prepared = tiles
        .first()
        .map(|tile| prepare_tile(tile, &mut seen_req, &mut seen_carvers, &mut seen_deco));
    let mut next_carvers_latch = current_prepared
        .as_ref()
        .filter(|p| !p.carvers.is_empty())
        .map(|p| pool.dispatch_carvers(&p.carvers));

    // Per-cell accumulators for `CellTime` and summary logging.
    let mut cell_wait_s = 0f64;
    let mut cell_light_s = 0f64;
    let mut cell_save_s = 0f64;
    let mut cell_delivered = 0usize;
    let mut cell_batches = 0i64;
    let mut cell_had_writes = false;

    for ui in 0..tiles.len() {
        let tile = &tiles[ui];
        let cell = &cells[tile.cell_index];
        let prepared = current_prepared.take().expect("tile prepared ahead of loop");
        let fresh = &prepared.fresh;
        for &p in fresh {
            requested.insert(p);
        }
        let t_gen = Instant::now();
        // 1. Wait for this tile's parallel `Carvers` wave (already started ahead of relight/save).
        if let Some(latch) = next_carvers_latch.take() {
            latch.wait();
        }
        // 2. Run this tile's `PhaseOrdered` decoration centres through the barrier-free
        // dependency-counter DAG (zero inter-wave stalls, 100% bit-exact phase ordering).
        if !prepared.deco.is_empty() {
            pool.dispatch_decorate_dag(&prepared.deco).wait();
        }
        // Bound finished-but-unconsumed chunk memory. Refill from the same
        // deterministic order as deliveries arrive. Terrain and decoration
        // dependencies are already complete, so they cannot starve this window.
        let mut delivery = fresh.iter();
        for &pos in delivery.by_ref().take(encode_threads.saturating_mul(2)) {
            pool.request(pos);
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
                if let Some(&next) = delivery.next() {
                    pool.request(next);
                }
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
                if tile.tiles_in_cell > 1 {
                    log(&format!(
                        "cell {} tile {}/{}: {}/{} chunks",
                        cell.index,
                        tile.tile_in_cell + 1,
                        tile.tiles_in_cell,
                        fresh.len() - remaining,
                        fresh.len()
                    ));
                } else {
                    log(&format!(
                        "cell {}: {}/{} chunks",
                        cell.index,
                        fresh.len() - remaining,
                        fresh.len()
                    ));
                }
                last_progress = Instant::now();
            }
        }
        let wait_s = t_gen.elapsed().as_secs_f64();
        gen_s += wait_s;
        generated_total += delivered_here;
        cell_wait_s += wait_s;
        cell_delivered += delivered_here;
        if !fresh.is_empty() {
            cell_batches += 1;
        }
        metrics.peak_cache_entries = metrics.peak_cache_entries.max(pool.cache.entry_count());
        metrics.peak_hot_cores = metrics.peak_hot_cores.max(pool.cache.memory_report().hot_cores);

        // Every request for `tile` has answered (zero generation in flight).
        // Evict proto data outside the exact remaining L-shaped frontier of this cell
        // plus any subsequent cells, and for streamed cells pack cold frontier cores
        // (already-delivered chunks outside the immediate next tile's read halo, or
        // speculative overhangs for later columns) so `GenCache` stays compact even
        // across 5000×5000+ worlds.
        let next_cell_bounds = if tile.cell_index + 1 < cells.len() {
            Some(remaining_bounds[cells.len() - 2 - tile.cell_index])
        } else {
            None
        };
        if tile.remaining_in_cell[0].is_some()
            || tile.remaining_in_cell[1].is_some()
            || next_cell_bounds.is_some()
        {
            let rem0_entry = tile.remaining_in_cell[0].map(|r| r.grow(entry_margin));
            let rem1_entry = tile.remaining_in_cell[1].map(|r| r.grow(entry_margin));
            let next_entry = next_cell_bounds.map(|r| r.grow(PHASE_ORDERED_CACHE_MARGIN));
            let rem0_deco = tile.remaining_in_cell[0].map(|r| r.grow(PHASE_ORDERED_CACHE_MARGIN));
            let rem1_deco = tile.remaining_in_cell[1].map(|r| r.grow(PHASE_ORDERED_CACHE_MARGIN));
            let next_deco = next_entry;
            let keep_entry = |pos: ChunkPos| {
                rem0_entry.is_some_and(|r| r.contains(pos))
                    || rem1_entry.is_some_and(|r| r.contains(pos))
                    || next_entry.is_some_and(|r| r.contains(pos))
            };
            let keep_deco = |pos: ChunkPos| {
                rem0_deco.is_some_and(|r| r.contains(pos))
                    || rem1_deco.is_some_and(|r| r.contains(pos))
                    || next_deco.is_some_and(|r| r.contains(pos))
            };
            if tile.tiles_in_cell > 1 {
                let next_rect = tiles.get(ui + 1).map(|t| t.rect);
                let hot_delivered = next_rect.map(|r| r.grow(2));
                let hot_undelivered = next_rect.map(|r| r.grow(tile_dim));
                pool.cache.evict_and_pack_outside(keep_entry, keep_deco, |pos, delivered| {
                    if delivered {
                        hot_delivered.is_some_and(|r| r.contains(pos))
                    } else {
                        hot_undelivered.is_some_and(|r| r.contains(pos))
                    }
                });
            } else {
                pool.cache.evict_outside_split(keep_entry, keep_deco);
            }
        } else if any_streamed {
            // Final tile of a streamed export: drop all generator cache data before final relight+save.
            pool.cache.evict_outside(|_| false);
            pool.cache.release_shared_caches();
        }

        let next_prepared = tiles
            .get(ui + 1)
            .map(|next_tile| prepare_tile(next_tile, &mut seen_req, &mut seen_carvers, &mut seen_deco));
        // When finishing lags generation, reserve the pool for region
        // compression instead of competing with the next terrain wave.
        let overlap = encode_threads > 1 && (ui == 0 || finalize_s <= gen_s);
        if overlap
            && let Some(ref next) = next_prepared
            && !next.carvers.is_empty()
        {
            next_carvers_latch = Some(pool.dispatch_carvers(&next.carvers));
        }

        // Replay post-processing on chunks with a complete 3×3 neighborhood, then
        // light the fresh coverage plus its neighbours before persisting it.
        let t_light = Instant::now();
        let outcome = match changed {
            Some(rect) => settle_and_relight_with_level(
                &mut resident,
                &mut store,
                &requested,
                rect,
                args.seed,
                &mut pregen_level,
            )?,
            None => SettleOutcome {
                save_positions: Vec::new(),
                rim_dirty_chunks: FxHashMap::default(),
                rim_relight_save_positions: Vec::new(),
                rim_ticks_only_save_positions: Vec::new(),
                replayed: 0,
            },
        };
        let save_positions = outcome.save_positions;
        let rim_dirty_chunks = outcome.rim_dirty_chunks;
        let rim_relight_save_positions = outcome.rim_relight_save_positions;
        let rim_ticks_only_save_positions = outcome.rim_ticks_only_save_positions;
        replayed_total += outcome.replayed;
        let light_s = t_light.elapsed().as_secs_f64();
        metrics.peak_resident_chunks = metrics.peak_resident_chunks.max(resident.len());

        // Persist only the fresh coverage and the band that post-processing/light can change.
        // Encode + zlib-compress chunks in parallel, then write region sectors in
        // exact deterministic `(z, x)` order so `.mca` bytes stay bit-identical.
        let t_save = Instant::now();
        let had_writes = !save_positions.is_empty();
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
            // Avoid 2× CPU oversubscription while `next_carvers` is running on the generator pool.
            let max_encode = if next_carvers_latch.is_some() {
                (encode_threads / 2).max(1)
            } else {
                encode_threads
            };
            let n_workers = max_encode.min(to_encode.len());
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
        let chunk_batch: Vec<(ChunkPos, &[u8])> = save_positions
            .iter()
            .enumerate()
            .filter_map(|(i, pos)| encoded[i].as_deref().map(|bytes| (*pos, bytes)))
            .collect();
        store
            .save_compressed_batch(&chunk_batch)
            .with_context(|| format!("save batch ({} chunks)", chunk_batch.len()))?;
        for (i, pos) in save_positions.iter().enumerate() {
            if encoded[i].is_some()
                && let Some(chunk) = resident.get_mut(pos)
            {
                chunk.set_dirty(false);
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
        drop(chunk_batch);
        drop(encoded);
        if had_writes {
            cell_had_writes = true;
        }
        // Evict completed chunks from `resident`, retaining only the 2-chunk light context
        // needed by the next tile so resident memory drops immediately between tiles.
        let keep_resident = tiles
            .get(ui + 1)
            .map(|next_tile| next_tile.rect.grow(LIGHT_SAVE_MARGIN * 2));
        if let Some(keep) = keep_resident {
            resident.retain(|p, _| keep.contains(*p));
        } else {
            resident.clear();
        }
        if !rim_relight_save_positions.is_empty() || !rim_ticks_only_save_positions.is_empty() {
            relight_and_save_rim_neighbors(
                &mut resident,
                &mut store,
                &requested,
                rim_dirty_chunks,
                &rim_relight_save_positions,
                &rim_ticks_only_save_positions,
                keep_resident,
            )?;
        }
        if tile.is_last_in_cell && cell_had_writes {
            store.flush().map_err(|e| anyhow!("flush regions: {e}"))?;
        }
        if tile.tiles_in_cell > 1 {
            crate::trim_thread_allocator();
        }
        let save_s = t_save.elapsed().as_secs_f64();
        finalize_s += light_s + save_s;
        cell_light_s += light_s;
        cell_save_s += save_s;
        if !overlap
            && let Some(ref next) = next_prepared
            && !next.carvers.is_empty()
        {
            next_carvers_latch = Some(pool.dispatch_carvers(&next.carvers));
        }
        current_prepared = next_prepared;

        if tile.tiles_in_cell > 1 {
            let mem = pool.cache.memory_report();
            log(&format!(
                "cell {} tile {}/{}: {} gen chunks in {:.1}s ({:.1} chunks/s), light {:.1}s, save {:.1}s (cache {} hot {} packed {} res {})",
                cell.index,
                tile.tile_in_cell + 1,
                tile.tiles_in_cell,
                delivered_here,
                wait_s,
                if wait_s > 0.0 { delivered_here as f64 / wait_s } else { 0.0 },
                light_s,
                save_s,
                pool.cache.entry_count(),
                mem.hot_cores,
                mem.packed_cores,
                resident.len()
            ));
        }

        if tile.is_last_in_cell {
            log(&format!(
                "cell {}: {} gen chunks in {:.1}s ({:.1} chunks/s), light {:.1}s, save {:.1}s",
                cell.index,
                cell_delivered,
                cell_wait_s,
                if cell_wait_s > 0.0 { cell_delivered as f64 / cell_wait_s } else { 0.0 },
                cell_light_s,
                cell_save_s
            ));
            cell_times.push(CellTime {
                index: cell.index,
                batches: cell_batches,
                add_s: 0.0,
                wait_s: (cell_wait_s * 10.0).round() / 10.0,
                full: cell_delivered as i64,
            });
            cell_wait_s = 0.0;
            cell_light_s = 0.0;
            cell_save_s = 0.0;
            cell_delivered = 0;
            cell_batches = 0;
            cell_had_writes = false;
        }
    }

    // Generator stats before the pool is dropped.
    let stats = &pool.cache.stats;
    let entries = metrics.peak_cache_entries.max(pool.cache.entry_count());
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
        "{} cells, {} distinct gen chunks ({} generated, {} post-processed) in {:.1}s = {:.1} chunks/s",
        cells.len(),
        expected_distinct,
        generated_total,
        replayed_total,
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
    Ok(metrics)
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
    Ok(tag.get_str("status").or_else(|| tag.get_str("Status")).map(str::to_string))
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

    #[test]
    fn partition_cell_tiles_preserves_small_cells_and_tiles_large_cells_by_region() {
        let partition = |rect| {
            partition_cell_tiles_with_dims(0, rect, STREAM_THRESHOLD_MAX_DIM, STREAM_TILE_DIM)
        };
        // Cold probe (r=16 -> 17×17) and Meetups cell (r=96 -> 27×27) stay on the single-tile fast path.
        for radius in [16, DEFAULT_PREGEN_RADIUS_BLOCKS] {
            let cells = build_cells(1, radius);
            let tiles = partition(cells[0].generation);
            assert_eq!(tiles.len(), 1, "radius {radius} should stay single-tile");
            assert_eq!(tiles[0].rect.count(), cells[0].generation.count());
            assert!(tiles[0].is_last_in_cell);
            assert_eq!(tiles[0].remaining_in_cell, [None, None]);
        }

        // Large cells (r=400 -> 65×65 = 5×5 16-chunk sub-tiles; r=2388 -> 314×314 = 20×20 sub-tiles)
        // partition cleanly along 16×16 region-aligned boundaries with exact L-shaped remainders.
        for (radius, expected_tiles) in [(400, 25), (2388, 400)] {
            let cells = build_cells(1, radius);
            let rect = cells[0].generation;
            let tiles = partition(rect);
            assert_eq!(tiles.len(), expected_tiles, "radius {radius}");
            let mut covered_count = 0i64;
            for (i, tile) in tiles.iter().enumerate() {
                assert!(tile.rect.width() <= STREAM_TILE_DIM && tile.rect.height() <= STREAM_TILE_DIM);
                // Every sub-tile maps 1:1 to a single Anvil 32×32 region file.
                assert_eq!(tile.rect.x0 >> 5, tile.rect.x1 >> 5);
                assert_eq!(tile.rect.z0 >> 5, tile.rect.z1 >> 5);
                assert_eq!(tile.is_last_in_cell, i + 1 == tiles.len());
                covered_count += tile.rect.count();
                // Exact remaining count invariant: `remaining_in_cell` is the disjoint union of tiles[i+1..].
                let rem_count: i64 = tile.remaining_in_cell.iter().flatten().map(Rect::count).sum();
                let tail_count: i64 = tiles[i + 1..].iter().map(|t| t.rect.count()).sum();
                assert_eq!(rem_count, tail_count, "radius {radius} tile {i} remainder mismatch");
            }
            assert_eq!(covered_count, rect.count());
        }

        // Exact point-set coverage & disjointness on r=400 (65×65).
        let rect = build_cells(1, 400)[0].generation;
        let tiles = partition(rect);
        let mut seen: FxHashSet<ChunkPos> = FxHashSet::default();
        for (i, tile) in tiles.iter().enumerate() {
            for pos in tile.rect.positions() {
                assert!(rect.contains(pos));
                assert!(seen.insert(pos), "duplicate chunk {pos:?} in tile {i}");
            }
            for future in &tiles[i + 1..] {
                for pos in future.rect.positions() {
                    assert!(
                        tile.remaining_in_cell.iter().flatten().any(|r| r.contains(pos)),
                        "future chunk {pos:?} missing from remaining_in_cell at tile {i}"
                    );
                }
            }
        }
        assert_eq!(seen.len() as i64, rect.count());
    }

    #[test]
    fn evict_outside_split_drops_entries_while_retaining_deco_claims() {
        let cache = GenCache::new(0, false);
        let near = ChunkPos::new(0, 0);
        let mid = ChunkPos::new(20, 0);
        let far = ChunkPos::new(80, 0);
        for pos in [near, mid, far] {
            cache.entry(pos);
            assert!(cache.claim_decoration(pos));
            cache.finish_decoration(pos);
        }
        let evicted = cache.evict_outside_split(
            |p| p.x <= STREAM_ENTRY_CACHE_MARGIN,
            |p| p.x <= PHASE_ORDERED_CACHE_MARGIN,
        );
        assert_eq!(evicted, 2);
        assert_eq!(cache.entry_count(), 1);
        assert!(!cache.claim_decoration(near), "near claim kept");
        assert!(!cache.claim_decoration(mid), "mid claim kept even though entry was evicted");
        assert!(cache.claim_decoration(far), "far claim evicted");
    }

    #[test]
    fn streamed_multi_tile_export_matches_single_pass_and_is_deterministic() {
        let tmp = TempBank::new("stream-parity");
        let rect = Rect { x0: 0, x1: 8, z0: 9, z1: 17 }; // 9×9 = 81 chunks
        let cell = Cell {
            index: 0,
            col: 0,
            row: 0,
            center: (0, 0),
            play: rect,
            generation: rect,
        };
        let run = |name: &str, threshold_dim: i32, tile_dim: i32, threads: usize| -> (PathBuf, ExportMetrics) {
            let out = tmp.0.join(name);
            let metrics = export_cells_with_tile_dims(
                Args {
                    seed: 20_260_930,
                    cells: 1,
                    out: out.clone(),
                    datapack: vec![],
                    threads,
                    pregen_radius: 96,
                },
                std::slice::from_ref(&cell),
                threshold_dim,
                tile_dim,
            )
            .unwrap();
            (out, metrics)
        };
        let (single_dir, single_m) = run("single", STREAM_THRESHOLD_MAX_DIM, STREAM_TILE_DIM, 1);
        let (stream_a, stream_a_m) = run("stream-a", 4, 4, 2);
        let (stream_b, stream_b_m) = run("stream-b", 4, 4, 2);

        assert_eq!(single_m.tiles_run, 1);
        assert_eq!(stream_a_m.tiles_run, 9);
        assert_eq!(stream_b_m.tiles_run, 9);
        // Resident map never holds the entire 81-chunk cell at once when tiled at 4×4 (max context 8×8 = 64).
        assert!(
            stream_a_m.peak_resident_chunks <= 64 && stream_a_m.peak_resident_chunks < 81,
            "expected bounded resident chunks, got {}",
            stream_a_m.peak_resident_chunks
        );

        let mut single_files = RegionCache::new(single_dir.join("dimensions/minecraft/overworld/region"));
        let mut stream_files = RegionCache::new(stream_a.join("dimensions/minecraft/overworld/region"));
        let mut scratch = ReadScratch::new();
        let mut read = |files: &mut RegionCache, pos: ChunkPos| {
            let file = files.get_or_open((pos.x >> 5, pos.z >> 5), false).unwrap().unwrap();
            let bytes = file.read_chunk(pos, &mut scratch).unwrap().unwrap();
            mc_nbt::read_named(bytes).unwrap().1
        };
        for pos in rect.positions() {
            let actual = read(&mut stream_files, pos);
            let expected = read(&mut single_files, pos);
            assert_eq!(actual.get_str("status"), Some("minecraft:full"), "{pos:?}");
            assert!(actual.get("sections") == expected.get("sections"), "sections/light differ at {pos:?}");
            assert_eq!(actual.get("isLightOn"), expected.get("isLightOn"), "{pos:?}");
            if pos.x > rect.x0 && pos.x < rect.x1 && pos.z > rect.z0 && pos.z < rect.z1 {
                if let Some(lists) = actual.get_list("PostProcessing") {
                    for sec in lists.iter() {
                        if let mc_nbt::Tag::List(marks) = sec {
                            assert!(marks.is_empty(), "interior {pos:?} still had PostProcessing marks");
                        }
                    }
                }
            }
        }

        // Determinism: two streamed runs produce byte-identical `.mca` files (region + entities).
        for sub in ["region", "entities"] {
            let dir_a = stream_a.join("dimensions/minecraft/overworld").join(sub);
            let dir_b = stream_b.join("dimensions/minecraft/overworld").join(sub);
            let mut names_a: Vec<_> = std::fs::read_dir(&dir_a)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            let mut names_b: Vec<_> = std::fs::read_dir(&dir_b)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names_a.sort();
            names_b.sort();
            assert_eq!(names_a, names_b, "{sub} file list differs");
            for name in names_a {
                assert_eq!(
                    std::fs::read(dir_a.join(&name)).unwrap(),
                    std::fs::read(dir_b.join(&name)).unwrap(),
                    "{sub}/{name:?} bytes differ across deterministic runs"
                );
            }
        }
    }

    /// Multi-region (`r=400` -> `65×65 = 4,225` chunks across `3×3` `32×32` region tiles)
    /// regression test: verifies 100% `minecraft:full`, bounded `pool.cache` and `resident`,
    /// valid cross-tile lighting, and byte-identical determinism across two runs.
    /// Run with: `cargo test --release --locked -p beichen-world --lib pregen::tests::streamed_r400 -- --ignored --nocapture`
    #[test]
    #[ignore = "worldgen-heavy: run with --release --ignored"]
    fn streamed_r400_multi_region_is_verified_deterministic_and_bounded() {
        let tmp = TempBank::new("stream-r400");
        let cells = build_cells(1, 400);
        assert_eq!(cells[0].generation.count(), 65 * 65);
        let run = |name: &str| -> (PathBuf, ExportMetrics) {
            let out = tmp.0.join(name);
            let metrics = export_cells_with_tile_dims(
                Args {
                    seed: 20_260_930,
                    cells: 1,
                    out: out.clone(),
                    datapack: vec![],
                    threads: 4,
                    pregen_radius: 400,
                },
                &cells,
                STREAM_THRESHOLD_MAX_DIM,
                STREAM_TILE_DIM,
            )
            .unwrap();
            (out, metrics)
        };
        let (dir_a, metrics_a) = run("run-a");
        let (dir_b, metrics_b) = run("run-b");

        assert_eq!(metrics_a.tiles_run, 25);
        assert_eq!(metrics_b.tiles_run, 25);
        // `resident` is bounded by one 16×16 tile + ±2 light context (`20×20 = 400`), far below 4,225.
        assert!(
            metrics_a.peak_resident_chunks <= 20 * 20,
            "resident exceeded one tile + light context: {}",
            metrics_a.peak_resident_chunks
        );
        // `pool.cache` entries and hot cores stay strictly bounded (well below untiled 87×87 = 7,569).
        assert!(
            metrics_a.peak_cache_entries < 4225,
            "pool.cache entries were not bounded by tile eviction: {}",
            metrics_a.peak_cache_entries
        );
        assert!(
            metrics_a.peak_hot_cores < 1200,
            "pool.cache hot cores were not bounded by tile packing: {}",
            metrics_a.peak_hot_cores
        );

        // Verify cross-tile boundary chunks (`x = -1, 0, 31, 32` and `z = -1, 0, 31, 32`) have `isLightOn == 1`,
        // and all interior cross-tile boundaries (`|x| < 32 && |z| < 32`) have empty `PostProcessing` lists.
        let mut reg = RegionCache::new(dir_a.join("dimensions/minecraft/overworld/region"));
        let mut scratch = ReadScratch::new();
        for &bx in &[-1, 0, 31, 32] {
            for &bz in &[-1, 0, 31, 32] {
                let pos = ChunkPos::new(bx, bz);
                let file = reg.get_or_open((pos.x >> 5, pos.z >> 5), false).unwrap().unwrap();
                let bytes = file.read_chunk(pos, &mut scratch).unwrap().unwrap();
                let (_, tag) = mc_nbt::read_named(bytes).unwrap();
                assert_eq!(tag.get_str("status"), Some("minecraft:full"), "{pos:?}");
                assert_eq!(tag.get_byte("isLightOn"), Some(1), "missing light on boundary {pos:?}");
                if bx > -32 && bx < 32 && bz > -32 && bz < 32 {
                    if let Some(lists) = tag.get_list("PostProcessing") {
                        for sec in lists.iter() {
                            if let mc_nbt::Tag::List(marks) = sec {
                                assert!(marks.is_empty(), "interior cross-tile boundary {pos:?} still had PostProcessing marks");
                            }
                        }
                    }
                }
            }
        }

        // Byte-identical `.mca` determinism across both runs (terrain + entities).
        for sub in ["region", "entities"] {
            let sub_a = dir_a.join("dimensions/minecraft/overworld").join(sub);
            let sub_b = dir_b.join("dimensions/minecraft/overworld").join(sub);
            let mut names_a: Vec<_> = std::fs::read_dir(&sub_a)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            let mut names_b: Vec<_> = std::fs::read_dir(&sub_b)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names_a.sort();
            names_b.sort();
            assert_eq!(names_a, names_b, "{sub} file list differs");
            for name in names_a {
                assert_eq!(
                    std::fs::read(sub_a.join(&name)).unwrap(),
                    std::fs::read(sub_b.join(&name)).unwrap(),
                    "{sub}/{name:?} bytes differ across runs"
                );
            }
        }
    }

    #[test]
    fn pregen_interior_chunks_settle_post_processing_and_load_directly_full() {
        let tmp = TempBank::new("postprocess-direct-full");
        let rect = Rect { x0: -2, x1: 2, z0: -2, z1: 2 }; // 5×5 = 25 chunks (3×3 = 9 interior)
        let cell = Cell {
            index: 0,
            col: 0,
            row: 0,
            center: (0, 0),
            play: rect,
            generation: rect,
        };
        let out = tmp.0.join("bank");
        export_cells(
            Args {
                seed: 20_260_930,
                cells: 1,
                out: out.clone(),
                datapack: vec![],
                threads: 2,
                pregen_radius: 16,
            },
            std::slice::from_ref(&cell),
        )
        .unwrap();

        let overworld = out.join("dimensions/minecraft/overworld");
        let mut store = ChunkStore::open(&overworld, HeightRange::OVERWORLD).unwrap();
        let mut reg = RegionCache::new(overworld.join("region"));
        let mut scratch = ReadScratch::new();
        let mut world = World::tombstone(overworld.clone(), HeightRange::OVERWORLD, true);

        let mut interior_checked = 0usize;
        for pos in rect.positions() {
            let file = reg.get_or_open((pos.x >> 5, pos.z >> 5), false).unwrap().unwrap();
            let bytes = file.read_chunk(pos, &mut scratch).unwrap().unwrap();
            let (_, tag) = mc_nbt::read_named(bytes).unwrap();
            assert_eq!(tag.get_str("status"), Some("minecraft:full"), "{pos:?}");
            assert_eq!(tag.get_byte("isLightOn"), Some(1), "{pos:?}");

            let chunk = store.load(pos).unwrap().expect("chunk present on disk");
            assert!(chunk.light_correct, "light_correct must be true at {pos:?}");

            let is_interior = pos.x > rect.x0 && pos.x < rect.x1 && pos.z > rect.z0 && pos.z < rect.z1;
            if is_interior {
                interior_checked += 1;
                assert!(
                    !chunk.has_post_processing(),
                    "pregenerated interior chunk {pos:?} must have empty PostProcessing"
                );
                if let Some(lists) = tag.get_list("PostProcessing") {
                    for sec in lists.iter() {
                        if let mc_nbt::Tag::List(marks) = sec {
                            assert!(marks.is_empty(), "NBT PostProcessing not empty at {pos:?}");
                        }
                    }
                }
                let ready = world.on_io_resp(crate::chunkio::IoResp::Loaded {
                    pos,
                    chunk: Some(chunk),
                    error: None,
                    sky_top: None,
                });
                assert_eq!(ready.len(), 1, "expected immediate ReadyChunk at {pos:?}");
                assert!(ready[0].promoted, "interior chunk {pos:?} should promote immediately");
                assert_eq!(
                    world.chunk(pos).expect("installed").status,
                    crate::state::ChunkStatus::Full,
                    "interior chunk {pos:?} must install directly as ChunkStatus::Full"
                );
                assert!(world.is_sendable(pos), "interior chunk {pos:?} must be immediately sendable");
                assert_eq!(
                    world.promote_backlog_len(),
                    0,
                    "interior chunk {pos:?} must not enter post_process_pending"
                );
            }
        }
        assert_eq!(interior_checked, 9);
    }

    #[test]
    fn settle_and_relight_preserves_scheduled_ticks_from_post_processing() {
        let tmp = TempBank::new("postprocess-ticks");
        let mut store = ChunkStore::open(&tmp.0, HeightRange::OVERWORLD).unwrap();
        std::fs::create_dir(store.region_dir()).unwrap();
        let behaviors = pregen_behaviors();

        let rect = Rect { x0: -1, x1: 1, z0: -1, z1: 1 };
        let mut resident: FxHashMap<ChunkPos, Chunk> = FxHashMap::default();
        let mut requested: FxHashSet<ChunkPos> = FxHashSet::default();
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        let water = state_from_name_and_props("minecraft:water", &[("level", "0")]).unwrap();
        for pos in rect.positions() {
            let mut c = Chunk::new(pos, HeightRange::OVERWORLD);
            // Solid floor at y=63 so water at y=64 spreads horizontally and schedules fluid ticks.
            for lx in 0..16 {
                for lz in 0..16 {
                    c.set_block(BlockPos::new(pos.x * 16 + lx, 63, pos.z * 16 + lz), stone);
                }
            }
            if pos == ChunkPos::new(0, 0) {
                let bp = BlockPos::new(8, 64, 8);
                c.set_block(bp, water);
                c.mark_post_processing(bp);
                // Existing worldgen tick must be preserved alongside replay-scheduled ticks.
                c.block_ticks.push(mc_world::chunk::SavedTick {
                    name: "minecraft:oak_leaves".to_string(),
                    pos: BlockPos::new(1, 70, 1),
                    delay: 1,
                    priority: 0,
                    extra: None,
                });
            }
            resident.insert(pos, c);
            requested.insert(pos);
        }

        let outcome = settle_and_relight(
            &mut resident,
            &mut store,
            &requested,
            rect,
            20_260_930,
            &behaviors,
        )
        .unwrap();
        assert_eq!(outcome.replayed, 1);
        assert!(outcome.save_positions.contains(&ChunkPos::new(0, 0)));

        let center = &resident[&ChunkPos::new(0, 0)];
        assert!(!center.has_post_processing(), "center chunk marks must be cleared");
        assert!(center.light_correct, "center chunk must be lit");
        assert!(
            center.block_ticks.iter().any(|t| t.name == "minecraft:oak_leaves" && t.pos == BlockPos::new(1, 70, 1)),
            "pre-existing worldgen block ticks must be preserved"
        );
        assert!(
            !center.fluid_ticks.is_empty(),
            "water post-processing replay should schedule and persist fluid ticks"
        );
        // Water source at (8, 64, 8) should have spread to at least one horizontal neighbor.
        assert_eq!(center.get_block(BlockPos::new(9, 64, 8)).block().name(), "minecraft:water");
    }
}
