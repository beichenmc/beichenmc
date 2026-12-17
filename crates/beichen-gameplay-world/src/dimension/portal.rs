//! Portal ticking — `Entity.baseTick` → `handlePortal`
//! (`Entity`, `Entity`) driven by
//! `NetherPortalBlock.entityInside` (`NetherPortalBlock`),
//! `EndPortalBlock.entityInside` (`EndPortalBlock`) and
//! `EndGatewayBlock.entityInside` (`EndGatewayBlock`).
//!
//! The path is `Entity`-generic in vanilla: the same `handlePortal` runs for a
//! player, a mob, a dropped item, an arrow or a minecart, and the only
//! differences are
//! - `getPortalTransitionTime` (`NetherPortalBlock`): 0 for
//!   non-players, the gamerule delay for players;
//! - `canUsePortal(false)` (`Entity`) plus the boss overrides
//!   (`EnderDragon`, `WitherBoss`);
//! - `Entity.teleport(TeleportTransition)` (`Entity`): the
//!   cross-dimension arm ejects riders, recreates the entity in the new level
//!   (`restoreFrom` carries `portalCooldown` + `portalProcess`), re-mounts the
//!   riders, resets `emptyTime` and fires `postTeleportTransition` — for a
//!   portal that is `placePortalTicket`.
//!
//! Vanilla order per tick: `entityInside` fires from the movement/collision
//! pass (`setAsInsidePortal`), then `baseTick` runs `handlePortal`
//! (cooldown decay → `processPortalTeleportation` → destination →
//! `Entity.teleport`). This module is the port of that sequence; the teleport
//! itself is [`Server::change_level`](super::change_level) for a player and
//! the `CrossLevelOp::MoveEntity` drain (`crate::level`) for every other
//! entity.

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

use beichen_player::conn::ConnExt;
use beichen_player::entity::store::EntData;
use beichen_player::movement;
use beichen_player::{PortalKind, PortalProcess};

use beichen_world::portal::shape::Axis;

use beichen_state::level::LevelId;
use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;

/// `Relative.DELTA` (`Relative`): the delta movement is relative too.
const RELATIVE_DELTA: i32 =
    wp::Relatives::DELTA_X | wp::Relatives::DELTA_Y | wp::Relatives::DELTA_Z | wp::Relatives::ROTATE_DELTA;
/// `Relative.ROTATION` (`Relative`): both rotation axes are deltas.
const RELATIVE_ROTATION: i32 = wp::Relatives::X_ROT | wp::Relatives::Y_ROT;

/// `PositionMoveRotation.calculateAbsolute`'s rotation terms
/// (`PositionMoveRotation`): a relative axis adds to the traveller's
/// current value, and the pitch is clamped to ±90.
fn absolute_rotation(cur_yaw: f32, cur_pitch: f32, yaw: f32, pitch: f32, relatives: i32) -> (f32, f32) {
    let base_yaw = if relatives & wp::Relatives::Y_ROT != 0 { cur_yaw } else { 0.0 };
    let base_pitch = if relatives & wp::Relatives::X_ROT != 0 { cur_pitch } else { 0.0 };
    (base_yaw + yaw, (base_pitch + pitch).clamp(-90.0, 90.0))
}

/// One portal traveller, independent of whether it is a player.
///
/// The destination helpers below only ever needed `Entity.position()`, its
/// rotation, its dimensions and the `PortalProcess`'s kind + entry — the
/// player-only fields (`pose`, `gamemode`, respawn config, `seenCredits`) stay
/// behind their `is_player` branch.
pub struct PortalActor {
    pub eid: i32,
    pub level: LevelId,
    /// `Entity.position()` — the entity's FEET.
    pub pos: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    /// `Entity.getDimensions(pose)` — `(width, height)`.
    pub dims: (f32, f32),
    pub kind: PortalKind,
    /// `PortalProcessor.entryPosition`.
    pub entry: BlockPos,
    pub is_player: bool,
    /// `Entity.isSpectator()` (`NetherPortalBlock`); only players
    /// can be spectators.
    pub is_spectator: bool,
    /// `Entity.getRelativePortalPosition`'s forward reset applies to this actor (see [`resets_forward_offset`]).
    pub resets_forward_offset: bool,
}

/// `TeleportTransition` as the portal blocks build it
/// (`TeleportTransition`), with the destination step's outcome
/// classified for the async chunk IO the port has and vanilla does not.
enum Destination {
    /// `newLevel`, `position`, the transition's own `yRot`/`xRot` — NOT
    /// resolved: a rotation axis in `relatives` makes its value a delta
    /// (`PositionMoveRotation.calculateAbsolute`, `PositionMoveRotation`),
    /// the packet carries it verbatim — the `placePortalTicket` position (`None` =
    /// the arrival position, `TeleportTransition.PLACE_PORTAL_TICKET`), the Y rotation
    /// the source's delta movement is rotated by (`Relative.ROTATE_DELTA`,
    /// `PositionMoveRotation`) and whether `Relative.DELTA` is
    /// absent (delta movement zeroed).
    Ready {
        to: LevelId,
        pos: Vec3,
        yaw: f32,
        pitch: f32,
        ticket: Option<BlockPos>,
        delta_rot: f32,
        zero_delta: bool,
        /// `relatives` — the transition's `Relative` mask (`Relative`), carried
        /// on the position packet: the rotation values are deltas wherever it has
        /// `Y_ROT`/`X_ROT`.
        relatives: i32,
    },
    /// The destination side is not ready yet this tick — destination chunks were requested
    /// (`nether_destination`'s world-chunk gate) or the destination POI square is still queued behind a
    /// region write. Retry when it lands (`portal_tick` keeps the armed process at zero cooldown).
    Deferred,
    /// Vanilla's null destination (out of worldborder / unloaded destination
    /// level): cooldown set, process left to expire like vanilla's.
    Failed,
}

