//! `ObserverBlock` (26.3): the 2-tick pulse on a change of the observed face.
//! - `ObserverBlock.updateShape` / `startSignal`: the change arms a
//!   2-tick block tick;
//! - `ObserverBlock.tick`: turns `POWERED` on, then off again 2 ticks later;
//! - `ObserverBlock.updateNeighborsInFront`: the cell behind the observer
//!   hears the pulse (here a redstone wire, which picks up the output).
//!
//! The observer faces west: the observed cell is x=4, the cell behind it is x=6.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn observer() -> BlockPos {
    BlockPos::new(5, 201, 0)
}

fn watched() -> BlockPos {
    BlockPos::new(4, 201, 0)
}

fn behind() -> BlockPos {
    BlockPos::new(6, 201, 0)
}

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn prop_at(srv: &TestServer, pos: BlockPos, key: &str) -> String {
    srv.server.overworld().world.block_state(pos).property(key).unwrap_or("?").to_string()
}

fn place_observer(srv: &mut TestServer) {
    srv.cmd("setblock 5 200 0 minecraft:stone");
    srv.cmd("setblock 5 201 0 minecraft:observer[facing=west,powered=false]");
    // Placing the observer runs its FACING shape update (`BlockInput.place`, BlockInput), which arms the same
    // 2-tick pulse as a change (`ObserverBlock.updateShape`): on at +2, off at +4. Wait it out before the idle check.
    srv.tick_n(4);
    assert_eq!(prop_at(srv, observer(), "powered"), "false", "idle observer is unpowered");
}

#[test]
fn a_change_on_the_watched_face_pulses_powered_for_two_ticks() {
    let mut srv = boot();
    place_observer(&mut srv);

    // The watched cell changes: the shape update arms a 2-tick block tick.
    srv.cmd("setblock 4 201 0 minecraft:stone");
    srv.tick_n(1);
    assert_eq!(prop_at(&srv, observer(), "powered"), "false", "not yet: the tick is 2 ticks out");
    srv.tick_n(1);
    assert_eq!(prop_at(&srv, observer(), "powered"), "true", "powered on the second tick");
    srv.tick_n(2);
    assert_eq!(prop_at(&srv, observer(), "powered"), "false", "off again after the 2-tick pulse");
}

#[test]
fn the_pulse_reaches_the_cell_behind_the_observer() {
    let mut srv = boot();
    place_observer(&mut srv);
    srv.cmd("setblock 6 200 0 minecraft:stone");
    srv.cmd("setblock 6 201 0 minecraft:redstone_wire");
    srv.tick_n(2);
    assert_eq!(prop_at(&srv, behind(), "power"), "0", "no pulse yet");

    srv.cmd("setblock 4 201 0 minecraft:stone");
    srv.tick_n(2);
    assert_eq!(prop_at(&srv, observer(), "powered"), "true", "the observer pulsed");
    assert_ne!(
        prop_at(&srv, behind(), "power"),
        "0",
        "the cell behind hears the pulse (ObserverBlock.updateNeighborsInFront)"
    );
    assert_eq!(watched().x, 4, "the watched cell is the FACING side");
}
