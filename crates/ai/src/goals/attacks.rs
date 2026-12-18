//! `MeleeAttackGoal`, `ZombieAttackGoal`, `RangedBowAttackGoal`,
//! `RangedCrossbowAttackGoal`, `LeapAtTargetGoal`.
//! `goal* Java`.

use mc_data::math::Vec3;

use crate::action::{AiAction, Hand};
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::pathfinder::Path;
use crate::world::EntityRef;

use super::vanilla_item;

/// `MeleeAttackGoal` — `MeleeAttackGoal`.
pub struct MeleeAttackGoal {
    speed_modifier: f64,
    following_target_even_if_not_seen: bool,
    path: Option<Path>,
    pathed_target_x: f64,
    pathed_target_y: f64,
    pathed_target_z: f64,
    ticks_until_next_path_recalculation: i32,
    ticks_until_next_attack: i32,
    last_can_use_check: i64,
}

impl MeleeAttackGoal {
    /// `MeleeAttackGoal.attackInterval` — `MeleeAttackGoal`.
    pub const ATTACK_INTERVAL: i32 = 20;
    /// `MeleeAttackGoal.COOLDOWN_BETWEEN_CAN_USE_CHECKS` — `MeleeAttackGoal`.
    pub const COOLDOWN_BETWEEN_CAN_USE_CHECKS: i64 = 20;

    pub fn new(speed_modifier: f64, following_target_even_if_not_seen: bool) -> Self {
        Self {
            speed_modifier,
            following_target_even_if_not_seen,
            path: None,
            pathed_target_x: 0.0,
            pathed_target_y: 0.0,
            pathed_target_z: 0.0,
            ticks_until_next_path_recalculation: 0,
            ticks_until_next_attack: 0,
            last_can_use_check: 0,
        }
    }

