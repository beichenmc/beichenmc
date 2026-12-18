//! Shulker + shulker bullet — `Shulker`,
//! `ShulkerBullet`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//! `register_goals` ports `Shulker.registerGoals`; `travel_shulker` pins the
//! body to the block grid (a shulker has zero delta movement and a no-op
//! `setDeltaMovement`); `post_tick` is `Shulker.tick`'s attachment/peek
//! machine; `tick_bullet` is `ShulkerBullet.tick`'s homing flight.
//!
//! Documented omissions:
//! - `Shulker.ShulkerLookControl`/`ShulkerBodyRotationControl` (client render
//!   + rotation clamps) and the teleport interpolation fields.
//! - `Shulker.ShulkerDefenseAttackGoal` is team-gated (`Shulker`)
//!   and teams are not modelled.
//! - `Shulker.makeBoundingBox`'s peek progress box: the port keeps the
//!   entity's static 1x1 box and the peek amount for the lid metadata.

use mc_ai::goals::{
    HurtByTargetGoal, LookAtPlayerGoal, NearestAttackableTargetGoal, RandomLookAroundGoal,
    ShulkerAttackGoal, ShulkerPeekGoal, TargetKind,
};
use mc_ai::AiAction;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_rules::attributes as attr;
use mc_rules::attributes::AttributeModifier;
use mc_rules::effects::MobEffectInstance;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::entities::{self, broadcast_sound};
use beichen_world::LevelAccess as _;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `Shulker.registerGoals` (`Shulker`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(1, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(4, Box::new(ShulkerAttackGoal::new()));
    goals.add_goal(7, Box::new(ShulkerPeekGoal::new()));
    goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
    // `HurtByTargetGoal(this, this.getClass()).setAlertOthers()`.
    targets.add_goal(
        1,
        Box::new(
            HurtByTargetGoal::new(vec![type_id("minecraft:shulker")]).set_alert_others(None),
        ),
    );
    // `ShulkerNearestAttackGoal` (`Shulker`): players, only above
    // peaceful (the peaceful gate lives in the goal's `canUse`; the port's
    // `NearestAttackableTargetGoal` has no difficulty hook — documented).
    targets.add_goal(2, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
}

/// `Shulker.setAttachFace` — `DATA_ATTACH_FACE_ID` (metadata 16,
/// `Shulker`).
pub fn set_attach_face(server: &mut beichen_state::ServerState, eid: i32, face: u8) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Shulker { attach_face, .. } = &mut mob.variant else { return };
    if *attach_face == face {
        return;
    }
    *attach_face = face;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        16,
        mc_protocol::metadata::EntityDataValue::Direction(mc_protocol::Direction(face)),
    ));
    e.meta_rev += 1;
}

/// `Shulker.setRawPeekAmount` (`Shulker`) — `DATA_PEEK_ID`
/// (metadata 17) plus the closed-state armor modifier (`COVERED_ARMOR_MODIFIER`,
/// `Shulker`).
pub fn set_raw_peek_amount(server: &mut beichen_state::ServerState, eid: i32, amount: u8) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Shulker { peek, .. } = &mut mob.variant else { return };
    if *peek == amount {
        return;
    }
    *peek = amount;
    let level = e.level;
    let pos = e.pos;
    let armor = mob.living.attributes.ensure(&attr::ARMOR);
    if amount == 0 {
        // `addPermanentModifier(COVERED_ARMOR_MODIFIER)` — +20 armor while
        // closed.
        armor.add_permanent_modifier(AttributeModifier {
            id: "covered".to_string(),
            amount: 20.0,
            operation: attr::ModifierOp::AddValue,
        });
    } else {
        armor.remove_modifier("covered");
    }
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        17,
        mc_protocol::metadata::EntityDataValue::Byte(amount as i8),
    ));
    e.meta_rev += 1;
    // `Shulker` — `CONTAINER_CLOSE` when the shell closes
    // (amount 0) and `CONTAINER_OPEN` otherwise, after the close/open sound.
    // `this.gameEvent(event)` (`Entity`): the shulker is the
    // source and the event posts at its own position.
    let event = if amount == 0 {
        beichen_world::game_event::GameEvent::CONTAINER_CLOSE
    } else {
        beichen_world::game_event::GameEvent::CONTAINER_OPEN
    };
    server.level_ctx(level).game_event(
        event,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
}

/// `Shulker.setVariant` — `DATA_COLOR_ID` (metadata 18); `16` = no dye.
pub fn set_color(server: &mut beichen_state::ServerState, eid: i32, color: u8) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Shulker { color: current, .. } = &mut mob.variant else { return };
    if *current == color {
        return;
    }
    *current = color;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        18,
        mc_protocol::metadata::EntityDataValue::Byte(color as i8),
    ));
    e.meta_rev += 1;
}

