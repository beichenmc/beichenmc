//! Boat physics + behavior — port of `AbstractBoat.tick` / `floatBoat` /
//! `controlBoat` / status detection and `AbstractChestBoat`'s container half.
//!
//! Vanilla anchors (26.3 `AbstractBoat`): the bubble-column path,
//! `getControllingPassenger`, `canAddPassenger` and `interact` cite 26.3 lines:
//! - (`onAboveBubbleColumn`), (`tick`),
//!   (`tickBubbleColumn`), (`handleEntityEvent`/`handleBubbleColumnEffect`),
//!    (`getWaterLevelAbove`), (`getGroundFriction`),
//!    (`checkInWater`), (`isUnderwater`),
//!   (`floatBoat`), (`controlBoat`), (`positionRider`),
//!    (`clampRotation`/`onPassengerTurned`), (`interact`),
//!    (`checkFallDamage`), (`canAddPassenger`),
//!    (`getControllingPassenger`).
//! - `VehicleEntity` (`hurtServer`), (`destroy`), and
//!   `AbstractChestBoat` (`destroy`) for the destroy and hurt paths.

use crate::host::WorldOps as _;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::LevelAccess as _;
use mc_data::math::{Aabb, Vec3};
use mc_physics::{AabbExt, BlockGetter};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};

use beichen_player::entity::store::{EntData, PhysicsWorld};
use beichen_player::entity::vehicle::BoatStatus;
use crate::entities;
use crate::passengers;
use crate::vehicle as vehicle_shared;
use beichen_state::misc_state::SoundSource;

/// `AbstractBoat.TIME_TO_EJECT` (`AbstractBoat`).
const TIME_TO_EJECT: f32 = 60.0;
/// `AbstractBoat.PADDLE_SPEED`.
const PADDLE_SPEED: f32 = 0.392_699_1;
/// `AbstractBoat.PADDLE_SOUND_TIME`.
const PADDLE_SOUND_TIME: f32 = 0.785_398_185_253_143_3;
/// `AbstractBoat.BUBBLE_TIME`.
const BUBBLE_TIME: i32 = 60;
/// `AbstractBoat.getDefaultGravity`.
const BOAT_GRAVITY: f64 = 0.04;
/// `AbstractBoat.floatBoat` buoyancy scale.
const GRAVITY_BUOYANCY_RATIO: f64 = 0.04 / 0.65;

