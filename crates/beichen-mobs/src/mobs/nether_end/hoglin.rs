//! Hoglin family — `Hoglin`, `HoglinAi`, `HoglinBase`,
//! `Zoglin` (26.1.2).
//!
//! Brain-driven family: [`make_brain`] builds the vanilla
//! `Brain.Provider` tables (sensors + activities) and the shared
//! runtime ticks them from `customServerAiStep`
//! (`Hoglin.customServerAiStep` → `brain.tick(level, this)` →
//! `HoglinAi.updateActivity(this)`, then the 300-tick overworld
//! conversion countdown; `Zoglin.customServerAiStep` →
//! `brain.tick` → `Zoglin.updateActivity`).
//!
//! Server-side hooks (called from `mobs/mod.rs`):
//! - [`custom_server_ai_step`] — `updateActivity` + the hoglin
//!   conversion (`Hoglin.customServerAiStep`, `Hoglin`);
//! - [`on_melee_hit`] — `Hoglin.doHurtTarget` / `Zoglin.doHurtTarget`
//!   extras (attack animation + `HoglinAi.onHitTarget` +
//!   `HoglinBase.throwTarget`);
//! - [`on_hurt`] — `Hoglin.hurtServer` → `HoglinAi.wasHurtBy`
//!   (`Hoglin`), `Zoglin.hurtServer` retaliation
//!   (`Zoglin`).

use mc_ai::brain::{
    become_passive_if_memory_present, baby_follow_adult, do_nothing, erase_memory_if,
    is_entity_attackable, look_at_target_sink, melee_attack, move_to_target_sink,
    random_stroll, set_walk_target_away_from_entity, set_walk_target_away_from_pos,
    set_walk_target_from_attack_target, set_walk_target_from_look_target,
    start_attacking, stop_attacking_if_target_invalid, never_invalid, uniform_int,
    Activity, Brain, MemoryModuleType, MemoryStatus, MemoryValue, RunOne,
    SetEntityLookTargetSometimes, TriggerIf,
};
use mc_ai::brain_sensing::{
    AdultSensorAnyType, HoglinSpecificSensor, NearestLivingEntitySensor, PlayerSensor,
};
use mc_ai::{AiAction, MobWorld, PathMob, RandomSource};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_state::misc_state::SoundSource;

// ---- HoglinAi constants (`HoglinAi`) ------------------------

/// `RETREAT_DURATION = TimeUtil.rangeOfSeconds(5, 20)` →
/// 100..=400 ticks (`HoglinAi`).
const RETREAT_DURATION: (i32, i32) = (100, 400);
/// `ATTACK_DURATION` (`HoglinAi`) — the shared attack-target
/// expiry (`setAttackTarget`, `HoglinAi`).
const ATTACK_DURATION: i64 = 200;
/// `DESIRED_DISTANCE_FROM_PIGLIN_WHEN_IDLING` (`HoglinAi`).
const DESIRED_DISTANCE_FROM_PIGLIN_WHEN_IDLING: i32 = 8;
/// `DESIRED_DISTANCE_FROM_PIGLIN_WHEN_RETREATING` (`HoglinAi`).
const DESIRED_DISTANCE_FROM_PIGLIN_WHEN_RETREATING: i32 = 15;
/// `ATTACK_INTERVAL` — adult `MeleeAttack` (`HoglinAi`).
const ATTACK_INTERVAL: i32 = 40;
/// `BABY_ATTACK_INTERVAL` — baby `MeleeAttack` (`HoglinAi`).
const BABY_ATTACK_INTERVAL: i32 = 15;
/// `REPELLENT_PACIFY_TIME` (`HoglinAi`) —
/// `BecomePassiveIfMemoryPresent`'s pacify duration.
const REPELLENT_PACIFY_TIME: i32 = 200;
/// `ADULT_FOLLOW_RANGE = UniformInt.of(5, 16)` (`HoglinAi`) —
/// `BabyFollowAdult`'s follow-distance bounds.
const ADULT_FOLLOW_RANGE: (i32, i32) = (5, 16);
/// `SPEED_MULTIPLIER_WHEN_AVOIDING_REPELLENT` (`HoglinAi`).
const SPEED_MULTIPLIER_WHEN_AVOIDING_REPELLENT: f32 = 1.0;
/// `SPEED_MULTIPLIER_WHEN_RETREATING` (`HoglinAi`).
const SPEED_MULTIPLIER_WHEN_RETREATING: f32 = 1.3;
/// `SPEED_MULTIPLIER_WHEN_MAKING_LOVE` (`HoglinAi`).
const SPEED_MULTIPLIER_WHEN_MAKING_LOVE: f32 = 0.6;
/// `SPEED_MULTIPLIER_WHEN_IDLING` (`HoglinAi`).
const SPEED_MULTIPLIER_WHEN_IDLING: f32 = 0.4;
/// `SPEED_MULTIPLIER_WHEN_FOLLOWING_ADULT` (`HoglinAi`).
const SPEED_MULTIPLIER_WHEN_FOLLOWING_ADULT: f32 = 0.6;
/// `SetEntityLookTargetSometimes`'s interval
/// (`UniformInt.of(30, 60)`, `HoglinAi`).
const LOOK_INTERVAL: (i32, i32) = (30, 60);
/// `SetEntityLookTargetSometimes`'s max distance (`HoglinAi`).
const MAX_LOOK_DIST: f32 = 8.0;
/// `HoglinBase.ATTACK_ANIMATION_DURATION` (`HoglinBase`).
const ATTACK_ANIMATION_DURATION: i32 = 10;
/// `Hoglin.CONVERSION_TIME` (`Hoglin`).
const CONVERSION_TIME: i32 = 300;
/// `Hoglin.finishConversion`'s nausea duration
/// (`Hoglin`).
const CONVERSION_NAUSEA_TICKS: i32 = 200;

