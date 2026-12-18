//! Breeze — `Breeze`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Vanilla drives the breeze with a brain (`BreezeAi`: `Shoot`, `LongJump`,
//! `Slide`); the port keeps the shoot cycle and documents the rest:
//! - `Shoot` (`Shoot`): attack range 16 blocks (`ATTACK_RANGE_MAX_SQRT`
//!   256), a 30-tick cycle (15 charge ticks + 1 fire tick + 4 recovery ticks,
//!   then 10 ticks of cooldown), `PROJECTILE_MOVEMENT_SCALE` 0.7 and
//!   `Pose.SHOOTING` synced while the shooting window runs.
//! - `LongJump`/`Slide` (`LongJump`, `Slide`): [`super::breeze_jump`],
//!   run after the shoot cycle. `Shoot` is gated on `BREEZE_SHOOT` (`jump.shoot > 0`)
//!   and `BreezePose::Standing`, so the breeze follows the vanilla jump/slide →
//!   shoot window → cooldown → jump/slide rhythm instead of firing continuously
//!   or mid-jump. `Slide` completion arms `BREEZE_SHOOT` for 100 ticks (matching
//!   `SlideToTargetSink.stop`). IDLE's `RunOne`/`RandomStroll` are not ported.
//! - `Breeze.deflection` (`Breeze`) and `PROJECTILE_DEFLECTION`
//!   (`Breeze`): a breeze turns arrows, tridents, fireballs, throwables, shulker
//!   bullets, llama spit and firework rockets around through `deflect_entity_hit`, called from
//!   each projectile's hit path (`gameplay::entities`, `mobs::fireball`, `mobs::shulker`). Wind
//!   charges are never turned around (`Breeze`).
//!
//! Perf: the per-tick target search scans `server.players` only (`O(P)`), the
//! same bound as the warden's hearing scan.

use mc_ai::goals::{LookAtPlayerGoal, RandomLookAroundGoal};
use mc_data::math::Vec3;

use beichen_player::entity::living::{BreezePose, MobData, MobVariant};
use beichen_player::entity::store::{EntData, ThrowableKind};
use crate::entities::{broadcast_sound, deflect_reverse, set_pose};
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;

/// `Shoot.ATTACK_RANGE_MAX_SQRT` (`Shoot`) — squared.
const ATTACK_RANGE_SQR: f64 = 256.0;
/// `Shoot.SHOOT_INITIAL_DELAY_TICKS` (`Shoot`): the charge lasts 15 ticks.
const SHOOT_INITIAL_DELAY_TICKS: i32 = 15;
/// `Shoot.SHOOT_RECOVER_DELAY_TICKS` (`Shoot`): 4 ticks of recovery after the fire tick.
const SHOOT_RECOVER_DELAY_TICKS: i32 = 4;
/// The full shooting window: 15 charge ticks + the fire tick + 4 recovery ticks = 20 ticks.
const SHOOT_DURATION_TICKS: i32 = SHOOT_INITIAL_DELAY_TICKS + 1 + SHOOT_RECOVER_DELAY_TICKS;
/// `Shoot.SHOOT_COOLDOWN_TICKS` (`Shoot`): 10 ticks after the recovery.
const SHOOT_COOLDOWN: i32 = 10;
/// `Shoot.PROJECTILE_MOVEMENT_SCALE` (`Shoot`).
const PROJECTILE_MOVEMENT_SCALE: f64 = 0.7;
/// `BREEZE_SHOOT` memory duration armed after completing a slide (`SlideToTargetSink`).
const SHOOT_MEMORY_AFTER_SLIDE_TICKS: i32 = 100;
/// Jump cooldown armed when a slide finishes into a shoot window.
const SLIDE_FINISH_JUMP_COOLDOWN_TICKS: i32 = 10;

