//! Hopper, dispenser/dropper and crafter menus (item 4 of the 26.3 items
//! track). Regression guards on the beichen port; the vanilla comparison is
//! the finish line (rule 20). Anchors are the 26.3 tree:
//!   - `HopperMenu`: 5 hopper slots, then the player slots;
//!     `quickMoveStack` moves player → hopper slots `0..5`, and
//!     hopper → the player slots `5..`.
//!   - `DispenserMenu`: 9 slots in a 3x3; `quickMoveStack`
//!      moves player → grid `0..9` and grid → player `9..45`. The
//!     dispenser and the dropper share the `generic_3x3` menu.
//!   - `CrafterMenu`: grid slots 0-8, player slots 9-44, the
//!     result at 45 (`NonInteractiveResultSlot`). setSlotState /
//!     isSlotDisabled, quickMoveStack, slotsChanged.
//!   - `CrafterSlot`: `mayPlace` is `!isSlotDisabled && super`.
//!   - `NonInteractiveResultSlot`: `mayPickup` is false, so the
//!     crafter result cannot be taken.
//!   - `ServerGamePacketListenerImpl`: the slot-state packet
//!     goes through the block entity's `setSlotState`.

use beichen_server::gameplay::blocks;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::items_nbt;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::Slot;
use mc_protocol::packets::play_serverbound::ContainerSlotStateChanged;
use mc_protocol::Encode;

const N: &str = "BlockMenuBot";

/// `ServerboundContainerSlotStateChangedPacket`: `VarInt slotId | VarInt
/// containerId | bool newState`. The protocol crate only decodes it, so the
/// test encodes its own copy (slot and container ids here are one-byte
/// VarInts).
struct SlotStateChange {
    slot_id: i32,
    container_id: i32,
    new_state: bool,
}

impl Encode for SlotStateChange {
    fn encode(&self, out: &mut Vec<u8>) {
        var_int(self.slot_id, out);
        var_int(self.container_id, out);
        out.push(u8::from(self.new_state));
    }
}

fn var_int(mut v: i32, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7f) as u8;
        v = ((v as u32) >> 7) as i32;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn pos(x: i32) -> BlockPos {
    BlockPos::new(x, 201, 0)
}

fn setblock(srv: &mut TestServer, p: BlockPos, block: &str) {
    let out = srv.cmd(&format!("setblock {} {} {} {block}", p.x, p.y, p.z));
    assert!(!out.contains("Failed"), "setblock {block}: {out}");
}

/// The block entity is written through the world API, since `/setblock`
/// ignores block-entity NBT (`break_drops.rs` does the same).
fn put_be(srv: &mut TestServer, p: BlockPos, be: mc_nbt::Compound) {
    srv.server
        .level_mut(LevelId::OVERWORLD)
        .world
        .set_block_entity(p, be);
}

fn be(snbt: &str) -> mc_nbt::Compound {
    mc_nbt::snbt::parse_compound(snbt).expect("block entity nbt")
}

/// `Use` the block at `p` with an empty hand: `useWithoutItem` → menu, the
/// production dispatch the beacon test drives.
fn open_block(srv: &mut TestServer, c: &mut FakeClient, p: BlockPos, menu: &str, len: usize) {
    let eid = srv.eid(N);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        mc_protocol::BlockHitResult {
            pos: p,
            direction: 1,
            cursor: Vec3::new(0.5, 0.5, 0.5),
            inside: false,
            world_border_hit: false,
        },
        1,
        0,
    );
    c.until(&mut *srv, menu, 3000, |c| c.open_id != 0 && c.open_items.len() == len);
    let want = mc_data::registry::protocol_id("minecraft:menu", menu).expect("registered menu type");
    assert_eq!(c.open_type, want, "OpenScreen menu type for {menu}");
}

