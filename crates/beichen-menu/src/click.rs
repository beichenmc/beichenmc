//! `AbstractContainerMenu.doClick` — the click engine
//! driven through [`MenuCtx`] so the
//! same code serves the inventory menu (`MenuKind::Player`) and open menus.
//!
//! Also ports `quickMoveStack` dispatch (per-menu `menus::quick_move`),
//! `ResultSlot`/`ItemCombinerMenu` `onTake` hooks, and `moveItemStackTo`.

use mc_protocol::item::{ItemStack, Slot};

use crate::menus;
use crate::{
    can_item_quick_replace, empty_stack, is_stackable, max_stack_size, quickcraft_place_count,
    same_item, same_item_same_components, slot_get, slot_item, slot_max_stack, slot_may_place,
    slot_set, split, to_slot, Backing, Inventory, Menu, SlotKind,
};

use beichen_world::World;

/// `AbstractContainerMenu.SLOT_CLICKED_OUTSIDE`.
pub const SLOT_CLICKED_OUTSIDE: i16 = -999;

/// `ContainerInput` ordinals.
pub mod input {
    pub const PICKUP: i32 = 0;
    pub const QUICK_MOVE: i32 = 1;
    pub const SWAP: i32 = 2;
    pub const CLONE: i32 = 3;
    pub const THROW: i32 = 4;
    pub const QUICK_CRAFT: i32 = 5;
    pub const PICKUP_ALL: i32 = 6;
}

/// `ClickAction` (`buttonNum == 0 ? PRIMARY : SECONDARY`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClickAction {
    Primary,
    Secondary,
}

/// Container click buttons: `0` primary, `1` secondary
/// (`AbstractContainerMenu.isContainerClickButton`).
pub const CONTAINER_CLICK_PRIMARY: i32 = 0;
pub const CONTAINER_CLICK_SECONDARY: i32 = 1;

/// `AbstractContainerMenu.isContainerClickButton`.
pub fn is_container_click_button(button: i32) -> bool {
    button == CONTAINER_CLICK_PRIMARY || button == CONTAINER_CLICK_SECONDARY
}

/// `AbstractContainerMenu.getClickAction`.
/// Any other button panics, as vanilla throws `IllegalArgumentException`.
pub fn get_click_action(button: i32) -> ClickAction {
    match button {
        CONTAINER_CLICK_PRIMARY => ClickAction::Primary,
        CONTAINER_CLICK_SECONDARY => ClickAction::Secondary,
        _ => panic!("Not a container click button: {button}"),
    }
}

/// Mutable context for a click: player inventory, the menu under the
/// cursor, world access for `stillValid`/bookshelf checks, plus output
/// sinks (drops → `Server::drop_item`, packet bodies → conn).
pub struct MenuCtx<'a> {
    pub inv: &'a mut Inventory,
    pub world: &'a World,
    /// Saved map data for the cartography table (`ServerLevel.getMapData`,
    /// `setMapData`, `getFreeMapId`). `None` where no map store is reachable:
    /// only the cartography table ever holds a map.
    pub maps: Option<&'a mut dyn MapSource>,
    /// `player.hasInfiniteMaterials()` — creative.
    pub creative: bool,
    /// The server's `minecraft:enchantment` registry (vanilla set + pack
    /// entries) — the enchanting table and anvil resolve ids against it.
    pub enchantments: &'a mc_rules::enchant::Enchantments,
    /// spectator — clicks rejected upstream, kept for `stillValid`-style
    /// edge cases.
    pub spectator: bool,
    pub xp_level: i32,
    /// XP adjustments produced by `menus::on_take` (`AnvilMenu` cost drain,
    /// grindstone award) for the caller to apply to the player
    /// (`AnvilMenu.onTake`: `giveExperienceLevels(-cost)`; the grindstone
    /// award becomes an `ExperienceOrb` at the workstation).
    pub xp_drain: i32,
    pub xp_award: i32,
    /// Stacks to drop in front of the player, each with its `thrownFromHand`
    /// flag: `true` for the `player.drop(…, true, …)` throws
    /// `false` for the leftovers that
    /// are placed back. The caller forwards each to `drop_item_from_player`.
    pub drops: Vec<(ItemStack, bool)>,
    /// Touched flat inventory slots that are equipment (hotbar selected,
    /// armor, offhand) — marks `equipment_dirty`.
    pub equipment_dirty: bool,
    /// Result takes for `Player.triggerRecipeCrafted` (`ResultSlot.checkTakeAchievements`, `SmithingMenu.onTake` ): the recipe id and
    /// the used ingredient stacks as they stood at the take. One entry per take; the server
    /// raises `recipe_crafted` for each.
    pub crafted: Vec<(String, Vec<ItemStack>)>,
    /// `ItemStack.onCraftedBy` awards (`Stats.ITEM_CRAFTED`):
    /// `(item name, craftCount)` per result take. The server turns each into one
    /// counter increment — `MenuCtx` runs below the stats store.
    pub crafted_items: Vec<(String, i32)>,
    /// Potions taken out of a brewing stand's bottle slots (`BrewingStandMenu.PotionSlot.onTake`): the `minecraft:potion` registry name of each taken
    /// stack. The server raises `brewed_potion` for each.
    pub potions_taken: Vec<String>,
    /// `Entity.playSound` calls a bundle click made.
    /// The server plays each at the clicking player (`SoundSource.PLAYERS`),
    /// drawing the `0.8 + rand * 0.4` pitch itself.
    pub bundle_sounds: Vec<crate::bundle::Sound>,
}

/// The saved map data the cartography table reads (`MapItem.getSavedData`) and writes (`MapItem.onCraftedPostProcess`). The server implements it over its map store.
pub trait MapSource {
    /// `locked` and `scale` of the datum `map_id`; `None` when it does not exist.
    fn map_flags(&mut self, map_id: i32) -> Option<MapFlags>;
    /// `MapItem.onCraftedPostProcess`: removes the `map_post_processing` component
    /// from `stack`; `LOCK` / `SCALE` store a new datum and repoint `map_id` at it.
    fn crafted_post_process(&mut self, stack: &mut ItemStack);
}

/// `MapItemSavedData.locked` and `scale` (26.3: `isExplorationMap` is gone;
///  tests only the scale).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapFlags {
    pub locked: bool,
    pub scale: u8,
}

/// `MapPostProcessing.LOCK` / `SCALE` ids.
pub const MAP_POST_LOCK: i32 = 0;
pub const MAP_POST_SCALE: i32 = 1;

/// `Item.onCraftedBy` / `ItemStack.onCraftedBy` for a stack a result slot hands out.
/// Cartography calls `Item.onCraftedBy` (84-87`),
/// which runs map post-processing without an `ITEM_CRAFTED` stat. Crafting and
/// furnace takes call `ItemStack.onCraftedBy` through their achievement hooks
/// and smithing calls
/// it directly; those award the stat as well as
/// running post-processing. Anvil and grindstone never call either hook.
pub fn crafted_by(ctx: &mut MenuCtx, menu: &Menu, index: usize, stack: &mut ItemStack) {
    let awards_stat = match menu.slots[index].kind {
        SlotKind::CartographyResult => false,
        SlotKind::CraftResult | SlotKind::FurnaceResult => true,
        SlotKind::CombinerResult => matches!(menu.kind, crate::MenuKind::Smithing { .. }),
        _ => return,
    };
    if awards_stat && !stack.is_empty() {
        ctx.crafted_items.push((stack.item.name().to_string(), stack.count));
    }
    if !stack.is_empty() {
        if let Some(maps) = ctx.maps.as_deref_mut() {
            maps.crafted_post_process(stack);
        }
    }
}

/// `AbstractContainerMenu.isValidSlotIndex` + dispatch into `do_click`.
/// Returns the number of state-id bumps the click produced (informational).
pub fn clicked(ctx: &mut MenuCtx, menu: &mut Menu, slot_index: i16, button: i8, input: i32) {
    let pre_positions = bundle_positions(menu, ctx.inv);
    let pre_selected = ctx.inv.bundle_selected.clone();
    do_click(ctx, menu, slot_index as i32, button as i32, input);
    migrate_bundle_selections(ctx.inv, menu, &pre_positions, &pre_selected);
    // A deselection preserved in `bundle_pending` only bridges the deselect
    // packet into the very next click (the extraction gesture); whatever this
    // click was, the bridge is spent now.
    if !ctx.inv.bundle_pending.is_empty() {
        ctx.inv.bundle_pending.clear();
    }
    // `CrafterSlot.setChanged` → `CrafterMenu.slotsChanged`: the result is a pure function of the grid, so
    // re-deriving it after every click matches every grid write.
    if matches!(menu.kind, crate::MenuKind::Crafter { .. }) {
        menus::slots_changed(ctx, menu);
    }
}

