//! Mount / dismount / rider-follow plumbing — port of `Entity.startRiding` /
//! `stopRiding` (`vanilla-reference:
//! 2447-2545`), `Entity.rideTick` / `positionRider` (`Entity`),
//! `Player.rideTick` (`Player`), the per-vehicle
//! `canAddPassenger` / `getPassengerAttachmentPoint` overrides
//! (`AbstractBoat`, `AbstractMinecart`) and
//! `LivingEntity.dismountVehicle` → `getDismountLocationForPassenger`
//! (`LivingEntity`).
//!
//! Vanilla keeps the link on both ends: the vehicle's `Entity.passengers`
//! list and the passenger's `Entity.vehicle` field. `ServerEntity.sendChanges`
//! diffs the passenger set and broadcasts `ClientboundSetPassengersPacket`
//! (`ServerEntity`, `ClientboundSetPassengersPacket`).
//! Our engine mirrors both ends (`NonPlayerEntity.passengers` /
//! `NonPlayerEntity.vehicle`, `Player.vehicle`); [`tick_riders`], run once
//! per tick right after `gameplay::entities::tick`, re-seats every passenger
//! and handles sneak/death/removal dismounts.
//!
//! Seat counts are per-vehicle: the `Entity` default is one
//! (`Entity`), boats allow `getMaxPassengers()` (2; chest
//! boats 1, `AbstractBoat`), horses 2 in the equine port.

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use bytes::Bytes;
use mc_data::math::Vec3;
use mc_protocol::Encode;
use mc_protocol::packets::play_clientbound_world as wp;

use beichen_player::entity::store::{EntData, NonPlayerEntity};
use crate::entities::send_entity_packet_to_trackers;
use crate::vehicle::dismount;
use beichen_player::conn::ConnExt;
use beichen_world::LevelAccess as _;
use beichen_player::entity::living::MobVariant;
use beichen_state::misc_state::SoundSource;

/// `Entity.startRiding(vehicle, force = true)` (`Entity`):
/// `force` skips `canRide`/`canAddPassenger`, but the "already riding this
/// vehicle" early-out and the vehicle-chain cycle check still apply.
///
/// `passenger` is a player or non-player eid; `vehicle` must be a live
/// non-player entity with a free seat. Sends `ClientboundSetPassengers` to
/// the vehicle's tracking viewers and, when a player mounted, to that
/// player's own connection. Returns `true` when the link was made.
pub fn mount(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) -> bool {
    mount_impl(server, passenger, vehicle, false)
}

/// Like [`mount`], with `force = true` (`/ride mount`): skips `canRide` and
/// `canAddPassenger` seat limits while preserving self/player-vehicle/cycle
/// checks and `EntityMountEvent`.
pub fn mount_forced(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) -> bool {
    mount_impl(server, passenger, vehicle, true)
}

fn mount_impl(
    server: &mut beichen_state::ServerState,
    passenger: i32,
    vehicle: i32,
    force: bool,
) -> bool {
    if passenger == vehicle {
        return false;
    }
    // Vehicles are non-player entities in this slice.
    if server.players().players.contains_key(&vehicle) {
        return false;
    }
    let passenger_is_player = server.players().players.contains_key(&passenger);
    if !passenger_is_player && server.entity_of(passenger).is_none() {
        return false;
    }
    // `canRide(vehicle)`: `!isShiftKeyDown() && boardingCooldown <= 0`
    // (`Entity`; gate call `Entity`); `boardingCooldown` is set by
    // `removePassenger` (`Entity`). Skipped when `force` is true.
    if !force && passenger_is_player {
        let can_ride = server
            .players().players
            .get(&passenger)
            .map(|p| !p.input_shift && p.boarding_cooldown <= 0)
            .unwrap_or(false);
        if !can_ride {
            return false;
        }
    }
    // `canAddPassenger` per vehicle kind (skipped when `force` is true).
    if !force && !can_add_passenger(server, vehicle, passenger) {
        return false;
    }
    // `entityToRide == this.vehicle` → already riding it (`Entity`).
    if vehicle_of(server, passenger) == Some(vehicle) {
        return false;
    }
    // Cycle walk (`Entity`): mounting onto one's own
    // passenger chain would deadlock both entities.
    let mut cursor = Some(vehicle);
    let mut depth = 0u32;
    while let Some(v) = cursor {
        if v == passenger {
            return false;
        }
        depth += 1;
        if depth > 64 {
            break;
        }
        cursor = vehicle_of(server, v);
    }
    // Paper `EntityMountEvent`, before leaving the old vehicle or changing either link.
    if !crate::entity_events::allowed(server,
        crate::entity_events::EntityAction::Mount { entity: passenger, vehicle })
    {
        return false;
    }
    // Vanilla first leaves the current vehicle (`Entity`).
    if vehicle_of(server, passenger).is_some() {
        dismount(server, passenger);
    }
    // `this.vehicle = entityToRide` + `entityToRide.addPassenger(this)`
    // (`Entity`): the link is written but the rider is NOT
    // moved — vanilla only reseats it in `Entity.rideTick` → `positionRider`
    // (`Entity`), which this port runs as `tick_riders`. Until
    // then the rider keeps its old position, so the mount tick's
    // `checkDespawn` measures it where it stood (`ServerLevel`),
    // and a packet that lands mid-tick seats the rider on the next tick
    // exactly like vanilla.
    server.mob_ai_players_changed();
    if passenger_is_player {
        if let Some(p) = server.players_mut().players.get_mut(&passenger) {
            p.vehicle = Some(vehicle);
            // `Entity.rideTick` zeroes the rider's own movement
            // (`Entity`); the vehicle owns the motion.
            p.delta = Vec3::default();
            // A rider never counts as standing on the ground itself: the
            // vehicle owns ground contact (`MoveVehicle` updates the mount's
            // `on_ground`; projectile/item-use reads the rider's as false).
            p.on_ground = false;
            // `startRiding` → `setPose(Pose.STANDING)` (`Entity`).
            p.pose = beichen_player::pose::STANDING;
            p.meta_dirty = true;
        }
    } else if let Some(e) = server.entity_of_mut(passenger) {
        e.vehicle = Some(vehicle);
        e.vel = Vec3::default();
    }
    let first_is_player = server
        .entity_of(vehicle)
        .and_then(|v| v.passengers.first().copied())
        .map(|p| server.players().players.contains_key(&p))
        .unwrap_or(false);
    // `HappyGhast.addPassenger` (`HappyGhast`, 26.3): the FIRST
    // rider into an empty seat plays `HARNESS_GOGGLES_DOWN` — the harness
    // goggles slide down when someone climbs on. 26.3 routed it through
    // `Entity.playSound(SoundEvent)` (`Entity`), which honours
    // `isSilent()`; 26.2 called `level.playSound` directly and played even for
    // a silent ghast.
    let ghast_first_rider = server.entity_of(vehicle).is_some_and(|v| {
        v.passengers.is_empty()
            && matches!(&v.data, EntData::Mob(mob) if mob.type_name() == "minecraft:happy_ghast")
            && !v.silent
    });
    if let Some(v) = server.entity_of_mut(vehicle) {
        // `Entity.addPassenger` (`Entity`): a player mounts in
        // the first seat unless a player already sits there.
        if passenger_is_player && !first_is_player && !v.passengers.is_empty() {
            v.passengers.insert(0, passenger);
        } else {
            v.passengers.push(passenger);
        }
    }
    // `HappyGhast.addPassenger` still-timeout clamp (`HappyGhast`).
    server.mob_block_event(crate::host::MobBlockEvent::HappyGhastPassengerAdded { vehicle });
    if ghast_first_rider {
        let pos = server.entity_of(vehicle).map(|v| v.pos).unwrap_or_default();
        crate::entities::broadcast_sound(
            server,
            server.entity_level(vehicle),
            "minecraft:entity.happy_ghast.harness_goggles_down",
            pos,
            SoundSource::Hostile,
            1.0,
            1.0,
        );
    }
    // Send `SetPassengers` BEFORE `seat_player_on_mount` so the client attaches
    // to the vehicle first and then applies the clamped rotation / seat
    // teleport, matching `dismount_from`.
    broadcast_set_passengers(
        server,
        vehicle,
        if passenger_is_player { Some(passenger) } else { None },
    );
    if passenger_is_player {
        seat_player_on_mount(server, passenger, vehicle);
    }
    server.players_mut().tracker.mark_riders_dirty(vehicle);
    // `this.level().gameEvent(this, GameEvent.ENTITY_MOUNT, this.vehicle
    // .position)` (`Entity`) — the rider is the source and the
    // event posts at the vehicle's position, after the passenger packet.
    if let Some(v) = server.entity_of(vehicle) {
        let (level, vpos) = (v.level, v.pos);
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::ENTITY_MOUNT,
            vpos,
            beichen_world::game_event::GameEventCtx::of_source(Some(passenger)),
        );
    }
    // `Entity.startRiding` (`Entity`): every ServerPlayer in the
    // vehicle's indirect passenger chain (the new rider included) fires
    // `started_riding`.
    let mut chain: Vec<i32> = vec![vehicle];
    let mut riders: Vec<i32> = Vec::new();
    while let Some(v) = chain.pop() {
        if let Some(e) = server.entity_of(v) {
            for &r in &e.passengers {
                if server.players().players.contains_key(&r) {
                    riders.push(r);
                }
                chain.push(r);
            }
        }
    }
    for r in riders {
        crate::advancements::started_riding(server, r);
    }
    // `Mob.startRiding` (`Mob`): a mob that just mounted
    // drops its leash.
    if !passenger_is_player
        && server
            .entity_of(passenger)
            .map(|e| crate::leash::leash_of(e).is_some())
            .unwrap_or(false)
    {
        crate::leash::drop_leash(server, passenger, true);
    }
    true
}

