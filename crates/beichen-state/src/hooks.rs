//! Game-mode hook surface ([`GameHooks`]), minimal host capability interface
//! ([`HostOps`]), event payloads, and panic-safe [`GameSlot`].
//!
//! Lives in `beichen-state` with zero dependency on `wasmtime`, `beichen-plugin-host`,
//! or `beichen-server`, breaking circular dependencies across commands, plugins,
//! profiling, and gameplay.

use std::any::Any;
use std::sync::{Arc, Mutex};

use beichen_player::conn::ConnExt as _;
use beichen_player::entity::store::{EntData, NonPlayerEntity, RemovalCause};
use beichen_player::{PermSnapshot, Player};
use beichen_world::stats::StatCategory;
use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::Compound;
use mc_protocol::Encode as _;
use mc_protocol::Identifier;
use mc_protocol::item::ItemStack;
use mc_protocol::metadata::ParticleOptions;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_random::GameRng;
use mc_rules::attributes::AttributeInstance;
use mc_rules::effects::MobEffectInstance;
use mc_rules::explosion::BlockInteraction;
use uuid::Uuid;

use crate::domains::{DbSlot, EffectQueue, PlayerSet, ServerCore, WorldSet};
use crate::gui::GuiState;
use crate::level::{Level, LevelId};
use crate::permissions::{PermDefault, PermissionCache, PermissionInheritance};
use crate::profile::Profile;
use crate::region_jobs::RegionJobs;
use crate::schematic_baker::SchematicBaker;

/// Standing eye height (`Entity.getEyeHeight`).
pub const EYE_HEIGHT: f64 = 1.62;

/// Flat inventory slot for `hand` (0 = main/selected, 1 = offhand).
#[inline]
pub fn hand_slot(p: &Player, hand: u8) -> usize {
    if hand == 1 { 45 } else { 36 + p.inventory.selected as usize }
}

/// Clamp a teleport position to vanilla bounds (`±3e7` horizontal, `±2e7` vertical);
/// returns `None` if any component is `NaN`.
#[inline]
pub fn clamp_teleport_pos(pos: Vec3) -> Option<Vec3> {
    if pos.x.is_nan() || pos.y.is_nan() || pos.z.is_nan() {
        return None;
    }
    Some(Vec3 {
        x: pos.x.clamp(-3.0e7, 3.0e7),
        y: pos.y.clamp(-2.0e7, 2.0e7),
        z: pos.z.clamp(-3.0e7, 3.0e7),
    })
}

/// Pure wire snapshot of one `AttributeInstance` (`UpdateAttributes` packet entry).
pub fn attribute_snapshot(inst: &AttributeInstance) -> wp::AttributeSnapshot {
    use mc_rules::attributes::ModifierOp;
    let modifiers = inst
        .modifiers()
        .filter_map(|m| match m.id.parse::<Identifier>() {
            Ok(id) => Some(wp::AttributeModifier {
                id,
                amount: m.amount,
                operation: match m.operation {
                    ModifierOp::AddValue => 0,
                    ModifierOp::AddMultipliedBase => 1,
                    ModifierOp::AddMultipliedTotal => 2,
                },
            }),
            Err(_) => {
                tracing::warn!(
                    "attribute {}: dropping modifier with invalid id {:?}",
                    inst.def.name,
                    m.id
                );
                None
            }
        })
        .collect();
    wp::AttributeSnapshot {
        attribute: mc_data::registry::protocol_id("minecraft:attribute", inst.def.name).unwrap_or(0),
        base: inst.base_value(),
        modifiers,
    }
}

/// Plain command argument descriptor parsed from a plugin manifest, allowing
/// `beichen-plugin-bridge` to register typed Brigadier trees via [`HostOps`]
/// without depending on `beichen-commands`.
#[derive(Clone, Debug, PartialEq)]
pub enum PluginArgKind {
    Word,
    Greedy,
    Phrase,
    Message,
    Integer,
    IntegerRange { min: Option<i32>, max: Option<i32> },
    FloatBounded { min: f32, max: f32 },
    Bool,
    Player,
    Entity { single: bool, players_only: bool },
    Vec3,
    BlockPos,
    Rotation,
    Item,
    Particle,
    Gamemode,
    Dimension,
    Time { min: i32 },
    Resource { registry: String },
}

/// One typed argument in a plugin command manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginManifestArg {
    pub name: String,
    pub kind: PluginArgKind,
    pub executable: bool,
}

/// A literal subcommand path and optional typed argument tail from a plugin manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginManifestSub {
    pub path: Vec<String>,
    pub executable: bool,
    pub args: Vec<PluginManifestArg>,
}

/// Per-path permission rule declared in a plugin manifest `[command-permissions]`.
#[derive(Clone, Debug)]
pub struct PluginCommandPermRule {
    pub nodes: Vec<(String, Option<PermDefault>)>,
    pub parent: Option<String>,
    pub op: u8,
    /// The declaring plugin's `[permissions]` children tree (empty when it
    /// declares none): a granted ancestor node satisfies this rule's nodes
    /// unless the node itself is explicitly denied.
    pub inheritance: PermissionInheritance,
}

/// Complete registration descriptor for one manifest-declared plugin command root.
#[derive(Clone, Debug)]
pub struct PluginCommandSpec {
    pub name: String,
    pub op: u8,
    pub replaces_builtin: bool,
    pub tree: Vec<PluginManifestArg>,
    pub literals: Vec<String>,
    pub subs: Vec<PluginManifestSub>,
}

/// Administrative runtime WASM plugin lifecycle operations (`/plugin`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginAdminOp {
    List,
    Load(String),
    Reload(String),
    Unload(String),
}

/// Menu / inventory synchronization verbs exposed on [`HostOps`].
#[derive(Clone, Copy, Debug)]
pub enum MenuSyncOp {
    BroadcastInventory,
    BroadcastCurrentMenu,
    BroadcastOpenMenu,
    BroadcastOpenMenuFull,
    CloseOpenMenuForReplace,
    ReturnCursorToInventory,
}

/// Passenger / mount verbs exposed on [`HostOps`].
#[derive(Clone, Copy, Debug)]
pub enum PassengerOp {
    Mount { passenger: i32, vehicle: i32 },
    MountOnPlayer { passenger: i32, vehicle: i32 },
    Dismount { entity: i32 },
    EjectPassengers { vehicle: i32 },
    RemountForced { passenger: i32, vehicle: i32 },
    CanAddPassenger { vehicle: i32, passenger: i32 },
    BroadcastSetPassengers { vehicle: i32, extra_viewer: Option<i32> },
}

/// Particle dispatch request exposed on [`HostOps`].
pub enum ParticleReq<'a> {
    At {
        level: LevelId,
        pos: Vec3,
        particle: &'a str,
        count: i32,
        offset: Vec3,
        speed: f32,
        force: bool,
        viewer: Option<i32>,
    },
    AtOptions {
        level: LevelId,
        pos: Vec3,
        particle: ParticleOptions,
        count: i32,
        offset: Vec3,
        speed: f32,
        force: bool,
        viewer: Option<i32>,
    },
    Within {
        level: LevelId,
        pos: Vec3,
        particle: &'a str,
        count: i32,
        offset: Vec3,
        speed: f32,
        force: bool,
        radius: f64,
    },
    OptionsTo {
        viewer: i32,
        particle: ParticleOptions,
        pos: Vec3,
        count: i32,
        offset: Vec3,
        speed: f32,
        force: bool,
    },
}

/// 3D replay control operations exposed on [`HostOps`].
pub enum ReplayOp<'a> {
    StartPveRun {
        level: LevelId,
        snapshot_id: u64,
        target_chunk_x: i32,
        target_chunk_z: i32,
        player_name: &'a str,
        run_id: String,
        meta_json: String,
    },
    RecordPveEvent {
        run_id: &'a str,
        kind: String,
        label: String,
    },
    StartMatch {
        level: LevelId,
        snapshot_id: u64,
        origin_chunk_x: i32,
        origin_chunk_z: i32,
        mode: String,
        run_id: String,
        roster_json: &'a str,
        meta_json: String,
    },
    StartLiveMatch {
        level_dims: Vec<(LevelId, u8)>,
        half_size: u32,
        mode: String,
        run_id: String,
        roster_json: &'a str,
        meta_json: String,
    },
    AddParticipant {
        run_id: &'a str,
        uuid_str: &'a str,
        name: &'a str,
        color: u32,
    },
    FinishPveRun {
        run_id: &'a str,
        summary_json: String,
    },
}

/// Pre-mutation entity actions for Paper-style cosmetic listeners.
#[derive(Clone, Copy)]
pub enum EntityAction<'a> {
    Leash { player: i32, entity: i32, holder: i32, hand: u8 },
    Mount { entity: i32, vehicle: i32 },
    Pickup { entity: i32, item: i32, stack: &'a ItemStack },
    Drop { entity: i32, stack: &'a ItemStack },
}

impl EntityAction<'_> {
    pub fn kind(self) -> EventKind {
        match self {
            Self::Leash { .. } => EventKind::PlayerLeashEntity,
            Self::Mount { .. } => EventKind::EntityMount,
            Self::Pickup { .. } => EventKind::EntityPickupItem,
            Self::Drop { .. } => EventKind::EntityDropItem,
        }
    }
}

/// Plugin-agnostic profiling snapshot returned by [`GameHooks::take_plugin_stats`]
/// / [`GameHooks::peek_plugin_stats`], decoupling `/profiler` from `beichen-plugin-host`.
#[derive(Clone, Debug, Default)]
pub struct PluginProfileStats {
    pub name: String,
    pub calls: u64,
    pub guest_cpu_ns: u64,
    pub guest_wall_ns: u64,
    pub host_ns: u64,
    /// `(entry_name, (call_count, guest_ns))`
    pub by_entry: Vec<(String, (u64, u64))>,
    /// `(import_name, (call_count, host_ns))`
    pub by_import: Vec<(String, (u64, u64))>,
}

/// Snapshot of a player or virtual bot's combat-relevant state for `beichenmc:bot@0.1.0`.
#[derive(Debug, Clone)]
pub struct BotCombatState {
    pub eid: i32,
    pub uuid: Uuid,
    pub name: String,
    pub is_bot: bool,
    pub world: String,
    pub pos: Vec3,
    pub vel: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub health: f32,
    pub max_health: f32,
    pub absorption: f32,
    pub food: i32,
    pub on_ground: bool,
    pub in_water: bool,
    pub in_cobweb: bool,
    pub is_sprinting: bool,
    pub is_sneaking: bool,
    pub is_dead: bool,
    pub fall_distance: f64,
    pub fire_ticks: i32,
    pub hurt_cooldown: i32,
    pub attack_strength: f32,
    pub is_using_item: bool,
    pub using_item: String,
    pub using_ticks: i32,
    pub is_blocking_shield: bool,
    pub shield_cooldown: i32,
    pub selected_slot: u8,
    pub main_hand_item: String,
    pub off_hand_item: String,
}

/// Snapshot of a nearby player or combat-relevant entity for `beichenmc:bot@0.1.0`.
#[derive(Debug, Clone)]
pub struct BotNearbyEntity {
    pub eid: i32,
    pub kind: String,
    pub pos: Vec3,
    pub vel: Vec3,
    pub is_player: bool,
    pub is_bot: bool,
    pub uuid: String,
}

/// Block raycast hit returned by `beichenmc:bot@0.1.0/raycast`.
#[derive(Debug, Clone)]
pub struct BotRaycastHit {
    pub pos: BlockPos,
    pub face: u8,
    pub hit: Vec3,
    pub block_state: String,
}

/// Type-erased join handle returned by the boot-time WASM plugin prewarm thread
/// (carries `Option<Box<dyn Any + Send>>` holding a `beichen_plugin_host::PrewarmedBundle`
/// so `beichen-state` stays decoupled from `wasmtime`).
pub type PluginPrewarmHandle =
    std::thread::JoinHandle<Option<Box<dyn std::any::Any + Send + 'static>>>;

/// Minimal host capability surface implemented by `beichen-server::Server` so
/// [`GameHooks`], `SystemId::Custom`, `beichen-commands`, and `beichen-plugin-bridge`
/// can operate against `beichen-state` domains without depending on `beichen-server`.
pub trait HostOps {
    fn core(&self) -> &ServerCore;
    fn core_mut(&mut self) -> &mut ServerCore;
    fn worlds(&self) -> &WorldSet;
    fn worlds_mut(&mut self) -> &mut WorldSet;
    fn players(&self) -> &PlayerSet;
    fn players_mut(&mut self) -> &mut PlayerSet;
    fn effects(&self) -> &EffectQueue;
    fn effects_mut(&mut self) -> &mut EffectQueue;
    fn state_split_mut(&mut self) -> (&mut ServerCore, &mut WorldSet, &mut PlayerSet, &mut EffectQueue);

    // ---- Concrete service-slot accessors (decoupled from generic RuntimeServices<Cmds>) ----

