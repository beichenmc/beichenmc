//! Host capability boundary ([`CommandHost`]) between `beichen-commands` and
//! `beichen-server::Server`.
//!
//! Extends [`beichen_state::hooks::HostOps`] with command-specific gameplay
//! and server-lifecycle verbs so every command parser, executor, and registrar
//! compiles with zero dependency on `beichen-server`, `wasmtime`,
//! `beichen-plugin-host`, `mysql_async`, `minreq`, or `mc-ai`.

use std::sync::Arc;
use std::time::Duration;

use beichen_net::ConnId;
use beichen_net::access::AccessControl;
use beichen_player::RespawnConfig;
use beichen_player::entity::store::NonPlayerEntity;
use beichen_state::domains::{EffectQueue, PlayerSet, RuntimeServices, ServerCore, WorldSet};
use beichen_state::misc_state::SoundSource;
use beichen_state::hooks::HostOps;
use beichen_state::level::LevelId;
use beichen_state::waypoints::{WaypointIcon, WaypointManager};
use beichen_world::access::LootStream;
use beichen_world::chunkgen::LocatorHandle;
use beichen_world::game_event::GameEvent;
use beichen_world::update::EntityId;
use mc_advancements::PlayerAdvancements;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_loot::{EntityInfo, LootCondition};
use mc_nbt::Compound;
use mc_protocol::Identifier;
use mc_protocol::item::{DataComponentPatch, ItemStack};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_random::RandomSource;
use mc_rules::damage::DamageSource;
use mc_rules::effects::MobEffectInstance;
use mc_rules::enchant::EntityQuery;
use mc_rules::spear::AttackAnimation;
use mc_worldgen::feature::config::ConfiguredFeature;
use mc_worldgen::structure::StructureStart;
use mc_worldgen::structure::template::{StructurePlaceSettings, StructureTemplate};
use rustc_hash::FxHashMap;

use crate::Dispatcher;
use crate::item_predicate::ItemPredicate;

/// `Raid.MAX_RAID_OMEN_LEVEL` (`Raid`).
pub const MAX_RAID_OMEN_LEVEL: i32 = 5;

/// `AdvancementCommands.Action` (`AdvancementCommands`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdvancementAction {
    Grant,
    Revoke,
}

impl AdvancementAction {
    /// `commands.advancement.<action>`: the prefix of the command's replies (`Action.getKey`).
    pub fn key(self) -> &'static str {
        match self {
            AdvancementAction::Grant => "commands.advancement.grant",
            AdvancementAction::Revoke => "commands.advancement.revoke",
        }
    }
}

/// Failure modes of NBT-backed entity summoning (`SummonCommand`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummonError {
    DuplicateUuid,
    Failed,
}

/// A chunk that did not become resident within its command wait budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkLoadFailed {
    pub pos: ChunkPos,
    pub budget: Duration,
}

impl std::fmt::Display for ChunkLoadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "chunk [{}, {}] did not load within {:?}",
            self.pos.x, self.pos.z, self.budget
        )
    }
}

/// Figures `/raid check` prints (`RaidCommand.check`).
#[derive(Clone, Copy, Debug)]
pub struct RaidReport {
    pub groups_spawned: i32,
    pub omen_level: i32,
    pub raiders_alive: i32,
    pub health_alive: f32,
    pub total_health: f32,
}

/// Nearest structure match returned to `/locate structure`.
#[derive(Clone, Debug)]
pub struct StructureLocateResult {
    pub pos: BlockPos,
    pub structure: String,
}

/// First-joined live eid under a case-insensitive player name
/// (`PlayerList.getPlayerByName`, `PlayerList`).
pub fn name_index_eid(index: &FxHashMap<String, Vec<i32>>, name: &str) -> Option<i32> {
    index
        .get(&name.to_ascii_lowercase())
        .and_then(|eids| eids.iter().copied().min())
}

/// Host capability surface implemented by `beichen_server::Server`.
pub trait CommandHost: HostOps {
    /// Convert any `impl CommandHost + ?Sized` reference to `&dyn CommandHost`.
    fn as_command_host(&self) -> &dyn CommandHost;
    /// Convert any `impl CommandHost + ?Sized` mutable reference to `&mut dyn CommandHost`.
    fn as_command_host_mut(&mut self) -> &mut dyn CommandHost;

