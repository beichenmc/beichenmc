//! Minecart physics + behavior — port of `AbstractMinecart` +
//! `OldMinecartBehavior` (26.3 default; `NewMinecartBehavior` is the
//! experimental `MINECART_IMPROVEMENTS` flag and is not ported).
//!
//! Vanilla anchors (26.3): `minecart/AbstractMinecart`,
//! `minecart/OldMinecartBehavior` (`tick`, `moveAlongTrack`,
//! `getPos`/`getPosOffs`, `pushAndPickupEntities`, speed/slowdown),
//! `minecart/Minecart` (interact/activate), `MinecartChest`,
//! `MinecartFurnace` (fuel push), `MinecartHopper`
//! (container only — no redstone/suction), `AbstractMinecartContainer`.
//!
//! All vanilla position math runs on FEET coordinates (`Entity.position()`);
//! the store keeps physics centers, so each entry/exit converts through
//! `feet_pos` / `+ half_y`.

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_worldgen::mth;
use mc_physics::{AabbExt, BlockGetter};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};

use beichen_player::entity::store::{EntData, PhysicsWorld};
use beichen_player::entity::vehicle::MinecartKind;
use crate::entities;
use crate::passengers;
use crate::vehicle as vehicle_shared;

/// `OldMinecartBehavior.MAX_SPEED_IN_WATER` (`OldMinecartBehavior`).
const MAX_SPEED_IN_WATER: f64 = 0.2;
/// `OldMinecartBehavior.MAX_SPEED_ON_LAND`.
const MAX_SPEED_ON_LAND: f64 = 0.4;
/// `AbstractMinecart.getAirDrag()` (`AbstractMinecart`): the
/// `getAirDrag()` override returns the FLOAT `0.95F`, so the effective
/// double multiplier is `0.949999988079071`, not `0.95` — a `5e-9` gap per
/// tick that compounds into a visibly different landing point.
const AIR_DRAG: f64 = 0.95f32 as f64;

/// Whether `eid` is a `spawner_minecart` (`MinecartSpawner`):
/// the tick loop gates the `BaseSpawner` driver on this.
pub fn is_spawner_cart(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    matches!(&e.data, EntData::Minecart(cart)
        if matches!(cart.kind, MinecartKind::Spawner))
}

/// `AbstractMinecart.EXITS` (`AbstractMinecart`) — per rail shape
/// `((x0,y0,z0), (x1,y1,z1))`.
fn exits(shape: &str) -> ((i32, i32, i32), (i32, i32, i32)) {
    match shape {
        "north_south" => ((0, 0, -1), (0, 0, 1)),
        "east_west" => ((-1, 0, 0), (1, 0, 0)),
        "ascending_east" => ((-1, -1, 0), (1, 0, 0)),
        "ascending_west" => ((-1, 0, 0), (1, -1, 0)),
        "ascending_north" => ((0, 0, -1), (0, -1, 1)),
        "ascending_south" => ((0, -1, -1), (0, 0, 1)),
        "south_east" => ((0, 0, 1), (1, 0, 0)),
        "south_west" => ((0, 0, 1), (-1, 0, 0)),
        "north_west" => ((0, 0, -1), (-1, 0, 0)),
        "north_east" => ((0, 0, -1), (1, 0, 0)),
        _ => ((0, 0, 0), (0, 0, 0)),
    }
}

/// `BaseRailBlock.isRail` — `BlockTags.RAILS`.
fn is_rail(state: BlockState) -> bool {
    state.is_in_tag("minecraft:rails")
}

/// Rail shape property of a rail state (`BaseRailBlock.getShapeProperty`).
fn rail_shape(state: BlockState) -> &'static str {
    state.property("shape").unwrap_or("north_south")
}

fn half_y_of(server: &beichen_state::ServerState, eid: i32) -> f64 {
    server
        .entity_of(eid)
        .map(|e| mc_physics::Kinematics::default_half_extents(e.kind.type_name()).y)
        .unwrap_or(0.35)
}

/// Vanilla feet position of the cart.
fn feet_of(server: &beichen_state::ServerState, eid: i32) -> Vec3 {
    server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default()
}

/// Write a vanilla feet position back into the store's center convention,
/// keeping `feet.y` itself authoritative beside the center
/// (`MinecartData::feet_y`) — the center alone cannot represent it across
/// a binade, and the next move must start from the exact feet value.
fn set_feet(server: &mut beichen_state::ServerState, eid: i32, feet: Vec3) {
    let half = half_y_of(server, eid);
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = Vec3::new(feet.x, feet.y + half, feet.z);
        if let Some(cart) = e.data.minecart_mut() {
            cart.feet_y = Some(feet.y);
        }
    }
}

/// `MoverType.SELF` move for a cart: collide + apply + onGround.
///
/// `Entity.collide` (`Entity`) folds the *entity* colliders in
/// with the block shapes — `level.getEntityCollisions(this, box.expandTowards
/// (movement))` (`EntityGetter`) yields one `Shapes.create(
/// entity.getBoundingBox())` per entity that `this.canCollideWith` selects,
/// so a cart riding into a stationary cart or a mob stops against its box
/// instead of passing through. `AbstractMinecart.canCollideWith`
/// (`AbstractMinecart`) is `AbstractBoat.canVehicleCollide`
/// (`AbstractBoat`): `entity.canBeCollidedWith(vehicle) ||
/// entity.isPushable()`, minus anything riding the same vehicle.
fn cart_move(server: &mut beichen_state::ServerState, eid: i32, delta: Vec3) -> (Vec3, bool) {
    let half = half_y_of(server, eid);
    let in_water = is_in_water(server, eid);
    let level = server.entity_level(eid);
    let (aabb, on_ground, old_feet_y) = match server.entity_of(eid) {
        Some(e) => (vehicle_shared::entity_aabb_of(e.kind, e.pos), e.on_ground, e.feet_pos().y),
        None => return (Vec3::ZERO, false),
    };
    let extra = if delta.x == 0.0 && delta.y == 0.0 && delta.z == 0.0 {
        Vec::new()
    } else {
        entity_colliders(server, level, eid, aabb.expanded_towards(delta.x, delta.y, delta.z))
    };
    let Some((world, e)) = server.entity_and_world_mut(eid) else {
        return (Vec3::ZERO, false);
    };
    let getter = PhysicsWorld { world };
    let ctx = mc_physics::EntityCtx::moving(old_feet_y, false);
    let (movement, flags) = mc_physics::collide(aabb, delta, 0.0, on_ground, &getter, &extra, Some(ctx));
    // `Entity.move` sets the feet position (`setPosRaw` from the moved box),
    // so the Y step is applied to the authoritative feet Y and the center
    // is re-derived from it; adding it to the center instead loses the low
    // bit when the center crosses a binade (feet 64.0 falling by 0.04 must
    // land on exactly 63.96, not on the center-derived neighbour). The
    // caller sees the actual feet delta (`new - old`): that is what
    // `checkFallDamage` accumulates vanilla-side.
    let mut applied_y = movement.y;
    if mc_physics::kinematics::should_apply_movement(delta, movement) {
        let new_feet_y = old_feet_y + movement.y;
        e.pos = Vec3::new(
            e.pos.x + movement.x,
            new_feet_y + half,
            e.pos.z + movement.z,
        );
        if let Some(cart) = e.data.minecart_mut() {
            cart.feet_y = Some(new_feet_y);
        }
        applied_y = new_feet_y - old_feet_y;
    }
    e.on_ground = flags.on_ground;
    // `Entity.move` → `restituteMovementAfterCollisions` (`Entity`): a blocked axis loses its velocity. The cart's
    // gravity is `getDefaultGravity` (`OldMinecartBehavior`: 0.005 in water, else 0.04), its air drag is `AbstractMinecart.getAirDrag`.
    let gravity = if e.no_gravity { 0.0 } else if in_water { 0.005 } else { 0.04 };
    e.vel = vehicle_shared::restitute_after_vehicle_move(&getter, e.feet_pos(), e.vel, delta, movement, gravity, AIR_DRAG);
    (Vec3::new(movement.x, applied_y, movement.z), flags.horizontal)
}

