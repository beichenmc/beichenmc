//! `Entity.load`'s `Team` key (`Entity`, 26.3): a loaded entity
//! joins the named scoreboard team under its `getStringUUID()` entry. A team that
//! does not exist only logs a warning and the entity still loads. Vanilla 26.3
//! never writes the key, so the save side has nothing to do; membership persists
//! through `scoreboard.dat`.

use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::ChunkPos;
use mc_nbt::Compound;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn uuid_of(srv: &TestServer, eid: i32) -> String {
    srv.server.entity_of(eid).expect("entity").uuid.to_string()
}

fn team_name_of(srv: &TestServer, entry: &str) -> Option<String> {
    srv.server.players.scoreboard.team_of(entry).map(|(name, _)| name.to_string())
}

/// `/summon` with `Team` (`summon_from_nbt` → `Entity.load`): the stand joins the
/// existing team under its UUID.
#[test]
fn summoned_entity_joins_the_named_team_under_its_uuid() {
    let mut srv = boot();
    assert!(srv.server.players.scoreboard.add_team("red", true), "team created");
    let eid = srv.summon("minecraft:armor_stand", 0.5, 201.0, 0.5, "{Team:\"red\"}");
    assert_eq!(team_name_of(&srv, &uuid_of(&srv, eid)).as_deref(), Some("red"));
}

/// A `Team` that does not exist leaves the entity on no team and creates none
/// (`Entity`: the warning path).
#[test]
fn missing_team_leaves_the_entity_on_no_team() {
    let mut srv = boot();
    let eid = srv.summon("minecraft:armor_stand", 0.5, 201.0, 0.5, "{Team:\"ghosts\"}");
    assert!(srv.server.entity_of(eid).is_some_and(|e| !e.removed), "the entity still loads");
    assert_eq!(team_name_of(&srv, &uuid_of(&srv, eid)), None, "no team membership");
    assert!(srv.server.players.scoreboard.team("ghosts").is_none(), "no team is created");
}

/// A chunk load (`PersistentEntitySectionManager.processPendingLoads` →
/// `Entity.load`) moves an entity off the team it was on, onto the one its
/// `Team` key names. The entity keeps the UUID it was saved with.
#[test]
fn chunk_load_moves_the_entity_onto_its_saved_team() {
    let mut srv = boot();
    let uuid = "8f1c2d3e-4a5b-4c6d-8e7f-0123456789ab";
    assert!(srv.server.players.scoreboard.add_team("red", true));
    assert!(srv.server.players.scoreboard.add_team("blue", true));
    assert!(srv.server.players.scoreboard.add_member(uuid, "red"), "joined red before the load");

    let mut tag = Compound::new();
    tag.put_str("id", "minecraft:armor_stand");
    tag.put_str("UUID", uuid);
    tag.put_str("Team", "blue");
    srv.server.instantiate_entity_chunk(LevelId::OVERWORLD, ChunkPos::new(0, 0), vec![tag]);

    let loaded = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.uuid.to_string() == uuid)
        .map(|e| e.eid);
    assert!(loaded.is_some(), "the saved entity loaded under its UUID");
    assert_eq!(team_name_of(&srv, uuid).as_deref(), Some("blue"), "the Team key moves it");
    assert!(
        !srv.server.players.scoreboard.team_members("red").iter().any(|m| m == uuid),
        "it left red"
    );
}
