//! Disjoint state domains shared across the BeichenMC crate DAG.
//!
//! `Server` in `beichen-server` owns these five structs directly with zero
//! `Deref` hacks. `RuntimeServices<Cmds = ()>` parameterizes the command
//! dispatcher, `WorldSet::mob_ai` uses an opaque [`StateSlot`] (keeping `mc-ai`
//! out of `beichen-state`), and `RuntimeServices::db` uses an opaque [`DbSlot`]
//! (keeping `mysql_async` out of `beichen-state` and `beichen-server`).

use std::any::Any;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::AtomicBool;

use beichen_net::config::{Config, OpsFile};
use beichen_net::{ConnId, NetEvent, NetShared};
use beichen_paper::Knobs;
use beichen_player::Player;
use beichen_player::conn::ConnExt;
use beichen_player::entity::EntityTracker;
use beichen_player::entity::store::{EntData, EntityStore, NonPlayerEntity, ThrowableKind};
use beichen_world::World;
use beichen_world::access::LootStream;
use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_nbt::Compound;
use mc_protocol::Encode as _;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_random::{GameRng, LegacyRandomSource};
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::advancements::AdvancementStore;
use crate::anticheat::AnticheatRuntime;
use crate::boss_bar::BossBar;
use crate::command_storage::CommandStorage;
use crate::custom_bossbars::CustomBossEvents;
use crate::entity_sync::EntitySyncIndex;
use crate::entity_util::{
    biome_is_world, encode_set_equipment, encode_stand_equipment, entity_sound_source_of, fluid_state, hand_slot,
    is_sensitive_to_water_entity, light_at_of, mob_entity_info_of, mob_in_rain_in,
    mob_in_water_or_rain_in, no_collision_in_world, player_entity_info_of,
    player_in_water_or_rain_in, random_teleport_landing_in,
};
use crate::features::{FeatureSet, Profile as ServerProfile, SystemEntry};
use crate::functions::{FunctionLibrary, TimerQueue};
use crate::gui::GuiState;
use crate::hooks::{DeathInfo, EventKind, EventMask, GameSlot, HostOps};
use crate::item_modifier_library::ItemModifierLibrary;
use crate::level::{Level, LevelId, knobs_of_level};
use crate::maps::MapStore;
use crate::misc_state::{
    CatSpawner, ContainerOpenerState, PatrolSpawner, PhantomSpawner, PlayerDamageEvent,
    SoundSource, VillageSiege,
};
use crate::predicate_library::PredicateLibrary;
use crate::pregen::PregenTasks;
use crate::profile::Profile;
use crate::profiler::{Profiling, ViewerMsg};
use crate::region_jobs::RegionJobs;
use crate::replay::ServerReplayState;
use crate::schematic_baker::SchematicBaker;
use crate::scoreboard::Scoreboard;
use crate::stopwatches::Stopwatches;
use crate::tick_stats::{AutosaveCycle, TickStats};
use crate::tickrate::TickRateManager;
use crate::tier2::Tier2Pool;
use crate::usercache::UserCache;
use crate::waypoints::WaypointManager;

pub use crate::effects::{EffectBatch, EffectQueue};

/// Opaque typed state slot (`Send`) used for downstream-crate scratch buffers
/// like `MobAiScratch` so `beichen-state` never depends on `mc-ai` or `mobs/`.
#[derive(Default)]
pub struct StateSlot {
    inner: Option<Box<dyn Any + Send>>,
}

impl StateSlot {
    pub fn empty() -> Self {
        Self { inner: None }
    }

    pub fn new<T: Any + Send>(val: T) -> Self {
        Self { inner: Some(Box::new(val)) }
    }

    pub fn get<T: Any + Send>(&self) -> Option<&T> {
        self.inner.as_deref()?.downcast_ref::<T>()
    }

    pub fn get_mut<T: Any + Send>(&mut self) -> Option<&mut T> {
        self.inner.as_deref_mut()?.downcast_mut::<T>()
    }

    pub fn get_or_insert_with<T: Any + Send>(&mut self, f: impl FnOnce() -> T) -> &mut T {
        if self.inner.as_ref().is_none_or(|b| !b.is::<T>()) {
            self.inner = Some(Box::new(f()));
        }
        self.inner.as_deref_mut().and_then(|b| b.downcast_mut::<T>()).expect("just inserted")
    }
}

/// Opaque typed slot (`Send + Sync`) for database handles (`DbService`),
/// keeping `mysql_async` completely out of `beichen-state`.
#[derive(Default)]
pub struct DbSlot {
    inner: Option<Box<dyn Any + Send + Sync>>,
}

impl DbSlot {
    pub fn empty() -> Self {
        Self { inner: None }
    }

    pub fn new<T: Any + Send + Sync>(val: T) -> Self {
        Self { inner: Some(Box::new(val)) }
    }

    pub fn get<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.inner.as_deref()?.downcast_ref::<T>()
    }

    pub fn get_mut<T: Any + Send + Sync>(&mut self) -> Option<&mut T> {
        self.inner.as_deref_mut()?.downcast_mut::<T>()
    }

    pub fn get_or_insert_with<T: Any + Send + Sync>(&mut self, f: impl FnOnce() -> T) -> &mut T {
        if self.inner.as_ref().is_none_or(|b| !b.is::<T>()) {
            self.inner = Some(Box::new(f()));
        }
        self.inner.as_deref_mut().and_then(|b| b.downcast_mut::<T>()).expect("just inserted")
    }
}

/// Core server configuration, clocks, registries, datapacks, RNG, and lifecycle.
pub struct ServerCore {
    pub config: Config,
    pub profile: ServerProfile,
    pub features: FeatureSet,
    pub knobs: beichen_paper::Knobs,
    pub level_knobs: Vec<Option<beichen_paper::Knobs>>,
    pub behaviors: beichen_world::blocks::BlockBehaviors,
    pub systems: Vec<SystemEntry>,
    pub ops: OpsFile,
    pub usercache: UserCache,
    pub tick_count: u64,
    pub tickrate: TickRateManager,
    pub stats: TickStats,
    pub millis_base: std::time::Instant,
    pub gamerules: FxHashMap<String, i64>,
    pub weather_rain: bool,
    pub weather_thunder: bool,
    pub rng_seed: Option<u64>,
    pub rng_base: u64,
    pub rng_counter: std::cell::Cell<u64>,
    pub sound_seed_counter: std::cell::Cell<u64>,
    pub next_eid: i32,
    /// Next synthetic `ConnId` for server-side virtual players (bots), high-bit
    /// separated from `NetShared::next_conn` so ids never collide.
    pub next_bot_conn: u64,
    pub tnt_this_tick: i32,
    pub player_idle_timeout: i32,
    pub enchantments: Arc<mc_rules::enchant::Enchantments>,
    pub random_sequences: beichen_world::random_sequences::RandomSequences,
    pub command_storage: CommandStorage,
    pub functions: FunctionLibrary,
    pub scheduled_events: TimerQueue,
    pub stopwatches: Stopwatches,
    pub predicates: PredicateLibrary,
    pub dialogs: HashMap<String, mc_nbt::Compound>,
    pub item_modifiers: ItemModifierLibrary,
    pub loot_tables: Arc<mc_loot::LootTables>,
    pub maps: MapStore,
    pub debug_done: bool,
    pub stopping: Arc<AtomicBool>,
    /// Set when the supervisor triggers a zero-drop hot-restart takeover so the
    /// tick loop exits at a clean tick boundary without running `close_world` disconnects.
    pub handoff_armed: Arc<AtomicBool>,
}

