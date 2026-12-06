//! `parity-probe spawn <resources> <cases.jsonl> <out.txt>` — the Rust side of the natural-spawn differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaSpawnOracle.java`, `tools/parity/test_spawn_parity.py`).
//!
//! Each input line is one case with a `mode`:
//! - `cap`: the per-chunk mob cap (`LocalMobCapCalculator`, `LocalMobCapCalculator`) over the players
//!   (spectators left out, as `ChunkMap.getPlayersCloseForSpawning` does) with a list of `add` / `can` operations.
//! - `pos`: `NaturalSpawner.getRandomPosWithin` (`NaturalSpawner`) over one chunk's WORLD_SURFACE
//!   heightmap, primed with the case's first-available values, `draws` times from one `LegacyRandomSource`, then the
//!   RNG fingerprint.
//! - `dark`: `Monster.isDarkEnoughToSpawn` (`Monster`) for the sky/block light and dimension, then the RNG
//!   fingerprint.
//!
//! The probe calls the server's own spawner functions (`beichen_server::gameplay::spawning`); the light and heights
//! come in through the case, so no world is needed.
//!
//! - `structure`: the natural spawner's structure lookups (`NaturalSpawner.isInNetherFortressBounds`,
//!   `ChunkGenerator.getMobsAt`, `StructureManager.structureHasPieceAt`) over the chunk's real generated starts. The
//!   probe generates the chunk itself (`GenDriver`); the oracle rebuilds the starts from `spawn-geometry`'s dump, which
//!   lists the same live piece boxes. `spawn-geometry <requests> <out>` writes that dump for a scan of chunks.

use beichen_server::gameplay::spawning::{
    dark_enough_to_spawn, global_mob_cap, random_pos_within, LocalMobCapCalculator, MobCategory, PlayerSnapshot,
};
use beichen_world::dimension::DimensionSpec;
use mc_world::chunk::HeightRange;
use mc_world::heightmap::Heightmap;
use mc_data::math::{ChunkPos, Vec3};
use mc_random::LegacyRandomSource;
use mc_data::math::BlockPos;
use mc_worldgen::chunkgen::cache::unpack;
use mc_worldgen::chunkgen::{mobs_at, GenCache, GenDriver};
use mc_worldgen::mob_spawns::{weighted_random, SpawnerData};
use mc_worldgen::structure::registry;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// `Level.getMinY()` for the overworld (`dimension_type/overworld.json`).
const OVERWORLD_MIN_Y: i32 = -64;
/// `Heightmap` storage bits for the overworld's 384-tall columns (`ceillog2(384 + 1)`), 7 values per long.
const HEIGHT_BITS: usize = 9;
const VALUES_PER_LONG: usize = 64 / HEIGHT_BITS;

fn int(case: &Value, key: &str) -> Result<i32, String> {
    case.get(key).and_then(Value::as_i64).map(|v| v as i32).ok_or_else(|| format!("no {key}"))
}

fn category(name: &str) -> Result<MobCategory, String> {
    MobCategory::from_name(name).ok_or_else(|| format!("category {name}"))
}

fn run_cap(case: &Value) -> Result<String, String> {
    let mut players = Vec::new();
    for (eid, p) in case["players"].as_array().ok_or("no players")?.iter().enumerate() {
        if p["spectator"].as_bool().unwrap_or(false) {
            continue;
        }
        let x = p["x"].as_f64().ok_or("no x")?;
        let z = p["z"].as_f64().ok_or("no z")?;
        players.push(PlayerSnapshot {
            eid: eid as i32,
            pos: Vec3::new(x, 64.0, z),
            chunk: ChunkPos::new((x.floor() as i32) >> 4, (z.floor() as i32) >> 4),
            view_distance: 10,
            mob_counts: [0; 8],
        });
    }
    let mut calc = LocalMobCapCalculator::default();
    let mut out = String::new();
    for op in case["ops"].as_array().ok_or("no ops")? {
        let op = op.as_array().ok_or("op")?;
        let chunk = ChunkPos::new(
            op[1].as_i64().ok_or("cx")? as i32,
            op[2].as_i64().ok_or("cz")? as i32,
        );
        let cat = category(op[3].as_str().ok_or("category")?)?;
        match op[0].as_str().ok_or("op name")? {
            "add" => {
                calc.add_mob(chunk, cat, &players);
                out.push_str("add\n");
            }
            "can" => {
                let can = calc.can_spawn(cat, chunk, &players);
                out.push_str(&format!("can {}\n", can as i32));
            }
            other => return Err(format!("op {other}")),
        }
    }
    Ok(out.trim_end().to_string())
}