/// The per-player portal tick, called from `player_tick` (vanilla
/// `handlePortal` runs inside `Entity.baseTick` before the packet tick).
/// `PortalProcessor` advances the
/// process before any decision about transport; a veto only denies the trip.
pub fn portal_tick(server: &mut beichen_state::ServerState, eid: i32) {
    if !server.core().features.contains(beichen_state::features::Feature::Portals) {
        return;
    }
    // `ServerPlayer.showEndCredits` removes the player from the level
    // (`ServerPlayer`), so no further `entityInside` runs and the
    // End portal is never armed — vanilla's `wonGame` player waits for the
    // client's `PERFORM_RESPAWN` (`EndPortalBlock`). Without this
    // the next tick overlapped the same portal, armed it and teleported the
    // credits-watching player through `change_level_with` (dataToKeep 3 and
    // a fresh portal cooldown) instead of the `PlayerList.respawn` return.
    if server.players().players.get(&eid).is_some_and(|p| p.won_game) {
        return;
    }
    // `processPortalCooldown` (`Entity`) runs first, in `handlePortal`
    // at the top of `baseTick` (`Entity`). `entityInside` below is
    // reached later, from `move` → `checkInsideBlocks`, and refreshes the cooldown
    // of a player standing in a portal (`Player.setAsInsidePortal`). Refreshing
    // before the decrement left 9 where vanilla leaves 10 at the next command
    // boundary, which the respawn of a cross-dimension teleport carries.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        if p.portal_cooldown > 0 {
            p.portal_cooldown -= 1;
        }
    }
    // `entityInside` — every portal block the player's box overlaps sets
    // the portal process, but only for a traveller that passes
    // `canUsePortal(false)` (`NetherPortalBlock`,
    // `EndPortalBlock`, `EndGatewayBlock`): a rider does not.
    let overlap = if can_use_portal(server, eid) { portal_overlap(server, eid) } else { None };
    if let Some((kind, block_pos)) = overlap {
        // `EndPortalBlock.entityInside` (`EndPortalBlock`): in
        // the End, a player who has not seen the credits watches the
        // credits instead of travelling (`ServerPlayer.showEndCredits`).
        let credits = kind == PortalKind::End && {
            let p = server.players().players.get(&eid);
            let lvl = p.map(|p| p.level).unwrap_or(LevelId::OVERWORLD);
            let d = &server.level(lvl).dimension;
            d.namespace == "minecraft"
                && d.path == "the_end"
                && !server.level_knobs(lvl).paper_world.disable_end_credits
        } && !server.players().players.get(&eid).map(|p| p.seen_credits).unwrap_or(true);
        if credits {
            // `ServerPlayer.showEndCredits` (`ServerPlayer`):
            // remove from the level, WIN_GAME (event 4), mark seen and
            // `wonGame` — the client's `PERFORM_RESPAWN`
            // respawns with `keepAllPlayerData`
            // (`ServerGamePacketListenerImpl`).
            server.detach_player_from_level(eid);
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.seen_credits = true;
                p.won_game = true;
                p.conn.send(
                    wp::GameEvent::ID,
                    &wp::GameEvent { event: 4, param: 0.0 },
                );
            }
            return;
        }
        // `EndGatewayBlock.entityInside` gates on the block
        // entity's cooldown and consumes it on entry.
        let enter = if kind == PortalKind::EndGateway {
            let level = server.players().players.get(&eid).map(|p| p.level).unwrap_or(LevelId::OVERWORLD);
            crate::end_gateway::gateway_at(server, level, block_pos).is_some()
        } else {
            true
        };
        if enter {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.set_as_inside_portal(kind, block_pos);
            }
        }
    } else if let Some(p) = server.players_mut().players.get_mut(&eid) {
        // The deferred End-gateway trip ends once the traveller leaves the gateway.
        if let Some(process) = p.portal_process.as_mut() {
            process.release_retry();
        }
    }
    let Some(mut process) = server.players().players.get(&eid).and_then(|p| p.portal_process) else {
        return;
    };
    // `canUsePortal(false)` (`Entity`): not a passenger
    // and alive.
    let allowed = can_use_portal(server, eid);
    let transition_time = portal_transition_time(server, eid, process.kind);
    let time_before = process.time;
    // While the delay runs, start the destination's non-generating loads, every 4 ticks, for a trip the mode would
    // allow: a mode that listens to portals may veto it (`GameMode::on_portal` has side effects, so it cannot be
    // asked early), so it is only trusted once it has allowed a trip. Modes like UHC mute `EventKind::Portal`
    // whenever no portal-veto scenario is active so first-trip prefetch runs immediately. Neither the firing tick
    // nor a deferred retry (`time_before >= transition_time`) prefetches.
    if process.kind == PortalKind::Nether
        && time_before < transition_time
        && time_before % 4 == 0
        && (!server.listens(beichen_state::hooks::EventKind::Portal) || server.players().portal_trusted.contains(&eid))
    {
        if let Some(actor) = player_actor(server, eid) {
            prefetch_nether_destination(server, &actor);
        }
    }
    if process.process(allowed, transition_time) {
        // `PlayerPortalEvent`-style hook: a mode may veto the trip
        // (Meetups cancels every portal — `GameMode::on_portal`).
        let mut g = server.take_game_slot();
        let allow = g.as_mut().map(|g| g.on_portal(server.as_host_ops_mut(), eid, process.kind)).unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if allow {
            let pset = server.players_mut();
            if pset.portal_trusted.len() >= 256 {
                pset.portal_trusted.retain(|e| pset.players.contains_key(e));
            }
            pset.portal_trusted.insert(eid);
        } else {
            server.players_mut().portal_trusted.remove(&eid);
        }
        if !allow {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.portal_process = Some(process);
            }
            return;
        }
        let Some(actor) = player_actor(server, eid) else { return };
        match portal_destination(server, &actor) {
            Destination::Ready { to, pos, yaw, pitch, ticket, delta_rot, zero_delta, relatives, .. } => {
                let kind = process.kind;
                // `setPortalCooldown()` — `Entity.getDimensionChangingDelay()`
                // (players: 10, `Player`). The process itself is
                // kept (vanilla only clears it once it expires).
                if let Some(p) = server.players_mut().players.get_mut(&eid) {
                    p.portal_cooldown = beichen_player::dimension_changing_delay(true);
                    p.portal_process = Some(process);
                }
                // `Entity.teleportToPortalDestination` (`Entity`) tests
                // `level.isAllowedToEnterPortal(newLevel)` (gamerule `allow_entering_nether_using_portals`) and
                // `canTeleport` (always true for a player) AFTER the destination was computed; a skipped teleport
                // runs no post-transition, so it places no portal ticket either.
                if !is_allowed_to_enter_portal(server, to) {
                    return;
                }
                // `TeleportTransition.PLACE_PORTAL_TICKET`
                // (`TeleportTransition`) →
                // `Entity.placePortalTicket(BlockPos.containing(entity.position()))`
                // (`Entity`): a `PORTAL` ticket (level 30,
                // radius 3, timeout 300) at the arrival — the code is run by
                // `Entity.changeDimension`'s `postTeleportTransition
                // .onTransition(newEntity)` (`Entity`), i.e. AFTER
                // the entity lands in the new level. The nether path passes
                // the exit portal block instead (`NetherPortalBlock`
                // — `post = PLAY_PORTAL_SOUND.then(e -> e.placePortalTicket(pos))`).
                let ticket = ticket.unwrap_or_else(|| {
                    BlockPos::new(
                        pos.x.floor() as i32,
                        pos.y.floor() as i32,
                        pos.z.floor() as i32,
                    )
                });
                let cp = ChunkPos::new(ticket.x >> 4, ticket.z >> 4);
                server.level_mut(to).world.place_portal_ticket(cp);
                // `Entity.teleportSetPosition` (`Entity`) writes the transition's
                // calculated delta on the server too. The packet carries a zero
                // delta: `Relative.DELTA` + `Relative.ROTATE_DELTA` make the client
                // keep and rotate its current movement by the transition's yRot,
                // while an absent delta (or a zeroed transition) must be absolute so
                // the client zeroes too instead of keeping its old motion.
                let (velocity, wire_relatives) =
                    player_portal_delta(actor_velocity(server, &actor), delta_rot, zero_delta, relatives);
                // `Entity.changeDimension` → `newLevel.resetEmptyTime()`
                // (`Entity`) already runs inside `change_level`;
                // the ticket is what keeps it active past that.
                super::change_level_with(server, eid, to, pos, yaw, pitch, wire_relatives);
                if let Some(p) = server.players_mut().players.get_mut(&eid) {
                    p.delta = velocity;
                }
                // `TeleportTransition.PLAY_PORTAL_SOUND` (`TeleportTransition`): the
                // Nether and End entries and the End exit post it (`NetherPortalBlock`,
                // `EndPortalBlock`), so the traveller gets `SOUND_PORTAL_TRAVEL` (1032)
                // at `BlockPos.ZERO`, sent to that player alone. The End gateway posts no sound.
                if kind != PortalKind::EndGateway {
                    if let Some(p) = server.players().players.get(&eid) {
                        p.conn.send(
                            wp::LevelEvent::ID,
                            &wp::LevelEvent {
                                event_type: 1032,
                                pos: BlockPos::new(0, 0, 0),
                                data: 0,
                                global_event: false,
                            },
                        );
                    }
                }
            }
            Destination::Deferred => {
                // Destination chunks are still loading (see the
                // residency gates — vanilla's synchronous load cannot
                // observe this). Keep the armed process but leave the
                // cooldown at 0: `set_as_inside_portal` refreshes a
                // positive cooldown WITHOUT re-arming the process, so
                // with the cooldown set the next tick could never retry;
                // at 0 the process is updated again and fires as soon as
                // the prefetch lands.
                if let Some(p) = server.players_mut().players.get_mut(&eid) {
                    p.portal_cooldown = 0;
                    // The attempt transported nobody: the retry starts from the
                    // portal time it began with, so deferred ticks do not stack into
                    // the trip's `portalTime` (vanilla transports on its first attempt).
                    process.time = time_before;
                    process.retry_next_tick();
                    p.portal_process = Some(process);
                }
            }
            Destination::Failed => {
                // Vanilla's null destination: cooldown set, process kept
                // and left to decay/expire (a portal out of the
                // worldborder must not re-run the forcer every tick).
                if let Some(p) = server.players_mut().players.get_mut(&eid) {
                    p.portal_cooldown = beichen_player::dimension_changing_delay(true);
                    p.portal_process = Some(process);
                }
            }
        }
    } else if process.has_expired() {
        // `portalProcess = null` (`Entity`).
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.portal_process = None;
        }
    } else if let Some(p) = server.players_mut().players.get_mut(&eid) {
        // Decayed/undecided — write the updated process back.
        p.portal_process = Some(process);
    }
}

