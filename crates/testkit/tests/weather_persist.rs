//! `WeatherData` persistence and the join-time weather packets.
//!
//! Vanilla stores the five weather fields as level saved data
//! (`saveddata/WeatherData`, `<world>/data/minecraft/weather.dat`)
//! and `PlayerList.sendLevelInfo` sends the weather trio to a joining player
//! (`PlayerList`): `START/STOP_RAINING`, then the rain and
//! thunder levels.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::state::WeatherData;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "WxP";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    (srv, c)
}

/// The codec round-trip: all five fields survive NBT save→load, including the
/// booleans stored as bytes.
#[test]
fn the_weather_codec_round_trips_every_field() {
    let d = WeatherData {
        clear_weather_time: 1234,
        rain_time: 5678,
        thunder_time: 9012,
        raining: true,
        thundering: true,
    };
    let nbt = beichen_world::weather::to_nbt(&d);
    let back = beichen_world::weather::from_nbt(&nbt);
    assert_eq!(back, d);
    // And the field names are vanilla's (`WeatherData`).
    assert_eq!(nbt.get_int("clear_weather_time"), Some(1234));
    assert_eq!(nbt.get_int("rain_time"), Some(5678));
    assert_eq!(nbt.get_int("thunder_time"), Some(9012));
    assert_eq!(nbt.get_byte("raining"), Some(1));
    assert_eq!(nbt.get_byte("thundering"), Some(1));
}

/// A real save→load through the file: gzip'd NBT at
/// `<world>/data/minecraft/weather.dat`.
#[test]
fn the_weather_saved_data_writes_and_reads_a_file() {
    let dir = std::env::temp_dir().join(format!("wx-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let d = WeatherData {
        clear_weather_time: 0,
        rain_time: 4321,
        thunder_time: 4321,
        raining: true,
        thundering: false,
    };
    beichen_world::weather::save(&dir, &d).expect("save");
    beichen_world::fswriter::drain();
    let path = beichen_world::weather::saved_data_path(&dir);
    assert!(path.exists(), "wrote {}", path.display());
    assert!(
        path.ends_with("data/minecraft/weather.dat"),
        "the saved-data path is vanilla's layout (got {})",
        path.display()
    );
    assert_eq!(beichen_world::weather::load(&dir), d);
    // The on-disk root is `SavedDataStorage`'s wrapper: `{data: <codec>,
    // DataVersion: <current>}` — `readTagFromDisk` parses `tag.get("data")`
    // (`SavedDataStorage`). Without it vanilla finds no saved
    // data at all and the world comes back clear.
    let raw = mc_nbt::read_gzip_named(&std::fs::read(&path).unwrap()).expect("gzip nbt");
    let root = raw.1;
    let data = root
        .get_compound("data")
        .expect("weather.dat wraps its codec output in `data`");
    assert_eq!(data.get_int("rain_time"), Some(4321));
    assert_eq!(data.get_byte("raining"), Some(1));
    assert_eq!(data.get_byte("thundering"), Some(0));
    assert!(
        root.get_int("DataVersion").is_some(),
        "DataVersion rides beside `data`"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A missing file loads the all-zero default — a fresh world decides its
/// weather on its first tick, like vanilla.
#[test]
fn a_missing_weather_file_loads_the_default() {
    let dir = std::env::temp_dir().join(format!("wx-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(beichen_world::weather::load(&dir), WeatherData::default());
}

/// A player joining a raining world receives the weather trio.
#[test]
fn a_joining_player_is_told_about_the_storm() {
    let (mut srv, _c) = boot();
    srv.cmd("weather thunder 1200");
    srv.tick_n(60);
    assert!(srv.server.overworld().world.weather.raining);
    // A SECOND client joins after the storm started.
    let mut j = FakeClient::connect(&mut srv, "WxJoin");
    srv.tp("WxJoin", 1.5, 201.0, 1.5);
    j.sync(&mut srv, 8);
    let events: Vec<(u8, f32)> = j.all::<wp::GameEvent>().into_iter().map(|e| (e.event, e.param)).collect();
    assert!(
        events.iter().any(|(id, _)| *id == 1),
        "START_RAINING reaches the joining player ({events:?})"
    );
    let rain = events.iter().rev().find(|(id, _)| *id == 7).map(|(_, p)| *p);
    assert!(
        rain.is_some_and(|p| p > 0.0),
        "the rain LEVEL arrives too, not just the flag ({events:?})"
    );
    let thunder = events.iter().rev().find(|(id, _)| *id == 8).map(|(_, p)| *p);
    assert!(
        thunder.is_some_and(|p| p > 0.0),
        "and the thunder level ({events:?})"
    );
}

/// A player joining in clear weather gets no weather event at all: `PlayerList.sendLevelInfo` (`PlayerList`, 26.3)
/// sends START_RAINING and the two level changes only while the level is raining, then LEVEL_CHUNKS_LOAD_START. The
/// joining client builds a fresh level, so there is no stale storm to clear.
#[test]
fn a_joining_player_in_clear_weather_gets_no_weather_event() {
    let (mut srv, _c) = boot();
    srv.cmd("weather clear 400");
    srv.tick_n(10);
    let mut j = FakeClient::connect(&mut srv, "WxClear");
    srv.tp("WxClear", 1.5, 201.0, 1.5);
    j.sync(&mut srv, 8);
    let events: Vec<u8> = j.all::<wp::GameEvent>().into_iter().map(|e| e.event).collect();
    assert!(
        !events.iter().any(|e| matches!(e, 1 | 2 | 7 | 8)),
        "no rain event reaches a joiner in clear weather ({events:?})"
    );
    assert!(events.contains(&13), "LEVEL_CHUNKS_LOAD_START still reaches the joiner ({events:?})");
}
