//! Backend connector: opens TCP to a configured backend, negotiates protocol version,
//! executes Handshake + Login (Velocity Modern / Legacy / None forwarding), compression,
//! and Login-phase `CookieRequest`/`CookieResponse` passthrough to the client (in Configuration),
//! handing back a ready `McConn` positioned at the start of the **Configuration** phase!

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use beichen_via::{
    ConfigClientbound, ConfigServerbound, LoginClientbound, LoginServerbound, ProtocolVersion,
    ViaMappings,
};
use mc_protocol::item::ProfileProperty;
use mc_protocol::{Decode, Encode, VarInt};
use tokio::net::TcpStream;
use uuid::Uuid;

use crate::config::ForwardingMode;
use crate::forwarding::{
    build_legacy_forwarding_host, build_modern_forwarding_payload, VELOCITY_CHANNEL,
};
use crate::framing::{McConn, PacketLimiter};
use crate::state::ProxyState;
use crate::status::{resolve_backend_protocol, split_host_port};

pub struct BackendConnection {
    pub server_name: String,
    pub addr: String,
    pub conn: McConn,
    pub protocol: ProtocolVersion,
    pub backend_uuid: Uuid,
    pub backend_name: String,
}

/// Connect to backend `server_name`, complete Login + Forwarding (+ optional Login Cookie
/// relay through the client currently in Configuration phase), send `LoginAcknowledged`,
/// and return the backend connection ready for Configuration phase!
#[allow(clippy::too_many_arguments)]
pub async fn connect_backend(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    server_name: &str,
    addr: &str,
    original_host: &str,
    client_ip: IpAddr,
    uuid: Uuid,
    username: &str,
    properties: &[ProfileProperty],
) -> Result<BackendConnection> {
    let (conn_timeout, read_timeout, comp_level, fwd_mode, secret) = {
        let cfg = state.config.read();
        (
            Duration::from_millis(cfg.advanced.connection_timeout.max(500)),
            Duration::from_millis(cfg.advanced.read_timeout.max(5000)),
            cfg.advanced.compression_level,
            cfg.player_info_forwarding_mode,
            cfg.forwarding_secret_bytes(),
        )
    };

    if fwd_mode == ForwardingMode::Modern && secret.is_empty() {
        bail!("Velocity Modern forwarding requires a non-empty forwarding_secret");
    }

    let backend_ver = resolve_backend_protocol(state, server_name, addr).await;
    let stream = tokio::time::timeout(conn_timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow!("connect timeout to backend `{server_name}` ({addr})"))??;
    let mut conn = McConn::new(stream, read_timeout, PacketLimiter::unlimited());
    conn.set_compression_level(comp_level);

    // 1. Handshake (state = 2 Login)
    let (fallback_host, port) = split_host_port(addr);
    let hs_host = match fwd_mode {
        ForwardingMode::Legacy => {
            build_legacy_forwarding_host(original_host, client_ip, uuid, properties)
        }
        ForwardingMode::Modern | ForwardingMode::None => {
            let clean = original_host
                .split('\0')
                .next()
                .unwrap_or(fallback_host)
                .split('?')
                .next()
                .unwrap_or(fallback_host);
            if clean.is_empty() {
                fallback_host.to_owned()
            } else {
                clean.to_owned()
            }
        }
    };
    let mut hs = Vec::with_capacity(hs_host.len() + 16);
    VarInt(backend_ver.protocol()).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, &hs_host, 32767);
    port.encode(&mut hs);
    VarInt(2).encode(&mut hs); // Login
    conn.write_packet(0, &hs).await?;

    // 2. Login Start (`Hello`)
    let maps = ViaMappings::global();
    let hello_id = maps
        .login_c2s(backend_ver, LoginServerbound::Hello)
        .unwrap_or(0);
    let mut hello = Vec::with_capacity(38);
    mc_protocol::write_utf8(&mut hello, username, 16);
    if !backend_ver.has_configuration_phase() {
        // 1.20.1 (proto 763) Login Start uses Option<UUID>
        true.encode(&mut hello);
    }
    uuid.encode(&mut hello);
    conn.write_packet(hello_id, &hello).await?;

    // 3. Drive backend Login loop until `LoginFinished`
    let id_disconnect = maps.login_s2c(backend_ver, LoginClientbound::LoginDisconnect);
    let id_compression = if backend_ver >= ProtocolVersion::V26_4 {
        maps.login_s2c(backend_ver, LoginClientbound::SetupCompression)
    } else {
        maps.login_s2c(backend_ver, LoginClientbound::LoginCompression)
    };
    let id_apply_options = maps.login_s2c(backend_ver, LoginClientbound::ApplyOptions);
    let id_options_applied = maps.login_c2s(backend_ver, LoginServerbound::OptionsApplied);
    let id_query = maps.login_s2c(backend_ver, LoginClientbound::CustomQuery);
    let id_cookie_req = maps.login_s2c(backend_ver, LoginClientbound::CookieRequest);
    let id_finished = maps.login_s2c(backend_ver, LoginClientbound::LoginFinished);
    let id_hello_enc = if backend_ver >= ProtocolVersion::V26_4 {
        maps.login_s2c(backend_ver, LoginClientbound::Key)
    } else {
        maps.login_s2c(backend_ver, LoginClientbound::Hello)
    };
    let id_query_ans = maps
        .login_c2s(backend_ver, LoginServerbound::CustomQueryAnswer)
        .unwrap_or(2);
    let id_cookie_resp = maps.login_c2s(backend_ver, LoginServerbound::CookieResponse);
    let id_login_ack = maps
        .login_c2s(backend_ver, LoginServerbound::LoginAcknowledged)
        .unwrap_or(3);

    let cfg_cookie_req = maps.config_s2c(client_ver, ConfigClientbound::CookieRequest);
    let cfg_cookie_resp = maps.config_c2s(client_ver, ConfigServerbound::CookieResponse);
    let mut pending_compression: Option<Option<usize>> = None;

    loop {
        let Some(pkt) = conn.read_packet().await? else {
            bail!("backend `{server_name}` closed connection during Login");
        };

        if Some(pkt.id) == id_compression {
            let mut r = pkt.body.as_ref();
            let threshold = VarInt::decode(&mut r)?.0;
            let comp = (threshold >= 0).then_some(threshold as usize);
            if backend_ver >= ProtocolVersion::V26_4 {
                pending_compression = Some(comp);
            } else {
                conn.set_compression(comp);
            }
        } else if Some(pkt.id) == id_apply_options {
            let options = pkt.body.first().copied().unwrap_or(0);
            if let Some(ack_opt) = id_options_applied {
                conn.write_packet(ack_opt, &[]).await?;
            }
            if (options & mc_protocol::packets::login::connection_options::FLAG_COMPRESSION) != 0
                && let Some(comp) = pending_compression.take()
            {
                conn.set_compression(comp);
            }
        } else if Some(pkt.id) == id_cookie_req {
            // Relay Login-phase CookieRequest via client's active Configuration phase!
            if let (Some(c_req_id), Some(c_resp_id), Some(b_resp_id)) =
                (cfg_cookie_req, cfg_cookie_resp, id_cookie_resp)
            {
                client.write_packet(c_req_id, &pkt.body).await?;
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut relayed = false;
                let mut ignored = 0usize;
                loop {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let pkt_opt = match tokio::time::timeout(rem, client.read_packet()).await {
                        Ok(res) => res?,
                        Err(_) => break,
                    };
                    let Some(cpkt) = pkt_opt else {
                        bail!("client disconnected waiting for Login CookieResponse");
                    };
                    if cpkt.id == c_resp_id {
                        conn.write_packet(b_resp_id, &cpkt.body).await?;
                        relayed = true;
                        break;
                    }
                    ignored += 1;
                    if ignored > 64 {
                        bail!("too many non-CookieResponse packets during backend Login cookie relay");
                    }
                }
                if !relayed {
                    bail!("timeout waiting for client CookieResponse during backend Login");
                }
            } else if let Some(b_resp_id) = id_cookie_resp {
                // Pre-1.20.5 clients do not support cookies: reply immediately with an empty
                // CookieResponse (`has_payload = false`) so 1.20.5+ backends never hang in Login.
                let mut r = pkt.body.as_ref();
                let key = mc_protocol::read_utf8(&mut r, 32767)?;
                let mut resp = Vec::with_capacity(key.len() + 8);
                mc_protocol::write_utf8(&mut resp, &key, 32767);
                false.encode(&mut resp);
                conn.write_packet(b_resp_id, &resp).await?;
            }
        } else if Some(pkt.id) == id_query {
            let mut r = pkt.body.as_ref();
            let tx_id = VarInt::decode(&mut r)?.0;
            let channel = mc_protocol::read_utf8(&mut r, 32767)?;
            if channel == VELOCITY_CHANNEL && fwd_mode == ForwardingMode::Modern {
                let req_ver = r.first().copied().unwrap_or(1);
                let payload = build_modern_forwarding_payload(
                    &secret,
                    req_ver,
                    client_ip,
                    uuid,
                    username,
                    properties,
                );
                let mut ans = Vec::with_capacity(payload.len() + 8);
                VarInt(tx_id).encode(&mut ans);
                true.encode(&mut ans);
                ans.extend_from_slice(&payload);
                conn.write_packet(id_query_ans, &ans).await?;
            } else {
                // Decline unknown login plugin queries cleanly
                let mut ans = Vec::with_capacity(8);
                VarInt(tx_id).encode(&mut ans);
                false.encode(&mut ans);
                conn.write_packet(id_query_ans, &ans).await?;
            }
        } else if Some(pkt.id) == id_finished {
            let mut r = pkt.body.as_ref();
            let backend_uuid = Uuid::decode(&mut r).unwrap_or(uuid);
            let backend_name =
                mc_protocol::read_utf8(&mut r, 16).unwrap_or_else(|_| username.to_owned());
            let mut fin_options: u8 = 0;
            if backend_ver >= ProtocolVersion::V26_4 {
                if let Ok(prop_count) = VarInt::decode(&mut r) {
                    for _ in 0..prop_count.0.max(0) {
                        let _ = mc_protocol::read_utf8(&mut r, 32767);
                        let _ = mc_protocol::read_utf8(&mut r, 32767);
                        if bool::decode(&mut r).unwrap_or(false) {
                            let _ = mc_protocol::read_utf8(&mut r, 32767);
                        }
                    }
                }
                let _ = Uuid::decode(&mut r);
                fin_options = u8::decode(&mut r).unwrap_or(0);
            }

            // Acknowledge login -> 1.20.2+ backends transition into Configuration phase;
            // 1.20.1 (proto 763) transitions directly into Play without LoginAcknowledged!
            if backend_ver.has_configuration_phase() {
                conn.write_packet(id_login_ack, &[]).await?;
            }
            if backend_ver >= ProtocolVersion::V26_4
                && (fin_options & mc_protocol::packets::login::connection_options::FLAG_COMPRESSION) != 0
                && let Some(comp) = pending_compression.take()
            {
                conn.set_compression(comp);
            }
            return Ok(BackendConnection {
                server_name: server_name.to_owned(),
                addr: addr.to_owned(),
                conn,
                protocol: backend_ver,
                backend_uuid,
                backend_name,
            });
        } else if Some(pkt.id) == id_disconnect {
            let mut r = pkt.body.as_ref();
            let reason = mc_protocol::read_utf8(&mut r, 262_144).unwrap_or_default();
            bail!("backend `{server_name}` rejected login: {reason}");
        } else if Some(pkt.id) == id_hello_enc {
            bail!(
                "backend `{server_name}` has online-mode=true; backends behind beichenmc-proxy must run offline-mode with forwarding"
            );
        }
    }
}
