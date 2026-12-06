//! The player's references to other entities and the state the port now saves for them, across a restart:
//! - `RootVehicle` (`ServerPlayer.saveParentVehicle` / `loadAndSpawnParentVehicle`, `ServerPlayer`): a player
//!   who logs out mounted rejoins mounted on the same boat.
//! - `ender_pearls` (`ServerPlayer.saveEnderPearls` / `loadAndSpawnEnderPearl`, `ServerPlayer`): an owned pearl
//!   is kept once (the chunk's copy and the player's copy share a UUID) and stays linked to the player.
//! - `previousPlayerGameType` (`ServerPlayer.storeGameTypes`, `ServerPlayer`).
//! - `spawn_extra_particles_on_fall` (`ServerPlayer`).

use beichen_server::entity::store::{EntData, EntityKind};
use beichen_server::gameplay::{passengers, projectiles};
use beichen_testkit::{FakeClient, TestServer};
use mc_nbt::Compound;

const ALEX: &str = "MountAlex";

fn saved_root(dir: &std::path::Path) -> Compound {
    beichen_world::playerdata::read_player_data(dir, &beichen_net::offline_uuid(ALEX)).root
}

fn join(srv: &mut TestServer) -> FakeClient {
    let mut c = FakeClient::connect(srv, ALEX);
    srv.player_mut(ALEX).op_level = 4;
    c.sync(srv, 2);
    c
}

