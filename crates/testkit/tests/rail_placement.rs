//! `BaseRailBlock.getStateForPlacement` (`BaseRailBlock`) and
//! `RailState.place`'s `defaultShape` fallback (`RailState`): a rail placed
//! along the placer's horizontal direction keeps that shape when no neighbour claims it
//! (the port's fallback was a hard `north_south`).
//!
//! Layout: the platform floor is stone at y=200, so a rail placed on `(3,200,5)` lands at
//! `(3,201,5)`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "RailBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 5.5, 201.0, 5.5);
    (srv, c)
}

#[test]
fn a_rail_places_along_the_placer_horizontal_direction() {
    let (mut srv, mut c) = boot();
    srv.give(N, "rail", 2);
    c.hold(&mut srv, "rail");
    c.sync(&mut srv, 2);

    // Facing west: `Direction.fromYRot(90)` = WEST → east_west.
    srv.player_mut(N).y_rot = 90.0;
    c.place(
        &mut srv,
        BlockPos::new(3, 200, 5),
        beichen_world::blocks::dir::UP,
    );
    c.sync(&mut srv, 2);
    let rail = srv
        .server
        .overworld()
        .world
        .block_state(BlockPos::new(3, 201, 5));
    assert_eq!(rail.block().name(), "minecraft:rail", "the rail is placed");
    assert_eq!(
        rail.property("shape"),
        Some("east_west"),
        "the shape follows the placer's horizontal direction"
    );

    // Facing south (`yaw 0` → SOUTH): north_south.
    srv.player_mut(N).y_rot = 0.0;
    c.place(
        &mut srv,
        BlockPos::new(6, 200, 5),
        beichen_world::blocks::dir::UP,
    );
    c.sync(&mut srv, 2);
    let rail = srv
        .server
        .overworld()
        .world
        .block_state(BlockPos::new(6, 201, 5));
    assert_eq!(
        rail.block().name(),
        "minecraft:rail",
        "the second rail is placed"
    );
    assert_eq!(
        rail.property("shape"),
        Some("north_south"),
        "south keeps the default north_south"
    );
}
