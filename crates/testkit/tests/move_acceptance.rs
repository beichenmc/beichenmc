//! Move acceptance on the connection: a rejected claim is a connection teleport (`ServerGamePacketListenerImpl.teleport`,
//! `ServerGamePacketListenerImpl`), and a second position packet in one client tick disconnects
//! (`handleMovePlayer`, `ServerGamePacketListenerImpl`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "MoveAcc";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// A two-block wall at x = 2, the claim's target is past it.
fn wall(srv: &mut TestServer, c: &mut FakeClient) {
    for y in 201..=202 {
        for z in -2..=2 {
            srv.cmd(&format!("setblock 2 {y} {z} minecraft:stone"));
        }
    }
    c.sync(srv, 4);
}

/// `this.teleport(startX, …)` (`ServerGamePacketListenerImpl`) is `Entity.teleportSetPosition`, which leaves
/// the fall distance alone (`Entity`). The teleport used to be `teleport_player`, which reset it.
#[test]
fn a_rejected_move_keeps_the_fall_distance() {
    let (mut srv, mut c) = boot();
    wall(&mut srv, &mut c);
    srv.player_mut(N).fall_distance = 3.0;
    let before = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: 2.5, y: before.y, z: before.z, on_ground: false, horizontal_collision: false },
    );
    srv.tick();
    c.pump(&mut srv);
    let p = srv.player(N);
    assert!(p.pos.x < 1.8, "the wall must refuse the claim, x {}", p.pos.x);
    assert_eq!(p.fall_distance, 3.0, "a connection teleport must not reset the fall distance");
}

/// The rejected claim's rotation is the one the teleport carries (`this.teleport(…, targetYRot, targetXRot)`,
/// `ServerGamePacketListenerImpl`; `Entity.teleportSetPosition` sets `yRot`/`xRot`, `Entity`).
#[test]
fn a_rejected_move_teleports_back_with_the_claimed_rotation() {
    let (mut srv, mut c) = boot();
    wall(&mut srv, &mut c);
    let before = srv.player(N).pos;
    c.send(
        sb::MovePlayerPosRot::ID,
        &sb::MovePlayerPosRot {
            x: 2.5,
            y: before.y,
            z: before.z,
            y_rot: 90.0,
            x_rot: 10.0,
            on_ground: false,
            horizontal_collision: false,
        },
    );
    srv.tick();
    c.pump(&mut srv);
    let p = srv.player(N);
    assert!(p.pos.x < 1.8, "the wall must refuse the claim, x {}", p.pos.x);
    assert!(
        (p.y_rot - 90.0).abs() < 1e-3 && (p.x_rot - 10.0).abs() < 1e-3,
        "the teleport carries the claimed rotation, got yaw {} pitch {}",
        p.y_rot,
        p.x_rot
    );
}

/// `receivedPositionThisTick` (`ServerGamePacketListenerImpl`): a second position packet before the
/// client's tick end disconnects with `multiplayer.disconnect.invalid_player_movement`.
#[test]
fn a_second_position_packet_in_one_tick_disconnects() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let at = srv.player(N).pos;
    for _ in 0..2 {
        c.send(
            sb::MovePlayerPos::ID,
            &sb::MovePlayerPos { x: at.x, y: at.y, z: at.z, on_ground: true, horizontal_collision: false },
        );
    }
    // The writer task ferries the packets on another thread, so under load they can miss a single server tick: the
    // barrier's pings queue behind both moves (and its ClientTickEnds after them), so the server has dispatched the
    // pair by the time it returns, or the kick ended the wait.
    c.barrier(&mut srv);
    assert!(
        c.kicked.is_some(),
        "a second position packet in one client tick must disconnect the player"
    );
}

/// `drop_second_position_packet` (opt-in): the second position packet of one client tick is dropped, the player
/// stays connected and keeps the position of the first packet. The default, above, still disconnects.
#[test]
fn a_second_position_packet_is_dropped_when_the_knob_is_on() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.server.core.config.drop_second_position_packet = true;
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let at = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: at.x + 0.2, y: at.y, z: at.z, on_ground: true, horizontal_collision: false },
    );
    // The second packet is a pos+rot packet with a fresh yaw/pitch: the drop keeps the first packet's position, but the
    // rotation still applies (`ServerGamePacketListenerImpl`, `absSnapRotationTo`), since the server owns
    // yaw for thrown items and head yaw.
    c.send(
        sb::MovePlayerPosRot::ID,
        &sb::MovePlayerPosRot {
            x: at.x + 0.9,
            y: at.y,
            z: at.z,
            y_rot: 90.0,
            x_rot: 10.0,
            on_ground: true,
            horizontal_collision: false,
        },
    );
    c.barrier(&mut srv);
    assert!(c.kicked.is_none(), "with the knob on the second position packet is dropped, not kicked");
    let p = srv.player(N);
    assert!(
        (p.pos.x - (at.x + 0.2)).abs() < 1e-6,
        "the dropped packet must not move the player: x {} expected {}",
        p.pos.x,
        at.x + 0.2
    );
    assert!(
        (p.y_rot - 90.0).abs() < 1e-3 && (p.x_rot - 10.0).abs() < 1e-3,
        "the dropped packet's rotation still applies, got yaw {} pitch {}",
        p.y_rot,
        p.x_rot
    );
}

