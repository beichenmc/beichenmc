//! Result-slot click regressions for BMC-14/15/16.
//!
//! Vanilla anchors: `AbstractContainerMenu.doClick` (`AbstractContainerMenu`),
//! `Slot.tryRemove`/`safeTake` (`Slot`), `ResultContainer.removeItem`
//! (`ResultContainer`), `MerchantContainer.removeItem`
//! (`MerchantContainer`), `ResultSlot.onSwapCraft`/`onTake`
//! (`ResultSlot`), `ItemCombinerMenu.quickMoveStack`
//! (`ItemCombinerMenu`), `MerchantMenu.quickMoveStack`
//! (`MerchantMenu`), `CartographyTableMenu`'s result slot
//! (`CartographyTableMenu`), and `MerchantResultSlot.mayPickup`
//! (`MerchantResultSlot`).

use beichen_world::World;
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_protocol::item::{
    DataComponent, DataComponentPatch, ItemCost, ItemStack, MerchantOffer, MerchantOffers,
};

use std::sync::atomic::{AtomicU64, Ordering};

use crate::click::{input, clicked, MapFlags, MapSource, MenuCtx};
use crate::{
    empty_stack, menus, slot_get, slot_set, to_slot, FurnaceKind, Inventory, Menu,
};

const POS: BlockPos = BlockPos::new(1, 64, 0);

fn item(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: Item::from_name(name).expect(name),
        count,
        patch: DataComponentPatch::default(),
    }
}

static NEXT_WORLD: AtomicU64 = AtomicU64::new(0);

fn test_world(tag: &str) -> World {
    let seq = NEXT_WORLD.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "beichen-result-slots-{}-{tag}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    World::open(dir, None).expect("open test world")
}

fn ctx<'a>(
    inv: &'a mut Inventory,
    world: &'a World,
    maps: Option<&'a mut dyn MapSource>,
) -> MenuCtx<'a> {
    MenuCtx {
        inv,
        world,
        maps,
        creative: false,
        enchantments: mc_rules::enchant::registry(),
        spectator: false,
        xp_level: 10,
        xp_drain: 0,
        xp_award: 0,
        drops: Vec::new(),
        equipment_dirty: false,
        crafted: Vec::new(),
        crafted_items: Vec::new(),
        potions_taken: Vec::new(),
        bundle_sounds: Vec::new(),
    }
}

fn carried(menu: &Menu) -> ItemStack {
    menu.carried.0.clone().unwrap_or_else(empty_stack)
}

fn merchant_menu(result_count: i32) -> Menu {
    let mut offers = MerchantOffers::new();
    offers.push(MerchantOffer::new(
        ItemCost::new(item("minecraft:paper", 1).item, 1),
        None,
        item("minecraft:emerald", result_count),
        12,
        7,
        0.0,
    ));
    let mut menu = menus::merchant_menu(1, 2, offers, 2, 0, true, true);
    menu.locals[0] = to_slot(item("minecraft:paper", 1));
    menu
}

fn ready_merchant(result_count: i32) -> (Menu, Inventory) {
    let mut inv = Inventory::default();
    let mut menu = merchant_menu(result_count);
    slot_set(&mut menu, &mut inv, 0, item("minecraft:paper", 1));
    menu.locals[2] = to_slot(item("minecraft:emerald", result_count));
    {
        let world = test_world("merchant-ready");
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    (menu, inv)
}

fn anvil_with_stack_result() -> (Menu, Inventory) {
    let mut inv = Inventory::default();
    let mut menu = menus::anvil_menu(POS, 1);
    slot_set(&mut menu, &mut inv, 0, item("minecraft:stone", 64));
    menu.locals[2] = to_slot(item("minecraft:stone", 64));
    menu.data[0] = 1;
    (menu, inv)
}

#[test]
fn merchant_secondary_pickup_takes_the_whole_result_container_stack() {
    // `MerchantContainer.removeItem` special-cases slot 2 and removes its whole
    // stack (`MerchantContainer`), even though right-click PICKUP
    // asks `tryRemove` for half (`AbstractContainerMenu`).
    let world = test_world("merchant-right");
    let (mut menu, mut inv) = ready_merchant(4);
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 1, input::PICKUP);
    assert_eq!(carried(&menu).count, 4, "the result container returns all four emeralds");
    assert_eq!(carried(&menu).item.name(), "minecraft:emerald");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "one trade consumed its payment");
    assert!(slot_get(&menu, &inv, 2).is_empty(), "no payment remains for another result");
    assert_eq!(menu.merchant.as_ref().unwrap().offers.get(0).unwrap().uses, 1);
}

