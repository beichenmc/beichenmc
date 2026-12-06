//! A rider is saved inside its vehicle (`Entity.saveWithoutId`'s `Passengers`, `Entity`) and never as a
//! standalone chunk entry (`Entity.save` returns false for a passenger, `Entity`). A mob that rides a boat
//! therefore stays on it across a restart that goes through the entity chunk files.
//!
//! The store indexes EVERY node of that tree, riders included, while vanilla's
//! `PersistentEntitySectionManager.knownUuids` only ever holds roots (`addEntityUuid` runs from `addEntity`,
//!  — `EntityType.loadEntityRecursive` attaches passengers without touching the manager). A stored tree can
//! therefore repeat a UUID that is live elsewhere, and the load must refuse that node exactly as it refuses a duplicate
//! root: a second copy in the store makes `EntityStore.uuids` lie on removal (either removal frees the UUID while the
//! other copy stays live), and the next load of the same file would add yet another copy.

use beichen_server::gameplay::passengers;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_nbt::{Compound, List, Tag};
use uuid::Uuid;

const ALEX: &str = "ChunkRiderAlex";

fn join(srv: &mut TestServer) -> FakeClient {
    let mut c = FakeClient::connect(srv, ALEX);
    assert!(c.joined, "{ALEX} did not reach play: {:?}", c.kicked);
    c.sync(srv, 2);
    c
}

#[test]
fn a_mob_riding_a_boat_stays_on_it_across_a_chunk_reload() {
    let dir = std::env::temp_dir().join(format!("beichen-chunk-rider-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let _c = join(&mut srv);
        let boat = srv.summon_eid("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
        let chicken = srv.summon_eid("minecraft:chicken", 0.5, 201.0, 0.5, "{}");
        assert!(passengers::mount(&mut srv.server, chicken, boat), "the chicken rides the boat");
        srv.cmd("save-all flush");
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = join(&mut srv);
        let chickens = srv.eids_of("minecraft:chicken");
        assert_eq!(chickens.len(), 1, "one chicken after the reload: the rider is not also a standalone entry");
        let boats = srv.eids_of("minecraft:oak_boat");
        assert_eq!(boats.len(), 1, "one boat after the reload");
        let chicken = srv.server.entity_of(chickens[0]).expect("the chicken is loaded");
        assert_eq!(chicken.vehicle, Some(boats[0]), "the chicken is mounted on the boat again");
        let boat = srv.server.entity_of(boats[0]).expect("the boat is loaded");
        assert!(boat.passengers.contains(&chickens[0]), "the boat lists the chicken as a rider");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// One stored root (`id` + `UUID`) whose `Passengers` list holds a single rider
/// with `rider_uuid` — the shape `save_entity_chunk` writes
/// (`Entity.saveWithoutId`'s `Passengers`).
fn boat_with_rider(root_uuid: &str, rider_uuid: Uuid) -> Compound {
    let mut rider = Compound::new();
    rider.put_str("id", "minecraft:chicken");
    rider.put_str("UUID", rider_uuid.to_string());
    let mut boat = Compound::new();
    boat.put_str("id", "minecraft:oak_boat");
    boat.put_str("UUID", root_uuid);
    boat.put_list("Passengers", List::from_vec(vec![Tag::Compound(rider)]));
    boat
}

/// A nested `Passengers` node whose UUID is already live is refused like a
/// duplicate root (`PersistentEntitySectionManager.addEntityUuid`,
/// `PersistentEntitySectionManager`): the store must keep one entity
/// per UUID, or `EntityStore.uuids` stops describing the store
/// (`EntityStore::remove` drops the key with the first copy removed).
#[test]
fn a_passenger_uuid_that_is_already_live_is_refused_like_a_root() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let chicken = srv.summon_eid("minecraft:chicken", 8.5, 201.0, 0.5, "{}");
    let live_uuid = srv.server.entity_of(chicken).expect("the chicken is live").uuid;
    let pos = ChunkPos::new(2, 2);
    // Two loads of a stored tree, each with its own vehicle: a repeated root
    // would be refused by the root check and mask the nested one.
    for root in ["8f1c2d3e-4a5b-4c6d-8e7f-000000000001", "8f1c2d3e-4a5b-4c6d-8e7f-000000000002"] {
        srv.server
            .instantiate_entity_chunk(LevelId::OVERWORLD, pos, vec![boat_with_rider(root, live_uuid)]);
    }
    let copies = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.uuid == live_uuid)
        .count();
    assert_eq!(copies, 1, "the live chicken's UUID is refused for every node of the tree, not just its root");
    srv.server.remove_entity(chicken);
    let store = &srv.server.overworld().entities;
    let live = store.iter().any(|e| !e.removed && e.uuid == live_uuid);
    assert_eq!(store.uuid_loaded(live_uuid), live, "the UUID index agrees with the store after the removal");

    // Control: a rider whose UUID is free still loads and rides its vehicle.
    let rider_uuid = Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0001);
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000003";
    let added = srv
        .server
        .instantiate_entity_chunk(LevelId::OVERWORLD, pos, vec![boat_with_rider(root, rider_uuid)]);
    assert_eq!(added, 2, "the boat and its free-uuid rider");
    let boat = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.uuid.to_string() == root)
        .map(|e| e.eid)
        .expect("the boat is in the store");
    let riders = srv.server.overworld().entities.get(boat).expect("the boat").passengers.clone();
    assert_eq!(riders.len(), 1, "the rider is attached to its vehicle");
    assert_eq!(
        srv.server.overworld().entities.get(riders[0]).map(|e| e.uuid),
        Some(rider_uuid),
        "the attached rider is the loaded one"
    );
}

