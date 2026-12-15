//! Vehicles — boats (`AbstractBoat`) and minecarts (`AbstractMinecart`).
//!
//! Vanilla anchors (26.3): `world/entity/vehicle/boat/AbstractBoat`
//! (float/control/status/paddle), `.../boat/AbstractChestBoat` (27-slot
//! container), `.../minecart/{AbstractMinecart,OldMinecartBehavior,Minecart,
//! MinecartChest,MinecartFurnace,MinecartHopper,AbstractMinecartContainer} Java`
//! and `VehicleEntity` (the hurt/hurtDir/damage synched triple +
//! destroy/drop).
//!
//! Layout: [`boat`] owns the per-tick boat physics, [`minecart`] the rail
//! behaviour; this module holds the shared helpers (collision-box math, water
//! predicates, `Entity.push`, input conversion) and the vehicle half of the
//! ride plumbing (`handle_move_vehicle`, `handle_paddle_boat`).

use crate::host::WorldOps as _;
pub mod boat;
pub mod minecart;
pub mod dismount;
pub mod interact;

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use beichen_player::GAMEMODE_SPECTATOR;
use mc_physics::AabbExt;

use beichen_player::shared_flags;
use beichen_player::conn::ConnExt;
use mc_protocol::packets::play_clientbound_world as wp;

use beichen_player::entity::store::{EntData, EntityKind};

/// `Entity.move`'s `restituteMovementAfterCollisions` (`Entity`) for a boat or a minecart. Neither
/// has bounciness, so a blocked axis's velocity becomes `±0.0` (`movementAfterBounce` with `restitution` 0) and the rest is
/// kept. `vel` is `getDeltaMovement()` when the move ran, `delta` the move's argument, `clipped` the movement `collide`
/// returned, `feet` the box bottom after the move (the block below that affects the move). Returns the new velocity.
pub fn restitute_after_vehicle_move<G: mc_physics::BlockGetter>(
    getter: &G,
    feet: Vec3,
    vel: Vec3,
    delta: Vec3,
    clipped: Vec3,
    gravity: f64,
    air_drag: f64,
) -> Vec3 {
    let coll = mc_physics::MoveCollisions::from_move(delta, clipped);
    if !coll.should_restitute(delta) {
        return vel;
    }
    let inp = mc_physics::BounceInput {
        suppressing_bounce: false,
        entity_bounciness: 0.0,
        gravity,
        air_drag,
        effect_block_restitution: mc_physics::fluid::block_bounce_restitution(feet, getter),
        is_living: false,
        effect_block_suppresses: false,
    };
    mc_physics::restitute_movement_after_collisions(&inp, vel, clipped, coll).0
}

/// The store entities of `level` in `area`'s broad-phase cells (`EntityStore::nearby_entity_eids`), in the store's
/// walk order, so each caller's exact box test sees the candidates a whole-store walk would, in the same order. The
/// query is a superset of the boxes that intersect `area`, so the caller keeps its own predicate.
pub fn nearby_store_eids(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, area: Aabb) -> Vec<i32> {
    let store = &mut server.level_mut(level).entities;
    let mut eids = Vec::new();
    store.nearby_entity_eids(area, &mut eids);
    eids.sort_by_key(|&eid| store.position_of(eid));
    eids
}

/// `AABB` of a store entity from its physics-center `pos`.
pub fn entity_aabb_of(kind: EntityKind, pos: Vec3) -> Aabb {
    let (w, h) = kind.dims();
    Aabb::new(
        pos.x - w as f64 / 2.0,
        pos.y - h as f64 / 2.0,
        pos.z - w as f64 / 2.0,
        pos.x + w as f64 / 2.0,
        pos.y + h as f64 / 2.0,
        pos.z + w as f64 / 2.0,
    )
}

/// `FluidState.is(FluidTags.WATER)` — the extractor's `waterlogged` predicate
/// covers both water blocks and waterlogged states.
#[inline]
pub fn is_water(state: BlockState) -> bool {
    state.physics().waterlogged
}

