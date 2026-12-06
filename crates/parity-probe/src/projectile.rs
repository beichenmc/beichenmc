//! `parity-probe projectile <resources> <cases.jsonl> <out.txt>` — the Rust side of the projectile differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaProjectileOracle.java`, driver `tools/parity/test_projectile_parity.py`).
//!
//! Each case is one launch op on our `mc_rules::projectile` functions: the bow's draw curve (`power`), the crossbow's
//! charge (`crossbow_charge`), `shoot_from_rotation` for the arrow and the throwables (`from_rot`), the crossbow shot
//! vector and `shoot` (`crossbow_shot`), the riptide push (`riptide`) and the multishot fan (`multishot`). Floats are
//! printed as IEEE bits, so the two outputs diff byte for byte.
//!
//! The draws come from a `LegacyRandomSource` on the case seed, the stream vanilla's `RandomSource.create(seed)` gives
//! the projectile. `triangle` reads two `rand` doubles per draw, so [`JavaDoubles`] hands each one out as the
//! `nextDouble` of that stream; the output ends with the stream's next `nextDouble`, which catches a different draw count.

use std::collections::HashMap;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_physics::{FnGetter, Kinematics, StepKind};
use mc_random::LegacyRandomSource;
use mc_rules::projectile as proj;
use rand::RngCore;
use serde_json::Value;

/// The `nextDouble` stream of a `LegacyRandomSource` as a `rand` generator. `rand`'s `f64` takes the top 53 bits of
/// `next_u64` as the mantissa, so a `next_u64` that is `nextDouble * 2^53` shifted up 11 bits yields exactly that double.
struct JavaDoubles(LegacyRandomSource);

impl RngCore for JavaDoubles {
    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn next_u64(&mut self) -> u64 {
        ((self.0.next_double() * 9_007_199_254_740_992.0) as u64) << 11
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        for byte in dst {
            *byte = (self.next_u64() >> 56) as u8;
        }
    }
}