/// Loaded dimensions, container openers, custom spawners, arena snapshots,
/// autosave coordination, and opaque mob AI scratch slot.
pub struct WorldSet {
    pub levels: Vec<Level>,
    pub chest_open_counts: HashMap<(LevelId, mc_data::math::BlockPos), i32>,
    pub container_opener_states: HashMap<(LevelId, mc_data::math::BlockPos), ContainerOpenerState>,
    pub container_rechecks: Vec<((LevelId, mc_data::math::BlockPos), i64)>,
    pub sign_editors: HashMap<(LevelId, mc_data::math::BlockPos), uuid::Uuid>,
    pub patrol_spawner: PatrolSpawner,
    pub phantom_spawner: PhantomSpawner,
    pub cat_spawner: CatSpawner,
    pub village_siege: VillageSiege,
    pub arena_snapshots: beichen_world::snapshot::ArenaSnapshotStore,
    pub autosave_cycle: Option<AutosaveCycle>,
    pub mob_ai: StateSlot,
    pub probe_scratch: Vec<beichen_world::access::PlayerProbe>,
}

/// Online players, lookup indices, visibility/chat/scoreboard/advancements,
/// entity tracker, entity sync index, bossbars, combat/death logs, and baselines.
pub struct PlayerSet {
    pub players: FxHashMap<i32, Player>,
    pub player_uuid_index: FxHashMap<uuid::Uuid, i32>,
    pub player_name_index: FxHashMap<String, Vec<i32>>,
    pub conn_eid: HashMap<ConnId, i32>,
    pub player_push_scratch: Vec<(LevelId, ConnId, i32)>,
    pub player_ids_scratch: Vec<i32>,
    pub hidden_by_default: BTreeSet<uuid::Uuid>,
    pub movement_bypass_players: FxHashSet<uuid::Uuid>,
    pub last_whisper_partner: FxHashMap<uuid::Uuid, uuid::Uuid>,
    pub advancements: AdvancementStore,
    pub scoreboard: Scoreboard,
    pub team_chat: FxHashSet<uuid::Uuid>,
    pub chat_team_prefix: Option<String>,
    pub tracker: EntityTracker,
    pub entity_sync: EntitySyncIndex,
    pub custom_bossbars: CustomBossEvents,
    pub wither_bars: HashMap<i32, BossBar>,
    pub last_attacker: HashMap<i32, (i32, u64)>,
    pub player_damage_log: Vec<PlayerDamageEvent>,
    pub player_autosave: VecDeque<i32>,
    pub pending_permission: Vec<i32>,
    pub pending_death_events: Vec<DeathInfo>,
    pub inventory_baseline: HashMap<i32, Vec<mc_protocol::item::Slot>>,
    pub ender_baseline: HashMap<i32, Vec<mc_protocol::item::Slot>>,
    pub portal_trusted: FxHashSet<i32>,
    /// Number of currently spawned server-side virtual players (`p.is_bot`),
    /// kept in sync on spawn/remove so human counts and bot fast-paths are O(1).
    pub bot_count: usize,
}

impl PlayerSet {
    /// Broadcast a pre-encoded packet body to every online player.
    pub fn broadcast_raw(&self, id: i32, body: Bytes) {
        for p in self.players.values() {
            p.conn.send_shared(id, body.clone());
        }
    }

    /// Broadcast a non-overlay system chat line to every online player.
    pub fn broadcast_system_chat(&self, content: Text) {
        let pkt = cbui::SystemChat { content, overlay: false };
        for p in self.players.values() {
            p.conn.send(cbui::SystemChat::ID, &pkt);
        }
    }
}

/// Network channels, command dispatcher (`commands: StateSlot`), background jobs,
/// anticheat, replay, profiling/telemetry, and plugin/database handles.
pub struct RuntimeServices {
    pub net: Arc<NetShared>,
    pub shared_net: Arc<NetShared>,
    pub inbound_rx: crossbeam_channel::Receiver<NetEvent>,
    pub pending_spawns: Vec<(ConnId, tokio::sync::oneshot::Sender<()>)>,
    pub pending_spawn_conns: FxHashSet<ConnId>,
    pub deferred_commands: Vec<(String, String, tokio::sync::oneshot::Sender<String>)>,
    pub parked_events: VecDeque<NetEvent>,
    pub commands: StateSlot,
    pub region_jobs: RegionJobs,
    pub pregen: PregenTasks,
    pub anticheat: AnticheatRuntime,
    pub replay: ServerReplayState,
    pub tick_profile: Profile,
    pub tier2: Tier2Pool,
    pub profiler: Option<Profiling>,
    pub viewer_tx: tokio::sync::mpsc::UnboundedSender<ViewerMsg>,
    pub viewer_rx: tokio::sync::mpsc::UnboundedReceiver<ViewerMsg>,
    pub telemetry: Arc<beichen_telemetry::TelemetryEngine>,
    pub metrics_http: Option<beichen_telemetry::MetricsHttpServer>,
    pub game: GameSlot,
    pub listen_mask: EventMask,
    pub base_listen_mask: EventMask,
    pub native_listen_mask: EventMask,
    /// Last native portal-handler identity version seen (see
    /// `HostOps::set_native_portal_handler_version`); 0 = none published yet.
    pub native_portal_handler_version: u64,
    pub plugin_commands: Vec<String>,
    /// Bukkit/Paper `commands.yml` aliases: lowercase alias name → target templates.
    pub command_aliases: std::collections::BTreeMap<String, Vec<String>>,
    pub plugin_guis: GuiState,
    pub plugin_prewarm: Option<crate::hooks::PluginPrewarmHandle>,
    pub schematic_baker: SchematicBaker,
    pub db: DbSlot,
    pub updates: crate::update_check::UpdateState,
    /// Optional callback installed by `--worker` mode so `/hotrestart` forwards
    /// `RequestHotRestart` over the supervisor control socket. The callback
    /// deliberately takes no executable path: the supervisor alone chooses
    /// the standby binary from its trusted configuration.
    pub hot_restart_request:
        Option<Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>>,
    /// Serialized per-plugin hot-restart state blobs captured by `on-hot-save()`
    /// immediately before quiesce so `capture_snapshot` embeds them in `memfd`.
    pub pending_plugin_hot_states: Vec<(String, Vec<u8>)>,
}

