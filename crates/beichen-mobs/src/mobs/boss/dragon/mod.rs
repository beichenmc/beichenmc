//! `EnderDragon` behavior — `EnderDragon`, `EnderDragonPart`,
//! `DragonFlightHistory`, `phases/*` (26.1.2).
//!
//! The dragon owns its whole tick (`entities::tick_entity` dispatches
//! straight into [`tick_dragon`]): `aiStep` never calls `super.aiStep()`, so
//! no AI, navigation, sensing, look control or `travel` ever runs for it —
//! flight is the hand-rolled steering below (`EnderDragon`; the
//! 26.3 file shifted a few lines, so `EnderDragon` is `aiStep`),
//! and the 8 `EnderDragonPart` boxes are laid out from `yRot` +
//! `DragonFlightHistory` every tick (`EnderDragon`).
//!
//! Coordinate conventions: vanilla `Entity.position()` for the dragon and
//! its parts is the box's min-y (feet); the port's store keeps the physics
//! CENTER (`NonPlayerEntity::pos`, half-height 4 for the 16×8 dragon box),
//! so every read converts through `feet_pos()`/`dragon_center`.
//!
//! Parts are never entities in the store: 8 eids are reserved as
//! `dragon_eid + 1 ..= + 8` (the ids the client derives in
//! `EnderDragon.recreateFromPacket`, `EnderDragon`) and
//! registered in `Level::dragon_parts` — the `ServerLevel.dragonParts` map
//! (`ServerLevel`).

pub mod flight;
pub mod phases;

use mc_ai::mth::wrap_degrees;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_rules::damage::DamageSource;
use mc_rules::enchant::EntityQuery;
use mc_world::heightmap::HeightmapKind;

use beichen_player::entity::dragon::{DragonData, DragonPartBox};
use beichen_player::entity::store::{EntData, EntityKind};
use beichen_state::features::Feature;
use crate::entities::{self, broadcast_entity_event, broadcast_sound};
use beichen_combat::health;
use beichen_state::level::LevelId;

use phases::Phase;
use beichen_state::misc_state::SoundSource;

/// `EnderDragon.createAttributes` MAX_HEALTH (`EnderDragon`,
/// 26.3).
const MAX_HEALTH: f32 = 200.0;
/// `EntityTypes.ENDER_DRAGON.sized(16.0F, 8.0F)` (`EntityTypes`,
/// 26.2 — the `EntityType` registry block moved to `EntityTypes`, builder
/// values unchanged: 16.0×8.0, `passengerAttachments(3.0F)`, tracking 10).
const DRAGON_HEIGHT: f64 = 8.0;
/// Half of [`DRAGON_HEIGHT`] — the store's center convention.
const HALF_HEIGHT: f64 = 4.0;
/// `EnderDragon.SITTING_ALLOWED_DAMAGE_PERCENTAGE` (`EnderDragon`,
/// 26.3).
const SITTING_ALLOWED_DAMAGE_PERCENTAGE: f32 = 0.25;
/// `EnderDragon.head` — the first `subEntities` entry
/// (`EnderDragon`, 26.3).
const PART_HEAD: u8 = 0;
/// `EnderDragon.neck` — the second `subEntities` entry
/// (`EnderDragon`, 26.3).
const PART_NECK: u8 = 1;
/// The 8 `EnderDragonPart(w, h)` sizes in `subEntities` order — head, neck,
/// body, tail ×3, wing ×2 (`EnderDragon`, 26.3).
const PART_DIMS: [(f32, f32); 8] = [
    (1.0, 1.0),
    (3.0, 3.0),
    (5.0, 3.0),
    (2.0, 2.0),
    (2.0, 2.0),
    (2.0, 2.0),
    (4.0, 2.0),
    (4.0, 2.0),
];
/// `EnderDragon.DATA_PHASE` wire index (base ids 0-7 + LivingEntity 8-14 +
/// Mob 15 → the dragon's first accessor, `store.rs` `full_meta`).
const DATA_PHASE_INDEX: u8 = 16;
/// `EntityType.ENDER_DRAGON` eye height: `8 * 0.85` (`EntityDimensions`).
const DRAGON_EYE_HEIGHT: f64 = 6.8;

// ---------------------------------------------------------------------------
// data access helpers
// ---------------------------------------------------------------------------

fn mth_cos(v: f32) -> f32 {
    mc_rules::mth::cos(f64::from(v))
}

fn mth_sin(v: f32) -> f32 {
    mc_rules::mth::sin(f64::from(v))
}

fn dragon_data(server: &beichen_state::ServerState, eid: i32) -> Option<&DragonData> {
    match &server.entity_of(eid)?.data {
        EntData::Dragon(d) => Some(d),
        _ => None,
    }
}

/// Run `f` with the dragon payload + its level id.
pub fn with_data<R>(
    server: &mut beichen_state::ServerState,
    eid: i32,
    f: impl FnOnce(&mut DragonData) -> R,
) -> Option<R> {
    let level = server.entity_level(eid);
    let e = server.level_mut(level).entities.get_mut(eid)?;
    match &mut e.data {
        EntData::Dragon(d) => Some(f(d)),
        _ => None,
    }
}

/// The dragon's feet position (`Entity.position()`; the store's `pos` is the
/// box center).
pub fn dragon_feet(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    let e = server.entity_of(eid)?;
    match &e.data {
        EntData::Dragon(_) => Some(e.feet_pos()),
        _ => None,
    }
}

/// Center from a vanilla feet position.
fn dragon_center(feet: Vec3) -> Vec3 {
    Vec3::new(feet.x, feet.y + HALF_HEIGHT, feet.z)
}

pub fn level_of(server: &beichen_state::ServerState, eid: i32) -> LevelId {
    server.entity_level(eid)
}

/// The head part's box center — `head.getX()/getZ()` (same as the box
/// center) and `head.getY(0.5) + 0.5` (the head box is 1 tall, so its center
/// is the vanilla shot height).
pub fn head_center(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    let d = dragon_data(server, eid)?;
    Some(d.parts[PART_HEAD as usize].center)
}

pub fn path_has(server: &beichen_state::ServerState, eid: i32) -> bool {
    dragon_data(server, eid)
        .map(|d| !d.phase_state.path.is_empty())
        .unwrap_or(false)
}

/// `currentPath != null && currentPath.isDone()` (`Path.isDone`).
pub fn path_done(server: &beichen_state::ServerState, eid: i32) -> bool {
    dragon_data(server, eid)
        .map(|d| {
            let st = &d.phase_state;
            !st.path.is_empty() && st.path_pos >= st.path.len()
        })
        .unwrap_or(false)
}

/// `EnderDragonFight.aliveCrystals()` for a dragon (0 without a fight).
pub fn dragon_alive_crystals(server: &beichen_state::ServerState, eid: i32) -> i32 {
    match dragon_data(server, eid) {
        Some(d) if d.fight => {
            crate::end_fight::alive_crystals(server, server.entity_level(eid))
        }
        _ => 0,
    }
}

pub fn alive_crystals_of(server: &beichen_state::ServerState, eid: i32) -> i32 {
    dragon_alive_crystals(server, eid)
}

fn is_fight_dragon(server: &beichen_state::ServerState, eid: i32) -> bool {
    dragon_data(server, eid).map(|d| d.fight).unwrap_or(false)
}

/// `EnderDragon.getViewVector(1.0F)` (`Entity.calculateViewVector`,
/// `Entity`).
pub fn view_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    let real_x_rot = x_rot * 0.017453292_f32;
    let real_y_rot = -y_rot * 0.017453292_f32;
    let y_cos = mth_cos(real_y_rot);
    let y_sin = mth_sin(real_y_rot);
    let x_cos = mth_cos(real_x_rot);
    let x_sin = mth_sin(real_x_rot);
    Vec3::new(
        (y_sin * x_cos) as f64,
        -x_sin as f64,
        (y_cos * x_cos) as f64,
    )
}