#[test]
fn merchant_primary_throw_takes_the_whole_result_container_stack() {
    // `AbstractContainerMenu.doClick` Q calls `safeTake(1, Integer.MAX_VALUE)`
    // (`AbstractContainerMenu`); the merchant result container
    // still returns the whole stack (`MerchantContainer`).
    let world = test_world("merchant-throw");
    let (mut menu, mut inv) = ready_merchant(4);
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::THROW);
    assert_eq!(c.drops.len(), 1);
    assert_eq!(c.drops[0].0.count, 4, "Q drops the whole result stack");
    assert!(c.drops[0].1, "Q uses player.drop(..., true, ...)");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "one trade consumed its payment");
    assert_eq!(menu.merchant.as_ref().unwrap().offers.get(0).unwrap().uses, 1);
}

#[test]
fn anvil_secondary_pickup_takes_the_whole_result_container_stack() {
    // `ItemCombinerMenu` stores its result in `ResultContainer`
    // (`ItemCombinerMenu`), whose `removeItem` ignores the requested
    // count (`ResultContainer`).
    let world = test_world("anvil-right");
    let (mut menu, mut inv) = anvil_with_stack_result();
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 1, input::PICKUP);
    assert_eq!(carried(&menu).count, 64, "the result container returns all 64 stone");
    assert_eq!(c.xp_drain, 1, "the anvil charges once for the whole take");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "the anvil input is consumed");
}

#[test]
fn furnace_secondary_pickup_keeps_vanilla_partial_removal() {
    // A furnace result lives in the furnace block entity, not ResultContainer;
    // `BaseContainerBlockEntity.removeItem` honors the requested count
    // (`BaseContainerBlockEntity`). Do not over-apply BMC-14's
    // whole-stack rule to furnace outputs.
    let world = test_world("furnace-right");
    let mut inv = Inventory::default();
    let mut menu = menus::furnace_menu(POS, FurnaceKind::Furnace, 1);
    menu.locals[2] = to_slot(item("minecraft:stone", 64));
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 1, input::PICKUP);
    assert_eq!(carried(&menu).count, 32);
    assert_eq!(slot_get(&menu, &inv, 2).count, 32);
}

#[test]
fn partial_result_quick_moves_pin_vanillas_overwrite_of_the_remainder() {
    // Vanilla 26.3 writes a partially moved result back, calls `onTake`, and
    // does NOT drop the leftover: `CartographyTableMenu.quickMoveStack`
    // `GrindstoneMenu.quickMoveStack`, and
    // `ItemCombinerMenu.quickMoveStack`. The input writes then
    // recompute/clear the result (`CartographyTableMenu`,
    // `GrindstoneMenu`, `AnvilMenu`). Unlike
    // `CraftingMenu` and `StonecutterMenu`, these
    // three menus have no `player.drop(stack, false, PREDICTED)` tail, so the
    // remainder vanishes in vanilla and Paper too. Adding a drop to their
    // shared quick-move tail also duplicates every partial shift-merge in
    // their non-result slots; keep 1:1 parity and pin the observed behaviour.
    let world = test_world("result-quick");
    let (mut anvil, mut anvil_inv) = anvil_with_stack_result();
    for flat in 9..45 {
        slot_set(&mut anvil, &mut anvil_inv, flat - 6, item("minecraft:dirt", 64));
    }
    slot_set(&mut anvil, &mut anvil_inv, 3, item("minecraft:stone", 63));
    let mut anvil_ctx = ctx(&mut anvil_inv, &world, None);
    clicked(&mut anvil_ctx, &mut anvil, 2, 0, input::QUICK_MOVE);
    menus::slots_changed(&mut anvil_ctx, &mut anvil);
    assert!(anvil_ctx.drops.is_empty(), "ItemCombinerMenu does not drop the leftover");
    assert_eq!(anvil_ctx.xp_drain, 1);
    drop(anvil_ctx);
    assert_eq!(slot_get(&anvil, &anvil_inv, 3).count, 64, "one stone moved into the one free space");
    assert!(slot_get(&anvil, &anvil_inv, 2).is_empty(), "onTake's input writes clear the result");

    let mut cartography_inv = Inventory::default();
    let mut cartography = menus::cartography_menu(POS, 2);
    slot_set(&mut cartography, &mut cartography_inv, 0, map_stack(1, None));
    slot_set(&mut cartography, &mut cartography_inv, 1, item("minecraft:map", 1));
    cartography.locals[2] = to_slot(item("minecraft:stone", 2));
    slot_set(&mut cartography, &mut cartography_inv, 3, item("minecraft:stone", 63));
    for index in 4..39 {
        slot_set(&mut cartography, &mut cartography_inv, index, item("minecraft:dirt", 64));
    }
    let mut cartography_ctx = ctx(&mut cartography_inv, &world, None);
    clicked(&mut cartography_ctx, &mut cartography, 2, 0, input::QUICK_MOVE);
    menus::slots_changed(&mut cartography_ctx, &mut cartography);
    assert!(cartography_ctx.drops.is_empty(), "CartographyTableMenu does not drop the leftover");
    drop(cartography_ctx);
    assert_eq!(slot_get(&cartography, &cartography_inv, 3).count, 64, "one result item moved into the merge slot");
    assert!(slot_get(&cartography, &cartography_inv, 2).is_empty(), "the consumed inputs clear the result");
    assert!(slot_get(&cartography, &cartography_inv, 0).is_empty(), "the map input is consumed");
    assert!(slot_get(&cartography, &cartography_inv, 1).is_empty(), "the additional input is consumed");

    let mut grindstone_inv = Inventory::default();
    let mut grindstone = menus::grindstone_menu(POS, 3);
    slot_set(&mut grindstone, &mut grindstone_inv, 0, item("minecraft:stone", 1));
    slot_set(&mut grindstone, &mut grindstone_inv, 1, item("minecraft:stone", 1));
    grindstone.locals[2] = to_slot(item("minecraft:stone", 64));
    slot_set(&mut grindstone, &mut grindstone_inv, 3, item("minecraft:stone", 63));
    for index in 4..39 {
        slot_set(&mut grindstone, &mut grindstone_inv, index, item("minecraft:dirt", 64));
    }
    let mut grindstone_ctx = ctx(&mut grindstone_inv, &world, None);
    clicked(&mut grindstone_ctx, &mut grindstone, 2, 0, input::QUICK_MOVE);
    menus::slots_changed(&mut grindstone_ctx, &mut grindstone);
    assert!(grindstone_ctx.drops.is_empty(), "GrindstoneMenu does not drop the leftover");
    drop(grindstone_ctx);
    assert_eq!(slot_get(&grindstone, &grindstone_inv, 3).count, 64, "one stone moved into the merge slot");
    assert!(slot_get(&grindstone, &grindstone_inv, 2).is_empty(), "the result slot is cleared");
}

