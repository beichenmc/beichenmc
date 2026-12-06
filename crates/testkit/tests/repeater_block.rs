//! `DiodeBlock` / `RepeaterBlock` (26.3): the on-use delay cycle and the
//! scheduled output toggle.
//! - `RepeaterBlock.useWithoutItem`: each use cycles DELAY 1 → 4 → 1;
//! - `RepeaterBlock.getDelay`: DELAY * 2 game ticks;
//! - `DiodeBlock.neighborChanged` / `checkTickOnNeighbor`: a
//!   changed input schedules the output toggle, which `DiodeBlock.tick`
//!   applies when the scheduled tick runs.
//!
//! The repeater faces west, so its input is the cell at x=4 and its output
//! runs east (`DiodeBlock.updateNeighborsInFront`).

use beichen_testkit::TestServer;
use beichen_world::blocks::on_use_without_item;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

fn repeater() -> BlockPos {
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
fn use_cycles_the_delay_one_to_four_and_wraps() {
    let mut srv = boot();
    let level = srv.server.overworld().id;
    srv.cmd("setblock 5 200 0 minecraft:stone");
    srv.cmd("setblock 5 201 0 minecraft:repeater[facing=west,delay=1,powered=false,locked=false]");
    srv.tick_n(2);

    let mut seen = Vec::new();
    for _ in 0..5 {
        let st = state_at(&srv, repeater());
        seen.push(st.property("delay").unwrap_or("?").to_string());
        assert!(
            on_use_without_item(&mut srv.server.level_ctx(level), repeater(), st),
            "a repeater use succeeds (RepeaterBlock.useWithoutItem returns SUCCESS)"
        );
    }
    assert_eq!(seen, ["1", "2", "3", "4", "1"], "DELAY cycles 1 → 4 → 1");
}

#[test]
fn an_input_change_reaches_the_output_after_delay_times_two_ticks() {
    let mut srv = boot();
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 5 200 0 minecraft:stone");
    srv.cmd("setblock 5 201 0 minecraft:repeater[facing=west,delay=2,powered=false,locked=false]");
    srv.tick_n(2);

    // Rising edge: delay 2 is 4 game ticks (`getDelay`).
    srv.cmd("setblock 4 201 0 minecraft:redstone_block");
    srv.tick_n(2);
    assert_eq!(prop_at(&srv, repeater(), "powered"), "false", "not yet after 2 of the 4 ticks");
    srv.tick_n(3);
    assert_eq!(prop_at(&srv, repeater(), "powered"), "true", "powered once the 4-tick delay runs");

    // Falling edge waits out the same delay.
    srv.cmd("setblock 4 201 0 minecraft:air");
    srv.tick_n(2);
    assert_eq!(prop_at(&srv, repeater(), "powered"), "true", "the output holds during the delay");
    srv.tick_n(3);
    assert_eq!(prop_at(&srv, repeater(), "powered"), "false", "unpowered once the falling delay runs");
    assert_eq!(state_at(&srv, input()).block().name(), "minecraft:air");
}
