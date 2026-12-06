//! Piglin spear behaviors — `SpearApproach`, `SpearAttack`,
//! `SpearRetreat` (26.2), registered in `PiglinAi.initFightActivity`
//! (`PiglinAi`).
//!
//! The trio is one state machine over `SPEAR_STATUS`
//! (`MemoryModuleType`): approach to within 10 blocks, charge with
//! the kinetic weapon (`spear.rs`'s `mob_charge_tick` runs the per-tick damage
//! pass from the armed use state), then retreat 9-11 blocks and loop. The
//! state only exists while the piglin holds a `KINETIC_WEAPON`; `ableToAttack`
//! is the same `mainHand.has(KINETIC_WEAPON)` gate in all three.
//!
//! Gap: `getRootVehicle()` is the `vehicle_charge_speed` mirror, which the
//! port only sets for a mounted charge; a piglin without a mount sees 1.0 as
//! vanilla. `mountDistance` (`isPassenger() ? 2 : 0`) is modelled from the
//! `PathMob::is_passenger` mirror.

use mc_ai::action::AiAction;
use mc_ai::brain::{
    BehaviorControl, BehaviorStatus, Brain, BrainEnv, LookTarget, MemoryModuleType, MemoryValue,
    SPEAR_STATUS_APPROACH, SPEAR_STATUS_CHARGING, SPEAR_STATUS_RETREAT,
};
use mc_ai::util::LandRandomPos;
use mc_ai::world::{EntityRef, PathMob};
use mc_rules::spear::SpearComponents;

/// `SpearAttack.MIN_REPOSITION_DISTANCE` (`SpearAttack`).
const MIN_REPOSITION_DISTANCE: f64 = 6.0;
/// `SpearAttack.MAX_REPOSITION_DISTANCE` (`SpearAttack`).
const MAX_REPOSITION_DISTANCE: f64 = 7.0;
/// `SpearRetreat.MIN_COOLDOWN_DISTANCE` (`SpearRetreat`).
const MIN_COOLDOWN_DISTANCE: f64 = 9.0;
/// `SpearRetreat.MAX_COOLDOWN_DISTANCE` (`SpearRetreat`).
const MAX_COOLDOWN_DISTANCE: f64 = 11.0;
/// `SpearRetreat.MAX_FLEEING_TIME` (`SpearRetreat`).
const MAX_FLEEING_TIME: i32 = 100;
/// `SpearAttack.MAX_REPOSITION_VERTICAL_DISTANCE` (`SpearAttack`) —
/// the `7` in both `LandRandomPos.getPosAway` calls.
const REPOSITION_VERTICAL_DISTANCE: i32 = 7;

/// `ableToAttack`: `getTarget(mob) != null && mainHand.has(KINETIC_WEAPON)`.
/// `PathMob::main_hand` is the `getMainHandItem()` mirror.
fn able_to_attack(mob: &PathMob, target: Option<&EntityRef>) -> bool {
    target.is_some() && SpearComponents::for_item(mob.main_hand).is_kinetic()
}

/// `SpearAttack.getKineticWeaponUseDuration()` (`SpearAttack`):
/// the component's `computeDamageUseDuration` (no `reducedTickDelay` here —
/// that halving belongs to `SpearUseGoal`).
fn kinetic_use_duration(mob: &PathMob) -> i32 {
    SpearComponents::for_item(mob.main_hand)
        .kinetic
        .as_ref()
        .map(|k| k.compute_damage_use_duration())
        .unwrap_or(0)
}

/// `Mob.setAggressive` as a behavior sees it — the same body mirror + action
/// the goal runtime's `set_aggressive` produces (`Mob`).
fn set_aggressive(mob: &mut PathMob, env: &mut BrainEnv<'_>, aggressive: bool) {
    if mob.aggressive != aggressive {
        mob.aggressive = aggressive;
        env.actions.push(AiAction::SetAggressive(aggressive));
    }
}

