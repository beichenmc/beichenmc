//! Complete per-client proxy session state machine:
//! HAProxy -> Handshake (Status | Login | Transfer) -> Login (Online/Hybrid/Offline)
//! -> Ban/IP-Ban Gate (`beichen-bans`) -> [Auth Limbo] -> LuckPerms Join Sync
//! -> Configuration (`beichen-via`, Resource Pack tracking)
//! -> Play (Zero-Copy Fast Path / `beichen-via`, Mute Gate, Rate Limiters,
//!          Full Brigadier PlHide + Proxy Commands, Instant `/skin` Refresh,
//!          BungeeCord Plugin Messaging, Resource Pack Pop on Switch,
//!          Live Configuration-Phase Server Switching + Failover + Reconnect Limbo,
//!          and Linux Kernel `TCP_INFO` Bridge)!

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use beichen_auth::{render_welcome_lines, LoginDecision, WelcomeContext};
use beichen_bans::{now_millis, BanCheckResult};
use beichen_via::{
    ConfigClientbound, ConfigServerbound, LoginClientbound, LoginServerbound, Phase,
    PlayClientbound, PlayServerbound, ProtocolVersion, ViaMappings, ViaSession,
};
use bytes::BytesMut;
use mc_nbt::Tag;
use mc_protocol::item::ProfileProperty;
use mc_protocol::{Decode, Encode, VarInt};
use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::antibot::SlidingRateLimiter;
use crate::backend::{connect_backend, BackendConnection};
use crate::bungee_channel::{handle_bungee_plugin_message, BungeeAction, BUNGEECORD_CHANNEL};
use crate::chat_signing::{
    player_chat_to_disguised_chat, signed_command_to_unsigned_body,
    strip_login_enforces_secure_chat, strip_serverbound_chat,
};
use crate::commands::{
    announced_proxy_commands, complete_proxy_command, try_handle_proxy_command, CommandOutcome,
};
use crate::config::AuthMode;
use crate::crypto::{
    ct_eq, minecraft_server_hash, offline_uuid, verify_has_joined, SessionKeys264, X25519Keypair,
};
use crate::framing::{McConn, PacketLimiter, RawPacket};
use crate::haproxy::read_proxy_protocol;
use crate::limbo::{
    run_auth_limbo, run_bot_verify_limbo, run_reconnect_limbo, send_formatted_system_chat,
    send_raw_json_system_chat, send_system_chat, transition_play_to_config, AuthLimboMode,
    AuthLimboResult,
    ReconnectLimboResult, RESTART_LIMBO_CHANNEL,
};
use crate::plhide::{filter_commands_packet_for, is_command_blocked_for};
use crate::state::{ConnectedPlayerInfo, PlayerControl, ProxyState};
use crate::status::handle_status_phase;
use crate::telemetry_bridge::{encode_tcp_info_payload, sample_edge_tcp_info};

/// Entrypoint spawned per accepted client TCP socket.
pub async fn handle_client(state: Arc<ProxyState>, mut stream: TcpStream, raw_peer: SocketAddr) {
    let raw_peer = SocketAddr::new(raw_peer.ip().to_canonical(), raw_peer.port());
    let (haproxy, trusted_proxies, read_timeout, comp_level, lim_cfg) = {
        let cfg = state.config.read();
        (
            cfg.advanced.haproxy_protocol,
            cfg.advanced.haproxy_trusted_proxies.clone(),
            Duration::from_millis(cfg.advanced.read_timeout.max(5000)),
            cfg.advanced.compression_level,
            cfg.packet_limiter.clone(),
        )
    };

    let mut prefill = BytesMut::new();
    let (peer, is_local_healthcheck) = if haproxy {
        let peer_trusted = !trusted_proxies.is_empty()
            && trusted_proxies
                .iter()
                .any(|pat| beichen_auth::ip_matches_pattern(raw_peer.ip(), pat));
        if !peer_trusted {
            tracing::warn!(
                peer = %raw_peer,
                "rejected connection: peer is not in advanced.haproxy-trusted-proxies"
            );
            return;
        }
        match tokio::time::timeout(
            Duration::from_secs(5),
            read_proxy_protocol(&mut stream, raw_peer, &mut prefill),
        )
        .await
        {
            Ok(Ok(hdr)) => (
                SocketAddr::new(hdr.real_peer.ip().to_canonical(), hdr.real_peer.port()),
                hdr.is_local_healthcheck,
            ),
            Ok(Err(e)) => {
                tracing::debug!(peer = %raw_peer, err = %e, "invalid HAProxy header");
                return;
            }
            Err(_) => return,
        }
    } else {
        (raw_peer, false)
    };

    // HAProxy `check-send-proxy` (`v2 LOCAL` / `v1 UNKNOWN`) probes close immediately without MC bytes:
    // skip anti-bot rate limits and connection counters so frequent probes from `192.0.2.1` stay invisible!
    if is_local_healthcheck && prefill.is_empty() {
        match tokio::time::timeout(Duration::from_millis(50), stream.read_buf(&mut prefill)).await {
            Ok(Ok(0)) | Err(_) => {
                let _ = stream.shutdown().await;
                return;
            }
            Ok(Err(_)) => return,
            Ok(Ok(_)) => {}
        }
    }

    state
        .metrics
        .connections_accepted
        .fetch_add(1, Ordering::Relaxed);

    let _permit = match state.firewall.try_accept(peer.ip()) {
        Ok(p) => p,
        Err(reason) => {
            tracing::debug!(peer = %peer, ?reason, "anti-bot rejected connection");
            return;
        }
    };

    let limiter = PacketLimiter::new(
        lim_cfg.interval,
        lim_cfg.packets_per_second,
        lim_cfg.bytes_per_second,
        lim_cfg.decompressed_bytes_per_second,
    );
    let mut client = McConn::with_prefill(stream, prefill, read_timeout, limiter);
    client.set_compression_level(comp_level);

    if let Err(e) = drive_session(Arc::clone(&state), &mut client, peer).await {
        let msg = e.to_string();
        if msg.contains("Connection reset") || msg.contains("Broken pipe") || msg.contains("early eof") {
            tracing::debug!(peer = %peer, err = %msg, "client session ended");
        } else {
            tracing::warn!(peer = %peer, err = %msg, "client session ended with error");
        }
    }
    client.shutdown().await;
}

