//! `parity-probe move <resources> <cases.jsonl> <out.txt>` — the Rust side of the player-movement differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaMoveOracle.java`, driver `tools/parity/test_move_parity.py`).
//!
//! One TestServer over an empty world and one connected player serve every case. A case sets its blocks, puts the
//! player in the oracle's start state (`Server::probe_move_reset`), then feeds its packets through the server's own
//! move handler (`Server::probe_move_packet`, the wire's dispatch) or its connection tick (`probe_move_tick`). The
//! player's connection is a capture handle, so the disconnects the move path sends are read back as kicks, and a
//! teleport is read from the teleport id the server advanced.
//!
//! Output has one line per packet, the oracle's format: the events (`ok`, `tp id=… pos=… rot=… rel=…`, `kick …`), then
//! `pos=`, `on=` and `fall=`. Doubles print as IEEE bits, so the outputs diff byte for byte.

use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_serverbound as sb;
use mc_protocol::packets::play_serverbound::ServerboundPlay;
use serde_json::Value;

fn hex64(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

fn hex32(value: f32) -> String {
    format!("{:08x}", value.to_bits())
}

/// A number the oracle writes as a string (`Double.parseDouble`/`Float.parseFloat` parse the same text).
fn num(case: &Value, key: &str) -> Result<f64, String> {
    let v = case.get(key).ok_or_else(|| format!("no {key}"))?;
    parse_num(v)
}

fn parse_num(v: &Value) -> Result<f64, String> {
    match v {
        Value::String(s) => s.parse::<f64>().map_err(|e| format!("bad number {s}: {e}")),
        Value::Number(n) => n.as_f64().ok_or_else(|| format!("bad number {n}")),
        other => Err(format!("bad number {other}")),
    }
}

fn num32(case: &Value, key: &str) -> Result<f32, String> {
    let v = case.get(key).ok_or_else(|| format!("no {key}"))?;
    match v {
        Value::String(s) => s.parse::<f32>().map_err(|e| format!("bad float {s}: {e}")),
        other => Err(format!("bad float {other}")),
    }
}

fn flag(case: &Value, key: &str) -> bool {
    case.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn int(v: &Value) -> Result<i64, String> {
    v.as_i64().ok_or_else(|| format!("bad int {v}"))
}

/// A cell's block state: `block` and its `props`, the oracle's `VanillaFallOracle.state`.
fn cell_state(cell: &Value) -> Result<BlockState, String> {
    let name = cell.get("block").and_then(Value::as_str).ok_or("no block")?;
    let mut state = Block::from_name(name).ok_or_else(|| format!("block {name}"))?.default_state();
    if let Some(props) = cell.get("props").and_then(Value::as_object) {
        for (key, value) in props {
            let value = value.as_str().ok_or_else(|| format!("prop {key} is not a string"))?;
            state = state.with_property(key, value).ok_or_else(|| format!("prop {key}={value} on {name}"))?;
        }
    }
    Ok(state)
}

fn vec_of(case: &Value, key: &str) -> Result<Vec3, String> {
    let items = case.get(key).and_then(Value::as_array).ok_or_else(|| format!("no vector {key}"))?;
    let at = |i: usize| items.get(i).ok_or_else(|| format!("short vector {key}")).and_then(parse_num);
    Ok(Vec3::new(at(0)?, at(1)?, at(2)?))
}

/// The serverbound move packet of one case entry (`kind` pos, posrot, rot or status).
fn move_packet(k: &Value) -> Result<ServerboundPlay, String> {
    let kind = k.get("kind").and_then(Value::as_str).ok_or("no kind")?;
    let on_ground = flag(k, "on");
    let horizontal_collision = flag(k, "hc");
    Ok(match kind {
        "pos" => ServerboundPlay::MovePlayerPos(sb::MovePlayerPos {
            x: num(k, "x")?,
            y: num(k, "y")?,
            z: num(k, "z")?,
            on_ground,
            horizontal_collision,
        }),
        "posrot" => ServerboundPlay::MovePlayerPosRot(sb::MovePlayerPosRot {
            x: num(k, "x")?,
            y: num(k, "y")?,
            z: num(k, "z")?,
            y_rot: num32(k, "yaw")?,
            x_rot: num32(k, "pitch")?,
            on_ground,
            horizontal_collision,
        }),
        "rot" => ServerboundPlay::MovePlayerRot(sb::MovePlayerRot {
            y_rot: num32(k, "yaw")?,
            x_rot: num32(k, "pitch")?,
            on_ground,
            horizontal_collision,
        }),
        "status" => ServerboundPlay::MovePlayerStatusOnly(sb::MovePlayerStatusOnly { on_ground, horizontal_collision }),
        other => return Err(format!("kind {other}")),
    })
}

/// The player's move state rendered as the oracle's `pos=… on=… fall=…`.
fn state_text(server: &Server, eid: i32) -> String {
    match server.probe_move_state(eid) {
        Some((pos, on_ground, fall, ..)) => position_text(pos, on_ground, fall),
        None => "pos=missing".to_string(),
    }
}

fn position_text(pos: Vec3, on_ground: bool, fall: f64) -> String {
    format!("pos={},{},{} on={} fall={}", hex64(pos.x), hex64(pos.y), hex64(pos.z), u8::from(on_ground), hex64(fall))
}

/// The vehicle state the probe prints, as the oracle's `vehicleState`: feet position, onGround, fall distance and
/// deltaMovement.
fn vehicle_text(state: Option<(Vec3, bool, f64, Vec3)>) -> String {
    match state {
        Some((feet, on_ground, fall, vel)) => format!(
            "veh={},{},{} von={} vfall={} vvel={},{},{}",
            hex64(feet.x),
            hex64(feet.y),
            hex64(feet.z),
            u8::from(on_ground),
            hex64(fall),
            hex64(vel.x),
            hex64(vel.y),
            hex64(vel.z)
        ),
        None => "veh=missing".to_string(),
    }
}

/// A `vmove` packet: `ServerboundMoveVehiclePacket`'s position, rotation and onGround.
fn vehicle_move_packet(k: &Value) -> Result<sb::MoveVehicle, String> {
    Ok(sb::MoveVehicle {
        position: Vec3::new(num(k, "x")?, num(k, "y")?, num(k, "z")?),
        y_rot: num32(k, "yaw")?,
        x_rot: num32(k, "pitch")?,
        on_ground: flag(k, "on"),
    })
}

fn read_varint(bytes: &[u8], at: &mut usize) -> Option<i32> {
    let mut value = 0i32;
    for shift in (0..35).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= i32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The `ClientboundMoveVehiclePacket` a connection frame carries, as the oracle's `vtp pos=… rot=…` event; `None` for
/// any other frame.
fn move_vehicle_frame(frame: &[u8]) -> Option<String> {
    let mut at = 0;
    read_varint(frame, &mut at)?;
    if read_varint(frame, &mut at)? != mc_protocol::packets::play_clientbound_world::MoveVehicle::ID {
        return None;
    }
    let body = frame.get(at..at + 32)?;
    let f64_at = |i: usize| f64::from_be_bytes(body[i..i + 8].try_into().unwrap());
    let f32_at = |i: usize| f32::from_be_bytes(body[i..i + 4].try_into().unwrap());
    Some(format!(
        "vtp pos={},{},{} rot={},{}",
        hex64(f64_at(0)),
        hex64(f64_at(8)),
        hex64(f64_at(16)),
        hex32(f32_at(24)),
        hex32(f32_at(28))
    ))
}

/// The `ClientboundPlayerPosition` a connection frame carries, as the oracle's `tp id=… pos=… rot=… rel=…` event (the
/// relative count is the bits of the relatives mask); `None` for any other frame.
fn player_position_frame(frame: &[u8]) -> Option<String> {
    let mut at = 0;
    read_varint(frame, &mut at)?;
    if read_varint(frame, &mut at)? != mc_protocol::packets::play_clientbound_world::PlayerPosition::ID {
        return None;
    }
    let teleport_id = read_varint(frame, &mut at)?;
    // Position, delta movement, yaw, pitch, then the relatives mask (`ByteBufCodecs.INT`).
    let body = frame.get(at..at + 60)?;
    let f64_at = |i: usize| f64::from_be_bytes(body[i..i + 8].try_into().unwrap());
    let f32_at = |i: usize| f32::from_be_bytes(body[i..i + 4].try_into().unwrap());
    let relatives = i32::from_be_bytes(body[56..60].try_into().unwrap());
    Some(format!(
        "tp id={teleport_id} pos={},{},{} rot={},{} rel={}",
        hex64(f64_at(0)),
        hex64(f64_at(8)),
        hex64(f64_at(16)),
        hex32(f32_at(48)),
        hex32(f32_at(52)),
        relatives.count_ones()
    ))
}

fn run_case(srv: &mut TestServer, eid: i32, case: &Value, out: &mut String) -> Result<(), String> {
    // The case's vehicle (`VanillaMoveOracle`'s `vehicle` field), summoned before the server borrow below.
    let vehicle = match case.get("vehicle") {
        Some(v) => {
            let kind = v.get("type").and_then(Value::as_str).ok_or("vehicle without type")?;
            let at = vec_of(v, "start")?;
            Some(srv.summon_eid(&format!("minecraft:{kind}"), at.x, at.y, at.z, "{}"))
        }
        None => None,
    };
    let server = &mut srv.server;
    server.core.config.allow_flight = flag(case, "allow_flight");
    let border = case.get("border").ok_or("no border")?;
    server.probe_move_border(eid, num(border, "cx")?, num(border, "cz")?, num(border, "size")?);
    let level = server.players.players.get(&eid).ok_or("no player")?.level;
    // Blocks of the case, replaced by air when it ends.
    let cells: Vec<(BlockPos, BlockState)> = case
        .get("cells")
        .and_then(Value::as_array)
        .ok_or("no cells")?
        .iter()
        .map(|cell| {
            let at = cell.get("at").and_then(Value::as_array).ok_or("cell without at")?;
            let pos = BlockPos::new(int(&at[0])? as i32, int(&at[1])? as i32, int(&at[2])? as i32);
            Ok((pos, cell_state(cell)?))
        })
        .collect::<Result<_, String>>()?;
    let air = Block::from_name("minecraft:air").ok_or("no air")?.default_state();
    for (pos, state) in &cells {
        // The oracle writes each cell's state straight into its world map (`VanillaBlockUpdateOracle.build`), with no
        // neighbour updates: a fence stays unconnected unless the case says otherwise. `Level.setBlock` would connect it.
        server.level_mut(level).world.set_block(*pos, *state);
    }
    let result = run_packets(server, eid, vehicle, case, out);
    for (pos, _) in &cells {
        server.level_mut(level).world.set_block(*pos, air);
    }
    if let Some(v) = vehicle {
        server.remove_entity(v);
    }
    result
}

/// The packets of one case, from the oracle's start state: the player (and its vehicle, mounted) put where the oracle
/// puts them, then each packet through the server's own dispatch.
fn run_packets(
    server: &mut Server,
    eid: i32,
    vehicle: Option<i32>,
    case: &Value,
    out: &mut String,
) -> Result<(), String> {
    let start = vec_of(case, "start")?;
    server.probe_move_reset(
        eid,
        start,
        num32(case, "yaw")?,
        num32(case, "pitch")?,
        flag(case, "on_ground"),
        case.get("gamemode").and_then(Value::as_i64).unwrap_or(0) as i32,
        flag(case, "elytra"),
    );
    let mut rx = server.probe_capture_conn(eid).ok_or("no player for capture")?;
    let driverless = case.get("vehicle").is_some_and(|vj| flag(vj, "driverless"));
    if let (Some(v), true) = (vehicle, driverless) {
        // A riderless vehicle (`VanillaMoveOracle`'s `driverless`): placed, never mounted.
        let vj = case.get("vehicle").ok_or("no vehicle")?;
        server.probe_vehicle_place(v, vec_of(vj, "start")?, vec_of(vj, "vel")?, num32(vj, "yaw")?, num32(vj, "pitch")?, flag(vj, "on_ground"));
        out.push_str(&format!("init ok | {} | {}\n", state_text(server, eid), vehicle_text(server.probe_vehicle_state(v))));
    } else if let Some(v) = vehicle {
        let vj = case.get("vehicle").ok_or("no vehicle")?;
        let mounted = server.probe_vehicle_mount(
            eid,
            v,
            vec_of(vj, "start")?,
            vec_of(vj, "vel")?,
            num32(vj, "yaw")?,
            num32(vj, "pitch")?,
            flag(vj, "on_ground"),
        );
        // The frames of the mount: the seat teleport a player gets (`ServerPlayer.startRiding`) is part of the init line.
        let mut mount_events: Vec<String> = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            if let beichen_server::net::OutMsg::Frame(bytes) = msg {
                mount_events.extend(move_vehicle_frame(&bytes).or_else(|| player_position_frame(&bytes)));
            }
        }
        if !mounted {
            out.push_str("init mount refused\n");
            return Ok(());
        }
        let mount_events = if mount_events.is_empty() { "ok".to_string() } else { mount_events.join(" ; ") };
        out.push_str(&format!("init {mount_events} | {} | {}\n", state_text(server, eid), vehicle_text(server.probe_vehicle_state(v))));
    }
    let packets = case.get("packets").and_then(Value::as_array).ok_or("no packets")?;
    for (index, k) in packets.iter().enumerate() {
        let kind = k.get("kind").and_then(Value::as_str).unwrap_or("");
        // Rejection disconnects and removes the player synchronously. Keep the
        // last authoritative state to compare with the oracle on that packet.
        let (pos, on_ground, fall, ..) = server.probe_move_state(eid).ok_or("missing player before packet")?;
        // A kick immediately saves and unloads the root vehicle with its
        // rider. The Java listener records the rejection before teardown.
        let vehicle_before = vehicle.and_then(|v| server.probe_vehicle_state(v));
        let mut disconnected = false;
        let head = match kind {
            // The client's tick end resets the per-tick flags, then the connection ticks (`tickPlayer`).
            "tick" => {
                server.probe_move_client_tick_end(eid);
                server.probe_move_tick(eid);
                format!("t{index}")
            }
            // `handleMoveVehicle`, through the wire's dispatch.
            "vmove" => {
                server.probe_move_packet(eid, ServerboundPlay::MoveVehicle(vehicle_move_packet(k)?));
                format!("v{index}")
            }
            // `ServerLevel.tickNonPassenger` of the riderless vehicle (`commonTick`, then `tick`).
            "vtick" => {
                server.probe_vehicle_tick(vehicle.ok_or("vtick without vehicle")?);
                format!("w{index}")
            }
            "dismount" => {
                server.probe_vehicle_dismount(eid);
                format!("d{index}")
            }
            "remount" => {
                let v = vehicle.ok_or("remount without vehicle")?;
                server.probe_vehicle_remount(eid, v);
                format!("r{index}")
            }
            _ => {
                server.probe_move_packet(eid, move_packet(k)?);
                format!("p{index}")
            }
        };
        let mut events: Vec<String> = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            match msg {
                beichen_server::net::OutMsg::Frame(bytes) => {
                    events.extend(move_vehicle_frame(&bytes).or_else(|| player_position_frame(&bytes)))
                }
                beichen_server::net::OutMsg::Disconnect { reason, .. } => {
                    // The disconnect's translation key (the move kicks are `Text::translatable`, as the oracle sends them).
                    let key = match &reason.content {
                        mc_protocol::text::TextContent::Translatable { key, .. } => key.clone(),
                        mc_protocol::text::TextContent::Text(s) => s.clone(),
                        other => format!("{other:?}"),
                    };
                    events.push(format!("kick {key}"));
                    disconnected = true;
                }
                _ => {}
            }
        }
        let events = if events.is_empty() { "ok".to_string() } else { events.join(" ; ") };
        let state = if disconnected {
            if server.probe_move_state(eid).is_some() {
                return Err("disconnected player still present".into());
            }
            position_text(pos, on_ground, fall)
        } else {
            state_text(server, eid)
        };
        out.push_str(&format!("{head} {events} | {state}"));
        if let Some(v) = vehicle {
            let current = server.probe_vehicle_state(v);
            let sampled = if disconnected { current.or(vehicle_before) } else { current };
            out.push_str(&format!(" | {}", vehicle_text(sampled)));
        }
        out.push('\n');
        if disconnected {
            break;
        }
    }
    Ok(())
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe move <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let profiles = concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles");
    let mut srv = TestServer::with_profile_empty_world("vanilla", profiles).expect("boot the empty-world server");
    let mut eid = None;
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        out.push_str(&format!("case {index}\n"));
        let case: Value = match serde_json::from_str(line) {
            Ok(case) => case,
            Err(error) => {
                out.push_str(&format!("error parse {error}\n"));
                continue;
            }
        };
        // A kick really removes the player. Never let one invalid packet
        // turn every later independent case into a missing-player error.
        let player = *eid.get_or_insert_with(|| {
            // A fresh profile cannot restore a previous case's saved mount.
            let name = format!("MoveProbe{index}");
            let _client = FakeClient::connect(&mut srv, &name);
            srv.eid(&name)
        });
        if let Err(error) = run_case(&mut srv, player, &case, &mut out) {
            out.push_str(&format!("error {error}\n"));
        }
        if !srv.server.players.players.contains_key(&player) {
            eid = None;
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
