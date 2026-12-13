//! Hopper endpoints and gates (`HopperBlockEntity`): a furnace input (`AbstractFurnaceBlockEntity.canPlaceItem`
//! and `WorldlyContainer` faces), a chest minecart (`getEntityContainer`, `HopperBlockEntity-…`), a
//! full block above the hopper (`suckInItems` `isBlocked`), a redstone-powered hopper (`HopperBlock.checkPoweredState`,
//! `HopperBlock`) and a paired chest (`ChestBlock.getContainer(…, true)`, the 54-slot container).
//!
//! Layout: the platform floor is stone at y=200. A hopper at `(4,202,5)` is fed from above by an item dropped
//! into its suck box (`Hopper.SUCK_AABB`), and feeds the cell below it at `(4,201,5)`.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

const HOPPER: BlockPos = BlockPos::new(4, 202, 5);
const BELOW: BlockPos = BlockPos::new(4, 201, 5);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 202 5 minecraft:hopper[facing=down,enabled=true]");
    srv
}

fn stone_item(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    entities::spawn_item_entity_exact(&mut srv.server, level, Vec3::new(x, y, z), Vec3::ZERO, stack).expect("item")
}

fn items_in(srv: &TestServer, pos: BlockPos, size: usize) -> Vec<mc_protocol::item::ItemStack> {
    let Some(be) = srv.server.overworld().world.block_entity(pos) else { return Vec::new() };
    beichen_world::items_nbt::items_from_be(be, size)
}

fn count_in(srv: &TestServer, pos: BlockPos, size: usize) -> i32 {
    items_in(srv, pos, size).iter().filter(|s| !s.is_empty()).map(|s| s.count).sum()
}

/// Set/clear the generic `beichen:lock_transfers` byte on a block entity
/// (read-modify-write, preserving `Items`), as a guest would through the
/// world-nbt block-entity surface.
fn set_lock_transfers(srv: &mut TestServer, pos: BlockPos, on: bool) {
    let mut be = srv
        .server
        .overworld()
        .world
        .block_entity(pos)
        .cloned()
        .unwrap_or_default();
    if on {
        be.insert("beichen:lock_transfers", mc_nbt::Tag::Byte(1));
    } else {
        be.remove("beichen:lock_transfers");
    }
    srv.server.overworld_mut().world.set_block_entity(pos, be);
}

fn ground_stones(srv: &TestServer) -> usize {
    srv.item_entities().iter().filter(|(eid, _)| srv.item_entity_name(*eid).as_deref() == Some("minecraft:stone")).count()
}

#[test]
fn a_hopper_fills_the_furnace_input_it_faces() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:furnace[facing=north,lit=false]");
    srv.tick_n(2);
    stone_item(&mut srv, 4.5, 203.0, 5.5);
    srv.tick_until("the hopper moves the stone into the furnace", 80, |s| {
        s.overworld().world.furnace(BELOW).is_some_and(|f| !f.items[0].is_empty())
    });
    let f = srv.server.overworld().world.furnace(BELOW).expect("furnace");
    assert_eq!(f.items[0].count, 1, "one stone in the input slot (AbstractFurnaceBlockEntity.canPlaceItem: slot 0 takes anything)");
    assert_eq!(ground_stones(&srv), 0, "the stone left the ground");
}

/// `suckInItems` skips a hopper whose top is a full collision block (`isBlocked`). The item
/// sits high in the stone's cell: inside the suck box (`Hopper.SUCK_AABB` reaches y+2) and
/// clear of the hopper's own cell (an item overlapping it would be taken by `entityInside`,
/// `HopperBlockEntity`, which has no such check). `NoGravity` keeps it there:
/// vanilla's `moveTowardsClosestSpace` would push it up, away from the hopper, and the port
/// has no push-out, so a falling item would reach the hopper cell instead.
#[test]
fn a_hopper_does_not_take_from_a_full_block_above_it() {
    let mut srv = boot();
    srv.cmd("setblock 4 203 5 minecraft:stone");
    srv.tick_n(2);
    let eid = stone_item(&mut srv, 4.5, 203.8, 5.5);
    let level = srv.server.overworld().id;
    srv.server.level_mut(level).entities.get_mut(eid).expect("item").no_gravity = true;
    srv.tick_n(30);
    assert_eq!(ground_stones(&srv), 1, "the stone stays: suckInItems is blocked by a full collision block above (isBlocked)");
    assert_eq!(count_in(&srv, BELOW, 27), 0, "nothing ejected into the cell below");
}

