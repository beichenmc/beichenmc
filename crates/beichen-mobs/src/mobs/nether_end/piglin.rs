//! Piglin family — `AbstractPiglin`, `Piglin`, `PiglinAi`,
//! `PiglinBrute`, `PiglinBruteAi` (26.1.2).
//!
//! Brain-driven family: [`make_brain_piglin`] / [`make_brain_piglin_brute`]
//! build the vanilla `Brain.Provider` tables (memories/sensors/activities)
//! and the shared runtime ticks them from `customServerAiStep`
//! (`Piglin.customServerAiStep` → `brain.tick(level, this)` →
//! `PiglinAi.updateActivity(this)`, then `AbstractPiglin.customServerAiStep`
//! runs the zombification countdown).
//!
//! Server-side hooks (called from `mobs/mod.rs`):
//! - [`custom_server_ai_step`] — `updateActivity` + the 300-tick overworld
//!   conversion (`AbstractPiglin`);
//! - [`on_hurt`] — `Piglin.hurtServer` → `PiglinAi.wasHurtBy`;
//! - [`anger_nearby_piglins`] — `PiglinAi.angerNearbyPiglins`, called from
//!   the block-break / container-open paths;
//! - [`pick_up_item`] — `PiglinAi.pickUpItem` from the `Mob.aiStep` loot pass;
//! - [`stop_holding_off_hand`] — the `AiAction::PiglinStopHoldingOffHand`
//!   drain (bartering included).

use mc_ai::brain::{
    always_true, back_up_if_too_close, can_attack, copy_memory_with_expiry_if, do_nothing,
    entity_is_visible, erase_memory_if, go_to_target_location, go_to_wanted_item, is_crossbow_weapon,
    look_at_target_sink, melee_attack, move_to_target_sink, random_stroll, random_stroll_within,
    set_entity_look_target, set_look_and_interact, set_walk_target_away_from_entity,
    set_walk_target_away_from_pos, set_walk_target_from_attack_target, set_walk_target_from_look_target,
    start_attacking, start_attacking_if, start_celebrating_if_target_dead,
    stop_attacking_if_target_invalid, stop_being_angry_if_target_dead, uniform_int, Activity,
    BehaviorControl, BehaviorStatus, Brain, BrainEnv, LookTarget, MemoryModuleType, MemoryStatus,
    MemoryValue, OneShot, RunOne, TriggerIf, WalkTarget,
};
use mc_ai::AiAction;
use mc_ai::brain_sensing::{
    is_loved_item, is_player_holding_loved_item, is_zombified,
    HurtBySensor, NearestItemSensor, NearestLivingEntitySensor, PiglinBruteSpecificSensor,
    PiglinSpecificSensor, PlayerSensor,
};
use mc_ai::RandomSource;
use mc_data::item::Item;
use mc_data::tags;

use beichen_player::entity::living::{MobData, MobVariant, SLOT_MAINHAND, SLOT_OFFHAND};
use beichen_state::level::LevelId;
use beichen_world::list_container::ListBackedContainer as _;

// ---- PiglinAi constants (`PiglinAi`) ---------------------------

const PLAYER_ANGER_RANGE: f64 = 16.0;
const ANGER_DURATION: i64 = 600;
const ADMIRE_DURATION: i64 = 119;
const MAX_DISTANCE_TO_WALK_TO_ITEM: i32 = 9;
const MAX_TIME_TO_WALK_TO_ITEM: i32 = 200;
const HOW_LONG_TIME_TO_DISABLE_ADMIRE_WALKING_IF_CANT_REACH_ITEM: i32 = 200;
const CELEBRATION_TIME: i64 = 300;
const BABY_FLEE_DURATION_AFTER_GETTING_HIT: i64 = 100;
const HIT_BY_PLAYER_MEMORY_TIMEOUT: i64 = 400;
const MELEE_ATTACK_COOLDOWN: i32 = 20;
const EAT_COOLDOWN: i64 = 200;
const DESIRED_DISTANCE_FROM_ENTITY_WHEN_AVOIDING: i32 = 12;
const MAX_LOOK_DIST: i32 = 8;
const MAX_LOOK_DIST_FOR_PLAYER_HOLDING_LOVED_ITEM: f32 = 14.0;
const INTERACTION_RANGE: i32 = 8;
const MIN_DESIRED_DIST_FROM_TARGET_WHEN_HOLDING_CROSSBOW: i32 = 5;
const SPEED_WHEN_STRAFING_BACK_FROM_TARGET: f32 = 0.75;
const DESIRED_DISTANCE_FROM_ZOMBIFIED: f64 = 6.0;
const PROBABILITY_OF_CELEBRATION_DANCE: f32 = 0.1;
const SPEED_MULTIPLIER_WHEN_AVOIDING: f32 = 1.0;
const SPEED_MULTIPLIER_WHEN_RETREATING: f32 = 1.0;
const SPEED_MULTIPLIER_WHEN_GOING_TO_WANTED_ITEM: f32 = 1.0;
const SPEED_MULTIPLIER_WHEN_GOING_TO_CELEBRATE_LOCATION: f32 = 1.0;
const SPEED_MULTIPLIER_WHEN_DANCING: f32 = 0.6;
const SPEED_MULTIPLIER_WHEN_IDLING: f32 = 0.6;
/// `TimeUtil.rangeOfSeconds(5, 20)` → 100..=400 ticks.
const RETREAT_DURATION: (i32, i32) = (100, 400);
/// `TimeUtil.rangeOfSeconds(5, 7)` → 100..=140 ticks.
const AVOID_ZOMBIFIED_DURATION: (i32, i32) = (100, 140);
/// `TimeUtil.rangeOfSeconds(5, 7)` → 100..=140 ticks.
const BABY_AVOID_NEMESIS_DURATION: (i32, i32) = (100, 140);
/// `TimeUtil.rangeOfSeconds(30, 120)` → 600..=2400 ticks.
pub const TIME_BETWEEN_HUNTS: (i32, i32) = (600, 2400);
/// `PiglinBruteAi` — `ANGER_DURATION` (`PiglinBruteAi`).
const BRUTE_ANGER_DURATION: i64 = 600;
const BRUTE_MELEE_ATTACK_COOLDOWN: i32 = 20;

const GOLD_INGOT: &str = "minecraft:gold_ingot";

fn gold_ingot() -> Item {
    Item::from_name(GOLD_INGOT).unwrap_or(Item::AIR)
}

fn is_barter_currency(item: Item) -> bool {
    item == gold_ingot()
}

fn is_food(item: Item) -> bool {
    item.0 != 0 && tags::item_contains("piglin_food", item.0)
}

fn is_piglin_kind(name: &str) -> bool {
    name == "minecraft:piglin"
}

// ---- brain construction ----------------------------------------------------

/// `Piglin.BRAIN_PROVIDER` (`Piglin`) +
/// `PiglinAi.getActivities` (`PiglinAi`).
pub fn make_brain_piglin(mob: &mut MobData) {
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::UniversalAnger);
    brain.register_memory(MemoryModuleType::AteRecently);
    brain.add_sensor(Box::new(NearestLivingEntitySensor));
    brain.add_sensor(Box::new(PlayerSensor));
    brain.add_sensor(Box::new(NearestItemSensor::new(item_wanted)));
    brain.add_sensor(Box::new(HurtBySensor));
    brain.add_sensor(Box::new(PiglinSpecificSensor));
    let can_hunt = match &mob.variant {
        MobVariant::Piglin { cannot_hunt, .. } => !*cannot_hunt,
        _ => true,
    };
    add_piglin_activities(&mut brain, can_hunt);
    mob.ai.brain = Some(brain);
}

/// `PiglinBrute.BRAIN_PROVIDER` (`PiglinBrute`) +
/// `PiglinBruteAi.getActivities` (`PiglinBruteAi`).
pub fn make_brain_piglin_brute(mob: &mut MobData) {
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::NearestVisibleAdultPiglins);
    brain.add_sensor(Box::new(NearestLivingEntitySensor));
    brain.add_sensor(Box::new(PlayerSensor));
    brain.add_sensor(Box::new(NearestItemSensor::new(item_wanted)));
    brain.add_sensor(Box::new(HurtBySensor));
    brain.add_sensor(Box::new(PiglinBruteSpecificSensor));
    add_brute_activities(&mut brain);
    mob.ai.brain = Some(brain);
}

/// `PiglinBruteAi.initMemories` (`PiglinBruteAi`): the home
/// position memory (`GlobalPos` → the port keeps the block pos; the
/// dimension is implicit in the entity's level).
pub fn init_memories_brute(mob: &mut MobData, pos: mc_data::math::BlockPos) {
    if let Some(brain) = &mut mob.ai.brain {
        brain.set(MemoryModuleType::Home, MemoryValue::BlockPos(pos));
    }
}

