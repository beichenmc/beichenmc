//! `beichen-seedmap` — fast CLI & AI-agent interface for the BeichenMC
//! exact Minecraft 26.4 Seed System.
//!
//! Every subcommand supports `--json` for structured agent/automation pipelines.

use std::path::PathBuf;
use std::time::Instant;

use beichen_seedmap::biome::{ALL_BIOMES, BiomeCategory, BiomeId};
use beichen_seedmap::render::{MapLayer, MapRenderConfig, write_png};
use beichen_seedmap::search::{
    FilterCondition, FilterPreset, SearchProgress, SeedFilter, default_step_for_radius,
};
use beichen_seedmap::structures::{ALL_STRUCTURES, StructureKind, StructureMask};
use beichen_seedmap::vanilla_engine::{
    VanillaWorldHandle, render_3d_vanilla_perspective, search_vanilla_seeds_with_config,
};
use beichen_seedmap::voxel3d::{Render3DConfig, SkyPreset};
use beichen_seedmap::{WorldgenConfig, WorldgenProfile, parse_seed};

fn usage() -> &'static str {
    concat!(
        "beichenbiomes-cli — Real Minecraft 26.4 Seed Map, Seed Finder & 3D Renderer\n",
        "(Powered by mc-worldgen: Exact Vanilla 26.4 default + optional Experimental Turbo & decoupled salt)\n",
        "\n",
        "GLOBAL FLAGS (accepted anywhere):\n",
        "  --profile <vanilla|turbo>         Worldgen profile: `vanilla` (default, 100% exact Vanilla 26.4)\n",
        "                                    or `turbo` (experimental fast approximation); alias `--engine`\n",
        "  --salt <hex|u64|text>             Optional decoupled private seed salt (falls back to\n",
        "                                    BEICHEN_WORLDGEN_SALT when omitted); works on both profiles\n",
        "\n",
        "COMMANDS:\n",
        "  sample   --seed <S> --x <X> --z <Z> [--y <Y>] [--json]\n",
        "  info     --seed <S> [--radius <R=1500>] [--step <N>] [--json]\n",
        "  locate   --seed <S> (--biome <B> [--y <Y>] | --structure <ST>) [--x 0] [--z 0] [--max-radius 4000] [--json]\n",
        "           Biomes default to the surface projection, or Y=0 for cave biomes.\n",
        "  search   [--preset <auto_uhc|open_arena|balanced_survival|structure_rich|alpine_peaks|any>]\n",
        "           [--radius <R=1500>] [--count <N=5>] [--start-seed <S=1>] [--max-candidates <M=10000>]\n",
        "           [--max-ocean-pct <P>] [--min-open-pct <P>] [--center-biome <B1,B2,...>]\n",
        "           [--forbid-center <B_or_cat,...>] [--require-structure <ST[:radius[:count]]>]\n",
        "           [--require-biome <B:min_pct>] [--filter-json <path_or_json>]\n",
        "           [--threads <T=0>] [--json]\n",
        "  render   --seed <S> --out <map.png> [--radius <R=1500>] [--size <PX=768>]\n",
        "           [--center-x 0] [--center-z 0] [--mode <shaded|biomes|height|continentalness|temperature|humidity|slime>]\n",
        "           [--structures] [--border <R>] [--grid] [--json]\n",
        "  render3d --seed <S> --out <view3d.png> [--x 0] [--z 0] [--y <auto>] [--distance 110]\n",
        "           [--yaw 42] [--pitch -32] [--chunks 6] [--width 1024] [--height 640]\n",
        "           [--y-cut 320] [--no-water] [--no-ao] [--sky <daylight|golden|twilight>] [--threads <T=0>] [--json]\n",
        "  presets  [--json]\n",
        "  bench    [--threads <T=0>] [--json]\n",
    )
}

