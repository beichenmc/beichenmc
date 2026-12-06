//! `PoiManager` — port of `poi`
//! (`PoiManager`, `PoiSection`, `PoiRecord`, `PoiTypes`) plus the
//! `SectionStorage` slice it stands on: per-chunk `poi/r.x.z.mca` region
//! persistence with the vanilla codec
//! (`{"DataVersion": int, "Sections": {"<y>": {"Valid": byte,
//! "Records": [{"pos": [I; x,y,z], "type": "minecraft:<poi>",
//! "free_tickets": int}]}}}` — verified against a vanilla 26.1.2 world's
//! `poi/r.0.0.mca`).
//!
//! Vanilla reaches the manager in three ways and this port keeps all three:
//! 1. block writes (`ServerLevel.updatePOIOnBlockStateChange` →
//!    [`PoiManager::on_block_state_change`]),
//! 2. chunk loads (`SerializableChunkData.read` →
//!    [`PoiManager::check_consistency_with_blocks`], the section rescan),
//! 3. periodic dirty-chunk writes (`SectionStorage.tick` →
//!    [`PoiManager::tick`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use indexmap::IndexMap;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::{AnvilError, RegionFile};
use rustc_hash::FxHashMap;

/// Sections resident in every level's [`PoiManager`] together (`storage` entries, empty ones included). Written by the
/// managers as they install and forget sections, read by the generator's maintenance log through
/// [`resident_sections_total`]. A gauge only: correctness never reads it.
static RESIDENT_SECTIONS: AtomicI64 = AtomicI64::new(0);

/// Sections resident across every level's POI store (see `RESIDENT_SECTIONS`).
pub fn resident_sections_total() -> u64 {
    RESIDENT_SECTIONS.load(Ordering::Relaxed).max(0) as u64
}

/// `PoiManager.MAX_VILLAGE_DISTANCE`.
pub const MAX_VILLAGE_DISTANCE: i32 = 6;
/// `PoiManager.VILLAGE_SECTION_SIZE`.
pub const VILLAGE_SECTION_SIZE: i32 = 1;

/// One `PoiType` registry entry (`PoiTypes.register` arguments).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoiTypeDef {
    pub name: &'static str,
    pub max_tickets: i32,
    pub valid_range: i32,
}

/// `PoiTypes.bootstrap` order (`PoiTypes`).
pub const POI_TYPES: &[PoiTypeDef] = &[
    PoiTypeDef { name: "minecraft:armorer", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:butcher", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:cartographer", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:cleric", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:farmer", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:fisherman", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:fletcher", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:leatherworker", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:librarian", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:mason", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:shepherd", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:toolsmith", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:weaponsmith", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:home", max_tickets: 1, valid_range: 1 },
    PoiTypeDef { name: "minecraft:meeting", max_tickets: 32, valid_range: 6 },
    PoiTypeDef { name: "minecraft:beehive", max_tickets: 0, valid_range: 1 },
    PoiTypeDef { name: "minecraft:bee_nest", max_tickets: 0, valid_range: 1 },
    PoiTypeDef { name: "minecraft:nether_portal", max_tickets: 0, valid_range: 1 },
    PoiTypeDef { name: "minecraft:lodestone", max_tickets: 0, valid_range: 1 },
    PoiTypeDef { name: "minecraft:test_instance", max_tickets: 0, valid_range: 1 },
    PoiTypeDef { name: "minecraft:lightning_rod", max_tickets: 0, valid_range: 1 },
];

/// `PoiTypes` registry lookup by full name.
pub fn poi_type(name: &str) -> Option<&'static PoiTypeDef> {
    POI_TYPES.iter().find(|t| t.name == name)
}

/// `PoiTypeTags.ACQUIRABLE_JOB_SITE`.
pub fn is_acquirable_job_site(name: &str) -> bool {
    matches!(
        name,
        "minecraft:armorer"
            | "minecraft:butcher"
            | "minecraft:cartographer"
            | "minecraft:cleric"
            | "minecraft:farmer"
            | "minecraft:fisherman"
            | "minecraft:fletcher"
            | "minecraft:leatherworker"
            | "minecraft:librarian"
            | "minecraft:mason"
            | "minecraft:shepherd"
            | "minecraft:toolsmith"
            | "minecraft:weaponsmith"
    )
}

/// `PoiTypeTags.VILLAGE` = `#acquirable_job_site` + `home` + `meeting`.
pub fn is_village(name: &str) -> bool {
    is_acquirable_job_site(name) || name == "minecraft:home" || name == "minecraft:meeting"
}

