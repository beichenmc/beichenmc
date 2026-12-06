//! `Fox.FoxBreedGoal.start` (`Fox`): `clearStates()` on the animal and on its partner before the breeding
//! walk, so a sitting parent stands up when it starts breeding.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "FoxBreedBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // Creative: a survival player is avoided (`Fox`), which would send the foxes away before they are fed.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd(&format!("clear {N}"));
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 1000");
    (srv, c)
}

fn sitting(srv: &TestServer, eid: i32) -> bool {
    let e = srv.server.entity_of(eid).expect("fox");
    let EntData::Mob(m) = &e.data else { panic!("mob") };
    let MobVariant::Fox { sitting, .. } = m.variant else { panic!("fox") };
    sitting
}

/// Two sitting adults, fed sweet berries, breed; the baby appears and neither parent is still sitting.
#[test]
fn breeding_foxes_stand_up_when_they_start_to_breed() {
    let (mut srv, mut c) = boot();
    let a = srv.summon_eid("minecraft:fox", 2.5, 201.0, 0.5, "{Sitting:1b}");
    let b = srv.summon_eid("minecraft:fox", -1.5, 201.0, 0.5, "{Sitting:1b}");
    c.sync(&mut srv, 4);
    assert!(sitting(&srv, a) && sitting(&srv, b), "both foxes start sitting");
    srv.give(N, "sweet_berries", 2);
    c.hold(&mut srv, "sweet_berries");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, a, 0);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, b, 0);
    c.sync(&mut srv, 2);
    let in_love = |srv: &TestServer, eid: i32| {
        let e = srv.server.entity_of(eid).expect("fox");
        matches!(&e.data, EntData::Mob(m) if m.in_love > 0)
    };
    let state = |srv: &TestServer, eid: i32| {
        let e = srv.server.entity_of(eid).expect("fox");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        let MobVariant::Fox { sitting, .. } = m.variant else { panic!("fox") };
        let p = e.pos;
        format!("eid={eid} pos=({:.2},{:.2},{:.2}) in_love={} age={} sitting={sitting}", p.x, p.y, p.z, m.in_love, m.age)
    };
    let held = srv.server.players.players.get(&srv.eid(N)).map(|p| {
        let flat = 36 + p.inventory.selected as usize;
        p.inventory.slots[flat].0.as_ref().map(|s| format!("{}x{}", s.item.name(), s.count))
    });
    assert!(in_love(&srv, a) && in_love(&srv, b), "a: {} | b: {} | held {held:?}", state(&srv, a), state(&srv, b));
    srv.tick_until("a baby fox exists", 1200, |s| {
        s.overworld().entities.iter().any(|e| {
            !e.removed && matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:fox" && m.age < 0)
        })
    });
    assert!(!sitting(&srv, a), "the animal's clearStates ends its sitting");
    assert!(!sitting(&srv, b), "the partner's clearStates ends its sitting");
}
