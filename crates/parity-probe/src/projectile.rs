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
    flight_full(case).map(|(out, _)| out)
}

/// Return the final stream so tests can compare its position after capture stops.
fn flight_full(case: &Value) -> Result<(String, LegacyRandomSource), String> {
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
    let mut burning = false;
    for t in 0..ticks {
        let start = k.pos;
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
        // `Entity.random` draws vanilla's on-hit effects take inside this tick. An arrow or trident
        // embeds in `AbstractArrow.onHitBlock`, whose hit-ground sound pitch is `1.2F / (nextFloat * 0.2F
        // + 0.9F)` — one `nextFloat` on the arrow's stream; a border hit deflects instead
        // (`ProjectileDeflection.REVERSE` turns `170F + nextFloat * 20F`), also one draw.
        if arrow_like {
            if let Some(hit) = &result.block_hit {
                if hit.world_border {
                    proj::arrow_deflect_turn(&mut fall_rng);
                } else {
                    proj::arrow_hit_ground_pitch(&mut fall_rng);
                }
            }
        }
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
            let water = mc_physics::fluid::is_in_water(k.aabb(), &getter);
            // Extinguish sound is conditional on fire carried into this
            // move, not simultaneous contact with both fluids. Both effects
            // below are game logic on the entity stream
            // (`Entity.playEntityOnFireExtinguishedSound`,
            // `Entity.doWaterSplashEffect`), drawn traced or not.
            if water && burning {
                proj::extinguish_pitch(&mut fall_rng);
            }
            burning = !water && (burning || mc_physics::fluid::lava_contact_moving(&getter, k.aabb(), start, k.pos));
            // The initial fluid sample is silent. Subsequent entries
            // draw sound pitch, then bubble and splash positions.
            if t != 0 && water && !touching_water {
                proj::water_entry_splash(&mut fall_rng, half.x);
            }
            touching_water = water;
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
            // Unlike an arrow, a throwable handles impact after its fluid
            // update. A splash can change the outcome of the hatch roll.
            // Both rolls are game logic (`ThrownEgg.onHit`,
            // `ThrownEnderpearl.onHit`), drawn traced or not.
            match kind {
                "egg" => {
                    proj::egg_hatch_count(&mut fall_rng);
                }
                "pearl" => {
                    proj::pearl_portal_particle_draws(&mut fall_rng);
                }
                _ => {}
            }
            break;
        }
    }
    Ok((lines.join("\n"), fall_rng))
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
        mc_random::draw_trace::case(index);
        out.push_str(&format!("case {index}\n"));
        match serde_json::from_str::<Value>(line) {
            Ok(case) => {
                // Per-stream trace context (mirrored by
                // `VanillaProjectileOracle.traceContext`): the entity
                // random is stream `entity`. Skipping the `format!` and
                // the context entirely keeps a non-traced run free of
                // per-case allocations (`enter` itself would also
                // short-circuit, but after the `entity:` string built).
                let _trace_ctx = mc_random::draw_trace::trace_active().then(|| {
                    mc_random::draw_trace::enter(
                        case.get("time").and_then(Value::as_i64).unwrap_or(-1),
                        case.get("dimension")
                            .and_then(Value::as_str)
                            .unwrap_or("minecraft:overworld"),
                        case.get("op").and_then(Value::as_str).unwrap_or("projectile"),
                        format!(
                            "entity:{}",
                            case.get("kind").and_then(Value::as_str).unwrap_or("projectile")
                        ),
                        "entity",
                    )
                });
                match run_case(&case) {
                    Ok(value) => out.push_str(&format!("{value}\n")),
                    Err(error) => out.push_str(&format!("error {error}\n")),
                }
            }
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stone_id() -> i64 {
        mc_data::block::Block::from_name("minecraft:stone")
            .expect("stone in the data tables")
            .default_state()
            .0 as i64
    }

    fn bits16(value: f64) -> String {
        format!("{:016x}", value.to_bits())
    }

    fn flight_json(kind: &str, seed: i64, delta: [f64; 3]) -> Value {
        serde_json::json!({
            "op": "flight",
            "kind": kind,
            "cells": [[1, 1, 0, stone_id()]],
            "seed": seed,
            "ticks": 1,
            // Feet at (0.5, 1.5, 0.5), flying at the stone cell (1, 1, 0).
            "pos": [bits16(0.5), bits16(1.5), bits16(0.5)],
            "delta": [bits16(delta[0]), bits16(delta[1]), bits16(delta[2])],
            "x_rot": 0.0,
            "y_rot": 0.0,
            "on_ground": false,
            "in_ground": false,
        })
    }

    fn drawn(case: &Value) -> Vec<(String, String)> {
        mc_random::draw_trace::capture_start();
        let _ = flight(case).expect("flight runs");
        mc_random::draw_trace::capture_stop()
            .iter()
            .map(|r| (r.kind.clone(), r.val.clone()))
            .collect()
    }

    /// An arrow embedding in a block takes the hit-ground sound pitch
    /// draw (`AbstractArrow.onHitBlock`) on its entity stream.
    #[test]
    fn flight_arrow_block_hit_draws_sound_pitch_float() {
        let seed = 7;
        let case = flight_json("arrow", seed, [1.0, 0.0, 0.0]);
        let out = flight(&case).expect("arrow flight");
        assert!(out.contains("stuck=1"), "arrow sticks in the stone: {out}");
        let mut expected = LegacyRandomSource::new(seed);
        assert_eq!(
            drawn(&case),
            vec![("float".to_string(), expected.next_float().to_bits().to_string())]
        );
    }

    /// An egg breaking on a block takes the hatch roll (`ThrownEgg.onHit`):
    /// `nextInt(8)`, and the `nextInt(32)` sub-roll only on a hatch.
    #[test]
    fn flight_egg_block_hit_draws_hatch_roll() {
        let seed = 7;
        let case = flight_json("egg", seed, [1.0, 0.0, 0.0]);
        let mut expected = LegacyRandomSource::new(seed);
        let hatch = expected.next_int_bound(8);
        let mut want = vec![("intb".to_string(), format!("8:{hatch}"))];
        if hatch == 0 {
            let four = expected.next_int_bound(32);
            want.push(("intb".to_string(), format!("32:{four}")));
        }
        assert_eq!(drawn(&case), want);
    }

    #[test]
    fn pearl_impact_traces_portal_particles() {
        let records = drawn(&flight_json("pearl", 7, [1.0, 0.0, 0.0]));
        assert_eq!(records.len(), 32 * 3);
        for particle in records.chunks_exact(3) {
            assert_eq!(particle[0].0, "double");
            assert_eq!(particle[1].0, "gauss");
            assert_eq!(particle[2].0, "gauss");
        }
    }

    /// A projectile still in free flight draws nothing from its entity
    /// stream on that tick.
    #[test]
    fn flight_free_tick_draws_nothing() {
        let case = flight_json("arrow", 7, [0.0, 0.0, 0.0]);
        assert!(drawn(&case).is_empty());
    }

    /// Run a flight with the draw trace capturing; returns the output, the
    /// records, and the entity stream's next double afterwards.
    fn traced_flight(case: &Value) -> (String, Vec<(String, String)>, f64) {
        mc_random::draw_trace::capture_start();
        let (out, mut rng) = flight_full(case).expect("flight runs");
        let records = mc_random::draw_trace::capture_stop()
            .iter()
            .map(|r| (r.kind.clone(), r.val.clone()))
            .collect();
        (out, records, rng.next_double())
    }

    /// Run a flight with no trace active (the capture above is stopped):
    /// returns the output and the entity stream's next double afterwards.
    fn untraced_flight(case: &Value) -> (String, f64) {
        let (out, mut rng) = flight_full(case).expect("flight runs");
        (out, rng.next_double())
    }

    fn fluid_id(name: &str) -> i64 {
        mc_data::block::Block::from_name(name)
            .expect("fluid block in the data tables")
            .default_state()
            .0 as i64
    }

    /// An arrow crossing lava (burning), then water (extinguish + splash
    /// entry), then stone (stick): two ticks, hand-built cells.
    fn splash_run_case(kind: &str, ticks: u64, extra_stone: bool) -> Value {
        let mut cells = vec![
            serde_json::json!([1, 1, 0, fluid_id("minecraft:lava")]),
            serde_json::json!([2, 1, 0, fluid_id("minecraft:water")]),
        ];
        if extra_stone {
            cells.push(serde_json::json!([3, 1, 0, stone_id()]));
        }
        serde_json::json!({
            "op": "flight",
            "kind": kind,
            "cells": cells,
            "seed": 7,
            "ticks": ticks,
            "pos": [bits16(0.5), bits16(1.5), bits16(0.5)],
            "delta": [bits16(1.0), bits16(0.0), bits16(0.0)],
            "x_rot": 0.0,
            "y_rot": 0.0,
            "on_ground": false,
            "in_ground": false,
        })
    }

    /// Trace on/off must not change a flight: the output lines and the
    /// entity stream's next draw are identical after the egg hatch roll and
    /// the pearl's portal particles, traced or not.
    #[test]
    fn flight_terminal_effects_match_traced_or_untraced() {
        for kind in ["egg", "pearl"] {
            let case = flight_json(kind, 7, [1.0, 0.0, 0.0]);
            let (traced_out, _records, traced_next) = traced_flight(&case);
            let (untraced_out, untraced_next) = untraced_flight(&case);
            assert_eq!(traced_out, untraced_out, "{kind} output");
            assert_eq!(traced_next.to_bits(), untraced_next.to_bits(), "{kind} next rng");
        }
    }

    /// After a lava crossing sets the arrow burning, the water entry takes
    /// the extinguish pitch (two floats) then the splash pitch (two floats)
    /// and five doubles per bubble particle — traced or not, and the stream
    /// afterwards is exactly the manual replay of those shared draws.
    #[test]
    fn flight_splash_and_extinguish_match_traced_or_untraced() {
        let half = Kinematics::default_half_extents("minecraft:arrow");
        let case = splash_run_case("arrow", 2, false);
        let (traced_out, records, traced_next) = traced_flight(&case);
        let (untraced_out, untraced_next) = untraced_flight(&case);
        assert_eq!(traced_out, untraced_out);
        assert_eq!(traced_next.to_bits(), untraced_next.to_bits());
        assert!(traced_out.lines().nth(1).is_some_and(|l| l.contains("water=1")), "water entry on tick 1: {traced_out}");
        let particles = (1.0 + half.x * 40.0).ceil() as usize;
        let kinds: Vec<&str> = records.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds.len(), 4 + particles * 5, "extinguish+splash records: {kinds:?}");
        assert!(kinds[..4].iter().all(|k| *k == "float"), "two extinguish floats, two splash floats: {kinds:?}");
        assert!(kinds[4..].iter().all(|k| *k == "double"), "bubble doubles: {kinds:?}");
        let mut want = LegacyRandomSource::new(7);
        proj::extinguish_pitch(&mut want);
        proj::water_entry_splash(&mut want, half.x);
        assert_eq!(traced_next.to_bits(), want.next_double().to_bits());
    }

    /// Downstream of the splash/extinguish tick the arrow sticks in the
    /// stone (one hit-ground float), and the whole flight — output and next
    /// stream draw — is trace-independent and matches the manual replay of
    /// the shared draws in order.
    #[test]
    fn flight_after_splash_extinguish_stick_matches_traced_or_untraced() {
        let half = Kinematics::default_half_extents("minecraft:arrow");
        let case = splash_run_case("arrow", 10, true);
        let (traced_out, records, traced_next) = traced_flight(&case);
        let (untraced_out, untraced_next) = untraced_flight(&case);
        assert_eq!(traced_out, untraced_out);
        assert_eq!(traced_next.to_bits(), untraced_next.to_bits());
        assert!(traced_out.contains("stuck=1"), "arrow sticks in the stone: {traced_out}");
        let particles = (1.0 + half.x * 40.0).ceil() as usize;
        let floats_after_bubbles = records[4 + particles * 5..].iter().filter(|(k, _)| k == "float").count();
        assert!(floats_after_bubbles >= 1, "hit-ground float after the splash doubles: {records:?}");
        let mut want = LegacyRandomSource::new(7);
        proj::extinguish_pitch(&mut want);
        proj::water_entry_splash(&mut want, half.x);
        proj::arrow_hit_ground_pitch(&mut want);
        assert_eq!(traced_next.to_bits(), want.next_double().to_bits());
    }

    /// A stuck arrow whose feet point is free starts falling: three
    /// `nextFloat` velocity scales (`AbstractArrow.startFalling`), traced or
    /// not — the falling tick's velocity and the next stream draw match the
    /// manual replay.
    #[test]
    fn flight_start_falling_matches_traced_or_untraced() {
        let mut case = flight_json("arrow", 7, [1.0, 0.0, 0.0]);
        case["in_ground"] = serde_json::Value::Bool(true);
        case["ticks"] = serde_json::json!(3);
        let (traced_out, _records, traced_next) = traced_flight(&case);
        let (untraced_out, untraced_next) = untraced_flight(&case);
        assert_eq!(traced_out, untraced_out);
        assert_eq!(traced_next.to_bits(), untraced_next.to_bits());
        let mut want = LegacyRandomSource::new(7);
        for _ in 0..3 {
            want.next_float();
        }
        assert_eq!(traced_next.to_bits(), want.next_double().to_bits());
    }
}
