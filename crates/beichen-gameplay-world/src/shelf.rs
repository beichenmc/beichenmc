//! Wooden shelf host — `ShelfBlock.useItemOn`
//! (`ShelfBlock`), its swap helpers
//!  and the block entity's `setChanged`
//! (`ShelfBlockEntity`).
//!
//! The slots and NBT live in `beichen_world::shelf`, the chain in
//! `beichen_world::side_chain`, and the block's world hooks (`onPlace`,
//! `neighborChanged`, `affectNeighborsAfterRemoval`, `updateShape`) in
//! `beichen_world::shelf`. This module owns what needs the player: the clicked
//! slot, the held stack, the inventory writes, the sounds, the game events and
//! the block-entity update.
//!
//! The empty hand runs the same `useItemOn` (`ServerPlayerGameMode`
//! passes the empty stack), so a click with nothing in hand takes the stored
//! item out; `blocks::use_item_on_block` calls this with an empty stack.
//!
//! NOT modelled: the comparator analog output (`ShelfBlock.getAnalogOutputSignal`,
//! ), which has no comparator system to feed.

use crate::host::WorldOps as _;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::items_nbt::empty_stack;
use beichen_world::shelf::{is_shelf, ShelfBlock, MAX_ITEMS};
use beichen_world::side_chain::SideChainPartBlock;
use beichen_state::entity_util::InteractionResult;
use beichen_world::slot_container::hit_slot;
use beichen_world::blocks::{dir, prop};
use beichen_world::LevelAccess as _;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{ItemStack, Slot};
use mc_protocol::BlockHitResult;

use crate::blocks::broadcast_block_entity;
use crate::entities::broadcast_sound;
use beichen_state::level::LevelId;
use beichen_player::GAMEMODE_CREATIVE;
use beichen_state::misc_state::SoundSource;

/// `ShelfBlock.getRows()` / `getColumns()` (`ShelfBlock`).
const ROWS: i32 = 1;
const COLUMNS: i32 = 3;

/// The host's off-hand id (`items::hand_slot`: 1 = `InteractionHand.OFF_HAND`).
const OFF_HAND: u8 = 1;

/// `Inventory.getContainerSize()` (`Inventory`): the 36 item slots
/// plus `EQUIPMENT_SLOT_MAPPING`, which has six entries (`Inventory`).
const INVENTORY_CONTAINER_SIZE: i32 = 36 + 6;

/// `Inventory.removeItemNoUpdate` takes up to the container cap (`Container`
/// default, `Container`).
const INVENTORY_MAX_STACK: i32 = 99;

fn block_center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `level.playSound(null, pos, sound, BLOCKS, 1.0F, 1.0F)` (`ShelfBlock`).
fn play(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, sound: &str) {
    broadcast_sound(server, level, sound, block_center(pos), SoundSource::Blocks, 1.0, 1.0);
}

/// `ShelfBlock.getHitSlot(hitResult, state.getValue(FACING))`: the slot a click
/// selects on the facing face, `None` off that face.
fn hit_slot_of(hit: &BlockHitResult, state: BlockState) -> Option<usize> {
    let facing = prop(state, "facing").and_then(dir::from_name)?;
    hit_slot(hit, facing, ROWS, COLUMNS).map(|s| s as usize)
}