// ---- type helpers -------------------------------------------------------

/// `Hoglin.isAdult()` (`Hoglin`) — `!isBaby()`; a
/// hoglin is an `AgeableMob`, so the baby state is `mob.age < 0`
/// (`AgeableMob.getAge`). Brain-side form (`BrainBodyPred`).
fn hoglin_is_adult(
    _brain: &Brain,
    mob: &PathMob,
    _world: &dyn MobWorld,
) -> bool {
    !mob.is_baby
}

/// `AgeableMob.isBaby()` — `mob.age < 0` (the shared body keeps the
/// `PathMob.is_baby` snapshot in sync every tick,
/// `mobs/mod.rs::sync_mob_body`). Brain-side form (`BrainBodyPred`).
fn hoglin_is_baby(
    _brain: &Brain,
    mob: &PathMob,
    _world: &dyn MobWorld,
) -> bool {
    mob.is_baby
}

/// `Zoglin.isAdult()` (`Zoglin`) — `!isBaby()`, the
/// synched `DATA_BABY_ID` flag. Brain-side form (`BrainBodyPred`).
fn zoglin_is_adult(
    _brain: &Brain,
    mob: &PathMob,
    _world: &dyn MobWorld,
) -> bool {
    !mob.is_baby
}

/// `Zoglin.isBaby()` (`Zoglin`). Brain-side form
/// (`BrainBodyPred`).
fn zoglin_is_baby(
    _brain: &Brain,
    mob: &PathMob,
    _world: &dyn MobWorld,
) -> bool {
    mob.is_baby
}

/// `Hoglin.isBaby()` / `Zoglin.isBaby()` server-side
/// (`mobs::mob_is_baby` — `AgeableMob.getAge() < 0` for the
/// ageable hoglin, the synched flag for the zoglin).
fn is_baby(mob: &MobData) -> bool {
    crate::mobs::mob_is_baby(mob)
}

/// `Hoglin.isConverting()` (`Hoglin`): not immune,
/// not `NoAI`, and the level's `PIGLINS_ZOMBIFY` attribute at the
/// position (the caller passes the environment-attribute value; only
/// the nether's `dimension_type` overrides it to false —
/// `piglin::piglins_zombify`).
fn is_converting(mob: &MobData, zombify: bool) -> bool {
    let immune = match &mob.variant {
        MobVariant::Hoglin {
            immune_to_zombification,
            ..
        } => *immune_to_zombification,
        _ => true,
    };
    !immune && !mob.no_ai && zombify
}

// ---- brain construction -------------------------------------------------

/// `Hoglin.BRAIN_PROVIDER` (`Hoglin`) +
/// `HoglinAi.getActivities` (`HoglinAi`);
/// `Zoglin.BRAIN_PROVIDER` (`Zoglin`) +
/// `Zoglin.getActivities` (`Zoglin`).
pub fn make_brain(name: &str, mob: &mut MobData) {
    let mut brain = Brain::new();
    match name {
        "minecraft:zoglin" => {
            // `Zoglin.BRAIN_PROVIDER` — `NearestLivingEntitiesSensor`,
            // `NearestPlayersSensor` (`Zoglin`).
            brain.add_sensor(Box::new(NearestLivingEntitySensor));
            brain.add_sensor(Box::new(PlayerSensor));
            add_zoglin_activities(&mut brain);
        }
        _ => {
            // `Hoglin.BRAIN_PROVIDER` — `NEAREST_LIVING_ENTITIES`,
            // `NEAREST_PLAYERS`, `NEAREST_ADULT`, `HOGLIN_SPECIFIC`
            // (`Hoglin`).
            brain.add_sensor(Box::new(NearestLivingEntitySensor));
            brain.add_sensor(Box::new(PlayerSensor));
            brain.add_sensor(Box::new(AdultSensorAnyType));
            brain.add_sensor(Box::new(HoglinSpecificSensor));
            add_hoglin_activities(&mut brain);
        }
    }
    mob.ai.brain = Some(brain);
}

