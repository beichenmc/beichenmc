//! `/time` on the 26.2 clock tree (`TimeCommand`).
//!
//! 26.2 replaced the pre-clock shape — `set <value|day|night|noon|midnight>`
//! and `query <daytime|gametime|day>` — with world clocks: `/time
//! <set|add|query|pause|resume|rate>` acts on the dimension's default clock and
//! `/time of <clock> …` on an explicit one. `daytime` and the `day`/`night`
//! literals no longer exist anywhere in the tree, and the old
//! `doDaylightCycle` rule is `minecraft:advance_time`
//! (`GameRuleRegistryFix` renames it on load).
//!
//! The port had only `set <number>` and `query gametime`, with the raw
//! `format!` output ("Set the time to N") rather than the translation keys.

use beichen_testkit::TestServer;

const N: &str = "TimeBot";

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd(&format!("op {N}"));
    srv
}

/// `set` writes the clock's total ticks and replies with
/// `commands.time.set.absolute` ("Set %s to %s tick(s)").
#[test]
fn set_writes_the_clock_and_uses_the_translation_key() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd("time set 1000"),
        "Set minecraft:overworld to 1000 tick(s)"
    );
    assert_eq!(srv.server.overworld().world.level_dat.time_of_day, 1000);
    // `TimeArgument.time()` — the `t`/`s`/`d` suffixes.
    assert_eq!(srv.cmd("time set 0t"), "Set minecraft:overworld to 0 tick(s)");
    assert_eq!(
        srv.cmd("time set 1s"),
        "Set minecraft:overworld to 20 tick(s)"
    );
    assert_eq!(
        srv.cmd("time set 1d"),
        "Set minecraft:overworld to 24000 tick(s)"
    );
}

/// `add` reads the clock, adds, and replies with the same key
/// (`TimeCommand.addTime` sends `set.absolute`).
#[test]
fn add_is_relative_and_accepts_units_and_negatives() {
    let mut srv = boot();
    srv.cmd("time set 1000");
    assert_eq!(
        srv.cmd("time add 1d"),
        "Set minecraft:overworld to 25000 tick(s)"
    );
    assert_eq!(srv.server.overworld().world.level_dat.time_of_day, 25000);
    // `TimeArgument.time(-2147483648)` — a negative delta is legal for `add`.
    assert_eq!(
        srv.cmd("time add -100"),
        "Set minecraft:overworld to 24900 tick(s)"
    );
    // …but not for `set` (`TimeArgument.time()`, minimum 0): the token falls to the
    // time-marker sibling, which names the missing identifier (vanilla 26.3 `TimeCommand`).
    assert_eq!(
        srv.cmd("time set -5"),
        "Time marker minecraft:-5 does not exist for clock minecraft:overworld"
    );
    // `ServerClockManager.moveToTimeMarker` NOT_MOVED (TimeCommand): a clock already on the
    // marker fails with `ERROR_ALREADY_AT_TIME_MARKER`; the first `set day` moves it to 1000.
    srv.cmd("time set day");
    assert_eq!(
        srv.cmd("time set day"),
        "Clock minecraft:overworld is already at time marker minecraft:day"
    );
}

/// `query gametime` reports the game time, `query time` the clock's total
/// ticks (`commands.time.query.gametime` / `.query.absolute`).
#[test]
fn query_gametime_and_time_use_their_own_keys() {
    let mut srv = boot();
    srv.cmd("time set 6000");
    let gt = srv.cmd("time query gametime");
    assert!(gt.starts_with("The game time is "), "{gt}");
    assert!(gt.ends_with(" tick(s)"), "{gt}");
    assert_eq!(
        srv.cmd("time query time"),
        "Clock minecraft:overworld is at 6000 tick(s)"
    );
}

/// `pause`/`resume`/`rate` change the overworld clock's own run state (`ServerClockManager.setPaused`,
/// `setRate`), not the `advance_time` rule; the `rate` reply is `commands.time.rate`.
#[test]
fn pause_resume_and_rate() {
    let mut srv = boot();
    assert_eq!(srv.cmd("time pause"), "Paused clock minecraft:overworld");
    assert!(srv.server.overworld().world.level_dat.overworld_run.paused, "the clock is paused");
    assert!(
        beichen_world::gamerules::get_bool(&srv.server.core.gamerules, beichen_world::gamerules::rules::ADVANCE_TIME),
        "pause leaves advance_time alone"
    );
    assert_eq!(srv.cmd("time resume"), "Resumed clock minecraft:overworld");
    assert!(!srv.server.overworld().world.level_dat.overworld_run.paused);
    assert_eq!(srv.cmd("time rate 2"), "Clock minecraft:overworld will now advance at 2.0x normal rate");
    assert_eq!(srv.server.overworld().world.level_dat.overworld_run.rate, 2.0);
    // `setRate` (TimeCommand): the clock already at that rate is `ERROR_ALREADY_SAME_RATE`.
    assert_eq!(srv.cmd("time rate 2"), "Clock minecraft:overworld is already advancing at 2.0x normal rate");
    // `FloatArgumentType.floatArg(1.0E-5F, 1000.0F)` — `argument.float.big`, a parse error
    // with the cursor at the argument's start.
    assert_eq!(
        srv.cmd("time rate 2000"),
        "Float must not be more than 1000.0: found 2000.0time rate 2000<--[HERE]"
    );
}