/// `ShelfBlock.useItemOn` (`ShelfBlock`). `stack` is the used
/// hand's stack (empty for the empty hand). Returns the arm's result; the
/// caller swings only on `SUCCESS`/`SUCCESS_SERVER`.
pub fn use_item_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, hit: &BlockHitResult, stack: &ItemStack) -> InteractionResult {
    // `!hand.equals(InteractionHand.OFF_HAND)`.
    if hand == OFF_HAND {
        return InteractionResult::Pass;
    }
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(hit.pos);
    if !is_shelf(state.block().name()) {
        return InteractionResult::Pass;
    }
    // `level.getBlockEntity(pos) instanceof ShelfBlockEntity`.
    if server.level(level).world.shelf_entity(hit.pos).is_none() {
        return InteractionResult::Pass;
    }
    // `hitSlot.isEmpty()` → `PASS`.
    let Some(slot) = hit_slot_of(hit, state) else {
        return InteractionResult::Pass;
    };
    if prop(state, "powered") == Some("true") {
        // The powered arm always consumes the click: `CONSUME` when
        // nothing swapped, `SUCCESS_SERVER` otherwise.
        return if swap_hotbar(server, eid, level, hit.pos) {
            InteractionResult::SuccessServer
        } else {
            InteractionResult::Consume
        };
    }
    // `swapSingleItem`.
    if swap_single_item(server, eid, level, hit.pos, slot, stack) {
        let sound = if stack.is_empty() { "minecraft:block.shelf.take_item" } else { "minecraft:block.shelf.single_swap" };
        play(server, level, hit.pos, sound);
        return InteractionResult::SuccessServer;
    }
    // Nothing came out: an empty hand passes, a held stack is placed.
    if stack.is_empty() {
        return InteractionResult::Pass;
    }
    play(server, level, hit.pos, "minecraft:block.shelf.place_item");
    InteractionResult::SuccessServer
}

/// `ShelfBlock.swapSingleItem` (`ShelfBlock`): the held stack goes
/// into `slot`, the stored one lands in the selected hotbar slot. A creative
/// player keeps a copy of the held stack when nothing was stored. Returns true
/// when a stored item came out.
fn swap_single_item(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, pos: BlockPos, slot: usize, held: &ItemStack) -> bool {
    let creative = server.players().players.get(&eid).is_some_and(|p| p.gamemode == GAMEMODE_CREATIVE);
    let Some(shelf) = server.level_mut(level).world.shelf_entity_mut(pos) else {
        return false;
    };
    let removed = shelf.swap_item_no_update(slot, held.clone());
    // `player.hasInfiniteMaterials() && removedItem.isEmpty() ? itemStack.copy() : removedItem`.
    let new_inventory_item = if creative && removed.is_empty() { held.clone() } else { removed.clone() };
    let selected = server.players().players.get(&eid).map(|p| p.inventory.selected_flat());
    if let Some(flat) = selected {
        set_flat(server, eid, flat, new_inventory_item.clone());
    }
    shelf_set_changed(server, level, pos, use_effects_event(&new_inventory_item));
    !removed.is_empty()
}

/// `ShelfBlock.swapHotbar` (`ShelfBlock`): every slot of the
/// powered chain swaps with the hotbar slot it lines up with,
/// `9 - (chain - index) * 3 + slot`. The chain members are read in
/// `getAllBlocksConnectedTo` order (far left first). Returns true when any slot
/// swapped (`anySwapped`, `ShelfBlock`).
fn swap_hotbar(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, pos: BlockPos) -> bool {
    let connected = {
        let ctx = server.level_ctx(level);
        ShelfBlock.all_blocks_connected_to(&ctx, pos)
    };
    // `connectedBlocks.isEmpty()` → `false`, the arm answers `CONSUME`.
    if connected.is_empty() {
        return false;
    }
    let chain = connected.len() as i32;
    let per_shelf = MAX_ITEMS as i32;
    let mut any_swapped = false;
    for (index, part) in connected.iter().enumerate() {
        let index = index as i32;
        // `if (shelfPart != null)`.
        if server.level(level).world.shelf_entity(*part).is_none() {
            continue;
        }
        for slot in 0..per_shelf {
            let inventory_slot = 9 - (chain - index) * per_shelf + slot;
            if !(0..=INVENTORY_CONTAINER_SIZE).contains(&inventory_slot) {
                continue;
            }
            let flat = beichen_menu::Inventory::items_slot(inventory_slot as usize);
            // `inventory.removeItemNoUpdate(inventorySlot)`.
            let placed = take_flat(server, eid, flat, INVENTORY_MAX_STACK);
            // `shelfPart.swapItemNoUpdate(slot, placedInventoryItem)`.
            let removed = server
                .level_mut(level)
                .world
                .shelf_entity_mut(*part)
                .map(|shelf| shelf.swap_item_no_update(slot as usize, placed.clone()))
                .unwrap_or_else(empty_stack);
            if !placed.is_empty() || !removed.is_empty() {
                // `inventory.setItem(inventorySlot, removedShelfItem)`.
                set_flat(server, eid, flat, removed);
                any_swapped = true;
            }
        }
        // `shelfPart.setChanged(GameEvent.ENTITY_INTERACT)`.
        shelf_set_changed(server, level, *part, Some(GameEvent::ENTITY_INTERACT));
    }
    if any_swapped {
        // `playSound(level, pos, SHELF_MULTI_SWAP)`.
        play(server, level, pos, "minecraft:block.shelf.multi_swap");
    }
    any_swapped
}