/// `HoglinAi.getActivities` (`HoglinAi`):
/// CORE, IDLE, FIGHT, AVOID.
fn add_hoglin_activities(brain: &mut Brain) {
    // CORE — `initCoreActivity` (`HoglinAi`).
    brain.add_activity_data(
        Activity::Core,
        0,
        vec![
            Box::new(look_at_target_sink(45, 90)),
            move_to_target_sink(150, 250),
        ],
        vec![],
        vec![],
    );

    // IDLE — `initIdleActivity` (`HoglinAi`).
    brain.add_activity_data(
        Activity::Idle,
        10,
        vec![
            Box::new(become_passive_if_memory_present(
                MemoryModuleType::NearestRepellent,
                REPELLENT_PACIFY_TIME,
            )),
            Box::new(mc_ai::brain::AnimalMakeLove::new(
                "minecraft:hoglin",
                SPEED_MULTIPLIER_WHEN_MAKING_LOVE,
                2,
            )),
            Box::new(set_walk_target_away_from_pos(
                MemoryModuleType::NearestRepellent,
                SPEED_MULTIPLIER_WHEN_AVOIDING_REPELLENT,
                DESIRED_DISTANCE_FROM_PIGLIN_WHEN_IDLING,
                true,
            )),
            Box::new(start_attacking(find_nearest_valid_attack_target)),
            Box::new(TriggerIf::new(
                hoglin_is_adult,
                Box::new(set_walk_target_away_from_entity(
                    MemoryModuleType::NearestVisibleAdultPiglin,
                    SPEED_MULTIPLIER_WHEN_IDLING,
                    DESIRED_DISTANCE_FROM_PIGLIN_WHEN_IDLING,
                    false,
                )),
            )),
            Box::new(SetEntityLookTargetSometimes::new(
                MAX_LOOK_DIST,
                LOOK_INTERVAL.0,
                LOOK_INTERVAL.1,
            )),
            Box::new(baby_follow_adult(
                ADULT_FOLLOW_RANGE.0,
                ADULT_FOLLOW_RANGE.1,
                SPEED_MULTIPLIER_WHEN_FOLLOWING_ADULT,
            )),
            Box::new(idle_movement_behaviors()),
        ],
        vec![],
        vec![],
    );

    // FIGHT — `initFightActivity` (`HoglinAi`), required
    // `ATTACK_TARGET`.
    brain.add_activity_data(
        Activity::Fight,
        10,
        vec![
            Box::new(become_passive_if_memory_present(
                MemoryModuleType::NearestRepellent,
                REPELLENT_PACIFY_TIME,
            )),
            Box::new(mc_ai::brain::AnimalMakeLove::new(
                "minecraft:hoglin",
                SPEED_MULTIPLIER_WHEN_MAKING_LOVE,
                2,
            )),
            Box::new(set_walk_target_from_attack_target(1.0)),
            Box::new(TriggerIf::new(
                hoglin_is_adult,
                Box::new(melee_attack(ATTACK_INTERVAL)),
            )),
            Box::new(TriggerIf::new(
                hoglin_is_baby,
                Box::new(melee_attack(BABY_ATTACK_INTERVAL)),
            )),
            Box::new(stop_attacking_if_target_invalid(never_invalid)),
            Box::new(erase_memory_if(hoglin_is_breeding, MemoryModuleType::AttackTarget)),
        ],
        vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
        vec![],
    );

    // AVOID — `initRetreatActivity` (`HoglinAi`),
    // required `AVOID_TARGET`.
    brain.add_activity_data(
        Activity::Avoid,
        10,
        vec![
            Box::new(set_walk_target_away_from_entity(
                MemoryModuleType::AvoidTarget,
                SPEED_MULTIPLIER_WHEN_RETREATING,
                DESIRED_DISTANCE_FROM_PIGLIN_WHEN_RETREATING,
                false,
            )),
            Box::new(idle_movement_behaviors()),
            Box::new(SetEntityLookTargetSometimes::new(
                MAX_LOOK_DIST,
                LOOK_INTERVAL.0,
                LOOK_INTERVAL.1,
            )),
            Box::new(erase_memory_if(hoglin_wants_to_stop_fleeing, MemoryModuleType::AvoidTarget)),
        ],
        vec![(MemoryModuleType::AvoidTarget, MemoryStatus::ValuePresent)],
        vec![],
    );
}

/// `Zoglin.getActivities` (`Zoglin`): CORE, IDLE, FIGHT.
fn add_zoglin_activities(brain: &mut Brain) {
    // CORE — `initCoreActivity` (`Zoglin`).
    brain.add_activity_data(
        Activity::Core,
        0,
        vec![
            Box::new(look_at_target_sink(45, 90)),
            move_to_target_sink(150, 250),
        ],
        vec![],
        vec![],
    );

    // IDLE — `initIdleActivity` (`Zoglin`).
    brain.add_activity_data(
        Activity::Idle,
        10,
        vec![
            Box::new(start_attacking(find_nearest_valid_attack_target_zoglin)),
            Box::new(SetEntityLookTargetSometimes::new(
                MAX_LOOK_DIST,
                LOOK_INTERVAL.0,
                LOOK_INTERVAL.1,
            )),
            Box::new(idle_movement_behaviors()),
        ],
        vec![],
        vec![],
    );

    // FIGHT — `initFightActivity` (`Zoglin`), required
    // `ATTACK_TARGET`.
    brain.add_activity_data(
        Activity::Fight,
        10,
        vec![
            Box::new(set_walk_target_from_attack_target(1.0)),
            Box::new(TriggerIf::new(
                zoglin_is_adult,
                Box::new(melee_attack(ATTACK_INTERVAL)),
            )),
            Box::new(TriggerIf::new(
                zoglin_is_baby,
                Box::new(melee_attack(BABY_ATTACK_INTERVAL)),
            )),
            Box::new(stop_attacking_if_target_invalid(never_invalid)),
        ],
        vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
        vec![],
    );
}

/// `HoglinAi.createIdleMovementBehaviors` (`HoglinAi`) —
/// shared by the IDLE and AVOID activities.
fn idle_movement_behaviors() -> RunOne {
    RunOne::new(vec![
        (Box::new(random_stroll(SPEED_MULTIPLIER_WHEN_IDLING)), 2),
        (
            Box::new(set_walk_target_from_look_target(
                SPEED_MULTIPLIER_WHEN_IDLING,
                3,
            )),
            2,
        ),
        (Box::new(do_nothing(30, 60)), 1),
    ])
}

// ---- predicates (`BehaviorBuilder.triggerIf` / `EraseMemoryIf`) ------

/// `HoglinAi.isBreeding` (`HoglinAi`): the
/// `BREED_TARGET` memory is present.
fn hoglin_is_breeding(
    brain: &Brain,
    _mob: &PathMob,
    _world: &dyn MobWorld,
) -> bool {
    brain.has_memory(MemoryModuleType::BreedTarget)
}

