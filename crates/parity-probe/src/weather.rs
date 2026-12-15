//! `parity-probe weather <resources> <cases.jsonl> <out.txt>` — the Rust side of the weather differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaWeatherOracle.java`).
//!
//! A case is one saved `WeatherData` state, the level random's seed, the eased levels and a tick count. Every tick
//! runs `beichen_world::weather::advance` (`ServerLevel.advanceWeatherCycle`, `ServerLevel`) and then
//! `ease` (`ServerLevel`), and prints the row the oracle prints: the saved fields, the two levels as
//! float bits and the next long of the level random. Our `Level.random` is the legacy LCG the oracle seeds with
//! `LegacyRandomSource`, so the draw order of `Mth.randomBetweenInclusive` is compared as well.
//!
//! A case with `calls` is the precipitation family instead (`ServerLevel.tickPrecipitation`, `ServerLevel`):
//! the cells, the biome of every loaded chunk, the gamerules and the raining flag are set up by `super::build_level`;
//! each call runs `beichen_world::weather::tick_precipitation` on `[x, z]`, then prints the level random's next long and
//! the states of `window` (`[y0, y1]`) in that column, as `describe_ours` writes them.
//!
//! A case with `strikes` is the strike family (`ServerLevel.tickThunder` with the 1-in-100000 roll forced, see
//! `run_strike_case`): a real `TestServer` level, one chunk, each call strikes the chunk and prints the same row as
//! `VanillaWeatherOracle.runStrikes`.

use beichen_world::state::WeatherData;
use mc_random::LegacyRandomSource;
use mc_data::math::BlockPos;
use serde_json::Value;

use super::{build_level, describe_ours, Facts};

pub fn main(args: &[String]) -> i32 {
    if args.len() != 5 {
        eprintln!("usage: parity-probe weather <resources> <cases.jsonl> <out.txt>");
        return 2;
    }
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe weather: {}: {error}", args[3]);
            return 2;
        }
    };
    let facts = match Facts::load(std::path::Path::new(&args[2]).join("facts.json").as_path()) {
        Ok(facts) => facts,
        Err(error) => {
            eprintln!("parity-probe weather: {error}");
            return 2;
        }
    };
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        out.push_str(&format!("case {index}\n"));
        let result = match serde_json::from_str::<Value>(line) {
            Ok(mut case) if case.get("strikes").is_some() => run_strike_case(&mut case),
            Ok(case) if case.get("calls").is_some() => run_precipitation_case(&case, &facts),
            _ => run_case(line),
        };
        match result {
            Ok(rows) => out.push_str(&rows),
            Err(error) => out.push_str(&format!("error {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe weather: {}: {error}", args[4]);
        return 2;
    }
    0
}

fn run_case(line: &str) -> Result<String, String> {
    let f: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
    let int = |key: &str| -> Result<i32, String> {
        f[key].as_i64().map(|v| v as i32).ok_or_else(|| format!("missing {key}"))
    };
    let flag = |key: &str| -> Result<bool, String> { f[key].as_bool().ok_or_else(|| format!("missing {key}")) };
    let level = |key: &str| -> Result<f32, String> {
        f[key].as_f64().map(|v| v as f32).ok_or_else(|| format!("missing {key}"))
    };
    let seed = f["seed"].as_i64().ok_or("missing seed")?;
    let ticks = f["ticks"].as_u64().ok_or("missing ticks")?;
    let mut data = WeatherData {
        clear_weather_time: int("clear")?,
        rain_time: int("rain")?,
        thunder_time: int("thunder")?,
        raining: flag("raining")?,
        thundering: flag("thundering")?,
    };
    let mut rain = level("rainLevel")?;
    let mut thunder = level("thunderLevel")?;
    let (mut o_rain, mut o_thunder) = (rain, thunder);
    let mut rng = LegacyRandomSource::new(seed);
    let mut rows = String::new();
    for tick in 0..ticks {
        beichen_world::weather::advance(&mut data, &mut |bound| rng.next_int_bound(bound));
        beichen_world::weather::ease(&mut rain, &mut o_rain, &mut thunder, &mut o_thunder, &data);
        rows.push_str(&format!(
            "tick {tick} {} {} {} {} {} {} {} {}\n",
            data.clear_weather_time,
            data.thunder_time,
            data.rain_time,
            data.raining as i32,
            data.thundering as i32,
            rain.to_bits() as i32,
            thunder.to_bits() as i32,
            rng.next_long(),
        ));
    }
    Ok(rows)
}

