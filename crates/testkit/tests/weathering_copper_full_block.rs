//! `WeatheringCopperFullBlock`
//! (`WeatheringCopperFullBlock`) — the
//! full-copper weathering family (12 entries: `copper_block`/`exposed_copper`
//! /`weathered_copper`/`oxidized_copper`, the `cut_copper` and
//! `chiseled_copper` ladders) over `ChangeOverTimeBlock`
//! (`ChangeOverTimeBlock`): unwaxed blocks oxidize one stage
//! through the shared neighbour-aware step
//! (`WeatheringCopper.getNext`/`WeatheringCopper`) and waxed or
//! fully oxidized blocks hold (`isRandomlyTicking` is the per-state data
//! flag). The `HoneycombItem.WAXABLES` wax/axe-scrape pair covers both
//! directions (`HoneycombItem`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "CopperFullBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    beichen_world::gamerules::parse_set(&mut srv.server.core.gamerules, "random_tick_speed", "0");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

/// Drive random ticks until the block at `pos` stops being `from`
/// (≤ `cap` rolls).
fn oxidize_step(srv: &mut TestServer, pos: BlockPos, from: &str, cap: u32) -> String {
    for _ in 0..cap {
        random_tick(srv, pos);
        let now = name_at(srv, pos);
        if now != from {
            return now;
        }
    }
    panic!("no oxidation step from {from} in {cap} random ticks");
}

#[test]
fn the_full_copper_ladders_oxidize_stage_by_stage_and_wax_holds() {
    let (mut srv, mut c) = boot();

    // The COPPER_BLOCK ladder (`WeatheringCopperCollection` —
    // the one family without the stage prefixes).
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:copper_block"));
    assert_eq!(oxidize_step(&mut srv, pos, "minecraft:copper_block", 1000), "minecraft:exposed_copper");
    assert_eq!(oxidize_step(&mut srv, pos, "minecraft:exposed_copper", 2000), "minecraft:weathered_copper");
    assert_eq!(oxidize_step(&mut srv, pos, "minecraft:weathered_copper", 3000), "minecraft:oxidized_copper");

    // `isRandomlyTicking` — a fully oxidized block holds forever.
    for _ in 0..200 {
        random_tick(&mut srv, pos);
    }
    assert_eq!(name_at(&srv, pos), "minecraft:oxidized_copper", "oxidized holds");

    // The CUT_COPPER ladder keeps its properties across steps
    // (`WeatheringCopper.getNext` → `withPropertiesOf`).
    let stair = BlockPos::new(6, 201, 0);
    set(
        &mut srv,
        stair,
        named("minecraft:cut_copper_stairs")
            .with_property("facing", "north")
            .unwrap()
            .with_property("half", "bottom")
            .unwrap(),
    );
    assert_eq!(
        oxidize_step(&mut srv, stair, "minecraft:cut_copper_stairs", 1000),
        "minecraft:exposed_cut_copper_stairs"
    );
    assert_eq!(state_at_prop(&srv, stair, "facing"), Some("north"), "facing survives");

    // Wax/axe through the `HoneycombItem.WAXABLES` pair
    // (`HoneycombItem`).
    let slab = BlockPos::new(8, 201, 0);
    set(&mut srv, slab, named("minecraft:weathered_chiseled_copper"));
    srv.give(N, "honeycomb", 1);
    c.hold(&mut srv, "honeycomb");
    c.place(&mut srv, slab, 1);
    c.sync(&mut srv, 2);
    assert_eq!(
        name_at(&srv, slab),
        "minecraft:waxed_weathered_chiseled_copper",
        "the honeycomb waxes"
    );
    srv.give(N, "iron_axe", 1);
    c.hold(&mut srv, "iron_axe");
    c.place(&mut srv, slab, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, slab), "minecraft:weathered_chiseled_copper", "the axe scrapes the wax off");
}

fn state_at_prop(srv: &TestServer, pos: BlockPos, key: &str) -> Option<&'static str> {
    srv.server.overworld().world.block_state(pos).property(key)
}
