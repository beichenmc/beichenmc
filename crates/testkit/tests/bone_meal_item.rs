//! `BoneMealItem` (`BoneMealItem`) —
//! `growCrop` drives the `BonemealableBlock` dispatch:
//! short_grass → tall_grass (`TallGrassBlock` →
//! `DoublePlantBlock.placeAt`), short_dry_grass → tall_dry_grass
//! (`ShortDryGrassBlock`), rooted_dirt → hanging roots below
//! (`RootedDirtBlock`); a non-target PASSes without consuming
//! (`BoneMealItem`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "BoneBot";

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
fn bone_meal_grows_the_ported_targets() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 200 0 minecraft:dirt");
    srv.cmd("setblock 1 201 0 minecraft:short_grass");
    srv.cmd("setblock 3 200 0 minecraft:dirt");
    srv.cmd("setblock 3 201 0 minecraft:short_dry_grass");
    // Rooted dirt with air below (its target gate is `below.isAir`).
    srv.cmd("setblock 5 202 0 minecraft:rooted_dirt");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    // `TallGrassBlock.performBonemeal` — lower + upper halves.
    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, BlockPos::new(1, 201, 0)), "minecraft:tall_grass");
    assert_eq!(name_at(&srv, BlockPos::new(1, 202, 0)), "minecraft:tall_grass");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "grown target consumes one");

    // `ShortDryGrassBlock.performBonemeal` — in place.
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, BlockPos::new(3, 201, 0)), "minecraft:tall_dry_grass");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 2);

    // `RootedDirtBlock.performBonemeal` — hanging roots below.
    c.place(&mut srv, BlockPos::new(5, 202, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, BlockPos::new(5, 201, 0)), "minecraft:hanging_roots");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 3);

    // A non-target (stone) PASSes: nothing grows, nothing consumed.
    c.place(&mut srv, BlockPos::new(7, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, BlockPos::new(7, 201, 0)), "minecraft:air");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 3, "PASS consumes nothing");
}

#[test]
fn sweet_berry_bush_bonemeal_needs_no_headroom() {
    // `SweetBerryBushBlock.isValidBonemealTarget`
    // (`SweetBerryBushBlock`, 26.2) is `AGE < 3` only: the
    // 26.1.2 `above().isAir() && level.isInsideBuildHeight(above())` clause
    // is gone, so a bush under a solid block still grows
    // (`performBonemeal`, `SweetBerryBushBlock`: AGE = min(3,
    // AGE+1)).
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 200 0 minecraft:dirt");
    srv.cmd("setblock 1 201 0 minecraft:sweet_berry_bush[age=0]");
    srv.cmd("setblock 1 202 0 minecraft:stone"); // headroom blocked
    srv.cmd("setblock 3 200 0 minecraft:dirt");
    srv.cmd("setblock 3 201 0 minecraft:sweet_berry_bush[age=3]");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);
    let grown = name_at(&srv, BlockPos::new(1, 201, 0));
    assert_eq!(grown, "minecraft:sweet_berry_bush");
    let age = srv
        .server
        .overworld()
        .world
        .block_state(BlockPos::new(1, 201, 0))
        .property("age")
        .unwrap_or("0")
        .to_string();
    assert_eq!(age, "1", "AGE grows by one even with the top blocked");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "grown target consumes one");

    // AGE 3 is not a valid target (`AGE < 3`): the click PASSes.
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "AGE 3 consumes nothing");
}
