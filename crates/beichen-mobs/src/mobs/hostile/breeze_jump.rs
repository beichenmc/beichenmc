//! Breeze `LongJump` and `Slide` — `BreezeAi.initFightActivity`
//! (`BreezeAi`: FIGHT = `StopAttackingIfTargetInvalid`, `Shoot`,
//! `LongJump`, `ShootWhenStuck`, `Slide`), `LongJump`, `Slide` and
//! `BreezeUtil`.
//!
//! Port notes:
//! - Brain memories are plain fields of [`BreezeJump`]; a `setMemoryWithExpiry`
//!   of `n` ticks is a countdown that [`tick`] decrements first (`Brain.tick`
//!   expiries run before the behaviours).
//! - `ATTACK_TARGET` is `breeze::attack_target`: the nearest player within 16 blocks that the breeze can see
//!   (`TargetingConditions.forCombat().range(16)`), shared with `Shoot`.
//! - FIGHT needs `WALK_TARGET` absent; the navigation's `is_done()` stands in
//!   for that. IDLE (`SlideToTargetSink`, `RunOne`, `DoNothing`) is not ported
//!   (see `breeze.rs`), so outside FIGHT the jump machine simply stops.
//! - `Entity.setDiscardFriction` is not modelled (the goat's launch omits it too).
//! - `randomPointBehindTarget`'s `nextGaussian` is the uncached polar method
//!   ([`next_gaussian`]); `Slide`'s inner-ring `DefaultRandomPos.getPosAway` is
//!   not ported, so inside the inner ring the point is drawn from the other two.
//! - `LongJump.canRun`'s deep-fluid arm is approximated: any water contact
//!   blocks a new jump, and any fluid above the feet counts as water.
//!
//! Every helper here takes the live `Server`; the random draws use the mob's
//! own stream (`breeze.getRandom()`, `Entity.random`).

use beichen_player::entity::living::{BreezeJump, BreezePose, MobVariant};
use mc_data::math::{BlockPos, Vec3};
use mc_physics::clip::{clip_blocks, FluidMode, ShapeMode};

use crate::mobs::goat;
use crate::mobs::long_jump::BlockView;
use beichen_player::entity::store::EntData;
use crate::entities::{broadcast_sound, set_pose};
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;

/// `BlockPos.above(n)` / `below` (`n` negative), the cell `n` blocks up.
trait AboveBy {
    fn above_by(self, n: i32) -> Self;
}

impl AboveBy for BlockPos {
    fn above_by(self, n: i32) -> Self {
        BlockPos::new(self.x, self.y + n, self.z)
    }
}

/// `LongJump.INHALING_DURATION_TICKS` (`Math.round(10.0F)`).
const INHALING_DURATION_TICKS: i32 = 10;
/// `LongJump.JUMP_COOLDOWN_TICKS` / `JUMP_COOLDOWN_WHEN_HURT_TICKS`.
const JUMP_COOLDOWN_TICKS: i32 = 10;
const JUMP_COOLDOWN_WHEN_HURT_TICKS: i32 = 2;
/// `LongJump.tick`'s `setMemoryWithExpiry(BREEZE_SHOOT, 100L)` (`LongJump`).
const SHOOT_MEMORY_AFTER_JUMP_TICKS: i32 = 100;
/// `LongJump.ALLOWED_ANGLES`.
const ALLOWED_ANGLES: [i32; 5] = [40, 55, 60, 75, 80];
/// `LongJump.calculateOptimalJumpVector`'s `0.058333334F` multiplier.
const MAX_JUMP_VELOCITY_MULTIPLIER: f32 = 0.058333334;
/// `Slide.start`'s `BreezeAi.SPEED_MULTIPLIER_WHEN_SLIDING` (`BreezeAi`).
const SPEED_WHEN_SLIDING: f64 = 0.6;
/// `BreezeUtil.MAX_LINE_OF_SIGHT_TEST_RANGE` (`BreezeUtil`).
const MAX_LINE_OF_SIGHT_TEST_RANGE: f64 = 50.0;

/// The attack target's snapshot: its feet and head yaw (`Entity.yHeadRot`).
#[derive(Clone, Copy)]
struct Target {
    pos: Vec3,
    head_yaw: f32,
}

/// `Entity.closerThan` / `Vec3.distanceToSqr`.
fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