    fn db_slot(&self) -> &DbSlot;
    fn plugin_guis(&self) -> &GuiState;
    fn plugin_guis_mut(&mut self) -> &mut GuiState;
    fn region_jobs(&self) -> &RegionJobs;
    fn region_jobs_mut(&mut self) -> &mut RegionJobs;
    fn submit_region_job(&mut self, job: crate::region_jobs::Job, chunks: &[ChunkPos]) -> u64;
    fn cancel_region_job(&mut self, id: u64) -> bool;
    fn schematic_baker_mut(&mut self) -> &mut SchematicBaker;
    fn tick_profile_mut(&mut self) -> &mut Profile;
    fn tier2(&self) -> &crate::tier2::Tier2Pool;
    fn take_game_slot(&mut self) -> GameSlot;
    fn swap_game_slot(&mut self, slot: GameSlot) -> GameSlot;
    fn take_plugin_prewarm(&mut self) -> Option<PluginPrewarmHandle>;
    fn set_plugin_commands(&mut self, cmds: Vec<String>);
    fn add_plugin_command(&mut self, cmd: String) {
        let _ = cmd;
    }
    fn set_listen_mask(&mut self, mask: EventMask);
    fn set_native_listen_mask(&mut self, _mask: EventMask) {}
    /// Monotonic identity of the *effective* native `PlayerPortal` handler
    /// set, published by the native host whenever that set changes — even
    /// when the aggregate OR listen mask is unchanged (a second portal
    /// listener enabling its veto next to a first, or a swap of listeners
    /// behind the same bit). Implementations drop portal-prefetch trust
    /// only when `version` differs from the last one they saw, so repeated
    /// publication of the same version (the steady-state per-tick sync) is
    /// a no-op. Default: no-op for hosts without native addons.
    fn set_native_portal_handler_version(&mut self, _version: u64) {}
    /// Re-broadcast `uuid`'s player-info entry to every viewer (the
    /// `PlayerInfoRemove` + ADD_PLAYER refresh). Default: no-op for
    /// hosts without a live player roster presentation layer; the
    /// server overrides it. Used by presentation changes that must
    /// reach clients immediately (skin masking) without a respawn.
    fn refresh_player_info(&mut self, _uuid: Uuid) {}
    /// Re-send player-info entries for all currently `skin_hidden` subjects
    /// to `viewer_uuid` only (respecting `viewer.skin_mask_bypass`).
    /// Default: no-op for hosts without a live player roster layer.
    fn refresh_skin_masked_for_viewer(&mut self, _viewer_uuid: Uuid) {}
    fn set_game_hooks(&mut self, game: Box<dyn GameHooks>);

    // ---- Default-derived domain helpers (zero Server boilerplate) ----

    fn alloc_eid(&mut self) -> i32 {
        let core = self.core_mut();
        let id = core.next_eid;
        core.next_eid = core.next_eid.wrapping_add(1);
        id
    }

    fn level(&self, id: LevelId) -> &Level {
        &self.worlds().levels[id.0 as usize]
    }

    fn level_mut(&mut self, id: LevelId) -> &mut Level {
        &mut self.worlds_mut().levels[id.0 as usize]
    }

    fn overworld(&self) -> &Level {
        &self.worlds().levels[0]
    }

    fn overworld_mut(&mut self) -> &mut Level {
        &mut self.worlds_mut().levels[0]
    }

    fn level_by_dimension(&self, dimension: &str) -> Option<LevelId> {
        self.worlds()
            .levels
            .iter()
            .find(|l| l.dimension_name == dimension)
            .map(|l| l.id)
    }

    fn entity_of(&self, eid: i32) -> Option<&NonPlayerEntity> {
        if let Some(tracked) = self.players().tracker.tracked.get(&eid) {
            if let Some(e) = self.level(tracked.level).entities.get(eid) {
                return Some(e);
            }
        }
        self.worlds()
            .levels
            .iter()
            .find_map(|l| l.entities.get(eid))
    }

    fn entity_of_mut(&mut self, eid: i32) -> Option<&mut NonPlayerEntity> {
        if let Some(lvl) = self.players().tracker.tracked.get(&eid).map(|t| t.level) {
            if self.level(lvl).entities.get(eid).is_some() {
                return self.level_mut(lvl).entities.get_mut(eid);
            }
        }
        self.worlds_mut()
            .levels
            .iter_mut()
            .find_map(|l| l.entities.get_mut(eid))
    }

    fn entity_level(&self, eid: i32) -> LevelId {
        if let Some(p) = self.players().players.get(&eid) {
            return p.level;
        }
        if let Some(tracked) = self.players().tracker.tracked.get(&eid) {
            return tracked.level;
        }
        self.worlds()
            .levels
            .iter()
            .find(|l| l.entities.get(eid).is_some())
            .map(|l| l.id)
            .unwrap_or(LevelId::OVERWORLD)
    }

    fn player_level(&self, eid: i32) -> LevelId {
        self.players()
            .players
            .get(&eid)
            .map(|p| p.level)
            .unwrap_or(LevelId::OVERWORLD)
    }

    fn find_player(&self, name: &str) -> Option<i32> {
        let players = self.players();
        players
            .player_name_index
            .get(&name.to_ascii_lowercase())
            .and_then(|eids| eids.iter().copied().min())
            .filter(|eid| {
                players
                    .players
                    .get(eid)
                    .is_some_and(|p| p.identity.name.eq_ignore_ascii_case(name))
            })
    }

    fn find_entity_by_uuid(&self, uuid: Uuid) -> Option<i32> {
        if let Some(&eid) = self.players().player_uuid_index.get(&uuid) {
            return Some(eid);
        }
        for lvl in &self.worlds().levels {
            for e in lvl.entities.iter() {
                if !e.removed && e.uuid == uuid {
                    return Some(e.eid);
                }
            }
        }
        None
    }

    fn get_block(&self, level: LevelId, pos: BlockPos) -> BlockState {
        self.level(level).world.block_state(pos)
    }

    fn game_rng(&self) -> GameRng {
        let core = self.core();
        let index = core.rng_counter.get();
        core.rng_counter.set(index.wrapping_add(1));
        GameRng::stream(core.rng_base, index)
    }

    fn rand_u64(&self) -> u64 {
        self.game_rng().next_u64()
    }

    fn broadcast_raw(&self, id: i32, body: Bytes) {
        self.players().broadcast_raw(id, body);
    }

    fn broadcast_system_chat(&self, content: Text) {
        self.players().broadcast_system_chat(content);
    }

    fn broadcast_to_level(&self, level: LevelId, id: i32, body: Bytes) {
        let threshold = self
            .players()
            .players
            .values()
            .next()
            .and_then(|p| p.conn.threshold());
        let frame = beichen_net::frame_one(id, &body, threshold);
        for p in self.players().players.values() {
            if p.level == level {
                p.conn.send_frame(&frame);
            }
        }
    }

    fn block_entity_update(&self, level: LevelId, pos: BlockPos, tag: &Compound) -> Option<(i32, Compound)> {
        let state = self.level(level).world.block_state(pos);
        let ty = state.block().block_entity_type()?;
        let trial_active = beichen_world::blocks::prop(state, "trial_spawner_state") == Some("active");
        let body = mc_world::block_entity_update::update_packet_tag(ty, trial_active, tag)?;
        let entity_type = mc_data::registry::protocol_id("minecraft:block_entity_type", ty).unwrap_or(0);
        Some((entity_type, body))
    }

    fn broadcast_block_entity(&self, level: LevelId, pos: BlockPos, tag: Compound) {
        let Some((entity_type, tag)) = self.block_entity_update(level, pos, &tag) else {
            return;
        };
        let mut body = Vec::new();
        wp::BlockEntityData { pos, entity_type, tag }.encode(&mut body);
        let bytes = Bytes::from(body);
        let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        for pl in self.players().players.values() {
            if pl.level == level && pl.is_chunk_tracked(chunk) {
                pl.conn.send_shared(wp::BlockEntityData::ID, bytes.clone());
            }
        }
    }

    // ---- Commands & permissions ----

    fn run_command(&mut self, sender: Option<i32>, line: &str) -> String;
    fn run_command_as(&mut self, sender: Option<i32>, source_name: &str, line: &str, op_level: u8) -> String;
    fn request_stop(&mut self);
    fn set_view_distance(&mut self, new_vd: i32) -> (i32, usize) {
        (new_vd, 0)
    }
    fn mob_cap(&self, _category: &str) -> Option<i32> {
        None
    }
    fn set_mob_cap(&mut self, category: &str, _limit: i32) -> Result<(i32, i32), String> {
        Err(format!("mob cap adjustment unavailable for '{category}'"))
    }
    /// Request a zero-drop live hot restart when running under `beichenmc --supervise`.
    /// Deliberately takes no binary path: which executable the standby runs
    /// is the supervisor's trusted-configuration decision, never a caller's.
    /// Default (native/test hosts without a supervisor callback): fails safely
    /// with an error instead of panicking or half-restarting.
    fn request_hot_restart(&mut self, _caller: &str) -> Result<String, String> {
        Err("hot restart requires running `beichenmc --supervise` on Linux".into())
    }
    fn has_command_root(&self, name: &str) -> bool;
    fn command_root_names(&self) -> Vec<String>;
    fn register_plugin_command(&mut self, spec: &PluginCommandSpec);
    fn reset_plugin_commands(&mut self);
    fn broadcast_command_trees(&self);
    fn set_plugin_command_permission(
        &mut self,
        path: &[String],
        rule: PluginCommandPermRule,
        cache: PermissionCache,
    ) -> bool;
    fn set_command_hidden(&mut self, eid: i32, paths: &[String], hidden: bool);
    fn set_player_perms(&mut self, uuid: Uuid, perms: Option<PermSnapshot>) -> bool;
    fn send_permission_level(&mut self, eid: i32);

    // ---- Player / combat / vitals / inventory / GUI / visibility ----

    fn give_item(&mut self, player: i32, item: &str, count: i32) -> anyhow::Result<()>;
    fn set_gamemode(&mut self, eid: i32, mode: i32);
    fn teleport_player(&mut self, eid: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32);
    fn hurt_player_generic(&mut self, eid: i32, amount: f32);
    fn kill_player_generic(&mut self, eid: i32);
    fn respawn_killed_player(&mut self, eid: i32) -> bool;
    fn clear_player_effects(&mut self, eid: i32);
    fn apply_player_effect(&mut self, eid: i32, inst: MobEffectInstance);
    fn remove_player_effect(&mut self, eid: i32, effect_id: u16) -> bool;
    fn drop_player_item(&mut self, eid: i32, stack: ItemStack);
    fn add_item_cooldown(&mut self, eid: i32, group: String, ticks: i32);
    fn award_stat(&mut self, eid: i32, category: StatCategory, entry: &str, delta: i32);
    fn swing_main_hand(&mut self, eid: i32);
    fn detect_chat_rate_spam(&mut self, eid: i32);
    fn menu_sync(&mut self, eid: i32, op: MenuSyncOp);
    fn set_hidden_by_default(&mut self, uuid: Uuid, hidden: bool);
    fn set_tab_hidden(&mut self, viewer: i32, subject: i32, hidden: bool) -> bool;
    fn set_tablist_name(&mut self, eid: i32, name: Option<&Text>);
    fn refresh_status(&self);
    fn play_threshold(&self) -> Option<usize>;
    fn reeval_entity_viewers(&mut self, eid: i32, threshold: Option<usize>);
    fn waypoint_hide_changed(&mut self, eid: i32);
    fn send_entity_packet_to_trackers(&self, eid: i32, packet_id: i32, body: Bytes, include_self: bool);

    // ---- Entity / mob / AI / loot / passengers ----

    #[allow(clippy::too_many_arguments)]
    fn spawn_entity(
        &mut self,
        level: LevelId,
        data: EntData,
        pos: Vec3,
        vel: Vec3,
        y_rot: f32,
        x_rot: f32,
        owner: Option<i32>,
    ) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn spawn_entity_reserved(
        &mut self,
        level: LevelId,
        eid: i32,
        data: EntData,
        pos: Vec3,
        vel: Vec3,
        y_rot: f32,
        x_rot: f32,
        owner: Option<i32>,
    ) -> i32;
    fn spawn_item_ctor(&mut self, level: LevelId, pos: Vec3, pickup_delay: i32, stack: ItemStack) -> Option<i32>;
    fn spawn_item_entity_at(&mut self, level: LevelId, pos: BlockPos, stack: ItemStack);
    fn spawn_experience_orb(&mut self, level: LevelId, pos: Vec3, xp: i32) -> i32;
    fn explode_at(&mut self, level: LevelId, pos: Vec3, radius: f32, damage_type: &str, interaction: BlockInteraction);
    fn summon_mob_with_reason(&mut self, level: LevelId, name: &str, pos: Vec3, reason: &str) -> Option<i32>;
    fn spawn_dragon_at(&mut self, level: LevelId, pos: Vec3, fight: bool, yaw: f32) -> Option<i32>;
    fn summon_entity_from_nbt(&mut self, level: LevelId, name: &str, pos: Vec3, nbt: &Compound) -> Result<i32, String>;
    fn load_nbt_into_entity(&mut self, eid: i32, nbt: &Compound) -> bool;
    fn remove_entity(&mut self, eid: i32);
    fn remove_entity_with_cause(&mut self, eid: i32, cause: RemovalCause);
    fn mark_entity_removed(&mut self, eid: i32, cause: RemovalCause);
    #[allow(clippy::too_many_arguments)]
    fn move_entity_across(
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
    ) -> bool;
    fn passenger_op(&mut self, op: PassengerOp) -> bool;
    fn vehicle_of(&self, eid: i32) -> Option<i32>;
    fn set_mob_target_player(&mut self, mob: i32, target: Option<i32>) -> bool;
    fn mob_nav_move_to(&mut self, eid: i32, target: i32, speed: f64) -> bool;
    fn sync_mob_attributes(&mut self, eid: i32);
    fn instantiate_entity_chunk(&mut self, level: LevelId, pos: ChunkPos, payload: Vec<Compound>) -> usize;
    fn roll_loot_table_for(&mut self, table: &str, origin: [f64; 3], subject: Uuid) -> Option<Vec<ItemStack>>;
    fn eval_loot_table(
        &mut self,
        table: &str,
        killer_eid: Option<i32>,
        tool: Option<&ItemStack>,
        killed_by_lightning: bool,
        origin: Option<[f64; 3]>,
    ) -> Vec<ItemStack>;

    // ---- World / blocks / levels / particles / replay ----

