//! Bee hive interplay (port of `Bee`'s hive goals).
//!
//! A nectar-carrying bee flies to its recorded `hive_pos` (`Bee`, the approach), and
//! within two blocks of the hive enters it (`Bee.BeeEnterHiveGoal`, `Bee`, which calls
//! `BeehiveBlockEntity.addOccupant`, `BeehiveBlockEntity`). The bee is stored as an
//! occupant with its nectar and removed from the level. Entering adds no honey: the honey level rises
//! when the hive releases the bee with its nectar delivered (`BeehiveBlockEntity`,
//! covered by the `beehive_block` suite).
//!
//! `hive_pos` is read from NBT as an int array (`HasNectarb,hive_pos:[I;…]`), matching the save
//! format (`Bee`).

use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "BeeT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn live_bee(srv: &TestServer) -> Option<(bool, bool)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:bee" && !e.removed)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match &m.variant {
                beichen_player::entity::living::MobVariant::Bee { has_nectar, .. } => Some((true, *has_nectar)),
                _ => None,
            },
            _ => None,
        })
}

fn honey_level(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server
        .level(LevelId(0))
        .world
        .block_state(pos)
        .property("honey_level")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(-1)
}

fn occupants(srv: &TestServer, pos: BlockPos) -> usize {
    srv.server.level(LevelId(0)).world.beehive(pos).map(|h| h.occupant_count()).unwrap_or(0)
}

/// A nectar bee flies to its hive, enters it, and is stored with its nectar. The honey level stays 0.
#[test]
fn a_nectar_bee_flies_into_its_hive_and_is_stored_without_honey() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("setblock 3 201 1 minecraft:beehive");
    assert!(!out.contains("Failed"), "beehive setblock: {out}");
    let hive = BlockPos::new(3, 201, 1);
    assert_eq!(honey_level(&srv, hive), 0, "fresh hive has honey level 0");

    let s = srv.cmd(r#"summon minecraft:bee 1.5 201.0 0.5 {Tags:["t"],HasNectar:1b,hive_pos:[I;3,201,1]}"#);
    assert!(s.contains("Summoned"), "bee summon: {s}");
    c.sync(&mut srv, 2);
    assert_eq!(live_bee(&srv), Some((true, true)), "the bee starts with nectar");

    let mut stored = 0;
    for _ in 0..300 {
        srv.tick();
        stored = occupants(&srv, hive);
        if stored >= 1 {
            break;
        }
    }
    assert_eq!(stored, 1, "the bee entered and the hive stores it");
    assert!(live_bee(&srv).is_none(), "the entered bee is removed from the level");
    assert_eq!(honey_level(&srv, hive), 0, "entering adds no honey; release delivers it");
}
