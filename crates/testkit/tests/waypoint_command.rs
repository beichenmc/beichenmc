//! `/waypoint` — `WaypointCommand` list/modify over the per-level
//! `WaypointManager`, and the locator-bar sync it drives
//! (`ClientboundTrackedWaypointPacket`, protocol id 138). The command itself is
//! `WaypointCommand`; each track is a `Waypoint`.

use beichen_testkit::{FakeClient, TestServer};

fn player_is_far(srv: &mut TestServer, name: &str, x: f64, y: f64, z: f64) {
    srv.tp(name, x, y, z);
}

#[test]
fn list_tracks_joined_player_and_modify_color_and_style() {
    let mut srv = TestServer::new().expect("boot");
    let _client = FakeClient::connect(&mut srv, "WpPlayer");
    srv.tick_n(2);

    // `ServerLevel.onTrackingStart` tracks a joining player as a transmitter
    // (`ServerLevel`), so the level lists it.
    assert_eq!(srv.cmd("waypoint list"), "1 waypoint(s) in minecraft:overworld: WpPlayer");

    // A player is a waypoint transmitter; `modify` re-tracks it with the icon.
    assert_eq!(srv.cmd("waypoint modify WpPlayer color red"), "Waypoint color is now red");
    assert_eq!(
        srv.cmd("waypoint modify WpPlayer color hex FF00FF"),
        "Waypoint color is now #FF00FF"
    );
    assert_eq!(srv.cmd("waypoint modify WpPlayer color reset"), "Reset waypoint color");
    assert_eq!(
        srv.cmd("waypoint modify WpPlayer style set minecraft:bowtie"),
        "Waypoint style changed"
    );
    assert_eq!(srv.cmd("waypoint modify WpPlayer style reset"), "Waypoint style changed");
    // `argument.waypoint.invalid` for a target that is not a waypoint.
    assert_eq!(
        srv.cmd("waypoint modify Nobody color red"),
        "Selected entity is not a waypoint"
    );
}

#[test]
fn a_far_player_transmits_an_azimuth_waypoint_packet() {
    let mut srv = TestServer::new().expect("boot");
    let mut watcher = FakeClient::connect(&mut srv, "Watcher");
    let _source = FakeClient::connect(&mut srv, "FarSource");
    srv.tick_n(2);
    // The join made a block connection each way (vanilla tracks a new transmitter on its first tick); only what
    // follows the far move is under test.
    watcher.sync(&mut srv, 2);
    watcher.clear_journal();
    // FarSource moves more than 332 blocks from the watcher. `ServerChunkCache.move` re-evaluates only the moved
    // player's own row, so the watcher hears nothing yet.
    player_is_far(&mut srv, "FarSource", 1000.5, 70.0, 0.5);
    srv.tick_n(2);
    watcher.sync(&mut srv, 2);
    let ids: Vec<i32> = watcher.packets().into_iter().map(|(id, _)| id).collect();
    assert!(
        !ids.contains(&mc_data::packets::play::clientbound::WAYPOINT),
        "a transmitter's move must not send the watcher a waypoint packet: {ids:?}"
    );
    // The watcher's own move re-makes its connection as an azimuth one.
    player_is_far(&mut srv, "Watcher", 0.5, 70.0, 0.5);
    srv.tick_n(2);
    watcher.sync(&mut srv, 2);
    let ids: Vec<i32> = watcher.packets().into_iter().map(|(id, _)| id).collect();
    assert!(
        ids.contains(&mc_data::packets::play::clientbound::WAYPOINT),
        "no waypoint packet to the watcher: {ids:?}"
    );
}

/// `WaypointCommand.listWaypoints` / `WaypointArgument` for a source that cannot see a transmitter (a vanished player,
/// `hidden_tab_entries`, as for `/list`): the player is neither listed nor modifiable, and answers exactly as a name that is not online.
#[test]
fn list_and_modify_skip_a_player_hidden_from_the_source() {
    use mc_protocol::packets::play_clientbound_ui as up;
    let mut srv = TestServer::new().expect("boot");
    let mut staff = FakeClient::connect(&mut srv, "WpStaff");
    let ghost = FakeClient::connect(&mut srv, "WpGhost");
    srv.tick_n(2);
    let (staff_eid, ghost_eid) = (staff.eid, ghost.eid);
    // A player source gets its success line as a chat packet; an error comes back as the command's text.
    let mut ask = |srv: &mut TestServer, line: &str| -> String {
        staff.clear_journal();
        let err = srv.server.run_command(Some(staff_eid), "WpStaff", line, 2);
        staff.sync(srv, 4);
        match staff.last::<up::SystemChat>() {
            Some(chat) if err.is_empty() => chat.content.to_plain(),
            _ => err,
        }
    };
    let both = ask(&mut srv, "waypoint list");
    assert!(both.starts_with("2 waypoint(s)") && both.contains("WpGhost"), "{both}");

    srv.player_mut("WpStaff").hidden_tab_entries.insert(ghost_eid);
    assert_eq!(ask(&mut srv, "waypoint list"), "1 waypoint(s) in minecraft:overworld: WpStaff");
    let missing = ask(&mut srv, "waypoint modify WpNobody color red");
    assert_eq!(missing, "Selected entity is not a waypoint");
    assert_eq!(
        ask(&mut srv, "waypoint modify WpGhost color red"),
        missing,
        "a hidden player answers like an unknown name"
    );
    // The console sees every transmitter.
    assert!(srv.cmd("waypoint list").starts_with("2 waypoint(s)"));
    assert_eq!(srv.cmd("waypoint modify WpGhost color red"), "Waypoint color is now red");
}
