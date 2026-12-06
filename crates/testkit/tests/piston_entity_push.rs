//! Moving pistons push the entities they sweep — `PistonMovingBlockEntity.moveCollidedEntities`
//! (`PistonMovingBlockEntity`), `moveStuckEntities` for honey, both
//! through `Entity.move(PISTON)` with NOCLIP and the per-tick limit
//! (`Entity.limitPistonMovement`, `Entity`).
//!
//! Layout: the platform floor is stone at y=200 (top 201). The moving block for a push from
//! `pos` is drawn at `pos - 1` at progress 0 and reaches `pos` at progress 1,
//! so an item resting on the pushed block sits at feet `top of the block`.
//!
//! Observables are the item's centre (`Entity.pos` is the physics centre) after each tick.

use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

/// Drop one stone item at the physics centre `pos` with no velocity; returns its eid.
fn drop_item(srv: &mut TestServer, pos: Vec3) -> i32 {
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    beichen_server::gameplay::entities::spawn_item_entity_exact(
        &mut srv.server,
        level,
        pos,
        Vec3::new(0.0, 0.0, 0.0),
        stack,
    )
    .expect("spawn item")
}

fn centre(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("item").pos
}

fn on_ground(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).expect("item").on_ground
}

/// `PistonMovingBlockEntity.moveCollidedEntities`: an upward piston carries
/// the stone under an item, and the item rides up with it.
///
/// Vanilla-derived values: the stone starts on `(8,202,8)` (its top at 203), the item rests
/// on it with feet 203.0, centre 203.125. The piston finishes with the stone on `(8,203,8)`,
/// top at 204, so the item settles at feet 204.0, centre 204.125. Each tick it moves with
/// the block ( clamps the per-tick move to `deltaProgress + 0.01` and the limiter
/// caps it at 0.51), so it never drops below 203.125 while the block is moving.
#[test]
fn piston_carries_an_item_resting_on_the_pushed_block() {
    let mut srv = boot();
    srv.cmd("setblock 8 202 8 minecraft:stone");
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    let eid = drop_item(&mut srv, Vec3::new(8.5, 203.6, 8.5));
    srv.tick_until("item lands on the stone", 100, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    assert!(
        (centre(&srv, eid).y - 203.125).abs() < 1e-9,
        "resting on the stone's top at 203 (centre 203.125), got {}",
        centre(&srv, eid).y
    );

    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    let mut lowest = f64::MAX;
    for _ in 0..40 {
        srv.tick();
        lowest = lowest.min(centre(&srv, eid).y);
        if srv.block_name(BlockPos::new(8, 203, 8)) == "minecraft:stone" {
            break;
        }
    }
    assert_eq!(srv.block_name(BlockPos::new(8, 203, 8)), "minecraft:stone", "the stone reached its cell");
    assert!(lowest >= 203.125 - 1e-9, "the item never sinks below its start (lowest centre {lowest})");

    srv.tick_n(10);
    let c = centre(&srv, eid);
    assert!(
        (c.y - 204.125).abs() < 1e-9,
        "the item rests on the raised stone (top 204, centre 204.125), got {}",
        c.y
    );
    assert!(on_ground(&srv, eid), "the item is on the ground again");
}

/// `moveStuckEntities`: honey moved sideways drags an item standing on it.
///
/// The honey (`HoneyBlock`'s collision top is 15/16) rests on `(7,201,8)`, so an item on it
/// has centre y = 201.9375 + 0.125 = 202.0625. An east push moves the honey to `(8,201,8)`;
/// the sticky band is `[0.9375, 1.500001]` in the moving cell, and `deltaProgress` (0.5) is
/// applied to each supported entity per tick, so the item moves 1.0 east in total and ends at
/// x = 7.5 + 1.0 = 8.5.
#[test]
fn honey_drags_an_item_standing_on_it_sideways() {
    let mut srv = boot();
    srv.cmd("setblock 7 201 8 minecraft:honey_block");
    srv.cmd("setblock 6 201 8 minecraft:piston[facing=east]");
    let eid = drop_item(&mut srv, Vec3::new(7.5, 202.5, 8.5));
    srv.tick_until("item lands on the honey", 100, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    let rest = centre(&srv, eid);
    assert!((rest.y - 202.0625).abs() < 1e-9, "resting on the honey top, got {}", rest.y);
    let start_x = rest.x;

    srv.cmd("setblock 6 201 9 minecraft:redstone_block");
    for _ in 0..40 {
        srv.tick();
        if srv.block_name(BlockPos::new(8, 201, 8)) == "minecraft:honey_block" {
            break;
        }
    }
    assert_eq!(srv.block_name(BlockPos::new(8, 201, 8)), "minecraft:honey_block", "the honey moved east");
    srv.tick_n(10);

    let c = centre(&srv, eid);
    assert!(
        (c.x - (start_x + 1.0)).abs() < 1e-6,
        "the item is dragged 1.0 east (from {start_x} to {}, got {})",
        start_x + 1.0,
        c.x
    );
    assert!((c.y - 202.0625).abs() < 1e-6, "it stays on the honey top, got {}", c.y);
}

/// Peak upward velocity of `eid` over `ticks` ticks after the piston is powered.
fn peak_vel_y(srv: &mut TestServer, eid: i32, ticks: u32) -> f64 {
    let mut peak = f64::MIN;
    for _ in 0..ticks {
        srv.tick();
        peak = peak.max(srv.server.entity_of(eid).map(|e| e.vel.y).unwrap_or(0.0));
    }
    peak
}

/// `causeBounce` (`PistonMovingBlockEntity`): a slime block carried by a piston
/// sets the velocity of the entity it pushes to 1 along the push axis (`setDeltaMovement`).
/// The item's own tick then applies gravity and drag (`(1 - 0.04) * 0.98 = 0.9408`), so the
/// peak observed after the bounce tick is at least 0.9.
#[test]
fn a_slime_block_throws_the_item_it_pushes() {
    let mut srv = boot();
    srv.cmd("setblock 8 202 8 minecraft:slime_block");
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    let eid = drop_item(&mut srv, Vec3::new(8.5, 203.6, 8.5));
    srv.tick_until("item lands on the slime", 100, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    let peak = peak_vel_y(&mut srv, eid, 4);
    assert!(peak >= 0.9, "the slime bounce gives the item an upward velocity (peak vel.y {peak})");
}

/// The control for the bounce: a stone block carried by the same piston gives no velocity.
#[test]
fn a_stone_block_does_not_throw_the_item_it_pushes() {
    let mut srv = boot();
    srv.cmd("setblock 8 202 8 minecraft:stone");
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    let eid = drop_item(&mut srv, Vec3::new(8.5, 203.6, 8.5));
    srv.tick_until("item lands on the stone", 100, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    let peak = peak_vel_y(&mut srv, eid, 4);
    assert!(peak < 0.01, "no bounce from stone (peak vel.y {peak})");
}
