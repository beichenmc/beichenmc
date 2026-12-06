//! Nether portal exit geometry and the border rules of the forcer
//! (`NetherPortalBlock`, `PortalForcer`, `BlockUtil`,
//! `Entity`, `LivingEntity`): the exit rectangle around a found portal
//! block, the forward reset of a living traveller's relative position, the border filter of
//! `findClosestPortalPosition`, the border skip and fallback clamp of `createPortal`, and the approximate
//! exit clamp of `getPortalDestination`.

use beichen_testkit::TestServer;
use beichen_world::border::WorldBorderState;
use beichen_world::poi::poi_type;
use beichen_world::portal::exit;
use beichen_world::portal::forcer;
use beichen_world::portal::shape::{self, Axis, FoundRectangle};
use mc_data::math::{BlockPos, Vec3};

/// Nether portal blocks of a 2x3 portal (axis X) at x 14..=15, y 60..=62, z 22 in the overworld, with their
/// POI records (`ServerLevel.onBlockStateChange` adds one per portal block).
fn portal_2x3(srv: &mut TestServer) {
    srv.ensure_chunks(BlockPos::new(14, 60, 22), 2);
    let level = srv.server.overworld_mut();
    let portal = poi_type("minecraft:nether_portal").expect("nether portal POI type");
    for x in 14..=15 {
        for y in 60..=62 {
            let pos = BlockPos::new(x, y, 22);
            level.world.set_block(pos, shape::portal_state(Axis::X));
            level.poi.add(pos, portal);
        }
    }
}

#[test]
fn exit_rectangle_is_the_portal_frame_not_a_row_more() {
    // `BlockUtil.getLargestRectangleAround(found, HORIZONTAL_AXIS, 21, Y, 21, same state)` (`NetherPortalBlock`):
    // from the middle of a 2x3 portal the rectangle is exactly the portal, with its bottom-left corner as minCorner.
    // An off-by-one in `getLimit` (`BlockUtil`, which tests the neighbour before counting) made it 2x5.
    let mut srv = TestServer::new().expect("boot");
    portal_2x3(&mut srv);
    let rect = exit::found_exit_rectangle(&srv.server.overworld().world, BlockPos::new(15, 61, 22));
    assert_eq!(
        rect,
        FoundRectangle {
            min_corner: BlockPos::new(14, 60, 22),
            axis1_size: 2,
            axis2_size: 3,
        }
    );
}

#[test]
fn living_travellers_lose_the_forward_offset() {
    // `Entity.getRelativePortalPosition` (`Entity`) is overridden by `LivingEntity`
    // (`LivingEntity`), which zeroes the forward component; boats and minecarts reuse the reset.
    // An item (`ItemEntity`) keeps `PortalShape.getRelativePosition`'s forward offset (`PortalShape`).
    let rect = FoundRectangle {
        min_corner: BlockPos::new(14, 60, 22),
        axis1_size: 2,
        axis2_size: 3,
    };
    let at = (9.2, 60.5, -36.2);
    let (_, _, living) = shape::entity_relative_position(rect, Axis::X, at, (0.9, 0.9), true);
    assert_eq!(living, 0.0);
    let (_, _, item) = shape::entity_relative_position(rect, Axis::X, at, (0.25, 0.25), false);
    assert!((item - (-36.2 - 22.5)).abs() < 1e-9, "forward offset {item}");
}

#[test]
fn find_skips_portals_outside_the_border() {
    // `PortalForcer.findClosestPortalPosition` filters the POI candidates with `worldBorder::isWithinBounds`
    // (`PortalForcer`): a portal outside the border is not a destination.
    let mut srv = TestServer::new().expect("boot");
    portal_2x3(&mut srv);
    let mut border = WorldBorderState::default();
    border.set_center(-100.0, 0.0);
    border.set_size(20.0);
    let level = srv.server.overworld_mut();
    // Radius 16 keeps the readiness square inside the 5x5 chunks `portal_2x3` loaded; the border filter does not depend on the radius.
    let radius = 16;
    assert!(level.poi.ensure_loaded_and_valid(&mut level.world, BlockPos::new(14, 60, 22), radius));
    let found = forcer::find_closest_portal_position(
        &mut level.poi,
        &border,
        BlockPos::new(14, 60, 22),
        radius,
        &|_| true,
        &|p| level.world.block_state(p),
    );
    assert_eq!(found, None, "the only portal lies outside the border");
}