#[test]
fn a_powered_hopper_neither_takes_nor_gives() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd("setblock 3 202 5 minecraft:redstone_block");
    srv.tick_n(4);
    assert_eq!(srv.block_name(HOPPER), "minecraft:hopper");
    assert_eq!(
        srv.server.overworld().world.block_state(HOPPER).property("enabled"),
        Some("false"),
        "a neighbour signal disables the hopper (HopperBlock.checkPoweredState)"
    );
    stone_item(&mut srv, 4.5, 203.0, 5.5);
    srv.tick_n(30);
    assert_eq!(count_in(&srv, BELOW, 27), 0, "a disabled hopper moves nothing");
    assert_eq!(ground_stones(&srv), 1, "and takes nothing either");

    srv.cmd("setblock 3 202 5 minecraft:air");
    srv.tick_until("the hopper runs again", 40, |s| {
        s.overworld().world.block_state(HOPPER).property("enabled") == Some("true")
    });
    srv.tick_until("the stone reaches the chest", 80, |s| {
        s.overworld()
            .world
            .block_entity(BELOW)
            .map(|be| beichen_world::items_nbt::items_from_be(be, 27).iter().any(|i| !i.is_empty()))
            .unwrap_or(false)
    });
    assert_eq!(count_in(&srv, BELOW, 27), 1);
}

#[test]
fn a_hopper_fills_a_chest_minecart_on_its_cell() {
    let mut srv = boot();
    srv.cmd("summon minecraft:chest_minecart 4.5 201.0 5.5");
    srv.tick_n(4);
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::Minecart(c) if matches!(c.kind, beichen_player::entity::vehicle::MinecartKind::Chest)))
        .map(|e| e.eid)
        .expect("the chest minecart");
    srv.server.overworld_mut().entities.get_mut(cart).map(|e| e.pos = Vec3::new(4.5, 201.5, 5.5));
    stone_item(&mut srv, 4.5, 203.0, 5.5);
    srv.tick_until("the minecart holds the stone", 80, |s| {
        s.overworld().entities.get(cart).is_some_and(|e| match &e.data {
            EntData::Minecart(c) => c.items.iter().any(|i| !i.is_empty()),
            _ => false,
        })
    });
    let n: i32 = match &srv.server.overworld().entities.get(cart).expect("cart").data {
        EntData::Minecart(c) => c.items.iter().filter(|i| !i.is_empty()).map(|i| i.count).sum(),
        _ => 0,
    };
    assert_eq!(n, 1, "one stone went into the minecart (getEntityContainer)");
}

#[test]
fn a_hopper_fills_the_far_half_of_a_paired_chest() {
    let mut srv = boot();
    // A left/right pair; the hopper feeds the cell at (4,201,5). Fill that half's 27 slots first, then the
    // next item must go to the other half (the combined container's slots 27..54).
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=left,waterlogged=false]");
    srv.cmd("setblock 5 201 5 minecraft:chest[facing=north,type=right,waterlogged=false]");
    srv.tick_n(2);
    for slot in 0..27 {
        srv.cmd(&format!("item replace block 4 201 5 container.{slot} with minecraft:stone 64"));
    }
    srv.tick_n(2);
    assert_eq!(count_in(&srv, BELOW, 27), 27 * 64, "the first half is full");
    stone_item(&mut srv, 4.5, 203.0, 5.5);
    srv.tick_until("the stone reaches the second half", 80, |s| {
        s.overworld()
            .world
            .block_entity(BlockPos::new(5, 201, 5))
            .map(|be| beichen_world::items_nbt::items_from_be(be, 27).iter().any(|i| !i.is_empty()))
            .unwrap_or(false)
    });
    assert_eq!(count_in(&srv, BlockPos::new(5, 201, 5), 27), 1, "the item went to the paired half");
}

/// A chest carrying `beichen:lock_transfers=1` refuses a hopper's push:
/// the stone stays in the hopper. Clearing the byte resumes vanilla
/// transfer on the next cycles (unrelated hoppers untouched throughout).
#[test]
fn a_locked_chest_refuses_a_hopper_push_until_unlocked() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.tick_n(2);
    set_lock_transfers(&mut srv, BELOW, true);
    stone_item(&mut srv, 4.5, 203.0, 5.5);
    srv.tick_n(40);
    assert_eq!(
        count_in(&srv, BELOW, 27),
        0,
        "the locked chest took nothing from the hopper"
    );
    assert_eq!(
        count_in(&srv, HOPPER, 5),
        1,
        "the stone stays in the hopper, not lost"
    );
    set_lock_transfers(&mut srv, BELOW, false);
    srv.tick_until("the unlocked chest takes the stone", 80, |s| {
        items_in_be(s, BELOW, 27) == 1
    });
}

