//! `ExplorationMapFunction.run` (`ExplorationMapFunction`)
//! for a trader's trade or loot chest: `ServerLevel.findNearestMapStructure` from the loot origin,
//! `MapItem.create` at the structure, `MapItem.renderBiomePreviewMap` and
//! `MapItemSavedData.addTargetDecoration`.
//!
//! The biome preview reads loaded chunks first and falls back to the level's
//! `ChunkGenerator::uncached_noise_biome` for unloaded chunks (matching vanilla's
//! `Level.getUncachedNoiseBiome`), so distant treasure/explorer maps immediately show
//! water stripes and shoreline outlines even before the area is visited.
//!
//! For loot chests (`AsyncLootExplorer`), structure location and the 128×128 biome
//! preview run off the tick thread on a bounded background worker pool so opening a
//! shipwreck/ruin chest never stalls the tick thread; [`drain_completed`] applies the
//! finished map centre, pixels, structure references, and target decoration on the tick
//! thread as soon as the worker completes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use beichen_world::chunkgen::LocatorHandle;
use beichen_world::items_nbt;
use mc_data::item::Item;
use mc_data::math::{BlockPos, ChunkPos};
use mc_loot::{ExplorationMap, ExplorerMaps};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, MapDecorationEntry};
use rustc_hash::FxHashMap;

use super::decoration::{self, MapDecorationType};
use super::locate;
use super::render::{Brightness, COLOR_BROWN, COLOR_ORANGE, NONE, packed, same_dimension};
use beichen_state::level::LevelId;

/// Where an exploration map is being generated, controlling Paper's
/// `environment.treasure-maps.find-already-discovered` override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplorerMapSource {
    LootTable,
    VillagerTrade,
}

fn resolve_skip_existing(
    server: &beichen_state::ServerState,
    level: LevelId,
    source: ExplorerMapSource,
    spec_skip: bool,
) -> bool {
    let pw = &server.level_knobs(level).paper_world;
    match source {
        ExplorerMapSource::LootTable => {
            match pw.treasure_maps_find_already_discovered_loot_tables {
                Some(true) => false,
                Some(false) => true,
                None => spec_skip,
            }
        }
        ExplorerMapSource::VillagerTrade => {
            if pw.treasure_maps_find_already_discovered_villager_trade {
                false
            } else {
                spec_skip
            }
        }
    }
}

/// Snap a world coordinate onto vanilla's `MapItemSavedData.createFresh` grid centre.
#[inline]
fn snap_map_center(origin_x: f64, origin_z: f64, scale: u8) -> (i32, i32) {
    let size = 128 * (1 << scale);
    let area_x = ((origin_x + 64.0) / size as f64).floor() as i32;
    let area_z = ((origin_z + 64.0) / size as f64).floor() as i32;
    (area_x * size + size / 2 - 64, area_z * size + size / 2 - 64)
}

/// The loot origin of one trader (`LootContextParams.ORIGIN`): the server, the trader's
/// level and position. Answers that trader's explorer-map modifiers synchronously.
pub struct TraderExplorer<'a> {
    pub server: &'a mut beichen_state::ServerState,
    pub level: LevelId,
    pub origin: [f64; 3],
    pub source: ExplorerMapSource,
}