/// `HoglinAi.wantsToStopFleeing` (`HoglinAi`): an
/// adult that does not have piglins outnumbering the hoglins.
fn hoglin_wants_to_stop_fleeing(
    brain: &Brain,
    mob: &PathMob,
    _world: &dyn MobWorld,
) -> bool {
    !mob.is_baby && !piglins_outnumber_hoglins(brain, mob)
}

/// `HoglinAi.piglinsOutnumberHoglins` (`HoglinAi`).
/// Babies never outnumber (`false`); adults compare the visible
/// adult counts (the hoglin itself counts as one of the hoglins).
fn piglins_outnumber_hoglins(brain: &Brain, mob: &PathMob) -> bool {
    if mob.is_baby {
        return false;
    }
    let piglin_count = match brain.get(MemoryModuleType::VisibleAdultPiglinCount) {
        Some(MemoryValue::Int(n)) => *n,
        _ => 0,
    };
    let hoglin_count = match brain.get(MemoryModuleType::VisibleAdultHoglinCount) {
        Some(MemoryValue::Int(n)) => *n + 1,
        _ => 1,
    };
    piglin_count > hoglin_count
}

// ---- target finders -----------------------------------------------------

/// `HoglinAi.findNearestValidAttackTarget` (`HoglinAi`):
/// the nearest visible attackable player, unless pacified or
/// breeding.
fn find_nearest_valid_attack_target(
    brain: &Brain,
    mob: &PathMob,
    world: &dyn MobWorld,
) -> Option<i32> {
    if is_pacified(brain) || hoglin_is_breeding(brain, mob, world) {
        return None;
    }
    brain.get_entity(MemoryModuleType::NearestVisibleAttackablePlayer)
}

/// `Zoglin.findNearestValidAttackTarget` (`Zoglin`):
/// the closest visible living entity that is neither a zoglin nor a
/// creeper and is attackable.
fn find_nearest_valid_attack_target_zoglin(
    brain: &Brain,
    mob: &PathMob,
    world: &dyn MobWorld,
) -> Option<i32> {
    let visible = match brain.get(MemoryModuleType::NearestVisibleLivingEntities) {
        Some(MemoryValue::NearestVisible(nv)) => nv.clone(),
        _ => return None,
    };
    visible
        .find_closest(world, |e| {
            e.type_name != "minecraft:zoglin"
                && e.type_name != "minecraft:creeper"
                && is_entity_attackable(world, brain, mob, &e)
        })
        .map(|e| e.id)
}

/// `HoglinAi.isPacified` (`HoglinAi`).
fn is_pacified(brain: &Brain) -> bool {
    brain.has_memory(MemoryModuleType::Pacified)
}

// ---- server hooks -------------------------------------------------------

/// `Hoglin.customServerAiStep` (`Hoglin`) /
/// `Zoglin.customServerAiStep` (`Zoglin`).
///
/// The brain itself already ticked in `MobAi::server_ai_step`
/// (`Brain.tick` = `customServerAiStep`'s `this.getBrain().tick`),
/// so this runs `updateActivity` and the conversion countdown, then
/// decrements the attack-animation countdown. Vanilla decrements it
/// in `aiStep` (`Hoglin`, `Zoglin`),
/// which runs *before* `customServerAiStep` — the port's shared
/// `aiStep` owns no per-type hook, so the decrement happens here,
/// one call later within the same tick; the observable behavior
/// (10-tick animation window) is unchanged.
pub fn custom_server_ai_step(
    mob: &mut MobData,
    actions: &mut Vec<AiAction>,
    zombify: bool,
    game_time: i64,
    rng: &mut dyn RandomSource,
) {
    let zombified = mob.type_name() == "minecraft:zoglin";
    let mut convert = false;

    // The hoglin conversion countdown runs *after* `updateActivity`
    // in vanilla (`Hoglin.customServerAiStep` order: brain tick →
    // `updateActivity` → countdown, `Hoglin`).
    let converting = is_converting(mob, zombify);
    if !zombified {
        if let MobVariant::Hoglin {
            time_in_overworld, ..
        } = &mut mob.variant
        {
            if converting {
                *time_in_overworld += 1;
                if *time_in_overworld > CONVERSION_TIME {
                    convert = true;
                }
            } else {
                *time_in_overworld = 0;
            }
        }
    }

    // `HoglinAi.updateActivity` / `Zoglin.updateActivity`.
    if zombified {
        update_activity_zoglin(mob, actions, game_time, rng);
    } else {
        update_activity_hoglin(mob, actions, converting);
    }

    if convert {
        // `Hoglin.finishConversion` (`Hoglin`):
        // `convertTo(ZOGLIN, ConversionParams.single(this, true,
        // false), zoglin -> addEffect(NAUSEA, 200))` — the
        // `HOGLIN_CONVERTED_TO_ZOMBIFIED` sound is played before the
        // conversion (`Hoglin`); the server drains the
        // actions in order, so the sound lands first.
        actions.push(AiAction::MobSound {
            name: "minecraft:entity.hoglin.converted_to_zombified",
            volume: 1.0,
            pitch: 1.0,
        });
        actions.push(AiAction::ConvertTo {
            name: "minecraft:zoglin",
            keep_equipment: true,
            // `ConversionParams.single(this, true, false)` (`Hoglin`): the loot flag is not preserved.
            preserve_can_pick_up_loot: false,
            nausea_ticks: CONVERSION_NAUSEA_TICKS,
        });
        return;
    }

    // `aiStep`'s `attackAnimationRemainingTicks--` (`Hoglin`,
    // `Zoglin`) — see the doc note above.
    if mob.ai.state.hoglin_attack_ticks > 0 {
        mob.ai.state.hoglin_attack_ticks -= 1;
    }
}

