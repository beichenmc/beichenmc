//! `BuddingAmethystBlock` (`minecraft:budding_amethyst`) — the S06
//! growth random tick.
//!
//! Covers `BuddingAmethystBlock.randomTick` (`BuddingAmethystBlock`):
//!   - the 1/`GROWTH_CHANCE` (5) roll over a uniformly random direction,
//!   - the stage ladder at the neighbouring cell: air or source water grows
//!     a small bud; a bud already facing the growth direction grows
//!     small → medium → large → cluster,
//!   - the new stage inherits `waterlogged` from the cell's water.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "AmethystBot";
const SEED: BlockPos = BlockPos::new(0, 201, 0);
/// The east neighbour — one of the six random growth directions.
const EAST: BlockPos = BlockPos::new(1, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    state_at(srv, pos).block().name()
}

/// Drive the `BlockState.randomTick` dispatch `n` times at `SEED`
/// (`beetroot_block.rs` pattern — direct dispatch, no world ticks).
fn random_tick_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    for _ in 0..n {
        let state = state_at(srv, pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

/// Roll random ticks at `SEED` until `pos`'s block name changes
/// (≤ `cap` rolls — one growth attempt is `1/5 * 1/6` per roll, so 600
/// rolls make a specific direction overwhelmingly certain).
fn random_tick_until_name_changes(srv: &mut TestServer, pos: BlockPos, cap: u32) -> &'static str {
    let before = name_at(srv, pos);
    for _ in 0..cap {
        random_tick_n(srv, SEED, 1);
        let now = name_at(srv, pos);
        if now != before {
            return now;
        }
    }
    panic!("no growth at {pos:?} in {cap} random ticks");
}

fn place(srv: &mut TestServer, pos: BlockPos, block: &str) {
    let out = srv.cmd(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z));
    assert!(!out.contains("Failed"), "setblock {block}: {out}");
}

#[test]
fn air_cell_grows_a_small_bud_facing_away_from_the_seed() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place(&mut srv, SEED, "minecraft:budding_amethyst");

    random_tick_until_name_changes(&mut srv, EAST, 600);

    let st = state_at(&srv, EAST);
    assert_eq!(st.block().name(), "minecraft:small_amethyst_bud", "air → small bud");
    assert_eq!(st.property("facing"), Some("east"), "the bud faces its growth direction");
    assert_eq!(st.property("waterlogged"), Some("false"), "dry cell → not waterlogged");
}

#[test]
fn bud_stages_grow_in_sequence_when_facing_the_growth_direction() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place(&mut srv, SEED, "minecraft:budding_amethyst");
    // A small bud at the east cell facing east = the growth direction
    // (`AmethystClusterBlock.FACING == growDirection`).
    place(&mut srv, EAST, "minecraft:small_amethyst_bud[facing=east]");

    // small → medium → large → cluster, one stage per successful growth.
    assert_eq!(random_tick_until_name_changes(&mut srv, EAST, 600), "minecraft:medium_amethyst_bud");
    assert_eq!(random_tick_until_name_changes(&mut srv, EAST, 600), "minecraft:large_amethyst_bud");
    assert_eq!(random_tick_until_name_changes(&mut srv, EAST, 600), "minecraft:amethyst_cluster");
    assert_eq!(state_at(&srv, EAST).property("facing"), Some("east"), "facing is kept");
}

#[test]
fn bud_facing_the_wrong_way_never_grows() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place(&mut srv, SEED, "minecraft:budding_amethyst");
    place(&mut srv, EAST, "minecraft:small_amethyst_bud[facing=west]");

    random_tick_n(&mut srv, SEED, 600);
    assert_eq!(
        name_at(&srv, EAST),
        "minecraft:small_amethyst_bud",
        "FACING != growDirection blocks every stage"
    );
}

#[test]
fn water_cell_grows_a_waterlogged_bud() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place(&mut srv, SEED, "minecraft:budding_amethyst");
    place(&mut srv, EAST, "minecraft:water");

    assert_eq!(random_tick_until_name_changes(&mut srv, EAST, 600), "minecraft:small_amethyst_bud");
    let st = state_at(&srv, EAST);
    assert_eq!(st.property("facing"), Some("east"));
    assert_eq!(st.property("waterlogged"), Some("true"), "the bud inherits the cell's water");
}
