//! Async Tokio UDP server supporting RakNet v11 and/or NetherNet WebRTC (`str0m`)
//! multiplexed on ONE single UDP socket, accelerated with `quinn-udp` batched
//! `recvmmsg` + `UDP_GRO` receive offload and `UDP_SEGMENT` GSO burst coalescing
//! (with automatic fallback to standard `UdpSocket` I/O on restricted kernels).

use std::collections::HashMap;
use std::io::IoSliceMut;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use quinn_udp::{RecvMeta, Transmit, UdpSockRef, UdpSocketState, BATCH_SIZE};
use rand::RngCore;
use tokio::io::Interest;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::config::{GeyserConfig, TransportMode};
use crate::nethernet::webrtc::{is_webrtc_udp, NetherNetMediaHub};
use crate::raknet::codec::{
    compute_raknet_cookie, decode_open_connection_request_2, encode_incompatible_protocol,
    encode_open_connection_reply_1, encode_open_connection_reply_1_with_cookie,
    encode_open_connection_reply_2, encode_unconnected_pong, verify_raknet_cookie,
    ID_OPEN_CONNECTION_REQUEST_1, ID_OPEN_CONNECTION_REQUEST_2, ID_UNCONNECTED_PING,
    ID_UNCONNECTED_PING_OPEN, RAKNET_MAGIC, RAKNET_PROTOCOL_VERSION,
};
use crate::raknet::session::{BedrockTransportConn, RakNetPeer};

const MAX_RAKNET_PEERS: usize = 2048;
const MAX_RAKNET_PEERS_PER_IP: usize = 32;
const MAX_PENDING_HANDSHAKES: usize = 4096;
const HANDSHAKE_TTL: Duration = Duration::from_secs(10);
const COOKIE_ROTATION_SECS: u64 = 30;
const MAX_RATE_LIMIT_IPS: usize = 32_768;
const PER_IP_DATAGRAM_RATE_PER_SEC: f64 = 2_000.0;
const PER_IP_DATAGRAM_BURST: f64 = 200.0;
const GLOBAL_PING_RATE_PER_SEC: f64 = 500.0;
const GLOBAL_PING_BURST: f64 = 250.0;
const GLOBAL_HANDSHAKE_RATE_PER_SEC: f64 = 500.0;
const GLOBAL_HANDSHAKE_BURST: f64 = 250.0;

#[derive(Debug, Clone)]
struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: f64, refill_per_sec: f64, now: Instant) -> Self {
        Self {
            tokens: capacity,
            capacity,
            refill_per_sec,
            last_refill: now,
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Per-IP datagram + global unconnected-ping/handshake rate limiter for the RakNet edge.
struct RakNetRateLimiter {
    per_ip: HashMap<IpAddr, TokenBucket>,
    global_ping: TokenBucket,
    global_handshake: TokenBucket,
}

impl RakNetRateLimiter {
    fn new(now: Instant) -> Self {
        Self {
            per_ip: HashMap::new(),
            global_ping: TokenBucket::new(GLOBAL_PING_BURST, GLOBAL_PING_RATE_PER_SEC, now),
            global_handshake: TokenBucket::new(
                GLOBAL_HANDSHAKE_BURST,
                GLOBAL_HANDSHAKE_RATE_PER_SEC,
                now,
            ),
        }
    }

    fn allow_datagram(&mut self, ip: IpAddr, now: Instant) -> bool {
        if ip.is_loopback() {
            return true;
        }
        if !self.per_ip.contains_key(&ip) {
            if self.per_ip.len() >= MAX_RATE_LIMIT_IPS {
                self.per_ip
                    .retain(|_, b| now.saturating_duration_since(b.last_refill) < Duration::from_secs(60));
                if self.per_ip.len() >= MAX_RATE_LIMIT_IPS {
                    return false;
                }
            }
            self.per_ip.insert(
                ip,
                TokenBucket::new(PER_IP_DATAGRAM_BURST, PER_IP_DATAGRAM_RATE_PER_SEC, now),
            );
        }
        self.per_ip
            .get_mut(&ip)
            .is_some_and(|bucket| bucket.allow(now))
    }

    fn allow_unconnected_ping(&mut self, now: Instant) -> bool {
        self.global_ping.allow(now)
    }

    fn allow_handshake(&mut self, now: Instant) -> bool {
        self.global_handshake.allow(now)
    }
}

fn current_cookie_bucket() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / COOKIE_ROTATION_SECS)
}