/// `Breeze.deflection` (`Breeze`): the breeze turns a projectile around when it is in
/// `#minecraft:deflects_projectiles` (`EntityTypeTags.DEFLECTS_PROJECTILES`; the tag holds only the
/// breeze, `tags.json` `[17]`). Wind charges are never turned around.
pub fn deflects_projectile(server: &beichen_state::ServerState, breeze: i32, projectile: i32) -> bool {
    let Some(e) = server.entity_of(breeze) else { return false };
    let is_deflector = !e.removed
        && matches!(
            &e.data,
            EntData::Mob(m)
                if m.type_name() == "minecraft:breeze"
                    && !m.living.dead
                    && m.living.health > 0.0
                    && m.living.death_time == 0
        )
        && mc_data::entity::EntityType::from_name(e.kind.type_name()).is_some_and(|ty| {
            mc_data::tags::contains("minecraft:entity_type", "minecraft:deflects_projectiles", ty.0)
        });
    let wind_charge = matches!(
        server.entity_of(projectile).map(|p| &p.data),
        Some(EntData::Throwable {
            kind: ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge,
            ..
        })
    );
    is_deflector && !wind_charge
}

/// `Breeze.PROJECTILE_DEFLECTION` (`Breeze`) through `Projectile.hitTargetOrDeflectSelf`
/// (`Projectile`). Unless `breeze` already deflected `projectile` (`lastDeflectedBy`,
/// `Projectile`), play `BREEZE_DEFLECT` from the breeze (source `getSoundSource()`,
/// HOSTILE for a monster, `Monster`), then `ProjectileDeflection.REVERSE` with power 1
/// (`ProjectileDeflection`), then `onDeflection(byAttack = false)` (fireballs halve their
/// push, `AbstractHurtingProjectile`), then resend the projectile (`needsSync`). The
/// breeze never hurts the projectile's target: the caller stops the hit either way.
pub fn deflect_projectile(server: &mut beichen_state::ServerState, breeze: i32, projectile: i32) {
    let Some(last) = server.entity_of(projectile).map(|e| e.last_deflected_by) else { return };
    if last == Some(breeze) {
        return;
    }
    let Some(pos) = server.entity_of(breeze).map(|e| e.pos) else { return };
    broadcast_sound(server, server.entity_level(breeze), "minecraft:entity.breeze.deflect", pos, SoundSource::Hostile, 1.0, 1.0);
    if !deflect_reverse(server, projectile, (1.0, 1.0, 1.0)) {
        return;
    }
    if let Some(e) = server.entity_of_mut(projectile) {
        e.last_deflected_by = Some(breeze);
        crate::mobs::fireball::on_deflection(e, false);
    }
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&projectile) {
        tr.needs_sync = true;
    }
}

/// `Projectile.hitTargetOrDeflectSelf` (`Projectile`) for a projectile that touches
/// `victim`. Returns `true` when `victim` is a breeze that deflects it: the non-`NONE` result
/// stops the hit (no `onHit`, no `onHitEntity`) and the projectile keeps flying. Returns `false`
/// for a plain hit, so the caller runs its normal hit path.
pub fn deflect_entity_hit(server: &mut beichen_state::ServerState, projectile: i32, victim: i32) -> bool {
    if !deflects_projectile(server, victim, projectile) {
        return false;
    }
    deflect_projectile(server, victim, projectile);
    true
}

/// `Breeze.registerGoals` (`Breeze`) — the brain owns the real set; the
/// look goals keep the body tracking.
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(5, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(RandomLookAroundGoal::new()));
}

/// `Breeze.setPose` for the shoot behaviour: only while the jump machine is
/// standing (a jump pose owns the synched pose while active).
fn sync_shoot_pose(server: &mut beichen_state::ServerState, eid: i32, shooting: bool) {
    let jump_standing = server.entity_of(eid).is_some_and(|e| match &e.data {
        EntData::Mob(mob) => matches!(
            mob.variant,
            MobVariant::Breeze { jump, .. } if jump.pose == BreezePose::Standing
        ),
        _ => false,
    });
    if jump_standing {
        let pose = if shooting {
            beichen_player::pose::SHOOTING
        } else {
            beichen_player::pose::STANDING
        };
        set_pose(server, eid, pose);
    }
}

