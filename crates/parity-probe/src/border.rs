//! `parity-probe border <resources> <cases.jsonl> <out.txt>` — the Rust side of the world border differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaBorderOracle.java`, `tools/parity/test_border_parity.py`).
//!
//! Each input line is the case the oracle reads: `init` (a `WorldBorder.Settings` record, applied as
//! `applyInitialSettings`), `ops` (the setters, the listener-driven packets and the ticks) and `queries`. Our
//! `beichen_world::border::WorldBorderState` replays them and prints the same lines in the same order, every double
//! as the 16 hex digits of its IEEE bits. Doubles arrive as `0x…` hex strings, so both sides read the exact bits.

use beichen_world::border::{BorderSettings, WorldBorderState, CLAMP_EPSILON};
use mc_data::math::BlockPos;

fn dbl(v: &serde_json::Value) -> Result<f64, String> {
    let s = v.as_str().ok_or("double field is not a hex string")?;
    let bits = u64::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|e| format!("{s}: {e}"))?;
    Ok(f64::from_bits(bits))
}

fn field(v: &serde_json::Value, key: &str) -> Result<f64, String> {
    dbl(v.get(key).ok_or_else(|| format!("no {key}"))?)
}

fn int(v: &serde_json::Value, key: &str) -> Result<i64, String> {
    v.get(key).and_then(|x| x.as_i64()).ok_or_else(|| format!("no {key}"))
}

fn bits(v: f64) -> String {
    format!("{:016x}", v.to_bits())
}

/// `st` tail: the walls at partial tick 0, the size, the lerp speed and target, `getLerpTime`, the status.
fn state(b: &WorldBorderState) -> String {
    let w = b.bounds();
    format!(
        "{} {} {} {} {} {} {} {} {}",
        bits(w.min_x),
        bits(w.max_x),
        bits(w.min_z),
        bits(w.max_z),
        bits(b.size),
        bits(b.lerp_speed()),
        bits(b.lerp_target),
        b.lerp_time(),
        b.status().name()
    )
}

fn apply(b: &mut WorldBorderState, op: &serde_json::Value, out: &mut String) -> Result<(), String> {
    match op.get("op").and_then(|v| v.as_str()).ok_or("no op")? {
        "center" => {
            b.set_center(field(op, "x")?, field(op, "z")?);
            let p = b.center_packet();
            out.push_str(&format!("pkt center {} {}\n", bits(p.new_center_x), bits(p.new_center_z)));
        }
        "size" => {
            b.set_size(field(op, "v")?);
            out.push_str(&format!("pkt size {}\n", bits(b.size_packet().size)));
        }
        "lerp" => {
            b.lerp_size_between(field(op, "from")?, field(op, "to")?, int(op, "ticks")? as u64);
            let p = b.lerp_packet();
            out.push_str(&format!("pkt lerp {} {} {}\n", bits(p.old_size), bits(p.new_size), p.lerp_time));
        }
        "tick" => {
            for _ in 0..int(op, "n")? {
                b.tick();
            }
        }
        "safe" => b.safe_zone = field(op, "v")?,
        "damage" => b.damage_per_block = field(op, "v")?,
        "warn_blocks" => {
            b.warn_blocks = int(op, "v")? as i32;
            out.push_str(&format!("pkt warn_distance {}\n", b.warning_distance_packet().warning_blocks));
        }
        "warn_time" => {
            b.warn_ticks = int(op, "v")? as i32;
            out.push_str(&format!("pkt warn_delay {}\n", b.warning_delay_packet().warning_delay));
        }
        "abs_max" => b.absolute_max_size = int(op, "v")? as i32,
        other => return Err(format!("unknown op {other}")),
    }
    Ok(())
}

/// The invalid-domain marker for a clamp query whose range is inverted
/// (`min > max - CLAMP_EPSILON` on either axis): vanilla's `Math.clamp`
/// throws there, so the oracle reports this line instead of a result and
/// the case continues. Both ranges always print (X then Z, min then the
/// pulled-in max) as IEEE-bit hex, matching `VanillaBorderOracle` exactly.
fn clamp_invalid(b: &WorldBorderState) -> String {
    let w = b.bounds();
    format!(
        "clamp-invalid {} {} {} {}",
        bits(w.min_x),
        bits(w.max_x - CLAMP_EPSILON),
        bits(w.min_z),
        bits(w.max_z - CLAMP_EPSILON)
    )
}

fn flag(v: bool) -> String {
    if v { "1" } else { "0" }.to_string()
}

