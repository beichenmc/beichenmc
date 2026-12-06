//! `ChiseledBookShelfBlock` (`ChiseledBookShelfBlock`,
//! 26.2) over `SelectableSlotContainer`
//! (`SelectableSlotContainer`) and its block
//! entity `ChiseledBookShelfBlockEntity`
//! (`ChiseledBookShelfBlockEntity`):
//! - the click grid (`SelectableSlotContainer`): a 2-row x 3-column
//!   face, row 0 at the top, the x axis mirrored on NORTH and the depth axis
//!   mirrored on EAST, each clamped into the grid (`ChiseledBookShelfBlock`
//!   gives 2x3); clicks off the facing face, or on the vertical faces, select nothing;
//! - the block entity follows the block (`World::ensure_chiseled_bookshelf`, the
//!   lectern/jukebox convention);
//! - `setItem` stores only `#bookshelf_books`, one per slot (`ChiseledBookShelfBlockEntity`);
//! - `removeItem` takes the whole slot, and `updateState`
//!    flags `slot_N_occupied` and `last_interacted_slot`;
//! - the click path: a book on a free cell goes in (`ChiseledBookShelfBlock`),
//!   a filled cell gives its book back, an empty-hand click on an
//!   empty cell is consumed, a non-book stone is refused into the
//!   empty-hand arm, and breaking the shelf spills its books
//!   (`BlockEntity.preRemoveSideEffects`, `BlockEntity`);
//! - NBT (`loadAdditional`/`saveAdditional`) and the chunk round trip.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::dir::{DOWN, EAST, NORTH, SOUTH, UP, WEST};
use beichen_world::chiseled_bookshelf::ChiseledBookShelf;
use beichen_world::list_container::ListBackedContainer;
use beichen_world::slot_container::hit_slot;
use beichen_world::World;
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::BlockHitResult;

const ROWS: i32 = 2;
const COLUMNS: i32 = 3;
const SLOT: [&str; 6] = ["slot_0_occupied", "slot_1_occupied", "slot_2_occupied", "slot_3_occupied", "slot_4_occupied", "slot_5_occupied"];
const N: &str = "ShelfBot";

fn hit(pos: BlockPos, face: u8, cursor: (f64, f64, f64)) -> BlockHitResult {
    BlockHitResult {
        pos,
        direction: face,
        cursor: Vec3 { x: cursor.0, y: cursor.1, z: cursor.2 },
        inside: false,
        world_border_hit: false,
    }
}

fn slot(face: u8, facing: u8, cursor: (f64, f64, f64)) -> Option<i32> {
    hit_slot(&hit(BlockPos::new(2, 201, 0), face, cursor), facing, ROWS, COLUMNS)
}

#[test]
fn north_face_mirrors_x_and_row_zero_is_the_top() {
    // `NORTH -> Vec2(1.0 - x, y)` (`SelectableSlotContainer`): the west
    // edge (x = 0) reads the right-hand column.
    assert_eq!(slot(NORTH, NORTH, (0.1, 0.9, 0.0)), Some(2), "top, right column");
    assert_eq!(slot(NORTH, NORTH, (0.9, 0.1, 0.0)), Some(3), "bottom, left column");
    assert_eq!(slot(NORTH, NORTH, (0.5, 0.5, 0.0)), Some(4), "bottom, middle column");
    // `Mth.clamp(..., 0, maxSections - 1)`: the exact west edge is
    // column 2, the exact east edge column 0, never one past the grid.
    assert_eq!(slot(NORTH, NORTH, (0.0, 0.5, 0.0)), Some(5), "west edge clamps to column 2");
    assert_eq!(slot(NORTH, NORTH, (1.0, 1.0, 0.0)), Some(0), "east edge, top row");
}

