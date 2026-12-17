//! Sprint-hit knockback tail (`Player.attack` -> `causeExtraKnockback`) on vehicles, and the
//! sprint drop only happening when sprint knockback actually fired.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SprintKb";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "wooden_sword", 1);
    c.hold(&mut srv, "wooden_sword");
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 25);
    (srv, c)
}

fn set_sprint(srv: &mut TestServer, on: bool) {
    let p = srv.player_mut(N);
    if on {
        p.shared_flag_bits |= beichen_player::shared_flags::SPRINTING;
    } else {
        p.shared_flag_bits &= !beichen_player::shared_flags::SPRINTING;
    }
}

#[test]
fn full_strength_sprint_hit_pushes_a_boat_and_drops_sprint() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:oak_boat 0.5 201.0 2.0");
    assert!(out.contains("Summoned"), "{out}");
    let boat = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::Boat(_)))
        .map(|e| e.eid)
        .expect("boat");
    set_sprint(&mut srv, true);
    c.attack_queued(boat);
    c.sync(&mut srv, 1);
    let e = srv.server.entity_of(boat).expect("boat survives one wooden-sword hit");
    assert!(e.vel.z > 0.1, "boat is pushed away from the attacker (yaw 0 -> +z): {:?}", e.vel);
    assert!(e.vel.y > 0.0, "upward impulse: {:?}", e.vel);
    assert!(!srv.player(N).is_sprinting(), "sprint knockback clears attacker sprint");
}

#[test]
fn weak_sprint_hit_on_a_mob_keeps_sprint() {
    let (mut srv, mut c) = boot();
    let zombie = srv.summon(
        "minecraft:zombie",
        0.5,
        201.0,
        1.5,
        "{NoAI:1b,Silent:1b,PersistenceRequired:1b}",
    );
    c.attack(&mut srv, zombie); // resets the attack strength ticker
    set_sprint(&mut srv, true);
    c.attack_queued(zombie); // immediately after: weak (< 0.9) swing
    c.sync(&mut srv, 1);
    assert!(srv.player(N).is_sprinting(), "a weak sprinting hit fires no sprint knockback, so sprint stays");
}
