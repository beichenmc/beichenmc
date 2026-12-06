//! `Fox.aiStep`'s mouth block (`Fox`): a fox holding food in its main hand eats it once `ticksSinceEaten`
//! passes 600 (one item is used up and the counter resets). `canEat` (`Fox`) needs consumable food, no
//! target, the ground under the fox and the fox awake.

use beichen_player::entity::living::{MobVariant, SLOT_MAINHAND};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_protocol::item::ItemStack;

const N: &str = "FoxEat";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    // The player stands far from the fox, so the fox has no reason to target anyone.
    srv.tp(N, -14.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn fox_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:fox")
        .map(|e| e.eid)
        .expect("a fox")
}

/// The fox's main-hand stack as `(item name, count)`.
fn mouth_of(srv: &TestServer, eid: i32) -> (String, i32) {
    match &srv.server.entity_of(eid).expect("fox").data {
        EntData::Mob(m) => {
            let s = &m.living.equipment[SLOT_MAINHAND];
            (s.item.name().to_string(), s.count)
        }
        _ => panic!("fox is not a mob"),
    }
}

fn ticks_since_eaten(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("fox").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Fox { ticks_since_eaten, .. } => ticks_since_eaten,
            _ => -1,
        },
        _ => -1,
    }
}

#[test]
fn a_fox_eats_the_berry_in_its_mouth_after_six_hundred_ticks() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:fox 8.5 201.0 0.5 {}");
    srv.tick_n(2);
    let fox = fox_eid(&srv);
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == fox).map(|e| &mut e.data) {
        m.living.equipment[SLOT_MAINHAND] = ItemStack {
            item: Item::from_name("minecraft:sweet_berries").expect("sweet berries"),
            count: 1,
            patch: Default::default(),
        };
    }
    assert_eq!(mouth_of(&srv, fox).1, 1, "the berry is in the fox's mouth");
    // The counter runs from the spawn, 2 ticks before the berry: 582 ticks in is still no meal.
    srv.tick_n(580);
    assert_eq!(mouth_of(&srv, fox).1, 1, "no meal before the counter passes 600 (Fox)");
    srv.tick_n(30);
    assert_eq!(mouth_of(&srv, fox).1, 0, "past 600 ticks the fox finishes the berry (Fox)");
    assert!(
        ticks_since_eaten(&srv, fox) < 600,
        "the meal reset ticksSinceEaten (Fox); it counts up again from 0: {}",
        ticks_since_eaten(&srv, fox)
    );
}