fn chicken_tag(uuid: Uuid, name: &str) -> Compound {
    let mut tag = Compound::new();
    tag.put_str("id", "minecraft:chicken");
    tag.put_str("UUID", uuid.to_string());
    tag.put_str("CustomName", name);
    tag
}

fn boat_with_passengers(root_uuid: &str, passengers: Vec<Compound>) -> Compound {
    let mut boat = Compound::new();
    boat.put_str("id", "minecraft:oak_boat");
    boat.put_str("UUID", root_uuid);
    boat.put_list(
        "Passengers",
        List::from_vec(passengers.into_iter().map(Tag::Compound).collect()),
    );
    boat
}

/// `EntityType.loadEntityRecursive` builds and attaches every passenger before
/// the level insert (`EntityType`), and
/// `ServerLevelAccessor.addFreshEntityWithPassengers` adds each one separately
/// . `addEntityUuid` refuses the duplicate insert
/// (`PersistentEntitySectionManager`), but the refused passenger is
/// still attached to its vehicle and `Entity.saveWithoutId` writes it back
/// inside `Passengers` (`Entity`). The live store must not hold a
/// second copy of the UUID, while the vehicle must retain the refused subtree's
/// original NBT in its original seat order.
#[test]
fn a_refused_passenger_subtree_survives_save_and_reload_in_its_original_order() {
    let dir = std::env::temp_dir().join(format!("beichen-raw-rider-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000010";
    let live_uuid = Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0010);
    let rider_uuid = Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0011);
    let nested_uuid = Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0012);
    let mut first = chicken_tag(live_uuid, "refused-first");
    first.put_list(
        "Passengers",
        List::from_vec(vec![Tag::Compound(chicken_tag(nested_uuid, "nested-refused"))]),
    );
    let last = chicken_tag(live_uuid, "refused-last");
    let expected = vec![first.clone(), chicken_tag(rider_uuid, "live-middle"), last.clone()];
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let _c = join(&mut srv);
        let out = srv.cmd(&format!(
            "summon minecraft:chicken 0.5 201.0 0.5 {{UUID:\"{live_uuid}\"}}"
        ));
        assert!(out.contains("Summoned"), "live chicken summon failed: {out}");
        let added = srv.server.instantiate_entity_chunk(
            LevelId::OVERWORLD,
            ChunkPos::new(0, 0),
            vec![boat_with_passengers(root, expected.clone())],
        );
        assert_eq!(added, 2, "only the boat and the free-UUID middle rider are live");
        assert_eq!(
            srv.server
                .overworld()
                .entities
                .iter()
                .filter(|e| !e.removed && e.uuid == nested_uuid)
                .count(),
            0,
            "the refused rider's nested subtree stays out of the live store"
        );
        srv.cmd("save-all flush");
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = join(&mut srv);
        let boat = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| e.uuid.to_string() == root)
            .map(|e| e.eid)
            .expect("the boat reloads");
        let store = &srv.server.overworld().entities;
        let saved = beichen_player::entity::nbt::entity_tree_to_nbt(
            store.get(boat).expect("the boat"),
            &|id| store.get(id),
        );
        let passengers = saved.get_list("Passengers").expect("Passengers survives the reload");
        assert_eq!(passengers.len(), 3, "both refused riders keep their original seats");
        assert_eq!(
            passengers.get_compound(0),
            Some(&first),
            "the first refused subtree is byte-for-byte the original NBT"
        );
        assert_eq!(
            passengers.get_compound(2),
            Some(&last),
            "the last refused rider is byte-for-byte the original NBT"
        );
        assert_eq!(
            store.iter().filter(|e| !e.removed && e.uuid == live_uuid).count(),
            1,
            "one live copy of the repeated UUID after the reload"
        );
        assert_eq!(
            store.iter().filter(|e| !e.removed && e.uuid == rider_uuid).count(),
            1,
            "the free-UUID middle rider reloads"
        );
        assert_eq!(
            store.iter().filter(|e| !e.removed && e.uuid == nested_uuid).count(),
            0,
            "the raw nested subtree does not become live on reload"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `ServerLevel.tryAddFreshEntityWithPassengers` checks the whole tree before
/// inserting anything (`ServerLevel`), so `/summon` with a live
/// root UUID fails with `commands.summon.failed.uuid`
/// (`SummonCommand`) and leaves the store untouched.
#[test]
fn summon_with_a_live_root_uuid_fails_without_changing_the_store() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let chicken = srv.summon_eid("minecraft:chicken", 0.5, 201.0, 0.5, "{}");
    let uuid = srv.server.entity_of(chicken).expect("the chicken is live").uuid;
    let before = srv.server.overworld().entities.len();
    let out = srv.cmd(&format!(
        "summon minecraft:chicken 2.5 201.0 2.5 {{UUID:\"{uuid}\"}}"
    ));
    assert!(
        out.contains("Unable to summon entity due to duplicate UUIDs"),
        "vanilla's duplicate-UUID error: {out}"
    );
    assert_eq!(srv.server.overworld().entities.len(), before, "the refused summon inserts nothing");
    assert_eq!(
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.uuid == uuid)
            .count(),
        1,
        "the original entity is the only copy"
    );
}

