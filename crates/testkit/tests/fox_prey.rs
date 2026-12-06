//! Fox prey targets (`Fox.setTargetGoals`, `Fox`; the `landTargetGoal` of `Fox`): a red
//! fox hunts a chicken near it, so its target becomes the chicken.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "PreyBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // Creative: never alertable, so the fox does not flee the player.
    srv.tp(N, -8.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 1000");
    (srv, c)
}

/// The fox's current target id, if any.
fn fox_target(srv: &TestServer, fox: i32) -> Option<i32> {
    let e = srv.server.entity_of(fox)?;
    let EntData::Mob(m) = &e.data else { return None };
    m.ai.state.target.as_ref().map(|t| t.id)
}

#[test]
fn a_red_fox_hunts_a_chicken_near_it() {
    let (mut srv, _c) = boot();
    let fox = srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    let chicken = srv.summon_eid("minecraft:chicken", 4.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick_n(2);
    // The land target goal rolls every 10 ticks (`NearestAttackableTargetGoal` random interval 10).
    let mut hunted = false;
    for _ in 0..400 {
        srv.tick();
        if fox_target(&srv, fox) == Some(chicken) {
            hunted = true;
            break;
        }
    }
    assert!(hunted, "the red fox targets the chicken within 400 ticks (target {:?})", fox_target(&srv, fox));
}