/// The same lock refuses the pull direction: a hopper under a locked chest
/// takes nothing from it until the byte is cleared.
#[test]
fn a_locked_chest_refuses_a_hopper_pull_until_unlocked() {
    let mut srv = boot();
    let above = BlockPos::new(4, 203, 5);
    srv.cmd("setblock 4 203 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd("item replace block 4 203 5 container.0 with minecraft:stone 1");
    // Lock before any tick: the hopper below is already live (boot) and
    // would pull the stone out during a setup tick.
    set_lock_transfers(&mut srv, above, true);
    assert_eq!(
        count_in(&srv, above, 27),
        1,
        "setup: the stone is in the chest"
    );
    srv.tick_n(40);
    assert_eq!(
        count_in(&srv, above, 27),
        1,
        "the locked chest kept its stone"
    );
    assert_eq!(
        count_in(&srv, HOPPER, 5),
        0,
        "the hopper below took nothing"
    );
    set_lock_transfers(&mut srv, above, false);
    srv.tick_until("the unlocked chest gives up its stone", 80, |s| {
        items_in_be(s, HOPPER, 5) == 1
    });
    assert_eq!(count_in(&srv, above, 27), 0, "the stone moved exactly once");
}

/// A paired chest is one container: locking only the far half refuses a
/// push into the near half too, until that half is unlocked.
#[test]
fn a_double_chest_locked_on_one_half_refuses_a_hopper_push() {
    let mut srv = boot();
    let partner = BlockPos::new(5, 201, 5);
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=left,waterlogged=false]");
    srv.cmd("setblock 5 201 5 minecraft:chest[facing=north,type=right,waterlogged=false]");
    srv.tick_n(2);
    set_lock_transfers(&mut srv, partner, true);
    stone_item(&mut srv, 4.5, 203.0, 5.5);
    srv.tick_n(40);
    assert_eq!(
        count_in(&srv, BELOW, 27) + count_in(&srv, partner, 27),
        0,
        "neither half of the locked double chest took the stone"
    );
    assert_eq!(
        count_in(&srv, HOPPER, 5),
        1,
        "the stone stays in the hopper"
    );
    set_lock_transfers(&mut srv, partner, false);
    srv.tick_until("the unlocked double chest takes the stone", 80, |s| {
        items_in_be(s, BELOW, 27) + items_in_be(s, partner, 27) == 1
    });
}

/// Drop one `name` item into the hopper's suck box.
fn item_drop(srv: &mut TestServer, name: &str, x: f64, y: f64, z: f64) -> i32 {
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name(name).expect("item"),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    entities::spawn_item_entity_exact(&mut srv.server, level, Vec3::new(x, y, z), Vec3::ZERO, stack).expect("item")
}

/// Item count in a plain block-entity container (`items_from_be`).
fn items_in_be(s: &beichen_server::server::Server, pos: BlockPos, size: usize) -> i32 {
    s.overworld()
        .world
        .block_entity(pos)
        .map(|be| beichen_world::items_nbt::items_from_be(be, size).iter().filter(|i| !i.is_empty()).map(|i| i.count).sum())
        .unwrap_or(0)
}

/// Stone item entities on the overworld.
fn stones_on(s: &beichen_server::server::Server) -> usize {
    s.overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:stone"))
        .count()
}

#[test]
fn a_hopper_fills_a_crafter_slot() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:crafter[crafting=false,orientation=north_up,triggered=false]");
    srv.tick_n(2);
    item_drop(&mut srv, "minecraft:stone", 4.5, 203.0, 5.5);
    srv.tick_until("the crafter holds the stone", 80, |s| items_in_be(s, BELOW, 9) == 1);
    assert_eq!(stones_on(&srv.server), 0, "the stone left the ground");
}

