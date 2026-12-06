//! `Level.skyDarken` with the weather layers of `SKY_LIGHT_LEVEL`: rain and thunder darken the
//! sky for every reader of `World::sky_darken` (spawning light tests, mob-AI `isBrightOutside`,
//! phantom and patrol gates, bed `WHEN_DARK`, `FrostedIceBlock`, the daylight detector).
//!
//! Vanilla anchors: `Level.updateSkyBrightness` (`Level`) reading the layered
//! `SKY_LIGHT_LEVEL` attribute, whose base is 15.0 (`EnvironmentAttributes`), whose
//! timeline layer multiplies the day track's factor, and whose weather layers blend toward 4.0
//! by rain (`FloatWithAlpha(4.0, 0.3125)`, `WeatherAttributes`) and by thunder
//! (`FloatWithAlpha(4.0, 0.52734375)`) through `Mth.lerp` weights
//! `rainLevel - thunderLevel` and `thunderLevel * rainLevel` (`Level`,
//! `WeatherAttributes`). The layers exist only under `Level.canHaveWeather()`
//! (`EnvironmentAttributeSystem`, `Level`).
//!
//! The platform is stone at y=200 with air above (`setup_platform`), so `(0, 201, 0)` is an
//! open-sky cell: sky light 15, block light 0.

use beichen_testkit::TestServer;
use beichen_world::state::World;
use mc_data::math::BlockPos;

/// The open-sky noon cell on the platform.
const CELL: BlockPos = BlockPos::new(0, 201, 0);
/// `setup_platform`'s clock position: inside the day track's 1.0 plateau (133..11867), so the
/// timeline term alone darkens nothing.
const NOON: i64 = 6000;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Weather stays on the fixed clock position the assertions are written for; only the
    // weather eases, which is what this test is about.
    srv.cmd("gamerule advance_time false");
    // The light engine floods the freshly built platform: wait for the cell's chunk to be
    // resident with its sky light at 15, so the brightness assertions below measure the
    // darkening instead of a chunk that is not loaded yet (`sky_light_of` answers 15 for a
    // missing chunk).
    srv.tick_until("the platform cell is loaded under open sky", beichen_testkit::IO_WAIT_TICKS, |s| {
        let world = &s.overworld().world;
        world
            .chunk(mc_data::math::ChunkPos::new(CELL.x >> 4, CELL.z >> 4))
            .is_some()
            && beichen_world::blocks::misc::sky_light_of(world, CELL) == 15
    });
    srv
}

fn sky_darken(srv: &TestServer) -> i32 {
    srv.server.overworld().world.sky_darken()
}

/// `Level.getMaxLocalRawBrightness(pos)` (`LevelReader`) =
/// `getRawBrightness(pos, getSkyDarken())` = `max(blockLight, skyLight - skyDarken)`.
fn max_local_raw_brightness(srv: &TestServer, pos: BlockPos) -> i32 {
    let world = &srv.server.overworld().world;
    beichen_world::blocks::misc::block_light_of(world, pos)
        .max(beichen_world::blocks::misc::sky_light_of(world, pos) - world.sky_darken())
}

fn rain_level(srv: &TestServer) -> f32 {
    srv.server.overworld().world.rain_level
}

fn thunder_level(srv: &TestServer) -> f32 {
    srv.server.overworld().world.thunder_level
}

