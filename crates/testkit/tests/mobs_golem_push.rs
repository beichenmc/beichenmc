//! `IronGolem.doPush` (`IronGolem`): an `Enemy` that is not a creeper,
//! pushed by the golem, is targeted on a 1-in-20 roll before `super.doPush`
//! (`LivingEntity`). Both sides are NoAI, so the target can only come from
//! the push.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "GolemPushT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // Night, so no zombie burns in daylight (see `mobs_golems.rs`).
    srv.cmd("time set 23000");
    (srv, c)
}

fn mob_target(srv: &TestServer, eid: i32) -> Option<i32> {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })
}

/// Summons `n` NoAI mobs of `kind` inside a 1.4-block box around (`x`, `z`) and
/// returns their eids.
fn cluster(srv: &mut TestServer, kind: &str, x: f64, z: f64, n: usize) -> Vec<i32> {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    for i in 0..n {
        let dx = (i % 6) as f64 * 0.2 - 0.5;
        let dz = (i / 6) as f64 * 0.2 - 0.5;
        srv.cmd(&format!("summon minecraft:{kind} {} 201.0 {} {{NoAI:1b}}", x + dx, z + dz));
    }
    let want = format!("minecraft:{kind}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !before.contains(&e.eid) && !e.removed && e.kind.type_name() == want)
        .map(|e| e.eid)
        .collect()
}

/// Thirty overlapping zombies give about thirty `nextInt(20)` rolls per tick, so
/// the golem targets one of them within a few ticks.
#[test]
fn an_iron_golem_pushing_zombies_targets_one() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:iron_golem 8.5 201.0 0.5 {NoAI:1b}");
    let golem = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:iron_golem" && !e.removed)
        .map(|e| e.eid)
        .expect("golem");
    let zombies = cluster(&mut srv, "zombie", 8.5, 0.5, 30);
    c.sync(&mut srv, 2);
    let mut target = None;
    for _ in 0..6 {
        srv.tick();
        target = target.or(mob_target(&srv, golem));
    }
    let t = target.expect("the golem targets a pushed zombie");
    assert!(zombies.contains(&t), "target {t} is one of the zombies");
}

/// A creeper is excluded (`!(entity instanceof Creeper)`), so the same cluster of
/// creepers never becomes the golem's target.
#[test]
fn an_iron_golem_never_targets_a_pushed_creeper() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:iron_golem 8.5 201.0 0.5 {NoAI:1b}");
    let golem = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:iron_golem" && !e.removed)
        .map(|e| e.eid)
        .expect("golem");
    let _creepers = cluster(&mut srv, "creeper", 8.5, 0.5, 30);
    c.sync(&mut srv, 2);
    for _ in 0..6 {
        srv.tick();
        assert_eq!(mob_target(&srv, golem), None, "a creeper is not targeted");
    }
}

/// A cow is not `Enemy`: the golem pushes it but never targets it.
#[test]
fn an_iron_golem_never_targets_a_pushed_cow() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:iron_golem 8.5 201.0 0.5 {NoAI:1b}");
    let golem = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:iron_golem" && !e.removed)
        .map(|e| e.eid)
        .expect("golem");
    let _cows = cluster(&mut srv, "cow", 8.5, 0.5, 30);
    c.sync(&mut srv, 2);
    for _ in 0..6 {
        srv.tick();
        assert_eq!(mob_target(&srv, golem), None, "a cow is not an enemy");
    }
}
