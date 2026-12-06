//! Analog outputs read by a comparator at `(5,201,5)` facing west, for the crafter and the command block.
//! - `CrafterBlockEntity.getRedstoneSignal` (`CrafterBlockEntity`): the filled or disabled
//!   slots, counted.
//! - `CommandBlock.getAnalogOutputSignal` (`CommandBlock`): the last success count.
//! - `LecternBlock.getAnalogOutputSignal` (`LecternBlock`): nothing without a book.
//! - `CreakingHeartBlock.getAnalogOutputSignal` (`CreakingHeartBlock`): 0 when uprooted.

use beichen_server::gameplay::command_block;
use beichen_server::level::LevelId;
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

fn output(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

#[test]
fn a_crafter_reads_the_number_of_its_filled_slots() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:crafter[crafting=false,orientation=north_up,triggered=false]");
    srv.tick_n(2);
    assert_eq!(output(&srv), 0, "an empty crafter reads 0");
    srv.cmd("item replace block 4 201 5 container.0 with minecraft:stone 1");
    srv.cmd("item replace block 4 201 5 container.4 with minecraft:dirt 2");
    srv.tick_n(4);
    assert_eq!(output(&srv), 2, "two filled slots read 2 (CrafterBlockEntity)");
}

#[test]
fn a_command_block_reads_its_last_success_count() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:repeating_command_block[facing=north,conditional=false]");
    let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
    world.ensure_command_block(READ);
    if let Some(cb) = world.command_block_mut(READ) {
        cb.set_command("setblock 6 201 6 minecraft:stone".to_string());
    }
    command_block::set_auto(&mut srv.server, LevelId::OVERWORLD, READ, true);
    srv.tick_n(4);
    let success = srv.server.overworld().world.command_block(READ).map(|c| c.success_count).unwrap_or(-1);
    assert!(success > 0, "the setblock command succeeds");
    assert_eq!(output(&srv), success, "the comparator reads the success count (CommandBlock)");
}

#[test]
fn a_lectern_without_a_book_reads_nothing() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:lectern[facing=east,has_book=false,powered=false]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 0, "LecternBlock.getAnalogOutputSignal is 0 without a book (LecternBlock)");
}

#[test]
fn an_uprooted_creaking_heart_reads_nothing() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:creaking_heart[axis=y,creaking_heart_state=uprooted,natural=false]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 0, "CreakingHeartBlock.getAnalogOutputSignal is 0 when uprooted (CreakingHeartBlock)");
}