/// Concrete server state aggregating all five disjoint domains.
///
/// Gameplay crates (`beichen-combat`, `beichen-gameplay-world`, `beichen-mobs`)
/// take `&mut ServerState` / `&ServerState` directly instead of generic
/// `<H: *Host>` parameters, compiling concrete machine code inside their own
/// `.rlib`s with zero field-access vtable indirection.
pub struct ServerState {
    pub core: ServerCore,
    pub worlds: WorldSet,
    pub players: PlayerSet,
    pub services: RuntimeServices,
    pub effects: EffectQueue,
}

static HOST_OPS_CASTER: OnceLock<(
    fn(&ServerState) -> &dyn HostOps,
    fn(&mut ServerState) -> &mut dyn HostOps,
)> = OnceLock::new();

/// Register the `ServerState` -> `dyn HostOps` projection once at `Server::new`.
pub fn register_host_ops_caster(
    as_ref: fn(&ServerState) -> &dyn HostOps,
    as_mut: fn(&mut ServerState) -> &mut dyn HostOps,
) {
    let _ = HOST_OPS_CASTER.set((as_ref, as_mut));
}

impl crate::boss_bar::PlayerLookup for ServerState {
    #[inline]
    fn lookup_player(&self, eid: i32) -> Option<&Player> {
        self.players.players.get(&eid)
    }
}

impl ServerState {
    /// Primary split-borrow accessor across all five disjoint domains.
    #[inline]
    pub fn split_mut(
        &mut self,
    ) -> (
        &mut ServerCore,
        &mut WorldSet,
        &mut PlayerSet,
        &mut RuntimeServices,
        &mut EffectQueue,
    ) {
        for l in &mut self.worlds.levels {
            l.waypoints.snaps_valid = false;
        }
        (
            &mut self.core,
            &mut self.worlds,
            &mut self.players,
            &mut self.services,
            &mut self.effects,
        )
    }

    #[inline]
    pub fn state_split_mut(
        &mut self,
    ) -> (&mut ServerCore, &mut WorldSet, &mut PlayerSet, &mut EffectQueue) {
        for l in &mut self.worlds.levels {
            l.waypoints.snaps_valid = false;
        }
        (&mut self.core, &mut self.worlds, &mut self.players, &mut self.effects)
    }

    #[inline]
    pub fn as_host_ops(&self) -> &dyn HostOps {
        (HOST_OPS_CASTER
            .get()
            .expect("Server::new registers host_ops caster")
            .0)(self)
    }

    #[inline]
    pub fn as_host_ops_mut(&mut self) -> &mut dyn HostOps {
        (HOST_OPS_CASTER
            .get()
            .expect("Server::new registers host_ops caster")
            .1)(self)
    }

    // ---- Direct inline domain accessors (zero vtable) ----

    #[inline]
    pub fn core(&self) -> &ServerCore {
        &self.core
    }

    #[inline]
    pub fn core_mut(&mut self) -> &mut ServerCore {
        &mut self.core
    }

    #[inline]
    pub fn worlds(&self) -> &WorldSet {
        &self.worlds
    }

    #[inline]
    pub fn worlds_mut(&mut self) -> &mut WorldSet {
        &mut self.worlds
    }

    #[inline]
    pub fn players(&self) -> &PlayerSet {
        &self.players
    }

    #[inline]
    pub fn players_mut(&mut self) -> &mut PlayerSet {
        for l in &mut self.worlds.levels {
            l.waypoints.snaps_valid = false;
        }
        &mut self.players
    }

    /// Invalidate cached waypoint transmitter snapshots on all loaded levels.
    #[inline]
    pub fn invalidate_waypoint_transmitters(&mut self) {
        for l in &mut self.worlds.levels {
            l.waypoints.snaps_valid = false;
        }
    }

    /// Update one player's cached waypoint transmitter position in O(1) without
    /// invalidating the rest of the level's snapshot table.
    #[inline]
    pub fn sync_waypoint_transmitter_pos(&mut self, level: LevelId, eid: i32, pos: Vec3) {
        let Some(lvl) = self.worlds.levels.get_mut(level.0 as usize) else { return };
        let wm = &mut lvl.waypoints;
        if !wm.snaps_valid {
            return;
        }
        if let Some(&idx) = wm.source_by_eid.get(&eid) {
            if let Some(slot) = wm.snaps.get_mut(idx) {
                if slot.eid == eid && slot.is_player {
                    slot.update_pos((pos.x, pos.y, pos.z));
                    return;
                }
            }
            wm.snaps_valid = false;
        }
    }

    /// Synchronize one player's full cached waypoint transmitter snapshot in O(1)
    /// without invalidating the rest of the level's snapshot table.
    #[inline]
    pub fn sync_waypoint_transmitter(&mut self, eid: i32) {
        let Some(p) = self.players.players.get(&eid) else {
            self.invalidate_waypoint_transmitters();
            return;
        };
        let level = p.level;
        let Some(lvl) = self.worlds.levels.get_mut(level.0 as usize) else { return };
        let wm = &mut lvl.waypoints;
        if !wm.snaps_valid {
            return;
        }
        if let Some(&idx) = wm.source_by_eid.get(&eid) {
            if let Some(slot) = wm.snaps.get_mut(idx) {
                *slot = crate::waypoints::TransmitterSnap::from_player_fields(
                    eid,
                    (p.pos.x, p.pos.y, p.pos.z),
                    p.attributes.value_of_now(&mc_rules::attributes::WAYPOINT_TRANSMIT_RANGE),
                    p.gamemode == 3,
                    p.first_tick,
                );
            } else {
                wm.snaps_valid = false;
            }
        }
    }

    #[inline]
    pub fn effects(&self) -> &EffectQueue {
        &self.effects
    }

    #[inline]
    pub fn effects_mut(&mut self) -> &mut EffectQueue {
        &mut self.effects
    }

    #[inline]
    pub fn services(&self) -> &RuntimeServices {
        &self.services
    }

    #[inline]
    pub fn services_mut(&mut self) -> &mut RuntimeServices {
        &mut self.services
    }

    #[inline]
    pub fn db_slot(&self) -> &DbSlot {
        &self.services.db
    }

    #[inline]
    pub fn plugin_guis(&self) -> &GuiState {
        &self.services.plugin_guis
    }

    #[inline]
    pub fn plugin_guis_mut(&mut self) -> &mut GuiState {
        &mut self.services.plugin_guis
    }

