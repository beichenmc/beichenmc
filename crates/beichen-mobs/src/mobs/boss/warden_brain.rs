//! The warden brain — `Warden.BRAIN_PROVIDER` (`Warden`) and
//! `WardenAi.getActivities`/`WardenAi.updateActivity` (`WardenAi`).
//!
//! Registered from `register_goals` (`mobs/mod.rs`); the brain ticks inside
//! `MobAi::server_ai_step` like every other brain mob and `update_activity`
//! runs from the warden's `customServerAiStep` extra (`warden.rs`).
//!
//! * `CORE` (`WardenAi`): `SetWardenLookTarget` (look at the roar
//!   target, else at the disturbance — `SetWardenLookTarget`),
//!   `LookAtTargetSink(45, 90)` and `MoveToTargetSink` (its no-arg
//!   constructor is the 150..250 timeout pair). `Swim(0.8F)` is not
//!   registered — the port has no `Swim` behaviour (the same documented
//!   deviation as the villager brain).

use beichen_player::entity::living::MobData;
use beichen_player::pose;
use mc_ai::brain::{
    do_nothing, look_at_target_sink, melee_attack, move_to_target_sink, random_stroll,
    set_entity_look_target_if, set_walk_target_from_attack_target,
    stop_attacking_if_target_invalid_with, Activity, Behavior, BehaviorControl, Brain, BrainEnv,
    LookTarget, MemoryModuleType, MemoryStatus, MemoryValue, OneShot, RunOne, uniform_int,
};
use mc_ai::brain_sensing::{PlayerSensor, WardenEntitySensor};
use mc_ai::{AiAction, EntityRef, MobWorld, PathMob};

/// `WardenAi.SPEED_MULTIPLIER_WHEN_IDLING` (`WardenAi`).
#[allow(dead_code)]
pub const SPEED_MULTIPLIER_WHEN_IDLING: f32 = 0.5;
/// `SPEED_MULTIPLIER_WHEN_INVESTIGATING`.
#[allow(dead_code)]
pub const SPEED_MULTIPLIER_WHEN_INVESTIGATING: f32 = 0.7;
/// `SPEED_MULTIPLIER_WHEN_FIGHTING`.
pub const SPEED_MULTIPLIER_WHEN_FIGHTING: f32 = 1.2;
/// `WardenAi.MELEE_ATTACK_COOLDOWN`.
pub const MELEE_ATTACK_COOLDOWN: i32 = 18;
/// `WardenAi.DIGGING_COOLDOWN` — `DIG_COOLDOWN`'s expiry.
pub const DIGGING_COOLDOWN: i64 = 1200;
/// `WardenAi.EMERGE_DURATION` (`WardenAi`): `Mth.ceil(133.59999F)`.
pub const EMERGE_DURATION: i64 = 134;
/// `WardenAi.DIGGING_DURATION` (`WardenAi`): `Mth.ceil(100.0F)`.
pub const DIGGING_DURATION: i32 = 100;
/// `WardenAi.ROAR_DURATION` (`WardenAi`): `Mth.ceil(84.0F)`.
pub const ROAR_DURATION: i32 = 84;
/// `WardenAi.SNIFFING_DURATION` (`WardenAi`): `Mth.ceil(83.2F)`.
pub const SNIFFING_DURATION: i32 = 84;
/// `SonicBoom.DURATION` (`SonicBoom`): `Mth.ceil(60.0F)`.
pub const SONIC_BOOM_DURATION: i32 = 60;
/// `SonicBoom.TICKS_BEFORE_PLAYING_SOUND` (`SonicBoom`): `Mth.ceil(34.0)`.
pub const SONIC_BOOM_SOUND_DELAY: i32 = 34;
/// `SonicBoom.COOLDOWN` (`SonicBoom`), the `setCooldown(body, 40)`
/// after a boom and after a melee (`Warden`).
pub const SONIC_BOOM_COOLDOWN: i32 = 40;
/// `SonicBoom.DISTANCE_XZ` / `DISTANCE_Y` (`SonicBoom`): the
/// `closerThan(target, 15, 20)` reach.
pub const SONIC_BOOM_RANGE_XZ: f64 = 15.0;
pub const SONIC_BOOM_RANGE_Y: f64 = 20.0;
/// `Warden.FOLLOW_RANGE` (`Warden`).
const FOLLOW_RANGE: f32 = 24.0;