/// `PiglinAi.getActivities` (`PiglinAi`).
///
/// `can_hunt` is `Piglin.canHunt()` (`!cannotHunt`, `Piglin`):
/// the port drops the `StartHuntingHoglin` behavior entirely for a piglin
/// that cannot hunt (the flag never changes at runtime).
fn add_piglin_activities(brain: &mut Brain, can_hunt: bool) {
    // CORE — `initCoreActivity` (`PiglinAi`).
    brain.add_activity_data(
        Activity::Core,
        0,
        vec![
            Box::new(look_at_target_sink(45, 90)),
            move_to_target_sink(150, 250),
            Box::new(mc_ai::brain::interact_with_door()),
            Box::new(copy_memory_with_expiry_if(
                piglin_is_baby,
                MemoryModuleType::NearestVisibleNemesis,
                MemoryModuleType::AvoidTarget,
                BABY_AVOID_NEMESIS_DURATION.0,
                BABY_AVOID_NEMESIS_DURATION.1,
            )),
            Box::new(copy_memory_with_expiry_if(
                is_near_zombified,
                MemoryModuleType::NearestVisibleZombified,
                MemoryModuleType::AvoidTarget,
                AVOID_ZOMBIFIED_DURATION.0,
                AVOID_ZOMBIFIED_DURATION.1,
            )),
            stop_holding_item_if_no_longer_admiring(),
            start_admiring_item_if_seen(ADMIRE_DURATION as i32),
            Box::new(start_celebrating_if_target_dead(CELEBRATION_TIME as i32, piglin_wants_to_dance)),
            Box::new(stop_being_angry_if_target_dead()),
        ],
        vec![],
        vec![],
    );
    // IDLE — `initIdleActivity` (`PiglinAi`).
    let mut idle: Vec<Box<dyn BehaviorControl>> = vec![
        Box::new(set_entity_look_target(
            is_player_holding_loved_item,
            MAX_LOOK_DIST_FOR_PLAYER_HOLDING_LOVED_ITEM,
        )),
        Box::new(start_attacking_if(piglin_is_adult, find_nearest_valid_attack_target)),
    ];
    if can_hunt {
        idle.push(Box::new(TriggerIf::new(piglin_can_hunt, Box::new(start_hunting_hoglin()))));
    }
    idle.push(Box::new(set_walk_target_away_from_pos(
        MemoryModuleType::NearestRepellent,
        SPEED_MULTIPLIER_WHEN_AVOIDING,
        MAX_LOOK_DIST,
        false,
    )));
    idle.push(Box::new(idle_look_behaviors()));
    idle.push(Box::new(idle_movement_behaviors()));
    idle.push(Box::new(set_look_and_interact("minecraft:player", 4)));
    brain.add_activity_data(Activity::Idle, 10, idle, vec![], vec![]);
    // FIGHT — `initFightActivity` (`PiglinAi`), required
    // `ATTACK_TARGET`.
    brain.add_activity_data(
        Activity::Fight,
        10,
        vec![
            Box::new(stop_attacking_if_target_invalid(is_not_nearest_valid_attack_target)),
            Box::new(TriggerIf::new(
                holds_crossbow,
                Box::new(back_up_if_too_close(
                    MIN_DESIRED_DIST_FROM_TARGET_WHEN_HOLDING_CROSSBOW,
                    SPEED_WHEN_STRAFING_BACK_FROM_TARGET,
                )),
            )),
            Box::new(set_walk_target_from_attack_target(1.0)),
            // `new SpearApproach(1.0, 10.0F)`, `new SpearAttack(1.0, 1.0, 2.0F)`,
            // `new SpearRetreat(1.0)` — `PiglinAi`: the three
            // spear behaviors sit between the walk target and `MeleeAttack`,
            // in that order. Each gates on the main hand holding a
            // `KINETIC_WEAPON`, so a melee/crossbow piglin is untouched.
            Box::new(crate::mobs::piglin_spear::SpearApproach::new(1.0, 10.0)),
            Box::new(crate::mobs::piglin_spear::SpearAttack::new(1.0, 1.0, 2.0)),
            Box::new(crate::mobs::piglin_spear::SpearRetreat::new(1.0)),
            Box::new(melee_attack(MELEE_ATTACK_COOLDOWN)),
            Box::new(crossbow_attack()),
            Box::new(remember_if_hoglin_was_killed()),
            Box::new(erase_memory_if(is_near_zombified, MemoryModuleType::AttackTarget)),
        ],
        vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
        vec![],
    );
    // CELEBRATE — `initCelebrateActivity` (`PiglinAi`).
    brain.add_activity_data(
        Activity::Celebrate,
        10,
        vec![
            Box::new(set_walk_target_away_from_pos(
                MemoryModuleType::NearestRepellent,
                SPEED_MULTIPLIER_WHEN_AVOIDING,
                MAX_LOOK_DIST,
                false,
            )),
            Box::new(set_entity_look_target(
                is_player_holding_loved_item,
                MAX_LOOK_DIST_FOR_PLAYER_HOLDING_LOVED_ITEM,
            )),
            Box::new(start_attacking_if(piglin_is_adult, find_nearest_valid_attack_target)),
            Box::new(TriggerIf::new(
                |brain, mob, world| !piglin_is_dancing(brain, mob, world),
                Box::new(go_to_target_location(MemoryModuleType::CelebrateLocation, 2, SPEED_MULTIPLIER_WHEN_GOING_TO_CELEBRATE_LOCATION)),
            )),
            Box::new(TriggerIf::new(
                |brain, mob, world| piglin_is_dancing(brain, mob, world),
                Box::new(go_to_target_location(MemoryModuleType::CelebrateLocation, 4, SPEED_MULTIPLIER_WHEN_DANCING)),
            )),
            Box::new(celebrate_run_one()),
        ],
        vec![(MemoryModuleType::CelebrateLocation, MemoryStatus::ValuePresent)],
        vec![],
    );
    // ADMIRE_ITEM — `initAdmireItemActivity` (`PiglinAi`).
    brain.add_activity_data(
        Activity::AdmireItem,
        10,
        vec![
            Box::new(go_to_wanted_item(
                is_not_holding_loved_item_in_off_hand,
                SPEED_MULTIPLIER_WHEN_GOING_TO_WANTED_ITEM,
                true,
                MAX_DISTANCE_TO_WALK_TO_ITEM,
            )),
            stop_admiring_if_item_too_far_away(MAX_DISTANCE_TO_WALK_TO_ITEM),
            stop_admiring_if_tired_of_trying_to_reach_item(
                MAX_TIME_TO_WALK_TO_ITEM,
                HOW_LONG_TIME_TO_DISABLE_ADMIRE_WALKING_IF_CANT_REACH_ITEM,
            ),
        ],
        vec![(MemoryModuleType::AdmiringItem, MemoryStatus::ValuePresent)],
        vec![],
    );
    // AVOID — `initRetreatActivity` (`PiglinAi`).
    brain.add_activity_data(
        Activity::Avoid,
        10,
        vec![
            Box::new(set_walk_target_away_from_entity(
                MemoryModuleType::AvoidTarget,
                SPEED_MULTIPLIER_WHEN_RETREATING,
                DESIRED_DISTANCE_FROM_ENTITY_WHEN_AVOIDING,
                true,
            )),
            Box::new(idle_look_behaviors()),
            Box::new(idle_movement_behaviors()),
            Box::new(erase_memory_if(piglin_wants_to_stop_fleeing, MemoryModuleType::AvoidTarget)),
        ],
        vec![(MemoryModuleType::AvoidTarget, MemoryStatus::ValuePresent)],
        vec![],
    );
    // (RIDE — `initRideHoglinActivity` is out of scope: riding is a later
    // slice; the memories stay unregistered so the activity never activates.)
}

/// `PiglinBruteAi.getActivities` (`PiglinBruteAi`).
fn add_brute_activities(brain: &mut Brain) {
    // CORE — `initCoreActivity` (`PiglinBruteAi`).
    brain.add_activity_data(
        Activity::Core,
        0,
        vec![
            Box::new(look_at_target_sink(45, 90)),
            move_to_target_sink(150, 250),
            Box::new(mc_ai::brain::interact_with_door()),
            Box::new(stop_being_angry_if_target_dead()),
        ],
        vec![],
        vec![],
    );
    // IDLE — `initIdleActivity` (`PiglinBruteAi`).
    brain.add_activity_data(
        Activity::Idle,
        10,
        vec![
            Box::new(start_attacking(find_nearest_valid_attack_target_brute)),
            Box::new(brute_idle_look_behaviors()),
            Box::new(brute_idle_movement_behaviors()),
            Box::new(set_look_and_interact("minecraft:player", 4)),
        ],
        vec![],
        vec![],
    );
    // FIGHT — `initFightActivity` (`PiglinBruteAi`).
    brain.add_activity_data(
        Activity::Fight,
        10,
        vec![
            Box::new(stop_attacking_if_target_invalid(is_not_nearest_valid_attack_target_brute)),
            Box::new(set_walk_target_from_attack_target(1.0)),
            Box::new(melee_attack(BRUTE_MELEE_ATTACK_COOLDOWN)),
        ],
        vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
        vec![],
    );
}

// ---- shared activity pieces ------------------------------------------------

/// `PiglinAi.createIdleLookBehaviors` (`PiglinAi`).
fn idle_look_behaviors() -> RunOne {
    RunOne::new(vec![
        (Box::new(set_entity_look_target(is_player, MAX_LOOK_DIST as f32)), 1),
        (Box::new(set_entity_look_target(is_piglin_kind_ref, MAX_LOOK_DIST as f32)), 1),
        (Box::new(set_entity_look_target(always_true, MAX_LOOK_DIST as f32)), 1),
        (Box::new(do_nothing(30, 60)), 1),
    ])
}

/// `PiglinAi.createIdleMovementBehaviors` (`PiglinAi`).
fn idle_movement_behaviors() -> RunOne {
    RunOne::new(vec![
        (Box::new(random_stroll(SPEED_MULTIPLIER_WHEN_IDLING)), 2),
        (
            Box::new(mc_ai::brain::interact_with(
                "minecraft:piglin",
                INTERACTION_RANGE,
                SPEED_MULTIPLIER_WHEN_IDLING,
                2,
            )),
            2,
        ),
        (
            Box::new(TriggerIf::new(
                doesnt_see_any_player_holding_loved_item,
                Box::new(set_walk_target_from_look_target(SPEED_MULTIPLIER_WHEN_IDLING, 3)),
            )),
            2,
        ),
        (Box::new(do_nothing(30, 60)), 1),
    ])
}

/// `PiglinAi.initCelebrateActivity`'s RunOne (`PiglinAi`).
fn celebrate_run_one() -> RunOne {
    RunOne::new(vec![
        (Box::new(set_entity_look_target(is_piglin_kind_ref, 8.0)), 1),
        (Box::new(random_stroll_within(0.6, 2, 1)), 1),
        (Box::new(do_nothing(10, 20)), 1),
    ])
}

/// `PiglinBruteAi.createIdleLookBehaviors` (`PiglinBruteAi`).
fn brute_idle_look_behaviors() -> RunOne {
    RunOne::new(vec![
        (Box::new(set_entity_look_target(is_player, 8.0)), 1),
        (Box::new(set_entity_look_target(is_piglin_kind_ref, 8.0)), 1),
        (Box::new(set_entity_look_target(|e| e.type_name == "minecraft:piglin_brute", 8.0)), 1),
        (Box::new(set_entity_look_target(always_true, 8.0)), 1),
        (Box::new(do_nothing(30, 60)), 1),
    ])
}

/// `PiglinBruteAi.createIdleMovementBehaviors` (`PiglinBruteAi`).
fn brute_idle_movement_behaviors() -> RunOne {
    RunOne::new(vec![
        (Box::new(random_stroll(SPEED_MULTIPLIER_WHEN_IDLING)), 2),
        (
            Box::new(mc_ai::brain::interact_with("minecraft:piglin", 8, SPEED_MULTIPLIER_WHEN_IDLING, 2)),
            2,
        ),
        (
            Box::new(mc_ai::brain::interact_with("minecraft:piglin_brute", 8, SPEED_MULTIPLIER_WHEN_IDLING, 2)),
            2,
        ),
        (Box::new(stroll_to_poi(MemoryModuleType::Home, 0.6, 100)), 2),
        (Box::new(stroll_around_poi(MemoryModuleType::Home, 0.6, 5)), 2),
        (Box::new(do_nothing(30, 60)), 1),
    ])
}

// ---- predicates ------------------------------------------------------------

fn is_player(e: &mc_ai::EntityRef) -> bool {
    e.is_player
}

fn is_piglin_kind_ref(e: &mc_ai::EntityRef) -> bool {
    is_piglin_kind(e.type_name)
}

fn piglin_is_adult(mob: &mc_ai::world::PathMob, _: &dyn mc_ai::MobWorld) -> bool {
    !mob.is_baby
}

fn piglin_is_baby(brain: &Brain, mob: &mc_ai::world::PathMob, _: &dyn mc_ai::MobWorld) -> bool {
    let _ = brain;
    mob.is_baby
}

/// `Piglin::canHunt` — `Piglin` (`!cannotHunt`); read from the
/// brain's owner by the caller-supplied flag. The `PathMob` has no such
/// field, so the predicate checks the `HUNTED_RECENTLY` memory instead (the
/// `StartHuntingHoglin` behavior re-checks the real flag on `MobData`).
fn piglin_can_hunt(brain: &Brain, _: &mc_ai::world::PathMob, _: &dyn mc_ai::MobWorld) -> bool {
    !brain.has_memory(MemoryModuleType::HuntedRecently)
}

fn holds_crossbow(_: &Brain, mob: &mc_ai::world::PathMob, _: &dyn mc_ai::MobWorld) -> bool {
    is_crossbow_weapon(mob)
}

/// `PiglinAi.isNearZombified` (`PiglinAi`).
fn is_near_zombified(brain: &Brain, mob: &mc_ai::world::PathMob, world: &dyn mc_ai::MobWorld) -> bool {
    match brain.get_entity(MemoryModuleType::NearestVisibleZombified) {
        Some(id) => match world.entity_ref(id) {
            Some(z) => mob.distance_to_sqr_ref(&z) <= DESIRED_DISTANCE_FROM_ZOMBIFIED * DESIRED_DISTANCE_FROM_ZOMBIFIED,
            None => false,
        },
        None => false,
    }
}

/// `PiglinAi.wantsToStopFleeing` (`PiglinAi`).
fn piglin_wants_to_stop_fleeing(brain: &Brain, _mob: &mc_ai::world::PathMob, world: &dyn mc_ai::MobWorld) -> bool {
    let Some(id) = brain.get_entity(MemoryModuleType::AvoidTarget) else {
        return true;
    };
    let Some(avoided) = world.entity_ref(id) else { return true };
    if avoided.type_name == "minecraft:hoglin" {
        return !hoglins_outnumber_piglins(brain);
    }
    if is_zombified(&avoided) {
        return !brain.is_memory_value(MemoryModuleType::NearestVisibleZombified, id);
    }
    false
}