fn extract_global_config(raw: &[String]) -> Result<(Vec<String>, WorldgenConfig), String> {
    let mut rest = Vec::with_capacity(raw.len());
    let mut profile = WorldgenProfile::Vanilla;
    let mut explicit_salt: Option<String> = None;
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--profile" | "--engine" | "--generator" => {
                i += 1;
                let v = raw
                    .get(i)
                    .ok_or("--profile needs `vanilla` or `turbo`")?;
                profile = WorldgenProfile::parse(v)?;
            }
            "--salt" => {
                i += 1;
                let v = raw
                    .get(i)
                    .ok_or("--salt needs a hex/u64/text value")?;
                explicit_salt = Some(v.clone());
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    let salt = WorldgenConfig::resolve_salt(explicit_salt.as_deref());
    Ok((rest, WorldgenConfig::new(profile, salt)))
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let (args, wg_config) = match extract_global_config(&raw_args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print!("{}", usage());
        return;
    }

    let res = match args[0].as_str() {
        "sample" => cmd_sample(&args[1..], wg_config),
        "info" => cmd_info(&args[1..], wg_config),
        "locate" => cmd_locate(&args[1..], wg_config),
        "search" => cmd_search(&args[1..], wg_config),
        "render" => cmd_render(&args[1..], wg_config),
        "render3d" => cmd_render3d(&args[1..], wg_config),
        "presets" => cmd_presets(&args[1..], wg_config),
        "bench" => cmd_bench(&args[1..], wg_config),
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage())),
    };

    if let Err(err) = res {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn parse_probe_y(value: Option<&String>) -> Result<i32, &'static str> {
    value
        .and_then(|s| s.parse().ok())
        .filter(|y| (-64..320).contains(y))
        .ok_or("--y needs a block height from -64 to 319")
}

fn cmd_sample(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut x = 0i32;
    let mut y = None;
    let mut z = 0i32;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--x" => {
                i += 1;
                x = args
                    .get(i)
                    .ok_or("--x needs value")?
                    .parse()
                    .map_err(|e| format!("--x: {e}"))?;
            }
            "--y" => {
                i += 1;
                y = Some(parse_probe_y(args.get(i))?);
            }
            "--z" => {
                i += 1;
                z = args
                    .get(i)
                    .ok_or("--z needs value")?
                    .parse()
                    .map_err(|e| format!("--z: {e}"))?;
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }
    let seed = seed.ok_or("--seed is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let mut col = handle.sample_column(x, z);
    if let Some(y) = y {
        col.biome = handle.biome_at(x, y, z);
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "seed": seed,
                "x": x,
                "y": y,
                "z": z,
                "biome": col.biome.short_name(),
                "minecraft_id": col.biome.minecraft_id(),
                "category": col.biome.category().name(),
                "surface_y": col.surface_y,
                "continentalness": col.continentalness,
                "temperature": col.temperature,
                "humidity": col.humidity,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}] seed={seed} pos=({x}, {}{z}) biome={} ({}) est_y={} cont={:.3} temp={:.3} humid={:.3}",
            handle.generator_label(),
            y.map(|y| format!("{y}, ")).unwrap_or_default(),
            col.biome.display_name(),
            col.biome.minecraft_id(),
            col.surface_y,
            col.continentalness,
            col.temperature,
            col.humidity,
        );
    }
    Ok(())
}

