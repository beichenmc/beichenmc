//! `parity-probe path <resources> <cases.jsonl> <out.txt>` — the Rust side of the pathfinder harness
//! (`tools/parity/test_path_parity.py`; oracle `VanillaPathOracle.java`).
//!
//! Each case is one headless mob on a block grid: one `PathFinder` search to one target, then the path type of every cell of
//! a box around the mob (`WalkNodeEvaluator.getPathTypeStatic`, the evaluator's `getPathType` and the mob's
//! `getPathTypeOfMob`). The output is the oracle's, line for line: floats as their IEEE bits.

use std::fmt::Write as _;
use std::path::PathBuf;

use mc_ai::pathfinder::{
    AmphibiousNodeEvaluator, FlyNodeEvaluator, PathFinder, PathType, PathfindingContext, SwimNodeEvaluator,
    WalkNodeEvaluator, find_amphibious_path, find_swim_path, get_path_type_static,
};
use mc_ai::{GridWorld, PathMob};
use mc_data::math::{BlockPos, Vec3};
use serde_json::Value;

use crate::Facts;

pub fn main(args: &[String]) -> i32 {
    if args.len() != 5 {
        eprintln!("usage: parity-probe path <resources dir> <cases.jsonl> <out.txt>");
        return 2;
    }
    let facts = match Facts::load(&PathBuf::from(&args[2]).join("facts.json")) {
        Ok(facts) => facts,
        Err(error) => {
            eprintln!("parity-probe: {error}");
            return 2;
        }
    };
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            return 2;
        }
    };
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let _ = writeln!(out, "case {index}");
        match serde_json::from_str::<Value>(line) {
            Ok(case) => match run_case(&case, &facts) {
                Ok(text) => out.push_str(&text),
                Err(error) => {
                    let _ = writeln!(out, "error {error}");
                }
            },
            Err(error) => {
                let _ = writeln!(out, "error json {error}");
            }
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        return 2;
    }
    0
}

fn flag(case: &Value, key: &str) -> bool {
    case[key].as_bool().unwrap_or(false)
}

fn number(case: &Value, key: &str) -> Result<f64, String> {
    case[key].as_f64().ok_or_else(|| format!("no number {key}"))
}

fn vec3(value: &Value) -> Result<Vec3, String> {
    let v: Vec<f64> = value.as_array().into_iter().flatten().filter_map(|v| v.as_f64()).collect();
    let [x, y, z] = v[..] else { return Err("bad vector".into()) };
    Ok(Vec3::new(x, y, z))
}

fn block_pos(value: &Value) -> Result<BlockPos, String> {
    let v = vec3(value)?;
    Ok(BlockPos::new(v.x as i32, v.y as i32, v.z as i32))
}

/// The malus overrides each kind's constructor sets: `Guardian`, `Bee`, `Parrot`.
/// `VanillaPathOracle.constructorMalus` mirrors them.
fn constructor_malus(kind: &str, mob: &mut PathMob) {
    match kind {
        "guardian" => mob.set_pathfinding_malus(PathType::Water, 0.0),
        "bee" => {
            mob.set_pathfinding_malus(PathType::Fire, -1.0);
            mob.set_pathfinding_malus(PathType::Water, -1.0);
            mob.set_pathfinding_malus(PathType::WaterBorder, 16.0);
            mob.set_pathfinding_malus(PathType::Cocoa, -1.0);
            mob.set_pathfinding_malus(PathType::Fence, -1.0);
        }
        "parrot" => {
            mob.set_pathfinding_malus(PathType::FireInNeighbor, -1.0);
            mob.set_pathfinding_malus(PathType::Fire, -1.0);
            mob.set_pathfinding_malus(PathType::Cocoa, -1.0);
        }
        _ => {}
    }
}

