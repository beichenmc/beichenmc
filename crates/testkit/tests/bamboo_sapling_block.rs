//! `BambooSaplingBlock` (`BambooSaplingBlock`) — random-tick growth
//! (`randomTick`: `nextInt(3) == 0`, air above, raw brightness ≥ 9 →
//! `growBamboo`, `BAMBOO` with `leaves = small` above), the
//! `BonemealableBlock` triple (`isValidBonemealTarget`,
//! `isBonemealSuccess` always true, `performBonemeal`), and
//! `updateShape`: air when the `supports_bamboo` support below is
//! gone, `BAMBOO.defaultBlockState()` merge when bamboo appears above.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "BamBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// Drive the `BlockState.randomTick` dispatch `n` times at `pos`.
fn random_tick_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    for _ in 0..n {
        let state = srv.server.overworld().world.block_state(pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

#[test]
fn bamboo_sapling_grows_merges_and_survives_per_vanilla() {
    let (mut srv, mut c) = boot();
    for (x, y, b) in [
        (2, 200, "grass_block"),
        (2, 201, "bamboo_sapling"),
        (4, 200, "grass_block"),
        (4, 201, "bamboo_sapling"),
        (6, 200, "grass_block"),
        (6, 201, "bamboo_sapling"),
        (6, 202, "stone"),
        (8, 200, "grass_block"),
        (8, 201, "bamboo_sapling"),
    ] {
        srv.cmd(&format!("setblock {x} {y} 0 minecraft:{b}"));
    }
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // Bonemeal on a free sapling: `growBamboo` writes `BAMBOO[leaves=small]`
    // above, and the sapling cell itself merges into
    // `BAMBOO.defaultBlockState()` through `updateShape`.
    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(2, 201, 0), 1);
    c.sync(&mut srv, 4);
    let top = state_at(&srv, BlockPos::new(2, 202, 0));
    assert_eq!(top.block().name(), "minecraft:bamboo", "growBamboo writes bamboo above");
    assert_eq!(top.property("leaves"), Some("small"), "BambooLeaves.SMALL");
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 201, 0)).block().name(),
        "minecraft:bamboo",
        "the sapling cell merges into default bamboo"
    );
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "target consumes one");

    // Bonemeal with a blocked cell above is not a target — PASS, no consume.
    c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(state_at(&srv, BlockPos::new(6, 202, 0)).block().name(), "minecraft:stone");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "non-target PASSes");

    // Random-tick growth (`randomTick`) — same end state as bonemeal.
    random_tick_n(&mut srv, BlockPos::new(4, 201, 0), 500);
    let top = state_at(&srv, BlockPos::new(4, 202, 0));
    assert_eq!(top.block().name(), "minecraft:bamboo", "random tick grows bamboo");
    assert_eq!(top.property("leaves"), Some("small"));
    assert_eq!(state_at(&srv, BlockPos::new(4, 201, 0)).block().name(), "minecraft:bamboo");

    // The `isEmptyBlock(pos.above())` gate: a covered sapling never grows.
    random_tick_n(&mut srv, BlockPos::new(6, 201, 0), 100);
    assert_eq!(
        state_at(&srv, BlockPos::new(6, 202, 0)).block().name(),
        "minecraft:stone",
        "no growth under a solid block"
    );

    // Losing the `supports_bamboo` support pops the sapling.
    srv.cmd("setblock 8 200 0 minecraft:air");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, BlockPos::new(8, 201, 0)).block().name(), "minecraft:air", "unsupported sapling pops");
}
