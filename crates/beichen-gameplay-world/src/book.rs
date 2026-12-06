//! OWNER: `WritableBookItem` / `WrittenBookItem`
//! (`WritableBookItem`,
//! `WrittenBookItem`) — the book open
//! (`ServerPlayer.openItemGui`), the `ServerboundEditBookPacket` mirror
//! (`ServerGamePacketListenerImpl.handleEditBook`: page updates + signing)
//! and `WrittenBookContent.resolveForItem` (the "resolveBookComponents" of
//! older mappings) on open.
//!
//! Vanilla anchors (26.2 reference):
//! - `WritableBookItem.use` (`WritableBookItem`) /
//!   `WrittenBookItem.use` (`WrittenBookItem`):
//!   `player.openItemGui(itemStack, hand)` + `awardStat(ITEM_USED)` (no
//!   stats port) → `InteractionResult.SUCCESS`.
//! - `ServerPlayer.openItemGui` (`ServerPlayer`): a written
//!   book resolves its pages (`resolveForItem`) and resyncs the menu when
//!   the stack changed, then `ClientboundOpenBookPacket(hand)`.
//! - `ServerGamePacketListenerImpl.handleEditBook`,
//!   `updateBookContents`, `signBook`,
//!   `filterableFromOutgoing`.
//! - `WrittenBookContent.resolveForItem` (`WrittenBookContent`),
//!   `resolve`, `markResolved`, `resolvePage`
//!   `Filterable.resolve` (`Filterable`),
//!   `ComponentUtils.resolve` (`ComponentUtils`) +
//!   `resolveStyle`.
//!
//! Listed (no data/machinery in this tree yet):
//! - `NbtContents.resolve` (`NbtContents`) needs the NBT-path
//!   evaluator (`NbtPathArgument`) + `TextComponentTagVisitor`;
//! - `SelectorContents.resolve` (`SelectorContents`) needs the
//!   `EntitySelector`-in-text + entity-display-name list;
//! - `WrittenBookContent.isPageTooLarge` is the JSON-length
//!   guard; the resolved arms here only copy or shrink a page, so a page
//!   can never grow past its input.
//! Those keep their raw contents in an otherwise-resolved page (the client
//! renders the raw source text, `SelectorContents.visit`).

use mc_protocol::item::{
    component_id, DataComponent, Filterable, ItemStack, WritableBookContent, WrittenBookContent,
};
use mc_protocol::text::{HoverEvent, Text, TextArg, TextContent};
use mc_protocol::Encode;

use crate::items;
use beichen_player::conn::ConnExt;

/// `WritableBookItem.use` / `WrittenBookItem.use`
/// (`WritableBookItem`, `WrittenBookItem`).
pub fn book_use(server: &mut beichen_state::ServerState, player_id: i32, hand: u8, stack: &ItemStack) {
    open_item_gui(server, player_id, hand, stack);
}

/// `ServerPlayer.openItemGui` (`ServerPlayer`).
fn open_item_gui(server: &mut beichen_state::ServerState, player_id: i32, hand: u8, stack: &ItemStack) {
    if stack.patch.get(mc_data::components::WRITTEN_BOOK_CONTENT).is_none() {
        // `player.openItemGui` only acts on `WRITTEN_BOOK_CONTENT`; a
        // writable book's editor opens client-side off the SUCCESS result
        // (`LocalPlayer.openItemGui`).
        return;
    }
    let mut resolved = stack.clone();
    let changed = resolve_for_item(server, player_id, &mut resolved);
    if changed {
        // `containerMenu.broadcastChanges()` — the resolved stack replaces
        // the hand slot and resyncs.
        items::set_hand_stack(server, player_id, hand, resolved);
        crate::inventory::broadcast_current_menu(server, player_id);
    } else if resolved != *stack {
        // `resolveForItem`'s `markResolved` path mutates without reporting
        // a change (no `broadcastChanges()` — vanilla syncs it later).
        items::set_hand_stack(server, player_id, hand, resolved);
    }
    send_open_book(server, player_id, hand);
}

