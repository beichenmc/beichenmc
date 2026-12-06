//! Spectator camera — `ServerPlayer.camera` (`ServerPlayer`), the
//! packets that move it and the per-tick follow.
//!
//! Vanilla anchors:
//! - `ServerPlayer.getCamera` (`ServerPlayer`): `null` means
//!   the player itself, so the camera field is `Option<i32>` here.
//! - `ServerPlayer.setCamera`: on a change, teleport to the new
//!   camera's position with `resetCamera = false`, `move` the chunk source,
//!   send `ClientboundSetCameraPacket` and `resetPosition()`.
//! - `ServerPlayer.tick`'s camera block: while the camera is not
//!   the player, `absSnapTo` the camera's position and rotation, move the
//!   chunk source, and drop back to the player when `wantsToStopRiding`
//!   (`Player.isShiftKeyDown`, `Player`) is set — or when the
//!   camera entity is gone.
//! - `ServerGamePacketListenerImpl.handleSpectatorAction`: a
//!   loaded (`hasClientLoaded`) spectator whose target is a live,
//!   pickable entity inside the world border and
//!   `isWithinEntityInteractionRange(box, 3.0)`.
//! - `ServerGamePacketListenerImpl.handleTeleportToEntityPacket`
//!   : a spectator teleports to the first level where the
//!   entity id resolves, keeping the player's own rotation
//!   (`entity.getYRot()`, `entity.getXRot()` per).
//!
//! Cost: one `SetCamera` packet per camera change, one `abs_snap` per
//! spectating player per tick (a `PlayerPosition` only when it moved), and an
//! O(1) map lookup for the camera entity. Nothing allocates per non-spectator.

use beichen_player::conn::ConnExt;
use mc_protocol::packets::play_clientbound_world as wp;
use beichen_state::ServerState;
use crate::host::CombatOps as _;
use beichen_player::GAMEMODE_SPECTATOR;
use mc_data::math::Vec3;

/// `ServerPlayer.getCamera()` (`ServerPlayer`).
#[inline]
pub fn camera_of(server: &ServerState, eid: i32) -> Option<i32> {
    server.players().players.get(&eid).map(|p| p.camera.unwrap_or(eid))
}

/// `ServerPlayer.setCamera(Entity)` (`ServerPlayer`).
///
/// `new_camera == None` is vanilla's `setCamera(this)` — the player itself.
pub fn set_camera(server: &mut ServerState, eid: i32, new_camera: Option<i32>) {
    // `this.camera = newCamera == null ? this : newCamera`.
    let target = match new_camera {
        None => eid,
        Some(t) if t == eid => eid,
        Some(t) => t,
    };
    let old = camera_of(server, eid).unwrap_or(eid);
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    p.camera = if target == eid { None } else { Some(target) };
    if old == target {
        // `if (oldCamera != this.camera)` — an unchanged camera sends nothing.
        return;
    }
    // Paper `PlayerStartSpectatingEntityEvent` (`ServerPlayer`,
    // "Add PlayerStartSpectatingEntityEvent and PlayerStopSpectatingEntity"):
    // fired for the camera *becoming* another entity, and a cancel rolls the
    // camera back before any teleport or packet goes out (`if (!spectateEvent
    // .callEvent()) { this.camera = oldCamera; return; }`).
    if target != eid && server.listens(beichen_state::hooks::EventKind::SpectatorStart) {
        let mut g = server.take_game_slot();
        let allowed = g
            .as_mut()
            .map(|g| g.on_spectate_start(server.as_host_ops_mut(), eid, target))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allowed {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.camera = if old == eid { None } else { Some(old) };
            }
            return;
        }
    }
    // `if (this.camera.level() instanceof ServerLevel level)
    //     this.teleportTo(level, camera.getX(), …, this.getYRot(), this.getXRot(), false)`
    if let Some((level, pos)) = camera_transform(server, target) {
        let (y_rot, x_rot) = server
            .players().players
            .get(&eid)
            .map(|p| (p.y_rot, p.x_rot))
            .unwrap_or((0.0, 0.0));
        let feet = feet_pos(server, target).unwrap_or(pos);
        server.teleport_player(eid, level, feet, y_rot, x_rot);
    }
    // `this.level().getChunkSource().move(this)`.
    if let Some((level, _)) = camera_transform(server, target) {
        if server.players().players.get(&eid).map(|p| p.level) == Some(level) {
            server.check_chunk_crossing(eid);
        }
    }
    // `this.connection.send(new ClientboundSetCameraPacket(this.camera))`.
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send(
            wp::SetCamera::ID,
            &wp::SetCamera { camera_id: target },
        );
    }
    // `this.connection.resetPosition()` — already applied by
    // `teleport_player`'s `send_connection_teleport` above, so repeating it
    // would arm a second `PlayerPosition` confirmation for one move.
}