fn cmd_info(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut radius = 1500i32;
    let mut step: Option<i32> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--radius" => {
                i += 1;
                radius = args
                    .get(i)
                    .ok_or("--radius needs value")?
                    .parse()
                    .map_err(|e| format!("--radius: {e}"))?;
            }
            "--step" => {
                i += 1;
                step = Some(
                    args.get(i)
                        .ok_or("--step needs value")?
                        .parse()
                        .map_err(|e| format!("--step: {e}"))?,
                );
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }
    let seed = seed.ok_or("--seed is required")?;
    let step = step.unwrap_or_else(|| default_step_for_radius(radius));
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let m = handle.evaluate_metrics(radius, step);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "metrics": m,
            }))
            .unwrap()
        );
    } else {
        println!(
            "BeichenBiomes ({}) — Seed {} (radius ±{}b)",
            handle.generator_label(),
            m.seed,
            m.radius
        );
        println!(
            "  Origin (0,0) biome : {} ({})",
            m.origin_biome.display_name(),
            m.origin_biome.minecraft_id()
        );
        println!(
            "  Vanilla spawn      : ({}, {}, {})",
            m.spawn_point.0, m.spawn_point.1, m.spawn_point.2
        );
        println!("  Quality score      : {:.1} / 100", m.quality_score);
        println!(
            "  Coverage           : ocean {:.1}% | open {:.1}% | forest {:.1}% | mountain {:.1}% | snowy {:.1}% | river {:.1}%",
            m.ocean_pct, m.open_land_pct, m.forest_pct, m.mountain_pct, m.snowy_pct, m.river_pct
        );
        println!(
            "  Land biomes        : {} distinct (mean Y={:.1}, max Y={:.1})",
            m.distinct_land_biomes, m.mean_land_y, m.max_surface_y
        );
        println!("  Top biomes         :");
        for b in m.top_biomes.iter().take(8) {
            println!("    - {:<24} {:5.1}%", b.biome.display_name(), b.percent);
        }
        println!(
            "  Structures (±{}b)  : {} total",
            m.radius,
            m.structures.len()
        );
        for s in m.structures.iter().take(15) {
            println!(
                "    - {:<18} at ({:6}, {:4}, {:6}) [{}]",
                s.kind.display_name(),
                s.x,
                s.y,
                s.z,
                s.biome.short_name()
            );
        }
    }
    Ok(())
}

fn cmd_locate(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut biome: Option<BiomeId> = None;
    let mut structure: Option<StructureKind> = None;
    let mut x = 0i32;
    let mut y = None;
    let mut z = 0i32;
    let mut max_radius = 4000i32;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--biome" => {
                i += 1;
                let s = args.get(i).ok_or("--biome needs value")?;
                biome = Some(BiomeId::from_name(s).ok_or_else(|| format!("unknown biome '{s}'"))?);
            }
            "--structure" => {
                i += 1;
                let s = args.get(i).ok_or("--structure needs value")?;
                structure = Some(
                    StructureKind::from_name(s)
                        .ok_or_else(|| format!("unknown structure '{s}'"))?,
                );
            }
            "--x" => {
                i += 1;
                x = args
                    .get(i)
                    .ok_or("--x needs value")?
                    .parse()
                    .map_err(|e| format!("--x: {e}"))?;
            }
            "--z" => {
                i += 1;
                z = args
                    .get(i)
                    .ok_or("--z needs value")?
                    .parse()
                    .map_err(|e| format!("--z: {e}"))?;
            }
            "--y" => {
                i += 1;
                y = Some(parse_probe_y(args.get(i))?);
            }
            "--max-radius" => {
                i += 1;
                max_radius = args
                    .get(i)
                    .ok_or("--max-radius needs value")?
                    .parse()
                    .map_err(|e| format!("--max-radius: {e}"))?;
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }
    let seed = seed.ok_or("--seed is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    if let Some(target_b) = biome {
        let y = y.or_else(|| (target_b.category() == BiomeCategory::Cave).then_some(0));
        let probe = |x, z| match y {
            Some(y) => handle.biome_at(x, y, z),
            None => handle.sample_column(x, z).biome,
        };
        // Visit each point on the perimeter once, including all four corners.
        let mut found = (probe(x, z) == target_b).then_some((x, z, target_b));
        let step = 32i32;
        if found.is_none() {
            'rings: for r in (step..=max_radius).step_by(step as usize) {
                for s in (-r..r).step_by(step as usize) {
                    for (dx, dz) in [(s, -r), (-s, r), (-r, -s), (r, s)] {
                        if probe(x + dx, z + dz) == target_b {
                            found = Some((x + dx, z + dz, target_b));
                            break 'rings;
                        }
                    }
                }
            }
        }
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "generator": handle.generator_id(),
                    "profile": wg_config.profile.as_str(),
                    "salted": wg_config.is_salted(),
                    "seed": seed,
                    "query": target_b.minecraft_id(),
                    "found": found.map(|(fx, fz, b)| serde_json::json!({
                        "x": fx,
                        "y": y,
                        "z": fz,
                        "biome": b.short_name(),
                        "distance": (((fx - x) as f64).hypot((fz - z) as f64)).round() as i64,
                    }))
                }))
                .unwrap()
            );
        } else if let Some((fx, fz, b)) = found {
            let d = (((fx - x) as f64).hypot((fz - z) as f64)).round() as i64;
            println!(
                "Found {} at ({fx}, {}{fz}) — {d} blocks away",
                b.display_name(),
                y.map(|y| format!("{y}, ")).unwrap_or_default()
            );
        } else {
            println!(
                "No {} found within {max_radius} blocks",
                target_b.display_name()
            );
        }
        return Ok(());
    }
    if let Some(st) = structure {
        if y.is_some() {
            return Err("--y is only supported with --biome".into());
        }
        let mut all = handle.structures_in_rect(
            x - max_radius,
            z - max_radius,
            x + max_radius,
            z + max_radius,
            StructureMask::bit(st),
        );
        all.sort_by_key(|p| {
            let dx = (p.x - x) as i64;
            let dz = (p.z - z) as i64;
            dx * dx + dz * dz
        });
        let found = all.into_iter().next();
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "generator": handle.generator_id(),
                    "profile": wg_config.profile.as_str(),
                    "salted": wg_config.is_salted(),
                    "seed": seed,
                    "query": st.name(),
                    "found": found.map(|p| serde_json::json!({
                        "placement": p,
                        "distance": (((p.x - x) as f64).hypot((p.z - z) as f64)).round() as i64,
                    }))
                }))
                .unwrap()
            );
        } else if let Some(p) = found {
            let d = (((p.x - x) as f64).hypot((p.z - z) as f64)).round() as i64;
            println!(
                "Found {} at ({}, {}, {}) [{}] — {d} blocks away",
                p.kind.display_name(),
                p.x,
                p.y,
                p.z,
                p.biome.short_name()
            );
        } else {
            println!("No {} found within {max_radius} blocks", st.display_name());
        }
        return Ok(());
    }
    Err("either --biome or --structure is required".into())
}

