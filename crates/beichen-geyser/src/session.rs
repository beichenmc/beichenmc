//! Async Bedrock <-> Java 26.3 bridge session driver.
//!
//! Drives:
//! 1. Bedrock handshake: `RequestNetworkSettings` -> `NetworkSettings` -> `Login` (JWT/Floodgate) ->
//!    `PlayStatus(LoginSuccess)` -> `ResourcePacksInfo` -> `ResourcePackStack` -> `Completed`.
//! 2. Java 26.3 upstream TCP connection: Handshake + Login (supports Velocity Modern, Legacy, and
//!    None forwarding + zlib compression) + Configuration (`SelectKnownPacks`, `KeepAlive`,
//!    `FinishConfiguration`) -> Play!
//! 3. Concurrent bidirectional Play bridge via [`SessionTranslator`].

use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::cell::RefCell;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use hmac::{Hmac, Mac};
use mc_data::packets::{configuration, login};
use mc_protocol::{Decode, Encode, VarInt};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::auth::{
    parse_login_identity, parse_login_identity_full, peek_oidc_token_kid,
    verify_transport_identity_binding, AccountLinkStore, BedrockIdentity, JwksCache,
    SqliteAccountLinkStore, MOJANG_BEDROCK_ROOT_KEY_B64,
};
use crate::config::{GeyserConfig, JavaForwardingMode};
use crate::crypto::{server_initiate_handshake, BedrockCipher};
use crate::proto::batch::{decode_batch_with_cipher, encode_batch_with_cipher, RawBedrockPacket};
use crate::proto::codec::{BedrockCodec, BedrockProtocolVersion};
use crate::proto::packets::{
    decode_request_network_settings,
    PlayStatus, ResourcePackResponseStatus, PKT_CLIENT_TO_SERVER_HANDSHAKE, PKT_LOGIN,
    PKT_REQUEST_NETWORK_SETTINGS, PKT_RESOURCE_PACK_CLIENT_RESPONSE,
};
use crate::raknet::session::BedrockTransportConn;
use crate::translator::{JavaOutbound, SessionTranslator};

const VELOCITY_CHANNEL: &str = "velocity:player_info";
const JAVA_PROTOCOL_26_3: i32 = mc_data::PROTOCOL_VERSION;

/// Minimal async Java Minecraft TCP framing helper (VarInt length + optional zlib compression).
///
/// Uses an internal persistent read buffer so [`Self::read_packet`] is 100% cancel-safe inside
/// `tokio::select!` (partial frames are never lost when a Bedrock packet wakes the loop).
struct JavaStream {
    stream: TcpStream,
    compression_threshold: i32,
    read_buf: Vec<u8>,
}