impl ExplorerMaps for TraderExplorer<'_> {
    fn explorer_map(&mut self, spec: &ExplorationMap, item: Item) -> Option<ItemStack> {
        // `BlockPos.containing(lootPos)` (`ExplorationMapFunction`).
        let from = BlockPos {
            x: self.origin[0].floor() as i32,
            y: self.origin[1].floor() as i32,
            z: self.origin[2].floor() as i32,
        };
        let decoration: &'static MapDecorationType = decoration::by_name(&spec.decoration)?;
        let skip_existing = resolve_skip_existing(self.server, self.level, self.source, spec.skip_existing);
        let located = {
            let level = &self.server.worlds().levels[self.level.0 as usize];
            let generator = level.world.generator.as_ref()?;
            locate::find_nearest_map_structure(
                generator,
                &|chunk, structure| level.world.structure_referenced(chunk, structure),
                from,
                &spec.destination,
                spec.search_radius,
                skip_existing,
            )?
        };
        // `StructureManager.addReference` for every start the search referenced (`ChunkGenerator`).
        let level = &mut self.server.worlds_mut().levels[self.level.0 as usize];
        for (structure, chunk) in &located.references {
            level.world.add_structure_reference(*chunk, structure);
        }
        let at = located.pos;
        // `MapItem.create(level, x, z, zoom, true, true)` (`ExplorationMapFunction`).
        let id = super::create(
            self.server,
            self.level,
            at.x as f64,
            at.z as f64,
            spec.zoom,
            true,
            true,
        );
        // `MapItem.renderBiomePreviewMap(level, map)`.
        render_biome_preview(self.server, self.level, id);
        // `MapItemSavedData.addTargetDecoration(map, pos, "+", type)`.
        let mut patch = DataComponentPatch::default();
        patch.set(mc_data::components::MAP_ID, DataComponent::MapId(id));
        add_target_decoration(&mut patch, at, decoration);
        Some(ItemStack { item, count: 1, patch })
    }
}

/// Non-blocking loot-chest explorer map generator: allocates `MapId` and returns the
/// valid explorer/treasure map stack immediately (<1 ms on the tick thread) while
/// offloading `findNearestMapStructure` and the 128×128 biome preview onto a bounded
/// background worker pool. Completed results are applied by [`drain_completed`].
pub struct AsyncLootExplorer<'a> {
    pub server: &'a mut beichen_state::ServerState,
    pub level: LevelId,
    pub origin: [f64; 3],
}

impl ExplorerMaps for AsyncLootExplorer<'_> {
    fn explorer_map(&mut self, spec: &ExplorationMap, item: Item) -> Option<ItemStack> {
        let from = BlockPos {
            x: self.origin[0].floor() as i32,
            y: self.origin[1].floor() as i32,
            z: self.origin[2].floor() as i32,
        };
        let decoration: &'static MapDecorationType = decoration::by_name(&spec.decoration)?;
        let skip_existing = resolve_skip_existing(
            self.server,
            self.level,
            ExplorerMapSource::LootTable,
            spec.skip_existing,
        );
        let (server_dir, locator, sea_level, ref_snapshot) = {
            let worlds = self.server.worlds();
            let server_dir = worlds.levels[0].world.dir.clone();
            let level = &worlds.levels[self.level.0 as usize];
            let generator = level.world.generator.as_ref()?;
            if generator.is_flat() {
                return None;
            }
            let locator = generator.locator();
            let sea_level = level.spec.sea_level;
            let ref_snapshot = if skip_existing {
                Some(level.world.structure_ref_snapshot())
            } else {
                None
            };
            (server_dir, locator, sea_level, ref_snapshot)
        };
        // Allocate the MapId immediately so the loot chest receives a valid map stack
        // on the opening tick without blocking on structure search or 128×128 noise.
        let id = super::create(
            self.server,
            self.level,
            from.x as f64,
            from.z as f64,
            spec.zoom,
            true,
            true,
        );
        let job = ExplorerMapJob {
            server_dir,
            level: self.level,
            origin_block: from,
            map_id: id,
            locator,
            destination: spec.destination.clone(),
            search_radius: spec.search_radius,
            skip_existing,
            ref_snapshot,
            zoom: spec.zoom,
            sea_level,
            decoration,
        };
        explorer_worker().submit(job);

        let mut patch = DataComponentPatch::default();
        patch.set(mc_data::components::MAP_ID, DataComponent::MapId(id));
        Some(ItemStack { item, count: 1, patch })
    }
}

