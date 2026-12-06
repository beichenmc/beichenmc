//! `Vex` goals — `Vex`.
//!
//! Vanilla anchors: `Vex.VexChargeAttackGoal` (`Vex`),
//! `Vex.VexCopyOwnerTargetGoal`, `Vex.VexRandomMoveGoal`
//! . `Vex.VexMoveControl` is the server-side move
//! control (`gameplay::mobs::illager`).

use mc_data::math::BlockPos;

use crate::action::AiAction;
use crate::goal::{reduced_tick_delay, Flag, Flags, Goal, GoalCtx};
use crate::world::{entity_box, EntityRef};

/// `Vex.VexChargeAttackGoal` — `Vex`.
pub struct VexChargeAttackGoal;

impl VexChargeAttackGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for VexChargeAttackGoal {
    /// `canUse` (`Vex`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(target) = ctx.mob.target.clone() else { return false };
        if !target.is_alive {
            return false;
        }
        if ctx.controls.move_control_ref().has_wanted() {
            return false;
        }
        if ctx.random.next_int(reduced_tick_delay(7)) != 0 {
            return false;
        }
        ctx.mob.distance_to_sqr_ref(&target) > 4.0
    }

    /// `canContinueToUse` (`Vex`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.controls.move_control_ref().has_wanted()
            && ctx.mob.vex_charging
            && ctx.mob.target.as_ref().map(|t| t.is_alive).unwrap_or(false)
    }

    /// `start` (`Vex`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(target) = ctx.mob.target.clone() {
            let target = ctx.live(&target);
            let eye = eye_position(&target);
            ctx.controls
                .move_control_mut()
                .set_wanted_position(eye.x, eye.y, eye.z, 1.0);
        }
        ctx.mob.vex_charging = true;
        ctx.actions.push(AiAction::SetVexCharging(true));
        ctx.actions.push(AiAction::MobSound {
            name: "minecraft:entity.vex.charge",
            volume: 1.0,
            pitch: 1.0,
        });
    }

    /// `stop` (`Vex`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.vex_charging = false;
        ctx.actions.push(AiAction::SetVexCharging(false));
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `tick` (`Vex`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.mob.target.clone() else { return };
        let target = ctx.live(&target);
        if ctx.mob.attack_bounding_box(0.0).intersects(&entity_box(&target)) {
            // `Vex.this.doHurtTarget(level, attackTarget)`.
            ctx.actions.push(AiAction::MeleeAttack { target: target.id });
            ctx.mob.vex_charging = false;
            ctx.actions.push(AiAction::SetVexCharging(false));
        } else if ctx.mob.distance_to_sqr_ref(&target) < 9.0 {
            let eye = eye_position(&target);
            ctx.controls
                .move_control_mut()
                .set_wanted_position(eye.x, eye.y, eye.z, 1.0);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Vex.VexCopyOwnerTargetGoal` — `Vex`.
pub struct VexCopyOwnerTargetGoal;

impl VexCopyOwnerTargetGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for VexCopyOwnerTargetGoal {
    /// `canUse` (`Vex`): the owner exists, has a target, and the
    /// vex can attack it (`forNonCombat().ignoreLineOfSight()
    /// .ignoreInvisibilityTesting()`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(owner_id) = ctx.mob.owner_id else { return false };
        let Some(owner) = ctx.world.entity_ref(owner_id) else { return false };
        let Some(target_id) = owner.target_id else { return false };
        let Some(target) = ctx.world.entity_ref(target_id) else { return false };
        target.is_alive && ctx.can_attack(&target)
    }

    /// `start` (`Vex`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(owner_id) = ctx.mob.owner_id else { return };
        let Some(owner) = ctx.world.entity_ref(owner_id) else { return };
        let Some(target_id) = owner.target_id else { return };
        if let Some(target) = ctx.world.entity_ref(target_id) {
            ctx.set_target(Some(&target));
        }
    }

    /// `TargetGoal.canContinueToUse` (`TargetGoal`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(stored) = ctx.mob.target.clone() else { return false };
        ctx.can_attack(&stored)
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_target(None);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Target])
    }
}

/// `Vex.VexRandomMoveGoal` — `Vex`.
pub struct VexRandomMoveGoal;

impl VexRandomMoveGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for VexRandomMoveGoal {
    /// `canUse` (`Vex`): no wanted position, 1/7 chance per
    /// `reducedTickDelay(7)` ticks.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.controls.move_control_ref().has_wanted()
            && ctx.random.next_int(reduced_tick_delay(7)) == 0
    }

    /// `canContinueToUse` (`Vex`): never — it acts on `tick`.
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        false
    }

    /// `tick` (`Vex`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let origin = ctx
            .mob
            .vex_bound_origin
            .unwrap_or_else(|| ctx.mob.block_position());
        for _ in 0..3 {
            let test_pos = BlockPos::new(
                origin.x + ctx.random.next_int(15) - 7,
                origin.y + ctx.random.next_int(11) - 5,
                origin.z + ctx.random.next_int(15) - 7,
            );
            if ctx.world.is_air(test_pos) {
                ctx.controls.move_control_mut().set_wanted_position(
                    test_pos.x as f64 + 0.5,
                    test_pos.y as f64 + 0.5,
                    test_pos.z as f64 + 0.5,
                    0.25,
                );
                if ctx.mob.target.is_none() {
                    ctx.controls.look_control.set_look_at(
                        test_pos.x as f64 + 0.5,
                        test_pos.y as f64 + 0.5,
                        test_pos.z as f64 + 0.5,
                        180.0,
                        20.0,
                    );
                }
                break;
            }
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Entity.getEyePosition()` for a snapshot.
fn eye_position(e: &EntityRef) -> mc_data::math::Vec3 {
    mc_data::math::Vec3::new(e.pos.x, e.eye_y, e.pos.z)
}
