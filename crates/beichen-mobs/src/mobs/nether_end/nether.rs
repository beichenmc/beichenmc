//! Nether hostile family hooks (`Blaze`, 26.1.2).
//!
//! - `registerGoals` (`Blaze`): `BlazeAttackGoal` 4,
//!   `MoveTowardsRestrictionGoal` 5, `WaterAvoidingRandomStrollGoal(1.0,
//!   0.0F)` 7, `LookAtPlayerGoal(8)` 8, `RandomLookAroundGoal` 8; targets
//!   `HurtByTargetGoal().setAlertOthers()` 1 and
//!   `NearestAttackableTargetGoal<Player>(true)` 2.
//! - `aiStep`: falling blazes drift down at 0.6× vertical speed.
//! - `customServerAiStep`: every 100 ticks a new allowed height
//!   offset `triangle(0.5, 6.891)`; a target whose eyes are above that
//!   offset makes the blaze rise.
//! - `isSensitiveToWater`: 1.0 drown damage in water or rain
//!   (`LivingEntity.aiStep`).

use mc_ai::goals::{
    BlazeAttackGoal, HurtByTargetGoal, LookAtPlayerGoal, MoveTowardsRestrictionGoal,
    NearestAttackableTargetGoal, RandomLookAroundGoal, TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_ai::RandomSource;
use mc_data::math::Vec3;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;

/// `Blaze.registerGoals` (`Blaze`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(4, Box::new(BlazeAttackGoal::new()));
    goals.add_goal(5, Box::new(MoveTowardsRestrictionGoal::new(1.0)));
    goals.add_goal(7, Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.0)));
    goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
    // `new HurtByTargetGoal(this).setAlertOthers()`.
    mob.ai
        .targets
        .add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new()).set_alert_others(None)));
    mob.ai
        .targets
        .add_goal(2, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
}

/// `Blaze.aiStep`'s server half (`Blaze`): runs before
/// `super.aiStep()`, so it precedes the AI step and `travel`.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    if !e.on_ground && e.vel.y < 0.0 {
        e.vel.y *= 0.6;
    }
}

/// `Blaze.customServerAiStep` (`Blaze`).
pub fn custom_server_ai_step(mob: &mut MobData, vel: &mut Vec3, rng: &mut dyn RandomSource) {
    let eye_y = mob.ai.state.eye_y();
    let target = mob.ai.state.target.clone();
    let MobVariant::Blaze { allowed_height_offset, next_height_offset_change_tick, .. } = &mut mob.variant
    else {
        return;
    };
    *next_height_offset_change_tick -= 1;
    if *next_height_offset_change_tick <= 0 {
        *next_height_offset_change_tick = 100;
        // `random.triangle(0.5, 6.891)`.
        *allowed_height_offset = (0.5 + 6.891 * (rng.next_double() - rng.next_double())) as f32;
    }
    if let Some(t) = target {
        if t.eye_y > eye_y + *allowed_height_offset as f64 && t.can_attack {
            vel.y += (0.30000001192092896 - vel.y) * 0.30000001192092896;
        }
    }
}

/// `BlazeAttackGoal`'s `setCharged` (`Blaze`): flag write +
/// `DATA_FLAGS_ID` (16) metadata push when it changes.
pub fn set_charged(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Blaze { charged, .. } = &mut mob.variant else { return };
    if *charged == value {
        return;
    }
    *charged = value;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        16,
        mc_protocol::metadata::EntityDataValue::Byte(i8::from(value)),
    ));
}

/// `BlazeAttackGoal`'s volley spawn (`Blaze`): `new SmallFireball(level, blaze, direction.normalize())`
/// moved to `(blaze.getX(), blaze.getY(0.5) + 0.5, blaze.getZ())`. Returns the fireball's position and velocity in the
/// vanilla (feet-based) frame; `height` is the blaze's bounding-box height.
pub fn small_fireball_spawn(feet: Vec3, height: f64, dir: Vec3) -> (Vec3, Vec3) {
    let pos = Vec3::new(feet.x, feet.y + height * 0.5 + 0.5, feet.z);
    (pos, mc_rules::projectile::hurting_projectile_velocity(dir))
}

/// `new SmallFireball(level, blaze, direction.normalize())` +
/// `setPos(x, blaze.getY(0.5) + 0.5, z)` + `addFreshEntity`
/// (`Blaze`, `AbstractHurtingProjectile`): the
/// fireball starts at the blaze's x/z, moving `dir.normalize() * 0.1`.
pub fn shoot_small_fireball(server: &mut beichen_state::ServerState, eid: i32, dir: Vec3) {
    let Some((level, feet, h, y_rot, x_rot)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some((e.level, e.feet_pos(), m.dims().1, e.y_rot, e.x_rot)),
        _ => None,
    }) else {
        return;
    };
    let (pos, velocity) = small_fireball_spawn(feet, h as f64, dir);
    let half = mc_physics::Kinematics::default_half_extents("minecraft:small_fireball");
    crate::entities::spawn_entity(
        server,
        level,
        EntData::SmallFireball { owner: Some(eid), life: 0 },
        // The store keeps physics centers.
        Vec3::new(pos.x, pos.y + half.y, pos.z),
        velocity,
        y_rot,
        x_rot,
        Some(eid),
    );
}