/// `EntityGetter.getEntityCollisions` (`EntityGetter`): the boxes
/// of every entity a cart can collide with inside `test_area` (inflated by
/// the vanilla `1.0E-7` slop).
///
/// Predicate: `EntitySelector.NO_SPECTATORS.and(source::canCollideWith)`
/// with `AbstractMinecart.canCollideWith` = `canVehicleCollide`
/// (`AbstractBoat`): the other entity's `canBeCollidedWith`
/// (false for everything but boats/carts — `Entity`) or its
/// `isPushable` (living mobs, boats, carts, players —
/// `LivingEntity`, `AbstractMinecart`), and
/// never one riding the same vehicle (`Entity.isPassengerOfSameVehicle`,
/// `Entity`).
fn entity_colliders(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    eid: i32,
    test_area: mc_data::math::Aabb,
) -> Vec<mc_data::math::Aabb> {
    use mc_physics::AabbExt;
    if test_area.size() < 1.0E-7 {
        return Vec::new();
    }
    let area = test_area.inflated(1.0E-7, 1.0E-7, 1.0E-7);
    let mut out = Vec::new();
    for other_eid in vehicle_shared::nearby_store_eids(server, level, area) {
        let Some(other) = server.level(level).entities.get(other_eid) else {
            continue;
        };
        if other.eid == eid || other.removed {
            continue;
        }
        let box_ = vehicle_shared::entity_aabb_of(other.kind, other.pos);
        if !box_.intersects(&area) {
            continue;
        }
        if !vehicle_shared::can_vehicle_collide(server, eid, other) {
            continue;
        }
        out.push(box_);
    }
    // Players live outside `entities`; they are pushable
    // (`Player extends LivingEntity`) and never ride the same vehicle as a
    // cart unless the cart *is* their seat, which `can_vehicle_collide`
    // filters.
    for (&pid, p) in server.players().players.iter() {
        if pid == eid || p.level != level {
            continue;
        }
        let box_ = mc_data::math::Aabb::new(
            p.pos.x - 0.3,
            p.pos.y,
            p.pos.z - 0.3,
            p.pos.x + 0.3,
            p.pos.y + 1.8,
            p.pos.z + 0.3,
        );
        if !box_.intersects(&area) {
            continue;
        }
        if p.vehicle == Some(eid) {
            continue;
        }
        out.push(box_);
    }
    out
}

/// `Entity.isInWater` for a store entity: its box against the water fluid.
pub fn is_in_water(server: &beichen_state::ServerState, eid: i32) -> bool {
    let level = server.entity_level(eid);
    let Some(e) = server.entity_of(eid) else {
        return false;
    };
    let world = &server.level(level).world;
    let getter = PhysicsWorld { world };
    mc_physics::fluid::is_in_water(vehicle_shared::entity_aabb_of(e.kind, e.pos), &getter)
}