/// The same whole-tree preflight covers a duplicate passenger: `/summon` must
/// not insert the fresh vehicle and then discover its rider's UUID is live.
#[test]
fn summon_with_a_live_passenger_uuid_is_atomic() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let chicken = srv.summon_eid("minecraft:chicken", 0.5, 201.0, 0.5, "{}");
    let uuid = srv.server.entity_of(chicken).expect("the chicken is live").uuid;
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000011";
    let before = srv.server.overworld().entities.len();
    let out = srv.cmd(&format!(
        "summon minecraft:oak_boat 2.5 201.0 2.5 {{UUID:\"{root}\",Passengers:[{{id:\"minecraft:chicken\",UUID:\"{uuid}\"}}]}}"
    ));
    assert!(
        out.contains("Unable to summon entity due to duplicate UUIDs"),
        "vanilla's whole-tree duplicate-UUID error: {out}"
    );
    assert_eq!(srv.server.overworld().entities.len(), before, "no partial vehicle/rider insert");
    assert!(
        srv.server
            .overworld()
            .entities
            .iter()
            .all(|e| e.uuid.to_string() != root),
        "the fresh vehicle was not inserted"
    );
}

/// The online player's UUID, as `ServerLevel.addPlayer` registers it in the level's `knownUuids`.
fn player_uuid(srv: &TestServer) -> Uuid {
    srv.player(ALEX).identity.uuid
}

/// `ServerLevel.tryAddFreshEntityWithPassengers` refuses a tree holding any UUID the level's entity manager knows
/// (`ServerLevel`), and `knownUuids` holds the level's players too (`ServerLevel.addPlayer` →
/// `entityManager.addNewEntity`, `PersistentEntitySectionManager`): `/summon` with an online player's UUID
/// fails with `commands.summon.failed.uuid` and inserts nothing.
#[test]
fn summon_with_an_online_players_uuid_as_root_fails_without_changing_the_store() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = join(&mut srv);
    let uuid = player_uuid(&srv);
    let before = srv.server.overworld().entities.len();
    let out = srv.cmd(&format!("summon minecraft:chicken 2.5 201.0 2.5 {{UUID:\"{uuid}\"}}"));
    assert!(out.contains("Unable to summon entity due to duplicate UUIDs"), "vanilla's duplicate-UUID error: {out}");
    assert_eq!(srv.server.overworld().entities.len(), before, "the refused summon inserts nothing");
    assert!(
        srv.server.overworld().entities.iter().all(|e| e.uuid != uuid),
        "no entity took the player's UUID"
    );
}

/// The same preflight covers every node of the tree: a passenger carrying the player's UUID refuses the whole summon.
#[test]
fn summon_with_an_online_players_uuid_as_passenger_is_atomic() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = join(&mut srv);
    let uuid = player_uuid(&srv);
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000021";
    let before = srv.server.overworld().entities.len();
    let out = srv.cmd(&format!(
        "summon minecraft:oak_boat 2.5 201.0 2.5 {{UUID:\"{root}\",Passengers:[{{id:\"minecraft:chicken\",UUID:\"{uuid}\"}}]}}"
    ));
    assert!(out.contains("Unable to summon entity due to duplicate UUIDs"), "whole-tree duplicate-UUID error: {out}");
    assert_eq!(srv.server.overworld().entities.len(), before, "no partial vehicle/rider insert");
    assert!(srv.server.overworld().entities.iter().all(|e| e.uuid.to_string() != root), "the fresh vehicle was not inserted");
}

