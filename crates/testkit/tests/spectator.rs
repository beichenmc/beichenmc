//! Spectator camera — `ServerPlayer.camera` (`ServerPlayer`), the
//! `handleSpectatorAction` gate (`ServerGamePacketListenerImpl`)
//! and the per-tick follow (`ServerPlayer`).

use beichen_player::{GAMEMODE_CREATIVE, GAMEMODE_SPECTATOR};
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_serverbound as sb;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const SPECTATOR: &str = "Watcher";
const TARGET: &str = "Prey";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut watcher = FakeClient::connect(&mut srv, SPECTATOR);
    let mut prey = FakeClient::connect(&mut srv, TARGET);
    srv.tp(SPECTATOR, 0.5, 201.0, 0.5);
    srv.tp(TARGET, 3.5, 201.0, 0.5);
    watcher.sync(&mut srv, 2);
    prey.sync(&mut srv, 2);
    (srv, watcher, prey)
}

/// `handleSpectatorAction`: a non-spectator's packet does nothing —
/// the camera stays the player itself and no `SetCamera` is sent.
#[test]
fn a_non_spectator_cannot_set_a_camera() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_CREATIVE;
    let target = srv.eid(TARGET);
    watcher.clear_journal();
    watcher.send(
        sb::SpectatorAction::ID,
        &sb::SpectatorAction { spectate_entity_id: Some(target) },
    );
    watcher.sync_settled(&mut srv, 2);
    assert_eq!(srv.player(SPECTATOR).camera, None, "the camera is not set");
    assert!(!watcher.saw::<wp::SetCamera>(), "no camera packet");
}

/// A spectator next to a pickable target gets the camera, and the client sees
/// exactly one `SetCamera` naming that entity
/// (`ServerPlayer.setCamera`).
#[test]
fn a_spectator_spectating_a_nearby_mob_gets_the_camera() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    let target = near_mob(&mut srv);
    watcher.clear_journal();
    assert!(
        spectate_packet(&mut srv, &mut watcher, target),
        "the camera follows the target"
    );
    assert_eq!(srv.player(SPECTATOR).camera, Some(target));
    let pkt: wp::SetCamera = watcher.expect(&mut srv, 3);
    assert_eq!(pkt.camera_id, target, "SetCamera names the target");
    // `setCamera` teleports the spectator onto the camera entity
    // (`ServerPlayer`).
    let p = srv.player(SPECTATOR);
    assert!(
        (p.pos.x - 2.5).abs() < 1.0e-6 && (p.pos.z - 0.5).abs() < 1.0e-6,
        "the spectator moved onto the camera: {:?}",
        p.pos
    );
}

/// Send `ServerboundSpectatorActionPacket` and pump ticks until the camera
/// settles. The action is applied when the packet reaches the handler, which
/// lags the client's write by a few ticks under the test driver; a refusal
/// never sets the camera, so callers can assert `false`.
fn spectate_packet(srv: &mut TestServer, watcher: &mut FakeClient, target: i32) -> bool {
    watcher.send(
        sb::SpectatorAction::ID,
        &sb::SpectatorAction { spectate_entity_id: Some(target) },
    );
    let eid = srv.eid(SPECTATOR);
    for _ in 0..20 {
        watcher.sync(srv, 1);
        if srv.server.players.players.get(&eid).is_some_and(|p| p.camera == Some(target)) {
            return true;
        }
    }
    false
}

/// A summoned zombie two blocks from the spectator: a deterministic camera
/// target with no client of its own to interfere with the position sync.
fn near_mob(srv: &mut TestServer) -> i32 {
    let eid = srv.summon(
        "minecraft:zombie",
        2.5,
        201.0,
        0.5,
        // Invulnerable so neither daylight burning nor any other damage can
        // end the camera entity mid-test; `NoGravity` keeps it at its spot.
        "{NoAI:1b,Silent:1b,Invulnerable:1b,NoGravity:1b,PersistenceRequired:1b}",
    );
    // Let the summon settle a tick so the entity is fully in the store and the
    // level's tracking before a packet refers to it.
    srv.tick();
    eid
}