/// Bukkit `player.addPassenger(rider)` with a player as the vehicle (GSit's PlayerSit,
/// `ChickenFightScen`'s ride): `Entity.startRiding`'s link (`Entity`) onto a
/// player, which vanilla never makes itself (`/ride` refuses player vehicles) but whose seat,
/// eject and dismount paths [`tick_riders`], [`dismount_from`] and [`broadcast_set_passengers`]
/// already carry. `passenger` may be a player or a non-player entity; the vehicle takes one rider
/// (`Entity.canAddPassenger`'s default), so riders stack by riding each other. The `canRide`
/// gate (not sneaking, no boarding cooldown), the cycle walk and Paper's `EntityMountEvent`
/// apply as in [`mount`]. Returns `true` when the link was made.
pub fn mount_on_player(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) -> bool {
    if passenger == vehicle {
        return false;
    }
    let Some((vehicle_level, vehicle_dead, vehicle_free)) =
        server.players().players.get(&vehicle).map(|v| (v.level, v.dead, v.passengers.is_empty()))
    else {
        return false;
    };
    if vehicle_dead || !vehicle_free {
        return false;
    }
    let passenger_is_player = server.players().players.contains_key(&passenger);
    let passenger_level = if passenger_is_player {
        let Some(p) = server.players().players.get(&passenger) else { return false };
        if p.dead || p.input_shift || p.boarding_cooldown > 0 {
            return false;
        }
        p.level
    } else {
        match server.entity_of(passenger) {
            Some(e) if !e.removed => e.level,
            _ => return false,
        }
    };
    if passenger_level != vehicle_level || vehicle_of(server, passenger).is_some() {
        return false;
    }
    let mut cursor = Some(vehicle);
    let mut depth = 0u32;
    while let Some(v) = cursor {
        if v == passenger {
            return false;
        }
        depth += 1;
        if depth > 64 {
            break;
        }
        cursor = vehicle_of(server, v);
    }
    if !crate::entity_events::allowed(server,
        crate::entity_events::EntityAction::Mount { entity: passenger, vehicle })
    {
        return false;
    }
    server.mob_ai_players_changed();
    if passenger_is_player {
        if let Some(p) = server.players_mut().players.get_mut(&passenger) {
            p.vehicle = Some(vehicle);
            p.delta = Vec3::default();
            p.on_ground = false;
            // `startRiding` → `setPose(Pose.STANDING)` (`Entity`).
            p.pose = beichen_player::pose::STANDING;
            p.meta_dirty = true;
        }
    } else if let Some(e) = server.entity_of_mut(passenger) {
        e.vehicle = Some(vehicle);
        e.vel = Vec3::default();
    }
    if let Some(v) = server.players_mut().players.get_mut(&vehicle) {
        v.passengers.push(passenger);
    }
    broadcast_set_passengers(server, vehicle, passenger_is_player.then_some(passenger));
    server.players_mut().tracker.mark_riders_dirty(vehicle);
    if passenger_is_player {
        crate::advancements::started_riding(server, passenger);
    }
    true
}

/// `Entity.removeVehicle` (`Entity`): drop the link on both
/// ends and re-send `ClientboundSetPassengers`, WITHOUT the
/// `LivingEntity.dismountVehicle` repositioning `dismount` does. This is the
/// arm `Entity.teleport` runs for the traveller itself
/// (`Entity`) and for every ejected passenger
/// (`Entity.ejectPassengers`, `Entity` → each rider's
/// `stopRiding`): the transition's `teleportSetPosition` immediately writes
/// the destination over whatever position the dismount search would pick.
pub fn detach(server: &mut beichen_state::ServerState, passenger: i32) {
    let Some(vehicle) = vehicle_of(server, passenger) else {
        return;
    };
    // Players are never armed with the mob `boardingCooldown` (`Entity`'s
    // `removePassenger` cooldown only gates mob passengers): a bucked-off or
    // freshly dismounted player may get straight back on.
    if let Some(p) = server.players_mut().players.get_mut(&passenger) {
        p.vehicle = None;
        p.boarding_cooldown = 0;
    } else if let Some(e) = server.entity_of_mut(passenger) {
        e.vehicle = None;
    }
    if let Some(v) = server.entity_of_mut(vehicle) {
        v.passengers.retain(|&e| e != passenger);
    } else if let Some(v) = server.players_mut().players.get_mut(&vehicle) {
        v.passengers.retain(|&e| e != passenger);
    }
    // `HappyGhast.removePassenger` still-timeout and home (`HappyGhast`).
    server.mob_block_event(crate::host::MobBlockEvent::HappyGhastPassengerRemoved { vehicle });
    // `HappyGhast.removePassenger` (`HappyGhast`, 26.3): once the
    // LAST rider leaves, the goggles slide back up —
    // `this.playSound(SoundEvents.HARNESS_GOGGLES_UP)`
    // (`Entity`, so `isSilent()` suppresses it; 26.2 played it
    // unconditionally through `level.playSound`).
    let ghast_emptied = server.entity_of(vehicle).is_some_and(|v| {
        v.passengers.is_empty()
            && matches!(&v.data, EntData::Mob(mob) if mob.type_name() == "minecraft:happy_ghast")
            && !v.silent
    });
    if ghast_emptied {
        let pos = server.entity_of(vehicle).map(|v| v.pos).unwrap_or_default();
        crate::entities::broadcast_sound(
            server,
            server.entity_level(vehicle),
            "minecraft:entity.happy_ghast.harness_goggles_up",
            pos,
            SoundSource::Hostile,
            1.0,
            1.0,
        );
    }
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&passenger) {
        tr.was_riding = true;
    }
    // `Cushion.removePassenger` (`Cushion`): the rider left a live cushion.
    crate::cushion::passenger_removed(server, vehicle);
    broadcast_set_passengers(server, vehicle, Some(passenger));
    server.players_mut().tracker.mark_riders_dirty(vehicle);
}

