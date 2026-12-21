//! Menu factories + per-menu behavior, ported from vanilla 26.1 menus.
//!
//! Vanilla anchors: `InventoryMenu`, `CraftingMenu`,
//! `ChestMenu` (generic containers), `EnchantmentMenu`,
//! `ItemCombinerMenu` + `AnvilMenu` + `SmithingMenu`,
//! `GrindstoneMenu`, `AbstractContainerMenu` (`moveItemStackTo`,
//! `quickMoveStack` dispatch per menu).

use mc_data::math::BlockPos;
use mc_protocol::item::{ItemStack, MerchantOffers};
use uuid::Uuid;

use crate::click::{move_item_stack_to, slot_set_notify, MenuCtx};
use crate::recipes;
use crate::{
    empty_stack, slot_get, slot_max_stack, slot_set, split, to_slot, Inventory, Menu, MenuKind, MenuSlot,
    MerchantEvent, MerchantState, SlotKind,
};


// ---------------------------------------------------------------------------
// Local helpers
// ---------------------------------------------------------------------------

fn remote_unknown(n: usize) -> Vec<crate::RemoteSlot> {
    (0..n).map(|_| crate::RemoteSlot::Unknown).collect()
}

/// Attach the 36 player slots (main rows then hotbar, flats 9..45) after the
/// local part of a menu — vanilla `addStandardInventorySlots` order.
pub(crate) fn add_player_slots(menu: &mut Menu) {
    for flat in 9..45 {
        menu.slots.push(MenuSlot::inv(flat));
    }
}

pub(crate) fn finish_open(menu: &mut Menu, kind: MenuKind, id: i32, locals_n: usize, data_n: usize) {
    menu.id = id;
    menu.kind = kind;
    menu.locals = vec![mc_protocol::item::Slot::default(); locals_n];
    menu.backing_items = [None, None];
    menu.carried = mc_protocol::item::Slot::default();
    menu.remote_slots = remote_unknown(menu.slots.len());
    menu.remote_carried = crate::RemoteSlot::Unknown;
    menu.last_locals = vec![mc_protocol::item::Slot::default(); locals_n];
    menu.state_id = 0;
    menu.data = vec![0; data_n];
    menu.remote_data = vec![0; data_n];
    menu.qc_status = 0;
    menu.qc_type = 0;
    menu.qc_slots.clear();
    menu.inputs_dirty = false;
    menu.pending_result_sends.clear();
    menu.suppress_remote = false;
    menu.anvil_name = None;
    menu.only_renaming = false;
    menu.repair_item_count_cost = 0;
    menu.selected_input_item = u16::MAX;
    menu.loom_patterns.clear();
    menu.merchant = None;
}

// ---------------------------------------------------------------------------
// Factories
// ---------------------------------------------------------------------------

/// `CraftingMenu` — opened at a crafting table; 0 result, 1-9 grid,
/// then the 36 player slots.
pub fn crafting_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::CraftResult));
    for i in 1..10 {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Crafting { pos }, id, 10, 0);
    menu
}

/// Chest / generic 9xN menu — chest contents in `locals[0..size]`,
/// then the 36 player slots.
pub fn chest_menu(pos: BlockPos, pos2: Option<BlockPos>, id: i32, rows: i32, contents: Vec<ItemStack>) -> Menu {
    let size = (rows as usize * 9).max(contents.len());
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..size {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Chest { pos, pos2, rows }, id, size, 0);
    // Snapshot chest contents into locals.
    for (i, stack) in contents.into_iter().enumerate().take(size) {
        if !stack.is_empty() {
            menu.locals[i] = to_slot(stack);
        }
    }
    menu
}

/// Vehicle-backed chest menu (`AbstractChestBoat` / `MinecartChest`):
/// `generic_9x(rows)` shape with the entity's item stacks mirrored into locals.
pub fn entity_chest_menu(entity: i32, id: i32, rows: i32, contents: Vec<ItemStack>) -> Menu {
    let size = (rows as usize * 9).max(contents.len());
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..size {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::EntityChest { entity, rows }, id, size, 0);
    for (i, stack) in contents.into_iter().enumerate().take(size) {
        if !stack.is_empty() {
            menu.locals[i] = to_slot(stack);
        }
    }
    menu
}

/// `MinecartHopper.createMenu` uses `HopperMenu` over the cart's five slots
pub fn entity_hopper_menu(entity: i32, id: i32, contents: Vec<ItemStack>) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..5 {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::EntityHopper { entity }, id, 5, 0);
    fill_locals(&mut menu, contents, 5);
    menu
}

/// Horse-family mount inventory
/// local 0 = saddle equipment, local 1 = body
/// armor, locals 2..2+storage.len() = the mount
/// inventory, then the player slots.
pub fn mount_inventory_menu(
    entity: i32,
    mount_type: &'static str,
    id: i32,
    storage: Vec<ItemStack>,
    saddle: ItemStack,
    armor: ItemStack,
) -> Menu {
    let storage_len = storage.len();
    let mut menu = Menu::inventory();
    menu.slots.clear();
    // Slot 0: the saddle equipment slot — an `ArmorSlot` over
    // `Mob.createEquipmentSlotContainer(SADDLE)`: only a stack
    // whose `equippable` targets SADDLE and accepts this mount, at most one
    // (`ArmorSlot.mayPlace`/`getMaxStackSize`).
    menu.slots.push(MenuSlot::local_max(
        0,
        SlotKind::MountEquip(mc_protocol::item::EquipmentSlot::Saddle),
        1,
    ));
    // Slot 1: the body armor slot.
    menu.slots.push(MenuSlot::local_max(
        1,
        SlotKind::MountEquip(mc_protocol::item::EquipmentSlot::Body),
        1,
    ));
    // Slots 2..2+inventorySize: the storage.
    for i in 0..storage_len {
        menu.slots.push(MenuSlot::local(2 + i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    let size = 2 + storage_len;
    finish_open(&mut menu, MenuKind::MountInventory { entity, mount_type }, id, size, 0);
    if !saddle.is_empty() {
        menu.locals[0] = to_slot(saddle);
    }
    if !armor.is_empty() {
        menu.locals[1] = to_slot(armor);
    }
    for (i, stack) in storage.into_iter().enumerate() {
        if !stack.is_empty() {
            menu.locals[2 + i] = to_slot(stack);
        }
    }
    menu
}

/// Mode-owned GUI menu (`generic_9xN`, `ChestMenu` shape without a block):
/// `items` are `(slot, stack)` writes into the top grid; every top-grid
/// click is mode-intercepted (`handle_container_click` → `on_gui_click`)
/// before the click engine runs, so `locals` are never mutated directly.
pub fn gui_menu(id: i32, rows: i32, items: &[(i32, ItemStack)]) -> Menu {
    let size = (rows.clamp(1, 6) as usize) * 9;
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..size {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Gui { rows }, id, size, 0);
    for (slot, stack) in items {
        let i = *slot as usize;
        if i < size && !stack.is_empty() {
            menu.locals[i] = to_slot(stack.clone());
        }
    }
    menu
}

/// Free-placement `generic_9xN` menu (`MenuKind::FreeGui`, the UHC custom
/// start-items editor): like [`gui_menu`] the top grid is menu-local storage
/// with player slots below, but clicks are NOT intercepted by the mode
/// wholesale — the click engine moves items between `locals` and the player
/// inventory exactly like a chest, and the mode protects only its action
/// slots (`CustomStartItemsEditor`'s toggle/clear/back). `items` are the
/// current contents of the grid.
pub fn free_gui_menu(id: i32, rows: i32, items: &[(i32, ItemStack)], kinds: &[(usize, SlotKind)]) -> Menu {
    let size = (rows.clamp(1, 6) as usize) * 9;
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..size {
        let kind = kinds.iter().find(|(slot, _)| *slot == i).map_or(SlotKind::Normal, |(_, kind)| *kind);
        let slot = match kind {
            SlotKind::Armor(_) => MenuSlot::local_max(i, kind, 1),
            _ => MenuSlot::local(i, kind),
        };
        menu.slots.push(slot);
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::FreeGui { rows }, id, size, 0);
    for (slot, stack) in items {
        let i = *slot as usize;
        if i < size && !stack.is_empty() {
            menu.locals[i] = to_slot(stack.clone());
        }
    }
    menu
}

/// Shared per-team inventory (`TeamInventoryScen`'s `/ti` GUI) — the
/// `generic_9xN` `ChestMenu` shape without a block, like [`gui_menu`].
/// Clicks are NOT intercepted, so the click engine moves items between the
/// player inventory and the team inventory. The `locals` are a per-viewer
/// cache of the host's authoritative team store: every accepted click writes
/// through to it (`team_inventory_sync(…, false)` at the end of
/// `handle_container_click`, and `gui.set-item`), a viewer refreshes from it
/// once per tick and at the start of each click, and a CLOSE writes nothing
/// (Java parity: the menu is the team's own live `Inventory`, so no viewer
/// copy can be written back). `items` are `(slot, stack)` writes into the top
/// grid (the team's current contents).
pub fn team_inventory_menu(
    id: i32,
    team: Uuid,
    rows: i32,
    items: &[(i32, ItemStack)],
) -> Menu {
    let size = (rows.clamp(1, 6) as usize) * 9;
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..size {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::TeamInventory { team, rows }, id, size, 0);
    for (slot, stack) in items {
        let i = *slot as usize;
        if i < size && !stack.is_empty() {
            menu.locals[i] = to_slot(stack.clone());
        }
    }
    menu
}

/// `EnchantmentMenu` — slot 0 = item, slot 1 = lapis, then player slots.
/// 10 data slots: costs 0-2, seed 3, enchantClue 4-6, levelClue 7-9
pub fn enchant_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local_max(0, SlotKind::EnchantItem, 1));
    menu.slots.push(MenuSlot::local(1, SlotKind::Lapis));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Enchant { pos }, id, 2, 10);
    menu
}

/// `AnvilMenu` — inputs 0,1, result 2, then player slots. 1 data slot
/// (cost).
pub fn anvil_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::Normal));
    menu.slots.push(MenuSlot::local(1, SlotKind::Normal));
    menu.slots.push(MenuSlot::local(2, SlotKind::CombinerResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Anvil { pos }, id, 3, 1);
    menu
}

/// `SmithingMenu` — template/base/addition 0-2, result 3, then player slots.
/// 1 extra data-ish slot is not needed (SmithingMenu result only).
pub fn smithing_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::SmithingTemplate));
    menu.slots.push(MenuSlot::local(1, SlotKind::SmithingBase));
    menu.slots.push(MenuSlot::local(2, SlotKind::SmithingAddition));
    menu.slots.push(MenuSlot::local(3, SlotKind::CombinerResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Smithing { pos }, id, 4, 1);
    menu
}

/// `GrindstoneMenu` — inputs 0,1, result 2, then player slots.
pub fn grindstone_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::GrindstoneInput));
    menu.slots.push(MenuSlot::local(1, SlotKind::GrindstoneInput));
    menu.slots.push(MenuSlot::local(2, SlotKind::CombinerResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Grindstone { pos }, id, 3, 0);
    menu
}

/// `FurnaceMenu`/`BlastFurnaceMenu`/`SmokerMenu` — ingredient 0, fuel 1,
/// result 2, then player slots; 4 data slots (lit time/duration, cook
/// progress/total).
pub fn furnace_menu(pos: BlockPos, kind: crate::FurnaceKind, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::Normal));
    menu.slots.push(MenuSlot::local(1, SlotKind::FurnaceFuel));
    menu.slots.push(MenuSlot::local(2, SlotKind::FurnaceResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Furnace { pos, kind }, id, 3, 4);
    menu
}

/// `ShulkerBoxMenu` — 27 contents slots (locals) + 36 player slots
pub fn shulker_menu(pos: BlockPos, id: i32, contents: Vec<ItemStack>) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..27 {
        menu.slots.push(MenuSlot::local(i, SlotKind::ShulkerBox));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Shulker { pos }, id, 27, 0);
    for (i, stack) in contents.into_iter().enumerate().take(27) {
        if !stack.is_empty() {
            menu.locals[i] = to_slot(stack);
        }
    }
    menu
}

/// Copy a container's contents into the first `size` locals (empties stay
/// empty), the same snapshot the chest and shulker factories use.
fn fill_locals(menu: &mut Menu, contents: Vec<ItemStack>, size: usize) {
    for (i, stack) in contents.into_iter().enumerate().take(size) {
        if !stack.is_empty() {
            menu.locals[i] = to_slot(stack);
        }
    }
}

