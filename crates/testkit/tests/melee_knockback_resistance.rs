//! A melee hit's base knockback is `knockback(0.4, ...)` from `dealDefaultKnockback`
//! (`LivingEntity`), and `LivingEntity.knockback` scales it by the victim's
//! knockback resistance and re-rolls a zero direction (`LivingEntity`):
//!
//! ```text
//! power *= 1 - KNOCKBACK_RESISTANCE;   if (power <= 0) return;
//! if (xd*xd + zd*zd < 1e-5) { xd = (random - random) * 0.01; zd = ...; }
//! ```
//!
//! Netherite armour grants 0.1 knockback resistance per piece, so a full netherite victim gets
//! `0.4 * (1 - 0.4) = 0.24` instead of `0.4` (M1). A hit with no horizontal direction still pushes
//! with full power in a random direction (m5).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "KrA";
const V: &str = "KrV";

fn setup(victim_x: f64, victim_z: f64) -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, victim_x, 201.0, victim_z);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    (srv, a, v)
}

/// The victim's own `SetEntityMotion` packets for `eid`, horizontal part.
fn victim_motions_xz(v: &FakeClient, eid: i32) -> Vec<(f64, f64)> {
    v.all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|p| p.id == eid)
        .map(|p| (p.movement.x, p.movement.z))
        .collect()
}

/// `Item.netherite_*` armour: 0.1 knockback resistance per piece (`items.json`, `armor.knockback_resistance`).
#[test]
fn netherite_victim_takes_the_resistance_scaled_push() {
    let (mut srv, mut a, mut v) = setup(0.5, 2.5);
    let veid = srv.eid(V);
    for (item, slot) in [
        ("netherite_helmet", 5),
        ("netherite_chestplate", 6),
        ("netherite_leggings", 7),
        ("netherite_boots", 8),
    ] {
        srv.give(V, item, 1);
        v.equip_armor(&mut srv, item, slot);
    }
    v.sync(&mut srv, 2);
    a.sync(&mut srv, 15); // full attack strength
    a.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 2.5 });
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 6);

    let motions = victim_motions_xz(&v, veid);
    assert_eq!(motions.len(), 1, "one motion packet per landed hit, got {motions:?}");
    // The attacker is at z = 0.5, the victim at z = 2.5: the push runs toward -z, so the
    // victim's z velocity is +power. Power = 0.4 * (1 - 4 * 0.1) = 0.24 (LivingEntity.knockback).
    let (x, z) = motions[0];
    assert!(x.abs() < 1e-6, "no x push on a straight-on hit, got {x}");
    assert!(
        (z - 0.24).abs() < 1e-3,
        "a full netherite victim is pushed 0.24 (0.4 scaled by 1 - 0.4), got {z}"
    );
}

/// Attacker and victim share an x/z position: `knockback` has no direction, so it rerolls one
/// (`LivingEntity`) and the push keeps its full 0.4 power.
#[test]
fn coincident_hit_still_pushes_with_full_power_in_a_random_direction() {
    let (mut srv, mut a, mut v) = setup(0.5, 0.5);
    let veid = srv.eid(V);
    a.sync(&mut srv, 15);
    a.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 0.5 });
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 6);

    let motions = victim_motions_xz(&v, veid);
    assert_eq!(motions.len(), 1, "one motion packet per landed hit, got {motions:?}");
    let (x, z) = motions[0];
    let mag = (x * x + z * z).sqrt();
    assert!(
        (mag - 0.4).abs() < 1e-3,
        "vanilla re-rolls a zero direction, so the horizontal push is the full 0.4, got {mag} ({x}, {z})"
    );
}