/// One boat tick — `AbstractBoat.tick` (`AbstractBoat`).
pub fn tick_boat(server: &mut beichen_state::ServerState, eid: i32) {
    // `AbstractBoat.tick` → `super.tick()` → `Entity.baseTick` → `updateFluidInteraction`
    // (`Entity`), before `floatBoat`; boats keep the default
    // `isPushedByFluid` (`AbstractBoat` has no override).
    crate::fluid_push::apply_store(server, eid);
    // --- status transition + out-of-control counter -----------------------
    {
        let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
        let getter = PhysicsWorld { world };
        let aabb = vehicle_shared::entity_aabb_of(e.kind, e.pos);
        let EntData::Boat(boat) = &mut e.data else { return };
        boat.old_status = boat.status;
        boat.status = match is_underwater(&getter, aabb) {
            Some(status) => {
                // `this.waterLevel = this.getBoundingBox().maxY`.
                boat.water_level = aabb.max_y;
                status
            }
            None => {
                let (in_water, level) = check_in_water(&getter, aabb);
                boat.water_level = level;
                if in_water {
                    BoatStatus::InWater
                } else {
                    let friction = get_ground_friction(&getter, aabb);
                    if friction > 0.0 {
                        boat.land_friction = friction;
                        BoatStatus::OnLand
                    } else {
                        BoatStatus::InAir
                    }
                }
            }
        };
        if matches!(
            boat.status,
            BoatStatus::UnderWater | BoatStatus::UnderFlowingWater
        ) {
            boat.out_of_control_ticks += 1.0;
        } else {
            boat.out_of_control_ticks = 0.0;
        }
    }
    // `if (!level.isClientSide() && outOfControlTicks >= 60.0F) ejectPassengers()`
    // — and clearing the synced paddle flags when no player drives
    // (`AbstractBoat`).
    let (eject, clear_paddles) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Boat(boat) = &e.data else { return };
        let first_is_player = boat_controlling_passenger(server, eid).is_some();
        (
            boat.out_of_control_ticks >= TIME_TO_EJECT,
            !first_is_player,
        )
    };
    if eject {
        passengers::eject_passengers(server, eid);
    }
    if clear_paddles {
        set_paddle_state(server, eid, false, false);
    }

    // --- hurt / damage countdown (`AbstractBoat`) ------------
    {
        let (hurt, damage) = {
            let Some(e) = server.entity_of_mut(eid) else { return };
            let EntData::Boat(boat) = &mut e.data else { return };
            let mut hurt = None;
            let mut damage = None;
            if boat.hurt_time > 0 {
                boat.hurt_time -= 1;
                hurt = Some(boat.hurt_time);
            }
            if boat.damage > 0.0 {
                boat.damage -= 1.0;
                damage = Some(boat.damage);
            }
            (hurt, damage)
        };
        if let Some(e) = server.entity_of_mut(eid) {
            if let Some(h) = hurt {
                e.push_meta(EntityDataItem::new(8, EntityDataValue::Int(h)));
            }
            if let Some(d) = damage {
                e.push_meta(EntityDataItem::new(10, EntityDataValue::Float(d)));
            }
        }
    }

    // --- floatBoat + move, authoritative boats only (`AbstractBoat`) ---
    // The vanilla order is super.tick() (fire/lava/below-world) first; the
    // port runs `entity_base_tick` after the move with a zeroed movement so
    // it neither accumulates nor resets the boat's own fall distance
    // (`checkFallDamage` below owns that).
    if boat_controlling_passenger(server, eid).is_none() {
        let applied = float_and_move(server, eid);

        // `AbstractBoat.checkFallDamage` (`AbstractBoat`): `lastYd = delta.y`
        // always; the ground reset and non-water-below descent only when not riding.
        {
            let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
            let getter = PhysicsWorld { world };
            let EntData::Boat(boat) = &mut e.data else { return };
            boat.last_yd = e.vel.y;
            let below = mc_data::math::BlockPos::new(
                e.pos.x.floor() as i32,
                e.pos.y.floor() as i32 - 1,
                e.pos.z.floor() as i32,
            );
            let below_water = vehicle_shared::is_water(getter.block_state(below));
            let ya = applied.y;
            // `if (!this.isPassenger())` (`AbstractBoat`).
            if e.vehicle.is_none() {
                if e.on_ground {
                    e.fall_distance = 0.0;
                } else {
                    // `if (!isInWater() && ya < 0) fallDistance -= (float)ya` (`Entity`), through the rules path.
                    e.fall_distance = mc_rules::fall::accumulate_fall_distance(e.fall_distance, ya, below_water);
                }
            }
        }

        // `Entity.move` → `restituteMovementAfterCollisions` (`Entity`), after `checkFallDamage` has read the
        // pre-move `deltaMovement` above (`lastYd`).
        restitute_boat(server, eid, applied);
    } else if let Some(e) = server.entity_of_mut(eid) {
        // Not locally authoritative (`AbstractBoat`): no physics
        // here. A player-driven boat's motion arrives with the driver's
        // move-vehicle claim.
        e.vel = Vec3::ZERO;
        if let EntData::Boat(boat) = &mut e.data {
            boat.delta_rotation = 0.0;
            if e.vehicle.is_none()
                && (e.on_ground
                    || matches!(
                        boat.status,
                        BoatStatus::InWater | BoatStatus::UnderWater | BoatStatus::UnderFlowingWater
                    ))
            {
                e.fall_distance = 0.0;
            }
        }
    }
    // `Entity.baseTick` fire/lava/cactus half, with the fall-distance side
    // disabled (handled above).
    entities::entity_base_tick(
        server,
        eid,
        &mc_physics::StepResult {
            rest_skip: false,
            applied: Vec3::ZERO,
            flags: mc_physics::CollisionFlags::default(),
            on_ground: false,
            block_hit: None,
            stuck_in_ground: false,
        },
    );
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `Entity.applyEffectsFromBlocks`'s `stepOn` (`Entity`): a grounded boat runs the supporting
    // block's `stepOn`; a player at the helm is the shrieker's `tryGetPlayer` (`SculkShriekerBlockEntity`).
    vehicle_shared::vehicle_step_on(server, eid);

    // --- bubble column + paddle animation (`AbstractBoat`) ---
    tick_bubble_column(server, eid);
    tick_paddles(server, eid);

    // --- boarding / pushing (`AbstractBoat`) -----------------
    push_and_board(server, eid);
}