/// The shoot cycle: gated on `BREEZE_SHOOT` (`jump.shoot > 0`, or stuck as a
/// passenger) and `BreezePose::Standing`, with nearest player in range →
/// 15 charge ticks + 1 fire tick + 4 recovery ticks → 10-tick cooldown (`Shoot`).
/// `charge_ticks` counts the remaining ticks of the 20-tick shooting window while
/// it runs (0 = idle).
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((alive, mut charge, mut cooldown, jump_shoot, jump_pose, is_stuck)) =
        server.entity_of(eid).and_then(|e| match &e.data {
            EntData::Mob(mob) => match mob.variant {
                MobVariant::Breeze { charge_ticks, cooldown, jump } => {
                    let alive = !e.removed
                        && !mob.living.dead
                        && mob.living.health > 0.0
                        && mob.living.death_time == 0;
                    let is_stuck = e.vehicle.is_some();
                    Some((alive, charge_ticks, cooldown, jump.shoot, jump.pose, is_stuck))
                }
                _ => None,
            },
            _ => None,
        })
    else {
        return;
    };
    if !alive {
        // Cancel any pending/charged shot immediately once the breeze is dead or dying.
        if charge > 0 || cooldown > 0 {
            if let Some(e) = server.entity_of_mut(eid) {
                if let EntData::Mob(mob) = &mut e.data {
                    if let MobVariant::Breeze { charge_ticks, cooldown: cd, .. } = &mut mob.variant {
                        *charge_ticks = 0;
                        *cd = 0;
                    }
                }
            }
        }
        return;
    }
    // `Shoot`'s target is `ATTACK_TARGET`, the nearest attackable player (`attack_target`), aimed at `getY(0.3)`.
    let target: Option<(i32, Vec3)> = attack_target(server, eid).map(|t| (t.eid, t.aim()));
    let was_shooting = charge > 0;
    let was_cooling = cooldown > 0;
    let was_sliding = jump_pose == BreezePose::Sliding;
    let can_shoot = jump_pose == BreezePose::Standing && (jump_shoot > 0 || is_stuck);
    if was_cooling {
        cooldown -= 1;
    }
    if can_shoot && let Some((_tid, tpos)) = target {
        if charge > 0 {
            charge -= 1;
            // The fire tick: 15 charge ticks have elapsed; 4 recovery ticks remain.
            if charge == SHOOT_RECOVER_DELAY_TICKS {
                shoot(server, eid, tpos);
            }
            if charge == 0 {
                cooldown = SHOOT_COOLDOWN;
                sync_shoot_pose(server, eid, false);
            }
        } else if cooldown == 0 && !was_cooling {
            // Start the 20-tick shooting window: 15 charge ticks, the fire
            // tick and 4 recovery ticks; `Pose.SHOOTING` covers the window.
            charge = SHOOT_DURATION_TICKS;
            sync_shoot_pose(server, eid, true);
            // `Shoot.start`: `breeze.playSound(BREEZE_INHALE, 1.0F, 1.0F)`.
            if server.entity_of(eid).is_some_and(|e| !e.silent) {
                let level = server.entity_level(eid);
                let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
                broadcast_sound(
                    server,
                    level,
                    "minecraft:entity.breeze.inhale",
                    feet,
                    SoundSource::Hostile,
                    1.0,
                    1.0,
                );
            }
            charge -= 1;
        }
    } else {
        charge = 0;
        if was_shooting {
            sync_shoot_pose(server, eid, false);
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Breeze { charge_ticks, cooldown: cd, .. } =
                &mut mob.variant
            {
                *charge_ticks = charge;
                *cd = cooldown;
            }
        }
    }
    // `BreezeAi` FIGHT's `LongJump`/`Slide` (after `Shoot`, `BreezeAi`).
    crate::mobs::breeze_jump::tick(server, eid);
    // `SlideToTargetSink.stop`: completing a slide with an active target arms
    // `BREEZE_SHOOT` so close-range breezes enter a shoot window after sliding.
    if was_sliding && target.is_some() {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Breeze { jump, .. } = &mut mob.variant {
                    if jump.pose == BreezePose::Standing && jump.shoot == 0 {
                        jump.shoot = SHOOT_MEMORY_AFTER_SLIDE_TICKS;
                        jump.cooldown = jump.cooldown.max(SLIDE_FINISH_JUMP_COOLDOWN_TICKS);
                    }
                }
            }
        }
    }
}

/// `Breeze.getFiringYPosition`'s eye height: `EntityTypes.BREEZE` `eyeHeight(1.3452F)` (`EntityTypes`).
const BREEZE_EYE_HEIGHT: f64 = 1.3452;
/// `Breeze.getFiringYPosition` (`Breeze`): `getY() + getBbHeight() / 2.0F + 0.30000001192092896`.
const FIRING_Y_OFFSET: f64 = 0.30000001192092896;
/// `target.getY(0.3)` (`Shoot`): the aim anchor is the target's feet plus 0.3 × its bounding-box height.
const TARGET_ANCHOR_SCALE: f64 = 0.3;
/// `target.getY(0.8)` for a target that is a passenger (`Shoot`, `target.isPassenger() ? 0.8 : 0.3`).
const PASSENGER_ANCHOR_SCALE: f64 = 0.8;

