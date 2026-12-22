//! `Level` — one loaded dimension as a self-contained value, plus cross-level
//! transition queues (`CrossLevelOp`, `CrossLevelRider`) and pure level helpers.

use beichen_player::entity::store::EntityStore;
use beichen_world::access::PlayerProbe;
use beichen_world::border::WorldBorderState;
use beichen_world::state::World;
use beichen_world::ticks::WorldTicks;
use mc_data::math::{BlockPos, ChunkPos, Vec3};

use crate::misc_state::{EndFightState, RaidsState, SleepStatus, SoundSource, TraderSpawner};
use crate::waypoints::WaypointManager;
use crate::world_state::persist::EntityPersistence;

/// Dimension type id for `minecraft:overworld` (synced registry id).
pub fn overworld_type_id() -> i32 {
    mc_data::synced::entry_id("minecraft:dimension_type", "minecraft:overworld")
        .map(|i| i as i32)
        .unwrap_or(0)
}

/// Worldgen biome preset for a dimension id.
pub fn preset_for(dim: &mc_protocol::Identifier) -> &'static str {
    match (dim.namespace.as_str(), dim.path.as_str()) {
        ("minecraft", "the_nether") => "nether",
        ("minecraft", "the_end") => "end",
        _ => "overworld",
    }
}

pub use beichen_world::LevelId;

/// Entity activation range wake-up budgets. These are transient: every load
/// starts at zero, even when re-opening the same dimension from disk.
#[derive(Default)]
pub struct EarWakeUpRemaining {
    pub animals: i32,
    pub villagers: i32,
    pub monsters: i32,
    pub flying: i32,
}