/// `AbstractBoat.floatBoat` + `this.move(MoverType.SELF, delta)`
/// (`AbstractBoat`). Returns the applied movement.
fn float_and_move(server: &mut beichen_state::ServerState, eid: i32) -> Vec3 {
    // Read the player-controlled flag before the split borrow below.
    let controlling_is_player = boat_controlling_passenger(server, eid).is_some();
    let Some((world, e)) = server.entity_and_world_mut(eid) else {
        return Vec3::ZERO;
    };
    let getter = PhysicsWorld { world };
    let aabb = vehicle_shared::entity_aabb_of(e.kind, e.pos);
    let height = e.kind.dims().1 as f64;
    // `e.pos` is the physics CENTER; `floatBoat` reads `getY()` (feet) —
    // `AbstractBoat`. All level/buoyancy math uses `feet`.
    let feet = e.pos.y - height / 2.0;
    let EntData::Boat(boat) = &mut e.data else {
        return Vec3::ZERO;
    };
    // --- floatBoat ---
    let mut vspeed = -BOAT_GRAVITY;
    let mut buoyancy = 0.0f64;
    // `floatBoat`'s `invFriction` (`AbstractBoat`) — every
    // status branch assigns it before use; the default is a placeholder.
    let inv_friction: f32;
    if boat.old_status == BoatStatus::InAir
        && boat.status != BoatStatus::InAir
        && boat.status != BoatStatus::OnLand
    {
        boat.water_level = feet + 1.0;
        // `getWaterLevelAbove() - getBbHeight() + 0.101`: the float level and the float height.
        let target_y = (water_level_above(&getter, aabb, boat.last_yd) as f32 - height as f32) as f64 + 0.101;
        let moved = aabb.moved(0.0, target_y - feet, 0.0);
        if !mc_physics::box_collides(moved, &getter, &[], None) {
            e.pos = Vec3::new(e.pos.x, target_y + height / 2.0, e.pos.z);
            e.vel = Vec3::new(e.vel.x, 0.0, e.vel.z);
            boat.last_yd = 0.0;
        }
        boat.status = BoatStatus::InWater;
    } else {
        match boat.status {
            BoatStatus::InWater => {
                buoyancy = (boat.water_level - feet) / height;
                inv_friction = 0.9;
            }
            BoatStatus::UnderFlowingWater => {
                vspeed = -7.0e-4;
                inv_friction = 0.9;
            }
            BoatStatus::UnderWater => {
                buoyancy = 0.009_999_999_776_482_582;
                inv_friction = 0.45;
            }
            BoatStatus::InAir => {
                inv_friction = 0.9;
            }
            BoatStatus::OnLand => {
                inv_friction = boat.land_friction;
                if controlling_is_player {
                    boat.land_friction /= 2.0;
                }
            }
        }
        let m = e.vel;
        let f = inv_friction as f64;
        e.vel = Vec3::new(m.x * f, m.y + vspeed, m.z * f);
        boat.delta_rotation *= inv_friction;
        if buoyancy > 0.0 {
            let dm = e.vel;
            e.vel = Vec3::new(
                dm.x,
                (dm.y + buoyancy * GRAVITY_BUOYANCY_RATIO) * 0.75,
                dm.z,
            );
        }
    }
    // --- `this.move(MoverType.SELF, getDeltaMovement())` ---
    let aabb = vehicle_shared::entity_aabb_of(e.kind, e.pos);
    let ctx = mc_physics::EntityCtx::moving(e.pos.y - height / 2.0, false);
    let (movement, flags) = mc_physics::collide(aabb, e.vel, 0.0, e.on_ground, &getter, &[], Some(ctx));
    if mc_physics::kinematics::should_apply_movement(e.vel, movement) {
        e.pos = Vec3::new(e.pos.x + movement.x, e.pos.y + movement.y, e.pos.z + movement.z);
    }
    e.on_ground = flags.on_ground;
    movement
}

/// `Entity.move`'s velocity restitution for the boat's own move (`Entity`). `AbstractBoat.tick` moves with
/// `getDeltaMovement()`, so the move's delta is the velocity it starts with (`e.vel`, unchanged by `checkFallDamage`); the
/// boat's gravity is `AbstractBoat.getDefaultGravity` (0.04) and its air drag `AbstractBoat.getAirDrag` (1.0).
fn restitute_boat(server: &mut beichen_state::ServerState, eid: i32, clipped: Vec3) {
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let getter = PhysicsWorld { world };
    let height = e.kind.dims().1 as f64;
    let feet = Vec3::new(e.pos.x, e.pos.y - height / 2.0, e.pos.z);
    let vel = e.vel;
    e.vel = vehicle_shared::restitute_after_vehicle_move(&getter, feet, vel, vel, clipped, BOAT_GRAVITY, 1.0);
}

/// `AbstractBoat.setPaddleState` (`AbstractBoat`) — writes the
/// synched pair and queues the diff.
pub fn set_paddle_state(server: &mut beichen_state::ServerState, eid: i32, left: bool, right: bool) {
    let (left_changed, right_changed) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Boat(boat) = &mut e.data else { return };
        let lc = boat.paddle_left != left;
        let rc = boat.paddle_right != right;
        if lc {
            boat.paddle_left = left;
        }
        if rc {
            boat.paddle_right = right;
        }
        (lc, rc)
    };
    if let Some(e) = server.entity_of_mut(eid) {
        if left_changed {
            e.push_meta(EntityDataItem::new(11, EntityDataValue::Boolean(left)));
        }
        if right_changed {
            e.push_meta(EntityDataItem::new(12, EntityDataValue::Boolean(right)));
        }
    }
}