/// Two-block-tall wall at x = 2 over `y0..=y1`, `z` in -2..=2.
fn wall_at(srv: &mut TestServer, c: &mut FakeClient, y0: i32, y1: i32) {
    for y in y0..=y1 {
        for z in -2..=2 {
            srv.cmd(&format!("setblock 2 {y} {z} minecraft:stone"));
        }
    }
    c.sync(srv, 4);
}

/// `Entity.doCheckFallDamage` runs after the restoring teleport on a zero delta (`ServerGamePacketListenerImpl`),
/// so a drop whose target box is inside the stone floor banks no fall distance: the rejected delta is not re-added.
#[test]
fn a_rejected_fall_banks_no_fall_distance() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).fall_distance = 1.0;
    let before = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: before.x, y: before.y - 0.5, z: before.z, on_ground: false, horizontal_collision: false },
    );
    srv.tick();
    c.pump(&mut srv);
    let p = srv.player(N);
    assert!((p.pos.y - before.y).abs() < 1e-6, "the floor refuses the drop, y {}", p.pos.y);
    assert_eq!(p.fall_distance, 1.0, "a rejected drop must not bank fall distance");
}

/// `if (movedUpwards) this.player.resetFallDistance();` (`ServerGamePacketListenerImpl`): an accepted claim
/// that rises above the last good position clears the fall distance, as a landing does.
#[test]
fn an_accepted_upward_move_resets_the_fall_distance() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).fall_distance = 1.0;
    let before = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: before.x, y: before.y + 0.1, z: before.z, on_ground: false, horizontal_collision: false },
    );
    srv.tick();
    c.pump(&mut srv);
    let p = srv.player(N);
    assert!(p.pos.y > before.y + 0.05, "the rise must be accepted, y {}", p.pos.y);
    assert_eq!(p.fall_distance, 0.0, "an upward accepted move resets the fall distance");
}

/// A rejected claim that lands (`onGround` in the packet) still runs `doCheckFallDamage` on the zero delta after the
/// restoring teleport (`ServerGamePacketListenerImpl`): the fall distance resets, nothing is banked.
#[test]
fn a_rejected_claimed_landing_resets_the_fall_distance() {
    let (mut srv, mut c) = boot();
    wall(&mut srv, &mut c);
    srv.player_mut(N).fall_distance = 3.0;
    let before = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: 2.5, y: before.y, z: before.z, on_ground: true, horizontal_collision: false },
    );
    srv.tick();
    c.pump(&mut srv);
    let p = srv.player(N);
    assert!(p.pos.x < 1.8, "the wall must refuse the claim, x {}", p.pos.x);
    assert_eq!(p.fall_distance, 0.0, "a rejected claim with onGround resets the fall distance");
}

/// Gliding gets no exemption from `moved wrongly` (`ServerGamePacketListenerImpl`: only creative, spectator,
/// sleeping, a dimension change and post-impulse grace skip it). The 3-block east claim is stopped by a 1-block wall at
/// x = 1.7 in the simulation, and its target lies past the wall, so `(!fail || !noCollision(old)) && !isEntityCollidingWithAnythingNew`
/// is false and the claim is refused. An exempt glider would be accepted through the wall.
#[test]
fn a_glider_is_not_exempt_from_the_moved_wrongly_check() {
    let (mut srv, mut c) = boot();
    srv.give(N, "elytra", 1);
    let flat = srv.find_slot(N, "elytra").expect("elytra in the inventory");
    let eid = srv.eid(N);
    {
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let stack = p.inventory.slots[flat].0.take().expect("elytra stack");
        p.inventory.slots[6].0 = Some(stack);
        p.inventory.dirty.insert(6);
        p.equipment_dirty = true;
    }
    c.sync(&mut srv, 2);
    c.move_to(&mut srv, 0.5, 203.0, 0.5, false);
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).vehicle = None;
    c.player_command(&mut srv, 6, 0);
    assert!(
        srv.server.players.players.get(&eid).is_some_and(|p| p.shared_flag_bits & beichen_player::shared_flags::FALL_FLYING != 0),
        "fixture: the elytra starts the glide"
    );
    wall_at(&mut srv, &mut c, 202, 204);
    let before = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: before.x + 3.0, y: before.y, z: before.z, on_ground: false, horizontal_collision: false },
    );
    srv.tick();
    c.pump(&mut srv);
    let p = srv.player(N);
    assert!(p.pos.x < 1.8, "the wall refuses the glider's claim through it, x {}", p.pos.x);
}