/// `HoglinAi.updateActivity` (`HoglinAi`).
fn update_activity_hoglin(
    mob: &mut MobData,
    actions: &mut Vec<AiAction>,
    converting: bool,
) {
    let Some(brain) = &mut mob.ai.brain else { return };
    let old = brain.get_active_non_core_activity();
    brain.set_active_activity_to_first_valid(&[Activity::Fight, Activity::Avoid, Activity::Idle]);
    let new = brain.get_active_non_core_activity();
    if old != new {
        // `getSoundForCurrentActivity` → `getSoundForActivity`
        // (`HoglinAi`): AVOID or converting → retreat;
        // FIGHT → angry; idle → retreat while a repellent is near,
        // else ambient.
        let sound = if new == Some(Activity::Avoid) || converting {
            Some("minecraft:entity.hoglin.retreat")
        } else if new == Some(Activity::Fight) {
            Some("minecraft:entity.hoglin.angry")
        } else if new.is_some() {
            if brain.has_memory(MemoryModuleType::NearestRepellent) {
                Some("minecraft:entity.hoglin.retreat")
            } else {
                Some("minecraft:entity.hoglin.ambient")
            }
        } else {
            None
        };
        if let Some(name) = sound {
            actions.push(AiAction::MobSound {
                name,
                volume: 1.0,
                pitch: 1.0,
            });
        }
    }
    // `body.setAggressive(brain.hasMemoryValue(ATTACK_TARGET))`
    // (`HoglinAi`).
    let aggressive = brain.has_memory(MemoryModuleType::AttackTarget);
    actions.push(AiAction::SetAggressive(aggressive));
}

/// `Zoglin.updateActivity` (`Zoglin`).
fn update_activity_zoglin(
    mob: &mut MobData,
    actions: &mut Vec<AiAction>,
    _game_time: i64,
    _rng: &mut dyn RandomSource,
) {
    let Some(brain) = &mut mob.ai.brain else { return };
    let old = brain.get_active_non_core_activity();
    brain.set_active_activity_to_first_valid(&[Activity::Fight, Activity::Idle]);
    let new = brain.get_active_non_core_activity();
    // `playAngrySound` when entering FIGHT (`Zoglin`,
    // `Zoglin.playAngrySound` → `ZOGLIN_ANGRY`).
    if new == Some(Activity::Fight) && old != Some(Activity::Fight) {
        actions.push(AiAction::MobSound {
            name: "minecraft:entity.zoglin.angry",
            volume: 1.0,
            pitch: 1.0,
        });
    }
    // `setAggressive(brain.hasMemoryValue(ATTACK_TARGET))`
    // (`Zoglin`).
    let aggressive = brain.has_memory(MemoryModuleType::AttackTarget);
    actions.push(AiAction::SetAggressive(aggressive));
}

/// `Hoglin.doHurtTarget` / `Zoglin.doHurtTarget`
/// (`Hoglin`, `Zoglin`) — the extras
/// after the (already-landed) hit: the 10-tick attack animation +
/// entity event 4 + the attack sound, then `HoglinAi.onHitTarget`
/// (hoglin only) and `HoglinBase.hurtAndThrowTarget`'s
/// `throwTarget` knockback (adults only).
///
/// The damage itself is dealt by `mobs::do_hurt_target`'s shared
/// `Mob.doHurtTarget` body (`Mob`) — vanilla's
/// `HoglinBase.hurtAndThrowTarget` replaces that body for the family
/// (halving the attack damage for adults,
/// `HoglinBase`), but the shared path keeps the full
/// attribute value; the family-only divergence is documented in
/// `mobs/mod.rs`.
pub fn on_melee_hit(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let zombified = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:zoglin"))
        .unwrap_or(false);

    // `attackAnimationRemainingTicks = 10` + `broadcastEntityEvent(4)`
    // (`Hoglin`, `Zoglin`).
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            mob.ai.state.hoglin_attack_ticks = ATTACK_ANIMATION_DURATION;
        }
    }
    crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::START_ATTACKING);

    let (pos, name) = {
        let e = server.entity_of(eid);
        (
            e.map(|e| e.pos).unwrap_or(mc_data::math::Vec3::ZERO),
            if zombified {
                "minecraft:entity.zoglin.attack"
            } else {
                "minecraft:entity.hoglin.attack"
            },
        )
    };
    crate::entities::broadcast_sound(server, server.entity_level(eid), name, pos, SoundSource::Hostile, 1.0, 1.0);

    // `HoglinAi.onHitTarget` (`HoglinAi`) — the
    // hoglin-only branch (`Zoglin.doHurtTarget` does not call it).
    if !zombified {
        on_hit_target(server, eid, target);
    }

    // `HoglinBase.hurtAndThrowTarget`'s `throwTarget`
    // (`HoglinBase`): adults only, and only when the hit
    // landed (the caller gates on the `hurtServer` result).
    let adult = server
        .entity_of(eid)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => !is_baby(m),
            _ => false,
        })
        .unwrap_or(false);
    if adult {
        throw_target(server, eid, target);
    }
}

/// `HoglinAi.onHitTarget` (`HoglinAi`): adults only —
/// a piglin target with piglins outnumbering the hoglins makes this
/// hoglin (and every visible adult hoglin) retreat; otherwise the
/// attack target is broadcast to the visible adult hoglins.
fn on_hit_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let attacker_is_baby = server
        .entity_of(eid)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => is_baby(m),
            _ => false,
        })
        .unwrap_or(false);
    if attacker_is_baby {
        return;
    }
    let target_is_piglin = server
        .entity_of(target)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:piglin"))
        .unwrap_or(false);
    if target_is_piglin && hoglins_outnumber_piglins_server(server, eid) {
        set_avoid_target(server, eid, target);
        broadcast_retreat(server, eid, target);
    } else {
        broadcast_attack_target(server, eid, target);
    }
}

