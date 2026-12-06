//! Bug sheet row 8: "the day/night cycle feels too fast".
//!
//! Vanilla 26.2 keeps ONE day clock per `world_clock` registry entry, owned by
//! `ServerClockManager`:
//! - `ServerClockManager.tick` runs `ClockInstance.tick` for every clock while
//!   the global `advance_time` gamerule is on
//!   (`ServerClockManager`), and `ClockInstance.tick` adds the
//!   `rate` to `partialTick` and carries whole ticks into `totalTicks`
//!   . At the default rate 1.0 that is exactly one tick of advance
//!   per server tick, so a full day+night is 24000 ticks = 20 real minutes.
//! - `ClientboundSetTimePacket` carries `gameTime` (the world AGE, always
//!   advancing) plus one `ClockNetworkState(totalTicks, partialTick, rate)` per
//!   clock (`ClientboundSetTimePacket`,
//!   `ClockNetworkState`). `packNetworkState` reports `rate = 0` when
//!   `advance_time` is off, which freezes the CLIENT's copy
//!   (`ServerClockManager`).
//!
//! The port's `day_time_wire` used to report
//! `level_dat.time_of_day + tick_count`. `day_time_tick` already advances
//! `time_of_day` once per tick, so the wire clock moved TWO ticks for every one
//! tick of playback: a 24000-tick day arrived in 10 minutes. The server's own
//! environment queries (eyeblossom, cat gifts, bees, creaking) read
//! `time_of_day` directly and stayed correct, which is why only the client's
//! clock looked wrong — the exact shape of the bug report.
//!
//! These tests measure a SUSTAINED run off the real `SetTime` stream, not a
//! single packet: a one-step diff of the clock list matches vanilla even with
//! the doubling in place (both sides advance), so only the rate over many ticks
//! exposes it.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "DayCyc";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// The newest `SetTime` the client received, as `(game_time, clock total,
/// partial_tick, rate)` for the overworld clock.
///
/// `game_time` rides EVERY `SetTime` (the 20-tick resend refreshes it), but the
/// clock map does not: the resend carries `Map.of()` and only a state change or
/// a full sync lists a clock (`MinecraftServer.forceGameTimeSynchronization`,
/// `MinecraftServer`; `ServerClockManager.modifyClock`).
/// So the clock half is read from the newest packet that actually carries one —
/// the client keeps its last known clock across an empty frame. A test that
/// needs the LIVE value forces a state change with `/time add 0`, which vanilla
/// broadcasts with the unchanged total (`TimeCommand.addTime`).
fn last_set_time(c: &FakeClient) -> (i64, i64, i64, f32) {
    let packets: Vec<wp::SetTime> = c.all::<wp::SetTime>();
    let newest = packets.last().expect("a SetTime packet reached the client");
    let overworld = mc_data::synced::entry_id("minecraft:world_clock", "minecraft:overworld")
        .map(i32::from)
        .unwrap_or(0);
    let clock = packets
        .iter()
        .rev()
        .find_map(|p| p.clocks.iter().find(|c| c.clock == overworld))
        .expect("some SetTime carries the overworld clock");
    (newest.game_time, clock.total_ticks, clock.partial_tick as i64, clock.rate)
}

/// Force a fresh single-clock `SetTime` (a `/time add 0` state change) and read
/// it: the only way to observe the live clock now that the resend carries none.
fn fresh_clock(srv: &mut TestServer, c: &mut FakeClient) -> (i64, i64, i64, f32) {
    let before = c.all::<wp::SetTime>().len();
    srv.cmd("time add 0");
    // The broadcast is a tick task, so wait for it rather than assuming a fixed
    // tick count: under parallel load it lands a tick or two later.
    c.until(srv, "the `time add 0` clock broadcast", 200, |c| {
        c.all::<wp::SetTime>().len() > before
            && c.all::<wp::SetTime>().into_iter().skip(before).any(|p| !p.clocks.is_empty())
    });
    let p = c
        .all::<wp::SetTime>()
        .into_iter()
        .skip(before)
        .next_back()
        .expect("`time add 0` broadcasts the clock (TimeCommand.addTime)");
    let overworld = mc_data::synced::entry_id("minecraft:world_clock", "minecraft:overworld")
        .map(i32::from)
        .unwrap_or(0);
    let clock = p
        .clocks
        .iter()
        .find(|c| c.clock == overworld)
        .expect("the state-change packet lists the overworld clock");
    (p.game_time, clock.total_ticks, clock.partial_tick as i64, clock.rate)
}

/// The server's own day clock (`LevelData.dayTime` = `ClockInstance.totalTicks`).
fn time_of_day(srv: &TestServer) -> i64 {
    srv.server.overworld().world.level_dat.time_of_day
}

