//! Tadpole growth (port of `Tadpole`).
//!
//! `Tadpole.aiStep` advances the tadpole's own age counter (`age + 1` per
//! tick) and at `ticksToBeFrog` (24000) `ageUp()` converts the entity to a
//! `Frog` in place (`convertTo`), which also marks it persistent. `Age` is a
//! saved field, so a summon near the threshold drives the conversion
//! deterministically.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "TadpoleT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn count(srv: &TestServer, kind: &str) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == kind && !e.removed)
        .count()
}

/// The tadpole converts to a frog when its growth counter reaches the
/// threshold.
#[test]
fn tadpole_grows_into_a_frog() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:tadpole 6.5 201.0 0.5 {Tags:["t"],Age:23990}"#);
    assert!(out.contains("Summoned"), "tadpole summon: {out}");
    c.sync(&mut srv, 2);
    assert_eq!(count(&srv, "minecraft:tadpole"), 1, "tadpole summoned");
    assert_eq!(count(&srv, "minecraft:frog"), 0, "no frog before the growth");

    for _ in 0..40 {
        srv.tick();
        if count(&srv, "minecraft:frog") > 0 {
            break;
        }
    }
    assert_eq!(count(&srv, "minecraft:frog"), 1, "the tadpole became a frog");
    assert_eq!(count(&srv, "minecraft:tadpole"), 0, "the tadpole is gone");
    // `ageUp`'s `frog.setPersistenceRequired()` (`Tadpole`).
    let persistent = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:frog")
        .map(|e| match &e.data {
            EntData::Mob(m) => m.persistence_required,
            _ => false,
        })
        .unwrap_or(false);
    assert!(persistent, "the frog is persistent");
}

/// An age-locked tadpole never advances (`Tadpole.isAgeLocked` gate,
/// `Tadpole`).
#[test]
fn age_locked_tadpole_does_not_grow() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        r#"summon minecraft:tadpole 6.5 201.0 0.5 {Tags:["t"],Age:23990,AgeLocked:1b}"#,
    );
    assert!(out.contains("Summoned"), "tadpole summon: {out}");
    for _ in 0..60 {
        srv.tick();
    }
    assert_eq!(count(&srv, "minecraft:tadpole"), 1, "still a tadpole");
    assert_eq!(count(&srv, "minecraft:frog"), 0, "never grew");
}