struct ExplorerMapJob {
    server_dir: PathBuf,
    level: LevelId,
    origin_block: BlockPos,
    map_id: i32,
    locator: LocatorHandle,
    destination: String,
    search_radius: i32,
    skip_existing: bool,
    ref_snapshot: Option<(FxHashMap<ChunkPos, Vec<String>>, PathBuf, mc_world::chunk::HeightRange)>,
    zoom: u8,
    sea_level: i32,
    decoration: &'static MapDecorationType,
}

struct CompletedExplorerPayload {
    at: BlockPos,
    x_center: i32,
    z_center: i32,
    decoration: &'static MapDecorationType,
    colors: Vec<u8>,
    references: Vec<(String, ChunkPos)>,
}

struct CompletedExplorerMap {
    server_dir: PathBuf,
    level: LevelId,
    origin_block: BlockPos,
    map_id: i32,
    payload: Option<CompletedExplorerPayload>,
}

const MAX_QUEUED_JOBS: usize = 128;
const WORKER_THREADS: usize = 2;

static PENDING_COMPLETED: AtomicUsize = AtomicUsize::new(0);
static IN_FLIGHT_JOBS: AtomicUsize = AtomicUsize::new(0);

struct ExplorerMapWorker {
    tx: mpsc::SyncSender<ExplorerMapJob>,
    completed: Arc<Mutex<Vec<CompletedExplorerMap>>>,
    done_cv: Arc<(Mutex<()>, Condvar)>,
}

impl ExplorerMapWorker {
    fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel::<ExplorerMapJob>(MAX_QUEUED_JOBS);
        let rx = Arc::new(Mutex::new(rx));
        let completed = Arc::new(Mutex::new(Vec::<CompletedExplorerMap>::new()));
        let done_cv = Arc::new((Mutex::new(()), Condvar::new()));
        for idx in 0..WORKER_THREADS {
            let rx = Arc::clone(&rx);
            let completed = Arc::clone(&completed);
            let done_cv = Arc::clone(&done_cv);
            let _ = std::thread::Builder::new()
                .name(format!("explorer-map-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                            match guard.recv() {
                                Ok(j) => j,
                                Err(_) => break,
                            }
                        };
                        let result = run_explorer_job(job);
                        {
                            let mut q = completed.lock().unwrap_or_else(|e| e.into_inner());
                            q.push(result);
                            PENDING_COMPLETED.fetch_add(1, Ordering::Release);
                        }
                        IN_FLIGHT_JOBS.fetch_sub(1, Ordering::AcqRel);
                        let (lk, cv) = &*done_cv;
                        let _g = lk.lock().unwrap_or_else(|e| e.into_inner());
                        cv.notify_all();
                    }
                });
        }
        Self { tx, completed, done_cv }
    }

    fn submit(&self, job: ExplorerMapJob) {
        IN_FLIGHT_JOBS.fetch_add(1, Ordering::AcqRel);
        if let Err(err) = self.tx.try_send(job) {
            IN_FLIGHT_JOBS.fetch_sub(1, Ordering::AcqRel);
            tracing::warn!("explorer-map worker queue full; skipping async preview: {err}");
        }
    }
}

fn explorer_worker() -> &'static ExplorerMapWorker {
    static WORKER: OnceLock<ExplorerMapWorker> = OnceLock::new();
    WORKER.get_or_init(ExplorerMapWorker::new)
}

fn run_explorer_job(job: ExplorerMapJob) -> CompletedExplorerMap {
    let referenced = |chunk: ChunkPos, structure: &str| -> bool {
        let Some((recorded, dir, range)) = job.ref_snapshot.as_ref() else {
            return false;
        };
        if recorded
            .get(&chunk)
            .is_some_and(|ids| ids.iter().any(|id| id == structure))
        {
            return true;
        }
        match mc_world::ChunkStore::open(dir, *range) {
            Ok(mut store) => store
                .load(chunk)
                .ok()
                .flatten()
                .is_some_and(|c| c.structure_references(structure) > 0),
            Err(_) => false,
        }
    };
    let located = locate::find_nearest_map_structure_with_locator(
        &job.locator,
        &referenced,
        job.origin_block,
        &job.destination,
        job.search_radius,
        job.skip_existing,
    );
    let payload = located.map(|loc| {
        let at = loc.pos;
        let (x_center, z_center) = snap_map_center(at.x as f64, at.z as f64, job.zoom);
        let colors = compute_biome_preview_colors_unloaded(
            &job.locator,
            1i32 << job.zoom,
            x_center,
            z_center,
            job.sea_level,
        );
        CompletedExplorerPayload {
            at,
            x_center,
            z_center,
            decoration: job.decoration,
            colors,
            references: loc.references,
        }
    });
    CompletedExplorerMap {
        server_dir: job.server_dir,
        level: job.level,
        origin_block: job.origin_block,
        map_id: job.map_id,
        payload,
    }
}

