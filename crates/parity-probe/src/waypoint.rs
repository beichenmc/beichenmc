//! `parity-probe waypoint <resources> <cases.jsonl> <out.txt>` — the Rust side of the locator-bar differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaWaypointOracle.java`, `tools/parity/test_waypoint_parity.py`).
//!
//! Each case line is one scenario with the same ops the oracle reads. The ops call the hooks the server calls
//! (`gameplay::waypoints::{tracking_start, tracking_end, moved, transmit_changed, receive_changed, locator_changed,
//! modify_icon}` on each level's `WaypointManager`), over a world built from the scenario's players. Every packet is
//! encoded as the wire bytes of `ClientboundTrackedWaypointPacket`, and the output is the oracle's: `case N`, then per
//! `tick` a `tick <n>` line and one `<receiver> <uuid> <hex>` line per packet.

use std::collections::{HashMap, HashSet};

use beichen_server::command::waypoint_cmds::WaypointManager;
use beichen_server::gameplay::waypoints::{self as wp, Actor, WaypointWorld};
use beichen_server::player::TrackingView;
use mc_protocol::packets::tracked_waypoint::{TrackedWaypoint, WaypointIcon, STYLE_BOWTIE, STYLE_DEFAULT};
use mc_protocol::Encode;
use mc_data::math::ChunkPos;
use uuid::Uuid;

/// The default transmit and receive range of a player (`Player.createAttributes`, `Player`).
const PLAYER_RANGE: f64 = 6.0E7;

/// One headless player as the scenario sets it up.
struct Pl {
    eid: i32,
    uuid: Uuid,
    pos: (f64, f64, f64),
    view: TrackingView,
    transmit_base: f64,
    receive_base: f64,
    crouch: bool,
    hide: bool,
    spectator: bool,
    first_tick: bool,
    icon: WaypointIcon,
    dim: usize,
    joined: bool,
    transmit_dirty: bool,
    receive_dirty: bool,
    /// `AttributeMap.getInstance` has built the instance (`AttributeSupplier.createInstance` → `replaceFrom`, which
    /// dirties it, `AttributeSupplier`). Reads through `getValue` do not build it.
    transmit_built: bool,
    receive_built: bool,
}

/// The first `getAttribute` of an attribute builds its instance, and building dirties it.
fn build_transmit(pl: &mut Pl) {
    if !pl.transmit_built {
        pl.transmit_built = true;
        pl.transmit_dirty = true;
    }
}

fn build_receive(pl: &mut Pl) {
    if !pl.receive_built {
        pl.receive_built = true;
        pl.receive_dirty = true;
    }
}

impl Pl {
    /// `Attributes.WAYPOINT_TRANSMIT_RANGE` with the crouch and helmet
    /// `ADD_MULTIPLIED_TOTAL -1` modifiers applied: any of them multiplies the base by 0.
    fn transmit(&self) -> f64 {
        if self.crouch || self.hide {
            0.0
        } else {
            self.transmit_base
        }
    }
}

/// The scenario's world: the players and the cross-entity facts the hooks read.
#[derive(Default)]
struct State {
    players: HashMap<i32, Pl>,
    order: Vec<i32>,
    passengers: HashSet<(i32, i32)>,
    locator: bool,
}

impl WaypointWorld for State {
    fn actor(&self, eid: i32) -> Option<Actor<'_>> {
        let p = self.players.get(&eid)?;
        Some(Actor {
            uuid: p.uuid,
            pos: p.pos,
            transmit_range: p.transmit(),
            receive_range: p.receive_base,
            spectator: p.spectator,
            first_tick: p.first_tick,
            view: Some(p.view),
            icon: &p.icon,
            team_rgb: None,
        })
    }

    fn locator_bar(&self) -> bool {
        self.locator
    }

    fn has_indirect_passenger(&self, source: i32, receiver: i32) -> bool {
        self.passengers.contains(&(source, receiver))
    }
}

fn int(case: &serde_json::Value, key: &str) -> Result<i64, String> {
    case.get(key).and_then(|v| v.as_i64()).ok_or_else(|| format!("no {key}"))
}

fn num(case: &serde_json::Value, key: &str) -> Result<f64, String> {
    case.get(key).and_then(|v| v.as_f64()).ok_or_else(|| format!("no {key}"))
}

fn flag(case: &serde_json::Value, key: &str) -> bool {
    case.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn style_of(case: &serde_json::Value) -> String {
    match case.get("style").and_then(|v| v.as_str()) {
        Some("minecraft:bowtie") => STYLE_BOWTIE.into(),
        _ => STYLE_DEFAULT.into(),
    }
}

fn color_of(case: &serde_json::Value) -> Option<i32> {
    case.get("color").and_then(|v| v.as_i64()).map(|c| c as i32)
}

fn uuid_of(eid: i32) -> Uuid {
    // `new UUID(0, eid)` on the oracle side.
    Uuid::from_u128(eid as u32 as u128)
}

fn pl_mut<'a>(state: &'a mut State, case: &serde_json::Value) -> Result<&'a mut Pl, String> {
    let eid = int(case, "eid")? as i32;
    state.players.get_mut(&eid).ok_or_else(|| format!("no player {eid}"))
}

