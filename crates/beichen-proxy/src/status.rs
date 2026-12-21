//! Server-list Status & Ping handling, backend `ping-passthrough`, and automatic
//! backend protocol version probing for heterogeneous multi-version networks.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use base64::Engine;
use beichen_via::ProtocolVersion;
use mc_protocol::{Decode, Encode, VarInt};
use tokio::net::TcpStream;

use crate::framing::{McConn, PacketLimiter};
use crate::state::ProxyState;

/// Parsed response from probing a backend's Minecraft Status endpoint.
#[derive(Debug, Clone)]
pub struct BackendPingInfo {
    pub raw_json: serde_json::Value,
    pub protocol: i32,
}

/// Probe a backend server over TCP using a standard Minecraft Status Handshake + StatusRequest.
pub async fn probe_backend_status(addr: &str, timeout: Duration) -> Result<BackendPingInfo> {
    let stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow!("status probe connect timeout to {addr}"))??;
    let mut conn = McConn::new(stream, timeout, PacketLimiter::unlimited());

    // Handshake (id 0): protocol=MAX (26.4 / 778), host, port, next_state=1 (Status)
    let (host, port) = split_host_port(addr);
    let mut hs = Vec::with_capacity(64);
    VarInt(ProtocolVersion::MAX.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, host, 255);
    port.encode(&mut hs);
    VarInt(1).encode(&mut hs);
    conn.write_packet(0, &hs).await?;

    // Status Request (id 0, empty body)
    conn.write_packet(0, &[]).await?;

    let pkt = conn
        .read_packet()
        .await?
        .ok_or_else(|| anyhow!("EOF waiting for backend status response"))?;
    if pkt.id != 0 {
        anyhow::bail!("unexpected status packet id {}", pkt.id);
    }
    let mut r = pkt.body.as_ref();
    let json_str = mc_protocol::read_utf8(&mut r, 32767)?;
    let val: serde_json::Value = serde_json::from_str(&json_str)?;
    let protocol = val
        .get("version")
        .and_then(|v| v.get("protocol"))
        .and_then(|p| p.as_i64())
        .unwrap_or(ProtocolVersion::MAX.protocol() as i64) as i32;
    Ok(BackendPingInfo { raw_json: val, protocol })
}

/// Resolve the protocol version spoken by a backend server:
/// 1. Explicit `[via.backend-protocols]` config override
/// 2. Cached auto-probe result
/// 3. Live Status ping probe
/// 4. Configured `default-backend-protocol` fallback
pub async fn resolve_backend_protocol(
    state: &Arc<ProxyState>,
    server_name: &str,
    addr: &str,
) -> ProtocolVersion {
    let (explicit, default_proto, timeout) = {
        let cfg = state.config.read();
        (
            cfg.configured_backend_protocol(server_name),
            ProtocolVersion::from_protocol(cfg.via.default_backend_protocol)
                .unwrap_or(ProtocolVersion::V26_4),
            Duration::from_millis(cfg.advanced.connection_timeout.clamp(300, 2000)),
        )
    };
    if let Some(v) = explicit {
        return v;
    }
    if let Some(v) = state.get_cached_backend_proto(server_name) {
        return v;
    }
    if let Ok(info) = probe_backend_status(addr, timeout).await
        && let Some(v) = ProtocolVersion::from_protocol(info.protocol) {
            state.cache_backend_proto(server_name, v);
            tracing::debug!(server = server_name, protocol = %v, "auto-detected backend protocol");
            return v;
        }
    default_proto
}

/// Serve a client's Status phase (StatusRequest -> StatusResponse, PingRequest -> PongResponse).
pub async fn handle_status_phase(
    state: &Arc<ProxyState>,
    conn: &mut McConn,
    client_protocol: i32,
    handshake_host: &str,
) -> Result<()> {
    state
        .metrics
        .status_pings
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    while let Some(pkt) = conn.read_packet().await? {
        match pkt.id {
            0 => {
                // StatusRequest -> StatusResponse
                let response_json = build_status_json(state, client_protocol, handshake_host).await;
                let mut body = Vec::with_capacity(response_json.len() + 8);
                mc_protocol::write_utf8(&mut body, &response_json, 32767);
                conn.write_packet(0, &body).await?;
            }
            1 => {
                // PingRequest -> PongResponse (echo 8-byte payload verbatim)
                let mut r = pkt.body.as_ref();
                let ts = i64::decode(&mut r)?;
                let mut body = Vec::with_capacity(8);
                ts.encode(&mut body);
                conn.write_packet(1, &body).await?;
                return Ok(());
            }
            _ => return Ok(()),
        }
    }
    Ok(())
}