/// `HopperMenu`: 5 hopper slots (`x=44+i*18`,
/// `y=20`), then the 36 player slots (`addStandardInventorySlots(inventory,
/// 8, 51)`). Quick-move is the chest shape.
pub fn hopper_menu(pos: BlockPos, id: i32, contents: Vec<ItemStack>) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..5 {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Hopper { pos }, id, 5, 0);
    fill_locals(&mut menu, contents, 5);
    menu
}

/// `DispenserMenu`: 9 contents slots in a 3x3
/// (`x=62, y=17`), then the 36 player slots (`addStandardInventorySlots(
/// inventory, 8, 84)`). The dispenser and the dropper share this menu.
pub fn dispenser_menu(pos: BlockPos, id: i32, contents: Vec<ItemStack>) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..9 {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Dispenser { pos }, id, 9, 0);
    fill_locals(&mut menu, contents, 9);
    menu
}

/// `CrafterMenu.addSlots`: the 3x3 `CrafterSlot`
/// grid (menu slots 0-8), the 36 player slots (9-44), then the result
/// (`NonInteractiveResultSlot`, 45). Data 0-8 is the disabled mask (1 =
/// disabled) and data 9 is `triggered`, the `containerData` layout of
/// `CrafterBlockEntity`.
pub fn crafter_menu(pos: BlockPos, id: i32, contents: Vec<ItemStack>, disabled: [bool; 9], triggered: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..9 {
        menu.slots.push(MenuSlot::local(i, SlotKind::CrafterSlot));
    }
    add_player_slots(&mut menu);
    menu.slots.push(MenuSlot::local(9, SlotKind::CrafterResult));
    finish_open(&mut menu, MenuKind::Crafter { pos }, id, 10, 10);
    fill_locals(&mut menu, contents, 9);
    for (i, off) in disabled.iter().enumerate() {
        menu.data[i] = i32::from(*off);
    }
    menu.data[9] = triggered;
    menu
}

/// `EnderChestMenu` — 27 slots backed by the player's `EnderItems`
/// (`PlayerEnderChestContainer`; contents live on the player, not a block).
pub fn ender_chest_menu(pos: BlockPos, id: i32, contents: Vec<ItemStack>) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    for i in 0..27 {
        menu.slots.push(MenuSlot::local(i, SlotKind::Normal));
    }
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::EnderChest { pos }, id, 27, 0);
    for (i, stack) in contents.into_iter().enumerate().take(27) {
        if !stack.is_empty() {
            menu.locals[i] = to_slot(stack);
        }
    }
    menu
}

/// `StonecutterMenu` — input 0, result 1, then player slots; 1 data slot
/// (`selectedRecipeIndex`, 86).
pub fn stonecutter_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::Normal));
    menu.slots.push(MenuSlot::local(1, SlotKind::StonecutterResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Stonecutter { pos }, id, 2, 1);
    // `StonecutterMenu.input` starts as `ItemStack.EMPTY`: an empty input is no change.
    menu.selected_input_item = mc_data::item::Item::AIR.0;
    menu
}

/// `LoomMenu` — banner 0, dye 1, pattern 2, result 3, then player slots;
/// 1 data slot (`selectedBannerPatternIndex`).
pub fn loom_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::LoomBanner));
    menu.slots.push(MenuSlot::local(1, SlotKind::LoomDye));
    menu.slots.push(MenuSlot::local(2, SlotKind::LoomPattern));
    menu.slots.push(MenuSlot::local(3, SlotKind::LoomResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Loom { pos }, id, 4, 1);
    menu
}

/// `CartographyTableMenu` — map 0, additional 1, result 2, then player
/// slots; no data slots ( has no `addDataSlot`).
pub fn cartography_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::CartographyMap));
    menu.slots.push(MenuSlot::local(1, SlotKind::CartographyAdditional));
    menu.slots.push(MenuSlot::local(2, SlotKind::CartographyResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Cartography { pos }, id, 3, 0);
    menu
}

/// `MerchantMenu` — payment slots 0/1, result 2,
/// then the 36 player slots. The trader's `MerchantOffers` snapshot lives in
/// [`Menu::merchant`]; the server writes every take back to the trader
/// entity and can re-sync the list with [`set_merchant_offers`].
pub fn merchant_menu(
    id: i32,
    entity_id: i32,
    offers: MerchantOffers,
    villager_level: i32,
    villager_xp: i32,
    show_progress: bool,
    can_restock: bool,
) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local(0, SlotKind::Normal));
    menu.slots.push(MenuSlot::local(1, SlotKind::Normal));
    menu.slots.push(MenuSlot::local(2, SlotKind::MerchantResult));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Merchant { entity_id }, id, 3, 0);
    menu.merchant = Some(MerchantState {
        entity_id,
        offers,
        selection_hint: 0,
        active_offer: None,
        future_xp: 0,
        villager_xp,
        villager_level,
        events: Vec::new(),
        can_restock,
        show_progress,
    });
    // Opening runs no `updateSellItem` call in vanilla (`MerchantMenu`'s
    // constructor only adds slots), so no trade-updated event is recorded.
    merchant_update_sell_item(&mut menu, false);
    menu
}

/// Replace the menu's offer snapshot (server-side re-sync after a trade or
/// restock) and refresh the result slot. Vanilla's restock resend
/// (`Villager.resendOffersToTradingPlayer`) never calls `updateSellItem`, so
/// this records no trade-updated event.
pub fn set_merchant_offers(menu: &mut Menu, offers: MerchantOffers, villager_xp: i32, villager_level: i32) {
    if let Some(state) = menu.merchant.as_mut() {
        state.offers = offers;
        state.villager_xp = villager_xp;
        state.villager_level = villager_level;
    }
    merchant_update_sell_item(menu, false);
}

/// `MerchantMenu.setSelectionHint` → `MerchantContainer.setSelectionHint`
/// which runs
/// `updateSellItem`.
pub fn set_merchant_selection_hint(menu: &mut Menu, hint: i32) {
    if let Some(state) = menu.merchant.as_mut() {
        state.selection_hint = hint;
    }
    merchant_update_sell_item(menu, true);
}

/// `MerchantContainer.updateSellItem`.
/// `notify` is true for the calls vanilla makes from `updateSellItem` itself
/// (slots changed, selection hint, payment `setItem`); the offer-list re-sync
/// does not reach `notifyTradeUpdated`, so it passes false.
fn merchant_update_sell_item(menu: &mut Menu, notify: bool) {
    let Some(state) = menu.merchant.as_ref() else { return };
    let first_empty = menu.locals[0].0.as_ref().map(|s| s.is_empty()).unwrap_or(true);
    let (buy_a, buy_b) = if first_empty {
        (crate::slot_item(&menu.locals[1]), empty_stack())
    } else {
        (crate::slot_item(&menu.locals[0]), crate::slot_item(&menu.locals[1]))
    };
    if buy_a.is_empty() {
        menu.locals[2] = mc_protocol::item::Slot(None);
        if let Some(state) = menu.merchant.as_mut() {
            state.future_xp = 0;
            state.active_offer = None;
        }
        // `if (buyA.isEmpty()) { … return }`:
        // no `notifyTradeUpdated` on this path.
        return;
    }
    let hint = state.selection_hint;
    let mut idx = merchant_recipe_for(&state.offers, &buy_a, &buy_b, hint);
    if idx.is_none() {
        // Vanilla retries the reversed payment order only when the forward
        // recipe lookup found nothing (`MerchantContainer.updateSellItem`):
        // a satisfied-but-exhausted hint offer stays active (shown out of
        // stock) instead of being substituted by a different offer that
        // merely matches the payments in reverse.
        idx = merchant_recipe_for(&state.offers, &buy_b, &buy_a, hint);
    }
    let out_of_stock = idx.map(|i| state.offers.get(i).map(|o| o.is_out_of_stock()).unwrap_or(true));
    match idx {
        Some(i) if out_of_stock != Some(true) => {
            let result = state.offers.get(i).map(|o| o.assemble()).unwrap_or_else(empty_stack);
            let xp = state.offers.get(i).map(|o| o.xp).unwrap_or(0);
            if let Some(state) = menu.merchant.as_mut() {
                state.active_offer = Some(i);
                state.future_xp = xp;
            }
            menu.locals[2] = to_slot(result);
        }
        other => {
            if let Some(state) = menu.merchant.as_mut() {
                state.active_offer = other;
                state.future_xp = 0;
            }
            menu.locals[2] = mc_protocol::item::Slot(None);
        }
    }
    // `this.merchant.notifyTradeUpdated(this.getItem(2))`
    // the result's emptiness picks
    // `VILLAGER_YES`/`VILLAGER_NO` on the server.
    if notify {
        let has_result = !crate::slot_item(&menu.locals[2]).is_empty();
        if let Some(state) = menu.merchant.as_mut() {
            state.events.push(MerchantEvent::TradeUpdated(has_result));
        }
    }
}

/// `MerchantOffers.getRecipeFor` returning the offer index
fn merchant_recipe_for(offers: &MerchantOffers, buy_a: &ItemStack, buy_b: &ItemStack, hint: i32) -> Option<usize> {
    if hint > 0 && (hint as usize) < offers.len() {
        let offer = offers.get(hint as usize)?;
        return if offer.satisfied_by(buy_a, buy_b) { Some(hint as usize) } else { None };
    }
    offers.iter().position(|o| o.satisfied_by(buy_a, buy_b))
}

/// `MerchantResultSlot.onTake`: when
/// `offer.take` consumes the payments (either order), record `Traded(index)`
/// (`merchant.notifyTrade`, which runs `offer.increaseUses()` on the live
/// offer — mirrored in the snapshot so the next stock check in the same
/// click sees it), then the two payment `setItem`s each run `updateSellItem`
/// (`MerchantContainer.setItem`).
fn merchant_on_take(ctx: &mut MenuCtx, menu: &mut Menu) {
    let Some(state) = menu.merchant.as_ref() else { return };
    let Some(idx) = state.active_offer else { return };
    let Some(offer) = state.offers.get(idx).cloned() else { return };
    let mut buy_a = crate::slot_item(&menu.locals[0]);
    let mut buy_b = crate::slot_item(&menu.locals[1]);
    if offer.take(&mut buy_a, &mut buy_b) || offer.take(&mut buy_b, &mut buy_a) {
        if let Some(state) = menu.merchant.as_mut() {
            if let Some(live) = state.offers.0.get_mut(idx) {
                live.uses += 1;
            }
            state.events.push(MerchantEvent::Traded(idx));
        }
        menu.locals[0] = to_slot(buy_a);
        merchant_update_sell_item(menu, true);
        menu.locals[1] = to_slot(buy_b);
        merchant_update_sell_item(menu, true);
    }
    let _ = ctx;
}

// ---------------------------------------------------------------------------
// Slot behavior overrides (`Slot` subclasses per menu kind)
// ---------------------------------------------------------------------------
/// `Slot.mayPlace` extra gates beyond `mod.rs::slot_may_place` — armor-slot
/// equippable test and lapis etc. are in mod.rs; here we route combiner
/// inputs by menu.
pub fn slot_may_place_menu(menu: &Menu, index: usize, stack: &ItemStack) -> bool {
    // mod.rs::slot_may_place does the kind-specific work; keep one entry.
    crate::slot_may_place(menu, index, stack)
}

/// `Slot.mayPickup` gate: anvil result needs XP ≥ cost (ItemCombinerMenu
/// ); armor binding-curse handled in mod.rs.
pub fn slot_may_pickup_menu(menu: &Menu, inv: &Inventory, index: usize, xp_level: i32, creative: bool) -> bool {
    let kind = menu.slots[index].kind;
    if kind == SlotKind::CombinerResult {
        if let MenuKind::Anvil { .. } = menu.kind {
            let cost = menu.data.first().copied().unwrap_or(0);
            return (creative || xp_level >= cost) && cost > 0;
        }
    }
    // `MerchantResultSlot.mayPickup` (new in
    // 26.3): the result may only be taken while the ACTIVE offer is still
    // satisfied by the two buy slots — in either order, because
    // `MerchantOffer.satisfiedBy` is called both ways round. 26.2 relied on the
    // menu's `updateSellItem` alone, so a stale result (the player rearranged
    // the payment) stayed takeable.
    if kind == SlotKind::MerchantResult && matches!(menu.kind, MenuKind::Merchant { .. }) {
        let offer = menu.merchant.as_ref().and_then(|state| {
            state.active_offer.and_then(|idx| state.offers.0.get(idx))
        });
        let Some(offer) = offer else {
            // `slots.getActiveOffer() == null` → `mayPickup` false.
            return false;
        };
        let buy_a = crate::slot_item(&menu.locals[0]);
        let buy_b = crate::slot_item(&menu.locals[1]);
        if !(offer.satisfied_by(&buy_a, &buy_b) || offer.satisfied_by(&buy_b, &buy_a)) {
            return false;
        }
    }
    crate::slot_may_pickup(menu, inv, index, creative, xp_level)
}

