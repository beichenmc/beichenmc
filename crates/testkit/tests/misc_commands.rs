//! `/version`, `/warden_spawn_tracker`, `/swing`, `/setidletimeout` through the server
//! (`VersionCommand`, `WardenSpawnTrackerCommand`, `SwingCommand`,
//! `SetPlayerIdleTimeoutCommand`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const ALEX: &str = "MiscAlex";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Run a command as the named player (the `CommandSourceStack` carries the entity).
fn as_player(srv: &mut TestServer, line: &str) -> String {
    let eid = srv.eid(ALEX);
    srv.server.run_command(Some(eid), ALEX, line, 4)
}

#[test]
fn anticheat_player_shows_motion_only_to_staff() {
    let (mut srv, mut client) = boot();
    srv.cmd("anticheat mode off");
    client.move_to(&mut srv, 0.6, 201.0, 0.5, true);
    srv.cmd("anticheat mode shadow");
    client.move_to(&mut srv, 0.6, 201.42, 0.5, false);
    client.sync(&mut srv, 3);
    let query = "anticheat player miscalex";
    let output = srv.cmd(query);
    assert!(output.contains("act=(0.0000,0.4200,0.0000)"), "{output}");
    let eid = srv.eid(ALEX);
    let denied = srv.server.run_command(Some(eid), ALEX, query, 0);
    assert!(!denied.contains("act="), "{denied}");
}

#[test]
fn version_prints_the_release_metadata() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("version");
    assert!(out.contains("Server version info:"), "{out}");
    assert!(out.contains("id = 26.3"), "{out}");
    assert!(out.contains("data = 5023"), "{out}");
    assert!(out.contains("protocol = 777 (0x309)"), "{out}");
    assert!(out.contains("stable = yes"), "{out}");
}

#[test]
fn warden_spawn_tracker_set_and_clear_act_on_the_executing_player() {
    let (mut srv, _c) = boot();
    as_player(&mut srv, "warden_spawn_tracker set 3");
    assert_eq!(srv.player(ALEX).warden_spawn_tracker.get_warning_level(), 3);

    // `clear` resets the tracker (`WardenSpawnTracker.reset`).
    as_player(&mut srv, "warden_spawn_tracker clear");
    assert_eq!(srv.player(ALEX).warden_spawn_tracker.get_warning_level(), 0);
}

#[test]
fn warden_spawn_tracker_needs_a_player_source() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("warden_spawn_tracker set 2");
    assert!(out.contains("A player is required"), "{out}");
}

#[test]
fn warden_spawn_tracker_rejects_levels_above_four() {
    let (mut srv, _c) = boot();
    as_player(&mut srv, "warden_spawn_tracker set 5");
    assert_eq!(srv.player(ALEX).warden_spawn_tracker.get_warning_level(), 0);
}

#[test]
fn swing_without_targets_swings_the_executing_player() {
    let (mut srv, _c) = boot();
    let out = as_player(&mut srv, "swing");
    assert!(!out.contains("No living entities"), "{out}");
}

#[test]
fn swing_a_mob_reports_it_and_refuses_non_living_targets() {
    let (mut srv, _c) = boot();
    srv.cmd("summon zombie 3 201 3 {}");
    let out = srv.cmd("swing @e[type=zombie,limit=1] offhand");
    assert!(!out.contains("No living entities"), "{out}");

    // An item entity is not living (`SwingCommand` throws the not-living error).
    srv.cmd(r#"summon item 5 201 5 {Item:{id:"minecraft:stone",count:1}}"#);
    let out = srv.cmd("swing @e[type=item,limit=1]");
    assert!(out.contains("No living entities were found to swing"), "{out}");
}

#[test]
fn spectate_sends_the_camera_to_the_target_and_back() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon zombie 3 201 3 {}");
    srv.cmd(&format!("gamemode spectator {ALEX}"));
    // A player source answers through chat, so the camera packet is the observable.
    as_player(&mut srv, "spectate @e[type=zombie,limit=1]");
    c.sync(&mut srv, 2);
    let cams: Vec<wp::SetCamera> = c.all::<wp::SetCamera>();
    let own = srv.eid(ALEX);
    assert!(cams.iter().any(|p| p.camera_id != own), "no camera moved to the zombie: {cams:?}");

    // `spectate` with no target stops (the camera returns to the player).
    as_player(&mut srv, "spectate");
    c.sync(&mut srv, 2);
    let cams: Vec<wp::SetCamera> = c.all::<wp::SetCamera>();
    assert!(cams.iter().any(|p| p.camera_id == own), "camera did not return to the player: {cams:?}");
}