/// The whole weather cycle at noon, in vanilla's order: clear sky darkens nothing, full rain
/// darkens by 3, full thunder by 5, and a clear window brings the sky back.
///
/// The numbers are `15 - (int)skyLightLevel`. Full rain weighs `1.0` on a noon value of 15.0
/// toward `Mth.lerp(0.3125, 15.0, 4.0)` = 11.5625, so `skyDarken` = 3. At full thunder the rain
/// weight is `rainLevel - thunderLevel` = 0 and the thunder layer alone applies,
/// `Mth.lerp(0.52734375, 15.0, 4.0)` = 9.19921875, so `skyDarken` = 5 — also the value the
/// phantom gate needs at noon (`PhantomSpawner`: `getSkyDarken() >= 5`).
#[test]
fn sky_darken_follows_the_weather_at_noon() {
    let mut srv = boot();
    let noon = srv
        .server
        .overworld()
        .world
        .level_dat
        .time_of_day
        .rem_euclid(24000);
    assert!(
        (133..11867).contains(&noon),
        "fixture: the clock is in the day track's 1.0 plateau (got {noon})"
    );
    assert_eq!(sky_darken(&srv), 0, "a clear noon sky darkens nothing");
    assert_eq!(
        max_local_raw_brightness(&srv, CELL),
        15,
        "fixture: the open-sky cell reads full raw brightness (sky light 15, darken 0)"
    );

    // Rain eases up 0.01 a tick (`weather::ease`, `ServerLevel`), so 100 ticks to
    // full. Vanilla only adds the weather layers inside `canHaveWeather` and the overworld has it.
    srv.cmd("weather rain 3000");
    srv.tick_until("the rain reaches full level", 400, |s| {
        s.overworld().world.rain_level >= 1.0
    });
    assert_eq!(
        sky_darken(&srv),
        3,
        "full rain at noon darkens the sky by 3"
    );
    assert_eq!(
        max_local_raw_brightness(&srv, CELL),
        12,
        "the open-sky noon cell drops from 15 to 12 (sky light 15 - darken 3)"
    );

    // Thunder blends on top of the rain layer, so the level keeps raining while it eases up.
    srv.cmd("weather thunder 3000");
    srv.tick_until("the thunder reaches full level", 400, |s| {
        s.overworld().world.thunder_level >= 1.0
    });
    assert_eq!(rain_level(&srv), 1.0, "the storm still rains at full level");
    assert_eq!(thunder_level(&srv), 1.0, "the thunder reached full level");
    assert_eq!(
        sky_darken(&srv),
        5,
        "full thunder at noon darkens the sky by 5 (the phantom gate's threshold)"
    );
    assert_eq!(
        max_local_raw_brightness(&srv, CELL),
        10,
        "the open-sky noon cell drops to 10 under full thunder"
    );

    // The clear window eases both levels back down; the sky returns to its clear-noon value.
    srv.cmd("weather clear 3000");
    srv.tick_until("the weather eases back to clear", 400, |s| {
        let w = &s.overworld().world;
        w.rain_level <= 0.0 && w.thunder_level <= 0.0
    });
    assert_eq!(
        sky_darken(&srv),
        0,
        "clear weather restores the full noon sky"
    );
    assert_eq!(
        max_local_raw_brightness(&srv, CELL),
        15,
        "and the open-sky cell is back to 15"
    );
}

/// `Level.canHaveWeather` (`Level`) gates the weather layers: a dimension whose type
/// has no sky light or a ceiling, or that is the End, keeps the clear-sky number however much it
/// rains. The flag is resolved from the level folder's dimension key, so the booted nether and
/// end levels carry it false and the overworld true.
#[test]
fn a_level_that_cannot_have_weather_keeps_the_clear_sky_value() {
    // The dimension half of the gate, as the vanilla dimension types answer it.
    assert!(
        World::can_have_weather_of("minecraft:overworld"),
        "the overworld has weather"
    );
    assert!(
        !World::can_have_weather_of("minecraft:the_nether"),
        "the nether has no sky light and a ceiling"
    );
    assert!(
        !World::can_have_weather_of("minecraft:the_end"),
        "the end is excluded by dimension even though its type has sky light"
    );
    assert!(
        !World::can_have_weather_of("minecraft:overworld_caves"),
        "a ceiling excludes the caves type"
    );

    let mut srv = boot();
    for name in ["minecraft:the_nether", "minecraft:the_end"] {
        if let Some(id) = srv.server.level_by_dimension(name) {
            assert!(
                !srv.server.level(id).world.can_have_weather,
                "{name} must not have weather (resolved from its level folder)"
            );
        }
    }
    assert!(
        srv.server.overworld().world.can_have_weather,
        "the overworld world root can have weather"
    );

    // Full storm on a level that cannot have it: the value stays the clear-sky one.
    {
        let world = &mut srv.server.overworld_mut().world;
        world.level_dat.time_of_day = NOON;
        world.rain_level = 1.0;
        world.thunder_level = 1.0;
    }
    assert_eq!(
        sky_darken(&srv),
        5,
        "fixture: the storm darkens a weather level by 5"
    );
    srv.server.overworld_mut().world.can_have_weather = false;
    assert_eq!(
        sky_darken(&srv),
        0,
        "a level that cannot have weather ignores the rain and thunder levels"
    );
    srv.server.overworld_mut().world.can_have_weather = true;
}

/// Every caller of `World::sky_darken` sees the weather: the spawning light test, the
/// `isBrightOutside` state and `Level.isDarkOutside` all read this one value, so a full storm at
/// noon crosses the phantom gate (`>= 5`) and the bed rule (`>= 4`) while the daytime spawn
/// light test (`< 4`) fails. Pins the two thresholds on the live value, not on a copy.
#[test]
fn the_storm_crosses_the_spawn_and_phantom_thresholds_at_noon() {
    let mut srv = boot();
    let clear = sky_darken(&srv);
    assert!(
        clear < 4,
        "a clear noon sky is bright for the spawn light test ({clear})"
    );
    srv.cmd("weather thunder 3000");
    srv.tick_until("the storm reaches full level", 400, |s| {
        s.overworld().world.thunder_level >= 1.0
    });
    let storm = sky_darken(&srv);
    assert!(
        storm >= 5,
        "a full storm at noon passes the phantom gate (>= 5), got {storm}"
    );
    assert!(
        storm >= 4,
        "and reads dark for `isDarkOutside` (>= 4), got {storm}"
    );
}