/// The camera's `(level, position)` — a player's own state or a store
/// entity's.
fn camera_transform(server: &ServerState, target: i32) -> Option<(beichen_state::level::LevelId, Vec3)> {
    if let Some(p) = server.players().players.get(&target) {
        return Some((p.level, p.pos));
    }
    server.entity_of(target).map(|e| (e.level, e.pos))
}

/// The camera's feet position — the NBT `Pos` convention the teleport uses.
fn feet_pos(server: &ServerState, target: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&target) {
        return Some(p.pos);
    }
    server.entity_of(target).map(|e| e.feet_pos())
}

/// `Entity.absSnapTo(x, y, z, yRot, xRot)` (`Entity`,
/// `absSnapTo(x, y, z)`, `absSnapRotationTo`): a
/// purely server-side authoritative placement — it sends the spectating client
/// nothing (that client is looking through the camera, not at its own body)
/// and it touches nothing but `xo`/`yo`/`zo`, `setPos` and the rotations, so
/// the tracker's delta codec and `teleport_delay` are left alone: the next
/// `sendChanges` sees the same move vanilla sees, encodes it or falls back to
/// an absolute `PositionSync` (`ServerEntity.createMovePacket`,
/// `ServerEntity`).
fn abs_snap(server: &mut ServerState, eid: i32, pos: Vec3, y_rot: f32, x_rot: f32) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    p.pos = Vec3::new(
        pos.x.clamp(-3.0e7, 3.0e7),
        pos.y,
        pos.z.clamp(-3.0e7, 3.0e7),
    );
    // `absSnapRotationTo`: `yRot % 360`, `clamp(xRot, ±90)`.
    p.y_rot = y_rot % 360.0;
    p.x_rot = x_rot.clamp(-90.0, 90.0) % 360.0;
    server.mob_ai_players_changed();
}

/// `ServerPlayer.tick`'s camera follow (`ServerPlayer`) for one
/// player: while the camera is another entity, snap to it; stop when the
/// camera dies, disappears, or the player sneaks.
pub fn tick_camera(server: &mut ServerState, eid: i32) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let Some(camera) = p.camera else { return };
    if camera == eid {
        server.players_mut().players.get_mut(&eid).unwrap().camera = None;
        return;
    }
    // A camera the viewer has since hidden (the target vanished while watched) is released, like a camera
    // that disappeared; the hide set is one hash lookup, and only players with a camera reach this.
    if p.hides_entity(camera) {
        set_camera(server, eid, None);
        return;
    }
    let Some((level, pos)) = camera_transform(server, camera) else {
        // `if (camera.isAlive()) … else setCamera(this)`.
        set_camera(server, eid, None);
        return;
    };
    let alive = if let Some(cp) = server.players().players.get(&camera) {
        cp.health > 0.0
    } else {
        server.entity_of(camera).is_some_and(|e| !e.removed)
    };
    if !alive {
        set_camera(server, eid, None);
        return;
    }
    let (x_rot, y_rot) = server
        .players().players
        .get(&camera)
        .map(|cp| (cp.x_rot, cp.y_rot))
        .or_else(|| server.entity_of(camera).map(|e| (e.x_rot, e.y_rot)))
        .unwrap_or((0.0, 0.0));
    let snap = feet_pos(server, camera).unwrap_or(pos);
    let moved = server.players().players.get(&eid).is_some_and(|p| {
        (p.pos.x - snap.x).abs() > 1.0e-4
            || (p.pos.y - snap.y).abs() > 1.0e-4
            || (p.pos.z - snap.z).abs() > 1.0e-4
            || (p.y_rot - y_rot).abs() > 1.0e-4
            || (p.x_rot - x_rot).abs() > 1.0e-4
            || p.level != level
    });
    if moved {
        if server.players().players.get(&eid).map(|p| p.level) != Some(level) {
            server.teleport_player(eid, level, snap, y_rot, x_rot);
        } else {
            abs_snap(server, eid, snap, y_rot, x_rot);
        }
        server.check_chunk_crossing(eid);
    }
    // `if (this.wantsToStopRiding()) this.setCamera(this);`.
    if server.players().players.get(&eid).is_some_and(|p| p.input_shift) {
        set_camera(server, eid, None);
    }
}

