//! Parrot's poisonous cookie (`Parrot`): a cookie poisons the parrot for 900 ticks and
//! deals `Float.MAX_VALUE` with a `player_attack` source, which kills it; a creative attacker or an
//! invulnerable parrot takes the poison only.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Cookie";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

fn summon(srv: &mut TestServer, kind: &str) -> i32 {
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let out = srv.cmd(&format!("summon {kind} 1.5 201.0 0.5"));
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .expect("summoned mob missing")
}

fn alive(srv: &TestServer, eid: i32) -> bool {
    srv.server.overworld().entities.iter().any(|e| e.eid == eid && !e.removed)
}

fn health(srv: &TestServer, eid: i32) -> Option<f32> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| {
        match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        }
    })
}

fn has_poison(srv: &TestServer, eid: i32) -> bool {
    let id = beichen_server::gameplay::health::effect_id("minecraft:poison");
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).is_some_and(|e| match &e.data {
        EntData::Mob(m) => m.living.effects.contains_key(&id),
        _ => false,
    })
}

/// A cookie kills a parrot and poisons it on the way.
#[test]
fn a_cookie_poisons_and_kills_a_parrot() {
    let (mut srv, mut c) = boot();
    let eid = summon(&mut srv, "minecraft:parrot");
    srv.cmd(&format!("give {N} minecraft:cookie 1"));
    c.sync(&mut srv, 2);
    // Use the cookie on the parrot via the interact path.
    c.interact_entity(&mut srv, eid, 0);
    srv.tick();
    // The hit is lethal at once; the removal runs after `DEATH_DURATION` (20 ticks,
    // `LivingEntity`), so wait for the corpse to go.
    let gone = (1..=60).any(|_| {
        srv.tick();
        !alive(&srv, eid)
    });
    assert!(gone, "a cookie kills the parrot (`Float.MAX_VALUE` player attack)");
}

/// The poison alone lands before the damage kills: a parrot that survives (invulnerable) keeps it.
#[test]
fn the_poison_is_applied_even_when_the_hit_does_not_kill() {
    let (mut srv, mut c) = boot();
    let eid = summon(&mut srv, "minecraft:parrot");
    // Make the parrot invulnerable so only the poison lands (`!player.isCreative() &&
    // isInvulnerable` skips the hurt, `Parrot`).
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.permanently_invulnerable = true;
    }
    srv.cmd(&format!("give {N} minecraft:cookie 1"));
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    srv.tick();
    assert!(alive(&srv, eid), "an invulnerable parrot survives the hit");
    assert!(has_poison(&srv, eid), "the poison is applied regardless");
    // The hit itself is skipped, so the health is whatever the poison has taken: at most one
    // poison tick (1.0) inside this single tick, never the lethal hit.
    let hp = health(&srv, eid).expect("parrot alive");
    assert!(hp > 1.0, "the `Float.MAX_VALUE` hit was skipped for an invulnerable parrot (hp {hp})");
}