#[test]
fn partial_merchant_quick_move_pins_vanillas_overwrite_of_the_remainder() {
    // `MerchantMenu.quickMoveStack` leaves the remainder in the shared
    // merchant container, then `onTake` consumes the payment and rewrites the
    // result (`MerchantMenu`; `MerchantResultSlot`).
    // With no payment left, `updateSellItem` clears it. Vanilla has no drop.
    let world = test_world("merchant-quick");
    let (mut menu, mut inv) = ready_merchant(4);
    for flat in 9..45 {
        slot_set(&mut menu, &mut inv, flat - 6, item("minecraft:dirt", 64));
    }
    slot_set(&mut menu, &mut inv, 3, item("minecraft:emerald", 63));
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::QUICK_MOVE);
    let drops = std::mem::take(&mut c.drops);
    drop(c);
    assert_eq!(slot_get(&menu, &inv, 3).count, 64, "one emerald moved into the one free space");
    assert!(slot_get(&menu, &inv, 2).is_empty(), "the consumed trade leaves no result");
    assert!(drops.is_empty(), "MerchantMenu does not drop the leftover");
    assert_eq!(menu.merchant.as_ref().unwrap().offers.get(0).unwrap().uses, 1);
}

struct TestMaps {
    post_processed: Vec<i32>,
}

impl MapSource for TestMaps {
    fn map_flags(&mut self, _map_id: i32) -> Option<MapFlags> {
        Some(MapFlags { locked: false, scale: 0 })
    }

    fn crafted_post_process(&mut self, stack: &mut ItemStack) {
        let Some(DataComponent::MapId(id)) = stack.patch.get_named("map_id") else {
            panic!("cartography result has no map id");
        };
        self.post_processed.push(*id);
        stack.patch.clear_named("map_post_processing");
    }
}

fn map_stack(count: i32, post: Option<i32>) -> ItemStack {
    let mut stack = item("minecraft:filled_map", count);
    assert!(stack.patch.set_named("map_id", DataComponent::MapId(7)));
    if let Some(post) = post {
        assert!(stack.patch.set_named("map_post_processing", DataComponent::MapPostProcessing(post)));
    }
    stack
}

fn swap_cartography_result(button: i8) {
    // SWAP with an empty hotbar/offhand slot calls `onTake`
    // (`AbstractContainerMenu`). The cartography result's onTake
    // calls `Item.onCraftedBy` (`CartographyTableMenu`), which runs
    // map post-processing but not `ItemStack.onCraftedBy`'s stat
    // (`Item`; `ItemStack`).
    let src_flat = if button == 40 { 45 } else { 36 };
    let world = test_world(&format!("cartography-swap-{button}"));
    let mut inv = Inventory::default();
    let mut menu = menus::cartography_menu(POS, 1);
    slot_set(&mut menu, &mut inv, 0, map_stack(1, None));
    slot_set(&mut menu, &mut inv, 1, item("minecraft:paper", 1));
    menu.locals[2] = to_slot(map_stack(1, Some(1)));
    let mut maps = TestMaps { post_processed: Vec::new() };
    let mut c = ctx(&mut inv, &world, Some(&mut maps));
    clicked(&mut c, &mut menu, 2, button, input::SWAP);
    let crafted_items = std::mem::take(&mut c.crafted_items);
    drop(c);
    let moved = inv.slots[src_flat].0.clone().expect("the swapped map is in the source slot");
    assert_eq!(moved.item.name(), "minecraft:filled_map");
    assert!(moved.patch.get_named("map_post_processing").is_none(), "SCALE was consumed");
    assert_eq!(maps.post_processed, vec![7]);
    assert!(crafted_items.is_empty(), "Item.onCraftedBy does not award ITEM_CRAFTED");
    assert!(slot_get(&menu, &inv, 0).is_empty());
    assert!(slot_get(&menu, &inv, 1).is_empty());
}