async fn drive_session(
    state: Arc<ProxyState>,
    client: &mut McConn,
    peer: SocketAddr,
) -> Result<()> {
    // 1. Handshake packet (id = 0)
    let Some(hs_pkt) = client.read_packet().await? else {
        return Ok(());
    };
    if hs_pkt.id != 0 {
        bail!("expected Handshake packet 0, got {}", hs_pkt.id);
    }
    let mut r = hs_pkt.body.as_ref();
    let proto_num = VarInt::decode(&mut r)?.0;
    let host = mc_protocol::read_utf8(&mut r, 1024)?;
    let _port = u16::decode(&mut r)?;
    let next_state = VarInt::decode(&mut r)?.0;

    if next_state == 1 {
        state.firewall.record_status_ping(peer.ip());
        return handle_status_phase(&state, client, proto_num, &host).await;
    }
    if next_state != 2 && next_state != 3 {
        bail!("invalid handshake next_state {next_state}");
    }

    let (accepts_transfers, login_ratelimit_ms, min_p, max_p) = {
        let cfg = state.config.read();
        (
            cfg.advanced.accepts_transfers,
            cfg.advanced.login_ratelimit,
            cfg.via.min_protocol,
            cfg.via.max_protocol,
        )
    };

    // Enforce 1.20.5+ Transfer intent policy (`advanced.accepts-transfers`)
    if next_state == 3 && !accepts_transfers {
        send_login_disconnect(
            client,
            "Este servidor no acepta transferencias / This server does not accept transfers.",
        )
        .await?;
        return Ok(());
    }

    // Check anti-bot login gate (ping-before-join) AND Velocity `advanced.login-ratelimit`
    if let Err(reason) = state.firewall.check_login_allowed(peer.ip()) {
        send_login_disconnect(client, reason.user_message()).await?;
        return Ok(());
    }
    if let Err(reason) = state
        .firewall
        .check_login_ratelimit(peer.ip(), login_ratelimit_ms)
    {
        send_login_disconnect(client, reason.user_message()).await?;
        return Ok(());
    }

    // Validate protocol version in supported window (1.20..26.4)
    let Some(client_ver) = ProtocolVersion::from_protocol(proto_num) else {
        send_login_disconnect(
            client,
            &format!(
                "Unsupported Minecraft version (protocol {proto_num}). Supported: 1.20 – 26.4 ({min_p}–{max_p})."
            ),
        )
        .await?;
        return Ok(());
    };
    if proto_num < min_p || proto_num > max_p {
        send_login_disconnect(
            client,
            &format!(
                "Minecraft version {} is disabled on this proxy.",
                client_ver.name()
            ),
        )
        .await?;
        return Ok(());
    }
    if !ViaMappings::has_multi_version() && client_ver != ProtocolVersion::V26_4 {
        send_login_disconnect(
            client,
            "This proxy is running in native Minecraft 26.4 mode (optional 1.20–26.3 translation tables not generated). Connect with Minecraft 26.4.",
        )
        .await?;
        return Ok(());
    }

    // 2. Login Start (`Hello`)
    let maps = ViaMappings::global();
    let Some(hello_pkt) = client.read_packet().await? else {
        return Ok(());
    };
    if Some(hello_pkt.id) != maps.login_c2s(client_ver, LoginServerbound::Hello) {
        bail!("expected Login Hello packet");
    }
    let mut hr = hello_pkt.body.as_ref();
    let mut username = mc_protocol::read_utf8(&mut hr, 16)?;
    let _client_claimed_uuid = if client_ver == ProtocolVersion::V1_20 {
        if beichen_via::wire::read_bool(&mut hr).unwrap_or(false) {
            Uuid::decode(&mut hr).ok()
        } else {
            None
        }
    } else {
        Uuid::decode(&mut hr).ok()
    };

    if username.is_empty() || !username.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        send_login_disconnect(client, "Invalid username.").await?;
        return Ok(());
    }

    // 3. Run 3-in-1 `beichen-auth` (FastLogin + LimboAuth + AuthMe) decision engine!
    let (
        global_online,
        prevent_proxy,
        comp_thresh,
        auth_mode,
        force_single_session,
        session_url,
        kick_existing,
    ) = {
        let cfg = state.config.read();
        (
            cfg.online_mode,
            cfg.prevent_client_proxy_connections,
            cfg.advanced.compression_threshold,
            cfg.auth.mode,
            cfg.auth.force_single_session,
            cfg.auth.mojang_session_url.clone(),
            cfg.kick_existing_players,
        )
    };

    if state.is_in_auth_limbo(&username) {
        send_login_disconnect(
            client,
            "Ya hay una sesión de autenticación activa para esta cuenta. (Another login session is already active.)",
        )
        .await?;
        return Ok(());
    }

    let existing_player = state.find_player(&username);
    let already_online = existing_player.is_some();
    let active_from_ip = state.active_players_from_ip(peer.ip());

    let decision = state
        .auth
        .decide_login(
            &username,
            peer.ip(),
            global_online,
            already_online,
            active_from_ip,
        )
        .await;

    // If kicking existing players is disabled, reject duplicate sessions early (never kick pre-auth!).
    // When `kick_existing = true`, kicking the existing player is deferred until AFTER full auth & ban clearance!
    if existing_player.is_some()
        && !matches!(decision, LoginDecision::Reject(_))
        && !kick_existing
    {
        send_login_disconnect(client, "You are already connected to this proxy.").await?;
        return Ok(());
    }

    let was_offline_session_resume = matches!(
        decision,
        LoginDecision::OfflineAutoLogin { floodgate: false, .. }
    );
    let (use_online, mut uuid, mut needs_auth_limbo, pending_rename_from) = match decision {
        LoginDecision::Reject(reason) => {
            state.metrics.auth_rejections.fetch_add(1, Ordering::Relaxed);
            if !state.auth.is_restricted_ip_allowed(&username, peer.ip()) {
                state.notify_staff_formatted(
                    &["beichen.auth.admin", "authme.admin", "beichen.proxy.admin"],
                    &format!(
                        "&c[北辰] &7Acceso bloqueado a cuenta restringida &f{username} &7desde IP no autorizada &e{}&7.",
                        peer.ip()
                    ),
                );
            }
            send_login_disconnect(client, &reason).await?;
            return Ok(());
        }
        LoginDecision::PassThrough { use_online_mode } => {
            (use_online_mode, offline_uuid(&username), false, None)
        }
        LoginDecision::RequireOnlineMode {
            auto_login,
            pending_rename_from,
            ..
        } => (
            true,
            offline_uuid(&username),
            !auto_login,
            pending_rename_from,
        ),
        LoginDecision::OfflineAutoLogin {
            uuid: acc_uuid,
            username: canonical,
            ..
        } => {
            state
                .metrics
                .auth_session_resumes
                .fetch_add(1, Ordering::Relaxed);
            username = canonical;
            (false, acc_uuid, false, None)
        }
        LoginDecision::RequireAuthLimbo {
            uuid: acc_uuid,
            username: canonical,
            ..
        } => {
            username = canonical;
            (false, acc_uuid, true, None)
        }
    };

    let mut properties: Vec<ProfileProperty> = Vec::new();

    if use_online {
        let verified = if client_ver >= ProtocolVersion::V26_4 {
            // Minecraft 26.4+ Login Encryption: X25519 + HKDF-SHA256 + Base32-hex hasJoined
            // + explicit ApplyOptions(FLAG_ENCRYPTION) / OptionsApplied handshake!
            let server_kp = X25519Keypair::generate();
            let salt = rand::rng().next_u64() as i64;
            let key_s2c_id = maps
                .login_s2c(client_ver, LoginClientbound::Key)
                .unwrap_or(1);
            let pub_spki = server_kp.public_key_spki();
            // 26.4 ClientboundKeyPacket: i64 salt | utf8(20) serverId ("server") | byte[] serverKey | bool shouldAuthenticate
            let mut req = Vec::with_capacity(pub_spki.len() + 24);
            salt.encode(&mut req);
            mc_protocol::write_utf8(&mut req, "server", 20);
            VarInt(pub_spki.len() as i32).encode(&mut req);
            req.extend_from_slice(pub_spki);
            true.encode(&mut req); // should_authenticate
            client.write_packet(key_s2c_id, &req).await?;

            let Some(key_pkt) = client.read_packet().await? else {
                state.auth.note_failed_online_attempt(&username, peer.ip());
                return Ok(());
            };
            if Some(key_pkt.id) != maps.login_c2s(client_ver, LoginServerbound::Key) {
                state.auth.note_failed_online_attempt(&username, peer.ip());
                bail!("expected Login Key response (26.4+)");
            }
            let mut kr = key_pkt.body.as_ref();
            let client_pub_len = VarInt::decode(&mut kr)?.0.max(0) as usize;
            let client_pub = mc_protocol::take(&mut kr, client_pub_len)?;
            let sig_len = VarInt::decode(&mut kr)?.0.max(0) as usize;
            let client_sig = mc_protocol::take(&mut kr, sig_len)?;

            let sk = match SessionKeys264::derive_server(
                &server_kp,
                client_pub,
                &username,
                client_ver.protocol(),
                salt,
                true,
            ) {
                Ok(sk) => sk,
                Err(_) => {
                    state.auth.note_failed_online_attempt(&username, peer.ip());
                    send_login_disconnect(client, "Encryption verification failed.").await?;
                    return Ok(());
                }
            };
            let expected_sig = sk.compute_integrity_digest();
            if !ct_eq(&expected_sig, client_sig) {
                state.auth.note_failed_online_attempt(&username, peer.ip());
                send_login_disconnect(client, "Encryption verification failed.").await?;
                return Ok(());
            }

            let hash = sk.compute_auth_digest();
            let ip_str = peer.ip().to_string();
            let ip_arg = if prevent_proxy {
                Some(ip_str.as_str())
            } else {
                None
            };
            let verified =
                match verify_has_joined(&state.http, &session_url, &username, &hash, ip_arg).await {
                    Ok(p) => p,
                    Err(e) => {
                        state.auth.note_failed_online_attempt(&username, peer.ip());
                        send_login_disconnect(client, &format!("Authentication failed: {e}"))
                            .await?;
                        return Ok(());
                    }
                };

            // Explicit ApplyOptions(FLAG_ENCRYPTION) -> await OptionsApplied -> activate split cipher
            let apply_id = maps
                .login_s2c(client_ver, LoginClientbound::ApplyOptions)
                .unwrap_or(6);
            client
                .write_packet(
                    apply_id,
                    &[mc_protocol::packets::login::connection_options::FLAG_ENCRYPTION],
                )
                .await?;
            let applied_id = maps
                .login_c2s(client_ver, LoginServerbound::OptionsApplied)
                .unwrap_or(5);
            let Some(ack_opt) = client.read_packet().await? else {
                return Ok(());
            };
            if ack_opt.id != applied_id {
                bail!("expected Login OptionsApplied (id {applied_id}), got {}", ack_opt.id);
            }
            client.enable_encryption_cipher(sk.build_server_cipher(&expected_sig));
            verified
        } else {
            // Legacy <= 26.3 Login Encryption: RSA-1024 + SHA-1 server hash
            let mut verify_token = [0u8; 4];
            rand::rng().fill_bytes(&mut verify_token);
            let pub_der = state.keypair.public_key_der();

            let enc_req_id = maps
                .login_s2c(client_ver, LoginClientbound::Hello)
                .unwrap_or(1);
            let mut req = Vec::with_capacity(pub_der.len() + 24);
            mc_protocol::write_utf8(&mut req, "", 20); // empty server id
            VarInt(pub_der.len() as i32).encode(&mut req);
            req.extend_from_slice(pub_der);
            VarInt(verify_token.len() as i32).encode(&mut req);
            req.extend_from_slice(&verify_token);
            if client_ver >= ProtocolVersion::V1_20_5 {
                true.encode(&mut req); // should_authenticate (added in 1.20.5)
            }
            client.write_packet(enc_req_id, &req).await?;

            // Read EncryptionResponse (`Key` serverbound)
            let Some(key_pkt) = client.read_packet().await? else {
                state.auth.note_failed_online_attempt(&username, peer.ip());
                return Ok(());
            };
            if Some(key_pkt.id) != maps.login_c2s(client_ver, LoginServerbound::Key) {
                state.auth.note_failed_online_attempt(&username, peer.ip());
                bail!("expected Login Key response");
            }
            let mut kr = key_pkt.body.as_ref();
            let enc_secret_len = VarInt::decode(&mut kr)?.0.max(0) as usize;
            let enc_secret = mc_protocol::take(&mut kr, enc_secret_len)?;
            let enc_token_len = VarInt::decode(&mut kr)?.0.max(0) as usize;
            let enc_token = mc_protocol::take(&mut kr, enc_token_len)?;

            let (Ok(shared_secret), Ok(dec_token)) = (
                state.keypair.decrypt_pkcs1v15(enc_secret),
                state.keypair.decrypt_pkcs1v15(enc_token),
            ) else {
                state.auth.note_failed_online_attempt(&username, peer.ip());
                send_login_disconnect(client, "Encryption verification failed.").await?;
                return Ok(());
            };
            if dec_token != verify_token || shared_secret.len() != 16 {
                state.auth.note_failed_online_attempt(&username, peer.ip());
                send_login_disconnect(client, "Encryption verification failed.").await?;
                return Ok(());
            }
            let secret_arr: [u8; 16] = shared_secret.as_slice().try_into().unwrap();
            client.enable_encryption(&secret_arr);

            let hash = minecraft_server_hash("", &secret_arr, pub_der);
            let ip_str = peer.ip().to_string();
            let ip_arg = if prevent_proxy {
                Some(ip_str.as_str())
            } else {
                None
            };
            match verify_has_joined(&state.http, &session_url, &username, &hash, ip_arg).await {
                Ok(p) => p,
                Err(e) => {
                    state.auth.note_failed_online_attempt(&username, peer.ip());
                    send_login_disconnect(client, &format!("Authentication failed: {e}")).await?;
                    return Ok(());
                }
            }
        };
        uuid = verified.uuid;
        username = verified.name;
        properties = verified.properties;
        if auth_mode == AuthMode::Hybrid {
            state
                .metrics
                .auth_premium_logins
                .fetch_add(1, Ordering::Relaxed);
            match state
                .auth
                .complete_premium_login(
                    &username,
                    verified.uuid,
                    peer.ip(),
                    pending_rename_from.as_deref(),
                )
                .await
            {
                Ok(acc) => {
                    uuid = acc.uuid;
                }
                Err(e) => {
                    tracing::error!(player = %username, err = %e, "failed to persist premium login (fail-closed)");
                    send_login_disconnect(
                        client,
                        "Error temporal al completar el inicio de sesión premium. Intenta de nuevo.",
                    )
                    .await?;
                    return Ok(());
                }
            }
        }
    }

    // 3b. Enforce AdvancedBan + LibertyBans (`beichen-bans`) Login Ban / IP-Ban / CIDR-Ban / Ban-Evasion gate!
    match state.bans.check_login_ban(&username, uuid, peer.ip()).await {
        BanCheckResult::Allowed => {
            // Optional alt ban-evasion check (`bans.ban-evasion-block`)
            if state.bans.enabled()
                && state.bans.config().ban_evasion_block
                && state.auth.is_ready()
                && !state.bans.is_exempt_name(&username)
            {
                let alts = match state
                    .auth
                    .store()
                    .list_accounts_by_ip(&peer.ip().to_string())
                    .await
                {
                    Ok(alts) => alts,
                    Err(e) => {
                        tracing::error!(
                            player = %username,
                            ip = %peer.ip(),
                            err = %e,
                            "ban-evasion alt lookup failed (fail-closed lockdown)"
                        );
                        state
                            .metrics
                            .bans_login_blocked
                            .fetch_add(1, Ordering::Relaxed);
                        let screen = state.brand_text(
                            "北辰 — Error de seguridad / Security Check Unavailable\n\nNo se pudo verificar el estado de sanciones. Intenta de nuevo en unos instantes.",
                        );
                        send_login_disconnect(client, &screen).await?;
                        return Ok(());
                    }
                };
                for alt in alts {
                    if alt.eq_ignore_ascii_case(&username) {
                        continue;
                    }
                    let alt_uuid = state
                        .auth
                        .store()
                        .get_by_name(&alt)
                        .await
                        .ok()
                        .flatten()
                        .map(|a| a.uuid);
                    if let Some(ban) = state.bans.check_account_banned(&alt, alt_uuid).await {
                        state
                            .metrics
                            .bans_login_blocked
                            .fetch_add(1, Ordering::Relaxed);
                        state.notify_staff_formatted(
                            &[
                                "beichen.auth.accounts",
                                "authme.admin.accounts",
                                "libertybans.alts.view",
                                "ab.check",
                            ],
                            &format!(
                                "&c[北辰] &7Evasión de ban bloqueada: &f{username} &7comparte IP con cuenta baneada &c{alt} &7(#{})",
                                ban.id
                            ),
                        );
                        let screen = state.brand_text(&format!(
                            "北辰 — Evasión de sanción / Ban Evasion\n\nCuenta relacionada baneada / Linked banned account: {alt}\nRazón / Reason: {}\nID: #{}",
                            ban.reason, ban.id
                        ));
                        send_login_disconnect(client, &screen).await?;
                        return Ok(());
                    }
                }
            }
        }
        BanCheckResult::Banned(p) => {
            state
                .metrics
                .bans_login_blocked
                .fetch_add(1, Ordering::Relaxed);
            let screen = state.brand_text(&state.bans.format_ban_screen(&p, now_millis()));
            send_login_disconnect(client, &screen).await?;
            return Ok(());
        }
        BanCheckResult::Lockdown(msg) => {
            state
                .metrics
                .bans_login_blocked
                .fetch_add(1, Ordering::Relaxed);
            send_login_disconnect(client, &msg).await?;
            return Ok(());
        }
    }

    // 4. Resolve SkinsRestorer-style signed skin textures for forwarding
    properties = state
        .skins
        .resolve_properties(&username, Some(uuid), properties)
        .await;

    // 5. Stage / enable client-side compression if configured.
    // On 26.4+, `SetupCompression` only stages the threshold; compression activates
    // ONLY after `LoginFinished(FLAG_COMPRESSION)` is acknowledged by `LoginAcknowledged`.
    if comp_thresh >= 0 {
        let comp_id = if client_ver >= ProtocolVersion::V26_4 {
            maps.login_s2c(client_ver, LoginClientbound::SetupCompression)
                .unwrap_or(3)
        } else {
            maps.login_s2c(client_ver, LoginClientbound::LoginCompression)
                .unwrap_or(3)
        };
        let mut cb = Vec::with_capacity(5);
        VarInt(comp_thresh).encode(&mut cb);
        client.write_packet(comp_id, &cb).await?;
        if client_ver < ProtocolVersion::V26_4 {
            client.set_compression(Some(comp_thresh as usize));
        }
    }

    // 6. Send `LoginFinished` to client (26.2+: +session_id; 26.4+: +options byte!)
    {
        let fin_id = maps
            .login_s2c(client_ver, LoginClientbound::LoginFinished)
            .unwrap_or(2);
        let mut fb = Vec::with_capacity(128);
        uuid.encode(&mut fb);
        mc_protocol::write_utf8(&mut fb, &username, 16);
        VarInt(properties.len() as i32).encode(&mut fb);
        for p in &properties {
            mc_protocol::write_utf8(&mut fb, &p.name, 32767);
            mc_protocol::write_utf8(&mut fb, &p.value, 32767);
            match &p.signature {
                Some(s) => {
                    true.encode(&mut fb);
                    mc_protocol::write_utf8(&mut fb, s, 32767);
                }
                None => false.encode(&mut fb),
            }
        }
        if matches!(
            client_ver,
            ProtocolVersion::V1_20_5 | ProtocolVersion::V1_21
        ) {
            false.encode(&mut fb); // strict_error_handling (1.20.5..=1.21.1 only)
        }
        if client_ver >= ProtocolVersion::V26_2 {
            Uuid::new_v4().encode(&mut fb);
        }
        if client_ver >= ProtocolVersion::V26_4 {
            let opts = if comp_thresh >= 0 {
                mc_protocol::packets::login::connection_options::FLAG_COMPRESSION
            } else {
                0
            };
            fb.push(opts);
        }
        client.write_packet(fin_id, &fb).await?;
    }

    // 7. Await `LoginAcknowledged` -> client is now in Configuration phase (1.20.2+ only;
    //    1.20.1 / proto 763 transitions directly from LoginFinished to Play!).
    if client_ver.has_configuration_phase() {
        let ack_id = maps
            .login_c2s(client_ver, LoginServerbound::LoginAcknowledged)
            .unwrap_or(3);
        let ack_deadline = Instant::now() + Duration::from_secs(15);
        let mut ack_ignored = 0usize;
        loop {
            let rem = ack_deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                bail!("timeout waiting for LoginAcknowledged");
            }
            let pkt_opt = match tokio::time::timeout(rem, client.read_packet()).await {
                Ok(res) => res?,
                Err(_) => bail!("timeout waiting for LoginAcknowledged"),
            };
            let Some(pkt) = pkt_opt else {
                return Ok(());
            };
            if pkt.id == ack_id {
                break;
            }
            ack_ignored += 1;
            if ack_ignored > 16 {
                bail!("too many non-LoginAcknowledged packets before Configuration");
            }
        }
    }
    if client_ver >= ProtocolVersion::V26_4 && comp_thresh >= 0 {
        client.set_compression(Some(comp_thresh as usize));
    }

    state
        .metrics
        .logins_succeeded
        .fetch_add(1, Ordering::Relaxed);
    if state.config.read().advanced.log_player_connections {
        tracing::info!(
            player = %username,
            uuid = %uuid,
            peer = %peer,
            version = %client_ver,
            online = use_online,
            transfer = next_state == 3,
            "player authenticated at proxy"
        );
    }

    // Cache client's `minecraft:brand` CustomPayload across Limbo & server switches so backends
    // always observe the client brand even when Limbo consumes the initial Configuration phase.
    let mut cached_client_brand: Option<Vec<u8>> = None;

    // 7b. Optional Sonar-style in-process Limbo bot verification challenge (`antibot.verify-bot-challenge`)!
    if state.firewall.needs_bot_verification(peer.ip()) {
        match run_bot_verify_limbo(
            &state,
            client,
            client_ver,
            peer.ip(),
            &mut cached_client_brand,
        )
        .await
        {
            Ok(true) => {
                tracing::debug!(player = %username, ip = %peer.ip(), "passed Limbo anti-bot verification");
            }
            Ok(false) | Err(_) => {
                let _ = send_play_disconnect(
                    client,
                    client_ver,
                    "Verificación anti-bot fallida. Vuelve a conectar. (Anti-bot verification failed.)",
                )
                .await;
                return Ok(());
            }
        }
    }

    // 8. Optional Auth Limbo for unauthenticated players, TOTP verification on session resume /
    //    mandatory 2FA accounts, or mandatory staff 2FA enrollment!
    let require_totp = auth_mode != AuthMode::Disabled
        && requires_mandatory_totp(&state, uuid, &username, use_online);
    let mut limbo_mode = AuthLimboMode::FullAuth;
    if !needs_auth_limbo
        && auth_mode != AuthMode::Disabled
        && (require_totp || was_offline_session_resume)
    {
        match state.auth.store().get_by_name(&username).await {
            Ok(Some(acc)) => {
                if acc.has_totp() && (was_offline_session_resume || require_totp) {
                    needs_auth_limbo = true;
                    limbo_mode = AuthLimboMode::TotpVerifyOnly(acc);
                } else if require_totp && !acc.has_totp() {
                    needs_auth_limbo = true;
                    limbo_mode = AuthLimboMode::TotpEnrollOnly(acc);
                }
            }
            Ok(None) if require_totp => {
                let _ = send_play_disconnect(
                    client,
                    client_ver,
                    "2FA obligatorio para esta cuenta, pero no existe un registro de autenticación asociado.",
                )
                .await;
                return Ok(());
            }
            Err(_) if require_totp => {
                let _ = send_play_disconnect(
                    client,
                    client_ver,
                    "No se pudo verificar el estado de 2FA obligatorio. Intenta de nuevo más tarde.",
                )
                .await;
                return Ok(());
            }
            _ => {}
        }
    }

    if needs_auth_limbo {
        let pre_limbo_uuid = uuid;
        match run_auth_limbo(
            &state,
            client,
            client_ver,
            &username,
            peer.ip(),
            require_totp,
            limbo_mode,
            None,
            &mut cached_client_brand,
        )
        .await?
        {
            AuthLimboResult::Authenticated(rec) => {
                uuid = rec.uuid;
                username = rec.nickname;
                // Re-check ban if Limbo resolved a different DB UUID
                if uuid != pre_limbo_uuid {
                    match state.bans.check_login_ban(&username, uuid, peer.ip()).await {
                        BanCheckResult::Allowed => {}
                        BanCheckResult::Banned(p) => {
                            state
                                .metrics
                                .bans_login_blocked
                                .fetch_add(1, Ordering::Relaxed);
                            let screen = state
                                .brand_text(&state.bans.format_ban_screen(&p, now_millis()));
                            send_config_disconnect(client, client_ver, &screen).await?;
                            return Ok(());
                        }
                        BanCheckResult::Lockdown(msg) => {
                            state
                                .metrics
                                .bans_login_blocked
                                .fetch_add(1, Ordering::Relaxed);
                            send_config_disconnect(client, client_ver, &msg).await?;
                            return Ok(());
                        }
                    }
                }
            }
            AuthLimboResult::ForceLoggedIn => {}
            AuthLimboResult::Disconnected(reason) => {
                tracing::warn!(
                    player = %username,
                    version = %client_ver,
                    reason = %reason,
                    "Auth Limbo ended with disconnect"
                );
                send_play_disconnect(client, client_ver, &reason).await?;
                return Ok(());
            }
        }
    }

    // 8b. Upsert LuckPerms `luckperms_players` so usernames stay fresh in shared DB!
    state.perms.record_player_join(uuid, &username).await;

    // 9. Register player in proxy registry and enter backend routing / switching loop!
    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<PlayerControl>();
    let initial_routes = state.config.read().route_for_host(&host);
    if initial_routes.is_empty() {
        send_config_disconnect(client, client_ver, "No backend servers configured.").await?;
        return Ok(());
    }

    let session_id = state.alloc_session_id();
    let allow_kick_existing =
        kick_existing && (auth_mode == AuthMode::Disabled || !force_single_session);
    let replaced_existing = match state.claim_player_slot(
        ConnectedPlayerInfo {
            session_id,
            uuid,
            username: username.clone(),
            protocol: client_ver,
            peer,
            current_server: initial_routes[0].clone(),
            control_tx: ctrl_tx,
        },
        allow_kick_existing,
    ) {
        Ok(old) => old,
        Err(msg) => {
            send_config_disconnect(client, client_ver, msg).await?;
            return Ok(());
        }
    };
    if let Some(old) = replaced_existing {
        let _ = old
            .control_tx
            .send(PlayerControl::Kick("Logged in from another location.".into()));
    }

    // 9b. AuthMe `displayOtherAccounts`: notify online staff asynchronously if this IP has alts!
    if auth_mode != AuthMode::Disabled {
        let st_alt = Arc::clone(&state);
        let user_alt = username.clone();
        let ip_alt = peer.ip();
        tokio::spawn(async move {
            if let Some(accounts) = st_alt.auth.check_alt_accounts(ip_alt).await {
                let total = accounts.len();
                let list_str = if total > 12 {
                    format!("{} (+{} más)", accounts[..12].join(", "), total - 12)
                } else {
                    accounts.join(", ")
                };
                tracing::info!(
                    player = %user_alt,
                    ip = %ip_alt,
                    count = total,
                    accounts = %list_str,
                    "alt accounts detected on IP (displayOtherAccounts)"
                );
                let notice = format!(
                    "&e[北辰] &7Alts de &f{user_alt} &7({total}): &f{list_str}"
                );
                st_alt.notify_staff_formatted(
                    &[
                        "beichen.auth.accounts",
                        "authme.admin.accounts",
                        "authme.admin",
                        "libertybans.alts.view",
                        "ab.check",
                    ],
                    &notice,
                );
            }
        });
    }

    let result = run_backend_loop(
        &state,
        client,
        client_ver,
        &host,
        peer,
        uuid,
        &username,
        use_online,
        properties,
        initial_routes,
        &mut ctrl_rx,
        &mut cached_client_brand,
    )
    .await;

    state.unregister_player_session(&username, session_id);
    state.auth.on_player_disconnect(&username, peer.ip()).await;
    result
}

