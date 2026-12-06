//! A real generated village yields finalized mobs.
//!
//! `SinglePoolElement.getSettings` turns on `setFinalizeEntities(true)`
//! (`SinglePoolElement`), so `StructureTemplate.placeEntities` runs
//! `mob.finalizeSpawn(level, level.getCurrentDifficultyAt(...),
//! EntitySpawnReason.STRUCTURE, null)` for every mob a village template
//! carries (`StructureTemplate`). The protochunk then holds the
//! mob with the state that call wrote (`ProtoChunk.entities`,
//! `ProtoChunk`):
//!
//! - a villager carries `AssignProfessionWhenSpawned` (`Villager`,
//!   ) and the `random_spawn_bonus` FOLLOW_RANGE modifier
//!   (`Mob`) unless the template NBT already had it;
//! - an iron golem / cat is present and finalized the same way.
//!
//! Heavy (worldgen in a debug build is very slow): run with
//! `cargo test -p beichen-testkit --release --test village_worldgen -- --ignored`.

use std::sync::Arc;

use mc_data::math::ChunkPos;
use mc_worldgen::chunkgen::{cached_proto, GenCache, GenDriver};

/// The seeded overworld of `profiles/vanilla-generate.toml`.
const SEED: i64 = 20260930;

/// Generate a square of chunks around `center` and return every structure
/// entity the protochunks recorded.
fn generated_entities(center: ChunkPos, radius: i32) -> Vec<(String, mc_nbt::Compound)> {
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    let mut out = Vec::new();
    for dx in -radius..=radius {
        for dz in -radius..=radius {
            let pos = ChunkPos::new(center.x + dx, center.z + dz);
            driver.generate(pos).expect("generate");
            let proto = cached_proto(&cache, pos).expect("proto");
            for e in &proto.entities {
                out.push((e.type_id.clone(), e.nbt.clone().unwrap_or_default()));
            }
        }
    }
    out
}

/// Locate a plains village start with the generator's own search, then dump
/// the entities of its chunks.
#[test]
#[ignore = "worldgen: run release on the VM"]
fn generated_village_has_finalized_villagers_golem_and_cats() {
    // The village start for seed 20260930: the spawn-area search in the
    // locate test finds it (the nearest plains village within 100 chunks).
    let start = village_start();
    let center = ChunkPos::new(start.0 >> 4, start.2 >> 4);
    // A village is up to ~6 chunks across; 4 chunks of margin each way.
    let entities = generated_entities(center, 5);
    assert!(
        !entities.is_empty(),
        "the village near {start:?} must place at least one mob"
    );

    let mut villagers = 0;
    let mut golems = 0;
    let mut cats = 0;
    for (ty, nbt) in &entities {
        match ty.as_str() {
            "minecraft:villager" => {
                villagers += 1;
                // `Villager.finalizeSpawn` (`Villager`) flags a
                // STRUCTURE spawn; `Villager.addAdditionalSaveData`
                // writes the key only while it is set.
                assert_eq!(
                    nbt.get_bool("AssignProfessionWhenSpawned"),
                    Some(true),
                    "a generated village villager carries the STRUCTURE flag: {nbt:?}"
                );
                // `Mob.finalizeSpawn` merges the
                // `random_spawn_bonus` modifier into FOLLOW_RANGE.
                let has_bonus = nbt
                    .get_list("attributes")
                    .map(|l| {
                        l.iter().any(|t| {
                            t.as_compound()
                                .and_then(|c| c.get_list("modifiers"))
                                .is_some_and(|mods| {
                                    mods.iter().any(|m| {
                                        m.as_compound().and_then(|c| c.get_str("id"))
                                            == Some("minecraft:random_spawn_bonus")
                                    })
                                })
                        })
                    })
                    .unwrap_or(false);
                assert!(has_bonus, "the villager's finalizeSpawn wrote the spawn bonus: {nbt:?}");
            }
            "minecraft:iron_golem" => golems += 1,
            "minecraft:cat" => {
                cats += 1;
                // `Cat.finalizeSpawn` (`Cat`) picks a variant from
                // the registry and a sound variant.
                assert!(
                    nbt.get_str("variant").is_some(),
                    "a village cat carries its finalized variant: {nbt:?}"
                );
                assert!(
                    nbt.get_str("sound_variant").is_some(),
                    "a village cat carries its sound variant: {nbt:?}"
                );
            }
            _ => {}
        }
    }
    // Villages always bring villagers; the golem and cats depend on which
    // pieces the layout drew, so they are reported rather than required.
    assert!(
        villagers > 0,
        "a generated village has villagers (golems {golems}, cats {cats})"
    );
    eprintln!("village at {start:?}: {villagers} villagers, {golems} golems, {cats} cats");
}

/// The nearest `minecraft:village_plains` start to the origin, found with the
/// generator's own placement search (`ChunkGeneratorStructureState` +
/// `canCreateStructure`), so the test never guesses coordinates.
fn village_start() -> (i32, i32, i32) {
    use beichen_server::gameplay::maps::locate;
    let mut srv = beichen_testkit::TestServer::with_profile("vanilla-generate").expect("boot");
    let world = &srv.server.worlds.levels[srv.server.overworld().id.0 as usize].world;
    let generator = world.generator.as_ref().expect("seeded generator");
    let found = locate::find_nearest_map_structure(
        generator,
        &|_, _| false,
        mc_data::math::BlockPos::new(0, 64, 0),
        "minecraft:on_plains_village_maps",
        100,
        true,
    )
    .expect("a plains village within 100 chunks");
    let _ = &mut srv;
    assert_eq!(found.structure, "minecraft:village_plains");
    (found.pos.x, found.pos.y, found.pos.z)
}