fn cmd_search(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut preset = FilterPreset::AutoUhc;
    let mut preset_explicit = false;
    let mut radius = 1500i32;
    let mut count = 5usize;
    let mut start_seed = 1i64;
    let mut max_candidates = 500_000u64;
    let mut threads = 0usize;
    let mut json = false;
    let mut filter_json: Option<String> = None;
    let mut extra_conditions: Vec<FilterCondition> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--preset" => {
                i += 1;
                let s = args.get(i).ok_or("--preset needs value")?;
                preset =
                    FilterPreset::from_name(s).ok_or_else(|| format!("unknown preset '{s}'"))?;
                preset_explicit = true;
            }
            "--radius" => {
                i += 1;
                radius = args
                    .get(i)
                    .ok_or("--radius needs value")?
                    .parse()
                    .map_err(|e| format!("--radius: {e}"))?;
            }
            "--count" => {
                i += 1;
                count = args
                    .get(i)
                    .ok_or("--count needs value")?
                    .parse()
                    .map_err(|e| format!("--count: {e}"))?;
            }
            "--start-seed" => {
                i += 1;
                start_seed = parse_seed(args.get(i).ok_or("--start-seed needs value")?)?;
            }
            "--max-candidates" => {
                i += 1;
                max_candidates = args
                    .get(i)
                    .ok_or("--max-candidates needs value")?
                    .parse()
                    .map_err(|e| format!("--max-candidates: {e}"))?;
            }
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--max-ocean-pct" => {
                i += 1;
                let v: f32 = args
                    .get(i)
                    .ok_or("--max-ocean-pct needs value")?
                    .parse()
                    .map_err(|e| format!("--max-ocean-pct: {e}"))?;
                extra_conditions.push(FilterCondition::BiomeCoverage {
                    biomes: vec![],
                    categories: vec![BiomeCategory::Ocean],
                    min_pct: None,
                    max_pct: Some(v),
                });
            }
            "--min-open-pct" => {
                i += 1;
                let v: f32 = args
                    .get(i)
                    .ok_or("--min-open-pct needs value")?
                    .parse()
                    .map_err(|e| format!("--min-open-pct: {e}"))?;
                extra_conditions.push(FilterCondition::BiomeCoverage {
                    biomes: vec![],
                    categories: vec![
                        BiomeCategory::Plains,
                        BiomeCategory::Savanna,
                        BiomeCategory::Desert,
                    ],
                    min_pct: Some(v),
                    max_pct: None,
                });
            }
            "--center-biome" => {
                i += 1;
                let list = args
                    .get(i)
                    .ok_or("--center-biome needs comma-separated list")?;
                let mut biomes = Vec::new();
                for item in list.split(',') {
                    biomes.push(
                        BiomeId::from_name(item)
                            .ok_or_else(|| format!("unknown biome '{item}'"))?,
                    );
                }
                extra_conditions.push(FilterCondition::CenterBiomeAllow { biomes, radius: 64 });
            }
            "--forbid-center" => {
                i += 1;
                let list = args
                    .get(i)
                    .ok_or("--forbid-center needs comma-separated list")?;
                let mut biomes = Vec::new();
                let mut categories = Vec::new();
                for item in list.split(',') {
                    if let Some(b) = BiomeId::from_name(item) {
                        biomes.push(b);
                    } else if let Some(c) = BiomeCategory::from_name(item) {
                        categories.push(c);
                    } else {
                        return Err(format!("unknown biome or category '{item}'"));
                    }
                }
                extra_conditions.push(FilterCondition::CenterBiomeDeny {
                    biomes,
                    categories,
                    radius: 64,
                });
            }
            "--require-structure" => {
                i += 1;
                let spec = args
                    .get(i)
                    .ok_or("--require-structure needs ST[:radius[:count]]")?;
                let parts: Vec<&str> = spec.split(':').collect();
                let st = StructureKind::from_name(parts[0])
                    .ok_or_else(|| format!("unknown structure '{}'", parts[0]))?;
                let max_r = parts
                    .get(1)
                    .map(|s| {
                        s.parse::<i32>()
                            .map_err(|e| format!("structure radius: {e}"))
                    })
                    .transpose()?
                    .unwrap_or((radius * 2 / 3).max(500));
                let min_c = parts
                    .get(2)
                    .map(|s| {
                        s.parse::<usize>()
                            .map_err(|e| format!("structure count: {e}"))
                    })
                    .transpose()?
                    .unwrap_or(1);
                extra_conditions.push(FilterCondition::RequireStructure {
                    structure: st,
                    max_radius: max_r,
                    min_count: min_c,
                });
            }
            "--require-biome" => {
                i += 1;
                let spec = args.get(i).ok_or("--require-biome needs BIOME[:min_pct]")?;
                let parts: Vec<&str> = spec.split(':').collect();
                let b = BiomeId::from_name(parts[0])
                    .ok_or_else(|| format!("unknown biome '{}'", parts[0]))?;
                let min_pct = parts
                    .get(1)
                    .map(|s| s.parse::<f32>().map_err(|e| format!("min_pct: {e}")))
                    .transpose()?
                    .unwrap_or(1.0);
                extra_conditions.push(FilterCondition::BiomeCoverage {
                    biomes: vec![b],
                    categories: vec![],
                    min_pct: Some(min_pct),
                    max_pct: None,
                });
            }
            "--filter-json" => {
                i += 1;
                filter_json = Some(
                    args.get(i)
                        .ok_or("--filter-json needs file path or inline JSON")?
                        .clone(),
                );
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let mut filter = if let Some(fj) = filter_json {
        let text = if fj.trim_start().starts_with('{') {
            fj
        } else {
            std::fs::read_to_string(&fj).map_err(|e| format!("read {fj}: {e}"))?
        };
        serde_json::from_str::<SeedFilter>(&text).map_err(|e| format!("parse filter JSON: {e}"))?
    } else if !preset_explicit && !extra_conditions.is_empty() {
        SeedFilter {
            radius,
            sample_step: default_step_for_radius(radius),
            conditions: Vec::new(),
        }
    } else {
        preset.build_filter(radius)
    };
    filter.conditions.extend(extra_conditions);

    let progress = SearchProgress::new();
    let stats = search_vanilla_seeds_with_config(
        start_seed,
        &filter,
        count,
        max_candidates,
        threads,
        progress,
        wg_config,
    )?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": wg_config.profile.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "filter": filter,
                "stats": stats,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}{}] Searched {} seeds in {:.1} ms ({:.0} seeds/s) -> {} matches (radius ±{}b):",
            wg_config.profile.generator_id(),
            if wg_config.is_salted() { ", salted" } else { "" },
            stats.evaluated,
            stats.elapsed_ms,
            stats.seeds_per_sec,
            stats.matched,
            filter.radius
        );
        for (idx, m) in stats.matches.iter().enumerate() {
            println!(
                "  #{:<2} seed={:<12} score={:5.1} origin={:<18} ocean={:4.1}% open={:4.1}% forest={:4.1}% structs={}",
                idx + 1,
                m.seed,
                m.score,
                m.metrics.origin_biome.short_name(),
                m.metrics.ocean_pct,
                m.metrics.open_land_pct,
                m.metrics.forest_pct,
                m.metrics.structures.len(),
            );
        }
    }
    Ok(())
}