/// Every bundle's current location — flat inventory slots plus the cursor —
/// keyed the way [`Inventory::bundle_selected`] is. Snapshotted before and
/// after a click so a moved bundle's selection follows it.
fn bundle_positions(menu: &Menu, inv: &Inventory) -> rustc_hash::FxHashMap<usize, ItemStack> {
    let mut out = rustc_hash::FxHashMap::default();
    for (flat, slot) in inv.slots.iter().enumerate() {
        if let Some(stack) = slot.0.as_ref().filter(|s| crate::bundle::contents_of(s).is_some()) {
            out.insert(flat, stack.clone());
        }
    }
    // Menu-local slots (chest/shulker/barrel contents, crafting grids, mount
    // storage): keyed like [`bundle_key`] so a bundle moving between a local
    // slot and the inventory carries its selection along, and stale local keys
    // from a closed menu are cleaned as stale.
    for slot in &menu.slots {
        if let Backing::Local(local) = slot.backing {
            if let Some(stack) = menu
                .locals
                .get(local)
                .and_then(|s| s.0.as_ref())
                .filter(|s| crate::bundle::contents_of(s).is_some())
            {
                out.insert(local_bundle_key(menu, local), stack.clone());
            }
        }
    }
    if let Some(carried) = menu.carried.0.as_ref().filter(|s| crate::bundle::contents_of(s).is_some()) {
        out.insert(CARRIED_KEY, carried.clone());
    }
    out
}

/// Selection bookkeeping after a click, keeping the per-slot model of
/// [`Inventory::bundle_selected`] consistent with the bundle moves the click
/// performed. Vanilla keeps the selected index inside the stack's own server
/// object, so a pickup, place, swap, hotbar-swap or quick-move carries it
/// along; the port's flat-slot keys must follow the stack instead. Entries
/// the click itself wrote through `bundle_store` (insert/extract) are left
/// alone — they already name the slot the click operated on. A bundle that
/// vanishes (thrown, moved into a menu-local slot, merged away) or whose twin
/// cannot be told apart loses its entry, as does an entry whose slot held no
/// bundle even before the click.
fn migrate_bundle_selections(
    inv: &mut Inventory,
    menu: &Menu,
    pre_positions: &rustc_hash::FxHashMap<usize, ItemStack>,
    pre_selected: &rustc_hash::FxHashMap<usize, i32>,
) {
    if inv.bundle_selected.is_empty() {
        return;
    }
    let post_positions = bundle_positions(menu, inv);
    let keys: Vec<usize> = inv.bundle_selected.keys().copied().collect();
    let mut migrations: Vec<(usize, usize, i32)> = Vec::new();
    let mut stale: Vec<usize> = Vec::new();
    for key in keys {
        let sel = inv.bundle_selected[&key];
        if pre_selected.get(&key) != Some(&sel) {
            // Written or cleared by the click itself: authoritative already.
            continue;
        }
        let Some(pre_stack) = pre_positions.get(&key) else {
            stale.push(key);
            continue;
        };
        if post_positions.get(&key).is_some_and(|post| crate::stacks_match(post, pre_stack)) {
            continue; // The bundle never left the slot.
        }
        let mut found = post_positions
            .iter()
            .filter(|(_, stack)| crate::stacks_match(stack, pre_stack))
            .map(|(k, _)| *k);
        match (found.next(), found.next()) {
            (Some(target), None) => migrations.push((key, target, sel)),
            // Gone — or two identical twins moved and there is no telling
            // which one carried the selection.
            _ => stale.push(key),
        }
    }
    for key in stale {
        inv.bundle_selected.remove(&key);
    }
    for (from, _, _) in &migrations {
        inv.bundle_selected.remove(from);
    }
    for (_, to, sel) in migrations {
        inv.bundle_selected.insert(to, sel);
    }
}

/// One slot of `AbstractContainerMenu.doClick`'s quick-craft distribution
/// Shared by the pre-commit event preview and the ordinary click engine.
fn quickcraft_placement(menu: &Menu, inv: &Inventory, idx: usize, source: &ItemStack) -> Option<(ItemStack, i32)> {
    let n = menu.qc_slots.len();
    if idx >= menu.slots.len()
        || !can_item_quick_replace(menu, inv, idx, source, true)
        || !slot_may_place(menu, idx, source)
        || (menu.qc_type != 2 && source.count < n as i32)
        || !menus::can_drag_to(menu, idx)
    {
        return None;
    }
    let current = slot_get(menu, inv, idx);
    let carry = if current.is_empty() { 0 } else { current.count };
    let max = max_stack_size(source).min(slot_max_stack(menu, idx, source));
    let mut placed = source.clone();
    placed.count = (quickcraft_place_count(n, menu.qc_type, source) + carry).min(max);
    let added = placed.count - carry;
    Some((placed, added))
}

/// Paper's `InventoryDragEvent.getNewItems`, before ANY slot/cursor mutation.
/// Includes the one-slot normal-pickup shortcut: otherwise an ordinary one-item
/// gadget could bypass the drag veto.
/// Call only after the server's listener-mask test.
pub fn preview_quickcraft(menu: &Menu, inv: &Inventory, button: i8) -> Option<Vec<(i32, ItemStack)>> {
    if quickcraft_header(button as i32) != 2 || menu.qc_status != 1
        || menu.qc_slots.is_empty() || (menu.qc_slots.len() == 1 && menu.qc_type == 2)
    {
        return None;
    }
    let source = menu.carried.0.as_ref().filter(|s| !s.is_empty())?;
    Some(menu.qc_slots.iter().filter_map(|&idx| {
        quickcraft_placement(menu, inv, idx, source).map(|(stack, _)| (idx as i32, stack))
    }).collect())
}