#[test]
fn hotbar_swap_cartography_result_runs_item_on_crafted_by_without_a_crafted_stat() {
    swap_cartography_result(0);
}

#[test]
fn offhand_swap_cartography_result_runs_item_on_crafted_by_without_a_crafted_stat() {
    swap_cartography_result(40);
}

#[test]
fn swap_crafting_result_records_the_swapped_count_as_crafted() {
    // `ResultSlot.onSwapCraft` adds to removeCount and `onTake` awards it
    // (`ResultSlot`).
    let world = test_world("crafting-swap");
    let mut inv = Inventory::default();
    let mut menu = menus::crafting_menu(POS, 1);
    slot_set(&mut menu, &mut inv, 1, item("minecraft:oak_planks", 2));
    slot_set(&mut menu, &mut inv, 4, item("minecraft:oak_planks", 2));
    menu.locals[0] = to_slot(item("minecraft:stick", 4));
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 0, 0, input::SWAP);
    let crafted_items = std::mem::take(&mut c.crafted_items);
    drop(c);
    assert_eq!(inv.slots[36].0.as_ref().unwrap().count, 4);
    assert_eq!(crafted_items, vec![("minecraft:stick".to_string(), 4)]);
    assert_eq!(slot_get(&menu, &inv, 1).count, 1);
    assert_eq!(slot_get(&menu, &inv, 4).count, 1);
}

#[test]
fn quick_move_full_inventory_does_not_scale_or_award_a_map() {
    let world = test_world("full-crafting-map");
    let mut inv = Inventory::default();
    inv.slots[9..45].fill(to_slot(item("minecraft:stone", 64)));
    let mut menu = menus::crafting_menu(POS, 1);
    for slot in 1..=9 {
        slot_set(&mut menu, &mut inv, slot, item("minecraft:paper", 1));
    }
    slot_set(&mut menu, &mut inv, 5, map_stack(1, None));
    menu.locals[0] = to_slot(map_stack(1, Some(1)));
    let before = menu.locals.clone();
    let mut maps = TestMaps { post_processed: Vec::new() };
    let mut c = ctx(&mut inv, &world, Some(&mut maps));
    clicked(&mut c, &mut menu, 0, 0, input::QUICK_MOVE);
    assert!(c.crafted_items.is_empty());
    assert!(c.crafted.is_empty());
    assert!(c.drops.is_empty());
    assert_eq!(menu.locals, before);
    assert!(maps.post_processed.is_empty());
}

#[test]
fn quick_move_filling_last_stack_awards_only_the_consumed_recipe() {
    let world = test_world("partial-crafting-sticks");
    let mut inv = Inventory::default();
    inv.slots[9..45].fill(to_slot(item("minecraft:stone", 64)));
    inv.slots[44] = to_slot(item("minecraft:stick", 63));
    let mut menu = menus::crafting_menu(POS, 1);
    for slot in [1, 4] {
        slot_set(&mut menu, &mut inv, slot, item("minecraft:oak_planks", 2));
    }
    menu.locals[0] = to_slot(item("minecraft:stick", 4));
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 0, 0, input::QUICK_MOVE);
    assert_eq!(c.crafted_items, vec![("minecraft:stick".to_string(), 4)]);
    assert_eq!(c.crafted.len(), 1);
    assert_eq!(c.drops.len(), 1);
    assert_eq!(c.drops[0].0.count, 3);
    assert_eq!(slot_get(&menu, c.inv, 45).count, 64);
    for slot in [1, 4] {
        assert_eq!(slot_get(&menu, c.inv, slot).count, 1);
    }
}

