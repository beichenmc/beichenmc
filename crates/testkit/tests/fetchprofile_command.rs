//! `/fetchprofile name|id|entity` (`FetchProfileCommand`): an online player resolves through its login
//! profile, a usercache entry through its name and UUID (no external profile service), an entity through the
//! player behind it, and the gamemaster gate on the root (`FetchProfileCommand`).
use beichen_testkit::{FakeClient, TestServer};

const COMPONENTS: &str = "[Copy Component] [Give Item] [Summon Mannequin] [Copy [FetchA head]]";

#[test]
fn fetchprofile_resolves_online_players_by_name_id_and_entity() {
    let mut srv = TestServer::new().expect("boot");
    let _a = FakeClient::connect(&mut srv, "FetchA");
    let eid = srv.eid("FetchA");
    let uuid = srv.server.players.players.get(&eid).expect("FetchA online").identity.uuid;

    let by_name = srv.cmd("fetchprofile name FetchA");
    assert!(by_name.contains(&format!("Resolved profile for name FetchA: {COMPONENTS}")), "{by_name}");

    let by_id = srv.cmd(&format!("fetchprofile id {uuid}"));
    assert!(by_id.contains(&format!("Resolved profile for ID {uuid}: {COMPONENTS}")), "{by_id}");

    let by_entity = srv.cmd("fetchprofile entity FetchA");
    assert!(by_entity.contains(&format!("Resolved profile for entity FetchA: {COMPONENTS}")), "{by_entity}");
}

#[test]
fn fetchprofile_resolves_a_cached_name_and_refuses_what_it_does_not_know() {
    let mut srv = TestServer::new().expect("boot");
    let uuid = uuid::Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
    srv.server.core.usercache.add(uuid, "OldFetch");
    let cached = srv.cmd("fetchprofile name OldFetch");
    assert!(cached.contains("Resolved profile for name OldFetch: [Copy Component]"), "{cached}");
    let cached_id = srv.cmd(&format!("fetchprofile id {uuid}"));
    assert!(cached_id.contains(&format!("Resolved profile for ID {uuid}")), "{cached_id}");

    // `commands.fetchprofile.name.failure` / `id.failure`: nothing online or cached.
    assert_eq!(srv.cmd("fetchprofile name Nobody"), "Failed to resolve profile for name Nobody");
    let unknown = format!("fetchprofile id {}", uuid::Uuid::from_u128(1));
    assert_eq!(srv.cmd(&unknown), format!("Failed to resolve profile for ID {}", uuid::Uuid::from_u128(1)));
    // `argument.uuid.invalid` for a token that is not a UUID.
    assert!(srv.cmd("fetchprofile id not-a-uuid").contains("Invalid UUID"));
}

#[test]
fn a_non_player_entity_has_no_profile() {
    let mut srv = TestServer::new().expect("boot");
    let out = srv.cmd("summon minecraft:zombie 0 80 0 {PersistenceRequired:1b,NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let zombie = srv.cmd("fetchprofile entity @e[type=minecraft:zombie,limit=1]");
    assert!(zombie.contains("Entity Zombie has no profile"), "{zombie}");
}

#[test]
fn non_gamemaster_is_refused_the_fetchprofile_root() {
    let mut srv = TestServer::new().expect("boot");
    let _a = FakeClient::connect(&mut srv, "FetchA");
    let mut n = FakeClient::connect(&mut srv, "FetchNon");
    n.command(&mut srv, "fetchprofile name FetchA");
    n.until(&mut srv, "the refusal reply", 200, |c| {
        c.chat.iter().any(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error"))
    });
    assert!(
        n.chat.iter().any(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error")),
        "a non-op must not see /fetchprofile: {:?}",
        n.chat
    );
}