/// `Entity.stopRiding` (`Entity` → `removeVehicle`) — drop
/// the link on both ends, re-send `ClientboundSetPassengers` with the
/// remaining riders, and place the passenger at the vehicle's dismount
/// location (`LivingEntity.stopRiding` → `dismountVehicle` →
/// `getDismountLocationForPassenger`, `LivingEntity`).
/// No-op when `passenger` rides nothing.
pub fn dismount(server: &mut beichen_state::ServerState, passenger: i32) {
    let Some(vehicle) = vehicle_of(server, passenger) else {
        return;
    };
    dismount_from(server, passenger, vehicle);
}

/// `Entity.startRiding(newEntity, force = true, sendEventAndTriggers = false)`
/// (`Entity`) — the re-seat `Entity.teleportCrossDimension`
/// runs on every surviving passenger after it re-created the vehicle
/// (`Entity`). `force` skips `canRide`/`canAddPassenger`, so
/// the `boardingCooldown` the eject just set (`Entity`) cannot
/// block it, and no `ENTITY_MOUNT`/`START_RIDING_TRIGGER` fires.
pub fn remount_forced(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) -> bool {
    if passenger == vehicle || server.players().players.contains_key(&vehicle) {
        return false;
    }
    if server.entity_of(vehicle).is_none() {
        return false;
    }
    let passenger_is_player = server.players().players.contains_key(&passenger);
    if !passenger_is_player && server.entity_of(passenger).is_none() {
        return false;
    }
    // `if (entityToRide == this.vehicle) return false;`.
    if vehicle_of(server, passenger) == Some(vehicle) {
        return false;
    }
    // `if (this.isPassenger()) this.stopRiding();` — the
    // eject already cleared it, but a nested rider chain could still hold a
    // seat.
    if vehicle_of(server, passenger).is_some() {
        dismount(server, passenger);
    }
    if passenger_is_player {
        if let Some(p) = server.players_mut().players.get_mut(&passenger) {
            p.vehicle = Some(vehicle);
            p.on_ground = false;
            p.pose = beichen_player::pose::STANDING;
            p.meta_dirty = true;
        }
    } else if let Some(e) = server.entity_of_mut(passenger) {
        e.vehicle = Some(vehicle);
        e.vel = Vec3::default();
    }
    let first_is_player = server
        .entity_of(vehicle)
        .and_then(|v| v.passengers.first().copied())
        .map(|p| server.players().players.contains_key(&p))
        .unwrap_or(false);
    if let Some(v) = server.entity_of_mut(vehicle) {
        // `Entity.addPassenger` (`Entity`): a player mounts in
        // the first seat unless a player already sits there.
        if passenger_is_player && !first_is_player && !v.passengers.is_empty() {
            v.passengers.insert(0, passenger);
        } else {
            v.passengers.push(passenger);
        }
    }
    // Send `SetPassengers` BEFORE `seat_player_on_mount` so the client attaches
    // to the vehicle first and then applies the clamped rotation / seat
    // teleport, matching `dismount_from`.
    broadcast_set_passengers(
        server,
        vehicle,
        if passenger_is_player { Some(passenger) } else { None },
    );
    if passenger_is_player {
        seat_player_on_mount(server, passenger, vehicle);
    }
    server.players_mut().tracker.mark_riders_dirty(vehicle);
    true
}

/// `Entity.positionRider` (`Entity`) for one non-player rider, run at once instead of waiting for the
/// tick's [`tick_riders`] pass: the rider takes the vehicle's seat, its motion is zeroed and its tracker baseline moves
/// with it, so nothing sees it at the position it was loaded with. Used for a rider re-created mid-tick
/// (`Entity.teleportCrossDimension`, `Entity`). The rider's own passengers are seated in turn, each on
/// the level above it (`Entity.positionRider` cascades through `getPassengers`).
pub fn seat_entity_rider(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) {
    let Some(at) = server.entity_of(vehicle).map(|v| seat_pos_of(server, v, passenger)) else {
        return;
    };
    if let Some(e) = server.entity_of_mut(passenger) {
        e.pos = e.feet_to_center(at);
        e.vel = Vec3::default();
    }
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&passenger) {
        tr.codec.set_base(at);
    }
    let nested = server.entity_of(passenger).map(|e| e.passengers.clone()).unwrap_or_default();
    for rider in nested {
        seat_entity_rider(server, rider, passenger);
    }
}

/// `ServerPlayer.startRiding` after `super.startRiding` (`ServerPlayer`): `entityToRide.positionRider(this)`
/// seats the player at the vehicle's seat (`Entity`), then the connection teleports it there with the
/// rotation relative (`Relative.ROTATION`, a zero delta). The client's accept is awaited before its vehicle moves are
/// taken again (`ServerGamePacketListenerImpl.updateAwaitingTeleport`).
fn seat_player_on_mount(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) {
    let Some((seat, boat_y_rot)) = server.entity_of(vehicle).map(|v| {
        let boat_y_rot = matches!(v.data, EntData::Boat(_)).then_some(v.y_rot);
        (seat_pos_of(server, v, passenger), boat_y_rot)
    }) else {
        return;
    };
    let Some(level) = server.players().players.get(&passenger).map(|p| p.level) else {
        return;
    };
    // `AbstractBoat.positionRider` runs `clampRotation` on the rider as well (`AbstractBoat`), so the rotation
    // the connection teleport sends (`Relative.ROTATION`, a zero delta) is the clamped one.
    if let (Some(boat_y_rot), Some(p)) = (boat_y_rot, server.players_mut().players.get_mut(&passenger)) {
        clamp_player_rider_yaw(&mut p.y_rot, boat_y_rot);
    }
    server.teleport_player_keeping_seat(
        passenger,
        level,
        seat,
        0.0,
        0.0,
        mc_protocol::packets::play_clientbound_world::Relatives::Y_ROT
            | mc_protocol::packets::play_clientbound_world::Relatives::X_ROT,
    );
}

/// `Entity.positionRider` for a player rider right after the
/// client-authoritative `MoveVehicle` accepted a move: the rider sits at
/// the vehicle's new attachment point before any following packet in the
/// same tick reads its position (projectile spawn, entity reach, menu
/// validity). Does not send a teleport — the client predicted the seat.
pub fn position_player_rider(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) {
    let Some(at) = server
        .entity_of(vehicle)
        .filter(|v| !v.removed)
        .map(|v| seat_pos_of(server, v, passenger))
    else {
        return;
    };
    if let Some(p) = server.players_mut().players.get_mut(&passenger) {
        if p.vehicle == Some(vehicle) {
            p.pos = at;
            p.delta = Vec3::default();
            p.on_ground = false;
        }
    }
}

