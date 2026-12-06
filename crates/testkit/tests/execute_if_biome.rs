//! `execute if|unless biome <pos> <biome>` (`ExecuteCommand`): the biome at the loaded position is a member of
//! the ResourceOrTag set (one id, or a `#tag`), with the tail-less pass and fail replies of a non-numeric conditional.

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "BiomeCondAlex";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // The cell at 0 200 0 becomes desert; every other cell stays as generated.
    let out = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:desert");
    assert!(out.contains("biome entry/entries set between"), "{out}");
    (srv, c)
}

#[test]
fn if_biome_passes_for_the_biome_at_the_position() {
    let (mut srv, _c) = boot();
    assert_eq!(srv.cmd("execute if biome 0 200 0 minecraft:desert"), "Test passed");
    assert_eq!(srv.cmd("execute if biome 0 200 0 minecraft:plains"), "Test failed");
}

#[test]
fn unless_biome_is_the_negation_with_the_same_fail_reply() {
    let (mut srv, _c) = boot();
    assert_eq!(srv.cmd("execute unless biome 0 200 0 minecraft:plains"), "Test passed");
    assert_eq!(srv.cmd("execute unless biome 0 200 0 minecraft:desert"), "Test failed");
}

#[test]
fn a_biome_tag_matches_every_member() {
    let (mut srv, _c) = boot();
    // desert is in `#minecraft:is_overworld` (the tag `fillbiome replace` also takes).
    assert_eq!(srv.cmd("execute if biome 0 200 0 #minecraft:is_overworld"), "Test passed");
    assert_eq!(srv.cmd("execute if biome 0 200 0 #minecraft:is_nether"), "Test failed");
}

#[test]
fn an_unknown_biome_is_refused_before_the_position_is_read() {
    let (mut srv, _c) = boot();
    assert_eq!(
        srv.cmd("execute if biome 0 200 0 minecraft:nope"),
        "Can't find element 'minecraft:nope' of type 'minecraft:worldgen/biome'"
    );
}

#[test]
fn an_unloaded_position_is_refused() {
    let (mut srv, _c) = boot();
    assert_eq!(
        srv.cmd("execute if biome 100000 200 100000 minecraft:plains"),
        "That position is not loaded"
    );
}

#[test]
fn the_run_tail_runs_only_when_the_biome_matches() {
    let (mut srv, _c) = boot();
    srv.cmd("execute if biome 0 200 0 minecraft:desert run scoreboard objectives add bio dummy");
    assert!(srv.server.players.scoreboard.objective("bio").is_some());
    srv.cmd("execute unless biome 0 200 0 minecraft:desert run scoreboard objectives add nobio dummy");
    assert!(srv.server.players.scoreboard.objective("nobio").is_none());
}
