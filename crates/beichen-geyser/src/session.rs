//! Async Bedrock <-> Java 26.3 bridge session driver.
//!
//! Drives:
//! 1. Bedrock handshake: `RequestNetworkSettings` -> `NetworkSettings` -> `Login` (JWT/Floodgate) ->
//!    `PlayStatus(LoginSuccess)` -> `ResourcePacksInfo` -> `ResourcePackStack` -> `Completed`.
//! 2. Java 26.3 upstream TCP connection: Handshake + Login (supports Velocity Modern, Legacy, and
//!    None forwarding + zlib compression) + Configuration (`SelectKnownPacks`, `KeepAlive`,
//!    `FinishConfiguration`) -> Play!
//! 3. Concurrent bidirectional Play bridge via [`SessionTranslator`].

use std::io::{Read, Write};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use hmac::{Hmac, Mac};
use mc_data::packets::{configuration, login};
use mc_protocol::{Decode, Encode, VarInt};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::auth::{parse_login_identity, BedrockIdentity};
use crate::config::{GeyserConfig, JavaForwardingMode};
use crate::proto::batch::{decode_batch, encode_batch, RawBedrockPacket};
use crate::proto::packets::{
    decode_login, decode_request_network_settings, decode_resource_pack_client_response,
    encode_disconnect, encode_network_settings, encode_play_status, encode_resource_pack_stack,
    encode_resource_packs_info, PlayStatus, ResourcePackResponseStatus, PKT_LOGIN,
    PKT_REQUEST_NETWORK_SETTINGS, PKT_RESOURCE_PACK_CLIENT_RESPONSE,
};
use crate::raknet::session::BedrockTransportConn;
use crate::translator::{JavaOutbound, SessionTranslator};

const VELOCITY_CHANNEL: &str = "velocity:player_info";
const JAVA_PROTOCOL_26_3: i32 = mc_data::PROTOCOL_VERSION;

/// Minimal async Java Minecraft TCP framing helper (VarInt length + optional zlib compression).
struct JavaStream {
    stream: TcpStream,
    compression_threshold: i32,
}

