//! Creative discard for boats and minecarts (`VehicleEntity.hurtServer`,
//! `VehicleEntity`): a creative attacker removes the vehicle with
//! no item drop. A survival hit past 40 accumulated damage destroys it and
//! drops the item (`VehicleEntity`, `destroy`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::vehicle::{boat, minecart};
use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn summon(srv: &mut TestServer, cmd: &str) {
    let out = srv.cmd(cmd);
    assert!(out.contains("Summoned"), "{out}");
}

fn find_eid(srv: &TestServer, pred: impl Fn(&EntData) -> bool) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && pred(&e.data))
        .map(|e| e.eid)
        .expect("vehicle spawned")
}

/// Live item entities whose stack is `item`.
fn dropped(srv: &TestServer, item: &str) -> usize {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item == want))
        .count()
}

fn is_gone(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_none_or(|e| e.removed)
}

#[test]
fn creative_hit_discards_boat_without_dropping_it() {
    let mut srv = boot();
    summon(&mut srv, "summon minecraft:oak_boat 0.5 201.0 0.5 {}");
    srv.tick_n(2);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Boat(_)));
    let before = dropped(&srv, "minecraft:oak_boat");
    boat::hurt_boat(&mut srv.server, eid, 1.0, true);
    srv.tick_n(1);
    assert!(is_gone(&srv, eid), "creative hit discards the boat");
    assert_eq!(dropped(&srv, "minecraft:oak_boat"), before, "creative discard drops no boat item");
}

#[test]
fn survival_hit_past_forty_destroys_boat_and_drops_it() {
    let mut srv = boot();
    summon(&mut srv, "summon minecraft:oak_boat 0.5 201.0 0.5 {}");
    srv.tick_n(2);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Boat(_)));
    let before = dropped(&srv, "minecraft:oak_boat");
    // 5.0 damage * 10 = 50 accumulated, past the 40 threshold.
    boat::hurt_boat(&mut srv.server, eid, 5.0, false);
    srv.tick_n(1);
    assert!(is_gone(&srv, eid), "survival hit past 40 destroys the boat");
    assert_eq!(dropped(&srv, "minecraft:oak_boat"), before + 1, "survival destruction drops the boat item");
}

#[test]
fn creative_hit_discards_minecart_without_dropping_it() {
    let mut srv = boot();
    summon(&mut srv, "summon minecraft:minecart 0.5 201.0 0.5 {}");
    srv.tick_n(2);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Minecart(_)));
    let before = dropped(&srv, "minecraft:minecart");
    minecart::hurt_minecart(&mut srv.server, eid, 1.0, true, None);
    srv.tick_n(1);
    assert!(is_gone(&srv, eid), "creative hit discards the minecart");
    assert_eq!(dropped(&srv, "minecraft:minecart"), before, "creative discard drops no minecart item");
}

#[test]
fn survival_hit_past_forty_destroys_minecart_and_drops_it() {
    let mut srv = boot();
    summon(&mut srv, "summon minecraft:minecart 0.5 201.0 0.5 {}");
    srv.tick_n(2);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Minecart(_)));
    let before = dropped(&srv, "minecraft:minecart");
    minecart::hurt_minecart(&mut srv.server, eid, 5.0, false, None);
    srv.tick_n(1);
    assert!(is_gone(&srv, eid), "survival hit past 40 destroys the minecart");
    assert_eq!(dropped(&srv, "minecraft:minecart"), before + 1, "survival destruction drops the minecart item");
}
