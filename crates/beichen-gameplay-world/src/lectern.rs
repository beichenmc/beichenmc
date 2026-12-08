//! Lectern host — `LecternBlock` (`LecternBlock`) and `LecternBlockEntity`
//! (`LecternBlockEntity`) over the book slot and page counter in `beichen_world::lectern`.
//!
//! - Placement and the empty-hand open (`LecternBlock.useItemOn` / `useWithoutItem`).
//! - `LecternMenu` (`beichen_menu::lectern`): opened by [`open_menu`] while the lectern holds a
//!   book. Page buttons and the take-book button run in [`click_button`]; the menu's book slot and
//!   page are written back in [`flush_open`], which is where `onBookItemRemove` and
//!   `setPage` / `signalPageChange` run.
//! - `signalPageChange` (`LecternBlock`): `POWERED` set, a tick in 2 that clears it,
//!   and level event 1043. The comparator reads the page through `blocks::analog`.
//! - `WrittenBookContent.resolveForItem` (`LecternBlockEntity`): run when a book is
//!   placed and when the lectern is opened, so a stored book is resolved before it is shown.
//!   Vanilla also resolves at chunk load; this port does it on first access, and the resolved
//!   book is written back, so the stored state matches.

use crate::host::WorldOps as _;
use beichen_menu::lectern as menu_lectern;
use beichen_menu::MenuKind;
use beichen_world::lectern as lb;
use beichen_world::LevelAccess as _;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

use beichen_state::entity_util::InteractionResult;
use beichen_player::conn::ConnExt;
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;

/// `LecternBlockEntity.bookAccess.removeItem` / `onBookItemRemove` clears the page.
fn is_lectern(name: &str) -> bool {
    name == "minecraft:lectern"
}

/// `LecternBlock.resetBookState` (`LecternBlock`): the `POWERED=false, HAS_BOOK`
/// state write with flag 3 and the `gameEvent(BLOCK_CHANGE)`, then `updateBelow`.
fn reset_book_state(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, has_book: bool, source: Option<beichen_world::update::EntityId>) {
    let state = ctx.world().block_state(pos);
    if !is_lectern(state.block().name()) {
        return;
    }
    let new = beichen_world::blocks::set(
        beichen_world::blocks::set(state, "powered", "false"),
        "has_book",
        if has_book { "true" } else { "false" },
    );
    ctx.set_block(pos, new, 3);
    // `level.gameEvent(BLOCK_CHANGE, pos, Context.of(sourceEntity, newState))` (`LecternBlock`).
    ctx.game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of(source, Some(new)),
    );
    update_below(ctx, pos, state);
}

/// `LecternBlock.updateBelow`: the neighbours of the cell below are updated from the
/// lectern (`updateNeighborsAt(pos.below(), this)`).
fn update_below(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    beichen_world::neighbor::update_neighbors_at(ctx, BlockPos::new(pos.x, pos.y - 1, pos.z), state.block());
}

/// `LecternBlock.changePowered`: the `POWERED` state write, then `updateBelow`.
fn change_powered(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, powered: bool) {
    let state = server.level(level).world.block_state(pos);
    if !is_lectern(state.block().name()) {
        return;
    }
    let new = beichen_world::blocks::set(state, "powered", if powered { "true" } else { "false" });
    let mut ctx = server.level_ctx(level);
    ctx.set_block(pos, new, 3);
    update_below(&mut ctx, pos, state);
}

/// `LecternBlock.signalPageChange` (`LecternBlock`): `POWERED` on, a scheduled tick
/// in two ticks (`scheduleTick(pos, block, 2)`), and level event 1043 at the lectern.
pub fn signal_page_change(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    change_powered(server, level, pos, true);
    let block = server.level(level).world.block_state(pos).block();
    beichen_world::access::LevelAccess::schedule_block_tick(&mut server.level_ctx(level), pos, block, 2, 0);
    server.broadcast_level_event_at(level, 1043, pos, 0);
}

/// The lectern's scheduled tick: `LecternBlock.tick` clears `POWERED`.
pub fn scheduled_tick(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    change_powered(server, level, pos, false);
}

/// `LecternBlockEntity.resolveBook` (`LecternBlockEntity`): a book without a player
/// context. The selector source is the lectern itself (`CommandSource.NULL`), which
/// has no entity, so selectors resolve as they do with no source.
pub fn resolve_book(server: &beichen_state::ServerState, book: &mut ItemStack) {
    crate::book::resolve_lectern_book(server, book);
}

/// `LecternBlock.placeBook`: the slot swap, `resetBookState(…, true)` and
/// the `book_put` sound. The book is `consumeAndReturn(1, sourceEntity)`.
fn place_book(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, book: &ItemStack) {
    let level = server.player_level(eid);
    let mut inserted = ItemStack {
        item: book.item,
        count: 1,
        patch: book.patch.clone(),
    };
    resolve_book(server, &mut inserted);
    // `book.consumeAndReturn(1, sourceEntity)`.
    crate::items::consume_one(server, eid, hand);
    if let Some(l) = server.worlds_mut().levels[level.0 as usize].world.lectern_mut(pos) {
        l.set_book(inserted);
    }
    reset_book_state(&mut server.level_ctx(level), pos, true, Some(eid));
    // `MH-102`: refresh any open LecternMenu viewers on this lectern so none hold a stale empty slot.
    sync_viewers(server, level, pos);
    // `level.playSound(null, pos, BOOK_PUT, BLOCKS, 1, 1)`.
    let center = mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    crate::entities::broadcast_sound(server, level, "minecraft:item.book.put", center, SoundSource::Blocks, 1.0, 1.0);
}

