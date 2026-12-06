//! `/difficulty` (`DifficultyCommand`):
//! - the bare command queries: `commands.difficulty.query` ("The difficulty is %s") with the display name, and it
//!   returns the difficulty's id (`DifficultyCommand`; `Difficulty.getId`: easy 1, hard 3);
//! - setting the difficulty the server already has throws `commands.difficulty.failure` ("The difficulty did not
//!   change; it is already set to %s", `DifficultyCommand`);
//! - a change sends `commands.difficulty.success` ("The difficulty has been set to %s") and returns 0
//!   (`DifficultyCommand`).
//! The display names are `options.difficulty.<name>` ("Easy", "Hard"; en_us.json).

use beichen_testkit::TestServer;

#[test]
fn difficulty_queries_sets_and_refuses_the_same_difficulty() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("scoreboard objectives add df dummy");
    // A known start point, so the first change below is a real change.
    srv.server.core.config.difficulty = "normal".to_string();

    // `DifficultyCommand`: the success line, then the command returns 0.
    let out = srv.cmd("difficulty easy");
    assert_eq!(out, "The difficulty has been set to Easy");
    assert_eq!(srv.server.core.config.difficulty, "easy");

    // `DifficultyCommand`: the query names the current difficulty and returns its id (Easy = 1).
    let out = srv.cmd("execute store result score Tally df run difficulty");
    assert_eq!(out, "The difficulty is Easy");
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "df").map(|s| s.value),
        Some(1),
        "the query returns Difficulty.getId() for easy (world/Difficulty)"
    );

    // `DifficultyCommand`: the same difficulty is refused with the failure reply.
    let out = srv.cmd("difficulty easy");
    assert_eq!(
        out,
        "The difficulty did not change; it is already set to Easy"
    );
    assert_eq!(
        srv.server.core.config.difficulty, "easy",
        "a refused change leaves the difficulty as it was"
    );

    // A different difficulty is accepted again: Hard, with its own success line and query id 3.
    let out = srv.cmd("difficulty hard");
    assert_eq!(out, "The difficulty has been set to Hard");
    let out = srv.cmd("execute store result score Tally df run difficulty");
    assert_eq!(out, "The difficulty is Hard");
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "df").map(|s| s.value),
        Some(3)
    );
}