/// `AbstractContainerMenu.doClick`.
fn do_click(ctx: &mut MenuCtx, menu: &mut Menu, slot_index: i32, button: i32, container_input: i32) {
    if container_input == input::QUICK_CRAFT {
        // --- drag handling (quickcraft) ---
        let expected = menu.qc_status;
        menu.qc_status = quickcraft_header(button);
        if (expected != 1 || menu.qc_status != 2) && expected != menu.qc_status {
            reset_quickcraft(menu);
        } else if menu.carried.0.is_none() {
            reset_quickcraft(menu);
        } else if menu.qc_status == 0 {
            menu.qc_type = quickcraft_type(button);
            // `isValidQuickcraftType`: 0/1 always; 2 = clone-drag,
            // creative only.
            if menu.qc_type == 0 || menu.qc_type == 1 || (menu.qc_type == 2 && ctx.creative) {
                menu.qc_status = 1;
                menu.qc_slots.clear();
            } else {
                reset_quickcraft(menu);
            }
        } else if menu.qc_status == 1 {
            if slot_index < 0 || slot_index as usize >= menu.slots.len() {
                return;
            }
            let idx = slot_index as usize;
            let carried = slot_item(&menu.carried);
            if can_item_quick_replace(menu, ctx.inv, idx, &carried, true)
                && slot_may_place(menu, idx, &carried)
                && (menu.qc_type == 2 || carried.count > menu.qc_slots.len() as i32)
                && menus::can_drag_to(menu, idx)
                && !menu.qc_slots.contains(&idx)
            {
                menu.qc_slots.push(idx);
            }
        } else if menu.qc_status == 2 {
            if !menu.qc_slots.is_empty() {
                if menu.qc_slots.len() == 1 {
                    let idx = menu.qc_slots[0] as i32;
                    reset_quickcraft(menu);
                    do_click(ctx, menu, idx, menu.qc_type, input::PICKUP);
                    return;
                }
                let source = slot_item(&menu.carried);
                if source.is_empty() {
                    reset_quickcraft(menu);
                    return;
                }
                let mut remaining = source.count;
                // Index iteration does not clone the drag's slot vector.
                for i in 0..menu.qc_slots.len() {
                    let idx = menu.qc_slots[i];
                    if let Some((placed, added)) = quickcraft_placement(menu, ctx.inv, idx, &source) {
                        remaining -= added;
                        slot_set_notify(ctx, menu, idx, placed);
                    }
                }
                let mut new_carried = source;
                new_carried.count = remaining;
                menu.carried = to_slot(new_carried);
            }
            reset_quickcraft(menu);
        } else {
            reset_quickcraft(menu);
        }
    } else if menu.qc_status != 0 {
        reset_quickcraft(menu);
    } else if (container_input == input::PICKUP || container_input == input::QUICK_MOVE)
        && is_container_click_button(button)
    {
        let action = get_click_action(button);
        if slot_index == SLOT_CLICKED_OUTSIDE as i32 {
            // Clicked outside the window with a carried stack → drop it.
            if menu.carried.0.is_some() {
                let carried = slot_item(&menu.carried);
                if action == ClickAction::Primary {
                    ctx.drops.push((carried, true));
                    menu.carried = Slot(None);
                } else {
                    let mut c = carried;
                    let one = split(&mut c, 1);
                    ctx.drops.push((one, true));
                    menu.carried = to_slot(c);
                }
            }
        } else if container_input == input::QUICK_MOVE {
            if slot_index < 0 || slot_index as usize >= menu.slots.len() {
                return;
            }
            let idx = slot_index as usize;
            if !menus::slot_may_pickup_menu(menu, ctx.inv, idx, ctx.xp_level, ctx.creative) {
                return;
            }
            let mut clicked_stack = menus::quick_move(ctx, menu, idx);
            while !clicked_stack.is_empty()
                && same_item(&slot_get(menu, ctx.inv, idx), &clicked_stack)
            {
                clicked_stack = menus::quick_move(ctx, menu, idx);
            }
        } else {
            if slot_index < 0 || slot_index as usize >= menu.slots.len() {
                return;
            }
            let idx = slot_index as usize;
            let clicked = slot_get(menu, ctx.inv, idx);
            let carried = slot_item(&menu.carried);
            // `tryItemClickBehaviourOverride`
            // runs for the *carried* stack (`overrideStackedOnOther`) and then
            // the clicked one (`overrideOtherStackedOnMe`), before the default
            // pickup/place chain.
            let overridden = try_item_click_behaviour_override(ctx, menu, idx, action, &clicked, &carried);
            if !overridden && clicked.is_empty() {
                if !carried.is_empty() {
                    let amount = if action == ClickAction::Primary { carried.count } else { 1 };
                    let left = safe_insert(ctx, menu, idx, carried, amount);
                    menu.carried = to_slot(left);
                }
            } else if !overridden
                && menus::slot_may_pickup_menu(menu, ctx.inv, idx, ctx.xp_level, ctx.creative)
            {
                if carried.is_empty() {
                    let amount = if action == ClickAction::Primary {
                        clicked.count
                    } else {
                        (clicked.count + 1) / 2
                    };
                    if let Some(taken) = try_remove(ctx, menu, idx, amount, i32::MAX) {
                        menu.carried = to_slot(taken.clone());
                        let _ = menus::on_take(ctx, menu, idx, &taken);
                        // `ResultSlot.onTake` refills the grid, and each grid write
                        // notifies the result (`notify_craft_grid`); nothing more to recompute here.
                    }
                } else if slot_may_place(menu, idx, &carried) {
                    if same_item_same_components(&clicked, &carried) {
                        let amount = if action == ClickAction::Primary { carried.count } else { 1 };
                        let left = safe_insert(ctx, menu, idx, carried, amount);
                        menu.carried = to_slot(left);
                    } else if carried.count <= slot_max_stack(menu, idx, &carried) {
                        menu.carried = to_slot(clicked);
                        slot_set_notify(ctx, menu, idx, carried);
                    }
                } else if same_item_same_components(&clicked, &carried) {
                    // can't place, but same kind → pull some into carried.
                    let max_add = max_stack_size(&carried) - carried.count;
                    if let Some(taken) = try_remove(ctx, menu, idx, clicked.count, max_add) {
                        let mut c = slot_item(&menu.carried);
                        c.count += taken.count;
                        menu.carried = to_slot(c);
                        let _ = menus::on_take(ctx, menu, idx, &taken);
                    }
                }
            }
            // `slot.setChanged()` — mark the backing dirty (already covered
            // by slot_set on writes; an unchanged slot stays clean).
        }
    } else if container_input == input::SWAP && ((0..9).contains(&button) || button == 40) {
        // Hotbar-swap: `inventory.getItem(buttonNum)` — `Inventory.getItem`
        // indexes the 36 `items` (hotbar 0..9 → menu slots 36..45) for
        // 0..9, and the offhand (menu slot 45, `getItem(40)` via
        // `EQUIPMENT_SLOT_MAPPING`) for button 40. When the hotbar slot is
        // empty vanilla moves the clicked slot's stack INTO it (source empty
        // → else-branch below handles the transfer), mirroring
        // `pickSlot`-style swaps — the offhand mapping is the 40→offhand
        // equipment entry, not flat 45. The clicked slot must land exactly
        // in the hotbar slot (or offhand), never a different main slot.
        if slot_index < 0 || slot_index as usize >= menu.slots.len() {
            return;
        }
        let idx = slot_index as usize;
        let src_flat = if button == 40 { 45 } else { (36 + button) as usize };
        let mut source = ctx.inv.slots[src_flat].0.clone().unwrap_or_else(empty_stack);
        let target = slot_get(menu, ctx.inv, idx);
        if !source.is_empty() || !target.is_empty() {
            // Clicking the hotbar/offhand slot itself with its own SWAP button
            // is a no-op in vanilla ordering terms (`inventory.setItem(same)`
            // + `setByPlayer(same)`); without this, `to_slot(target)`
            // `slot_set(same)` double-writes and the diff echoes a ghost.
            // The source is a flat inventory index (`36 + button`), NOT a
            // menu index: comparing it to `idx` only matches the same slot in
            // the 46-slot player menu. In a grindstone, menu slot 37 is flat 43
            // while hotbar 1 is flat 37, so the numbers collide without being
            // the same slot. Compare the backing instead
            // (`inventory.getItem(buttonNum)`
            // is always the player's own slot, `slots.get(slotIndex)` is the menu's).
            if menu.slots[idx].backing == Backing::Inv(src_flat) {
                return;
            }
            if source.is_empty() {
                if menus::slot_may_pickup_menu(menu, ctx.inv, idx, ctx.xp_level, ctx.creative) {
                    let mut swapped = target.clone();
                    // `FurnaceResultSlot` inherits the no-op `onSwapCraft`, so
                    // its onTake sees removeCount == 0 and awards no positive
                    // crafted stat.
                    if !matches!(menu.slots[idx].kind, SlotKind::FurnaceResult) {
                        crafted_by(ctx, menu, idx, &mut swapped);
                    }
                    ctx.inv.slots[src_flat] = to_slot(swapped);
                    ctx.inv.dirty.insert(src_flat);
                    on_swap_craft(menu, ctx, idx, target.count);
                    slot_set_notify(ctx, menu, idx, empty_stack());
                    let _ = menus::on_take(ctx, menu, idx, &target);
                }
            } else if target.is_empty() {
                if slot_may_place(menu, idx, &source) {
                    let max = slot_max_stack(menu, idx, &source);
                    if source.count > max {
                        let split_off = split(&mut source, max);
                        slot_set_notify(ctx, menu, idx, split_off);
                        ctx.inv.slots[src_flat] = to_slot(source);
                        ctx.inv.dirty.insert(src_flat);
                    } else {
                        ctx.inv.slots[src_flat] = Slot(None);
                        ctx.inv.dirty.insert(src_flat);
                        slot_set_notify(ctx, menu, idx, source);
                    }
                }
            } else if menus::slot_may_pickup_menu(menu, ctx.inv, idx, ctx.xp_level, ctx.creative)
                && slot_may_place(menu, idx, &source)
            {
                let max = slot_max_stack(menu, idx, &source);
                if source.count > max {
                    let split_off = split(&mut source, max);
                    slot_set_notify(ctx, menu, idx, split_off);
                    ctx.inv.slots[src_flat] = to_slot(source);
                    ctx.inv.dirty.insert(src_flat);
                    let _ = menus::on_take(ctx, menu, idx, &target);
                    if let Some(left) = ctx.inv.add(target.clone()) {
                        ctx.drops.push((left, true));
                    }
                } else {
                    ctx.inv.slots[src_flat] = to_slot(target.clone());
                    ctx.inv.dirty.insert(src_flat);
                    slot_set_notify(ctx, menu, idx, source);
                    let _ = menus::on_take(ctx, menu, idx, &target);
                }
            }
        }
        ctx.equipment_dirty = true;
    } else if container_input == input::CLONE
        && ctx.creative
        && menu.carried.0.is_none()
        && slot_index >= 0
    {
        if (slot_index as usize) < menu.slots.len() {
            let item = slot_get(menu, ctx.inv, slot_index as usize);
            if !item.is_empty() {
                let mut clone = item;
                clone.count = max_stack_size(&clone);
                crafted_by(ctx, menu, slot_index as usize, &mut clone);
                menu.carried = to_slot(clone);
            }
        }
    } else if container_input == input::THROW && menu.carried.0.is_none() && slot_index >= 0 {
        let idx = slot_index as usize;
        if idx >= menu.slots.len() {
            return;
        }
        let amount = if button == 0 { 1 } else { slot_get(menu, ctx.inv, idx).count };
        // `player.canDropItems()` — spectators can't (non-spectator gated
        // upstream); treat as always-true otherwise.
        let item = safe_take(ctx, menu, idx, amount, i32::MAX);
        if item.is_empty() {
            return;
        }
        ctx.drops.push((item, true));
        if button == 1 {
            // `while same item` — repeat until the slot runs out.
            loop {
                let cur = slot_get(menu, ctx.inv, idx);
                let prev = ctx.drops.last().map(|(s, _)| s.clone()).unwrap_or_else(empty_stack);
                if cur.is_empty() || !same_item(&cur, &prev) {
                    break;
                }
                let next = safe_take(ctx, menu, idx, amount, i32::MAX);
                if next.is_empty() {
                    break;
                }
                ctx.drops.push((next, true));
            }
        }
    } else if container_input == input::PICKUP_ALL && slot_index >= 0 {
        let idx = slot_index as usize;
        if idx >= menu.slots.len() {
            return;
        }
        let mut carried = slot_item(&menu.carried);
        if !carried.is_empty()
            && (slot_get(menu, ctx.inv, idx).is_empty()
                || !menus::slot_may_pickup_menu(menu, ctx.inv, idx, ctx.xp_level, ctx.creative))
        {
            let (start, step): (i32, i32) = if button == 0 { (0, 1) } else { (menu.slots.len() as i32 - 1, -1) };
            for pass in 0..2 {
                let mut i = start;
                while i >= 0 && (i as usize) < menu.slots.len() && carried.count < max_stack_size(&carried) {
                    i += step;
                    let t = (i - step) as usize;
                    let cur = slot_get(menu, ctx.inv, t);
                    if cur.is_empty()
                        || !can_item_quick_replace(menu, ctx.inv, t, &carried, true)
                        || !menus::slot_may_pickup_menu(menu, ctx.inv, t, ctx.xp_level, ctx.creative)
                        || !menus::can_take_for_pick_all(menu, t)
                    {
                        continue;
                    }
                    if pass != 0 || cur.count != max_stack_size(&cur) {
                        let removed = safe_take(ctx, menu, t, cur.count, max_stack_size(&carried) - carried.count);
                        carried.count += removed.count;
                    }
                }
            }
            menu.carried = to_slot(carried);
        }
    }
}

