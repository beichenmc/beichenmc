//! Camel — `Camel` and
//! `CamelAi` (the rideable half lives in `horse.rs`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! `Camel.registerGoals` is empty (`Camel`); the behaviour is the
//! `CamelAi` brain (`CamelAi`: CORE + IDLE) plus the pose machine in
//! `Camel.tick`. The port keeps:
//!
//! - **Sit / stand** (`Camel.sitDown`/`standUp`, `Camel`;
//!   `CamelAi.RandomSitting`, `CamelAi`). `LAST_POSE_CHANGE_TICK`
//!   (metadata 20) is negative while sitting; `getPoseTime()` is
//!   `gameTime - |tick|` and the pose is in transition for 40 ticks sitting /
//!   52 standing (`isInPoseTransition`). Every 20 seconds of
//!   standing on the ground, unleashed and without a rider, an idle camel
//!   toggles its pose (`RandomSitting(20)`). Sitting camels refuse to move
//!   (`refuseToMove`) and stand up instantly in water
//!   (`Camel.tick`). A walk target makes a sitting camel stand up
//!   (`CamelMoveControl.tick`).
//! - **Dash** (`Camel.executeRidersJump`): the ridden jump sets
//!   `dashCooldown = 55` and `DASH` (metadata 19); `Camel.tick`
//!    clears the flag once `dashCooldown < 50` back on the ground
//!   and plays `entity.camel.dash_ready` when the cooldown reaches zero.
//!   `onPlayerJump` only accepts the jump with a saddle, a clear
//!   cooldown and on the ground.
//!
//! Documented omissions:
//! - The client animation states (`sitAnimationState`, `dashAnimationState`, …)
//!   and `CamelBodyRotationControl`/`CamelLookControl`'s pose gates are
//!   client-side.
//! - `CamelAi`'s `AnimalMakeLove`/`FollowTemptation`/`BabyFollowAdult` entries
//!   are the shared breed/tempt/follow goals registered in `horse.rs`; the
//!   `RandomLookAround(150..=250)` and stroll entries are the shared goal set.
//! - `CamelHusk` shares this module's pose machine (`CamelHusk` extends
//!   `Camel`), but its `dash` is dead code in vanilla (`CamelHusk` overrides
//!   nothing; the type has no riders), so the dash calls are camel-only.
//!
//! Perf: the pose machine is two integer compares per tick per camel; the
//! 20-second sitting roll draws one number when the pose timer expires.

use mc_data::math::{Aabb, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_state::misc_state::SoundSource;

/// `CamelAi.RandomSitting`'s `minimalPoseTimeSec * 20` (`CamelAi`).
pub const MINIMAL_POSE_TICKS: i64 = 20 * 20;
/// `Camel.isInPoseTransition`'s windows (`Camel`): 40 sitting,
/// 52 standing.
pub const SIT_TRANSITION: i64 = 40;
pub const STAND_TRANSITION: i64 = 52;
/// `Camel.executeRidersJump`'s `dashCooldown = 55`.
pub const DASH_COOLDOWN: i32 = 55;
/// `Camel.tick`'s dash clear threshold.
const DASH_CLEAR_AT: i32 = 50;

/// `Camel.registerGoals` (`Camel`) — empty in vanilla. The shared
/// `AbstractHorse` goal set comes from `horse::register_goals`.
pub fn register_goals(_mob: &mut MobData) {}

/// `(dashing, last_pose_change_tick, dash_cooldown)` of a live camel/husk.
pub fn camel_state(server: &beichen_state::ServerState, eid: i32) -> Option<(bool, i64, i32)> {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match m.variant {
            MobVariant::Camel { dashing, last_pose_change_tick, dash_cooldown, .. }
            | MobVariant::CamelHusk { dashing, last_pose_change_tick, dash_cooldown, .. } => {
                Some((dashing, last_pose_change_tick, dash_cooldown))
            }
            _ => None,
        },
        _ => None,
    }
}

/// `Camel.isCamelSitting`: `LAST_POSE_CHANGE_TICK < 0`.
pub fn is_sitting(last_pose_change_tick: i64) -> bool {
    last_pose_change_tick < 0
}

/// `Camel.getPoseTime`: `gameTime - abs(LAST_POSE_CHANGE_TICK)`.
pub fn pose_time(game_time: i64, last_pose_change_tick: i64) -> i64 {
    game_time - last_pose_change_tick.abs()
}

/// `Camel.isInPoseTransition`.
pub fn in_pose_transition(game_time: i64, last_pose_change_tick: i64) -> bool {
    let sitting = is_sitting(last_pose_change_tick);
    pose_time(game_time, last_pose_change_tick) < if sitting { SIT_TRANSITION } else { STAND_TRANSITION }
}

