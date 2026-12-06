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
    // The desert around the first golem; the second stands on untouched plains.
    srv.cmd("fillbiome -4 200 -4 4 200 4 minecraft:desert");
    c.sync(&mut srv, 2);
    let hot = summon(&mut srv, "snow_golem", 0.5, 201.0, 0.5);
    let cold = summon(&mut srv, "snow_golem", 30.5, 201.0, 30.5);
    let (hot_start, cold_start) = (health(&srv, hot), health(&srv, cold));
    c.sync(&mut srv, 3);
    assert!(health(&srv, hot) < hot_start, "a golem in the desert melts: {hot_start} -> {}", health(&srv, hot));
    assert_eq!(health(&srv, cold), cold_start, "a golem on the plains does not melt");
}
