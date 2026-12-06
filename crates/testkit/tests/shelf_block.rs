//! `ShelfBlock` (`ShelfBlock`, 26.2) over
//! `SideChainPartBlock` and `ShelfBlockEntity`:
//! - the click path (`useItemOn`): a held stack goes into the clicked
//!   slot and the stored item lands in the hand (`swapSingleItem`);
//!   an empty hand takes the stored item out; a creative player keeps a copy of
//!   the held stack; an off-face click passes;
//! - the powered arm (`swapHotbar`): a powered chain swaps its slots
//!   with the hotbar slots they line up with;
//! - the break spill (`BlockEntity.preRemoveSideEffects`, `BlockEntity`);
//! - the world hooks: `onPlace` cuts a chain when an unpowered shelf lands in it
//!   (`ShelfBlock`), and `neighborChanged` follows the neighbour
//!   signal. The signal is the stub `false` until redstone lands, so
//!   a powered shelf unpowers on its next neighbour update, as vanilla does with
//!   no signal source.

use beichen_player::entity::store::EntData;
use beichen_player::GAMEMODE_CREATIVE;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::dir::NORTH;
use beichen_world::list_container::ListBackedContainer;
use beichen_world::{LevelAccess as _, LevelId, World};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

const N: &str = "ShelfBot";
const POS: BlockPos = BlockPos { x: 2, y: 201, z: 0 };

fn boot_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn shelf(facing: &str, powered: bool, part: &str) -> BlockState {
    named("minecraft:oak_shelf")
        .with_property("facing", facing)
        .unwrap()
        .with_property("powered", if powered { "true" } else { "false" })
        .unwrap()
        .with_property("side_chain", part)
        .unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count, patch: Default::default() }
}

fn world(srv: &mut TestServer) -> &mut World {
    &mut srv.server.overworld_mut().world
}

/// The north-face cursor of slot `column` of the one-row, three-column shelf:
/// `NORTH` mirrors x (`SelectableSlotContainer`), and a single row takes any `y`.
fn cell(column: i32) -> Vec3 {
    Vec3 { x: 1.0 - (column as f64 + 0.5) / 3.0, y: 0.5, z: 0.0 }
}

fn store(srv: &mut TestServer, pos: BlockPos, slot: usize, stack: ItemStack) {
    world(srv).shelf_entity_mut(pos).expect("the block entity").set_item(slot, stack);
}

fn stored(srv: &TestServer, pos: BlockPos, slot: usize) -> ItemStack {
    srv.server.overworld().world.shelf_entity(pos).expect("the block entity").get_item(slot).clone()
}

#[test]
fn an_item_in_hand_goes_into_the_clicked_slot() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, shelf("north", false, "unconnected"));
    srv.give(N, "stick", 1);

    // `swapSingleItem` (`ShelfBlock`): the stick is stored, the empty
    // stored stack lands in the hand, so the hand's stick is gone.
    c.place_at(&mut srv, POS, NORTH, cell(1));
    c.sync(&mut srv, 2);
    assert_eq!(stored(&srv, POS, 1).item.name(), "minecraft:stick", "the stick is stored in slot 1");
    assert_eq!(srv.count_item(N, "stick"), 0, "the stick left the hand");
}

#[test]
fn an_empty_hand_takes_the_stored_item_out() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, shelf("north", false, "unconnected"));
    store(&mut srv, POS, 2, stack("minecraft:apple", 4));

    // `ShelfBlock.useItemOn` runs with the empty hand (`ServerPlayerGameMode`):
    // the removed stack goes to the selected hotbar slot (`swapSingleItem`).
    c.place_at(&mut srv, POS, NORTH, cell(2));
    c.sync(&mut srv, 2);
    assert!(stored(&srv, POS, 2).is_empty(), "the slot is empty again");
    assert_eq!(srv.count_item(N, "apple"), 4, "all four apples come to the hand");
}

#[test]
fn a_held_item_swaps_with_the_stored_one() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, shelf("north", false, "unconnected"));
    store(&mut srv, POS, 0, stack("minecraft:apple", 1));
    srv.give(N, "stick", 1);

    c.place_at(&mut srv, POS, NORTH, cell(0));
    c.sync(&mut srv, 2);
    assert_eq!(stored(&srv, POS, 0).item.name(), "minecraft:stick", "the stick replaces the apple");
    assert_eq!(srv.count_item(N, "apple"), 1, "the apple comes into the hand");
    assert_eq!(srv.count_item(N, "stick"), 0, "the stick is no longer in the hand");
}

#[test]
fn an_empty_hand_on_an_empty_slot_passes() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, shelf("north", false, "unconnected"));

    // `if (itemStack.isEmpty()) return PASS` (`ShelfBlock`): nothing changes.
    c.place_at(&mut srv, POS, NORTH, cell(1));
    c.sync(&mut srv, 2);
    assert!(srv.server.overworld().world.shelf_entity(POS).expect("the block entity").is_empty(), "the shelf stays empty");
    assert_eq!(srv.count_item(N, "stick"), 0, "no item appeared");
}