/// Number of explorer-map jobs currently executing or awaiting tick-thread drain.
#[inline]
pub fn pending_count() -> usize {
    IN_FLIGHT_JOBS.load(Ordering::Acquire) + PENDING_COMPLETED.load(Ordering::Acquire)
}

/// Drain any completed background explorer-map jobs belonging to `server`.
/// O(1) lock-free atomic check when no completions are queued.
pub fn drain_completed(server: &mut beichen_state::ServerState) -> usize {
    if PENDING_COMPLETED.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let worker = explorer_worker();
    let server_dir = server.worlds().levels[0].world.dir.clone();
    let ready: Vec<CompletedExplorerMap> = {
        let mut q = worker.completed.lock().unwrap_or_else(|e| e.into_inner());
        let mut mine = Vec::new();
        let mut i = 0;
        while i < q.len() {
            if q[i].server_dir == server_dir {
                mine.push(q.swap_remove(i));
            } else {
                i += 1;
            }
        }
        if !mine.is_empty() {
            PENDING_COMPLETED.fetch_sub(mine.len(), Ordering::AcqRel);
        }
        mine
    };
    if ready.is_empty() {
        return 0;
    }
    let count = ready.len();
    for item in ready {
        let Some(payload) = item.payload else { continue };
        let li = item.level.0 as usize;
        if li >= server.worlds().levels.len() {
            continue;
        }
        let game_time = {
            let level = &mut server.worlds_mut().levels[li];
            for (structure, chunk) in &payload.references {
                level.world.add_structure_reference(*chunk, structure);
            }
            level.world_ticks.game_time()
        };
        {
            let (core, worlds, _, _) = server.state_split_mut();
            let dir = &worlds.levels[0].world.dir;
            if let Some(data) = core.maps.data_mut(dir, item.map_id) {
                data.recenter_and_clear(payload.x_center, payload.z_center);
                for mz in 1..127 {
                    for mx in 1..127 {
                        let c = payload.colors[(mx + mz * 128) as usize];
                        if c != 0 {
                            data.set_color(mx, mz, c);
                        }
                    }
                }
                data.add_decoration(
                    payload.decoration,
                    "+",
                    payload.at.x as f64,
                    payload.at.z as f64,
                    180.0,
                    None,
                    Some(game_time),
                );
                data.mark_dirty();
                data.set_decorations_dirty();
            }
        }
        // Patch `MAP_DECORATIONS` onto the matching map stack in the originating
        // container block entity or any online player's inventory/cursor so the
        // target icon also persists across server restarts.
        patch_stack_decorations(
            server,
            item.level,
            item.origin_block,
            item.map_id,
            payload.at,
            payload.decoration,
        );
    }
    count
}

/// Block until all in-flight explorer-map jobs for `server` finish (or `timeout`
/// elapses) and drain their results. Intended for deterministic tests and shutdown.
pub fn wait_for_pending(server: &mut beichen_state::ServerState, timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    let mut drained = drain_completed(server);
    let worker = explorer_worker();
    while IN_FLIGHT_JOBS.load(Ordering::Acquire) > 0 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let rem = deadline - now;
        let (lk, cv) = &*worker.done_cv;
        let guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        if IN_FLIGHT_JOBS.load(Ordering::Acquire) == 0 {
            break;
        }
        let _ = cv.wait_timeout(guard, rem.min(Duration::from_millis(20)));
        drained += drain_completed(server);
    }
    drained + drain_completed(server)
}