/// `ClientboundOpenBookPacket(hand)` (`ClientboundOpenBookPacket`).
fn send_open_book(server: &mut beichen_state::ServerState, player_id: i32, hand: u8) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let mut body = Vec::with_capacity(2);
    wp::OpenBook { hand: hand as i32 }.encode(&mut body);
    p.conn.send_shared(wp::OpenBook::ID, bytes::Bytes::from(body));
}

/// `ServerGamePacketListenerImpl.handleEditBook`: only
/// hotbar slots (`Inventory.isHotbarSlot`) and the offhand (40) are
/// editable; an optional title turns the edit into a signing. The async
/// `filterTextPacket` text filtering has no service port — every
/// `FilteredText` passes through unfiltered (`filterableFromOutgoing`
/// with `isTextFilteringEnabled() == false` → `Filterable.from(text)` =
/// raw + no filtered side, `Filterable`).
pub fn handle_edit_book(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    slot: i32,
    pages: Vec<String>,
    title: Option<String>,
) {
    // `Inventory.isHotbarSlot(slot) || slot == 40` → the flat container
    // slots (`Inventory.items_slot`, beichen-menu inventory.rs:50-62:
    // hotbar 0..8 → 36..44; vanilla `Inventory.getItem(40)` is the
    // offhand → flat 45).
    let flat = match slot {
        0..=8 => 36 + slot as usize,
        40 => 45,
        _ => return,
    };
    match title {
        Some(title) => sign_book(server, player_id, flat, &title, &pages),
        None => update_book_contents(server, player_id, flat, &pages),
    }
}

/// `ServerGamePacketListenerImpl.updateBookContents`: the
/// carried writable book gets the sent pages.
const MAX_BOOK_PAGES: usize = 100;
const MAX_BOOK_PAGE_CHARS: usize = 1024;
const MAX_BOOK_TITLE_CHARS: usize = 32;

fn clamp_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn update_book_contents(server: &mut beichen_state::ServerState, player_id: i32, flat: usize, pages: &[String]) {
    if pages.len() > MAX_BOOK_PAGES {
        return;
    }
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let Some(mut stack) = p.inventory.slots.get(flat).and_then(|s| s.0.clone()) else { return };
    if !has_writable_content(&stack) {
        return;
    }
    let content = WritableBookContent {
        pages: pages
            .iter()
            .take(MAX_BOOK_PAGES)
            .map(|s| pass_through_string(&filter_book_text(clamp_chars(s, MAX_BOOK_PAGE_CHARS), true)))
            .collect(),
    };
    stack.patch.set(mc_data::components::WRITABLE_BOOK_CONTENT, DataComponent::WritableBookContent(content));
    p.inventory.slots[flat] = mc_protocol::item::Slot(Some(stack));
    p.inventory.dirty.insert(flat);
    // `containerMenu.broadcastChanges()` — resync the slot.
    crate::inventory::broadcast_current_menu(server, player_id);
}

/// `ServerGamePacketListenerImpl.signBook`:
/// `transmuteCopy(Items.WRITTEN_BOOK)` minus `WRITABLE_BOOK_CONTENT`, the
/// pages wrapped as literal components, and a fresh
/// `WrittenBookContent(title, player.getPlainTextName(), 0, pages, true)`.
fn sign_book(server: &mut beichen_state::ServerState, player_id: i32, flat: usize, title: &str, pages: &[String]) {
    if pages.len() > MAX_BOOK_PAGES || title.chars().count() > MAX_BOOK_TITLE_CHARS {
        return;
    }
    let author = server
        .players().players
        .get(&player_id)
        .map(|p| p.identity.name.clone())
        .unwrap_or_default();
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let Some(slot) = p.inventory.slots.get(flat).and_then(|s| s.0.clone()) else { return };
    if !has_writable_content(&slot) {
        return;
    }
    // `carried.transmuteCopy(Items.WRITTEN_BOOK)` — same count + patch,
    // new item (defaults come from the written book).
    let mut written = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:written_book").expect("written_book"),
        count: slot.count,
        patch: slot.patch.clone(),
    };
    written.patch.remove(mc_data::components::WRITABLE_BOOK_CONTENT);
    let clean_title = filter_book_text(clamp_chars(title, MAX_BOOK_TITLE_CHARS), false);
    let content = WrittenBookContent {
        title: pass_through_string(&clean_title),
        author,
        generation: 0,
        pages: pages
            .iter()
            .take(MAX_BOOK_PAGES)
            .map(|s| Filterable {
                raw: Text::literal(filter_book_text(clamp_chars(s, MAX_BOOK_PAGE_CHARS), true)),
                filtered: None,
            })
            .collect(),
        resolved: true,
    };
    written.patch.set(mc_data::components::WRITTEN_BOOK_CONTENT, DataComponent::WrittenBookContent(content));
    p.inventory.slots[flat] = mc_protocol::item::Slot(Some(written));
    p.inventory.dirty.insert(flat);
    // `containerMenu.broadcastChanges()` — resync the slot.
    crate::inventory::broadcast_current_menu(server, player_id);
}