/// `isWithinEntityInteractionRange(box, 3.0)` (`Player`): a
/// target beyond `ENTITY_INTERACTION_RANGE (3.0) + 3.0` blocks from the eye is
/// refused, and the camera stays unset.
#[test]
fn a_target_out_of_interaction_range_is_refused() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    // Move the target well past the 6-block reach.
    let target = near_mob(&mut srv);
    // Out of reach: move the SPECTATOR 40 blocks away (the mob stays in its
    // loaded chunk, so only the distance differs).
    srv.tp(SPECTATOR, 40.5, 201.0, 0.5);
    watcher.sync(&mut srv, 3);
    watcher.clear_journal();
    assert!(
        !spectate_packet(&mut srv, &mut watcher, target),
        "out of range: refused"
    );
    assert_eq!(srv.player(SPECTATOR).camera, None);
    assert!(!watcher.saw::<wp::SetCamera>());
}

/// `ServerboundSpectatorActionPacket` with an empty optional is vanilla's
/// "stop spectating" (`ByteBufCodecs.OPTIONAL_VAR_INT` = 0); it is ignored by
/// `handleSpectatorAction` (which only acts when the id is present), so the
/// way back is `setCamera(this)` through sneaking.
#[test]
fn sneaking_releases_the_camera() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    let target = near_mob(&mut srv);
    assert!(spectate_packet(&mut srv, &mut watcher, target));
    assert_eq!(srv.player(SPECTATOR).camera, Some(target));

    // `wantsToStopRiding()` = `isShiftKeyDown()` (`Player`), i.e.
    // the sneak flag in `ServerboundPlayerInputPacket`.
    watcher.input_move(&mut srv, false, false, false, false, false, true, false);
    srv.tick_n(2);
    watcher.sync(&mut srv, 2);
    assert_eq!(
        srv.player(SPECTATOR).camera,
        None,
        "sneaking drops the camera back to the player"
    );
}

/// `ServerPlayer.tick`: while the camera is a moving entity the
/// spectator's stored position tracks it every tick.
#[test]
fn the_camera_follows_a_moving_target() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    let target = near_mob(&mut srv);
    assert!(spectate_packet(&mut srv, &mut watcher, target));
    assert_eq!(srv.player(SPECTATOR).camera, Some(target));

    // The camera entity moves away; the camera must drag the spectator with it.
    {
        let e = srv.server.entity_of_mut(target).expect("zombie");
        e.pos = Vec3::new(9.5, 201.0 + 0.95, 0.5);
    }
    srv.tick_n(2);
    let p = srv.player(SPECTATOR);
    assert!(
        (p.pos.x - 9.5).abs() < 1.0e-6,
        "the spectator snapped to the camera x ({})",
        p.pos.x
    );
}

/// `handleTeleportToEntityPacket`: a spectator teleports onto
/// the entity the uuid resolves to, adopting its rotation. A non-spectator's
/// request is ignored.
#[test]
fn teleport_to_entity_moves_a_spectator_only() {
    let (mut srv, mut watcher, _prey) = boot();
    let target = srv.eid(TARGET);
    let uuid = srv.server.players.players.get(&target).unwrap().identity.uuid;
    // Non-spectator: ignored.
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_CREATIVE;
    watcher.send(
        sb::TeleportToEntity::ID,
        &sb::TeleportToEntity { uuid },
    );
    watcher.sync_settled(&mut srv, 2);
    assert!((srv.player(SPECTATOR).pos.x - 0.5).abs() < 1.0e-6, "no move");

    // Spectator: teleports onto the target.
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    watcher.send(
        sb::TeleportToEntity::ID,
        &sb::TeleportToEntity { uuid },
    );
    watcher.sync_settled(&mut srv, 3);
    let p = srv.player(SPECTATOR);
    assert!(
        (p.pos.x - 3.5).abs() < 1.0e-6 && (p.pos.z - 0.5).abs() < 1.0e-6,
        "the spectator teleported onto the entity: {:?}",
        p.pos
    );
}