/// The WORLD_SURFACE heightmap the case describes: `first` holds the first-available Y per column (index
/// `x + z * 16`), stored as `firstAvailable - minY` in 9-bit slots, seven to a long (`SimpleBitStorage`).
fn world_surface(first: &[i32]) -> Result<Heightmap, String> {
    let mut raw = vec![0i64; 256usize.div_ceil(VALUES_PER_LONG)];
    for (i, &y) in first.iter().enumerate() {
        let stored = (y - OVERWORLD_MIN_Y) as i64;
        raw[i / VALUES_PER_LONG] |= stored << ((i % VALUES_PER_LONG) * HEIGHT_BITS);
    }
    let mut map = Heightmap::new(HeightRange::OVERWORLD);
    if !map.set_raw(&raw) {
        return Err("heightmap size".into());
    }
    Ok(map)
}

fn run_pos(case: &Value) -> Result<String, String> {
    let seed = case["seed"].as_i64().ok_or("seed")?;
    let chunk_xz = case["chunk"].as_array().ok_or("chunk")?;
    let chunk = ChunkPos::new(
        chunk_xz.first().and_then(Value::as_i64).ok_or("chunk x")? as i32,
        chunk_xz.get(1).and_then(Value::as_i64).ok_or("chunk z")? as i32,
    );
    let first: Vec<i32> = case["first"]
        .as_array()
        .ok_or("first")?
        .iter()
        .map(|v| v.as_i64().map(|v| v as i32).ok_or("first value"))
        .collect::<Result<_, _>>()?;
    if first.len() != 256 {
        return Err(format!("first has {} columns", first.len()));
    }
    let heightmap = world_surface(&first)?;
    let draws = int(case, "draws")?;
    let mut rng = LegacyRandomSource::new(seed);
    let mut out = String::new();
    for _ in 0..draws {
        let p = random_pos_within(OVERWORLD_MIN_Y, chunk, &heightmap, &mut rng);
        out.push_str(&format!("pos {} {} {}\n", p.x, p.y, p.z));
    }
    out.push_str(&format!("rng {}", rng.next_int_bound(1_000_000_007)));
    Ok(out)
}

/// `SpawnState.canSpawnForCategoryGlobal` (`NaturalSpawner`): the category's count is below its global cap.
fn run_global(case: &Value) -> Result<String, String> {
    let cat = category(case["category"].as_str().ok_or("category")?)?;
    let spawnable = int(case, "spawnable")?;
    let count = int(case, "count")?;
    let cap = global_mob_cap(cat.max_instances_per_chunk(), spawnable);
    Ok(format!("global {}", (count < cap) as i32))
}

fn run_dark(case: &Value) -> Result<String, String> {
    let seed = case["seed"].as_i64().ok_or("seed")?;
    let dim = case["dim"].as_str().ok_or("dim")?;
    let spec = match dim {
        "overworld" => DimensionSpec::for_dimension("minecraft:overworld"),
        "nether" => DimensionSpec::for_dimension("minecraft:the_nether"),
        "end" => DimensionSpec::for_dimension("minecraft:the_end"),
        other => return Err(format!("dim {other}")),
    };
    let sky = int(case, "sky")?;
    let block = int(case, "block")?;
    let thundering = case["thunder"].as_bool().ok_or("thunder")?;
    let mut rng = LegacyRandomSource::new(seed);
    // `LevelReader.getRawBrightness` = `max(blockLight, skyLight - darkening)` (LevelLightEngine); the
    // oracle's level has no sky darkening (`getSkyDarken() == 0`).
    let raw = |darkening: i32| block.max(sky - darkening);
    let dark = dark_enough_to_spawn(&spec, sky, block, thundering, 0, raw, &mut rng);
    Ok(format!("dark {} rng {}", dark as i32, rng.next_int_bound(1_000_000_007)))
}

fn run_case(case: &Value) -> Result<String, String> {
    match case["mode"].as_str().ok_or("no mode")? {
        "cap" => run_cap(case),
        "pos" => run_pos(case),
        "global" => run_global(case),
        "dark" => run_dark(case),
        "structure" => run_structure(case),
        other => Err(format!("unsupported mode {other}")),
    }
}

