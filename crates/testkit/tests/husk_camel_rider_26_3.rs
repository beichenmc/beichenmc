//! `Husk.finalizeSpawn`'s camel-husk pass (`Husk`): a husk that spawns naturally, with
//! room for a camel husk, rides one 10% of the time; the husk takes an iron spear, and a parched
//! rider sits on the camel. `triedToSpawnCamelHusk` is `spawnReason != NATURAL`, so no other
//! spawn reason gets a camel at all.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::spawn_mob_finalized;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::Vec3;

/// Spawns `n` husks with `reason`, each in its own column so the camels do not collide.
fn spawn_husks(srv: &mut TestServer, n: i32, reason: &str) {
    for i in 0..n {
        let feet = Vec3::new(0.5 + 3.0 * i as f64, 210.0, 0.5);
        spawn_mob_finalized(&mut srv.server, LevelId::OVERWORLD, "minecraft:husk", feet, 0.0, reason)
            .expect("husk spawns");
    }
}

/// Husks whose vehicle is a camel husk, with that camel's passengers and the husk's main hand.
fn riders(srv: &TestServer) -> Vec<(i32, i32, String, Vec<i32>)> {
    let ents = &srv.server.overworld().entities;
    let mut out = Vec::new();
    for e in ents.iter() {
        if e.removed || e.kind.type_name() != "minecraft:husk" {
            continue;
        }
        let Some(camel) = e.vehicle else { continue };
        if ents.iter().find(|c| c.eid == camel).map(|c| c.kind.type_name()) != Some("minecraft:camel_husk") {
            continue;
        }
        let hand = match &e.data {
            EntData::Mob(m) => m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].item.name().to_string(),
            _ => String::new(),
        };
        let passengers = ents.iter().find(|c| c.eid == camel).map(|c| c.passengers.clone()).unwrap_or_default();
        out.push((e.eid, camel, hand, passengers));
    }
    out
}

fn kind_of(srv: &TestServer, eid: i32) -> String {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).map(|e| e.kind.type_name().to_string()).unwrap_or_default()
}

/// Natural husks: some ride a camel husk, with a parched rider on it and an iron spear in hand.
#[test]
fn a_natural_husk_sometimes_rides_a_camel_husk_with_a_parched_rider() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    spawn_husks(&mut srv, 80, "natural");
    let riders = riders(&srv);
    assert!(!riders.is_empty(), "a 10% roll over 80 natural husks gives at least one camel rider");
    for (husk, camel, hand, passengers) in &riders {
        assert_eq!(kind_of(&srv, *camel), "minecraft:camel_husk", "the husk {husk} rides a camel husk");
        assert_eq!(hand, "minecraft:iron_spear", "the rider husk holds the iron spear (Husk)");
        let parched = passengers.iter().any(|&p| kind_of(&srv, p) == "minecraft:parched");
        assert!(parched, "the camel husk carries a parched rider (Husk)");
    }
}

/// A husk from any other spawn reason never tries the camel (`triedToSpawnCamelHusk`).
#[test]
fn a_husk_that_does_not_spawn_naturally_never_rides_a_camel() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    spawn_husks(&mut srv, 80, "spawner");
    assert!(riders(&srv).is_empty(), "no camel for a non-natural husk");
    let camels = srv.server.overworld().entities.iter().filter(|e| e.kind.type_name() == "minecraft:camel_husk").count();
    assert_eq!(camels, 0);
}
