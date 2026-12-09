//! Real pure-Rust WebRTC media plane (`str0m` + `dimpl` DTLS 1.2/1.3 + ICE + SCTP DataChannels)
//! for Minecraft Bedrock Edition's **NetherNet** transport.
//!
//! Features:
//! - RFC 7983 + STUN magic cookie demuxing (`is_webrtc_udp`) so NetherNet WebRTC and RakNet v11
//!   can share ONE single UDP socket seamlessly in `TransportMode::Both`.
//! - Per-connection `str0m::Rtc` Sans-I/O peer state machine:
//!   - Accepts SDP offers from `CONNECTREQUEST` and emits real DTLS/ICE/SCTP SDP answers.
//!   - Applies trickle-ICE candidates from `CANDIDATEADD`.
//!   - Bridges `"ReliableDataChannel"` (with 10 KB `segments_remaining` segmentation) and
//!     `"UnreliableDataChannel"` into [`BedrockTransportConn`] for [`crate::session::run_bedrock_session`].
//! - Includes [`NetherNetTestClient`] (a real second `str0m::Rtc` peer) for live localhost
//!   ICE + DTLS + SCTP end-to-end integration tests.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Once;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use sha1::Sha1;
use str0m::channel::ChannelId;
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::auth::VerifiedTransportIdentity;
use crate::nethernet::framing::{
    parse_stun_binding_request, segment_nethernet_message, NetherNetReassembler, STUN_MAGIC_COOKIE,
};
use crate::raknet::session::BedrockTransportConn;

static INIT_CRYPTO: Once = Once::new();

/// Install `str0m`'s pure-Rust crypto provider (`str0m-rust-crypto` + `dimpl`) once per process.
pub fn ensure_crypto_provider() {
    INIT_CRYPTO.call_once(|| {
        str0m::crypto::from_feature_flags().install_process_default();
    });
}

/// Demultiplex helper (RFC 7983 + RFC 5389) separating WebRTC STUN/DTLS UDP datagrams
/// from RakNet v11 UDP datagrams on a shared socket.
///
/// - STUN: `len >= 20 && (b0 & 0xC0) == 0 && bytes[4..8] == 0x2112A442`
/// - DTLS (wrapping SCTP DataChannels): `len >= 13 && (20..=63).contains(&b0)`
///
/// Completely disjoint from RakNet offline packets (`0x01/0x02/0x05/0x07`), FrameSets
/// (`0x80..=0x8F`), `ACK` (`0xC0`), and `NACK` (`0xA0`).
#[inline]
pub fn is_webrtc_udp(buf: &[u8]) -> bool {
    if buf.len() >= 20
        && (buf[0] & 0xC0) == 0
        && u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) == STUN_MAGIC_COOKIE
    {
        return true;
    }
    if buf.len() >= 13 && (20..=63).contains(&buf[0]) {
        return true;
    }
    false
}

const MAX_WEBRTC_PEERS: usize = 256;
const PENDING_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const IDLE_PEER_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PENDING_SEGMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PENDING_SEGMENTS: usize = 512;

fn is_local_or_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
        }
    }
}

fn is_forbidden_ice_ip(ip: IpAddr, allow_loopback: bool, owner_ip: Option<IpAddr>) -> bool {
    if allow_loopback && ip.is_loopback() {
        return false;
    }
    if owner_ip == Some(ip) {
        return false;
    }
    // Allow loopback/private LAN candidates when the signaling client itself connected from
    // loopback or the local LAN (e.g., Windows GDK Bedrock connecting to 127.0.0.1 while
    // advertising its 192.168.x.x host candidate).
    if owner_ip.is_some_and(is_local_or_private_ip) && is_local_or_private_ip(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (64..=127).contains(&o[1]))
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_forbidden_ice_ip(IpAddr::V4(v4), allow_loopback, owner_ip);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
        }
    }
}

struct WebRtcPeer {
    connection_id: u64,
    owner_ip: Option<IpAddr>,
    local_ufrag: Option<String>,
    local_pwd: Option<String>,
    transport_identity: Option<VerifiedTransportIdentity>,
    rtc: Rtc,
    peer_addr: Option<SocketAddr>,
    reliable_ch: Option<ChannelId>,
    unreliable_ch: Option<ChannelId>,
    reassembler: NetherNetReassembler,
    game_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    outbound_rx: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    /// FIFO queue of 10 KB NetherNet segments awaiting SCTP send-buffer space.
    /// Guarantees zero dropped segments when `str0m::Channel::write` returns `Ok(false)`.
    pending_segments: VecDeque<Vec<u8>>,
    pending_segment_bytes: usize,
    outbound_closed: bool,
    /// Auto-detected per peer: retail Bedrock NetherNet omits the RakNet `0xFE` batch header
    /// on `ReliableDataChannel` (`None` until first inbound message).
    strip_fe: Option<bool>,
    created: Instant,
    last_activity: Instant,
    closed: bool,
}

