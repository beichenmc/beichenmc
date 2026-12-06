//! `CoralBlock` (`CoralBlock`) — the five live coral blocks and their
//! out-of-water die ticks: `tick` writes the dead variant (flag 2,
//! no drops), `updateShape` re-arms the `60 + nextInt(40)` delay
//! while no neighbour holds water, and `getStateForPlacement` arms
//! the same delay at item placement (the port hooks it in
//! `set_placed_by`). `scanForWater` counts the six neighbour
//! fluids — coral blocks carry no `WATERLOGGED`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "CoralBlockBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

#[test]
fn dry_placement_arms_the_die_tick_and_the_dead_block_keeps_no_drops() {
    let (mut srv, mut c) = boot();
    // Stone floor at (4, 200, 0); the coral lands on the top face (y 201).
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.give(N, "tube_coral_block", 4);
    c.hold(&mut srv, "tube_coral_block");
    c.sync(&mut srv, 2);
    // The die tick is armed in whichever tick dispatches the use packet: at or
    // after `t0`. `place`/`sync` tick a load-dependent number of times (ping
    // barriers), so the window is measured on the server's own tick counter.
    let t0 = srv.server.core.tick_count;
    c.place(&mut srv, BlockPos::new(4, 200, 0), 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, BlockPos::new(4, 201, 0)), "minecraft:tube_coral_block", "placed");

    // `getStateForPlacement` → `scheduleTick(60 + nextInt(40))`:
    // alive before the minimum delay of 60 (at most 59 ticks since t0), dead
    // once 99 ticks passed.
    let elapsed = |srv: &TestServer| srv.server.core.tick_count - t0;
    assert!(elapsed(&srv) <= 59, "placement took {} ticks", elapsed(&srv));
    while elapsed(&srv) < 59 {
        srv.tick();
    }
    assert_eq!(name_at(&srv, BlockPos::new(4, 201, 0)), "minecraft:tube_coral_block", "still live at 59");
    srv.tick_n(45);
    assert_eq!(
        name_at(&srv, BlockPos::new(4, 201, 0)),
        "minecraft:dead_tube_coral_block",
        "dies after 60..=99 ticks out of water"
    );
    // `tick:37` = `level.setBlock(pos, deadBlock, 2)` — no drops.
    assert_eq!(count_drops(&srv, "minecraft:tube_coral_block"), 0, "conversion drops nothing");
}

#[test]
fn placement_beside_water_never_dies() {
    let (mut srv, mut c) = boot();
    // Stone floor (6, 200, 0), a water source east of the landing cell
    // (7, 201, 0): `scanForWater` sees the neighbour fluid, so
    // `getStateForPlacement` arms no tick.
    srv.cmd("setblock 6 200 0 minecraft:stone");
    srv.cmd("setblock 7 201 0 minecraft:water");
    srv.give(N, "brain_coral_block", 2);
    c.hold(&mut srv, "brain_coral_block");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(6, 200, 0), 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, BlockPos::new(6, 201, 0)), "minecraft:brain_coral_block", "placed");

    srv.tick_n(150);
    assert_eq!(
        name_at(&srv, BlockPos::new(6, 201, 0)),
        "minecraft:brain_coral_block",
        "a wet coral block never dies"
    );
}

#[test]
fn updateshape_rearms_the_die_tick_when_the_water_leaves() {
    let (mut srv, mut c) = boot();
    // Wet placement (no tick), then the neighbouring water goes away: the
    // neighbour update runs `updateShape`, which re-arms the die tick.
    srv.cmd("setblock 10 200 0 minecraft:stone");
    srv.cmd("setblock 11 201 0 minecraft:water");
    srv.give(N, "horn_coral_block", 2);
    c.hold(&mut srv, "horn_coral_block");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(10, 200, 0), 1);
    c.sync(&mut srv, 2);
    srv.tick_n(5);
    assert_eq!(name_at(&srv, BlockPos::new(10, 201, 0)), "minecraft:horn_coral_block", "wet and alive");

    srv.cmd("setblock 11 201 0 minecraft:air");
    srv.tick_n(59);
    assert_eq!(name_at(&srv, BlockPos::new(10, 201, 0)), "minecraft:horn_coral_block", "alive at 59");
    srv.tick_n(45);
    assert_eq!(
        name_at(&srv, BlockPos::new(10, 201, 0)),
        "minecraft:dead_horn_coral_block",
        "the re-armed tick kills it"
    );
}
