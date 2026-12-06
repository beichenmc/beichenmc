//! `Mob.getMaxFallDistance` (`Mob`) is the drop the path finder accepts
//! (`WalkNodeEvaluator`): a mob with a target may walk off a ledge it could
//! survive, so a chasing zombie dives down to its player instead of standing on the edge.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "MaxFall";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Night: no zombie sunburn while it chases.
    srv.cmd("time set 18000");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// A zombie with a target allows a fall of `int(20 - 0.33 * 20) - (3 - 2) * 4 + 3 = 12`
/// blocks on normal difficulty, so it paths off a four-block ledge toward the player
/// below. The ledge is its only way down, so without the target-aware max fall (the
/// default 3) it stays on the edge.
#[test]
fn zombie_chasing_a_player_takes_a_four_block_drop() {
    let (mut srv, mut c) = boot();
    // The ledge: stone at y 204 over x -4..=0, z -2..=2, so its top is y 205 and the
    // player stands at y 201, four blocks below.
    srv.cmd("fill -4 204 -2 0 204 2 minecraft:stone");
    c.sync(&mut srv, 4);

    let eid = srv.summon_plain("minecraft:zombie", -2.0, 207.0, 0.5);
    c.sync(&mut srv, 2);
    srv.tick_until("the zombie lands on the ledge", 200, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    srv.tick_n(20);
    let ledge = srv.server.entity_of(eid).expect("zombie").pos.y;
    // The chase starts from a set target (`Mob.setTarget`), not from the random `NearestAttackableTargetGoal` roll.
    let player = srv.eid(N);
    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, eid, Some(player));

    srv.tick_until("the chasing zombie dives four blocks to its player", 600, |s| {
        s.entity_of(eid).is_some_and(|e| e.pos.y < ledge - 3.0)
    });
    c.sync(&mut srv, 2);
}
