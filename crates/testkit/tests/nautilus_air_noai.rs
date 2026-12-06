//! `Nautilus.baseTick` (`Nautilus`) runs `handleAirSupply` only when `!isNoAi()`. A `NoAI` nautilus
//! out of the water keeps its air; without `NoAI` the air drains.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "NautAirNoAi";

fn land_nautilus(srv: &mut TestServer, nbt: &str) -> i32 {
    srv.setup_platform();
    // A nautilus removes on distance (`AbstractNautilus.removeWhenFarAway`, `AbstractNautilus`): stand the
    // player on the platform so the nautilus stays inside the 128-block radius and the air test is what runs.
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("summon minecraft:nautilus 3.5 201.0 0.5 {nbt}"));
    srv.tick_n(1);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:nautilus")
        .map(|e| e.eid)
        .expect("nautilus");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("nautilus").data {
        m.living.air_supply = 300;
    }
    eid
}

fn air_of(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("nautilus").data {
        EntData::Mob(m) => {
            assert!(matches!(m.variant, MobVariant::Nautilus { .. }), "a nautilus");
            m.living.air_supply
        }
        _ => panic!("not a mob"),
    }
}

/// With `NoAI`, `handleAirSupply` does not run, so the air holds while the nautilus is out of the water.
#[test]
fn a_noai_nautilus_out_of_water_keeps_its_air() {
    let mut srv = TestServer::new().expect("boot");
    let _c = FakeClient::connect(&mut srv, N);
    let eid = land_nautilus(&mut srv, "{NoAI:1b}");
    srv.tick_n(30);
    assert_eq!(air_of(&srv, eid), 300, "a NoAI nautilus does not lose air (Nautilus)");
}

/// Without `NoAI` the same nautilus out of the water loses air each tick (the control).
#[test]
fn a_nautilus_out_of_water_drains_its_air() {
    let mut srv = TestServer::new().expect("boot");
    let _c = FakeClient::connect(&mut srv, N);
    let eid = land_nautilus(&mut srv, "{}");
    srv.tick_n(30);
    assert!(air_of(&srv, eid) < 300, "a nautilus out of water loses air");
}