/// One loaded dimension — `ServerLevel`'s per-level state (see module
/// docs). `id` doubles as the index into `Server::levels`.
///
/// `Send` is required for the `level_parallel` determinism test (one
/// thread per level under `std::thread::scope`); every member type is
/// plain data + owned worker channels, no shared pointers.
pub struct Level {
    pub id: LevelId,
    /// `Level.dimension()` — `minecraft:overworld` etc.
    pub dimension: mc_protocol::Identifier,
    /// `dimension` as a string, cached at construction. Per-tick paths
    /// (snow-golem melt, fire burnout, bee-hive biome rules) need it as `&str`
    /// for the environment-attribute lookup; `Identifier` has no `&str` view, so
    /// calling `to_string()` there would allocate every tick per entity.
    pub dimension_name: String,
    /// `ServerLevel.getWaypointManager()` (`/waypoint`).
    pub waypoints: WaypointManager,
    /// Synced `dimension_type` registry id (join packet `dimensionType`).
    pub dimension_type: i32,
    /// This level's `DimensionType` subset (`dimension.rs`) — portal
    /// scaling, build bounds, sea level for the join packet.
    pub spec: beichen_world::dimension::DimensionSpec,
    /// `ServerLevel.getPoiManager()` — the persisted POI store (`poi/`
    /// region files; `world/entity/ai/village/poi/PoiManager`).
    pub poi: beichen_world::poi::PoiManager,
    /// `ServerLevel.getChunkSource().getGenerator()`'s settings — the live
    /// feature-placement context bone meal / sapling growth runs
    /// `ConfiguredFeature.place` with (`WorldGenLevel` on the `ServerLevel`
    /// itself).
    pub worldgen: mc_worldgen::feature::WorldgenContext,
    /// The runtime worldgen data (W11): the datapack overlay's tables when
    /// packs are applied, the embedded statics otherwise — the feature
    /// registry + biome climates the live growth path resolves against.
    pub worldgen_data: std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>,
    /// The driver `LevelReader.getUncachedNoiseBiome` samples (`ServerLevel`): the live
    /// generator's locator when the level runs one, else a standalone driver of this dimension's
    /// preset. Initialized only after boot has unified the seeds.
    uncached_biomes: std::sync::OnceLock<beichen_world::chunkgen::LocatorHandle>,
    /// Chunk map + level.dat + Anvil I/O + light engine.
    pub world: World,
    /// `blockTicks`/`fluidTicks` + `Level.random`/`randValue`.
    pub world_ticks: WorldTicks,
    /// `ServerLevel.worldBorder`.
    pub border: WorldBorderState,
    /// `entityTickList` — non-player entities living in this level.
    pub entities: EntityStore,
    pub ear_wakeup: EarWakeUpRemaining,
    /// `ServerLevel.players()` in tracking-start order (`ServerLevel`).
    pub player_order: indexmap::IndexSet<i32>,
    /// Pending client `block_update` broadcasts (position-level batching).
    pub block_updates: Vec<BlockPos>,
    /// Pending client `block_entity_data` broadcasts flushed immediately after
    /// `block_updates` so clients never see block-entity NBT before the block
    /// state change at the same position.
    pub pending_block_entities: Vec<(BlockPos, mc_nbt::Compound)>,
    /// `CollectingNeighborUpdater` queue of this level (`LevelAccess::neighbor_queue`).
    pub neighbor_queue: beichen_world::neighbor::NeighborQueue,
    /// `ServerLevel.sleepStatus` (`ServerLevel`) — this level's sleeper
    /// counts, refreshed by `gameplay::sleep::update_sleeping_player_list`.
    pub sleep_status: SleepStatus,
    /// The entity whose action this level is processing: `Server::with_acting` sets it around a player's packet or
    /// block effects, and `LevelAccess::set_acting` around a vibration's delivery. The sounds and level events queued
    /// meanwhile carry it, so a viewer that hides that entity hears and sees none of them.
    pub acting: Option<i32>,
    /// Pressure-plate actors: the player whose action pressed each plate that is still down
    /// (`LevelAccess::keep_plate_actor`). The plate's release click runs on a scheduled tick with no entity; it
    /// carries this player.
    pub plate_actors: rustc_hash::FxHashMap<BlockPos, i32>,
    /// `PersistentEntitySectionManager` state for this level's `entities/`
    /// region files — raw compounds of stored entities with no live model
    /// (see `world::persist`).
    pub persistence: EntityPersistence,
    /// This level's own `data/` folder — `ServerChunkCache`:
    /// `levelStorage.getDimensionPath(level.dimension()).resolve("data")`,
    /// i.e. `<world>/dimensions/minecraft/overworld/data` for the overworld.
    ///
    /// Per-level `SavedData` (`world_border.dat`, `raids.dat`,
    /// `ender_dragon_fight.dat`, `chunk_tickets.dat`) lives HERE, not in the
    /// world root: vanilla keeps the two stores apart (`MinecraftServer`
    /// builds the server-wide one over `LevelResource.DATA` =
    /// `<world>/data`, `ServerChunkCache` the per-level one over the
    /// dimension path + `data`). Writing a level's file to the root left a
    /// vanilla boot of our world unable to find it.
    pub data_dir: std::path::PathBuf,
    /// `EnderDragonPart` eid → owning dragon eid (`ServerLevel.dragonParts`,
    /// `ServerLevel`): parts are never in the entity store,
    /// but attacks/raycasts hit their ids.
    pub dragon_parts: std::collections::HashMap<i32, i32>,
    /// `ServerLevel`'s `WanderingTraderSpawner` state (delay + spawn chance).
    pub trader_spawner: TraderSpawner,
    /// The End boss fight (`ServerLevel.dragonFight`,
    /// `ServerLevel`); `None` until the level's fight data is
    /// loaded on the first fight tick.
    pub dragon_fight: Option<EndFightState>,
    /// `ServerLevel.emptyTime` (`ServerLevel`): consecutive ticks in
    /// which nothing kept the dimension active. See [`Level::empty_time_tick`].
    pub empty_time: i32,
    /// `ServerLevel.getRaids()` (`Raids`) — `None` until the first
    /// raid tick or omen creates/loads `data/minecraft/raids.dat`.
    pub raids: Option<RaidsState>,
    /// HOME POI cache for `RaiderMoveThroughVillageGoal` and the villager
    /// `LocateHidingPlace` (`gameplay::raids`): section key →
    /// (`getInRange(HOME, 64)` positions, the `Server.tick_count` it was
    /// computed at). Entries expire after 20 ticks so a mob crowd reuses one
    /// POI scan per section.
    pub home_pois: std::collections::HashMap<(i32, i32, i32), (Vec<BlockPos>, u64)>,
    /// Paper `chunks.entity-per-chunk-save-limit` map (`short entity id -> cap`,
    /// `< 0` = unlimited). Populated from the level's knobs at boot.
    pub entity_save_limits: std::collections::BTreeMap<String, i32>,
    /// Temporary, plugin-owned regional fluid physics overrides.
    pub fluid_regions: beichen_world::fluid_regions::FluidRegionStore,
}