/// Returns true when a backend disconnect/EOF looks like a silent client drop (the client
/// stopped sending packets for >= 12s, or the backend explicitly disconnected the player
/// due to a keepalive/read timeout). Avoids triggering spurious failover + 15s
/// `ConfigurationAcknowledged` waits on half-open dead client sockets.
pub(crate) fn is_client_timeout_disconnect(reason: &str, client_idle: Duration) -> bool {
    const SILENT_CLIENT_THRESHOLD: Duration = Duration::from_secs(12);
    if client_idle >= SILENT_CLIENT_THRESHOLD {
        return true;
    }
    let lower = reason.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("disconnect.timeout")
        || lower.contains("keepalive")
}

/// Per-session Restart-Limbo policy pushed by a backend plugin (e.g. UHC WASM via
/// `beichen:restart_limbo` `ARM|<title>`), so even an abrupt crash / SIGKILL catches the player
/// straight into the Restart-Limbo world with the backend's exact title!
#[derive(Debug, Clone)]
struct ArmedRestartLimbo {
    server: String,
    title: String,
}

enum PlayLoopExit {
    ClientDisconnected,
    ClientTimedOut {
        server: String,
        reason: String,
        idle_secs: u64,
    },
    SwitchTo(String),
    RefreshSkin(Vec<ProfileProperty>),
    LogoutToLimbo,
    /// Backend plugin explicitly requested an immediate transition into Restart-Limbo
    /// (e.g. UHC WASM `on_disable()` sending `ENTER|Reiniciando servidor UHC...`).
    EnterRestartLimbo {
        server: String,
        addr: String,
        title: String,
    },
    BackendDropped {
        server: String,
        addr: String,
        reason: String,
    },
    Kicked(String),
}

enum ConfigBridgeOutcome {
    Completed,
    /// Backend closed or sent a restart disconnect BEFORE `FinishConfiguration` reached client
    /// (client is still cleanly in Configuration phase).
    BackendDroppedInConfig(String),
    /// Backend closed right AFTER `FinishConfiguration` was forwarded and client acked it
    /// (client is now in Play phase and needs `StartConfiguration` before Limbo).
    BackendDroppedAfterFinish(String),
    /// Backend sent an explicit non-restart disconnect (ban/whitelist/etc.) during Configuration.
    KickedInConfig(String),
}

