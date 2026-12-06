//! `ChunkGenerator.findNearestMapStructure` (`ChunkGenerator`) over the seeded
//! overworld (`profiles/vanilla.toml`, seed 20260930): the located start is a real start,
//! `createReference` records it on its chunk once, and a later search does not offer it again.
//! The record is the chunk's `structures.starts.<id>.references` (`World::structure_referenced`),
//! which survives a restart: see `structure_reference_survives_reopen` in beichen-world.
//!
//! Vanilla refs: `ChunkGenerator.getStructureGeneratingAt` / `tryAddReference`
//! (`ChunkGenerator`), `StructureStart.getMaxReferences` (`StructureStart`),
//! `StructureCheck.checkStart` / `canCreateStructure` (`StructureCheck`).
//!
//! The village search is the expensive case: every candidate village is a full jigsaw layout
//! (vanilla's `canCreateStructure`), so that test is release-only and ignored by default. The woodland
//! mansion search runs the same reference logic in debug.

use beichen_server::gameplay::maps::locate;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, ChunkPos};

/// The mansion map tag (`StructureTags.ON_WOODLAND_MANSION_MAPS`, `StructureTags`).
const MANSION_TAG: &str = "minecraft:on_woodland_mansion_maps";
/// The village tag every plains village belongs to (`StructureTags.ON_PLAINS_VILLAGE_MAPS`).
const VILLAGE_TAG: &str = "minecraft:on_plains_village_maps";

fn located_start_is_real_and_is_referenced_once(tag: &str) {
    // `vanilla-generate` runs the live generator with seed 20260930; the region-only `vanilla`
    // profile has no `world.generator`, so no structure starts are computed there.
    let mut srv = TestServer::with_profile("vanilla-generate").expect("boot");
    let from = BlockPos::new(0, 64, 0);
    let idx = srv.server.overworld().id.0 as usize;

    // Search 1 (`createReference`): the nearest start of the tag, and the reference it takes.
    let first = {
        let world = &srv.server.worlds.levels[idx].world;
        let generator = world.generator.as_ref().expect("the seeded overworld has a chunk generator");
        locate::find_nearest_map_structure(generator, &|c, s| world.structure_referenced(c, s), from, tag, 100, true)
            .expect("a start of the tag within 100 chunks of the spawn")
    };
    let pos = first.pos;
    let name = first.structure.clone();
    let chunk = ChunkPos { x: pos.x >> 4, z: pos.z >> 4 };
    assert!(
        srv.server.worlds.levels[idx].world.generator.as_ref().expect("generator").started_structures(chunk).contains(&name),
        "the located chunk {chunk:?} starts {name}"
    );
    assert_eq!(first.references, vec![(name.clone(), chunk)], "the search takes the reference of the start it returns");

    // `StructureManager.addReference`: the caller records each reference on its start's chunk.
    for (structure, c) in &first.references {
        srv.server.worlds.levels[idx].world.add_structure_reference(*c, structure);
    }
    assert!(srv.server.worlds.levels[idx].world.structure_referenced(chunk, &name), "the chunk records the reference");

    // `skipKnownStructures` (`createReference`) never hands the same start out twice.
    let again = {
        let world = &srv.server.worlds.levels[idx].world;
        let generator = world.generator.as_ref().expect("generator");
        locate::find_nearest_map_structure(generator, &|c, s| world.structure_referenced(c, s), from, tag, 100, true)
    };
    assert!(
        again.as_ref().is_none_or(|f| f.pos != pos),
        "the referenced start is not offered again, got {:?}",
        again.map(|f| f.pos)
    );

    // Without `createReference` the probe finds the same start and takes no reference.
    let probe = {
        let world = &srv.server.worlds.levels[idx].world;
        let generator = world.generator.as_ref().expect("generator");
        locate::find_nearest_map_structure(generator, &|c, s| world.structure_referenced(c, s), from, tag, 100, false)
            .expect("a probe finds a start")
    };
    assert_eq!((probe.pos, probe.structure), (pos, name), "a probe finds the same start");
    assert!(probe.references.is_empty(), "a probe takes no reference");
}

#[test]
fn woodland_mansion_start_is_real_and_is_referenced_once() {
    located_start_is_real_and_is_referenced_once(MANSION_TAG);
}

/// Release-only: the village candidates from spawn are full layouts (see the module doc). Run on
/// release builds with `--release --ignored`.
#[ignore = "worldgen-heavy: cold village search; run with --release --ignored"]
#[test]
fn plains_village_start_is_real_and_is_referenced_once() {
    located_start_is_real_and_is_referenced_once(VILLAGE_TAG);
}
