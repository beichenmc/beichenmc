//! `/tick` through the server (`TickCommand`).
//!
//! Two things are under test: the command's own messages and state changes
//! (`Server.tickrate`, driven by `ServerTickRateManager` and the `TickRateManager`
//! it reflects, announced with `ClientboundTickingStatePacket` and
//! `ClientboundTickingStepPacket`), and the loop behaviour those states drive — a frozen
//! server stops its day clock and its entities, `step` gives back exactly the
//! requested ticks, and rate changes the pace. The default state must behave
//! exactly as before `/tick` existed, which the last case pins.

use beichen_player::entity::store::EntityKind;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "TickCmd";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn as_player(srv: &mut TestServer, line: &str) -> String {
    let eid = srv.eid(N);
    srv.server.run_command(Some(eid), N, line, 4)
}

/// Wait for the latest `P` the client has journalled to satisfy `f`, ticking
/// the server between attempts: the writer flushes asynchronously, so a packet
/// queued by a command can still be behind the one the join queued.
fn wait_for<P: beichen_testkit::Wire>(
    c: &mut FakeClient,
    srv: &mut TestServer,
    f: impl Fn(&P) -> bool,
) -> P {
    for _ in 0..200 {
        if let Some(p) = c.last::<P>() {
            if f(&p) {
                return p;
            }
        }
        c.sync(srv, 1);
    }
    panic!("the expected packet never arrived");
}

/// The chat lines the player has received so far, flattened.
fn chat(c: &mut FakeClient, srv: &mut TestServer) -> Vec<String> {
    c.sync(srv, 2);
    c.all::<up::SystemChat>().iter().map(|s| s.content.to_plain()).collect()
}

#[test]
fn rate_sets_the_target_and_broadcasts_the_state() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("tick rate 5");
    assert!(out.contains("Set the target tick rate to 5.0 per second"), "{out}");
    assert_eq!(srv.server.core.tickrate.tickrate, 5.0);
    // `ServerTickRateManager.setTickRate` → `updateStateToClients`.
    let state = wait_for::<up::TickingState>(&mut c, &mut srv, |s| s.tick_rate == 5.0);
    assert_eq!(state.tick_rate, 5.0);
    assert!(!state.frozen);

    // A fractional rate keeps one decimal in the message (`%.1f`).
    let out = srv.cmd("tick rate 2.5");
    assert!(out.contains("Set the target tick rate to 2.5 per second"), "{out}");

    // `FloatArgumentType.floatArg(1.0F, 10000.0F)` bounds.
    let out = srv.cmd("tick rate 0.5");
    assert!(!out.contains("Set the target tick rate"), "{out}");
    let out = srv.cmd("tick rate 20000");
    assert!(!out.contains("Set the target tick rate"), "{out}");
    // The refused values left the rate alone.
    assert_eq!(srv.server.core.tickrate.tickrate, 2.5);
}

#[test]
fn freeze_stops_the_day_clock_and_entities_and_unfreeze_resumes_them() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("tick freeze");
    assert!(out.contains("The game is frozen"), "{out}");
    let state = wait_for::<up::TickingState>(&mut c, &mut srv, |s| s.frozen);
    assert!(state.frozen);

    // The day clock is gated on `runsNormally` (`ServerLevel`).
    let out = srv.cmd("gamerule advance_time true");
    assert!(out.contains("advance_time is") && out.contains("set to true"), "the rule is on: {out}");
    srv.tick_n(2);
    let frozen_time = srv.server.overworld().world.level_dat.time_of_day;
    srv.tick_n(5);
    assert_eq!(srv.server.overworld().world.level_dat.time_of_day, frozen_time, "the clock is frozen");

    // An entity spawned before the freeze does not tick: its `tick_count` stays.
    srv.cmd("tick unfreeze");
    srv.cmd("summon minecraft:armor_stand 2.5 201 2.5 {NoGravity:1b}");
    srv.tick_n(2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind == EntityKind::ArmorStand)
        .map(|e| e.tick_count)
        .unwrap_or(0);
    srv.cmd("tick freeze");
    srv.tick_n(3);
    let after = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind == EntityKind::ArmorStand)
        .map(|e| e.tick_count)
        .unwrap_or(0);
    assert_eq!(after, eid, "a frozen entity does not tick");

    srv.cmd("tick unfreeze");
    srv.tick_n(3);
    let resumed = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind == EntityKind::ArmorStand)
        .map(|e| e.tick_count)
        .unwrap_or(0);
    assert!(resumed > after, "the entity ticks again after unfreeze: {resumed} vs {after}");
}