/// `HoglinAi.broadcastRetreat` (`HoglinAi`): every
/// visible adult hoglin retreats from `target`.
fn broadcast_retreat(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let visible = visible_adult_hoglins(server, eid);
    for hoglin in visible {
        retreat_from_nearest_target(server, hoglin, target);
    }
}

/// `HoglinAi.retreatFromNearestTarget` (`HoglinAi`):
/// the nearest of the current avoid/attack targets and the new
/// target becomes the new avoid target.
fn retreat_from_nearest_target(server: &mut beichen_state::ServerState, eid: i32, new_avoid_target: i32) {
    let current = server.entity_of(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => {
            let brain = mob.ai.brain.as_ref()?;
            let avoid = brain.get_entity(MemoryModuleType::AvoidTarget);
            let attack = brain.get_entity(MemoryModuleType::AttackTarget);
            Some((avoid, attack))
        }
        _ => None,
    });
    let nearest = match current {
        Some((avoid, attack)) => {
            let mut nearest = new_avoid_target;
            if let Some(c) = avoid {
                if entity_distance_sqr_to(server, eid, c) < entity_distance_sqr_to(server, eid, nearest) {
                    nearest = c;
                }
            }
            if let Some(c) = attack {
                if entity_distance_sqr_to(server, eid, c) < entity_distance_sqr_to(server, eid, nearest) {
                    nearest = c;
                }
            }
            nearest
        }
        None => new_avoid_target,
    };
    set_avoid_target(server, eid, nearest);
}

/// `HoglinAi.setAvoidTarget` (`HoglinAi`): erase
/// `ATTACK_TARGET`/`WALK_TARGET`, set `AVOID_TARGET` for a
/// `RETREAT_DURATION` (5-20s) sample.
fn set_avoid_target(server: &mut beichen_state::ServerState, eid: i32, avoid_target: i32) {
    let ttl = {
        // `HoglinAi.setAvoidTarget`'s `RETREAT_DURATION` sample — the
        // hoglin's own `Entity.random` stream.
        let Some(rng_src) = server.entity_random(eid) else { return };
        let mut rng = crate::mobs::MobRng(rng_src);
        uniform_int(&mut rng, RETREAT_DURATION.0, RETREAT_DURATION.1) as i64
    };
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::AttackTarget);
                brain.erase(MemoryModuleType::WalkTarget);
                brain.set_with_expiry(
                    MemoryModuleType::AvoidTarget,
                    MemoryValue::Entity(avoid_target),
                    ttl,
                );
            }
        }
    }
}

/// `HoglinAi.broadcastAttackTarget` (`HoglinAi`): every
/// visible adult hoglin (re)targets the nearest of its current
/// target and the new one.
fn broadcast_attack_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let visible = visible_adult_hoglins(server, eid);
    for hoglin in visible {
        set_attack_target_if_closer_than_current(server, hoglin, target);
    }
}

/// `HoglinAi.setAttackTargetIfCloserThanCurrent`
/// (`HoglinAi`).
fn set_attack_target_if_closer_than_current(server: &mut beichen_state::ServerState, eid: i32, new_target: i32) {
    if is_pacified_server(server, eid) {
        return;
    }
    let current = server.entity_of(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => {
            mob.ai.brain.as_ref().and_then(|b| b.get_entity(MemoryModuleType::AttackTarget))
        }
        _ => None,
    });
    let nearest = match current {
        Some(c) => {
            if entity_distance_sqr_to(server, eid, new_target)
                < entity_distance_sqr_to(server, eid, c)
            {
                new_target
            } else {
                c
            }
        }
        None => new_target,
    };
    set_attack_target(server, eid, nearest);
}

/// `HoglinAi.setAttackTarget` (`HoglinAi`): erase
/// `CANT_REACH_WALK_TARGET_SINCE`/`BREED_TARGET`, set
/// `ATTACK_TARGET` for `ATTACK_DURATION` (200 ticks).
fn set_attack_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::CantReachWalkTargetSince);
                brain.erase(MemoryModuleType::BreedTarget);
                brain.set_with_expiry(
                    MemoryModuleType::AttackTarget,
                    MemoryValue::Entity(target),
                    ATTACK_DURATION,
                );
            }
        }
    }
}

/// `HoglinAi.getVisibleAdultHoglins` (`HoglinAi`): the
/// `NEAREST_VISIBLE_ADULT_HOGLINS` memory (`HoglinSpecificSensor`
/// writes it every tick).
fn visible_adult_hoglins(server: &beichen_state::ServerState, eid: i32) -> Vec<i32> {
    server.entity_of(eid)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => {
                mob.ai.brain.as_ref().and_then(|b| match b.get(
                    MemoryModuleType::NearestVisibleAdultHoglins,
                ) {
                    Some(MemoryValue::EntityList(ids)) => Some(ids.clone()),
                    _ => None,
                })
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// `HoglinAi.piglinsOutnumberHoglins` server-side
/// (`HoglinAi`).
fn hoglins_outnumber_piglins_server(server: &beichen_state::ServerState, eid: i32) -> bool {
    let (baby, piglin_count, hoglin_count) = match server
        .entity_of(eid)
        .map(|e| &e.data)
    {
        Some(beichen_player::entity::store::EntData::Mob(mob)) => {
            let brain = match &mob.ai.brain {
                Some(b) => b,
                None => return false,
            };
            (
                is_baby(mob),
                match brain.get(MemoryModuleType::VisibleAdultPiglinCount) {
                    Some(MemoryValue::Int(n)) => *n,
                    _ => 0,
                },
                match brain.get(MemoryModuleType::VisibleAdultHoglinCount) {
                    Some(MemoryValue::Int(n)) => *n + 1,
                    _ => 1,
                },
            )
        }
        _ => return false,
    };
    !baby && piglin_count > hoglin_count
}

/// `HoglinAi.isPacified` server-side (`HoglinAi`).
fn is_pacified_server(server: &beichen_state::ServerState, eid: i32) -> bool {
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => {
                mob.ai.brain.as_ref().map(|b| b.has_memory(MemoryModuleType::Pacified))
            }
            _ => None,
        })
        .unwrap_or(false)
}

