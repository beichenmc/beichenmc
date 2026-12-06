//! Guardian + elder guardian — `Guardian`,
//! `ElderGuardian`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//! `register_goals` ports `Guardian.registerGoals`; `pre_tick` runs the
//! water/land `aiStep` halves that move the body; `travel_guardian` is the
//! `GuardianMoveControl` + `Guardian.travelInWater` pair; `post_tick` holds
//! `ElderGuardian.customServerAiStep` (the mining-fatigue curse + home).
//!
//! Documented omissions:
//! - `Guardian.hurtServer`'s thorns retaliation is wired in the hurt path
//!   (`hurt_by_guardian_thorns`, called from `mobs::hurt_mob`); it checks the
//!   `#avoids_guardian_thorns` damage-type tag and `thorns`, and reflects only a direct
//!   hit (`is_direct`), since `DamageSource` carries no direct entity id.
//! - The elder's `ClientboundGameEventPacket.GUARDIAN_ELDER_EFFECT` toast is
//!   client feedback; only the effect itself is applied.
//! - `Guardian.GuardianAttackSelector`'s `distanceToSqr > 9` half and the
//!   `randomStrollGoal.trigger()` calls are documented omissions (the selector
//!   runs without the mob's position in the port's target API, and the stroll
//!   goal instance is not reachable from a goal).

use mc_ai::goals::{
    GuardianAttackGoal, LookAtPlayerGoal, MoveTowardsRestrictionGoal,
    NearestAttackableTargetGoal, RandomLookAroundGoal, RandomStrollGoal, TargetKind,
};
use mc_ai::AiAction;
use mc_data::math::Vec3;
use mc_rules::effects::MobEffectInstance;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::entities::broadcast_sound;
use beichen_state::misc_state::SoundSource;

fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `Guardian.registerGoals` (`Guardian`); the elder inherits it.
pub fn register_goals(mob: &mut MobData) {
    let elder = matches!(mob.variant, MobVariant::ElderGuardian { .. });
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(4, Box::new(GuardianAttackGoal::new(elder)));
    // `new MoveTowardsRestrictionGoal(this, 1.0)` + flags MOVE|LOOK
    // (`Guardian`).
    goals.add_goal(5, Box::new(MoveTowardsRestrictionGoal::new(1.0)));
    // `new RandomStrollGoal(this, 1.0, 80)` + flags MOVE|LOOK
    // (`Guardian`); the elder's constructor re-intervals it to 400
    // (`ElderGuardian`).
    let stroll_interval = if elder { 400 } else { 80 };
    goals.add_goal(7, Box::new(RandomStrollGoal::new(1.0, stroll_interval, true)));
    goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(8, Box::new(LookAtPlayerGoal::new(12.0)));
    goals.add_goal(9, Box::new(RandomLookAroundGoal::new()));
    targets.add_goal(
        1,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Any, 10, true, false)
                // `GuardianAttackSelector`: players, squid, axolotls
                // (`Guardian`).
                .with_selector(|e| {
                    e.is_player
                        || e.type_id == type_id("minecraft:squid")
                        || e.type_id == type_id("minecraft:glow_squid")
                        || e.type_id == type_id("minecraft:axolotl")
                }),
        ),
    );
}

/// `Guardian.aiStep`'s server halves (`Guardian`): the elder's
/// home, the air-supply refresh in water and the land flop.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (in_water, on_ground, has_attack_target, level, pos) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let (moving, attack_target) = match mob.variant {
            MobVariant::Guardian { moving, attack_target }
            | MobVariant::ElderGuardian { moving, attack_target } => (moving, attack_target),
            _ => (false, 0),
        };
        (
            mob.ai.state.in_water,
            mob.ai.state.on_ground,
            moving && attack_target != 0,
            e.level,
            e.pos,
        )
    };
    let _ = has_attack_target;
    if in_water {
        // `if (this.isInWater()) this.setAirSupply(300)` (`Guardian`).
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.living.air_supply = 300;
            }
        }
        return;
    }
    if on_ground {
        // `Guardian`: the flop — a random horizontal push of up
        // to 0.4, `+0.5` up, a random yaw and `setOnGround(false)`. The
        // rolls are `this.random`, the guardian's own `Entity.random` stream.
        let Some((dx, dz, yaw)) = server.entity_random(eid).map(|rng| {
            (
                (rng.next_f32() * 2.0 - 1.0) * 0.4,
                (rng.next_f32() * 2.0 - 1.0) * 0.4,
                rng.next_f32() * 360.0,
            )
        }) else {
            return;
        };
        if let Some(e) = server.entity_of_mut(eid) {
            e.vel = Vec3::new(e.vel.x + dx as f64, e.vel.y + 0.5, e.vel.z + dz as f64);
            e.y_rot = yaw;
            e.on_ground = false;
            if let EntData::Mob(mob) = &mut e.data {
                mob.ai.state.on_ground = false;
                mob.ai.state.delta_movement = e.vel;
                mob.ai.state.y_rot = yaw;
            }
        }
        // `getFlopSound()` at low pitch while bouncing (`Guardian`
        // is client-side; the level sound is emitted here for parity).
        broadcast_sound(server, level, "minecraft:entity.guardian.flop", pos, SoundSource::Hostile, 1.0, 1.0);
        let _ = level;
    }
}