    fn set_block(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        state: BlockState,
        flags: u32,
    ) -> Option<BlockState>;
    fn add_level_typed(
        &mut self,
        key: &str,
        dimension_type: &str,
        generate: Option<beichen_world::chunkgen::GenerateSpec>,
    ) -> Option<LevelId>;
    fn remove_level(&mut self, id: LevelId) -> bool;
    fn cross_level_flush(&mut self);
    fn ensure_chunk_loaded(&mut self, _level: LevelId, _pos: ChunkPos) -> bool {
        false
    }
    fn queue_block_update(&mut self, level: LevelId, pos: BlockPos);
    fn update_neighbours_on_block_set(&mut self, level: LevelId, pos: BlockPos, old: BlockState);
    fn ack_block_changes_up_to(&mut self, eid: i32, sequence: i32);
    fn forget_replaced_container_counters(&mut self, level: LevelId);
    fn sync_border_collision(&mut self, level: LevelId);
    fn broadcast_level_event(&mut self, level: LevelId, event: i32, pos: BlockPos, data: i32);
    fn break_block_collect_drops(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        tool: Option<&ItemStack>,
    ) -> Option<Vec<ItemStack>>;
    fn break_block_naturally(&mut self, level: LevelId, pos: BlockPos, tool: Option<&ItemStack>) -> bool;
    fn try_light_portal(&mut self, level: LevelId, pos: BlockPos) -> bool;
    fn chiseled_shelf_set(&mut self, level: LevelId, pos: BlockPos, slot: usize, stack: ItemStack) -> bool;
    fn send_particles(&self, req: ParticleReq<'_>);
    fn replay_op(&mut self, op: ReplayOp<'_>) -> bool;

    /// Create a new level using its dimension name's default spec and optional generator.
    fn add_level(
        &mut self,
        key: &str,
        generate: Option<beichen_world::chunkgen::GenerateSpec>,
    ) -> Option<LevelId>;

    /// Resend only `chunks` in `level` to online viewers tracking them.
    fn resend_chunks_to_viewers(&mut self, level: LevelId, chunks: &[ChunkPos]);

    /// Poll a background schematic bake job and register its snapshot in `worlds.arena_snapshots`.
    fn poll_bake_schematic(&mut self, job_id: u64) -> Result<Option<u64>, String>;

    /// Sync a player's open shared team inventory against the backing store.
    fn team_inventory_sync(&mut self, player: i32, refresh: bool);

    // ---- Virtual PvP bot host operations (`beichenmc:bot@0.1.0`) ----

    #[allow(clippy::too_many_arguments)]
    fn bot_spawn(
        &mut self,
        _name: String,
        _uuid_override: Option<Uuid>,
        _skin_value: Option<String>,
        _skin_signature: Option<String>,
        _level: LevelId,
        _pos: Vec3,
        _yaw: f32,
        _pitch: f32,
    ) -> Option<(i32, Uuid)> {
        None
    }

    fn bot_despawn(&mut self, _eid: i32) -> bool {
        false
    }

    fn bot_resolve_eid(&self, _who: &str) -> Option<i32> {
        None
    }

    fn bot_resolve_any_player_eid(&self, _who: &str) -> Option<i32> {
        None
    }

    fn bot_set_input(&mut self, _bot_eid: i32, _input: beichen_player::BotInput) -> bool {
        false
    }

    fn bot_attack(&mut self, _bot_eid: i32, _target_eid: i32) -> bool {
        false
    }

    fn bot_use_item(&mut self, _bot_eid: i32, _hand: u8) -> bool {
        false
    }

    fn bot_release_use_item(&mut self, _bot_eid: i32) -> bool {
        false
    }

    fn bot_use_item_on(
        &mut self,
        _bot_eid: i32,
        _pos: BlockPos,
        _face: u8,
        _hit: Vec3,
        _hand: u8,
    ) -> bool {
        false
    }

    fn bot_select_slot(&mut self, _bot_eid: i32, _slot: u8) -> bool {
        false
    }

    fn bot_swap_offhand(&mut self, _bot_eid: i32) -> bool {
        false
    }

    fn bot_swap_slots(&mut self, _bot_eid: i32, _slot_a: u8, _slot_b: u8) -> bool {
        false
    }

    fn bot_combat_state(&self, _eid: i32) -> Option<BotCombatState> {
        None
    }

    fn bot_nearby_entities(&self, _level: LevelId, _center: Vec3, _radius: f64) -> Vec<BotNearbyEntity> {
        Vec::new()
    }

    fn bot_raycast(
        &self,
        _level: LevelId,
        _origin: Vec3,
        _dir: Vec3,
        _max_dist: f64,
    ) -> Option<BotRaycastHit> {
        None
    }

    fn bot_pathfind(
        &self,
        _level: LevelId,
        _from: BlockPos,
        _to: BlockPos,
        _max_nodes: u32,
    ) -> Vec<BlockPos> {
        Vec::new()
    }

    fn bot_estimate_explosion_damage(
        &self,
        _level: LevelId,
        _center: Vec3,
        _power: f32,
        _target_eid: i32,
    ) -> f32 {
        0.0
    }

    fn bot_set_slot_potion(&mut self, _eid: i32, _slot: u8, _potion_name: &str) -> bool {
        false
    }

    fn bot_has_effect(&self, _eid: i32, _effect_name: &str) -> bool {
        false
    }

    /// Step 2.1 transition escape hatch for `LegacyGameModeAdapter`; plugin bridge
    /// uses typed `HostOps` verbs exclusively and never downcasts to `Server`.
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Richer death context for [`GameMode::on_death_ctx`] — the
/// `PlayerDeathEvent` fields the Meetups mode reads (killer resolved to a
/// player eid, cause name, position, pre-clear drop list).
#[derive(Debug)]
pub struct DeathInfo {
    /// Victim entity id (also the `players` map key).
    pub victim: i32,
    /// Killing player's eid when another player caused the death
    /// (melee/projectile owner resolved to `Some`, else `None`).
    pub killer: Option<i32>,
    /// Damage-type registry name (`minecraft:player_attack`, `minecraft:fall`, …).
    pub cause: &'static str,
    /// Feet position where the player died.
    pub pos: Vec3,
    /// The stacks `Player.dropAllDeathLoot` would scatter (empty under
    /// `keep_inventory`); the mode may consume them into death chests.
    pub drops: Vec<ItemStack>,
    /// `ReplayMarkerListener.plainDeathMessage` (pre-range drift) —
    /// the vanilla death message as plain text, captured before the death
    /// pipeline runs. `None` when the component renders blank.
    pub death_message: Option<String>,
    /// The original vanilla component, before any death-feed formatting.
    pub death_message_component: Option<mc_protocol::text::Text>,
    /// `ReplayMarkerListener.extractDeathCauseMeta` — `EntityType`
    /// name of a non-player killer (`"ZOMBIE"`), the way
    /// `killer.getType().name()` spells it. `None` for a player kill or an
    /// unattributed death.
    pub killer_type: Option<String>,
    /// The same non-player killer's display name: its custom name when set,
    /// else `Entity.getName()`'s translation of the type.
    pub killer_name: Option<String>,
    /// The host could not ask the mode in the same tick — a guest call caused this death, so
    /// `PlayerDeathEvent` was captured for delivery and the mode replays the death from
    /// `pending_death_events` (`plugins/bridge.rs`). The host suppressed the vanilla broadcast on
    /// the mode's behalf, and the replay prints `death_message_component` itself when it does not
    /// format its own line (`plugins/uhc/src/events_death.rs`), so nothing is lost and nothing is
    /// printed twice.
    pub deferred_line: bool,
}

/// What `on_death_ctx` asks the death path to suppress or override.
#[derive(Debug, Clone, Default)]
pub struct DeathOutcome {
    /// Skip scattering `drops` as item entities: the mode consumed them (death chests, duel clears).
    pub suppress_drops: bool,
    /// Skip the public `death.attack.*` chat broadcast (kill feed replaces it).
    /// The `player_combat_kill` packet still goes out (it drives the
    /// death-screen message).
    pub suppress_message: bool,
    /// Replacement drop list when a listener modified `PlayerDeathEvent#getDrops()`.
    pub drops: Option<Vec<ItemStack>>,
    /// Replacement XP reward when a listener called `PlayerDeathEvent#setDroppedExp(int)`.
    pub dropped_xp: Option<i32>,
}

/// One `GameMode` hook — the mask bit a mode sets when it actually
/// overrides the hook, so unchecked hook call sites can skip building
/// their arguments (`DamageInfo`/`DeathInfo`/strings) entirely.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum EventKind {
    Join = 0,
    Quit,
    Tick,
    Chat,
    Death,
    Damage,
    BlockBreak,
    BlockPlace,
    BlockInteract,
    Attack,
    DamageCtx,
    DeathCtx,
    Command,
    Respawn,
    DuelRespawn,
    ItemUse,
    ItemConsume,
    TeleportAllowed,
    TeleportDenied,
    ProjectileHit,
    MoveAllowed,
    Portal,
    EntityPortal,
    Swing,
    ProjectileHitBlock,
    GuiClick,
    // ---- K3 seam additions (`docs/event-hooks.md`) — appended so the
    // existing discriminants (and therefore `EventMask` bits) never move.
    /// `EntityRegainHealthEvent` — `LivingEntity.heal` (`LivingEntity`).
    RegainHealth,
    /// `FoodLevelChangeEvent` — `FoodData` eat/drain (`FoodData`).
    FoodLevelChange,
    /// `EntityPotionEffectEvent` — `LivingEntity` effect add/remove/clear.
    PotionEffect,
    /// `CraftItemEvent` — crafting-result take (`ServerGamePacketListenerImpl`).
    CraftItem,
    /// `EnchantItemEvent` — `EnchantmentMenu.clickMenuButton` (`EnchantmentMenu`).
    EnchantItem,
    /// `PrepareAnvilEvent` — `AnvilMenu.createResult` (`AnvilMenu`).
    PrepareAnvil,
    /// `EntityPickupItemEvent` — `ItemEntity.playerTouch` (`ItemEntity`).
    PickupItem,
    /// `PlayerDropItemEvent` — `Player.drop` (`LivingEntity`).
    DropItem,
    /// `EntityExplodeEvent` / `BlockExplodeEvent` — `ServerExplosion.explode` (`ServerExplosion`).
    Explode,
    /// `PotionSplashEvent` — `ThrownSplashPotion.onHit` (`ThrownSplashPotion`).
    PotionSplash,
    /// `PlayerItemHeldEvent` — hotbar switch (`ServerGamePacketListenerImpl`).
    ItemHeld,
    // ---- U3 seams (loot + item spawn + non-player death) -----------------
    /// `LootGenerateEvent` — `LootTable.getRandomItems` / the synthetic
    /// bridge events (`LootModifierListener.onLootGenerate`). Fired from the
    /// entity-death drop path and from `drop_block_resources`.
    Loot,
    /// `ItemSpawnEvent` — an item entity is about to spawn
    /// (`ServerLevel.addFreshEntity`), fired from `spawn_item_entity`.
    ItemSpawn,
    /// `EntityDeathEvent` for non-player entities — fired from the mob death
    /// path before the dropped experience is awarded.
    EntityDeath,
    /// `PlayerItemDamageEvent` — `ItemStack.hurtAndBreak`
    /// (`ItemStack`, Paper patch): the durability write a
    /// tool/weapon/bow is about to take, fired from
    /// `damage_item`. `amount` is the durability points being
    /// consumed (1 per vanilla hit); return `false` to cancel the
    /// write (`UnbreakableScen`).
    ItemDamage,
    /// `BlockDropItemEvent` — `Block.playerDestroy`
    /// (`Block`): the drops a player block-break is
    /// about to spawn, fired from `break_block` after the
    /// block is destroyed and before the drop half runs.
    /// `drops` is mutable in place and `false` leaves the
    /// ground empty (scenario drop rewrites:
    /// `GunsNRosesScen`, `CobbleOnlyScen`, `RandomDropsScen`).
    BlockDropItem,
    /// `CreatureSpawnEvent` — fired from `summon_mob_raw`
    /// (`mobs/mod.rs`) for every creature birth (natural
    /// spawn, spawn-egg summon, scenario trap spawns).
    /// `reason` names the Bukkit `SpawnReason`; return
    /// `false` cancels the spawn (`PurgaScen` tags
    /// TRAP-spawned trap riders).
    CreatureSpawn,
    /// `EntityDamageEvent` on a non-player entity — fired from
    /// `hurt_item_entity` (`ItemEntity.hurtServer`,
    /// `ItemEntity`) before the health write; return
    /// `false` to cancel the damage (`AntiBurnScen` cancels fire on
    /// dropped items).
    EntityDamage,
    /// `EntityDeathEvent` on a non-player entity —
    /// the death-completion notification
    /// (`DragonRushScen` win path).
    MobDeath,
    /// `PlayerAdvancementDoneEvent` — `PlayerAdvancements.award`
    /// (`PlayerAdvancements`): the moment an advancement
    /// (not a recipe unlock) is granted. `AdvancedTacticsScen` grows
    /// max health by one per real advancement.
    Advancement,
    /// `PlayerInteractEntityEvent` on a villager — the trade-screen
    /// open (`ServerGamePacketListenerImpl.handleInteract` →
    /// `AbstractVillager`). Return `false` to cancel the interact
    /// (`BarebonesScen` blocks the merchant screen).
    VillagerInteract,
    /// `PlayerTradeEvent` — `MerchantMenu` result take
    /// (`MerchantResultSlot.onTake` → `Merchant.notifyTrade`).
    /// Not cancellable (the trade already resolved);
    /// `TradeParanoiaScen` broadcasts the trader's coordinates.
    Trade,
    /// `InventoryClickEvent` — a slot click inside a player-owned
    /// container-0 menu (or an open mode menu) with
    /// `current`/`cursor` as the pre-click stacks. Return `false` to
    /// cancel (`BarebonesScen` gear gate, `ColdWeaponsScen`
    /// fire-aspect-book gate).
    InventoryClick,
    /// `PrepareItemCraftEvent` — `CraftingMenu.slotsChanged`
    /// (`CraftingMenu`) recomputed the crafting result;
    /// `result` is mutable (`None` clears it — the Java
    /// `getInventory().setResult(null)`), same as the vanilla call
    /// site uses for the recipe book preview. `matrix` is the
    /// `CraftingInventory` grid (`getMatrix()`), ingredients
    /// included, for `DiamondlessScen`/`GoldRushScen`/
    /// `BarebonesScen` bans.
    PrepareItemCraft,
    /// `PlayerToggleSneakEvent` — `ServerGamePacketListenerImpl`
    /// sneak edge, fired for both directions. `BidenBlastScen`
    /// charges while sneaking and releases on the toggle off.
    Sneak,
    /// `PlayerGameModeChangeEvent` — `ServerPlayer.setGameMode`
    /// (`ServerPlayer`). `CreativeRandomDropsScen`
    /// watches for a manual exit from the granted creative window.
    GameModeChange,
    /// `ServerboundCustomClickActionPacket` — a dialog button click
    /// (`ClickEvent.Custom` / `dynamic/custom`, vanilla
    /// `ServerCommonPacketListenerImpl.handleCustomClickAction`). `id` is the
    /// action identifier the last dialog carried; `payload` is the merged
    /// dialog-input NBT (`None` for a click with no inputs).
    CustomClick,
    /// `ServerboundResourcePackPacket` status in play (`ServerCommonPacketListenerImpl.handleResourcePackResponse`,
    /// ): the hook gets the pack UUID and the action ordinal.
    ResourcePackStatus,
    /// `ServerboundCustomPayloadPacket` on a channel a guest registered with `events.register-incoming-channel`
    /// (`ServerGamePacketListenerImpl.handleCustomPayload`): the hook gets the channel and the payload bytes.
    PluginMessage,
    /// `PlayerInteractEntityEvent` — `ServerGamePacketListenerImpl`
    /// `handleInteract` on any entity (the non-villager
    /// `PlayerInteractEntityEvent`, before the type-specific
    /// `Entity.interact` runs). `false` cancels the interact
    /// (`DisableEndCrystalsScen` removes the crystal it denies).
    EntityInteract,
    /// Health score edge — `ceil(health + absorption)` changed for a player
    /// (vanilla `ServerPlayer.doTick` → `updateScoreForCriteria(HEALTH)`),
    /// checked in `health::tick_player`. Only fires when the mode listens.
    HealthScore,
    // ---- UHC catch-up wave 2 seams (appended; no discriminant moves) -----
    /// `PlayerFishEvent` — the cast (`FishingRodItem.use` →
    /// `new FishingHook`) and the landed catch (`FishingHook.retrieve`'s loot
    /// loop, `FishingHook`). `state` is the Bukkit `State` name;
    /// `caught` the caught stack, mutable, `None` for a cast. `false` cancels.
    Fish,
    /// `WeatherChangeEvent` / `ThunderChangeEvent` — the level's storm
    /// (`thunder == false`) or thunder (`thunder == true`) flag is about to
    /// flip (`ServerLevel.advanceWeatherCycle`). `false` keeps the old state.
    WeatherChange,
    /// `WorldLoadEvent` — `Server::add_level` finished creating the level.
    WorldLoad,
    /// `PortalCreateEvent` — a fire completed a portal frame
    /// (`BaseFireBlock.onPlace`, `BaseFireBlock`). `false`
    /// leaves the frame unlit.
    PortalCreate,
    /// `InventoryPickupItemEvent` — a hopper pulling a ground item
    /// (`HopperBlockEntity.suckInItems`). `false` leaves it on the ground.
    HopperPickup,
    /// `InventoryDragEvent` — a quick-craft drag completed inside
    /// `AbstractContainerMenu.doClick` (`AbstractContainerMenu`,
    /// Paper patch #5). Observe-only: the call site dispatches it with the
    /// pre-drag cursor and the stacks the drag wrote (`DeathListScen`'s
    /// next-tick paper refresh).
    InventoryDrag,
    /// `BlockBreakEvent.getExpToDrop()` — the block XP a player break will
    /// award (`ServerPlayerGameMode.destroyBlock`, Paper patch #9: the value
    /// is computed from `block.getExpDrop(...)` when the event is built and
    /// `popExperience`'d after the block write). Fired from `break_block`
    /// before the destroy; `Some(xp)` replaces the vanilla amount
    /// (`event.setExpToDrop` — `DiamondlessScen` zeroes diamond ore).
    BlockBreakExp,
    /// `LeavesDecayEvent` — a decaying leaf is about to drop and be removed
    /// (`LeavesBlock.randomTick`, Paper patch `LeavesBlock`).
    /// Observe-only in Java (no listener cancels it); the hook collects extra
    /// stacks spawned at the block centre (`AppleRateListener.onLeavesDecay`
    /// adds an apple, `AppleRateListener`, 2.3.96-B).
    LeavesDecay,
    // ---- UHC-only seam: combat telemetry ------------------------------------
    /// The collect-only combat telemetry pair (`CombatSwapTelemetry` +
    /// `CombatPacketTimer`, 2.3.99-2.3.101-B): hotbar-slot changes, the three
    /// client packets, player-vs-player hits and shield disarms. One bit for
    /// the four hooks below — they exist only to feed that state machine, and
    /// a mode either collects this data or does not.
    ///
    /// **UHC-only, kept in the host on purpose** (`docs/plan/base-plugin-split.md`
    /// P10, slice 12): only the UHC guest's anti-cheat telemetry reads it, and it
    /// needs client-packet timing that no generic WIT event carries. It stays a
    /// host seam until guests get generic serverbound packet hooks; no other
    /// mode may build on it.
    CombatTelemetry,
    /// `VillagerAcquireTradeEvent` — a villager is about to acquire one
    /// generated offer (`AbstractVillager.tryAcquireTrade`, Paper patch
    /// `AbstractVillager`).
    /// Fired per offer from `draw_trade_sets` for the new-villager list, the
    /// level-up list and the profession list, before the offer joins the
    /// merchant's list (`addOffersFromItemListings[WithoutDuplicates]`,
    /// `AbstractVillager`).
    VillagerAcquireTrade,
    // ---- UHC catch-up: log feeds -------------------------------------
    /// `PlayerChangedWorldEvent` — the player moved to another world
    /// (`ServerPlayer.teleport`'s cross-level path, `Server::change_level`).
    /// Fired after the move applied, so `player.getWorld()` is the new
    /// level (`DimensionLogService.onDimensionChange`,
    /// `DimensionLogService`).
    DimensionChange,
    /// `PlayerStartSpectatingEntityEvent` — Paper fires it from
    /// `ServerPlayer.setCamera` when the camera becomes another entity
    /// (`ServerPlayer`, "Add PlayerStartSpectatingEntityEvent");
    /// the Bukkit interact/attack pair it also listens on never reaches the
    /// server for a spectator client, so this one hook carries the whole
    /// listener. `false` refuses the camera change
    /// (`event.setCancelled(true)`).
    SpectatorStart,
    // ---- UHC catch-up wave 2 seams: Biden Blast fireballs ----------------
    /// `ProjectileHitEvent` against a fireball — `Fireball.onHit`
    /// (`Fireball`), fired before the hit applies and before
    /// `LargeFireball.onHit` explodes it.
    FireballHit,
    /// `ExplosionPrimeEvent` — `LargeFireball.onHit`'s explosion
    /// (`LargeFireball`), fired before `level.explode`; a listener
    /// may cancel it or rewrite its radius and fire flag.
    ExplosionPrime,
    /// `ProjectileLaunchEvent` — a player-owned `Projectile` entity was spawned
    /// (`entities::notify_projectile_launch`). Observe-only.
    ProjectileLaunch,
    /// Non-player removal, recorded once by the entity store.
    EntityRemove,
    /// `ContainerOpenEvent`: a chest, barrel, shulker box or ender chest was opened
    /// (`containers::plugin_open_viewers`). The viewer list is its mutable half.
    ContainerOpen,
    /// `InventoryChangedEvent`: one player's inventory slots changed during a tick
    /// (`inventory::notify_inventory_changes`). Observe-only.
    InventoryChanged,
    /// `EnderChestChangedEvent` (`inventory::notify_ender_chest_changes`): one player's ender-chest slots
    /// changed during a tick. Observe-only.
    EnderChestChanged,
    /// `GuiClickAppliedEvent` (`inventory::click` tail): an allowed click on a free GUI ran the click
    /// engine. Observe-only.
    GuiClickApplied,
    PlayerLeashEntity,
    EntityMount,
    EntityPickupItem,
    EntityDropItem,
    ProjectileImpact,
    /// `PlayerPickupArrowEvent` (`arrow_try_pickup`): a player is about to take a stuck arrow or trident.
    PlayerPickupArrow,
    /// `PlayerInteractEvent` (LEFT_CLICK_BLOCK): a dig start on a block (`START_DESTROY_BLOCK`), the
    /// attack swing that a selection wand or a protection plugin cancels. Appended last so the
    /// existing [`EventMask`] bits stay put.
    BlockLeftClick,
    /// `RegionJobFinished` (`region_jobs`): a bulk-write job ended, all its writes ran or it was
    /// cancelled. Observe-only.
    RegionJobFinished,
    /// Observe player health or absorption actually lost, before death handling.
    DamageCommitted,
    /// `PrepareItemEnchantEvent` preview gate: an enchanting table's three
    /// offer buttons were priced (`EnchantmentMenu.slotsChanged`); the mode
    /// may veto individual buttons before the costs/clues reach the client.
    EnchantOffers,
}
/// Bitset over [`EventKind`] — `GameMode::listens()` result, snapshotted
/// into `Server::listen_mask` by `set_game`. `EMPTY` = the mode overrides
/// no hooks (`VanillaGame`), so every call site short-circuits without
/// constructing hook arguments.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct EventMask(u128);

impl EventMask {
    pub const EMPTY: EventMask = EventMask(0);

    /// Empty builder.
    pub const fn new() -> Self {
        EventMask(0)
    }
    /// Add one kind (`EventMask::EMPTY.with(EventKind::Chat)` or
    /// `EventMask::of(&[..])` for a whole override list).
    pub const fn with(self, k: EventKind) -> Self {
        EventMask(self.0 | (1u128 << k as u8))
    }
    /// Build from a slice — the guest `listens()`/`wanted_kinds` form.
    pub fn of(kinds: &[EventKind]) -> Self {
        let mut m = EventMask(0);
        for &k in kinds {
            m = m.with(k);
        }
        m
    }
    /// Is the mode listening to `k`?
    #[inline]
    pub const fn has(self, k: EventKind) -> bool {
        self.0 & (1u128 << k as u8) != 0
    }
    /// No hook overridden.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// Bitwise union of two event masks.
    #[inline]
    pub const fn union(self, other: EventMask) -> EventMask {
        EventMask(self.0 | other.0)
    }
}

impl core::ops::BitOr for EventMask {
    type Output = EventMask;
    #[inline]
    fn bitor(self, rhs: EventMask) -> EventMask {
        self.union(rhs)
    }
}

/// `EntityDamageEvent` view handed to [`GameMode::on_damage_ctx`].
#[derive(Debug)]
pub struct DamageInfo {
    /// Victim entity id (player).
    pub victim: i32,
    /// Attacking player/entity eid (projectile shots resolve to the owner).
    pub attacker: Option<i32>,
    /// Damage-type registry name.
    pub cause: &'static str,
    /// `event.getDamageSource().getDirectEntity().getType()` — the registry
    /// name of the entity that landed the hit (`None` for environment damage
    /// and for player melee, where the direct entity is the attacker).
    /// Scenarios read it for the Bukkit damager tests
    /// (`NoCleanScen.isCrystalOrTntExplosion`).
    pub direct_entity_type: Option<&'static str>,
    /// `source.getDirectEntity().getId()` — the network id of the entity that
    /// landed the hit (`None` for environment damage and for a melee swing,
    /// where the direct entity is the attacker and the id is `attacker`).
    /// R80 carries it so the WIT `entity-damage` record can name the
    /// projectile on the player-victim path too.
    pub direct_eid: Option<i32>,
    /// Incoming amount before armor/effects (`EntityDamageEvent#getDamage`).
    pub amount: f32,
}

/// Where a respawn lands — `RespawnAction` parity with the Meetups port.
#[derive(Debug, Clone, Copy)]
pub enum RespawnChoice {
    /// Vanilla: world spawn / `respawn_point`, survival gamemode.
    Default,
    /// Spectator at the given position (dead players never respawn alive in
    /// Meetups — `hardcore=true` parity).
    Spectate(Vec3),
}

/// Mode answer to a GUI-menu click (mirrors the guest-facing
/// `GuiClickAction`; re-declared here so the hook surface stays
/// independent of any guest crate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiClick {
    /// `event.setCancelled(true)` — full resync.
    Cancel,
    /// Let the click run like a real chest click.
    Allow,
    /// Close the menu after the click.
    Close,
}

/// Synchronous game-mode hooks run on the tick thread. Implementers MUST be
/// cheap — this is the hot path. Returning `false`/`Cancel` from a
/// `*_cancellable` hook reverts the change (vanilla event-cancel semantics).
///
/// All methods have permissive defaults so a module can implement only the
/// hooks it needs.
pub trait GameHooks: Send {
    /// Which hooks this driver overrides — **required** so a new mode
    /// cannot silently forget the mask (an unmasked hook call would build
    /// its args for nothing, and skipped hooks would mis-default). Call
    /// sites guard on `Server::listen_mask`, which `set_game` snapshots
    /// from here. List exactly the methods you override; defaulted
    /// forwarding (e.g. `on_damage_ctx` → `on_damage`) counts at the
    /// *call site's* kind.
    fn listens(&self) -> EventMask;
    /// After `placeNewPlayer` completes (player is in `server.players`).
    fn on_join(&mut self, _host: &mut dyn HostOps, _player: i32) {}
    /// Before the player is removed (can still read `server.players`).
    fn on_quit(&mut self, _host: &mut dyn HostOps, _player: i32) {}
    /// `PlayerGameModeChangeEvent` (MONITOR, not cancellable) — observed
    /// after the new gamemode is applied (`Server::set_gamemode`). UHC uses
    /// it for `/uhcspectateback` and `CreativeRandomDropsScen`'s manual-exit
    /// sweep.
    fn on_gamemode_change(&mut self, _host: &mut dyn HostOps, _player: i32, _mode: i32) {}
    /// The player's rounded health score (`ceil(health + absorption)`) changed
    /// (`EventKind::HealthScore`). Vanilla updates the `health` criterion here.
    fn on_health_score(&mut self, _host: &mut dyn HostOps, _player: i32, _score: i32) {}
    /// Every tick after entity tracking.
    fn on_tick(&mut self, _host: &mut dyn HostOps) {}
    /// Server stop, before the final save (`tick::save_on_stop`): the mode's writes and entity cleanup are part of that save, and
    /// every queued file write has landed when the stop returns. Flush mode-owned logs here too.
    /// Not listen-masked (runs once).
    fn on_shutdown(&mut self, _host: &mut dyn HostOps) {}
    /// Optional hot-restart state save hook (`beichenmc:hot-restart@0.1.0`).
    /// Runs right before quiesce on the outgoing worker; returns `(plugin_id, bytes)` pairs.
    ///
    /// Contract: plugin ids are unique and non-empty, each blob is at most
    /// 4 MiB, and the aggregate is bounded (see
    /// `beichen_plugin_host::sanitize_plugin_hot_states`, which the plugin
    /// bridge applies to the combined WASM + native-inner result and which
    /// `PluginHost` applies to guest `on-hot-save` returns). Implementations
    /// reached without the bridge should self-bound to the same caps.
    /// Default (native modes without hot-restart support): no state saved,
    /// restore is a no-op — both fail safely.
    fn on_hot_save(&mut self, _host: &mut dyn HostOps) -> Vec<(String, Vec<u8>)> {
        Vec::new()
    }
    /// Optional hot-restart state restore hook (`beichenmc:hot-restart@0.1.0`).
    /// Runs on the replacement worker after `on-enable` and live player adoption.
    /// Receives the sanitized pairs from `on_hot_save` (snapshot order
    /// preserved, first entry per plugin id wins); a mode with no matching
    /// entry is simply not called by the WASM host.
    fn on_hot_restore(&mut self, _host: &mut dyn HostOps, _states: &[(String, Vec<u8>)]) {}
    /// Chat message (`message` is mutable — plugins/modes may rewrite the
    /// broadcast text); return true to cancel broadcast.
    fn on_chat(&mut self, _host: &mut dyn HostOps, _player: i32, _message: &mut String) -> bool { false }
    /// Player death (`Player.damage` → health <= 0).
    fn on_death(&mut self, _host: &mut dyn HostOps, _player: i32) {}
    /// Damage about to apply; return false to cancel.
    fn on_damage(&mut self, _host: &mut dyn HostOps, _player: i32, _amount: f32) -> bool { true }
    /// Block break; return false to cancel (block stays, ack sent).
    fn on_block_break(&mut self, _host: &mut dyn HostOps, _player: i32, _pos: BlockPos, _state: BlockState) -> bool { true }

