//! `DismountHelper` + per-vehicle `getDismountLocationForPassenger` — the
//! safe-exit search used when a passenger leaves a vehicle.
//!
//! Vanilla anchors (26.3): `vehicle/DismountHelper`,
//! `Entity.getDismountLocationForPassenger` (`Entity`),
//! `AbstractBoat`, `AbstractMinecart` (pose height
//! table), `Animal`.

use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::AabbExt;
use beichen_player::pose;

use beichen_player::entity::store::{EntData, NonPlayerEntity};
use crate::vehicle as vehicle_shared;
use beichen_state::level::LevelId;
use crate::passengers::is_animal as passenger_is_animal;

/// One horizontal direction as `(step_x, step_z)` — vanilla
/// `Direction.getStepX/getStepZ` for the four horizontals
/// (SOUTH `(0,1)`, WEST `(-1,0)`, NORTH `(0,-1)`, EAST `(1,0)`).
type Dir2 = (i32, i32);

/// `Direction.fromYRot`: `VALUES[floor(yRot / 90 + 0.5) & 3]` with
/// `VALUES = {SOUTH, WEST, NORTH, EAST}` (`Direction:...`).
fn from_y_rot(y_rot: f32) -> Dir2 {
    const ORDER: [Dir2; 4] = [(0, 1), (-1, 0), (0, -1), (1, 0)];
    let i = (((y_rot as f64 / 90.0) + 0.5).floor() as i64 & 3) as usize;
    ORDER[i]
}

/// `Direction.getClockWise` (`SOUTH→WEST→NORTH→EAST→SOUTH`).
fn clockwise(d: Dir2) -> Dir2 {
    match d {
        (0, 1) => (-1, 0),
        (-1, 0) => (0, -1),
        (0, -1) => (1, 0),
        _ => (0, 1),
    }
}

/// `DismountHelper.offsetsForDirection`.
pub fn offsets_for_direction(forward: Dir2) -> [Dir2; 8] {
    let right = clockwise(forward);
    let left = (-right.0, -right.1);
    let back = (-forward.0, -forward.1);
    [
        right,
        left,
        (back.0 + right.0, back.1 + right.1),
        (back.0 + left.0, back.1 + left.1),
        (forward.0 + right.0, forward.1 + right.1),
        (forward.0 + left.0, forward.1 + left.1),
        back,
        forward,
    ]
}

/// `DismountHelper.isBlockFloorValid`.
pub fn is_block_floor_valid(block_floor_height: f64) -> bool {
    block_floor_height.is_finite() && block_floor_height < 1.0
}

