//! Native Bedrock Edition UDP (RakNet v11 + NetherNet WebRTC + built-in HTTP
//! signaling) listener and off-tick-thread Tokio session driver.
//!
//! Spawns directly inside `beichen-net` when `[bedrock].enabled = true` in
//! `server.toml`, or on an ephemeral port (`127.0.0.1:0`) for integration tests
//! via [`start_bedrock_listener`] / [`start_bedrock_listener_with_root_key`].

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use beichen_bedrock::auth::{
    parse_login_identity_full, verify_transport_identity_binding, AccountLinkStore,
    SqliteAccountLinkStore, MOJANG_BEDROCK_ROOT_KEY_B64,
};
use beichen_bedrock::bridge::{BedrockNativeOut, JavaToBedrockEncoder};
use beichen_bedrock::config::{BedrockAuthType, CompressionAlgo, GeyserConfig, TransportMode};
use beichen_bedrock::crypto::{server_initiate_handshake, BedrockCipher};
use beichen_bedrock::nethernet::signaling::{spawn_nethernet_signaling, SignalingState};
use beichen_bedrock::proto::batch::{
    decode_batch_with_cipher, encode_batch_with_cipher, RawBedrockPacket,
};
use beichen_bedrock::proto::codec::{BedrockCodec, BedrockProtocolVersion, PROTOCOL_2259};
use beichen_bedrock::proto::inventory::{
    decode_item_stack_request, encode_container_close, encode_player_enchant_options,
    encode_player_hotbar, BedrockEnchantmentInstance, BedrockEnchantmentOption,
    ItemStackRequestAction, ItemStackRequestEntry, ItemStackResponseContainer,
    ItemStackResponseEntry, ItemStackResponseSlot, ItemStackResponseStatus, StackRequestSlotInfo,
};
use beichen_bedrock::proto::io::BedrockBlockPos;
use beichen_bedrock::proto::packets::{
    decode_chat_v2259, decode_client_movement_prediction_sync, decode_command_request,
    decode_container_close_full, decode_request_chunk_radius, decode_request_network_settings,
    decode_respawn, BedrockInventoryTx, PlayStatus, PlayerAuthInputData,
    ResourcePackResponseStatus, PKT_ANIMATE, PKT_BLOCK_ENTITY_DATA, PKT_CHAT,
    PKT_CLIENT_MOVEMENT_PREDICTION_SYNC, PKT_CLIENT_TO_SERVER_HANDSHAKE, PKT_COMMAND_REQUEST,
    PKT_CONTAINER_CLOSE, PKT_DISCONNECT, PKT_EMOTE, PKT_INTERACT, PKT_INVENTORY_TRANSACTION,
    PKT_ITEM_STACK_REQUEST, PKT_LECTERN_UPDATE, PKT_LOGIN, PKT_MOB_EQUIPMENT,
    PKT_MODAL_FORM_RESPONSE, PKT_NETWORK_STACK_LATENCY, PKT_PACKET_VIOLATION_WARNING,
    PKT_PLAYER_ACTION, PKT_PLAYER_AUTH_INPUT, PKT_POSITION_TRACKING_DB_CLIENT_REQUEST,
    PKT_REQUEST_CHUNK_RADIUS, PKT_REQUEST_NETWORK_SETTINGS, PKT_RESOURCE_PACK_CLIENT_RESPONSE,
    PKT_RESPAWN, PKT_SET_LOCAL_PLAYER_AS_INITIALIZED, PKT_SUB_CHUNK_REQUEST, PKT_TEXT,
};
use beichen_bedrock::proto::world_ui::{
    decode_modal_form_response, decode_network_stack_latency, decode_packet_violation_warning,
    decode_sub_chunk_request, encode_network_stack_latency, AIM_ASSIST_ACTION_CLEAR,
};
use beichen_bedrock::raknet::server::spawn_udp_transport;
use beichen_bedrock::raknet::session::BedrockTransportConn;
use bytes::Bytes;
use mc_data::math::{BlockPos, Vec3};
use mc_data::packets::play::{clientbound as jc, serverbound as js};
use mc_protocol::packets::play_serverbound as jsb;
use mc_protocol::{BitSet, BlockHitResult, Encode, Instant as McInstant};
use rand::RngCore;
use tokio::sync::{mpsc, watch};

use crate::bedrock::{
    BedrockAuthInputEvent, BedrockBlockAction, BedrockBlockActionKind, BedrockContainerId,
    BedrockEmoteEvent, BedrockHotbarDropEvent, BedrockInputFlags, BedrockItemUseAction,
    BedrockLecternUpdateEvent, BedrockOutboundEvent, BedrockSessionMeta, BedrockSignUpdateEvent,
    BedrockStackAction, BedrockStackRequest, BedrockStackResponse, BedrockStackResponseStatus,
    BedrockStackSlotInfo, ClientProtocol,
};
use crate::config::Config;
use crate::{ClientInfo, ConnHandle, Handshake, InGate, NetEvent, NetShared, OutMsg, Profile};

/// Running handle for the native Bedrock listener (RakNet UDP + optional NetherNet signaling).
pub struct RunningBedrockListener {
    pub udp_addr: SocketAddr,
    pub signaling_addr: Option<SocketAddr>,
    pub online_players: Arc<AtomicU32>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl RunningBedrockListener {
    /// Gracefully shut down the UDP transport, signaling server, and session dispatcher.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for t in self.tasks {
            t.abort();
            let _ = t.await;
        }
    }
}

/// Convert server `Config` + `[bedrock]` section into a `beichen-bedrock` [`GeyserConfig`].
pub fn build_geyser_config(cfg: &Config) -> GeyserConfig {
    let b = &cfg.bedrock;
    let transport = match b.transport.as_str() {
        "raknet" => TransportMode::RakNet,
        "nethernet" => TransportMode::NetherNet,
        _ => TransportMode::Both,
    };
    let auth_type = match b.auth_type.as_str() {
        "offline" => BedrockAuthType::Offline,
        "online" => BedrockAuthType::Online,
        _ => BedrockAuthType::Floodgate,
    };
    let motd1 = if b.motd_line1.is_empty() {
        cfg.motd.clone()
    } else {
        b.motd_line1.clone()
    };
    let mut g = GeyserConfig::default();
    g.bind = b.bind.clone();
    g.transport = transport;
    g.auth_type = auth_type;
    g.username_prefix = b.username_prefix.clone();
    g.replace_spaces = b.replace_spaces.clone();
    g.motd_line1 = motd1;
    g.motd_line2 = b.motd_line2.clone();
    g.max_players = cfg.max_players.max(1) as u32;
    g.protocol_version = PROTOCOL_2259;
    g.game_version = "1.26.70".into();
    g.compression = CompressionAlgo::Zlib;
    g.compression_threshold = 256;
    g.signaling.advertise_addresses = b.signaling.advertise_addresses.clone();
    g.signaling.http_bind = b.signaling.http_bind.clone();
    g.signaling.tls_cert = b.signaling.tls_cert.clone();
    g.signaling.tls_key = b.signaling.tls_key.clone();
    g.signaling.identity_key_path = b.signaling.identity_key_path.clone();
    g.signaling.trusted_proxies = b.signaling.trusted_proxies.clone();
    g.signaling.require_client_identity = b.signaling.require_client_identity;
    g.signaling.account_link_db = b.signaling.account_link_db.clone();
    g.disable_aim_assist = b.disable_aim_assist;
    g.emote_offhand_swap = b.emote_offhand_swap;
    g
}

/// Start the native Bedrock UDP + NetherNet signaling listener on `cfg.bedrock.bind`.
pub async fn start_bedrock_listener(
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
) -> Result<RunningBedrockListener> {
    start_bedrock_listener_with_root_key(cfg, shared, None).await
}

