//! Ghast — `ghast` (`Ghast`, 26.1.2).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (`Ghast.registerGoals`), the flying
//! travel (`Ghast.travel` → `LivingEntity.travelFlying(input, 0.02F)`,
//! ) and the large-fireball spawn (`GhastShootFireballGoal.tick`'s
//! entity construction).
//!
//! Documented omissions:
//! - `Ghast.checkFallDamage` is a no-op; the port's [`travel_flying`]
//!   bypasses the ground-travel pass that accumulates/applies fall distance,
//!   which has the same observable effect.
//! - Per-type hurt and death sounds are in `sounds.rs` (`Ghast.getHurtSound`/`getDeathSound`); the
//!   ambient sound is in `ambient.rs`, and `getSoundVolume`'s 5.0 radius in `sound_volume.rs`.
//! - Leash support (`supportQuadLeashAsHolder`, `leashElasticDistance`,
//!   ) — no leash model in the port.
//! - `Ghast.checkGhastSpawnRules`/`getMaxSpawnClusterSize` ride
//!   the natural-spawn slice, not this family module.

use mc_ai::goals::{GhastLookGoal, GhastShootFireballGoal, RandomFloatAroundGoal};
use mc_data::math::Vec3;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;

/// `Ghast.registerGoals` (`Ghast`).
pub fn register_goals(mob: &mut MobData) {
    // `this.goalSelector.addGoal(5, new Ghast.RandomFloatAroundGoal(this))`.
    mob.ai.goals.add_goal(5, Box::new(RandomFloatAroundGoal::new(0)));
    // `this.goalSelector.addGoal(7, new Ghast.GhastLookGoal(this))`.
    mob.ai.goals.add_goal(7, Box::new(GhastLookGoal::new()));
    // `this.goalSelector.addGoal(7, new Ghast.GhastShootFireballGoal(this))`.
    mob.ai.goals.add_goal(7, Box::new(GhastShootFireballGoal::new()));
    // `this.targetSelector.addGoal(1, new NearestAttackableTargetGoal<>(this,
    //  Player.class, 10, true, false, (target, level) ->
    //  Math.abs(target.getY() - this.getY()) <= 4.0))`.
    mob.ai.targets.add_goal(
        1,
        Box::new(
            mc_ai::goals::NearestAttackableTargetGoal::with_interval(
                mc_ai::goals::TargetKind::Player,
                10,
                true,
                false,
            )
            .with_mob_selector(|target, mob| (target.pos.y - mob.pos.y).abs() <= 4.0),
        ),
    );
    // `this.moveControl = new GhastMoveControl(this, false, () -> false)`
    // (`Ghast`): the flying control replaces the generic one.
    mob.ai.controls.ghast_move_control = Some(mc_ai::control::GhastMoveControl::new(false, None));
}

/// `Ghast.travel` (`Ghast`) → `LivingEntity.travelFlying(input,
/// 0.02F)` (`LivingEntity`) with the move-control steering
/// already applied by `Controls::tick` (`GhastMoveControl`).
///
/// Differs from the phantom's travel only in the input speed (`0.02F` vs
/// `0.2F`) and the control handling; the ghast's inputs are zero
/// (`GhastMoveControl` writes `deltaMovement`, never `xxa`/`zza`), so the
/// move + drag tail is the whole body.
/// `Ghast.travel` at the ghast's input speed (`0.02F`, `Ghast`).
pub fn travel_flying(server: &mut beichen_state::ServerState, eid: i32) {
    travel_flying_at(server, eid, 0.02);
}