/// Load local `server-icon.png` (next to the config file or CWD), validate PNG signature,
/// and return the Minecraft status ping data URI (`data:image/png;base64,...`).
pub fn load_server_icon(config_dir: Option<&Path>) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(dir) = config_dir {
        candidates.push(dir.join("server-icon.png"));
    }
    candidates.push(Path::new("server-icon.png").to_path_buf());

    for path in candidates {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.len() >= 8
            && bytes.len() <= 262_144
            && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            tracing::info!(path = %path.display(), bytes = bytes.len(), "loaded server-icon.png favicon");
            return Some(format!("data:image/png;base64,{b64}"));
        }
        tracing::warn!(path = %path.display(), "ignoring invalid server-icon.png (must be <=256 KiB PNG)");
    }
    None
}

/// Resolve the configured protocol range onto known [`ProtocolVersion`] endpoints.
pub(crate) fn resolve_protocol_bounds(min_protocol: i32, max_protocol: i32) -> (ProtocolVersion, ProtocolVersion) {
    let min_v = ProtocolVersion::from_protocol(min_protocol)
        .or_else(|| ProtocolVersion::ALL.iter().copied().find(|v| v.protocol() >= min_protocol))
        .unwrap_or(ProtocolVersion::MAX);
    let max_v = ProtocolVersion::from_protocol(max_protocol)
        .or_else(|| ProtocolVersion::ALL.iter().copied().rev().find(|v| v.protocol() <= max_protocol))
        .unwrap_or(ProtocolVersion::MIN);
    (min_v, max_v)
}

/// Format the advertised server status version string dynamically from the configured
/// `via.min_protocol..=via.max_protocol` range (e.g. `769..=778` -> `"BeichenMC 1.21.4-26.4"`).
pub(crate) fn format_version_name(
    multi_ver: bool,
    via_enabled: bool,
    min_protocol: i32,
    max_protocol: i32,
) -> String {
    if !multi_ver || !via_enabled {
        return format!("BeichenMC {}", ProtocolVersion::MAX.name());
    }
    let (min_v, max_v) = resolve_protocol_bounds(min_protocol, max_protocol);
    if min_v > max_v {
        format!("BeichenMC {}", ProtocolVersion::MAX.name())
    } else if min_v == max_v {
        format!("BeichenMC {}", min_v.name())
    } else {
        format!("BeichenMC {}-{}", min_v.name(), max_v.name())
    }
}

/// Format the startup `via_range` log field dynamically from the configured protocol bounds.
pub(crate) fn format_via_range(
    multi_ver: bool,
    via_enabled: bool,
    min_protocol: i32,
    max_protocol: i32,
) -> String {
    if !multi_ver || !via_enabled {
        return format!("{} ({})", ProtocolVersion::MAX.name(), ProtocolVersion::MAX.protocol());
    }
    let (min_v, max_v) = resolve_protocol_bounds(min_protocol, max_protocol);
    if min_v > max_v {
        format!("{} ({})", ProtocolVersion::MAX.name(), ProtocolVersion::MAX.protocol())
    } else if min_v == max_v {
        format!("{} ({})", min_v.name(), min_v.protocol())
    } else {
        format!(
            "{} ({}) - {} ({})",
            min_v.name(),
            min_v.protocol(),
            max_v.name(),
            max_v.protocol()
        )
    }
}