/// Key of the carried (cursor) stack in
/// [`Inventory::bundle_selected`] — vanilla keeps the selection on the
/// `BundleContents` object, which for the cursor is not a slot.
pub const CARRIED_KEY: usize = usize::MAX;

/// Top bit tag of a menu-local bundle-selection key (flat inventory slots are
/// `0..46`; [`CARRIED_KEY`] is `usize::MAX`). A local key names one
/// [`Backing::Local`] slot of one open menu, so selections never leak between
/// containers.
const LOCAL_KEY_TAG: usize = 1 << (usize::BITS - 1);

/// Selection key for a menu-local (`Backing::Local`) bundle slot: a mix of the
/// open menu's container identity (`id` + kind/position/entity) and the local
/// slot index, tagged with [`LOCAL_KEY_TAG`]. Including the identity keeps a
/// closed menu's selection from leaking into another container (or into a
/// later open that recycles the container id).
pub fn local_bundle_key(menu: &Menu, local_index: usize) -> usize {
    local_bundle_key_parts(menu.id, &menu.kind, local_index)
}

/// [`local_bundle_key`] for the container-0 player inventory menu
/// (`MenuKind::Player`, id 0), rebuilt per click, whose menu-local slots are
/// the 2x2 craft grid.
pub fn player_local_bundle_key(local_index: usize) -> usize {
    local_bundle_key_parts(0, &crate::MenuKind::Player, local_index)
}

fn local_bundle_key_parts(container_id: i32, kind: &crate::MenuKind, local_index: usize) -> usize {
    use std::hash::{Hash, Hasher};
    use crate::MenuKind;
    let mut h = rustc_hash::FxHasher::default();
    container_id.hash(&mut h);
    std::mem::discriminant(kind).hash(&mut h);
    match kind {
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
        | MenuKind::Crafter { pos } => pos.hash(&mut h),
        MenuKind::Chest { pos, pos2, rows } => {
            pos.hash(&mut h);
            pos2.hash(&mut h);
            rows.hash(&mut h);
        }
        MenuKind::EntityChest { entity, rows } => {
            entity.hash(&mut h);
            rows.hash(&mut h);
        }
        MenuKind::EntityHopper { entity } | MenuKind::Merchant { entity_id: entity } => entity.hash(&mut h),
        MenuKind::MountInventory { entity, mount_type } => {
            entity.hash(&mut h);
            mount_type.hash(&mut h);
        }
        MenuKind::TeamInventory { team, rows } => {
            team.hash(&mut h);
            rows.hash(&mut h);
        }
        MenuKind::Gui { rows } | MenuKind::FreeGui { rows } => rows.hash(&mut h),
        MenuKind::Player => {}
    }
    local_index.hash(&mut h);
    let key = (h.finish() as usize) | LOCAL_KEY_TAG;
    if key == CARRIED_KEY { key ^ 0x5555_5555 } else { key }
}

/// Whether `key` names a menu-local (`Backing::Local`) bundle slot rather
/// than a flat inventory slot or [`CARRIED_KEY`].
pub fn is_local_bundle_key(key: usize) -> bool {
    key != CARRIED_KEY && key & LOCAL_KEY_TAG != 0
}

/// Selection key for a menu slot: the flat inventory slot for inv-backed
/// slots (`container-0` and every menu's player slots), a [`local_bundle_key`]
/// for menu-local slots (chest/shulker/barrel copies, crafting grids, mount
/// storage), and [`CARRIED_KEY`] for the cursor. Vanilla keeps the selection
/// on the `BundleContents` object itself; the port keeps it per slot, with
/// local keys carrying the menu identity.
pub fn bundle_key(menu: &Menu, index: usize) -> Option<usize> {
    match menu.slots.get(index)?.backing {
        Backing::Inv(i) => Some(i),
        Backing::Local(local) => Some(local_bundle_key(menu, local)),
    }
}

/// `AbstractContainerMenu.tryItemClickBehaviourOverride`
/// the carried stack's
/// `overrideStackedOnOther` first, then the clicked stack's
/// `overrideOtherStackedOnMe`.
fn try_item_click_behaviour_override(
    ctx: &mut MenuCtx,
    menu: &mut Menu,
    idx: usize,
    action: ClickAction,
    clicked: &ItemStack,
    carried: &ItemStack,
) -> bool {
    if !carried.is_empty() && crate::bundle::contents_of(carried).is_some()
        && bundle_override_stacked_on_other(ctx, menu, idx, action, carried)
    {
        return true;
    }
    if !clicked.is_empty() && crate::bundle::contents_of(clicked).is_some()
        && bundle_override_other_stacked_on_me(ctx, menu, idx, action, clicked, carried)
    {
        return true;
    }
    false
}

/// The mutable contents of the stack at `key` (a menu slot or the cursor),
/// seeded with its remembered selected index (`BundleContents.Mutable(contents)`
/// copies `selectedItem`). A deselect bridged into this click by
/// [`Inventory::bundle_pending`] counts as the live selection: the client
/// sends it immediately before the extraction click, and without it the
/// extraction would always take the first entry.
fn bundle_mutable(inv: &Inventory, key: Option<usize>, stack: &ItemStack) -> crate::bundle::Mutable {
    let initial = crate::bundle::contents_of(stack).unwrap_or_default();
    let mut m = crate::bundle::Mutable::new(&initial);
    if let Some(sel) = key.and_then(|k| {
        inv.bundle_selected.get(&k).copied().or_else(|| inv.bundle_pending.get(&k).copied())
    }) {
        m.selected_item = sel;
    }
    m
}

/// Write the mutable contents back onto the stack at `key` and remember its
/// selected index (`stack.set(DataComponents.BUNDLE_CONTENTS, contents
/// .toImmutable())`). The pending bridge entry dies here too: an extraction
/// consumed it, anything else never needed it.
fn bundle_store(inv: &mut Inventory, key: Option<usize>, contents: &crate::bundle::Mutable, stack: &mut ItemStack) {
    crate::bundle::set_contents(stack, &contents.to_immutable());
    if let Some(key) = key {
        if contents.selected_item == crate::bundle::NO_SELECTED_ITEM_INDEX {
            inv.bundle_selected.remove(&key);
        } else {
            inv.bundle_selected.insert(key, contents.selected_item);
        }
        inv.bundle_pending.remove(&key);
    }
}