fn block_at(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> mc_data::block::BlockState {
    server.level(level).world.block_state(pos)
}

/// The jump's target is the breeze's `ATTACK_TARGET` (`breeze::attack_target`): the nearest player that passes
/// `TargetingConditions.forCombat().range(16)` with line of sight, the same memory `Shoot` reads.
fn attack_target(server: &beichen_state::ServerState, eid: i32) -> Option<Target> {
    crate::mobs::breeze::attack_target(server, eid).map(|t| Target { pos: t.feet, head_yaw: t.head_yaw })
}

/// `Mth.lerp(delta, start, end)`.
fn lerp(delta: f64, start: f64, end: f64) -> f64 {
    start + delta * (end - start)
}

/// `RandomSource.nextGaussian` (uncached polar method; see the module notes).
fn next_gaussian(rng: &mut mc_random::GameRng) -> f64 {
    loop {
        let v1 = 2.0 * rng.next_f64() - 1.0;
        let v2 = 2.0 * rng.next_f64() - 1.0;
        let s = v1 * v1 + v2 * v2;
        if s < 1.0 && s != 0.0 {
            return v1 * (-2.0 * s.ln() / s).sqrt();
        }
    }
}

/// `BreezeUtil.randomPointBehindTarget` (`BreezeUtil`).
fn random_point_behind_target(target: Target, rng: &mut mc_random::GameRng) -> Vec3 {
    let view_angle = target.head_yaw + 180.0 + next_gaussian(rng) as f32 * 90.0 / 2.0;
    let r = lerp(rng.next_f32() as f64, 4.0, 8.0);
    let dir = mc_ai::mth::direction_from_rotation(0.0, view_angle);
    Vec3::new(
        target.pos.x + dir.x * r,
        target.pos.y + dir.y * r,
        target.pos.z + dir.z * r,
    )
}

/// `Slide.randomPointInMiddleCircle` (`Slide`).
fn random_point_in_middle_circle(feet: Vec3, enemy: Vec3, rng: &mut mc_random::GameRng) -> Vec3 {
    let direction = Vec3::new(enemy.x - feet.x, enemy.y - feet.y, enemy.z - feet.z);
    let len = (direction.x * direction.x + direction.y * direction.y + direction.z * direction.z).sqrt();
    let distance = len - lerp(rng.next_f64(), 8.0, 4.0);
    let (nx, ny, nz) = (direction.x / len, direction.y / len, direction.z / len);
    Vec3::new(feet.x + nx * distance, feet.y + ny * distance, feet.z + nz * distance)
}

/// `BreezeUtil.hasLineOfSight` (`BreezeUtil`): the segment from the
/// breeze's position misses every collision shape.
fn has_line_of_sight(server: &beichen_state::ServerState, level: LevelId, feet: Vec3, target: Vec3, follow_range: f64) -> bool {
    if dist(target, feet) > MAX_LINE_OF_SIGHT_TEST_RANGE.max(follow_range) {
        return false;
    }
    let world = &server.level(level).world;
    let view = BlockView {
        world,
        game_time: 0,
        rng: mc_ai::SimpleRng::new(0),
    };
    clip_blocks(feet, target, &view, ShapeMode::Collider, FluidMode::None).is_none()
}

fn dist(a: Vec3, b: Vec3) -> f64 {
    dist_sqr(a, b).sqrt()
}

/// `LongJump.snapToSurface` (`LongJump`): the first block face
/// found by casting 10 blocks down, else up, as the cell above it.
fn snap_to_surface(server: &beichen_state::ServerState, level: LevelId, target: Vec3) -> Option<BlockPos> {
    let world = &server.level(level).world;
    let view = BlockView {
        world,
        game_time: 0,
        rng: mc_ai::SimpleRng::new(0),
    };
    let cell_above = |loc: Vec3| {
        BlockPos::new(loc.x.floor() as i32, loc.y.floor() as i32, loc.z.floor() as i32)
            .above_by(1)
    };
    let down = Vec3::new(target.x, target.y - 10.0, target.z);
    if let Some(hit) = clip_blocks(target, down, &view, ShapeMode::Collider, FluidMode::None) {
        return Some(cell_above(hit.location));
    }
    let up = Vec3::new(target.x, target.y + 10.0, target.z);
    clip_blocks(target, up, &view, ShapeMode::Collider, FluidMode::None).map(|hit| cell_above(hit.location))
}

/// `BlockState.isAir` for the jump's `isAir()` / `FluidTags.WATER` checks.
fn is_air(state: mc_data::block::BlockState) -> bool {
    state.is_air()
}

/// `EntityType.isBlockDangerous` for the breeze (`EntityType`) with
/// `NodeEvaluator.isBurningBlock` (`NodeEvaluator`). The lit-campfire
/// arm is covered by the `campfire` names with `lit=true`.
fn is_block_dangerous(state: mc_data::block::BlockState) -> bool {
    let name = state.block().name();
    let lit = state.property("lit") == Some("true");
    matches!(
        name,
        "minecraft:fire"
            | "minecraft:soul_fire"
            | "minecraft:lava"
            | "minecraft:magma_block"
            | "minecraft:lava_cauldron"
            | "minecraft:wither_rose"
            | "minecraft:sweet_berry_bush"
            | "minecraft:cactus"
            | "minecraft:powder_snow"
    ) || (lit && matches!(name, "minecraft:campfire" | "minecraft:soul_campfire"))
}

/// `LongJump.canJumpFromCurrentPosition` (`LongJump`).
fn can_jump_from_current_position(server: &beichen_state::ServerState, level: LevelId, feet: Vec3) -> bool {
    let cur = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    if block_at(server, level, cur).block().name() == "minecraft:honey_block" {
        return false;
    }
    for i in 1..=4 {
        let p = cur.above_by(i);
        let state = block_at(server, level, p);
        if !is_air(state) && !state.physics().has_fluid {
            return false;
        }
    }
    true
}

/// `LongJump.canRun` (`LongJump`), with the `checkExtraStartConditions`
/// result stored in `j.target` (`setMemory(BREEZE_JUMP_TARGET)`).
fn can_run_long_jump(
    server: &mut beichen_state::ServerState,
    eid: i32,
    j: &mut BreezeJump,
    level: LevelId,
    feet: Vec3,
    on_ground: bool,
    in_water: bool,
    target: Target,
    follow_range: f64,
) -> bool {
    if !on_ground && !in_water {
        return false;
    }
    if in_water {
        return false;
    }
    if j.target.is_some() {
        return true;
    }
    // `outOfAggroRange` (`LongJump`) is covered by `attack_target`.
    // `tooCloseForJump` (`LongJump`): `distanceTo - 4 <= 0`.
    if dist(target.pos, feet) - 4.0 <= 0.0 {
        return false;
    }
    if !can_jump_from_current_position(server, level, feet) {
        return false;
    }
    let aim = {
        let Some(rng) = server.entity_random(eid) else { return false };
        random_point_behind_target(target, rng)
    };
    let Some(target_pos) = snap_to_surface(server, level, aim) else { return false };
    if is_block_dangerous(block_at(server, level, target_pos.above_by(-1))) {
        return false;
    }
    let center = Vec3::new(target_pos.x as f64 + 0.5, target_pos.y as f64 + 0.5, target_pos.z as f64 + 0.5);
    let up4 = target_pos.above_by(4);
    let up4_center = Vec3::new(up4.x as f64 + 0.5, up4.y as f64 + 0.5, up4.z as f64 + 0.5);
    if !has_line_of_sight(server, level, feet, center, follow_range)
        && !has_line_of_sight(server, level, feet, up4_center, follow_range)
    {
        return false;
    }
    j.target = Some(target_pos);
    true
}

/// `LongJump.start` (`LongJump`): the inhaling memory, the
/// `INHALING` pose and the charge sound.
fn start_long_jump(server: &mut beichen_state::ServerState, eid: i32, j: &mut BreezeJump, feet: Vec3) {
    if j.inhaling == 0 {
        j.inhaling = INHALING_DURATION_TICKS;
    }
    set_breeze_pose(server, eid, j, BreezePose::Inhaling);
    broadcast_sound(server, server.entity_level(eid), "minecraft:entity.breeze.charge", feet, SoundSource::Hostile, 1.0, 1.0);
}

/// `LongJump.calculateOptimalJumpVector` (`LongJump`): shuffle the
/// five angles on the mob's random, take the first solvable launch vector
/// (no trajectory collision check, `false` in `calculateJumpVectorForAngle`),
/// then add the jump-boost lift when the effect is active.
fn optimal_jump_vector(server: &mut beichen_state::ServerState, eid: i32, body: &mc_ai::PathMob, follow_range: f64, target: Vec3) -> Option<Vec3> {
    let mut angles = ALLOWED_ANGLES;
    {
        let rng = server.entity_random(eid)?;
        // `Util.shuffledCopy` → `Collections.shuffle` (Fisher-Yates from the end).
        for i in (2..=angles.len()).rev() {
            let k = rng.next_int(i as i32) as usize;
            angles.swap(i - 1, k);
        }
    }
    let max_velocity = (MAX_JUMP_VELOCITY_MULTIPLIER * follow_range as f32) as f64;
    let level = server.entity_level(eid);
    for angle in angles {
        let found = {
            let world = &server.level(level).world;
            let view = BlockView {
                world,
                game_time: 0,
                rng: mc_ai::SimpleRng::new(0),
            };
            crate::mobs::long_jump::jump_vector(&view, body.pos, (body.bb_width, body.bb_height), target, max_velocity, angle, false)
        };
        if let Some(v) = found {
            let boost = goat::jump_boost_power(server, eid);
            if boost > 0.0 {
                let len = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
                let lift = if len > 0.0 { v.y / len * boost } else { 0.0 };
                return Some(Vec3::new(v.x, v.y + lift, v.z));
            }
            return Some(v);
        }
    }
    None
}

/// `LongJump.tick` (`LongJump`).
#[allow(clippy::too_many_arguments)]
fn tick_long_jump(
    server: &mut beichen_state::ServerState,
    eid: i32,
    j: &mut BreezeJump,
    body: &mc_ai::PathMob,
    feet: Vec3,
    on_ground: bool,
    in_water: bool,
    follow_range: f64,
) {
    if !in_water {
        j.leaving_water = false;
    }
    if j.pose == BreezePose::Inhaling && j.inhaling == 0 {
        let velocity = j.target.and_then(|t| {
            let center = Vec3::new(t.x as f64 + 0.5, t.y as f64, t.z as f64 + 0.5);
            optimal_jump_vector(server, eid, body, follow_range, center)
        });
        let Some(v) = velocity else {
            // `setPose(STANDING); return` (`LongJump`): the target is erased by the `stop` that follows
            // (`canStillUse` false), so the breeze does not re-inhale on the same stale target.
            stop_long_jump(server, eid, j);
            return;
        };
        if in_water {
            j.leaving_water = true;
        }
        broadcast_sound(server, server.entity_level(eid), "minecraft:entity.breeze.jump", feet, SoundSource::Hostile, 1.0, 1.0);
        set_breeze_pose(server, eid, j, BreezePose::LongJumping);
        if let Some(e) = server.entity_of_mut(eid) {
            e.y_rot = body.y_body_rot;
            e.vel = v;
        }
    } else if j.pose == BreezePose::LongJumping && (on_ground || (in_water && !j.leaving_water)) {
        broadcast_sound(server, server.entity_level(eid), "minecraft:entity.breeze.land", feet, SoundSource::Hostile, 1.0, 1.0);
        set_breeze_pose(server, eid, j, BreezePose::Standing);
        let was_hurt = body.last_hurt_by_mob.is_some();
        j.cooldown = if was_hurt { JUMP_COOLDOWN_WHEN_HURT_TICKS } else { JUMP_COOLDOWN_TICKS };
        j.shoot = SHOOT_MEMORY_AFTER_JUMP_TICKS;
        // The behaviour stops once it cannot continue (`canStillUse` is false: pose STANDING, cooldown set), and
        // `stop` erases `BREEZE_JUMP_TARGET` (`LongJump`). Doing it here keeps the landed target from
        // being re-used by the next `canRun`.
        stop_long_jump(server, eid, j);
    }
}

/// `LongJump.stop` (`LongJump`).
fn stop_long_jump(server: &mut beichen_state::ServerState, eid: i32, j: &mut BreezeJump) {
    if matches!(j.pose, BreezePose::LongJumping | BreezePose::Inhaling) {
        set_breeze_pose(server, eid, j, BreezePose::Standing);
    }
    j.target = None;
    j.inhaling = 0;
    j.leaving_water = false;
}

/// `Slide.checkExtraStartConditions` + memory gates (`Slide`).
fn can_start_slide(j: &BreezeJump, on_ground: bool, in_water: bool, navigation_done: bool) -> bool {
    on_ground && !in_water && j.pose == BreezePose::Standing && navigation_done && j.cooldown == 0 && j.shoot == 0
}

/// `Slide.start` (`Slide`): the `SLIDING` pose and a walk target `0.6`
/// speed to the behind-the-target or middle-circle point (the inner-ring arm
/// is not ported).
fn start_slide(
    server: &mut beichen_state::ServerState,
    eid: i32,
    j: &mut BreezeJump,
    body: &mc_ai::PathMob,
    feet: Vec3,
    target: Target,
) {
    let point = {
        let Some(rng) = server.entity_random(eid) else { return };
        if rng.next_boolean() {
            random_point_behind_target(target, rng)
        } else {
            random_point_in_middle_circle(feet, target.pos, rng)
        }
    };
    let cell = BlockPos::new(point.x.floor() as i32, point.y.floor() as i32, point.z.floor() as i32);
    let goal = Vec3::new(cell.x as f64 + 0.5, cell.y as f64, cell.z as f64 + 0.5);
    set_breeze_pose(server, eid, j, BreezePose::Sliding);
    goat::walk_to(server, eid, body, goal, SPEED_WHEN_SLIDING);
}

/// Writes `pose` and mirrors it to the synched pose (`Breeze.setPose`). A
/// landing or jump stop that returns the machine to `Standing` keeps the
/// shoot window's `Pose.SHOOTING` while the shoot cycle is still charging or
/// recovering (`Shoot`).
fn set_breeze_pose(server: &mut beichen_state::ServerState, eid: i32, j: &mut BreezeJump, pose: BreezePose) {
    j.pose = pose;
    let shooting = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(mob))
            if matches!(mob.variant, MobVariant::Breeze { charge_ticks, .. } if charge_ticks > 0)
    );
    let id = match pose {
        BreezePose::Standing if shooting => beichen_player::pose::SHOOTING,
        BreezePose::Standing => beichen_player::pose::STANDING,
        BreezePose::Inhaling => beichen_player::pose::INHALING,
        BreezePose::LongJumping => beichen_player::pose::LONG_JUMPING,
        BreezePose::Sliding => beichen_player::pose::SLIDING,
    };
    set_pose(server, eid, id);
}