#[allow(clippy::too_many_arguments)]
async fn run_backend_loop(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    original_host: &str,
    peer: SocketAddr,
    uuid: Uuid,
    username: &str,
    is_premium: bool,
    mut properties: Vec<ProfileProperty>,
    mut candidate_servers: Vec<String>,
    ctrl_rx: &mut mpsc::UnboundedReceiver<PlayerControl>,
    cached_client_brand: &mut Option<Vec<u8>>,
) -> Result<()> {
    // Track whether the current backend pushed any resource packs so we can cleanly pop them
    // before transitioning to Configuration on live backend switches.
    let mut active_resource_packs = false;
    // Ensure AuthMe-style `welcome-messages` fire once per proxy session (not on every `/server` switch).
    let mut welcome_sent = false;
    // Per-session Restart-Limbo arming pushed by UHC WASM (`beichen:restart_limbo` `ARM|<title>`).
    let mut armed_restart: Option<ArmedRestartLimbo> = None;
    // Preserved Restart-Limbo deadline across failed reconnect retries (cleared once back in Play!).
    let mut active_limbo_deadline: Option<Instant> = None;

    // On entry to this loop, `client` is guaranteed to be in **Configuration** phase!
    loop {
        // Connect to the first reachable server in `candidate_servers`
        let mut connected: Option<BackendConnection> = None;
        let mut last_err = String::new();
        let mut last_retriable_target: Option<(String, String)> = None;
        for srv_name in &candidate_servers {
            let addr_opt = state.config.read().servers.backends.get(srv_name).cloned();
            let Some(addr) = addr_opt else {
                last_err = format!("unknown server `{srv_name}`");
                continue;
            };
            match connect_backend(
                state,
                client,
                client_ver,
                srv_name,
                &addr,
                original_host,
                peer.ip(),
                uuid,
                username,
                &properties,
            )
            .await
            {
                Ok(b) => {
                    connected = Some(b);
                    break;
                }
                Err(e) => {
                    let err_str = e.to_string();
                    tracing::warn!(player = %username, server = %srv_name, err = %err_str, "backend connect failed");
                    if is_retriable_connect_error(&err_str) && last_retriable_target.is_none() {
                        last_retriable_target = Some((srv_name.clone(), addr));
                    }
                    last_err = err_str;
                }
            }
        }

        let Some(mut backend) = connected else {
            // Never boot players to the multiplayer menu if they are retrying from Restart-Limbo
            // OR connecting fresh to a Restart-Limbo server (like UHC) while it is mid-restart!
            let catch_in_limbo = if let Some((ref srv, ref addr)) = last_retriable_target {
                let cfg = state.config.read();
                let limbo_on = cfg.limbo.enabled && cfg.limbo.reconnect_on_backend_drop;
                let was_armed = armed_restart
                    .as_ref()
                    .is_some_and(|a| a.server.eq_ignore_ascii_case(srv));
                let is_retrying = active_limbo_deadline.is_some();
                let catch_initial =
                    cfg.limbo.reconnect_on_initial_offline && cfg.limbo.is_restart_server(srv);
                if limbo_on && (is_retrying || was_armed || catch_initial) {
                    let max_wait = cfg.limbo.reconnect_max_wait_secs.max(10);
                    let deadline = *active_limbo_deadline
                        .get_or_insert_with(|| Instant::now() + Duration::from_secs(max_wait));
                    (Instant::now() < deadline).then(|| (srv.clone(), addr.clone(), deadline))
                } else {
                    None
                }
            } else {
                None
            };

            if let Some((srv, addr, deadline)) = catch_in_limbo {
                let title_override = armed_restart
                    .as_ref()
                    .filter(|a| a.server.eq_ignore_ascii_case(&srv))
                    .map(|a| a.title.clone());
                state.invalidate_backend_proto(&srv);
                match run_reconnect_limbo(
                    state,
                    client,
                    client_ver,
                    uuid,
                    username,
                    &srv,
                    &addr,
                    &last_err,
                    true, // client is already in Configuration phase!
                    title_override.as_deref(),
                    deadline,
                    ctrl_rx,
                    cached_client_brand,
                )
                .await?
                {
                    ReconnectLimboResult::BackendReady(s)
                    | ReconnectLimboResult::SwitchRequested(s) => {
                        candidate_servers = vec![s];
                        continue;
                    }
                    ReconnectLimboResult::Kicked(reason) => {
                        let branded = state.brand_text(&reason);
                        let _ = send_play_disconnect(client, client_ver, &branded).await;
                        return Ok(());
                    }
                    ReconnectLimboResult::TimedOut => {
                        let msg = state.brand_text(&format!(
                            "[北辰] El servidor `{srv}` tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
                        ));
                        let _ = send_play_disconnect(client, client_ver, &msg).await;
                        return Ok(());
                    }
                    ReconnectLimboResult::Disconnected => return Ok(()),
                }
            }

            send_config_disconnect(
                client,
                client_ver,
                &format!("Could not connect to any backend server: {last_err}"),
            )
            .await?;
            return Ok(());
        };

        state.update_player_server(username, &backend.server_name);
        let mut via = ViaSession::new(client_ver, backend.protocol);

        tracing::info!(
            player = %username,
            server = %backend.server_name,
            client_proto = client_ver.protocol(),
            backend_proto = backend.protocol.protocol(),
            passthrough = via.is_passthrough(),
            "bridging client -> backend"
        );

        // --- CONFIGURATION PHASE BRIDGE ---
        let cfg_outcome = bridge_configuration(
            state,
            client,
            &mut backend.conn,
            &mut via,
            &mut active_resource_packs,
            cached_client_brand,
        )
        .await?;

        match cfg_outcome {
            ConfigBridgeOutcome::Completed => {
                // Player reached Play cleanly -> clear any prior Restart-Limbo deadline!
                active_limbo_deadline = None;
            }
            ConfigBridgeOutcome::KickedInConfig(reason) => {
                let branded = state.brand_text(&reason);
                let _ = send_config_disconnect(client, client_ver, &branded).await;
                return Ok(());
            }
            ConfigBridgeOutcome::BackendDroppedInConfig(ref reason)
            | ConfigBridgeOutcome::BackendDroppedAfterFinish(ref reason) => {
                let already_in_config = matches!(
                    cfg_outcome,
                    ConfigBridgeOutcome::BackendDroppedInConfig(_)
                );
                let reason = reason.clone();
                let (limbo_on, max_wait) = {
                    let cfg = state.config.read();
                    (
                        cfg.limbo.enabled && cfg.limbo.reconnect_on_backend_drop,
                        cfg.limbo.reconnect_max_wait_secs.max(10),
                    )
                };
                if limbo_on {
                    let srv = backend.server_name.clone();
                    let addr = backend.addr.clone();
                    state.invalidate_backend_proto(&srv);
                    let deadline = *active_limbo_deadline
                        .get_or_insert_with(|| Instant::now() + Duration::from_secs(max_wait));
                    let title_override = armed_restart
                        .as_ref()
                        .filter(|a| a.server.eq_ignore_ascii_case(&srv))
                        .map(|a| a.title.clone());
                    match run_reconnect_limbo(
                        state,
                        client,
                        client_ver,
                        uuid,
                        username,
                        &srv,
                        &addr,
                        &reason,
                        already_in_config,
                        title_override.as_deref(),
                        deadline,
                        ctrl_rx,
                        cached_client_brand,
                    )
                    .await?
                    {
                        ReconnectLimboResult::BackendReady(s)
                        | ReconnectLimboResult::SwitchRequested(s) => {
                            candidate_servers = vec![s];
                            continue;
                        }
                        ReconnectLimboResult::Kicked(k) => {
                            let branded = state.brand_text(&k);
                            let _ = send_play_disconnect(client, client_ver, &branded).await;
                            return Ok(());
                        }
                        ReconnectLimboResult::TimedOut => {
                            let msg = state.brand_text(&format!(
                                "[北辰] El servidor `{srv}` tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
                            ));
                            let _ = send_play_disconnect(client, client_ver, &msg).await;
                            return Ok(());
                        }
                        ReconnectLimboResult::Disconnected => return Ok(()),
                    }
                } else {
                    if already_in_config {
                        let _ = send_config_disconnect(
                            client,
                            client_ver,
                            &format!("Server `{}` disconnected: {reason}", backend.server_name),
                        )
                        .await;
                    } else {
                        let _ = send_play_disconnect(
                            client,
                            client_ver,
                            &format!("Server `{}` disconnected: {reason}", backend.server_name),
                        )
                        .await;
                    }
                    return Ok(());
                }
            }
        }

        // Reset stale armed state if we switched onto a different backend server.
        if armed_restart
            .as_ref()
            .is_some_and(|a| !a.server.eq_ignore_ascii_case(&backend.server_name))
        {
            armed_restart = None;
        }

        // --- PLAY PHASE FULL-DUPLEX BRIDGE ---
        let bridge_started = Instant::now();
        let exit = bridge_play(
            state,
            client,
            backend.conn,
            &backend.server_name,
            &backend.addr,
            peer,
            uuid,
            username,
            &mut via,
            ctrl_rx,
            &mut active_resource_packs,
            &mut welcome_sent,
            &mut armed_restart,
        )
        .await?;

        match exit {
            PlayLoopExit::ClientDisconnected => {
                if state.config.read().advanced.log_player_connections {
                    tracing::info!(
                        player = %username,
                        server = %backend.server_name,
                        version = %client_ver,
                        elapsed_secs = bridge_started.elapsed().as_secs(),
                        "player disconnected from backend"
                    );
                }
                return Ok(());
            }
            PlayLoopExit::ClientTimedOut {
                server,
                reason,
                idle_secs,
            } => {
                tracing::info!(
                    player = %username,
                    server = %server,
                    version = %client_ver,
                    elapsed_secs = bridge_started.elapsed().as_secs(),
                    idle_secs,
                    backend_reason = %reason,
                    "player timed out (skipping backend failover)"
                );
                if reason != "EOF" {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        send_play_disconnect(client, client_ver, &reason),
                    )
                    .await;
                }
                return Ok(());
            }
            PlayLoopExit::Kicked(reason) => {
                tracing::info!(
                    player = %username,
                    server = %backend.server_name,
                    version = %client_ver,
                    elapsed_secs = bridge_started.elapsed().as_secs(),
                    reason = %reason,
                    "player kicked"
                );
                let branded = state.brand_text(&reason);
                let _ = send_play_disconnect(client, client_ver, &branded).await;
                return Ok(());
            }
            PlayLoopExit::SwitchTo(target) => {
                state
                    .metrics
                    .server_switches
                    .fetch_add(1, Ordering::Relaxed);
                armed_restart = None;
                active_limbo_deadline = None;
                clear_resource_packs_if_needed(client, client_ver, &mut active_resource_packs)
                    .await?;
                transition_play_to_config(client, client_ver).await?;
                candidate_servers = vec![target];
            }
            PlayLoopExit::RefreshSkin(new_props) => {
                properties = new_props;
                state
                    .metrics
                    .server_switches
                    .fetch_add(1, Ordering::Relaxed);
                clear_resource_packs_if_needed(client, client_ver, &mut active_resource_packs)
                    .await?;
                transition_play_to_config(client, client_ver).await?;
                // Brief pause so the backend finishes tearing down the previous socket for the same UUID
                tokio::time::sleep(Duration::from_millis(50)).await;
                candidate_servers = vec![backend.server_name.clone()];
            }
            PlayLoopExit::LogoutToLimbo => {
                let target_after = backend.server_name.clone();
                clear_resource_packs_if_needed(client, client_ver, &mut active_resource_packs)
                    .await?;
                transition_play_to_config(client, client_ver).await?;
                let require_totp = requires_mandatory_totp(state, uuid, username, is_premium);
                match run_auth_limbo(
                    state,
                    client,
                    client_ver,
                    username,
                    peer.ip(),
                    require_totp,
                    AuthLimboMode::FullAuth,
                    Some(ctrl_rx),
                    cached_client_brand,
                )
                .await?
                {
                    AuthLimboResult::Authenticated(_) | AuthLimboResult::ForceLoggedIn => {
                        candidate_servers = vec![target_after];
                    }
                    AuthLimboResult::Disconnected(reason) => {
                        let _ = send_play_disconnect(client, client_ver, &reason).await;
                        return Ok(());
                    }
                }
            }
            PlayLoopExit::EnterRestartLimbo {
                server,
                addr,
                title,
            } => {
                state.invalidate_backend_proto(&server);
                let (limbo_on, max_wait) = {
                    let cfg = state.config.read();
                    (cfg.limbo.enabled, cfg.limbo.reconnect_max_wait_secs.max(10))
                };
                if limbo_on {
                    let deadline = *active_limbo_deadline
                        .get_or_insert_with(|| Instant::now() + Duration::from_secs(max_wait));
                    clear_resource_packs_if_needed(client, client_ver, &mut active_resource_packs)
                        .await?;
                    match run_reconnect_limbo(
                        state,
                        client,
                        client_ver,
                        uuid,
                        username,
                        &server,
                        &addr,
                        "restart_limbo",
                        false,
                        Some(&title),
                        deadline,
                        ctrl_rx,
                        cached_client_brand,
                    )
                    .await?
                    {
                        ReconnectLimboResult::BackendReady(srv)
                        | ReconnectLimboResult::SwitchRequested(srv) => {
                            candidate_servers = vec![srv];
                            continue;
                        }
                        ReconnectLimboResult::Kicked(k) => {
                            let branded = state.brand_text(&k);
                            let _ = send_play_disconnect(client, client_ver, &branded).await;
                            return Ok(());
                        }
                        ReconnectLimboResult::TimedOut => {
                            let msg = state.brand_text(&format!(
                                "[北辰] El servidor `{server}` tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
                            ));
                            let _ = send_play_disconnect(client, client_ver, &msg).await;
                            return Ok(());
                        }
                        ReconnectLimboResult::Disconnected => return Ok(()),
                    }
                } else {
                    let _ = send_play_disconnect(client, client_ver, &title).await;
                    return Ok(());
                }
            }
            PlayLoopExit::BackendDropped {
                server,
                addr,
                reason,
            } => {
                state.invalidate_backend_proto(&server);
                let (failover, use_limbo_reconnect, try_order, is_restart_srv, max_wait) = {
                    let cfg = state.config.read();
                    (
                        cfg.advanced.failover_on_unexpected_server_disconnect,
                        cfg.limbo.enabled && cfg.limbo.reconnect_on_backend_drop,
                        cfg.servers.try_order.clone(),
                        cfg.limbo.is_restart_server(&server),
                        cfg.limbo.reconnect_max_wait_secs.max(10),
                    )
                };

                let armed_for_srv = armed_restart
                    .as_ref()
                    .filter(|a| a.server.eq_ignore_ascii_case(&server))
                    .cloned();
                let prefer_restart_limbo = use_limbo_reconnect && (is_restart_srv || armed_for_srv.is_some());

                // For non-Restart-Limbo servers, try failover to another backend in `try` list first.
                // For UHC / Restart-Limbo servers, NEVER dump players onto Meetups/Lobby — catch them
                // in the Restart-Limbo world so they auto-rejoin their UHC match immediately!
                let mut switched_fallback = false;
                if failover && !prefer_restart_limbo {
                    let fallbacks: Vec<String> = try_order
                        .into_iter()
                        .filter(|s| !s.eq_ignore_ascii_case(&server))
                        .collect();
                    for fb in &fallbacks {
                        let fb_addr_opt = state.config.read().servers.backends.get(fb).cloned();
                        if let Some(fb_addr) = fb_addr_opt
                            && tokio::time::timeout(
                                Duration::from_millis(500),
                                TcpStream::connect(&fb_addr),
                            )
                            .await
                            .is_ok_and(|r| r.is_ok())
                        {
                            let _ = send_system_chat(
                                state,
                                client,
                                client_ver,
                                &format!("[北辰] `{server}` desconectado ({reason}). Moviéndote a `{fb}`..."),
                            )
                            .await;
                            clear_resource_packs_if_needed(
                                client,
                                client_ver,
                                &mut active_resource_packs,
                            )
                            .await?;
                            if let Err(e) = transition_play_to_config(client, client_ver).await {
                                tracing::info!(
                                    player = %username,
                                    server = %server,
                                    fallback = %fb,
                                    version = %client_ver,
                                    err = %e,
                                    "client disconnected during failover transition"
                                );
                                return Ok(());
                            }
                            candidate_servers = vec![fb.clone()];
                            switched_fallback = true;
                            break;
                        }
                    }
                }
                if switched_fallback {
                    continue;
                }

                // Zero-kick Restart-Limbo! Catch the player instead of kicking to multiplayer menu!
                if use_limbo_reconnect {
                    let deadline = *active_limbo_deadline
                        .get_or_insert_with(|| Instant::now() + Duration::from_secs(max_wait));
                    clear_resource_packs_if_needed(client, client_ver, &mut active_resource_packs)
                        .await?;
                    match run_reconnect_limbo(
                        state,
                        client,
                        client_ver,
                        uuid,
                        username,
                        &server,
                        &addr,
                        &reason,
                        false,
                        armed_for_srv.as_ref().map(|a| a.title.as_str()),
                        deadline,
                        ctrl_rx,
                        cached_client_brand,
                    )
                    .await?
                    {
                        ReconnectLimboResult::BackendReady(srv)
                        | ReconnectLimboResult::SwitchRequested(srv) => {
                            candidate_servers = vec![srv];
                            continue;
                        }
                        ReconnectLimboResult::Kicked(k) => {
                            let branded = state.brand_text(&k);
                            let _ = send_play_disconnect(client, client_ver, &branded).await;
                            return Ok(());
                        }
                        ReconnectLimboResult::TimedOut => {
                            let msg = state.brand_text(&format!(
                                "[北辰] El servidor `{server}` tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
                            ));
                            let _ = send_play_disconnect(client, client_ver, &msg).await;
                            return Ok(());
                        }
                        ReconnectLimboResult::Disconnected => return Ok(()),
                    }
                } else {
                    let _ = send_play_disconnect(
                        client,
                        client_ver,
                        &format!("Server `{server}` disconnected: {reason}"),
                    )
                    .await;
                    return Ok(());
                }
            }
        }
    }
}

/// Pop all server-pushed resource packs on the client before switching servers so packs never leak!
async fn clear_resource_packs_if_needed(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    active_resource_packs: &mut bool,
) -> Result<()> {
    if !*active_resource_packs {
        return Ok(());
    }
    let maps = ViaMappings::global();
    if let Some(pop_id) = maps.play_s2c(client_ver, PlayClientbound::ResourcePackPop) {
        // `Option<UUID>::None` (`[0u8]`) pops ALL active server resource packs cleanly!
        client.write_packet(pop_id, &[0u8]).await?;
    }
    *active_resource_packs = false;
    Ok(())
}

