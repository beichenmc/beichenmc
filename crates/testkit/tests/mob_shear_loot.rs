//! Shearing a mooshroom rolls `minecraft:shearing/mooshroom` (`MushroomCow`): the `mooshroom/variant` dispatch
//! of `shearing/mooshroom.json` picks five red or brown mushrooms, and each one spawns as its own one-count item
//! (`MushroomCow`). The shears in hand are the table's TOOL (`LivingEntity`).

use beichen_server::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ShearLootProbe";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The item stacks on the ground, as `(item name, count)`.
fn ground_items(srv: &TestServer) -> Vec<(String, i32)> {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } => Some((stack.item.name().to_string(), stack.count)),
            _ => None,
        })
        .collect()
}

fn count_of(items: &[(String, i32)], name: &str) -> i32 {
    items.iter().filter(|(n, _)| n == name).map(|(_, c)| c).sum()
}

/// Summons one adult mooshroom with `nbt`, holds shears and right-clicks it, the way a player shears it. The mooshroom
/// stands 2.7 blocks away, inside the 3-block interaction range but outside the player's pickup box: the drops are
/// bare `ItemEntity`s with no pickup delay, so a player next to the mooshroom picks them up at once.
fn shear_summoned_mooshroom(srv: &mut TestServer, c: &mut FakeClient, nbt: &str) {
    srv.cmd(&format!("summon minecraft:mooshroom 3.2 201 0.5 {nbt}"));
    srv.tick_n(2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:mooshroom")
        .map(|e| e.eid)
        .expect("the mooshroom spawned");
    c.sync(srv, 2);
    srv.give(N, "shears", 1);
    c.hold(srv, "shears");
    c.sync(srv, 2);
    c.interact_entity(srv, eid, 0);
    c.sync(srv, 4);
}

#[test]
fn a_red_mooshroom_shears_five_red_mushrooms_from_its_table() {
    let (mut srv, mut c) = boot();
    shear_summoned_mooshroom(&mut srv, &mut c, r#"{NoAI:1b,Type:"red"}"#);
    let items = ground_items(&srv);
    assert_eq!(count_of(&items, "minecraft:red_mushroom"), 5, "five red mushrooms: {items:?}");
    assert_eq!(count_of(&items, "minecraft:brown_mushroom"), 0, "no brown mushroom: {items:?}");
}

#[test]
fn a_brown_mooshroom_shears_five_brown_mushrooms_from_its_table() {
    let (mut srv, mut c) = boot();
    shear_summoned_mooshroom(&mut srv, &mut c, r#"{NoAI:1b,Type:"brown"}"#);
    let items = ground_items(&srv);
    assert_eq!(count_of(&items, "minecraft:brown_mushroom"), 5, "five brown mushrooms: {items:?}");
    assert_eq!(count_of(&items, "minecraft:red_mushroom"), 0, "no red mushroom: {items:?}");
}