fn stack_has_map_id(stack: &ItemStack, map_id: i32) -> bool {
    !stack.is_empty()
        && matches!(
            stack.patch.get(mc_data::components::MAP_ID),
            Some(DataComponent::MapId(id)) if *id == map_id
        )
}

fn patch_stack_decorations(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    origin_block: BlockPos,
    map_id: i32,
    at: BlockPos,
    decoration: &'static MapDecorationType,
) {
    // 1. Check originating container block entity (if still holding the map).
    let li = level.0 as usize;
    if li < server.worlds().levels.len() {
        let block_name = server.worlds().levels[li].world.block_state(origin_block).block().name();
        if let Some(size) = crate::chest_loot::container_size(block_name)
            && let Some(mut be) = server.worlds().levels[li].world.block_entity(origin_block).cloned()
        {
            let mut slots = items_nbt::items_from_be(&be, size);
            let mut changed = false;
            for stack in &mut slots {
                if stack_has_map_id(stack, map_id) {
                    add_target_decoration(&mut stack.patch, at, decoration);
                    changed = true;
                }
            }
            if changed {
                be.insert("Items", mc_nbt::Tag::List(items_nbt::items_to_be(&slots)));
                server.worlds_mut().levels[li].world.set_block_entity(origin_block, be);
            }
        }
    }
    // 2. Check online players' inventories and carried cursor.
    let mut dirty_players: Vec<i32> = Vec::new();
    for (&pid, p) in server.players_mut().players.iter_mut() {
        let mut changed = false;
        for slot in &mut p.inventory.slots {
            if let Some(stack) = slot.0.as_mut()
                && stack_has_map_id(stack, map_id)
            {
                add_target_decoration(&mut stack.patch, at, decoration);
                changed = true;
            }
        }
        if let Some(stack) = p.inventory.carried.0.as_mut()
            && stack_has_map_id(stack, map_id)
        {
            add_target_decoration(&mut stack.patch, at, decoration);
            changed = true;
        }
        if changed {
            dirty_players.push(pid);
        }
    }
    for pid in dirty_players {
        crate::inventory::broadcast_open_menu(server, pid);
    }
}

/// `MapItemSavedData.addTargetDecoration` (`MapItemSavedData`, 26.3): only
/// `withDecoration("+", entry)` on the `map_decorations` component. 26.2 also wrote the
/// `map_color` component from the type's colour; 26.3 sets no map colour here.
fn add_target_decoration(patch: &mut DataComponentPatch, at: BlockPos, ty: &MapDecorationType) {
    let entry = MapDecorationEntry {
        type_id: decoration::registry_id(ty),
        x: at.x as f64,
        z: at.z as f64,
        rotation: 180.0,
    };
    let mut decorations = match patch.get(mc_data::components::MAP_DECORATIONS) {
        Some(DataComponent::MapDecorations(list)) => list.clone(),
        _ => Vec::new(),
    };
    match decorations.iter_mut().find(|(key, _)| key == "+") {
        Some(slot) => slot.1 = entry,
        None => decorations.push(("+".to_string(), entry)),
    }
    patch.set(mc_data::components::MAP_DECORATIONS, DataComponent::MapDecorations(decorations));
}