/// Bridge Configuration phase between `client` and `backend`, applying `beichen-via` translation
/// when `client_ver != backend_ver`, until both `ClientboundFinishConfiguration` and
/// `ServerboundFinishConfiguration` complete!
async fn bridge_configuration(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    backend: &mut McConn,
    via: &mut ViaSession,
    active_resource_packs: &mut bool,
    cached_client_brand: &mut Option<Vec<u8>>,
) -> Result<ConfigBridgeOutcome> {
    let maps = ViaMappings::global();
    let client_has_cfg = via.client_ver.has_configuration_phase();
    let backend_has_cfg = via.backend_ver.has_configuration_phase();

    // Case 1: Both client and backend are 1.20.1 (proto 763) — no Configuration phase at all!
    if !client_has_cfg && !backend_has_cfg {
        return Ok(ConfigBridgeOutcome::Completed);
    }

    let backend_fin_s2c = maps.config_s2c(via.backend_ver, ConfigClientbound::FinishConfiguration);
    let backend_disc_s2c = maps.config_s2c(via.backend_ver, ConfigClientbound::Disconnect);
    let backend_rp_push = maps.config_s2c(via.backend_ver, ConfigClientbound::ResourcePackPush);
    let backend_rp_pop = maps.config_s2c(via.backend_ver, ConfigClientbound::ResourcePackPop);
    let backend_transfer = maps.config_s2c(via.backend_ver, ConfigClientbound::Transfer);
    let client_fin_c2s = maps.config_c2s(via.client_ver, ConfigServerbound::FinishConfiguration);
    let client_cp_c2s = maps.config_c2s(via.client_ver, ConfigServerbound::CustomPayload);
    let backend_cp_c2s = maps.config_c2s(via.backend_ver, ConfigServerbound::CustomPayload);
    let passthrough = via.is_passthrough();
    let (accepts_transfers, tcp_info_channel) = {
        let cfg = state.config.read();
        (cfg.advanced.accepts_transfers, cfg.telemetry.tcp_info_channel.clone())
    };

    // Case 2: 1.20.1 (763) client <-> 1.20.2+ (764..=777) backend.
    // Absorb backend's Configuration phase virtually inside `via` (auto-answering SelectKnownPacks,
    // KeepAlive, Ping, and FinishConfiguration) while caching registries & deferred Play UpdateTags.
    if !client_has_cfg && backend_has_cfg {
        let mut brand_replayed = false;
        loop {
            let pkt = match backend.read_packet().await {
                Ok(Some(p)) => p,
                Ok(None) => {
                    return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(
                        "backend closed during virtual Configuration".to_owned(),
                    ));
                }
                Err(e) => {
                    return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(e.to_string()));
                }
            };
            if Some(pkt.id) == backend_disc_s2c {
                let reason = extract_disconnect_text(&pkt.body, via.backend_ver);
                if is_restart_disconnect_reason(&reason) {
                    return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(reason));
                }
                return Ok(ConfigBridgeOutcome::KickedInConfig(reason));
            }
            if Some(pkt.id) == backend_rp_push {
                *active_resource_packs = true;
            } else if Some(pkt.id) == backend_rp_pop && pkt.body.first() == Some(&0u8) {
                *active_resource_packs = false;
            } else if Some(pkt.id) == backend_transfer && !accepts_transfers {
                continue;
            }
            let is_finish = Some(pkt.id) == backend_fin_s2c;
            if is_finish
                && !brand_replayed
                && let Some(brand_body) = cached_client_brand.as_ref()
                && let Some(b_cp_id) = backend_cp_c2s
            {
                let _ = backend.write_packet(b_cp_id, brand_body).await;
                brand_replayed = true;
            }
            state
                .metrics
                .packets_translated
                .fetch_add(1, Ordering::Relaxed);
            let _ = via.translate_clientbound(Phase::Configuration, pkt.id, &pkt.body)?;
            let pending = via.drain_pending_backend_config_packets();
            if !pending.is_empty() {
                if let Err(e) = backend.write_packets_batch(&pending).await {
                    if is_finish {
                        return Ok(ConfigBridgeOutcome::BackendDroppedAfterFinish(e.to_string()));
                    }
                    return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(e.to_string()));
                }
            }
            if is_finish {
                return Ok(ConfigBridgeOutcome::Completed);
            }
        }
    }

    // Case 3: 1.20.2+ (764..=777) client <-> 1.20.1 (763) backend.
    // Backend is already in Play; run a synthetic Configuration phase on the client using its
    // canonical vanilla registries + tags + FinishConfiguration so the client transitions to Play
    // cleanly before Play `Login` (with embedded 1.20.1 RegistryCodec) arrives!
    if client_has_cfg && !backend_has_cfg {
        let mut batch = beichen_via::config_phase::build_missing_registries_before_finish(
            via.client_ver,
            &mut via.config,
        );
        if let Some(tags_pkt) = crate::limbo::cached_limbo_update_tags(via.client_ver) {
            batch.push(tags_pkt);
        }
        if let Some(fin_s2c) = maps.config_s2c(via.client_ver, ConfigClientbound::FinishConfiguration)
        {
            batch.push((fin_s2c, Vec::new()));
        }
        client.write_packets_batch(&batch).await?;

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                bail!(
                    "timeout waiting for synthetic FinishConfiguration ack ({})",
                    via.client_ver
                );
            }
            let pkt = match tokio::time::timeout(rem, client.read_packet()).await {
                Ok(Ok(Some(p))) => p,
                Ok(Ok(None)) => bail!("client closed during synthetic Configuration"),
                Ok(Err(e)) => return Err(e),
                Err(_) => bail!(
                    "timeout waiting for synthetic FinishConfiguration ack ({})",
                    via.client_ver
                ),
            };
            if Some(pkt.id) == client_cp_c2s {
                match inspect_c2s_custom_payload(&pkt.body, &tcp_info_channel) {
                    C2sCustomPayloadAction::DropSpoofedTcpInfo => {
                        state
                            .metrics
                            .spoofed_tcp_info_dropped
                            .fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    C2sCustomPayloadAction::Drop => continue,
                    C2sCustomPayloadAction::Allow => {}
                }
                if crate::limbo::is_minecraft_brand_payload(&pkt.body) {
                    *cached_client_brand = Some(pkt.body.to_vec());
                }
            }
            if Some(pkt.id) == client_fin_c2s {
                return Ok(ConfigBridgeOutcome::Completed);
            }
        }
    }

    // Case 4: Both client and backend support Configuration (764..=777 <-> 764..=777).
    let mut saw_s2c_finish = false;
    let mut saw_c2s_finish = false;
    let mut client_sent_brand = false;

    while !(saw_s2c_finish && saw_c2s_finish) {
        tokio::select! {
            b_res = backend.read_packet(), if !saw_s2c_finish => {
                let pkt = match b_res {
                    Ok(Some(p)) => p,
                    Ok(None) => {
                        return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(
                            "backend closed during Configuration".to_owned(),
                        ));
                    }
                    Err(e) => {
                        return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(e.to_string()));
                    }
                };
                if Some(pkt.id) == backend_disc_s2c {
                    let reason = extract_disconnect_text(&pkt.body, via.backend_ver);
                    if is_restart_disconnect_reason(&reason) {
                        return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(reason));
                    }
                    return Ok(ConfigBridgeOutcome::KickedInConfig(reason));
                }
                if Some(pkt.id) == backend_rp_push {
                    *active_resource_packs = true;
                } else if Some(pkt.id) == backend_rp_pop && pkt.body.first() == Some(&0u8) {
                    *active_resource_packs = false;
                } else if Some(pkt.id) == backend_transfer && !accepts_transfers {
                    tracing::debug!("dropped backend Config ClientboundTransfer (accepts-transfers = false)");
                    continue;
                }
                if Some(pkt.id) == backend_fin_s2c {
                    saw_s2c_finish = true;
                }
                if passthrough {
                    state.metrics.packets_passthrough.fetch_add(1, Ordering::Relaxed);
                    client.write_packet(pkt.id, &pkt.body).await?;
                } else {
                    state.metrics.packets_translated.fetch_add(1, Ordering::Relaxed);
                    let translated = via.translate_clientbound(Phase::Configuration, pkt.id, &pkt.body)?;
                    client.write_packets_batch(&translated).await?;
                    // Flush any synthetic C2S replies required by the backend (e.g. empty SelectKnownPacks
                    // when a 1.20.2..=1.20.4 client connects to a 1.20.5+ backend).
                    let pending = via.drain_pending_backend_config_packets();
                    if !pending.is_empty()
                        && let Err(e) = backend.write_packets_batch(&pending).await
                    {
                        return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(e.to_string()));
                    }
                }
            }
            c_res = client.read_packet(), if !saw_c2s_finish => {
                let Some(pkt) = c_res? else {
                    bail!("client closed during Configuration");
                };
                if Some(pkt.id) == client_cp_c2s {
                    match inspect_c2s_custom_payload(&pkt.body, &tcp_info_channel) {
                        C2sCustomPayloadAction::DropSpoofedTcpInfo => {
                            state
                                .metrics
                                .spoofed_tcp_info_dropped
                                .fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        C2sCustomPayloadAction::Drop => continue,
                        C2sCustomPayloadAction::Allow => {}
                    }
                    if crate::limbo::is_minecraft_brand_payload(&pkt.body) {
                        client_sent_brand = true;
                        *cached_client_brand = Some(pkt.body.to_vec());
                    }
                }
                if Some(pkt.id) == client_fin_c2s {
                    if !client_sent_brand
                        && let Some(brand_body) = cached_client_brand.as_ref()
                        && let Some(b_cp_id) = backend_cp_c2s
                    {
                        backend.write_packet(b_cp_id, brand_body).await?;
                        client_sent_brand = true;
                    }
                    saw_c2s_finish = true;
                }
                let write_res = if passthrough {
                    state.metrics.packets_passthrough.fetch_add(1, Ordering::Relaxed);
                    backend.write_packet(pkt.id, &pkt.body).await
                } else {
                    state.metrics.packets_translated.fetch_add(1, Ordering::Relaxed);
                    let translated = via.translate_serverbound(Phase::Configuration, pkt.id, &pkt.body)?;
                    backend.write_packets_batch(&translated).await
                };
                if let Err(e) = write_res {
                    if saw_c2s_finish {
                        return Ok(ConfigBridgeOutcome::BackendDroppedAfterFinish(e.to_string()));
                    }
                    return Ok(ConfigBridgeOutcome::BackendDroppedInConfig(e.to_string()));
                }
            }
        }
    }
    Ok(ConfigBridgeOutcome::Completed)
}