    /// `MeleeAttackGoal.canUse` — `MeleeAttackGoal`.
    fn melee_can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let time = ctx.world.game_time();
        if time - self.last_can_use_check < Self::COOLDOWN_BETWEEN_CAN_USE_CHECKS {
            return false;
        }
        self.last_can_use_check = time;
        let Some(target) = ctx.target() else {
            return false;
        };
        if !target.is_alive {
            return false;
        }
        self.path = ctx.nav.create_path_to_entity(ctx.world, ctx.mob, &target, 0);
        self.path.is_some() || ctx.mob.is_within_melee_attack_range(&target)
    }

    /// `MeleeAttackGoal.canContinueToUse` — `MeleeAttackGoal`.
    fn melee_can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(target) = ctx.target() else {
            return false;
        };
        if !target.is_alive {
            return false;
        }
        if !self.following_target_even_if_not_seen {
            // Keep the goal running in melee range when the path has ended:
            // dropping it there resets the attack cooldown and lets
            // `LookControl` level the head between restarts (the zombie nod).
            return !ctx.nav.is_done()
                || (ctx.mob.is_within_melee_attack_range(&target) && ctx.has_line_of_sight(&target));
        }
        if !ctx.mob.is_within_home_block(target.block_pos()) {
            return false;
        }
        !(target.is_player && (target.is_spectator || target.is_creative))
    }

    /// `MeleeAttackGoal.start` — `MeleeAttackGoal`.
    fn melee_start(&mut self, ctx: &mut GoalCtx<'_>) {
        let path = self.path.take();
        ctx.nav.move_to(ctx.world, ctx.mob, path, self.speed_modifier);
        ctx.set_aggressive(true);
        self.ticks_until_next_path_recalculation = 0;
        self.ticks_until_next_attack = 0;
    }

    /// `MeleeAttackGoal.stop` — `MeleeAttackGoal`.
    fn melee_stop(&mut self, ctx: &mut GoalCtx<'_>) {
        let clear_target = ctx
            .target()
            .map(|t| t.is_player && (t.is_creative || t.is_spectator))
            .unwrap_or(true);
        if clear_target {
            ctx.set_target(None);
        }
        ctx.set_aggressive(false);
        ctx.nav.stop();
    }

    /// `MeleeAttackGoal.tick` — `MeleeAttackGoal`.
    fn melee_tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.target() else {
            return;
        };
        ctx.controls
            .look_control
            .set_look_at_target(&target, 30.0, 30.0);
        self.ticks_until_next_path_recalculation =
            (self.ticks_until_next_path_recalculation - 1).max(0);
        let has_los = self.following_target_even_if_not_seen || ctx.has_line_of_sight(&target);
        if has_los
            && self.ticks_until_next_path_recalculation <= 0
            && (self.pathed_target_x == 0.0 && self.pathed_target_y == 0.0 && self.pathed_target_z == 0.0
                || target.distance_to_sqr(Vec3::new(
                    self.pathed_target_x,
                    self.pathed_target_y,
                    self.pathed_target_z,
                )) >= 1.0
                || ctx.random.next_float() < 0.05)
        {
            self.pathed_target_x = target.pos.x;
            self.pathed_target_y = target.pos.y;
            self.pathed_target_z = target.pos.z;
            self.ticks_until_next_path_recalculation = 4 + ctx.random.next_int(7);
            let target_distance_sqr = ctx.mob.distance_to_sqr_ref(&target);
            if target_distance_sqr > 1024.0 {
                self.ticks_until_next_path_recalculation += 10;
            } else if target_distance_sqr > 256.0 {
                self.ticks_until_next_path_recalculation += 5;
            }

            if !ctx.nav.move_to_entity_reach(ctx.world, ctx.mob, &target, 0, self.speed_modifier) {
                self.ticks_until_next_path_recalculation += 15;
            }

            self.ticks_until_next_path_recalculation =
                self.adjusted_tick_delay(self.ticks_until_next_path_recalculation);
        }

        self.ticks_until_next_attack = (self.ticks_until_next_attack - 1).max(0);
        self.check_and_perform_attack(ctx, &target);
    }

    /// `MeleeAttackGoal.checkAndPerformAttack` — `MeleeAttackGoal`.
    fn check_and_perform_attack(&mut self, ctx: &mut GoalCtx<'_>, target: &EntityRef) {
        if self.can_perform_attack(ctx, target) {
            self.reset_attack_cooldown();
            ctx.swing(Hand::MainHand);
            ctx.actions.push(AiAction::MeleeAttack { target: target.id });
        }
    }

    /// `MeleeAttackGoal.resetAttackCooldown` — `MeleeAttackGoal`.
    fn reset_attack_cooldown(&mut self) {
        self.ticks_until_next_attack = self.adjusted_tick_delay(Self::ATTACK_INTERVAL);
    }

    /// `MeleeAttackGoal.isTimeToAttack` — `MeleeAttackGoal`.
    pub fn is_time_to_attack(&self) -> bool {
        self.ticks_until_next_attack <= 0
    }

    /// `MeleeAttackGoal.canPerformAttack` — `MeleeAttackGoal`.
    fn can_perform_attack(&self, ctx: &GoalCtx<'_>, target: &EntityRef) -> bool {
        self.is_time_to_attack()
            && ctx.mob.is_within_melee_attack_range(target)
            && ctx.has_line_of_sight(target)
    }

    /// `MeleeAttackGoal.getTicksUntilNextAttack` — `MeleeAttackGoal`.
    pub fn ticks_until_next_attack(&self) -> i32 {
        self.ticks_until_next_attack
    }

    /// `MeleeAttackGoal.getAttackInterval` — `MeleeAttackGoal`.
    pub fn attack_interval(&self) -> i32 {
        self.adjusted_tick_delay(Self::ATTACK_INTERVAL)
    }
}

