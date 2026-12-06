//! `ItemEntity.tick` (`ItemEntity`) + `Entity.moveTowardsClosestSpace`
//! (`Entity`): an item whose deflated box intersects a full collision shape
//! moves without collision toward the closest open neighbour face, instead of falling
//! through the block it was spawned inside.
//!
//! Layout: the platform floor is stone at y=200 (top 201); the "stone cell" is the stone
//! block placed at `(4,201,5)`, so its cell is `201..202`.

use beichen_testkit::TestServer;
use mc_data::math::Vec3;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:stone");
    srv.tick_n(2);
    srv
}

/// `spawn_item_entity_exact` takes the item's feet; the store keeps the box centre, so a
/// centre of `y` is requested with `y - 0.125`.
fn spawn_item(srv: &mut TestServer, centre: Vec3) -> i32 {
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    beichen_server::gameplay::entities::spawn_item_entity_exact(
        &mut srv.server,
        level,
        Vec3::new(centre.x, centre.y - 0.125, centre.z),
        Vec3::ZERO,
        stack,
    )
    .expect("item")
}

/// The item is spawned with its box fully inside the stone cell (centre `201.8`, box
/// `201.675..201.925`). Vanilla's `moveTowardsClosestSpace` sees UP as the closest open
/// face: the oriented delta is `1 - 0.8 = 0.2` for the cell above, against `0.5` for the
/// four horizontal neighbours (`Entity`), so the push-out sets the y velocity
/// to `nextFloat * 0.2 + 0.1`, after gravity, and the item moves without
/// collision. Once its centre is in the cell above while its box still dips into the stone,
/// the horizontal faces (0.5) beat UP (0.9), so it is pushed sideways off the block's edge;
/// where it finally rests depends on that draw, so the test checks the steps, not the spot.
///
/// Without the push-out the item fell through the stone and rested inside its cell.
#[test]
fn an_item_spawned_inside_a_stone_cell_is_pushed_up_and_out() {
    let mut srv = boot();
    let eid = spawn_item(&mut srv, Vec3::new(4.5, 201.8, 5.5));

    srv.tick();
    let e = srv.server.entity_of(eid).expect("item");
    // One tick: speed in [0.1, 0.3) times the 0.98 air drag.
    assert!(
        (0.098..0.294).contains(&e.vel.y) && e.pos.y > 201.8,
        "the first push points up: y {} vel {}",
        e.pos.y,
        e.vel.y
    );

    let in_stone = |p: Vec3| {
        (4.0..5.0).contains(&p.x) && (201.0..202.0).contains(&p.y) && (5.0..6.0).contains(&p.z)
    };
    srv.tick_until("the item comes to rest", 200, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    let e = srv.server.entity_of(eid).expect("item");
    assert!(
        !in_stone(e.pos),
        "the item rests outside the stone, at {:?}",
        e.pos
    );
}