/// Full-duplex Play-phase bridge with:
/// - **Zero-copy fast path** when `via.is_passthrough()`
/// - **Full bidirectional 769..=777 translation** via `beichen-via`
/// - **AdvancedBan mute gate** on chat & `MuteCommands` (with namespace bypass stripping)
/// - **Per-player command & tab-complete rate limiting** (`command-rate-limit`, `tab-complete-rate-limit`)
/// - **Full Brigadier PlHide + proxy command announcing** on BOTH passthrough AND translated paths
/// - **Resource pack push/pop tracking** & **Transfer packet policy**
/// - **Proxy, Auth & Ban commands** + **Instant `/skin` refresh**
/// - **BungeeCord plugin messaging** (`bungeecord:main`)
/// - **Linux kernel `TCP_INFO` telemetry injection** (`beichen:tcp_info`) with anti-spoof stripping!
#[allow(clippy::too_many_arguments)]
async fn bridge_play(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    backend: McConn,
    server_name: &str,
    server_addr: &str,
    peer: SocketAddr,
    uuid: Uuid,
    username: &str,
    via: &mut ViaSession,
    ctrl_rx: &mut mpsc::UnboundedReceiver<PlayerControl>,
    active_resource_packs: &mut bool,
    welcome_sent: &mut bool,
    armed_restart: &mut Option<ArmedRestartLimbo>,
) -> Result<PlayLoopExit> {
    let maps = ViaMappings::global();
    let client_ver = via.client_ver;
    let backend_ver = via.backend_ver;
    let passthrough = via.is_passthrough();

    // Precompute packet IDs we intercept on each leg (O(1) integer checks!)
    let b_disconnect = maps.play_s2c(backend_ver, PlayClientbound::Disconnect);
    let b_custom_payload = maps.play_s2c(backend_ver, PlayClientbound::CustomPayload);
    let b_commands = maps.play_s2c(backend_ver, PlayClientbound::Commands);
    let c_commands = maps.play_s2c(client_ver, PlayClientbound::Commands);
    let b_login = maps.play_s2c(backend_ver, PlayClientbound::Login);
    let c_login = maps.play_s2c(client_ver, PlayClientbound::Login);
    let b_player_chat = maps.play_s2c(backend_ver, PlayClientbound::PlayerChat);
    let c_disguised_chat = maps.play_s2c(client_ver, PlayClientbound::DisguisedChat);
    let b_delete_chat = maps.play_s2c(backend_ver, PlayClientbound::DeleteChat);
    let b_transfer = maps.play_s2c(backend_ver, PlayClientbound::Transfer);
    let b_rp_push = maps.play_s2c(backend_ver, PlayClientbound::ResourcePackPush);
    let b_rp_pop = maps.play_s2c(backend_ver, PlayClientbound::ResourcePackPop);

    let c_chat = maps.play_c2s(client_ver, PlayServerbound::Chat);
    let c_chat_session = maps.play_c2s(client_ver, PlayServerbound::ChatSessionUpdate);
    let c_chat_ack = maps.play_c2s(client_ver, PlayServerbound::ChatAck);
    let c_cmd = maps.play_c2s(client_ver, PlayServerbound::ChatCommand);
    let c_signed_cmd = maps.play_c2s(client_ver, PlayServerbound::ChatCommandSigned);
    let c_tab_complete = maps.play_c2s(client_ver, PlayServerbound::CommandSuggestion);
    let c_custom_payload = maps.play_c2s(client_ver, PlayServerbound::CustomPayload);
    let b_c2s_custom_payload = maps.play_c2s(backend_ver, PlayServerbound::CustomPayload);
    let b_c2s_chat_ack = maps.play_c2s(backend_ver, PlayServerbound::ChatAck);
    let b_c2s_cmd = maps.play_c2s(backend_ver, PlayServerbound::ChatCommand);

    let (
        bungee_enabled,
        tcp_info_enabled,
        tcp_info_channel,
        tcp_info_interval_ms,
        fwd_secret,
        plhide_cfg,
        announce_cmds,
        accepts_transfers,
        cmd_rate_limit,
        tab_rate_limit,
        log_commands,
        strip_chat_signing,
    ) = {
        let cfg = state.config.read();
        (
            cfg.advanced.bungee_plugin_message_channel,
            cfg.telemetry.tcp_info_enabled,
            cfg.telemetry.tcp_info_channel.clone(),
            cfg.telemetry.tcp_info_interval_ms.max(50),
            cfg.forwarding_secret_bytes(),
            cfg.plhide.clone(),
            cfg.advanced.announce_proxy_commands,
            cfg.advanced.accepts_transfers,
            cfg.advanced.command_rate_limit,
            cfg.advanced.tab_complete_rate_limit,
            cfg.advanced.log_command_executions,
            cfg.advanced.strip_chat_signing,
        )
    };

    let mut cmd_limiter = SlidingRateLimiter::new(cmd_rate_limit);
    let mut tab_limiter = SlidingRateLimiter::new(tab_rate_limit);

    let client_raw_fd = client.raw_fd();
    let mut tcp_timer = tokio::time::interval(Duration::from_millis(tcp_info_interval_ms));
    tcp_timer.tick().await;
    let mut last_client_rx = Instant::now();

    let mut backend = backend;
    let mut seen_login = false;
    let mut deferred_pre_login_chat: Vec<PlayerControl> = Vec::new();
    let raw_passthrough = passthrough && client.compression_threshold() == backend.compression_threshold();

    let is_s2c_intercepted = |id: i32| -> bool {
        Some(id) == b_disconnect
            || Some(id) == b_rp_push
            || Some(id) == b_rp_pop
            || Some(id) == b_transfer
            || Some(id) == b_custom_payload
            || Some(id) == b_player_chat
            || Some(id) == b_delete_chat
            || Some(id) == b_login
            || Some(id) == b_commands
    };
    let is_c2s_intercepted = |id: i32| -> bool {
        Some(id) == c_custom_payload
            || Some(id) == c_chat_session
            || Some(id) == c_chat_ack
            || Some(id) == c_tab_complete
            || Some(id) == c_chat
            || Some(id) == c_cmd
            || Some(id) == c_signed_cmd
    };

    loop {
        let allow_s2c_read = !client.write_backpressured();
        let allow_c2s_read = !backend.write_backpressured();
        tokio::select! {
            // 1. External control signals (/send, /alert, /ban, /kick, /skin, ConnectOther, duplicate kick)
            Some(ctrl) = ctrl_rx.recv() => {
                match ctrl {
                    PlayerControl::SwitchServer(target) => {
                        let _ = client.flush_all_pending().await;
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::SwitchTo(target));
                    }
                    PlayerControl::SendSystemChat(msg) => {
                        if seen_login {
                            let _ = send_system_chat(state, client, client_ver, &msg).await;
                        } else if deferred_pre_login_chat.len() < 64 {
                            deferred_pre_login_chat.push(PlayerControl::SendSystemChat(msg));
                        }
                    }
                    PlayerControl::SendFormattedChat(msg) => {
                        if seen_login {
                            let _ = send_formatted_system_chat(client, client_ver, &msg).await;
                        } else if deferred_pre_login_chat.len() < 64 {
                            deferred_pre_login_chat.push(PlayerControl::SendFormattedChat(msg));
                        }
                    }
                    PlayerControl::SendRawJsonChat(raw_json) => {
                        if seen_login {
                            let _ = send_raw_json_system_chat(client, client_ver, &raw_json).await;
                        } else if deferred_pre_login_chat.len() < 64 {
                            deferred_pre_login_chat.push(PlayerControl::SendRawJsonChat(raw_json));
                        }
                    }
                    PlayerControl::Kick(reason) => {
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::Kicked(reason));
                    }
                    PlayerControl::LogoutToLimbo => {
                        let _ = client.flush_all_pending().await;
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::LogoutToLimbo);
                    }
                    PlayerControl::RefreshSkin(props) => {
                        let _ = client.flush_all_pending().await;
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::RefreshSkin(props));
                    }
                    PlayerControl::ForwardPluginMessage { channel, payload } => {
                        if let Some(cp_id) = b_c2s_custom_payload {
                            let mut msg = Vec::with_capacity(channel.len() + payload.len() + 8);
                            mc_protocol::write_utf8(&mut msg, &channel, 32767);
                            msg.extend_from_slice(&payload);
                            let _ = backend.write_packet(cp_id, &msg).await;
                        }
                    }
                }
            }

            // 2. Periodic Linux kernel TCP_INFO edge telemetry -> backend (`beichen:tcp_info`)
            _ = tcp_timer.tick(), if tcp_info_enabled && !fwd_secret.is_empty() => {
                if let (Some(cp_id), Some(sample)) = (b_c2s_custom_payload, sample_edge_tcp_info(client_raw_fd)) {
                    let signed = encode_tcp_info_payload(&sample, &fwd_secret);
                    let mut body = Vec::with_capacity(tcp_info_channel.len() + signed.len() + 8);
                    mc_protocol::write_utf8(&mut body, &tcp_info_channel, 32767);
                    body.extend_from_slice(&signed);
                    if backend.write_packet(cp_id, &body).await.is_ok() {
                        state.metrics.tcp_info_frames_sent.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }

            // 3. Backend -> Client packets + non-blocking C2S flush (full-duplex)
            b_res = backend.poll_io(allow_s2c_read) => {
                let first_frame = match b_res {
                    Ok(crate::framing::ConnIoEvent::Flushed) => continue,
                    Ok(crate::framing::ConnIoEvent::Frame(Some(f))) => f,
                    Ok(crate::framing::ConnIoEvent::Frame(None)) => {
                        let idle = last_client_rx.elapsed();
                        if is_client_timeout_disconnect("EOF", idle) {
                            return Ok(PlayLoopExit::ClientTimedOut {
                                server: server_name.to_owned(),
                                reason: "EOF".to_owned(),
                                idle_secs: idle.as_secs(),
                            });
                        }
                        let _ = client.flush_all_pending().await;
                        return Ok(PlayLoopExit::BackendDropped {
                            server: server_name.to_owned(),
                            addr: server_addr.to_owned(),
                            reason: "EOF".to_owned(),
                        });
                    }
                    Err(e) => {
                        let reason = e.to_string();
                        let idle = last_client_rx.elapsed();
                        if is_client_timeout_disconnect(&reason, idle) {
                            return Ok(PlayLoopExit::ClientTimedOut {
                                server: server_name.to_owned(),
                                reason,
                                idle_secs: idle.as_secs(),
                            });
                        }
                        let _ = client.flush_all_pending().await;
                        return Ok(PlayLoopExit::BackendDropped {
                            server: server_name.to_owned(),
                            addr: server_addr.to_owned(),
                            reason,
                        });
                    }
                };

                // Fast path: raw wire-frame forwarding without inflate/deflate when protocol & compression match.
                let mut pending_frame = Some(first_frame);
                if raw_passthrough {
                    let mut burst_count = 0u64;
                    while let Some(frame) = pending_frame.take() {
                        if !is_s2c_intercepted(frame.id) {
                            client.enqueue_raw_wire_frame(&frame.wire_frame);
                            burst_count += 1;
                            if burst_count < 32 && !client.write_backpressured() {
                                match backend.try_read_raw_frame() {
                                    Ok(Some(next_f)) => pending_frame = Some(next_f),
                                    Ok(None) => {}
                                    Err(e) => {
                                        if burst_count > 0 {
                                            state.metrics.packets_passthrough.fetch_add(burst_count, Ordering::Relaxed);
                                        }
                                        let reason = e.to_string();
                                        let idle = last_client_rx.elapsed();
                                        if is_client_timeout_disconnect(&reason, idle) {
                                            return Ok(PlayLoopExit::ClientTimedOut {
                                                server: server_name.to_owned(),
                                                reason,
                                                idle_secs: idle.as_secs(),
                                            });
                                        }
                                        let _ = client.flush_all_pending().await;
                                        return Ok(PlayLoopExit::BackendDropped {
                                            server: server_name.to_owned(),
                                            addr: server_addr.to_owned(),
                                            reason,
                                        });
                                    }
                                }
                            }
                        } else {
                            pending_frame = Some(frame);
                            break;
                        }
                    }
                    if burst_count > 0 {
                        state.metrics.packets_passthrough.fetch_add(burst_count, Ordering::Relaxed);
                    }
                }
                let Some(frame) = pending_frame else {
                    continue;
                };
                let pkt = frame.into_raw_packet()?;

                // Intercept backend Play Disconnect:
                // 1. Silent client / keepalive timeout -> ClientTimedOut (skip failover / Limbo)
                // 2. Shutdown / restart reason -> BackendDropped (enter Restart-Limbo)
                // 3. Explicit player kick (ban, whitelist, /kick, anticheat) -> pass through cleanly!
                if Some(pkt.id) == b_disconnect {
                    let reason = extract_disconnect_text(&pkt.body, backend_ver);
                    let idle = last_client_rx.elapsed();
                    if is_client_timeout_disconnect(&reason, idle) {
                        return Ok(PlayLoopExit::ClientTimedOut {
                            server: server_name.to_owned(),
                            reason,
                            idle_secs: idle.as_secs(),
                        });
                    }
                    if is_restart_disconnect_reason(&reason) {
                        let _ = client.flush_all_pending().await;
                        return Ok(PlayLoopExit::BackendDropped {
                            server: server_name.to_owned(),
                            addr: server_addr.to_owned(),
                            reason,
                        });
                    }
                    return Ok(PlayLoopExit::Kicked(reason));
                }

                // Track resource packs pushed/popped by backend so they don't leak across switches
                if Some(pkt.id) == b_rp_push {
                    *active_resource_packs = true;
                } else if Some(pkt.id) == b_rp_pop && pkt.body.first() == Some(&0u8) {
                    *active_resource_packs = false;
                }

                // Enforce `advanced.accepts-transfers` policy on Play ClientboundTransfer
                if Some(pkt.id) == b_transfer && !accepts_transfers {
                    tracing::debug!(player = %username, "dropped Play ClientboundTransfer (accepts-transfers = false)");
                    continue;
                }

                // Intercept proxy-internal plugin messages from backend (`beichen:restart_limbo` + BungeeCord)!
                if Some(pkt.id) == b_custom_payload {
                    let mut r = pkt.body.as_ref();
                    if let Ok(channel) = mc_protocol::read_utf8(&mut r, 32767) {
                        if channel == RESTART_LIMBO_CHANNEL {
                            if let Ok(payload) = std::str::from_utf8(r) {
                                let (verb, arg) = payload
                                    .split_once('|')
                                    .map(|(v, a)| (v.trim(), a.trim()))
                                    .unwrap_or((payload.trim(), ""));
                                let resolved_title = if arg.is_empty() {
                                    state.config.read().limbo.title_for_restart(server_name, None)
                                } else {
                                    arg.to_owned()
                                };
                                match verb {
                                    "ARM" => {
                                        *armed_restart = Some(ArmedRestartLimbo {
                                            server: server_name.to_owned(),
                                            title: resolved_title,
                                        });
                                        tracing::debug!(
                                            player = %username,
                                            server = %server_name,
                                            "armed Restart-Limbo via beichen:restart_limbo"
                                        );
                                    }
                                    "ENTER" => {
                                        *armed_restart = Some(ArmedRestartLimbo {
                                            server: server_name.to_owned(),
                                            title: resolved_title.clone(),
                                        });
                                        tracing::info!(
                                            player = %username,
                                            server = %server_name,
                                            "backend triggered immediate Restart-Limbo handoff"
                                        );
                                        let _ = client.flush_all_pending().await;
                                        backend.shutdown().await;
                                        return Ok(PlayLoopExit::EnterRestartLimbo {
                                            server: server_name.to_owned(),
                                            addr: server_addr.to_owned(),
                                            title: resolved_title,
                                        });
                                    }
                                    "DISARM" => {
                                        *armed_restart = None;
                                    }
                                    _ => {}
                                }
                            }
                            // Never leak internal proxy control messages to the Minecraft client!
                            continue;
                        }
                        if bungee_enabled && (channel == BUNGEECORD_CHANNEL || channel == "BungeeCord") {
                            match handle_bungee_plugin_message(state, username, uuid, peer, server_name, r) {
                                BungeeAction::None => {}
                                BungeeAction::SwitchSelf(target) => {
                                    let _ = client.flush_all_pending().await;
                                    backend.shutdown().await;
                                    return Ok(PlayLoopExit::SwitchTo(target));
                                }
                                BungeeAction::KickSelf(reason) => {
                                    backend.shutdown().await;
                                    return Ok(PlayLoopExit::Kicked(reason));
                                }
                                BungeeAction::ReplyToBackend(reply_bytes) => {
                                    if let Some(cp_id) = b_c2s_custom_payload {
                                        let mut msg = Vec::with_capacity(channel.len() + reply_bytes.len() + 8);
                                        mc_protocol::write_utf8(&mut msg, &channel, 32767);
                                        msg.extend_from_slice(&reply_bytes);
                                        let _ = backend.write_packet(cp_id, &msg).await;
                                    }
                                }
                            }
                            continue;
                        }
                    }
                }

                // Native FreedomChat + SignedVelocity mode (S2C):
                // - Convert `PlayerChat` -> `DisguisedChat` (+ immediately ack 1 to backend so Paper's
                //   20-slot `LastSeenMessagesValidator` queue stays at 0 forever!).
                // - Drop `DeleteChat` cleanly.
                if strip_chat_signing {
                    if Some(pkt.id) == b_delete_chat {
                        continue;
                    }
                    if Some(pkt.id) == b_player_chat
                        && let Some(disguised_id) = c_disguised_chat
                        && let Some(disguised_body) =
                            player_chat_to_disguised_chat(&pkt.body, backend_ver)
                    {
                        if let Some(b_disguised) =
                            maps.play_s2c(backend_ver, PlayClientbound::DisguisedChat)
                            && backend_ver != client_ver
                            && let Ok(translated) = via.translate_clientbound(
                                Phase::Play,
                                b_disguised,
                                &disguised_body,
                            )
                        {
                            client.enqueue_packets_batch(&translated);
                        } else {
                            client.write_packet(disguised_id, &disguised_body).await?;
                        }
                        if let Some(ack_id) = b_c2s_chat_ack {
                            let mut ack_body = Vec::with_capacity(2);
                            VarInt(1).encode(&mut ack_body);
                            let _ = backend.write_packet(ack_id, &ack_body).await;
                        }
                        continue;
                    }
                }

                let is_backend_login = Some(pkt.id) == b_login;

                // Translate or zero-copy forward!
                if passthrough {
                    state.metrics.packets_passthrough.fetch_add(1, Ordering::Relaxed);
                    if strip_chat_signing
                        && is_backend_login
                        && backend_ver >= ProtocolVersion::V1_20_5
                        && let Some(stripped) = strip_login_enforces_secure_chat(&pkt.body)
                    {
                        client.write_packet(pkt.id, &stripped).await?;
                    } else if Some(pkt.id) == b_commands {
                        let bypass = state.perms.has_permission(uuid, username, &plhide_cfg.bypass_permission);
                        let user_groups = state.perms.user_groups(uuid, username);
                        let announced = announced_proxy_commands(state, server_name);
                        if let Some(filtered) = filter_commands_packet_for(
                            &pkt.body,
                            client_ver,
                            &plhide_cfg,
                            &user_groups,
                            bypass,
                            announce_cmds,
                            &announced,
                        ) {
                            client.write_packet(pkt.id, &filtered).await?;
                        } else {
                            client.write_packet(pkt.id, &pkt.body).await?;
                        }
                    } else {
                        client.enqueue_packet(pkt.id, &pkt.body);
                    }
                } else {
                    state.metrics.packets_translated.fetch_add(1, Ordering::Relaxed);
                    match via.translate_clientbound(Phase::Play, pkt.id, &pkt.body) {
                        Ok(mut translated) => {
                            if strip_chat_signing
                                && is_backend_login
                                && client_ver >= ProtocolVersion::V1_20_5
                            {
                                for (tid, tbody) in &mut translated {
                                    if Some(*tid) == c_login
                                        && let Some(stripped) =
                                            strip_login_enforces_secure_chat(tbody)
                                    {
                                        *tbody = stripped;
                                    }
                                }
                            }
                            if Some(pkt.id) == b_commands {
                                let bypass = state.perms.has_permission(uuid, username, &plhide_cfg.bypass_permission);
                                let user_groups = state.perms.user_groups(uuid, username);
                                for (tid, tbody) in &mut translated {
                                    if Some(*tid) == c_commands
                                        && let Some(filtered) = filter_commands_packet_for(
                                            tbody,
                                            client_ver,
                                            &plhide_cfg,
                                            &user_groups,
                                            bypass,
                                            announce_cmds,
                                            &announced_proxy_commands(state, server_name),
                                        )
                                    {
                                        *tbody = filtered;
                                    }
                                }
                            }
                            client.enqueue_packets_batch(&translated);
                        }
                        Err(e) => {
                            tracing::warn!(
                                player = %username,
                                pkt_id = pkt.id,
                                src = %backend_ver,
                                dst = %client_ver,
                                err = %e,
                                "S2C play packet translation error (dropped packet to keep session alive)"
                            );
                        }
                    }
                }

                // Flush any proxy chat notices queued during Configuration (e.g. displayOtherAccounts, /alert)
                // ONLY AFTER `PlayClientbound::Login` has initialized the client's Play state.
                if is_backend_login && !seen_login {
                    seen_login = true;
                    for pending_ctrl in deferred_pre_login_chat.drain(..) {
                        match pending_ctrl {
                            PlayerControl::SendSystemChat(msg) => {
                                let _ = send_system_chat(state, client, client_ver, &msg).await;
                            }
                            PlayerControl::SendFormattedChat(msg) => {
                                let _ = send_formatted_system_chat(client, client_ver, &msg).await;
                            }
                            PlayerControl::SendRawJsonChat(raw_json) => {
                                let _ = send_raw_json_system_chat(client, client_ver, &raw_json).await;
                            }
                            _ => {}
                        }
                    }
                }

                // AuthMe-style `welcome-messages` / `welcome.txt` delivered once on initial backend join!
                if is_backend_login && !*welcome_sent {
                    *welcome_sent = true;
                    deliver_welcome_messages(state, client, client_ver, username, server_name, peer)
                        .await?;
                }
            }

            // 4. Client -> Backend packets + non-blocking S2C flush (full-duplex)
            c_res = client.poll_io(allow_c2s_read) => {
                let first_frame = match c_res {
                    Ok(crate::framing::ConnIoEvent::Flushed) => continue,
                    Ok(crate::framing::ConnIoEvent::Frame(Some(f))) => f,
                    Ok(crate::framing::ConnIoEvent::Frame(None)) | Err(_) => return Ok(PlayLoopExit::ClientDisconnected),
                };
                last_client_rx = Instant::now();

                let mut pending_frame = Some(first_frame);
                if raw_passthrough {
                    let mut burst_count = 0u64;
                    while let Some(frame) = pending_frame.take() {
                        if !is_c2s_intercepted(frame.id) {
                            backend.enqueue_raw_wire_frame(&frame.wire_frame);
                            burst_count += 1;
                            if burst_count < 32 && !backend.write_backpressured() {
                                match client.try_read_raw_frame() {
                                    Ok(Some(next_f)) => pending_frame = Some(next_f),
                                    Ok(None) => {}
                                    Err(_) => {
                                        if burst_count > 0 {
                                            state.metrics.packets_passthrough.fetch_add(burst_count, Ordering::Relaxed);
                                        }
                                        return Ok(PlayLoopExit::ClientDisconnected);
                                    }
                                }
                            }
                        } else {
                            pending_frame = Some(frame);
                            break;
                        }
                    }
                    if burst_count > 0 {
                        state.metrics.packets_passthrough.fetch_add(burst_count, Ordering::Relaxed);
                    }
                }
                let Some(frame) = pending_frame else {
                    continue;
                };
                let Ok(pkt) = frame.into_raw_packet() else {
                    return Ok(PlayLoopExit::ClientDisconnected);
                };

                // Security: strip client-forged proxy-reserved channels (`beichen:tcp_info`, `bungeecord:main`,
                // `BungeeCord`, `sr:messagechannel`, `velocity:player_info`, `beichen:restart_limbo`),
                // malformed channel names, and oversized C2S plugin messages (> 32767 B)!
                if Some(pkt.id) == c_custom_payload {
                    match inspect_c2s_custom_payload(&pkt.body, &tcp_info_channel) {
                        C2sCustomPayloadAction::DropSpoofedTcpInfo => {
                            state
                                .metrics
                                .spoofed_tcp_info_dropped
                                .fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        C2sCustomPayloadAction::Drop => continue,
                        C2sCustomPayloadAction::Allow => {}
                    }
                }

                // Native FreedomChat + SignedVelocity mode (C2S):
                // Drop `ChatSessionUpdate` & client `ChatAck` so backend never binds a signing key!
                if strip_chat_signing
                    && (Some(pkt.id) == c_chat_session || Some(pkt.id) == c_chat_ack)
                {
                    continue;
                }

                // Tab-complete rate limit (`advanced.tab-complete-rate-limit`), PlHide tab block,
                // AND native live argument tab-completion for all proxy/auth/ban/skin commands!
                if Some(pkt.id) == c_tab_complete {
                    if !tab_limiter.allow() {
                        continue;
                    }
                    let mut tr = pkt.body.as_ref();
                    if let (Ok(tx_id), Ok(cmd_input)) = (
                        VarInt::decode(&mut tr).map(|v| v.0),
                        mc_protocol::read_utf8(&mut tr, 32500),
                    ) {
                        if plhide_cfg.enabled
                            && !state
                                .perms
                                .has_permission(uuid, username, &plhide_cfg.bypass_permission)
                            && is_command_blocked_for(
                                &cmd_input,
                                &plhide_cfg,
                                &state.perms.user_groups(uuid, username),
                            )
                        {
                            // Return empty suggestions instead of letting client probe hidden commands!
                            if let Some(sugg_id) =
                                maps.play_s2c(client_ver, PlayClientbound::CommandSuggestions)
                            {
                                let resp = mc_protocol::packets::play_clientbound_ui::CommandSuggestions {
                                    id: tx_id,
                                    start: cmd_input.encode_utf16().count() as i32,
                                    length: 0,
                                    suggestions: Vec::new(),
                                };
                                let mut out = Vec::with_capacity(16);
                                resp.encode(&mut out);
                                let _ = client.write_packet(sugg_id, &out).await;
                            }
                            continue;
                        }
                        if let Some((start, length, suggestions)) =
                            complete_proxy_command(state, uuid, username, &cmd_input)
                        {
                            if let Some(sugg_id) =
                                maps.play_s2c(client_ver, PlayClientbound::CommandSuggestions)
                            {
                                let resp = mc_protocol::packets::play_clientbound_ui::CommandSuggestions {
                                    id: tx_id,
                                    start,
                                    length,
                                    suggestions: suggestions
                                        .into_iter()
                                        .map(|text| {
                                            mc_protocol::packets::play_clientbound_ui::CommandSuggestionEntry {
                                                text,
                                                tooltip: None,
                                            }
                                        })
                                        .collect(),
                                };
                                let mut out = Vec::with_capacity(64);
                                resp.encode(&mut out);
                                let _ = client.write_packet(sugg_id, &out).await;
                            }
                            continue;
                        }
                    }
                }

                // AdvancedBan mute gate on normal chat messages!
                if Some(pkt.id) == c_chat
                    && state.bans.enabled()
                    && let Ok(Some(mute)) = state.bans.check_active_mute(username, uuid).await
                {
                    state.metrics.mutes_messages_blocked.fetch_add(1, Ordering::Relaxed);
                    let _ = send_system_chat(
                        state,
                        client,
                        client_ver,
                        &state.bans.format_mute_notice(&mute, now_millis()),
                    )
                    .await;
                    continue;
                }

                // Intercept commands: rate-limit -> mute command check -> PlHide -> proxy/auth/ban commands!
                if Some(pkt.id) == c_cmd || Some(pkt.id) == c_signed_cmd {
                    if !cmd_limiter.allow() {
                        let _ = send_system_chat(
                            state,
                            client,
                            client_ver,
                            "[北辰] Estás enviando comandos demasiado rápido / Sending commands too fast.",
                        )
                        .await;
                        continue;
                    }

                    let mut r = pkt.body.as_ref();
                    if let Ok(cmd_line) = mc_protocol::read_utf8(&mut r, 32767) {
                        if log_commands {
                            let safe_cmd = redact_sensitive_command_for_log(&cmd_line);
                            tracing::info!(player = %username, server = %server_name, cmd = %safe_cmd, "player executed command");
                        }

                        // Mute gate on blocked messaging commands (`/msg`, `/minecraft:me`, `/tell`, etc.)
                        if state.bans.enabled()
                            && state.bans.is_command_blocked_when_muted(&cmd_line)
                            && let Ok(Some(mute)) = state.bans.check_active_mute(username, uuid).await
                        {
                            state.metrics.mutes_messages_blocked.fetch_add(1, Ordering::Relaxed);
                            let _ = send_system_chat(
                                state,
                                client,
                                client_ver,
                                &state.bans.format_mute_notice(&mute, now_millis()),
                            )
                            .await;
                            continue;
                        }

                        if plhide_cfg.enabled
                            && !state.perms.has_permission(uuid, username, &plhide_cfg.bypass_permission)
                            && is_command_blocked_for(
                                &cmd_line,
                                &plhide_cfg,
                                &state.perms.user_groups(uuid, username),
                            )
                        {
                            let _ = send_system_chat(state, client, client_ver, "Unknown or incomplete command.").await;
                            continue;
                        }

                        match try_handle_proxy_command(state, uuid, username, peer.ip(), server_name, &cmd_line).await {
                            CommandOutcome::PassToBackend => {}
                            CommandOutcome::Handled(lines) => {
                                for line in lines {
                                    let _ = send_system_chat(state, client, client_ver, &line).await;
                                }
                                continue;
                            }
                            CommandOutcome::SwitchServer { target, message } => {
                                let _ = send_system_chat(state, client, client_ver, &message).await;
                                backend.shutdown().await;
                                return Ok(PlayLoopExit::SwitchTo(target));
                            }
                            CommandOutcome::RefreshSkin { properties, messages } => {
                                for line in messages {
                                    let _ = send_system_chat(state, client, client_ver, &line).await;
                                }
                                backend.shutdown().await;
                                return Ok(PlayLoopExit::RefreshSkin(properties));
                            }
                            CommandOutcome::Kick { messages, reason } => {
                                for line in messages {
                                    let _ = send_system_chat(state, client, client_ver, &line).await;
                                }
                                backend.shutdown().await;
                                return Ok(PlayLoopExit::Kicked(reason));
                            }
                            CommandOutcome::LogoutToLimbo { messages } => {
                                for line in messages {
                                    let _ = send_system_chat(state, client, client_ver, &line).await;
                                }
                                backend.shutdown().await;
                                return Ok(PlayLoopExit::LogoutToLimbo);
                            }
                        }
                    }
                }

                // Native FreedomChat + SignedVelocity mode (C2S):
                // - Downgrade `ChatCommandSigned` -> unsigned `ChatCommand`
                // - Strip signature/salt/last-seen/checksum from `Chat`
                if strip_chat_signing {
                    if Some(pkt.id) == c_signed_cmd
                        && backend_ver >= ProtocolVersion::V1_20_5
                        && let Some(b_cmd_id) = b_c2s_cmd
                        && let Some(unsigned_body) = signed_command_to_unsigned_body(&pkt.body)
                    {
                        if backend.write_packet(b_cmd_id, &unsigned_body).await.is_err() {
                            let _ = client.flush_all_pending().await;
                            return Ok(PlayLoopExit::BackendDropped {
                                server: server_name.to_owned(),
                                addr: server_addr.to_owned(),
                                reason: "write failed".to_owned(),
                            });
                        }
                        continue;
                    }
                    if Some(pkt.id) == c_chat
                        && let Some(stripped) = strip_serverbound_chat(&pkt.body, client_ver)
                    {
                        if passthrough {
                            state.metrics.packets_passthrough.fetch_add(1, Ordering::Relaxed);
                            if backend.write_packet(pkt.id, &stripped).await.is_err() {
                                let _ = client.flush_all_pending().await;
                                return Ok(PlayLoopExit::BackendDropped {
                                    server: server_name.to_owned(),
                                    addr: server_addr.to_owned(),
                                    reason: "write failed".to_owned(),
                                });
                            }
                        } else {
                            state.metrics.packets_translated.fetch_add(1, Ordering::Relaxed);
                            if let Ok(translated) =
                                via.translate_serverbound(Phase::Play, pkt.id, &stripped)
                                && backend.write_packets_batch(&translated).await.is_err()
                            {
                                let _ = client.flush_all_pending().await;
                                return Ok(PlayLoopExit::BackendDropped {
                                    server: server_name.to_owned(),
                                    addr: server_addr.to_owned(),
                                    reason: "write failed".to_owned(),
                                });
                            }
                        }
                        continue;
                    }
                }

                // Translate or zero-copy forward!
                if passthrough {
                    state.metrics.packets_passthrough.fetch_add(1, Ordering::Relaxed);
                    backend.enqueue_packet(pkt.id, &pkt.body);
                } else {
                    state.metrics.packets_translated.fetch_add(1, Ordering::Relaxed);
                    match via.translate_serverbound(Phase::Play, pkt.id, &pkt.body) {
                        Ok(translated) => {
                            backend.enqueue_packets_batch(&translated);
                        }
                        Err(e) => {
                            tracing::warn!(
                                player = %username,
                                pkt_id = pkt.id,
                                src = %client_ver,
                                dst = %backend_ver,
                                err = %e,
                                "C2S play packet translation error"
                            );
                        }
                    }
                }
            }
        }
    }
}