    #[inline]
    pub fn region_jobs(&self) -> &RegionJobs {
        &self.services.region_jobs
    }

    #[inline]
    pub fn region_jobs_mut(&mut self) -> &mut RegionJobs {
        &mut self.services.region_jobs
    }

    #[inline]
    pub fn schematic_baker_mut(&mut self) -> &mut SchematicBaker {
        &mut self.services.schematic_baker
    }

    #[inline]
    pub fn tick_profile_mut(&mut self) -> &mut Profile {
        &mut self.services.tick_profile
    }

    #[inline]
    pub fn tier2(&self) -> &Tier2Pool {
        &self.services.tier2
    }

    #[inline]
    pub fn take_game_slot(&mut self) -> GameSlot {
        self.services.game.take()
    }

    #[inline]
    pub fn swap_game_slot(&mut self, slot: GameSlot) -> GameSlot {
        std::mem::replace(&mut self.services.game, slot)
    }

    #[inline]
    pub fn listen_mask(&self) -> EventMask {
        self.services.listen_mask
    }

    #[inline]
    pub fn listens(&self, k: EventKind) -> bool {
        self.services.listen_mask.has(k)
    }

    // ---- Level, entity, RNG, knobs, broadcast helpers ----

    #[inline]
    pub fn alloc_eid(&mut self) -> i32 {
        let id = self.core.next_eid;
        self.core.next_eid = self.core.next_eid.wrapping_add(1);
        id
    }

    #[inline]
    pub fn alloc_bot_conn_id(&mut self) -> ConnId {
        let id = self.core.next_bot_conn;
        self.core.next_bot_conn += 1;
        id
    }

    #[inline]
    pub fn level(&self, id: LevelId) -> &Level {
        &self.worlds.levels[id.0 as usize]
    }

    #[inline]
    pub fn level_mut(&mut self, id: LevelId) -> &mut Level {
        &mut self.worlds.levels[id.0 as usize]
    }

    #[inline]
    pub fn overworld(&self) -> &Level {
        &self.worlds.levels[0]
    }

    #[inline]
    pub fn overworld_mut(&mut self) -> &mut Level {
        &mut self.worlds.levels[0]
    }

    #[inline]
    pub fn level_by_dimension(&self, dimension: &str) -> Option<LevelId> {
        self.worlds
            .levels
            .iter()
            .find(|l| l.dimension_name == dimension)
            .map(|l| l.id)
    }

    #[inline]
    pub fn level_for_dimension(&self, dim: &str) -> Option<LevelId> {
        self.worlds.levels.iter().enumerate().find_map(|(i, l)| {
            (format!("{}:{}", l.dimension.namespace, l.dimension.path) == dim)
                .then_some(LevelId(i as u8))
        })
    }

    #[inline]
    pub fn entity_of(&self, eid: i32) -> Option<&NonPlayerEntity> {
        if let Some(tracked) = self.players.tracker.tracked.get(&eid) {
            if let Some(e) = self.level(tracked.level).entities.get(eid) {
                return Some(e);
            }
        }
        self.worlds
            .levels
            .iter()
            .find_map(|l| l.entities.get(eid))
    }

    #[inline]
    pub fn entity_of_mut(&mut self, eid: i32) -> Option<&mut NonPlayerEntity> {
        if let Some(lvl) = self.players.tracker.tracked.get(&eid).map(|t| t.level) {
            if self.level(lvl).entities.get(eid).is_some() {
                return self.level_mut(lvl).entities.get_mut(eid);
            }
        }
        self.worlds
            .levels
            .iter_mut()
            .find_map(|l| l.entities.get_mut(eid))
    }

    #[inline]
    pub fn entity_level(&self, eid: i32) -> LevelId {
        if let Some(p) = self.players.players.get(&eid) {
            return p.level;
        }
        if let Some(tracked) = self.players.tracker.tracked.get(&eid) {
            return tracked.level;
        }
        self.worlds
            .levels
            .iter()
            .find(|l| l.entities.get(eid).is_some())
            .map(|l| l.id)
            .unwrap_or(LevelId::OVERWORLD)
    }

    #[inline]
    pub fn player_level(&self, eid: i32) -> LevelId {
        self.players
            .players
            .get(&eid)
            .map(|p| p.level)
            .unwrap_or(LevelId::OVERWORLD)
    }

    #[inline]
    pub fn entities_of(&self, level: LevelId) -> &EntityStore {
        &self.level(level).entities
    }

    #[inline]
    pub fn entities_of_mut(&mut self, level: LevelId) -> &mut EntityStore {
        &mut self.level_mut(level).entities
    }

    pub fn find_player(&self, name: &str) -> Option<i32> {
        self.players
            .player_name_index
            .get(&name.to_ascii_lowercase())
            .and_then(|eids| eids.iter().copied().min())
            .filter(|eid| {
                self.players
                    .players
                    .get(eid)
                    .is_some_and(|p| p.identity.name.eq_ignore_ascii_case(name))
            })
    }

    pub fn find_entity_by_uuid(&self, uuid: Uuid) -> Option<i32> {
        if let Some(&eid) = self.players.player_uuid_index.get(&uuid) {
            return Some(eid);
        }
        for lvl in &self.worlds.levels {
            for e in lvl.entities.iter() {
                if !e.removed && e.uuid == uuid {
                    return Some(e.eid);
                }
            }
        }
        None
    }

    #[inline]
    pub fn get_block(&self, level: LevelId, pos: BlockPos) -> BlockState {
        self.level(level).world.block_state(pos)
    }

    #[inline]
    pub fn game_rng(&self) -> GameRng {
        let index = self.core.rng_counter.get();
        self.core.rng_counter.set(index.wrapping_add(1));
        GameRng::stream(self.core.rng_base, index)
    }

    #[inline]
    pub fn rand_u64(&self) -> u64 {
        self.game_rng().next_u64()
    }

    #[inline]
    pub fn rng_base(&self) -> u64 {
        self.core.rng_base
    }

    pub fn next_sound_seed(&self) -> i64 {
        const SOUND_SEED_SALT: u64 = 0x534F_554E_4453_4544;
        let index = self.core.sound_seed_counter.get();
        self.core.sound_seed_counter.set(index.wrapping_add(1));
        GameRng::stream(self.core.rng_base ^ SOUND_SEED_SALT, index).next_u64() as i64
    }

    #[inline]
    pub fn level_knobs(&self, id: LevelId) -> &Knobs {
        knobs_of_level(&self.core.level_knobs, &self.core.knobs, id)
    }

    #[inline]
    pub fn entity_knobs(&self, eid: i32) -> &Knobs {
        self.level_knobs(self.entity_level(eid))
    }