async fn build_status_json(
    state: &Arc<ProxyState>,
    client_protocol: i32,
    handshake_host: &str,
) -> String {
    let (
        motd,
        max_players,
        sample_players,
        pp,
        min_p,
        max_p,
        via_enabled,
        forced_routes,
        candidate_addrs,
        timeout,
    ) = {
        let cfg = state.config.read();
        let forced = cfg.forced_route_for_host(handshake_host);
        let routes = forced.clone().unwrap_or_else(|| cfg.route_for_host(handshake_host));
        let addrs: Vec<String> = routes
            .iter()
            .filter_map(|n| cfg.backend_addr(n))
            .collect();
        (
            cfg.motd.clone(),
            cfg.show_max_players,
            cfg.sample_players_in_ping,
            cfg.ping_passthrough.clone(),
            cfg.via.min_protocol,
            cfg.via.max_protocol,
            cfg.via.enabled,
            forced,
            addrs,
            Duration::from_millis(cfg.advanced.connection_timeout.clamp(250, 2000)),
        )
    };

    // Report client's own protocol if multi-version tables are loaded and client is in 1.20..26.4.1;
    // when running in native MC 26.4/26.4.1 fallback mode (no `via/mappings.bin.zlib`), echo 778/779
    // for 26.4+ clients and advertise 26.4.1 (779) otherwise.
    let multi_ver = beichen_via::ViaMappings::has_multi_version();
    let advertised_protocol = if multi_ver
        && via_enabled
        && client_protocol >= min_p
        && client_protocol <= max_p
        && ProtocolVersion::from_protocol(client_protocol).is_some()
    {
        client_protocol
    } else if !multi_ver {
        if ProtocolVersion::from_protocol(client_protocol)
            .is_some_and(|v| v >= ProtocolVersion::V26_4)
        {
            client_protocol
        } else {
            ProtocolVersion::V26_4_1.protocol()
        }
    } else {
        max_p
    };

    // Scope proxy-side player count and sample to the forced-host target server(s) when
    // `handshake_host` matched `[forced-hosts]`, so a forced-host ping never leaks another
    // backend's / global proxy player count (even if the backend probe fails or times out).
    let scoped_players = match forced_routes {
        Some(ref routes) => state.players_on_servers(routes),
        None => state.all_players(),
    };
    let online = scoped_players.len() as i32;
    let sample: Vec<serde_json::Value> = if sample_players {
        scoped_players
            .into_iter()
            .take(12)
            .map(|p| serde_json::json!({ "name": p.username, "id": p.uuid.to_string() }))
            .collect()
    } else {
        Vec::new()
    };

    let version_name = format_version_name(multi_ver, via_enabled, min_p, max_p);
    let mut resp = serde_json::json!({
        "version": {
            "name": version_name,
            "protocol": advertised_protocol,
        },
        "players": {
            "max": max_players,
            "online": online,
            "sample": sample,
        },
        "description": minimessage_to_component_json(&motd),
        "enforcesSecureChat": false,
    });

    if let Some(ref icon) = *state.favicon.read() {
        resp["favicon"] = serde_json::Value::String(icon.clone());
    }

    if pp.any_enabled() {
        let mut probed_info = None;
        for addr in &candidate_addrs {
            let probed = match state.get_cached_backend_status(addr) {
                Some(cached) => cached,
                None => {
                    let res = probe_backend_status(addr, timeout).await.ok();
                    state.cache_backend_status(addr, res.clone());
                    res
                }
            };
            if probed.is_some() {
                probed_info = probed;
                break;
            }
        }
        if let Some(info) = probed_info {
            if pp.passthrough_description()
                && let Some(d) = info.raw_json.get("description")
            {
                resp["description"] = d.clone();
            }
            if pp.passthrough_players()
                && let Some(p) = info.raw_json.get("players")
            {
                resp["players"] = p.clone();
            }
            if pp.passthrough_favicon()
                && let Some(f) = info.raw_json.get("favicon")
            {
                resp["favicon"] = f.clone();
            }
        }
    }

    resp.to_string()
}