fn requires_mandatory_totp(
    state: &ProxyState,
    uuid: Uuid,
    username: &str,
    is_premium: bool,
) -> bool {
    let auth_cfg = state.auth.config();
    let Some(ref req_perm) = auth_cfg.require_totp_for_permission else {
        return false;
    };
    if is_premium && !auth_cfg.require_totp_for_premium {
        return false;
    }
    state.perms.has_permission(uuid, username, req_perm)
}

async fn deliver_welcome_messages(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    username: &str,
    server_name: &str,
    peer: SocketAddr,
) -> Result<()> {
    let templates = state.welcome_templates.read().clone();
    if templates.is_empty() {
        return Ok(());
    }
    let (max_players, broadcast, delay_ms) = {
        let cfg = state.config.read();
        (
            cfg.show_max_players,
            cfg.auth.broadcast_welcome_message,
            cfg.auth.welcome_delay_ms,
        )
    };
    let ip_str = peer.ip().to_string();
    let lines = render_welcome_lines(
        &templates,
        &WelcomeContext {
            player: username,
            online: state.player_count().max(1),
            max_players,
            server: server_name,
            ip: &ip_str,
            version: client_ver.name(),
        },
    );
    if lines.is_empty() {
        return Ok(());
    }
    if delay_ms > 0 {
        let st = Arc::clone(state);
        let user = username.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if broadcast {
                for line in lines {
                    st.broadcast_formatted_chat(&line);
                }
            } else if let Some(p) = st.find_player(&user) {
                for line in lines {
                    let _ = p.control_tx.send(PlayerControl::SendFormattedChat(line));
                }
            }
        });
    } else if broadcast {
        for line in &lines {
            send_formatted_system_chat(client, client_ver, line).await?;
        }
        for p in state.all_players() {
            if !p.username.eq_ignore_ascii_case(username) {
                for line in &lines {
                    let _ = p
                        .control_tx
                        .send(PlayerControl::SendFormattedChat(line.clone()));
                }
            }
        }
    } else {
        for line in &lines {
            send_formatted_system_chat(client, client_ver, line).await?;
        }
    }
    Ok(())
}