/// `Shulker.move`/`setDeltaMovement` (`Shulker`): the body has
/// zero delta movement and `setPos` snaps it to the block grid
/// (`floor(x) + 0.5`, `floor(y + 0.5)`, `floor(z) + 0.5` on the *feet*).
pub fn travel_shulker(server: &mut beichen_state::ServerState, eid: i32) {
    let (face, h) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let (_, h) = mob.dims();
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
        let snapped = Vec3::new(
            feet.x.floor() + 0.5,
            (feet.y + 0.5).floor(),
            feet.z.floor() + 0.5,
        );
        e.pos = Vec3::new(snapped.x, snapped.y + h as f64 / 2.0, snapped.z);
        e.vel = Vec3::ZERO;
        mob.ai.state.pos = snapped;
        mob.ai.state.delta_movement = Vec3::ZERO;
        let face = match mob.variant {
            MobVariant::Shulker { attach_face, .. } => attach_face,
            _ => 0,
        };
        (face, h)
    };
    let _ = (face, h);
}

/// `Shulker.tick`'s server half (`Shulker`): re-attach or
/// teleport when the current attachment is invalid, then advance the peek
/// interpolation.
pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, pos, face, peek, peek_amount, is_passenger) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Shulker { attach_face, peek, peek_amount, .. } = mob.variant else {
            return;
        };
        (e.level, e.pos, attach_face, peek, peek_amount, e.vehicle.is_some())
    };
    let block_pos = BlockPos::new(
        (pos.x - 0.5).floor() as i32,
        (pos.y - 0.5 + 0.5).floor() as i32,
        (pos.z - 0.5).floor() as i32,
    );
    if !is_passenger && !can_stay_at(server, level, block_pos, face) {
        // `findNewAttachment` (`Shulker`).
        match find_attachable_surface(server, level, block_pos) {
            Some(new_face) => set_attach_face(server, eid, new_face),
            None => {
                teleport_somewhere(server, eid);
            }
        }
    }
    // `updatePeekAmount` (`Shulker`) + `onPeekAmountChange`
    // : step the interpolated amount 0.05 towards `peek * 0.01`
    // and push entities out of the opening lid.
    let target = peek as f32 * 0.01;
    if (peek_amount - target).abs() > f32::EPSILON {
        let next = if peek_amount > target {
            (peek_amount - 0.05).max(target)
        } else {
            (peek_amount + 0.05).min(target)
        };
        let physical = |a: f32| 0.5 - mc_rules::mth::sin(f64::from((0.5 + a) * std::f32::consts::PI)) * 0.5;
        let push = (physical(next) - physical(peek_amount)) * 1.0;
        if push > 0.0 {
            push_entities(server, level, pos, face, push);
        }
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Shulker { peek_amount, .. } = &mut mob.variant {
                    *peek_amount = next;
                }
            }
        }
    }
}

/// `Shulker.getProgressDeltaAabb` (`Shulker`) + the
/// `onPeekAmountChange` push loop: entities in the opening box
/// are shoved along the attach direction.
fn push_entities(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: Vec3,
    face: u8,
    push: f32,
) {
    // `direction = getAttachFace().getOpposite()`.
    let dir = opposite(face);
    let (dx, dy, dz) = step(dir);
    let _ = (dx, dy, dz);
    let mut ids: Vec<i32> = Vec::new();
    for other in server.level(level).entities.iter() {
        if other.removed {
            continue;
        }
        if matches!(&other.data, EntData::Mob(m) if matches!(m.type_name(), "minecraft:shulker")) {
            continue;
        }
        let p = other.feet_pos();
        let dxp = p.x - pos.x;
        let dzp = p.z - pos.z;
        let dyp = p.y - pos.y;
        if dxp.abs() <= 1.0 && dzp.abs() <= 1.0 && dyp.abs() <= 1.0 {
            ids.push(other.eid);
        }
    }
    for id in ids {
        if let Some(e) = server.entity_of_mut(id) {
            e.pos = Vec3::new(
                e.pos.x + push as f64 * dx as f64,
                e.pos.y + push as f64 * dy as f64,
                e.pos.z + push as f64 * dz as f64,
            );
        }
    }
}

/// `Direction.getOpposite()`.
fn opposite(d: u8) -> u8 {
    match d {
        0 => 1,
        1 => 0,
        2 => 3,
        3 => 2,
        4 => 5,
        _ => 4,
    }
}

/// `Direction` step vectors (0 DOWN, 1 UP, 2 NORTH, 3 SOUTH, 4 WEST, 5 EAST).
fn step(d: u8) -> (i32, i32, i32) {
    match d {
        0 => (0, -1, 0),
        1 => (0, 1, 0),
        2 => (0, 0, -1),
        3 => (0, 0, 1),
        4 => (-1, 0, 0),
        _ => (1, 0, 0),
    }
}

/// `Direction.Axis` — 0 = X, 1 = Y, 2 = Z.
fn axis(d: u8) -> u8 {
    match d {
        0 | 1 => 1,
        2 | 3 => 2,
        _ => 0,
    }
}