/// The non-player portal tick — the same `handlePortal` for any entity in
/// the store (`Entity`). Called from `entity_base_tick`
/// with the portal cells this tick's inside-block scan found.
/// `PortalProcessor` consumes the
/// inside tick independently of whether transport succeeds.
pub fn entity_portal_tick(server: &mut beichen_state::ServerState, eid: i32, cells: &[(PortalKind, BlockPos)]) {
    if !server.core().features.contains(beichen_state::features::Feature::Portals) {
        return;
    }
    // `entityInside` for the portal blocks the entity's box overlaps
    // (`NetherPortalBlock`, `EndPortalBlock`,
    // `EndGatewayBlock`). The block-side arm is
    // `if (entity.canUsePortal(false)) entity.setAsInsidePortal(this, pos)`.
    if can_use_portal(server, eid) {
        for &(kind, block_pos) in cells {
            let level = server.entity_level(eid);
            // `EndGatewayBlock.entityInside` also requires a block entity
            // that is not cooling down, and consumes the cooldown.
            if kind == PortalKind::EndGateway
                && crate::end_gateway::gateway_at(server, level, block_pos).is_none()
            {
                continue;
            }
            let delay = entity_dimension_changing_delay(server, eid);
            if let Some(e) = server.entity_of_mut(eid) {
                set_as_inside_portal(e, kind, block_pos, delay);
            }
            break;
        }
    }
    // A deferred End-gateway trip ends once the entity has left the gateway.
    if !cells.iter().any(|&(kind, _)| kind == PortalKind::EndGateway) {
        if let Some(e) = server.entity_of_mut(eid) {
            if let Some(process) = e.portal_process.as_mut() {
                process.release_retry();
            }
        }
    }
    // `processPortalCooldown` (`Entity`) — every entity, not
    // just a portal traveller, so the 300-tick delay after a trip decays.
    if let Some(e) = server.entity_of_mut(eid) {
        if e.portal_cooldown > 0 {
            e.portal_cooldown -= 1;
        }
    }
    let Some(mut process) = server.entity_of(eid).and_then(|e| e.portal_process) else {
        return;
    };
    let allowed = can_use_portal(server, eid);
    // `NetherPortalBlock.getPortalTransitionTime`: 0 for
    // everything that is not a `Player`; the end portal/gateway keep the
    // `Portal` interface default of 0 (`Portal`). So a
    // non-player transports on its FIRST inside tick.
    let transition_time = portal_transition_time(server, eid, process.kind);
    let time_before = process.time;
    if process.process(allowed, transition_time) {
        // `EntityPortalEvent` (`Entity`'s portal gate): a veto keeps the
        // entity in its dimension, as the player path's `on_portal` does.
        let mut g = server.take_game_slot();
        let allow = g.as_mut().map(|g| g.on_entity_portal(server.as_host_ops_mut(), eid, process.kind)).unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            if let Some(e) = server.entity_of_mut(eid) {
                e.portal_process = Some(process);
            }
            return;
        }
        // `this.setPortalCooldown()` (`Entity`) —
        // `getDimensionChangingDelay` (`Entity`): the
        // first passenger's delay when that passenger is a player
        // (10), else 300.
        let delay = entity_dimension_changing_delay(server, eid);
        if let Some(e) = server.entity_of_mut(eid) {
            e.portal_cooldown = delay;
            e.portal_process = Some(process);
        }
        let Some(actor) = entity_actor(server, eid) else { return };
        let destination = portal_destination(server, &actor);
        match destination {
            Destination::Ready { to, pos, yaw, pitch, ticket, delta_rot, zero_delta, relatives } => {
                // `Entity.handlePortal`'s gate order: `isAllowedToEnterPortal`
                // then `canTeleport` (`Entity`).
                if !is_allowed_to_enter_portal(server, to) || !can_teleport(server, &actor, to) {
                    return;
                }
                entity_change_dimension(server, &actor, to, pos, yaw, pitch, ticket, delta_rot, zero_delta, relatives);
            }
            Destination::Deferred => {
                // Same async-residency retry as the player path.
                // The attempt transported nobody: the retry starts from the portal
                // time it began with, so deferred ticks do not stack into the trip's
                // `portalTime` (vanilla transports on its first attempt).
                process.time = time_before;
                if let Some(e) = server.entity_of_mut(eid) {
                    e.portal_cooldown = 0;
                    process.retry_next_tick();
                    e.portal_process = Some(process);
                }
            }
            Destination::Failed => {
                let delay = entity_dimension_changing_delay(server, eid);
                if let Some(e) = server.entity_of_mut(eid) {
                    e.portal_cooldown = delay;
                    e.portal_process = Some(process);
                }
            }
        }
    } else if process.has_expired() {
        // `portalProcess = null` (`Entity`).
        if let Some(e) = server.entity_of_mut(eid) {
            e.portal_process = None;
        }
    } else if let Some(e) = server.entity_of_mut(eid) {
        e.portal_process = Some(process);
    }
}