/// `LecternBlock.useItemOn`: a loaded lectern is `TRY_WITH_EMPTY_HAND` (
/// the empty-hand arm opens it). A `#lectern_books` stack on an empty lectern inserts
/// (`tryPlaceBook`) and is `SUCCESS`. Otherwise an empty main hand is `PASS`
/// and anything else is `TRY_WITH_EMPTY_HAND`.
pub fn use_lectern(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> InteractionResult {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    if !is_lectern(state.block().name()) {
        return InteractionResult::Pass;
    }
    if state.property("has_book") == Some("true") {
        return InteractionResult::TryWithEmptyHand;
    }
    if lb::is_lectern_book(stack.item) {
        place_book(server, eid, hand, pos, stack);
        return InteractionResult::Success;
    }
    if stack.is_empty() && hand == 0 {
        return InteractionResult::Pass;
    }
    InteractionResult::TryWithEmptyHand
}

/// `LecternBlock.useWithoutItem`: a loaded lectern opens its menu (`openScreen`,
/// ) and the click is `SUCCESS`; an empty one is consumed → `CONSUME`.
pub fn use_lectern_empty(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) -> InteractionResult {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    if !is_lectern(state.block().name()) {
        return InteractionResult::Pass;
    }
    if state.property("has_book") == Some("true") {
        open_menu(server, eid, pos);
        return InteractionResult::Success;
    }
    InteractionResult::Consume
}

/// `ServerPlayer.openMenu(lecternBlockEntity)` (`ServerPlayer`) for a `LecternMenu`:
/// title `container.lectern` (`LecternBlockEntity.getDisplayName`), menu type
/// `minecraft:lectern`. The book is resolved first, and the resolved copy is stored back.
pub fn open_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    use mc_protocol::packets::play_clientbound_world as wp;
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let level = server.player_level(player_id);
    server.level_mut(level).world.ensure_lectern(pos);
    if let Some(book) = server.level(level).world.lectern(pos).and_then(|l| l.book.clone()) {
        let mut resolved = book.clone();
        resolve_book(server, &mut resolved);
        if resolved != book {
            if let Some(l) = server.level_mut(level).world.lectern_mut(pos) {
                l.book = Some(resolved);
            }
        }
    }
    let (book, page) = server
        .level(level)
        .world
        .lectern(pos)
        .map(|l| (l.book.clone().unwrap_or_else(beichen_menu::empty_stack), l.page))
        .unwrap_or_else(|| (beichen_menu::empty_stack(), 0));
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:lectern").unwrap_or(0);
    let mut menu = menu_lectern::lectern_menu(pos, id, &book, page);
    menu.bind_block_entities(&server.level(level).world);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.lectern"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// `LecternMenu.clickMenuButton` (`LecternMenu`) for the open lectern menu. Page buttons
/// set the menu's page (the block entity's clamp runs in [`flush_open`]). Take-book needs
/// `player.mayBuild()`, which adventure lacks, and the book goes to the inventory or is
/// dropped. The menu's book slot is cleared; the lectern follows in [`flush_open`].
pub fn click_button(server: &mut beichen_state::ServerState, player_id: i32, button: i32) {
    let Some(kind) = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.kind.clone()) else {
        return;
    };
    let MenuKind::Lectern { .. } = kind else { return };
    if button == menu_lectern::BUTTON_TAKE_BOOK {
        let may_build = server
            .players().players
            .get(&player_id)
            .map(|p| p.gamemode != beichen_player::GAMEMODE_ADVENTURE)
            .unwrap_or(false);
        if !may_build {
            return;
        }
        let MenuKind::Lectern { pos } = kind else { return };
        let level = server.player_level(player_id);
        let book = server
            .level_mut(level)
            .world
            .lectern_mut(pos)
            .and_then(|l| {
                let taken = l.book.take()?;
                l.set_book(beichen_menu::empty_stack());
                Some(taken)
            })
            .unwrap_or_else(beichen_menu::empty_stack);
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            if let Some(menu) = p.open_menu.as_mut() {
                menu.locals[menu_lectern::BOOK_SLOT] = Default::default();
            }
        }
        if book.is_empty() {
            sync_viewers(server, level, pos);
            return;
        }
        reset_book_state(&mut server.level_ctx(level), pos, false, None);
        // `player.getInventory().add(book)`, else `player.drop(book, false, PREDICTED)`.
        let left = server.players_mut().players.get_mut(&player_id).and_then(|p| p.inventory.add(book));
        if let Some(left) = left {
            crate::entities::drop_item_from_player(
                server,
                player_id,
                left,
                false,
                false,
                crate::entities::Prediction::Predicted,
            );
        }
        sync_viewers(server, level, pos);
        return;
    }
    let MenuKind::Lectern { pos } = kind else { return };
    let level = server.player_level(player_id);
    // `MH-102`: sync live book/page from the lectern before computing page jumps so a stale
    // viewer snapshot can never overwrite or delete a book replaced by another player.
    sync_viewer(server, player_id, level, pos);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        if let Some(menu) = p.open_menu.as_mut() {
            if let Some(page) = menu_lectern::page_for_button(menu, button) {
                menu.data[0] = page;
            }
        }
    }
    let want_page = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .and_then(|m| m.data.first().copied())
        .unwrap_or(0);
    let mut page_moved = false;
    if let Some(l) = server.level_mut(level).world.lectern_mut(pos) {
        if l.book.is_some() && want_page != l.page {
            let before = l.page;
            l.set_page(want_page);
            page_moved = l.page != before;
        }
    }
    if page_moved {
        signal_page_change(server, level, pos);
    }
    sync_viewers(server, level, pos);
}

