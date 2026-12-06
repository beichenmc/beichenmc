//! `parity-probe entity_move <resources> <cases.jsonl> <out.txt>` — the Rust side of the entity-move differential
//! harness (`tools/parity/java/dev/beichen/parity/VanillaMoveOracle.java`, driver
//! `tools/parity/test_move_parity.py`).
//!
//! Each case drives `Entity.move(MoverType.SELF, delta)` for a few ticks through
//! `mc_physics::entity_move` on a `BlockGetter` over the case's own block map and
//! `WorldBorderState` (static or mid-lerp, advanced with `tick()` like the
//! oracle's `WorldBorder`). Position, delta movement and the collision flags
//! print per tick, every double as the 16 hex digits of its IEEE bits, so the
//! two outputs diff byte for byte.

use std::collections::HashMap;

use beichen_world::border::{BorderSettings, WorldBorderState};
use mc_data::block::{state_from_name_and_props, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_physics::{BorderBox, EntityMove};
use serde_json::Value;

fn bits(v: f64) -> String {
    format!("{:016x}", v.to_bits())
}

fn f64_of(case: &Value, key: &str) -> Result<f64, String> {
    case.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn flag(case: &Value, key: &str) -> bool {
    case.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn vec3_of(case: &Value, key: &str) -> Result<Vec3, String> {
    let v = case.get(key).and_then(Value::as_array).ok_or_else(|| format!("no vector {key}"))?;
    if v.len() != 3 {
        return Err(format!("vector {key} length {}", v.len()));
    }
    Ok(Vec3::new(
        v[0].as_f64().ok_or_else(|| format!("bad {key}[0]"))?,
        v[1].as_f64().ok_or_else(|| format!("bad {key}[1]"))?,
        v[2].as_f64().ok_or_else(|| format!("bad {key}[2]"))?,
    ))
}

/// The entity kinds the oracle allocates: `(w, h, step, gravity, air_drag, living)`.
fn entity_params(kind: &str) -> Result<(f64, f64, f64, f64, f64, bool), String> {
    // Width/height are the `EntityType` sizes (`EntityTypes`), step the
    // STEP_HEIGHT attribute default (`Attributes.STEP_HEIGHT`, 0.6 living),
    // gravity `getDefaultGravity` (`ItemEntity`, `AbstractBoat`,
    // `LivingEntity`, `Entity`), air drag
    // `getAirDrag` (`Entity`, `AbstractBoat`), and for a living entity
    // `computeModifiedFriction(0.98F, 1.0F)` (`LivingEntity`).
    let living_drag = f64::from(mc_physics::compute_modified_friction(0.98, 1.0));
    match kind {
        "zombie" => Ok((0.6_f32 as f64, 1.95_f32 as f64, 0.6, 0.08, living_drag, true)),
        "blaze" => Ok((0.6_f32 as f64, 1.8_f32 as f64, 0.6, 0.08, living_drag, true)),
        "item" => Ok((0.25, 0.25, 0.0, 0.04, 0.98_f32 as f64, false)),
        "boat" => Ok((1.375, 0.5625, 0.0, 0.04, 1.0, false)),
        "firework" => Ok((0.25, 0.25, 0.0, 0.0, 0.98_f32 as f64, false)),
        other => Err(format!("entity kind {other}")),
    }
}


struct MoveWorld {
    cells: HashMap<(i32, i32, i32), BlockState>,
    border: Option<BorderBox>,
}

impl mc_physics::BlockGetter for MoveWorld {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.cells
            .get(&(pos.x, pos.y, pos.z))
            .copied()
            .unwrap_or(BlockState::AIR)
    }
    fn collision_border(&self) -> Option<BorderBox> {
        self.border
    }
}

/// The case's border: a static size or a `lerpSizeBetween` advanced
/// `elapsed` ticks, centre and both sizes from the case.
fn border_of(case: &Value) -> Result<Option<BorderBox>, String> {
    let Some(b) = case.get("border").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let mut settings = BorderSettings::default();
    settings.center_x = f64_of(b, "center_x")?;
    settings.center_z = f64_of(b, "center_z")?;
    let mut state = WorldBorderState::from_settings(&settings);
    match b.get("lerp") {
        Some(lerp) if !lerp.is_null() => {
            let from = f64_of(lerp, "from")?;
            let to = f64_of(lerp, "to")?;
            let duration = lerp
                .get("duration")
                .and_then(Value::as_u64)
                .ok_or_else(|| "no lerp duration".to_string())?;
            // `WorldBorder.lerpSizeBetween(from, to, duration, gameTime)`
            // (`WorldBorder`); `elapsed` `tick()`s walk the
            // lerp the same way (`MovingBorderExtent.update`, `WorldBorder`).
            state.set_size(from);
            state.lerp_size_between(from, to, duration);
            for _ in 0..lerp
                .get("elapsed")
                .and_then(Value::as_u64)
                .ok_or_else(|| "no lerp elapsed".to_string())?
            {
                state.tick();
            }
        }
        _ => {
            state.set_size(f64_of(b, "size")?);
        }
    }
    Ok(Some(state.bounds()))
}

fn run_case(case: &Value) -> Result<String, String> {
    let kind = case.get("entity").and_then(Value::as_str).ok_or_else(|| "no entity".to_string())?;
    let (w, h, step, gravity, air_drag, living) = entity_params(kind)?;
    let pos = vec3_of(case, "pos")?;
    let mut st = EntityMove {
        pos,
        vel: vec3_of(case, "vel")?,
        half: Vec3::new(w / 2.0, h / 2.0, w / 2.0),
        step_height: step as f32,
        on_ground: flag(case, "on_ground"),
        horizontal_collision: false,
        vertical_collision: false,
        vertical_collision_below: false,
        minor_horizontal_collision: false,
        stuck_speed: vec3_of(case, "stuck").unwrap_or(Vec3::ZERO),
        // `makeStuckInBlock` resets the fall distance (`Entity.makeStuckInBlock`, Entity).
        fall_distance: if case.get("stuck").is_some() { 0.0 } else { case.get("fall").and_then(Value::as_f64).unwrap_or(0.0) },
        in_water: flag(case, "in_water"),
        descending: flag(case, "sneak"),
        suppressing_bounce: flag(case, "sneak"),
        entity_bounciness: case.get("bounciness").and_then(Value::as_f64).unwrap_or(0.0),
        gravity,
        air_drag,
        is_living: living,
        no_physics: flag(case, "no_physics"),
        can_stand_on_lava: false,
        main_support: None,
        on_ground_no_blocks: false,
        sync_position: false,
    };
    let mut cells = HashMap::new();
    if let Some(blocks) = case.get("blocks").and_then(Value::as_array) {
        for entry in blocks {
            let arr = entry.as_array().ok_or_else(|| "block entry".to_string())?;
            if arr.len() < 4 {
                return Err("block entry length".to_string());
            }
            let pos = BlockPos::new(
                arr[0].as_i64().ok_or_else(|| "block x".to_string())? as i32,
                arr[1].as_i64().ok_or_else(|| "block y".to_string())? as i32,
                arr[2].as_i64().ok_or_else(|| "block z".to_string())? as i32,
            );
            let name = arr[3].as_str().ok_or_else(|| "block name".to_string())?;
            let props: Vec<(&str, &str)> = match arr.get(4).and_then(Value::as_object) {
                Some(obj) => obj
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.as_str(), s)))
                    .collect(),
                None => Vec::new(),
            };
            let state = state_from_name_and_props(name, &props)
                .ok_or_else(|| format!("unknown block {name} {props:?}"))?;
            cells.insert((pos.x, pos.y, pos.z), state);
        }
    }
    let world = MoveWorld {
        cells,
        border: border_of(case)?,
    };
    let deltas = case
        .get("deltas")
        .and_then(Value::as_array)
        .ok_or_else(|| "no deltas".to_string())?;
    // `Entity.move(SELF, delta)` per tick (`Entity`), the entity state carried from tick to tick.
    let mut lines = String::new();
    lines.push_str(&format!(
        "params g={} drag={} step={} w={} h={}\n",
        bits(st.gravity),
        bits(st.air_drag),
        bits(f64::from(st.step_height)),
        bits(st.half.x * 2.0),
        bits(st.half.y * 2.0),
    ));
    for (tick, d) in deltas.iter().enumerate() {
        let v = d.as_array().ok_or_else(|| "delta vector".to_string())?;
        let delta = Vec3::new(
            v[0].as_f64().ok_or_else(|| "delta[0]".to_string())?,
            v[1].as_f64().ok_or_else(|| "delta[1]".to_string())?,
            v[2].as_f64().ok_or_else(|| "delta[2]".to_string())?,
        );
        mc_physics::entity_move(&mut st, delta, &world, &[]);
        lines.push_str(&format!(
            "t{tick} pos={},{},{} vel={},{},{} hc={} vc={} vb={} og={} fall={}\n",
            bits(st.pos.x),
            bits(st.pos.y),
            bits(st.pos.z),
            bits(st.vel.x),
            bits(st.vel.y),
            bits(st.vel.z),
            st.horizontal_collision as i32,
            st.vertical_collision as i32,
            st.vertical_collision_below as i32,
            st.on_ground as i32,
            bits(st.fall_distance),
        ));
    }
    Ok(lines.trim_end().to_string())
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe entity_move <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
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
                Ok(value) => out.push_str(&format!("{value}\n")),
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