/// A player who logs out mounted rejoins mounted on the same boat (`RootVehicle`).
#[test]
fn a_mounted_player_rejoins_on_the_same_boat() {
    let dir = std::env::temp_dir().join(format!("beichen-mount-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let boat_uuid;
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let c = join(&mut srv);
        srv.tp(ALEX, 0.5, 201.0, 0.5);
        let pid = srv.eid(ALEX);
        let boat = srv.summon_eid("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
        assert!(passengers::mount(&mut srv.server, pid, boat), "the player mounts the boat");
        boat_uuid = srv.server.entity_of(boat).expect("boat").uuid;
        srv.cmd("save-all flush");
        let root = saved_root(&dir);
        let rv = root.get_compound("RootVehicle").expect("RootVehicle is saved for a mounted player");
        let attach = beichen_player::entity::nbt::read_uuid(rv.get("Attach")).expect("Attach uuid");
        assert_eq!(attach, boat_uuid, "Attach names the boat");
        assert!(rv.get_compound("Entity").is_some(), "the boat's data is saved with the player");
        drop(c);
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = FakeClient::connect(&mut srv, ALEX);
        srv.player_mut(ALEX).op_level = 4;
        let vehicle = srv.player(ALEX).vehicle.expect("the player rejoins mounted");
        let boat = srv.server.entity_of(vehicle).expect("the mounted vehicle exists");
        assert!(matches!(boat.data, EntData::Boat(..)), "the vehicle is a boat");
        assert_eq!(boat.uuid, boat_uuid, "the same boat, by UUID");
        let boats = srv.server.overworld().entities.iter().filter(|e| matches!(e.data, EntData::Boat(..))).count();
        assert_eq!(boats, 1, "the chunk's copy and the player's copy are one boat");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An owned pearl is saved with the player, comes back once, and is linked to the rejoined player (`ender_pearls`).
#[test]
fn an_owned_ender_pearl_comes_back_linked_to_the_player() {
    let dir = std::env::temp_dir().join(format!("beichen-pearl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = join(&mut srv);
        srv.tp(ALEX, 0.5, 201.0, 0.5);
        srv.give(ALEX, "ender_pearl", 1);
        c.hold(&mut srv, "ender_pearl");
        let eid = srv.eid(ALEX);
        let stack = {
            let p = srv.player_mut(ALEX);
            p.y_rot = 0.0;
            p.x_rot = 0.0;
            p.inventory.slots[36 + p.inventory.selected as usize].0.clone().expect("pearl in hand")
        };
        assert!(projectiles::instant_throw(&mut srv.server, eid, 0, &stack), "the pearl is thrown");
        // The player quits with the pearl in flight: `PlayerList.remove` saves the pearl with the player (`ender_pearls`) first,
        // then removes it from the world (`remove_player`). A flush after the quit writes the chunk without it, so the player file
        // is the one copy. The quit's four ticks cannot land the pearl (it lands about 13 ticks after the throw).
        // A flush before the quit would keep a second copy in the chunk file: a pearl from the chunk, in flight, is then adopted
        // by the restored player (`existing_by_uuid`), and if it lands between the join and the check the test sees no pearl.
        c.quit(&mut srv);
        srv.cmd("save-all flush");
        let root = saved_root(&dir);
        let Some(list) = root.get_list("ender_pearls") else { panic!("ender_pearls is saved") };
        assert_eq!(list.len(), 1, "one owned pearl is saved");
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = FakeClient::connect(&mut srv, ALEX);
        srv.player_mut(ALEX).op_level = 4;
        let eid = srv.eid(ALEX);
        let pearls: Vec<_> = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| matches!(e.data, EntData::Throwable { kind: beichen_server::entity::store::ThrowableKind::EnderPearl, .. }))
            .collect();
        assert_eq!(pearls.len(), 1, "the pearl is kept once");
        match pearls[0].data {
            EntData::Throwable { owner, .. } => assert_eq!(owner, Some(eid), "the pearl's owner is the rejoined player"),
            _ => unreachable!(),
        }
        assert_eq!(pearls[0].kind, EntityKind::EnderPearl);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `previousPlayerGameType` is set by a gamemode change and survives a restart (`ServerPlayer.storeGameTypes`).
#[test]
fn the_previous_game_type_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("beichen-prevgm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = join(&mut srv);
        srv.cmd(&format!("gamemode creative {ALEX}"));
        c.sync(&mut srv, 2);
        assert_eq!(srv.player(ALEX).previous_gamemode, Some(0), "survival is the previous mode");
        srv.cmd("save-all flush");
        assert_eq!(saved_root(&dir).get_int("previousPlayerGameType"), Some(0), "previousPlayerGameType is saved");
        drop(c);
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = FakeClient::connect(&mut srv, ALEX);
        let p = srv.player(ALEX);
        assert_eq!(p.gamemode, 1, "creative is restored");
        assert_eq!(p.previous_gamemode, Some(0), "the previous mode is restored");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pending `spawn_extra_particles_on_fall` (set by a mace smash on a grounded victim, `MaceItem`) survives a
/// restart until the next landing sends its particles (`ServerPlayer`).
#[test]
fn the_spawn_extra_particles_flag_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("beichen-spawnpart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = join(&mut srv);
        srv.player_mut(ALEX).spawn_extra_particles_on_fall = true;
        c.sync(&mut srv, 1);
        srv.cmd("save-all flush");
        assert_eq!(saved_root(&dir).get_bool("spawn_extra_particles_on_fall"), Some(true), "the flag is saved");
        drop(c);
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = FakeClient::connect(&mut srv, ALEX);
        assert!(srv.player(ALEX).spawn_extra_particles_on_fall, "the flag is restored");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rider on the player's boat rejoins on it too. The boat's `Passengers` are saved with `RootVehicle` (vanilla
/// `Entity.saveWithoutId`, `Entity`) and mounted again on join, with no second copy of the chicken; the
/// player is not in the list (`saveAsPassenger` needs an encode id).
#[test]
fn a_rider_on_the_players_boat_rejoins_on_it() {
    let dir = std::env::temp_dir().join(format!("beichen-mount-riders-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let boat_uuid;
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let _c = join(&mut srv);
        srv.tp(ALEX, 0.5, 201.0, 0.5);
        let pid = srv.eid(ALEX);
        let boat = srv.summon_eid("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
        let chicken = srv.summon_eid("minecraft:chicken", 0.5, 201.0, 0.5, "{}");
        assert!(passengers::mount(&mut srv.server, pid, boat), "the player mounts the boat");
        assert!(passengers::mount(&mut srv.server, chicken, boat), "a chicken rides the boat too");
        boat_uuid = srv.server.entity_of(boat).expect("boat").uuid;
        srv.cmd("save-all flush");
        let root = saved_root(&dir);
        let rv = root.get_compound("RootVehicle").expect("RootVehicle is saved for a mounted player");
        let vehicle = rv.get_compound("Entity").expect("the boat's data is saved with the player");
        let Some(mc_nbt::Tag::List(riders)) = vehicle.get("Passengers") else {
            panic!("the boat's riders are saved as Passengers");
        };
        assert_eq!(riders.iter().count(), 1, "the chicken is saved on the boat; the player is not in the list");
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = FakeClient::connect(&mut srv, ALEX);
        srv.player_mut(ALEX).op_level = 4;
        let vehicle = srv.player(ALEX).vehicle.expect("the player rejoins mounted");
        let boat = srv.server.entity_of(vehicle).expect("the mounted vehicle exists");
        assert_eq!(boat.uuid, boat_uuid, "the same boat, by UUID");
        let chickens = srv.eids_of("minecraft:chicken");
        assert_eq!(chickens.len(), 1, "one chicken after the rejoin, not a second copy");
        assert!(boat.passengers.contains(&chickens[0]), "the chicken rides the boat again");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
