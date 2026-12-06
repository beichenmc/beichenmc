//! A click whose menu is no longer valid must be refused BEFORE the click engine runs.
//!
//! Vanilla `ServerGamePacketListenerImpl.handleContainerClick` checks
//! `containerMenu.stillValid(player)` before `containerMenu.clicked(...)` and only logs
//! for an invalid menu (`ServerGamePacketListenerImpl`, 26.3); CraftBukkit
//! moves that same check into the outer `if` that guards the whole body, so the
//! `InventoryClickEvent` is never fired for an invalid menu either
//! (`paper-server/patches/sources/network
//! ServerGamePacketListenerImpl`, `handleContainerClick`: the outer condition is
//! `containerId == packet.containerId() && this.player.containerMenu.stillValid(this.player)`,
//! and the `CraftBukkit start - Call InventoryClickEvent` block sits inside its `else`).
//! The menu itself is closed by the next `ServerPlayer.tick`/`doTick` `containerMenu.stillValid` →
//! `closeContainer` (`ServerPlayer`).
//!
//! The port's chest slots are a menu copy written back to the block entity per click
//! (`containers::flush_chest`). A click applied after the chest block is gone would move
//! the stack into `menu.locals`, and the write-back would find no block entity
//! (`menus.rs` `flush_chest`: `chunk_mut` / `block_entities.find` `continue`): the stack
//! vanishes.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "InvalidClickBot";
const CHEST: BlockPos = BlockPos::new(3, 201, 3);

/// A chest is open in front of the bot with `iron_ingot` in its inventory.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 3 201 3 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.tick_n(2);
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 3.5, 201.0, 1.5);
    srv.give(N, "iron_ingot", 3);
    c.sync(&mut srv, 4);
    c.place(&mut srv, CHEST, 1);
    c.until(&mut srv, "the chest window", 200, |c| {
        c.open_id != 0 && c.open_items.len() == 63
    });
    (srv, c)
}

/// The wire slot of the open chest window that holds `item`.
fn open_slot_of(c: &FakeClient, item: &str) -> i16 {
    (0..c.open_items.len())
        .find(|&i| c.open_slot_name(i) == Some(item))
        .unwrap_or_else(|| panic!("{} is not in the open window", item)) as i16
}

/// The iron the chest's block entity at [`CHEST`] holds, across its 27 slots.
fn chest_iron(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(CHEST)
        .map(|be| beichen_world::items_nbt::items_from_be(be, 27))
        .unwrap_or_default()
        .iter()
        .filter(|s| !s.is_empty() && s.item.name() == "minecraft:iron_ingot")
        .map(|s| s.count)
        .sum()
}

/// The menu's own chest slots (`locals[0..27]`), whether or not they ever reached a block entity.
fn menu_chest_named(srv: &TestServer) -> Option<i32> {
    srv.player(N).open_menu.as_ref().map(|m| {
        m.locals
            .iter()
            .take(27)
            .filter_map(|s| s.0.as_ref())
            .filter(|st| !st.is_empty() && st.item.name() == "minecraft:iron_ingot")
            .map(|st| st.count)
            .sum::<i32>()
    })
}

/// Break the chest with a click already in flight: the block is gone when the packet
/// arrives, but the menu is still the open one (the tick that would close it has not
/// run yet). Vanilla refuses; the item must stay in the player's inventory.
#[test]
fn a_click_after_the_chest_block_is_gone_moves_no_items() {
    let (mut srv, mut c) = boot();
    assert_eq!(
        srv.count_item(N, "iron_ingot"),
        3,
        "seeded: 3 iron in the inventory"
    );
    // The iron sits in the open window's player section, not in a chest slot.
    assert_eq!(
        menu_chest_named(&srv),
        Some(0),
        "the chest slots start empty"
    );

    // The chest block is gone, and the menu is still open server-side: this is the
    // same-tick window before `close_if_invalid` (`ServerPlayer.tick`).
    srv.cmd("setblock 3 201 3 minecraft:air");
    assert!(
        srv.player(N).open_menu.is_some(),
        "the menu is still open server-side after the block goes away"
    );

    // One packet that would move the iron: shift-click it from the player section
    // into the chest's empty slots (`QUICK_MOVE`).
    let iron = open_slot_of(&c, "minecraft:iron_ingot");
    c.shift_click_open(&mut srv, iron);

    assert_eq!(
        menu_chest_named(&srv),
        None,
        "the refused click left no item in the menu's chest slots"
    );
    assert_eq!(
        srv.count_item(N, "iron_ingot"),
        3,
        "the refused click moved nothing: the iron stays in the player's inventory"
    );
    assert!(
        srv.player(N).open_menu.is_none(),
        "the same tick's stillValid check then closes the invalid menu"
    );
    c.sync(&mut srv, 4);
    assert_eq!(
        c.inv_count("iron_ingot"),
        3,
        "the client mirror holds the iron after the close"
    );
}

/// Sanity: with the chest still there, the same shift-click moves the iron into the
/// chest (so the refusal above is the validity gate, not a broken click harness).
#[test]
fn the_same_click_moves_the_item_while_the_chest_is_there() {
    let (mut srv, mut c) = boot();
    let iron = open_slot_of(&c, "minecraft:iron_ingot");
    c.shift_click_open(&mut srv, iron);
    assert_eq!(
        srv.count_item(N, "iron_ingot"),
        0,
        "the iron left the player's inventory"
    );
    assert_eq!(
        chest_iron(&srv),
        3,
        "the iron is in the chest's block entity"
    );
    assert_eq!(
        menu_chest_named(&srv),
        Some(3),
        "and in the open menu's chest slots"
    );
}
