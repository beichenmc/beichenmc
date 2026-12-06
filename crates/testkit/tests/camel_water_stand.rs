//! `Camel.tick` (`Camel`): the dash clock runs every tick, and a sitting camel in water stands up instantly
//! without ending the tick. The port returned early from the water stand-up and dropped the tick's write-back, so the
//! dash cooldown was not counted down that tick.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::camel;
use beichen_testkit::TestServer;

fn camel_state(srv: &TestServer, eid: i32) -> (i32, i32) {
    match &srv.server.entity_of(eid).expect("camel").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Camel { dash_cooldown, dashing, .. } => (*dash_cooldown, i32::from(*dashing)),
            _ => panic!("not a camel"),
        },
        _ => panic!("not a mob"),
    }
}

#[test]
fn a_sitting_camel_in_water_stands_up_and_keeps_its_dash_clock() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("summon minecraft:camel 2.5 201.0 2.5 {NoAI:1b}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:camel")
        .map(|e| e.eid)
        .expect("camel");
    srv.tick_n(40);
    assert!(camel::sit_down(&mut srv.server, eid), "the camel sits on land");
    srv.cmd("setblock 2 201 2 minecraft:water");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("camel").data {
        if let MobVariant::Camel { dash_cooldown, .. } = &mut m.variant {
            *dash_cooldown = 30;
        }
    }
    srv.tick();
    let (cooldown, _) = camel_state(&srv, eid);
    assert_eq!(cooldown, 29, "the dash clock counts down on the tick the camel stands up in water (Camel)");
}