/// `Warden.BRAIN_PROVIDER` (`Warden`): the registered memories
/// the two sensors and the activity table.
pub fn make_brain(mob: &mut MobData) {
    let mut brain = Brain::new();
    for m in [
        MemoryModuleType::NearestVisibleNemesis,
        MemoryModuleType::RecentProjectile,
        MemoryModuleType::TouchCooldown,
        MemoryModuleType::VibrationCooldown,
    ] {
        brain.register_memory(m);
    }
    brain.add_sensor(Box::new(PlayerSensor));
    brain.add_sensor(Box::new(WardenEntitySensor));
    add_core_activity(&mut brain);
    add_emerge_activity(&mut brain);
    add_dig_activity(&mut brain);
    add_roar_activity(&mut brain);
    add_fight_activity(&mut brain);
    add_investigate_activity(&mut brain);
    add_sniff_activity(&mut brain);
    add_idle_activity(&mut brain);
    mob.ai.brain = Some(brain);
}

/// `WardenAi.initCoreActivity` (`WardenAi`).
fn add_core_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Core,
        vec![
            (1, set_warden_look_target()),
            (2, Box::new(look_at_target_sink(45, 90))),
            // `new MoveToTargetSink()` — the no-arg ctor is (150, 250).
            (3, move_to_target_sink(150, 250)),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `SetWardenLookTarget.create` (`SetWardenLookTarget`): look at
/// the roar target's cell, else at the disturbance — registered only while
/// no `ATTACK_TARGET` is set.
fn set_warden_look_target() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "set_warden_look_target",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::DisturbanceLocation, MemoryStatus::Registered),
            (MemoryModuleType::RoarTarget, MemoryStatus::Registered),
            (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
        ],
        |brain, _mob, env, _time| {
            // `i.tryGet(roarTarget).map(Entity::blockPosition).or(() ->
            // i.tryGet(disturbance))`.
            let roar_cell = brain
                .get_entity(MemoryModuleType::RoarTarget)
                .and_then(|id| env.world.entity_ref(id))
                .map(|e| e.block_pos());
            let target = roar_cell.or_else(|| {
                match brain.get(MemoryModuleType::DisturbanceLocation) {
                    Some(MemoryValue::BlockPos(p)) => Some(*p),
                    _ => None,
                }
            });
            let Some(pos) = target else { return false };
            // `lookTarget.set(new BlockPosTracker(target.get()))`.
            brain.set(
                MemoryModuleType::LookTarget,
                MemoryValue::LookTarget(LookTarget::block(pos)),
            );
            true
        },
    ))
}

/// `WardenAi.updateActivity` (`WardenAi`) — the activity priority
/// list; activities whose requirements are not registered stay unselected
/// (`Brain.setActiveActivityToFirstValid`).
pub fn update_activity(brain: &mut Brain) {
    brain.set_active_activity_to_first_valid(&[
        Activity::Emerge,
        Activity::Dig,
        Activity::Roar,
        Activity::Fight,
        Activity::Investigate,
        Activity::Sniff,
        Activity::Idle,
    ]);
}

/// `WardenAi.initEmergeActivity` (`WardenAi`): `Emerging` at
/// priority 5, gated on `IS_EMERGING` (VALUE_PRESENT, erased when the
/// activity stops — the single-memory `ActivityData.create` overload,
/// `ActivityData`).
fn add_emerge_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Emerge,
        vec![(5, Box::new(emerging(EMERGE_DURATION as i32)))],
        vec![(MemoryModuleType::IsEmerging, MemoryStatus::ValuePresent)],
        vec![MemoryModuleType::IsEmerging],
    );
}

/// `Emerging` (`Emerging`): a timed behaviour for `ticks`
/// (`EMERGE_DURATION`). Start sets `EMERGING` and plays `WARDEN_EMERGE`
/// stop returns to `STANDING` only while the pose is still
/// `EMERGING`.
fn emerging(ticks: i32) -> Behavior {
    let mut b = Behavior::new(
        "Emerging",
        vec![
            (MemoryModuleType::IsEmerging, MemoryStatus::ValuePresent),
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
        ],
    );
    b.min_duration = ticks;
    b.max_duration = ticks;
    // `canStillUse` → `true` (`Emerging`).
    b.can_still_use = Box::new(|_, _, _, _| true);
    b.on_start = Box::new(|_, _, env, _| {
        env.actions.push(AiAction::WardenSetPose(pose::EMERGING));
        env.actions.push(AiAction::MobSound {
            name: "minecraft:entity.warden.emerge",
            volume: 5.0,
            pitch: 1.0,
        });
    });
    b.on_stop = Box::new(|_, _, env, _| {
        env.actions.push(AiAction::WardenClearPose { from: pose::EMERGING });
    });
    b
}