/// `/spectate <target>` sets the camera state, not just the packet; the
/// spectator can then sneak to release it.
#[test]
fn the_spectate_command_sets_the_camera_state() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    watcher.sync(&mut srv, 2);
    let out = srv.cmd("spectate Prey Watcher");
    assert!(!out.contains("rror"), "spectate failed: {out}");
    let target = srv.eid(TARGET);
    assert_eq!(srv.player(SPECTATOR).camera, Some(target));
    // The stop form is the bare `/spectate` as the spectator
    // (`SpectateCommand`), which needs a player source.
    let watcher_eid = srv.eid(SPECTATOR);
    let out = srv
        .server
        .run_command(Some(watcher_eid), SPECTATOR, "spectate", 4);
    assert!(!out.contains("rror"), "spectate stop failed: {out}");
    assert_eq!(srv.player(SPECTATOR).camera, None);
}

/// `ServerPlayerGameMode.useItemOn` (`ServerPlayerGameMode`) opens a spectator's
/// chest menu alone: `ChestBlockEntity.startOpen` (`ChestBlockEntity`) counts only
/// non-spectators, so the lid stays shut for everyone and no block event goes out.
#[test]
fn a_spectator_opening_a_chest_sends_no_lid_event() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    srv.cmd("setblock 0 201 2 minecraft:chest");
    watcher.sync(&mut srv, 2);
    watcher.clear_journal();
    watcher.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.saw::<wp::OpenScreen>(), "the chest menu opens for a spectator");
    assert!(watcher.all::<wp::BlockEvent>().is_empty(), "a spectator's open raises no lid event");
}

/// The close is symmetric: `ChestBlockEntity.stopOpen` does not decrement for a
/// spectator, so closing the menu sends no lid event either.
#[test]
fn a_spectator_closing_a_chest_sends_no_lid_event() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    srv.cmd("setblock 0 201 2 minecraft:chest");
    watcher.sync(&mut srv, 2);
    watcher.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    watcher.sync_settled(&mut srv, 4);
    watcher.clear_journal();
    watcher.send(sb::ContainerClose::ID, &sb::ContainerClose { container_id: 1 });
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.all::<wp::BlockEvent>().is_empty(), "a spectator's close raises no lid event");
}

/// `BarrelBlockEntity.startOpen` (`BarrelBlockEntity`) counts nobody who is a
/// spectator, so `incrementOpeners` never runs: the `open` block state stays `false`, no
/// `block.barrel.open` sound and no `CONTAINER_OPEN` — while the menu itself opens
/// (`ServerPlayerGameMode.useItemOn`, `ServerPlayerGameMode`).
#[test]
fn a_spectator_opening_a_barrel_raises_no_lid_sound_or_event() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    srv.cmd("setblock 0 201 2 minecraft:barrel");
    watcher.sync(&mut srv, 2);
    watcher.clear_journal();
    watcher.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.saw::<wp::OpenScreen>(), "the barrel menu opens for a spectator");
    let level = srv.server.player_level(srv.eid(SPECTATOR));
    let open = srv.server.level(level).world.block_state(BlockPos::new(0, 201, 2)).property("open");
    assert_eq!(open, Some("false"), "a spectator's open leaves the lid shut");
    assert!(
        watcher.all::<wp::Sound>().iter().all(|s| s.sound != SoundEvent::named("minecraft:block.barrel.open")),
        "a spectator's open plays no barrel sound"
    );
}

