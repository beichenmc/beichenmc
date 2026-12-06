//! `RailState.place` with `hasSignal` (`RailState`, `BaseRailBlock.updateDir`):
//! a plain rail with four rail neighbours is a crossing. Without a signal the corner order is
//! north-first (last match wins: south-east). A powered neighbour of the rail cell
//! (`level.hasNeighborSignal`) flips it to the south-first order (north-west).

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

/// Place the four neighbours, then the centre last (so its `onPlace` resolves the shape).
fn cross(srv: &mut TestServer) {
    for (x, z) in [(4, 5), (6, 5), (5, 4), (5, 6)] {
        srv.cmd(&format!("setblock {x} 201 {z} minecraft:rail"));
    }
    srv.cmd("setblock 5 201 5 minecraft:rail");
}

fn shape_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).property("shape").unwrap_or("").to_string()
}

#[test]
fn an_unpowered_crossing_rail_takes_the_north_first_order() {
    let mut srv = boot();
    cross(&mut srv);
    srv.tick_n(2);
    assert_eq!(shape_at(&srv, BlockPos::new(5, 201, 5)), "south_east", "no signal: the south-east corner wins");
}

#[test]
fn a_powered_neighbour_of_the_crossing_rail_flips_it_to_the_south_first_order() {
    let mut srv = boot();
    srv.cmd("setblock 5 202 5 minecraft:redstone_block");
    cross(&mut srv);
    srv.tick_n(2);
    assert_eq!(shape_at(&srv, BlockPos::new(5, 201, 5)), "north_west", "hasNeighborSignal selects the south-first order");
}