/// `BundleContents.Mutable.tryTransfer`: take
/// up to the free weight out of the clicked slot and into the bundle.
fn bundle_try_transfer(
    ctx: &mut MenuCtx,
    menu: &mut Menu,
    idx: usize,
    contents: &mut crate::bundle::Mutable,
) -> i32 {
    let other = slot_get(menu, ctx.inv, idx);
    if !crate::bundle::can_item_be_in_bundle(&other) {
        return 0;
    }
    let max_amount = contents.max_amount_for(&other);
    if max_amount <= 0 {
        return 0;
    }
    let mut taken = safe_take(ctx, menu, idx, other.count, max_amount);
    contents.try_insert(&mut taken)
}

/// `BundleItem.overrideStackedOnOther` with the
/// carried stack as `self`.
fn bundle_override_stacked_on_other(
    ctx: &mut MenuCtx,
    menu: &mut Menu,
    idx: usize,
    action: ClickAction,
    self_stack: &ItemStack,
) -> bool {
    if self_stack.count != 1 {
        return false;
    }
    let other = slot_get(menu, ctx.inv, idx);
    let mut contents = bundle_mutable(ctx.inv, Some(CARRIED_KEY), self_stack);
    if action == ClickAction::Primary && !other.is_empty() {
        if bundle_try_transfer(ctx, menu, idx, &mut contents) > 0 {
            ctx.bundle_sounds.push(crate::bundle::Sound::Insert);
        } else {
            ctx.bundle_sounds.push(crate::bundle::Sound::InsertFail);
        }
        let mut carried = self_stack.clone();
        bundle_store(ctx.inv, Some(CARRIED_KEY), &contents, &mut carried);
        menu.carried = to_slot(carried);
        return true;
    }
    if action == ClickAction::Secondary && other.is_empty() {
        if let Some(removed) = contents.remove_one() {
            // `slot.safeInsert(itemStack)` — the whole stack into the empty
            // slot, capped by its max stack size.
            let max = slot_max_stack(menu, idx, &removed);
            let left = safe_insert(ctx, menu, idx, removed, max);
            if !left.is_empty() {
                let mut rest = left;
                contents.try_insert(&mut rest);
            } else {
                ctx.bundle_sounds.push(crate::bundle::Sound::RemoveOne);
            }
        }
        let mut carried = self_stack.clone();
        bundle_store(ctx.inv, Some(CARRIED_KEY), &contents, &mut carried);
        menu.carried = to_slot(carried);
        return true;
    }
    false
}

/// `BundleItem.overrideOtherStackedOnMe` with the
/// clicked stack as `self`.
fn bundle_override_other_stacked_on_me(
    ctx: &mut MenuCtx,
    menu: &mut Menu,
    idx: usize,
    action: ClickAction,
    self_stack: &ItemStack,
    other: &ItemStack,
) -> bool {
    if self_stack.count != 1 {
        return false;
    }
    let key = bundle_key(menu, idx);
    if action == ClickAction::Primary && other.is_empty() {
        // `toggleSelectedItem(self, -1)`.
        if let Some(k) = key { ctx.inv.bundle_selected.remove(&k); }
        return false;
    }
    if !slot_allow_mod(menu, ctx, idx) {
        return false;
    }
    let mut contents = bundle_mutable(ctx.inv, key, self_stack);
    if action == ClickAction::Primary && !other.is_empty() {
        let mut incoming = other.clone();
        let inserted = contents.try_insert(&mut incoming);
        if inserted > 0 {
            ctx.bundle_sounds.push(crate::bundle::Sound::Insert);
            // The cursor keeps whatever did not fit
            // (`ItemStack.shrink` on the carried stack).
            menu.carried = to_slot(incoming);
        } else {
            ctx.bundle_sounds.push(crate::bundle::Sound::InsertFail);
        }
        let mut clicked = self_stack.clone();
        bundle_store(ctx.inv, key, &contents, &mut clicked);
        slot_set(menu, ctx.inv, idx, clicked);
        return true;
    }
    if action == ClickAction::Secondary && other.is_empty() {
        if let Some(removed) = contents.remove_one() {
            ctx.bundle_sounds.push(crate::bundle::Sound::RemoveOne);
            menu.carried = to_slot(removed);
        }
        let mut clicked = self_stack.clone();
        bundle_store(ctx.inv, key, &contents, &mut clicked);
        slot_set(menu, ctx.inv, idx, clicked);
        return true;
    }
    if let Some(k) = key { ctx.inv.bundle_selected.remove(&k); }
    false
}

// ---------------------------------------------------------------------------
// `Slot` operation ports
// ---------------------------------------------------------------------------

/// `Slot.remove` / the slot container's `removeItem`.
/// `ResultContainer.removeItem` returns the whole stack regardless of the
/// requested count, and `MerchantContainer`
/// special-cases its result slot the same way.
/// Furnace and loom outputs live in ordinary containers and keep the normal
/// `ContainerHelper.removeItem` count semantics.
fn remove(ctx: &mut MenuCtx, menu: &mut Menu, index: usize, amount: i32) -> ItemStack {
    let cur = slot_get(menu, ctx.inv, index);
    if cur.is_empty() {
        return empty_stack();
    }
    let whole_stack = matches!(
        menu.slots[index].kind,
        SlotKind::CraftResult
            | SlotKind::CombinerResult
            | SlotKind::CartographyResult
            | SlotKind::StonecutterResult
            | SlotKind::MerchantResult
            | SlotKind::CrafterResult
    );
    let take = if whole_stack { cur.count } else { cur.count.min(amount) };
    if take <= 0 {
        return empty_stack();
    }
    let mut out = cur.clone();
    out.count = take;
    let mut rem = cur;
    rem.count -= take;
    // `TransientCraftingContainer.removeItem` notifies after it removes something.
    slot_set_notify(ctx, menu, index, rem);
    out
}

/// `Slot.tryRemove`.
fn try_remove(ctx: &mut MenuCtx, menu: &mut Menu, index: usize, mut amount: i32, max_amount: i32) -> Option<ItemStack> {
    if !menus::slot_may_pickup_menu(menu, ctx.inv, index, ctx.xp_level, ctx.creative) {
        return None;
    }
    if !slot_allow_mod(menu, ctx, index) && max_amount < slot_get(menu, ctx.inv, index).count {
        return None;
    }
    amount = amount.min(max_amount);
    let mut result = remove(ctx, menu, index, amount);
    if result.is_empty() {
        return None;
    }
    if slot_get(menu, ctx.inv, index).is_empty() {
        // `setByPlayer(EMPTY, result)` writes the empty slot again: a second notification.
        menus::notify_craft_grid(ctx, menu, index);
    }
    // `CartographyTableMenu.resultSlot.onTake` → `onCraftedBy`:
    // the map post-processing runs on the stack the slot hands out.
    crafted_by(ctx, menu, index, &mut result);
    Some(result)
}

/// `Slot.safeTake` — tryRemove + `onTake`.
fn safe_take(ctx: &mut MenuCtx, menu: &mut Menu, index: usize, amount: i32, max_amount: i32) -> ItemStack {
    match try_remove(ctx, menu, index, amount, max_amount) {
        Some(taken) => {
            let _ = menus::on_take(ctx, menu, index, &taken);
            taken
        }
        None => empty_stack(),
    }
}

/// `Slot.set` / `setByPlayer`: the write reaches the container's `setItem`, which
/// notifies a craft-grid cell's menu (`menus::notify_craft_grid`).
pub(crate) fn slot_set_notify(ctx: &mut MenuCtx, menu: &mut Menu, index: usize, stack: ItemStack) {
    slot_set(menu, ctx.inv, index, stack);
    menus::notify_craft_grid(ctx, menu, index);
}

/// `Slot.safeInsert`: push up to `amount` of `input`
/// into the slot; returns the remainder.
fn safe_insert(ctx: &mut MenuCtx, menu: &mut Menu, index: usize, mut input: ItemStack, amount: i32) -> ItemStack {
    if input.is_empty() || !slot_may_place(menu, index, &input) {
        return input;
    }
    let slot_stack = slot_get(menu, ctx.inv, index);
    let transferable = amount
        .min(input.count)
        .min(slot_max_stack(menu, index, &input) - slot_stack.count);
    if transferable <= 0 {
        return input;
    }
    if slot_stack.is_empty() {
        let placed = split(&mut input, transferable);
        slot_set_notify(ctx, menu, index, placed);
    } else if same_item_same_components(&slot_stack, &input) {
        input.count -= transferable;
        let mut s = slot_stack;
        s.count += transferable;
        slot_set_notify(ctx, menu, index, s);
    }
    input
}

/// `slot.allowModification` with ctx access (armor pickup etc.).
fn slot_allow_mod(menu: &Menu, ctx: &MenuCtx, index: usize) -> bool {
    crate::slot_allow_modification(menu, ctx.inv, index, ctx.creative, ctx.xp_level)
}

