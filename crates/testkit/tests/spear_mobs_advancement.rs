//! `adventure/spear_many_mobs` (`SpearMobsTrigger`, `count` 5): a player's kinetic spear charge
//! that stabs five living targets completes it, four do not.
//!
//! Vanilla: `KineticWeapon.damageEntities` (`KineticWeapon`) raises
//! `SPEAR_MOBS_TRIGGER` with `livingEntity.stabbedEntities(e -> e instanceof LivingEntity)`
//! after a charge that affected anything; `SpearMobsTrigger.TriggerInstance.matches`
//! (`SpearMobsTrigger`) is `requiredCount >= count`.
//!
//! Driven the way `spear_stab.rs` drives a charge: the iron spear's `delay_ticks` is 12, and
//! the attacker closes 0.3 blocks per tick. The targets stand 6.0-8.0 blocks ahead, so on the
//! delay tick (attacker at x≈4.1) every one of them is inside the survival `max_reach` of 4.5
//! on the same ray and is stabbed in one charge.

use beichen_server::gameplay::advancements;
use beichen_testkit::{FakeClient, TestServer};

const A: &str = "SpearChargeA";
const TARGETS: [&str; 5] = ["SpearChargeT1", "SpearChargeT2", "SpearChargeT3", "SpearChargeT4", "SpearChargeT5"];
const SPEAR_MANY_MOBS: &str = "minecraft:adventure/spear_many_mobs";

/// Attacker at x=0.5 facing +X holding an iron spear; `targets` living players in a row ahead.
/// The clients are returned so they stay connected for the run.
fn boot(targets: usize) -> (TestServer, FakeClient, Vec<FakeClient>, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut clients = Vec::new();
    for name in &TARGETS[..targets] {
        clients.push(FakeClient::connect(&mut srv, name));
    }
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:iron_spear 1"));
    a.hold(&mut srv, "iron_spear");
    for (i, name) in TARGETS[..targets].iter().enumerate() {
        srv.tp(name, 6.0 + 0.5 * i as f64, 201.0, 0.5);
        srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    a.sync(&mut srv, 4);
    let aeid = srv.eid(A);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.y_rot = -90.0;
        p.x_rot = 0.0;
    }
    srv.tick_n(2);
    (srv, a, clients, aeid)
}

/// One tick of the charge run: close 0.3 blocks along +X and face +X (the fake client's
/// movement packets reset the yaw, so it is pinned every tick).
fn charge_step(srv: &mut TestServer, aeid: i32) {
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.pos.x += 0.3;
        p.y_rot = -90.0;
        p.x_rot = 0.0;
    }
    srv.tick();
}

fn done(srv: &TestServer, eid: i32, id: &str) -> bool {
    let t = advancements::tree();
    let idx = t.index_of(id).unwrap_or_else(|| panic!("{id} missing"));
    advancements::state_of(&srv.server, eid).is_some_and(|s| s.is_done(&t, idx))
}

/// Charge until the delay has passed and the stab has landed (or 40 ticks), then report
/// whether the stabs reached the server. Returns the number of targets whose health dropped.
fn charge(targets: usize) -> (TestServer, i32, usize) {
    let (mut srv, mut a, _clients, aeid) = boot(targets);
    a.use_item(&mut srv, 0);
    let before: Vec<f32> = TARGETS[..targets].iter().map(|n| srv.health(n)).collect();
    for _ in 0..40 {
        charge_step(&mut srv, aeid);
        if TARGETS[..targets].iter().zip(&before).all(|(n, h)| srv.health(n) < *h) {
            break;
        }
    }
    let hit = TARGETS[..targets].iter().zip(&before).filter(|(n, h)| srv.health(n) < **h).count();
    (srv, aeid, hit)
}

#[test]
fn a_charge_stabbing_five_living_targets_completes_spear_many_mobs() {
    let (srv, aeid, hit) = charge(5);
    assert_eq!(hit, 5, "every target on the charge ray is stabbed on the delay tick");
    assert!(done(&srv, aeid, SPEAR_MANY_MOBS), "five stabbed living entities meet count 5");
}

#[test]
fn a_charge_stabbing_four_living_targets_does_not_complete_spear_many_mobs() {
    let (srv, aeid, hit) = charge(4);
    assert_eq!(hit, 4, "every target on the charge ray is stabbed on the delay tick");
    assert!(!done(&srv, aeid, SPEAR_MANY_MOBS), "four stabbed living entities are short of count 5");
}