/// `LivingEntity.startUsingItem(MAIN_HAND)` — the body mirror plus the
/// `DATA_LIVING_ENTITY_FLAGS` action (`LivingEntity`).
fn start_using_main_hand(mob: &mut PathMob, env: &mut BrainEnv<'_>) {
    mob.is_using_item = true;
    mob.use_item_ticks = 0;
    mob.use_item_hand = mc_ai::action::Hand::MainHand;
    mob.use_item = mob.main_hand;
    env.actions.push(AiAction::StartUsingItem(mc_ai::action::Hand::MainHand));
}

/// `LivingEntity.stopUsingItem()` (`LivingEntity`).
fn stop_using(mob: &mut PathMob, env: &mut BrainEnv<'_>) {
    mob.is_using_item = false;
    mob.use_item_ticks = 0;
    env.actions.push(AiAction::StopUsingItem(mob.use_item_hand));
}

/// `Mob.isPassenger() ? 2 : 0` — `SpearAttack`, `SpearRetreat`.
fn mount_distance(mob: &PathMob) -> f64 {
    if mob.is_passenger { 2.0 } else { 0.0 }
}

/// `SpearAttack.SpearStatus` read out of the untyped [`MemoryValue::Int`];
/// `orElse(APPROACH)` (`SpearAttack`).
fn spear_status(brain: &Brain) -> i32 {
    match brain.get(MemoryModuleType::SpearStatus) {
        Some(MemoryValue::Int(v)) => *v,
        _ => SPEAR_STATUS_APPROACH,
    }
}

/// `PathMob` → `EntityRef` for the `ATTACK_TARGET` memory.
fn attack_target(brain: &Brain, env: &BrainEnv<'_>) -> Option<EntityRef> {
    let id = brain.get_entity(MemoryModuleType::AttackTarget)?;
    env.entity(id)
}

// ---------------------------------------------------------------------------
// SpearApproach
// ---------------------------------------------------------------------------

/// `SpearApproach` (`SpearApproach`): walk toward the target until
/// inside `approachDistance`, then hand over to `SpearAttack`.
pub struct SpearApproach {
    pub speed_modifier_when_repositioning: f64,
    pub approach_distance_sq: f64,
    status: BehaviorStatus,
}

impl SpearApproach {
    /// `new SpearApproach(1.0, 10.0F)` — `PiglinAi`.
    pub fn new(speed_modifier_when_repositioning: f64, approach_distance: f32) -> Self {
        Self {
            speed_modifier_when_repositioning,
            approach_distance_sq: f64::from(approach_distance * approach_distance),
            status: BehaviorStatus::Stopped,
        }
    }

    /// `farEnough` (`SpearApproach`).
    fn far_enough(&self, mob: &PathMob, target: &EntityRef) -> bool {
        mob.distance_to_sqr_ref(target) > self.approach_distance_sq
    }
}

impl BehaviorControl for SpearApproach {
    fn status(&self) -> BehaviorStatus {
        self.status
    }

    fn required_memories(&self) -> Vec<MemoryModuleType> {
        // `super(Map.of(SPEAR_STATUS, VALUE_ABSENT))` (`SpearApproach`).
        vec![MemoryModuleType::SpearStatus]
    }

    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        _timestamp: i64,
    ) -> bool {
        // `Behavior.tryStart`: entry condition then `checkExtraStartConditions`.
        if brain.has_memory(MemoryModuleType::SpearStatus) {
            return false;
        }
        let target = attack_target(brain, env);
        if !(able_to_attack(mob, target.as_ref()) && !mob.is_using_item) {
            return false;
        }
        self.status = BehaviorStatus::Running;
        // `start` (`SpearApproach`).
        set_aggressive(mob, env, true);
        brain.set(
            MemoryModuleType::SpearStatus,
            MemoryValue::Int(SPEAR_STATUS_APPROACH),
        );
        true
    }

    fn tick_or_stop(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) {
        // `timedOut` is `false` (`SpearApproach`).
        let target = attack_target(brain, env);
        let still = able_to_attack(mob, target.as_ref())
            && target.as_ref().is_some_and(|t| self.far_enough(mob, t));
        if still {
            let target = target.unwrap();
            // `EntityTracker(target, true)` → `LookTarget::entity`.
            brain.set(
                MemoryModuleType::LookTarget,
                MemoryValue::LookTarget(LookTarget::entity(&target)),
            );
            let speed = f64::from(mob.vehicle_charge_speed) * self.speed_modifier_when_repositioning;
            env.nav.move_to_entity(env.world, mob, &target, speed);
        } else {
            self.do_stop(brain, mob, env, timestamp);
        }
    }

    fn do_stop(
        &mut self,
        brain: &mut Brain,
        _mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        _timestamp: i64,
    ) {
        self.status = BehaviorStatus::Stopped;
        // `stop` (`SpearApproach`).
        env.nav.stop();
        brain.set(
            MemoryModuleType::SpearStatus,
            MemoryValue::Int(SPEAR_STATUS_CHARGING),
        );
    }

    fn debug_string(&self) -> &'static str {
        "SpearApproach"
    }
}

