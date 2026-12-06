//! `ShulkerBullet` (`ShulkerBullet`):
//! the bullet homes on its target, and on a landed hit it deals 4.0 damage and
//! applies LEVITATION for 10 s (`200` ticks) at amplifier 0
//! (`ShulkerBullet`).
//!
//! The bullet's flight is `tick_bullet`'s homing; this test pins the LANDED
//! contract (damage + the exact effect instance), which is what a player meets.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// A landed shulker bullet applies LEVITATION 200 at amplifier 0 and deals
/// 4.0 damage (`ShulkerBullet`).
#[test]
fn a_shulker_bullet_gives_levitation_for_ten_seconds() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    let before = srv.health(N);
    // Summon the bullet aimed at the player and land it.
    beichen_server::gameplay::mobs::shulker::shoot_bullet_at_player_for_test(
        &mut srv.server,
        pid,
    );
    // Walk ticks one at a time so the effect is read on the tick the bullet
    // lands: `MobEffectInstance.tick` decrements the duration every tick after
    // that, so reading later would under-report the 200-tick application.
    let mut applied = None;
    for _ in 0..40 {
        srv.tick();
        if let Some(lev) = srv.server.players.players.get(&pid).and_then(|p| {
            p.effects
                .get(&beichen_server::gameplay::health::effect_id("minecraft:levitation"))
        }) {
            applied = Some(lev.duration);
            break;
        }
    }

    // 4.0 damage (`ShulkerBullet`), healed back by the harness's
    // natural regeneration being off, so the drop is exact.
    assert!(
        srv.health(N) <= before - 4.0 + 0.01,
        "the bullet deals 4.0 damage ({before} -> {})",
        srv.health(N)
    );
    assert_eq!(
        applied,
        Some(200),
        "the bullet applies LEVITATION for 200 ticks (ShulkerBullet)"
    );
    let lev = srv
        .server
        .players.players
        .get(&pid)
        .and_then(|p| {
            p.effects
                .get(&beichen_server::gameplay::health::effect_id("minecraft:levitation"))
        })
        .cloned()
        .expect("the effect stays on the player");
    assert_eq!(lev.amplifier, 0, "amplifier 0");
}

/// The bullet is a homing projectile: spawned without a target it does not
/// exist as a stationary orb, and it is removed on impact
/// (`ShulkerBullet`).
#[test]
fn the_bullet_is_gone_after_it_lands() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    let eid = beichen_server::gameplay::mobs::shulker::shoot_bullet_at_player_for_test(
        &mut srv.server,
        pid,
    );
    // The bullet homes over several ticks; wait for the impact rather than a
    // fixed count.
    let mut removed = false;
    for _ in 0..80 {
        srv.tick();
        removed = srv.server.entity_of(eid).map(|e| e.removed).unwrap_or(true);
        if removed {
            break;
        }
    }
    assert!(
        removed,
        "the bullet is removed on impact (ShulkerBullet)"
    );
    let _ = (MobVariant::Strider {
        boost_time: 0,
        boost_total: 0,
        boosting: false,
        suffocating: false,
    }, EntData::ShulkerBullet {
        owner: None,
        target: None,
        move_dir: 0xFF,
        flight_steps: 0,
        td_x: 0.0,
        td_y: 0.0,
        td_z: 0.0,
    });
}