/// `AbstractContainerMenu.canDragTo` per menu — Smithing excludes the result
/// slot (SmithingMenu overrides rely on input-place gates; we keep the
/// default `true` everywhere and rely on `mayPlace`).
pub fn can_drag_to(menu: &Menu, index: usize) -> bool {
    menu.slots
        .get(index)
        .is_some_and(|slot| slot.kind != SlotKind::Placeholder)
}

/// `canTakeItemForPickAll` overrides: `target.container!= this.resultSlots && super` for the
/// player inventory, crafting ( override),
/// smithing, stonecutter and
/// cartography, each excluding its own result slot.
/// Merchant never picks all. Loom and the other combiners keep
/// the default `true`.
pub fn can_take_for_pick_all(menu: &Menu, index: usize) -> bool {
    let Some(slot) = menu.slots.get(index) else {
        return false;
    };
    if slot.kind == SlotKind::Placeholder {
        return false;
    }
    let result = match menu.kind {
        MenuKind::Merchant { .. } => return false,
        // FreeGui top-grid slots may contain plugin-protected action buttons that
        // `on_gui_click` guards only on the clicked slot; never sweep them on a
        // double-click originating from the player inventory.
        MenuKind::FreeGui { .. } => return index >= menu.locals.len(),
        MenuKind::Player | MenuKind::Crafting { .. } => SlotKind::CraftResult,
        MenuKind::Smithing { .. } => SlotKind::CombinerResult,
        MenuKind::Stonecutter { .. } => SlotKind::StonecutterResult,
        MenuKind::Cartography { .. } => SlotKind::CartographyResult,
        _ => return true,
    };
    slot.kind != result
}

/// `Slot.onTake` dispatch — result-slot consumption. XP cost/award flows into
/// the `ctx` sinks for the caller to apply to the player (`AnvilMenu.onTake`:
/// `giveExperienceLevels(-cost)`; the grindstone award becomes an orb at the
/// workstation).
pub fn on_take(ctx: &mut MenuCtx, menu: &mut Menu, index: usize, taken: &ItemStack) {
    let kind = menu.slots[index].kind;
    let (drain, award) = match kind {
        // `MerchantResultSlot.onTake`.
        SlotKind::MerchantResult => {
            merchant_on_take(ctx, menu);
            (0, 0)
        }
        SlotKind::CraftResult => {
            consume_craft_grid(ctx, menu);
            (0, 0)
        }
        SlotKind::CombinerResult => combiner_on_take(ctx, menu, taken),
        SlotKind::StonecutterResult => {
            // `StonecutterMenu.resultSlot.onTake`:
            // `carried.onCraftedBy(player, carried.getCount())` banks
            // `Stats.ITEM_CRAFTED` for the taken stack, then
            // `resultContainer.awardUsedRecipes(player, [input])`, then
            // `inputSlot.remove(1)`, which runs `slotsChanged`
            // (an emptied input resets the selection and the result),
            // then a remaining input re-assembles the selected recipe.
            // `taken` is the stack the slot handed out (the whole take, or the
            // leftover after a quick-move) — exactly vanilla's `carried`.
            if !taken.is_empty() {
                ctx.crafted_items.push((taken.item.name().to_string(), taken.count));
            }
            let cur = crate::slot_get(menu, ctx.inv, 0);
            let sel = menu.data.first().copied().unwrap_or(-1);
            if sel >= 0 && !cur.is_empty() {
                if let Some(recipe) = crate::stonecutting::select_by_input(&cur).get(sel as usize) {
                    ctx.crafted.push((recipe.id.to_string(), vec![cur.clone()]));
                }
            }
            if !cur.is_empty() {
                let mut c = cur;
                split(&mut c, 1);
                crate::slot_set(menu, ctx.inv, 0, c);
            }
            slots_changed(ctx, menu);
            let input = crate::slot_get(menu, ctx.inv, 0);
            if !input.is_empty() {
                stonecutter_setup_result(menu, &input);
            }
            (0, 0)
        }
        SlotKind::LoomResult => {
            // `LoomMenu.resultSlot.onTake`: consume
            // banner+dye; clear the selection when either ran out.
            for i in [0usize, 1] {
                let cur = crate::slot_get(menu, ctx.inv, i);
                if !cur.is_empty() {
                    let mut c = cur;
                    split(&mut c, 1);
                    crate::slot_set(menu, ctx.inv, i, c);
                }
            }
            if crate::slot_get(menu, ctx.inv, 0).is_empty()
                || crate::slot_get(menu, ctx.inv, 1).is_empty()
            {
                menu.data[0] = -1;
            }
            (0, 0)
        }
        SlotKind::CartographyResult => {
            // `CartographyTableMenu.resultSlot.onTake`:
            // consume map+additional; the take sound is the server glue's (`cartography_take_pending`).
            for i in [0usize, 1] {
                let cur = crate::slot_get(menu, ctx.inv, i);
                if !cur.is_empty() {
                    let mut c = cur;
                    split(&mut c, 1);
                    crate::slot_set(menu, ctx.inv, i, c);
                }
            }
            menu.cartography_take_pending = true;
            cartography_setup(ctx, menu);
            (0, 0)
        }
        // `BrewingStandMenu.PotionSlot.onTake`: a taken stack with a
        // `potion_contents` component (patched, or the potion items' default) raises `brewed_potion`.
        SlotKind::BrewingPotion => {
            if let Some(potion) = crate::brewing::brewed_potion_of(taken) {
                ctx.potions_taken.push(potion);
            }
            (0, 0)
        }
        _ => (0, 0),
    };
    ctx.xp_drain += drain;
    ctx.xp_award += award;
}

/// `ResultSlot.onTake`: consume the craft grid per the recipe the result came
/// from. The writes run in vanilla's order and each one notifies the result (`notify_craft_grid`, as
/// `TransientCraftingContainer` does): a cell that held an item loses one (`removeItem(slot, 1)`), then its
/// remainder is written into the cell (`setItem`) unless it goes to the inventory, which writes no grid cell.
/// The result is therefore recomputed mid-take, which the doClick repeat loop reads.
fn consume_craft_grid(ctx: &mut MenuCtx, menu: &mut Menu) {
    let Some((w, h)) = craft_grid_shape(menu) else { return };
    let raw: Vec<ItemStack> = (0..w * h).map(|i| crate::slot_get(menu, ctx.inv, CRAFT_GRID_FIRST + i)).collect();
    let Some(input) = recipes::positioned_input(w, h, &raw) else { return };
    let Some((recipe_id, _)) = recipes::find_crafting(&input, crafting_maps(ctx)) else { return };
    // `RecipeCraftingHolder.awardUsedRecipes` (`ResultSlot.checkTakeAchievements`): the
    // recipe id plus `craftSlots.getItems()` as they stand before the take. The server raises `recipe_crafted`.
    ctx.crafted.push((recipe_id.clone(), raw));
    // `getRemainingItems` over the positioned input, indexed `x + y * input.width`.
    let mut remainders = vec![empty_stack(); input.width * input.height];
    for (index, stack) in recipes::remaining_items(&recipe_id, &input) {
        remainders[index] = stack;
    }
    for y in 0..input.height {
        for x in 0..input.width {
            let cell = CRAFT_GRID_FIRST + (x + input.left) + (y + input.top) * w;
            let mut current = crate::slot_get(menu, ctx.inv, cell);
            if !current.is_empty() {
                // `craftSlots.removeItem(slot, 1)`.
                let mut left = current;
                left.count -= 1;
                let left = if left.count > 0 { left } else { empty_stack() };
                slot_set_notify(ctx, menu, cell, left);
                current = crate::slot_get(menu, ctx.inv, cell);
            }
            let replacement = &remainders[x + y * input.width];
            if replacement.is_empty() {
                continue;
            }
            if current.is_empty() {
                slot_set_notify(ctx, menu, cell, replacement.clone());
            } else if crate::same_item_same_components(&current, replacement) {
                // `replacement.grow(itemStack.getCount())`.
                let mut merged = replacement.clone();
                merged.count += current.count;
                slot_set_notify(ctx, menu, cell, merged);
            } else if let Some(left) = ctx.inv.add(replacement.clone()) {
                // `player.drop(replacement, false, PREDICTED)`.
                ctx.drops.push((left, false));
            }
        }
    }
}

/// The craft grid of the menus whose result is `CraftingMenu`'s: `InventoryMenu` (2x2) and `CraftingMenu` (3x3).
fn craft_grid_shape(menu: &Menu) -> Option<(usize, usize)> {
    match menu.kind {
        MenuKind::Player => Some((2, 2)),
        MenuKind::Crafting { .. } => Some((3, 3)),
        _ => None,
    }
}

/// The first craft-grid cell's menu slot and local (`CraftingMenu.CRAFT_SLOT_START`); slot 0 is the result.
const CRAFT_GRID_FIRST: usize = 1;

/// The menu's saved map data for one recipe lookup. The cast re-types the trait object
/// to the shorter borrow, which an `Option` around it does not allow on its own.
fn crafting_maps<'b>(ctx: &'b mut MenuCtx<'_>) -> Option<&'b mut dyn crate::click::MapSource> {
    ctx.maps.as_deref_mut().map(|m| m as &mut dyn crate::click::MapSource)
}

/// `ItemCombinerMenu.onTake` variants:
/// - anvil: `giveExperienceLevels(-cost)`, repair-count-aware input consume,
///   anvil damage handled by the caller (needs world access).
/// - smithing: `shrinkStackInSlot(0..2)`.
/// - grindstone: consume both inputs; XP award for removed non-curse enchants
///   (spawned as an orb at the workstation by the server glue).
fn combiner_on_take(ctx: &mut MenuCtx, menu: &mut Menu, taken: &ItemStack) -> (i32, i32) {
    match menu.kind {
        MenuKind::Anvil { .. } => {
            let cost = menu.data.first().copied().unwrap_or(0);
            let only_renaming = menu.only_renaming;
            let repair_cost_n = menu.repair_item_count_cost;
            if repair_cost_n > 0 {
                let cur = crate::slot_get(menu, ctx.inv, 1);
                let mut c = cur;
                split(&mut c, repair_cost_n);
                crate::slot_set(menu, ctx.inv, 1, c);
            } else if !only_renaming {
                crate::slot_set(menu, ctx.inv, 1, empty_stack());
            }
            crate::slot_set(menu, ctx.inv, 0, empty_stack());
            menu.data[0] = 0;
            menu.repair_item_count_cost = 0;
            (cost, 0)
        }
        MenuKind::Smithing { .. } => {
            // `SmithingMenu.onTake`: `awardUsedRecipes(player,
            // getRelevantItems())` — the recipe id and the three input stacks — then consume one
            // of each input.
            let t = crate::slot_get(menu, ctx.inv, 0);
            let b = crate::slot_get(menu, ctx.inv, 1);
            let a = crate::slot_get(menu, ctx.inv, 2);
            let input = recipes::SmithingInput {
                template: &t,
                base: &b,
                addition: &a,
            };
            if let Some((recipe, _)) = recipes::find_smithing(&input) {
                ctx.crafted.push((recipe.id().to_string(), vec![t, b, a]));
            }
            for i in 0..3usize {
                let cur = crate::slot_get(menu, ctx.inv, i);
                if !cur.is_empty() {
                    let mut c = cur;
                    split(&mut c, 1);
                    crate::slot_set(menu, ctx.inv, i, c);
                }
            }
            (0, 0)
        }
        MenuKind::Grindstone { .. } => {
            menu.grindstone_take_pending = true;
            let top = crate::slot_get(menu, ctx.inv, 0);
            let bottom = crate::slot_get(menu, ctx.inv, 1);
            for i in [0usize, 1] {
                let cur = crate::slot_get(menu, ctx.inv, i);
                if !cur.is_empty() {
                    let mut c = cur;
                    split(&mut c, 1);
                    crate::slot_set(menu, ctx.inv, i, c);
                }
            }
            // `GrindstoneMenu.getExperienceAmount`: the two inputs
            // sum, then `ceil(sum/2) + nextInt(ceil(sum/2))`.
            let half_seed = top.count as i64 * 31 + bottom.count as i64;
            let mut rng = mc_random::LegacyRandomSource::new(half_seed);
            let award = crate::enchant::grindstone_experience_amount(
                ctx.enchantments,
                &top,
                &bottom,
                &mut |bound| if bound > 0 { rng.next_int_bound(bound) } else { 0 },
            );
            let _ = taken;
            (0, award)
        }
        _ => (0, 0),
    }
}