/// `WardenAi.initDiggingActivity` (`WardenAi`): `ForceUnmount` at
/// priority 0 and `Digging` at 1, gated on the absence of `ROAR_TARGET` and
/// `DIG_COOLDOWN` (no erase list — the three-argument `ActivityData.create`).
fn add_dig_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Dig,
        vec![
            (0, Box::new(force_unmount())),
            (1, Box::new(digging(DIGGING_DURATION))),
        ],
        vec![
            (MemoryModuleType::RoarTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::DigCooldown, MemoryStatus::ValueAbsent),
        ],
        Vec::new(),
    );
}

/// `Digging` (`Digging`): a timed behaviour gated on no attack
/// target and no walk target. It starts only on the ground, in water or in
/// lava (`checkExtraStartConditions`); on the ground it sets
/// `DIGGING` and plays `WARDEN_DIG`, otherwise it plays `WARDEN_AGITATED` and
/// discards at once (`start`). Stop discards the warden
/// . `canStillUse` is always true: a brain only ticks a live body.
fn digging(ticks: i32) -> Behavior {
    let mut b = Behavior::new(
        "Digging",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
        ],
    );
    b.min_duration = ticks;
    b.max_duration = ticks;
    b.can_still_use = Box::new(|_, _, _, _| true);
    b.extra_start = Box::new(|_, mob, _, _| mob.on_ground || mob.in_water || mob.in_lava);
    b.on_start = Box::new(|_, mob, env, _| {
        if mob.on_ground {
            env.actions.push(AiAction::WardenSetPose(pose::DIGGING));
            env.actions.push(AiAction::MobSound {
                name: "minecraft:entity.warden.dig",
                volume: 5.0,
                pitch: 1.0,
            });
        } else {
            env.actions.push(AiAction::MobSound {
                name: "minecraft:entity.warden.agitated",
                volume: 5.0,
                pitch: 1.0,
            });
            env.actions.push(AiAction::Discard);
        }
    });
    b.on_stop = Box::new(|_, _, env, _| env.actions.push(AiAction::Discard));
    b
}

/// `ForceUnmount` (`ForceUnmount`): an empty-memory behaviour that
/// dismounts a passenger. The warden cannot ride (`Warden.canRide`,
/// `Warden`), so this only fires for a forced mount.
fn force_unmount() -> Behavior {
    let mut b = Behavior::new("ForceUnmount", Vec::new());
    b.extra_start = Box::new(|_, mob, _, _| mob.is_passenger);
    b.on_start = Box::new(|_, _, env, _| env.actions.push(AiAction::UnRide));
    b
}

/// `WardenAi.initRoarActivity` (`WardenAi`): `Roar` at priority
/// 10, gated on `ROAR_TARGET` (VALUE_PRESENT, erased when the activity stops).
fn add_roar_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Roar,
        vec![(10, Box::new(roar()))],
        vec![(MemoryModuleType::RoarTarget, MemoryStatus::ValuePresent)],
        vec![MemoryModuleType::RoarTarget],
    );
}

/// `Warden.setAttackTarget` (`Warden`) over the brain's
/// memories: erase `ROAR_TARGET`, set `ATTACK_TARGET`, erase
/// `CANT_REACH_WALK_TARGET_SINCE` and arm the 200-tick `SONIC_BOOM_COOLDOWN`.
pub fn set_attack_target(brain: &mut Brain, target: i32) {
    brain.erase(MemoryModuleType::RoarTarget);
    brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(target));
    brain.erase(MemoryModuleType::CantReachWalkTargetSince);
    // `SonicBoom.setCooldown(this, 200)` (`Warden`).
    set_sonic_boom_cooldown(brain, 200);
}