#[test]
fn quick_move_crafting_map_extending_clears_post_processing_and_scales() {
    let world = test_world("crafting-quick-move-map");
    let mut inv = Inventory::default();
    let mut menu = menus::crafting_menu(POS, 1);
    for slot in [1, 2, 3, 4, 6, 7, 8, 9] {
        slot_set(&mut menu, &mut inv, slot, item("minecraft:paper", 1));
    }
    slot_set(&mut menu, &mut inv, 5, map_stack(1, None));
    menu.locals[0] = to_slot(map_stack(1, Some(1)));
    let mut maps = TestMaps { post_processed: Vec::new() };
    let mut c = ctx(&mut inv, &world, Some(&mut maps));
    clicked(&mut c, &mut menu, 0, 0, input::QUICK_MOVE);
    let crafted_items = std::mem::take(&mut c.crafted_items);
    drop(c);

    let moved = inv
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .find(|s| s.item.name() == "minecraft:filled_map")
        .expect("quick-moved filled_map in player inventory");
    assert!(
        moved.patch.get_named("map_post_processing").is_none(),
        "quick_move on crafting table must clear map_post_processing"
    );
    assert_eq!(maps.post_processed, vec![7], "quick_move must invoke crafted_post_process");
    assert_eq!(crafted_items, vec![("minecraft:filled_map".to_string(), 1)]);
}

#[test]
fn swap_furnace_result_pins_vanillas_zero_remove_count() {
    // `FurnaceResultSlot` does not override `onSwapCraft`; its `onTake` calls
    // `onCraftedBy` with removeCount == 0 (`FurnaceResultSlot` and
    // `Slot`). No positive ITEM_CRAFTED award is made.
    let world = test_world("furnace-swap");
    let mut inv = Inventory::default();
    let mut menu = menus::furnace_menu(POS, FurnaceKind::Furnace, 1);
    menu.locals[2] = to_slot(item("minecraft:stone", 4));
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::SWAP);
    let crafted_items = std::mem::take(&mut c.crafted_items);
    drop(c);
    assert_eq!(inv.slots[36].0.as_ref().unwrap().count, 4);
    assert!(crafted_items.is_empty());
}

#[test]
fn swap_anvil_result_pins_no_crafted_stat() {
    // `ItemCombinerMenu`'s result is a plain Slot with only mayPlace,
    // mayPickup and onTake overrides (`ItemCombinerMenu`).
    // `AnvilMenu.onTake` charges XP and consumes inputs but never calls
    // `onCraftedBy` (`AnvilMenu`).
    let world = test_world("anvil-swap");
    let (mut menu, mut inv) = anvil_with_stack_result();
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::SWAP);
    let xp_drain = c.xp_drain;
    let crafted_items = std::mem::take(&mut c.crafted_items);
    drop(c);
    assert_eq!(inv.slots[36].0.as_ref().unwrap().count, 64);
    assert_eq!(xp_drain, 1);
    assert!(crafted_items.is_empty());
}

#[test]
fn swap_smithing_result_records_the_swapped_count_as_crafted() {
    // Unlike anvil/grindstone, `SmithingMenu.onTake` always calls
    // `carried.onCraftedBy` (`SmithingMenu`).
    let world = test_world("smithing-swap");
    let mut inv = Inventory::default();
    let mut menu = menus::smithing_menu(POS, 1);
    slot_set(&mut menu, &mut inv, 0, item("minecraft:netherite_upgrade_smithing_template", 1));
    slot_set(&mut menu, &mut inv, 1, item("minecraft:diamond_sword", 1));
    slot_set(&mut menu, &mut inv, 2, item("minecraft:netherite_ingot", 1));
    menu.locals[3] = to_slot(item("minecraft:netherite_sword", 1));
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 3, 0, input::SWAP);
    let crafted_items = std::mem::take(&mut c.crafted_items);
    drop(c);
    assert_eq!(inv.slots[36].0.as_ref().unwrap().item.name(), "minecraft:netherite_sword");
    assert_eq!(crafted_items, vec![("minecraft:netherite_sword".to_string(), 1)]);
    for slot in 0..3 {
        assert!(slot_get(&menu, &inv, slot).is_empty(), "smithing input {slot} consumed");
    }
}

#[test]
fn nonempty_swap_cannot_place_into_a_result_slot() {
    // Every result slot's mayPlace is false, so the non-empty SWAP arm never
    // runs (`AbstractContainerMenu`; `SlotKind::*Result` gates).
    let world = test_world("nonempty-swap");
    let mut inv = Inventory::default();
    let mut menu = menus::cartography_menu(POS, 1);
    menu.locals[2] = to_slot(map_stack(1, Some(1)));
    inv.slots[36] = to_slot(item("minecraft:dirt", 1));
    let mut maps = TestMaps { post_processed: Vec::new() };
    let mut c = ctx(&mut inv, &world, Some(&mut maps));
    clicked(&mut c, &mut menu, 2, 0, input::SWAP);
    assert_eq!(inv.slots[36].0.as_ref().unwrap().item.name(), "minecraft:dirt");
    assert_eq!(slot_get(&menu, &inv, 2).item.name(), "minecraft:filled_map");
    assert!(maps.post_processed.is_empty());
}

