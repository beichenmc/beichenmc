//! Entities moved by moving pistons: the host half of `PistonMovingBlockEntity`
//! (26.3) — `moveCollidedEntities`, `moveStuckEntities`,
//! `moveEntityByPiston` and `Entity.move(MoverType.PISTON)` (`Entity-…`).
//! The geometry and the per-tick limiter are pure and live in
//! `beichen_world::piston_push`; this module gathers the entities and moves them.
//!
//! Not ported here: `Entity.applyEffectsFromBlocks`, the fall-damage bookkeeping of
//! `Entity.move` (`checkFallDamage`), `removeLatestMovementRecording`, entity-vs-entity
//! colliders (`getEntityCollisions`), passengers (vehicles carry their riders), and the
//! `ServerPlayer` movement packets (the client simulates its own piston push and
//! reports the result).

use beichen_player::entity::store::{EntData, NonPlayerEntity, PistonNoClip};
use beichen_world::LevelAccess as _;
use beichen_world::blocks::dir;
use beichen_world::piston_moving::MovingPiston;
use beichen_world::piston_push::{collided_delta, fix_within_base, related_boxes, search_area, sticky_area};
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::{collide, EntityCtx, Kinematics};


/// `PushReaction.IGNORE_ENTITY` entity kinds (`getPistonPushReaction` overrides:
/// `Interaction`, `OminousItemSpawner`, `Display`,
/// `Marker`, `AreaEffectCloud`; `ArmorStand` for markers).
const IGNORE_ENTITY: [&str; 6] = [
    "minecraft:interaction",
    "minecraft:ominous_item_spawner",
    "minecraft:text_display",
    "minecraft:item_display",
    "minecraft:block_display",
    "minecraft:marker",
];

/// What a piston can move: a server player or a store entity, by eid.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Player(i32),
    Entity(i32),
}

/// `PistonMovingBlockEntity.tick` push phase for the piston at `pos`:
/// `m` is its state before the tick, `new_progress` the value it is moving to.
pub fn push(level: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, m: &MovingPiston, new_progress: f32) {
    let delta_progress = (new_progress - m.progress) as f64;
    let movement = m.movement_direction();
    let bounce = m.moved.block().name() == "minecraft:slime_block";

    // `moveCollidedEntities`: the related shape decides the search slab.
    let shape = m.collision_related_state().collision_shape();
    if !shape.is_empty() {
        if let Some(area) = search_area(pos, m, shape, delta_progress) {
            for target in candidates(level, &area) {
                // : IGNORE_ENTITY is skipped before anything else.
                if ignores_pistons(level, target) {
                    continue;
                }
                // : slime bounce sets the axis velocity to the push step.
                if bounce {
                    set_bounce_velocity(level, target, movement);
                }
                let Some(aabb) = box_of(level, target) else { continue };
                let Some(d) = collided_delta(pos, m, shape, &aabb, delta_progress) else { continue };
                move_by_piston(level, target, movement, d, movement);
                // : a retracting source base pushes overlapped entities out.
                if !m.extending && m.source {
                    if let Some(box_now) = box_of(level, target) {
                        if let Some(back) = fix_within_base(pos, &box_now, movement, delta_progress) {
                            move_by_piston(level, target, movement, back, dir::opposite(movement));
                        }
                    }
                }
            }
        }
    }

    // `moveStuckEntities`: honey drags the entities standing on or beside it.
    if let Some(area) = sticky_area(pos, m) {
        let stuck: Vec<Target> = candidates(level, &area)
            .into_iter()
            .filter(|&t| sticky_matches(level, t, pos, m, &area))
            .collect();
        for target in stuck {
            move_by_piston(level, target, movement, delta_progress, movement);
        }
    }

    // Piston deltas of entities gone stale are dropped (`Entity.limitPistonMovement` resets per tick).
    let now = level.world_ticks().game_time();
    level.level_mut().world.piston_deltas.retain(|_, d| d.game_time == now);
}

/// `matchesStickyCritera`: PUSH_PULL, on the ground, and either supported by
/// the piston cell or horizontally inside the sticky slab.
fn sticky_matches(level: &crate::level_ctx::LevelCtx<'_>, target: Target, pos: BlockPos, m: &MovingPiston, area: &Aabb) -> bool {
    let (on_ground, feet, box_) = match target {
        Target::Player(eid) => {
            let Some(p) = level.players().get(&eid) else { return false };
            (p.on_ground, p.pos, player_box(p.pos))
        }
        Target::Entity(eid) => {
            let Some(e) = level.level().entities.get(eid) else { return false };
            (e.on_ground, e.pos, store_box(e))
        }
    };
    if !on_ground {
        return false;
    }
    let inside = feet.x >= area.min_x && feet.x <= area.max_x && feet.z >= area.min_z && feet.z <= area.max_z;
    inside || supported_by(pos, m, &box_)
}

