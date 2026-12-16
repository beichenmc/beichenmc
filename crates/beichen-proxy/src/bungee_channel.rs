//! BungeeCord / Velocity plugin messaging channel (`bungeecord:main` / `BungeeCord`).
//!
//! Full subchannel parity for Paper, Purpur, and WASM backend plugins:
//! `Connect`, `ConnectOther`, `IP`, `IPOther`, `PlayerCount`, `PlayerList`,
//! `GetServers`, `GetServer`, `GetPlayerServer`, `ServerIP`, `UUID`, `UUIDOther`,
//! `Message`, `MessageRaw`, `Forward`, `ForwardToPlayer`, `KickPlayer`, and
//! `KickPlayerRaw`.

use std::net::SocketAddr;
use std::sync::Arc;

use rustc_hash::FxHashSet;
use uuid::Uuid;

use crate::state::{PlayerControl, ProxyState};
use crate::status::split_host_port;

pub const BUNGEECORD_CHANNEL: &str = "bungeecord:main";

/// Maximum Minecraft serverbound (C2S) `CustomPayload` body size (bytes after the
/// channel identifier). Exceeding 32,767 bytes causes vanilla/Paper/BeichenMC
/// backends to disconnect the carrier player.
pub const MAX_BUNGEE_C2S_PAYLOAD: usize = 32_767;

/// Action returned to the active session when a backend sends a `bungeecord:main` message.
#[derive(Debug)]
pub enum BungeeAction {
    None,
    SwitchSelf(String),
    ReplyToBackend(Vec<u8>),
    KickSelf(String),
}