/// `Guardian.travel`'s water half + `GuardianMoveControl`
/// (`Guardian`).
///
/// `WaterBoundPathNavigation` steers the wanted position; the control pushes
/// the velocity and rotates the body, then `travelInWater` moves with drag
/// `0.9` and the `-0.005` idle sink.
pub fn travel_guardian(server: &mut beichen_state::ServerState, eid: i32) {
    let (in_water, target_none) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (mob.ai.state.in_water, mob.ai.state.target.is_none())
    };
    guardian_move_control(server, eid);
    if !in_water {
        // On land the generic `travelInAir` path runs (the store's normal
        // living step takes over).
        return;
    }
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let getter = crate::mobs::PhysicsWorld { world };
    let (half, mut vel, pos, tick_count) = {
        let EntData::Mob(mob) = &mut e.data else { return };
        let (w, h) = mob.dims();
        (
            Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
            mob.ai.state.delta_movement,
            e.pos,
            e.tick_count(),
        )
    };
    // `if (!isMoving() && getTarget() == null) delta.y -= 0.005`
    // (`Guardian`).
    let moving = match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::Guardian { moving, .. } | MobVariant::ElderGuardian { moving, .. } => {
                moving
            }
            _ => false,
        },
        _ => false,
    };
    if !moving && target_none {
        vel = Vec3::new(vel.x, vel.y - 0.005, vel.z);
    }
    let mut kin = mc_physics::Kinematics {
        pos,
        vel,
        step_height: 0.0,
        on_ground: e.on_ground,
        half,
        in_ground: false,
        tick_count,
        gravity_override: Some(0.0),
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: mc_physics::StepKind::Living,
    };
    // `travelInWater`: `moveRelative(0.1F, input)` (the input is zero — the
    // control drives deltaMovement), move, then `scale(0.9)`.
    let r = mc_physics::step_flying(&mut kin, &getter, 0.8999999761581421);
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
    if let EntData::Mob(mob) = &mut e.data {
        mob.ai.state.delta_movement = kin.vel;
        mob.ai.state.pos = Vec3::new(kin.pos.x, kin.pos.y - mob.dims().1 as f64 / 2.0, kin.pos.z);
    }
}

