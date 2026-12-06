//! `cargo xtask density-dump <seed> <old-world> <out> <cx> <cz> [<cx> <cz> ...]`: the port's final
//! density per block of the given new chunks, with the old-generation blender of `--old-world`
//! (old_blend.rs), in the trace's format so `tools/worldgen-probe/blending/compare_density.py` can
//! compare it with the 26.3 server's `FD`/`FS` lines (NoiseBasedChunkGenerator.doFill hook).
//!
//! Lines: `FD x y z <f32 bits as signed decimal>` (the final density, before the aquifer) and
//! `FS x y z <namespaced block id>` (the block doFill places; air included).

use std::fmt::Write as _;
use std::path::Path;

use crate::old_blend::OldBlend;
use crate::Res;

pub fn density_dump(args: &[String]) -> Res<i32> {
    const USAGE: &str = "usage: density-dump <seed> <old-world> <out> <cx> <cz> [<cx> <cz> ...]";
    if args.len() < 5 || (args.len() - 3) % 2 != 0 {
        return Err(USAGE.into());
    }
    let seed: i64 = args[0].parse().map_err(|e| format!("seed: {e}"))?;
    let old_world = Path::new(&args[1]);
    let out_path = Path::new(&args[2]);
    let mut chunks = Vec::new();
    for pair in args[3..].chunks(2) {
        let cx: i32 = pair[0].parse().map_err(|e| format!("cx: {e}"))?;
        let cz: i32 = pair[1].parse().map_err(|e| format!("cz: {e}"))?;
        chunks.push((cx, cz));
    }
    let old = OldBlend::open(old_world)?;
    let rs = mc_worldgen::RandomState::create("minecraft:overworld", seed);
    // `BEICHEN_DENSITY_PATH=volume`: the final density through the volume path only (FD lines; no FS).
    let volume_path = std::env::var("BEICHEN_DENSITY_PATH").is_ok_and(|v| v == "volume");
    let mut text = String::new();
    for (cx, cz) in chunks {
        let blender = old.blender_at(cx, cz);
        if std::env::var("BEICHEN_DENSITY_PATH").is_ok_and(|v| v == "cells") {
            for ((ox, oy, oz), v) in mc_worldgen::chunk::final_density_cells(&rs, cx, cz, Some(&blender)) {
                let bits: Vec<String> = v.iter().map(|f| (f.to_bits() as i32).to_string()).collect();
                writeln!(text, "PCELL {ox} {oy} {oz} {}", bits.join(" ")).unwrap();
            }
            continue;
        }
        if volume_path {
            for (x, y, z, density) in mc_worldgen::chunk::final_density_volume(&rs, cx, cz, Some(&blender)) {
                writeln!(text, "FD {x} {y} {z} {}", density.to_bits() as i32).unwrap();
            }
            continue;
        }
        for (x, y, z, density, state) in mc_worldgen::chunk::final_density_blocks(&rs, cx, cz, Some(&blender)) {
            writeln!(text, "FD {x} {y} {z} {}", density.to_bits() as i32).unwrap();
            writeln!(text, "FS {x} {y} {z} {}", state.block().name()).unwrap();
        }
    }
    std::fs::write(out_path, text).map_err(|e| format!("{}: {e}", out_path.display()))?;
    println!("wrote density lines for {} chunk(s) to {}", (args.len() - 3) / 2, out_path.display());
    Ok(0)
}