/// `Entity.teleport(TeleportTransition)` → `teleportCrossDimension`
/// (`Entity`) for a non-player: eject the riders, send each
/// through with its own passenger transition, queue the entity's own move
/// (which carries `portalCooldown` + `portalProcess`, the `restoreFrom`
/// pair) and re-seat the riders on the new entity in the `CROSS_LEVEL`
/// drain.
#[allow(clippy::too_many_arguments)]
fn entity_change_dimension(
    server: &mut beichen_state::ServerState,
    actor: &PortalActor,
    to: LevelId,
    pos: Vec3,
    yaw: f32,
    pitch: f32,
    ticket: Option<BlockPos>,
    delta_rot: f32,
    zero_delta: bool,
    relatives: i32,
) {
    let eid = actor.eid;
    let from = actor.level;
    // `calculateAbsolute` for the rotation pair (`PositionMoveRotation`):
    // the entity's own rotation is the base of every relative axis.
    let (yaw, pitch) = absolute_rotation(actor.y_rot, actor.x_rot, yaw, pitch, relatives);
    // `if (!transition.asPassenger()) this.stopRiding();`
    // (`Entity`) — a traveller that rode something drops
    // the seat first (without the dismount-seat repositioning: the
    // transition writes the destination position right after).
    crate::passengers::detach(server, eid);
    // `List<Entity> oldPassengers = this.getPassengers();
    //  this.ejectPassengers();` (`Entity`).
    let riders: Vec<i32> = server
        .entity_of(eid)
        .map(|e| e.passengers.clone())
        .unwrap_or_default();
    for &rider in &riders {
        crate::passengers::detach(server, rider);
    }
    // `calculatePassengerTransition` (`Entity`): the
    // passenger keeps its offset from the vehicle. Every portal
    // transition carries `Relative.ROTATION`, so the rotation terms are
    // plain additions (`transition.yRot() + (passenger.getYRot() -
    // this.getYRot())`), exactly what the terms below compute.
    let mut rider_transitions: Vec<beichen_state::level::CrossLevelRider> = Vec::new();
    for &rider in &riders {
        let (rpos, ry, rx) = if let Some(p) = server.players().players.get(&rider) {
            (p.pos, p.y_rot, p.x_rot)
        } else if let Some(e) = server.entity_of(rider) {
            (e.feet_pos(), e.y_rot, e.x_rot)
        } else {
            continue;
        };
        rider_transitions.push(beichen_state::level::CrossLevelRider {
            eid: rider,
            pos: Vec3::new(
                pos.x + (rpos.x - actor.pos.x),
                pos.y + (rpos.y - actor.pos.y),
                pos.z + (rpos.z - actor.pos.z),
            ),
            yaw: ry + (yaw - actor.y_rot),
            pitch: rx + (pitch - actor.x_rot),
        });
    }
    // `newEntity.teleportSetPosition(...)` — the delta movement is the
    // current one, rotated by the transition's `ROTATE_DELTA` term (or
    // zeroed when `Relative.DELTA` is absent).
    let vel = if zero_delta {
        Vec3::default()
    } else {
        rotate_delta(actor_velocity(server, actor), delta_rot)
    };
    // `newLevel.resetEmptyTime()` (`Entity`) and
    // `postTeleportTransition` (the PORTAL ticket) both run in the drain,
    // in `Entity.teleportCrossDimension` order.
    server.effects_mut().cross_level.push(beichen_state::level::CrossLevelOp::MoveEntity {
        eid,
        from,
        to,
        pos,
        vel,
        rot: Some((yaw, pitch)),
        stop_riding: true,
        riders: rider_transitions,
        ticket,
        place_ticket: true,
    });
}

/// `ServerLevel.isAllowedToEnterPortal` (`ServerLevel`):
/// the `allow_entering_nether_using_portals` gamerule for a nether
/// destination, true for anything else.
pub fn is_allowed_to_enter_portal(server: &beichen_state::ServerState, to: LevelId) -> bool {
    let d = &server.level(to).dimension;
    if d.namespace == "minecraft" && d.path == "the_nether" {
        return beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::ALLOW_ENTERING_NETHER_USING_PORTALS,
        );
    }
    true
}

/// `Entity.canUsePortal(ignorePassenger = false)` (`Entity`)
/// `= !isPassenger() && isAlive()`, plus the two boss overrides:
/// `EnderDragon.canUsePortal` returns false
/// (`EnderDragon`) and `WitherBoss.canUsePortal` returns false
/// (`WitherBoss`). A player is a `LivingEntity` and passes the
/// same test; `LivingEntity.canUsePortal` also needs `!isSleeping()`
/// (`LivingEntity`), which this port does not model.
pub fn can_use_portal(server: &beichen_state::ServerState, eid: i32) -> bool {
    if let Some(p) = server.players().players.get(&eid) {
        return p.vehicle.is_none() && !p.dead;
    }
    let Some(e) = server.entity_of(eid) else { return false };
    match e.kind {
        // `EnderDragon`.
        beichen_player::entity::store::EntityKind::EnderDragon => false,
        // `WitherBoss` — the wither is a `Mob` variant.
        beichen_player::entity::store::EntityKind::Mob(_)
            if matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:wither") =>
        {
            false
        }
        _ => e.vehicle.is_none() && entity_alive(e),
    }
}

/// `Entity.canTeleport(from, to)` (`Entity`) plus the
/// `ThrownEnderpearl` override (`ThrownEnderpearl`).
fn can_teleport(server: &beichen_state::ServerState, actor: &PortalActor, to: LevelId) -> bool {
    let from_end = is_end(&server.level(actor.level).dimension.to_string());
    let to_overworld = server.level(to).dimension.to_string() == "minecraft:overworld";
    if from_end && to_overworld {
        // `ThrownEnderpearl.canTeleport`: an end→overworld pearl whose
        // owner is a `ServerPlayer` also needs that player's credits.
        if let Some(e) = server.entity_of(actor.eid) {
            if matches!(&e.data, EntData::Throwable { kind: beichen_player::entity::store::ThrowableKind::EnderPearl, .. })
                && let Some(owner) = e.owner
                && server.players().players.contains_key(&owner)
            {
                return server.players().players.get(&owner).map(|p| p.seen_credits).unwrap_or(false);
            }
        }
        // `Entity.canTeleport` refuses when a player aboard has not seen
        // the credits.
        for rider in server.entity_of(actor.eid).map(|e| e.passengers.clone()).unwrap_or_default() {
            if let Some(p) = server.players().players.get(&rider)
                && !p.seen_credits
            {
                return false;
            }
        }
    }
    true
}

/// `Entity.getDimensionChangingDelay` (`Entity`): a
/// `VehicleEntity` (boats and minecarts) answers a flat 10
/// (`VehicleEntity`, which overrides it regardless of riders);
/// otherwise the first passenger's delay when it is a `ServerPlayer` (10),
/// else 300.
fn entity_dimension_changing_delay(server: &beichen_state::ServerState, eid: i32) -> i32 {
    use beichen_player::entity::store::EntData;
    if server
        .entity_of(eid)
        .is_some_and(|e| matches!(e.data, EntData::Boat(_) | EntData::Minecart(_) | EntData::MinecartTnt { .. }))
    {
        return beichen_player::dimension_changing_delay(true);
    }
    let first_player_rider = server
        .entity_of(eid)
        .and_then(|e| e.passengers.first().copied())
        .map(|r| server.players().players.contains_key(&r))
        .unwrap_or(false);
    beichen_player::dimension_changing_delay(first_player_rider)
}

/// `NetherPortalBlock.getPortalTransitionTime` (`NetherPortalBlock`):
/// players use the gamerule matching invulnerability (creative/spectator
/// → `players_nether_portal_creative_delay`, else `…_default_delay`),
/// clamped to `>= 0`; everything else is 0. The end portal keeps the
/// `Portal` interface default of 0 (`Portal`) — it transports
/// on the first tick.
fn portal_transition_time(server: &beichen_state::ServerState, eid: i32, kind: PortalKind) -> i32 {
    // `Portal.getPortalTransitionTime` default 0 (`Portal`);
    // the end portal and the end gateway both use it.
    if matches!(kind, PortalKind::End | PortalKind::EndGateway) {
        return 0;
    }
    // `NetherPortalBlock.getPortalTransitionTime` (`NetherPortalBlock`): a player waits the gamerule
    // matching `Abilities.invulnerable` (creative and spectator set it), anything else 0.
    let is_player = server.players().players.contains_key(&eid);
    let invulnerable = server
        .players().players
        .get(&eid)
        .map(|p| {
            p.gamemode == beichen_player::GAMEMODE_CREATIVE
                || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
        })
        .unwrap_or(false);
    beichen_world::portal::exit::portal_transition_time(&server.core().gamerules, is_player, invulnerable)
}

/// `Entity.checkInsideBlocks` for the portal blocks under `eid`: every
/// cell the player's AABB overlaps whose block is a portal is tested
/// against the block's collision shape.
fn portal_overlap(server: &beichen_state::ServerState, eid: i32) -> Option<(PortalKind, BlockPos)> {
    let p = server.players().players.get(&eid)?;
    let box_ = movement::player_box(p.pose, p.pos);
    portal_cells(server, p.level, &box_)
}