#[test]
fn stale_merchant_result_is_rejected_by_every_take_route() {
    // `MerchantResultSlot.mayPickup` rejects a missing active offer
    // (`MerchantResultSlot`). The result can be stale in the menu
    // snapshot; no click route may hand it out without a payable offer.
    let world = test_world("stale-merchant");
    for (button, kind) in [
        (0, input::PICKUP),
        (0, input::QUICK_MOVE),
        (0, input::SWAP),
        (0, input::THROW),
        (1, input::THROW),
    ] {
        let mut inv = Inventory::default();
        let mut menu = merchant_menu(4);
        menu.locals[2] = to_slot(item("minecraft:emerald", 4));
        let mut c = ctx(&mut inv, &world, None);
        clicked(&mut c, &mut menu, 2, button, kind);
        assert!(carried(&menu).is_empty(), "kind {kind} produced a cursor stack");
        assert!(c.drops.iter().all(|(stack, _)| stack.is_empty()), "kind {kind} dropped the stale result");
        assert_eq!(slot_get(&menu, &inv, 2).count, 4, "kind {kind} removed the stale result");
        assert_eq!(inv.slots[36].0, None, "kind {kind} swapped the stale result into the hotbar");
    }
}

/// Playtest #21 fixture: the bookshelf offer sits BEFORE the P4 offer
/// (cobbled deepslate + emeralds -> Protection IV book). Selecting the
/// non-first offer must activate exactly that offer: its result in slot 2,
/// its costs consumed once on take, and the earlier offer untouched.
fn p4_offers() -> MerchantOffers {
    let mut book = item("minecraft:enchanted_book", 1);
    assert!(book
        .patch
        .set_named("stored_enchantments", DataComponent::Enchantments(vec![(0, 4)])));
    let mut offers = MerchantOffers::new();
    offers.push(MerchantOffer::new(
        ItemCost::new(item("minecraft:emerald", 1).item, 9),
        None,
        item("minecraft:bookshelf", 1),
        12,
        2,
        0.0,
    ));
    offers.push(MerchantOffer::new(
        ItemCost::new(item("minecraft:cobbled_deepslate", 1).item, 3),
        Some(ItemCost::new(item("minecraft:emerald", 1).item, 2)),
        book,
        4,
        10,
        0.0,
    ));
    offers
}

fn p4_menu() -> (Menu, Inventory) {
    let inv = Inventory::default();
    let menu = menus::merchant_menu(1, 2, p4_offers(), 5, 0, true, true);
    (menu, inv)
}

#[test]
fn merchant_nonfirst_p4_selection_takes_p4_not_the_earlier_bookshelf() {
    let world = test_world("merchant-p4");
    let (mut menu, mut inv) = p4_menu();
    menus::set_merchant_selection_hint(&mut menu, 1);
    slot_set(&mut menu, &mut inv, 0, item("minecraft:cobbled_deepslate", 3));
    slot_set(&mut menu, &mut inv, 1, item("minecraft:emerald", 2));
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    let result = slot_get(&menu, &inv, 2);
    assert_eq!(result.item.name(), "minecraft:enchanted_book", "slot 2 must show the selected P4 offer, not the earlier bookshelf");
    assert_eq!(result.count, 1);
    assert_eq!(
        result.patch.get_named("stored_enchantments"),
        Some(&DataComponent::Enchantments(vec![(0, 4)])),
        "the P4 (Protection IV) enchantments survive into the result slot"
    );
    assert_eq!(menu.merchant.as_ref().unwrap().active_offer, Some(1));
    {
        let mut c = ctx(&mut inv, &world, None);
        clicked(&mut c, &mut menu, 2, 0, input::PICKUP);
    }
    assert_eq!(carried(&menu).item.name(), "minecraft:enchanted_book");
    assert_eq!(carried(&menu).count, 1);
    assert!(slot_get(&menu, &inv, 0).is_empty(), "the cobbled cost is consumed exactly once");
    assert!(slot_get(&menu, &inv, 1).is_empty(), "the emerald cost is consumed exactly once");
    let state = menu.merchant.as_ref().unwrap();
    assert_eq!(state.offers.get(1).unwrap().uses, 1, "the traded offer is the P4 offer");
    assert_eq!(state.offers.get(0).unwrap().uses, 0, "the bookshelf offer was not traded");
    assert!(
        state.events.iter().any(|e| matches!(e, crate::MerchantEvent::Traded(1))),
        "the take records the non-first offer index"
    );
    assert!(
        !state.events.iter().any(|e| matches!(e, crate::MerchantEvent::Traded(0))),
        "no take of the earlier bookshelf offer was recorded"
    );
}