/// [`dismount`] with the vehicle already resolved (used by the eject paths).
pub fn dismount_from(server: &mut beichen_state::ServerState, passenger: i32, vehicle: i32) {
    if vehicle_of(server, passenger) != Some(vehicle) {
        return;
    }
    // Players are never armed with the mob `boardingCooldown` (`Entity`'s
    // `removePassenger` cooldown only gates mob passengers): a dismounted or
    // bucked-off player may remount on the next click.
    if let Some(p) = server.players_mut().players.get_mut(&passenger) {
        p.vehicle = None;
        p.boarding_cooldown = 0;
    } else if let Some(e) = server.entity_of_mut(passenger) {
        e.vehicle = None;
    }
    if let Some(v) = server.entity_of_mut(vehicle) {
        v.passengers.retain(|&e| e != passenger);
    } else if let Some(v) = server.players_mut().players.get_mut(&vehicle) {
        // Player vehicle (`ChickenFightScen`'s ride): the
        // passenger list lives on the target `Player`.
        v.passengers.retain(|&e| e != passenger);
    }
    server.players_mut().tracker.mark_riders_dirty(vehicle);
    // `Entity.removeVehicle` (`Entity`): `this.vehicle = null`,
    // `oldVehicle.removePassenger(this)`, then
    // `this.level().gameEvent(this, GameEvent.ENTITY_DISMOUNT,
    // oldVehicle.position)` when the removal reason is null or destroys the
    // entity (a removed vehicle keeps quiet). The position is the vehicle's
    // as it stood at the dismount, before the exit relocation below.
    if let Some(v) = server.entity_of(vehicle) {
        let (level, vpos) = (v.level, v.pos);
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::ENTITY_DISMOUNT,
            vpos,
            beichen_world::game_event::GameEventCtx::of_source(Some(passenger)),
        );
    } else if let Some(v) = server.players().players.get(&vehicle) {
        let (level, vpos) = (v.level, v.pos);
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::ENTITY_DISMOUNT,
            vpos,
            beichen_world::game_event::GameEventCtx::of_source(Some(passenger)),
        );
    }
    // `LivingEntity.dismountVehicle`: resolve the safe exit before mutating
    // the vehicle (e.g. removing a live cushion), then broadcast `SetPassengers`
    // BEFORE `PlayerPosition` so the client dismounts locally first and then
    // applies the authoritative safe-exit teleport instead of overwriting it
    // with the boat's bottom position on `SetPassengers`.
    // Non-living passengers (carts, boats) stop riding in place. Use the
    // entity kind so dragons and mannequins also get a living safe exit.
    let is_living = server.players().players.contains_key(&passenger)
        || server.entity_of(passenger).is_some_and(|e| e.kind.is_living());
    let target = if is_living {
        dismount::location_for(server, vehicle, passenger)
    } else {
        None
    };
    broadcast_set_passengers(server, vehicle, Some(passenger));
    if let Some(to) = target {
        if server.players().players.contains_key(&passenger) {
            // `passenger.setPose(dismountPose)` (`AbstractBoat`): the rider takes the
            // pose whose box was fitted at the landing spot, not the one it rode in with.
            if let Some(pose) = to.pose
                && let Some(p) = server.players_mut().players.get_mut(&passenger)
            {
                p.pose = pose;
                p.meta_dirty = true;
            }
            let level = server.player_level(passenger);
            // `LivingEntity.dismountVehicle` → `Entity.dismountTo` → `ServerPlayer.teleportTo(x, y, z)`
            // (`ServerPlayer`): the position is absolute, the rotation is kept (relative, zero
            // delta), so the packet carries `Relative.union(DELTA, ROTATION)`.
            let relatives = mc_protocol::packets::play_clientbound_world::Relatives::Y_ROT
                | mc_protocol::packets::play_clientbound_world::Relatives::X_ROT
                | mc_protocol::packets::play_clientbound_world::Relatives::DELTA_X
                | mc_protocol::packets::play_clientbound_world::Relatives::DELTA_Y
                | mc_protocol::packets::play_clientbound_world::Relatives::DELTA_Z
                | mc_protocol::packets::play_clientbound_world::Relatives::ROTATE_DELTA;
            server.teleport_player_with(passenger, level, to.pos, 0.0, 0.0, relatives);
        } else if let Some(e) = server.entity_of_mut(passenger) {
            let half = mc_physics::Kinematics::default_half_extents(e.kind.type_name()).y;
            e.pos = Vec3::new(to.pos.x, to.pos.y + half, to.pos.z);
            e.vel = Vec3::default();
        }
    }
    // Vanilla `ServerEntity.wasRiding` (`ServerEntity`):
    // the first `sendChanges` after the dismount sends a full
    // `EntityPositionSync`. The client has been predicting the rider from
    // the (now gone) vehicle, so a delta-only move would land it wrong.
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&passenger) {
        tr.was_riding = true;
    }
    // `Cushion.removePassenger` (`Cushion`): the rider left a live cushion.
    crate::cushion::passenger_removed(server, vehicle);
}

/// `Entity.ejectPassengers` (`Entity`): dismount every rider,
/// last to first. A rider refused at load (a duplicate UUID) is still a real passenger in vanilla,
/// so the eject stops it riding too; the port keeps it only as raw NBT in `passenger_save_order`,
/// which is cleared here so the next `saveWithoutId` (`Entity`) omits it.
pub fn eject_passengers(server: &mut beichen_state::ServerState, vehicle: i32) {
    let passengers: Vec<i32> = match server.players().players.get(&vehicle) {
        Some(p) => p.passengers.iter().rev().copied().collect(),
        None => match server.entity_of(vehicle) {
            Some(v) => v.passengers.iter().rev().copied().collect(),
            None => return,
        },
    };
    for p in passengers {
        dismount_from(server, p, vehicle);
    }
    if let Some(v) = server.entity_of_mut(vehicle) {
        v.passenger_save_order.clear();
    }
}

/// `Entity.isVehicle()` — any passenger aboard (`Entity`).
pub fn is_riding(server: &beichen_state::ServerState, eid: i32) -> bool {
    server.entity_of(eid).is_some_and(|e| !e.passengers.is_empty())
}

/// `Entity.canAddPassenger` per ported vehicle kind
/// (`Entity` default, `AbstractBoat`).
pub fn can_add_passenger(server: &beichen_state::ServerState, vehicle: i32, passenger: i32) -> bool {
    let Some(v) = server.entity_of(vehicle) else {
        return false;
    };
    match &v.data {
        EntData::Boat(boat) => {
            if v.passengers.len() >= boat.max_passengers() {
                return false;
            }
            // `!this.isEyeInFluid(FluidTags.WATER)` — the eye cell is a water
            // source (`AbstractBoat`).
            let (_, h) = v.kind.dims();
            let eye = Vec3::new(v.pos.x, v.feet_pos().y + h as f64 * 0.9, v.pos.z);
            let level = v.level;
            let pos = mc_data::math::BlockPos::new(
                eye.x.floor() as i32,
                eye.y.floor() as i32,
                eye.z.floor() as i32,
            );
            let st = server.level(level).world.block_state(pos);
            !crate::vehicle::is_water(st)
        }
        // `AbstractHorse` has no `canAddPassenger` override → the
        // `Entity.canAddPassenger` one-seat default (`Entity`);
        // `Camel.canAddPassenger` allows a third passenger
        // (`Camel`: `getPassengers().size() <= 2`); `CamelHusk` extends `Camel`
        // and inherits it, so a camel husk takes its husk and its parched rider (`Husk`).
        EntData::Mob(mob)
            if crate::vehicle::is_horse_family(mob.type_name())
                || mob.type_name() == "minecraft:camel_husk" =>
        {
            let max = if matches!(mob.type_name(), "minecraft:camel" | "minecraft:camel_husk") { 3 } else { 1 };
            (v.passengers.len() as i32) < max && mob.age >= 0
        }
        // `HappyGhast`: up to four riders while harnessed and grown up.
        EntData::Mob(mob) if mob.type_name() == "minecraft:happy_ghast" => {
            v.passengers.len() < 4
                && passenger != vehicle
                && mob.age >= 0
                && !mob.living.equipment[beichen_player::entity::living::SLOT_BODY].is_empty()
        }
        // `Entity.canAddPassenger` default: one seat.
        _ => v.passengers.is_empty() && passenger != vehicle,
    }
}