impl WebRtcPeer {
    /// Drain queued Bedrock batches into segmented NetherNet chunks and pump them into `str0m`
    /// SCTP with bounded backpressure (closing the peer on oversize payload or pending overflow).
    fn flush_outbound(&mut self) {
        let Some(cid) = self.reliable_ch else {
            if self.outbound_closed {
                self.rtc.disconnect();
                self.closed = true;
            }
            return;
        };
        let strip = self.strip_fe == Some(true);
        if let Some(rx) = self.outbound_rx.as_mut() {
            while self.pending_segments.len() < MAX_PENDING_SEGMENTS
                && self.pending_segment_bytes < MAX_PENDING_SEGMENT_BYTES
            {
                match rx.try_recv() {
                    Ok(payload) => {
                        let wire_slice: &[u8] =
                            if strip && payload.first().copied() == Some(0xFE) {
                                &payload[1..]
                            } else {
                                &payload[..]
                            };
                        match crate::nethernet::framing::try_segment_nethernet_message(wire_slice) {
                            Ok(segs) => {
                                let add_bytes: usize = segs.iter().map(Vec::len).sum();
                                if self.pending_segments.len().saturating_add(segs.len())
                                    > MAX_PENDING_SEGMENTS
                                    || self.pending_segment_bytes.saturating_add(add_bytes)
                                        > MAX_PENDING_SEGMENT_BYTES
                                {
                                    tracing::warn!(
                                        conn_id = self.connection_id,
                                        pending_bytes = self.pending_segment_bytes,
                                        add_bytes,
                                        "NetherNet outbound pending queue cap exceeded; closing peer"
                                    );
                                    self.rtc.disconnect();
                                    self.closed = true;
                                    return;
                                }
                                for seg in segs {
                                    self.pending_segment_bytes =
                                        self.pending_segment_bytes.saturating_add(seg.len());
                                    self.pending_segments.push_back(seg);
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    conn_id = self.connection_id,
                                    err = %e,
                                    "oversize NetherNet outbound payload; closing peer"
                                );
                                self.rtc.disconnect();
                                self.closed = true;
                                return;
                            }
                        }
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        self.outbound_closed = true;
                        break;
                    }
                }
            }
        }
        while let Some(front) = self.pending_segments.front() {
            let Some(mut ch) = self.rtc.channel(cid) else {
                break;
            };
            match ch.write(true, front) {
                Ok(true) => {
                    if let Some(popped) = self.pending_segments.pop_front() {
                        self.pending_segment_bytes =
                            self.pending_segment_bytes.saturating_sub(popped.len());
                    }
                }
                Ok(false) => {
                    // SCTP send window full; retry on next incoming SACK or poll tick.
                    break;
                }
                Err(e) => {
                    tracing::debug!(
                        conn_id = self.connection_id,
                        err = %e,
                        "NetherNet DataChannel write failed"
                    );
                    self.closed = true;
                    break;
                }
            }
        }
        if self.outbound_closed && self.pending_segments.is_empty() {
            self.rtc.disconnect();
            self.closed = true;
        }
    }

    fn drain_outputs(
        &mut self,
        conn_tx: &mpsc::UnboundedSender<BedrockTransportConn>,
        transmits: &mut Vec<(SocketAddr, Vec<u8>)>,
    ) {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(_)) => break,
                Ok(Output::Transmit(tx)) => {
                    transmits.push((tx.destination, tx.contents.to_vec()));
                }
                Ok(Output::Event(ev)) => match ev {
                    Event::ChannelOpen(cid, label) => {
                        tracing::debug!(
                            conn_id = self.connection_id,
                            label = %label,
                            "NetherNet WebRTC DataChannel opened"
                        );
                        if label.eq_ignore_ascii_case("UnreliableDataChannel") {
                            self.unreliable_ch = Some(cid);
                        } else if self.reliable_ch.is_none()
                            || label.eq_ignore_ascii_case("ReliableDataChannel")
                        {
                            self.reliable_ch = Some(cid);
                        }
                        if self.game_tx.is_none() {
                            let (in_tx, in_rx) = mpsc::unbounded_channel();
                            let (out_tx, out_rx) = mpsc::unbounded_channel();
                            self.game_tx = Some(in_tx);
                            self.outbound_rx = Some(out_rx);
                            let peer = self.peer_addr.unwrap_or_else(|| {
                                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
                            });
                            let _ = conn_tx.send(BedrockTransportConn {
                                peer,
                                transport_name: "nethernet",
                                rx: in_rx,
                                tx: out_tx,
                                transport_identity: self.transport_identity.clone(),
                            });
                        }
                    }
                    Event::ChannelData(cd) => {
                        self.last_activity = Instant::now();
                        if Some(cd.id) == self.unreliable_ch {
                            if let Some(tx) = &self.game_tx {
                                let _ = tx.send(cd.data);
                            }
                        } else if let Ok(Some(mut full)) = self.reassembler.push(&cd.data)
                            && let Some(tx) = &self.game_tx
                        {
                            // Auto-detect raw NetherNet framing (no 0xFE RakNet prefix) used by
                            // retail Bedrock 1.26.65+ / go-nethernet, while staying compatible
                            // with 0xFE-prefixed test clients.
                            let strip = *self
                                .strip_fe
                                .get_or_insert_with(|| full.first().copied() != Some(0xFE));
                            if strip {
                                let mut with_fe = Vec::with_capacity(full.len() + 1);
                                with_fe.push(0xFE);
                                with_fe.extend_from_slice(&full);
                                full = with_fe;
                            }
                            let _ = tx.send(full);
                        }
                    }
                    Event::ChannelClose(cid) => {
                        if Some(cid) == self.reliable_ch {
                            self.closed = true;
                            self.game_tx = None;
                        }
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        self.closed = true;
                        self.game_tx = None;
                    }
                    _ => {}
                },
                Err(e) => {
                    tracing::debug!(conn_id = self.connection_id, err = %e, "str0m poll error");
                    self.closed = true;
                    break;
                }
            }
        }
    }
}

#[derive(Default)]
struct HubInner {
    peers: HashMap<u64, WebRtcPeer>,
    ufrag_to_conn: HashMap<String, u64>,
    addr_to_conn: HashMap<SocketAddr, u64>,
}