impl JavaStream {
    fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        Self {
            stream,
            compression_threshold: -1,
            read_buf: Vec::with_capacity(8192),
        }
    }

    fn try_decode_buffered_frame(&mut self) -> Result<Option<Vec<u8>>> {
        let mut out = 0i32;
        let mut varint_len = 0usize;
        let mut complete_varint = false;
        for (i, &b) in self.read_buf.iter().take(5).enumerate() {
            out |= i32::from(b & 0x7F) << (i * 7);
            varint_len = i + 1;
            if (b & 0x80) == 0 {
                complete_varint = true;
                break;
            }
        }
        if !complete_varint {
            if self.read_buf.len() >= 5 {
                bail!("Java VarInt overflow");
            }
            return Ok(None);
        }
        let frame_len = out;
        if !(1..=8 * 1024 * 1024).contains(&frame_len) {
            bail!("Java packet frame length out of bounds: {frame_len}");
        }
        let total = varint_len + frame_len as usize;
        if self.read_buf.len() < total {
            return Ok(None);
        }
        let body = self.read_buf[varint_len..total].to_vec();
        self.read_buf.drain(..total);
        Ok(Some(body))
    }

    async fn read_packet(&mut self) -> Result<(i32, Vec<u8>)> {
        let buf = loop {
            if let Some(frame) = self.try_decode_buffered_frame()? {
                break frame;
            }
            let n = self.stream.read_buf(&mut self.read_buf).await?;
            if n == 0 {
                bail!("Java backend closed connection");
            }
        };

        let raw: Vec<u8> = if self.compression_threshold >= 0 {
            let mut r = buf.as_slice();
            let data_len = VarInt::decode(&mut r)
                .map_err(|e| anyhow!("java comp len: {e}"))?
                .0;
            if data_len == 0 {
                r.to_vec()
            } else {
                const MAX_DECOMPRESSED_JAVA_PACKET: usize = 8 * 1024 * 1024;
                if data_len < 0 || (data_len as usize) > MAX_DECOMPRESSED_JAVA_PACKET {
                    bail!("Java compressed packet length out of bounds: {data_len}");
                }
                zlib_inflate_java(r, MAX_DECOMPRESSED_JAVA_PACKET)?
            }
        } else {
            buf
        };

        let mut r = raw.as_slice();
        let pkt_id = VarInt::decode(&mut r)
            .map_err(|e| anyhow!("java pkt id: {e}"))?
            .0;
        Ok((pkt_id, r.to_vec()))
    }

    async fn write_packet(&mut self, pkt_id: i32, body: &[u8]) -> Result<()> {
        let mut payload = Vec::with_capacity(5 + body.len());
        VarInt(pkt_id).encode(&mut payload);
        payload.extend_from_slice(body);

        let frame = if self.compression_threshold >= 0 {
            let mut inner = Vec::with_capacity(payload.len() + 8);
            if payload.len() >= self.compression_threshold as usize {
                VarInt(payload.len() as i32).encode(&mut inner);
                zlib_deflate_java(&payload, &mut inner)?;
            } else {
                VarInt(0).encode(&mut inner);
                inner.extend_from_slice(&payload);
            }
            inner
        } else {
            payload
        };

        let mut framed = Vec::with_capacity(5 + frame.len());
        VarInt(frame.len() as i32).encode(&mut framed);
        framed.extend_from_slice(&frame);
        self.stream.write_all(&framed).await?;
        Ok(())
    }
}

thread_local! {
    /// Reused per-worker-thread Java zlib inflater/deflater + scratch buffer
    /// (never held across `.await`), eliminating ~310 KiB allocation per packet.
    static JAVA_ZLIB_TLS: RefCell<(Compress, Decompress, Vec<u8>)> = RefCell::new((
        Compress::new(Compression::fast(), true),
        Decompress::new(true),
        Vec::with_capacity(4096),
    ));
}

fn zlib_inflate_java(compressed: &[u8], max_len: usize) -> Result<Vec<u8>> {
    JAVA_ZLIB_TLS.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (_, dec, scratch) = &mut *guard;
        dec.reset(true);
        scratch.clear();
        let init_cap = compressed.len().saturating_mul(4).clamp(256, 64 * 1024);
        scratch.resize(init_cap, 0);
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        let res = loop {
            if out_pos == scratch.len() {
                if scratch.len() >= max_len + 1 {
                    break Err(anyhow!("Java decompressed packet exceeds limit"));
                }
                let next_len = (scratch.len() * 2).min(max_len + 1);
                scratch.resize(next_len, 0);
            }
            let before_in = dec.total_in() as usize;
            let before_out = dec.total_out() as usize;
            let status = match dec.decompress(
                &compressed[in_pos..],
                &mut scratch[out_pos..],
                FlushDecompress::Finish,
            ) {
                Ok(s) => s,
                Err(e) => break Err(anyhow!("Java zlib inflate error: {e}")),
            };
            let consumed = (dec.total_in() as usize) - before_in;
            let produced = (dec.total_out() as usize) - before_out;
            in_pos += consumed;
            out_pos += produced;
            if out_pos > max_len {
                break Err(anyhow!("Java decompressed packet exceeds limit"));
            }
            if status == Status::StreamEnd {
                break Ok(scratch[..out_pos].to_vec());
            }
            if consumed == 0 && produced == 0 {
                break Err(anyhow!("truncated Java zlib stream"));
            }
        };
        if scratch.capacity() > 131_072 {
            *scratch = Vec::with_capacity(4096);
        }
        res
    })
}