/// `AbstractMinecart.tick`'s hurt/damage countdown (`AbstractMinecart`),
/// shared by every cart shape: `MinecartTNT` ticks through its fuse path but is an
/// `AbstractMinecart`, so its `DATA_ID_HURT`/`DATA_ID_DAMAGE` decay exactly the same way.
pub fn tick_cart_hurt(server: &mut beichen_state::ServerState, eid: i32) {
    let (hurt, damage) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let Some(cart) = e.data.minecart_mut() else { return };
        let mut hurt = None;
        let mut damage = None;
        if cart.hurt_time > 0 {
            cart.hurt_time -= 1;
            hurt = Some(cart.hurt_time);
        }
        if cart.damage > 0.0 {
            cart.damage -= 1.0;
            damage = Some(cart.damage);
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

/// One minecart tick — `AbstractMinecart.tick` (`AbstractMinecart`)
/// + `OldMinecartBehavior.tick` (`OldMinecartBehavior`).
pub fn tick_minecart(server: &mut beichen_state::ServerState, eid: i32) {
    // `Entity.tickCount++` (`Entity.commonTick`): the cart's own count, which the command block
    // cart's `ACTIVATION_DELAY` throttle reads (`MinecartCommandBlock`).
    if let Some(e) = server.entity_of_mut(eid) {
        e.bump_tick();
    }
    // `Entity.baseTick` → `updateFluidInteraction` (`Entity`) runs before
    // the minecart's own step; `AbstractMinecart` does not override `isPushedByFluid`.
    crate::fluid_push::apply_store(server, eid);
    // --- hurt/damage countdown (`AbstractMinecart`) -----------
    tick_cart_hurt(server, eid);

    // Per-kind prologue: `MinecartFurnace.tick` (`MinecartFurnace`).
    {
        let furnace = {
            let Some(e) = server.entity_of_mut(eid) else { return };
            let Some(cart) = e.data.minecart_mut() else { return };
            if cart.kind.is_furnace() {
                if cart.fuel > 0 {
                    cart.fuel -= 1;
                }
                if cart.fuel <= 0 {
                    cart.push_x = 0.0;
                    cart.push_z = 0.0;
                }
                Some(cart.fuel > 0)
            } else {
                None
            }
        };
        if let Some(has_fuel) = furnace
            && let Some(e) = server.entity_of_mut(eid)
        {
            e.push_meta(EntityDataItem::new(13, EntityDataValue::Boolean(has_fuel)));
        }
    }

    let start_feet = feet_of(server, eid);
    let start_y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);

    // --- `OldMinecartBehavior.tick` ---------------------------------------
    // `this.minecart.applyGravity()` — gravity is water-dependent
    // (`AbstractMinecart.getDefaultGravity`).
    let gravity = if is_in_water(server, eid) { 0.005 } else { 0.04 };
    if let Some(e) = server.entity_of_mut(eid) {
        let no_gravity = e.no_gravity;
        if !no_gravity {
            e.vel.y -= gravity;
        }
    }

    // `getCurrentBlockPosOrRailBelow` (old behavior: the block below when it
    // is a rail).
    let rail_bp = {
        let feet = feet_of(server, eid);
        let (x, y, z) = (feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
        let above = BlockPos::new(x, y - 1, z);
        let Some((world, _)) = server.entity_and_world_mut(eid) else { return };
        let getter = PhysicsWorld { world };
        if is_rail(getter.block_state(above)) {
            above
        } else {
            BlockPos::new(x, y, z)
        }
    };
    let (on_rails, shape, is_powered_rail, powered, activator) = {
        let Some((world, _)) = server.entity_and_world_mut(eid) else { return };
        let getter = PhysicsWorld { world };
        let state = getter.block_state(rail_bp);
        let on_rails = is_rail(state);
        // `powerTrack` is the powered rail's *lit* flag; `haltTrack` gates on
        // the block being a powered rail at all (`OldMinecartBehavior:
        // 105-110`) — a plain rail never halts the cart.
        let is_powered_rail = state.block().name() == "minecraft:powered_rail";
        let power = is_powered_rail
            && state.property("powered") == Some("true");
        // `if (state.is(Blocks.ACTIVATOR_RAIL)) activateMinecart(…, state.getValue(POWERED))`
        // (`OldMinecartBehavior`): the rail's lit flag rides along either way.
        let activator = (state.block().name() == "minecraft:activator_rail")
            .then(|| state.property("powered") == Some("true"));
        (
            on_rails,
            if on_rails { Some(rail_shape(state)) } else { None },
            is_powered_rail,
            power,
            activator,
        )
    };
    if let Some(e) = server.entity_of_mut(eid) {
        if let Some(cart) = e.data.minecart_mut() {
            cart.on_rails = on_rails;
        }
    }

    // `checkFallDamage` sees only `Entity.move`'s `movement.y` (`Entity`). The track move passes `y = 0` and the snap is
    // `setPos` (`OldMinecartBehavior`), so only the off-track move (`comeOffTrack`, `AbstractMinecart`)
    // descends.
    let (moved_y, horizontal_collision) = if on_rails {
        let horizontal = move_along_track(server, eid, rail_bp, shape.unwrap_or("north_south"), is_powered_rail, powered);
        if let Some(lit) = activator {
            activate_minecart(server, eid, lit);
        }
        (0.0, horizontal)
    } else {
        come_off_track(server, eid)
    };

    // Fire/lava/cactus/below-world (`Entity.baseTick` + the minecart's own
    // lava handling, `AbstractMinecart`). The cart's fall
    // distance is the shared `Entity` behaviour: accumulate the moved
    // descent, reset on landing.
    let on_ground = server.entity_of(eid).map(|e| e.on_ground).unwrap_or(false);
    entities::entity_base_tick(
        server,
        eid,
        &mc_physics::StepResult {
            rest_skip: false,
            applied: Vec3::new(0.0, moved_y, 0.0),
            flags: mc_physics::CollisionFlags {
                on_ground,
                ..Default::default()
            },
            on_ground,
            block_hit: None,
            stuck_in_ground: false,
        },
    );
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `if (this.isInLava()) { lavaIgnite(); lavaHurt(); fallDistance *= 0.5; }`
    let in_lava = {
        let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
        let getter = PhysicsWorld { world };
        let lava = mc_physics::fluid::is_in_lava(vehicle_shared::entity_aabb_of(e.kind, e.pos), &getter);
        if lava {
            e.fall_distance *= 0.5;
        }
        lava
    };
    let _ = in_lava;

    // --- orientation (`OldMinecartBehavior`) -------------------
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let feet = e.feet_pos();
        let x_diff = start_feet.x - feet.x;
        let z_diff = start_feet.z - feet.z;
        let mut y_rot = e.y_rot;
        let flipped = e.data.minecart().is_some_and(|cart| cart.flipped);
        if x_diff * x_diff + z_diff * z_diff > 0.001 {
            y_rot = (mc_rules::mth::atan2(z_diff, x_diff) * 180.0 / std::f64::consts::PI) as f32;
            if flipped {
                y_rot += 180.0;
            }
        }
        let rot_diff = wrap_degrees(y_rot - start_y_rot);
        let mut new_flipped = flipped;
        if rot_diff < -170.0 || rot_diff >= 170.0 {
            y_rot += 180.0;
            new_flipped = !flipped;
        }
        e.y_rot = y_rot % 360.0;
        e.x_rot = 0.0;
        if let Some(cart) = e.data.minecart_mut() {
            cart.flipped = new_flipped;
        }
    }

    // --- push / pick up (`OldMinecartBehavior.pushAndPickupEntities`) ------
    push_and_pickup_entities(server, eid);

    // `MinecartHopper.tick` (`MinecartHopper`): suck items/containers when enabled.
    if server.entity_of(eid).is_some_and(|e| matches!(&e.data, EntData::Minecart(c) if c.kind == MinecartKind::Hopper)) {
        crate::hopper::suck_minecart(server, eid);
    }

    // `MinecartTNT.tick` (`MinecartTNT`): the fuse runs after `super.tick()`.
    if matches!(server.entity_of(eid).map(|e| &e.data), Some(EntData::MinecartTnt { .. })) {
        entities::tick_minecart_tnt_fuse(server, eid, horizontal_collision);
    }
}

/// `OldMinecartBehavior.moveAlongTrack` (`OldMinecartBehavior`).
fn move_along_track(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos, shape: &str, is_powered_rail: bool, powered: bool) -> bool {
    if let Some(e) = server.entity_of_mut(eid) {
        e.fall_distance = 0.0;
    }
    let mut feet = feet_of(server, eid);
    let level = server.entity_level(eid);
    let old_pos = get_pos(server, level, feet);
    let mut y = pos.y as f64;
    // `powerTrack`/`haltTrack` (`OldMinecartBehavior`): only a
    // powered rail halts (and only when unpowered) or propels (lit).
    let power_track = is_powered_rail && powered;
    let halt_track = is_powered_rail && !powered;
    let in_water = is_in_water(server, eid);
    let mut slide = 0.007_812_5f64;
    if in_water {
        slide *= 0.2;
    }
    let mut movement = server
        .entity_of(eid)
        .map(|e| e.vel)
        .unwrap_or_default();
    match shape {
        "ascending_east" => {
            movement.x -= slide;
            y += 1.0;
        }
        "ascending_west" => {
            movement.x += slide;
            y += 1.0;
        }
        "ascending_north" => {
            movement.z += slide;
            y += 1.0;
        }
        "ascending_south" => {
            movement.z -= slide;
            y += 1.0;
        }
        _ => {}
    }
    let (exit0, exit1) = exits(shape);
    let (mut xd, mut zd) = (
        (exit1.0 - exit0.0) as f64,
        (exit1.2 - exit0.2) as f64,
    );
    let length = (xd * xd + zd * zd).sqrt();
    let flip = movement.x * xd + movement.z * zd;
    if flip < 0.0 {
        xd = -xd;
        zd = -zd;
    }
    let pow = vehicle_shared::horiz_len(movement).min(2.0);
    movement = Vec3::new(pow * xd / length, movement.y, pow * zd / length);
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = movement;
    }

    // Rider shove (`getLastClientMoveIntent`), `OldMinecartBehavior`.
    let mut halt = halt_track;
    let first_passenger = server
        .entity_of(eid)
        .and_then(|e| e.passengers.first().copied());
    if let Some(pid) = first_passenger
        && let Some(p) = server.players().players.get(&pid)
    {
        let intent = vehicle_shared::client_move_intent(
            p.input_forward,
            p.input_backward,
            p.input_left,
            p.input_right,
            p.y_rot,
        );
        if vehicle_shared::len_sqr(intent) > 0.0 {
            let rider = vehicle_shared::normalize(intent);
            let own_dist = server
                .entity_of(eid)
                .map(|e| vehicle_shared::horiz_len_sqr(e.vel))
                .unwrap_or(0.0);
            if vehicle_shared::len_sqr(rider) > 0.0 && own_dist < 0.01 {
                if let Some(e) = server.entity_of_mut(eid) {
                    e.vel.x += intent.x * 0.001;
                    e.vel.z += intent.z * 0.001;
                }
                halt = false;
            }
        }
    }
    if halt {
        let speed = server
            .entity_of(eid)
            .map(|e| vehicle_shared::horiz_len(e.vel))
            .unwrap_or(0.0);
        if let Some(e) = server.entity_of_mut(eid) {
            if speed < 0.03 {
                e.vel = Vec3::ZERO;
            } else {
                let m = e.vel;
                e.vel = Vec3::new(m.x * 0.5, 0.0, m.z * 0.5);
            }
        }
    }

    // Project onto the rail axis.
    let x0 = pos.x as f64 + 0.5 + exit0.0 as f64 * 0.5;
    let z0 = pos.z as f64 + 0.5 + exit0.2 as f64 * 0.5;
    let x1 = pos.x as f64 + 0.5 + exit1.0 as f64 * 0.5;
    let z1 = pos.z as f64 + 0.5 + exit1.2 as f64 * 0.5;
    let (xd2, zd2) = (x1 - x0, z1 - z0);
    let progress = if xd2 == 0.0 {
        feet.z - pos.z as f64
    } else if zd2 == 0.0 {
        feet.x - pos.x as f64
    } else {
        let xx = feet.x - x0;
        let zz = feet.z - z0;
        (xx * xd2 + zz * zd2) * 2.0
    };
    feet.x = x0 + xd2 * progress;
    feet.z = z0 + zd2 * progress;
    feet.y = y;
    set_feet(server, eid, feet);

    // Move along the track with the clamped speed.
    let is_vehicle = server
        .entity_of(eid)
        .map(|e| !e.passengers.is_empty())
        .unwrap_or(false);
    let scale = if is_vehicle { 0.75 } else { 1.0 };
    let max_speed = get_max_speed(server, eid, in_water);
    let m = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
    let (_, horizontal_collision) = cart_move(
        server,
        eid,
        Vec3::new(
            (scale * m.x).clamp(-max_speed, max_speed),
            0.0,
            (scale * m.z).clamp(-max_speed, max_speed),
        ),
    );

    // Slope exit adjustments.
    let cur = feet_of(server, eid);
    let fx = cur.x.floor() as i32;
    let fz = cur.z.floor() as i32;
    if exit0.1 != 0 && fx - pos.x == exit0.0 && fz - pos.z == exit0.2 {
        set_feet(server, eid, Vec3::new(cur.x, cur.y + exit0.1 as f64, cur.z));
    } else if exit1.1 != 0 && fx - pos.x == exit1.0 && fz - pos.z == exit1.2 {
        set_feet(server, eid, Vec3::new(cur.x, cur.y + exit1.1 as f64, cur.z));
    }

    // Natural slowdown, then the slope-speed transfer.
    let m = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
    let slowed = apply_natural_slowdown(server, eid, m, in_water);
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = slowed;
    }
    let cur = feet_of(server, eid);
    let new_pos = get_pos(server, level, cur);
    if let (Some(old), Some(new)) = (old_pos, new_pos) {
        let speed = (old.y - new.y) * 0.05;
        let v = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
        let other_pow = vehicle_shared::horiz_len(v);
        if other_pow > 0.0 {
            let k = (other_pow + speed) / other_pow;
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::new(v.x * k, v.y, v.z * k);
            }
        }
        set_feet(server, eid, Vec3::new(cur.x, new.y, cur.z));
    }

    // Crossing into the next rail cell: keep the horizontal speed, redirect
    // along the exit direction (`OldMinecartBehavior`).
    let cur = feet_of(server, eid);
    let (xn, zn) = (cur.x.floor() as i32, cur.z.floor() as i32);
    if xn != pos.x || zn != pos.z {
        let v = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
        let other_pow = vehicle_shared::horiz_len(v);
        if let Some(e) = server.entity_of_mut(eid) {
            e.vel = Vec3::new(
                other_pow * (xn - pos.x) as f64,
                v.y,
                other_pow * (zn - pos.z) as f64,
            );
        }
    }

    // Powered rail propulsion (`OldMinecartBehavior`).
    if power_track {
        let v = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
        let speed = vehicle_shared::horiz_len(v);
        if speed > 0.01 {
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::new(
                    v.x + v.x / speed * 0.06,
                    v.y,
                    v.z + v.z / speed * 0.06,
                );
            }
        } else {
            let (mut dx, mut dz) = (v.x, v.z);
            let name = shape;
            if name == "east_west" {
                if is_redstone_conductor(server, level, BlockPos::new(pos.x - 1, pos.y, pos.z)) {
                    dx = 0.02;
                } else if is_redstone_conductor(server, level, BlockPos::new(pos.x + 1, pos.y, pos.z)) {
                    dx = -0.02;
                }
            } else if name == "north_south" {
                if is_redstone_conductor(server, level, BlockPos::new(pos.x, pos.y, pos.z - 1)) {
                    dz = 0.02;
                } else if is_redstone_conductor(server, level, BlockPos::new(pos.x, pos.y, pos.z + 1)) {
                    dz = -0.02;
                }
            }
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::new(dx, v.y, dz);
            }
        }
    }
    horizontal_collision
}