/// `Shulker.isPositionBlocked` (`Shulker`): the target cell must
/// be air (a moving piston in our own cell is the exception, not modelled).
fn is_position_blocked(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    !server.level(level).world.block_state(pos).is_air()
}

/// `Shulker.canStayAt` (`Shulker`).
fn can_stay_at(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, face: u8) -> bool {
    if is_position_blocked(server, level, pos) {
        return false;
    }
    let (dx, dy, dz) = step(face);
    let support = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let world = &server.level(level).world;
    // `loadedAndEntityCanStandOnFace(support, this, face.getOpposite())` — the
    // support block must be sturdy on that face; approximated with
    // "motion-blocking".
    if !world.block_state(support).physics().blocks_motion {
        return false;
    }
    true
}

/// `Shulker.findAttachableSurface` (`Shulker`).
fn find_attachable_surface(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
) -> Option<u8> {
    (0..6).find(|d| can_stay_at(server, level, pos, *d))
}

/// `Shulker.teleportSomewhere` (`Shulker`, 26.3): up to 5
/// attempts at a random cell within ±8 of the current cell, each gated on
/// `getY() > getMinY()`, `isEmptyBlock`, `worldBorder.isWithinBounds`,
/// `noCollision` and the attach surface's back block not being in
/// `#shulker_does_not_teleport_to`; returns whether it moved. Gated by `!isNoAi() && isAlive()`:
/// `LivingEntity.isAlive()` is `!isRemoved() && getHealth() > 0`, so a killing blow (health already 0, `die()` not
/// yet run in the port's hurt pipeline) never teleports, and so never duplicates (`hitByShulkerBullet` requires the
/// teleport to succeed, `Shulker`).
pub fn teleport_somewhere(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let (level, pos, alive, no_ai) = {
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        (e.level, e.pos, !mob.living.dead && mob.living.health > 0.0, mob.no_ai)
    };
    if no_ai || !alive {
        return false;
    }
    let current = BlockPos::new(
        (pos.x - 0.5).floor() as i32,
        (pos.y - 0.5 + 0.5).floor() as i32,
        (pos.z - 0.5).floor() as i32,
    );
    let min_y = server.level(level).world.range.min_y;
    for _ in 0..5 {
        // `Shulker.teleportSomewhere`'s attempt cells are `this.random`
        // (`Shulker`) — the shulker's own `Entity.random` stream.
        let target = match server.entity_random(eid) {
            Some(rng) => BlockPos::new(
                current.x + rng.next_int(17) - 8,
                current.y + rng.next_int(17) - 8,
                current.z + rng.next_int(17) - 8,
            ),
            None => return false,
        };
        if target.y <= min_y {
            continue;
        }
        if !server.level(level).world.block_state(target).is_air() {
            continue;
        }
        // `level.getWorldBorder().isWithinBounds(target)` (`Shulker`,
        // 26.3; absent in 26.2).
        if !server.level(level).border.is_within(target) {
            continue;
        }
        // `level.noCollision(this, new AABB(target).deflate(1.0E-6))`
        // (`Shulker`) — the shulker's own box at the candidate cell,
        // shrunk by the vanilla epsilon.
        let (w, h) = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(mob)) => mob.dims(),
            _ => continue,
        };
        let box_ = Aabb::new(
            target.x as f64 + 1.0e-6,
            target.y as f64 + 1.0e-6,
            target.z as f64 + 1.0e-6,
            target.x as f64 + w as f64 - 1.0e-6,
            target.y as f64 + h as f64 - 1.0e-6,
            target.z as f64 + w as f64 - 1.0e-6,
        );
        if !crate::spawning::no_collision(server, level, box_) {
            continue;
        }
        let Some(face) = find_attachable_surface(server, level, target) else {
            continue;
        };
        // `!this.level().getBlockState(target.relative(attachmentDirection))
        // .is(BlockTags.SHULKER_DOES_NOT_TELEPORT_TO)` (`Shulker`,
        // 26.3 — new tag, `data/minecraft/tags/block/shulker_does_not_teleport_to.json`
        // lists bedrock only). A shulker will not attach to bedrock.
        {
            let (dx, dy, dz) = step(face);
            let behind = BlockPos::new(target.x + dx, target.y + dy, target.z + dz);
            if server
                .level(level)
                .world
                .block_state(behind)
                .is_in_tag("minecraft:shulker_does_not_teleport_to")
            {
                continue;
            }
        }
        set_attach_face(server, eid, face);
        broadcast_sound(server, level, "minecraft:entity.shulker.teleport", pos, SoundSource::Hostile, 1.0, 1.0);
        let new_pos = Vec3::new(target.x as f64 + 0.5, target.y as f64 + 0.5, target.z as f64 + 0.5);
        if let Some(e) = server.entity_of_mut(eid) {
            e.pos = new_pos;
            e.vel = Vec3::ZERO;
            if let EntData::Mob(mob) = &mut e.data {
                mob.ai.state.pos = Vec3::new(new_pos.x, new_pos.y - 0.5, new_pos.z);
                mob.ai.state.delta_movement = Vec3::ZERO;
            }
        }
        // `level.gameEvent(GameEvent.TELEPORT, oldPos, ...)` plus
        // `level.levelEvent(2016, oldPos, BlockUtil.packDifferenceInPosition(
        // oldPos, this.blockPosition(), 8, 8, 8))` (`Shulker`,
        // 26.3 — the 2016 portal particles at the old cell, aimed at the new
        // one; both were missing from the 26.2 port).
        {
            let new_block = BlockPos::new(
                new_pos.x.floor() as i32,
                new_pos.y.floor() as i32,
                new_pos.z.floor() as i32,
            );
            let packed = crate::mobs::clamped_pack_difference_in_position(current, new_block, 8);
            entities::broadcast_level_event(server, level, 2016, current, packed);
        }
        set_raw_peek_amount(server, eid, 0);
        // `this.setTarget(null)` (`Shulker`).
        crate::mobs::set_mob_target(server, eid, None);
        return true;
    }
    false
}