/// `containsInvalidValues` (`ServerGamePacketListenerImpl`): only a NaN coordinate disconnects. An infinite
/// coordinate is clamped by `clampHorizontal` and the move is refused as too fast, not kicked.
#[test]
fn an_infinite_coordinate_is_refused_not_kicked() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let at = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: f64::INFINITY, y: at.y, z: at.z, on_ground: false, horizontal_collision: false },
    );
    c.barrier(&mut srv);
    assert!(c.kicked.is_none(), "an infinite coordinate is not a kick in vanilla, got {:?}", c.kicked);
    let p = srv.player(N);
    assert!(
        (p.pos.x - at.x).abs() < 1e-6 && (p.pos.z - at.z).abs() < 1e-6,
        "the refused claim leaves the player where it was: {:?} expected {:?}",
        p.pos,
        at
    );
}

/// `multiplayer.disconnect.invalid_player_movement` (`ServerGamePacketListenerImpl`): a NaN move disconnects with
/// the translatable key, which is what the release watch list greps for.
#[test]
fn a_nan_move_kicks_with_the_translatable_key() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let at = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: f64::NAN, y: at.y, z: at.z, on_ground: false, horizontal_collision: false },
    );
    c.barrier(&mut srv);
    assert_eq!(c.kicked.as_deref(), Some("multiplayer.disconnect.invalid_player_movement"));
}

/// The corner claim, from (0.5, 201, 0.5): the client claims 1.6 east and 1.0 north. A one-block column at x = 2, z = 0
/// (y 201..=202) stops the simulated move at x = 1.7, so the claim is 0.4 blocks past it (moved wrongly), while its target
/// box (x 1.8..2.4, z -0.8..-0.2) is clear of the column (no collision with anything new).
fn corner_column(srv: &mut TestServer, c: &mut FakeClient) {
    srv.cmd("setblock 2 201 0 minecraft:stone");
    srv.cmd("setblock 2 202 0 minecraft:stone");
    c.sync(srv, 4);
}

fn send_corner_claim(srv: &mut TestServer, c: &mut FakeClient) {
    let at = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: at.x + 1.6, y: at.y, z: at.z - 1.0, on_ground: false, horizontal_collision: false },
    );
    srv.tick();
    c.pump(srv);
}

/// `isInPostImpulseGraceTime()` (`ServerGamePacketListenerImpl`, `LivingEntity`): inside the
/// post-impulse grace window a knockback claim past a wall is not moved wrongly, so it is accepted.
#[test]
fn a_knockback_claim_past_a_wall_is_accepted_within_the_grace_window() {
    let (mut srv, mut c) = boot();
    corner_column(&mut srv, &mut c);
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).unwrap().impulse_grace = 40;
    send_corner_claim(&mut srv, &mut c);
    let p = srv.player(N);
    assert!(p.pos.x > 2.0, "inside the grace window the claim is accepted, not set back: x {}", p.pos.x);
}

/// Once the grace window has run out (`LivingEntity.tick`, `LivingEntity`), the same claim fails the
/// moved-wrongly check and is set back to the position it started from.
#[test]
fn a_knockback_claim_past_a_wall_is_set_back_after_the_grace_window() {
    let (mut srv, mut c) = boot();
    corner_column(&mut srv, &mut c);
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).unwrap().impulse_grace = 40;
    srv.tick_n(41);
    assert_eq!(srv.server.players.players.get(&eid).unwrap().impulse_grace, 0, "fixture: the grace window has run out");
    send_corner_claim(&mut srv, &mut c);
    let p = srv.player(N);
    assert!(p.pos.x < 1.0, "after the grace window the moved-wrongly check sets the claim back: x {}", p.pos.x);
}

