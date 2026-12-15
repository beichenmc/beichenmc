//! Structure spawn lists reach the live spawner (`NaturalSpawner.mobsAt`,
//! `NaturalSpawner` + `ChunkGenerator.getMobsAt`,
//! `ChunkGenerator`) on a real `TestServer` with generated
//! nether/overworld terrain:
//!
//! - inside a generated nether-fortress piece whose floor is
//!   `minecraft:nether_bricks`, the monster list is
//!   `NetherFortressStructure.FORTRESS_ENEMIES` — blazes and wither skeletons
//!   (the UHC blaze-rod source);
//! - the nether-brick rule is what gates it: the same fortress position over a
//!   non-brick floor answers the biome list, and a nether-brick floor outside
//!   the fortress does too;
//! - a pillager outpost's `bounding_box: full` monster override gives pillagers;
//! - a swamp hut's `bounding_box: piece` overrides give witch (monster)
//!   and cat (creature) inside the hut piece;
//! - an ocean monument's `bounding_box: full` override gives guardians
//!   and turns axolotls/underground water creatures off inside it.
//!
//! The worldgen half (start parsing, weights, every structure's JSON) is
//! `crates/worldgen/tests/structure_spawns.rs`.

use std::path::{Path, PathBuf};

use beichen_server::gameplay::spawning::{self, MobCategory};
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use beichen_world::chunkgen::ChunkGenerator;
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::Identifier;
use mc_worldgen::structure::placement::{
    FrequencyReductionMethod, PlacementBase, RandomSpreadStructurePlacement, RandomSpreadType,
};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

/// The `test-nether-generate` level: overworld + nether, both generating.
fn nether_level(srv: &TestServer) -> LevelId {
    let nether = Identifier::new("minecraft", "the_nether");
    let idx = srv
        .server
        .worlds.levels
        .iter()
        .position(|l| l.dimension == nether)
        .expect("the nether is loaded");
    LevelId(idx as u8)
}

/// Generate `chunk` through the generator pool and wait for it: structure
/// references (what the spawner reads) exist only for generated chunks.
fn generate(generator: &ChunkGenerator, chunk: ChunkPos) {
    generator.request(chunk);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while generator.pending() > 0 {
        assert!(std::time::Instant::now() < deadline, "chunk {chunk:?} did not generate");
        generator.drain();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn names(list: &[mc_worldgen::mob_spawns::SpawnerData]) -> Vec<&'static str> {
    list.iter().map(|e| e.type_name()).collect()
}

/// `NaturalSpawner.mobsAt` for the monster category at `pos`.
fn monsters_at(srv: &TestServer, level: LevelId, pos: BlockPos) -> Vec<&'static str> {
    names(spawning::spawn_candidates_at(&srv.server, level, MobCategory::Monster, pos))
}

/// `NaturalSpawner.mobsAt` for an arbitrary category at `pos`.
fn candidates_at(
    srv: &TestServer,
    level: LevelId,
    category: MobCategory,
    pos: BlockPos,
) -> Vec<&'static str> {
    names(spawning::spawn_candidates_at(&srv.server, level, category, pos))
}

/// The potential chunks of a `random_spread` set over the spacing grid
/// `[-grid, grid]^2` for `seed` (`RandomSpreadStructurePlacement.
/// getPotentialStructureChunk`): the only chunks that can start the set's
/// structures, biome permitting.
fn random_spread_potential(
    seed: i64,
    spacing: i32,
    separation: i32,
    salt: i32,
    spread_type: RandomSpreadType,
    grid: i32,
) -> Vec<ChunkPos> {
    let placement = RandomSpreadStructurePlacement {
        base: PlacementBase {
            locate_offset: (0, 0, 0),
            frequency_reduction_method: FrequencyReductionMethod::Default,
            frequency: 1.0,
            salt,
            exclusion_zone: None,
        },
        spacing,
        separation,
        spread_type,
    };
    let mut chunks = Vec::new();
    for gx in -grid..=grid {
        for gz in -grid..=grid {
            chunks.push(placement.potential_chunk_in_grid(seed, gx, gz));
        }
    }
    chunks
}