fn cmd_render(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut out: Option<PathBuf> = None;
    let mut radius = 1500i32;
    let mut size = 768usize;
    let mut center_x = 0.0f32;
    let mut center_z = 0.0f32;
    let mut layer = MapLayer::ShadedBiomes;
    let mut draw_structures = StructureMask::NONE;
    let mut border_radius: Option<i32> = None;
    let mut show_grid = false;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("--out needs path")?));
            }
            "--radius" => {
                i += 1;
                radius = args
                    .get(i)
                    .ok_or("--radius needs value")?
                    .parse()
                    .map_err(|e| format!("--radius: {e}"))?;
            }
            "--size" => {
                i += 1;
                size = args
                    .get(i)
                    .ok_or("--size needs value")?
                    .parse()
                    .map_err(|e| format!("--size: {e}"))?;
            }
            "--center-x" => {
                i += 1;
                center_x = args
                    .get(i)
                    .ok_or("--center-x needs value")?
                    .parse()
                    .map_err(|e| format!("--center-x: {e}"))?;
            }
            "--center-z" => {
                i += 1;
                center_z = args
                    .get(i)
                    .ok_or("--center-z needs value")?
                    .parse()
                    .map_err(|e| format!("--center-z: {e}"))?;
            }
            "--mode" => {
                i += 1;
                let s = args.get(i).ok_or("--mode needs value")?;
                layer = MapLayer::from_name(s).ok_or_else(|| format!("unknown mode '{s}'"))?;
            }
            "--structures" => draw_structures = StructureMask::ALL,
            "--border" => {
                i += 1;
                border_radius = Some(
                    args.get(i)
                        .ok_or("--border needs radius")?
                        .parse()
                        .map_err(|e| format!("--border: {e}"))?,
                );
            }
            "--grid" => show_grid = true,
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let seed = seed.ok_or("--seed is required")?;
    let out = out.ok_or("--out is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let bpp = (2.0 * radius as f32) / (size.max(64) as f32);
    let cfg = MapRenderConfig {
        width: size.max(64),
        height: size.max(64),
        center_x,
        center_z,
        blocks_per_pixel: bpp,
        layer,
        draw_structures,
        border_radius,
        show_grid,
        show_origin: true,
    };
    let t0 = Instant::now();
    let img = handle.render_map(&cfg);
    write_png(&out, &img).map_err(|e| format!("write {}: {e}", out.display()))?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "seed": seed,
                "out": out,
                "width": img.width,
                "height": img.height,
                "radius": radius,
                "layer": layer.name(),
                "elapsed_ms": ms,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}] Rendered {}x{} ({}) for seed {seed} (±{radius}b) to {} in {:.1} ms",
            handle.generator_label(),
            img.width,
            img.height,
            layer.name(),
            out.display(),
            ms
        );
    }
    Ok(())
}