/// `clientVehicleIsFloating` reads the claimed `oyDist` (`ServerGamePacketListenerImpl`): a vehicle the
/// client claims is falling is not floating, so it does not count toward the vehicle flying kick. The old code zeroed the
/// Y residual before the floating test, which made every airborne vehicle float.
#[test]
fn a_falling_claimed_vehicle_is_not_floating() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.server.core.config.allow_flight = false;
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 215.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 215.0, 0.5, "{}");
    let peid = srv.eid(N);
    assert!(beichen_server::gameplay::passengers::mount(&mut srv.server, peid, boat), "the player mounts the boat");
    c.sync(&mut srv, 2);
    let anchor = srv.player(N).vehicle_last_good;
    let (x, z, yaw) = (anchor.x, anchor.z, 0.0);
    c.move_vehicle(&mut srv, x, anchor.y - 0.1, z, yaw, 0.0);
    let feet = srv.server.entity_of(boat).expect("boat").feet_pos();
    assert!((feet.y - (anchor.y - 0.1)).abs() < 1e-3, "the falling claim is accepted: boat feet {feet:?}");
    assert!(
        !srv.server.players.players.get(&peid).unwrap().client_vehicle_is_floating,
        "a vehicle claimed to fall is not floating"
    );
}

/// Hover in mid-air over the empty void, with the server's own flight kick off, and read the floating flag the move set.
fn hover_is_floating(may_fly: Option<bool>) -> bool {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.server.core.config.allow_flight = false;
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 215.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.player_mut(N).may_fly = may_fly;
    let at = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: at.x, y: at.y, z: at.z, on_ground: false, horizontal_collision: false },
    );
    c.barrier(&mut srv);
    assert!(c.kicked.is_none(), "a single hover claim is not kicked");
    srv.player(N).client_is_floating
}

/// Control: a survival player with no flight grant that hovers over the void is floating (`!mayfly`).
#[test]
fn a_hover_without_a_flight_grant_is_floating() {
    assert!(hover_is_floating(None), "the fixture reaches the floating branch");
}

/// `getAbilities().mayfly` (`ServerGamePacketListenerImpl`): a plugin-granted flight (`may_fly`) is mayfly, so the
/// same hover is not floating. The port read creative/spectator only.
#[test]
fn a_plugin_granted_flight_is_not_counted_as_floating() {
    assert!(!hover_is_floating(Some(true)), "a granted flight is not floating");
}

// --- anticheat client-tick synchronization ---
//
// Modern Java clients end every client tick with `ClientTickEnd`. The
// anticheat feed synchronizes to that boundary: positional moves
// buffer and flush at tick end (one engine trace sample per client
// tick, with the tick's `PlayerInput` transitions applied),
// rotation-only packets fold their rotation into a pending positional
// move instead of feeding a second sample, status-only packets feed
// nothing. Assertions read the evaluated history, not the packet buffer.

fn trace_len(srv: &TestServer, eid: i32) -> usize {
    beichen_server::anticheat_bridge::movement_history(&srv.server, eid).unwrap().len()
}

fn trace_last(srv: &TestServer, eid: i32) -> &beichen_server::anticheat_bridge::MovementSample {
    beichen_server::anticheat_bridge::movement_history(&srv.server, eid).unwrap().back().unwrap()
}