/// The portal cells `box_` is inside, per block (vanilla
/// `Block.getEntityInsideCollisionShape` + `collidedWithShapeMovingFrom`,
/// `Entity`). First match wins, in the scan's cell order.
fn portal_cells(server: &beichen_state::ServerState, level: LevelId, box_: &Aabb) -> Option<(PortalKind, BlockPos)> {
    let world = &server.level(level).world;
    let min_x = box_.min_x.floor() as i32;
    let max_x = box_.max_x.floor() as i32;
    let min_y = box_.min_y.floor() as i32;
    let max_y = box_.max_y.floor() as i32;
    let min_z = box_.min_z.floor() as i32;
    let max_z = box_.max_z.floor() as i32;
    for x in min_x..=max_x {
        for y in min_y..=max_y {
            for z in min_z..=max_z {
                let pos = BlockPos::new(x, y, z);
                let Some((kind, cell)) = portal_cell_shape(world.block_state(pos), pos) else { continue };
                if cell.intersects(box_) {
                    return Some((kind, pos));
                }
            }
        }
    }
    None
}

/// `PortalProcessor.getPortalDestination` → the portal block's
/// `getPortalDestination(currentLevel, entity, entryPos)`.
fn portal_destination(server: &mut beichen_state::ServerState, actor: &PortalActor) -> Destination {
    match actor.kind {
        PortalKind::Nether => nether_destination(server, actor),
        PortalKind::End => end_destination(server, actor),
        PortalKind::EndGateway => end_gateway_destination(server, actor),
    }
}

/// `EndGatewayBlock.getPortalDestination` (`EndGatewayBlock`)
/// over `TheEndGatewayBlockEntity.getPortalPosition`.
///
/// The exit gateway creation is deferred one tick: a traveller through an
/// End gateway with no exit first needs the island/tallest-block scan,
/// which the async chunk IO may not have resident yet. `Deferred` keeps
/// the traveller in place; the portal process re-runs next tick.
fn end_gateway_destination(server: &mut beichen_state::ServerState, actor: &PortalActor) -> Destination {
    let level = actor.level;
    let entry = actor.entry;
    // `entity instanceof ThrownEnderpearl` uses `Relative.set()` — i.e.
    // the delta is ZEROED and no rotation applies; a player keeps
    // DELTA + ROTATION (`Relative.union(Relative.DELTA,
    // Relative.ROTATION)`, `EndGatewayBlock`), i.e. the
    // gateway teleport preserves the look and the movement.
    let pearl = server
        .entity_of(actor.eid)
        .map(|e| matches!(&e.data, EntData::Throwable { kind: beichen_player::entity::store::ThrowableKind::EnderPearl, .. }))
        .unwrap_or(false);
    match crate::end_gateway::portal_position(server, level, entry) {
        Some(target) => Destination::Ready {
            to: level,
            pos: target,
            yaw: 0.0,
            pitch: 0.0,
            ticket: None,
            delta_rot: 0.0,
            zero_delta: pearl,
            relatives: if pearl { 0 } else { RELATIVE_DELTA | RELATIVE_ROTATION },
        },
        None => Destination::Deferred,
    }
}

/// `NetherPortalBlock.getPortalDestination` (`NetherPortalBlock`):
/// the paired overworld/nether level, the entry scaled by
/// `DimensionType.getTeleportationScale`, the POI search (radius 16 when
/// travelling to the nether, else 128 — Paper replaces it with
/// `portal-search-radius`), else `PortalForcer.createPortal` (spiral
/// radius 16 — Paper `portal-create-radius`).
fn nether_destination(server: &mut beichen_state::ServerState, actor: &PortalActor) -> Destination {
    nether_destination_step(server, actor, false)
}

/// Starts the destination's loads while a survival player's portal timer runs. Vanilla loads the destination
/// synchronously once the transition delay (`NetherPortalBlock.getPortalTransitionTime`, 80 ticks) has elapsed;
/// the port's async IO needs the POI square and the exit chunks resident first, so the same gates run at the start
/// of the delay and the real attempt finds them ready. It builds and moves nothing.
pub fn prefetch_nether_destination(server: &mut beichen_state::ServerState, actor: &PortalActor) {
    let _ = nether_destination_step(server, actor, true);
}

