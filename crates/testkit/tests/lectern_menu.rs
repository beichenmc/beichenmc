//! `LecternMenu` (`LecternMenu`) over the lectern block entity:
//! - use on a loaded lectern opens the menu (`LecternBlock.useWithoutItem` → `openScreen`,
//!   `LecternBlock`); an empty one is consumed;
//! - page buttons (`LecternMenu.clickMenuButton`) set the page through `setPage`
//!   (`LecternBlockEntity`), which signals (`LecternBlock.signalPageChange`,
//!   ): `POWERED` on, cleared by the scheduled tick;
//! - the comparator reads the page (`LecternBlockEntity.getRedstoneSignal`);
//! - take-book needs `mayBuild`, so adventure keeps the book;
//! - a pickup from the book slot empties the lectern (`bookAccess.removeItem`).

use beichen_menu::lectern as menu_lectern;
use beichen_menu::MenuKind;
use beichen_server::gameplay::lectern as host;
use beichen_server::gameplay::mobs::interact::InteractionResult;
use beichen_testkit::TestServer;
use beichen_world::lectern::redstone_signal;
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, Filterable, ItemStack, WritableBookContent};

const N: &str = "LecternMenuBot";

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = beichen_testkit::FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv
}

fn lectern_state(has_book: bool) -> BlockState {
    Block::from_name("minecraft:lectern")
        .expect("lectern")
        .default_state()
        .with_property("facing", "north")
        .unwrap()
        .with_property("has_book", if has_book { "true" } else { "false" })
        .unwrap()
        .with_property("powered", "false")
        .unwrap()
}

/// A writable book with `n` pages (`WritableBookContent.pages`).
fn book(n: usize) -> ItemStack {
    let mut stack = ItemStack {
        item: Item::from_name("minecraft:writable_book").expect("book"),
        count: 1,
        patch: Default::default(),
    };
    let content = WritableBookContent { pages: (0..n).map(|_| Filterable::raw("page".to_string())).collect() };
    stack.patch.set_named("writable_book_content", DataComponent::WritableBookContent(content));
    stack
}

/// A lectern at `pos` holding `n`-page `book` on `page`, with `HAS_BOOK` set.
fn loaded_lectern(srv: &mut TestServer, pos: BlockPos, n: usize, page: i32) {
    srv.server.overworld_mut().world.set_block(pos, lectern_state(true));
    let world = &mut srv.server.overworld_mut().world;
    world.ensure_lectern(pos);
    let l = world.lectern_mut(pos).expect("lectern BE");
    l.set_book(book(n));
    l.set_page(page);
}

fn page_of(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server.overworld().world.lectern(pos).expect("lectern BE").page
}

fn powered(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("powered") == Some("true")
}

fn eid(srv: &TestServer) -> i32 {
    srv.eid(N)
}

fn open_lectern_kind(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .players.players
        .get(&eid)
        .and_then(|p| p.open_menu.as_ref())
        .is_some_and(|m| matches!(m.kind, MenuKind::Lectern { .. }))
}

fn click(srv: &mut TestServer, eid: i32, button: i32) {
    host::click_button(&mut srv.server, eid, button);
}

#[test]
fn using_a_loaded_lectern_opens_the_lectern_menu_and_an_empty_one_is_consumed() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    let eid = eid(&srv);

    srv.server.overworld_mut().world.set_block(pos, lectern_state(false));
    assert!(matches!(host::use_lectern_empty(&mut srv.server, eid, pos), InteractionResult::Consume));
    assert!(!open_lectern_kind(&srv, eid), "an empty lectern opens nothing");

    loaded_lectern(&mut srv, pos, 3, 1);
    assert!(matches!(host::use_lectern_empty(&mut srv.server, eid, pos), InteractionResult::Success));
    assert!(open_lectern_kind(&srv, eid), "a loaded lectern opens LecternMenu");
    let menu = srv.server.players.players.get(&eid).and_then(|p| p.open_menu.as_ref()).expect("menu");
    assert_eq!(menu.data[0], 1, "the menu shows the lectern's page");
    assert_eq!(menu_lectern::book_of(menu).count, 1, "the book is in the book slot");
}

