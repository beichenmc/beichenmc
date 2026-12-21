//! Concrete upward-callback table ([`WorldUpcalls`]) and `ServerState`
//! extension methods ([`WorldOps`]) for `beichen-gameplay-world`.
//!
//! Every function in `beichen-gameplay-world` takes `&ServerState` /
//! `&mut ServerState` or `&LevelCtx<'_>` / `&mut LevelCtx<'_>` directly
//! (zero `<H: WorldHost>` / `WorldLevelCtx` generics), emitting concrete
//! machine code inside `libbeichen_gameplay_world.rlib`.

use std::sync::OnceLock;

use beichen_combat::CombatOps as _;
use beichen_player::Player;
use beichen_player::entity::living::MobData;
use beichen_player::entity::store::EntityStore;
use beichen_state::ServerState;
use beichen_state::entity_util::InteractionResult;
use beichen_state::level::{Level, LevelId};
use beichen_world::access::PlayerProbe;
use beichen_world::beehive::Beehive;
use beichen_world::sculk_shrieker::ShriekerResponse;
use beichen_world::update::EntityId;
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_nbt::Tag;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_random::LegacyRandomSource;
use mc_rules::damage::DamageSource;
use mc_rules::effects::{InstantOutcome, MobEffectInstance};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::level_ctx::LevelCtx;

/// Typed mob-block event callback dispatched via [`WorldOps::mob_block_event`].
pub enum MobBlockEvent {
    PiglinAnger { player_id: i32, opened_container: bool },
    VillagerRingBell { level: LevelId, pos: BlockPos },
    VillagerKickOutOfBed { level: LevelId, pos: BlockPos },
    WitherCheckSpawn { level: LevelId, pos: BlockPos },
    WitherCanSpawn { level: LevelId, pos: BlockPos },
    CopperGolemChestBlocked { level: LevelId, pos: BlockPos },
    AllayJukeboxEvent { level: LevelId, pos: BlockPos, playing: bool },
    WardenSweepVibrations { level: LevelId },
    WardenShriekerResponse { level: LevelId, response: ShriekerResponse },
    HappyGhastPassengerAdded { vehicle: i32 },
    HappyGhastPassengerRemoved { vehicle: i32 },
    EndFightTryRespawn { level: LevelId },
}

