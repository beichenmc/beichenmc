//! `parity-probe fall <resources> <cases.jsonl> <out.txt>` — the Rust side of the fall differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaFallOracle.java`, driver `tools/parity/test_fall_parity.py`).
//!
//! Ops, each the vanilla method named in the oracle:
//! - `hurt`: `LivingEntity.calculateFallDamage` (`calculate_fall_damage`), the fall-damage sound (`getFallDamageSound`,
//!   big above 4) and, when it hurts, the armour and magic steps of `hurt` (the `combat` op `hurt`, the same code).
//! - `landing`: `Block.fallOn` of the block under the entity: the calls it makes on the entity (`landing_events`).
//! - `check`: `LivingEntity.checkFallDamage`: the accumulation (`accumulate_fall_distance`), then the landing on the
//!   ground (`landing_events`) and the reset.
//! - `restitute`: `Entity.restituteMovementAfterCollisions` through `mc_physics`, with the effective gravity of
//!   `LivingEntity.getEffectiveGravity` and the block's restitution from the data tables.
//! - `bounciness`: `Entity.getBlockBounciness` (`mc_physics::block_bounciness`).
//!
//! Floats print as IEEE bits, so the two outputs diff byte for byte.

use mc_data::block::{Block, BlockState};
use mc_data::math::Vec3;
use mc_physics::{BounceInput, MoveCollisions};
use mc_rules::fall::{self, LandingEvent};
use serde_json::{json, Value};

fn hex32(value: f32) -> String {
    format!("{:08x}", value.to_bits())
}