/// Full MiniMessage (`<gradient:#rrggbb:#rrggbb>`, `<#rrggbb>`, named colors, `<bold>`,
/// `<italic>`, `<underlined>`, `<strikethrough>`, `<obfuscated>`, `<newline>`/`<br>`, `<reset>`)
/// + legacy `§`/`&` (`&0..&f`, `&k..&r`, `&#rrggbb`) -> Minecraft JSON text component converter.
pub fn minimessage_to_component_json(input: &str) -> serde_json::Value {
    #[derive(Clone, Default)]
    struct Style {
        color: Option<String>,
        bold: bool,
        italic: bool,
        underlined: bool,
        strikethrough: bool,
        obfuscated: bool,
    }

    impl Style {
        fn reset(&mut self) {
            *self = Self::default();
        }
        fn emit(&self, text: String, out: &mut Vec<serde_json::Value>) {
            if text.is_empty() {
                return;
            }
            let mut obj = serde_json::json!({ "text": text });
            if let Some(ref c) = self.color {
                obj["color"] = serde_json::Value::String(c.clone());
            }
            if self.bold {
                obj["bold"] = serde_json::Value::Bool(true);
            }
            if self.italic {
                obj["italic"] = serde_json::Value::Bool(true);
            }
            if self.underlined {
                obj["underlined"] = serde_json::Value::Bool(true);
            }
            if self.strikethrough {
                obj["strikethrough"] = serde_json::Value::Bool(true);
            }
            if self.obfuscated {
                obj["obfuscated"] = serde_json::Value::Bool(true);
            }
            out.push(obj);
        }
    }

    fn parse_hex_rgb(s: &str) -> Option<(u8, u8, u8)> {
        let hex = s.trim().strip_prefix('#')?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some((r, g, b))
    }

    fn named_rgb(name: &str) -> Option<(u8, u8, u8)> {
        Some(match name.to_ascii_lowercase().as_str() {
            "black" => (0, 0, 0),
            "dark_blue" => (0, 0, 170),
            "dark_green" => (0, 170, 0),
            "dark_aqua" => (0, 170, 170),
            "dark_red" => (170, 0, 0),
            "dark_purple" => (170, 0, 170),
            "gold" => (255, 170, 0),
            "gray" | "grey" => (170, 170, 170),
            "dark_gray" | "dark_grey" => (85, 85, 85),
            "blue" => (85, 85, 255),
            "green" => (85, 255, 85),
            "aqua" => (85, 255, 255),
            "red" => (255, 85, 85),
            "light_purple" => (255, 85, 255),
            "yellow" => (255, 255, 85),
            "white" => (255, 255, 255),
            _ => return None,
        })
    }

    fn emit_gradient(
        text: &str,
        stops: &[(u8, u8, u8)],
        base: &Style,
        out: &mut Vec<serde_json::Value>,
    ) {
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() || stops.len() < 2 {
            base.emit(text.to_owned(), out);
            return;
        }
        let n = chars.len();
        let segs = stops.len() - 1;
        for (idx, ch) in chars.into_iter().enumerate() {
            let t = if n <= 1 {
                0.0
            } else {
                idx as f32 / (n - 1) as f32
            };
            let scaled = t * segs as f32;
            let seg = (scaled.floor() as usize).min(segs - 1);
            let local_t = (scaled - seg as f32).clamp(0.0, 1.0);
            let (r0, g0, b0) = stops[seg];
            let (r1, g1, b1) = stops[seg + 1];
            let r = (r0 as f32 + (r1 as f32 - r0 as f32) * local_t).round() as u8;
            let g = (g0 as f32 + (g1 as f32 - g0 as f32) * local_t).round() as u8;
            let b = (b0 as f32 + (b1 as f32 - b0 as f32) * local_t).round() as u8;
            let mut st = base.clone();
            st.color = Some(format!("#{r:02x}{g:02x}{b:02x}"));
            st.emit(ch.to_string(), out);
        }
    }

    let mut parts: Vec<serde_json::Value> = Vec::new();
    let mut style = Style::default();
    let mut cur_text = String::new();

    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Legacy `§` / `&` color & formatting codes (`&#rrggbb`, `&x&r&r&g&g&b&b`, `&0..&f`, `&k..&r`)
        let is_legacy_amp = bytes[i] == b'&';
        let is_legacy_sec = input[i..].starts_with('§');
        if is_legacy_amp || is_legacy_sec {
            let prefix_len = if is_legacy_sec { '§'.len_utf8() } else { 1 };
            let rest = &input[i + prefix_len..];
            if let Some(hex_cand) = rest.get(..7)
                && hex_cand.starts_with('#')
                && parse_hex_rgb(hex_cand).is_some()
            {
                style.emit(std::mem::take(&mut cur_text), &mut parts);
                style.reset();
                style.color = Some(hex_cand.to_ascii_lowercase());
                i += prefix_len + 7;
                continue;
            }
            if let Some((hex_color, consumed)) = parse_legacy_x_hex(input, i) {
                style.emit(std::mem::take(&mut cur_text), &mut parts);
                style.reset();
                style.color = Some(hex_color);
                i += consumed;
                continue;
            }
            if let Some(code) = rest.chars().next() {
                let lower = code.to_ascii_lowercase();
                let color_opt = match lower {
                    '0' => Some("black"),
                    '1' => Some("dark_blue"),
                    '2' => Some("dark_green"),
                    '3' => Some("dark_aqua"),
                    '4' => Some("dark_red"),
                    '5' => Some("dark_purple"),
                    '6' => Some("gold"),
                    '7' => Some("gray"),
                    '8' => Some("dark_gray"),
                    '9' => Some("blue"),
                    'a' => Some("green"),
                    'b' => Some("aqua"),
                    'c' => Some("red"),
                    'd' => Some("light_purple"),
                    'e' => Some("yellow"),
                    'f' => Some("white"),
                    _ => None,
                };
                if let Some(c) = color_opt {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.reset();
                    style.color = Some(c.to_owned());
                    i += prefix_len + code.len_utf8();
                    continue;
                }
                let fmt_handled = match lower {
                    'l' => {
                        style.emit(std::mem::take(&mut cur_text), &mut parts);
                        style.bold = true;
                        true
                    }
                    'o' => {
                        style.emit(std::mem::take(&mut cur_text), &mut parts);
                        style.italic = true;
                        true
                    }
                    'n' => {
                        style.emit(std::mem::take(&mut cur_text), &mut parts);
                        style.underlined = true;
                        true
                    }
                    'm' => {
                        style.emit(std::mem::take(&mut cur_text), &mut parts);
                        style.strikethrough = true;
                        true
                    }
                    'k' => {
                        style.emit(std::mem::take(&mut cur_text), &mut parts);
                        style.obfuscated = true;
                        true
                    }
                    'r' => {
                        style.emit(std::mem::take(&mut cur_text), &mut parts);
                        style.reset();
                        true
                    }
                    _ => false,
                };
                if fmt_handled {
                    i += prefix_len + code.len_utf8();
                    continue;
                }
            }
        }

        // MiniMessage `<...>` tags
        if bytes[i] == b'<'
            && let Some(end) = input[i + 1..].find('>')
        {
            let tag = &input[i + 1..i + 1 + end];
            let lower_tag = tag.to_ascii_lowercase();

            // `<gradient:#c1:#c2[:...]>...</gradient>`
            if let Some(spec) = lower_tag.strip_prefix("gradient:") {
                let stops: Vec<(u8, u8, u8)> = spec
                    .split(':')
                    .filter_map(|s| parse_hex_rgb(s).or_else(|| named_rgb(s)))
                    .collect();
                if stops.len() >= 2 {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    let after_open = i + end + 2;
                    let (inner, next_i) = if let Some(rel_close) =
                        input[after_open..].to_ascii_lowercase().find("</gradient>")
                    {
                        (&input[after_open..after_open + rel_close], after_open + rel_close + "</gradient>".len())
                    } else {
                        (&input[after_open..], input.len())
                    };
                    emit_gradient(inner, &stops, &style, &mut parts);
                    i = next_i;
                    continue;
                }
            }

            let handled = match lower_tag.as_str() {
                "bold" | "b" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.bold = true;
                    true
                }
                "/bold" | "/b" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.bold = false;
                    true
                }
                "italic" | "i" | "em" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.italic = true;
                    true
                }
                "/italic" | "/i" | "/em" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.italic = false;
                    true
                }
                "underlined" | "u" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.underlined = true;
                    true
                }
                "/underlined" | "/u" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.underlined = false;
                    true
                }
                "strikethrough" | "st" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.strikethrough = true;
                    true
                }
                "/strikethrough" | "/st" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.strikethrough = false;
                    true
                }
                "obfuscated" | "obf" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.obfuscated = true;
                    true
                }
                "/obfuscated" | "/obf" | "!obfuscated" | "!obf" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.obfuscated = false;
                    true
                }
                "!bold" | "!b" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.bold = false;
                    true
                }
                "!italic" | "!i" | "!em" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.italic = false;
                    true
                }
                "!underlined" | "!u" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.underlined = false;
                    true
                }
                "!strikethrough" | "!st" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.strikethrough = false;
                    true
                }
                "newline" | "br" => {
                    cur_text.push('\n');
                    true
                }
                "reset" | "r" => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.reset();
                    true
                }
                t if t.starts_with('#') && parse_hex_rgb(t).is_some() => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.color = Some(t.to_owned());
                    true
                }
                t if t.starts_with("color:") && (parse_hex_rgb(&t[6..]).is_some() || named_rgb(&t[6..]).is_some()) => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    let norm = match &t[6..] {
                        "grey" => "gray",
                        "dark_grey" => "dark_gray",
                        other => other,
                    };
                    style.color = Some(norm.to_owned());
                    true
                }
                t if named_rgb(t).is_some() => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    let norm = match t {
                        "grey" => "gray",
                        "dark_grey" => "dark_gray",
                        other => other,
                    };
                    style.color = Some(norm.to_owned());
                    true
                }
                t if t.starts_with('/') && (t == "/color" || t == "/gradient" || named_rgb(&t[1..]).is_some()) => {
                    style.emit(std::mem::take(&mut cur_text), &mut parts);
                    style.color = None;
                    true
                }
                _ => false,
            };
            if handled {
                i += end + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        cur_text.push(ch);
        i += ch.len_utf8();
    }
    style.emit(cur_text, &mut parts);

    if parts.is_empty() {
        serde_json::json!({ "text": "" })
    } else if parts.len() == 1 {
        parts.pop().unwrap()
    } else {
        serde_json::json!({ "text": "", "extra": parts })
    }
}

