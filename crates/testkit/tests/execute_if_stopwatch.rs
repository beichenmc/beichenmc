//! `execute if|unless stopwatch <id> <range>` (`ExecuteCommand`, `checkStopwatch`): the stopwatch's
//! elapsed seconds in a float range, `commands.stopwatch.does_not_exist` for an unknown id, and the tail-less pass and fail
//! replies of a non-numeric conditional.

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    assert!(srv.cmd("stopwatch create test:sw").contains("Created stopwatch 'test:sw'"));
    srv
}

#[test]
fn an_open_range_passes_and_a_range_below_zero_fails() {
    let mut srv = boot();
    // Elapsed seconds are never negative.
    assert_eq!(srv.cmd("execute if stopwatch test:sw 0.."), "Test passed");
    assert_eq!(srv.cmd("execute if stopwatch test:sw ..-1"), "Test failed");
}

#[test]
fn a_fresh_stopwatch_is_below_a_large_bound() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if stopwatch test:sw 1000.."), "Test failed");
    assert_eq!(srv.cmd("execute unless stopwatch test:sw 1000.."), "Test passed");
}

#[test]
fn an_exact_number_is_both_bounds() {
    let mut srv = boot();
    // `N` alone is `N..N` (`MinMaxBounds.Doubles.fromReader`): a fresh stopwatch is not exactly 1000 seconds.
    assert_eq!(srv.cmd("execute if stopwatch test:sw 1000"), "Test failed");
}

#[test]
fn an_unknown_stopwatch_is_refused() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd("execute if stopwatch test:none 0.."),
        "Stopwatch 'test:none' does not exist"
    );
}

#[test]
fn an_empty_or_swapped_range_is_refused() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if stopwatch test:sw .."), "Expected value or range of values");
    assert_eq!(srv.cmd("execute if stopwatch test:sw 5..1"), "Min cannot be bigger than max");
}

#[test]
fn the_run_tail_runs_only_when_the_range_holds() {
    let mut srv = boot();
    srv.cmd("execute if stopwatch test:sw 0.. run scoreboard objectives add sw dummy");
    assert!(srv.server.players.scoreboard.objective("sw").is_some());
    srv.cmd("execute if stopwatch test:sw 1000.. run scoreboard objectives add big dummy");
    assert!(srv.server.players.scoreboard.objective("big").is_none());
}