/// `Level.getHeightmapPos(kind, EndPodiumFeature.getLocation(fightOrigin))`
/// with the port's fight origin `(0, 0, 0)` (`EndPodiumFeature`);
/// `None` while the column's chunk is not resident.
pub fn egg_height(server: &beichen_state::ServerState, level: LevelId, kind: HeightmapKind) -> Option<BlockPos> {
    let world = &server.level(level).world;
    let lc = world.chunk(mc_data::math::ChunkPos::new(0, 0))?;
    let hm = kind as usize;
    Some(BlockPos::new(0, lc.chunk.heightmaps[hm].first_available(0, 0), 0))
}

/// Iterate the dragon's candidate players for a targeting pass, applying the
/// `TargetingConditions` subset the phases use: the dragon's `canAttack`
/// (`player_can_be_attacked`: not creative, spectator, dead or hidden — `TargetingConditions.test` calls
/// `targeter.canAttack(target)` before anything else, `TargetingConditions`), the
/// optional range / y-window, and — for the conditions without
/// `ignoreLineOfSight` — the mob eye raycast. Returns the nearest match to
/// `anchor` (`ServerEntityGetter.getNearestEntity` ordering).
pub fn nearest_player(
    server: &beichen_state::ServerState,
    level: LevelId,
    anchor: Vec3,
    range: Option<f64>,
    y_limit: Option<f64>,
    line_of_sight: bool,
) -> Option<i32> {
    let mut best: Option<(i32, f64)> = None;
    for (pid, p) in server.players().players.iter() {
        if p.level != level || !crate::mobs::player_can_be_seen_as_enemy(p) {
            continue;
        }
        if let Some(limit) = y_limit {
            if (p.pos.y - anchor.y).abs() > limit {
                continue;
            }
        }
        let dist = phases::dist_sq(p.pos, anchor);
        if let Some(r) = range {
            if dist > r * r {
                continue;
            }
        }
        if line_of_sight
            && !has_line_of_sight_between(
                server,
                level,
                anchor,
                p.pos,
                Some(beichen_player::pose_eye_height(p.pose)),
            )
        {
            continue;
        }
        if best.map(|(_, bd)| dist < bd).unwrap_or(true) {
            best = Some((*pid, dist));
        }
    }
    best.map(|(id, _)| id)
}

/// `LivingEntity.hasLineOfSight(Entity)` (`LivingEntity`):
/// eye-to-eye raycast, `>> 128` blocks rejected. `to_eye_height = Some(h)`
/// raises the dragon point by its 6.8 eye height and the target by `h` (the
/// target player's pose eye height); `None` uses the two points verbatim.
pub fn has_line_of_sight_between(
    server: &beichen_state::ServerState,
    level: LevelId,
    from_feet: Vec3,
    to_feet: Vec3,
    to_eye_height: Option<f64>,
) -> bool {
    let (fy, ty) = match to_eye_height {
        Some(h) => (from_feet.y + DRAGON_EYE_HEIGHT, to_feet.y + h),
        None => (from_feet.y, to_feet.y),
    };
    let from = Vec3::new(from_feet.x, fy, from_feet.z);
    let to = Vec3::new(to_feet.x, ty, to_feet.z);
    if (to.x - from.x).powi(2) + (to.y - from.y).powi(2) + (to.z - from.z).powi(2) > 128.0 * 128.0 {
        return false;
    }
    let world = &server.level(level).world;
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    mc_physics::clip_blocks(
        from,
        to,
        &getter,
        mc_physics::ShapeMode::Collider,
        mc_physics::FluidMode::None,
    )
    .is_none()
}

/// `EnderDragonPhaseManager.setPhase` (`EnderDragonPhaseManager`):
/// `end()` on the old phase, swap, sync `DATA_PHASE` to clients, `begin()` on
/// the new one.
pub fn set_phase(server: &mut beichen_state::ServerState, eid: i32, phase: Phase) {
    let mut flame: Option<i32> = None;
    let changed = with_data(server, eid, |d| {
        let old = Phase::from_id(d.phase);
        if old == phase {
            return false;
        }
        flame = phases::end(old, d);
        d.phase = phase.id();
        phases::begin(phase, d);
        true
    })
    .unwrap_or(false);
    if !changed {
        return;
    }
    if let Some(cloud) = flame {
        if let Some(e) = server.entity_of_mut(cloud) {
            e.removed = true;
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(
            DATA_PHASE_INDEX,
            EntityDataValue::Int(phase.id() as i32),
        ));
    }
}

// ---------------------------------------------------------------------------
// AABB helpers (`mc_data::math::Aabb` is a plain record)
// ---------------------------------------------------------------------------

fn aabb_inflate(b: &Aabb, x: f64, y: f64, z: f64) -> Aabb {
    Aabb::new(
        b.min_x - x,
        b.min_y - y,
        b.min_z - z,
        b.max_x + x,
        b.max_y + y,
        b.max_z + z,
    )
}

fn aabb_move(b: &Aabb, x: f64, y: f64, z: f64) -> Aabb {
    Aabb::new(
        b.min_x + x,
        b.min_y + y,
        b.min_z + z,
        b.max_x + x,
        b.max_y + y,
        b.max_z + z,
    )
}

/// `Entity.getBoundingBox()` for a store entity (`pos` = center).
fn entity_aabb(kind: EntityKind, pos: Vec3) -> Aabb {
    let (w, h) = kind.dims();
    let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
    Aabb::new(
        pos.x - hw,
        pos.y - hh,
        pos.z - hw,
        pos.x + hw,
        pos.y + hh,
        pos.z + hw,
    )
}

/// `EnderDragon.getBoundingBox()` (16×8, vanilla feet convention).
fn dragon_aabb(feet: Vec3) -> Aabb {
    Aabb::new(
        feet.x - 8.0,
        feet.y,
        feet.z - 8.0,
        feet.x + 8.0,
        feet.y + DRAGON_HEIGHT,
        feet.z + 8.0,
    )
}

/// A part box from its vanilla feet position + `EntityDimensions.scalable`
/// (`EntityDimensions.makeBoundingBox`).
fn part_box(part_feet: Vec3, w: f32, h: f32) -> DragonPartBox {
    DragonPartBox {
        center: Vec3::new(
            part_feet.x,
            part_feet.y + h as f64 / 2.0,
            part_feet.z,
        ),
        half_width: w / 2.0,
        height: h,
    }
}

fn part_aabb(p: &DragonPartBox) -> Aabb {
    let hh = p.height as f64 / 2.0;
    let hw = p.half_width as f64;
    Aabb::new(
        p.center.x - hw,
        p.center.y - hh,
        p.center.z - hw,
        p.center.x + hw,
        p.center.y + hh,
        p.center.z + hw,
    )
}

// ---------------------------------------------------------------------------
// spawn
// ---------------------------------------------------------------------------

/// `EnderDragonFight.createNewDragon` (`EnderDragonFight`):
/// `(origin.x, 128 + origin.y, origin.z)`, random yaw, HOLDING_PATTERN, and
/// the 8 part entity ids reserved at `dragon + 1 ..= + 8` (the ids the client
/// derives, `EnderDragon.recreateFromPacket`).
pub fn spawn_dragon(server: &mut beichen_state::ServerState, level: LevelId, fight: bool, yaw: f32) -> Option<i32> {
    spawn_dragon_at(server, level, Vec3::new(0.0, 128.0, 0.0), fight, yaw)
}