fn cmd_render3d(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut seed: Option<i64> = None;
    let mut out: Option<PathBuf> = None;
    let mut cfg = Render3DConfig::default();
    let mut threads = 0usize;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_seed(args.get(i).ok_or("--seed needs value")?)?);
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("--out needs path")?));
            }
            "--x" => {
                i += 1;
                cfg.focus_x = args
                    .get(i)
                    .ok_or("--x needs value")?
                    .parse()
                    .map_err(|e| format!("--x: {e}"))?;
            }
            "--z" => {
                i += 1;
                cfg.focus_z = args
                    .get(i)
                    .ok_or("--z needs value")?
                    .parse()
                    .map_err(|e| format!("--z: {e}"))?;
            }
            "--y" => {
                i += 1;
                cfg.focus_y = Some(
                    args.get(i)
                        .ok_or("--y needs value")?
                        .parse()
                        .map_err(|e| format!("--y: {e}"))?,
                );
            }
            "--distance" => {
                i += 1;
                cfg.distance = args
                    .get(i)
                    .ok_or("--distance needs value")?
                    .parse()
                    .map_err(|e| format!("--distance: {e}"))?;
            }
            "--yaw" => {
                i += 1;
                cfg.yaw_deg = args
                    .get(i)
                    .ok_or("--yaw needs value")?
                    .parse()
                    .map_err(|e| format!("--yaw: {e}"))?;
            }
            "--pitch" => {
                i += 1;
                cfg.pitch_deg = args
                    .get(i)
                    .ok_or("--pitch needs value")?
                    .parse()
                    .map_err(|e| format!("--pitch: {e}"))?;
            }
            "--chunks" => {
                i += 1;
                cfg.chunk_radius = args
                    .get(i)
                    .ok_or("--chunks needs value")?
                    .parse()
                    .map_err(|e| format!("--chunks: {e}"))?;
            }
            "--width" => {
                i += 1;
                cfg.width = args
                    .get(i)
                    .ok_or("--width needs value")?
                    .parse()
                    .map_err(|e| format!("--width: {e}"))?;
            }
            "--height" => {
                i += 1;
                cfg.height = args
                    .get(i)
                    .ok_or("--height needs value")?
                    .parse()
                    .map_err(|e| format!("--height: {e}"))?;
            }
            "--y-cut" => {
                i += 1;
                cfg.voxel.y_cut = args
                    .get(i)
                    .ok_or("--y-cut needs value")?
                    .parse()
                    .map_err(|e| format!("--y-cut: {e}"))?;
            }
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--no-water" => cfg.voxel.show_water = false,
            "--no-ao" => cfg.voxel.ambient_occlusion = false,
            "--sky" => {
                i += 1;
                cfg.sky = match args
                    .get(i)
                    .ok_or("--sky needs value")?
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "day" | "daylight" => SkyPreset::Daylight,
                    "golden" | "sunset" | "golden_hour" => SkyPreset::GoldenHour,
                    "twilight" | "night" | "dusk" => SkyPreset::Twilight,
                    other => return Err(format!("unknown sky preset '{other}'")),
                };
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let seed = seed.ok_or("--seed is required")?;
    let out = out.ok_or("--out is required")?;
    let handle = VanillaWorldHandle::new_with_config(seed, wg_config)?;
    let t0 = Instant::now();
    let img = render_3d_vanilla_perspective(&handle, &cfg, threads)?;
    write_png(&out, &img).map_err(|e| format!("write {}: {e}", out.display()))?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "seed": seed,
                "out": out,
                "width": img.width,
                "height": img.height,
                "focus": [cfg.focus_x, cfg.focus_y, cfg.focus_z],
                "distance": cfg.distance,
                "yaw_deg": cfg.yaw_deg,
                "pitch_deg": cfg.pitch_deg,
                "chunk_radius": cfg.chunk_radius,
                "y_cut": cfg.voxel.y_cut,
                "sky": cfg.sky.display_name(),
                "elapsed_ms": ms,
            }))
            .unwrap()
        );
    } else {
        println!(
            "[{}] Rendered REAL 3D {}x{} for seed {seed} at ({:.0}, {:.0}) r={}ch y_cut={} to {} in {:.1} ms",
            handle.generator_label(),
            img.width,
            img.height,
            cfg.focus_x,
            cfg.focus_z,
            cfg.chunk_radius,
            cfg.voxel.y_cut,
            out.display(),
            ms
        );
    }
    Ok(())
}