/// `give` the item after the menu is open: a stack in the held hotbar slot
/// would turn the next block click into a placement, not a menu open.
fn give_and_find(srv: &mut TestServer, c: &mut FakeClient, item: &str) -> i16 {
    let out = srv.cmd(&format!("give {N} minecraft:{item} 1"));
    assert!(!out.contains("Failed"), "give {item}: {out}");
    c.wait_inv_slot(srv, item)
}

/// Menu slot of container-0 flat `flat` when the menu has `start` own slots.
/// `addStandardInventorySlots` puts the main inventory (flats 9-35) before the
/// hotbar (flats 36-44) (`AbstractContainerMenu`).
fn menu_slot(start: i16, flat: i16) -> i16 {
    if flat >= 36 {
        start + 27 + (flat - 36)
    } else {
        start + (flat - 9)
    }
}

fn stack_of(slot: &Slot) -> Option<(String, i32)> {
    slot.0.as_ref().map(|s| (s.item.name().to_string(), s.count))
}

fn named(item: &str, count: i32) -> Option<(String, i32)> {
    Some((format!("minecraft:{item}"), count))
}

#[test]
fn hopper_menu_loads_block_contents_and_shift_click_fills_first_free_slot() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hopper = pos(2);
    setblock(&mut srv, hopper, "minecraft:hopper");
    put_be(
        &mut srv,
        hopper,
        be("{id:\"minecraft:hopper\",x:2,y:201,z:0,Items:[{Slot:0b,id:\"minecraft:apple\",count:3}]}"),
    );
    open_block(&mut srv, &mut c, hopper, "minecraft:hopper", 41);
    // `HopperMenu` has 5 slots; the stored apple fills slot 0.
    assert_eq!(stack_of(&c.open_items[0]), named("apple", 3), "block contents load into slot 0");

    let flat = give_and_find(&mut srv, &mut c, "stone");
    c.shift_click_open(&mut srv, menu_slot(5, flat));
    // `quickMoveStack` (`HopperMenu`) → `moveItemStackTo(stack, 0, 5,
    // false)`: the apple occupies slot 0, so the stone takes slot 1.
    assert_eq!(stack_of(&c.open_items[1]), named("stone", 1), "shift-click fills the first free hopper slot");

    c.close_menu(&mut srv);
    let stored = srv
        .server
        .overworld()
        .world
        .block_entity(hopper)
        .expect("hopper block entity");
    let items = items_nbt::items_from_be(stored, 5);
    assert_eq!(items[0].count, 3, "apple stays in slot 0 after close");
    assert_eq!(items[1].item.name().to_string(), "minecraft:stone", "close writes the stone back");
    assert_eq!(items[1].count, 1);
}

#[test]
fn dispenser_menu_is_generic_3x3_and_shift_click_fills_the_grid() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let dispenser = pos(4);
    setblock(&mut srv, dispenser, "minecraft:dispenser");
    open_block(&mut srv, &mut c, dispenser, "minecraft:generic_3x3", 45);

    let flat = give_and_find(&mut srv, &mut c, "stone");
    c.shift_click_open(&mut srv, menu_slot(9, flat));
    // `DispenserMenu`: player → `moveItemStackTo(stack, 0, 9, false)`.
    assert_eq!(stack_of(&c.open_items[0]), named("stone", 1), "shift-click fills grid slot 0");
}

#[test]
fn dropper_menu_shares_the_generic_3x3_layout() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let dropper = pos(2);
    setblock(&mut srv, dropper, "minecraft:dropper");
    // The dispenser and the dropper share `DispenserMenu`.
    open_block(&mut srv, &mut c, dropper, "minecraft:generic_3x3", 45);
}