#[test]
fn every_cell_centre_selects_its_own_slot_on_each_horizontal_face() {
    for row in 0..ROWS {
        for column in 0..COLUMNS {
            // Column/row coordinates of the cell centre in the grid's own frame
            // (`getSection`'s `relativeCoordinate`, row 0 at the top).
            let col_coord = (column as f64 + 0.5) / COLUMNS as f64;
            let row_coord = (row as f64 + 0.5) / ROWS as f64;
            // The clicked `y` that makes `1.0F - y` equal `row_coord`.
            let y = 1.0 - row_coord;
            let want = column + row * COLUMNS;

            // Each face maps the cursor so that the face's `(x, y)` lands on
            // `(col_coord, row_coord)`; see the per-face arms.
            let cases = [
                (NORTH, (1.0 - col_coord, y, 0.0)),
                (SOUTH, (col_coord, y, 1.0)),
                (WEST, (0.0, y, col_coord)),
                (EAST, (1.0, y, 1.0 - col_coord)),
            ];
            for (face, cursor) in cases {
                assert_eq!(slot(face, face, cursor), Some(want), "face {face}, row {row}, column {column}");
            }
        }
    }
}

#[test]
fn off_facing_and_vertical_clicks_select_nothing() {
    // A click on a face other than the block's facing.
    assert_eq!(slot(NORTH, SOUTH, (0.5, 0.5, 0.0)), None, "north face of a south-facing shelf");
    assert_eq!(slot(EAST, WEST, (1.0, 0.5, 0.5)), None, "east face of a west-facing shelf");
    // The vertical faces never select a slot.
    assert_eq!(slot(UP, UP, (0.5, 1.0, 0.5)), None, "top face");
    assert_eq!(slot(DOWN, DOWN, (0.5, 0.0, 0.5)), None, "bottom face");
}

// ---------------------------------------------------------------------------
// The block entity and the block-state update.
// ---------------------------------------------------------------------------

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn shelf(facing: &str) -> BlockState {
    named("minecraft:chiseled_bookshelf").with_property("facing", facing).unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn stack(name: &str) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count: 1, patch: Default::default() }
}

/// `setItem` then the `updateState` flush the host runs after it.
fn put(world: &mut World, pos: BlockPos, slot: usize, stack: ItemStack) {
    world.chiseled_bookshelf_mut(pos).expect("the block entity").set_item(slot, stack);
    flush(world, pos);
}

/// `removeItem` then the `updateState` flush.
fn take(world: &mut World, pos: BlockPos, slot: usize) -> ItemStack {
    let out = world.chiseled_bookshelf_mut(pos).expect("the block entity").remove_item(slot, 1);
    flush(world, pos);
    out
}

fn flush(world: &mut World, pos: BlockPos) {
    let state = world.block_state(pos);
    if let Some(new) = world.chiseled_bookshelf_mut(pos).expect("the block entity").flush_state(state) {
        world.set_block(pos, new);
    }
}

#[test]
fn the_block_entity_follows_the_block() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));
    assert!(srv.server.overworld().world.chiseled_bookshelf(pos).is_some(), "placing the shelf adds its block entity");
    set(&mut srv, pos, named("minecraft:air"));
    assert!(srv.server.overworld().world.chiseled_bookshelf(pos).is_none(), "breaking it removes the block entity");
}

#[test]
fn a_book_flags_its_slot_and_the_last_interacted_slot_follows() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));

    // `setItem` stores the book, `updateState` flags slot 2.
    let world = &mut srv.server.overworld_mut().world;
    put(world, pos, 2, stack("minecraft:book"));
    let st = state_at(&srv, pos);
    assert_eq!(st.property(SLOT[2]), Some("true"), "slot 2 is occupied");
    for s in [0, 1, 3, 4, 5] {
        assert_eq!(st.property(SLOT[s]), Some("false"), "slot {s} stays empty");
    }
    assert_eq!(srv.server.overworld().world.chiseled_bookshelf(pos).expect("BE").last_interacted_slot(), 2);

    // `removeItem` takes the whole book; the flag clears and the
    // last slot is still the one interacted with.
    let world = &mut srv.server.overworld_mut().world;
    let out = take(world, pos, 2);
    assert_eq!(out.item.name(), "minecraft:book", "the book comes back out");
    assert_eq!(state_at(&srv, pos).property(SLOT[2]), Some("false"), "slot 2 clears");
    assert_eq!(srv.server.overworld().world.chiseled_bookshelf(pos).expect("BE").last_interacted_slot(), 2);
}