struct RakNetDispatcher {
    cfg: Arc<GeyserConfig>,
    server_guid: u64,
    port: u16,
    online_players: Arc<AtomicU32>,
    cookie_secret: [u8; 32],
    peers: HashMap<SocketAddr, RakNetPeer>,
    pending_handshakes: HashMap<SocketAddr, Instant>,
    rate_limiter: RakNetRateLimiter,
}

impl RakNetDispatcher {
    fn new(
        cfg: Arc<GeyserConfig>,
        server_guid: u64,
        port: u16,
        online_players: Arc<AtomicU32>,
    ) -> Self {
        let mut cookie_secret = [0u8; 32];
        rand::rng().fill_bytes(&mut cookie_secret);
        let now = Instant::now();
        Self {
            cfg,
            server_guid,
            port,
            online_players,
            cookie_secret,
            peers: HashMap::new(),
            pending_handshakes: HashMap::new(),
            rate_limiter: RakNetRateLimiter::new(now),
        }
    }

    fn use_security_cookie_for(&self, src: SocketAddr) -> bool {
        self.cfg
            .raknet_security_cookie
            .unwrap_or_else(|| !src.ip().is_loopback())
    }

    fn handle_datagram(
        &mut self,
        data: &[u8],
        src: SocketAddr,
        now: Instant,
    ) -> (Vec<Vec<u8>>, Option<BedrockTransportConn>) {
        if data.is_empty() || !self.rate_limiter.allow_datagram(src.ip(), now) {
            return (Vec::new(), None);
        }

        match data[0] {
            ID_UNCONNECTED_PING | ID_UNCONNECTED_PING_OPEN => {
                if !self.rate_limiter.allow_unconnected_ping(now) {
                    return (Vec::new(), None);
                }
                if data.len() >= 25 && data[9..25] == RAKNET_MAGIC {
                    let ping_time =
                        i64::from_be_bytes(data[1..9].try_into().unwrap_or([0; 8]));
                    let online = self.online_players.load(Ordering::Relaxed);
                    let motd =
                        format_bedrock_motd(&self.cfg, self.server_guid, online, self.port);
                    let pong = encode_unconnected_pong(ping_time, self.server_guid, &motd);
                    return (vec![pong], None);
                }
                (Vec::new(), None)
            }
            ID_OPEN_CONNECTION_REQUEST_1 => {
                if !self.rate_limiter.allow_handshake(now) {
                    return (Vec::new(), None);
                }
                if data.len() >= 18 && data[1..17] == RAKNET_MAGIC {
                    let client_proto = data[17];
                    if client_proto != RAKNET_PROTOCOL_VERSION {
                        let rej = encode_incompatible_protocol(self.server_guid);
                        return (vec![rej], None);
                    }
                    let mtu = (data.len() + 28).clamp(400, 1492) as u16;
                    if self.use_security_cookie_for(src) {
                        let cookie = compute_raknet_cookie(
                            &self.cookie_secret,
                            src,
                            current_cookie_bucket(),
                        );
                        let reply = encode_open_connection_reply_1_with_cookie(
                            self.server_guid,
                            cookie,
                            mtu,
                        );
                        return (vec![reply], None);
                    }
                    if self.pending_handshakes.len() >= MAX_PENDING_HANDSHAKES {
                        self.pending_handshakes
                            .retain(|_, t| now.saturating_duration_since(*t) < HANDSHAKE_TTL);
                    }
                    if self.pending_handshakes.len() < MAX_PENDING_HANDSHAKES {
                        self.pending_handshakes.insert(src, now);
                    }
                    let reply = encode_open_connection_reply_1(self.server_guid, mtu);
                    return (vec![reply], None);
                }
                (Vec::new(), None)
            }
            ID_OPEN_CONNECTION_REQUEST_2 => {
                if !self.rate_limiter.allow_handshake(now) {
                    return (Vec::new(), None);
                }
                if data.len() >= 27 && data[1..17] == RAKNET_MAGIC {
                    let use_cookie = self.use_security_cookie_for(src);
                    let Ok(req2) = decode_open_connection_request_2(data, use_cookie) else {
                        return (Vec::new(), None);
                    };
                    if use_cookie {
                        let Some(cookie) = req2.cookie else {
                            return (Vec::new(), None);
                        };
                        if !verify_raknet_cookie(
                            &self.cookie_secret,
                            src,
                            cookie,
                            current_cookie_bucket(),
                        ) {
                            return (Vec::new(), None);
                        }
                    } else {
                        let saw_req1 = self
                            .pending_handshakes
                            .remove(&src)
                            .is_some_and(|t| now.saturating_duration_since(t) < HANDSHAKE_TTL);
                        if !saw_req1 {
                            return (Vec::new(), None);
                        }
                    }
                    if !self.peers.contains_key(&src) {
                        if self.peers.len() >= MAX_RAKNET_PEERS {
                            return (Vec::new(), None);
                        }
                        if !src.ip().is_loopback() {
                            let per_ip = self
                                .peers
                                .keys()
                                .filter(|a| a.ip() == src.ip())
                                .count();
                            if per_ip >= MAX_RAKNET_PEERS_PER_IP {
                                return (Vec::new(), None);
                            }
                        }
                    }
                    let mtu = req2.mtu.clamp(400, 1492);
                    self.peers.insert(src, RakNetPeer::new(src, mtu));
                    let reply = encode_open_connection_reply_2(self.server_guid, src, mtu);
                    return (vec![reply], None);
                }
                (Vec::new(), None)
            }
            _ => {
                if let Some(peer) = self.peers.get_mut(&src) {
                    let (replies, new_conn) = peer.on_datagram(data);
                    if peer.closed {
                        self.peers.remove(&src);
                    }
                    return (replies, new_conn);
                }
                (Vec::new(), None)
            }
        }
    }
}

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

    let hub_loop = media_hub.clone();
    let handle = tokio::spawn(async move {
        let mut raknet = RakNetDispatcher::new(
            Arc::clone(&cfg),
            server_guid,
            port,
            Arc::clone(&online_players),
        );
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
                        for (&addr, peer) in &mut raknet.peers {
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
                            raknet.peers.remove(&addr);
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
                    let now = Instant::now();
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
                            let (replies, new_conn) = raknet.handle_datagram(data, src, now);
                            if !replies.is_empty() {
                                send_burst_udp(&sock, Some(udp), src, &replies, &mut gso_scratch).await;
                            }
                            if let Some(conn) = new_conn {
                                let _ = conn_tx.send(conn);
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

                    let (replies, new_conn) = raknet.handle_datagram(data, src, Instant::now());
                    for r in replies {
                        let _ = sock.send_to(&r, src).await;
                    }
                    if let Some(conn) = new_conn {
                        let _ = conn_tx.send(conn);
                    }
                }
            }
        }
    });

    Ok((local_addr, media_hub, handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raknet::codec::{
        encode_open_connection_request_2, ID_OPEN_CONNECTION_REPLY_1, ID_OPEN_CONNECTION_REPLY_2,
    };

    fn make_req1(mtu_len: usize) -> Vec<u8> {
        let mut req1 = vec![0u8; mtu_len];
        req1[0] = ID_OPEN_CONNECTION_REQUEST_1;
        req1[1..17].copy_from_slice(&RAKNET_MAGIC);
        req1[17] = RAKNET_PROTOCOL_VERSION;
        req1
    }

    #[test]
    fn non_loopback_handshake_enforces_stateless_hmac_security_cookie() {
        let mut disp = RakNetDispatcher::new(
            Arc::new(GeyserConfig::default()),
            0x9988_7766_5544_3322,
            19132,
            Arc::new(AtomicU32::new(0)),
        );
        let remote_client: SocketAddr = "198.51.100.42:40000".parse().unwrap();
        let server_addr: SocketAddr = "203.0.113.1:19132".parse().unwrap();
        let now = Instant::now();

        // Request1 from non-loopback peer receives HasSecurity=1 + 4-byte cookie and stores NO pending state
        let (replies1, _) = disp.handle_datagram(&make_req1(1200), remote_client, now);
        assert_eq!(replies1.len(), 1);
        assert_eq!(replies1[0][0], ID_OPEN_CONNECTION_REPLY_1);
        assert_eq!(replies1[0].len(), 32);
        assert_eq!(replies1[0][25], 1, "HasSecurity must be 1 for non-loopback peer");
        assert!(
            disp.pending_handshakes.is_empty(),
            "cookie mode must remain stateless on OpenConnectionRequest1"
        );
        let cookie = u32::from_be_bytes(replies1[0][26..30].try_into().unwrap());

        // Forged/wrong cookie in Request2 MUST be dropped without allocating a RakNetPeer
        let bad_req2 =
            encode_open_connection_request_2(server_addr, 1200, 777, Some(cookie ^ 0xFFFF_FFFF));
        let (bad_replies, _) = disp.handle_datagram(&bad_req2, remote_client, now);
        assert!(bad_replies.is_empty());
        assert!(disp.peers.is_empty());

        // Valid cookie from different IP MUST ALSO be rejected
        let spoofed_ip: SocketAddr = "198.51.100.99:40000".parse().unwrap();
        let req2_good = encode_open_connection_request_2(server_addr, 1200, 777, Some(cookie));
        let (spoof_replies, _) = disp.handle_datagram(&req2_good, spoofed_ip, now);
        assert!(spoof_replies.is_empty());
        assert!(disp.peers.is_empty());

        // Valid cookie from matching IP allocates RakNetPeer and replies with OpenConnectionReply2
        let (ok_replies, _) = disp.handle_datagram(&req2_good, remote_client, now);
        assert_eq!(ok_replies.len(), 1);
        assert_eq!(ok_replies[0][0], ID_OPEN_CONNECTION_REPLY_2);
        assert!(disp.peers.contains_key(&remote_client));
    }

    #[test]
    fn rate_limits_per_ip_burst_and_global_unconnected_ping_flood() {
        let mut disp = RakNetDispatcher::new(
            Arc::new(GeyserConfig::default()),
            0x1234,
            19132,
            Arc::new(AtomicU32::new(5)),
        );
        let now = Instant::now();
        let mut ping = Vec::with_capacity(33);
        ping.push(ID_UNCONNECTED_PING);
        ping.extend_from_slice(&123i64.to_be_bytes());
        ping.extend_from_slice(&RAKNET_MAGIC);
        ping.extend_from_slice(&999u64.to_be_bytes());

        // Single non-loopback IP hits per-IP burst cap (200) cleanly
        let attacker: SocketAddr = "198.51.100.77:55555".parse().unwrap();
        let mut accepted = 0usize;
        for _ in 0..250 {
            let (r, _) = disp.handle_datagram(&ping, attacker, now);
            if !r.is_empty() {
                accepted += 1;
            }
        }
        assert_eq!(accepted, PER_IP_DATAGRAM_BURST as usize);

        // Distributed flood from many IPs hits global unconnected-ping cap (250 total)
        let mut extra_accepted = 0usize;
        for i in 0..100u16 {
            let ip: SocketAddr = format!("203.0.113.{}:50000", (i % 200) + 1).parse().unwrap();
            let (r, _) = disp.handle_datagram(&ping, ip, now);
            if !r.is_empty() {
                extra_accepted += 1;
            }
        }
        assert_eq!(
            accepted + extra_accepted,
            GLOBAL_PING_BURST as usize,
            "global unconnected-ping burst cap must throttle distributed ping floods"
        );
    }
}