/// A fortress piece position and its chunk: seed 20260930 starts a fortress at
/// chunk (38,-13) in the nether (`GenDriver::started_structures`).
fn fortress_pos(srv: &TestServer, level: LevelId) -> Option<BlockPos> {
    let generator = srv.server.level(level).world.generator.as_ref()?;
    let chunk = ChunkPos::new(38, -13);
    if !generator.started_structures(chunk).iter().any(|s| s == "minecraft:fortress") {
        return None;
    }
    generate(generator, chunk);
    let is_fortress = |name: &str| name == "minecraft:fortress";
    for x in (chunk.x << 4)..(chunk.x << 4) + 16 {
        for z in (chunk.z << 4)..(chunk.z << 4) + 16 {
            for y in 32..=120 {
                let pos = BlockPos::new(x, y, z);
                if generator.structure_piece_at(pos, &is_fortress) {
                    return Some(pos);
                }
            }
        }
    }
    None
}

/// Inside a generated fortress piece on a nether-brick floor, the monster list
/// is `FORTRESS_ENEMIES`: blaze and wither skeleton are both candidates, which
/// is what makes blaze rods obtainable in UHC.
#[test]
fn fortress_monsters_come_from_the_fortress_list() {
    let srv = TestServer::with_profile_dir("test-nether-generate", fixtures_dir())
        .expect("boot the nether profile");
    let nether = nether_level(&srv);
    let mut inside = fortress_pos(&srv, nether).expect("a fortress piece at chunk 38,-13");

    // `NaturalSpawner.isInNetherFortressBounds` needs a `NETHER_BRICKS` floor.
    // A fortress piece's interior floor is nether bricks; probe upwards from the
    // piece position for the first air block standing on them.
    let world = &srv.server.level(nether).world;
    let mut found = None;
    for dy in 0..=6 {
        let p = BlockPos::new(inside.x, inside.y + dy, inside.z);
        let below = BlockPos::new(p.x, p.y - 1, p.z);
        if world.block_state(below).block().name() == "minecraft:nether_bricks"
            && !world.block_state(p).physics().is_redstone_conductor
        {
            found = Some(p);
            break;
        }
    }
    // The probe position must itself be inside the fortress bounds (the brick
    // floor check uses `pos.below()`, the structure check `pos`).
    inside = found.unwrap_or(inside);
    let candidates = monsters_at(&srv, nether, inside);
    assert_eq!(
        candidates,
        vec![
            "minecraft:blaze",
            "minecraft:zombified_piglin",
            "minecraft:wither_skeleton",
            "minecraft:skeleton",
            "minecraft:magma_cube",
        ],
        "FORTRESS_ENEMIES for a monster position in the fortress at {inside:?}"
    );

    // The same position over a floor that is not nether bricks gets the biome
    // list: `isInNetherFortressBounds`'s `getBlockState(pos.below())` half is
    // what gates the fortress list (`NaturalSpawner`).
    let mut not_bricks = None;
    for dx in 0..16 {
        for dz in 0..16 {
            let p = BlockPos::new((inside.x & !15) + dx, inside.y, (inside.z & !15) + dz);
            let below = BlockPos::new(p.x, p.y - 1, p.z);
            if world.block_state(below).block().name() != "minecraft:nether_bricks" {
                not_bricks = Some(p);
                break;
            }
        }
        if not_bricks.is_some() {
            break;
        }
    }
    if let Some(off_bricks) = not_bricks {
        let list = monsters_at(&srv, nether, off_bricks);
        assert_ne!(
            list,
            candidates,
            "a floor without nether bricks at {off_bricks:?} must not use FORTRESS_ENEMIES"
        );
    }
}