/// `Camel.refuseToMove`: sitting or mid-transition.
pub fn refuse_to_move(game_time: i64, last_pose_change_tick: i64) -> bool {
    is_sitting(last_pose_change_tick) || in_pose_transition(game_time, last_pose_change_tick)
}

/// `Camel.canCamelChangePose` (`Camel`): the target pose's box
/// at the feet must have no block collision (`wouldNotSuffocateAtTargetPose`,
/// `LivingEntity`). `sitting` is the camel's current pose.
fn can_change_pose(server: &beichen_state::ServerState, eid: i32, sitting: bool) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    let (w, h, _) = MobData::camel_dims(crate::mobs::mob_is_baby(mob), !sitting);
    let feet = e.feet_pos();
    let hw = w as f64 / 2.0;
    let target = Aabb::new(feet.x - hw, feet.y, feet.z - hw, feet.x + hw, feet.y + h as f64, feet.z + hw);
    crate::spawning::no_collision(server, e.level, target)
}

/// `Camel.sitDown`: `SIT` sound, `Pose.SITTING`,
/// `resetLastPoseChangeTick(-gameTime)`.
pub fn sit_down(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some((_, last, _)) = camel_state(server, eid) else { return false };
    if is_sitting(last) {
        return false;
    }
    let game_time = server.level(server.entity_level(eid)).world_ticks.game_time();
    if !can_change_pose(server, eid, true) {
        return false;
    }
    let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.camel.sit", pos, SoundSource::Neutral, 1.0, 1.0);
    crate::entities::set_pose(server, eid, beichen_player::pose::SITTING);
    write_pose_tick(server, eid, -game_time);
    true
}

/// `Camel.standUp`: `STAND` sound, `Pose.STANDING`,
/// `resetLastPoseChangeTick(gameTime)`.
pub fn stand_up(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some((_, last, _)) = camel_state(server, eid) else { return false };
    if !is_sitting(last) {
        return false;
    }
    let game_time = server.level(server.entity_level(eid)).world_ticks.game_time();
    let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.camel.stand", pos, SoundSource::Neutral, 1.0, 1.0);
    crate::entities::set_pose(server, eid, beichen_player::pose::STANDING);
    write_pose_tick(server, eid, game_time);
    true
}

/// `Camel.standUpInstantly`: `Pose.STANDING`,
/// `resetLastPoseChangeTickToFullStand` = `max(0, gameTime - 52 - 1)`.
pub fn stand_up_instantly(server: &mut beichen_state::ServerState, eid: i32) {
    let game_time = server.level(server.entity_level(eid)).world_ticks.game_time();
    crate::entities::set_pose(server, eid, beichen_player::pose::STANDING);
    write_pose_tick(server, eid, (game_time - STAND_TRANSITION - 1).max(0));
}

/// `resetLastPoseChangeTick` — also the metadata 20 write.
fn write_pose_tick(server: &mut beichen_state::ServerState, eid: i32, tick: i64) {
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        match &mut mob.variant {
            MobVariant::Camel { last_pose_change_tick, .. }
            | MobVariant::CamelHusk { last_pose_change_tick, .. } => {
                *last_pose_change_tick = tick;
            }
            _ => return,
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            20,
            mc_protocol::metadata::EntityDataValue::Long(tick),
        ));
    }
}

/// `Camel.setDashing` — `DASH` metadata 19.
fn set_dashing(server: &mut beichen_state::ServerState, eid: i32, dashing: bool) {
    let changed = {
        let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) else {
            return;
        };
        match &mut mob.variant {
            MobVariant::Camel { dashing: d, dash_cooldown, .. } => {
                if *d == dashing {
                    false
                } else {
                    *d = dashing;
                    // `onSyncedDataUpdated(DASH)`: the flag flip
                    // arms the cooldown when it was zero.
                    if *dash_cooldown == 0 {
                        *dash_cooldown = DASH_COOLDOWN;
                    }
                    true
                }
            }
            MobVariant::CamelHusk { dashing: d, .. } => {
                if *d == dashing {
                    false
                } else {
                    *d = dashing;
                    true
                }
            }
            _ => return,
        }
    };
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                19,
                mc_protocol::metadata::EntityDataValue::Boolean(dashing),
            ));
        }
    }
}