/// `Shulker.ShulkerAttackGoal`'s shot (`Shulker`):
/// `new ShulkerBullet(level, shulker, target, attachFace.getAxis())`.
/// Test seam: spawn a bullet aimed at `player` from `SHOOT_OFFSET` away, so a
/// landed hit can be asserted without a shulker's face geometry.
pub fn shoot_bullet_at_player_for_test(server: &mut beichen_state::ServerState, player: i32) -> i32 {
    let level = server.player_level(player);
    let ppos = server.players().players.get(&player).map(|p| p.pos).unwrap_or_default();
    // Two blocks in front along -x at eye height: the homing bullet reaches
    // the player box within a couple of flight steps from any axis.
    let start = Vec3::new(ppos.x - 2.0, ppos.y + 1.0, ppos.z);
    let bullet_eid = server.alloc_eid();
    let mut bullet_rng = entities::entity_random_stream(server.rng_base(), bullet_eid);
    let (dir, flight_steps, td) = select_next_move_direction(
        server,
        level,
        start,
        0,
        player,
        &mut bullet_rng,
    );
    entities::spawn_entity_reserved(
        server,
        level,
        bullet_eid,
        EntData::ShulkerBullet {
            owner: None,
            target: Some(player),
            move_dir: dir,
            flight_steps,
            td_x: td.0,
            td_y: td.1,
            td_z: td.2,
        },
        start,
        Vec3::ZERO,
        0.0,
        0.0,
        None,
    );
    if let Some(e) = server.entity_of_mut(bullet_eid) {
        e.random = bullet_rng;
    }
    bullet_eid
}

pub fn shoot_bullet(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some((level, center, face)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Shulker { attach_face, .. } = mob.variant else { return };
        Some((e.level, e.pos, attach_face))
    }) else {
        return;
    };
    // `owner.getBoundingBox().getCenter()`.
    let spawn = center;
    // `ShulkerBullet.selectNextMoveDirection` (`ShulkerBullet`)
    // draws from the bullet's own `Entity.random`; the bullet does
    // not exist yet, so its stream is allocated with its eid and the spawned
    // bullet continues it (`spawn_entity_built`'s manual twin).
    let bullet_eid = server.alloc_eid();
    let mut bullet_rng = entities::entity_random_stream(server.rng_base(), bullet_eid);
    let (dir, flight_steps, td) = select_next_move_direction(
        server,
        level,
        spawn,
        axis(face),
        target,
        &mut bullet_rng,
    );
    entities::spawn_entity_reserved(
        server,
        level,
        bullet_eid,
        EntData::ShulkerBullet {
            owner: Some(eid),
            target: Some(target),
            move_dir: dir,
            flight_steps,
            td_x: td.0,
            td_y: td.1,
            td_z: td.2,
        },
        spawn,
        Vec3::ZERO,
        0.0,
        0.0,
        Some(eid),
    );
    if let Some(e) = server.entity_of_mut(bullet_eid) {
        e.random = bullet_rng;
    }
}