/// `knownUuids` is per level (`PersistentEntitySectionManager` belongs to one `ServerLevel`): a player in the
/// overworld does not make the nether refuse the UUID.
#[test]
fn an_online_players_uuid_is_only_known_to_the_players_own_level() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = join(&mut srv);
    let uuid = player_uuid(&srv);
    let out = srv.cmd(&format!(
        "execute in minecraft:the_nether run summon minecraft:chicken 2.5 201.0 2.5 {{UUID:\"{uuid}\"}}"
    ));
    assert!(out.contains("Summoned"), "another level does not know the player's UUID: {out}");
}

/// `PersistentEntitySectionManager.addEntity` runs the same `knownUuids` check for an entity loaded from the entity
/// chunk file, so a stored entity carrying an online player's UUID is refused like any live duplicate, and
/// so is a stored passenger (which stays attached as raw NBT, as for any refused passenger).
#[test]
fn a_stored_entity_with_an_online_players_uuid_is_refused_on_chunk_load() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = join(&mut srv);
    let uuid = player_uuid(&srv);
    let pos = ChunkPos::new(2, 2);
    let added = srv.server.instantiate_entity_chunk(LevelId::OVERWORLD, pos, vec![chicken_tag(uuid, "root")]);
    assert_eq!(added, 0, "a root carrying the player's UUID is refused");
    let added = srv.server.instantiate_entity_chunk(
        LevelId::OVERWORLD,
        pos,
        vec![boat_with_rider("8f1c2d3e-4a5b-4c6d-8e7f-000000000022", uuid)],
    );
    assert_eq!(added, 1, "only the boat loads; its rider with the player's UUID is refused");
    assert!(srv.server.overworld().entities.iter().all(|e| e.uuid != uuid), "no entity took the player's UUID");
}

/// A boat loaded with one refused rider (a live duplicate UUID, kept as raw NBT) and one free rider.
fn load_boat_with_a_refused_rider(srv: &mut TestServer, root: &str) -> (i32, Uuid, Uuid) {
    let live = srv.summon_eid("minecraft:chicken", 8.5, 201.0, 0.5, "{}");
    let live_uuid = srv.server.entity_of(live).expect("the chicken is live").uuid;
    let free_uuid = Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0030);
    let added = srv.server.instantiate_entity_chunk(
        LevelId::OVERWORLD,
        ChunkPos::new(0, 0),
        vec![boat_with_passengers(root, vec![chicken_tag(live_uuid, "refused"), chicken_tag(free_uuid, "free")])],
    );
    assert_eq!(added, 2, "the boat and its free rider load; the duplicate rider is refused");
    let boat = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.uuid.to_string() == root)
        .map(|e| e.eid)
        .expect("the boat is in the store");
    (boat, live_uuid, free_uuid)
}

fn saved_passenger_count(srv: &TestServer, boat: i32) -> usize {
    let store = &srv.server.overworld().entities;
    let saved = beichen_player::entity::nbt::entity_tree_to_nbt(store.get(boat).expect("the boat"), &|id| store.get(id));
    saved.get_list("Passengers").map_or(0, |l| l.len())
}

/// `Entity.ejectPassengers` (`Entity`) stops every rider riding, the refused one included (vanilla keeps it
/// in `getPassengers()`), so the next `saveWithoutId` (`Entity`) no longer lists it.
#[test]
fn ejecting_a_vehicles_passengers_drops_its_refused_rider_from_the_save() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let (boat, _live, _free) = load_boat_with_a_refused_rider(&mut srv, "8f1c2d3e-4a5b-4c6d-8e7f-000000000031");
    assert_eq!(saved_passenger_count(&srv, boat), 2, "control: both riders are written before the eject");
    passengers::eject_passengers(&mut srv.server, boat);
    assert_eq!(saved_passenger_count(&srv, boat), 0, "the ejected vehicle saves no Passengers, refused rider included");
}

/// Moves `boat` (with its live riders) to the nether through the real `CROSS_LEVEL` flush.
fn move_boat_to_the_nether(srv: &mut TestServer, boat: i32) -> LevelId {
    let nether = LevelId(1);
    let riders = srv
        .server
        .overworld()
        .entities
        .get(boat)
        .expect("the boat")
        .passengers
        .iter()
        .map(|&eid| beichen_server::level::CrossLevelRider {
            eid,
            pos: mc_data::math::Vec3::new(0.5, 201.0, 0.5),
            yaw: 0.0,
            pitch: 0.0,
        })
        .collect();
    srv.server.effects.cross_level.push(beichen_server::level::CrossLevelOp::MoveEntity {
        eid: boat,
        from: LevelId::OVERWORLD,
        to: nether,
        pos: mc_data::math::Vec3::new(0.5, 201.0, 0.5),
        vel: mc_data::math::Vec3::default(),
        rot: None,
        stop_riding: true,
        riders,
        ticket: None,
        place_ticket: false,
    });
    srv.tick();
    nether
}

