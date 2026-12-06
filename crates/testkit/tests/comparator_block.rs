//! `ComparatorBlock` (26.3): the on-use mode toggle and the scheduled output
//! update.
//! - `ComparatorBlock.useWithoutItem`: each use flips MODE between
//!   COMPARE and SUBTRACT and refreshes the output;
//! - `ComparatorBlock.getDelay`: a fixed 2 game ticks;
//! - `ComparatorBlock.checkTickOnNeighbor` / `tick`: a changed
//!   input schedules the output update, which `refreshOutputState` applies.
//!
//! The comparator faces west, so its input is the cell at x=4 and its side
//! inputs are the cells at z=±1 (`ComparatorBlock.getInputSignal`).

use beichen_testkit::TestServer;
use beichen_world::blocks::on_use_without_item;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

fn comparator() -> BlockPos {
    BlockPos::new(5, 201, 0)
}

fn input() -> BlockPos {
    BlockPos::new(4, 201, 0)
}

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn prop_at(srv: &TestServer, pos: BlockPos, key: &str) -> String {
    state_at(srv, pos).property(key).unwrap_or("?").to_string()
}

#[test]
fn use_toggles_compare_and_subtract() {
    let mut srv = boot();
    let level = srv.server.overworld().id;
    srv.cmd("setblock 5 200 0 minecraft:stone");
    srv.cmd("setblock 5 201 0 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);

    let mut seen = Vec::new();
    for _ in 0..3 {
        let st = state_at(&srv, comparator());
        seen.push(st.property("mode").unwrap_or("?").to_string());
        assert!(
            on_use_without_item(&mut srv.server.level_ctx(level), comparator(), st),
            "a comparator use succeeds (ComparatorBlock.useWithoutItem returns SUCCESS)"
        );
    }
    assert_eq!(seen, ["compare", "subtract", "compare"], "MODE flips COMPARE ↔ SUBTRACT");
}

#[test]
fn a_back_input_powers_the_output_after_the_fixed_delay() {
    let mut srv = boot();
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 5 200 0 minecraft:stone");
    srv.cmd("setblock 5 201 0 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);

    // Rising edge: the output update is scheduled 2 game ticks out
    // (`ComparatorBlock.getDelay`), so it is still off after one tick.
    srv.cmd("setblock 4 201 0 minecraft:redstone_block");
    srv.tick_n(1);
    assert_eq!(prop_at(&srv, comparator(), "powered"), "false", "not yet after 1 of the 2 ticks");
    srv.tick_n(3);
    assert_eq!(prop_at(&srv, comparator(), "powered"), "true", "powered once the delay runs");

    // Falling edge waits out the same delay.
    srv.cmd("setblock 4 201 0 minecraft:air");
    srv.tick_n(4);
    assert_eq!(prop_at(&srv, comparator(), "powered"), "false", "unpowered once the falling delay runs");
    assert_eq!(state_at(&srv, input()).block().name(), "minecraft:air");
}

/// A comparator placed beside a stacked comparator pulses the lower one's
/// neighbours (`DiodeBlock.updateNeighborsInFront`, `DiodeBlock`).
/// The upper comparator has no sturdy support, so `neighborChanged` removes it
/// (`DiodeBlock`). Oracle seed 158749113653 clears it in the same tick.
#[test]
fn placing_beside_a_stacked_comparator_clears_the_unsupported_one_above() {
    let mut srv = boot();
    srv.cmd("setblock 2 200 -2 minecraft:stone");
    srv.cmd("setblock 2 200 -1 minecraft:stone");
    srv.cmd("setblock 2 201 -2 minecraft:comparator[facing=south,mode=compare,powered=false]");
    srv.cmd("setblock 2 202 -2 minecraft:comparator[facing=south,mode=compare,powered=false]");
    srv.tick_n(2);
    srv.cmd("setblock 2 201 -1 minecraft:comparator[facing=south,mode=compare,powered=false]");
    srv.tick_n(2);
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 202, -2)).block().name(),
        "minecraft:air",
        "the comparator above loses its support and is removed"
    );
}