// ---------------------------------------------------------------------------
// `slotsChanged` — recompute derived state after input mutation
// ---------------------------------------------------------------------------

pub fn slots_changed(ctx: &mut MenuCtx, menu: &mut Menu) {
    match menu.kind.clone() {
        // `MerchantMenu.slotsChanged`
        // `MerchantContainer.updateSellItem`.
        MenuKind::Merchant { .. } => merchant_update_sell_item(menu, true),
        MenuKind::Player => grid_slots_changed(menu, 2, 2, crafting_maps(ctx)),
        MenuKind::Crafting { .. } => grid_slots_changed(menu, 3, 3, crafting_maps(ctx)),
        MenuKind::Crafter { .. } => refresh_crafter_result(menu, crafting_maps(ctx)),
        MenuKind::Enchant { pos } => {
            let item = slot_get(menu, ctx.inv, 0);
            let shelves = crate::enchant::bookshelves(ctx.world, pos);
            let seed = menu.data.get(3).copied().unwrap_or(0);
            if item.is_empty() || crate::enchantable(&item).is_none() {
                for i in 0..3 {
                    menu.data[i] = 0;
                    menu.data[4 + i] = -1;
                    menu.data[7 + i] = -1;
                }
            } else {
                let (costs, clues) = crate::enchant::enchantment_costs(&ctx.enchantments, &item, shelves, seed);
                for i in 0..3 {
                    menu.data[i] = costs[i];
                    menu.data[4 + i] = clues[i].0;
                    menu.data[7 + i] = clues[i].1;
                }
            }
        }
        MenuKind::Anvil { .. } => {
            let left = slot_get(menu, ctx.inv, 0);
            let right = slot_get(menu, ctx.inv, 1);
            let name = menu.anvil_name.clone().unwrap_or_default();
            if let Some(r) = crate::enchant::anvil_result(&ctx.enchantments, &left, &right, &name, ctx.creative) {
                menu.locals[2] = to_slot(r.stack);
                menu.data[0] = r.cost;
                menu.repair_item_count_cost = r.repair_item_count_cost;
                menu.only_renaming = r.only_renaming;
            } else {
                menu.locals[2] = mc_protocol::item::Slot::default();
                menu.data[0] = 0;
                menu.repair_item_count_cost = 0;
                menu.only_renaming = false;
            }
        }
        MenuKind::Smithing { .. } => {
            let t = crate::slot_get(menu, ctx.inv, 0);
            let b = crate::slot_get(menu, ctx.inv, 1);
            let a = crate::slot_get(menu, ctx.inv, 2);
            let input = recipes::SmithingInput { template: &t, base: &b, addition: &a };
            menu.locals[3] = match recipes::find_smithing(&input) {
                Some((_, stack)) => to_slot(stack),
                None => mc_protocol::item::Slot::default(),
            };
            // `SmithingMenu.slotsChanged`: the error flag is set when all three
            // inputs are present and the result is empty.
            menu.data[0] = i32::from(!t.is_empty() && !b.is_empty() && !a.is_empty() && menu.locals[3].0.is_none());
        }
        MenuKind::Grindstone { .. } => {
            let top = crate::slot_get(menu, ctx.inv, 0);
            let bottom = crate::slot_get(menu, ctx.inv, 1);
            menu.locals[2] = match crate::enchant::grindstone_result(&top, &bottom) {
                Some(stack) => to_slot(stack),
                None => mc_protocol::item::Slot::default(),
            };
        }
        MenuKind::Stonecutter { .. } => {
            // `StonecutterMenu.slotsChanged`: only a
            // *different input item* (`!input.is(this.input.getItem())`) runs
            // `setupRecipeList`, which clears the selection and the result.
            // A count change keeps both; the result is not re-assembled.
            let input = slot_get(menu, ctx.inv, 0);
            if input.item.0 != menu.selected_input_item {
                menu.selected_input_item = if input.is_empty() { u16::MAX } else { input.item.0 };
                menu.data[0] = -1;
                menu.locals[1] = mc_protocol::item::Slot::default();
            }
        }
        MenuKind::Loom { .. } => {
            let banner = slot_get(menu, ctx.inv, 0);
            let dye = slot_get(menu, ctx.inv, 1);
            let pattern_item = slot_get(menu, ctx.inv, 2);
            if !banner.is_empty() && !dye.is_empty() {
                let previous = menu.loom_patterns.clone();
                menu.loom_patterns = crate::loom::selectable_patterns(&pattern_item);
                let sel = menu.data[0];
                let valid = sel >= 0 && (sel as usize) < menu.loom_patterns.len();
                let chosen = if menu.loom_patterns.len() == 1 {
                    menu.data[0] = 0;
                    Some(menu.loom_patterns[0])
                } else if !valid {
                    menu.data[0] = -1;
                    None
                } else {
                    // Keep the same pattern when it survives the new list
                    let selected_value = previous.get(sel as usize).copied();
                    match selected_value.and_then(|v| {
                        menu.loom_patterns.iter().position(|p| *p == v).map(|i| (i, v))
                    }) {
                        Some((i, v)) => {
                            menu.data[0] = i as i32;
                            Some(v)
                        }
                        None => {
                            menu.data[0] = -1;
                            None
                        }
                    }
                };
                match chosen {
                    Some(pattern) => {
                        let layers = crate::loom::banner_layers(&banner);
                        if layers.len() >= 6 {
                            menu.data[0] = -1;
                            menu.locals[3] = mc_protocol::item::Slot::default();
                        } else {
                            menu.locals[3] =
                                to_slot(crate::loom::loom_result(&banner, &dye, pattern, &layers));
                        }
                    }
                    None => menu.locals[3] = mc_protocol::item::Slot::default(),
                }
            } else {
                menu.locals[3] = mc_protocol::item::Slot::default();
                menu.loom_patterns.clear();
                menu.data[0] = -1;
            }
        }
        MenuKind::Cartography { .. } => {
            cartography_setup(ctx, menu);
        }
        _ => {}
    }
}

/// `StonecutterMenu.clickMenuButton`:
/// same-index clicks are ignored; a valid index re-selects and refreshes the
/// result; the packet is still "accepted" (`true`) for out-of-range indices,
/// exactly like vanilla.
pub fn stonecutter_click_button(ctx: &mut MenuCtx, menu: &mut Menu, button: i32) -> bool {
    if menu.data.first().copied().unwrap_or(-1) == button {
        return false;
    }
    let input = slot_get(menu, ctx.inv, 0);
    let recipes = crate::stonecutting::select_by_input(&input);
    if button >= 0 && (button as usize) < recipes.len() {
        menu.data[0] = button;
        stonecutter_setup_result(menu, &input);
    }
    true
}

/// `LoomMenu.clickMenuButton`: select a pattern and
/// refresh the result.
pub fn loom_click_button(ctx: &mut MenuCtx, menu: &mut Menu, button: i32) -> bool {
    if button < 0 || button as usize >= menu.loom_patterns.len() {
        return false;
    }
    menu.data[0] = button;
    let pattern = menu.loom_patterns[button as usize];
    let banner = slot_get(menu, ctx.inv, 0);
    let dye = slot_get(menu, ctx.inv, 1);
    let layers = crate::loom::banner_layers(&banner);
    if layers.len() >= 6 {
        menu.locals[3] = mc_protocol::item::Slot::default();
    } else {
        menu.locals[3] = to_slot(crate::loom::loom_result(&banner, &dye, pattern, &layers));
    }
    true
}

/// `StonecutterMenu.setupResultSlot(index)`: the
/// selected recipe's assembled result for the current input; no valid selection
/// clears the result. The selection itself is not touched here.
fn stonecutter_setup_result(menu: &mut Menu, input: &ItemStack) {
    let recipes = crate::stonecutting::select_by_input(input);
    let sel = menu.data[0];
    if sel < 0 || sel as usize >= recipes.len() {
        menu.locals[1] = mc_protocol::item::Slot::default();
        return;
    }
    menu.locals[1] = to_slot(recipes[sel as usize].assemble());
}

/// `CartographyTableMenu.slotsChanged`
/// and `setupResultSlot`: the result is rebuilt while both inputs
/// are present and cleared otherwise.
fn cartography_setup(ctx: &mut MenuCtx, menu: &mut Menu) {
    let map = slot_get(menu, ctx.inv, 0);
    let additional = slot_get(menu, ctx.inv, 1);
    if map.is_empty() || additional.is_empty() {
        menu.locals[2] = mc_protocol::item::Slot::default();
        return;
    }
    // `MapItem.getSavedData(mapStack, level)`: without a
    // datum `mapData` is null and `setupResultSlot` leaves the result alone.
    let Some(map_id) = map_id_of(&map) else {
        menu.locals[2] = mc_protocol::item::Slot::default();
        return;
    };
    let Some(flags) = ctx.maps.as_deref_mut().and_then(|maps| maps.map_flags(map_id)) else {
        menu.locals[2] = mc_protocol::item::Slot::default();
        return;
    };
    let additional_name = additional.item.name();
    // `if (additionalStack.is(Items.PAPER) && mapStack.is(ItemTags.EXTENDABLE_MAPS)
    // &&!mapData.locked && mapData.scale < 4)`:
    // 26.3 added the `#minecraft:extendable_maps` test on the MAP stack (the tag
    // holds `minecraft:filled_map`), so a paper on a non-extendable map item no
    // longer produces the zoom-out result. A glass pane still locks.
    let map_extendable =
        mc_data::tags::item_contains("minecraft:extendable_maps", map.item.0);
    let post = if additional_name == "minecraft:paper"
        && map_extendable
        && !flags.locked
        && flags.scale < 4
    {
        Some(crate::click::MAP_POST_SCALE)
    } else if additional_name == "minecraft:glass_pane" && !flags.locked {
        Some(crate::click::MAP_POST_LOCK)
    } else {
        None
    };
    let result = match post {
        Some(post) => {
            // `copyWithCount(1)` + `MAP_POST_PROCESSING`.
            let mut out = map.clone();
            out.count = 1;
            out.patch.set(mc_data::components::MAP_POST_PROCESSING,
                mc_protocol::item::DataComponent::MapPostProcessing(post),
            );
            Some(out)
        }
        // A map copy takes no lock check.
        None if additional_name == "minecraft:map" => {
            let mut out = map.clone();
            out.count = 2;
            Some(out)
        }
        // Any other additional clears the result.
        None => None,
    };
    menu.locals[2] = result.map(to_slot).unwrap_or_default();
}

/// The `map_id` component of a map stack (`MapItem.getSavedData`'s key).
fn map_id_of(stack: &ItemStack) -> Option<i32> {
    match stack.patch.get(mc_data::components::MAP_ID)? {
        mc_protocol::item::DataComponent::MapId(id) => Some(*id),
        _ => None,
    }
}

/// `TransientCraftingContainer` notification: a write to a craft-grid
/// cell calls `menu.slotsChanged`, which is `slotChangedCraftingGrid`. That recomputes
/// the result and sends it on every call, empty or unchanged results included; the
/// send is queued in `pending_result_sends` and the server drains it in order. Any other slot is a no-op.
pub fn notify_craft_grid(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) {
    let Some((w, h)) = craft_grid_shape(menu) else { return };
    if !(CRAFT_GRID_FIRST..CRAFT_GRID_FIRST + w * h).contains(&index) {
        return;
    }
    refresh_crafting_result(menu, w, h, CRAFT_GRID_FIRST, crafting_maps(ctx));
    menu.pending_result_sends.push(menu.locals[0].clone());
}