/// Spawn an Ender Dragon at an explicit feet position (used by plugin `entity.summon`,
/// e.g. PvE `end_island` practice slots).
pub fn spawn_dragon_at(server: &mut beichen_state::ServerState, level: LevelId, feet: Vec3, fight: bool, yaw: f32) -> Option<i32> {
    let eid = server.alloc_eid();
    let mut part_ids = [0i32; 8];
    for slot in part_ids.iter_mut() {
        *slot = server.alloc_eid();
    }
    let data = EntData::Dragon(Box::new(DragonData::new(part_ids, fight)));
    entities::spawn_entity_reserved(
        server,
        level,
        eid,
        data,
        dragon_center(feet),
        Vec3::ZERO,
        yaw,
        0.0,
        None,
    );
    for part in part_ids {
        server.level_mut(level).dragon_parts.insert(part, eid);
    }
    Some(eid)
}

/// Reserve the 8 part eids of a dragon that was loaded from disk (its parts
/// were never serialized — `EnderDragonPart.shouldBeSaved()` is false).
///
/// The client re-creates its local parts as `dragonId + 1 ..= + 8`
/// (`EnderDragon`), so the server must use the same ids or the
/// part ids in attack packets resolve to nothing. Vanilla gets them for free
/// because the dragon ctor allocates 8 consecutive entity ids; the port's
/// loader hand-allocates one eid per stored entity, so the run is reclaimed
/// here (and `next_eid` bumped past it) while it is still free. When another
/// entity already owns one of those ids the reservation falls back to fresh
/// ids — the fight can still resolve parts server-side, only the client's
/// local part id then differs (`part_owner` keeps the mapping authoritative).
fn reserve_parts_if_needed(server: &mut beichen_state::ServerState, eid: i32) {
    let needs = with_data(server, eid, |d| d.part_ids.iter().all(|&p| p == 0)).unwrap_or(false);
    if !needs {
        return;
    }
    let free = |server: &beichen_state::ServerState, id: i32| -> bool {
        if server.players().players.contains_key(&id) {
            return false;
        }
        !server.worlds().levels.iter().any(|l| {
            l.entities.get(id).is_some() || l.dragon_parts.contains_key(&id)
        })
    };
    let consecutive_free = (1..=8).all(|i| free(server, eid + i));
    let mut part_ids = [0i32; 8];
    if consecutive_free {
        for (i, slot) in part_ids.iter_mut().enumerate() {
            *slot = eid + 1 + i as i32;
        }
        if server.core().next_eid < eid + 9 {
            server.core_mut().next_eid = eid + 9;
        }
    } else {
        for slot in part_ids.iter_mut() {
            *slot = server.alloc_eid();
        }
    }
    let level = server.entity_level(eid);
    with_data(server, eid, |d| d.part_ids = part_ids);
    for part in part_ids {
        server.level_mut(level).dragon_parts.insert(part, eid);
    }
}

/// Drop the dragon's part registrations (`ServerLevel.dragonParts` cleanup on
/// tracking end, `ServerLevel`).
fn remove_parts(server: &mut beichen_state::ServerState, eid: i32) {
    let ids = with_data(server, eid, |d| d.part_ids).unwrap_or([0; 8]);
    let level = server.entity_level(eid);
    for part in ids {
        if part != 0 {
            server.level_mut(level).dragon_parts.remove(&part);
        }
    }
}

/// Part eid → (dragon eid, part index) from `Level::dragon_parts`
/// (`ServerLevel.getEntity` fallback, `ServerLevel`). Stale
/// entries (dragon gone) resolve to `None`.
pub fn part_owner(server: &beichen_state::ServerState, part_eid: i32) -> Option<(i32, u8)> {
    for l in server.worlds().levels.iter() {
        let Some(&dragon) = l.dragon_parts.get(&part_eid) else {
            continue;
        };
        let d = dragon_data(server, dragon)?;
        let idx = d.part_ids.iter().position(|&p| p == part_eid)?;
        return Some((dragon, idx as u8));
    }
    None
}

// ---------------------------------------------------------------------------
// tick
// ---------------------------------------------------------------------------

/// One dragon tick — the port of `EnderDragon.aiStep` (`EnderDragon`)
/// wrapped in the `LivingEntity.tick` housekeeping the custom per-kind tick
/// path skips (`baseTick` timers, `shouldTickDeath` → `tickDeath`).
pub fn tick_dragon(server: &mut beichen_state::ServerState, eid: i32) {
    if !server.core().features.contains(Feature::Mobs) {
        return;
    }
    {
        let Some(e) = server.entity_of(eid) else { return };
        if e.removed {
            return;
        }
    }
    // `Entity.baseTick`/`LivingEntity.baseTick` (`LivingEntity`):
    // `tickCount++`, the hurt/invulnerability countdowns.
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        e.bump_tick();
        let EntData::Dragon(d) = &mut e.data else { return };
        if d.hurt_time > 0 {
            d.hurt_time -= 1;
        }
        if d.damage_cooldown_time > 0 {
            d.damage_cooldown_time -= 1;
        }
    }
    reserve_parts_if_needed(server, eid);
    // `EnderDragon.aiStep` (`EnderDragon`): a dragon loaded from
    // disk starts with no fight; it adopts the level's fight when its UUID is
    // the one the fight tracks (`dragonFight.dragonUUID()`). Without this the
    // saved arena dragon never reports its death (no exit portal, no egg).
    if !is_fight_dragon(server, eid) {
        let level = level_of(server, eid);
        let uuid = server.entity_of(eid).map(|e| e.uuid);
        if uuid.is_some() && uuid == crate::end_fight::dragon_uuid(server, level) {
            with_data(server, eid, |d| d.fight = true);
        }
    }

    // `LivingEntity.tick`: `if (isDeadOrDying() && level.shouldTickDeath
    // (this)) tickDeath()`; `isDeadOrDying()` is `getHealth() <= 0`
    // (`LivingEntity`), so the DYING phase's 0.0 health is
    // what starts the 200-tick death animation.
    let health = with_data(server, eid, |d| d.health).unwrap_or(MAX_HEALTH);
    if health <= 0.0 {
        tick_death(server, eid);
        return;
    }

    // `Mob.isNoAi` (`Mob`) with its AI frozen: the phase/flight tick below
    // is skipped while the dragon lives (the death animation above still
    // runs). Part layout is not AI — the boxes derive from the frozen
    // position — so it still runs and hits land where the dragon sits.
    if with_data(server, eid, |d| d.no_ai).unwrap_or(false) {
        layout_parts(server, eid);
        return;
    }

    let level = level_of(server, eid);
    check_crystals(server, eid, level);

    // `setYRot(Mth.wrapDegrees(getYRot()))`.
    if let Some(e) = server.entity_of_mut(eid) {
        e.y_rot = wrap_degrees(e.y_rot);
    }
    // `flightHistory.record(getY(), getYRot())`.
    if let Some(feet) = dragon_feet(server, eid) {
        let y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
        with_data(server, eid, |d| d.record_flight(feet.y, y_rot));
    }

    // `phaseManager.getCurrentPhase().doServerTick(level)` + the double tick
    // when the phase changed during the call (`EnderDragon`).
    let phase = with_data(server, eid, |d| Phase::from_id(d.phase)).unwrap_or(Phase::HoldingPattern);
    phases::server_tick(server, eid, phase);
    let after = with_data(server, eid, |d| Phase::from_id(d.phase)).unwrap_or(phase);
    if after != phase {
        phases::server_tick(server, eid, after);
    }

    steer(server, eid);
    layout_parts(server, eid);
    wing_push_and_melee(server, eid);

    // `inWall = checkWalls(head) | checkWalls(neck) | checkWalls(body)` +
    // `dragonFight.updateDragon(this)` (`EnderDragon`).
    let in_wall = check_walls(server, eid);
    with_data(server, eid, |d| d.in_wall = in_wall);
    if is_fight_dragon(server, eid) {
        crate::end_fight::update_dragon(server, eid);
    }
}

