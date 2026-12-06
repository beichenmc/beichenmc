//! The driven `ServerWaypointManager`: join tracks, movement diffs, and the
//! `locator_bar` gamerule gate. A track is a `TrackedWaypoint` sent by its
//! `WaypointTransmitter`, with the style resolved through
//! `WaypointStyleAssets`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::packets::play::clientbound::WAYPOINT;
use mc_protocol::packets::tracked_waypoint::{Operation, TrackedWaypoint, WaypointKind};
use mc_protocol::VarInt;
use mc_protocol::Decode;

fn waypoint_packets(client: &mut FakeClient, srv: &mut TestServer) -> Vec<TrackedWaypoint> {
    // Clear first, then step once: `step` pumps the frames this tick queued.
    client.clear_journal();
    client.sync(srv, 1);
    client
        .packets()
        .into_iter()
        .filter(|(id, _)| *id == WAYPOINT)
        .filter_map(|(_, body)| {
            let mut r: &[u8] = &body;
            let op = VarInt::decode(&mut r).ok()?.0;
            let operation = match op {
                0 => Operation::Track,
                1 => Operation::Untrack,
                _ => Operation::Update,
            };
            // `writeEither` (FriendlyByteBuf): a boolean discriminator,
            // then the UUID.
            let left = bool::decode(&mut r).ok()?;
            assert!(left, "the identifier is the UUID variant");
            let uuid = uuid::Uuid::decode(&mut r).ok()?;
            let style = String::decode(&mut r).ok()?;
            // `ByteBufCodecs.optional`: a boolean, then RGB_COLOR's
            // three raw bytes.
            let has_color = bool::decode(&mut r).ok()?;
            if has_color {
                let rgb = [u8::decode(&mut r).ok()?, u8::decode(&mut r).ok()?, u8::decode(&mut r).ok()?];
                assert!(rgb.len() == 3);
            }
            let kind = match VarInt::decode(&mut r).ok()?.0 {
                0 => WaypointKind::Empty,
                1 => WaypointKind::Position {
                    x: VarInt::decode(&mut r).ok()?.0,
                    y: VarInt::decode(&mut r).ok()?.0,
                    z: VarInt::decode(&mut r).ok()?.0,
                },
                2 => WaypointKind::Chunk { x: VarInt::decode(&mut r).ok()?.0, z: VarInt::decode(&mut r).ok()?.0 },
                _ => WaypointKind::Azimuth { angle: f32::decode(&mut r).ok()? },
            };
            let _ = style;
            Some(TrackedWaypoint { operation, uuid, icon: Default::default(), kind })
        })
        .collect()
}

/// `ServerChunkCache.move` (`ServerChunkCache`) re-evaluates the MOVED player's own row only, so a far
/// move of a transmitter sends its watcher nothing. The watcher's own move re-makes the connection: the transmitter is
/// really far (`WaypointTransmitter.isReallyFar`), so the connection is an `EntityAzimuthConnection` whose
/// TRACK carries the computed angle, `Mth.atan2(direction.z, direction.x)` of the clockwise-rotated `receiver - source`
/// not 0.
/// The receiver is due west of the source, so the angle is -pi/2. Fails on the old code: it sent the TRACK on the
/// transmitter's move, with angle 0.
#[test]
fn a_far_transmitter_move_is_silent_until_the_watcher_moves_and_sends_the_computed_azimuth() {
    let mut srv = TestServer::new().expect("boot");
    let mut watcher = FakeClient::connect(&mut srv, "WpWatch");
    let _other = FakeClient::connect(&mut srv, "WpFar");
    srv.tick_n(2);
    let _ = waypoint_packets(&mut watcher, &mut srv);

    srv.tp("WpFar", 1000.5, 70.0, 0.5);
    srv.tick_n(1);
    assert!(
        waypoint_packets(&mut watcher, &mut srv).is_empty(),
        "a transmitter's move must not re-evaluate the stationary watcher"
    );

    srv.tp("WpWatch", 0.5, 70.0, 0.5);
    srv.tick_n(1);
    let packets = waypoint_packets(&mut watcher, &mut srv);
    let tracks: Vec<&TrackedWaypoint> = packets.iter().filter(|p| p.operation == Operation::Track).collect();
    assert_eq!(tracks.len(), 1, "the watcher's move must send one TRACK: {packets:?}");
    match tracks[0].kind {
        WaypointKind::Azimuth { angle } => assert!(
            (angle + std::f32::consts::FRAC_PI_2).abs() < 0.05,
            "the azimuth must be the computed angle (-pi/2), got {angle}"
        ),
        ref other => panic!("expected an azimuth connection, got {other:?}"),
    }

    // Standing still sends nothing more (diff-based).
    srv.tick_n(2);
    assert!(waypoint_packets(&mut watcher, &mut srv).is_empty(), "stationary ticks must send no waypoint packets");
}