/// `ServerLevel`: once `emptyTime` reaches this, the level's entity
/// loop (with `checkDespawn`), its dragon fight and its block entities stop.
pub const EMPTY_TIME_LIMIT: i32 = 300;

/// The live-growth worldgen pair of a dimension: the generator-settings
/// `WorldgenContext` (`ServerLevel`'s `ChunkGenerator` view) plus the W11
/// registry overlay (`None` → the embedded vanilla statics). Built per
/// level at boot; `Server::new` rebuilds the context after the sub-level
/// seeds are unified with the overworld's.
fn live_worldgen(
    dimension: &mc_protocol::Identifier,
    seed: i64,
    data: Option<std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>>,
) -> (
    mc_worldgen::feature::WorldgenContext,
    std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>,
) {
    let data = data.unwrap_or_else(|| {
        std::sync::Arc::new(mc_worldgen::worldgen_data::WorldgenData::vanilla())
    });
    let worldgen = mc_worldgen::feature::WorldgenContext::for_preset(
        &data,
        preset_for(dimension),
        seed,
    );
    (worldgen, data)
}

/// `ServerChunkCache`: `levelStorage.getDimensionPath(level.dimension())
/// .resolve("data")`, where `getDimensionPath` is
/// `DimensionType.getStorageFolder(key, levelDirectory)` — the 26.2 layout puts
/// every dimension, the overworld included, under
/// `<world>/dimensions/<namespace>/<path>`.
///
/// So a level's own `SavedData` (`world_border.dat`, `raids.dat`,
/// `ender_dragon_fight.dat`) lives at
/// `<world>/dimensions/minecraft/overworld/data/minecraft/world_border.dat`.
/// The world root's `data/` is the SERVER-WIDE store (`MinecraftServer`,
/// `LevelResource.DATA`): `game_rules.dat`, `weather.dat`, `scoreboard.dat`,
/// `world_clocks.dat`. The oracle's own world has exactly this split.
pub fn level_data_dir(world_dir: &std::path::Path, dimension: &mc_protocol::Identifier) -> std::path::PathBuf {
    // `world_dir` is the WORLD ROOT for the overworld (opened at
    // `config.world_dir`) but the DIMENSION FOLDER for a sub-level (opened at
    // `<root>/dimensions/<ns>/<path>`, `server.rs`'s createLevels loop), so
    // appending the dimension path to both would double it for the nether and
    // the end.
    let already_the_dimension = world_dir
        .file_name()
        .is_some_and(|n| n == dimension.path.as_str())
        && world_dir
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == dimension.namespace.as_str());
    if already_the_dimension {
        return world_dir.join("data");
    }
    world_dir
        .join("dimensions")
        .join(&dimension.namespace)
        .join(&dimension.path)
        .join("data")
}

