//! `CrossbowAttack` on a piglin (`CrossbowAttack`): a piglin holding a crossbow charges a full
//! pull (25 ticks, `CrossbowItem` charge duration), waits `20 + nextInt(20)` ticks in CHARGED, fires, and
//! starts over while its target stays visible and in range. It writes no attack cooldown, so the piglin
//! keeps firing rather than stopping after one shot.

use beichen_testkit::{FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "PiglinXbowT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn arrows(srv: &TestServer) -> HashSet<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:arrow")
        .map(|e| e.eid)
        .collect()
}

#[test]
fn a_crossbow_piglin_fires_repeatedly_with_a_charge_and_delay_between_shots() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:piglin 5.5 201.0 0.5 {equipment:{mainhand:{id:\"minecraft:crossbow\",count:1}}}");
    srv.tick_n(2);
    let mut known = arrows(&srv);
    let mut shots: Vec<u64> = Vec::new();
    for t in 0..240u64 {
        srv.tick_n(1);
        let now = arrows(&srv);
        for _ in now.difference(&known) {
            shots.push(t);
        }
        known = now;
    }
    assert!(shots.len() >= 2, "a crossbow piglin keeps firing: {} shots in 240 ticks", shots.len());
    for pair in shots.windows(2) {
        // A cycle is 25 ticks of pull, 20..=39 ticks of attack delay (`CrossbowAttack`), and two
        // transition ticks, so at least 47. The old one-shot-then-melee-cooldown gap was 45: this separates them.
        assert!(
            pair[1] - pair[0] >= 47,
            "shots {} and {} are a full cycle apart (charge 25 + delay 20..39): {shots:?}",
            pair[0],
            pair[1]
        );
    }
}
