//! `WeatheringCopperGrateBlock`
//! (`WeatheringCopperGrateBlock`) —
//! the copper-grate weathering family (4 entries) over `ChangeOverTimeBlock`
//! (`ChangeOverTimeBlock`): the same neighbour-aware oxidation
//! step as the full copper (`WeatheringCopper`), properties
//! preserved through `withPropertiesOf`, waxed/fully-oxidized blocks hold.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "CopperGrateBot";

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
fn the_copper_grate_oxidizes_stage_by_stage_and_wax_holds() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:stone"));
    // `waterlogged` survives the step (`withPropertiesOf`).
    set(
        &mut srv,
        pos,
        named("minecraft:copper_grate").with_property("waterlogged", "true").unwrap(),
    );
    assert_eq!(oxidize_step(&mut srv, pos, "minecraft:copper_grate", 1000), "minecraft:exposed_copper_grate");
    assert_eq!(
        state_at_prop(&srv, pos, "waterlogged"),
        Some("true"),
        "waterlogged survives the step"
    );
    assert_eq!(
        oxidize_step(&mut srv, pos, "minecraft:exposed_copper_grate", 2000),
        "minecraft:weathered_copper_grate"
    );
    assert_eq!(
        oxidize_step(&mut srv, pos, "minecraft:weathered_copper_grate", 3000),
        "minecraft:oxidized_copper_grate"
    );
    for _ in 0..200 {
        random_tick(&mut srv, pos);
    }
    assert_eq!(name_at(&srv, pos), "minecraft:oxidized_copper_grate", "oxidized holds");

    // Wax + axe scrape through the `HoneycombItem.WAXABLES` pair.
    srv.give(N, "honeycomb", 1);
    c.hold(&mut srv, "honeycomb");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, pos), "minecraft:waxed_oxidized_copper_grate", "the honeycomb waxes");
    srv.give(N, "iron_axe", 1);
    c.hold(&mut srv, "iron_axe");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, pos), "minecraft:oxidized_copper_grate", "the axe scrapes the wax off");
}

fn state_at_prop(srv: &TestServer, pos: BlockPos, key: &str) -> Option<&'static str> {
    srv.server.overworld().world.block_state(pos).property(key)
}