impl Level {
    /// `MinecraftServer.createLevels` entry — one loaded dimension with its
    /// resolved `DimensionType` spec and a fresh per-level state bundle.
    /// `worldgen_data` is the world's W11 registry overlay (`None` = the
    /// embedded vanilla statics); the live growth path
    /// (`gameplay::live_features`) places worldgen features through
    /// `worldgen`/`worldgen_data`.
    pub fn new(
        id: LevelId,
        dimension: mc_protocol::Identifier,
        spec: beichen_world::dimension::DimensionSpec,
        world: World,
        worldgen_data: Option<std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    ) -> Self {
        let poi = beichen_world::poi::PoiManager::new(&world.dir, world.range);
        let data_dir = level_data_dir(&world.dir, &dimension);
        let (worldgen, worldgen_data) = live_worldgen(&dimension, world.level_dat.seed, worldgen_data);
        let dimension_name = dimension.to_string();
        Self {
            id,
            dimension,
            dimension_name,
            waypoints: Default::default(),
            dimension_type: spec.dimension_type,
            spec,
            poi,
            worldgen,
            worldgen_data,
            uncached_biomes: Default::default(),
            world,
            world_ticks: WorldTicks::new(),
            border: WorldBorderState::default(),
            entities: EntityStore::default(),
            ear_wakeup: Default::default(),
            player_order: Default::default(),
            block_updates: Vec::new(),
            pending_block_entities: Vec::new(),
            neighbor_queue: Default::default(),
            sleep_status: Default::default(),
            acting: None,
            plate_actors: Default::default(),
            persistence: EntityPersistence::default(),
            data_dir,
            dragon_parts: std::collections::HashMap::new(),
            trader_spawner: Default::default(),
            dragon_fight: None,
            empty_time: 0,
            raids: None,
            home_pois: std::collections::HashMap::new(),
            entity_save_limits: std::collections::BTreeMap::new(),
            fluid_regions: Default::default(),
        }
    }

    /// `MinecraftServer.createLevels` overworld entry — dimension id +
    /// type resolved from the synced registries.
    pub fn overworld(world: World) -> Self {
        let poi = beichen_world::poi::PoiManager::new(&world.dir, world.range);
        let data_dir = level_data_dir(
            &world.dir,
            &mc_protocol::Identifier::new("minecraft", "overworld"),
        );
        let (worldgen, worldgen_data) = live_worldgen(
            &mc_protocol::Identifier::new("minecraft", "overworld"),
            world.level_dat.seed,
            None,
        );
        Self {
            id: LevelId::OVERWORLD,
            dimension: mc_protocol::Identifier::new("minecraft", "overworld"),
            dimension_name: "minecraft:overworld".to_string(),
            waypoints: Default::default(),
            dimension_type: overworld_type_id(),
            spec: beichen_world::dimension::DimensionSpec::for_dimension("minecraft:overworld"),
            poi,
            worldgen,
            worldgen_data,
            uncached_biomes: Default::default(),
            world,
            world_ticks: WorldTicks::new(),
            border: WorldBorderState::default(),
            entities: EntityStore::default(),
            ear_wakeup: Default::default(),
            player_order: Default::default(),
            block_updates: Vec::new(),
            pending_block_entities: Vec::new(),
            neighbor_queue: Default::default(),
            sleep_status: Default::default(),
            acting: None,
            plate_actors: Default::default(),
            persistence: EntityPersistence::default(),
            data_dir,
            dragon_parts: std::collections::HashMap::new(),
            trader_spawner: Default::default(),
            dragon_fight: None,
            empty_time: 0,
            raids: None,
            home_pois: std::collections::HashMap::new(),
            entity_save_limits: std::collections::BTreeMap::new(),
            fluid_regions: Default::default(),
        }
    }

    /// `ServerLevel.tick`'s `emptyTime` step (`ServerLevel`):
    /// a keep-active level resets the counter, then it advances.
    /// `keeps_active` is `chunkSource.hasActiveTickets()`, see
    /// [`Level::keeps_dimension_active`].
    pub fn empty_time_tick(&mut self, keeps_active: bool) {
        if keeps_active {
            self.reset_empty_time();
        }
        self.empty_time = self.empty_time.wrapping_add(1);
    }