fn cmd_presets(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let json = args.iter().any(|a| a == "--json");
    if json {
        let list: Vec<_> = FilterPreset::ALL
            .iter()
            .map(|p| {
                serde_json::json!({
                    "id": p.name(),
                    "display_name": p.display_name(),
                    "filter": p.build_filter(1500),
                })
            })
            .collect();
        let biomes: Vec<_> = ALL_BIOMES.iter().map(|b| b.short_name()).collect();
        let structures: Vec<_> = ALL_STRUCTURES.iter().map(|s| s.name()).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": wg_config.profile.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "presets": list,
                "biomes": biomes,
                "structures": structures,
            }))
            .unwrap()
        );
    } else {
        println!("Built-in filter presets ({}):", wg_config.profile.generator_id());
        for p in FilterPreset::ALL {
            println!("  - {:<20} {}", p.name(), p.display_name());
        }
    }
    Ok(())
}

fn cmd_bench(args: &[String], wg_config: WorldgenConfig) -> Result<(), String> {
    let mut threads = 0usize;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--threads" => {
                i += 1;
                threads = args
                    .get(i)
                    .ok_or("--threads needs value")?
                    .parse()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--samples" | "--search-seeds" => {
                i += 1; // kept for backward CLI compatibility
            }
            "--json" => json = true,
            other => return Err(format!("unknown flag '{other}'")),
        }
        i += 1;
    }

    let handle = VanillaWorldHandle::new_with_config(20260930, wg_config)?;
    // Warm one-time asset tables & thread-local BiomeSource so steady-state 2D render speed is measured cleanly.
    let _ = handle.sample_column(0, 0);
    let _ = handle.climate_sampler();
    let rcfg_pure = MapRenderConfig {
        width: 512,
        height: 512,
        blocks_per_pixel: 6.0,
        layer: MapLayer::ShadedBiomes,
        draw_structures: StructureMask::NONE,
        border_radius: Some(1500),
        show_grid: true,
        show_origin: true,
        ..Default::default()
    };
    let _ = handle.render_map(&rcfg_pure);
    let t0 = Instant::now();
    let img = handle.render_map(&rcfg_pure);
    let render_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let filter = FilterPreset::AutoUhc.build_filter(1500);
    let stats = search_vanilla_seeds_with_config(
        1,
        &filter,
        3,
        500,
        threads,
        SearchProgress::new(),
        wg_config,
    )?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "generator": handle.generator_id(),
                "profile": wg_config.profile.as_str(),
                "salted": wg_config.is_salted(),
                "render_512x512_ms": render_ms,
                "search_evaluated": stats.evaluated,
                "search_matched": stats.matched,
                "search_seeds_per_sec": stats.seeds_per_sec,
                "sink": img.rgba[0],
            }))
            .unwrap()
        );
    } else {
        println!(
            "BeichenBiomes Real-Vanilla Benchmark ({}):",
            handle.generator_label()
        );
        println!("  512x512 Shaded 5D map : {:.1} ms", render_ms);
        println!(
            "  Auto-UHC Seed search  : {:.1} seeds/s ({} eval -> {} matches in {:.1} ms)",
            stats.seeds_per_sec, stats.evaluated, stats.matched, stats.elapsed_ms
        );
    }
    Ok(())
}