/// The breeze's attack target (`ATTACK_TARGET`) as `Shoot` and `LongJump` read it.
pub struct AttackTarget {
    pub eid: i32,
    /// The target's feet (`Entity.position()`).
    pub feet: Vec3,
    /// `Entity.yHeadRot`.
    pub head_yaw: f32,
    /// The target's bounding-box height for its current pose.
    pub bb_height: f64,
    /// `target.isPassenger()`: the target rides a vehicle, which moves the aim anchor up (`Shoot`).
    pub is_passenger: bool,
}

impl AttackTarget {
    /// `target.getY(target.isPassenger() ? 0.8 : 0.3)` in feet/x/z form: where `Shoot` aims (`Shoot`).
    pub fn aim(&self) -> Vec3 {
        let scale = if self.is_passenger { PASSENGER_ANCHOR_SCALE } else { TARGET_ANCHOR_SCALE };
        Vec3::new(self.feet.x, self.feet.y + scale * self.bb_height, self.feet.z)
    }
}

/// `Sensor`'s `ATTACK_TARGET_CONDITIONS` (`TargetingConditions.forCombat().range(16)`) over the `NEAREST_LIVING_ENTITIES`
/// order (nearest first). `Breeze.canAttack` (`Breeze`) limits the targets to a player or an iron golem; each
/// must have its feet within 16 blocks (`TargetingConditions.test`: `distanceToSqr` against `range²`) and be visible from
/// the breeze's eyes (`Sensing.hasLineOfSight`). Spectators are excluded (`NO_CREATIVE_OR_SPECTATOR`). Ties keep the
/// players first (the stable sort over the player scan, then the golem scan).
pub fn attack_target(server: &beichen_state::ServerState, eid: i32) -> Option<AttackTarget> {
    let (level, feet) = server.entity_of(eid).map(|e| (e.level, e.feet_pos()))?;
    let eye = Vec3::new(feet.x, feet.y + BREEZE_EYE_HEIGHT, feet.z);
    // (distance², eye point of the target, the target)
    let mut candidates: Vec<(f64, Vec3, AttackTarget)> = Vec::new();
    for p in server.players().players.values() {
        if p.dead
            || p.level != level
            || matches!(
                p.gamemode,
                beichen_player::GAMEMODE_SPECTATOR | beichen_player::GAMEMODE_CREATIVE
            )
        {
            continue;
        }
        let d = dist_sqr(p.pos, feet);
        if d > ATTACK_RANGE_SQR {
            continue;
        }
        let target_eye = Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z);
        let bb = beichen_player::movement::player_box(p.pose, p.pos);
        let t = AttackTarget {
            eid: p.eid,
            feet: p.pos,
            head_yaw: p.y_rot,
            bb_height: bb.max_y - bb.min_y,
            is_passenger: beichen_gameplay_world::passengers::vehicle_of(server, p.eid).is_some(),
        };
        candidates.push((d, target_eye, t));
    }
    for e in server.level(level).entities.iter() {
        if e.removed || e.kind.type_name() != "minecraft:iron_golem" {
            continue;
        }
        let EntData::Mob(m) = &e.data else { continue };
        if m.living.dead || m.living.health <= 0.0 {
            continue;
        }
        let golem_feet = e.feet_pos();
        let d = dist_sqr(golem_feet, feet);
        if d > ATTACK_RANGE_SQR {
            continue;
        }
        // The iron golem's eye height is 0.85 of its height (the `EntityDimensions` default).
        let h = m.dims().1;
        let target_eye = Vec3::new(golem_feet.x, golem_feet.y + 0.85 * h as f64, golem_feet.z);
        let t = AttackTarget {
            eid: e.eid,
            feet: golem_feet,
            head_yaw: m.ai.state.y_head_rot,
            bb_height: h as f64,
            is_passenger: beichen_gameplay_world::passengers::vehicle_of(server, e.eid).is_some(),
        };
        candidates.push((d, target_eye, t));
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    candidates
        .into_iter()
        .find(|(_, target_eye, _)| has_line_of_sight(server, level, eye, *target_eye))
        .map(|(_, _, t)| t)
}

fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// `Sensing.hasLineOfSight` (eye to eye, colliders only): the segment misses every collision shape.
fn has_line_of_sight(server: &beichen_state::ServerState, level: LevelId, from: Vec3, to: Vec3) -> bool {
    let world = &server.level(level).world;
    let view = crate::mobs::long_jump::BlockView {
        world,
        game_time: 0,
        rng: mc_ai::SimpleRng::new(0),
    };
    mc_physics::clip::clip_blocks(from, to, &view, mc_physics::clip::ShapeMode::Collider, mc_physics::clip::FluidMode::None)
        .is_none()
}

/// `Shoot.tick`'s spread (`Shoot`): `5 - level.getDifficulty().getId() * 4` (peaceful 5, easy 1, normal -3,
/// hard -7). The distance does not change it.
pub fn shot_uncertainty(difficulty_id: i32) -> f32 {
    (5 - difficulty_id * 4) as f32
}

/// `Shoot.tick` (`Shoot`): `new BreezeWindCharge(breeze, level)` at the firing point
/// (`BreezeWindCharge`), launched at `0.7` toward `aim` (the target's `getY(0.3)` anchor) with the difficulty
/// spread. `aim` is the anchor [`AttackTarget::aim`] returns.
pub fn shoot(server: &mut beichen_state::ServerState, eid: i32, aim: Vec3) {
    let Some((feet, height, level)) = server.entity_of(eid).and_then(|e| {
        if e.removed {
            return None;
        }
        match &e.data {
            EntData::Mob(m)
                if !m.living.dead && m.living.health > 0.0 && m.living.death_time == 0 =>
            {
                Some((e.feet_pos(), m.dims().1 as f64, e.level))
            }
            _ => None,
        }
    }) else {
        return;
    };
    // `getFiringYPosition()`: the feet plus half the live bounding-box height plus the 0.3 offset.
    let firing_y = feet.y + height / 2.0 + FIRING_Y_OFFSET;
    let (xd, yd, zd) = (aim.x - feet.x, aim.y - firing_y, aim.z - feet.z);
    // The wind charge box is 0.3125 (`Kinematics::default_half_extents`); the store keeps the physics centre, so the
    // charge is placed at the firing point plus half its height, as the arrow spawn does.
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:breeze_wind_charge").y;
    let spawn = Vec3::new(feet.x, firing_y + half_y, feet.z);
    let uncertainty = shot_uncertainty(crate::mobs::difficulty_id(beichen_combat::health::difficulty_damage(server)));
    let stack = beichen_player::entity::living::empty_stack();
    // The wind charge's own `Entity.random` stream carries the launch spread
    // (`Projectile.getMovementToShoot`, `Projectile`); the
    // spawned charge continues that stream (`spawn_entity_built`).
    crate::entities::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let vel = crate::mobs::shoot_direction(xd, yd, zd, PROJECTILE_MOVEMENT_SCALE as f32, uncertainty, rng);
        let (yaw, pitch) = crate::mobs::velocity_rotations(vel);
        (
            EntData::Throwable {
                kind: ThrowableKind::BreezeWindCharge,
                owner: Some(eid),
                life: 0,
                stack,
                accel: 0.0,
            },
            vel,
            yaw,
            pitch,
        )
    });
    // `breeze.playSound(BREEZE_SHOOT, 1.5F, 1.0F)` (`Shoot`). `Entity.playSound` plays nothing for a silent entity
    // (`Entity`); the breeze is a `Monster`, so the source is HOSTILE (`Monster`).
    if server.entity_of(eid).is_some_and(|e| !e.silent) {
        broadcast_sound(server, level, "minecraft:entity.breeze.shoot", feet, SoundSource::Hostile, 1.5, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::shot_uncertainty;

    /// `Shoot`: `5 - level.getDifficulty().getId() * 4` (ids: peaceful 0, easy 1, normal 2, hard 3). The launch
    /// spread depends on the difficulty alone, never on the distance to the target.
    #[test]
    fn the_spread_is_set_by_difficulty_not_distance() {
        assert_eq!(shot_uncertainty(0), 5.0);
        assert_eq!(shot_uncertainty(1), 1.0);
        assert_eq!(shot_uncertainty(2), -3.0);
        assert_eq!(shot_uncertainty(3), -7.0);
    }
}