/// `DismountHelper.nonClimbableShape`'s max Y: a climbable block
/// (or an open trapdoor) contributes an empty shape; a full block yields 1.0.
fn non_climbable_max_y(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> f64 {
    let state = server.level(level).world.block_state(pos);
    if state.is_in_tag("minecraft:climbable") {
        return 0.0;
    }
    if state.is_in_tag("minecraft:trapdoors") && state.property("open") == Some("true") {
        return 0.0;
    }
    state
        .collision_shape()
        .iter()
        .map(|b| b.max_y)
        .fold(0.0f64, f64::max)
}

/// `Level.getBlockFloorHeight(pos)` (`Level`): the non-climbable shape
/// height of `pos`, else one below (minus a full block) or `-inf`.
pub fn block_floor_height(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> f64 {
    let here = non_climbable_max_y(server, level, pos);
    if here > 0.0 {
        return here;
    }
    let below = non_climbable_max_y(server, level, BlockPos::new(pos.x, pos.y - 1, pos.z));
    if below >= 1.0 { below - 1.0 } else { f64::NEG_INFINITY }
}

/// `DismountHelper.canDismountTo`: no block collision in `box`, the box does
/// not overlap the world border's collision shape, and its center stays inside
/// the exact border bounds (avoiding fractional-wall dismounts outside the
/// border edge).
pub fn can_dismount_to(server: &beichen_state::ServerState, level: LevelId, box_: Aabb) -> bool {
    let world = &server.level(level).world;
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    if mc_physics::box_collides(box_, &getter, &[], None)
        || mc_physics::collide::box_hits_border(box_, &getter)
    {
        return false;
    }
    if let Some(border) = world.collision_border {
        let cx = (box_.min_x + box_.max_x) * 0.5;
        let cz = (box_.min_z + box_.max_z) * 0.5;
        if !border.is_within_xz(cx, cz) {
            return false;
        }
    }
    true
}

/// Dimensions `(width, height)` of a non-player passenger (or fallback `0.6 × 1.8`).
fn passenger_dims(server: &beichen_state::ServerState, passenger: i32) -> (f64, f64) {
    if let Some(e) = server.entity_of(passenger) {
        let (w, h) = match &e.data {
            EntData::Mob(m) => m.dims(),
            _ => e.kind.dims(),
        };
        (w as f64, h as f64)
    } else {
        (0.6, 1.8)
    }
}

/// The dismount pose candidates with their pose id and local box sizes: players use
/// (STANDING, CROUCHING, SWIMMING) (`Player`); every other
/// living entity has the `LivingEntity` default (STANDING only,
/// `LivingEntity`), using the **passenger's** own dimensions.
fn dismount_poses(server: &beichen_state::ServerState, passenger: i32, passenger_is_player: bool) -> Vec<(i32, f64, f64)> {
    if passenger_is_player {
        vec![
            (pose::STANDING, 0.6, 1.8),
            (pose::CROUCHING, 0.6, 1.5),
            (pose::SWIMMING, 0.6, 0.6),
        ]
    } else {
        let (w, h) = passenger_dims(server, passenger);
        vec![(pose::STANDING, w, h)]
    }
}

/// Passenger width for the horizontal escape vector (`Entity.getBbWidth()`, a float).
fn passenger_width(server: &beichen_state::ServerState, passenger: i32) -> f32 {
    if server.players().players.contains_key(&passenger) {
        0.6
    } else {
        server.entity_of(passenger).map(|e| e.kind.dims().0).unwrap_or(0.6)
    }
}

fn passenger_y_rot(server: &beichen_state::ServerState, passenger: i32) -> f32 {
    if let Some(p) = server.players().players.get(&passenger) {
        p.y_rot
    } else {
        server.entity_of(passenger).map(|e| e.y_rot).unwrap_or(0.0)
    }
}

fn base_location(v: &NonPlayerEntity) -> Vec3 {
    let aabb = vehicle_shared::entity_aabb_of(v.kind, v.pos);
    Vec3::new(v.feet_pos().x, aabb.max_y, v.feet_pos().z)
}

/// `getCollisionHorizontalEscapeVector` (`Entity`).
fn escape_vector(collider_width: f32, colliding_width: f32, y_rot: f32) -> Vec3 {
    // The parameters are `double` (`Entity`), so the width sum and the
    // epsilon are added in doubles: `(colliderWidth + collidingWidth + 1.0E-5F) / 2.0`.
    let distance = (f64::from(collider_width) + f64::from(colliding_width) + f64::from(1.0e-5_f32)) / 2.0;
    let rad = y_rot * 0.017_453_292_f32;
    let dx_f = -mc_rules::mth::sin_f32(rad);
    let dz_f = mc_rules::mth::cos_f32(rad);
    // `scale` is the float `Math.max(|directionX|, |directionZ|)` (`Entity`);
    // the multiply and divide promote it to the `Vec3`'s doubles.
    let (dx, dz) = (f64::from(dx_f), f64::from(dz_f));
    let scale = f64::from(dx_f.abs().max(dz_f.abs()));
    Vec3::new(dx * distance / scale, 0.0, dz * distance / scale)
}

/// Where a dismounting passenger lands (the feet position `getDismountLocationForPassenger`
/// returns) and the pose that position was fitted with. `pose` is `Some` only where vanilla
/// calls `passenger.setPose(dismountPose)` (`AbstractBoat`), and only for players:
/// a mob's only dismount pose is STANDING.
#[derive(Clone, Copy)]
pub struct DismountTarget {
    pub pos: Vec3,
    pub pose: Option<i32>,
}

impl DismountTarget {
    /// A target that leaves the passenger's pose as it is.
    fn at(pos: Vec3) -> Self {
        Self { pos, pose: None }
    }
}

/// `Entity.isRemoved()` for the passenger (`LivingEntity.dismountVehicle`, `LivingEntity`).
fn passenger_is_removed(server: &beichen_state::ServerState, passenger: i32) -> bool {
    server.entity_of(passenger).is_some_and(|e| e.removed)
}

/// `Entity.position()` of the passenger: a player's feet, or a store entity's feet (its `pos` is the centre).
fn passenger_feet(server: &beichen_state::ServerState, passenger: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&passenger) {
        return Some(p.pos);
    }
    server.entity_of(passenger).map(|e| e.feet_pos())
}

/// `BlockTags.PORTALS` at the vehicle's `blockPosition()` (`LivingEntity`).
fn vehicle_in_portal(server: &beichen_state::ServerState, v: &NonPlayerEntity) -> bool {
    let f = v.feet_pos();
    let bp = BlockPos::new(f.x.floor() as i32, f.y.floor() as i32, f.z.floor() as i32);
    server.level(v.level).world.block_state(bp).is_in_tag("minecraft:portals")
}

/// `LivingEntity.dismountVehicle`'s portal branch (`LivingEntity`), also taken by a removed vehicle:
/// the rider's feet at the higher of its own and the vehicle's, `(x, max(y), z)`. A small rider (`width <= 4 &&
/// height <= 4`) is then moved to the free centre nearest that point (`Level.findFreePosition`,
/// `CollisionGetter`, `Shapes.join(allowed, obstacles, ONLY_FIRST).closestPointTo`) and back down to its
/// feet; with no free centre the unadjusted point stands (`.orElse(teleportTarget)`, `LivingEntity`).
fn portal_location(server: &beichen_state::ServerState, v: &NonPlayerEntity, passenger: i32) -> DismountTarget {
    let (feet, width, height) = match server.players().players.get(&passenger) {
        Some(p) => (p.pos, 0.6_f64, 1.8_f64),
        None => match server.entity_of(passenger) {
            Some(e) => {
                let (w, h) = e.kind.dims();
                (e.feet_pos(), w as f64, h as f64)
            }
            None => return DismountTarget::at(v.feet_pos()),
        },
    };
    let target = Vec3::new(feet.x, feet.y.max(v.feet_pos().y), feet.z);
    if width > 4.0 || height > 4.0 {
        return DismountTarget::at(target);
    }
    let half_h = height / 2.0;
    let center = Vec3::new(target.x, target.y + half_h, target.z);
    let allowed = Aabb::new(
        center.x - width / 2.0,
        center.y - half_h,
        center.z - width / 2.0,
        center.x + width / 2.0,
        center.y + half_h,
        center.z + width / 2.0,
    );
    let search = allowed.inflated(width, height, width);
    let obstacles: Vec<Aabb> = beichen_state::entity_util::block_collision_boxes_in_world(&server.level(v.level).world, search)
        .into_iter()
        .map(|b| b.inflated(width / 2.0, half_h, width / 2.0))
        .collect();
    match mc_physics::free_space::closest_free_point(allowed, &obstacles, center) {
        Some(free) => DismountTarget::at(Vec3::new(free.x, free.y - half_h, free.z)),
        None => DismountTarget::at(target),
    }
}

/// `LivingEntity.dismountVehicle` → the vehicle's
/// `getDismountLocationForPassenger` (`LivingEntity`). A removed passenger (`this.isRemoved()`) keeps its
/// own position; a removed vehicle, or one standing in a portal block, takes the portal branch and no exit search.
pub fn location_for(server: &beichen_state::ServerState, vehicle: i32, passenger: i32) -> Option<DismountTarget> {
    let v = server.entity_of(vehicle)?;
    if passenger_is_removed(server, passenger)
        && let Some(feet) = passenger_feet(server, passenger)
    {
        return Some(DismountTarget::at(feet));
    }
    if v.removed || vehicle_in_portal(server, v) {
        return Some(portal_location(server, v, passenger));
    }
    let level = v.level;
    let result = match &v.data {
        EntData::Boat(boat) => boat_location(server, v, passenger, level, boat.max_passengers()),
        EntData::Minecart(cart) => {
            let forward = minecart_motion_direction(v, cart.flipped);
            vehicle_offsets_search(server, v, passenger, level, forward)
        }
        EntData::MinecartTnt { cart, .. } => {
            // `OldMinecartBehavior.getMotionDirection` (`OldMinecartBehavior`),
            // the same as a plain cart.
            let forward = minecart_motion_direction(v, cart.flipped);
            vehicle_offsets_search(server, v, passenger, level, forward)
        }
        // `AbstractHorse.getDismountLocationForPassenger` (`AbstractHorse`), inherited by
        // every horse-family type including the camel and the llamas.
        EntData::Mob(mob) if vehicle_shared::is_horse_family(mob.type_name()) => {
            return Some(horse_location(server, v, passenger, level));
        }
        // `Strider.getDismountLocationForPassenger` (`Strider`).
        EntData::Mob(mob) if mob.type_name() == "minecraft:strider" => {
            return Some(strider_location(server, v, passenger, level));
        }
        // `HappyGhast.getDismountLocationForPassenger` (`HappyGhast`) is the default: the top centre.
        EntData::Mob(mob) if mob.type_name() == "minecraft:happy_ghast" => None,
        // `AbstractNautilus.getDismountLocationForPassenger`: underwater mount;
        // try side/animal safe floor when shallow/beached, else fall back to top centre.
        EntData::Mob(mob)
            if matches!(mob.type_name(), "minecraft:nautilus" | "minecraft:zombie_nautilus") =>
        {
            let feet_bp = BlockPos::new(
                v.feet_pos().x.floor() as i32,
                v.feet_pos().y.floor() as i32,
                v.feet_pos().z.floor() as i32,
            );
            if vehicle_shared::is_water(server.level(level).world.block_state(feet_bp)) {
                None
            } else {
                let forward = from_y_rot(v.y_rot);
                animal_location(server, v, passenger, level, forward)
            }
        }
        // `Animal.getDismountLocationForPassenger` (`Animal`) for every other animal (pig, …).
        EntData::Mob(mob) if passenger_is_animal(&mob.variant) => {
            let forward = from_y_rot(v.y_rot);
            animal_location(server, v, passenger, level, forward)
        }
        _ => None,
    };
    Some(result.unwrap_or_else(|| DismountTarget::at(base_location(v))))
}

fn minecart_motion_direction(v: &NonPlayerEntity, flipped: bool) -> Dir2 {
    let d = from_y_rot(v.y_rot);
    if flipped {
        clockwise((-d.0, -d.1))
    } else {
        clockwise(d)
    }
}

/// `AbstractBoat.getDismountLocationForPassenger` (`AbstractBoat`).
fn boat_location(
    server: &beichen_state::ServerState,
    v: &NonPlayerEntity,
    passenger: i32,
    level: LevelId,
    _max_passengers: usize,
) -> Option<DismountTarget> {
    let aabb = vehicle_shared::entity_aabb_of(v.kind, v.pos);
    // `getCollisionHorizontalEscapeVector(getBbWidth() * Mth.SQRT_OF_TWO, …)` (`AbstractBoat`): a float product.
    let width = v.kind.dims().0;
    let escape = escape_vector(
        width * std::f32::consts::SQRT_2,
        passenger_width(server, passenger),
        passenger_y_rot(server, passenger),
    );
    let target_x = v.feet_pos().x + escape.x;
    let target_z = v.feet_pos().z + escape.z;
    let target_bp = BlockPos::new(
        target_x.floor() as i32,
        aabb.max_y.floor() as i32,
        target_z.floor() as i32,
    );
    let below = BlockPos::new(target_bp.x, target_bp.y - 1, target_bp.z);
    // Vanilla `AbstractBoat.getDismountLocationForPassenger` checks only
    // `isWaterAt(below)` (the block under `target_bp`): in 1-block shallow
    // water `target_bp` itself is water while `below` is the solid lakebed,
    // and vanilla still exits there, at the lakebed floor (`target_bp`'s
    // block floor height resolves through the block below it). The
    // vehicle-move oracle's shallow-water boat case exits onto the lakebed
    // at the escape target in exactly that configuration.
    let below_water = vehicle_shared::is_water(server.level(level).world.block_state(below));
    if below_water {
        return None;
    }
    let mut targets: Vec<Vec3> = Vec::new();
    let here_floor = block_floor_height(server, level, target_bp);
    if is_block_floor_valid(here_floor) {
        targets.push(Vec3::new(target_x, target_bp.y as f64 + here_floor, target_z));
    }
    let below_floor = block_floor_height(server, level, below);
    if is_block_floor_valid(below_floor) {
        targets.push(Vec3::new(target_x, below.y as f64 + below_floor, target_z));
    }
    let is_player = server.players().players.contains_key(&passenger);
    for (pose_id, pw, ph) in dismount_poses(server, passenger, is_player) {
        for t in &targets {
            let box_ = Aabb::new(
                t.x - pw / 2.0,
                t.y,
                t.z - pw / 2.0,
                t.x + pw / 2.0,
                t.y + ph,
                t.z + pw / 2.0,
            );
            if can_dismount_to(server, level, box_) {
                // `passenger.setPose(dismountPose)` before the target is returned
                // (`AbstractBoat`).
                return Some(DismountTarget { pos: *t, pose: is_player.then_some(pose_id) });
            }
        }
    }
    None
}

/// `Animal.getDismountLocationForPassenger` (`Animal`): the
/// direction offsets at the vehicle block position with the block floor
/// height and the passenger's local bounds.
fn animal_location(
    server: &beichen_state::ServerState,
    v: &NonPlayerEntity,
    passenger: i32,
    level: LevelId,
    forward: Dir2,
) -> Option<DismountTarget> {
    let bp = BlockPos::new(
        v.feet_pos().x.floor() as i32,
        v.feet_pos().y.floor() as i32,
        v.feet_pos().z.floor() as i32,
    );
    let is_player = server.players().players.contains_key(&passenger);
    for (pose_id, pw, ph) in dismount_poses(server, passenger, is_player) {
        let box_ = Aabb::new(-pw / 2.0, 0.0, -pw / 2.0, pw / 2.0, ph, pw / 2.0);
        for (ox, oz) in offsets_for_direction(forward) {
            let target = BlockPos::new(bp.x + ox, bp.y, bp.z + oz);
            let floor = block_floor_height(server, level, target);
            if !is_block_floor_valid(floor) {
                continue;
            }
            let location = Vec3::new(
                target.x as f64 + 0.5,
                target.y as f64 + floor,
                target.z as f64 + 0.5,
            );
            if can_dismount_to(server, level, box_.moved(location.x, location.y, location.z)) {
                // `passenger.setPose(dismountPose)` (`Animal`).
                return Some(DismountTarget { pos: location, pose: is_player.then_some(pose_id) });
            }
        }
    }
    None
}

/// `AbstractHorse.getDismountLocationForPassenger` (`AbstractHorse`): the passenger's main-hand
/// side first (`getMainArm() == RIGHT` → `yRot + 90`), then the off-hand side, else the horse's own position
/// (`this.position()`, its feet). A player's main arm is taken as RIGHT (its option is not modelled).
fn horse_location(server: &beichen_state::ServerState, v: &NonPlayerEntity, passenger: i32, level: LevelId) -> DismountTarget {
    let width = v.kind.dims().0;
    let passenger_w = passenger_width(server, passenger);
    for side in [90.0_f32, -90.0] {
        let dir = escape_vector(width, passenger_w, v.y_rot + side);
        if let Some(t) = horse_location_in_direction(server, v, passenger, level, dir) {
            return t;
        }
    }
    DismountTarget::at(v.feet_pos())
}

/// `AbstractHorse.getDismountLocationInDirection` (`AbstractHorse`): for each dismount pose, scan
/// the column at the target from the box bottom up to `maxY + 0.75`, taking the first floor with room.
fn horse_location_in_direction(
    server: &beichen_state::ServerState,
    v: &NonPlayerEntity,
    passenger: i32,
    level: LevelId,
    dir: Vec3,
) -> Option<DismountTarget> {
    let aabb = vehicle_shared::entity_aabb_of(v.kind, v.pos);
    let feet = v.feet_pos();
    let target_x = feet.x + dir.x;
    let target_z = feet.z + dir.z;
    let (bx, bz) = (target_x.floor() as i32, target_z.floor() as i32);
    let limit = aabb.max_y + 0.75;
    let is_player = server.players().players.contains_key(&passenger);
    for (pose_id, pw, ph) in dismount_poses(server, passenger, is_player) {
        let mut by = aabb.min_y.floor() as i32;
        loop {
            let floor = block_floor_height(server, level, BlockPos::new(bx, by, bz));
            if by as f64 + floor > limit {
                break;
            }
            if is_block_floor_valid(floor) {
                let location = Vec3::new(target_x, by as f64 + floor, target_z);
                let box_ = Aabb::new(-pw / 2.0, 0.0, -pw / 2.0, pw / 2.0, ph, pw / 2.0).moved(location.x, location.y, location.z);
                if can_dismount_to(server, level, box_) {
                    return Some(DismountTarget { pos: location, pose: is_player.then_some(pose_id) });
                }
            }
            by += 1;
            if (by as f64) >= limit {
                break;
            }
        }
    }
    None
}

/// `Strider.getDismountLocationForPassenger` (`Strider`): the blocks the five escape directions
/// (yRot, ±22.5°, ±45°) reach are scanned from the box top down to half a block under the feet, lava skipped;
/// the first block floor with room for one of the passenger's poses is the exit. Otherwise the top centre.
fn strider_location(server: &beichen_state::ServerState, v: &NonPlayerEntity, passenger: i32, level: LevelId) -> DismountTarget {
    let aabb = vehicle_shared::entity_aabb_of(v.kind, v.pos);
    let width = v.kind.dims().0;
    let passenger_w = passenger_width(server, passenger);
    let yaw = passenger_y_rot(server, passenger);
    let feet = v.feet_pos();
    let top = aabb.max_y;
    let bottom = aabb.min_y - 0.5;
    // `for (double y = colliderTop; y > colliderBottom; y--)`: the rows scanned per direction.
    let mut rows = 0_i32;
    let mut y = top;
    while y > bottom {
        rows += 1;
        y -= 1.0;
    }
    // The `LinkedHashSet` of `targetBlockPositions`: first insertion order, no repeats.
    let mut candidates: Vec<BlockPos> = Vec::new();
    for offset in [0.0_f32, -22.5, 22.5, -45.0, 45.0] {
        let dir = escape_vector(width, passenger_w, yaw + offset);
        let (bx, bz) = ((feet.x + dir.x).floor() as i32, (feet.z + dir.z).floor() as i32);
        let top_block = top.floor() as i32;
        for row in 0..rows {
            let pos = BlockPos::new(bx, top_block - row, bz);
            if !candidates.contains(&pos) {
                candidates.push(pos);
            }
        }
    }
    let is_player = server.players().players.contains_key(&passenger);
    for pos in candidates {
        if mc_physics::fluid::is_lava_state(server.level(level).world.block_state(pos)) {
            continue;
        }
        let floor = block_floor_height(server, level, pos);
        if !is_block_floor_valid(floor) {
            continue;
        }
        let location = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + floor, pos.z as f64 + 0.5);
        for (pose_id, pw, ph) in dismount_poses(server, passenger, is_player) {
            let box_ = Aabb::new(-pw / 2.0, 0.0, -pw / 2.0, pw / 2.0, ph, pw / 2.0).moved(location.x, location.y, location.z);
            if can_dismount_to(server, level, box_) {
                return DismountTarget { pos: location, pose: is_player.then_some(pose_id) };
            }
        }
    }
    DismountTarget::at(base_location(v))
}