// ---------------------------------------------------------------------------
// SpearAttack
// ---------------------------------------------------------------------------

/// `SpearAttack` (`SpearAttack`): charge the spear (the kinetic
/// use) while running the target down, then break off to a reposition point.
pub struct SpearAttack {
    pub speed_modifier_when_charging: f64,
    pub speed_modifier_when_repositioning: f64,
    pub target_in_range_radius_sq: f64,
    status: BehaviorStatus,
}

impl SpearAttack {
    /// `new SpearAttack(1.0, 1.0, 2.0F)` — `PiglinAi`.
    pub fn new(
        speed_modifier_when_charging: f64,
        speed_modifier_when_repositioning: f64,
        target_in_range_radius: f32,
    ) -> Self {
        Self {
            speed_modifier_when_charging,
            speed_modifier_when_repositioning,
            target_in_range_radius_sq: f64::from(target_in_range_radius * target_in_range_radius),
            status: BehaviorStatus::Stopped,
        }
    }

    /// `SPEAR_ENGAGE_TIME` countdown value, `orElse(0)` (`SpearAttack`).
    fn engage_time(brain: &Brain) -> i32 {
        match brain.get(MemoryModuleType::SpearEngageTime) {
            Some(MemoryValue::Int(v)) => *v,
            _ => 0,
        }
    }
}

impl BehaviorControl for SpearAttack {
    fn status(&self) -> BehaviorStatus {
        self.status
    }

