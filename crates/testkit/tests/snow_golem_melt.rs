//! A snow golem melts where `SNOW_GOLEM_MELTS` is set (`SnowGolem`): the biome's
//! override (the desert sets it, `worldgen/biome/desert.json`) or else the dimension's value.
//! The plains do not set it, so a golem there takes no melting damage.

use beichen_server::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "Golem";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.ensure_chunks(BlockPos::new(30, 200, 30), 2);
    (srv, c)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`; the snow golem rolls nothing, but the helper
    // stays uniform with the other living-mob summon seams.
    srv.summon_plain(kind, x, y, z)
}

fn health(srv: &TestServer, eid: i32) -> f32 {
    srv.server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        })
        .unwrap_or(0.0)
}

#[test]
fn a_snow_golem_melts_in_a_desert_and_not_on_the_plains() {
    let (mut srv, mut c) = boot();
    // `SnowGolem` reads the biome at its feet (y 201), not at the supporting
    // ground (y 200), and 26.4 `fillbiome` is block-accurate. Paint one desert
    // at the feet layer, and a distinct negative control only into the
    // ground: the latter must stay at full health because its feet remain in
    // the plains. The third golem is the untouched-plains control.
    srv.cmd("fillbiome -4 201 -4 4 201 4 minecraft:desert");
    srv.cmd("fillbiome 6 200 -2 10 200 2 minecraft:desert");
    c.sync(&mut srv, 2);
    let hot = summon(&mut srv, "snow_golem", 0.5, 201.0, 0.5);
    let ground_desert = summon(&mut srv, "snow_golem", 8.5, 201.0, 0.5);
    let cold = summon(&mut srv, "snow_golem", 30.5, 201.0, 30.5);
    for eid in [hot, ground_desert, cold] {
        assert_eq!(health(&srv, eid), 4.0, "a snow golem starts at full health");
    }
    // Five ticks is the paired vanilla window: long enough for the melt hit,
    // short enough that the ten-tick damage cooldown admits no second hit.
    c.sync(&mut srv, 5);
    assert_eq!(health(&srv, hot), 3.0, "a golem whose feet are in the desert melts");
    assert_eq!(
        health(&srv, ground_desert),
        4.0,
        "desert only in the supporting ground does not melt a golem whose feet are in the plains"
    );
    assert_eq!(health(&srv, cold), 4.0, "a golem on the plains does not melt");
}

fn block_name(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

/// `SnowGolem.aiStep`'s trail runs outside the `isEffectiveAi` gate
/// (`SnowGolem`): a `{NoAI:1b}` golem still lays snow on stone (whose top
/// face is the golem's feet block boundary) and still lays none on ice
/// (`#cannot_support_snow_layer`), without ever moving.
#[test]
fn a_noai_snow_golem_trails_snow_on_stone_but_not_on_ice() {
    let (mut srv, mut c) = boot();
    // An ice patch whose top face (y 201) matches the stone platform's.
    srv.cmd("fill -8 200 -8 -6 200 -6 minecraft:ice");
    let stone = srv.summon("snow_golem", 2.5, 201.0, 2.5, "{NoAI:1b}");
    let ice = srv.summon("snow_golem", -7.5, 201.0, -7.5, "{NoAI:1b}");
    srv.tick_n(5);
    c.sync(&mut srv, 2);
    assert_eq!(
        block_name(&srv, BlockPos::new(2, 201, 2)),
        "minecraft:snow",
        "a NoAI golem trails snow on stone"
    );
    assert_eq!(
        block_name(&srv, BlockPos::new(-8, 201, -8)),
        "minecraft:air",
        "a NoAI golem trails no snow on ice"
    );
    for (eid, x, z) in [(stone, 2.5, 2.5), (ice, -7.5, -7.5)] {
        let e = srv.server.entity_of(eid).expect("golem alive");
        assert_eq!((e.pos.x, e.pos.z), (x, z), "a NoAI golem does not move");
        match &e.data {
            EntData::Mob(m) => assert!(m.no_ai, "the trail must not activate AI"),
            _ => panic!("expected a mob"),
        }
    }
}