/// `Camel.onPlayerJump`: a saddled camel on the ground with a
/// clear cooldown accepts the ridden jump; `executeRidersJump`
/// then launches it along its look vector and arms the dash.
///
/// Returns whether the jump ran.
pub fn on_player_jump(server: &mut beichen_state::ServerState, eid: i32, amount: f32) -> bool {
    let Some((_, _, cooldown)) = camel_state(server, eid) else { return false };
    let (saddled, on_ground, look, speed, fall_factor) = {
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        (
            !mob.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty(),
            e.on_ground,
            (e.x_rot, e.y_rot),
            mob.living.attributes.value_now("movement_speed"),
            mob.living.attributes.value_now("jump_strength"),
        )
    };
    if !saddled || cooldown > 0 || !on_ground {
        return false;
    }
    let amount = amount.max(0.0).min(1.0);
    // `getLookAngle().multiply(1, 0, 1).normalize().scale(22.2222 * amount *
    // movementSpeed * blockSpeedFactor).add(0, 1.4285 * amount *
    // jumpMomentum, 0)`; `blockSpeedFactor` is 1.0 on the platform.
    let (x_rot, y_rot) = look;
    // `getLookAngle()` = `calculateViewVector(xRot, yRot)` (`Entity`); only x and z survive `multiply(1, 0, 1)`.
    let view = mc_rules::projectile::calculate_view_vector(x_rot, y_rot);
    let (mut lx, mut lz) = (view.x, view.z);
    let len = (lx * lx + lz * lz).sqrt();
    if len > 1.0e-6 {
        lx /= len;
        lz /= len;
    }
    let horizontal = 22.2222 * amount as f64 * speed;
    let vertical = 1.4285 * amount as f64 * fall_factor;
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = Vec3::new(lx * horizontal, vertical, lz * horizontal);
    }
    set_dashing(server, eid, true);
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        match &mut mob.variant {
            MobVariant::Camel { dash_cooldown, .. } => *dash_cooldown = DASH_COOLDOWN,
            MobVariant::CamelHusk { .. } => {}
            _ => {}
        }
    }
    let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.camel.dash", pos, SoundSource::Neutral, 1.0, 1.0);
    true
}

/// The per-tick camel machine (`Camel.tick`): the dash end, the
/// cooldown countdown, the water stand-up and `RandomSitting`.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((mut dashing, last_pose_tick, mut dash_cooldown)) = camel_state(server, eid) else {
        return;
    };
    let (
        level,
        on_ground,
        in_liquid,
        panicking,
        is_passenger,
        leashed,
        has_rider,
        feet,
        wants_to_move,
        no_ai,
    ) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if mob.living.dead {
            return;
        }
        (
            e.level,
            e.on_ground,
            mob.ai.state.in_liquid,
            mob.ai.state.is_panicking,
            e.vehicle.is_some(),
            mob.leash.is_some(),
            !e.passengers.is_empty(),
            e.feet_pos(),
            mob.ai.navigation.is_in_progress(),
            mob.no_ai,
        )
    };
    let game_time = server.level(level).world_ticks.game_time();
    let world = &server.level(level).world;
    let in_water = world
        .block_state(mc_data::math::BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        ))
        .block()
        .name()
        == "minecraft:water";

    // `Camel.tick`.
    if dashing && dash_cooldown < DASH_CLEAR_AT && (on_ground || in_liquid || is_passenger) {
        set_dashing(server, eid, false);
        dashing = false;
    }
    if dash_cooldown > 0 {
        dash_cooldown -= 1;
        if dash_cooldown == 0 {
            crate::entities::broadcast_sound(
                server,
                level,
                "minecraft:entity.camel.dash_ready",
                feet,
                SoundSource::Neutral,
                1.0,
                1.0,
            );
        }
    }
    // `if (isCamelSitting() && isInWater()) standUpInstantly()`. The tick goes on: the pose toggle below is
    // guarded by `!in_water`, and the dash state is written back at the end.
    if in_water && is_sitting(last_pose_tick) {
        stand_up_instantly(server, eid);
    }
    // `CamelAi.RandomSitting` (`CamelAi`): the pose toggle. It is a brain
    // behaviour, and a NoAI mob runs no brain (`Mob.isEffectiveAi`, `Mob`).
    let pose_ticks = pose_time(game_time, last_pose_tick);
    if !no_ai
        && !in_water
        && pose_ticks >= MINIMAL_POSE_TICKS
        && !leashed
        && on_ground
        && !has_rider
        && can_change_pose(server, eid, is_sitting(last_pose_tick))
    {
        // A camel with a walk target stands instead of sitting
        // (`CamelMoveControl.tick`).
        if is_sitting(last_pose_tick) {
            stand_up(server, eid);
        } else if !panicking && !wants_to_move {
            sit_down(server, eid);
        }
    }

    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        match &mut mob.variant {
            MobVariant::Camel { dashing: d, dash_cooldown: dc, .. }
            | MobVariant::CamelHusk { dashing: d, dash_cooldown: dc, .. } => {
                *d = dashing;
                *dc = dash_cooldown;
            }
            _ => {}
        }
    }
}

/// `Camel.getJumpCooldown` — the `dashCooldown` the mounted
/// sprint bonus reads (`getRiddenSpeed`).
pub fn jump_cooldown(server: &beichen_state::ServerState, eid: i32) -> i32 {
    camel_state(server, eid).map(|s| s.2).unwrap_or(0)
}
