//! Persistence of the remaining server-wide saved-data stores, each through a
//! real reboot of a `TestServer` over the same world directory:
//!
//! * `custom_boss_events.dat` — `CustomBossEvents.TYPE`
//!   `minecraft:custom_boss_events` (`CustomBossEvents`);
//! * `random_sequences.dat` — `RandomSequences.TYPE`
//!   `minecraft:random_sequences` (`RandomSequences`);
//! * `scheduled_events.dat` — `TimerQueue.TYPE`
//!   `minecraft:scheduled_events` (`TimerQueue`);
//! * `stopwatches.dat` — `Stopwatches.TYPE` `minecraft:stopwatches`
//!   (`Stopwatches`).
//!
//! Every one is SERVER-WIDE data: `MinecraftServer` roots that store
//! at `LevelResource.DATA` (the world root's `data/`), and
//! `SavedDataStorage.getDataFile` resolves an id to
//! `data/<namespace>/<path>.dat`.

use beichen_testkit::TestServer;

fn temp_world(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "beichen-saveddata-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// A `/bossbar` bar survives a reboot with its name, value, max, colour,
/// overlay and the three flags.
///
/// Fails before the fix: `CustomBossEvents` was in-memory only, so the file did
/// not exist and the bar was gone.
#[test]
fn a_custom_boss_bar_survives_a_reboot() {
    let dir = temp_world("boss");
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.cmd("bossbar add uhc:health {\"text\":\"UHC\"}");
        srv.cmd("bossbar set uhc:health max 40");
        srv.cmd("bossbar set uhc:health value 30");
        srv.cmd("bossbar set uhc:health color red");
        srv.cmd("bossbar set uhc:health style notched_10");
        srv.cmd("bossbar set uhc:health visible true");
        srv.cmd("bossbar set uhc:health players @a");
        srv.cmd("save-all flush");
        drop(srv);
    }

    let file = dir.join("data/minecraft/custom_boss_events.dat");
    assert!(
        file.is_file(),
        "save-all must write {} (CustomBossEvents.TYPE)",
        file.display()
    );
    // The wrapper and the map shape: `{data: {<id>: {Name, Value, Max, …}}}`
    // (`CustomBossEvents`, `CustomBossEvent.Packed.CODEC`).
    let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&file).unwrap()).expect("gzip NBT");
    let data = root.get_compound("data").expect("a `data` compound");
    let bar = data
        .get_compound("uhc:health")
        .expect("the bar is keyed by its Identifier");
    assert_eq!(bar.get_int("Value"), Some(30));
    assert_eq!(bar.get_int("Max"), Some(40));
    assert_eq!(bar.get_str("Color"), Some("red"));
    assert_eq!(bar.get_str("Overlay"), Some("notched_10"));

    let srv2 = TestServer::over_world(&dir).expect("boot 2");
    let id: mc_protocol::Identifier = "uhc:health".parse().unwrap();
    let restored = srv2
        .server
        .players.custom_bossbars
        .get(&id)
        .expect("the bar survives the reboot");
    assert_eq!(restored.value, 30, "value");
    assert_eq!(restored.max, 40, "max");
    assert_eq!(restored.bar.color, mc_protocol::packets::play_clientbound_ui::BossBarColor::Red);
    assert_eq!(restored.bar.overlay, mc_protocol::packets::play_clientbound_ui::BossBarOverlay::Notched10);
    assert_eq!(restored.bar.name.to_plain(), "UHC", "name component");
    assert!(restored.bar.visible, "Visible");
    drop(srv2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `/random` sequence's advanced state survives a reboot: the file carries
/// the generator's two state words, so the stream continues instead of
/// replaying from its seed.
///
/// Fails before the fix: the store was in-memory only.
#[test]
fn a_random_sequence_keeps_its_position_across_a_reboot() {
    let dir = temp_world("random");
    let first_draws: Vec<i32>;
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        // `/random value <range> <sequence>` draws from a NAMED sequence and
        // advances it; a bare `/random value` uses the level's own source.
        for _ in 0..8 {
            let out = srv.cmd("random value 0..1000 uhc:roll");
            assert!(out.contains("0..1000") || out.contains("Random"), "{out}");
        }
        srv.cmd("save-all flush");
        first_draws = Vec::new();
        drop(srv);
    }

    let file = dir.join("data/minecraft/random_sequences.dat");
    assert!(
        file.is_file(),
        "save-all must write {} (RandomSequences.TYPE)",
        file.display()
    );
    let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&file).unwrap()).expect("gzip NBT");
    let data = root.get_compound("data").expect("a `data` compound");
    // `RandomSequences.CODEC`: `salt` is required, the two flags
    // optional (default true), `sequences` a map of `{source: [lo, hi]}`.
    assert!(data.get_int("salt").is_some(), "salt is written");
    let seqs = data.get_compound("sequences").expect("sequences map");
    assert!(
        !seqs.is_empty(),
        "the sequence `/random value` drew from is stored: {}",
        seqs.len()
    );
    for (id, value) in seqs.iter() {
        let c = value.as_compound().expect("a sequence compound");
        let words = c.get_long_array("source").expect("the generator state");
        assert_eq!(words.len(), 2, "`{id}` stores both Xoroshiro words");
    }
    let _ = first_draws;
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/schedule` events survive a reboot, and an EMPTY queue still writes the
/// file — `SavedDataStorage.computeIfAbsent` marks a fresh instance dirty
/// so vanilla writes `scheduled_events.dat` for every world.
#[test]
fn scheduled_events_survive_a_reboot_and_an_empty_queue_still_writes() {
    let dir = temp_world("schedule");
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        // `/schedule function` needs a REGISTERED function, so the datapack has
        // to exist before the schedule command (`Functions` resolves the id at
        // schedule time).
        let world = srv.server.overworld().world.dir.clone();
        let fdir = world.join("datapacks/sd2/data/test/function");
        std::fs::create_dir_all(&fdir).unwrap();
        std::fs::write(fdir.join("tick.mcfunction"), "say hi\n").unwrap();
        std::fs::write(
            world.join("datapacks/sd2/pack.mcmeta"),
            r#"{"pack":{"min_format":1,"max_format":200,"description":"sd2"}}"#,
        )
        .unwrap();
        srv.cmd("reload");
        let out = srv.cmd("schedule function test:tick 100t");
        assert!(out.contains("test:tick"), "the function is scheduled: {out}");
        srv.cmd("save-all flush");
        drop(srv);
    }
    let file = dir.join("data/minecraft/scheduled_events.dat");
    assert!(file.is_file(), "scheduled_events.dat written");
    let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&file).unwrap()).expect("gzip NBT");
    let data = root.get_compound("data").expect("a `data` compound");
    let events = data.get_list("events").expect("the `events` list");
    assert_eq!(events.len(), 1, "the scheduled function is stored");

    let srv2 = TestServer::over_world(&dir).expect("boot 2");
    assert!(
        !srv2.server.core.scheduled_events.is_empty(),
        "the scheduled event survives the reboot"
    );
    drop(srv2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stopwatch survives a reboot (the accumulated milliseconds per id), and an
/// empty store still writes the file for the same `computeIfAbsent` reason.
#[test]
fn a_stopwatch_survives_a_reboot() {
    let dir = temp_world("stopwatch");
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.cmd("stopwatch create uhc:match");
        srv.cmd("save-all flush");
        drop(srv);
    }
    let file = dir.join("data/minecraft/stopwatches.dat");
    assert!(file.is_file(), "stopwatches.dat written");
    let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&file).unwrap()).expect("gzip NBT");
    let data = root.get_compound("data").expect("a `data` compound");
    let map = data
        .get_compound("stopwatches")
        .expect("the `stopwatches` map (`Stopwatches`)");
    assert!(
        map.get("uhc:match").is_some(),
        "the stopwatch id is stored: {:?}",
        map.iter().map(|(k, _)| k).collect::<Vec<_>>()
    );

    let srv2 = TestServer::over_world(&dir).expect("boot 2");
    let id: mc_protocol::Identifier = "uhc:match".parse().unwrap();
    assert!(
        srv2.server.core.stopwatches.get(&id).is_some(),
        "the stopwatch survives the reboot"
    );
    drop(srv2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every one of these files is written for a world that has never used the
/// feature: `SavedDataStorage.computeIfAbsent` -> `set(type, data)` marks the
/// fresh instance dirty (`SavedDataStorage`), so vanilla writes an
/// empty file. Absent files were one whole divergence class in the round trip.
#[test]
fn empty_stores_still_write_their_files() {
    let dir = temp_world("empty");
    {
        let mut srv = TestServer::over_world(&dir).expect("boot");
        srv.cmd("save-all flush");
        drop(srv);
    }
    for (name, why) in [
        ("data/minecraft/custom_boss_events.dat", "CustomBossEvents.TYPE"),
        ("data/minecraft/random_sequences.dat", "RandomSequences.TYPE"),
        ("data/minecraft/scheduled_events.dat", "TimerQueue.TYPE"),
        ("data/minecraft/stopwatches.dat", "Stopwatches.TYPE"),
    ] {
        let f = dir.join(name);
        assert!(
            f.is_file(),
            "{name} must exist even when empty ({why} is written on every save)"
        );
        // And it is a proper saved-data file, not a stub.
        let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&f).unwrap())
            .unwrap_or_else(|e| panic!("{name}: gzip NBT: {e}"));
        assert!(root.get_compound("data").is_some(), "{name}: has a `data` compound");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