pub fn main(args: &[String]) {
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("case {index}\n"));
        match serde_json::from_str::<Value>(line) {
            Ok(case) => match run_case(&case) {
                Ok(block) => {
                    out.push_str(&block);
                    out.push('\n');
                }
                Err(error) => out.push_str(&format!("error {error}\n")),
            },
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}

/// `parity-probe spawn-geometry <requests.jsonl> <out.jsonl>`: the geometry the `structure` cases are built from. A
/// request is `{"seed", "dim", "radius", "chunks"}`: the chunks in the square of `radius` around the origin are scanned
/// nearest-first, and each one whose own starts include a structure with a spawn override is generated. Its output
/// line names every start its references reach: the start's chunk, the structure's override categories and the live
/// piece boxes (`PiecesContainer` after `postProcess`, the boxes `structureHasPieceAt` reads).
pub fn geometry_main(args: &[String]) {
    let text = match std::fs::read_to_string(&args[2]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[2]);
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(request) => match geometry(&request) {
                Ok(lines) => out.push_str(&lines),
                Err(error) => out.push_str(&format!("error {error}\n")),
            },
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[3], out) {
        eprintln!("parity-probe: {}: {error}", args[3]);
        std::process::exit(2);
    }
}

fn geometry(request: &Value) -> Result<String, String> {
    let seed = request["seed"].as_i64().ok_or("seed")?;
    let dim = request["dim"].as_str().ok_or("dim")?;
    let radius = request["radius"].as_i64().unwrap_or(32) as i32;
    let limit = request["chunks"].as_u64().unwrap_or(8) as usize;
    let mut ring: Vec<(i32, i32)> = (-radius..=radius).flat_map(|x| (-radius..=radius).map(move |z| (x, z))).collect();
    ring.sort_by_key(|&(x, z)| (x.abs().max(z.abs()), x, z));
    let mut out = String::new();
    let mut emitted = 0;
    for (x, z) in ring {
        if emitted == limit {
            break;
        }
        let chunk = ChunkPos::new(x, z);
        let line = with_world(seed, dim, |cache, driver| -> Result<Option<String>, String> {
            if !driver.started_structures(chunk).iter().any(|id| has_override(id)) {
                return Ok(None);
            }
            driver.generate(chunk).map_err(|e| format!("generate {chunk:?}: {e}"))?;
            Ok(Some(refs_line(seed, dim, cache, chunk)))
        })?;
        if let Some(line) = line {
            out.push_str(&line);
            emitted += 1;
        }
    }
    Ok(out)
}

thread_local! {
    /// One generator per (seed, dimension): a chunk a case names is generated once and read by every later case.
    static STRUCTURE_WORLDS: RefCell<HashMap<(i64, String), (Arc<GenCache>, GenDriver)>> = RefCell::new(HashMap::new());
}

fn with_world<R>(seed: i64, dim: &str, f: impl FnOnce(&Arc<GenCache>, &mut GenDriver) -> R) -> R {
    STRUCTURE_WORLDS.with(|worlds| {
        let mut worlds = worlds.borrow_mut();
        let (cache, driver) = worlds.entry((seed, dim.to_string())).or_insert_with(|| {
            let cache = Arc::new(GenCache::new(seed, false));
            let (min_y, height) = if dim == "nether" { (0, 256) } else { (-64, 384) };
            let driver = GenDriver::new(cache.clone(), dim, None, min_y, height);
            (cache, driver)
        });
        f(cache, driver)
    })
}

/// `StructureSettings.spawn_overrides`' category names for a structure id (`Structure`).
fn override_categories(id: &str) -> Vec<String> {
    registry::global()
        .structure(id)
        .map(|entry| entry.settings.spawn_overrides.iter().map(|(name, _)| name.clone()).collect())
        .unwrap_or_default()
}

fn has_override(id: &str) -> bool {
    !override_categories(id).is_empty()
}