/// `ServerboundPaddleBoat` → `boat.setPaddleState(left, right)`
/// (`ServerGamePacketListenerImpl`).
pub fn handle_paddle_boat(server: &mut beichen_state::ServerState, player_id: i32, left: bool, right: bool) {
    let Some(vehicle) = vehicle_shared::controlled_vehicle(server, player_id) else {
        return;
    };
    if server
        .entity_of(vehicle)
        .map(|e| e.kind.is_boat())
        .unwrap_or(false)
    {
        set_paddle_state(server, vehicle, left, right);
    }
}

/// `AbstractBoat.onAboveBubbleColumn` (`AbstractBoat`): arm the
/// server-side bubble countdown. `isAboveBubbleColumn = true`, remember the
/// column's direction, and start `bubbleTime = 60` when it is idle;
/// `tickBubbleColumn` turns the countdown into the launch: a -0.7 shove after
/// `ejectPassengers` for a drag-down column, else a 0.6 lift. Entity event 71/72
/// tells the clients to apply the same change (`AbstractBoat`).
///
/// The splash half: the sound and particle are client-local and empty on the server; the
/// `SPLASH` game event is posted below when the not-under-water draw hits.
pub fn on_above_bubble_column(server: &mut beichen_state::ServerState, eid: i32, drag_down: bool) {
    let (under_water, level, pos) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Boat(boat) = &mut e.data else { return };
        boat.above_bubble_column = true;
        boat.bubble_column_down = drag_down;
        let under_water = matches!(boat.status, BoatStatus::UnderWater | BoatStatus::UnderFlowingWater);
        if boat.bubble_time == 0 {
            boat.bubble_time = BUBBLE_TIME;
            // `setBubbleTime(60)` writes `DATA_ID_BUBBLE_TIME` (13, INT).
            e.push_meta(EntityDataItem::new(13, EntityDataValue::Int(BUBBLE_TIME)));
        }
        (under_water, e.level, e.feet_pos())
    };
    // `if (!this.isUnderWater() && this.random.nextInt(100) == 0)` (`AbstractBoat`). The splash
    // sound and particle are `playLocalSound`/`addParticle`, empty on the server (`Level`);
    // the server half is `gameEvent(GameEvent.SPLASH, getControllingPassenger())` at the boat's
    // position. The random draw happens only when not under water (short-circuit `&&`).
    if under_water || server.game_rng().next_int(100) != 0 {
        return;
    }
    let source = boat_controlling_passenger(server, eid);
    server.level_ctx(level).game_event(GameEvent::SPLASH, pos, GameEventCtx::of_source(source));
}

/// `AbstractBoat.tickBubbleColumn` server half (`AbstractBoat`, 26.3). The column reaches
/// the boat through `BubbleColumnBlock.entityInside` (`entities.rs::bubble_column_entity_inside`), which
/// calls `on_above_bubble_column` on every tick the boat sits in a column and sets `isAboveBubbleColumn`
/// for that tick. With no column reported the timer clears, as vanilla's `if (!isAboveBubbleColumn)`
/// does (`AbstractBoat`).
fn tick_bubble_column(server: &mut beichen_state::ServerState, eid: i32) {
    // Decide the new timer first, then write it back (the push_meta call
    // needs `&mut e` again).
    let (old_bubble, new_bubble, fired) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Boat(boat) = &mut e.data else { return };
        let old_bubble = boat.bubble_time;
        let mut fired: Option<bool> = None;
        if !boat.above_bubble_column && boat.bubble_time != 0 {
            boat.bubble_time = 0;
        }
        if boat.bubble_time > 0 {
            boat.bubble_time -= 1;
            let diff = BUBBLE_TIME - boat.bubble_time - 1;
            if diff > 0 && boat.bubble_time == 0 {
                fired = Some(boat.bubble_column_down);
            }
            boat.above_bubble_column = false;
        }
        (old_bubble, boat.bubble_time, fired)
    };
    if let Some(drag_down) = fired {
        if drag_down {
            // `ejectPassengers()` runs before the drag-down event.
            passengers::eject_passengers(server, eid);
        }
        // `level().broadcastEntityEvent(this, drag_down ? 71 : 72)`.
        entities::broadcast_entity_event(server, eid, if drag_down { 71 } else { 72 });
        // `handleBubbleColumnEffect` runs on the server only while
        // `canSimulateMovement()`. A player-driven boat is client-authoritative,
        // so its driver applies the same change from the entity event.
        if boat_controlling_passenger(server, eid).is_none()
            && let Some(e) = server.entity_of_mut(eid)
        {
            let m = e.vel;
            e.vel = if drag_down {
                Vec3::new(m.x, m.y - 0.7, m.z)
            } else {
                Vec3::new(m.x, 0.6, m.z)
            };
        }
    }
    // `setBubbleTime` writes the synched value only on change: `SynchedEntityData.set` marks it dirty
    // only when the value differs.
    if new_bubble != old_bubble
        && let Some(e) = server.entity_of_mut(eid)
    {
        e.push_meta(EntityDataItem::new(13, EntityDataValue::Int(new_bubble)));
    }
}

