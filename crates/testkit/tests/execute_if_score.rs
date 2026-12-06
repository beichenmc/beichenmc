//! `execute if|unless score` (`ExecuteCommand`, `checkScore`): the comparison operators, `matches`
//! ranges, a missing score on either side (false, for `matches` too), `unless` as the negation, the `run` tail, and the
//! pass/fail replies of a non-numeric condition (`addConditional`).

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("scoreboard objectives add tst dummy");
    srv.cmd("scoreboard players set Alice tst 5");
    srv.cmd("scoreboard players set Bob tst 10");
    srv
}

#[test]
fn matches_passes_inside_the_range_and_fails_outside() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if score Alice tst matches 5"), "Test passed");
    assert_eq!(srv.cmd("execute if score Alice tst matches 6.."), "Test failed");
    assert_eq!(srv.cmd("execute if score Alice tst matches ..5"), "Test passed");
    assert_eq!(srv.cmd("execute if score Alice tst matches 1..9"), "Test passed");
}

#[test]
fn unless_is_the_negation_with_the_fail_reply() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute unless score Alice tst matches 6.."), "Test passed");
    // `unless` with a passing test is `ERROR_CONDITIONAL_FAILED`, the same text (`expected == predicate.test`).
    assert_eq!(srv.cmd("execute unless score Alice tst matches 5"), "Test failed");
}

#[test]
fn every_comparison_operator_compares_the_two_scores() {
    let mut srv = boot();
    // Alice 5, Bob 10.
    assert_eq!(srv.cmd("execute if score Alice tst < Bob tst"), "Test passed");
    assert_eq!(srv.cmd("execute if score Alice tst <= Bob tst"), "Test passed");
    assert_eq!(srv.cmd("execute if score Alice tst > Bob tst"), "Test failed");
    assert_eq!(srv.cmd("execute if score Alice tst >= Bob tst"), "Test failed");
    assert_eq!(srv.cmd("execute if score Alice tst = Bob tst"), "Test failed");
    assert_eq!(srv.cmd("execute if score Alice tst = Alice tst"), "Test passed");
    assert_eq!(srv.cmd("execute unless score Alice tst >= Bob tst"), "Test passed");
}

#[test]
fn a_missing_score_on_either_side_is_false_for_every_form() {
    let mut srv = boot();
    // Carol has no score: `getPlayerScoreInfo` is null, so the condition is false (`checkScore`).
    assert_eq!(srv.cmd("execute if score Carol tst matches ..100"), "Test failed");
    assert_eq!(srv.cmd("execute unless score Carol tst matches ..100"), "Test passed");
    assert_eq!(srv.cmd("execute if score Alice tst < Carol tst"), "Test failed");
    assert_eq!(srv.cmd("execute unless score Alice tst < Carol tst"), "Test passed");
    assert_eq!(srv.cmd("execute if score Carol tst = Alice tst"), "Test failed");
}

#[test]
fn the_run_tail_runs_only_when_the_condition_holds() {
    let mut srv = boot();
    srv.cmd("execute if score Alice tst matches 5 run scoreboard players set Bob tst 0");
    assert_eq!(srv.server.players.scoreboard.score("Bob", "tst").map(|s| s.value), Some(0));
    srv.cmd("execute unless score Alice tst matches 5 run scoreboard players set Bob tst 99");
    assert_eq!(srv.server.players.scoreboard.score("Bob", "tst").map(|s| s.value), Some(0));
    srv.cmd("execute unless score Alice tst matches 6.. run scoreboard players set Bob tst 7");
    assert_eq!(srv.server.players.scoreboard.score("Bob", "tst").map(|s| s.value), Some(7));
}

#[test]
fn the_wildcard_and_an_unknown_objective_are_refused() {
    let mut srv = boot();
    // `ScoreHolderArgument.getName` with `*` and no default wildcard: `argument.scoreHolder.empty`.
    assert_eq!(
        srv.cmd("execute if score * tst matches 1"),
        "No relevant score holders could be found"
    );
    // `ObjectiveArgument.getObjective` (`arguments.objective.notFound`).
    assert_eq!(
        srv.cmd("execute if score Alice nope matches 1"),
        "Unknown scoreboard objective 'nope'"
    );
}
