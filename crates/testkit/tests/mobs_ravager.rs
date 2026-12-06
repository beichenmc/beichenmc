//! Ravager behaviour (port of `Ravager`).
//!
//! - `Ravager.aiStep`'s counter trip (`Ravager`): a stunned
//!   ravager (`StunTick`) plays the roar sound at 0, sets `roarTick = 20` and
//!   `roar()` fires ten ticks later.
//! - `Ravager.roar`: 6.0 melee damage to every non-illager
//!   living entity in the inflated-4 box, `strongKnockback` on every
//!   non-player.
//!
//! `StunTick` is a saved field, so the summon drives the whole
//! cycle deterministically; `NoAI` keeps the melee goal out of the way.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "RavT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    // TAG + type — see the `Option` variant above.
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed && e.tags.iter().any(|t| t == tag))
        .or_else(|| {
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| e.kind.type_name() == kind && !e.removed)
        })
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} (tag {tag:?}) missing"))
}

fn health(srv: &TestServer, eid: i32) -> f32 {
    srv.server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        })
        .unwrap_or(0.0)
}

/// A stunned ravager recovers into the roar: 6.0 damage + knockback on a
/// nearby victim.
#[test]
fn ravager_roars_out_of_the_stun() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let r = srv.cmd(r#"summon minecraft:ravager 6.5 201.0 0.5 {Tags:["t"],NoAI:1b,StunTick:1}"#);
    assert!(r.contains("Summoned"), "ravager summon: {r}");
    let ravager = find(&srv, "minecraft:ravager", "t");
    let z = srv.cmd(r#"summon minecraft:cow 3.5 201.0 0.5 {Tags:["t"],NoAI:1b}"#);
    assert!(z.contains("Summoned"), "cow summon: {z}");
    let zombie = find(&srv, "minecraft:cow", "t");
    c.sync(&mut srv, 4);

    let before = health(&srv, zombie);
    let mut lowest = before;
    let mut knocked = false;
    for _ in 0..40 {
        srv.tick();
        lowest = lowest.min(health(&srv, zombie));
        if let Some(e) = srv.server.entity_of(zombie) {
            if e.vel.x.abs() > 0.05 || e.vel.z.abs() > 0.05 || e.vel.y > 0.05 {
                knocked = true;
            }
        }
        if lowest < before && knocked {
            break;
        }
    }
    assert_eq!(
        before - lowest,
        6.0,
        "the roar deals exactly 6.0 damage (stun → roar cycle)"
    );
    assert!(knocked, "the roar's strong knockback never moved the victim");
    // The ravager itself survived and still exists.
    assert!(srv.server.entity_of(ravager).is_some());
}

/// The player takes the same 6.0 roar damage (`Ravager`); the
/// player-only exemption from `strongKnockback` still leaves the
/// ordinary melee-hit knockback from the damage pipeline, so this asserts the
/// damage half only.
#[test]
fn ravager_roar_damages_players() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let r = srv.cmd(r#"summon minecraft:ravager 3.5 201.0 0.5 {Tags:["t"],NoAI:1b,StunTick:1}"#);
    assert!(r.contains("Summoned"), "ravager summon: {r}");
    c.sync(&mut srv, 4);
    let before = srv.health(N);
    let mut lowest = before;
    for _ in 0..40 {
        srv.tick();
        lowest = lowest.min(srv.health(N));
        if lowest < before {
            break;
        }
    }
    assert_eq!(
        before - lowest,
        6.0,
        "the roar deals 6.0 damage to a player ({before} -> {lowest})"
    );
}

/// `Ravager.blockedByItem` (`Ravager`, 26.3): whichever branch
/// runs, the defender gets `syncVelocity = true`. For a mob that is
/// the mob `hurt_marked` flag, which `tick_mob` turns into a motion packet.
#[test]
fn ravager_blocked_by_mob_defender_syncs_velocity() {
    let (mut srv, _c) = boot();
    let r = srv.cmd(r#"summon minecraft:ravager 6.5 201.0 0.5 {Tags:["t"],NoAI:1b}"#);
    assert!(r.contains("Summoned"), "ravager summon: {r}");
    let ravager = find(&srv, "minecraft:ravager", "t");
    let z = srv.cmd(r#"summon minecraft:cow 3.5 201.0 0.5 {Tags:["u"],NoAI:1b}"#);
    assert!(z.contains("Summoned"), "cow summon: {z}");
    let cow = find(&srv, "minecraft:cow", "u");

    beichen_server::gameplay::mobs::ravager::blocked_by_item(&mut srv.server, ravager, cow);

    let flagged = match srv.server.entity_of(cow).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.ai.state.hurt_marked,
        _ => false,
    };
    assert!(flagged, "the blocked mob defender's hurt_marked flag is not set");
}