/// `Filterable.from(text)` with the unfiltered `FilteredText` a passthrough
/// filter produces (`filterableFromOutgoing`).
/// `StringUtil.filterText` (`StringUtil`): strips `§`, control characters (< 0x20, 0x7f),
/// and newlines unless `allow_line_breaks` is true.
fn filter_book_text(s: &str, allow_line_breaks: bool) -> String {
    s.chars()
        .filter(|&c| (allow_line_breaks && c == '\n') || (c != '\u{a7}' && c >= ' ' && c != '\u{7f}'))
        .collect()
}

fn pass_through_string(s: &str) -> Filterable<String> {
    Filterable { raw: s.to_string(), filtered: None }
}

/// `ItemStack.has(DataComponents.WRITABLE_BOOK_CONTENT)` — a patch
/// override, else the writable book's default `WritableBookContent.EMPTY`
/// (`Items`), minus an explicit patch removal.
fn has_writable_content(stack: &ItemStack) -> bool {
    if stack.patch.get(mc_data::components::WRITABLE_BOOK_CONTENT).is_some() {
        return true;
    }
    stack.item.name() == "minecraft:writable_book"
        && component_id("writable_book_content").is_some_and(|id| !stack.patch.removed().contains(&id))
}

/// `WrittenBookContent.resolveForItem` (`WrittenBookContent`):
/// an unresolved book resolves its pages and reports `true` (→
/// `broadcastChanges`); a failed resolve still marks the book resolved and
/// reports `false`.
fn resolve_for_item(server: &beichen_state::ServerState, player_id: i32, stack: &mut ItemStack) -> bool {
    let Some(DataComponent::WrittenBookContent(content)) =
        stack.patch.get(mc_data::components::WRITTEN_BOOK_CONTENT).cloned()
    else {
        return false;
    };
    if content.resolved {
        return false;
    }
    match resolve_content(server, player_id, &content) {
        Some(resolved) => {
            stack.patch.set(mc_data::components::WRITTEN_BOOK_CONTENT, DataComponent::WrittenBookContent(resolved));
            true
        }
        None => {
            // `content.markResolved()` (`WrittenBookContent`).
            stack.patch.set(mc_data::components::WRITTEN_BOOK_CONTENT,
                DataComponent::WrittenBookContent(WrittenBookContent { resolved: true, ..content.clone() }),
            );
            false
        }
    }
}
/// `LecternBlockEntity.resolveBook` (`LecternBlockEntity`): the lectern's context has
/// no player (`CommandSource.NULL`), so no source id is passed (`-1`).
pub fn resolve_lectern_book(server: &beichen_state::ServerState, book: &mut ItemStack) {
    const NO_SOURCE_PLAYER: i32 = -1;
    let _ = resolve_for_item(server, NO_SOURCE_PLAYER, book);
}

/// `WrittenBookContent.resolve` (`WrittenBookContent`): every
/// page must resolve, else the whole book stays unresolved.
fn resolve_content(server: &beichen_state::ServerState, player_id: i32, content: &WrittenBookContent) -> Option<WrittenBookContent> {
    let mut pages = Vec::with_capacity(content.pages.len());
    for page in &content.pages {
        pages.push(resolve_page(server, player_id, page)?);
    }
    Some(WrittenBookContent {
        title: content.title.clone(),
        author: content.author.clone(),
        generation: content.generation,
        pages,
        resolved: true,
    })
}