    /// `BlockBreakEvent.getExpToDrop()` (`ServerPlayerGameMode.destroyBlock`,
    /// Paper patch #9) — the block XP a harvesting player break will award.
    /// `Some(xp)` replaces the vanilla amount (`event.setExpToDrop`); the
    /// vanilla draw still happens, so a vetoed break consumes the same
    /// random as Java's (`block.getExpDrop` runs at event construction).
    /// Default `None` keeps vanilla (`DiamondlessScen` zeroes diamond ore).
    fn on_block_break_exp(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _pos: BlockPos,
        _state: BlockState,
    ) -> Option<i32> {
        None
    }
    /// Block place; return false to cancel.
    /// Block interact (right-click `useWithoutItem` gate — chest open etc.);
    /// return false to cancel the open/activate (`PlayerInteractEvent`
    /// cancel parity: nothing opens, the client prediction is reverted).
    fn on_block_interact(&mut self, _host: &mut dyn HostOps, _player: i32, _pos: BlockPos) -> bool { true }

    /// `PlayerInteractEvent` (LEFT_CLICK_BLOCK) on a dig start. Return false to cancel: the block
    /// stays whole and the client gets the real block back (`sync_block`).
    fn on_block_left_click(&mut self, _host: &mut dyn HostOps, _player: i32, _pos: BlockPos, _face: u8) -> bool { true }

