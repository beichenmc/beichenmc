//! `/raid` through the server (`RaidCommand`).
//!
//! Player-sourced feedback arrives as system chat, so the assertions read the
//! `SystemChat` lines the client received, and the raid state through `raids`.

use beichen_server::gameplay::raids;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelId;
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "RaidCmd";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `setup_platform` puts stone at y=200; a bell on it is a claimed
/// `minecraft:meeting` POI, i.e. a village for `sectionsToVillage`.
fn make_village(srv: &mut TestServer, at: BlockPos) {
    srv.cmd(&format!("setblock {} {} {} minecraft:bell", at.x, at.y, at.z));
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(|t| t.name == "minecraft:meeting", |_, _| true, at, 8);
    assert!(claimed.is_some(), "the bell POI is claimed");
}

/// Run `line` as the player. Feedback arrives as chat; a refusal comes back as the
/// returned text.
fn as_player(srv: &mut TestServer, line: &str) -> String {
    let eid = srv.eid(N);
    srv.server.run_command(Some(eid), N, line, 4)
}

/// The chat lines the player has received so far, flattened.
fn chat(c: &mut FakeClient, srv: &mut TestServer) -> Vec<String> {
    c.sync(srv, 2);
    c.all::<up::SystemChat>().iter().map(|s| s.content.to_plain()).collect()
}

fn raid_here(srv: &mut TestServer) -> Option<i32> {
    raids::get_raid_at(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(0, 201, 0))
}

#[test]
fn start_creates_a_raid_in_the_village_and_setomen_changes_its_omen() {
    let (mut srv, mut c) = boot();
    make_village(&mut srv, BlockPos::new(0, 200, 0));

    as_player(&mut srv, "raid start 2");
    let lines = chat(&mut c, &mut srv);
    assert!(lines.iter().any(|l| l == "Created a raid in your local village"), "{lines:?}");
    let id = raid_here(&mut srv).expect("the raid covers the player");
    assert_eq!(raids::omen_level(&mut srv.server, LevelId::OVERWORLD, id), Some(2));

    // Starting another raid where one already covers the player is refused.
    let out = as_player(&mut srv, "raid start 1");
    assert!(out.contains("Raid already started close by"), "{out}");

    let out = as_player(&mut srv, "raid setomen 9");
    assert!(out.contains("Sorry, the max raid omen level you can set is 5"), "{out}");
    assert_eq!(raids::omen_level(&mut srv.server, LevelId::OVERWORLD, id), Some(2), "a refused omen changes nothing");

    as_player(&mut srv, "raid setomen 4");
    let lines = chat(&mut c, &mut srv);
    assert!(lines.iter().any(|l| l == "Changed village's raid omen level from 2 to 4"), "{lines:?}");
    assert_eq!(raids::omen_level(&mut srv.server, LevelId::OVERWORLD, id), Some(4));
}

#[test]
fn check_reports_the_counts_and_stop_ends_the_raid() {
    let (mut srv, mut c) = boot();
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    as_player(&mut srv, "raid start 3");
    chat(&mut c, &mut srv);

    as_player(&mut srv, "raid check");
    let lines = chat(&mut c, &mut srv);
    // `RaidCommand.check` (RaidCommand): `Component.literal("Found a started raid!")`, no trailing space.
    assert!(lines.iter().any(|l| l == "Found a started raid!"), "{lines:?}");
    assert!(
        lines.iter().any(|l| l == "Num groups spawned: 0 Raid omen level: 3 Num mobs: 0 Raid health: 0.0 / 0.0"),
        "{lines:?}"
    );

    as_player(&mut srv, "raid stop");
    let lines = chat(&mut c, &mut srv);
    assert!(lines.iter().any(|l| l == "Stopped raid"), "{lines:?}");

    let out = as_player(&mut srv, "raid check");
    assert!(out.contains("Found no started raids"), "{out}");
}

#[test]
fn raid_commands_without_a_raid_report_it() {
    let (mut srv, _c) = boot();
    assert!(as_player(&mut srv, "raid stop").contains("No raid here"));
    assert!(as_player(&mut srv, "raid check").contains("Found no started raids"));
    assert!(as_player(&mut srv, "raid setomen 2").contains("No raid found here"));
}

#[test]
fn raid_start_refuses_a_spectator_and_spawnleader_announces_the_captain() {
    let (mut srv, _c) = boot();
    // Vanilla `createOrExtendRaid` returns null for a spectator (Raids).
    srv.cmd(&format!("gamemode spectator {N}"));
    let out = as_player(&mut srv, "raid start 1");
    assert!(out.contains("Failed to create a raid in your local village"), "{out}");

    // Console source: the captain is announced before the spawn (RaidCommand.spawnLeader).
    let out = srv.cmd("raid spawnleader");
    assert!(out.contains("Spawned a raid captain"), "{out}");
}
