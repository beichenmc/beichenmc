//! Concrete upward-callback table ([`CombatUpcalls`]) and `ServerState`
//! extension methods ([`CombatOps`]) for `beichen-combat`.
//!
//! Every function in `beichen-combat` takes `&ServerState` / `&mut ServerState`
//! directly (zero `<H: CombatHost>` generics), emitting concrete machine code
//! inside `libbeichen_combat.rlib` with zero vtable overhead on state reads/writes.

use std::sync::OnceLock;

use beichen_player::entity::store::EntData;
use beichen_state::ServerState;
use beichen_state::entity_util::{InventoryDrop, KnockbackHit};
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;
use beichen_world::blocks::step_on::{StepOnEffect, Stepper};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::sculk_catalyst::CatalystHit;
use mc_advancements::TriggerKind;
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_nbt::Compound;
use mc_protocol::Identifier;
use mc_protocol::item::ItemStack;
use mc_protocol::metadata::ParticleOptions;
use mc_protocol::text::Text;
use mc_random::GameRng;
use mc_rules::damage::{DamageSource, DamageType};
use mc_rules::effects::MobEffectInstance;
use mc_rules::enchant::EntityQuery;
use mc_rules::explosion::BlockInteraction;

/// Upward callbacks from `beichen-combat` into `beichen-gameplay-world`,
/// `beichen-mobs`, and `beichen-server`, registered once at `Server::new`.
pub struct CombatUpcalls {
    pub emit_game_event: fn(&mut ServerState, LevelId, GameEvent, Vec3, GameEventCtx),
    pub emit_game_event_at: fn(&mut ServerState, LevelId, GameEvent, BlockPos, GameEventCtx),
    pub destroy_block_in_level: fn(&mut ServerState, LevelId, BlockPos, bool, Option<i32>) -> bool,
    pub sculk_catalyst_post_collect:
        fn(&mut ServerState, LevelId, GameEvent, Vec3, GameEventCtx) -> Vec<CatalystHit>,
    pub sculk_catalyst_apply_hit: fn(&mut ServerState, LevelId, CatalystHit, i32, bool) -> bool,
    pub big_dripleaf_entity_tilt: fn(&mut ServerState, LevelId, BlockPos, f64, bool),
    pub pressure_plate_entity_inside: fn(&mut ServerState, LevelId, BlockPos, Option<i32>),
    pub string_entity_inside: fn(&mut ServerState, LevelId, BlockPos),
    pub is_raining_at: fn(&mut ServerState, LevelId, bool, BlockPos, i32) -> bool,
    pub block_step_on: fn(&mut ServerState, LevelId, BlockPos, BlockState, Stepper) -> StepOnEffect,
    pub client_seed_hash: fn(&ServerState) -> i64,
    pub mob_ai_players_changed: fn(&mut ServerState),
    pub detach_player_from_level: fn(&mut ServerState, i32),
    pub attach_player_to_level: fn(&mut ServerState, i32, LevelId, ChunkPos),
    pub send_level_info: fn(&mut ServerState, i32, LevelId, f32, f32),
    pub disconnect_player: fn(&mut ServerState, i32, Text),
    pub run_function_as_entity:
        fn(&mut ServerState, &Identifier, i32, (f64, f64, f64), (f32, f32), LevelId),