impl Goal for MeleeAttackGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.melee_can_use(ctx)
    }
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.melee_can_continue_to_use(ctx)
    }
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.melee_start(ctx);
    }
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.melee_stop(ctx);
    }
    fn requires_update_every_tick(&self) -> bool {
        true
    }
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.melee_tick(ctx);
    }
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `ZombieAttackGoal` — `ZombieAttackGoal` (a `MeleeAttackGoal` that
/// raises the arms while the next hit is less than half the interval away).
pub struct ZombieAttackGoal {
    inner: MeleeAttackGoal,
    raise_arm_ticks: i32,
}

impl ZombieAttackGoal {
    pub fn new(speed_modifier: f64, track_target: bool) -> Self {
        Self {
            inner: MeleeAttackGoal::new(speed_modifier, track_target),
            raise_arm_ticks: 0,
        }
    }
}

impl Goal for ZombieAttackGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx)
    }
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
        self.raise_arm_ticks = 0;
    }
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
        ctx.set_aggressive(false);
    }
    fn requires_update_every_tick(&self) -> bool {
        true
    }
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
        self.raise_arm_ticks += 1;
        if self.raise_arm_ticks >= 5
            && self.inner.ticks_until_next_attack() < self.inner.attack_interval() / 2
        {
            ctx.set_aggressive(true);
        } else {
            ctx.set_aggressive(false);
        }
    }
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `RangedBowAttackGoal` — `RangedBowAttackGoal`.
pub struct RangedBowAttackGoal {
    speed_modifier: f64,
    attack_interval_min: i32,
    attack_radius_sqr: f32,
    attack_time: i32,
    see_time: i32,
    strafing_clockwise: bool,
    strafing_backwards: bool,
    strafing_time: i32,
}

impl RangedBowAttackGoal {
    pub fn new(speed_modifier: f64, attack_interval_min: i32, attack_radius: f32) -> Self {
        Self {
            speed_modifier,
            attack_interval_min,
            attack_radius_sqr: attack_radius * attack_radius,
            attack_time: -1,
            see_time: 0,
            strafing_clockwise: false,
            strafing_backwards: false,
            strafing_time: -1,
        }
    }

    /// `RangedBowAttackGoal.setMinAttackInterval` — `RangedBowAttackGoal`.
    pub fn set_min_attack_interval(&mut self, ticks: i32) {
        self.attack_interval_min = ticks;
    }

    /// Harness hook (`parity-probe mob_combat`): seeds the goal's private counters, in `RangedBowAttackGoal`'s
    /// field order (`seeTime`, `attackTime`, `strafingTime`, `strafingClockwise`, `strafingBackwards`).
    pub fn seed_parity_state(&mut self, see_time: i32, attack_time: i32, strafing_time: i32, clockwise: bool, backwards: bool) {
        self.see_time = see_time;
        self.attack_time = attack_time;
        self.strafing_time = strafing_time;
        self.strafing_clockwise = clockwise;
        self.strafing_backwards = backwards;
    }

    /// Harness hook (`parity-probe mob_combat`): the counters as `(seeTime, attackTime, strafingTime, clockwise, backwards)`.
    pub fn parity_state(&self) -> (i32, i32, i32, bool, bool) {
        (self.see_time, self.attack_time, self.strafing_time, self.strafing_clockwise, self.strafing_backwards)
    }

    /// `RangedBowAttackGoal.isHoldingBow` — `RangedBowAttackGoal`.
    fn is_holding_bow(ctx: &GoalCtx<'_>) -> bool {
        let bow = vanilla_item("minecraft:bow");
        ctx.mob.main_hand == bow || ctx.mob.off_hand == bow
    }

    /// `ProjectileUtil.getWeaponHoldingHand` — `ProjectileUtil`.
    fn weapon_holding_hand(ctx: &GoalCtx<'_>) -> Hand {
        if ctx.mob.main_hand == vanilla_item("minecraft:bow") {
            Hand::MainHand
        } else {
            Hand::OffHand
        }
    }
}