#[test]
fn only_books_go_in_and_one_per_slot() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));

    // `acceptsItemType`: a stone is refused and leaves no trace.
    let world = &mut srv.server.overworld_mut().world;
    put(world, pos, 0, stack("minecraft:stone"));
    assert!(world.chiseled_bookshelf(pos).expect("BE").is_empty(), "stone is refused");
    assert_eq!(world.block_state(pos).property(SLOT[0]), Some("false"), "no slot flag for a refused stone");

    // One book per slot (`getMaxStackSize`): a filled slot refuses
    // a second book, the others still take one.
    put(world, pos, 1, stack("minecraft:book"));
    let be = world.chiseled_bookshelf(pos).expect("BE");
    assert!(!be.can_place_item(1, &stack("minecraft:book")), "a filled slot refuses another book");
    assert!(be.can_place_item(5, &stack("minecraft:book")), "an empty slot takes a book");
    assert_eq!(be.count(), 1);
}

#[test]
fn the_nbt_keeps_the_books_and_the_last_slot() {
    let state = shelf("north");
    let mut bs = ChiseledBookShelf::empty();
    assert_eq!(bs.last_interacted_slot(), -1, "no slot interacted with yet");
    bs.set_item(4, stack("minecraft:book"));
    let flushed = bs.flush_state(state).expect("a stored book requests an update");
    assert_eq!(flushed.property(SLOT[4]), Some("true"));

    let back = ChiseledBookShelf::from_nbt(&bs.to_nbt());
    assert_eq!(back.last_interacted_slot(), 4, "the last slot survives");
    assert_eq!(back.get_item(4).item.name(), "minecraft:book", "the book survives");
    assert_eq!(back.count(), 1);
}

#[test]
fn unloading_the_chunk_keeps_the_books_for_the_reload() {
    let mut srv = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));
    let world = &mut srv.server.overworld_mut().world;
    put(world, pos, 3, stack("minecraft:book"));

    // The chunk unload persists the BE and drops it; the load registers it
    // back from the stored compound (`unload_/register_chiseled_bookshelves_in_chunk`).
    let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
    world.unload_chiseled_bookshelves_in_chunk(chunk);
    assert!(world.chiseled_bookshelf(pos).is_none(), "the BE leaves with its chunk");
    world.register_chiseled_bookshelves_in_chunk(chunk);
    let be = world.chiseled_bookshelf(pos).expect("the BE is back");
    assert_eq!(be.get_item(3).item.name(), "minecraft:book", "the book is back in slot 3");
    assert_eq!(be.last_interacted_slot(), 3, "the last slot is back");
    assert_eq!(world.block_state(pos).property(SLOT[3]), Some("true"), "the block state still flags slot 3");
}

// ---------------------------------------------------------------------------
// The click path: a real client's `use_item_on` at a cell of the north face.
// ---------------------------------------------------------------------------

/// The north-face cursor of the centre of `slot` (the inverse of the grid math:
/// `NORTH` mirrors x, row 0 is the top).
fn north_cell(slot: i32) -> Vec3 {
    let row = slot / COLUMNS;
    let column = slot % COLUMNS;
    let col_coord = (column as f64 + 0.5) / COLUMNS as f64;
    let row_coord = (row as f64 + 0.5) / ROWS as f64;
    Vec3 { x: 1.0 - col_coord, y: 1.0 - row_coord, z: 0.0 }
}

