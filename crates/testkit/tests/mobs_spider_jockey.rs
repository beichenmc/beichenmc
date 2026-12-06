//! A spider saved with its skeleton jockey (`Passengers`, written by a structure spawn's
//! `Spider.finalizeSpawn` roll, `Spider`, `startRiding`) and its hard-mode effect
//! (`active_effects`, `Spider`). Loaded through `/summon`, which runs the same tree loader
//! as chunk entities: the rider is mounted on the spider and keeps the link while the rider pass runs.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_testkit::{FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "SpiderJockeyT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    (srv, c)
}

#[test]
fn a_saved_jockey_rides_its_spider_and_a_saved_effect_applies() {
    let (mut srv, _c) = boot();
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    srv.cmd(
        "summon minecraft:spider 4.5 201.0 4.5 {Passengers:[{id:\"minecraft:skeleton\",CanPickUpLoot:0b,\
         equipment:{mainhand:{id:\"minecraft:bow\",count:1}}}],\
         active_effects:[{id:\"minecraft:speed\",duration:-1,amplifier:0,ambient:0b,visible:1b,show_icon:1b}]}",
    );
    srv.tick_n(2);
    let spider = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:spider")
        .map(|e| e.eid)
        .expect("the summoned spider");
    let rider = |srv: &TestServer| srv.server.entity_of(spider).and_then(|s| s.passengers.first().copied());
    let skeleton = rider(&srv).expect("the saved skeleton is the spider's passenger");
    assert_eq!(
        srv.server.entity_of(skeleton).expect("skeleton").kind.type_name(),
        "minecraft:skeleton",
        "the passenger is the saved skeleton"
    );
    assert_eq!(srv.server.entity_of(skeleton).expect("skeleton").vehicle, Some(spider));

    // The rider pass keeps the link while the spider lives.
    srv.tick_n(40);
    assert_eq!(rider(&srv), Some(skeleton), "the rider stays mounted");
    assert_eq!(srv.server.entity_of(skeleton).expect("skeleton").vehicle, Some(spider));

    let EntData::Mob(m) = &srv.server.entity_of(spider).expect("spider").data else {
        panic!("not a mob")
    };
    assert!(
        m.living.effects.contains_key(&health::effect_id("minecraft:speed")),
        "the saved speed effect is active on the spider"
    );
}