#[test]
fn crafter_menu_has_grid_player_and_result_slots_and_refreshes_the_result() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let crafter = pos(3);
    setblock(&mut srv, crafter, "minecraft:crafter");
    put_be(&mut srv, crafter, be("{id:\"minecraft:crafter\",x:3,y:201,z:0}"));
    open_block(&mut srv, &mut c, crafter, "minecraft:crafter_3x3", 46);

    let flat = give_and_find(&mut srv, &mut c, "oak_log");
    c.shift_click_open(&mut srv, menu_slot(9, flat));
    // `CrafterMenu`: player → `moveItemStackTo(stack, 0, 9, false)`.
    assert_eq!(stack_of(&c.open_items[0]), named("oak_log", 1), "shift-click fills grid slot 0");
    //  slotsChanged refreshes the result: 1 log → 4 planks.
    assert_eq!(stack_of(&c.open_items[45]), named("oak_planks", 4), "result slot 45 shows the crafted planks");

    // `NonInteractiveResultSlot.mayPickup` is false: clicking the result takes nothing.
    c.click_open(&mut srv, 45);
    assert_eq!(stack_of(&c.open_items[45]), named("oak_planks", 4), "result is not takeable");
    assert_eq!(stack_of(&c.open_items[0]), named("oak_log", 1), "grid keeps the log");
}

#[test]
fn crafter_disabled_slot_rejects_placement_until_the_packet_enables_it() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let crafter = pos(3);
    setblock(&mut srv, crafter, "minecraft:crafter");
    let mut tag = be("{id:\"minecraft:crafter\",x:3,y:201,z:0}");
    items_nbt::set_crafter_disabled_slots(&mut tag, &[false, false, true, false, false, false, false, false, false]);
    put_be(&mut srv, crafter, tag);
    open_block(&mut srv, &mut c, crafter, "minecraft:crafter_3x3", 46);

    let flat = give_and_find(&mut srv, &mut c, "oak_log");
    c.click_open(&mut srv, menu_slot(9, flat));
    // `CrafterSlot`: the disabled slot 2 refuses the log.
    c.click_open(&mut srv, 2);
    assert_eq!(stack_of(&c.open_items[2]), None, "disabled slot refuses placement");

    // `ServerGamePacketListenerImpl`: enabling an empty grid slot
    // goes through `setSlotState`, which clears the disabled mask.
    c.send(
        ContainerSlotStateChanged::ID,
        &SlotStateChange {
            slot_id: 2,
            container_id: c.open_id,
            new_state: true,
        },
    );
    c.barrier(&mut srv);
    let stored = srv
        .server
        .overworld()
        .world
        .block_entity(crafter)
        .expect("crafter block entity");
    assert!(
        !items_nbt::crafter_disabled_slots(stored)[2],
        "enabling slot 2 clears its disabled bit"
    );

    c.click_open(&mut srv, 2);
    assert_eq!(stack_of(&c.open_items[2]), named("oak_log", 1), "enabled slot accepts the log");
}

/// `ServerPlayer.openMenu` closes the open menu before a hopper opens (`ServerPlayer`): the crafting
/// table's grid returns to the inventory rather than being dropped when the hopper's menu replaces it.
#[test]
fn a_hopper_opened_while_a_crafting_table_is_open_returns_its_grid() {
    let (mut srv, _c) = boot();
    setblock(&mut srv, pos(1), "minecraft:crafting_table");
    setblock(&mut srv, pos(3), "minecraft:hopper");
    let eid = srv.eid(N);
    assert!(blocks::try_open_block_menu_for_test(&mut srv.server, eid, pos(1)), "the crafting table opens");
    let logs = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("oak_log").expect("oak_log"),
        count: 2,
        patch: Default::default(),
    };
    srv.player_mut(N).open_menu.as_mut().expect("the table is open").locals[1] = Slot(Some(logs));
    assert!(blocks::try_open_block_menu_for_test(&mut srv.server, eid, pos(3)), "the hopper opens");
    let held: i32 = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .filter(|st| st.item.name() == "minecraft:oak_log")
        .map(|st| st.count)
        .sum();
    assert_eq!(held, 2, "the grid's logs return to the inventory before the hopper replaces the table");
}