/// `Entity.teleportCrossDimension` snapshots `getPassengers()`, ejects, and teleports EVERY snapshot entry, then
/// `startRiding`s them on the new entity (`Entity`). A rider refused at load is in `getPassengers()`
/// (`EntityType.loadPassengersRecursive` attached it, `EntityType`), and the destination's `knownUuids` does
/// not hold its UUID, so it is re-created live in the nether, mounted on the moved boat, and saved with it.
#[test]
fn a_vehicle_changing_dimension_carries_its_refused_rider_live() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000032";
    let (boat, live_uuid, free_uuid) = load_boat_with_a_refused_rider(&mut srv, root);
    let nether = move_boat_to_the_nether(&mut srv, boat);
    let store = &srv.server.level(nether).entities;
    let moved = store.iter().find(|e| e.uuid.to_string() == root).expect("the boat reached the nether");
    let refused = store
        .iter()
        .find(|e| e.uuid == live_uuid)
        .expect("the refused rider was re-created in the nether, not lost");
    assert_eq!(refused.vehicle, Some(moved.eid), "the refused rider is mounted on the moved boat");
    assert!(moved.passengers.contains(&refused.eid));
    let free = store.iter().find(|e| e.uuid == free_uuid).expect("the free rider moved too");
    assert_eq!(free.vehicle, Some(moved.eid), "the free rider is mounted on the moved boat");
    let saved = beichen_player::entity::nbt::entity_tree_to_nbt(moved, &|id| store.get(id));
    assert_eq!(saved.get_list("Passengers").map(|l| l.len()), Some(2), "both riders are saved with the boat");
    // The overworld keeps its own live chicken with that UUID; the nether copy is a different level's entity.
    assert_eq!(
        srv.server.overworld().entities.iter().filter(|e| !e.removed && e.uuid == live_uuid).count(),
        1,
        "the overworld chicken is untouched"
    );
}

/// When the destination's `knownUuids` already holds the refused rider's UUID (`addDuringTeleport` refuses it there
/// too), the rider is not duplicated: its raw NBT stays on the moved vehicle and is saved with it, never lost.
#[test]
fn a_refused_rider_whose_uuid_is_taken_in_the_destination_stays_raw_on_the_moved_vehicle() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000033";
    let (boat, live_uuid, _free) = load_boat_with_a_refused_rider(&mut srv, root);
    let out = srv.cmd(&format!(
        "execute in minecraft:the_nether run summon minecraft:chicken 4.5 201.0 4.5 {{UUID:\"{live_uuid}\"}}"
    ));
    assert!(out.contains("Summoned"), "{out}");
    let nether = move_boat_to_the_nether(&mut srv, boat);
    let store = &srv.server.level(nether).entities;
    assert_eq!(store.iter().filter(|e| !e.removed && e.uuid == live_uuid).count(), 1, "one live copy per UUID in the nether");
    let moved = store.iter().find(|e| e.uuid.to_string() == root).expect("the boat reached the nether");
    let saved = beichen_player::entity::nbt::entity_tree_to_nbt(moved, &|id| store.get(id));
    let names: Vec<_> = saved
        .get_list("Passengers")
        .expect("Passengers")
        .iter()
        .filter_map(|t| match t {
            Tag::Compound(c) => c.get_str("CustomName").map(str::to_string),
            _ => None,
        })
        .collect();
    assert!(names.iter().any(|n| n == "refused"), "the refused rider's raw NBT travels with the boat: {names:?}");
}

/// Queues a `MoveEntity` for `vehicle` and its live riders exactly as `Server::entity_change_dimension` builds it
/// (`calculatePassengerTransition`, `Entity`: offset kept, rotation shifted by the transition's delta)
/// and runs one tick.
fn queue_vehicle_move(
    srv: &mut TestServer,
    vehicle: i32,
    from: LevelId,
    to: LevelId,
    dest: mc_data::math::Vec3,
    rot: (f32, f32),
    place_ticket: bool,
) {
    let store = &srv.server.level(from).entities;
    let v = store.get(vehicle).expect("the vehicle");
    let (vy, vx, vpos) = (v.y_rot, v.x_rot, v.feet_pos());
    let riders = v
        .passengers
        .iter()
        .map(|&eid| {
            let r = store.get(eid).expect("a live rider");
            beichen_server::level::CrossLevelRider {
                eid,
                pos: mc_data::math::Vec3::new(dest.x + (r.feet_pos().x - vpos.x), dest.y + (r.feet_pos().y - vpos.y), dest.z + (r.feet_pos().z - vpos.z)),
                yaw: r.y_rot + (rot.0 - vy),
                pitch: r.x_rot + (rot.1 - vx),
            }
        })
        .collect();
    srv.server.effects.cross_level.push(beichen_server::level::CrossLevelOp::MoveEntity {
        eid: vehicle,
        from,
        to,
        pos: dest,
        vel: mc_data::math::Vec3::default(),
        rot: Some(rot),
        stop_riding: true,
        riders,
        ticket: None,
        place_ticket,
    });
    srv.tick();
}

