//! `ComparatorBlock.getInputSignal` (`ComparatorBlock`): a comparator reads the analog
//! output of the block it faces (`hasAnalogOutputSignal` / `getAnalogOutputSignal`) and stores the
//! result as its `OutputSignal` (`ComparatorBlockEntity`).
//!
//! Layout: the platform floor is stone at y=200. A comparator at `(5,201,5)` faces west, so the
//! block it reads is `(4,201,5)`. `CakeBlock.getOutputSignal(bites)` = `2 * (7 - bites)`
//! (`CakeBlock`); a composter reads its LEVEL (`ComposterBlock`).

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

const COMPARATOR: BlockPos = BlockPos::new(5, 201, 5);
const READ: BlockPos = BlockPos::new(4, 201, 5);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    srv
}

/// The stored `OutputSignal` of the comparator (`ComparatorBlockEntity`).
fn output(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

#[test]
fn a_comparator_reads_a_cake_by_its_bites() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:cake[bites=0]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 14, "an uneaten cake reads 2 * (7 - 0) = 14 (CakeBlock)");

    srv.cmd("setblock 4 201 5 minecraft:cake[bites=5]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 4, "a cake with 5 bites reads 2 * (7 - 5) = 4");

    srv.cmd("setblock 4 201 5 minecraft:cake[bites=6]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 2, "a cake with 6 bites reads 2");
}

#[test]
fn a_comparator_reads_a_composters_level() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:composter[level=8]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 8, "a composter reads its LEVEL (ComposterBlock.getAnalogOutputSignal)");
    assert_eq!(srv.block_name(READ), "minecraft:composter", "the read target is the composter");
}

/// `AbstractContainerMenu.getRedstoneSignalFromContainer` reads the furnace's own items, which change on every
/// cook tick. The saved compound follows only at a save or a lit toggle, so a reading from it lags the cook.
#[test]
fn a_comparator_reads_a_smelting_furnaces_live_items() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:furnace[facing=north]");
    srv.cmd("item replace block 4 201 5 container.0 with minecraft:raw_iron 3");
    // The live furnace holds 64 raw iron now (a cook tick's view); the saved compound still says 3.
    srv.server.overworld_mut().world.furnace_mut(READ).expect("the furnace entry").items[0].count = 64;
    srv.cmd("setblock 5 201 5 minecraft:air");
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    // 64/64 in the input slot: (1.0 / 3) * 14 = 4.67 -> floor 4, plus 1 for a non-empty container = 5.
    assert_eq!(output(&srv), 5, "the comparator reads the live 64 raw iron (5), not the saved 3 (1)");
}