/// `BarrelBlockEntity.stopOpen` (`BarrelBlockEntity`) counts nobody who is a
/// spectator: a spectator closing its menu must not close the lid a real opener holds
/// (`ContainerOpenersCounter.decrementOpeners`, `ContainerOpenersCounter`).
#[test]
fn a_spectator_closing_a_barrel_keeps_the_real_opener_lid() {
    let (mut srv, mut watcher, mut prey) = boot();
    srv.cmd("setblock 0 201 2 minecraft:barrel");
    // The non-spectator opens it for real: lid up.
    prey.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    prey.sync_settled(&mut srv, 4);
    let level = srv.server.player_level(srv.eid(TARGET));
    let open = srv.server.level(level).world.block_state(BlockPos::new(0, 201, 2)).property("open");
    assert_eq!(open, Some("true"), "a real opener lifts the lid");
    // The spectator opens its own menu (no count) and closes it.
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    watcher.sync(&mut srv, 2);
    watcher.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.saw::<wp::OpenScreen>(), "the barrel menu opens for a spectator");
    watcher.clear_journal();
    watcher.send(sb::ContainerClose::ID, &sb::ContainerClose { container_id: 2 });
    watcher.sync_settled(&mut srv, 4);
    let open = srv.server.level(level).world.block_state(BlockPos::new(0, 201, 2)).property("open");
    assert_eq!(open, Some("true"), "a spectator's close leaves the real opener's lid up");
    assert!(
        watcher.all::<wp::Sound>().iter().all(|s| s.sound != SoundEvent::named("minecraft:block.barrel.close")),
        "a spectator's close plays no barrel sound"
    );
}

/// `ShulkerBoxBlockEntity.startOpen` (`ShulkerBoxBlockEntity`): the whole body is
/// under `!isSpectator()`, so a spectator's open raises no `openCount`, no animation block
/// event and no peek sound — while the menu still opens.
#[test]
fn a_spectator_opening_a_shulker_changes_no_open_count() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    srv.cmd("setblock 0 201 2 minecraft:shulker_box");
    watcher.sync(&mut srv, 2);
    watcher.clear_journal();
    watcher.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.saw::<wp::OpenScreen>(), "the shulker menu opens for a spectator");
    let level = srv.server.player_level(srv.eid(SPECTATOR));
    let world = &srv.server.level(level).world;
    let count = world.shulker_box(BlockPos::new(0, 201, 2)).map(|sb| sb.open_count);
    assert_eq!(count, Some(0).or(None), "a spectator's open leaves openCount at 0");
    assert!(watcher.all::<wp::BlockEvent>().is_empty(), "a spectator's open sends no peek block event");
    assert!(
        watcher.all::<wp::Sound>().iter().all(|s| s.sound != SoundEvent::named("minecraft:block.shulker_box.open")),
        "a spectator's open plays no peek sound"
    );
}

/// `ShulkerBoxBlockEntity.stopOpen` (`ShulkerBoxBlockEntity`): a spectator's close
/// decrements nothing, so the count a real opener raised stays and no block event or close
/// sound goes out.
#[test]
fn a_spectator_closing_a_shulker_keeps_the_open_count() {
    let (mut srv, mut watcher, mut prey) = boot();
    srv.cmd("setblock 0 201 2 minecraft:shulker_box");
    prey.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    prey.sync_settled(&mut srv, 4);
    let level = srv.server.player_level(srv.eid(TARGET));
    let count = srv.server.level(level).world.shulker_box(BlockPos::new(0, 201, 2)).map(|sb| sb.open_count);
    assert_eq!(count, Some(1), "a real opener raises openCount");
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    watcher.sync(&mut srv, 2);
    watcher.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.saw::<wp::OpenScreen>(), "the shulker menu opens for a spectator");
    watcher.clear_journal();
    watcher.send(sb::ContainerClose::ID, &sb::ContainerClose { container_id: 2 });
    watcher.sync_settled(&mut srv, 4);
    let count = srv.server.level(level).world.shulker_box(BlockPos::new(0, 201, 2)).map(|sb| sb.open_count);
    assert_eq!(count, Some(1), "a spectator's close leaves openCount at 1");
    assert!(watcher.all::<wp::BlockEvent>().is_empty(), "a spectator's close sends no peek block event");
    assert!(
        watcher.all::<wp::Sound>().iter().all(|s| s.sound != SoundEvent::named("minecraft:block.shulker_box.close")),
        "a spectator's close plays no peek sound"
    );
}

