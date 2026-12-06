//! Breach applies to a player's melee hit on an armoured player.
//!
//! `CombatRules.getDamageAfterAbsorb` reads the attacker's weapon (`source.getWeaponItem()`) and lets
//! its Breach enchantment cut the armour's effectiveness (`CombatRules`). A mace's melee hit
//! carries that weapon, so the same hit on a full netherite victim does more damage with Breach IV
//! than without it.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const A: &str = "BreachA";
const V: &str = "BreachV";

fn victim_netherite(srv: &mut TestServer, v: &mut FakeClient) {
    for (item, slot) in [
        ("netherite_helmet", 5),
        ("netherite_chestplate", 6),
        ("netherite_leggings", 7),
        ("netherite_boots", 8),
    ] {
        srv.give(V, item, 1);
        v.equip_armor(srv, item, slot);
    }
    v.sync(srv, 2);
}

/// One full-strength mace swing at the victim; returns the damage it dealt.
fn swing(srv: &mut TestServer, a: &mut FakeClient, v: &mut FakeClient) -> f32 {
    let veid = srv.eid(V);
    srv.player_mut(V).health = 20.0;
    a.sync(srv, 15);
    a.look_at(srv, Vec3 { x: 0.5, y: 202.2, z: 2.5 });
    let hp0 = srv.health(V);
    a.attack(srv, veid);
    v.sync(srv, 2);
    let dealt = hp0 - srv.health(V);
    assert!(dealt > 0.0, "the mace hit must land");
    v.sync(srv, 25);
    dealt
}

#[test]
fn breach_lowers_armour_effectiveness_on_a_player_melee_hit() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.give(A, "mace", 1);
    a.hold(&mut srv, "mace");
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 0.5, 201.0, 2.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    victim_netherite(&mut srv, &mut v);

    let plain = swing(&mut srv, &mut a, &mut v);
    srv.cmd(&format!("enchant {A} breach 4"));
    a.sync(&mut srv, 2);
    let breached = swing(&mut srv, &mut a, &mut v);
    assert!(
        breached > plain + 0.5,
        "Breach IV must cut the netherite victim's armour: plain {plain}, breach {breached}"
    );
}
