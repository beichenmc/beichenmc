//! A sniffer tempted by a holder of `#minecraft:sniffer_food` (`TemptingSensor`):
//! `TEMPTING_PLAYER` gates `canSniff` (`Sniffer`) so the sniffer does not scent,
//! sniff or dig, and `FollowTemptation` walks it to the holder until it is within 3.5 blocks
//! (`FollowTemptation`, `SnifferAi`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SnifferT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// `(x, z)` feet position and sniffer state of the summoned sniffer.
fn sniffer(srv: &TestServer, eid: i32) -> ((f64, f64), i32) {
    let e = srv.server.entity_of(eid).expect("sniffer");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Sniffer { state, .. } = &mob.variant else { panic!("not a sniffer") };
    let f = e.feet_pos();
    ((f.x, f.z), *state)
}

/// A holder of `minecraft:torchflower_seeds` (the sniffer food tag) pulls a sniffer 6 blocks away
/// over; the sniffer stays idle the whole way (`canSniff` is false while tempted) and stops within
/// 3.5 blocks of the holder.
#[test]
fn a_tempted_sniffer_walks_to_the_holder_and_does_not_sniff() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(&format!("give {N} minecraft:torchflower_seeds"));
    assert!(!out.contains("Failed") && !out.contains("Unknown"), "give: {out}");
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "torchflower_seeds");
    c.sync(&mut srv, 2);
    let out = srv.cmd("summon minecraft:sniffer 6.5 201.0 0.5 {Tags:[\"s\"]}");
    assert!(out.contains("Summoned"), "sniffer summon: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:sniffer")
        .map(|e| e.eid)
        .expect("sniffer");
    let ((x0, _), _) = sniffer(&srv, eid);
    let mut reached = false;
    for _ in 0..400 {
        srv.tick();
        let ((x, z), state) = sniffer(&srv, eid);
        assert_eq!(state, 0, "a tempted sniffer never leaves IDLING (Sniffer.State.IDLING)");
        let d = ((x - 0.5).powi(2) + (z - 0.5).powi(2)).sqrt();
        if d < 3.5 {
            reached = true;
            break;
        }
    }
    let ((x1, _), _) = sniffer(&srv, eid);
    assert!(x1 < x0 - 1.0, "the sniffer walked toward the holder ({x0} → {x1})");
    assert!(reached, "the sniffer comes within 3.5 blocks of the holder (FollowTemptation)");
}
