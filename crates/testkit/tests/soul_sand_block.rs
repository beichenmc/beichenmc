//! `SoulSandBlock` (`minecraft:soul_sand`) — the two live behaviors:
//!
//! - the push-up bubble column: a water source over soul sand turns into
//!   `bubble_column[drag=false]` through `LiquidBlock.onPlace`/`updateShape`
//!   (`LiquidBlock`) → `tryScheduleBubbleBlockColumn`
//!   (delay 20) → `LiquidBlock.tick` →
//!   `BubbleColumnBlock.updateColumn` (`BubbleColumnBlock`) —
//!   the column state comes from the `#enables_bubble_column_push_up`
//!   membership of the block below (`getColumnState`);
//! - the movement slow: `Entity.move`'s tail (`Entity`)
//!   multiplies the horizontal delta by `getBlockSpeedFactor`
//!   soul sand's `speedFactor(0.4F)` (`Blocks`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "SoulBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A connected player keeps the platform chunks in sim range: the
    // scheduled-tick queue (`ticks::tick_level_scheduled`) only drains for
    // `tickable_chunks` (`ServerLevel.tickBlock` parity).
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// Drop one item entity at `pos` (box centre) with a known velocity.
fn drop_item(srv: &mut TestServer, pos: Vec3, vel: Vec3) -> i32 {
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
        vel,
        stack,
    )
    .expect("spawn item")
}

fn vel_of(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").vel
}

#[test]
fn water_over_soul_sand_forms_a_push_up_bubble_column() {
    let (mut srv, _c) = boot();
    // Soul sand at (2,200,0), a water source above it (full placement path:
    // the column forms through the scheduled `LiquidBlock.tick`).
    let out = srv.cmd("setblock 2 200 0 minecraft:soul_sand");
    assert!(!out.contains("Failed"), "setblock soul_sand: {out}");
    let out = srv.cmd("setblock 2 201 0 minecraft:water");
    assert!(!out.contains("Failed"), "setblock water: {out}");

    // `tryScheduleBubbleBlockColumn` schedules the conversion 20 ticks out
    // (`LiquidBlock`).
    srv.tick_n(30);

    let cell = state_at(&srv, BlockPos::new(2, 201, 0));
    assert_eq!(
        cell.block().name(),
        "minecraft:bubble_column",
        "water source over soul sand becomes a bubble column"
    );
    // `getColumnState` (`BubbleColumnBlock`): soul sand is in
    // `#enables_bubble_column_push_up` → `drag=false` (the lifting column).
    assert_eq!(cell.property("drag"), Some("false"), "push-up column: {cell:?}");
}

#[test]
fn column_stays_water_over_a_non_enabler() {
    let (mut srv, _c) = boot();
    // The same water placement over plain stone must NOT form a column.
    let out = srv.cmd("setblock 3 200 0 minecraft:stone");
    assert!(!out.contains("Failed"), "setblock stone: {out}");
    let out = srv.cmd("setblock 3 201 0 minecraft:water");
    assert!(!out.contains("Failed"), "setblock water: {out}");
    srv.tick_n(30);
    assert_eq!(
        state_at(&srv, BlockPos::new(3, 201, 0)).block().name(),
        "minecraft:water",
        "no column without an enabler below"
    );
}

#[test]
fn horizontal_delta_is_scaled_by_zero_point_four() {
    let (mut srv, _c) = boot();
    // Floor swap: (2,200,0) soul sand vs (6,200,0) the platform stone —
    // same air column, same spawn height, same initial velocity.
    let out = srv.cmd("setblock 2 200 0 minecraft:soul_sand");
    assert!(!out.contains("Failed"), "setblock soul_sand: {out}");

    // Box centres at y 201.25 (feet 201.125): the `getBlockSpeedFactor`
    // below-lookup (`getOnPos(0.500001)`, `Entity`) lands on
    // the floor cell (y 200). The x velocity stays well under one block per
    // tick so the post-move lookup (vanilla reads the NEW position) remains
    // over the same floor cell.
    let sand = drop_item(
        &mut srv,
        Vec3::new(2.5, 201.25, 0.5),
        Vec3::new(0.2, 0.0, 0.0),
    );
    let stone = drop_item(
        &mut srv,
        Vec3::new(6.5, 201.25, 0.5),
        Vec3::new(0.2, 0.0, 0.0),
    );

    srv.tick();

    let vs = vel_of(&srv, sand);
    let vk = vel_of(&srv, stone);
    assert!(vk.x > 0.0, "stone run moved: {vk:?}");
    // `Entity.move` tail (`Entity`): x/z only — the vertical
    // delta is untouched.
    assert_eq!(vs.y, vk.y, "vertical delta is not scaled");
    let ratio = vs.x / vk.x;
    assert!(
        (ratio - 0.4).abs() < 1.0e-6,
        "horizontal delta scaled by 0.4: sand {vs:?} vs stone {vk:?} (ratio {ratio})"
    );
}