/// `LivingEntity.travelFlying(input, speed)` (`LivingEntity`) with the move-control steering already applied.
/// The happy ghast passes its `FLYING_SPEED * 5/3` (`HappyGhast`).
pub fn travel_flying_at(server: &mut beichen_state::ServerState, eid: i32, speed: f64) {
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let getter = crate::mobs::PhysicsWorld { world };
    let (pos, on_ground, tick_count, y_rot) = (e.pos, e.on_ground, e.tick_count(), e.y_rot);
    let (vel, drag) = {
        let EntData::Mob(mob) = &mut e.data else { return };
        // `Entity.moveRelative(speed, input)` → `getInputVector(input,
        // speed, yRot)` (`Entity`): the aiStep input is
        // zero for a control-driven ghast (`GhastMoveControl` writes
        // deltaMovement), but the transform is kept for the flying-family
        // reuse (happy-ghast riding).
        let (xxa, yya, zza) = (mob.ai.state.xxa, mob.ai.state.yya, mob.ai.state.zza);
        let input = Vec3::new(xxa as f64, yya as f64, zza as f64);
        let mut vel = e.vel;
        let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
        if len_sqr >= 1.0e-7 {
            let scaled = if len_sqr > 1.0 {
                let len = len_sqr.sqrt();
                Vec3::new(input.x / len, input.y / len, input.z / len)
            } else {
                input
            };
            let (sx, sy, sz) = (scaled.x * speed, scaled.y * speed, scaled.z * speed);
            // `Entity.getInputVector` (`Entity`): `Mth.sin/cos(yRot * 0.017453292F)`, float product.
            let sin = f64::from(mc_rules::mth::sin(f64::from(y_rot * 0.017_453_292_f32)));
            let cos = f64::from(mc_rules::mth::cos(f64::from(y_rot * 0.017_453_292_f32)));
            vel.x += sx * cos - sz * sin;
            vel.y += sy;
            vel.z += sz * cos + sx * sin;
        }
        // `travelFlying`'s per-medium drag (`LivingEntity`).
        let drag = if mob.ai.state.in_water {
            0.800000011920929
        } else if mob.ai.state.in_lava {
            0.5
        } else {
            0.9100000262260437
        };
        (vel, drag)
    };
    let (half, step_height) = {
        let EntData::Mob(mob) = &e.data else { return };
        let (w, h) = mob.dims();
        (
            Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
            mob.living.attributes.value_now("step_height") as f32,
        )
    };
    let mut kin = mc_physics::Kinematics {
        pos,
        vel,
        step_height,
        on_ground,
        half,
        in_ground: false,
        tick_count,
        // `travelFlying` has no gravity branch.
        gravity_override: Some(0.0),
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: mc_physics::StepKind::Living,
    };
    let r = mc_physics::step_flying(&mut kin, &getter, drag);
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
}

/// `GhastShootFireballGoal.tick`'s spawn (`Ghast`): `new LargeFireball(level, ghast,
/// direction.normalize(), power)` moved to `(ghast.getX() + view.x * 4, ghast.getY(0.5) + 0.5, ghast.getZ() + view.z * 4)`.
/// The constructor snaps the fireball to the ghast first, so `entity.getZ()` is the ghast's z. Returns the position and
/// velocity in the vanilla (feet-based) frame; `height` is the ghast's bounding-box height.
pub fn large_fireball_spawn(feet: Vec3, height: f64, dir: Vec3, view: Vec3) -> (Vec3, Vec3) {
    let pos = Vec3::new(feet.x + view.x * 4.0, feet.y + height * 0.5 + 0.5, feet.z + view.z * 4.0);
    (pos, mc_rules::projectile::hurting_projectile_velocity(dir))
}

/// `GhastShootFireballGoal.tick`'s spawn (`Ghast`): the large fireball with the ghast's explosion power,
/// its velocity `direction.normalize() * accelerationPower (0.1)` and the ghast's rotation
/// (`AbstractHurtingProjectile`).
pub fn shoot_large_fireball(server: &mut beichen_state::ServerState, eid: i32, dir: Vec3, view: Vec3) {
    let Some((level, feet, h, y_rot, x_rot, power)) =
        server.entity_of(eid).and_then(|e| match &e.data {
            EntData::Mob(m) => Some((
                e.level,
                e.feet_pos(),
                m.dims().1,
                e.y_rot,
                e.x_rot,
                match m.variant {
                    MobVariant::Ghast { explosion_power, .. } => explosion_power,
                    _ => 1,
                },
            )),
            _ => None,
        })
    else {
        return;
    };
    let (pos, velocity) = large_fireball_spawn(feet, h as f64, dir, view);
    let half = mc_physics::Kinematics::default_half_extents("minecraft:fireball");
    crate::entities::spawn_entity(
        server,
        level,
        EntData::LargeFireball {
            owner: Some(eid),
            explosion_power: power,
            biden_blast: None,
        },
        // The store keeps physics centers.
        Vec3::new(pos.x, pos.y + half.y, pos.z),
        velocity,
        y_rot,
        x_rot,
        Some(eid),
    );
}

/// `Ghast.setCharging` (`Ghast`): write
/// `DATA_IS_CHARGING` (metadata 16) when it changes.
pub fn set_charging(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Ghast { charging, .. } = &mut mob.variant else { return };
    if *charging == value {
        return;
    }
    *charging = value;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        16,
        mc_protocol::metadata::EntityDataValue::Boolean(value),
    ));
}