    fn services(&self) -> &RuntimeServices;
    fn services_mut(&mut self) -> &mut RuntimeServices;
    fn split_all_mut(
        &mut self,
    ) -> (
        &mut ServerCore,
        &mut WorldSet,
        &mut PlayerSet,
        &mut EffectQueue,
        &mut RuntimeServices,
    );

    #[inline]
    fn commands(&self) -> &Dispatcher {
        self.services()
            .commands
            .get::<Dispatcher>()
            .expect("Dispatcher installed")
    }

    #[inline]
    fn commands_mut(&mut self) -> &mut Dispatcher {
        self.services_mut()
            .commands
            .get_mut::<Dispatcher>()
            .expect("Dispatcher installed")
    }

    // ------------------------------------------------------------------
    // Default-implemented domain helpers (beyond `HostOps`)
    // ------------------------------------------------------------------

    fn waypoints(&self, id: LevelId) -> &WaypointManager {
        &self.level(id).waypoints
    }

    fn waypoints_mut(&mut self, id: LevelId) -> &mut WaypointManager {
        &mut self.level_mut(id).waypoints
    }

    fn access(&self) -> Arc<AccessControl> {
        self.services().net.access()
    }

    fn broadcast_chat(&self, text: &str) {
        self.broadcast_system_chat(Text::literal(text));
    }

    fn spawn_block(&self) -> BlockPos {
        let mut spawn = self.overworld().world.level_dat.spawn;
        if spawn.y <= mc_world::MIN_Y + 1 {
            let cfg = &self.core().config;
            spawn = BlockPos::new(cfg.spawn.x as i32, cfg.spawn.y as i32, cfg.spawn.z as i32);
        }
        spawn
    }

    fn pregen_fast_mode(&self) -> bool {
        let pregen = &self.core().knobs.beichen.pregen;
        let authed_conns = self
            .services()
            .shared_net
            .conns
            .lock()
            .values()
            .filter(|conn| conn.uuid.lock().is_some())
            .count();
        beichen_state::pregen::fast_mode_allowed(
            pregen.fast_when_empty,
            pregen.fast_max_players,
            self.players().players.len(),
            self.services().pending_spawns.len(),
            self.services().pending_spawn_conns.len(),
            authed_conns,
        )
    }

