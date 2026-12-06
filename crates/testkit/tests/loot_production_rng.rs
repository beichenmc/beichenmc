//! Production loot draws come from the world's named `RandomSequences`, as vanilla draws them: the table's
//! `random_sequence` is read through `LootContext.Builder.create` (`LootContext`), and an unseeded
//! `LootTable.getRandomItems(params)` (`BlockBehaviour`, `Block`) takes that stream, not a per-call RNG.
//!
//! Two properties pin it:
//! - the same world seed and the same actions give the same drops on two fresh servers;
//! - one gravel break draws the value `VanillaLootOracle` draws for the same world seed.

use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;
use beichen_world::random_sequences::{take_loot_stream, RandomSequences};
use mc_random::LegacyRandomSource;

/// Breaks `n` gravel blocks one at a time (`setblock … destroy`, the destroy drop path) and returns the stacks left on
/// the ground, sorted: the item entities' order is not part of the contract, their contents are.
fn gravel_breaks(srv: &mut TestServer, n: i32) -> Vec<String> {
    for x in 0..n {
        srv.cmd(&format!("setblock {x} 201 0 minecraft:gravel"));
        srv.cmd(&format!("setblock {x} 201 0 minecraft:air destroy"));
    }
    srv.tick_n(60);
    let mut drops: Vec<String> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(format!("{}x{}", stack.item.name(), stack.count)),
            _ => None,
        })
        .collect();
    drops.sort();
    drops
}

/// Two independent boots of the same profile (same world seed) with the same gravel breaks drop the same items.
#[test]
fn the_same_seed_and_actions_drop_the_same_items() {
    let mut first = TestServer::with_profile("vanilla").expect("boot");
    first.setup_platform();
    let a = gravel_breaks(&mut first, 48);

    let mut second = TestServer::with_profile("vanilla").expect("boot");
    second.setup_platform();
    let b = gravel_breaks(&mut second, 48);

    assert!(!a.is_empty(), "48 gravel breaks leave drops on the ground");
    assert_eq!(a, b, "the same world seed and actions must drop the same items");
}

/// One gravel break draws the first value of `minecraft:blocks/gravel`'s sequence for the world seed, through the same
/// selection the server makes (`take_loot_stream` = `Server::take_loot_stream`). The expected drop is the one
/// `VanillaLootOracle` produces for the block case `{"group": "block", "state": gravel, "world_seed": WORLD_SEED}`.
#[test]
fn a_gravel_break_draws_vanillas_sequence_value() {
    const WORLD_SEED: i64 = 9;
    // Oracle: `block` case, state `minecraft:gravel`, `world_seed` 9 → `drop {count:1,id:"minecraft:flint"}`; seed 9 is
    // chosen because its first draw takes gravel's 10 % flint branch, so a wrong stream would very likely drop gravel.
    const EXPECTED: &[&str] = &["minecraft:flintx1"];

    let state = mc_data::block::Block::from_name("minecraft:gravel").expect("gravel").default_state();
    let sequence = mc_loot::block_table_random_sequence(state);
    let mut store = RandomSequences::default();
    let mut stream = take_loot_stream(&mut store, WORLD_SEED, sequence.as_deref(), || LegacyRandomSource::new(0));
    let drops = mc_loot::block_drops(state, None, None, None, &mut stream.rng());
    let got: Vec<String> = drops.iter().map(|s| format!("{}x{}", s.item.name(), s.count)).collect();
    assert_eq!(got, EXPECTED, "the gravel draw must match VanillaLootOracle for world seed {WORLD_SEED}");
}