/// [`Self::nether_destination`]; with `prefetch_only` it stops after the residency gates and returns
/// [`Destination::Deferred`] instead of building or finding the exit.
fn nether_destination_step(server: &mut beichen_state::ServerState, actor: &PortalActor, prefetch_only: bool) -> Destination {
    let from_level = actor.level;
    let entity_pos = actor.pos;
    let entry = actor.entry;
    let (w, h) = (actor.dims.0 as f64, actor.dims.1 as f64);
    let from_spec = server.level(from_level).spec;
    let to_nether = {
        let d = &server.level(from_level).dimension;
        d.namespace != "minecraft" || d.path != "the_nether"
    };
    let to_dim = if to_nether { "minecraft:the_nether" } else { "minecraft:overworld" };
    let Some(to) = server.level_by_dimension(to_dim) else { return Destination::Failed };
    // The rule is not read here: `Entity.handlePortal` (`Entity`) builds the destination first (the
    // exit is found or created, loading and generating its chunks), and only `teleportToPortalDestination`
    // (`Entity`) tests `ServerLevel.isAllowedToEnterPortal` (`ServerLevel`). The delay's
    // prefetch, which is not a trip, skips a forbidden one.
    if prefetch_only && !is_allowed_to_enter_portal(server, to) {
        return Destination::Deferred;
    }
    let to_spec = server.level(to).spec;
    // `approximateExitPos = newWorldBorder.clampToBounds(x * scale, y, z * scale)`
    let approx = beichen_world::portal::exit::approximate_exit(&server.level(to).border, from_spec, to_spec, entity_pos);
    // Vanilla `findClosestPortalPosition` radius (`PortalForcer`);
    // Paper swaps in `portal-search-radius` / `portal-create-radius`.
    let kn = server.level_knobs(from_level);
    let (search_radius, create_radius) = if kn.base != beichen_paper::KnobBase::Vanilla {
        (kn.paper_world.portal_search_radius, kn.paper_world.portal_create_radius)
    } else if to_nether {
        (
            beichen_world::portal::forcer::NETHER_PORTAL_RADIUS,
            beichen_world::portal::forcer::NETHER_PORTAL_RADIUS,
        )
    } else {
        (
            beichen_world::portal::forcer::OVERWORLD_PORTAL_RADIUS,
            beichen_world::portal::forcer::NETHER_PORTAL_RADIUS,
        )
    };
    // `findClosestPortalPosition(approx, toNether, worldBorder)` (`PortalForcer`).
    // Its first step is `PoiManager.ensureLoadedAndValid` (`PoiManager` → `SectionStorage
    // .getOrLoad`), which unpacks the square's sections on the calling thread, so vanilla's search can never
    // look at a square whose POI data is still on disk. The port reads a chunk whose region has a queued
    // write on the fs-writer *behind* that write (`poi.rs`), and until the prefetch installs, its sections —
    // and every portal record in them — read as absent. Searching now would answer "no portal" for one that
    // exists, and `createPortal` below would build a duplicate next to it: a portal within `create_radius`
    // of `approx` is rescued by the world-chunk deferral below (its chunk load fetches its POI), but one
    // 17..=search_radius blocks out never is. Defer the whole step instead, like the chunk gate below.
    let poi_ready = {
        let l = &mut server.worlds_mut().levels[to.0 as usize];
        l.poi.ensure_loaded_and_valid(&mut l.world, approx, search_radius)
    };
    if !poi_ready {
        return Destination::Deferred;
    }
    let found = {
        let l = &mut server.worlds_mut().levels[to.0 as usize];
        beichen_world::portal::forcer::find_closest_portal_position(
            &mut l.poi,
            &l.border,
            approx,
            search_radius,
            &|pos| l.world.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4)).is_some(),
            &|pos| l.world.block_state(pos),
        )
    };
    // `NetherPortalBlock`: a spectator with no exit portal
    // gets a null destination before `createPortal` runs.
    if found.is_none() && actor.is_spectator {
        return Destination::Failed;
    }
    // Destination chunks that must be RESIDENT before the forcer runs:
    // vanilla loads them synchronously (`PoiManager.ensureLoadedAndValid`
    // for the scan, `Level.setBlock` inside `createPortal`), so its
    // rectangle scan and its frame writes always see real chunks. With
    // async chunk IO a cold chunk reads as AIR and `set_block` silently
    // fails — the transition would land the traveller in empty terrain.
    // Request the needed chunks and defer a tick instead (`handlePortal`
    // keeps the armed process while the entity stands in the portal, so
    // the whole destination step just retries); ±2 chunks covers the
    // 21-block rectangle scan and the ±16-block `createPortal` spiral.
    let needed: Vec<ChunkPos> = match found {
        Some(p) => {
            let (cx, cz) = (p.x >> 4, p.z >> 4);
            (-2..=2)
                .flat_map(|dx| (-2..=2).map(move |dz| ChunkPos::new(cx + dx, cz + dz)))
                .collect()
        }
        None => {
            let (x0, z0) = (approx.x - create_radius, approx.z - create_radius);
            let (x1, z1) = (approx.x + create_radius, approx.z + create_radius);
            ((x0 >> 4)..=(x1 >> 4))
                .flat_map(|cx| ((z0 >> 4)..=(z1 >> 4)).map(move |cz| ChunkPos::new(cx, cz)))
                .collect()
        }
    };
    let missing: Vec<ChunkPos> = {
        let l = &server.level(to);
        needed.iter().copied().filter(|cp| l.world.chunk(*cp).is_none()).collect()
    };
    if prefetch_only {
        // During the delay only STORED chunks around an existing exit portal are loaded, without generating or
        // promoting anything: the trip may still be cancelled, so these reads must warm existing data only and
        // never materialize terrain early. The chunks of a portal that has to be created are requested by the
        // real attempt. Keep the whole residency square held while the stored reads land so the first chunks
        // cannot age out behind the last one.
        if found.is_some() {
            let world = &mut server.level_mut(to).world;
            for cp in missing {
                world.request_stored_load(cp);
            }
            for cp in &needed {
                world.hold_unviewed(*cp);
            }
        }
        return Destination::Deferred;
    }
    if !missing.is_empty() {
        let world = &mut server.level_mut(to).world;
        for cp in missing {
            world.request_load(cp);
        }
        // This deferred pass runs again on the next tick. Hold every chunk of the square — including the
        // ones already resident — or an early load can pass the 200-tick unviewed eviction while a slow
        // generation of the last chunks is still in flight, making the residency gate impossible to finish.
        for cp in &needed {
            world.hold_unviewed(*cp);
        }
        // Defer: the process re-fires next tick (see `portal_tick`).
        return Destination::Deferred;
    }
    let exit_rect = if let Some(found_pos) = found {
        // `BlockUtil.getLargestRectangleAround(pos, portalState.axis, 21, Y, 21, sameState)`
        // (`NetherPortalBlock`).
        Some(beichen_world::portal::exit::found_exit_rectangle(&server.level(to).world, found_pos))
    } else {
        // `createPortal(approx, sourcePortalAxis)` (`NetherPortalBlock`).
        let source_axis =
            Axis::of_portal(server.level(from_level).world.block_state(entry)).unwrap_or(Axis::X);
        let border = server.level(to).border.clone();
        let mut ctx = server.level_ctx(to);
        beichen_world::portal::forcer::create_portal(
            &mut ctx,
            approx,
            source_axis,
            to_spec.min_y,
            to_spec.max_placeable_y(),
            create_radius,
            &border,
        )
    };
    // "Unable to create a portal, likely target out of worldborder"
    let Some(exit_rect) = exit_rect else { return Destination::Failed };
    let (arrival, output_rotation) = beichen_world::portal::exit::arrival(
        &server.level(from_level).world,
        entry,
        actor.pos,
        (w as f32, h as f32),
        &server.level(to).world,
        &server.level(to).border,
        exit_rect,
        actor.resets_forward_offset,
    );
    // `NetherPortalBlock`: a LINKED exit portal places the
    // ticket at the found portal block; a CREATED one uses
    // `TeleportTransition.PLACE_PORTAL_TICKET`, i.e. the arrival position.
    Destination::Ready {
        to,
        pos: arrival,
        yaw: output_rotation,
        pitch: 0.0,
        ticket: found,
        // `Relative.DELTA | Relative.ROTATION` with `outputRotation` as the
        // transition's yRot: `PositionMoveRotation.calculateAbsolute`
        // rotates the current delta by `source.yRot - absoluteYRot`, i.e.
        // by `-outputRotation`.
        delta_rot: -output_rotation,
        zero_delta: false,
        relatives: RELATIVE_DELTA | RELATIVE_ROTATION,
    }
}