#[test]
fn page_buttons_turn_the_page_clamp_at_both_ends_and_signal_the_redstone_pulse() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    let eid = eid(&srv);
    loaded_lectern(&mut srv, pos, 3, 0);
    host::use_lectern_empty(&mut srv.server, eid, pos);

    // `LecternMenu.clickMenuButton`: previous at page 0 stays at 0 (`setPage` clamps).
    click(&mut srv, eid, menu_lectern::BUTTON_PREV_PAGE);
    assert_eq!(page_of(&srv, pos), 0, "previous from the first page stays there");
    assert!(!powered(&srv, pos), "no page change, no pulse");

    click(&mut srv, eid, menu_lectern::BUTTON_NEXT_PAGE);
    assert_eq!(page_of(&srv, pos), 1, "next turns one page");
    assert!(powered(&srv, pos), "signalPageChange sets POWERED");

    // The comparator reads the page: floor(1/2 * 14) + 1 book = 8 (`getRedstoneSignal`).
    let world = &srv.server.overworld().world;
    assert_eq!(redstone_signal(world.lectern(pos).expect("lectern BE")), 8);

    // A jump past the end clamps to the last page (`BUTTON_PAGE_JUMP_RANGE_START`).
    click(&mut srv, eid, menu_lectern::BUTTON_PAGE_JUMP_RANGE_START + 9);
    assert_eq!(page_of(&srv, pos), 2, "a jump clamps to the last page");

    // The scheduled tick clears the pulse (`LecternBlock.tick`).
    let level = srv.server.player_level(eid);
    host::scheduled_tick(&mut srv.server, level, pos);
    assert!(!powered(&srv, pos), "the tick clears POWERED");
}

#[test]
fn take_book_hands_the_book_over_and_resets_the_lectern_in_survival() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    let eid = eid(&srv);
    loaded_lectern(&mut srv, pos, 2, 1);
    host::use_lectern_empty(&mut srv.server, eid, pos);

    click(&mut srv, eid, menu_lectern::BUTTON_TAKE_BOOK);
    let world = &srv.server.overworld().world;
    let l = world.lectern(pos).expect("lectern BE");
    assert!(l.book.is_none(), "the lectern no longer holds the book");
    assert_eq!(l.page, 0, "onBookItemRemove clears the page (LecternBlockEntity)");
    assert_eq!(srv.server.overworld().world.block_state(pos).property("has_book"), Some("false"));
}

#[test]
fn adventure_players_cannot_take_the_book() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    let eid = eid(&srv);
    loaded_lectern(&mut srv, pos, 2, 0);
    host::use_lectern_empty(&mut srv.server, eid, pos);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_ADVENTURE;
    srv.server.players.players.get_mut(&eid).expect("player").gamemode = beichen_player::GAMEMODE_ADVENTURE;

    click(&mut srv, eid, menu_lectern::BUTTON_TAKE_BOOK);
    assert!(srv.server.overworld().world.lectern(pos).expect("BE").book.is_some(), "mayBuild is false in adventure");
}

#[test]
fn a_pickup_from_the_book_slot_empties_the_lectern() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    let eid = eid(&srv);
    loaded_lectern(&mut srv, pos, 2, 1);
    host::use_lectern_empty(&mut srv.server, eid, pos);

    // The click engine empties the book slot; `flush_open` writes that back (`bookAccess.removeItem`).
    if let Some(menu) = srv.server.players.players.get_mut(&eid).and_then(|p| p.open_menu.as_mut()) {
        menu.locals[menu_lectern::BOOK_SLOT] = Default::default();
    }
    host::flush_open(&mut srv.server, eid);
    let world = &srv.server.overworld().world;
    assert!(world.lectern(pos).expect("BE").book.is_none());
    assert_eq!(world.block_state(pos).property("has_book"), Some("false"));
}