/// `Guardian.GuardianMoveControl.tick` (`Guardian`).
fn guardian_move_control(server: &mut beichen_state::ServerState, eid: i32) {
    let (wanted, speed, rot_state, nav_done, target) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (
            (
                mob.ai.controls.move_control.wanted_x,
                mob.ai.controls.move_control.wanted_y,
                mob.ai.controls.move_control.wanted_z,
            ),
            mob.ai.controls.move_control.speed_modifier,
            (
                mob.ai.state.y_rot,
                mob.ai.state.pos,
                mob.ai.state.tick_count,
                mob.ai.state.speed,
                mob.ai.state.y_body_rot,
                mob.ai.state.delta_movement,
            ),
            mob.ai.navigation.is_done(),
            mob.ai.state.target.map(|t| (t.pos, t.eye_y)),
        )
    };
    let (y_rot, pos, tick_count, cur_speed, _y_body, delta) = rot_state;
    if speed <= 0.0 || nav_done {
        // `else { setSpeed(0); setMoving(false); }` (`Guardian`).
        set_guardian_moving(server, eid, false);
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.ai.state.speed = 0.0;
                mob.ai.state.zza = 0.0;
            }
        }
        return;
    }
    if !matches!(mob_move_op(server, eid), Some(mc_ai::MoveOp::MoveTo)) {
        return;
    }
    let dx = wanted.0 - pos.x;
    let dy = wanted.1 - pos.y;
    let dz = wanted.2 - pos.z;
    let length = (dx * dx + dy * dy + dz * dz).sqrt();
    if length < 1.0e-7 {
        return;
    }
    let (xd, yd, zd) = (dx / length, dy / length, dz / length);
    let push = ((tick_count + eid) as f64 * 0.5).sin() * 0.05;
    // `Guardian`: `Math.cos`/`Math.sin` of the float product `getYRot() * 0.017453292F`.
    let rad = f64::from(y_rot * 0.017_453_292_f32);
    let cos = rad.cos();
    let sin = rad.sin();
    let y_push = ((tick_count + eid) as f64 * 0.75).sin() * 0.05;
    let target_speed = speed * 0.5; // speedModifier * MOVEMENT_SPEED (0.5)
    let new_speed = cur_speed as f64 + (target_speed - cur_speed as f64) * 0.125;
    let new_delta = Vec3::new(
        delta.x + push * cos,
        delta.y + y_push * (sin + cos) * 0.25 + new_speed * yd * 0.1,
        delta.z + push * sin,
    );
    let y_rot_d = ((mc_ai::mth::atan2(dz, dx) * 57.2957763671875) as f32) - 90.0;
    let new_yaw = mc_ai::mth::rotate_towards(y_rot, y_rot_d, 90.0);
    let eye_y = pos.y + 0.425;
    if let Some(e) = server.entity_of_mut(eid) {
        e.y_rot = new_yaw;
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.state.y_rot = new_yaw;
            mob.ai.state.y_body_rot = new_yaw;
            mob.ai.state.speed = new_speed as f32;
            mob.ai.state.delta_movement = new_delta;
            // `Guardian`: with no target the look target lerps
            // towards the path point (`lookAt(x + xd * 2, eyeY + yd, z + zd * 2)`
            // at `10, 40`).
            if target.is_none() {
                mob.ai.controls.look_control.set_look_at(
                    pos.x + xd * 2.0,
                    eye_y + yd,
                    pos.z + zd * 2.0,
                    10.0,
                    40.0,
                );
            }
        }
    }
    set_guardian_moving(server, eid, true);
}

/// The body's move-control operation (read without holding a borrow).
fn mob_move_op(server: &beichen_state::ServerState, eid: i32) -> Option<mc_ai::MoveOp> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    Some(mob.ai.controls.move_control.operation)
}

/// `Guardian.setMoving` — `DATA_ID_MOVING` (metadata 16, `Guardian`).
fn set_guardian_moving(server: &mut beichen_state::ServerState, eid: i32, moving: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let current = match &mut mob.variant {
        MobVariant::Guardian { moving, .. } | MobVariant::ElderGuardian { moving, .. } => moving,
        _ => return,
    };
    if *current == moving {
        return;
    }
    *current = moving;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        16,
        mc_protocol::metadata::EntityDataValue::Boolean(moving),
    ));
    e.meta_rev += 1;
}

/// `ElderGuardian.customServerAiStep` (`ElderGuardian`): every
/// `1200` ticks add `MINING_FATIGUE` (6000 ticks, amplifier 2) to the players
/// within 50 blocks, and set the 16-block home when absent.
pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, elder, tick_count, pos, has_home) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (
            e.level,
            matches!(mob.variant, MobVariant::ElderGuardian { .. }),
            e.tick_count(),
            e.pos,
            mob.ai.state.home_radius > 0,
        )
    };
    if !has_home {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.ai.state.home_pos = mc_data::math::BlockPos::new(
                    pos.x.floor() as i32,
                    pos.y.floor() as i32,
                    pos.z.floor() as i32,
                );
                mob.ai.state.home_radius = 16;
            }
        }
    }
    if !elder {
        return;
    }
    if (tick_count + eid) % 1200 != 0 {
        return;
    }
    let Some(effect) = mc_rules::effects::MobEffect::from_name("minecraft:mining_fatigue") else {
        return;
    };
    // `ElderGuardian.customServerAiStep` (`ElderGuardian`)
    // passes this level to `MobEffectUtil.addEffectToPlayersAround`.
    let victims: Vec<i32> = server
        .players().players
        .values()
        .filter(|p| p.level == level)
        .filter(|p| {
            let dx = p.pos.x - pos.x;
            let dy = p.pos.y - pos.y;
            let dz = p.pos.z - pos.z;
            dx * dx + dy * dy + dz * dz <= 50.0 * 50.0 && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
        })
        .map(|p| p.eid)
        .collect();
    for id in victims {
        beichen_combat::health::apply_effect(
            server,
            id,
            MobEffectInstance {
                effect: effect.id,
                duration: 6000,
                amplifier: 2,
                ambient: false,
                visible: true,
                show_icon: true,
                hidden: Vec::new(),
            },
        );
    }
}