/// Typed dispenser/mob-interaction callback dispatched via [`WorldOps::mob_dispenser_op`].
pub enum MobDispenserOp<'a> {
    BeehiveReleaseForBottle { level: LevelId, pos: BlockPos },
    BeehiveShear { level: LevelId, pos: BlockPos, tool: &'a ItemStack },
    ShearMobInCell { level: LevelId, cell: BlockPos, tool: &'a ItemStack },
    BrushArmadillo { eid: i32 },
    SulfurCubeEquipItem { eid: i32, stack: &'a ItemStack },
    SulfurCubeCanExplode { eid: i32 },
    SulfurCubePrimeTime { eid: i32, imminent: bool },
    HorseEquipDispensedChest { eid: i32 },
}

/// Upward callbacks from `beichen-gameplay-world` into `beichen-mobs`,
/// `beichen-commands`, and `beichen-server`, registered once at `Server::new`.
pub struct WorldUpcalls {
    // LevelCtx upward mob hooks (2 total)
    pub warden_try_warn: fn(
        &mut FxHashMap<i32, Player>,
        &EntityStore,
        LevelId,
        Option<&[PlayerProbe]>,
        BlockPos,
        EntityId,
    ) -> Option<i32>,
    pub creaking_heart_pre_remove: fn(&mut LevelCtx<'_>, BlockPos),

    // Server / lifecycle / teleport / clock / query verbs
    pub flush_removal_causes: fn(&mut ServerState),
    pub clock_updates_full: fn(&ServerState) -> Vec<wp::ClockUpdate>,
    pub teleport_player_with: fn(&mut ServerState, i32, LevelId, Vec3, f32, f32, i32),
    pub teleport_player_keeping_seat: fn(&mut ServerState, i32, LevelId, Vec3, f32, f32, i32),
    pub send_connection_teleport: fn(&mut ServerState, i32, Vec3, f32, f32),
    pub refresh_player_info: fn(&mut ServerState, Uuid),
    pub refresh_skin_masked_for_viewer: fn(&mut ServerState, Uuid),
    pub give_item_stack:
        fn(&mut ServerState, i32, &str, i32, DataComponentPatch) -> anyhow::Result<ItemStack>,
    pub find_nearby_player_positions:
        fn(&mut ServerState, LevelId, (f64, f64), (f64, f64)) -> Vec<(i32, f64, f64)>,

    // Command verbs
    pub run_command_at:
        fn(&mut ServerState, &str, Option<i32>, (f64, f64, f64), (f32, f32), LevelId, &str, u8) -> String,
    pub run_command_for_player: fn(&mut ServerState, i32, &str, &str, u8) -> Vec<Text>,
    pub record_command_feedback: fn(&Text),
    pub tag_to_component: fn(&str, &Tag) -> Result<DataComponent, String>,

    // Anticheat verbs
    pub ac_check_block_break: fn(&mut ServerState, i32, BlockPos, bool, f32, u64) -> bool,
    pub ac_check_block_place: fn(&mut ServerState, i32, BlockPos, BlockPos, u8) -> bool,
    pub ac_on_block_broken: fn(&mut ServerState, i32, BlockPos, BlockState),
    pub ac_on_entity_removed: fn(&mut ServerState, i32),
    pub ac_on_player_explosion_velocity: fn(&mut ServerState, i32, Vec3),
    pub ac_on_player_firework_boost: fn(&mut ServerState, i32),

    // Mob & orchestrator verbs
    pub mob_goals_fn: fn() -> fn(&mut MobData, bool),
    pub register_mob_goals: fn(&mut ServerState, &mut MobData),
    pub create_mob_for_spawn: fn(&mut ServerState, LevelId, &str, Vec3, &str) -> Option<MobData>,
    pub add_mob_at: fn(&mut ServerState, LevelId, MobData, Vec3, f32, f32) -> i32,
    pub finalize_mob_spawn_at: fn(&mut ServerState, LevelId, i32, BlockPos, &str),
    pub play_mob_ambient_sound: fn(&mut ServerState, i32),
    pub summon_mob_raw: fn(&mut ServerState, LevelId, &str, Vec3) -> Option<i32>,
    pub set_mob_age_synced: fn(&mut ServerState, i32, i32),
    pub spawn_crystal: fn(&mut ServerState, LevelId, Vec3, bool, Option<BlockPos>) -> i32,
    pub crystal_set_show_bottom: fn(&mut ServerState, i32, bool),
    pub apply_instant_mob: fn(&mut ServerState, i32, InstantOutcome, Option<i32>),
    pub apply_effect_to: fn(&mut ServerState, i32, MobEffectInstance) -> bool,
    pub push_mob_shared_flags_meta: fn(&mut ServerState, i32),
    pub hurt_mob_equipment: fn(&mut ServerState, i32, usize, i32),
    pub breeze_deflect_entity_hit: fn(&mut ServerState, i32, i32) -> bool,
    pub axolotl_rehydrate: fn(&mut ServerState, i32),
    pub controlling_mob_player: fn(&ServerState, i32) -> Option<i32>,
    pub load_mob_from_bucket: fn(&mut ServerState, i32, &ItemStack),
    pub food_on_a_stick_use: fn(&mut ServerState, i32, u8) -> Option<InteractionResult>,
    pub lightning_mob_convert: fn(&mut ServerState, i32, Option<Uuid>) -> bool,
    pub mob_block_event: fn(&mut ServerState, MobBlockEvent) -> bool,
    pub mob_dispenser_op: fn(&mut ServerState, MobDispenserOp<'_>) -> bool,
    pub beehive_use: fn(&mut ServerState, i32, u8, BlockPos, &ItemStack) -> bool,
    pub beehive_on_player_destroy:
        fn(&mut ServerState, i32, LevelId, BlockPos, BlockState, &ItemStack, bool, Option<Beehive>),
    pub creaking_heart_on_damaged_removal:
        fn(&mut ServerState, LevelId, BlockPos, BlockState, &DamageSource<'_>, Option<i32>),
    pub merchant_still_valid: fn(&ServerState, i32, i32) -> bool,
    pub merchant_apply_menu_events: fn(&mut ServerState, i32),
    pub spawner_category_is_friendly: fn(u16) -> bool,
    pub spawner_effective_sky_brightness: fn(&ServerState, LevelId, BlockPos) -> i32,
    pub spawner_check_spawn_rules:
        fn(&mut ServerState, LevelId, u16, BlockPos, &mut LegacyRandomSource) -> bool,
    pub spawner_check_instance_and_obstruction:
        fn(&mut ServerState, LevelId, u16, BlockPos, Vec3, bool) -> bool,
}

static UPCALLS: OnceLock<&'static WorldUpcalls> = OnceLock::new();

/// Register `WorldUpcalls` once at server startup (`Server::new`).
pub fn register_upcalls(upcalls: &'static WorldUpcalls) {
    let _ = UPCALLS.set(upcalls);
}

#[inline]
pub(crate) fn upcalls() -> &'static WorldUpcalls {
    UPCALLS
        .get()
        .expect("beichen_gameplay_world::register_upcalls must run in Server::new")
}

/// Concrete-only extension methods on [`ServerState`] for `beichen-gameplay-world`
/// and `beichen-mobs` (`impl WorldOps for ServerState`, zero generics).
pub trait WorldOps {
    fn level_ctx(&mut self, id: LevelId) -> LevelCtx<'_>;
    fn destroy_block(&mut self, level: LevelId, pos: BlockPos, drop: bool, breaker: Option<i32>) -> bool;
    fn explosion_remove_block(&mut self, level: LevelId, pos: BlockPos) -> bool;
    fn players_near_entity(&self, eid: i32, inflate: f64) -> Vec<i32>;

    fn flush_removal_causes(&mut self);
    fn clock_updates_full(&self) -> Vec<wp::ClockUpdate>;
    #[allow(clippy::too_many_arguments)]
    fn teleport_player_with(&mut self, id: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32, relatives: i32);
    #[allow(clippy::too_many_arguments)]
    fn teleport_player_keeping_seat(&mut self, id: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32, relatives: i32);
    fn send_connection_teleport(&mut self, id: i32, pos: Vec3, y_rot: f32, x_rot: f32);
    fn refresh_player_info(&mut self, uuid: Uuid);
    fn refresh_skin_masked_for_viewer(&mut self, viewer_uuid: Uuid);
    fn give_item_stack(&mut self, player_id: i32, item_name: &str, count: i32, patch: DataComponentPatch) -> anyhow::Result<ItemStack>;
    fn find_nearby_player_positions(&mut self, level: LevelId, lo: (f64, f64), hi: (f64, f64)) -> Vec<(i32, f64, f64)>;

    #[allow(clippy::too_many_arguments)]
    fn run_command_at(&mut self, source_name: &str, entity: Option<i32>, position: (f64, f64, f64), rotation: (f32, f32), level: LevelId, line: &str, op_level: u8) -> String;
    fn run_command_for_player(&mut self, player: i32, source_name: &str, line: &str, op_level: u8) -> Vec<Text>;
    fn record_command_feedback(&self, line: &Text);
    fn tag_to_component(&self, name: &str, tag: &Tag) -> Result<DataComponent, String>;

    #[allow(clippy::too_many_arguments)]
    fn ac_check_block_break(&mut self, eid: i32, pos: BlockPos, instant_break: bool, expected_ticks: f32, elapsed_ticks: u64) -> bool;
    fn ac_check_block_place(&mut self, eid: i32, clicked_pos: BlockPos, placed_pos: BlockPos, face: u8) -> bool;
    fn ac_on_block_broken(&mut self, eid: i32, pos: BlockPos, broken_state: BlockState);
    fn ac_on_entity_removed(&mut self, eid: i32);
    fn ac_on_player_explosion_velocity(&mut self, eid: i32, vel: Vec3);
    fn ac_on_player_firework_boost(&mut self, eid: i32);

    fn mob_goals_fn(&self) -> fn(&mut MobData, bool);
    fn register_mob_goals(&mut self, mob: &mut MobData);
    fn create_mob_for_spawn(&mut self, level: LevelId, name: &str, pos: Vec3, reason: &str) -> Option<MobData>;
    fn add_mob_at(&mut self, level: LevelId, mob: MobData, feet: Vec3, y_rot: f32, x_rot: f32) -> i32;
    fn finalize_mob_spawn_at(&mut self, level: LevelId, eid: i32, pos: BlockPos, reason: &str);
    fn play_mob_ambient_sound(&mut self, eid: i32);
    fn summon_mob_raw(&mut self, level: LevelId, name: &str, feet: Vec3) -> Option<i32>;
    fn set_mob_age_synced(&mut self, eid: i32, age: i32);
    fn spawn_crystal(&mut self, level: LevelId, pos: Vec3, invulnerable: bool, beam_target: Option<BlockPos>) -> i32;
    fn crystal_set_show_bottom(&mut self, eid: i32, show: bool);
    fn apply_instant_mob(&mut self, eid: i32, outcome: InstantOutcome, attacker: Option<i32>);
    fn apply_effect_to(&mut self, eid: i32, inst: MobEffectInstance) -> bool;
    fn push_mob_shared_flags_meta(&mut self, eid: i32);
    fn hurt_mob_equipment(&mut self, eid: i32, slot: usize, n: i32);
    fn breeze_deflect_entity_hit(&mut self, projectile: i32, victim: i32) -> bool;
    fn axolotl_rehydrate(&mut self, eid: i32);
    fn controlling_mob_player(&self, eid: i32) -> Option<i32>;
    fn load_mob_from_bucket(&mut self, eid: i32, stack: &ItemStack);
    fn food_on_a_stick_use(&mut self, player_id: i32, hand: u8) -> Option<InteractionResult>;
    fn lightning_mob_convert(&mut self, eid: i32, bolt_uuid: Option<Uuid>) -> bool;
    fn mob_block_event(&mut self, event: MobBlockEvent) -> bool;
    fn mob_dispenser_op(&mut self, op: MobDispenserOp<'_>) -> bool;
    fn beehive_use(&mut self, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> bool;
    #[allow(clippy::too_many_arguments)]
    fn beehive_on_player_destroy(&mut self, player_id: i32, level: LevelId, pos: BlockPos, state: BlockState, tool: &ItemStack, silk_touch: bool, stored: Option<Beehive>);
    fn creaking_heart_on_damaged_removal(&mut self, level: LevelId, pos: BlockPos, state: BlockState, source: &DamageSource<'_>, attacker: Option<i32>);
    fn merchant_still_valid(&self, player_id: i32, entity_id: i32) -> bool;
    fn merchant_apply_menu_events(&mut self, player_id: i32);
    fn spawner_category_is_friendly(&self, type_id: u16) -> bool;
    fn spawner_effective_sky_brightness(&self, level: LevelId, pos: BlockPos) -> i32;
    fn spawner_check_spawn_rules(&mut self, level: LevelId, type_id: u16, pos: BlockPos, random: &mut LegacyRandomSource) -> bool;
    fn spawner_check_instance_and_obstruction(&mut self, level: LevelId, type_id: u16, block_pos: BlockPos, spawn_pos: Vec3, check_instance: bool) -> bool;
}

impl WorldOps for ServerState {
    #[inline]
    fn level_ctx(&mut self, id: LevelId) -> LevelCtx<'_> {
        crate::level_ctx::level_ctx(self, id)
    }

    #[inline]
    fn destroy_block(&mut self, level: LevelId, pos: BlockPos, drop: bool, breaker: Option<i32>) -> bool {
        self.destroy_block_in_level(level, pos, drop, breaker)
    }

    #[inline]
    fn explosion_remove_block(&mut self, level: LevelId, pos: BlockPos) -> bool {
        self.level_ctx(level).explosion_remove_block(pos)
    }

    fn players_near_entity(&self, eid: i32, inflate: f64) -> Vec<i32> {
        let Some(e) = self.entity_of(eid) else {
            return Vec::new();
        };
        let (w, h) = e.kind.dims();
        let (w, h) = (f64::from(w), f64::from(h));
        let box_ = Aabb::new(
            e.pos.x - w / 2.0,
            e.pos.y - h / 2.0,
            e.pos.z - w / 2.0,
            e.pos.x + w / 2.0,
            e.pos.y + h / 2.0,
            e.pos.z + w / 2.0,
        );
        let area = Aabb::new(
            box_.min_x - inflate,
            box_.min_y - inflate,
            box_.min_z - inflate,
            box_.max_x + inflate,
            box_.max_y + inflate,
            box_.max_z + inflate,
        );
        self.players
            .players
            .iter()
            .filter(|(_, p)| {
                p.level == e.level && area.intersects(&beichen_combat::health::player_hitbox(p.pos))
            })
            .map(|(pid, _)| *pid)
            .collect()
    }

    #[inline]
    fn flush_removal_causes(&mut self) {
        (upcalls().flush_removal_causes)(self);
    }
    #[inline]
    fn clock_updates_full(&self) -> Vec<wp::ClockUpdate> {
        (upcalls().clock_updates_full)(self)
    }
    #[inline]
    fn teleport_player_with(&mut self, id: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32, relatives: i32) {
        (upcalls().teleport_player_with)(self, id, to, pos, y_rot, x_rot, relatives);
    }
    #[inline]
    fn teleport_player_keeping_seat(&mut self, id: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32, relatives: i32) {
        (upcalls().teleport_player_keeping_seat)(self, id, to, pos, y_rot, x_rot, relatives);
    }
    #[inline]
    fn send_connection_teleport(&mut self, id: i32, pos: Vec3, y_rot: f32, x_rot: f32) {
        (upcalls().send_connection_teleport)(self, id, pos, y_rot, x_rot);
    }
    #[inline]
    fn refresh_player_info(&mut self, uuid: Uuid) {
        (upcalls().refresh_player_info)(self, uuid);
    }
    #[inline]
    fn refresh_skin_masked_for_viewer(&mut self, viewer_uuid: Uuid) {
        (upcalls().refresh_skin_masked_for_viewer)(self, viewer_uuid);
    }
    #[inline]
    fn give_item_stack(&mut self, player_id: i32, item_name: &str, count: i32, patch: DataComponentPatch) -> anyhow::Result<ItemStack> {
        (upcalls().give_item_stack)(self, player_id, item_name, count, patch)
    }
    #[inline]
    fn find_nearby_player_positions(&mut self, level: LevelId, lo: (f64, f64), hi: (f64, f64)) -> Vec<(i32, f64, f64)> {
        (upcalls().find_nearby_player_positions)(self, level, lo, hi)
    }

    #[inline]
    fn run_command_at(&mut self, source_name: &str, entity: Option<i32>, position: (f64, f64, f64), rotation: (f32, f32), level: LevelId, line: &str, op_level: u8) -> String {
        (upcalls().run_command_at)(self, source_name, entity, position, rotation, level, line, op_level)
    }
    #[inline]
    fn run_command_for_player(&mut self, player: i32, source_name: &str, line: &str, op_level: u8) -> Vec<Text> {
        (upcalls().run_command_for_player)(self, player, source_name, line, op_level)
    }
    #[inline]
    fn record_command_feedback(&self, line: &Text) {
        (upcalls().record_command_feedback)(line);
    }
    #[inline]
    fn tag_to_component(&self, name: &str, tag: &Tag) -> Result<DataComponent, String> {
        (upcalls().tag_to_component)(name, tag)
    }

    #[inline]
    fn ac_check_block_break(&mut self, eid: i32, pos: BlockPos, instant_break: bool, expected_ticks: f32, elapsed_ticks: u64) -> bool {
        (upcalls().ac_check_block_break)(self, eid, pos, instant_break, expected_ticks, elapsed_ticks)
    }
    #[inline]
    fn ac_check_block_place(&mut self, eid: i32, clicked_pos: BlockPos, placed_pos: BlockPos, face: u8) -> bool {
        (upcalls().ac_check_block_place)(self, eid, clicked_pos, placed_pos, face)
    }
    #[inline]
    fn ac_on_block_broken(&mut self, eid: i32, pos: BlockPos, broken_state: BlockState) {
        (upcalls().ac_on_block_broken)(self, eid, pos, broken_state);
    }
    #[inline]
    fn ac_on_entity_removed(&mut self, eid: i32) {
        (upcalls().ac_on_entity_removed)(self, eid);
    }
    #[inline]
    fn ac_on_player_explosion_velocity(&mut self, eid: i32, vel: Vec3) {
        (upcalls().ac_on_player_explosion_velocity)(self, eid, vel);
    }
    #[inline]
    fn ac_on_player_firework_boost(&mut self, eid: i32) {
        (upcalls().ac_on_player_firework_boost)(self, eid);
    }

    #[inline]
    fn mob_goals_fn(&self) -> fn(&mut MobData, bool) {
        (upcalls().mob_goals_fn)()
    }
    #[inline]
    fn register_mob_goals(&mut self, mob: &mut MobData) {
        (upcalls().register_mob_goals)(self, mob);
    }
    #[inline]
    fn create_mob_for_spawn(&mut self, level: LevelId, name: &str, pos: Vec3, reason: &str) -> Option<MobData> {
        (upcalls().create_mob_for_spawn)(self, level, name, pos, reason)
    }
    #[inline]
    fn add_mob_at(&mut self, level: LevelId, mob: MobData, feet: Vec3, y_rot: f32, x_rot: f32) -> i32 {
        (upcalls().add_mob_at)(self, level, mob, feet, y_rot, x_rot)
    }
    #[inline]
    fn finalize_mob_spawn_at(&mut self, level: LevelId, eid: i32, pos: BlockPos, reason: &str) {
        (upcalls().finalize_mob_spawn_at)(self, level, eid, pos, reason);
    }
    #[inline]
    fn play_mob_ambient_sound(&mut self, eid: i32) {
        (upcalls().play_mob_ambient_sound)(self, eid);
    }
    #[inline]
    fn summon_mob_raw(&mut self, level: LevelId, name: &str, feet: Vec3) -> Option<i32> {
        (upcalls().summon_mob_raw)(self, level, name, feet)
    }
    #[inline]
    fn set_mob_age_synced(&mut self, eid: i32, age: i32) {
        (upcalls().set_mob_age_synced)(self, eid, age);
    }
    #[inline]
    fn spawn_crystal(&mut self, level: LevelId, pos: Vec3, invulnerable: bool, beam_target: Option<BlockPos>) -> i32 {
        (upcalls().spawn_crystal)(self, level, pos, invulnerable, beam_target)
    }
    #[inline]
    fn crystal_set_show_bottom(&mut self, eid: i32, show: bool) {
        (upcalls().crystal_set_show_bottom)(self, eid, show);
    }
    #[inline]
    fn apply_instant_mob(&mut self, eid: i32, outcome: InstantOutcome, attacker: Option<i32>) {
        (upcalls().apply_instant_mob)(self, eid, outcome, attacker);
    }
    #[inline]
    fn apply_effect_to(&mut self, eid: i32, inst: MobEffectInstance) -> bool {
        (upcalls().apply_effect_to)(self, eid, inst)
    }
    #[inline]
    fn push_mob_shared_flags_meta(&mut self, eid: i32) {
        (upcalls().push_mob_shared_flags_meta)(self, eid);
    }
    #[inline]
    fn hurt_mob_equipment(&mut self, eid: i32, slot: usize, n: i32) {
        (upcalls().hurt_mob_equipment)(self, eid, slot, n);
    }
    #[inline]
    fn breeze_deflect_entity_hit(&mut self, projectile: i32, victim: i32) -> bool {
        (upcalls().breeze_deflect_entity_hit)(self, projectile, victim)
    }
    #[inline]
    fn axolotl_rehydrate(&mut self, eid: i32) {
        (upcalls().axolotl_rehydrate)(self, eid);
    }
    #[inline]
    fn controlling_mob_player(&self, eid: i32) -> Option<i32> {
        (upcalls().controlling_mob_player)(self, eid)
    }
    #[inline]
    fn load_mob_from_bucket(&mut self, eid: i32, stack: &ItemStack) {
        (upcalls().load_mob_from_bucket)(self, eid, stack);
    }
    #[inline]
    fn food_on_a_stick_use(&mut self, player_id: i32, hand: u8) -> Option<InteractionResult> {
        (upcalls().food_on_a_stick_use)(self, player_id, hand)
    }
    #[inline]
    fn lightning_mob_convert(&mut self, eid: i32, bolt_uuid: Option<Uuid>) -> bool {
        (upcalls().lightning_mob_convert)(self, eid, bolt_uuid)
    }
    #[inline]
    fn mob_block_event(&mut self, event: MobBlockEvent) -> bool {
        (upcalls().mob_block_event)(self, event)
    }
    #[inline]
    fn mob_dispenser_op(&mut self, op: MobDispenserOp<'_>) -> bool {
        (upcalls().mob_dispenser_op)(self, op)
    }
    #[inline]
    fn beehive_use(&mut self, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> bool {
        (upcalls().beehive_use)(self, eid, hand, pos, stack)
    }
    #[inline]
    fn beehive_on_player_destroy(&mut self, player_id: i32, level: LevelId, pos: BlockPos, state: BlockState, tool: &ItemStack, silk_touch: bool, stored: Option<Beehive>) {
        (upcalls().beehive_on_player_destroy)(self, player_id, level, pos, state, tool, silk_touch, stored);
    }
    #[inline]
    fn creaking_heart_on_damaged_removal(&mut self, level: LevelId, pos: BlockPos, state: BlockState, source: &DamageSource<'_>, attacker: Option<i32>) {
        (upcalls().creaking_heart_on_damaged_removal)(self, level, pos, state, source, attacker);
    }
    #[inline]
    fn merchant_still_valid(&self, player_id: i32, entity_id: i32) -> bool {
        (upcalls().merchant_still_valid)(self, player_id, entity_id)
    }
    #[inline]
    fn merchant_apply_menu_events(&mut self, player_id: i32) {
        (upcalls().merchant_apply_menu_events)(self, player_id);
    }
    #[inline]
    fn spawner_category_is_friendly(&self, type_id: u16) -> bool {
        (upcalls().spawner_category_is_friendly)(type_id)
    }
    #[inline]
    fn spawner_effective_sky_brightness(&self, level: LevelId, pos: BlockPos) -> i32 {
        (upcalls().spawner_effective_sky_brightness)(self, level, pos)
    }
    #[inline]
    fn spawner_check_spawn_rules(&mut self, level: LevelId, type_id: u16, pos: BlockPos, random: &mut LegacyRandomSource) -> bool {
        (upcalls().spawner_check_spawn_rules)(self, level, type_id, pos, random)
    }
    #[inline]
    fn spawner_check_instance_and_obstruction(&mut self, level: LevelId, type_id: u16, block_pos: BlockPos, spawn_pos: Vec3, check_instance: bool) -> bool {
        (upcalls().spawner_check_instance_and_obstruction)(self, level, type_id, block_pos, spawn_pos, check_instance)
    }
}

/// Run `f` with `Level::acting` set to `actor` for the player's current level.
#[inline]
pub fn with_acting<R>(
    server: &mut ServerState,
    actor: i32,
    f: impl FnOnce(&mut ServerState) -> R,
) -> R {
    server.with_acting(actor, f)
}

/// Spatial player query helper replacing `gameplay::mobs::find_nearby_player_position`.
pub fn find_nearby_player_position<R>(
    server: &mut ServerState,
    level: LevelId,
    lo: (f64, f64),
    hi: (f64, f64),
    mut visit: impl FnMut(i32, f64, f64, &ServerState) -> Option<R>,
) -> Option<R> {
    let hits = server.find_nearby_player_positions(level, lo, hi);
    for (eid, x, z) in hits {
        if let Some(res) = visit(eid, x, z, server) {
            return Some(res);
        }
    }
    None
}

/// Spatial player query helper replacing `gameplay::mobs::find_nearby_player`.
pub fn find_nearby_player<R>(
    server: &mut ServerState,
    level: LevelId,
    lo: (f64, f64),
    hi: (f64, f64),
    mut visit: impl FnMut(&Player, &Level) -> Option<R>,
) -> Option<R> {
    find_nearby_player_position(server, level, lo, hi, |eid, _, _, server| {
        let p = server.players.players.get(&eid)?;
        if p.level != level {
            return None;
        }
        visit(p, server.level(level))
    })
}
