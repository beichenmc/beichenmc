//! `SpearUseGoal` — `SpearUseGoal`: the zombie family's spear
//! charge. `Zombie.addBehaviourGoals` adds it at priority 2 (`Zombie`),
//! `ZombifiedPiglin` at priority 1 (`ZombifiedPiglin`).
//!
//! The charge itself (`KineticWeapon.damageEntities`) runs on the server, in
//! the mob use-item tick that `startUsingItem` arms; this goal only steers the
//! mob into range, starts the use, stops it after the engagement, and backs off.
//!
//! Gap: `mountDistance` is 0. A riding mob (`isPassenger`) would add 2 to the
//! reposition distances, and the port does not model rider-aware charging yet.

use mc_data::math::Vec3;
use mc_rules::spear::SpearComponents;

use crate::action::Hand;
use crate::goal::{Flag, Flags, Goal, GoalCtx, reduced_tick_delay};
use crate::util::LandRandomPos;

/// `SpearUseGoal.MAX_FLEEING_TIME = reducedTickDelay(100)` (`SpearUseGoal`).
const MAX_FLEEING_TIME: i32 = 50;

/// The spear items (`minecraft:*_spear`, `items.json`). Only these can carry
/// `kinetic_weapon`, so the component parse runs for them alone.
const SPEARS: [&str; 7] = [
    "minecraft:wooden_spear",
    "minecraft:stone_spear",
    "minecraft:copper_spear",
    "minecraft:iron_spear",
    "minecraft:golden_spear",
    "minecraft:diamond_spear",
    "minecraft:netherite_spear",
];

/// `SpearUseGoal.SpearUseState` (`SpearUseGoal`).
struct SpearUseState {
    engage_time: i32,
    fleeing_time: i32,
    away_pos: Option<Vec3>,
    done: bool,
}

impl SpearUseState {
    fn new() -> Self {
        Self { engage_time: -1, fleeing_time: -1, away_pos: None, done: false }
    }
    /// `notEngagedYet()` — `engageTime < 0`.
    fn not_engaged_yet(&self) -> bool {
        self.engage_time < 0
    }
    fn start_engagement(&mut self, spear_down_time: i32) {
        self.engage_time = spear_down_time;
    }
    /// `tickAndCheckEngagement()` — true on the tick the countdown ends.
    fn tick_and_check_engagement(&mut self) -> bool {
        if self.engage_time > 0 {
            self.engage_time -= 1;
            if self.engage_time == 0 {
                return true;
            }
        }
        false
    }
    /// `tickAndCheckFleeing()` — true once the flee window has run out.
    fn tick_and_check_fleeing(&mut self) -> bool {
        if self.fleeing_time > 0 {
            self.fleeing_time += 1;
            if self.fleeing_time > MAX_FLEEING_TIME {
                self.done = true;
                return true;
            }
        }
        false
    }
}

/// `SpearUseGoal<T extends Monster>` for the zombie family.
pub struct SpearUseGoal {
    speed_modifier_when_charging: f64,
    speed_modifier_when_repositioning: f64,
    approach_distance_sq: f64,
    target_in_range_radius_sq: f64,
    state: Option<SpearUseState>,
}

impl SpearUseGoal {
    /// `new SpearUseGoal(mob, charge, reposition, approachDistance, targetInRangeRadius)`.
    pub fn new(
        speed_modifier_when_charging: f64,
        speed_modifier_when_repositioning: f64,
        approach_distance: f32,
        target_in_range_radius: f32,
    ) -> Self {
        Self {
            speed_modifier_when_charging,
            speed_modifier_when_repositioning,
            approach_distance_sq: f64::from(approach_distance * approach_distance),
            target_in_range_radius_sq: f64::from(target_in_range_radius * target_in_range_radius),
            state: None,
        }
    }

