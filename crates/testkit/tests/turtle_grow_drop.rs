//! `Turtle.ageBoundaryReached` (`Turtle`): a turtle that stops being a baby with the
//! `mob_drops` rule on drops a `gameplay/turtle_grow` gift, a turtle scute, through `spawnAtLocation`
//! (`Entity`) at its feet.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "TurtleGrow";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn turtle(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:turtle")
        .map(|e| e.eid)
        .expect("a turtle")
}

/// Make the turtle a baby one tick short of its adult age (`AgeableMob`'s counter, `-1`).
fn set_age(srv: &mut TestServer, eid: i32, age: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.age = age;
        }
    }
}

fn scutes(srv: &TestServer) -> Vec<(i32, f64, f64)> {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:turtle_scute" => {
                let p = srv.server.entity_of(eid)?.pos;
                Some((eid, p.x, p.z))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_baby_turtle_growing_up_drops_a_turtle_scute_at_its_feet() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:turtle 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let eid = turtle(&srv);
    c.sync(&mut srv, 2);
    set_age(&mut srv, eid, -1);

    // One tick: the age reaches 0, the baby/adult boundary (`AgeableMob.setAge`).
    srv.tick();
    let scutes = scutes(&srv);
    assert_eq!(scutes.len(), 1, "exactly one turtle scute from the grow-up gift: {scutes:?}");
    let (item, x, z) = scutes[0];
    assert!((x - 0.5).abs() < 1e-6 && (z - 2.5).abs() < 1e-6, "the scute lands at the turtle, no scatter: {x}, {z}");

    c.sync(&mut srv, 2);
    let add = c
        .all::<wp::AddEntity>()
        .into_iter()
        .find(|p| p.id == item)
        .expect("the client gets add_entity for the scute");
    assert!((add.x - 0.5).abs() < 1e-6 && (add.z - 2.5).abs() < 1e-6, "the client sees the scute at the turtle");
    assert!((add.y - 201.0).abs() <= 0.5, "the scute spawns at the turtle's feet: {}", add.y);
}

#[test]
fn a_baby_turtle_growing_up_drops_nothing_when_mob_drops_is_off() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule mob_drops false");
    srv.cmd("summon minecraft:turtle 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let eid = turtle(&srv);
    set_age(&mut srv, eid, -1);
    srv.tick();
    assert!(scutes(&srv).is_empty(), "Turtle.ageBoundaryReached is gated by MOB_DROPS (Turtle)");
}
