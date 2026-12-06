//! The copper lantern family (`LanternBlock`'s 4 waxed entries over
//! `WeatheringLanternBlock`'s unwaxed ones):
//! - waxing (`HoneycombItem.useOn`, `HoneycombItem`) and the axe
//!   scrape (`AxeItem`'s `wax_off` path) through the COPPER_LANTERN rows of
//!   `HoneycombItem.WAXABLES` (`misc.rs`) — the copper-chest pattern;
//! - oxidation (`WeatheringLanternBlock.randomTick`,
//!   `WeatheringLanternBlock`) over
//!   `ChangeOverTimeBlock.changeOverTime` (`ChangeOverTimeBlock`)
//!   — the same step as the copper chests, with `isRandomlyTicking`
//!    keeping waxed and fully oxidized lanterns still.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "LanternBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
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

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

#[test]
fn honeycomb_waxes_a_copper_lantern_and_an_axe_scrapes_it_back() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    // A hanging lantern needs a sturdy block above (`LanternBlock.canSurvive`, `LanternBlock`); copper
    // lanterns are `LanternBlock`s (`WeatheringLanternBlock`), so without one the scrape's shape update pops it.
    set(&mut srv, BlockPos::new(2, 202, 0), named("minecraft:stone"));
    // `hanging=true` + `waterlogged` survive both conversions
    // (`withPropertiesOf`, `HoneycombItem`).
    set(
        &mut srv,
        pos,
        named("minecraft:exposed_copper_lantern")
            .with_property("hanging", "true")
            .unwrap()
            .with_property("waterlogged", "false")
            .unwrap(),
    );

    srv.give(N, "honeycomb", 1);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    let st = srv.server.overworld().world.block_state(pos);
    assert_eq!(st.block().name(), "minecraft:waxed_exposed_copper_lantern", "the honeycomb waxes the lantern");
    assert_eq!(st.property("hanging"), Some("true"), "hanging survives the waxing");

    srv.give(N, "iron_axe", 1);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    let st = srv.server.overworld().world.block_state(pos);
    assert_eq!(st.block().name(), "minecraft:exposed_copper_lantern", "the axe scrapes the wax off");
    assert_eq!(st.property("hanging"), Some("true"), "hanging survives the scrape");
}

#[test]
fn unwaxed_copper_lanterns_oxidize_one_stage_over_time() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:copper_lantern"));

    // `changeOverTime` (`ChangeOverTimeBlock`): the once-a-day
    // `0.05688889` gate times the 0.75 unaffected modifier — a step is due
    // well inside 1000 random ticks (p ~ 0.043/tick).
    for _ in 0..1000 {
        random_tick(&mut srv, pos);
        if name_at(&srv, pos) != "minecraft:copper_lantern" {
            break;
        }
    }
    assert_eq!(name_at(&srv, pos), "minecraft:exposed_copper_lantern", "one oxidation step");

    // Wax on: `isRandomlyTicking` (`WeatheringLanternBlock`) —
    // waxed lanterns are not `ChangeOverTimeBlock`s and hold.
    set(&mut srv, pos, named("minecraft:waxed_copper_lantern"));
    for _ in 0..300 {
        random_tick(&mut srv, pos);
    }
    assert_eq!(name_at(&srv, pos), "minecraft:waxed_copper_lantern", "waxed lanterns never oxidize");

    // Fully oxidized holds too (`getNext` is empty at stage 3).
    set(&mut srv, pos, named("minecraft:oxidized_copper_lantern"));
    for _ in 0..300 {
        random_tick(&mut srv, pos);
    }
    assert_eq!(name_at(&srv, pos), "minecraft:oxidized_copper_lantern", "oxidized is the last stage");
}