/// `Entity.isSupportedBy(pos)` (`Entity`), approximated: the moving block at
/// `pos` is the supporter when its top sits in the entity's bottom slab (`checkSupportingBlock`'s
/// `testArea`, `Entity:~770`) and their columns overlap. Vanilla records the supporter on
/// each collide; this recomputes it from the live boxes.
fn supported_by(pos: BlockPos, m: &MovingPiston, box_: &Aabb) -> bool {
    related_boxes(pos, m).iter().any(|b| {
        let overlap = b.min_x < box_.max_x && b.max_x > box_.min_x && b.min_z < box_.max_z && b.max_z > box_.min_z;
        overlap && b.max_y >= box_.min_y - 1.0E-6 && b.max_y <= box_.min_y
    })
}

/// `Entity.move(MoverType.PISTON, …)` through `moveEntityByPiston`: NOCLIP is
/// `piston_dir`, the step is `move_dir * delta`.
fn move_by_piston(level: &mut crate::level_ctx::LevelCtx<'_>, target: Target, piston_dir: u8, delta: f64, move_dir: u8) {
    let (sx, sy, sz) = dir::step(move_dir);
    let vec = Vec3::new(delta * sx as f64, delta * sy as f64, delta * sz as f64);
    let now = level.world_ticks().game_time();
    match target {
        Target::Player(eid) => {
            let Some(p) = level.players().get(&eid) else { return };
            let spectator = p.gamemode == beichen_player::GAMEMODE_SPECTATOR;
            let feet = p.pos;
            let aabb = player_box(feet);
            let (on_ground, descending) = (p.on_ground, p.input_shift);
            let step = advance(level, eid, spectator, now, vec, aabb, on_ground, piston_dir, 0.6, descending);
            if let Some((limited, step, _)) = step {
                // `recordMovement` for a PISTON move (Entity), as for mobs below.
                let movement_len = step.x * step.x + step.y * step.y + step.z * step.z;
                let delta_len = limited.x * limited.x + limited.y * limited.y + limited.z * limited.z;
                if movement_len > 1.0E-7 || delta_len - movement_len < 1.0E-7 {
                    let (_, _, tracker, _) = level.piston_ctx_parts();
                    if let Some(tr) = tracker.tracked.get_mut(&eid) {
                        tr.record_movement(step);
                    }
                }
            }
            if let (Some((_, step, on_ground)), Some(p)) = (step, level.players_mut().get_mut(&eid)) {
                p.pos = vadd(feet, step);
                p.on_ground = on_ground;
                p.fall_distance = fall_after_move(p.fall_distance, step.y, on_ground);
            }
        }
        Target::Entity(eid) => {
            let (is_hanging, aabb, max_up, on_ground) = {
                let Some(e) = level.level().entities.get(eid) else { return };
                let hanging = matches!(e.data, EntData::ItemFrame { .. } | EntData::Painting { .. } | EntData::LeashKnot { .. });
                (hanging, store_box(e), if e.kind.is_mob() { 0.6 } else { 0.0 }, e.on_ground)
            };
            // `BlockAttachedEntity.move` (`BlockAttachedEntity`): a hanging entity
            // does not slide; any non-zero move kills it. The break is queued for the piston
            // phase's end (`gameplay::hanging::move_breaks`).
            if is_hanging {
                let (lvl, _, _, effects) = level.piston_ctx_parts();
                effects.push_pending_hanging_move(lvl.id, eid);
                return;
            }
            let step = advance(level, eid, false, now, vec, aabb, on_ground, piston_dir, max_up, false);
            if let Some((limited, step, _)) = step {
                // `Entity.move`'s `recordMovement(moverType, movement)` (Entity): the
                // resolved movement of a `PISTON` move, when non-trivial (Entity), feeds the
                // stepped tracker of a living entity (`SteppedInterpolationTracker.applyPredictedMovement`).
                let movement_len = step.x * step.x + step.y * step.y + step.z * step.z;
                let delta_len = limited.x * limited.x + limited.y * limited.y + limited.z * limited.z;
                if movement_len > 1.0E-7 || delta_len - movement_len < 1.0E-7 {
                    let (_, _, tracker, _) = level.piston_ctx_parts();
                    if let Some(tr) = tracker.tracked.get_mut(&eid) {
                        tr.record_movement(step);
                    }
                }
            }
            if let (Some((_, step, on_ground)), Some(e)) = (step, level.level_mut().entities.get_mut(eid)) {
                e.pos = vadd(e.pos, step);
                e.on_ground = on_ground;
                e.fall_distance = fall_after_move(e.fall_distance, step.y, on_ground);
            }
        }
    }
}

