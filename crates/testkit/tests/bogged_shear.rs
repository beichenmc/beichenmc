//! `Bogged.mobInteract` (`Bogged`): shears in hand on a bogged that is ready (`readyForShearing` =
//! `!isSheared()`) shear it: the `BOGGED_SHEAR` mushrooms drop, the sheared flag is set, and the
//! `SHEAR` game event fires with the player as source. A sheared bogged, or any other item, passes.
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "BoggedShearT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn bogged(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:bogged")
        .map(|e| e.eid)
        .expect("a bogged")
}

fn sheared(srv: &TestServer, eid: i32) -> bool {
    match &srv.server.entity_of(eid).expect("bogged").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Bogged { sheared } => *sheared,
            _ => panic!("not a bogged"),
        },
        _ => panic!("bogged is not a mob"),
    }
}

/// Total items on the ground. Counts stacks, not entities: two drops of one stack merge into one entity.
fn item_count(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.count),
            _ => None,
        })
        .sum()
}

#[test]
fn shears_in_hand_shear_a_ready_bogged() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:bogged 1.5 201.0 0.5 {NoAI:1b}");
    let eid = bogged(&srv);
    c.sync(&mut srv, 2);

    srv.give(N, "shears", 1);
    c.until(&mut srv, "shears in inventory", 3000, |c| c.inv_slot("shears").is_some());
    c.set_held(&mut srv, 0);
    let before = item_count(&srv);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 4);

    assert!(sheared(&srv, eid), "Bogged.shear sets the sheared flag");
    assert!(item_count(&srv) > before, "the BOGGED_SHEAR loot drops");
}

#[test]
fn a_sheared_bogged_passes_the_shears() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:bogged 1.5 201.0 0.5 {NoAI:1b}");
    let eid = bogged(&srv);
    c.sync(&mut srv, 2);

    srv.give(N, "shears", 1);
    c.until(&mut srv, "shears in inventory", 3000, |c| c.inv_slot("shears").is_some());
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 4);
    assert!(sheared(&srv, eid));

    // Step back so the player does not pick up the first drop (pickup would change the total).
    srv.tp(N, -2.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    let after_first = item_count(&srv);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 4);
    assert_eq!(item_count(&srv), after_first, "readyForShearing is false: no second drop");
}

#[test]
fn a_bogged_is_not_sheared_by_another_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:bogged 1.5 201.0 0.5 {NoAI:1b}");
    let eid = bogged(&srv);
    c.sync(&mut srv, 2);

    srv.give(N, "stick", 1);
    c.until(&mut srv, "stick in inventory", 3000, |c| c.inv_slot("stick").is_some());
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 4);
    assert!(!sheared(&srv, eid), "only shears shear a bogged");
}
