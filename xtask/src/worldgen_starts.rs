//! `cargo xtask worldgen-starts <seed> <cx0> <cz0> <cx1> <cz1>` — the port's structure starts
//! over an inclusive chunk rect of the overworld, for choosing the `worldgen-diff --rect` of a
//! structure (`tools/worldgen-probe/README.md`, "Structure rects").
//!
//! Starts come from `create_structures_in`, the `StructureCheck` path the fixture gate
//! `structure_start_positions_match_vanilla` compares with vanilla (`ChunkGenerator.createStructures`).
//! One `START <set> <structure> <cx> <cz> <pieces>` line per start on
//! stdout; the per-set placement counts and the total go to stderr.

use mc_worldgen::random_state::RandomState;
use mc_worldgen::structure::check::create_structures_in;
use mc_worldgen::structure::column::NoiseChunkGenerator;
use mc_worldgen::structure::registry;
use mc_worldgen::structure::HeightAccessor;

use crate::Res;

/// The overworld noise settings' height (`dimension/minecraft:overworld.json`).
const OVERWORLD_HEIGHT: HeightAccessor = HeightAccessor {
    min_y: -64,
    height: 384,
};

pub fn worldgen_starts(args: &[String]) -> Res<i32> {
    const USAGE: &str = "usage: worldgen-starts <seed> <cx0> <cz0> <cx1> <cz1>";
    let parse = |s: &String| -> Res<i64> { s.parse().map_err(|e| format!("{s}: {e}")) };
    if args.len() != 5 {
        return Err(USAGE.into());
    }
    let seed = parse(&args[0])?;
    let mut rect = [0i32; 4];
    for (slot, arg) in rect.iter_mut().zip(&args[1..]) {
        *slot = parse(arg)? as i32;
    }
    let preset = std::env::var("BEICHEN_STARTS_PRESET").unwrap_or_else(|_| "overworld".to_string());
    // `dimension/minecraft:the_end.json` and `the_nether.json`: min_y 0, height 128.
    let (settings_id, height) = match preset.as_str() {
        "end" => ("minecraft:end", HeightAccessor { min_y: 0, height: 128 }),
        "nether" => ("minecraft:nether", HeightAccessor { min_y: 0, height: 128 }),
        _ => ("minecraft:overworld", OVERWORLD_HEIGHT),
    };
    let registry = registry::global();
    let generator = NoiseChunkGenerator::from_preset(&preset);
    let mut rs = RandomState::create(settings_id, seed);
    if std::env::var("BEICHEN_STARTS_MODE").as_deref() == Ok("biome") {
        // One `BIOME cx cz <name>` line per chunk: the biome at block (16cx+8, Y, 16cz+8) through the generator's
        // biome source and climate sampler (the `BiomeManager`-free quart lookup).
        let by: i32 = std::env::var("BEICHEN_STARTS_Y").ok().and_then(|s| s.parse().ok()).unwrap_or(64);
        let sampler = mc_worldgen::climate::Sampler::from_router(rs.router());
        for cz in rect[1]..=rect[3] {
            for cx in rect[0]..=rect[2] {
                let name = generator.biome_source.get_noise_biome_name(cx * 4 + 2, by >> 2, cz * 4 + 2, &sampler);
                println!("BIOME {cx} {cz} {name}");
            }
        }
        return Ok(0);
    }
    let result = create_structures_in(
        registry,
        &generator,
        &mut rs,
        seed,
        (rect[0], rect[1], rect[2], rect[3]),
        height,
    );
    for row in &result.starts {
        println!(
            "START {} {} {} {} {}",
            row.set_id, row.structure_id, row.chunk_pos.x, row.chunk_pos.z, row.pieces
        );
        if std::env::var_os("BEICHEN_STARTS_PIECES").is_some() {
            for (i, b) in row.piece_boxes.iter().enumerate() {
                println!(
                    "PIECE {} {} {} {} {} {} {} {} {}",
                    row.chunk_pos.x, row.chunk_pos.z, i, b[0], b[1], b[2], b[3], b[4], b[5]
                );
            }
        }
    }
    for (set, claimed) in &result.checks {
        if *claimed != 0 {
            eprintln!("checks {set} {claimed}");
        }
    }
    eprintln!("{} starts", result.starts.len());
    Ok(0)
}
