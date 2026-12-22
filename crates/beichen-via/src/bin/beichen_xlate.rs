//! `beichen_xlate`: command-line packet stream translator matching Refract's `tools/xlate` seam.
//!
//! ```text
//! beichen_xlate --server <protocol> --client <protocol> --state <state> --bound <bound>
//!               [--reverse-out <file>] [--settings <toml>] [--strict] [--mappings <path>]
//! ```
//!
//! Streams use unencrypted, uncompressed frames (`VarInt length | VarInt packet_id | body`).
//! With `--bound both`, each input frame has a 1-byte direction prefix (`0` clientbound,
//! `1` serverbound) after its length, and each output frame carries that byte plus the
//! source input packet index (VarInt) before its packet ID.
//!
//! Currently supports `763..=779` via `beichen_via::ViaSession`; older protocols exit with
//! status `2` and a JSON `{"kind":"chain",...}` error line on stderr.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::ExitCode;

use beichen_via::{
    ConfigClientbound, ConfigServerbound, Direction, LoginClientbound, LoginServerbound, Phase,
    PlayClientbound, PlayServerbound, ProtocolVersion, ViaMappings, ViaSession,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundMode {
    Clientbound,
    Serverbound,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtState {
    Handshake,
    Status,
    Phase(Phase),
}

impl ExtState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Handshake => "handshake",
            Self::Status => "status",
            Self::Phase(Phase::Login) => "login",
            Self::Phase(Phase::Configuration) => "configuration",
            Self::Phase(Phase::Play) => "play",
        }
    }
}

struct Args {
    server: i32,
    client: i32,
    state_arg: String,
    bound: BoundMode,
    reverse_out: Option<String>,
    _settings: Option<String>,
    _strict: bool,
    mappings: Option<String>,
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn emit_note(kind: &str, packet: i64, message: &str) {
    let _ = writeln!(
        io::stderr(),
        "{{\"kind\":{},\"packet\":{},\"message\":{}}}",
        json_str(kind),
        packet,
        json_str(message)
    );
}

#[allow(clippy::too_many_arguments)]
fn emit_problem(
    kind: &str,
    packet: i64,
    step: &str,
    protocol: i32,
    state: &str,
    bound: &str,
    id: i32,
    name: &str,
    message: &str,
) {
    let _ = writeln!(
        io::stderr(),
        "{{\"kind\":{},\"packet\":{},\"step\":{},\"protocol\":{},\"state\":{},\"bound\":{},\"id\":{},\"name\":{},\"message\":{}}}",
        json_str(kind),
        packet,
        json_str(step),
        protocol,
        json_str(state),
        json_str(bound),
        id,
        json_str(name),
        json_str(message)
    );
}

fn write_varint(out: &mut Vec<u8>, v: i32) {
    let mut x = v as u32;
    loop {
        let mut b = (x & 0x7f) as u8;
        x >>= 7;
        if x != 0 {
            b |= 0x80;
        }
        out.push(b);
        if x == 0 {
            break;
        }
    }
}

fn varint_len(v: i32) -> usize {
    let mut x = v as u32;
    let mut n = 1;
    while x >= 0x80 {
        x >>= 7;
        n += 1;
    }
    n
}

enum VarIntRead {
    Ok(i32, usize),
    NeedMore,
    Err(&'static str),
}

fn read_varint_prefix(buf: &[u8], start: usize) -> VarIntRead {
    let mut val = 0u32;
    let mut shift = 0u32;
    let mut pos = start;
    loop {
        let Some(&b) = buf.get(pos) else {
            return VarIntRead::NeedMore;
        };
        pos += 1;
        val |= u32::from(b & 0x7f) << shift;
        if b < 0x80 {
            return VarIntRead::Ok(val as i32, pos - start);
        }
        shift += 7;
        if shift >= 35 {
            return VarIntRead::Err("VarInt longer than 5 bytes");
        }
    }
}

fn put_packet(out: &mut Vec<u8>, id: i32, body: &[u8]) -> Result<(), &'static str> {
    let payload_len = varint_len(id)
        .checked_add(body.len())
        .ok_or("packet length overflow")?;
    if payload_len == 0 || payload_len > i32::MAX as usize {
        return Err("packet length out of range");
    }
    write_varint(out, payload_len as i32);
    write_varint(out, id);
    out.extend_from_slice(body);
    Ok(())
}

fn put_labelled(out: &mut Vec<u8>, dir: Direction, number: i64, id: i32, body: &[u8]) -> Result<(), &'static str> {
    let dir_byte = match dir {
        Direction::Clientbound => 0u8,
        Direction::Serverbound => 1u8,
    };
    let num_i32 = i32::try_from(number).unwrap_or(i32::MAX);
    let payload_len = 1usize
        .checked_add(varint_len(num_i32))
        .and_then(|n| n.checked_add(varint_len(id)))
        .and_then(|n| n.checked_add(body.len()))
        .ok_or("labelled packet length overflow")?;
    if payload_len > i32::MAX as usize {
        return Err("labelled packet length out of range");
    }
    write_varint(out, payload_len as i32);
    out.push(dir_byte);
    write_varint(out, num_i32);
    write_varint(out, id);
    out.extend_from_slice(body);
    Ok(())
}