pub fn handle_bungee_plugin_message(
    state: &Arc<ProxyState>,
    player_name: &str,
    player_uuid: Uuid,
    player_peer: SocketAddr,
    current_server: &str,
    data: &[u8],
) -> BungeeAction {
    let mut cur = data;
    let Some(sub) = read_java_utf(&mut cur) else {
        return BungeeAction::None;
    };

    match sub.as_str() {
        "Connect" => {
            if let Some(target) = read_java_utf(&mut cur) {
                return BungeeAction::SwitchSelf(target);
            }
        }
        "ConnectOther" => {
            if let (Some(target_player), Some(target_server)) =
                (read_java_utf(&mut cur), read_java_utf(&mut cur))
                && let Some(info) = state.find_player(&target_player)
            {
                let _ = info
                    .control_tx
                    .send(PlayerControl::SwitchServer(target_server));
            }
        }
        "IP" => {
            let mut out = Vec::new();
            write_java_utf(&mut out, "IP");
            write_java_utf(&mut out, &player_peer.ip().to_string());
            out.extend_from_slice(&(player_peer.port() as i32).to_be_bytes());
            return BungeeAction::ReplyToBackend(out);
        }
        "IPOther" => {
            if let Some(target) = read_java_utf(&mut cur)
                && let Some(info) = state.find_player(&target)
            {
                let mut out = Vec::new();
                write_java_utf(&mut out, "IPOther");
                write_java_utf(&mut out, &info.username);
                write_java_utf(&mut out, &info.peer.ip().to_string());
                out.extend_from_slice(&(info.peer.port() as i32).to_be_bytes());
                return BungeeAction::ReplyToBackend(out);
            }
        }
        "ServerIP" => {
            if let Some(srv) = read_java_utf(&mut cur)
                && let Some(addr) = state.config.read().servers.backends.get(&srv).cloned()
            {
                let (host, port) = split_host_port(&addr);
                let mut out = Vec::new();
                write_java_utf(&mut out, "ServerIP");
                write_java_utf(&mut out, &srv);
                write_java_utf(&mut out, host);
                out.extend_from_slice(&port.to_be_bytes());
                return BungeeAction::ReplyToBackend(out);
            }
        }
        "PlayerCount" => {
            let server = read_java_utf(&mut cur).unwrap_or_else(|| "ALL".to_owned());
            let count = if server.eq_ignore_ascii_case("ALL") {
                state.player_count() as i32
            } else {
                state.players_on_server(&server).len() as i32
            };
            let mut out = Vec::new();
            write_java_utf(&mut out, "PlayerCount");
            write_java_utf(&mut out, &server);
            out.extend_from_slice(&count.to_be_bytes());
            return BungeeAction::ReplyToBackend(out);
        }
        "PlayerList" => {
            let server = read_java_utf(&mut cur).unwrap_or_else(|| "ALL".to_owned());
            let names: Vec<String> = if server.eq_ignore_ascii_case("ALL") {
                state.all_players().into_iter().map(|p| p.username).collect()
            } else {
                state
                    .players_on_server(&server)
                    .into_iter()
                    .map(|p| p.username)
                    .collect()
            };
            let mut out = Vec::new();
            write_java_utf(&mut out, "PlayerList");
            write_java_utf(&mut out, &server);
            let budget = MAX_BUNGEE_C2S_PAYLOAD.saturating_sub(out.len() + 2);
            let joined = join_within_utf_budget(&names, budget);
            write_java_utf(&mut out, &joined);
            return BungeeAction::ReplyToBackend(out);
        }
        "GetServers" => {
            let names: Vec<String> = state
                .config
                .read()
                .servers
                .backends
                .keys()
                .cloned()
                .collect();
            let mut out = Vec::new();
            write_java_utf(&mut out, "GetServers");
            let budget = MAX_BUNGEE_C2S_PAYLOAD.saturating_sub(out.len() + 2);
            let joined = join_within_utf_budget(&names, budget);
            write_java_utf(&mut out, &joined);
            return BungeeAction::ReplyToBackend(out);
        }
        "GetServer" => {
            let mut out = Vec::new();
            write_java_utf(&mut out, "GetServer");
            write_java_utf(&mut out, current_server);
            return BungeeAction::ReplyToBackend(out);
        }
        "GetPlayerServer" => {
            if let Some(target) = read_java_utf(&mut cur)
                && let Some(info) = state.find_player(&target)
            {
                let mut out = Vec::new();
                write_java_utf(&mut out, "GetPlayerServer");
                write_java_utf(&mut out, &info.username);
                write_java_utf(&mut out, &info.current_server);
                return BungeeAction::ReplyToBackend(out);
            }
        }
        "UUID" => {
            let mut out = Vec::new();
            write_java_utf(&mut out, "UUID");
            write_java_utf(&mut out, &player_uuid.simple().to_string());
            return BungeeAction::ReplyToBackend(out);
        }
        "UUIDOther" => {
            if let Some(target) = read_java_utf(&mut cur)
                && let Some(info) = state.find_player(&target)
            {
                let mut out = Vec::new();
                write_java_utf(&mut out, "UUIDOther");
                write_java_utf(&mut out, &info.username);
                write_java_utf(&mut out, &info.uuid.simple().to_string());
                return BungeeAction::ReplyToBackend(out);
            }
        }
        "Message" => {
            if let (Some(target), Some(msg)) = (read_java_utf(&mut cur), read_java_utf(&mut cur)) {
                if target.eq_ignore_ascii_case("ALL") {
                    state.broadcast_chat(&msg);
                } else if let Some(info) = state.find_player(&target) {
                    let _ = info.control_tx.send(PlayerControl::SendSystemChat(msg));
                }
            }
        }
        "MessageRaw" => {
            if let (Some(target), Some(raw_json)) =
                (read_java_utf(&mut cur), read_java_utf(&mut cur))
            {
                if target.eq_ignore_ascii_case("ALL") {
                    state.broadcast_raw_json_chat(&raw_json);
                } else if let Some(info) = state.find_player(&target) {
                    let _ = info
                        .control_tx
                        .send(PlayerControl::SendRawJsonChat(raw_json));
                }
            }
        }
        "Forward" => {
            // [server: "ALL"|"ONLINE"|name, subchannel: String, u16(len), payload_bytes]
            if let (Some(target_srv), Some(subchannel), Some(payload)) = (
                read_java_utf(&mut cur),
                read_java_utf(&mut cur),
                read_u16_bytes(&mut cur),
            ) {
                let encoded_len = 2 + subchannel.len() + 2 + payload.len();
                if encoded_len > MAX_BUNGEE_C2S_PAYLOAD {
                    tracing::warn!(
                        subchannel = %subchannel,
                        target = %target_srv,
                        encoded_len,
                        max = MAX_BUNGEE_C2S_PAYLOAD,
                        "dropping oversized BungeeCord Forward payload exceeding C2S CustomPayload limit"
                    );
                    return BungeeAction::None;
                }
                let mut fwd = Vec::with_capacity(encoded_len);
                write_java_utf(&mut fwd, &subchannel);
                fwd.extend_from_slice(&(payload.len() as u16).to_be_bytes());
                fwd.extend_from_slice(payload);

                // Per BungeeCord/Velocity spec: deliver ONCE per target server via one carrier player
                // (never echo back to the origin server on ALL/ONLINE!).
                let mut delivered_servers: FxHashSet<String> = FxHashSet::default();
                for p in state.all_players() {
                    let srv_lower = p.current_server.to_ascii_lowercase();
                    let matches = if target_srv.eq_ignore_ascii_case("ALL")
                        || target_srv.eq_ignore_ascii_case("ONLINE")
                    {
                        !p.current_server.eq_ignore_ascii_case(current_server)
                    } else {
                        p.current_server.eq_ignore_ascii_case(&target_srv)
                    };
                    if matches && delivered_servers.insert(srv_lower) {
                        let _ = p.control_tx.send(PlayerControl::ForwardPluginMessage {
                            channel: BUNGEECORD_CHANNEL.to_owned(),
                            payload: fwd.clone(),
                        });
                    }
                }
            }
        }
        "ForwardToPlayer" => {
            // [target_player: String, subchannel: String, u16(len), payload_bytes]
            if let (Some(target_player), Some(subchannel), Some(payload)) = (
                read_java_utf(&mut cur),
                read_java_utf(&mut cur),
                read_u16_bytes(&mut cur),
            ) && let Some(info) = state.find_player(&target_player)
            {
                let encoded_len = 2 + subchannel.len() + 2 + payload.len();
                if encoded_len > MAX_BUNGEE_C2S_PAYLOAD {
                    tracing::warn!(
                        subchannel = %subchannel,
                        target = %target_player,
                        encoded_len,
                        max = MAX_BUNGEE_C2S_PAYLOAD,
                        "dropping oversized BungeeCord ForwardToPlayer payload exceeding C2S CustomPayload limit"
                    );
                    return BungeeAction::None;
                }
                let mut fwd = Vec::with_capacity(encoded_len);
                write_java_utf(&mut fwd, &subchannel);
                fwd.extend_from_slice(&(payload.len() as u16).to_be_bytes());
                fwd.extend_from_slice(payload);
                let _ = info
                    .control_tx
                    .send(PlayerControl::ForwardPluginMessage {
                        channel: BUNGEECORD_CHANNEL.to_owned(),
                        payload: fwd,
                    });
            }
        }
        "KickPlayer" => {
            if let (Some(target), Some(reason)) = (read_java_utf(&mut cur), read_java_utf(&mut cur))
            {
                if target.eq_ignore_ascii_case(player_name) {
                    return BungeeAction::KickSelf(reason);
                }
                if let Some(info) = state.find_player(&target) {
                    let _ = info.control_tx.send(PlayerControl::Kick(reason));
                }
            }
        }
        "KickPlayerRaw" => {
            if let (Some(target), Some(raw_json)) =
                (read_java_utf(&mut cur), read_java_utf(&mut cur))
            {
                let reason = extract_plain_text_from_json(&raw_json);
                if target.eq_ignore_ascii_case(player_name) {
                    return BungeeAction::KickSelf(reason);
                }
                if let Some(info) = state.find_player(&target) {
                    let _ = info.control_tx.send(PlayerControl::Kick(reason));
                }
            }
        }
        _ => {}
    }

    BungeeAction::None
}

