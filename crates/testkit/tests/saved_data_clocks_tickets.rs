//! Two SavedData files 26.2 keeps outside `level.dat`: the server-wide
//! `world_clocks.dat` and the per-dimension `chunk_tickets.dat`, each across a
//! real stop + reboot over the same world dir.
//!
//! Vanilla anchors:
//! * `ServerClockManager.TYPE` (`world/clock/ServerClockManager`)
//!   in the server-wide store (`MinecraftServer`, `<world>/data`).
//!   `PackedClockStates.CODEC` (`PackedClockStates`) is the clock map
//!   itself and `ClockState.CODEC` (`ClockState`) leaves its
//!   default `partial_tick`/`rate`/`paused` out; `packState` writes every
//!   registered clock (`WorldClocks`). The oracle's own file is
//!   `{data: {"minecraft:overworld": {total_ticks}, "minecraft:the_end":
//!   {total_ticks}}, DataVersion}`.
//! * `DayTimeToClockFix` (`util/datafix/fixes/DayTimeToClockFix`,
//!   schema 4766): `total_ticks` = `DayTime` (else `Time`), and `level.dat`'s
//!   `DayTime` is removed; `PrimaryLevelData` writes only `Time`
//!   (`PrimaryLevelData`).
//! * `TicketStorage.TYPE` (`world/level/TicketStorage`) in the
//!   LEVEL's store, `<world>/dimensions/<ns>/<path>/data`
//!   (`ServerChunkCache`, `DimensionType`); entries are
//!   `{chunk_pos: [I; x, z], type, level}` (`ChunkPos`,
//!   `Ticket`), and an empty store is `{data: {}}`.

use beichen_testkit::{TempWorld, TestServer};
use mc_data::math::ChunkPos;
use mc_nbt::{Compound, Tag};

fn read_nbt(path: &std::path::Path) -> Compound {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    mc_nbt::read_gzip_named(&bytes).expect("gzip nbt").1
}

fn tickets_file(world: &std::path::Path, dimension: &str) -> std::path::PathBuf {
    world
        .join("dimensions/minecraft")
        .join(dimension)
        .join("data/minecraft/chunk_tickets.dat")
}