/// A nether-brick floor outside every fortress piece does not select the
/// fortress list either: both halves of `isInNetherFortressBounds` are needed.
#[test]
fn nether_bricks_outside_the_fortress_keep_the_biome_list() {
    let mut srv = TestServer::with_profile_dir("test-nether-generate", fixtures_dir())
        .expect("boot the nether profile");
    let nether = nether_level(&srv);
    let generator = srv.server.level(nether).world.generator.as_ref().expect("generator");
    // The origin chunk starts nothing and is far from chunk (38,-13).
    let chunk = ChunkPos::new(0, 0);
    assert!(
        generator.started_structures(chunk).is_empty(),
        "seed 20260930 starts nothing at {chunk:?}"
    );
    generate(generator, chunk);

    // Make the chunk resident so the level has its biome palette.
    srv.server.level_mut(nether).world.request_load(chunk);
    srv.tick_until("the origin chunk of the nether", 2000, |s| {
        s.level(nether).world.chunk(chunk).is_some()
    });
    let pos = BlockPos::new(8, 64, 8);
    // 26.3 NATURAL_MOB_SPAWNS is a full-resolution attribute: the spawner reads
    // the zoomed `BiomeManager.getBiome` quart (EnvironmentAttributeSystem,
    // BiomeManager), not the unzoomed stored quart at `pos`.
    let seed = mc_worldgen::biome_manager::obfuscate_seed(srv.server.level(nether).world.level_dat.seed);
    let (qx, qy, qz) = mc_worldgen::biome_manager::zoom_quart(seed, pos.x, pos.y, pos.z);
    let biome = srv
        .server
        .level(nether)
        .world
        .biome_at(BlockPos::new(qx << 2, qy << 2, qz << 2))
        .expect("the resident chunk has a biome palette");
    let biome_list = names(
        mc_worldgen::mob_spawns::mob_spawns_for_biome(biome).mobs(MobCategory::Monster),
    );
    assert_eq!(
        monsters_at(&srv, nether, pos),
        biome_list,
        "no structure cover at {pos:?}: the biome list of {biome}"
    );
    // The nether-wastes list is what an overworld-fallback bug would hide: it
    // is the biome the position really is in, and it is not the fortress list.
    assert_ne!(biome_list, names(
        mc_worldgen::structure::structures::nether_fortress::fortress_enemies()
    ));
}

/// `NaturalSpawner.mobsAt` on the live server for an overworld pillager outpost (`bounding_box: full`; seed 20260930,
/// chunk 38,-114, the worldgen test's chunk): `spawn_candidates_at` resolves the generator's structure references and
/// answers the outpost's single pillager at a position inside one of its pieces, the same answer the worldgen
/// `mobs_at` tests pin for the generator alone. Generates the chunk, so the references exist.
#[test]
fn an_outpost_piece_on_the_live_server_lists_only_pillagers() {
    let srv = TestServer::with_profile_dir("test-generate", fixtures_dir())
        .expect("boot the overworld profile");
    let level = LevelId::OVERWORLD;
    let generator = srv.server.level(level).world.generator.as_ref().expect("a generating overworld");
    let chunk = ChunkPos::new(38, -114);
    assert!(
        generator.started_structures(chunk).iter().any(|s| s == "minecraft:pillager_outpost"),
        "seed 20260930 starts an outpost in {chunk:?}"
    );
    generate(generator, chunk);
    let is_outpost = |name: &str| name == "minecraft:pillager_outpost";
    let mut inside = None;
    'scan: for x in (chunk.x << 4)..(chunk.x << 4) + 16 {
        for z in (chunk.z << 4)..(chunk.z << 4) + 16 {
            for y in -64..=320 {
                let pos = BlockPos::new(x, y, z);
                if generator.structure_piece_at(pos, &is_outpost) {
                    inside = Some(pos);
                    break 'scan;
                }
            }
        }
    }
    let inside = inside.expect("an outpost piece in chunk 38,-114");
    assert_eq!(monsters_at(&srv, level, inside), vec!["minecraft:pillager"]);
}