/// The precipitation family: `ServerLevel.tickPrecipitation` on the case's column, one call per `calls` entry.
fn run_precipitation_case(case: &Value, facts: &Facts) -> Result<String, String> {
    let mut level = build_level(case, facts)?;
    if let Some(rules) = case["gamerules"].as_object() {
        for (rule, value) in rules {
            let value = value.as_i64().ok_or_else(|| format!("gamerule {rule}"))?;
            level.rule_overrides.insert(rule.clone(), value);
        }
    }
    let raining = case["raining"].as_bool().unwrap_or(false);
    if let Some(name) = case["biome"].as_str() {
        let id = mc_data::synced::biome_id(name).ok_or_else(|| format!("unknown biome {name}"))?;
        let radius = case["chunks"].as_i64().unwrap_or(3) as i32;
        let range = level.range;
        for cx in -radius..=radius {
            for cz in -radius..=radius {
                for qx in 0..4 {
                    for qz in 0..4 {
                        let mut qy = range.min_y >> 2;
                        let max_qy = range.max_y() >> 2;
                        while qy < max_qy {
                            level.world.set_biome_quart(cx * 4 + qx, qy, cz * 4 + qz, id);
                            qy += 1;
                        }
                    }
                }
            }
        }
    }
    let window = case["window"].as_array().ok_or("missing window")?;
    let [y0, y1] = [window[0].as_i64(), window[1].as_i64()];
    let (Some(y0), Some(y1)) = (y0, y1) else { return Err("bad window".into()) };
    let mut out = String::new();
    for (index, call) in case["calls"].as_array().into_iter().flatten().enumerate() {
        let xz: Vec<i64> = call.as_array().into_iter().flatten().filter_map(|v| v.as_i64()).collect();
        let [x, z] = xz[..] else { return Err("bad call".into()) };
        let (x, z) = (x as i32, z as i32);
        beichen_world::weather::tick_precipitation(&mut level, raining, BlockPos::new(x, 0, z));
        let next = level.ticks.random.next_long();
        out.push_str(&format!("call {index} {next}"));
        for y in y0..=y1 {
            out.push(' ');
            out.push_str(&describe_ours(level.world.block_state(BlockPos::new(x, y as i32, z))));
        }
        out.push('\n');
    }
    Ok(out)
}

use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use mc_data::math::Vec3;