/// `Roar` (`Roar`): a `ROAR_DURATION` behaviour over the roar
/// target. Start arms the 25-tick sound delay, drops the walk target, looks
/// at the target, sets `ROARING` and raises its anger by 20 silently
/// . Tick plays `WARDEN_ROAR` once both the sound delay and the
/// sound cooldown are gone. Stop returns to `STANDING` if still
/// roaring, hands the roar target over as the attack target and clears the
/// roar target.
fn roar() -> Behavior {
    let mut b = Behavior::new(
        "Roar",
        vec![
            (MemoryModuleType::RoarTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::RoarSoundCooldown, MemoryStatus::Registered),
            (MemoryModuleType::RoarSoundDelay, MemoryStatus::Registered),
        ],
    );
    b.min_duration = ROAR_DURATION;
    b.max_duration = ROAR_DURATION;
    // `canStillUse` → `true` (`Roar`).
    b.can_still_use = Box::new(|_, _, _, _| true);
    b.on_start = Box::new(|brain, _, env, _| {
        brain.set_with_expiry(MemoryModuleType::RoarSoundDelay, MemoryValue::Unit, 25);
        brain.erase(MemoryModuleType::WalkTarget);
        if let Some(target) = brain.get_entity(MemoryModuleType::RoarTarget) {
            // `BehaviorUtils.lookAtEntity(body, target)`.
            if let Some(e) = env.entity(target) {
                brain.set(
                    MemoryModuleType::LookTarget,
                    MemoryValue::LookTarget(LookTarget::entity(&e)),
                );
            }
            env.actions.push(AiAction::WardenSetPose(pose::ROARING));
            env.actions.push(AiAction::WardenIncreaseAnger {
                target,
                amount: 20,
                play_sound: false,
            });
        }
    });
    b.on_tick = Box::new(|brain, _, env, _| {
        if !brain.has_memory(MemoryModuleType::RoarSoundDelay)
            && !brain.has_memory(MemoryModuleType::RoarSoundCooldown)
        {
            brain.set_with_expiry(
                MemoryModuleType::RoarSoundCooldown,
                MemoryValue::Unit,
                (ROAR_DURATION - 25) as i64,
            );
            env.actions.push(AiAction::MobSound {
                name: "minecraft:entity.warden.roar",
                volume: 3.0,
                pitch: 1.0,
            });
        }
    });
    b.on_stop = Box::new(|brain, _, env, _| {
        env.actions.push(AiAction::WardenClearPose { from: pose::ROARING });
        if let Some(target) = brain.get_entity(MemoryModuleType::RoarTarget) {
            set_attack_target(brain, target);
        }
        brain.erase(MemoryModuleType::RoarTarget);
    });
    b
}

/// `WardenAi.initSniffingActivity` (`WardenAi`): `SetRoarTarget`
/// at 5 and `Sniffing` at 6, gated on `IS_SNIFFING` (erased when stopped).
fn add_sniff_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Sniff,
        vec![
            (5, Box::new(set_roar_target())),
            (6, Box::new(sniffing(SNIFFING_DURATION))),
        ],
        vec![(MemoryModuleType::IsSniffing, MemoryStatus::ValuePresent)],
        vec![MemoryModuleType::IsSniffing],
    );
}

/// `WardenAi.initInvestigateActivity`: `SetRoarTarget` at 5 and
/// `GoToTargetLocation(DISTURBANCE_LOCATION, 2, 0.7)` at 6, gated on
/// `DISTURBANCE_LOCATION` (VALUE_PRESENT, erased when the activity stops).
fn add_investigate_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Investigate,
        vec![
            (5, Box::new(set_roar_target())),
            (
                6,
                Box::new(mc_ai::brain::go_to_target_location(
                    MemoryModuleType::DisturbanceLocation,
                    2,
                    SPEED_MULTIPLIER_WHEN_INVESTIGATING,
                )),
            ),
        ],
        vec![(MemoryModuleType::DisturbanceLocation, MemoryStatus::ValuePresent)],
        vec![MemoryModuleType::DisturbanceLocation],
    );
}