/// `ShulkerBullet.selectNextMoveDirection` (`ShulkerBullet`).
///
/// Returns `(move_dir, flight_steps, target_delta)`.
fn select_next_move_direction(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: Vec3,
    avoid_axis: u8,
    target: i32,
    rng: &mut mc_random::GameRng,
) -> (u8, i32, (f64, f64, f64)) {
    let mut y_offset = 0.5f64;
    // The target may be a player (outside the entity store) or a store mob.
    let target_snapshot = match server.entity_of(target) {
        Some(e) => {
            let h = match &e.data {
                EntData::Mob(m) => m.dims().1 as f64,
                _ => 1.0,
            };
            Some((e.pos, h))
        }
        None => server
            .players().players
            .get(&target)
            .map(|p| (p.pos, 1.8)),
    };
    let (tpos, theight) = match target_snapshot {
        Some((p, h)) => (p, h),
        None => {
            let below = BlockPos::new(
                pos.x.floor() as i32,
                pos.y.floor() as i32 - 1,
                pos.z.floor() as i32,
            );
            y_offset = 0.5;
            let p = Vec3::new(below.x as f64 + 0.5, below.y as f64 + y_offset, below.z as f64 + 0.5);
            (p, 0.0)
        }
    };
    if target_snapshot.is_some() {
        y_offset = theight * 0.5;
    }
    let target_pos = BlockPos::new(
        tpos.x.floor() as i32,
        (tpos.y + y_offset).floor() as i32,
        tpos.z.floor() as i32,
    );
    let target_center = Vec3::new(
        target_pos.x as f64 + 0.5,
        target_pos.y as f64 + y_offset,
        target_pos.z as f64 + 0.5,
    );
    let mut move_dir: Option<u8> = None;
    let mut target_x = target_center.x;
    let mut target_y = target_center.y;
    let mut target_z = target_center.z;
    let current = BlockPos::new(
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    );
    let world = &server.level(level).world;
    let empty = |p: BlockPos| world.block_state(p).is_air();
    let dist_sqr = {
        let dx = target_center.x - pos.x;
        let dy = target_center.y - pos.y;
        let dz = target_center.z - pos.z;
        dx * dx + dy * dy + dz * dz
    };
    if dist_sqr >= 4.0 {
        let mut options: Vec<u8> = Vec::new();
        if avoid_axis != 0 {
            if current.x < target_pos.x && empty(BlockPos::new(current.x + 1, current.y, current.z)) {
                options.push(5); // EAST
            } else if current.x > target_pos.x && empty(BlockPos::new(current.x - 1, current.y, current.z)) {
                options.push(4); // WEST
            }
        }
        if avoid_axis != 1 {
            if current.y < target_pos.y && empty(BlockPos::new(current.x, current.y + 1, current.z)) {
                options.push(1); // UP
            } else if current.y > target_pos.y && empty(BlockPos::new(current.x, current.y - 1, current.z)) {
                options.push(0); // DOWN
            }
        }
        if avoid_axis != 2 {
            if current.z < target_pos.z && empty(BlockPos::new(current.x, current.y, current.z + 1)) {
                options.push(3); // SOUTH
            } else if current.z > target_pos.z && empty(BlockPos::new(current.x, current.y, current.z - 1)) {
                options.push(2); // NORTH
            }
        }
        // `Direction.getRandom(random)` — `values()[random.nextInt(6)]`.
        let mut selection = rng.next_int(6) as u8;
        if options.is_empty() {
            let mut attempts = 5;
            while !empty_relative(world, current, selection) && attempts > 0 {
                selection = rng.next_int(6) as u8;
                attempts -= 1;
            }
        } else {
            selection = options[rng.next_int(options.len() as i32) as usize];
        }
        move_dir = Some(selection);
        let (sx, sy, sz) = step(selection);
        target_x = pos.x + sx as f64;
        target_y = pos.y + sy as f64;
        target_z = pos.z + sz as f64;
    }
    let (xa, ya, za) = (target_x - pos.x, target_y - pos.y, target_z - pos.z);
    let distance = (xa * xa + ya * ya + za * za).sqrt();
    let td = if distance == 0.0 {
        (0.0, 0.0, 0.0)
    } else {
        (xa / distance * 0.15, ya / distance * 0.15, za / distance * 0.15)
    };
    let steps = 10 + rng.next_int(5) * 10;
    (move_dir.unwrap_or(0xFF), steps, td)
}

fn empty_relative(world: &beichen_world::World, current: BlockPos, dir: u8) -> bool {
    let (dx, dy, dz) = step(dir);
    world
        .block_state(BlockPos::new(current.x + dx, current.y + dy, current.z + dz))
        .is_air()
}