    /// `RegionJobFinished`: a `region_jobs` job ended. Observe-only.
    fn on_region_job_finished(&mut self, _host: &mut dyn HostOps, _job: &crate::region_jobs::JobReport) {}

    /// `PlayerInteractEvent` (RIGHT_CLICK_BLOCK) with the click's fuller
    /// context — the clicked `face`, the `hand` and whether the client was
    /// sneaking. Defaults to [`Self::on_block_interact`], so a mode that only
    /// needs the position keeps overriding the simpler hook; the guest path
    /// overrides this one because its event record carries all of it.
    fn on_block_interact_faced(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        _face: u8,
        _hand: i32,
    ) -> bool {
        self.on_block_interact(host, player, pos)
    }
    fn on_block_place(&mut self, _host: &mut dyn HostOps, _player: i32, _pos: BlockPos, _state: BlockState) -> bool { true }
    /// Entity attack; return false to cancel.
    fn on_attack(&mut self, _host: &mut dyn HostOps, _player: i32, _target: i32) -> bool { true }

    /// A melee hit LANDED on a living target — `EntityDamageByEntityEvent` at
    /// MONITOR with `ignoreCancelled` for the attacker's main-hand item
    /// (`CustomItemManager.onPlayerDamageEntity`, `api/items/
    /// CustomItemManager`: the plugin item's `onAttackEntity`
    /// reads `event.isCritical()`). Fires after the damage applied, so the
    /// item's own cue cannot change whether the hit landed. Masked on
    /// [`EventKind::Attack`].
    fn on_melee_hit(
        &mut self,
        _host: &mut dyn HostOps,
        _attacker: i32,
        _target: i32,
        _critical: bool,
        _final_damage: f32,
    ) {
    }

    // ---- mode-rich hooks (Meetups). All defaulted → additive. ----

    /// `EntityDamageEvent` position: fired inside `hurt_player` after
    /// creative/gamerule gates, before the armor pipeline consumes `amount`.
    /// `info.amount` is mutable (`event.setDamage`); return false to cancel
    /// the damage entirely.
    fn on_damage_ctx(&mut self, host: &mut dyn HostOps, info: &mut DamageInfo) -> bool {
        self.on_damage(host, info.victim, info.amount)
    }
    /// Observer only. `dealt` is actual health loss, not overkill or absorption.
    fn on_damage_committed(&mut self, _host: &mut dyn HostOps, _info: &DamageInfo, _dealt: f32, _absorbed: f32) {}
    /// `PlayerDeathEvent` position: fired inside `die` after the drops list
    /// is captured but before items scatter. The outcome suppresses the
    /// drop scatter and/or the public death message.
    fn on_death_ctx(&mut self, host: &mut dyn HostOps, info: DeathInfo) -> DeathOutcome {
        self.on_death(host, info.victim);
        DeathOutcome::default()
    }
    /// Mode command dispatch — commands registered into `server.commands`
    /// route here (`PlayerCommandPreprocessEvent`-equivalent for mode
    /// commands). `player` is `None` for console/RCON. Returns
    /// `(handled, output)`: `output` becomes the command output (RCON
    /// reply), and `handled = false` reports the line unclaimed (the
    /// dispatcher answers `UNKNOWN_COMMAND`); handled with empty output
    /// stays silent. Mode chat sends still go through the host as usual.
    fn on_command(
        &mut self,
        _host: &mut dyn HostOps,
        _player: Option<i32>,
        _label: &str,
        _args: &[String],
    ) -> (bool, String) {
        (false, String::new())
    }
    /// Command tab-completion values owned by the mode — Bukkit's
    /// `BasicCommand#tabComplete`/brigadier `.suggests(...)` provider. The
    /// server walks the declared tree first (`command::suggest`); this hook
    /// answers only the argument positions whose values the mode owns (the
    /// UHC saved-config names for `/cargarconfig <nombre>`,
    /// `HostConfigCommands`). `command` is the full line without
    /// the leading `/`; `None` means "the mode has no opinion" and the
    /// vanilla/provider answer stands.
    fn on_command_suggest(&self, _command: &str) -> Option<Vec<String>> {
        None
    }
    /// `PlayerCommandPreprocessEvent` gate — fired at the command
    /// preprocess site before builtin dispatch; `name`/`args` are mutable
    /// (the rewritten line is what dispatches). Return `true` to cancel
    /// (silently, like Bukkit).
    fn on_command_preprocess(
        &mut self,
        _host: &mut dyn HostOps,
        _player: Option<i32>,
        _name: &mut String,
        _args: &mut Vec<String>,
    ) -> bool {
        false
    }
    /// `client_command` PERFORM_RESPAWN — the mode picks the respawn shape.
    fn on_respawn(&mut self, _host: &mut dyn HostOps, _player: i32) -> RespawnChoice {
        RespawnChoice::Default
    }
    /// Post-`respawn()` stash restore (duel losers) — runs after vitals reset
    /// inside `handle_respawn_packet`. Default no-op (vanilla: no stashes).
    fn duel_respawn_hook(&mut self, _host: &mut dyn HostOps, _player: i32) {}
    /// `PlayerInteractEvent` on air right-click (`use_item` packet);
    /// `stack` is the held item (cloned — the hook reads `custom_data`) and
    /// `hand` is the interacting hand the packet named (0 main, 1 off) —
    /// `ServerGamePacketListenerImpl.handleUseItem` reads
    /// `packet.hand()` and passes it to `ServerPlayerGameMode.useItem`
    /// (`ServerGamePacketListenerImpl`,
    /// `ServerPlayerGameMode`), and Bukkit carries that same hand
    /// on the event. Return false to cancel the use.
    fn on_item_use(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _stack: &mc_protocol::item::ItemStack,
        _hand: u8,
    ) -> bool {
        true
    }
    /// `PlayerItemConsumeEvent` — fired before the consumable applies
    /// (food, potion contents, `on_consume_effects`) and before the stack
    /// decrements (`LivingEntity`). Return `false` to abort the
    /// consume: nothing is applied, the stack stays, the use state clears
    /// and the held slot is resynced (`event.isCancelled()` path).
    fn on_item_consume(&mut self, _host: &mut dyn HostOps, _player: i32, _item_name: &str) -> bool {
        true
    }
    /// `PlayerItemConsumeEvent` stack variant — full-stack gate (golden-head
    /// custom-id). Default forwards to `on_item_consume(name)` so modes that
    /// only override the name hook keep vanilla behavior.
    fn on_item_consume_stack(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _stack: &mc_protocol::item::ItemStack,
    ) -> bool {
        self.on_item_consume(_host, _player, _stack.item.name())
    }
    /// `PlayerTeleportEvent` duel-dome gate (`DuelManager.onDuelTeleport`) —
    /// pearl/chorus teleports land inside the dome or not at all. `/tp`
    /// never consults this hook. Default-true (vanilla: no domes).
    fn on_teleport_allowed(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _to: Vec3,
    ) -> bool {
        true
    }
    /// Denial follow-up for `on_teleport_allowed == false` — the mode tells
    /// the player why (`game.duel.dome_blocked`). Default no-op.
    fn on_teleport_denied(&mut self, _host: &mut dyn HostOps, _player: i32) {}
    /// Every actual projectile impact, before its hit effects (ownerless included).
    fn on_projectile_impact(
        &mut self,
        _host: &mut dyn HostOps,
        _projectile: i32,
        _shooter: Option<i32>,
        _hit_entity: Option<i32>,
        _hit_block: Option<BlockPos>,
    ) {}

    /// Cancellable, pre-mutation entity link/item actions (Paper event semantics).
    fn on_entity_action(
        &mut self,
        _host: &mut dyn HostOps,
        _action: EntityAction<'_>,
    ) -> bool { true }

    /// Paper `EntityRemoveEvent`, delivered after the entity leaves its store.
    fn on_entity_remove(
        &mut self,
        _host: &mut dyn HostOps,
        _entity: i32,
        _cause: beichen_player::entity::store::RemovalCause,
    ) {}

    /// Projectile → player hit; `shooter` is the resolved owner eid.
    fn on_projectile_hit(&mut self, _host: &mut dyn HostOps, _shooter: i32, _victim: i32) {}
    /// `PlayerMoveEvent` gate — false cancels the move (combat locks).
    fn on_move_allowed(&mut self, _host: &mut dyn HostOps, _player: i32, _to: Vec3) -> bool { true }
    /// Portal travel attempt — return false to cancel (Meetups always cancels).
    /// `portal` is the portal the player entered (`PlayerPortalEvent.getCause`).
    fn on_portal(&mut self, _host: &mut dyn HostOps, _player: i32, _portal: beichen_player::PortalKind) -> bool { true }
    /// `EntityPortalEvent`: a mob or item about to use a portal; false keeps it in place.
    fn on_entity_portal(&mut self, _host: &mut dyn HostOps, _entity: i32, _portal: beichen_player::PortalKind) -> bool { true }
    /// `PlayerInteractEvent` LEFT_CLICK_AIR — `ServerboundSwingPacket`
    /// arm-swing (witch wand cycle). `stack` is the main-hand item.
    fn on_swing(&mut self, _host: &mut dyn HostOps, _player: i32, _stack: &mc_protocol::item::ItemStack) {}
    /// Projectile → block/ground hit (`SnowballBlockDrop`, `VanillaDrops`,
    /// `MysteryEgg` block pickups). `pos` = hit block, `item_name` = the
    /// projectile item id (`snowball`/`egg`/`ender_pearl`/`potion`…).
    fn on_projectile_hit_block(
        &mut self,
        _host: &mut dyn HostOps,
        _shooter: Option<i32>,
        _pos: mc_data::math::BlockPos,
        _item_name: &str,
    ) {
    }
    /// Click inside a mode-owned GUI menu (`MenuKind::Gui`); `input` is the
    /// raw click-type id so modes can distinguish shift-pickups.
    fn on_gui_click(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _slot: i32,
        _input: i32,
        _button: i32,
    ) -> GuiClick {
        GuiClick::Allow
    }

    /// Dialog button click (`ServerboundCustomClickActionPacket` →
    /// `ServerCommonPacketListenerImpl.handleCustomClickAction`): `id` is the
    /// action identifier, `payload` the dialog inputs the client merged into
    /// the action (`DialogResponseView` equivalent).
    fn on_custom_click(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _id: &str,
        _payload: Option<&mc_nbt::Compound>,
    ) {
    }

    /// `ServerboundResourcePackPacket` in play, fired before the decline check: `id` is the pack UUID,
    /// `action` the `ServerboundResourcePackPacket.Action` ordinal (`configuration::resource_pack_action`).
    fn on_resource_pack_status(&mut self, _host: &mut dyn HostOps, _player: i32, _id: uuid::Uuid, _action: i32) {}