    /// `ServerLevel.resetEmptyTime` (`ServerLevel`), also run when
    /// an entity or player changes into this level (`Entity`,
    /// `ServerPlayer`).
    pub fn reset_empty_time(&mut self) {
        self.empty_time = 0;
    }

    /// `ServerLevel.tick`'s entity and block-entity gate (`emptyTime < 300`).
    pub fn entities_tick(&self) -> bool {
        self.empty_time < EMPTY_TIME_LIMIT
    }

    /// Swap this level's worldgen data, live-feature `WorldgenContext`, dimension
    /// spec/wire id, and active `ChunkGenerator` pool after `/reload` or
    /// `/datapack enable|disable` (P1-02 + P2-10).
    pub fn reload_worldgen(
        &mut self,
        data: Option<std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>>,
        set: Option<&mc_data::registry_set::RegistrySet>,
    ) {
        let (worldgen, worldgen_data) =
            live_worldgen(&self.dimension, self.world.level_dat.seed, data.clone());
        self.worldgen = worldgen;
        self.worldgen_data = worldgen_data;
        self.uncached_biomes = std::sync::OnceLock::new();
        self.spec = beichen_world::dimension::DimensionSpec::for_dimension_with_set(
            &self.dimension_name,
            set,
        );
        self.dimension_type = self.spec.dimension_type;
        if let Some(old_gen) = self.world.generator.take() {
            let new_gen = old_gen.respawn_with_data(data);
            drop(old_gen);
            self.world.generator = Some(new_gen);
        }
    }

    /// `ServerChunkCache.hasActiveTickets` → `TicketStorage.shouldKeepDimensionActive`
    /// (`TicketStorage`): only ticket types flagged
    /// `FLAG_KEEP_DIMENSION_ACTIVE` count (`TicketType`). Those are
    /// FORCED, PORTAL, ENDER_PEARL and PLAYER_SIMULATION (`TicketType`);
    /// this port models all four:
    /// * PLAYER_SIMULATION: one per player in the level
    ///   (`DistanceManager.addPlayer`, `DistanceManager`), passed in as
    ///   `has_players`;
    /// * FORCED: `/forceload` (`World::force_loaded`, `ServerLevel.setChunkForced`);
    /// * PORTAL: a live `Entity.placePortalTicket` ticket
    ///   (`Entity`, timeout 300) — the nether/End arrival keeps
    ///   the destination simulated while the traveller's client loads;
    /// * ENDER_PEARL: a live pearl ticket
    ///   (`ServerPlayer.placeEnderPearlTicket`, `ServerPlayer`,
    ///   timeout 40) — a pearl in flight keeps its level ticking.
    ///
    /// The game-mode residency pins (`World::force_loaded_mode`) are plugin-style
    /// tickets: Paper's `PLUGIN_TICKET` is `FLAG_LOADING | FLAG_SIMULATION` with no
    /// keep-active flag (`TicketType`), and Java's `getChunkAtAsync`
    /// leaves no ticket at all. They keep chunks resident but not the dimension
    /// active. The dragon ticket is `TicketType.DRAGON` (`flags` 6, no
    /// keep-active bit) and likewise does not count.
    pub fn keeps_dimension_active(&self, has_players: bool) -> bool {
        has_players
            || !self.world.force_loaded.is_empty()
            || !self.world.portal_tickets().is_empty()
            || !self.world.ender_pearl_tickets().is_empty()
    }

    /// `TicketStorage` SavedData load: the level's `data/minecraft/
    /// chunk_tickets.dat` (`ServerChunkCache`). Vanilla reads
    /// the saved tickets as deactivated and `prepareLevels` reactivates them
    /// before the first tick (`MinecraftServer`,
    /// `TicketStorage.activateAllDeactivatedTickets`), so each restored
    /// FORCED chunk is queued for load here, as `/forceload add` does.
    /// Registers the saved ticks of the chunks installed since the last call in the level's scheduler
    /// (`LevelChunk` → `LevelTicks.addContainer`): a generated chunk's leaf updates run as scheduled ticks.
    pub fn install_chunk_ticks(&mut self) {
        for (_, blocks, fluids) in self.world.take_installed_ticks() {
            self.world_ticks.install_saved_ticks(&blocks, &fluids);
        }
    }

