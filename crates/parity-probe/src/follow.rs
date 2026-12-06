//! `parity-probe follow <resources> <cases.jsonl> <out.txt>` — the Rust side of the path-follow harness
//! (`tools/parity/test_path_follow_parity.py`; oracle `VanillaFollowOracle.java`). Each case is one headless zombie or
//! skeleton: `moveTo` the target, then one navigation tick, one move-control tick and one jump-control tick, printed line
//! for line with the oracle (doubles and floats as their IEEE bits).

use std::fmt::Write as _;
use std::path::PathBuf;

use mc_ai::control::Controls;
use mc_ai::navigation::PathNavigation;
use mc_ai::{GridWorld, PathMob};
use mc_data::math::Vec3;
use serde_json::Value;

use crate::Facts;

pub fn main(args: &[String]) -> i32 {
    if args.len() != 5 {
        eprintln!("usage: parity-probe follow <resources dir> <cases.jsonl> <out.txt>");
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

fn number(case: &Value, key: &str) -> Result<f64, String> {
    case[key].as_f64().ok_or_else(|| format!("no number {key}"))
}

fn vec3(value: &Value) -> Result<Vec3, String> {
    let v: Vec<f64> = value.as_array().into_iter().flatten().filter_map(|v| v.as_f64()).collect();
    match v[..] {
        [x, y, z] => Ok(Vec3::new(x, y, z)),
        _ => Err("bad vec3".into()),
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

    // The mob the oracle builds (`VanillaPathOracle.mob`): the kind's dimensions, step height, follow range and the
    // movement speed of its `createAttributes()`, its on-ground flag and its yaw.
    let mut mob = PathMob::default();
    mob.pos = vec3(&case["start"])?;
    mob.bb_width = number(case, "bbw")? as f32;
    mob.bb_height = number(case, "bbh")? as f32;
    mob.on_ground = case["onGround"].as_bool().unwrap_or(false);
    mob.in_water = case["inWater"].as_bool().unwrap_or(false);
    mob.in_lava = case["inLava"].as_bool().unwrap_or(false);
    mob.in_liquid = mob.in_water || mob.in_lava;
    mob.is_passenger = case["passenger"].as_bool().unwrap_or(false);
    mob.max_up_step = number(case, "step")? as f32;
    mob.max_fall_distance = case["fall"].as_i64().unwrap_or(3) as i32;
    mob.follow_range = number(case, "follow")?;
    mob.movement_speed = number(case, "speedAttr")?;
    mob.y_rot = number(case, "yRot")? as f32;
    // `Mob.speed` starts at zero; only `MoveControl.tick` sets it.
    mob.speed = 0.0;
    mob.can_stand_on_fluid = false;

    // `GroundPathNavigation` with the mob's controls (`Mob.navigation`, `moveControl`, `jumpControl`).
    let mut nav = PathNavigation::ground(mob.follow_range);
    let mut controls = Controls::default();
    let target = number(case, "speed")?;
    let t: Vec<f64> = case["target"].as_array().into_iter().flatten().filter_map(|v| v.as_f64()).collect();
    let [tx, ty, tz] = t[..] else { return Err("bad target".into()) };
    let started = nav.move_to_xyz(&world, &mob, tx + 0.5, ty, tz + 0.5, target);

    let mut out = String::new();
    let _ = writeln!(out, "started {}", started as u8);

    // `Mob.serverAiStep`: the navigation, then the move control, then the jump control.
    nav.tick(&world, &mut mob, &mut controls);
    controls.move_control.tick(&world, &mut mob, &mut controls.jump_control);
    controls.jump_control.tick(&mut mob);

    let next = nav.path.as_ref().map_or(-1, |p| p.next_node_index as i64);
    let _ = writeln!(out, "nav done={} next={next}", nav.is_done() as u8);
    let m = &controls.move_control;
    let _ = writeln!(
        out,
        "move wanted={:016x},{:016x},{:016x} speed={:016x}",
        m.wanted_x.to_bits(),
        m.wanted_y.to_bits(),
        m.wanted_z.to_bits(),
        m.speed_modifier.to_bits()
    );
    let _ = writeln!(
        out,
        "mob speed={:08x} yrot={:08x} jump={}",
        mob.speed.to_bits(),
        mob.y_rot.to_bits(),
        mob.jumping as u8
    );
    Ok(out)
}