    #[inline]
    pub fn play_threshold(&self) -> Option<usize> {
        self.players
            .players
            .values()
            .next()
            .and_then(|p| p.conn.threshold())
    }

    pub fn spawn_block(&self) -> BlockPos {
        let mut spawn = self.overworld().world.level_dat.spawn;
        if spawn.y <= mc_world::MIN_Y + 1 {
            let cfg = &self.core.config;
            spawn = BlockPos::new(cfg.spawn.x as i32, cfg.spawn.y as i32, cfg.spawn.z as i32);
        }
        spawn
    }

    #[inline]
    pub fn tracked_entity_level(&self, eid: i32) -> Option<LevelId> {
        self.players.tracker.tracked.get(&eid).map(|t| t.level)
    }

    pub fn entity_random(&mut self, eid: i32) -> Option<&mut GameRng> {
        let lvl = self.entity_level(eid);
        if self.players.players.contains_key(&eid) {
            self.players.players.get_mut(&eid).map(|p| &mut p.random)
        } else {
            self.level_mut(lvl).entities.get_mut(eid).map(|e| &mut e.random)
        }
    }

    pub fn entity_and_world_mut(&mut self, eid: i32) -> Option<(&World, &mut NonPlayerEntity)> {
        let lvl = self.entity_level(eid);
        let l = &mut self.worlds.levels[lvl.0 as usize];
        let e = l.entities.get_mut(eid)?;
        Some((&l.world, e))
    }

    #[inline]
    pub fn check_chunk_crossing(&mut self, id: i32) {
        self.players.tracker.mark_dirty(id);
        self.players.tracker.mark_viewer_dirty(id);
    }

    #[inline]
    pub fn broadcast_raw(&self, id: i32, body: Bytes) {
        self.players.broadcast_raw(id, body);
    }

    #[inline]
    pub fn broadcast_system_chat(&self, content: Text) {
        self.players.broadcast_system_chat(content);
    }

    pub fn broadcast_to_level(&self, level: LevelId, id: i32, body: Bytes) {
        let frame = beichen_net::frame_one(id, &body, self.play_threshold());
        for p in self.players.players.values() {
            if p.level == level {
                p.conn.send_frame(&frame);
            }
        }
    }

    pub fn broadcast_to_trackers(&self, eid: i32, id: i32, body: Bytes, and_self: bool) {
        let Some(tr) = self.players.tracker.tracked.get(&eid) else {
            return;
        };
        let frame = beichen_net::frame_one(id, &body, self.play_threshold());
        for &cid in &tr.seen_by {
            if let Some(p) = self.players.players.get(&cid) {
                p.conn.send_frame(&frame);
            }
        }
        if and_self {
            if let Some(p) = self.players.players.get(&eid) {
                p.conn.send_frame(&frame);
            }
        }
    }

    pub fn block_entity_update(
        &self,
        level: LevelId,
        pos: BlockPos,
        tag: &Compound,
    ) -> Option<(i32, Compound)> {
        let state = self.level(level).world.block_state(pos);
        let ty = state.block().block_entity_type()?;
        let trial_active =
            beichen_world::blocks::prop(state, "trial_spawner_state") == Some("active");
        let body = mc_world::block_entity_update::update_packet_tag(ty, trial_active, tag)?;
        let entity_type =
            mc_data::registry::protocol_id("minecraft:block_entity_type", ty).unwrap_or(0);
        Some((entity_type, body))
    }

    pub fn broadcast_block_entity(&self, level: LevelId, pos: BlockPos, tag: Compound) {
        let Some((entity_type, tag)) = self.block_entity_update(level, pos, &tag) else {
            return;
        };
        let mut body = Vec::new();
        wp::BlockEntityData { pos, entity_type, tag }.encode(&mut body);
        let bytes = Bytes::from(body);
        let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        for pl in self.players.players.values() {
            if pl.level == level && pl.is_chunk_tracked(chunk) {
                pl.conn.send_shared(wp::BlockEntityData::ID, bytes.clone());
            }
        }
    }

    #[inline]
    pub fn broadcast_level_event_at(&mut self, level: LevelId, event: i32, pos: BlockPos, data: i32) {
        let actor = self.level(level).acting;
        self.effects.push_level_event(level, event, pos, data, actor);
    }

    #[inline]
    pub fn broadcast_player_level_event_at(
        &mut self,
        level: LevelId,
        player: i32,
        event: i32,
        pos: BlockPos,
        data: i32,
    ) {
        self.effects.push_player_level_event(level, player, event, pos, data);
    }

    #[inline]
    pub fn broadcast_global_level_event_at(
        &mut self,
        level: LevelId,
        event: i32,
        pos: BlockPos,
        data: i32,
    ) {
        self.effects.push_global_level_event(level, event, pos, data);
    }

    pub fn notify_health_score(&mut self, eid: i32, score: i32) {
        if !self.listens(EventKind::HealthScore) {
            return;
        }
        let mut g = self.take_game_slot();
        if let Some(mode) = g.as_mut() {
            mode.on_health_score(self.as_host_ops_mut(), eid, score);
        }
        let _ = self.swap_game_slot(g);
    }