#[test]
fn merchant_nonfirst_p4_selection_accepts_reversed_payment_slots() {
    let world = test_world("merchant-p4-reversed");
    let (mut menu, mut inv) = p4_menu();
    menus::set_merchant_selection_hint(&mut menu, 1);
    // Emerald in slot 0, cobbled deepslate in slot 1: the reversed
    // `satisfiedBy` order must still activate the P4 offer.
    slot_set(&mut menu, &mut inv, 0, item("minecraft:emerald", 2));
    slot_set(&mut menu, &mut inv, 1, item("minecraft:cobbled_deepslate", 3));
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    assert_eq!(slot_get(&menu, &inv, 2).item.name(), "minecraft:enchanted_book");
    assert_eq!(menu.merchant.as_ref().unwrap().active_offer, Some(1));
    {
        let mut c = ctx(&mut inv, &world, None);
        clicked(&mut c, &mut menu, 2, 0, input::PICKUP);
    }
    assert_eq!(carried(&menu).item.name(), "minecraft:enchanted_book");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "the emerald cost is consumed from slot 0");
    assert!(slot_get(&menu, &inv, 1).is_empty(), "the cobbled cost is consumed from slot 1");
}

#[test]
fn merchant_nonfirst_selection_never_falls_back_to_an_earlier_offer() {
    // Payments that satisfy only the FIRST (bookshelf) offer while the
    // selection hint points at the P4 offer: vanilla's hint lookup does not
    // fall through to a scan, so slot 2 stays empty and nothing is takeable.
    let world = test_world("merchant-p4-hint");
    let (mut menu, mut inv) = p4_menu();
    menus::set_merchant_selection_hint(&mut menu, 1);
    slot_set(&mut menu, &mut inv, 0, item("minecraft:emerald", 9));
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    assert!(slot_get(&menu, &inv, 2).is_empty(), "no bookshelf result leaks into the P4 selection");
    assert_eq!(menu.merchant.as_ref().unwrap().active_offer, None);
    {
        let mut c = ctx(&mut inv, &world, None);
        clicked(&mut c, &mut menu, 2, 0, input::PICKUP);
    }
    assert!(carried(&menu).is_empty(), "the stale/foreign result cannot be taken");
    assert_eq!(slot_get(&menu, &inv, 0).count, 9, "insufficient-for-P4 payment is not consumed");
}

#[test]
fn merchant_exhausted_p4_offer_is_not_substituted_by_a_reversed_match() {
    // The P4 offer is satisfied but out of stock. Vanilla keeps it active
    // with an empty result; the reversed retry must not substitute another
    // offer that the same payments satisfy in reverse.
    let world = test_world("merchant-p4-exhausted");
    let (mut menu, mut inv) = p4_menu();
    {
        let offers = &mut menu.merchant.as_mut().unwrap().offers;
        offers.0[1].uses = offers.0[1].max_uses;
    }
    menus::set_merchant_selection_hint(&mut menu, 1);
    slot_set(&mut menu, &mut inv, 0, item("minecraft:cobbled_deepslate", 3));
    slot_set(&mut menu, &mut inv, 1, item("minecraft:emerald", 2));
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    assert!(slot_get(&menu, &inv, 2).is_empty(), "an out-of-stock offer shows no takeable result");
    assert_eq!(
        menu.merchant.as_ref().unwrap().active_offer,
        Some(1),
        "the exhausted hint offer stays active instead of a reversed substitution"
    );
    {
        let mut c = ctx(&mut inv, &world, None);
        clicked(&mut c, &mut menu, 2, 0, input::PICKUP);
    }
    assert!(carried(&menu).is_empty(), "the exhausted P4 offer cannot be taken");
    assert_eq!(slot_get(&menu, &inv, 0).count, 3, "payments are not consumed by an exhausted offer");
    assert_eq!(slot_get(&menu, &inv, 1).count, 2, "payments are not consumed by an exhausted offer");
}

/// Grindstone result pickup: `GrindstoneMenu.onTake` consumes the input and
/// reports the XP sink once (the server turns it into an orb at the stone).
#[test]
fn grindstone_pickup_take_reports_the_xp_award_once() {
    let world = test_world("grindstone-pickup");
    let mut inv = Inventory::default();
    let mut menu = menus::grindstone_menu(POS, 7);
    let mut pick = item("minecraft:diamond_pickaxe", 1);
    let eff = mc_rules::enchant::registry().id_of("minecraft:efficiency").expect("efficiency");
    pick.patch.set_named("enchantments", DataComponent::Enchantments(vec![(eff, 3)]));
    slot_set(&mut menu, &mut inv, 0, pick.clone());
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    assert_eq!(slot_get(&menu, &inv, 2).item.name(), "minecraft:diamond_pickaxe", "disenchant result");
    let mut rng = mc_random::LegacyRandomSource::new(31);
    let expected = crate::enchant::grindstone_experience_amount(
        mc_rules::enchant::registry(),
        &pick,
        &empty_stack(),
        &mut |bound| if bound > 0 { rng.next_int_bound(bound) } else { 0 },
    );
    assert!(expected > 0, "efficiency III pays a positive award");
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::PICKUP);
    assert_eq!(c.xp_award, expected, "the pickup reports the grindstone award once");
    assert_eq!(c.xp_drain, 0, "the grindstone never drains levels");
    assert_eq!(carried(&menu).item.name(), "minecraft:diamond_pickaxe", "the result lands on the cursor");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "the input is consumed by the take");
}

