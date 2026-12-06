//! `FoodOnAStickItem.use` (`FoodOnAStickItem`) charges the rod `consumeItemDamage` on a
//! successful boost: 7 for the carrot on a stick (`Items`), 1 for the warped fungus on a
//! stick (`Items`). A boost that `ItemBasedSteering.boost()` refuses (already boosting)
//! charges nothing. A pig is steered only while saddled: `Pig.getControllingPassenger`
//! (`Pig`) and the mount branch (`Pig`) both need `isSaddled()`.

use beichen_server::gameplay::mobs::steer;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::DataComponent;

const N: &str = "PigSteerT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 1.5);
    (srv, c)
}

/// The live eid of the (only) entity of `kind`.
fn mob_of(srv: &TestServer, kind: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {kind}"))
}

/// `damage` component of the test player's held stack (0 when undamaged).
fn held_damage(srv: &TestServer) -> i32 {
    let p = srv.player(N);
    let stack = p.inventory.slots[36 + p.inventory.selected as usize].0.as_ref();
    match stack.and_then(|s| s.patch.get_named("damage")) {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

/// Mounts a saddled `kind` (NoAI, so only the rider steers it) and gives the player the rod.
fn saddled_mount_with_rod(srv: &mut TestServer, c: &mut FakeClient, kind: &str, rod: &str) -> i32 {
    let out = srv.cmd(&format!(
        "summon minecraft:{kind} 0.5 201.0 0.5 {{NoAI:1b,equipment:{{saddle:{{id:\"minecraft:saddle\",count:1}}}}}}"
    ));
    assert!(out.contains("Summoned"), "{out}");
    let mount = mob_of(srv, &format!("minecraft:{kind}"));
    c.sync(srv, 2);
    c.interact_entity(srv, mount, 0);
    assert_eq!(srv.player(N).vehicle, Some(mount), "the player rides the {kind}");
    srv.give(N, rod, 1);
    c.sync(srv, 4);
    c.hold(srv, rod);
    c.sync(srv, 2);
    mount
}

#[test]
fn carrot_stick_loses_seven_durability_per_boost() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 6);
    let pig = saddled_mount_with_rod(&mut srv, &mut c, "pig", "carrot_on_a_stick");
    assert_eq!(held_damage(&srv), 0, "a new carrot on a stick is undamaged");

    // The first boost engages the steering and charges `consumeItemDamage` = 7.
    c.use_item(&mut srv, 0);
    let (_, _, boosting) = steer::boost_state(&srv.server, pig).expect("pig steering state");
    assert!(boosting, "the rod boosts the pig");
    assert_eq!(held_damage(&srv), 7, "the carrot stick takes 7 damage per boost (Items)");

    // While boosting, `ItemBasedSteering.boost()` returns false: no second charge.
    c.use_item(&mut srv, 0);
    assert_eq!(held_damage(&srv), 7, "a refused boost charges nothing");
}

#[test]
fn warped_fungus_stick_loses_one_durability_per_boost() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 6);
    let strider = saddled_mount_with_rod(&mut srv, &mut c, "strider", "warped_fungus_on_a_stick");

    c.use_item(&mut srv, 0);
    let (_, _, boosting) = steer::boost_state(&srv.server, strider).expect("strider steering state");
    assert!(boosting, "the rod boosts the strider");
    assert_eq!(held_damage(&srv), 1, "the warped fungus stick takes 1 damage per boost (Items)");
}

#[test]
fn a_pig_without_a_saddle_cannot_be_steered_with_the_rod() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 6);
    // No saddle: `Pig.mobInteract` (`Pig`) does not mount it.
    srv.cmd("summon minecraft:pig 0.5 201.0 0.5 {NoAI:1b}");
    let pig = mob_of(&srv, "minecraft:pig");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, pig, 0);
    assert_eq!(srv.player(N).vehicle, None, "an unsaddled pig takes no rider");

    srv.give(N, "carrot_on_a_stick", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "carrot_on_a_stick");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    let (_, _, boosting) = steer::boost_state(&srv.server, pig).expect("pig steering state");
    assert!(!boosting, "no rider, so no boost");
    assert_eq!(held_damage(&srv), 0, "no boost, no durability use");
}

/// `FoodOnAStickItem.use` → `hurtAndConvertOnBreak` → `hurtAndBreak` skips a stack that is not `isDamageableItem`
/// (`ItemStack`): an unbreakable carrot on a stick takes no damage and never converts, yet still boosts.
#[test]
fn an_unbreakable_carrot_stick_takes_no_wear() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 6);
    let pig = saddled_mount_with_rod(&mut srv, &mut c, "pig", "carrot_on_a_stick");
    {
        let eid = srv.eid(N);
        let p = srv.server.players.players.get_mut(&eid).expect("player");
        let flat = 36 + p.inventory.selected as usize;
        let stack = p.inventory.slots[flat].0.as_mut().expect("rod");
        let max = beichen_menu::max_damage(stack);
        stack.patch.set_named("unbreakable", DataComponent::Unit);
        // One boost from converting: a breakable rod at this damage would turn into a fishing rod.
        stack.patch.set_named("damage", DataComponent::Int(max - 1));
    }
    let before = held_damage(&srv);
    c.use_item(&mut srv, 0);
    let (_, _, boosting) = steer::boost_state(&srv.server, pig).expect("pig steering state");
    assert!(boosting, "the unbreakable rod still boosts the pig");
    assert_eq!(held_damage(&srv), before, "an unbreakable carrot on a stick takes no damage");
    let p = srv.player(N);
    let held = p.inventory.slots[36 + p.inventory.selected as usize].0.as_ref().expect("rod");
    assert_eq!(held.item.name(), "minecraft:carrot_on_a_stick", "it does not convert to a fishing rod");
}
