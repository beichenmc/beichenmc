//! `Guardian` goals — `Guardian`.
//!
//! Vanilla anchor: `Guardian.GuardianAttackGoal` (`Guardian`).

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};

/// `Guardian.GuardianAttackGoal` — `Guardian`.
///
/// The laser: `start` sets `attackTime = -10`; the goal counts up to the
/// attack duration (80 for a guardian, 60 for the elder), at `0` it sets the
/// active attack target (metadata 17) and broadcasts entity event 21, and at
/// the duration it deals the `indirectMagic` damage plus the melee
/// `doHurtTarget`.
///
/// Documented omissions: `randomStrollGoal.trigger()` on `stop`/hurt is not
/// reachable from a goal (the stroll goal instance lives in the selector) —
/// the stroll interval is unchanged after an attack.
pub struct GuardianAttackGoal {
    attack_time: i32,
    elder: bool,
}

impl GuardianAttackGoal {
    /// `new GuardianAttackGoal(guardian)`; `elder` = `guardian instanceof
    /// ElderGuardian` (`Guardian`).
    pub fn new(elder: bool) -> Self {
        Self { attack_time: 0, elder }
    }

    /// `getAttackDuration()` — 80 (`Guardian`) / 60
    /// (`ElderGuardian`).
    fn attack_duration(&self) -> i32 {
        if self.elder { 60 } else { 80 }
    }
}

impl Goal for GuardianAttackGoal {
    /// `canUse` (`Guardian`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.as_ref().map(|t| t.is_alive).unwrap_or(false)
    }

    /// `canContinueToUse` (`Guardian`): the elder never gives
    /// up; a plain guardian drops a target inside the 3-block melee range.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.elder {
            return true;
        }
        let Some(target) = ctx.mob.target.clone() else { return false };
        ctx.mob.distance_to_sqr_ref(&target) > 9.0
    }

    /// `start` (`Guardian`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.attack_time = -10;
        ctx.nav.stop();
        if let Some(target) = ctx.mob.target.clone() {
            ctx.controls.look_control.set_look_at_target(&target, 90.0, 90.0);
        }
    }

    /// `stop` (`Guardian`): clear the active attack target and
    /// the target itself.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetGuardianAttackTarget(0));
        ctx.set_target(None);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `tick` (`Guardian`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.mob.target.clone() else { return };
        let target = ctx.live(&target);
        ctx.nav.stop();
        ctx.controls.look_control.set_look_at_target(&target, 90.0, 90.0);
        if !ctx.has_line_of_sight(&target) {
            ctx.set_target(None);
            return;
        }
        self.attack_time += 1;
        if self.attack_time == 0 {
            ctx.actions.push(AiAction::SetGuardianAttackTarget(target.id));
            // `if (!isSilent()) broadcastEntityEvent(this, (byte)21)`.
            ctx.actions.push(AiAction::EntityEvent(mc_data::entity_event::GUARDIAN_ATTACK_SOUND));
        } else if self.attack_time >= self.attack_duration() {
            ctx.actions.push(AiAction::GuardianAttack { target: target.id });
            ctx.set_target(None);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}