/// `PiglinAi.hoglinsOutnumberPiglins` (`PiglinAi`).
fn hoglins_outnumber_piglins(brain: &Brain) -> bool {
    let piglins = match brain.get(MemoryModuleType::VisibleAdultPiglinCount) {
        Some(MemoryValue::Int(n)) => *n + 1,
        _ => 1,
    };
    let hoglins = match brain.get(MemoryModuleType::VisibleAdultHoglinCount) {
        Some(MemoryValue::Int(n)) => *n,
        _ => 0,
    };
    hoglins > piglins
}

/// `PiglinAi.findNearestValidAttackTarget` (`PiglinAi`).
fn find_nearest_valid_attack_target(
    brain: &Brain,
    mob: &mc_ai::world::PathMob,
    world: &dyn mc_ai::MobWorld,
) -> Option<i32> {
    let _ = mob;
    if is_near_zombified(brain, mob, world) {
        return None;
    }
    if let Some(id) = brain.get_entity(MemoryModuleType::AngryAt) {
        if let Some(e) = world.entity_ref(id) {
            if e.is_alive {
                return Some(id);
            }
        }
    }
    if brain.has_memory(MemoryModuleType::UniversalAnger) {
        if let Some(id) = brain.get_entity(MemoryModuleType::NearestVisibleAttackablePlayer) {
            return Some(id);
        }
    }
    if let Some(id) = brain.get_entity(MemoryModuleType::NearestVisibleNemesis) {
        return Some(id);
    }
    if let Some(id) = brain.get_entity(MemoryModuleType::NearestTargetablePlayerNotWearingGold) {
        if let Some(e) = world.entity_ref(id) {
            if can_attack(world, &e) {
                return Some(id);
            }
        }
    }
    None
}

/// `PiglinBruteAi.findNearestValidAttackTarget` (`PiglinBruteAi`).
fn find_nearest_valid_attack_target_brute(
    brain: &Brain,
    _mob: &mc_ai::world::PathMob,
    world: &dyn mc_ai::MobWorld,
) -> Option<i32> {
    if let Some(id) = brain.get_entity(MemoryModuleType::AngryAt) {
        if let Some(e) = world.entity_ref(id) {
            if e.is_alive {
                return Some(id);
            }
        }
    }
    brain
        .get_entity(MemoryModuleType::NearestVisibleAttackablePlayer)
        .or_else(|| brain.get_entity(MemoryModuleType::NearestVisibleNemesis))
}

/// `PiglinAi.isNearestValidAttackTarget` (`PiglinAi`).
fn is_not_nearest_valid_attack_target(
    brain: &Brain,
    mob: &mc_ai::world::PathMob,
    world: &dyn mc_ai::MobWorld,
    target: &mc_ai::EntityRef,
) -> bool {
    match find_nearest_valid_attack_target(brain, mob, world) {
        Some(id) => id != target.id,
        None => true,
    }
}

fn is_not_nearest_valid_attack_target_brute(
    brain: &Brain,
    mob: &mc_ai::world::PathMob,
    world: &dyn mc_ai::MobWorld,
    target: &mc_ai::EntityRef,
) -> bool {
    match find_nearest_valid_attack_target_brute(brain, mob, world) {
        Some(id) => id != target.id,
        None => true,
    }
}

/// `PiglinAi.wantsToDance` (`PiglinAi`): only for a killed
/// hoglin, 10% roll seeded by the game time
/// (`RandomSource.createThreadLocalInstance(level.getGameTime())`).
fn piglin_wants_to_dance(_mob: &mc_ai::world::PathMob, killed: &mc_ai::EntityRef, world: &dyn mc_ai::MobWorld) -> bool {
    if killed.type_name != "minecraft:hoglin" {
        return false;
    }
    let mut rng = mc_ai::SimpleRng::new(world.game_time() as u64);
    rng.next_float() < PROBABILITY_OF_CELEBRATION_DANCE
}

/// `PiglinAi.doesntSeeAnyPlayerHoldingLovedItem` (`PiglinAi`).
fn doesnt_see_any_player_holding_loved_item(brain: &Brain, _mob: &mc_ai::world::PathMob, _world: &dyn mc_ai::MobWorld) -> bool {
    !brain.has_memory(MemoryModuleType::NearestPlayerHoldingWantedItem)
}

/// `PiglinAi.isNotHoldingLovedItemInOffHand` (`PiglinAi`).
fn is_not_holding_loved_item_in_off_hand(_brain: &Brain, mob: &mc_ai::world::PathMob, _world: &dyn mc_ai::MobWorld) -> bool {
    mob.off_hand.0 == 0 || !is_loved_item(mob.off_hand)
}

/// `Piglin.isDancing()` — the brain-side predicate mirrors the `DANCING`
/// memory (`PiglinAi.updateActivity` keeps `DATA_IS_DANCING` in sync with it).
fn piglin_is_dancing(brain: &Brain, _mob: &mc_ai::world::PathMob, _world: &dyn mc_ai::MobWorld) -> bool {
    brain.has_memory(MemoryModuleType::Dancing)
}

/// Sensor-side `wantsToPickUp` (`PiglinAi.wantsToPickup`, `PiglinAi`). The
/// sensor's body view carries no inventory, so it assumes space (the server
/// loot pass below checks the real 8-slot inventory).
fn item_wanted(brain: &Brain, mob: &mc_ai::world::PathMob, e: &mc_ai::EntityRef) -> bool {
    let Some(item) = e.item else { return false };
    wants_to_pickup(
        brain,
        mob.is_baby,
        mob.off_hand,
        item,
        || sensor_can_replace_current_item(mob, item),
        || true,
    )
}

/// The equipment slot `LivingEntity.getEquipmentSlotForItem` picks for a bare item:
/// its default `minecraft:equippable` slot, else the main hand.
fn default_slot_for_item(item: Item) -> mc_protocol::item::EquipmentSlot {
    beichen_menu::defaults::for_item(item)
        .equippable_slot
        .unwrap_or(mc_protocol::item::EquipmentSlot::MainHand)
}

/// `Piglin.canReplaceCurrentItem(newItem)` (`Piglin`) as far as the sensor's mob
/// view reaches: it carries the main hand and the helmet only. An empty slot always
/// accepts; then a "wanted" item (loved, or `#piglin_preferred_weapons` for an adult)
/// beats a not-wanted one and never loses to one. A tie between two non-empty pieces
/// needs the attribute compare, and the chest/legs/feet slots are not in the view:
/// both answer `false` here, and the server-side loot pass (which holds the whole
/// equipment, [`wants_to_pick_up_mob`]) decides those exactly.
fn sensor_can_replace_current_item(mob: &mc_ai::world::PathMob, item: Item) -> bool {
    use mc_protocol::item::EquipmentSlot as S;
    let current = match default_slot_for_item(item) {
        S::MainHand => mob.main_hand,
        S::Head => mob.head_item,
        _ => return false,
    };
    if current.0 == 0 {
        return true;
    }
    let wanted = |i: Item| piglin_wants_as_equipment(mob.is_baby, i);
    wanted(item) && !wanted(current)
}

/// `PiglinAi.isLovedItem(stack) || preferredWeaponType != null && stack.is(preferredWeaponType)`
/// (`Piglin.canReplaceCurrentItem`): the adult's preferred weapons are
/// `#piglin_preferred_weapons`; a baby has none.
fn piglin_wants_as_equipment(is_baby: bool, item: Item) -> bool {
    is_loved_item(item) || (!is_baby && item.0 != 0 && tags::item_contains("piglin_preferred_weapons", item.0))
}

/// Shared `PiglinAi.wantsToPickup` core (sensor + server-side loot pass).
/// `can_replace_current` is `body.canReplaceCurrentItem(stack)`, only asked for an
/// item that is not currency, a nugget, food or loved.
pub fn wants_to_pickup(
    brain: &Brain,
    is_baby: bool,
    off_hand: Item,
    item: Item,
    can_replace_current: impl FnOnce() -> bool,
    has_space: impl FnOnce() -> bool,
) -> bool {
    if is_baby && item.0 != 0 && tags::item_contains("ignored_by_piglin_babies", item.0) {
        return false;
    }
    if item.0 != 0 && tags::item_contains("piglin_repellents", item.0) {
        return false;
    }
    if brain.has_memory(MemoryModuleType::AdmiringDisabled) && brain.has_memory(MemoryModuleType::AttackTarget) {
        return false;
    }
    if is_barter_currency(item) {
        return off_hand.0 == 0 || !is_loved_item(off_hand);
    }
    // `body.canAddToInventory(stack)`: the piglin's 8-slot inventory has a
    // fitting slot (so dropped overflow is not picked up again).
    if item == Item::from_name("minecraft:gold_nugget").unwrap_or(Item::AIR) {
        return has_space();
    }
    if is_food(item) {
        return !brain.has_memory(MemoryModuleType::AteRecently) && has_space();
    }
    if !is_loved_item(item) {
        // `body.canReplaceCurrentItem(stack)`: only an empty slot, or a piece the
        // piglin's equipment rules rank above the current one, is picked up. Random
        // blocks and junk never beat a held crossbow / golden sword.
        return can_replace_current() && has_space();
    }
    (off_hand.0 == 0 || !is_loved_item(off_hand)) && has_space()
}

// ---- piglin-specific behaviors (entity/monster/piglin/* Java) --------------

/// `StopHoldingItemIfNoLongerAdmiring` (`StopHoldingItemIfNoLongerAdmiring`).
fn stop_holding_item_if_no_longer_admiring() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "StopHoldingItemIfNoLongerAdmiring",
        vec![(MemoryModuleType::AdmiringItem, MemoryStatus::ValueAbsent)],
        |_, mob, env, _| {
            if mob.off_hand.0 != 0 {
                env.actions.push(AiAction::PiglinStopHoldingOffHand { bartering: true });
                return true;
            }
            false
        },
    ))
}

/// `StartAdmiringItemIfSeen` (`StartAdmiringItemIfSeen`).
fn start_admiring_item_if_seen(admire_duration: i32) -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "StartAdmiringItemIfSeen",
        vec![
            (MemoryModuleType::NearestVisibleWantedItem, MemoryStatus::ValuePresent),
            (MemoryModuleType::AdmiringItem, MemoryStatus::ValueAbsent),
            (MemoryModuleType::AdmiringDisabled, MemoryStatus::ValueAbsent),
            (MemoryModuleType::DisableWalkToAdmireItem, MemoryStatus::ValueAbsent),
        ],
        move |brain, _, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::NearestVisibleWantedItem) else {
                return false;
            };
            let Some(e) = env.entity(id) else { return false };
            let Some(item) = e.item else { return false };
            if !is_loved_item(item) {
                return false;
            }
            brain.set_with_expiry(
                MemoryModuleType::AdmiringItem,
                MemoryValue::Bool(true),
                admire_duration as i64,
            );
            true
        },
    ))
}

/// `StopAdmiringIfItemTooFarAway` (`StopAdmiringIfItemTooFarAway`).
fn stop_admiring_if_item_too_far_away(max_distance: i32) -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "StopAdmiringIfItemTooFarAway",
        vec![
            (MemoryModuleType::AdmiringItem, MemoryStatus::ValuePresent),
            (MemoryModuleType::NearestVisibleWantedItem, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            if mob.off_hand.0 != 0 {
                return false;
            }
            if let Some(id) = brain.get_entity(MemoryModuleType::NearestVisibleWantedItem) {
                if let Some(e) = env.entity(id) {
                    if mob.distance_to_sqr_ref(&e) < (max_distance * max_distance) as f64 {
                        return false;
                    }
                }
            }
            brain.erase(MemoryModuleType::AdmiringItem);
            true
        },
    ))
}

