//! Beacon menu — port of `BeaconMenu` (26.2).
//!
//! One payment slot (`#beacon_payment_items`, max stack 1) plus the 36 player
//! slots and three `ContainerData` slots (`levels`, `primary`, `secondary`,
//! effect ids encoded `+1`, `0` = none). The block-entity side
//! (`beichen-world::beacon`) owns the powers and validates them; the server
//! glue (`beichen-server::gameplay::beacon`) applies the `beaconData.set`
//! side effects (the `BEACON_POWER_SELECT` sound and the block-entity write),
//! which need players and sounds.

use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

use crate::click::{move_item_stack_to, MenuCtx};
use crate::menus::{add_player_slots, finish_open, on_take};
use crate::{empty_stack, slot_get, slot_set, Menu, MenuKind, MenuSlot, SlotKind};

/// `BeaconMenu.PAYMENT_SLOT` (`BeaconMenu`).
pub const PAYMENT_SLOT: usize = 0;

/// `PaymentSlot.mayPlace` / `SimpleContainer.canPlaceItem` (
/// ) — `ItemStack.is(ItemTags.BEACON_PAYMENT_ITEMS)`.
pub fn payment_may_place_item(stack: &ItemStack) -> bool {
    mc_data::tags::item_contains("beacon_payment_items", stack.item.0)
}

/// `BeaconMenu.encodeEffect`: the `minecraft:mob_effect`
/// registry id `+1`, `0` for no effect (the `+1` makes room for "none" in
/// the unsigned data slot).
pub fn encode_effect(effect: Option<&str>) -> i32 {
    effect
        .and_then(|e| mc_data::registry::protocol_id("minecraft:mob_effect", e))
        .map(|id| id + 1)
        .unwrap_or(0)
}

/// `BeaconMenu.decodeEffect` by registry name: ANY registered
/// mob effect, not just a beacon-tier one — `updateEffects` validates the
/// raw value (invalid ones disconnect) before `filterEffect` narrows to the
/// tier table.
pub fn decode_effect(value: i32) -> Option<&'static str> {
    if value == 0 {
        return None;
    }
    mc_data::registry::entry_name("minecraft:mob_effect", value - 1)
}

/// `ServerboundSetBeaconPacket`'s effect ids: the plain `Holder<MobEffect>`
/// registry id (`holderRegistry(MOB_EFFECT)`, no `+1` — that lives only in
/// `encodeEffect`).
pub fn packet_effect(id: Option<i32>) -> Option<&'static str> {
    id.and_then(|i| mc_data::registry::entry_name("minecraft:mob_effect", i))
}

/// `BeaconMenu`: payment slot, `addDataSlots(3)`, then the 36
/// player slots.
pub fn beacon_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local_max(PAYMENT_SLOT, SlotKind::BeaconPayment, 1));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Beacon { pos }, id, 1, 3);
    menu
}

/// `BeaconMenu.getLevels` — data slot 0.
pub fn get_levels(menu: &Menu) -> i32 {
    menu.data.first().copied().unwrap_or(0)
}

/// `BeaconMenu.hasPayment`: the payment slot is not empty.
pub fn has_payment(menu: &Menu) -> bool {
    menu.locals
        .first()
        .map(|s| !slot_item_empty(s))
        .unwrap_or(false)
}

fn slot_item_empty(slot: &mc_protocol::item::Slot) -> bool {
    slot.0.as_ref().map(|s| s.is_empty()).unwrap_or(true)
}

/// `BeaconMenu.updateEffects`: with a payment item in the
/// slot, validate the two powers against the beacon's level data slot and,
/// on success, write the encoded powers into the data slots and consume the
/// payment. `false` (no payment, or invalid powers) is what makes vanilla
/// disconnect the sender (`ServerGamePacketListenerImpl
/// .handleSetBeaconPacket`).
///
/// The `beaconData.set` side effects (`filterEffect`, the power-select
/// sound, `blockEntityChanged`) run in the server glue — this crate owns
/// only the menu state.
pub fn update_effects(menu: &mut Menu, primary: Option<&str>, secondary: Option<&str>) -> bool {
    if !has_payment(menu) {
        return false;
    }
    if !beichen_world::beacon::validate_effects(primary, secondary, get_levels(menu)) {
        return false;
    }
    if menu.data.len() >= 3 {
        menu.data[1] = encode_effect(primary);
        menu.data[2] = encode_effect(secondary);
    }
    // `this.paymentSlot.remove(1)` — the slot's `getMaxStackSize` is 1, so
    // removing one empties it.
    menu.locals[PAYMENT_SLOT] = mc_protocol::item::Slot(None);
    menu.inputs_dirty = true;
    true
}