/// Start the native Bedrock listener with an optional test root public key override
/// (used by `beichen-testkit` for deterministic P-384 ES384 chain verification).
pub async fn start_bedrock_listener_with_root_key(
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
    test_root_key_b64: Option<String>,
) -> Result<RunningBedrockListener> {
    let mut geyser_cfg_val = build_geyser_config(&cfg);
    geyser_cfg_val.test_root_key_b64 = test_root_key_b64;
    let geyser_cfg = Arc::new(geyser_cfg_val);
    let server_guid = geyser_cfg
        .server_guid
        .unwrap_or_else(|| rand::rng().next_u64() | 1);
    let online_players = Arc::new(AtomicU32::new(0));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (conn_tx, mut conn_rx) = mpsc::unbounded_channel::<BedrockTransportConn>();
    let mut tasks = Vec::new();

    let udp_bind = geyser_cfg.bind_addr()?;
    let (udp_addr, media_hub, udp_handle) = spawn_udp_transport(
        Arc::clone(&geyser_cfg),
        udp_bind,
        server_guid,
        Arc::clone(&online_players),
        conn_tx,
        shutdown_rx.clone(),
    )
    .await?;
    tasks.push(udp_handle);

    let signaling_addr = match geyser_cfg.transport {
        TransportMode::NetherNet | TransportMode::Both => {
            let mut sig_bind = geyser_cfg.signaling_bind_addr()?;
            if sig_bind.port() == 0 && geyser_cfg.signaling.http_bind.is_none() {
                sig_bind.set_port(udp_addr.port());
            }
            let sig_state = Arc::new(SignalingState::new(
                Arc::clone(&geyser_cfg),
                server_guid,
                udp_addr.port(),
                Arc::clone(&online_players),
                media_hub,
            ));
            let (addr, h) =
                spawn_nethernet_signaling(sig_state, sig_bind, shutdown_rx.clone()).await?;
            tasks.push(h);
            Some(addr)
        }
        TransportMode::RakNet => None,
    };

    tracing::info!(
        udp = %udp_addr,
        signaling = ?signaling_addr,
        transport = %cfg.bedrock.transport,
        auth = %cfg.bedrock.auth_type,
        "native Bedrock listener ready"
    );

    let disp_cfg = Arc::clone(&cfg);
    let disp_gcfg = Arc::clone(&geyser_cfg);
    let disp_shared = Arc::clone(&shared);
    let disp_online = Arc::clone(&online_players);
    let mut disp_shutdown = shutdown_rx.clone();
    let disp = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = disp_shutdown.changed() => {
                    if *disp_shutdown.borrow() {
                        break;
                    }
                }
                _ = disp_shared.cancel.cancelled() => break,
                maybe = conn_rx.recv() => {
                    let Some(conn) = maybe else { break };
                    let c = Arc::clone(&disp_cfg);
                    let gc = Arc::clone(&disp_gcfg);
                    let s = Arc::clone(&disp_shared);
                    let o = Arc::clone(&disp_online);
                    tokio::spawn(async move {
                        if let Err(e) = run_bedrock_session(conn, c, gc, s, o).await {
                            tracing::debug!(err = %e, "native Bedrock session ended");
                        }
                    });
                }
            }
        }
    });
    tasks.push(disp);

    Ok(RunningBedrockListener {
        udp_addr,
        signaling_addr,
        online_players,
        shutdown_tx,
        tasks,
    })
}

