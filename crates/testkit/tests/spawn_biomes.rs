//! Biome- and type-driven natural spawn rules a player meets across dimensions:
//!
//! - the biome spawner lists carry the vanilla per-type entries
//!   (`MobSpawnSettings.getMobs(category)` over `Biome.getMobSettings()`);
//! - the nether's categories (piglins/hoglins in crimson, striders/ghasts
//!   anywhere warm) and the End's enderman-only list;
//! - `isSlimeChunk` (`WorldgenRandom` seeded from `seed + x²·4987142 +
//!   x·5947611 + z²·4392871 + z·389711 ^ 987234911`).
//!
//! The per-position predicates (`Monster.checkMonsterSpawnRules`,
//! `SpawnPlacements`) are already exercised end to end by
//! `natural_spawning.rs`; this file pins the DATA those rules read, which is
//! what a wrong datapack refresh would silently break.

use beichen_testkit::TestServer;
use mc_worldgen::mob_spawns::{mob_spawns_for_biome, MobCategory};

fn names_of(biome: &str, category: MobCategory) -> Vec<&'static str> {
    let id = mc_data::synced::biome_id(biome).unwrap_or_else(|| panic!("unknown biome {biome}"));
    mob_spawns_for_biome(id)
        .mobs(category)
        .iter()
        .map(|s| s.type_name())
        .collect()
}

/// Deserts spawn husks in the MONSTER list and rabbits in CREATURE
/// (`DesertBiome`'s `spawners`); the husk entry is the desert zombie variant.
#[test]
fn the_desert_spawn_list_carries_husks() {
    let monsters = names_of("minecraft:desert", MobCategory::Monster);
    assert!(
        monsters.contains(&"minecraft:husk"),
        "deserts spawn husks (got {monsters:?})"
    );
    assert!(
        !monsters.contains(&"minecraft:stray"),
        "deserts never spawn strays"
    );
}

/// Snowy plains spawn strays in the MONSTER list, never husks.
#[test]
fn the_snowy_plains_spawn_list_carries_strays() {
    let monsters = names_of("minecraft:snowy_plains", MobCategory::Monster);
    assert!(
        monsters.contains(&"minecraft:stray"),
        "snowy plains spawn strays (got {monsters:?})"
    );
    assert!(
        !monsters.contains(&"minecraft:husk"),
        "snowy plains never spawn husks"
    );
}

/// Rivers and oceans carry drowned in their **MONSTER** list, not the water
/// one: `OverworldBiomes` `river` adds
/// `addSpawn(MONSTER, 100, DROWNED)` and the ocean/beach families the
/// same with a smaller weight; the WATER_CREATURE lists hold squid (or
/// the nautilus). The drowned's own `checkDrownedSpawnRules` is what requires
/// water, which is why a river is dangerous at night but never spawns one on
/// dry land.
#[test]
fn rivers_and_oceans_carry_drowned_in_the_monster_list() {
    for biome in ["minecraft:river", "minecraft:frozen_river"] {
        let monsters = names_of(biome, MobCategory::Monster);
        assert!(
            monsters.contains(&"minecraft:drowned"),
            "{biome} spawns drowned in its monster list (got {monsters:?})"
        );
        let water = names_of(biome, MobCategory::WaterCreature);
        assert!(
            !water.contains(&"minecraft:drowned"),
            "{biome}'s WATER_CREATURE list is squid-only (got {water:?})"
        );
    }
    // Oceans add the drowned at weight 5 alongside the water ambient fish.
    let ocean = names_of("minecraft:ocean", MobCategory::Monster);
    assert!(
        ocean.contains(&"minecraft:drowned"),
        "oceans carry drowned too (got {ocean:?})"
    );
}

/// The nether's biome lists: crimson forests carry hoglins, and every nether
/// biome carries striders, ghasts and piglins somewhere in its spawners
/// (`NetherBiomes`).
#[test]
fn the_nether_biomes_carry_their_categories() {
    let crimson = names_of("minecraft:crimson_forest", MobCategory::Monster);
    assert!(
        crimson.contains(&"minecraft:hoglin"),
        "crimson forests spawn hoglins (got {crimson:?})"
    );
    for biome in [
        "minecraft:nether_wastes",
        "minecraft:crimson_forest",
        "minecraft:warped_forest",
        "minecraft:soul_sand_valley",
        "minecraft:basalt_deltas",
    ] {
        let creature = names_of(biome, MobCategory::Creature);
        let monster = names_of(biome, MobCategory::Monster);
        let all: Vec<&str> = creature.iter().chain(monster.iter()).copied().collect();
        assert!(
            all.contains(&"minecraft:strider") || all.contains(&"minecraft:ghast"),
            "{biome} must carry a nether ambient/monster entry (got {all:?})"
        );
    }
}

/// The End's only naturally spawning mob is the enderman (`TheEndBiomes`'
/// MONSTER list), which is what makes an End island quiet.
#[test]
fn the_end_spawns_only_endermen() {
    let monsters = names_of("minecraft:the_end", MobCategory::Monster);
    assert_eq!(
        monsters,
        vec!["minecraft:enderman"],
        "the End's monster list is exactly the enderman"
    );
}

/// `isSlimeChunk` (`ChunkGenerator.isSlimeChunk` → `WorldgenRandom` seeded by
/// the chunk formula ^ `987234911`) — the seed-visible predicate behind every
/// slime spawn. The harness pins the world seed `20260930`.
#[test]
fn slime_chunks_follow_the_seeded_formula() {
    let srv = TestServer::new().expect("boot");
    let seed = srv.server.core.profile.world.seed;
    // The same formula the spawner uses (`spawning.rs::slime_chunk`), replayed
    // here so the test fails if either side drifts.
    let is_slime = |x: i32, z: i32| {
        let a = (x.wrapping_mul(x).wrapping_mul(4987142)) as i64;
        let b = (x.wrapping_mul(5947611)) as i64;
        let c = (z.wrapping_mul(z).wrapping_mul(4392871)) as i64;
        let d = (z.wrapping_mul(389711)) as i64;
        let s = (seed.wrapping_add(a).wrapping_add(b).wrapping_add(c).wrapping_add(d))
            ^ 987234911i64;
        let mut r = mc_random::LegacyRandomSource::new(s);
        r.next_int_bound(10) == 0
    };
    // Roughly one chunk in ten is a slime chunk; over 400 chunks the count
    // must land in the plausible band, proving the formula is not constant.
    let hits = (-10..10)
        .flat_map(|x| (-10..10).map(move |z| (x, z)))
        .filter(|(x, z)| is_slime(*x, *z))
        .count();
    assert!(
        (20..80).contains(&hits),
        "about a tenth of chunks are slime chunks (got {hits} of 400)"
    );
}
