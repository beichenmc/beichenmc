//! `Shulker` goals — `Shulker`.
//!
//! Vanilla anchors: `Shulker.ShulkerAttackGoal` (`Shulker`),
//! `Shulker.ShulkerPeekGoal`. The `ShulkerLookControl`
//!  and `ShulkerBodyRotationControl` (
//! `clientTick` is a no-op) are not modelled: the port's `LookControl` keeps
//! the vanilla `clampHeadRotationToBody`, a client-render detail.
//!
//! Documented omission: `ShulkerPeekGoal.canUse`'s `canStayAt` gate runs the
//! server-side attachment check (`Shulker`); the goal
//! approximates the `isPositionBlocked` half with `!world.is_air(pos)`.

use crate::action::AiAction;
use crate::goal::{reduced_tick_delay, Flag, Flags, Goal, GoalCtx};

/// `Shulker.ShulkerAttackGoal` — `Shulker`.
pub struct ShulkerAttackGoal {
    attack_time: i32,
}

impl ShulkerAttackGoal {
    /// `new ShulkerAttackGoal()` (priority 4, `Shulker`).
    pub fn new() -> Self {
        Self { attack_time: 0 }
    }
}

impl Goal for ShulkerAttackGoal {
    /// `canUse` (`Shulker`): a live target and not peaceful.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.as_ref().map(|t| t.is_alive).unwrap_or(false)
            && ctx.world.difficulty() != crate::world::Difficulty::Peaceful
    }

    /// `start` (`Shulker`): open the lid fully.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.attack_time = 20;
        ctx.actions.push(AiAction::SetShulkerPeek(100));
    }

    /// `stop` (`Shulker`): close.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetShulkerPeek(0));
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `tick` (`Shulker`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.world.difficulty() == crate::world::Difficulty::Peaceful {
            return;
        }
        self.attack_time -= 1;
        let Some(target) = ctx.mob.target.clone() else { return };
        let target = ctx.live(&target);
        ctx.controls.look_control.set_look_at_target(&target, 180.0, 180.0);
        let distance = ctx.mob.distance_to_sqr_ref(&target);
        if distance < 400.0 {
            if self.attack_time <= 0 {
                // `attackTime = 20 + random.nextInt(10) * 20 / 2`.
                self.attack_time = 20 + ctx.random.next_int(10) * 20 / 2;
                ctx.actions.push(AiAction::ShootShulkerBullet { target: target.id });
                ctx.actions.push(AiAction::MobSound {
                    name: "minecraft:entity.shulker.shoot",
                    volume: 2.0,
                    pitch: (ctx.random.next_float() - ctx.random.next_float()) * 0.2 + 1.0,
                });
            }
        } else {
            ctx.set_target(None);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `Shulker.ShulkerPeekGoal` — `Shulker`.
pub struct ShulkerPeekGoal {
    peek_time: i32,
}

impl ShulkerPeekGoal {
    /// `new ShulkerPeekGoal()` (priority 7, `Shulker`).
    pub fn new() -> Self {
        Self { peek_time: 0 }
    }
}

impl Goal for ShulkerPeekGoal {
    /// `canUse` (`Shulker`): no target, 1/`reducedTickDelay(40)`
    /// chance, and the attachment is still valid.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.is_none()
            && ctx.random.next_int(reduced_tick_delay(40)) == 0
            && !ctx.world.is_solid(ctx.mob.block_position())
    }

    /// `canContinueToUse` (`Shulker`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.is_none() && self.peek_time > 0
    }

    /// `start` (`Shulker`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        // `peekTime = adjustedTickDelay(20 * (1 + random.nextInt(3)))`.
        let ticks = 20 * (1 + ctx.random.next_int(3));
        self.peek_time = if ticks < 2 { ticks } else { ticks / 2 };
        ctx.actions.push(AiAction::SetShulkerPeek(30));
    }

    /// `stop` (`Shulker`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.mob.target.is_none() {
            ctx.actions.push(AiAction::SetShulkerPeek(0));
        }
    }

    /// `tick` (`Shulker`).
    fn tick(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.peek_time -= 1;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[])
    }
}