impl HubInner {
    fn remove_peer(&mut self, conn_id: u64) {
        if let Some(peer) = self.peers.remove(&conn_id) {
            if let Some(ref ufrag) = peer.local_ufrag
                && self.ufrag_to_conn.get(ufrag).copied() == Some(conn_id)
            {
                self.ufrag_to_conn.remove(ufrag);
            }
            if let Some(addr) = peer.peer_addr
                && self.addr_to_conn.get(&addr).copied() == Some(conn_id)
            {
                self.addr_to_conn.remove(&addr);
            }
        }
    }

    fn bind_peer_addr(&mut self, conn_id: u64, new_addr: SocketAddr) {
        if let Some(peer) = self.peers.get_mut(&conn_id) {
            if let Some(old_addr) = peer.peer_addr
                && old_addr != new_addr
                && self.addr_to_conn.get(&old_addr).copied() == Some(conn_id)
            {
                self.addr_to_conn.remove(&old_addr);
            }
            peer.peer_addr = Some(new_addr);
            self.addr_to_conn.insert(new_addr, conn_id);
        }
    }

    fn reap_stale(&mut self) {
        let dead: Vec<u64> = self
            .peers
            .iter()
            .filter_map(|(&id, p)| {
                let expired = p.closed
                    || (p.game_tx.is_none() && p.created.elapsed() > PENDING_HANDSHAKE_TIMEOUT)
                    || p.last_activity.elapsed() > IDLE_PEER_TIMEOUT;
                expired.then_some(id)
            })
            .collect();
        for id in dead {
            self.remove_peer(id);
        }
    }
}

/// Shared registry of active NetherNet WebRTC (`str0m`) peers.
pub struct NetherNetMediaHub {
    local_udp_addr: SocketAddr,
    advertise_ips: Vec<IpAddr>,
    inner: Mutex<HubInner>,
}