/// `StopAdmiringIfTiredOfTryingToReachItem`
/// (`StopAdmiringIfTiredOfTryingToReachItem`).
fn stop_admiring_if_tired_of_trying_to_reach_item(max_time: i32, disable_time: i32) -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "StopAdmiringIfTiredOfTryingToReachItem",
        vec![
            (MemoryModuleType::AdmiringItem, MemoryStatus::ValuePresent),
            (MemoryModuleType::NearestVisibleWantedItem, MemoryStatus::ValuePresent),
            (MemoryModuleType::TimeTryingToReachAdmireItem, MemoryStatus::Registered),
            (MemoryModuleType::DisableWalkToAdmireItem, MemoryStatus::Registered),
        ],
        move |brain, mob, _, _| {
            if mob.off_hand.0 != 0 {
                return false;
            }
            match brain.get(MemoryModuleType::TimeTryingToReachAdmireItem).cloned() {
                Some(MemoryValue::Int(t)) if t > max_time => {
                    brain.erase(MemoryModuleType::AdmiringItem);
                    brain.erase(MemoryModuleType::TimeTryingToReachAdmireItem);
                    brain.set_with_expiry(
                        MemoryModuleType::DisableWalkToAdmireItem,
                        MemoryValue::Bool(true),
                        disable_time as i64,
                    );
                }
                Some(MemoryValue::Int(t)) => {
                    brain.set(MemoryModuleType::TimeTryingToReachAdmireItem, MemoryValue::Int(t + 1));
                }
                _ => brain.set(MemoryModuleType::TimeTryingToReachAdmireItem, MemoryValue::Int(0)),
            }
            true
        },
    ))
}

/// `StartHuntingHoglin` (`StartHuntingHoglin`).
fn start_hunting_hoglin() -> OneShot {
    OneShot::new(
        "StartHuntingHoglin",
        vec![
            (MemoryModuleType::NearestVisibleHuntableHoglin, MemoryStatus::ValuePresent),
            (MemoryModuleType::AngryAt, MemoryStatus::ValueAbsent),
            (MemoryModuleType::HuntedRecently, MemoryStatus::ValueAbsent),
            (MemoryModuleType::NearestVisibleAdultPiglins, MemoryStatus::Registered),
        ],
        |brain, _, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::NearestVisibleHuntableHoglin) else {
                return false;
            };
            // The `cannotHunt` gate lives on `MobData`; the caller ("piglin")
            // is expected to have that flag false (default).
            brain.erase(MemoryModuleType::CantReachWalkTargetSince);
            brain.set_with_expiry(MemoryModuleType::AngryAt, MemoryValue::Entity(id), ANGER_DURATION);
            let hunt = uniform_int(env.rng, TIME_BETWEEN_HUNTS.0, TIME_BETWEEN_HUNTS.1) as i64;
            brain.set_with_expiry(MemoryModuleType::HuntedRecently, MemoryValue::Bool(true), hunt);
            true
        },
    )
}

/// `RememberIfHoglinWasKilled` (`RememberIfHoglinWasKilled`).
fn remember_if_hoglin_was_killed() -> OneShot {
    OneShot::new(
        "RememberIfHoglinWasKilled",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::HuntedRecently, MemoryStatus::Registered),
        ],
        |brain, _, env, _| {
            if let Some(id) = brain.get_entity(MemoryModuleType::AttackTarget) {
                let dead_hoglin = match env.entity(id) {
                    None => true,
                    Some(e) => e.type_name == "minecraft:hoglin" && !e.is_alive,
                };
                if dead_hoglin {
                    let hunt = uniform_int(env.rng, TIME_BETWEEN_HUNTS.0, TIME_BETWEEN_HUNTS.1) as i64;
                    brain.set_with_expiry(MemoryModuleType::HuntedRecently, MemoryValue::Bool(true), hunt);
                }
            }
            true
        },
    )
}

/// `CrossbowAttack` (`CrossbowAttack`): a `Behavior` with `TIMEOUT = 1200`. It needs
/// `ATTACK_TARGET` and, in `checkExtraStartConditions`, the crossbow in hand, the target visible and
/// within `BehaviorUtils.isWithinAttackRange(body, target, 0)`. Each tick it looks at the target and
/// runs the state machine: `UNCHARGED` starts charging (`CHARGING`); a full pull (`CrossbowItem`
/// charge duration, 25 ticks) releases into `CHARGED` with `attackDelay = 20 + nextInt(20)`; the delay
/// counts down to `READY_TO_ATTACK`, which fires (`performRangedAttack(target, 1.0F)`) and returns to
/// `UNCHARGED`. The behaviour keeps firing while the target stays valid. It writes no attack cooldown,
/// and `Piglin.onCrossbowAttackPerformed` only resets `noActionTime`. The state persists across runs,
/// as vanilla's field does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CrossbowState {
    Uncharged,
    Charging,
    Charged,
    ReadyToAttack,
}

fn crossbow_attack() -> PiglinCrossbowAttack {
    PiglinCrossbowAttack {
        status: BehaviorStatus::Stopped,
        state: CrossbowState::Uncharged,
        charge_start: 0,
        mid_sound_played: false,
        attack_delay: 0,
        end_timestamp: 0,
    }
}

/// `CrossbowItem.getChargeDuration` with no quick charge (`CrossbowItem`): 25 ticks.
const CROSSBOW_CHARGE_TICKS: i64 = 25;
/// `CrossbowAttack.TIMEOUT` (`CrossbowAttack`).
const CROSSBOW_TIMEOUT: i64 = 1200;

pub struct PiglinCrossbowAttack {
    status: BehaviorStatus,
    state: CrossbowState,
    /// The tick the pull started (`body.getTicksUsingItem()` counts from it).
    charge_start: i64,
    /// Whether `item.crossbow.loading_middle` has fired for the current pull.
    mid_sound_played: bool,
    /// `attackDelay`: the ticks left in `CHARGED`.
    attack_delay: i32,
    /// `Behavior`'s `endTimestamp`: the run stops once the timestamp passes it.
    end_timestamp: i64,
}

impl PiglinCrossbowAttack {
    /// `CrossbowAttack.checkExtraStartConditions` (`CrossbowAttack`), for the target `id`.
    fn extra_conditions(brain: &Brain, mob: &mc_ai::world::PathMob, env: &BrainEnv<'_>, id: i32) -> bool {
        let Some(target) = env.entity(id) else { return false };
        is_crossbow_weapon(mob)
            && entity_is_visible(brain, id)
            && mc_ai::brain::is_within_attack_range(mob, &target, 0)
    }
}

impl BehaviorControl for PiglinCrossbowAttack {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        vec![MemoryModuleType::AttackTarget]
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut mc_ai::world::PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        let Some(id) = brain.get_entity(MemoryModuleType::AttackTarget) else {
            return false;
        };
        if !Self::extra_conditions(brain, mob, env, id) {
            return false;
        }
        self.status = BehaviorStatus::Running;
        self.end_timestamp = timestamp + CROSSBOW_TIMEOUT;
        true
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut mc_ai::world::PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        let target = brain.get_entity(MemoryModuleType::AttackTarget);
        let valid = target.is_some_and(|id| Self::extra_conditions(brain, mob, env, id));
        if timestamp > self.end_timestamp || !valid {
            self.do_stop(brain, mob, env, timestamp);
            return;
        }
        let id = target.unwrap();
        // `lookAtTarget` (`CrossbowAttack`).
        if let Some(e) = env.entity(id) {
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&e)));
        }
        // `crossbowAttack` (`CrossbowAttack`).
        let use_hand = if mob.main_hand.name() == "minecraft:crossbow" {
            mc_ai::Hand::MainHand
        } else {
            mc_ai::Hand::OffHand
        };
        match self.state {
            CrossbowState::Uncharged => {
                mob.is_using_item = true;
                mob.use_item_ticks = 0;
                mob.use_item_hand = use_hand;
                mob.use_item = match use_hand {
                    mc_ai::Hand::MainHand => mob.main_hand,
                    mc_ai::Hand::OffHand => mob.off_hand,
                };
                env.actions.push(AiAction::StartUsingItem(use_hand));
                env.actions.push(AiAction::SetChargingCrossbow(true));
                env.actions.push(AiAction::MobSound {
                    name: "minecraft:item.crossbow.loading_start",
                    volume: 1.0,
                    pitch: 1.0,
                });
                self.state = CrossbowState::Charging;
                self.charge_start = timestamp;
                self.mid_sound_played = false;
            }
            CrossbowState::Charging => {
                let elapsed = timestamp - self.charge_start;
                if !self.mid_sound_played && elapsed >= CROSSBOW_CHARGE_TICKS / 2 {
                    self.mid_sound_played = true;
                    env.actions.push(AiAction::MobSound {
                        name: "minecraft:item.crossbow.loading_middle",
                        volume: 1.0,
                        pitch: 1.0,
                    });
                }
                if elapsed >= CROSSBOW_CHARGE_TICKS {
                    // `releaseUsingItem`, load `charged_projectiles`, then `attackDelay = 20 + nextInt(20)`.
                    mob.is_using_item = false;
                    mob.use_item_ticks = 0;
                    env.actions.push(AiAction::StopUsingItem(use_hand));
                    env.actions.push(AiAction::SetChargingCrossbow(false));
                    env.actions.push(AiAction::LoadCrossbow);
                    env.actions.push(AiAction::MobSound {
                        name: "minecraft:item.crossbow.loading_end",
                        volume: 1.0,
                        pitch: 1.0,
                    });
                    self.state = CrossbowState::Charged;
                    self.mid_sound_played = false;
                    self.attack_delay = 20 + env.rng.next_int(20);
                }
            }
            CrossbowState::Charged => {
                self.attack_delay -= 1;
                if self.attack_delay == 0 {
                    self.state = CrossbowState::ReadyToAttack;
                }
            }
            CrossbowState::ReadyToAttack => {
                env.actions.push(AiAction::ShootCrossbow { target: id });
                self.state = CrossbowState::Uncharged;
            }
        }
    }
    fn do_stop(&mut self, _brain: &mut Brain, mob: &mut mc_ai::world::PathMob, env: &mut BrainEnv<'_>, _timestamp: i64) {
        // `CrossbowAttack.stop` (`CrossbowAttack`): cancel a pull in progress.
        if self.state == CrossbowState::Charging {
            let hand = mob.use_item_hand;
            mob.is_using_item = false;
            mob.use_item_ticks = 0;
            env.actions.push(AiAction::StopUsingItem(hand));
            env.actions.push(AiAction::SetChargingCrossbow(false));
            self.state = CrossbowState::Uncharged;
            self.mid_sound_played = false;
        }
        self.status = BehaviorStatus::Stopped;
    }
    fn debug_string(&self) -> &'static str {
        "CrossbowAttack"
    }
}

/// `StrollToPoi` (`StrollToPoi`) — walk near the `HOME` memory.
fn stroll_to_poi(mem: MemoryModuleType, speed: f32, close_enough: i32) -> OneShot {
    OneShot::new(
        "StrollToPoi",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (mem, MemoryStatus::ValuePresent),
        ],
        move |brain, _, _, _| {
            let Some(MemoryValue::BlockPos(p)) = brain.get(mem).cloned() else {
                return false;
            };
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::block(p),
                    speed_modifier: speed,
                    close_enough_dist: close_enough,
                }),
            );
            true
        },
    )
}

/// `StrollAroundPoi` (`StrollAroundPoi`) — a random stroll around the
/// `HOME` memory.
fn stroll_around_poi(mem: MemoryModuleType, speed: f32, radius: i32) -> OneShot {
    OneShot::new(
        "StrollAroundPoi",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (mem, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let Some(MemoryValue::BlockPos(p)) = brain.get(mem).cloned() else {
                return false;
            };
            // `RandomStroll.stroll(0.6F, radius, 7)` around the POI — the
            // port draws the offset directly instead of `LandRandomPos`.
            let (dx, dz) = (
                uniform_int(env.rng, -radius, radius),
                uniform_int(env.rng, -radius, radius),
            );
            let dest = mc_data::math::BlockPos::new(p.x + dx, p.y, p.z + dz);
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::block(dest),
                    speed_modifier: speed,
                    close_enough_dist: 0,
                }),
            );
            let _ = mob;
            true
        },
    )
}