    /// A play-state `ServerboundCustomPayloadPacket` (`ServerGamePacketListenerImpl.handleCustomPayload`):
    /// `channel` is the channel name and `data` the bytes after it. Called only while a listener is present.
    fn on_plugin_message(&mut self, _host: &mut dyn HostOps, _player: i32, _channel: &str, _data: &[u8]) {}

    // ---- K3 event seams (`docs/event-hooks.md`). Every hook mirrors one
    // Bukkit event: `Cancellable` events are `-> bool` where **returning
    // false cancels the action** (the same polarity as `on_damage` /
    // `on_block_break`; Bukkit's `isCancelled()` is its negation), and
    // mutable event fields arrive as `&mut` so the mode can rewrite them.

    /// `EntityRegainHealthEvent` — fired inside `LivingEntity.heal`
    /// (`LivingEntity`, Paper patch #20) before the amount is
    /// added, from every heal source (food regen, saturation effect,
    /// instant-health potions, `/heal`). `amount` is the raw heal;
    /// return `false` to drop it (UHC regen nerfs).
    fn on_regain_health(&mut self, _host: &mut dyn HostOps, _player: i32, _amount: f32) -> bool {
        true
    }

    /// `FoodLevelChangeEvent` — fired before a food-level write
    /// (`FoodData.add`/starvation drain, Paper patch `FoodData` #1/#2,
    /// `SaturationMobEffect` #0). `level` is the proposed new food
    /// level (`event.setFoodLevel`, clamped 0..20 afterwards); return
    /// `false` to keep the current level (the lobby hunger freeze).
    fn on_food_level_change(&mut self, _host: &mut dyn HostOps, _player: i32, _level: &mut i32) -> bool {
        true
    }

    /// `EntityPotionEffectEvent` — fired before an effect is added, removed
    /// or cleared (`LivingEntity` addEffect,
    /// `LivingEntity` removeAllEffects, plus expiry). `effect` is
    /// the instance being written (`None` for a pure removal; **mutable** —
    /// `SlowFallingNerf` rewrites its duration); return `false` to cancel
    /// the write (class immunities).
    fn on_potion_effect(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _action: PotionEffectAction,
        _effect: Option<&mut mc_rules::effects::MobEffectInstance>,
    ) -> bool {
        true
    }

    /// `CraftItemEvent` — fired when the packed crafting-result slot is
    /// taken (`ServerGamePacketListenerImpl`). `result` is the
    /// stack the recipe produced (`event.getCurrentItem`, mutable);
    /// return `false` to cancel the craft (grid kept, container resynced).
    fn on_craft_item(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _result: &mut mc_protocol::item::ItemStack,
    ) -> bool {
        true
    }

    /// `EnchantItemEvent` — fired by `EnchantmentMenu.clickMenuButton`
    /// (`EnchantmentMenu`, Paper patch #4) after
    /// `getEnchantmentList` picked the offers and before the item or the
    /// lapis is touched. `cost` is the offer's level requirement
    /// (`getExpLevelCost`, `EnchantmentMenu.costs[button]`) and `button` the
    /// clicked offer (`whichButton()`, 0-2; vanilla then charges `button + 1`
    /// levels); `enchants` is `event.getEnchantsToAdd()` (mutable — the UHC
    /// scenarios strip knockback/lunge/fire-aspect entries, and an emptied
    /// list aborts the enchant). `table` is the enchanting table block
    /// (`event.getEnchantBlock()` — the bookshelf-limit recount needs it).
    /// Return `false` to cancel (no XP, no lapis, item kept).
    fn on_enchant_item(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _table: mc_data::math::BlockPos,
        _cost: i32,
        _button: i32,
        _enchants: &mut Vec<EnchantOffer>,
    ) -> bool {
        true
    }

    /// `PrepareItemEnchantEvent` preview gate — fired when an enchanting
    /// menu's three offer buttons were priced (costs + clues in
    /// `EnchantmentMenu.slotsChanged`), before the data reaches the
    /// client. `offers` carries one entry per priced button in button
    /// order (`shelves` = raw feeding-bookshelf count, `hint` = the
    /// button's clue enchantment registry name, empty without a clue).
    /// Returns one verdict per offer: `false` clears that button's preview
    /// (cost 0, clues -1 — which also makes the click path refuse it);
    /// a short reply treats the missing tail as allowed. Default: allow
    /// every offer (vanilla).
    fn on_enchant_offers(
        &mut self,
        _host: &mut dyn HostOps,
        offers: &[EnchantPreviewOffer],
    ) -> Vec<bool> {
        vec![true; offers.len()]
    }

    /// Called before post-piercing-attack effects (lunge) fire when not already
    /// on cooldown. Returns cooldown ticks to apply after firing (`0` = no cooldown).
    fn on_lunge_cooldown(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _level: i32,
    ) -> i32 {
        0
    }

    /// `PrepareAnvilEvent` — fired whenever `AnvilMenu.createResult`
    /// recomputes the output (`AnvilMenu`). `result` is
    /// the computed output (`event.setResult`, mutable — `None` clears it);
    /// not cancellable in Bukkit.
    fn on_prepare_anvil(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _result: &mut Option<mc_protocol::item::ItemStack>,
    ) {
    }

    /// `EntityPickupItemEvent` — fired from `ItemEntity.playerTouch`
    /// (`ItemEntity`) before the stack merges into the inventory.
    /// `stack` is the item entity's stack (`item.setItemStack`, mutable);
    /// return `false` to leave the item on the ground.
    fn on_pickup_item(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _item: i32,
        _stack: &mut mc_protocol::item::ItemStack,
    ) -> bool {
        true
    }

    /// `PlayerPickupArrowEvent` (`arrow_try_pickup`): `player` is about to take the stuck arrow or
    /// trident `arrow`; `false` cancels the pickup for that player only.
    fn on_pickup_arrow(&mut self, _host: &mut dyn HostOps, _player: i32, _arrow: i32) -> bool {
        true
    }

    /// `PlayerDropItemEvent` — fired from `Player.drop`
    /// (`LivingEntity`) before the item entity spawns; return
    /// `false` to cancel (nothing leaves the inventory).
    fn on_drop_item(&mut self, _host: &mut dyn HostOps, _player: i32) -> bool {
        true
    }

    /// `EntityExplodeEvent` / `BlockExplodeEvent` — fired from
    /// `ServerExplosion.explode` (`ServerExplosion`, Paper patch #6)
    /// with the blocks the blast would destroy, *after* entity damage
    /// (`hurtEntities`) and before the block-destruction loop.
    /// `blocks` is that list (`event.blockList()`, mutable); return `false`
    /// to cancel the block damage (the explosion packet still goes out).
    fn on_explode(
        &mut self,
        _host: &mut dyn HostOps,
        _center: Vec3,
        _source: Option<i32>,
        _blocks: &mut Vec<BlockPos>,
    ) -> bool {
        true
    }

    /// `ProjectileHitEvent` against a fireball (`Fireball.onHit`,
    /// `Fireball`) — fired once per landed hit, before the hit
    /// applies and before the explosion (`LargeFireball.onHit`). `fireball` is
    /// the fireball's network eid.
    fn on_fireball_hit(&mut self, _host: &mut dyn HostOps, _fireball: i32) {}

    /// `ProjectileLaunchEvent` (Paper) for a player-owned projectile, fired from
    /// `entities::notify_projectile_launch` once the entity is in the store.
    /// `projectile` is its network id, `shooter` the launching player's eid,
    /// `kind` its entity type name. Observe-only.
    fn on_projectile_launch(&mut self, _host: &mut dyn HostOps, _projectile: i32, _shooter: i32, _kind: &str) {}

    /// `ContainerOpenEvent` (`containers::plugin_open_viewers`): `viewers` holds every player in `level`
    /// and is the audience of the open's lid animation, sound and block event. A hook may narrow it.
    fn on_container_open(
        &mut self,
        _host: &mut dyn HostOps,
        _opener: i32,
        _level: crate::level::LevelId,
        _pos: mc_data::math::BlockPos,
        _container: &str,
        _viewers: &mut Vec<i32>,
        _silent: &mut bool,
    ) {
    }
    /// `InventoryChangedEvent` (`inventory::notify_inventory_changes`): one player's slots that changed this
    /// tick, ascending, as `(slot, before, after)`. Observe-only.
    fn on_inventory_changed(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
    }
    /// `EnderChestChangedEvent` (`inventory::notify_ender_chest_changes`): one player's ender-chest slots
    /// that changed this tick, ascending, as `(slot, before, after)`. Observe-only.
    fn on_ender_chest_changed(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
    }
    /// `GuiClickAppliedEvent`: the free GUI of `player` after an allowed click ran the click engine;
    /// `items` are read from its open menu by the bridge. Observe-only.
    fn on_gui_click_applied(&mut self, _host: &mut dyn HostOps, _player: i32) {}

    /// `ExplosionPrimeEvent` — fired from `LargeFireball.onHit`
    /// (`LargeFireball`) before `level.explode`, with the vanilla
    /// radius and fire flag. Returns `None` to cancel the explosion, else the
    /// radius and fire flag the explosion uses (`setRadius` / `setFire`).
    fn on_explosion_prime(
        &mut self,
        _host: &mut dyn HostOps,
        _fireball: i32,
        radius: f32,
        fire: bool,
    ) -> Option<(f32, bool)> {
        Some((radius, fire))
    }

    /// `PotionSplashEvent` — fired from `ThrownSplashPotion.onHit`
    /// (`ThrownSplashPotion`) after the impacted entities were
    /// collected, before the effects land. Return `false` to cancel
    /// (`return !event.isCancelled()`, Paper `ThrownSplashPotion`
    /// patch #3).
    fn on_potion_splash(
        &mut self,
        _host: &mut dyn HostOps,
        _thrower: Option<i32>,
        _pos: Vec3,
    ) -> bool {
        true
    }

    /// `PlayerItemHeldEvent` — fired on a hotbar switch
    /// (`ServerGamePacketListenerImpl.handleSetCarriedItem`,
    /// `ServerGamePacketListenerImpl`). `slot` is the requested
    /// 0..8 slot; return `false` to veto the switch (the old slot is
    /// re-sent to the client).
    fn on_item_held(&mut self, _host: &mut dyn HostOps, _player: i32, _slot: i32) -> bool {
        true
    }

    // ---- combat telemetry seams (`EventKind::CombatTelemetry`) -----------
    //
    // The collect-only pair `CombatSwapTelemetry` + `CombatPacketTimer`
    // (2.3.99-2.3.101-B). All six are observe-only and default to no-ops;
    // the call sites are masked on [`EventKind::CombatTelemetry`], so a mode
    // that does not collect pays one bit test and nothing else.

    /// The `HELD_ITEM_SLOT` client packet reached the server — the packet
    /// clock's `onSlot` (`CombatPacketTimer`, 2.3.100-B). Fires
    /// before the switch is vetted, because the packet arrived either way.
    fn on_hotbar_packet(&mut self, _host: &mut dyn HostOps, _player: i32) {}

    /// `CLIENT_TICK_END` — the packet clock's `onTickEnd`
    /// (`CombatPacketTimer`, 2.3.100-B): the end-of-tick packet is
    /// the only reliable per-tick beat a client sends.
    fn on_client_tick_end(&mut self, _host: &mut dyn HostOps, _player: i32) {}

    /// The `ATTACK` client packet arrived — the packet clock's `onAttack`
    /// (`CombatPacketTimer`, 2.3.100-B). Fires before the attack
    /// resolves so the ring is stamped when the hit is processed.
    fn on_attack_packet(&mut self, _host: &mut dyn HostOps, _player: i32) {}

    /// `PlayerItemHeldEvent` at MONITOR with `ignoreCancelled` — the applied
    /// switch, `from` → `to` (`CombatSwapTelemetry.onSlotChange`,
    /// `telemetry/CombatSwapTelemetry`, 2.3.99-B). Fires only
    /// when the switch was not vetoed, after the packet hook above.
    fn on_slot_change(&mut self, _host: &mut dyn HostOps, _player: i32, _from: i32, _to: i32) {}

    /// `EntityDamageByEntityEvent` at MONITOR with `ignoreCancelled` where
    /// both sides are players (`CombatSwapTelemetry.onPvpHit`,
    /// `telemetry/CombatSwapTelemetry`, 2.3.99-B).
    fn on_pvp_hit(&mut self, _host: &mut dyn HostOps, _attacker: i32, _victim: i32) {}

    /// `PlayerShieldDisableEvent` at MONITOR with `ignoreCancelled`
    /// (`CombatSwapTelemetry.onShieldDisable`,
    /// `telemetry/CombatSwapTelemetry`, 2.3.99-B): a player's
    /// weapon disabled `victim`'s shield. Fired after the disable applied.
    fn on_shield_disarm(&mut self, _host: &mut dyn HostOps, _attacker: i32, _victim: i32) {}

    // ---- U3 event seams (`docs/event-hooks.md`). -------------------------

