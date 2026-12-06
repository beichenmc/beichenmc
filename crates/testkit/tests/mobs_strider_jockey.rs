//! Strider jockey spawn (port of `Strider.finalizeSpawn`, `Strider`).
//!
//! An adult strider spawned with monsters on rolls `nextInt(30) == 0` for a zombified-piglin
//! jockey: the piglin is mounted, holds a warped fungus on a stick, and the strider
//! carries a saddle with a guaranteed drop (`setGuaranteedDrop`, drop chance 2.0). Otherwise
//! `nextInt(10) == 0` makes a baby strider jockey.
//!
//! The rolls are seeded, so the same striders are picked on every run; the test summons enough
//! striders that the 1-in-30 piglin roll lands.

use beichen_player::entity::living::{SLOT_MAINHAND, SLOT_SADDLE};
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;
use mc_data::item::Item;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

/// Every adult strider with a zombified-piglin rider: `(strider eid, rider eid)`.
fn piglin_riders(srv: &TestServer) -> Vec<(i32, i32)> {
    let ents = &srv.server.overworld().entities;
    ents.iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:strider")
        .flat_map(|s| {
            s.passengers
                .iter()
                .filter(|&&rider| {
                    ents.iter().any(|r| {
                        r.eid == rider && !r.removed && r.kind.type_name() == "minecraft:zombified_piglin"
                    })
                })
                .map(move |&rider| (s.eid, rider))
        })
        .collect()
}

/// The equipment of a store mob, `None` for anything else.
fn mob_equipment(srv: &TestServer, eid: i32) -> Option<(Item, Item, f32)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => Some((
            m.living.equipment[SLOT_MAINHAND].item,
            m.living.equipment[SLOT_SADDLE].item,
            m.living.drop_chances[SLOT_SADDLE],
        )),
        _ => None,
    }
}

/// A piglin jockey holds a warped fungus on a stick and its strider a saddle that always drops
/// (`Strider`).
#[test]
fn strider_with_a_piglin_jockey_gets_the_stick_and_a_guaranteed_saddle() {
    let mut srv = boot();
    let mut i = 0;
    'summon: for x in (-12..=12).step_by(2) {
        for z in (-12..=12).step_by(2) {
            let out = srv.cmd(&format!("summon minecraft:strider {x}.5 201.0 {z}.5"));
            assert!(out.contains("Summoned"), "strider summon: {out}");
            i += 1;
            if i == 90 {
                break 'summon;
            }
        }
    }
    for _ in 0..4 {
        srv.tick();
    }
    let riders = piglin_riders(&srv);
    assert!(
        !riders.is_empty(),
        "no zombified-piglin jockey among {i} striders (Strider)"
    );
    let stick = Item::from_name("minecraft:warped_fungus_on_a_stick").expect("stick item");
    let saddle = Item::from_name("minecraft:saddle").expect("saddle item");
    for (strider, rider) in riders {
        let (rider_main, _, _) = mob_equipment(&srv, rider).expect("rider is a mob");
        assert_eq!(rider_main, stick, "the piglin jockey holds the stick (Strider)");
        let (_, strider_saddle, drop) = mob_equipment(&srv, strider).expect("strider is a mob");
        assert_eq!(strider_saddle, saddle, "the strider wears its saddle (Strider)");
        assert_eq!(drop, 2.0, "the saddle is a guaranteed drop (Strider)");
    }
}
