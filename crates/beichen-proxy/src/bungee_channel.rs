//! BungeeCord / Velocity plugin messaging channel (`bungeecord:main` / `BungeeCord`).
//!
//! Full subchannel parity for Paper, Purpur, and WASM backend plugins:
//! `Connect`, `ConnectOther`, `IP`, `IPOther`, `PlayerCount`, `PlayerList`,
//! `GetServers`, `GetServer`, `ServerIP`, `UUID`, `UUIDOther`, `Message`,
//! `MessageRaw`, `Forward`, `ForwardToPlayer`, and `KickPlayer`.

use std::net::SocketAddr;
use std::sync::Arc;

use rustc_hash::FxHashSet;
use uuid::Uuid;

use crate::state::{PlayerControl, ProxyState};
use crate::status::split_host_port;

pub const BUNGEECORD_CHANNEL: &str = "bungeecord:main";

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
            write_java_utf(&mut out, &names.join(", "));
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
            write_java_utf(&mut out, &names.join(", "));
            return BungeeAction::ReplyToBackend(out);
        }
        "GetServer" => {
            let mut out = Vec::new();
            write_java_utf(&mut out, "GetServer");
            write_java_utf(&mut out, current_server);
            return BungeeAction::ReplyToBackend(out);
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
                let mut fwd = Vec::with_capacity(subchannel.len() + payload.len() + 4);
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
                let mut fwd = Vec::with_capacity(subchannel.len() + payload.len() + 4);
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

fn extract_plain_text_from_json(raw: &str) -> String {
    fn walk(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => out.push_str(s),
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::String(t)) = map.get("text") {
                    out.push_str(t);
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
        let mut s = String::new();
        walk(&val, &mut s);
        if !s.is_empty() {
            return s;
        }
    }
    raw.to_owned()
}