/// [`queue_vehicle_move`] without a portal ticket; returns the vehicle's new eid in `to`.
fn move_vehicle(srv: &mut TestServer, vehicle: i32, from: LevelId, to: LevelId, dest: mc_data::math::Vec3, rot: (f32, f32)) -> i32 {
    let uuid = srv.server.level(from).entities.get(vehicle).expect("the vehicle").uuid;
    queue_vehicle_move(srv, vehicle, from, to, dest, rot, false);
    srv.server.level(to).entities.iter().find(|e| e.uuid == uuid).expect("the vehicle reached the destination").eid
}

fn with_pos_and_rotation(mut tag: Compound, pos: [f64; 3], rot: [f32; 2]) -> Compound {
    tag.insert("Pos", Tag::List(List::from_vec(pos.iter().map(|&v| Tag::Double(v)).collect())));
    tag.insert("Rotation", Tag::List(List::from_vec(rot.iter().map(|&v| Tag::Float(v)).collect())));
    tag
}

/// `Entity.calculatePassengerTransition` (`Entity`) applies to every entry of `oldPassengers`, the
/// refused rider included, and `teleportSetPosition` writes the result before the rider is re-added
/// (`Entity`): after a rotating transition the re-created refused rider sits at the new vehicle's
/// seat, not at the coordinates it was loaded with, and its yaw/pitch took the same delta as the live rider's.
#[test]
fn a_refused_rider_changing_dimension_takes_the_seat_and_the_rotation_delta() {
    for vehicle_id in ["minecraft:minecart", "minecraft:horse"] {
        let mut srv = TestServer::with_profile("vanilla").expect("boot");
        srv.setup_platform();
        let live = srv.summon_eid("minecraft:chicken", 8.5, 201.0, 0.5, "{}");
        let live_uuid = srv.server.entity_of(live).expect("the chicken is live").uuid;
        let free_uuid = Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0040);
        let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000041";
        let mut vehicle = boat_with_passengers(
            root,
            vec![
                with_pos_and_rotation(chicken_tag(live_uuid, "refused"), [100.5, 201.0, 100.5], [30.0, 5.0]),
                with_pos_and_rotation(chicken_tag(free_uuid, "free"), [100.5, 201.0, 100.5], [30.0, 5.0]),
            ],
        );
        vehicle.put_str("id", vehicle_id);
        let vehicle = with_pos_and_rotation(vehicle, [0.5, 201.0, 0.5], [50.0, 0.0]);
        let added = srv.server.instantiate_entity_chunk(LevelId::OVERWORLD, ChunkPos::new(0, 0), vec![vehicle]);
        assert_eq!(added, 2, "{vehicle_id}: the vehicle and the free rider load, the duplicate is refused");
        let eid = srv.server.overworld().entities.iter().find(|e| e.uuid.to_string() == root).expect("vehicle").eid;
        let dest = mc_data::math::Vec3::new(40.5, 201.0, 40.5);
        let new_eid = move_vehicle(&mut srv, eid, LevelId::OVERWORLD, LevelId(1), dest, (120.0, 10.0));
        let store = &srv.server.level(LevelId(1)).entities;
        let moved = store.get(new_eid).expect("moved vehicle");
        let refused = store.iter().find(|e| e.uuid == live_uuid).expect("the refused rider was re-created");
        let free = store.iter().find(|e| e.uuid == free_uuid).expect("the free rider moved");
        assert_eq!(refused.vehicle, Some(new_eid), "{vehicle_id}: mounted");
        assert_eq!((free.y_rot, free.x_rot), (100.0, 15.0), "{vehicle_id}: the live rider took the rotation delta");
        assert_eq!(
            (refused.y_rot, refused.x_rot),
            (free.y_rot, free.x_rot),
            "{vehicle_id}: the refused rider took the same rotation delta, not its stale 30/5"
        );
        let (rp, vp) = (refused.feet_pos(), moved.feet_pos());
        assert!(
            (rp.x - vp.x).abs() < 1e-6 && (rp.z - vp.z).abs() < 1e-6 && rp.y >= vp.y,
            "{vehicle_id}: the refused rider is at the vehicle's seat {vp:?}, not at its loaded coordinates: {rp:?}"
        );
        if vehicle_id == "minecraft:minecart" {
            // `EntityTypes.MINECART` `passengerAttachments(0.1875F)` (`EntityTypes`).
            let seat_y = vp.y + 0.1875;
            assert!((rp.y - seat_y).abs() < 1e-6, "the minecart seat is 0.1875 above its feet: {rp:?} vs {seat_y}");
        }
    }
}