#[test]
fn creative_keeps_a_copy_of_the_held_stack() {
    let (mut srv, mut c) = boot_player();
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    set(&mut srv, POS, shelf("north", false, "unconnected"));
    srv.give(N, "stick", 2);

    // `player.hasInfiniteMaterials() && removedItem.isEmpty() ? itemStack.copy() : removedItem`
    // (`ShelfBlock`): the shelf stores the stack, the hand keeps its copy.
    c.place_at(&mut srv, POS, NORTH, cell(0));
    c.sync(&mut srv, 2);
    assert_eq!(stored(&srv, POS, 0).count, 2, "the shelf stores the stack");
    assert_eq!(srv.count_item(N, "stick"), 2, "creative keeps the stick in hand");
}

#[test]
fn a_click_off_the_facing_face_passes() {
    let (mut srv, mut c) = boot_player();
    // A south-facing shelf: the north face is not its facing face.
    set(&mut srv, POS, shelf("south", false, "unconnected"));
    srv.give(N, "stick", 1);

    c.place_at(&mut srv, POS, NORTH, cell(1));
    c.sync(&mut srv, 2);
    assert!(srv.server.overworld().world.shelf_entity(POS).expect("the block entity").is_empty(), "nothing is stored");
    assert_eq!(srv.count_item(N, "stick"), 1, "the stick stays in hand");
}

#[test]
fn a_powered_chain_swaps_its_slots_with_the_hotbar() {
    let (mut srv, mut c) = boot_player();
    // Three powered north-facing shelves at x = 2, 3, 4, joined as one chain:
    // the right end (x = 2) is RIGHT, the middle CENTER, the left end (x = 4) LEFT.
    let (a, b, c_pos) = (BlockPos::new(2, 201, 0), BlockPos::new(3, 201, 0), BlockPos::new(4, 201, 0));
    set(&mut srv, a, shelf("north", true, "right"));
    set(&mut srv, b, shelf("north", true, "center"));
    set(&mut srv, c_pos, shelf("north", true, "left"));
    store(&mut srv, a, 0, stack("minecraft:apple", 1));

    // `swapHotbar` (`ShelfBlock`): the chain is read far left first (c, b, a);
    // a's slot 0 lines up with hotbar slot 6 (`9 - (3 - 2) * 3 + 0`). The hand is empty.
    c.place_at(&mut srv, b, NORTH, cell(0));
    c.sync(&mut srv, 2);
    assert!(stored(&srv, a, 0).is_empty(), "the apple left the shelf");
    assert_eq!(srv.count_item(N, "apple"), 1, "the apple is in the hotbar");
}

#[test]
fn breaking_the_shelf_spills_its_items() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, shelf("north", false, "unconnected"));
    store(&mut srv, POS, 1, stack("minecraft:apple", 3));

    // `BlockEntity.preRemoveSideEffects` → `Containers.dropContents` (`BlockEntity`):
    // the stored stack comes out as an item entity.
    c.dig(&mut srv, POS, 1);
    assert_eq!(state_at(&srv, POS).block().name(), "minecraft:air");
    c.sync(&mut srv, 2);
    let apples: Vec<i32> = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:apple" => Some(stack.count),
            _ => None,
        })
        .collect();
    assert_eq!(apples, vec![3], "the three apples spill as one stack");
}

#[test]
fn an_unpowered_shelf_placed_in_a_chain_cuts_both_links() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A powered chain at x = 2 (RIGHT), 3 (CENTER), 4 (LEFT), built without hooks.
    let (a, b, c_pos) = (BlockPos::new(2, 201, 0), BlockPos::new(3, 201, 0), BlockPos::new(4, 201, 0));
    set(&mut srv, a, shelf("north", true, "right"));
    set(&mut srv, b, shelf("north", true, "center"));
    set(&mut srv, c_pos, shelf("north", true, "left"));

    // `setBlock` flag 2 runs `onPlace` without the neighbour pulse (`LevelChunk`).
    // `ShelfBlock.onPlace` on an unpowered shelf is `updateNeighborsAfterPoweringDown`
    // (`SideChainPartBlock`): the left neighbour loses its right link
    // (LEFT → UNCONNECTED) and the right neighbour its left link (RIGHT → UNCONNECTED).
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.set_block(b, shelf("north", false, "unconnected"), 2);
    drop(ctx);
    let after = &srv.server.overworld().world;
    assert_eq!(after.block_state(b).property("powered"), Some("false"), "B is unpowered");
    assert_eq!(after.block_state(a).property("side_chain"), Some("unconnected"), "A loses its link to B");
    assert_eq!(after.block_state(c_pos).property("side_chain"), Some("unconnected"), "C loses its link to B");
}

#[test]
fn without_a_redstone_signal_a_powered_shelf_unpowers_on_its_next_update() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    set(&mut srv, POS, shelf("north", true, "center"));
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    // `neighborChanged` (`ShelfBlock`): `hasNeighborSignal` is the stub
    // `false` until redstone lands, so `POWERED` clears and the chain part resets.
    let state = ctx.world().block_state(POS);
    beichen_world::shelf::neighbor_changed(&mut ctx, POS, state);
    drop(ctx);
    let after = state_at(&srv, POS);
    assert_eq!(after.property("powered"), Some("false"), "the shelf unpowers");
    assert_eq!(after.property("side_chain"), Some("unconnected"), "its chain part resets");
}