/// `WardenAi.initIdleActivity` (`WardenAi`): the no-condition
/// fallback. `SetRoarTarget` at 10, `TryToSniff` at 11 and the `RunOne` at 12
/// (`WardenAi`): gated on `IS_SNIFFING` absent (`GateBehavior`
/// entry), `RandomStroll.stroll(0.5)` at weight 2 and `DoNothing(30, 60)` at 1.
fn add_idle_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Idle,
        vec![
            (10, Box::new(set_roar_target())),
            (11, Box::new(try_to_sniff())),
            (12, Box::new(idle_movement())),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `new RunOne(ImmutableMap.of(IS_SNIFFING, VALUE_ABSENT), [stroll(0.5) ×2,
/// DoNothing(30, 60) ×1])` (`WardenAi`).
fn idle_movement() -> RunOne {
    RunOne::gated(
        vec![(MemoryModuleType::IsSniffing, MemoryStatus::ValueAbsent)],
        vec![
            (Box::new(random_stroll(SPEED_MULTIPLIER_WHEN_IDLING)), 2),
            (Box::new(do_nothing(30, 60)), 1),
        ],
    )
}

/// `SetRoarTarget.create(Warden::getEntityAngryAt)` (`SetRoarTarget`):
/// while no roar or attack target is set, the top angry suspect becomes the
/// roar target. The suspect comes from the tick's anger snapshot, which
/// already carries the `canTargetEntity` filter.
fn set_roar_target() -> OneShot {
    OneShot::new(
        "SetRoarTarget",
        vec![
            (MemoryModuleType::RoarTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::CantReachWalkTargetSince, MemoryStatus::Registered),
        ],
        |brain, mob, _env, _| {
            let Some(target) = mob.warden_anger.and_then(|a| a.angry_at) else {
                return false;
            };
            brain.set(MemoryModuleType::RoarTarget, MemoryValue::Entity(target));
            brain.erase(MemoryModuleType::CantReachWalkTargetSince);
            true
        },
    )
}

/// `TryToSniff.create` (`TryToSniff`): with a nearby attackable
/// entity and neither a sniff cooldown nor a disturbance, start a sniff —
/// `IS_SNIFFING`, `SNIFF_COOLDOWN` (100..=200), the walk target
/// dropped and the `SNIFFING` pose.
fn try_to_sniff() -> OneShot {
    OneShot::new(
        "TryToSniff",
        vec![
            (MemoryModuleType::IsSniffing, MemoryStatus::Registered),
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (MemoryModuleType::SniffCooldown, MemoryStatus::ValueAbsent),
            (MemoryModuleType::NearestAttackable, MemoryStatus::ValuePresent),
            (MemoryModuleType::DisturbanceLocation, MemoryStatus::ValueAbsent),
        ],
        |brain, _mob, env, _| {
            brain.set(MemoryModuleType::IsSniffing, MemoryValue::Unit);
            // `SNIFF_COOLDOWN.sample(level.getRandom())` (`TryToSniff`).
            let cooldown = uniform_int(&mut *env.rng, 100, 200);
            brain.set_with_expiry(
                MemoryModuleType::SniffCooldown,
                MemoryValue::Unit,
                cooldown as i64,
            );
            brain.erase(MemoryModuleType::WalkTarget);
            env.actions.push(AiAction::WardenSetPose(pose::SNIFFING));
            true
        },
    )
}

/// `Sniffing` (`Sniffing`): a `SNIFFING_DURATION` behaviour. Start
/// plays `WARDEN_SNIFF`. Stop returns to `STANDING` while still
/// sniffing, erases `IS_SNIFFING` and queues the `NEAREST_ATTACKABLE` arm
/// reading the no-disturbance flag at stop time.
fn sniffing(ticks: i32) -> Behavior {
    let mut b = Behavior::new(
        "Sniffing",
        vec![
            (MemoryModuleType::IsSniffing, MemoryStatus::ValuePresent),
            (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::NearestAttackable, MemoryStatus::Registered),
            (MemoryModuleType::DisturbanceLocation, MemoryStatus::Registered),
            (MemoryModuleType::SniffCooldown, MemoryStatus::Registered),
        ],
    );
    b.min_duration = ticks;
    b.max_duration = ticks;
    b.can_still_use = Box::new(|_, _, _, _| true);
    b.on_start = Box::new(|_, _, env, _| {
        env.actions.push(AiAction::MobSound {
            name: "minecraft:entity.warden.sniff",
            volume: 5.0,
            pitch: 1.0,
        });
    });
    b.on_stop = Box::new(|brain, _, env, _| {
        env.actions.push(AiAction::WardenClearPose { from: pose::SNIFFING });
        brain.erase(MemoryModuleType::IsSniffing);
        if let Some(target) = brain.get_entity(MemoryModuleType::NearestAttackable) {
            let set_disturbance = !brain.has_memory(MemoryModuleType::DisturbanceLocation);
            env.actions.push(AiAction::WardenSniffEnd { target, set_disturbance });
        }
    });
    b
}

/// `WardenAi.initFightActivity` (`WardenAi`): `FIGHT` at priority
/// 10, gated on `ATTACK_TARGET`, which is erased when the activity stops (the
/// single-memory `ActivityData.create`). The `DIG_COOLDOWN` setter, the
/// warden's stop-attacking variant without the tired check, the
/// look at the attack target, the walk to it at 1.2, the sonic boom and the
/// melee at 18.
fn add_fight_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Fight,
        vec![
            (10, Box::new(dig_cooldown_setter())),
            (
                11,
                Box::new(stop_attacking_if_target_invalid_with(warden_stop_when, warden_target_erased, false)),
            ),
            (12, Box::new(set_entity_look_target_if(is_attack_target, FOLLOW_RANGE))),
            (13, Box::new(set_walk_target_from_attack_target(SPEED_MULTIPLIER_WHEN_FIGHTING))),
            (14, Box::new(sonic_boom())),
            (15, Box::new(melee_attack(MELEE_ATTACK_COOLDOWN))),
        ],
        vec![(MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent)],
        vec![MemoryModuleType::AttackTarget],
    );
}

