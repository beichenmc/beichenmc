//! Ghast goals (`Ghast`, 26.1.2).
//!
//! - `RandomFloatAroundGoal` (`Ghast`): when the move control
//!   has no wanted position (or one too close/far), pick a random point
//!   within ±16 blocks (64 attempts, honouring the home restriction) and
//!   `setWantedPosition(…, 1.0)`.
//! - `GhastLookGoal`: every tick `faceMovementDirection` —
//!   face the velocity when there is no target, else face the target
//!   within 64 blocks.
//! - `GhastShootFireballGoal`: a 20-tick charge (level event
//!   1015 at 10, 1016 + a `LargeFireball` at 20, then a 40-tick rest),
//!   only with a target inside 64 blocks and line of sight; the
//!   `DATA_IS_CHARGING` bit mirrors `chargeTime > 10`.
//!
//! The fireball spawn and the charge flag are deferred as
//! [`AiAction::ShootLargeFireball`] / [`AiAction::GhastCharging`].

use mc_data::math::{BlockPos, Vec3};

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::mth;

/// `Entity.calculateViewVector(xRot, yRot)` (`Entity`, `public static`).
pub fn calculate_view_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    mc_rules::projectile::calculate_view_vector(x_rot, y_rot)
}

/// `Ghast.faceMovementDirection(Mob)` (`Ghast`).
pub fn face_movement_direction(ctx: &mut GoalCtx<'_>) {
    let target = ctx.mob.target.clone();
    match target {
        None => {
            let movement = ctx.mob.delta_movement;
            // `setYRot(-(atan2(x, z)) * 57.295776F)`; `yBodyRot` follows.
            let y_rot = -(mth::atan2(movement.x, movement.z) as f32 * mth::RAD_TO_DEG);
            ctx.mob.y_rot = y_rot;
            ctx.mob.y_body_rot = y_rot;
        }
        Some(t) => {
            // `target.distanceToSqr(ghast) < 4096.0`.
            if ctx.mob.distance_to_sqr_ref(&t) < 4096.0 {
                let xdd = t.pos.x - ctx.mob.pos.x;
                let zdd = t.pos.z - ctx.mob.pos.z;
                let y_rot = -(mth::atan2(xdd, zdd) as f32 * mth::RAD_TO_DEG);
                ctx.mob.y_rot = y_rot;
                ctx.mob.y_body_rot = y_rot;
            }
        }
    }
}

/// `Ghast.GhastLookGoal` (`Ghast`).
#[derive(Default)]
pub struct GhastLookGoal;

impl GhastLookGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for GhastLookGoal {
    fn can_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        true
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        face_movement_direction(ctx);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

/// `Ghast.GhastShootFireballGoal` (`Ghast`).
pub struct GhastShootFireballGoal {
    charge_time: i32,
}

impl GhastShootFireballGoal {
    pub fn new() -> Self {
        Self { charge_time: 0 }
    }

    /// Harness hook (`parity-probe mob_combat`): the countdown `chargeTime` (`Ghast`), read between ticks.
    pub fn parity_charge_time(&self) -> i32 {
        self.charge_time
    }
}

impl Default for GhastShootFireballGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for GhastShootFireballGoal {
    /// `canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.target().is_some()
    }

    /// `start`.
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.charge_time = 0;
    }

    /// `stop`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::GhastCharging(false));
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `tick`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.target() else { return };
        // `target.distanceToSqr(this.ghast) < 4096.0 && hasLineOfSight`.
        if ctx.mob.distance_to_sqr_ref(&target) < 4096.0 && ctx.has_line_of_sight(&target) {
            self.charge_time += 1;
            if self.charge_time == 10 {
                ctx.actions.push(AiAction::LevelEvent {
                    event: 1015,
                    pos: ctx.mob.block_position(),
                    data: 0,
                });
            }
            if self.charge_time == 20 {
                // `Vec3 viewVector = ghast.getViewVector(1.0F)`: LivingEntity.getViewYRot is the head yaw (`LivingEntity`).
                let view = calculate_view_vector(ctx.mob.x_rot, ctx.mob.y_head_rot);
                // `xdd = target.getX() - (ghast.getX() + view.x * 4)`;
                // `ydd = target.getY(0.5) - (0.5 + ghast.getY(0.5))`;
                // `zdd = target.getZ() - (ghast.getZ() + view.z * 4)`.
                let xdd = target.pos.x - (ctx.mob.pos.x + view.x * 4.0);
                let ydd = (target.pos.y + target.bb_height as f64 * 0.5)
                    - (0.5 + (ctx.mob.pos.y + ctx.mob.bb_height as f64 * 0.5));
                let zdd = target.pos.z - (ctx.mob.pos.z + view.z * 4.0);
                ctx.actions.push(AiAction::LevelEvent {
                    event: 1016,
                    pos: ctx.mob.block_position(),
                    data: 0,
                });
                ctx.actions.push(AiAction::ShootLargeFireball {
                    dir: Vec3::new(xdd, ydd, zdd),
                    view,
                });
                self.charge_time = -40;
            }
        } else if self.charge_time > 0 {
            self.charge_time -= 1;
        }
        ctx.actions
            .push(AiAction::GhastCharging(self.charge_time > 10));
    }
}