/// `Player.getLastClientMoveIntent` (`ServerPlayer`):
/// `getInputVector((left-right, 0, forward-backward), 1.0, yRot)`.
pub fn client_move_intent(
    forward: bool,
    backward: bool,
    left: bool,
    right: bool,
    y_rot: f32,
) -> Vec3 {
    let left_intent = if left == right {
        0.0
    } else if left {
        1.0
    } else {
        -1.0
    };
    let forward_intent = if forward == backward {
        0.0
    } else if forward {
        1.0
    } else {
        -1.0
    };
    // `Entity.getInputVector(input, speed, yRot)`.
    let input = Vec3::new(left_intent, 0.0, forward_intent);
    let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
    if len_sqr < 1.0e-7 {
        return Vec3::ZERO;
    }
    let s = if len_sqr > 1.0 { 1.0 / len_sqr.sqrt() } else { 1.0 };
    let (sx, sz) = (input.x * s, input.z * s);
    let rad = y_rot * 0.017_453_292_f32;
    let sin = f64::from(mc_rules::mth::sin(f64::from(rad)));
    let cos = f64::from(mc_rules::mth::cos(f64::from(rad)));
    Vec3::new(sx * cos - sz * sin, 0.0, sz * cos + sx * sin)
}

/// `Entity.push(Entity)` (`Entity`) between two store entities
/// (one of which may be a player). Both are pushable in the port whenever the
/// vanilla override would be true (players/mobs/boats/minecarts).
pub fn push_pair(server: &mut beichen_state::ServerState, this: i32, other: i32) {
    let (Some(this_pos), Some(other_pos)) = (
        entity_pos(server, this),
        entity_pos(server, other),
    ) else {
        return;
    };
    let xa = other_pos.x - this_pos.x;
    let za = other_pos.z - this_pos.z;
    let mut dd = xa.abs().max(za.abs());
    if dd < 0.009_999_999_776_482_582 {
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
    xa *= 0.050_000_000_745_058_06;
    za *= 0.050_000_000_745_058_06;
    if !is_vehicle(server, this) && is_pushable(server, this) {
        add_push(server, this, -xa, 0.0, -za);
    }
    if !is_vehicle(server, other) && is_pushable(server, other) {
        add_push(server, other, xa, 0.0, za);
    }
}

pub fn entity_pos(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(p.pos);
    }
    server.entity_of(eid).map(|e| e.pos)
}

/// `Entity.isVehicle()` — any passenger aboard.
pub fn is_vehicle(server: &beichen_state::ServerState, eid: i32) -> bool {
    if server.players().players.contains_key(&eid) {
        return false;
    }
    server
        .entity_of(eid)
        .map(|e| !e.passengers.is_empty())
        .unwrap_or(false)
}

/// `Entity.isPushable()` — `LivingEntity`/boat/minecart true, everything else
/// false (`Entity`, `AbstractBoat`,
/// `AbstractMinecart`).
///
/// The living clause (26.3, `LivingEntity`) is `false` when
/// `!isAlwaysTicking() && level instanceof ServerLevel && !isPositionEntityTicking(
/// blockPosition())`, else `isAlive() && !isSpectator() && !onClimbable()`.
/// `Player.isAlwaysTicking` is true (`Player`), so a player skips the
/// entity-ticking clause; mobs and every other living entity take it
/// (`Entity.isAlwaysTicking`, `Entity`).
pub fn is_pushable(server: &beichen_state::ServerState, eid: i32) -> bool {
    is_pushable_inner(server, eid, false)
}

/// Same as [`is_pushable`], except entities on a climbable block still count
/// (Paper `collisions.fix-climbing-bypassing-cramming-rule`).
pub fn is_pushable_ignoring_climbable(server: &beichen_state::ServerState, eid: i32) -> bool {
    is_pushable_inner(server, eid, true)
}