/// Convert the 128×128 `watery` mask into packed map color bytes (row-major `mx + mz * 128`).
fn render_watery_mask_to_colors(watery: &[bool]) -> Vec<u8> {
    let mut colors = vec![0u8; 128 * 128];
    let watery_at = |x: i32, z: i32| watery[(z * 128 + x) as usize];
    for mx in 1..127 {
        for mz in 1..127 {
            // `waterCount`: the watery neighbours of `(mx, mz)` (`MapItem`).
            let mut water_count = 0;
            for dx in -1..2 {
                for dz in -1..2 {
                    if (dx != 0 || dz != 0) && watery_at(mx + dx, mz + dz) {
                        water_count += 1;
                    }
                }
            }
            let mut brightness = Brightness::Lowest;
            let mut new_color = NONE;
            if watery_at(mx, mz) {
                new_color = COLOR_ORANGE;
                if water_count > 7 && mz % 2 == 0 {
                    // `Mth.sin(mz + 0.0F) * 7.0F`, truncated like the Java `(int)` cast.
                    let wave = (mx + (mth_sin(mz as f32) * 7.0) as i32) / 8 % 5;
                    match wave {
                        0 | 4 => brightness = Brightness::Low,
                        1 | 3 => brightness = Brightness::Normal,
                        2 => brightness = Brightness::High,
                        _ => {}
                    }
                } else if water_count > 7 {
                    new_color = NONE;
                } else if water_count > 5 {
                    brightness = Brightness::Normal;
                } else if water_count > 3 {
                    brightness = Brightness::Low;
                } else if water_count > 1 {
                    brightness = Brightness::Low;
                }
            } else if water_count > 0 {
                new_color = COLOR_BROWN;
                brightness = if water_count > 3 { Brightness::Normal } else { Brightness::Lowest };
            }
            if new_color != NONE {
                colors[(mx + mz * 128) as usize] = packed(new_color, brightness);
            }
        }
    }
    colors
}

/// Off-thread 128×128 biome preview computation using a single `BiomeProbe` lock and
/// row + column quart-coordinate memoization (4× fewer noise samples at zoom 1).
fn compute_biome_preview_colors_unloaded(
    locator: &LocatorHandle,
    scale: i32,
    center_x: i32,
    center_z: i32,
    sea_level: i32,
) -> Vec<u8> {
    let mut watery = vec![false; 128 * 128];
    let Some(watery_biomes) =
        mc_data::tags::sorted("minecraft:worldgen/biome", "minecraft:water_on_map_outlines")
    else {
        return vec![0u8; 128 * 128];
    };
    let start_x = center_x / scale - 64;
    let start_z = center_z / scale - 64;
    let qy = sea_level >> 2;
    locator.with_biome_probe_ref(|probe, flat_biome| {
        if let Some(fb) = flat_biome {
            let is_w = watery_biomes.binary_search(&fb).is_ok();
            if is_w {
                watery.fill(true);
            }
            return;
        }
        let Some(probe) = probe else { return };
        let mut prev_qz: Option<i32> = None;
        let mut prev_row = [false; 128];
        for row in 0..128 {
            let wz = (start_z + row) * scale;
            let qz = wz >> 2;
            let dst = &mut watery[(row * 128) as usize..((row + 1) * 128) as usize];
            if prev_qz == Some(qz) {
                dst.copy_from_slice(&prev_row);
                continue;
            }
            let mut last_qx: Option<(i32, bool)> = None;
            for column in 0..128 {
                let wx = (start_x + column) * scale;
                let qx = wx >> 2;
                let lw = if let Some((lx, val)) = last_qx
                    && lx == qx
                {
                    val
                } else {
                    let biome = probe.uncached_noise_biome(qx, qy, qz);
                    let val = watery_biomes.binary_search(&biome).is_ok();
                    last_qx = Some((qx, val));
                    val
                };
                prev_row[column as usize] = lw;
                dst[column as usize] = lw;
            }
            prev_qz = Some(qz);
        }
    });
    render_watery_mask_to_colors(&watery)
}