/// `addDuringTeleport` → `addEntity` refuses a UUID the destination already holds (`PersistentEntitySectionManager`),
/// and the passenger stays attached to the new vehicle (`Entity`): a refused rider whose live copy rides
/// back into its origin level is kept as raw NBT on the vehicle, never as a second live entity with the same UUID.
#[test]
fn a_refused_riders_live_copy_riding_back_to_its_origin_level_is_kept_raw() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000051";
    let (boat, live_uuid, free_uuid) = load_boat_with_a_refused_rider(&mut srv, root);
    let nether = LevelId(1);
    let dest = mc_data::math::Vec3::new(0.5, 201.0, 0.5);
    let in_nether = move_vehicle(&mut srv, boat, LevelId::OVERWORLD, nether, dest, (0.0, 0.0));
    assert!(
        srv.server.level(nether).entities.iter().any(|e| e.uuid == live_uuid),
        "control: the refused rider went live in the nether"
    );
    let back = move_vehicle(&mut srv, in_nether, nether, LevelId::OVERWORLD, dest, (0.0, 0.0));
    let overworld = &srv.server.overworld().entities;
    let copies: Vec<_> = overworld.iter().filter(|e| !e.removed && e.uuid == live_uuid).collect();
    assert_eq!(copies.len(), 1, "one live entity per UUID in the origin level");
    assert_ne!(copies[0].vehicle, Some(back), "the surviving copy is the original chicken, not the rider");
    assert!(
        srv.server.level(nether).entities.iter().all(|e| e.uuid != live_uuid && e.uuid != free_uuid),
        "nothing is left behind in the nether"
    );
    let boat = overworld.get(back).expect("the boat is back");
    let saved = beichen_player::entity::nbt::entity_tree_to_nbt(boat, &|id| overworld.get(id));
    let names: Vec<_> = saved
        .get_list("Passengers")
        .expect("Passengers")
        .iter()
        .filter_map(|t| match t {
            Tag::Compound(c) => c.get_str("CustomName").map(str::to_string),
            _ => None,
        })
        .collect();
    assert!(names.iter().any(|n| n == "refused"), "the refused rider's NBT stays on the boat: {names:?}");
    assert!(names.iter().any(|n| n == "free"), "the free rider came back live: {names:?}");
    // The UUID set stays correct after the original is removed: the freed UUID is not still claimed by a lost copy.
    srv.server.remove_entity(copies[0].eid);
    let overworld = &srv.server.overworld().entities;
    let held = overworld.iter().any(|e| !e.removed && e.uuid == live_uuid);
    assert_eq!(overworld.uuid_loaded(live_uuid), held, "the UUID index agrees with the store after the removal");
    assert!(!held, "no second copy of the UUID was left behind");
}

/// `calculatePassengerTransition` runs at every level of the tree `teleportCrossDimension` re-creates
/// (`Entity`): the refused rider's OWN rider takes the parent's new position and rotation plus
/// its old offset and delta, and each level sits at its seat, not at the coordinates and yaw it was stored with.
#[test]
fn the_riders_of_a_refused_rider_take_the_transition_too() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let live = srv.summon_eid("minecraft:chicken", 8.5, 201.0, 0.5, "{}");
    let live_uuid = srv.server.entity_of(live).expect("the chicken is live").uuid;
    let nested_uuid = Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0070);
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000071";
    let mut refused = with_pos_and_rotation(chicken_tag(live_uuid, "refused"), [100.5, 201.0, 100.5], [30.0, 5.0]);
    refused.put_list(
        "Passengers",
        List::from_vec(vec![Tag::Compound(with_pos_and_rotation(
            chicken_tag(nested_uuid, "nested"),
            [100.5, 201.5, 100.5],
            [20.0, 0.0],
        ))]),
    );
    let mut vehicle = boat_with_passengers(root, vec![refused]);
    vehicle.put_str("id", "minecraft:minecart");
    let vehicle = with_pos_and_rotation(vehicle, [0.5, 201.0, 0.5], [50.0, 0.0]);
    let added = srv.server.instantiate_entity_chunk(LevelId::OVERWORLD, ChunkPos::new(0, 0), vec![vehicle]);
    assert_eq!(added, 1, "only the minecart loads; the refused rider and its rider stay raw");
    let eid = srv.server.overworld().entities.iter().find(|e| e.uuid.to_string() == root).expect("vehicle").eid;
    let dest = mc_data::math::Vec3::new(40.5, 201.0, 40.5);
    let new_eid = move_vehicle(&mut srv, eid, LevelId::OVERWORLD, LevelId(1), dest, (120.0, 10.0));
    let store = &srv.server.level(LevelId(1)).entities;
    let parent = store.iter().find(|e| e.uuid == live_uuid).expect("the refused rider was re-created");
    let child = store.iter().find(|e| e.uuid == nested_uuid).expect("its rider was re-created with it");
    assert_eq!(parent.vehicle, Some(new_eid));
    assert_eq!(child.vehicle, Some(parent.eid), "the nested rider rides the refused rider");
    assert_eq!((parent.y_rot, parent.x_rot), (100.0, 15.0), "the refused rider took the vehicle's delta");
    assert_eq!(
        (child.y_rot, child.x_rot),
        (90.0, 10.0),
        "the nested rider took its parent's new rotation plus its own old delta (20-30, 0-5), not its stored 20/0"
    );
    let (pp, cp) = (parent.feet_pos(), child.feet_pos());
    assert!(
        (pp.x - 40.5).abs() < 1e-6 && (pp.z - 40.5).abs() < 1e-6,
        "the refused rider is at the minecart's seat: {pp:?}"
    );
    assert!(
        (cp.x - pp.x).abs() < 1.0 && (cp.z - pp.z).abs() < 1.0 && cp.y > pp.y,
        "the nested rider sits on the refused rider, not at its stored coordinates: {cp:?} vs {pp:?}"
    );
}

