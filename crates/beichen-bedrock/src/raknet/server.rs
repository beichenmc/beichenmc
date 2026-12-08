//! Async Tokio UDP server supporting RakNet v11 and/or NetherNet WebRTC (`str0m`)
//! multiplexed on ONE single UDP socket, accelerated with `quinn-udp` batched
//! `recvmmsg` + `UDP_GRO` receive offload and `UDP_SEGMENT` GSO burst coalescing
//! (with automatic fallback to standard `UdpSocket` I/O on restricted kernels).

use std::collections::HashMap;
use std::io::IoSliceMut;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use quinn_udp::{RecvMeta, Transmit, UdpSockRef, UdpSocketState, BATCH_SIZE};
use tokio::io::Interest;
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

async fn send_transmit(sock: &UdpSocket, state: Option<&UdpSocketState>, tx: &Transmit<'_>) {
    let Some(udp) = state else {
        let _ = sock.send_to(tx.contents, tx.destination).await;
        return;
    };
    loop {
        match sock.try_io(Interest::WRITABLE, || udp.send(UdpSockRef::from(sock), tx)) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if sock.writable().await.is_err() {
                    return;
                }
            }
            Err(_) => {
                // Non-fatal UDP send error; fall back to plain send_to if GSO failed.
                if tx.segment_size.is_some() {
                    let seg = tx.segment_size.unwrap_or(tx.contents.len()).max(1);
                    for chunk in tx.contents.chunks(seg) {
                        let _ = sock.send_to(chunk, tx.destination).await;
                    }
                }
                return;
            }
        }
    }
}

async fn send_one_udp(
    sock: &UdpSocket,
    state: Option<&UdpSocketState>,
    dst: SocketAddr,
    payload: &[u8],
) {
    if payload.is_empty() {
        return;
    }
    let tx = Transmit {
        destination: dst,
        ecn: None,
        contents: payload,
        segment_size: None,
        src_ip: None,
    };
    send_transmit(sock, state, &tx).await;
}