/// `WardenAi.DIG_COOLDOWN_SETTER` (`WardenAi`): re-arms
/// `DIG_COOLDOWN` while it is set.
fn dig_cooldown_setter() -> OneShot {
    OneShot::new(
        "DigCooldownSetter",
        vec![(MemoryModuleType::DigCooldown, MemoryStatus::Registered)],
        |brain, _mob, _env, _| {
            set_dig_cooldown(brain);
            true
        },
    )
}

/// `WardenAi.setDigCooldown` (`WardenAi`): re-arms `DIG_COOLDOWN`
/// for `DIGGING_COOLDOWN` only while it is set.
pub fn set_dig_cooldown(brain: &mut Brain) {
    if brain.has_memory(MemoryModuleType::DigCooldown) {
        brain.set_with_expiry(MemoryModuleType::DigCooldown, MemoryValue::Unit, DIGGING_COOLDOWN);
    }
}

/// `SonicBoom.setCooldown(body, ticks)` (`SonicBoom`).
pub fn set_sonic_boom_cooldown(brain: &mut Brain, ticks: i32) {
    brain.set_with_expiry(MemoryModuleType::SonicBoomCooldown, MemoryValue::Unit, ticks as i64);
}

/// `WardenAi.isTarget` (`WardenAi`): the candidate is the brain's
/// `ATTACK_TARGET`.
fn is_attack_target(brain: &Brain, _mob: &PathMob, e: &EntityRef) -> bool {
    brain.get_entity(MemoryModuleType::AttackTarget) == Some(e.id)
}

/// The `StopAttackingIfTargetInvalid` predicate of the warden's fight
/// (`WardenAi`): stop once the warden is not angry or the target
/// is not targetable. The tick's anger view carries `canTargetEntity` for the
/// attack target; a target the view does not describe is kept.
fn warden_stop_when(_brain: &Brain, mob: &PathMob, _world: &dyn MobWorld, target: &EntityRef) -> bool {
    let Some(view) = mob.warden_anger else { return false };
    !view.angry || view.can_target(target.id) == Some(false)
}

/// `WardenAi.onTargetInvalid` (`WardenAi`): a target that is no
/// longer targetable is cleared from the anger table, then `setDigCooldown`.
fn warden_target_erased(brain: &mut Brain, mob: &PathMob, env: &mut BrainEnv<'_>, target: &EntityRef) {
    if mob.warden_anger.and_then(|v| v.can_target(target.id)) == Some(false) {
        env.actions.push(AiAction::WardenClearAnger { target: target.id });
    }
    set_dig_cooldown(brain);
}

/// The attack target when it is `closerThan(target, 15, 20)` of the warden
/// (`SonicBoom`).
fn attack_target_in_boom_range(brain: &Brain, mob: &PathMob, world: &dyn MobWorld) -> Option<EntityRef> {
    let target = world.entity_ref(brain.get_entity(MemoryModuleType::AttackTarget)?)?;
    crate::mobs::warden::closer_than_xz_y(mob.pos, target.pos, SONIC_BOOM_RANGE_XZ, SONIC_BOOM_RANGE_Y)
        .then_some(target)
}

