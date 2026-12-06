//! The weather cycle end to end: `/weather` driving the real timers, the
//! `advance_weather` gamerule, the eased rain level and the client game
//! events, all through the server's own tick loop.
//!
//! Vanilla anchors: `WeatherCommand`,
//! `MinecraftServer.setWeatherParameters`,
//! `ServerLevel.advanceWeatherCycle`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "Wx";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    (srv, c)
}

fn weather(srv: &TestServer) -> beichen_world::state::WeatherData {
    srv.server.overworld().world.weather
}

/// The `GameEvent` packets of one id the client saw, in arrival order.
fn events(c: &FakeClient, id: u8) -> Vec<f32> {
    c.all::<wp::GameEvent>()
        .into_iter()
        .filter(|e| e.event == id)
        .map(|e| e.param)
        .collect()
}

/// `/weather rain 100` sets a 100-tick rain window with vanilla's exact field
/// layout — including `thunderTime = rainTime`, which is what
/// `setWeatherParameters` writes (`MinecraftServer`).
#[test]
fn the_weather_rain_command_sets_the_vanilla_fields() {
    let (mut srv, _c) = boot();
    srv.cmd("weather rain 100");
    let w = weather(&srv);
    assert!(w.raining, "the rain is on");
    assert!(!w.thundering, "/weather rain is not a thunderstorm");
    assert_eq!(w.clear_weather_time, 0, "no clear window");
    assert!((98..=100).contains(&w.rain_time), "the 100-tick rain (got {})", w.rain_time);
    assert_eq!(
        w.thunder_time, w.rain_time,
        "setWeatherParameters writes thunderTime = rainTime"
    );
}

/// `/weather thunder 600` starts rain AND thunder, and the rain level eases up
/// at 0.01 per tick while the client is told so (event 7).
#[test]
fn thunder_starts_both_and_the_level_eases_with_packets() {
    let (mut srv, mut c) = boot();
    srv.cmd("weather thunder 600");
    c.sync(&mut srv, 40);
    let w = weather(&srv);
    assert!(w.raining && w.thundering, "a thunderstorm is both");
    let lvl = srv.server.overworld().world.rain_level;
    assert!(
        (lvl - 0.4).abs() < 0.05,
        "40 ticks of rain at +0.01 = 0.4 (got {lvl})"
    );
    assert_eq!(
        srv.server.overworld().world.thunder_level,
        lvl,
        "thunder eases in lockstep here"
    );
    // The last level packet is in flight on the socket: the barrier waits until the journal holds every packet the
    // server has sent, and the comparison below is against the level the server holds at that point.
    c.barrier(&mut srv);
    let lvl = srv.server.overworld().world.rain_level;
    let rain_events = events(&c, 7);
    assert!(!rain_events.is_empty(), "RAIN_LEVEL_CHANGE (7) reaches the client");
    let last = *rain_events.last().unwrap();
    assert!(
        (last - lvl).abs() < 1e-3,
        "the last packet carries the live level ({last} vs {lvl})"
    );
}

/// START_RAINING (1) / STOP_RAINING (2) fire on a **natural** timer flip, once
/// each. Vanilla compares `wasRaining` at the top of `advanceWeatherCycle`
/// (`ServerLevel`) against the flag after the timers ran, so a
/// `/weather` command (which writes the flag directly, like
/// `setWeatherParameters`) does not itself produce the event — the visuals
/// reach the client through RAIN_LEVEL_CHANGE (7), which the earlier test
/// pins. A `clear 1` window ends with the pinned `rainTime = 1`, so the next
/// cycle flips the rain on for real.
#[test]
fn the_start_and_stop_events_fire_once_on_a_natural_flip() {
    let (mut srv, mut c) = boot();
    srv.cmd("weather clear 1");
    // Tick 1: the clear window decrements to 0 and pins rainTime to 1.
    // Tick 2: rainTime 1 -> 0 flips `raining` on -> START_RAINING.
    // The join itself already sent a STOP_RAINING (the trio), so count the
    // START events only.
    c.sync(&mut srv, 6);
    assert_eq!(events(&c, 1).len(), 1, "one START_RAINING on the flip");
    assert!(weather(&srv).raining, "the cycle turned the rain on");
    // Vanilla's clear-window arm pins `thunderTime` to 1 when the world was
    // NOT thundering (`ServerLevel`), so thunder flips on in the very
    // next cycle too — a "clear 1" is not a control that leaves thunder alone.
    assert!(
        weather(&srv).thundering,
        "the pinned thunderTime = 1 flips thunder on as well"
    );
}

/// The `advance_weather` gamerule: off freezes the timers, on resumes them.
#[test]
fn the_advance_weather_gamerule_freezes_the_timers() {
    let (mut srv, _c) = boot();
    srv.cmd("weather rain 500");
    srv.cmd("gamerule advance_weather false");
    let before = weather(&srv).rain_time;
    srv.tick_n(20);
    assert_eq!(
        weather(&srv).rain_time,
        before,
        "advance_weather off keeps rainTime"
    );
    srv.cmd("gamerule advance_weather true");
    srv.tick_n(20);
    assert!(
        weather(&srv).rain_time < before,
        "advance_weather on counts down again ({} -> {})",
        before,
        weather(&srv).rain_time
    );
}

/// `/weather clear` forces rain off and pins the timers 0-or-1, so the world
/// is genuinely clear (level easing to 0), not merely "raining=false".
#[test]
fn clear_forces_the_level_back_down() {
    let (mut srv, mut c) = boot();
    srv.cmd("weather rain 400");
    c.sync(&mut srv, 100);
    assert!(srv.server.overworld().world.rain_level > 0.5);
    srv.cmd("weather clear 400");
    c.sync(&mut srv, 120);
    let lvl = srv.server.overworld().world.rain_level;
    assert!(lvl < 0.5, "the rain level eases back down (got {lvl})");
    assert!(!weather(&srv).raining, "the rain flag is off");
}