    pub fn load_chunk_tickets(&mut self) {
        for cp in beichen_world::saved_data::read_chunk_tickets(&self.data_dir) {
            if self.world.force_loaded.insert(cp) {
                self.world.request_load(cp);
            }
        }
        // Restored tickets are not dirty — the file already holds them
        // (`SavedData.load` never sets dirty, `SavedData`).
        self.world.saved_forced = self.world.force_loaded.clone();
    }

    /// `TicketStorage` SavedData save into this level's own `data/` folder.
    /// Gated like vanilla: `SavedDataStorage.scheduleSave` only writes the
    /// entries `SavedData.isDirty` marks (`SavedDataStorage`), so an
    /// unchanged forced set costs a set compare, not an NBT encode.
    pub fn save_chunk_tickets(&mut self) {
        if self.world.saved_forced == self.world.force_loaded {
            return;
        }
        beichen_world::saved_data::save_chunk_tickets(&self.data_dir, &self.world.force_loaded);
        self.world.saved_forced = self.world.force_loaded.clone();
    }

    /// `ServerLevel.getUncachedNoiseBiome` (`ServerLevel`) at a quart, the fallback of
    /// `LevelReader.getNoiseBiome` for a column whose chunk is not loaded (`LevelReader`).
    pub fn uncached_noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        self.noise_biome_locator().uncached_noise_biome(quart_x, quart_y, quart_z)
    }

    pub fn prewarm_noise_biome(&self) {
        self.noise_biome_locator().prewarm_biome_probe();
    }

    fn noise_biome_locator(&self) -> &beichen_world::chunkgen::LocatorHandle {
        self.uncached_biomes.get_or_init(|| match self.world.generator.as_ref() {
            Some(generator) => generator.locator(),
            None => beichen_world::chunkgen::LocatorHandle::standalone_with_config(
                self.worldgen.seed,
                preset_for(&self.dimension),
                Some(self.worldgen_data.clone()),
                self.spec.min_y,
                self.spec.max_y - self.spec.min_y,
                self.world.worldgen_config,
            ),
        })
    }
}

/// Paper `Block.isDestroyable()` (`Block` #0, `Block`):
/// the permanent blocks — barrier, bedrock, end portal / end portal frame /
/// end gateway, command blocks, structure block, jigsaw — are not destroyable
/// unless `unsupportedSettings.allowPermanentBlockBreakExploits` is on.
/// Vanilla has no such gate (`KnobBase::Vanilla` → always destroyable), so the
/// guard sits behind the base knob. Used by [`LevelCtx::destroy_block`]; the
/// explosion block filter (`ServerExplosion`, `ServerExplosion
/// .explode` — the `!block.isDestroyable() → continue` skip) needs the same
/// predicate at its call site.
pub fn is_destroyable(knobs: &beichen_paper::Knobs, block: mc_data::block::Block) -> bool {
    if knobs.base == beichen_paper::KnobBase::Vanilla {
        return true;
    }
    if knobs.paper_global.allow_permanent_block_break_exploits {
        return true;
    }
    !matches!(
        block.name(),
        "minecraft:barrier"
            | "minecraft:bedrock"
            | "minecraft:end_portal_frame"
            | "minecraft:end_portal"
            | "minecraft:end_gateway"
            | "minecraft:command_block"
            | "minecraft:repeating_command_block"
            | "minecraft:chain_command_block"
            | "minecraft:structure_block"
            | "minecraft:jigsaw"
    )
}

