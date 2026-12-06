//! `LecternBlock` / `LecternBlockEntity` — the book slot:
//! - insert (`LecternBlock.useItemOn` → `tryPlaceBook` →
//!   `placeBook`): a `#lectern_books` stack (written/writable
//!   books) is consumed one deep, stored in the BE and flagged
//!   `HAS_BOOK` via `resetBookState` (flag 3);
//! - removal (`LecternBlockEntity.preRemoveSideEffects`): a
//!   broken lectern pops the book out at the facing offset;
//! - NBT (`LecternBlockEntity.loadAdditional/saveAdditional`):
//!   `Book` + `Page`, the page clamped into `0..pageCount - 1`
//!   (`setPage`).
//! The `LecternMenu` (use, page buttons, take-book, the page signal) is covered by
//! `lectern_menu.rs`.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_data::item::Item;
use mc_protocol::item::DataComponent;

const N: &str = "LecternBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn lectern(facing: &str, has_book: bool) -> BlockState {
    named("minecraft:lectern")
        .with_property("facing", facing)
        .unwrap()
        .with_property("has_book", if has_book { "true" } else { "false" })
        .unwrap()
        .with_property("powered", "false")
        .unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// A writable book stack with `n` pages.
fn book(n: usize) -> mc_protocol::item::ItemStack {
    let item = Item::from_name("minecraft:writable_book").expect("book");
    let mut stack = mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() };
    let content = mc_protocol::item::WritableBookContent {
        pages: (0..n).map(|_| mc_protocol::item::Filterable::raw("page".to_string())).collect(),
    };
    stack.patch.set_named("writable_book_content", DataComponent::WritableBookContent(content));
    stack
}

#[test]
fn a_writable_book_inserts_and_the_break_pops_it_back_out() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, lectern("north", false));

    // `placeBook` (`LecternBlock`): give the book into the
    // hand and click — the use arm consumes one and flips `HAS_BOOK`.
    srv.give(N, "writable_book", 1);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    let st = state_at(&srv, pos);
    assert_eq!(st.property("has_book"), Some("true"), "HAS_BOOK flips on insert");
    assert_eq!(st.property("powered"), Some("false"), "resetBookState clears POWERED");
    {
        let world = &srv.server.overworld().world;
        let l = world.lectern(pos).expect("lectern BE");
        let book = l.book.as_ref().expect("book stored");
        assert_eq!(book.item.name(), "minecraft:writable_book", "the book is stored");
    }

    // `preRemoveSideEffects` (`LecternBlockEntity`): the
    // break pops the book out at the facing offset (facing north =
    // -z half).
    c.dig(&mut srv, pos, 1);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air");
    c.sync(&mut srv, 2);
    let books: Vec<_> = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:writable_book" => Some(e.pos),
            _ => None,
        })
        .collect();
    assert_eq!(books.len(), 1, "exactly one book popped out");
    assert!((books[0].z - 0.25).abs() < 0.05, "at the north offset (got z {})", books[0].z);
}

#[test]
fn non_books_fall_through_and_a_loaded_lectern_consumes_the_click() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, lectern("north", false));

    // `useItemOn` — a stone is not a `#lectern_books` item.
    srv.give(N, "stone", 1);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, pos).property("has_book"), Some("false"), "stone never inserts");
    assert_eq!(srv.count_item(N, "stone"), 1, "stone is not consumed");

    // Load the lectern by hand (the BE path), then a click is consumed
    // (`useItemOn` + `useWithoutItem` — no menu).
    let level = srv.server.overworld().id;
    {
        let world = &mut srv.server.overworld_mut().world;
        world.ensure_lectern(pos);
        world.lectern_mut(pos).expect("lectern BE").set_book(book(2));
    }
    set(&mut srv, pos, lectern("north", true));
    let _ = level;
    srv.give(N, "stone", 1);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    // The interaction is consumed (`useWithoutItem`) but the item
    // is untouched — and nothing was placed on top.
    assert_eq!(srv.count_item(N, "stone"), 2, "the loaded lectern consumes the click, not the item");
    assert_ne!(
        state_at(&srv, BlockPos::new(2, 202, 0)).block().name(),
        "minecraft:stone",
        "the click does not fall through to placement"
    );
    assert_eq!(state_at(&srv, pos).property("has_book"), Some("true"));
}

#[test]
fn nbt_roundtrip_restores_the_book_and_clamps_the_page() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, lectern("north", true));
    let world = &mut srv.server.overworld_mut().world;
    world.ensure_lectern(pos);
    {
        let l = world.lectern_mut(pos).expect("lectern BE");
        l.set_book(book(4));
        l.set_page(2);
    }
    // `saveAdditional` (`LecternBlockEntity`) → reload.
    let saved = world.lectern(pos).expect("lectern BE").clone();
    beichen_world::lectern::persist(world, pos, &saved, "minecraft:lectern");
    world.remove_lectern(pos);
    world.ensure_lectern(pos);
    let re = world.lectern(pos).expect("reloaded lectern BE");
    assert_eq!(
        re.book.as_ref().map(|b| b.item.name()),
        Some("minecraft:writable_book"),
        "Book survives"
    );
    assert_eq!(re.page, 2, "Page survives");
    assert_eq!(re.page_count, 4, "pageCount is recounted (`getPageCount`)");

    // `setPage` clamps.
    let l = world.lectern_mut(pos).expect("lectern BE");
    l.set_page(99);
    assert_eq!(l.page, 3, "the page clamps to pageCount - 1");
    l.set_page(-5);
    assert_eq!(l.page, 0, "the page clamps to 0");
}
