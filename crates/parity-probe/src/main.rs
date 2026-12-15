//! `parity-probe block_update <resources> <cases.jsonl> <out.txt>` — the Rust
//! side of the block-update differential harness.
//!
//! Each input line is one case (`shape` or `neighbor`), the same JSON the Java
//! oracle reads: the cells of a 5x5x5 neighbourhood around the origin, the
//! direction, the case RNG seed, the light pair and the weather flags. Our
//! `beichen-world` block behaviour runs on a [`ProbeLevel`] over an offline
//! [`World`], and the probe prints one result block per case in the oracle's
//! format — state changes (`set x,y,z <release state id>`), pending scheduled
//! ticks (`bt`/`ft`), the side-effect log (`L`/`S`/`G`/`E`/`B`/`D`), and the
//! `Level.random` fingerprint (`rng`) — so the two outputs diff byte for byte.
//!
//! State ids are the pinned release's, never ours: every state the probe reads
//! or writes is canonicalised through `facts.json` (the oracle's registry dump),
//! so a state id in the output means the same block state on both sides. A case
//! that names a release state our tables do not have yet (the 26.2 → 26.3 skew
//! of track V) prints `error missing <state>` for that case instead of a
//! silently wrong id; the driver counts those apart from behaviour diffs.

mod brew;
mod despawn;
mod command_exec;
mod combat;
mod deathmsg;
mod mob_combat;
mod mob_stare;
mod targeting;
mod explosion;
mod durability;
mod item;
mod usetiming;
mod entity_sync;
mod projectile;
mod dig;
mod command_parse;
mod border;
mod enchant;
mod enchant_menus;
mod follow;
mod pathfind;
mod menu_click;
mod recipe;
mod loot;
mod spawn;
mod spawner;
mod xp;
mod waypoint;
mod effect;
mod weather;
mod splash;
mod place;
mod move_probe;
mod portal;
mod fall;
mod light;
mod entity_move;

/// `PARITY_WRITE_LOG=1`: every write that changes a cell is logged in call order, next to the tick runs, so a diff of
/// the within-tick write order can be read off both sides (the oracle logs the same `w` lines in `Chunk.setBlockState`).
static WRITE_LOG: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("PARITY_WRITE_LOG").is_some());
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use beichen_world::access::{LevelAccess, PlayerProbe};
use beichen_world::blocks::{BlockBehaviors, BehaviorGates};
use beichen_world::dimension::DimensionSpec;
use beichen_world::game_event::{GameEvent, GameEventCtx, SourceFlags};
use beichen_world::spawn::EntitySpawnRequest;
use beichen_world::state::World;
use beichen_world::ticks::WorldTicks;
use beichen_world::update::flags;

use mc_data::block::{state_from_name_and_props, Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::Identifier;
use mc_world::chunk::{Chunk, HeightRange};
use mc_world::light::LightData;

// ---------------------------------------------------------------------------
// facts.json — the oracle's block-state registry dump
// ---------------------------------------------------------------------------

/// `facts.json` (written by `ParityFacts export`): one row per release state,
/// `[block, isAir, hasFluid, description, codec]`, index = release state id;
/// plus `defaults`, block name → its default release state id.
struct Facts {
    rows: Vec<serde_json::Value>,
    /// Our state id → the release's.
    to_release: Vec<Option<u32>>,
    /// The release's state id → ours.
    from_release: Vec<Option<u16>>,
}

impl Facts {
    fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let root: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{path:?}: {e}"))?;
        let rows = root["states"].as_array().cloned().ok_or("facts.json: no states")?;
        let mut to_release = vec![None; BlockState::count()];
        let mut from_release = vec![None; rows.len()];
        for (id, row) in rows.iter().enumerate() {
            let Some(codec) = row.get(4) else { continue };
            let Some(name) = codec["id"].as_str() else { continue };
            let mut props: Vec<(&str, &str)> = codec["properties"]
                .as_object()
                .map(|map| map.iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap_or(""))).collect())
                .unwrap_or_default();
            props.sort_unstable();
            let Some(state) = state_from_name_and_props(name, &props) else { continue };
            // A release state our tables do not model (track V's skew) stays
            // unmapped: the driver reports those cases instead of comparing a
            // wrong state.
            if to_release[state.0 as usize].is_none() {
                to_release[state.0 as usize] = Some(id as u32);
                from_release[id] = Some(state.0);
            }
        }
        Ok(Self { rows, to_release, from_release })
    }

    fn release_id(&self, state: BlockState) -> Option<u32> {
        self.to_release[state.0 as usize]
    }

    fn our_state(&self, release: u32) -> Option<BlockState> {
        self.from_release.get(release as usize).copied().flatten().map(BlockState)
    }

    fn describe(&self, release: u32) -> String {
        self.rows
            .get(release as usize)
            .and_then(|row| row[3].as_str())
            .unwrap_or("?")
            .to_string()
    }
}

// ---------------------------------------------------------------------------
// ProbeLevel — `OfflineLevel` with the harness's event log and real drops
// ---------------------------------------------------------------------------