/// `Guardian.hurtServer`'s thorns half (`Guardian`): when the guardian is not
/// moving and the damage is not in `#avoids_guardian_thorns` and not `thorns` itself, a direct
/// living attacker takes 2.0 `thorns` from the guardian. `getDirectEntity()` is the attacker
/// for a direct hit (`is_direct`); a projectile or indirect source has no direct living entity
/// here. Runs before `super.hurtServer`, so the guardian's own hurt follows.
pub fn hurt_by_guardian_thorns(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &mc_rules::damage::DamageSource<'_>,
    attacker: Option<i32>,
) {
    let is_moving = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match &mob.variant {
            MobVariant::Guardian { moving, .. } | MobVariant::ElderGuardian { moving, .. } => *moving,
            _ => return,
        }
    };
    if is_moving || source.ty.is("avoids_guardian_thorns") || source.ty.is_type("minecraft:thorns") {
        return;
    }
    let Some(cause) = attacker.filter(|_| source.is_direct == Some(true)) else {
        return;
    };
    // `this.damageSources().thorns(this)` (`Guardian`): the guardian is both the causing and the direct entity.
    let guardian_name: &'static str = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::ElderGuardian { .. }) => "minecraft:elder_guardian",
        _ => "minecraft:guardian",
    };
    let mut src = beichen_combat::health::mk_simple_source("minecraft:thorns");
    src.causing = Some(mc_rules::enchant::EntityQuery { entity_type_name: Some(guardian_name), ..Default::default() });
    src.direct = Some(mc_rules::enchant::EntityQuery { entity_type_name: Some(guardian_name), ..Default::default() });
    src.is_direct = Some(true);
    src.direct_eid = Some(eid);
    src.causing_is_living_non_player = true;
    if server.players().players.contains_key(&cause) {
        beichen_combat::health::hurt_player_with_attacker(server, cause, src, 2.0, None, Some(eid));
    } else {
        crate::mobs::hurt_mob(server, cause, &src, 2.0, Some(eid));
    }
}

/// `GuardianAttackGoal`'s damage action (`Guardian`): the
/// difficulty-scaled `indirectMagic` damage, then `Mob.doHurtTarget`.
pub fn guardian_attack(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let (elder, level) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (matches!(mob.variant, MobVariant::ElderGuardian { .. }), e.level)
    };
    let hard = server.core().config.difficulty == "hard";
    let mut damage = 1.0f32;
    if hard {
        damage += 2.0;
    }
    if elder {
        damage += 2.0;
    }
    let src = beichen_combat::health::mk_simple_source("minecraft:indirect_magic");
    if server.players().players.contains_key(&target) {
        beichen_combat::health::hurt_player_with_attacker(
            server,
            target,
            src,
            damage,
            None,
            Some(eid),
        );
    } else {
        crate::mobs::hurt_mob(server, target, &src, damage, Some(eid));
    }
    // `guardian.doHurtTarget(level, target)`.
    crate::mobs::do_hurt_target(server, eid, target);
    let _ = level;
}

/// `Guardian.setActiveAttackTarget` — `DATA_ID_ATTACK_TARGET` (metadata 17,
/// `Guardian`).
pub fn set_attack_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let current = match &mut mob.variant {
        MobVariant::Guardian { attack_target, .. }
        | MobVariant::ElderGuardian { attack_target, .. } => attack_target,
        _ => return,
    };
    if *current == target {
        return;
    }
    *current = target;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        17,
        mc_protocol::metadata::EntityDataValue::Int(target),
    ));
    e.meta_rev += 1;
}

/// The `AiAction`s the guardian goals emit (`apply_ai_actions`).
pub fn apply_action(server: &mut beichen_state::ServerState, eid: i32, action: &AiAction) {
    match *action {
        AiAction::SetGuardianAttackTarget(target) => set_attack_target(server, eid, target),
        AiAction::GuardianAttack { target } => guardian_attack(server, eid, target),
        _ => {}
    }
}
