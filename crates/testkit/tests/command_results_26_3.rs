//! Command **return values** that `execute store result` reads, for the two
//! classes this slice fixed: `TeamCommand.deleteTeam` (`TeamCommand`, `return
//! scoreboard.getPlayerTeams().size()`) and `BossBarCommands.removeBar`
//! (`BossBarCommands`, `return events.getEvents().size()`), plus the
//! `removeBar` side effect (`bossBar.removeAllPlayers()` first).

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("scoreboard objectives add rv dummy");
    srv
}

fn score(srv: &TestServer, holder: &str) -> Option<i32> {
    srv.server.players.scoreboard.score(holder, "rv").map(|s| s.value)
}

/// `deleteTeam` returns the number of teams left, not 0 and not the removed one's count.
#[test]
fn team_remove_stores_the_number_of_teams_left() {
    let mut srv = boot();
    srv.cmd("team add alpha");
    srv.cmd("team add beta");
    srv.cmd("team add gamma");
    // Three teams; removing one leaves two (`TeamCommand`).
    let out = srv.cmd("execute store result score Tally rv run team remove alpha");
    assert_eq!(out, "Removed team [alpha]");
    assert_eq!(
        score(&srv, "Tally"),
        Some(2),
        "deleteTeam returns getPlayerTeams().size()"
    );
    // Removing a second leaves one.
    srv.cmd("execute store result score Tally rv run team remove beta");
    assert_eq!(score(&srv, "Tally"), Some(1));
}

/// `createTeam` returns the number of teams after the add (`TeamCommand`).
#[test]
fn team_add_stores_the_number_of_teams() {
    let mut srv = boot();
    srv.cmd("execute store result score Tally rv run team add alpha");
    assert_eq!(score(&srv, "Tally"), Some(1));
    srv.cmd("execute store result score Tally rv run team add beta");
    assert_eq!(score(&srv, "Tally"), Some(2));
}

/// `removeBar` returns the number of bars left (`BossBarCommands`) and drops the bar.
#[test]
fn bossbar_remove_stores_the_number_of_bars_left() {
    let mut srv = boot();
    srv.cmd("bossbar add test:a Hello");
    srv.cmd("bossbar add test:b Bye");
    let out = srv.cmd("execute store result score Tally rv run bossbar remove test:a");
    assert_eq!(out, "Removed custom bossbar [Hello]");
    assert_eq!(
        score(&srv, "Tally"),
        Some(1),
        "removeBar returns getEvents().size()"
    );
    assert!(
        srv.server
            .players.custom_bossbars
            .get(&"test:a".parse().expect("id"))
            .is_none()
    );
    srv.cmd("execute store result score Tally rv run bossbar remove test:b");
    assert_eq!(score(&srv, "Tally"), Some(0));
}