/// `ServerGamePacketListenerImpl.handleSpectatorAction`
/// (`ServerGamePacketListenerImpl`).
pub fn handle_spectator_action(server: &mut ServerState, eid: i32, spectate_entity_id: Option<i32>) {
    // `hasClientLoaded() && this.player.isSpectator()`: the client
    // must have finished loading before its spectator clicks count.
    let Some(p) = server.players().players.get(&eid) else { return };
    if !p.has_client_loaded() || p.gamemode != GAMEMODE_SPECTATOR {
        return;
    }
    let Some(target) = spectate_entity_id else { return };
    // `level.getEntityOrPart(id)` — the target must be in the player's level.
    let player_level = match server.players().players.get(&eid) {
        Some(p) => p.level,
        None => return,
    };
    let Some(target_level) = entity_level(server, target) else { return };
    if target_level != player_level {
        return;
    }
    // `level.getWorldBorder().isWithinBounds(target.blockPosition())`
    // (`WorldBorder` on the block position).
    let target_pos = server
        .entity_of(target)
        .map(|e| e.feet_pos())
        .or_else(|| server.players().players.get(&target).map(|p| p.pos))
        .unwrap_or(Vec3::ZERO);
    let bp = mc_data::math::BlockPos::new(
        target_pos.x.floor() as i32,
        target_pos.y.floor() as i32,
        target_pos.z.floor() as i32,
    );
    if !server.level(player_level).border.is_within(bp) {
        return;
    }
    // `if (this.player.isWithinEntityInteractionRange(target.getBoundingBox(), 3.0))`.
    if !within_interaction_range(server, eid, target) {
        return;
    }
    // `if (target.isPickable())`.
    if !is_pickable(server, target) {
        return;
    }
    // A target this spectator has hidden (a vanished player) cannot be camera-locked.
    if hidden_from(server, eid, target) {
        return;
    }
    set_camera(server, eid, Some(target));
}

/// `ServerGamePacketListenerImpl.handleTeleportToEntityPacket`
/// (`ServerGamePacketListenerImpl`): a spectator teleports to
/// the first level that resolves the id, adopting that entity's rotation.
pub fn handle_teleport_to_entity(server: &mut ServerState, eid: i32, uuid: u128) {
    if !is_spectator(server, eid) {
        return;
    }
    let Some((target, level, pos, y_rot, x_rot)) = find_entity_by_uuid(server, uuid) else {
        return;
    };
    if hidden_from(server, eid, target) {
        return;
    }
    // `this.player.teleportTo(level, x, y, z, Set.of(), yRot, xRot, true)` (`ServerGamePacketListenerImpl`):
    // the `resetCamera` flag makes `ServerPlayer.teleportTo` call `setCamera(this)` first
    // (`ServerPlayer`), so a spectator that was watching a mob watches itself.
    set_camera(server, eid, None);
    server.teleport_player(eid, level, pos, y_rot, x_rot);
}

fn is_spectator(server: &ServerState, eid: i32) -> bool {
    server
        .players().players
        .get(&eid)
        .is_some_and(|p| p.gamemode == GAMEMODE_SPECTATOR)
}

fn entity_level(server: &ServerState, eid: i32) -> Option<beichen_state::level::LevelId> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(p.level);
    }
    server.entity_of(eid).map(|e| e.level)
}