    /// Downcast hook for the plugin wrapper. Only `PluginGame` overrides it,
    /// which is how a `Server`-holding call site reaches the guest host
    /// (`plugins::dispatch_loot_to_guests`); every other mode returns `None`.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    /// `LootGenerateEvent` — fired with the generated drop list before it is
    /// spawned (`LootModifierListener.onEntityDeath`/`onBlockDropItem`
    /// synthetic bridges; `event.getLoot()`/`setLoot`). Takes no `Server` so
    /// the world-side block-drop path can fire it from inside a `LevelCtx`
    /// borrow. `info.drops` is mutable in place.
    fn on_loot(&mut self, _info: LootInfo<'_>) {}

    /// `LeavesDecayEvent` — a decaying leaf is about to drop and be removed
    /// (`LeavesBlock.randomTick`, Paper patch `LeavesBlock`).
    /// Takes no `Server` for the same reason as [`Self::on_loot`]: the world
    /// path runs inside a `LevelCtx` borrow. The hook adds stacks to
    /// `info.extra_drops`, which are spawned at the block centre after the
    /// vanilla drops (`AppleRateListener.onLeavesDecay`'s
    /// `dropItemNaturally`, `AppleRateListener`).
    fn on_leaves_decay(&mut self, _info: LeavesDecayInfo<'_>) {}

    /// `ItemSpawnEvent` — fired from `spawn_item_entity` before the item
    /// entity is created; `stack` is mutable (`event.getEntity()
    /// .getItemStack()`, `CobwebsNerf`/`WindChargesNerf` split it and drop
    /// the overflow themselves).
    fn on_item_spawn(
        &mut self,
        _host: &mut dyn HostOps,
        _level: crate::level::LevelId,
        _pos: Vec3,
        _stack: &mut mc_protocol::item::ItemStack,
    ) {
    }

    /// `EntityDeathEvent` (non-player) — fired from the mob death path
    /// before the dropped experience is awarded. Return `false` to suppress
    /// the XP (`event.setDroppedExp(0)`).
    fn on_entity_death(&mut self, _host: &mut dyn HostOps, _eid: i32, _kind: &str) -> bool {
        true
    }
    /// `PlayerItemDamageEvent` — fired from `damage_item` before
    /// the durability point is consumed (`ItemStack.hurtAndBreak`,
    /// `ItemStack`). `amount` is the durability being
    /// consumed (1 per vanilla hit); return `false` to cancel the
    /// write (`UnbreakableScen`).
    fn on_item_damage(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _item_name: &str,
        _amount: i32,
    ) -> bool {
        true
    }
    /// `EntityDamageEvent` on a non-player entity — fired
    /// from `hurt_mob` before the armor pipeline
    /// (`LivingEntity.hurtServer`, `LivingEntity`)
    /// and from `hurt_item_entity` (the eid-less item form).
    /// `damager` is the attacking player's eid (resolved
    /// from the source's causing entity — a projectile's
    /// *owner*), `direct` the direct entity's eid
    /// (`source.getDirectEntity()`, the projectile that
    /// landed the hit), `amount` the damage about to enter
    /// the pipeline, mutable. Return `false` to cancel.
    fn on_entity_damage(
        &mut self,
        _host: &mut dyn HostOps,
        _eid: i32,
        _entity_type: &str,
        _damage_type: &str,
        _damager: Option<i32>,
        _direct: Option<i32>,
        _amount: &mut f32,
    ) -> bool {
        true
    }
    /// `EntityDeathEvent` on a non-player entity — fired
    /// at the moment the entity's death completes (the
    /// dragon's 200-tick death animation ends, or any
    /// store mob's `die`), before the entity is removed.
    /// `killer` is the credited player eid (`getKiller`
    /// — `lastHurtByPlayer`), which may be `None` for
    /// environment kills. `drops` is the pre-drop list
    /// (mutable — `CircusScen` appends the spawn egg).
    /// The DragonRush win path rides this hook.
    fn on_mob_death(
        &mut self,
        _host: &mut dyn HostOps,
        _eid: i32,
        _entity_type: &str,
        _killer: Option<i32>,
        _drops: &mut Vec<mc_protocol::item::ItemStack>,
    ) {
    }
    /// `BlockDropItemEvent` — fired from `break_block` after the
    /// block is destroyed and before the drop half runs
    /// (`Block.playerDestroy`, `Block`). `drops` is
    /// the vanilla drop list (`event.getDrops()`, mutable in
    /// place) and `pos`/`state` name the broken block;
    /// return `false` to leave the ground empty
    /// (`event.setDropItems(false)` — scenario drop rewrites).
    fn on_block_drop_item(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _pos: mc_data::math::BlockPos,
        _state: BlockState,
        _drops: &mut Vec<mc_protocol::item::ItemStack>,
    ) -> bool {
        true
    }

    /// `CreatureSpawnEvent` — fired from `summon_mob_raw`
    /// (`gameplay::mobs`) for every creature birth: natural
    /// spawns, spawn-egg summons, and scenario trap spawns.
    /// `reason` names the Bukkit `SpawnReason` (`natural`,
    /// `trap`); return `false` cancels the spawn entirely.
    fn on_creature_spawn(
        &mut self,
        _host: &mut dyn HostOps,
        _level: crate::level::LevelId,
        _mob: &str,
        _pos: mc_data::math::Vec3,
        _reason: &str,
    ) -> bool {
        true
    }

    // ---- U4 T1 batch 3 hooks (scenario ports) ---------------------------

    /// `PlayerAdvancementDoneEvent` — fired for a real advancement grant
    /// after rewards and before the chat announcement. `advancement` is the full registry key
    /// (e.g. `minecraft:story/mine_diamond`); recipe unlocks are filtered out
    /// by the caller, matching `event.getAdvancement().getKey()
    /// .getKey().startsWith("recipes/")`. `AdvancedTacticsScen`.
    fn on_advancement(&mut self, _host: &mut dyn HostOps, _player: i32, _advancement: &str) {}

    /// The name an advancement announcement shows for `player`, replacing the
    /// profile name vanilla puts in `chat.type.advancement.*`
    /// (`AdvancementType.createAnnouncement`, `AdvancementType`,
    /// broadcast from `PlayerAdvancements.award`,
    /// `PlayerAdvancements`). `None` keeps the profile name.
    ///
    /// UHC uses it for Teams Reveal: until the reveal the nick is the `<obf>`
    /// scramble (`AdvancementListener.formatAdvancementMessage`,
    /// `AdvancementListener`, 2.3.98-B), so the logro cannot betray
    /// who got it.
    fn advancement_name(&self, _host: &dyn HostOps, _player: i32) -> Option<mc_protocol::text::Text> {
        None
    }

    /// The name a chat line shows for `player`, replacing the profile name in
    /// the chat-type argument (`ServerGamePacketListenerImpl.chat`) and in the
    /// LPC `{name}` token. `None` keeps the profile name.
    ///
    /// UHC uses it for Teams Reveal: the chat identity is the `<obf>` scramble
    /// with no team colour or crown while the nicks are hidden
    /// (`ChatListener.playerIdentity`, `ChatListener`, 2.3.98-B).
    fn chat_name(&self, _host: &dyn HostOps, _player: i32) -> Option<mc_protocol::text::Text> {
        None
    }

    /// `PlayerInteractEntityEvent` on an `AbstractVillager` — the trade
    /// screen is about to open. Return `false` to cancel
    /// (`BarebonesScen`).
    fn on_villager_interact(&mut self, _host: &mut dyn HostOps, _player: i32, _villager: i32) -> bool {
        true
    }

    /// `PlayerTradeEvent` — a merchant offer was taken. Not cancellable.
    fn on_trade(&mut self, _host: &mut dyn HostOps, _player: i32) {}

    /// `VillagerAcquireTradeEvent` — `villager` is about to acquire one
    /// generated offer (`AbstractVillager.tryAcquireTrade`, Paper patch
    /// `AbstractVillager`
    /// #5: the event is built per offer inside
    /// `addOffersFromItemListings[WithoutDuplicates]` and
    /// `event.isCancelled()` skips the `merchantOffers.add`). The hook runs
    /// before the offer joins the trader's list, for the new-villager list,
    /// the level-up list and the profession-change list alike.
    fn on_villager_acquire_trade(
        &mut self,
        _host: &mut dyn HostOps,
        _villager: i32,
        _info: AcquireTradeInfo<'_>,
    ) {
    }

    /// `InventoryClickEvent` — a container click with the pre-click stacks.
    /// Return `false` to cancel (`BarebonesScen`, `ColdWeaponsScen`).
    fn on_inventory_click(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _current: Option<&mc_protocol::item::ItemStack>,
        _cursor: Option<&mc_protocol::item::ItemStack>,
    ) -> bool {
        true
    }


    /// `InventoryClickEvent` with the click's full context — the raw slot,
    /// which inventory it landed in, the `ClickType` and its button. Defaults
    /// to [`Self::on_inventory_click`], so a mode that only gates on the
    /// stacks keeps the simpler hook; the guest path overrides this one.
    ///
    /// `input` is the wire `ContainerInput` (0 pickup, 1 quick-move,
    /// 2 swap, 3 clone, 4 throw, 5 quick-craft, 6 pickup-all) and `button`
    /// the click button (-999 for a drop). `player_inventory` is true when
    /// the slot is in the player's own 46 rather than the container's grid.
    ///
    /// `current` and `cursor` are the pre-click stacks handed back MUTABLE
    /// (`event.setCurrentItem` / `event.setCursor`): the call site writes a
    /// rewrite into the live slot and cursor before the click engine reads
    /// them (R85).
    fn on_inventory_click_ctx(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        slot: i32,
        player_inventory: bool,
        input: i32,
        button: i8,
        current: &mut Option<mc_protocol::item::ItemStack>,
        cursor: &mut Option<mc_protocol::item::ItemStack>,
    ) -> bool {
        let _ = (slot, player_inventory, input, button);
        self.on_inventory_click(host, player, current.as_ref(), cursor.as_ref())
    }

    /// `InventoryClickEvent` with the click's stacks handed back MUTABLE —
    /// `event.setCurrentItem` / `event.setCursor`. Runs before the click
    /// engine reads the slots, so a rewrite lands in the click the client
    /// made (`MaceEnchantNerf.onInventoryClick`,
    /// `MaceEnchantNerf`, 2.3.96-B). Masked on
    /// [`EventKind::InventoryClick`].
    fn on_inventory_click_stacks(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _current: &mut Option<mc_protocol::item::ItemStack>,
        _cursor: &mut Option<mc_protocol::item::ItemStack>,
    ) {
    }

    /// `InventoryDragEvent`: pre-commit quick-craft distribution.
    /// False rejects the entire transaction and resynchronizes the active menu.
    fn on_inventory_drag(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _menu_kind: &beichen_menu::MenuKind,
        _old_cursor: Option<&mc_protocol::item::ItemStack>,
        _new_items: &[(i32, mc_protocol::item::ItemStack)],
    ) -> bool {
        true
    }

    /// `PrepareItemCraftEvent` — the crafting result was recomputed;
    /// `result` is mutable (`None` clears the preview) and `matrix` is the
    /// grid (`getMatrix()`, up to 9 ingredients). Not cancellable.
    fn on_prepare_item_craft(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _matrix: &[mc_protocol::item::ItemStack],
        _result: &mut Option<mc_protocol::item::ItemStack>,
    ) {
    }

    /// `PlayerToggleSneakEvent` — the sneak state edge (`sneaking` is the
    /// new state). `BidenBlastScen` charges on the way in and fires on
    /// the way out.
    fn on_sneak(&mut self, _host: &mut dyn HostOps, _player: i32, _sneaking: bool) {}

    /// `PlayerInteractEntityEvent` — `handleInteract` before the
    /// type-specific `Entity.interact` runs. `false` cancels the
    /// interact entirely (`DisableEndCrystalsScen` denies the crystal
    /// and removes it). `entity_id` may name a player.
    fn on_entity_interact(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _entity_id: i32,
        _hand: u8,
    ) -> bool {
        true
    }

    /// `PlayerStartSpectatingEntityEvent` — Paper's spectator camera change
    /// (`ServerPlayer`, fired from `ServerPlayer.setCamera` when the
    /// camera becomes another entity). `false` rolls the camera back and skips
    /// the teleport/`SetCamera` packets (`event.setCancelled(true)`).
    fn on_spectate_start(&mut self, _host: &mut dyn HostOps, _player: i32, _target: i32) -> bool {
        true
    }

    /// `AbstractContainerMenu.removed` — the open menu is closing.
    /// The mode-specific write-back for mode-owned menus whose `locals`
    /// back a persistent store (the UHC shared team inventory).
    /// `team`/`rows`/`slots` are the `MenuKind::TeamInventory`'s
    /// identity and top-grid contents; other menus pass `None`.
    /// Default no-op.
    fn on_menu_close(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _menu: &beichen_menu::Menu,
    ) {
    }

    // ---- UHC catch-up wave 2 seams ---------------------------------------

    /// `PlayerFishEvent` — `state` is the Bukkit `State` name (`fishing` for
    /// the cast, `caught_fish` for a landed catch), `caught` the caught stack
    /// (`event.getCaught()`, mutable) and `None` otherwise. Return `false` to
    /// cancel: a cancelled cast spawns no hook, a cancelled catch spawns no
    /// item (`FishingHook`).
    fn on_fish(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _state: &str,
        _caught: &mut Option<mc_protocol::item::ItemStack>,
    ) -> bool {
        true
    }

    /// `WeatherChangeEvent` (`thunder == false`) / `ThunderChangeEvent`
    /// (`thunder == true`) — the level's flag is about to flip to `to`.
    /// Return `false` to keep the previous state.
    fn on_weather_change(&mut self, _host: &mut dyn HostOps, _world: &str, _thunder: bool, _to: bool) -> bool {
        true
    }

    /// `WorldLoadEvent` — `Server::add_level` finished creating `world`.
    fn on_world_load(&mut self, _host: &mut dyn HostOps, _world: &str) {}

    /// `PlayerChangedWorldEvent` at MONITOR with `ignoreCancelled`
    /// (`LogEvents.onDimensionChange`, `LogEvents`): the player
    /// already stands in `to`; `from` is the level they left. Masked on
    /// [`EventKind::DimensionChange`].
    fn on_dimension_change(
        &mut self,
        _host: &mut dyn HostOps,
        _player: i32,
        _from: crate::level::LevelId,
        _to: crate::level::LevelId,
    ) {
    }

    /// `PortalCreateEvent` — a fire completed a portal frame. No `&mut Server`
    /// (the write runs inside a `LevelCtx` borrow, the same shape `on_loot`
    /// uses). Return `false` to leave the frame unlit.
    fn portal_create_allowed(&mut self, _pos: BlockPos, _reason: &str) -> bool {
        true
    }

    /// `portal_create_allowed` with the level the fire is in
    /// (R-NEW-longcat-AuditWorldDispatch). The default forwards to
    /// [`Self::portal_create_allowed`], so a mode that does not defer keeps
    /// its verdict. A mode with a guest listener overrides this to queue the
    /// creation: the fire path runs inside a `LevelCtx` borrow and cannot hand
    /// a guest the `Server`, so the lighting is decided on the next `on_tick`.
    fn portal_create_allowed_in(&mut self, _level: crate::level::LevelId, pos: BlockPos, reason: &str) -> bool {
        self.portal_create_allowed(pos, reason)
    }

    /// Synchronous piston push/retract veto for protection plugins (`beichenmc:block-physics`).
    #[allow(clippy::too_many_arguments)]
    fn block_piston_allowed(
        &mut self,
        _world_key: &str,
        _piston: BlockPos,
        _direction: u8,
        _extending: bool,
        _moved_from: &[BlockPos],
        _moved_to: &[BlockPos],
        _destroyed: &[BlockPos],
    ) -> bool {
        true
    }

    /// Synchronous fluid-flow veto (`water` / `lava`) for protection plugins (`beichenmc:block-physics`).
    fn block_from_to_allowed(&mut self, _world_key: &str, _from: BlockPos, _to: BlockPos, _fluid: &str) -> bool {
        true
    }

    /// Synchronous fire spread / burnout / lava-ignition veto for protection plugins (`beichenmc:block-physics`).
    fn block_spread_allowed(&mut self, _world_key: &str, _source: BlockPos, _target: BlockPos, _block: &str) -> bool {
        true
    }

    /// `InventoryPickupItemEvent` — a hopper is about to pull `stack` off the
    /// ground at `pos`. Return `false` to leave it there.
    fn hopper_pickup_allowed(&mut self, _pos: BlockPos, _stack: &mc_protocol::item::ItemStack) -> bool {
        true
    }

    // ---- Folded plugin escape & profiler hooks (Stage 2 cycle breakers) ----

    /// `LootGenerateEvent` post-pass with host access (replaces `plugins::dispatch_loot_to_guests`).
    /// Runs *after* `on_loot` on the compiled mode; no-op unless a guest bridge overrides it.
    fn on_loot_with_host(&mut self, _host: &mut dyn HostOps, _info: &mut LootInfo<'_>) {}

    /// `InventoryPickupItemEvent` post-pass with host access (replaces `plugins::dispatch_hopper_pickup_to_guests`).
    /// Runs *after* `hopper_pickup_allowed`; defaults to `true` unless a guest bridge vetoes it.
    fn on_hopper_pickup_with_host(
        &mut self,
        _host: &mut dyn HostOps,
        _pos: BlockPos,
        _stack: &mc_protocol::item::ItemStack,
    ) -> bool {
        true
    }

    /// Dynamic guest command tab-completion with host/player access (replaces `plugins::suggest_to_guests`).
    /// Returns `None` when no guest owns the command root or has no override suggestions.
    fn suggest_command(
        &mut self,
        _host: &mut dyn HostOps,
        _player: Option<i32>,
        _command: &str,
    ) -> Option<Vec<String>> {
        None
    }

    /// `AbstractContainerMenu.removed` with GUI ownership metadata (replaces `plugins::on_menu_close`).
    fn on_menu_close_owned(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        menu: &beichen_menu::Menu,
        _owner: Option<crate::gui::OpenGui>,
    ) {
        self.on_menu_close(host, player, menu);
    }

    /// Reset per-tick longest guest hostcall counter (`profile::begin_tick`).
    fn reset_longest_host_call(&mut self) {}

    /// Longest guest hostcall recorded in the current tick `(nanos, import_name)`.
    fn longest_host_call(&self) -> Option<(u64, &'static str)> {
        None
    }

    /// Sum of measured host-import windows (nanoseconds, count) for this tick.
    fn tick_host_agg(&self) -> (u64, u64) {
        (0, 0)
    }

    /// Loaded plugin `(name, file_path)` metadata for `/profiler` reports.
    fn profiler_plugin_files(&self) -> Vec<(String, std::path::PathBuf)> {
        Vec::new()
    }

    /// Toggle per-plugin profiling instrumentation.
    fn set_plugin_profiling(&mut self, _on: bool) {}

    /// Drain accumulated per-plugin profiler statistics.
    fn take_plugin_stats(&mut self) -> Vec<PluginProfileStats> {
        Vec::new()
    }

    /// Clone accumulated per-plugin profiler statistics without draining.
    fn peek_plugin_stats(&self) -> Vec<PluginProfileStats> {
        Vec::new()
    }

    // ---- Stage 3 Step 3.4 `beichenmc:tick-batch@0.1.0` hooks ----

    /// Whether at least one enabled guest plugin exports `on-tick-batch`.
    fn supports_tick_batch(&self) -> bool {
        false
    }

    /// Whether any enabled guest plugin handles `PlayerMove` ONLY via unbatched `on-event`.
    fn has_unbatched_move_handler(&self) -> bool {
        true
    }

    /// Whether any enabled guest plugin handles `ClientTickEnd` ONLY via unbatched `on-event`.
    fn has_unbatched_client_tick_end_handler(&self) -> bool {
        true
    }

    /// Flush one tick's buffered `(player_eid, from, to)` moves and `tick_ends` player eids
    /// in one host→guest crossing per batched guest. Returns one `allow` bool per move
    /// (`false` = cancelled).
    fn on_tick_batch(
        &mut self,
        _host: &mut dyn HostOps,
        moves: &[(i32, Vec3, Vec3)],
        _tick_ends: &[i32],
    ) -> Vec<bool> {
        vec![true; moves.len()]
    }

    /// Execute a runtime WASM plugin administration command (`/plugin list|load|reload|unload`).
    fn plugin_admin(
        &mut self,
        _host: &mut dyn HostOps,
        _op: PluginAdminOp,
    ) -> Result<String, String> {
        Err("WASM plugins are not enabled on this server.".into())
    }

    /// `(plugin_name, version)` pairs for loaded WASM plugins that declare `version = "..."` in their manifest.
    fn loaded_plugin_versions(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// `LootGenerateEvent` view for [`GameMode::on_loot`] — the fields the UHC
/// loot modifiers read (`getLootTable().getKey()`, `getLoot()`, the killer's
/// main hand and the lightning death flag).
pub struct LootInfo<'a> {
    /// `event.getLootTable().getKey().toString()`.
    pub table: &'a str,
    /// `event.getLootContext().getKiller()` (player eid).
    pub killer: Option<i32>,
    /// The killer's main-hand stack at generation time.
    pub tool: Option<&'a mc_protocol::item::ItemStack>,
    /// `EntityDamageEvent.DamageCause.LIGHTNING` on the victim.
    pub killed_by_lightning: bool,
    /// `event.getEntity().isBaby()` — the dying entity's baby flag
    /// (`AgeableMob.isBaby`, `AgeableMob`),
    /// read by `ExtraDropsModifier.addGoatDrops`
    /// (`game/loot/modifiers/ExtraDropsModifier`, 2.3.96-B) so a
    /// baby goat never drops a horn.
    pub victim_is_baby: bool,
    /// `event.getLoot()` — mutated in place.
    pub drops: &'a mut Vec<mc_protocol::item::ItemStack>,
}

/// `LeavesDecayEvent` view for [`GameMode::on_leaves_decay`] — the decaying
/// leaf and the stacks the hook adds on top of the vanilla drop list.
pub struct LeavesDecayInfo<'a> {
    /// The decaying leaf's cell (`event.getBlock()`).
    pub pos: BlockPos,
    /// The leaf state vanilla read (`LeavesBlock.randomTick`'s `state`).
    pub state: mc_data::block::BlockState,
    /// Extra stacks to spawn at the block centre after the vanilla drops
    /// (`AppleRateListener.onLeavesDecay`'s `dropItemNaturally`).
    pub extra_drops: &'a mut Vec<mc_protocol::item::ItemStack>,
    /// The level the leaf decayed in (the guest drops spawn there, R-NEW-AuditWorldDispatch).
    pub level: crate::level::LevelId,
}

/// `VillagerAcquireTradeEvent` view for
/// [`GameMode::on_villager_acquire_trade`] — the offer about to be acquired
/// and the trader's profession/level at that moment.
///
/// Paper builds the event per offer inside
/// `AbstractVillager.tryAcquireTrade` (`AbstractVillager` #5) with
/// `event.getEntity()` the villager and `event.getRecipe()` the offer
/// `VillagerTrade.getOffer` just generated. `event.setRecipe(...)` replaces
/// it; `event.setCancelled(true)` drops it (`!event.isCancelled()` guards the
/// `merchantOffers.add`).
pub struct AcquireTradeInfo<'a> {
    /// `event.getEntity().getProfession()` — the registry name
    /// (`minecraft:librarian`).
    pub profession: &'a str,
    /// `event.getEntity().getVillagerLevel()`.
    pub villager_level: i32,
    /// `event.getRecipe()` — the offer as generated; mutable in place
    /// (`event.setRecipe`, and `setCancelled(true)` is writing `None`).
    pub offer: &'a mut Option<mc_protocol::item::MerchantOffer>,
}

/// One enchanting-table preview button (`PrepareItemEnchantEvent`):
/// the raw feeding-bookshelf count and the button's clue enchantment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnchantPreviewOffer {
    /// Raw (unclamped) count of bookshelves feeding the table.
    pub shelves: i32,
    /// Clue enchantment registry name (`minecraft:sharpness`), or empty
    /// when the button has no clue.
    pub hint: String,
}

/// One entry of `EnchantItemEvent.getEnchantsToAdd()` — the enchantment
/// `getEnchantmentList` selected for the pressed button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnchantOffer {
    /// Synced enchantment registry id (`mc_data::synced` order).
    pub id: i32,
    /// Registry name (`minecraft:sharpness`).
    pub name: String,
    /// Level (`1` = I).
    pub level: i32,
}

/// `EntityPotionEffectEvent.Action` — the write an
/// [`GameMode::on_potion_effect`] hook is gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PotionEffectAction {
    /// `Action.ADDED` — the effect was not active.
    Added,
    /// `Action.CHANGED` — an active effect is being overwritten.
    Changed,
    /// `Action.REMOVED` — one effect is dropped.
    Removed,
    /// `Action.CLEARED` — every effect is dropped at once.
    Cleared,
    /// `Action.EXPIRATION` — the duration ran out.
    Expired,
}