/// `Slot.onSwapCraft` — `ResultSlot`/`ItemCombinerMenu` result slots count
/// swap-crafts (ResultSlot.onSwapCraft → removeCount += count). Consumption
/// happens via `onTake` — our `menus::on_take` consumes by recipe.
fn on_swap_craft(menu: &mut Menu, ctx: &mut MenuCtx, index: usize, count: i32) {
    match menu.slots[index].kind {
        SlotKind::CraftResult | SlotKind::CombinerResult => {
            // `ResultSlot.onSwapCraft(count)` → consumed on the following
            // `onTake` — vanilla increments removeCount; our `on_take` uses
            // the stack itself, so nothing to do.
            let _ = (menu, ctx, count);
        }
        _ => {}
    }
}

/// `getQuickcraftHeader`/`getQuickcraftType`.
fn quickcraft_header(mask: i32) -> i32 {
    mask & 3
}
fn quickcraft_type(mask: i32) -> i32 {
    (mask >> 2) & 3
}

/// `resetQuickCraft`.
fn reset_quickcraft(menu: &mut Menu) {
    menu.qc_status = 0;
    menu.qc_slots.clear();
}

// ---------------------------------------------------------------------------
// `moveItemStackTo`
// ---------------------------------------------------------------------------

/// Move `stack` into menu slots `[start,end)` (menu slot indices),
/// `backwards` = iterate from the end. Mutates `stack` to the leftover;
/// returns whether anything moved.
pub fn move_item_stack_to(
    ctx: &mut MenuCtx,
    menu: &mut Menu,
    stack: &mut ItemStack,
    start: usize,
    end: usize,
    backwards: bool,
) -> bool {
    let mut changed = false;
    let step = |i: usize, start: usize, end: usize, backwards: bool| -> Option<usize> {
        if backwards {
            if i > start { Some(i - 1) } else { None }
        } else if i + 1 < end {
            Some(i + 1)
        } else {
            None
        }
    };
    let _ = step;

    if is_stackable(stack) {
        let mut i = if backwards { end as i32 - 1 } else { start as i32 };
        while !stack.is_empty() && (if backwards { i >= start as i32 } else { i < end as i32 }) {
            let idx = i as usize;
            let target = slot_get(menu, ctx.inv, idx);
            if !target.is_empty()
                && same_item_same_components(stack, &target)
                && slot_may_place(menu, idx, stack)
            {
                let total = target.count + stack.count;
                let max = slot_max_stack(menu, idx, &target);
                if total <= max {
                    stack.count = 0;
                    let mut t = target;
                    t.count = total;
                    slot_set(menu, ctx.inv, idx, t);
                    changed = true;
                } else if target.count < max {
                    stack.count -= max - target.count;
                    let mut t = target;
                    t.count = max;
                    slot_set(menu, ctx.inv, idx, t);
                    changed = true;
                }
            }
            i += if backwards { -1 } else { 1 };
        }
    }
    if !stack.is_empty() {
        let mut i = if backwards { end as i32 - 1 } else { start as i32 };
        while if backwards { i >= start as i32 } else { i < end as i32 } {
            let idx = i as usize;
            let target = slot_get(menu, ctx.inv, idx);
            if target.is_empty() && slot_may_place(menu, idx, stack) {
                let max = slot_max_stack(menu, idx, stack);
                let placed = split(stack, stack.count.min(max));
                slot_set_notify(ctx, menu, idx, placed);
                changed = true;
                break;
            }
            i += if backwards { -1 } else { 1 };
        }
    }
    changed
}

/// Read-only preview of the destination slot indices that a chest-shaped `QUICK_MOVE`
/// (such as `MenuKind::FreeGui`) from `index` would write into, without mutating state.
pub fn preview_quick_move_targets(menu: &Menu, inv: &Inventory, index: usize) -> Vec<usize> {
    let mut targets = Vec::new();
    if index >= menu.slots.len() {
        return targets;
    }
    let stack = slot_get(menu, inv, index);
    if stack.is_empty() {
        return targets;
    }
    let chest_slots = menu.locals.len();
    let (start, end, backwards) = if index < chest_slots {
        (chest_slots, (chest_slots + 36).min(menu.slots.len()), true)
    } else {
        (0, chest_slots.min(menu.slots.len()), false)
    };
    let mut remaining = stack.count;
    if is_stackable(&stack) {
        let mut i = if backwards { end as i32 - 1 } else { start as i32 };
        while remaining > 0 && (if backwards { i >= start as i32 } else { i < end as i32 }) {
            let idx = i as usize;
            let target = slot_get(menu, inv, idx);
            if !target.is_empty()
                && same_item_same_components(&stack, &target)
                && slot_may_place(menu, idx, &stack)
            {
                let max = slot_max_stack(menu, idx, &target);
                if target.count < max {
                    let add = remaining.min(max - target.count);
                    remaining -= add;
                    targets.push(idx);
                }
            }
            i += if backwards { -1 } else { 1 };
        }
    }
    if remaining > 0 {
        let mut i = if backwards { end as i32 - 1 } else { start as i32 };
        while if backwards { i >= start as i32 } else { i < end as i32 } {
            let idx = i as usize;
            let target = slot_get(menu, inv, idx);
            if target.is_empty() && slot_may_place(menu, idx, &stack) {
                targets.push(idx);
                break;
            }
            i += if backwards { -1 } else { 1 };
        }
    }
    targets
}

#[cfg(test)]
mod bundle_click_tests {
    use super::*;
    use beichen_world::World;

    fn stack(name: &str, count: i32) -> ItemStack {
        let item = mc_data::item::Item::from_name(name).expect(name);
        ItemStack { item, count, patch: Default::default() }
    }

