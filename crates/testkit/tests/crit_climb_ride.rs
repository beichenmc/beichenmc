//! `Player.canCriticalAttack` (`Player`) reads `onClimbable()`, `isInWater()` and
//! `isPassenger()` from the attacker. A falling hit from a ladder is not a crit, so it deals the
//! plain attack damage, and the same falling hit off the ladder deals 1.5x (`Player`).

use beichen_testkit::{FakeClient, TestServer};

const A: &str = "CrtA";
const V: &str = "CrtV";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 0.5, 201.0, 2.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    (srv, a, v)
}

/// One full-strength swing with the attacker's air state set as given; returns the damage dealt.
///
/// The cooldown is waited out on the ground; the air state is written right before the swing, so the
/// server's own ground check (the platform under the feet) cannot reset it before the hit is handled.
fn swing(srv: &mut TestServer, a: &mut FakeClient, v: &mut FakeClient, falling: bool) -> f32 {
    let veid = srv.eid(V);
    a.look_at(srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 2.5 });
    a.sync(srv, 15); // full attack strength, on the ground
    a.on_ground = !falling;
    srv.player_mut(A).on_ground = !falling;
    srv.player_mut(A).fall_distance = if falling { 3.0 } else { 0.0 };
    let hp0 = srv.health(V);
    a.attack_queued(veid);
    a.sync(srv, 1);
    v.sync(srv, 2);
    let dealt = hp0 - srv.health(V);
    assert!(dealt > 0.0, "the swing must land");
    // Drop out of the victim's invulnerability window and back onto the ground before the next swing.
    a.on_ground = true;
    srv.player_mut(A).on_ground = true;
    srv.player_mut(A).fall_distance = 0.0;
    v.sync(srv, 25);
    dealt
}

/// Control: a falling hit with no ladder or vehicle is a critical hit (1.5x).
#[test]
fn falling_hit_off_a_ladder_is_a_critical_hit() {
    let (mut srv, mut a, mut v) = boot();
    let ground = swing(&mut srv, &mut a, &mut v, false);
    let crit = swing(&mut srv, &mut a, &mut v, true);
    assert!(
        (crit - 1.5 * ground).abs() < 1e-3,
        "a falling hit is a crit (1.5x): ground {ground}, falling {crit}"
    );
}

/// A falling hit from a ladder is not a crit: `onClimbable()` is true, so `canCriticalAttack` is false.
#[test]
fn falling_hit_from_a_ladder_is_not_a_critical_hit() {
    let (mut srv, mut a, mut v) = boot();
    let ground = swing(&mut srv, &mut a, &mut v, false);
    srv.cmd("setblock 0 201 0 minecraft:ladder");
    a.sync(&mut srv, 2);
    let climb = swing(&mut srv, &mut a, &mut v, true);
    assert!(
        (climb - ground).abs() < 1e-3,
        "a falling hit from a ladder must not crit (vanilla canCriticalAttack reads onClimbable): ground {ground}, ladder {climb}"
    );
}