#[test]
fn spectate_needs_the_player_in_spectator_mode() {
    let (mut srv, _c) = boot();
    srv.cmd("summon zombie 3 201 3 {}");
    // ALEX is in survival: `commands.spectate.not_spectator`.
    let out = srv.cmd(&format!("spectate @e[type=zombie,limit=1] {ALEX}"));
    assert!(out.contains("is not in spectator mode"), "{out}");
}

#[test]
fn setidletimeout_sets_the_minutes_and_refuses_negative_values() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("setidletimeout 5");
    assert!(out.contains("The player idle timeout is now 5 minute(s)"), "{out}");
    let out = srv.cmd("setidletimeout 0");
    assert!(out.contains("The player idle timeout is now disabled"), "{out}");
    let out = srv.cmd("setidletimeout -1");
    // Vanilla 26.2 text (2026-10-25): a parse error with Brigadier's context.
    assert_eq!(out, "Integer must not be less than 0: found -1...letimeout -1<--[HERE]");
}

#[test]
fn idle_players_are_kicked_and_moving_resets_the_clock() {
    let (mut srv, mut c) = boot();
    srv.cmd("setidletimeout 1");
    let eid = srv.eid(ALEX);
    let idle_for = |srv: &mut TestServer, secs: u64| {
        let p = srv.server.players.players.get_mut(&eid).expect("player is online");
        p.last_action = std::time::Instant::now() - std::time::Duration::from_secs(secs);
    };

    // 50 s idle is under the one-minute timeout, so nothing kicks while the move is in flight.
    // A real displacement resets the clock (ServerGamePacketListenerImpl).
    idle_for(&mut srv, 50);
    c.move_to(&mut srv, 0.5, 201.0, 2.5, true);
    let mut reset = false;
    for _ in 0..3000 {
        c.sync(&mut srv, 1);
        if srv.server.players.players[&eid].last_action.elapsed() < std::time::Duration::from_secs(10) {
            reset = true;
            break;
        }
    }
    assert!(reset, "a displacing move resets the idle clock");
    assert!(srv.server.find_player(ALEX).is_some(), "still online after the move");

    // Standing still past the timeout: disconnected (ServerGamePacketListenerImpl).
    idle_for(&mut srv, 120);
    c.sync(&mut srv, 3);
    assert!(srv.server.find_player(ALEX).is_none(), "idle past the timeout is kicked");
}

/// `KickCommand.kickPlayers` (KickCommand): a selector kicks every player it matches, and the
/// reply names each one by its display name (`commands.kick.success`, KickCommand).
#[test]
fn kick_disconnects_every_matched_player_and_names_each() {
    let (mut srv, _c) = boot();
    let _one = FakeClient::connect(&mut srv, "KickOne");
    let _two = FakeClient::connect(&mut srv, "KickTwo");
    assert!(srv.server.find_player("KickOne").is_some() && srv.server.find_player("KickTwo").is_some());
    let out = srv.cmd("kick @a");
    assert!(out.contains("Kicked KickOne:"), "{out}");
    assert!(out.contains("Kicked KickTwo:"), "{out}");
    assert!(srv.server.find_player("KickOne").is_none() && srv.server.find_player("KickTwo").is_none());
}

/// `ServerGamePacketListenerImpl` resets `lastActionTime` only in its action handlers and on a real movement
/// (`resetLastActionTime`,
/// ). A plugin message is none of them, so it must not keep an idle player connected.
#[test]
fn a_plugin_message_does_not_reset_the_idle_clock() {
    let (mut srv, mut c) = boot();
    srv.cmd("setidletimeout 1");
    let eid = srv.eid(ALEX);
    srv.server.players.players.get_mut(&eid).expect("player is online").last_action =
        std::time::Instant::now() - std::time::Duration::from_secs(120);
    c.send_plugin_message(&mut srv, "minecraft:brand", b"vanilla");
    c.sync(&mut srv, 3);
    assert!(srv.server.find_player(ALEX).is_none(), "a plugin message is not an action: the idle player is kicked");
}

/// `ServerGamePacketListenerImpl`: `!this.player.wonGame` exempts a player who won the game from the idle kick.
#[test]
fn a_player_who_won_the_game_is_exempt_from_the_idle_kick() {
    let (mut srv, mut c) = boot();
    srv.cmd("setidletimeout 1");
    let eid = srv.eid(ALEX);
    {
        let p = srv.server.players.players.get_mut(&eid).expect("player is online");
        p.last_action = std::time::Instant::now() - std::time::Duration::from_secs(120);
        p.won_game = true;
    }
    c.sync(&mut srv, 3);
    assert!(srv.server.find_player(ALEX).is_some(), "a winner is not idle-kicked");
}