fn run_case(case: &Value, facts: &Facts) -> Result<String, String> {
    let mut world = GridWorld::new();
    for cell in case["cells"].as_array().into_iter().flatten() {
        let ids: Vec<i64> = cell.as_array().into_iter().flatten().filter_map(|v| v.as_i64()).collect();
        let [x, y, z, sid] = ids[..] else { return Err("bad cell".into()) };
        let state = facts
            .our_state(sid as u32)
            .ok_or_else(|| format!("missing {}", facts.describe(sid as u32)))?;
        if !state.is_air() {
            world.blocks.insert((x as i32, y as i32, z as i32), state);
        }
    }

    // `Mob` as the navigation reads it: the kind's dimensions, step height and follow range (the case carries them; the
    // oracle prints the vanilla values in its `mob` line, so a wrong table entry is a mismatch).
    let bb_width = number(case, "bbw")? as f32;
    let bb_height = number(case, "bbh")? as f32;
    let step = number(case, "step")? as f32;
    let follow = number(case, "follow")?;
    let fall = case["fall"].as_i64().unwrap_or(3) as i32;
    let evaluator = case["evaluator"].as_str().unwrap_or("walk");
    let in_water = flag(case, "inWater");
    let in_lava = flag(case, "inLava");
    let mut mob = PathMob::default();
    mob.pos = vec3(&case["start"])?;
    mob.bb_width = bb_width;
    mob.bb_height = bb_height;
    mob.on_ground = flag(case, "onGround");
    mob.in_water = in_water;
    mob.in_lava = in_lava;
    mob.in_liquid = in_water || in_lava;
    mob.is_passenger = flag(case, "passenger");
    mob.max_up_step = step;
    mob.max_fall_distance = fall;
    mob.follow_range = follow;
    mob.can_stand_on_fluid = false;
    constructor_malus(case["kind"].as_str().unwrap_or(""), &mut mob);
    // `Entity.random` of the oracle's mob (`VanillaPathOracle.mob`, `mobSeed`).
    mob.path_random.set(mc_ai::random::LegacyRandom::new(case["mobSeed"].as_i64().unwrap_or(0)));

    let mut out = String::new();
    let _ = writeln!(
        out,
        "mob step={:08x} follow={:016x} fall={fall} bbw={:08x} bbh={:08x}",
        step.to_bits(),
        follow.to_bits(),
        bb_width.to_bits(),
        bb_height.to_bits()
    );

    // `PathNavigation.createPath` (`PathNavigation`): `floor(followRange * 16)` visited nodes and
    // `max(followRange, 16)` as the path length, the finder's multiplier applied inside `find_path`.
    let target = block_pos(&case["target"])?;
    let reach = case["reach"].as_i64().unwrap_or(0) as i32;
    let multiplier = number(case, "multiplier")? as f32;
    let max_visited = (follow * 16.0).floor() as i32;
    let max_length = (follow as f32).max(16.0);
    let breach = evaluator == "breach";
    let path = match evaluator {
        "amph" => find_amphibious_path(&world, &mob, &[target], max_length, reach, max_visited, multiplier),
        "swim" | "breach" => find_swim_path(&world, &mob, target, max_visited, max_length, reach, multiplier, breach),
        "fly" => {
            let mut eval = FlyNodeEvaluator::new();
            eval.walk.base.can_float = flag(case, "float");
            PathFinder::new(max_visited).find_path(&mut eval, &world, &mob, &[target], max_length, reach, multiplier)
        }
        _ => {
            let mut eval = WalkNodeEvaluator::new();
            eval.base.can_open_doors = flag(case, "doors");
            eval.base.can_float = flag(case, "float");
            eval.base.can_walk_over_fences = flag(case, "fences");
            PathFinder::new(max_visited).find_path(&mut eval, &world, &mob, &[target], max_length, reach, multiplier)
        }
    };
    match path {
        None => out.push_str("path null\n"),
        Some(path) => {
            let _ = writeln!(
                out,
                "path reached={} target={},{},{} dist={:08x} nodes={}",
                path.can_reach() as u8,
                path.target.x,
                path.target.y,
                path.target.z,
                path.dist_to_target.to_bits(),
                path.node_count()
            );
            for node in &path.nodes {
                let _ = writeln!(
                    out,
                    "node {},{},{} type={} cost={:08x}",
                    node.x,
                    node.y,
                    node.z,
                    node.path_type as u8,
                    node.cost_malus.to_bits()
                );
            }
        }
    }

    // The cells, read by an evaluator prepared on a copy of the mob (the amphibious malus overrides applied to the copy).
    let mut body = mob.clone();
    let mut walk = WalkNodeEvaluator::new();
    walk.base.can_open_doors = flag(case, "doors");
    walk.base.can_float = flag(case, "float");
    walk.base.can_walk_over_fences = flag(case, "fences");
    let mut amphibious = AmphibiousNodeEvaluator::new(false);
    let mut swim = SwimNodeEvaluator::new(breach);
    let mut fly = FlyNodeEvaluator::new();
    fly.walk.base.can_float = flag(case, "float");
    match evaluator {
        "amph" => {
            AmphibiousNodeEvaluator::prepare_malus(&mut body);
            amphibious.walk.prepare(&body);
        }
        "swim" | "breach" => swim.prepare(&body),
        "fly" => fly.prepare(&body),
        _ => walk.prepare(&body),
    }
    let from = mob.block_position();
    for x in from.x - 3..=from.x + 3 {
        for y in from.y - 2..=from.y + 3 {
            for z in from.z - 3..=from.z + 3 {
                let mut ctx = PathfindingContext::new(&world, from);
                let static_type = get_path_type_static(&mut ctx, x, y, z);
                let (cell_type, of_mob) = match evaluator {
                    "amph" => (
                        amphibious.walk.get_path_type(&world, x, y, z),
                        amphibious.walk.get_path_type_of_mob(&world, &body, x, y, z),
                    ),
                    "swim" | "breach" => {
                        let ty = swim.path_type_of_mob(&world, &body, x, y, z);
                        (ty, ty)
                    }
                    "fly" => (fly.get_path_type(&world, x, y, z), fly.walk.get_path_type_of_mob(&world, &body, x, y, z)),
                    _ => (walk.get_path_type(&world, x, y, z), walk.get_path_type_of_mob(&world, &body, x, y, z)),
                };
                let _ = writeln!(
                    out,
                    "cell {x},{y},{z} static={} type={} mob={}",
                    static_type as u8, cell_type as u8, of_mob as u8
                );
            }
        }
    }
    out.pop();
    out.push('\n');
    Ok(out)
}
