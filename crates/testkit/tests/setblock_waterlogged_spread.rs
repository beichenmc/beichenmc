//! A waterlogged block placed by `/setblock` starts its water: its neighbours fill with water.
//!
//! Vanilla: `SetBlockCommand` → `BlockInput.place` (`BlockInput`) runs
//! `Block.updateFromNeighbourShapes` on the state before `setBlock` (unless flag 16 is set; a non-strict
//! `setblock` has flags 2|256). That calls `updateShape` for every face on the placed state, and
//! `SlabBlock.updateShape` schedules the water tick when the slab is waterlogged (`SlabBlock`).
//! The water source then spreads to the air neighbours (`FlowingFluid.spreadToSides`). On the oracle the
//! west and north neighbours were water by tick 4, the east one by tick 6, and nothing was water at tick 2.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

const NEIGHBOURS: [(i32, i32, i32); 4] = [(1, 201, 0), (3, 201, 0), (2, 201, 1), (2, 201, -1)];

fn water_level(srv: &TestServer, x: i32, y: i32, z: i32) -> Option<&'static str> {
    let st = srv.server.overworld().world.block_state(BlockPos::new(x, y, z));
    if st.block().name() == "minecraft:water" { st.property("level") } else { None }
}

#[test]
fn setblock_waterlogged_slab_spreads_water_to_its_neighbours() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("fill -3 201 -3 5 206 3 minecraft:air");
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:stone_slab[type=bottom,waterlogged=true]");

    // Two ticks after the place, the water tick (5 overworld ticks) has not run yet.
    srv.tick_n(2);
    for (x, y, z) in NEIGHBOURS {
        assert_eq!(water_level(&srv, x, y, z), None, "no water yet at ({x},{y},{z}) at tick 2");
    }

    // Eight ticks after the place, every air neighbour holds the spread at level 1.
    srv.tick_n(6);
    for (x, y, z) in NEIGHBOURS {
        assert_eq!(water_level(&srv, x, y, z), Some("1"), "the waterlogged slab's water reached ({x},{y},{z}) at level 1");
    }
}