/// `MH-102`: refresh one open `LecternMenu`'s book slot and page counter from the live lectern
/// block entity so stale snapshots can never duplicate a taken book or wipe a replaced book.
pub fn sync_viewer(server: &mut beichen_state::ServerState, player_id: i32, level: LevelId, pos: BlockPos) {
    let (book, page) = server
        .level(level)
        .world
        .lectern(pos)
        .map(|l| (l.book.clone().unwrap_or_else(beichen_menu::empty_stack), l.page))
        .unwrap_or_else(|| (beichen_menu::empty_stack(), 0));
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        if let Some(menu) = p.open_menu.as_mut() {
            if matches!(menu.kind, MenuKind::Lectern { pos: mp } if mp == pos) {
                if !menu.locals.is_empty() {
                    menu.locals[menu_lectern::BOOK_SLOT] = beichen_menu::to_slot(book);
                }
                if !menu.data.is_empty() {
                    menu.data[0] = page;
                }
            }
        }
    }
}

/// Refresh every player on `level` who currently has a `LecternMenu` open on `pos`.
fn sync_viewers(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let viewers: Vec<i32> = server
        .players().players
        .iter()
        .filter_map(|(&pid, p)| {
            (p.level == level
                && p.open_menu
                    .as_ref()
                    .is_some_and(|m| matches!(m.kind, MenuKind::Lectern { pos: mp } if mp == pos)))
            .then_some(pid)
        })
        .collect();
    for pid in viewers {
        sync_viewer(server, pid, level, pos);
    }
}

/// Writes the open lectern menu back to the block entity (`LecternBlockEntity.bookAccess` and
/// `dataAccess`). A book the slot no longer holds is removed: `onBookItemRemove`
/// clears the page and resets the state (`resetBookState(…, false)`). A page the menu changed is
/// set through `setPage`, which signals when the page moved.
pub fn flush_open(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(menu) = server.players().players.get(&player_id).and_then(|p| p.open_menu.clone()) else { return };
    let MenuKind::Lectern { pos } = menu.kind else { return };
    let level = server.player_level(player_id);
    let shown = menu_lectern::book_of(&menu);
    let want_page = menu.data.first().copied().unwrap_or(0);
    let mut removed = false;
    let mut page_moved = false;
    if let Some(l) = server.level_mut(level).world.lectern_mut(pos) {
        if l.book.is_some() && shown.is_empty() {
            l.set_book(beichen_menu::empty_stack());
            removed = true;
        } else if l.book.is_some() && want_page != l.page {
            let before = l.page;
            l.set_page(want_page);
            page_moved = l.page != before;
        }
    }
    if removed {
        reset_book_state(&mut server.level_ctx(level), pos, false, None);
    }
    if page_moved {
        signal_page_change(server, level, pos);
    }
    sync_viewers(server, level, pos);
}

/// `LecternBlockEntity.preRemoveSideEffects` (`LecternBlockEntity`): a lectern broken
/// with a book pops the book out at `pos + (0.5 + 0.25·facing.x, 1, 0.5 + 0.25·facing.z)` with the
/// default pickup delay.
pub fn on_removed(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    if !is_lectern(state.block().name()) {
        return;
    }
    let Some(book) = ctx
        .world_mut()
        .lectern_mut(pos)
        .and_then(|l| l.book.take())
    else {
        return;
    };
    let (fx, _, fz) = beichen_world::blocks::dir::step(
        beichen_world::blocks::prop(state, "facing")
            .and_then(beichen_world::blocks::dir::from_name)
            .unwrap_or(beichen_world::blocks::dir::NORTH),
    );
    beichen_world::spawn::request_item_entity(
        ctx,
        mc_data::math::Vec3::new(
            pos.x as f64 + 0.5 + 0.25 * fx as f64,
            pos.y as f64 + 1.0,
            pos.z as f64 + 0.5 + 0.25 * fz as f64,
        ),
        mc_data::math::Vec3::ZERO,
        book,
    );
}