/// A generated swamp hut piece on the live server answers the hut's
/// `bounding_box: piece` overrides: witch for monsters, cat for creatures
/// (`generator.started_structures` over the hut set's potential chunks for
/// the profile seed, swamp permitting).
#[test]
fn a_hut_piece_on_the_live_server_lists_a_witch_and_a_cat() {
    let srv = TestServer::with_profile_dir("test-generate", fixtures_dir())
        .expect("boot the overworld profile");
    let level = LevelId::OVERWORLD;
    let generator = srv.server.level(level).world.generator.as_ref().expect("a generating overworld");
    let seed = srv.server.level(level).world.level_dat.seed;
    // `swamp_huts` (`structure_set/swamp_huts.json`): spacing 32,
    // separation 8, salt 14357620, linear spread.
    let mut inside = None;
    'search: for chunk in random_spread_potential(seed, 32, 8, 14357620, RandomSpreadType::Linear, 10) {
        if !generator.started_structures(chunk).iter().any(|s| s == "minecraft:swamp_hut") {
            continue;
        }
        generate(generator, chunk);
        let is_hut = |name: &str| name == "minecraft:swamp_hut";
        for x in (chunk.x << 4)..(chunk.x << 4) + 16 {
            for z in (chunk.z << 4)..(chunk.z << 4) + 16 {
                for y in -64..=200 {
                    let pos = BlockPos::new(x, y, z);
                    if generator.structure_piece_at(pos, &is_hut) {
                        inside = Some(pos);
                        break 'search;
                    }
                }
            }
        }
    }
    let inside = inside.expect("a swamp hut piece within the scanned grid cells");
    assert_eq!(
        monsters_at(&srv, level, inside),
        vec!["minecraft:witch"],
        "the hut overrides monsters with a witch at {inside:?}"
    );
    assert_eq!(
        candidates_at(&srv, level, MobCategory::Creature, inside),
        vec!["minecraft:cat"],
        "and creatures with a cat at {inside:?}"
    );
}

/// A generated ocean monument on the live server answers its
/// `bounding_box: full` override: guardians for monsters, and nothing for
/// axolotls/underground water creatures (the empty overrides in
/// `structure/monument.json` turn those categories off inside it).
#[test]
fn a_monument_on_the_live_server_lists_only_guardians() {
    let srv = TestServer::with_profile_dir("test-generate", fixtures_dir())
        .expect("boot the overworld profile");
    let level = LevelId::OVERWORLD;
    let generator = srv.server.level(level).world.generator.as_ref().expect("a generating overworld");
    let seed = srv.server.level(level).world.level_dat.seed;
    // `ocean_monuments` (`structure_set/ocean_monuments.json`): spacing 32,
    // separation 5, salt 10387313, triangular spread. The 58x58 building is
    // rotated around the start, so piece coverage is scanned over the
    // generated neighbourhood, not just the start chunk.
    let mut inside = None;
    'search: for chunk in
        random_spread_potential(seed, 32, 5, 10387313, RandomSpreadType::Triangular, 10)
    {
        if !generator.started_structures(chunk).iter().any(|s| s == "minecraft:monument") {
            continue;
        }
        for dx in -4..=4 {
            for dz in -4..=4 {
                generate(generator, ChunkPos::new(chunk.x + dx, chunk.z + dz));
            }
        }
        let is_monument = |name: &str| name == "minecraft:monument";
        for x in (chunk.x << 4) - 64..(chunk.x << 4) + 80 {
            for z in (chunk.z << 4) - 64..(chunk.z << 4) + 80 {
                for y in 30..=70 {
                    let pos = BlockPos::new(x, y, z);
                    if generator.structure_piece_at(pos, &is_monument) {
                        inside = Some(pos);
                        break 'search;
                    }
                }
            }
        }
    }
    let inside = inside.expect("a monument piece within the scanned grid cells");
    assert_eq!(
        monsters_at(&srv, level, inside),
        vec!["minecraft:guardian"],
        "the monument overrides monsters with guardians at {inside:?}"
    );
    for category in [MobCategory::Axolotls, MobCategory::UndergroundWaterCreature] {
        assert!(
            candidates_at(&srv, level, category, inside).is_empty(),
            "the monument turns {category:?} off at {inside:?}"
        );
    }
}