fn boot_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

#[test]
fn a_book_in_the_clicked_cell_goes_in_and_the_flag_follows() {
    let (mut srv, mut c) = boot_player();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));
    srv.give(N, "book", 1);

    // Slot 4 is row 1, column 1: the centre cell of the bottom row.
    c.place_at(&mut srv, pos, NORTH, north_cell(4));
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, pos).property(SLOT[4]), Some("true"), "slot 4 flags");
    assert_eq!(srv.count_item(N, "book"), 0, "the book left the hand");
    let be = srv.server.overworld().world.chiseled_bookshelf(pos).expect("BE");
    assert_eq!(be.get_item(4).item.name(), "minecraft:book", "the shelf holds it in slot 4");
    assert_eq!(be.last_interacted_slot(), 4);
}

#[test]
fn a_book_on_a_filled_cell_gives_the_stored_book_back() {
    let (mut srv, mut c) = boot_player();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));
    srv.give(N, "book", 2);

    c.place_at(&mut srv, pos, NORTH, north_cell(0));
    c.sync(&mut srv, 2);
    assert_eq!(srv.count_item(N, "book"), 1, "one book left in the hand");

    // The cell is filled: `TRY_WITH_EMPTY_HAND` re-enters as `useWithoutItem`,
    // which takes the stored book out (`ChiseledBookShelfBlock`).
    c.place_at(&mut srv, pos, NORTH, north_cell(0));
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, pos).property(SLOT[0]), Some("false"), "slot 0 empties");
    assert_eq!(srv.count_item(N, "book"), 2, "the stored book comes back to the inventory");
}

#[test]
fn an_empty_hand_takes_the_book_back_out_of_its_cell() {
    let (mut srv, mut c) = boot_player();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));
    srv.give(N, "book", 1);
    c.place_at(&mut srv, pos, NORTH, north_cell(5));
    c.sync(&mut srv, 2);
    assert_eq!(srv.count_item(N, "book"), 0, "the hand is empty now");

    c.place_at(&mut srv, pos, NORTH, north_cell(5));
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, pos).property(SLOT[5]), Some("false"), "slot 5 empties");
    assert_eq!(srv.count_item(N, "book"), 1, "the book is back in the inventory");
    assert!(srv.server.overworld().world.chiseled_bookshelf(pos).expect("BE").is_empty(), "the shelf is empty again");
}

#[test]
fn a_stone_on_an_empty_cell_is_consumed_and_never_placed() {
    let (mut srv, mut c) = boot_player();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));
    srv.give(N, "stone", 1);

    // `useItemOn` refuses the stone (not `#bookshelf_books`) and the empty-hand
    // arm runs on the empty cell: `CONSUME` (`ChiseledBookShelfBlock`).
    c.place_at(&mut srv, pos, NORTH, north_cell(0));
    c.sync(&mut srv, 2);
    assert_eq!(srv.count_item(N, "stone"), 1, "the stone is not used up");
    assert!(srv.server.overworld().world.chiseled_bookshelf(pos).expect("BE").is_empty(), "nothing is stored");
    assert_eq!(state_at(&srv, pos).property(SLOT[0]), Some("false"), "no flag changes");
}

#[test]
fn breaking_the_shelf_spills_its_books() {
    let (mut srv, mut c) = boot_player();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, shelf("north"));
    srv.give(N, "book", 1);
    c.place_at(&mut srv, pos, NORTH, north_cell(1));
    c.sync(&mut srv, 2);

    // `BlockEntity.preRemoveSideEffects` → `Containers.dropContents`
    // (`BlockEntity`): the stored book comes out as an item.
    c.dig(&mut srv, pos, 1);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air");
    c.sync(&mut srv, 2);
    let books: Vec<_> = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:book" => Some(e.pos),
            _ => None,
        })
        .collect();
    assert_eq!(books.len(), 1, "exactly one book spills out");
}