/// `ShulkerBullet.tick` (`ShulkerBullet`).
pub fn tick_bullet(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, pos, owner, target, move_dir, flight_steps, td, tick_count) = {
        let Some(e) = server.entity_of(eid) else { return };
        if e.removed {
            return;
        }
        let EntData::ShulkerBullet { owner, target, move_dir, flight_steps, td_x, td_y, td_z } =
            &e.data
        else {
            return;
        };
        (
            e.level,
            e.pos,
            *owner,
            *target,
            *move_dir,
            *flight_steps,
            (*td_x, *td_y, *td_z),
            e.tick_count(),
        )
    };
    // `Entity.baseTick`'s `checkBelowWorld` (`Entity`, `onBelowWorld` discards), run by
    // `ShulkerBullet.tick`'s `super.tick()` (`ShulkerBullet`): the bullet's feet (`getY()`) below
    // `minY - 64`. The tick arm in `entities.rs` returns before `entity_base_tick`, so the check lives here; without
    // it a bullet that lost its target over the void falls forever and scans the level every tick.
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:shulker_bullet").y;
    if pos.y - half_y < server.level(level).spec.min_y as f64 - 64.0 {
        crate::entities::remove_entity_with_cause(server, eid, beichen_player::entity::store::RemovalCause::OutOfWorld);
        return;
    }
    // `ShulkerBullet.tick` (`ShulkerBullet`) resolves its stored reference,
    // which may cross dimensions (`EntityReference`); collision below cannot.
    let target_alive = target.and_then(|t| {
        if let Some(e) = server.entity_of(t) {
            return match &e.data {
                EntData::Mob(m) if !m.living.dead && m.living.health > 0.0 => Some(t),
                _ => None,
            };
        }
        server
            .players().players
            .get(&t)
            .filter(|p| {
                !p.dead && p.health > 0.0 && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
            })
            .map(|_| t)
    });
    let movement = {
        let Some(e) = server.entity_of(eid) else { return };
        e.vel
    };
    let (new_vel, td) = match target_alive {
        None => {
            // `applyGravity()` — `getDefaultGravity() = 0.04`.
            (Vec3::new(movement.x, movement.y - 0.04, movement.z), td)
        }
        Some(_) => {
            let clamp = |v: f64| (v * 1.025).clamp(-1.0, 1.0);
            let td = (clamp(td.0), clamp(td.1), clamp(td.2));
            (
                Vec3::new(
                    movement.x + (td.0 - movement.x) * 0.2,
                    movement.y + (td.1 - movement.y) * 0.2,
                    movement.z + (td.2 - movement.z) * 0.2,
                ),
                td,
            )
        }
    };
    let new_pos = Vec3::new(pos.x + new_vel.x, pos.y + new_vel.y, pos.z + new_vel.z);
    // `ProjectileUtil.getHitResultOnMoveVector` (`ProjectileUtil`):
    // `clipIncludingBorder` shortens the sweep at the world border — the bullet's
    // `shouldBounceOnWorldBorder` is the default false (`ShulkerBullet`,
    // `Projectile`), so the wall hit destroys it like a block hit.
    let clip = {
        let getter = beichen_player::entity::store::ProjectileWorld {
            world: &server.level(level).world,
            border: server.level(level).border.bounds(),
        };
        // `getHitResult` clips `position()` → `position() + movement`
        // (`ProjectileUtil`) — the feet at the box bottom;
        // the store keeps the center.
        let half_y = mc_physics::Kinematics::default_half_extents("minecraft:shulker_bullet").y;
        let from_feet = Vec3::new(pos.x, pos.y - half_y, pos.z);
        let to_feet = Vec3::new(from_feet.x + new_vel.x, from_feet.y + new_vel.y, from_feet.z + new_vel.z);
        mc_physics::clip_including_border(
            from_feet,
            to_feet,
            &getter,
            mc_physics::ShapeMode::Collider,
            mc_physics::FluidMode::None,
        )
        .map(|h| (h, Vec3::new(h.location.x - from_feet.x, h.location.y - from_feet.y, h.location.z - from_feet.z)))
    };
    // `getHitResult`: `to = hitResult.getLocation()` (`ProjectileUtil`) — the entity
    // sweep ends at the block/border clip, never behind it.
    let sweep_end = clip.as_ref().map(|(_, d)| Vec3::new(pos.x + d.x, pos.y + d.y, pos.z + d.z)).unwrap_or(new_pos);
    // Entity hit (`ProjectileUtil.getHitResultOnMoveVector`): the swept box
    // excluding the owner.
    let mut victim: Option<i32> = None;
    let (min, max) = (
        Vec3::new(new_pos.x.min(pos.x), new_pos.y.min(pos.y), new_pos.z.min(pos.z)),
        Vec3::new(new_pos.x.max(pos.x), new_pos.y.max(pos.y), new_pos.z.max(pos.z)),
    );
    let mut candidates: Vec<(u64, Aabb)> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && e.eid != eid && Some(e.eid) != owner)
        .filter(|e| matches!(e.data, EntData::Mob(_)))
        .map(|e| {
            let half = mc_physics::Kinematics::default_half_extents(e.kind.type_name());
            (
                e.eid as u64,
                Aabb::new(
                    e.pos.x - half.x,
                    e.pos.y - half.y,
                    e.pos.z - half.z,
                    e.pos.x + half.x,
                    e.pos.y + half.y,
                    e.pos.z + half.z,
                ),
            )
        })
        .collect();
    // `ShulkerBullet.tick` (`ShulkerBullet`) queries this level via
    // `ProjectileUtil.getHitResultOnMoveVector` (`ProjectileUtil`).
    for p in server.players().players.values() {
        if p.level != level || p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        candidates.push((
            p.eid as u64,
            Aabb::new(p.pos.x - 0.3, p.pos.y, p.pos.z - 0.3, p.pos.x + 0.3, p.pos.y + 1.8, p.pos.z + 0.3),
        ));
    }
    let _ = (min, max);
    if let Some((id, _)) = mc_physics::entity_hit(pos, sweep_end, candidates, 0.3) {
        victim = Some(id as i32);
    }
    // Block hit: the bullet is `noPhysics` but still stops on a solid block or the
    // world border — `hitTargetOrDeflectSelf` (`Projectile`) runs
    // `onHit` → `onHitBlock` → `destroy` (`ShulkerBullet`)
    // on either, since `shouldBounceOnWorldBorder` is the default false.
    let block_pos = BlockPos::new(
        new_pos.x.floor() as i32,
        new_pos.y.floor() as i32,
        new_pos.z.floor() as i32,
    );
    let block_hit = clip.map(|(h, _)| h.pos);
    // `hitTargetOrDeflectSelf` (`ShulkerBullet`): a breeze that deflects the bullet
    // stops this hit; the bullet turns around after its move is committed (below).
    let deflector = victim.filter(|&v| crate::mobs::breeze::deflects_projectile(server, v, eid));
    if let Some(victim) = victim.filter(|_| deflector.is_none()) {
        crate::entities::notify_projectile_impact(server, eid, Some(victim), None);
        // `ShulkerBullet.onHitEntity` (`ShulkerBullet`).
        let mut src = beichen_combat::health::mk_simple_source("minecraft:mob_projectile");
        // `source.getDirectEntity()` is the bullet itself: `Shulker.hurtServer` tells a bullet hit from other projectiles
        // by it (`Shulker`).
        src.direct = Some(mc_rules::enchant::EntityQuery {
            entity_type_name: Some("minecraft:shulker_bullet"),
            ..Default::default()
        });
        // `target.hurtOrSimulate(damageSource, 4.0F)` (`ShulkerBullet`): whether the hit landed.
        let was_hurt = if server.players().players.contains_key(&victim) {
            beichen_combat::health::hurt_player_full(server, victim, src, 4.0, None, owner).is_some_and(|r| r.success)
        } else {
            crate::mobs::hurt_mob(server, victim, &src, 4.0, owner)
        };
        // `if (wasHurt)` (`ShulkerBullet`): the levitation is applied only after a landed hit.
        if was_hurt {
            if let Some(effect) = mc_rules::effects::MobEffect::from_name("minecraft:levitation") {
                crate::mobs::apply_effect_to(
                    server,
                    victim,
                    MobEffectInstance {
                        effect: effect.id,
                        duration: 200,
                        amplifier: 0,
                        ambient: false,
                        visible: true,
                        show_icon: true,
                        hidden: Vec::new(),
                    },
                );
            }
        }
        server.remove_entity(eid);
        return;
    }
    if let Some(hit_cell) = block_hit.filter(|_| deflector.is_none()) {
        crate::entities::notify_projectile_impact(server, eid, None, Some(hit_cell));
        broadcast_sound(server, level, "minecraft:entity.shulker_bullet.hit", new_pos, SoundSource::Hostile, 1.0, 1.0);
        server.remove_entity(eid);
        return;
    }
    let (yaw, pitch) = crate::mobs::velocity_rotations(new_vel);
    let mut new_move_dir = move_dir;
    let mut new_flight_steps = flight_steps;
    let mut new_td = td;
    if let Some(target) = target_alive {
        if flight_steps > 0 {
            new_flight_steps -= 1;
            if new_flight_steps == 0 {
                let current_axis = if move_dir == 0xFF { None } else { Some(axis(move_dir)) };
                // `ShulkerBullet.selectNextMoveDirection` — the
                // bullet's own `Entity.random` stream.
                let (d, s, t) = entities::with_entity_random(server, eid, |server, rng| {
                    select_next_move_direction(
                        server,
                        level,
                        new_pos,
                        current_axis.unwrap_or(0),
                        target,
                        rng,
                    )
                });
                new_move_dir = d;
                new_flight_steps = s;
                new_td = t;
            }
        }
        if new_move_dir != 0xFF {
            let (dx, dy, dz) = step(new_move_dir);
            let ahead = BlockPos::new(
                block_pos.x + dx,
                block_pos.y + dy,
                block_pos.z + dz,
            );
            let can_stand = server.level(level).world.block_state(ahead).physics().blocks_motion;
            let aligned = {
                let tp = server
                    .entity_of(target)
                    .map(|e| {
                        BlockPos::new(
                            e.pos.x.floor() as i32,
                            e.pos.y.floor() as i32,
                            e.pos.z.floor() as i32,
                        )
                    })
                    .unwrap_or(block_pos);
                match axis(new_move_dir) {
                    0 => block_pos.x == tp.x,
                    2 => block_pos.z == tp.z,
                    _ => block_pos.y == tp.y,
                }
            };
            if can_stand || aligned {
                // `ShulkerBullet.selectNextMoveDirection` — the
                // bullet's own `Entity.random` stream.
                let (d, s, t) = entities::with_entity_random(server, eid, |server, rng| {
                    select_next_move_direction(server, level, new_pos, axis(new_move_dir), target, rng)
                });
                new_move_dir = d;
                new_flight_steps = s;
                new_td = t;
            }
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = new_pos;
        e.vel = new_vel;
        e.y_rot = yaw;
        e.x_rot = pitch;
        e.bump_tick();
        if let EntData::ShulkerBullet { move_dir, flight_steps, td_x, td_y, td_z, .. } = &mut e.data {
            *move_dir = new_move_dir;
            *flight_steps = new_flight_steps;
            *td_x = new_td.0;
            *td_y = new_td.1;
            *td_z = new_td.2;
        }
    }
    if let Some(breeze) = deflector {
        crate::mobs::breeze::deflect_projectile(server, breeze, eid);
    }
    let _ = tick_count;
}