fn zlib_deflate_java(raw: &[u8], out: &mut Vec<u8>) -> Result<()> {
    JAVA_ZLIB_TLS.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (enc, _, scratch) = &mut *guard;
        enc.reset();
        scratch.clear();
        scratch.resize(raw.len() + 64, 0);
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        loop {
            if out_pos == scratch.len() {
                scratch.resize(scratch.len() * 2, 0);
            }
            let before_in = enc.total_in() as usize;
            let before_out = enc.total_out() as usize;
            let status = enc.compress(&raw[in_pos..], &mut scratch[out_pos..], FlushCompress::Finish)?;
            in_pos += (enc.total_in() as usize) - before_in;
            out_pos += (enc.total_out() as usize) - before_out;
            if status == Status::StreamEnd {
                break;
            }
        }
        out.extend_from_slice(&scratch[..out_pos]);
        if scratch.capacity() > 131_072 {
            *scratch = Vec::with_capacity(4096);
        }
        Ok(())
    })
}

/// Run a complete Bedrock client session from initial transport connect through Play teardown.
pub async fn run_bedrock_session(
    conn: BedrockTransportConn,
    cfg: Arc<GeyserConfig>,
    online_players: Arc<AtomicU32>,
) -> Result<()> {
    run_bedrock_session_with_jwks(conn, cfg, online_players, Arc::new(JwksCache::default())).await
}