/// `slotsChanged` of a craft grid that a server-side writer changed without a click write (`inputs_dirty`, set by
/// the recipe-book placement and the item commands): recompute the result, and queue its send once.
fn grid_slots_changed(menu: &mut Menu, w: usize, h: usize, maps: Option<&mut dyn crate::click::MapSource>) {
    refresh_crafting_result(menu, w, h, CRAFT_GRID_FIRST, maps);
    if std::mem::take(&mut menu.inputs_dirty) {
        menu.pending_result_sends.push(menu.locals[0].clone());
    }
}

/// Craft-result recompute (`CraftingMenu.slotChangedCraftingGrid`, without the send):
/// the result local is the recipe the grid matches, or empty.
fn refresh_crafting_result(menu: &mut Menu, w: usize, h: usize, first: usize, maps: Option<&mut dyn crate::click::MapSource>) {
    let raw: Vec<ItemStack> = (0..w * h).map(|i| crate::slot_item(&menu.locals[first + i])).collect();
    menu.locals[0] = mc_protocol::item::Slot::default();
    if let Some(input) = recipes::positioned_input(w, h, &raw)
        && let Some((_, stack)) = recipes::find_crafting(&input, maps)
    {
        menu.locals[0] = to_slot(stack);
    }
}

/// `CrafterMenu.refreshRecipeResult`: the 3x3
/// grid (locals 0-8) through the crafting-recipe lookup into the result local
/// (9). Vanilla resolves the same recipe through
/// `CrafterBlock.getPotentialResults`. The result
/// is a plain local, so the normal locals diff delivers it.
pub fn refresh_crafter_result(menu: &mut Menu, maps: Option<&mut dyn crate::click::MapSource>) {
    let raw: Vec<ItemStack> = (0..9).map(|i| crate::slot_item(&menu.locals[i])).collect();
    menu.locals[9] = mc_protocol::item::Slot::default();
    if let Some(input) = recipes::positioned_input(3, 3, &raw)
        && let Some((_, stack)) = recipes::find_crafting(&input, maps)
    {
        menu.locals[9] = to_slot(stack);
    }
}

/// `CrafterBlockEntity.setSlotState` on the
/// open menu. A grid slot changes state only while it is empty
/// (`slotCanBeDisabled`). Data slot `slot`
/// mirrors it: 1 = disabled, 0 = enabled. Returns false when the slot is
/// refused.
pub fn set_crafter_slot_state(menu: &mut Menu, slot: usize, enabled: bool) -> bool {
    if !matches!(menu.kind, MenuKind::Crafter { .. }) || slot >= 9 {
        return false;
    }
    if !crate::slot_item(&menu.locals[slot]).is_empty() {
        return false;
    }
    menu.data[slot] = i32::from(!enabled);
    true
}

/// `menu.stillValid` — block-presence + reach checks for opened menus
/// (`stillValid(access, player, block)`;
/// `ItemCombinerMenu.stillValid`;
/// `Container.stillValidBlockEntity` ). Every current
/// menu passes `distanceBuffer = 4.0`, so the reach is
/// `minecraft:block_interaction_range` (4.5, +0.5 creative) + 4.0 measured from
/// the player's EYE to the block AABB (`Player.isWithinBlockInteractionRange`). The caller passes both, because only the server
/// holds the attribute map and the pose-aware eye.
pub fn still_valid(menu: &Menu, world: &beichen_world::World, eye: mc_data::math::Vec3, block_range: f64) -> bool {
    // `Container.stillValidBlockEntity`: `level.getBlockEntity(pos)`
    // must be the SAME object the menu captured. A replacement (recolour, chest→trapped chest,
    // piston push) creates a new block entity and invalidates the menu on the next tick
    // even when the block kind still matches.
    if !menu.block_entities_valid(world) {
        return false;
    }
    let pos = match menu.kind {
        MenuKind::Player => return true,
        // Mode GUI — no block backing, always valid until closed.
        MenuKind::Gui { .. } => return true,
        // Free-placement mode GUI (the UHC start-items editor) — same.
        MenuKind::FreeGui { .. } => return true,
        // Shared team inventory — no block backing (the team's
        // stored slots are the `locals`), always valid until closed.
        MenuKind::TeamInventory { .. } => return true,
        // `MerchantMenu.stillValid` → `trader.stillValid(player)`
        //  needs the trader entity, so it is enforced by the
        // server glue (`gameplay::containers::menu_still_valid` → `merchant::still_valid`) and the
        // menu crate cannot judge it.
        MenuKind::Merchant { .. } => return true,
        // Vehicle containers validate against the entity in the server glue
        // (`ContainerEntity.isChestVehicleStillValid` needs the entity store,
        // which the menu crate does not see).
        MenuKind::EntityChest { .. } | MenuKind::EntityHopper { .. } => return true,
        // Mount inventories validate against the entity in the server glue
        // (same as the vehicle containers).
        MenuKind::MountInventory { .. } => return true,
        MenuKind::Crafting { pos }
        | MenuKind::Enchant { pos }
        | MenuKind::Anvil { pos }
        | MenuKind::Smithing { pos }
        | MenuKind::Grindstone { pos }
        | MenuKind::Brewing { pos }
        | MenuKind::Furnace { pos, .. }
        | MenuKind::Shulker { pos }
        | MenuKind::EnderChest { pos }
        | MenuKind::Stonecutter { pos }
        | MenuKind::Loom { pos }
        | MenuKind::Cartography { pos }
        | MenuKind::Beacon { pos }
        | MenuKind::Lectern { pos }
        | MenuKind::Hopper { pos }
        | MenuKind::Dispenser { pos }
        | MenuKind::Crafter { pos } => pos,
        MenuKind::Chest { pos, pos2, .. } => {
            // `CompoundContainer.stillValid` = both halves still chests AND
            // the player still within reach of each (vanilla checks the
            // combined pair, not just the clicked half).
            for p in std::iter::once(pos).chain(pos2) {
                let st = world.block_state(p);
                let n = st.block().name();
                if !(n.contains("chest") || n.contains("barrel")) {
                    return false;
                }
                if !within(eye, block_range, p) {
                    return false;
                }
            }
            return true;
        }
    };
    let st = world.block_state(pos);
    let want = match menu.kind {
        MenuKind::Crafting { .. } => "minecraft:crafting_table",
        MenuKind::Enchant { .. } => "minecraft:enchanting_table",
        MenuKind::Anvil { .. } => "minecraft:anvil",
        MenuKind::Smithing { .. } => "minecraft:smithing_table",
        MenuKind::Grindstone { .. } => "minecraft:grindstone",
        MenuKind::Brewing { .. } => "minecraft:brewing_stand",
        MenuKind::Furnace { kind, .. } => kind.block_name(),
        MenuKind::EnderChest { .. } => "minecraft:ender_chest",
        MenuKind::Stonecutter { .. } => "minecraft:stonecutter",
        MenuKind::Loom { .. } => "minecraft:loom",
        MenuKind::Cartography { .. } => "minecraft:cartography_table",
        // `BeaconMenu.stillValid` → `stillValid(access, player, Blocks.BEACON)`
        MenuKind::Beacon { .. } => "minecraft:beacon",
        // `HopperMenu.stillValid` / `DispenserMenu.stillValid`
        // `CrafterMenu.stillValid` → `stillValidBlockEntity`:
        // the block must still be there and in reach.
        MenuKind::Hopper { .. } => "minecraft:hopper",
        MenuKind::Dispenser { .. } => "minecraft:dispenser",
        MenuKind::Crafter { .. } => "minecraft:crafter",
        // `LecternMenu.stillValid` → `bookAccess.stillValid` = `stillValidBlockEntity` and `hasBook()`
        MenuKind::Lectern { .. } => "minecraft:lectern",
        // `ShulkerBoxMenu.stillValid` → `stillValid(access, player, ShulkerBoxBlock)`.
        MenuKind::Shulker { .. } => "minecraft:shulker_box",
        _ => return true,
    };
    if matches!(menu.kind, MenuKind::Lectern { .. }) && st.property("has_book") != Some("true") {
        return false;
    }
    if want == "minecraft:anvil" {
        // `state.is(BlockTags.ANVIL)` — any anvil damage stage.
        if !st.block().name().contains("anvil") {
            return false;
        }
    } else if matches!(menu.kind, MenuKind::Shulker { .. }) {
        // `ShulkerBoxMenu.stillValid` → `Container.stillValidBlockEntity`:
        // the identity check above already requires the same block entity, which a recolour
        // replaces; this kind test keeps the shulker family shape for the block read below.
        let n = st.block().name();
        if !(n == "minecraft:shulker_box" || n.ends_with("_shulker_box")) {
            return false;
        }
    } else if matches!(menu.kind, MenuKind::Dispenser { .. }) {
        // `DispenserBlockEntity` and `DropperBlockEntity` share this menu, so
        // either block satisfies `stillValidBlockEntity`.
        let n = st.block().name();
        if n != "minecraft:dispenser" && n != "minecraft:dropper" {
            return false;
        }
    } else if st.block().name() != want {
        return false;
    }
    within(eye, block_range, pos)
}

/// `Player.isWithinBlockInteractionRange(pos, 4.0)`
/// `new AABB(pos).distanceToSqr(eye) <
/// (blockInteractionRange() + 4.0)²` — the menu validity buffer. The eye and the
/// attribute come from the caller, so a sneaking player and an `/attribute`
/// change both move the gate.
fn within(eye: mc_data::math::Vec3, block_range: f64, pos: BlockPos) -> bool {
    let max_range = block_range + 4.0;
    mc_data::math::Aabb::of_block(pos).distance_to_sqr(eye) < max_range * max_range
}

// ---------------------------------------------------------------------------
// `quickMoveStack` per menu
// ---------------------------------------------------------------------------

pub fn quick_move(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    match menu.kind {
        MenuKind::Player => quick_move_inventory(ctx, menu, index),
        MenuKind::Crafting { .. } => quick_move_crafting(ctx, menu, index),
        MenuKind::Chest { .. }
        | MenuKind::EntityChest { .. }
        | MenuKind::EntityHopper { .. }
        | MenuKind::TeamInventory { .. }
        // The free-placement mode GUI is chest-shaped: `locals` are the top
        // grid (the UHC custom start-items editor's storage slots).
        | MenuKind::FreeGui { .. } => quick_move_chest(ctx, menu, index),
        // `AbstractMountInventoryMenu.quickMoveStack` — chest-shaped
        // (local saddle/armor/storage slots + player inventory).
        MenuKind::MountInventory { .. } => quick_move_chest(ctx, menu, index),
        MenuKind::Enchant { .. } => quick_move_enchant(ctx, menu, index),
        MenuKind::Anvil { .. } | MenuKind::Smithing { .. } => quick_move_combiner(ctx, menu, index),
        MenuKind::Grindstone { .. } => quick_move_grindstone(ctx, menu, index),
        MenuKind::Brewing { .. } => crate::brewing::quick_move_brewing(ctx, menu, index),
        MenuKind::Furnace { .. } => quick_move_furnace(ctx, menu, index),
        MenuKind::Shulker { .. } | MenuKind::EnderChest { .. } => quick_move_chest(ctx, menu, index),
        MenuKind::Hopper { .. } | MenuKind::Dispenser { .. } => quick_move_chest(ctx, menu, index),
        MenuKind::Crafter { .. } => quick_move_crafter(ctx, menu, index),
        MenuKind::Stonecutter { .. } => quick_move_stonecutter(ctx, menu, index),
        MenuKind::Loom { .. } => quick_move_loom(ctx, menu, index),
        MenuKind::Cartography { .. } => quick_move_cartography(ctx, menu, index),
        MenuKind::Merchant { .. } => quick_move_merchant(ctx, menu, index),
        // `BeaconMenu.quickMoveStack`.
        MenuKind::Beacon { .. } => crate::beacon::quick_move_beacon(ctx, menu, index),
        // `LecternMenu.quickMoveStack` returns `ItemStack.EMPTY`.
        MenuKind::Lectern { .. } => empty_stack(),
        // Unreachable — GUI clicks are mode-intercepted before `clicked`.
        MenuKind::Gui { .. } => empty_stack(),
    }
}

