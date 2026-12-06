//! `SwellGoal` — `SwellGoal`.
//!
//! Only the creeper family registers it (`Creeper.registerGoals` goal 2,
//! `Creeper`).

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::world::EntityRef;

/// `SwellGoal` — `SwellGoal`.
pub struct SwellGoal {
    target: Option<EntityRef>,
}

impl SwellGoal {
    pub fn new() -> Self {
        Self { target: None }
    }
}

impl Default for SwellGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for SwellGoal {
    /// `SwellGoal.canUse` — `SwellGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.swell_dir > 0 {
            return true;
        }
        let Some(target) = ctx.target() else {
            return false;
        };
        target.is_alive && ctx.mob.distance_to_sqr_ref(&target) < 9.0
    }

    /// `SwellGoal.start` — `SwellGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
        self.target = ctx.target();
    }

    /// `SwellGoal.stop` — `SwellGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.target = None;
    }

    /// `SwellGoal.requiresUpdateEveryTick` — `SwellGoal`.
    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `SwellGoal.tick` — `SwellGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let target = self.target.clone();
        match target {
            Some(t) if t.is_alive => {
                let live = ctx.live(&t);
                if ctx.mob.distance_to_sqr_ref(&live) > 49.0 {
                    set_swell_dir(ctx, -1);
                } else if !ctx.has_line_of_sight(&live) {
                    set_swell_dir(ctx, -1);
                } else {
                    set_swell_dir(ctx, 1);
                }
            }
            _ => set_swell_dir(ctx, -1),
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Creeper.setSwellDir(int)` — `Creeper` (`DATA_SWELL_DIR`);
/// the action is only queued on a change (`SynchedEntityData.set` no-ops on
/// equal values).
fn set_swell_dir(ctx: &mut GoalCtx<'_>, dir: i32) {
    if ctx.mob.swell_dir == dir {
        return;
    }
    ctx.mob.swell_dir = dir;
    ctx.actions.push(AiAction::SetSwellDir(dir));
}