    #[test]
    fn carried_bundle_absorbs_the_clicked_stack() {
        let dir = std::env::temp_dir().join(format!("beichen-bundle-click-{}", std::process::id()));
        let world = World::open(dir, None).expect("world");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        // Flat 9 (menu slot 9) holds stone; the cursor holds the bundle.
        inv.slots[9] = to_slot(stack("minecraft:stone", 64));
        menu.carried = to_slot(stack("minecraft:bundle", 1));
        let mut ctx = MenuCtx {
            inv: &mut inv,
            world: &world,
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
        };
        clicked(&mut ctx, &mut menu, 9, 0, input::PICKUP);
        assert!(ctx.inv.slots[9].0.is_none(), "stone moved out of the slot");
        assert_eq!(ctx.bundle_sounds, vec![crate::bundle::Sound::Insert]);
        let carried = menu.carried.0.clone().expect("carried stack");
        let contents = crate::bundle::contents_of(&carried).expect("bundle contents");
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0].count, 64);
        assert_eq!(contents[0].item, stack("minecraft:stone", 1).item.0 as i32);
    }

    /// `BundleItem.overrideOtherStackedOnMe` SECONDARY with an empty carried
    /// stack: `removeOne` takes the whole entry
    /// stack ( removes the list entry and copies
    /// it), so an 8-stone entry lands on the cursor intact.
    #[test]
    fn secondary_click_takes_one_out_of_the_bundle() {
        let dir = std::env::temp_dir().join(format!("beichen-bundle-take-{}", std::process::id()));
        let world = World::open(dir, None).expect("world");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        let mut bundle = stack("minecraft:bundle", 1);
        crate::bundle::set_contents(
            &mut bundle,
            &[crate::bundle::stack_to_template(&stack("minecraft:stone", 8))],
        );
        inv.slots[9] = to_slot(bundle);
        let mut ctx = MenuCtx {
            inv: &mut inv,
            world: &world,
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
        };
        clicked(&mut ctx, &mut menu, 9, 1, input::PICKUP);
        let carried = menu.carried.0.clone().expect("the entry stack on the cursor");
        assert_eq!(carried.item.name(), "minecraft:stone");
        assert_eq!(carried.count, 8);
        let left =
            crate::bundle::contents_of(&ctx.inv.slots[9].0.clone().expect("bundle")).expect("contents");
        assert!(left.is_empty(), "the entry left the bundle, got {left:?}");
        assert_eq!(ctx.bundle_sounds, vec![crate::bundle::Sound::RemoveOne]);
    }

    /// A bundle with the three entries `[stone×8, dirt×4, sand×2]` — extraction
    /// index 1 is the dirt, index 0 the stone.
    fn three_entry_bundle() -> ItemStack {
        let mut bundle = stack("minecraft:bundle", 1);
        crate::bundle::set_contents(
            &mut bundle,
            &[
                crate::bundle::stack_to_template(&stack("minecraft:stone", 8)),
                crate::bundle::stack_to_template(&stack("minecraft:dirt", 4)),
                crate::bundle::stack_to_template(&stack("minecraft:sand", 2)),
            ],
        );
        bundle
    }

    fn make_ctx<'a>(inv: &'a mut Inventory, world: &'a World) -> MenuCtx<'a> {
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

    fn temp_world(tag: &str) -> World {
        let dir = std::env::temp_dir().join(format!("beichen-bundle-{tag}-{}", std::process::id()));
        World::open(dir, None).expect("world")
    }

    /// The extraction gesture's packet order: the scrolled-to index survives
    /// the deselect bridge (`bundle_selected` → `bundle_pending` on the `-1`)
    /// so the secondary click ejects entry 1 (dirt), not the first one.
    #[test]
    fn deselect_bridge_extracts_the_scrolled_entry() {
        let world = temp_world("bridge");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        inv.slots[9] = to_slot(three_entry_bundle());
        // The scroll selected index 1, then the `-1` of the gesture moved it
        // into the pending bridge (handle_select_bundle_item).
        inv.bundle_pending.insert(9, 1);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 9, 1, input::PICKUP);
        }
        let carried = menu.carried.0.clone().expect("extracted entry on the cursor");
        assert_eq!(carried.item.name(), "minecraft:dirt", "the scrolled-to entry is extracted, not the first");
        assert_eq!(carried.count, 4);
        let left = crate::bundle::contents_of(&inv.slots[9].0.clone().expect("bundle")).expect("contents");
        assert_eq!(left.len(), 2);
        assert!(inv.bundle_selected.get(&9).is_none(), "extraction clears the selection");
        assert!(inv.bundle_pending.is_empty(), "the bridge is spent");
    }

    /// Same extraction with the selection still live (no deselect arrived):
    /// the scrolled-to index wins over the first entry as well.
    #[test]
    fn live_selection_extracts_the_scrolled_entry() {
        let world = temp_world("live");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        inv.slots[9] = to_slot(three_entry_bundle());
        inv.bundle_selected.insert(9, 2);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 9, 1, input::PICKUP);
        }
        let carried = menu.carried.0.clone().expect("extracted entry on the cursor");
        assert_eq!(carried.item.name(), "minecraft:sand", "index 2 leaves the bundle");
        assert_eq!(carried.count, 2);
    }

    /// The pending bridge is spent after one click even when that click never
    /// touched the bundle: a later extraction must not resurrect a stale index.
    #[test]
    fn pending_bridge_dies_after_one_unrelated_click() {
        let world = temp_world("spent");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        inv.slots[9] = to_slot(three_entry_bundle());
        inv.slots[20] = to_slot(stack("minecraft:cobblestone", 3));
        inv.bundle_pending.insert(9, 1);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            // An ordinary pickup on an unrelated slot.
            clicked(&mut ctx, &mut menu, 20, 0, input::PICKUP);
        }
        assert!(inv.bundle_pending.is_empty(), "the bridge survives no further than the next click");
        {
            let mut ctx = make_ctx(&mut inv, &world);
            // Put the picked-up cobblestone back so the cursor is empty again.
            clicked(&mut ctx, &mut menu, 20, 0, input::PICKUP);
        }
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 9, 1, input::PICKUP);
        }
        let carried = menu.carried.0.clone().expect("extracted entry on the cursor");
        assert_eq!(carried.item.name(), "minecraft:stone", "with no selection the first entry is extracted");
    }

    /// A primary-click pickup deselects the bundle first
    /// (`overrideOtherStackedOnMe` PRIMARY with an empty cursor:
    /// `toggleSelectedItem(self, -1)`), so nothing migrates onto the cursor.
    /// Scrolling while the bundle is carried then keys the selection to the
    /// cursor, and placing the bundle into a slot moves that key along.
    #[test]
    fn pickup_and_place_migrate_the_selection_with_the_bundle() {
        let world = temp_world("pickup");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        inv.slots[9] = to_slot(three_entry_bundle());
        inv.bundle_selected.insert(9, 1);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 9, 0, input::PICKUP);
        }
        assert!(menu.carried.0.is_some(), "the bundle is on the cursor");
        assert!(inv.slots[9].0.is_none());
        assert_eq!(inv.bundle_selected.get(&9), None, "the source key is gone");
        assert_eq!(
            inv.bundle_selected.get(&CARRIED_KEY),
            None,
            "a primary-click pickup deselects the bundle, nothing migrates"
        );
        // The user scrolls while the bundle is carried
        // (`ServerboundSelectBundleItem` for the cursor), then places it.
        inv.bundle_selected.insert(CARRIED_KEY, 1);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 20, 0, input::PICKUP);
        }
        assert!(menu.carried.0.is_none(), "the bundle was placed");
        assert!(inv.slots[20].0.is_some());
        assert_eq!(inv.bundle_selected.get(&CARRIED_KEY), None);
        assert_eq!(inv.bundle_selected.get(&20).copied(), Some(1), "the selection followed the bundle into the slot");
    }

    /// A hotbar swap (SWAP input) exchanges the two slots' stacks; the
    /// selection moves to the hotbar slot with its bundle.
    #[test]
    fn hotbar_swap_migrates_the_bundle_selection() {
        let world = temp_world("swap");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        inv.slots[9] = to_slot(three_entry_bundle());
        inv.bundle_selected.insert(9, 2);
        // Hotbar button 0 = flat 36, empty: the bundle moves there.
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 9, 0, input::SWAP);
        }
        assert!(inv.slots[9].0.is_none(), "the main slot emptied into the hotbar");
        assert!(inv.slots[36].0.is_some(), "the bundle landed in hotbar slot 0");
        assert_eq!(inv.bundle_selected.get(&9), None);
        assert_eq!(inv.bundle_selected.get(&36).copied(), Some(2), "the selection migrated to the hotbar slot");
    }

    /// A bundle leaving the inventory-backed slots entirely (thrown out of
    /// the window) drops its selection instead of leaving a stale key behind.
    #[test]
    fn throwing_the_bundle_drops_its_selection() {
        let world = temp_world("throw");
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        inv.slots[9] = to_slot(three_entry_bundle());
        inv.bundle_selected.insert(9, 1);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 9, 0, input::THROW);
        }
        assert!(inv.slots[9].0.is_none(), "the bundle was thrown");
        assert!(inv.bundle_selected.get(&9).is_none(), "no stale selection key survives the throw");
    }

    /// A bundle in a menu-local slot (chest) uses the same selection map,
    /// keyed by the menu's container identity + local index: the scrolled
    /// entry leaves the chest slot, not the first one.
    #[test]
    fn local_slot_bundle_selection_extracts_the_scrolled_entry() {
        let world = temp_world("local-chest");
        let mut inv = Inventory::default();
        let pos = mc_data::math::BlockPos::new(2, 201, 0);
        let mut menu = crate::menus::chest_menu(pos, None, 7, 3, vec![three_entry_bundle()]);
        let key = local_bundle_key(&menu, 0);
        assert!(is_local_bundle_key(key), "local keys are tagged");
        assert_ne!(key, CARRIED_KEY, "a local key is not the carried key");
        inv.bundle_selected.insert(key, 1);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu, 0, 1, input::PICKUP);
        }
        let carried = menu.carried.0.clone().expect("extracted entry on the cursor");
        assert_eq!(carried.item.name(), "minecraft:dirt", "index 1 from the chest-local bundle");
        assert_eq!(carried.count, 4);
        let left =
            crate::bundle::contents_of(&menu.locals[0].0.clone().expect("bundle")).expect("contents");
        assert_eq!(left.len(), 2, "the dirt entry left the bundle: {left:?}");
        assert!(inv.bundle_selected.get(&key).is_none(), "extraction clears the local selection");
    }

    /// A selection remembered for one chest's local slot never applies to a
    /// different chest (even at the same local index): the keys differ and the
    /// stale entry is pruned by the next click.
    #[test]
    fn local_bundle_selection_does_not_leak_to_another_container() {
        let world = temp_world("local-leak");
        let mut inv = Inventory::default();
        let menu_a = crate::menus::chest_menu(
            mc_data::math::BlockPos::new(2, 201, 0),
            None,
            7,
            3,
            vec![three_entry_bundle()],
        );
        let key_a = local_bundle_key(&menu_a, 0);
        inv.bundle_selected.insert(key_a, 1);
        let mut menu_b = crate::menus::chest_menu(
            mc_data::math::BlockPos::new(4, 201, 0),
            None,
            8,
            3,
            vec![three_entry_bundle()],
        );
        let key_b = local_bundle_key(&menu_b, 0);
        assert_ne!(key_a, key_b, "different containers get different local keys");
        {
            let mut ctx = make_ctx(&mut inv, &world);
            clicked(&mut ctx, &mut menu_b, 0, 1, input::PICKUP);
        }
        let carried = menu_b.carried.0.clone().expect("extracted entry on the cursor");
        assert_eq!(
            carried.item.name(),
            "minecraft:stone",
            "chest B extracts its first entry, not chest A's selection"
        );
        assert!(inv.bundle_selected.get(&key_a).is_none(), "the stale local key from chest A is pruned");
    }

    /// Moving a bundle out of a chest-local slot into the player inventory
    /// migrates its selection from the local key to the flat slot key.
    #[test]
    fn moving_a_bundle_out_of_a_chest_migrates_its_selection() {
        let world = temp_world("local-move");
        let mut inv = Inventory::default();
        let mut menu = crate::menus::chest_menu(
            mc_data::math::BlockPos::new(2, 201, 0),
            None,
            7,
            3,
            vec![three_entry_bundle()],
        );
        let key = local_bundle_key(&menu, 0);
        inv.bundle_selected.insert(key, 2);
        {
            let mut ctx = make_ctx(&mut inv, &world);
            // QUICK_MOVE from the chest slot into the player inventory.
            clicked(&mut ctx, &mut menu, 0, 0, input::QUICK_MOVE);
        }
        assert!(menu.locals[0].0.is_none(), "the chest slot emptied");
        let moved_flat = (0..46)
            .find(|&f| {
                inv.slots[f]
                    .0
                    .as_ref()
                    .is_some_and(|s| s.item.name() == "minecraft:bundle")
            })
            .expect("the bundle quick-moved into the player inventory");
        assert!(inv.bundle_selected.get(&key).is_none(), "the local key migrated away");
        assert_eq!(
            inv.bundle_selected.get(&moved_flat).copied(),
            Some(2),
            "the selection followed the bundle into flat slot {moved_flat}"
        );
    }
}

