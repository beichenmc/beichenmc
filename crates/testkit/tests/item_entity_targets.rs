//! `/item replace entity` and `… from entity` reach mobs as well as players
//! (`ItemCommands`, `EntityArgument.getEntities`), and `execute if items`
//! reads the same equipment slots back (`ExecuteCommand`).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ClearCmd";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn item_replace_entity_writes_a_mobs_equipment_and_if_items_reads_it_back() {
    let (mut srv, _c) = boot();
    // The selector is scoped by a tag, not just the type: the world copy
    // spawns its own cave monsters, and a bare `@e[type=zombie]` would write
    // the sword onto every bystander too (`Count: 2` when one had spawned).
    srv.cmd("summon zombie 2 201 2 {PersistenceRequired:1b,Tags:[\"cmd\"]}");
    let out = srv.cmd("item replace entity @e[type=zombie,tag=cmd] weapon.mainhand with minecraft:iron_sword 1");
    assert!(!out.contains("No entity"), "{out}");
    let out = srv.cmd("execute if items entity @e[type=zombie,tag=cmd] weapon.mainhand minecraft:iron_sword");
    assert!(out.contains("Test passed. Count: 1"), "{out}");

    srv.cmd("item replace entity @e[type=zombie,tag=cmd] armor.head with minecraft:iron_helmet 1");
    let out = srv.cmd("execute if items entity @e[type=zombie,tag=cmd] armor.* minecraft:iron_helmet");
    assert!(out.contains("Test passed. Count: 1"), "{out}");
}

#[test]
fn item_replace_entity_from_a_mob_copies_its_held_item() {
    let (mut srv, _c) = boot();
    srv.cmd("summon zombie 2 201 2 {PersistenceRequired:1b,Tags:[\"cmd\"]}");
    srv.cmd("item replace entity @e[type=zombie,tag=cmd] weapon.mainhand with minecraft:iron_sword 1");
    let out = srv.cmd(&format!("item replace entity {N} hotbar.0 from entity @e[type=zombie,tag=cmd] weapon.mainhand"));
    assert!(!out.contains("error"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:iron_sword"));
    assert!(out.contains("Test passed. Count: 1"), "{out}");
}

#[test]
fn item_replace_entity_with_no_matching_target_reports_no_entity() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("item replace entity @e[type=pig] weapon.mainhand with minecraft:stone 1");
    assert!(out.contains("No entity was found"), "{out}");
}