fn number(case: &Value, key: &str) -> Result<f64, String> {
    case.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn float(case: &Value, key: &str) -> Result<f32, String> {
    number(case, key).map(|v| v as f32)
}

fn hex32(v: f32) -> String {
    format!("{:08x}", v.to_bits())
}

fn hex64(v: f64) -> String {
    format!("{:016x}", v.to_bits())
}

fn dir(v: Vec3) -> String {
    format!("dx={} dy={} dz={}", hex64(v.x), hex64(v.y), hex64(v.z))
}

/// The shot's velocity, the rotation `Projectile.shoot` stores, and the stream's next `nextDouble`.
fn rotation_line(delta: Vec3, yaw: f32, pitch: f32, rng: &mut JavaDoubles) -> String {
    format!("value {} yaw={} pitch={} rng={}", dir(delta), hex32(yaw), hex32(pitch), hex64(rng.0.next_double()))
}

fn run_case(case: &Value) -> Result<String, String> {
    match case.get("op").and_then(Value::as_str).ok_or("no op")? {
        "power" => {
            let ticks = number(case, "ticks")? as i32;
            let pow = proj::bow_power_for_time(ticks);
            let release = proj::bow_release(ticks);
            Ok(format!(
                "value pow={} fire={} crit={}",
                hex32(pow),
                u8::from(release.is_some()),
                u8::from(release == Some(true))
            ))
        }
        "crossbow_charge" => {
            let qc = number(case, "qc")? as i32;
            let ticks = number(case, "ticks")? as i32;
            let duration = proj::crossbow_charge_duration(qc);
            let pow = proj::crossbow_power_for_time(ticks, qc);
            Ok(format!("value dur={duration} pow={}", hex32(pow)))
        }
        "from_rot" => {
            let seed = number(case, "seed")? as i64;
            let mut rng = JavaDoubles(LegacyRandomSource::new(seed));
            let x_rot = float(case, "x_rot")?;
            // `shooter.getYRot() + angle` (BowItem, the throwables' angle is zero).
            let y_rot = float(case, "y_rot")? + float(case, "angle")?;
            let known = case.get("known").and_then(Value::as_array).ok_or("no known")?;
            let known_x = known.first().and_then(Value::as_f64).ok_or("no known x")? as f32 as f64;
            let known_z = known.get(1).and_then(Value::as_f64).ok_or("no known z")? as f32 as f64;
            let on_ground = case.get("on_ground").and_then(Value::as_bool).unwrap_or(true);
            let (delta, yaw, pitch) = proj::shoot_from_rotation(
                x_rot,
                y_rot,
                float(case, "offset")?,
                float(case, "pow")?,
                float(case, "uncertainty")?,
                Vec3::new(known_x, 0.0, known_z),
                on_ground,
                false,
                &mut rng,
            );
            Ok(rotation_line(delta, yaw, pitch, &mut rng))
        }
        "crossbow_shot" => {
            let seed = number(case, "seed")? as i64;
            let mut rng = JavaDoubles(LegacyRandomSource::new(seed));
            let aim = proj::crossbow_shot_vector(float(case, "x_rot")?, float(case, "y_rot")?, float(case, "angle")?);
            let delta = proj::shoot(aim, float(case, "pow")?, float(case, "uncertainty")?, &mut rng);
            let (yaw, pitch) = proj::shot_rotation(delta);
            Ok(rotation_line(delta, yaw, pitch, &mut rng))
        }
        "riptide" => {
            let launch = proj::riptide_push(float(case, "x_rot")?, float(case, "y_rot")?, float(case, "strength")?);
            // `Entity.push` adds to the player's zero velocity (`0.0 + v`, so a negative zero stays positive).
            Ok(format!("value {}", dir(Vec3::new(0.0 + launch.x, 0.0 + launch.y, 0.0 + launch.z))))
        }
        "multishot" => {
            let count = number(case, "count")? as usize;
            let angles = proj::multishot_angles(count, float(case, "max_angle")?);
            let text: Vec<String> = angles.into_iter().map(hex32).collect();
            Ok(format!("value angles={}", text.join(",")))
        }
        "flight" => flight(case),
        other => Err(format!("op {other}")),
    }
}

/// One `[x, y, z]` of exact f64 bits (hex strings, the oracle's `bits`).
fn bits_vec3(case: &Value, key: &str) -> Result<Vec3, String> {
    let parts = case.get(key).and_then(Value::as_array).ok_or_else(|| format!("no {key}"))?;
    let bits = |i: usize| -> Result<f64, String> {
        let text = parts.get(i).and_then(Value::as_str).ok_or_else(|| format!("no {key}[{i}]"))?;
        u64::from_str_radix(text, 16).map(f64::from_bits).map_err(|e| format!("{key}[{i}]: {e}"))
    };
    Ok(Vec3::new(bits(0)?, bits(1)?, bits(2)?))
}

fn int_of(cell: &[Value], i: usize) -> Result<i64, String> {
    cell.get(i).and_then(Value::as_i64).ok_or_else(|| format!("no cell[{i}]"))
}

/// A flight case (`flight`): `step_raycast`, the projectile step the server runs for every projectile kind, over the
/// case's cells, one line per tick in the oracle's format. Arrows and throwables face as `proj::facing` says (arrows
/// along the tick-start movement, throwables along the movement after the step); a throwable stops at its first block
/// hit, where vanilla discards it.
fn flight(case: &Value) -> Result<String, String> {
    let kind = case.get("kind").and_then(Value::as_str).ok_or("no kind")?;
    let mut cells: HashMap<BlockPos, BlockState> = HashMap::new();
    for cell in case.get("cells").and_then(Value::as_array).ok_or("no cells")? {
        let cell = cell.as_array().ok_or("cell")?;
        let at = BlockPos::new(int_of(cell, 0)? as i32, int_of(cell, 1)? as i32, int_of(cell, 2)? as i32);
        let state = BlockState::from_id(int_of(cell, 3)? as u16).ok_or("state id")?;
        cells.insert(at, state);
    }
    let getter = FnGetter(|pos: BlockPos| cells.get(&pos).copied().unwrap_or(BlockState::AIR));
    // The `Kinematics` literal of the server's projectile step (entities.rs), per kind.
    let (type_name, step_kind, water_inertia) = match kind {
        "arrow" => ("minecraft:arrow", StepKind::Arrow, None),
        "trident" => ("minecraft:trident", StepKind::Arrow, Some(0.99_f32)),
        "snowball" => ("minecraft:snowball", StepKind::Throwable, None),
        "egg" => ("minecraft:egg", StepKind::Throwable, None),
        "pearl" => ("minecraft:ender_pearl", StepKind::Throwable, None),
        "splash" => ("minecraft:splash_potion", StepKind::Potion, None),
        other => return Err(format!("kind {other}")),
    };
    let arrow_like = matches!(kind, "arrow" | "trident");
    let half = Kinematics::default_half_extents(type_name);
    let feet = bits_vec3(case, "pos")?;
    let mut k = Kinematics {
        pos: Vec3::new(feet.x, feet.y + half.y, feet.z),
        vel: bits_vec3(case, "delta")?,
        step_height: 0.0,
        on_ground: case.get("on_ground").and_then(Value::as_bool).ok_or("no on_ground")?,
        half,
        in_ground: case.get("in_ground").and_then(Value::as_bool).ok_or("no in_ground")?,
        tick_count: 0,
        gravity_override: None,
        acceleration_power: 0.0,
        water_inertia_override: water_inertia,
        no_physics: false,
        kind: step_kind,
    };
    let mut x_rot = float(case, "x_rot")?;
    let mut y_rot = float(case, "y_rot")?;
    let ticks = number(case, "ticks")? as usize;
    let mut lines = Vec::with_capacity(ticks);
    // The entity's `random` (vanilla draws it unseeded; the oracle seeds it with `RandomSource.create(seed)`).
    let mut fall_rng = LegacyRandomSource::new(number(case, "seed")? as i64);
    // `Entity.wasTouchingWater` starts false: the fluid interaction has not run yet (`Entity`).
    let mut touching_water = false;
    for t in 0..ticks {
        let movement = k.vel;
        let was_in_ground = k.in_ground;
        // `AbstractArrow.tick`'s in-ground branch (`AbstractArrow`): a stuck arrow whose feet point is free
        // of blocks starts falling (`startFalling`) and does not move on that tick. Its draws come from the arrow's
        // `Entity.random`, the case seed's stream (the oracle sets it), so the velocity scale is reproducible.
        let falling = arrow_like && k.in_ground && !k.no_physics && mc_physics::kinematics::arrow_should_fall(&k, &getter);
        let result = if falling {
            mc_physics::kinematics::arrow_start_falling(&mut k, &mut || fall_rng.next_float());
            mc_physics::StepResult {
                rest_skip: false,
                applied: Vec3::new(0.0, 0.0, 0.0),
                flags: Default::default(),
                on_ground: k.on_ground,
                block_hit: None,
                stuck_in_ground: true,
            }
        } else {
            mc_physics::step_raycast(&mut k, &getter)
        };
        // Arrows face along the tick-start movement, in the flight branch only: not stuck at the tick's start and not
        // embedded on its own check. Throwables face along the movement after the step.
        if !arrow_like {
            (x_rot, y_rot) = proj::facing(x_rot, y_rot, k.vel);
        } else if !was_in_ground && (result.block_hit.is_some() || !result.stuck_in_ground) {
            (x_rot, y_rot) = proj::facing(x_rot, y_rot, movement);
        }
        // `super.tick()` runs `updateFluidInteraction` after the facing and the move (`ThrowableProjectile`,
        // `AbstractArrow`); a stuck arrow and an arrow that hit a block skip it. The oracle is the
        // overworld, where lava flows at the slow scale (`FAST_LAVA` is false).
        if !arrow_like || (result.block_hit.is_none() && !result.stuck_in_ground) {
            k.vel = mc_physics::fluid::entity_current_push(k.vel, k.aabb(), &getter, false);
        }
        let feet = Vec3::new(k.pos.x, k.pos.y - half.y, k.pos.z);
        // `wasTouchingWater` is written by `Entity.updateFluidInteraction`, which only `baseTick` runs. An arrow's
        // in-ground tick does not run `super.tick()` (AbstractArrow.tick's `isInGround` branch), so the flag keeps its
        // last flight value. That tick is one stuck at its start, or stuck with no block hit on its move: the in-block
        // check sets `inGround` before the branch (AbstractArrow). A block hit on this move embeds in
        // the flight branch, which does run `super.tick()`.
        if !(arrow_like && result.stuck_in_ground && result.block_hit.is_none()) {
            touching_water = mc_physics::fluid::is_in_water(k.aabb(), &getter);
        }
        let water = touching_water;
        lines.push(format!(
            "t={t} pos {} vel {} rot={},{} on={} stuck={} water={}",
            dir(feet),
            dir(k.vel),
            hex32(x_rot),
            hex32(y_rot),
            u8::from(k.on_ground),
            u8::from(k.in_ground),
            u8::from(water)
        ));
        if !arrow_like && result.block_hit.is_some() {
            break;
        }
    }
    Ok(lines.join("\n"))
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe projectile <resources dir> <cases.jsonl> <out.txt>");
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