fn entity_distance_sqr_to(server: &beichen_state::ServerState, a: i32, b: i32) -> f64 {
    let (Some(ea), Some(eb)) = (server.entity_of(a), server.entity_of(b)) else {
        return f64::MAX;
    };
    let dx = ea.pos.x - eb.pos.x;
    let dy = ea.pos.y - eb.pos.y;
    let dz = ea.pos.z - eb.pos.z;
    dx * dx + dy * dy + dz * dz
}

/// `Zoglin.blockedByItem` (`Zoglin`, 26.3): an adult zoglin
/// throws a defender that blocks its hit — `HoglinBase.throwTarget(this,
/// defender)`, the same knockback a landed melee hit applies.
pub fn blocked_by_item_throw(server: &mut beichen_state::ServerState, zoglin: i32, defender: i32) {
    let is_baby = server
        .entity_of(zoglin)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => matches!(
                m.variant,
                beichen_player::entity::living::MobVariant::Zoglin { baby: true }
            ),
            _ => true,
        })
        .unwrap_or(true);
    if is_baby {
        return;
    }
    throw_target(server, zoglin, defender);
}

/// `HoglinBase.throwTarget` (`HoglinBase`): the
/// knockback-vector push applied to the target when an adult hoglin
/// (or zoglin) lands a hit. Vanilla samples `nextInt(21) - 10`
/// and passes it straight to `Vec3.yRot`, which consumes it as
/// *radians* (`Vec3` — the raw value, not a degree
/// conversion); the horizontal scale is
/// `effective * (nextFloat * 0.5 + 0.2)` and the vertical scale is
/// `effective * nextFloat * 0.5`, where
/// `effective = ATTACK_KNOCKBACK - KNOCKBACK_RESISTANCE`.
fn throw_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let (attacker_pos, attack_knockback) = {
        let Some(attacker) = server.entity_of(eid) else { return };
        let knockback = match &attacker.data {
            beichen_player::entity::store::EntData::Mob(m) => {
                m.living.attributes.value_now("attack_knockback")
            }
            _ => 0.0,
        };
        (attacker.pos, knockback)
    };
    // `HoglinBase.throwTarget` runs for any `LivingEntity` — the target is
    // either a store mob or a player (`server.players`).
    let (target_pos, knockback_resistance) = match server.entity_of(target) {
        Some(e) => (
            e.pos,
            match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => {
                    m.living.attributes.value_now("knockback_resistance")
                }
                _ => 0.0,
            },
        ),
        None => match server.players().players.get(&target) {
            Some(p) => (p.pos, p.attributes.value_now("knockback_resistance")),
            None => return,
        },
    };
    let effective = attack_knockback - knockback_resistance;
    if effective <= 0.0 {
        return;
    }

    let xd = target_pos.x - attacker_pos.x;
    let zd = target_pos.z - attacker_pos.z;
    // `HoglinBase.throwTarget`'s knockback rolls — the hoglin's own
    // `Entity.random` stream.
    let Some(rng_src) = server.entity_random(eid) else { return };
    let mut rng = crate::mobs::MobRng(rng_src);
    let horizontal_push_angle = rng.next_int(21) - 10;
    let horizontal_scale = effective * (rng.next_float() as f64 * 0.5 + 0.2);
    let vertical_scale = effective * rng.next_float() as f64 * 0.5;

    // `new Vec3(xd, 0.0, zd).normalize().scale(horizontalScale)`
    // then `.yRot(horizontalPushAngle)`: `yRot`'s yaw rotation is
    // `xx = x*cos + z*sin`, `zz = z*cos - x*sin`
    // (`Vec3`).
    let len = (xd * xd + zd * zd).sqrt();
    if len == 0.0 {
        return;
    }
    let (nx, nz) = (xd / len, zd / len);
    let angle = horizontal_push_angle as f64;
    let (sin, cos) = angle.sin_cos();
    let push_x = (nx * cos + nz * sin) * horizontal_scale;
    let push_z = (nz * cos - nx * sin) * horizontal_scale;

    // `target.push(x, y, z)` (`Entity`) adds to `deltaMovement`
    // and sets `needsSync` (the tracker's next movement update). `HoglinBase`
    // then sets `target.syncVelocity = true` (`HoglinBase`). Mobs: write
    // `e.vel`, mark the tracker dirty (`knockback_mob`'s tail, `mobs/mod.rs`) and
    // set the mob `hurt_marked`. Players: `p.delta` + `p.hurt_marked`, then
    // `send_motion` (`combat.rs` knockback convention).
    let mob_target = if let Some(e) = server.entity_of_mut(target) {
        e.vel = mc_data::math::Vec3::new(
            e.vel.x + push_x,
            e.vel.y + vertical_scale,
            e.vel.z + push_z,
        );
        true
    } else {
        false
    };
    if mob_target {
        server.players_mut().tracker.mark_dirty(target);
        crate::mobs::mark_mob_velocity_synced(server, target);
    } else if let Some(p) = server.players_mut().players.get_mut(&target) {
        p.delta = mc_data::math::Vec3::new(
            p.delta.x + push_x,
            p.delta.y + vertical_scale,
            p.delta.z + push_z,
        );
        p.hurt_marked = true;
        p.velocity_sync = true;
    }
}

