//! Async Tokio UDP server supporting RakNet v11 and/or NetherNet WebRTC (`str0m`)
//! multiplexed on ONE single UDP socket!

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::config::{GeyserConfig, TransportMode};
use crate::nethernet::webrtc::{is_webrtc_udp, NetherNetMediaHub};
use crate::raknet::codec::{
    encode_incompatible_protocol, encode_open_connection_reply_1, encode_open_connection_reply_2,
    encode_unconnected_pong, read_raknet_addr, ID_OPEN_CONNECTION_REQUEST_1,
    ID_OPEN_CONNECTION_REQUEST_2, ID_UNCONNECTED_PING, ID_UNCONNECTED_PING_OPEN, RAKNET_MAGIC,
    RAKNET_PROTOCOL_VERSION,
};
use crate::raknet::session::{BedrockTransportConn, RakNetPeer};

/// Format the canonical Bedrock RakNet `UnconnectedPong` MOTD string.
pub fn format_bedrock_motd(
    cfg: &GeyserConfig,
    server_guid: u64,
    online_players: u32,
    port: u16,
) -> String {
    let line1 = cfg.motd_line1.replace(';', " ");
    let line2 = cfg.motd_line2.replace(';', " ");
    format!(
        "MCPE;{line1};{};{};{online_players};{};{server_guid};{line2};Survival;1;{port};{port};0;",
        cfg.protocol_version, cfg.game_version, cfg.max_players
    )
}