fn is_pushable_inner(
    server: &beichen_state::ServerState,
    eid: i32,
    ignore_climbable: bool,
) -> bool {
    if let Some(p) = server.players().players.get(&eid) {
        let spectator = p.gamemode == GAMEMODE_SPECTATOR;
        if p.dead || spectator {
            return false;
        }
        if ignore_climbable {
            return true;
        }
        let feet = BlockPos::new(p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32);
        let fall_flying = p.shared_flag_bits & shared_flags::FALL_FLYING != 0;
        let world = &server.level(p.level).world;
        return !living_on_climbable(world, feet, spectator, fall_flying);
    }
    if server.entity_of(eid).is_some_and(|e| !e.collidable) {
        return false;
    }
    match server.entity_of(eid) {
        // `Creaking.isPushable` (`Creaking`): `super.isPushable() && canMove()`.
        Some(e) => match &e.data {
            EntData::Mob(m) => {
                use beichen_player::entity::living::MobVariant;
                // `Bat.isPushable` (`Bat`) is false.
                if matches!(m.variant, MobVariant::Bat { .. }) {
                    return false;
                }
                // `AbstractHorse.isPushable` (`AbstractHorse`) is `!isVehicle()`, with
                // no living clause. Camel (`Camel`), Llama and TraderLlama
                // (`AbstractChestedHorse`) extend `AbstractHorse`.
                if matches!(
                    m.variant,
                    MobVariant::Horse { .. }
                        | MobVariant::Donkey { .. }
                        | MobVariant::Mule { .. }
                        | MobVariant::SkeletonHorse { .. }
                        | MobVariant::ZombieHorse { .. }
                        | MobVariant::Camel { .. }
                        | MobVariant::Llama { .. }
                        | MobVariant::TraderLlama { .. }
                ) {
                    return !is_vehicle(server, eid);
                }
                let (_, h) = m.dims();
                let feet = BlockPos::new(
                    e.pos.x.floor() as i32,
                    (e.pos.y - h as f64 / 2.0).floor() as i32,
                    e.pos.z.floor() as i32,
                );
                let world = &server.level(e.level).world;
                // `level.isPositionEntityTicking(blockPosition())` = `canPositionTick` (the
                // chunk is `Visibility.TICKING`) && `inEntityTickingRange` (`ServerLevel`).
                let cp = ChunkPos::new(feet.x >> 4, feet.z >> 4);
                if !(world.is_ticking(cp) && world.is_entity_ticking(cp)) {
                    return false;
                }
                let climbable = if ignore_climbable {
                    false
                } else {
                    match beichen_state::entity_util::spider_on_climbable(m) {
                        Some(flag) => flag,
                        None => living_on_climbable(world, feet, false, m.living.fall_flying),
                    }
                };
                // `Warden.isPushable` (`Warden`): `!isDiggingOrEmerging() && super`.
                let warden_busy = matches!(
                    m.variant,
                    MobVariant::Warden { pose, .. } if pose == beichen_player::pose::DIGGING || pose == beichen_player::pose::EMERGING
                );
                m.living.health > 0.0
                    && !climbable
                    && !warden_busy
                    && !matches!(m.variant, MobVariant::Creaking { can_move: false, .. })
            }
            EntData::Boat(_) | EntData::Minecart(_) | EntData::MinecartTnt { .. } => true,
            _ => false,
        },
        None => false,
    }
}

/// `LivingEntity.onClimbable` (`LivingEntity`) minus the
/// `lastClimbablePos` side effect: a spectator is never on a climbable; a
/// gliding entity passes through `#can_glide_through`; `#climbable` blocks and
/// an open trapdoor with a ladder below it facing the same way
/// (`trapdoorUsableAsLadder`, `LivingEntity`) climb. `feet` is
/// `blockPosition()`.
pub fn living_on_climbable(
    world: &beichen_world::World,
    feet: BlockPos,
    spectator: bool,
    fall_flying: bool,
) -> bool {
    use beichen_world::blocks::prop;
    if spectator {
        return false;
    }
    let state = world.block_state(feet);
    if fall_flying && state.block().is_in_tag("minecraft:can_glide_through") {
        return false;
    }
    if state.block().is_in_tag("minecraft:climbable") {
        return true;
    }
    if state.block().name().ends_with("trapdoor") && prop(state, "open") == Some("true") {
        let below = world.block_state(BlockPos::new(feet.x, feet.y - 1, feet.z));
        return below.block().name() == "minecraft:ladder"
            && prop(below, "facing") == prop(state, "facing");
    }
    false
}

/// `AbstractBoat.canVehicleCollide` (`AbstractBoat`) — the
/// `canCollideWith` of both vehicle families
/// (`AbstractBoat`, `AbstractMinecart`):
/// `(entity.canBeCollidedWith(vehicle) || entity.isPushable()) &&
/// !vehicle.isPassengerOfSameVehicle(entity)`.
///
/// `Entity.canBeCollidedWith` is false everywhere except boats and carts
/// (`Entity`, `AbstractBoat`), so the predicate
/// reduces to "pushable, except when sharing a root vehicle".
pub fn can_vehicle_collide(
    server: &beichen_state::ServerState,
    vehicle: i32,
    other: &beichen_player::entity::store::NonPlayerEntity,
) -> bool {
    let can_be_collided_with = matches!(
        other.data,
        EntData::Boat(_) | EntData::Minecart(_) | EntData::MinecartTnt { .. }
    );
    if !can_be_collided_with && !is_pushable(server, other.eid) {
        return false;
    }
    root_vehicle(server, vehicle) != root_vehicle(server, other.eid)
}