/// `Entity.isIgnoringBlockTriggers` (`Entity`) for the store's kinds: bats (`Bat`), markers
/// (`Marker`), marker armor stands (`ArmorStand`), displays (`Display`), interactions
/// (`Interaction`) and ominous item spawners (`OminousItemSpawner`). Pressure plates
/// (`BasePressurePlateBlock`) and tripwires (`TripWireBlock`) both filter on it.
pub fn ignores_block_triggers(data: &beichen_player::entity::store::EntData) -> bool {
    use beichen_player::entity::store::EntData;
    match data {
        EntData::Mob(m) => m.type_name() == "minecraft:bat",
        EntData::ArmorStand { marker, .. } => *marker,
        EntData::Marker | EntData::OminousItemSpawner { .. } | EntData::Interaction { .. } | EntData::Display { .. } => true,
        _ => false,
    }
}

/// The knob set of level `id`: its entry in `per_level` (the resolved
/// `worlds:` overlay, `None` = no overlay) or `global`. An index into the
/// parallel `Vec`, never a lookup and never a clone; destructured `Server`
/// call sites use it where a `&Server` method cannot be borrowed.
#[inline]
pub fn knobs_of_level<'a>(
    per_level: &'a [Option<beichen_paper::Knobs>],
    global: &'a beichen_paper::Knobs,
    id: LevelId,
) -> &'a beichen_paper::Knobs {
    per_level[id.0 as usize].as_ref().unwrap_or(global)
}

/// A deferred move across `Server::levels` — pushed by gameplay code when
/// the destination is another dimension and drained by the `CROSS_LEVEL`
/// system (after `GAME_HOOK`).
pub enum CrossLevelOp {
    /// `ServerPlayer.teleportTo(ServerLevel, …)` — player crossing levels.
    /// A same-level op falls through to `teleport_player`, and a real
    /// cross-level op runs `Server::change_level` (the Respawn sequence).
    MovePlayer { eid: i32, to: LevelId, pos: Vec3, yaw: f32, pitch: f32 },
    /// `Entity.changeDimension` — move a non-player entity between the
    /// per-level entity stores under a fresh eid.
    ///
    /// `rot` = the `teleportSetPosition` destination `(yRot, xRot)`; a
    /// `ROTATION`-relative transition resolves it absolutely before it is
    /// pushed, so this is always an absolute pair. `stop_riding` is
    /// `transition.asPassenger() == false` (`Entity`).
    /// `remount` = the riders this entity carries through the trip
    /// (`teleportCrossDimension` re-seats every surviving passenger on the
    /// NEW entity, `Entity`). `ticket` + `place_ticket` are the
    /// `postTeleportTransition` (`TeleportTransition`).
    MoveEntity {
        eid: i32,
        from: LevelId,
        to: LevelId,
        pos: Vec3,
        vel: Vec3,
        rot: Option<(f32, f32)>,
        stop_riding: bool,
        riders: Vec<CrossLevelRider>,
        ticket: Option<mc_data::math::BlockPos>,
        place_ticket: bool,
    },
    /// `Level.playSound` queued behind a cross-level move: a pearl's teleport sound
    /// (`ThrownEnderpearl`), broadcast at flush time so the moved owner is in the audience.
    Sound {
        level: LevelId,
        name: &'static str,
        pos: Vec3,
        source: SoundSource,
        volume: f32,
        pitch: f32,
        actor: i32,
    },
}

/// One ejected passenger's own `TeleportTransition` — the
/// `calculatePassengerTransition` result (`Entity`) the
/// vehicle's cross-dimension move re-seats afterwards
/// (`Entity`).
pub struct CrossLevelRider {
    pub eid: i32,
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
}

/// A refused rider's compound with the passenger transition applied (`Entity.calculatePassengerTransition`,
/// `Entity`) and cascaded down its own riders: `new_pos` for the rider itself and, with a rotation in
/// the move, `transition.yRot + (rider.yRot - vehicle.yRot)` (`old_rot` is the vehicle's rotation before the move).
pub fn transition_refused_rider(raw: &mc_nbt::Compound, new_pos: Vec3, rot: Option<(f32, f32)>, old_rot: (f32, f32)) -> mc_nbt::Compound {
    let mut tag = raw.clone();
    let (ry, rx) = beichen_player::entity::nbt::read_rot(raw.get("Rotation")).unwrap_or((0.0, 0.0));
    shift_rider_tree(&mut tag, new_pos, rot.map(|(yaw, pitch)| (yaw + (ry - old_rot.0), pitch + (rx - old_rot.1))));
    tag
}