/// `PoiTypes.forState` (`PoiTypes`) — the block-state → POI type
/// map (bed HEAD halves, cauldron family and the lightning-rod oxidation
/// family expand per `PoiTypes.BEDS`/`CAULDRONS`/`LIGHTNING_RODS`).
pub fn for_state(state: BlockState) -> Option<&'static PoiTypeDef> {
    let name = state.block().name();
    match name {
        "minecraft:blast_furnace" => poi_type("minecraft:armorer"),
        "minecraft:smoker" => poi_type("minecraft:butcher"),
        "minecraft:cartography_table" => poi_type("minecraft:cartographer"),
        "minecraft:brewing_stand" => poi_type("minecraft:cleric"),
        "minecraft:composter" => poi_type("minecraft:farmer"),
        "minecraft:barrel" => poi_type("minecraft:fisherman"),
        "minecraft:fletching_table" => poi_type("minecraft:fletcher"),
        "minecraft:cauldron"
        | "minecraft:lava_cauldron"
        | "minecraft:water_cauldron"
        | "minecraft:powder_snow_cauldron" => poi_type("minecraft:leatherworker"),
        "minecraft:lectern" => poi_type("minecraft:librarian"),
        "minecraft:stonecutter" => poi_type("minecraft:mason"),
        "minecraft:loom" => poi_type("minecraft:shepherd"),
        "minecraft:smithing_table" => poi_type("minecraft:toolsmith"),
        "minecraft:grindstone" => poi_type("minecraft:weaponsmith"),
        "minecraft:bell" => poi_type("minecraft:meeting"),
        "minecraft:beehive" => poi_type("minecraft:beehive"),
        "minecraft:bee_nest" => poi_type("minecraft:bee_nest"),
        "minecraft:nether_portal" => poi_type("minecraft:nether_portal"),
        "minecraft:lodestone" => poi_type("minecraft:lodestone"),
        "minecraft:test_instance_block" => poi_type("minecraft:test_instance"),
        "minecraft:lightning_rod"
        | "minecraft:exposed_lightning_rod"
        | "minecraft:weathered_lightning_rod"
        | "minecraft:oxidized_lightning_rod"
        | "minecraft:waxed_lightning_rod"
        | "minecraft:waxed_exposed_lightning_rod"
        | "minecraft:waxed_weathered_lightning_rod"
        | "minecraft:waxed_oxidized_lightning_rod" => poi_type("minecraft:lightning_rod"),
        // Beds: HEAD part only (`PoiTypes.BEDS`).
        "minecraft:white_bed"
        | "minecraft:orange_bed"
        | "minecraft:magenta_bed"
        | "minecraft:light_blue_bed"
        | "minecraft:yellow_bed"
        | "minecraft:lime_bed"
        | "minecraft:pink_bed"
        | "minecraft:gray_bed"
        | "minecraft:light_gray_bed"
        | "minecraft:cyan_bed"
        | "minecraft:purple_bed"
        | "minecraft:blue_bed"
        | "minecraft:brown_bed"
        | "minecraft:green_bed"
        | "minecraft:red_bed"
        | "minecraft:black_bed" => {
            if state.property("part") == Some("head") {
                poi_type("minecraft:home")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `PoiTypes.hasPoi` — used by the section-level `maybeHas` gate.
pub fn has_poi(state: u16) -> bool {
    for_state(BlockState(state)).is_some()
}

/// `PoiManager.Occupancy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Occupancy {
    HasSpace,
    IsOccupied,
    Any,
}

impl Occupancy {
    fn test(self, r: &PoiRecord) -> bool {
        match self {
            Occupancy::HasSpace => r.has_space(),
            Occupancy::IsOccupied => r.is_occupied(),
            Occupancy::Any => true,
        }
    }
}

/// `SectionPos.sectionRelativePos` (`SectionPos`).
#[inline]
pub fn section_relative_pos(pos: BlockPos) -> u16 {
    let x = pos.x & 15;
    let y = pos.y & 15;
    let z = pos.z & 15;
    ((x << 8 | z << 4 | y) & 0xFFFF) as u16
}

/// `SectionPos.asLong` (`light::engine::sec_node`).
pub use mc_world::light::engine::{sec_node, sec_x, sec_y, sec_z};

/// One POI (`PoiRecord`).
#[derive(Clone, Debug)]
pub struct PoiRecord {
    pub pos: BlockPos,
    pub ty: &'static PoiTypeDef,
    pub free_tickets: i32,
}

impl PoiRecord {
    fn new(pos: BlockPos, ty: &'static PoiTypeDef, free_tickets: i32) -> Self {
        Self { pos, ty, free_tickets }
    }
    /// `PoiRecord.hasSpace`.
    pub fn has_space(&self) -> bool {
        self.free_tickets > 0
    }
    /// `PoiRecord.isOccupied`.
    pub fn is_occupied(&self) -> bool {
        self.free_tickets != self.ty.max_tickets
    }
    fn acquire_ticket(&mut self) -> bool {
        if self.free_tickets <= 0 {
            return false;
        }
        self.free_tickets -= 1;
        true
    }
    fn release_ticket(&mut self) -> bool {
        if self.free_tickets >= self.ty.max_tickets {
            return false;
        }
        self.free_tickets += 1;
        true
    }
}

/// One `PoiSection` — the records of a 16³ section of a chunk, keyed by
/// `sectionRelativePos`. Iteration is insertion-ordered (`IndexMap`); vanilla
/// iterates a `Short2ObjectOpenHashMap` whose order is hash-dependent, and
/// every caller either sorts by distance or takes the first match, so
/// insertion order is the deterministic equivalent.
#[derive(Clone, Debug, Default)]
pub struct PoiSection {
    /// `Valid` — cleared sections get rescanned by `refresh`.
    pub valid: bool,
    records: IndexMap<u16, PoiRecord>,
}

impl PoiSection {
    pub fn new(valid: bool) -> Self {
        Self { valid, records: IndexMap::new() }
    }

    pub fn records(&self) -> impl Iterator<Item = &PoiRecord> {
        self.records.values()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// `PoiSection.add` — returns whether the record was inserted.
    pub fn add(&mut self, pos: BlockPos, ty: &'static PoiTypeDef) -> bool {
        let key = section_relative_pos(pos);
        if let Some(old) = self.records.get(&key) {
            if old.ty == ty {
                return false;
            }
            tracing::warn!("POI data mismatch: already registered at {pos:?} ({:?} vs {})", old.ty.name, ty.name);
        }
        self.records.insert(key, PoiRecord::new(pos, ty, ty.max_tickets));
        true
    }

    /// `PoiSection.remove`.
    pub fn remove(&mut self, pos: BlockPos) -> bool {
        let key = section_relative_pos(pos);
        self.records.shift_remove(&key).is_some()
    }

    /// `PoiSection.release`.
    pub fn release(&mut self, pos: BlockPos) -> bool {
        let key = section_relative_pos(pos);
        match self.records.get_mut(&key) {
            Some(r) => r.release_ticket(),
            None => false,
        }
    }

    pub fn get(&self, pos: BlockPos) -> Option<&PoiRecord> {
        self.records.get(&section_relative_pos(pos))
    }

    pub fn get_mut(&mut self, pos: BlockPos) -> Option<&mut PoiRecord> {
        self.records.get_mut(&section_relative_pos(pos))
    }

    /// `PoiSection.refresh` (`PoiSection`) — rebuild from a
    /// freshly scanned block section. Existing records keep their tickets;
    /// positions that no longer carry a POI are dropped.
    fn refresh(&mut self, found: impl Iterator<Item = (BlockPos, &'static PoiTypeDef)>) {
        let old: Vec<(u16, PoiRecord)> = self.records.drain(..).collect();
        self.valid = true;
        for (pos, ty) in found {
            let key = section_relative_pos(pos);
            let record = match old.iter().find(|(k, _)| *k == key) {
                Some((_, r)) => r.clone(),
                None => PoiRecord::new(pos, ty, ty.max_tickets),
            };
            if let Some(prev) = self.records.get(&key)
                && prev.ty == record.ty
            {
                continue;
            }
            self.records.insert(key, record);
        }
    }
}

/// Region-dir resolution, mirroring `ChunkIo::region_dir` for the 26.1 world
/// layout (`.vanilla/worlds` oracle: `<root>/dimensions/minecraft/overworld/poi`
/// for the overworld, `<level dir>/poi` for sub-dimensions).
fn poi_dir(world_dir: &Path) -> PathBuf {
    let candidates = [
        world_dir.join("poi"),
        world_dir.join("dimensions").join("minecraft").join("overworld").join("poi"),
        world_dir.to_path_buf(),
    ];
    candidates
        .iter()
        .find(|d| {
            d.is_dir()
                && std::fs::read_dir(d)
                    .map(|mut r| {
                        r.any(|e| {
                            e.map(|e| e.file_name().to_string_lossy().ends_with(".mca"))
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false)
        })
        .cloned()
        .unwrap_or_else(|| world_dir.join("poi"))
}

/// Decode one chunk's POI sections from an open region file (`SectionStorage.tryRead`). A missing or
/// corrupt entry reads as no sections. The boolean distinguishes a successful empty read from a failed
/// one: failed sections stay invalid until a world-block rescan rebuilds them, so a portal search cannot
/// mistake an I/O/decoding failure for "this chunk has no portals".
fn read_sections(rf: &mut RegionFile, cp: ChunkPos) -> (FxHashMap<i32, PoiSection>, bool) {
    let mut sections: FxHashMap<i32, PoiSection> = FxHashMap::default();
    let mut failed = false;
    let mut scratch = mc_world::ReadScratch::new();
    match rf.read_chunk(cp, &mut scratch) {
        Ok(Some(bytes)) => match mc_nbt::read_named(bytes) {
            Ok((_name, tag)) => {
                if let Some(sections_tag) = tag.get_compound("Sections") {
                    for (y_name, value) in sections_tag.iter() {
                        let Ok(y) = y_name.parse::<i32>() else { continue };
                        let Some(sec_tag) = value.as_compound() else { continue };
                        let valid = sec_tag.get_byte("Valid").map(|b| b != 0).unwrap_or(false);
                        let mut section = PoiSection::new(valid);
                        if let Some(records) = sec_tag.get_list("Records") {
                            for entry in records.iter() {
                                let Some(rec) = entry.as_compound() else { continue };
                                let Some(pos_arr) = rec.get_int_array("pos") else { continue };
                                if pos_arr.len() < 3 {
                                    continue;
                                }
                                let pos = BlockPos::new(pos_arr[0], pos_arr[1], pos_arr[2]);
                                let Some(name) = rec.get_str("type") else { continue };
                                let Some(ty) = poi_type(name) else {
                                    tracing::warn!("unknown poi type {name} at {pos:?}");
                                    continue;
                                };
                                let free = rec.get_int("free_tickets").unwrap_or(0);
                                let key = section_relative_pos(pos);
                                section.records.insert(key, PoiRecord::new(pos, ty, free));
                            }
                        }
                        sections.insert(y, section);
                    }
                }
            }
            Err(e) => {
                failed = true;
                tracing::warn!("poi chunk {cp:?} parse error: {e}");
            }
        },
        Ok(None) => {}
        Err(e) => {
            failed = true;
            tracing::warn!("poi chunk {cp:?} read error: {e}");
        }
    }
    (sections, failed)
}

/// Read one chunk's POI sections on the fs-writer thread, opening the region read-only. A missing region is
/// no data, like vanilla's non-fatal `reportChunkLoadFailure`; every other open failure is a failed read.
fn read_region_sections(dir: &Path, cp: ChunkPos) -> (FxHashMap<i32, PoiSection>, bool) {
    let path = dir.join(format!("r.{}.{}.mca", cp.x >> 5, cp.z >> 5));
    match RegionFile::open(&path, dir, false) {
        Ok(mut rf) => read_sections(&mut rf, cp),
        Err(e) => match &e {
            AnvilError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => (FxHashMap::default(), false),
            _ => {
                tracing::warn!("poi region {path:?} open for read: {e}");
                (FxHashMap::default(), true)
            }
        },
    }
}

/// The reply to one prefetch: the chunk's key, its decoded sections and whether the read failed, sent
/// to the tick thread on drop. A read that panics on the fs-writer unwinds through this guard, which still
/// sends a failed reply, so the chunk install queue does not wait forever (M1: a corrupt region must not wedge
/// chunk installs). The failed sections remain invalid until a world-block rescan rebuilds them.
struct PrefetchReply {
    tx: crossbeam_channel::Sender<(i64, FxHashMap<i32, PoiSection>, bool)>,
    chunk_key: i64,
    sections: Option<(FxHashMap<i32, PoiSection>, bool)>,
}

impl Drop for PrefetchReply {
    fn drop(&mut self) {
        let (sections, failed) = self.sections.take().unwrap_or_else(|| {
            tracing::error!(chunk = ?unpack_chunk(self.chunk_key), "poi prefetch read did not finish; the chunk installs unready");
            (FxHashMap::default(), true)
        });
        let _ = self.tx.send((self.chunk_key, sections, failed));
    }
}

/// One prefetch on the fs-writer: `read` decodes the chunk's POI sections, and the reply goes back through [`PrefetchReply`].
fn prefetch_job(
    dir: &Path,
    cp: ChunkPos,
    chunk_key: i64,
    tx: crossbeam_channel::Sender<(i64, FxHashMap<i32, PoiSection>, bool)>,
    read: impl FnOnce(&Path, ChunkPos) -> (FxHashMap<i32, PoiSection>, bool),
) {
    let mut reply = PrefetchReply { tx, chunk_key, sections: None };
    reply.sections = Some(read(dir, cp));
}

// ---------------------------------------------------------------------------
// `PoiManager.DistanceTracker` — the incremental section distance tracker
// ---------------------------------------------------------------------------
//
// Vanilla port of three classes, compressed into what `PoiManager` uses of
// them:
// - `LeveledPriorityQueue` (`lighting/LeveledPriorityQueue`) — one FIFO
//   bucket per level, `firstQueuedLevel` monotone scan.
// - `DynamicGraphMinFixedPoint` (`lighting/DynamicGraphMinFixedPoint`) —
//   the re-propagation machinery: nodes whose stored level disagrees with the
//   level their neighbors now imply are enqueued, and `runUpdates` settles
//   them level-order-first so decreases propagate before increases.
// - `SectionTracker` (`server/level/SectionTracker`) — the 26-neighbor
//   section grid (±1 per axis simultaneously, so the distances are Chebyshev
//   in section space, NOT Manhattan).
//
// `source_level` answers `SectionTracker.getLevelFromSource` — 0 for a
// village-center section, 7 (`levels`' default) otherwise — and borrows the
// POI storage, so it is threaded as a parameter instead of a field (the
// tracker and the storage are both fields of `PoiManager`).

/// The graph's `SOURCE` sentinel node (`DynamicGraphMinFixedPoint.SOURCE`).
const SOURCE_NODE: i64 = i64::MAX;
/// `computedLevels`' `defaultReturnValue` — "this node is not enqueued".
const NO_COMPUTED_LEVEL: u8 = 255;

/// `SectionPos.offset(node, dx, dy, dz)` — the packed neighbor key, unpacked
/// and repacked because the fields of the packing border each other.
#[inline]
fn sec_offset(node: i64, dx: i32, dy: i32, dz: i32) -> i64 {
    sec_node(sec_x(node) + dx, sec_y(node) + dy, sec_z(node) + dz)
}

/// `LeveledPriorityQueue` (`LeveledPriorityQueue`) — `levelCount` FIFO
/// buckets; removal takes the lowest non-empty level.
struct LeveledPriorityQueue {
    /// One insertion-ordered set per level (`LongLinkedOpenHashSet`).
    queues: Vec<indexmap::IndexSet<i64>>,
    first_queued_level: usize,
}

impl LeveledPriorityQueue {
    fn new(level_count: usize) -> Self {
        Self {
            queues: (0..level_count).map(|_| indexmap::IndexSet::new()).collect(),
            first_queued_level: level_count,
        }
    }

    fn remove_first(&mut self) -> i64 {
        let queue = &mut self.queues[self.first_queued_level];
        let result = queue
            .shift_remove_index(0)
            .expect("removeFirstLong on an empty level bucket");
        if queue.is_empty() {
            let level_count = self.queues.len();
            self.check_first_queued_level(level_count);
        }
        result
    }

    fn is_empty(&self) -> bool {
        self.first_queued_level >= self.queues.len()
    }

    fn dequeue(&mut self, node: i64, key: usize, upper_bound: usize) {
        let queue = &mut self.queues[key];
        queue.shift_remove(&node);
        if queue.is_empty() && self.first_queued_level == key {
            self.check_first_queued_level(upper_bound);
        }
    }

    fn enqueue(&mut self, node: i64, key: usize) {
        self.queues[key].insert(node);
        if self.first_queued_level > key {
            self.first_queued_level = key;
        }
    }

    /// `checkFirstQueuedLevel` — rescan upward from the old level, capped by
    /// `upper_bound` (the empty-queue sentinel).
    fn check_first_queued_level(&mut self, upper_bound: usize) {
        let old = self.first_queued_level;
        self.first_queued_level = upper_bound.min(self.queues.len());
        let scan_end = upper_bound.min(self.queues.len());
        for i in (old + 1)..scan_end {
            if !self.queues[i].is_empty() {
                self.first_queued_level = i;
                break;
            }
        }
    }
}

/// `PoiManager.DistanceTracker` — `SectionTracker extends
/// DynamicGraphMinFixedPoint` with `levelCount = 7` (`PoiManager` inner
/// class): `levels` defaults to 7, entries level > 6 (`MAX_VILLAGE_DISTANCE`)
/// are dropped, so a section further than 6 sections (Chebyshev) from any
/// occupied village POI reads 7.
pub struct VillageDistanceTracker {
    /// `levelCount` is fixed at 7 by the constructor (`super(7, 16, 256)`).
    priority_queue: LeveledPriorityQueue,
    /// `computedLevels` — pending recomputations, 255 = not enqueued.
    computed_levels: FxHashMap<i64, u8>,
    /// `levels` — the settled per-section distances; default 7.
    levels: FxHashMap<i64, u8>,
}

const LEVEL_COUNT: i32 = 7;

impl VillageDistanceTracker {
    pub fn new() -> Self {
        Self {
            priority_queue: LeveledPriorityQueue::new(LEVEL_COUNT as usize),
            computed_levels: FxHashMap::default(),
            levels: FxHashMap::default(),
        }
    }

    fn calculate_priority(&self, level: i32, computed_level: i32) -> usize {
        level.min(computed_level).min(LEVEL_COUNT - 1) as usize
    }

    /// `DistanceTracker.getLevel` (`levels.get(node)`, default 7).
    pub fn get_level(&self, node: i64) -> i32 {
        self.levels.get(&node).copied().unwrap_or(LEVEL_COUNT as u8) as i32
    }

    /// `DistanceTracker.setLevel` — entries above `MAX_VILLAGE_DISTANCE` (6)
    /// are dropped rather than stored.
    fn set_level(&mut self, node: i64, level: i32) {
        if level > MAX_VILLAGE_DISTANCE {
            self.levels.remove(&node);
        } else {
            self.levels.insert(node, level as u8);
        }
    }

    /// `SectionTracker.computeLevelFromNeighbor` — the SOURCE edge reads the
    /// node's own source level; every other neighbor contributes its level + 1.
    fn compute_level_from_neighbor(&self, from: i64, to: i64, from_level: i32, source_level: &dyn Fn(i64) -> i32) -> i32 {
        if from == SOURCE_NODE {
            source_level(to)
        } else {
            from_level + 1
        }
    }

    /// `SectionTracker.getComputedLevel` — the minimum over the 3³ neighborhood,
    /// the node itself mapped to SOURCE so its own source-ness contributes.
    fn get_computed_level(
        &self,
        node: i64,
        known_parent: i64,
        known_level_from_parent: i32,
        source_level: &dyn Fn(i64) -> i32,
    ) -> i32 {
        let mut computed_level = known_level_from_parent;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let mut neighbor = sec_offset(node, dx, dy, dz);
                    if neighbor == node {
                        neighbor = SOURCE_NODE;
                    }
                    if neighbor != known_parent {
                        let cost_from_neighbor = self.compute_level_from_neighbor(
                            neighbor,
                            node,
                            self.get_level(neighbor),
                            source_level,
                        );
                        if computed_level > cost_from_neighbor {
                            computed_level = cost_from_neighbor;
                        }
                        if computed_level == 0 {
                            return computed_level;
                        }
                    }
                }
            }
        }
        computed_level
    }

    /// `DynamicGraphMinFixedPoint.checkEdge` (the private worker).
    #[allow(clippy::too_many_arguments)]
    fn check_edge_inner(
        &mut self,
        from: i64,
        to: i64,
        new_level_from: i32,
        level_to: i32,
        old_computed_level: i32,
        only_decreased: bool,
        source_level: &dyn Fn(i64) -> i32,
    ) {
        if to == SOURCE_NODE {
            return;
        }
        let new_level_from = new_level_from.clamp(0, LEVEL_COUNT - 1);
        let level_to = level_to.clamp(0, LEVEL_COUNT - 1);
        let was_consistent = old_computed_level == NO_COMPUTED_LEVEL as i32;
        let old_computed_level = if was_consistent { level_to } else { old_computed_level };
        let new_computed_level = if only_decreased {
            old_computed_level.min(new_level_from)
        } else {
            self.get_computed_level(to, from, new_level_from, source_level)
                .clamp(0, LEVEL_COUNT - 1)
        };
        let old_priority = self.calculate_priority(level_to, old_computed_level);
        if level_to != new_computed_level {
            let new_priority = self.calculate_priority(level_to, new_computed_level);
            if old_priority != new_priority && !was_consistent {
                self.priority_queue.dequeue(to, old_priority, new_priority);
            }
            self.priority_queue.enqueue(to, new_priority);
            self.computed_levels.insert(to, new_computed_level as u8);
        } else if !was_consistent {
            self.priority_queue.dequeue(to, old_priority, LEVEL_COUNT as usize);
            self.computed_levels.remove(&to);
        }
    }

    /// `DynamicGraphMinFixedPoint.checkEdge` (the public one).
    fn check_edge(&mut self, from: i64, to: i64, new_level_from: i32, only_decreased: bool, source_level: &dyn Fn(i64) -> i32) {
        let level = self.get_level(to);
        let computed = self.computed_levels.get(&to).copied().unwrap_or(NO_COMPUTED_LEVEL) as i32;
        self.check_edge_inner(from, to, new_level_from, level, computed, only_decreased, source_level);
    }

    /// `DynamicGraphMinFixedPoint.checkNeighbor`.
    fn check_neighbor(&mut self, from: i64, to: i64, level: i32, only_decreased: bool, source_level: &dyn Fn(i64) -> i32) {
        let stored_old_computed_level = self.computed_levels.get(&to).copied().unwrap_or(NO_COMPUTED_LEVEL) as i32;
        let level_from = self
            .compute_level_from_neighbor(from, to, level, source_level)
            .clamp(0, LEVEL_COUNT - 1);
        if only_decreased {
            let level_to = self.get_level(to);
            self.check_edge_inner(from, to, level_from, level_to, stored_old_computed_level, true, source_level);
        } else {
            let was_consistent = stored_old_computed_level == NO_COMPUTED_LEVEL as i32;
            let old_computed_level = if was_consistent {
                self.get_level(to).clamp(0, LEVEL_COUNT - 1)
            } else {
                stored_old_computed_level
            };
            if level_from == old_computed_level {
                let level_to = if was_consistent { old_computed_level } else { self.get_level(to) };
                self.check_edge_inner(from, to, LEVEL_COUNT - 1, level_to, stored_old_computed_level, false, source_level);
            }
        }
    }

    /// `SectionTracker.checkNeighborsAfterUpdate` — re-check the 3³
    /// neighborhood (the node itself excluded).
    fn check_neighbors_after_update(&mut self, node: i64, level: i32, only_decrease: bool, source_level: &dyn Fn(i64) -> i32) {
        if !only_decrease || level < LEVEL_COUNT - 2 {
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let neighbor = sec_offset(node, dx, dy, dz);
                        if neighbor != node {
                            self.check_neighbor(node, neighbor, level, only_decrease, source_level);
                        }
                    }
                }
            }
        }
    }

    /// `SectionTracker.update` — the entry point `PoiManager.setDirty`/
    /// `onSectionLoad` use: `newLevelFrom` is the node's own source level,
    /// `onlyDecreased` is always false there.
    pub fn update(&mut self, node: i64, new_level_from: i32, only_decreased: bool, source_level: &dyn Fn(i64) -> i32) {
        self.check_edge(SOURCE_NODE, node, new_level_from, only_decreased, source_level);
    }

    /// `DynamicGraphMinFixedPoint.runUpdates` — settle enqueued nodes
    /// lowest-level-first. Returns the remaining budget, like vanilla.
    fn run_updates(&mut self, mut count: usize, source_level: &dyn Fn(i64) -> i32) -> usize {
        if self.priority_queue.is_empty() {
            return count;
        }
        while !self.priority_queue.is_empty() && count > 0 {
            count -= 1;
            let node = self.priority_queue.remove_first();
            let level = self.get_level(node).clamp(0, LEVEL_COUNT - 1);
            let computed_level = self.computed_levels.remove(&node).unwrap_or(NO_COMPUTED_LEVEL) as i32;
            if computed_level < level {
                self.set_level(node, computed_level);
                self.check_neighbors_after_update(node, computed_level, true, source_level);
            } else if computed_level > level {
                self.set_level(node, LEVEL_COUNT - 1);
                if computed_level != LEVEL_COUNT - 1 {
                    self.priority_queue.enqueue(node, self.calculate_priority(LEVEL_COUNT - 1, computed_level));
                    self.computed_levels.insert(node, computed_level as u8);
                }
                self.check_neighbors_after_update(node, level, false, source_level);
            }
        }
        count
    }

    /// `DistanceTracker.runAllUpdates` (`runUpdates(Integer.MAX_VALUE)`).
    pub fn run_all_updates(&mut self, source_level: &dyn Fn(i64) -> i32) {
        self.run_updates(usize::MAX, source_level);
    }

    /// Nodes the propagation currently holds (debug/testing).
    pub fn tracked_nodes(&self) -> usize {
        self.levels.len()
    }
}

/// `RegionFileStorage.MAX_CACHE_SIZE` (`RegionFileStorage`), shared
/// with chunk region storage so POI reads cannot retain an unbounded FD set.
const REGION_FILE_CAP: usize = mc_world::RegionCache::CAP;

/// Completion replies retired in one housekeeping/access pass even when no
/// write was enqueued since the last pass. A generous floor keeps a burst
/// from stalling the read gate while still bounding one tick's retirement
/// work (`SectionStorage`).
const COMPLETED_WRITES_PER_TICK: usize = 256;

/// Drops after the region handle, even if the fs-writer catches a panic in the job.
struct RegionWriteReply {
    tx: crossbeam_channel::Sender<(i32, i32)>,
    region: (i32, i32),
}

impl Drop for RegionWriteReply {
    fn drop(&mut self) {
        let _ = self.tx.send(self.region);
    }
}

/// `PoiManager` + the `SectionStorage` state it owns.
pub struct PoiManager {
    /// `world_dir/poi` (see [`poi_dir`]).
    dir: PathBuf,
    /// Open region files, oldest → newest access. `RegionFileStorage.cache`
    /// evicts the least-recently-used handle at the cap
    /// (`RegionFileStorage`).
    files: IndexMap<(i32, i32), RegionFile>,
    /// Queued or running writes per region. A first-touch read waits its turn on the fs-writer
    /// while any write to that region is pending.
    pending_regions: FxHashMap<(i32, i32), usize>,
    /// Writes enqueued whose completion has not been retired yet. Retirement
    /// clears at least this many replies per pass, so sustained production
    /// above the floor cannot grow the channel without bound.
    unretired_writes: usize,
    written_tx: crossbeam_channel::Sender<(i32, i32)>,
    written_rx: crossbeam_channel::Receiver<(i32, i32)>,
    /// `storage` — section node → loaded section (`None` = loaded, no data).
    storage: FxHashMap<i64, Option<PoiSection>>,
    /// `loadedChunks` — chunk keys whose sections were read from disk.
    loaded_chunks: rustc_hash::FxHashSet<i64>,
    /// `dirtyChunks` (LinkedOpenHashSet — insertion order preserved).
    dirty: indexmap::IndexSet<i64>,
    /// `levelHeightAccessor.getMinSectionY()/getMaxSectionY()`.
    pub min_section: i32,
    pub max_section: i32,
    /// Chunks whose POI read is queued on the fs-writer (`request_chunk`) and not yet installed.
    requested: rustc_hash::FxHashSet<i64>,
    /// Chunks whose square readiness is settled for [`Self::ensure_loaded_and_valid`]: POI resident, no invalid
    /// section, and the world-chunk load vanilla runs for an absent or invalid section has landed (or the chunk is not
    /// stored). A ready square is one set lookup per chunk. Cleared on [`Self::unload_chunk`].
    gate_ready: rustc_hash::FxHashSet<i64>,
    /// `PoiManager.loadedChunks` (`PoiManager`): chunks the readiness gate already looked at, so each is
    /// asked to load once per server lifetime, like vanilla's never-cleared set. A probed chunk is asked again only
    /// while one of its sections is INVALID (a failed read).
    gate_probed: rustc_hash::FxHashSet<i64>,
    /// Chunks with a gate probe in flight in this residency ([`crate::state::World::request_stored_load`]). Cleared on
    /// [`Self::unload_chunk`].
    gate_pending: rustc_hash::FxHashSet<i64>,
    /// The fs-writer answers each prefetch here; `poll_prefetched` installs them on the tick thread.
    prefetched_tx: crossbeam_channel::Sender<(i64, FxHashMap<i32, PoiSection>, bool)>,
    prefetched_rx: crossbeam_channel::Receiver<(i64, FxHashMap<i32, PoiSection>, bool)>,
    /// Workstations added by block writes, drained by the villager notification hook.
    pub job_site_added: Vec<BlockPos>,
    /// Regions confirmed absent on disk (`ErrorKind::NotFound`) with no queued
    /// write, so fresh-world `/pregen` chunks skip `open(ENOENT)` on the tick thread.
    missing_regions: rustc_hash::FxHashSet<(i32, i32)>,
    /// `PoiManager.distanceTracker` — the incremental section distance graph
    /// fed by `setDirty`/`onSectionLoad` and read by `sections_to_village`.
    village_tracker: VillageDistanceTracker,
}

impl Drop for PoiManager {
    fn drop(&mut self) {
        RESIDENT_SECTIONS.fetch_sub(self.storage.len() as i64, Ordering::Relaxed);
    }
}

impl PoiManager {
    pub fn new(world_dir: &Path, range: HeightRange) -> Self {
        let dir = poi_dir(world_dir);
        let _ = std::fs::create_dir_all(&dir);
        let (prefetched_tx, prefetched_rx) = crossbeam_channel::unbounded();
        let (written_tx, written_rx) = crossbeam_channel::unbounded();
        Self {
            dir,
            files: IndexMap::new(),
            pending_regions: FxHashMap::default(),
            unretired_writes: 0,
            written_tx,
            written_rx,
            storage: FxHashMap::default(),
            loaded_chunks: rustc_hash::FxHashSet::default(),
            dirty: indexmap::IndexSet::new(),
            min_section: range.min_section(),
            max_section: range.min_section() + range.section_count() as i32 - 1,
            requested: rustc_hash::FxHashSet::default(),
            gate_ready: rustc_hash::FxHashSet::default(),
            gate_probed: rustc_hash::FxHashSet::default(),
            gate_pending: rustc_hash::FxHashSet::default(),
            prefetched_tx,
            prefetched_rx,
            job_site_added: Vec::new(),
            missing_regions: rustc_hash::FxHashSet::default(),
            village_tracker: VillageDistanceTracker::new(),
        }
    }

    /// Sections this manager holds in memory (`storage` entries, empty ones included).
    pub fn resident_sections(&self) -> usize {
        self.storage.len()
    }

    /// Keeps [`RESIDENT_SECTIONS`] in step with `storage` after a change that started with `before` entries.
    fn count_resident_change(&self, before: usize) {
        let after = self.storage.len();
        RESIDENT_SECTIONS.fetch_add(after as i64 - before as i64, Ordering::Relaxed);
    }

    /// The resolved region directory (test/debug).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `PoiManager.isVillageCenter` (`PoiManager`) — the section holds at
    /// least one OCCUPIED record of the `#minecraft:village` tag. Reads only
    /// `storage`; a chunk that is not loaded reads as "not a center" because
    /// there is no section to inspect, matching vanilla's `get(sectionPos)`.
    fn is_village_center_in(
        storage: &FxHashMap<i64, Option<PoiSection>>,
        section: i64,
    ) -> bool {
        match storage.get(&section) {
            Some(Some(s)) => s
                .records()
                .any(|r| is_village(r.ty.name) && r.is_occupied()),
            _ => false,
        }
    }

    /// The `DistanceTracker.getLevelFromSource` closure for this manager: 0
    /// for a village center, 7 (the `levels` default) otherwise
    /// (`PoiManager.DistanceTracker.getLevelFromSource`).
    fn source_level(storage: &FxHashMap<i64, Option<PoiSection>>, node: i64) -> i32 {
        if Self::is_village_center_in(storage, node) {
            0
        } else {
            LEVEL_COUNT
        }
    }

    /// `distanceTracker.update(sectionPos, getLevelFromSource(sectionPos), false)`
    /// — the shared body of `PoiManager.setDirty` and `onSectionLoad`.
    fn update_village_tracker(&mut self, section: i64) {
        let storage = &self.storage;
        let level = Self::source_level(storage, section);
        self.village_tracker
            .update(section, level, false, &|n| Self::source_level(storage, n));
    }


    /// `SectionStorage.outsideStoredRange`.
    fn outside_stored_range(&self, section: i64) -> bool {
        let y = sec_y(section);
        y < self.min_section || y > self.max_section
    }

    fn region_path(&self, cp: ChunkPos) -> PathBuf {
        self.dir.join(format!("r.{}.{}.mca", cp.x >> 5, cp.z >> 5))
    }

    fn region(&mut self, cp: ChunkPos, create: bool) -> Result<&mut RegionFile, AnvilError> {
        let key = (cp.x >> 5, cp.z >> 5);
        if let Some(rf) = self.files.shift_remove(&key) {
            return Ok(self.files.entry(key).or_insert(rf));
        }
        let path = self.region_path(cp);
        let dir = self.dir.clone();
        let rf = RegionFile::open(&path, &dir, create)?;
        self.missing_regions.remove(&key);
        self.files.insert(key, rf);
        while self.files.len() > REGION_FILE_CAP {
            let Some((_, rf)) = self.files.shift_remove_index(0) else { break };
            // `RegionFileStorage.cache` closes the victim synchronously; the
            // POI manager stays on the tick thread, so pad+fsync runs here on
            // the fs-writer instead.
            crate::fswriter::submit(move || {
                let _ = rf.close();
            });
        }
        self.files
            .get_mut(&key)
            .ok_or_else(|| AnvilError::Io(std::io::Error::other("poi region evicted while opening")))
    }

    /// Retire completion replies for every write enqueued since the previous
    /// pass, with a generous floor for bursts. A bounded drain is deliberate:
    /// vanilla's `haveTime` bounds the corresponding housekeeping loop
    /// (`SectionStorage`),
    /// but sustained unloads, housekeeping writes and non-flushing saves can
    /// enqueue more than the floor every tick, so the budget follows
    /// production instead of starving the read gate.
    fn poll_completed_writes(&mut self) {
        let budget = COMPLETED_WRITES_PER_TICK.max(self.unretired_writes);
        self.retire_completed_writes(budget);
    }

    /// Retire at most `budget` completions; each reply decrements exactly its
    /// own write, so a region stays gated until its last write lands.
    fn retire_completed_writes(&mut self, budget: usize) {
        for _ in 0..budget {
            let Ok(key) = self.written_rx.try_recv() else { break };
            self.unretired_writes = self.unretired_writes.saturating_sub(1);
            if let std::collections::hash_map::Entry::Occupied(mut pending) = self.pending_regions.entry(key) {
                if *pending.get() == 1 {
                    pending.remove();
                } else {
                    *pending.get_mut() -= 1;
                }
            }
        }
    }

    /// Load one chunk's sections on the calling thread (`SectionStorage.unpackChunk` + `tryRead`). No-op when the chunk is
    /// already read. A chunk whose region has a queued write is not read here: the read has to see that write, and the tick
    /// thread never waits on the writer queue. It is requested on the fs-writer instead, behind the write, and installs on a
    /// later [`Self::poll_prefetched`]; until then its sections read as absent.
    /// Vanilla unpacks a cold chunk on its first access (`SectionStorage`).
    fn ensure_chunk_loaded(&mut self, cp: ChunkPos) {
        let chunk_key = pack_chunk(cp);
        if self.loaded_chunks.contains(&chunk_key) {
            return;
        }
        let key = (cp.x >> 5, cp.z >> 5);
        if !self.pending_regions.is_empty() {
            self.poll_completed_writes();
            if self.pending_regions.contains_key(&key) {
                self.request_chunk(cp);
                return;
            }
        }
        self.requested.remove(&chunk_key);
        self.loaded_chunks.insert(chunk_key);
        let (sections, failed) = if self.missing_regions.contains(&key) {
            (FxHashMap::default(), false)
        } else {
            match self.region(cp, false) {
                Ok(rf) => read_sections(rf, cp),
                // Only a missing region is "no data" (vanilla's non-fatal `reportChunkLoadFailure`); any other open
                // failure (EACCES, EISDIR, EMFILE, EIO) is a failed read, exactly like the prefetch path.
                Err(AnvilError::Io(io)) if io.kind() == std::io::ErrorKind::NotFound => {
                    self.missing_regions.insert(key);
                    (FxHashMap::default(), false)
                }
                Err(e) => {
                    let path = self.region_path(cp);
                    tracing::warn!("poi region {path:?} open for read: {e}");
                    (FxHashMap::default(), true)
                }
            }
        };
        self.install_sections(cp, sections, failed);
    }

    /// Put one chunk's decoded sections into storage (`SectionStorage.storage`), empty ones as `None`.
    /// Every present section fires `SectionStorage.onSectionLoad` — the
    /// distance tracker update (`PoiManager.onSectionLoad`). A failed read keeps
    /// an invalid empty section in every column so `ensure_loaded_and_valid`
    /// requests the world chunk and rebuilds the POI from its blocks before a
    /// caller treats the square as complete.
    fn install_sections(&mut self, cp: ChunkPos, mut sections: FxHashMap<i32, PoiSection>, failed: bool) {
        let before = self.storage.len();
        let mut present: Vec<i64> = Vec::new();
        for y in self.min_section..=self.max_section {
            let key = sec_node(cp.x, y, cp.z);
            let mut value = sections.remove(&y);
            if failed {
                value.get_or_insert_with(|| PoiSection::new(false));
            }
            let value = value.filter(|s| failed || !s.is_empty() || s.valid);
            if value.is_some() {
                present.push(key);
            }
            self.storage.insert(key, value);
        }
        self.count_resident_change(before);
        for key in present {
            self.update_village_tracker(key);
        }
    }

    /// Start reading `cp`'s POI sections on the fs-writer, so the read is queued behind the region writes
    /// already submitted. The chunk IO path calls this when a chunk load completes; the chunk does not tick
    /// until [`Self::is_resident`] says its POI is in. Idempotent: a chunk already read or in flight is left alone.
    pub fn request_chunk(&mut self, cp: ChunkPos) {
        let chunk_key = pack_chunk(cp);
        if self.loaded_chunks.contains(&chunk_key) || !self.requested.insert(chunk_key) {
            return;
        }
        let dir = self.dir.clone();
        let tx = self.prefetched_tx.clone();
        crate::fswriter::submit(move || prefetch_job(&dir, cp, chunk_key, tx, read_region_sections));
    }

    /// Install every POI read the fs-writer has finished since the last call.
    pub fn poll_prefetched(&mut self) {
        while let Ok((chunk_key, sections, failed)) = self.prefetched_rx.try_recv() {
            // A reply whose request was cancelled (the chunk unloaded, or was read synchronously) is stale: drop it.
            if !self.requested.remove(&chunk_key) {
                continue;
            }
            if self.loaded_chunks.insert(chunk_key) {
                self.install_sections(unpack_chunk(chunk_key), sections, failed);
            }
        }
    }

    /// Whether `cp`'s POI sections are in memory. A chunk ticks, and its POI is queried, only once this holds.
    pub fn is_resident(&self, cp: ChunkPos) -> bool {
        self.loaded_chunks.contains(&pack_chunk(cp))
    }

    /// `SectionStorage.getOrLoad` — `None` when out of the stored range.
    fn get_or_load(&mut self, section: i64) -> Option<&mut Option<PoiSection>> {
        if self.outside_stored_range(section) {
            return None;
        }
        if !self.storage.contains_key(&section) {
            let cp = ChunkPos::new(sec_x(section), sec_z(section));
            self.ensure_chunk_loaded(cp);
        }
        self.storage.get_mut(&section)
    }

    /// `SectionStorage.getOrCreate`.
    fn get_or_create(&mut self, section: i64) -> Option<&mut PoiSection> {
        if self.outside_stored_range(section) {
            return None;
        }
        self.get_or_load(section)?;
        if self.storage.get(&section).map(|s| s.is_none()).unwrap_or(false) {
            // `SectionStorage.getOrCreate`'s factory is `PoiSection::new`
            // (`isValid = true` — only disk-loaded sections with `Validb`
            // start invalid).
            self.storage.insert(section, Some(PoiSection::new(true)));
        }
        self.storage.get_mut(&section).and_then(|s| s.as_mut())
    }

    /// `PoiManager.setDirty` — the dirty-chunk mark plus the distance tracker
    /// update vanilla runs on every content change (`PoiManager`:
    /// `this.distanceTracker.update(sectionPos, …getLevelFromSource(sectionPos), false)`).
    fn set_dirty(&mut self, section: i64) {
        let cp = ChunkPos::new(sec_x(section), sec_z(section));
        self.dirty.insert(pack_chunk(cp));
        self.update_village_tracker(section);
    }

    /// `PoiManager.add` — returns whether a new record was inserted.
    pub fn add(&mut self, pos: BlockPos, ty: &'static PoiTypeDef) -> bool {
        let section = sec_node(pos.x >> 4, pos.y >> 4, pos.z >> 4);
        let added = match self.get_or_create(section) {
            Some(s) => s.add(pos, ty),
            None => false,
        };
        if added {
            self.set_dirty(section);
        }
        added
    }

    /// `PoiManager.remove`.
    pub fn remove(&mut self, pos: BlockPos) {
        let section = sec_node(pos.x >> 4, pos.y >> 4, pos.z >> 4);
        let removed = match self.get_or_load(section) {
            Some(Some(s)) => s.remove(pos),
            _ => false,
        };
        if removed {
            self.set_dirty(section);
        }
    }

    /// `ServerLevel.updatePOIOnBlockStateChange` (`ServerLevel`).
    pub fn on_block_state_change(&mut self, pos: BlockPos, old: BlockState, new: BlockState) {
        let old_type = for_state(old);
        let new_type = for_state(new);
        if old_type.map(|t| t.name) == new_type.map(|t| t.name) {
            return;
        }
        if let Some(t) = old_type {
            self.remove(pos);
            let _ = t;
        }
        if let Some(t) = new_type {
            self.add(pos, t);
            if is_acquirable_job_site(t.name) {
                self.job_site_added.push(pos);
            }
        }
    }

    /// `PoiManager.checkConsistencyWithBlocks` — rescan one section of a
    /// chunk that just loaded (`SerializableChunkData.read`).
    pub fn check_consistency_with_blocks(&mut self, cp: ChunkPos, section_y: i32, section: &mc_world::Section) {
        let section_node = sec_node(cp.x, section_y, cp.z);
        if self.outside_stored_range(section_node) {
            return;
        }
        // `LevelChunkSection.maybeHas(PoiTypes::hasPoi)` palette gate.
        let may = section.maybe_has(has_poi);
        if !may {
            // Still make sure "loaded, no data" is recorded so a later
            // `getOrLoad` never re-reads the region file for this chunk. An
            // existing invalid section (notably one left by a failed read)
            // is refreshed empty and validated, exactly like vanilla's
            // `section.refresh(...)` with no `updateFromSection` calls.
            let mut changed = false;
            if let Some(Some(existing)) = self.get_or_load(section_node)
                && !existing.valid
            {
                existing.refresh(std::iter::empty());
                changed = true;
            }
            if changed {
                self.set_dirty(section_node);
            }
            return;
        }
        // Collect the section's POI positions (vanilla does this inside the
        // `refresh` consumer, lazily — we materialize the list, same result).
        let min_x = cp.x << 4;
        let min_z = cp.z << 4;
        let min_y = section_y << 4;
        let mut found: Vec<(BlockPos, &'static PoiTypeDef)> = Vec::new();
        if may {
            for y in 0..16usize {
                for z in 0..16usize {
                    for x in 0..16usize {
                        if let Some(t) = for_state(section.get_block(x, y, z)) {
                            found.push((BlockPos::new(min_x + x as i32, min_y + y as i32, min_z + z as i32), t));
                        }
                    }
                }
            }
        }
        let mut any_change = false;
        match self.get_or_load(section_node) {
            Some(Some(existing)) => {
                if !existing.valid {
                    // `refresh` — an empty `found` (no POI blocks) still
                    // clears the section and marks it valid.
                    existing.refresh(found.iter().copied());
                    any_change = true;
                }
            }
            Some(none) => {
                if may {
                    let mut section = PoiSection::new(true);
                    for (pos, ty) in found {
                        section.add(pos, ty);
                    }
                    *none = Some(section);
                    any_change = true;
                }
            }
            None => {}
        }
        if any_change {
            self.set_dirty(section_node);
        }
    }

    /// `PoiManager.getInSquare` — vanilla's `ChunkPos.rangeClosed` order
    /// (x fastest), sections ascending, records in insertion order.
    pub fn get_in_square(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Vec<(BlockPos, &'static PoiTypeDef)> {
        let chunk_radius = radius.div_euclid(16) + 1;
        let cc = ChunkPos::new(center.x >> 4, center.z >> 4);
        let mut out = Vec::new();
        for dz in -chunk_radius..=chunk_radius {
            for dx in -chunk_radius..=chunk_radius {
                let cp = ChunkPos::new(cc.x + dx, cc.z + dz);
                // `getInChunk`: y ascending.
                for y in self.min_section..=self.max_section {
                    let section = sec_node(cp.x, y, cp.z);
                    if self.outside_stored_range(section) {
                        continue;
                    }
                    if !self.storage.contains_key(&section) {
                        self.ensure_chunk_loaded(cp);
                    }
                    let Some(Some(s)) = self.storage.get(&section) else { continue };
                    for r in s.records() {
                        if !predicate(r.ty) || !occupancy.test(r) {
                            continue;
                        }
                        let pos = r.pos;
                        if (pos.x - center.x).abs() <= radius && (pos.z - center.z).abs() <= radius {
                            out.push((pos, r.ty));
                        }
                    }
                }
            }
        }
        out
    }

    /// `PoiManager.getInRange` (`distSqr <= radius²`).
    pub fn get_in_range(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Vec<(BlockPos, &'static PoiTypeDef)> {
        let radius_sqr = radius * radius;
        self.get_in_square(predicate, center, radius, occupancy)
            .into_iter()
            .filter(|(pos, _)| {
                let dx = pos.x - center.x;
                let dy = pos.y - center.y;
                let dz = pos.z - center.z;
                dx * dx + dy * dy + dz * dz <= radius_sqr
            })
            .collect()
    }

    /// `PoiManager.findClosest`.
    pub fn find_closest(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Option<BlockPos> {
        self.get_in_range(predicate, center, radius, occupancy)
            .into_iter()
            .min_by_key(|(pos, _)| dist_sqr(*pos, center))
            .map(|(pos, _)| pos)
    }

    /// `PoiManager.findClosestWithType`.
    pub fn find_closest_with_type(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Option<(BlockPos, &'static PoiTypeDef)> {
        self.get_in_range(predicate, center, radius, occupancy)
            .into_iter()
            .min_by_key(|(pos, _)| dist_sqr(*pos, center))
    }

    /// `PoiManager.getAllClosestFirstWithType` — sorted by distance.
    pub fn find_all_closest_first_with_type(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        filter: impl Fn(BlockPos) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Vec<(BlockPos, &'static PoiTypeDef)> {
        let mut all: Vec<(BlockPos, &'static PoiTypeDef)> = self
            .get_in_range(predicate, center, radius, occupancy)
            .into_iter()
            .filter(|(pos, _)| filter(*pos))
            .collect();
        all.sort_by_key(|(pos, _)| dist_sqr(*pos, center));
        all
    }

    /// `PoiManager.find` (first match in square order).
    pub fn find(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        filter: impl Fn(BlockPos) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Option<BlockPos> {
        self.get_in_square(predicate, center, radius, occupancy)
            .into_iter()
            .find(|(pos, _)| filter(*pos))
            .map(|(pos, _)| pos)
    }

    /// `PoiManager.take` — first matching free-ticket record, ticket taken.
    pub fn take(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        filter: impl Fn(&'static PoiTypeDef, BlockPos) -> bool,
        center: BlockPos,
        radius: i32,
    ) -> Option<BlockPos> {
        let candidates = self.get_in_range(predicate, center, radius, Occupancy::HasSpace);
        for (pos, ty) in candidates {
            if !filter(ty, pos) {
                continue;
            }
            let section = sec_node(pos.x >> 4, pos.y >> 4, pos.z >> 4);
            let ok = match self.storage.get_mut(&section).and_then(|s| s.as_mut()) {
                Some(s) => match s.get_mut(pos) {
                    Some(r) => r.acquire_ticket(),
                    None => false,
                },
                None => false,
            };
            if ok {
                self.set_dirty(section);
                return Some(pos);
            }
        }
        None
    }

    /// `PoiManager.getRandom` — shuffled pick (first match after shuffle).
    pub fn get_random(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        filter: impl Fn(BlockPos) -> bool,
        occupancy: Occupancy,
        center: BlockPos,
        radius: i32,
        random: &mut impl rand::Rng,
    ) -> Option<BlockPos> {
        let mut all = self.get_in_range(predicate, center, radius, occupancy);
        // `Util.toShuffledList` (Fisher-Yates from the end).
        for i in (1..all.len()).rev() {
            let j = random.random_range(0..=i);
            all.swap(i, j);
        }
        all.into_iter()
            .find(|(pos, _)| filter(*pos))
            .map(|(pos, _)| pos)
    }

    /// `PoiManager.release`.
    pub fn release(&mut self, pos: BlockPos) -> bool {
        let section = sec_node(pos.x >> 4, pos.y >> 4, pos.z >> 4);
        let ok = match self.get_or_load(section) {
            Some(Some(s)) => s.release(pos),
            _ => false,
        };
        if ok {
            self.set_dirty(section);
        }
        ok
    }

    /// `PoiManager.exists`.
    pub fn exists(&mut self, pos: BlockPos, predicate: impl Fn(&'static PoiTypeDef) -> bool) -> bool {
        self.get_type(pos).map(predicate).unwrap_or(false)
    }

    /// `PoiManager.getType`.
    pub fn get_type(&mut self, pos: BlockPos) -> Option<&'static PoiTypeDef> {
        let section = sec_node(pos.x >> 4, pos.y >> 4, pos.z >> 4);
        match self.get_or_load(section) {
            Some(Some(s)) => s.get(pos).map(|r| r.ty),
            _ => None,
        }
    }

    /// `PoiManager.getCountInRange`.
    pub fn get_count_in_range(
        &mut self,
        predicate: impl Fn(&'static PoiTypeDef) -> bool + Copy,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> usize {
        self.get_in_range(predicate, center, radius, occupancy).len()
    }

    /// `SectionStorage.tick(haveTime)` — write dirty chunks (insertion order,
    /// bounded by `budget`), then `distanceTracker.runAllUpdates`
    /// (`PoiManager.tick`): the propagation is drained once a tick here even
    /// when nothing asks for a distance, so no query ever walks a backlog.
    pub fn tick(&mut self, budget: usize) {
        self.poll_completed_writes();
        for _ in 0..budget {
            let Some(&chunk_key) = self.dirty.first() else { break };
            self.dirty.shift_remove(&chunk_key);
            let cp = unpack_chunk(chunk_key);
            self.write_chunk(cp);
        }
        let storage = &self.storage;
        self.village_tracker
            .run_all_updates(&|n| Self::source_level(storage, n));
    }

    /// `PoiManager.sectionsToVillage` (`PoiManager`) — the O(1) distance
    /// read the iron golem's village goals, the fox night behaviour and
    /// `ServerLevel.isVillage`/`isCloseToVillage` share, behind the
    /// incremental `SectionDistanceTracker`: 0 for a section holding an
    /// occupied `#minecraft:village` POI, +1 per 26-neighborhood step
    /// (Chebyshev in section space), 7 beyond `MAX_VILLAGE_DISTANCE` (6).
    pub fn sections_to_village(&mut self, section_node: i64) -> i32 {
        let storage = &self.storage;
        self.village_tracker
            .run_all_updates(&|n| Self::source_level(storage, n));
        self.village_tracker.get_level(section_node)
    }

    /// The POI half of `processChunkUnload`: a chunk leaves the level, so its sections leave memory. A dirty chunk is
    /// written first, through the same region write as [`Self::tick`]; any later read of that region is queued behind
    /// the write (`pending_regions`), so a reload reads back the records it held. A read still in flight for the chunk is
    /// cancelled, so its late reply cannot install sections the chunk no longer owns. A chunk that is not loaded has no
    /// sections to forget, and a dirty mark can only exist for a loaded chunk (see `set_dirty`), so it is a no-op.
    pub fn unload_chunk(&mut self, cp: ChunkPos) {
        let chunk_key = pack_chunk(cp);
        self.requested.remove(&chunk_key);
        self.gate_ready.remove(&chunk_key);
        self.gate_pending.remove(&chunk_key);
        let was_loaded = self.loaded_chunks.remove(&chunk_key);
        let dirty = self.dirty.shift_remove(&chunk_key);
        if !was_loaded {
            return;
        }
        if dirty {
            self.write_chunk(cp);
        }
        let before = self.storage.len();
        // Vanilla never drops POI sections from memory, so it has no
        // unload-side tracker hook; this port unloads chunks, and a section
        // that leaves memory can no longer answer `isVillageCenter` — every
        // section the chunk held is re-updated with the oracle now reading
        // "no data" (`PoiManager.onSectionLoad`'s mirror image).
        let mut held: Vec<i64> = Vec::new();
        for y in self.min_section..=self.max_section {
            let key = sec_node(cp.x, y, cp.z);
            if matches!(self.storage.get(&key), Some(Some(_))) {
                held.push(key);
            }
            self.storage.remove(&key);
        }
        self.count_resident_change(before);
        for key in held {
            self.update_village_tracker(key);
        }
    }

    /// `SectionStorage.flushAll` for the periodic autosave: close the open
    /// region files on the fs-writer (`RegionFile::close` fsyncs — the tick
    /// thread must not wait for it). Dirty chunks are NOT written here:
    /// `PoiManager.tick(4)` drains them at `SectionStorage.tick(haveTime)`'s
    /// per-tick budget, so the autosave tick no longer encodes every dirty
    /// chunk at once (the `world-housekeeping` spike). Encoding them all in
    /// this tick was never vanilla's contract — vanilla hands
    /// `RegionFileStorage.write` to `IOWorker` (`ChunkStorage`) while
    /// `flushAll` only guarantees the writes are *queued*.
    pub fn queue_all(&mut self) {
        for (_, rf) in self.files.drain(..) {
            crate::fswriter::submit(move || {
                let _ = rf.close();
            });
        }
    }

    /// `SectionStorage.flushAll` for a save that is not waited on (`save-all` without `flush`): encode every dirty chunk and close the
    /// open region files, all queued on the fs-writer. Vanilla's chunk save flushes each saved chunk's POI the same way
    /// (`ChunkMap.save` → `poiManager.flush`, `ChunkMap`), so a `level.dat` queued after this reaches the disk after the POI
    /// it describes.
    pub fn queue_dirty(&mut self) {
        let dirty: Vec<i64> = self.dirty.iter().copied().collect();
        self.dirty.clear();
        for chunk_key in dirty {
            let cp = unpack_chunk(chunk_key);
            self.write_chunk(cp);
        }
        self.queue_all();
    }

    /// Whether a dirty chunk still waits for its encode (`PoiManager::tick` drains them).
    pub fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// `SectionStorage.flushAll` + close open region files; returns with the
    /// data on disk (the save-all `flush` and shutdown paths rely on it, so
    /// this one does the synchronous encode `queue_all` deliberately skips).
    pub fn flush_all(&mut self) {
        self.queue_dirty();
        crate::fswriter::drain();
        self.retire_completed_writes(usize::MAX);
    }

    /// `SectionStorage.writeChunk` — encode every non-empty section of the
    /// chunk into the vanilla `Sections` document and write the region entry.
    fn write_chunk(&mut self, cp: ChunkPos) {
        let mut sections = mc_nbt::Compound::new();
        for y in self.min_section..=self.max_section {
            let key = sec_node(cp.x, y, cp.z);
            let Some(Some(section)) = self.storage.get(&key) else { continue };
            if section.is_empty() && !section.valid {
                continue;
            }
            let mut records = mc_nbt::List::new();
            for r in section.records() {
                let mut rec = mc_nbt::Compound::new();
                rec.put_int_array("pos", vec![r.pos.x, r.pos.y, r.pos.z]);
                rec.put_str("type", r.ty.name);
                rec.put_int("free_tickets", r.free_tickets);
                records.push(mc_nbt::Tag::Compound(rec));
            }
            let mut sec_tag = mc_nbt::Compound::new();
            sec_tag.put_byte("Valid", if section.valid { 1 } else { 0 });
            sec_tag.put_list("Records", records);
            sections.put_compound(y.to_string(), sec_tag);
        }
        let mut tag = mc_nbt::Compound::new();
        tag.put_int("DataVersion", mc_world::DATA_VERSION);
        tag.put_compound("Sections", sections);
        let mut payload = Vec::with_capacity(4096);
        if mc_nbt::write_named("", &tag, &mut payload).is_err() {
            return;
        }
        // The region write waits for the page cache and the journal, so it runs on the fs-writer
        // thread. The job opens its own handle (fresh header, jobs run in order); the cached read
        // handle of this region is closed here so a later read cannot use a stale header.
        let key = (cp.x >> 5, cp.z >> 5);
        if let Some(rf) = self.files.shift_remove(&key) {
            // The fsync of `close` runs on the fs-writer: this is on the tick thread (`PoiManager::tick`).
            crate::fswriter::submit(move || {
                let _ = rf.close();
            });
        }
        self.missing_regions.remove(&key);
        *self.pending_regions.entry(key).or_default() += 1;
        self.unretired_writes = self.unretired_writes.saturating_add(1);
        let reply = RegionWriteReply { tx: self.written_tx.clone(), region: key };
        let path = self.region_path(cp);
        let dir = self.dir.clone();
        crate::savetrace::record(|| format!("queued poi {} {}", cp.x, cp.z));
        crate::fswriter::submit(move || {
            let _reply = reply;
            match RegionFile::open(&path, &dir, true) {
                Ok(mut rf) => {
                    if let Err(e) = rf.write_chunk(cp, &payload) {
                        tracing::warn!("poi chunk {cp:?} write error: {e}");
                    }
                    let _ = rf.close();
                }
                Err(e) => tracing::warn!("poi region {path:?} open for write: {e}"),
            }
            crate::savetrace::record(|| format!("written poi {} {}", cp.x, cp.z));
        });
    }

    /// All known POI records (debug/harness dump — `/debugpoi`): position,
    /// type name and free-ticket count, in section order.
    pub fn dump(&self) -> Vec<(BlockPos, &'static str, i32)> {
        let mut out = Vec::new();
        for (node, section) in &self.storage {
            let Some(section) = section else { continue };
            for r in section.records() {
                let _ = node;
                out.push((r.pos, r.ty.name, r.free_tickets));
            }
        }
        out
    }

    /// `PoiManager.ensureLoadedAndValid` (`PoiManager`): for every section of the square, `getOrLoad` the
    /// POI data; each chunk with an ABSENT or invalid section is loaded once (`loadedChunks.add`) through
    /// `reader.getChunk(x, z, ChunkStatus.EMPTY)`, and chunk deserialization rebuilds the missing POI records from the
    /// block sections (`SerializableChunkData`). The port's reads are async, so the load is requested
    /// from the world ([`crate::state::World::request_stored_load`]: a stored chunk loads, a missing one is not
    /// generated) and the caller retries.
    ///
    /// Returns whether every chunk of the square is settled: POI resident, no invalid section left, and the load vanilla
    /// runs for absent sections has landed or found nothing stored. `false` means the square's records are not
    /// authoritative yet, so a caller whose answer depends on them (the portal forcer) must retry instead of reading
    /// "no record" as "no portal" and building a duplicate (`PortalForcer`).
    ///
    /// A settled chunk costs one set lookup ([`Self::gate_ready`]), so polling a ready square every tick for every
    /// waiting traveller is `O(chunks)`, not `O(chunks × sections)`.
    pub fn ensure_loaded_and_valid(&mut self, world: &mut crate::state::World, center: BlockPos, radius: i32) -> bool {
        let chunk_radius = radius.div_euclid(16);
        let cc = ChunkPos::new(center.x >> 4, center.z >> 4);
        let mut ready = true;
        for dz in -chunk_radius..=chunk_radius {
            for dx in -chunk_radius..=chunk_radius {
                let cp = ChunkPos::new(cc.x + dx, cc.z + dz);
                if self.gate_ready.contains(&pack_chunk(cp)) {
                    continue;
                }
                if !self.settle_chunk(world, cp) {
                    ready = false;
                }
            }
        }
        if !ready {
            // The square is still loading: keep what already landed from aging out (200 unviewed ticks), or a slow
            // load of the last chunks would unload the first ones, and the square would never settle at once.
            for dz in -chunk_radius..=chunk_radius {
                for dx in -chunk_radius..=chunk_radius {
                    world.hold_unviewed(ChunkPos::new(cc.x + dx, cc.z + dz));
                }
            }
        }
        ready
    }

    /// The slow path of [`Self::ensure_loaded_and_valid`] for one chunk not yet settled; settles it when it can.
    fn settle_chunk(&mut self, world: &mut crate::state::World, cp: ChunkPos) -> bool {
        let key = pack_chunk(cp);
        self.ensure_chunk_loaded(cp);
        if !self.is_resident(cp) {
            // The read is queued behind a region write. Its sections — and every record they hold — are not visible yet.
            return false;
        }
        if let Some(lc) = world.chunk(cp) {
            // The chunk is loaded, so its load ran `checkConsistencyWithBlocks` for every section. Only a section left
            // invalid by a failed POI read still needs the rescan.
            let min_section = lc.chunk.range.min_section();
            for y in self.min_section..=self.max_section {
                let node = sec_node(cp.x, y, cp.z);
                if !matches!(self.storage.get(&node), Some(Some(s)) if !s.valid) {
                    continue;
                }
                match usize::try_from(y - min_section).ok().and_then(|si| lc.chunk.sections.get(si)).and_then(|s| s.as_ref()) {
                    Some(section) => self.check_consistency_with_blocks(cp, y, section),
                    // An omitted block section cannot hold a POI: the invalid POI section is empty and valid.
                    None => {
                        if self.validate_section(node) {
                            self.set_dirty(node);
                        }
                    }
                }
            }
            // `ensureLoadedAndValid` adds every chunk it looked at to `loadedChunks` (`PoiManager`): it is
            // never asked to load again for absent sections.
            self.gate_probed.insert(key);
            self.gate_pending.remove(&key);
            self.gate_ready.insert(key);
            return true;
        }
        if self.gate_pending.contains(&key) {
            if world.is_loading(cp) {
                return false;
            }
            // The probe found nothing stored: no blocks exist to rebuild records from (vanilla's EMPTY chunk is empty too).
            self.gate_pending.remove(&key);
            for y in self.min_section..=self.max_section {
                self.validate_section(sec_node(cp.x, y, cp.z));
            }
            self.gate_ready.insert(key);
            return true;
        }
        // `loadedChunks` is never cleared in vanilla, so a probed chunk is not loaded again for sections that are merely
        // ABSENT (no POI there); only an INVALID section (a failed read) asks for the rebuild once more.
        let needs_load = if self.gate_probed.contains(&key) {
            self.has_invalid_section(cp)
        } else {
            self.has_absent_or_invalid_section(cp)
        };
        if needs_load {
            self.gate_probed.insert(key);
            self.gate_pending.insert(key);
            world.request_stored_load(cp);
            return false;
        }
        self.gate_ready.insert(key);
        true
    }

    /// Any section of `cp` read invalid (a failed read, or `Validb` on disk).
    fn has_invalid_section(&self, cp: ChunkPos) -> bool {
        (self.min_section..=self.max_section)
            .any(|y| matches!(self.storage.get(&sec_node(cp.x, y, cp.z)), Some(Some(s)) if !s.valid))
    }

    /// Mark an invalid section valid without touching its records (no block section to rescan from). Returns whether
    /// it changed.
    fn validate_section(&mut self, node: i64) -> bool {
        match self.storage.get_mut(&node) {
            Some(Some(section)) if !section.valid => {
                section.valid = true;
                true
            }
            _ => false,
        }
    }

    /// Vanilla's filter `!getOrLoad(section).map(PoiSection::isValid).orElse(false)`: any section of `cp` that is
    /// absent (loaded with no data) or invalid.
    fn has_absent_or_invalid_section(&self, cp: ChunkPos) -> bool {
        (self.min_section..=self.max_section)
            .any(|y| !matches!(self.storage.get(&sec_node(cp.x, y, cp.z)), Some(Some(s)) if s.valid))
    }

    /// Whether `cp` still needs a disk read or a world-block rescan. `None` is
    /// a successfully loaded "no POI data" section; only a resident invalid
    /// `PoiSection` needs rebuilding.
    pub fn chunk_needs_rescan(&self, cp: ChunkPos) -> bool {
        if !self.is_resident(cp) {
            return true;
        }
        for y in self.min_section..=self.max_section {
            let key = sec_node(cp.x, y, cp.z);
            if self.outside_stored_range(key) {
                continue;
            }
            if matches!(self.storage.get(&key), Some(Some(section)) if !section.valid) {
                return true;
            }
        }
        false
    }
}

/// `ChunkPos.asLong` — x:32 @32, z:32 @0.
#[inline]
pub fn pack_chunk(cp: ChunkPos) -> i64 {
    ((cp.x as i64) << 32) | (cp.z as i64 & 0xFFFF_FFFF)
}

#[inline]
pub fn unpack_chunk(v: i64) -> ChunkPos {
    ChunkPos::new((v >> 32) as i32, v as i32)
}

#[inline]
fn dist_sqr(a: BlockPos, b: BlockPos) -> i64 {
    let dx = (a.x - b.x) as i64;
    let dy = (a.y - b.y) as i64;
    let dz = (a.z - b.z) as i64;
    dx * dx + dy * dy + dz * dz
}

/// Kind alias used by callers that only build a manager in tests.
pub type PoiResult = Result<(), AnvilError>;

#[cfg(test)]
mod prefetch_tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// M1: a POI read that panics on the fs-writer (a corrupt region, say) must still answer the install queue. The reply is
    /// sent by the drop guard while the panic unwinds, marked failed, so the chunk installs and does not stay requested;
    /// its sections remain invalid until a world-block rescan rebuilds them.
    #[test]
    fn a_panicking_prefetch_read_still_answers_so_the_chunk_installs() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let cp = ChunkPos::new(4, -3);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            prefetch_job(Path::new("."), cp, pack_chunk(cp), tx, |_, _| panic!("corrupt region"));
        }));
        assert!(outcome.is_err(), "the panic propagates to the writer, which logs it");
        let (key, sections, failed) = rx.try_recv().expect("the reply is sent while the panic unwinds");
        assert_eq!(key, pack_chunk(cp));
        assert!(sections.is_empty(), "the failed read installs no POI");
        assert!(failed, "the failed read is not mistaken for an authoritative empty chunk");
    }

    /// A read that succeeds sends what it read, once.
    #[test]
    fn a_successful_prefetch_sends_its_sections_once() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let cp = ChunkPos::new(0, 0);
        prefetch_job(Path::new("."), cp, pack_chunk(cp), tx, |_, _| (FxHashMap::default(), false));
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err(), "exactly one reply");
    }

    /// An unreadable region path is a failed read, not an empty one.
    #[test]
    fn an_unreadable_region_path_is_a_failed_read() {
        let dir = std::env::temp_dir().join(format!("beichen_poi_failed_read_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp poi dir");
        std::fs::create_dir(dir.join("r.0.0.mca")).expect("region path is a directory");
        let (sections, failed) = read_region_sections(&dir, ChunkPos::new(0, 0));
        assert!(sections.is_empty());
        assert!(failed, "an unreadable region is a failed read");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod region_cache_tests {
    use super::*;

    /// POI reads use the same bounded LRU as chunk region storage
    /// (`RegionFileStorage`). Without the cap, walking
    /// more than 256 regions between autosaves keeps every read handle open.
    #[test]
    fn poi_region_read_cache_is_lru_bounded_between_autosaves() {
        let dir = std::env::temp_dir().join(format!("beichen_poi_region_cache_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut poi = PoiManager::new(&dir, HeightRange::OVERWORLD);
        let cap = mc_world::RegionCache::CAP;
        let region_dir = poi.dir().to_path_buf();
        let create_region = |x: i32| {
            let path = region_dir.join(format!("r.{x}.0.mca"));
            RegionFile::open(&path, &region_dir, true).unwrap().close().unwrap();
        };
        let read_region = |poi: &mut PoiManager, x: i32| {
            let cp = ChunkPos::new(x * 32, 0);
            assert!(poi.region(cp, false).is_ok(), "region {x} opens");
        };

        for x in 0..cap as i32 {
            create_region(x);
            read_region(&mut poi, x);
        }
        assert_eq!(poi.files.len(), cap);

        // Refresh the oldest handle, then force one eviction: region 1, not
        // region 0, must be the least-recently-used victim.
        read_region(&mut poi, 0);
        create_region(cap as i32);
        read_region(&mut poi, cap as i32);
        assert_eq!(poi.files.len(), cap, "the read cache stays at RegionCache::CAP");
        assert!(poi.files.contains_key(&(0, 0)), "the refreshed region stays cached");
        assert!(!poi.files.contains_key(&(1, 0)), "the untouched oldest region is evicted");
        assert_eq!(poi.files.keys().next().copied(), Some((2, 0)));

        crate::fswriter::drain();
        drop(poi);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod completion_budget_tests {
    use super::*;

    /// `SectionStorage.tick` checks `haveTime` while draining dirty work
    /// (`SectionStorage`).
    /// A burst with no matching production debt retires only the generous
    /// floor per tick instead of the whole channel.
    #[test]
    fn one_tick_caps_an_unproduced_completion_spike() {
        let dir = std::env::temp_dir().join(format!("beichen_poi_completion_budget_{}", std::process::id()));
        let mut poi = PoiManager::new(&dir, HeightRange::OVERWORLD);
        let burst = COMPLETED_WRITES_PER_TICK * 2;
        for x in 0..burst {
            let key = (x as i32, 0);
            poi.pending_regions.insert(key, 1);
            poi.written_tx.send(key).expect("completion channel");
        }

        poi.tick(0);
        let pending: usize = poi.pending_regions.values().sum();
        assert_eq!(pending, COMPLETED_WRITES_PER_TICK, "one tick leaves the rest of a bulk completion backlog pending");

        poi.tick(0);
        assert!(poi.pending_regions.is_empty(), "later ticks retire the remaining completions");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A bulk non-flushing save can enqueue every dirty chunk between two
    /// passes. Production debt raises that pass's retirement budget above the
    /// floor, so the read gate catches up instead of draining four per tick.
    #[test]
    fn production_debt_drains_a_bulk_save_in_one_pass() {
        let dir = std::env::temp_dir().join(format!("beichen_poi_completion_bulk_{}", std::process::id()));
        let mut poi = PoiManager::new(&dir, HeightRange::OVERWORLD);
        let bulk = COMPLETED_WRITES_PER_TICK * 3;
        for x in 0..bulk {
            let key = (x as i32, 0);
            poi.pending_regions.insert(key, 1);
            poi.written_tx.send(key).expect("completion channel");
        }
        poi.unretired_writes = bulk;

        poi.tick(0);
        assert!(poi.pending_regions.is_empty(), "the bulk save's completions retire together");
        assert_eq!(poi.unretired_writes, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A region's read gate stays closed until every write queued for it has
    /// completed, even when retirement is otherwise unbounded.
    #[test]
    fn a_regions_second_write_keeps_its_read_gate_closed() {
        let dir = std::env::temp_dir().join(format!("beichen_poi_region_gate_{}", std::process::id()));
        let mut poi = PoiManager::new(&dir, HeightRange::OVERWORLD);
        let key = (0, 0);
        poi.pending_regions.insert(key, 2);
        poi.written_tx.send(key).expect("first completion");
        poi.retire_completed_writes(usize::MAX);
        assert_eq!(poi.pending_regions[&key], 1, "the second write still holds the gate");
        poi.written_tx.send(key).expect("second completion");
        poi.retire_completed_writes(usize::MAX);
        assert!(!poi.pending_regions.contains_key(&key), "the gate opens after the last write");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Sustained production is larger than `tick(4)`: four dirty unloads,
    /// four housekeeping writes and a non-flushing save every tick. Retirement
    /// must keep up with what was enqueued instead of letting the completion
    /// channel and the read gate grow without bound
    /// (`SectionStorage`).
    #[test]
    fn sustained_writes_keep_the_completion_backlog_bounded() {
        let dir = std::env::temp_dir().join(format!("beichen_poi_completion_sustained_{}", std::process::id()));
        let mut poi = PoiManager::new(&dir, HeightRange::OVERWORLD);
        let portal = poi_type("minecraft:nether_portal").expect("portal poi");
        // Every unload takes a fresh region; the tick and save chunks stay
        // loaded and only take a dirty mark, so no cold read polls completions.
        let chunks: Vec<ChunkPos> = (0..40).map(|i| ChunkPos::new(i * 32, 0)).collect();
        for &cp in &chunks {
            assert!(poi.add(BlockPos::new(cp.x * 16 + 1, 70, cp.z * 16 + 1), portal));
        }
        let section = |cp: ChunkPos| sec_node(cp.x, 70 >> 4, cp.z);
        poi.dirty.clear();
        let (unloads, housekeeping_and_saves) = chunks.split_at(32);
        let (housekeeping, saves) = housekeeping_and_saves.split_at(4);
        let mut peak = 0usize;
        for i in 0..8 {
            for &cp in &unloads[i * 4..i * 4 + 4] {
                poi.set_dirty(section(cp));
                poi.unload_chunk(cp);
            }
            for &cp in housekeeping {
                poi.set_dirty(section(cp));
            }
            poi.tick(4);
            for &cp in saves {
                poi.set_dirty(section(cp));
            }
            poi.queue_dirty();
            crate::fswriter::drain();
            peak = peak.max(poi.pending_regions.values().sum::<usize>());
        }
        assert!(peak <= 16, "completion backlog grew to {peak} with 12 writes per tick");

        poi.tick(0);
        let pending: usize = poi.pending_regions.values().sum();
        assert!(pending == 0, "every region read gate opens once writes stop (peak {peak}, pending {pending})");
        drop(poi);
        let _ = std::fs::remove_dir_all(dir);
    }
}
