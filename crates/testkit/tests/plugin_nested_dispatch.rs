//! A side effect that one guest's hostcall causes reaches the other guests' listeners.
//!
//! `nestcause` answers `/nestcause hurt <player> <amount>` by calling the `player.damage`
//! hostcall, so the damage runs while `nestcause`'s guest call is still on the stack. `probe`
//! listens to `entity-damage` and records the last record it received (`probe lastdamage`). Before
//! nested dispatch, the server's game slot was empty during every guest call, so the damage's
//! hook was skipped and `probe` never saw the nested record.

use beichen_testkit::{FakeClient, TestServer};

const ME: &str = "NestMe";

/// Whether the `probe` and `nestcause` guests were built in one profile directory (see
/// `plugin_api_v080.rs`).
fn guests_built() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"].into_iter().any(|p| {
        target.join(p).join("probe.wasm").is_file() && target.join(p).join("nestcause.wasm").is_file()
    })
}

/// Boot the `nestprobe` profile (both guests staged) with the test player on the ground.
fn boot() -> Option<(TestServer, FakeClient)> {
    if !guests_built() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "probe or nestcause is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd plugins && cargo build --release -p probe -p nestcause)"
        );
        eprintln!("skipping: probe.wasm or nestcause.wasm absent from plugins/target");
        return None;
    }
    let mut srv = TestServer::with_profile("nestprobe").expect("boot the nestprobe profile");
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ME);
    srv.tp(ME, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(ME).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// A damage that a guest call causes (`nestcause hurt`) reaches another guest's `entity-damage`
/// listener, with the victim and amount of the damage that was applied.
#[test]
fn a_damage_caused_by_one_guest_reaches_another_guests_entity_damage_listener() {
    let Some((mut srv, _me)) = boot() else {
        return;
    };
    let uuid = srv.player(ME).identity.uuid.to_string();

    // Control, outside any guest call: the listener sees a damage the host applies directly.
    assert_eq!(srv.cmd("probe lastdamage").trim(), "last=", "nothing has been recorded yet");
    let eid = srv
        .server
        .players.players
        .iter()
        .find(|(_, p)| p.identity.name == ME)
        .map(|(e, _)| *e)
        .expect("the test player is online");
    let source = beichen_server::gameplay::health::mk_simple_source("minecraft:generic");
    beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, source, 2.0, None);
    let seen = srv.cmd("probe lastdamage");
    assert!(seen.contains("amount=2"), "the listener sees a host-applied damage: {seen}");

    // The case under test: the damage is applied inside `nestcause`'s guest call.
    srv.cmd(&format!("nestcause hurt {ME} 4"));
    let seen = srv.cmd("probe lastdamage");
    assert!(
        seen.contains("amount=4") && seen.contains(&uuid),
        "the listener sees the nested damage with its victim: {seen}"
    );
}
