//! Phantom — `phantom` (`Phantom`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (`Phantom.registerGoals`), the custom move control
//! (`Phantom.PhantomMoveControl`) plus `travelFlying` (`Phantom.travel`) and
//! the spawn-time size/anchor (`finalizeSpawn`).
//!
//! Documented omissions:
//! - `Phantom.tick`'s client-side flap sound/particles and
//!   `PhantomBodyRotationControl` are client/model concerns.
//! - The cat-scare branch of `PhantomSweepAttackGoal` (`Phantom`)
//!   is omitted: cats are unported, so `isScaredOfCat` can never be set.
//! - `checkFallDamage` is a no-op for phantoms (`Phantom`), which the
//!   mob fall-damage pass honours through the family gate.

use mc_ai::goals::{
    PhantomAttackPlayerTargetGoal, PhantomAttackStrategyGoal, PhantomCircleAroundAnchorGoal,
    PhantomSweepAttackGoal,
};
use mc_ai::PathMob;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::MobData;
use beichen_player::entity::store::EntData;
use crate::entities;

/// `Phantom.registerGoals` (`Phantom`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(1, Box::new(PhantomAttackStrategyGoal::new()));
    goals.add_goal(2, Box::new(PhantomSweepAttackGoal::new()));
    goals.add_goal(3, Box::new(PhantomCircleAroundAnchorGoal::new()));
    targets.add_goal(1, Box::new(PhantomAttackPlayerTargetGoal::new()));
}

/// `Phantom.finalizeSpawn` (`Phantom`): the anchor starts five
/// blocks above the spawn position and the size rolls 0.
pub fn finalize_spawn(mob: &mut MobData, pos: BlockPos) {
    mob.ai.state.phantom_anchor = BlockPos::new(pos.x, pos.y + 5, pos.z);
    mob.ai.state.phantom_anchor_set = true;
    set_phantom_size(mob, 0);
}

/// `Phantom.setPhantomSize` (`Phantom`) + `updatePhantomSizeInfo`
/// : clamp 0..64, then `ATTACK_DAMAGE = 6 + size`.
pub fn set_phantom_size(mob: &mut MobData, size: i32) {
    let size = size.clamp(0, 64);
    if let beichen_player::entity::living::MobVariant::Phantom { size: s } = &mut mob.variant {
        *s = size;
    }
    use mc_rules::attributes as attr;
    mob.living
        .attributes
        .ensure(&attr::ATTACK_DAMAGE)
        .set_base_value((6 + size) as f64);
}

/// `Phantom.travel` (`Phantom`) → `LivingEntity.travelFlying`
/// with speed `0.2F`, preceded by the custom
/// `PhantomMoveControl.tick` (`Phantom`).
///
/// The control steers `deltaMovement` towards `moveTargetPoint`; the travel
/// then applies the collision move with no gravity (drag `0.91` in air,
/// `0.8`/`0.5` in water/lava).
pub fn travel_flying(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let getter = crate::mobs::PhysicsWorld { world };
    let (pos, on_ground, tick_count) = (e.pos, e.on_ground, e.tick_count());
    let (mut kin, drag) = {
        let EntData::Mob(mob) = &mut e.data else { return };
        // `PhantomMoveControl.tick` (`Phantom`): steer the
        // velocity towards `moveTargetPoint` (feet position, like
        // `Entity.getX/Y/Z`).
        let mob_pos = mob.ai.state.pos;
        let collision = mob.ai.state.horizontal_collision;
        move_control_step(&mut mob.ai.state, mob_pos, collision);
        // `setYRot`/`setXRot`/`setDeltaMovement` from the control land on the
        // entity before `travelFlying` moves it.
        e.y_rot = mob.ai.state.y_rot;
        e.x_rot = mob.ai.state.x_rot;
        if mob.ai.state.delta_movement != Vec3::ZERO {
            e.vel = mob.ai.state.delta_movement;
            mob.ai.state.delta_movement = Vec3::ZERO;
        }
        let (w, h) = mob.dims();
        let kin = mc_physics::Kinematics {
            pos,
            vel: e.vel,
            step_height: mob.living.attributes.value("step_height") as f32,
            on_ground,
            half: Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
            in_ground: false,
            tick_count,
            // `travelFlying` has no gravity branch.
            gravity_override: Some(0.0),
            acceleration_power: 0.0,
            water_inertia_override: None,
            no_physics: false,
            kind: mc_physics::StepKind::Living,
        };
        // `travelFlying`'s per-medium drag (`LivingEntity`).
        let drag = if mob.ai.state.in_water {
            0.800000011920929
        } else if mob.ai.state.in_lava {
            0.5
        } else {
            0.9100000262260437
        };
        (kin, drag)
    };
    // `Phantom.travel(input)` → `travelFlying(input, 0.2F)`: the aiStep input
    // is zero for a control-driven phantom, so only the move + drag remain.
    let r = mc_physics::step_flying(&mut kin, &getter, drag);
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
}