/// `Entity.getSelfAndPassengers` (`Entity`): `root` and every rider below it, breadth-first, however deep the tree.
pub fn self_and_passengers(server: &beichen_state::ServerState, root: i32) -> Vec<i32> {
    let mut all = vec![root];
    let mut i = 0;
    while i < all.len() {
        if let Some(e) = server.entity_of(all[i]) {
            all.extend(e.passengers.iter().copied());
        }
        i += 1;
    }
    all
}

/// `Entity.hasExactlyOnePlayerPassenger` (`Entity`): the tree under `root` (itself included) carries exactly one
/// player, counted through nested riders. `PlayerList.remove` (unload) and `ServerPlayer.saveParentVehicle` (the
/// `RootVehicle` save) must agree on it, or a vehicle is both saved into the player's file and left alive in the world.
pub fn has_exactly_one_player_passenger(server: &beichen_state::ServerState, root: i32) -> bool {
    self_and_passengers(server, root).iter().filter(|id| server.players().players.contains_key(id)).count() == 1
}

/// `Entity.getVehicle()` for a player or non-player eid.
pub fn vehicle_of(server: &beichen_state::ServerState, passenger: i32) -> Option<i32> {
    if let Some(p) = server.players().players.get(&passenger) {
        return p.vehicle;
    }
    server.entity_of(passenger).and_then(|e| e.vehicle)
}

/// Recompute `rider_range` (`ChunkMap.TrackedEntity.getEffectiveRange`, `ChunkMap`) for `eid` and each
/// of its vehicles: the largest tracking range among every indirect passenger. Each passenger's `range` already
/// carries the broadcast percentage, and the max of scaled values is the scaled max (the scale is monotone).
/// Every vehicle whose `rider_range` changed is marked for a pairing pass: a widened range is a pairing edge
/// (vanilla re-runs `TrackedEntity.updatePlayers` for every tracked entity every tick, `ChunkMap`),
/// so a rider mounting must pair the vehicle for viewers whose chunk never crosses.
pub fn refresh_rider_range(server: &mut beichen_state::ServerState, eid: i32) {
    let mut changed: Vec<i32> = Vec::new();
    let mut cursor = Some(eid);
    let mut depth = 0u32;
    while let Some(vehicle) = cursor {
        depth += 1;
        if depth > 64 {
            break;
        }
        let best = indirect_passenger_range(server, vehicle);
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&vehicle) {
            if tr.rider_range != best {
                tr.rider_range = best;
                changed.push(vehicle);
            }
        }
        cursor = vehicle_of(server, vehicle);
    }
    for vehicle in changed {
        server.players_mut().tracker.mark_dirty(vehicle);
    }
}

/// The largest own tracking range among `root`'s indirect passengers (`Entity.getIndirectPassengers`).
fn indirect_passenger_range(server: &beichen_state::ServerState, root: i32) -> f64 {
    let mut best = 0.0_f64;
    let mut stack = passengers_of(server, root);
    let mut steps = 0u32;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        if let Some(tr) = server.players().tracker.tracked.get(&id) {
            best = best.max(tr.range);
        }
        stack.extend(passengers_of(server, id));
    }
    best
}

fn passengers_of(server: &beichen_state::ServerState, id: i32) -> Vec<i32> {
    if let Some(p) = server.players().players.get(&id) {
        return p.passengers.clone();
    }
    server.entity_of(id).map(|e| e.passengers.clone()).unwrap_or_default()
}

/// Per-tick rider pass (`ServerLevel.tick` → `Entity.rideTick` for every
/// passenger, `Entity`). Call once per tick for every level.
///
/// 1. Prunes stale links (a rider/vehicle that quit or unloaded) and
///    dismounts dead players (`Entity.setRemoved` → `stopRiding`,
///    `Entity`) and sneaking players (`Player.rideTick`,
///    `Player`).
/// 2. Re-seats every remaining passenger at its vehicle's attachment point
///    (`Entity.positionRider`, `Entity`), zeroing the
///    rider's own delta (`Entity.rideTick`).
pub fn tick_riders(server: &mut beichen_state::ServerState) {
    // Watchdog work probe over the whole scan: this store walk runs every
    // tick regardless of the level's `emptyTime` gate.
    beichen_state::tick_phase::set_work(beichen_state::tick_phase::work::RIDERS_SCAN, 0);
    // Collect the current links: players + every level's entities.
    let mut links: Vec<(i32, i32)> = Vec::new();
    // Players that carry riders (`ChickenFightScen`'s ride, the UHC mob hats): their seats are
    // placed below from the player's own attachment point, not from a store entity.
    let mut player_vehicles: Vec<i32> = Vec::new();
    for (&eid, p) in server.players().players.iter() {
        if let Some(v) = p.vehicle {
            links.push((eid, v));
        }
        if !p.passengers.is_empty() {
            player_vehicles.push(eid);
        }
    }
    for li in 0..server.worlds().levels.len() {
        for e in server.worlds().levels[li].entities.iter() {
            if let Some(v) = e.vehicle {
                links.push((e.eid, v));
            }
        }
    }
    if links.is_empty() {
        beichen_state::tick_phase::clear_work();
        return;
    }

    for &(passenger, vehicle) in &links {
        beichen_state::tick_phase::set_work(beichen_state::tick_phase::work::RIDER_SEAT, passenger as u64);
        let passenger_alive =
            server.players().players.contains_key(&passenger) || server.entity_of(passenger).is_some();
        if !passenger_alive {
            // Quit/removed rider: the seat must not stay reserved
            // (entity vehicles read the list off the `NonPlayerEntity`;
            // player vehicles — `ChickenFightScen`'s ride — off the
            // target `Player`).
            if let Some(v) = server.entity_of_mut(vehicle) {
                v.passengers.retain(|&x| x != passenger);
            } else if let Some(v) = server.players_mut().players.get_mut(&vehicle) {
                v.passengers.retain(|&x| x != passenger);
            }
            server.players_mut().tracker.mark_riders_dirty(vehicle);
            broadcast_set_passengers(server, vehicle, None);
            continue;
        }
        // Player vehicles (`ChickenFightScen`) stay mounted for the
        // ride; entity vehicles check the level's entity store.
        let vehicle_present = server.players().players.contains_key(&vehicle)
            || server.entity_of(vehicle).is_some();
        if !vehicle_present {
            // Vehicle unloaded/removed (a straight `remove_entity` already
            // ejects its riders; this covers a passenger whose vehicle was
            // dropped by another path).
            dismount(server, passenger);
            continue;
        }
        if server.players().players.get(&passenger).map(|p| p.dead).unwrap_or(false) {
            // `LivingEntity.die` → `Entity.remove(KILLED)` → `setRemoved`
            // → `stopRiding` (`Entity`).
            dismount(server, passenger);
            continue;
        }
        if server.players().players.get(&passenger).map(|p| p.input_shift).unwrap_or(false) {
            // `Player.rideTick` (`Player`, 26.2): sneak
            // dismounts via `stopRiding()`; 26.2 dropped the 26.1.2
            // `setShiftKeyDown(false)` that followed — the rider keeps the
            // shift state (`input_shift`, SNEAKING shared flag, CROUCHING
            // pose) while the key is held.
            dismount(server, passenger);
        }
    }

    // Follow: `Entity.positionRider` for every remaining passenger.
    struct Placement {
        passenger: i32,
        at: Vec3,
        vehicle: i32,
    }
    beichen_state::tick_phase::set_work(beichen_state::tick_phase::work::RIDERS_SCAN, links.len() as u64);
    let mut placements: Vec<Placement> = Vec::new();
    for li in 0..server.worlds().levels.len() {
        // `tickPassenger` runs from the gated `tickNonPassenger` loop, so a
        // level past `emptyTime` 300 keeps its riders where they are.
        if !server.worlds().levels[li].entities_tick() {
            continue;
        }
        for e in server.worlds().levels[li].entities.iter() {
            if e.passengers.is_empty() {
                continue;
            }
            for &p in &e.passengers {
                let at = seat_pos_of(server, e, p);
                placements.push(Placement { passenger: p, at, vehicle: e.eid });
            }
        }
    }
    // Player vehicles (`ChickenFightScen`'s ride, the UHC mob hats): `Entity.positionRider`
    // (`Entity`) seats every rider at the player's passenger attachment point,
    // which sits at the top of the player's box for its current pose.
    for vid in player_vehicles {
        let Some(v) = server.players().players.get(&vid) else { continue };
        let seat = Vec3::new(v.pos.x, v.pos.y + player_seat_height(v.pose), v.pos.z);
        for &p in &v.passengers {
            placements.push(Placement { passenger: p, at: seat, vehicle: vid });
        }
    }
    for Placement { passenger, at, vehicle } in placements {
        // `AbstractBoat.positionRider` (`AbstractBoat`) reads the
        // vehicle's yaw, `deltaRotation` and seat count before the mutable
        // borrows below. Non-boat vehicles yield `None`.
        let boat = server.entity_of(vehicle).and_then(|v| match &v.data {
            EntData::Boat(b) => Some(BoatRide {
                y_rot: v.y_rot,
                delta_rotation: b.delta_rotation,
                seats_full: v.passengers.len() == b.max_passengers(),
            }),
            _ => None,
        });
        server.mob_ai_players_changed();
        if let Some(p) = server.players_mut().players.get_mut(&passenger) {
            p.pos = at;
            // `Entity.rideTick` zeroes the rider's own movement
            // (`Entity`); the vehicle owns the motion.
            p.delta = Vec3::default();
            // The rider rests on the vehicle, never on the ground itself.
            p.on_ground = false;
            if let Some(b) = boat {
                clamp_player_rider_yaw(&mut p.y_rot, b.y_rot);
            }
        } else if let Some(e) = server.entity_of_mut(passenger) {
            e.pos = e.feet_to_center(at);
            e.vel = Vec3::default();
            if let Some(b) = boat {
                turn_non_player_rider(e, passenger, b);
            }
        }
    }
    beichen_state::tick_phase::clear_work();
}

