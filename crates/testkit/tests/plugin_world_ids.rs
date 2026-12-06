//! The WIT `world` calls act on the level they name.
//!
//! The host resolves `world-id` through `level_id_for` and reads/writes that
//! level's world, height range and state, instead of dropping the argument and
//! using the overworld. The reference for each rule is the retired compiled UHC adapter:
//! `ground_at_in`/`safe_spawn_in`/`biome_at_in`,
//! `highest_block_in`, `set_spawn_in`, `set_world_time_and_weather` and
//! `set_block_in`.
//!
//! The vanilla profile loads all three dimensions, so the nether is the
//! non-overworld level under test. `boot` makes chunk (0, 0) resident in both
//! levels through the API under test.

use beichen_server::level::LevelId;
use beichen_server::plugins::api::{Api, level_id_for};
use beichen_server::plugins::ctx::PluginState;
use beichen_testkit::TestServer;
use mc_data::block::{BlockState, state_from_name_and_props};
use mc_data::math::{BlockPos, ChunkPos, Vec3};

const OVERWORLD: &str = "minecraft:overworld";
const NETHER: &str = "minecraft:the_nether";
/// A dimension that is never loaded.
const UNKNOWN: &str = "minecraft:does_not_exist";
/// The column under test: chunk (0, 0), resident in both levels after `boot`.
const X: i32 = 8;
const Z: i32 = 8;
/// A marker above the nether's bedrock ceiling (its max_y is 256).
const NETHER_MARKER_Y: i32 = 200;
/// A marker in the overworld, with the column above it cleared.
const OVERWORLD_MARKER_Y: i32 = 100;
/// The overworld's exclusive ceiling (`DimensionSpec::max_y`).
const OVERWORLD_MAX_Y: i32 = 320;

fn block(name: &str) -> BlockState {
    state_from_name_and_props(name, &[]).expect(name)
}

/// Boot the vanilla profile and make chunk (0, 0) resident in the overworld
/// and the nether through the API under test.
fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot the vanilla profile");
    let nether = level_id_for(&srv.server, NETHER).expect("the vanilla profile loads the nether");
    with_api(&mut srv, |api| {
        api.request_chunk_in(nether, 0, 0);
        api.request_chunk_in(LevelId::OVERWORLD, 0, 0);
    });
    srv.tick_until(
        "chunk (0,0) resident in both levels",
        beichen_testkit::IO_WAIT_TICKS,
        |s| {
            s.level(nether)
                .world
                .chunks
                .contains_key(&ChunkPos::new(0, 0))
                && s.level(LevelId::OVERWORLD)
                    .world
                    .chunks
                    .contains_key(&ChunkPos::new(0, 0))
        },
    );
    srv
}