/// `ShelfBlockEntity.setChanged(event)` (`ShelfBlockEntity`): the
/// stored items go into the BE compound, the event (when given) posts at the
/// shelf with its state, and the block-entity update goes to the trackers
/// (`sendBlockUpdated`). `/item … block` writes through it too
/// (`ItemCommands` → `Container.setItem` → `setChanged`, `write_block_slot`).
pub fn shelf_set_changed(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, event: Option<GameEvent>) {
    server.level_mut(level).world.persist_shelf(pos);
    // `ShelfBlockEntity.setChanged` → `BlockEntity.setChanged` (`BlockEntity`): the
    // slot bits feed `ShelfBlock.getAnalogOutputSignal`, so the comparators update.
    let block = server.level(level).world.block_state(pos).block();
    beichen_world::behavior::update_neighbour_for_output_signal(&mut server.level_ctx(level), pos, block);
    if let Some(event) = event {
        let state = server.level(level).world.block_state(pos);
        server.level_ctx(level).game_event_at(event, pos, GameEventCtx::of_state(Some(state)));
    }
    if let Some(tag) = server.level(level).world.block_entity(pos).cloned() {
        broadcast_block_entity(server, level, pos, tag);
    }
}

/// `newInventoryItem.has(USE_EFFECTS) && !newInventoryItem.get(USE_EFFECTS).interactVibrations()
/// ? null : ITEM_INTERACT_FINISH` (`ShelfBlock`). An empty stack
/// carries no components, so it posts the event.
fn use_effects_event(stack: &ItemStack) -> Option<GameEvent> {
    let has_use_effects = !stack.is_empty()
        && beichen_menu::defaults::for_item(stack.item).patch.get("minecraft:use_effects").is_some();
    if has_use_effects && !beichen_combat::health::cause_use_vibration(stack) {
        None
    } else {
        Some(GameEvent::ITEM_INTERACT_FINISH)
    }
}

/// Write one player inventory slot and mark it dirty (`Inventory.setItem`).
fn set_flat(server: &mut beichen_state::ServerState, eid: i32, flat: usize, stack: ItemStack) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else {
        return;
    };
    p.inventory.slots[flat] = if stack.is_empty() { Slot(None) } else { Slot(Some(stack)) };
    p.inventory.dirty.insert(flat);
}

/// `Inventory.removeItemNoUpdate` on one flat slot: up to `count` come out.
fn take_flat(server: &mut beichen_state::ServerState, eid: i32, flat: usize, count: i32) -> ItemStack {
    server
        .players_mut().players
        .get_mut(&eid)
        .and_then(|p| p.inventory.remove(flat, count))
        .unwrap_or_else(empty_stack)
}

/// `BlockEntity.preRemoveSideEffects` (`BlockEntity`): the shelf's
/// stored items are written into the BE compound before the generic
/// `Containers.dropContents` spill (`level.rs`) reads them.
pub fn on_removed(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    if !is_shelf(state.block().name()) {
        return;
    }
    ctx.world_mut().persist_shelf(pos);
}