/// Spawn the async UDP transport listener (RakNet v11, NetherNet WebRTC, or both multiplexed
/// on one UDP socket) and return `(local_addr, Option<Arc<NetherNetMediaHub>>, JoinHandle)`.
pub async fn spawn_udp_transport(
    cfg: Arc<GeyserConfig>,
    bind_addr: SocketAddr,
    server_guid: u64,
    online_players: Arc<AtomicU32>,
    conn_tx: mpsc::UnboundedSender<BedrockTransportConn>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(
    SocketAddr,
    Option<Arc<NetherNetMediaHub>>,
    tokio::task::JoinHandle<()>,
)> {
    let sock = UdpSocket::bind(bind_addr).await?;
    let local_addr = sock.local_addr()?;
    let port = local_addr.port();

    let enable_raknet = matches!(cfg.transport, TransportMode::RakNet | TransportMode::Both);
    let enable_webrtc = matches!(
        cfg.transport,
        TransportMode::NetherNet | TransportMode::Both
    );

    let media_hub = if enable_webrtc {
        Some(Arc::new(NetherNetMediaHub::new(
            local_addr,
            &cfg.signaling.advertise_addresses,
        )))
    } else {
        None
    };

    tracing::info!(
        bind = %local_addr,
        raknet = enable_raknet,
        nethernet_webrtc = enable_webrtc,
        protocol = cfg.protocol_version,
        version = %cfg.game_version,
        "beichen-geyser UDP transport listener started"
    );

    const MAX_RAKNET_PEERS: usize = 2048;
    const MAX_RAKNET_PEERS_PER_IP: usize = 8;
    const MAX_PENDING_HANDSHAKES: usize = 4096;
    const HANDSHAKE_TTL: Duration = Duration::from_secs(10);

    let hub_loop = media_hub.clone();
    let handle = tokio::spawn(async move {
        let mut peers: HashMap<SocketAddr, RakNetPeer> = HashMap::new();
        let mut pending_handshakes: HashMap<SocketAddr, std::time::Instant> = HashMap::new();
        let mut buf = vec![0u8; 2048];
        let mut tick = tokio::time::interval(Duration::from_millis(5));

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    if enable_raknet {
                        let mut dead = Vec::new();
                        for (&addr, peer) in &mut peers {
                            if peer.is_timed_out() {
                                dead.push(addr);
                                continue;
                            }
                            for pkt in peer.poll_tick() {
                                let _ = sock.send_to(&pkt, addr).await;
                            }
                        }
                        for addr in dead {
                            peers.remove(&addr);
                        }
                    }
                    if let Some(hub) = &hub_loop {
                        for (dst, pkt) in hub.poll_tick(&conn_tx) {
                            let _ = sock.send_to(&pkt, dst).await;
                        }
                    }
                }
                res = sock.recv_from(&mut buf) => {
                    let Ok((n, src)) = res else { continue };
                    let data = &buf[..n];
                    if data.is_empty() {
                        continue;
                    }

                    // Demux WebRTC STUN/DTLS packets to str0m when NetherNet is enabled.
                    if let Some(hub) = &hub_loop
                        && (!enable_raknet || is_webrtc_udp(data))
                    {
                        for (dst, pkt) in hub.on_udp_packet(data, src, &conn_tx) {
                            let _ = sock.send_to(&pkt, dst).await;
                        }
                        continue;
                    }

                    if !enable_raknet {
                        continue;
                    }

                    match data[0] {
                        ID_UNCONNECTED_PING | ID_UNCONNECTED_PING_OPEN => {
                            if data.len() >= 25 && data[9..25] == RAKNET_MAGIC {
                                let ping_time = i64::from_be_bytes(data[1..9].try_into().unwrap_or([0; 8]));
                                let online = online_players.load(Ordering::Relaxed);
                                let motd = format_bedrock_motd(&cfg, server_guid, online, port);
                                let pong = encode_unconnected_pong(ping_time, server_guid, &motd);
                                let _ = sock.send_to(&pong, src).await;
                            }
                        }
                        ID_OPEN_CONNECTION_REQUEST_1 => {
                            if data.len() >= 18 && data[1..17] == RAKNET_MAGIC {
                                let client_proto = data[17];
                                if client_proto != RAKNET_PROTOCOL_VERSION {
                                    let rej = encode_incompatible_protocol(server_guid);
                                    let _ = sock.send_to(&rej, src).await;
                                } else {
                                    let mtu = (data.len() + 28).clamp(400, 1492) as u16;
                                    let now = std::time::Instant::now();
                                    if pending_handshakes.len() >= MAX_PENDING_HANDSHAKES {
                                        pending_handshakes.retain(|_, t| now.duration_since(*t) < HANDSHAKE_TTL);
                                    }
                                    if pending_handshakes.len() < MAX_PENDING_HANDSHAKES {
                                        pending_handshakes.insert(src, now);
                                    }
                                    let reply = encode_open_connection_reply_1(server_guid, mtu);
                                    let _ = sock.send_to(&reply, src).await;
                                }
                            }
                        }
                        ID_OPEN_CONNECTION_REQUEST_2 => {
                            if data.len() >= 27 && data[1..17] == RAKNET_MAGIC {
                                let now = std::time::Instant::now();
                                let saw_req1 = pending_handshakes
                                    .remove(&src)
                                    .is_some_and(|t| now.duration_since(t) < HANDSHAKE_TTL);
                                if !saw_req1 {
                                    continue;
                                }
                                let mut pos = 17usize;
                                if read_raknet_addr(data, &mut pos).is_ok() && data.len() >= pos + 10 {
                                    if !peers.contains_key(&src) {
                                        if peers.len() >= MAX_RAKNET_PEERS {
                                            continue;
                                        }
                                        let per_ip = peers
                                            .keys()
                                            .filter(|a| a.ip() == src.ip())
                                            .count();
                                        if per_ip >= MAX_RAKNET_PEERS_PER_IP {
                                            continue;
                                        }
                                    }
                                    let mtu = u16::from_be_bytes([data[pos], data[pos + 1]]).clamp(400, 1492);
                                    peers.insert(src, RakNetPeer::new(src, mtu));
                                    let reply = encode_open_connection_reply_2(server_guid, src, mtu);
                                    let _ = sock.send_to(&reply, src).await;
                                }
                            }
                        }
                        _ => {
                            if let Some(peer) = peers.get_mut(&src) {
                                let (replies, new_conn) = peer.on_datagram(data);
                                for r in replies {
                                    let _ = sock.send_to(&r, src).await;
                                }
                                if let Some(conn) = new_conn {
                                    let _ = conn_tx.send(conn);
                                }
                                if peer.closed {
                                    peers.remove(&src);
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    Ok((local_addr, media_hub, handle))
}
