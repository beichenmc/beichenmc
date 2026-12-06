//! `/summon minecraft:item` reports the summoned entity's display name.
//!
//! Vanilla: `SummonCommand` replies `commands.summon.success` with `entity.getDisplayName()`
//! (`SummonCommand`). `ItemEntity.getName` returns the entity's custom name, else
//! `getItem().getItemName()` (`ItemEntity`), so an item reads as its stack's name,
//! "Stone", not the entity type's "Item".

use beichen_testkit::TestServer;

#[test]
fn summoned_item_reports_its_stack_name() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let out = srv.cmd(r#"summon minecraft:item 1.5 201 1.5 {Item:{id:"minecraft:stone",count:1}}"#);
    assert_eq!(out, "Summoned new Stone", "the item's name, as ItemEntity.getName gives it");
}

#[test]
fn summoned_bare_item_still_reports_a_name() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let out = srv.cmd("summon minecraft:item 1.5 201 1.5");
    // A bare item has no stack, so vanilla's entity name is the type name.
    assert!(out.starts_with("Summoned new "), "reply: {out}");
}
