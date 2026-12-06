//! `ShelfBlockEntity` (`ShelfBlockEntity`,
//! 26.2) over `ListBackedContainer` (`.../entity/ListBackedContainer`):
//! - the block entity follows the wooden shelf block (`ShelfBlock.newBlockEntity`,
//!   `ShelfBlock`; `BlockTags.WOODEN_SHELVES`, `tags.json`);
//! - three slots, each accepting any stack and capped by its stack size
//!   (`ListBackedContainer` `canPlaceItem`/`setItemNoUpdate`, `ItemStack.limitSize`);
//! - `swapItemNoUpdate` (`ShelfBlockEntity`) and the no-update removal;
//! - NBT (`loadAdditional`/`saveAdditional`): slots by `Slot`, the
//!   `align_items_to_bottom` byte, out-of-range slots dropped;
//! - the chunk round trip (unload persists, load registers).

use beichen_testkit::TestServer;
use beichen_world::items_nbt::{empty_stack, stack_to_be};
use beichen_world::list_container::ListBackedContainer;
use beichen_world::shelf::{is_shelf, ShelfBlockEntity};
use beichen_world::World;
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::ItemStack;

const WOODEN_SHELVES: [&str; 12] = [
    "minecraft:acacia_shelf",
    "minecraft:bamboo_shelf",
    "minecraft:birch_shelf",
    "minecraft:cherry_shelf",
    "minecraft:crimson_shelf",
    "minecraft:dark_oak_shelf",
    "minecraft:jungle_shelf",
    "minecraft:mangrove_shelf",
    "minecraft:oak_shelf",
    "minecraft:pale_oak_shelf",
    "minecraft:spruce_shelf",
    "minecraft:warped_shelf",
];

const POS: BlockPos = BlockPos { x: 2, y: 201, z: 0 };

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count, patch: Default::default() }
}

fn world(srv: &mut TestServer) -> &mut World {
    &mut srv.server.overworld_mut().world
}

#[test]
fn the_block_entity_follows_every_wooden_shelf() {
    let mut srv = boot();
    for name in WOODEN_SHELVES {
        assert!(is_shelf(name), "{name} is a wooden shelf");
        set(&mut srv, POS, named(name));
        assert!(world(&mut srv).shelf_entity(POS).is_some(), "placing {name} adds its block entity");
        set(&mut srv, POS, named("minecraft:air"));
        assert!(world(&mut srv).shelf_entity(POS).is_none(), "breaking {name} removes it");
    }
    // Other blocks, including the chiseled and plain bookshelves, are not shelves.
    for name in ["minecraft:chiseled_bookshelf", "minecraft:bookshelf", "minecraft:oak_planks", "minecraft:shelf"] {
        assert!(!is_shelf(name), "{name} is not a wooden shelf");
    }
}

#[test]
fn three_slots_take_any_stack_capped_by_its_stack_size() {
    let mut srv = boot();
    set(&mut srv, POS, named("minecraft:oak_shelf"));
    let shelf = world(&mut srv).shelf_entity_mut(POS).expect("BE");
    assert_eq!(shelf.container_size(), 3, "three slots");
    assert!(shelf.is_empty() && shelf.count() == 0, "a fresh shelf is empty");

    shelf.set_item(0, stack("minecraft:stick", 16));
    shelf.set_item(2, stack("minecraft:egg", 16));
    assert_eq!(shelf.count(), 2, "two occupied slots");
    assert!(shelf.get_item(1).is_empty(), "the middle slot stays empty");

    // `setItemNoUpdate` limits to `min(container cap 99, stack cap)` (`ItemStack.limitSize`):
    // 80 sticks (stack cap 64) keep 64, 20 eggs (stack cap 16) keep 16.
    shelf.set_item_no_update(1, stack("minecraft:stick", 80));
    assert_eq!(shelf.get_item(1).count, 64, "a stick stack caps at 64");
    shelf.set_item_no_update(2, stack("minecraft:egg", 20));
    assert_eq!(shelf.get_item(2).count, 16, "an egg stack caps at 16");

    // `canPlaceItem`: a full slot refuses another stick, a part-filled one takes it,
    // and any item type is accepted (no `acceptsItemType` override).
    assert!(!shelf.can_place_item(1, &stack("minecraft:stick", 1)), "a full slot refuses more");
    assert!(shelf.can_place_item(0, &stack("minecraft:stick", 1)), "a part-filled slot takes more");
    // No `acceptsItemType` override (`ShelfBlockEntity` implements only `ListBackedContainer`):
    // an empty slot takes any item type.
    let empty = ShelfBlockEntity::empty();
    assert!(empty.can_place_item(1, &stack("minecraft:stone", 1)), "any item is accepted");
}

