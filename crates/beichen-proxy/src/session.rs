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
use bytes::{Bytes, BytesMut};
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
use crate::bungee_channel::{
    handle_bungee_plugin_message, BungeeAction, BUNGEECORD_CHANNEL, MAX_BUNGEE_C2S_PAYLOAD,
};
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
use crate::framing::{McConn, PacketLimiter, RawPacket, encode_packet_pre_cipher};
use crate::haproxy::read_proxy_protocol;
use crate::limbo::{
    encode_formatted_system_chat_packet, encode_raw_json_system_chat_packet,
    encode_system_chat_packet, enqueue_formatted_system_chat, enqueue_raw_json_system_chat,
    enqueue_system_chat, run_auth_limbo, run_bot_verify_limbo, run_reconnect_limbo,
    transition_play_to_config, AuthLimboMode, AuthLimboResult,
    ReconnectLimboResult, RESTART_LIMBO_CHANNEL,
};
use crate::plhide::{filter_commands_packet_for, is_command_blocked_for};
use crate::state::{
    ConnectedPlayerInfo, PlayerControl, ProxyState, S2cFrameCacheBegin, S2cFrameCacheContext,
};
use crate::status::handle_status_phase;
use crate::telemetry_bridge::{
    CLIENT_META_CHANNEL, EdgeClientMeta, TRANSLATOR_KIND_BEICHEN_VIA, TRANSLATOR_KIND_GEYSER,
    TRANSLATOR_KIND_NATIVE, encode_client_meta_payload, encode_tcp_info_payload,
    sample_edge_tcp_info,
};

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

    // Validate protocol version in supported window (1.20..26.4.1)
    let Some(client_ver) = ProtocolVersion::from_protocol(proto_num) else {
        send_login_disconnect(
            client,
            &format_unsupported_protocol_message(proto_num, min_p, max_p),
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
    if !ViaMappings::has_multi_version() && client_ver < ProtocolVersion::V26_4 {
        send_login_disconnect(
            client,
            "This proxy is running in native Minecraft 26.4/26.4.1 mode (optional 1.20–26.3 translation tables not generated). Connect with Minecraft 26.4 or 26.4.1.",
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
    let is_floodgate_login = matches!(
        decision,
        LoginDecision::OfflineAutoLogin { floodgate: true, .. }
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
            let (client_pub, client_sig) = decode_key_response_26_4(&key_pkt.body)?;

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
                            "&c&l北辰 &8» &cError de seguridad / Security Check Unavailable\n\n&7No se pudo verificar el estado de sanciones. Intenta de nuevo en unos instantes.",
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
                                "&c[北辰] &7Evasión de ban bloqueada: &f{username} &7comparte IP con cuenta baneada &c{alt} &8(&f#{}&8)",
                                ban.id
                            ),
                        );
                        let screen = state.brand_text(&format!(
                            "&c&l北辰 &8» &cEvasión de sanción / Ban Evasion\n\n\
                             &cCuenta relacionada baneada / Linked account &8» &e{alt}\n\
                             &cRazón / Reason &8» &7{}\n\
                             &cID &8» &8#&f{}",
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

    // Cache client's `minecraft:brand` CustomPayload and `ClientInformation` across Limbo & server
    // switches so backends always observe the client's real brand, view distance, locale, and skin
    // parts even when Limbo consumes the initial Configuration phase or a reconnect skips resending it.
    let mut cached_client_brand: Option<Vec<u8>> = None;
    let mut cached_client_info: Option<(ProtocolVersion, Vec<u8>)> = None;

    // 7b. Optional Sonar-style in-process Limbo bot verification challenge (`antibot.verify-bot-challenge`)!
    if state.firewall.needs_bot_verification(peer.ip()) {
        match run_bot_verify_limbo(
            &state,
            client,
            client_ver,
            peer.ip(),
            &mut cached_client_brand,
            &mut cached_client_info,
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
            &mut cached_client_info,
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

    let is_bedrock = is_floodgate_login || ((uuid.as_u128() >> 64) == 0 && uuid != Uuid::nil());

    let result = run_backend_loop(
        &state,
        client,
        client_ver,
        &host,
        peer,
        uuid,
        &username,
        session_id,
        use_online,
        is_bedrock,
        properties,
        initial_routes,
        &mut ctrl_rx,
        &mut cached_client_brand,
        &mut cached_client_info,
    )
    .await;

    // Owner-guarded: if a newer session replaced this player, its
    // hidden entry (tagged with the new session id) survives.
    state.perms.clear_hidden(uuid, session_id);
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
    session_id: u64,
    is_premium: bool,
    is_bedrock: bool,
    mut properties: Vec<ProfileProperty>,
    mut candidate_servers: Vec<String>,
    ctrl_rx: &mut mpsc::UnboundedReceiver<PlayerControl>,
    cached_client_brand: &mut Option<Vec<u8>>,
    cached_client_info: &mut Option<(ProtocolVersion, Vec<u8>)>,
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
                    cached_client_info,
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
                            "&c[北辰] &7El servidor &e{srv} &7tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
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
            cached_client_info,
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
                        cached_client_info,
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
                                "&c[北辰] &7El servidor &e{srv} &7tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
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
            session_id,
            is_bedrock,
            &mut via,
            ctrl_rx,
            &mut active_resource_packs,
            &mut welcome_sent,
            &mut armed_restart,
            cached_client_info,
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
                    cached_client_info,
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
                        cached_client_info,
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
                                "&c[北辰] &7El servidor &e{server} &7tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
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
                            let _ = crate::limbo::send_formatted_system_chat(
                                state,
                                client,
                                client_ver,
                                &format!("&e[北辰] &e{server} &7desconectado &8(&7{reason}&8). &7Moviéndote a &e{fb}&7..."),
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
                        cached_client_info,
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
                                "&c[北辰] &7El servidor &e{server} &7tardó demasiado en reiniciar. Intenta reconectar en unos segundos."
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
                        &format!("&cServer &e{server} &cdisconnected: &7{reason}"),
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
fn encode_cached_client_info(
    cached: &Option<(ProtocolVersion, Vec<u8>)>,
    target_ver: ProtocolVersion,
) -> Option<Vec<u8>> {
    let (src_ver, body) = cached.as_ref()?;
    if *src_ver == target_ver {
        return Some(body.clone());
    }
    let mut r = body.as_slice();
    let mut out = Vec::with_capacity(body.len() + 4);
    beichen_via::config_phase::translate_client_information(&mut r, &mut out, *src_ver, target_ver)
        .ok()?;
    Some(out)
}

async fn bridge_configuration(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    backend: &mut McConn,
    via: &mut ViaSession,
    active_resource_packs: &mut bool,
    cached_client_brand: &mut Option<Vec<u8>>,
    cached_client_info: &mut Option<(ProtocolVersion, Vec<u8>)>,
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
    let client_ci_c2s = maps.config_c2s(via.client_ver, ConfigServerbound::ClientInformation);
    let backend_ci_c2s = maps.config_c2s(via.backend_ver, ConfigServerbound::ClientInformation);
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
        let mut info_replayed = false;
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
            if is_finish
                && !info_replayed
                && let Some(ci_body) = encode_cached_client_info(cached_client_info, via.backend_ver)
                && let Some(b_ci_id) = backend_ci_c2s
            {
                let _ = backend.write_packet(b_ci_id, &ci_body).await;
                info_replayed = true;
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
            } else if Some(pkt.id) == client_ci_c2s {
                crate::limbo::cache_client_info(cached_client_info, via.client_ver, &pkt.body);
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
    let mut client_sent_info = false;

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
                if Some(pkt.id) == client_ci_c2s {
                    client_sent_info = true;
                    crate::limbo::cache_client_info(cached_client_info, via.client_ver, &pkt.body);
                }
                if Some(pkt.id) == client_fin_c2s {
                    if !client_sent_brand
                        && let Some(brand_body) = cached_client_brand.as_ref()
                        && let Some(b_cp_id) = backend_cp_c2s
                    {
                        backend.write_packet(b_cp_id, brand_body).await?;
                        client_sent_brand = true;
                    }
                    if !client_sent_info
                        && let Some(ci_body) =
                            encode_cached_client_info(cached_client_info, via.backend_ver)
                        && let Some(b_ci_id) = backend_ci_c2s
                    {
                        backend.write_packet(b_ci_id, &ci_body).await?;
                        client_sent_info = true;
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

/// Play S2C packet kinds whose Via translation is provably pure given
/// `(src, dst, sections, min_y, biome_map)` and which mutate no per-session state:
/// `LevelChunkWithLight` reads sections/min_y/biome_map, `ChunksBiomes` reads biome_map,
/// and `LightUpdate`/`SectionBlocksUpdate` read only src/dst (plus the static
/// global mappings). `BlockUpdate` is likewise pure, but a single-block update
/// (~11 bytes) is never cache-eligible: it is excluded here and from `pure_s2c_ids`
/// so it always takes the live path without hashing/probing. Stateful/filtered/
/// intercepted kinds (Login, Commands, chat, payloads, ...) are never cacheable
/// and always take the live per-session path.
fn is_pure_cacheable_s2c(canon: PlayClientbound) -> bool {
    matches!(
        canon,
        PlayClientbound::LevelChunkWithLight
            | PlayClientbound::ChunksBiomes
            | PlayClientbound::LightUpdate
            | PlayClientbound::SectionBlocksUpdate
    )
}

/// Minimum body sizes at which hashing + cache lookup can plausibly beat translating
/// (+ deflating) a packet again for another session. Below these, translating the tiny
/// packet directly is cheaper than hashing its body (and, for chunk kinds, the biome
/// map) and probing the cache, so no cache work is done at all.
const S2C_CACHE_MIN_CHUNK_BODY_BYTES: usize = 512;
const S2C_CACHE_MIN_BULK_BODY_BYTES: usize = 1024;

/// Whether a pure packet is worth a cache probe at all, by kind and body size.
///
/// - `LevelChunkWithLight`: chunk translation+deflate dominates hashing once the body
///   clears a few hundred bytes; always preserved (all versions, compressed or not).
/// - `ChunksBiomes`/`LightUpdate`/`SectionBlocksUpdate`: only bulk bodies (>= 1 KiB,
///   >= 2 KiB uncompressed where framing is a plain copy and translation is mostly
///   varint remapping) — small light/section updates go straight to live translation.
///
/// All other kinds — including `BlockUpdate`, which is not cache-eligible at all —
/// return false at any body size.
///
/// Native-passthrough sessions never reach this check (the cache lives only on the
/// translated path), so passthrough pays no hashing or probing cost.
fn s2c_cache_worth_it(canon: PlayClientbound, body_len: usize, threshold: Option<usize>) -> bool {
    let min_body = match canon {
        PlayClientbound::LevelChunkWithLight => S2C_CACHE_MIN_CHUNK_BODY_BYTES,
        PlayClientbound::ChunksBiomes
        | PlayClientbound::LightUpdate
        | PlayClientbound::SectionBlocksUpdate => S2C_CACHE_MIN_BULK_BODY_BYTES,
        _ => return false,
    };
    let min_body = if threshold.is_none() {
        min_body * 2
    } else {
        min_body
    };
    body_len >= min_body
}

/// One S2C cache follower packet parked while its single-flight leader
/// finishes (N04). At most one exists per session: the play loop stops
/// reading S2C while parked, so retained memory is bounded to the single
/// frame already read from the backend socket. Parking instead of awaiting
/// inside the S2C arm keeps the loop polling C2S movement/ACKs and control
/// signals; exact ordering is preserved because the parked packet is
/// delivered (cache hit, live leader translation, or deadline fallback)
/// before any later S2C packet is read. If the session exits while parked
/// (disconnect/kick/switch), dropping it cancels the wait — the leader and
/// the cached flight are unaffected.
struct PendingS2cCacheWait {
    pkt_id: i32,
    body: Bytes,
    context: S2cFrameCacheContext,
    digest: u64,
    done_rx: tokio::sync::watch::Receiver<bool>,
    deadline: tokio::time::Instant,
}

/// Upper bound on a parked follower wait. Leader translation is bounded CPU
/// work with no awaits, so this only fires if a leader wedges; the follower
/// then translates live (one duplicate translation) instead of stalling
/// behind it forever.
const S2C_FLIGHT_WAIT_BOUND: Duration = Duration::from_secs(5);

enum S2cCacheAttempt {
    /// Packet delivered to the client (cache hit or leader translation).
    Handled,
    /// Cache bypassed: caller runs the normal live-translation path.
    LiveTranslate,
    /// Identical flight in progress elsewhere: park until it completes.
    WaitPending(PendingS2cCacheWait),
}

/// One non-awaiting attempt at delivering a cacheable S2C packet through the
/// single-flight frame cache. Never sleeps: a follower is returned as
/// [`S2cCacheAttempt::WaitPending`] for the play loop to park. Bounded
/// internal retries cover the race where a flight completes between `begin`
/// and subscription (the `watch` value is retained, so late subscribers
/// observe completion via `borrow()` instead of waiting forever).
#[allow(clippy::too_many_arguments)]
fn attempt_s2c_cache(
    state: &ProxyState,
    via: &mut ViaSession,
    client: &mut McConn,
    username: &str,
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
    pkt_id: i32,
    body: &Bytes,
    digest: u64,
    context: S2cFrameCacheContext,
    deadline: tokio::time::Instant,
) -> S2cCacheAttempt {
    for _ in 0..4 {
        match state
            .s2c_frame_cache
            .begin_with_digest(digest, &context, via.config.biome_map(), body)
        {
            S2cFrameCacheBegin::Hit(wire) => {
                client.enqueue_raw_wire_frame(&wire);
                return S2cCacheAttempt::Handled;
            }
            S2cFrameCacheBegin::Wait(done) => {
                let done_rx = done.subscribe();
                if *done_rx.borrow() {
                    // Flight already finished: retry immediately (hit, next
                    // leader, or bypass) instead of parking on a spent watch.
                    continue;
                }
                return S2cCacheAttempt::WaitPending(PendingS2cCacheWait {
                    pkt_id,
                    body: body.clone(),
                    context,
                    digest,
                    done_rx,
                    deadline,
                });
            }
            S2cFrameCacheBegin::Leader(guard) => {
                // No cache lock is held here: translate + compress freely.
                match via.translate_clientbound(Phase::Play, pkt_id, body) {
                    Ok(translated) if translated.len() == 1 => {
                        let wire = encode_packet_pre_cipher(
                            translated[0].0,
                            &translated[0].1,
                            context.threshold,
                            context.level,
                        );
                        client.enqueue_raw_wire_frame(&wire);
                        // Move (no clone) the same `Bytes` into the cache.
                        guard.complete(Some(wire));
                    }
                    Ok(translated) => {
                        guard.complete(None);
                        client.enqueue_packets_batch(&translated);
                    }
                    Err(e) => {
                        guard.complete(None);
                        tracing::warn!(
                            player = %username,
                            pkt_id,
                            src = %backend_ver,
                            dst = %client_ver,
                            body_len = body.len(),
                            hex_prefix = %format_hex_prefix(body, 64),
                            err = %e,
                            "S2C play packet translation error (dropped packet to keep session alive)"
                        );
                    }
                }
                return S2cCacheAttempt::Handled;
            }
            S2cFrameCacheBegin::Bypass => return S2cCacheAttempt::LiveTranslate,
        }
    }
    // Flights kept completing/restarting under us: give up on the cache for
    // this packet rather than spin; live translation is always correct.
    S2cCacheAttempt::LiveTranslate
}

/// Format a bounded lowercase hex prefix (at most `max_bytes` bytes) for
/// translation-error diagnostics without flooding logs.
fn format_hex_prefix(bytes: &[u8], max_bytes: usize) -> String {
    use std::fmt::Write as _;
    let n = bytes.len().min(max_bytes);
    let mut out = String::with_capacity(n * 2);
    for b in &bytes[..n] {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum TransferPolicyAction {
    SwitchServer(String),
    DropUnmatched(String),
    DropMalformed,
}

/// When `accepts-transfers = false`, allow backend Play `ClientboundTransfer`
/// packets whose host matches a configured `[forced-hosts]` route to perform
/// an internal proxy server switch instead of dropping the player transfer.
fn resolve_forced_host_transfer(cfg: &crate::config::ProxyConfig, body: &[u8]) -> TransferPolicyAction {
    let mut r = body;
    let Ok(host) = mc_protocol::read_utf8(&mut r, 32767) else {
        return TransferPolicyAction::DropMalformed;
    };
    let clean = crate::config::ProxyConfig::normalize_handshake_host(&host);
    if let Some(backends) = cfg.forced_route_for_host(&clean)
        && let Some(first) = backends.into_iter().next()
    {
        return TransferPolicyAction::SwitchServer(first);
    }
    TransferPolicyAction::DropUnmatched(clean)
}

/// Live translation for a parked cacheable packet whose flight wait timed
/// out. Login secure-chat stripping and Commands filtering cannot apply:
/// cacheable kinds are disjoint from every intercepted S2C id.
#[allow(clippy::too_many_arguments)]
fn live_translate_cacheable(
    via: &mut ViaSession,
    client: &mut McConn,
    username: &str,
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
    pkt_id: i32,
    body: &[u8],
) {
    match via.translate_clientbound(Phase::Play, pkt_id, body) {
        Ok(translated) => client.enqueue_packets_batch(&translated),
        Err(e) => tracing::warn!(
            player = %username,
            pkt_id,
            src = %backend_ver,
            dst = %client_ver,
            body_len = body.len(),
            hex_prefix = %format_hex_prefix(body, 64),
            err = %e,
            "S2C play packet translation error (dropped packet to keep session alive)"
        ),
    }
}

/// Correlate a translated disconnect with the last dig and backend ack,
/// without retaining positions, chat, identity, or arbitrary wire data.
#[derive(Default)]
struct DigTrace {
    last: Option<(Instant, i32, i32)>,
    ack: Option<i32>,
    last_backend_id: Option<i32>,
    recent_backend_ids: [i32; 8],
    recent_len: u8,
    recent_pos: u8,
}

impl DigTrace {
    fn note_backend_id(&mut self, id: i32) {
        self.last_backend_id = Some(id);
        let idx = (self.recent_pos as usize) % self.recent_backend_ids.len();
        self.recent_backend_ids[idx] = id;
        self.recent_pos = self.recent_pos.wrapping_add(1);
        if (self.recent_len as usize) < self.recent_backend_ids.len() {
            self.recent_len += 1;
        }
    }

    fn recent_ids(&self) -> Vec<i32> {
        let len = self.recent_len as usize;
        let cap = self.recent_backend_ids.len();
        let start = if len < cap {
            0
        } else {
            (self.recent_pos as usize) % cap
        };
        (0..len)
            .map(|i| self.recent_backend_ids[(start + i) % cap])
            .collect()
    }

    fn action(&mut self, now: Instant, mut body: &[u8], version: ProtocolVersion) {
        use beichen_via::wire::{read_i64, read_u8, read_varint};
        let Ok(action) = read_varint(&mut body) else { return };
        let dig = if version >= ProtocolVersion::V26_3 {
            matches!(action, 0 | 2 | 3)
        } else {
            matches!(action, 0..=2)
        };
        if !dig || read_i64(&mut body).is_err() || read_u8(&mut body).is_err() {
            return;
        }
        if let Ok(sequence) = read_varint(&mut body) {
            self.last = Some((now, action, sequence));
            self.ack = None;
            self.last_backend_id = None;
            self.recent_len = 0;
            self.recent_pos = 0;
        }
    }

    fn closed(&self, side: &'static str, version: ProtocolVersion) {
        self.closed_with_err(side, version, None);
    }

    fn closed_with_err(
        &self,
        side: &'static str,
        version: ProtocolVersion,
        err: Option<&anyhow::Error>,
    ) {
        let Some((at, action, sequence)) = self.last else { return };
        let elapsed = at.elapsed();
        if elapsed <= Duration::from_secs(5) {
            let recent = self.recent_ids();
            tracing::info!(
                side,
                protocol = version.protocol(),
                action,
                sequence,
                ack = ?self.ack,
                last_backend_id = ?self.last_backend_id,
                recent_backend_ids = ?recent,
                err = ?err.map(|e| e.to_string()),
                dig_age_ms = elapsed.as_millis() as u64,
                "translated session closed shortly after mining"
            );
        }
    }
}

/// Queue a proxy-injected S2C packet safely so it never interleaves inside an open
/// backend `BundleDelimiter` window.
#[inline]
fn enqueue_proxy_s2c_bundle_safe(
    client: &mut McConn,
    deferred_bundle_s2c: &mut Vec<(i32, Vec<u8>)>,
    in_s2c_bundle: bool,
    id: i32,
    body: Vec<u8>,
) {
    if in_s2c_bundle {
        if deferred_bundle_s2c.len() < 64 {
            deferred_bundle_s2c.push((id, body));
        }
    } else {
        client.enqueue_packet(id, &body);
    }
}

/// Close an open S2C `BundleDelimiter` (if any) and drain any deferred proxy-injected
/// S2C packets before transitioning out of Play (e.g. `StartConfiguration` or `Disconnect`).
#[inline]
fn close_s2c_bundle_if_open(
    client: &mut McConn,
    c_bundle: Option<i32>,
    in_s2c_bundle: &mut bool,
    deferred_bundle_s2c: &mut Vec<(i32, Vec<u8>)>,
) {
    if *in_s2c_bundle {
        if let Some(cid) = c_bundle {
            client.enqueue_packet(cid, &[]);
        }
        *in_s2c_bundle = false;
    }
    for (pid, pbody) in deferred_bundle_s2c.drain(..) {
        client.enqueue_packet(pid, &pbody);
    }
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
    session_id: u64,
    is_bedrock: bool,
    via: &mut ViaSession,
    ctrl_rx: &mut mpsc::UnboundedReceiver<PlayerControl>,
    active_resource_packs: &mut bool,
    welcome_sent: &mut bool,
    armed_restart: &mut Option<ArmedRestartLimbo>,
    cached_client_info: &mut Option<(ProtocolVersion, Vec<u8>)>,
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
    let b_bundle = maps.play_s2c(backend_ver, PlayClientbound::BundleDelimiter);
    let c_bundle = maps.play_s2c(client_ver, PlayClientbound::BundleDelimiter);
    // Raw backend ids of the provably pure broadcast kinds eligible for the S2C frame cache
    // (disjoint from every intercepted id above). Native-passthrough sessions never consult
    // this table (their packets take the passthrough branch), so skip even the one-time
    // mapping lookups for them; the dummy entries are unreachable on that path.
    let pure_s2c_ids: [(PlayClientbound, Option<i32>); 4] = if passthrough {
        std::array::from_fn(|_| (PlayClientbound::LevelChunkWithLight, None))
    } else {
        [
            PlayClientbound::LevelChunkWithLight,
            PlayClientbound::ChunksBiomes,
            PlayClientbound::LightUpdate,
            PlayClientbound::SectionBlocksUpdate,
        ]
        .map(|canon| (canon, maps.play_s2c(backend_ver, canon)))
    };

    let c_chat = maps.play_c2s(client_ver, PlayServerbound::Chat);
    let c_chat_session = maps.play_c2s(client_ver, PlayServerbound::ChatSessionUpdate);
    let c_action = maps.play_c2s(client_ver, PlayServerbound::PlayerAction);
    let b_block_ack = maps.play_s2c(backend_ver, PlayClientbound::BlockChangedAck);
    let mut dig = DigTrace::default();
    let c_chat_ack = maps.play_c2s(client_ver, PlayServerbound::ChatAck);
    let c_cmd = maps.play_c2s(client_ver, PlayServerbound::ChatCommand);
    let c_signed_cmd = maps.play_c2s(client_ver, PlayServerbound::ChatCommandSigned);
    let c_tab_complete = maps.play_c2s(client_ver, PlayServerbound::CommandSuggestion);
    let c_client_info = maps.play_c2s(client_ver, PlayServerbound::ClientInformation);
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
    // Live permission refresh: a backend (re)entry forgets this session's
    // vanish report (the new backend re-reports on join if still
    // vanished), and the loop below watches the permission cache
    // generation to re-announce command roots when a mid-session
    // LuckPerms change lands. The caches hold at most one Commands
    // packet: `last_commands_client` is the pre-filter client-format
    // body (re-filtered on refresh — never retranslated, so Via state
    // is untouched), `last_commands_sent` the filtered bytes last
    // written (the diff-before-send guard).
    // Owner-guarded by session id inside the cache: a replaced (stale)
    // connection clears only its OWN entry, never its replacement's.
    // Never resolve the owning id by username here — after a duplicate
    // login the registry lookup would return the replacement's id.
    state.perms.clear_hidden(uuid, session_id);
    let mut perm_timer = tokio::time::interval(Duration::from_secs(1));
    perm_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    perm_timer.tick().await;
    let mut last_perm_gen = state.perms.generation();
    let mut last_commands_client: Option<Vec<(i32, Bytes)>> = None;
    let mut last_commands_sent: Option<Vec<(i32, Bytes)>> = None;
    let mut last_client_rx = Instant::now();
    // Parked S2C single-flight follower (N04); see `PendingS2cCacheWait`.
    let mut pending_wait: Option<PendingS2cCacheWait> = None;

    let mut backend = backend;
    let mut seen_login = false;
    let mut deferred_pre_login_chat: Vec<PlayerControl> = Vec::new();
    // Track whether the backend has an open Play `BundleDelimiter` window on the client stream.
    // Proxy-injected S2C packets (chat, command refresh, tab suggestions) are deferred until
    // the closing `BundleDelimiter` so they never interleave mid-bundle.
    let mut in_s2c_bundle = false;
    let mut deferred_bundle_s2c: Vec<(i32, Vec<u8>)> = Vec::new();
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
            || Some(id) == c_client_info
    };

    // Authenticated edge client metadata -> backend (`beichen:client_meta`), once per
    // backend leg. The real pre-translation protocol + Bedrock/Floodgate origin,
    // HMAC-signed with the forwarding secret the backend verifies (`tcp_info_secret`,
    // falling back to the same Velocity secret). This write originates on the trusted
    // proxy->backend leg only: client-sent frames on this channel are reserved and
    // dropped by `inspect_c2s_custom_payload` in every phase (config + play,
    // translated and raw-passthrough alike), so a client can neither forge nor
    // replay another session's signed meta through the proxy. No secret (legacy
    // forwarding only) -> send nothing; the backend falls back to its handshake.
    if !fwd_secret.is_empty()
        && let Some(cp_id) = b_c2s_custom_payload
    {
        let meta = build_edge_client_meta(client_ver, is_bedrock, passthrough);
        let signed = encode_client_meta_payload(&meta, &fwd_secret);
        let mut body = Vec::with_capacity(CLIENT_META_CHANNEL.len() + signed.len() + 8);
        mc_protocol::write_utf8(&mut body, CLIENT_META_CHANNEL, 32767);
        body.extend_from_slice(&signed);
        backend.enqueue_packet(cp_id, &body);
    }

    loop {
        let has_pending_wait = pending_wait.is_some();
        let pending_deadline = pending_wait
            .as_ref()
            .map(|p| p.deadline)
            .unwrap_or_else(tokio::time::Instant::now);
        // While a follower packet is parked, later S2C packets must not be
        // read ahead of it (exact ordering); C2S/control stay ungated.
        let allow_s2c_read = !has_pending_wait && !client.write_backpressured();
        let allow_c2s_read = !backend.write_backpressured();
        tokio::select! {
            // 1. External control signals (/send, /alert, /ban, /kick, /skin, ConnectOther, duplicate kick)
            Some(ctrl) = ctrl_rx.recv() => {
                match ctrl {
                    PlayerControl::SwitchServer(target) => {
                        close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                        let _ = client.flush_all_pending().await;
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::SwitchTo(target));
                    }
                    PlayerControl::SendSystemChat(msg) => {
                        if seen_login {
                            if let Some((id, body)) = encode_system_chat_packet(state, client_ver, &msg) {
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                            }
                        } else if deferred_pre_login_chat.len() < 64 {
                            deferred_pre_login_chat.push(PlayerControl::SendSystemChat(msg));
                        }
                    }
                    PlayerControl::SendFormattedChat(msg) => {
                        if seen_login {
                            if let Some((id, body)) = encode_formatted_system_chat_packet(state, client_ver, &msg) {
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                            }
                        } else if deferred_pre_login_chat.len() < 64 {
                            deferred_pre_login_chat.push(PlayerControl::SendFormattedChat(msg));
                        }
                    }
                    PlayerControl::SendRawJsonChat(raw_json) => {
                        if seen_login {
                            if let Some((id, body)) = encode_raw_json_system_chat_packet(client_ver, &raw_json) {
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                            }
                        } else if deferred_pre_login_chat.len() < 64 {
                            deferred_pre_login_chat.push(PlayerControl::SendRawJsonChat(raw_json));
                        }
                    }
                    PlayerControl::Kick(reason) => {
                        close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::Kicked(reason));
                    }
                    PlayerControl::LogoutToLimbo => {
                        close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                        let _ = client.flush_all_pending().await;
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::LogoutToLimbo);
                    }
                    PlayerControl::RefreshSkin(props) => {
                        close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                        let _ = client.flush_all_pending().await;
                        backend.shutdown().await;
                        return Ok(PlayLoopExit::RefreshSkin(props));
                    }
                    PlayerControl::ForwardPluginMessage { channel, payload } => {
                        if payload.len() > MAX_BUNGEE_C2S_PAYLOAD {
                            tracing::warn!(
                                channel = %channel,
                                len = payload.len(),
                                max = MAX_BUNGEE_C2S_PAYLOAD,
                                "dropping oversized forwarded C2S plugin message"
                            );
                        } else if let Some(cp_id) = b_c2s_custom_payload {
                            let mut msg = Vec::with_capacity(channel.len() + payload.len() + 8);
                            mc_protocol::write_utf8(&mut msg, &channel, 32767);
                            msg.extend_from_slice(&payload);
                            backend.enqueue_packet(cp_id, &msg);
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
                    backend.enqueue_packet(cp_id, &body);
                    state.metrics.tcp_info_frames_sent.fetch_add(1, Ordering::Relaxed);
                }
            }

            // 2a. Live permission refresh: the cache generation only
            // moves on a real LuckPerms sync/reload, so sessions pay one
            // atomic load per second and re-filter at most one cached
            // Commands packet per change — sent only when the filtered
            // bytes actually differ (never a per-second full tree, never
            // a retranslation: the cached bodies are already in client
            // format, so Via state is untouched).
            _ = perm_timer.tick() => {
                let generation = state.perms.generation();
                if generation != last_perm_gen {
                    last_perm_gen = generation;
                    if let Some(client_bodies) = last_commands_client.as_ref().filter(|b| !b.is_empty()) {
                        let bypass = state.perms.has_permission(uuid, username, &plhide_cfg.bypass_permission);
                        let user_groups = state.perms.user_groups(uuid, username);
                        let announced = announced_proxy_commands(state, server_name, uuid, username);
                        let mut refreshed: Vec<(i32, Bytes)> = Vec::with_capacity(client_bodies.len());
                        for (tid, body) in client_bodies {
                            let sent = filter_commands_packet_for(
                                body,
                                client_ver,
                                &plhide_cfg,
                                &user_groups,
                                bypass,
                                announce_cmds,
                                &announced,
                            )
                            .map(Bytes::from)
                            .unwrap_or_else(|| body.clone());
                            refreshed.push((*tid, sent));
                        }
                        if last_commands_sent.as_ref() != Some(&refreshed) {
                            // Queue, never drain: a synchronous flush here
                            // would park the whole select loop until a slow
                            // or stalled client reader empties its socket
                            // buffer, starving every C2S packet behind it.
                            // The queued bytes flush from the client
                            // `poll_io` arm on write readiness (in exact
                            // queue order behind everything already
                            // pending), and a write failure there still
                            // surfaces as a client disconnect.
                            for (tid, body) in &refreshed {
                                enqueue_proxy_s2c_bundle_safe(
                                    client,
                                    &mut deferred_bundle_s2c,
                                    in_s2c_bundle,
                                    *tid,
                                    body.to_vec(),
                                );
                            }
                            last_commands_sent = Some(refreshed);
                        }
                    }
                }
            }

            // 2b. Parked S2C cache follower (N04): the single-flight leader
            // finished — deliver the parked packet now. C2S and control were
            // polled normally while parked; S2C reads stayed gated above so
            // this packet keeps its exact place in the outbound order.
            _wait_done = async {
                match pending_wait.as_mut() {
                    Some(p) => {
                        let _ = p.done_rx.changed().await;
                    }
                    None => std::future::pending().await,
                }
            }, if has_pending_wait => {
                let parked = pending_wait.take().expect("guarded by has_pending_wait");
                match attempt_s2c_cache(
                    state,
                    via,
                    client,
                    username,
                    backend_ver,
                    client_ver,
                    parked.pkt_id,
                    &parked.body,
                    parked.digest,
                    parked.context,
                    parked.deadline,
                ) {
                    S2cCacheAttempt::Handled => {}
                    S2cCacheAttempt::LiveTranslate => live_translate_cacheable(
                        via,
                        client,
                        username,
                        backend_ver,
                        client_ver,
                        parked.pkt_id,
                        &parked.body,
                    ),
                    S2cCacheAttempt::WaitPending(new_parked) => {
                        pending_wait = Some(new_parked);
                    }
                }
            }

            // 2c. Parked follower deadline (N04): leader wedged — translate
            // live once instead of stalling this session's S2C forever.
            _ = tokio::time::sleep_until(pending_deadline), if has_pending_wait => {
                let parked = pending_wait.take().expect("guarded by has_pending_wait");
                tracing::warn!(
                    player = %username,
                    pkt_id = parked.pkt_id,
                    "S2C cache follower wait exceeded bound; translating live"
                );
                live_translate_cacheable(
                    via,
                    client,
                    username,
                    backend_ver,
                    client_ver,
                    parked.pkt_id,
                    &parked.body,
                );
            }

            // 3. Backend -> Client packets + non-blocking C2S flush (full-duplex).
            // Keep flushing queued C2S bytes even while S2C reads are gated on a parked
            // single-flight follower (N04) or client backpressure; `allow_s2c_read`
            // guarantees no subsequent S2C frame is read out of order.
            b_res = backend.poll_io_mode(allow_s2c_read, raw_passthrough), if allow_s2c_read || backend.has_pending_writes() => {
                let first_frame = match b_res {
                    Ok(crate::framing::ConnIoEvent::Flushed) => continue,
                    Ok(crate::framing::ConnIoEvent::Frame(Some(f))) => f,
                    Ok(crate::framing::ConnIoEvent::Frame(None)) => {
                        dig.closed("backend_eof", client_ver);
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
                        dig.closed("backend_io", client_ver);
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
                        let fid = frame.id.expect("raw_passthrough peeks S2C packet id");
                        if !is_s2c_intercepted(fid) {
                            client.enqueue_raw_wire_frame(&frame.wire_frame);
                            if Some(fid) == b_bundle {
                                in_s2c_bundle = !in_s2c_bundle;
                                if !in_s2c_bundle && !deferred_bundle_s2c.is_empty() {
                                    for (pid, pbody) in deferred_bundle_s2c.drain(..) {
                                        client.enqueue_packet(pid, &pbody);
                                    }
                                }
                            }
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
                if !passthrough {
                    dig.note_backend_id(pkt.id);
                    if Some(pkt.id) == b_block_ack {
                        dig.ack = beichen_via::wire::read_varint(&mut pkt.body.as_ref()).ok();
                    }
                }

                // Intercept backend Play Disconnect:
                // 1. Silent client / keepalive timeout -> ClientTimedOut (skip failover / Limbo)
                // 2. Shutdown / restart reason -> BackendDropped (enter Restart-Limbo)
                // 3. Explicit player kick (ban, whitelist, /kick, anticheat) -> pass through cleanly!
                if Some(pkt.id) == b_disconnect {
                    dig.closed("backend_disconnect", client_ver);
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

                // Enforce `advanced.accepts-transfers` policy on Play ClientboundTransfer.
                // Hosts matching configured `[forced-hosts]` route internally via SwitchServer
                // instead of dropping the player transfer silently.
                if Some(pkt.id) == b_transfer && !accepts_transfers {
                    let transfer_action = resolve_forced_host_transfer(&state.config.read(), &pkt.body);
                    match transfer_action {
                        TransferPolicyAction::SwitchServer(target) => {
                            tracing::info!(
                                player = %username,
                                target = %target,
                                "redirecting Play ClientboundTransfer to forced-host backend"
                            );
                            close_s2c_bundle_if_open(
                                client,
                                c_bundle,
                                &mut in_s2c_bundle,
                                &mut deferred_bundle_s2c,
                            );
                            let _ = client.flush_all_pending().await;
                            backend.shutdown().await;
                            return Ok(PlayLoopExit::SwitchTo(target));
                        }
                        TransferPolicyAction::DropUnmatched(host) => {
                            tracing::warn!(
                                player = %username,
                                host = %host,
                                "dropped Play ClientboundTransfer (accepts-transfers = false; unmatched forced-host)"
                            );
                            continue;
                        }
                        TransferPolicyAction::DropMalformed => {
                            tracing::warn!(
                                player = %username,
                                "dropped malformed Play ClientboundTransfer (accepts-transfers = false)"
                            );
                            continue;
                        }
                    }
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
                                        close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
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
                        // Backend-reported vanish state (`beichen:vanish`, payload
                        // `<uuid>|1` / `<uuid>|0`): bound to THIS session's player
                        // only — reports naming anyone else are ignored, and the
                        // C2S direction is reserved-dropped (see
                        // `is_proxy_reserved_c2s_channel`), so clients can never
                        // forge vanish state. Consumed here, never forwarded.
                        // The report is applied under THIS connection's owning
                        // session id, and only while that session is still the
                        // registered one for the username: a replaced (stale)
                        // connection whose backend re-reports late must not bind
                        // its state to the replacement session that a by-name
                        // registry lookup would now return.
                        if channel == VANISH_CHANNEL {
                            if let Ok(payload) = std::str::from_utf8(r)
                                && let Some((raw_uuid, verb)) = payload.split_once('|')
                                && let Ok(subject) = Uuid::parse_str(raw_uuid.trim())
                                && subject == uuid
                                && state
                                    .find_player(username)
                                    .is_some_and(|p| p.session_id == session_id)
                            {
                                match verb.trim() {
                                    "1" => state.perms.set_hidden(uuid, session_id),
                                    "0" => state.perms.set_visible(uuid, session_id),
                                    _ => {}
                                }
                            }
                            continue;
                        }
                        if bungee_enabled && (channel == BUNGEECORD_CHANNEL || channel == "BungeeCord") {
                            match handle_bungee_plugin_message(state, username, uuid, peer, server_name, r) {
                                BungeeAction::None => {}
                                BungeeAction::SwitchSelf(target) => {
                                    close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                                    let _ = client.flush_all_pending().await;
                                    backend.shutdown().await;
                                    return Ok(PlayLoopExit::SwitchTo(target));
                                }
                                BungeeAction::KickSelf(reason) => {
                                    close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                                    backend.shutdown().await;
                                    return Ok(PlayLoopExit::Kicked(reason));
                                }
                                BungeeAction::ReplyToBackend(reply_bytes) => {
                                    if reply_bytes.len() > MAX_BUNGEE_C2S_PAYLOAD {
                                        tracing::warn!(
                                            channel = %channel,
                                            len = reply_bytes.len(),
                                            max = MAX_BUNGEE_C2S_PAYLOAD,
                                            "dropping oversized BungeeCord reply exceeding C2S CustomPayload limit"
                                        );
                                    } else if let Some(cp_id) = b_c2s_custom_payload {
                                        let mut msg = Vec::with_capacity(channel.len() + reply_bytes.len() + 8);
                                        mc_protocol::write_utf8(&mut msg, &channel, 32767);
                                        msg.extend_from_slice(&reply_bytes);
                                        backend.enqueue_packet(cp_id, &msg);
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
                            // Queued like the translated branch above: never
                            // synchronously drain the client socket inside
                            // the play select loop (a stalled reader would
                            // starve C2S). Write errors still surface from
                            // the client `poll_io` arm as a disconnect.
                            client.enqueue_packet(disguised_id, &disguised_body);
                        }
                        if let Some(ack_id) = b_c2s_chat_ack {
                            let mut ack_body = Vec::with_capacity(2);
                            VarInt(1).encode(&mut ack_body);
                            backend.enqueue_packet(ack_id, &ack_body);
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
                        client.enqueue_packet(pkt.id, &stripped);
                    } else if Some(pkt.id) == b_commands {
                        let bypass = state.perms.has_permission(uuid, username, &plhide_cfg.bypass_permission);
                        let user_groups = state.perms.user_groups(uuid, username);
                        let announced = announced_proxy_commands(state, server_name, uuid, username);
                        last_commands_client = Some(vec![(pkt.id, pkt.body.clone())]);
                        if let Some(filtered) = filter_commands_packet_for(
                            &pkt.body,
                            client_ver,
                            &plhide_cfg,
                            &user_groups,
                            bypass,
                            announce_cmds,
                            &announced,
                        ) {
                            last_commands_sent = Some(vec![(pkt.id, Bytes::copy_from_slice(&filtered))]);
                            client.enqueue_packet(pkt.id, &filtered);
                        } else {
                            last_commands_sent = last_commands_client.clone();
                            client.enqueue_packet(pkt.id, &pkt.body);
                        }
                    } else {
                        client.enqueue_packet(pkt.id, &pkt.body);
                    }
                } else {
                    state.metrics.packets_translated.fetch_add(1, Ordering::Relaxed);
                    // Pure *bulk* broadcast packets reuse the cross-session cache of translated,
                    // compressed, PRE-cipher wire frames. The cache key is the exact context
                    // those translators read (versions + raw id, sections, min_y, full biome-map
                    // content, recipient threshold+level, full input body), bucketed by a keyed
                    // digest computed before any lock; exact equality decides sharing. Tiny
                    // packets and ineligible kinds (every single `BlockUpdate`) skip the cache
                    // entirely — see `is_pure_cacheable_s2c` / `s2c_cache_worth_it` — because
                    // hashing would cost more than translating.
                    // Hits enqueue through the usual per-connection encrypting queue, so wire
                    // bytes, metrics and backpressure behave exactly as the live path. Login
                    // secure-chat stripping and Commands filtering can never apply here
                    // (disjoint packet ids).
                    let cacheable = !is_s2c_intercepted(pkt.id)
                        && pure_s2c_ids.iter().any(|&(canon, id)| {
                            id == Some(pkt.id)
                                && is_pure_cacheable_s2c(canon)
                                && s2c_cache_worth_it(canon, pkt.body.len(), client.compression_threshold())
                        });
                    let mut cache_handled = false;
                    if cacheable {
                        let context = S2cFrameCacheContext {
                            backend_ver,
                            client_ver,
                            src_packet_id: pkt.id,
                            sections: via.play.sections(),
                            min_y: via.play.min_y(),
                            threshold: client.compression_threshold(),
                            level: client.compression_level(),
                        };
                        let biome_map = via.config.biome_map();
                        // Keyed digest before the cache lock; computed once here and reused
                        // across single-flight retries instead of re-hashing this body.
                        let digest =
                            state.s2c_frame_cache.s2c_frame_digest(&context, biome_map, &pkt.body);
                        // Non-blocking single attempt (N04): hits/leaders deliver
                        // now, bypasses fall through to live translation below,
                        // and followers park in `pending_wait` — the select loop
                        // keeps polling C2S/control instead of awaiting the
                        // leader here. `pkt.body` is borrowed as a slice for the
                        // attempt (a parked follower holds one `Bytes` refcount
                        // clone), so the cache never pins the parent decoder
                        // frame's backing through this packet.
                        match attempt_s2c_cache(
                            state,
                            via,
                            client,
                            username,
                            backend_ver,
                            client_ver,
                            pkt.id,
                            &pkt.body,
                            digest,
                            context,
                            tokio::time::Instant::now() + S2C_FLIGHT_WAIT_BOUND,
                        ) {
                            S2cCacheAttempt::Handled => cache_handled = true,
                            S2cCacheAttempt::LiveTranslate => {}
                            S2cCacheAttempt::WaitPending(parked) => {
                                pending_wait = Some(parked);
                                cache_handled = true;
                            }
                        }
                    }
                    if !cache_handled {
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
                                    // Pre-filter client-format bodies, cached for
                                    // permission-refresh re-filtering only (the
                                    // translated bodies are never retranslated).
                                    last_commands_client = Some(
                                        translated
                                            .iter()
                                            .filter(|(tid, _)| Some(*tid) == c_commands)
                                            .map(|(tid, body)| (*tid, Bytes::copy_from_slice(body)))
                                            .collect(),
                                    );
                                    for (tid, tbody) in &mut translated {
                                        if Some(*tid) == c_commands
                                            && let Some(filtered) = filter_commands_packet_for(
                                                tbody,
                                                client_ver,
                                                &plhide_cfg,
                                                &user_groups,
                                                bypass,
                                                announce_cmds,
                                                &announced_proxy_commands(state, server_name, uuid, username),
                                            )
                                        {
                                            *tbody = filtered;
                                        }
                                    }
                                    last_commands_sent = Some(
                                        translated
                                            .iter()
                                            .filter(|(tid, _)| Some(*tid) == c_commands)
                                            .map(|(tid, body)| (*tid, Bytes::copy_from_slice(body)))
                                            .collect(),
                                    );
                                }
                                client.enqueue_packets_batch(&translated);
                                let pending_backend = via.drain_pending_backend_play_packets();
                                if !pending_backend.is_empty() {
                                    backend.enqueue_packets_batch(&pending_backend);
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    player = %username,
                                    pkt_id = pkt.id,
                                    src = %backend_ver,
                                    dst = %client_ver,
                                    body_len = pkt.body.len(),
                                    hex_prefix = %format_hex_prefix(&pkt.body, 64),
                                    err = %e,
                                    "S2C play packet translation error (dropped packet to keep session alive)"
                                );
                            }
                        }
                    }
                }

                // Track S2C BundleDelimiter boundaries on non-raw-passthrough packets and flush
                // any deferred proxy-injected S2C packets right after a closing delimiter.
                if Some(pkt.id) == b_bundle {
                    in_s2c_bundle = !in_s2c_bundle;
                    if !in_s2c_bundle && !deferred_bundle_s2c.is_empty() {
                        for (pid, pbody) in deferred_bundle_s2c.drain(..) {
                            client.enqueue_packet(pid, &pbody);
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
                                enqueue_system_chat(state, client, client_ver, &msg);
                            }
                            PlayerControl::SendFormattedChat(msg) => {
                                enqueue_formatted_system_chat(state, client, client_ver, &msg);
                            }
                            PlayerControl::SendRawJsonChat(raw_json) => {
                                enqueue_raw_json_system_chat(client, client_ver, &raw_json);
                            }
                            _ => {}
                        }
                    }
                }

                // AuthMe-style `welcome-messages` / `welcome.txt` delivered once on initial backend join!
                if is_backend_login && !*welcome_sent {
                    *welcome_sent = true;
                    deliver_welcome_messages(state, client, client_ver, username, server_name, peer);
                }
            }

            // 4. Client -> Backend packets + non-blocking S2C flush (full-duplex)
            c_res = client.poll_io_mode(allow_c2s_read, raw_passthrough) => {
                let first_frame = match c_res {
                    Ok(crate::framing::ConnIoEvent::Flushed) => continue,
                    Ok(crate::framing::ConnIoEvent::Frame(Some(f))) => f,
                    Ok(crate::framing::ConnIoEvent::Frame(None)) => {
                        dig.closed("client_eof", client_ver);
                        return Ok(PlayLoopExit::ClientDisconnected);
                    }
                    Err(e) => {
                        dig.closed_with_err("client_io", client_ver, Some(&e));
                        tracing::debug!(
                            player = %username,
                            protocol = client_ver.protocol(),
                            err = %e,
                            "client socket I/O closed during play"
                        );
                        return Ok(PlayLoopExit::ClientDisconnected);
                    }
                };
                last_client_rx = Instant::now();

                let mut pending_frame = Some(first_frame);
                if raw_passthrough {
                    let mut burst_count = 0u64;
                    while let Some(frame) = pending_frame.take() {
                        if !is_c2s_intercepted(frame.id.expect("raw_passthrough peeks C2S packet id")) {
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
                    dig.closed("client_frame", client_ver);
                    return Ok(PlayLoopExit::ClientDisconnected);
                };
                if !passthrough && Some(pkt.id) == c_action {
                    dig.action(last_client_rx, &pkt.body, client_ver);
                }

                if Some(pkt.id) == c_client_info {
                    crate::limbo::cache_client_info(cached_client_info, client_ver, &pkt.body);
                }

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
                    let mut tr = pkt.body.as_ref();
                    if let (Ok(tx_id), Ok(cmd_input)) = (
                        VarInt::decode(&mut tr).map(|v| v.0),
                        mc_protocol::read_utf8(&mut tr, 32500),
                    ) {
                        if !tab_limiter.allow() {
                            // Over the limit: answer this request id with an empty
                            // result instead of dropping it silently — a dropped
                            // response leaves the client's completion state hanging
                            // until the next keystroke, while an empty answer lets
                            // typing recover immediately once the window clears.
                            // Guard with `!client.write_backpressured()` so a stalled
                            // client flooding tab-complete cannot grow `write_buf`
                            // unboundedly. The limit itself is unchanged (C06).
                            if !client.write_backpressured()
                                && let Some(sugg_id) =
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
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, sugg_id, out);
                            }
                            continue;
                        }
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
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, sugg_id, out);
                            }
                            continue;
                        }
                        if let Some((start, length, suggestions)) =
                            complete_proxy_command(state, uuid, username, server_name, &cmd_input)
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
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, sugg_id, out);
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
                    let notice = state.bans.format_mute_notice(&mute, now_millis());
                    if let Some((id, body)) = encode_formatted_system_chat_packet(state, client_ver, &notice) {
                        enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                    }
                    continue;
                }

                // Intercept commands: rate-limit -> mute command check -> PlHide -> proxy/auth/ban commands!
                if Some(pkt.id) == c_cmd || Some(pkt.id) == c_signed_cmd {
                    if !cmd_limiter.allow() {
                        if !client.write_backpressured()
                            && let Some((id, body)) = encode_formatted_system_chat_packet(
                                state,
                                client_ver,
                                "&c[北辰] &7Estás enviando comandos demasiado rápido / Sending commands too fast.",
                            )
                        {
                            enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                        }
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
                            let notice = state.bans.format_mute_notice(&mute, now_millis());
                            if let Some((id, body)) = encode_formatted_system_chat_packet(state, client_ver, &notice) {
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                            }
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
                            if let Some((id, body)) = encode_formatted_system_chat_packet(state, client_ver, "&cUnknown or incomplete command.") {
                                enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                            }
                            continue;
                        }

                        match try_handle_proxy_command(state, uuid, username, peer.ip(), server_name, &cmd_line).await {
                            CommandOutcome::PassToBackend => {}
                            CommandOutcome::Handled(lines) => {
                                for line in lines {
                                    if let Some((id, body)) = encode_formatted_system_chat_packet(state, client_ver, &line) {
                                        enqueue_proxy_s2c_bundle_safe(client, &mut deferred_bundle_s2c, in_s2c_bundle, id, body);
                                    }
                                }
                                continue;
                            }
                            CommandOutcome::SwitchServer { target, message } => {
                                close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                                enqueue_formatted_system_chat(state, client, client_ver, &message);
                                let _ = client.flush_all_pending().await;
                                backend.shutdown().await;
                                return Ok(PlayLoopExit::SwitchTo(target));
                            }
                            CommandOutcome::RefreshSkin { properties, messages } => {
                                close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                                for line in messages {
                                    enqueue_formatted_system_chat(state, client, client_ver, &line);
                                }
                                let _ = client.flush_all_pending().await;
                                backend.shutdown().await;
                                return Ok(PlayLoopExit::RefreshSkin(properties));
                            }
                            CommandOutcome::Kick { messages, reason } => {
                                close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                                for line in messages {
                                    enqueue_formatted_system_chat(state, client, client_ver, &line);
                                }
                                let _ = client.flush_all_pending().await;
                                backend.shutdown().await;
                                return Ok(PlayLoopExit::Kicked(reason));
                            }
                            CommandOutcome::LogoutToLimbo { messages } => {
                                close_s2c_bundle_if_open(client, c_bundle, &mut in_s2c_bundle, &mut deferred_bundle_s2c);
                                for line in messages {
                                    enqueue_formatted_system_chat(state, client, client_ver, &line);
                                }
                                let _ = client.flush_all_pending().await;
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
                        backend.enqueue_packet(b_cmd_id, &unsigned_body);
                        continue;
                    }
                    if Some(pkt.id) == c_chat
                        && let Some(stripped) = strip_serverbound_chat(&pkt.body, client_ver)
                    {
                        if passthrough {
                            state.metrics.packets_passthrough.fetch_add(1, Ordering::Relaxed);
                            backend.enqueue_packet(pkt.id, &stripped);
                        } else {
                            state.metrics.packets_translated.fetch_add(1, Ordering::Relaxed);
                            if let Ok(translated) =
                                via.translate_serverbound(Phase::Play, pkt.id, &stripped)
                            {
                                backend.enqueue_packets_batch(&translated);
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
                            for (cid, cbody) in via.drain_pending_client_play_packets() {
                                enqueue_proxy_s2c_bundle_safe(
                                    client,
                                    &mut deferred_bundle_s2c,
                                    in_s2c_bundle,
                                    cid,
                                    cbody,
                                );
                            }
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

fn deliver_welcome_messages(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    username: &str,
    server_name: &str,
    peer: SocketAddr,
) {
    let templates = state.welcome_templates.read().clone();
    if templates.is_empty() {
        return;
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
        return;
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
            enqueue_formatted_system_chat(state, client, client_ver, line);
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
            enqueue_formatted_system_chat(state, client, client_ver, line);
        }
    }
}

async fn send_login_disconnect(client: &mut McConn, reason: &str) -> Result<()> {
    let json = crate::status::minimessage_to_component_json(reason).to_string();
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
        let tag = crate::status::formatted_text_to_nbt(reason);
        let mut b = Vec::with_capacity(reason.len() + 32);
        beichen_via::text::write_normalized_text_ver(&mut b, &tag, ver);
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
        let tag = crate::status::formatted_text_to_nbt(reason);
        let mut b = Vec::with_capacity(reason.len() + 32);
        beichen_via::text::write_normalized_text_ver(&mut b, &tag, ver);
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
    fn dig_trace_distinguishes_legacy_stop_from_drop_and_ignores_truncation() {
        let mut dig = DigTrace::default();
        let now = Instant::now();
        let mut body = [2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0x80, 1];
        dig.action(now, &body, ProtocolVersion::V1_21_4);
        body[0] = 3;
        dig.action(now, &body, ProtocolVersion::V1_21_4);
        dig.action(now, &body[..11], ProtocolVersion::V26_4);
        assert_eq!(dig.last, Some((now, 2, 128)));
        dig.ack = Some(128);
        dig.note_backend_id(7);
        dig.note_backend_id(55);
        dig.note_backend_id(86);
        assert_eq!(dig.recent_ids(), vec![7, 55, 86]);
        body[10] = 0x81;
        dig.action(now, &body, ProtocolVersion::V26_4);
        assert_eq!(dig.last, Some((now, 3, 129)));
        assert_eq!((dig.ack, dig.last_backend_id), (None, None));
        assert!(dig.recent_ids().is_empty());
        for id in 0..12 {
            dig.note_backend_id(id);
        }
        assert_eq!(dig.recent_ids(), vec![4, 5, 6, 7, 8, 9, 10, 11]);
    }

    #[test]
    fn pure_cacheable_s2c_classification() {
        for canon in [
            PlayClientbound::LevelChunkWithLight,
            PlayClientbound::ChunksBiomes,
            PlayClientbound::LightUpdate,
            PlayClientbound::SectionBlocksUpdate,
        ] {
            assert!(is_pure_cacheable_s2c(canon), "{canon:?} must be cacheable");
        }
        for canon in [
            PlayClientbound::BlockUpdate,
            PlayClientbound::Login,
            PlayClientbound::Commands,
            PlayClientbound::Disconnect,
            PlayClientbound::CustomPayload,
            PlayClientbound::PlayerChat,
            PlayClientbound::ResourcePackPush,
        ] {
            assert!(
                !is_pure_cacheable_s2c(canon),
                "{canon:?} must bypass the cache"
            );
        }
    }

    #[test]
    fn s2c_cache_worth_gate_skips_tiny_and_block_updates_preserves_bulk() {
        // BlockUpdate is not cache-eligible at all, so never worth hashing/probing,
        // at any size a real single-block update takes (~11 bytes) or in general.
        assert!(!s2c_cache_worth_it(
            PlayClientbound::BlockUpdate,
            11,
            Some(256)
        ));
        assert!(!s2c_cache_worth_it(PlayClientbound::BlockUpdate, 11, None));
        assert!(!s2c_cache_worth_it(
            PlayClientbound::BlockUpdate,
            8192,
            Some(256)
        ));
        // Tiny bodies of every preserving kind skip cache work entirely.
        for canon in [
            PlayClientbound::LevelChunkWithLight,
            PlayClientbound::ChunksBiomes,
            PlayClientbound::LightUpdate,
            PlayClientbound::SectionBlocksUpdate,
        ] {
            assert!(
                !s2c_cache_worth_it(canon, 64, Some(256)),
                "{canon:?} tiny must skip"
            );
            assert!(
                !s2c_cache_worth_it(canon, 64, None),
                "{canon:?} tiny must skip"
            );
        }
        // Bulk bodies keep caching across compressed and uncompressed framing.
        assert!(s2c_cache_worth_it(
            PlayClientbound::LevelChunkWithLight,
            512,
            Some(256)
        ));
        assert!(s2c_cache_worth_it(
            PlayClientbound::LevelChunkWithLight,
            1024,
            None
        ));
        assert!(!s2c_cache_worth_it(
            PlayClientbound::LevelChunkWithLight,
            511,
            Some(256)
        ));
        for canon in [
            PlayClientbound::ChunksBiomes,
            PlayClientbound::LightUpdate,
            PlayClientbound::SectionBlocksUpdate,
        ] {
            assert!(
                s2c_cache_worth_it(canon, 1024, Some(256)),
                "{canon:?} bulk must cache"
            );
            assert!(
                s2c_cache_worth_it(canon, 2048, None),
                "{canon:?} bulk uncompressed must cache"
            );
            assert!(
                !s2c_cache_worth_it(canon, 1023, Some(256)),
                "{canon:?} below bulk min must skip"
            );
            assert!(
                !s2c_cache_worth_it(canon, 2047, None),
                "{canon:?} below uncompressed min must skip"
            );
        }
        // Non-pure kinds are never worth it regardless of size.
        assert!(!s2c_cache_worth_it(
            PlayClientbound::Login,
            1 << 20,
            Some(256)
        ));
    }

    #[test]
    fn cached_frame_matches_fresh_translation_across_sessions() {
        let Ok(maps) = ViaMappings::try_multi_version() else {
            eprintln!("skipping test: optional runtime `via/mappings.bin.zlib` not present");
            return;
        };
        use crate::state::S2cFrameCache;
        let src_id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::BlockUpdate)
            .expect("26.4 BlockUpdate id");
        let mut body = Vec::new();
        body.extend_from_slice(&123_456_789i64.to_be_bytes());
        VarInt(42).encode(&mut body);

        let translate_fresh = |via: &mut ViaSession| {
            let translated = via
                .translate_clientbound(Phase::Play, src_id, &body)
                .expect("BlockUpdate translation");
            assert_eq!(translated.len(), 1);
            encode_packet_pre_cipher(translated[0].0, &translated[0].1, Some(256), 2)
        };
        let context = |via: &ViaSession| S2cFrameCacheContext {
            backend_ver: via.backend_ver,
            client_ver: via.client_ver,
            src_packet_id: src_id,
            sections: via.play.sections(),
            min_y: via.play.min_y(),
            threshold: Some(256),
            level: 2,
        };

        // Session 1 (leader): fresh translation framed pre-cipher and cached.
        let mut via1 = ViaSession::new(ProtocolVersion::V1_21_11, ProtocolVersion::V26_4);
        let wire1 = translate_fresh(&mut via1);
        let cache = S2cFrameCache::default();
        match cache.begin(&context(&via1), via1.config.biome_map(), &body) {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(Some(wire1.clone())),
            _ => panic!("first session must lead the cache flight"),
        }

        // Session 2: identical exact context must hit byte-identical wire bytes, equal to
        // framing its own fresh translation.
        let mut via2 = ViaSession::new(ProtocolVersion::V1_21_11, ProtocolVersion::V26_4);
        let wire2 = translate_fresh(&mut via2);
        assert_eq!(wire1, wire2);
        match cache.begin(&context(&via2), via2.config.biome_map(), &body) {
            S2cFrameCacheBegin::Hit(wire) => assert_eq!(wire, wire2),
            _ => panic!("second session with identical context must hit"),
        }

        // A different biome-map content (server switch / datapack registry change) must miss.
        via2.config
            .dynamic_maps
            .insert("minecraft:worldgen/biome".to_owned(), vec![3, 1, 4]);
        match cache.begin(&context(&via2), via2.config.biome_map(), &body) {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(None),
            _ => panic!("changed biome map must miss"),
        }
    }

    /// Regression test (H1 / N04): while a translated session is parked waiting
    /// on an in-flight S2C cache leader (`has_pending_wait == true`), C2S
    /// movement and `ChunkBatchReceived` ACKs sent by the client must flush to
    /// the backend TCP socket immediately BEFORE the S2C flight finishes, while
    /// subsequent S2C packets stay strictly ordered behind the parked packet.
    #[tokio::test]
    async fn parked_s2c_follower_flushes_c2s_and_preserves_s2c_order() {
        let Ok(maps) = ViaMappings::try_multi_version() else {
            eprintln!("skipping test: optional runtime `via/mappings.bin.zlib` not present");
            return;
        };
        let mut cfg = crate::config::ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.telemetry.tcp_info_enabled = false;
        let state = ProxyState::new(cfg, None).expect("proxy state");

        let client_ver = ProtocolVersion::V1_21_11;
        let backend_ver = ProtocolVersion::V26_4;
        let mut via = ViaSession::new(client_ver, backend_ver);
        assert!(!via.is_passthrough(), "test requires translated path");

        let b_light_id = maps
            .play_s2c(backend_ver, PlayClientbound::LightUpdate)
            .expect("26.4 LightUpdate id");
        let c_light_id = maps
            .play_s2c(client_ver, PlayClientbound::LightUpdate)
            .expect("1.21.11 LightUpdate id");
        let b_ka_id = maps
            .play_s2c(backend_ver, PlayClientbound::KeepAlive)
            .expect("26.4 KeepAlive id");
        let c_ka_id = maps
            .play_s2c(client_ver, PlayClientbound::KeepAlive)
            .expect("1.21.11 KeepAlive id");
        let c_move_pos_id = maps
            .play_c2s(client_ver, PlayServerbound::MovePlayerPos)
            .expect("1.21.11 MovePlayerPos id");
        let b_move_pos_id = maps
            .play_c2s(backend_ver, PlayServerbound::MovePlayerPos)
            .expect("26.4 MovePlayerPos id");
        let c_chunk_ack_id = maps
            .play_c2s(client_ver, PlayServerbound::ChunkBatchReceived)
            .expect("1.21.11 ChunkBatchReceived id");
        let b_chunk_ack_id = maps
            .play_c2s(backend_ver, PlayServerbound::ChunkBatchReceived)
            .expect("26.4 ChunkBatchReceived id");

        // Wire up localhost TCP pairs for client and backend legs.
        let client_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_listener.local_addr().unwrap();
        let backend_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();

        let (client_peer_stream, client_srv_res) = tokio::join!(
            tokio::net::TcpStream::connect(client_addr),
            client_listener.accept(),
        );
        let client_peer_stream = client_peer_stream.unwrap();
        let (client_srv_stream, peer_addr) = client_srv_res.unwrap();

        let (backend_cli_stream, backend_srv_res) = tokio::join!(
            tokio::net::TcpStream::connect(backend_addr),
            backend_listener.accept(),
        );
        let backend_cli_stream = backend_cli_stream.unwrap();
        let (backend_peer_stream, _) = backend_srv_res.unwrap();

        let mut client_peer = McConn::new(
            client_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut backend_peer = McConn::new(
            backend_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_conn = McConn::new(
            client_srv_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let backend_conn = McConn::new(
            backend_cli_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );

        // Build a cache-eligible LightUpdate body (uncompressed threshold => 2x min bulk bytes)
        // matching `client_conn`'s exact compression threshold and level.
        let light_body = Bytes::from(vec![0x5Au8; S2C_CACHE_MIN_BULK_BODY_BYTES * 2 + 64]);
        assert!(s2c_cache_worth_it(
            PlayClientbound::LightUpdate,
            light_body.len(),
            client_conn.compression_threshold(),
        ));
        let context = S2cFrameCacheContext {
            backend_ver,
            client_ver,
            src_packet_id: b_light_id,
            sections: via.play.sections(),
            min_y: via.play.min_y(),
            threshold: client_conn.compression_threshold(),
            level: client_conn.compression_level(),
        };
        let digest = state
            .s2c_frame_cache
            .s2c_frame_digest(&context, via.config.biome_map(), &light_body);

        // Pre-claim the single-flight leader so the bridged session parks as a follower.
        let leader_guard = match state.s2c_frame_cache.begin_with_digest(
            digest,
            &context,
            via.config.biome_map(),
            &light_body,
        ) {
            S2cFrameCacheBegin::Leader(g) => g,
            _ => panic!("test must acquire single-flight leader guard"),
        };

        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let state_task = Arc::clone(&state);
        let bridge_handle = tokio::spawn(async move {
            let mut active_rp = false;
            let mut welcome_sent = true;
            let mut armed_restart = None;
            let mut cached_client_info = None;
            bridge_play(
                &state_task,
                &mut client_conn,
                backend_conn,
                "main",
                &backend_addr.to_string(),
                peer_addr,
                Uuid::from_u128(1),
                "FollowerTest",
                4_242,
                false,
                &mut via,
                &mut ctrl_rx,
                &mut active_rp,
                &mut welcome_sent,
                &mut armed_restart,
                &mut cached_client_info,
            )
            .await
        });

        // 1. Backend sends the cacheable LightUpdate (parks the session) followed immediately
        //    by a marker KeepAlive (which must stay behind LightUpdate in S2C order).
        let marker_ka = 0x1122_3344_5566_7788i64.to_be_bytes();
        backend_peer
            .write_packet(b_light_id, &light_body)
            .await
            .expect("send LightUpdate");
        backend_peer
            .write_packet(b_ka_id, &marker_ka)
            .await
            .expect("send marker KeepAlive");

        // Let bridge_play consume LightUpdate and enter `has_pending_wait == true`.
        tokio::time::sleep(Duration::from_millis(25)).await;

        // 2. While the S2C flight is STILL open, client sends C2S MovePlayerPos and
        //    ChunkBatchReceived ACK. Both MUST flush to the backend TCP socket promptly!
        let mut move_body = Vec::with_capacity(25);
        move_body.extend_from_slice(&12.5f64.to_be_bytes());
        move_body.extend_from_slice(&64.0f64.to_be_bytes());
        move_body.extend_from_slice(&(-7.25f64).to_be_bytes());
        move_body.push(0x01u8); // on_ground
        let ack_body = 20.0f32.to_be_bytes();

        client_peer
            .write_packet(c_move_pos_id, &move_body)
            .await
            .expect("send C2S MovePlayerPos");
        client_peer
            .write_packet(c_chunk_ack_id, &ack_body)
            .await
            .expect("send C2S ChunkBatchReceived");

        let rx_move = tokio::time::timeout(Duration::from_secs(1), backend_peer.read_packet())
            .await
            .expect("C2S MovePlayerPos must flush while S2C follower is parked")
            .expect("read MovePlayerPos")
            .expect("backend EOF");
        assert_eq!(rx_move.id, b_move_pos_id, "backend must receive MovePlayerPos");

        let rx_ack = tokio::time::timeout(Duration::from_secs(1), backend_peer.read_packet())
            .await
            .expect("C2S ChunkBatchReceived must flush while S2C follower is parked")
            .expect("read ChunkBatchReceived")
            .expect("backend EOF");
        assert_eq!(
            rx_ack.id, b_chunk_ack_id,
            "backend must receive ChunkBatchReceived ACK"
        );
        assert_eq!(rx_ack.body.as_ref(), &ack_body);

        // 3. No S2C packet may have bypassed the parked LightUpdate while the leader is held.
        let early_s2c =
            tokio::time::timeout(Duration::from_millis(60), client_peer.read_packet()).await;
        assert!(
            early_s2c.is_err(),
            "marker KeepAlive must not be delivered ahead of parked S2C flight: {early_s2c:?}"
        );

        // 4. Complete the flight: client must receive cached LightUpdate FIRST, then KeepAlive.
        let cached_payload = vec![0xA5u8, 0x5Au8, 0x01u8, 0x02u8];
        let cached_wire = encode_packet_pre_cipher(c_light_id, &cached_payload, None, 0);
        leader_guard.complete(Some(cached_wire));

        let s2c_first = tokio::time::timeout(Duration::from_secs(1), client_peer.read_packet())
            .await
            .expect("client must receive completed LightUpdate")
            .expect("read LightUpdate")
            .expect("client EOF");
        assert_eq!(s2c_first.id, c_light_id, "first S2C must be cached LightUpdate");
        assert_eq!(s2c_first.body.as_ref(), cached_payload.as_slice());

        let s2c_second = tokio::time::timeout(Duration::from_secs(1), client_peer.read_packet())
            .await
            .expect("client must receive queued KeepAlive after LightUpdate")
            .expect("read KeepAlive")
            .expect("client EOF");
        assert_eq!(s2c_second.id, c_ka_id, "second S2C must be marker KeepAlive");
        assert_eq!(s2c_second.body.as_ref(), &marker_ka);

        let _ = ctrl_tx.send(PlayerControl::Kick("done".into()));
        let exit = tokio::time::timeout(Duration::from_secs(1), bridge_handle)
            .await
            .expect("bridge_play exit")
            .expect("bridge_play join")
            .expect("bridge_play ok");
        assert!(matches!(exit, PlayLoopExit::Kicked(_)));
    }

    /// Loopback TCP pair for bridge tests: `(connect side, accept side, accept addr)`.
    async fn loopback_tcp_pair() -> (TcpStream, TcpStream, SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (connect_res, accept_res) = tokio::join!(
            tokio::net::TcpStream::connect(addr),
            listener.accept(),
        );
        let connect_side = connect_res.unwrap();
        let (accept_side, peer_addr) = accept_res.unwrap();
        (connect_side, accept_side, peer_addr)
    }

    /// Read client packets until the given KeepAlive marker arrives. Anything
    /// the backend sent before the marker has been processed by then, which
    /// makes it a synchronization point for consumed S2C packets (e.g.
    /// `beichen:vanish` reports, which are never forwarded to the client).
    async fn read_keepalive_marker(peer: &mut McConn, ka_id: i32, marker: &[u8]) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for KeepAlive marker"
            );
            let pkt = tokio::time::timeout(Duration::from_millis(200), peer.read_packet())
                .await
                .expect("packet read timed out")
                .expect("read error")
                .expect("EOF before marker");
            if pkt.id == ka_id {
                assert_eq!(pkt.body.as_ref(), marker, "marker body mismatch");
                return;
            }
        }
    }

    /// Send one `beichen:vanish` body plus a KeepAlive marker on the backend
    /// leg, then read the client leg until the marker arrives. Marker receipt
    /// proves the report has been processed (same ordered S2C stream).
    #[allow(clippy::too_many_arguments)]
    async fn send_vanish_and_sync(
        backend: &mut McConn,
        client: &mut McConn,
        body: Vec<u8>,
        payload_id: i32,
        ka_id: i32,
        marker: u64,
    ) {
        let marker_body = marker.to_be_bytes();
        backend.write_packet(payload_id, &body).await.unwrap();
        backend.write_packet(ka_id, &marker_body).await.unwrap();
        read_keepalive_marker(client, ka_id, &marker_body).await;
    }

    /// Regression test: with the client reader stalled (S2C socket saturated
    /// by a bulk flood the client never reads), packets generated inside the
    /// play select loop — rate-limited tab-complete suggestions and the
    /// permission-generation Commands refresh — must be QUEUED, not
    /// synchronously drained. A synchronous drain parks the loop until the
    /// client reads (or the 30s write timeout), starving C2S movement.
    /// After the client resumes reading, every queued packet must arrive in
    /// exact enqueue order behind the bulk already ahead of it.
    #[tokio::test]
    async fn blocked_s2c_reader_does_not_starve_c2s_and_queued_packets_keep_order() {
        let maps = ViaMappings::global();
        let client_ver = ProtocolVersion::V26_4;
        let backend_ver = ProtocolVersion::V26_4;
        let mut via = ViaSession::new(client_ver, backend_ver);
        assert!(via.is_passthrough(), "test requires the passthrough path");

        let mut cfg = crate::config::ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.telemetry.tcp_info_enabled = false;
        cfg.advanced.tab_complete_rate_limit = 1;
        cfg.advanced.announce_proxy_commands = false;
        cfg.plhide.enabled = true;
        cfg.plhide.mode = "blacklist".to_owned();
        cfg.plhide.commands = vec!["plugins".to_owned()];
        let bypass_perm = cfg.plhide.bypass_permission.clone();
        let state = ProxyState::new(cfg, None).expect("proxy state");

        let b_commands_id = maps.play_s2c(backend_ver, PlayClientbound::Commands).unwrap();
        let sugg_id = maps.play_s2c(client_ver, PlayClientbound::CommandSuggestions).unwrap();
        let tab_id = maps.play_c2s(client_ver, PlayServerbound::CommandSuggestion).unwrap();
        let move_id = maps.play_c2s(client_ver, PlayServerbound::MovePlayerPos).unwrap();
        let ka_id = maps.play_s2c(backend_ver, PlayClientbound::KeepAlive).unwrap();

        let (client_peer_stream, client_srv_stream, peer_addr) = loopback_tcp_pair().await;
        let (backend_peer_stream, backend_cli_stream, backend_addr) = loopback_tcp_pair().await;
        // The backend writer runs in its own task (it blocks once the
        // saturated path stops draining); the reader half stays with the
        // test so C2S arrivals can be asserted while the flood is parked.
        let socket = backend_peer_stream.into_std().unwrap();
        let backend_writer_stream = TcpStream::from_std(socket.try_clone().unwrap()).unwrap();
        let backend_peer_stream = TcpStream::from_std(socket).unwrap();
        let mut backend_peer = McConn::new(
            backend_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut backend_writer = McConn::new(
            backend_writer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_peer = McConn::new(
            client_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_conn = McConn::new(
            client_srv_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let backend_conn = McConn::new(
            backend_cli_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );

        let uuid = Uuid::from_u128(0xB10C_0000_0000_0000_0000_0000_0000_0001);
        let username = "BlockedTest";
        let session_id = state.alloc_session_id();
        let (reg_tx, _reg_rx) = mpsc::unbounded_channel::<PlayerControl>();
        state.register_player(ConnectedPlayerInfo {
            session_id,
            uuid,
            username: username.to_owned(),
            protocol: client_ver,
            peer: peer_addr,
            current_server: "main".to_owned(),
            control_tx: reg_tx,
        });

        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let state_task = Arc::clone(&state);
        let bridge_handle = tokio::spawn(async move {
            let mut active_rp = false;
            let mut welcome_sent = true;
            let mut armed_restart = None;
            let mut cached_client_info = None;
            bridge_play(
                &state_task,
                &mut client_conn,
                backend_conn,
                "main",
                &backend_addr.to_string(),
                peer_addr,
                uuid,
                username,
                session_id,
                false,
                &mut via,
                &mut ctrl_rx,
                &mut active_rp,
                &mut welcome_sent,
                &mut armed_restart,
                &mut cached_client_info,
            )
            .await
        });

        // Seed the permission-refresh cache: a Commands tree whose `plugins`
        // root is PlHide-filtered for this (non-bypass) session.
        let mut commands_body = Vec::new();
        VarInt(3).encode(&mut commands_body);
        commands_body.push(0x00);
        VarInt(2).encode(&mut commands_body);
        VarInt(1).encode(&mut commands_body);
        VarInt(2).encode(&mut commands_body);
        for name in ["plugins", "help"] {
            commands_body.push(0x01);
            VarInt(0).encode(&mut commands_body);
            mc_protocol::write_utf8(&mut commands_body, name, 32767);
        }
        VarInt(0).encode(&mut commands_body); // root index
        backend_writer
            .write_packet(b_commands_id, &commands_body)
            .await
            .expect("send Commands");
        let initial = tokio::time::timeout(Duration::from_secs(1), client_peer.read_packet())
            .await
            .expect("initial Commands must arrive")
            .expect("read initial Commands")
            .expect("client EOF");
        assert_eq!(initial.id, b_commands_id);
        // Filtering removes an edge, not the now unreachable literal.
        // Only node 2 (`help`) may remain attached to root 0.
        assert_eq!(&initial.body[..4], &[3, 0, 1, 2]);

        // Flood S2C with sequenced bulk packets and never read the client
        // socket: the sender soon blocks behind the saturated client leg.
        const BULK_PACKETS: u64 = 1024;
        const BULK_BODY: usize = 8192;
        let flood = tokio::spawn(async move {
            let mut body = vec![0u8; BULK_BODY];
            for seq in 0..BULK_PACKETS {
                body[..8].copy_from_slice(&seq.to_be_bytes());
                backend_writer
                    .write_packet(ka_id, &body)
                    .await
                    .expect("bulk send");
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Two tab-completes for a PlHide-blocked command: the first spends
        // the single rate-limit token and queues an empty suggestion behind
        // the stalled bulk; the second exceeds the rate limit while the client
        // is already write-backpressured, so it is suppressed instead of
        // growing `write_buf` unboundedly.
        for tx in [2i32, 3] {
            let mut tab_body = Vec::new();
            VarInt(tx).encode(&mut tab_body);
            mc_protocol::write_utf8(&mut tab_body, "/plugins", 32767);
            client_peer
                .write_packet(tab_id, &tab_body)
                .await
                .expect("send tab-complete");
        }
        tokio::time::sleep(Duration::from_millis(150)).await;

        // Grant the PlHide bypass (bumps the permission generation). The
        // next perm-timer tick re-filters the cached Commands tree and
        // must likewise queue its refresh packet, not drain it.
        let mut lp = crate::config::LuckPermsConfig::default();
        lp.users
            .insert(username.to_owned(), vec![bypass_perm]);
        state.perms.reload_config(lp);
        // The refresh timer ticks every 1s; wait past one tick.
        tokio::time::sleep(Duration::from_millis(1400)).await;

        // While the client STILL has not read a byte, C2S movement must
        // reach the backend promptly.
        let mut move_body = Vec::with_capacity(25);
        move_body.extend_from_slice(&12.5f64.to_be_bytes());
        move_body.extend_from_slice(&64.0f64.to_be_bytes());
        move_body.extend_from_slice(&(-7.25f64).to_be_bytes());
        move_body.push(0x01u8);
        client_peer
            .write_packet(move_id, &move_body)
            .await
            .expect("send MovePlayerPos");
        let rx_move = tokio::time::timeout(Duration::from_secs(1), backend_peer.read_packet())
            .await
            .expect("C2S MovePlayerPos must flush while the S2C reader is blocked")
            .expect("read MovePlayerPos")
            .expect("backend EOF");
        assert_eq!(rx_move.id, move_id, "backend must receive MovePlayerPos");
        assert_eq!(rx_move.body.as_ref(), move_body.as_slice());

        // Resume reading: bulk sequence numbers must be strictly increasing,
        // the within-limit PlHide suggestion (tx=2) must arrive (while the
        // over-rate-limit tx=3 was suppressed under write backpressure), and
        // the refreshed (unfiltered) Commands packet must follow it in exact
        // queue order.
        let mut next_bulk_seq = 0u64;
        let mut sugg_txs: Vec<i32> = Vec::new();
        let mut refreshed_commands_seen = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(next_bulk_seq == BULK_PACKETS
            && sugg_txs.len() == 1
            && refreshed_commands_seen)
        {
            assert!(
                Instant::now() < deadline,
                "drain incomplete: bulk {next_bulk_seq}/{BULK_PACKETS}, \
                 suggestions {sugg_txs:?}, refreshed_commands={refreshed_commands_seen}"
            );
            let pkt = tokio::time::timeout(Duration::from_millis(500), client_peer.read_packet())
                .await
                .expect("drain read timed out")
                .expect("drain read error")
                .expect("client EOF during drain");
            if pkt.id == ka_id {
                assert!(pkt.body.len() >= 8, "bulk packet truncated");
                let seq = u64::from_be_bytes(pkt.body[..8].try_into().unwrap());
                assert_eq!(seq, next_bulk_seq, "bulk packets must keep exact order");
                next_bulk_seq += 1;
            } else if pkt.id == sugg_id {
                let mut r = pkt.body.as_ref();
                let tx = VarInt::decode(&mut r).expect("suggestion tx id").0;
                sugg_txs.push(tx);
            } else if pkt.id == b_commands_id {
                assert!(
                    !refreshed_commands_seen,
                    "refreshed Commands must arrive exactly once"
                );
                assert_eq!(
                    sugg_txs,
                    vec![2],
                    "refreshed Commands must queue behind the within-limit suggestion packet"
                );
                assert_eq!(pkt.body.as_ref(), commands_body.as_slice(),
                    "bypass must restore both original root edges");
                refreshed_commands_seen = true;
            } else {
                panic!("unexpected S2C packet id {} during drain", pkt.id);
            }
        }
        assert_eq!(sugg_txs, vec![2], "over-rate-limit tx=3 must be suppressed under backpressure");
        tokio::time::timeout(Duration::from_secs(2), flood)
            .await
            .expect("bulk sender must finish once drained")
            .expect("bulk sender join");

        let _ = ctrl_tx.send(PlayerControl::Kick("done".into()));
        let exit = tokio::time::timeout(Duration::from_secs(1), bridge_handle)
            .await
            .expect("bridge_play exit")
            .expect("bridge_play join")
            .expect("bridge_play ok");
        assert!(matches!(exit, PlayLoopExit::Kicked(_)));
    }

    /// Play-loop `PlayerControl::SendSystemChat` (e.g. `/alert`),
    /// `SendFormattedChat`, and `SendRawJsonChat` must enqueue non-blockingly
    /// without stalling C2S reads even when the client TCP receive buffer is
    /// completely saturated, and preserve exact packet order when reading
    /// resumes.
    #[tokio::test]
    async fn play_loop_send_system_chat_enqueues_non_blockingly_and_keeps_order() {
        let maps = ViaMappings::global();
        let client_ver = ProtocolVersion::V26_4;
        let backend_ver = ProtocolVersion::V26_4;
        let mut via = ViaSession::new(client_ver, backend_ver);
        assert!(via.is_passthrough(), "test requires the passthrough path");

        let mut cfg = crate::config::ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.telemetry.tcp_info_enabled = false;
        let state = ProxyState::new(cfg, None).expect("proxy state");

        let b_login_id = maps.play_s2c(backend_ver, PlayClientbound::Login).unwrap();
        let sys_chat_id = maps.play_s2c(client_ver, PlayClientbound::SystemChat).unwrap();
        let ka_id = maps.play_s2c(backend_ver, PlayClientbound::KeepAlive).unwrap();
        let move_id = maps.play_c2s(client_ver, PlayServerbound::MovePlayerPos).unwrap();

        let (client_peer_stream, client_srv_stream, peer_addr) = loopback_tcp_pair().await;
        let (backend_peer_stream, backend_cli_stream, backend_addr) = loopback_tcp_pair().await;
        let socket = backend_peer_stream.into_std().unwrap();
        let backend_writer_stream = TcpStream::from_std(socket.try_clone().unwrap()).unwrap();
        let backend_peer_stream = TcpStream::from_std(socket).unwrap();
        let mut backend_peer = McConn::new(
            backend_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut backend_writer = McConn::new(
            backend_writer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_peer = McConn::new(
            client_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_conn = McConn::new(
            client_srv_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let backend_conn = McConn::new(
            backend_cli_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );

        let uuid = Uuid::from_u128(0xA1E7_0000_0000_0000_0000_0000_0000_0002);
        let username = "AlertOrder";
        let session_id = state.alloc_session_id();
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let state_task = Arc::clone(&state);
        let bridge_handle = tokio::spawn(async move {
            let mut active_rp = false;
            let mut welcome_sent = true;
            let mut armed_restart = None;
            let mut cached_client_info = None;
            bridge_play(
                &state_task,
                &mut client_conn,
                backend_conn,
                "main",
                &backend_addr.to_string(),
                peer_addr,
                uuid,
                username,
                session_id,
                false,
                &mut via,
                &mut ctrl_rx,
                &mut active_rp,
                &mut welcome_sent,
                &mut armed_restart,
                &mut cached_client_info,
            )
            .await
        });

        // Mark `seen_login = true` inside `bridge_play` so `SendSystemChat`
        // takes the live in-play enqueue path instead of deferring.
        backend_writer
            .write_packet(b_login_id, &[0u8; 4])
            .await
            .expect("send Play Login");
        let login_pkt = tokio::time::timeout(Duration::from_secs(1), client_peer.read_packet())
            .await
            .expect("Play Login must arrive")
            .expect("read Play Login")
            .expect("client EOF");
        assert_eq!(login_pkt.id, b_login_id);

        // Saturate the client TCP receive buffer while `client_peer` stops reading.
        const BULK_PACKETS: u64 = 1024;
        const BULK_BODY: usize = 8192;
        let flood = tokio::spawn(async move {
            let mut body = vec![0u8; BULK_BODY];
            for seq in 0..BULK_PACKETS {
                body[..8].copy_from_slice(&seq.to_be_bytes());
                backend_writer
                    .write_packet(ka_id, &body)
                    .await
                    .expect("bulk send");
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Dispatch `/alert`-style control chat messages while the client socket
        // is completely stalled: none may block the play select loop.
        ctrl_tx
            .send(PlayerControl::SendSystemChat("alert-plain-1".into()))
            .unwrap();
        ctrl_tx
            .send(PlayerControl::SendFormattedChat("&aalert-fmt-2".into()))
            .unwrap();
        ctrl_tx
            .send(PlayerControl::SendRawJsonChat(r#"{"text":"alert-json-3"}"#.into()))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        // C2S movement must still reach the backend promptly while S2C is stalled.
        let mut move_body = Vec::with_capacity(25);
        move_body.extend_from_slice(&3.5f64.to_be_bytes());
        move_body.extend_from_slice(&70.0f64.to_be_bytes());
        move_body.extend_from_slice(&9.25f64.to_be_bytes());
        move_body.push(0x01u8);
        client_peer
            .write_packet(move_id, &move_body)
            .await
            .expect("send MovePlayerPos");
        let rx_move = tokio::time::timeout(Duration::from_secs(1), backend_peer.read_packet())
            .await
            .expect("C2S MovePlayerPos must not stall behind SendSystemChat")
            .expect("read MovePlayerPos")
            .expect("backend EOF");
        assert_eq!(rx_move.id, move_id);
        assert_eq!(rx_move.body.as_ref(), move_body.as_slice());

        // Resume reading on the client: every bulk frame keeps strict sequence
        // order and all three SystemChat frames arrive in exact enqueue order.
        let mut next_bulk_seq = 0u64;
        let mut chat_bodies: Vec<Vec<u8>> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(next_bulk_seq == BULK_PACKETS && chat_bodies.len() == 3) {
            assert!(
                Instant::now() < deadline,
                "drain incomplete: bulk {next_bulk_seq}/{BULK_PACKETS}, chats={}",
                chat_bodies.len()
            );
            let pkt = tokio::time::timeout(Duration::from_millis(500), client_peer.read_packet())
                .await
                .expect("drain read timed out")
                .expect("drain read error")
                .expect("client EOF during drain");
            if pkt.id == ka_id {
                let seq = u64::from_be_bytes(pkt.body[..8].try_into().unwrap());
                assert_eq!(seq, next_bulk_seq, "bulk packets must keep exact order");
                next_bulk_seq += 1;
            } else if pkt.id == sys_chat_id {
                chat_bodies.push(pkt.body.to_vec());
            } else {
                panic!("unexpected S2C packet id {} during drain", pkt.id);
            }
        }
        assert!(
            chat_bodies[0].windows(b"alert-plain-1".len()).any(|w| w == b"alert-plain-1"),
            "first chat must be plain alert"
        );
        assert!(
            chat_bodies[1].windows(b"alert-fmt-2".len()).any(|w| w == b"alert-fmt-2"),
            "second chat must be formatted alert"
        );
        assert!(
            chat_bodies[2].windows(b"alert-json-3".len()).any(|w| w == b"alert-json-3"),
            "third chat must be raw-json alert"
        );
        tokio::time::timeout(Duration::from_secs(2), flood)
            .await
            .expect("bulk sender must finish once drained")
            .expect("bulk sender join");

        let _ = ctrl_tx.send(PlayerControl::Kick("done".into()));
        let exit = tokio::time::timeout(Duration::from_secs(1), bridge_handle)
            .await
            .expect("bridge_play exit")
            .expect("bridge_play join")
            .expect("bridge_play ok");
        assert!(matches!(exit, PlayLoopExit::Kicked(ref r) if r == "done"));
    }

    /// Regression test: `beichen:vanish` reports arriving on a connection
    /// that has been REPLACED by a newer session for the same username must
    /// be discarded. Resolving the session by username would return the
    /// replacement's id and bind the stale report to it — hiding a visible
    /// replacement, or unhiding a vanished one.
    #[tokio::test]
    async fn stale_session_vanish_reports_are_discarded() {
        let maps = ViaMappings::global();
        let client_ver = ProtocolVersion::V26_4;
        let backend_ver = ProtocolVersion::V26_4;
        let mut via = ViaSession::new(client_ver, backend_ver);
        assert!(via.is_passthrough(), "test requires the passthrough path");

        let mut cfg = crate::config::ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.telemetry.tcp_info_enabled = false;
        let state = ProxyState::new(cfg, None).expect("proxy state");

        let b_payload_id = maps
            .play_s2c(backend_ver, PlayClientbound::CustomPayload)
            .unwrap();
        let ka_id = maps.play_s2c(backend_ver, PlayClientbound::KeepAlive).unwrap();

        let (client_peer_stream, client_srv_stream, peer_addr) = loopback_tcp_pair().await;
        let (backend_peer_stream, backend_cli_stream, backend_addr) = loopback_tcp_pair().await;
        let mut backend_peer = McConn::new(
            backend_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_peer = McConn::new(
            client_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_conn = McConn::new(
            client_srv_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let backend_conn = McConn::new(
            backend_cli_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );

        let uuid = Uuid::from_u128(0x57A1_E002);
        let username = "StaleTest";
        let own_sid = state.alloc_session_id();
        let (reg_tx, _reg_rx) = mpsc::unbounded_channel::<PlayerControl>();
        state.register_player(ConnectedPlayerInfo {
            session_id: own_sid,
            uuid,
            username: username.to_owned(),
            protocol: client_ver,
            peer: peer_addr,
            current_server: "main".to_owned(),
            control_tx: reg_tx,
        });

        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel();
        let state_task = Arc::clone(&state);
        let bridge_handle = tokio::spawn(async move {
            let mut active_rp = false;
            let mut welcome_sent = true;
            let mut armed_restart = None;
            let mut cached_client_info = None;
            bridge_play(
                &state_task,
                &mut client_conn,
                backend_conn,
                "main",
                &backend_addr.to_string(),
                peer_addr,
                uuid,
                username,
                own_sid,
                false,
                &mut via,
                &mut ctrl_rx,
                &mut active_rp,
                &mut welcome_sent,
                &mut armed_restart,
                &mut cached_client_info,
            )
            .await
        });

        let vanish_body = |verb: &str| {
            let mut body = Vec::new();
            mc_protocol::write_utf8(&mut body, VANISH_CHANNEL, 32767);
            // Payload is raw `<uuid>|<verb>` bytes (no length prefix), as
            // the backend sends it; the bridge reads the remainder as UTF-8.
            body.extend_from_slice(format!("{uuid}|{verb}").as_bytes());
            body
        };
        // 1. This session is current: its report applies under its own id.
        send_vanish_and_sync(
            &mut backend_peer,
            &mut client_peer,
            vanish_body("1"),
            b_payload_id,
            ka_id,
            0xA1,
        )
        .await;
        assert!(state.perms.is_hidden(uuid), "own vanish report must hide");

        // Reset to visible, then simulate a duplicate login replacing this
        // connection with a newer session under the same username.
        state.perms.set_visible(uuid, own_sid);
        assert!(!state.perms.is_hidden(uuid));
        let replacement_sid = state.alloc_session_id();
        let (repl_tx, _repl_rx) = mpsc::unbounded_channel::<PlayerControl>();
        state
            .claim_player_slot(
                ConnectedPlayerInfo {
                    session_id: replacement_sid,
                    uuid,
                    username: username.to_owned(),
                    protocol: client_ver,
                    peer: peer_addr,
                    current_server: "main".to_owned(),
                    control_tx: repl_tx,
                },
                true,
            )
            .expect("replacement claim must succeed");

        // 2. A late report on the stale connection must NOT bind to the
        //    replacement session (by-name lookup would return its id).
        send_vanish_and_sync(
            &mut backend_peer,
            &mut client_peer,
            vanish_body("1"),
            b_payload_id,
            ka_id,
            0xA2,
        )
        .await;
        assert!(
            !state.perms.is_hidden(uuid),
            "stale vanish report must be discarded, not bound to the replacement"
        );

        // 3. The replacement's own hidden state (applied under its id) must
        //    survive a stale unvanish report on the old connection.
        state.perms.set_hidden(uuid, replacement_sid);
        assert!(state.perms.is_hidden(uuid));
        send_vanish_and_sync(
            &mut backend_peer,
            &mut client_peer,
            vanish_body("0"),
            b_payload_id,
            ka_id,
            0xA3,
        )
        .await;
        assert!(
            state.perms.is_hidden(uuid),
            "stale unvanish report must not clear the replacement's hidden entry"
        );

        state.perms.set_visible(uuid, replacement_sid);
        let _ = ctrl_tx.send(PlayerControl::Kick("done".into()));
        let exit = tokio::time::timeout(Duration::from_secs(1), bridge_handle)
            .await
            .expect("bridge_play exit")
            .expect("bridge_play join")
            .expect("bridge_play ok");
        assert!(matches!(exit, PlayLoopExit::Kicked(_)));
    }

    #[tokio::test]
    async fn bridge_configuration_replays_cached_client_info_before_finish() {
        let maps = ViaMappings::init_native_26_3_fallback();
        let ver = ProtocolVersion::V26_4;
        let ci_id = maps
            .config_c2s(ver, ConfigServerbound::ClientInformation)
            .expect("config ClientInformation id");
        let fin_s2c_id = maps
            .config_s2c(ver, ConfigClientbound::FinishConfiguration)
            .expect("config s2c FinishConfiguration id");
        let fin_c2s_id = maps
            .config_c2s(ver, ConfigServerbound::FinishConfiguration)
            .expect("config c2s FinishConfiguration id");

        // Build a valid 26.4 ClientInformation body with view_distance = 16, skin_parts = 63.
        let mut ci_body = Vec::new();
        mc_protocol::write_utf8(&mut ci_body, "es_es", 16);
        ci_body.push(16u8); // view_distance = 16
        VarInt(0).encode(&mut ci_body); // chat_visibility = Full
        ci_body.push(1u8); // chat_colors = true
        ci_body.push(63u8); // skin_parts = 63
        VarInt(1).encode(&mut ci_body); // main_hand = Right
        ci_body.push(1u8); // text_filtering = true
        ci_body.push(1u8); // allows_listing = true
        VarInt(0).encode(&mut ci_body); // particle_status = All

        // Reject oversized payloads in cache helper.
        let mut cached: Option<(ProtocolVersion, Vec<u8>)> = None;
        crate::limbo::cache_client_info(&mut cached, ver, &vec![0u8; 300]);
        assert!(cached.is_none(), "oversized ClientInformation must not be cached");
        crate::limbo::cache_client_info(&mut cached, ver, &ci_body);
        assert_eq!(cached.as_ref().map(|(v, b)| (*v, b.as_slice())), Some((ver, ci_body.as_slice())));

        let mut cfg = crate::config::ProxyConfig::default();
        cfg.player_info_forwarding_mode = crate::config::ForwardingMode::None;
        cfg.telemetry.tcp_info_enabled = false;
        let state = ProxyState::new(cfg, None).expect("proxy state");
        let (client_peer_stream, client_srv_stream, _) = loopback_tcp_pair().await;
        let (backend_peer_stream, backend_cli_stream, _) = loopback_tcp_pair().await;
        let mut client_conn = McConn::new(
            client_srv_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut client_peer = McConn::new(
            client_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut backend_conn = McConn::new(
            backend_cli_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        let mut backend_peer = McConn::new(
            backend_peer_stream,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );

        let mut via = ViaSession::new(ver, ver);
        let mut active_rp = false;
        let mut cached_brand = None;
        let expected_ci = ci_body.clone();
        let cfg_task = tokio::spawn(async move {
            bridge_configuration(
                &state,
                &mut client_conn,
                &mut backend_conn,
                &mut via,
                &mut active_rp,
                &mut cached_brand,
                &mut cached,
            )
            .await
        });

        // Backend sends FinishConfiguration; client only acks FinishConfiguration (no resent CI).
        backend_peer.write_packet(fin_s2c_id, &[]).await.unwrap();
        let got_fin = client_peer.read_packet().await.unwrap().unwrap();
        assert_eq!(got_fin.id, fin_s2c_id);
        client_peer.write_packet(fin_c2s_id, &[]).await.unwrap();

        let p1 = backend_peer.read_packet().await.unwrap().unwrap();
        let p2 = backend_peer.read_packet().await.unwrap().unwrap();
        assert_eq!(p1.id, ci_id, "cached ClientInformation must arrive before FinishConfiguration");
        assert_eq!(p1.body.as_ref(), expected_ci.as_slice());
        assert_eq!(p2.id, fin_c2s_id);

        let outcome = cfg_task.await.unwrap().unwrap();
        assert!(matches!(outcome, ConfigBridgeOutcome::Completed));
    }

    #[test]
    fn encode_cached_client_info_translates_1211_to_2641() {
        let mut legacy = Vec::new();
        mc_protocol::write_utf8(&mut legacy, "en_us", 16);
        legacy.push(18u8); // view_distance = 18
        VarInt(0).encode(&mut legacy);
        legacy.push(1u8);
        legacy.push(63u8);
        VarInt(1).encode(&mut legacy);
        legacy.push(0u8);
        legacy.push(1u8);
        let cached = Some((ProtocolVersion::V1_21, legacy));
        let out = encode_cached_client_info(&cached, ProtocolVersion::V26_4_1)
            .expect("translate 1.21.1 -> 26.4.1");
        assert_eq!(out.last().copied(), Some(0u8), "trailing particle_status=0 must be appended");
    }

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
        assert!(is_proxy_reserved_c2s_channel("beichen:client_meta", "beichen:tcp_info"));
        assert!(is_proxy_reserved_c2s_channel("BEICHEN:CLIENT_META", "beichen:tcp_info"));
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

        // Signed client metadata is proxy-originated only: a client-sent
        // `beichen:client_meta` frame — forged or a replayed capture of a
        // genuine signed payload — is dropped by channel, any casing.
        for channel in ["beichen:client_meta", "Beichen:Client_Meta", "BEICHEN:CLIENT_META"] {
            let mut spoofed_meta = Vec::new();
            mc_protocol::write_utf8(&mut spoofed_meta, channel, 32767);
            spoofed_meta.extend_from_slice(&[1, 0, 0, 3, 1, 0, 2]);
            spoofed_meta.resize(spoofed_meta.len() + 16, 0xAB);
            assert_eq!(
                inspect_c2s_custom_payload(&spoofed_meta, "beichen:tcp_info"),
                C2sCustomPayloadAction::Drop,
                "{channel}"
            );
        }
        assert!(is_proxy_reserved_c2s_channel(CLIENT_META_CHANNEL, "beichen:tcp_info"));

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
    fn forced_host_transfer_redirects_when_accepts_transfers_disabled() {
        let mut cfg = crate::config::ProxyConfig::default();
        cfg.advanced.accepts_transfers = false;
        cfg.forced_hosts
            .insert("24h.example.test".to_owned(), vec!["meetups".to_owned(), "fallback".to_owned()]);

        let encode_transfer = |host: &str, port: i32| {
            let mut body = Vec::new();
            mc_protocol::write_utf8(&mut body, host, 32767);
            VarInt(port).encode(&mut body);
            body
        };

        assert_eq!(
            resolve_forced_host_transfer(&cfg, &encode_transfer("24h.example.test", 25565)),
            TransferPolicyAction::SwitchServer("meetups".to_owned())
        );
        assert_eq!(
            resolve_forced_host_transfer(&cfg, &encode_transfer("  24H.EXAMPLE.TEST.  ", 25565)),
            TransferPolicyAction::SwitchServer("meetups".to_owned())
        );
        assert_eq!(
            resolve_forced_host_transfer(&cfg, &encode_transfer("evil.example.test.", 25565)),
            TransferPolicyAction::DropUnmatched("evil.example.test".to_owned())
        );
        assert_eq!(
            resolve_forced_host_transfer(&cfg, &[0xFF]),
            TransferPolicyAction::DropMalformed
        );
    }

    #[test]
    fn format_hex_prefix_is_bounded() {
        let bytes: Vec<u8> = (0u8..128).collect();
        let hex = format_hex_prefix(&bytes, 16);
        assert_eq!(hex.len(), 32);
        assert_eq!(hex, "000102030405060708090a0b0c0d0e0f");
        assert_eq!(format_hex_prefix(&[0xde, 0xad], 64), "dead");
    }

    #[test]
    fn redacts_sensitive_auth_commands_before_logging() {
        assert_eq!(redact_sensitive_command_for_log("login MySecret123"), "login <redacted>");
        assert_eq!(redact_sensitive_command_for_log("log MySecret123"), "log <redacted>");
        assert_eq!(redact_sensitive_command_for_log("/register pw1 pw1"), "/register <redacted>");
        assert_eq!(redact_sensitive_command_for_log("changepassword old new"), "changepassword <redacted>");
        assert_eq!(redact_sensitive_command_for_log("changepass old new"), "changepass <redacted>");
        assert_eq!(redact_sensitive_command_for_log("2fa confirm 123456"), "2fa <redacted>");
        assert_eq!(redact_sensitive_command_for_log("beichenauth password Alice NewPass"), "beichenauth <redacted>");
        assert_eq!(redact_sensitive_command_for_log("nlogin register Alice Secret"), "nlogin <redacted>");
        assert_eq!(redact_sensitive_command_for_log("authme:login secret"), "authme:login <redacted>");
        assert_eq!(redact_sensitive_command_for_log("server uhc"), "server uhc");
        assert_eq!(redact_sensitive_command_for_log("glist"), "glist");
    }

    #[test]
    fn unsupported_protocol_message_uses_configured_bounds() {
        assert_eq!(
            format_unsupported_protocol_message(47, 769, 779),
            "Unsupported Minecraft version (protocol 47). Supported: 1.21.4 – 26.4.1 (769–779)."
        );
        assert_eq!(
            format_unsupported_protocol_message(47, 763, 778),
            "Unsupported Minecraft version (protocol 47). Supported: 1.20.1 – 26.4 (763–778)."
        );
    }

    #[test]
    fn builds_edge_client_meta_for_passthrough_via_and_bedrock() {
        assert_eq!(
            build_edge_client_meta(ProtocolVersion::V26_4, false, true),
            EdgeClientMeta {
                protocol_version: 778,
                is_bedrock: false,
                translator_kind: TRANSLATOR_KIND_NATIVE,
            }
        );
        assert_eq!(
            build_edge_client_meta(ProtocolVersion::V1_21_4, false, false),
            EdgeClientMeta {
                protocol_version: 769,
                is_bedrock: false,
                translator_kind: TRANSLATOR_KIND_BEICHEN_VIA,
            }
        );
        assert_eq!(
            build_edge_client_meta(ProtocolVersion::V26_4, true, true),
            EdgeClientMeta {
                protocol_version: 778,
                is_bedrock: true,
                translator_kind: TRANSLATOR_KIND_GEYSER,
            }
        );
    }

    #[test]
    fn decode_key_response_26_4_reads_fixed_32_byte_signature_without_varint_prefix() {
        let server_kp = X25519Keypair::generate();
        let client_kp = X25519Keypair::generate();
        let salt: i64 = 0x1234_5678_9abc_def0;
        let client_sk = SessionKeys264::derive_client(
            &client_kp,
            server_kp.public_key_spki(),
            "Steve",
            ProtocolVersion::V26_4.protocol(),
            salt,
            true,
        )
        .expect("derive client keys");
        let sig = client_sk.compute_integrity_digest();

        // Exact 26.4/26.4.1 (proto 778) wire format: VarInt(pub_len) | pub_spki[44] | sig[32]
        let mut wire = Vec::with_capacity(1 + 44 + 32);
        VarInt(client_kp.public_key_spki().len() as i32).encode(&mut wire);
        wire.extend_from_slice(client_kp.public_key_spki());
        wire.extend_from_slice(&sig);

        let (parsed_pub, parsed_sig) =
            decode_key_response_26_4(&wire).expect("valid 26.4 ServerboundKeyPacket");
        assert_eq!(parsed_pub, client_kp.public_key_spki());
        assert_eq!(parsed_sig, &sig);

        // Full server-side verification & split cipher roundtrip must succeed
        let server_sk = SessionKeys264::derive_server(
            &server_kp,
            parsed_pub,
            "Steve",
            ProtocolVersion::V26_4.protocol(),
            salt,
            true,
        )
        .expect("derive server keys");
        let expected_sig = server_sk.compute_integrity_digest();
        assert!(ct_eq(&expected_sig, parsed_sig));
        assert_eq!(server_sk.compute_auth_digest(), client_sk.compute_auth_digest());

        // Regression: signatures whose leading bytes decode as large VarInts (e.g. 110, 8632,
        // 957376) used to trigger "buffer underrun: needed N bytes, only 29..31 remaining".
        for first_bytes in [
            [110u8, 0, 0],
            [0x80 | 0x38, 0x43, 0], // VarInt 8632 (2 bytes)
            [0x80 | 0x40, 0x80 | 0x77, 0x3a], // VarInt 957376 (3 bytes)
        ] {
            let mut crafted_sig = [0x5Au8; KEY_RESPONSE_26_4_SIG_LEN];
            crafted_sig[..3].copy_from_slice(&first_bytes);
            let mut crafted_wire = Vec::with_capacity(1 + 44 + 32);
            VarInt(44).encode(&mut crafted_wire);
            crafted_wire.extend_from_slice(client_kp.public_key_spki());
            crafted_wire.extend_from_slice(&crafted_sig);
            let (_, got_sig) = decode_key_response_26_4(&crafted_wire)
                .expect("fixed 32-byte signature must never be parsed as VarInt length");
            assert_eq!(got_sig, &crafted_sig);
        }

        // Truncated signature (31 bytes) and trailing bytes (33 bytes) must be rejected.
        assert!(decode_key_response_26_4(&wire[..wire.len() - 1]).is_err());
        let mut trailing = wire.clone();
        trailing.push(0);
        assert!(decode_key_response_26_4(&trailing).is_err());
    }
}

/// Exact byte length of the MC 26.4+ (`778+`) `ServerboundKeyPacket` HMAC-SHA256 integrity signature.
pub(crate) const KEY_RESPONSE_26_4_SIG_LEN: usize = 32;
/// Maximum byte length accepted for the client X25519 SPKI public key in `ServerboundKeyPacket`.
pub(crate) const KEY_RESPONSE_26_4_MAX_PUB_LEN: usize = 512;

/// Decode MC 26.4+ (`778+`) `ServerboundKeyPacket`:
/// `VarInt(client_pub_len) | client_pub | signature[32]` (fixed 32-byte HMAC-SHA256, no length prefix).
pub(crate) fn decode_key_response_26_4(
    body: &[u8],
) -> Result<(&[u8], &[u8; KEY_RESPONSE_26_4_SIG_LEN])> {
    let mut kr = body;
    let client_pub_len = VarInt::decode(&mut kr)?.0;
    if client_pub_len <= 0 || (client_pub_len as usize) > KEY_RESPONSE_26_4_MAX_PUB_LEN {
        bail!("invalid 26.4 client public key length: {client_pub_len}");
    }
    let client_pub = mc_protocol::take(&mut kr, client_pub_len as usize)?;
    let sig_slice = mc_protocol::take(&mut kr, KEY_RESPONSE_26_4_SIG_LEN)?;
    if !kr.is_empty() {
        bail!("trailing {} bytes in 26.4 Login Key response", kr.len());
    }
    let sig: &[u8; KEY_RESPONSE_26_4_SIG_LEN] = sig_slice
        .try_into()
        .expect("take(32) always returns 32 bytes");
    Ok((client_pub, sig))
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
        || channel.eq_ignore_ascii_case(CLIENT_META_CHANNEL)
        || channel.eq_ignore_ascii_case(BUNGEECORD_CHANNEL)
        || channel.eq_ignore_ascii_case("BungeeCord")
        || channel.eq_ignore_ascii_case("sr:messagechannel")
        || channel.eq_ignore_ascii_case("velocity:player_info")
        || channel.eq_ignore_ascii_case(RESTART_LIMBO_CHANNEL)
        || channel.eq_ignore_ascii_case(VANISH_CHANNEL)
}

/// Backend→proxy vanish-state reports (`<uuid>|1` vanished, `<uuid>|0`
/// visible), consumed by the S2C custom-payload branch in `bridge_play`
/// and reserved against client spoofing in the C2S direction.
pub(crate) const VANISH_CHANNEL: &str = "beichen:vanish";

/// Build the `EdgeClientMeta` payload for a backend join based on client protocol,
/// Bedrock/Floodgate status, and whether `beichen-via` is running in passthrough mode.
pub(crate) fn build_edge_client_meta(
    client_ver: ProtocolVersion,
    is_bedrock: bool,
    passthrough: bool,
) -> EdgeClientMeta {
    let translator_kind = if is_bedrock {
        TRANSLATOR_KIND_GEYSER
    } else if passthrough {
        TRANSLATOR_KIND_NATIVE
    } else {
        TRANSLATOR_KIND_BEICHEN_VIA
    };
    EdgeClientMeta {
        protocol_version: client_ver.protocol(),
        is_bedrock,
        translator_kind,
    }
}

/// Format the login disconnect message for an unknown protocol number using the
/// configured `via.min_protocol..=via.max_protocol` bounds.
pub(crate) fn format_unsupported_protocol_message(proto_num: i32, min_p: i32, max_p: i32) -> String {
    let (min_v, max_v) = crate::status::resolve_protocol_bounds(min_p, max_p);
    format!(
        "Unsupported Minecraft version (protocol {proto_num}). Supported: {} – {} ({min_p}–{max_p}).",
        min_v.name(),
        max_v.name(),
    )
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
            | "log"
            | "register"
            | "reg"
            | "changepassword"
            | "changepass"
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
            | "nlogin"
    ) {
        format!("{first_tok} <redacted>")
    } else {
        cmd_line.to_owned()
    }
}
