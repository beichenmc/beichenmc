//! CartographyTableMenu over the wire: the paper zoom-out, the glass-pane lock, the
//! map copy and the shift-click take, each with the map store as the oracle.
//! Vanilla refs: `CartographyTableMenu.setupResultSlot` (CartographyTableMenu),
//! `resultSlot.onTake` → `onCraftedBy` (CartographyTableMenu),
//! `quickMoveStack` (CartographyTableMenu),
//! `MapItem.onCraftedPostProcess` / `scaleMap` / `lockMap` (MapItem).
//!
//! Timing: the menu reads the server's map store and the client mirror is awaited with
//! `until` (tick-bounded), never a fixed sleep.

use beichen_server::gameplay::maps;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "CartA";
/// Cartography table at (1, 201, 0); the player stands beside it on the stone floor.
const TABLE: BlockPos = BlockPos::new(1, 201, 0);

/// Menu wire index of a flat inventory slot (locals 0..2, then `add_player_slots`
/// maps flat 9..44 → menu 3..38 → flat − 6).
fn menu_idx(flat: i16) -> i16 {
    flat - 6
}

/// Boot a server, connect the player, build the platform and open the table menu.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.setup_platform();
    // The held map is sampled every tick; pin its chunks so the test does not race unloading.
    srv.cmd("forceload add -64 -64 63 63");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.cmd("setblock 1 201 0 minecraft:cartography_table");
    c.sync(&mut srv, 3);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    c.place(&mut srv, TABLE, 1);
    c.until(&mut srv, "cartography menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    let want_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:cartography_table");
    assert_eq!(Some(c.open_type), want_type, "OpenScreen menu type");
    (srv, c)
}

/// Hands `N` one empty map, uses it on the ground to get a filled map in the main hand
/// (`EmptyMapItem`); returns the filled map's id.
fn hold_filled_map(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    srv.give(N, "map", 1);
    c.hold(srv, "map");
    c.sync(srv, 2);
    c.use_item(srv, 0);
    c.sync(srv, 2);
    let stack = srv.player(N).inventory.selected_item().0.clone().expect("the main hand holds a map");
    map_id_of(&stack).expect("the held map carries map_id")
}

fn map_id_of(stack: &ItemStack) -> Option<i32> {
    match stack.patch.get_named("map_id")? {
        DataComponent::MapId(id) => Some(*id),
        _ => None,
    }
}

fn post_of(stack: &ItemStack) -> Option<i32> {
    match stack.patch.get_named("map_post_processing")? {
        DataComponent::MapPostProcessing(post) => Some(*post),
        _ => None,
    }
}

/// The server's cursor stack (`AbstractContainerMenu.carried`) after a take.
fn cursor_stack(srv: &TestServer) -> ItemStack {
    srv.player(N)
        .open_menu
        .as_ref()
        .expect("the table menu is open")
        .carried
        .0
        .clone()
        .expect("the cursor holds the taken result")
}

/// Puts the flat-inventory item `item` into table input `slot`.
fn place_input(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    let flat = c.wait_inv_slot(srv, item);
    c.click_open(srv, menu_idx(flat));
    c.click_open(srv, slot);
    let want = format!("minecraft:{item}");
    c.until(srv, "table input placed", 3000, |c| c.open_slot_name(slot as usize) == Some(want.as_str()));
}

/// Gives `N` one `item`, then places it in table input `slot`.
fn give_and_place(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    srv.give(N, item, 1);
    place_input(srv, c, item, slot);
}

#[test]
fn paper_zooms_the_map_out_into_a_new_datum() {
    let (mut srv, mut c) = boot();
    let old = hold_filled_map(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "filled_map", 0);
    give_and_place(&mut srv, &mut c, "paper", 1);
    c.until(&mut srv, "scaled map result", 3000, |c| c.open_slot_name(2) == Some("minecraft:filled_map"));
    let shown = c.open_stack(2).0.expect("the result slot is filled");
    assert_eq!(post_of(&shown), Some(1), "the result carries MAP_POST_PROCESSING SCALE (MapPostProcessing)");

    c.click_open(&mut srv, 2);
    c.until(&mut srv, "scaled map on the cursor", 3000, |c| c.carried_name() == Some("minecraft:filled_map"));
    let cursor = cursor_stack(&srv);
    assert_eq!(post_of(&cursor), None, "onCraftedPostProcess removes the component");
    let new = map_id_of(&cursor).expect("the cursor map has an id");
    assert_ne!(new, old, "scaleMap allocates a fresh id (MapItem)");
    assert_eq!(maps::data(&mut srv.server, new).expect("new datum").scale, 1, "scale + 1");
    assert_eq!(maps::data(&mut srv.server, old).expect("old datum").scale, 0, "the original map is untouched");
    assert_eq!(c.open_slot_name(0), None, "the map input is consumed (CartographyTableMenu)");
    assert_eq!(c.open_slot_name(1), None, "the paper input is consumed (CartographyTableMenu)");
}

#[test]
fn glass_pane_locks_the_map_and_keeps_its_colours() {
    let (mut srv, mut c) = boot();
    let old = hold_filled_map(&mut srv, &mut c);
    maps::data_mut(&mut srv.server, old).expect("held map").set_color(3, 4, 77);
    place_input(&mut srv, &mut c, "filled_map", 0);
    give_and_place(&mut srv, &mut c, "glass_pane", 1);
    c.until(&mut srv, "locked map result", 3000, |c| c.open_slot_name(2) == Some("minecraft:filled_map"));
    assert_eq!(post_of(&c.open_stack(2).0.expect("result")), Some(0), "MAP_POST_PROCESSING LOCK (MapPostProcessing)");

    c.click_open(&mut srv, 2);
    c.until(&mut srv, "locked map on the cursor", 3000, |c| c.carried_name() == Some("minecraft:filled_map"));
    let new = map_id_of(&cursor_stack(&srv)).expect("the cursor map has an id");
    assert_ne!(new, old, "lockMap allocates a fresh id (MapItem)");
    let locked = maps::data(&mut srv.server, new).expect("locked datum");
    assert!(locked.locked, "mapData.locked() (MapItem)");
    assert_eq!(locked.scale, 0, "lock keeps the scale");
    assert_eq!(locked.color(3, 4), 77, "lock keeps the colours (MapItemSavedData.locked)");
    assert!(!maps::data(&mut srv.server, old).expect("old datum").locked, "the original stays unlocked");
}