/// `EnderDragon.checkCrystals` (`EnderDragon`).
fn check_crystals(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let (tick, health, nearest, feet) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Dragon(d) = &e.data else { return };
        (e.tick_count(), d.health, d.nearest_crystal, e.feet_pos())
    };
    if let Some(crystal) = nearest {
        let removed = server
            .entity_of(crystal)
            .map(|e| e.removed || !matches!(e.data, EntData::Crystal(_)))
            .unwrap_or(true);
        if removed {
            with_data(server, eid, |d| d.nearest_crystal = None);
        } else if tick % 10 == 0 && health < MAX_HEALTH {
            with_data(server, eid, |d| d.health = (d.health + 1.0).min(MAX_HEALTH));
        }
    }
    // `EnderDragon.checkCrystals`'s scan cadence (`EnderDragon`) —
    // `this.random.nextInt(10) == 0`, the dragon's own `Entity.random` stream.
    let roll = server.entity_random(eid).map(|rng| rng.next_int(10)).unwrap_or(0);
    if roll != 0 {
        return;
    }
    let bb = aabb_inflate(&dragon_aabb(feet), 32.0, 32.0, 32.0);
    let mut best: Option<(i32, f64)> = None;
    for e in server.level(level).entities.iter() {
        if e.removed || !matches!(e.data, EntData::Crystal(_)) {
            continue;
        }
        if !bb.intersects(&entity_aabb(EntityKind::EndCrystal, e.pos)) {
            continue;
        }
        let dist = phases::dist_sq(e.feet_pos(), feet);
        if best.map(|(_, bd)| dist < bd).unwrap_or(true) {
            best = Some((e.eid, dist));
        }
    }
    let nearest = best.map(|(id, _)| id);
    with_data(server, eid, |d| d.nearest_crystal = nearest);
}

/// `EnderDragon.aiStep`'s steering block (`EnderDragon`).
///
/// With `noPhysics` (`EnderDragon`) `move` is a plain
/// `setPos(pos + delta)` and the collision flags stay false
/// (`Entity`) — no `mc_physics` step runs for the dragon.
fn steer(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    if !matches!(e.data, EntData::Dragon(_)) {
        return;
    }
    let feet = e.feet_pos();
    let mut vel = e.vel;
    let mut y_rot = e.y_rot;
    let phase = Phase::from_id(dragon_data(server, eid).map(|d| d.phase).unwrap_or(0));
    if phase.is_sitting() {
        if vel != Vec3::ZERO {
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::ZERO;
            }
            server.players_mut().tracker.mark_dirty(eid);
        }
        return;
    }
    let in_wall = with_data(server, eid, |d| d.in_wall).unwrap_or(false);
    let Some(target) = with_data(server, eid, |d| d.phase_state.target).flatten() else {
        return;
    };

    let h_speed = (vel.x * vel.x + vel.z * vel.z).sqrt() as f32;
    let fly_speed = phase.fly_speed() as f64;
    let turn_speed = phase.turn_speed(h_speed);

    let xdd = target.x - feet.x;
    let ydd0 = target.y - feet.y;
    let zdd = target.z - feet.z;
    let dist_to_target = xdd * xdd + ydd0 * ydd0 + zdd * zdd;
    let horizontal_dist = (xdd * xdd + zdd * zdd).sqrt();
    let mut ydd = ydd0;
    if horizontal_dist > 0.0 {
        ydd = (ydd0 / horizontal_dist).clamp(-fly_speed, fly_speed);
    }

    vel.y += ydd * 0.01;
    y_rot = wrap_degrees(y_rot);
    let aim = phases::normalize(Vec3::new(xdd, ydd0, zdd));
    let rot = y_rot * 0.017_453_292_f32;
    let dir = phases::normalize(Vec3::new(f64::from(mth_sin(rot)), vel.y, -f64::from(mth_cos(rot))));
    let dot = (((dir.x * aim.x + dir.y * aim.y + dir.z * aim.z) as f32 + 0.5) / 1.5).max(0.0);

    let mut y_rot_a = with_data(server, eid, |d| d.y_rot_a).unwrap_or(0.0);
    if xdd.abs() > 9.999999747378752e-6 || zdd.abs() > 9.999999747378752e-6 {
        let y_rot_d = wrap_degrees(
            180.0 - (mc_ai::mth::atan2(xdd, zdd) as f32) * 57.295776_f32 - y_rot,
        )
        .clamp(-50.0, 50.0);
        y_rot_a *= 0.8;
        y_rot_a += y_rot_d * turn_speed;
        y_rot += y_rot_a * 0.1;
    }

    let span = (2.0 / (dist_to_target + 1.0)) as f32;
    let amount = 0.06 * (dot * span + (1.0 - span));
    // `moveRelative(amount, (0, 0, -1))` — `getInputVector` rotates the
    // (0, 0, -amount) vector by the *updated* yRot
    // (`LivingEntity:moveRelative`, `Entity.getInputVector`).
    let mv_rot = y_rot * 0.017453292_f32;
    vel.x += amount as f64 * mth_sin(mv_rot) as f64;
    vel.z += -(amount as f64) * mth_cos(mv_rot) as f64;

    // `move(MoverType.SELF, delta)` with the in-wall damping.
    let scale = if in_wall { 0.8 } else { 1.0 };
    let feet_new = Vec3::new(
        feet.x + vel.x * scale,
        feet.y + vel.y * scale,
        feet.z + vel.z * scale,
    );

    let actual = phases::normalize(vel);
    let slide = 0.8 + 0.15 * (actual.x * dir.x + actual.y * dir.y + actual.z * dir.z + 1.0) / 2.0;
    vel = Vec3::new(vel.x * slide, vel.y * 0.91, vel.z * slide);

    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = dragon_center(feet_new);
        e.vel = vel;
        e.y_rot = y_rot;
    }
    with_data(server, eid, |d| d.y_rot_a = y_rot_a);
    server.players_mut().tracker.mark_dirty(eid);
}