async fn send_login_disconnect(client: &mut McConn, reason: &str) -> Result<()> {
    let json = serde_json::json!({ "text": reason }).to_string();
    let mut b = Vec::with_capacity(json.len() + 4);
    mc_protocol::write_utf8(&mut b, &json, 262_144);
    client.write_packet(0, &b).await
}

async fn send_config_disconnect(
    client: &mut McConn,
    ver: ProtocolVersion,
    reason: &str,
) -> Result<()> {
    if !ver.has_configuration_phase() {
        return send_play_disconnect(client, ver, reason).await;
    }
    let maps = ViaMappings::global();
    if let Some(id) = maps.config_s2c(ver, ConfigClientbound::Disconnect) {
        let mut b = Vec::new();
        beichen_via::text::write_plain_text_ver(&mut b, reason, ver);
        client.write_packet(id, &b).await?;
    }
    Ok(())
}

async fn send_play_disconnect(
    client: &mut McConn,
    ver: ProtocolVersion,
    reason: &str,
) -> Result<()> {
    let maps = ViaMappings::global();
    if let Some(id) = maps.play_s2c(ver, PlayClientbound::Disconnect) {
        let mut b = Vec::new();
        beichen_via::text::write_plain_text_ver(&mut b, reason, ver);
        client.write_packet(id, &b).await?;
    }
    Ok(())
}

fn flatten_nbt_text(tag: &Tag, out: &mut String) {
    match tag {
        Tag::String(s) => out.push_str(s),
        Tag::Compound(c) => {
            if let Some(Tag::String(s)) = c.get("text") {
                out.push_str(s);
            } else if let Some(Tag::String(s)) = c.get("translate") {
                out.push_str(s);
            }
            if let Some(Tag::List(items)) = c.get("extra") {
                for item in items {
                    flatten_nbt_text(item, out);
                }
            }
        }
        Tag::List(items) => {
            for item in items {
                flatten_nbt_text(item, out);
            }
        }
        _ => {}
    }
}

fn extract_disconnect_text(body: &[u8], ver: ProtocolVersion) -> String {
    let mut cur = body;
    match beichen_via::text::read_text_ver(&mut cur, ver) {
        Ok(tag) => {
            let mut out = String::new();
            flatten_nbt_text(&tag, &mut out);
            let trimmed = out.trim();
            if trimmed.is_empty() {
                "disconnected".to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        _ => "disconnected".to_owned(),
    }
}

/// Classify whether a backend Play/Configuration `Disconnect` reason indicates a server shutdown
/// or restart (so Restart-Limbo catches the player instead of kicking to the multiplayer menu),
/// versus an explicit player-targeted kick (ban, whitelist, `/kick`, anticheat) that must pass through.
pub fn is_restart_disconnect_reason(reason: &str) -> bool {
    let lower = reason.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "disconnected" {
        return true;
    }
    const RESTART_MARKERS: &[&str] = &[
        "multiplayer.disconnect.server_shutdown",
        "server closed",
        "server is restarting",
        "server restarting",
        "restarting",
        "reiniciando",
        "reinicio",
        "servidor cerrado",
        "el servidor se ha cerrado",
        "proxy lost connection",
        "server shutdown",
        "stopping the server",
        "deteniendo el servidor",
    ];
    RESTART_MARKERS.iter().any(|m| lower.contains(m))
}

/// True when a `connect_backend` error is transient (server down, restarting, or still booting)
/// rather than an explicit permanent login rejection (ban, whitelist, full server, online-mode error).
pub fn is_retriable_connect_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("rejected login:") {
        return lower.contains("still starting")
            || lower.contains("starting up")
            || lower.contains("restarting")
            || lower.contains("reiniciando")
            || lower.contains("iniciando")
            || lower.contains("server closed")
            || lower.contains("server_shutdown");
    }
    if lower.contains("online-mode=true") || lower.contains("unknown server") {
        return false;
    }
    true
}

#[allow(dead_code)]
fn _unused_markers(_: Option<RawPacket>, _: Option<anyhow::Error>) {
    let _ = anyhow!("");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_timeout_disconnect_classification() {
        // Live client (<12s idle) + normal backend restart/EOF -> real backend drop (failover allowed)
        assert!(!is_client_timeout_disconnect("EOF", Duration::from_secs(0)));
        assert!(!is_client_timeout_disconnect(
            "Server restarting",
            Duration::from_secs(5)
        ));
        assert!(!is_client_timeout_disconnect(
            "EOF",
            Duration::from_secs(11)
        ));

        // Silent client (>=12s idle) -> client dropped silently, skip failover
        assert!(is_client_timeout_disconnect("EOF", Duration::from_secs(12)));
        assert!(is_client_timeout_disconnect(
            "Server closed",
            Duration::from_secs(20)
        ));

        // Explicit backend timeout disconnect -> client timed out even if idle timer is short
        assert!(is_client_timeout_disconnect(
            "Timed out",
            Duration::from_secs(1)
        ));
        assert!(is_client_timeout_disconnect(
            "disconnect.timeout",
            Duration::from_secs(1)
        ));
        assert!(is_client_timeout_disconnect(
            "KeepAlive timeout",
            Duration::from_secs(2)
        ));
    }

    #[test]
    fn classifies_shutdown_vs_player_kicks_accurately() {
        assert!(is_restart_disconnect_reason("multiplayer.disconnect.server_shutdown"));
        assert!(is_restart_disconnect_reason("Server closed"));
        assert!(is_restart_disconnect_reason("Server is restarting!"));
        assert!(is_restart_disconnect_reason("Reiniciando servidor UHC..."));
        assert!(is_restart_disconnect_reason(""));
        assert!(is_restart_disconnect_reason("disconnected"));

        assert!(!is_restart_disconnect_reason("You have been banned from this server."));
        assert!(!is_restart_disconnect_reason("Has sido expulsado por un moderador."));
        assert!(!is_restart_disconnect_reason("Kicked for flying"));
        assert!(!is_restart_disconnect_reason("You are not whitelisted on this server!"));
        assert!(!is_restart_disconnect_reason("The server is full!"));
    }

    #[test]
    fn classifies_retriable_connect_errors() {
        assert!(is_retriable_connect_error("Connection refused (os error 111)"));
        assert!(is_retriable_connect_error("connect timeout to backend `uhc`"));
        assert!(is_retriable_connect_error("backend `uhc` closed connection during Login"));
        assert!(is_retriable_connect_error(
            r#"backend `uhc` rejected login: {"text":"Server is still starting!"}"#
        ));
        assert!(!is_retriable_connect_error(
            r#"backend `uhc` rejected login: {"text":"You are not whitelisted!"}"#
        ));
        assert!(!is_retriable_connect_error(
            "backend `uhc` has online-mode=true; backends behind beichenmc-proxy must run offline-mode"
        ));
    }

    #[test]
    fn strips_all_proxy_reserved_c2s_channels() {
        assert!(is_proxy_reserved_c2s_channel("sr:messagechannel", "beichen:tcp_info"));
        assert!(is_proxy_reserved_c2s_channel("SR:MessageChannel", "beichen:tcp_info"));
        assert!(is_proxy_reserved_c2s_channel("beichen:tcp_info", "beichen:tcp_info"));
        assert!(is_proxy_reserved_c2s_channel("bungeecord:main", "beichen:tcp_info"));
        assert!(is_proxy_reserved_c2s_channel("BungeeCord", "beichen:tcp_info"));
        assert!(is_proxy_reserved_c2s_channel("velocity:player_info", "beichen:tcp_info"));
        assert!(is_proxy_reserved_c2s_channel("beichen:restart_limbo", "beichen:tcp_info"));
        assert!(!is_proxy_reserved_c2s_channel("minecraft:brand", "beichen:tcp_info"));
        assert!(!is_proxy_reserved_c2s_channel("custom:mod", "beichen:tcp_info"));
    }

    #[test]
    fn c2s_custom_payload_inspector_drops_oversized_malformed_and_reserved() {
        let mut valid_brand = Vec::new();
        mc_protocol::write_utf8(&mut valid_brand, "minecraft:brand", 32767);
        mc_protocol::write_utf8(&mut valid_brand, "vanilla", 32767);
        assert_eq!(
            inspect_c2s_custom_payload(&valid_brand, "beichen:tcp_info"),
            C2sCustomPayloadAction::Allow
        );

        let mut spoofed_tcp = Vec::new();
        mc_protocol::write_utf8(&mut spoofed_tcp, "beichen:tcp_info", 32767);
        spoofed_tcp.extend_from_slice(&[1, 2, 3]);
        assert_eq!(
            inspect_c2s_custom_payload(&spoofed_tcp, "beichen:tcp_info"),
            C2sCustomPayloadAction::DropSpoofedTcpInfo
        );

        let mut spoofed_bungee = Vec::new();
        mc_protocol::write_utf8(&mut spoofed_bungee, "BungeeCord", 32767);
        assert_eq!(
            inspect_c2s_custom_payload(&spoofed_bungee, "beichen:tcp_info"),
            C2sCustomPayloadAction::Drop
        );

        // Empty or malformed channel string must fail closed (Drop)
        assert_eq!(
            inspect_c2s_custom_payload(&[], "beichen:tcp_info"),
            C2sCustomPayloadAction::Drop
        );
        let mut empty_ch = Vec::new();
        mc_protocol::write_utf8(&mut empty_ch, "", 32767);
        assert_eq!(
            inspect_c2s_custom_payload(&empty_ch, "beichen:tcp_info"),
            C2sCustomPayloadAction::Drop
        );
        // Invalid UTF-8 channel bytes
        assert_eq!(
            inspect_c2s_custom_payload(&[2, 0xFF, 0xFE], "beichen:tcp_info"),
            C2sCustomPayloadAction::Drop
        );

        // Oversized C2S plugin message (> 32767 bytes) must be dropped
        let mut oversized = Vec::with_capacity(MAX_C2S_CUSTOM_PAYLOAD_BYTES + 16);
        mc_protocol::write_utf8(&mut oversized, "custom:mod", 32767);
        oversized.resize(MAX_C2S_CUSTOM_PAYLOAD_BYTES + 1, 0xAA);
        assert_eq!(
            inspect_c2s_custom_payload(&oversized, "beichen:tcp_info"),
            C2sCustomPayloadAction::Drop
        );
    }

    #[test]
    fn redacts_sensitive_auth_commands_before_logging() {
        assert_eq!(redact_sensitive_command_for_log("login MySecret123"), "login <redacted>");
        assert_eq!(redact_sensitive_command_for_log("/register pw1 pw1"), "/register <redacted>");
        assert_eq!(redact_sensitive_command_for_log("changepassword old new"), "changepassword <redacted>");
        assert_eq!(redact_sensitive_command_for_log("2fa confirm 123456"), "2fa <redacted>");
        assert_eq!(redact_sensitive_command_for_log("beichenauth password Alice NewPass"), "beichenauth <redacted>");
        assert_eq!(redact_sensitive_command_for_log("authme:login secret"), "authme:login <redacted>");
        assert_eq!(redact_sensitive_command_for_log("server uhc"), "server uhc");
        assert_eq!(redact_sensitive_command_for_log("glist"), "glist");
    }
}

/// Vanilla Minecraft C2S `CustomPayload` maximum payload size (32 KiB - 1).
pub(crate) const MAX_C2S_CUSTOM_PAYLOAD_BYTES: usize = 32_767;

/// Classification for a client-sent `CustomPayload` packet in Configuration or Play phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum C2sCustomPayloadAction {
    Allow,
    Drop,
    DropSpoofedTcpInfo,
}

/// Inspect a client-sent `CustomPayload` body: fail closed (drop) on oversized payloads,
/// malformed/empty channel identifiers, or proxy-reserved channels.
pub(crate) fn inspect_c2s_custom_payload(
    body: &[u8],
    tcp_info_channel: &str,
) -> C2sCustomPayloadAction {
    if body.len() > MAX_C2S_CUSTOM_PAYLOAD_BYTES {
        return C2sCustomPayloadAction::Drop;
    }
    let mut r = body;
    let Ok(ch) = mc_protocol::read_utf8(&mut r, 32767) else {
        return C2sCustomPayloadAction::Drop;
    };
    if ch.is_empty() {
        return C2sCustomPayloadAction::Drop;
    }
    if is_proxy_reserved_c2s_channel(&ch, tcp_info_channel) {
        if ch.eq_ignore_ascii_case(tcp_info_channel) {
            return C2sCustomPayloadAction::DropSpoofedTcpInfo;
        }
        return C2sCustomPayloadAction::Drop;
    }
    C2sCustomPayloadAction::Allow
}

/// Returns `true` if `channel` is a proxy-reserved plugin-message channel that clients MUST NOT
/// be permitted to spoof toward backend servers in either Configuration or Play phase.
pub(crate) fn is_proxy_reserved_c2s_channel(channel: &str, tcp_info_channel: &str) -> bool {
    channel.eq_ignore_ascii_case(tcp_info_channel)
        || channel.eq_ignore_ascii_case("beichen:client_meta")
        || channel.eq_ignore_ascii_case(BUNGEECORD_CHANNEL)
        || channel.eq_ignore_ascii_case("BungeeCord")
        || channel.eq_ignore_ascii_case("sr:messagechannel")
        || channel.eq_ignore_ascii_case("velocity:player_info")
        || channel.eq_ignore_ascii_case(RESTART_LIMBO_CHANNEL)
}

/// Redact passwords, TOTP codes, and credential arguments from sensitive auth commands before logging.
pub(crate) fn redact_sensitive_command_for_log(cmd_line: &str) -> String {
    let trimmed = cmd_line.trim();
    let Some(first_tok) = trimmed.split_whitespace().next() else {
        return String::new();
    };
    let bare = first_tok.trim_start_matches('/');
    let root = bare.rsplit_once(':').map(|(_, r)| r).unwrap_or(bare);
    let root_lc = root.to_ascii_lowercase();
    if matches!(
        root_lc.as_str(),
        "login"
            | "l"
            | "register"
            | "reg"
            | "changepassword"
            | "cpw"
            | "cp"
            | "unregister"
            | "unreg"
            | "cracked"
            | "2fa"
            | "totp"
            | "beichenauth"
            | "authme"
            | "limboauth"
            | "fastlogin"
    ) {
        format!("{first_tok} <redacted>")
    } else {
        cmd_line.to_owned()
    }
}