/// Drive server ticks WITHOUT the fake client's own tick-end sends
/// (`sync`/`barrier` steps send `ClientTickEnd` before ticking), so
/// tick-end boundaries are exactly the packets each test sends.
fn tick_until(srv: &mut TestServer, ready: impl Fn(&beichen_player::Player) -> bool) -> bool {
    for _ in 0..200 {
        srv.tick();
        if ready(srv.player(N)) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    false
}

fn tick_until_trace(srv: &mut TestServer, eid: i32, want: usize) -> bool {
    for _ in 0..200 {
        srv.tick();
        if trace_len(srv, eid) >= want {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    false
}

fn player_input(forward: bool, jump: bool, sprint: bool) -> sb::PlayerInput {
    sb::PlayerInput {
        forward,
        backward: false,
        left: false,
        right: false,
        jump,
        shift: false,
        sprint,
    }
}

fn pos_rot(srv: &TestServer, dx: f64, y_rot: f32) -> sb::MovePlayerPosRot {
    let at = srv.player(N).pos;
    sb::MovePlayerPosRot {
        x: at.x + dx,
        y: at.y,
        z: at.z,
        y_rot,
        x_rot: 0.0,
        on_ground: true,
        horizontal_collision: false,
    }
}

/// Trace keys stay `None` until the first REAL `PlayerInput` reaches
/// the engine, and a sprint command afterwards sets the actual
/// sprinting sample field without overwriting the declared sprint
/// key in the sample's key bitmask.
#[test]
fn trace_keys_are_none_until_first_input_and_sprint_command_cannot_overwrite_declared() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    let base = trace_len(&srv, eid);

    // A positional move with no PlayerInput ever sent.
    let mv = pos_rot(&srv, 0.2, 0.0);
    c.send(sb::MovePlayerPosRot::ID, &mv);
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    assert!(tick_until_trace(&mut srv, eid, base + 1), "the move reaches the engine trace at tick end");
    let last = trace_last(&srv, eid);
    assert_eq!(last.keys, None, "no fabricated all-zero declared input before the first real PlayerInput");

    // Real input (forward + jump, sprint key up), then START_SPRINTING:
    // the command applies the actual sprinting state but the declared
    // sprint bit in the trace keys must stay clear.
    let inp = player_input(true, true, false);
    c.send(sb::PlayerInput::ID, &inp);
    c.send(sb::PlayerCommand::ID, &sb::PlayerCommand { id: eid, action: 1, data: 0 });
    let mv = pos_rot(&srv, 0.2, 0.0);
    c.send(sb::MovePlayerPosRot::ID, &mv);
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    assert!(tick_until_trace(&mut srv, eid, base + 2), "the second move reaches the trace");
    let last = trace_last(&srv, eid);
    // DeclaredInput::bitmask: forward=1, jump=16, sprint=64.
    assert_eq!(last.keys, Some(1 | 16), "declared keys as sent, sprint key clear: {:?}", last.keys);
    assert!(last.sprinting, "the sprint COMMAND applied the actual sprinting state");
}

/// One trace sample per client tick: pos + status-only in one tick is
/// a single sample, a rotation-only packet after the pos folds its
/// yaw into that same sample, and a bare tick end adds none.
#[test]
fn trace_advances_once_per_client_tick_not_per_packet() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    let base = trace_len(&srv, eid);

    let mv = pos_rot(&srv, 0.2, 10.0);
    c.send(sb::MovePlayerPosRot::ID, &mv);
    c.send(sb::MovePlayerStatusOnly::ID, &sb::MovePlayerStatusOnly { on_ground: true, horizontal_collision: false });
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    assert!(tick_until_trace(&mut srv, eid, base + 1), "pos+status flushes as one sample at tick end");
    assert_eq!(trace_len(&srv, eid), base + 1, "status-only fed no duplicate sample");
    assert_eq!(trace_last(&srv, eid).yaw, 10.0);

    // Rotation-only after the next pos, same tick: merged, still one sample.
    let mv = pos_rot(&srv, 0.2, 20.0);
    c.send(sb::MovePlayerPosRot::ID, &mv);
    c.send(sb::MovePlayerRot::ID, &sb::MovePlayerRot { y_rot: 42.0, x_rot: 0.0, on_ground: true, horizontal_collision: false });
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    assert!(tick_until_trace(&mut srv, eid, base + 2), "second tick flushes as one sample");
    assert_eq!(trace_len(&srv, eid), base + 2, "merged rotation fed no extra sample");
    assert_eq!(trace_last(&srv, eid).yaw, 42.0, "the late rotation is the sample's yaw");

    // A bare tick end records nothing.
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    for _ in 0..10 {
        srv.tick();
    }
    std::thread::sleep(std::time::Duration::from_millis(10));
    srv.tick();
    assert_eq!(trace_len(&srv, eid), base + 2, "bare tick end adds no sample");
    assert!(c.kicked.is_none(), "ordinary tick-structured movement is never kicked");
}

/// Ancillary status must not cut off a late input change in the same client tick.
#[test]
fn late_input_after_position_and_status_applies_at_tick_end() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    let base = trace_len(&srv, eid);

    let mv = pos_rot(&srv, 0.2, 0.0);
    c.send(sb::MovePlayerPosRot::ID, &mv);
    c.send(sb::MovePlayerStatusOnly::ID, &sb::MovePlayerStatusOnly { on_ground: true, horizontal_collision: false });
    assert!(
        tick_until(&mut srv, |p| p.ac_pending_move.is_some()),
        "positional move accepted and pending"
    );
    for _ in 0..10 {
        srv.tick();
    }
    assert_eq!(trace_len(&srv, eid), base, "ancillary status-only must not flush the pending pos");

    c.send(sb::PlayerInput::ID, &player_input(true, true, true));
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    assert!(tick_until_trace(&mut srv, eid, base + 1));
    assert_eq!(trace_last(&srv, eid).keys, Some(1 | 16 | 64));
    assert!(c.kicked.is_none());
}