impl Goal for RangedBowAttackGoal {
    /// `RangedBowAttackGoal.canUse` — `RangedBowAttackGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.target().is_some() && Self::is_holding_bow(ctx)
    }

    /// `RangedBowAttackGoal.canContinueToUse` — `RangedBowAttackGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        (self.can_use(ctx) || !ctx.nav.is_done()) && Self::is_holding_bow(ctx)
    }

    /// `RangedBowAttackGoal.start` — `RangedBowAttackGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_aggressive(true);
    }

    /// `RangedBowAttackGoal.stop` — `RangedBowAttackGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_aggressive(false);
        self.see_time = 0;
        self.attack_time = -1;
        ctx.stop_using_item();
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `RangedBowAttackGoal.tick` — `RangedBowAttackGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.target() else {
            return;
        };
        let target_dist_sqr = ctx.mob.distance_to_sqr_ref(&target);
        let has_line_of_sight = ctx.has_line_of_sight(&target);
        let had_line_of_sight = self.see_time > 0;
        if has_line_of_sight != had_line_of_sight {
            self.see_time = 0;
        }

        if has_line_of_sight {
            self.see_time += 1;
        } else {
            self.see_time -= 1;
        }

        // `!(targetDistSqr > this.attackRadiusSqr)`: the double distance against the float radius, both promoted to double.
        if !(target_dist_sqr > self.attack_radius_sqr as f64) && self.see_time >= 20 {
            ctx.nav.stop();
            self.strafing_time += 1;
        } else {
            ctx.nav.move_to_entity(ctx.world, ctx.mob, &target, self.speed_modifier);
            self.strafing_time = -1;
        }

        if self.strafing_time >= 20 {
            if ctx.random.next_float() < 0.3 {
                self.strafing_clockwise = !self.strafing_clockwise;
            }
            if ctx.random.next_float() < 0.3 {
                self.strafing_backwards = !self.strafing_backwards;
            }
            self.strafing_time = 0;
        }

        if self.strafing_time > -1 {
            if target_dist_sqr > (self.attack_radius_sqr * 0.75) as f64 {
                self.strafing_backwards = false;
            } else if target_dist_sqr < (self.attack_radius_sqr * 0.25) as f64 {
                self.strafing_backwards = true;
            }

            ctx.controls.move_control.strafe(
                if self.strafing_backwards { -0.5 } else { 0.5 },
                if self.strafing_clockwise { 0.5 } else { -0.5 },
            );
            // `getControlledVehicle() instanceof Mob vehicle -> vehicle.lookAt(..)`
            // is omitted: `PathMob` has no vehicle link in this port.
            ctx.mob.look_at(&target, 30.0, 30.0);
        } else {
            ctx.controls
                .look_control
                .set_look_at_target(&target, 30.0, 30.0);
        }

        if ctx.mob.is_using_item {
            if !has_line_of_sight && self.see_time < -60 {
                ctx.stop_using_item();
            } else if has_line_of_sight {
                let pull_time = ctx.mob.use_item_ticks;
                if pull_time >= 20 {
                    ctx.stop_using_item();
                    ctx.actions.push(AiAction::ShootArrow {
                        target: target.id,
                        power: bow_power_for_time(pull_time),
                    });
                    self.attack_time = self.attack_interval_min;
                }
            }
        } else {
            self.attack_time -= 1;
            if self.attack_time <= 0 && self.see_time >= -60 {
                let hand = Self::weapon_holding_hand(ctx);
                ctx.start_using_item(hand);
            }
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `BowItem.getPowerForTime(int)` — `BowItem`.
pub fn bow_power_for_time(time: i32) -> f32 {
    let mut f = time as f32 / 20.0;
    f = (f * f + f * 2.0) / 3.0;
    if f > 1.0 { 1.0 } else { f }
}

/// `RangedCrossbowAttackGoal` — `RangedCrossbowAttackGoal`.
pub struct RangedCrossbowAttackGoal {
    crossbow_state: CrossbowState,
    speed_modifier: f64,
    attack_radius_sqr: f32,
    see_time: i32,
    attack_delay: i32,
    update_path_delay: i32,
}

/// `RangedCrossbowAttackGoal.CrossbowState` — `RangedCrossbowAttackGoal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrossbowState {
    Uncharged,
    Charging,
    Charged,
    ReadyToAttack,
}

impl RangedCrossbowAttackGoal {
    /// `CrossbowItem.getChargeDuration(stack, shooter)` with no Quick Charge
    /// enchantment: `1.25F * 20` (`CrossbowItem`).
    const CROSSBOW_CHARGE_TICKS: i32 = 25;
    /// `TimeUtil.rangeOfSeconds(1, 2)` — `RangedCrossbowAttackGoal.PATHFINDING_DELAY_RANGE`.
    const PATHFINDING_DELAY_MIN: i32 = 20;
    const PATHFINDING_DELAY_SPAN: i32 = 21;

    pub fn new(speed_modifier: f64, attack_radius: f32) -> Self {
        Self {
            crossbow_state: CrossbowState::Uncharged,
            speed_modifier,
            attack_radius_sqr: attack_radius * attack_radius,
            see_time: 0,
            attack_delay: 0,
            update_path_delay: 0,
        }
    }

