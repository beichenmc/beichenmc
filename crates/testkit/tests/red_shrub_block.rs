//! `RED_SHRUB` (`Blocks`) is a `BushBlock`: bonemeal is valid
//! while `BonemealableBlock.hasSpreadableNeighbourPos` holds
//! (`BushBlock`), and `performBonemeal` places one copy of the
//! block on a spreadable neighbour (`BushBlock`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "ShrubBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

#[test]
fn red_shrub_bonemeal_spreads_one_copy_to_a_spreadable_neighbour() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 0 200 0 minecraft:dirt");
    srv.cmd("setblock 1 200 0 minecraft:dirt");
    srv.cmd("setblock 2 200 0 minecraft:dirt");
    srv.cmd("setblock 1 201 0 minecraft:red_shrub");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);

    // The spread lands on one of the two open neighbours with dirt beneath.
    let spread = [0, 2]
        .iter()
        .filter(|&&x| name_at(&srv, BlockPos::new(x, 201, 0)) == "minecraft:red_shrub")
        .count();
    assert_eq!(spread, 1, "exactly one copy spreads to a spreadable neighbour");
    assert_eq!(name_at(&srv, BlockPos::new(1, 201, 0)), "minecraft:red_shrub", "the original stays");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "a successful grow consumes one");
}
