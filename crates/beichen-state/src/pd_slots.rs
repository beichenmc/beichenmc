//! Playerdata slots (`<world>/players/data/<uuid>.dat`): the mapping between a
//! player's live `Inventory` and the 41-slot `Inventory` list the file keeps,
//! `EnderItems`, and the storage helpers the inventory and offline-player
//! surfaces share (`add_to_slots` is `ContainerHelper.add` over a raw slice).
//!
//! The playerdata list is in view order: container slots 0..=35 (hotbar
//! first, `Inventory.items`), armour 36..=39 (feet→head) and the offhand at 40.
//! [`pd_view_flat`] gives the `Inventory` flat (wire) index of each.

use beichen_world::playerdata::{INV_SLOTS, PlayerData};
use mc_protocol::item::{ItemStack, Slot};
use uuid::Uuid;

use beichen_menu::Inventory;
use crate::domains::PlayerSet;

/// The `Inventory` flat (wire) index of playerdata slot `view`, `None` for
/// the padding past the offhand.
pub fn pd_view_flat(view: usize) -> Option<usize> {
    match view {
        0..=35 => Some(Inventory::items_slot(view)),
        36 => Some(8),  // boots (flat 8 = FEET)
        37 => Some(7),  // leggings
        38 => Some(6),  // chestplate
        39 => Some(5),  // helmet (flat 5 = HEAD)
        40 => Some(45), // offhand
        _ => None,
    }
}

/// `PlayerData.inventory` (container slots 0..=40) → a live [`Inventory`].
pub fn pd_to_inventory(slots: &[Slot]) -> Inventory {
    let mut inv = Inventory::default();
    for (v, slot) in slots.iter().enumerate().take(INV_SLOTS) {
        if let Some(flat) = pd_view_flat(v) {
            inv.slots[flat] = slot.clone();
        }
    }
    inv
}

/// [`Inventory`] flats → `PlayerData.inventory` (container slots 0..=40).
pub fn inventory_to_pd(inv: &Inventory) -> Vec<Slot> {
    (0..INV_SLOTS)
        .map(|v| pd_view_flat(v).map(|flat| inv.slots[flat].clone()).unwrap_or_default())
        .collect()
}

/// `ContainerHelper.add`-style add over a raw slot slice (the `EnderItems`
/// and playerdata arrays, which are not an [`Inventory`] with its flat
/// layout): merge into matching partial stacks up to the item max, then
/// claim empty slots. Returns what did not fit.
pub fn add_to_slots(slots: &mut [Slot], mut stack: ItemStack) -> Option<ItemStack> {
    if stack.is_empty() {
        return None;
    }
    let max = beichen_menu::max_stack_size(&stack);
    for s in slots.iter_mut() {
        if stack.is_empty() {
            break;
        }
        if let Some(cur) = s.0.as_mut()
            && beichen_menu::same_item_same_components(cur, &stack)
            && cur.count < max
        {
            let take = (max - cur.count).min(stack.count);
            cur.count += take;
            stack.count -= take;
        }
    }
    for s in slots.iter_mut() {
        if stack.is_empty() {
            break;
        }
        if s.0.is_none() {
            let take = max.min(stack.count);
            let mut placed = stack.clone();
            placed.count = take;
            *s = Slot(Some(placed));
            stack.count -= take;
        }
    }
    if stack.is_empty() { None } else { Some(stack) }
}

/// The offline player's uuid when `text` parses and no online player holds
/// it: an online player's storage goes through the live calls, not the file.
pub fn offline_uuid(players: &PlayerSet, text: &str) -> Option<Uuid> {
    let uuid = Uuid::parse_str(text).ok()?;
    let online = players.players.values().any(|p| p.identity.uuid == uuid);
    (!online).then_some(uuid)
}

/// The slots the offline-storage calls expose: the ender chest, or the 41
/// inventory slots in playerdata (view) order.
pub fn storage(pd: &PlayerData, ender: bool) -> &[Slot] {
    if ender { &pd.ender_items } else { &pd.inventory }
}

/// Overwrite the offline storage slice with `slots` (missing entries clear).
pub fn set_storage(pd: &mut PlayerData, ender: bool, slots: &[Slot]) {
    let target = if ender { &mut pd.ender_items } else { &mut pd.inventory };
    for (i, dst) in target.iter_mut().enumerate() {
        *dst = slots.get(i).cloned().unwrap_or(Slot(None));
    }
}

/// Vanilla `Inventory.add` on the offline inventory (container slots only,
/// `Inventory.items` 0..=35, as `give` never fills armour or offhand) or the
/// whole ender chest. Returns the overflow.
pub fn add_offline(pd: &mut PlayerData, ender: bool, stack: ItemStack) -> Option<ItemStack> {
    if ender {
        add_to_slots(&mut pd.ender_items, stack)
    } else {
        let fill = pd.inventory.len().min(36);
        add_to_slots(&mut pd.inventory[..fill], stack)
    }
}