/// `BeaconMenu.quickMoveStack`: payment → player inventory
/// (backwards); a lone payment item → the payment slot; main rows ↔ hotbar;
/// everything else → the player inventory.
pub fn quick_move_beacon(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index == PAYMENT_SLOT {
        if !move_item_stack_to(ctx, menu, &mut stack, 1, 37, true) {
            return empty_stack();
        }
        // `slot.onQuickCraft` is the `Slot` default no-op (`Slot`).
    } else if !has_payment(menu) && payment_may_place_item(&clicked) && clicked.count == 1 {
        if !move_item_stack_to(ctx, menu, &mut stack, 0, 1, false) {
            return empty_stack();
        }
    } else if (1..28).contains(&index) {
        if !move_item_stack_to(ctx, menu, &mut stack, 28, 37, false) {
            return empty_stack();
        }
    } else if (28..37).contains(&index) {
        if !move_item_stack_to(ctx, menu, &mut stack, 1, 28, false) {
            return empty_stack();
        }
    } else if !move_item_stack_to(ctx, menu, &mut stack, 1, 37, false) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::{DataComponentPatch, Slot};

    fn item(name: &str, count: i32) -> ItemStack {
        ItemStack {
            item: Item::from_name(name).expect("test item"),
            count,
            patch: DataComponentPatch::default(),
        }
    }

    #[test]
    fn payment_slot_takes_only_beacon_payment_items() {
        use crate::slot_may_place;
        let menu = beacon_menu(BlockPos::new(0, 64, 0), 1);
        for name in ["minecraft:emerald", "minecraft:diamond", "minecraft:netherite_ingot"] {
            let stack = item(name, 1);
            assert!(slot_may_place(&menu, PAYMENT_SLOT, &stack), "{name} is a beacon payment item");
        }
        assert!(!slot_may_place(&menu, PAYMENT_SLOT, &item("minecraft:stone", 1)));
        // `PaymentSlot.getMaxStackSize` = 1.
        assert_eq!(crate::slot_max_stack(&menu, PAYMENT_SLOT, &item("minecraft:emerald", 2)), 1);
    }

    #[test]
    fn update_effects_pays_and_sets_the_encoded_powers() {
        let mut menu = beacon_menu(BlockPos::new(0, 64, 0), 1);
        menu.data[0] = 4;
        menu.locals[PAYMENT_SLOT] = Slot(Some(item("minecraft:emerald", 1)));

        assert!(update_effects(&mut menu, Some("minecraft:speed"), Some("minecraft:speed")));
        assert!(!has_payment(&menu), "the payment is consumed");
        assert_eq!(menu.data[1], encode_effect(Some("minecraft:speed")));
        assert_eq!(menu.data[2], encode_effect(Some("minecraft:speed")));
    }

    #[test]
    fn update_effects_refuses_without_payment_or_with_invalid_powers() {
        let mut menu = beacon_menu(BlockPos::new(0, 64, 0), 1);
        menu.data[0] = 4;
        // No payment item.
        assert!(!update_effects(&mut menu, Some("minecraft:speed"), None));
        menu.locals[PAYMENT_SLOT] = Slot(Some(item("minecraft:emerald", 1)));
        // Not a tier effect (`getRequiredLevelsFor` = MAX).
        assert!(!update_effects(&mut menu, Some("minecraft:night_vision"), None));
        // Regeneration is tier 4: a secondary needs a full pyramid.
        let mut small = beacon_menu(BlockPos::new(0, 64, 0), 1);
        small.data[0] = 3;
        small.locals[PAYMENT_SLOT] = Slot(Some(item("minecraft:emerald", 1)));
        assert!(!update_effects(&mut small, Some("minecraft:speed"), Some("minecraft:regeneration")));
        assert!(has_payment(&menu), "a refused update leaves the payment");
    }

    #[test]
    fn effect_codec_round_trips_through_the_registry() {
        assert_eq!(encode_effect(None), 0);
        assert_eq!(decode_effect(0), None);
        for name in [
            "minecraft:speed",
            "minecraft:haste",
            "minecraft:resistance",
            "minecraft:jump_boost",
            "minecraft:strength",
            "minecraft:regeneration",
        ] {
            assert_eq!(decode_effect(encode_effect(Some(name))), Some(name), "{name}");
        }
    }
}