    fn required_memories(&self) -> Vec<MemoryModuleType> {
        // `super(Map.of(SPEAR_STATUS, VALUE_PRESENT))` (`SpearAttack`).
        vec![MemoryModuleType::SpearStatus]
    }

    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        _timestamp: i64,
    ) -> bool {
        if !brain.has_memory(MemoryModuleType::SpearStatus) {
            return false;
        }
        // `checkExtraStartConditions` (`SpearAttack`).
        if spear_status(brain) != SPEAR_STATUS_CHARGING {
            return false;
        }
        let target = attack_target(brain, env);
        if !(able_to_attack(mob, target.as_ref()) && !mob.is_using_item) {
            return false;
        }
        self.status = BehaviorStatus::Running;
        // `start` (`SpearAttack`).
        set_aggressive(mob, env, true);
        brain.set(
            MemoryModuleType::SpearEngageTime,
            MemoryValue::Int(kinetic_use_duration(mob)),
        );
        brain.erase(MemoryModuleType::SpearChargePosition);
        start_using_main_hand(mob, env);
        true
    }

    fn tick_or_stop(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) {
        // `canStillUse` (`SpearAttack`) — the engage countdown is a
        // hard gate, the status/target check the rolling one.
        let target = attack_target(brain, env);
        let still = Self::engage_time(brain) > 0 && able_to_attack(mob, target.as_ref());
        if !still {
            self.do_stop(brain, mob, env, timestamp);
            return;
        }
        let target = target.unwrap();
        let target_dist_sq = mob.distance_to_sqr_ref(&target);
        let speed = f64::from(mob.vehicle_charge_speed);
        let mount_distance = mount_distance(mob);

        brain.set(
            MemoryModuleType::LookTarget,
            MemoryValue::LookTarget(LookTarget::entity(&target)),
        );
        brain.set(
            MemoryModuleType::SpearEngageTime,
            MemoryValue::Int(Self::engage_time(brain) - 1),
        );

        match brain.get(MemoryModuleType::SpearChargePosition).cloned() {
            Some(MemoryValue::Vec3(away)) => {
                // Charge position present: back off to it (`SpearAttack`).
                env.nav.move_to_xyz(
                    env.world,
                    mob,
                    away.x,
                    away.y,
                    away.z,
                    speed * self.speed_modifier_when_repositioning,
                );
                if env.nav.is_done() {
                    brain.erase(MemoryModuleType::SpearChargePosition);
                }
            }
            _ => {
                // Run the target down; pick a reposition point on arrival
                // (`SpearAttack`).
                env.nav.move_to_entity(
                    env.world,
                    mob,
                    &target,
                    speed * self.speed_modifier_when_charging,
                );
                if target_dist_sq < self.target_in_range_radius_sq || env.nav.is_done() {
                    let distance = target_dist_sq.sqrt();
                    let new_away = LandRandomPos::get_pos_away_from(
                        mob,
                        env.world,
                        env.rng,
                        (MIN_REPOSITION_DISTANCE + mount_distance - distance).max(0.0),
                        (MAX_REPOSITION_DISTANCE + mount_distance - distance).max(1.0),
                        REPOSITION_VERTICAL_DISTANCE,
                        target.pos,
                    );
                    // `setMemory(SPEAR_CHARGE_POSITION, newAwayPos)` — vanilla
                    // stores the nullable result and the accessor erases on
                    // null.
                    brain.set_or_erase(
                        MemoryModuleType::SpearChargePosition,
                        new_away.map(MemoryValue::Vec3),
                    );
                }
            }
        }
    }

    fn do_stop(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        _timestamp: i64,
    ) {
        self.status = BehaviorStatus::Stopped;
        // `stop` (`SpearAttack`).
        env.nav.stop();
        stop_using(mob, env);
        brain.erase(MemoryModuleType::SpearChargePosition);
        brain.erase(MemoryModuleType::SpearEngageTime);
        brain.set(
            MemoryModuleType::SpearStatus,
            MemoryValue::Int(SPEAR_STATUS_RETREAT),
        );
    }

    fn debug_string(&self) -> &'static str {
        "SpearAttack"
    }
}

// ---------------------------------------------------------------------------
// SpearRetreat
// ---------------------------------------------------------------------------

/// `SpearRetreat` (`SpearRetreat`): after a charge, back off 9-11
/// blocks for at most 100 ticks, then clear the status so the cycle restarts
/// at `SpearApproach`.
pub struct SpearRetreat {
    pub speed_modifier_when_repositioning: f64,
    status: BehaviorStatus,
    /// `Behavior(entry, 100)`'s duration window (`SpearRetreat`).
    end_timestamp: i64,
}

impl SpearRetreat {
    /// `new SpearRetreat(1.0)` — `PiglinAi`.
    pub fn new(speed_modifier_when_repositioning: f64) -> Self {
        Self {
            speed_modifier_when_repositioning,
            status: BehaviorStatus::Stopped,
            end_timestamp: 0,
        }
    }

    /// `SPEAR_FLEEING_TIME` read, `orElse(100)`/`orElse(0)` at the two call
    /// sites (`SpearRetreat`).
    fn fleeing_time(brain: &Brain, default: i32) -> i32 {
        match brain.get(MemoryModuleType::SpearFleeingTime) {
            Some(MemoryValue::Int(v)) => *v,
            _ => default,
        }
    }
}

impl BehaviorControl for SpearRetreat {
    fn status(&self) -> BehaviorStatus {
        self.status
    }