/// `AbstractMinecart.comeOffTrack` (`AbstractMinecart`).
fn come_off_track(server: &mut beichen_state::ServerState, eid: i32) -> (f64, bool) {
    let in_water = is_in_water(server, eid);
    let max_speed = get_max_speed(server, eid, in_water);
    let m = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = Vec3::new(
            m.x.clamp(-max_speed, max_speed),
            m.y,
            m.z.clamp(-max_speed, max_speed),
        );
        let on_ground = e.on_ground;
        if on_ground {
            let v = e.vel;
            e.vel = Vec3::new(v.x * 0.5, v.y * 0.5, v.z * 0.5);
        }
    }
    let delta = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
    let (moved, horizontal) = cart_move(server, eid, delta);
    let on_ground = server.entity_of(eid).map(|e| e.on_ground).unwrap_or(false);
    if !on_ground {
        if let Some(e) = server.entity_of_mut(eid) {
            let v = e.vel;
            e.vel = Vec3::new(
                v.x * AIR_DRAG,
                v.y * AIR_DRAG,
                v.z * AIR_DRAG,
            );
        }
    }
    (moved.y, horizontal)
}

/// `AbstractMinecart.applyNaturalSlowdown` with the per-kind
/// overrides (`MinecartFurnace`,
/// `AbstractMinecartContainer`).
fn apply_natural_slowdown(server: &mut beichen_state::ServerState, eid: i32, movement: Vec3, in_water: bool) -> Vec3 {
    let kind = server.entity_of(eid).and_then(|e| e.data.minecart()).map(|cart| cart.kind);
    let Some(kind) = kind else { return movement };
    let mut m = movement;
    if kind.is_furnace() {
        let (push_x, push_z, fuel) = {
            let Some(e) = server.entity_of(eid) else { return movement };
            let EntData::Minecart(cart) = &e.data else { return movement };
            (cart.push_x, cart.push_z, cart.fuel)
        };
        let _ = fuel;
        let push_len_sqr = push_x * push_x + push_z * push_z;
        if push_len_sqr > 1.0e-7 {
            // `calculateNewPushAlong`.
            let (new_push_x, new_push_z) = if push_len_sqr > 1.0e-4
                && vehicle_shared::horiz_len_sqr(m) > 0.001
            {
                // `push.projectedOn(movement).normalize().scale(push.length())`
                let h = vehicle_shared::horiz_len(m);
                if h > 0.0 {
                    let dir = Vec3::new(m.x / h, 0.0, m.z / h);
                    let dot = push_x * dir.x + push_z * dir.z;
                    let proj = Vec3::new(dir.x * dot, 0.0, dir.z * dot);
                    let plen = (proj.x * proj.x + proj.z * proj.z).sqrt();
                    if plen > 1.0e-7 {
                        let scale = push_len_sqr.sqrt();
                        (proj.x / plen * scale, proj.z / plen * scale)
                    } else {
                        (push_x, push_z)
                    }
                } else {
                    (push_x, push_z)
                }
            } else {
                (push_x, push_z)
            };
            if let Some(e) = server.entity_of_mut(eid)
                && let EntData::Minecart(cart) = &mut e.data
            {
                cart.push_x = new_push_x;
                cart.push_z = new_push_z;
            }
            m = Vec3::new(
                m.x * 0.8 + new_push_x,
                0.0,
                m.z * 0.8 + new_push_z,
            );
            if in_water {
                m = Vec3::new(m.x * 0.1, m.y * 0.1, m.z * 0.1);
            }
        } else {
            m = Vec3::new(m.x * 0.98, 0.0, m.z * 0.98);
        }
        m = base_slowdown(server, eid, m, in_water);
    } else if kind.is_container() {
        // `AbstractMinecartContainer.applyNaturalSlowdown`
        // (`AbstractMinecartContainer`): keep = 0.98 +
        // (15 - signal) * 0.001, times 0.95 in water; a pending loot table
        // skips the signal read (no unpacking on the tick path).
        let pending = server
            .entity_of(eid)
            .map(|e| matches!(&e.data, EntData::Minecart(c) if c.loot_table.is_some()))
            .unwrap_or(false);
        let mut keep = 0.98f32;
        if !pending {
            keep += (15 - container_redstone_signal(server, eid)) as f32 * 0.001;
        }
        if in_water {
            keep *= 0.95;
        }
        // `deltaMovement.multiply(keep, 0.0, keep)` (`AbstractMinecartContainer`): y is `y * 0.0`, so a falling y keeps -0.0.
        m = Vec3::new(
            m.x * keep as f64,
            m.y * 0.0,
            m.z * keep as f64,
        );
    } else {
        m = base_slowdown(server, eid, m, in_water);
    }
    m
}

/// `AbstractMinecart.applyNaturalSlowdown` (`AbstractMinecart`): `movement.multiply(slowdownFactor, 0.0, slowdownFactor)`,
/// then `scale(0.95)` in water. `OldMinecartBehavior.getSlowdownFactor` is 0.997 with a passenger, else 0.96. A furnace
/// reaches this through `super.applyNaturalSlowdown` (`MinecartFurnace`).
fn base_slowdown(server: &beichen_state::ServerState, eid: i32, movement: Vec3, in_water: bool) -> Vec3 {
    let factor = if server.entity_of(eid).map(|e| !e.passengers.is_empty()).unwrap_or(false) {
        0.997
    } else {
        0.96
    };
    // `movement.multiply(slowdownFactor, 0.0, slowdownFactor)`: y is `y * 0.0`, not a literal zero.
    let m = Vec3::new(movement.x * factor, movement.y * 0.0, movement.z * factor);
    if in_water {
        Vec3::new(m.x * 0.949_999_988_079_071, m.y * 0.949_999_988_079_071, m.z * 0.949_999_988_079_071)
    } else {
        m
    }
}

/// `AbstractContainerMenu.getRedstoneSignalFromContainer` over the cart's own slots
/// (`AbstractContainerMenu`): the shared comparator formula
/// (`Σ count / maxStackSize`, averaged, `Mth.lerpDiscrete(…, 0, 15)`), the one a comparator
/// on the same container reads.
fn container_redstone_signal(server: &beichen_state::ServerState, eid: i32) -> i32 {
    let Some(cart) = server.entity_of(eid).and_then(|e| e.data.minecart()) else { return 0 };
    beichen_world::blocks::analog::redstone_signal_from_items(&cart.items)
}

/// `OldMinecartBehavior.getMaxSpeed` + the furnace override
/// (`MinecartFurnace`).
fn get_max_speed(server: &beichen_state::ServerState, eid: i32, in_water: bool) -> f64 {
    let base = if in_water { MAX_SPEED_IN_WATER } else { MAX_SPEED_ON_LAND };
    let furnace = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Minecart(c) if c.kind.is_furnace()))
        .unwrap_or(false);
    if furnace {
        if in_water { base * 0.75 } else { base * 0.5 }
    } else {
        base
    }
}

/// `OldMinecartBehavior.getPos` (`OldMinecartBehavior`) — the
/// rail-surface position for a candidate feet position, or `None` off rails.
fn get_pos(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, at: Vec3) -> Option<Vec3> {
    let (xt, mut yt, zt) = (
        at.x.floor() as i32,
        at.y.floor() as i32,
        at.z.floor() as i32,
    );
    let world = &server.level(level).world;
    if is_rail(world.block_state(BlockPos::new(xt, yt - 1, zt))) {
        yt -= 1;
    }
    let state = world.block_state(BlockPos::new(xt, yt, zt));
    if !is_rail(state) {
        return None;
    }
    let shape = rail_shape(state);
    let (exit0, exit1) = exits(shape);
    let x0 = xt as f64 + 0.5 + exit0.0 as f64 * 0.5;
    let y0 = yt as f64 + 0.0625 + exit0.1 as f64 * 0.5;
    let z0 = zt as f64 + 0.5 + exit0.2 as f64 * 0.5;
    let x1 = xt as f64 + 0.5 + exit1.0 as f64 * 0.5;
    let y1 = yt as f64 + 0.0625 + exit1.1 as f64 * 0.5;
    let z1 = zt as f64 + 0.5 + exit1.2 as f64 * 0.5;
    let xd = x1 - x0;
    let yd = (y1 - y0) * 2.0;
    let zd = z1 - z0;
    let progress = if xd == 0.0 {
        at.z - zt as f64
    } else if zd == 0.0 {
        at.x - xt as f64
    } else {
        let xx = at.x - x0;
        let zz = at.z - z0;
        (xx * xd + zz * zd) * 2.0
    };
    let x = x0 + xd * progress;
    let mut y = y0 + yd * progress;
    let z = z0 + zd * progress;
    if yd < 0.0 {
        y += 1.0;
    } else if yd > 0.0 {
        y += 0.5;
    }
    Some(Vec3::new(x, y, z))
}

fn is_redstone_conductor(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    server
        .level(level)
        .world
        .block_state(pos)
        .physics()
        .is_redstone_conductor
}

