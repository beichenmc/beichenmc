//! `AreaEffectCloud.serverTick` (`AreaEffectCloud`) on the live server.
//! - `radiusPerTick == 0` skips the `< 0.5` discard (`AreaEffectCloud`): a small cloud with no shrink
//!   stays alive, it is only the non-zero rate that discards it.
//! - `radiusOnUse` is applied once per new victim inside the sweep (`AreaEffectCloud`), not once per
//!   application tick: two victims inside a radius-3 cloud shrink it by `2 * 0.5` to 2.0.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_rules::effects::{MobEffect, MobEffectInstance};

const N: &str = "AreaCloud";

/// A joined player on the platform keeps the chunks ticking. Midnight keeps the zombies out of the sun.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    srv.tick_n(2);
    (srv, c)
}

/// A poison cloud at (6.5, 6.5), clear of the player on the origin, with no radius shrink and no wait, as a lingering
/// cloud with `radiusPerTick` and `waitTime` set to zero.
fn spawn_cloud(srv: &mut TestServer, radius: f32, radius_on_use: f32) -> i32 {
    let poison = MobEffect::from_name("minecraft:poison").expect("poison");
    let eid = entities::spawn_area_effect_cloud(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(6.5, 201.25, 6.5),
        vec![MobEffectInstance::new(poison, 200)],
        radius,
        -1,
        None,
    );
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::AreaCloud { radius_per_tick, wait_time, radius_on_use: on_use, .. } = &mut e.data {
            *radius_per_tick = 0.0;
            *wait_time = 0;
            *on_use = radius_on_use;
        }
    }
    eid
}

fn cloud_radius(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("cloud").data {
        EntData::AreaCloud { radius, .. } => *radius,
        _ => panic!("not a cloud"),
    }
}

fn is_poisoned(srv: &TestServer, eid: i32) -> bool {
    let poison = MobEffect::from_name("minecraft:poison").expect("poison").id;
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.effects.contains_key(&poison),
        _ => false,
    }
}

#[test]
fn a_cloud_without_radius_shrink_is_not_discarded_by_its_small_radius() {
    let (mut srv, _c) = boot();
    let eid = spawn_cloud(&mut srv, 0.3, 0.0);
    srv.tick_n(12);
    assert!(
        srv.server.entity_of(eid).is_some_and(|e| !e.removed),
        "radiusPerTick 0 skips the < 0.5 discard (AreaEffectCloud)"
    );
}

#[test]
fn radius_on_use_is_applied_once_per_victim() {
    let (mut srv, _c) = boot();
    let a = srv.summon_eid("minecraft:cow", 7.5, 201.0, 6.5, "{NoAI:1b}");
    let b = srv.summon_eid("minecraft:cow", 6.5, 201.0, 7.5, "{NoAI:1b}");
    let eid = spawn_cloud(&mut srv, 3.0, -0.5);
    // The first application sweep runs on tick_count 5 (`tickCount % 5 == 0`), and the next on tick 10.
    srv.tick_n(6);
    assert!(is_poisoned(&srv, a), "the first victim is affected");
    assert!(is_poisoned(&srv, b), "the second victim is affected");
    let radius = cloud_radius(&srv, eid);
    assert!(
        (radius - 2.0).abs() < 1e-4,
        "two victims shrink the cloud by 2 * radiusOnUse, not once per tick: radius {radius}"
    );
}