/// `EndPortalBlock.getPortalDestination` (`EndPortalBlock`):
/// overworld→end builds the obsidian platform at `ServerLevel.END_SPAWN_POINT`
/// (100, 50, 0) and drops the traveller at its bottom centre (a player one
/// block lower), facing west; end→overworld returns
/// `findRespawnPositionAndUseSpawnBlock` for a player and
/// `Entity.adjustSpawnLocation` (`Entity`) for anything
/// else. `getPortalTransitionTime` uses the `Portal` interface default of
/// 0, so an end portal teleports on the first tick
/// (`Portal`).
fn end_destination(server: &mut beichen_state::ServerState, actor: &PortalActor) -> Destination {
    let from_level = actor.level;
    let from_end = is_end(&server.level(from_level).dimension.to_string());
    if from_end {
        if actor.is_player {
            // `serverPlayer.findRespawnPositionAndUseSpawnBlock(false, DO_NOTHING)`
            // — the respawn config's dimension level and its spawn-block
            // stand-up position (consume=false: the portal trip never spends
            // an anchor charge; `EndPortalBlock`).
            let eid = actor.eid;
            if let Some((cfg_level, cfg_pos)) =
                beichen_combat::health::respawn_config_location(server, eid)
            {
                // `top_solid`/`block_state` over a cold chunk read as empty
                // air (vanilla's `findRespawnPosition` loads synchronously);
                // residency gate like the nether forcer.
                let cp = ChunkPos::new(cfg_pos.x >> 4, cfg_pos.z >> 4);
                if server.level(cfg_level).world.chunk(cp).is_none() {
                    server.level_mut(cfg_level).world.request_load(cp);
                    return Destination::Deferred;
                }
            }
            let transition = beichen_combat::health::find_respawn_position_and_use_spawn_block(
                server, eid, false,
            );
            let to = transition.level;
            let cp = ChunkPos::new(
                (transition.pos.x.floor() as i32) >> 4,
                (transition.pos.z.floor() as i32) >> 4,
            );
            if server.level(to).world.chunk(cp).is_none() {
                server.level_mut(to).world.request_load(cp);
                return Destination::Deferred;
            }
            if transition.missing_respawn_block {
                // `ServerPlayer.teleport` → `NO_RESPAWN_BLOCK_AVAILABLE`
                // (`ServerPlayer`).
                if let Some(p) = server.players().players.get(&eid) {
                    p.conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 0, param: 0.0 });
                }
            }
            // `EndPortalBlock.getPortalDestination` returns
            // `PLAY_PORTAL_SOUND.then(TeleportTransition.PLACE_PORTAL_TICKET)`
            // (`EndPortalBlock`), i.e. the arrival position.
            return Destination::Ready {
                to,
                pos: transition.pos,
                yaw: transition.yaw,
                pitch: transition.pitch,
                ticket: None,
                delta_rot: 0.0,
                zero_delta: false,
                relatives: 0,
            };
        }
        // `Entity.adjustSpawnLocation` (`Entity`): the
        // respawn data's column centre, lifted to
        // `MOTION_BLOCKING_NO_LEAVES + 1`.
        let Some(to) = server.level_by_dimension("minecraft:overworld") else {
            return Destination::Failed;
        };
        let spawn = server.spawn_block();
        let cp = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
        if server.level(to).world.chunk(cp).is_none() {
            server.level_mut(to).world.request_load(cp);
            return Destination::Deferred;
        }
        let y = server.level(to).world.top_solid(spawn.x, spawn.z) + 1;
        let pos = Vec3::new(spawn.x as f64 + 0.5, y as f64, spawn.z as f64 + 0.5);
        // `relatives = Relative.union(Relative.DELTA, Relative.ROTATION)`
        // and `yRot = respawnData.yaw()`: both rotations are RELATIVE, so
        // the absolute values are the traveller's own plus the respawn
        // data's, and the delta rotates by `-yaw`.
        let dat = &server.level(to).world.level_dat;
        let (yaw_rel, pitch_rel) = (dat.spawn_yaw, dat.spawn_pitch);
        return Destination::Ready {
            to,
            pos,
            yaw: yaw_rel,
            pitch: pitch_rel,
            ticket: None,
            delta_rot: -yaw_rel,
            zero_delta: false,
            relatives: RELATIVE_DELTA | RELATIVE_ROTATION,
        };
    }
    let Some(to) = server.level_by_dimension("minecraft:the_end") else {
        return Destination::Failed;
    };
    // `ServerLevel.END_SPAWN_POINT`.
    let spawn_block = BlockPos::new(100, 50, 0);
    // `EndPlatformFeature.createEndPlatform(newLevel,
    // BlockPos.containing(spawnPos).below(), true)`.
    // Same async-residency guard as the nether forcer: the platform
    // write must not silently no-op over cold chunks (vanilla's
    // `Level.setBlock` loads them synchronously).
    let needed: Vec<ChunkPos> = {
        let (x0, z0) = (spawn_block.x - 2, spawn_block.z - 2);
        let (x1, z1) = (spawn_block.x + 2, spawn_block.z + 2);
        ((x0 >> 4)..=(x1 >> 4))
            .flat_map(|cx| ((z0 >> 4)..=(z1 >> 4)).map(move |cz| ChunkPos::new(cx, cz)))
            .collect()
    };
    let missing: Vec<ChunkPos> = {
        let l = &server.level(to);
        needed.into_iter().filter(|cp| l.world.chunk(*cp).is_none()).collect()
    };
    if !missing.is_empty() {
        for cp in missing {
            server.level_mut(to).world.request_load(cp);
        }
        return Destination::Deferred;
    }
    {
        let mut ctx = server.level_ctx(to);
        beichen_world::portal::create_end_platform(
            &mut ctx,
            BlockPos::new(spawn_block.x, spawn_block.y - 1, spawn_block.z),
            true,
        );
    }
    // `spawnPos.subtract(0.0, 1.0, 0.0)` for players only;
    // yaw = `Direction.WEST.toYRot()` = 90 ABSOLUTE (Y_ROT is not a
    // relative of this transition), pitch keeps its current value
    // (X_ROT is).
    let y = if actor.is_player {
        spawn_block.y as f64 - 1.0
    } else {
        spawn_block.y as f64
    };
    let pos = Vec3::new(spawn_block.x as f64 + 0.5, y, spawn_block.z as f64 + 0.5);
    Destination::Ready {
        to,
        pos,
        yaw: 90.0,
        pitch: 0.0,
        ticket: None,
        // `ROTATE_DELTA` with `source.yRot - absoluteYRot`.
        delta_rot: actor.y_rot - 90.0,
        zero_delta: false,
        relatives: RELATIVE_DELTA | wp::Relatives::X_ROT,
    }
}

/// The [`PortalActor`] view of a player standing in a portal.
fn player_actor(server: &beichen_state::ServerState, eid: i32) -> Option<PortalActor> {
    let p = server.players().players.get(&eid)?;
    let process = p.portal_process?;
    let box_ = movement::player_box(p.pose, p.pos);
    Some(PortalActor {
        eid,
        level: p.level,
        pos: p.pos,
        y_rot: p.y_rot,
        x_rot: p.x_rot,
        dims: (
            (box_.max_x - box_.min_x) as f32,
            (box_.max_y - box_.min_y) as f32,
        ),
        kind: process.kind,
        entry: process.entry,
        is_player: true,
        is_spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
        resets_forward_offset: true,
    })
}

/// The [`PortalActor`] view of a non-player entity standing in a portal.
fn entity_actor(server: &beichen_state::ServerState, eid: i32) -> Option<PortalActor> {
    let e = server.entity_of(eid)?;
    let process = e.portal_process?;
    Some(PortalActor {
        eid,
        level: e.level,
        pos: e.feet_pos(),
        y_rot: e.y_rot,
        x_rot: e.x_rot,
        dims: entity_portal_dims(e),
        kind: process.kind,
        entry: process.entry,
        is_player: false,
        is_spectator: false,
        resets_forward_offset: resets_forward_offset(e.kind),
    })
}

fn is_end(dimension: &str) -> bool {
    dimension == "minecraft:the_end"
}

/// `Entity.isAlive()` (`Entity`) for a non-living entity,
/// `LivingEntity.isAlive()` (`LivingEntity`) for the rest: not
/// removed, and a living entity's health is above zero.
fn entity_alive(e: &beichen_player::entity::store::NonPlayerEntity) -> bool {
    if e.removed {
        return false;
    }
    match &e.data {
        EntData::Mob(mob) => mob.living.health > 0.0,
        EntData::Dragon(d) => d.health > 0.0,
        _ => true,
    }
}

/// `Entity.getDimensions(pose)` for a store entity — the same pair
/// [`NonPlayerEntity::feet_pos`] uses (babies scale, slime sizes).
fn entity_portal_dims(e: &beichen_player::entity::store::NonPlayerEntity) -> (f32, f32) {
    match &e.data {
        EntData::Mob(mob) => mob.dims(),
        _ => e.kind.dims(),
    }
}

/// `Entity.getRelativePortalPosition`'s forward reset: `LivingEntity.resetForwardDirectionOfRelativePortalPosition`
/// (`LivingEntity`), which `AbstractBoat` (`AbstractBoat`) and `AbstractMinecart`
/// (`AbstractMinecart`) call too. Living kinds, boats and every minecart (`MinecartTNT extends
/// AbstractMinecart`) take it; items and other plain entities keep the forward offset.
fn resets_forward_offset(kind: beichen_player::entity::store::EntityKind) -> bool {
    kind.is_living() || kind.is_boat() || kind.is_minecart() || matches!(kind, beichen_player::entity::store::EntityKind::TntMinecart)
}

/// `Entity.position()` for the actor's delta-movement rotation.
fn actor_velocity(server: &beichen_state::ServerState, actor: &PortalActor) -> Vec3 {
    if actor.is_player {
        return server.players().players.get(&actor.eid).map(|p| p.delta).unwrap_or_default();
    }
    server.entity_of(actor.eid).map(|e| e.vel).unwrap_or_default()
}

