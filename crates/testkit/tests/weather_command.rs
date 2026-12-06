//! `/weather <clear|rain|thunder> [duration]` (`WeatherCommand`).
//!
//! Vanilla's tree has three literals, each with a bare execute (the default
//! duration distribution) and a `TimeArgument.time(1)` duration child, and
//! `setWeatherParameters(clearTime, weatherTime, raining, thundering)` sets
//! the level's `rainTime`/`thunderTime` plus the flags.
//!
//! The port had a single free-form `weather <word>` that only echoed its
//! argument: it never touched the weather state, and `weather rain 1000` was
//! "Unknown or incomplete command".

use beichen_testkit::TestServer;

const N: &str = "WxBot";

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd(&format!("op {N}"));
    srv
}

/// Each literal replies with its own key and sets the matching flags.
#[test]
fn each_type_sets_its_flags_and_reply_key() {
    let mut srv = boot();
    assert_eq!(srv.cmd("weather clear"), "Set the weather to clear");
    let w = srv.server.overworld().world.weather;
    assert!(!w.raining && !w.thundering);

    assert_eq!(srv.cmd("weather rain"), "Set the weather to rain");
    let w = srv.server.overworld().world.weather;
    assert!(w.raining && !w.thundering);

    assert_eq!(
        srv.cmd("weather thunder"),
        "Set the weather to rain and thunder"
    );
    let w = srv.server.overworld().world.weather;
    assert!(w.raining && w.thundering);
}

/// The duration child sets `rainTime` (and `thunderTime` for thunder).
#[test]
fn the_duration_child_sets_the_timers() {
    let mut srv = boot();
    assert_eq!(srv.cmd("weather rain 1000"), "Set the weather to rain");
    // `setWeatherParameters(0, 1000, true, false)` writes `thunderTime =
    // rainTime` (`MinecraftServer`) even when not thundering —
    // vanilla mirrors the one `weatherTime` argument into both fields.
    let w = srv.server.overworld().world.weather;
    assert_eq!(w.rain_time, 1000);
    assert_eq!(w.thunder_time, 1000);
    assert!(w.raining && !w.thundering);

    assert_eq!(
        srv.cmd("weather thunder 200"),
        "Set the weather to rain and thunder"
    );
    // `setWeatherParameters(0, 200, true, true)` — the same mirroring, now
    // with both flags set.
    let w = srv.server.overworld().world.weather;
    assert_eq!(w.rain_time, 200);
    assert_eq!(w.thunder_time, w.rain_time);

    // The `t`/`s`/`d` suffixes go through `TimeArgument`.
    assert_eq!(srv.cmd("weather rain 1d"), "Set the weather to rain");
    assert_eq!(srv.server.overworld().world.weather.rain_time, 24000);
}

/// The bare form samples the default distribution rather than leaving the
/// timer at 0 (`getDuration` → `IntProvider.sample`).
#[test]
fn the_bare_form_arms_a_default_duration() {
    let mut srv = boot();
    srv.cmd("weather rain");
    // `ServerLevel.RAIN_DURATION = UniformInt.of(12000, 24000)`
    // (`ServerLevel`).
    let rain_time = srv.server.overworld().world.weather.rain_time;
    assert!(
        (12_000..=24_000).contains(&rain_time),
        "rainTime {rain_time} outside RAIN_DURATION"
    );
    // `thunder` re-arms rainTime from `THUNDER_DURATION`.
    srv.cmd("weather thunder");
    let rain_time = srv.server.overworld().world.weather.rain_time;
    assert!(
        (3_600..=15_600).contains(&rain_time),
        "thunder's rainTime {rain_time} outside THUNDER_DURATION"
    );
}

/// `TimeArgument.time(1)` — 0 ticks is `argument.time.tick_count_too_low`, and
/// an unknown type is a dispatch miss.
#[test]
fn bounds_and_unknown_types() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd("weather rain 0"),
        "The tick count must not be less than 1: found 0...her rain 0<--[HERE]"
    );
    // No literal takes `hail` after `weather`: `dispatcherUnknownArgument` (vanilla 26.2, 2026-10-25).
    assert_eq!(srv.cmd("weather hail"), "Incorrect argument for commandweather hail<--[HERE]");
}