/// `wrapDegrees` (`Mth.wrapDegrees`).
fn wrap_degrees(v: f32) -> f32 {
    let mut d = v % 360.0;
    if d >= 180.0 {
        d -= 360.0;
    }
    if d < -180.0 {
        d += 360.0;
    }
    d
}

/// `Minecart.activateMinecart` / `MinecartHopper.activateMinecart`
/// (`Minecart`, `MinecartHopper`).
fn activate_minecart(server: &mut beichen_state::ServerState, eid: i32, state: bool) {
    let kind = server.entity_of(eid).and_then(|e| e.data.minecart()).map(|cart| cart.kind);
    match kind {
        Some(MinecartKind::Rideable) => {
            if state {
                passengers::eject_passengers(server, eid);
                let hurt = server
                    .entity_of(eid)
                    .map(|e| matches!(&e.data, EntData::Minecart(c) if c.hurt_time == 0))
                    .unwrap_or(false);
                if hurt
                    && let Some(e) = server.entity_of_mut(eid)
                {
                    let EntData::Minecart(cart) = &mut e.data else { return };
                    cart.hurt_dir = -cart.hurt_dir;
                    cart.hurt_time = 10;
                    cart.damage = 50.0;
                    let (hd, ht, dmg) = (cart.hurt_dir, cart.hurt_time, cart.damage);
                    e.push_meta(EntityDataItem::new(9, EntityDataValue::Int(hd)));
                    e.push_meta(EntityDataItem::new(8, EntityDataValue::Int(ht)));
                    e.push_meta(EntityDataItem::new(10, EntityDataValue::Float(dmg)));
                }
            }
        }
        Some(MinecartKind::Hopper) => {
            if let Some(e) = server.entity_of_mut(eid)
                && let EntData::Minecart(cart) = &mut e.data
            {
                cart.enabled = !state;
            }
        }
        // `MinecartCommandBlock.activateMinecart` (`MinecartCommandBlock`):
        // `if (state && this.tickCount - this.lastActivated >= 4) { performCommand;
        // lastActivated = tickCount }` (`ACTIVATION_DELAY` = 4).
        Some(MinecartKind::CommandBlock) => {
            if state {
                let due = server.entity_of_mut(eid).is_some_and(|e| {
                    let tick_count = e.tick_count();
                    let Some(cb) = e.data.minecart_mut().and_then(|c| c.command_block.as_mut()) else {
                        return false;
                    };
                    if tick_count.wrapping_sub(cb.last_activated) >= 4 {
                        cb.last_activated = tick_count;
                        true
                    } else {
                        false
                    }
                });
                if due {
                    command_block_activate(server, eid);
                }
            }
        }
        // `MinecartSpawner` has no
        // `activateMinecart` override —
        // the base is a no-op.
        Some(MinecartKind::Spawner) => {}
        // `MinecartTNT.activateMinecart` (`MinecartTNT`): `if (state && fuse < 0)
        // primeFuse(null)` (fuse 80, no ignition source).
        Some(MinecartKind::Tnt) => {
            if state {
                entities::prime_minecart_tnt(server, eid, false);
            }
        }
        _ => {}
    }
}

/// `OldMinecartBehavior.pushAndPickupEntities`.
fn push_and_pickup_entities(server: &mut beichen_state::ServerState, eid: i32) {
    let box_ = {
        let Some(e) = server.entity_of(eid) else { return };
        vehicle_shared::entity_aabb_of(e.kind, e.pos).inflated(
            0.200_000_002_980_232_24,
            0.0,
            0.200_000_002_980_232_24,
        )
    };
    let speed_sqr = server
        .entity_of(eid)
        .map(|e| vehicle_shared::horiz_len_sqr(e.vel))
        .unwrap_or(0.0);
    let rideable = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Minecart(c) if c.kind.is_rideable()))
        .unwrap_or(false);
    let level = server.entity_level(eid);
    // Vanilla's `getEntities(this.minecart, hitbox)` queries section storage
    // (`OldMinecartBehavior`), not every entity in the level.
    // Use the store's live grid, not the AI snapshot: carts and projectiles
    // are absent from that snapshot, and teleports must be visible immediately.
    let mut candidates: Vec<i32> = Vec::new();
    server.level_mut(level).entities.nearby_entity_eids(box_, &mut candidates);
    candidates.retain(|&other| {
        let Some(e) = server.level(level).entities.get(other) else { return false };
        if other == eid || e.removed {
            return false;
        }
        let b = vehicle_shared::entity_aabb_of(e.kind, e.pos);
        b.max_x > box_.min_x && b.min_x < box_.max_x && b.max_y > box_.min_y && b.min_y < box_.max_y && b.max_z > box_.min_z && b.min_z < box_.max_z
    });
    for (&pid, p) in server.players().players.iter() {
        if pid == eid || p.level != level {
            continue;
        }
        let b = mc_data::math::Aabb::new(
            p.pos.x - 0.3,
            p.pos.y,
            p.pos.z - 0.3,
            p.pos.x + 0.3,
            p.pos.y + 1.8,
            p.pos.z + 0.3,
        );
        if b.max_x > box_.min_x && b.min_x < box_.max_x && b.max_y > box_.min_y && b.min_y < box_.max_y && b.max_z > box_.min_z && b.min_z < box_.max_z {
            candidates.push(pid);
        }
    }
    candidates.sort_unstable();

    if rideable && speed_sqr >= 0.01 {
        for other in candidates {
            // `getEntities(this.minecart, hitbox, EntitySelector.pushableBy(this.minecart))`
            // (`OldMinecartBehavior`): `NO_SPECTATORS` and `Entity.isPushable()`. An item, an
            // orb, an arrow, a primed TNT, a painting or an item frame is not pushable, so it never
            // boards (and is never pushed). The default team collision rule (`ALWAYS`) passes.
            // `isPushable` covers players too (`!dead && !spectator && !onClimbable`, `LivingEntity`).
            if !vehicle_shared::is_pushable(server, other) {
                continue;
            }
            let (is_player, is_minecart, is_passenger, is_vehicle) = (
                server.players().players.contains_key(&other),
                server
                    .entity_of(other)
                    .map(|e| matches!(e.kind, beichen_player::entity::store::EntityKind::Minecart(_) | beichen_player::entity::store::EntityKind::TntMinecart))
                    .unwrap_or(false),
                server
                    .entity_of(other)
                    .map(|e| e.vehicle.is_some())
                    .or_else(|| server.players().players.get(&other).map(|p| p.vehicle.is_some()))
                    .unwrap_or(true),
                server
                    .entity_of(eid)
                    .map(|e| !e.passengers.is_empty())
                    .unwrap_or(false),
            );
            // IronGolem is not a ported mob; the class check is vacuous here.
            let iron_golem = false;
            if !is_player && !iron_golem && !is_minecart && !is_vehicle && !is_passenger {
                passengers::mount(server, other, eid);
            } else {
                cart_push(server, eid, other);
            }
        }
    } else {
        for other in candidates {
            let is_minecart = server
                .entity_of(other)
                .map(|e| matches!(e.kind, beichen_player::entity::store::EntityKind::Minecart(_) | beichen_player::entity::store::EntityKind::TntMinecart))
                .unwrap_or(false);
            let has_passenger = server
                .entity_of(eid)
                .map(|e| e.passengers.contains(&other))
                .unwrap_or(false);
            if !has_passenger && is_minecart {
                cart_push(server, eid, other);
            }
        }
    }
}

/// Whether `push_and_pickup_entities` runs its `rideable && speed_sqr >= 0.01`
/// entity-push arm for this cart right now. Non-rideable carts (such as
/// `tnt_minecart`) and slow/stationary carts only push other minecarts there,
/// so a walking player's `pushEntities` pass supplies the `AbstractMinecart.push`
/// impulse to the cart without double-pushing rolling rideable carts.
#[inline]
pub fn handles_entity_push_on_tick(e: &beichen_player::entity::store::NonPlayerEntity) -> bool {
    matches!(&e.data, EntData::Minecart(c) if c.kind.is_rideable())
        && vehicle_shared::horiz_len_sqr(e.vel) >= 0.01
}

/// Apply `AbstractMinecart.push(Entity)` to `cart_eid` when pushed by a
/// non-minecart entity `other_eid` (e.g. a walking player). Leaves the pusher
/// untouched because player movement is client-authoritative.
pub fn push_cart_by_entity(
    server: &mut beichen_state::ServerState,
    cart_eid: i32,
    other_eid: i32,
) {
    let (Some(this_pos), Some(other_pos)) = (
        vehicle_shared::entity_pos(server, cart_eid),
        vehicle_shared::entity_pos(server, other_eid),
    ) else {
        return;
    };
    if server
        .entity_of(cart_eid)
        .is_none_or(|e| e.removed || e.passengers.contains(&other_eid))
    {
        return;
    }
    let (xa, za) = (this_pos.x - other_pos.x, this_pos.z - other_pos.z);
    let mut dd = xa * xa + za * za;
    if dd < 9.999_999_747_378_752e-5 {
        return;
    }
    dd = dd.sqrt();
    let (mut xa, mut za) = (xa / dd, za / dd);
    let pow = (1.0 / dd).min(1.0);
    xa *= pow * 0.100_000_001_490_116_12 * 0.5;
    za *= pow * 0.100_000_001_490_116_12 * 0.5;
    if let Some(e) = server.entity_of_mut(cart_eid) {
        e.vel.x += xa;
        e.vel.z += za;
    }
    server.players_mut().tracker.mark_dirty(cart_eid);
}

