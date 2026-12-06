//! Mob caps and the monster light gate — the numeric rules vanilla applies
//! per chunk, asserted at the same seams the spawner reads.
//!
//! - `MobCategory.getMaxInstancesPerChunk` gives 70/10/15/5/1 per category and
//!   `NaturalSpawner`'s global cap is `maxInstancesPerChunk * spawnableChunks
//!   / MAGIC_NUMBER(289)` (`NaturalSpawner`).
//! - `Monster.isDarkEnoughToSpawn` (`Monster`): the sky-light roll
//!   `skyLight > random.nextInt(32)` rejects, then the dimension's
//!   `monsterSpawnBlockLightLimit` (overworld 0, nether 15 → skipped).

use beichen_testkit::{FakeClient, TestServer};
use mc_worldgen::mob_spawns::MobCategory;

const N: &str = "Vill";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The vanilla per-chunk caps: MONSTER 70, CREATURE 10, AMBIENT 15,
/// WATER_CREATURE 5, MISC -1 (uncapped), and the rest 1-5
/// (`MobCategory`).
#[test]
fn the_per_chunk_category_caps_are_the_vanilla_numbers() {
    let expected = [
        (MobCategory::Monster, 70),
        (MobCategory::Creature, 10),
        (MobCategory::Ambient, 15),
        (MobCategory::Axolotls, 5),
        (MobCategory::UndergroundWaterCreature, 5),
        (MobCategory::WaterCreature, 5),
        (MobCategory::WaterAmbient, 20),
        (MobCategory::Misc, -1),
    ];
    for (category, want) in expected {
        assert_eq!(
            category.max_instances_per_chunk(),
            want,
            "{category:?}'s per-chunk cap"
        );
    }
}

/// The global cap scales with the spawnable chunk count over
/// `MAGIC_NUMBER = 289` (`NaturalSpawner`). The count is the `FixedPlayerDistanceChunkTracker(8)` of
/// `DistanceManager`: a fixed 17x17 box per player, whatever its view distance.
#[test]
fn the_global_cap_scales_with_spawnable_chunks() {
    let (srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let cap = beichen_server::gameplay::spawning::global_cap_for_category(
        &srv.server,
        level,
        MobCategory::Monster,
    );
    // One player's 17x17 tracker box is 289 spawnable chunks, so the cap is 70 * 289 / 289 = 70.
    assert_eq!(cap, 70, "the cap of one player is the full per-chunk 70 (got {cap})");
}

/// The monster light gate's dimension data: the overworld and the End have
/// `monster_spawn_block_light_limit = 0` (the block-light check runs), the
/// nether has 15 (the check is skipped — `Monster`).
#[test]
fn the_block_light_limit_is_per_dimension() {
    use beichen_world::dimension::DimensionSpec;
    let overworld = DimensionSpec::for_dimension("minecraft:overworld");
    let nether = DimensionSpec::for_dimension("minecraft:the_nether");
    let end = DimensionSpec::for_dimension("minecraft:the_end");
    assert_eq!(overworld.monster_spawn_block_light_limit, 0);
    assert_eq!(end.monster_spawn_block_light_limit, 0);
    assert_eq!(
        nether.monster_spawn_block_light_limit, 15,
        "the nether skips the block-light check"
    );
}
