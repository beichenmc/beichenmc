//! `NameTagItem` (`NameTagItem`) — the held-item rename: a
//! `custom_name` component on the tag renames the clicked living target
//! and makes a `Mob` persistent (`setPersistenceRequired`), costing one
//! tag. A tag with no `custom_name` PASSes (`customName == null`)
//! and a second rename of the same target works the same way.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::Text;

const N: &str = "TagBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn eids(srv: &TestServer) -> Vec<i32> {
    srv.server.overworld().entities.iter().map(|e| e.eid).collect()
}

fn find_new(srv: &TestServer, before: &[i32], type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("no {type_name} spawned"))
}

/// Give `count` name tags and stamp `custom_name` on every given stack.
fn give_named_tag(srv: &mut TestServer, count: i32, custom: Option<&str>) {
    srv.give(N, "name_tag", count);
    let p = srv.player_mut(N);
    for slot in 0..p.inventory.slots.len() {
        let Some(s) = p.inventory.slots[slot].0.as_mut() else { continue };
        if s.item.name() == "minecraft:name_tag" {
            if let Some(name) = custom {
                s.patch.custom_name(Text::literal(name));
            }
        }
    }
}

fn custom_name(srv: &TestServer, eid: i32) -> Option<String> {
    srv.server.entity_of(eid)?.custom_name.as_ref().map(|t| t.to_plain())
}

fn persistence_required(srv: &TestServer, eid: i32) -> bool {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => m.persistence_required,
        _ => panic!("not a mob"),
    }
}

/// A named tag renames the mob, persists it and is consumed; a nameless
/// tag does nothing.
#[test]
fn name_tag_renames_a_mob_and_persists_it() {
    let (mut srv, mut c) = boot();
    let before = eids(&srv);
    // A cow: passive, no daylight burn, its `mobInteract` PASSes a name
    // tag through to the `ItemStack.interactLivingEntity` fallback
    // (`Player.interactOn`).
    srv.cmd("summon minecraft:cow 1.5 201 1.5 {}");
    srv.tick_n(2);
    let cow = find_new(&srv, &before, "minecraft:cow");

    // Named tag: rename + `setPersistenceRequired` + one tag consumed
    // (`NameTagItem`).
    give_named_tag(&mut srv, 1, Some("Bob"));
    c.hold(&mut srv, "name_tag");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, cow, 0);
    c.sync(&mut srv, 4);
    assert_eq!(custom_name(&srv, cow).as_deref(), Some("Bob"), "mob renamed");
    assert!(persistence_required(&srv, cow), "mob is persistent");
    assert_eq!(srv.count_item(N, "name_tag"), 0, "one tag consumed");

    // A tag with no `custom_name` PASSes — nothing changes, nothing is
    // spent (`NameTagItem`).
    give_named_tag(&mut srv, 1, None);
    c.hold(&mut srv, "name_tag");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, cow, 0);
    c.sync(&mut srv, 4);
    assert_eq!(custom_name(&srv, cow).as_deref(), Some("Bob"), "name unchanged");
    assert_eq!(srv.count_item(N, "name_tag"), 1, "plain tag consumed nothing");
}

/// `Mob.interact` runs `checkAndHandleImportantInteractions` (name tag, spawn egg) before the type's `mobInteract`
/// (`Mob`): a named tag renames a villager (whose `mobInteract` would open the trade menu) and a
/// wandering trader, and is consumed.
#[test]
fn name_tag_renames_a_villager_and_a_wandering_trader() {
    let (mut srv, mut c) = boot();
    for kind in ["minecraft:villager", "minecraft:wandering_trader"] {
        let before = eids(&srv);
        srv.cmd(&format!("summon {kind} 1.5 201 1.5 {{}}"));
        srv.tick_n(2);
        let target = find_new(&srv, &before, kind);
        give_named_tag(&mut srv, 1, Some("Trader Joe"));
        c.hold(&mut srv, "name_tag");
        c.sync(&mut srv, 2);
        c.interact_entity(&mut srv, target, 0);
        c.sync(&mut srv, 4);
        assert_eq!(custom_name(&srv, target).as_deref(), Some("Trader Joe"), "{kind} renamed by a named tag");
        assert!(persistence_required(&srv, target), "{kind} is persistent");
        assert_eq!(srv.count_item(N, "name_tag"), 0, "{kind}: one tag consumed");
    }
}