/// `EnderChestBlockEntity.startOpen`/`stopOpen` (`EnderChestBlockEntity`) count
/// nobody who is a spectator: no lid block event and no sound on either edge, while the menu
/// itself opens (`EnderChestBlock.useWithoutItem`, `EnderChestBlock`).
#[test]
fn a_spectator_ender_chest_raises_no_lid_or_sound() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    srv.cmd("setblock 0 201 2 minecraft:ender_chest");
    watcher.sync(&mut srv, 2);
    watcher.clear_journal();
    watcher.place(&mut srv, BlockPos::new(0, 201, 2), 1);
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.saw::<wp::OpenScreen>(), "the ender chest menu opens for a spectator");
    assert!(watcher.all::<wp::BlockEvent>().is_empty(), "a spectator's open sends no lid block event");
    assert!(
        watcher.all::<wp::Sound>().iter().all(|s| s.sound != SoundEvent::named("minecraft:block.ender_chest.open")),
        "a spectator's open plays no ender chest sound"
    );
    watcher.send(sb::ContainerClose::ID, &sb::ContainerClose { container_id: 1 });
    watcher.sync_settled(&mut srv, 4);
    assert!(watcher.all::<wp::BlockEvent>().is_empty(), "a spectator's close sends no lid block event");
    assert!(
        watcher.all::<wp::Sound>().iter().all(|s| s.sound != SoundEvent::named("minecraft:block.ender_chest.close")),
        "a spectator's close plays no ender chest sound"
    );
}

/// `handleSpectatorAction` (`ServerGamePacketListenerImpl`): the packet is gated on
/// `hasClientLoaded()`, so a spectator click that lands while `waitingForRespawn` (or the load
/// timeout) holds the gate closed does nothing.
#[test]
fn a_spectator_action_before_client_load_is_refused() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    srv.player_mut(SPECTATOR).waiting_for_respawn = true;
    let target = near_mob(&mut srv);
    watcher.clear_journal();
    assert!(!spectate_packet(&mut srv, &mut watcher, target), "unloaded client: refused");
    assert_eq!(srv.player(SPECTATOR).camera, None);
    assert!(!watcher.saw::<wp::SetCamera>());
}

/// `AbstractBoat.isPickable` (`AbstractBoat`) is `!isRemoved()`: a boat is a
/// pickable camera target, not a mob-only rule.
#[test]
fn a_boat_is_a_pickable_camera_target() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    let boat = srv.summon("minecraft:oak_boat", 2.5, 201.0, 0.5, "{}");
    srv.tick();
    watcher.clear_journal();
    assert!(spectate_packet(&mut srv, &mut watcher, boat), "a boat is spectatable");
    assert_eq!(srv.player(SPECTATOR).camera, Some(boat));
}

/// `AbstractMinecart.isPickable` (`AbstractMinecart`) is `!isRemoved()` too.
#[test]
fn a_minecart_is_a_pickable_camera_target() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    let cart = srv.summon("minecraft:minecart", 2.5, 201.0, 0.5, "{}");
    srv.tick();
    watcher.clear_journal();
    assert!(spectate_packet(&mut srv, &mut watcher, cart), "a minecart is spectatable");
    assert_eq!(srv.player(SPECTATOR).camera, Some(cart));
}