#[test]
fn paper_on_a_scale_four_map_gives_no_result() {
    let (mut srv, mut c) = boot();
    let old = hold_filled_map(&mut srv, &mut c);
    maps::data_mut(&mut srv.server, old).expect("held map").scale = 4;
    place_input(&mut srv, &mut c, "filled_map", 0);
    give_and_place(&mut srv, &mut c, "paper", 1);
    // `scale < 4` gates the paper path (CartographyTableMenu); no other branch
    // matches paper, so the result stays empty.
    c.until(&mut srv, "paper placed", 3000, |c| c.open_slot_name(1) == Some("minecraft:paper"));
    assert_eq!(c.open_slot_name(2), None, "a scale-4 map cannot be zoomed out further");
}

#[test]
fn map_copy_result_doubles_the_stack_and_keeps_the_id() {
    let (mut srv, mut c) = boot();
    let old = hold_filled_map(&mut srv, &mut c);
    let before = maps::data(&mut srv.server, old).map(|m| m.scale);
    place_input(&mut srv, &mut c, "filled_map", 0);
    give_and_place(&mut srv, &mut c, "map", 1);
    c.until(&mut srv, "copy result", 3000, |c| c.open_slot_name(2) == Some("minecraft:filled_map"));
    let shown = c.open_stack(2).0.expect("result");
    assert_eq!(shown.count, 2, "copyWithCount(2) (CartographyTableMenu)");
    assert_eq!(post_of(&shown), None, "a copy carries no post-processing");

    c.click_open(&mut srv, 2);
    c.until(&mut srv, "copy on the cursor", 3000, |c| c.carried_name() == Some("minecraft:filled_map"));
    let cursor = cursor_stack(&srv);
    assert_eq!(cursor.count, 2);
    assert_eq!(map_id_of(&cursor), Some(old), "a copy keeps the map id");
    assert_eq!(maps::data(&mut srv.server, old).map(|m| m.scale), before, "no new datum is made");
}

#[test]
fn shift_click_result_moves_the_post_processed_map() {
    let (mut srv, mut c) = boot();
    let old = hold_filled_map(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "filled_map", 0);
    give_and_place(&mut srv, &mut c, "paper", 1);
    c.until(&mut srv, "scaled map result", 3000, |c| c.open_slot_name(2) == Some("minecraft:filled_map"));

    // `quickMoveStack` on slot 2 runs `onCraftedBy` before the move (CartographyTableMenu).
    c.shift_click_open(&mut srv, 2);
    c.until(&mut srv, "scaled map moved to the inventory", 3000, |c| c.open_slot_name(2).is_none() && c.open_slot_name(0).is_none());
    let flat = srv.find_slot(N, "filled_map").expect("the scaled map is in the inventory");
    let moved = srv.player(N).inventory.slots[flat].0.clone().expect("stack");
    assert_eq!(post_of(&moved), None, "the component is consumed by the quick move");
    let new = map_id_of(&moved).expect("moved map has an id");
    assert_ne!(new, old);
    assert_eq!(maps::data(&mut srv.server, new).expect("new datum").scale, 1);
    // `CartographyTableMenu.resultSlot.onTake` (CartographyTableMenu): one take sound at
    // the table from the BLOCKS source. The wire's `x`/`y`/`z` are eighths of a block. The same
    // sound name at the player from the PLAYERS source is `EmptyMapItem` (items.rs), not counted.
    let table = (12, 1612, 4);
    let takes: Vec<wp::Sound> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| {
            s.sound == SoundEvent::named("minecraft:ui.cartography_table.take_result") && s.source == 4 && (s.x, s.y, s.z) == table
        })
        .collect();
    assert_eq!(takes.len(), 1, "one take sound per take");
}

#[test]
fn creative_clone_of_the_result_post_processes_the_clone() {
    let (mut srv, mut c) = boot();
    let old = hold_filled_map(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "filled_map", 0);
    give_and_place(&mut srv, &mut c, "paper", 1);
    c.until(&mut srv, "scaled map result", 3000, |c| c.open_slot_name(2) == Some("minecraft:filled_map"));

    // `safeClone` on the result slot (AbstractContainerMenu) runs `onCraftedBy`
    // on the clone only; the result and its inputs stay in the menu.
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 2);
    c.clone_open(&mut srv, 2);
    c.until(&mut srv, "clone on the cursor", 3000, |c| c.carried_name() == Some("minecraft:filled_map"));
    let cursor = cursor_stack(&srv);
    assert_eq!(post_of(&cursor), None, "the clone's component is consumed");
    let new = map_id_of(&cursor).expect("the clone has a map id");
    assert_ne!(new, old, "scaleMap allocates a fresh id for the clone");
    assert_eq!(maps::data(&mut srv.server, new).expect("clone datum").scale, 1);
    assert_eq!(c.open_slot_name(0), Some("minecraft:filled_map"), "the map input is not consumed by a clone");
    assert_eq!(c.open_slot_name(1), Some("minecraft:paper"), "the paper input is not consumed by a clone");
}