fn packet_name(maps: &ViaMappings, phase: Phase, dir: Direction, ver: ProtocolVersion, id: i32) -> &'static str {
    let Some(canon) = maps.raw_to_canonical(phase, dir, ver, id) else {
        return "";
    };
    match (phase, dir) {
        (Phase::Login, Direction::Clientbound) => {
            LoginClientbound::from_u16(canon).map_or("", LoginClientbound::resource_name)
        }
        (Phase::Login, Direction::Serverbound) => {
            LoginServerbound::from_u16(canon).map_or("", LoginServerbound::resource_name)
        }
        (Phase::Configuration, Direction::Clientbound) => {
            ConfigClientbound::from_u16(canon).map_or("", ConfigClientbound::resource_name)
        }
        (Phase::Configuration, Direction::Serverbound) => {
            ConfigServerbound::from_u16(canon).map_or("", ConfigServerbound::resource_name)
        }
        (Phase::Play, Direction::Clientbound) => {
            PlayClientbound::from_u16(canon).map_or("", PlayClientbound::resource_name)
        }
        (Phase::Play, Direction::Serverbound) => {
            PlayServerbound::from_u16(canon).map_or("", PlayServerbound::resource_name)
        }
    }
}

fn rewrite_handshake(body: &[u8], server_proto: i32) -> Result<(Vec<u8>, i32), &'static str> {
    let (_proto, p_len) = match read_varint_prefix(body, 0) {
        VarIntRead::Ok(v, l) => (v, l),
        _ => return Err("truncated handshake protocol version"),
    };
    let (host_len, h_len) = match read_varint_prefix(body, p_len) {
        VarIntRead::Ok(v, l) if v >= 0 => (v as usize, l),
        _ => return Err("invalid handshake host length"),
    };
    let after_host = p_len
        .checked_add(h_len)
        .and_then(|n| n.checked_add(host_len))
        .ok_or("handshake host overflow")?;
    let after_port = after_host
        .checked_add(2)
        .ok_or("handshake port overflow")?;
    if after_port >= body.len() {
        return Err("truncated handshake port/intent");
    }
    let (intent, i_len) = match read_varint_prefix(body, after_port) {
        VarIntRead::Ok(v, l) => (v, l),
        _ => return Err("invalid handshake intent"),
    };
    if after_port + i_len != body.len() {
        return Err("trailing bytes in handshake");
    }
    let mut out = Vec::with_capacity(body.len() + 5);
    write_varint(&mut out, server_proto);
    out.extend_from_slice(&body[p_len..]);
    Ok((out, intent))
}

fn advance_phase_after_packet(
    maps: &ViaMappings,
    phase: Phase,
    dir: Direction,
    src_ver: ProtocolVersion,
    raw_id: i32,
    client_ver: ProtocolVersion,
    server_ver: ProtocolVersion,
    client_state: &mut ExtState,
    server_state: &mut ExtState,
) {
    let Some(canon) = maps.raw_to_canonical(phase, dir, src_ver, raw_id) else {
        return;
    };
    match (phase, dir) {
        (Phase::Login, Direction::Clientbound) => {
            if LoginClientbound::from_u16(canon) == Some(LoginClientbound::LoginFinished)
                && !client_ver.has_configuration_phase()
            {
                *client_state = ExtState::Phase(Phase::Play);
                if !server_ver.has_configuration_phase() {
                    *server_state = ExtState::Phase(Phase::Play);
                }
            }
        }
        (Phase::Login, Direction::Serverbound) => {
            if LoginServerbound::from_u16(canon) == Some(LoginServerbound::LoginAcknowledged) {
                if client_ver.has_configuration_phase() {
                    *client_state = ExtState::Phase(Phase::Configuration);
                }
                if server_ver.has_configuration_phase() {
                    *server_state = ExtState::Phase(Phase::Configuration);
                }
            }
        }
        (Phase::Configuration, Direction::Clientbound) => {
            if ConfigClientbound::from_u16(canon) == Some(ConfigClientbound::FinishConfiguration) {
                *server_state = ExtState::Phase(Phase::Play);
                if !client_ver.has_configuration_phase() {
                    *client_state = ExtState::Phase(Phase::Play);
                }
            }
        }
        (Phase::Configuration, Direction::Serverbound) => {
            if ConfigServerbound::from_u16(canon) == Some(ConfigServerbound::FinishConfiguration) {
                *client_state = ExtState::Phase(Phase::Play);
            }
        }
        (Phase::Play, Direction::Clientbound) => {
            if PlayClientbound::from_u16(canon) == Some(PlayClientbound::StartConfiguration) {
                *server_state = ExtState::Phase(Phase::Configuration);
            }
        }
        (Phase::Play, Direction::Serverbound) => {
            if PlayServerbound::from_u16(canon) == Some(PlayServerbound::ConfigurationAcknowledged)
            {
                *client_state = ExtState::Phase(Phase::Configuration);
            }
        }
    }
}

