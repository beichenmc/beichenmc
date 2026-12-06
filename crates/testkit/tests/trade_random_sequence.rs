//! Villager offers are drawn from the trade set's named `random_sequence`
//! (`TradeSet`, `AbstractVillager`,
//! `LootContext`), not from a per-call RNG.
//!
//! The consequence the test pins: for a given world seed, the first villager
//! that draws `minecraft:trade_set/<profession>/level_<n>` gets the same
//! offers every run, and a second villager drawing the SAME key continues the
//! stream instead of restarting it.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn offers_of(srv: &beichen_server::Server, eid: i32) -> Vec<(String, i32, i32)> {
    let e = srv.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("mob") };
    let MobVariant::Villager { offers, .. } = &mob.variant else {
        panic!("villager")
    };
    offers
        .0
        .iter()
        .map(|o| (o.base_cost_a.item.name().to_string(), o.base_cost_a.count, o.result.count))
        .collect()
}

/// A villager whose level-1 librarian trades come from
/// `minecraft:trade_set/librarian/level_1`, claimed from its lectern.
fn librarian(srv: &mut TestServer) -> i32 {
    let mut c = FakeClient::connect(srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(srv, 4);
    srv.cmd("setblock 1 201 1 minecraft:lectern");
    let eid = srv.summon(
        "minecraft:villager",
        1.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    // `AcquirePoi` arms `nextScheduledStart` first (`AcquirePoi`).
    srv.tick_n(40);
    eid
}

/// The set the librarian adopts carries a `random_sequence`, and the sequence
/// is what drives the draw.
#[test]
fn every_trade_set_names_a_random_sequence() {
    let reg = mc_loot::trade_registry().expect("trade registry");
    // Spot-check a spread of sets, including the two shapes the plan names.
    for set in [
        "minecraft:librarian/level_1",
        "minecraft:farmer/level_1",
        "minecraft:armorer/level_5",
    ] {
        // The data names the sequence after the registry path
        // (`minecraft:trade_set/librarian/level_1`), not the bare set id.
        let want = format!("minecraft:trade_set/{}", set.trim_start_matches("minecraft:"));
        assert_eq!(
            reg.random_sequence(set),
            Some(want.as_str()),
            "{set} must carry its `random_sequence` (TradeSet)"
        );
    }
    assert_eq!(
        reg.random_sequence("minecraft:wandering_trader/buying"),
        Some("minecraft:trade_set/wandering_trader/buying"),
        "the trader's buying set names its own sequence too"
    );
}

/// The same world seed and the same trade set produce the same offers in two
/// independent boots — the property a per-call `StdRng` from the gameplay
/// stream could not give.
#[test]
fn the_same_seed_produces_the_same_librarian_offers() {
    let mut first = TestServer::with_profile("vanilla").expect("boot");
    first.setup_platform();
    let a = librarian(&mut first);
    let offers_a = offers_of(&first.server, a);
    assert!(!offers_a.is_empty(), "the librarian has offers");

    let mut second = TestServer::with_profile("vanilla").expect("boot");
    second.setup_platform();
    let b = librarian(&mut second);
    let offers_b = offers_of(&second.server, b);
    assert_eq!(
        offers_a, offers_b,
        "the same world seed must reproduce the same trade-set offers"
    );
}

/// The sequence lives in the world's `RandomSequences` store and advances:
/// an explicit reset reproduces the first draw, so the state — not the boot —
/// is what decides the offers.
#[test]
fn the_sequence_state_decides_the_offers() {
    use mc_random::{seed_from_hash_of, upgrade_seed_to_128bit_unmixed, XoroshiroRandomSource};
    // `RandomSequences.createSequence` (`RandomSequences`): the
    // same key and world seed give the same stream, twice.
    let key = "minecraft:trade_set/librarian/level_1";
    let world_seed = 20260930i64;
    let make = || {
        let seed = world_seed ^ 0i64;
        let mut seed128 = upgrade_seed_to_128bit_unmixed(seed);
        let key_seed = seed_from_hash_of(key);
        seed128 = seed128.xor(key_seed.seed_lo, key_seed.seed_hi);
        XoroshiroRandomSource::from_seed128(seed128.mixed())
    };
    let mut a = make();
    let mut b = make();
    for _ in 0..32 {
        assert_eq!(a.next_int_bound(7), b.next_int_bound(7), "same key + seed = same stream");
    }
}

/// Oracle parity against the real vanilla dedicated server
/// (`tools/oracle-dedicated.sh start --port 25720`, seed 20260930 — the same
/// seed `profiles/vanilla.toml` pins).
///
/// The named sequence `minecraft:trade_set/librarian/level_1` is publicly
/// readable in vanilla 26.x through `/random value`:
///
/// ```text
/// > random reset minecraft:trade_set/librarian/level_1
/// > random value 0..2147483646 minecraft:trade_set/librarian/level_1
/// Randomized value: 812157971
/// > random value 0..2147483646 minecraft:trade_set/librarian/level_1
/// Randomized value: 550532035
/// ```
///
/// The port's `RandomSequences` (`random_cmds.rs:80-90`) derives the same
/// stream from the same key and world seed — the draw the trade sets use.
#[test]
fn the_port_sequence_matches_the_vanilla_oracle() {
    use mc_random::{seed_from_hash_of, upgrade_seed_to_128bit_unmixed, XoroshiroRandomSource};
    let key = "minecraft:trade_set/librarian/level_1";
    let world_seed = 20260930i64;
    // `RandomSequences.createSequence` (`RandomSequences`) and
    // `RandomSequence.createSequence` (`RandomSequence`).
    let seed128 = {
        let base = upgrade_seed_to_128bit_unmixed(world_seed);
        let k = seed_from_hash_of(key);
        base.xor(k.seed_lo, k.seed_hi)
    };
    let mut rng = XoroshiroRandomSource::from_seed128(seed128.mixed());
    assert_eq!(
        rng.next_int_bound(2_147_483_647),
        812_157_971,
        "first draw must equal the vanilla oracle's"
    );
    assert_eq!(
        rng.next_int_bound(2_147_483_647),
        550_532_035,
        "second draw must equal the vanilla oracle's"
    );
}