/// `EnderDragon.aiStep`'s part layout (`EnderDragon`).
fn layout_parts(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(feet) = dragon_feet(server, eid) else { return };
    let y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
    let (y_rot_a, p0, p5, p10, t1, t2, t3, sitting) = {
        let Some(d) = dragon_data(server, eid) else { return };
        (
            d.y_rot_a,
            d.flight_sample(0),
            d.flight_sample(5),
            d.flight_sample(10),
            d.flight_sample(12),
            d.flight_sample(14),
            d.flight_sample(16),
            Phase::from_id(d.phase).is_sitting(),
        )
    };

    // `tilt = (flightHistory.get(5).y - flightHistory.get(10).y) * 10 *
    // DEG2RAD` (`EnderDragon`).
    let tilt = (p5.0 - p10.0) as f32 * 10.0 * 0.017_453_292_f32;
    let cc_tilt = f64::from(mth_cos(tilt));
    let ss_tilt = f64::from(mth_sin(tilt));
    let rot1 = y_rot * 0.017_453_292_f32;
    let ss1 = f64::from(mth_sin(rot1));
    let cc1 = f64::from(mth_cos(rot1));

    let body = Vec3::new(feet.x + ss1 * 0.5, feet.y, feet.z - cc1 * 0.5);
    let wing1 = Vec3::new(feet.x + cc1 * 4.5, feet.y + 2.0, feet.z + ss1 * 4.5);
    let wing2 = Vec3::new(feet.x - cc1 * 4.5, feet.y + 2.0, feet.z - ss1 * 4.5);

    // `ss2/cc2 = sin/cos(yRot * DEG2RAD - yRotA * 0.01F)`
    // (`EnderDragon`) and `getHeadYOffset()`.
    let ss2 = f64::from(mth_sin(y_rot * 0.017_453_292_f32 - y_rot_a * 0.01_f32));
    let cc2 = f64::from(mth_cos(y_rot * 0.017_453_292_f32 - y_rot_a * 0.01_f32));
    let head_off = if sitting {
        -1.0
    } else {
        (p5.0 - p0.0) as f64
    };
    let head = Vec3::new(
        feet.x + ss2 * 6.5 * cc_tilt,
        feet.y + head_off + ss_tilt * 6.5,
        feet.z - cc2 * 6.5 * cc_tilt,
    );
    let neck = Vec3::new(
        feet.x + ss2 * 5.5 * cc_tilt,
        feet.y + head_off + ss_tilt * 5.5,
        feet.z - cc2 * 5.5 * cc_tilt,
    );

    let mut tails = [Vec3::ZERO; 3];
    for (i, sample) in [t1, t2, t3].into_iter().enumerate() {
        // `rot = yRot * DEG2RAD + wrapDegrees(p0.yRot - p1.yRot) * DEG2RAD`
        // (`EnderDragon`).
        let rot = y_rot * 0.017_453_292_f32 + wrap_degrees(sample.1 - p5.1) * 0.017_453_292_f32;
        let ss = f64::from(mth_sin(rot));
        let cc = f64::from(mth_cos(rot));
        let dd = (i + 1) as f64 * 2.0;
        tails[i] = Vec3::new(
            feet.x - (ss1 * 1.5 + ss * dd) * cc_tilt,
            feet.y + (sample.0 - p5.0) as f64 - (dd + 1.5) * ss_tilt + 1.5,
            feet.z + (cc1 * 1.5 + cc * dd) * cc_tilt,
        );
    }

    let boxes = [
        part_box(head, PART_DIMS[0].0, PART_DIMS[0].1),
        part_box(neck, PART_DIMS[1].0, PART_DIMS[1].1),
        part_box(body, PART_DIMS[2].0, PART_DIMS[2].1),
        part_box(tails[0], PART_DIMS[3].0, PART_DIMS[3].1),
        part_box(tails[1], PART_DIMS[4].0, PART_DIMS[4].1),
        part_box(tails[2], PART_DIMS[5].0, PART_DIMS[5].1),
        part_box(wing1, PART_DIMS[6].0, PART_DIMS[6].1),
        part_box(wing2, PART_DIMS[7].0, PART_DIMS[7].1),
    ];
    with_data(server, eid, |d| d.parts = boxes);
}

/// `EnderDragon.aiStep`'s wing `knockBack` + head/neck melee
/// (`EnderDragon`, `374-405`). Runs only while `hurtTime == 0`.
fn wing_push_and_melee(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, feet, parts, hurt_time, phase)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Dragon(d) = &e.data else { return };
        Some((
            e.level,
            e.feet_pos(),
            d.parts,
            d.hurt_time,
            Phase::from_id(d.phase),
        ))
    }) else {
        return;
    };
    if hurt_time != 0 {
        return;
    }

    // `knockBack(serverLevel, wing1 box inflate(4,2,4).move(0,-2,0))` then
    // wing2 (`EnderDragon`).
    let body = &parts[2];
    let body_aabb = part_aabb(body);
    let xm = (body_aabb.min_x + body_aabb.max_x) / 2.0;
    let zm = (body_aabb.min_z + body_aabb.max_z) / 2.0;
    for wing in [6usize, 7] {
        let bb = aabb_move(&aabb_inflate(&part_aabb(&parts[wing]), 4.0, 2.0, 4.0), 0.0, -2.0, 0.0);
        let targets = living_in_box(server, level, &bb, eid);
        for target in targets {
            let pos = target_feet(server, target);
            let Some(pos) = pos else { continue };
            let xd = pos.x - xm;
            let zd = pos.z - zm;
            let dd = (xd * xd + zd * zd).max(0.1);
            // `Entity.push` (`Entity`): `delta += (x, y, z)`;
            // `needsSync` for non-players, `hurtMarked` for players.
            push_entity(server, target, Vec3::new(xd / dd * 4.0, 0.2, zd / dd * 4.0));
            // `if (!isSitting() && livingTarget.getLastHurtByMobTimestamp() < tickCount - 2 &&
            // doTeamsAllowDamage(livingTarget))` (`EnderDragon`, 26.3). The
            // `lastHurt` window is subsumed by the 20-tick damage window below (5.0 <= lastHurt
            // rejects repeats).
            if !phase.is_sitting() && crate::entities::do_teams_allow_damage(server, eid, target) {
                let src = mob_attack_source(feet);
                damage_living(server, target, &src, 5.0, eid);
            }
        }
    }

    // `hurt(serverLevel, getEntities(this, head box inflate(1)))` and the
    // same for the neck (`EnderDragon`, `393-405`) — these use
    // the *previous* tick's head/neck boxes (the layout runs after). `hurt` gates each hit on
    // `target instanceof LivingEntity && doTeamsAllowDamage(target)` (`EnderDragon`).
    for part in [0usize, 1] {
        let bb = aabb_inflate(&part_aabb(&parts[part]), 1.0, 1.0, 1.0);
        let targets = living_in_box(server, level, &bb, eid);
        for target in targets {
            if !crate::entities::do_teams_allow_damage(server, eid, target) {
                continue;
            }
            let src = mob_attack_source(feet);
            damage_living(server, target, &src, 10.0, eid);
        }
    }
}

/// Every living entity (players + store mobs/stands) whose bounding box
/// intersects `bb` — `Level.getEntities(Entity except, AABB,
/// EntitySelector.NO_CREATIVE_OR_SPECTATOR)` (creative/spectator players
/// filtered, `EntitySelector`).
fn living_in_box(server: &beichen_state::ServerState, level: LevelId, bb: &Aabb, except: i32) -> Vec<i32> {
    let mut out = Vec::new();
    for e in server.level(level).entities.iter() {
        if e.eid == except || e.removed {
            continue;
        }
        if !matches!(e.data, EntData::Mob(_) | EntData::ArmorStand { .. }) {
            continue;
        }
        if bb.intersects(&entity_aabb(e.kind, e.pos)) {
            out.push(e.eid);
        }
    }
    for (pid, p) in server.players().players.iter() {
        if *pid == except || p.level != level {
            continue;
        }
        if p.gamemode == beichen_player::GAMEMODE_CREATIVE
            || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
        {
            continue;
        }
        if bb.intersects(&health::player_hitbox(p.pos)) {
            out.push(*pid);
        }
    }
    out
}

fn target_feet(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(e) = server.entity_of(eid) {
        return Some(e.feet_pos());
    }
    server.players().players.get(&eid).map(|p| p.pos)
}

/// `Entity.push(x, y, z)` (`Entity`): velocity add + resync.
fn push_entity(server: &mut beichen_state::ServerState, eid: i32, delta: Vec3) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.delta.x += delta.x;
        p.delta.y += delta.y;
        p.delta.z += delta.z;
        // `EnderDragon` → `Entity.push` → `needsSync` (`Entity`): the tracker pass sends the motion to
        // the viewers, not the victim.
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
            tr.needs_sync = true;
        }
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel.x += delta.x;
        e.vel.y += delta.y;
        e.vel.z += delta.z;
    }
    server.players_mut().tracker.mark_dirty(eid);
}

/// `DamageSource.mobAttack(dragon)` (`DamageSource`) — the wing and
/// head/neck melee source.
fn mob_attack_source(pos: Vec3) -> DamageSource<'static> {
    let mut src = health::mk_simple_source("minecraft:mob_attack");
    // `DamageSources.mobAttack` sets no raw position (`DamageSources`); the dragon is the direct entity.
    src.direct_position = Some((pos.x, pos.y, pos.z));
    src.causing_is_living_non_player = true;
    src
}

/// `LivingEntity.hurtServer` for one victim (players through the full player
/// pipeline, store mobs through `mobs::hurt_mob`).
fn damage_living(server: &mut beichen_state::ServerState, target: i32, source: &DamageSource<'_>, amount: f32, dragon: i32) {
    if server.players().players.contains_key(&target) {
        health::hurt_player_full(server, target, source.clone(), amount, None, Some(dragon));
    } else {
        crate::mobs::hurt_mob(server, target, source, amount, Some(dragon));
    }
}