    fn required_memories(&self) -> Vec<MemoryModuleType> {
        vec![MemoryModuleType::SpearStatus]
    }

    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        if !brain.has_memory(MemoryModuleType::SpearStatus) {
            return false;
        }
        // `checkExtraStartConditions` (`SpearRetreat`).
        let target = attack_target(brain, env);
        if !(able_to_attack(mob, target.as_ref()) && !mob.is_using_item) {
            return false;
        }
        if spear_status(brain) != SPEAR_STATUS_RETREAT {
            return false;
        }
        let target = target.unwrap();
        let distance = mob.distance_to_sqr_ref(&target).sqrt();
        let mount_distance = mount_distance(mob);
        let away = LandRandomPos::get_pos_away_from(
            mob,
            env.world,
            env.rng,
            (MIN_COOLDOWN_DISTANCE + mount_distance - distance).max(0.0),
            (MAX_COOLDOWN_DISTANCE + mount_distance - distance).max(1.0),
            REPOSITION_VERTICAL_DISTANCE,
            target.pos,
        );
        let Some(away) = away else { return false };
        self.status = BehaviorStatus::Running;
        brain.set(
            MemoryModuleType::SpearFleeingPosition,
            MemoryValue::Vec3(away),
        );
        // `start`: aggressive plus the fleeing clock at 0 (`SpearRetreat`).
        set_aggressive(mob, env, true);
        brain.set(MemoryModuleType::SpearFleeingTime, MemoryValue::Int(0));
        // `Behavior(entry, 100)`: `endTimestamp = timestamp + 100`.
        self.end_timestamp = timestamp + i64::from(MAX_FLEEING_TIME);
        true
    }

    fn tick_or_stop(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) {
        // `timedOut` (`Behavior`): `timestamp > endTimestamp`.
        let timed_out = timestamp > self.end_timestamp;
        let target = attack_target(brain, env);
        let still = !timed_out
            && Self::fleeing_time(brain, MAX_FLEEING_TIME) < MAX_FLEEING_TIME
            && matches!(
                brain.get(MemoryModuleType::SpearFleeingPosition),
                Some(MemoryValue::Vec3(_))
            )
            && !env.nav.is_done()
            && able_to_attack(mob, target.as_ref());
        if !still {
            self.do_stop(brain, mob, env, timestamp);
            return;
        }
        let target = target.unwrap();
        let speed = f64::from(mob.vehicle_charge_speed) * self.speed_modifier_when_repositioning;
        brain.set(
            MemoryModuleType::LookTarget,
            MemoryValue::LookTarget(LookTarget::entity(&target)),
        );
        brain.set(
            MemoryModuleType::SpearFleeingTime,
            MemoryValue::Int(Self::fleeing_time(brain, 0) + 1),
        );
        if let Some(MemoryValue::Vec3(flee)) = brain.get(MemoryModuleType::SpearFleeingPosition).cloned() {
            env.nav
                .move_to_xyz(env.world, mob, flee.x, flee.y, flee.z, speed);
        }
    }

    fn do_stop(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        _timestamp: i64,
    ) {
        self.status = BehaviorStatus::Stopped;
        // `stop` (`SpearRetreat`).
        env.nav.stop();
        set_aggressive(mob, env, false);
        stop_using(mob, env);
        brain.erase(MemoryModuleType::SpearFleeingTime);
        brain.erase(MemoryModuleType::SpearFleeingPosition);
        brain.erase(MemoryModuleType::SpearStatus);
    }

    fn debug_string(&self) -> &'static str {
        "SpearRetreat"
    }
}

/// `PiglinAi`'s insertion order into `Activity.FIGHT`'s list:
/// `SpearApproach(1.0, 10.0F)`, `SpearAttack(1.0, 1.0, 2.0F)`,
/// `SpearRetreat(1.0)`. Built in one place so the brain table and the tests
/// cannot drift apart.
pub fn fight_behaviors() -> Vec<Box<dyn BehaviorControl>> {
    vec![
        Box::new(SpearApproach::new(1.0, 10.0)),
        Box::new(SpearAttack::new(1.0, 1.0, 2.0)),
        Box::new(SpearRetreat::new(1.0)),
    ]
}