/// `Ghast.RandomFloatAroundGoal` (`Ghast`).
pub struct RandomFloatAroundGoal {
    distance_to_blocks: i32,
}

impl RandomFloatAroundGoal {
    pub fn new(distance_to_blocks: i32) -> Self {
        Self {
            distance_to_blocks,
        }
    }

    /// `getSuitableFlyToPosition(Mob, int)`.
    fn suitable_fly_to_position(ctx: &mut GoalCtx<'_>, distance_to_blocks: i32) -> Vec3 {
        let center = ctx.mob.pos;
        let mut result: Option<Vec3> = None;
        for _ in 0..64 {
            let Some(pos) = choose_random_position_with_restriction(ctx, center) else {
                continue;
            };
            result = Some(pos);
            if is_good_target(ctx, pos, distance_to_blocks) {
                return pos;
            }
        }
        let mut result = match result {
            Some(r) => r,
            None => choose_random_position(ctx, center),
        };
        let pos = BlockPos::new(
            mth::floor_f64(result.x),
            mth::floor_f64(result.y),
            mth::floor_f64(result.z),
        );
        let height_y = ctx.world.motion_blocking_height(pos.x, pos.z);
        if height_y < pos.y && height_y > ctx.world.min_y() {
            // `result.y = mob.getY() - abs(mob.getY() - result.y)`.
            result.y = ctx.mob.pos.y - (ctx.mob.pos.y - result.y).abs();
        }
        result
    }
}

/// `isGoodTarget(Level, Vec3, int)`.
fn is_good_target(ctx: &GoalCtx<'_>, target: Vec3, distance_to_blocks: i32) -> bool {
    if distance_to_blocks <= 0 {
        return true;
    }
    let pos = BlockPos::new(
        mth::floor_f64(target.x),
        mth::floor_f64(target.y),
        mth::floor_f64(target.z),
    );
    if !ctx.world.block_state(pos).is_air() {
        return false;
    }
    // `Direction.values()` order: DOWN, UP, NORTH, SOUTH, WEST, EAST.
    const DIRS: [(i32, i32, i32); 6] = [
        (0, -1, 0),
        (0, 1, 0),
        (0, 0, -1),
        (0, 0, 1),
        (-1, 0, 0),
        (1, 0, 0),
    ];
    for (dx, dy, dz) in DIRS {
        for i in 1..distance_to_blocks {
            let offset = BlockPos::new(pos.x + dx * i, pos.y + dy * i, pos.z + dz * i);
            if !ctx.world.block_state(offset).is_air() {
                return true;
            }
        }
    }
    false
}

/// `chooseRandomPosition(Vec3, RandomSource)`.
fn choose_random_position(ctx: &mut GoalCtx<'_>, center: Vec3) -> Vec3 {
    let x = center.x + ((ctx.random.next_float() * 2.0 - 1.0) * 16.0) as f64;
    let y = center.y + ((ctx.random.next_float() * 2.0 - 1.0) * 16.0) as f64;
    let z = center.z + ((ctx.random.next_float() * 2.0 - 1.0) * 16.0) as f64;
    Vec3::new(x, y, z)
}

/// `chooseRandomPositionWithRestriction(Mob, Vec3, RandomSource)`
/// .
fn choose_random_position_with_restriction(
    ctx: &mut GoalCtx<'_>,
    center: Vec3,
) -> Option<Vec3> {
    let target = choose_random_position(ctx, center);
    if ctx.mob.has_home() && !ctx.mob.is_within_home_vec(target) {
        None
    } else {
        Some(target)
    }
}

impl Goal for RandomFloatAroundGoal {
    /// `canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let ctrl = ctx.controls.move_control_ref();
        if !ctrl.has_wanted() {
            return true;
        }
        let xd = ctrl.wanted_x - ctx.mob.pos.x;
        let yd = ctrl.wanted_y - ctx.mob.pos.y;
        let zd = ctrl.wanted_z - ctx.mob.pos.z;
        let dd = xd * xd + yd * yd + zd * zd;
        // `dd < 1.0 || dd > 3600.0`.
        dd < 1.0 || dd > 3600.0
    }

    /// `canContinueToUse`.
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        false
    }

    /// `start`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let result = Self::suitable_fly_to_position(ctx, self.distance_to_blocks);
        ctx.controls
            .move_control_mut()
            .set_wanted_position(result.x, result.y, result.z, 1.0);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}
