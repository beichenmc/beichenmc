//! Fall distance after a teleport (mace-smash live divergence, 2026-11-23).
//!
//! The packet_diff `mace-smash` scenario teleports the bot to y 212.5 with `tp`, lets it fall, and our server kept the
//! attacker at the teleport height while the vanilla oracle's attacker fell, so `fall_distance` never passed 1.5 and no
//! smash landed. These tests drive the same sequence through the wire: the server sends `ClientboundPlayerPosition`
//! (`ServerGamePacketListenerImpl.teleport`, `ServerGamePacketListenerImpl`), a vanilla client
//! acknowledges it with `ServerboundAcceptTeleportationPacket` (`handleAcceptTeleportPacket`), and only then
//! does `handleMovePlayer` take the client's falling positions.
//!
//! - `confirmed_teleport_then_free_fall_takes_fall_damage`: the client confirms the teleport the way a vanilla client
//!   does (`FakeClient` acks on receipt), falls 11.5 blocks with vanilla gravity and lands. Server position and
//!   `fall_distance` must follow the client, and the landing deals `floor(11.5 - 3) = 8` damage.
//! - `unconfirmed_teleport_ignores_falling_moves_and_resends`: the client never acknowledges. Vanilla ignores every
//!   position claim while `awaitingPositionFromClient` is set (`updateAwaitingTeleport`), so the server
//!   stays at the teleport point, banks no fall, and re-sends the teleport after more than 20 ticks.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "TeleFall";
const TELEPORT_Y: f64 = 212.5;
const FLOOR_Y: f64 = 201.0;

/// One vanilla free-fall step per tick: gravity 0.08 m/tick, ×0.98 drag (`LivingEntity.travel`,
/// `Entity.getDefaultGravity`). The landing packet sits on the floor with `on_ground = true`.
fn fall_step(vy: &mut f64, y: &mut f64) -> (f64, bool) {
    *vy = (*vy - 0.08) * 0.98;
    let next = *y + *vy;
    let landed = next <= FLOOR_Y;
    *y = if landed { FLOOR_Y } else { next };
    (*y, landed)
}

/// `FakeClient`'s own `pump` acks the teleport on receipt; the scenario's `/tp` is left unsettled so the
/// acknowledgement is the client's, not the harness's.
fn teleport_unsettled(srv: &mut TestServer, c: &mut FakeClient) {
    srv.tp_unsettled(N, 0.5, TELEPORT_Y, 0.5);
    c.sync(srv, 3);
}

#[test]
fn confirmed_teleport_then_free_fall_takes_fall_damage() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    assert!(c.joined, "{:?}", c.kicked);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, FLOOR_Y, 0.5);
    c.sync(&mut srv, 4);
    let hp0 = srv.health(N);

    teleport_unsettled(&mut srv, &mut c);
    let p = srv.player(N);
    assert!(p.awaiting_pos.is_none(), "the client acknowledged the teleport");
    assert_eq!(p.pos.y, TELEPORT_Y, "the server holds the teleport point after the ack");
    assert_eq!(c.pos.y, TELEPORT_Y, "the client applied the teleport");

    let mut vy = 0.0f64;
    let mut y = c.pos.y;
    let mut landed_at = None;
    for _ in 0..200 {
        let (y_next, landed) = fall_step(&mut vy, &mut y);
        c.send(
            sb::MovePlayerPos::ID,
            &sb::MovePlayerPos { x: c.pos.x, y: y_next, z: c.pos.z, on_ground: landed, horizontal_collision: false },
        );
        c.pos.y = y_next;
        c.pump(&mut srv);
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
        srv.tick();
        c.pump(&mut srv);
        let sp = srv.player(N);
        assert!(
            (sp.pos.y - y_next).abs() < 1e-9,
            "server follows the falling client: server y {} client y {}",
            sp.pos.y,
            y_next
        );
        if landed {
            landed_at = Some(y_next);
            break;
        }
        let expected_fall = TELEPORT_Y - y_next;
        assert!(
            (srv.player(N).fall_distance - expected_fall).abs() < 1e-4,
            "fall_distance {} after falling {} blocks",
            srv.player(N).fall_distance,
            expected_fall
        );
    }
    assert_eq!(landed_at, Some(FLOOR_Y), "the free fall reached the floor");
    c.sync(&mut srv, 10);
    // `Player.causeFallDamage` → `LivingEntity.calculateFallDamage`: floor(11.5 - 3) = 8.
    let hp = srv.health(N);
    assert!(
        (hp - (hp0 - 8.0) as f32).abs() < 0.01,
        "11.5-block fall after a confirmed teleport: expected {} health, got {hp}",
        hp0 - 8.0
    );
}

#[test]
fn unconfirmed_teleport_ignores_falling_moves_and_resends() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    assert!(c.joined, "{:?}", c.kicked);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, FLOOR_Y, 0.5);
    c.sync(&mut srv, 4);
    let hp0 = srv.health(N);

    // Teleport and never pump the client: no acknowledgement reaches the server.
    srv.tp_unsettled(N, 0.5, TELEPORT_Y, 0.5);
    let id_before = srv.player(N).awaiting_teleport;
    assert!(srv.player(N).awaiting_pos.is_some(), "the teleport waits for its ack");

    // A vanilla client keeps sending a move every tick while it waits for the ack; `updateAwaitingTeleport` runs only
    // on those packets (`handleMovePlayer`, `ServerGamePacketListenerImpl`), so the re-send is one of them
    // reaching 21 ticks old.
    let mut vy = 0.0f64;
    let mut y = TELEPORT_Y;
    for _ in 0..20 {
        let (y_next, _) = fall_step(&mut vy, &mut y);
        c.send(
            sb::MovePlayerPos::ID,
            &sb::MovePlayerPos { x: 0.5, y: y_next, z: 0.5, on_ground: false, horizontal_collision: false },
        );
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
        srv.tick();
    }
    let p = srv.player(N);
    assert_eq!(p.pos.y, TELEPORT_Y, "position claims are ignored while the ack is pending");
    assert_eq!(p.fall_distance, 0.0, "no fall is banked while the teleport is unacknowledged");
    assert_eq!(p.awaiting_teleport, id_before, "no re-send within 20 ticks");

    // The 21st tick without the ack re-sends the teleport with a new id (`updateAwaitingTeleport`).
    let (y_next, _) = fall_step(&mut vy, &mut y);
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: 0.5, y: y_next, z: 0.5, on_ground: false, horizontal_collision: false },
    );
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    srv.tick();
    assert!(srv.player(N).awaiting_teleport > id_before, "the unacknowledged teleport is re-sent");
    assert_eq!(srv.player(N).pos.y, TELEPORT_Y, "the re-send keeps the server at the teleport point");

    // Once the client takes the re-sent teleport, falls are accepted again from the teleport point.
    c.sync(&mut srv, 3);
    assert!(srv.player(N).awaiting_pos.is_none(), "the re-sent teleport is acknowledged");
    assert_eq!(c.pos.y, TELEPORT_Y, "the client now sits at the teleport point");
    assert!(srv.health(N) >= hp0 - 0.01, "no damage was taken from the ignored fall");
}