/// `AbstractMinecart.push(Entity)` (`AbstractMinecart`) — the
/// minecart OVERRIDE of `Entity.push`, and it is a different formula: the
/// distance gate is `xa*xa + za*za >= 9.999999747378752E-5` (squared, not
/// `absMax`), the divisor is `sqrt(dd)`, the impulse is
/// `0.10000000149011612 * 0.5` (not `0.05`), and an `AbstractMinecart` other
/// takes the `pushOtherMinecart` arm instead of a symmetric
/// shove.
fn cart_push(server: &mut beichen_state::ServerState, eid: i32, other: i32) {
    let (Some(this_pos), Some(other_pos)) = (
        vehicle_shared::entity_pos(server, eid),
        vehicle_shared::entity_pos(server, other),
    ) else {
        return;
    };
    // `if (!this.hasPassenger(entity))`.
    if server
        .entity_of(eid)
        .map(|e| e.passengers.contains(&other))
        .unwrap_or(true)
    {
        return;
    }
    let (xa, za) = (other_pos.x - this_pos.x, other_pos.z - this_pos.z);
    let mut dd = xa * xa + za * za;
    if dd < 9.999_999_747_378_752e-5 {
        return;
    }
    dd = dd.sqrt();
    let (mut xa, mut za) = (xa / dd, za / dd);
    let mut pow = 1.0 / dd;
    if pow > 1.0 {
        pow = 1.0;
    }
    xa *= pow;
    za *= pow;
    xa *= 0.100_000_001_490_116_12;
    za *= 0.100_000_001_490_116_12;
    xa *= 0.5;
    za *= 0.5;
    let is_cart = |id: i32| {
        server
            .entity_of(id)
            .map(|e| matches!(e.data, EntData::Minecart(_) | EntData::MinecartTnt { .. }))
            .unwrap_or(false)
    };
    if is_cart(other) {
        // `entity.push(this.minecart)` (`OldMinecartBehavior`): the
        // push body runs on the OTHER cart and receives the ticked one as its
        // `otherMinecart` argument. This is not symmetric — `pushOtherMinecart`
        // gates on the RECEIVER's yaw, and only the moving cart's
        // yaw lines up with the approach direction, so the stationary cart
        // never passes the gate. The impulse is `other - this` from the
        // receiver's perspective, i.e. the negated delta computed above.
        push_other_minecart(server, other, eid, -xa, -za);
    } else {
        // `entity.push(this.minecart)` (`OldMinecartBehavior`): the receiver
        // is the pushed entity, so `Entity.push(Entity)` runs on it — the
        // max-axis formula, pushing the entity away from the cart and the
        // cart away from the entity. The minecart-formula `xa`/`za` above
        // belong to the `AbstractMinecart.push` override, which only runs
        // when the cart is the receiver (the `is_cart` arm).
        vehicle_shared::push_pair(server, other, eid);
    }
}

/// `AbstractMinecart.pushOtherMinecart`, the OLD-behaviour arm
/// (`useExperimentalMovement` is false, so `xo`/`zo` come from the position
/// delta and the facing gate applies).
fn push_other_minecart(server: &mut beichen_state::ServerState, eid: i32, other: i32, xa: f64, za: f64) {
    let (Some(this_pos), Some(other_pos)) = (
        vehicle_shared::entity_pos(server, eid),
        vehicle_shared::entity_pos(server, other),
    ) else {
        return;
    };
    let dir = vehicle_shared::normalize(Vec3::new(
        other_pos.x - this_pos.x,
        0.0,
        other_pos.z - this_pos.z,
    ));
    let y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
    // `new Vec3(Mth.cos(this.getYRot() * 0.017453292F), 0.0,
    // Mth.sin(this.getYRot() * 0.017453292F)).normalize()`
    // (`AbstractMinecart`): the product is an f32 (both operands are
    // floats), and `Mth.cos`/`Mth.sin` (`Mth`) are 65536-entry
    // table lookups, not libm calls — the gate below is a hard threshold at
    // 0.800000011920929, so the table value is what decides it.
    let rot = (y_rot as f32) * 0.017_453_292_f32;
    let facing = vehicle_shared::normalize(Vec3::new(
        f64::from(mth::cos(f64::from(rot))),
        0.0,
        f64::from(mth::sin(f64::from(rot))),
    ));
    let dot = (dir.x * facing.x + dir.z * facing.z).abs();
    if dot < 0.800_000_011_920_929 {
        return;
    }
    let movement = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
    let entity_movement = server.entity_of(other).map(|e| e.vel).unwrap_or_default();
    let this_furnace = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Minecart(c) if c.kind.is_furnace()))
        .unwrap_or(false);
    let other_furnace = server
        .entity_of(other)
        .map(|e| matches!(&e.data, EntData::Minecart(c) if c.kind.is_furnace()))
        .unwrap_or(false);
    if other_furnace && !this_furnace {
        set_cart_vel(server, eid, Vec3::new(movement.x * 0.2, movement.y, movement.z * 0.2));
        vehicle_shared::add_push(server, eid, entity_movement.x - xa, 0.0, entity_movement.z - za);
        set_cart_vel(server, other, Vec3::new(entity_movement.x * 0.95, entity_movement.y, entity_movement.z * 0.95));
    } else if !other_furnace && this_furnace {
        set_cart_vel(server, other, Vec3::new(entity_movement.x * 0.2, entity_movement.y, entity_movement.z * 0.2));
        vehicle_shared::add_push(server, other, movement.x + xa, 0.0, movement.z + za);
        set_cart_vel(server, eid, Vec3::new(movement.x * 0.95, movement.y, movement.z * 0.95));
    } else {
        let xdd = (entity_movement.x + movement.x) / 2.0;
        let zdd = (entity_movement.z + movement.z) / 2.0;
        set_cart_vel(server, eid, Vec3::new(movement.x * 0.2, movement.y, movement.z * 0.2));
        vehicle_shared::add_push(server, eid, xdd - xa, 0.0, zdd - za);
        set_cart_vel(server, other, Vec3::new(entity_movement.x * 0.2, entity_movement.y, entity_movement.z * 0.2));
        vehicle_shared::add_push(server, other, xdd + xa, 0.0, zdd + za);
    }
}

/// `Entity.setDeltaMovement(Vec3)` for a cart.
fn set_cart_vel(server: &mut beichen_state::ServerState, eid: i32, v: Vec3) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = v;
    }
}

// ---------------------------------------------------------------------------
// Damage / destruction
// ---------------------------------------------------------------------------

/// `VehicleEntity.hurtServer` (`VehicleEntity`) for carts.
pub fn hurt_minecart(
    server: &mut beichen_state::ServerState,
    eid: i32,
    damage: f32,
    creative: bool,
    _attacker: Option<i32>,
) -> bool {
    // `if (this.isRemoved()) { return true; }` (`VehicleEntity`): a cart already
    // discarded this tick takes no hurt and drops nothing (the packet layer's discarded-target
    // gate is `combat::handle_attack`; fire, lava and explosions call this directly).
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return true;
    }
    let (hurt_dir, hurt_time, new_damage) = {
        let Some(e) = server.entity_of_mut(eid) else { return true };
        // `Minecart` and `MinecartTnt` share the `VehicleEntity` triple.
        let Some(cart) = e.data.minecart_mut() else { return true };
        cart.hurt_dir = -cart.hurt_dir;
        cart.hurt_time = 10;
        cart.damage += damage * 10.0;
        (cart.hurt_dir, cart.hurt_time, cart.damage)
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(9, EntityDataValue::Int(hurt_dir)));
        e.push_meta(EntityDataItem::new(8, EntityDataValue::Int(hurt_time)));
        e.push_meta(EntityDataItem::new(10, EntityDataValue::Float(new_damage)));
    }
    if creative {
        // `VehicleEntity.hurtServer` (`VehicleEntity`): a creative attacker `discard()`s the cart: no cart item
        // (no `destroy`), but the container contents still spill (`DISCARDED.shouldDestroy()`).
        spill_contents_on_discard(server, eid);
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
    } else if new_damage > 40.0 {
        destroy_minecart(server, eid);
    }
    true
}