/// One breeze brain tick for the jump machine (`BreezeAi` FIGHT activity, after
/// `Shoot`): memory expiries, then `tickOrStop` for the running jump, then the
/// `tryStart` pass for `LongJump` and `Slide`.
pub fn tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((mut j, level, feet, on_ground, in_water, body, follow_range)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Breeze { jump, .. } = mob.variant else { return };
        let body = goat::live_body(e, mob);
        Some((jump, e.level, e.feet_pos(), e.on_ground, mob.ai.state.in_water, body, mob.living.attributes.value_now("follow_range")))
    }) else {
        return;
    };
    let navigation_done = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.ai.navigation.is_done()),
            _ => None,
        })
        .unwrap_or(true);

    // `Brain.tick` expiries (`Brain`, before the behaviours).
    j.cooldown = (j.cooldown - 1).max(0);
    j.inhaling = (j.inhaling - 1).max(0);
    j.shoot = (j.shoot - 1).max(0);

    let target = attack_target(server, eid);
    if j.pose == BreezePose::Sliding {
        // `Slide` holds `Pose.SLIDING` while the walk is in progress
        // (`Slide.canStillUse`: pose SLIDING && navigation not done) and
        // returns to standing (or the shoot window's SHOOTING, via
        // `set_breeze_pose`) when the path completes or the target is lost.
        if navigation_done || target.is_none() {
            if target.is_none() {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        mob.ai.navigation.stop();
                    }
                }
            }
            set_breeze_pose(server, eid, &mut j, BreezePose::Standing);
        }
    } else {
        match target {
            // FIGHT needs ATTACK_TARGET present and WALK_TARGET absent.
            Some(target) if navigation_done => {
                if j.pose != BreezePose::Standing {
                    // `Behavior.tickOrStop`: `LongJump.canStillUse` = pose != STANDING
                    // and no JUMP_COOLDOWN.
                    if j.cooldown > 0 {
                        stop_long_jump(server, eid, &mut j);
                    } else {
                        tick_long_jump(server, eid, &mut j, &body, feet, on_ground, in_water, follow_range);
                    }
                } else {
                    // `tryStart` in priority order: LongJump (2), then Slide (4).
                    // `LongJump`'s entry memories: `BREEZE_JUMP_COOLDOWN` and `BREEZE_SHOOT` must be absent (`LongJump`,
                    // the constructor's `Map.of`). The stale-target shortcut in `can_run_long_jump` runs only after this gate.
                    if j.cooldown == 0 && j.shoot == 0 && can_run_long_jump(server, eid, &mut j, level, feet, on_ground, in_water, target, follow_range) {
                        start_long_jump(server, eid, &mut j, feet);
                    } else if can_start_slide(&j, on_ground, in_water, navigation_done) {
                        start_slide(server, eid, &mut j, &body, feet, target);
                    }
                }
            }
            // The activity moved to IDLE (or no target): running jump behaviours stop.
            _ => {
                if j.pose != BreezePose::Standing {
                    stop_long_jump(server, eid, &mut j);
                }
            }
        }
    }

    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Breeze { jump, .. } = &mut mob.variant {
                *jump = j;
            }
        }
    }
}