/// `AbstractFurnaceMenu.quickMoveStack`:
/// result → player inv (backwards); input/fuel → player inv; anything else
/// input when it smelts, fuel when it burns, else main↔hotbar.
fn quick_move_furnace(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let kind = match menu.kind {
        MenuKind::Furnace { kind, .. } => kind,
        _ => return empty_stack(),
    };
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index == 2 {
        if !move_item_stack_to(ctx, menu, &mut stack, 3, 39, true) {
            return empty_stack();
        }
    } else if index != 0 && index != 1 {
        if crate::cooking::accepts_input(kind.cooking_kind(), &stack) {
            if !move_item_stack_to(ctx, menu, &mut stack, 0, 1, false) {
                return empty_stack();
            }
        } else if crate::cooking::fuel_values().is_fuel(&stack) {
            if !move_item_stack_to(ctx, menu, &mut stack, 1, 2, false) {
                return empty_stack();
            }
        } else if (3..30).contains(&index) {
            if !move_item_stack_to(ctx, menu, &mut stack, 30, 39, false) {
                return empty_stack();
            }
        } else if (30..39).contains(&index) && !move_item_stack_to(ctx, menu, &mut stack, 3, 30, false) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 3, 39, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    clicked
}

/// `StonecutterMenu.quickMoveStack`.
fn quick_move_stonecutter(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index == 1 {
        if !move_item_stack_to(ctx, menu, &mut stack, 2, 38, true) {
            return empty_stack();
        }
    } else if index == 0 {
        if !move_item_stack_to(ctx, menu, &mut stack, 2, 38, false) {
            return empty_stack();
        }
    } else if crate::stonecutting::accepts_input(&stack) {
        if !move_item_stack_to(ctx, menu, &mut stack, 0, 1, false) {
            return empty_stack();
        }
    } else if (2..29).contains(&index) {
        if !move_item_stack_to(ctx, menu, &mut stack, 29, 38, false) {
            return empty_stack();
        }
    } else if (29..38).contains(&index) && !move_item_stack_to(ctx, menu, &mut stack, 2, 29, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    if index == 1 && !stack.is_empty() {
        // `player.drop(stack, false, PREDICTED)` after `slot.onTake`.
        ctx.drops.push((stack, false));
    }
    clicked
}

/// `LoomMenu.quickMoveStack`.
fn quick_move_loom(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    let is_banner = stack.item.name().ends_with("_banner") || stack.item.name() == "minecraft:banner";
    let is_dye = crate::slot_may_place(menu, 1, &stack);
    let is_pattern = crate::slot_may_place(menu, 2, &stack);
    if index == 3 {
        if !move_item_stack_to(ctx, menu, &mut stack, 4, 40, true) {
            return empty_stack();
        }
    } else if index != 1 && index != 0 && index != 2 {
        if is_banner {
            if !move_item_stack_to(ctx, menu, &mut stack, 0, 1, false) {
                return empty_stack();
            }
        } else if is_dye {
            if !move_item_stack_to(ctx, menu, &mut stack, 1, 2, false) {
                return empty_stack();
            }
        } else if is_pattern {
            if !move_item_stack_to(ctx, menu, &mut stack, 2, 3, false) {
                return empty_stack();
            }
        } else if (4..31).contains(&index) {
            if !move_item_stack_to(ctx, menu, &mut stack, 31, 40, false) {
                return empty_stack();
            }
        } else if (31..40).contains(&index) && !move_item_stack_to(ctx, menu, &mut stack, 4, 31, false) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 4, 40, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    clicked
}

/// `CartographyTableMenu.quickMoveStack`.
fn quick_move_cartography(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    let is_map_item = crate::has_component_id(&stack, mc_data::components::MAP_ID);
    let is_additional = matches!(
        stack.item.name(),
        "minecraft:paper" | "minecraft:map" | "minecraft:glass_pane"
    );
    if index == 2 {
        // `CartographyTableMenu.resultSlot` `quickMoveStack` runs `onCraftedBy` before the move.
        crate::click::crafted_by(ctx, menu, index, &mut stack);
        if !move_item_stack_to(ctx, menu, &mut stack, 3, 39, true) {
            // Vanilla mutates the slot's own stack, so a failed move keeps the post-processed remainder.
            slot_set(menu, ctx.inv, index, stack);
            return empty_stack();
        }
    } else if index != 0 && index != 1 {
        if is_map_item {
            if !move_item_stack_to(ctx, menu, &mut stack, 0, 1, false) {
                return empty_stack();
            }
        } else if !is_additional {
            if (3..30).contains(&index) {
                if !move_item_stack_to(ctx, menu, &mut stack, 30, 39, false) {
                    return empty_stack();
                }
            } else if (30..39).contains(&index) && !move_item_stack_to(ctx, menu, &mut stack, 3, 30, false) {
                return empty_stack();
            }
        } else if !move_item_stack_to(ctx, menu, &mut stack, 1, 2, false) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 3, 39, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    clicked
}

fn quick_move_inventory(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    // `InventoryMenu.quickMoveStack`: armor-grid
    // and offhand accesses route through `getEquipmentSlotForItem`, NOT a
    // "first empty armor/offhand slot" scan — a blind scan parks e.g. a
    // pickaxe in the offhand and leaves a ghost that later renders as a
    // helmet after a swap.
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index == 0 {
        // Result slot: leftovers are DROPPED (`player.drop(stack, false)`),
        // never re-added to the inventory.
        if !move_item_stack_to(ctx, menu, &mut stack, 9, 45, true) {
            return empty_stack();
        }
        if stack.is_empty() {
            slot_set(menu, ctx.inv, index, empty_stack());
        } else {
            slot_set(menu, ctx.inv, index, stack.clone());
        }
        if stack.count == clicked.count {
            return empty_stack();
        }
        let _ = on_take(ctx, menu, index, &stack);
        if !stack.is_empty() {
            // `player.drop(stack, false, PREDICTED)`.
            // Slot 0 keeps what `onTake` refilled.
            ctx.drops.push((stack, false));
        }
        return clicked;
    }
    // Craft grid (1..5) and armor/offhand sources (5..9, 45) → main inventory.
    if (1..9).contains(&index) || index == 45 {
        if !move_item_stack_to(ctx, menu, &mut stack, 9, 45, false) {
            return empty_stack();
        }
    } else if let Some(target) = crate::equipment_slot_for(&stack) {
        // Equippable → its own slot only, and only when that slot is empty
        // (`!slots.get(8 - index).hasItem()` / `!slots.get(45).hasItem()`);
        // anything else falls through to the hotbar↔main move below.
        // Menu slots 5..9 ARE flats 5..9 (head..feet), 45 is the offhand, so
        // `EquipTarget::flat` is the menu index directly.
        let menu_idx = target.flat();
        let occupied = !slot_get(menu, ctx.inv, menu_idx).is_empty();
        if !occupied && move_item_stack_to(ctx, menu, &mut stack, menu_idx, menu_idx + 1, false) {
            // placed into its equipment slot
        } else if (9..36).contains(&index) {
            if !move_item_stack_to(ctx, menu, &mut stack, 36, 45, false) {
                return empty_stack();
            }
        } else if (36..45).contains(&index) {
            if !move_item_stack_to(ctx, menu, &mut stack, 9, 36, false) {
                return empty_stack();
            }
        } else if !move_item_stack_to(ctx, menu, &mut stack, 9, 45, false) {
            return empty_stack();
        }
    } else if (9..36).contains(&index) {
        if !move_item_stack_to(ctx, menu, &mut stack, 36, 45, false) {
            return empty_stack();
        }
    } else if (36..45).contains(&index) {
        if !move_item_stack_to(ctx, menu, &mut stack, 9, 36, false) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 9, 45, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set_notify(ctx, menu, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    clicked
}

fn quick_move_crafting(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    // `CraftingMenu.quickMoveStack`: result
    // player inv (backwards); player inv (10..46) → grid first, then
    // hotbar (37..46)/main (10..37) by source half; grid (1..10) → player inv.
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index == 0 {
        // Scaling allocates a fresh map id: it cannot merge into an occupied
        // slot. Don't allocate the map for a failed shift-click.
        if stack.patch.get(mc_data::components::MAP_POST_PROCESSING).is_some() {
            if ctx.inv.free_slot().is_none() {
                return empty_stack();
            }
            if let Some(maps) = ctx.maps.as_deref_mut() {
                maps.crafted_post_process(&mut stack);
            }
        }
        if !move_item_stack_to(ctx, menu, &mut stack, 10, 46, true) {
            return empty_stack();
        }
        // The grid consumes one whole recipe, including any dropped remainder.
        ctx.crafted_items.push((clicked.item.name().to_string(), clicked.count));
    } else if (10..46).contains(&index) {
        if !move_item_stack_to(ctx, menu, &mut stack, 1, 10, false) {
            if index < 37 {
                if !move_item_stack_to(ctx, menu, &mut stack, 37, 46, false) {
                    return empty_stack();
                }
            } else if !move_item_stack_to(ctx, menu, &mut stack, 10, 37, false) {
                return empty_stack();
            }
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 10, 46, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set_notify(ctx, menu, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    if index == 0 && !stack.is_empty() {
        // `player.drop(stack, false, PREDICTED)`.
        // Slot 0 keeps what `onTake` refilled; the
        // leftover is no longer in the slot.
        ctx.drops.push((stack, false));
    }
    clicked
}

fn quick_move_chest(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    // `ChestMenu.quickMoveStack`: top → player inv
    // (backwards); player inv → top. Returns EMPTY when nothing moved (so
    // the `doClick` repeat-while loop terminates — returning the leftover
    // would spin the tick thread forever on a failed shift-click), else the
    // pre-click copy. No `onTake` hook on chest slots.
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    let chest_slots = menu.locals.len();
    if index < chest_slots {
        if !move_item_stack_to(ctx, menu, &mut stack, chest_slots, chest_slots + 36, true) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 0, chest_slots, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    clicked
}

/// `CrafterMenu.quickMoveStack`. Grid slots (0-8)
/// move to the player inventory, backwards; anything else (the inventory and
/// the result) moves to the grid. The result has no `mayPickup` gate here, so
/// shift-clicking it moves the crafted stack into the grid. `clicked` re-runs
/// `slots_changed` after this, so the result refreshes.
fn quick_move_crafter(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index < 9 {
        if !move_item_stack_to(ctx, menu, &mut stack, 9, 45, true) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 0, 9, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    clicked
}

fn is_lapis_stack(stack: &ItemStack) -> bool {
    stack.item.name() == "minecraft:lapis_lazuli"
}

fn quick_move_enchant(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    // `EnchantmentMenu.quickMoveStack`: slots
    // 0/1 → player inv; lapis anywhere → slot 1; anything else → slot 0
    // single-item (fails when occupied or mayPlace rejects).
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index == 0 || index == 1 {
        if !move_item_stack_to(ctx, menu, &mut stack, 2, 38, true) {
            return empty_stack();
        }
    } else if is_lapis_stack(&stack) {
        if !move_item_stack_to(ctx, menu, &mut stack, 1, 2, true) {
            return empty_stack();
        }
    } else {
        if !slot_get(menu, ctx.inv, 0).is_empty() || !crate::slot_may_place(menu, 0, &stack) {
            return empty_stack();
        }
        let mut one = stack.clone();
        one.count = 1;
        stack.count -= 1;
        slot_set(menu, ctx.inv, 0, one);
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    clicked
}

/// `GrindstoneMenu.quickMoveStack`. With both inputs filled, a player stack
/// swaps between the main rows and the hotbar; otherwise it goes into the inputs (`moveItemStackTo(0, 2)`),
/// and an input that refuses it leaves the stack where it is. The result (2) goes to the player rows, backwards.
fn quick_move_grindstone(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    let both_inputs = !slot_get(menu, ctx.inv, 0).is_empty() && !slot_get(menu, ctx.inv, 1).is_empty();
    let moved = if index == 2 {
        move_item_stack_to(ctx, menu, &mut stack, 3, 39, true)
    } else if index > 1 && both_inputs {
        if (3..30).contains(&index) {
            move_item_stack_to(ctx, menu, &mut stack, 30, 39, false)
        } else if (30..39).contains(&index) {
            move_item_stack_to(ctx, menu, &mut stack, 3, 30, false)
        } else {
            false
        }
    } else if index > 1 {
        move_item_stack_to(ctx, menu, &mut stack, 0, 2, false)
    } else {
        move_item_stack_to(ctx, menu, &mut stack, 3, 39, false)
    };
    if !moved {
        return empty_stack();
    }
    slot_set(menu, ctx.inv, index, stack.clone());
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    clicked
}

fn quick_move_combiner(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    // `ItemCombinerMenu.quickMoveStack`:
    // result → player inv; inputs → player inv; player inv → inputs when
    // `canMoveIntoInputSlots` allows (anvil: always; smithing:
    // property test + target empty), else main↔hotbar. Anvil
    // (result 2) and smithing (result 3) layouts give
    // `inv_start = result + 1`, `inv_end = inv_start + 27`,
    // `use_start = inv_end`, `use_end = use_start + 9`.
    let result = menu.locals.len() - 1;
    let inv_start = result + 1;
    let inv_end = inv_start + 27;
    let use_start = inv_end;
    let use_end = use_start + 9;
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index == result {
        if !move_item_stack_to(ctx, menu, &mut stack, inv_start, use_end, true) {
            return empty_stack();
        }
    } else if index < result {
        if !move_item_stack_to(ctx, menu, &mut stack, inv_start, use_end, false) {
            return empty_stack();
        }
    } else if can_move_into_inputs(ctx, menu, &stack) && index >= inv_start && index < use_end {
        if !move_item_stack_to(ctx, menu, &mut stack, 0, result, false) {
            return empty_stack();
        }
    } else if index >= inv_start && index < inv_end {
        if !move_item_stack_to(ctx, menu, &mut stack, use_start, use_end, false) {
            return empty_stack();
        }
    } else if index >= use_start && index < use_end {
        if !move_item_stack_to(ctx, menu, &mut stack, inv_start, inv_end, false) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, inv_start, use_end, false) {
        return empty_stack();
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    let _ = on_take(ctx, menu, index, &stack);
    clicked
}
/// `MerchantMenu.quickMoveStack`: the result
/// slot shifts forward into the player inventory, the payment slots go back
/// to the player, and the player rows swap main↔hotbar.
fn quick_move_merchant(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return empty_stack();
    }
    let clicked = stack.clone();
    let moved = if index == 2 {
        move_item_stack_to(ctx, menu, &mut stack, 3, 39, true)
    } else if index != 0 && index != 1 {
        if (3..30).contains(&index) {
            move_item_stack_to(ctx, menu, &mut stack, 30, 39, false)
        } else if (30..39).contains(&index) {
            move_item_stack_to(ctx, menu, &mut stack, 3, 30, false)
        } else {
            false
        }
    } else {
        move_item_stack_to(ctx, menu, &mut stack, 3, 39, false)
    };
    if !moved {
        return empty_stack();
    }
    // `if (stack.isEmpty()) slot.setByPlayer(EMPTY) else slot.setChanged()`:
    // the source keeps whatever did not fit, so a partial move never
    // duplicates the remainder.
    slot_set(menu, ctx.inv, index, stack.clone());
    if stack.count == clicked.count {
        return empty_stack();
    }
    // `slot.onTake(player, stack)` (`MerchantMenu.quickMoveStack`)
    // the result take runs `MerchantResultSlot.onTake`: payments are consumed
    // and the result is recomputed for the `quickMoveStack` loop in
    // `click.rs`. `playTradeSound()` is a server no-op:
    // `Level.playLocalSound` has empty bodies.
    if index == 2 {
        on_take(ctx, menu, index, &stack);
    }
    clicked
}

/// `ItemCombinerMenu.canMoveIntoInputSlots` — anvil/grindstone accept
/// anything; smithing needs the property test + empty target slot
fn can_move_into_inputs(ctx: &MenuCtx, menu: &Menu, stack: &ItemStack) -> bool {
    match menu.kind {
        MenuKind::Smithing { .. } => {
            let empty = |i: usize| slot_get(menu, ctx.inv, i).is_empty();
            (crate::recipes::smithing_property_test(stack, crate::recipes::SmithingProp::Template) && empty(0))
                || (crate::recipes::smithing_property_test(stack, crate::recipes::SmithingProp::Base) && empty(1))
                || (crate::recipes::smithing_property_test(stack, crate::recipes::SmithingProp::Addition) && empty(2))
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Enchant clickMenuButton + anvil setItemName + smitihing error bit
// ---------------------------------------------------------------------------

/// `EnchantmentMenu.clickMenuButton` guard chain + `getEnchantmentList`
/// `Some(list)` exactly when the click
/// would proceed, so the host can fire `EnchantItemEvent` (with the list as
/// `event.getEnchantsToAdd()`) before any mutation happens.
pub fn enchant_offers(ctx: &MenuCtx, menu: &Menu, button: i32) -> Option<Vec<(i32, i32)>> {
    let idx = button as usize;
    if idx >= 3 || menu.data.get(idx).copied().unwrap_or(0) <= 0 {
        return None;
    }
    let item = slot_get(menu, ctx.inv, 0);
    let lapis = slot_get(menu, ctx.inv, 1);
    let enchantment_cost = button + 1;
    let xp_cost = menu.data[idx];
    if item.is_empty()
        || lapis.is_empty()
        || lapis.count < enchantment_cost
        || (!ctx.creative && (ctx.xp_level < enchantment_cost || ctx.xp_level < xp_cost))
    {
        return None;
    }
    let seed = menu.data.get(3).copied().unwrap_or(0);
    let list = crate::enchant::selected_enchantments(&ctx.enchantments, &item, xp_cost, seed, button);
    if list.is_empty() {
        return None;
    }
    Some(list)
}

/// `clickMenuButton` application half with an explicit list — the
/// `EnchantItemEvent` rewrite (`event.getEnchantsToAdd()` after the event,
/// possibly empty when the mode removed every entry). Re-runs the same
/// guards so a mid-flight inventory change still aborts.
pub fn enchant_button_with(
    ctx: &mut MenuCtx,
    menu: &mut Menu,
    button: i32,
    list: &[(i32, i32)],
) -> Option<i32> {
    let idx = button as usize;
    if idx >= 3 || menu.data.get(idx).copied().unwrap_or(0) <= 0 {
        return None;
    }
    let item = slot_get(menu, ctx.inv, 0);
    let lapis = slot_get(menu, ctx.inv, 1);
    let enchantment_cost = button + 1;
    let xp_cost = menu.data[idx];
    if item.is_empty()
        || lapis.is_empty()
        || lapis.count < enchantment_cost
        || (!ctx.creative && (ctx.xp_level < enchantment_cost || ctx.xp_level < xp_cost))
    {
        return None;
    }
    let out = crate::enchant::apply_enchantments(&item, list)?;
    // Consume lapis = button+1; replace item slot with enchanted output.
    let mut l = lapis;
    split(&mut l, enchantment_cost);
    slot_set(menu, ctx.inv, 1, l);
    slot_set(menu, ctx.inv, 0, out);
    Some(enchantment_cost)
}

/// `EnchantmentMenu.clickMenuButton`:
/// guard cost/lapis/XP, `getEnchantmentList`, book transmute,
/// `onEnchantmentPerformed` (XP handled by caller via return), lapis
/// consume, slotsChanged re-seed from the player seed.
/// Returns the XP `enchantmentCost` (= button+1) to deduct.
pub fn enchant_button(ctx: &mut MenuCtx, menu: &mut Menu, button: i32) -> Option<i32> {
    let list = enchant_offers(ctx, menu, button)?;
    enchant_button_with(ctx, menu, button, &list)
}

/// `AnvilMenu.setItemName` + `createResult` re-run:
/// `StringUtil.filterText` (drop `U+00A7` + C0 controls), 50-char cap
/// (reject whole update when over), `itemName` equality gate (return
/// whether the result changed), then the same `slots_changed` anvil refresh
/// the click engine runs after input mutation.
pub fn set_item_name(ctx: &mut MenuCtx, menu: &mut Menu, name: &str) -> bool {
    let Some(valid) = validate_anvil_name(name) else { return false };
    let cur = menu.anvil_name.clone().unwrap_or_default();
    if valid == cur {
        return false;
    }
    menu.anvil_name = if valid.is_empty() { None } else { Some(valid.clone()) };
    // Re-run anvil result computation inline (slots_changed would need kind).
    let left = slot_get(menu, ctx.inv, 0);
    let right = slot_get(menu, ctx.inv, 1);
    if let Some(r) = crate::enchant::anvil_result(&ctx.enchantments, &left, &right, &valid, ctx.creative) {
        menu.locals[2] = to_slot(r.stack);
        menu.data[0] = r.cost;
        menu.repair_item_count_cost = r.repair_item_count_cost;
        menu.only_renaming = r.only_renaming;
    } else {
        menu.locals[2] = mc_protocol::item::Slot::default();
        menu.data[0] = 0;
        menu.repair_item_count_cost = 0;
        menu.only_renaming = false;
    }
    true
}

/// `AnvilMenu.validateName`: `filterText` keeps
/// `isAllowedChatCharacter` (`!= 0xA7 && >= 32 &&!= 127`); over-50 rejects.
pub fn validate_anvil_name(name: &str) -> Option<String> {
    let filtered: String = name.chars().filter(|&c| c != '\u{a7}' && c >= ' ' && c != '\u{7f}').collect();
    if filtered.chars().count() > 50 {
        return None;
    }
    Some(filtered)
}

/// `Slot.getItem` over
/// shared block containers. Vanilla slots alias the container; refresh our
/// menu-local cache before clicks and broadcasts, never treating it as authority.
pub fn refresh_container(menu: &mut Menu, world: &beichen_world::World) -> bool {
    // A replaced block entity invalidates the menu: never rebind the old
    // menu's slots to the replacement's `Items`.
    if !menu.block_entities_valid(world) {
        return false;
    }
    let (pos, pos2, size) = match menu.kind {
        MenuKind::Chest { pos, pos2, .. } => (pos, pos2, 27),
        MenuKind::Shulker { pos } => (pos, None, 27),
        MenuKind::Hopper { pos } => (pos, None, 5),
        MenuKind::Dispenser { pos } | MenuKind::Crafter { pos } => (pos, None, 9),
        _ => return false,
    };
    let mut changed = false;
    for (half, position) in [Some(pos), pos2].into_iter().enumerate() {
        let Some(position) = position else { continue };
        let Some(be) = world.block_entity(position) else { continue };
        let source = be.get("Items");
        if menu.backing_items[half].as_ref().is_some_and(|cached| cached.as_ref().as_ref() == source) {
            continue;
        }
        menu.backing_items[half] = Some(std::sync::Arc::new(source.cloned()));
        let items = beichen_world::items_nbt::items_from_be(be, size);
        for (i, stack) in items.iter().enumerate() {
            if let Some(local) = menu.locals.get_mut(half * size + i) {
                changed |= crate::update_slot(local, stack);
            }
        }
    }
    if matches!(menu.kind, MenuKind::Crafter { .. })
        && let Some(be) = world.block_entity(pos)
    {
        for (i, disabled) in beichen_world::items_nbt::crafter_disabled_slots(be).into_iter().enumerate() {
            let value = i32::from(disabled);
            changed |= menu.data[i] != value;
            menu.data[i] = value;
        }
        menu.data[9] = beichen_world::items_nbt::crafter_triggered(be);
    }
    changed
}

/// Chest write-back: flush `locals[0..size]` into the block entity `Items`
/// NBT. Vanilla's `Slot.set` writes the live container immediately
/// after our batch write, the snapshot must be the exact
/// list just written so an equal-content ABA cannot leave stale locals.
pub fn flush_chest(menu: &mut Menu, world: &mut beichen_world::World) {
    if !menu.block_entities_valid(world) {
        return;
    }
    let (pos, pos2) = match menu.kind {
        MenuKind::Chest { pos, pos2, .. } => (pos, pos2),
        _ => return,
    };
    // `CompoundContainer.setItem(slot, stack)` — slot < 27 writes container1
    // (the left half, `pos`); slot >= 27 writes container2 (`pos2`). Flush
    // writes the shared `locals` snapshot back into each BE's `Items`.
    let halves: [(BlockPos, usize); 2] = match pos2 {
        Some(p2) => [(pos, 0), (p2, 27)],
        None => [(pos, 0), (pos, 27)],
    };
    for (half, (half_pos, base)) in halves.into_iter().enumerate() {
        if base == 27 && pos2.is_none() {
            continue;
        }
        let cp = mc_data::math::ChunkPos::new(half_pos.x >> 4, half_pos.z >> 4);
        let Some(lc) = world.chunk_mut(cp) else { continue };
        let Some((_, be)) = lc.chunk.block_entities.iter_mut().find(|(p, _)| *p == half_pos) else {
            continue;
        };
        // `ContainerHelper.saveAllItems` writes the full component map
        // (`{Slot, id, count, components?}`) — enchanted loot must survive the
        // chest being closed.
        let mut items = Vec::new();
        for (i, slot) in menu.locals.iter().enumerate().skip(base).take(27) {
            let Some(stack) = slot.0.clone() else { continue };
            if stack.is_empty() {
                continue;
            }
            items.push(mc_nbt::Tag::Compound(
                beichen_world::items_nbt::stack_to_be((i - base) as i8, &stack),
            ));
        }
        let tag = mc_nbt::Tag::List(mc_nbt::List::from_vec(items));
        menu.backing_items[half] = Some(std::sync::Arc::new(Some(tag.clone())));
        be.insert("Items", tag);
        world.wake_hoppers_near(half_pos);
    }
}

/// Brewing-stand write-back: locals 0-4 → the ticking BE items. BrewTime/Fuel
/// stay on the block entity (the menu data slots are read-only mirrors of
/// `ContainerData`). Close-return does not apply — items stay in the stand
/// (`BrewingStandMenu` has no `clearContainer` of the stand slots).
pub fn flush_brewing(menu: &Menu, world: &mut beichen_world::World) {
    let pos = match menu.kind {
        MenuKind::Brewing { pos } => pos,
        _ => return,
    };
    world.ensure_brewing_stand(pos);
    let Some(stand) = world.brewing_stand_mut(pos) else { return };
    for i in 0..5 {
        stand.items[i] = menu
            .locals
            .get(i)
            .and_then(|s| s.0.clone())
            .unwrap_or_else(empty_stack);
    }
    let stand = stand.clone();
    beichen_world::brewing::persist(world, pos, &stand);
}

/// Shulker-box write-back: locals 0-26 → the ticking BE items
/// (`ShulkerBoxBlockEntity` stores its `Items` in the chunk BE compound).
/// Vanilla's shulker slots alias that live container, so remember the persisted list before another viewer clicks.
pub fn flush_shulker(menu: &mut Menu, world: &mut beichen_world::World) {
    if !menu.block_entities_valid(world) {
        return;
    }
    let pos = match menu.kind {
        MenuKind::Shulker { pos } => pos,
        _ => return,
    };
    world.ensure_shulker_box(pos);
    if let Some(sb) = world.shulker_box_mut(pos) {
        for i in 0..27.min(menu.locals.len()) {
            sb.items[i] = crate::slot_item(&menu.locals[i]);
        }
    }
    if let Some(sb) = world.shulker_box(pos).cloned() {
        beichen_world::shulker::persist(world, pos, &sb);
    }
    if let Some(be) = world.block_entity(pos) {
        menu.backing_items[0] = Some(std::sync::Arc::new(be.get("Items").cloned()));
    }
}

/// Hopper, dispenser and crafter write-back: locals `0..size` become the block
/// entity's `Items` list (`HopperBlockEntity`, `DispenserBlockEntity` and
/// `CrafterBlockEntity` all save `ContainerHelper.saveAllItems`). The crafter's
/// result local (9) is not a stored slot and is skipped. A missing block entity
/// is left alone. Vanilla's slots write their live container;
/// snapshot the exact list written so ABA cannot preserve a stale local copy.
pub fn flush_item_block(menu: &mut Menu, world: &mut beichen_world::World) {
    if !menu.block_entities_valid(world) {
        return;
    }
    let (pos, size) = match menu.kind {
        MenuKind::Hopper { pos } => (pos, 5),
        MenuKind::Dispenser { pos } | MenuKind::Crafter { pos } => (pos, 9),
        _ => return,
    };
    let Some(mut be) = world.block_entity(pos).cloned() else { return };
    let items: Vec<ItemStack> = (0..size).map(|i| crate::slot_item(&menu.locals[i])).collect();
    let tag = mc_nbt::Tag::List(beichen_world::items_nbt::items_to_be(&items));
    menu.backing_items[0] = Some(std::sync::Arc::new(Some(tag.clone())));
    be.insert("Items", tag);
    world.set_block_entity(pos, be);
}

/// Chest size for a block (`ChestMenu` rows: single 3, double/large 6,
/// barrel 3).
pub fn chest_rows_for(block_name: &str) -> i32 {
    if block_name.contains("large") || block_name.contains("double") {
        6
    } else {
        3
    }
}

#[allow(dead_code)]
fn _unused_slot_cap(menu: &Menu, index: usize, stack: &ItemStack) -> i32 {
    slot_max_stack(menu, index, stack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::Inventory;
    use mc_data::item::Item;
    use mc_protocol::item::DataComponentPatch;

    fn item(name: &str, count: i32) -> ItemStack {
        ItemStack {
            item: Item::from_name(name).expect("test item"),
            count,
            patch: DataComponentPatch::default(),
        }
    }

    fn test_world(tag: &str) -> beichen_world::World {
        let dir = std::env::temp_dir().join(format!("beichen-menu-menus-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        beichen_world::World::open(dir, None).expect("open test world")
    }

    fn test_ctx<'a>(inv: &'a mut Inventory, world: &'a beichen_world::World) -> MenuCtx<'a> {
        MenuCtx {
            inv,
            world,
            maps: None,
            creative: false,
            enchantments: mc_rules::enchant::registry(),
            spectator: false,
            xp_level: 0,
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

    /// Two planks in each of two vertical grid cells make 4 sticks. One craft
    /// leaves one plank per cell, so the recipe still matches and the refill
    /// is 4 sticks again.
    fn stick_grid(menu: &mut Menu, inv: &mut Inventory, top: usize, bottom: usize, w: usize, h: usize) {
        slot_set(menu, inv, top, item("minecraft:oak_planks", 2));
        slot_set(menu, inv, bottom, item("minecraft:oak_planks", 2));
        refresh_crafting_result(menu, w, h, 1, None);
    }

    /// Fill the 36 player slots starting at `first` with dirt, then leave room
    /// for two of the four sticks in the first of them.
    fn leave_room_for_two_sticks(menu: &mut Menu, inv: &mut Inventory, first: usize) {
        for i in first..first + 36 {
            slot_set(menu, inv, i, item("minecraft:dirt", 64));
        }
        slot_set(menu, inv, first, item("minecraft:stick", 62));
    }

    /// Shift-click the result slot and return what the menu handed to `ctx.drops`.
    fn shift_click_result(world: &beichen_world::World, menu: &mut Menu, inv: &mut Inventory) -> Vec<(ItemStack, bool)> {
        let mut ctx = test_ctx(inv, world);
        let _ = quick_move(&mut ctx, menu, 0);
        std::mem::take(&mut ctx.drops)
    }

    /// `CraftingMenu.quickMoveStack`. A partial
    /// result move drops the leftover (`player.drop`) after `onTake`
    ///  has already refilled the result. The refill must stay in slot 0.
    #[test]
    fn crafting_partial_result_keeps_the_refilled_result() {
        let world = test_world("crafting");
        let mut inv = Inventory::default();
        let mut menu = crafting_menu(BlockPos::new(1, 64, 1), 1);
        stick_grid(&mut menu, &mut inv, 1, 4, 3, 3);
        assert_eq!(slot_get(&menu, &inv, 0).count, 4);
        assert_eq!(slot_get(&menu, &inv, 0).item.name(), "minecraft:stick");
        leave_room_for_two_sticks(&mut menu, &mut inv, 10);

        let dropped = shift_click_result(&world, &mut menu, &mut inv);

        assert_eq!(slot_get(&menu, &inv, 0).count, 4, "refilled result must stay in slot 0");
        assert_eq!(slot_get(&menu, &inv, 0).item.name(), "minecraft:stick");
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].0.count, 2);
        assert_eq!(dropped[0].0.item.name(), "minecraft:stick");
        assert!(!dropped[0].1);
        assert_eq!(slot_get(&menu, &inv, 1).count, 1);
        assert_eq!(slot_get(&menu, &inv, 4).count, 1);
    }

    /// `InventoryMenu.quickMoveStack` has the same
    /// order: `onTake` refills, then `player.drop`.
    #[test]
    fn inventory_partial_result_keeps_the_refilled_result() {
        let world = test_world("inventory");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        stick_grid(&mut menu, &mut inv, 1, 3, 2, 2);
        assert_eq!(slot_get(&menu, &inv, 0).count, 4);
        assert_eq!(slot_get(&menu, &inv, 0).item.name(), "minecraft:stick");
        leave_room_for_two_sticks(&mut menu, &mut inv, 9);

        let dropped = shift_click_result(&world, &mut menu, &mut inv);

        assert_eq!(slot_get(&menu, &inv, 0).count, 4, "refilled result must stay in slot 0");
        assert_eq!(slot_get(&menu, &inv, 0).item.name(), "minecraft:stick");
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].0.count, 2);
        assert_eq!(dropped[0].0.item.name(), "minecraft:stick");
        assert!(!dropped[0].1);
        assert_eq!(slot_get(&menu, &inv, 1).count, 1);
        assert_eq!(slot_get(&menu, &inv, 3).count, 1);
    }

    /// `StonecutterMenu.resultSlot.onTake`: the
    /// taken stack banks `Stats.ITEM_CRAFTED` through `ItemStack.onCraftedBy`,
    /// the same award the crafting/furnace/smithing result slots make. The
    /// crafting recipe unlock (`ctx.crafted`) is the other half.
    #[test]
    fn stonecutter_result_take_records_the_crafted_item() {
        let world = test_world("stonecutter");
        let mut inv = Inventory::default();
        let mut menu = crate::menus::stonecutter_menu(BlockPos::new(1, 64, 1), 1);
        slot_set(&mut menu, &mut inv, 0, item("minecraft:cobblestone", 1));
        {
            let mut ctx = test_ctx(&mut inv, &world);
            // The input write runs `slotsChanged`,
            // which clears the selection before the button click selects one.
            slots_changed(&mut ctx, &mut menu);
            assert!(stonecutter_click_button(&mut ctx, &mut menu, 0));
        }
        let result = slot_get(&menu, &inv, 1);
        assert_eq!(result.item.name(), "minecraft:cobblestone_slab");
        assert_eq!(result.count, 2);
        let mut ctx = test_ctx(&mut inv, &world);
        let _ = on_take(&mut ctx, &mut menu, 1, &result);
        assert_eq!(ctx.crafted_items, vec![("minecraft:cobblestone_slab".to_string(), 2)]);
        // `resultContainer.awardUsedRecipes(player, [input])`: the
        // recipe unlock carries the input the cut consumed.
        assert_eq!(ctx.crafted, vec![("minecraft:cobblestone_slab_from_cobblestone_stonecutting".to_string(), vec![item("minecraft:cobblestone", 1)])]);
    }

    /// `SmithingMenu.slotsChanged`: the recipe-error flag (data slot 0, `addDataSlot` at
    /// `) is set when the three inputs are present and the result is empty, and clears when an input empties.
    #[test]
    fn smithing_recipe_error_flag_tracks_inputs_without_result() {
        let world = test_world("smithing-error");
        let mut inv = Inventory::default();
        let mut menu = smithing_menu(BlockPos::new(1, 64, 1), 1);
        assert_eq!(menu.data[0], 0);
        for slot in 0..3 {
            slot_set(&mut menu, &mut inv, slot, item("minecraft:stick", 1));
        }
        {
            let mut ctx = test_ctx(&mut inv, &world);
            slots_changed(&mut ctx, &mut menu);
        }
        assert!(slot_get(&menu, &inv, 3).is_empty(), "sticks make no smithing result");
        assert_eq!(menu.data[0], 1);
        slot_set(&mut menu, &mut inv, 2, empty_stack());
        {
            let mut ctx = test_ctx(&mut inv, &world);
            slots_changed(&mut ctx, &mut menu);
        }
        assert_eq!(menu.data[0], 0, "an unfilled input clears the flag");
    }

    /// `StonecutterMenu.slotsChanged`: the input starts as `ItemStack.EMPTY`
    /// so an empty input is no change and the selection index keeps its initial 0.
    #[test]
    fn stonecutter_empty_input_keeps_initial_selection() {
        let world = test_world("stonecutter-empty");
        let mut inv = Inventory::default();
        let mut menu = stonecutter_menu(BlockPos::new(1, 64, 1), 1);
        {
            let mut ctx = test_ctx(&mut inv, &world);
            slots_changed(&mut ctx, &mut menu);
        }
        assert_eq!(menu.data[0], 0);
    }
}