impl JavaStream {
    fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        Self {
            stream,
            compression_threshold: -1,
        }
    }

    async fn read_varint(&mut self) -> Result<i32> {
        let mut out = 0i32;
        for shift in (0..35).step_by(7) {
            let b = self.stream.read_u8().await?;
            out |= i32::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
        }
        bail!("Java VarInt overflow")
    }

    async fn read_packet(&mut self) -> Result<(i32, Vec<u8>)> {
        let frame_len = self.read_varint().await?;
        if !(1..=8 * 1024 * 1024).contains(&frame_len) {
            bail!("Java packet frame length out of bounds: {frame_len}");
        }
        let mut buf = vec![0u8; frame_len as usize];
        self.stream.read_exact(&mut buf).await?;

        let raw: Vec<u8> = if self.compression_threshold >= 0 {
            let mut r = buf.as_slice();
            let data_len = VarInt::decode(&mut r)
                .map_err(|e| anyhow!("java comp len: {e}"))?
                .0;
            if data_len == 0 {
                r.to_vec()
            } else {
                const MAX_DECOMPRESSED_JAVA_PACKET: u64 = 8 * 1024 * 1024;
                if data_len < 0 || (data_len as u64) > MAX_DECOMPRESSED_JAVA_PACKET {
                    bail!("Java compressed packet length out of bounds: {data_len}");
                }
                let mut dec = ZlibDecoder::new(r).take(MAX_DECOMPRESSED_JAVA_PACKET + 1);
                let mut out = Vec::with_capacity((data_len as usize).min(256 * 1024));
                dec.read_to_end(&mut out)?;
                if out.len() as u64 > MAX_DECOMPRESSED_JAVA_PACKET {
                    bail!("Java decompressed packet exceeds 8 MiB limit");
                }
                out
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
                let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
                enc.write_all(&payload)?;
                inner.extend_from_slice(&enc.finish()?);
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

/// Run a complete Bedrock client session from initial transport connect through Play teardown.
pub async fn run_bedrock_session(
    mut conn: BedrockTransportConn,
    cfg: Arc<GeyserConfig>,
    online_players: Arc<AtomicU32>,
) -> Result<()> {
    let mut compression_enabled = false;
    let send_bedrock = |tx: &tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
                        pkts: &[RawBedrockPacket],
                        comp_on: bool,
                        cfg: &GeyserConfig|
     -> Result<()> {
        if pkts.is_empty() {
            return Ok(());
        }
        let wire = encode_batch(pkts, comp_on, cfg.compression, cfg.compression_threshold)?;
        tx.send(wire).map_err(|_| anyhow!("transport closed"))
    };

    // 1. Handshake phase: RequestNetworkSettings -> NetworkSettings -> Login -> ResourcePacks
    let mut identity: Option<BedrockIdentity> = None;
    let mut packs_done = false;

    while !packs_done {
        let Some(frame) = tokio::time::timeout(Duration::from_secs(15), conn.rx.recv()).await?
        else {
            return Ok(());
        };
        let packets = decode_batch(&frame, compression_enabled)?;
        for pkt in packets {
            match pkt.id {
                PKT_REQUEST_NETWORK_SETTINGS => {
                    let client_proto = decode_request_network_settings(&pkt.body)?;
                    if !cfg.is_protocol_supported(client_proto) {
                        let status = if client_proto < cfg.protocol_version {
                            PlayStatus::FailedClientOutdated
                        } else {
                            PlayStatus::FailedServerOutdated
                        };
                        let _ = send_bedrock(
                            &conn.tx,
                            &[encode_play_status(status)],
                            compression_enabled,
                            &cfg,
                        );
                        bail!("unsupported Bedrock protocol {client_proto}");
                    }
                    let ns = encode_network_settings(
                        cfg.compression_threshold,
                        cfg.compression.wire_id(),
                    );
                    send_bedrock(&conn.tx, &[ns], false, &cfg)?;
                    compression_enabled = true;
                }
                PKT_LOGIN => {
                    let login_data = decode_login(&pkt.body)?;
                    let id = parse_login_identity(&login_data, &cfg)?;
                    tracing::info!(
                        peer = %conn.peer,
                        transport = conn.transport_name,
                        bedrock_name = %id.bedrock_name,
                        java_name = %id.java_username,
                        java_uuid = %id.java_uuid,
                        "Bedrock player logging in"
                    );
                    identity = Some(id);
                    send_bedrock(
                        &conn.tx,
                        &[
                            encode_play_status(PlayStatus::LoginSuccess),
                            encode_resource_packs_info(),
                        ],
                        compression_enabled,
                        &cfg,
                    )?;
                }
                PKT_RESOURCE_PACK_CLIENT_RESPONSE => {
                    let st = decode_resource_pack_client_response(&pkt.body)?;
                    match st {
                        ResourcePackResponseStatus::Refused => {
                            let _ = send_bedrock(
                                &conn.tx,
                                &[encode_disconnect("Resource pack refused")],
                                compression_enabled,
                                &cfg,
                            );
                            return Ok(());
                        }
                        ResourcePackResponseStatus::HaveAllPacks => {
                            send_bedrock(
                                &conn.tx,
                                &[encode_resource_pack_stack(&cfg.game_version)],
                                compression_enabled,
                                &cfg,
                            )?;
                        }
                        ResourcePackResponseStatus::Completed => {
                            packs_done = true;
                            break;
                        }
                        ResourcePackResponseStatus::SendPacks => {
                            send_bedrock(
                                &conn.tx,
                                &[encode_resource_pack_stack(&cfg.game_version)],
                                compression_enabled,
                                &cfg,
                            )?;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let identity = identity.ok_or_else(|| anyhow!("Bedrock completed resource packs without Login"))?;

    // 2. Connect to Java 26.3 backend and drive Login + Configuration -> Play!
    let mut java = match connect_java_backend(&cfg, &identity, conn.peer.ip()).await {
        Ok(j) => j,
        Err(e) => {
            let _ = send_bedrock(
                &conn.tx,
                &[encode_disconnect(&format!("Backend unavailable: {e}"))],
                compression_enabled,
                &cfg,
            );
            return Err(e);
        }
    };

    online_players.fetch_add(1, Ordering::Relaxed);
    let _guard = OnlineGuard(Arc::clone(&online_players));

    let mut translator = SessionTranslator::new(identity, &cfg);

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
                    && send_bedrock(&conn.tx, &tr.to_bedrock, compression_enabled, &cfg).is_err()
                {
                    break;
                }
                if tr.disconnect_reason.is_some() {
                    break;
                }
            }
            bed_opt = conn.rx.recv() => {
                let Some(frame) = bed_opt else { break };
                let Ok(packets) = decode_batch(&frame, compression_enabled) else { continue };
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
                    && send_bedrock(&conn.tx, &bedrock_replies, compression_enabled, &cfg).is_err()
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

/// Open TCP to `cfg.java_backend`, complete Java 26.3 Login + Configuration, and return `JavaStream` in Play!
async fn connect_java_backend(
    cfg: &GeyserConfig,
    id: &BedrockIdentity,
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

    // 3. Drive Java Login loop until LoginFinished
    loop {
        let (pkt_id, body) = tokio::time::timeout(Duration::from_secs(10), java.read_packet()).await??;
        let mut r = body.as_slice();
        match pkt_id {
            x if x == login::clientbound::LOGIN_DISCONNECT => {
                let reason = mc_protocol::read_utf8(&mut r, 32767).unwrap_or_default();
                bail!("Java login disconnected: {reason}");
            }
            x if x == login::clientbound::LOGIN_COMPRESSION => {
                let threshold = VarInt::decode(&mut r)
                    .map_err(|e| anyhow!("compression threshold: {e}"))?
                    .0;
                java.compression_threshold = threshold;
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
                java.write_packet(login::serverbound::LOGIN_ACKNOWLEDGED, &[])
                    .await?;
                break;
            }
            x if x == login::clientbound::HELLO => {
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