fn parse_args() -> Result<Args, String> {
    let mut server = None;
    let mut client = None;
    let mut state_arg = None;
    let mut bound = None;
    let mut reverse_out = None;
    let mut settings = None;
    let mut strict = false;
    let mut mappings = None;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let (flag, inline_val) = match arg.split_once('=') {
            Some((k, v)) => (k, Some(v.to_owned())),
            None => (arg.as_str(), None),
        };
        let mut take_val = |name: &str| -> Result<String, String> {
            if let Some(v) = inline_val.clone() {
                Ok(v)
            } else {
                it.next().ok_or_else(|| format!("missing value for {name}"))
            }
        };
        match flag {
            "--server" => {
                let s = take_val("--server")?;
                server = Some(
                    s.parse::<i32>()
                        .map_err(|_| format!("invalid --server protocol `{s}`"))?,
                );
            }
            "--client" => {
                let s = take_val("--client")?;
                client = Some(
                    s.parse::<i32>()
                        .map_err(|_| format!("invalid --client protocol `{s}`"))?,
                );
            }
            "--state" => {
                state_arg = Some(take_val("--state")?);
            }
            "--bound" => {
                let s = take_val("--bound")?;
                bound = Some(match s.as_str() {
                    "clientbound" => BoundMode::Clientbound,
                    "serverbound" => BoundMode::Serverbound,
                    "both" => BoundMode::Both,
                    other => {
                        return Err(format!(
                            "--bound must be clientbound, serverbound or both, not `{other}`"
                        ));
                    }
                });
            }
            "--reverse-out" => reverse_out = Some(take_val("--reverse-out")?),
            "--settings" => settings = Some(take_val("--settings")?),
            "--strict" => strict = true,
            "--mappings" => mappings = Some(take_val("--mappings")?),
            "-h" | "--help" => {
                println!(
                    "usage: beichen_xlate --server <proto> --client <proto> --state <handshake|status|login|configuration|play|join> --bound <clientbound|serverbound|both> [--reverse-out <file>] [--settings <toml>] [--strict] [--mappings <path>]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }

    Ok(Args {
        server: server.ok_or_else(|| "missing required --server <protocol>".to_owned())?,
        client: client.ok_or_else(|| "missing required --client <protocol>".to_owned())?,
        state_arg: state_arg.ok_or_else(|| "missing required --state <state>".to_owned())?,
        bound: bound.ok_or_else(|| "missing required --bound <bound>".to_owned())?,
        reverse_out,
        _settings: settings,
        _strict: strict,
        mappings,
    })
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            emit_note("usage", -1, &msg);
            return ExitCode::from(2);
        }
    };

    let (mut client_state, mut server_state) = match args.state_arg.as_str() {
        "handshake" => (ExtState::Handshake, ExtState::Handshake),
        "status" => (ExtState::Status, ExtState::Status),
        "login" => (ExtState::Phase(Phase::Login), ExtState::Phase(Phase::Login)),
        "configuration" => (
            ExtState::Phase(Phase::Configuration),
            ExtState::Phase(Phase::Configuration),
        ),
        "play" => (ExtState::Phase(Phase::Play), ExtState::Phase(Phase::Play)),
        "join" => (
            ExtState::Phase(Phase::Configuration),
            ExtState::Phase(Phase::Configuration),
        ),
        other => {
            emit_note(
                "usage",
                -1,
                &format!(
                    "--state must be handshake, status, login, configuration, play or join, not `{other}`"
                ),
            );
            return ExitCode::from(2);
        }
    };

    let Some(server_ver) = ProtocolVersion::from_protocol(args.server) else {
        emit_note(
            "chain",
            -1,
            &format!(
                "unsupported server protocol {} (beichen_xlate supports 763..=779)",
                args.server
            ),
        );
        return ExitCode::from(2);
    };
    let Some(client_ver) = ProtocolVersion::from_protocol(args.client) else {
        emit_note(
            "chain",
            -1,
            &format!(
                "unsupported client protocol {} (beichen_xlate supports 763..=779)",
                args.client
            ),
        );
        return ExitCode::from(2);
    };

    if args.state_arg == "join" {
        if !client_ver.has_configuration_phase() {
            client_state = ExtState::Phase(Phase::Play);
        }
        if !server_ver.has_configuration_phase() {
            server_state = ExtState::Phase(Phase::Play);
        }
    }

    let init_res = match args.mappings.as_deref() {
        Some(path) => ViaMappings::init(Path::new(path)),
        None => ViaMappings::init_from_env(),
    };
    if let Err(err) = init_res {
        emit_note("chain", -1, &format!("failed to load ViaMappings: {err}"));
        return ExitCode::from(2);
    }
    let maps = ViaMappings::global();
    let step_label = format!("beichen_via_{}_{}", args.client, args.server);

    let mut session = ViaSession::new(client_ver, server_ver);
    let mut input = Vec::new();
    let mut read_buf = [0u8; 65536];
    let mut reverse_out = Vec::new();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut packet_num = 0i64;
    let mut failed = 0i64;
    let mut broken: Option<String> = None;

    let stdin = io::stdin();
    let mut stdin_lock = stdin.lock();

    loop {
        let got = match stdin_lock.read(&mut read_buf) {
            Ok(n) => n,
            Err(e) => {
                broken = Some(format!("stdin read error: {e}"));
                break;
            }
        };
        if got > 0 {
            input.extend_from_slice(&read_buf[..got]);
        }

        let mut consumed = 0usize;
        let mut out_batch = Vec::new();

        while consumed < input.len() {
            let (frame_len, len_size) = match read_varint_prefix(&input, consumed) {
                VarIntRead::Ok(v, s) => (v, s),
                VarIntRead::NeedMore => break,
                VarIntRead::Err(msg) => {
                    broken = Some(msg.to_owned());
                    break;
                }
            };
            if frame_len <= 0 {
                broken = Some("Frame length cannot be zero or negative".to_owned());
                break;
            }
            let span_start = consumed + len_size;
            let Some(span_end) = span_start.checked_add(frame_len as usize) else {
                broken = Some("Frame length overflow".to_owned());
                break;
            };
            if span_end > input.len() {
                break;
            }

            let (dir, pkt_start) = match args.bound {
                BoundMode::Clientbound => (Direction::Clientbound, span_start),
                BoundMode::Serverbound => (Direction::Serverbound, span_start),
                BoundMode::Both => {
                    if span_start >= span_end {
                        broken = Some(format!("packet {packet_num} missing direction byte"));
                        break;
                    }
                    let d = match input[span_start] {
                        0 => Direction::Clientbound,
                        1 => Direction::Serverbound,
                        other => {
                            broken = Some(format!(
                                "packet {packet_num} has invalid direction byte {other}"
                            ));
                            break;
                        }
                    };
                    (d, span_start + 1)
                }
            };

            let (raw_id, id_size) = match read_varint_prefix(&input[..span_end], pkt_start) {
                VarIntRead::Ok(v, s) => (v, s),
                VarIntRead::NeedMore => {
                    broken = Some(format!("packet {packet_num} has truncated packet ID"));
                    break;
                }
                VarIntRead::Err(msg) => {
                    broken = Some(format!("packet {packet_num} has invalid packet ID: {msg}"));
                    break;
                }
            };
            let body = &input[pkt_start + id_size..span_end];

            let (src_ver, src_state, bound_str) = match dir {
                Direction::Clientbound => (server_ver, server_state, "clientbound"),
                Direction::Serverbound => (client_ver, client_state, "serverbound"),
            };

            match src_state {
                ExtState::Handshake => {
                    if dir == Direction::Serverbound && raw_id == 0 {
                        match rewrite_handshake(body, server_ver.protocol()) {
                            Ok((rewritten, intent)) => {
                                let res = match args.bound {
                                    BoundMode::Both => {
                                        put_labelled(&mut out_batch, dir, packet_num, 0, &rewritten)
                                    }
                                    _ => put_packet(&mut out_batch, 0, &rewritten),
                                };
                                if let Err(msg) = res {
                                    emit_note("unframeable", packet_num, msg);
                                }
                                let next = match intent {
                                    1 => ExtState::Status,
                                    2 | 3 => ExtState::Phase(Phase::Login),
                                    _ => ExtState::Handshake,
                                };
                                client_state = next;
                                server_state = next;
                            }
                            Err(msg) => {
                                failed += 1;
                                emit_problem(
                                    "handler_failed",
                                    packet_num,
                                    &step_label,
                                    src_ver.protocol(),
                                    src_state.as_str(),
                                    bound_str,
                                    raw_id,
                                    "intention",
                                    msg,
                                );
                            }
                        }
                    } else {
                        let res = match args.bound {
                            BoundMode::Both => {
                                put_labelled(&mut out_batch, dir, packet_num, raw_id, body)
                            }
                            _ => put_packet(&mut out_batch, raw_id, body),
                        };
                        if let Err(msg) = res {
                            emit_note("unframeable", packet_num, msg);
                        }
                    }
                }
                ExtState::Status => {
                    let res = match args.bound {
                        BoundMode::Both => {
                            put_labelled(&mut out_batch, dir, packet_num, raw_id, body)
                        }
                        _ => put_packet(&mut out_batch, raw_id, body),
                    };
                    if let Err(msg) = res {
                        emit_note("unframeable", packet_num, msg);
                    }
                }
                ExtState::Phase(phase) => {
                    let pkt_name = packet_name(maps, phase, dir, src_ver, raw_id);
                    if !session.is_passthrough() && pkt_name.is_empty() {
                        emit_problem(
                            "unknown_packet",
                            packet_num,
                            &step_label,
                            src_ver.protocol(),
                            phase_name(phase),
                            bound_str,
                            raw_id,
                            "",
                            "unknown packet ID for source protocol and state",
                        );
                    }
                    let res = match dir {
                        Direction::Clientbound => {
                            session.translate_clientbound(phase, raw_id, body)
                        }
                        Direction::Serverbound => {
                            session.translate_serverbound(phase, raw_id, body)
                        }
                    };
                    match res {
                        Ok(emitted) => {
                            for (dst_id, dst_body) in emitted {
                                let wres = match args.bound {
                                    BoundMode::Both => put_labelled(
                                        &mut out_batch,
                                        dir,
                                        packet_num,
                                        dst_id,
                                        &dst_body,
                                    ),
                                    _ => put_packet(&mut out_batch, dst_id, &dst_body),
                                };
                                if let Err(msg) = wres {
                                    emit_note("unframeable", packet_num, msg);
                                }
                            }
                            let pending = session.drain_pending_backend_config_packets();
                            for (rev_id, rev_body) in pending {
                                let wres = match args.bound {
                                    BoundMode::Both => put_labelled(
                                        &mut out_batch,
                                        Direction::Serverbound,
                                        packet_num,
                                        rev_id,
                                        &rev_body,
                                    ),
                                    _ => put_packet(&mut reverse_out, rev_id, &rev_body),
                                };
                                if let Err(msg) = wres {
                                    emit_note("unframeable", packet_num, msg);
                                }
                            }
                            advance_phase_after_packet(
                                maps,
                                phase,
                                dir,
                                src_ver,
                                raw_id,
                                client_ver,
                                server_ver,
                                &mut client_state,
                                &mut server_state,
                            );
                        }
                        Err(err) => {
                            failed += 1;
                            emit_problem(
                                "handler_failed",
                                packet_num,
                                &step_label,
                                src_ver.protocol(),
                                phase_name(phase),
                                bound_str,
                                raw_id,
                                pkt_name,
                                &err.to_string(),
                            );
                        }
                    }
                }
            }

            packet_num += 1;
            consumed = span_end;
        }

        if !out_batch.is_empty() {
            if let Err(e) = stdout.write_all(&out_batch) {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    break;
                }
                emit_note("bad_input", packet_num, &format!("stdout write error: {e}"));
                return ExitCode::from(1);
            }
        }

        if consumed > 0 {
            input.drain(..consumed);
        }

        if broken.is_some() {
            break;
        }
        if got == 0 {
            if !input.is_empty() {
                broken = Some(format!(
                    "the input ends inside packet {packet_num}: {} bytes are left over",
                    input.len()
                ));
            }
            break;
        }
    }

    let _ = stdout.flush();

    if let Some(path) = args.reverse_out.as_deref() {
        if let Err(e) = fs::write(path, &reverse_out) {
            emit_note(
                "reverse_out",
                -1,
                &format!("couldn't write `{path}`: {e}"),
            );
            return ExitCode::from(2);
        }
    }

    if let Some(why) = broken {
        emit_note("bad_input", packet_num, &why);
        return ExitCode::from(1);
    }
    if failed > 0 {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Login => "login",
        Phase::Configuration => "configuration",
        Phase::Play => "play",
    }
}