fn hex64(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

fn f64_of(case: &Value, key: &str) -> Result<f64, String> {
    case.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn flag(case: &Value, key: &str) -> bool {
    case.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn vec3_of(case: &Value, key: &str) -> Result<Vec3, String> {
    let items = case.get(key).and_then(Value::as_array).ok_or_else(|| format!("no vector {key}"))?;
    let at = |i: usize| items.get(i).and_then(Value::as_f64).ok_or_else(|| format!("bad vector {key}"));
    Ok(Vec3::new(at(0)?, at(1)?, at(2)?))
}

/// The block of a case (`block`, its `props` set on the default state).
fn block_state(case: &Value) -> Result<BlockState, String> {
    let name = case.get("block").and_then(Value::as_str).ok_or("no block")?;
    let mut state = Block::from_name(name).ok_or_else(|| format!("block {name}"))?.default_state();
    if let Some(props) = case.get("props").and_then(Value::as_object) {
        for (key, value) in props {
            let value = value.as_str().ok_or_else(|| format!("prop {key} is not a string"))?;
            state = state.with_property(key, value).ok_or_else(|| format!("prop {key}={value} on {name}"))?;
        }
    }
    Ok(state)
}

/// A sound in the oracle's words: `big`/`small` for the living fall sounds, `other:<id>` otherwise.
fn sound_text(sound: &str) -> String {
    match sound {
        "big" | "small" => sound.to_string(),
        other => format!("other:{other}"),
    }
}

/// The landing calls as `VanillaFallOracle.Recorder` logs them. A `SoundIfDamaged` plays only when the `causeFallDamage`
/// before it reported damage, which the recorder computes with its default attributes (safe fall 3.0, multiplier 1.0).
fn describe(events: &[LandingEvent]) -> Vec<String> {
    let mut out = Vec::new();
    let mut hurt = false;
    for event in events {
        match *event {
            LandingEvent::CauseFallDamage { distance, modifier, source } => {
                hurt = fall::calculate_fall_damage(distance, modifier, 3.0, 1.0) > 0;
                out.push(format!(
                    "cause d={} m={} src={}",
                    hex64(distance),
                    hex32(modifier),
                    source.trim_start_matches("minecraft:")
                ));
            }
            LandingEvent::Sound(sound) => out.push(format!("sound {}", sound_text(sound))),
            LandingEvent::SoundIfDamaged(sound) if hurt => out.push(format!("sound {}", sound_text(sound))),
            LandingEvent::SoundIfDamaged(_) => {}
            // The entity event is a server broadcast the oracle's recorder cannot observe (`VanillaFallOracle` records
            // `causeFallDamage` and `playSound` only), so it is not part of the compared calls.
            LandingEvent::EntityEvent(_) => {}
        }
    }
    out
}

fn joined(lines: &[String]) -> String {
    if lines.is_empty() { "none".to_string() } else { lines.join(" | ") }
}

/// `calculateFallDamage` for a victim with the case's attributes, then the sound and the armour steps of `hurt`.
fn hurt_case(case: &Value) -> Result<String, String> {
    let fall_distance = f64_of(case, "fall")?;
    let modifier = f64_of(case, "modifier")? as f32;
    let safe = f64_of(case, "safe_fall_distance")?;
    let multiplier = f64_of(case, "fall_damage_multiplier")?;
    let dmg = fall::calculate_fall_damage(fall_distance, modifier, safe, multiplier);
    let sound = match dmg {
        d if d > 4 => "big",
        d if d > 0 => "small",
        _ => "none",
    };
    let hurt = if dmg > 0 {
        let mut combat = json!({"op": "hurt", "damage": dmg as f64, "damage_type": "minecraft:fall"});
        for key in ["armor", "armor_toughness", "slots", "resistance"] {
            if let Some(value) = case.get(key) {
                combat[key] = value.clone();
            }
        }
        let value = crate::combat::run_case(&combat)?;
        value.strip_prefix("value ").ok_or("combat hurt output")?.to_string()
    } else {
        "none".to_string()
    };
    Ok(format!("value dmg={dmg} sound={sound} hurt={hurt}"))
}

fn landing_case(case: &Value) -> Result<String, String> {
    let state = block_state(case)?;
    let events = fall::landing_events(state, f64_of(case, "fall")?, flag(case, "sneak"));
    Ok(format!("value {}", joined(&describe(&events))))
}

/// `LivingEntity.checkFallDamage(ya, onGround, state, pos)` for the case's fall distance and water flag.
fn check_case(case: &Value) -> Result<String, String> {
    let state = block_state(case)?;
    let accumulated =
        fall::accumulate_fall_distance(f64_of(case, "fall")?, f64_of(case, "ya")?, flag(case, "in_water"));
    let (after, events) = if flag(case, "on_ground") {
        let events = if accumulated > 0.0 {
            fall::landing_events(state, accumulated, flag(case, "sneak"))
        } else {
            Vec::new()
        };
        (0.0, events)
    } else {
        (accumulated, Vec::new())
    };
    Ok(format!("value fall={} events={}", hex64(after), joined(&describe(&events))))
}

/// `Entity.restituteMovementAfterCollisions` of a living entity on `block` (the effect block).
fn restitute_case(case: &Value) -> Result<String, String> {
    let state = block_state(case)?;
    let current = vec3_of(case, "current")?;
    let movement = vec3_of(case, "movement")?;
    let coll = MoveCollisions {
        x_collision: flag(case, "x"),
        z_collision: flag(case, "z"),
        vertical_collision: flag(case, "vertical"),
        vertical_collision_below: flag(case, "below"),
    };
    // `LivingEntity.getEffectiveGravity` (`LivingEntity`): `min(gravity, 0.01)` while falling with slow falling.
    let gravity = mc_rules::effects::effective_gravity(f64_of(case, "gravity")?, current.y <= 0.0, flag(case, "slow_falling"));
    // `LivingEntity.getAirDrag` (`LivingEntity`): `computeModifiedFriction(0.98F, 1.0F)`.
    let air_drag = f64::from((1.0_f32 - (1.0_f32 - 0.98_f32) * 1.0).clamp(0.0, 1.0));
    let inp = BounceInput {
        suppressing_bounce: flag(case, "sneak"),
        entity_bounciness: f64_of(case, "bounciness")?,
        gravity,
        air_drag,
        effect_block_restitution: f64::from(state.physics().bounce_restitution),
        is_living: true,
        effect_block_suppresses: state.block().is_in_tag("minecraft:suppresses_bounce"),
    };
    let (after, _) = mc_physics::restitute_movement_after_collisions(&inp, current, movement, coll);
    Ok(format!("value x={} y={} z={}", hex64(after.x), hex64(after.y), hex64(after.z)))
}

/// `Entity.getBlockBounciness` for a living entity or a non-living one (`Entity`).
fn bounciness_case(case: &Value) -> Result<String, String> {
    let state = block_state(case)?;
    let living = case.get("living").and_then(Value::as_bool).unwrap_or(true);
    Ok(format!("value {}", hex64(mc_physics::block_bounciness(state.physics().bounce_restitution, living))))
}

fn run_case(case: &Value) -> Result<String, String> {
    match case.get("op").and_then(Value::as_str).ok_or("no op")? {
        "hurt" => hurt_case(case),
        "landing" => landing_case(case),
        "check" => check_case(case),
        "restitute" => restitute_case(case),
        "bounciness" => bounciness_case(case),
        other => Err(format!("unsupported op {other}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe fall <resources dir> <cases.jsonl> <out.txt>");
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
