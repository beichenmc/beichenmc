//! `ChargeAttack` (`ChargeAttack`),
//! the fight-activity behaviour the nautilus family runs in vanilla
//! (`NautilusAi.initFightActivity`, `NautilusAi`;
//! `ZombieNautilusAi.initFightActivity`, `ZombieNautilusAi`).
//!
//! Vanilla models it as brain behaviour; the port keeps the goal runtime, so the
//! same states map onto a `Goal`:
//! - start: remember the start position and the charge velocity
//!   `normalize(target - self) * speed`, then play the dash sound;
//! - tick: look at the target, set the delta movement to the charge
//!   velocity, and hurt the first colliding living entity (one melee hit);
//! - stop: the cooldown is the 80 ticks between attacks and the
//!   target is dropped.
//!
//! The extra knockback (`dealKnockBack`) needs `causeExtraKnockback`,
//! which the port's mob damage path does not model (documented omission).

use mc_data::math::Vec3;

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::targeting::TargetingConditions;
use crate::world::EntityRef;

/// `ChargeAttack` — `ChargeAttack`.
pub struct ChargeAttackGoal {
    time_between_attacks: i32,
    speed: f64,
    max_charge_distance: f64,
    max_target_detection_distance: f64,
    charge_sound: &'static str,
    charge_velocity: Vec3,
    start_position: Vec3,
    cooldown: i32,
}

impl ChargeAttackGoal {
    /// `new ChargeAttack(80, ATTACK_TARGET_CONDITIONS, speed, 2.0F, 12.0, 11.0, sound)`
    /// (`NautilusAi`, `ZombieNautilusAi`).
    pub fn new(speed: f64, charge_sound: &'static str) -> Self {
        Self {
            time_between_attacks: 80,
            speed,
            max_charge_distance: 12.0,
            max_target_detection_distance: 11.0,
            charge_sound,
            charge_velocity: Vec3::default(),
            start_position: Vec3::default(),
            cooldown: 0,
        }
    }

    /// `ChargeAttack.canStillUse`.
    fn can_still_use(&self, ctx: &mut GoalCtx<'_>, target: &EntityRef) -> bool {
        if self.cooldown > 0 {
            return false;
        }
        if ctx.mob.distance_to_sqr_vec(self.start_position)
            >= self.max_charge_distance * self.max_charge_distance
        {
            return false;
        }
        if ctx.mob.distance_to_sqr_vec(target.pos)
            >= self.max_target_detection_distance * self.max_target_detection_distance
        {
            return false;
        }
        ctx.has_line_of_sight(target)
    }

    /// `ChargeAttack.dealDamageToTarget`: one melee hit at the
    /// mob's attack damage (`Attributes.ATTACK_DAMAGE`), through the shared
    /// `MeleeAttack` action.
    fn deal_damage(&self, ctx: &mut GoalCtx<'_>, target: &EntityRef) {
        ctx.actions.push(AiAction::MeleeAttack { target: target.id });
    }
}

impl Goal for ChargeAttackGoal {
    /// `ChargeAttack.checkExtraStartConditions`: a target, off cooldown.
    /// The cooldown counts down here: vanilla decrements it in the CORE
    /// activity (`CountDownCooldownTicks`, `NautilusAi`) every tick.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return false;
        }
        ctx.target().is_some()
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(target) = ctx.target() else { return false };
        self.can_still_use(ctx, &target)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.start_position = ctx.mob.pos;
        let Some(target) = ctx.target() else { return };
        let d = Vec3::new(
            target.pos.x - ctx.mob.pos.x,
            target.pos.y - ctx.mob.pos.y,
            target.pos.z - ctx.mob.pos.z,
        );
        let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
        self.charge_velocity = if len > 1.0e-4 {
            Vec3::new(d.x / len * self.speed, d.y / len * self.speed, d.z / len * self.speed)
        } else {
            Vec3::default()
        };
        ctx.actions.push(AiAction::MobSound {
            name: self.charge_sound,
            volume: 1.0,
            pitch: 1.0,
        });
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.target() else { return };
        ctx.controls.look_control.set_look_at_target(&target, 360.0, 360.0);
        ctx.mob.delta_movement = self.charge_velocity;
        // `level.getEntities(LivingEntity.class, boundingBox, chargeTargeting)`
        // (`ChargeAttack`): the first colliding living entity — the
        // charge target itself included — takes the hit and ends the charge.
        // The store keeps the box centre, so the extents are half the box.
        let (hw, hh) = (ctx.mob.bb_width as f64 / 2.0, ctx.mob.bb_height as f64 / 2.0);
        let hit = ctx
            .world
            .entities_in_box(ctx.mob.pos, hw, hh, hw)
            .into_iter()
            .find(|e| e.id != ctx.mob.eid && e.is_alive && !e.is_spectator);
        let Some(hit) = hit else { return };
        self.deal_damage(ctx, &hit);
        self.cooldown = self.time_between_attacks;
        ctx.set_target(None);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.cooldown = self.time_between_attacks;
        ctx.set_target(None);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `ChargeAttack`'s `ATTACK_TARGET_CONDITIONS` (`NautilusAi`):
/// combat targeting, ignoring line of sight, with the mob-griefing armor-stand
/// exemption. The port keeps the combat defaults; the world-border and
/// armor-stand selectors are documented omissions.
pub fn attack_target_conditions() -> TargetingConditions {
    TargetingConditions::for_combat()
}