/// `inWall = checkWalls(head) | checkWalls(neck) | checkWalls(body)`
/// (`EnderDragon`, `407-439`).
fn check_walls(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some((level, parts)) = ({
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Dragon(d) = &e.data else { return false };
        Some((e.level, d.parts))
    }) else {
        return false;
    };
    // The vanilla `|` evaluates all three.
    let head = check_walls_box(server, eid, level, &part_aabb(&parts[0]));
    let neck = check_walls_box(server, eid, level, &part_aabb(&parts[1]));
    let body = check_walls_box(server, eid, level, &part_aabb(&parts[2]));
    head | neck | body
}

/// One `EnderDragon.checkWalls(level, bb)` pass (`EnderDragon`).
fn check_walls_box(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, bb: &Aabb) -> bool {
    let x0 = bb.min_x.floor() as i32;
    let y0 = bb.min_y.floor() as i32;
    let z0 = bb.min_z.floor() as i32;
    let x1 = bb.max_x.floor() as i32;
    let y1 = bb.max_y.floor() as i32;
    let z1 = bb.max_z.floor() as i32;
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    let mut hit_wall = false;
    let mut destroyed_block = false;
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                let pos = BlockPos::new(x, y, z);
                let state = server.get_block(level, pos);
                if state.is_air() {
                    continue;
                }
                let block_id = state.block().0;
                if mc_data::tags::block_contains("dragon_transparent", block_id) {
                    continue;
                }
                if mob_griefing && !mc_data::tags::block_contains("dragon_immune", block_id) {
                    // `Level.removeBlock(pos, false)` (`Level`):
                    // write the fluid's legacy block with flags 3 (no drops,
                    // no break particles).
                    let legacy = beichen_world::update::legacy_block_for(state);
                    let wrote = server
                        .set_block(level, pos, legacy, beichen_world::update::flags::UPDATE_ALL)
                        .is_some();
                    destroyed_block = wrote || destroyed_block;
                } else {
                    hit_wall = true;
                }
            }
        }
    }
    if destroyed_block {
        // `EnderDragon.checkWalls`'s level-event cell (`EnderDragon`)
        // — `this.random` of the dragon's own `Entity.random` stream.
        let Some((rx, ry, rz)) = server.entity_random(eid).map(|rng| {
            (
                x0 + rng.next_int(x1 - x0 + 1),
                y0 + rng.next_int(y1 - y0 + 1),
                z0 + rng.next_int(z1 - z0 + 1),
            )
        }) else {
            return hit_wall;
        };
        server.broadcast_level_event_at(level, 2008, BlockPos::new(rx, ry, rz), 0);
    }
    hit_wall
}

/// `LivingEntity.tickDeath` for the dragon (`EnderDragon`).
fn tick_death(server: &mut beichen_state::ServerState, eid: i32) {
    // `if (this.dragonFight != null) this.dragonFight.updateDragon(this)`.
    if is_fight_dragon(server, eid) {
        crate::end_fight::update_dragon(server, eid);
    }
    let time = with_data(server, eid, |d| {
        d.death_time += 1;
        d.death_time
    })
    .unwrap_or(0);
    let (level, feet) = {
        let Some(e) = server.entity_of(eid) else { return };
        (e.level, e.feet_pos())
    };
    let xp_count = dragon_xp_count(server, eid);
    let mob_drops = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_DROPS,
    );
    // `if (deathTime > 150 && deathTime % 5 == 0 && MOB_DROPS)
    // ExperienceOrb.award(level, position(), floor(xpCount * 0.08F))`.
    if time > 150 && time % 5 == 0 && mob_drops {
        let value = (xp_count as f32 * 0.08).floor() as i32;
        entities::spawn_experience_orb(server, level, feet, value);
    }
    // `if (deathTime == 1 && !isSilent()) level.globalLevelEvent(1028,
    // blockPosition(), 0)`.
    if time == 1 {
        let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
        if !silent {
            let bp = BlockPos::new(
                feet.x.floor() as i32,
                feet.y.floor() as i32,
                feet.z.floor() as i32,
            );
            server.broadcast_global_level_event_at(level, 1028, bp, 0);
        }
    }
    // `move(MoverType.SELF, (0, 0.1, 0))` + the parts move with it.
    let death_move = Vec3::new(0.0, 0.10000000149011612, 0.0);
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos.y += death_move.y;
    }
    with_data(server, eid, |d| {
        for p in d.parts.iter_mut() {
            p.center.y += death_move.y;
        }
    });
    if time >= 200 {
        if mob_drops {
            let value = (xp_count as f32 * 0.2).floor() as i32;
            entities::spawn_experience_orb(server, level, feet, value);
        }
        tracing::debug!(eid, fight = is_fight_dragon(server, eid), "dragon death animation complete");
        // `EntityDeathEvent` — the death completed. The
        // credited killer is the dragon's
        // `lastHurtByPlayer` (vanilla
        // `EnderDragon.getKiller()`); `None` for
        // environment kills — the DragonRush win path
        // falls back to its own last-damager map.
        if server.listens(beichen_state::hooks::EventKind::MobDeath) {
            let killer = server
                .entity_of(eid)
                .and_then(|e| match &e.data {
                    EntData::Dragon(d) => d.last_hurt_by_player,
                    _ => None,
                })
                .map(|id| id);
            let type_name = "minecraft:ender_dragon";
            let mut drops = Vec::new();
            let mut g = server.take_game_slot();
            if let Some(mode) = g.as_mut() {
                mode.on_mob_death(server.as_host_ops_mut(), eid, type_name, killer, &mut drops);
            }
            let _ = server.swap_game_slot(g);
        }
        if is_fight_dragon(server, eid) {
            crate::end_fight::set_dragon_killed(server, eid);
        }
        remove_parts(server, eid);
        entities::remove_entity(server, eid);
    }
}

/// `EnderDragon.tickDeath`'s `xpCount` (`EnderDragon`): the
/// fight's first kill awards 12000, later kills 500.
///
/// `EnderDragonFight.hasPreviouslyKilledDragon()` is the gate
/// (`EnderDragon`).
fn dragon_xp_count(server: &beichen_state::ServerState, eid: i32) -> i32 {
    if is_fight_dragon(server, eid) {
        let level = server.entity_level(eid);
        if crate::end_fight::has_previously_killed(server, level) {
            500
        } else {
            12000
        }
    } else {
        500
    }
}

/// `EnderDragon.kill(ServerLevel)` (`EnderDragon`) — the `/kill`
/// command's dragon path: remove + `ENTITY_DIE` + `updateDragon` +
/// `setDragonKilled`.
///
/// The port's `KillCommand` arm removes non-mob entities directly; the main
/// agent wires this in for `EntityKind::EnderDragon`.
pub fn kill_dragon(server: &mut beichen_state::ServerState, eid: i32) {
    // Vanilla's order is `remove` then the fight callbacks; the port's
    // callbacks resolve the dragon by eid, so they run while the store entry
    // still exists (same end state, no dangling lookup).
    if is_fight_dragon(server, eid) {
        crate::end_fight::update_dragon(server, eid);
        crate::end_fight::set_dragon_killed(server, eid);
    }
    remove_parts(server, eid);
    entities::remove_entity(server, eid);
}

// ---------------------------------------------------------------------------
// damage
// ---------------------------------------------------------------------------

