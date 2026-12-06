//! Paper's `world-settings.<world>.per-player-mob-spawns`
//! (`paper-world-defaults.yml`, `0027-...patch`): when on, a spawn
//! attempt in a chunk is capped by the *per-player* mob count against
//! `spawn-limits.<category>`, instead of vanilla's per-chunk
//! `LocalMobCapCalculator`.
//!
//! The knob lives in `beichen_paper::PaperWorldSettings::per_player_mob_spawns`
//! and is read by `spawning::SpawnKnobs` (`spawning.rs:1481,1612`).

use beichen_testkit::{FakeClient, TestServer};


const N: &str = "PPMS";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.server.core.config.view_distance = 8;
    srv.server.core.config.simulation_distance = 8;
    (srv, c)
}

/// The knob defaults to OFF for the vanilla knob base and ON for the paper
/// base, matching `beichen_paper`'s `Bukkit::vanilla`/`paper` split
/// (`lib.rs:598` vs).
#[test]
fn the_knob_defaults_per_base() {
    let vanilla = beichen_paper::Knobs::base(beichen_paper::KnobBase::Vanilla);
    assert!(
        !vanilla.paper_world.per_player_mob_spawns,
        "vanilla keeps the per-chunk cap"
    );
    let paper = beichen_paper::Knobs::base(beichen_paper::KnobBase::Paper);
    assert!(
        paper.paper_world.per_player_mob_spawns,
        "Paper defaults per-player-mob-spawns to true"
    );
    let purpur = beichen_paper::Knobs::base(beichen_paper::KnobBase::Purpur);
    assert!(
        purpur.paper_world.per_player_mob_spawns,
        "Purpur inherits Paper's true"
    );
}

/// The server's `SpawnKnobs` mirrors the knob, so the spawn pass reads the
/// same value the config does.
#[test]
fn the_server_spawn_knobs_carry_the_knob() {
    let (srv, _c) = boot();
    let from_config = srv.server.core.knobs.paper_world.per_player_mob_spawns;
    let knobs = beichen_server::gameplay::spawning::spawn_knobs(&srv.server, beichen_server::level::LevelId::OVERWORLD);
    assert_eq!(
        knobs.per_player_mob_spawns, from_config,
        "the spawn knobs read the paper world setting"
    );
}

/// `spawn-limits.monsters` reaches the per-player cap: the value the spawn
/// pass compares against (`SpawnKnobs::spawn_limits[MONSTER]`,
/// `spawning.rs:1612-1626`) is the bukkit knob, and a limit of 0 makes the
/// per-chunk decision `can_spawn == false` while the same limit with the knob
/// OFF leaves the per-chunk calculator (vanilla) in charge.
#[test]
fn the_bukkit_monster_limit_reaches_the_per_player_cap() {
    let (mut srv, _c) = boot();
    srv.server.core.knobs.paper_world.per_player_mob_spawns = true;
    srv.server.core.knobs.bukkit.spawn_limits.monsters = 0;
    let knobs = beichen_server::gameplay::spawning::spawn_knobs(&srv.server, beichen_server::level::LevelId::OVERWORLD);
    assert!(knobs.per_player_mob_spawns, "the per-player path is active");
    let monsters = beichen_server::gameplay::spawning::MobCategory::Monster.index();
    assert_eq!(
        knobs.spawn_limits[monsters], 0,
        "the bukkit `spawn-limits.monsters` is the cap the per-player path reads"
    );

    // The vanilla default (70) is what the paper base ships, so turning the
    // knob off and on does not change the LIMIT — only which calculator
    // consults it.
    srv.server.core.knobs.bukkit.spawn_limits.monsters = 70;
    let knobs = beichen_server::gameplay::spawning::spawn_knobs(&srv.server, beichen_server::level::LevelId::OVERWORLD);
    assert_eq!(knobs.spawn_limits[monsters], 70);

    // With the knob off the per-player path is inactive; the vanilla
    // `LocalMobCapCalculator` branches instead (`spawning.rs:1628-1635`).
    srv.server.core.knobs.paper_world.per_player_mob_spawns = false;
    let knobs = beichen_server::gameplay::spawning::spawn_knobs(&srv.server, beichen_server::level::LevelId::OVERWORLD);
    assert!(!knobs.per_player_mob_spawns, "the vanilla cap is in charge");
}