/// One JSON line per chunk: every valid start its references name, deduplicated by (id, start chunk).
fn refs_line(seed: i64, dim: &str, cache: &GenCache, chunk: ChunkPos) -> String {
    let mut refs: Vec<(String, Vec<i64>)> = cache
        .with_references(chunk, |refs| refs.iter().map(|(id, keys)| (id.clone(), keys.clone())).collect::<Vec<_>>())
        .unwrap_or_default();
    refs.sort();
    let mut starts = Vec::new();
    let mut seen = HashSet::new();
    for (id, keys) in refs {
        for key in keys {
            let start_chunk = unpack(key);
            if !seen.insert((id.clone(), start_chunk.x, start_chunk.z)) {
                continue;
            }
            let Some(shell) = cache.shell(start_chunk) else { continue };
            let Some(start) = shell.starts.get(&id) else { continue };
            let start = start.lock();
            if !start.is_valid() {
                continue;
            }
            let pieces: Vec<Value> = start
                .piece_container
                .pieces()
                .iter()
                .map(|piece| {
                    let b = piece.live_bounding_box();
                    json!([b.min_x, b.min_y, b.min_z, b.max_x, b.max_y, b.max_z])
                })
                .collect();
            starts.push(json!({
                "id": id,
                "start": [start_chunk.x, start_chunk.z],
                "categories": override_categories(&id),
                "pieces": pieces,
            }));
        }
    }
    format!("{}\n", json!({"seed": seed, "dim": dim, "chunk": [chunk.x, chunk.z], "starts": starts}))
}

/// A JSON array of exactly `N` integers under `key`.
fn ints<const N: usize>(case: &Value, key: &str) -> Result<[i32; N], String> {
    let values = case[key].as_array().ok_or(format!("no {key}"))?;
    if values.len() != N {
        return Err(format!("{key} has {} values", values.len()));
    }
    let mut out = [0; N];
    for (slot, value) in out.iter_mut().zip(values) {
        *slot = value.as_i64().ok_or(format!("{key} value"))? as i32;
    }
    Ok(out)
}

/// One `structure` case: `NaturalSpawner.isInNetherFortressBounds` (the caller's floor flag, then `structure_at`),
/// `ChunkGenerator.getMobsAt` labelled by which start's override list answers, the weighted pick and the RNG
/// fingerprint, and `structureHasPieceAt` for every start in the case.
fn run_structure(case: &Value) -> Result<String, String> {
    let seed = case["seed"].as_i64().ok_or("seed")?;
    let dim = case["dim"].as_str().ok_or("dim")?;
    let [cx, cz] = ints::<2>(case, "chunk")?;
    let [x, y, z] = ints::<3>(case, "pos")?;
    let chunk = ChunkPos::new(cx, cz);
    let pos = BlockPos::new(x, y, z);
    let cat = category(case["category"].as_str().ok_or("category")?)?;
    let floor_nether = match case["floor"].as_str() {
        Some("nether_bricks") => true,
        Some("stone") => false,
        other => return Err(format!("floor {other:?}")),
    };
    let rng_seed = case["rng"].as_i64().ok_or("rng")?;
    let mut ids = Vec::new();
    for start in case["starts"].as_array().ok_or("starts")? {
        ids.push(start["id"].as_str().ok_or("start id")?.to_string());
    }
    ids.sort();
    ids.dedup();
    with_world(seed, dim, |cache, driver| -> Result<String, String> {
        driver.generate(chunk).map_err(|e| format!("generate {chunk:?}: {e}"))?;
        let fortress = cat == MobCategory::Monster && floor_nether && mobs_at::structure_at(cache, pos, "minecraft:fortress");
        let (label, list): (&str, &[SpawnerData]) = if fortress {
            ("fortress", mobs_at::mobs_at(cache, None, 0, cat, pos, true))
        } else {
            let list = mobs_at::get_mobs_at(cache, None, 0, cat, pos);
            // An empty list draws nothing either way, so it is the fallback label, as in the oracle.
            let label = if list.is_empty() {
                "biome"
            } else {
                ids.iter()
                    .find(|id| {
                        registry::global()
                            .structure(id.as_str())
                            .and_then(|entry| entry.settings.spawn_override(cat))
                            .is_some_and(|over| std::ptr::eq(over.spawns.as_ptr(), list.as_ptr()))
                    })
                    .map_or("biome", String::as_str)
            };
            (label, list)
        };
        let mut out = format!("fortress {}\nmobs {label}\n", fortress as i32);
        if label == "biome" {
            out.push_str("pick -\nrng -\n");
        } else {
            let mut rng = LegacyRandomSource::new(rng_seed);
            match weighted_random(list, &mut rng) {
                Some(entry) => out.push_str(&format!("pick {} {} {}\n", entry.type_name(), entry.min_count, entry.max_count)),
                None => out.push_str("pick none\n"),
            }
            out.push_str(&format!("rng {}\n", rng.next_int_bound(1_000_000_007)));
        }
        for id in &ids {
            let piece = driver.structure_piece_at(pos, &|name: &str| name == id.as_str());
            out.push_str(&format!("piece {id} {}\n", piece as i32));
        }
        Ok(out.trim_end_matches('\n').to_string())
    })
}