/// `AbstractBoat.tick` paddle sound + animation block
/// (`AbstractBoat`).
fn tick_paddles(server: &mut beichen_state::ServerState, eid: i32) {
    let (sound, positions, left, right, y_rot, pos) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Boat(boat) = &e.data else { return };
        let status = boat.status;
        let sound = match status {
            BoatStatus::InWater | BoatStatus::UnderWater | BoatStatus::UnderFlowingWater => {
                Some("minecraft:entity.boat.paddle_water")
            }
            BoatStatus::OnLand => Some("minecraft:entity.boat.paddle_land"),
            BoatStatus::InAir => None,
        };
        (
            sound,
            boat.paddle_positions,
            boat.paddle_left,
            boat.paddle_right,
            e.y_rot,
            e.pos,
        )
    };
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
    // `getPaddleState(i)` gates on a controlling passenger existing
    // (`AbstractBoat`).
    let controlling = boat_controlling_passenger(server, eid).is_some();
    let mut updated = positions;
    for i in 0..2usize {
        let pressed = (if i == 1 { right } else { left }) && controlling;
        if pressed {
            if !silent
                && updated[i] % std::f32::consts::TAU <= PADDLE_SOUND_TIME
                && (updated[i] + PADDLE_SPEED) % std::f32::consts::TAU >= PADDLE_SOUND_TIME
                && let Some(sound) = sound
            {
                // `getViewVector(1.0F)` = `calculateViewVector(xRot, yRot)` (`AbstractBoat`).
                let x_rot = server.entity_of(eid).map(|e| e.x_rot).unwrap_or(0.0);
                let view = mc_rules::projectile::calculate_view_vector(x_rot, y_rot);
                let (vx, vz) = (view.x, view.z);
                let (dx, dz) = if i == 1 { (-vz, vx) } else { (vz, -vx) };
                let mut rng = server.game_rng();
                entities::broadcast_sound(
                    server,
                    server.entity_level(eid),
                    sound,
                    Vec3::new(pos.x + dx, pos.y, pos.z + dz),
                    SoundSource::Neutral,
                    1.0,
                    0.8 + 0.4 * rng.next_f32(),
                );
            }
            updated[i] += PADDLE_SPEED;
        } else {
            updated[i] = 0.0;
        }
    }
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Boat(boat) = &mut e.data
    {
        boat.paddle_positions = updated;
    }
}