#[cfg(test)]
mod container_click_button_tests {
    use super::*;

    #[test]
    fn only_buttons_zero_and_one_are_container_click_buttons() {
        assert!(is_container_click_button(0));
        assert!(is_container_click_button(1));
        assert!(!is_container_click_button(2));
        assert!(!is_container_click_button(-1));
    }

    #[test]
    fn button_zero_is_primary_and_one_is_secondary() {
        assert_eq!(get_click_action(0), ClickAction::Primary);
        assert_eq!(get_click_action(1), ClickAction::Secondary);
    }

    #[test]
    #[should_panic(expected = "Not a container click button: 2")]
    fn other_buttons_have_no_click_action() {
        get_click_action(2);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use beichen_world::World;
    use mc_protocol::item::{DataComponent, DataComponentPatch};

    fn stack(name: &str, count: i32) -> ItemStack {
        let item = mc_data::item::Item::from_name(name).expect(name);
        ItemStack { item, count, patch: DataComponentPatch::default() }
    }

    fn make_ctx<'a>(inv: &'a mut Inventory, world: &'a World, ench: &'a mc_rules::enchant::Enchantments) -> MenuCtx<'a> {
        MenuCtx {
            inv,
            world,
            maps: None,
            creative: false,
            enchantments: ench,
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

    #[test]
    fn stacked_bundle_cannot_insert_or_extract_and_locked_slot_is_not_mutated() {
        let dir = std::env::temp_dir().join(format!("beichen-menu-sec-bundle-{}", std::process::id()));
        let world = World::open(dir.clone(), None).expect("world");
        let ench = mc_rules::enchant::registry();

        // 1. Stacked bundle (max_stack_size=64, count=2) on cursor must NOT absorb items.
        let mut inv = Inventory::default();
        let mut menu = Menu::inventory();
        inv.slots[9] = to_slot(stack("minecraft:diamond", 1));
        let mut stacked_bundle = stack("minecraft:bundle", 2);
        stacked_bundle.patch.set(mc_data::components::MAX_STACK_SIZE, DataComponent::Int(64));
        menu.carried = to_slot(stacked_bundle.clone());
        {
            let mut ctx = make_ctx(&mut inv, &world, ench);
            do_click(&mut ctx, &mut menu, 9, 0, input::PICKUP);
        }
        // Normal swap occurred (not bundle absorption): bundle_contents must still be empty.
        let b = slot_get(&menu, &inv, 9);
        assert_eq!(b.item.name(), "minecraft:bundle");
        assert!(crate::bundle::contents_of(&b).unwrap_or_default().is_empty());

        // 2. Stacked bundle in slot must NOT absorb carried diamond.
        {
            let mut ctx = make_ctx(&mut inv, &world, ench);
            do_click(&mut ctx, &mut menu, 9, 0, input::PICKUP);
        }
        let b2 = slot_item(&menu.carried);
        assert_eq!(b2.item.name(), "minecraft:bundle");
        assert!(crate::bundle::contents_of(&b2).unwrap_or_default().is_empty());

        // 3. Single bundle in a locked (Placeholder) slot must NOT be mutated by bundle click.
        let mut inv2 = Inventory::default();
        let mut fg = menus::free_gui_menu(
            1,
            1,
            &[(0, stack("minecraft:bundle", 1))],
            &[(0, SlotKind::Placeholder)],
        );
        fg.carried = to_slot(stack("minecraft:diamond", 1));
        {
            let mut ctx = make_ctx(&mut inv2, &world, ench);
            do_click(&mut ctx, &mut fg, 0, 0, input::PICKUP);
            assert!(ctx.bundle_sounds.is_empty(), "locked bundle slot must not emit bundle sound");
        }
        assert_eq!(slot_item(&fg.carried).item.name(), "minecraft:diamond");
        let locked_bundle = slot_get(&fg, &inv2, 0);
        assert!(crate::bundle::contents_of(&locked_bundle).unwrap_or_default().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn free_gui_protected_slots_refuse_pickup_all_quick_move_and_oob_quick_move() {
        let dir = std::env::temp_dir().join(format!("beichen-menu-sec-freegui-{}", std::process::id()));
        let world = World::open(dir.clone(), None).expect("world");
        let ench = mc_rules::enchant::registry();

        // FreeGui row 1: slot 0 = locked button (stone x1), slot 1 = unlocked Normal (stone x1), slot 2 = empty Normal.
        let mut inv = Inventory::default();
        let mut fg = menus::free_gui_menu(
            2,
            1,
            &[
                (0, stack("minecraft:stone", 1)),
                (1, stack("minecraft:stone", 1)),
            ],
            &[(0, SlotKind::Placeholder)],
        );
        // Player holds stone x1 on cursor and double-clicks empty player slot 10 (flat 10):
        // PICKUP_ALL must NOT sweep slot 0 (Placeholder) OR slot 1 (FreeGui top-grid).
        fg.carried = to_slot(stack("minecraft:stone", 1));
        {
            let mut ctx = make_ctx(&mut inv, &world, ench);
            do_click(&mut ctx, &mut fg, 10, 0, input::PICKUP_ALL);
        }
        assert_eq!(slot_item(&fg.carried).count, 1, "PICKUP_ALL must not steal FreeGui top-grid items");
        assert_eq!(slot_get(&fg, &inv, 0).count, 1);
        assert_eq!(slot_get(&fg, &inv, 1).count, 1);

        // Player shift-clicks stone x4 from player slot 9 (flat 9):
        // Slot 0 is Placeholder (locked) so it MUST be skipped; stone merges into unlocked slot 1.
        fg.carried = Slot(None);
        inv.slots[9] = to_slot(stack("minecraft:stone", 4));
        assert_eq!(preview_quick_move_targets(&fg, &inv, 9), vec![1]);
        {
            let mut ctx = make_ctx(&mut inv, &world, ench);
            do_click(&mut ctx, &mut fg, 9, 0, input::QUICK_MOVE);
        }
        assert_eq!(slot_get(&fg, &inv, 0).count, 1, "locked slot 0 must not absorb QUICK_MOVE stack");
        assert_eq!(slot_get(&fg, &inv, 1).count, 5, "unlocked slot 1 receives shift-clicked stack");

        // Direct PICKUP / THROW / QUICK_MOVE on locked slot 0 must not steal it.
        {
            let mut ctx = make_ctx(&mut inv, &world, ench);
            do_click(&mut ctx, &mut fg, 0, 0, input::PICKUP);
            do_click(&mut ctx, &mut fg, 0, 0, input::THROW);
            do_click(&mut ctx, &mut fg, 0, 0, input::QUICK_MOVE);
            // Out-of-bounds QUICK_MOVE must not panic [MED-22]
            do_click(&mut ctx, &mut fg, 9999, 0, input::QUICK_MOVE);
            assert!(ctx.drops.is_empty());
        }
        assert_eq!(slot_get(&fg, &inv, 0).count, 1);
        assert!(fg.carried.0.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
