//! The world spawn of a new world, and of an existing world whose `level.dat`
//! carries none.
//!
//! * New world (no `level.dat`, `PrimaryLevelData.initialized` false):
//!   `MinecraftServer.createLevels` runs `setInitialSpawn`
//!   (`MinecraftServer`): the climate pick
//!   (`Climate.SpawnFinder`), the chunk origin + (8, 64, 8), then the 11×11
//!   `PlayerSpawnFinder.getSpawnPosInChunk` spiral.
//! * Existing world without `spawn`: `PrimaryLevelData.parse` keeps
//!   `RespawnData.DEFAULT`, `BlockPos.ZERO` (`LevelData`), and nothing
//!   recomputes it.
//!
//! The port used to default both to (8, 80, 8).

use beichen_testkit::{TempWorld, TestServer};
use mc_data::math::BlockPos;
use mc_nbt::Compound;

fn level_dat_data(dir: &std::path::Path) -> Compound {
    let bytes = std::fs::read(dir.join("level.dat")).expect("level.dat");
    let (_n, root) = mc_nbt::read_gzip_named(&bytes).expect("gzip nbt");
    root.get_compound("Data").expect("Data").clone()
}

fn saved_spawn(dir: &std::path::Path) -> (Vec<i32>, f32, f32) {
    let data = level_dat_data(dir);
    let spawn = data.get_compound("spawn").expect("spawn");
    (
        spawn.get_int_array("pos").expect("pos").to_vec(),
        spawn.get_float("yaw").expect("yaw"),
        spawn.get_float("pitch").expect("pitch"),
    )
}

/// A new generated world with the oracle's seed (20260930, `vanilla-generate`)
/// spawns exactly where vanilla 26.2 put the oracle world's spawn: its own
/// `level.dat` (`run/worlds/oracle-copy`) says `(-16, 66, 16)`, yaw 0, pitch 0.
#[test]
fn a_new_generated_world_spawns_where_vanilla_does() {
    let dir = TempWorld::empty().expect("temp world");
    {
        let mut srv = TestServer::with_profile_over_world("vanilla-generate", dir.path()).expect("boot");
        assert_eq!(srv.server.overworld().world.level_dat.spawn, BlockPos::new(-16, 66, 16));
        srv.server.save_all();
    }
    assert_eq!(saved_spawn(dir.path()), (vec![-16, 66, 16], 0.0, 0.0));
    assert_eq!(level_dat_data(dir.path()).get_byte("initialized"), Some(1));
}

/// A new region-backed world whose chunks are all void: no column passes
/// `getLevelRespawnPos`, so the spawn stays at the climate chunk's origin +
/// (8, 64, 8) (`MinecraftServer`). A reboot keeps it.
#[test]
fn a_new_void_world_keeps_the_climate_chunk_spawn() {
    let dir = TempWorld::empty().expect("temp world");
    let spawn = {
        let mut srv = TestServer::over_world(dir.path()).expect("boot 1");
        let spawn = srv.server.overworld().world.level_dat.spawn;
        srv.server.save_all();
        spawn
    };
    assert_eq!(spawn.y, 64, "getSpawnHeight: {spawn:?}");
    assert_eq!((spawn.x & 15, spawn.z & 15), (8, 8), "the chunk origin + 8: {spawn:?}");
    assert_eq!(saved_spawn(dir.path()).0, vec![spawn.x, spawn.y, spawn.z]);
    let srv = TestServer::over_world(dir.path()).expect("boot 2");
    assert_eq!(srv.server.overworld().world.level_dat.spawn, spawn, "the reboot keeps the spawn");
}

/// An existing, initialized world whose `level.dat` has no spawn reads
/// `RespawnData.DEFAULT` = (0, 0, 0) and keeps it: the boot neither
/// recomputes it nor substitutes another default.
#[test]
fn an_existing_world_without_a_spawn_is_at_the_origin() {
    let dir = TempWorld::empty().expect("temp world");
    let mut data = Compound::new();
    data.put_int("DataVersion", mc_data::DATA_VERSION);
    data.put_byte("initialized", 1);
    let mut root = Compound::new();
    root.insert("Data", mc_nbt::Tag::Compound(data));
    std::fs::write(dir.path().join("level.dat"), mc_nbt::write_gzip_named("", &root).expect("encode"))
        .expect("write level.dat");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        let dat = &srv.server.overworld().world.level_dat;
        assert_eq!((dat.spawn, dat.spawn_yaw, dat.spawn_pitch), (BlockPos::new(0, 0, 0), 0.0, 0.0));
        srv.server.save_all();
    }
    assert_eq!(saved_spawn(dir.path()), (vec![0, 0, 0], 0.0, 0.0));
}

/// An existing world with a spawn is untouched (the harness world is the
/// oracle copy, spawn `(-16, 66, 16)`).
#[test]
fn an_existing_world_keeps_its_spawn() {
    let srv = TestServer::new().expect("boot");
    assert_eq!(srv.server.overworld().world.level_dat.spawn, BlockPos::new(-16, 66, 16));
}