/// `setPaused` (TimeCommand): pausing a paused clock and resuming a running one
/// refuse with the clock's name, and leave the clock's state as it was.
#[test]
fn pause_and_resume_refuse_a_clock_already_in_that_state() {
    let mut srv = boot();
    assert_eq!(srv.cmd("time resume"), "Clock minecraft:overworld is already running");
    assert_eq!(srv.cmd("time pause"), "Paused clock minecraft:overworld");
    assert_eq!(srv.cmd("time pause"), "Clock minecraft:overworld is already paused");
    assert!(srv.server.overworld().world.level_dat.overworld_run.paused);
}

/// The pre-clock spellings are gone: `daytime` is an unknown timeline, `day` a timeline in
/// `query` and a time marker in `set` (vanilla 26.2 text, 2026-10-25).
#[test]
fn the_pre_clock_spellings_do_not_exist() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd("time query daytime"),
        "Can't find element 'minecraft:daytime' of type 'minecraft:timeline'...ry daytime<--[HERE]"
    );
    assert!(srv.cmd("time query day").starts_with("Timeline minecraft:day is at "));
    assert_eq!(srv.cmd("time set day"), "Set minecraft:overworld to time marker minecraft:day");
}

/// `/time of <clock>` carries the full clock tree (`TimeCommand.addClockNodes`) against an
/// explicit world clock; a bare `query` is incomplete (vanilla 26.2 text, 2026-10-25).
#[test]
fn time_of_an_explicit_clock() {
    let mut srv = boot();
    srv.cmd("time set 3000");
    assert_eq!(
        srv.cmd("time of minecraft:overworld query time"),
        "Clock minecraft:overworld is at 3000 tick(s)"
    );
    assert_eq!(
        srv.cmd("time of overworld query day"),
        "Timeline minecraft:day is at 3000 tick(s)"
    );
    assert_eq!(
        srv.cmd("time of minecraft:overworld query"),
        "Unknown or incomplete command. See below for error...orld query<--[HERE]"
    );
    assert_eq!(
        srv.cmd("time of minecraft:overworld pause"),
        "Paused clock minecraft:overworld"
    );
    assert_eq!(
        srv.cmd("time of overworld set 1"),
        "Set minecraft:overworld to 1 tick(s)"
    );
}

/// `query <timeline>` reports the timeline's position and
/// `query <timeline> repetition` the cycle count.
#[test]
fn timeline_queries() {
    let mut srv = boot();
    srv.cmd("time set 30000");
    assert_eq!(
        srv.cmd("time query day"),
        "Timeline minecraft:day is at 6000 tick(s)"
    );
    // `moon` repeats every eight days (`24000 * MoonPhase.COUNT`).
    assert_eq!(
        srv.cmd("time query moon repetition"),
        "Timeline minecraft:moon has passed 0 repetition(s)"
    );
    assert_eq!(srv.cmd("time query moon"), "Timeline minecraft:moon is at 30000 tick(s)");
}

/// `/time of <clock>` acts on that clock only (`TimeCommand`, `ServerClockManager`):
/// set, add and query read the end clock's total, and the overworld keeps its own. Every timeline belongs to
/// the overworld clock (`Timelines`), so a timeline query on the end clock is refused
/// (`TimeCommand.queryTimelineTicks`, `commands.time.wrong_timeline_for_clock`), and the day
/// timeline's time markers do not exist for it (`Timelines`).
#[test]
fn time_of_the_end_clock_is_its_own_clock() {
    let mut srv = boot();
    let overworld = srv.cmd("time query time");
    assert_eq!(srv.cmd("time of minecraft:the_end set 1000"), "Set minecraft:the_end to 1000 tick(s)");
    assert_eq!(srv.cmd("time of minecraft:the_end query time"), "Clock minecraft:the_end is at 1000 tick(s)");
    assert_eq!(srv.cmd("time of minecraft:the_end add 50"), "Set minecraft:the_end to 1050 tick(s)");
    assert_eq!(
        srv.cmd("time of minecraft:the_end query moon"),
        "Timeline minecraft:moon is not valid for clock minecraft:the_end"
    );
    assert_eq!(
        srv.cmd("time of minecraft:the_end set day"),
        "Time marker minecraft:day does not exist for clock minecraft:the_end"
    );
    assert_eq!(srv.cmd("time query time"), overworld, "the overworld clock is untouched");
    assert!(srv.server.overworld().world.level_dat.end_clock_ticks == 1050);
}