/// `Entity.isPassengerOfSameVehicle` (`Entity`): same root of
/// the passenger chain.
pub fn root_vehicle(server: &beichen_state::ServerState, eid: i32) -> i32 {
    let mut cur = eid;
    for _ in 0..32 {
        match crate::passengers::vehicle_of(server, cur) {
            Some(v) => cur = v,
            None => break,
        }
    }
    cur
}

/// `Entity.push(x, y, z)` — add the finite impulse to the entity's delta.
pub fn add_push(server: &mut beichen_state::ServerState, eid: i32, x: f64, y: f64, z: f64) {
    if !(x.is_finite() && y.is_finite() && z.is_finite()) {
        return;
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.delta.x += x;
        p.delta.y += y;
        p.delta.z += z;
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel.x += x;
        e.vel.y += y;
        e.vel.z += z;
    }
}

/// The vehicle a player controls (`Entity.getRootVehicle` +
/// `getControllingPassenger`): the player's root vehicle when the raw
/// passenger match holds. Only one hop is modelled (vehicles have riders,
/// riders of riders do not occur in this port).
pub fn controlled_vehicle(server: &beichen_state::ServerState, player_id: i32) -> Option<i32> {
    let vehicle = server.players().players.get(&player_id)?.vehicle?;
    let v = server.entity_of(vehicle)?;
    if v.passengers.first().copied() == Some(player_id) {
        Some(vehicle)
    } else {
        None
    }
}

/// `ServerPlayer.trackEnteredOrExitedLavaOnVehicle`
/// (`ServerPlayer`): while the ridden vehicle sits in lava, the
/// first tick records the player's position; every later in-lava tick
/// re-triggers `RIDE_ENTITY_IN_LAVA` with that start. Dismounting or leaving
/// the lava clears the record. Runs once per player tick (vanilla calls it
/// from `ServerPlayer.tick`).
pub fn track_entered_or_exited_lava_on_vehicle(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((vehicle, pos, recorded)) = server
        .players().players
        .get(&eid)
        .map(|p| (p.vehicle, p.pos, p.entered_lava_on_vehicle_position))
    else {
        return;
    };
    let in_lava = vehicle.is_some_and(|v| crate::entities::entity_in_lava(server, v));
    if vehicle.is_some() && in_lava {
        match recorded {
            None => {
                if let Some(p) = server.players_mut().players.get_mut(&eid) {
                    p.entered_lava_on_vehicle_position = Some(pos);
                }
            }
            Some(start) => {
                // `CriteriaTriggers.RIDE_ENTITY_IN_LAVA_TRIGGER.trigger(this,
                // this.enteredLavaOnVehiclePosition)`.
                if crate::advancements::listening(
                    server,
                    eid,
                    mc_advancements::TriggerKind::RideEntityInLava,
                ) {
                    crate::advancements::ride_entity_in_lava(
                        server,
                        eid,
                        [start.x, start.y, start.z],
                    );
                }
            }
        }
    }
    if recorded.is_some() && (vehicle.is_none() || !in_lava) {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.entered_lava_on_vehicle_position = None;
        }
    }
}

/// `ClientboundMoveVehiclePacket.fromEntity` to the player's own connection.
pub fn send_move_vehicle(server: &beichen_state::ServerState, player_id: i32, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let Some(p) = server.players().players.get(&player_id) else { return };
    let _ = &p.conn;
    let feet = e.feet_pos();
    p.conn.send(
        wp::MoveVehicle::ID,
        &wp::MoveVehicle {
            position: feet,
            y_rot: e.y_rot,
            x_rot: e.x_rot,
        },
    );
}

/// True when `kind` is in the boat tag
/// `minecraft:entity_type#cannot_be_pushed_onto_boats`
/// (`EntityTypeTags.CANNOT_BE_PUSHED_ONTO_BOATS`).
pub fn cannot_be_pushed_onto_boats(kind: EntityKind) -> bool {
    type_cannot_be_pushed_onto_boats(kind.type_name())
}

/// [`cannot_be_pushed_onto_boats`] by entity type name: players are not store entities, so the boat's boarding pass asks
/// for `minecraft:player` by name (the tag lists it first, so a player is pushed, never seated).
pub fn type_cannot_be_pushed_onto_boats(name: &str) -> bool {
    mc_data::tags::sorted("minecraft:entity_type", "minecraft:cannot_be_pushed_onto_boats")
        .map(|ids| {
            ids.iter()
                .any(|id| mc_data::registry::entry_name("minecraft:entity_type", *id as i32) == Some(name))
        })
        .unwrap_or(false)
}

