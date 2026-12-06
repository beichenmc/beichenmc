//! A water bucket on a waterlogged slab spreads into the neighbours.
//!
//! Vanilla: the bucket waterlogs the clicked slab (`LiquidBlockContainer.placeLiquid`, `BucketItem`),
//! and `SimpleWaterloggedBlock.placeLiquid` schedules the fluid tick with the fluid's delay
//! (`ScheduledTick` of the water, 5 ticks in the overworld). That tick is a water SOURCE, so it spreads
//! sideways: each horizontal neighbour that is air becomes `water[level=1]` (`FlowingFluid.spreadToSides`).
//! The neighbours must not have water before the delay, and must have it after.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "WlSpread";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

fn prop(srv: &TestServer, x: i32, y: i32, z: i32, key: &str) -> Option<&'static str> {
    srv.server.overworld().world.block_state(BlockPos::new(x, y, z)).property(key)
}

fn name(srv: &TestServer, x: i32, y: i32, z: i32) -> &'static str {
    srv.block_name(BlockPos::new(x, y, z))
}

/// The four horizontal neighbours of the slab at (2, 201, 0).
const NEIGHBOURS: [(i32, i32, i32); 4] = [(1, 201, 0), (3, 201, 0), (2, 201, 1), (2, 201, -1)];

#[test]
fn water_bucket_on_a_waterlogged_slab_spreads_to_the_neighbours_after_the_delay() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill -1 201 -2 5 204 2 minecraft:air");
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:stone_slab[type=bottom]");
    srv.cmd(&format!("tp {N} 0.5 201 0.5"));
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:water_bucket 1"));
    c.sync(&mut srv, 6);
    c.hold(&mut srv, "water_bucket");
    c.input(&mut srv, false, false);
    c.sync(&mut srv, 2);
    c.look_at(&mut srv, Vec3 { x: 2.5, y: 201.5, z: 0.5 });
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert_eq!(prop(&srv, 2, 201, 0, "waterlogged"), Some("true"), "the slab is waterlogged");

    // Right after the use nothing has spread: the water tick is scheduled, not run.
    for (x, y, z) in NEIGHBOURS {
        assert_ne!(name(&srv, x, y, z), "minecraft:water", "no water at ({x},{y},{z}) before the tick delay");
    }

    // Within the water tick delay (5 overworld ticks) the source has spread: each air neighbour is level 1.
    srv.tick_n(6);
    for (x, y, z) in NEIGHBOURS {
        assert_eq!(name(&srv, x, y, z), "minecraft:water", "water spread to ({x},{y},{z}) after the delay");
        assert_eq!(prop(&srv, x, y, z, "level"), Some("1"), "the spread water at ({x},{y},{z}) is level 1");
    }
}