/// `PositionMoveRotation.calculateAbsolute`'s delta for a player portal exit
/// (`Entity.teleportSetPosition`): the portal transitions carry a zero delta,
/// so `Relative.DELTA` keeps (and `Relative.ROTATE_DELTA` rotates) the current
/// movement while its absence zeroes the movement. The packet always carries
/// a zero delta, hence a relative delta mask would keep the client's old motion
/// in place; when the transition zeroes the movement the delta bits are dropped
/// from the wire mask so the client zeroes as well.
fn player_portal_delta(old_velocity: Vec3, delta_rot: f32, zero_delta: bool, relatives: i32) -> (Vec3, i32) {
    let delta_bits = wp::Relatives::DELTA_X | wp::Relatives::DELTA_Y | wp::Relatives::DELTA_Z;
    if zero_delta || relatives & delta_bits == 0 {
        let wire = if zero_delta { relatives & !RELATIVE_DELTA } else { relatives };
        (Vec3::ZERO, wire)
    } else {
        (rotate_delta(old_velocity, delta_rot), relatives)
    }
}

/// `Vec3.yRot(radians)` (`Vec3`) — the `ROTATE_DELTA` term of
/// `PositionMoveRotation.calculateAbsolute`.
fn rotate_delta(v: Vec3, degrees: f32) -> Vec3 {
    if degrees == 0.0 {
        return v;
    }
    let radians = (degrees as f64).to_radians() as f32;
    let cos = mc_worldgen::mth::cos(f64::from(radians)) as f64;
    let sin = mc_worldgen::mth::sin(f64::from(radians)) as f64;
    Vec3::new(v.x * cos + v.z * sin, v.y, v.z * cos - v.x * sin)
}

/// `Entity.setAsInsidePortal` (`Entity`) for a store entity:
/// on cooldown → `setPortalCooldown()`, which takes `getDimensionChangingDelay`
/// (`Entity`: the first passenger's delay when it is a player,
/// else 300). The caller resolves `delay`; otherwise (re)start or update the
/// portal process.
pub fn set_as_inside_portal(
    e: &mut beichen_player::entity::store::NonPlayerEntity,
    kind: PortalKind,
    pos: BlockPos,
    delay: i32,
) {
    if e.portal_cooldown > 0 {
        e.portal_cooldown = delay;
    } else if e.portal_process.map(|p| p.kind) != Some(kind) {
        e.portal_process = Some(PortalProcess::new(kind, pos));
    } else if let Some(p) = e.portal_process.as_mut() {
        if !p.inside_this_tick {
            p.entry = pos;
            p.inside_this_tick = true;
        }
    }
}

/// World-space contact shape shared by player and entity portal scans.
pub fn portal_cell_shape(state: BlockState, pos: BlockPos) -> Option<(PortalKind, Aabb)> {
    let (x, y, z) = (pos.x, pos.y, pos.z);
    match state.block().name() {
        // `NetherPortalBlock` does not override `getEntityInsideCollisionShape`:
        // the default is the full block shape (`BlockBehaviour`), not the thin
        // outline `getShape` returns. Using the outline here loses contacts at
        // the portal cell's edges/corners and leaves the process unarmed.
        "minecraft:nether_portal" => Some((
            PortalKind::Nether,
            Aabb::new(
                x as f64,
                y as f64,
                z as f64,
                x as f64 + 1.0,
                y as f64 + 1.0,
                z as f64 + 1.0,
            ),
        )),
        // `EndPortalBlock.SHAPE = Block.column(16, 6, 12)`
        // (`EndPortalBlock`): full XZ, y 6/16..12/16.
        "minecraft:end_portal" => Some((
            PortalKind::End,
            Aabb::new(
                x as f64,
                y as f64 + 6.0 / 16.0,
                z as f64,
                x as f64 + 1.0,
                y as f64 + 12.0 / 16.0,
                z as f64 + 1.0,
            ),
        )),
        // `EndGatewayBlock` is a full-block cube (its `getShape` has no
        // override, `EndGatewayBlock`): the entity is inside when its box
        // overlaps the cell.
        "minecraft:end_gateway" => Some((
            PortalKind::EndGateway,
            Aabb::new(
                x as f64,
                y as f64,
                z as f64,
                x as f64 + 1.0,
                y as f64 + 1.0,
                z as f64 + 1.0,
            ),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod relative_tests {
    use super::*;

    /// The wire bit of each `Relative` is its ordinal (`Relative`: X 0 … ROTATE_DELTA 8).
    /// The oracle sends 496 on the End arrival (`EndPortalBlock`: DELTA + X_ROT) and 504
    /// on the Nether and gateway arrivals (`NetherPortalBlock`, `EndGatewayBlock`:
    /// DELTA + ROTATION).
    #[test]
    fn portal_relative_masks_match_the_oracle_flags() {
        assert_eq!(RELATIVE_ROTATION, 24);
        assert_eq!(RELATIVE_DELTA | wp::Relatives::X_ROT, 496);
        assert_eq!(RELATIVE_DELTA | RELATIVE_ROTATION, 504);
    }

    /// `PositionMoveRotation.calculateAbsolute` (`PositionMoveRotation`): a relative
    /// axis adds to the current value, an absolute one is taken as it is, pitch is clamped.
    #[test]
    fn relative_rotation_adds_to_the_current_value_and_clamps_pitch() {
        // End arrival: yaw absolute 90, pitch relative 0 (X_ROT only) keeps the pitch.
        assert_eq!(absolute_rotation(-45.0, 30.0, 90.0, 0.0, RELATIVE_DELTA | wp::Relatives::X_ROT), (90.0, 30.0));
        // Nether arrival: both rotations relative.
        assert_eq!(absolute_rotation(10.0, 20.0, 90.0, 0.0, RELATIVE_DELTA | RELATIVE_ROTATION), (100.0, 20.0));
        assert_eq!(absolute_rotation(0.0, 80.0, 0.0, 30.0, RELATIVE_ROTATION).1, 90.0);
    }

    /// A player exiting a portal carries the transition's delta: an absent/zeroed
    /// delta drops the relative delta bits (the packet's delta is zero, so an
    /// absolute zero zeroes the client too), while a rotated delta keeps the
    /// current movement rotated by the transition's yRot.
    #[test]
    fn player_portal_exit_delta_matches_the_relative_mask() {
        let v = Vec3::new(0.3, 0.2, 0.0);
        // zero_delta: velocity zeroed and RELATIVE_DELTA (incl. ROTATE_DELTA) cleared.
        let (vel, wire) = player_portal_delta(v, 0.0, true, RELATIVE_DELTA | RELATIVE_ROTATION);
        assert_eq!((vel.x, vel.y, vel.z), (0.0, 0.0, 0.0));
        assert_eq!(wire & RELATIVE_DELTA, 0);
        assert_eq!(wire & RELATIVE_ROTATION, RELATIVE_ROTATION);
        // Rotated delta: velocity rotated by -90° (`yRot(-90)`), mask preserved.
        let (vel, wire) = player_portal_delta(v, -90.0, false, RELATIVE_DELTA | RELATIVE_ROTATION);
        assert!(vel.x.abs() < 1e-5, "x={}", vel.x);
        assert!((vel.y - 0.2).abs() < 1e-12, "y={}", vel.y);
        assert!((vel.z - 0.3).abs() < 1e-5, "z={}", vel.z);
        assert_eq!(wire, RELATIVE_DELTA | RELATIVE_ROTATION);
        // No delta relative bit (a respawn transition): absolute zero, mask untouched.
        let (vel, wire) = player_portal_delta(v, 0.0, false, 0);
        assert_eq!((vel.x, vel.y, vel.z), (0.0, 0.0, 0.0));
        assert_eq!(wire, 0);
    }
}