/// Run `f` against a guest-style `Api` over this server (the same shape
/// the plugin itests use, e.g. `plugins/itests/tests/plugin_chat.rs`).
fn with_api<T>(srv: &mut TestServer, f: impl FnOnce(&mut Api<'_>) -> T) -> T {
    let store = srv.server.core.config.world_dir.join("testkit");
    let mut plugin = PluginState::load(store, srv.server.core.config.rng_seed);
    let mut api = Api::new(&mut srv.server, &mut plugin, "testkit");
    f(&mut api)
}

/// A stone marker in each level at a different height, with the overworld
/// column above its marker cleared, so the two levels answer differently at
/// `(X, Z)`.
fn mark_columns(srv: &mut TestServer) {
    with_api(srv, |api| {
        api.set_block(
            NETHER,
            BlockPos::new(X, NETHER_MARKER_Y, Z),
            block("minecraft:stone"),
        );
        api.set_block(
            OVERWORLD,
            BlockPos::new(X, OVERWORLD_MARKER_Y, Z),
            block("minecraft:stone"),
        );
        for y in (OVERWORLD_MARKER_Y + 1)..OVERWORLD_MAX_Y {
            api.set_block(OVERWORLD, BlockPos::new(X, y, Z), block("minecraft:air"));
        }
    });
}

#[test]
fn set_spawn_location_moves_the_named_level_only() {
    let mut srv = boot();
    let nether = level_id_for(&srv.server, NETHER).unwrap();
    let overworld_before = srv.server.overworld().world.level_dat.spawn;
    let nether_before = srv.server.level(nether).world.level_dat.spawn;
    let target = BlockPos::new(11, 22, 33);
    assert_ne!(nether_before, target, "the marker is a real change");
    with_api(&mut srv, |api| api.set_world_spawn(NETHER, target));
    assert_eq!(
        srv.server.level(nether).world.level_dat.spawn,
        target,
        "the nether spawn moved"
    );
    assert_eq!(
        srv.server.overworld().world.level_dat.spawn,
        overworld_before,
        "the overworld spawn did not move"
    );
}

/// `highest_block_y` is the first free block above the column's top block (`top_solid`), so a marker at `y`
/// answers `y + 1`.
#[test]
fn highest_block_y_and_ground_at_read_the_named_level() {
    let mut srv = boot();
    mark_columns(&mut srv);
    let nether_top = with_api(&mut srv, |api| api.r().highest_block_y(NETHER, X, Z));
    let overworld_top = with_api(&mut srv, |api| api.r().highest_block_y(OVERWORLD, X, Z));
    assert_eq!(nether_top, NETHER_MARKER_Y + 1, "the nether column top");
    assert_eq!(
        overworld_top,
        OVERWORLD_MARKER_Y + 1,
        "the overworld column top"
    );
    assert_ne!(nether_top, overworld_top, "the two columns differ");

    let nether_ground = with_api(&mut srv, |api| api.r().ground_at(NETHER, X, Z));
    let overworld_ground = with_api(&mut srv, |api| api.r().ground_at(OVERWORLD, X, Z));
    assert_eq!(
        nether_ground,
        Some(Vec3::new(
            X as f64 + 0.5,
            (NETHER_MARKER_Y + 1) as f64,
            Z as f64 + 0.5
        )),
        "the nether ground is the marker's top"
    );
    assert_eq!(
        overworld_ground,
        Some(Vec3::new(
            X as f64 + 0.5,
            (OVERWORLD_MARKER_Y + 1) as f64,
            Z as f64 + 0.5
        )),
        "the overworld ground is the marker's top"
    );
}

/// Each level gets its own biome at the same position (`/fillbiome`), and each read answers its own level's.
#[test]
fn biome_and_temperature_read_the_named_level() {
    let mut srv = boot();
    let pos = BlockPos::new(X, 64, Z);
    // A block in the section makes sure it exists in both levels (an all-air section holds no biome cell).
    with_api(&mut srv, |api| {
        api.set_block(NETHER, BlockPos::new(X, 65, Z), block("minecraft:stone"));
        api.set_block(OVERWORLD, BlockPos::new(X, 65, Z), block("minecraft:stone"));
    });
    let out = srv.cmd(&format!("fillbiome {X} 64 {Z} {X} 64 {Z} minecraft:desert"));
    let out_nether = srv.cmd(&format!(
        "execute in minecraft:the_nether run fillbiome {X} 64 {Z} {X} 64 {Z} minecraft:snowy_plains"
    ));
    let overworld_biome = with_api(&mut srv, |api| api.r().biome_at(OVERWORLD, pos));
    let nether_biome = with_api(&mut srv, |api| api.r().biome_at(NETHER, pos));
    assert_eq!(
        overworld_biome, "minecraft:desert",
        "the overworld biome ({out})"
    );
    assert_eq!(
        nether_biome, "minecraft:snowy_plains",
        "the nether biome ({out_nether})"
    );
    // `biome_temperature`: desert 1.6, snowy plains 0.0.
    assert_eq!(
        with_api(&mut srv, |api| api.r().temperature_at(OVERWORLD, pos)),
        1.6,
        "the overworld temperature follows the overworld biome"
    );
    assert_eq!(
        with_api(&mut srv, |api| api.r().temperature_at(NETHER, pos)),
        0.0,
        "the nether temperature follows the nether biome"
    );
}

#[test]
fn set_player_head_places_the_head_in_the_named_level_only() {
    let mut srv = boot();
    let nether = level_id_for(&srv.server, NETHER).unwrap();
    let pos = BlockPos::new(X, 64, Z);
    let overworld_before = srv
        .server
        .overworld()
        .world
        .block_state(pos)
        .block()
        .name()
        .to_string();
    with_api(&mut srv, |api| api.set_player_head(NETHER, pos, "Alice"));
    assert_eq!(
        srv.server
            .level(nether)
            .world
            .block_state(pos)
            .block()
            .name(),
        "minecraft:player_head",
        "the nether has the head"
    );
    assert_eq!(
        srv.server.overworld().world.block_state(pos).block().name(),
        overworld_before.as_str(),
        "the overworld did not get the head"
    );
    let be = srv
        .server
        .level(nether)
        .world
        .block_entity(pos)
        .expect("the head's block entity");
    let profile = be
        .get("profile")
        .and_then(|t| t.as_compound())
        .expect("the profile compound");
    assert_eq!(profile.get("name").and_then(|t| t.as_str()), Some("Alice"));
}

#[test]
fn set_chest_contents_places_the_chest_in_the_named_level_only() {
    let mut srv = boot();
    let nether = level_id_for(&srv.server, NETHER).unwrap();
    let pos = BlockPos::new(X, 64, Z);
    let overworld_before = srv
        .server
        .overworld()
        .world
        .block_state(pos)
        .block()
        .name()
        .to_string();
    with_api(&mut srv, |api| {
        api.set_chest_contents(NETHER, pos, &[], "north", None, None)
    });
    assert_eq!(
        srv.server
            .level(nether)
            .world
            .block_state(pos)
            .block()
            .name(),
        "minecraft:chest",
        "the nether has the chest"
    );
    assert_eq!(
        srv.server.overworld().world.block_state(pos).block().name(),
        overworld_before.as_str(),
        "the overworld did not get the chest"
    );
}

#[test]
fn set_time_and_weather_changes_the_named_level_only() {
    let mut srv = boot();
    let nether = level_id_for(&srv.server, NETHER).unwrap();
    let overworld_time = srv.server.overworld().world.level_dat.time_of_day;
    let overworld_rain = srv.server.overworld().world.weather.raining;
    let overworld_thunder = srv.server.overworld().world.weather.thundering;
    with_api(&mut srv, |api| {
        api.set_time_and_weather(NETHER, Some(12345), true, false)
    });
    assert_eq!(
        srv.server.level(nether).world.level_dat.time_of_day,
        12345,
        "the nether time moved"
    );
    assert!(
        srv.server.level(nether).world.weather.raining,
        "the nether rains"
    );
    assert!(
        !srv.server.level(nether).world.weather.thundering,
        "the nether does not thunder"
    );
    assert_eq!(
        srv.server.overworld().world.level_dat.time_of_day,
        overworld_time,
        "the overworld time did not move"
    );
    assert_eq!(
        srv.server.overworld().world.weather.raining,
        overworld_rain,
        "the overworld rain did not change"
    );
    assert_eq!(
        srv.server.overworld().world.weather.thundering,
        overworld_thunder,
        "the overworld thunder did not change"
    );
    // The flat flags are the server-wide mirror the adapter refreshes too
    // (`set_world_time_and_weather`).
    assert!(srv.server.core.weather_rain, "the global rain mirror follows");
    assert!(
        !srv.server.core.weather_thunder,
        "the global thunder mirror follows"
    );
}

#[test]
fn an_unknown_world_is_a_no_op_or_no_data() {
    let mut srv = boot();
    let nether = level_id_for(&srv.server, NETHER).unwrap();
    let pos = BlockPos::new(X, 64, Z);
    let overworld_spawn = srv.server.overworld().world.level_dat.spawn;
    let nether_spawn = srv.server.level(nether).world.level_dat.spawn;
    let overworld_time = srv.server.overworld().world.level_dat.time_of_day;
    let nether_time = srv.server.level(nether).world.level_dat.time_of_day;
    let overworld_rain = srv.server.overworld().world.weather.raining;
    let nether_rain = srv.server.level(nether).world.weather.raining;
    let global_rain = srv.server.core.weather_rain;
    let global_thunder = srv.server.core.weather_thunder;
    let overworld_block = srv
        .server
        .overworld()
        .world
        .block_state(pos)
        .block()
        .name()
        .to_string();
    let nether_block = srv
        .server
        .level(nether)
        .world
        .block_state(pos)
        .block()
        .name()
        .to_string();

    with_api(&mut srv, |api| {
        api.set_world_spawn(UNKNOWN, BlockPos::new(1, 2, 3));
        api.set_player_head(UNKNOWN, pos, "Nobody");
        api.set_chest_contents(UNKNOWN, pos, &[], "north", None, None);
        api.set_time_and_weather(UNKNOWN, Some(999), true, true);
        let _ = api.r().ground_at(UNKNOWN, X, Z);
        let _ = api.r().safe_spawn(UNKNOWN, X, Z);
        let _ = api.r().highest_block_y(UNKNOWN, X, Z);
        let _ = api.r().temperature_at(UNKNOWN, pos);
        let _ = api.r().biome_at(UNKNOWN, pos);
    });

    assert_eq!(
        srv.server.overworld().world.level_dat.spawn,
        overworld_spawn
    );
    assert_eq!(srv.server.level(nether).world.level_dat.spawn, nether_spawn);
    assert_eq!(
        srv.server.overworld().world.level_dat.time_of_day,
        overworld_time
    );
    assert_eq!(
        srv.server.level(nether).world.level_dat.time_of_day,
        nether_time
    );
    assert_eq!(srv.server.overworld().world.weather.raining, overworld_rain);
    assert_eq!(srv.server.level(nether).world.weather.raining, nether_rain);
    assert_eq!(
        srv.server.core.weather_rain, global_rain,
        "the global rain mirror did not change"
    );
    assert_eq!(
        srv.server.core.weather_thunder, global_thunder,
        "the global thunder mirror did not change"
    );
    assert_eq!(
        srv.server.overworld().world.block_state(pos).block().name(),
        overworld_block.as_str(),
        "the overworld block did not change"
    );
    assert_eq!(
        srv.server
            .level(nether)
            .world
            .block_state(pos)
            .block()
            .name(),
        nether_block.as_str(),
        "the nether block did not change"
    );

    // Reads answer the same as an unloaded column / the plains fallback.
    let far = (100_000, 100_000);
    let far_chunk = ChunkPos::new(far.0 >> 4, far.1 >> 4);
    assert!(
        !srv.server.overworld().world.chunks.contains_key(&far_chunk),
        "the far column is unloaded"
    );
    assert_eq!(
        with_api(&mut srv, |api| api
            .r()
            .highest_block_y(UNKNOWN, far.0, far.1)),
        with_api(&mut srv, |api| api
            .r()
            .highest_block_y(OVERWORLD, far.0, far.1)),
        "an unknown world answers the unloaded-column sentinel"
    );
    assert_eq!(
        with_api(&mut srv, |api| api.r().ground_at(UNKNOWN, far.0, far.1)),
        with_api(&mut srv, |api| api.r().ground_at(OVERWORLD, far.0, far.1)),
        "an unknown world answers the unloaded-column `None`"
    );
    assert_eq!(
        with_api(&mut srv, |api| api.r().safe_spawn(UNKNOWN, far.0, far.1)),
        with_api(&mut srv, |api| api.r().safe_spawn(OVERWORLD, far.0, far.1)),
        "an unknown world answers the unloaded-column fallback"
    );
    assert_eq!(
        with_api(&mut srv, |api| api.r().biome_at(UNKNOWN, pos)),
        "minecraft:plains",
        "an unknown world answers the plains fallback"
    );
    assert_eq!(
        with_api(&mut srv, |api| api.r().temperature_at(UNKNOWN, pos)),
        0.6,
        "the unknown temperature is the plains fallback"
    );
}