/// `MapItem.renderBiomePreviewMap` (`MapItem`): the water outline and shore of
/// the 128×128 area the map shows, from the biomes of `level` (falling back to
/// `ChunkGenerator::uncached_noise_biome` for unloaded chunks).
pub fn render_biome_preview(server: &mut beichen_state::ServerState, level: LevelId, map_id: i32) {
    let (scale, center_x, center_z, dimension) = match super::data(server, map_id) {
        Some(d) => (1i32 << d.scale, d.x_center, d.z_center, d.dimension.clone()),
        None => return,
    };
    // `level.dimension() == data.dimension` (`MapItem`).
    if !same_dimension(&dimension, &server.worlds().levels[level.0 as usize].dimension) {
        return;
    }
    // `isBiomeWatery[row * 128 + column] = biome.is(BiomeTags.WATER_ON_MAP_OUTLINES)`
    // (`MapItem`, 26.3), sampled at `biomeSampleY = level.getSeaLevel()` with
    // `pos = ((startX + column) * scale, biomeSampleY, (startZ + row) * scale)`.
    let sea_level = server.worlds().levels[level.0 as usize].spec.sea_level;
    let start_x = center_x / scale - 64;
    let start_z = center_z / scale - 64;
    let mut watery = vec![false; 128 * 128];
    if let Some(watery_biomes) =
        mc_data::tags::sorted("minecraft:worldgen/biome", "minecraft:water_on_map_outlines")
    {
        let world = &server.worlds().levels[level.0 as usize].world;
        let locator = world.generator.as_ref().map(|g| g.locator());
        let qy = sea_level >> 2;
        let mut fill_with_probe =
            |probe: Option<&mc_worldgen::chunkgen::driver::BiomeProbe>, flat_biome: Option<u16>| {
                let mut prev_unloaded_qz: Option<i32> = None;
                let mut prev_unloaded_row = [None::<bool>; 128];
                for row in 0..128 {
                    let wz = (start_z + row) * scale;
                    let qz = wz >> 2;
                    let reuse_row = prev_unloaded_qz == Some(qz);
                    if !reuse_row {
                        prev_unloaded_row = [None; 128];
                        prev_unloaded_qz = Some(qz);
                    }
                    let mut last_unloaded: Option<(i32, bool)> = None;
                    for column in 0..128 {
                        let wx = (start_x + column) * scale;
                        let pos = BlockPos { x: wx, y: sea_level, z: wz };
                        let is_watery = if let Some(biome) = world.biome_at(pos) {
                            watery_biomes.binary_search(&biome).is_ok()
                        } else if let Some(fb) = flat_biome {
                            watery_biomes.binary_search(&fb).is_ok()
                        } else if let Some(probe) = probe {
                            if let Some(cached) = prev_unloaded_row[column as usize] {
                                cached
                            } else {
                                let qx = wx >> 2;
                                let lw = if let Some((lx, lw)) = last_unloaded
                                    && lx == qx
                                {
                                    lw
                                } else {
                                    let biome = probe.uncached_noise_biome(qx, qy, qz);
                                    let lw = watery_biomes.binary_search(&biome).is_ok();
                                    last_unloaded = Some((qx, lw));
                                    lw
                                };
                                prev_unloaded_row[column as usize] = Some(lw);
                                lw
                            }
                        } else {
                            false
                        };
                        watery[(row * 128 + column) as usize] = is_watery;
                    }
                }
            };
        if let Some(loc) = locator.as_ref() {
            loc.with_biome_probe_ref(|probe, flat| fill_with_probe(probe, flat));
        } else {
            fill_with_probe(None, None);
        }
    }
    let colors = render_watery_mask_to_colors(&watery);
    let Some(data) = super::data_mut(server, map_id) else { return };
    for mx in 1..127 {
        for mz in 1..127 {
            let c = colors[(mx + mz * 128) as usize];
            if c != 0 {
                data.set_color(mx, mz, c);
            }
        }
    }
}

/// `Mth.sin(float)` (`Mth`): `SIN[(int)(value * 10430.378F) & 65535]`. The worldgen
/// port's table is read at the centre of the index's bucket, so the index is the Java one.
fn mth_sin(value: f32) -> f32 {
    let index = (value * 10430.378_f32) as i32 & 65535;
    mc_worldgen::mth::sin((index as f64 + 0.5) / 10430.378_350_470_453)
}