/// The bug: over a sustained run the wire clock must advance ONE tick per server
/// tick, and the value it reports must equal the server's own clock — not the
/// clock plus the world age.
#[test]
fn the_wire_day_clock_advances_once_per_tick() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Start from a known phase so a wrap cannot confuse the delta.
    srv.cmd("time set 1000");
    c.sync(&mut srv, 4);

    let server_ticks0 = srv.server.core.tick_count as i64;
    let clock0 = time_of_day(&srv);
    // A sustained window: 400 ticks = one step of the 24000-tick day per 60,
    // far too long for a rounding error to hide a doubling.
    c.sync(&mut srv, 400);
    let server_ticks1 = srv.server.core.tick_count as i64;
    let clock1 = time_of_day(&srv);
    let elapsed = server_ticks1 - server_ticks0;
    assert!(elapsed >= 400, "the harness really advanced: {elapsed}");

    // The server clock itself is right (this half always was).
    assert_eq!(
        clock1 - clock0,
        elapsed,
        "the server's own day clock advances once per tick"
    );

    // The resend carries no clock, so read the live value off a forced state
    // change (`/time add 0`), which is the only frame that lists it.
    let (_, wire_clock, _, rate) = fresh_clock(&mut srv, &mut c);
    assert_eq!(rate, 1.0, "advance_time on => rate 1.0 (ClockNetworkState)");
    assert_eq!(
        wire_clock, clock1,
        "the SetTime clock is the server's own LevelData.dayTime"
    );
    // The differential check that catches the doubling regardless of the
    // absolute phase: over the window the wire clock moved with the server's
    // own clock, not twice as far.
    let wire_delta = wire_clock - clock0;
    assert_eq!(
        wire_delta, elapsed,
        "the wired clock advances once per tick: {wire_delta} over {elapsed} ticks \
         (2x would be {})",
        elapsed * 2
    );
}

/// `gameTime` is the world AGE and keeps its own cadence (one per tick),
/// independent of `advance_time` (`ServerClockManager.getGameTime` →
/// `server.overworld().getGameTime()`; `ServerLevel`).
/// The doubling must not have been "fixed" by touching the age field.
#[test]
fn game_time_still_tracks_the_world_age() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let ticks0 = srv.server.core.tick_count as i64;
    let (age0, clock0, _, _) = fresh_clock(&mut srv, &mut c);
    c.sync(&mut srv, 200);
    let ticks1 = srv.server.core.tick_count as i64;
    let (age1, clock1, _, _) = fresh_clock(&mut srv, &mut c);

    assert_eq!(
        age1 - ticks1,
        age0 - ticks0,
        "game_time advances exactly with the world age"
    );
    assert_eq!(age1 - age0, ticks1 - ticks0, "one age tick per server tick");
    assert_eq!(
        clock1 - clock0,
        ticks1 - ticks0,
        "and the day clock keeps pace with it rather than leading"
    );
}

/// `advance_time false` freezes the clock and tells the client via `rate = 0`
/// (`ClockInstance.tick` is gated, `packNetworkState` reports `paused ? 0`) —
/// the client must not roll the clock forward on its own.
#[test]
fn a_stopped_clock_reports_rate_zero_and_does_not_move() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("time set 6000");
    srv.cmd("gamerule advance_time false");
    c.sync(&mut srv, 4);

    // Let the periodic resend carry the new rate before reading it.
    c.sync(&mut srv, 25);
    let clock0 = time_of_day(&srv);
    let (_, wire0, _, rate) = last_set_time(&c);
    assert_eq!(rate, 0.0, "a stopped clock reports rate 0.0");
    assert!(
        (clock0 - 20..=clock0).contains(&wire0),
        "and reports the frozen total (server {clock0}, wire {wire0})"
    );

    c.sync(&mut srv, 100);
    assert_eq!(
        time_of_day(&srv),
        clock0,
        "the server clock does not move with advance_time off"
    );
    let (_, wire1, _, rate1) = last_set_time(&c);
    assert_eq!(rate1, 0.0, "rate stays 0");
    assert_eq!(wire1, wire0, "and the reported total stays frozen");
}

/// The client is handed the clock on join (`dimension/mod.rs` sends
/// `set_time` inside the join sequence) and that first packet must already
/// carry the server's own value — a doubling here would put the player in the
/// wrong phase on arrival.
#[test]
fn the_join_packet_carries_the_servers_clock() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("time set 13000");
    let set_at = srv.server.core.tick_count;
    let c = FakeClient::connect(&mut srv, "DayJoin");
    srv.tp("DayJoin", 0.5, 201.0, 0.5);
    let (_, wire, _, rate) = last_set_time(&c);
    // `time set 13000` then the join: the clock reads 13000 plus the ticks the world ran since the set. How many
    // ticks the connect takes depends on the host's load, so the bound is the server's own tick count since the set,
    // not a constant. Anything above it would mean the wire value carries the world age as well.
    let ticks = (srv.server.core.tick_count - set_at) as i64;
    assert!(
        (13000..=13000 + ticks).contains(&wire),
        "the join packet reports the current clock (13000 + the {ticks} ticks since the set), got {wire}"
    );
    assert_eq!(rate, 1.0, "and a live rate");
}

