//! `LookAtPlayerGoal`, `RandomLookAroundGoal`.
//! `goal* Java`.

use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::targeting::TargetingConditions;
use crate::world::EntityRef;

use super::{nearest_entity, nearest_player, TargetKind};

/// `LookAtPlayerGoal` — `LookAtPlayerGoal`.
pub struct LookAtPlayerGoal {
    look_at: Option<EntityRef>,
    look_distance: f32,
    look_time: i32,
    probability: f32,
    only_horizontal: bool,
    kind: TargetKind,
}

impl LookAtPlayerGoal {
    /// `LookAtPlayerGoal.DEFAULT_PROBABILITY` — `LookAtPlayerGoal`.
    pub const DEFAULT_PROBABILITY: f32 = 0.02;

    /// `new LookAtPlayerGoal(mob, Player.class, lookDistance)`.
    pub fn new(look_distance: f32) -> Self {
        Self::with_probability(TargetKind::Player, look_distance, Self::DEFAULT_PROBABILITY, false)
    }

    pub fn with_probability(
        kind: TargetKind,
        look_distance: f32,
        probability: f32,
        only_horizontal: bool,
    ) -> Self {
        Self {
            look_at: None,
            look_distance,
            look_time: 0,
            probability,
            only_horizontal,
            kind,
        }
    }

    /// `LookAtTradingPlayerGoal.canUse` assigns `this.lookAt` directly
    /// (`LookAtTradingPlayerGoal`): the subclass sets the field and
    /// returns `true`, skipping the probability roll and the search.
    pub(crate) fn force_look_at(&mut self, target: EntityRef) {
        self.look_at = Some(target);
    }
}

impl Goal for LookAtPlayerGoal {
    /// `LookAtPlayerGoal.canUse` — `LookAtPlayerGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.random.next_float() >= self.probability {
            return false;
        }

        // Vanilla assigns `this.lookAt = this.mob.getTarget()` here and then
        // immediately overwrites it below (`LookAtPlayerGoal`).

        // `lookAtContext` — `TargetingConditions.forNonCombat().range(lookDistance)`.
        let conditions = TargetingConditions::for_non_combat().range(self.look_distance as f64);
        self.look_at = match self.kind {
            // `level.getNearestPlayer(lookAtContext, mob, mob.getX(), mob.getEyeY(), mob.getZ())` (`LookAtPlayerGoal`).
            TargetKind::Player => nearest_player(ctx, &conditions, ctx.eye_y_vec(), |_| true),
            kind => {
                // `LookAtPlayerGoal.canUse` — `mob.getBoundingBox().inflate(lookDistance, 3.0, lookDistance)`.
                let candidates = super::candidates_in_inflated_box(
                    ctx,
                    self.look_distance as f64,
                    3.0,
                    self.look_distance as f64,
                )
                .into_iter()
                .filter(|e| kind.matches(e));
                // `getNearestEntity(..., mob.getX(), mob.getEyeY(), mob.getZ())` (`LookAtPlayerGoal`).
                nearest_entity(ctx, &conditions, ctx.eye_y_vec(), candidates, |_| true)
            }
        };
        self.look_at.is_some()
    }

    /// `LookAtPlayerGoal.canContinueToUse` — `LookAtPlayerGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(stored) = self.look_at.as_ref() else {
            return false;
        };
        let look_at = ctx.live(stored);
        if !look_at.is_alive {
            return false;
        }
        if ctx.mob.distance_to_sqr_ref(&look_at) > (self.look_distance * self.look_distance) as f64 {
            return false;
        }
        self.look_time > 0
    }

    /// `LookAtPlayerGoal.start` — `LookAtPlayerGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.look_time = self.adjusted_tick_delay(40 + ctx.random.next_int(40));
    }

    /// `LookAtPlayerGoal.stop` — `LookAtPlayerGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.look_at = None;
    }

    /// `LookAtPlayerGoal.tick` — `LookAtPlayerGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(stored) = self.look_at.as_ref() else {
            return;
        };
        let look_at = ctx.live(stored);
        if !look_at.is_alive {
            return;
        }
        let target_y = if self.only_horizontal {
            ctx.mob.eye_y()
        } else {
            look_at.eye_y
        };
        ctx.controls
            .look_control
            .set_look_at(look_at.pos.x, target_y, look_at.pos.z, ctx.mob.head_rot_speed, ctx.mob.max_head_x_rot);
        self.look_time -= 1;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

/// `RandomLookAroundGoal` — `RandomLookAroundGoal`.
pub struct RandomLookAroundGoal {
    rel_x: f64,
    rel_z: f64,
    look_time: i32,
}

impl RandomLookAroundGoal {
    pub fn new() -> Self {
        Self {
            rel_x: 0.0,
            rel_z: 0.0,
            look_time: 0,
        }
    }
}

impl Default for RandomLookAroundGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for RandomLookAroundGoal {
    /// `RandomLookAroundGoal.canUse` — `RandomLookAroundGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.random.next_float() < 0.02
    }

    /// `RandomLookAroundGoal.canContinueToUse` — `RandomLookAroundGoal`.
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        self.look_time >= 0
    }

    /// `RandomLookAroundGoal.start` — `RandomLookAroundGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let rnd = core::f64::consts::TAU * ctx.random.next_double();
        self.rel_x = rnd.cos();
        self.rel_z = rnd.sin();
        self.look_time = 20 + ctx.random.next_int(20);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `RandomLookAroundGoal.tick` — `RandomLookAroundGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.look_time -= 1;
        ctx.controls.look_control.set_look_at(
            ctx.mob.pos.x + self.rel_x,
            ctx.mob.eye_y(),
            ctx.mob.pos.z + self.rel_z,
            ctx.mob.head_rot_speed,
            ctx.mob.max_head_x_rot,
        );
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}