/// The `PhantomMoveControl` half, run before the move (`Phantom`).
/// Split out of [`travel_flying`] so both halves stay 1:1 with vanilla.
pub fn move_control_step(state: &mut PathMob, mob_pos: Vec3, horizontal_collision: bool) {
    // `if (Phantom.this.horizontalCollision) { setYRot(getYRot() + 180.0F);
    //  this.speed = 0.1F; }`
    if horizontal_collision {
        state.y_rot += 180.0;
        state.phantom_control_speed = 0.1;
    }
    let ms = state.phantom_move_target;
    let mut tdx = ms.x - mob_pos.x;
    let tdy = ms.y - mob_pos.y;
    let mut tdz = ms.z - mob_pos.z;
    let mut sd = (tdx * tdx + tdz * tdz).sqrt();
    if sd.abs() > 9.999999747378752E-6 {
        let y_relative_scale = 1.0 - (tdy * 0.699999988079071).abs() / sd;
        tdx *= y_relative_scale;
        tdz *= y_relative_scale;
        sd = (tdx * tdx + tdz * tdz).sqrt();
        let sd2 = (tdx * tdx + tdz * tdz + tdy * tdy).sqrt();
        let prev = state.y_rot;
        let angle = mc_ai::mth::atan2(tdz, tdx) as f32;
        let a = mc_ai::mth::wrap_degrees(state.y_rot + 90.0);
        let b = mc_ai::mth::wrap_degrees(angle * 57.295776);
        state.y_rot = approach_degrees(a, b, 4.0) - 90.0;
        state.y_body_rot = state.y_rot;
        if degrees_difference_abs(prev, state.y_rot) < 3.0 {
            let speed = state.phantom_control_speed;
            state.phantom_control_speed = approach(speed, 1.8, 0.005 * (1.8 / speed));
        } else {
            let speed = state.phantom_control_speed;
            state.phantom_control_speed = approach(speed, 0.2, 0.025);
        }
        let x_rot_d = -((mc_ai::mth::atan2(-tdy, sd)) * 57.2957763671875) as f32;
        state.x_rot = x_rot_d;
        let move_angle = state.y_rot + 90.0;
        let speed = state.phantom_control_speed;
        // `Phantom`: `speed * Mth.cos/sin(moveAngle * 0.017453292F)` in float, then `* |tdx/sd2|` in double.
        let txd = f64::from(speed * mc_rules::mth::cos(f64::from(move_angle * 0.017_453_292_f32))) * (tdx / sd2).abs();
        let tzd = f64::from(speed * mc_rules::mth::sin(f64::from(move_angle * 0.017_453_292_f32))) * (tdz / sd2).abs();
        let tyd = f64::from(speed * mc_rules::mth::sin(f64::from(x_rot_d * 0.017_453_292_f32))) * (tdy / sd2).abs();
        state.delta_movement = Vec3::new(
            state.delta_movement.x + (txd - state.delta_movement.x) * 0.2,
            state.delta_movement.y + (tyd - state.delta_movement.y) * 0.2,
            state.delta_movement.z + (tzd - state.delta_movement.z) * 0.2,
        );
    }
}

/// `Phantom.PhantomSweepAttackGoal`'s bite (`Phantom`): the
/// damage lands through `Mob.doHurtTarget` and the level-event `1039` plays
/// unless the phantom is silent.
pub fn sweep_attack(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    crate::mobs::do_hurt_target(server, eid, target);
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
    if !silent {
        let level = server.entity_level(eid);
        let pos = server
            .entity_of(eid)
            .map(|e| e.feet_pos())
            .unwrap_or_default();
        entities::broadcast_level_event(
            server,
            level,
            1039,
            BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32),
            0,
        );
    }
}

/// `Mth.approach` (`Mth`).
fn approach(current: f32, target: f32, increment: f32) -> f32 {
    let increment = increment.abs();
    if current < target {
        (current + increment).clamp(current, target)
    } else {
        (current - increment).clamp(target, current)
    }
}

/// `Mth.approachDegrees` (`Mth`).
fn approach_degrees(current: f32, target: f32, increment: f32) -> f32 {
    let difference = mc_ai::mth::degrees_difference(current, target);
    approach(current, current + difference, increment)
}

/// `Mth.degreesDifferenceAbs` (`Mth`).
fn degrees_difference_abs(a: f32, b: f32) -> f32 {
    mc_ai::mth::degrees_difference(a, b).abs()
}
