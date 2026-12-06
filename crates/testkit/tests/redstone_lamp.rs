//! `RedstoneLampBlock` (26.3): a lamp lights while a neighbour powers it.
//! - `neighborChanged`: an unlit lamp lights at once; a lit lamp schedules
//!   its turn-off four ticks later, unless the power returns first.
//! - `tick`: the scheduled turn-off clears LIT only while the lamp has no signal.
//!
//! The lamp sits at (0,201,0) on the block at (0,200,0). The power source is a
//! redstone block at (1,201,0).

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn lamp() -> BlockPos {
    BlockPos::new(0, 201, 0)
}

fn lit_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).property("lit").unwrap_or("?").to_string()
}

fn place_unpowered_lamp(srv: &mut TestServer) {
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:redstone_lamp");
    srv.tick_n(3);
    assert_eq!(lit_at(srv, lamp()), "false", "an unpowered lamp is dark");
}

#[test]
fn a_lamp_lights_at_once_and_goes_dark_four_ticks_after_the_power_leaves() {
    let mut srv = boot();
    place_unpowered_lamp(&mut srv);

    srv.cmd("setblock 1 201 0 minecraft:redstone_block");
    srv.tick_n(1);
    assert_eq!(lit_at(&srv, lamp()), "true", "a powered neighbour lights the lamp at once");

    srv.cmd("setblock 1 201 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(lit_at(&srv, lamp()), "true", "the turn-off waits four ticks");
    srv.tick_n(3);
    assert_eq!(lit_at(&srv, lamp()), "false", "the lamp is dark once the four ticks pass");
}

#[test]
fn a_lamp_repowered_before_its_turn_off_tick_stays_lit() {
    let mut srv = boot();
    place_unpowered_lamp(&mut srv);

    srv.cmd("setblock 1 201 0 minecraft:redstone_block");
    srv.tick_n(1);
    assert_eq!(lit_at(&srv, lamp()), "true", "a powered neighbour lights the lamp at once");

    srv.cmd("setblock 1 201 0 minecraft:air");
    srv.tick_n(1);
    srv.cmd("setblock 1 201 0 minecraft:redstone_block");
    srv.tick_n(6);
    assert_eq!(lit_at(&srv, lamp()), "true", "a scheduled turn-off that finds power does nothing");
}