// ---- server hooks ----------------------------------------------------------

/// `Piglin.customServerAiStep`'s `PiglinAi.updateActivity(this)`
/// (`PiglinAi`) + `AbstractPiglin.customServerAiStep`'s
/// conversion countdown (`AbstractPiglin`).
///
/// The brain itself already ticked in `MobAi::server_ai_step`
/// (`Brain.tick` = `Piglin.customServerAiStep`'s `this.getBrain().tick`).
pub fn custom_server_ai_step(
    mob: &mut MobData,
    actions: &mut Vec<AiAction>,
    zombify: bool,
    game_time: i64,
    rng: &mut dyn RandomSource,
) {
    let brute = mob.type_name() == "minecraft:piglin_brute";
    let Some(_brain) = &mut mob.ai.brain else { return };

    // --- conversion (`AbstractPiglin.customServerAiStep`) ------------------
    let converting = is_converting(mob, zombify);
    let mut convert = false;
    match &mut mob.variant {
        MobVariant::Piglin { time_in_overworld, .. } | MobVariant::PiglinBrute { time_in_overworld, .. } => {
            if converting {
                *time_in_overworld += 1;
                if *time_in_overworld > 300 {
                    convert = true;
                }
            } else {
                *time_in_overworld = 0;
            }
        }
        _ => {}
    }
    if convert {
        // `AbstractPiglin.finishConversion` (`AbstractPiglin`):
        // the conversion sound is played before converting, then the
        // zombified piglin keeps the equipment and gets nausea 200. The
        // server drains the actions in order, so the sound lands first.
        actions.push(AiAction::MobSoundVoice {
            name: if brute {
                "minecraft:entity.piglin_brute.converted_to_zombified"
            } else {
                "minecraft:entity.piglin.converted_to_zombified"
            },
        });
        actions.push(AiAction::ConvertTo {
            name: "minecraft:zombified_piglin",
            keep_equipment: true,
            preserve_can_pick_up_loot: true,
            nausea_ticks: 200,
        });
        return;
    }

    // --- updateActivity ----------------------------------------------------
    if brute {
        update_activity_brute(mob, actions, rng);
    } else {
        update_activity_piglin(mob, actions, game_time, rng);
    }
}

/// `AbstractPiglin.isConverting` (`AbstractPiglin`): not immune,
/// not `NoAI`, and `PIGLINS_ZOMBIFY` at the position (the caller passes the
/// environment-attribute value; only the nether overrides it to false).
fn is_converting(mob: &MobData, zombify: bool) -> bool {
    let immune = match &mob.variant {
        MobVariant::Piglin { immune_to_zombification, .. } => *immune_to_zombification,
        MobVariant::PiglinBrute { immune_to_zombification, .. } => *immune_to_zombification,
        _ => true,
    };
    !immune && !mob.no_ai && zombify
}

/// `PiglinAi.updateActivity` (`PiglinAi`).
fn update_activity_piglin(mob: &mut MobData, actions: &mut Vec<AiAction>, game_time: i64, rng: &mut dyn RandomSource) {
    let Some(brain) = &mut mob.ai.brain else { return };
    let old = brain.get_active_non_core_activity();
    brain.set_active_activity_to_first_valid(&[
        Activity::AdmireItem,
        Activity::Fight,
        Activity::Avoid,
        Activity::Celebrate,
        Activity::Ride,
        Activity::Idle,
    ]);
    let new = brain.get_active_non_core_activity();
    if let Some(a) = new {
        if old != new {
            let _ = game_time;
            let _ = rng;
            let sound = if a == Activity::Fight {
                Some("minecraft:entity.piglin.angry")
            } else if a == Activity::Avoid && is_near_avoid_target(brain) {
                Some("minecraft:entity.piglin.retreat")
            } else if a == Activity::AdmireItem {
                Some("minecraft:entity.piglin.admiring_item")
            } else if a == Activity::Celebrate {
                Some("minecraft:entity.piglin.celebrate")
            } else {
                None
            };
            if let Some(s) = sound {
                actions.push(AiAction::MobSound { name: s, volume: 1.0, pitch: 1.0 });
            }
        }
    }
    let aggressive = brain.has_memory(MemoryModuleType::AttackTarget);
    if !brain.has_memory(MemoryModuleType::CelebrateLocation) {
        brain.erase(MemoryModuleType::Dancing);
    }
    let dancing = brain.has_memory(MemoryModuleType::Dancing);
    // Diff-guard both metadata actions so idle piglins stay on the parallel
    // Pass 2 path instead of deferring to serial Join every tick.
    if mob.ai.state.aggressive != aggressive {
        mob.ai.state.aggressive = aggressive;
        actions.push(AiAction::SetAggressive(aggressive));
    }
    let prev_dancing = matches!(&mob.variant, MobVariant::Piglin { dancing: true, .. });
    if prev_dancing != dancing {
        actions.push(AiAction::SetDancing(dancing));
    }
}

/// `PiglinBruteAi.updateActivity` (`PiglinBruteAi`).
fn update_activity_brute(mob: &mut MobData, actions: &mut Vec<AiAction>, _rng: &mut dyn RandomSource) {
    let Some(brain) = &mut mob.ai.brain else { return };
    let old = brain.get_active_non_core_activity();
    brain.set_active_activity_to_first_valid(&[Activity::Fight, Activity::Idle]);
    let new = brain.get_active_non_core_activity();
    if new == Some(Activity::Fight) && old != Some(Activity::Fight) {
        actions.push(AiAction::MobSoundVoice { name: "minecraft:entity.piglin_brute.angry" });
    }
    let aggressive = brain.has_memory(MemoryModuleType::AttackTarget);
    if mob.ai.state.aggressive != aggressive {
        mob.ai.state.aggressive = aggressive;
        actions.push(AiAction::SetAggressive(aggressive));
    }
}

/// `PiglinAi.isNearAvoidTarget` (`PiglinAi`).
fn is_near_avoid_target(_brain: &Brain) -> bool {
    false
}

/// `Piglin.hurtServer` (`Piglin`) / `PiglinBrute.hurtServer`
/// (`PiglinBrute`) → `PiglinAi.wasHurtBy`
/// (`PiglinAi`).
pub fn on_hurt(server: &mut beichen_state::ServerState, eid: i32, attacker: i32) {
    let brute = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:piglin_brute"))
        .unwrap_or(false);
    if brute {
        // `PiglinBruteAi.wasHurtBy` (`PiglinBruteAi`): retaliate
        // unless the attacker is another `AbstractPiglin`.
        let attacker_is_piglin = server
            .entity_of(attacker)
            .map(|e| {
                matches!(&e.data, beichen_player::entity::store::EntData::Mob(m)
                    if m.type_name() == "minecraft:piglin" || m.type_name() == "minecraft:piglin_brute")
            })
            .unwrap_or(false);
        if !attacker_is_piglin {
            maybe_retaliate_brute(server, eid, attacker);
        }
        return;
    }

    // `if (!(attacker instanceof Piglin))` — the port checks the type name.
    let attacker_is_piglin = server
        .entity_of(attacker)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:piglin"))
        .unwrap_or(false);
    if attacker_is_piglin {
        return;
    }

    // `if (isHoldingItemInOffHand(body)) stopHoldingOffHandItem(level, body, false);`
    let has_offhand = server
        .entity_of(eid)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => !m.living.equipment[SLOT_OFFHAND].is_empty(),
            _ => false,
        })
        .unwrap_or(false);
    if has_offhand {
        stop_holding_off_hand(server, eid, false);
    }

    // Memory erases + ADMIRING_DISABLED.
    let attacker_is_player = server.players().players.contains_key(&attacker);
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::CelebrateLocation);
                brain.erase(MemoryModuleType::Dancing);
                brain.erase(MemoryModuleType::AdmiringItem);
                if attacker_is_player {
                    brain.set_with_expiry(
                        MemoryModuleType::AdmiringDisabled,
                        MemoryValue::Bool(true),
                        HIT_BY_PLAYER_MEMORY_TIMEOUT,
                    );
                }
            }
        }
    }

    // Baby → AVOID_TARGET for 100 ticks; hoglin-attacker branch; else
    // `maybeRetaliate`.
    let is_baby = server
        .entity_of(eid)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => m.variant.is_baby(),
            _ => false,
        })
        .unwrap_or(false);
    let attacker_is_hoglin = server
        .entity_of(attacker)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:hoglin"))
        .unwrap_or(false);
    if is_baby {
        if let Some(e) = server.entity_of_mut(eid) {
            if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
                if let Some(brain) = &mut mob.ai.brain {
                    brain.set_with_expiry(
                        MemoryModuleType::AvoidTarget,
                        MemoryValue::Entity(attacker),
                        BABY_FLEE_DURATION_AFTER_GETTING_HIT,
                    );
                }
            }
        }
        maybe_retaliate(server, eid, attacker, false);
    } else if attacker_is_hoglin && hoglins_outnumber_piglins_server(server, eid) {
        set_avoid_target_and_dont_hunt(server, eid, attacker);
    } else {
        maybe_retaliate(server, eid, attacker, false);
    }
}

/// `PiglinAi.maybeRetaliate` (`PiglinAi`).
fn maybe_retaliate(server: &mut beichen_state::ServerState, eid: i32, attacker: i32, force: bool) {
    // `PiglinAi.maybeRetaliate` (`PiglinAi`): `Activity.AVOID` ignores the hit unless forced.
    let in_avoid = match server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(mob)) => {
            mob.ai.brain.as_ref().map(|b| b.is_active(Activity::Avoid)).unwrap_or(false)
        }
        _ => false,
    };
    let universal = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::UNIVERSAL_ANGER);
    if in_avoid && !force {
        return;
    }
    if !server_can_attack(server, eid, attacker) {
        return;
    }
    let attacker_is_player = server.players().players.contains_key(&attacker);
    if attacker_is_player && universal {
        set_anger_target_to_nearest_targetable_player_if_found(server, eid, attacker);
        broadcast_universal_anger(server, eid);
    } else {
        set_anger_target(server, eid, attacker);
        broadcast_anger_target(server, eid, attacker);
    }
}

/// `PiglinBruteAi.wasHurtBy` → `PiglinAi.maybeRetaliate`
/// (`PiglinBruteAi`), with the brute's own `setAngerTarget` and anger
/// broadcast to nearby adult piglins.
fn maybe_retaliate_brute(server: &mut beichen_state::ServerState, eid: i32, attacker: i32) {
    if !server_can_attack(server, eid, attacker) {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::CantReachWalkTargetSince);
                brain.set_with_expiry(
                    MemoryModuleType::AngryAt,
                    MemoryValue::Entity(attacker),
                    BRUTE_ANGER_DURATION,
                );
            }
        }
    }
    broadcast_anger_target(server, eid, attacker);
}