/// `AbstractMinecart.getDismountLocationForPassenger`
/// (`AbstractMinecart`) with the pose height table
/// `POSE_DISMOUNT_HEIGHTS`: STANDING/CROUCHING `(0, 1, -1)`,
/// SWIMMING `(0, 1)`.
fn vehicle_offsets_search(
    server: &beichen_state::ServerState,
    v: &NonPlayerEntity,
    passenger: i32,
    level: LevelId,
    forward: Dir2,
) -> Option<DismountTarget> {
    if forward == (0, 1) || forward == (0, -1) || forward == (1, 0) || forward == (-1, 0) {
        // Forward is not vertical — the Axis.Y early-out never triggers in
        // the ported horizontal directions.
    }
    let bp = BlockPos::new(
        v.feet_pos().x.floor() as i32,
        v.feet_pos().y.floor() as i32,
        v.feet_pos().z.floor() as i32,
    );
    let offsets = offsets_for_direction(forward);
    let is_player = server.players().players.contains_key(&passenger);
    // `pose` id, width, height and the `POSE_DISMOUNT_HEIGHTS` y-offsets
    // (`AbstractMinecart`): STANDING/CROUCHING (0, 1, -1),
    // SWIMMING (0, 1).
    let poses: Vec<(i32, f64, f64, &'static [i32])> = if is_player {
        vec![
            (pose::STANDING, 0.6, 1.8, &[0, 1, -1]),
            (pose::CROUCHING, 0.6, 1.5, &[0, 1, -1]),
            (pose::SWIMMING, 0.6, 0.6, &[0, 1]),
        ]
    } else {
        let (w, h) = passenger_dims(server, passenger);
        vec![(pose::STANDING, w, h, &[0, 1, -1])]
    };
    for (pose_id, pw, ph, heights) in poses {
        let reach = pw.min(1.0) / 2.0;
        for &oy in heights {
            for (ox, oz) in offsets {
                let target = BlockPos::new(bp.x + ox, bp.y + oy, bp.z + oz);
                let floor = block_floor_height(server, level, target);
                if !is_block_floor_valid(floor) {
                    continue;
                }
                let location = Vec3::new(
                    target.x as f64 + 0.5,
                    target.y as f64 + floor,
                    target.z as f64 + 0.5,
                );
                let box_ = Aabb::new(-reach, 0.0, -reach, reach, ph, reach)
                    .moved(location.x, location.y, location.z);
                if can_dismount_to(server, level, box_) {
                    // `passenger.setPose(dismountPose)` (`AbstractMinecart`).
                    return Some(DismountTarget { pos: location, pose: is_player.then_some(pose_id) });
                }
            }
        }
    }
    None
}
