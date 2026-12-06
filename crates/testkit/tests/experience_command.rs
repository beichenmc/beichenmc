//! `/experience` and `/xp` through the server (`ExperienceCommand`), which
//! awards through `ExperienceOrb` (repair/split) and the `Player` experience fields.

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "XpAlex";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn add_levels_and_query_them() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("experience add XpAlex 10 levels");
    assert!(out.contains("Gave 10 experience levels to"), "{out}");
    assert_eq!(srv.player(ALEX).xp_level, 10);

    let out = srv.cmd("experience query XpAlex levels");
    assert!(out.contains("has 10 experience levels"), "{out}");
}

#[test]
fn xp_is_an_alias_of_experience() {
    let (mut srv, _c) = boot();
    srv.cmd("xp add XpAlex 4 levels");
    assert_eq!(srv.player(ALEX).xp_level, 4);
    srv.cmd("xp set XpAlex 6 levels");
    assert_eq!(srv.player(ALEX).xp_level, 6);
}

#[test]
fn points_carry_into_levels_like_give_experience_points() {
    let (mut srv, _c) = boot();
    // Level 0 needs 7 points (Player.getXpNeededForNextLevel: 7 + level*2).
    srv.cmd("experience add XpAlex 7 points");
    assert_eq!(srv.player(ALEX).xp_level, 1, "7 points fill level 0");
    assert!(srv.player(ALEX).xp_progress.abs() < 1e-6);

    // Negative points take a level back down (giveExperiencePoints' loop).
    srv.cmd("experience add XpAlex -7 points");
    assert_eq!(srv.player(ALEX).xp_level, 0);
}

#[test]
fn points_add_to_the_score_and_clamp_the_total_experience() {
    let (mut srv, _c) = boot();
    srv.cmd("experience add XpAlex 7 points");
    // `increaseScore(i)` (Player) and `totalExperience`.
    assert_eq!(srv.player(ALEX).score, 7);
    assert_eq!(srv.player(ALEX).xp_total, 7);
    srv.cmd("experience add XpAlex -10 points");
    // The score is not clamped (`increaseScore` writes `score + amount`); the total is clamped at 0.
    assert_eq!(srv.player(ALEX).score, -3);
    assert_eq!(srv.player(ALEX).xp_total, 0);
}

#[test]
fn set_points_refuses_a_value_at_or_above_the_next_level() {
    let (mut srv, _c) = boot();
    // Level 0 needs 7 points; 7 is refused (`a >= getXpNeededForNextLevel`).
    let out = srv.cmd("experience set XpAlex 7 points");
    assert!(out.contains("Cannot set experience points above the maximum points"), "{out}");
    srv.cmd("experience set XpAlex 3 points");
    let out = srv.cmd("experience query XpAlex points");
    assert!(out.contains("has 3 experience points"), "{out}");
}

#[test]
fn query_requires_a_type() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("experience query XpAlex");
    assert!(!out.contains("has "), "a type word is required: {out}");
}

/// `Player.addAdditionalSaveData` writes `Score` (Player), and `readAdditionalSaveData` reads it back, so the
/// score the experience points added is the player's score after a restart.
#[test]
fn points_score_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("beichen-score-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = FakeClient::connect(&mut srv, ALEX);
        srv.tp(ALEX, 0.5, 201.0, 0.5);
        c.sync(&mut srv, 4);
        srv.cmd("experience add XpAlex 7 points");
        assert_eq!(srv.player(ALEX).score, 7);
        srv.cmd("save-all flush");
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let mut c = FakeClient::connect(&mut srv, ALEX);
        assert!(c.joined, "the player rejoins: {:?}", c.kicked);
        c.sync(&mut srv, 4);
        assert_eq!(srv.player(ALEX).score, 7, "the saved Score is read back at join");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
