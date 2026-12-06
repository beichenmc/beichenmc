//! `Dolphin.registerGoals` (`Dolphin`): `RandomSwimmingGoal(this, 1.0, 10)` at
//! priority 4. A dolphin in a water pool wanders (`BehaviorUtils.getRandomSwimmablePos`,
//! `BehaviorUtils`). `DolphinJumpGoal` (priority 5) may still lift it out of the
//! water, so the test only checks that it moves.

use beichen_testkit::{coord, FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "DolphinGoalsT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("time set 6000");
    (srv, c)
}

fn summon_dolphin(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let (x, z) = (coord(x), coord(z));
    srv.cmd(&format!("summon minecraft:dolphin {x} 201.0 {z} {{}}"));
    srv.tick_n(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:dolphin")
        .map(|e| e.eid)
        .expect("dolphin after summon")
}

fn pos(srv: &TestServer, eid: i32) -> (f64, f64) {
    let p = srv.server.entity_of(eid).expect("entity").pos;
    (p.x, p.z)
}

/// A dolphin in a 7x7 water pool on the platform wanders away from its spawn point. The check runs 100 ticks: after about
/// 200 ticks `DolphinJumpGoal` (priority 5) can carry the dolphin off this small test platform, which is vanilla behaviour
/// and not what is tested.
#[test]
fn a_dolphin_wanders_inside_its_water_pool() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 0 201 -3 6 201 3 minecraft:water");
    let d = summon_dolphin(&mut srv, 3.5, 0.5);
    let start = pos(&srv, d);
    let mut furthest = 0.0f64;
    for _ in 0..100 {
        srv.tick_n(1);
        let p = pos(&srv, d);
        furthest = furthest.max(((p.0 - start.0).powi(2) + (p.1 - start.1).powi(2)).sqrt());
    }
    assert!(furthest > 1.0, "the dolphin wanders in its pool: furthest {furthest:.2} blocks");
}