/// `VehicleEntity.destroy` + `AbstractMinecartContainer.destroy`
/// (`AbstractMinecartContainer`): drop the cart item and spill the
/// container contents. A TNT cart follows `MinecartTNT.destroy`
/// (`MinecartTNT`) instead: while it still moves, the hit primes
/// the fuse rather than dropping the cart.
pub fn destroy_minecart(server: &mut beichen_state::ServerState, eid: i32) {
    // `VehicleEntity.destroy` (`VehicleEntity`) is only ever reached from a `hurtServer`
    // that passed its `isRemoved` gate, and `kill` marks the cart removed before the
    // item and contents spawn — a cart can be destroyed once.
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return;
    }
    // `MinecartTNT.destroy` (`MinecartTNT`): a cart still moving at
    // `getDeltaMovement().horizontalDistanceSqr() >= 0.009999999776482582`
    //  primes its fuse, and a running fuse is left alone
    // only a stationary hit falls through to
    // `VehicleEntity.destroy`'s drop. The sources that reach a TNT
    // cart here are the melee route (`combat::melee_hit_vehicle`, a
    // `Player.attack` source that `damageSourceIgnitesTnt` rejects,
    // `MinecartTNT`); fire and explosion damage prime through
    // `entities::hurt_minecart_tnt` and never call this.
    let tnt = match server.entity_of(eid) {
        Some(e) => match &e.data {
            EntData::MinecartTnt { fuse, .. } => {
                Some((*fuse, e.vel.x * e.vel.x + e.vel.z * e.vel.z))
            }
            _ => None,
        },
        None => return,
    };
    if let Some((fuse, speed_sqr)) = tnt
        && speed_sqr >= 0.009999999776482582
    {
        if fuse < 0 {
            entities::prime_minecart_tnt(server, eid, true);
        }
        return;
    }
    // `kill` → `AbstractMinecartContainer.remove` → `Containers.dropContents` (`AbstractMinecartContainer`):
    // the pending loot table rolls before the contents are spilled, `entity_drops` or not.
    let drops = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::ENTITY_DROPS);
    crate::chest_loot::unpack_entity_loot_table(server, eid, None);
    let (item_name, items, pos, level) = {
        // `Containers.dropContents(level, this, this)` (`Containers`) iterates the
        // container's OWN stacks and `dropItemStack` empties each one in place
        // (`while (!itemStack.isEmpty()) itemStack.split(…)`, `Containers`), so a
        // destroyed cart has nothing left to spill. Take the vector instead of cloning it.
        let Some(e) = server.entity_of_mut(eid) else { return };
        // `MinecartTNT.getDropItem` is `tnt_minecart` (`MinecartTNT`), so the
        // shared accessor drops the right item for either cart variant.
        let Some(cart) = e.data.minecart_mut() else { return };
        (
            cart.kind.drop_item_name(),
            std::mem::take(&mut cart.items),
            e.feet_pos(),
            e.level,
        )
    };
    // `VehicleEntity.destroy` gates only the cart ITEM on `GameRules.ENTITY_DROPS` (`VehicleEntity`).
    if drops && let Some(item) = mc_data::item::Item::from_name(item_name) {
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
    // `kill` removes with `RemovalReason.KILLED`, whose `shouldDestroy` makes
    // `AbstractMinecartContainer.remove` run `Containers.dropContents` (`AbstractMinecartContainer`)
    // whatever `entity_drops` says.
    for stack in items {
        entities::drop_container_stack(server, level, pos, stack);
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// `Entity.discard()` removes with `RemovalReason.DISCARDED`, whose `shouldDestroy()` is true (`Entity`), so
/// `AbstractMinecartContainer.remove` still runs `Containers.dropContents` (`AbstractMinecartContainer`): the
/// pending loot table rolls and the contents spill. Only the cart ITEM is skipped (it comes from `destroy`).
fn spill_contents_on_discard(server: &mut beichen_state::ServerState, eid: i32) {
    crate::chest_loot::unpack_entity_loot_table(server, eid, None);
    let Some(e) = server.entity_of_mut(eid) else { return };
    let Some(cart) = e.data.minecart_mut() else { return };
    let (items, pos, level) = (std::mem::take(&mut cart.items), e.feet_pos(), e.level);
    for stack in items {
        entities::drop_container_stack(server, level, pos, stack);
    }
}

/// `MinecartFurnace.interact` / `addFuel` (`MinecartFurnace`):
/// a `furnace_minecart_fuel`-tag item in the USED hand restores 3600 fuel (cap 32000) and
/// pushes the cart away from the player. Returns whether fuel was added; the caller consumes
/// the item (`itemStack.consume(1, player)`).
pub fn furnace_add_fuel(server: &mut beichen_state::ServerState, eid: i32, player_id: i32, hand: u8) -> bool {
    let stack = server.held_stack( player_id, hand);
    let is_fuel = mc_data::tags::item_contains("minecraft:furnace_minecart_fuel", stack.item.0);
    let full = {
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Minecart(cart) = &e.data else { return false };
        !cart.kind.is_furnace() || cart.fuel + 3600 > 32000
    };
    if !is_fuel || full {
        return false;
    }
    let interacting_pos = server.players().players.get(&player_id).map(|p| p.pos).unwrap_or_default();
    let cart_pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    let (px, pz) = (cart_pos.x - interacting_pos.x, cart_pos.z - interacting_pos.z);
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Minecart(cart) = &mut e.data
    {
        cart.fuel += 3600;
        if cart.fuel > 0 {
            cart.push_x = px;
            cart.push_z = pz;
        }
    }
    true
}
// ---------------------------------------------------------------------------
// `MinecartCommandBlock` — activation (the `BaseCommandBlock` half)
// ---------------------------------------------------------------------------

/// `MinecartCommandBlock.activateMinecart` →
/// `BaseCommandBlock.performCommand`
/// (`MinecartCommandBlock`,
/// `BaseCommandBlock`): run the
/// stored command with the gamemaster
/// permission set, honoring the level's
/// `command_blocks_work` knob, and record
/// the result (success count + last output
/// through the `onUpdated` sync).
///
/// `lastExecution` is the `BaseCommandBlock`
/// same-tick guard; the cart's own
/// 4-tick `ACTIVATION_DELAY` throttle lives in
/// `activate_minecart` (`MinecartCommandBlock`).
pub fn command_block_activate(server: &mut beichen_state::ServerState, eid: i32) {
    // `performCommand` prologue (`BaseCommandBlock`):
    // the same-game-time guard and the data we need to run
    // (the command, the output-tracking knob). Everything is
    // copied out first — `run_command` borrows the server
    // mutably, so no entity borrow may be live across it.
    let (game_time, command, track, update_last_execution, feet, y_rot, x_rot, level) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Minecart(cart) = &e.data else { return };
        let Some(cb) = cart.command_block.as_ref() else { return };
        let gt = server.level(e.level).world_ticks.game_time();
        if gt == cb.last_execution {
            // `if (level.getGameTime() == this.lastExecution)
            // return false` — one execution per game tick.
            return;
        }
        (gt, cb.command.clone(), cb.track_output, cb.update_last_execution, e.feet_pos(), e.y_rot, e.x_rot, e.level)
    };
    // `performCommand` body: the "Searge" easter
    // egg answers directly; otherwise the command dispatches
    // through the gamemaster permission set when
    // `command_blocks_work` is on.
    let (success_count, output) = if command.eq_ignore_ascii_case("Searge") {
        //  — the easter egg bypasses the
        // command-block-enabled gate and answers
        // `#itzlipofutzli`.
        (1, Some(mc_protocol::text::Text::literal("#itzlipofutzli")))
    } else {
        // `level.isCommandBlockEnabled()` =
        // `GameRules.COMMAND_BLOCKS_WORK`
        // (`ServerLevel`).
        let enabled = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::COMMAND_BLOCKS_WORK,
        );
        if !enabled || command.is_empty() {
            (0, None)
        } else {
            // `MinecartCommandBase.createCommandSourceStack` (`MinecartCommandBlock`):
            // the stack sits at `position()` with `getRotationVector()` (pitch, yaw), in the cart's
            // level, with the cart as its entity, at `LevelBasedPermissionSet.GAMEMASTER` (2).
            // `CloseableCommandBlockSource` feedback is captured as the last-output component
            // (`sendSystemMessage`, `BaseCommandBlock`).
            let out = server.run_command_at(
                "Minecart with Command Block",
                Some(eid),
                (feet.x, feet.y, feet.z),
                (y_rot, x_rot),
                level,
                &command,
                2,
            );
            let captured = if track && !out.is_empty() {
                Some(mc_protocol::text::Text::literal(out))
            } else {
                None
            };
            (1, captured)
        }
    };
    // `updateLastExecution` + `onUpdated` —
    // record the result and sync the command name + last
    // output to the synched data
    // (`MinecartCommandBlock$MinecartCommandBase.onUpdated`,
    // `MinecartCommandBlock`).
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Minecart(cart) = &mut e.data
        && let Some(cb) = cart.command_block.as_mut()
    {
        cb.success_count = success_count;
        if let Some(out) = output {
            cb.last_output = Some(out);
        }
        cb.last_execution = if update_last_execution { game_time } else { -1 };
        // `onUpdated` — compute the sync payloads first so the
        // `cb` borrow ends before `push_meta` takes `e`.
        let command = cb.command.clone();
        let last_output = cb.last_output_or_empty();
        e.push_meta(EntityDataItem::new(
            beichen_player::entity::vehicle::CB_META_COMMAND,
            EntityDataValue::String(command),
        ));
        e.push_meta(EntityDataItem::new(
            beichen_player::entity::vehicle::CB_META_LAST_OUTPUT,
            EntityDataValue::Component(Box::new(last_output)),
        ));
    }
}

