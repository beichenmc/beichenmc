//! `ArmorStand.interact` and `ArmorStand.swapItem` (`ArmorStand`): a player right-clicks a stand to
//! put a piece on it, take one off, or swap. The stand's equipment is `EntData::ArmorStand::equipment` in the
//! `living::SLOT_*` order. `disabled_slots` is vanilla's `disabledSlots` mask, keyed by `EquipmentSlot.getFilterBit`.

use crate::host::WorldOps as _;
use beichen_player::entity::living::{
    SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE,
};
use beichen_player::entity::store::EntData;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::LevelAccess as _;
use mc_data::math::Vec3;
use mc_protocol::item::{EquipmentSlot, ItemStack};

use beichen_state::entity_util::InteractionResult;
use beichen_state::misc_state::SoundSource;

/// `NAME_TAG` is the only item that falls through to `Entity.interact` (`ArmorStand`).
const NAME_TAG: &str = "minecraft:name_tag";

/// `EquipmentSlot.getFilterBit(offset)` = `id + offset` (`EquipmentSlot`), with the vanilla ids
/// (mainhand 0, feet 1, legs 2, chest 3, head 4, offhand 5, body 6, saddle 7; `EquipmentSlot`).
/// The port indexes the equipment by the `living::SLOT_*` order, which is not this order, so the mask bit is
/// looked up here.
pub fn filter_id(idx: usize) -> i32 {
    match idx {
        SLOT_MAINHAND => 0,
        SLOT_OFFHAND => 5,
        SLOT_FEET => 1,
        SLOT_LEGS => 2,
        SLOT_CHEST => 3,
        SLOT_HEAD => 4,
        SLOT_BODY => 6,
        _ => 7,
    }
}

/// `LivingEntity.getEquipmentSlotForItem`'s `EquipmentSlot`, as the living index.
fn slot_index(slot: EquipmentSlot) -> usize {
    match slot {
        EquipmentSlot::MainHand => SLOT_MAINHAND,
        EquipmentSlot::OffHand => SLOT_OFFHAND,
        EquipmentSlot::Feet => SLOT_FEET,
        EquipmentSlot::Legs => SLOT_LEGS,
        EquipmentSlot::Chest => SLOT_CHEST,
        EquipmentSlot::Head => SLOT_HEAD,
        EquipmentSlot::Body => SLOT_BODY,
        EquipmentSlot::Saddle => SLOT_SADDLE,
    }
}
/// The stand's state at one moment: what `ArmorStand.interact` and `swapItem` read.
struct Stand {
    equipment: [ItemStack; 8],
    disabled: i32,
    show_arms: bool,
    small: bool,
}

impl Stand {
    fn has(&self, idx: usize) -> bool {
        !self.equipment[idx].is_empty()
    }

    /// `ArmorStand.isDisabled` (`ArmorStand`): the mask bit, or a hand slot while arms are hidden.
    fn is_disabled(&self, idx: usize) -> bool {
        (self.disabled >> filter_id(idx)) & 1 != 0 || ((idx == SLOT_MAINHAND || idx == SLOT_OFFHAND) && !self.show_arms)
    }

    /// `ArmorStand.canUseSlot` (`ArmorStand`): not BODY, not SADDLE, not disabled.
    fn can_use_slot(&self, idx: usize) -> bool {
        idx != SLOT_BODY && idx != SLOT_SADDLE && !self.is_disabled(idx)
    }

    /// `LivingEntity.getEquipmentSlotForItem` (`LivingEntity`): the stack's equippable slot when
    /// the stand can use it, else the main hand.
    fn slot_for_item(&self, stack: &ItemStack) -> usize {
        match beichen_menu::equippable_slot_of(stack) {
            Some(slot) if self.can_use_slot(slot_index(slot)) => slot_index(slot),
            _ => SLOT_MAINHAND,
        }
    }

    /// `ArmorStand.getClickedSlot` (`ArmorStand`): the piece under the click height (the scale and
    /// age scale are 1 for a stand), by the head/chest/legs/feet bands, else the offhand when only it is worn.
    fn clicked_slot(&self, y: f64) -> usize {
        let small = self.small;
        if y >= 0.1 && y < 0.1 + if small { 0.8 } else { 0.45 } && self.has(SLOT_FEET) {
            SLOT_FEET
        } else if y >= 0.9 + if small { 0.3 } else { 0.0 }
            && y < 0.9 + if small { 1.0 } else { 0.7 }
            && self.has(SLOT_CHEST)
        {
            SLOT_CHEST
        } else if y >= 0.4 && y < 0.4 + if small { 1.0 } else { 0.8 } && self.has(SLOT_LEGS) {
            SLOT_LEGS
        } else if y >= 1.6 && self.has(SLOT_HEAD) {
            SLOT_HEAD
        } else if !self.has(SLOT_MAINHAND) && self.has(SLOT_OFFHAND) {
            SLOT_OFFHAND
        } else {
            SLOT_MAINHAND
        }
    }
}

