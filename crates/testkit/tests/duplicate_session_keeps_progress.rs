//! H1 (the review's persistence rollback): a second login under the name of a player who is still online kicks the old session,
//! and the kick saves that session's progress. The login task read the player's files BEFORE that save, so trusting that read
//! restored the last saved state: the diamonds the old session collected were lost, and the new session's next logout wrote the
//! rollback to disk. The join now re-reads the in-process caches on the tick when it is a duplicate session (or when a save
//! overtook the login read), so the new session keeps them.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "DupeProgressBot";

/// Diamonds the player named `name` holds in its inventory (online player state, not the file).
fn held(srv: &TestServer, name: &str, item: &str) -> i32 {
    srv.server
        .players.players
        .values()
        .filter(|p| p.identity.name == name)
        .flat_map(|p| p.inventory.slots.iter())
        .filter_map(|s| s.0.as_ref())
        .filter(|s| s.item.name() == item)
        .map(|s| s.count)
        .sum()
}

#[test]
fn a_duplicate_session_join_keeps_the_progress_the_kicked_session_made() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.tick_n(2);

    let mut first = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    first.sync(&mut srv, 4);
    // Collected while the first session is online; nothing has saved it yet.
    srv.give(N, "diamond", 3);
    srv.tick_n(2);
    assert_eq!(held(&srv, N, "minecraft:diamond"), 3, "seeded in the first session");

    // The same player logs in again while the first session is still online. The kick saves the first session.
    let _second = FakeClient::connect(&mut srv, N);
    srv.tick_n(4);
    assert_eq!(
        held(&srv, N, "minecraft:diamond"),
        3,
        "the new session restored the kicked session's diamonds, not the file's older state"
    );
}