/// `Player.isPickable` (`Player`) is `!isSpectator && !isRemoved` — a dead
/// player is not removed, so its body is a legal `handleSpectatorAction` target and the
/// `SetCamera` packet goes out (`ServerPlayer.setCamera`, `ServerPlayer`). The
/// camera then drops on the very next `tick` anyway (`LivingEntity.isAlive`,
/// `LivingEntity`, fails for a dead player).
#[test]
fn a_dead_player_takes_the_camera_for_one_tick() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    srv.cmd("kill Prey");
    srv.tick_n(2);
    assert!(srv.player(TARGET).dead, "the kill landed");
    let target = srv.eid(TARGET);
    watcher.clear_journal();
    watcher.send(
        sb::SpectatorAction::ID,
        &sb::SpectatorAction { spectate_entity_id: Some(target) },
    );
    watcher.sync(&mut srv, 2);
    let pkt: wp::SetCamera = watcher.expect(&mut srv, 5);
    assert_eq!(pkt.camera_id, target, "the dead player is picked");
    // `camera.isAlive()` is false, so the follow pass drops it (`ServerPlayer`).
    srv.tick_n(3);
    assert_eq!(srv.player(SPECTATOR).camera, None, "the dead camera is released");
}

/// `Entity.absSnapTo` (`Entity`) touches only the entity's stored transform —
/// never the tracker's delta codec or `teleportDelay` — so `tick_camera`'s snap leaves the
/// `sendChanges` delta machinery seeing the move it is meant to encode or reject
/// (`ServerEntity.createMovePacket`, `ServerEntity`). Packets cannot prove it
/// here: a spectator that is spectating broadcasts to nobody
/// (`ServerPlayer.broadcastToPlayer`, `ServerPlayer`), so the tracker's fields
/// are the evidence.
#[test]
fn a_camera_snap_leaves_the_tracker_alone() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    let target = near_mob(&mut srv);
    assert!(spectate_packet(&mut srv, &mut watcher, target));
    let watcher_eid = srv.eid(SPECTATOR);
    let (delay_before, base_delta_before) = {
        let tr = srv.server.players.tracker.tracked.get(&watcher_eid).expect("tracked spectator");
        (tr.teleport_delay, tr.codec.delta_len_sqr(srv.server.players.players.get(&watcher_eid).unwrap().pos))
    };
    // The camera moves one block; `tick_camera` snaps the spectator after it — a real move
    // that `sendChanges` has not encoded yet.
    {
        let e = srv.server.entity_of_mut(target).expect("zombie");
        e.pos = Vec3::new(3.5, 201.0 + 0.95, 0.5);
    }
    beichen_server::gameplay::spectator::tick_camera(&mut srv.server, watcher_eid);
    let new_pos = srv.player(SPECTATOR).pos;
    assert!((new_pos.x - 3.5).abs() < 1.0e-6, "the snap moved the spectator: {:?}", new_pos);
    let tr = srv.server.players.tracker.tracked.get(&watcher_eid).expect("tracked spectator");
    assert_eq!(tr.teleport_delay, delay_before, "abs_snap must not force the teleport path");
    assert!(
        tr.codec.delta_len_sqr(new_pos) != base_delta_before || tr.codec.delta_len_sqr(new_pos) > 1.0e-9,
        "abs_snap must not re-anchor the delta codec onto the new position"
    );
    assert!(
        tr.codec.delta_len_sqr(new_pos) > 1.0e-9,
        "the snap stays a visible delta for sendChanges"
    );
}

