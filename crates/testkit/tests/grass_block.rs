//! `GrassBlock` (`GrassBlock`) —
//! the `BonemealableBlock` triple: `isValidBonemealTarget` =
//! air above + `pos.above()` inside build height, `isBonemealSuccess` =
//! true, `performBonemeal` runs the 128-roll
//! `grass_bonemeal` growth: random-walk rolls from `pos.above()` that
//! grow `short_grass` in place on a 1/10 roll, and place the biome's
//! `getBoneMealFeatures` pick on 1/8 or the `grass_bonemeal` placed
//! feature (short_grass `simple_block`) otherwise.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "GrassBot";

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
fn grass_block_bonemeal_grows_grass_around() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill -1 200 -1 7 200 5 minecraft:grass_block");
    srv.cmd("fill -1 201 -1 7 215 5 minecraft:air");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 8);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    // `GrassBlock.performBonemeal` (`GrassBlock`) — 128 rolls
    // over the grass patch. The clicked target consumes one meal.
    c.place(&mut srv, BlockPos::new(3, 200, 1), 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "the target consumes one");

    // At least one roll landed vegetation over the patch — `short_grass`
    // from `grass_bonemeal`, the grown-up `tall_grass` of the 1/10
    // in-place roll, or one of the biome's bone-meal flowers
    // (`Util.getRandom(getBoneMealFeatures)`, `GrassBlock` —
    // `flower_plain` is dandelion/poppy/tulip/… noise-picked). The cells
    // above the patch were all air before the meal.
    let grown = (-1..=7).any(|x| {
        (-1..=5).any(|z| {
            (201..=202).any(|y| name_at(&srv, BlockPos::new(x, y, z)) != "minecraft:air")
        })
    });
    assert!(grown, "the bone meal grew vegetation on the patch");
}