// ---------------------------------------------------------------------------
// The CLOCK LIST each `set_time` carries (packet_diff `daycycle`, 26.3)
// ---------------------------------------------------------------------------
//
// `ClientboundSetTimePacket` carries `Map<Holder<WorldClock>, ClockNetworkState>`
// and WHICH clocks ride which packet is part of the contract
// (`ServerClockManager`):
//
// * a JOIN sends the full sync — every registered clock, registry order
//   (`createFullSyncPacket`; `PlayerList.sendLevelInfo`,
//   `PlayerList`); `world_clock` is `overworld` = 0, `the_end` = 1;
// * a state CHANGE sends ONE clock (`modifyClock`);
// * the periodic 20-tick resend sends an EMPTY map
//   (`MinecraftServer.forceGameTimeSynchronization`,
//   `MinecraftServer`).
//
// Oracle measurement (dedicated 26.3 oracle on 25570, packet_diff `daycycle`,
// 2026-10-30/31): `join` → `clockIds: [0, 1]`; `time set 6000` →
// `[{"id":0,"totalTicks":6000,"partialTick":0,"rate":1}]`; the 20-tick resend →
// `clockIds: []`. The port sent a single always-overworld entry with a
// non-empty map, i.e. `[0]` where vanilla sends `[0, 1]` and `[0]` where vanilla
// sends `[]`.

/// `minecraft:world_clock` is a SYNCED registry (the server sends it on join),
/// so its ids come from `synced::entry_id` — the same call the server-side
/// `world_clock_id` helper makes.
fn clock_id(name: &str) -> i32 {
    i32::from(
        mc_data::synced::entry_id("minecraft:world_clock", name)
            .unwrap_or_else(|| panic!("{name} is in the world_clock registry")),
    )
}

/// The join packet lists BOTH registered clocks, in registry order, each at its
/// own clock's ticks (overworld day time; the End clock is a separate timeline).
#[test]
fn the_join_packet_lists_every_clock() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, "ClkJoin");
    srv.tp("ClkJoin", 0.5, 201.0, 0.5);
    let first = c
        .all::<wp::SetTime>()
        .into_iter()
        .next()
        .expect("the join sequence sends set_time");
    let ids: Vec<i32> = first.clocks.iter().map(|c| c.clock).collect();
    assert_eq!(
        ids,
        vec![clock_id("minecraft:overworld"), clock_id("minecraft:the_end")],
        "createFullSyncPacket lists every world clock in registry order \
         (ServerClockManager): overworld 0, the_end 1"
    );
    // Each entry reports ITS clock's total; the overworld one is the level's own
    // day time (within the ticks the connect took).
    let day = srv.server.overworld().world.level_dat.time_of_day;
    let overworld = first.clocks.iter().find(|c| c.clock == clock_id("minecraft:overworld")).unwrap();
    assert!(
        (overworld.total_ticks - day).abs() < 200,
        "the overworld entry carries the level's day time: {} vs {day}",
        overworld.total_ticks
    );
    assert_eq!(overworld.rate, 1.0, "advance_time on => rate 1.0");
}

/// `/time set` changes ONE clock, so `modifyClock` sends a one-entry map — the
/// packet the oracle answers with `[{"id":0,…, "rate":1}]`.
#[test]
fn time_set_lists_only_the_clock_it_changed() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let before = c.all::<wp::SetTime>().len();
    // 13000, not 6000: `setup_platform` already set 6000, and vanilla's already-
    // at-time guard makes that a command FAILURE with no broadcast
    // (`TimeCommand.setTotalTicks`, `TimeCommand`).
    srv.cmd("time set 13000");
    c.sync(&mut srv, 4);
    let after: Vec<wp::SetTime> = c.all::<wp::SetTime>().into_iter().skip(before).collect();
    let changed = after
        .iter()
        .find(|p| !p.clocks.is_empty())
        .expect("`time set` answers with a clock entry (ServerClockManager.modifyClock)");
    let ids: Vec<i32> = changed.clocks.iter().map(|c| c.clock).collect();
    assert_eq!(ids, vec![clock_id("minecraft:overworld")], "one clock, the one that changed");
    let ow = &changed.clocks[0];
    assert_eq!(ow.total_ticks, 13000, "the new total as commanded");
    assert_eq!(ow.partial_tick, 0.0, "`/time set` zeroes the partial tick");
    assert_eq!(ow.rate, 1.0, "and keeps the live rate");
}

/// The 20-tick resend exists to refresh `gameTime`; it carries NO clock
/// (`Map.of()`, `MinecraftServer`), so a client's clock only
/// updates when the server changes it.
#[test]
fn the_periodic_resend_carries_no_clock() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Let any state-change packet drain, then watch a full resend interval.
    let before = c.all::<wp::SetTime>().len();
    c.sync(&mut srv, 45);
    let resent: Vec<wp::SetTime> = c.all::<wp::SetTime>().into_iter().skip(before).collect();
    assert!(!resent.is_empty(), "the 20-tick resend runs (gameTime must stay fresh)");
    for p in &resent {
        assert!(
            p.clocks.is_empty(),
            "the resend carries an empty clock map (`forceGameTimeSynchronization`), got {:?}",
            p.clocks.iter().map(|c| c.clock).collect::<Vec<_>>()
        );
    }
}
