//! `/whitelist add|remove` over a selector (`WhitelistCommand.addPlayers`, `removePlayers`, fed by
//! `GameProfileArgument.SelectorResult.getNames`, `GameProfileArgument`): every resolved player is a target
//! with its own reply, and a selector that resolves to nobody is `argument.entity.notfound.player`.

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "SelAlex";
const BOB: &str = "SelBob";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut alex = FakeClient::connect(&mut srv, ALEX);
    let bob = FakeClient::connect(&mut srv, BOB);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    alex.sync(&mut srv, 4);
    (srv, alex, bob)
}

#[test]
fn whitelist_add_at_a_lists_every_online_player_with_its_own_reply() {
    let (mut srv, _alex, _bob) = boot();
    let out = srv.cmd("whitelist add @a");
    assert!(out.contains("Added SelAlex to the whitelist"), "{out}");
    assert!(out.contains("Added SelBob to the whitelist"), "{out}");
    let list = srv.cmd("whitelist list");
    assert!(list.contains("There are 2 whitelisted player(s)"), "{list}");
    // Everyone is listed already, so no target is added (`commands.whitelist.add.failed`).
    assert_eq!(srv.cmd("whitelist add @a"), "Player is already whitelisted");
}

#[test]
fn whitelist_remove_at_a_unlists_every_listed_player() {
    let (mut srv, _alex, _bob) = boot();
    srv.cmd("whitelist add @a");
    let out = srv.cmd("whitelist remove @a");
    assert!(out.contains("Removed SelAlex from the whitelist"), "{out}");
    assert!(out.contains("Removed SelBob from the whitelist"), "{out}");
    assert_eq!(srv.cmd("whitelist remove @a"), "Player is not whitelisted");
}

#[test]
fn a_selector_that_matches_nobody_is_refused() {
    // `SelectorResult.getNames` throws `NO_PLAYERS_FOUND` (`GameProfileArgument`).
    let (mut srv, _alex, _bob) = boot();
    assert_eq!(
        srv.cmd("whitelist add @a[name=SelNobody]"),
        "No player was found"
    );
    assert_eq!(
        srv.cmd("whitelist remove @a[name=SelNobody]"),
        "No player was found"
    );
}