impl NetherNetMediaHub {
    pub fn new(local_udp_addr: SocketAddr, advertise_addresses: &[String]) -> Self {
        ensure_crypto_provider();
        let mut ips: Vec<IpAddr> = advertise_addresses
            .iter()
            .filter_map(|s| s.parse::<IpAddr>().ok())
            .collect();
        if ips.is_empty() {
            let fallback = if local_udp_addr.ip().is_unspecified() {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else {
                local_udp_addr.ip()
            };
            ips.push(fallback);
        }
        Self {
            local_udp_addr,
            advertise_ips: ips,
            inner: Mutex::new(HubInner::default()),
        }
    }

    pub fn local_udp_addr(&self) -> SocketAddr {
        self.local_udp_addr
    }

    /// Number of currently tracked WebRTC peers (pending + active).
    pub fn peer_count(&self) -> usize {
        self.inner.lock().peers.len()
    }

    /// Current remote UDP socket address bound to `connection_id`, if any.
    pub fn peer_addr_for(&self, connection_id: u64) -> Option<SocketAddr> {
        self.inner
            .lock()
            .peers
            .get(&connection_id)
            .and_then(|p| p.peer_addr)
    }

    /// Accept a remote WebRTC SDP offer (`CONNECTREQUEST`), allocate a real `str0m::Rtc` peer,
    /// add local host ICE candidates, and return the generated SDP Answer string.
    pub fn accept_offer(&self, connection_id: u64, sdp_offer: &str) -> Result<String> {
        self.accept_offer_from(connection_id, sdp_offer, None)
    }

    /// Same as [`Self::accept_offer`], binding `connection_id` to `owner_ip` and enforcing peer caps.
    pub fn accept_offer_from(
        &self,
        connection_id: u64,
        sdp_offer: &str,
        owner_ip: Option<IpAddr>,
    ) -> Result<String> {
        self.accept_offer_with_identity(connection_id, sdp_offer, owner_ip, None)
    }

    /// Same as [`Self::accept_offer_from`], additionally attaching a pre-verified SDP `a=identity:`
    /// [`VerifiedTransportIdentity`] that will be delivered on [`BedrockTransportConn`].
    pub fn accept_offer_with_identity(
        &self,
        connection_id: u64,
        sdp_offer: &str,
        owner_ip: Option<IpAddr>,
        transport_identity: Option<VerifiedTransportIdentity>,
    ) -> Result<String> {
        ensure_crypto_provider();
        {
            let mut guard = self.inner.lock();
            guard.reap_stale();
            if let Some(existing) = guard.peers.get(&connection_id)
                && existing.owner_ip.is_some()
                && existing.owner_ip != owner_ip
            {
                anyhow::bail!("connection_id {connection_id} is owned by another peer");
            }
            if !guard.peers.contains_key(&connection_id) && guard.peers.len() >= MAX_WEBRTC_PEERS {
                anyhow::bail!("WebRTC peer limit ({MAX_WEBRTC_PEERS}) reached");
            }
        }
        let allow_loopback = self.local_udp_addr.ip().is_loopback();
        // Strip embedded SDP remote candidate lines pointing to forbidden/internal IPs (ICE UDP SSRF)
        // and strip Bedrock's `a=identity:` attribute before handing the offer to str0m.
        let normalized = normalize_sdp_newlines(sdp_offer)
            .lines()
            .filter(|line| {
                let t = line.trim();
                if t.starts_with("a=identity:") {
                    return false;
                }
                if let Some(cand_line) = t.strip_prefix("a=candidate:") {
                    if let Ok(c) = Candidate::from_sdp_string(&format!("candidate:{cand_line}"))
                        && is_forbidden_ice_ip(c.addr().ip(), allow_loopback, owner_ip)
                    {
                        return false;
                    }
                }
                true
            })
            .collect::<Vec<_>>()
            .join("\r\n")
            + "\r\n";
        let offer = SdpOffer::from_sdp_string(&normalized)
            .map_err(|e| anyhow!("invalid WebRTC SDP offer: {e}"))?;

        let now = Instant::now();
        let mut rtc = RtcConfig::new()
            .set_ice_lite(true)
            .set_mtu(1100..=1200)
            .set_sctp_max_buffered_amount(4 * 1024 * 1024)
            .build(now);
        let mut added_ips: Vec<IpAddr> = Vec::new();
        for &ip in &self.advertise_ips {
            let cand_addr = SocketAddr::new(ip, self.local_udp_addr.port());
            if let Ok(c) = Candidate::host(cand_addr, Protocol::Udp) {
                rtc.add_local_candidate(c);
                added_ips.push(ip);
            }
        }
        // When bound to 0.0.0.0, also discover the primary LAN interface IP (both routed toward
        // `owner_ip` and the default LAN route) so Windows GDK / LAN clients that gather their
        // LAN IPv4 while connecting to 127.0.0.1 or the LAN IP always have a matching candidate.
        if self.local_udp_addr.ip().is_unspecified() {
            let mut probe_targets: Vec<SocketAddr> = Vec::new();
            if let Some(peer_ip) = owner_ip
                && !peer_ip.is_loopback()
            {
                probe_targets.push(SocketAddr::new(peer_ip, 9));
            }
            probe_targets.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 80));
            for target in probe_targets {
                if let Ok(probe) = std::net::UdpSocket::bind("0.0.0.0:0")
                    && probe.connect(target).is_ok()
                    && let Ok(local_if) = probe.local_addr()
                    && !local_if.ip().is_unspecified()
                    && !added_ips.contains(&local_if.ip())
                    && let Ok(c) = Candidate::host(
                        SocketAddr::new(local_if.ip(), self.local_udp_addr.port()),
                        Protocol::Udp,
                    )
                {
                    rtc.add_local_candidate(c);
                    added_ips.push(local_if.ip());
                }
            }
        }
        // Also register the actual bound socket address if different from advertised IPs.
        if !self.local_udp_addr.ip().is_unspecified()
            && !added_ips.contains(&self.local_udp_addr.ip())
            && let Ok(c) = Candidate::host(self.local_udp_addr, Protocol::Udp)
        {
            rtc.add_local_candidate(c);
        }

        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| anyhow!("str0m accept_offer failed: {e}"))?;
        let answer_sdp = answer.to_sdp_string();
        let local_ufrag = extract_sdp_attr(&answer_sdp, "a=ice-ufrag:");
        let local_pwd = extract_sdp_attr(&answer_sdp, "a=ice-pwd:");

        let mut guard = self.inner.lock();
        guard.reap_stale();
        if !guard.peers.contains_key(&connection_id) && guard.peers.len() >= MAX_WEBRTC_PEERS {
            anyhow::bail!("WebRTC peer limit ({MAX_WEBRTC_PEERS}) reached");
        }
        // Clean up any prior index entries if replacing an existing peer for the same owner.
        guard.remove_peer(connection_id);
        if let Some(ref ufrag) = local_ufrag {
            guard.ufrag_to_conn.insert(ufrag.clone(), connection_id);
        }
        guard.peers.insert(
            connection_id,
            WebRtcPeer {
                connection_id,
                owner_ip,
                local_ufrag,
                local_pwd,
                transport_identity,
                rtc,
                peer_addr: None,
                reliable_ch: None,
                unreliable_ch: None,
                reassembler: NetherNetReassembler::default(),
                game_tx: None,
                outbound_rx: None,
                pending_segments: VecDeque::new(),
                pending_segment_bytes: 0,
                outbound_closed: false,
                strip_fe: None,
                created: now,
                last_activity: now,
                closed: false,
            },
        );
        Ok(answer_sdp)
    }

    /// Add a trickled remote ICE candidate (`CANDIDATEADD`) to an active peer.
    pub fn add_candidate(&self, connection_id: u64, candidate_str: &str) -> bool {
        self.add_candidate_from(connection_id, candidate_str, None)
    }

    /// Add a trickled remote ICE candidate from `owner_ip`, rejecting private/internal candidate IPs.
    pub fn add_candidate_from(
        &self,
        connection_id: u64,
        candidate_str: &str,
        owner_ip: Option<IpAddr>,
    ) -> bool {
        let trimmed = candidate_str.trim();
        let stripped = trimmed.strip_prefix("a=").unwrap_or(trimmed);
        let Ok(cand) = Candidate::from_sdp_string(stripped) else {
            return false;
        };
        let allow_loopback = self.local_udp_addr.ip().is_loopback();
        if is_forbidden_ice_ip(cand.addr().ip(), allow_loopback, owner_ip) {
            return false;
        }
        let mut guard = self.inner.lock();
        if let Some(peer) = guard.peers.get_mut(&connection_id)
            && (peer.owner_ip.is_none() || peer.owner_ip == owner_ip)
        {
            peer.rtc.add_remote_candidate(cand);
            return true;
        }
        false
    }

    /// Close & remove a peer (`CONNECTERROR` or cleanup).
    pub fn close_session(&self, connection_id: u64) {
        self.close_session_from(connection_id, None);
    }

    /// Close & remove a peer only if called by the owning IP (or unbound local caller).
    pub fn close_session_from(&self, connection_id: u64, owner_ip: Option<IpAddr>) {
        let mut guard = self.inner.lock();
        if guard
            .peers
            .get(&connection_id)
            .is_some_and(|p| p.owner_ip.is_none() || p.owner_ip == owner_ip)
        {
            guard.remove_peer(connection_id);
        }
    }

    /// Feed one incoming STUN/DTLS UDP packet into the matching `str0m` peer.
    ///
    /// Routes via:
    /// 1. O(1) bound `peer_addr` lookup (`addr_to_conn`).
    /// 2. O(1) RFC 5389 STUN Binding Request `USERNAME` (`0x0006`, `<local_ufrag>:<remote_ufrag>`)
    ///    lookup (`ufrag_to_conn`) with `MESSAGE-INTEGRITY` verification for seamless Wi-Fi <-> 5G
    ///    NAT roaming rebinding.
    /// 3. Fallback `str0m::Rtc::accepts` scan for initial candidate pairs.
    pub fn on_udp_packet(
        &self,
        buf: &[u8],
        src: SocketAddr,
        conn_tx: &mpsc::UnboundedSender<BedrockTransportConn>,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut transmits = Vec::new();
        let now = Instant::now();
        let dest = if self.local_udp_addr.ip().is_unspecified() {
            let local_ip = if src.ip().is_loopback() {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else if let Ok(probe) = std::net::UdpSocket::bind("0.0.0.0:0")
                && probe.connect(src).is_ok()
                && let Ok(la) = probe.local_addr()
            {
                la.ip()
            } else {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            };
            SocketAddr::new(local_ip, self.local_udp_addr.port())
        } else {
            self.local_udp_addr
        };
        let Ok(recv) = Receive::new(Protocol::Udp, src, dest, buf) else {
            return transmits;
        };
        let input = Input::Receive(now, recv);

        let mut guard = self.inner.lock();
        let mut routed_via_stun_ufrag = false;

        let target_id = if let Some(&id) = guard.addr_to_conn.get(&src)
            && guard.peers.contains_key(&id)
        {
            Some(id)
        } else if let Some(req) = parse_stun_binding_request(buf)
            && let Some(ref username) = req.username
            && let Some((local_ufrag, _remote_ufrag)) = username.split_once(':')
            && let Some(&id) = guard.ufrag_to_conn.get(local_ufrag)
        {
            // Authenticate the STUN packet against the peer's ICE password (or str0m's own
            // `accepts` check) so a spoofed USERNAME packet cannot hijack `peer_addr`.
            let verified = guard.peers.get(&id).is_some_and(|p| {
                p.rtc.accepts(&input)
                    || p.local_pwd
                        .as_deref()
                        .is_some_and(|pwd| verify_stun_message_integrity(buf, pwd))
            });
            if verified {
                routed_via_stun_ufrag = true;
                Some(id)
            } else {
                None
            }
        } else {
            guard
                .peers
                .iter()
                .find(|(_, p)| p.rtc.accepts(&input))
                .map(|(&id, _)| id)
        };

        if let Some(id) = target_id {
            let old_addr = guard.peers.get(&id).and_then(|p| p.peer_addr);
            if routed_via_stun_ufrag && old_addr != Some(src) {
                tracing::debug!(
                    conn_id = id,
                    old_addr = ?old_addr,
                    new_addr = %src,
                    "NetherNet peer NAT rebind via STUN USERNAME"
                );
            }
            guard.bind_peer_addr(id, src);
            let mut should_remove = false;
            if let Some(peer) = guard.peers.get_mut(&id) {
                peer.last_activity = now;
                if peer.rtc.handle_input(input).is_ok() {
                    peer.drain_outputs(conn_tx, &mut transmits);
                    peer.flush_outbound();
                    peer.drain_outputs(conn_tx, &mut transmits);
                }
                should_remove = peer.closed;
            }
            if should_remove {
                guard.remove_peer(id);
            }
        }
        transmits
    }

    /// Periodic 5ms tick: flush outbound `0xFE` Bedrock batches through SCTP `ReliableDataChannel`,
    /// reap unestablished peers after 8 seconds, and advance `str0m` ICE/DTLS/SCTP timers.
    pub fn poll_tick(
        &self,
        conn_tx: &mpsc::UnboundedSender<BedrockTransportConn>,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut transmits = Vec::new();
        let now = Instant::now();
        let mut guard = self.inner.lock();
        guard.reap_stale();
        let mut dead = Vec::new();

        for (&id, peer) in guard.peers.iter_mut() {
            peer.flush_outbound();
            let _ = peer.rtc.handle_input(Input::Timeout(now));
            peer.drain_outputs(conn_tx, &mut transmits);
            if peer.closed {
                dead.push(id);
            }
        }

        for id in dead {
            guard.remove_peer(id);
        }
        transmits
    }
}