/// `WrittenBookContent.resolvePage` over
/// `Filterable.resolve` (`Filterable`): resolve the raw side
/// and the filtered side alike; the `isPageTooLarge` guard is listed (the
/// module doc explains why it cannot fire here).
fn resolve_page(server: &beichen_state::ServerState, player_id: i32, page: &Filterable<Text>) -> Option<Filterable<Text>> {
    let raw = resolve_text(server, player_id, &page.raw, 0);
    let filtered = match &page.filtered {
        Some(f) => Some(resolve_text(server, player_id, f, 0)),
        None => None,
    };
    Some(Filterable { raw, filtered })
}

/// `ComponentUtils.resolve` (`ComponentUtils`): past the depth
/// limit (100, `ResolutionContext`) the subtree is copied
/// untouched (`STOP_PROCESSING_AND_COPY_REMAINING`); contents resolve at
/// depth+1, siblings recursively, and `ShowText` hover events recurse
/// (`resolveStyle`).
fn resolve_text(server: &beichen_state::ServerState, player_id: i32, text: &Text, depth: i32) -> Text {
    const DEPTH_LIMIT: i32 = 100;
    if depth > DEPTH_LIMIT {
        return text.clone();
    }
    let content = resolve_contents(server, player_id, &text.content, depth + 1);
    let extra = text.extra.iter().map(|s| resolve_text(server, player_id, s, depth + 1)).collect();
    let mut style = text.style.clone();
    if let Some(HoverEvent::ShowText(t)) = &text.style.hover_event {
        style.hover_event = Some(HoverEvent::ShowText(Box::new(resolve_text(server, player_id, t, depth + 1))));
    }
    Text { content, style, extra }
}

/// `ComponentContents.resolve` per type. The default
/// (`ComponentContents`) is `MutableComponent.create(this)` —
/// an unchanged copy (`Text`/`Keybind`/`Raw` here).
fn resolve_contents(server: &beichen_state::ServerState, player_id: i32, content: &TextContent, depth: i32) -> TextContent {
    match content {
        // `TranslatableContents.resolve` (`TranslatableContents`):
        // component args resolve at the contents' depth, primitives pass on.
        TextContent::Translatable { key, fallback, args } => {
            let args = args
                .iter()
                .map(|a| match a {
                    TextArg::Component(c) => {
                        TextArg::Component(Box::new(resolve_text(server, player_id, c, depth)))
                    }
                    p => p.clone(),
                })
                .collect();
            TextContent::Translatable { key: key.clone(), fallback: fallback.clone(), args }
        }
        // `ScoreContents.resolve` (`ScoreContents`) with no
        // scoreboard: this server's scoreboard has teams only (no
        // objectives), which is exactly vanilla's
        // `getObjective(objective) == null` fall-through →
        // `Component.empty()`.
        TextContent::Score { .. } => TextContent::Text(String::new()),
        // `ObjectContents.resolve` (`ObjectContents`) with the
        // default `objectInfoValidator` (`ResolutionContext` —
        // always true): contents kept, fallback resolved.
        TextContent::ObjectSprite { atlas, sprite, fallback } => TextContent::ObjectSprite {
            atlas: atlas.clone(),
            sprite: sprite.clone(),
            fallback: fallback
                .as_ref()
                .map(|f| Box::new(resolve_text(server, player_id, f, depth))),
        },
        TextContent::ObjectPlayer { player, hat, fallback } => TextContent::ObjectPlayer {
            player: player.clone(),
            hat: *hat,
            fallback: fallback
                .as_ref()
                .map(|f| Box::new(resolve_text(server, player_id, f, depth))),
        },
        // `NbtContents.resolve` (`NbtContents`) and
        // `SelectorContents.resolve` (`SelectorContents`) are
        // listed (module doc): the raw contents stay for the client's
        // source-text fallback render.
        other => other.clone(),
    }
}