    /// `getKineticWeaponUseDuration()` for the held spear, or `None` when the
    /// main hand is not a kinetic weapon: `reducedTickDelay(computeDamageUseDuration)`.
    fn engagement_ticks(ctx: &GoalCtx<'_>) -> Option<i32> {
        let item = ctx.mob.main_hand;
        if !SPEARS.contains(&item.name()) {
            return None;
        }
        let kinetic = SpearComponents::for_item(item).kinetic.as_ref()?;
        Some(reduced_tick_delay(kinetic.compute_damage_use_duration()))
    }

    /// `ableToAttack()` — `target != null && mainHand.has(KINETIC_WEAPON)`.
    fn able_to_attack(ctx: &GoalCtx<'_>) -> bool {
        ctx.target().is_some() && Self::engagement_ticks(ctx).is_some()
    }
}

impl Goal for SpearUseGoal {
    /// `canUse` — `ableToAttack() && !mob.isUsingItem()`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::able_to_attack(ctx) && !ctx.mob.is_using_item
    }

    /// `canContinueToUse` — `state != null && !state.done && ableToAttack()`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.state.as_ref().is_some_and(|s| !s.done) && Self::able_to_attack(ctx)
    }

    /// `start` — `setAggressive(true)`, fresh state.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_aggressive(true);
        self.state = Some(SpearUseState::new());
    }

    /// `stop` — `navigation.stop()`, `setAggressive(false)`, drop the state, `stopUsingItem()`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
        ctx.set_aggressive(false);
        self.state = None;
        ctx.stop_using_item();
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }

    /// `tick` — `SpearUseGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let charge = self.speed_modifier_when_charging;
        let reposition = self.speed_modifier_when_repositioning;
        let approach_sq = self.approach_distance_sq;
        let in_range_sq = self.target_in_range_radius_sq;
        let Some(target) = ctx.target() else { return };
        let Some(state) = self.state.as_mut() else { return };

        let target_dist_sq = ctx.mob.distance_to_sqr_ref(&target);
        ctx.mob.look_at(&target, 30.0, 30.0);
        ctx.controls.look_control.set_look_at_target(&target, 30.0, 30.0);

        if state.not_engaged_yet() {
            if target_dist_sq > approach_sq {
                ctx.nav.move_to_entity(ctx.world, ctx.mob, &target, reposition);
                return;
            }
            // `startEngagement(getKineticWeaponUseDuration())`, then `startUsingItem(MAIN_HAND)`.
            let ticks = Self::engagement_ticks(ctx).unwrap_or(0);
            state.start_engagement(ticks);
            ctx.start_using_item(Hand::MainHand);
        }

        // `mountDistance` is 0 (see the module gap note).
        if state.tick_and_check_engagement() {
            ctx.stop_using_item();
            let distance = target_dist_sq.sqrt();
            state.away_pos = LandRandomPos::get_pos_away_from(
                ctx.mob,
                ctx.world,
                ctx.random,
                (9.0 - distance).max(0.0),
                (11.0 - distance).max(1.0),
                7,
                target.pos,
            );
            state.fleeing_time = 1;
        }

        if state.tick_and_check_fleeing() {
            return;
        }
        if let Some(away) = state.away_pos {
            ctx.nav.move_to_xyz(ctx.world, ctx.mob, away.x, away.y, away.z, reposition);
            if ctx.nav_done() {
                if state.fleeing_time > 0 {
                    state.done = true;
                    return;
                }
                state.away_pos = None;
            }
        } else {
            ctx.nav.move_to_entity(ctx.world, ctx.mob, &target, charge);
            if target_dist_sq < in_range_sq || ctx.nav_done() {
                let distance = target_dist_sq.sqrt();
                state.away_pos = LandRandomPos::get_pos_away_from(
                    ctx.mob,
                    ctx.world,
                    ctx.random,
                    (6.0 - distance).max(0.0),
                    (7.0 - distance).max(1.0),
                    7,
                    target.pos,
                );
            }
        }
    }
}
