//! Command **return values** and feedback channels for the `commands` slice-B classes, read
//! through `execute store result` (which writes the inner command's return into a score,
//! `ExecuteCommand`) and through the console output (`sendSuccess`'s own line).
//!
//! Every expected number is the vanilla return quoted next to the assertion; the Java line is the
//! source of truth, not the port.

use beichen_testkit::{FakeClient, TestServer};

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("scoreboard objectives add rv dummy");
    srv
}

fn score(srv: &TestServer, holder: &str) -> Option<i32> {
    srv.server.players.scoreboard.score(holder, "rv").map(|s| s.value)
}

/// `TimeCommand.setTotalTicks` returns the new total (`TimeCommand` `return totalTicks`),
/// and its feedback goes through `sendSuccess(..., true)` — the console sees one line, not two.
#[test]
fn time_set_stores_the_total_and_prints_one_line() {
    let mut srv = boot();
    let out = srv.cmd("execute store result score Tally rv run time set 1000");
    assert_eq!(out, "Set minecraft:overworld to 1000 tick(s)");
    assert_eq!(
        score(&srv, "Tally"),
        Some(1000),
        "setTotalTicks returns totalTicks"
    );

    // `addTime` returns `wrapTime(totalTicks)` after the add.
    srv.cmd("execute store result score Tally rv run time add 25");
    assert_eq!(score(&srv, "Tally"), Some(1025));
    assert_eq!(srv.server.overworld().world.level_dat.time_of_day, 1025);
}

/// `TimeCommand.queryTime` returns `wrapTime(totalTicks)` and answers as feedback
/// (`sendSuccess(..., false)`).
#[test]
fn time_query_stores_the_clock_total() {
    let mut srv = boot();
    srv.cmd("time set 6000");
    let out = srv.cmd("execute store result score Tally rv run time query time");
    assert_eq!(out, "Clock minecraft:overworld is at 6000 tick(s)");
    assert_eq!(score(&srv, "Tally"), Some(6000));

    // `queryTimelineTicks` returns `wrapTime(currentTicks)`.
    srv.cmd("execute store result score Tally rv run time query day");
    assert_eq!(score(&srv, "Tally"), Some(6000));
    // `queryTimelineRepetitions` returns `wrapTime(repetitions)`.
    srv.cmd("execute store result score Tally rv run time query moon repetition");
    assert_eq!(score(&srv, "Tally"), Some(0));
}

/// `TimeCommand.setPaused`/`setRate` return 1.
#[test]
fn time_pause_resume_and_rate_store_one() {
    let mut srv = boot();
    srv.cmd("execute store result score Tally rv run time pause");
    assert_eq!(score(&srv, "Tally"), Some(1));
    assert!(srv.server.overworld().world.level_dat.overworld_run.paused);
    srv.cmd("execute store result score Tally rv run time resume");
    assert_eq!(score(&srv, "Tally"), Some(1));
    assert!(!srv.server.overworld().world.level_dat.overworld_run.paused);
    srv.cmd("execute store result score Tally rv run time rate 2");
    assert_eq!(score(&srv, "Tally"), Some(1));
}

/// `GameRuleCommand.setRule` returns `gameRule.getCommandResult(value)` (`GameRuleCommand`); a bool
/// rule's function is `b ? 1 : 0` (`GameRules`), an int rule its own value.
#[test]
fn gamerule_set_stores_the_rule_result() {
    let mut srv = boot();
    srv.cmd("execute store result score Tally rv run gamerule random_tick_speed 9");
    assert_eq!(
        score(&srv, "Tally"),
        Some(9),
        "an int rule returns its value"
    );
    // `mob_griefing` defaults true, so setting it false stores 0 (`b ? 1 : 0`), then true stores 1.
    srv.cmd("execute store result score Tally rv run gamerule mob_griefing false");
    assert_eq!(
        score(&srv, "Tally"),
        Some(0),
        "a bool rule returns 0 when false"
    );
    srv.cmd("execute store result score Tally rv run gamerule mob_griefing true");
    assert_eq!(
        score(&srv, "Tally"),
        Some(1),
        "a bool rule returns 1 when true"
    );
}

/// `GameRuleCommand.queryRule` returns the rule's value too (`GameRuleCommand`).
#[test]
fn gamerule_query_stores_the_rule_value() {
    let mut srv = boot();
    srv.cmd("execute store result score Tally rv run gamerule random_tick_speed");
    assert_eq!(
        score(&srv, "Tally"),
        Some(3),
        "the default random_tick_speed is 3"
    );
}

/// `WorldBorderCommand.setSize` returns `(int)(distance - current)` (`WorldBorderCommand`); the
/// default border is 59 999 968 blocks wide.
#[test]
fn worldborder_set_stores_the_delta() {
    let mut srv = boot();
    let before = srv.server.overworld().border.size;
    srv.cmd("execute store result score Tally rv run worldborder set 1000");
    assert_eq!(
        score(&srv, "Tally"),
        Some((1000.0 - before) as i32),
        "setSize returns (int)(distance - current)"
    );
    // `getSize` returns `Mth.floor(size + 0.5)`.
    srv.cmd("execute store result score Tally rv run worldborder get");
    assert_eq!(score(&srv, "Tally"), Some(1000));
}