/// `SonicBoom` (`SonicBoom`), a `SONIC_BOOM_DURATION` behaviour.
/// Starts with the attack target in reach and charges: `ATTACK_COOLING_DOWN`,
/// entity event 62 and the charge sound. Once the sound delay is
/// spent it hits the target once, when the target is still targetable and in
/// reach (`WardenSonicBoomHit`). Stopping arms the cooldown.
fn sonic_boom() -> Behavior {
    let mut b = Behavior::new(
        "SonicBoom",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::SonicBoomCooldown, MemoryStatus::ValueAbsent),
            (MemoryModuleType::SonicBoomSoundCooldown, MemoryStatus::Registered),
            (MemoryModuleType::SonicBoomSoundDelay, MemoryStatus::Registered),
        ],
    );
    b.min_duration = SONIC_BOOM_DURATION;
    b.max_duration = SONIC_BOOM_DURATION;
    b.extra_start = Box::new(|brain, mob, world, _| attack_target_in_boom_range(brain, mob, world).is_some());
    b.can_still_use = Box::new(|_, _, _, _| true);
    b.on_start = Box::new(|brain, _mob, env, _| {
        brain.set_with_expiry(
            MemoryModuleType::AttackCoolingDown,
            MemoryValue::Bool(true),
            SONIC_BOOM_DURATION as i64,
        );
        brain.set_with_expiry(
            MemoryModuleType::SonicBoomSoundDelay,
            MemoryValue::Unit,
            SONIC_BOOM_SOUND_DELAY as i64,
        );
        env.actions.push(AiAction::EntityEvent(62));
        env.actions.push(AiAction::MobSound {
            name: "minecraft:entity.warden.sonic_charge",
            volume: 3.0,
            pitch: 1.0,
        });
    });
    b.on_tick = Box::new(|brain, mob, env, _| {
        // `getLookControl().setLookAt(target.position())`.
        let target = brain.get_entity(MemoryModuleType::AttackTarget).and_then(|id| env.entity(id));
        if let Some(target) = target {
            env.controls.look_control.set_look_at_pos(target.pos.x, target.pos.y, target.pos.z, mob);
        }
        // `if (!hasMemoryValue(SOUND_DELAY) && !hasMemoryValue(SOUND_COOLDOWN))`.
        if brain.has_memory(MemoryModuleType::SonicBoomSoundDelay)
            || brain.has_memory(MemoryModuleType::SonicBoomSoundCooldown)
        {
            return;
        }
        brain.set_with_expiry(
            MemoryModuleType::SonicBoomSoundCooldown,
            MemoryValue::Unit,
            (SONIC_BOOM_DURATION - SONIC_BOOM_SOUND_DELAY) as i64,
        );
        // `.filter(body::canTargetEntity).filter(closerThan(15, 20))`.
        let Some(target) = attack_target_in_boom_range(brain, mob, env.world) else { return };
        if mob.warden_anger.and_then(|v| v.can_target(target.id)) != Some(true) {
            return;
        }
        env.actions.push(AiAction::MobSound {
            name: "minecraft:entity.warden.sonic_boom",
            volume: 3.0,
            pitch: 1.0,
        });
        env.actions.push(AiAction::WardenSonicBoomHit { target: target.id });
    });
    b.on_stop = Box::new(|brain, _, _, _| set_sonic_boom_cooldown(brain, SONIC_BOOM_COOLDOWN));
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_ai::world::WardenAngerView;
    use mc_ai::{Controls, GridWorld, PathNavigation, SimpleRng};
    use mc_data::math::Vec3;

    /// A living target at `pos` (the snapshot's player shape).
    fn target_at(id: i32, pos: Vec3) -> EntityRef {
        EntityRef {
            id,
            pos,
            eye_y: pos.y + 1.62,
            is_player: true,
            is_alive: true,
            can_be_seen_by_anyone: true,
            can_be_seen_as_enemy: true,
            invisible: false,
            visibility_percent: 1.0,
            mob_visibility: None,
            is_spectator: false,
            is_allied: false,
            cat_resting: false,
            llama_strength: None,
            type_id: 0,
            tame: None,
            type_name: "minecraft:player",
            health: 20.0,
            is_creative: false,
            discrete: false,
            has_last_hurt_mob: false,
            target_id: None,
            main_hand: mc_data::item::Item::AIR,
            off_hand: mc_data::item::Item::AIR,
            armor: [mc_data::item::Item::AIR; 4],
            x_rot: 0.0,
            y_rot: 0.0,
            age: 0,
            is_baby: false,
            is_in_love: false,
            is_panicking: false,
            hoglin_can_be_hunted: false,
            item: None,
            can_attack: true,
            bb_width: 0.6,
            bb_height: 1.8,
            sheep_blue: false,
            item_has_pickup_delay: false,
            item_in_water: false,
        }
    }

    /// The warden angry at target 7, which is targetable, with the boom armed.
    fn fighting(distance: f64, can_target: bool) -> (Brain, PathMob, GridWorld) {
        let mut world = GridWorld::new();
        world.entities.push(target_at(7, Vec3::new(distance, 1.0, 0.0)));
        let mut brain = Brain::new();
        for m in [
            MemoryModuleType::AttackTarget,
            MemoryModuleType::SonicBoomCooldown,
            MemoryModuleType::SonicBoomSoundCooldown,
            MemoryModuleType::SonicBoomSoundDelay,
        ] {
            brain.register_memory(m);
        }
        brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(7));
        let mut mob = PathMob::default();
        mob.pos = Vec3::new(0.0, 1.0, 0.0);
        mob.warden_anger = Some(WardenAngerView {
            angry: true,
            angry_at: Some(7),
            attack_target: Some((7, can_target)),
        });
        (brain, mob, world)
    }

    /// Runs one `try_start` or `tick_or_stop` and returns the queued actions.
    fn step(
        behavior: &mut Behavior,
        brain: &mut Brain,
        mob: &mut PathMob,
        world: &GridWorld,
        timestamp: i64,
        start: bool,
    ) -> (bool, Vec<AiAction>) {
        let mut nav = PathNavigation::ground(24.0);
        let mut controls = Controls::default();
        let mut actions = Vec::new();
        let mut rng = SimpleRng::new(1);
        let mut env = BrainEnv {
            world,
            nav: &mut nav,
            controls: &mut controls,
            actions: &mut actions,
            rng: &mut rng,
        };
        let started = if start {
            behavior.try_start(brain, mob, &mut env, timestamp)
        } else {
            behavior.tick_or_stop(brain, mob, &mut env, timestamp);
            false
        };
        (started, actions)
    }

    /// `SonicBoom`: starts charging in reach (`extra_start`, `SonicBoom`)
    /// with the entity event 62 and the charge sound; the 10.0 hit comes once the
    /// 34-tick sound delay expires.
    #[test]
    fn sonic_boom_charges_then_hits_after_the_sound_delay() {
        let (mut brain, mut mob, world) = fighting(6.0, true);
        let mut boom = sonic_boom();
        let (started, actions) = step(&mut boom, &mut brain, &mut mob, &world, 0, true);
        assert!(started, "in reach the boom starts");
        assert!(actions.contains(&AiAction::EntityEvent(62)), "charge event: {actions:?}");
        assert!(
            actions.iter().any(|a| matches!(a, AiAction::MobSound { name, .. } if *name == "minecraft:entity.warden.sonic_charge")),
            "charge sound: {actions:?}"
        );

        // The delay has not run out: nothing hits yet.
        let (_, early) = step(&mut boom, &mut brain, &mut mob, &world, 10, false);
        assert!(!early.iter().any(|a| matches!(a, AiAction::WardenSonicBoomHit { .. })));

        // The 34-tick delay expires (the brain's memory expiry, `Brain.tick`).
        brain.erase(MemoryModuleType::SonicBoomSoundDelay);
        let (_, hit) = step(&mut boom, &mut brain, &mut mob, &world, 34, false);
        assert_eq!(
            hit.iter().filter(|a| matches!(a, AiAction::WardenSonicBoomHit { target: 7 })).count(),
            1,
            "one hit on the target: {hit:?}"
        );
        assert!(brain.has_memory(MemoryModuleType::SonicBoomSoundCooldown));
    }

    /// `SonicBoom.canStillUse` is true for the whole 60-tick charge, and the
    /// hit is gated on `canTargetEntity` (`SonicBoom`).
    #[test]
    fn sonic_boom_skips_a_target_that_is_no_longer_targetable() {
        let (mut brain, mut mob, world) = fighting(6.0, false);
        let mut boom = sonic_boom();
        let (started, _) = step(&mut boom, &mut brain, &mut mob, &world, 0, true);
        assert!(started);
        brain.erase(MemoryModuleType::SonicBoomSoundDelay);
        let (_, hit) = step(&mut boom, &mut brain, &mut mob, &world, 34, false);
        assert!(!hit.iter().any(|a| matches!(a, AiAction::WardenSonicBoomHit { .. })), "{hit:?}");
    }

    /// `closerThan(target, 15, 20)` (`SonicBoom`): a target beyond
    /// 15 blocks never starts the charge.
    #[test]
    fn sonic_boom_needs_the_target_in_reach() {
        let (mut brain, mut mob, world) = fighting(16.0, true);
        let mut boom = sonic_boom();
        let (started, actions) = step(&mut boom, &mut brain, &mut mob, &world, 0, true);
        assert!(!started);
        assert!(actions.is_empty());
    }

    /// `SonicBoom.stop` → `setCooldown(body, 40)` (`SonicBoom`).
    #[test]
    fn sonic_boom_stop_arms_the_cooldown() {
        let (mut brain, mut mob, world) = fighting(6.0, true);
        let mut boom = sonic_boom();
        step(&mut boom, &mut brain, &mut mob, &world, 0, true);
        assert!(!brain.has_memory(MemoryModuleType::SonicBoomCooldown));
        boom.do_stop(&mut brain, &mut mob, &mut BrainEnv {
            world: &world,
            nav: &mut PathNavigation::ground(24.0),
            controls: &mut Controls::default(),
            actions: &mut Vec::new(),
            rng: &mut SimpleRng::new(1),
        }, 61);
        assert!(brain.has_memory(MemoryModuleType::SonicBoomCooldown));
    }
}
