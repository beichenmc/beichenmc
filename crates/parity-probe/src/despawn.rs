//! `parity-probe despawn <resources> <cases.jsonl> <out.txt>` — the Rust side of the `Mob.checkDespawn` harness
//! (`tools/parity/java/dev/beichen/parity/VanillaDespawnOracle.java`, driver `tools/parity/test_despawn_parity.py`).
//!
//! One test server serves every case: four fake players (`DP0`..`DP3`) are moved to the case's positions, the unused
//! slots are spectators (`EntitySelector.NO_SPECTATORS` drops them), and each mob is summoned by `/summon` (on normal
//! difficulty, so peaceful does not refuse a hostile type) and then given the case's `noActionTime`, persistence and
//! random stream. Every tick, each mob still in the level runs `Mob.checkDespawn` through the server's port
//! (`check_despawn_probe`), and prints `t <tick> m <mob> <removed> <noActionTime>`.

use beichen_player::{GAMEMODE_SPECTATOR, GAMEMODE_SURVIVAL};
use beichen_server::gameplay::mobs::{check_despawn_probe, despawn_probe_no_action, despawn_probe_setup, despawn_probe_state};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use serde_json::Value;

const PLAYER_SLOTS: usize = 4;
/// Chunk radius around the origin that holds every case's coordinates (x in about -208..208).
const CHUNK_RADIUS: i32 = 13;

fn f64_of(v: &Value, key: &str) -> Result<f64, String> {
    v.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn flag(v: &Value, key: &str) -> Result<bool, String> {
    v.get(key).and_then(Value::as_bool).ok_or_else(|| format!("no flag {key}"))
}

fn run_case(srv: &mut TestServer, names: &[String], line: &str) -> Result<Vec<String>, String> {
    let case: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
    let peaceful = flag(&case, "peaceful")?;
    srv.cmd("difficulty normal");
    let players = case.get("players").and_then(Value::as_array).ok_or("no players")?;
    if players.len() > names.len() {
        return Err(format!("{} players, {} slots", players.len(), names.len()));
    }
    for (i, name) in names.iter().enumerate() {
        let spectator = if let Some(p) = players.get(i) {
            srv.tp(name, f64_of(p, "x")?, f64_of(p, "y")?, f64_of(p, "z")?);
            flag(p, "spectator")?
        } else {
            true
        };
        let mode = if spectator { GAMEMODE_SPECTATOR } else { GAMEMODE_SURVIVAL };
        if srv.player(name).gamemode != mode {
            let eid = srv.eid(name);
            srv.server.set_gamemode(eid, mode);
        }
    }
    let mut eids = Vec::new();
    for m in case.get("mobs").and_then(Value::as_array).ok_or("no mobs")? {
        let ty = m.get("type").and_then(Value::as_str).ok_or("no type")?;
        let nbt = if flag(m, "bucket")? { "{FromBucket:1b}" } else { "{}" };
        let eid = srv.summon_eid(ty, f64_of(m, "x")?, f64_of(m, "y")?, f64_of(m, "z")?, nbt);
        let seed = m.get("seed").and_then(Value::as_u64).ok_or("no seed")?;
        let no_action = m.get("no_action").and_then(Value::as_i64).ok_or("no no_action")? as i32;
        despawn_probe_setup(&mut srv.server, eid, no_action, flag(m, "persist")?, seed);
        let states: Vec<String> = m
            .get("states")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let tick = m.get("tick").and_then(Value::as_i64).unwrap_or(0) as i32;
        if !states.is_empty() || tick != 0 {
            // The leash holder/vehicle (`setLeashedTo`/`startRiding` keep only the link) is one
            // summoned pig next to the mob; it never ticks in this harness.
            let host = if states.iter().any(|s| s == "leashed" || s == "passenger") {
                Some(srv.summon_eid("minecraft:pig", f64_of(m, "x")?, f64_of(m, "y")?, f64_of(m, "z")? + 1.0, "{}"))
            } else {
                None
            };
            // Each pick state summons a fresh item entity and runs the mob's real `pick_up_item`
            // (`pick_for_despawn_state` re-equips the entity with the state's item).
            for s in &states {
                if matches!(s.as_str(), "gold" | "loved" | "equipped" | "body_item") {
                    let item = srv.summon_eid(
                        "minecraft:item",
                        f64_of(m, "x")?,
                        f64_of(m, "y")?,
                        f64_of(m, "z")?,
                        "{Item:{id:\"minecraft:stone\",count:1}}",
                    );
                    despawn_probe_state(&mut srv.server, eid, 0, &[s.clone()], None, Some(item));
                }
            }
            let rest: Vec<String> = states
                .iter()
                .filter(|s| !matches!(s.as_str(), "gold" | "loved" | "equipped" | "body_item"))
                .cloned()
                .collect();
            despawn_probe_state(&mut srv.server, eid, tick, &rest, host, None);
        }
        eids.push(eid);
    }
    srv.cmd(if peaceful { "difficulty peaceful" } else { "difficulty normal" });
    let ticks = case.get("ticks").and_then(Value::as_u64).ok_or("no ticks")?;
    let mut lines = Vec::new();
    for t in 0..ticks {
        for (i, &eid) in eids.iter().enumerate() {
            if srv.server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
                continue;
            }
            check_despawn_probe(&mut srv.server, eid);
            let removed = srv.server.entity_of(eid).map(|e| e.removed).unwrap_or(true);
            let no_action = despawn_probe_no_action(&srv.server, eid).ok_or("not a mob")?;
            lines.push(format!("t {t} m {i} {} {no_action}", u8::from(removed)));
        }
    }
    Ok(lines)
}

pub fn main(args: &[String]) {
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot test server");
    srv.ensure_chunks(BlockPos::new(0, 64, 0), CHUNK_RADIUS);
    let names: Vec<String> = (0..PLAYER_SLOTS).map(|i| format!("DP{i}")).collect();
    let _clients: Vec<FakeClient> = names.iter().map(|n| FakeClient::connect(&mut srv, n)).collect();
    let mut out = String::new();
    let mut index = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        out.push_str(&format!("case {index}\n"));
        index += 1;
        match run_case(&mut srv, &names, line) {
            Ok(lines) => {
                for l in lines {
                    out.push_str(&l);
                    out.push('\n');
                }
            }
            Err(error) => out.push_str(&format!("error {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