fn query(b: &WorldBorderState, q: &serde_json::Value) -> Result<String, String> {
    Ok(match q.get("q").and_then(|v| v.as_str()).ok_or("no q")? {
        "bpos" => flag(b.is_within(BlockPos::new(int(q, "x")? as i32, int(q, "y")? as i32, int(q, "z")? as i32))),
        "cpos" => flag(b.is_within_chunk(int(q, "x")? as i32, int(q, "z")? as i32)),
        "vec" => flag(b.is_within_xz(field(q, "x")?, field(q, "z")?)),
        "aabb" => flag(b.is_within_aabb(field(q, "x0")?, field(q, "z0")?, field(q, "x1")?, field(q, "z1")?)),
        "xz" => flag(b.is_within_xz(field(q, "x")?, field(q, "z")?)),
        "xzm" => flag(b.is_within_margin(field(q, "x")?, field(q, "z")?, field(q, "m")?)),
        "clampb" => match b.clamp_to_bounds_checked(int(q, "x")? as f64, int(q, "y")? as f64, int(q, "z")? as f64) {
            Ok(p) => format!("{} {} {}", p.x, p.y, p.z),
            Err(_) => clamp_invalid(b),
        },
        "clampd" => match b.clamp_to_bounds_checked(field(q, "x")?, field(q, "y")?, field(q, "z")?) {
            Ok(p) => format!("{} {} {}", p.x, p.y, p.z),
            Err(_) => clamp_invalid(b),
        },
        "clampv" => match b.clamp_xz_checked(field(q, "x")?, field(q, "z")?) {
            Ok((x, z)) => format!("{} {} {}", bits(x), bits(field(q, "y")?), bits(z)),
            Err(_) => clamp_invalid(b),
        },
        "dist" => bits(b.distance_to(field(q, "x")?, field(q, "z")?)),
        "close" => {
            let (x, z, hw) = (field(q, "x")?, field(q, "z")?, field(q, "hw")?);
            // `AABB.getXsize()` / `getZsize()` of the box the oracle builds around the entity.
            let (xs, zs) = ((x + hw) - (x - hw), (z + hw) - (z - hw));
            flag(b.is_inside_close_to_border(x, z, xs, zs))
        }
        "collide" => flag(b.collides_xz(field(q, "x")?, field(q, "z")?)),
        "dmg" => match b.player_outside_damage(field(q, "x")?, field(q, "z")?) {
            Some(d) => d.to_string(),
            None => "none".to_string(),
        },
        other => return Err(format!("unknown query {other}")),
    })
}

fn run_case(case: &serde_json::Value) -> Result<String, String> {
    let init = case.get("init").ok_or("no init")?;
    let settings = BorderSettings {
        center_x: field(init, "cx")?,
        center_z: field(init, "cz")?,
        damage_per_block: field(init, "dpb")?,
        safe_zone: field(init, "safe")?,
        warning_blocks: int(init, "wb")? as i32,
        warning_time: int(init, "wt")? as i32,
        size: field(init, "size")?,
        lerp_time: int(init, "lerp_time")?,
        lerp_target: field(init, "lerp_target")?,
    };
    let mut b = WorldBorderState::from_settings(&settings);
    let mut out = String::new();
    out.push_str(&format!("st -1 {}\n", state(&b)));
    let empty = Vec::new();
    for (i, op) in case.get("ops").and_then(|v| v.as_array()).unwrap_or(&empty).iter().enumerate() {
        apply(&mut b, op, &mut out)?;
        out.push_str(&format!("st {i} {}\n", state(&b)));
    }
    for (k, q) in case.get("queries").and_then(|v| v.as_array()).unwrap_or(&empty).iter().enumerate() {
        out.push_str(&format!("q {k} {}\n", query(&b, q)?));
    }
    let (ip, wb) = (b.initialize_packet(), b.warn_blocks);
    out.push_str(&format!(
        "init {} {} {} {} {} {} {} {}",
        bits(ip.new_center_x),
        bits(ip.new_center_z),
        bits(ip.old_size),
        bits(ip.new_size),
        ip.lerp_time,
        ip.new_absolute_max_size,
        wb,
        ip.warning_time
    ));
    Ok(out)
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe border <resources dir> <cases.jsonl> <out.txt>");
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
        out.push_str(&format!("case {index}\n"));
        let result = serde_json::from_str::<serde_json::Value>(line)
            .map_err(|e| e.to_string())
            .and_then(|case| run_case(&case));
        match result {
            Ok(block) => {
                out.push_str(&block);
                out.push('\n');
            }
            Err(error) => out.push_str(&format!("error {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