/// `ServerGamePacketListenerImpl.noBlocksAround` for a PLAYER:
/// every block state in the player box inflated `(0.0625, -0.55, 0.0625)` is
/// air. [`no_blocks_around`] is the store-entity variant; a player lives in
/// `server.players`, so `entity_of` returns `None` for it and that helper would
/// always answer `false`.
pub fn no_blocks_around_player(
    server: &beichen_state::ServerState,
    eid: i32,
    pose_id: i32,
    pos: mc_data::math::Vec3,
) -> bool {
    let mut aabb = beichen_player::movement::player_box(pose_id, pos).inflated(0.0625, 0.0625, 0.0625);
    aabb.min_y -= 0.55;
    // A player has no store entity, so its level comes from the player table.
    let Some(p) = server.players().players.get(&eid) else { return false };
    scan_air(server, p.level.0 as usize, aabb)
}

/// `ServerGamePacketListenerImpl.noBlocksAround`: every block
/// state in the box inflated `(0.0625, -0.55, 0.0625)` is air.
pub fn no_blocks_around(server: &beichen_state::ServerState, eid: i32) -> bool {
    // A player is handled by [`no_blocks_around_player`], which takes the
    // POSE's box (`getDimensions(pose)`: 0.6 tall while swimming or crawling,
    // not the type's standing 1.8).
    let Some(e) = server.entity_of(eid) else { return false };
    let mut aabb = entity_aabb_of(e.kind, e.pos).inflated(0.0625, 0.0625, 0.0625);
    aabb.min_y -= 0.55;
    // The ENTITY's own level — a mob in the Nether must not scan the overworld.
    scan_air(server, e.level.0 as usize, aabb)
}

/// Every block cell in `aabb` is air in `level`.
fn scan_air(server: &beichen_state::ServerState, level: usize, aabb: mc_data::math::Aabb) -> bool {
    let world = &server.worlds().levels[level].world;
    let x0 = aabb.min_x.floor() as i32;
    let x1 = (aabb.max_x - 1.0e-7).floor() as i32;
    let y0 = aabb.min_y.floor() as i32;
    let y1 = (aabb.max_y - 1.0e-7).floor() as i32;
    let z0 = aabb.min_z.floor() as i32;
    let z1 = (aabb.max_z - 1.0e-7).floor() as i32;
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                if !world.block_state(BlockPos::new(x, y, z)).is_air() {
                    return false;
                }
            }
        }
    }
    true
}

/// `ServerGamePacketListenerImpl.isEntityCollidingWithAnythingNew`
/// : the target box collides with a block the old (deflated) box
/// does not.
///
/// The port approximates vanilla's per-shape loop with a whole-box test:
/// reject when the target box collides while the pre-move box did not (a
/// shape the old box already overlapped cannot be told apart from a new one
/// without exposing the raw shape list from `collide`).
pub fn colliding_with_anything_new(
    server: &beichen_state::ServerState,
    eid: i32,
    old_box: Aabb,
    target: Vec3,
) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let world = &server.level(e.level).world;
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    // The target box is the same box `entity_aabb_of` derives, at the
    // packet position.
    let (w, h) = e.kind.dims();
    let target_box = Aabb::new(
        target.x - w as f64 / 2.0,
        target.y - h as f64 / 2.0,
        target.z - w as f64 / 2.0,
        target.x + w as f64 / 2.0,
        target.y + h as f64 / 2.0,
        target.z + w as f64 / 2.0,
    );
    let new_blocked = mc_physics::box_collides(target_box.deflated(1.0e-5, 1.0e-5, 1.0e-5), &getter, &[], None);
    if !new_blocked {
        return false;
    }
    let old_blocked = mc_physics::box_collides(old_box.deflated(1.0e-5, 1.0e-5, 1.0e-5), &getter, &[], None);
    !old_blocked
}

/// `Vec3.lengthSqr()`.
#[inline]
pub fn len_sqr(v: Vec3) -> f64 {
    v.x * v.x + v.y * v.y + v.z * v.z
}

/// `Vec3.horizontalDistanceSqr()`.
#[inline]
pub fn horiz_len_sqr(v: Vec3) -> f64 {
    v.x * v.x + v.z * v.z
}