    /// `RangedCrossbowAttackGoal.isHoldingCrossbow` — `RangedCrossbowAttackGoal`.
    fn is_holding_crossbow(ctx: &GoalCtx<'_>) -> bool {
        let crossbow = vanilla_item("minecraft:crossbow");
        ctx.mob.main_hand == crossbow || ctx.mob.off_hand == crossbow
    }

    /// `RangedCrossbowAttackGoal.isValidTarget` — `RangedCrossbowAttackGoal`.
    fn is_valid_target(ctx: &GoalCtx<'_>) -> bool {
        ctx.target().map(|t| t.is_alive).unwrap_or(false)
    }

    /// `RangedCrossbowAttackGoal.canRun` — `RangedCrossbowAttackGoal`.
    fn can_run(&self) -> bool {
        self.crossbow_state == CrossbowState::Uncharged
    }
}

impl Goal for RangedCrossbowAttackGoal {
    /// `RangedCrossbowAttackGoal.canUse` — `RangedCrossbowAttackGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::is_valid_target(ctx) && Self::is_holding_crossbow(ctx)
    }

    /// `RangedCrossbowAttackGoal.canContinueToUse` — `RangedCrossbowAttackGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::is_valid_target(ctx)
            && (self.can_use(ctx) || !ctx.nav.is_done())
            && Self::is_holding_crossbow(ctx)
    }

    /// `RangedCrossbowAttackGoal.stop` — `RangedCrossbowAttackGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_aggressive(false);
        ctx.set_target(None);
        self.see_time = 0;
        if ctx.mob.is_using_item {
            ctx.stop_using_item();
        }
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `RangedCrossbowAttackGoal.tick` — `RangedCrossbowAttackGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.target() else {
            return;
        };
        let has_line_of_sight = ctx.has_line_of_sight(&target);
        let had_line_of_sight = self.see_time > 0;
        if has_line_of_sight != had_line_of_sight {
            self.see_time = 0;
        }
        if has_line_of_sight {
            self.see_time += 1;
        } else {
            self.see_time -= 1;
        }

        let distance_to_sqr = ctx.mob.distance_to_sqr_ref(&target);
        let needs_to_move =
            (distance_to_sqr as f32 > self.attack_radius_sqr || self.see_time < 5) && self.attack_delay == 0;
        if needs_to_move {
            self.update_path_delay -= 1;
            if self.update_path_delay <= 0 {
                let speed = if self.can_run() {
                    self.speed_modifier
                } else {
                    self.speed_modifier * 0.5
                };
                ctx.nav.move_to_entity(ctx.world, ctx.mob, &target, speed);
                self.update_path_delay = Self::PATHFINDING_DELAY_MIN
                    + ctx.random.next_int(Self::PATHFINDING_DELAY_SPAN);
            }
        } else {
            self.update_path_delay = 0;
            ctx.nav.stop();
        }

        ctx.controls
            .look_control
            .set_look_at_target(&target, 30.0, 30.0);
        match self.crossbow_state {
            CrossbowState::Uncharged => {
                if !needs_to_move {
                    // `setChargingCrossbow(true)` is client metadata with no
                    // `PathMob` field; the deferred `StartUsingItem` carries it.
                    ctx.start_using_item(Hand::MainHand);
                    self.crossbow_state = CrossbowState::Charging;
                }
            }
            CrossbowState::Charging => {
                if !ctx.mob.is_using_item {
                    self.crossbow_state = CrossbowState::Uncharged;
                }
                let pull_time = ctx.mob.use_item_ticks;
                if pull_time >= Self::CROSSBOW_CHARGE_TICKS {
                    ctx.stop_using_item();
                    ctx.actions.push(AiAction::LoadCrossbow);
                    ctx.actions.push(AiAction::MobSound {
                        name: "minecraft:item.crossbow.loading_end",
                        volume: 1.0,
                        pitch: 1.0,
                    });
                    self.crossbow_state = CrossbowState::Charged;
                    self.attack_delay = 20 + ctx.random.next_int(20);
                }
            }
            CrossbowState::Charged => {
                self.attack_delay -= 1;
                if self.attack_delay == 0 {
                    self.crossbow_state = CrossbowState::ReadyToAttack;
                }
            }
            CrossbowState::ReadyToAttack => {
                if has_line_of_sight {
                    ctx.actions.push(AiAction::ShootCrossbow { target: target.id });
                    self.crossbow_state = CrossbowState::Uncharged;
                }
            }
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `RangedAttackGoal` — `RangedAttackGoal`.
///
/// Weapon-agnostic ranged attack (drowned trident, snow golem snowball, witch
/// potion, ...). The vanilla call `rangedAttackMob.performRangedAttack(target,
/// power)` (`RangedAttackGoal`) becomes a deferred action selected by
/// [`RangedKind`]: the action carries the target and the server resolves the
/// projectile from the mob (the goal has no `&mut Server`). The velocity
/// vanilla passes is `clamp(sqrt(d²) / attackRadius, 0.1, 1.0)`
/// (`RangedAttackGoal`).
///
/// `RangedAttackMob`'s projectile kind: vanilla resolves it inside the mob's
/// `performRangedAttack` override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangedKind {
    /// `Drowned.performRangedAttack` (`Drowned`).
    Trident,
    /// `Witch.performRangedAttack` (`Witch`).
    Potion,
    /// `SnowGolem.performRangedAttack` (`SnowGolem`).
    Snowball,
    /// `Llama.performRangedAttack` (`Llama` → `spit`).
    LlamaSpit,
}

