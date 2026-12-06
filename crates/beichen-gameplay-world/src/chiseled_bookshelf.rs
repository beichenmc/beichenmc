//! Chiseled bookshelf host — `ChiseledBookShelfBlock`'s click arms
//! (`ChiseledBookShelfBlock`) and the
//! block entity's removal spill.
//!
//! The slot grid lives in `beichen_world::slot_container`; the six book slots,
//! the `slot_N_occupied` flags and the NBT in `beichen_world::chiseled_bookshelf`.
//! This module owns the hand-off: the flag state write (`setBlock` flag 3) and
//! its `BLOCK_CHANGE` game event, the insert/pickup sounds, the hand's book, the
//! book the player gets back (`Inventory.add`, else `Player.drop`) and the spill
//! of the books on break.
//!
//! NOT modelled: `Stats.ITEM_USED` on insert (no stats port, `items.rs:284`) and
//! the comparator analog output (`ChiseledBookShelfBlock.getAnalogOutputSignal`,
//! ) — the port has no comparator system.

use crate::host::WorldOps as _;
use beichen_world::chiseled_bookshelf::SLOT_OCCUPIED;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::slot_container::hit_slot;
use beichen_world::LevelAccess as _;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::BlockHitResult;

use beichen_state::entity_util::InteractionResult;
use beichen_state::misc_state::SoundSource;

/// `ChiseledBookShelfBlock.getRows()` / `getColumns()`.
const ROWS: i32 = 2;
const COLUMNS: i32 = 3;

pub fn is_chiseled(name: &str) -> bool {
    name == "minecraft:chiseled_bookshelf"
}

/// `ChiseledBookShelfBlock.getHitSlot(hitResult, state.getValue(FACING))`: the
/// slot a click selects on the facing face, `None` off that face.
fn hit_slot_of(hit: &BlockHitResult, state: BlockState) -> Option<usize> {
    let facing = beichen_world::blocks::prop(state, "facing").and_then(beichen_world::blocks::dir::from_name)?;
    hit_slot(hit, facing, ROWS, COLUMNS).map(|s| s as usize)
}

/// `state.getValue(SLOT_OCCUPIED_PROPERTIES.get(slot))`.
fn occupied(state: BlockState, slot: usize) -> bool {
    beichen_world::blocks::prop(state, SLOT_OCCUPIED[slot]) == Some("true")
}

fn block_center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `ChiseledBookShelfBlock.useItemOn` on a clicked chiseled
/// bookshelf. A book on an empty slot is `SUCCESS`; a non-book or a filled slot
/// is `TRY_WITH_EMPTY_HAND` (the empty-hand arm runs `useWithoutItem` on the same
/// click, `ServerPlayerGameMode`); a click off the facing face is `PASS`.
pub fn use_item_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, hit: &BlockHitResult, stack: &ItemStack) -> InteractionResult {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(hit.pos);
    if !is_chiseled(state.block().name()) {
        return InteractionResult::Pass;
    }
    // `!itemStack.is(BOOKSHELF_BOOKS)` → `TRY_WITH_EMPTY_HAND`.
    if !mc_data::tags::item_contains("bookshelf_books", stack.item.0) {
        return InteractionResult::TryWithEmptyHand;
    }
    // `hitSlot.isEmpty()` → `PASS`.
    let Some(slot) = hit_slot_of(hit, state) else {
        return InteractionResult::Pass;
    };
    // A filled slot → `TRY_WITH_EMPTY_HAND`.
    if occupied(state, slot) {
        return InteractionResult::TryWithEmptyHand;
    }
    add_book(server, eid, hand, hit.pos, slot, stack);
    InteractionResult::Success
}

/// `ChiseledBookShelfBlock.useWithoutItem` on a clicked chiseled
/// bookshelf: an empty slot is consumed (`CONSUME`), a filled one gives its book
/// back (`SUCCESS`); a click off the facing face is `PASS`.
pub fn use_without_item(server: &mut beichen_state::ServerState, eid: i32, hit: &BlockHitResult) -> InteractionResult {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(hit.pos);
    if !is_chiseled(state.block().name()) {
        return InteractionResult::Pass;
    }
    let Some(slot) = hit_slot_of(hit, state) else {
        return InteractionResult::Pass;
    };
    if !occupied(state, slot) {
        return InteractionResult::Consume;
    }
    remove_book(server, eid, hit.pos, slot);
    InteractionResult::Success
}