/// `Mth.wrapDegrees` (`Mth:...`).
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

/// `AbstractBoat.clampRotation`'s non-mob arm for a player rider (`AbstractBoat`): the rider's yaw is folded
/// back to within 105 degrees of the boat's yaw. `setYRot(getYRot() + targetDelta - delta)` evaluates left to right.
fn clamp_player_rider_yaw(y_rot: &mut f32, boat_y_rot: f32) {
    let delta = wrap_degrees(*y_rot - boat_y_rot);
    let target = delta.clamp(-105.0, 105.0);
    *y_rot = *y_rot + target - delta;
}

/// Height of a player's box in `pose` (`Player.getDimensions(pose)`, whose default attachment
/// sits at the box height): the seat a rider on a player stands at.
fn player_seat_height(pose: i32) -> f64 {
    beichen_player::movement::player_box(pose, Vec3::default()).max_y
}

/// The vehicle fields `AbstractBoat.positionRider` reads (`AbstractBoat`).
#[derive(Clone, Copy)]
struct BoatRide {
    y_rot: f32,
    delta_rotation: f32,
    /// `getPassengers().size() == getMaxPassengers()` (`AbstractBoat`).
    seats_full: bool,
}

/// `AbstractBoat.positionRider` for a non-player rider (`AbstractBoat`).
/// Riders in `minecraft:can_turn_in_boats` (breeze only,
/// `data/minecraft/tags/entity_type/can_turn_in_boats.json`) are left alone.
/// Everyone else turns with the boat's `deltaRotation` (a
/// non-player rider is always locally authoritative on the server), then
/// `clampRotation`.
fn turn_non_player_rider(e: &mut NonPlayerEntity, eid: i32, boat: BoatRide) {
    let can_turn = mc_data::entity::EntityType::from_name(e.kind.type_name())
        .is_some_and(|ty| mc_data::tags::contains("minecraft:entity_type", "can_turn_in_boats", ty.0));
    if can_turn {
        return;
    }
    e.y_rot += boat.delta_rotation;
    if let EntData::Mob(m) = &mut e.data {
        m.ai.state.y_head_rot += boat.delta_rotation;
    }
    // `calculatePassengerBodyYRot` (`AbstractBoat`): an `Animal` in a
    // full boat sits 90 or 270 degrees off the boat's yaw, by id parity.
    let animal_in_full_boat = boat.seats_full && matches!(&e.data, EntData::Mob(m) if is_animal(&m.variant));
    let body = if animal_in_full_boat {
        boat.y_rot + if eid % 2 == 0 { 90.0 } else { 270.0 }
    } else {
        boat.y_rot
    };
    if let EntData::Mob(m) = &mut e.data {
        // `setYBodyRot(body)` and `setYRot(body)` (`AbstractBoat`),
        // then `Mob.clampHeadRotationToBody` (`Mob`).
        m.ai.state.y_body_rot = body;
        e.y_rot = body;
        let limit = m.ai.state.max_head_y_rot;
        let head = m.ai.state.y_head_rot;
        let delta = wrap_degrees(body - head);
        let target = delta.clamp(-limit, limit);
        m.ai.state.y_head_rot = head + delta - target;
    } else {
        // `delta = wrap(yRot - body)` clamped to ±105 (`AbstractBoat`).
        let delta = wrap_degrees(e.y_rot - body);
        let target = delta.clamp(-105.0, 105.0);
        e.y_rot += target - delta;
    }
}

/// `instanceof Animal` (`AbstractBoat`): every 26.3 `Animal`
/// subclass, tamables and horses included. Not `is_animal_variant`, which is
/// an ageable set and omits Hoglin and the nautilus pair.
pub fn is_animal(v: &MobVariant) -> bool {
    matches!(
        v,
        MobVariant::Armadillo { .. }
            | MobVariant::Axolotl { .. }
            | MobVariant::Bee { .. }
            | MobVariant::Camel { .. }
            | MobVariant::CamelHusk { .. }
            | MobVariant::Cat { .. }
            | MobVariant::Chicken { .. }
            | MobVariant::Cow { .. }
            | MobVariant::Donkey { .. }
            | MobVariant::Fox { .. }
            | MobVariant::Frog { .. }
            | MobVariant::Goat { .. }
            | MobVariant::HappyGhast { .. }
            | MobVariant::Hoglin { .. }
            | MobVariant::Horse { .. }
            | MobVariant::Llama { .. }
            | MobVariant::Mooshroom { .. }
            | MobVariant::Mule { .. }
            | MobVariant::Nautilus { .. }
            | MobVariant::Ocelot { .. }
            | MobVariant::Panda { .. }
            | MobVariant::Parrot { .. }
            | MobVariant::Pig { .. }
            | MobVariant::PolarBear { .. }
            | MobVariant::Rabbit { .. }
            | MobVariant::Sheep { .. }
            | MobVariant::Sniffer { .. }
            | MobVariant::SkeletonHorse { .. }
            | MobVariant::Strider { .. }
            | MobVariant::TraderLlama { .. }
            | MobVariant::Turtle { .. }
            | MobVariant::Wolf { .. }
            | MobVariant::ZombieHorse { .. }
            | MobVariant::ZombieNautilus { .. }
    )
}