/// `PiglinAi.setAngerTarget` (`PiglinAi`).
fn set_anger_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    if !server_can_attack(server, eid, target) {
        return;
    }
    // `PiglinAi.setAngerTarget` (`PiglinAi`): a player target under `UNIVERSAL_ANGER` sets the memory.
    let universal = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::UNIVERSAL_ANGER);
    let target_is_player = server.players().players.contains_key(&target);
    let target_is_hoglin = server
        .entity_of(target)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:hoglin"))
        .unwrap_or(false);
    let can_hunt = server
        .entity_of(eid)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => match &m.variant {
                MobVariant::Piglin { cannot_hunt, .. } => !*cannot_hunt,
                MobVariant::PiglinBrute { .. } => false,
                _ => false,
            },
            _ => false,
        })
        .unwrap_or(false);
    let mut hunt_ttl: Option<i64> = None;
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::CantReachWalkTargetSince);
                brain.set_with_expiry(MemoryModuleType::AngryAt, MemoryValue::Entity(target), ANGER_DURATION);
                if target_is_player && universal {
                    brain.set_with_expiry(MemoryModuleType::UniversalAnger, MemoryValue::Bool(true), ANGER_DURATION);
                }
            }
        }
    }
    if target_is_hoglin && can_hunt {
        // `HuntedRecently`'s `TIME_BETWEEN_HUNTS` sample — the piglin's own
        // `Entity.random` stream.
        let Some(rng_src) = server.entity_random(eid) else { return };
        let mut rng = crate::mobs::MobRng(rng_src);
        hunt_ttl = Some(uniform_int(&mut rng, TIME_BETWEEN_HUNTS.0, TIME_BETWEEN_HUNTS.1) as i64);
    }
    if let Some(ttl) = hunt_ttl {
        if let Some(e) = server.entity_of_mut(eid) {
            if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
                if let Some(brain) = &mut mob.ai.brain {
                    brain.set_with_expiry(MemoryModuleType::HuntedRecently, MemoryValue::Bool(true), ttl);
                }
            }
        }
    }
}

/// `PiglinAi.setAngerTargetToNearestTargetablePlayerIfFound`
/// (`PiglinAi`).
fn set_anger_target_to_nearest_targetable_player_if_found(server: &mut beichen_state::ServerState, eid: i32, fallback: i32) {
    let player = server.entity_of(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => mob
            .ai
            .brain
            .as_ref()
            .and_then(|b| b.get_entity(MemoryModuleType::NearestVisibleAttackablePlayer)),
        _ => None,
    });
    match player {
        Some(p) => set_anger_target(server, eid, p),
        None => set_anger_target(server, eid, fallback),
    }
}

/// `PiglinAi.broadcastAngerTarget` (`PiglinAi`).
fn broadcast_anger_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let adults = nearby_adult_piglins(server, eid);
    for piglin in adults {
        let target_is_hoglin = server
            .entity_of(target)
            .map(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => {
                    m.type_name() == "minecraft:hoglin"
                }
                _ => false,
            })
            .unwrap_or(false);
        let can_hunt = server
            .entity_of(piglin)
            .map(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => match &m.variant {
                    MobVariant::Piglin { cannot_hunt, .. } => !*cannot_hunt,
                    MobVariant::PiglinBrute { .. } => false,
                    _ => false,
                },
                _ => false,
            })
            .unwrap_or(false);
        let hoglin_huntable = server
            .entity_of(target)
            .map(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => match &m.variant {
                    MobVariant::Hoglin { cannot_be_hunted, .. } => !*cannot_be_hunted,
                    _ => true,
                },
                _ => true,
            })
            .unwrap_or(true);
        if target_is_hoglin && (!can_hunt || !hoglin_huntable) {
            continue;
        }
        set_anger_target_if_closer_than_current(server, piglin, target);
    }
}

/// `PiglinAi.broadcastUniversalAnger` (`PiglinAi`): every adult piglin in range angers at its
/// nearest visible targetable player, if its brain has one.
fn broadcast_universal_anger(server: &mut beichen_state::ServerState, eid: i32) {
    for piglin in nearby_adult_piglins(server, eid) {
        let player = server.entity_of(piglin).and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => {
                mob.ai.brain.as_ref().and_then(|b| b.get_entity(MemoryModuleType::NearestVisibleAttackablePlayer))
            }
            _ => None,
        });
        if let Some(p) = player {
            set_anger_target(server, piglin, p);
        }
    }
}

/// `PiglinAi.setAngerTargetIfCloserThanCurrent` (`PiglinAi`).
fn set_anger_target_if_closer_than_current(server: &mut beichen_state::ServerState, eid: i32, new_target: i32) {
    let current = server.entity_of(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => mob.ai.brain.as_ref().and_then(|b| b.get_entity(MemoryModuleType::AngryAt)),
        _ => None,
    });
    let nearest = match current {
        Some(c) => {
            let (dc, dn) = (
                entity_distance_sqr_to(server, eid, c),
                entity_distance_sqr_to(server, eid, new_target),
            );
            if dn < dc {
                new_target
            } else {
                c
            }
        }
        None => new_target,
    };
    if current != Some(nearest) {
        set_anger_target(server, eid, nearest);
    }
}

/// `PiglinAi.setAvoidTargetAndDontHuntForAWhile` (`PiglinAi`).
fn set_avoid_target_and_dont_hunt(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    // `PiglinAi.setAvoidTargetAndDontHuntForAWhile`'s duration samples —
    // the piglin's own `Entity.random` stream.
    let Some(rng_src) = server.entity_random(eid) else { return };
    let mut rng = crate::mobs::MobRng(rng_src);
    let ttl = uniform_int(&mut rng, RETREAT_DURATION.0, RETREAT_DURATION.1) as i64;
    let hunt = uniform_int(&mut rng, TIME_BETWEEN_HUNTS.0, TIME_BETWEEN_HUNTS.1) as i64;
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::AngryAt);
                brain.erase(MemoryModuleType::AttackTarget);
                brain.erase(MemoryModuleType::WalkTarget);
                brain.set_with_expiry(MemoryModuleType::AvoidTarget, MemoryValue::Entity(target), ttl);
                brain.set_with_expiry(MemoryModuleType::HuntedRecently, MemoryValue::Bool(true), hunt);
            }
        }
    }
}

/// `PiglinAi.hoglinsOutnumberPiglins` (`PiglinAi`).
fn hoglins_outnumber_piglins_server(server: &beichen_state::ServerState, eid: i32) -> bool {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(mob)) => {
            let brain = match &mob.ai.brain {
                Some(b) => b,
                None => return false,
            };
            hoglins_outnumber_piglins(brain)
        }
        _ => false,
    }
}

/// Adult piglins and piglin brutes around `eid` (`PiglinAi.getAdultPiglins`).
/// Starts from the brain's cached `NEARBY_ADULT_PIGLINS` /
/// `NEAREST_VISIBLE_ADULT_PIGLINS` memories and merges any live adult piglins
/// within `PLAYER_ANGER_RANGE` (16 blocks) so group aggro still fires when a
/// piglin is hit before its 20-tick sensor scan or by a lethal blow.
fn nearby_adult_piglins(server: &mut beichen_state::ServerState, eid: i32) -> Vec<i32> {
    let mut ids: Vec<i32> = match server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(mob)) => mob
            .ai
            .brain
            .as_ref()
            .and_then(|b| {
                match b
                    .get(MemoryModuleType::NearbyAdultPiglins)
                    .or_else(|| b.get(MemoryModuleType::NearestVisibleAdultPiglins))
                {
                    Some(MemoryValue::EntityList(list)) => Some(list.clone()),
                    _ => None,
                }
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let Some((level, origin)) = server.entity_of(eid).map(|e| (e.level, e.pos)) else {
        return ids;
    };
    let r = PLAYER_ANGER_RANGE;
    let lo = mc_data::math::Vec3::new(origin.x - r, origin.y - r, origin.z - r);
    let hi = mc_data::math::Vec3::new(origin.x + r, origin.y + r, origin.z + r);
    let mut candidates = Vec::new();
    crate::mobs::visit_store_mobs_in_box(server, level, lo, hi, |other| {
        if other != eid {
            candidates.push(other);
        }
    });
    for other in candidates {
        if ids.contains(&other) {
            continue;
        }
        let Some(e) = server.entity_of(other) else { continue };
        if e.removed
            || (e.pos.x - origin.x).abs() > r
            || (e.pos.y - origin.y).abs() > r
            || (e.pos.z - origin.z).abs() > r
        {
            continue;
        }
        let beichen_player::entity::store::EntData::Mob(m) = &e.data else { continue };
        if m.living.dead || m.living.health <= 0.0 || m.variant.is_baby() {
            continue;
        }
        if matches!(m.type_name(), "minecraft:piglin" | "minecraft:piglin_brute") {
            ids.push(other);
        }
    }
    ids
}

fn entity_pos_of(server: &beichen_state::ServerState, id: i32) -> Option<mc_data::math::Vec3> {
    if let Some(p) = server.players().players.get(&id) {
        return Some(p.pos);
    }
    server.entity_of(id).map(|e| e.pos)
}

fn entity_distance_sqr_to(server: &beichen_state::ServerState, a: i32, b: i32) -> f64 {
    let (Some(pa), Some(pb)) = (entity_pos_of(server, a), entity_pos_of(server, b)) else {
        return f64::MAX;
    };
    let dx = pa.x - pb.x;
    let dy = pa.y - pb.y;
    let dz = pa.z - pb.z;
    dx * dx + dy * dy + dz * dz
}

/// Server-side `Sensor.isEntityAttackableIgnoringLineOfSight` stand-in for
/// the anger paths (the full `TargetingConditions` run brain-side).
fn server_can_attack(server: &beichen_state::ServerState, eid: i32, target: i32) -> bool {
    if server.core().config.difficulty == "peaceful" {
        return false;
    }
    let target_alive = match server.entity_of(target) {
        Some(e) => match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => !m.living.dead && m.living.health > 0.0,
            _ => true,
        },
        None => server
            .players()
            .players
            .get(&target)
            .map(|p| crate::mobs::player_can_be_seen_as_enemy(p) && p.health > 0.0)
            .unwrap_or(false),
    };
    target_alive && server.entity_of(eid).is_some()
}

/// Put a piglin's brain into `Activity.IDLE` for a test (the state
/// `PiglinAi.initIdleActivity` reaches on the first idle pass).
pub fn force_idle_for_test(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.set_active_activity(Activity::Idle);
            }
        }
    }
}

/// `PiglinAi.isIdle` (`PiglinAi`) for a test.
pub fn piglin_is_idle_for_test(server: &beichen_state::ServerState, eid: i32) -> bool {
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => mob.ai.brain.as_ref().map(|b| b.is_active(Activity::Idle)),
            _ => None,
        })
        .unwrap_or(false)
}

/// `PiglinAi.angerNearbyPiglins` (`PiglinAi`).
///
/// Called from the block-break path (`Block.playerWillDestroy`,
/// `Block`, `onlyIfTheySeeThePlayer = false`) and every
/// container-open path (`ChestBlock`/`BarrelBlock`/`ShulkerBoxBlock`/
/// `EnderChestBlock`, `onlyIfTheySeeThePlayer = true`).
pub fn anger_nearby_piglins(server: &mut beichen_state::ServerState, player_id: i32, only_if_they_see_the_player: bool) {
    let Some(player) = server.players().players.get(&player_id) else { return };
    let level = player.level;
    let (px, py, pz) = (player.pos.x, player.pos.y, player.pos.z);
    let player_eye = (px, py + beichen_player::pose_eye_height(player.pose), pz);
    let ids: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:piglin"))
        .map(|e| e.eid)
        .collect();
    for piglin in ids {
        let (pos, is_idle) = match server.entity_of(piglin).map(|e| (&e.data, e.pos)) {
            Some((beichen_player::entity::store::EntData::Mob(mob), pos)) => {
                let idle = mob
                    .ai
                    .brain
                    .as_ref()
                    .map(|b| b.is_active(Activity::Idle))
                    .unwrap_or(false);
                (pos, idle)
            }
            _ => continue,
        };
        let dx = pos.x - px;
        let dy = pos.y - py;
        let dz = pos.z - pz;
        if dx * dx + dy * dy + dz * dz > PLAYER_ANGER_RANGE * PLAYER_ANGER_RANGE {
            continue;
        }
        if !is_idle {
            continue;
        }
        if only_if_they_see_the_player {
            // `BehaviorUtils.canSee(piglin, player)` — the sensor's visible
            // list holds the player.
            let sees = server.entity_of(piglin).is_some_and(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(mob) => mob
                    .ai
                    .brain
                    .as_ref()
                    .map(|b| match b.get(MemoryModuleType::NearestVisibleLivingEntities) {
                        Some(MemoryValue::NearestVisible(nv)) => nv.contains(player_id),
                        _ => false,
                    })
                    .unwrap_or(false),
                _ => false,
            });
            if !sees {
                continue;
            }
        }
        // `PiglinAi.angerNearbyPiglins` (`PiglinAi`).
        let universal = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::UNIVERSAL_ANGER);
        if universal {
            set_anger_target_to_nearest_targetable_player_if_found(server, piglin, player_id);
        } else {
            set_anger_target(server, piglin, player_id);
        }
    }
    let _ = player_eye;
}

