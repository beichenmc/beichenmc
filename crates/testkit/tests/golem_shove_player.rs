//! `IronGolem.doHurtTarget` (`IronGolem`): a landed hit adds `0.4 * (1 - knockbackResistance)` to the victim's
//! upward motion. A player victim's motion lives on the player record, so the shove reaches it too.

use beichen_server::gameplay::mobs::golem::iron_golem_attack;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "GolemShove";

#[test]
fn an_iron_golem_shoves_a_player_victim_up() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    let player = srv.eid(N);
    srv.cmd("summon minecraft:iron_golem 2.5 201.0 2.5 {NoAI:1b}");
    let golem = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:iron_golem")
        .map(|e| e.eid)
        .expect("golem");
    // Airborne, so the hit's own 0.4 knockback leaves the upward motion alone: the shove is the only lift.
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).delta.y = 0.0;
    assert!(iron_golem_attack(&mut srv.server, golem, player), "the golem's hit lands on the player");
    let lift = srv.player(N).delta.y;
    assert!(
        (lift - 0.4).abs() < 1e-6,
        "the victim is shoved up by 0.4 (IronGolem), got delta.y = {lift}"
    );
}