fn stand_snapshot(server: &beichen_state::ServerState, eid: i32) -> Option<Stand> {
    let e = server.entity_of(eid)?;
    let EntData::ArmorStand { equipment, disabled_slots, show_arms, small, .. } = &e.data else { return None };
    Some(Stand { equipment: (**equipment).clone(), disabled: *disabled_slots, show_arms: *show_arms, small: *small })
}

/// `ArmorStand.interact` (`ArmorStand`), the server half. `location` is the click point relative
/// to the stand's feet (`Entity.interact`'s `Vec3 location`). A marker or a name tag falls through to the base
/// `Entity.interact`, which passes; a spectator gets `SUCCESS` and nothing else.
pub fn interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8, location: Vec3) -> InteractionResult {
    let held = server.held_stack(player_id, hand);
    let (spectator, marker) = (
        server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR),
        matches!(server.entity_of(eid).map(|e| &e.data), Some(EntData::ArmorStand { marker: true, .. })),
    );
    if marker || held.item.name() == NAME_TAG {
        return InteractionResult::Pass;
    }
    if spectator {
        return InteractionResult::Success;
    }
    let Some(stand) = stand_snapshot(server, eid) else { return InteractionResult::Pass };
    if held.is_empty() {
        // Take a piece off: the clicked piece, or the held slot's piece when the clicked one is disabled.
        let clicked = stand.clicked_slot(location.y);
        let target = if stand.is_disabled(clicked) { stand.slot_for_item(&held) } else { clicked };
        if stand.has(target) && swap_item(server, player_id, eid, target, hand, &held) {
            return InteractionResult::SuccessServer;
        }
    } else {
        // Put a piece on. A disabled slot, or a hand slot with arms hidden, refuses (`isDisabled`).
        let target = stand.slot_for_item(&held);
        if stand.is_disabled(target) {
            return InteractionResult::Fail;
        }
        if swap_item(server, player_id, eid, target, hand, &held) {
            return InteractionResult::SuccessServer;
        }
    }
    // `super.interact` → `Entity.interact` (`ArmorStand`): nothing else applies.
    InteractionResult::Pass
}

/// `ArmorStand.swapItem` (`ArmorStand`): exchange the held stack with the stand's piece in `idx`.
/// A creative player copies one piece onto an empty slot without losing the held stack. A held stack of one (or
/// empty) swaps whole. A larger held stack puts one piece on an empty slot and keeps the rest in the hand.
fn swap_item(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, idx: usize, hand: u8, held: &ItemStack) -> bool {
    let Some(stand) = stand_snapshot(server, eid) else { return false };
    let current = stand.equipment[idx].clone();
    // `disabledSlots` bit 8 + id: a worn piece may not be taken; bit 16 + id: no piece may be put on.
    if !current.is_empty() && (stand.disabled >> (filter_id(idx) + 8)) & 1 != 0 {
        return false;
    }
    if current.is_empty() && (stand.disabled >> (filter_id(idx) + 16)) & 1 != 0 {
        return false;
    }
    let creative = server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
    if creative && current.is_empty() && !held.is_empty() {
        let mut one = held.clone();
        one.count = 1;
        set_stand_slot(server, eid, idx, one);
        return true;
    }
    if held.is_empty() || held.count <= 1 {
        set_stand_slot(server, eid, idx, held.clone());
        crate::items::set_hand_stack(server, player_id, hand, current);
        return true;
    }
    if !current.is_empty() {
        return false;
    }
    let mut one = held.clone();
    one.count = 1;
    set_stand_slot(server, eid, idx, one);
    let mut rest = held.clone();
    rest.count -= 1;
    crate::items::set_hand_stack(server, player_id, hand, rest);
    true
}

/// `ArmorStand.setItemSlot` → `LivingEntity.onEquipItem` (`LivingEntity`): write the piece, then, when
/// the stack changed, play its equip sound (the slot is its equippable slot, the stand is not silent) and post
/// `EQUIP` or `UNEQUIP` at the stand's feet with the stand as source. Then the equipment goes to the viewers.
fn set_stand_slot(server: &mut beichen_state::ServerState, eid: i32, idx: usize, stack: ItemStack) {
    let (old, level, feet, silent) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::ArmorStand { equipment, .. } = &mut e.data else { return };
        let old = std::mem::replace(&mut equipment[idx], stack.clone());
        (old, e.level, e.feet_pos(), e.silent)
    };
    if !same_item(&old, &stack) {
        let equippable = beichen_menu::equippable_slot_of(&stack);
        if let Some(slot) = equippable
            && slot_index(slot) == idx
            && !silent
            && let Some(sound) = beichen_menu::equippable_equip_sound(&stack)
        {
            crate::entities::broadcast_sound(server, level, &sound, feet, SoundSource::Neutral, 1.0, 1.0);
        }
        let event = if equippable.is_some() { GameEvent::EQUIP } else { GameEvent::UNEQUIP };
        server.level_ctx(level).game_event(event, feet, GameEventCtx::of_source(Some(eid)));
    }
    server.broadcast_stand_equipment( eid);
}

/// `ItemStack.isSameItemSameComponents` (`ItemStack`): the same item with the same component patch, the
/// count ignored.
fn same_item(a: &ItemStack, b: &ItemStack) -> bool {
    a.item.name() == b.item.name() && a.patch == b.patch
}