/// `AbstractBoat.tick` tail: push away / board nearby pushable entities
/// (`AbstractBoat`).
fn push_and_board(server: &mut beichen_state::ServerState, eid: i32) {
    let (box_, boat_box, max_passengers) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Boat(boat) = &e.data else { return };
        let boat_box = vehicle_shared::entity_aabb_of(e.kind, e.pos);
        (
            boat_box.inflated(
                0.200_000_002_980_232_24,
                -0.009_999_999_776_482_582,
                0.200_000_002_980_232_24,
            ),
            boat_box,
            boat.max_passengers(),
        )
    };
    // `!(getControllingPassenger() instanceof Player)` (`AbstractBoat`).
    let add_new_passengers = boat_controlling_passenger(server, eid).is_none();

    // Candidates: the store entities in the inflated box's broad-phase cells plus players (excluding the vehicle
    // itself) intersecting the inflated box. The candidates are sorted by eid below, so the cell order is harmless.
    let level = server.entity_level(eid);
    let mut candidates: Vec<i32> = Vec::new();
    for other in vehicle_shared::nearby_store_eids(server, level, box_) {
        let Some(e) = server.level(level).entities.get(other) else {
            continue;
        };
        if e.eid == eid || e.removed {
            continue;
        }
        let b = crate::piston_entities::store_box(e);
        if intersects(&b, &box_) {
            candidates.push(e.eid);
        }
    }
    for (&pid, p) in server.players().players.iter() {
        if pid == eid || p.level != level {
            continue;
        }
        let b = beichen_player::movement::player_box(p.pose, p.pos);
        if intersects(&b, &box_) {
            candidates.push(pid);
        }
    }
    candidates.sort_unstable();

    for other in candidates {
        // `if (!entity.hasPassenger(this))` — nothing rides the candidate.
        if passengers::vehicle_of(server, other) == Some(eid) {
            continue;
        }
        let has_this_as_passenger = server
            .entity_of(other)
            .map(|e| e.passengers.contains(&eid))
            .unwrap_or(false);
        if has_this_as_passenger {
            continue;
        }
        // `EntitySelector.pushableBy`: `NO_SPECTATORS` and `Entity.isPushable`.
        // Spectators, dead or climbing players and non-pushable entities (items,
        // arrows, orbs, …) are not candidates: they neither board nor shove the
        // boat. Without this filter a spectator/item in the inflated box pushed
        // the boat away every tick.
        if !vehicle_shared::is_pushable(server, other) {
            continue;
        }
        let (other_box, is_passenger, living, itype) = match server.entity_of(other) {
            Some(oe) => (
                crate::piston_entities::store_box(oe),
                oe.vehicle.is_some(),
                oe.kind.is_mob(),
                Some(oe.kind),
            ),
            None => {
                let Some(p) = server.players().players.get(&other) else { continue };
                (
                    beichen_player::movement::player_box(p.pose, p.pos),
                    p.vehicle.is_some(),
                    true,
                    None,
                )
            }
        };
        let seats_full = server
            .entity_of(eid)
            .map(|v| v.passengers.len() >= max_passengers)
            .unwrap_or(true);
        let boat_width = boat_box.max_x - boat_box.min_x;
        let enough_space = (other_box.max_x - other_box.min_x) < boat_width;
        // `!entity.is(EntityTypeTags.CANNOT_BE_PUSHED_ONTO_BOATS)` (`AbstractBoat`): a player is
        // `EntityType.PLAYER`, which the 26.3 tag lists, so a player who walks into a boat pushes it and is never seated.
        let cannot_board = match itype {
            Some(kind) => vehicle_shared::cannot_be_pushed_onto_boats(kind),
            None => vehicle_shared::type_cannot_be_pushed_onto_boats("minecraft:player"),
        };
        if add_new_passengers && !seats_full && !is_passenger && enough_space && living && !cannot_board
        {
            passengers::mount(server, other, eid);
        } else {
            // `AbstractBoat.push(Entity)`: another boat is pushed when it is
            // below this boat's top; any other entity (players included) only
            // when its feet are at or below this boat's feet. Pushing a player
            // standing on/above the hull is what glitched them sideways.
            let other_is_boat = server
                .entity_of(other)
                .is_some_and(|e| matches!(e.data, EntData::Boat(_)));
            let may_push = if other_is_boat {
                other_box.min_y < boat_box.max_y
            } else {
                other_box.min_y <= boat_box.min_y
            };
            if may_push {
                vehicle_shared::push_pair(server, eid, other);
            }
        }
    }
}

/// `AbstractBoat.getControllingPassenger` (`AbstractBoat`): the
/// first passenger, only when it is a `Player`. Any other rider leaves the boat
/// without a driver.
fn boat_controlling_passenger(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let first = server.entity_of(eid)?.passengers.first().copied()?;
    server.players().players.contains_key(&first).then_some(first)
}

fn intersects(a: &Aabb, b: &Aabb) -> bool {
    a.max_x > b.min_x && a.min_x < b.max_x && a.max_y > b.min_y && a.min_y < b.max_y && a.max_z > b.min_z && a.min_z < b.max_z
}

// ---------------------------------------------------------------------------
// Water / ground queries
// ---------------------------------------------------------------------------

/// `AbstractBoat.isUnderwater` (`AbstractBoat`): any water cell
/// whose top is above `aabb.maxY + 0.001`; a non-source cell selects
/// UNDER_FLOWING_WATER.
fn is_underwater<G: mc_physics::BlockGetter>(getter: &G, aabb: Aabb) -> Option<BoatStatus> {
    let max_y = aabb.max_y + 0.001;
    let x0 = aabb.min_x.floor() as i32;
    let x1 = aabb.max_x.ceil() as i32;
    let y0 = aabb.max_y.floor() as i32;
    let y1 = max_y.ceil() as i32;
    let z0 = aabb.min_z.floor() as i32;
    let z1 = aabb.max_z.ceil() as i32;
    let mut under_water = false;
    for x in x0..x1 {
        for y in y0..y1 {
            for z in z0..z1 {
                let pos = mc_data::math::BlockPos::new(x, y, z);
                let state = getter.block_state(pos);
                if !vehicle_shared::is_water(state) {
                    continue;
                }
                // `maxY < pos.getY() + fluidState.getHeight(...)`: the sum is a float (AbstractBoat).
                let height = (y as f32 + getter.fluid_height_at(pos) as f32) as f64;
                if max_y < height {
                    if !state.physics().fluid_source {
                        return Some(BoatStatus::UnderFlowingWater);
                    }
                    under_water = true;
                }
            }
        }
    }
    under_water.then_some(BoatStatus::UnderWater)
}