#[test]
fn step_requires_a_frozen_game_and_runs_exactly_the_requested_ticks() {
    let (mut srv, mut c) = boot();
    // Not frozen: `stepGameIfPaused` refuses.
    let out = as_player(&mut srv, "tick step 5");
    assert!(out.contains("Unable to step the game - the game must be frozen first"), "{out}");

    srv.cmd("tick freeze");
    c.sync(&mut srv, 2);
    c.clear_journal();
    let out = as_player(&mut srv, "tick step 5");
    assert!(out.is_empty() || !out.contains("Unable to step"), "{out}");
    // `ServerTickRateManager.stepGameIfPaused`: the budget is set before any
    // further tick, so read it here (the chat sync below ticks the server).
    assert_eq!(srv.server.core.tickrate.frozen_ticks_to_run, 5);
    let lines = chat(&mut c, &mut srv);
    assert!(lines.iter().any(|l| l.contains("Stepping 5 tick(s)")), "{lines:?}");
    // `updateStepTicks` sent the budget as it was set.
    let step = c.last::<up::TickingStep>().expect("a ticking-step packet");
    assert_eq!(step.tick_steps, 5);

    // Five ticks of game elements run, then the gate closes again. The
    // `chat` sync above already ticked the server, which spends part of any
    // step budget, so the step is re-issued for the count.
    srv.cmd("tick step 5");
    assert_eq!(srv.server.core.tickrate.frozen_ticks_to_run, 5);
    let mut ran = 0;
    for _ in 0..5 {
        srv.tick();
        if srv.server.core.tickrate.runs_normally() {
            ran += 1;
        }
    }
    assert_eq!(ran, 5, "exactly the stepped ticks ran");
    srv.tick();
    assert!(!srv.server.core.tickrate.runs_normally(), "the gate closed after the step budget");

    // `step stop` clears the budget; a second stop reports no step in progress.
    srv.cmd("tick step 10");
    let out = as_player(&mut srv, "tick step stop");
    assert!(!out.contains("No tick step in progress"), "{out}");
    assert_eq!(srv.server.core.tickrate.frozen_ticks_to_run, 0);
    let out = as_player(&mut srv, "tick step stop");
    assert!(out.contains("No tick step in progress"), "{out}");
}

#[test]
fn sprint_runs_the_schedule_and_stop_reports_an_interruption() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("tick sprint 1s");
    assert!(out.contains("The game is sprinting"), "{out}");
    // `TimeArgument` `1s` = 20 ticks.
    assert_eq!(srv.server.core.tickrate.scheduled_current_sprint_ticks, 20);
    assert!(srv.server.core.tickrate.is_sprinting());

    // A second sprint interrupts the first (`requestGameToSprint` returns true).
    let out = srv.cmd("tick sprint 1s");
    assert!(out.contains("Interrupted the current tick sprint"), "{out}");

    // `sprint stop` finishes it and reports.
    let out = srv.cmd("tick sprint stop");
    assert!(!out.contains("No tick sprint in progress"), "{out}");
    assert!(!srv.server.core.tickrate.is_sprinting());
    // The report is a system chat packet that reaches the client a few ticks after the stop (the client-view ferry), so
    // wait on the chat itself, bounded, rather than a fixed sync.
    let report = |c: &FakeClient| {
        c.all::<up::SystemChat>().iter().any(|s| {
            let t = s.content.to_plain();
            t.contains("Sprint completed with") && t.contains("ms per tick")
        })
    };
    c.until(&mut srv, "the sprint report chat", 400, report);

    let out = srv.cmd("tick sprint stop");
    assert!(out.contains("No tick sprint in progress"), "{out}");
}