    fn take_loot_stream<'k>(&mut self, level: LevelId, sequence: Option<&'k str>) -> LootStream<'k> {
        let (core, worlds, _, _) = self.state_split_mut();
        let world_seed = worlds.levels[0].worldgen.seed;
        let level_slot = &mut worlds.levels[level.0 as usize].world_ticks.random;
        beichen_world::random_sequences::take_loot_stream(
            &mut core.random_sequences,
            world_seed,
            sequence,
            || std::mem::replace(level_slot, mc_random::LegacyRandomSource::new(0)),
        )
    }

    fn put_loot_stream(&mut self, level: LevelId, stream: LootStream<'_>) {
        let (core, worlds, _, _) = self.state_split_mut();
        let level_slot = &mut worlds.levels[level.0 as usize].world_ticks.random;
        beichen_world::random_sequences::put_loot_stream(
            &mut core.random_sequences,
            stream,
            |rng| *level_slot = rng,
        );
    }

    fn reload_functions(&mut self, dispatcher: &Dispatcher) {
        crate::functions::reload_functions(self.as_command_host_mut(), dispatcher);
    }

    /// Resync online clients after `/reload` or `/datapack enable|disable`
    /// rebuilds recipes, recipe-book displays, and advancements.
    fn after_datapack_reload(&mut self) {}

    // ------------------------------------------------------------------
    // Plugin/game dispatch, clocks, chat, sound
    // ------------------------------------------------------------------

    fn game_command(&mut self, player: Option<i32>, label: &str, args: &[String]) -> (bool, String);
    fn team_message(&self, sender: i32, message: &str) -> Result<usize, String>;
    fn clock_update(&self, name: &str) -> Vec<wp::ClockUpdate>;
    fn clock_updates_full(&self) -> Vec<wp::ClockUpdate>;
    fn broadcast_set_time(&self, clocks: Vec<wp::ClockUpdate>);
    fn broadcast_game_event(&self, event: u8, param: f32);
    fn broadcast_sound(
        &self,
        level: LevelId,
        name: &str,
        pos: Vec3,
        source: SoundSource,
        volume: f32,
        pitch: f32,
    );

    // ------------------------------------------------------------------
    // Player lifecycle, combat, effects, stats, experience
    // ------------------------------------------------------------------

    fn remove_player(&mut self, conn: ConnId, eid: i32);
    fn teleport_player_with(
        &mut self,
        id: i32,
        to: LevelId,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
        relatives: i32,
    );
    fn set_respawn_position(&mut self, eid: i32, cfg: RespawnConfig, show_message: bool);
    fn set_world_spawn(&mut self, pos: BlockPos, yaw: f32, pitch: f32);
    fn set_camera(&mut self, eid: i32, new_camera: Option<i32>);
    fn player_save_root(&self, eid: i32) -> Option<Compound>;
    fn give_item_stack(
        &mut self,
        player_id: i32,
        item_name: &str,
        count: i32,
        patch: DataComponentPatch,
    ) -> anyhow::Result<ItemStack>;
    fn give_experience_points(&mut self, eid: i32, amount: i32);
    fn give_experience_levels(&mut self, eid: i32, amount: i32);
    fn heal_player(&mut self, eid: i32, amount: f32);
    fn kill_player(&mut self, eid: i32);
    fn hurt_player(
        &mut self,
        eid: i32,
        source: DamageSource<'_>,
        amount: f32,
        extra_knockback: Option<Vec3>,
    );
    fn hurt_player_with_attacker(
        &mut self,
        eid: i32,
        source: DamageSource<'_>,
        amount: f32,
        extra_knockback: Option<Vec3>,
        attacker: Option<i32>,
    ) -> bool;
    fn food_eat_event(&mut self, eid: i32, nutrition: i32, saturation: f32) -> Option<i32>;
    fn mk_simple_source(&self, name: &str) -> DamageSource<'static>;
    fn mk_simple_source_leaked(&self, name: &str) -> Option<DamageSource<'static>>;
    fn refresh_attributes(&mut self, eid: i32);
    fn remove_mob_effect(&mut self, eid: i32, effect_id: u16) -> bool;
    fn apply_effect_to(&mut self, eid: i32, inst: MobEffectInstance) -> bool;
    fn apply_effect_mob(&mut self, eid: i32, inst: MobEffectInstance) -> bool;
    fn swing_animate(
        &mut self,
        player_id: i32,
        hand: u8,
        anim: AttackAnimation,
        and_self: bool,
    ) -> bool;
    fn broadcast_swing(&mut self, eid: i32, hand: u8, anim: AttackAnimation, and_self: bool);
    fn post_effect_add(&mut self, eid: i32, id: Identifier) -> bool;
    fn post_effect_remove(&mut self, eid: i32, id: &Identifier) -> bool;
    fn post_effect_clear(&mut self, eid: i32) -> bool;

    // ------------------------------------------------------------------
    // Advancements, recipes, entity loot predicates & info
    // ------------------------------------------------------------------

    fn advancement_name(&self, idx: usize) -> Text;
    fn advancement_command_targets(&self, idx: usize, parents: bool, children: bool) -> Vec<usize>;
    fn advancement_perform_action(
        &mut self,
        eid: i32,
        action: AdvancementAction,
        ids: &[usize],
        show: bool,
    ) -> usize;
    fn advancement_perform_criterion_action(
        &mut self,
        eid: i32,
        action: AdvancementAction,
        idx: usize,
        criterion: &str,
    ) -> bool;
    fn advancement_state_of(&self, eid: i32) -> Option<&PlayerAdvancements>;
    fn unlock_recipes(&mut self, eid: i32, recipe_ids: &[String], notify: bool) -> usize;
    fn forget_recipes(&mut self, eid: i32, recipe_ids: &[String]) -> usize;
    fn player_entity_info(&self, eid: i32) -> Option<EntityInfo<'static>>;
    fn any_entity_info(&self, eid: i32) -> Option<EntityInfo<'static>>;
    fn test_selector_predicate_player(
        &self,
        eid: i32,
        condition: &LootCondition,
    ) -> bool;
    fn test_command_predicate(
        &self,
        condition: &LootCondition,
        origin: [f64; 3],
        entity: Option<i32>,
    ) -> bool;
    fn entity_query(&self, eid: i32) -> Option<EntityQuery<'static>>;

    // ------------------------------------------------------------------
    // Entities, mobs, passengers, merchants, waypoints, raids
    // ------------------------------------------------------------------

    fn entity_eye_height_non_player(&self, e: &NonPlayerEntity) -> f64;
    fn mob_teleport_target(
        &self,
        current: (f32, f32),
        at: Vec3,
        rot: Option<(f32, f32)>,
    ) -> Option<(Vec3, Option<(f32, f32)>)>;
    fn summon_from_nbt(
        &mut self,
        level: LevelId,
        name: &str,
        pos: Vec3,
        nbt: &Compound,
    ) -> Result<i32, SummonError>;
    fn debug_summon(
        &mut self,
        level: LevelId,
        what: &str,
        pos: Vec3,
        motion: Option<Vec3>,
        owner: Option<i32>,
    ) -> Option<i32>;
    fn spawn_dropped_item(&mut self, level: LevelId, pos: Vec3, stack: ItemStack) -> i32;
    fn drop_entity_contents(&mut self, eid: i32) -> bool;
    fn hurt_mob(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        amount: f32,
        attacker: Option<i32>,
    ) -> bool;
    fn hurt_vehicle(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        amount: f32,
        attacker: Option<i32>,
    ) -> bool;
    fn hurt_armor_stand(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        causing: Option<i32>,
    ) -> bool;
    fn hurt_crystal(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        amount: f32,
        player: Option<i32>,
    ) -> bool;
    fn hurt_dragon(
        &mut self,
        eid: i32,
        part: Option<u8>,
        source: &DamageSource<'_>,
        amount: f32,
        player: Option<i32>,
    ) -> bool;
    fn kill_dragon(&mut self, eid: i32);
    fn on_crystal_destroyed(&mut self, crystal_eid: i32, player: Option<i32>);
    fn broadcast_mob_equipment(&mut self, eid: i32);
    fn merchant_stop_trading(&mut self, trader: i32);
    fn merchant_reprice_for_trading_player(&mut self, entity_id: i32);
    fn passengers_mount(&mut self, passenger: i32, vehicle: i32) -> bool;
    fn passengers_mount_forced(&mut self, passenger: i32, vehicle: i32) -> bool {
        self.passengers_mount(passenger, vehicle)
    }
    fn passengers_dismount(&mut self, passenger: i32);
    fn passengers_detach(&mut self, passenger: i32);
    fn passengers_vehicle_of(&self, passenger: i32) -> Option<i32>;
    fn send_teleport_transition_to_players(
        &self,
        eid: i32,
        transition_pos: Vec3,
        transition_rot: (f32, f32),
        relatives: i32,
    );
    fn waypoints_refresh_level(&mut self, level: LevelId);
    fn waypoints_break_connections(&mut self, level: LevelId);
    fn waypoints_set_icon(&mut self, eid: i32, icon: WaypointIcon);
    fn raid_get_at(&mut self, level: LevelId, pos: BlockPos) -> Option<i32>;
    fn raid_create_or_extend(&mut self, player_eid: i32, raid_position: BlockPos) -> Option<i32>;
    fn raid_stop(&mut self, level: LevelId, id: i32);
    fn raid_report(&mut self, level: LevelId, id: i32) -> Option<RaidReport>;
    fn raid_omen_level(&mut self, level: LevelId, id: i32) -> Option<i32>;
    fn raid_set_omen_level(&mut self, level: LevelId, id: i32, omen: i32);
    fn raid_spawn_leader(&mut self, level: LevelId, pos: Vec3) -> Option<i32>;
    fn raid_raider_eids(&mut self, level: LevelId, id: i32) -> Vec<i32>;

    // ------------------------------------------------------------------
    // Items, containers, inventories, block entities
    // ------------------------------------------------------------------

    fn clear_or_count_matching_items(
        &mut self,
        pid: i32,
        predicate: &ItemPredicate,
        counting_only: bool,
        amount_to_remove: i32,
    ) -> i32;
    fn refresh_open_menu(&mut self, player_id: i32);
    fn broadcast_open_menu(&mut self, player_id: i32);
    fn broadcast_inventory(&mut self, player_id: i32);
    fn broadcast_current_menu(&mut self, player_id: i32);
    fn recompute_craft_grid(&mut self, pid: i32);
    fn loot_bundle_set_contents_fn(&self) -> fn(&ItemStack, &[ItemStack]) -> ItemStack;
    fn is_furnace_block(&self, block_name: &str) -> bool;
    fn set_furnace_slot(&mut self, level: LevelId, pos: BlockPos, slot: usize, stack: &ItemStack);
    fn set_bookshelf_slot(&mut self, level: LevelId, pos: BlockPos, slot: usize, stack: &ItemStack);
    fn set_jukebox_item(&mut self, level: LevelId, pos: BlockPos, stack: ItemStack);
    fn shelf_set_changed(&mut self, level: LevelId, pos: BlockPos, event: Option<GameEvent>);
    fn unpack_chest_loot_table(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        player_id: Option<i32>,
    ) -> bool;
    fn unpack_vehicle_loot_table(&mut self, eid: i32);
    fn unpack_pot_loot_table(&mut self, level: LevelId, pos: BlockPos);
    fn block_entity_changed(&mut self, level: LevelId, pos: BlockPos);
    fn command_block_set_auto(&mut self, level: LevelId, pos: BlockPos, auto: bool);

    // ------------------------------------------------------------------
    // World, blocks, chunks, features, border, admin, anticheat
    // ------------------------------------------------------------------

    fn destroy_block(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        drop: bool,
        breaker: Option<EntityId>,
    ) -> bool;
    fn update_from_neighbour_shapes(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        state: BlockState,
    ) -> BlockState;
    fn load_chunk_for_command(&mut self, level: LevelId, pos: ChunkPos)
        -> Result<(), ChunkLoadFailed>;
    fn load_chunks_for_command(
        &mut self,
        level: LevelId,
        chunks: &[ChunkPos],
    ) -> Result<(), ChunkLoadFailed>;
    fn world_border_sync_collision(&mut self, level: LevelId);
    fn find_nearest_structures(
        &self,
        level: LevelId,
        from: BlockPos,
        wanted: Vec<String>,
        max_search_radius: i32,
        create_reference: bool,
    ) -> Option<StructureLocateResult>;
    fn generate_structure_start(
        &self,
        locator: &LocatorHandle,
        seed: i64,
        id: &str,
        pos: BlockPos,
    ) -> Option<StructureStart>;
    fn place_structure_start(
        &mut self,
        level: LevelId,
        locator: &LocatorHandle,
        start: &StructureStart,
    );
    fn place_jigsaw(
        &mut self,
        level: LevelId,
        locator: &LocatorHandle,
        pool: &str,
        target: &str,
        max_depth: i32,
        pos: BlockPos,
    ) -> bool;
    fn place_template(
        &mut self,
        level: LevelId,
        template: &StructureTemplate,
        pos: BlockPos,
        settings: &mut StructurePlaceSettings,
        random: &mut RandomSource,
        flags: i32,
    ) -> bool;
    fn place_configured_feature(&mut self, level: LevelId, id: &str, pos: BlockPos) -> bool;
    fn place_inline_feature(
        &mut self,
        level: LevelId,
        feature: &ConfiguredFeature,
        pos: BlockPos,
    ) -> bool;
    fn save_everything(&mut self, flush: bool);
    fn anticheat_format_status(&self) -> String;
    fn anticheat_sync_world_xray_encoders(&mut self);
    fn plugin_admin(&mut self, op: beichen_state::hooks::PluginAdminOp) -> Result<String, String>;
}
