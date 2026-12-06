//! The server's scheduled random-tick pass (`tick_level_random_sys`, run by `srv.tick()`) must
//! randomly tick blocks, as `ServerLevel.tickChunk` does (26.3, `ServerLevel`). Growth
//! is asserted through `srv.tick()` alone, with no direct calls into the pass.
//!
//! Setup: the platform chunk (0,0) is FORCED-loaded by `setup_platform`, so it is entity-ticking
//! with no player. A checkerboard of 128 cacti sits in one 16x16x16 section, each on sand over
//! stone (`cactus_survives`: no solid horizontal neighbour, sand below). Sand must have support: a
//! sand block over air falls, and takes its cactus with it.
//!
//! Expected: `randomTickSpeed` 3 gives 3 rolls per section per tick; each roll hits a cactus with
//! probability 128/4096, so over 260 ticks about 3 * 260 * 128 / 4096 = 24 cactus random ticks, each
//! adding one `age`.

use beichen_testkit::TestServer;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// The 128 checkerboard cells of chunk (0,0) at height `y`.
fn checkerboard(y: i32) -> Vec<BlockPos> {
    let mut out = Vec::new();
    for x in 0..16 {
        for z in 0..16 {
            if (x + z) % 2 == 0 {
                out.push(BlockPos::new(x, y, z));
            }
        }
    }
    out
}

fn standing(srv: &TestServer, y: i32) -> usize {
    checkerboard(y)
        .into_iter()
        .filter(|p| srv.server.overworld().world.block_state(*p).block().name() == "minecraft:cactus")
        .count()
}

fn ages(srv: &TestServer, y: i32) -> u32 {
    checkerboard(y)
        .into_iter()
        .map(|p| {
            srv.server
                .overworld()
                .world
                .block_state(p)
                .property("age")
                .and_then(|a| a.parse::<u32>().ok())
                .unwrap_or(0)
        })
        .sum()
}

fn plant(srv: &mut TestServer, y: i32) {
    let world = &mut srv.server.overworld_mut().world;
    for c in checkerboard(y) {
        world.set_block(BlockPos::new(c.x, y - 2, c.z), named("minecraft:stone"));
        world.set_block(BlockPos::new(c.x, y - 1, c.z), named("minecraft:sand"));
        world.set_block(c, named("minecraft:cactus"));
    }
}

#[test]
fn scheduled_random_tick_grows_cacti_through_srv_tick_alone_in_a_forced_section() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // y 202: the section 192..207 is the platform's, above the FORCED-loaded stone at 200.
    plant(&mut srv, 202);
    assert_eq!(ages(&srv, 202), 0, "fresh cacti start at age 0");
    for _ in 0..260 {
        srv.tick();
    }
    let grown = ages(&srv, 202);
    eprintln!("y202: {} standing, {grown} random ticks over 260 srv.tick() calls (expected ~24)", standing(&srv, 202));
    assert_eq!(standing(&srv, 202), 128, "the cacti stay standing");
    assert!(grown >= 8, "the scheduled pass must reach the cacti: {grown} ticks, expected ~24");
}

#[test]
fn scheduled_random_tick_grows_cacti_through_srv_tick_alone_at_generated_terrain() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // y 71: the section 64..79 of the generated terrain in chunk (0,0).
    plant(&mut srv, 71);
    for _ in 0..260 {
        srv.tick();
    }
    let grown = ages(&srv, 71);
    eprintln!("y71: {} standing, {grown} random ticks over 260 srv.tick() calls", standing(&srv, 71));
    assert_eq!(standing(&srv, 71), 128, "the cacti stay standing");
    assert!(grown >= 8, "the scheduled pass must reach the cacti: {grown} ticks, expected ~24");
}