/// Headless `LevelAccess` for one case.
///
/// Same shape as [`beichen_world::offline::OfflineLevel`] (the promotion-replay
/// host) with the hooks a differential harness needs: every vanilla side effect
/// a block update can produce is recorded as a line of the oracle's log, item
/// drops and entity spawns run for real, and `Level.random` is seeded from the
/// case so the RNG fingerprint compares.
struct ProbeLevel {
    world: World,
    behaviors: BlockBehaviors,
    ticks: WorldTicks,
    dimension: Identifier,
    dimension_name: String,
    spec: DimensionSpec,
    range: HeightRange,
    /// The side-effect log (`L`/`S`/`G`/`E`/`B`/`D` lines), in call order.
    log: Vec<String>,
    /// Set while a `ticks`/`full` op with `fx` runs: each executed scheduled tick is logged as a `run` line.
    trace_ticks: bool,
    /// `level.blockEvent` lines — a set on the oracle's side (`LinkedHashSet`).
    block_events: Vec<String>,
    /// Every position written during the case — the oracle compares its cell
    /// map, so the probe reports exactly the cells that changed under it.
    touched: BTreeSet<(i32, i32, i32)>,
    /// `CollectingNeighborUpdater` queue of this level.
    neighbor_queue: beichen_world::neighbor::NeighborQueue,
    /// The world seed the named random sequences derive from (0 in the oracle, see `ProbeLevel::new`).
    world_seed: i64,
    /// The named random sequences drawn this case (`RandomSequences`), created on first use.
    sequences: std::collections::HashMap<String, mc_random::XoroshiroRandomSource>,
    /// The case's offline world directory, removed when the case ends.
    world_dir: std::path::PathBuf,
    /// Gamerule values the case sets over the defaults (`GameRules.getRule(...).set`), by rule name.
    rule_overrides: std::collections::HashMap<String, i64>,
}

impl ProbeLevel {
    fn new(range: HeightRange, seed: i64, rand_value_seed: i32) -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!(
            "beichen-parity-{}-{}",
            std::process::id(),
            seed.wrapping_mul(31).wrapping_add(range.min_y as i64).unsigned_abs()
        ));
        let world = World::open_at(dir.clone(), false, None, 1, range, true).map_err(|e| format!("offline world: {e}"))?;
        Ok(Self {
            world,
            // The vanilla rules whatever the host's feature flags: the oracle
            // runs vanilla block code.
            behaviors: BlockBehaviors::build(BehaviorGates {
                fluids: true,
                fire: true,
                falling: true,
                scheduled_ticks: true,
            }),
            ticks: WorldTicks::with_seed(seed, rand_value_seed),
            dimension: Identifier::vanilla("overworld"),
            dimension_name: "minecraft:overworld".to_string(),
            spec: DimensionSpec::for_dimension("minecraft:overworld"),
            range,
            log: Vec::new(),
            trace_ticks: false,
            block_events: Vec::new(),
            touched: BTreeSet::new(),
            neighbor_queue: Default::default(),
            // The oracle draws every named sequence from world seed 0 (`VanillaBlockUpdateOracle.getRandomSequence`:
            // `sequences.get(key, 0L)`), so the probe does too. The case seed is only the level's random.
            world_seed: 0,
            sequences: std::collections::HashMap::new(),
            rule_overrides: std::collections::HashMap::new(),
            world_dir: dir,
        })
    }

    fn emit(&mut self, line: String) {
        self.log.push(line);
    }
}

impl Drop for ProbeLevel {
    /// The case's offline world lives under the temp dir; the case removes it, so a sweep leaves nothing behind.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.world_dir);
    }
}

fn pos_plain(x: i32, y: i32, z: i32) -> String {
    format!("{x},{y},{z}")
}

impl LevelAccess for ProbeLevel {
    fn scheduled_tick_runs(&mut self, pos: BlockPos, key: beichen_world::ticks::RunKey, trigger: i64, priority: i32) {
        if !self.trace_ticks {
            return;
        }
        let (kind, name) = match key {
            beichen_world::ticks::RunKey::Block(block) => ("bt", block.name()),
            beichen_world::ticks::RunKey::Fluid(fluid) => ("ft", fluid.name().unwrap_or("minecraft:empty")),
        };
        let now = self.ticks.game_time();
        self.log.push(format!("run {kind} {} {name} {} {priority}", pos_plain(pos.x, pos.y, pos.z), trigger - now));
    }

    fn neighbor_queue(&mut self) -> &mut beichen_world::neighbor::NeighborQueue {
        &mut self.neighbor_queue
    }

    /// `ServerLevel.getRandomSequence(key)`: the oracle's `RandomSequences` defaults (salt 0,
    /// world seed and sequence id included) derive each named sequence from the case seed, created on first use.
    fn take_random_sequence(&mut self, key: &str) -> Option<mc_random::XoroshiroRandomSource> {
        Some(
            self.sequences
                .remove(key)
                .unwrap_or_else(|| mc_random::named_sequence(key, self.world_seed, 0, true, true)),
        )
    }
    fn put_random_sequence(&mut self, key: &str, rng: mc_random::XoroshiroRandomSource) {
        self.sequences.insert(key.to_string(), rng);
    }

    fn world(&self) -> &World {
        &self.world
    }

    fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    fn behaviors(&self) -> &BlockBehaviors {
        &self.behaviors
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

    fn dimension(&self) -> &Identifier {
        &self.dimension
    }

    fn dimension_name(&self) -> &str {
        &self.dimension_name
    }

    fn dimension_spec(&self) -> DimensionSpec {
        self.spec
    }

    fn min_y(&self) -> i32 {
        self.range.min_y
    }

    fn max_y(&self) -> i32 {
        self.range.max_y()
    }

    /// `Level.setBlock` — the host pipeline of
    /// `beichen_world::offline::OfflineLevel` without the server's POI tail.
    fn set_block(&mut self, pos: BlockPos, state: BlockState, update_flags: u32) -> Option<BlockState> {
        let old = self.world.block_state(pos);
        self.touched.insert((pos.x, pos.y, pos.z));
        // Keep the old block entity available until its pre-removal hook has
        // run, in the same order as LevelCtx. Raw fixture seeding bypasses this.
        self.world.write_block_state(pos, state)?;
        if old.block() != state.block() && old.physics().has_block_entity
            && !mc_world::chunk::keeps_block_entity(old, state)
        {
            if update_flags & flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS == 0
                && matches!(old.block().name(), "minecraft:campfire" | "minecraft:soul_campfire")
            {
                beichen_world::campfire::pre_remove_side_effects(self, pos);
            }
            self.world.remove_replaced_block_entity(pos, old);
        }
        if *WRITE_LOG {
            self.log.push(format!("w {},{},{} {}", pos.x, pos.y, pos.z, describe_ours(state)));
        }
        beichen_world::behavior::on_state_replaced(self, pos, old, state, update_flags);
        if state.physics().has_block_entity && self.world.block_state(pos).block() == state.block() {
            self.world.ensure_placed_block_entity(pos, old, state);
        }
        // `Level.setBlock`: the post-write tail runs only while
        // `onPlace` left `state` in place; a nested write skips it.
        if self.world.block_state(pos) != state {
            return Some(old);
        }
        if update_flags & flags::UPDATE_NEIGHBORS != 0 {
            beichen_world::behavior::update_neighbors_at(self, pos, old.block());
            // `Level.setBlock`: a new analog source re-runs the comparators.
            if beichen_world::blocks::analog::has_analog_output(state) {
                beichen_world::behavior::update_neighbour_for_output_signal(self, pos, state.block());
            }
        }
        if update_flags & flags::UPDATE_KNOWN_SHAPE == 0 {
            let nf = update_flags & !33;
            beichen_world::behavior::update_indirect_neighbour_shapes(self, pos, old, nf);
            beichen_world::behavior::update_neighbour_shapes(self, pos, state, nf, flags::UPDATE_LIMIT - 1);
            beichen_world::behavior::update_indirect_neighbour_shapes(self, pos, state, nf);
        }
        Some(old)
    }

    /// `Level.destroyBlock(pos, dropResources, entity, 512)`:
    /// the loot table runs, the 2001 break event fires (fire included —
    /// the place oracle shows `L 2001` for fire blocks destroyed here),
    /// and the cell becomes its fluid's legacy block.
    fn destroy_block(&mut self, pos: BlockPos, drop: bool, _breaker: Option<i32>) -> bool {
        let state = self.get_block(pos);
        if state.is_air() {
            return false;
        }
        // `Level.destroyBlock` (26.3): the destroy particles (2001) come
        // first — fire blocks included, per the place oracle — then the
        // drops, then the block becomes its fluid's legacy block with the
        // vanilla 3/512 flags, and a successful write posts `BLOCK_DESTROY`.
        self.broadcast_level_event_at(beichen_world::blocks::destroy_particle_event(state.block()), pos, state.0 as i32);
        if drop {
            beichen_world::update::drop_block_resources(self, pos, state, None);
        }
        let replacement = beichen_world::update::legacy_block_for(state);
        let destroyed = self.set_block(pos, replacement, flags::UPDATE_ALL).is_some();
        if destroyed {
            self.game_event_at(
                GameEvent::BLOCK_DESTROY,
                pos,
                GameEventCtx::default(),
            );
        }
        destroyed
    }

    fn broadcast_level_event_at(&mut self, event: i32, pos: BlockPos, data: i32) {
        self.emit(format!("L {event} {} {data}", pos_plain(pos.x, pos.y, pos.z)));
    }

    fn broadcast_sound_at(&mut self, pos: BlockPos, sound: &'static str, _volume: f32, _pitch: f32) {
        self.emit(format!("S {} {sound}", pos_plain(pos.x, pos.y, pos.z)));
    }

    fn broadcast_sound_vec(&mut self, pos: mc_data::math::Vec3, sound: &'static str, _volume: f32, _pitch: f32) {
        // The oracle prints `BlockPos.containing(x, y, z)` (`VanillaBlockUpdateOracle`), the floor.
        self.emit(format!("S {} {sound}", pos_plain(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32)));
    }

    fn queue_block_event(&mut self, pos: BlockPos, b0: u8, b1: u8, block: Block) {
        // `ServerLevel.blockEvent` queues the event for `runBlockEvents`, and the oracle logs its `B` line when
        // queued (`VanillaBlockUpdateOracle.blockEvent`), so the line is emitted here too.
        self.world.queue_block_event(pos, b0, b1, block);
        self.broadcast_block_event_at(pos, b0, b1, block);
    }

    fn broadcast_block_event_at(&mut self, pos: BlockPos, b0: u8, b1: u8, block: Block) {
        // Insertion order, deduplicated: the oracle's `LinkedHashSet` (`VanillaBlockUpdateOracle`).
        let line = format!("B {} {} {b0} {b1}", pos_plain(pos.x, pos.y, pos.z), block.name());
        if !self.block_events.contains(&line) {
            self.block_events.push(line);
        }
    }

    fn spawn_item_entity_at(&mut self, _pos: BlockPos, stack: ItemStack) {
        // `Block.popResource`: the scatter draws x, y and z from
        // `Level.random` (`Mth.nextDouble(random, -0.25, 0.25)` is one `nextDouble` each),
        // before the stack is checked.
        for _ in 0..3 {
            let _ = self.ticks.random.next_double();
        }
        if stack.count <= 0 {
            return;
        }
        self.emit("E minecraft:item".to_string());
    }

    fn drop_item_stack_at(&mut self, _pos: BlockPos, stack: ItemStack) {
        // `Containers.dropItemStack`: the spot draws x, y and z; each part draws
        // `nextInt(21) + 10` (the split) and six triangle doubles, then spawns one item entity.
        for _ in 0..3 {
            let _ = self.ticks.random.next_double();
        }
        let mut count = stack.count;
        while count > 0 {
            let amount = self.ticks.random.next_int_bound(21) + 10;
            count -= amount.min(count);
            for _ in 0..6 {
                let _ = self.ticks.random.next_double();
            }
            self.emit("E minecraft:item".to_string());
        }
    }

    fn push_spawn_request(&mut self, req: EntitySpawnRequest) {
        let name = match req {
            EntitySpawnRequest::FallingBlock { .. } => "minecraft:falling_block",
            EntitySpawnRequest::PrimedTnt { .. } => "minecraft:tnt",
            EntitySpawnRequest::InfestedSilverfish { .. } => "minecraft:silverfish",
            EntitySpawnRequest::ItemEntity { .. } => "minecraft:item",
            EntitySpawnRequest::SnifferHatch { .. } => "minecraft:sniffer",
            EntitySpawnRequest::TurtleHatch { .. } => "minecraft:turtle",
            EntitySpawnRequest::TadpoleHatch { .. } => "minecraft:tadpole",
            EntitySpawnRequest::NetherPortalPiglin { .. } => "minecraft:zombified_piglin",
            EntitySpawnRequest::GhastlingHatch { .. } => "minecraft:ghastling",
        };
        self.emit(format!("E {name}"));
    }

    fn gamerule_int(&self, rule: &str) -> i64 {
        self.rule_overrides.get(rule).copied().unwrap_or_else(|| beichen_world::gamerules::default_int(rule))
    }

    fn grow_tree(&mut self, pos: BlockPos, state: BlockState) -> bool {
        let data = mc_worldgen::worldgen_data::WorldgenData::vanilla();
        let preset = beichen_server::level::preset_for(&self.dimension);
        let worldgen = mc_worldgen::feature::WorldgenContext::for_preset(&data, preset, self.world_seed);
        beichen_server::gameplay::live_features::grow_tree_in(
            self, pos, state, &worldgen, data.feature_registry(),
        )
    }

    fn difficulty(&self) -> &str {
        "normal"
    }

    fn simulation_distance(&self) -> i32 {
        10
    }

    /// The oracle answers `canSpreadFireAround` = true (as if a player stands
    /// nearby); this is the seam our fire code reads for that.
    fn any_player(&self, _f: &mut dyn FnMut(&PlayerProbe) -> bool) -> bool {
        true
    }

    /// …but no player has a chest menu open (the oracle's level has none).
    fn chest_open_at(&self, _pos: BlockPos) -> bool {
        false
    }

    fn for_each_player_chunk(&self, _f: &mut dyn FnMut(ChunkPos)) {}

    fn game_event_source(&self, _eid: i32) -> Option<SourceFlags> {
        None
    }

    fn entity_eid_by_uuid(&self, _uuid: uuid::Uuid) -> Option<i32> {
        None
    }

    /// `LevelAccessor.gameEvent`: the oracle logs
    /// `G <pos> <id>` instead of delivering (its level has no listeners).
    fn game_event(&mut self, event: GameEvent, position: Vec3, _ctx: GameEventCtx) {
        let at = BlockPos::new(
            position.x.floor() as i32,
            position.y.floor() as i32,
            position.z.floor() as i32,
        );
        self.emit(format!("G {} {}", pos_plain(at.x, at.y, at.z), event.name()));
    }

    /// `Block.dropResources` reads the loot table (`D <id>` on the oracle).
    fn block_loot_hook(&mut self, table: &str, _drops: &mut Vec<ItemStack>) {
        self.emit(format!("D {table}"));
    }

    fn game_rng(&mut self) -> mc_random::GameRng {
        self.ticks.game_rng()
    }
}

// ---------------------------------------------------------------------------
// One case
// ---------------------------------------------------------------------------

const DIRS: [(i32, i32, i32); 6] = [(0, -1, 0), (0, 1, 0), (0, 0, -1), (0, 0, 1), (-1, 0, 0), (1, 0, 0)];

fn build_level(case: &serde_json::Value, facts: &Facts) -> Result<ProbeLevel, String> {
    let seed = case["seed"].as_i64().unwrap_or_default();
    // `Level.randValue` is not seeded on the oracle's side (its level object is
    // allocated without a constructor), so it starts at 0 there; start at 0
    // here too and `getBlockRandomPos` walks the same LCG.
    let rand_value_seed = 0;
    let dimension = case["dimension"].as_str().unwrap_or("minecraft:overworld");
    let mut level = ProbeLevel::new(HeightRange::for_dimension(dimension), seed, rand_value_seed)?;
    if dimension != "minecraft:overworld" {
        level.dimension = Identifier::vanilla(dimension.trim_start_matches("minecraft:"));
        level.dimension_name = dimension.to_string();
        level.spec = DimensionSpec::for_dimension(dimension);
    }
    let range = level.range;
    let (sky, block) = match case["light"].as_array() {
        Some(light) => (
            light.first().and_then(|v| v.as_i64()).unwrap_or(15) as u8,
            light.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as u8,
        ),
        None => (15, 0),
    };
    // The portal harness builds a wider area (`chunks`, default 3 on every other harness).
    let radius = case["chunks"].as_i64().unwrap_or(3) as i32;
    for x in -radius..=radius {
        for z in -radius..=radius {
            let cp = ChunkPos::new(x, z);
            let mut chunk = Chunk::new(cp, range);
            for layer in chunk.light.iter_mut() {
                layer.sky = LightData::Filled(sky);
                layer.block = LightData::Filled(block);
            }
            level.world.insert_offline_chunk(chunk);
        }
    }
    level.world.weather.raining = case["raining"].as_bool().unwrap_or(false);
    level.world.weather.thundering = case["thundering"].as_bool().unwrap_or(false);
    for cell in case["cells"].as_array().into_iter().flatten() {
        let ids: Vec<i64> = cell.as_array().into_iter().flatten().filter_map(|v| v.as_i64()).collect();
        let [x, y, z, sid] = ids[..] else { return Err("bad cell".into()) };
        let p = BlockPos::new(x as i32, y as i32, z as i32);
        let Some(state) = facts.our_state(sid as u32) else {
            return Err(format!("missing {}", facts.describe(sid as u32)));
        };
        // Install cells with the raw world write (no behaviour hooks): the
        // oracle's map put does the same.
        if !state.is_air() {
            level.world.set_block(p, state);
        }
    }
    // `VanillaBlockUpdateOracle.build` sets `w.time` from the case; the
    // scheduled-tick drain counts from it.
    level.ticks.set_game_time(case["time"].as_i64().unwrap_or(0));
    Ok(level)
}

fn before_of(case: &serde_json::Value, facts: &Facts) -> BTreeMap<(i32, i32, i32), BlockState> {
    let mut before = BTreeMap::new();
    for cell in case["cells"].as_array().into_iter().flatten() {
        let ids: Vec<i64> = cell.as_array().into_iter().flatten().filter_map(|v| v.as_i64()).collect();
        let [x, y, z, sid] = ids[..] else { continue };
        if let Some(state) = facts.our_state(sid as u32) {
            if !state.is_air() {
                before.insert((x as i32, y as i32, z as i32), state);
            }
        }
    }
    before
}

fn op_pos(op: &serde_json::Value, key: &str) -> BlockPos {
    BlockPos::new(
        op[key][0].as_i64().unwrap_or(0) as i32,
        op[key][1].as_i64().unwrap_or(0) as i32,
        op[key][2].as_i64().unwrap_or(0) as i32,
    )
}

/// `tickPending` for one game tick (`ticks::tick_scheduled_unfiltered`), with the host-only block ticks checked: only the
/// empty command block, dispenser and crafter are modelled, since the others need the server's entities and recipes.
fn run_scheduled_tick(level: &mut ProbeLevel) -> Result<(), String> {
    // The drain increments the game time first (mirrored in the
    // oracle's `stepScheduled`); stamp the trace tick to match.
    mc_random::draw_trace::set_tick(level.ticks.game_time().wrapping_add(1));
    for pos in beichen_world::ticks::tick_scheduled_unfiltered(level) {
        let state = level.get_block(pos);
        let name = state.block().name();
        let handled = if beichen_world::command_block::is_command_block_name(name) {
            beichen_world::command_block::tick_without_command(level, pos)
        } else if name == "minecraft:crafter" {
            beichen_world::blocks::redstone::crafter_tick_empty(level, pos)
        } else {
            beichen_world::blocks::redstone::dispenser_tick_empty(level, pos, state)
        };
        if !handled {
            return Err(format!("host-only tick at {pos:?} ({}) is not modelled by the probe", state.block().name()));
        }
    }
    Ok(())
}

/// A `tick <time>` snapshot: the game time, every changed cell (`write_summary`), then the containers (`write_containers`).
fn write_tick(
    level: &mut ProbeLevel,
    before: &BTreeMap<(i32, i32, i32), BlockState>,
    facts: &Facts,
    out: &mut String,
    fx: Option<&mut usize>,
) -> Result<(), String> {
    out.push_str(&format!("tick {}\n", level.ticks.game_time()));
    write_summary(level, before, facts, out)?;
    write_containers(level, out);
    if let Some(log_mark) = fx {
        write_pending(level, out);
        for line in &level.log[*log_mark..] {
            out.push_str(line);
            out.push('\n');
        }
        *log_mark = level.log.len();
    }
    Ok(())
}

/// `VanillaBlockUpdateOracle.pending`: every scheduled tick still queued (`LevelTicks` over every container), block
/// ticks then fluid ticks, sorted as text, with the delay from the current game time.
fn write_pending(level: &ProbeLevel, out: &mut String) {
    let min = BlockPos::new(i32::MIN / 4, i32::MIN / 4, i32::MIN / 4);
    let max = BlockPos::new(i32::MAX / 4, i32::MAX / 4, i32::MAX / 4);
    let now = level.ticks.game_time();
    let mut rows: Vec<String> = Vec::new();
    for (pos, block, trigger, priority, _sub) in level.ticks.blocks.ticks_in_area(min, max) {
        rows.push(format!(
            "bt {} {} {} {priority}",
            pos_plain(pos.x, pos.y, pos.z),
            block.name(),
            trigger - now
        ));
    }
    rows.sort();
    for row in &rows {
        out.push_str(row);
        out.push('\n');
    }
    rows.clear();
    for (pos, fluid, trigger, priority, _sub) in level.ticks.fluids.ticks_in_area(min, max) {
        rows.push(format!(
            "ft {} {} {} {priority}",
            pos_plain(pos.x, pos.y, pos.z),
            fluid.name().unwrap_or("minecraft:empty"),
            trigger - now
        ));
    }
    rows.sort();
    for row in &rows {
        out.push_str(row);
        out.push('\n');
    }
}

/// The oracle's `containers` (`VanillaBlockUpdateOracle.java`): every stack of every block entity with an `Items` list,
/// by position then slot.
fn write_containers(level: &ProbeLevel, out: &mut String) {
    let mut positions = level.world().block_entity_positions();
    positions.sort_by_key(|p| (p.x, p.y, p.z));
    for pos in positions {
        let Some(list) = level.world().block_entity(pos).and_then(|be| be.get_list("Items")) else { continue };
        let mut stacks: Vec<(usize, ItemStack)> =
            list.iter().filter_map(|tag| beichen_world::items_nbt::stack_from_be(tag)).collect();
        stacks.sort_by_key(|(slot, _)| *slot);
        for (slot, stack) in stacks {
            out.push_str(&format!("container {},{},{} {slot} {}\n", pos.x, pos.y, pos.z, loot::canon_stack(&stack)));
        }
    }
}

/// `BlockInput.place`'s NBT load: the container's `Items` are replaced by the listed stacks.
fn load_items(level: &mut ProbeLevel, pos: BlockPos, items: &[serde_json::Value]) -> Result<(), String> {
    let mut stacks = vec![beichen_world::items_nbt::empty_stack(); 27];
    for item in items {
        let slot = item["slot"].as_u64().unwrap_or(0) as usize;
        stacks[slot] = loot::stack(Some(item))?;
    }
    let mut be = level
        .world()
        .block_entity(pos)
        .cloned()
        .ok_or_else(|| format!("no block entity at {},{},{}", pos.x, pos.y, pos.z))?;
    be.insert("Items", mc_nbt::Tag::List(beichen_world::items_nbt::items_to_be(&stacks)));
    level.world_mut().set_block_entity(pos, be);
    Ok(())
}

/// `VanillaBlockUpdateOracle` `random`/`rtick`: `BlockState.randomTick` when the block ticks randomly, then the fluid's
/// `randomTick` (`FluidState.randomTick`, `LavaFluid.randomTick` for lava) of the state the block had before the tick.
fn random_tick_at(level: &mut ProbeLevel, pos: BlockPos, state: BlockState) {
    // `ServerLevel.tickChunk`: the block's randomTick; a liquid block's is the fluid's.
    if state.physics().randomly_ticking {
        if beichen_world::fluid::is_liquid_block(state) {
            if let Some(kind) = beichen_world::fluid::FluidKind::from_id(state.physics().fluid_type) {
                beichen_world::fluid::random_tick(level, pos, kind);
            }
        } else {
            beichen_world::behavior::random_tick(level, pos, state);
        }
    }
    // ServerLevel: the fluid's randomTick again, from the same state (a lava block ticks twice).
    if state.physics().fluid_randomly_ticking {
        if let Some(kind) = beichen_world::fluid::FluidKind::from_id(state.physics().fluid_type) {
            beichen_world::fluid::random_tick(level, pos, kind);
        }
    }
}

fn run_case(case: &serde_json::Value, facts: &Facts, out: &mut String) -> Result<(), String> {
    let mut level = build_level(case, facts)?;
    let before = before_of(case, facts);
    let p = BlockPos::new(
        case["pos"][0].as_i64().unwrap_or(0) as i32,
        case["pos"][1].as_i64().unwrap_or(0) as i32,
        case["pos"][2].as_i64().unwrap_or(0) as i32,
    );
    let mut log_mark = 0usize;
    let state = level.get_block(p);
    let mode = case["mode"].as_str().unwrap_or("");
    match mode {
        "shape" => {
            let dir = case["dir"].as_u64().unwrap_or(0) as usize;
            let d = DIRS[dir];
            let np = BlockPos::new(p.x + d.0, p.y + d.1, p.z + d.2);
            let neighbour = level.get_block(np);
            let next = beichen_world::blocks::update_shape(&mut level, p, state, dir as u8, np, neighbour);
            let id = facts.release_id(next).ok_or_else(|| format!("missing {}", describe_ours(next)))?;
            out.push_str(&format!("shape {id}\n"));
        }
        "neighbor" => {
            let from = BlockPos::new(
                case["from"][0].as_i64().unwrap_or(0) as i32,
                case["from"][1].as_i64().unwrap_or(0) as i32,
                case["from"][2].as_i64().unwrap_or(0) as i32,
            );
            let source = level.get_block(from).block();
            beichen_world::blocks::on_neighbor_changed(&mut level, p, state, from, source);
        }
        "random" => random_tick_at(&mut level, p, state),
        "run" => {
            // `VanillaBlockUpdateOracle` `run` mode: `set` is `w.setBlock(pos, state, flags)`; `command` is
            // `/setblock` in replace mode; `ticks` is the scheduled drain only; `full` is
            // `ServerLevel.tick` without entities (scheduled, then block events, then moving pistons); `snap` prints the
            // state without ticking. A snapshot is `tick <time>` and every changed cell.
            for op in case["ops"].as_array().into_iter().flatten() {
                match op["op"].as_str().unwrap_or("") {
                    "set" => {
                        let pos = op_pos(op, "pos");
                        let sid = op["state"].as_u64().unwrap_or(0) as u32;
                        let next = facts.our_state(sid).ok_or_else(|| format!("missing {}", facts.describe(sid)))?;
                        level.set_block(pos, next, op["flags"].as_u64().unwrap_or(0) as u32);
                    }
                    "command" => {
                        let pos = op_pos(op, "pos");
                        let sid = op["state"].as_u64().unwrap_or(0) as u32;
                        let next = facts.our_state(sid).ok_or_else(|| format!("missing {}", facts.describe(sid)))?;
                        let old = level.get_block(pos);
                        level.set_block(pos, next, 2 | 256);
                        if let Some(items) = op["items"].as_array() {
                            load_items(&mut level, pos, items)?;
                        }
                        // `ServerLevel.updateNeighboursOnBlockSet` after the place.
                        let now = level.get_block(pos);
                        if old.block() != now.block() {
                            beichen_world::behavior::affect_neighbors_after_removal(&mut level, pos, old, false);
                        }
                        beichen_world::behavior::update_neighbors_at(&mut level, pos, now.block());
                        if beichen_world::blocks::analog::has_analog_output(now) {
                            beichen_world::behavior::update_neighbour_for_output_signal(&mut level, pos, now.block());
                        }
                    }
                    "snap" => {
                        let fx = op["fx"].as_bool().unwrap_or(false);
                        write_tick(&mut level, &before, facts, out, fx.then_some(&mut log_mark))?;
                    }
                    "ticks" => {
                        let snap = op["snap"].as_bool().unwrap_or(false);
                        let fx = op["fx"].as_bool().unwrap_or(false);
                        level.trace_ticks = fx;
                        for _ in 0..op["n"].as_u64().unwrap_or(0) {
                            run_scheduled_tick(&mut level)?;
                            if snap || fx {
                                write_tick(&mut level, &before, facts, out, fx.then_some(&mut log_mark))?;
                            }
                        }
                        level.trace_ticks = false;
                    }
                    "full" => {
                        let snap = op["snap"].as_bool().unwrap_or(false);
                        let fx = op["fx"].as_bool().unwrap_or(false);
                        level.trace_ticks = fx;
                        for _ in 0..op["n"].as_u64().unwrap_or(0) {
                            run_scheduled_tick(&mut level)?;
                            beichen_world::block_event::run_block_events_unfiltered(&mut level);
                            beichen_world::piston_moving::tick_level_unfiltered(&mut level);
                            if snap || fx {
                                write_tick(&mut level, &before, facts, out, fx.then_some(&mut log_mark))?;
                            }
                        }
                        level.trace_ticks = false;
                    }
                    "rtick" => {
                        // `VanillaBlockUpdateOracle` `rtick`: `n` random ticks of the block at `pos` (the block's, then the fluid's).
                        let pos = op_pos(op, "pos");
                        for _ in 0..op["n"].as_u64().unwrap_or(0) {
                            let state = level.get_block(pos);
                            random_tick_at(&mut level, pos, state);
                        }
                    }
                    other => return Err(format!("unsupported run op {other}")),
                }
            }
        }
        other => return Err(format!("unsupported mode {other}")),
    }
    write_summary(&mut level, &before, facts, out)?;
    write_tail(&mut level, out, log_mark);
    Ok(())
}

/// The end of every block case, shared with `place`: the scheduled ticks still queued (`pending`), the side-effect
/// log from `log_mark` on (the whole log for `place`), the block events and the `Level.random` fingerprint.
pub(crate) fn write_tail(level: &mut ProbeLevel, out: &mut String, log_mark: usize) {
    // `pending(w, out)`: every scheduled tick still queued (`LevelTicks` over
    // every container), block ticks then fluid ticks, sorted as text.
    let min = BlockPos::new(i32::MIN / 4, i32::MIN / 4, i32::MIN / 4);
    let max = BlockPos::new(i32::MAX / 4, i32::MAX / 4, i32::MAX / 4);
    let now = level.ticks.game_time();
    let mut rows: Vec<String> = Vec::new();
    for (pos, block, trigger, priority, _sub) in level.ticks.blocks.ticks_in_area(min, max) {
        rows.push(format!(
            "bt {} {} {} {priority}",
            pos_plain(pos.x, pos.y, pos.z),
            block.name(),
            trigger - now
        ));
    }
    rows.sort();
    for row in &rows {
        out.push_str(row);
        out.push('\n');
    }
    rows.clear();
    for (pos, fluid, trigger, priority, _sub) in level.ticks.fluids.ticks_in_area(min, max) {
        rows.push(format!(
            "ft {} {} {} {priority}",
            pos_plain(pos.x, pos.y, pos.z),
            fluid.name().unwrap_or("minecraft:empty"),
            trigger - now
        ));
    }
    rows.sort();
    for row in &rows {
        out.push_str(row);
        out.push('\n');
    }
    for line in &level.log[log_mark..] {
        out.push_str(line);
        out.push('\n');
    }
    for line in &level.block_events {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&format!("rng {}\n", level.ticks.random.next_long()));
}

/// `summary(w, before)`: the oracle compares its `cells` map with the snapshot
/// it took before the case, so every position either in the case's cells or
/// written by this case is compared, sorted by x, y, z. Run mode calls this at
/// each `snap` too, so the diff is always against the case's starting state.
fn write_summary(
    level: &mut ProbeLevel,
    before: &BTreeMap<(i32, i32, i32), BlockState>,
    facts: &Facts,
    out: &mut String,
) -> Result<(), String> {
    let mut positions: BTreeSet<(i32, i32, i32)> = before.keys().copied().collect();
    positions.extend(level.touched.iter().copied());
    for (x, y, z) in positions {
        let now = level.get_block(BlockPos::new(x, y, z));
        let was = before.get(&(x, y, z)).copied().unwrap_or(BlockState::AIR);
        if now == was {
            continue;
        }
        let id = facts.release_id(now).ok_or_else(|| format!("missing {}", describe_ours(now)))?;
        out.push_str(&format!("set {x},{y},{z} {id}\n"));
    }
    Ok(())
}

/// A state of ours with no release counterpart, for the error line.
fn describe_ours(state: BlockState) -> String {
    let props = state.properties();
    if props.is_empty() {
        format!("Block{{{}}}", state.block().name())
    } else {
        let mut sorted: Vec<(&str, &str)> = props.to_vec();
        sorted.sort_unstable();
        let body: Vec<String> = sorted.iter().map(|(k, v)| format!("{k}={v}")).collect();
        format!("Block{{{}}}[{}]", state.block().name(), body.join(","))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("light") {
        light::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("weather") {
        std::process::exit(weather::main(&args));
    }
    if args.get(1).map(String::as_str) == Some("place") {
        place::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("move") {
        move_probe::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("portal") {
        portal::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("fall") {
        fall::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("entity_move") {
        entity_move::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("brew") {
        brew::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("enchant") {
        enchant::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("menu_click") {
        menu_click::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("xp") {
        xp::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("waypoint") {
        waypoint::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("border") {
        border::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("loot") {
        loot::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("explosion") {
        explosion::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("combat") {
        combat::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("deathmsg") {
        deathmsg::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("mob_combat") {
        mob_combat::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("targeting") {
        targeting::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("durability") {
        durability::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("usetiming") {
        usetiming::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("item") {
        item::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("effect") {
        effect::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("splash") {
        splash::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("path") {
        std::process::exit(pathfind::main(&args));
    }
    if args.get(1).map(String::as_str) == Some("follow") {
        std::process::exit(follow::main(&args));
    }
    if args.get(1).map(String::as_str) == Some("entity_sync") {
        entity_sync::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("projectile") {
        projectile::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("despawn") {
        despawn::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("spawn") {
        spawn::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("spawn-geometry") {
        spawn::geometry_main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("spawner") {
        spawner::main(&args);
        return;
    }
     if args.get(1).map(String::as_str) == Some("dig") {
        dig::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("recipe") {
        recipe::main(&args);
        return;
    }
    if args.get(1).map(String::as_str) == Some("command_parse") {
        std::process::exit(command_parse::main(&args));
    }
    if args.get(1).map(String::as_str) == Some("command_exec") {
        std::process::exit(command_exec::main(&args));
    }
    if args.len() != 5 || args[1] != "block_update" {
        eprintln!("usage: parity-probe block_update <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let resources = PathBuf::from(&args[2]);
    let facts = match Facts::load(&resources.join("facts.json")) {
        Ok(facts) => facts,
        Err(error) => {
            eprintln!("parity-probe: {error}");
            std::process::exit(2);
        }
    };
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        mc_random::draw_trace::case(index);
        out.push_str(&format!("case {index}\n"));
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(case) => {
                // Per-stream trace context for this case (mirrored by
                // `VanillaBlockUpdateOracle.build`): the level random
                // is stream `level`; `run_scheduled_tick` advances
                // the tick. The `subj` string and the context are
                // skipped entirely when no trace is running, so a
                // non-traced probe allocates nothing per case.
                let _trace_ctx = mc_random::draw_trace::trace_active().then(|| {
                    let subj = match case.get("pos").and_then(serde_json::Value::as_array) {
                        Some(pos) if pos.len() >= 3 => format!(
                            "pos:{},{},{}",
                            pos[0].as_i64().unwrap_or(0),
                            pos[1].as_i64().unwrap_or(0),
                            pos[2].as_i64().unwrap_or(0)
                        ),
                        _ => "chunk:0,0".to_string(),
                    };
                    mc_random::draw_trace::enter(
                        case.get("time").and_then(serde_json::Value::as_i64).unwrap_or(0),
                        case
                            .get("dimension")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("minecraft:overworld"),
                        case.get("mode")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("block_update"),
                        subj,
                        "level",
                    )
                });
                if let Err(error) = run_case(&case, &facts, &mut out) {
                    out.push_str(&format!("error {error}\n"));
                }
            }
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