/// The `AiAction`s the shulker goals emit (`apply_ai_actions`).
pub fn apply_action(server: &mut beichen_state::ServerState, eid: i32, action: &AiAction) {
    match *action {
        AiAction::SetShulkerPeek(amount) => set_raw_peek_amount(server, eid, amount),
        AiAction::ShootShulkerBullet { target } => shoot_bullet(server, eid, target),
        _ => {}
    }
}

/// `Shulker.hurtServer`'s pre-damage gate (`Shulker`): a closed
/// shulker ignores arrows, and a projectile hit from another shulker bullet
/// triggers the duplication roll. Returns `true` when the damage is refused.
pub fn refuses_damage(server: &beichen_state::ServerState, eid: i32, direct_is_arrow: bool) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    let MobVariant::Shulker { peek, .. } = mob.variant else { return false };
    peek == 0 && direct_is_arrow
}

/// `Shulker.hurtServer`'s post-damage half (`Shulker`):
/// `if (health < max * 0.5 && random.nextInt(4) == 0) teleportSomewhere();
/// else if (projectile hit by a shulker bullet) hitByShulkerBullet();` — a hurt
/// shulker below half health whose teleport roll fails still duplicates when the
/// hit was a bullet. The roll is drawn only below half health (`&&` short-circuit),
/// from the shulker's own `Entity.random` stream.
pub fn after_damage(server: &mut beichen_state::ServerState, eid: i32, direct_is_shulker_bullet: bool) {
    let (health, max_health, peek) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let MobVariant::Shulker { peek, .. } = mob.variant else { return };
        (mob.living.health, mob.living.max_health(), peek)
    };
    if health < max_health * 0.5 && server.entity_random(eid).map(|rng| rng.next_int(4)).unwrap_or(1) == 0 {
        teleport_somewhere(server, eid);
    } else if direct_is_shulker_bullet {
        duplicate(server, eid, peek);
    }
}

