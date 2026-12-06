//! A crossbow bolt is a mob-arrow shot at `MOB_ARROW_POWER = 1.6` (`CrossbowItem`, used by
//! `Pillager.performCrossbowAttack(this, 1.6F)`, `Pillager`, and `Piglin`).
//! `CrossbowItem.shootProjectile` launches it at that speed (`CrossbowItem`), and
//! `ProjectileWeaponItem` never calls `setBaseDamageFromMob`, so the bolt keeps the arrow's default base damage 2.0
//! (`CrossbowItem`, `ProjectileWeaponItem`; the arrow's own default is `AbstractArrow`'s 2.0).
//!
//! The pillager's own `RangedCrossbowAttackGoal` drives the shot here (it pushes `AiAction::ShootCrossbow`), and the
//! bolt is read on the tick it appears.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "CrossbowPower";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Live arrows: `(eid, speed, base damage)`.
fn arrows(srv: &TestServer) -> Vec<(i32, f64, f64)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Arrow { base_damage, .. } => {
                let v = e.vel;
                Some((e.eid, (v.x * v.x + v.y * v.y + v.z * v.z).sqrt(), *base_damage))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_pillager_bolt_is_a_crossbow_shot_at_power_one_point_six() {
    let (mut srv, _c) = boot();
    // The plain form is deliberate: finalizeSpawn gives the pillager its crossbow.
    let _pillager = srv.summon("minecraft:pillager", 8.0, 201.0, 0.5, "");
    let mut seen: Vec<i32> = arrows(&srv).into_iter().map(|(eid, _, _)| eid).collect();
    let mut shot = None;
    for _ in 0..600 {
        srv.tick();
        if let Some(&a) = arrows(&srv).iter().find(|(eid, _, _)| !seen.contains(eid)) {
            shot = Some(a);
            break;
        }
        seen = arrows(&srv).into_iter().map(|(eid, _, _)| eid).collect();
    }
    let (_, speed, base_damage) = shot.expect("the pillager fires a crossbow bolt within 600 ticks");
    assert!(speed > 1.3, "the bolt leaves at the crossbow speed 1.6 (speed {speed:.3}, CrossbowItem)");
    assert_eq!(
        base_damage, 2.0,
        "a crossbow bolt keeps the default base damage: ProjectileWeaponItem never calls setBaseDamageFromMob"
    );
}