/// `ChiseledBookShelfBlock.addBook`: one book from the used hand
/// goes into `slot`, the flags follow (`updateState`), then the insert sound.
fn add_book(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, slot: usize, stack: &ItemStack) {
    let level = server.player_level(eid);
    // `itemStack.consumeAndReturn(1, player)`: the shelf keeps a one-book copy,
    // the hand loses one (creative keeps it, `items::consume_one`).
    let mut book = stack.clone();
    book.count = 1;
    let enchanted = stack.item.name() == "minecraft:enchanted_book";
    crate::items::consume_one(server, eid, hand);
    {
        let mut ctx = server.level_ctx(level);
        let new = ctx.world_mut().chiseled_put_book(pos, slot, book);
        write_flags(&mut ctx, pos, new);
        // `ChiseledBookShelfBlockEntity.setItem` → `setChanged` (`BlockEntity`).
        beichen_world::behavior::block_entity_changed(&mut ctx, pos);
    }
    let sound = if enchanted {
        "minecraft:block.chiseled_bookshelf.insert.enchanted"
    } else {
        "minecraft:block.chiseled_bookshelf.insert"
    };
    // `level.playSound(null, pos, soundEvent, BLOCKS, 1.0F, 1.0F)`.
    crate::entities::broadcast_sound(server, level, sound, block_center(pos), SoundSource::Blocks, 1.0, 1.0);
}

/// `ChiseledBookShelfBlock.removeBook`: the slot's book comes out,
/// the flags follow, the pickup sound plays, the book goes to the player's
/// inventory (or drops at their feet), then the `BLOCK_CHANGE` event with the
/// player as its source.
fn remove_book(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos, slot: usize) {
    let level = server.player_level(eid);
    let book = {
        let mut ctx = server.level_ctx(level);
        let Some((book, new)) = ctx.world_mut().chiseled_take_book(pos, slot) else {
            return;
        };
        write_flags(&mut ctx, pos, new);
        // `ChiseledBookShelfBlockEntity.removeItem` → `setChanged` (`BlockEntity`).
        beichen_world::behavior::block_entity_changed(&mut ctx, pos);
        book
    };
    let enchanted = book.item.name() == "minecraft:enchanted_book";
    let sound = if enchanted {
        "minecraft:block.chiseled_bookshelf.pickup.enchanted"
    } else {
        "minecraft:block.chiseled_bookshelf.pickup"
    };
    crate::entities::broadcast_sound(server, level, sound, block_center(pos), SoundSource::Blocks, 1.0, 1.0);
    // `if (!player.getInventory().add(retrievedBook)) player.drop(retrievedBook, false)`.
    let leftover = match server.players_mut().players.get_mut(&eid) {
        Some(p) => p.inventory.add(book),
        None => Some(book),
    };
    if let Some(left) = leftover {
        crate::entities::drop_item_from_player(
            server,
            eid,
            left,
            false,
            false,
            crate::entities::Prediction::ServerOnly,
        );
    }
    // `level.gameEvent(player, BLOCK_CHANGE, pos)`.
    let mut ctx = server.level_ctx(level);
    ctx.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of(Some(eid), None));
}

/// `ChiseledBookShelfBlockEntity.updateState`'s block half: the new
/// flags are written with `setBlock` flag 3 and `BLOCK_CHANGE` posted for them.
pub fn write_flags(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, new: Option<BlockState>) {
    let Some(new) = new else {
        return;
    };
    ctx.set_block(pos, new, 3);
    ctx.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of_state(Some(new)));
}

/// `BlockEntity.preRemoveSideEffects` (`BlockEntity`): the level's
/// generic `Containers.dropContents` spill reads the stored `Items`, so the live
/// books are persisted into the chunk compound before it runs.
pub fn on_removed(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    if !is_chiseled(state.block().name()) {
        return;
    }
    ctx.world_mut().persist_chiseled_bookshelf(pos);
}