fn extract_sdp_attr(sdp: &str, prefix: &str) -> Option<String> {
    sdp.lines()
        .find_map(|l| l.trim().strip_prefix(prefix))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Verify RFC 5389 STUN `MESSAGE-INTEGRITY` (attribute `0x0008`, HMAC-SHA1) against `ice_pwd`.
pub(crate) fn verify_stun_message_integrity(pkt: &[u8], ice_pwd: &str) -> bool {
    if pkt.len() < 20 {
        return false;
    }
    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if pkt.len() < 20 + msg_len {
        return false;
    }
    let end = 20 + msg_len;
    let mut pos = 20usize;
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let attr_len = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        let val_start = pos + 4;
        if val_start + attr_len > end {
            break;
        }
        if attr_type == 0x0008 && attr_len == 20 {
            // RFC 5389 §15.4: HMAC-SHA1 over STUN header (with length adjusted to include
            // up through the end of MESSAGE-INTEGRITY) + all attributes preceding MESSAGE-INTEGRITY.
            let adjusted_len = ((pos - 20) + 24) as u16;
            let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(ice_pwd.as_bytes()) else {
                return false;
            };
            mac.update(&pkt[0..2]);
            mac.update(&adjusted_len.to_be_bytes());
            mac.update(&pkt[4..pos]);
            let expected = mac.finalize().into_bytes();
            let actual = &pkt[val_start..val_start + 20];
            let mut diff = 0u8;
            for (a, b) in expected.iter().zip(actual.iter()) {
                diff |= a ^ b;
            }
            return diff == 0;
        }
        pos = val_start + ((attr_len + 3) & !3);
    }
    false
}