/// `EnderDragon.hurt` (`EnderDragon`, 26.2) with the
/// `LivingEntity.hurtServer` core it delegates to (`reallyHurt`).
pub fn hurt_dragon(
    server: &mut beichen_state::ServerState,
    eid: i32,
    part: Option<u8>,
    source: &DamageSource<'_>,
    amount: f32,
    player: Option<i32>,
) -> bool {
    if !server.core().features.contains(Feature::Mobs) {
        return false;
    }
    let Some(d) = dragon_data(server, eid) else {
        return false;
    };
    if d.phase == Phase::Dying.id() {
        return false;
    }
    let phase = Phase::from_id(d.phase);

    // `damage = phase.onHurt(source, damage)` — the sitting phases turn a
    // direct arrow / wind charge hit into a 1 s fuse and 0 damage
    // (`AbstractDragonSittingPhase`).
    let mut damage = amount;
    if phase.is_sitting() && sitting_projectile_source(source) {
        ignite_direct_projectile(server, eid, source);
        damage = 0.0;
    }

    // `if (part != this.head && part != this.neck) damage = damage / 4.0F +
    // min(damage, 1.0F)` (`EnderDragon`, 26.3): 26.3 exempted
    // the NECK as well as the head, so a neck hit is no longer quartered.
    if part != Some(PART_HEAD) && part != Some(PART_NECK) {
        damage = damage / 4.0 + damage.min(1.0);
    }
    if damage < 0.01 {
        return false;
    }

    // Only a player causing entity or `#always_hurts_ender_dragons`
    // (= `#is_explosion`) lands (`EnderDragon`, 26.2).
    let player_causing = source.causing_is_player
        || player
            .map(|p| server.players().players.contains_key(&p))
            .unwrap_or(false);
    if player_causing || source.is("always_hurts_ender_dragons") {
        let health_before = dragon_data(server, eid).map(|d| d.health).unwrap_or(0.0);
        really_hurt(server, eid, source, damage, player);
        let health_after = dragon_data(server, eid).map(|d| d.health).unwrap_or(0.0);
        // Both `handleKillingBlow`'s sitting test and the accumulation below
        // read the *current* phase (`EnderDragon`, 26.2).
        let sitting = dragon_data(server, eid)
            .map(|d| Phase::from_id(d.phase).is_sitting())
            .unwrap_or(false);
        // `LivingEntity.die` (`LivingEntity`, 26.2) runs when
        // the lethal `reallyHurt` leaves the dragon dying — `hurtServer`'s
        // `isDeadOrDying()` gate (`LivingEntity`). Its
        // `handleKillingBlow()` hook (`LivingEntity`) is
        // overridden by `EnderDragon` (`EnderDragon`): no
        // `dead = true` (the override skips `super`), just the second life
        // `setHealth(1.0F)` + `EnderDragonPhase.DYING` while not sitting.
        // `die()` then broadcasts entity event 3 — the death flash
        // (`LivingEntity`) — sitting or not (the port models that
        // broadcast and the second life of the `die()` body; its drops ride
        // `tickDeath`'s XP and the fight's egg).
        if health_after <= 0.0 {
            if !sitting {
                with_data(server, eid, |d| {
                    d.health = 1.0;
                });
                set_phase(server, eid, Phase::Dying);
            }
            broadcast_entity_event(server, eid, mc_data::entity_event::DEATH);
        }
        let sitting = dragon_data(server, eid)
            .map(|d| Phase::from_id(d.phase).is_sitting())
            .unwrap_or(false);
        if sitting {
            let delta = (health_before - health_after).max(0.0);
            let accumulated = with_data(server, eid, |d| {
                d.sitting_damage += delta;
                d.sitting_damage
            })
            .unwrap_or(0.0);
            if accumulated > SITTING_ALLOWED_DAMAGE_PERCENTAGE * MAX_HEALTH {
                with_data(server, eid, |d| d.sitting_damage = 0.0);
                set_phase(server, eid, Phase::Takeoff);
            }
        }
    }
    true
}

/// `LivingEntity.hurtServer` (`LivingEntity`, 26.2) reduced to
/// what the dragon needs: the invulnerability gates, the 20-tick window /
/// `lastHurt` split, the damage event, the knockback (skipped while sitting
/// — `EnderDragon.knockback`, `EnderDragon`, 26.2) and the hurt
/// sound.
fn really_hurt(server: &mut beichen_state::ServerState, eid: i32, source: &DamageSource<'_>, damage: f32, attacker: Option<i32>) {
    let (invulnerable, damage_cooldown, last_hurt, sitting, feet, fire_immune_ok) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Dragon(d) = &e.data else { return };
        (
            e.is_invulnerable(),
            d.damage_cooldown_time,
            d.last_hurt,
            Phase::from_id(d.phase).is_sitting(),
            e.feet_pos(),
            // `EnderDragon` is `fireImmune()` (`EntityType.ENDER_DRAGON`),
            // and `isInvulnerableToBase` drops `#is_fire` sources.
            !source.is("is_fire"),
        )
    };
    if !fire_immune_ok {
        return;
    }
    if invulnerable && !source.is("bypasses_invulnerability") && !source.causing_is_player {
        return;
    }
    let mut taken_full = true;
    let mut dealt = damage;
    if damage_cooldown > 10 && !source.is("bypasses_cooldown") {
        if damage <= last_hurt {
            return;
        }
        dealt = damage - last_hurt;
        taken_full = false;
    }
    // `LivingEntity.hurtServer`'s `lastHurtByPlayer`
    // write (`resolvePlayerResponsibleForDamage`,
    // `LivingEntity`, 26.2): a
    // player attacker is the credited killer for the death
    // event (`EnderDragon.getKiller()`).
    let killer_write =
        attacker.filter(|a| server.players().players.contains_key(a));
    // The last player damager's uuid, resolved for
    // online and offline players alike (the
    // `DragonRushScen` fallback reads it at death).
    let damager_uuid = attacker.and_then(|a| {
        server
            .players().players
            .get(&a)
            .map(|p| p.identity.uuid)
    });
    let health_after = with_data(server, eid, |d| {
        d.last_hurt = damage;
        if let Some(killer) = killer_write {
            d.last_hurt_by_player = Some(killer);
        }
        if let Some(uuid) = damager_uuid {
            d.last_damager_uuid = Some(uuid);
        }
        if taken_full {
            d.damage_cooldown_time = 20;
            d.hurt_time = 10;
        }
        d.health = (d.health - dealt).max(0.0);
        d.health
    })
    .unwrap_or(0.0);

    if !taken_full {
        return;
    }
    let direct = source.direct_eid;
    let causing = direct
        .and(attacker)
        .or_else(|| direct.filter(|_| source.is_direct()))
        .or(attacker);
    entities::broadcast_damage_event(
        server,
        eid,
        &source.ty,
        causing,
        direct,
        source.source_position.map(|(x, y, z)| Vec3::new(x, y, z)),
    );
    // `if (!source.is(DamageTypeTags.NO_KNOCKBACK))` → `dealDefaultKnockback`
    // (`LivingEntity`, 26.2), whose `knockback(0.4,
    // xd, zd, source, damage)` is suppressed by the dragon's sitting override
    // (`EnderDragon`, 26.2). The 26.2 `knockback` split
    // (source/damage/comesFromEffect params) is owner-rowed; the dragon's
    // pass-through override is behaviour-identical here.
    if !source.is("no_knockback") && !sitting && health_after > 0.0 {
        let (xd, zd) = match source.effective_source_position() {
            Some((x, _y, z)) => (x - feet.x, z - feet.z),
            None => (0.0, 0.0),
        };
        knockback_dragon(server, eid, 0.4, xd, zd);
    }
    // `LivingEntity.hurtServer` tail: the death sound + `die()` on a lethal
    // hit, the hurt sound otherwise (26.2). The lethal branch is
    // the caller's DYING/second-life handling (`die()` runs inside
    // `reallyHurt`); the death sound rides event 3.
    if health_after > 0.0 {
        // `getVoicePitch` (`LivingEntity`) — the dragon's own
        // `Entity.random` stream.
        let pitch = server
            .entity_random(eid)
            .map(|rng| (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0)
            .unwrap_or(1.0);
        broadcast_sound(
            server,
            server.entity_level(eid),
            "minecraft:entity.ender_dragon.hurt",
            feet,
            SoundSource::Hostile,
            5.0,
            pitch,
        );
    }
}