/// The `Mob.aiStep` loot pass for a piglin — `Piglin.wantsToPickUp`
/// (`Piglin`).
pub fn wants_to_pick_up_mob(mob: &MobData, item: Item) -> bool {
    if !mob.can_pick_up_loot {
        return false;
    }
    let (is_baby, off) = match &mob.variant {
        MobVariant::Piglin { baby, .. } => (*baby, mob.living.equipment[SLOT_OFFHAND].item),
        _ => (false, mob.living.equipment[SLOT_OFFHAND].item),
    };
    let brain = match &mob.ai.brain {
        Some(b) => b,
        None => return false,
    };
    let stack = mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() };
    let has_space = match &mob.variant {
        MobVariant::Piglin { inventory, .. } => inventory.can_add_item(&stack),
        _ => return false,
    };
    wants_to_pickup(
        brain,
        is_baby,
        off,
        item,
        || crate::mobs::equipment::can_replace_current_item(mob, &stack),
        || has_space,
    )
}

/// `PiglinAi.putInInventory` (`PiglinAi`): add `stack` to the piglin's 8-slot
/// inventory and return the remainder (empty when everything fit).
fn put_in_inventory(
    server: &mut beichen_state::ServerState,
    eid: i32,
    stack: mc_protocol::item::ItemStack,
) -> mc_protocol::item::ItemStack {
    let Some(e) = server.entity_of_mut(eid) else { return stack };
    let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else { return stack };
    let MobVariant::Piglin { inventory, .. } = &mut mob.variant else { return stack };
    inventory.add_item(&stack)
}

/// `PiglinAi.pickUpItem` (`PiglinAi`) — server side. The item
/// entity has already passed the distance + `wantsToPickUp` gates.
pub fn pick_up_item(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32) {
    // Read the item stack (and its count).
    let Some((stack, count)) = server.entity_of(item_eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Item { stack, .. } => Some((stack.clone(), stack.count)),
        _ => None,
    }) else {
        return;
    };
    if stack.count <= 0 {
        return;
    }
    if !beichen_gameplay_world::entity_events::pickup_allowed(server, eid, item_eid) {
        return;
    }
    // `body.take(itemEntity, n)` + `removeOneItemFromItemEntity`.
    let is_nugget = stack.item == Item::from_name("minecraft:gold_nugget").unwrap_or(Item::AIR);
    let take_n = if is_nugget { count } else { 1 };
    let taken = mc_protocol::item::ItemStack { count: take_n, ..stack.clone() };
    let remaining = count - take_n;

    // `stopWalking(body)`.
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::WalkTarget);
            }
        }
    }
    // `Mob.pickUpItem` — `onItemPickup` runs before the shrink: the whole stack.
    let thrower = beichen_gameplay_world::advancements::item_thrower(server, item_eid);
    beichen_gameplay_world::advancements::item_picked_up(server, eid, &stack, thrower);
    // `body.take` → the item stack shrinks; `itemEntity.discard()` at 0.
    if remaining <= 0 {
        crate::entities::remove_entity_with_cause(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
    } else if let Some(e) = server.entity_of_mut(item_eid) {
        if let beichen_player::entity::store::EntData::Item { stack, .. } = &mut e.data {
            stack.count = remaining;
        }
    }

    // `if (isLovedItem(taken)) { erase TIME_TRYING; holdInOffhand; admireGoldItem }`
    if is_loved_item(taken.item) {
        // The dropped previous off-hand item is spawned after the entity
        // borrow ends (`spawn_item_entity` needs `&mut Server`).
        let mut drop_at: Option<(beichen_state::level::LevelId, mc_data::math::Vec3, mc_protocol::item::ItemStack)> = None;
        if let Some(e) = server.entity_of_mut(eid) {
            let feet = e.feet_pos();
            if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
                if let Some(brain) = &mut mob.ai.brain {
                    brain.erase(MemoryModuleType::TimeTryingToReachAdmireItem);
                    brain.set_with_expiry(
                        MemoryModuleType::AdmiringItem,
                        MemoryValue::Bool(true),
                        ADMIRE_DURATION,
                    );
                }
                // `holdInOffhand` — the previous off-hand item drops.
                let old = std::mem::replace(
                    &mut mob.living.equipment[SLOT_OFFHAND],
                    taken.clone(),
                );
                if !old.is_empty() {
                    drop_at = Some((e.level, feet, old));
                }
                // `Piglin.holdInOffHand` (`Piglin`): `setPersistenceRequired` unless the held
                // item is the bartering currency (`PiglinAi.BARTERING_ITEM`, the gold ingot, `PiglinAi`).
                mob.living.drop_chances[SLOT_OFFHAND] = 2.0;
                if !is_barter_currency(taken.item) {
                    mob.persistence_required = true;
                }
            }
        }
        if let Some((level, pos, old)) = drop_at {
            // `PiglinAi.holdInOffHand` → `body.spawnAtLocation(level, offhand)` (`PiglinAi`).
            let _ = crate::entities::spawn_at_location_offset(server, eid, level, pos, 0.0, old);
        }
        crate::mobs::broadcast_mob_equipment(server, eid);
    } else if is_food(taken.item) {
        // `eat(body)` — ATE_RECENTLY 200 ticks.
        if let Some(e) = server.entity_of_mut(eid) {
            if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
                if let Some(brain) = &mut mob.ai.brain {
                    brain.set_with_expiry(
                        MemoryModuleType::AteRecently,
                        MemoryValue::Bool(true),
                        EAT_COOLDOWN,
                    );
                }
                mob.living.health =
                    (mob.living.health + 1.0).min(mob.living.attributes.value_now("max_health") as f32);
            }
        }
    } else {
        // `body.equipItemIfPossible(level, taken)` (`PiglinAi`) — the
        // stack is already consumed, so the ungated equip arm runs
        // (`Mob.equipItemIfPossible`, `Mob`: `persistenceRequired = true`
        // on success). Viewers see the new piece
        // (`LivingEntity.handleEquipmentChanges`, `LivingEntity`).
        let equipped = crate::mobs::equipment::equip_taken_stack(server, eid, &taken) > 0;
        if equipped {
            crate::mobs::broadcast_mob_equipment(server, eid);
        } else {
            // `putInInventory(body, taken)` (`PiglinAi`): store in the 8-slot
            // inventory and throw only what does not fit.
            let overflow = put_in_inventory(server, eid, taken);
            if !overflow.is_empty() {
                throw_items_toward_random_pos(server, eid, vec![overflow]);
            }
        }
    }
}

/// `PiglinAi.stopHoldingOffHandItem` (`PiglinAi`) — the
/// `AiAction::PiglinStopHoldingOffHand` drain.
pub fn stop_holding_off_hand(server: &mut beichen_state::ServerState, eid: i32, bartering: bool) {
    let (item, is_adult) = match server.entity_of(eid) {
        Some(e) => match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => (
                mob.living.equipment[SLOT_OFFHAND].clone(),
                !mob.variant.is_baby(),
            ),
            _ => return,
        },
        None => return,
    };
    // `body.setItemInHand(OFF_HAND, EMPTY)`.
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            mob.living.equipment[SLOT_OFFHAND] = mc_loot::EMPTY_STACK;
        }
    }
    crate::mobs::broadcast_mob_equipment(server, eid);
    if item.is_empty() {
        return;
    }

    if is_adult {
        let barter_currency = is_barter_currency(item.item);
        if bartering && barter_currency {
            let items = get_barter_response_items(server, eid);
            throw_items(server, eid, items);
        } else if !barter_currency {
            // `equipItemIfPossible` / `putInInventory` (`PiglinAi`):
            // the admired stack goes back into gear when a slot takes it,
            // else into the 8-slot inventory (overflow thrown).
            let equipped = crate::mobs::equipment::equip_taken_stack(server, eid, &item) > 0;
            if equipped {
                crate::mobs::broadcast_mob_equipment(server, eid);
            } else {
                let overflow = put_in_inventory(server, eid, item);
                if !overflow.is_empty() {
                    throw_items_toward_random_pos(server, eid, vec![overflow]);
                }
            }
        }
    } else {
        // Baby (`PiglinAi`): `equipItemIfPossible` on the off-hand
        // stack first; on a miss the current main hand is pocketed when loved
        // (`putInInventory`) or thrown when not, then `holdInMainHand` equips
        // the off-hand stack (`Piglin.holdInMainHand`, `Piglin`:
        // guaranteed drop + `setPersistenceRequired`).
        if crate::mobs::equipment::equip_taken_stack(server, eid, &item) <= 0 {
            let main = match server.entity_of(eid).map(|e| &e.data) {
                Some(beichen_player::entity::store::EntData::Mob(mob)) => mob.living.equipment[SLOT_MAINHAND].clone(),
                _ => mc_loot::EMPTY_STACK,
            };
            if is_loved_item(main.item) {
                // `putInInventory`: store in the 8-slot inventory; only the
                // overflow is thrown.
                let overflow = put_in_inventory(server, eid, main);
                if !overflow.is_empty() {
                    throw_items_toward_random_pos(server, eid, vec![overflow]);
                }
            } else {
                throw_items(server, eid, vec![main]);
            }
            if let Some(e) = server.entity_of_mut(eid) {
                if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
                    mob.living.equipment[SLOT_MAINHAND] = item;
                    mob.living.drop_chances[SLOT_MAINHAND] = 2.0;
                    mob.persistence_required = true;
                }
            }
        }
        crate::mobs::broadcast_mob_equipment(server, eid);
    }
}