/// `Shulker.hitByShulkerBullet` (`Shulker`): a teleport plus a
/// new shulker at the old position, with the `(count - 1) / 5` failure roll.
/// `oldPosition = this.position()` is the FEET position, and the copy is
/// `snapTo(oldPosition)`, so it lands exactly where the parent stood. The
/// count is taken after the teleport over `getEntities(SHULKER,
/// oldAabb.inflate(8.0), Entity::isAlive)`: the alive shulkers whose box meets the
/// old box grown by 8 on every axis (a cube, not a sphere; the parent is in it).
fn duplicate(server: &mut beichen_state::ServerState, eid: i32, peek: u8) {
    if peek == 0 {
        return;
    }
    let (level, old_centre, old_feet, old_half, color) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Shulker { color, .. } = mob.variant else { return };
        let (w, h) = mob.dims();
        (e.level, e.pos, e.feet_pos(), Vec3::new(f64::from(w) / 2.0, f64::from(h) / 2.0, f64::from(w) / 2.0), color)
    };
    if !teleport_somewhere(server, eid) {
        return;
    }
    let nearby_shulkers = server
        .level(level)
        .entities
        .iter()
        .filter(|e| {
            if e.removed {
                return false;
            }
            let EntData::Mob(m) = &e.data else { return false };
            if m.type_name() != "minecraft:shulker" || m.living.dead || m.living.health <= 0.0 {
                return false;
            }
            let (w, h) = m.dims();
            let (hw, hh) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
            // `AABB.intersects` is strict on every axis.
            (e.pos.x - old_centre.x).abs() < old_half.x + hw + 8.0
                && (e.pos.y - old_centre.y).abs() < old_half.y + hh + 8.0
                && (e.pos.z - old_centre.z).abs() < old_half.z + hw + 8.0
        })
        .count() as f32;
    // `Shulker.hitByShulkerBullet`'s `(count - 1) / 5` failure roll is
    // `level.getRandom()` (`Shulker`) — the shared game stream is
    // the level stand-in.
    let mut rng = server.game_rng();
    let failure_chance = (nearby_shulkers - 1.0) / 5.0;
    if rng.next_f32() < failure_chance {
        return;
    }
    let Some(baby_eid) = crate::mobs::spawn_summoned_mob(
        server,
        level,
        "minecraft:shulker",
        old_feet.x,
        old_feet.y,
        old_feet.z,
    ) else {
        return;
    };
    set_color(server, baby_eid, color);
}