/// `Hoglin.hurtServer` (`Hoglin`) →
/// `HoglinAi.wasHurtBy` (`HoglinAi`);
/// `Zoglin.hurtServer` (`Zoglin`).
pub fn on_hurt(server: &mut beichen_state::ServerState, eid: i32, attacker: i32) {
    let zombified = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:zoglin"))
        .unwrap_or(false);
    if zombified {
        zoglin_retaliate(server, eid, attacker);
        return;
    }

    // `HoglinAi.wasHurtBy` (`HoglinAi`): erase
    // `PACIFIED`/`BREED_TARGET`, then a baby retreats from the
    // nearest target and an adult retaliates.
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::Pacified);
                brain.erase(MemoryModuleType::BreedTarget);
            }
        }
    }
    if is_baby_server(server, eid) {
        retreat_from_nearest_target(server, eid, attacker);
    } else {
        hoglin_maybe_retaliate(server, eid, attacker);
    }
}

/// `HoglinAi.maybeRetaliate` (`HoglinAi`): unless the
/// hoglin is fleeing from a piglin, and unless the attacker is a
/// hoglin, retaliate when the attacker is not much further away than
/// the current attack target (4.0) and is attackable.
fn hoglin_maybe_retaliate(server: &mut beichen_state::ServerState, eid: i32, attacker: i32) {
    let in_avoid = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => {
                mob.ai.brain.as_ref().map(|b| b.is_active(Activity::Avoid))
            }
            _ => None,
        })
        .unwrap_or(false);
    let attacker_is_piglin = server
        .entity_of(attacker)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:piglin"))
        .unwrap_or(false);
    if in_avoid && attacker_is_piglin {
        return;
    }
    let attacker_is_hoglin = server
        .entity_of(attacker)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:hoglin"))
        .unwrap_or(false);
    if attacker_is_hoglin {
        return;
    }
    if is_other_target_much_further_away(server, eid, attacker, 4.0) {
        return;
    }
    if !server_can_attack(server, eid, attacker) {
        return;
    }
    set_attack_target(server, eid, attacker);
    broadcast_attack_target(server, eid, attacker);
}

/// `Zoglin.hurtServer`'s retaliation (`Zoglin`):
/// `canAttack(attacker) && !isOtherTargetMuchFurtherAwayThanCurrentAttackTarget(4.0)`
/// → `setAttackTarget` (`Zoglin`).
fn zoglin_retaliate(server: &mut beichen_state::ServerState, eid: i32, attacker: i32) {
    if !server_can_attack(server, eid, attacker) {
        return;
    }
    if is_other_target_much_further_away(server, eid, attacker, 4.0) {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.erase(MemoryModuleType::CantReachWalkTargetSince);
                brain.set_with_expiry(
                    MemoryModuleType::AttackTarget,
                    MemoryValue::Entity(attacker),
                    ATTACK_DURATION,
                );
            }
        }
    }
}

/// `BehaviorUtils.isOtherTargetMuchFurtherAwayThanCurrentAttackTarget`
/// (`BehaviorUtils`): the `otherTarget` is more than
/// `howMuchFurtherAway` blocks (squared) further than the current
/// `ATTACK_TARGET`. No current target → `false` (the new target is
/// not "much further away").
fn is_other_target_much_further_away(
    server: &beichen_state::ServerState,
    eid: i32,
    other: i32,
    how_much_further: f64,
) -> bool {
    let Some(current) = server.entity_of(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => {
            mob.ai.brain.as_ref().and_then(|b| b.get_entity(MemoryModuleType::AttackTarget))
        }
        _ => None,
    }) else {
        return false;
    };
    let dist_other = entity_distance_sqr_to(server, eid, other);
    let dist_current = entity_distance_sqr_to(server, eid, current);
    dist_other > dist_current + how_much_further * how_much_further
}

/// Server-side `Sensor.isEntityAttackable` stand-in for the hurt
/// paths (the full `TargetingConditions` run brain-side): the target
/// is alive, visible, and not peaceful-mode-exempt.
fn server_can_attack(server: &beichen_state::ServerState, eid: i32, target: i32) -> bool {
    if server.core().config.difficulty == "peaceful" {
        return false;
    }
    let target_hurt = match server.entity_of(target) {
        Some(e) => match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => !m.living.dead && m.living.health > 0.0,
            _ => true,
        },
        None => server
            .players().players
            .get(&target)
            // `Player.canBeSeenAsEnemy` (`Player`): a vanished player is no enemy to a mob (`is_valid_mob_target`).
            .map(|p| !p.dead && p.health > 0.0 && !p.hidden_by_default)
            .unwrap_or(false),
    };
    target_hurt && server.entity_of(eid).is_some()
}

/// `Hoglin.isBaby()` server-side (`AgeableMob.isBaby` —
/// `mob.age < 0`).
fn is_baby_server(server: &beichen_state::ServerState, eid: i32) -> bool {
    server
        .entity_of(eid)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => is_baby(m),
            _ => false,
        })
        .unwrap_or(false)
}