/// `ServerEntity.sendChanges` passenger branch (`ServerEntity`):
/// send the vehicle's rider list to its tracking viewers, plus
/// `self_eid`'s own connection when the changed rider is a player (their
/// client is the one that needs the mount state even when the vehicle is not
/// in its tracking set yet).
pub fn broadcast_set_passengers(server: &beichen_state::ServerState, vehicle: i32, self_eid: Option<i32>) {
    // Player vehicles (`ChickenFightScen`'s player-on-player
    // ride) carry their passenger list on the `Player` record;
    // entity vehicles read it off the `NonPlayerEntity`.
    let passengers: Vec<i32> = match server.players().players.get(&vehicle) {
        Some(p) => p.passengers.clone(),
        None => match server.entity_of(vehicle) {
            Some(v) => v.passengers.clone(),
            None => return,
        },
    };
    let mut body = Vec::with_capacity(8);
    wp::SetPassengers {
        vehicle,
        passengers,
    }
    .encode(&mut body);
    let bytes = Bytes::from(body);
    send_entity_packet_to_trackers(server, vehicle, wp::SetPassengers::ID, bytes.clone(), false);
    // Players are not in `tracker.tracked` for themselves, so when the vehicle
    // is a player, deliver `SetPassengers` directly to the owner (and to a
    // distinct player `self_eid` if not already in `seen_by`). Non-player entity
    // vehicles stay covered by `send_entity_packet_to_trackers` alone so an
    // untracked vehicle never causes `Received passengers for unknown entity`.
    if let Some(vp) = server.players().players.get(&vehicle) {
        let seen_by = server
            .players()
            .tracker
            .tracked
            .get(&vehicle)
            .map(|tr| &tr.seen_by);
        if !seen_by.is_some_and(|s| s.contains(&vehicle)) {
            vp.conn.send_shared(wp::SetPassengers::ID, bytes.clone());
        }
        if let Some(eid) = self_eid
            && eid != vehicle
            && let Some(p) = server.players().players.get(&eid)
            && !seen_by.is_some_and(|s| s.contains(&eid))
        {
            p.conn.send_shared(wp::SetPassengers::ID, bytes);
        }
    }
}

/// Per-vehicle `getPassengerAttachmentPoint` as a FEET position
/// (`LivingEntity`:
/// `position() + vehicle.getPassengerAttachmentPoint(passenger) −
/// passenger.getVehicleAttachmentPoint(vehicle)`, with the passenger's
/// VEHICLE point `(0, 0, 0)` at its feet for every ported kind).
///
/// - Default (`EntityAttachments.createDefault`): `(0, height, 0)`.
/// - Boat: `(0, rideHeight, offset).yRot(-yRot)` with the
///   `getSinglePassengerXOffset`/0.2/-0.6 single-vs-double seat offsets
///   (`AbstractBoat`).
/// - Minecart: the default `(0, height, 0)` (`AbstractMinecart`).
/// - ArmorStand marker: 0×0 dimensions seat the rider at its feet
///   (`ArmorStand`).
fn seat_pos_of(server: &beichen_state::ServerState, v: &NonPlayerEntity, passenger: i32) -> Vec3 {
    let feet = v.feet_pos();
    let (_, height) = v.kind.dims();
    match &v.data {
        EntData::Boat(boat) => {
            let mut offset = boat.single_passenger_x_offset() as f64;
            if v.passengers.len() > 1 {
                let index = v
                    .passengers
                    .iter()
                    .position(|&p| p == passenger)
                    .unwrap_or(0);
                offset = if index == 0 { 0.2 } else { -0.6 };
                // `if (passenger instanceof Animal) offset += 0.2F`.
                let is_animal = server
                    .entity_of(passenger)
                    .map(|e| e.kind.is_mob())
                    .unwrap_or(false);
                if is_animal {
                    offset += 0.2;
                }
            }
            // `new Vec3(0, rideHeight, offset).yRot(-yRot * 0.017453292F)` (`Vec3.yRot`, Vec3):
            // x' = x*cos + z*sin, z' = z*cos - x*sin, with the sine table on the float angle.
            let angle = -v.y_rot * 0.017_453_292_f32;
            let (f, g) = (f64::from(mc_rules::mth::cos_f32(angle)), f64::from(mc_rules::mth::sin_f32(angle)));
            // `AbstractBoat.positionRider` seats the rider at `rideHeight(dimensions)` (`Boat`, `Raft`).
            let ride = boat.ride_height(height);
            Vec3::new(feet.x + offset * g, feet.y + f64::from(ride), feet.z + offset * f)
        }
        EntData::ArmorStand { marker: true, .. } => Vec3::new(feet.x, feet.y, feet.z),
        // `EntityTypes.MINECART` / `TNT_MINECART` `passengerAttachments(0.1875F)` (`EntityTypes`).
        EntData::Minecart(_) | EntData::MinecartTnt { .. } => Vec3::new(feet.x, feet.y + 0.1875, feet.z),
        EntData::Mob(_) => match mob_seat_offset(server, v, passenger) {
            Some(o) => Vec3::new(feet.x + o.x, feet.y + o.y, feet.z + o.z),
            None => Vec3::new(feet.x, feet.y + height as f64, feet.z),
        },
        _ => Vec3::new(feet.x, feet.y + height as f64, feet.z),
    }
}

/// `Vec3.yRot(-yRot * DEG)` (`Vec3`) of a vehicle-relative attachment point, the transform
/// `EntityAttachments.transformPoint` applies: x' = x*cos + z*sin, z' = z*cos - x*sin.
fn rotate_attachment(point: Vec3, y_rot: f32) -> Vec3 {
    let angle = -y_rot * 0.017_453_292_f32;
    let (f, g) = (f64::from(mc_rules::mth::cos_f32(angle)), f64::from(mc_rules::mth::sin_f32(angle)));
    Vec3::new(point.x * f + point.z * g, point.y, point.z * f - point.x * g)
}

/// `getPassengerAttachmentPoint` of a mob vehicle, relative to its feet (`Entity.positionRider`, `Entity`):
/// the `EntityAttachment.PASSENGER` point the rider's index picks (`EntityAttachments.getClamped`), rotated by the
/// vehicle's yaw. `None` for a mob with no ported point, which seats at the box height.
///
/// - Horse, `EntityType.HORSE` `passengerAttachments(1.44375F)` (`EntityTypes`); `AbstractHorse`'s
///   `standAnimO` term is 0 at rest.
/// - Donkey and mule, `AbstractChestedHorse` (`h + 0.03125`, `z -0.3125`); skeleton and zombie horse,
///   `SkeletonHorse`, `ZombieHorse` (`h - 0.25`).
/// - Llama, `EntityTypes` `(0, 1.37, -0.3)`; `Llama.getPassengerAttachmentPoint` is the default.
/// - Camel and camel husk, `Camel.getPassengerAttachmentPoint` (`Camel` /
///   `CamelHusk` extending `Camel`), see [`camel_anchor_height`].
/// - Happy ghast, four points at `(0, 4, 1.7)`, `(-1.7, 4, 0)`, `(0, 4, -1.7)`, `(1.7, 4, 0)` (`EntityTypes`).
fn mob_seat_offset(server: &beichen_state::ServerState, v: &NonPlayerEntity, passenger: i32) -> Option<Vec3> {
    let EntData::Mob(mob) = &v.data else { return None };
    let (_, height_f) = v.kind.dims();
    let height = f64::from(height_f);
    let index = v.passengers.iter().position(|&p| p == passenger).unwrap_or(0);
    let point = match mob.type_name() {
        // The float `passengerAttachments(1.44375F)` (`EntityTypes`) widens to the double it is in vanilla.
        "minecraft:horse" => Vec3::new(0.0, f64::from(1.44375_f32), 0.0),
        "minecraft:donkey" | "minecraft:mule" => Vec3::new(0.0, f64::from(height_f + 0.03125), -0.3125),
        "minecraft:skeleton_horse" | "minecraft:zombie_horse" => Vec3::new(0.0, f64::from(height_f - 0.25), 0.0),
        "minecraft:llama" | "minecraft:trader_llama" => Vec3::new(0.0, 1.37, -0.3),
        "minecraft:happy_ghast" => {
            let points = [
                Vec3::new(0.0, 4.0, 1.7),
                Vec3::new(-1.7, 4.0, 0.0),
                Vec3::new(0.0, 4.0, -1.7),
                Vec3::new(1.7, 4.0, 0.0),
            ];
            points[index.min(points.len() - 1)]
        }
        "minecraft:camel" | "minecraft:camel_husk" => {
            let (_, tick, _) = beichen_state::entity_util::camel_state_of(v)?;
            let game_time = server.core().tick_count as i64;
            let sitting = beichen_state::entity_util::camel_is_sitting(tick);
            let transition = beichen_state::entity_util::camel_in_pose_transition(game_time, tick);
            let driver = index == 0;
            // `offset = 0.5F`, and `-0.7F` for a passenger behind the driver (`Camel`).
            let forward = if v.passengers.len() > 1 && !driver { -0.7 } else { 0.5 };
            let h = camel_anchor_height(height as f32, sitting, transition, beichen_state::entity_util::camel_pose_time(game_time, tick), driver);
            Vec3::new(0.0, h, forward)
        }
        _ => return None,
    };
    Some(rotate_attachment(point, v.y_rot))
}