/// `AbstractBoat.checkInWater` (`AbstractBoat`) → `(inWater,
/// waterLevel)`.
fn check_in_water<G: mc_physics::BlockGetter>(getter: &G, aabb: Aabb) -> (bool, f64) {
    let x0 = aabb.min_x.floor() as i32;
    let x1 = aabb.max_x.ceil() as i32;
    let y0 = aabb.min_y.floor() as i32;
    let y1 = (aabb.min_y + 0.001).ceil() as i32;
    let z0 = aabb.min_z.floor() as i32;
    let z1 = aabb.max_z.ceil() as i32;
    let mut in_water = false;
    let mut water_level = -f64::MAX;
    for x in x0..x1 {
        for y in y0..y1 {
            for z in z0..z1 {
                let pos = mc_data::math::BlockPos::new(x, y, z);
                let state = getter.block_state(pos);
                if !vehicle_shared::is_water(state) {
                    continue;
                }
                // `float height = y + fluidState.getHeight(...)` (AbstractBoat): a float sum.
                let height = (y as f32 + getter.fluid_height_at(pos) as f32) as f64;
                water_level = water_level.max(height);
                in_water |= aabb.min_y < height;
            }
        }
    }
    (in_water, water_level)
}

/// `AbstractBoat.getWaterLevelAbove` (`AbstractBoat`).
/// Returns the `float` of `AbstractBoat.getWaterLevelAbove` (`AbstractBoat`), widened.
fn water_level_above<G: mc_physics::BlockGetter>(getter: &G, aabb: Aabb, last_yd: f64) -> f64 {
    let min_x = aabb.min_x.floor() as i32;
    let max_x = aabb.max_x.ceil() as i32;
    let min_y = aabb.max_y.floor() as i32;
    let max_y = (aabb.max_y - last_yd).ceil() as i32;
    let min_z = aabb.min_z.floor() as i32;
    let max_z = aabb.max_z.ceil() as i32;
    'outer: for y in min_y..max_y {
        let mut block_height = 0.0f32;
        for x in min_x..max_x {
            for z in min_z..max_z {
                let pos = mc_data::math::BlockPos::new(x, y, z);
                let state = getter.block_state(pos);
                if vehicle_shared::is_water(state) {
                    block_height = block_height.max(getter.fluid_height_at(pos) as f32);
                }
                if block_height >= 1.0 {
                    continue 'outer;
                }
            }
        }
        if block_height < 1.0 {
            return (y as f32 + block_height) as f64;
        }
    }
    (max_y + 1) as f32 as f64
}

/// `AbstractBoat.getGroundFriction` (`AbstractBoat`): mean
/// friction of the non-lily-pad blocks whose collision shapes intersect the
/// 1e-3-thick slab under the boat box.
fn get_ground_friction<G: mc_physics::BlockGetter>(getter: &G, aabb: Aabb) -> f32 {
    let slab = Aabb::new(aabb.min_x, aabb.min_y - 0.001, aabb.min_z, aabb.max_x, aabb.min_y, aabb.max_z);
    let x0 = slab.min_x.floor() as i32 - 1;
    let x1 = slab.max_x.ceil() as i32 + 1;
    let y0 = slab.min_y.floor() as i32 - 1;
    let y1 = slab.max_y.ceil() as i32 + 1;
    let z0 = slab.min_z.floor() as i32 - 1;
    let z1 = slab.max_z.ceil() as i32 + 1;
    let mut friction = 0.0f32;
    let mut count = 0i32;
    for x in x0..x1 {
        for z in z0..z1 {
            let edges = i32::from(x == x0 || x == x1 - 1) + i32::from(z == z0 || z == z1 - 1);
            if edges == 2 {
                continue;
            }
            for y in y0..y1 {
                if edges <= 0 || (y != y0 && y != y1 - 1) {
                    let pos = mc_data::math::BlockPos::new(x, y, z);
                    let state = getter.block_state(pos);
                    if state.block().name() == "minecraft:lily_pad" {
                        continue;
                    }
                    let hit = state.collision_shape().iter().any(|s| {
                        let world = Aabb::new(
                            s.min_x + x as f64,
                            s.min_y + y as f64,
                            s.min_z + z as f64,
                            s.max_x + x as f64,
                            s.max_y + y as f64,
                            s.max_z + z as f64,
                        );
                        intersects(&world, &slab)
                    });
                    if hit {
                        friction += state.physics().friction;
                        count += 1;
                    }
                }
            }
        }
    }
    if count == 0 { 0.0 } else { friction / count as f32 }
}

// ---------------------------------------------------------------------------
// Damage / destruction
// ---------------------------------------------------------------------------

