//! Sprint is dropped only by a hit that carries sprint knockback.
//!
//! `Player.attack` calls `causeExtraKnockback(..., knockbackAmount, ...)`, and only the
//! `knockbackAmount > 0` branch of that calls `this.setSprinting(false)` (`Player`).
//! A weak sprinting hit (attack strength below 0.9, no Knockback enchant) therefore keeps the
//! sprint, and the next swing can still crit only if it is not sprinting (`canCriticalAttack`,
//! `Player`). A full-strength sprint hit drops it.

use beichen_testkit::{FakeClient, TestServer};

const A: &str = "SprA";
const V: &str = "SprV";

fn setup() -> (TestServer, FakeClient, FakeClient) {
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

fn sprinting(srv: &TestServer) -> bool {
    srv.server.players.players[&srv.eid(A)].input_sprint
}

/// A sprinting swing with attack strength 0.9 and above is a full hit: sprint knockback applies and
/// the sprint is dropped (`Player`).
#[test]
fn full_strength_sprint_hit_stops_sprinting() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);
    a.input(&mut srv, true, false);
    a.sync(&mut srv, 15); // full attack strength
    assert!(sprinting(&srv), "precondition: the attacker is sprinting before the swing");
    let hp0 = srv.health(V);
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 2);
    assert!(srv.health(V) < hp0, "the full-strength hit must land");
    assert!(!sprinting(&srv), "a hit with sprint knockback drops the sprint");
}

/// The weak sprinting hit lands with no sprint knockback and keeps the sprint. A hit resets the attack
/// cooldown (`Player.attack` → `resetAttackStrengthTicker`), so the weak swing is the first one after a
/// full-strength hit on a second, NoAI zombie.
#[test]
fn weak_sprint_hit_keeps_sprinting() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);
    let zeid = srv.summon("zombie", -1.5, 201.0, 0.5, "{NoAI:1b}");
    a.sync(&mut srv, 2);
    a.input(&mut srv, true, false);
    a.sync(&mut srv, 15); // full attack strength
    a.attack(&mut srv, zeid); // full-strength sprint hit on the zombie: drops the sprint
    assert!(!sprinting(&srv), "precondition: the full-strength hit dropped the sprint");

    a.input(&mut srv, true, false);
    assert!(sprinting(&srv), "precondition: the attacker is sprinting again");
    let hp0 = srv.health(V);
    a.attack(&mut srv, veid); // no sync: attack strength is near zero
    v.sync(&mut srv, 2);
    assert!(srv.health(V) < hp0, "the weak hit must still land");
    assert!(
        sprinting(&srv),
        "vanilla only calls setSprinting(false) inside knockbackAmount > 0 (Player); a weak hit keeps sprint"
    );
}