#[test]
fn a_hopper_puts_a_book_into_an_empty_chiseled_bookshelf_slot() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:chiseled_bookshelf[facing=north,slot_0_occupied=false,slot_1_occupied=false,slot_2_occupied=false,slot_3_occupied=false,slot_4_occupied=false,slot_5_occupied=false]");
    srv.tick_n(2);
    item_drop(&mut srv, "minecraft:book", 4.5, 203.0, 5.5);
    srv.tick_until("the shelf holds the book", 80, |s| {
        s.overworld().world.chiseled_bookshelf(BELOW).is_some_and(|b| b.slot_items().iter().any(|i| !i.is_empty()))
    });
    let books = srv
        .server
        .overworld()
        .world
        .chiseled_bookshelf(BELOW)
        .map(|b| b.slot_items().iter().filter(|i| !i.is_empty()).count())
        .unwrap_or(0);
    assert_eq!(books, 1, "one book in one slot (ChiseledBookShelfBlockEntity.setItem, acceptsItemType)");
    assert_eq!(stones_on(&srv.server), 0);
}

#[test]
fn a_hopper_puts_a_record_into_an_empty_jukebox() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:jukebox[has_record=false]");
    srv.tick_n(2);
    item_drop(&mut srv, "minecraft:music_disc_13", 4.5, 203.0, 5.5);
    srv.tick_until("the jukebox holds the record", 80, |s| {
        s.overworld().world.jukebox(BELOW).is_some_and(|j| !j.item.is_empty())
    });
    assert_eq!(
        srv.server.overworld().world.block_state(BELOW).property("has_record"),
        Some("true"),
        "JukeboxBlockEntity.setTheItem sets HAS_RECORD"
    );
}

#[test]
fn a_hopper_does_not_put_a_stone_into_a_jukebox() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:jukebox[has_record=false]");
    srv.tick_n(2);
    item_drop(&mut srv, "minecraft:stone", 4.5, 203.0, 5.5);
    srv.tick_n(40);
    assert!(srv.server.overworld().world.jukebox(BELOW).is_none_or(|j| j.item.is_empty()), "JukeboxBlockEntity.canPlaceItem needs JUKEBOX_PLAYABLE");
    assert_eq!(stones_on(&srv.server), 0, "the hopper sucks the stone into its own five slots");
    assert_eq!(items_in_be(&srv.server, HOPPER, 5), 1, "and keeps it: the jukebox refused it");
}

fn composter_level(s: &beichen_server::server::Server, pos: BlockPos) -> i32 {
    s.overworld().world.block_state(pos).property("level").and_then(|v| v.parse().ok()).unwrap_or(-1)
}

#[test]
fn a_hopper_takes_bone_meal_from_a_full_composter_and_empties_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The composter at (4,202,5) is full (level 8); a hopper below it at (4,201,5) faces down, so it sucks the
    // composter's DOWN face (`ComposterBlock.OutputContainer.canTakeItemThroughFace`).
    srv.cmd("setblock 4 202 5 minecraft:composter[level=8]");
    srv.cmd("setblock 4 201 5 minecraft:hopper[facing=down,enabled=true]");
    srv.tick_until("the hopper holds the bone meal", 80, |s| {
        s.overworld()
            .world
            .block_entity(BlockPos::new(4, 201, 5))
            .map(|be| beichen_world::items_nbt::items_from_be(be, 5).iter().any(|i| i.item.name() == "minecraft:bone_meal"))
            .unwrap_or(false)
    });
    assert_eq!(composter_level(&srv.server, BlockPos::new(4, 202, 5)), 0, "emptied to level 0 (ComposterBlock.empty)");
}

#[test]
fn a_hopper_does_not_put_a_stone_into_a_composter() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:composter[level=0]");
    srv.tick_n(2);
    item_drop(&mut srv, "minecraft:stone", 4.5, 203.0, 5.5);
    srv.tick_n(40);
    assert_eq!(composter_level(&srv.server, BELOW), 0, "a stone is not compostable (InputContainer.canPlaceItemThroughFace)");
    assert_eq!(items_in_be(&srv.server, HOPPER, 5), 1, "the hopper keeps the stone");
}

#[test]
fn a_hopper_composts_wheat_seeds_into_an_empty_composter() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:composter[level=0]");
    srv.tick_n(2);
    for _ in 0..12 {
        item_drop(&mut srv, "minecraft:wheat_seeds", 4.5, 203.0, 5.5);
        srv.tick_n(12);
    }
    assert!(composter_level(&srv.server, BELOW) > 0, "compostable seeds add layers through addLayer (ComposterBlock)");
}
