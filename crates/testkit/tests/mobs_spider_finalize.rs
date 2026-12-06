//! `Spider.finalizeSpawn` (`Spider`) on a spider that spawns: the 1% skeleton jockey
//! (`random.nextInt(100) == 0`), and on hard difficulty the effect roll on a fresh
//! group (`groupData == null`; `SpiderEffectsGroupData.setRandomEffect`).
//! `/summon` runs `finalizeSpawn` (`SummonCommand`). `CaveSpider` overrides it to return the
//! group alone (`CaveSpider`), so it gets neither.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_testkit::{FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "SpiderFinT";
const SPIDERS: usize = 1200;
const EFFECTS: [&str; 4] = [
    "minecraft:speed",
    "minecraft:strength",
    "minecraft:regeneration",
    "minecraft:invisibility",
];

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // Creative players are never targeted, so the summoned spiders stay passive.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Summon [`SPIDERS`] spiders on the platform and return their eids. The platform grid holds 841
/// cells, so the grid is walked more than once; the spiders stack where they overlap.
fn summon_spiders(srv: &mut TestServer) -> Vec<i32> {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let cells: Vec<(i32, i32)> = (-14..=14).flat_map(|z| (-14..=14).map(move |x| (x, z))).collect();
    for i in 0..SPIDERS {
        let (x, z) = cells[i % cells.len()];
        srv.cmd(&format!("summon minecraft:spider {x}.5 201.0 {z}.5"));
    }
    srv.tick_n(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:spider")
        .map(|e| e.eid)
        .collect()
}

/// The skeleton riding this spider, if the spider's jockey roll mounted one.
fn jockey_of(srv: &TestServer, spider: i32) -> Option<i32> {
    let passenger = *srv.server.entity_of(spider)?.passengers.first()?;
    let rider = srv.server.entity_of(passenger)?;
    (rider.kind.type_name() == "minecraft:skeleton" && rider.vehicle == Some(spider)).then_some(passenger)
}

/// The spider's effect names (`EFFECTS`) among its active effects.
fn effects_of(srv: &TestServer, spider: i32) -> Vec<&'static str> {
    let Some(e) = srv.server.entity_of(spider) else { return Vec::new() };
    let EntData::Mob(m) = &e.data else { return Vec::new() };
    EFFECTS
        .into_iter()
        .filter(|name| m.living.effects.contains_key(&health::effect_id(name)))
        .collect()
}

/// About one spider in a hundred rides a skeleton jockey (`Spider`). Over [`SPIDERS`]
/// summons the expected count is twelve; the bounds allow the spread of a fixed-seed run.
#[test]
fn about_one_spider_in_a_hundred_rides_a_skeleton_jockey() {
    let (mut srv, _c) = boot();
    let spiders = summon_spiders(&mut srv);
    assert_eq!(spiders.len(), SPIDERS, "every summon spawned a spider");
    let jockeys = spiders.iter().filter(|&&s| jockey_of(&srv, s).is_some()).count();
    assert!(
        (3..=25).contains(&jockeys),
        "skeleton jockeys on {SPIDERS} spiders: {jockeys}"
    );
}

/// The effect roll is hard-only (`Spider`): on normal difficulty no spider gets an
/// effect; on hard some do, each one of the four `setRandomEffect` effects, infinite.
#[test]
fn only_hard_difficulty_gives_spiders_a_permanent_effect() {
    let (mut srv, _c) = boot();
    let normal = summon_spiders(&mut srv);
    let normal_effects = normal.iter().filter(|&&s| !effects_of(&srv, s).is_empty()).count();
    assert_eq!(normal_effects, 0, "normal difficulty rolls no effect");

    srv.cmd("difficulty hard");
    let hard = summon_spiders(&mut srv);
    let with_effect: Vec<&'static str> = hard.iter().flat_map(|&s| effects_of(&srv, s)).collect();
    // `0.1 * specialMultiplier` (about 1.3% at this local difficulty): about fifteen of 1200 spiders.
    assert!(
        !with_effect.is_empty(),
        "hard difficulty gives some spiders an effect: {}",
        with_effect.len()
    );
    for &s in &hard {
        for name in effects_of(&srv, s) {
            let id = health::effect_id(name);
            let EntData::Mob(m) = &srv.server.entity_of(s).expect("spider").data else {
                panic!("not a mob")
            };
            assert_eq!(m.living.effects[&id].duration, -1, "{name} lasts for the spider's life");
        }
    }
}