/// A spectator cannot teleport to, or camera-lock, a player hidden from it (`hidden_entities`, the vanish plugin's
/// pairing): the packets carry a UUID or entity id the client never received for it, so they are forged or stale.
/// A vanish toggled while the spectator already rides that camera releases it.
#[test]
fn a_spectator_cannot_reach_a_player_hidden_from_it() {
    let (mut srv, mut watcher, _prey) = boot();
    srv.player_mut(SPECTATOR).gamemode = GAMEMODE_SPECTATOR;
    let target = srv.eid(TARGET);
    let uuid = srv.server.players.players.get(&target).unwrap().identity.uuid;
    srv.player_mut(SPECTATOR).hidden_entities.insert(target);

    watcher.send(sb::TeleportToEntity::ID, &sb::TeleportToEntity { uuid });
    watcher.sync_settled(&mut srv, 3);
    assert!((srv.player(SPECTATOR).pos.x - 0.5).abs() < 1.0e-6, "no teleport onto a hidden player");

    assert!(!spectate_packet(&mut srv, &mut watcher, target), "no camera on a hidden player");
    assert_eq!(srv.player(SPECTATOR).camera, None);

    // Visible again: the same packets work, then hiding mid-camera drops it.
    srv.player_mut(SPECTATOR).hidden_entities.remove(&target);
    assert!(spectate_packet(&mut srv, &mut watcher, target), "camera on a visible player");
    srv.player_mut(SPECTATOR).hidden_entities.insert(target);
    watcher.sync(&mut srv, 3);
    assert_eq!(srv.player(SPECTATOR).camera, None, "the camera is released when its target vanishes");
}