#[test]
fn swap_returns_the_old_stack_and_stores_the_new_one() {
    let mut srv = boot();
    set(&mut srv, POS, named("minecraft:oak_shelf"));
    let shelf = world(&mut srv).shelf_entity_mut(POS).expect("BE");
    shelf.set_item(1, stack("minecraft:apple", 5));

    // `swapItemNoUpdate` (`ShelfBlockEntity`): the apples come out, the sticks go in.
    let out = shelf.swap_item_no_update(1, stack("minecraft:stick", 3));
    assert_eq!((out.item.name(), out.count), ("minecraft:apple", 5), "the old stack comes back");
    assert_eq!((shelf.get_item(1).item.name(), shelf.get_item(1).count), ("minecraft:stick", 3));

    // Swapping in an empty stack empties the slot and returns the sticks.
    let out = shelf.swap_item_no_update(1, empty_stack());
    assert_eq!((out.item.name(), out.count), ("minecraft:stick", 3));
    assert!(shelf.get_item(1).is_empty(), "the slot is empty again");
}

#[test]
fn removal_without_update_takes_the_whole_stack() {
    let mut srv = boot();
    set(&mut srv, POS, named("minecraft:oak_shelf"));
    let shelf = world(&mut srv).shelf_entity_mut(POS).expect("BE");
    shelf.set_item_no_update(0, stack("minecraft:stick", 64));
    // `removeItemNoUpdate` takes up to the container cap of 99 (`ListBackedContainer`).
    let out = shelf.remove_item_no_update(0);
    assert_eq!(out.count, 64, "all 64 sticks come out");
    assert!(shelf.get_item(0).is_empty(), "the slot is empty");
    assert!(shelf.remove_item(0, 1).is_empty(), "an empty slot yields nothing");
}

#[test]
fn the_nbt_keeps_each_slot_and_the_alignment_flag() {
    let mut bs = ShelfBlockEntity::empty();
    bs.set_item(2, stack("minecraft:egg", 3));
    let saved = bs.to_nbt();
    assert!(saved.get_list("Items").is_some(), "the Items list is always written");
    let back = ShelfBlockEntity::from_nbt(&saved);
    assert_eq!(back.get_item(2).item.name(), "minecraft:egg", "slot 2 survives");
    assert_eq!(back.get_item(2).count, 3);
    assert!(back.get_item(0).is_empty() && back.get_item(1).is_empty(), "other slots stay empty");
    assert!(!back.align_items_to_bottom(), "the flag defaults to false");

    // `getBooleanOr("align_items_to_bottom", false)`: a set byte is true.
    let mut flagged = ShelfBlockEntity::empty().to_nbt();
    flagged.insert("align_items_to_bottom", Tag::Byte(1));
    assert!(ShelfBlockEntity::from_nbt(&flagged).align_items_to_bottom(), "the flag reads back");
    assert!(!ShelfBlockEntity::from_nbt(&Compound::new()).align_items_to_bottom(), "an absent flag is false");
}

#[test]
fn a_saved_slot_outside_the_shelf_is_dropped() {
    // `ContainerHelper.loadAllItems` keeps only the slots `isValidInContainer(size)` accepts.
    let mut tag = Compound::new();
    let items = vec![
        Tag::Compound(stack_to_be(5, &stack("minecraft:stick", 1))),
        Tag::Compound(stack_to_be(1, &stack("minecraft:apple", 4))),
    ];
    tag.insert("Items", Tag::List(List::from_vec(items)));
    let shelf = ShelfBlockEntity::from_nbt(&tag);
    assert!(shelf.get_item(0).is_empty() && shelf.get_item(2).is_empty(), "no stray slots");
    assert_eq!(shelf.get_item(1).item.name(), "minecraft:apple", "the in-range slot loads");
    assert_eq!(shelf.count(), 1, "the out-of-range stick is gone");
}

#[test]
fn unloading_the_chunk_keeps_the_items_for_the_reload() {
    let mut srv = boot();
    set(&mut srv, POS, named("minecraft:oak_shelf"));
    world(&mut srv).shelf_entity_mut(POS).expect("BE").set_item(1, stack("minecraft:apple", 4));

    // The unload persists the BE and drops it; the load registers it back from the stored
    // compound (`unload_/register_shelves_in_chunk`).
    let chunk = ChunkPos::new(POS.x >> 4, POS.z >> 4);
    let w = world(&mut srv);
    w.unload_shelves_in_chunk(chunk);
    assert!(w.shelf_entity(POS).is_none(), "the BE leaves with its chunk");
    w.register_shelves_in_chunk(chunk);
    let back = w.shelf_entity(POS).expect("the BE is back");
    assert_eq!((back.get_item(1).item.name(), back.get_item(1).count), ("minecraft:apple", 4), "the apples are back");
}
