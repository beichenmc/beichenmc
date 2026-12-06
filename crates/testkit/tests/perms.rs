//! The host's permission snapshot (`Player.perms`) as a permission guest publishes it.
//! `Server::set_player_perms` is the path `perms.set-player-perms` takes: it stores the
//! snapshot on the online player, clears it on `None`, and refuses a player who is not
//! online. The command tree that a changed snapshot resends is covered by
//! `command_permission_nodes.rs`.

use beichen_net::offline_uuid;
use beichen_player::PermSnapshot;
use beichen_testkit::{FakeClient, TestServer};

const NAME: &str = "PermsGuy";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, NAME);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn published_snapshot_lands_on_the_online_player_and_clears() {
    let (mut srv, _c) = boot();
    assert!(srv.player(NAME).perms.is_none(), "no snapshot until a publisher writes one");

    let snapshot = PermSnapshot::from_nodes([("Meetups.Host", true), ("meetups.*", false)]);
    assert!(srv.server.set_player_perms(offline_uuid(NAME), Some(snapshot)));
    let stored = srv.player(NAME).perms.as_deref().expect("snapshot stored on the player");
    assert_eq!(stored.has("meetups.host"), Some(true));
    assert_eq!(stored.has("meetups.vote"), Some(false), "wildcards resolve like LuckPerms");

    assert!(srv.server.set_player_perms(offline_uuid(NAME), None));
    assert!(srv.player(NAME).perms.is_none(), "None clears the snapshot");
}

#[test]
fn snapshot_for_an_offline_player_is_refused() {
    let (mut srv, _c) = boot();
    let snapshot = PermSnapshot::from_nodes([("meetups.host", true)]);
    assert!(!srv.server.set_player_perms(offline_uuid("NobodyOnline"), Some(snapshot)));
    assert!(srv.player(NAME).perms.is_none(), "no other player is touched");
}