/// `Entity.isPickable()` (`Entity`) — `false` by default — and
/// the 26.3 overrides a spectate click can reach:
/// living entities `!isRemoved()` (`LivingEntity`), players
/// `!isSpectator() && super.isPickable()` (`Player`, so a dead
/// but un-removed player stays pickable), boats and minecarts `!isRemoved()`
/// (`AbstractBoat`, `AbstractMinecart`), primed TNT
/// and falling blocks `!isRemoved()` (`PrimedTnt`,
/// `FallingBlockEntity`), and the `true` overrides — `EndCrystal`
/// (`EndCrystal`), `Interaction` (`Interaction`),
/// `BlockAttachedEntity` (item frame, painting, leash knot;
/// `BlockAttachedEntity`) and `ShulkerBullet`
/// (`ShulkerBullet`). The `REDIRECTABLE_PROJECTILE` tag covers
/// `Projectile.isPickable` (`Projectile`,
/// `tags/entity_type/redirectable_projectile.json`): the ghast `LargeFireball`
/// (`"minecraft:fireball"`) and both wind charges. `ArmorStand` adds
/// `!isMarker()` (`ArmorStand`); the ender dragon itself is not
/// pickable (`EnderDragon`).
pub fn is_pickable(server: &ServerState, eid: i32) -> bool {
    if let Some(p) = server.players().players.get(&eid) {
        // `Player.isPickable` (`Player`): `!isSpectator &&
        // !isRemoved` — a disconnected player is gone from `players`, and a
        // dead player is not removed, so death alone does not forbid the
        // camera.
        return p.gamemode != GAMEMODE_SPECTATOR;
    }
    let Some(e) = server.entity_of(eid) else { return false };
    use beichen_player::entity::store::EntData;
    match &e.data {
        EntData::Mob(_) | EntData::Mannequin(_) | EntData::Boat(_) | EntData::Minecart(_) | EntData::MinecartTnt { .. } | EntData::Tnt { .. } | EntData::FallingBlock { .. } => !e.removed,
        EntData::ArmorStand { marker, .. } => !e.removed && !marker,
        EntData::Crystal(_)
        | EntData::Interaction { .. }
        | EntData::ItemFrame { .. }
        | EntData::Painting { .. }
        | EntData::LeashKnot { .. }
        | EntData::ShulkerBullet { .. }
        | EntData::LargeFireball { .. } => true,
        EntData::Throwable { kind, .. } => matches!(
            kind,
            beichen_player::entity::store::ThrowableKind::WindCharge | beichen_player::entity::store::ThrowableKind::BreezeWindCharge
        ),
        _ => false,
    }
}

/// `isWithinEntityInteractionRange(target.getBoundingBox(), 3.0)`
/// (`Player`, called from
/// `handleSpectatorAction` `ServerGamePacketListenerImpl`): the
/// `minecraft:entity_interaction_range` attribute (3.0, +2.0 in creative) plus
/// the 3.0 verification buffer, measured from the eye to the target's box.
fn within_interaction_range(server: &ServerState, eid: i32, target: i32) -> bool {
    let Some(reach) = crate::interaction_range::reach(server, eid) else { return false };
    let Some(target_box) = crate::interaction_range::entity_box(server, target) else { return false };
    reach.within_entity(
        target_box,
        crate::interaction_range::ENTITY_INTERACTION_DISTANCE_VERIFICATION_BUFFER,
    )
}

/// `ServerboundTeleportToEntityPacket.getEntity(level)` — the uuid resolves
/// against players and store entities, first level wins. The
/// entity id rides along so the caller can apply the viewer's hide set.
fn find_entity_by_uuid(
    server: &ServerState,
    uuid: u128,
) -> Option<(i32, beichen_state::level::LevelId, Vec3, f32, f32)> {
    for p in server.players().players.values() {
        if p.identity.uuid.as_u128() == uuid {
            return Some((p.eid, p.level, p.pos, p.y_rot, p.x_rot));
        }
    }
    // `for (ServerLevel level : this.server.getAllLevels())` — every level, in
    // server order; the store is per-level so each is scanned in turn.
    for lvl in &server.worlds().levels {
        for e in lvl.entities.iter() {
            if e.removed {
                continue;
            }
            if e.uuid.as_u128() == uuid {
                return Some((e.eid, e.level, e.feet_pos(), e.y_rot, e.x_rot));
            }
        }
    }
    None
}

/// Whether `viewer` has `target` hidden (`Player#hideEntity`, which the vanish plugin sets for every viewer
/// that cannot see a vanished player). A spectator packet names its target by id or UUID, which the client
/// never received for a hidden entity, so the server answers it exactly as for an entity that does not exist.
fn hidden_from(server: &ServerState, viewer: i32, target: i32) -> bool {
    server.players().players.get(&viewer).is_some_and(|p| p.hides_entity(target))
}