/// Tracks the packets each player gets, in send order, as wire bytes.
#[derive(Default)]
struct Sent {
    by_eid: HashMap<i32, Vec<(String, String)>>,
}

impl Sent {
    fn record(&mut self, receiver: i32, packet: TrackedWaypoint) {
        let mut buf = Vec::new();
        packet.encode(&mut buf);
        let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        self.by_eid.entry(receiver).or_default().push((packet.uuid.to_string(), hex));
    }
}

/// The per-level managers and the sent log, split from the world so both can be borrowed.
struct Run {
    state: State,
    managers: [WaypointManager; 2],
    sent: Sent,
    ticks: usize,
}

impl Run {
    fn new() -> Self {
        Self {
            state: State { locator: true, ..Default::default() },
            managers: [WaypointManager::default(), WaypointManager::default()],
            sent: Sent::default(),
            ticks: 0,
        }
    }

    fn step(&mut self, case: &serde_json::Value) -> Result<Option<String>, String> {
        let op = case.get("op").and_then(|v| v.as_str()).ok_or("no op")?;
        let Run { state, managers, sent, ticks } = self;
        match op {
            "make" => {
                let eid = int(case, "eid")? as i32;
                let view = TrackingView {
                    center: ChunkPos::new(int(case, "cx")? as i32, int(case, "cz")? as i32),
                    view_distance: int(case, "vd")? as i32,
                };
                let icon = WaypointIcon { style: style_of(case), color: color_of(case) };
                let transmit_base = case.get("transmit").and_then(|v| v.as_f64()).unwrap_or(PLAYER_RANGE);
                let receive_base = case.get("receive").and_then(|v| v.as_f64()).unwrap_or(PLAYER_RANGE);
                state.players.insert(
                    eid,
                    Pl {
                        eid,
                        uuid: uuid_of(eid),
                        pos: (num(case, "x")?, num(case, "y")?, num(case, "z")?),
                        view,
                        transmit_base,
                        receive_base,
                        crouch: false,
                        hide: false,
                        spectator: flag(case, "spectator"),
                        first_tick: true,
                        icon,
                        dim: 0,
                        joined: false,
                        // The oracle writes a base with `getAttribute(...).setBaseValue`, which builds the instance.
                        transmit_dirty: case.get("transmit").is_some(),
                        receive_dirty: case.get("receive").is_some(),
                        transmit_built: case.get("transmit").is_some(),
                        receive_built: case.get("receive").is_some(),
                    },
                );
                state.order.push(eid);
            }
            "join" => {
                let eid = int(case, "eid")? as i32;
                let dim = int(case, "dim")? as usize;
                let pl = state.players.get_mut(&eid).ok_or("no player")?;
                pl.dim = dim;
                pl.joined = true;
                pl.first_tick = true;
                let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                wp::tracking_start(&mut managers[dim], &*state, &mut out, eid);
            }
            "leave" => {
                let pl = pl_mut(state, case)?;
                let dim = pl.dim;
                pl.joined = false;
                let eid = pl.eid;
                let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                wp::tracking_end(&mut managers[dim], &mut out, eid);
            }
            "move" => {
                let eid = int(case, "eid")? as i32;
                let pl = pl_mut(state, case)?;
                pl.pos = (num(case, "x")?, num(case, "y")?, num(case, "z")?);
                let dim = pl.dim;
                let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                wp::moved(&mut managers[dim], &*state, &mut out, eid);
            }
            "transmit" => {
                let pl = pl_mut(state, case)?;
                build_transmit(pl);
                let value = num(case, "value")?;
                if value != pl.transmit_base {
                    pl.transmit_base = value;
                    pl.transmit_dirty = true;
                }
            }
            "receive" => {
                let pl = pl_mut(state, case)?;
                build_receive(pl);
                let value = num(case, "value")?;
                if value != pl.receive_base {
                    pl.receive_base = value;
                    pl.receive_dirty = true;
                }
            }
            // `addOrUpdateTransientModifier` and `removeModifier` dirty the attribute only when the modifier changes.
            "crouch" => {
                let pl = pl_mut(state, case)?;
                build_transmit(pl);
                let on = flag(case, "on");
                if pl.crouch != on {
                    pl.crouch = on;
                    pl.transmit_dirty = true;
                }
            }
            "hide" => {
                let pl = pl_mut(state, case)?;
                build_transmit(pl);
                let on = flag(case, "on");
                if pl.hide != on {
                    pl.hide = on;
                    pl.transmit_dirty = true;
                }
            }
            "spectator" => pl_mut(state, case)?.spectator = flag(case, "on"),
            "invisible" => {
                // `Entity.setInvisible` moves no waypoint state.
                pl_mut(state, case)?;
            }
            "passenger" => {
                let source = int(case, "source")? as i32;
                let receiver = int(case, "receiver")? as i32;
                state.passengers.insert((source, receiver));
            }
            "icon" => {
                let eid = int(case, "eid")? as i32;
                let pl = pl_mut(state, case)?;
                pl.icon = WaypointIcon { style: style_of(case), color: color_of(case) };
                let dim = pl.dim;
                let icon = pl.icon.clone();
                let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                wp::modify_icon(&mut managers[dim], &*state, &mut out, eid, icon);
            }
            "dimension" => {
                let eid = int(case, "eid")? as i32;
                let to = int(case, "to")? as usize;
                let pl = state.players.get_mut(&eid).ok_or("no player")?;
                let from = pl.dim;
                pl.dim = to;
                let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                wp::tracking_end(&mut managers[from], &mut out, eid);
                wp::tracking_start(&mut managers[to], &*state, &mut out, eid);
            }
            "respawn" => {
                let eid = int(case, "eid")? as i32;
                let pl = pl_mut(state, case)?;
                let dim = pl.dim;
                pl.first_tick = true;
                let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                wp::tracking_end(&mut managers[dim], &mut out, eid);
                wp::tracking_start(&mut managers[dim], &*state, &mut out, eid);
            }
            "gamerule" => {
                let on = flag(case, "on");
                state.locator = on;
                for dim in 0..2 {
                    let players: Vec<i32> = state
                        .order
                        .iter()
                        .copied()
                        .filter(|e| state.players.get(e).is_some_and(|p| p.dim == dim && p.joined))
                        .collect();
                    let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                    wp::locator_changed(&mut managers[dim], &*state, &mut out, &players, on);
                }
            }
            "tick" => {
                for eid in state.order.clone() {
                    let pl = state.players.get_mut(&eid).ok_or("no player")?;
                    // Only an entity in a level ticks and flushes its attributes (LivingEntity); a
                    // dirty flag set while it is away waits for its first tick after the join.
                    if !pl.joined {
                        continue;
                    }
                    let dim = pl.dim;
                    let receive_dirty = std::mem::take(&mut pl.receive_dirty);
                    let transmit_dirty = std::mem::take(&mut pl.transmit_dirty);
                    let mut out = |r: i32, p: TrackedWaypoint| sent.record(r, p);
                    // `LivingEntity.onAttributeUpdated` for the flushed attributes. Vanilla iterates the dirty
                    // set (`AttributeMap.attributesToUpdate`, a hash set), whose order is identity-hash based and
                    // varies between JVM runs — observed flipping Track/Untrack pairs on 3/300 cases across
                    // reruns. The harness therefore pins transmit-before-receive here, in the server's
                    // `tick_player`, and in the oracle's `flushAttributes`.
                    if transmit_dirty {
                        wp::transmit_changed(&mut managers[dim], &*state, &mut out, eid);
                    }
                    if receive_dirty {
                        wp::receive_changed(&mut managers[dim], &*state, &mut out, eid);
                    }
                    state.players.get_mut(&eid).ok_or("no player")?.first_tick = false;
                }
                let line = format!("tick {}", *ticks);
                *ticks += 1;
                let mut rows: Vec<(i32, String, String)> = Vec::new();
                for eid in &state.order {
                    if let Some(list) = sent.by_eid.remove(eid) {
                        for (uuid, hex) in list {
                            rows.push((*eid, uuid, hex));
                        }
                    }
                }
                rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let mut text = line;
                for (eid, uuid, hex) in rows {
                    text.push_str(&format!("\n{eid} {uuid} {hex}"));
                }
                return Ok(Some(text));
            }
            other => return Err(format!("unsupported op {other}")),
        }
        Ok(None)
    }
}

fn run_case(case: &serde_json::Value) -> String {
    let mut run = Run::new();
    let mut out = String::new();
    let ops = match case.get("ops").and_then(|v| v.as_array()) {
        Some(ops) => ops,
        None => return "error no ops".into(),
    };
    for op in ops {
        match run.step(op) {
            Ok(Some(text)) => {
                out.push_str(&text);
                out.push('\n');
            }
            Ok(None) => {}
            Err(error) => return format!("{out}error {error}"),
        }
    }
    out
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe waypoint <resources dir> <cases.jsonl> <out.txt>");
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
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(case) => {
                let body = run_case(&case);
                out.push_str(body.trim_end_matches('\n'));
                out.push('\n');
            }
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