#[test]
fn query_reports_the_running_state_rate_and_percentiles() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 1);
    let out = srv.cmd("tick query");
    assert!(out.contains("The game is running normally"), "{out}");
    assert!(out.contains("Target tick rate: 20.0 per second."), "{out}");
    assert!(out.contains("Percentiles: P50: "), "{out}");
    assert!(out.contains(" P95: ") && out.contains(" P99: "), "{out}");

    srv.cmd("tick freeze");
    let out = srv.cmd("tick query");
    assert!(out.contains("The game is frozen"), "{out}");

    srv.cmd("tick unfreeze");
    srv.cmd("tick rate 10");
    let out = srv.cmd("tick query");
    assert!(out.contains("Target tick rate: 10.0 per second."), "{out}");
    assert!(out.contains("(Target: 100.0ms)"), "{out}");
}

/// The default state is the pre-`/tick` loop: 50 ms pace, game elements on,
/// nothing frozen or sprinting, and a tick that changes none of it. This is
/// the byte-identical-behaviour gate the pacing loop relies on.
#[test]
fn the_default_state_keeps_the_twenty_tps_behaviour() {
    let (mut srv, _c) = boot();
    use beichen_server::tickrate::TickRateManager;
    let default = TickRateManager::default();
    assert_eq!(default.pace(), beichen_server::tick::TICK);
    assert_eq!(srv.server.core.tickrate.pace(), beichen_server::tick::TICK);
    assert!(srv.server.core.tickrate.runs_normally());
    assert!(!srv.server.core.tickrate.is_frozen);
    assert!(!srv.server.core.tickrate.is_sprinting());

    // A tick leaves the state untouched and keeps the world simulation running.
    let out = srv.cmd("gamerule advance_time true");
    assert!(out.contains("advance_time is") && out.contains("set to true"), "the rule is on: {out}");
    let before = srv.server.overworld().world.level_dat.time_of_day;
    srv.tick();
    assert!(srv.server.core.tickrate.runs_normally());
    assert_eq!(srv.server.overworld().world.level_dat.time_of_day, before + 1);
}

#[test]
fn rate_is_bounded_and_sprint_stop_reports_when_idle() {
    let (mut srv, _c) = boot();
    let before = srv.server.core.tickrate.tickrate;
    // `floatArg(1.0F, 10000.0F)` (`TickCommand`): out-of-range values are
    // argument errors and leave the manager alone.
    let low = srv.cmd("tick rate 0.5");
    assert!(low.contains("0.5") && !low.contains("Set the target tick rate"), "low rate: {low}");
    let high = srv.cmd("tick rate 10001");
    assert!(high.contains("10001") && !high.contains("Set the target tick rate"), "high rate: {high}");
    assert_eq!(srv.server.core.tickrate.tickrate, before, "an invalid rate changed the manager");

    // `stopSprinting` with no sprint running reports its own failure line.
    let idle = as_player(&mut srv, "tick sprint stop");
    assert!(idle.contains("No tick sprint in progress"), "idle sprint stop: {idle}");

    // `step <time>` rounds through `TimeArgument.time(1)` and rejects 0.
    let zero = as_player(&mut srv, "tick step 0.01t");
    assert!(!zero.is_empty(), "a sub-tick step must be rejected");
}

/// `TickCommand.setTickingRate` (`TickCommand`): the reply is `String.format("%.1f", rate)`, which Java rounds HALF_UP
/// on the float's decimal form (12.25 reads 12.3), and the command returns `(int)rate` for `execute store`.
#[test]
fn tick_rate_reply_rounds_half_up_and_returns_the_int_rate() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add tickobj dummy");
    let out = srv.cmd("tick rate 12.25");
    assert!(out.contains("Set the target tick rate to 12.3 per second"), "{out}");
    srv.cmd(&format!("execute store result score {N} tickobj run tick rate 25.5"));
    assert_eq!(srv.server.players.scoreboard.score(N, "tickobj").map(|s| s.value), Some(25));
}