/// `Vec3.horizontalDistance()`.
#[inline]
pub fn horiz_len(v: Vec3) -> f64 {
    horiz_len_sqr(v).sqrt()
}

/// `Vec3.normalize()` (`Vec3`): the degenerate guard is
/// `dist < 9.999999747378752E-6` (a float-rounded 1e-5), not 1e-4 — the
/// minecart facing gate is a hard 0.800000011920929 threshold, so the exact
/// guard matters.
#[inline]
pub fn normalize(v: Vec3) -> Vec3 {
    let l = len_sqr(v).sqrt();
    if l < 9.999_999_747_378_752e-6 {
        Vec3::ZERO
    } else {
        Vec3::new(v.x / l, v.y / l, v.z / l)
    }
}

/// `AbstractHorse` family test for seat caps and dismount search.
pub fn is_horse_family(type_name: &str) -> bool {
    matches!(
        type_name,
        "minecraft:horse"
            | "minecraft:donkey"
            | "minecraft:mule"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse"
            | "minecraft:llama"
            | "minecraft:trader_llama"
            | "minecraft:camel"
    )
}

/// `Entity.getControllingPassenger()` as a player id: the player that steers `eid`, `None` when the entity has no
/// controller or the controller is not a player. A boat's controller is its first passenger when that is a player
/// (`AbstractBoat`); the saddled mounts follow their own `getControllingPassenger` (`AbstractHorse`,
/// `Pig`/`Strider`, `HappyGhast`, `AbstractNautilus`). A minecart, an item or any other entity has none
/// (`Entity.getControllingPassenger` is `null`).
pub fn controlling_player(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    if matches!(e.data, EntData::Boat(_)) {
        let first = e.passengers.first().copied()?;
        return server.players().players.contains_key(&first).then_some(first);
    }
    server.controlling_mob_player(eid)
}

/// `SculkShriekerBlock.stepOn` through `SculkShriekerBlockEntity.tryGetPlayer` (`SculkShriekerBlock`,
/// `SculkShriekerBlockEntity`): an entity standing on a shrieker whose CONTROLLING PASSENGER is a player
/// shrieks it for that player. The shared `step_on` table covers the entity that is itself a player.
pub fn controller_steps_on_shrieker(server: &mut beichen_state::ServerState, eid: i32) {
    // A controller needs a passenger: skip the type matching for every unridden entity (this runs per grounded mob per tick).
    if server.entity_of(eid).is_none_or(|e| e.passengers.is_empty()) {
        return;
    }
    let Some(player) = controlling_player(server, eid) else { return };
    let Some(e) = server.entity_of(eid) else { return };
    if !e.on_ground {
        return;
    }
    let on_pos = beichen_world::blocks::step_on::on_pos_legacy(e.feet_pos());
    let level = server.entity_level(eid);
    if server.level(level).world.block_state(on_pos).block().name() == "minecraft:sculk_shrieker" {
        beichen_world::sculk_shrieker::try_shriek(&mut server.level_ctx(level), on_pos, Some(player));
    }
}

/// `Entity.applyEffectsFromBlocks`'s `stepOn` call (`Entity`) for a boat or a minecart: while on the ground
/// the supporting cell (`getOnPosLegacy`, feet − 0.2) runs its block's `stepOn` — the sculk sensor's STEP vibration, the
/// slime block's damping — and a shrieker under a vehicle with a player at the controls shrieks
/// ([`controller_steps_on_shrieker`]). Neither vehicle is a `LivingEntity`, so the magma arm never fires.
pub fn vehicle_step_on(server: &mut beichen_state::ServerState, eid: i32) {
    use beichen_world::blocks::step_on;
    let Some(e) = server.entity_of(eid) else { return };
    if !e.on_ground || e.removed {
        return;
    }
    let (feet, delta) = (e.feet_pos(), e.vel);
    let entity_type_name = e.kind.type_name();
    let level = server.entity_level(eid);
    let on_pos = step_on::on_pos_legacy(feet);
    let state = server.level(level).world.block_state(on_pos);
    let effect = step_on::step_on(
        &mut server.level_ctx(level),
        on_pos,
        state,
        step_on::Stepper {
            stepping_carefully: false,
            living: false,
            player: false,
            warden: false,
            entity_type_name,
            delta,
            position: feet,
            entity: eid,
        },
    );
    beichen_combat::health::apply_step_on_effect(server, eid, feet, effect);
    controller_steps_on_shrieker(server, eid);
}
