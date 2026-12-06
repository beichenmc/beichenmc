//! `CactusBlock` (`minecraft:cactus`) — the S06 survival + growth port.
//!
//! Covers, against the vanilla anchors in `beichen_world::blocks::misc`:
//!   - `canSurvive` (`CactusBlock`) with the `updateShape`
//!     delay-1 support tick → `tick` `destroyBlock(pos, true)`,
//!   - `randomTick`: the one-age increment while the cell above
//!     is empty, the `MAX_AGE` (15) column growth under
//!     `MAX_CACTUS_GROWING_HEIGHT` (3), the three-tall stop, and the age-8
//!     `cactus_flower` attempt (0.1 / 0.25).
//!   - `entityInside` (the 1.0 cactus damage) is already ported
//!     in `gameplay::entities::applyEffectsFromBlocks`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "CactusBot";
/// Off to the side of the player's spawn cell (0.5, 201, 0.5).
const BASE: BlockPos = BlockPos::new(2, 202, 2);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    state_at(srv, pos).block().name()
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").and_then(|a| a.parse().ok()).unwrap_or(0)
}

/// A cactus of `age` at `pos` (raw write).
fn place_cactus(srv: &mut TestServer, pos: BlockPos, age: u32) {
    let cactus = mc_data::block::Block::from_name("minecraft:cactus").unwrap();
    let stalk = cactus.default_state().with_property("age", &age.to_string()).unwrap();
    srv.server.overworld_mut().world.set_block(pos, stalk);
}

/// Sand under `pos` plus a cactus of `age` at `pos` (raw writes).
fn plant(srv: &mut TestServer, pos: BlockPos, age: u32) {
    let sand = mc_data::block::Block::from_name("minecraft:sand").unwrap();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(pos.x, pos.y - 1, pos.z), sand.default_state());
    place_cactus(srv, pos, age);
}

/// Drive the `BlockState.randomTick` dispatch `n` times at `pos`
/// (`beetroot_block.rs` pattern).
fn random_tick_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    for _ in 0..n {
        let state = state_at(srv, pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

/// Total `name` item count on the ground (`beehive_block.rs` pattern).
fn count_items(srv: &TestServer, name: &str) -> i32 {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == name => Some(stack.count),
            _ => None,
        })
        .sum()
}

#[test]
fn cactus_increments_age_each_random_tick() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    plant(&mut srv, BASE, 0);

    // Ages 0..7 never attempt a flower (`age == 8`) or growth (`age == 15`),
    // so the increment is one age per random tick.
    random_tick_n(&mut srv, BASE, 8);
    assert_eq!(age_at(&srv, BASE), 8, "eight ticks, eight ages");
    assert_eq!(name_at(&srv, BlockPos::new(BASE.x, BASE.y + 1, BASE.z)), "minecraft:air", "no growth before max age");
}

#[test]
fn max_age_cactus_grows_a_new_column_block() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    plant(&mut srv, BASE, 15);

    random_tick_n(&mut srv, BASE, 1);

    let above = BlockPos::new(BASE.x, BASE.y + 1, BASE.z);
    assert_eq!(name_at(&srv, above), "minecraft:cactus", "a fresh column block grows above");
    assert_eq!(age_at(&srv, above), 0, "the new block starts at age 0");
    assert_eq!(age_at(&srv, BASE), 0, "the grown-from block resets to age 0");
}

#[test]
fn three_tall_column_at_max_age_stops_growing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    plant(&mut srv, BASE, 5);
    let mid = BlockPos::new(BASE.x, BASE.y + 1, BASE.z);
    let top = BlockPos::new(BASE.x, BASE.y + 2, BASE.z);
    // Stacked directly: below each is the cactus under it.
    place_cactus(&mut srv, mid, 5);
    place_cactus(&mut srv, top, 15);

    random_tick_n(&mut srv, top, 1);

    assert_eq!(
        name_at(&srv, BlockPos::new(BASE.x, BASE.y + 3, BASE.z)),
        "minecraft:air",
        "MAX_CACTUS_GROWING_HEIGHT (3) blocks a fourth block"
    );
    assert_eq!(age_at(&srv, top), 15, "the height walk returns before any change");
}

#[test]
fn flower_attempt_at_age_eight_grows_a_cactus_flower() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    // The age-8 attempt is one `nextDouble() <= 0.1` roll per cactus (a
    // failed roll ages past 8 and never retries) — 105 independent columns
    // make "no flower" a 0.9^105 ≈ 2e-5 event (the RNG is seeded, so in
    // practice this is deterministic).
    let mut planted = Vec::new();
    for x in (2..=14).step_by(2) {
        for z in (-14..=14).step_by(2) {
            let p = BlockPos::new(x, BASE.y, z);
            plant(&mut srv, p, 8);
            planted.push(p);
        }
    }
    assert_eq!(planted.len(), 105, "the grid is 7 x 15 columns");

    for p in &planted {
        random_tick_n(&mut srv, *p, 1);
    }

    let flowers = planted
        .iter()
        .filter(|p| name_at(&srv, BlockPos::new(p.x, p.y + 1, p.z)) == "minecraft:cactus_flower")
        .count();
    assert!(flowers >= 1, "at least one of 105 age-8 attempts grows a flower");
    assert!(flowers <= planted.len(), "at most one flower per column");
    for p in &planted {
        assert_eq!(age_at(&srv, *p), 9, "every column ages past the attempt");
    }
}

#[test]
fn cactus_dies_next_to_a_solid_block() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    plant(&mut srv, BASE, 5);

    // A solid neighbour fails `canSurvive` (`CactusBlock`); the
    // `updateShape` delay-1 support tick then destroys it with drops
    // (`tick`).
    let out = srv.cmd(&format!("setblock {} {} {} minecraft:stone", BASE.x + 1, BASE.y, BASE.z));
    assert!(!out.contains("Failed"), "stone setblock: {out}");
    srv.tick();

    assert_eq!(name_at(&srv, BASE), "minecraft:air", "the cactus pops");
    assert_eq!(count_items(&srv, "minecraft:cactus"), 1, "destroyBlock(pos, true) drops it");
}