/// `LivingEntity.knockback(power, xd, zd, source, damage, comesFromEffect)`
/// (`LivingEntity`, 26.2 — the extra params are the knockback
/// split, owner-rowed) with KNOCKBACK_RESISTANCE 0.
fn knockback_dragon(server: &mut beichen_state::ServerState, eid: i32, power: f64, xd: f64, zd: f64) {
    // `LivingEntity.knockback`'s direction reroll (`LivingEntity`)
    // is `this.random` — the dragon's own `Entity.random` stream.
    let Some((xd, zd)) = server.entity_random(eid).map(|rng| {
        let (mut xd, mut zd) = (xd, zd);
        while xd * xd + zd * zd < 9.999999747378752e-6 {
            xd = (rng.next_f64() - rng.next_f64()) * 0.01;
            zd = (rng.next_f64() - rng.next_f64()) * 0.01;
        }
        (xd, zd)
    }) else {
        return;
    };
    let len = (xd * xd + zd * zd).sqrt();
    let (nx, nz) = (xd / len * power, zd / len * power);
    if let Some(e) = server.entity_of_mut(eid) {
        let vy = if e.on_ground {
            (0.4f64).min(e.vel.y / 2.0 + power)
        } else {
            e.vel.y
        };
        e.vel.x = e.vel.x / 2.0 - nx;
        e.vel.y = vy;
        e.vel.z = e.vel.z / 2.0 - nz;
    }
    server.players_mut().tracker.mark_dirty(eid);
}

/// `AbstractDragonSittingPhase.onHurt`'s direct-entity test: an
/// `AbstractArrow` or a `WindCharge`.
///
/// The port's projectile callers build the dragon's `DamageSource` without a
/// `direct` entity, so the damage-type name is the signal (arrow / trident =
/// `AbstractArrow`, wind charge / breeze wind charge = `WindCharge`); a
/// `direct` query is honoured first when a caller supplies one.
fn sitting_projectile_source(source: &DamageSource<'_>) -> bool {
    if let Some(direct) = source.direct {
        if matches!(
            direct.entity_type_name,
            Some(
                "minecraft:arrow"
                    | "minecraft:spectral_arrow"
                    | "minecraft:trident"
                    | "minecraft:wind_charge"
                    | "minecraft:breeze_wind_charge"
            )
        ) {
            return true;
        }
    }
    source.ty.is_type("minecraft:arrow")
        || source.ty.is_type("minecraft:trident")
        || source.ty.is_type("minecraft:wind_charge")
        || source.ty.is_type("minecraft:breeze_wind_charge")
}

/// `source.getDirectEntity().igniteForSeconds(1.0F)` — the projectile that
/// landed is found by its hit position (the port's `DamageSource` models the
/// direct entity by name only).
fn ignite_direct_projectile(server: &mut beichen_state::ServerState, eid: i32, source: &DamageSource<'_>) {
    let Some((sx, sy, sz)) = source.effective_source_position() else {
        return;
    };
    let level = server.entity_level(eid);
    let hit = Vec3::new(sx, sy, sz);
    let mut best: Option<(i32, f64)> = None;
    for e in server.level(level).entities.iter() {
        if e.removed {
            continue;
        }
        let projectile = match &e.data {
            EntData::Arrow { .. } | EntData::Trident { .. } => true,
            EntData::Throwable { kind: beichen_player::entity::store::ThrowableKind::WindCharge, .. } => true,
            _ => false,
        };
        if !projectile {
            continue;
        }
        let dist = phases::dist_sq(e.feet_pos(), hit);
        if dist <= 4.0 && best.map(|(_, bd)| dist < bd).unwrap_or(true) {
            best = Some((e.eid, dist));
        }
    }
    if let Some((pid, _)) = best {
        crate::mobs::ignite_entity_seconds(server, pid, 1.0);
    }
}

/// `EnderDragon.onCrystalDestroyed` (`EnderDragon`).
pub fn on_crystal_destroyed(server: &mut beichen_state::ServerState, dragon_eid: i32, crystal_eid: i32, player: Option<i32>) {
    // `source.getEntity() instanceof Player ? p : level.getNearestPlayer(
    // CRYSTAL_DESTROY_TARGETING, pos)` (`EnderDragon`;
    // `CRYSTAL_DESTROY_TARGETING` = `forCombat().range(64.0)`) — an
    // explosion-caused crystal death still strafes the nearest player.
    let player = player.or_else(|| {
        let cpos = server.entity_of(crystal_eid)?.feet_pos();
        let level = server.entity_level(crystal_eid);
        let mut best: Option<(i32, f64)> = None;
        for (&pid, p) in server.players().players.iter() {
            if p.level != level || !player_can_be_attacked(server, pid) {
                continue;
            }
            let d = (p.pos.x - cpos.x).powi(2)
                + (p.pos.y - cpos.y).powi(2)
                + (p.pos.z - cpos.z).powi(2);
            if d <= 64.0 * 64.0 && best.map(|(_, bd)| d < bd).unwrap_or(true) {
                best = Some((pid, d));
            }
        }
        best.map(|(pid, _)| pid)
    });
    let nearest = with_data(server, dragon_eid, |d| d.nearest_crystal).flatten();
    if nearest == Some(crystal_eid) {
        // `hurt(level, this.head, damageSources().explosion(crystal, player),
        // 10.0F)` — through the head part, so it is *not* quartered.
        let src = explosion_source(server, crystal_eid, player);
        hurt_dragon(server, dragon_eid, Some(PART_HEAD), &src, 10.0, player);
    }
    // `phaseManager.getCurrentPhase().onCrystalDestroyed(crystal, pos,
    // source, player)` — only the holding pattern reacts
    // (`DragonHoldingPatternPhase`).
    let phase = with_data(server, dragon_eid, |d| Phase::from_id(d.phase))
        .unwrap_or(Phase::HoldingPattern);
    if phase == Phase::HoldingPattern {
        if let Some(pid) = player {
            if player_can_be_attacked(server, pid) {
                phases::strafe_target(server, dragon_eid, pid);
            }
        }
    }
}

/// `damageSources().explosion(crystal, player)` (`DamageSources`).
fn explosion_source(server: &beichen_state::ServerState, crystal_eid: i32, player: Option<i32>) -> DamageSource<'static> {
    let mut src = health::mk_simple_source("minecraft:explosion");
    let crystal_pos = server.entity_of(crystal_eid).map(|e| e.feet_pos());
    src.direct_position = crystal_pos.map(|p| (p.x, p.y, p.z));
    src.direct = Some(EntityQuery {
        entity_type_name: Some("minecraft:end_crystal"),
        ..Default::default()
    });
    if let Some(pid) = player {
        if server.players().players.contains_key(&pid) {
            src.causing = Some(EntityQuery {
                entity_type_name: Some("minecraft:player"),
                is_player: true,
                ..Default::default()
            });
            src.causing_is_player = true;
        }
    }
    src.is_direct = Some(false);
    src
}

/// `EnderDragon.canAttack(target)` = `target.canBeSeenAsEnemy()`
/// (`EnderDragon`, `LivingEntity`, `Player`): a creative, spectator or dead
/// player is refused, and so is a hidden (vanished) one, as on every other mob path.
fn player_can_be_attacked(server: &beichen_state::ServerState, pid: i32) -> bool {
    server.players().players.get(&pid).is_some_and(crate::mobs::player_can_be_seen_as_enemy)
}

// ---------------------------------------------------------------------------
// small helpers shared with the phase module
// ---------------------------------------------------------------------------