fn ticket_chunks(file: &Compound) -> Vec<(i32, i32, Compound)> {
    let Some(Tag::List(list)) = file.get_compound("data").and_then(|d| d.get("tickets")) else {
        return Vec::new();
    };
    list.0
        .iter()
        .filter_map(|t| match t {
            Tag::Compound(c) => match c.get_int_array("chunk_pos") {
                Some(&[x, z]) => Some((x, z, c.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The day clock goes to `<world>/data/minecraft/world_clocks.dat` in the
/// vanilla shape, `level.dat` carries no `DayTime`, and a reboot reads the
/// hour back.
///
/// Fails before the fix: the file nested the map under a `clocks` compound
/// (vanilla would read `clocks` as a clock id), wrote the default `paused`,
/// and dropped the end's clock.
#[test]
fn the_day_clock_survives_a_reboot() {
    let dir = TempWorld::empty().expect("temp world");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot 1");
        let out = srv.cmd("gamerule advance_time false");
        assert!(out.contains("advance_time"), "{out}");
        srv.cmd("time set 1500");
        srv.tick_n(2);
        assert_eq!(srv.server.overworld().world.level_dat.time_of_day, 1500);
        srv.server.save_all();
    }

    let root = read_nbt(&dir.path().join("data/minecraft/world_clocks.dat"));
    let data = root.get_compound("data").expect("data");
    assert!(data.get("clocks").is_none(), "PackedClockStates is the map itself: {data:?}");
    let ow = data.get_compound("minecraft:overworld").expect("overworld clock");
    assert_eq!(ow.get_long("total_ticks"), Some(1500));
    for absent in ["partial_tick", "rate", "paused"] {
        assert!(ow.get(absent).is_none(), "{absent} is a codec default and not written: {ow:?}");
    }
    assert!(
        data.get_compound("minecraft:the_end").and_then(|c| c.get_long("total_ticks")).is_some(),
        "packState writes every registered clock: {data:?}"
    );
    assert!(root.get_int("DataVersion").is_some());
    let level = read_nbt(&dir.path().join("level.dat"));
    let ldata = level.get_compound("Data").expect("Data");
    assert!(ldata.get("DayTime").is_none(), "PrimaryLevelData writes no DayTime");
    assert!(ldata.get("world_clocks").is_none(), "the clock map is not in level.dat");
    assert!(
        !dir.path().join("dimensions/minecraft/the_nether/data/minecraft/world_clocks.dat").exists(),
        "world_clocks is server-wide, not per level"
    );

    let srv = TestServer::over_world(dir.path()).expect("boot 2");
    assert_eq!(srv.server.overworld().world.level_dat.time_of_day, 1500, "the hour survives the reboot");
}

/// A world last saved before schema 4766 carries only `level.dat`'s
/// `DayTime`. `DayTimeToClockFix` makes it the overworld clock; the next save
/// writes `world_clocks.dat` and drops `DayTime`.
#[test]
fn a_legacy_day_time_becomes_the_clock() {
    let dir = TempWorld::empty().expect("temp world");
    TestServer::over_world(dir.path()).expect("boot 1").server.save_all();
    let _ = std::fs::remove_file(dir.path().join("data/minecraft/world_clocks.dat"));
    let mut root = read_nbt(&dir.path().join("level.dat"));
    {
        let data = root.get_compound_mut("Data").expect("Data");
        data.put_int("DataVersion", 4700);
        data.put_long("Time", 123);
        data.put_long("DayTime", 9000);
    }
    std::fs::write(dir.path().join("level.dat"), mc_nbt::write_gzip_named("", &root).expect("encode"))
        .expect("write level.dat");

    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot 2");
        srv.cmd("gamerule advance_time false");
        assert_eq!(srv.server.overworld().world.level_dat.time_of_day, 9000, "total_ticks = DayTime");
        srv.server.save_all();
    }
    let clocks = read_nbt(&dir.path().join("data/minecraft/world_clocks.dat"));
    assert_eq!(
        clocks.get_compound("data").and_then(|d| d.get_compound("minecraft:overworld")).and_then(|c| c.get_long("total_ticks")),
        Some(9000)
    );
    let level = read_nbt(&dir.path().join("level.dat"));
    assert!(level.get_compound("Data").expect("Data").get("DayTime").is_none(), "DayTime is removed");
}

/// `/forceload add` in the overworld and the nether survives a reboot, from
/// each dimension's own `data/minecraft/chunk_tickets.dat`.
///
/// Fails before the fix: the overworld wrote its tickets to the world root's
/// `data/` (vanilla's server-wide store), the nether's were never written,
/// and `chunk_pos` was a `{x, z}` compound where vanilla reads `[I; x, z]`.
#[test]
fn forceload_survives_a_reboot() {
    let dir = TempWorld::empty().expect("temp world");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot 1");
        // `ColumnPosArgument` takes BLOCK coordinates; the chunk is `>> 4`.
        let out = srv.cmd("forceload add 48 112");
        assert!(out.contains("Marked chunk [3, 7]"), "{out}");
        let out = srv.cmd("execute in minecraft:the_nether run forceload add -40 24");
        assert!(out.contains("Marked"), "{out}");
        srv.server.save_all();
    }

    let ow = read_nbt(&tickets_file(dir.path(), "overworld"));
    let (_, _, mine) = ticket_chunks(&ow)
        .into_iter()
        .find(|(x, z, _)| (*x, *z) == (3, 7))
        .unwrap_or_else(|| panic!("no ticket for chunk (3, 7): {ow:?}"));
    assert_eq!(mine.get_str("type"), Some("minecraft:forced"), "TicketType.FORCED");
    assert_eq!(mine.get_int("level"), Some(31), "ChunkMap.FORCED_TICKET_LEVEL");
    assert!(mine.get("ticks_left").is_none(), "ticks_left 0 is the codec default");
    let nether = read_nbt(&tickets_file(dir.path(), "the_nether"));
    assert!(
        ticket_chunks(&nether).iter().any(|(x, z, _)| (*x, *z) == (-3, 1)),
        "the nether's ticket is in the nether's store: {nether:?}"
    );
    assert!(
        !dir.path().join("data/minecraft/chunk_tickets.dat").exists(),
        "tickets are per level, never in the server-wide data/"
    );

    let srv = TestServer::over_world(dir.path()).expect("boot 2");
    assert!(
        srv.server.overworld().world.force_loaded.contains(&ChunkPos::new(3, 7)),
        "the overworld's FORCED ticket comes back"
    );
    let nether = srv.server.level_by_dimension("minecraft:the_nether").expect("nether loaded");
    assert!(
        srv.server.level(nether).world.force_loaded.contains(&ChunkPos::new(-3, 1)),
        "the nether's FORCED ticket comes back"
    );
}

/// `/forceload remove all` then a save leaves an EMPTY store, `{data: {}}`,
/// and the reboot has no forced chunk.
///
/// Fails before the fix: the file was deleted, where vanilla keeps an empty
/// `chunk_tickets.dat` in every dimension.
#[test]
fn forceload_remove_all_leaves_an_empty_store() {
    let dir = TempWorld::empty().expect("temp world");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot 1");
        srv.cmd("forceload add 48 112");
        srv.server.save_all();
        assert!(!ticket_chunks(&read_nbt(&tickets_file(dir.path(), "overworld"))).is_empty());
        srv.cmd("forceload remove all");
        srv.server.save_all();
    }
    let root = read_nbt(&tickets_file(dir.path(), "overworld"));
    assert!(root.get_compound("data").expect("data").is_empty(), "an empty store is {{data: {{}}}}: {root:?}");

    let srv = TestServer::over_world(dir.path()).expect("boot 2");
    assert!(srv.server.overworld().world.force_loaded.is_empty(), "nothing is force-loaded after the reboot");
}
