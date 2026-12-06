//! A hopper fills a chest and the comparator that reads the chest updates with it
//! (`HopperBlockEntity.pushItemsTick` / `ejectItems`, then `container.setChanged()` →
//! `BlockEntity.setChanged` → `Level.updateNeighbourForOutputSignal`, `BlockEntity`).
//!
//! Layout: a hopper at `(4,202,5)` facing down feeds the chest at `(4,201,5)`. A comparator at
//! `(5,201,5)` faces west and reads the chest. An item dropped into the hopper's suck box
//! (`Hopper.SUCK_AABB`, the cell and two blocks up from its floor) is taken in, then ejected into the
//! chest after the 8-tick cooldown (`HopperBlockEntity`). Nothing else touches the comparator
//! or the chest's block state, so only the setChanged pulse can move the comparator's output.

use beichen_server::gameplay::entities;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

const CHEST: BlockPos = BlockPos::new(4, 201, 5);
const COMPARATOR: BlockPos = BlockPos::new(5, 201, 5);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd("setblock 4 202 5 minecraft:hopper[facing=down,enabled=true]");
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    srv
}

fn output(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

/// Items in the chest's stored inventory.
fn chest_count(srv: &TestServer) -> i32 {
    let Some(be) = srv.server.overworld().world.block_entity(CHEST) else { return 0 };
    beichen_world::items_nbt::items_from_be(be, 27).iter().map(|s| if s.is_empty() { 0 } else { s.count }).sum()
}

#[test]
fn a_direct_item_write_into_a_hopper_does_not_pulse_its_comparator() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let comparator = BlockPos::new(5, 201, 5);
    srv.cmd("setblock 4 201 5 minecraft:hopper[facing=down,enabled=true]");
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    assert_eq!(output_at(&srv, comparator), 0);

    let out = srv.cmd("item replace block 4 201 5 container.0 with minecraft:stone 1");
    assert!(out.contains("Replaced"), "{out}");
    srv.tick_n(6);
    assert_eq!(
        output_at(&srv, comparator),
        0,
        "HopperBlockEntity.setItem never calls setChanged (HopperBlockEntity)"
    );

    // `blockDistribute` calls `container.setChanged()` itself (LootCommand), which a hopper
    // inherits from BlockEntity, so a `/loot insert` must still pulse.
    let out = srv.cmd("loot insert 4 201 5 mine 0 200 0");
    assert!(out.contains("Dropped"), "{out}");
    srv.tick_n(8);
    assert_eq!(output_at(&srv, comparator), 1, "blockDistribute's explicit setChanged still pulses");
}

fn output_at(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server.overworld().world.block_entity(pos).and_then(|t| t.get_int("OutputSignal")).unwrap_or(0)
}

#[test]
fn a_comparator_reads_a_chest_that_a_hopper_fills() {
    let mut srv = boot();
    assert_eq!(output(&srv), 0, "an empty chest reads 0");
    assert_eq!(chest_count(&srv), 0);

    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    entities::spawn_item_entity_exact(&mut srv.server, level, Vec3::new(4.5, 203.0, 5.5), Vec3::ZERO, stack)
        .expect("spawn item");

    srv.tick_until("the hopper moves the item into the chest", 80, |s| {
        s.overworld()
            .world
            .block_entity(CHEST)
            .map(|be| beichen_world::items_nbt::items_from_be(be, 27).iter().any(|i| !i.is_empty()))
            .unwrap_or(false)
    });
    assert_eq!(chest_count(&srv), 1, "one stone reached the chest");
    // The comparator re-evaluates on its own 2-tick delay (`ComparatorBlock.getDelay`).
    srv.tick_n(4);
    assert_eq!(output(&srv), 1, "the comparator reads the chest's fill: floor(1/64/27 * 14) + 1 = 1");
}
