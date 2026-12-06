//! `PlaceOnWaterBlockItem.use` (`PlaceOnWaterBlockItem`) clips
//! SOURCE_ONLY, then runs `BlockItem.useOn` on the hit moved to the cell above
//! the water (`hitResult.withPosition`). That cell goes through the ordinary
//! `BlockPlaceContext` (`BlockPlaceContext`): it is replaced only when
//! it `canBeReplaced`. A solid block above the water is not replaced by the pad.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "PlaceWaterTarget";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

#[test]
fn a_pad_aimed_at_water_under_stone_leaves_the_stone_in_place() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:water");
    srv.cmd("setblock 2 202 0 minecraft:stone");
    srv.give(N, "lily_pad", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "lily_pad");
    c.sync(&mut srv, 2);
    // The ray from the eye (y 202.62) enters the water's west face at y ~ 201.78,
    // under the stone, so the clicked cell is the water at (2, 201, 0).
    c.look_at(&mut srv, Vec3::new(2.5, 201.5, 0.5));
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    assert_eq!(
        srv.block_name(BlockPos::new(2, 202, 0)),
        "minecraft:stone",
        "the cell above water is not replaceable, so the stone stays (BlockPlaceContext)"
    );
}