fn normalize_sdp_newlines(sdp: &str) -> String {
    let mut out = String::with_capacity(sdp.len() + 32);
    for line in sdp.lines() {
        let l = line.trim_end_matches('\r');
        if !l.is_empty() {
            out.push_str(l);
            out.push_str("\r\n");
        }
    }
    out
}

// ============================================================================
// Live WebRTC Test Client (Real str0m::Rtc peer over localhost UDP + HTTP signal)
// ============================================================================

/// Real `str0m` WebRTC client implementing NetherNet HTTP signaling + `"ReliableDataChannel"`
/// over real localhost UDP for end-to-end integration tests.
pub struct NetherNetTestClient {
    sock: UdpSocket,
    local_addr: SocketAddr,
    rtc: Rtc,
    channel_id: ChannelId,
    reassembler: NetherNetReassembler,
    inbox: Vec<Vec<u8>>,
}

impl NetherNetTestClient {
    /// Connect to `signaling_addr` via HTTP `POST /signal CONNECTREQUEST`, establish real
    /// ICE + DTLS + SCTP `"ReliableDataChannel"`, and return ready for Bedrock `0xFE` batches!
    pub async fn connect(signaling_addr: SocketAddr, connection_id: u64) -> Result<Self> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        ensure_crypto_provider();
        let sock = UdpSocket::bind("127.0.0.1:0").await?;
        let local_addr = sock.local_addr()?;

        let mut rtc = Rtc::new(Instant::now());
        rtc.add_local_candidate(Candidate::host(local_addr, Protocol::Udp)?);

        let mut changes = rtc.sdp_api();
        let channel_id = changes.add_channel("ReliableDataChannel".to_string());
        let (offer, pending) = changes
            .apply()
            .ok_or_else(|| anyhow!("str0m failed to produce SDP offer"))?;
        let offer_sdp = offer.to_sdp_string();

        // Send HTTP POST /signal CONNECTREQUEST <conn_id> <offer_sdp>
        let body = format!("CONNECTREQUEST {connection_id} {offer_sdp}");
        let req = format!(
            "POST /signal HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut http = TcpStream::connect(signaling_addr).await?;
        http.write_all(req.as_bytes()).await?;
        let mut resp_bytes = Vec::new();
        http.read_to_end(&mut resp_bytes).await?;
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        let resp_body = resp_str
            .split_once("\r\n\r\n")
            .map_or("", |(_, b)| b)
            .trim();
        let prefix = format!("CONNECTRESPONSE {connection_id} ");
        let answer_sdp = resp_body
            .strip_prefix(&prefix)
            .ok_or_else(|| anyhow!("unexpected CONNECTRESPONSE: {resp_body}"))?;

        let answer = SdpAnswer::from_sdp_string(&normalize_sdp_newlines(answer_sdp))
            .map_err(|e| anyhow!("invalid SDP answer: {e}"))?;
        rtc.sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| anyhow!("str0m accept_answer failed: {e}"))?;

        let mut client = Self {
            sock,
            local_addr,
            rtc,
            channel_id,
            reassembler: NetherNetReassembler::default(),
            inbox: Vec::new(),
        };