/// `Entity.calculatePassengerTransition` (`Entity`) applied to a rider kept as NBT, and cascaded down its
/// own `Passengers`: each level takes its parent's new position plus its old offset from that parent, and its parent's
/// new rotation plus its old rotation delta. `new_rot` is `None` for a move that carries no rotation. The seat is set
/// from the mounted vehicle afterwards (`passengers::seat_entity_rider`), so the position written here only has to
/// keep the tracker baseline near the destination.
pub fn shift_rider_tree(tag: &mut mc_nbt::Compound, new_pos: Vec3, new_rot: Option<(f32, f32)>) {
    use beichen_player::entity::nbt::{read_rot, read_vec3, rot_tag, vec3_tag};
    let old_pos = read_vec3(tag.get("Pos")).unwrap_or_default();
    let old_rot = read_rot(tag.get("Rotation")).unwrap_or((0.0, 0.0));
    tag.insert("Pos", vec3_tag(new_pos));
    if let Some((yaw, pitch)) = new_rot {
        tag.insert("Rotation", rot_tag(yaw, pitch));
    }
    let Some(list) = tag.get_list("Passengers") else {
        return;
    };
    let mut children = Vec::with_capacity(list.len());
    for i in 0..list.len() {
        let Some(child) = list.get_compound(i) else { continue };
        let mut child = child.clone();
        let child_pos = read_vec3(child.get("Pos")).unwrap_or_default();
        let (cy, cp) = read_rot(child.get("Rotation")).unwrap_or((0.0, 0.0));
        shift_rider_tree(
            &mut child,
            Vec3::new(new_pos.x + (child_pos.x - old_pos.x), new_pos.y + (child_pos.y - old_pos.y), new_pos.z + (child_pos.z - old_pos.z)),
            new_rot.map(|(yaw, pitch)| (yaw + (cy - old_rot.0), pitch + (cp - old_rot.1))),
        );
        children.push(mc_nbt::Tag::Compound(child));
    }
    tag.insert("Passengers", mc_nbt::Tag::List(mc_nbt::List::from_vec(children)));
}


/// Whether spectators load and simulate chunks (`beichen.spectators.chunk-loading`). `paper`, the default, always does.
/// `vanilla` follows `spectators_generate_chunks`, which `ChunkMap.skipPlayer` (`ChunkMap`) reads.
pub fn spectators_load_chunks(
    gamerules: &rustc_hash::FxHashMap<String, i64>,
    knobs: &beichen_paper::Knobs,
) -> bool {
    match knobs.beichen.spectators.chunk_loading {
        beichen_paper::SpectatorChunkLoading::Paper => true,
        beichen_paper::SpectatorChunkLoading::Vanilla => beichen_world::gamerules::get_bool(
            gamerules,
            beichen_world::gamerules::rules::SPECTATORS_GENERATE_CHUNKS,
        ),
    }
}

/// The `PLAYER_SIMULATION` ticket sources of a level's probes. While `spectators_load` is false a spectator is skipped
/// (`ChunkMap.skipPlayer`, `ChunkMap`): `updatePlayerStatus` adds its `DistanceManager` entry only when
/// `!ignored`, and `move` re-tests that on a game-mode or rule change. The snapshot is
/// rebuilt from the live probes every tick, so both changes land on the next tick. Chunk tracking is not filtered:
/// vanilla still tracks an ignored player (`updateChunkTracking`), and that only sends chunks that are loaded anyway.
pub fn ticket_player_chunks<'p>(
    probes: &'p [PlayerProbe],
    spectators_load: bool,
) -> impl Iterator<Item = ChunkPos> + 'p {
    probes.iter().filter(move |p| spectators_load || !p.spectator).map(|p| p.chunk)
}

