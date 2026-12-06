//! `LivingEntity.aiStep`'s expiry of `lastHurtByMob` (`LivingEntity`): the attacker is forgotten once it is
//! dead, or once the hit is more than 100 ticks old (`tickCount - lastHurtByMobTimestamp > 100`). Without it an
//! ordered-to-sit pet refuses to sit for good after one mob hit (`SitWhenOrderedToGoal`).

use beichen_server::gameplay::health;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "LhbExpiry";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// A cow hits the player: the attacker is remembered with the victim's tick count.
fn hit_by_cow(srv: &mut TestServer) -> i32 {
    let cow = srv.summon_eid("minecraft:cow", 3.5, 201.0, 0.5, "{}");
    let pid = srv.eid(N);
    let src = health::mk_simple_source("minecraft:mob_attack");
    health::hurt_player_with_attacker(&mut srv.server, pid, src, 1.0, None, Some(cow));
    cow
}

#[test]
fn a_hit_is_forgotten_after_one_hundred_ticks() {
    let (mut srv, _c) = boot();
    let cow = hit_by_cow(&mut srv);
    srv.tick();
    assert_eq!(srv.player(N).last_hurt_by_mob.map(|(id, _)| id), Some(cow), "the hit is remembered");
    srv.tick_n(50);
    assert!(srv.player(N).last_hurt_by_mob.is_some(), "still remembered within 100 ticks");
    srv.tick_n(60);
    assert_eq!(
        srv.player(N).last_hurt_by_mob,
        None,
        "forgotten once more than 100 ticks old (LivingEntity)"
    );
}

#[test]
fn a_dead_attacker_is_forgotten_at_once() {
    let (mut srv, _c) = boot();
    let cow = hit_by_cow(&mut srv);
    srv.tick();
    assert!(srv.player(N).last_hurt_by_mob.is_some(), "the hit is remembered");
    let pid = srv.eid(N);
    let src = health::mk_simple_source("minecraft:player_attack");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, cow, &src, 1000.0, Some(pid));
    srv.tick();
    assert_eq!(
        srv.player(N).last_hurt_by_mob,
        None,
        "a dead attacker is forgotten at once (LivingEntity)"
    );
}
