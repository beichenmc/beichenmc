//! The `Server::player_uuid_index` / `player_name_index` mirrors the plugin
//! host's `uuid_by_any`/`player_by_any`/`eid_of` read: they must stay
//! consistent with `server.players` across join, quit and rejoin under a
//! different name (offline-mode uuids are name-derived, so a "rename" is a
//! new uuid with the same semantics as a reconnect).

use beichen_server::plugins::ctx::{eid_of, player_by_any, uuid_by_any, PluginState};
use beichen_testkit::{FakeClient, TestServer};

#[test]
fn lookup_index_tracks_join_quit_rejoin() {
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot");
    srv.setup_platform();
    let state = PluginState::load(
        srv.server.core.config.world_dir.join("lookup-index-test"),
        srv.server.core.config.rng_seed,
    );

    // Join: all three lookups resolve; indexes mirror `players`.
    let mut alice = FakeClient::connect(&mut srv, "Alice");
    alice.sync(&mut srv, 2);
    let alice_eid = srv.eid("Alice");
    let alice_uuid = srv.server.players.players[&alice_eid].identity.uuid;
    assert_eq!(srv.server.players.player_uuid_index.get(&alice_uuid), Some(&alice_eid));
    assert_eq!(
        srv.server.players.player_name_index.get("alice").and_then(|eids| eids.iter().copied().min()),
        Some(alice_eid)
    );
    assert_eq!(
        uuid_by_any(&srv.server, &alice_uuid.to_string()),
        Some(alice_uuid)
    );
    assert_eq!(uuid_by_any(&srv.server, "Alice"), Some(alice_uuid));
    // Name lookup is ASCII case-insensitive like the old scan.
    assert_eq!(uuid_by_any(&srv.server, "aLiCe"), Some(alice_uuid));
    let (eid, _) = player_by_any(&srv.server, "ALICE").expect("player_by_any");
    assert_eq!(eid, alice_eid);
    assert_eq!(eid_of(&srv.server, &state, alice_uuid), Some(alice_eid));
    // Misses stay misses.
    assert_eq!(uuid_by_any(&srv.server, "Nobody"), None);
    assert_eq!(
        uuid_by_any(&srv.server, "00000000-0000-0000-0000-000000000001"),
        None
    );

    // Quit: indexes and lookups drop the entry.
    alice.quit(&mut srv);
    srv.tick_n(2);
    assert!(srv.server.players.player_uuid_index.get(&alice_uuid).is_none());
    assert!(srv.server.players.player_name_index.get("alice").is_none());
    assert_eq!(uuid_by_any(&srv.server, "alice"), None);
    assert_eq!(eid_of(&srv.server, &state, alice_uuid), None);

    // Rejoin with a new name: the old uuid is gone, the new one indexes.
    let mut bob = FakeClient::connect(&mut srv, "Bob");
    bob.sync(&mut srv, 2);
    let bob_eid = srv.eid("Bob");
    let bob_uuid = srv.server.players.players[&bob_eid].identity.uuid;
    assert_eq!(uuid_by_any(&srv.server, "alice"), None);
    assert_eq!(uuid_by_any(&srv.server, "Bob"), Some(bob_uuid));
    assert_eq!(eid_of(&srv.server, &state, bob_uuid), Some(bob_eid));
    assert!(srv.server.players.players.contains_key(&bob_eid));
}