/// R1 regression: disconnecting and reconnecting while in Spectator mode must
/// send `Login(game_type=Spectator)`, `PlayerAbilities(flying=true, can_fly=true,
/// invulnerable=true, instabuild=false)`, `PlayerInfoUpdate` WITH `UpdateGameMode`
/// = `Spectator` to BOTH the reconnecting player AND existing observers, and keep
/// spectator noclip/teleport intact (even when a `GameMode::on_join` hook also
/// calls `set_gamemode(Spectator)`).
#[test]
fn reconnecting_spectator_receives_full_spectator_login_abilities_and_player_info_gamemode() {
    use beichen_server::gameplay::{EventKind, EventMask, GameMode};
    use beichen_server::server::Server;

    struct ReapplySpectatorOnJoin;
    impl GameMode for ReapplySpectatorOnJoin {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY.with(EventKind::Join)
        }
        fn on_join(&mut self, server: &mut Server, player: i32) {
            if server
                .players
                .players
                .get(&player)
                .is_some_and(|p| p.identity.name == SPECTATOR)
            {
                server.set_gamemode(player, GAMEMODE_SPECTATOR);
            }
        }
    }

    let (mut srv, mut watcher, mut prey) = boot();
    srv.server.set_game(Box::new(ReapplySpectatorOnJoin));
    srv.cmd(&format!("gamemode spectator {SPECTATOR}"));
    watcher.sync(&mut srv, 4);
    prey.sync(&mut srv, 4);
    let spec_uuid = srv.player(SPECTATOR).identity.uuid;
    let target_uuid = srv.player(TARGET).identity.uuid;

    // Disconnect and reconnect while saved as Spectator.
    watcher.quit(&mut srv);
    srv.tick_n(2);
    prey.clear_journal();

    let mut rejoined = FakeClient::connect(&mut srv, SPECTATOR);
    rejoined.sync(&mut srv, 4);
    prey.sync(&mut srv, 4);

    // 1. Server restored Spectator gamemode from playerdata before sending Login.
    assert_eq!(
        srv.player(SPECTATOR).gamemode,
        GAMEMODE_SPECTATOR,
        "reconnecting spectator must restore Spectator gamemode"
    );

    // 2. PlayerAbilities enforces invulnerable + flying + can_fly + !instabuild
    //    (wire byte 0: bit 0 invulnerable, bit 1 flying, bit 2 can_fly, bit 3 instabuild).
    let abilities_flags = rejoined
        .packets()
        .iter()
        .rev()
        .find(|(id, body)| *id == wp::PlayerAbilities::ID && !body.is_empty())
        .map(|(_, body)| body[0])
        .expect("PlayerAbilities packet on reconnect");
    assert_ne!(abilities_flags & 1, 0, "spectator must be invulnerable (flags={abilities_flags:#x})");
    assert_ne!(abilities_flags & 2, 0, "spectator must be flying on reconnect (flags={abilities_flags:#x})");
    assert_ne!(abilities_flags & 4, 0, "spectator must have can_fly on reconnect (flags={abilities_flags:#x})");
    assert_eq!(abilities_flags & 8, 0, "spectator must not have Creative instabuild (flags={abilities_flags:#x})");

    // 3. PlayerInfoUpdate to SELF and to OBSERVER must include UpdateGameMode = Spectator
    //    so client `AbstractClientPlayer.isSpectator()` (which drives noclip & tablist) is true.
    let latest_tab_mode = |c: &FakeClient| -> Option<i32> {
        c.all::<wp::PlayerInfoUpdate>()
            .into_iter()
            .filter(|pkt| pkt.actions.contains(&wp::PlayerInfoAction::UpdateGameMode))
            .flat_map(|pkt| pkt.entries)
            .filter(|e| e.profile_id == spec_uuid)
            .filter_map(|e| e.game_mode)
            .map(|g| g.0)
            .next_back()
    };
    assert_eq!(
        latest_tab_mode(&rejoined),
        Some(GAMEMODE_SPECTATOR),
        "reconnecting spectator's own PlayerInfoUpdate must carry UpdateGameMode=Spectator"
    );
    assert_eq!(
        latest_tab_mode(&prey),
        Some(GAMEMODE_SPECTATOR),
        "existing observer's PlayerInfoUpdate for reconnecting spectator must carry UpdateGameMode=Spectator"
    );

    // 4. Self metadata carries the INVISIBLE shared flag (bit 5).
    let self_eid = rejoined.eid;
    let saw_self_invisible = rejoined
        .all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == self_eid)
        .flat_map(|m| m.items)
        .any(|it| {
            it.index == 0
                && matches!(
                    it.value,
                    mc_protocol::metadata::EntityDataValue::Byte(b)
                        if (b as u8 & beichen_player::shared_flags::INVISIBLE) != 0
                )
        });
    assert!(
        saw_self_invisible,
        "reconnecting spectator must receive its own INVISIBLE shared flag"
    );

    // 5. Spectator teleport still works immediately after reconnect.
    rejoined.send(sb::TeleportToEntity::ID, &sb::TeleportToEntity { uuid: target_uuid });
    rejoined.sync_settled(&mut srv, 4);
    let p = srv.player(SPECTATOR);
    assert!(
        (p.pos.x - 3.5).abs() < 1.0e-6 && (p.pos.z - 0.5).abs() < 1.0e-6,
        "reconnected spectator must be able to teleport to target: {:?}",
        p.pos
    );

    // 6. Plugin hook converting a Survival-persisted player to Spectator during on_join
    //    also leaves clean Spectator PlayerAbilities + UpdateGameMode=Spectator.
    srv.cmd(&format!("gamemode survival {SPECTATOR}"));
    rejoined.sync(&mut srv, 3);
    rejoined.quit(&mut srv);
    srv.tick_n(2);
    prey.clear_journal();
    let mut hooked = FakeClient::connect(&mut srv, SPECTATOR);
    hooked.sync(&mut srv, 4);
    prey.sync(&mut srv, 4);
    assert_eq!(srv.player(SPECTATOR).gamemode, GAMEMODE_SPECTATOR);
    assert_eq!(latest_tab_mode(&hooked), Some(GAMEMODE_SPECTATOR));
    assert_eq!(latest_tab_mode(&prey), Some(GAMEMODE_SPECTATOR));
    let hooked_flags = hooked
        .packets()
        .iter()
        .rev()
        .find(|(id, body)| *id == wp::PlayerAbilities::ID && !body.is_empty())
        .map(|(_, body)| body[0])
        .expect("PlayerAbilities packet after plugin hook");
    assert_eq!(hooked_flags & 0b1111, 0b0111, "plugin-hook spectator abilities must be invuln+fly+can_fly+!instabuild");
}