pub struct RangedAttackGoal {
    kind: RangedKind,
    target: Option<EntityRef>,
    attack_time: i32,
    speed_modifier: f64,
    see_time: i32,
    attack_interval_min: i32,
    attack_interval_max: i32,
    attack_radius: f32,
    attack_radius_sqr: f32,
}

impl RangedAttackGoal {
    /// `new RangedAttackGoal(mob, speedModifier, attackInterval, attackRadius)`
    /// — `RangedAttackGoal` (`attackIntervalMin == attackIntervalMax`).
    pub fn new(kind: RangedKind, speed_modifier: f64, attack_interval: i32, attack_radius: f32) -> Self {
        Self::with_interval_range(kind, speed_modifier, attack_interval, attack_interval, attack_radius)
    }

    /// `new RangedAttackGoal(mob, speedModifier, attackIntervalMin, attackIntervalMax, attackRadius)`
    /// — `RangedAttackGoal`.
    pub fn with_interval_range(
        kind: RangedKind,
        speed_modifier: f64,
        attack_interval_min: i32,
        attack_interval_max: i32,
        attack_radius: f32,
    ) -> Self {
        Self {
            kind,
            target: None,
            attack_time: -1,
            speed_modifier,
            see_time: 0,
            attack_interval_min,
            attack_interval_max,
            attack_radius,
            attack_radius_sqr: attack_radius * attack_radius,
        }
    }

    /// `RangedAttackMob.performRangedAttack(target, power)` — the goal has no
    /// knowledge of the weapon, so the deferred action carries only the target
    /// (`RangedAttackGoal`).
    fn perform_ranged_attack(&self, ctx: &mut GoalCtx<'_>, target: &EntityRef, _power: f32) {
        let action = match self.kind {
            RangedKind::Trident => AiAction::ThrowTrident { target: target.id },
            RangedKind::Potion => AiAction::ThrowPotion { target: target.id },
            RangedKind::Snowball => AiAction::ThrowSnowball { target: target.id },
            RangedKind::LlamaSpit => AiAction::SpitAt { target: target.id },
        };
        ctx.actions.push(action);
    }
}