/// `Camel.getBodyAnchorAnimationYOffset` (`Camel`) at scale 1 for an adult: the rider's height over the
/// camel's feet, from the dims height (`height` standing, `height - 1.43` sitting), the sit/stand transition and
/// `getPoseTime`. Float arithmetic matches vanilla, so the seat is bit-identical.
fn camel_anchor_height(dims_height: f32, sitting: bool, in_transition: bool, pose_time: i64, driver: bool) -> f64 {
    let sitting_diff: f32 = 1.43;
    let vertical_drop: f32 = sitting_diff - 0.2;
    let bottom_point: f32 = sitting_diff - vertical_drop;
    let mut base = f64::from(dims_height) - 0.375;
    if in_transition {
        let duration: i32 = if sitting { 40 } else { 52 };
        let half: i32 = match (sitting, driver) {
            (true, _) => 28,
            (false, true) => 24,
            (false, false) => 32,
        };
        let flex_offset: f32 = match (sitting, driver) {
            (true, true) => 0.5,
            (true, false) => 0.1,
            (false, true) => 0.6,
            (false, false) => 0.35,
        };
        let pt = (pose_time as f32).clamp(0.0, duration as f32);
        let first = pt < half as f32;
        let part: f32 = if first { pt / half as f32 } else { (pt - half as f32) / (duration - half) as f32 };
        let flex_point: f32 = sitting_diff - flex_offset * vertical_drop;
        let lerp = |d: f32, a: f32, b: f32| a + d * (b - a);
        let delta = if sitting {
            lerp(part, if first { sitting_diff } else { flex_point }, if first { flex_point } else { bottom_point })
        } else {
            lerp(part, if first { bottom_point - sitting_diff } else { bottom_point - flex_point }, if first { bottom_point - flex_point } else { 0.0 })
        };
        base += f64::from(delta);
    }
    if sitting && !in_transition {
        base += f64::from(bottom_point);
    }
    base
}

/// `Entity.sendTeleportTransitionToPlayers` (`Entity`, 26.3) for a
/// non-player entity moved in place (`teleportSameDimension` with `!asPassenger`,
/// `Entity`). `transition_pos`/`transition_rot`/`relatives` are the
/// `TeleportTransition` the caller applied; the entity's own absolute values are read
/// after the move.
///
/// - Each player among the indirect passengers gets `ClientboundTeleportEntityPacket`
///   for the vehicle: the controlling passenger with the transition and its relatives
///   every other rider with the vehicle's own values and no relatives
///   .
/// - When the type has no update interval (`EntityType.hasUpdateInterval`,
///   `EntityType`) or simulates on both sides (`SERVER_AND_CLIENT`), every
///   other tracking player gets that packet too, minus the riders.
pub fn send_teleport_transition_to_players(
    server: &beichen_state::ServerState,
    eid: i32,
    transition_pos: Vec3,
    transition_rot: (f32, f32),
    relatives: i32,
) {
    let Some(v) = server.entity_of(eid) else { return };
    let controller = v.passengers.first().copied();
    let feet = v.feet_pos();
    let delta = v.vel;
    let own = wp::PositionMoveRotation { pos: feet, delta, y_rot: v.y_rot, x_rot: v.x_rot };
    let on_ground = v.on_ground;
    let (no_interval, both_sides) = {
        let name = v.kind.type_name();
        let interval = mc_data::entity::EntityType::from_name(name)
            .map(|t| t.record().update_interval)
            .unwrap_or(2_147_483_647);
        // `Projectile`, `ExperienceOrb`, `FallingBlockEntity`, `PrimedTnt` and `ItemEntity`
        // return `SERVER_AND_CLIENT` (`Projectile`, `ExperienceOrb`,
        // `FallingBlockEntity`, `PrimedTnt`, `ItemEntity`). The
        // projectile arm is the Rust variants that extend `Projectile` (arrows, tridents,
        // throwables, fireworks).
        let both = matches!(
            v.data,
            EntData::Item { .. }
                | EntData::Orb { .. }
                | EntData::Tnt { .. }
                | EntData::FallingBlock { .. }
                | EntData::Arrow { .. }
                | EntData::Trident { .. }
                | EntData::Throwable { .. }
                | EntData::Firework { .. }
        );
        (interval == 2_147_483_647, both)
    };
    let mut riders = Vec::new();
    collect_indirect_passengers(server, eid, &mut riders);
    let mut own_body = Vec::with_capacity(32);
    wp::TeleportEntity { id: eid, change: own, relatives: wp::Relatives(0), on_ground }.encode(&mut own_body);
    let own_bytes = Bytes::from(own_body);
    for &rider in &riders {
        let Some(p) = server.players().players.get(&rider) else { continue };
        if Some(rider) == controller {
            let change = wp::PositionMoveRotation {
                pos: transition_pos,
                delta: Vec3::default(),
                y_rot: transition_rot.0,
                x_rot: transition_rot.1,
            };
            let mut body = Vec::with_capacity(32);
            wp::TeleportEntity { id: eid, change, relatives: wp::Relatives(relatives), on_ground }.encode(&mut body);
            p.conn.send_shared(wp::TeleportEntity::ID, Bytes::from(body));
        } else {
            p.conn.send_shared(wp::TeleportEntity::ID, own_bytes.clone());
        }
    }
    if no_interval || both_sides {
        if let Some(tr) = server.players().tracker.tracked.get(&eid) {
            for &cid in &tr.seen_by {
                if riders.contains(&cid) {
                    continue;
                }
                if let Some(p) = server.players().players.get(&cid) {
                    p.conn.send_shared(wp::TeleportEntity::ID, own_bytes.clone());
                }
            }
        }
    }
}

/// `Entity.getIndirectPassengers` order: each direct rider, then its own riders.
fn collect_indirect_passengers(server: &beichen_state::ServerState, eid: i32, out: &mut Vec<i32>) {
    let direct: Vec<i32> = match server.players().players.get(&eid) {
        Some(p) => p.passengers.clone(),
        None => server.entity_of(eid).map(|e| e.passengers.clone()).unwrap_or_default(),
    };
    for r in direct {
        out.push(r);
        collect_indirect_passengers(server, r, out);
    }
}