    pub fn take_loot_stream<'k>(&mut self, level: LevelId, sequence: Option<&'k str>) -> LootStream<'k> {
        let world_seed = self.worlds.levels[0].worldgen.seed;
        let level_slot = &mut self.worlds.levels[level.0 as usize].world_ticks.random;
        beichen_world::random_sequences::take_loot_stream(
            &mut self.core.random_sequences,
            world_seed,
            sequence,
            || std::mem::replace(level_slot, LegacyRandomSource::new(0)),
        )
    }

    pub fn put_loot_stream(&mut self, level: LevelId, stream: LootStream<'_>) {
        let level_slot = &mut self.worlds.levels[level.0 as usize].world_ticks.random;
        beichen_world::random_sequences::put_loot_stream(
            &mut self.core.random_sequences,
            stream,
            |rng| *level_slot = rng,
        );
    }

    #[inline]
    pub fn take_level_random(&mut self, level: LevelId) -> LegacyRandomSource {
        std::mem::replace(
            &mut self.level_mut(level).world_ticks.random,
            LegacyRandomSource::new(0),
        )
    }

    #[inline]
    pub fn put_level_random(&mut self, level: LevelId, rng: LegacyRandomSource) {
        self.level_mut(level).world_ticks.random = rng;
    }

    #[inline]
    pub fn waypoints(&self, id: LevelId) -> &WaypointManager {
        &self.level(id).waypoints
    }

    #[inline]
    pub fn waypoints_mut(&mut self, id: LevelId) -> &mut WaypointManager {
        &mut self.level_mut(id).waypoints
    }

    #[inline]
    pub fn min_y(&self, level: LevelId) -> i32 {
        self.level(level).spec.min_y
    }

    #[inline]
    pub fn world_age_wire(&self) -> i64 {
        self.overworld().world_ticks.game_time()
    }

    pub fn entity_sound_source(&self, eid: i32) -> SoundSource {
        if self.players.players.contains_key(&eid) {
            return SoundSource::Players;
        }
        self.entity_of(eid)
            .map(entity_sound_source_of)
            .unwrap_or(SoundSource::Neutral)
    }

    pub fn player_is_in_water(&self, eid: i32) -> bool {
        let Some(p) = self.players.players.get(&eid) else {
            return false;
        };
        fluid_state(&self.level(p.level).world, p.pos, 0.6).0
    }

    pub fn player_in_water_or_rain(&self, eid: i32) -> bool {
        let Some(p) = self.players.players.get(&eid) else {
            return false;
        };
        player_in_water_or_rain_in(&self.level(p.level).world, self.core.weather_rain, p.pos)
    }

    pub fn held_stack_is_empty(&self, eid: i32, hand: u8) -> bool {
        self.players
            .players
            .get(&eid)
            .map(|p| {
                p.inventory
                    .slots
                    .get(hand_slot(p, hand))
                    .and_then(|s| s.0.as_ref())
                    .is_none()
            })
            .unwrap_or(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn random_teleport_landing(
        &self,
        level: LevelId,
        xx: f64,
        yy: f64,
        zz: f64,
        width: f64,
        height: f64,
        avoidance_tag: Option<&str>,
    ) -> Option<Vec3> {
        random_teleport_landing_in(self.level(level), xx, yy, zz, width, height, avoidance_tag)
    }

    pub fn knockback_resistance(&self, eid: i32) -> f64 {
        if let Some(p) = self.players.players.get(&eid) {
            return p.attributes.value_now("knockback_resistance");
        }
        self.entity_of(eid)
            .and_then(|e| match &e.data {
                EntData::Mob(m) => Some(m.living.attributes.value_now("knockback_resistance")),
                _ => None,
            })
            .unwrap_or(0.0)
    }

    pub fn is_tame_of_player(&self, player_id: i32, eid: i32) -> bool {
        use beichen_player::entity::living::MobVariant;
        let Some(uuid) = self.players.players.get(&player_id).map(|p| p.identity.uuid) else {
            return false;
        };
        let Some(EntData::Mob(m)) = self.entity_of(eid).map(|e| &e.data) else {
            return false;
        };
        match &m.variant {
            MobVariant::Wolf { tame, owner, .. }
            | MobVariant::Cat { tame, owner, .. }
            | MobVariant::Parrot { tame, owner, .. } => *tame && *owner == Some(uuid),
            _ => false,
        }
    }

    pub fn deflect_reverse(&mut self, eid: i32, factor: (f64, f64, f64)) -> bool {
        let turn = self
            .entity_random(eid)
            .map(|rng| 170.0f32 + rng.next_f32() * 20.0)
            .unwrap_or(180.0);
        let Some(e) = self.entity_of_mut(eid) else {
            return false;
        };
        let flipped = Vec3::new(e.vel.x * -0.5, e.vel.y * -0.5, e.vel.z * -0.5);
        e.vel = Vec3::new(
            flipped.x * factor.0,
            flipped.y * factor.1,
            flipped.z * factor.2,
        );
        e.y_rot += turn;
        true
    }

    pub fn is_redirectable_projectile(&self, eid: i32) -> bool {
        let Some(e) = self.entity_of(eid) else {
            return false;
        };
        let name = match &e.data {
            EntData::LargeFireball { .. } => "minecraft:fireball",
            EntData::Throwable { kind: ThrowableKind::WindCharge, .. } => "minecraft:wind_charge",
            EntData::Throwable { kind: ThrowableKind::BreezeWindCharge, .. } => {
                "minecraft:breeze_wind_charge"
            }
            _ => return false,
        };
        let id = mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16;
        mc_data::tags::contains("minecraft:entity_type", "redirectable_projectile", id)
    }

    pub fn set_projectile_owner(&mut self, eid: i32, new_owner: Option<i32>) {
        let Some(e) = self.entity_of_mut(eid) else {
            return;
        };
        match &mut e.data {
            EntData::LargeFireball { owner, .. } => *owner = new_owner,
            EntData::Throwable { .. } => e.owner = new_owner,
            _ => {}
        }
    }

    pub fn scoreboard_name(&self, eid: i32) -> Option<String> {
        match self.players.players.get(&eid) {
            Some(p) => Some(p.identity.name.clone()),
            None => self.entity_of(eid).map(|e| e.uuid.to_string()),
        }
    }

    pub fn do_teams_allow_damage(&self, source: i32, target: i32) -> bool {
        match (self.scoreboard_name(source), self.scoreboard_name(target)) {
            (Some(a), Some(b)) => self.players.scoreboard.can_harm(&a, &b),
            _ => true,
        }
    }

    pub fn creative_player(&self, id: Option<i32>) -> bool {
        id.and_then(|id| self.players.players.get(&id))
            .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
    }

    pub fn mob_griefing_denies(&self, source: Option<i32>) -> bool {
        let Some(id) = source else { return false };
        let is_mob = matches!(self.entity_of(id).map(|e| &e.data), Some(EntData::Mob(_)));
        is_mob
            && !beichen_world::gamerules::get_bool(
                &self.core.gamerules,
                beichen_world::gamerules::rules::MOB_GRIEFING,
            )
    }

    pub fn broadcast_mob_equipment(&self, eid: i32) {
        let Some(e) = self.entity_of(eid) else {
            return;
        };
        let EntData::Mob(mob) = &e.data else {
            return;
        };
        let body = encode_set_equipment(eid, &mob.living.equipment);
        self.broadcast_to_trackers(eid, wp::SetEquipment::ID, body, false);
    }

    pub fn broadcast_stand_equipment(&self, eid: i32) {
        let Some(e) = self.entity_of(eid) else {
            return;
        };
        let EntData::ArmorStand { equipment, .. } = &e.data else {
            return;
        };
        let body = encode_stand_equipment(eid, equipment);
        self.broadcast_to_trackers(eid, wp::SetEquipment::ID, body, false);
    }

    pub fn held_stack(&self, player_id: i32, hand: u8) -> ItemStack {
        let Some(p) = self.players.players.get(&player_id) else {
            return ItemStack {
                item: mc_data::item::Item::AIR,
                count: 0,
                patch: Default::default(),
            };
        };
        let slot = hand_slot(p, hand);
        p.inventory
            .slots
            .get(slot)
            .and_then(|s| s.0.clone())
            .unwrap_or(ItemStack {
                item: mc_data::item::Item::AIR,
                count: 0,
                patch: Default::default(),
            })
    }

    pub fn shrink_hand(&mut self, player: i32, hand: i32, n: i32) {
        let Some(p) = self.players.players.get_mut(&player) else {
            return;
        };
        let slot = hand_slot(p, hand as u8);
        if let Some(s) = p.inventory.slots.get_mut(slot).and_then(|s| s.0.as_mut()) {
            s.count -= n;
            if s.count <= 0 {
                p.inventory.slots[slot] = mc_protocol::item::Slot(None);
            }
            p.inventory.dirty.insert(slot);
        }
    }

    #[inline]
    pub fn difficulty_is_peaceful(&self) -> bool {
        self.core.config.difficulty_id() == 0
    }

    #[inline]
    pub fn no_collision(&self, level: LevelId, box_: Aabb) -> bool {
        no_collision_in_world(&self.level(level).world, box_)
    }

    #[inline]
    pub fn biome_is(&self, level: LevelId, pos: BlockPos, tag: &str) -> bool {
        biome_is_world(&self.level(level).world, pos, tag)
    }

    #[inline]
    pub fn block_light(&self, level: LevelId, pos: BlockPos) -> i32 {
        light_at_of(&self.level(level).world, pos, false)
    }

    pub fn player_entity_info(&self, eid: i32) -> Option<mc_loot::EntityInfo<'static>> {
        self.players.players.get(&eid).map(player_entity_info_of)
    }

    pub fn mob_entity_info(&self, eid: i32) -> Option<mc_loot::EntityInfo<'static>> {
        self.entity_of(eid).and_then(mob_entity_info_of)
    }

    pub fn is_sensitive_to_water(&self, eid: i32) -> bool {
        self.entity_of(eid)
            .is_some_and(is_sensitive_to_water_entity)
    }

    pub fn mob_in_rain(&self, eid: i32) -> bool {
        let Some(e) = self.entity_of(eid) else {
            return false;
        };
        mob_in_rain_in(self.level(e.level), e)
    }

    pub fn mob_in_water_or_rain(&self, eid: i32) -> bool {
        let Some(e) = self.entity_of(eid) else {
            return false;
        };
        mob_in_water_or_rain_in(&self.level(e.level).world, self.core.weather_rain, e)
    }

    pub fn send_spawner_update_packet(&mut self, level: LevelId, pos: BlockPos) {
        let world = &mut self.level_mut(level).world;
        let Some(s) = world.spawner_mut(pos).cloned() else {
            return;
        };
        let mut nbt = world.block_entity(pos).cloned().unwrap_or_default();
        s.update_tag(&mut nbt);
        self.broadcast_block_entity(level, pos, nbt);
    }

    pub fn send_trial_spawner_update_packet(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        ts: &beichen_world::trial_spawner::TrialSpawner,
    ) {
        let state = self
            .level(level)
            .world
            .block_state(pos)
            .property("trial_spawner_state")
            .and_then(beichen_world::trial_spawner::TrialSpawnerState::from_name)
            .unwrap_or(beichen_world::trial_spawner::TrialSpawnerState::Inactive);
        let mut nbt = Compound::new();
        ts.update_tag(state, &mut nbt);
        self.broadcast_block_entity(level, pos, nbt);
    }

    #[inline]
    pub fn has_game(&self) -> bool {
        self.services.game.is_some()
    }

    pub fn advancement_name(&self, eid: i32) -> Option<Text> {
        self.services
            .game
            .as_ref()
            .and_then(|g| g.advancement_name(self.as_host_ops(), eid))
    }

    pub fn sync_team_inventory(&mut self, player_id: i32, from_store: bool) {
        crate::gui::team_inventory_sync_on(
            &mut self.players,
            &mut self.services.plugin_guis,
            player_id,
            from_store,
        );
    }

    /// Run `f` with `Level::acting` set to `actor` for the player's current level.
    pub fn with_acting<R>(&mut self, actor: i32, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(level) = self.players.players.get(&actor).map(|p| p.level) else {
            return f(self);
        };
        let prev = self.level_mut(level).acting.replace(actor);
        let out = f(self);
        self.level_mut(level).acting = prev;
        out
    }

    /// Park a live entity's `GameRng` stream across `f` so interleaved world reads can borrow `&mut Self`.
    pub fn with_entity_random<R>(
        &mut self,
        eid: i32,
        f: impl FnOnce(&mut Self, &mut GameRng) -> R,
    ) -> R {
        let parked = GameRng::from_seed(0);
        let mut rng = match self.entity_random(eid) {
            Some(r) => std::mem::replace(r, parked),
            None => parked,
        };
        let out = f(self, &mut rng);
        if let Some(r) = self.entity_random(eid) {
            *r = rng;
        }
        out
    }

    // ---- Forwarding convenience wrappers to `HostOps` for upward host verbs ----

    #[inline]
    pub fn vehicle_of(&self, eid: i32) -> Option<i32> {
        self.as_host_ops().vehicle_of(eid)
    }

    #[inline]
    pub fn is_riding(&self, eid: i32) -> bool {
        self.vehicle_of(eid).is_some()
    }

    #[inline]
    pub fn root_vehicle(&self, mut eid: i32) -> i32 {
        for _ in 0..16 {
            let Some(v) = self.vehicle_of(eid) else {
                return eid;
            };
            if v == eid {
                return eid;
            }
            eid = v;
        }
        eid
    }

    #[inline]
    pub fn award_stat(
        &mut self,
        eid: i32,
        category: beichen_world::stats::StatCategory,
        entry: &str,
        delta: i32,
    ) {
        self.as_host_ops_mut().award_stat(eid, category, entry, delta);
    }

    #[inline]
    pub fn remove_entity(&mut self, eid: i32) {
        self.as_host_ops_mut().remove_entity(eid);
    }

    #[inline]
    pub fn remove_entity_with_cause(
        &mut self,
        eid: i32,
        cause: beichen_player::entity::store::RemovalCause,
    ) {
        self.as_host_ops_mut().remove_entity_with_cause(eid, cause);
    }

    #[inline]
    pub fn mark_entity_removed(
        &mut self,
        eid: i32,
        cause: beichen_player::entity::store::RemovalCause,
    ) {
        self.as_host_ops_mut().mark_entity_removed(eid, cause);
    }

    #[inline]
    pub fn spawn_entity(
        &mut self,
        level: LevelId,
        data: EntData,
        pos: Vec3,
        vel: Vec3,
        y_rot: f32,
        x_rot: f32,
        owner: Option<i32>,
    ) -> i32 {
        self.as_host_ops_mut()
            .spawn_entity(level, data, pos, vel, y_rot, x_rot, owner)
    }

    #[inline]
    pub fn spawn_item_ctor(
        &mut self,
        level: LevelId,
        pos: Vec3,
        pickup_delay: i32,
        stack: ItemStack,
    ) -> Option<i32> {
        self.as_host_ops_mut()
            .spawn_item_ctor(level, pos, pickup_delay, stack)
    }

    #[inline]
    pub fn spawn_item_entity_at(&mut self, level: LevelId, pos: BlockPos, stack: ItemStack) {
        self.as_host_ops_mut().spawn_item_entity_at(level, pos, stack);
    }

    #[inline]
    pub fn spawn_experience_orb(&mut self, level: LevelId, pos: Vec3, xp: i32) -> i32 {
        self.as_host_ops_mut().spawn_experience_orb(level, pos, xp)
    }

    #[inline]
    pub fn move_entity_across(
        &mut self,
        eid: i32,
        from: LevelId,
        to: LevelId,
        pos: Vec3,
        vel: Vec3,
        rot: Option<(f32, f32)>,
        stop_riding: bool,
        ticket: Option<BlockPos>,
        place_ticket: bool,
    ) -> bool {
        self.as_host_ops_mut().move_entity_across(
            eid,
            from,
            to,
            pos,
            vel,
            rot,
            stop_riding,
            ticket,
            place_ticket,
        )
    }

    #[inline]
    pub fn passenger_op(&mut self, op: crate::hooks::PassengerOp) -> bool {
        self.as_host_ops_mut().passenger_op(op)
    }

    #[inline]
    pub fn menu_sync(&mut self, eid: i32, op: crate::hooks::MenuSyncOp) {
        self.as_host_ops_mut().menu_sync(eid, op);
    }

    #[inline]
    pub fn set_block(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        state: BlockState,
        flags: u32,
    ) -> Option<BlockState> {
        self.as_host_ops_mut().set_block(level, pos, state, flags)
    }

    #[inline]
    pub fn queue_block_update(&mut self, level: LevelId, pos: BlockPos) {
        self.as_host_ops_mut().queue_block_update(level, pos);
    }

    #[inline]
    pub fn update_neighbours_on_block_set(&mut self, level: LevelId, pos: BlockPos, old: BlockState) {
        self.as_host_ops_mut()
            .update_neighbours_on_block_set(level, pos, old);
    }

    #[inline]
    pub fn broadcast_level_event(&mut self, level: LevelId, event: i32, pos: BlockPos, data: i32) {
        self.as_host_ops_mut()
            .broadcast_level_event(level, event, pos, data);
    }

    #[inline]
    pub fn send_entity_packet_to_trackers(
        &self,
        eid: i32,
        packet_id: i32,
        body: Bytes,
        include_self: bool,
    ) {
        self.as_host_ops()
            .send_entity_packet_to_trackers(eid, packet_id, body, include_self);
    }

    #[inline]
    pub fn send_particles(&self, req: crate::hooks::ParticleReq<'_>) {
        self.as_host_ops().send_particles(req);
    }

    #[inline]
    pub fn reeval_entity_viewers(&mut self, eid: i32, threshold: Option<usize>) {
        self.as_host_ops_mut().reeval_entity_viewers(eid, threshold);
    }

    #[inline]
    pub fn waypoint_hide_changed(&mut self, eid: i32) {
        self.as_host_ops_mut().waypoint_hide_changed(eid);
    }

    #[inline]
    pub fn add_item_cooldown(&mut self, eid: i32, group: String, ticks: i32) {
        self.as_host_ops_mut().add_item_cooldown(eid, group, ticks);
    }

    #[inline]
    pub fn drop_player_item(&mut self, eid: i32, stack: ItemStack) {
        self.as_host_ops_mut().drop_player_item(eid, stack);
    }

    #[inline]
    pub fn swing_main_hand(&mut self, eid: i32) {
        self.as_host_ops_mut().swing_main_hand(eid);
    }

    #[inline]
    pub fn teleport_player(&mut self, eid: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32) {
        self.as_host_ops_mut()
            .teleport_player(eid, to, pos, y_rot, x_rot);
    }

    #[inline]
    pub fn eval_loot_table(
        &mut self,
        table: &str,
        killer_eid: Option<i32>,
        tool: Option<&ItemStack>,
        killed_by_lightning: bool,
        origin: Option<[f64; 3]>,
    ) -> Vec<ItemStack> {
        self.as_host_ops_mut()
            .eval_loot_table(table, killer_eid, tool, killed_by_lightning, origin)
    }

    #[inline]
    pub fn try_light_portal(&mut self, level: LevelId, pos: BlockPos) -> bool {
        self.as_host_ops_mut().try_light_portal(level, pos)
    }

    #[inline]
    pub fn run_command(&mut self, sender: Option<i32>, line: &str) -> String {
        self.as_host_ops_mut().run_command(sender, line)
    }

    #[inline]
    pub fn run_command_as(
        &mut self,
        sender: Option<i32>,
        source_name: &str,
        line: &str,
        op_level: u8,
    ) -> String {
        self.as_host_ops_mut()
            .run_command_as(sender, source_name, line, op_level)
    }

    #[inline]
    pub fn explode_at(
        &mut self,
        level: LevelId,
        pos: Vec3,
        radius: f32,
        damage_type: &str,
        interaction: mc_rules::explosion::BlockInteraction,
    ) {
        self.as_host_ops_mut()
            .explode_at(level, pos, radius, damage_type, interaction);
    }

    #[inline]
    pub fn sync_border_collision(&mut self, level: LevelId) {
        self.as_host_ops_mut().sync_border_collision(level);
    }

    #[inline]
    pub fn forget_replaced_container_counters(&mut self, level: LevelId) {
        self.as_host_ops_mut()
            .forget_replaced_container_counters(level);
    }

    #[inline]
    pub fn break_block_naturally(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        tool: Option<&ItemStack>,
    ) -> bool {
        self.as_host_ops_mut()
            .break_block_naturally(level, pos, tool)
    }

    #[inline]
    pub fn sync_mob_attributes(&mut self, eid: i32) {
        self.as_host_ops_mut().sync_mob_attributes(eid);
    }

    #[inline]
    pub fn set_gamemode(&mut self, eid: i32, mode: i32) {
        self.as_host_ops_mut().set_gamemode(eid, mode);
    }

    #[inline]
    pub fn send_permission_level(&mut self, eid: i32) {
        self.as_host_ops_mut().send_permission_level(eid);
    }

    #[inline]
    pub fn summon_mob_with_reason(
        &mut self,
        level: LevelId,
        name: &str,
        pos: Vec3,
        reason: &str,
    ) -> Option<i32> {
        self.as_host_ops_mut()
            .summon_mob_with_reason(level, name, pos, reason)
    }

    #[inline]
    pub fn load_nbt_into_entity(&mut self, eid: i32, nbt: &Compound) -> bool {
        self.as_host_ops_mut().load_nbt_into_entity(eid, nbt)
    }
}