impl Goal for RangedAttackGoal {
    /// `RangedAttackGoal.canUse` — `RangedAttackGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(target) = ctx.target() else {
            return false;
        };
        if !target.is_alive {
            return false;
        }
        self.target = Some(target);
        true
    }

    /// `RangedAttackGoal.canContinueToUse` — `RangedAttackGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.can_use(ctx) {
            return true;
        }
        self.target.as_ref().map(|t| t.is_alive).unwrap_or(false) && !ctx.nav.is_done()
    }

    /// `RangedAttackGoal.stop` — `RangedAttackGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.target = None;
        self.see_time = 0;
        self.attack_time = -1;
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `RangedAttackGoal.tick` — `RangedAttackGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(stored) = self.target else {
            return;
        };
        let target = ctx.live(&stored);
        let target_dist_sqr = ctx.mob.distance_to_sqr_ref(&target);
        let has_line_of_sight = ctx.has_line_of_sight(&target);
        if has_line_of_sight {
            self.see_time += 1;
        } else {
            self.see_time = 0;
        }

        // `if (!(targetDistSqr > this.attackRadiusSqr) && this.seeTime >= 5)`: a double compare against the float square.
        if !(target_dist_sqr > self.attack_radius_sqr as f64) && self.see_time >= 5 {
            ctx.nav.stop();
        } else {
            ctx.nav
                .move_to_entity(ctx.world, ctx.mob, &target, self.speed_modifier);
        }

        ctx.controls
            .look_control
            .set_look_at_target(&target, 30.0, 30.0);
        self.attack_time -= 1;
        if self.attack_time == 0 {
            if !has_line_of_sight {
                return;
            }
            // `(float)Math.sqrt(targetDistSqr) / this.attackRadius`: the sqrt is taken in double, then narrowed.
            let dist = (target_dist_sqr.sqrt() as f32) / self.attack_radius;
            let power = crate::mth::clamp_f32(dist, 0.1, 1.0);
            self.perform_ranged_attack(ctx, &target, power);
            self.attack_time = crate::mth::floor_f32(
                dist * (self.attack_interval_max - self.attack_interval_min) as f32
                    + self.attack_interval_min as f32,
            );
        } else if self.attack_time < 0 {
            // `Mth.lerp(Math.sqrt(targetDistSqr) / this.attackRadius, min, max)`: the first argument is a double, so the
            // double overload runs and `Mth.floor(double)` takes the result.
            let delta = target_dist_sqr.sqrt() / self.attack_radius as f64;
            self.attack_time = crate::mth::floor_f64(lerp_f64(
                delta,
                self.attack_interval_min as f64,
                self.attack_interval_max as f64,
            ));
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `Mth.lerp(double, double, double)` (`Mth`): `p0 + alpha1 * (p1 - p0)`.
#[inline]
fn lerp_f64(delta: f64, start: f64, end: f64) -> f64 {
    start + delta * (end - start)
}

/// `LeapAtTargetGoal` — `LeapAtTargetGoal`.
pub struct LeapAtTargetGoal {
    yd: f32,
    target: Option<EntityRef>,
}

impl LeapAtTargetGoal {
    pub fn new(yd: f32) -> Self {
        Self { yd, target: None }
    }
}

impl Goal for LeapAtTargetGoal {
    /// `LeapAtTargetGoal.canUse` — `LeapAtTargetGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.has_controlling_passenger {
            return false;
        }
        let Some(target) = ctx.target() else {
            return false;
        };
        self.target = Some(target.clone());
        let d = ctx.mob.distance_to_sqr_ref(&target);
        if !(4.0..=16.0).contains(&d) {
            return false;
        }
        ctx.mob.on_ground && ctx.random.next_int(crate::goal::reduced_tick_delay(5)) == 0
    }

    /// `LeapAtTargetGoal.canContinueToUse` — `LeapAtTargetGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.mob.on_ground
    }

    /// `LeapAtTargetGoal.start` — `LeapAtTargetGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        let mut delta = Vec3::new(
            target.pos.x - ctx.mob.pos.x,
            0.0,
            target.pos.z - ctx.mob.pos.z,
        );
        if len_sqr(delta) > 1.0e-7 {
            let len = len_sqr(delta).sqrt();
            delta = Vec3::new(delta.x / len, delta.y / len, delta.z / len);
            delta = Vec3::new(
                delta.x * 0.4 + ctx.mob.delta_movement.x * 0.2,
                delta.y * 0.4 + ctx.mob.delta_movement.y * 0.2,
                delta.z * 0.4 + ctx.mob.delta_movement.z * 0.2,
            );
        }
        ctx.mob.delta_movement = Vec3::new(delta.x, self.yd as f64, delta.z);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Jump, Flag::Move])
    }
}

fn len_sqr(v: Vec3) -> f64 {
    v.x * v.x + v.y * v.y + v.z * v.z
}
