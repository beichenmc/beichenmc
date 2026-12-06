//! Map extending over the wire: a filled map in the centre of a 3x3 ring of paper, in a
//! crafting table, takes a scaled copy. The map store is the oracle.
//! Vanilla refs: `MapExtendingRecipe` (the `"###" "#x#" "###"` pattern, `assemble`
//! with `MAP_POST_PROCESSING` = `SCALE`), `MapItem.onCraftedPostProcess` / `scaleMap`
//! (MapItem).
//!
//! Timing: the client mirror is awaited with `until` (tick-bounded), never a fixed sleep.

use beichen_server::gameplay::maps;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, ItemStack};

const N: &str = "MapExt";
/// Crafting table at (1, 201, 0); the player stands beside it on the stone floor.
const TABLE: BlockPos = BlockPos::new(1, 201, 0);
/// Crafting-grid menu slots (row-major, 1..=9) that take paper; the centre takes the map.
const RING: [i16; 8] = [1, 2, 3, 4, 6, 7, 8, 9];
const CENTRE: i16 = 5;

/// Menu index of a flat player-inventory slot in the crafting table menu: slot 0 is the
/// result and 1..=9 the grid, so the player's inventory starts at 10.
fn menu_idx(flat: i16) -> i16 {
    flat + 1
}

/// Boot a server, connect the player, build the platform and open the crafting table.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.setup_platform();
    // The held map is sampled every tick; pin its chunks so the test does not race unloading.
    srv.cmd("forceload add -64 -64 63 63");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.cmd("setblock 1 201 0 minecraft:crafting_table");
    c.sync(&mut srv, 3);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    c.place(&mut srv, TABLE, 1);
    c.until(&mut srv, "crafting menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    let want_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:crafting");
    assert_eq!(Some(c.open_type), want_type, "OpenScreen menu type");
    (srv, c)
}

/// Gives `N` one empty map and uses it on the ground to get a filled map in the main hand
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
        .expect("the crafting menu is open")
        .carried
        .0
        .clone()
        .expect("the cursor holds the taken result")
}

/// Puts the flat-inventory item `item` into crafting grid cell `slot`.
fn place_input(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    let flat = c.wait_inv_slot(srv, item);
    c.click_open(srv, menu_idx(flat));
    c.click_open(srv, slot);
    let want = format!("minecraft:{item}");
    c.until(srv, "grid cell filled", 3000, |c| c.open_slot_name(slot as usize) == Some(want.as_str()));
}

#[test]
fn a_filled_map_ringed_with_paper_takes_a_scaled_copy() {
    let (mut srv, mut c) = boot();
    let old = hold_filled_map(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "filled_map", CENTRE);
    for slot in RING {
        srv.give(N, "paper", 1);
        place_input(&mut srv, &mut c, "paper", slot);
    }
    c.until(&mut srv, "map extending result", 3000, |c| c.open_slot_name(0) == Some("minecraft:filled_map"));
    let shown = c.open_stack(0).0.expect("the result slot is filled");
    assert_eq!(post_of(&shown), Some(1), "the result carries MAP_POST_PROCESSING SCALE");

    c.click_open(&mut srv, 0);
    c.until(&mut srv, "scaled map on the cursor", 3000, |c| c.carried_name() == Some("minecraft:filled_map"));
    let new = map_id_of(&cursor_stack(&srv)).expect("the cursor map has an id");
    assert_ne!(new, old, "scaleMap allocates a fresh id (MapItem)");
    assert_eq!(maps::data(&mut srv.server, new).expect("new datum").scale, 1, "scale + 1");
    assert_eq!(maps::data(&mut srv.server, old).expect("old datum").scale, 0, "the original map is untouched");
    for slot in std::iter::once(CENTRE).chain(RING) {
        assert_eq!(c.open_slot_name(slot as usize), None, "grid cell {slot} is consumed by the craft");
    }
}