/// Send a burst of datagrams to the same peer, coalescing consecutive equal-size
/// datagrams into a single `UDP_SEGMENT` GSO syscall whenever supported by the OS.
async fn send_burst_udp(
    sock: &UdpSocket,
    state: Option<&UdpSocketState>,
    dst: SocketAddr,
    pkts: &[Vec<u8>],
    gso_scratch: &mut Vec<u8>,
) {
    if pkts.is_empty() {
        return;
    }
    let max_gso = state
        .map(|s| s.max_gso_segments())
        .unwrap_or(1)
        .min(16);
    if max_gso <= 1 || pkts.len() == 1 {
        for pkt in pkts {
            send_one_udp(sock, state, dst, pkt).await;
        }
        return;
    }

    let mut i = 0;
    while i < pkts.len() {
        let seg_len = pkts[i].len();
        if seg_len == 0 {
            i += 1;
            continue;
        }
        // Linux UDP_SEGMENT allows N-1 segments of size `seg_len` plus an optional
        // final trailing segment of size `<= seg_len`.
        let mut end = i + 1;
        while end < pkts.len() && (end - i) < max_gso {
            let len = pkts[end].len();
            if len == 0 || len > seg_len {
                break;
            }
            end += 1;
            if len < seg_len {
                break;
            }
        }
        if end - i == 1 {
            send_one_udp(sock, state, dst, &pkts[i]).await;
        } else {
            gso_scratch.clear();
            for p in &pkts[i..end] {
                gso_scratch.extend_from_slice(p);
            }
            let tx = Transmit {
                destination: dst,
                ecn: None,
                contents: gso_scratch,
                segment_size: Some(seg_len),
                src_ip: None,
            };
            send_transmit(sock, state, &tx).await;
        }
        i = end;
    }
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
    let std_sock = std::net::UdpSocket::bind(bind_addr)?;
    std_sock.set_nonblocking(true)?;
    let udp_state = match UdpSocketState::new(UdpSockRef::from(&std_sock)) {
        Ok(st) => Some(st),
        Err(e) => {
            tracing::warn!(
                err = %e,
                "quinn-udp GRO/GSO initialization unavailable; falling back to standard UDP I/O"
            );
            None
        }
    };
    let sock = UdpSocket::from_std(std_sock)?;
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

    let gro_segments = udp_state.as_ref().map(|s| s.gro_segments()).unwrap_or(1);
    let max_gso = udp_state
        .as_ref()
        .map(|s| s.max_gso_segments())
        .unwrap_or(1);
    tracing::info!(
        bind = %local_addr,
        raknet = enable_raknet,
        nethernet_webrtc = enable_webrtc,
        udp_batch = if udp_state.is_some() { BATCH_SIZE } else { 1 },
        gro_segments,
        max_gso,
        protocol = cfg.protocol_version,
        version = %cfg.game_version,
        "beichen-geyser UDP transport listener started"
    );

    const MAX_RAKNET_PEERS: usize = 2048;
    const MAX_RAKNET_PEERS_PER_IP: usize = 32;
    const MAX_PENDING_HANDSHAKES: usize = 4096;
    const HANDSHAKE_TTL: Duration = Duration::from_secs(10);

    let hub_loop = media_hub.clone();
    let handle = tokio::spawn(async move {
        let mut peers: HashMap<SocketAddr, RakNetPeer> = HashMap::new();
        let mut pending_handshakes: HashMap<SocketAddr, std::time::Instant> = HashMap::new();
        let recv_slot_len = 2048 * gro_segments.clamp(1, 16);
        let mut recv_bufs: Vec<Vec<u8>> = (0..BATCH_SIZE)
            .map(|_| vec![0u8; recv_slot_len])
            .collect();
        let mut recv_metas = [RecvMeta::default(); BATCH_SIZE];
        let mut fallback_buf = vec![0u8; 2048];
        let mut gso_scratch = Vec::with_capacity(16 * 1500);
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
                            let pkts = peer.poll_tick();
                            if !pkts.is_empty() {
                                send_burst_udp(&sock, udp_state.as_ref(), addr, &pkts, &mut gso_scratch).await;
                            }
                        }
                        for addr in dead {
                            peers.remove(&addr);
                        }
                    }
                    if let Some(hub) = &hub_loop {
                        for (dst, pkt) in hub.poll_tick(&conn_tx) {
                            send_one_udp(&sock, udp_state.as_ref(), dst, &pkt).await;
                        }
                    }
                }
                ready = sock.readable(), if udp_state.is_some() => {
                    if ready.is_err() {
                        continue;
                    }
                    let udp = udp_state.as_ref().expect("checked is_some");
                    let count = {
                        let mut iovecs: [IoSliceMut<'_>; BATCH_SIZE] = {
                            let mut iter = recv_bufs.iter_mut();
                            std::array::from_fn(|_| IoSliceMut::new(iter.next().expect("batch buf")))
                        };
                        match sock.try_io(Interest::READABLE, || {
                            udp.recv(UdpSockRef::from(&sock), &mut iovecs, &mut recv_metas)
                        }) {
                            Ok(n) => n,
                            Err(_) => continue,
                        }
                    };
                    for idx in 0..count {
                        let meta = recv_metas[idx];
                        let stride = meta.stride.max(1);
                        let src = meta.addr;
                        let total = meta.len.min(recv_bufs[idx].len());
                        let mut offset = 0usize;
                        while offset < total {
                            let end = (offset + stride).min(total);
                            let data = &recv_bufs[idx][offset..end];
                            offset = end;
                            if data.is_empty() {
                                continue;
                            }
                            if let Some(hub) = &hub_loop
                                && (!enable_raknet || is_webrtc_udp(data))
                            {
                                for (dst, pkt) in hub.on_udp_packet(data, src, &conn_tx) {
                                    send_one_udp(&sock, Some(udp), dst, &pkt).await;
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
                                        send_one_udp(&sock, Some(udp), src, &pong).await;
                                    }
                                }
                                ID_OPEN_CONNECTION_REQUEST_1 => {
                                    if data.len() >= 18 && data[1..17] == RAKNET_MAGIC {
                                        let client_proto = data[17];
                                        if client_proto != RAKNET_PROTOCOL_VERSION {
                                            let rej = encode_incompatible_protocol(server_guid);
                                            send_one_udp(&sock, Some(udp), src, &rej).await;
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
                                            send_one_udp(&sock, Some(udp), src, &reply).await;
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
                                                if !src.ip().is_loopback() {
                                                    let per_ip = peers
                                                        .keys()
                                                        .filter(|a| a.ip() == src.ip())
                                                        .count();
                                                    if per_ip >= MAX_RAKNET_PEERS_PER_IP {
                                                        continue;
                                                    }
                                                }
                                            }
                                            let mtu = u16::from_be_bytes([data[pos], data[pos + 1]]).clamp(400, 1492);
                                            peers.insert(src, RakNetPeer::new(src, mtu));
                                            let reply = encode_open_connection_reply_2(server_guid, src, mtu);
                                            send_one_udp(&sock, Some(udp), src, &reply).await;
                                        }
                                    }
                                }
                                _ => {
                                    if let Some(peer) = peers.get_mut(&src) {
                                        let (replies, new_conn) = peer.on_datagram(data);
                                        if !replies.is_empty() {
                                            send_burst_udp(&sock, Some(udp), src, &replies, &mut gso_scratch).await;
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
                res = sock.recv_from(&mut fallback_buf), if udp_state.is_none() => {
                    let Ok((n, src)) = res else { continue };
                    let data = &fallback_buf[..n];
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
                                        if !src.ip().is_loopback() {
                                            let per_ip = peers
                                                .keys()
                                                .filter(|a| a.ip() == src.ip())
                                                .count();
                                            if per_ip >= MAX_RAKNET_PEERS_PER_IP {
                                                continue;
                                            }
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