/// Run a complete Bedrock client session using an explicit [`JwksCache`] for OIDC `MultiplayerToken`
/// verification (Bedrock 818+/26.x).
pub async fn run_bedrock_session_with_jwks(
    mut conn: BedrockTransportConn,
    cfg: Arc<GeyserConfig>,
    online_players: Arc<AtomicU32>,
    jwks: Arc<JwksCache>,
) -> Result<()> {
    let mut compression_enabled = false;
    let mut cipher: Option<BedrockCipher> = None;
    let mut codec = BedrockCodec::for_protocol(cfg.protocol_version)
        .unwrap_or_else(|| BedrockCodec::new(BedrockProtocolVersion::V944(cfg.protocol_version)));
    let send_bedrock = |tx: &tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
                        pkts: &[RawBedrockPacket],
                        comp_on: bool,
                        cfg: &GeyserConfig,
                        cipher: Option<&mut BedrockCipher>|
     -> Result<()> {
        if pkts.is_empty() {
            return Ok(());
        }
        let wire = encode_batch_with_cipher(
            pkts,
            comp_on,
            cfg.compression,
            cfg.compression_threshold,
            cipher,
        )?;
        tx.send(wire).map_err(|_| anyhow!("transport closed"))
    };

    // 1. Handshake phase: RequestNetworkSettings -> NetworkSettings -> Login -> [ECDH] -> ResourcePacks
    let mut identity: Option<BedrockIdentity> = None;
    let mut packs_done = false;
    let mut awaiting_c2s_handshake = false;

    while !packs_done {
        let Some(frame) = tokio::time::timeout(Duration::from_secs(15), conn.rx.recv()).await?
        else {
            return Ok(());
        };
        let packets = decode_batch_with_cipher(&frame, compression_enabled, cipher.as_mut())?;
        for pkt in packets {
            match pkt.id {
                PKT_REQUEST_NETWORK_SETTINGS => {
                    let client_proto = decode_request_network_settings(&pkt.body)?;
                    if let Some(negotiated) = BedrockCodec::for_protocol(client_proto) {
                        codec = negotiated;
                    } else if !cfg.is_protocol_supported(client_proto) {
                        let status = if client_proto < cfg.protocol_version {
                            PlayStatus::FailedClientOutdated
                        } else {
                            PlayStatus::FailedServerOutdated
                        };
                        let _ = send_bedrock(
                            &conn.tx,
                            &[codec.encode_play_status(status)],
                            compression_enabled,
                            &cfg,
                            cipher.as_mut(),
                        );
                        bail!("unsupported Bedrock protocol {client_proto}");
                    }
                    let ns = codec.encode_network_settings(
                        cfg.compression_threshold,
                        cfg.compression.wire_id(),
                    );
                    send_bedrock(&conn.tx, &[ns], false, &cfg, None)?;
                    compression_enabled = true;
                }
                PKT_LOGIN => {
                    let login_data = codec.decode_login(&pkt.body)?;
                    if let Some(negotiated) = BedrockCodec::for_protocol(login_data.protocol_version)
                    {
                        codec = negotiated;
                    }
                    let mut id = if let Some(kid) = peek_oidc_token_kid(&login_data) {
                        let root = cfg
                            .test_root_key_b64
                            .as_deref()
                            .unwrap_or(MOJANG_BEDROCK_ROOT_KEY_B64);
                        let ks = match jwks.get_or_fetch_for_kid(&kid).await {
                            Ok(ks) => ks,
                            Err(e) => {
                                let _ = send_bedrock(
                                    &conn.tx,
                                    &[codec.encode_disconnect("Authentication service unavailable")],
                                    compression_enabled,
                                    &cfg,
                                    cipher.as_mut(),
                                );
                                bail!("failed to fetch Mojang OIDC JWKS for kid={kid:?}: {e}");
                            }
                        };
                        parse_login_identity_full(&login_data, &cfg, root, Some(&ks))?
                    } else {
                        parse_login_identity(&login_data, &cfg)?
                    };
                    if let Some(ref transport_id) = conn.transport_identity
                        && let Err(err) = verify_transport_identity_binding(&id, transport_id)
                    {
                        let _ = send_bedrock(
                            &conn.tx,
                            &[codec.encode_disconnect("Transport identity mismatch")],
                            compression_enabled,
                            &cfg,
                            cipher.as_mut(),
                        );
                        bail!("Bedrock transport-to-login identity mismatch: {err}");
                    }
                    if let Some(ref db_path) = cfg.signaling.account_link_db
                        && !id.xuid.is_empty()
                        && let Ok(store) = SqliteAccountLinkStore::open(db_path)
                        && let Ok(Some(linked)) = store.lookup_by_xuid(&id.xuid)
                    {
                        id.java_uuid = linked.java_uuid;
                        id.java_username = linked.java_username;
                    }
                    tracing::info!(
                        peer = %conn.peer,
                        transport = conn.transport_name,
                        protocol = codec.wire_protocol(),
                        bedrock_name = %id.bedrock_name,
                        java_name = %id.java_username,
                        java_uuid = %id.java_uuid,
                        oidc = id.authenticated_via_oidc,
                        "Bedrock player logging in"
                    );
                    let client_pk = id.client_public_key_b64.clone();
                    identity = Some(id);

                    // Fail closed on non-DTLS transports (RakNet): require a valid P-384 client
                    // public key and successful ECDH handshake initiation (never fall back to plaintext).
                    // Only DTLS-encrypted NetherNet WebRTC transports may skip RakNet ECDH.
                    if !conn.is_dtls_encrypted() {
                        if client_pk.is_empty() {
                            let _ = send_bedrock(
                                &conn.tx,
                                &[codec.encode_disconnect("Encryption key required")],
                                compression_enabled,
                                &cfg,
                                None,
                            );
                            bail!("RakNet Bedrock login missing required P-384 client public key");
                        }
                        let bundle = match server_initiate_handshake(&client_pk) {
                            Ok(b) => b,
                            Err(e) => {
                                let _ = send_bedrock(
                                    &conn.tx,
                                    &[codec.encode_disconnect("Encryption handshake failed")],
                                    compression_enabled,
                                    &cfg,
                                    None,
                                );
                                bail!("RakNet ECDH handshake initiation failed: {e}");
                            }
                        };
                        let s2c = codec.encode_server_to_client_handshake(&bundle.handshake_jwt);
                        send_bedrock(&conn.tx, &[s2c], compression_enabled, &cfg, None)?;
                        cipher = Some(bundle.cipher);
                        awaiting_c2s_handshake = true;
                    } else {
                        send_bedrock(
                            &conn.tx,
                            &[
                                codec.encode_play_status(PlayStatus::LoginSuccess),
                                codec.encode_resource_packs_info(),
                            ],
                            compression_enabled,
                            &cfg,
                            cipher.as_mut(),
                        )?;
                    }
                }
                PKT_CLIENT_TO_SERVER_HANDSHAKE if awaiting_c2s_handshake => {
                    awaiting_c2s_handshake = false;
                    send_bedrock(
                        &conn.tx,
                        &[
                            codec.encode_play_status(PlayStatus::LoginSuccess),
                            codec.encode_resource_packs_info(),
                        ],
                        compression_enabled,
                        &cfg,
                        cipher.as_mut(),
                    )?;
                }
                PKT_RESOURCE_PACK_CLIENT_RESPONSE => {
                    let st = codec.decode_resource_pack_client_response(&pkt.body)?;
                    match st {
                        ResourcePackResponseStatus::Refused => {
                            let _ = send_bedrock(
                                &conn.tx,
                                &[codec.encode_disconnect("Resource pack refused")],
                                compression_enabled,
                                &cfg,
                                cipher.as_mut(),
                            );
                            return Ok(());
                        }
                        ResourcePackResponseStatus::HaveAllPacks
                        | ResourcePackResponseStatus::SendPacks => {
                            let stack_version = if codec.wire_protocol() == cfg.protocol_version {
                                cfg.game_version.as_str()
                            } else {
                                codec.spec().default_game_version
                            };
                            send_bedrock(
                                &conn.tx,
                                &[codec.encode_resource_pack_stack(stack_version)],
                                compression_enabled,
                                &cfg,
                                cipher.as_mut(),
                            )?;
                        }
                        ResourcePackResponseStatus::Completed => {
                            packs_done = true;
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut identity =
        identity.ok_or_else(|| anyhow!("Bedrock completed resource packs without Login"))?;

    // 2. Connect to Java 26.4 backend and drive Login + Configuration -> Play!
    let mut java = match connect_java_backend(&cfg, &mut identity, conn.peer.ip()).await {
        Ok(j) => j,
        Err(e) => {
            let _ = send_bedrock(
                &conn.tx,
                &[codec.encode_disconnect(&format!("Backend unavailable: {e}"))],
                compression_enabled,
                &cfg,
                cipher.as_mut(),
            );
            return Err(e);
        }
    };

    online_players.fetch_add(1, Ordering::Relaxed);
    let _guard = OnlineGuard(Arc::clone(&online_players));

    let mut translator = SessionTranslator::with_protocol(identity, &cfg, codec.wire_protocol());

    // 3. Bidirectional Play loop
    loop {
        tokio::select! {
            java_res = java.read_packet() => {
                let (pkt_id, body) = match java_res {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let tr = translator.on_java_packet(pkt_id, &body);
                for jout in tr.to_java {
                    if java.write_packet(jout.id, &jout.body).await.is_err() {
                        return Ok(());
                    }
                }
                if !tr.to_bedrock.is_empty()
                    && send_bedrock(&conn.tx, &tr.to_bedrock, compression_enabled, &cfg, cipher.as_mut()).is_err()
                {
                    break;
                }
                if tr.disconnect_reason.is_some() {
                    break;
                }
            }
            bed_opt = conn.rx.recv() => {
                let Some(frame) = bed_opt else { break };
                let packets = match decode_batch_with_cipher(&frame, compression_enabled, cipher.as_mut()) {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(
                            peer = %conn.peer,
                            protocol = codec.wire_protocol(),
                            err = %e,
                            "Bedrock Play batch decode/decrypt error; terminating session"
                        );
                        break;
                    }
                };
                let mut bedrock_replies = Vec::new();
                let mut java_out: Vec<JavaOutbound> = Vec::new();
                for pkt in &packets {
                    let tr = translator.on_bedrock_packet(pkt);
                    bedrock_replies.extend(tr.to_bedrock);
                    java_out.extend(tr.to_java);
                }
                for jout in java_out {
                    if java.write_packet(jout.id, &jout.body).await.is_err() {
                        return Ok(());
                    }
                }
                if !bedrock_replies.is_empty()
                    && send_bedrock(&conn.tx, &bedrock_replies, compression_enabled, &cfg, cipher.as_mut()).is_err()
                {
                    break;
                }
            }
        }
    }

    Ok(())
}

struct OnlineGuard(Arc<AtomicU32>);
impl Drop for OnlineGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Open TCP to `cfg.java_backend`, complete Java 26.4 Login + Configuration, and return `JavaStream` in Play!
async fn connect_java_backend(
    cfg: &GeyserConfig,
    id: &mut BedrockIdentity,
    client_ip: IpAddr,
) -> Result<JavaStream> {
    let stream = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect(&cfg.java_backend),
    )
    .await
    .map_err(|_| anyhow!("timeout connecting to Java backend {}", cfg.java_backend))??;
    let mut java = JavaStream::new(stream);

    // 1. Handshake (state = 2 Login)
    let (host, port) = cfg
        .java_backend
        .rsplit_once(':')
        .map(|(h, p)| (h, p.parse::<u16>().unwrap_or(25565)))
        .unwrap_or((&cfg.java_backend, 25565));

    let hs_host = match cfg.forwarding_mode {
        JavaForwardingMode::Legacy => {
            format!("{host}\0{client_ip}\0{}", id.java_uuid.simple())
        }
        JavaForwardingMode::Modern | JavaForwardingMode::None => host.to_string(),
    };
    let mut hs = Vec::with_capacity(hs_host.len() + 16);
    VarInt(JAVA_PROTOCOL_26_3).encode(&mut hs);
    mc_protocol::write_utf8(&mut hs, &hs_host, 32767);
    port.encode(&mut hs);
    VarInt(2).encode(&mut hs);
    java.write_packet(0, &hs).await?;

    // 2. Login Hello (`0x00`)
    let mut hello = Vec::with_capacity(40);
    mc_protocol::write_utf8(&mut hello, &id.java_username, 16);
    id.java_uuid.encode(&mut hello);
    java.write_packet(login::serverbound::HELLO, &hello).await?;

    // 3. Drive Java Login loop until LoginFinished (26.4 deferred compression via options bitmask)
    let mut pending_compression: Option<i32> = None;
    loop {
        let (pkt_id, body) = tokio::time::timeout(Duration::from_secs(10), java.read_packet()).await??;
        let mut r = body.as_slice();
        match pkt_id {
            x if x == login::clientbound::LOGIN_DISCONNECT => {
                let reason = mc_protocol::read_utf8(&mut r, 32767).unwrap_or_default();
                bail!("Java login disconnected: {reason}");
            }
            x if x == login::clientbound::SETUP_COMPRESSION => {
                let threshold = VarInt::decode(&mut r)
                    .map_err(|e| anyhow!("compression threshold: {e}"))?
                    .0;
                pending_compression = Some(threshold);
            }
            x if x == login::clientbound::APPLY_OPTIONS => {
                let options = body.first().copied().unwrap_or(0);
                java.write_packet(login::serverbound::OPTIONS_APPLIED, &[]).await?;
                if (options & mc_protocol::packets::login::connection_options::FLAG_COMPRESSION) != 0
                    && let Some(t) = pending_compression.take()
                {
                    java.compression_threshold = t;
                }
            }
            x if x == login::clientbound::CUSTOM_QUERY => {
                let tx_id = VarInt::decode(&mut r)
                    .map_err(|e| anyhow!("custom query tx_id: {e}"))?
                    .0;
                let channel = mc_protocol::read_utf8(&mut r, 32767)
                    .map_err(|e| anyhow!("custom query channel: {e}"))?;
                let mut ans = Vec::new();
                VarInt(tx_id).encode(&mut ans);
                if channel == VELOCITY_CHANNEL && cfg.forwarding_mode == JavaForwardingMode::Modern
                {
                    let secret = cfg
                        .forwarding_secret
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            anyhow!("Velocity Modern forwarding requires a non-empty forwarding_secret")
                        })?
                        .as_bytes();
                    let fwd = build_velocity_modern_payload(secret, client_ip, id);
                    true.encode(&mut ans);
                    ans.extend_from_slice(&fwd);
                } else {
                    false.encode(&mut ans);
                }
                java.write_packet(login::serverbound::CUSTOM_QUERY_ANSWER, &ans)
                    .await?;
            }
            x if x == login::clientbound::LOGIN_FINISHED => {
                if let (Ok(backend_uuid), Ok(backend_name)) =
                    (uuid::Uuid::decode(&mut r), mc_protocol::read_utf8(&mut r, 16))
                {
                    if backend_uuid != id.java_uuid || backend_name != id.java_username {
                        tracing::info!(
                            bedrock_uuid = %id.java_uuid,
                            backend_uuid = %backend_uuid,
                            bedrock_name = %id.java_username,
                            backend_name = %backend_name,
                            "adopting Java backend-assigned identity from LOGIN_FINISHED"
                        );
                        id.java_uuid = backend_uuid;
                        id.java_username = backend_name;
                    }
                }
                let fin_options = body.last().copied().unwrap_or(0);
                java.write_packet(login::serverbound::LOGIN_ACKNOWLEDGED, &[])
                    .await?;
                if (fin_options & mc_protocol::packets::login::connection_options::FLAG_COMPRESSION) != 0
                    && let Some(t) = pending_compression.take()
                {
                    java.compression_threshold = t;
                }
                break;
            }
            x if x == login::clientbound::KEY => {
                bail!("Java backend requested online-mode encryption (use offline/Velocity forwarding for Geyser)");
            }
            _ => {}
        }
    }

    // 4. Send ClientInformation in Configuration phase
    let mut ci = Vec::new();
    mc_protocol::write_utf8(&mut ci, &id.language_code, 16);
    (cfg.view_distance.clamp(2, 32) as i8).encode(&mut ci);
    VarInt(0).encode(&mut ci); // chat_mode = Full
    true.encode(&mut ci); // chat_colors
    0x7Fu8.encode(&mut ci); // model_parts
    VarInt(1).encode(&mut ci); // main_hand = Right
    false.encode(&mut ci); // text_filtering
    true.encode(&mut ci); // allow_listing
    VarInt(0).encode(&mut ci); // particle_status
    java.write_packet(configuration::serverbound::CLIENT_INFORMATION, &ci)
        .await?;

    // 5. Drive Java Configuration loop until FinishConfiguration
    loop {
        let (pkt_id, body) =
            tokio::time::timeout(Duration::from_secs(10), java.read_packet()).await??;
        match pkt_id {
            x if x == configuration::clientbound::DISCONNECT => {
                bail!("Java backend disconnected during configuration");
            }
            x if x == configuration::clientbound::KEEP_ALIVE => {
                java.write_packet(configuration::serverbound::KEEP_ALIVE, &body)
                    .await?;
            }
            x if x == configuration::clientbound::PING => {
                java.write_packet(configuration::serverbound::PONG, &body)
                    .await?;
            }
            x if x == configuration::clientbound::SELECT_KNOWN_PACKS => {
                // Echo back 0 known packs so server sends full registries if needed, or echo vanilla core.
                let mut reply = Vec::new();
                VarInt(0).encode(&mut reply);
                java.write_packet(configuration::serverbound::SELECT_KNOWN_PACKS, &reply)
                    .await?;
            }
            x if x == configuration::clientbound::FINISH_CONFIGURATION => {
                java.write_packet(configuration::serverbound::FINISH_CONFIGURATION, &[])
                    .await?;
                break;
            }
            _ => {}
        }
    }

    Ok(java)
}

fn build_velocity_modern_payload(
    secret: &[u8],
    client_ip: IpAddr,
    id: &BedrockIdentity,
) -> Vec<u8> {
    let mut data = Vec::with_capacity(64);
    VarInt(1).encode(&mut data); // Modern forwarding v1
    mc_protocol::write_utf8(&mut data, &client_ip.to_string(), 64);
    id.java_uuid.encode(&mut data);
    mc_protocol::write_utf8(&mut data, &id.java_username, 16);
    VarInt(0).encode(&mut data); // 0 properties

    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC key");
    mac.update(&data);
    let sig = mac.finalize().into_bytes();

    let mut out = Vec::with_capacity(32 + data.len());
    out.extend_from_slice(&sig);
    out.extend_from_slice(&data);
    out
}
