//! `parity-probe entity_sync <resources> <cases.jsonl> <out.txt>` — the Rust side of the entity-sync differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaEntitySyncOracle.java`, driver `tools/parity/test_entity_sync_parity.py`).
//!
//! Each case is one entity trajectory driven through `beichen_player::entity::send_changes`, the per-entity tracker of
//! the server (`ServerEntity.sendChanges`). Each tick sets the same position, rotations, velocity, flags and riding
//! state the oracle sets, then prints every packet body the tracker emits under the same short name the oracle uses,
//! so the two outputs diff byte for byte.

use beichen_player::entity::{self as ent, TrackedEntity};
use beichen_world::LevelId;
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;
use serde_json::Value;

/// The entity id the oracle assigns (`VanillaEntitySyncOracle`: `Entity.id` is 1000).
const ENTITY_ID: i32 = 1000;

struct State {
    feet: Vec3,
    y_rot: f32,
    x_rot: f32,
    y_head: f32,
    on_ground: bool,
    delta: Vec3,
    sync: bool,
    needs_sync: bool,
    ride: bool,
    horizontal_collision: bool,
    vertical_collision: bool,
    sync_velocity: bool,
    fly: Option<bool>,
    movement: Option<Vec3>,
}

fn number(value: &Value, key: &str) -> Result<f64, String> {
    value.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn state(value: &Value) -> Result<State, String> {
    let movement = match value.get("mv").and_then(Value::as_array) {
        Some(mv) => {
            let at = |i: usize| mv.get(i).and_then(Value::as_f64).ok_or_else(|| format!("bad mv {i}"));
            Some(Vec3::new(at(0)?, at(1)?, at(2)?))
        }
        None => None,
    };
    Ok(State {
        feet: Vec3::new(number(value, "x")?, number(value, "y")?, number(value, "z")?),
        y_rot: number(value, "yrot")? as f32,
        x_rot: number(value, "xrot")? as f32,
        y_head: number(value, "yhead")? as f32,
        on_ground: flag(value, "og"),
        delta: Vec3::new(number(value, "dx")?, number(value, "dy")?, number(value, "dz")?),
        sync: flag(value, "sync"),
        needs_sync: flag(value, "needs_sync"),
        ride: flag(value, "ride"),
        horizontal_collision: flag(value, "hc"),
        vertical_collision: flag(value, "vc"),
        sync_velocity: flag(value, "sv"),
        fly: value.get("fly").and_then(Value::as_bool),
        movement,
    })
}

/// The short name the oracle prints for a packet id (`VanillaEntitySyncOracle.shortName`).
fn packet_name(id: i32) -> String {
    match id {
        i if i == wp::MoveEntityPos::ID => "Pos".into(),
        i if i == wp::MoveEntityPosRot::ID => "PosRot".into(),
        i if i == wp::MoveEntityRot::ID => "Rot".into(),
        i if i == wp::EntityPositionSync::ID => "Sync".into(),
        i if i == wp::SetEntityMotion::ID => "Motion".into(),
        i if i == wp::RotateHead::ID => "Head".into(),
        other => format!("id{other}"),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the oracle's entity is a `LivingEntity` with the stepped interpolation tracker (`createInterpolationHandler`).
fn is_living(entity_type: &str) -> bool {
    matches!(entity_type, "minecraft:zombie" | "minecraft:skeleton" | "minecraft:player")
}

fn run_case(case: &Value, out: &mut String) -> Result<(), String> {
    let entity_type = case.get("type").and_then(Value::as_str).ok_or("no type")?;
    let init = state(case.get("init").ok_or("no init")?)?;
    let interval = ent::update_interval_for(entity_type);
    let track_deltas = ent::track_deltas_for(entity_type);
    let ui = if interval == i32::MAX as u32 { "never".to_string() } else { interval.to_string() };
    out.push_str(&format!("consts ui={ui} td={track_deltas}\n"));

    let mut tracker = TrackedEntity::new(ENTITY_ID, 0, entity_type, init.feet, LevelId(0));
    if is_living(entity_type) {
        tracker.enable_stepped();
    }
    tracker.fall_flying = case.get("init").is_some_and(|init| flag(init, "fly"));
    tracker.init_from_entity(init.feet, init.y_rot, init.x_rot, init.y_head, init.on_ground, init.delta, track_deltas);

    let ticks = case.get("ticks").and_then(Value::as_array).ok_or("no ticks")?;
    for (index, tick) in ticks.iter().enumerate() {
        let s = state(tick)?;
        tracker.sync_position = s.sync;
        tracker.needs_sync = s.needs_sync;
        tracker.sync_velocity = s.sync_velocity;
        if let Some(gliding) = s.fly {
            tracker.fall_flying = gliding;
        }
        tracker.horizontal_collision = s.horizontal_collision;
        tracker.vertical_collision = s.vertical_collision;
        if let Some(movement) = s.movement {
            tracker.record_movement(movement);
        }
        let mut packets: Vec<(i32, Vec<u8>)> = Vec::new();
        ent::send_changes(
            &mut tracker,
            s.feet,
            s.y_rot,
            s.x_rot,
            s.y_head,
            s.on_ground,
            s.delta,
            None,
            None,
            s.ride,
            |_, id, body| packets.push((id, body.to_vec())),
        );
        if packets.is_empty() {
            out.push_str(&format!("t{index} none\n"));
        }
        for (id, body) in packets {
            out.push_str(&format!("t{index} {} {}\n", packet_name(id), hex(&body)));
        }
    }
    Ok(())
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe entity_sync <resources dir> <cases.jsonl> <out.txt>");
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
            Ok(case) => {
                if let Err(error) = run_case(&case, &mut out) {
                    out.push_str(&format!("error {error}\n"));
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
