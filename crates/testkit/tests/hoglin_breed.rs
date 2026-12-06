//! `Hoglin.mobInteract` → `Animal.mobInteract` (`Hoglin`, `Animal`): the hoglin food tag
//! (`#minecraft:hoglin_food`, crimson fungus) puts an adult hoglin in love, and a fed pair breeds a baby hoglin
//! (`Hoglin.getBreedOffspring`, `Hoglin`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "HogBreed";

fn in_love(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.in_love > 0))
}

#[test]
fn crimson_fungus_puts_hoglins_in_love_and_they_breed() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // Creative: the hoglins do not hunt the player while the pair breeds.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 8);

    let a = srv.summon_plain("minecraft:hoglin", 3.5, 201.0, 0.5);
    let b = srv.summon_plain("minecraft:hoglin", 5.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    srv.give(N, "crimson_fungus", 2);
    c.hold(&mut srv, "crimson_fungus");
    c.sync(&mut srv, 2);

    c.interact_entity(&mut srv, a, 0);
    assert!(in_love(&srv, a), "a hoglin fed crimson fungus must be in love");
    c.interact_entity(&mut srv, b, 0);
    assert!(in_love(&srv, b), "the second hoglin must be in love after the crimson fungus");

    srv.tick_until("a baby hoglin exists", 400, |s| {
        s.overworld().entities.iter().any(|e| match &e.data {
            EntData::Mob(m) => m.type_name() == "minecraft:hoglin" && !m.living.dead && m.age < 0,
            _ => false,
        })
    });
}
