//! A chest is the block entity's own container in vanilla (`ChestMenu` slots are `Slot(container)`), so a stack a player
//! moves into an OPEN chest is in the block entity at once, and a hopper below the chest takes it on its next pull
//! (`HopperBlockEntity.suckInItems` / `getContainerAt`, `HopperBlockEntity-`). The port keeps a menu copy and writes it
//! back per click (`containers::flush_chest`); this test pins that the write-back reaches the block entity mid-session, while the
//! window is still open, so the hopper below pulls the item from the chest, not from the menu.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "HopperChestBot";
const CHEST: BlockPos = BlockPos::new(3, 201, 3);
const HOPPER: BlockPos = BlockPos::new(3, 200, 3);

/// Items of `item` the block entity at `pos` holds, across its first `size` slots.
fn count_in_be(server: &beichen_server::server::Server, pos: BlockPos, item: &str, size: usize) -> i32 {
    let Some(be) = server.overworld().world.block_entity(pos) else { return 0 };
    beichen_world::items_nbt::items_from_be(be, size)
        .iter()
        .filter(|s| !s.is_empty() && s.item.name() == item)
        .map(|s| s.count)
        .sum()
}

#[test]
fn a_hopper_takes_an_item_stored_into_an_open_chest_mid_session() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 3 201 3 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd("setblock 3 200 3 minecraft:hopper[facing=down,enabled=true]");
    srv.tick_n(2);
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 3.5, 201.0, 1.5);
    srv.give(N, "iron_ingot", 1);
    c.sync(&mut srv, 4);

    // Open the chest with an empty hand (the chest opens unconditionally, `ChestBlock`).
    c.place(&mut srv, CHEST, 1);
    c.until(&mut srv, "the chest window", 200, |c| c.open_id != 0 && c.open_items.len() == 63);

    // Move the iron from the player's inventory into the chest's first slot while the window stays open.
    let iron_slot = (27..c.open_items.len())
        .find(|&i| c.open_slot_name(i) == Some("minecraft:iron_ingot"))
        .expect("the iron ingot is in the open window") as i16;
    c.click_open(&mut srv, iron_slot);
    c.click_open(&mut srv, 0);

    // The hopper below the open chest takes the item on its pull: the item is in the hopper's block entity, and not
    // in the chest any more. Without the per-click write-back the chest's block entity never holds the item, so the hopper
    // pulls nothing and this waits out its bound.
    srv.tick_until("the hopper pulls the stored iron", 100, |s| {
        count_in_be(s, HOPPER, "minecraft:iron_ingot", 5) == 1
    });
    assert_eq!(count_in_be(&srv.server, CHEST, "minecraft:iron_ingot", 27), 0, "the chest gave the iron to the hopper");
    assert_eq!(count_in_be(&srv.server, HOPPER, "minecraft:iron_ingot", 5), 1, "the hopper holds the stored iron");
}

/// The iron a chest and a hopper hold together. A duplicating write-back would make this exceed the amount seeded.
fn iron_in_chest_and_hopper(server: &beichen_server::server::Server) -> i32 {
    count_in_be(server, CHEST, "minecraft:iron_ingot", 27) + count_in_be(server, HOPPER, "minecraft:iron_ingot", 5)
}

/// The regression for the chest write-back duplication (4784c77c): the chest's block entity held 4 iron and the player opens it.
/// A hopper below pulls one iron mid-session, so the block entity holds 3 and the hopper 1. The player then clicks. Before the
/// fix the click flushed the menu's stale copy (still 4 iron) over the block entity, and the total became 5: the item a hopper
/// pulled was duplicated. The click now reconciles the menu from the block entity first, so the total stays 4.
#[test]
fn a_click_after_a_hopper_pull_conserves_the_chest_contents() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 3 201 3 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.tick_n(2);
    srv.server.overworld_mut().world.set_block_entity(
        CHEST,
        mc_nbt::snbt::parse_compound(
            "{id:\"minecraft:chest\",x:3,y:201,z:3,Items:[{Slot:0b,id:\"minecraft:iron_ingot\",count:4}]}",
        )
        .expect("chest block entity nbt"),
    );
    // No hopper yet: one placed now would empty the chest before the window opens (its pull runs every 8 ticks).
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 3.5, 201.0, 1.5);
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 4);

    c.place(&mut srv, CHEST, 1);
    c.until(&mut srv, "the chest window", 200, |c| c.open_id != 0 && c.open_items.len() == 63);
    assert_eq!(iron_in_chest_and_hopper(&srv.server), 4, "seeded: 4 iron in the chest");

    // The hopper goes under the open chest and pulls one iron while the window stays open. The menu's copy still holds 4.
    srv.cmd("setblock 3 200 3 minecraft:hopper[facing=down,enabled=true]");
    srv.tick_until("the hopper pulls one iron", 200, |s| count_in_be(s, HOPPER, "minecraft:iron_ingot", 5) >= 1);

    // A real move: pick the stone up from the player's inventory and put it in the chest. The click runs the click engine and the
    // chest write-back, so a stale write-back would show up in the iron total.
    let stone_slot = (27..c.open_items.len())
        .find(|&i| c.open_slot_name(i) == Some("minecraft:stone"))
        .expect("the stone is in the open window") as i16;
    c.click_open(&mut srv, stone_slot);
    c.click_open(&mut srv, 1);
    srv.tick_until("the stone reaches the chest or the hopper", 100, |s| {
        count_in_be(s, CHEST, "minecraft:stone", 27) + count_in_be(s, HOPPER, "minecraft:stone", 5) == 1
    });
    assert_eq!(
        iron_in_chest_and_hopper(&srv.server),
        4,
        "the click must not put the pulled iron back into the chest"
    );
}