fn read_java_utf(cur: &mut &[u8]) -> Option<String> {
    if cur.len() < 2 {
        return None;
    }
    let len = u16::from_be_bytes([cur[0], cur[1]]) as usize;
    if cur.len() < 2 + len {
        return None;
    }
    let s = std::str::from_utf8(&cur[2..2 + len]).ok()?.to_owned();
    *cur = &cur[2 + len..];
    Some(s)
}

fn read_u16_bytes<'a>(cur: &mut &'a [u8]) -> Option<&'a [u8]> {
    if cur.len() < 2 {
        return None;
    }
    let len = u16::from_be_bytes([cur[0], cur[1]]) as usize;
    if cur.len() < 2 + len {
        return None;
    }
    let out = &cur[2..2 + len];
    *cur = &cur[2 + len..];
    Some(out)
}

fn write_java_utf(out: &mut Vec<u8>, s: &str) {
    let capped = if s.len() <= u16::MAX as usize {
        s
    } else {
        tracing::warn!(
            len = s.len(),
            "truncating oversized BungeeCord Java UTF string to <= 65535 bytes"
        );
        let mut end = u16::MAX as usize;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    };
    let b = capped.as_bytes();
    out.extend_from_slice(&(b.len() as u16).to_be_bytes());
    out.extend_from_slice(b);
}