/// `PiglinAi.getBarterResponseItems` (`PiglinAi`).
fn get_barter_response_items(server: &mut beichen_state::ServerState, eid: i32) -> Vec<mc_protocol::item::ItemStack> {
    let loot_level = server.entity_level(eid);
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let sequence = tables.named_random_sequence("minecraft:gameplay/piglin_bartering");
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(loot_level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(loot_level, sequence.as_deref());
    let info = crate::mobs::mob_entity_info(server, eid);
    let ctx = mc_loot::LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        this_entity: info.as_ref(),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let drops = tables.named_table_drops_with_enchantments(
        "minecraft:gameplay/piglin_bartering",
        &ctx,
        &enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(loot_level, stream);
    drops
}

/// `PiglinAi.throwItems` (`PiglinAi`, 26.3): toward the nearest
/// visible player when known, else a random nearby position.
fn throw_items(server: &mut beichen_state::ServerState, eid: i32, items: Vec<mc_protocol::item::ItemStack>) {
    throw_items_impl(server, eid, items, true);
}

/// `PiglinAi.putInInventory`'s overflow path (`PiglinAi` →
/// `throwItemsTowardRandomPos`, `PiglinAi`): always a random
/// nearby position — unlike [`throw_items`] it does NOT aim at the nearest
/// visible player.
fn throw_items_toward_random_pos(server: &mut beichen_state::ServerState, eid: i32, items: Vec<mc_protocol::item::ItemStack>) {
    throw_items_impl(server, eid, items, false);
}

fn throw_items_impl(server: &mut beichen_state::ServerState, eid: i32, items: Vec<mc_protocol::item::ItemStack>, toward_player: bool) {
    if items.is_empty() {
        return;
    }
    let target = if toward_player { nearest_visible_player(server, eid) } else { None };
    let (level, pos, eye) = match server.entity_of(eid) {
        Some(e) => {
            let (_, h) = match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => m.dims(),
                _ => (0.6, 1.95),
            };
            (e.level, e.pos, e.pos.y - h as f64 / 2.0 + h as f64 * 0.85)
        }
        None => return,
    };
    let target_pos = match target {
        Some((px, py, pz)) => mc_data::math::Vec3::new(px, py + 1.0, pz),
        None => {
            // `BehaviorUtils.throwItem`'s fallback scatter — the piglin's
            // own `Entity.random` stream.
            let Some(rng_src) = server.entity_random(eid) else { return };
            let mut rng = crate::mobs::MobRng(rng_src);
            let dx = (rng.next_float() as f64 - 0.5) * 4.0;
            let dz = (rng.next_float() as f64 - 0.5) * 4.0;
            mc_data::math::Vec3::new(pos.x + dx, pos.y + 1.0, pos.z + dz)
        }
    };
    // `BehaviorUtils.throwItem`: velocity = normalize(target - thrower) * 0.3
    // per axis; hand origin = eye - 0.3.
    let origin = mc_data::math::Vec3::new(pos.x, eye - 0.3, pos.z);
    // `body.swing(InteractionHand.OFF_HAND, SwingAnimation.DEFAULT)`
    // (`PiglinAi`, 26.3) → `LivingEntity.swing`'s tracker
    // broadcast, gated by `swingState.startIfAble` (`LivingEntity`).
    crate::mobs::swing_animation_packet(
        server,
        eid,
        1,
        (
            mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_WHACK,
            mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_DEFAULT_DURATION,
        ),
    );
    for stack in items {
        if stack.count <= 0 {
            continue;
        }
        if !beichen_gameplay_world::entity_events::allowed(server,
            beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &stack })
        {
            continue;
        }
        let dx = target_pos.x - origin.x;
        let dy = target_pos.y - origin.y;
        let dz = target_pos.z - origin.z;
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let vel = if len < 1.0e-5 {
            mc_data::math::Vec3::new(0.0, 0.0, 0.0)
        } else {
            mc_data::math::Vec3::new(dx / len * 0.3, dy / len * 0.3, dz / len * 0.3)
        };
        // `BehaviorUtils.throwItem` (`BehaviorUtils`): the 5-arg `ItemEntity` at the hand, its velocity
        // overwritten, `setThrower(body)`, `setDefaultPickUpDelay()` (10, `ItemEntity`).
        if let Some(item_eid) =
            crate::entities::spawn_item_entity_overwritten(server, level, origin, vel, stack, 10)
        {
            let thrower = server.entity_of(eid).map(|e| e.uuid);
            if let Some(item) = server.entity_of_mut(item_eid) {
                if let beichen_player::entity::store::EntData::Item { thrower: t, .. } = &mut item.data {
                    *t = thrower;
                }
            }
        }
    }
}

/// The nearest visible player's feet position (`PiglinAi.throwItems`'s
/// `NEAREST_VISIBLE_PLAYER`).
fn nearest_visible_player(server: &beichen_state::ServerState, eid: i32) -> Option<(f64, f64, f64)> {
    let visible = server.entity_of(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => mob.ai.brain.as_ref().and_then(|b| {
            match b.get(MemoryModuleType::NearestVisiblePlayer) {
                Some(MemoryValue::Entity(id)) => Some(*id),
                _ => None,
            }
        }),
        _ => None,
    })?;
    server.players().players.get(&visible).map(|p| (p.pos.x, p.pos.y, p.pos.z))
}

/// `Piglin.setChargingCrossbow` — metadata 18.
pub fn set_charging_crossbow(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Piglin { charging_crossbow, .. } = &mut mob.variant else { return };
    if *charging_crossbow == value {
        return;
    }
    *charging_crossbow = value;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        18,
        mc_protocol::metadata::EntityDataValue::Boolean(value),
    ));
}

/// `Piglin.setDancing` — metadata 19.
pub fn set_dancing(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Piglin { dancing, .. } = &mut mob.variant else { return };
    if *dancing == value {
        return;
    }
    *dancing = value;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        19,
        mc_protocol::metadata::EntityDataValue::Boolean(value),
    ));
}

/// Level zombification attribute for the piglin/hoglin conversion
/// (`EnvironmentAttributes.PIGLINS_ZOMBIFY`, default true): the dimension layer sets it per
/// dimension type, the nether to false (`DimensionSpec::piglins_zombify`).
pub fn piglins_zombify(server: &beichen_state::ServerState, level: LevelId) -> bool {
    server.level(level).spec.piglins_zombify
}

/// `Piglin.mobInteract` → `PiglinAi.mobInteract` (`Piglin`,
/// `PiglinAi`): an adult, non-admiring piglin takes one barter
/// currency item out of the player's hand, holds it in the off hand and
/// starts admiring. The barter loot is thrown later, when the admire
/// `OneShot` fires with `bartering = true`
/// (`StopHoldingItemIfNoLongerAdmiring` → `PiglinAi`).
pub fn mob_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
) -> crate::mobs::interact::InteractionResult {
    use crate::mobs::interact::{self, InteractionResult};
    let held = interact::held_stack(server, player_id, hand);
    if !can_admire(server, eid, held.item) {
        return InteractionResult::Pass;
    }
    // `playerHeldItemStack.consumeAndReturn(1, player)`.
    interact::use_player_item(server, player_id, hand);
    let taken = mc_protocol::item::ItemStack {
        item: held.item,
        count: 1,
        patch: held.patch.clone(),
    };
    hold_in_off_hand(server, eid, taken);
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.set_with_expiry(
                    MemoryModuleType::AdmiringItem,
                    MemoryValue::Bool(true),
                    ADMIRE_DURATION,
                );
                // `stopWalking(body)` (`PiglinAi`).
                brain.erase(MemoryModuleType::WalkTarget);
            }
        }
    }
    InteractionResult::Success
}

/// `PiglinAi.canAdmire` (`PiglinAi`): not admiring-disabled,
/// not already admiring, adult, and the player holds a barter currency.
fn can_admire(server: &beichen_state::ServerState, eid: i32, item: Item) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return false };
    if mob.variant.is_baby() || item.0 == 0 || !is_barter_currency(item) {
        return false;
    }
    let flag = |ty: MemoryModuleType| {
        mob.ai
            .brain
            .as_ref()
            .and_then(|b| b.get(ty))
            .map(|v| matches!(v, MemoryValue::Bool(true)))
            .unwrap_or(false)
    };
    !flag(MemoryModuleType::AdmiringDisabled) && !flag(MemoryModuleType::AdmiringItem)
}

/// `PiglinAi.holdInOffHand` (`PiglinAi`): the previous off-hand
/// stack drops back at the piglin's feet.
fn hold_in_off_hand(server: &mut beichen_state::ServerState, eid: i32, stack: mc_protocol::item::ItemStack) {
    let mut drop_at = None;
    if let Some(e) = server.entity_of_mut(eid) {
        let feet = e.feet_pos();
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            // `Piglin.holdInOffHand` (`Piglin`): `setItemSlotAndDropWhenKilled(OFFHAND, stack)`
            // (`Mob`), then `setPersistenceRequired` unless the item is the bartering currency.
            let barter = is_barter_currency(stack.item);
            let old = std::mem::replace(&mut mob.living.equipment[SLOT_OFFHAND], stack);
            mob.living.drop_chances[SLOT_OFFHAND] = 2.0;
            if !barter {
                mob.persistence_required = true;
            }
            if !old.is_empty() {
                drop_at = Some((e.level, feet, old));
            }
        }
    }
    if let Some((level, feet, old)) = drop_at {
        // `PiglinAi.holdInOffHand` → `body.spawnAtLocation(level, offhand)` (`PiglinAi`).
        let _ = crate::entities::spawn_at_location_offset(server, eid, level, feet, 0.0, old);
    }
    crate::mobs::broadcast_mob_equipment(server, eid);
}

#[cfg(test)]
mod pickup_rule_tests {
    use super::*;

    fn item(name: &str) -> Item {
        Item::from_name(name).unwrap_or_else(|| panic!("{name}"))
    }

    fn adult_with(main_hand: &str) -> mc_ai::world::PathMob {
        let mut mob = mc_ai::world::PathMob::default();
        mob.main_hand = if main_hand.is_empty() { Item::AIR } else { item(main_hand) };
        mob
    }

    #[test]
    fn armed_piglin_ignores_random_blocks() {
        let brain = Brain::default();
        for held in ["minecraft:crossbow", "minecraft:golden_sword"] {
            let mob = adult_with(held);
            for junk in ["minecraft:dirt", "minecraft:cobblestone", "minecraft:rotten_flesh", "minecraft:stone_sword"] {
                let junk = item(junk);
                assert!(
                    !wants_to_pickup(
                        &brain,
                        false,
                        Item::AIR,
                        junk,
                        || sensor_can_replace_current_item(&mob, junk),
                        || true
                    ),
                    "a piglin holding {held} must not hoard {junk:?}"
                );
            }
        }
    }

    #[test]
    fn gold_and_food_follow_their_own_arms() {
        let brain = Brain::default();
        let mob = adult_with("minecraft:crossbow");
        let never = || panic!("canReplaceCurrentItem is not asked for gold or food");
        assert!(wants_to_pickup(&brain, false, Item::AIR, item("minecraft:gold_ingot"), never, || true));
        assert!(wants_to_pickup(&brain, false, Item::AIR, item("minecraft:gold_nugget"), never, || true));
        assert!(wants_to_pickup(&brain, false, Item::AIR, item("minecraft:golden_helmet"), never, || true));
        assert!(wants_to_pickup(&brain, false, Item::AIR, item("minecraft:porkchop"), never, || true));
        // Holding a loved item in the off hand blocks more currency.
        assert!(!wants_to_pickup(
            &brain,
            false,
            item("minecraft:gold_ingot"),
            item("minecraft:gold_ingot"),
            never,
            || true
        ));
        let _ = mob;
    }

    #[test]
    fn a_full_inventory_blocks_non_currency_pickups() {
        let brain = Brain::default();
        let never = || panic!("canReplaceCurrentItem is not asked for gold or food");
        assert!(!wants_to_pickup(&brain, false, Item::AIR, item("minecraft:gold_nugget"), never, || false));
        assert!(!wants_to_pickup(&brain, false, Item::AIR, item("minecraft:porkchop"), never, || false));
        assert!(!wants_to_pickup(&brain, false, Item::AIR, item("minecraft:golden_helmet"), never, || false));
        // The bartering currency still goes to the off hand with a full inventory.
        assert!(wants_to_pickup(&brain, false, Item::AIR, item("minecraft:gold_ingot"), never, || false));
    }

    #[test]
    fn empty_slot_or_preferred_weapon_is_accepted() {
        let brain = Brain::default();
        let bare = adult_with("");
        let crossbow = item("minecraft:crossbow");
        assert!(wants_to_pickup(
            &brain,
            false,
            Item::AIR,
            crossbow,
            || sensor_can_replace_current_item(&bare, crossbow),
            || true
        ));
        // A wanted crossbow beats a held non-wanted stone sword.
        let armed = adult_with("minecraft:stone_sword");
        assert!(sensor_can_replace_current_item(&armed, crossbow));
        // A baby has no preferred weapon.
        assert!(!piglin_wants_as_equipment(true, crossbow));
        assert!(piglin_wants_as_equipment(false, crossbow));
    }

    #[test]
    fn repellents_are_never_picked_up() {
        let brain = Brain::default();
        let bare = adult_with("");
        let torch = item("minecraft:soul_torch");
        assert!(!wants_to_pickup(
            &brain,
            false,
            Item::AIR,
            torch,
            || sensor_can_replace_current_item(&bare, torch),
            || true
        ));
    }
}