#[test]
fn create_places_the_fallback_portal_inside_the_border() {
    // `PortalForcer.createPortal` skips every spiral column outside the border (`PortalForcer`), so with the
    // origin outside it finds no spot and takes the fallback origin, which is clamped into the border
    // (`PortalForcer`). Without the clamp the portal frame lands at the origin, outside the border.
    let mut srv = TestServer::new().expect("boot");
    srv.ensure_chunks(BlockPos::new(500, 100, 500), 2);
    let mut border = WorldBorderState::default();
    border.set_center(500.0, 500.0);
    border.set_size(20.0);
    let mut ctx = srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD);
    let rect = forcer::create_portal(
        &mut ctx,
        BlockPos::new(0, 100, 0),
        Axis::X,
        -64,
        319,
        forcer::NETHER_PORTAL_RADIUS,
        &border,
    )
    .expect("a fallback portal is created");
    assert!(
        border.is_within_xz(rect.min_corner.x as f64, rect.min_corner.z as f64),
        "portal origin {:?} lies outside the border",
        rect.min_corner
    );
}

#[test]
fn approximate_exit_is_clamped_to_the_destination_border() {
    // `NetherPortalBlock.getPortalDestination` (`NetherPortalBlock`): the scaled entry position is clamped to
    // the destination level's border.
    let srv = TestServer::new().expect("boot");
    let mut border = WorldBorderState::default();
    border.set_center(0.0, 0.0);
    border.set_size(60.0);
    let overworld = srv.server.overworld().spec;
    let nether = srv.server.level(beichen_server::level::LevelId(1)).spec;
    let at = exit::approximate_exit(&border, nether, overworld, Vec3::new(1000.0, 64.0, -1000.0));
    assert!(border.is_within_xz(at.x as f64, at.z as f64), "approximate exit {at:?} outside the border");
}

/// A stone block at (0, 64, 0) in a cleared overworld pocket, the one obstacle a probe box can stand against.
fn stone_pillar(srv: &mut TestServer) {
    srv.ensure_chunks(BlockPos::new(0, 64, 0), 2);
    srv.cmd("execute in minecraft:overworld run fill -2 60 -2 3 70 3 minecraft:air");
    srv.cmd("execute in minecraft:overworld run setblock 0 64 0 minecraft:stone");
}

#[test]
fn collision_free_position_is_the_closest_free_point() {
    // `PortalShape.findCollisionFreePosition` (`PortalShape`) through `CollisionGetter.findFreePosition`
    // (`CollisionGetter`): the allowed centres stay in the bottom centre's column (x and z within
    // 0.45 of 0.8 and 0.5), so the stone's inflated box leaves only the top of the column free. The bottom centre
    // moves to y = 65.0, the stone's top, with x and z unchanged. A grid search misses the exact boundary.
    let mut srv = TestServer::new().expect("boot");
    stone_pillar(&mut srv);
    let border = WorldBorderState::default();
    let bottom = exit::find_collision_free_position(
        &srv.server.overworld().world,
        &border,
        Vec3::new(0.8, 64.0, 0.5),
        0.9,
        0.9,
    );
    assert_eq!(bottom.x, 0.8, "x stays in the column: {bottom:?}");
    assert_eq!(bottom.z, 0.5, "z stays in the column: {bottom:?}");
    assert!((bottom.y - 65.0).abs() < 1e-6, "y is the stone's top: {bottom:?}");
}

#[test]
fn collision_free_position_ignores_shapes_outside_the_border() {
    // `CollisionGetter.findFreePosition` keeps only block shapes whose bounds are inside the world border
    // (`CollisionGetter`). The stone is outside this border, so the bottom centre is already free.
    let mut srv = TestServer::new().expect("boot");
    stone_pillar(&mut srv);
    let mut border = WorldBorderState::default();
    border.set_center(100.0, 100.0);
    border.set_size(20.0);
    let start = Vec3::new(0.8, 64.0, 0.5);
    let bottom = exit::find_collision_free_position(&srv.server.overworld().world, &border, start, 0.9, 0.9);
    assert_eq!((bottom.x, bottom.y, bottom.z), (start.x, start.y, start.z));
}
