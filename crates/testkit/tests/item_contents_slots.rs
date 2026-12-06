//! `/item … contents` (`ContentsSlotSource`): a `contents` slot source selects the
//! component slots of every stack its parent selects, and writes go through the component
//! (`ComponentSlotCollection`, `ContainerComponentManipulator`). The slot argument is
//! inline SNBT, as `SlotSourceArgument.parse` reads it.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ContentsCmd";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The component slots of the stack in `hotbar.<slot>`, as a `contents` slot source.
fn contents_of(component: &str, slot: &str) -> String {
    format!(
        r#"{{type:"contents",component:"{component}",slot_source:{{type:"slot_range",slots:"{slot}"}}}}"#
    )
}

#[test]
fn bundle_contents_replace_writes_into_the_bundle() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:bundle 1"));
    let slots = contents_of("minecraft:bundle_contents", "hotbar.0");
    srv.cmd(&format!("item replace entity {N} {slots} with minecraft:stone 3"));
    // The stone went into the bundle, not the hotbar slot beside it.
    let out = srv.cmd(&format!("execute if items entity {N} {slots} minecraft:stone"));
    assert!(out.contains("Test passed. Count: 3"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:bundle"));
    assert!(out.contains("Test passed"), "{out}");
}

#[test]
fn container_contents_replace_grows_the_component() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.1 with minecraft:chest 1"));
    let slots = contents_of("minecraft:container", "hotbar.1");
    srv.cmd(&format!("item replace entity {N} {slots} with minecraft:dirt 2"));
    let out = srv.cmd(&format!("execute if items entity {N} {slots} minecraft:dirt"));
    assert!(out.contains("Test passed. Count: 2"), "{out}");
}

#[test]
fn contents_of_an_empty_slot_selects_nothing() {
    let (mut srv, _c) = boot();
    let slots = contents_of("minecraft:bundle_contents", "hotbar.5");
    let out = srv.cmd(&format!("execute if items entity {N} {slots} minecraft:stone"));
    assert!(out.contains("Test failed"), "{out}");
}

/// `RangeSlotSource.provide` (`RangeSlotSource`) with the `/item` slot-source context
/// (`ItemCommands`): `this` is the command's entity (`THIS_ENTITY`), so the player's own
/// slots are selected whatever the target is; `attacker` is not in the context and selects nothing.
#[test]
fn slot_range_this_reads_the_command_entity_and_other_sources_are_empty() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:dirt 1"));
    srv.summon("minecraft:armor_stand", 0.5, 201.0, 2.5, "{}");

    let this = r#"{type:"slot_range",source:"this",slots:"hotbar.0"}"#;
    let replaced = srv.cmd(&format!("execute as @p run item replace entity @e[type=armor_stand,limit=1] {this} with minecraft:stone 1"));
    assert!(!replaced.contains("Unknown") && !replaced.contains("Expected"), "the this-source command parses: {replaced}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed"), "`this` selects the command entity's slot: {out} (replace said: {replaced})");

    let attacker = r#"{type:"slot_range",source:"attacker",slots:"hotbar.0"}"#;
    srv.cmd(&format!("execute as @p run item replace entity @e[type=armor_stand,limit=1] {attacker} with minecraft:gold_ingot 1"));
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed"), "`attacker` is empty in the command context, so nothing changed: {out}");
}