fn parse_legacy_x_hex(input: &str, start: usize) -> Option<(String, usize)> {
    let mut rest = &input[start..];
    let first_prefix = if rest.starts_with('§') {
        '§'.len_utf8()
    } else if rest.starts_with('&') {
        1
    } else {
        return None;
    };
    rest = &rest[first_prefix..];
    if !rest.starts_with('x') && !rest.starts_with('X') {
        return None;
    }
    rest = &rest[1..];
    let mut consumed = first_prefix + 1;
    let mut hex = String::with_capacity(7);
    hex.push('#');
    for _ in 0..6 {
        let p = if rest.starts_with('§') {
            '§'.len_utf8()
        } else if rest.starts_with('&') {
            1
        } else {
            return None;
        };
        rest = &rest[p..];
        let ch = rest.chars().next()?;
        if !ch.is_ascii_hexdigit() {
            return None;
        }
        hex.push(ch.to_ascii_lowercase());
        rest = &rest[ch.len_utf8()..];
        consumed += p + ch.len_utf8();
    }
    Some((hex, consumed))
}

fn is_known_minimessage_tag(lower_tag: &str) -> bool {
    matches!(
        lower_tag,
        "bold"
            | "b"
            | "/bold"
            | "/b"
            | "!bold"
            | "!b"
            | "italic"
            | "i"
            | "em"
            | "/italic"
            | "/i"
            | "/em"
            | "!italic"
            | "!i"
            | "!em"
            | "underlined"
            | "u"
            | "/underlined"
            | "/u"
            | "!underlined"
            | "!u"
            | "strikethrough"
            | "st"
            | "/strikethrough"
            | "/st"
            | "!strikethrough"
            | "!st"
            | "obfuscated"
            | "obf"
            | "/obfuscated"
            | "/obf"
            | "!obfuscated"
            | "!obf"
            | "reset"
            | "r"
            | "/color"
            | "/gradient"
            | "black"
            | "dark_blue"
            | "dark_green"
            | "dark_aqua"
            | "dark_red"
            | "dark_purple"
            | "gold"
            | "gray"
            | "grey"
            | "dark_gray"
            | "dark_grey"
            | "blue"
            | "green"
            | "aqua"
            | "red"
            | "light_purple"
            | "yellow"
            | "white"
            | "/black"
            | "/dark_blue"
            | "/dark_green"
            | "/dark_aqua"
            | "/dark_red"
            | "/dark_purple"
            | "/gold"
            | "/gray"
            | "/grey"
            | "/dark_gray"
            | "/dark_grey"
            | "/blue"
            | "/green"
            | "/aqua"
            | "/red"
            | "/light_purple"
            | "/yellow"
            | "/white"
    ) || (lower_tag.starts_with('#')
        && lower_tag.len() == 7
        && lower_tag[1..].bytes().all(|b| b.is_ascii_hexdigit()))
        || lower_tag.starts_with("color:")
        || lower_tag.starts_with("gradient:")
}