/// Grindstone result shift-click: the same award fires once and the result
/// moves into the player inventory.
#[test]
fn grindstone_shift_take_reports_the_xp_award_once() {
    let world = test_world("grindstone-shift");
    let mut inv = Inventory::default();
    let mut menu = menus::grindstone_menu(POS, 8);
    let mut pick = item("minecraft:diamond_pickaxe", 1);
    let eff = mc_rules::enchant::registry().id_of("minecraft:efficiency").expect("efficiency");
    pick.patch.set_named("enchantments", DataComponent::Enchantments(vec![(eff, 3)]));
    slot_set(&mut menu, &mut inv, 0, pick.clone());
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    assert_eq!(slot_get(&menu, &inv, 2).item.name(), "minecraft:diamond_pickaxe", "disenchant result");
    let mut rng = mc_random::LegacyRandomSource::new(31);
    let expected = crate::enchant::grindstone_experience_amount(
        mc_rules::enchant::registry(),
        &pick,
        &empty_stack(),
        &mut |bound| if bound > 0 { rng.next_int_bound(bound) } else { 0 },
    );
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::QUICK_MOVE);
    assert_eq!(c.xp_award, expected, "the shift-take reports the award once");
    assert_eq!(c.xp_drain, 0, "the grindstone never drains levels");
    assert!(carried(&menu).is_empty(), "shift-click leaves the cursor empty");
    assert!(slot_get(&menu, &inv, 2).is_empty(), "the result slot is cleared");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "the input is consumed by the take");
    assert!(
        inv.slots[9..45].iter().any(|s| s.0.as_ref().is_some_and(|st| st.item.name() == "minecraft:diamond_pickaxe")),
        "the disenchanted pickaxe moved into the player inventory"
    );
}

/// A curse-only disenchant keeps the curse on the result and pays no XP.
#[test]
fn grindstone_curse_only_take_reports_no_xp() {
    let world = test_world("grindstone-curse");
    let mut inv = Inventory::default();
    let mut menu = menus::grindstone_menu(POS, 9);
    let mut elytra = item("minecraft:elytra", 1);
    let curse = mc_rules::enchant::registry().id_of("minecraft:vanishing_curse").expect("vanishing curse");
    elytra.patch.set_named("enchantments", DataComponent::Enchantments(vec![(curse, 1)]));
    slot_set(&mut menu, &mut inv, 0, elytra);
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    assert_eq!(slot_get(&menu, &inv, 2).item.name(), "minecraft:elytra", "the cursed result is shown");
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::PICKUP);
    assert_eq!(c.xp_award, 0, "curse-only disenchant pays no XP");
    assert_eq!(c.xp_drain, 0, "the grindstone never drains levels");
    assert_eq!(carried(&menu).item.name(), "minecraft:elytra", "the cursed elytra is still handed out");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "the input is consumed by the take");
}

/// Merging two damaged unenchanted tools pays no XP.
#[test]
fn grindstone_unenchanted_merge_take_reports_no_xp() {
    let world = test_world("grindstone-merge");
    let mut inv = Inventory::default();
    let mut menu = menus::grindstone_menu(POS, 10);
    let mut a = item("minecraft:diamond_sword", 1);
    let mut b = item("minecraft:diamond_sword", 1);
    a.patch.set_named("damage", DataComponent::Int(100));
    b.patch.set_named("damage", DataComponent::Int(100));
    slot_set(&mut menu, &mut inv, 0, a);
    slot_set(&mut menu, &mut inv, 1, b);
    {
        let mut c = ctx(&mut inv, &world, None);
        menus::slots_changed(&mut c, &mut menu);
    }
    assert_eq!(slot_get(&menu, &inv, 2).item.name(), "minecraft:diamond_sword", "the merged result is shown");
    let mut c = ctx(&mut inv, &world, None);
    clicked(&mut c, &mut menu, 2, 0, input::QUICK_MOVE);
    assert_eq!(c.xp_award, 0, "an unenchanted repair merge pays no XP");
    assert_eq!(c.xp_drain, 0, "the grindstone never drains levels");
    assert!(slot_get(&menu, &inv, 0).is_empty(), "the first input is consumed");
    assert!(slot_get(&menu, &inv, 1).is_empty(), "the second input is consumed");
    assert!(
        inv.slots[9..45].iter().any(|s| s.0.as_ref().is_some_and(|st| st.item.name() == "minecraft:diamond_sword")),
        "the merged sword moved into the player inventory"
    );
}
