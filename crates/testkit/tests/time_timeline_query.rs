//! `/time query` replies (`TimeCommand`): the total, the timeline ticks within a
//! period and the repetition count, plus the wrong-clock refusal of `TimeCommand.queryTimelineTicks` and
//! `queryTimelineRepetitions` (`TimeCommand`). Every timeline is on the overworld clock
//! (`Timelines`), so the end clock refuses each one.

use beichen_testkit::TestServer;

#[test]
fn query_time_reports_the_clock_total() {
    // `queryTime` (`TimeCommand`).
    let mut srv = TestServer::new().expect("boot");
    assert_eq!(
        srv.cmd("time set 6100"),
        "Set minecraft:overworld to 6100 tick(s)"
    );
    assert_eq!(
        srv.cmd("time query time"),
        "Clock minecraft:overworld is at 6100 tick(s)"
    );
}

#[test]
fn query_timeline_reports_ticks_within_the_period_and_its_repetitions() {
    // `queryTimelineTicks` (`TimeCommand`) and `queryTimelineRepetitions`.
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("time set 30100");
    assert_eq!(
        srv.cmd("time query minecraft:day"),
        "Timeline minecraft:day is at 6100 tick(s)"
    );
    assert_eq!(
        srv.cmd("time query minecraft:day repetition"),
        "Timeline minecraft:day has passed 1 repetition(s)"
    );
    // `early_game` has no period (`Timeline.getCurrentTicks`, `Timeline`): the total itself, no repetitions.
    assert_eq!(
        srv.cmd("time query minecraft:early_game"),
        "Timeline minecraft:early_game is at 30100 tick(s)"
    );
    assert_eq!(
        srv.cmd("time query minecraft:early_game repetition"),
        "Timeline minecraft:early_game has passed 0 repetition(s)"
    );
    // `moon` repeats every eight day periods (`Timelines`).
    assert_eq!(
        srv.cmd("time query minecraft:moon"),
        "Timeline minecraft:moon is at 30100 tick(s)"
    );
}

#[test]
fn a_timeline_is_refused_on_a_clock_it_does_not_run_on() {
    // `ERROR_WRONG_TIMELINE_FOR_CLOCK` (`TimeCommand`) takes the timeline and then the clock.
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("time set 6100");
    assert_eq!(
        srv.cmd("time of minecraft:the_end query minecraft:day"),
        "Timeline minecraft:day is not valid for clock minecraft:the_end"
    );
    assert_eq!(
        srv.cmd("time of minecraft:the_end query minecraft:day repetition"),
        "Timeline minecraft:day is not valid for clock minecraft:the_end"
    );
    // The overworld clock runs every timeline.
    assert_eq!(
        srv.cmd("time of minecraft:overworld query minecraft:day"),
        "Timeline minecraft:day is at 6100 tick(s)"
    );
}