        // Drive ICE + DTLS + SCTP handshake until ReliableDataChannel opens!
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut opened = false;
        let mut buf = [0u8; 2048];
        while !opened {
            if tokio::time::Instant::now() >= deadline {
                bail!("timed out establishing NetherNet WebRTC DataChannel");
            }
            loop {
                match client.rtc.poll_output()? {
                    Output::Timeout(_) => break,
                    Output::Transmit(tx) => {
                        client.sock.send_to(&tx.contents, tx.destination).await?;
                    }
                    Output::Event(Event::ChannelOpen(cid, _)) => {
                        client.channel_id = cid;
                        opened = true;
                    }
                    Output::Event(Event::ChannelData(cd)) => {
                        if let Ok(Some(full)) = client.reassembler.push(&cd.data) {
                            client.inbox.push(full);
                        }
                    }
                    Output::Event(_) => {}
                }
            }
            if opened {
                break;
            }
            match tokio::time::timeout(Duration::from_millis(10), client.sock.recv_from(&mut buf))
                .await
            {
                Ok(Ok((n, src))) => {
                    if let Ok(recv) =
                        Receive::new(Protocol::Udp, src, client.local_addr, &buf[..n])
                    {
                        let _ = client.rtc.handle_input(Input::Receive(Instant::now(), recv));
                    }
                }
                _ => {
                    let _ = client.rtc.handle_input(Input::Timeout(Instant::now()));
                }
            }
        }
        Ok(client)
    }

    pub async fn send_bedrock(&mut self, payload: &[u8]) -> Result<()> {
        for seg in segment_nethernet_message(payload) {
            if let Some(mut ch) = self.rtc.channel(self.channel_id) {
                ch.write(true, &seg)?;
            }
        }
        self.flush_transmits().await?;
        Ok(())
    }

    pub async fn recv_bedrock(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        if !self.inbox.is_empty() {
            return Ok(self.inbox.remove(0));
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let mut buf = [0u8; 2048];
        loop {
            self.flush_transmits().await?;
            if !self.inbox.is_empty() {
                return Ok(self.inbox.remove(0));
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                bail!("timeout waiting for NetherNet WebRTC payload");
            }
            let step = rem.min(Duration::from_millis(10));
            match tokio::time::timeout(step, self.sock.recv_from(&mut buf)).await {
                Ok(Ok((n, src))) => {
                    if let Ok(recv) = Receive::new(Protocol::Udp, src, self.local_addr, &buf[..n]) {
                        let _ = self.rtc.handle_input(Input::Receive(Instant::now(), recv));
                    }
                }
                _ => {
                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                }
            }
        }
    }

    async fn flush_transmits(&mut self) -> Result<()> {
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(_) => break,
                Output::Transmit(tx) => {
                    self.sock.send_to(&tx.contents, tx.destination).await?;
                }
                Output::Event(Event::ChannelData(cd)) => {
                    if let Ok(Some(full)) = self.reassembler.push(&cd.data) {
                        self.inbox.push(full);
                    }
                }
                Output::Event(_) => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{GeyserConfig, TransportMode};
    use crate::nethernet::framing::{STUN_BINDING_REQUEST, STUN_BINDING_RESPONSE};
    use crate::nethernet::signaling::{spawn_nethernet_signaling, SignalingState};
    use crate::raknet::server::spawn_udp_transport;
    use std::sync::atomic::AtomicU32;
    use std::sync::Arc;
    use tokio::sync::watch;

    fn build_stun_binding_request(username: &str, ice_pwd: &str, tx_id: [u8; 12]) -> Vec<u8> {
        let mut attrs = Vec::new();
        // Attribute 0x0006: USERNAME
        let u_bytes = username.as_bytes();
        attrs.extend_from_slice(&0x0006u16.to_be_bytes());
        attrs.extend_from_slice(&(u_bytes.len() as u16).to_be_bytes());
        attrs.extend_from_slice(u_bytes);
        while attrs.len() % 4 != 0 {
            attrs.push(0);
        }
        // Attribute 0x0024: PRIORITY
        attrs.extend_from_slice(&0x0024u16.to_be_bytes());
        attrs.extend_from_slice(&4u16.to_be_bytes());
        attrs.extend_from_slice(&1853824767u32.to_be_bytes());
        // Attribute 0x802A: ICE-CONTROLLING
        attrs.extend_from_slice(&0x802Au16.to_be_bytes());
        attrs.extend_from_slice(&8u16.to_be_bytes());
        attrs.extend_from_slice(&0x0102030405060708u64.to_be_bytes());
        // Attribute 0x0025: USE-CANDIDATE
        attrs.extend_from_slice(&0x0025u16.to_be_bytes());
        attrs.extend_from_slice(&0u16.to_be_bytes());

        let mut pkt = Vec::with_capacity(20 + attrs.len() + 32);
        pkt.extend_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
        let len_with_mi = (attrs.len() + 24) as u16;
        pkt.extend_from_slice(&len_with_mi.to_be_bytes());
        pkt.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        pkt.extend_from_slice(&tx_id);
        pkt.extend_from_slice(&attrs);

        // Attribute 0x0008: MESSAGE-INTEGRITY (HMAC-SHA1)
        let mut mac = Hmac::<Sha1>::new_from_slice(ice_pwd.as_bytes()).unwrap();
        mac.update(&pkt);
        let tag = mac.finalize().into_bytes();
        pkt.extend_from_slice(&0x0008u16.to_be_bytes());
        pkt.extend_from_slice(&20u16.to_be_bytes());
        pkt.extend_from_slice(&tag);

        // Attribute 0x8028: FINGERPRINT
        let final_len = (pkt.len() - 20 + 8) as u16;
        pkt[2..4].copy_from_slice(&final_len.to_be_bytes());
        let crc = crc32fast::hash(&pkt) ^ 0x5354_554E;
        pkt.extend_from_slice(&0x8028u16.to_be_bytes());
        pkt.extend_from_slice(&4u16.to_be_bytes());
        pkt.extend_from_slice(&crc.to_be_bytes());
        pkt
    }

    #[test]
    fn stun_username_fallback_rebinds_peer_addr_on_nat_roam() {
        ensure_crypto_provider();
        let hub_addr: SocketAddr = "127.0.0.1:19132".parse().unwrap();
        let hub = NetherNetMediaHub::new(hub_addr, &["127.0.0.1".to_string()]);

        // Produce a valid client SDP offer using a second str0m Rtc instance.
        let mut client_rtc = Rtc::new(Instant::now());
        let wifi_addr: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let cellular_addr: SocketAddr = "127.0.0.1:52002".parse().unwrap();
        let attacker_addr: SocketAddr = "127.0.0.1:63003".parse().unwrap();
        client_rtc
            .add_local_candidate(Candidate::host(wifi_addr, Protocol::Udp).unwrap());
        let mut changes = client_rtc.sdp_api();
        changes.add_channel("ReliableDataChannel".to_string());
        let (offer, _pending) = changes.apply().expect("offer");
        let offer_sdp = offer.to_sdp_string();
        let remote_ufrag = extract_sdp_attr(&offer_sdp, "a=ice-ufrag:").expect("remote ufrag");

        let conn_id = 777u64;
        let answer_sdp = hub
            .accept_offer_with_identity(
                conn_id,
                &offer_sdp,
                Some(wifi_addr.ip()),
                Some(VerifiedTransportIdentity {
                    cpk_spki_b64: "test-cpk".to_string(),
                    xuid: "2535400000001111".to_string(),
                }),
            )
            .expect("accept offer");
        assert!(
            answer_sdp.contains("a=ice-lite"),
            "server SDP answer should advertise a=ice-lite"
        );

        let local_ufrag = extract_sdp_attr(&answer_sdp, "a=ice-ufrag:").expect("local ufrag");
        let local_pwd = extract_sdp_attr(&answer_sdp, "a=ice-pwd:").expect("local pwd");
        let username = format!("{local_ufrag}:{remote_ufrag}");
        let (conn_tx, _conn_rx) = mpsc::unbounded_channel();

        // 1. Initial STUN check from Wi-Fi address binds `peer_addr = Some(wifi_addr)`
        let stun_wifi = build_stun_binding_request(&username, &local_pwd, [1u8; 12]);
        let tx_wifi = hub.on_udp_packet(&stun_wifi, wifi_addr, &conn_tx);
        assert_eq!(hub.peer_addr_for(conn_id), Some(wifi_addr));
        assert!(
            tx_wifi
                .iter()
                .any(|(dst, pkt)| *dst == wifi_addr
                    && pkt.len() >= 20
                    && u16::from_be_bytes([pkt[0], pkt[1]]) == STUN_BINDING_RESPONSE),
            "expected STUN Binding Success Response to initial Wi-Fi addr"
        );

        // 2. Forged STUN packet with valid USERNAME but WRONG password MUST NOT hijack peer_addr
        let stun_forged = build_stun_binding_request(&username, "wrong-ice-password-0000", [2u8; 12]);
        let tx_forged = hub.on_udp_packet(&stun_forged, attacker_addr, &conn_tx);
        assert!(tx_forged.is_empty());
        assert_eq!(
            hub.peer_addr_for(conn_id),
            Some(wifi_addr),
            "forged STUN packet must not rebind peer_addr"
        );

        // 3. Roaming player sends authenticated STUN check from new cellular address -> rebinds immediately!
        let stun_5g = build_stun_binding_request(&username, &local_pwd, [3u8; 12]);
        let tx_5g = hub.on_udp_packet(&stun_5g, cellular_addr, &conn_tx);
        assert_eq!(
            hub.peer_addr_for(conn_id),
            Some(cellular_addr),
            "NAT roam STUN USERNAME packet must rebind peer_addr to new cellular SocketAddr"
        );
        assert!(
            tx_5g
                .iter()
                .any(|(dst, pkt)| *dst == cellular_addr
                    && pkt.len() >= 20
                    && u16::from_be_bytes([pkt[0], pkt[1]]) == STUN_BINDING_RESPONSE),
            "expected STUN Binding Success Response to roaming cellular addr"
        );
    }

    #[tokio::test]
    async fn ice_lite_nethernet_test_client_connects_and_exchanges_payloads() {
        let mut cfg = GeyserConfig::default();
        cfg.bind = "127.0.0.1:0".to_string();
        cfg.transport = TransportMode::NetherNet;
        cfg.signaling.advertise_addresses = vec!["127.0.0.1".to_string()];
        let cfg = Arc::new(cfg);

        let online = Arc::new(AtomicU32::new(0));
        let (conn_tx, mut conn_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let (udp_addr, media_hub, udp_task) = spawn_udp_transport(
            Arc::clone(&cfg),
            "127.0.0.1:0".parse().unwrap(),
            12345,
            Arc::clone(&online),
            conn_tx,
            shutdown_rx.clone(),
        )
        .await
        .expect("spawn udp");

        let sig_state = Arc::new(SignalingState::new(
            Arc::clone(&cfg),
            12345,
            udp_addr.port(),
            Arc::clone(&online),
            media_hub,
        ));
        let (sig_addr, sig_task) = spawn_nethernet_signaling(
            sig_state,
            "127.0.0.1:0".parse().unwrap(),
            shutdown_rx.clone(),
        )
        .await
        .expect("spawn signaling");

        let mut client = NetherNetTestClient::connect(sig_addr, 9001)
            .await
            .expect("NetherNetTestClient must establish ICE-lite + DTLS + SCTP DataChannel");
        let mut server_conn = tokio::time::timeout(Duration::from_secs(3), conn_rx.recv())
            .await
            .expect("server conn timeout")
            .expect("server conn closed");
        assert_eq!(server_conn.transport_name, "nethernet");

        // Bidirectional 0xFE payload exchange
        client
            .send_bedrock(b"\xFEhello-ice-lite")
            .await
            .expect("client send");
        let got = tokio::time::timeout(Duration::from_secs(2), server_conn.rx.recv())
            .await
            .expect("server recv timeout")
            .expect("server rx closed");
        assert_eq!(got, b"\xFEhello-ice-lite");

        server_conn
            .tx
            .send(b"\xFEpong-ice-lite".to_vec())
            .expect("server send");
        let reply = client
            .recv_bedrock(Duration::from_secs(2))
            .await
            .expect("client recv");
        assert_eq!(reply, b"\xFEpong-ice-lite");

        let _ = shutdown_tx.send(true);
        udp_task.abort();
        sig_task.abort();
    }
}
