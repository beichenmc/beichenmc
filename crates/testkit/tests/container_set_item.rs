//! Slot writes and reads on the block-entity containers, against the side effects vanilla runs in
//! `setItem`/`getItem`:
//! - `CrafterBlockEntity.setItem` (`CrafterBlockEntity`) enables a disabled slot it is given.
//! - `RandomizableContainerBlockEntity.setItem`/`getItem` roll a pending loot table before the
//!   slot is written or read (`unpackLootTable(null)`), so the loot lands in the empty slots and the table
//!   is consumed. `DispenserBlockEntity.getRandomSlot` rolls it too.
//! These tests read the block entity NBT the way the client's view is built from it.

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

const LOOT: &str = "minecraft:chests/simple_dungeon";

/// Give a container a pending loot table, the state a dungeon chest has before anyone opens it.
fn pending_loot(srv: &mut TestServer, pos: &str) {
    srv.cmd(&format!("data merge block {pos} {{LootTable:\"{LOOT}\",LootTableSeed:1L}}"));
}

fn has_pending_loot(srv: &mut TestServer, pos: &str) -> bool {
    srv.cmd(&format!("data get block {pos} LootTable")).contains(LOOT)
}

#[test]
fn item_replace_into_disabled_crafter_slot_enables_it() {
    let mut srv = boot();
    srv.cmd("setblock 2 201 0 minecraft:crafter[orientation=north_up,triggered=false]");
    srv.cmd("data merge block 2 201 0 {disabled_slots:[I;0]}");
    assert!(srv.cmd("data get block 2 201 0 disabled_slots").contains("[I; 0]"), "slot 0 starts disabled");
    srv.cmd("item replace block 2 201 0 container.0 with minecraft:stone 1");
    let disabled = srv.cmd("data get block 2 201 0 disabled_slots");
    assert!(!disabled.contains("0]"), "setItem on a disabled slot enables it (CrafterBlockEntity): {disabled}");
    assert!(srv.cmd("data get block 2 201 0 Items").contains("minecraft:stone"), "the stack is in the slot");
}

#[test]
fn item_replace_rolls_pending_loot_before_the_slot_is_written() {
    let mut srv = boot();
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    pending_loot(&mut srv, "2 201 0");
    assert!(has_pending_loot(&mut srv, "2 201 0"));
    srv.cmd("item replace block 2 201 0 container.0 with minecraft:stone 1");
    assert!(!has_pending_loot(&mut srv, "2 201 0"), "the table is consumed by setItem's unpackLootTable(null)");
    let items = srv.cmd("data get block 2 201 0 Items");
    assert!(items.contains("minecraft:stone"), "the written stack survives the roll: {items}");
    assert!(items.matches("Slot:").count() >= 2, "the loot rolled into the empty slots: {items}");
}

#[test]
fn hopper_insert_rolls_pending_loot_before_the_slot_is_written() {
    let mut srv = boot();
    // Source chest above a hopper, which points down into a pending-loot chest.
    srv.cmd("setblock 2 203 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd("item replace block 2 203 0 container.0 with minecraft:stone 4");
    srv.cmd("setblock 2 202 0 minecraft:hopper[facing=down]");
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    pending_loot(&mut srv, "2 201 0");
    srv.tick_n(40);
    assert!(!has_pending_loot(&mut srv, "2 201 0"), "the hopper's insert rolled the target's table first");
    assert!(srv.cmd("data get block 2 201 0 Items").contains("minecraft:stone"), "the hopper delivered");
}

#[test]
fn hopper_pull_rolls_pending_loot_before_it_reads_the_chest() {
    let mut srv = boot();
    srv.cmd("setblock 2 203 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    pending_loot(&mut srv, "2 203 0");
    // A hopper below the chest pulls from it (getContainerAt above), so the read rolls the table.
    srv.cmd("setblock 2 202 0 minecraft:hopper[facing=down]");
    srv.tick_n(40);
    assert!(!has_pending_loot(&mut srv, "2 203 0"), "the hopper's pull read the chest through getItem, which rolls the table");
}

#[test]
fn dispenser_redstone_trigger_rolls_pending_loot_first() {
    let mut srv = boot();
    srv.cmd("setblock 2 201 0 minecraft:dispenser[facing=north,triggered=false]");
    pending_loot(&mut srv, "2 201 0");
    // Power the dispenser from above: its dispenseFrom reads the slots through getRandomSlot.
    srv.cmd("setblock 2 202 0 minecraft:redstone_block");
    srv.tick_n(20);
    assert!(!has_pending_loot(&mut srv, "2 201 0"), "getRandomSlot rolls the pending table before choosing a slot");
}