/// Strip legacy `&`/`§` color codes (`&0..&f`, `&k..&r`, `&#rrggbb`, `&x&r&r&g&g&b&b`) and known
/// MiniMessage tags while preserving literal text and unknown `<placeholders>` (e.g. `<jugador>`).
pub fn strip_formatting(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_amp = bytes[i] == b'&';
        let is_sec = input[i..].starts_with('§');
        if is_amp || is_sec {
            let prefix_len = if is_sec { '§'.len_utf8() } else { 1 };
            let rest = &input[i + prefix_len..];
            if let Some(hex_cand) = rest.get(..7)
                && hex_cand.starts_with('#')
                && hex_cand[1..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                i += prefix_len + 7;
                continue;
            }
            if let Some((_, consumed)) = parse_legacy_x_hex(input, i) {
                i += consumed;
                continue;
            }
            if let Some(code) = rest.chars().next() {
                let lower = code.to_ascii_lowercase();
                if matches!(
                    lower,
                    '0'..='9' | 'a'..='f' | 'k'..='o' | 'r'
                ) {
                    i += prefix_len + code.len_utf8();
                    continue;
                }
            }
        }
        if bytes[i] == b'<'
            && let Some(end) = input[i + 1..].find('>')
        {
            let lower_tag = input[i + 1..i + 1 + end].to_ascii_lowercase();
            if lower_tag == "newline" || lower_tag == "br" {
                out.push('\n');
                i += end + 2;
                continue;
            }
            if is_known_minimessage_tag(&lower_tag) {
                i += end + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Convert a MiniMessage and/or legacy `&`/`§` formatted string into a Minecraft
/// Network NBT Text Component (`ComponentSerialization` over `NbtOps`, compatible with
/// every protocol version from 1.20 through 26.4).
pub fn formatted_text_to_nbt(input: &str) -> mc_nbt::Tag {
    let json = minimessage_to_component_json(input);
    mc_nbt::json_to_nbt(&json)
}

pub fn split_host_port(addr: &str) -> (&str, u16) {
    if let Some((h, p)) = addr.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return (h.trim_matches(['[', ']']), port);
    }
    (addr, 25565)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multibyte_utf8_after_legacy_hex_prefix_never_panics() {
        let j1 = minimessage_to_component_json("&#ñabcdef").to_string();
        assert!(j1.contains("ñabcdef"), "got: {j1}");
        let j2 = minimessage_to_component_json("§#🚀12345").to_string();
        assert!(j2.contains("🚀12345"), "got: {j2}");
        // 6-byte UTF-8 string containing a 4-byte emoji (exercises parse_hex_rgb)
        let j3 = minimessage_to_component_json("<#🚀12>hi").to_string();
        assert!(j3.contains("hi"), "got: {j3}");
    }

    #[test]
    fn parses_minimessage_gradients_styles_and_legacy_codes() {
        let g = minimessage_to_component_json("<bold><gradient:#ff0000:#0000ff>ABC</gradient></bold>");
        let extra = g["extra"].as_array().expect("gradient produces extra spans");
        assert_eq!(extra.len(), 3);
        assert_eq!(extra[0]["text"], "A");
        assert_eq!(extra[0]["color"], "#ff0000");
        assert_eq!(extra[0]["bold"], true);
        assert_eq!(extra[2]["text"], "C");
        assert_eq!(extra[2]["color"], "#0000ff");

        let leg = minimessage_to_component_json("&c&lRed&r&oItal&#12ab34Hex<newline>Line2");
        let le = leg["extra"].as_array().unwrap();
        assert_eq!(le[0]["color"], "red");
        assert_eq!(le[0]["bold"], true);
        assert_eq!(le[1]["italic"], true);
        assert_eq!(le[2]["color"], "#12ab34");
        assert_eq!(le[2]["text"], "Hex\nLine2");
    }

    #[test]
    fn formats_authme_welcome_banner_to_valid_network_nbt() {
        let line = "&e&l¡Bienvenido a &6&lBEICHENMC&e&l, &fPlayerOne&e&l!";
        let tag = formatted_text_to_nbt(line);

        let mut wire = Vec::new();
        mc_nbt::write_network(&tag, &mut wire).unwrap();
        let mut r = wire.as_slice();
        let decoded_tag = mc_nbt::read_network(&mut r).unwrap();
        assert!(r.is_empty());

        let text = mc_protocol::text::Text::from_nbt(&decoded_tag).unwrap();
        assert_eq!(text.to_plain(), "¡Bienvenido a BEICHENMC, PlayerOne!");
        assert_eq!(text.extra.len(), 5);
        assert_eq!(text.extra[0].style.color, mc_protocol::text::TextColor::named("yellow"));
        assert_eq!(text.extra[0].style.bold, Some(true));
        assert_eq!(text.extra[1].style.color, mc_protocol::text::TextColor::named("gold"));
        assert_eq!(text.extra[1].style.bold, Some(true));
        assert_eq!(text.extra[3].style.color, mc_protocol::text::TextColor::named("white"));
        assert_eq!(text.extra[3].style.bold, None);
        assert_eq!(text.extra[4].style.color, mc_protocol::text::TextColor::named("yellow"));
        assert_eq!(text.extra[4].style.bold, Some(true));
    }

    #[test]
    fn strip_formatting_removes_codes_and_preserves_placeholders() {
        assert_eq!(
            strip_formatting("&c&lTestNet &8&l» &7Uso: &e/find <jugador>"),
            "TestNet » Uso: /find <jugador>"
        );
        assert_eq!(
            strip_formatting("&#12ab34A &x&f&f&0&0&0&0B <gold>[C]</gold> <gradient:#000000:#ffffff>D</gradient> <!italic>E"),
            "A B [C] D E"
        );
    }

    #[test]
    fn parses_legacy_x_hex_and_negative_decorations() {
        let j = minimessage_to_component_json("&x&a&b&c&d&e&fHex<italic>I<!italic>N");
        let extra = j["extra"].as_array().expect("extra spans");
        assert_eq!(extra[0]["color"], "#abcdef");
        assert_eq!(extra[0]["text"], "Hex");
        assert_eq!(extra[1]["italic"], true);
        assert!(extra[2].get("italic").is_none());
        assert_eq!(extra[2]["text"], "N");
    }

    #[test]
    fn normalizes_grey_and_dark_grey_in_both_short_and_color_tags() {
        let comp = minimessage_to_component_json(
            "<grey>A</grey><dark_grey>B</dark_grey><color:grey>C</color><color:dark_grey>D</color>",
        );
        let extra = comp["extra"].as_array().unwrap();
        assert_eq!(extra.len(), 4);
        assert_eq!(extra[0]["color"], "gray");
        assert_eq!(extra[1]["color"], "dark_gray");
        assert_eq!(extra[2]["color"], "gray");
        assert_eq!(extra[3]["color"], "dark_gray");
    }

    #[tokio::test]
    async fn build_status_json_advertises_26_4_and_clamps_out_of_range_protocols() {
        let mut cfg = crate::config::ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.motd = "<color:grey>Beichen</color> <gold>26.4".into();
        cfg.show_max_players = 250;
        let state = ProxyState::new(cfg, None).unwrap();

        let raw_26_4 = build_status_json(&state, ProtocolVersion::V26_4.protocol(), "play.test").await;
        let val_26_4: serde_json::Value = serde_json::from_str(&raw_26_4).unwrap();
        assert_eq!(val_26_4["version"]["protocol"].as_i64(), Some(778));
        assert_eq!(val_26_4["players"]["max"].as_i64(), Some(250));
        assert!(val_26_4["version"]["name"].as_str().unwrap().contains("26.4"));

        let raw_26_4_1 = build_status_json(&state, ProtocolVersion::V26_4_1.protocol(), "play.test").await;
        let val_26_4_1: serde_json::Value = serde_json::from_str(&raw_26_4_1).unwrap();
        assert_eq!(val_26_4_1["version"]["protocol"].as_i64(), Some(779));
        assert!(val_26_4_1["version"]["name"].as_str().unwrap().contains("26.4.1"));

        // Unknown future protocol falls back cleanly to max configured protocol (779)
        let raw_future = build_status_json(&state, 999, "play.test").await;
        let val_future: serde_json::Value = serde_json::from_str(&raw_future).unwrap();
        assert_eq!(val_future["version"]["protocol"].as_i64(), Some(779));
    }

    async fn spawn_mock_status_server(online: i32, max: i32, motd: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut conn = McConn::new(stream, Duration::from_secs(5), PacketLimiter::unlimited());
                    // Read Handshake + StatusRequest
                    let _ = conn.read_packet().await;
                    let _ = conn.read_packet().await;
                    let json = serde_json::json!({
                        "version": { "name": "Mock 26.4", "protocol": 778 },
                        "players": { "max": max, "online": online, "sample": [] },
                        "description": { "text": motd },
                    })
                    .to_string();
                    let mut body = Vec::new();
                    mc_protocol::write_utf8(&mut body, &json, 32767);
                    let _ = conn.write_packet(0, &body).await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn forced_host_status_ping_reports_target_backend_count_never_global_or_main() {
        let main_addr = spawn_mock_status_server(24, 100, "Main Server").await;
        let meetups_addr = spawn_mock_status_server(0, 60, "Meetups Server").await;

        let mut cfg = crate::config::ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.ping_passthrough = crate::config::PingPassthroughConfig::Flags {
            version: false,
            players: true,
            description: true,
            favicon: true,
            modinfo: false,
        };
        cfg.servers.backends.clear();
        cfg.servers.backends.insert("main".to_owned(), main_addr);
        cfg.servers.backends.insert("meetups".to_owned(), meetups_addr);
        cfg.servers.backends.insert("offline_srv".to_owned(), "127.0.0.1:1".to_owned());
        cfg.servers.try_order = vec!["main".to_owned()];
        cfg.forced_hosts.insert("24h.example.test".to_owned(), vec!["meetups".to_owned()]);
        cfg.forced_hosts.insert("down.example.test".to_owned(), vec!["offline_srv".to_owned()]);

        let state = ProxyState::new(cfg, None).unwrap();
        // Register 3 online players on `main` and 0 on `meetups`/`offline_srv`.
        for i in 0..3 {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            state.register_player(crate::state::ConnectedPlayerInfo {
                session_id: i + 1,
                uuid: uuid::Uuid::new_v4(),
                username: format!("MainPlayer{i}"),
                protocol: ProtocolVersion::V26_4,
                peer: "127.0.0.1:1234".parse().unwrap(),
                current_server: "main".to_owned(),
                control_tx: tx,
            });
        }

        // 1. Default host -> pings `main` (24 online, Main Server MOTD)
        let main_json: serde_json::Value = serde_json::from_str(
            &build_status_json(&state, ProtocolVersion::V26_4.protocol(), "play.example.test").await,
        )
        .unwrap();
        assert_eq!(main_json["players"]["online"].as_i64(), Some(24));
        assert_eq!(main_json["description"]["text"].as_str(), Some("Main Server"));

        // 2. Forced host (including `:port` / uppercase / trailing dot) -> pings `meetups` (0 online!)
        for host in ["24h.example.test", "24H.EXAMPLE.TEST.:25565", "24h.example.test\0FML\0"] {
            let meetups_json: serde_json::Value = serde_json::from_str(
                &build_status_json(&state, ProtocolVersion::V26_4.protocol(), host).await,
            )
            .unwrap();
            assert_eq!(
                meetups_json["players"]["online"].as_i64(),
                Some(0),
                "forced host {host} must report meetups's 0 players, not main's 24"
            );
            assert_eq!(meetups_json["description"]["text"].as_str(), Some("Meetups Server"));
        }

        // 3. Forced host whose backend probe fails -> MUST still report 0 (scoped to offline_srv),
        //    never leaking `main`'s 3 proxy-connected players!
        let down_json: serde_json::Value = serde_json::from_str(
            &build_status_json(&state, ProtocolVersion::V26_4.protocol(), "down.example.test").await,
        )
        .unwrap();
        assert_eq!(down_json["players"]["online"].as_i64(), Some(0));
    }

    #[test]
    fn format_version_name_and_via_range_follow_configured_protocol_bounds() {
        assert_eq!(
            format_version_name(true, true, 763, 778),
            "BeichenMC 1.20.1-26.4"
        );
        assert_eq!(
            format_via_range(true, true, 763, 778),
            "1.20.1 (763) - 26.4 (778)"
        );
        assert_eq!(
            format_version_name(true, true, 769, 779),
            "BeichenMC 1.21.4-26.4.1"
        );
        assert_eq!(
            format_via_range(true, true, 769, 779),
            "1.21.4 (769) - 26.4.1 (779)"
        );
        assert_eq!(
            format_version_name(true, true, 769, 778),
            "BeichenMC 1.21.4-26.4"
        );
        assert_eq!(
            format_via_range(true, true, 769, 778),
            "1.21.4 (769) - 26.4 (778)"
        );
        assert_eq!(
            format_version_name(true, true, 778, 778),
            "BeichenMC 26.4"
        );
        assert_eq!(format_via_range(true, true, 778, 778), "26.4 (778)");
        assert_eq!(
            format_version_name(false, true, 769, 779),
            "BeichenMC 26.4.1"
        );
        assert_eq!(
            format_version_name(true, false, 769, 779),
            "BeichenMC 26.4.1"
        );
        assert_eq!(format_via_range(false, true, 769, 779), "26.4.1 (779)");
        assert_eq!(format_via_range(true, false, 769, 779), "26.4.1 (779)");
        // Clamping when a bound lies between known protocol versions
        assert_eq!(
            format_version_name(true, true, 770, 777),
            "BeichenMC 1.21.5-26.3"
        );
    }
}
