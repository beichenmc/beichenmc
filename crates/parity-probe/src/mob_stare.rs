//! `parity-probe mob_combat`'s `stare` op (`VanillaMobCombatOracle` `stare`, driver `tools/parity/test_mob_combat_parity.py`).
//!
//! The enderman's target selector runs on the test server's real mob (`targets_probe_tick`, which is `Mob.serverAiStep`'s
//! selector cadence with the oracle's mob id), then the enderman's own post-tick (`enderman::post_tick`). Per tick the trace
//! has the target, `DATA_CREEPY`, `DATA_STARED_AT`, `isBeingStaredBy` for every player, and the stare sound: the client plays
//! it when `DATA_CREEPY` turns on while `DATA_STARED_AT` is set (`Enderman`).

use beichen_player::pose;
use beichen_player::GAMEMODE_CREATIVE;
use beichen_player::GAMEMODE_SPECTATOR;
use beichen_player::GAMEMODE_SURVIVAL;
use beichen_server::gameplay::mobs::enderman;
use beichen_server::gameplay::mobs::targets_probe_tick;
use beichen_testkit::{FakeClient, TestServer};
use serde_json::Value;

/// The oracle's enderman id (`VanillaMobCombatOracle.mob`, `setId(1)`): vanilla's selector cadence reads `getId()`.
pub const ORACLE_MOB_ID: i32 = 1;
/// The fake clients of the test server: each is a case player or a spectator out of the way.
pub const SLOTS: usize = 4;
/// The enderman's feet, as the oracle places it.
const ENDERMAN_AT: (f64, f64, f64) = (0.5, 64.0, 0.5);
/// The arena every case plays in: cleared to air, with a stone floor at y 59. Players stand at most 14.5 blocks out, so
/// 15 blocks either side covers them. `fill` takes at most 32768 blocks, so the air is one 31x31x30 box.
const ARENA: i32 = 15;

/// A test server with its fake clients, and their names, for every `stare` case.
pub struct Stage {
    pub srv: TestServer,
    pub names: Vec<String>,
    _clients: Vec<FakeClient>,
}

impl Stage {
    pub fn boot() -> Result<Self, String> {
        let mut srv = TestServer::with_profile_no_plugins("vanilla").map_err(|e| format!("boot: {e:#}"))?;
        srv.ensure_chunks(mc_data::math::BlockPos::new(0, 64, 0), 2);
        let names: Vec<String> = (0..SLOTS).map(|i| format!("SP{i}")).collect();
        clear_arena(&mut srv);
        let clients = names.iter().map(|n| FakeClient::connect(&mut srv, n)).collect();
        Ok(Self { srv, names, _clients: clients })
    }
}

/// Air from y 60 up in the arena, and a stone floor at y 59 (`fill` reports failures in its text, so each box is checked).
fn clear_arena(srv: &mut TestServer) {
    let fills = [
        format!("fill -{ARENA} 59 -{ARENA} {ARENA} 59 {ARENA} minecraft:stone"),
        format!("fill -{ARENA} 60 -{ARENA} {ARENA} 89 {ARENA} minecraft:air"),
    ];
    for command in fills {
        let reply = srv.cmd(&command);
        assert!(reply.starts_with("Successfully filled"), "{command}: {reply}");
    }
}