    // World-entity / gameplay-world verbs
    pub broadcast_sound: fn(&ServerState, LevelId, &str, Vec3, SoundSource, f32, f32),
    pub broadcast_actor_sound:
        fn(&ServerState, LevelId, &str, Vec3, SoundSource, f32, f32, Option<i32>),
    pub broadcast_entity_event: fn(&ServerState, i32, u8),
    pub broadcast_sound_except: fn(&ServerState, LevelId, i32, &str, Vec3, SoundSource, f32, f32),
    pub broadcast_entity_sound: fn(&ServerState, i32, &str, SoundSource, f32, f32),
    pub broadcast_damage_event:
        fn(&ServerState, i32, &DamageType, Option<i32>, Option<i32>, Option<Vec3>),
    pub send_particles_at:
        fn(&ServerState, LevelId, Vec3, ParticleOptions, i32, Vec3, f32, bool, Option<i32>) -> usize,
    pub entity_query: fn(&ServerState, i32) -> Option<EntityQuery<'static>>,
    pub tick_stuck_counts: fn(&mut ServerState, i32),
    pub farmland_fall_on_player: fn(&mut ServerState, LevelId, BlockPos, f64, i32),
    pub explode_effect: fn(
        &mut ServerState,
        LevelId,
        Vec3,
        f32,
        Option<f32>,
        Option<&str>,
        bool,
        BlockInteraction,
        Option<&str>,
        Option<i32>,
        Option<i32>,
        &str,
        &str,
        &str,
    ),
    pub explode_at_owned: fn(
        &mut ServerState,
        LevelId,
        Vec3,
        f32,
        &str,
        BlockInteraction,
        Option<i32>,
        Option<i32>,
        bool,
    ),
    pub wind_charged_burst: fn(&mut ServerState, LevelId, Vec3, i32, f32),
    pub check_left_owner: fn(&mut ServerState, i32, Vec3, Vec3),
    pub entity_base_tick: fn(&mut ServerState, i32, &mc_physics::StepResult),
    pub drop_inventory_stack: fn(&mut ServerState, LevelId, InventoryDrop, ItemStack) -> i32,
    pub spawn_at_location_offset:
        fn(&mut ServerState, i32, LevelId, Vec3, f64, ItemStack) -> Option<i32>,
    pub spawn_entity_built_dyn: fn(
        &mut ServerState,
        LevelId,
        Option<i32>,
        Vec3,
        &mut dyn FnMut(&mut GameRng) -> (EntData, Vec3, f32, f32),
    ) -> i32,
    pub spawn_item_entity_overwritten:
        fn(&mut ServerState, LevelId, Vec3, Vec3, ItemStack, i32) -> Option<i32>,
    pub spawn_experience_orb_raw: fn(&mut ServerState, LevelId, Vec3, i32) -> i32,
    pub orb_pickup_scan: fn(&mut ServerState, i32),
    pub hurt_projectile_victim:
        fn(&mut ServerState, i32, &DamageSource<'_>, f32, Option<i32>) -> bool,
    pub can_simulate_movement: fn(&ServerState, i32) -> bool,
    pub notify_projectile_impact: fn(&mut ServerState, i32, Option<i32>, Option<BlockPos>),

    pub hurt_hand: fn(&mut ServerState, i32, u8, i32),
    pub after_use_side_effects: fn(&mut ServerState, i32, usize, &ItemStack),
    pub tick_inventory_items: fn(&mut ServerState, i32),
    pub bundle_use_tick: fn(&mut ServerState, i32, i32, i32),
    pub complete_item_use: fn(&mut ServerState, i32),
    pub remove_player_menus: fn(&mut ServerState, i32),
    pub drop_respawning_players_leashes: fn(&mut ServerState, i32),
    pub maps_tick_player: fn(&mut ServerState, i32),
    pub blocks_tick_destroy: fn(&mut ServerState, i32),
    pub brushable_use_tick: fn(&mut ServerState, i32, i32),
    pub layered_cauldron_inside: fn(&mut ServerState, LevelId, Aabb, bool) -> bool,
    pub spawn_lightning: fn(&mut ServerState, LevelId, Vec3, bool, Option<i32>) -> i32,
    pub interaction_record_attack: fn(&mut ServerState, i32, i32),
    pub passenger_detach: fn(&mut ServerState, i32),

    pub stop_sleeping: fn(&mut ServerState, i32),
    pub bed_can_set_spawn: fn(&ServerState, LevelId, BlockState) -> bool,
    pub entity_is_in_water_nonplayer: fn(&ServerState, i32) -> bool,

    pub frame_hurt: fn(&mut ServerState, LevelId, i32, Option<i32>, bool) -> bool,
    pub painting_hurt: fn(&mut ServerState, LevelId, i32, Option<i32>) -> bool,
    pub push_frame: fn(&mut ServerState, LevelId, i32, Vec3),
    pub push_painting: fn(&mut ServerState, LevelId, i32, Vec3),
    pub hurt_armor_stand: fn(&mut ServerState, i32, &DamageSource<'_>, Option<i32>) -> bool,
    pub hurt_item_entity: fn(&mut ServerState, i32, &DamageSource<'_>, Option<i32>, f32) -> bool,
    pub hurt_orb_entity: fn(&mut ServerState, i32, &DamageSource<'_>, f32) -> bool,
    pub hurt_minecart_tnt:
        fn(&mut ServerState, i32, &DamageSource<'_>, Option<f64>, Option<i32>),
    pub cushion_hurt: fn(&mut ServerState, i32, Option<i32>, bool) -> bool,
    pub cushion_push: fn(&mut ServerState, i32, Vec3),
    pub hurt_boat: fn(&mut ServerState, i32, f32, bool) -> bool,
    pub hurt_minecart: fn(&mut ServerState, i32, f32, bool, Option<i32>) -> bool,

    // Statistics & Advancements
    pub award_item_used: fn(&mut ServerState, i32, &str),
    pub award_item_broken: fn(&mut ServerState, i32, &str),
    pub award_killed_by: fn(&mut ServerState, i32, &str, i32),
    pub adv_listening: fn(&ServerState, i32, TriggerKind) -> bool,
    pub adv_hurt_entity:
        fn(&mut ServerState, i32, TriggerKind, Option<i32>, &DamageSource<'_>, f32, f32, bool),
    pub adv_used_totem: fn(&mut ServerState, i32, &ItemStack),
    pub adv_item_durability_changed: fn(&mut ServerState, i32, &ItemStack, i32),
    pub adv_player_died: fn(&mut ServerState, i32, Option<i32>, &DamageSource<'_>),
    pub adv_dimension_changed: fn(&mut ServerState, i32, &Identifier, &Identifier),
    pub adv_effects_changed: fn(&mut ServerState, i32),
    pub adv_entered_block_cells: fn(&mut ServerState, i32, &[BlockPos]),
    pub adv_slide_down_block: fn(&mut ServerState, i32, BlockState),
    pub adv_using_item: fn(&mut ServerState, i32, &ItemStack),
    pub adv_fishing_rod_hooked:
        fn(&mut ServerState, i32, &ItemStack, i32, Option<i32>, &[ItemStack]),
    pub adv_shot_crossbow: fn(&mut ServerState, i32, &ItemStack),
    pub adv_spear_mobs: fn(&mut ServerState, i32, i32),

    // Mob / raid / shoulder verbs
    pub hurt_mob: fn(&mut ServerState, i32, &DamageSource<'_>, f32, Option<i32>) -> bool,
    pub hurt_mob_dealt: fn(&mut ServerState, i32, &DamageSource<'_>, f32, Option<i32>) -> Option<f32>,
    pub hurt_dragon:
        fn(&mut ServerState, i32, Option<u8>, &DamageSource<'_>, f32, Option<i32>) -> bool,
    pub dragon_part_owner: fn(&ServerState, i32) -> Option<(i32, u8)>,
    pub hurt_crystal: fn(&mut ServerState, i32, &DamageSource<'_>, f32, Option<i32>) -> bool,
    pub knockback_mob: fn(&mut ServerState, i32, &KnockbackHit, f64, &mut GameRng),
    pub set_last_hurt_mob: fn(&mut ServerState, i32, i32),
    pub apply_effect_mob: fn(&mut ServerState, i32, MobEffectInstance) -> bool,
    pub ignite_entity_seconds: fn(&mut ServerState, i32, f32),
    pub mark_mob_velocity_synced: fn(&mut ServerState, i32),
    pub deflect_projectile_aim: fn(&mut ServerState, i32, Option<i32>) -> bool,
    pub spawn_mob_inner:
        fn(&mut ServerState, LevelId, &Compound, &str, Vec3, f32, bool, &str, bool) -> Option<i32>,
    pub spawn_mob_from_spawner:
        fn(&mut ServerState, LevelId, &Compound, &str, Vec3, f32, bool) -> Option<i32>,
    pub slime_set_size: fn(&mut ServerState, i32, i32),
    pub ravager_blocked_by_item: fn(&mut ServerState, i32, i32),
    pub hoglin_blocked_by_item_throw: fn(&mut ServerState, i32, i32),
    pub sweep_allied: fn(&ServerState, i32, i32) -> bool,
    pub mob_equipment_attributes: fn(&mut ServerState, i32),
    pub visit_store_mobs_in_box: fn(&mut ServerState, LevelId, Vec3, Vec3, &mut dyn FnMut(i32)),
    pub visit_store_hit_entities_in_box:
        fn(&mut ServerState, LevelId, Vec3, Vec3, &mut dyn FnMut(i32)),
    pub raids_bad_omen_tick: fn(&mut ServerState, i32),
    pub raids_raid_omen_effect_id: fn() -> u16,
    pub raids_raid_omen_expired: fn(&mut ServerState, i32),
    pub handle_shoulder_entities: fn(&mut ServerState, i32),

    // Anticheat / replay / bedrock hooks
    pub ac_on_player_velocity: fn(&mut ServerState, i32, Vec3),
    pub ac_on_player_teleport: fn(&mut ServerState, i32, Vec3),
    pub ac_on_riptide_launch: fn(&mut ServerState, i32),
    pub ac_viewer_gets_redacted: fn(&ServerState, i32, i32) -> (bool, bool),
    pub bedrock_on_shield_disabled: fn(&mut ServerState, i32, i32),
    pub bedrock_on_player_death: fn(&mut ServerState, i32),
    pub replay_record_damage: fn(&mut ServerState, i32, Option<i32>, f32, bool, bool),
    pub replay_record_death: fn(&mut ServerState, i32),
}

static UPCALLS: OnceLock<&'static CombatUpcalls> = OnceLock::new();

/// Register `CombatUpcalls` once at server startup (`Server::new`).
pub fn register_upcalls(upcalls: &'static CombatUpcalls) {
    let _ = UPCALLS.set(upcalls);
}

#[inline]
fn upcalls() -> &'static CombatUpcalls {
    UPCALLS
        .get()
        .expect("beichen_combat::register_upcalls must run in Server::new")
}

/// Root vehicle of `eid` (`Entity.getRootVehicle`), walking [`ServerState::vehicle_of`].
#[inline]
pub fn root_vehicle(server: &ServerState, eid: i32) -> i32 {
    server.root_vehicle(eid)
}

/// `Projectile.canHitEntity`'s owner-vehicle clause (`Entity`).
#[derive(Clone, Copy)]
pub struct OwnerBlock {
    root: Option<i32>,
}

impl OwnerBlock {
    pub fn new(server: &ServerState, owner: Option<i32>, left_owner: bool) -> Self {
        let root = if left_owner {
            None
        } else {
            owner.map(|o| root_vehicle(server, o))
        };
        Self { root }
    }

    /// True when the owner clause refuses `candidate` (the owner or anything sharing its root vehicle).
    pub fn blocks(&self, server: &ServerState, candidate: i32) -> bool {
        self.root
            .is_some_and(|root| root_vehicle(server, candidate) == root)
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

/// Draw from a live entity's own `Entity.random` stream while also needing `&mut ServerState`.
#[inline]
pub fn with_entity_random<R>(
    server: &mut ServerState,
    eid: i32,
    f: impl FnOnce(&mut ServerState, &mut GameRng) -> R,
) -> R {
    server.with_entity_random(eid, f)
}

/// Spawn an entity whose vanilla constructor draws from `this.random` before `addFreshEntity`.
pub fn spawn_entity_built(
    server: &mut ServerState,
    level: LevelId,
    owner: Option<i32>,
    pos: Vec3,
    build: impl FnOnce(&mut GameRng) -> (EntData, Vec3, f32, f32),
) -> i32 {
    let mut build = Some(build);
    (upcalls().spawn_entity_built_dyn)(server, level, owner, pos, &mut |rng| {
        build
            .take()
            .expect("CombatUpcalls::spawn_entity_built_dyn must invoke build once")(rng)
    })
}

/// Concrete-only extension methods on [`ServerState`] for `beichen-combat` and
/// downstream gameplay crates (`impl CombatOps for ServerState`, zero generics).
pub trait CombatOps {
    fn emit_game_event(&mut self, level: LevelId, event: GameEvent, pos: Vec3, ctx: GameEventCtx);
    fn emit_game_event_at(&mut self, level: LevelId, event: GameEvent, pos: BlockPos, ctx: GameEventCtx);
    fn destroy_block_in_level(&mut self, level: LevelId, pos: BlockPos, drop: bool, breaker: Option<i32>) -> bool;
    fn sculk_catalyst_post_collect(&mut self, level: LevelId, event: GameEvent, pos: Vec3, ctx: GameEventCtx) -> Vec<CatalystHit>;
    fn sculk_catalyst_apply_hit(&mut self, level: LevelId, hit: CatalystHit, reward: i32, drops: bool) -> bool;
    fn big_dripleaf_entity_tilt(&mut self, level: LevelId, pos: BlockPos, feet_y: f64, on_ground: bool);
    fn pressure_plate_entity_inside(&mut self, level: LevelId, pos: BlockPos, source: Option<i32>);
    fn string_entity_inside(&mut self, level: LevelId, pos: BlockPos);
    fn is_raining_at(&mut self, level: LevelId, raining: bool, pos: BlockPos, sea_level: i32) -> bool;
    fn block_step_on(&mut self, level: LevelId, pos: BlockPos, state: BlockState, stepper: Stepper) -> StepOnEffect;
    fn client_seed_hash(&self) -> i64;
    fn mob_ai_players_changed(&mut self);
    fn detach_player_from_level(&mut self, eid: i32);
    fn attach_player_to_level(&mut self, eid: i32, level: LevelId, center: ChunkPos);
    fn send_level_info(&mut self, eid: i32, level: LevelId, yaw: f32, pitch: f32);
    fn disconnect_player(&mut self, eid: i32, reason: Text);
    fn run_function_as_entity(&mut self, id: &Identifier, target: i32, position: (f64, f64, f64), rotation: (f32, f32), level: LevelId);

    #[allow(clippy::too_many_arguments)]
    fn broadcast_sound(&self, level: LevelId, name: &str, pos: Vec3, source: SoundSource, volume: f32, pitch: f32);
    #[allow(clippy::too_many_arguments)]
    fn broadcast_actor_sound(&self, level: LevelId, name: &str, pos: Vec3, source: SoundSource, volume: f32, pitch: f32, actor: Option<i32>);
    fn broadcast_entity_event(&self, eid: i32, event_id: u8);
    #[allow(clippy::too_many_arguments)]
    fn broadcast_sound_except(&self, level: LevelId, except: i32, name: &str, pos: Vec3, source: SoundSource, volume: f32, pitch: f32);
    fn broadcast_entity_sound(&self, eid: i32, name: &str, source: SoundSource, volume: f32, pitch: f32);
    fn broadcast_damage_event(&self, eid: i32, source_type: &DamageType, causing: Option<i32>, direct: Option<i32>, source_position: Option<Vec3>);
    #[allow(clippy::too_many_arguments)]
    fn send_particles_at(&self, level: LevelId, pos: Vec3, particle: ParticleOptions, count: i32, offset: Vec3, speed: f32, override_limiter: bool, actor: Option<i32>) -> usize;
    fn entity_query(&self, eid: i32) -> Option<EntityQuery<'static>>;
    fn tick_stuck_counts(&mut self, eid: i32);
    fn farmland_fall_on_player(&mut self, level: LevelId, pos: BlockPos, fall_distance: f64, player: i32);
    #[allow(clippy::too_many_arguments)]
    fn explode_effect(
        &mut self,
        level: LevelId,
        center: Vec3,
        radius: f32,
        knockback_multiplier: Option<f32>,
        immune_blocks: Option<&str>,
        create_fire: bool,
        interaction: BlockInteraction,
        damage_type: Option<&str>,
        owner: Option<i32>,
        attribute_entity: Option<i32>,
        small_particle: &str,
        large_particle: &str,
        sound: &str,
    );
    #[allow(clippy::too_many_arguments)]
    fn explode_at_owned(&mut self, level: LevelId, center: Vec3, radius: f32, damage_type_name: &str, interaction: BlockInteraction, source: Option<i32>, owner: Option<i32>, fire: bool);
    fn wind_charged_burst(&mut self, level: LevelId, pos: Vec3, cause: i32, radius: f32);
    fn check_left_owner(&mut self, eid: i32, pre_pos: Vec3, pre_vel: Vec3);
    fn entity_base_tick(&mut self, eid: i32, result: &mc_physics::StepResult);
    fn drop_inventory_stack(&mut self, level: LevelId, drop: InventoryDrop, stack: ItemStack) -> i32;
    fn spawn_at_location_offset(&mut self, source: i32, level: LevelId, feet: Vec3, offset_y: f64, stack: ItemStack) -> Option<i32>;
    fn spawn_item_entity_overwritten(&mut self, level: LevelId, pos: Vec3, vel: Vec3, stack: ItemStack, pickup_delay: i32) -> Option<i32>;
    fn spawn_experience_orb_raw(&mut self, level: LevelId, pos: Vec3, value: i32) -> i32;
    fn orb_pickup_scan(&mut self, pid: i32);
    fn hurt_projectile_victim(&mut self, victim: i32, source: &DamageSource<'_>, damage: f32, owner: Option<i32>) -> bool;
    fn can_simulate_movement(&self, eid: i32) -> bool;
    fn notify_projectile_impact(&mut self, eid: i32, entity: Option<i32>, block: Option<BlockPos>);
    fn projectile_land(&mut self, eid: i32, entity: Option<i32>, block: Option<BlockPos>);

    fn hurt_hand(&mut self, eid: i32, hand: u8, n: i32);
    fn after_use_side_effects(&mut self, eid: i32, slot: usize, before: &ItemStack);
    fn tick_inventory_items(&mut self, eid: i32);
    fn bundle_use_tick(&mut self, eid: i32, ticks_remaining: i32, duration: i32);
    fn complete_item_use(&mut self, eid: i32);
    fn remove_player_menus(&mut self, eid: i32);
    fn drop_respawning_players_leashes(&mut self, eid: i32);
    fn maps_tick_player(&mut self, eid: i32);
    fn blocks_tick_destroy(&mut self, eid: i32);
    fn brushable_use_tick(&mut self, eid: i32, ticks_remaining: i32);
    fn layered_cauldron_inside(&mut self, level: LevelId, aabb: Aabb, burning: bool) -> bool;
    fn spawn_lightning(&mut self, level: LevelId, pos: Vec3, visual_only: bool, cause: Option<i32>) -> i32;
    fn interaction_record_attack(&mut self, entity_id: i32, player_id: i32);
    fn passenger_detach(&mut self, passenger: i32);

    fn stop_sleeping(&mut self, eid: i32);
    fn bed_can_set_spawn(&self, level: LevelId, state: BlockState) -> bool;
    fn entity_is_in_water_nonplayer(&self, eid: i32) -> bool;

    fn frame_hurt(&mut self, level: LevelId, eid: i32, attacker: Option<i32>, is_explosion: bool) -> bool;
    fn painting_hurt(&mut self, level: LevelId, eid: i32, attacker: Option<i32>) -> bool;
    fn push_frame(&mut self, level: LevelId, entity_id: i32, impulse: Vec3);
    fn push_painting(&mut self, level: LevelId, entity_id: i32, impulse: Vec3);
    fn hurt_armor_stand(&mut self, eid: i32, source: &DamageSource<'_>, causing: Option<i32>) -> bool;
    fn hurt_item_entity(&mut self, eid: i32, source: &DamageSource<'_>, causing: Option<i32>, damage: f32) -> bool;
    fn hurt_orb_entity(&mut self, eid: i32, source: &DamageSource<'_>, damage: f32) -> bool;
    fn hurt_minecart_tnt(&mut self, eid: i32, source: &DamageSource<'_>, flaming_speed_sq: Option<f64>, flaming_owner: Option<i32>);
    fn cushion_hurt(&mut self, eid: i32, attacker: Option<i32>, bypasses_invulnerability: bool) -> bool;
    fn cushion_push(&mut self, eid: i32, impulse: Vec3);
    fn hurt_boat(&mut self, eid: i32, damage: f32, creative: bool) -> bool;
    fn hurt_minecart(&mut self, eid: i32, damage: f32, creative: bool, attacker: Option<i32>) -> bool;

    fn award_item_used(&mut self, eid: i32, item: &str);
    fn award_item_broken(&mut self, eid: i32, item: &str);
    fn award_killed_by(&mut self, eid: i32, type_name: &str, amount: i32);

    fn adv_listening(&self, eid: i32, kind: TriggerKind) -> bool;
    #[allow(clippy::too_many_arguments)]
    fn adv_hurt_entity(&mut self, subject: i32, kind: TriggerKind, victim: Option<i32>, source: &DamageSource<'_>, original: f32, actual: f32, blocked: bool);
    fn adv_used_totem(&mut self, eid: i32, stack: &ItemStack);
    fn adv_item_durability_changed(&mut self, eid: i32, stack: &ItemStack, new_durability: i32);
    fn adv_player_died(&mut self, eid: i32, killer: Option<i32>, source: &DamageSource<'_>);
    fn adv_dimension_changed(&mut self, eid: i32, from: &Identifier, to: &Identifier);
    fn adv_effects_changed(&mut self, eid: i32);
    fn adv_entered_block_cells(&mut self, eid: i32, cells: &[BlockPos]);
    fn adv_slide_down_block(&mut self, eid: i32, state: BlockState);
    fn adv_using_item(&mut self, eid: i32, stack: &ItemStack);
    fn adv_fishing_rod_hooked(&mut self, eid: i32, rod: &ItemStack, hook: i32, hooked_in: Option<i32>, items: &[ItemStack]);
    fn adv_shot_crossbow(&mut self, eid: i32, stack: &ItemStack);
    fn adv_spear_mobs(&mut self, eid: i32, count: i32);

    fn hurt_mob(&mut self, eid: i32, source: &DamageSource<'_>, amount: f32, attacker: Option<i32>) -> bool;
    fn hurt_mob_dealt(&mut self, eid: i32, source: &DamageSource<'_>, amount: f32, attacker: Option<i32>) -> Option<f32>;
    fn hurt_dragon(&mut self, eid: i32, part: Option<u8>, source: &DamageSource<'_>, amount: f32, player: Option<i32>) -> bool;
    fn dragon_part_owner(&self, part_eid: i32) -> Option<(i32, u8)>;
    fn hurt_crystal(&mut self, eid: i32, source: &DamageSource<'_>, amount: f32, player: Option<i32>) -> bool;
    fn knockback_mob(&mut self, eid: i32, hit: &KnockbackHit, resistance: f64, rng: &mut GameRng);
    fn set_last_hurt_mob(&mut self, owner: i32, target: i32);
    fn apply_effect_mob(&mut self, eid: i32, inst: MobEffectInstance) -> bool;
    fn ignite_entity_seconds(&mut self, eid: i32, seconds: f32);
    fn mark_mob_velocity_synced(&mut self, eid: i32);
    fn deflect_projectile_aim(&mut self, eid: i32, deflector: Option<i32>) -> bool;
    #[allow(clippy::too_many_arguments)]
    fn spawn_mob_inner(&mut self, level: LevelId, nbt: &Compound, name: &str, feet: Vec3, yaw: f32, finalize: bool, reason: &str, persistence_required: bool) -> Option<i32>;
    #[allow(clippy::too_many_arguments)]
    fn spawn_mob_from_spawner(&mut self, level: LevelId, nbt: &Compound, name: &str, feet: Vec3, yaw: f32, finalize: bool) -> Option<i32>;
    fn slime_set_size(&mut self, eid: i32, size: i32);
    fn ravager_blocked_by_item(&mut self, ravager: i32, defender: i32);
    fn hoglin_blocked_by_item_throw(&mut self, zoglin: i32, defender: i32);
    fn sweep_allied(&self, attacker: i32, victim: i32) -> bool;
    fn mob_equipment_attributes(&mut self, eid: i32);
    fn visit_store_mobs_in_box(&mut self, level: LevelId, lo: Vec3, hi: Vec3, visit: &mut dyn FnMut(i32));
    fn visit_store_hit_entities_in_box(&mut self, level: LevelId, lo: Vec3, hi: Vec3, visit: &mut dyn FnMut(i32));

    fn raids_bad_omen_tick(&mut self, eid: i32);
    fn raids_raid_omen_effect_id(&self) -> u16;
    fn raids_raid_omen_expired(&mut self, eid: i32);
    fn handle_shoulder_entities(&mut self, eid: i32);

    fn ac_on_player_velocity(&mut self, eid: i32, vel: Vec3);
    fn ac_on_player_teleport(&mut self, eid: i32, pos: Vec3);
    fn ac_on_riptide_launch(&mut self, eid: i32);
    fn ac_viewer_gets_redacted(&self, viewer_eid: i32, target_eid: i32) -> (bool, bool);
    fn bedrock_on_shield_disabled(&mut self, eid: i32, ticks: i32);
    fn bedrock_on_player_death(&mut self, eid: i32);
    fn replay_record_damage(&mut self, victim_eid: i32, attacker_eid: Option<i32>, dealt: f32, is_crit: bool, blocked: bool);
    fn replay_record_death(&mut self, victim_eid: i32);
}

impl CombatOps for ServerState {
    #[inline]
    fn emit_game_event(&mut self, level: LevelId, event: GameEvent, pos: Vec3, ctx: GameEventCtx) {
        (upcalls().emit_game_event)(self, level, event, pos, ctx);
    }
    #[inline]
    fn emit_game_event_at(&mut self, level: LevelId, event: GameEvent, pos: BlockPos, ctx: GameEventCtx) {
        (upcalls().emit_game_event_at)(self, level, event, pos, ctx);
    }
    #[inline]
    fn destroy_block_in_level(&mut self, level: LevelId, pos: BlockPos, drop: bool, breaker: Option<i32>) -> bool {
        (upcalls().destroy_block_in_level)(self, level, pos, drop, breaker)
    }
    #[inline]
    fn sculk_catalyst_post_collect(&mut self, level: LevelId, event: GameEvent, pos: Vec3, ctx: GameEventCtx) -> Vec<CatalystHit> {
        (upcalls().sculk_catalyst_post_collect)(self, level, event, pos, ctx)
    }
    #[inline]
    fn sculk_catalyst_apply_hit(&mut self, level: LevelId, hit: CatalystHit, reward: i32, drops: bool) -> bool {
        (upcalls().sculk_catalyst_apply_hit)(self, level, hit, reward, drops)
    }
    #[inline]
    fn big_dripleaf_entity_tilt(&mut self, level: LevelId, pos: BlockPos, feet_y: f64, on_ground: bool) {
        (upcalls().big_dripleaf_entity_tilt)(self, level, pos, feet_y, on_ground);
    }
    #[inline]
    fn pressure_plate_entity_inside(&mut self, level: LevelId, pos: BlockPos, source: Option<i32>) {
        (upcalls().pressure_plate_entity_inside)(self, level, pos, source);
    }
    #[inline]
    fn string_entity_inside(&mut self, level: LevelId, pos: BlockPos) {
        (upcalls().string_entity_inside)(self, level, pos);
    }
    #[inline]
    fn is_raining_at(&mut self, level: LevelId, raining: bool, pos: BlockPos, sea_level: i32) -> bool {
        (upcalls().is_raining_at)(self, level, raining, pos, sea_level)
    }
    #[inline]
    fn block_step_on(&mut self, level: LevelId, pos: BlockPos, state: BlockState, stepper: Stepper) -> StepOnEffect {
        (upcalls().block_step_on)(self, level, pos, state, stepper)
    }
    #[inline]
    fn client_seed_hash(&self) -> i64 {
        (upcalls().client_seed_hash)(self)
    }
    #[inline]
    fn mob_ai_players_changed(&mut self) {
        (upcalls().mob_ai_players_changed)(self);
    }
    #[inline]
    fn detach_player_from_level(&mut self, eid: i32) {
        (upcalls().detach_player_from_level)(self, eid);
    }
    #[inline]
    fn attach_player_to_level(&mut self, eid: i32, level: LevelId, center: ChunkPos) {
        (upcalls().attach_player_to_level)(self, eid, level, center);
    }
    #[inline]
    fn send_level_info(&mut self, eid: i32, level: LevelId, yaw: f32, pitch: f32) {
        (upcalls().send_level_info)(self, eid, level, yaw, pitch);
    }
    #[inline]
    fn disconnect_player(&mut self, eid: i32, reason: Text) {
        (upcalls().disconnect_player)(self, eid, reason);
    }
    #[inline]
    fn run_function_as_entity(&mut self, id: &Identifier, target: i32, position: (f64, f64, f64), rotation: (f32, f32), level: LevelId) {
        (upcalls().run_function_as_entity)(self, id, target, position, rotation, level);
    }

    #[inline]
    fn broadcast_sound(&self, level: LevelId, name: &str, pos: Vec3, source: SoundSource, volume: f32, pitch: f32) {
        (upcalls().broadcast_sound)(self, level, name, pos, source, volume, pitch);
    }
    #[inline]
    fn broadcast_actor_sound(&self, level: LevelId, name: &str, pos: Vec3, source: SoundSource, volume: f32, pitch: f32, actor: Option<i32>) {
        (upcalls().broadcast_actor_sound)(self, level, name, pos, source, volume, pitch, actor);
    }
    #[inline]
    fn broadcast_entity_event(&self, eid: i32, event_id: u8) {
        (upcalls().broadcast_entity_event)(self, eid, event_id);
    }
    #[inline]
    fn broadcast_sound_except(&self, level: LevelId, except: i32, name: &str, pos: Vec3, source: SoundSource, volume: f32, pitch: f32) {
        (upcalls().broadcast_sound_except)(self, level, except, name, pos, source, volume, pitch);
    }
    #[inline]
    fn broadcast_entity_sound(&self, eid: i32, name: &str, source: SoundSource, volume: f32, pitch: f32) {
        (upcalls().broadcast_entity_sound)(self, eid, name, source, volume, pitch);
    }
    #[inline]
    fn broadcast_damage_event(&self, eid: i32, source_type: &DamageType, causing: Option<i32>, direct: Option<i32>, source_position: Option<Vec3>) {
        (upcalls().broadcast_damage_event)(self, eid, source_type, causing, direct, source_position);
    }
    #[inline]
    fn send_particles_at(&self, level: LevelId, pos: Vec3, particle: ParticleOptions, count: i32, offset: Vec3, speed: f32, override_limiter: bool, actor: Option<i32>) -> usize {
        (upcalls().send_particles_at)(self, level, pos, particle, count, offset, speed, override_limiter, actor)
    }
    #[inline]
    fn entity_query(&self, eid: i32) -> Option<EntityQuery<'static>> {
        (upcalls().entity_query)(self, eid)
    }
    #[inline]
    fn tick_stuck_counts(&mut self, eid: i32) {
        (upcalls().tick_stuck_counts)(self, eid);
    }
    #[inline]
    fn farmland_fall_on_player(&mut self, level: LevelId, pos: BlockPos, fall_distance: f64, player: i32) {
        (upcalls().farmland_fall_on_player)(self, level, pos, fall_distance, player);
    }
    #[inline]
    fn explode_effect(
        &mut self,
        level: LevelId,
        center: Vec3,
        radius: f32,
        knockback_multiplier: Option<f32>,
        immune_blocks: Option<&str>,
        create_fire: bool,
        interaction: BlockInteraction,
        damage_type: Option<&str>,
        owner: Option<i32>,
        attribute_entity: Option<i32>,
        small_particle: &str,
        large_particle: &str,
        sound: &str,
    ) {
        (upcalls().explode_effect)(self, level, center, radius, knockback_multiplier, immune_blocks, create_fire, interaction, damage_type, owner, attribute_entity, small_particle, large_particle, sound);
    }
    #[inline]
    fn explode_at_owned(&mut self, level: LevelId, center: Vec3, radius: f32, damage_type_name: &str, interaction: BlockInteraction, source: Option<i32>, owner: Option<i32>, fire: bool) {
        (upcalls().explode_at_owned)(self, level, center, radius, damage_type_name, interaction, source, owner, fire);
    }
    #[inline]
    fn wind_charged_burst(&mut self, level: LevelId, pos: Vec3, cause: i32, radius: f32) {
        (upcalls().wind_charged_burst)(self, level, pos, cause, radius);
    }
    #[inline]
    fn check_left_owner(&mut self, eid: i32, pre_pos: Vec3, pre_vel: Vec3) {
        (upcalls().check_left_owner)(self, eid, pre_pos, pre_vel);
    }
    #[inline]
    fn entity_base_tick(&mut self, eid: i32, result: &mc_physics::StepResult) {
        (upcalls().entity_base_tick)(self, eid, result);
    }
    #[inline]
    fn drop_inventory_stack(&mut self, level: LevelId, drop: InventoryDrop, stack: ItemStack) -> i32 {
        (upcalls().drop_inventory_stack)(self, level, drop, stack)
    }
    #[inline]
    fn spawn_at_location_offset(&mut self, source: i32, level: LevelId, feet: Vec3, offset_y: f64, stack: ItemStack) -> Option<i32> {
        (upcalls().spawn_at_location_offset)(self, source, level, feet, offset_y, stack)
    }
    #[inline]
    fn spawn_item_entity_overwritten(&mut self, level: LevelId, pos: Vec3, vel: Vec3, stack: ItemStack, pickup_delay: i32) -> Option<i32> {
        (upcalls().spawn_item_entity_overwritten)(self, level, pos, vel, stack, pickup_delay)
    }
    #[inline]
    fn spawn_experience_orb_raw(&mut self, level: LevelId, pos: Vec3, value: i32) -> i32 {
        (upcalls().spawn_experience_orb_raw)(self, level, pos, value)
    }
    #[inline]
    fn orb_pickup_scan(&mut self, pid: i32) {
        (upcalls().orb_pickup_scan)(self, pid);
    }
    #[inline]
    fn hurt_projectile_victim(&mut self, victim: i32, source: &DamageSource<'_>, damage: f32, owner: Option<i32>) -> bool {
        (upcalls().hurt_projectile_victim)(self, victim, source, damage, owner)
    }
    #[inline]
    fn can_simulate_movement(&self, eid: i32) -> bool {
        (upcalls().can_simulate_movement)(self, eid)
    }
    #[inline]
    fn notify_projectile_impact(&mut self, eid: i32, entity: Option<i32>, block: Option<BlockPos>) {
        (upcalls().notify_projectile_impact)(self, eid, entity, block);
    }
    fn projectile_land(&mut self, eid: i32, entity: Option<i32>, block: Option<BlockPos>) {
        self.notify_projectile_impact(eid, entity, block);
        let level = self.entity_level(eid);
        let at = self.entity_of(eid).map(|e| e.pos).unwrap_or_default();
        match block {
            Some(b) => {
                let st = self.level(level).world.block_state(b);
                self.emit_game_event_at(
                    level,
                    GameEvent::PROJECTILE_LAND,
                    b,
                    GameEventCtx::of(Some(eid), Some(st)),
                );
            }
            None => {
                self.emit_game_event(
                    level,
                    GameEvent::PROJECTILE_LAND,
                    at,
                    GameEventCtx::of_source(Some(eid)),
                );
            }
        }
    }

    #[inline]
    fn hurt_hand(&mut self, eid: i32, hand: u8, n: i32) {
        (upcalls().hurt_hand)(self, eid, hand, n);
    }
    #[inline]
    fn after_use_side_effects(&mut self, eid: i32, slot: usize, before: &ItemStack) {
        (upcalls().after_use_side_effects)(self, eid, slot, before);
    }
    #[inline]
    fn tick_inventory_items(&mut self, eid: i32) {
        (upcalls().tick_inventory_items)(self, eid);
    }
    #[inline]
    fn bundle_use_tick(&mut self, eid: i32, ticks_remaining: i32, duration: i32) {
        (upcalls().bundle_use_tick)(self, eid, ticks_remaining, duration);
    }
    #[inline]
    fn complete_item_use(&mut self, eid: i32) {
        (upcalls().complete_item_use)(self, eid);
    }
    #[inline]
    fn remove_player_menus(&mut self, eid: i32) {
        (upcalls().remove_player_menus)(self, eid);
    }
    #[inline]
    fn drop_respawning_players_leashes(&mut self, eid: i32) {
        (upcalls().drop_respawning_players_leashes)(self, eid);
    }
    #[inline]
    fn maps_tick_player(&mut self, eid: i32) {
        (upcalls().maps_tick_player)(self, eid);
    }
    #[inline]
    fn blocks_tick_destroy(&mut self, eid: i32) {
        (upcalls().blocks_tick_destroy)(self, eid);
    }
    #[inline]
    fn brushable_use_tick(&mut self, eid: i32, ticks_remaining: i32) {
        (upcalls().brushable_use_tick)(self, eid, ticks_remaining);
    }
    #[inline]
    fn layered_cauldron_inside(&mut self, level: LevelId, aabb: Aabb, burning: bool) -> bool {
        (upcalls().layered_cauldron_inside)(self, level, aabb, burning)
    }
    #[inline]
    fn spawn_lightning(&mut self, level: LevelId, pos: Vec3, visual_only: bool, cause: Option<i32>) -> i32 {
        (upcalls().spawn_lightning)(self, level, pos, visual_only, cause)
    }
    #[inline]
    fn interaction_record_attack(&mut self, entity_id: i32, player_id: i32) {
        (upcalls().interaction_record_attack)(self, entity_id, player_id);
    }
    #[inline]
    fn passenger_detach(&mut self, passenger: i32) {
        (upcalls().passenger_detach)(self, passenger);
    }

    #[inline]
    fn stop_sleeping(&mut self, eid: i32) {
        (upcalls().stop_sleeping)(self, eid);
    }
    #[inline]
    fn bed_can_set_spawn(&self, level: LevelId, state: BlockState) -> bool {
        (upcalls().bed_can_set_spawn)(self, level, state)
    }
    #[inline]
    fn entity_is_in_water_nonplayer(&self, eid: i32) -> bool {
        (upcalls().entity_is_in_water_nonplayer)(self, eid)
    }

    #[inline]
    fn frame_hurt(&mut self, level: LevelId, eid: i32, attacker: Option<i32>, is_explosion: bool) -> bool {
        (upcalls().frame_hurt)(self, level, eid, attacker, is_explosion)
    }
    #[inline]
    fn painting_hurt(&mut self, level: LevelId, eid: i32, attacker: Option<i32>) -> bool {
        (upcalls().painting_hurt)(self, level, eid, attacker)
    }
    #[inline]
    fn push_frame(&mut self, level: LevelId, entity_id: i32, impulse: Vec3) {
        (upcalls().push_frame)(self, level, entity_id, impulse);
    }
    #[inline]
    fn push_painting(&mut self, level: LevelId, entity_id: i32, impulse: Vec3) {
        (upcalls().push_painting)(self, level, entity_id, impulse);
    }
    #[inline]
    fn hurt_armor_stand(&mut self, eid: i32, source: &DamageSource<'_>, causing: Option<i32>) -> bool {
        (upcalls().hurt_armor_stand)(self, eid, source, causing)
    }
    #[inline]
    fn hurt_item_entity(&mut self, eid: i32, source: &DamageSource<'_>, causing: Option<i32>, damage: f32) -> bool {
        (upcalls().hurt_item_entity)(self, eid, source, causing, damage)
    }
    #[inline]
    fn hurt_orb_entity(&mut self, eid: i32, source: &DamageSource<'_>, damage: f32) -> bool {
        (upcalls().hurt_orb_entity)(self, eid, source, damage)
    }
    #[inline]
    fn hurt_minecart_tnt(&mut self, eid: i32, source: &DamageSource<'_>, flaming_speed_sq: Option<f64>, flaming_owner: Option<i32>) {
        (upcalls().hurt_minecart_tnt)(self, eid, source, flaming_speed_sq, flaming_owner);
    }
    #[inline]
    fn cushion_hurt(&mut self, eid: i32, attacker: Option<i32>, bypasses_invulnerability: bool) -> bool {
        (upcalls().cushion_hurt)(self, eid, attacker, bypasses_invulnerability)
    }
    #[inline]
    fn cushion_push(&mut self, eid: i32, impulse: Vec3) {
        (upcalls().cushion_push)(self, eid, impulse);
    }
    #[inline]
    fn hurt_boat(&mut self, eid: i32, damage: f32, creative: bool) -> bool {
        (upcalls().hurt_boat)(self, eid, damage, creative)
    }
    #[inline]
    fn hurt_minecart(&mut self, eid: i32, damage: f32, creative: bool, attacker: Option<i32>) -> bool {
        (upcalls().hurt_minecart)(self, eid, damage, creative, attacker)
    }

    #[inline]
    fn award_item_used(&mut self, eid: i32, item: &str) {
        (upcalls().award_item_used)(self, eid, item);
    }
    #[inline]
    fn award_item_broken(&mut self, eid: i32, item: &str) {
        (upcalls().award_item_broken)(self, eid, item);
    }
    #[inline]
    fn award_killed_by(&mut self, eid: i32, type_name: &str, amount: i32) {
        (upcalls().award_killed_by)(self, eid, type_name, amount);
    }

    #[inline]
    fn adv_listening(&self, eid: i32, kind: TriggerKind) -> bool {
        (upcalls().adv_listening)(self, eid, kind)
    }
    #[inline]
    fn adv_hurt_entity(&mut self, subject: i32, kind: TriggerKind, victim: Option<i32>, source: &DamageSource<'_>, original: f32, actual: f32, blocked: bool) {
        (upcalls().adv_hurt_entity)(self, subject, kind, victim, source, original, actual, blocked);
    }
    #[inline]
    fn adv_used_totem(&mut self, eid: i32, stack: &ItemStack) {
        (upcalls().adv_used_totem)(self, eid, stack);
    }
    #[inline]
    fn adv_item_durability_changed(&mut self, eid: i32, stack: &ItemStack, new_durability: i32) {
        (upcalls().adv_item_durability_changed)(self, eid, stack, new_durability);
    }
    #[inline]
    fn adv_player_died(&mut self, eid: i32, killer: Option<i32>, source: &DamageSource<'_>) {
        (upcalls().adv_player_died)(self, eid, killer, source);
    }
    #[inline]
    fn adv_dimension_changed(&mut self, eid: i32, from: &Identifier, to: &Identifier) {
        (upcalls().adv_dimension_changed)(self, eid, from, to);
    }
    #[inline]
    fn adv_effects_changed(&mut self, eid: i32) {
        (upcalls().adv_effects_changed)(self, eid);
    }
    #[inline]
    fn adv_entered_block_cells(&mut self, eid: i32, cells: &[BlockPos]) {
        (upcalls().adv_entered_block_cells)(self, eid, cells);
    }
    #[inline]
    fn adv_slide_down_block(&mut self, eid: i32, state: BlockState) {
        (upcalls().adv_slide_down_block)(self, eid, state);
    }
    #[inline]
    fn adv_using_item(&mut self, eid: i32, stack: &ItemStack) {
        (upcalls().adv_using_item)(self, eid, stack);
    }
    #[inline]
    fn adv_fishing_rod_hooked(&mut self, eid: i32, rod: &ItemStack, hook: i32, hooked_in: Option<i32>, items: &[ItemStack]) {
        (upcalls().adv_fishing_rod_hooked)(self, eid, rod, hook, hooked_in, items);
    }
    #[inline]
    fn adv_shot_crossbow(&mut self, eid: i32, stack: &ItemStack) {
        (upcalls().adv_shot_crossbow)(self, eid, stack);
    }
    #[inline]
    fn adv_spear_mobs(&mut self, eid: i32, count: i32) {
        (upcalls().adv_spear_mobs)(self, eid, count);
    }

    #[inline]
    fn hurt_mob(&mut self, eid: i32, source: &DamageSource<'_>, amount: f32, attacker: Option<i32>) -> bool {
        (upcalls().hurt_mob)(self, eid, source, amount, attacker)
    }
    #[inline]
    fn hurt_mob_dealt(&mut self, eid: i32, source: &DamageSource<'_>, amount: f32, attacker: Option<i32>) -> Option<f32> {
        (upcalls().hurt_mob_dealt)(self, eid, source, amount, attacker)
    }
    #[inline]
    fn hurt_dragon(&mut self, eid: i32, part: Option<u8>, source: &DamageSource<'_>, amount: f32, player: Option<i32>) -> bool {
        (upcalls().hurt_dragon)(self, eid, part, source, amount, player)
    }
    #[inline]
    fn dragon_part_owner(&self, part_eid: i32) -> Option<(i32, u8)> {
        (upcalls().dragon_part_owner)(self, part_eid)
    }
    #[inline]
    fn hurt_crystal(&mut self, eid: i32, source: &DamageSource<'_>, amount: f32, player: Option<i32>) -> bool {
        (upcalls().hurt_crystal)(self, eid, source, amount, player)
    }
    #[inline]
    fn knockback_mob(&mut self, eid: i32, hit: &KnockbackHit, resistance: f64, rng: &mut GameRng) {
        (upcalls().knockback_mob)(self, eid, hit, resistance, rng);
    }
    #[inline]
    fn set_last_hurt_mob(&mut self, owner: i32, target: i32) {
        (upcalls().set_last_hurt_mob)(self, owner, target);
    }
    #[inline]
    fn apply_effect_mob(&mut self, eid: i32, inst: MobEffectInstance) -> bool {
        (upcalls().apply_effect_mob)(self, eid, inst)
    }
    #[inline]
    fn ignite_entity_seconds(&mut self, eid: i32, seconds: f32) {
        (upcalls().ignite_entity_seconds)(self, eid, seconds);
    }
    #[inline]
    fn mark_mob_velocity_synced(&mut self, eid: i32) {
        (upcalls().mark_mob_velocity_synced)(self, eid);
    }
    #[inline]
    fn deflect_projectile_aim(&mut self, eid: i32, deflector: Option<i32>) -> bool {
        (upcalls().deflect_projectile_aim)(self, eid, deflector)
    }
    #[inline]
    fn spawn_mob_inner(&mut self, level: LevelId, nbt: &Compound, name: &str, feet: Vec3, yaw: f32, finalize: bool, reason: &str, persistence_required: bool) -> Option<i32> {
        (upcalls().spawn_mob_inner)(self, level, nbt, name, feet, yaw, finalize, reason, persistence_required)
    }
    #[inline]
    fn spawn_mob_from_spawner(&mut self, level: LevelId, nbt: &Compound, name: &str, feet: Vec3, yaw: f32, finalize: bool) -> Option<i32> {
        (upcalls().spawn_mob_from_spawner)(self, level, nbt, name, feet, yaw, finalize)
    }
    #[inline]
    fn slime_set_size(&mut self, eid: i32, size: i32) {
        (upcalls().slime_set_size)(self, eid, size);
    }
    #[inline]
    fn ravager_blocked_by_item(&mut self, ravager: i32, defender: i32) {
        (upcalls().ravager_blocked_by_item)(self, ravager, defender);
    }
    #[inline]
    fn hoglin_blocked_by_item_throw(&mut self, zoglin: i32, defender: i32) {
        (upcalls().hoglin_blocked_by_item_throw)(self, zoglin, defender);
    }
    #[inline]
    fn sweep_allied(&self, attacker: i32, victim: i32) -> bool {
        (upcalls().sweep_allied)(self, attacker, victim)
    }
    #[inline]
    fn mob_equipment_attributes(&mut self, eid: i32) {
        (upcalls().mob_equipment_attributes)(self, eid);
    }
    #[inline]
    fn visit_store_mobs_in_box(&mut self, level: LevelId, lo: Vec3, hi: Vec3, visit: &mut dyn FnMut(i32)) {
        (upcalls().visit_store_mobs_in_box)(self, level, lo, hi, visit);
    }
    #[inline]
    fn visit_store_hit_entities_in_box(&mut self, level: LevelId, lo: Vec3, hi: Vec3, visit: &mut dyn FnMut(i32)) {
        (upcalls().visit_store_hit_entities_in_box)(self, level, lo, hi, visit);
    }
    #[inline]
    fn raids_bad_omen_tick(&mut self, eid: i32) {
        (upcalls().raids_bad_omen_tick)(self, eid);
    }
    #[inline]
    fn raids_raid_omen_effect_id(&self) -> u16 {
        (upcalls().raids_raid_omen_effect_id)()
    }
    #[inline]
    fn raids_raid_omen_expired(&mut self, eid: i32) {
        (upcalls().raids_raid_omen_expired)(self, eid);
    }
    #[inline]
    fn handle_shoulder_entities(&mut self, eid: i32) {
        (upcalls().handle_shoulder_entities)(self, eid);
    }

    #[inline]
    fn ac_on_player_velocity(&mut self, eid: i32, vel: Vec3) {
        (upcalls().ac_on_player_velocity)(self, eid, vel);
    }
    #[inline]
    fn ac_on_player_teleport(&mut self, eid: i32, pos: Vec3) {
        (upcalls().ac_on_player_teleport)(self, eid, pos);
    }
    #[inline]
    fn ac_on_riptide_launch(&mut self, eid: i32) {
        (upcalls().ac_on_riptide_launch)(self, eid);
    }
    #[inline]
    fn ac_viewer_gets_redacted(&self, viewer_eid: i32, target_eid: i32) -> (bool, bool) {
        (upcalls().ac_viewer_gets_redacted)(self, viewer_eid, target_eid)
    }
    #[inline]
    fn bedrock_on_shield_disabled(&mut self, eid: i32, ticks: i32) {
        (upcalls().bedrock_on_shield_disabled)(self, eid, ticks);
    }
    #[inline]
    fn bedrock_on_player_death(&mut self, eid: i32) {
        (upcalls().bedrock_on_player_death)(self, eid);
    }
    #[inline]
    fn replay_record_damage(&mut self, victim_eid: i32, attacker_eid: Option<i32>, dealt: f32, is_crit: bool, blocked: bool) {
        (upcalls().replay_record_damage)(self, victim_eid, attacker_eid, dealt, is_crit, blocked);
    }
    #[inline]
    fn replay_record_death(&mut self, victim_eid: i32) {
        (upcalls().replay_record_death)(self, victim_eid);
    }
}