// ---------------------------------------------------------------------------
// `MinecartSpawner` — the `BaseSpawner` driver
// ---------------------------------------------------------------------------

/// `MinecartSpawner.tick` → `BaseSpawner.serverTick`
/// (`MinecartSpawner`,
/// `BaseSpawner`): the spawner
/// driver at the cart's feet position. The
/// block-entity driver (`gameplay::spawner`)
/// is keyed on a block position; the cart
/// re-runs the same state machine with its
/// own position as the spawn center.
///
/// The `GAMERULE` gate is `spawner_blocks_work`
/// (`Level.isSpawnerBlockEnabled`,
/// `ServerLevel`).
pub fn tick_spawner_minecart(server: &mut beichen_state::ServerState, eid: i32) {
    // `GameRules.SPAWNER_BLOCKS_WORK` gate
    // (`gameplay::spawner::tick`'s first line).
    if !beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::SPAWNER_BLOCKS_WORK,
    ) {
        return;
    }
    let (feet, mut s, level_id) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Minecart(cart) = &e.data else { return };
        let Some(sp) = cart.spawner.as_ref() else { return };
        (e.feet_pos(), sp.spawner.clone(), e.level)
    };
    // `BaseSpawner.isNearPlayer` — a non-spectator,
    // alive player within `requiredPlayerRange` of
    // the cart's center (`BaseSpawner`).
    let pos = mc_data::math::BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    );
    let probes: Vec<beichen_world::access::PlayerProbe> = server
        .players().players
        .values()
        .filter(|p| p.level == level_id)
        .map(|p| beichen_world::access::PlayerProbe {
            eid: p.eid,
            pos: p.pos,
            chunk: p.chunk_pos(),
            spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
            creative: p.gamemode == beichen_player::GAMEMODE_CREATIVE,
            alive: !p.dead,
            sneaking: p.input_shift,
            open_chest: None,
        })
        .collect();
    if !beichen_world::spawner::has_nearby_alive_player(
        feet.x + 0.5,
        feet.y + 0.5,
        feet.z + 0.5,
        s.required_player_range as i32,
        &probes,
    ) {
        return;
    }
    let mut random = server.level_mut(level_id).world_ticks.random;
    // `if (this.spawnDelay == -1) this.delay(level, pos)` —
    // the delay draw + the spawn-data pick
    // (`BaseSpawner`).
    if s.spawn_delay == -1 {
        s.delay(&mut random);
    }
    if s.spawn_delay > 0 {
        // `if (this.spawnDelay > 0) { this.spawnDelay--; }`
        // .
        s.spawn_delay -= 1;
        write_back(server, eid, s, random);
        return;
    }
    // The attempt loop (`BaseSpawner.serverTick`):
    // re-run the vanilla attempt path against the cart's
    // spawn center. The block-entity driver
    // (`gameplay::spawner::server_tick`) owns the full
    // rule set (light limits, nearby-entity cap, spawn
    // obstruction); the cart drives it through the same
    // helper with its own position.
    let attempts = s.spawn_count.max(0);
    let mut delay_requested = false;
    for _c in 0..attempts {
        let (name, entity_nbt, rules, no_config) = {
            let sd = s.get_or_create_next(&mut random);
            let Some(name) = sd.entity_id().map(str::to_string) else {
                delay_requested = true;
                break;
            };
            (name, sd.entity.clone(), sd.rules, sd.has_no_configuration())
        };
        let Some(_type_id) =
            mc_data::registry::protocol_id("minecraft:entity_type", &name)
        else {
            delay_requested = true;
            break;
        };
        // Spawn position: the saved `Pos` or the vanilla
        // random offset around the cart (`BaseSpawner`).
        let spawn_pos = beichen_state::entity_util::read_spawn_pos(&entity_nbt)
            .unwrap_or_else(|| {
                mc_data::math::Vec3::new(
                    pos.x as f64
                        + (random.next_double() - random.next_double())
                            * s.spawn_range as f64
                        + 0.5,
                    pos.y as f64 + random.next_int_bound(3) as f64 - 1.0,
                    pos.z as f64
                        + (random.next_double() - random.next_double())
                            * s.spawn_range as f64
                        + 0.5,
                )
            });
        if !server.no_collision(
            level_id,
            beichen_state::entity_util::spawn_aabb(
                mc_data::registry::protocol_id("minecraft:entity_type", &name)
                    .unwrap_or(0) as u16,
                spawn_pos.x,
                spawn_pos.y,
                spawn_pos.z,
            ),
        ) {
            continue;
        }
        let spawn_block_pos = mc_data::math::BlockPos::new(
            spawn_pos.x.floor() as i32,
            spawn_pos.y.floor() as i32,
            spawn_pos.z.floor() as i32,
        );
        match rules {
            Some(r) => {
                if !server.spawner_category_is_friendly(
                    mc_data::registry::protocol_id("minecraft:entity_type", &name)
                        .unwrap_or(0) as u16,
                ) && server.difficulty_is_peaceful()
                {
                    continue;
                }
                let bl = server.block_light( level_id, spawn_block_pos);
                let sky = server.spawner_effective_sky_brightness(
                    level_id,
                    spawn_block_pos,
                );
                if !r.is_valid_position(bl, sky) {
                    continue;
                }
            }
            None => {
                if !server.spawner_check_spawn_rules(
                    level_id,
                    mc_data::registry::protocol_id("minecraft:entity_type", &name)
                        .unwrap_or(0) as u16,
                    spawn_block_pos,
                    &mut random,
                ) {
                    continue;
                }
            }
        }
        // The nearby-entity cap (`BaseSpawner`).
        let rec = mc_data::entity::EntityType(
            mc_data::registry::protocol_id("minecraft:entity_type", &name)
                .unwrap_or(0) as u16,
        )
        .record();
        let half_h = rec.height as f64 / 2.0;
        let d = s.spawn_range as f64;
        let near_box = mc_data::math::Aabb::new(
            pos.x as f64 - d,
            pos.y as f64 - d,
            pos.z as f64 - d,
            pos.x as f64 + 1.0 + d,
            pos.y as f64 + 1.0 + d,
            pos.z as f64 + 1.0 + d,
        );
        let mut nearby_eids = Vec::new();
        server.level_mut(level_id).entities.nearby_entity_eids(near_box, &mut nearby_eids);
        let mut near_by = 0i32;
        let store = &server.level(level_id).entities;
        let spawner_type_id = mc_data::registry::protocol_id("minecraft:entity_type", &name)
            .unwrap_or(0) as u16;
        for other_eid in nearby_eids {
            let Some(e) = store.get(other_eid) else { continue };
            if e.removed || e.kind.type_name() != name {
                continue;
            }
            let feet = mc_data::math::Vec3::new(e.pos.x, e.pos.y - half_h, e.pos.z);
            if near_box.intersects(&beichen_state::entity_util::spawn_aabb(
                spawner_type_id,
                feet.x,
                feet.y,
                feet.z,
            )) {
                near_by += 1;
            }
        }
        if near_by >= s.max_nearby_entities as i32 {
            delay_requested = true;
            break;
        }
        let yaw = random.next_float() * 360.0;
        let type_id = mc_data::registry::protocol_id("minecraft:entity_type", &name).unwrap_or(0) as u16;
        if !server.spawner_check_instance_and_obstruction(
            level_id,
            type_id,
            spawn_block_pos,
            spawn_pos,
            rules.is_none(),
        ) {
            continue;
        }
        // `EntityType.loadEntityRecursive` + `tryAddFreshEntityWithPassengers`
        // : spawn through the block-entity driver's
        // helper (`finalizeSpawn` only for a bare `{id}` compound).
        let Some(_eid) = server.spawn_mob_from_spawner(
            level_id,
            &entity_nbt,
            &name,
            spawn_pos,
            yaw,
            no_config,
        ) else {
            delay_requested = true;
            break;
        };
        // `level.levelEvent(2004, pos, 0)`.
        server.effects_mut().push_level_event(level_id, 2004, pos, 0, None);
        delay_requested = true;
    }
    if delay_requested {
        // `if (delay) this.delay(level, pos)`.
        s.delay(&mut random);
    }
    write_back(server, eid, s, random);
}

/// Write the ticked `BaseSpawner` state and the level's
/// random stream back to the cart/level (`world_ticks.random`
/// is a copy-out/copy-in slot, like the block driver).
fn write_back(
    server: &mut beichen_state::ServerState,
    eid: i32,
    s: beichen_world::spawner::Spawner,
    random: mc_random::LegacyRandomSource,
) {
    let level_id = server
        .entity_of(eid)
        .map(|e| e.level);
    if let Some(level_id) = level_id
        && let Some(e) = server.entity_of_mut(eid)
        && let EntData::Minecart(cart) = &mut e.data
        && let Some(sp) = cart.spawner.as_mut()
    {
        sp.spawner = s;
        server.level_mut(level_id).world_ticks.random = random;
    }
}