#[test]
fn locator_bar_gamerule_off_untracks_and_on_retracks() {
    let mut srv = TestServer::new().expect("boot");
    let mut watcher = FakeClient::connect(&mut srv, "GateWatch");
    let _other = FakeClient::connect(&mut srv, "GateFar");
    srv.tp("GateFar", 1000.5, 70.0, 0.5);
    srv.tick_n(2);
    let _ = waypoint_packets(&mut watcher, &mut srv);

    // `commands.gamerule.set` = "Game rule %s is now set to %s" (en_us.json:2897), the bool as `true`/`false`.
    assert_eq!(srv.cmd("gamerule locator_bar false"), "Game rule locator_bar is now set to false");
    srv.tick_n(1);
    let off = waypoint_packets(&mut watcher, &mut srv);
    assert!(
        off.iter().any(|p| p.operation == Operation::Untrack),
        "locator_bar off must UNTRACK: {off:?}"
    );
    // Further movement under the off rule sends nothing.
    srv.tp("GateFar", 1200.5, 70.0, 0.5);
    srv.tick_n(1);
    assert!(waypoint_packets(&mut watcher, &mut srv).is_empty(), "off rule must not re-track");

    assert_eq!(srv.cmd("gamerule locator_bar true"), "Game rule locator_bar is now set to true");
    srv.tick_n(1);
    let on = waypoint_packets(&mut watcher, &mut srv);
    assert!(
        on.iter().any(|p| p.operation == Operation::Track),
        "locator_bar on must re-TRACK: {on:?}"
    );
}

#[test]
fn a_quitting_transmitter_untracks_on_its_receivers() {
    let mut srv = TestServer::new().expect("boot");
    let mut watcher = FakeClient::connect(&mut srv, "LeaveWatch");
    let mut leaver = FakeClient::connect(&mut srv, "Leaver");
    srv.tp("Leaver", 1000.5, 70.0, 0.5);
    srv.tick_n(2);
    let _ = waypoint_packets(&mut watcher, &mut srv);

    // `ServerLevel.onTrackingEnd` → the leaving transmitter's receivers get
    // UNTRACK (`EntityAzimuthConnection.disconnect`).
    leaver.quit(&mut srv);
    srv.tick_n(2);
    let packets = waypoint_packets(&mut watcher, &mut srv);
    assert!(
        packets.iter().any(|p| p.operation == Operation::Untrack),
        "no UNTRACK for the quitting player: {packets:?}"
    );
    // And its row is gone from the level's manager.
    let level = srv.server.player_level(srv.eid("LeaveWatch"));
    let still_there = srv.server.waypoints(level).sources().iter().any(|s| s.eid == leaver.eid);
    assert!(!still_there, "the quitter is still tracked");
}

/// A moved transmitter is silent to its watchers (`ServerChunkCache.move` moves only the receiver's row,
/// `ServerChunkCache`), the locator gate applies to all watchers at once, and a stationary tick sends
/// nothing. Guards the in-place source scan and the hoisted gate lookup of `waypoints::update_player`/`update_source`:
/// with two watchers each gate change must reach both.
#[test]
fn a_moved_transmitter_is_silent_and_the_locator_gate_covers_all_watchers() {
    let mut srv = TestServer::new().expect("boot");
    let mut alpha = FakeClient::connect(&mut srv, "WpAlpha");
    let mut beta = FakeClient::connect(&mut srv, "WpBeta");
    let _gamma = FakeClient::connect(&mut srv, "WpGamma");
    srv.tick_n(2);
    let _ = waypoint_packets(&mut alpha, &mut srv);
    let _ = waypoint_packets(&mut beta, &mut srv);

    srv.tp("WpGamma", 1000.5, 70.0, 0.5);
    srv.tick_n(1);
    assert!(waypoint_packets(&mut alpha, &mut srv).is_empty(), "alpha must not hear the transmitter's move");
    assert!(waypoint_packets(&mut beta, &mut srv).is_empty(), "beta must not hear the transmitter's move");

    assert_eq!(srv.cmd("gamerule locator_bar false"), "Game rule locator_bar is now set to false");
    srv.tick_n(1);
    let off_alpha = waypoint_packets(&mut alpha, &mut srv);
    let off_beta = waypoint_packets(&mut beta, &mut srv);
    for (name, packets) in [("alpha", &off_alpha), ("beta", &off_beta)] {
        let untracks = packets.iter().filter(|p| p.operation == Operation::Untrack).count();
        assert_eq!(untracks, 2, "{name} must get one UNTRACK per other transmitter under locator_bar off: {packets:?}");
    }

    assert_eq!(srv.cmd("gamerule locator_bar true"), "Game rule locator_bar is now set to true");
    srv.tick_n(1);
    let on_alpha = waypoint_packets(&mut alpha, &mut srv);
    let on_beta = waypoint_packets(&mut beta, &mut srv);
    for (name, packets) in [("alpha", &on_alpha), ("beta", &on_beta)] {
        let tracks = packets.iter().filter(|p| p.operation == Operation::Track).count();
        assert_eq!(tracks, 2, "{name} must get one re-TRACK per other transmitter under locator_bar on: {packets:?}");
    }

    srv.tick_n(2);
    assert!(waypoint_packets(&mut alpha, &mut srv).is_empty(), "stationary ticks must send nothing to alpha");
    assert!(waypoint_packets(&mut beta, &mut srv).is_empty(), "stationary ticks must send nothing to beta");
}
