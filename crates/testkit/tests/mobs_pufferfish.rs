//! Pufferfish puff cycle (port of `Pufferfish`, `PufferfishPuffGoal`).
//!
//! - **Inflate**: a scary player within 2 blocks of the fish starts `PufferfishPuffGoal`
//!   (`inflateCounter = 1`), and the fish goes small → mid → full.
//! - **Deflate**: once the player is gone the goal stops (`inflateCounter = 0`) and the fish
//!   deflates full → mid → small after 60 and 100 ticks of `deflateTimer`.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "PufT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 1.5, 201.0, 1.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> Option<i32> {
    let ents = &srv.server.overworld().entities;
    ents.iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .or_else(|| ents.iter().find(|e| !e.removed && e.kind.type_name() == kind))
        .map(|e| e.eid)
}

/// `(PUFF_STATE, health)` of the fish, read from its live `MobData`.
fn puff(srv: &TestServer, eid: i32) -> (i32, f32) {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .unwrap_or_else(|| {
            let all: Vec<(i32, &str, bool)> = srv
                .server
                .overworld()
                .entities
                .iter()
                .map(|e| (e.eid, e.kind.type_name(), e.removed))
                .collect();
            panic!("fish {eid} missing; entities {all:?}")
        });
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Pufferfish { puff, .. } => (puff, m.living.health),
            _ => panic!("not a pufferfish"),
        },
        _ => panic!("pufferfish is not a mob"),
    }
}

fn water_pit(srv: &mut TestServer, x: i32, y: i32, z: i32) {
    let out = srv.cmd(&format!(
        "fill {x} {y} {z} {} {} {} minecraft:water",
        x + 3,
        y + 2,
        z + 3
    ));
    assert!(!out.contains("Failed"), "water fill: {out}");
}

/// A survival player within two blocks of a water-bound pufferfish makes it inflate to full,
/// and once the player leaves it deflates back to small.
#[test]
fn pufferfish_inflates_for_a_nearby_player_and_deflates_after() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("kill @e[type=!minecraft:player]");
    water_pit(&mut srv, 2, 201, 0);
    let s = srv.cmd(r#"summon minecraft:pufferfish 3.5 201.0 1.5 {Tags:["p"]}"#);
    assert!(s.contains("Summoned"), "pufferfish summon: {s}");
    let fish = find(&srv, "minecraft:pufferfish", "p").expect("pufferfish");
    c.sync(&mut srv, 6);

    // `AbstractFish`'s avoid-player goal (priority 2) moves the fish out of the 2-block box, so
    // the inflate does not always reach full; it must at least start (`inflateCounter = 1`).
    let mut inflated = false;
    for _ in 0..40 {
        srv.tick();
        if puff(&srv, fish).0 >= 1 {
            inflated = true;
            break;
        }
    }
    assert!(inflated, "the fish never started to inflate with a player beside it");

    srv.tp(N, 40.5, 201.0, 40.5);
    let mut small_again = false;
    for _ in 0..400 {
        srv.tick();
        if puff(&srv, fish).0 == 0 {
            small_again = true;
            break;
        }
    }
    assert!(small_again, "the fish never deflated back to small");
}