/// Default: vanilla permissive behavior (Meetups installs its own).
pub struct NoopHooks;
impl GameHooks for NoopHooks {
    /// Vanilla overrides nothing — `listen_mask` is `EMPTY`.
    fn listens(&self) -> EventMask {
        EventMask::EMPTY
    }
}

/// `Server::game`: the installed game mode.
///
/// A hook site that needs `&mut Game` and `&mut Server` at once moves the game
/// out with [`take`](Self::take) and assigns it back when the hook returns. A
/// site that panics first unwinds with the game still inside its taken handle;
/// that handle parks the game in the slot's shared restore cell instead of
/// dropping it, and the recovery boundary ([`crate::tick::run_loop`]) adopts it
/// again, so `save_after_fault` still reaches `game.on_shutdown`.
///
/// The restore cell is shared (`Arc<Mutex<…>>`) instead of borrowing the slot,
/// because every hook site keeps using `&mut Server` while the game is out: a
/// guard borrowing the slot would block that, and a raw pointer to it would be
/// invalidated by those reborrows.
pub struct GameSlot {
    game: Option<Box<dyn GameHooks>>,
    /// Where a panicking taken handle parks its game. `None` on a shadow slot
    /// (`plugins::window`): its game is a capture proxy, not a real mode.
    home: Option<Arc<Mutex<Option<Box<dyn GameHooks>>>>>,
}

impl GameSlot {
    /// A slot owning `game`, with its own restore cell.
    pub fn new(game: Option<Box<dyn GameHooks>>) -> Self {
        Self { game, home: Some(Arc::new(Mutex::new(None))) }
    }

    /// A detached slot: a value that never restores anywhere (the plugin
    /// window's capture proxy).
    pub fn shadow(game: Option<Box<dyn GameHooks>>) -> Self {
        Self { game, home: None }
    }

    /// Moves the game out. Assigning the handle back (`server.game = handle`)
    /// restores it; a panic that drops the handle first parks it for
    /// [`adopt_parked`](Self::adopt_parked).
    pub fn take(&mut self) -> Self {
        Self { game: self.game.take(), home: self.home.clone() }
    }

    /// Installs a mode, keeping the slot's restore cell.
    pub fn set(&mut self, game: Box<dyn GameHooks>) {
        self.game = Some(game);
    }

    /// The game, moved out for a caller that consumes it (the stop hooks).
    pub fn into_inner(mut self) -> Option<Box<dyn GameHooks>> {
        self.game.take()
    }

    /// Takes back the game a panicking handle parked in [`Drop`].
    ///
    /// The installed mode wins: when the slot already holds a game at a recovery
    /// boundary (a checked-out hook installed a replacement and then unwound,
    /// `plugins::install`/`Server::set_game`), the parked game is obsolete. It is
    /// cleared (dropped) here instead of lingering in the restore cell, where a
    /// later adoption after the replacement is consumed would resurrect it.
    pub fn adopt_parked(&mut self) {
        let Some(home) = &self.home else { return };
        let parked = {
            let mut cell = home.lock().unwrap_or_else(|poison| poison.into_inner());
            cell.take()
        };
        if self.game.is_some() {
            drop(parked);
            return;
        }
        self.game = parked;
    }
}

impl std::ops::Deref for GameSlot {
    type Target = Option<Box<dyn GameHooks>>;
    fn deref(&self) -> &Self::Target {
        &self.game
    }
}

impl std::ops::DerefMut for GameSlot {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.game
    }
}

impl Drop for GameSlot {
    fn drop(&mut self) {
        // A normal drop (a slot replaced by `set`, the server shutting down) drops its game
        // as before. Only an unwinding drop parks it: that is a hook site that panicked with
        // the game taken out.
        if !std::thread::panicking() {
            return;
        }
        let Some(game) = self.game.take() else { return };
        let Some(home) = &self.home else { return };
        let mut cell = home.lock().unwrap_or_else(|poison| poison.into_inner());
        // Keep the first parked game: a shadow handle or a second one must not overwrite it.
        if cell.is_none() {
            *cell = Some(game);
        }
    }
}