/// `VehicleEntity.hurtServer` (`VehicleEntity`) for boats.
/// Returns true when the hit was registered (`hurtServer` return).
pub fn hurt_boat(server: &mut beichen_state::ServerState, eid: i32, damage: f32, creative: bool) -> bool {
    // `if (this.isRemoved()) { return true; }` (`VehicleEntity`): a boat already
    // discarded this tick takes no hurt and drops nothing. The packet layer's discarded-target
    // gate (`combat::handle_attack`) already refuses a second `Attack`, but fire, lava, cactus and
    // explosions reach this entry directly from several entities in one tick.
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return true;
    }
    let (hurt_dir, hurt_time, new_damage) = {
        let Some(e) = server.entity_of_mut(eid) else { return true };
        let EntData::Boat(boat) = &mut e.data else { return true };
        boat.hurt_dir = -boat.hurt_dir;
        boat.hurt_time = 10;
        boat.damage += damage * 10.0;
        (boat.hurt_dir, boat.hurt_time, boat.damage)
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(9, EntityDataValue::Int(hurt_dir)));
        e.push_meta(EntityDataItem::new(8, EntityDataValue::Int(hurt_time)));
        e.push_meta(EntityDataItem::new(10, EntityDataValue::Float(new_damage)));
    }
    if creative {
        // `VehicleEntity.hurtServer` (`VehicleEntity`): a creative attacker `discard()`s the boat: no boat item
        // (no `destroy`), but `RemovalReason.DISCARDED.shouldDestroy()` is true (`Entity`), so
        // `AbstractChestBoat.remove` still runs `Containers.dropContents` (`AbstractChestBoat`).
        // `Entity.setRemoved` (`Entity`) sets the removal reason, then stops every rider.
        crate::chest_loot::unpack_entity_loot_table(server, eid, None);
        let spill = server.entity_of_mut(eid).and_then(|e| {
            let (pos, level) = (e.feet_pos(), e.level);
            match &mut e.data {
                EntData::Boat(boat) if boat.is_chest() => Some((std::mem::take(&mut boat.items), pos, level)),
                _ => None,
            }
        });
        if let Some((items, pos, level)) = spill {
            for stack in items {
                entities::drop_container_stack(server, level, pos, stack);
            }
        }
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        passengers::eject_passengers(server, eid);
        return true;
    }
    if new_damage > 40.0 {
        destroy_boat(server, eid, true);
    }
    true
}

/// `VehicleEntity.destroy` / `AbstractChestBoat.destroy`
/// (`VehicleEntity`, `AbstractChestBoat`): kill, drop
/// the boat item (+ custom name) and spill the container contents.
pub fn destroy_boat(server: &mut beichen_state::ServerState, eid: i32, drop: bool) {
    // `VehicleEntity.destroy` (`VehicleEntity`) is only ever reached from a `hurtServer`
    // that passed its `isRemoved` gate, and `kill` marks the entity removed before the
    // item and contents spawn — a boat can be destroyed once.
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return;
    }
    // `kill` → `AbstractChestBoat.remove` → `Containers.dropContents` (`AbstractChestBoat`): the pending
    // loot table rolls with no player first, `entity_drops` or not.
    let drops = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::ENTITY_DROPS);
    if drop {
        crate::chest_loot::unpack_entity_loot_table(server, eid, None);
    }
    let (item_name, items, pos, level) = {
        // `Containers.dropContents(level, this, this)` (`Containers`) iterates the
        // container's OWN stacks and `dropItemStack` empties each one in place
        // (`while (!itemStack.isEmpty()) itemStack.split(…)`, `Containers`), so a
        // destroyed chest vehicle has nothing left to spill. Take the vector instead of cloning
        // it: a second destroy then drops nothing.
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Boat(boat) = &mut e.data else { return };
        let items = if boat.is_chest() {
            std::mem::take(&mut boat.items)
        } else {
            Vec::new()
        };
        (
            boat.type_name().to_string(),
            items,
            e.feet_pos(),
            e.level,
        )
    };
    // `VehicleEntity.destroy` gates only the boat ITEM on `GameRules.ENTITY_DROPS` (`VehicleEntity`).
    if drop && drops && let Some(item) = mc_data::item::Item::from_name(&item_name) {
        // `VehicleEntity.destroy` → `spawnAtLocation(level, itemStack)` (`VehicleEntity`).
        let _ = entities::spawn_at_location_offset(
            server,
            eid,
            level,
            pos,
            0.0,
            mc_protocol::item::ItemStack {
                item,
                count: 1,
                patch: Default::default(),
            },
        );
    }
    // `kill` removes with `RemovalReason.KILLED`: `AbstractChestBoat.remove` runs `Containers.dropContents`
    // (`AbstractChestBoat`) whatever `entity_drops` says.
    if drop {
        for stack in items {
            entities::drop_container_stack(server, level, pos, stack);
        }
    }
    // `Entity.setRemoved` (`Entity`): the removal reason is set first, then every rider is stopped, so
    // each one takes the removed-vehicle exit (`LivingEntity.dismountVehicle`) and the client gets the cleared list.
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
    passengers::eject_passengers(server, eid);
}
