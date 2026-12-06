//! `data/minecraft/world_gen_settings.dat` — the file vanilla must find before
//! it will open a world at all.
//!
//! Vanilla keeps the generator options and the dimension list in a
//! **server-wide** `SavedData`: `MinecraftServer` roots
//! `savedDataStorage` at `storageSource.getLevelPath(LevelResource.DATA)`,
//! which is `<world>/data/`, registers `WorldGenSettings.TYPE` in
//! it. The type's id is `world_gen_settings` (`WorldGenSettings`),
//! so the file is `<world>/data/minecraft/world_gen_settings.dat`.
//!
//! `LevelStorageSource.getLevelDataAndDimensions` reads it BEFORE the level
//! exists (`LevelStorageSource`). On a read failure it falls back
//! to a random seed with datapack dimensions, and the following
//! `WorldDimensions` construction throws
//! `IllegalStateException: Overworld settings missing`, aborting the boot — so
//! a world we saved without this file is a world vanilla cannot open. That is
//! priority-one data loss, and this test is its in-process guard: the
//! end-to-end proof (a real vanilla JVM booting a world we saved) is
//! `tools/oracle_load_check.sh`.

use beichen_testkit::TestServer;

fn temp_world(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "beichen-wgs-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The path vanilla reads: the world ROOT's `data/`, not a dimension's.
fn wgs_file(world: &std::path::Path) -> std::path::PathBuf {
    world.join("data/minecraft/world_gen_settings.dat")
}

/// `/save-all` writes the file, and its `seed` is the world's.
///
/// Fails before the fix: we never wrote it, so the shutdown/autosave left a
/// world `oracle_load_check.sh` rejects outright.
#[test]
fn save_all_writes_the_world_gen_settings_at_the_world_root() {
    let dir = temp_world("save-all");
    let mut srv = TestServer::over_world(&dir).expect("boot");
    let seed = srv.server.overworld().world.level_dat.seed;
    srv.cmd("save-all flush");
    drop(srv);

    let path = wgs_file(&dir);
    assert!(
        path.is_file(),
        "`/save-all` must write {path:?}: vanilla reads it before it opens the \
         level (LevelStorageSource) and refuses to boot without it"
    );

    let raw = std::fs::read(&path).unwrap();
    let (_, root) = mc_nbt::read_gzip_named(&raw).expect("gzip nbt");
    // `SavedDataStorage.readTagFromDisk` reads `tag.get("data")`, and
    // `NbtUtils.addCurrentDataVersion` puts `DataVersion` on the ROOT
    // (`LevelStorageSource`).
    let data = root.get_compound("data").expect("the {data: …} wrapper");
    assert_eq!(
        data.get_long("seed"),
        Some(seed),
        "WorldOptions.seed is the world's seed"
    );
    let dims = data.get_compound("dimensions").expect("the dimension map");
    assert_eq!(
        dims.get_compound("minecraft:overworld").is_some(),
        true,
        "with no overworld stem vanilla throws 'Overworld settings missing'"
    );
    assert!(root.get_int("DataVersion").is_some(), "DataVersion on the root");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The file must not land under a dimension's `data/`: vanilla only looks at
/// the world root for the server-wide store (`MinecraftServer`), so
/// a copy elsewhere is dead weight and a missing root file is a dead world.
#[test]
fn the_world_gen_settings_is_not_written_under_a_dimension() {
    let dir = temp_world("not-per-dim");
    let mut srv = TestServer::over_world(&dir).expect("boot");
    srv.cmd("save-all flush");
    drop(srv);

    let per_dim = dir.join("dimensions/minecraft/overworld/data/minecraft/world_gen_settings.dat");
    assert!(
        !per_dim.exists(),
        "{per_dim:?} is a dimension-level path; `WorldGenSettings` is server-wide"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The seed survives a save. 26.2 keeps it ONLY in
/// `world_gen_settings.dat` (`WorldGenSettings`'s `WorldOptions.seed`), so a
/// writer that emits `seed: 0` destroys the world's seed even though the
/// `level.dat` and every chunk are intact — and vanilla then generates new
/// terrain from seed 0 wherever the player walks next.
///
/// Fails before the fix: `read_level_dat` only knew the retired
/// `level.dat` shapes (`RandomSeed`, `WorldGenSettings`), so every 26.2 world
/// loaded with seed 0 and saved it back as 0.
#[test]
fn the_world_seed_survives_a_save() {
    let dir = temp_world("seed");
    // A 26.2 world: the seed lives in the SavedData file, nowhere in level.dat.
    let mut inner = mc_nbt::Compound::default();
    inner.put_long("seed", 20_260_930);
    inner.put_byte("bonus_chest", 0);
    inner.put_byte("generate_structures", 1);
    let mut root = mc_nbt::Compound::default();
    root.insert("data", mc_nbt::Tag::Compound(inner));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    let wgs = wgs_file(&dir);
    std::fs::create_dir_all(wgs.parent().unwrap()).unwrap();
    std::fs::write(&wgs, mc_nbt::write_gzip_named("", &root).unwrap()).unwrap();

    let mut srv = TestServer::over_world(&dir).expect("boot");
    assert_eq!(
        srv.server.overworld().world.level_dat.seed,
        20_260_930,
        "the boot reads the seed from world_gen_settings.dat"
    );
    srv.cmd("save-all flush");
    drop(srv);

    let raw = std::fs::read(&wgs).unwrap();
    let (_, out) = mc_nbt::read_gzip_named(&raw).expect("gzip nbt");
    assert_eq!(
        out.get_compound("data").unwrap().get_long("seed"),
        Some(20_260_930),
        "the save must not clobber the seed with the default 0"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