/// The body of `Entity.move(PISTON, vec)`: a `noPhysics` entity moves raw (`Entity`);
/// otherwise the per-tick limiter and `collide` with NOCLIP. Returns the displacement
/// actually made and the on-ground flag the move sets (`setOnGroundWithMovement`).
#[allow(clippy::too_many_arguments)]
fn advance(
    level: &mut crate::level_ctx::LevelCtx<'_>,
    eid: i32,
    no_physics: bool,
    now: i64,
    vec: Vec3,
    aabb: Aabb,
    on_ground: bool,
    piston_dir: u8,
    max_up_step: f32,
    descending: bool,
) -> Option<(Vec3, Vec3, bool)> {
    if no_physics {
        return Some((vec, vec, on_ground));
    }
    let limited = level.level_mut().world.piston_deltas.entry(eid).or_default().limit(now, vec);
    if limited == Vec3::ZERO {
        return None;
    }
    let getter = PistonNoClip { world: &level.level().world, direction: piston_dir };
    let ctx = EntityCtx::moving(aabb.min_y, descending);
    let (step, flags) = collide(aabb, limited, max_up_step, on_ground, &getter, &[], Some(ctx));
    Some((limited, step, flags.on_ground))
}

/// Entities whose box meets `area` (`level.getEntities(null, area)`): players and store
/// entities, passengers excluded (their rider moves with the vehicle).
fn candidates(level: &crate::level_ctx::LevelCtx<'_>, area: &Aabb) -> Vec<Target> {
    let mut out = Vec::new();
    for e in level.level().entities.iter() {
        if e.removed || e.vehicle.is_some() {
            continue;
        }
        if store_box(e).intersects(area) {
            out.push(Target::Entity(e.eid));
        }
    }
    let level_id = level.level().id;
    for p in level.players().values() {
        if p.level != level_id {
            continue;
        }
        if player_box(p.pos).intersects(area) {
            out.push(Target::Player(p.eid));
        }
    }
    out
}

fn ignores_pistons(level: &crate::level_ctx::LevelCtx<'_>, target: Target) -> bool {
    match target {
        Target::Player(_) => false,
        Target::Entity(eid) => {
            let Some(e) = level.level().entities.get(eid) else { return true };
            if let EntData::ArmorStand { marker: true, .. } = e.data {
                return true;
            }
            IGNORE_ENTITY.contains(&e.kind.type_name())
        }
    }
}

fn set_bounce_velocity(level: &mut crate::level_ctx::LevelCtx<'_>, target: Target, movement: u8) {
    let (sx, sy, sz) = dir::step(movement);
    let apply = |v: &mut Vec3| {
        if sx != 0 {
            v.x = sx as f64;
        }
        if sy != 0 {
            v.y = sy as f64;
        }
        if sz != 0 {
            v.z = sz as f64;
        }
    };
    match target {
        Target::Player(eid) => {
            if let Some(p) = level.players_mut().get_mut(&eid) {
                apply(&mut p.delta);
            }
        }
        Target::Entity(eid) => {
            if let Some(e) = level.level_mut().entities.get_mut(eid) {
                apply(&mut e.vel);
            }
        }
    }
}

/// `Entity.checkFallDamage` (`Entity`) as a piston move runs it (`Entity.move`,
/// `Entity`): a downward move banks `-ya` into the fall distance, and a grounded
/// entity resets it. The landing damage (`fallOn`, `causeFallDamage`) is not applied here.
fn fall_after_move(fall_distance: f64, ya: f64, on_ground: bool) -> f64 {
    let fall = if ya < 0.0 { fall_distance - (ya as f32) as f64 } else { fall_distance };
    if on_ground { 0.0 } else { fall }
}

/// Component-wise sum (`Vec3.add`).
fn vadd(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

/// Current bounding box of a target (`Entity.getBoundingBox`).
fn box_of(level: &crate::level_ctx::LevelCtx<'_>, target: Target) -> Option<Aabb> {
    match target {
        Target::Player(eid) => level.players().get(&eid).map(|p| player_box(p.pos)),
        Target::Entity(eid) => level.level().entities.get(eid).map(store_box),
    }
}

/// `Player` hitbox (`EntityDimensions.PLAYER`, 0.6 × 1.8) from the feet.
pub fn player_box(feet: Vec3) -> Aabb {
    Aabb::new(feet.x - 0.3, feet.y, feet.z - 0.3, feet.x + 0.3, feet.y + 1.8, feet.z + 0.3)
}

/// Half-extents of a store entity about its physics centre (`Kinematics::aabb`).
fn store_half(e: &NonPlayerEntity) -> Vec3 {
    match &e.data {
        EntData::Mob(m) => {
            let (w, h) = m.dims();
            Vec3::new(f64::from(w) / 2.0, f64::from(h) / 2.0, f64::from(w) / 2.0)
        }
        _ => Kinematics::default_half_extents(e.kind.type_name()),
    }
}

pub fn store_box(e: &NonPlayerEntity) -> Aabb {
    let h = store_half(e);
    Aabb::new(e.pos.x - h.x, e.pos.y - h.y, e.pos.z - h.z, e.pos.x + h.x, e.pos.y + h.y, e.pos.z + h.z)
}