fn join_within_utf_budget(items: &[String], max_bytes: usize) -> String {
    let mut out = String::new();
    for item in items {
        let sep_len = if out.is_empty() { 0 } else { 2 };
        if out.len() + sep_len + item.len() > max_bytes {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(item);
    }
    out
}

fn format_translate_template(template: &str, args: &[String], out: &mut String) {
    let mut chars = template.chars().peekable();
    let mut next_arg = 0usize;
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('%') => {
                chars.next();
                out.push('%');
            }
            Some('s') => {
                chars.next();
                if let Some(arg) = args.get(next_arg) {
                    out.push_str(arg);
                }
                next_arg += 1;
            }
            Some(d) if d.is_ascii_digit() => {
                let mut digits = String::new();
                while let Some(&ch) = chars.peek() {
                    if ch.is_ascii_digit() {
                        digits.push(ch);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if chars.peek() == Some(&'$') {
                    chars.next();
                    if chars.peek() == Some(&'s') {
                        chars.next();
                        if let Ok(idx) = digits.parse::<usize>()
                            && idx > 0
                            && let Some(arg) = args.get(idx - 1)
                        {
                            out.push_str(arg);
                        }
                        continue;
                    }
                    out.push('%');
                    out.push_str(&digits);
                    out.push('$');
                } else {
                    out.push('%');
                    out.push_str(&digits);
                }
            }
            _ => out.push('%'),
        }
    }
}

fn extract_plain_text_from_json(raw: &str) -> String {
    fn walk(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => out.push_str(s),
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::String(t)) = map.get("text") {
                    out.push_str(t);
                } else if let Some(serde_json::Value::String(fb)) = map.get("fallback") {
                    out.push_str(fb);
                } else if let Some(serde_json::Value::String(tr)) = map.get("translate") {
                    if let Some(serde_json::Value::Array(with_arr)) = map.get("with") {
                        let args: Vec<String> = with_arr
                            .iter()
                            .map(|item| {
                                let mut s = String::new();
                                walk(item, &mut s);
                                s
                            })
                            .collect();
                        if tr.contains('%') {
                            format_translate_template(tr, &args, out);
                        } else {
                            out.push_str(tr);
                            for arg in args {
                                if !arg.is_empty() {
                                    out.push(' ');
                                    out.push_str(&arg);
                                }
                            }
                        }
                    } else {
                        out.push_str(tr);
                    }
                }
                if let Some(serde_json::Value::Array(arr)) = map.get("extra") {
                    for item in arr {
                        walk(item, out);
                    }
                }
            }
            serde_json::Value::Array(arr) => {
                for item in arr {
                    walk(item, out);
                }
            }
            _ => {}
        }
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) {
        if matches!(
            val,
            serde_json::Value::String(_)
                | serde_json::Value::Object(_)
                | serde_json::Value::Array(_)
        ) {
            let mut s = String::new();
            walk(&val, &mut s);
            return s;
        }
    }
    raw.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProxyConfig;
    use beichen_via::ProtocolVersion;
    use tokio::sync::mpsc;

    fn make_test_state() -> Arc<ProxyState> {
        let mut cfg = ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.servers.backends.clear();
        cfg.servers
            .backends
            .insert("lobby".into(), "127.0.0.1:25566".into());
        cfg.servers
            .backends
            .insert("survival".into(), "127.0.0.1:25567".into());
        cfg.servers
            .backends
            .insert("arena".into(), "127.0.0.1:25568".into());
        cfg.servers.try_order = vec!["lobby".into()];
        ProxyState::new(cfg, None).unwrap()
    }

    fn register(
        state: &Arc<ProxyState>,
        name: &str,
        uuid: Uuid,
        peer: &str,
        server: &str,
    ) -> mpsc::UnboundedReceiver<PlayerControl> {
        let (tx, rx) = mpsc::unbounded_channel();
        state.register_player(crate::state::ConnectedPlayerInfo {
            session_id: uuid.as_u128() as u64,
            uuid,
            username: name.to_owned(),
            protocol: ProtocolVersion::V26_4,
            peer: peer.parse().unwrap(),
            current_server: server.to_owned(),
            control_tx: tx,
        });
        rx
    }

    fn encode_utf_fields(fields: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for f in fields {
            write_java_utf(&mut out, f);
        }
        out
    }

    #[test]
    fn info_and_routing_subchannels_match_bungee_wire_format() {
        let state = make_test_state();
        let u_alice = Uuid::from_u128(0x0102030405060708090a0b0c0d0e0f10);
        let u_bob = Uuid::from_u128(0x1112131415161718191a1b1c1d1e1f20);
        let peer_alice: SocketAddr = "198.51.100.10:41234".parse().unwrap();
        let _rx_alice = register(&state, "Alice", u_alice, "198.51.100.10:41234", "lobby");
        let mut rx_bob = register(&state, "Bob", u_bob, "198.51.100.20:51234", "survival");

        // Connect
        let act = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["Connect", "survival"]),
        );
        assert!(matches!(act, BungeeAction::SwitchSelf(ref s) if s == "survival"));

        // ConnectOther
        let act = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["ConnectOther", "Bob", "arena"]),
        );
        assert!(matches!(act, BungeeAction::None));
        assert!(matches!(
            rx_bob.try_recv().unwrap(),
            PlayerControl::SwitchServer(s) if s == "arena"
        ));

        // IP
        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["IP"]),
        ) else {
            panic!("expected IP reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("IP"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("198.51.100.10"));
        assert_eq!(
            i32::from_be_bytes(cur.try_into().unwrap()),
            41234i32
        );

        // IPOther
        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["IPOther", "bob"]),
        ) else {
            panic!("expected IPOther reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("IPOther"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("Bob"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("198.51.100.20"));
        assert_eq!(i32::from_be_bytes(cur.try_into().unwrap()), 51234i32);

        // ServerIP
        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["ServerIP", "survival"]),
        ) else {
            panic!("expected ServerIP reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("ServerIP"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("survival"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("127.0.0.1"));
        assert_eq!(u16::from_be_bytes(cur.try_into().unwrap()), 25567u16);

        // PlayerCount (ALL and per-server)
        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["PlayerCount", "ALL"]),
        ) else {
            panic!("expected PlayerCount reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("PlayerCount"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("ALL"));
        assert_eq!(i32::from_be_bytes(cur.try_into().unwrap()), 2);

        // GetServer, GetServers, GetPlayerServer
        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["GetServer"]),
        ) else {
            panic!("expected GetServer reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("GetServer"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("lobby"));

        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["GetServers"]),
        ) else {
            panic!("expected GetServers reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("GetServers"));
        assert_eq!(
            read_java_utf(&mut cur).as_deref(),
            Some("arena, lobby, survival")
        );

        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["GetPlayerServer", "bob"]),
        ) else {
            panic!("expected GetPlayerServer reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("GetPlayerServer"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("Bob"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("survival"));

        // GetPlayerServer for offline player returns None
        let act = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["GetPlayerServer", "Nobody"]),
        );
        assert!(matches!(act, BungeeAction::None));

        // UUID & UUIDOther
        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["UUID"]),
        ) else {
            panic!("expected UUID reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("UUID"));
        assert_eq!(
            read_java_utf(&mut cur).as_deref(),
            Some(u_alice.simple().to_string().as_str())
        );

        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "Alice",
            u_alice,
            peer_alice,
            "lobby",
            &encode_utf_fields(&["UUIDOther", "Bob"]),
        ) else {
            panic!("expected UUIDOther reply");
        };
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("UUIDOther"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("Bob"));
        assert_eq!(
            read_java_utf(&mut cur).as_deref(),
            Some(u_bob.simple().to_string().as_str())
        );
    }

    #[test]
    fn forward_delivers_once_per_target_server_never_echoes_and_enforces_c2s_limit() {
        let state = make_test_state();
        let u1 = Uuid::from_u128(1);
        let u2 = Uuid::from_u128(2);
        let u3 = Uuid::from_u128(3);
        let u4 = Uuid::from_u128(4);
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();

        let mut rx_lobby_1 = register(&state, "L1", u1, "127.0.0.1:40001", "lobby");
        let mut rx_surv_1 = register(&state, "S1", u2, "127.0.0.1:40002", "survival");
        let mut rx_surv_2 = register(&state, "S2", u3, "127.0.0.1:40003", "survival");
        let mut rx_arena_1 = register(&state, "A1", u4, "127.0.0.1:40004", "arena");

        // Forward ALL from lobby -> should deliver ONCE to survival and ONCE to arena, NEVER to lobby
        let mut req = encode_utf_fields(&["Forward", "ALL", "MyPlugin"]);
        let payload = b"hello-world";
        req.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        req.extend_from_slice(payload);

        let act = handle_bungee_plugin_message(&state, "L1", u1, peer, "lobby", &req);
        assert!(matches!(act, BungeeAction::None));
        assert!(rx_lobby_1.try_recv().is_err(), "ALL must not echo to origin server");

        let surv_delivered =
            usize::from(rx_surv_1.try_recv().is_ok()) + usize::from(rx_surv_2.try_recv().is_ok());
        assert_eq!(surv_delivered, 1, "survival must receive exactly one carrier copy");

        let PlayerControl::ForwardPluginMessage { channel, payload: fwd } =
            rx_arena_1.try_recv().unwrap()
        else {
            panic!("expected ForwardPluginMessage on arena");
        };
        assert_eq!(channel, BUNGEECORD_CHANNEL);
        let mut cur = fwd.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("MyPlugin"));
        assert_eq!(read_u16_bytes(&mut cur), Some(payload.as_slice()));

        // Oversized Forward (> 32,767 bytes) must be dropped so it never kicks a carrier player
        let mut huge_req = encode_utf_fields(&["Forward", "ALL", "HugeSub"]);
        let huge_payload = vec![b'X'; MAX_BUNGEE_C2S_PAYLOAD];
        huge_req.extend_from_slice(&(huge_payload.len() as u16).to_be_bytes());
        huge_req.extend_from_slice(&huge_payload);
        handle_bungee_plugin_message(&state, "L1", u1, peer, "lobby", &huge_req);
        assert!(rx_surv_1.try_recv().is_err());
        assert!(rx_surv_2.try_recv().is_err());
        assert!(rx_arena_1.try_recv().is_err());

        // Oversized ForwardToPlayer (> 32,767 bytes) must also be dropped
        let mut huge_p = encode_utf_fields(&["ForwardToPlayer", "A1", "HugeSub"]);
        huge_p.extend_from_slice(&(huge_payload.len() as u16).to_be_bytes());
        huge_p.extend_from_slice(&huge_payload);
        handle_bungee_plugin_message(&state, "L1", u1, peer, "lobby", &huge_p);
        assert!(rx_arena_1.try_recv().is_err());

        // Valid ForwardToPlayer delivers to the target player
        let mut ok_p = encode_utf_fields(&["ForwardToPlayer", "A1", "DirectSub"]);
        ok_p.extend_from_slice(&4u16.to_be_bytes());
        ok_p.extend_from_slice(b"ping");
        handle_bungee_plugin_message(&state, "L1", u1, peer, "lobby", &ok_p);
        assert!(matches!(
            rx_arena_1.try_recv().unwrap(),
            PlayerControl::ForwardPluginMessage { .. }
        ));
    }

    #[test]
    fn player_list_stays_within_c2s_payload_limit_on_name_boundary() {
        let state = make_test_state();
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        let mut _rxs = Vec::new();
        for i in 0..2500u128 {
            let name = format!("PlayerName_{i:04}");
            _rxs.push(register(&state, &name, Uuid::from_u128(i + 1), "127.0.0.1:40001", "lobby"));
        }

        let BungeeAction::ReplyToBackend(bytes) = handle_bungee_plugin_message(
            &state,
            "PlayerName_0000",
            Uuid::from_u128(1),
            peer,
            "lobby",
            &encode_utf_fields(&["PlayerList", "ALL"]),
        ) else {
            panic!("expected PlayerList reply");
        };
        assert!(
            bytes.len() <= MAX_BUNGEE_C2S_PAYLOAD,
            "PlayerList reply {} exceeded C2S limit {}",
            bytes.len(),
            MAX_BUNGEE_C2S_PAYLOAD
        );
        let mut cur = bytes.as_slice();
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("PlayerList"));
        assert_eq!(read_java_utf(&mut cur).as_deref(), Some("ALL"));
        let list = read_java_utf(&mut cur).unwrap();
        assert!(
            list.split(", ").all(|n| n.starts_with("PlayerName_") && n.len() == 15),
            "every entry must be a complete player name (no mid-name truncation)"
        );
    }

    #[test]
    fn kick_player_raw_handles_text_extra_translate_empty_and_invalid_json() {
        assert_eq!(
            extract_plain_text_from_json(r#"{"text":"You were ","extra":[{"text":"kicked","color":"red"}]}"#),
            "You were kicked"
        );
        assert_eq!(
            extract_plain_text_from_json(r#"{"translate":"kick.%s","with":[{"text":"spam"}]}"#),
            "kick.spam"
        );
        assert_eq!(
            extract_plain_text_from_json(r#"{"translate":"%2$s before %1$s","with":["first","second"]}"#),
            "second before first"
        );
        assert_eq!(
            extract_plain_text_from_json(r#"{"translate":"custom.key","fallback":"Fallback Kick"}"#),
            "Fallback Kick"
        );
        // Empty JSON component must not leak literal JSON to the player
        assert_eq!(extract_plain_text_from_json(r#"{"text":""}"#), "");
        // Invalid JSON falls back to raw string
        assert_eq!(extract_plain_text_from_json("plain reason"), "plain reason");

        let state = make_test_state();
        let u1 = Uuid::from_u128(1);
        let u2 = Uuid::from_u128(2);
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        let _rx1 = register(&state, "Alice", u1, "127.0.0.1:40001", "lobby");
        let mut rx2 = register(&state, "Bob", u2, "127.0.0.1:40002", "lobby");

        // Self kick via KickPlayerRaw
        let act = handle_bungee_plugin_message(
            &state,
            "Alice",
            u1,
            peer,
            "lobby",
            &encode_utf_fields(&["KickPlayerRaw", "alice", r#"{"text":"Bye!"}"#]),
        );
        assert!(matches!(act, BungeeAction::KickSelf(ref r) if r == "Bye!"));

        // Other kick via KickPlayerRaw
        let act = handle_bungee_plugin_message(
            &state,
            "Alice",
            u1,
            peer,
            "lobby",
            &encode_utf_fields(&["KickPlayerRaw", "Bob", r#"{"translate":"multiplayer.disconnect.kicked"}"#]),
        );
        assert!(matches!(act, BungeeAction::None));
        assert!(matches!(
            rx2.try_recv().unwrap(),
            PlayerControl::Kick(r) if r == "multiplayer.disconnect.kicked"
        ));
    }
}