/// The strike family: `ServerLevel.tickThunder` (`ServerLevel`) with the roll forced, on one chunk of a
/// real `TestServer` level. The cells are set and the lighting settled by ticks before the rods, copper, water and
/// mobs go in (the oracle has no ticks), then the level random and `randValue` are seeded as the oracle seeds them.
/// Each call strikes the chunk and reports the new bolt, if any (the bolts are not ticked: the oracle cannot tick them),
/// then prints the next long of the level random, the watched cells and each mob's health (`h<bits>` or `dead`).
fn run_strike_case(case: &mut Value) -> Result<String, String> {
    let mut srv = beichen_testkit::TestServer::new().map_err(|e| format!("boot: {e:#}"))?;
    srv.setup_platform();
    let lid = LevelId::OVERWORLD;
    let seed = case["seed"].as_i64().ok_or("missing seed")?;
    let rand_value = case["rand"].as_i64().ok_or("missing rand")? as i32;
    let raining = case["raining"].as_bool().ok_or("missing raining")?;
    let biome_name = case["biome"].as_str().ok_or("missing biome")?;
    let biome = mc_data::synced::biome_id(biome_name).ok_or_else(|| format!("unknown biome {biome_name}"))?;
    srv.cmd("difficulty easy");
    srv.cmd("fill 0 59 0 15 59 15 minecraft:stone");
    srv.cmd("fill 0 60 0 15 150 15 minecraft:air");
    srv.cmd("fill 0 151 0 15 210 15 minecraft:air");
    let (min_y, max_y) = {
        let spec = &srv.server.level(lid).spec;
        (spec.min_y, spec.max_y)
    };
    {
        let world = &mut srv.server.level_mut(lid).world;
        for qx in 0..4 {
            for qz in 0..4 {
                let mut qy = min_y >> 2;
                let max_qy = max_y >> 2;
                while qy < max_qy {
                    world.set_biome_quart(qx, qy, qz, biome);
                    qy += 1;
                }
            }
        }
    }
    place(&mut srv, &case["before"])?;
    srv.tick_n(2);
    // The oracle installs POIs from a TreeMap<BlockPos, ...> (Y, Z, X).
    // Set-bucket collisions retain installation order, even for equidistant rods.
    if let Some(after) = case["after"].as_array_mut() {
        after.sort_unstable_by_key(|b| (b[1].as_i64(), b[2].as_i64(), b[0].as_i64()));
    }
    place(&mut srv, &case["after"])?;
    let mut mobs = Vec::new();
    for m in case["mobs"].as_array().into_iter().flatten() {
        let at = |i: usize| m.get(i).and_then(Value::as_f64).ok_or("bad mob coordinates");
        mobs.push(srv.summon_eid("minecraft:zombie", at(0)?, at(1)?, at(2)?, "{}"));
    }
    {
        let level = srv.server.level_mut(lid);
        level.world.weather.raining = raining;
        level.world.weather.thundering = true;
        level.world_ticks = beichen_world::ticks::WorldTicks::with_seed(seed, rand_value);
    }
    let mut watch = Vec::new();
    for w in case["watch"].as_array().into_iter().flatten() {
        watch.push(coords3(w)?);
    }
    let mut out = String::new();
    for (index, call) in case["calls"].as_array().into_iter().flatten().enumerate() {
        let cx = call.get(0).and_then(Value::as_i64).ok_or("bad call")? as i32;
        let cz = call.get(1).and_then(Value::as_i64).ok_or("bad call")? as i32;
        let before: Vec<i32> = lightning_bolts(&srv.server, lid).iter().map(|bolt| bolt.0).collect();
        beichen_server::gameplay::thunder::strike_chunk(&mut srv.server, lid, mc_data::math::ChunkPos::new(cx, cz));
        let strike = match lightning_bolts(&srv.server, lid).into_iter().find(|bolt| !before.contains(&bolt.0)) {
            Some((_, pos)) => format!("{},{},{}", pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32),
            None => "none".to_string(),
        };
        let next = srv.server.level_mut(lid).world_ticks.random.next_long();
        out.push_str(&format!("call {index} {strike} {next}"));
        for [x, y, z] in &watch {
            out.push(' ');
            out.push_str(&describe_ours(srv.server.level(lid).world.block_state(BlockPos::new(*x, *y, *z))));
        }
        for &eid in &mobs {
            out.push(' ');
            out.push_str(&mob_token(&srv.server, eid));
        }
        out.push('\n');
    }
    Ok(out)
}

/// `setblock` for each `[x, y, z, name]` entry of a case list.
fn place(srv: &mut beichen_testkit::TestServer, blocks: &Value) -> Result<(), String> {
    for block in blocks.as_array().into_iter().flatten() {
        let [x, y, z] = coords3(block)?;
        let name = block.get(3).and_then(Value::as_str).ok_or("missing block name")?;
        srv.cmd(&format!("setblock {x} {y} {z} {name}"));
    }
    Ok(())
}

/// The first three integers of a JSON array.
fn coords3(value: &Value) -> Result<[i32; 3], String> {
    let at = |i: usize| value.get(i).and_then(Value::as_i64).map(|v| v as i32).ok_or("bad coordinates".to_string());
    Ok([at(0)?, at(1)?, at(2)?])
}

/// The bolts still in the level (`Lightning` entities that are not removed), with their positions.
fn lightning_bolts(server: &beichen_server::server::Server, level: LevelId) -> Vec<(i32, Vec3)> {
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Lightning { .. }))
        .map(|e| (e.eid, e.pos))
        .collect()
}

/// `LivingEntity.isAlive` (not removed, health above zero) as `h<health bits>`, or `dead`.
fn mob_token(server: &beichen_server::server::Server, eid: i32) -> String {
    match server.entity_of(eid) {
        Some(e) if !e.removed => match &e.data {
            EntData::Mob(m) if m.living.health > 0.0 && !m.living.dead => format!("h{}", m.living.health.to_bits() as i32),
            _ => "dead".to_string(),
        },
        _ => "dead".to_string(),
    }
}