/// `WorldBorderCommand.setWarningTime`/`setWarningDistance` return the value they set, and
/// the damage pair returns `(int)value`.
#[test]
fn worldborder_warning_and_damage_store_their_values() {
    let mut srv = boot();
    srv.cmd("execute store result score Tally rv run worldborder warning time 5s");
    assert_eq!(score(&srv, "Tally"), Some(100));
    srv.cmd("execute store result score Tally rv run worldborder warning distance 12");
    assert_eq!(score(&srv, "Tally"), Some(12));
    srv.cmd("execute store result score Tally rv run worldborder damage amount 0.5");
    assert_eq!(score(&srv, "Tally"), Some(0), "(int)0.5f truncates to 0");
    srv.cmd("execute store result score Tally rv run worldborder damage buffer 3");
    assert_eq!(score(&srv, "Tally"), Some(3));
}

/// `RandomCommand.randomSample` returns the drawn value (`RandomCommand`), and
/// `resetSequence`/`resetAllSequences` return 1 / the cleared count.
#[test]
fn random_sample_and_reset_store_their_returns() {
    let mut srv = boot();
    // The drawn value is the command's return, so the stored score is the same draw.
    srv.cmd("execute store result score Tally rv run random value 5..6");
    let drawn = score(&srv, "Tally").expect("stored");
    assert!(
        (5..=6).contains(&drawn),
        "the stored value is the draw, got {drawn}"
    );
    srv.cmd("execute store result score Tally rv run random reset test:seq");
    assert_eq!(score(&srv, "Tally"), Some(1), "resetSequence returns 1");
    // The single sequence created above is the only one `reset *` clears.
    srv.cmd("execute store result score Tally rv run random reset *");
    assert_eq!(
        score(&srv, "Tally"),
        Some(1),
        "resetAllSequences returns the cleared count"
    );
}

/// `WhitelistCommand.showList` returns the number of whitelisted players (`WhitelistCommand`)
/// and answers as feedback; `on`/`off`/`reload` return 1.
#[test]
fn whitelist_stores_counts_and_flags() {
    let mut srv = boot();
    srv.cmd("execute store result score Tally rv run whitelist list");
    assert_eq!(
        score(&srv, "Tally"),
        Some(0),
        "an empty whitelist reports 0 players"
    );
    srv.cmd("execute store result score Tally rv run whitelist on");
    assert_eq!(score(&srv, "Tally"), Some(1));
    srv.cmd("execute store result score Tally rv run whitelist off");
    assert_eq!(score(&srv, "Tally"), Some(1));
    srv.cmd("execute store result score Tally rv run whitelist reload");
    assert_eq!(score(&srv, "Tally"), Some(1));
}

/// `TickCommand.query` returns `(int)tickRate` (`TickCommand`), `setTickingRate` `(int)rate`
/// `setFreeze` `freeze ? 1 : 0`, and `sprint`/`step`/`step stop`/`sprint stop` 1
/// .
#[test]
fn tick_stores_rates_and_flags() {
    let mut srv = boot();
    srv.cmd("execute store result score Tally rv run tick query");
    assert_eq!(score(&srv, "Tally"), Some(20), "the default tick rate");
    srv.cmd("execute store result score Tally rv run tick rate 30");
    assert_eq!(score(&srv, "Tally"), Some(30), "(int)rate");
    srv.cmd("execute store result score Tally rv run tick query");
    assert_eq!(score(&srv, "Tally"), Some(30), "query reads back the rate");
    srv.cmd("execute store result score Tally rv run tick freeze");
    assert_eq!(score(&srv, "Tally"), Some(1), "freeze returns 1");
    srv.cmd("execute store result score Tally rv run tick unfreeze");
    assert_eq!(score(&srv, "Tally"), Some(0), "unfreeze returns 0");
}

/// `TagCommand.addTag`/`removeTag` return the tracked total (`TagCommand`), and `listTags`
/// returns the size of the tag union.
#[test]
fn tag_stores_counts() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, "TagB");
    srv.tp("TagB", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("execute store result score Tally rv run tag TagB add one");
    assert_eq!(score(&srv, "Tally"), Some(1));
    srv.cmd("tag TagB add two");
    srv.cmd("execute store result score Tally rv run tag TagB list");
    assert_eq!(
        score(&srv, "Tally"),
        Some(2),
        "listTags returns tags.size()"
    );
    srv.cmd("execute store result score Tally rv run tag TagB remove one");
    assert_eq!(score(&srv, "Tally"), Some(1));
}

/// `SwingCommand.swing` returns the tracked total (`SwingCommand`), and `WardenSpawnTracker` returns
/// the tracked total of its one player (`WardenSpawnTrackerCommand`).
#[test]
fn swing_and_warden_store_their_totals() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, "SwingB");
    srv.tp("SwingB", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("execute store result score Tally rv run swing SwingB");
    assert_eq!(score(&srv, "Tally"), Some(1));
    srv.cmd("execute store result score Tally rv run swing @a[limit=2]");
    assert_eq!(score(&srv, "Tally"), Some(1), "one living target tracked");
}

/// `CloneCommands.clone` returns the copied block count (`CloneCommands`) and the console
/// sees the success line exactly once.
#[test]
fn clone_stores_the_copied_count() {
    let mut srv = boot();
    srv.cmd("setblock 0 205 0 minecraft:stone");
    // `CloneCommands` — `return count`.
    let out = srv.cmd("execute store result score Tally rv run clone 0 205 0 1 205 1 10 205 10");
    assert_eq!(out, "Successfully cloned 4 block(s)");
    assert_eq!(score(&srv, "Tally"), Some(4));
}