/// `Entity.teleportCrossDimension` ignores the result of `addDuringTeleport(newEntity)` (`Entity`), so a
/// vehicle whose UUID the destination already holds is discarded, but `resetEmptyTime` and the post-teleport transition
/// (the portal ticket) still run, and every old passenger was teleported regardless: the
/// riders that were NBT-only arrive in the destination on their own when their UUID is free there.
#[test]
fn a_vehicle_refused_in_the_destination_still_places_the_portal_ticket_and_its_riders_arrive() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000081";
    let (boat, live_uuid, free_uuid) = load_boat_with_a_refused_rider(&mut srv, root);
    let nether = LevelId(1);
    let out = srv.cmd(&format!(
        "execute in minecraft:the_nether run summon minecraft:oak_boat 4.5 201.0 4.5 {{UUID:\"{root}\"}}"
    ));
    assert!(out.contains("Summoned"), "{out}");
    let tickets = srv.server.level(nether).world.portal_tickets().len();
    queue_vehicle_move(&mut srv, boat, LevelId::OVERWORLD, nether, mc_data::math::Vec3::new(40.5, 201.0, 40.5), (0.0, 0.0), true);
    assert_eq!(
        srv.server.level(nether).world.portal_tickets().len(),
        tickets + 1,
        "the refused add still runs `postTeleportTransition`: the portal ticket goes down"
    );
    let store = &srv.server.level(nether).entities;
    let boats: Vec<_> = store.iter().filter(|e| e.uuid.to_string() == root).collect();
    assert_eq!(boats.len(), 1, "one boat with that UUID in the nether: the one that was already there");
    assert!(boats[0].passengers.is_empty(), "the refused boat was discarded, not merged into the resident one");
    let refused = store.iter().find(|e| e.uuid == live_uuid).expect("the NBT-only rider arrived on its own");
    assert_eq!(refused.vehicle, None, "it is not mounted: its vehicle did not arrive");
    assert!((refused.feet_pos().x - 40.5).abs() < 20.0, "it arrived at the destination, not at its overworld position");
    assert!(store.iter().any(|e| e.uuid == free_uuid), "the live rider moved with it");
    assert!(
        srv.server.overworld().entities.iter().all(|e| e.uuid.to_string() != root),
        "the old boat left the overworld"
    );
}

/// A passenger whose UUID the destination holds too is refused by `addDuringTeleport` as well, so only that one is lost
/// (`PersistentEntitySectionManager`), with one live copy of the UUID left in the nether.
#[test]
fn a_rider_of_a_refused_vehicle_is_dropped_only_when_its_uuid_is_taken_in_the_destination_too() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let root = "8f1c2d3e-4a5b-4c6d-8e7f-000000000082";
    let (boat, live_uuid, _free) = load_boat_with_a_refused_rider(&mut srv, root);
    let nether = LevelId(1);
    for cmd in [
        format!("execute in minecraft:the_nether run summon minecraft:oak_boat 4.5 201.0 4.5 {{UUID:\"{root}\"}}"),
        format!("execute in minecraft:the_nether run summon minecraft:chicken 6.5 201.0 6.5 {{UUID:\"{live_uuid}\"}}"),
    ] {
        let out = srv.cmd(&cmd);
        assert!(out.contains("Summoned"), "{out}");
    }
    queue_vehicle_move(&mut srv, boat, LevelId::OVERWORLD, nether, mc_data::math::Vec3::new(40.5, 201.0, 40.5), (0.0, 0.0), true);
    let store = &srv.server.level(nether).entities;
    let copies: Vec<_> = store.iter().filter(|e| !e.removed && e.uuid == live_uuid).collect();
    assert_eq!(copies.len(), 1, "one live entity per UUID: the resident chicken");
    assert!((copies[0].feet_pos().x - 6.5).abs() < 1e-6, "the survivor is the resident chicken, not the arrival");
    assert_eq!(store.uuid_loaded(live_uuid), true);
}