fn f64_of(v: &Value, key: &str) -> Result<f64, String> {
    v.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn flag(v: &Value, key: &str) -> Result<bool, String> {
    v.get(key).and_then(Value::as_bool).ok_or_else(|| format!("no flag {key}"))
}

/// The wall column of the oracle's `wall` helper (`VanillaMobCombatOracle.wall`): stone from y 60 to 72 at the midpoint
/// between the enderman and the first player.
fn wall_column(first: &Value) -> Result<(i32, i32), String> {
    let dx = f64_of(first, "x")? - ENDERMAN_AT.0;
    let dz = f64_of(first, "z")? - ENDERMAN_AT.2;
    Ok(((ENDERMAN_AT.0 + dx * 0.5).floor() as i32, (ENDERMAN_AT.2 + dz * 0.5).floor() as i32))
}

/// One stare case: the players placed, the enderman summoned, the selector and post-tick run per tick, then cleared.
pub fn run_case(stage: &mut Stage, case: &Value) -> Result<String, String> {
    let srv = &mut stage.srv;
    let players = case.get("players").and_then(Value::as_array).ok_or("no players")?;
    if players.len() > stage.names.len() {
        return Err(format!("{} players, {} slots", players.len(), stage.names.len()));
    }
    let ticks = case.get("ticks").and_then(Value::as_u64).ok_or("no ticks")?;
    srv.cmd("difficulty normal");
    let wall = flag(case, "wall")?;
    if wall {
        let (wx, wz) = wall_column(&players[0])?;
        let reply = srv.cmd(&format!("fill {wx} 60 {wz} {wx} 72 {wz} minecraft:stone"));
        assert!(reply.starts_with("Successfully filled"), "wall: {reply}");
    }
    // The stage's players carry no state from the previous case: alive, unhurt, no head item.
    for name in &stage.names {
        let player = srv.player_mut(name);
        player.dead = false;
        player.health = 20.0;
        player.inventory.slots[5] = Default::default();
    }
    let mut eids = Vec::new();
    for (i, name) in stage.names.iter().enumerate() {
        match players.get(i) {
            Some(p) => {
                srv.tp(name, f64_of(p, "x")?, f64_of(p, "y")?, f64_of(p, "z")?);
                let sneak = flag(p, "sneak")?;
                let pumpkin = flag(p, "pumpkin")?;
                let eid = srv.eid(name);
                srv.server.set_gamemode(eid, GAMEMODE_SURVIVAL);
                let player = srv.player_mut(name);
                player.dead = false;
                player.health = 20.0;
                player.y_rot = f64_of(p, "yaw")? as f32;
                player.x_rot = f64_of(p, "pitch")? as f32;
                player.pose = if sneak { pose::CROUCHING } else { pose::STANDING };
                player.input_shift = sneak;
                eids.push(player.eid);
                if pumpkin {
                    srv.give(name, "carved_pumpkin", 1);
                    let slot = srv.find_slot(name, "carved_pumpkin").ok_or("no pumpkin")?;
                    srv.player_mut(name).inventory.slots.swap(5, slot);
                }
            }
            None => {
                let eid = srv.eid(name);
                srv.server.set_gamemode(eid, GAMEMODE_SPECTATOR);
            }
        }
    }
    let enderman = srv.summon_eid("minecraft:enderman", ENDERMAN_AT.0, ENDERMAN_AT.1, ENDERMAN_AT.2, "{}");
    let mut out = String::from("value");
    let mut creepy_before = false;
    for t in 0..ticks {
        for (i, p) in players.iter().enumerate() {
            let name = &stage.names[i];
            if p.get("turn_tick").and_then(Value::as_i64) == Some(t as i64) {
                let yaw = f64_of(p, "turn_yaw")? as f32;
                srv.player_mut(name).y_rot = yaw;
            }
            // The clear-path events: the pumpkin drops the stare
            // (`PLAYER_NOT_WEARING_DISGUISE_ITEM`, `LivingEntity`), creative fails `canBeSeenAsEnemy`
            // (`Player`), death fails `canBeSeenByAnyone` (`LivingEntity`).
            if p.get("pumpkin_tick").and_then(Value::as_i64) == Some(t as i64) {
                srv.give(name, "carved_pumpkin", 1);
                let slot = srv.find_slot(name, "carved_pumpkin").ok_or("no pumpkin")?;
                srv.player_mut(name).inventory.slots.swap(5, slot);
            }
            if p.get("creative_tick").and_then(Value::as_i64) == Some(t as i64) {
                let eid = srv.eid(name);
                srv.server.set_gamemode(eid, GAMEMODE_CREATIVE);
            }
            if p.get("die_tick").and_then(Value::as_i64) == Some(t as i64) {
                let player = srv.player_mut(name);
                player.dead = true;
                player.health = 0.0;
            }
        }
        if let Some(e) = srv.server.entity_of_mut(enderman) {
            e.tick_count = t as i32;
        }
        targets_probe_tick(&mut srv.server, enderman, ORACLE_MOB_ID);
        enderman::post_tick(&mut srv.server, enderman);
        let (creepy, stared, target) =
            enderman::probe_flags(&srv.server, enderman).ok_or("the summoned mob is not an enderman")?;
        let target = target.and_then(|id| eids.iter().position(|&e| e == id)).map_or(-1, |i| i as i64);
        let stares: String = eids
            .iter()
            .map(|&p| if enderman::is_being_stared_by_probe(&srv.server, enderman, p) { '1' } else { '0' })
            .collect();
        let snd = !creepy_before && creepy && stared;
        out.push_str(&format!(
            " t{t}:tgt={target},cr={},sa={},st={stares},snd={}",
            u8::from(creepy),
            u8::from(stared),
            u8::from(snd)
        ));
        creepy_before = creepy;
    }
    srv.cmd("kill @e[type=minecraft:enderman]");
    if wall {
        let (wx, wz) = wall_column(&players[0])?;
        srv.cmd(&format!("fill {wx} 60 {wz} {wx} 72 {wz} minecraft:air"));
    }
    // Every slot's head item goes, however it got there: a pumpkin the case put on mid-run (`pumpkin_tick`) must not leak
    // into the next case.
    for name in &stage.names {
        srv.player_mut(name).inventory.slots[5] = Default::default();
    }
    Ok(out)
}