/// Long-running listener entry point for `main.rs` — runs until `shared.cancel` or
/// `shared.handoff_quiesce` fires. During a hot restart, gives active standalone
/// Bedrock sessions a brief flush window to deliver `TransferPacket` (`0x55`) so
/// clients auto-reconnect cleanly once the replacement worker binds UDP.
pub async fn listen_bedrock(cfg: Arc<Config>, shared: Arc<NetShared>) -> Result<()> {
    let running = start_bedrock_listener(cfg, Arc::clone(&shared)).await?;
    tokio::select! {
        biased;
        _ = shared.handoff_quiesce.cancelled() => {
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        _ = shared.cancel.cancelled() => {}
    }
    running.shutdown().await;
    Ok(())
}

/// Resolve the target `(host, port)` embedded in standalone Bedrock `TransferPacket`
/// fallback redirects during a server hot restart.
fn bedrock_transfer_target(gcfg: &GeyserConfig) -> Option<(String, u16)> {
    let addr = gcfg.bind_addr().ok()?;
    let port = addr.port();
    if port == 0 {
        return None;
    }
    if let Ok(public_host) = std::env::var("BEICHEN_BEDROCK_PUBLIC_HOST") {
        let trimmed = public_host.trim();
        if !trimmed.is_empty() {
            return Some((trimmed.to_owned(), port));
        }
    }
    let ip = addr.ip();
    let host = if ip.is_unspecified() {
        "127.0.0.1".to_owned()
    } else {
        ip.to_string()
    };
    Some((host, port))
}

/// Drive one Bedrock connection through NetworkSettings -> Login -> ECDH Encryption ->
/// ResourcePacks -> `NetEvent::Join` -> bidirectional Play bridge via `JavaToBedrockEncoder`.
async fn run_bedrock_session(
    mut conn: BedrockTransportConn,
    cfg: Arc<Config>,
    gcfg: Arc<GeyserConfig>,
    shared: Arc<NetShared>,
    online_players: Arc<AtomicU32>,
) -> Result<()> {
    let mut cipher: Option<BedrockCipher> = None;
    let algo = gcfg.compression;
    let threshold = gcfg.compression_threshold;

    let send_pkts = |tx: &mpsc::UnboundedSender<Vec<u8>>,
                     pkts: &[RawBedrockPacket],
                     comp: bool,
                     ciph: &mut Option<BedrockCipher>|
     -> Result<()> {
        if pkts.is_empty() {
            return Ok(());
        }
        let batch = encode_batch_with_cipher(pkts, comp, algo, threshold, ciph.as_mut())?;
        tx.send(batch)
            .map_err(|_| anyhow!("Bedrock transport closed"))?;
        Ok(())
    };

    // 1. RequestNetworkSettings (0xC1)
    let first_batch = tokio::time::timeout(Duration::from_secs(15), conn.rx.recv())
        .await
        .map_err(|_| anyhow!("timeout waiting for RequestNetworkSettings"))?
        .ok_or_else(|| anyhow!("transport closed before RequestNetworkSettings"))?;
    let first_pkts = decode_batch_with_cipher(&first_batch, false, None)?;
    let req_ns = first_pkts
        .iter()
        .find(|p| p.id == PKT_REQUEST_NETWORK_SETTINGS)
        .ok_or_else(|| anyhow!("first Bedrock packet was not RequestNetworkSettings"))?;
    let client_proto = decode_request_network_settings(&req_ns.body)?;
    tracing::debug!(
        peer = %conn.peer,
        transport = conn.transport_name,
        client_proto,
        "Bedrock RequestNetworkSettings received"
    );
    let codec = BedrockCodec::for_protocol(client_proto)
        .unwrap_or_else(|| BedrockCodec::new(BedrockProtocolVersion::V2259(PROTOCOL_2259)));

    send_pkts(
        &conn.tx,
        &[codec.encode_network_settings(threshold, algo.wire_id())],
        false,
        &mut cipher,
    )?;
    let compression_enabled = true;

    // 2. Login (0x01)
    let login_batch = tokio::time::timeout(Duration::from_secs(20), conn.rx.recv())
        .await
        .map_err(|_| anyhow!("timeout waiting for Login"))?
        .ok_or_else(|| anyhow!("transport closed before Login"))?;
    let login_pkts = decode_batch_with_cipher(&login_batch, compression_enabled, None)?;
    let login_raw = login_pkts
        .iter()
        .find(|p| p.id == PKT_LOGIN)
        .ok_or_else(|| anyhow!("expected Bedrock Login packet"))?;
    let login_data = codec.decode_login(&login_raw.body)?;
    let root_key = gcfg
        .test_root_key_b64
        .as_deref()
        .unwrap_or(MOJANG_BEDROCK_ROOT_KEY_B64);
    let mut identity = parse_login_identity_full(&login_data, &gcfg, root_key, None)?;
    if let Some(ref transport_id) = conn.transport_identity {
        if let Err(err) = verify_transport_identity_binding(&identity, transport_id) {
            let _ = send_pkts(
                &conn.tx,
                &[codec.encode_disconnect("Transport identity mismatch")],
                compression_enabled,
                &mut cipher,
            );
            bail!("Bedrock transport-to-login identity mismatch: {err}");
        }
    }
    if let Some(ref db_path) = gcfg.signaling.account_link_db
        && !identity.xuid.is_empty()
        && let Ok(store) = SqliteAccountLinkStore::open(db_path)
        && let Ok(Some(linked)) = store.lookup_by_xuid(&identity.xuid)
    {
        identity.java_uuid = linked.java_uuid;
        identity.java_username = linked.java_username;
    }
    tracing::info!(
        peer = %conn.peer,
        transport = conn.transport_name,
        bedrock_name = %identity.bedrock_name,
        java_name = %identity.java_username,
        client_proto = login_data.protocol_version,
        game_version = %identity.game_version,
        client_data_bytes = login_data.client_data_jwt.len(),
        "Bedrock Login authenticated"
    );

    // 3. P-384 ECDH Encryption Handshake (when transport is not already DTLS-encrypted)
    if !conn.is_dtls_encrypted() && !identity.client_public_key_b64.is_empty() {
        if let Ok(bundle) = server_initiate_handshake(&identity.client_public_key_b64) {
            send_pkts(
                &conn.tx,
                &[codec.encode_server_to_client_handshake(&bundle.handshake_jwt)],
                compression_enabled,
                &mut cipher,
            )?;
            cipher = Some(bundle.cipher);
            let hs_batch = tokio::time::timeout(Duration::from_secs(15), conn.rx.recv())
                .await
                .map_err(|_| anyhow!("timeout waiting for ClientToServerHandshake"))?
                .ok_or_else(|| anyhow!("transport closed before ClientToServerHandshake"))?;
            let hs_pkts = decode_batch_with_cipher(&hs_batch, compression_enabled, cipher.as_mut())?;
            if !hs_pkts.iter().any(|p| p.id == PKT_CLIENT_TO_SERVER_HANDSHAKE) {
                bail!("expected ClientToServerHandshake (0x04)");
            }
        }
    }

    // 4. PlayStatus(LoginSuccess) + ResourcePacksInfo -> ResourcePackStack -> Completed
    send_pkts(
        &conn.tx,
        &[
            codec.encode_play_status(PlayStatus::LoginSuccess),
            codec.encode_resource_packs_info(),
        ],
        compression_enabled,
        &mut cipher,
    )?;

    let mut packs_done = false;
    let rp_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !packs_done {
        let rem = rp_deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            bail!("timeout during Bedrock resource-pack handshake");
        }
        let batch = tokio::time::timeout(rem, conn.rx.recv())
            .await
            .map_err(|_| anyhow!("timeout waiting for ResourcePackClientResponse"))?
            .ok_or_else(|| anyhow!("transport closed during resource-pack handshake"))?;
        let pkts = decode_batch_with_cipher(&batch, compression_enabled, cipher.as_mut())?;
        for pkt in pkts {
            if pkt.id == PKT_RESOURCE_PACK_CLIENT_RESPONSE {
                let status = codec.decode_resource_pack_client_response(&pkt.body)?;
                tracing::debug!(
                    peer = %conn.peer,
                    ?status,
                    "Bedrock ResourcePackClientResponse"
                );
                match status {
                    ResourcePackResponseStatus::Refused => {
                        let _ = send_pkts(
                            &conn.tx,
                            &[codec.encode_disconnect("Resource packs refused")],
                            compression_enabled,
                            &mut cipher,
                        );
                        return Ok(());
                    }
                    ResourcePackResponseStatus::SendPacks
                    | ResourcePackResponseStatus::HaveAllPacks => {
                        send_pkts(
                            &conn.tx,
                            &[codec.encode_resource_pack_stack(
                                codec.version().default_game_version(),
                            )],
                            compression_enabled,
                            &mut cipher,
                        )?;
                    }
                    ResourcePackResponseStatus::Completed => {
                        packs_done = true;
                        break;
                    }
                }
            }
        }
    }

    // 5. Register ConnHandle & emit NetEvent::Join into the tick thread!
    let conn_id = shared.alloc_id();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<OutMsg>();
    let meta = BedrockSessionMeta {
        xuid: identity.xuid.clone(),
        device_os: identity.device_os,
        input_mode: identity.current_input_mode,
        bedrock_protocol: codec.wire_protocol(),
        skin_id: identity.skin.skin_id.clone(),
    };
    let handle = Arc::new(ConnHandle::new_bedrock(
        conn_id,
        out_tx,
        conn.peer,
        meta.clone(),
    ));
    handle
        .compression
        .store(cfg.compression_threshold, Ordering::Relaxed);
    *handle.uuid.lock() = Some(identity.java_uuid);
    *handle.name.lock() = Some(identity.java_username.clone());
    shared.conns.lock().insert(conn_id, handle.clone());
    online_players.fetch_add(1, Ordering::Relaxed);

    let _ = shared.inbound.send(NetEvent::Connected(conn_id));
    let profile = Profile {
        uuid: identity.java_uuid,
        name: identity.java_username.clone(),
        properties: Vec::new(),
        address: conn.peer,
    };
    let vd = cfg.bedrock.view_distance.clamp(2, 64);
    let client_info = ClientInfo {
        locale: if identity.language_code.is_empty() {
            "en_us".into()
        } else {
            identity.language_code.to_ascii_lowercase()
        },
        view_distance: vd.min(i8::MAX as i32) as i8,
        ..ClientInfo::default()
    };
    let handshake = Handshake {
        host: cfg.bedrock.bind.clone(),
        port: conn.peer.port(),
        protocol_version: mc_data::PROTOCOL_VERSION,
    };
    let _ = shared.inbound.send(NetEvent::Join(Box::new(crate::JoinEvent {
        conn: conn_id,
        profile,
        client_info,
        brand: Some(format!("bedrock-{}", codec.wire_protocol())),
        handshake,
        channels: BTreeSet::new(),
        playerdata: None,
        stats: None,
        advancements: None,
        save_generation: 0,
        protocol: ClientProtocol::Bedrock(meta),
    })));

    // 6. Bidirectional Play loop powered by `JavaToBedrockEncoder`
    let in_gate = InGate::new();
    let mut encoder = JavaToBedrockEncoder::new(
        identity,
        codec.wire_protocol(),
        codec.version().default_game_version().to_string(),
        vd,
        cfg.bedrock.show_coordinates,
    );
    let mut action_seq = 0i32;
    let mut last_inbound = tokio::time::Instant::now();
    let mut latency_seq = 1u64;
    let (skin_tx, mut skin_rx) =
        mpsc::unbounded_channel::<(uuid::Uuid, beichen_bedrock::auth::BedrockSkin)>();
    let mut idle_tick = tokio::time::interval(Duration::from_secs(10));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    'play: loop {
        tokio::select! {
            biased;
            _ = shared.handoff_quiesce.cancelled() => {
                if let Some((host, port)) = bedrock_transfer_target(&gcfg) {
                    tracing::info!(
                        conn_id,
                        %host,
                        port,
                        "hot restart: sending Bedrock TransferPacket fallback to standalone client"
                    );
                    let pkt = codec.encode_transfer(&host, port);
                    let _ = send_pkts(&conn.tx, &[pkt], compression_enabled, &mut cipher);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                break;
            }
            _ = shared.cancel.cancelled() => break,
            Some((skin_uuid, fetched_skin)) = skin_rx.recv() => {
                let refresh_pkts = encoder.encode_skin_refresh(skin_uuid, fetched_skin);
                if !refresh_pkts.is_empty() {
                    let _ = send_pkts(
                        &conn.tx,
                        &refresh_pkts,
                        compression_enabled,
                        &mut cipher,
                    );
                }
            }
            _ = idle_tick.tick() => {
                if last_inbound.elapsed() >= Duration::from_secs(60) {
                    tracing::info!(
                        "Bedrock session {} idle timeout after {:?}",
                        conn_id,
                        last_inbound.elapsed()
                    );
                    break;
                }
                // Keepalive ping so clients paused / alt-tabbed still echo a response.
                latency_seq = latency_seq.wrapping_add(1);
                let _ = send_pkts(
                    &conn.tx,
                    &[encode_network_stack_latency(latency_seq * 1_000_000, true)],
                    compression_enabled,
                    &mut cipher,
                );
            }
            maybe_in = conn.rx.recv() => {
                let Some(batch) = maybe_in else {
                    tracing::info!(conn_id, "Bedrock play loop exiting: transport rx closed by peer");
                    break;
                };
                last_inbound = tokio::time::Instant::now();
                let pkts = match decode_batch_with_cipher(&batch, compression_enabled, cipher.as_mut()) {
                    Ok(pkts) => pkts,
                    Err(e) => {
                        tracing::warn!(conn_id, batch_len = batch.len(), err = %e, "Bedrock play loop exiting: inbound batch decode failed");
                        break;
                    }
                };
                for pkt in pkts {
                    match pkt.id {
                        PKT_DISCONNECT => {
                            let preview = String::from_utf8_lossy(&pkt.body);
                            tracing::info!(conn_id, body_len = pkt.body.len(), body = %preview, "Bedrock client sent Disconnect");
                            break 'play;
                        }
                        PKT_PLAYER_AUTH_INPUT => {
                            match codec.decode_player_auth_input(&pkt.body) {
                                Ok(auth) => {
                                    let on_ground = (auth.input_flags & (1u64 << 50)) != 0
                                        && auth.delta.y <= 0.01;
                                    encoder.sync_client_pose(
                                        auth.position.x,
                                        auth.position.y,
                                        auth.position.z,
                                        auth.yaw,
                                        auth.pitch,
                                        on_ground,
                                        auth.tick,
                                    );
                                    let mut ev = map_auth_input(&auth);
                                    // Intercept clicks & punches on cached Java ItemFrame / GlowItemFrame
                                    // blocks (Bedrock models frames as blocks) back into Java entity actions.
                                    if let Some(ref ii) = auth.item_interaction
                                        && ii.action_type == 0
                                    {
                                        if let Some(frame_eid) = encoder.item_frame_at(ii.block_pos) {
                                            let mut body = Vec::new();
                                            jsb::Interact {
                                                entity_id: frame_eid,
                                                hand: 0,
                                                location: Vec3::new(0.0, 0.0, 0.0),
                                                using_secondary_action: ev.flags.sneaking,
                                            }
                                            .encode(&mut body);
                                            let _ = shared.queue_play_packet(
                                                conn_id,
                                                js::INTERACT,
                                                Bytes::from(body),
                                                &in_gate,
                                            );
                                            ev.item_use = None;
                                        } else {
                                            encoder.set_last_interacted_block(ii.block_pos);
                                        }
                                    }
                                    if !ev.block_actions.is_empty() {
                                        let mut filtered = Vec::with_capacity(ev.block_actions.len());
                                        for ba in ev.block_actions.drain(..) {
                                            let bp = BedrockBlockPos::new(ba.pos[0], ba.pos[1], ba.pos[2]);
                                            if let Some(frame_eid) = encoder.item_frame_at(bp) {
                                                if matches!(
                                                    ba.kind,
                                                    BedrockBlockActionKind::StartBreak
                                                        | BedrockBlockActionKind::PredictDestroyBlock
                                                ) {
                                                    let mut body = Vec::new();
                                                    jsb::Attack { entity_id: frame_eid }.encode(&mut body);
                                                    let _ = shared.queue_play_packet(
                                                        conn_id,
                                                        js::ATTACK,
                                                        Bytes::from(body),
                                                        &in_gate,
                                                    );
                                                }
                                            } else {
                                                filtered.push(ba);
                                            }
                                        }
                                        ev.block_actions = filtered;
                                    }
                                    if let Some(ref req) = auth.item_stack_request {
                                        match map_stack_request(req) {
                                            Ok(mapped) => {
                                                let _ = shared.inbound.send(
                                                    NetEvent::BedrockItemStackRequest {
                                                        conn: conn_id,
                                                        requests: vec![mapped],
                                                    },
                                                );
                                            }
                                            Err(bad_id) => {
                                                let err_pkts = encoder.on_bedrock_native(
                                                    &BedrockNativeOut::ItemStackResponse(vec![
                                                        ItemStackResponseEntry {
                                                            status: ItemStackResponseStatus::Error,
                                                            request_id: bad_id,
                                                            containers: Vec::new(),
                                                        },
                                                    ]),
                                                );
                                                let _ = send_pkts(
                                                    &conn.tx,
                                                    &err_pkts,
                                                    compression_enabled,
                                                    &mut cipher,
                                                );
                                            }
                                        }
                                    }
                                    let _ = shared.inbound.send(NetEvent::BedrockAuthInput {
                                        conn: conn_id,
                                        input: Box::new(ev),
                                    });
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        conn_id,
                                        body_len = pkt.body.len(),
                                        err = %err,
                                        "Bedrock PlayerAuthInput decode failed"
                                    );
                                }
                            }
                        }
                        PKT_ITEM_STACK_REQUEST => {
                            match decode_item_stack_request(&pkt.body) {
                                Ok(reqs) => {
                                    let mut mapped = Vec::with_capacity(reqs.len());
                                    let mut rejected = Vec::new();
                                    for req in &reqs {
                                        match map_stack_request(req) {
                                            Ok(r) => mapped.push(r),
                                            Err(bad_id) => rejected.push(ItemStackResponseEntry {
                                                status: ItemStackResponseStatus::Error,
                                                request_id: bad_id,
                                                containers: Vec::new(),
                                            }),
                                        }
                                    }
                                    if !rejected.is_empty() {
                                        let err_pkts = encoder.on_bedrock_native(
                                            &BedrockNativeOut::ItemStackResponse(rejected),
                                        );
                                        let _ = send_pkts(
                                            &conn.tx,
                                            &err_pkts,
                                            compression_enabled,
                                            &mut cipher,
                                        );
                                    }
                                    if !mapped.is_empty() {
                                        let _ = shared.inbound.send(NetEvent::BedrockItemStackRequest {
                                            conn: conn_id,
                                            requests: mapped,
                                        });
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        "Bedrock conn {} ItemStackRequest decode failed ({} bytes): {err}",
                                        conn_id,
                                        pkt.body.len()
                                    );
                                }
                            }
                        }
                        PKT_MODAL_FORM_RESPONSE => {
                            if let Ok(resp) = decode_modal_form_response(&pkt.body) {
                                let _ = shared.inbound.send(NetEvent::BedrockModalFormResponse {
                                    conn: conn_id,
                                    form_id: resp.form_id,
                                    response_json: resp.response_json,
                                });
                            }
                        }
                        PKT_REQUEST_CHUNK_RADIUS => {
                            if let Ok(radius) = decode_request_chunk_radius(&pkt.body) {
                                let _ = shared.inbound.send(NetEvent::BedrockChunkRadius {
                                    conn: conn_id,
                                    radius,
                                });
                            }
                        }
                        PKT_SUB_CHUNK_REQUEST => {
                            if let Ok(req) = decode_sub_chunk_request(&pkt.body) {
                                let _ = shared.inbound.send(NetEvent::BedrockSubChunkRequest {
                                    conn: conn_id,
                                    dimension: req.dimension,
                                    base_pos: [req.base_position.x, req.base_position.y, req.base_position.z],
                                    offsets: req.offsets.into_iter().map(|o| [o.dx, o.dy, o.dz]).collect(),
                                });
                            }
                        }
                        PKT_TEXT => {
                            if let Ok((_, _, msg)) = codec.decode_text(&pkt.body) {
                                let mut body = Vec::new();
                                jsb::Chat {
                                    message: msg,
                                    time_stamp: McInstant(0),
                                    salt: 0,
                                    signature: None,
                                    last_seen_offset: 0,
                                    last_seen_acknowledged: BitSet::new(),
                                    last_seen_checksum: 0,
                                }
                                .encode(&mut body);
                                let _ = shared.queue_play_packet(conn_id, js::CHAT, Bytes::from(body), &in_gate);
                            }
                        }
                        PKT_CHAT => {
                            if let Ok((_author, msg)) = decode_chat_v2259(&pkt.body)
                                && !msg.is_empty()
                            {
                                let mut body = Vec::new();
                                jsb::Chat {
                                    message: msg,
                                    time_stamp: McInstant(0),
                                    salt: 0,
                                    signature: None,
                                    last_seen_offset: 0,
                                    last_seen_acknowledged: BitSet::new(),
                                    last_seen_checksum: 0,
                                }
                                .encode(&mut body);
                                let _ = shared.queue_play_packet(conn_id, js::CHAT, Bytes::from(body), &in_gate);
                            }
                        }
                        PKT_COMMAND_REQUEST => {
                            if let Ok(cmd) = decode_command_request(&pkt.body) {
                                let clean = cmd.strip_prefix('/').unwrap_or(&cmd).to_string();
                                let mut body = Vec::new();
                                jsb::ChatCommand { command: clean }.encode(&mut body);
                                let _ = shared.queue_play_packet(conn_id, js::CHAT_COMMAND, Bytes::from(body), &in_gate);
                            }
                        }
                        PKT_MOB_EQUIPMENT => {
                            if let Ok(slot) = codec.decode_mob_equipment_hotbar(&pkt.body) {
                                let mut body = Vec::new();
                                jsb::SetCarriedItem { slot: i16::from(slot) }.encode(&mut body);
                                let _ = shared.queue_play_packet(conn_id, js::SET_CARRIED_ITEM, Bytes::from(body), &in_gate);
                            }
                        }
                        PKT_CONTAINER_CLOSE => {
                            if let Ok((win_id, ctype, server_side)) = decode_container_close_full(&pkt.body) {
                                encoder.note_client_container_close(win_id);
                                // Bedrock requires the server to echo ContainerClose(server_initiated=false)
                                // ONLY for client-initiated closes (`!server_side`). When `server_side == true`,
                                // the client is acknowledging a server-initiated ContainerClose; echoing `false`
                                // triggers a retail PacketViolationWarning.
                                if !server_side {
                                    let _ = send_pkts(
                                        &conn.tx,
                                        &[encode_container_close(win_id, ctype, false)],
                                        compression_enabled,
                                        &mut cipher,
                                    );
                                }
                                let mut body = Vec::new();
                                jsb::ContainerClose { container_id: i32::from(win_id) }.encode(&mut body);
                                let _ = shared.queue_play_packet(conn_id, js::CONTAINER_CLOSE, Bytes::from(body), &in_gate);
                            }
                        }
                        PKT_PLAYER_ACTION => {
                            if let Ok((_, action, bpos, face)) = codec.decode_player_action(&pkt.body) {
                                action_seq = action_seq.wrapping_add(1);
                                let pos = BlockPos::new(bpos.x, bpos.y, bpos.z);
                                if let Some(frame_eid) = encoder.item_frame_at(bpos) {
                                    if matches!(action, 0 | 2 | 13) {
                                        let mut body = Vec::new();
                                        jsb::Attack { entity_id: frame_eid }.encode(&mut body);
                                        let _ = shared.queue_play_packet(
                                            conn_id,
                                            js::ATTACK,
                                            Bytes::from(body),
                                            &in_gate,
                                        );
                                    }
                                    continue;
                                }
                                let java_action = match action {
                                    0 => Some(0), // START_DESTROY_BLOCK
                                    1 => Some(2), // ABORT_DESTROY_BLOCK (26.3 ordinal)
                                    2 | 13 => Some(3), // STOP_DESTROY_BLOCK (26.3 ordinal)
                                    7 => {
                                        // Respawn -> ClientCommand(PERFORM_RESPAWN = 0)
                                        let mut body = Vec::new();
                                        jsb::ClientCommand { action: 0 }.encode(&mut body);
                                        let _ = shared.queue_play_packet(conn_id, js::CLIENT_COMMAND, Bytes::from(body), &in_gate);
                                        None
                                    }
                                    14 => {
                                        // DimensionChangeAck: Bedrock is ready to receive PlayerSpawn + local metadata,
                                        // and the server should immediately mark the player loaded after dimension change.
                                        let ack_pkts = encoder.on_dimension_change_ack();
                                        let _ = send_pkts(
                                            &conn.tx,
                                            &ack_pkts,
                                            compression_enabled,
                                            &mut cipher,
                                        );
                                        let _ = shared.queue_play_packet(
                                            conn_id,
                                            js::PLAYER_LOADED,
                                            Bytes::new(),
                                            &in_gate,
                                        );
                                        None
                                    }
                                    _ => None,
                                };
                                if let Some(act) = java_action {
                                    let mut body = Vec::new();
                                    jsb::PlayerAction {
                                        action: act,
                                        pos,
                                        direction: face.clamp(0, 5) as u8,
                                        sequence: action_seq,
                                    }
                                    .encode(&mut body);
                                    let _ = shared.queue_play_packet(conn_id, js::PLAYER_ACTION, Bytes::from(body), &in_gate);
                                }
                            }
                        }
                        PKT_INVENTORY_TRANSACTION => {
                            if let Ok(tx) = codec.decode_inventory_transaction(&pkt.body) {
                                action_seq = action_seq.wrapping_add(1);
                                match tx {
                                    BedrockInventoryTx::ItemUse {
                                        action_type,
                                        block_pos,
                                        face,
                                        click_pos,
                                        ..
                                    } => {
                                        if action_type == 0 {
                                            if let Some(frame_eid) = encoder.item_frame_at(block_pos) {
                                                let mut body = Vec::new();
                                                jsb::Interact {
                                                    entity_id: frame_eid,
                                                    hand: 0,
                                                    location: Vec3::new(0.0, 0.0, 0.0),
                                                    using_secondary_action: false,
                                                }
                                                .encode(&mut body);
                                                let _ = shared.queue_play_packet(
                                                    conn_id,
                                                    js::INTERACT,
                                                    Bytes::from(body),
                                                    &in_gate,
                                                );
                                            } else {
                                                encoder.set_last_interacted_block(block_pos);
                                                let mut body = Vec::new();
                                                jsb::UseItemOn {
                                                    hand: 0,
                                                    block_hit: BlockHitResult {
                                                        pos: BlockPos::new(block_pos.x, block_pos.y, block_pos.z),
                                                        direction: face.clamp(0, 5) as u8,
                                                        cursor: Vec3::new(
                                                            click_pos.x as f64,
                                                            click_pos.y as f64,
                                                            click_pos.z as f64,
                                                        ),
                                                        inside: false,
                                                        world_border_hit: false,
                                                    },
                                                    sequence: action_seq,
                                                }
                                                .encode(&mut body);
                                                let _ = shared.queue_play_packet(conn_id, js::USE_ITEM_ON, Bytes::from(body), &in_gate);
                                            }
                                        } else if action_type == 1 {
                                            let mut body = Vec::new();
                                            jsb::UseItem {
                                                hand: 0,
                                                sequence: action_seq,
                                                y_rot: encoder.yaw,
                                                x_rot: encoder.pitch,
                                            }
                                            .encode(&mut body);
                                            let _ = shared.queue_play_packet(conn_id, js::USE_ITEM, Bytes::from(body), &in_gate);
                                        }
                                    }
                                    BedrockInventoryTx::ItemUseOnEntity {
                                        entity_runtime_id,
                                        action_type,
                                        ..
                                    } => {
                                        let target_id = entity_runtime_id as i32;
                                        if action_type == 1 {
                                            // Attack
                                            let mut body = Vec::new();
                                            jsb::Attack { entity_id: target_id }.encode(&mut body);
                                            let _ = shared.queue_play_packet(conn_id, js::ATTACK, Bytes::from(body), &in_gate);
                                        } else {
                                            // Interact
                                            let mut body = Vec::new();
                                            jsb::Interact {
                                                entity_id: target_id,
                                                hand: 0,
                                                location: Vec3::new(0.0, 0.0, 0.0),
                                                using_secondary_action: false,
                                            }
                                            .encode(&mut body);
                                            let _ = shared.queue_play_packet(conn_id, js::INTERACT, Bytes::from(body), &in_gate);
                                        }
                                    }
                                    BedrockInventoryTx::ItemRelease { .. } => {
                                        let mut body = Vec::new();
                                        jsb::PlayerAction {
                                            action: 6, // RELEASE_USE_ITEM (26.3 ordinal)
                                            pos: BlockPos::new(0, 0, 0),
                                            direction: 0,
                                            sequence: action_seq,
                                        }
                                        .encode(&mut body);
                                        let _ = shared.queue_play_packet(conn_id, js::PLAYER_ACTION, Bytes::from(body), &in_gate);
                                    }
                                    BedrockInventoryTx::Normal => {}
                                    BedrockInventoryTx::NormalActions {
                                        legacy_request_id,
                                        actions,
                                    } => {
                                        // Hotbar Q / Ctrl+Q drop: SourceType=2 (World) with new_item.count > 0
                                        // paired with SourceType=0 (Container, window_id=0) identifying the slot.
                                        if let Some(wd) = actions
                                            .iter()
                                            .find(|a| a.source_type == 2 && a.new_item.count > 0)
                                        {
                                            let inv_act = actions
                                                .iter()
                                                .find(|a| a.source_type == 0 && a.window_id == 0);
                                            let slot = inv_act
                                                .map(|a| a.inventory_slot.min(u8::MAX as u32) as u8)
                                                .unwrap_or(0);
                                            let count = wd.new_item.count.min(u8::MAX as u16) as u8;
                                            let _ = shared.inbound.send(NetEvent::BedrockHotbarDrop {
                                                conn: conn_id,
                                                event: BedrockHotbarDropEvent {
                                                    slot,
                                                    count,
                                                    legacy_request_id,
                                                },
                                            });
                                        }
                                        if legacy_request_id != 0 {
                                            let ack = encoder.on_bedrock_native(
                                                &BedrockNativeOut::ItemStackResponse(vec![
                                                    ItemStackResponseEntry {
                                                        status: ItemStackResponseStatus::Ok,
                                                        request_id: legacy_request_id,
                                                        containers: Vec::new(),
                                                    },
                                                ]),
                                            );
                                            let _ = send_pkts(
                                                &conn.tx,
                                                &ack,
                                                compression_enabled,
                                                &mut cipher,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        PKT_INTERACT => {
                            if let Ok((action_type, _target_rid)) = codec.decode_interact(&pkt.body) {
                                match action_type {
                                    3 => {
                                        // InteractActionLeaveVehicle (3)
                                        let _ = shared.inbound.send(NetEvent::BedrockLeaveVehicle {
                                            conn: conn_id,
                                        });
                                    }
                                    6 => {
                                        // InteractActionOpenInventory (6): Bedrock expects server ContainerOpen
                                        // with WindowIDInventory (0), ContainerTypeInventory (0xFF / -1),
                                        // and the player's own entity unique ID to open the inventory UI.
                                        let open_pkt = codec.encode_container_open(
                                            0,
                                            0xFF,
                                            BedrockBlockPos::new(
                                                encoder.pos_x as i32,
                                                encoder.pos_y as i32,
                                                encoder.pos_z as i32,
                                            ),
                                            i64::from(encoder.player_entity_id),
                                        );
                                        let _ = send_pkts(
                                            &conn.tx,
                                            &[open_pkt],
                                            compression_enabled,
                                            &mut cipher,
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        PKT_BLOCK_ENTITY_DATA => {
                            if let Ok((bpos, nbt)) = codec.decode_block_entity_data(&pkt.body) {
                                let id = nbt.get_str("id").unwrap_or("");
                                let front = nbt
                                    .get("FrontText")
                                    .and_then(|t| t.as_compound())
                                    .and_then(|c| c.get_str("Text"))
                                    .or_else(|| nbt.get_str("Text"));
                                let back = nbt
                                    .get("BackText")
                                    .and_then(|t| t.as_compound())
                                    .and_then(|c| c.get_str("Text"));
                                if matches!(id, "Sign" | "HangingSign")
                                    || front.is_some()
                                    || back.is_some()
                                {
                                    let _ = shared.inbound.send(NetEvent::BedrockSignUpdate {
                                        conn: conn_id,
                                        event: BedrockSignUpdateEvent {
                                            pos: [bpos.x, bpos.y, bpos.z],
                                            front_text: front.unwrap_or("").to_string(),
                                            back_text: back.unwrap_or("").to_string(),
                                        },
                                    });
                                }
                            }
                        }
                        PKT_ANIMATE => {
                            if let Ok((action, _rid)) = codec.decode_animate(&pkt.body)
                                && action == 1
                            {
                                // SwingArm -> Java 26.3 ServerboundPunchPacket (unit body).
                                let _ = shared.queue_play_packet(
                                    conn_id,
                                    js::PUNCH,
                                    Bytes::new(),
                                    &in_gate,
                                );
                            }
                        }
                        PKT_RESPAWN => {
                            if let Ok((_pos, state, _rid)) = decode_respawn(&pkt.body)
                                && state == 2
                            {
                                // RespawnStateClientReadyToSpawn (2): player clicked Respawn.
                                tracing::info!(conn_id, "Bedrock client requested respawn (state=2)");
                                let mut body = Vec::new();
                                jsb::ClientCommand { action: 0 }.encode(&mut body);
                                let _ = shared.queue_play_packet(
                                    conn_id,
                                    js::CLIENT_COMMAND,
                                    Bytes::from(body),
                                    &in_gate,
                                );
                            }
                        }
                        PKT_SET_LOCAL_PLAYER_AS_INITIALIZED => {
                            tracing::info!(conn_id, "Bedrock client sent SetLocalPlayerAsInitialized!");
                            let _ = shared.queue_play_packet(conn_id, js::PLAYER_LOADED, Bytes::new(), &in_gate);
                        }
                        PKT_PACKET_VIOLATION_WARNING => {
                            if let Ok(w) = decode_packet_violation_warning(&pkt.body) {
                                tracing::warn!(
                                    conn_id,
                                    vtype = w.violation_type,
                                    severity = w.severity,
                                    bad_pkt_id = w.packet_id,
                                    bad_pkt_hex = format!("0x{:02X}", w.packet_id),
                                    context = %w.context,
                                    "Bedrock client reported PacketViolationWarning!"
                                );
                            } else {
                                tracing::warn!(
                                    conn_id,
                                    body_len = pkt.body.len(),
                                    "Bedrock client reported PacketViolationWarning (unparseable)"
                                );
                            }
                        }
                        PKT_NETWORK_STACK_LATENCY => {
                            if let Ok((ts, from_server)) = decode_network_stack_latency(&pkt.body)
                                && !from_server
                            {
                                let _ = send_pkts(
                                    &conn.tx,
                                    &[encode_network_stack_latency(ts, false)],
                                    compression_enabled,
                                    &mut cipher,
                                );
                            }
                        }
                        PKT_EMOTE => {
                            if cfg.bedrock.emote_offhand_swap
                                && let Ok(emote) = codec.decode_emote(&pkt.body)
                            {
                                let _ = shared.inbound.send(NetEvent::BedrockEmote {
                                    conn: conn_id,
                                    event: BedrockEmoteEvent {
                                        emote_id: emote.emote_id,
                                    },
                                });
                            }
                        }
                        PKT_LECTERN_UPDATE => {
                            if let Ok(lu) = codec.decode_lectern_update(&pkt.body) {
                                let _ = shared.inbound.send(NetEvent::BedrockLecternUpdate {
                                    conn: conn_id,
                                    event: BedrockLecternUpdateEvent {
                                        pos: [lu.pos.x, lu.pos.y, lu.pos.z],
                                        page: lu.page,
                                        page_count: lu.page_count,
                                        drop_book: lu.drop_book,
                                    },
                                });
                            }
                        }
                        PKT_POSITION_TRACKING_DB_CLIENT_REQUEST => {
                            if let Ok((_req_action, tracking_id)) =
                                codec.decode_position_tracking_db_client_request(&pkt.body)
                            {
                                let resp = encoder.handle_position_tracking_request(tracking_id);
                                let _ = send_pkts(
                                    &conn.tx,
                                    &[resp],
                                    compression_enabled,
                                    &mut cipher,
                                );
                            }
                        }
                        PKT_CLIENT_MOVEMENT_PREDICTION_SYNC => {
                            if let Ok(sync) = decode_client_movement_prediction_sync(&pkt.body) {
                                tracing::debug!(
                                    conn_id,
                                    flags_lo = format!("0x{:x}", sync.actor_flags_low),
                                    flags_hi = format!("0x{:x}", sync.actor_flags_high),
                                    scale = sync.bounding_box_scale,
                                    bbox_w = sync.bounding_box_width,
                                    bbox_h = sync.bounding_box_height,
                                    speed = sync.movement_speed,
                                    jump = sync.jump_strength,
                                    flying = sync.flying,
                                    "Bedrock ClientMovementPredictionSync diagnostic"
                                );
                            }
                        }
                        // Client-side visual/telemetry hints handled server-authoritatively:
                        // 0x1B = ActorEvent (client eating-bite echo), 0x166 = ServerboundCursorItemDrag.
                        beichen_bedrock::proto::packets::PKT_ACTOR_EVENT | 0x166 => {}
                        other_id => {
                            tracing::debug!(
                                conn_id,
                                pkt_id = other_id,
                                pkt_hex = format!("0x{:02X}", other_id),
                                body_len = pkt.body.len(),
                                "Bedrock inbound packet"
                            );
                        }
                    }
                }
            }
            maybe_out = out_rx.recv() => {
                let Some(first_msg) = maybe_out else {
                    tracing::info!(conn_id, "Bedrock play loop exiting: server closed out_rx");
                    break;
                };
                let mut out_pkts: Vec<RawBedrockPacket> = Vec::new();
                let mut out_bytes = 0usize;
                let mut should_close = false;
                let mut close_reason: Option<String> = None;
                let mut pending = Some(first_msg);
                let mut coalesced = 0usize;
                while let Some(msg) = pending.take() {
                    match msg {
                        OutMsg::BedrockNative(ev) => match ev {
                            BedrockOutboundEvent::CloseForms => {
                                let p = beichen_bedrock::forms::encode_close_form();
                                out_bytes += p.body.len() + 4;
                                out_pkts.push(p);
                            }
                            BedrockOutboundEvent::OpenContainer(spec) => {
                                let p = encoder.encode_open_container_override(
                                    spec.window_id,
                                    spec.container_type,
                                    BedrockBlockPos::new(spec.pos[0], spec.pos[1], spec.pos[2]),
                                    spec.entity_unique_id,
                                    spec.local_slot_count,
                                    spec.java_menu_type,
                                );
                                out_bytes += p.body.len() + 4;
                                out_pkts.push(p);
                            }
                            BedrockOutboundEvent::CloseContainer(spec) => {
                                let p = encoder.encode_close_container_override(
                                    spec.window_id,
                                    spec.container_type,
                                    spec.server_initiated,
                                );
                                out_bytes += p.body.len() + 4;
                                out_pkts.push(p);
                            }
                            BedrockOutboundEvent::EnchantOptions(opts) => {
                                let mapped: Vec<BedrockEnchantmentOption> = opts
                                    .into_iter()
                                    .map(|o| BedrockEnchantmentOption {
                                        cost: o.cost.min(u8::MAX as u32) as u8,
                                        slot: o.slot_flags as i32,
                                        equip_enchantments: Vec::new(),
                                        held_enchantments: Vec::new(),
                                        self_enchantments: o
                                            .enchantments
                                            .into_iter()
                                            .map(|(enchant_type, level)| {
                                                BedrockEnchantmentInstance {
                                                    enchant_type,
                                                    level,
                                                }
                                            })
                                            .collect(),
                                        name: o.name,
                                        recipe_network_id: o.recipe_network_id,
                                    })
                                    .collect();
                                let p = encode_player_enchant_options(&mapped);
                                out_bytes += p.body.len() + 4;
                                out_pkts.push(p);
                            }
                            BedrockOutboundEvent::HotbarSelect { slot } => {
                                let p = encode_player_hotbar(slot, 0, true);
                                out_bytes += p.body.len() + 4;
                                out_pkts.push(p);
                            }
                            BedrockOutboundEvent::SyncSlot {
                                window_id,
                                slot,
                                item,
                            } => {
                                let maps = beichen_bedrock::mapping::BedrockMappings::global();
                                let br_item = encoder.java_slot_to_bedrock_with_encoder(&item, maps);
                                let mut emitted = Vec::new();
                                let p = encoder.codec.encode_inventory_slot_tracked(
                                    u32::from(window_id),
                                    slot,
                                    &br_item,
                                    &mut emitted,
                                );
                                crate::bedrock::push_emitted_slot_ids(conn_id, &emitted);
                                out_bytes += p.body.len() + 4;
                                out_pkts.push(p);
                            }
                            BedrockOutboundEvent::EatingItem { runtime_id, item } => {
                                let maps = beichen_bedrock::mapping::BedrockMappings::global();
                                let br_item = encoder.java_slot_to_bedrock_with_encoder(&item, maps);
                                if br_item.network_id != 0 {
                                    let data = (br_item.network_id << 16) | (br_item.metadata as i32 & 0xFFFF);
                                    let p = encoder.codec.encode_actor_event(
                                        runtime_id,
                                        beichen_bedrock::bridge::tables::actor_event::FEED,
                                        data,
                                    );
                                    out_bytes += p.body.len() + 4;
                                    out_pkts.push(p);
                                }
                            }
                            BedrockOutboundEvent::Disconnect { reason } => {
                                close_reason = Some(format!("BedrockNative::Disconnect({reason})"));
                                out_pkts.extend(encoder.on_bedrock_native(&BedrockNativeOut::Disconnect { reason }));
                                should_close = true;
                            }
                            other => {
                                if let Some(native) = to_native_out(other) {
                                    for p in encoder.on_bedrock_native(&native) {
                                        out_bytes += p.body.len() + 4;
                                        out_pkts.push(p);
                                    }
                                }
                            }
                        },
                        OutMsg::JavaPacketForBedrock { id, body } => {
                            // Direct `ChunkIo` streams `LevelChunkRaw` / `SubChunkRaw` natively;
                            // skip Java `LevelChunkWithLight` completely.
                            if id != jc::LEVEL_CHUNK_WITH_LIGHT {
                                let res = encoder.on_java_packet(id, &body);
                                crate::bedrock::push_emitted_slot_ids(conn_id, &res.emitted_slot_ids);
                                for p in res.to_bedrock {
                                    out_bytes += p.body.len() + 4;
                                    out_pkts.push(p);
                                }
                                if id == jc::LOGIN && cfg.bedrock.disable_aim_assist {
                                    let p = codec.encode_client_camera_aim_assist(
                                        "",
                                        AIM_ASSIST_ACTION_CLEAR,
                                        false,
                                    );
                                    out_bytes += p.body.len() + 4;
                                    out_pkts.push(p);
                                }
                                for (suuid, surl, sslim, scape) in res.pending_skin_fetches {
                                    let tx = skin_tx.clone();
                                    tokio::spawn(async move {
                                        if let Ok(skin) = beichen_bedrock::skin::JavaSkinCache::global()
                                            .fetch_and_cache_with_cape(&surl, sslim, scape.as_deref())
                                            .await
                                        {
                                            let _ = tx.send((suuid, skin));
                                        }
                                    });
                                }
                                for (ack_id, ack_body) in res.java_acks {
                                    if ack_id == js::KEEP_ALIVE
                                        && last_inbound.elapsed() >= Duration::from_secs(50)
                                    {
                                        continue;
                                    }
                                    let _ = shared.queue_play_packet(
                                        conn_id,
                                        ack_id,
                                        Bytes::from(ack_body),
                                        &in_gate,
                                    );
                                }
                                if let Some(r) = res.disconnect_reason {
                                    close_reason = Some(format!("JavaPacket::Disconnect({r})"));
                                    should_close = true;
                                }
                            }
                        }
                        OutMsg::Disconnect { reason, .. } => {
                            let plain = reason.to_plain();
                            close_reason = Some(format!("OutMsg::Disconnect({plain})"));
                            out_pkts.push(codec.encode_disconnect(&plain));
                            should_close = true;
                        }
                        OutMsg::Close => {
                            close_reason = Some("OutMsg::Close".to_string());
                            should_close = true;
                        }
                        OutMsg::Frame(frame) => {
                            let mut dec = mc_protocol::codec::FrameDecoder::new();
                            if let Some(t) = handle.threshold() {
                                dec.set_threshold(t);
                            }
                            let mut buf = bytes::BytesMut::from(frame.as_ref());
                            while let Ok(Some(raw)) = dec.decode_one(&mut buf) {
                                let mut r = &raw[..];
                                if let Ok(mc_protocol::VarInt(id)) = mc_protocol::Decode::decode(&mut r)
                                    && id != jc::LEVEL_CHUNK_WITH_LIGHT
                                {
                                    let res = encoder.on_java_packet(id, r);
                                    crate::bedrock::push_emitted_slot_ids(conn_id, &res.emitted_slot_ids);
                                    for p in res.to_bedrock {
                                        out_bytes += p.body.len() + 4;
                                        out_pkts.push(p);
                                    }
                                    for (suuid, surl, sslim, scape) in res.pending_skin_fetches {
                                        let tx = skin_tx.clone();
                                        tokio::spawn(async move {
                                            if let Ok(skin) = beichen_bedrock::skin::JavaSkinCache::global()
                                                .fetch_and_cache_with_cape(&surl, sslim, scape.as_deref())
                                                .await
                                            {
                                                let _ = tx.send((suuid, skin));
                                            }
                                        });
                                    }
                                    for (ack_id, ack_body) in res.java_acks {
                                        if ack_id == js::KEEP_ALIVE
                                            && last_inbound.elapsed() >= Duration::from_secs(50)
                                        {
                                            continue;
                                        }
                                        let _ = shared.queue_play_packet(
                                            conn_id,
                                            ack_id,
                                            Bytes::from(ack_body),
                                            &in_gate,
                                        );
                                    }
                                    if let Some(r) = res.disconnect_reason {
                                        close_reason = Some(format!("Frame::Disconnect({r})"));
                                        should_close = true;
                                    }
                                }
                            }
                        }
                        OutMsg::EnableEncryption { .. } => {}
                        OutMsg::Quiesce => {
                            close_reason = Some("OutMsg::Quiesce".to_string());
                            should_close = true;
                        }
                    }
                    coalesced += 1;
                    if !should_close && coalesced < 32 && out_bytes < 1024 {
                        pending = out_rx.try_recv().ok();
                    }
                }
                if !out_pkts.is_empty() {
                    if let Err(e) = send_pkts(&conn.tx, &out_pkts, compression_enabled, &mut cipher) {
                        tracing::warn!(conn_id, err = %e, "Bedrock play loop exiting: send_pkts failed");
                        break;
                    }
                }
                if should_close {
                    tracing::info!(
                        conn_id,
                        reason = close_reason.as_deref().unwrap_or("unknown"),
                        "Bedrock play loop exiting: server requested disconnect"
                    );
                    break;
                }
            }
        }
    }

    handle.closed.store(true, Ordering::Relaxed);
    crate::bedrock::clear_emitted_slot_ids(conn_id);
    online_players.fetch_sub(1, Ordering::Relaxed);
    shared.conns.lock().remove(&conn_id);
    let _ = shared.inbound.send(NetEvent::Disconnected(conn_id));
    Ok(())
}

fn to_native_out(ev: BedrockOutboundEvent) -> Option<BedrockNativeOut> {
    Some(match ev {
        BedrockOutboundEvent::CorrectMovement {
            pos,
            delta,
            on_ground,
            tick,
        } => BedrockNativeOut::CorrectMovement {
            pos,
            delta,
            on_ground,
            tick,
        },
        BedrockOutboundEvent::ItemStackResponse { responses } => {
            BedrockNativeOut::ItemStackResponse(responses.iter().map(map_stack_response).collect())
        }
        BedrockOutboundEvent::ModalFormRequest { form_id, form_json } => {
            BedrockNativeOut::ModalFormRequest { form_id, form_json }
        }
        BedrockOutboundEvent::BorderParticles {
            points,
            warning_text,
        } => BedrockNativeOut::BorderParticles {
            points,
            warning_text,
        },
        BedrockOutboundEvent::ActionBar { text } => BedrockNativeOut::ActionBar { text },
        BedrockOutboundEvent::ChunkRadiusUpdated { radius } => {
            BedrockNativeOut::ChunkRadiusUpdated { radius }
        }
        BedrockOutboundEvent::LevelChunkRaw(body) => BedrockNativeOut::LevelChunkRaw(body.to_vec()),
        BedrockOutboundEvent::SubChunkRaw(body) => BedrockNativeOut::SubChunkRaw(body.to_vec()),
        BedrockOutboundEvent::PublisherUpdate {
            center_x,
            center_y,
            center_z,
            radius_blocks,
        } => BedrockNativeOut::PublisherUpdate {
            center_x,
            center_y,
            center_z,
            radius_blocks,
        },
        BedrockOutboundEvent::LevelEvent {
            event_id,
            pos,
            data,
        } => BedrockNativeOut::LevelEvent {
            event_id,
            pos,
            data,
        },
        BedrockOutboundEvent::Disconnect { reason } => BedrockNativeOut::Disconnect { reason },
        BedrockOutboundEvent::CloseForms
        | BedrockOutboundEvent::OpenContainer(_)
        | BedrockOutboundEvent::CloseContainer(_)
        | BedrockOutboundEvent::EnchantOptions(_)
        | BedrockOutboundEvent::HotbarSelect { .. }
        | BedrockOutboundEvent::SyncSlot { .. }
        | BedrockOutboundEvent::EatingItem { .. } => return None,
    })
}

fn map_auth_input(a: &PlayerAuthInputData) -> BedrockAuthInputEvent {
    let f = a.input_flags;
    let bit = |n: u32| (f & (1u64 << n)) != 0;
    // Exact Bedrock InputFlag bit indices (verified against gophertunnel@v1.63.1):
    // 6=Jumping, 8=Sneaking, 20=Sprinting, 25=StartSprinting, 26=StopSprinting,
    // 27=StartSneaking, 28=StopSneaking, 29=StartSwimming, 30=StopSwimming,
    // 31=StartJumping, 32=StartGliding, 33=StopGliding,
    // 49=HorizontalCollision, 50=VerticalCollision.
    let flags = BedrockInputFlags {
        sneaking: bit(8),
        sprinting: bit(20),
        jumping: bit(6),
        swimming: false,
        gliding: false,
        start_sneaking: bit(27),
        stop_sneaking: bit(28),
        start_sprinting: bit(25),
        stop_sprinting: bit(26),
        start_swimming: bit(29),
        stop_swimming: bit(30),
        start_gliding: bit(32),
        stop_gliding: bit(33),
        start_jumping: bit(31),
        start_break: !a.block_actions.is_empty(),
        abort_break: false,
        stop_break: false,
        item_use: a.item_interaction.is_some(),
        item_interact: a.item_interaction.is_some(),
        horizontal_collision: bit(49),
        vertical_collision: bit(50),
    };
    let block_actions = a
        .block_actions
        .iter()
        .filter_map(|ba| {
            let kind = match ba.action_type {
                0 => BedrockBlockActionKind::StartBreak,
                1 => BedrockBlockActionKind::AbortBreak,
                2 | 13 => BedrockBlockActionKind::StopBreak,
                18 => BedrockBlockActionKind::CrackBreak,
                26 => BedrockBlockActionKind::PredictDestroyBlock,
                27 => BedrockBlockActionKind::ContinueBreak,
                _ => return None,
            };
            let pos = ba.pos.unwrap_or(BedrockBlockPos::new(0, 0, 0));
            Some(BedrockBlockAction {
                kind,
                pos: [pos.x, pos.y, pos.z],
                face: ba.face,
            })
        })
        .collect();
    let item_use = a.item_interaction.as_ref().map(|ii| BedrockItemUseAction {
        action_type: ii.action_type as u8,
        block_pos: [ii.block_pos.x, ii.block_pos.y, ii.block_pos.z],
        face: ii.face,
        hotbar_slot: ii.hotbar_slot,
        click_pos: [ii.click_pos.x, ii.click_pos.y, ii.click_pos.z],
        head_pos: [ii.player_pos.x, ii.player_pos.y, ii.player_pos.z],
    });
    BedrockAuthInputEvent {
        pos: [a.position.x, a.position.y, a.position.z],
        yaw: a.yaw,
        pitch: a.pitch,
        head_yaw: a.head_yaw,
        move_vec: [a.move_vec.x, a.move_vec.y],
        flags,
        delta: [a.delta.x, a.delta.y, a.delta.z],
        tick: a.tick,
        block_actions,
        item_use,
    }
}

fn map_slot_info(s: &StackRequestSlotInfo) -> Option<BedrockStackSlotInfo> {
    let container = BedrockContainerId::from_u8(s.container_id)?;
    Some(BedrockStackSlotInfo {
        container,
        slot: s.slot,
        stack_network_id: s.stack_network_id,
        dynamic_container_id: s.dynamic_id,
    })
}

fn resolve_bedrock_item_to_java_stack(
    net_id: i16,
    count: u16,
    meta: u32,
) -> Option<mc_protocol::item::ItemStack> {
    const DYE_COLORS: [&str; 16] = [
        "white",
        "orange",
        "magenta",
        "light_blue",
        "yellow",
        "lime",
        "pink",
        "gray",
        "light_gray",
        "cyan",
        "purple",
        "blue",
        "brown",
        "green",
        "red",
        "black",
    ];
    let maps = beichen_bedrock::mapping::BedrockMappings::global();
    let java_name = maps.java_item_name_by_bedrock_id(net_id)?;
    let adjusted_name: std::borrow::Cow<'_, str> = if java_name.ends_with("_bed") && meta < 16 {
        std::borrow::Cow::Owned(format!("minecraft:{}_bed", DYE_COLORS[meta as usize]))
    } else if java_name.ends_with("_banner") && meta < 16 {
        std::borrow::Cow::Owned(format!("minecraft:{}_banner", DYE_COLORS[15 - meta as usize]))
    } else {
        std::borrow::Cow::Borrowed(java_name)
    };
    let item = mc_data::item::Item::from_name(&adjusted_name)
        .or_else(|| mc_data::item::Item::from_name(java_name))?;
    Some(mc_protocol::item::ItemStack {
        item,
        count: i32::from(count.max(1)),
        patch: Default::default(),
    })
}

fn map_stack_request(req: &ItemStackRequestEntry) -> Result<BedrockStackRequest, i32> {
    let mut actions = Vec::with_capacity(req.actions.len());
    for a in &req.actions {
        let mapped = match a {
            ItemStackRequestAction::Take {
                count,
                source,
                destination,
            } => Some(BedrockStackAction::Take {
                count: *count,
                src: map_slot_info(source).ok_or(req.request_id)?,
                dst: map_slot_info(destination).ok_or(req.request_id)?,
            }),
            ItemStackRequestAction::Place {
                count,
                source,
                destination,
            } => Some(BedrockStackAction::Place {
                count: *count,
                src: map_slot_info(source).ok_or(req.request_id)?,
                dst: map_slot_info(destination).ok_or(req.request_id)?,
            }),
            ItemStackRequestAction::Swap {
                source,
                destination,
            } => Some(BedrockStackAction::Swap {
                src: map_slot_info(source).ok_or(req.request_id)?,
                dst: map_slot_info(destination).ok_or(req.request_id)?,
            }),
            ItemStackRequestAction::Drop {
                count,
                source,
                randomly,
            } => Some(BedrockStackAction::Drop {
                count: *count,
                src: map_slot_info(source).ok_or(req.request_id)?,
                randomly: *randomly,
            }),
            ItemStackRequestAction::Destroy { count, source } => Some(BedrockStackAction::Destroy {
                count: *count,
                src: map_slot_info(source).ok_or(req.request_id)?,
            }),
            ItemStackRequestAction::Consume { count, source } => Some(BedrockStackAction::Consume {
                count: *count,
                src: map_slot_info(source).ok_or(req.request_id)?,
            }),
            ItemStackRequestAction::Create { results_slot } => Some(BedrockStackAction::Create {
                results_slot: *results_slot,
            }),
            ItemStackRequestAction::BeaconPayment {
                primary_effect,
                secondary_effect,
            } => Some(BedrockStackAction::BeaconPayment {
                primary_effect: *primary_effect,
                secondary_effect: *secondary_effect,
            }),
            ItemStackRequestAction::CraftRecipe {
                recipe_network_id,
                times_crafted,
            } => Some(BedrockStackAction::CraftRecipe {
                recipe_network_id: *recipe_network_id,
                times_crafted: *times_crafted,
            }),
            ItemStackRequestAction::CraftRecipeAuto {
                recipe_network_id,
                times_crafted,
                ..
            } => {
                use beichen_bedrock::bridge::recipes::{lookup_vanilla_recipe, RecipeStation};
                let (requires_3x3, resolved_output, required_ingredient_groups) =
                    match lookup_vanilla_recipe(*recipe_network_id) {
                        Some(rec) => {
                            let out = mc_data::item::Item::from_name(&rec.output_item).map(|it| {
                                mc_protocol::item::ItemStack {
                                    item: it,
                                    count: i32::from(rec.output_count),
                                    patch: Default::default(),
                                }
                            });
                            let groups: Vec<(Vec<mc_data::item::Item>, i32)> = rec
                                .required_ingredient_groups
                                .iter()
                                .map(|(names, cnt)| {
                                    let items: Vec<mc_data::item::Item> = names
                                        .iter()
                                        .filter_map(|n| mc_data::item::Item::from_name(n))
                                        .collect();
                                    (items, *cnt)
                                })
                                .collect();
                            (
                                rec.station == RecipeStation::CraftingTable3x3,
                                out,
                                groups,
                            )
                        }
                        None => (false, None, Vec::new()),
                    };
                Some(BedrockStackAction::CraftRecipeAutoTagged {
                    recipe_network_id: *recipe_network_id,
                    times_crafted: *times_crafted,
                    requires_3x3,
                    resolved_output,
                    required_ingredient_groups,
                })
            }
            ItemStackRequestAction::CraftCreative {
                creative_item_network_id,
                times_crafted,
            } => {
                let resolved_item = beichen_bedrock::mapping::BedrockMappings::global()
                    .creative_item_by_net_id(*creative_item_network_id)
                    .and_then(|(net_id, count, meta, _block_rid)| {
                        resolve_bedrock_item_to_java_stack(net_id, count, meta)
                    });
                Some(BedrockStackAction::CraftCreative {
                    creative_item_network_id: *creative_item_network_id,
                    times_crafted: *times_crafted,
                    resolved_item,
                })
            }
            ItemStackRequestAction::CraftRecipeOptional {
                recipe_network_id,
                filter_string_index,
            } => Some(BedrockStackAction::CraftRecipeOptional {
                recipe_network_id: *recipe_network_id,
                filter_string_index: *filter_string_index,
            }),
            ItemStackRequestAction::CraftGrindstone {
                recipe_network_id,
                times_crafted,
                cost,
            } => Some(BedrockStackAction::CraftGrindstone {
                recipe_network_id: *recipe_network_id,
                times_crafted: *times_crafted,
                cost: *cost,
            }),
            ItemStackRequestAction::CraftLoom {
                pattern_id,
                times_crafted,
            } => Some(BedrockStackAction::CraftLoom {
                pattern_id: pattern_id.clone(),
                times_crafted: *times_crafted,
            }),
            ItemStackRequestAction::CraftResultsDeprecated {
                result_items,
                times_crafted,
            } => {
                let results = result_items
                    .iter()
                    .filter_map(|s| {
                        resolve_bedrock_item_to_java_stack(
                            s.network_id as i16,
                            s.count,
                            s.metadata,
                        )
                    })
                    .collect();
                Some(BedrockStackAction::CraftResultsDeprecated {
                    results,
                    times_crafted: *times_crafted,
                })
            }
            ItemStackRequestAction::MineBlock {
                hotbar_slot,
                predicted_durability,
                stack_network_id,
            } => Some(BedrockStackAction::MineBlock {
                predicted_durability: *predicted_durability,
                network_id: *stack_network_id,
                hotbar_slot: *hotbar_slot,
            }),
            _ => None,
        };
        if let Some(act) = mapped {
            actions.push(act);
        }
    }
    Ok(BedrockStackRequest {
        request_id: req.request_id,
        actions,
        filter_strings: req.filter_strings.clone(),
    })
}

fn map_stack_response(resp: &BedrockStackResponse) -> ItemStackResponseEntry {
    ItemStackResponseEntry {
        status: match resp.status {
            BedrockStackResponseStatus::Ok => ItemStackResponseStatus::Ok,
            BedrockStackResponseStatus::Error => ItemStackResponseStatus::Error,
        },
        request_id: resp.request_id,
        containers: resp
            .containers
            .iter()
            .map(|c| ItemStackResponseContainer {
                container_id: c.container as u8,
                dynamic_id: c.dynamic_container_id,
                slots: c
                    .slots
                    .iter()
                    .map(|s| ItemStackResponseSlot {
                        slot: s.slot,
                        hotbar_slot: s.hotbar_slot,
                        count: s.count,
                        stack_network_id: s.stack_network_id,
                        custom_name: s.custom_name.clone(),
                        filtered_custom_name: s.custom_name.clone(),
                        durability_correction: s.durability_correction,
                    })
                    .collect(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn start_bedrock_listener_binds_ephemeral_udp_and_signaling() {
        let mut cfg = Config::default();
        cfg.bedrock.enabled = true;
        cfg.bedrock.bind = "127.0.0.1:0".into();
        cfg.bedrock.transport = "both".into();
        cfg.bedrock.auth_type = "offline".into();

        let (tx, _rx) = crossbeam_channel::unbounded();
        let shared = NetShared::new(tx);
        let running = start_bedrock_listener(Arc::new(cfg), shared)
            .await
            .expect("bind ephemeral Bedrock listener");
        assert_ne!(running.udp_addr.port(), 0);
        assert!(running.signaling_addr.is_some());
        running.shutdown().await;
    }
}
