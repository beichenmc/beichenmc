//! Per-peer RakNet v11 connection reliability, fragmentation/reassembly, ACK/NACK,
//! and handshake state machine.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::auth::VerifiedTransportIdentity;
use crate::raknet::codec::{
    decode_ack_or_nack, decode_frame_set, encode_ack_or_nack, encode_connected_pong,
    encode_connection_request_accepted, encode_frame_set, Frame, FrameSet, Reliability, SplitInfo,
    ID_ACK, ID_CONNECTED_PING, ID_CONNECTION_REQUEST, ID_DISCONNECTION_NOTIFICATION, ID_NACK,
    ID_NEW_INCOMING_CONNECTION,
};

const MAX_IN_FLIGHT_SPLITS: usize = 32;
const MAX_SPLIT_PARTS: usize = 256;
const MAX_TOTAL_SPLIT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ORDERED_BUF: usize = 512;
const ORD_MASK: u32 = 0x00FF_FFFF;
const MAX_NACK_RETRANSMITS_PER_DATAGRAM: usize = 16;
const RELIABLE_WINDOW_SIZE: u32 = 4096;
const RETRANSMIT_RTO: Duration = Duration::from_millis(250);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Bidirectional message handle handed to `BedrockSession` by any transport (RakNet or NetherNet).
pub struct BedrockTransportConn {
    pub peer: SocketAddr,
    pub transport_name: &'static str,
    pub rx: mpsc::UnboundedReceiver<Vec<u8>>,
    pub tx: mpsc::UnboundedSender<Vec<u8>>,
    /// Pre-verified NetherNet SDP `a=identity:` transport identity, when present.
    pub transport_identity: Option<VerifiedTransportIdentity>,
}

impl BedrockTransportConn {
    /// Returns `true` when the underlying transport already encrypts frames via DTLS
    /// (NetherNet WebRTC), in which case Bedrock's `0xFE` AES-256-CTR layer is bypassed.
    #[inline]
    pub fn is_dtls_encrypted(&self) -> bool {
        self.transport_name.eq_ignore_ascii_case("nethernet")
    }
}

struct SplitBucket {
    total: usize,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    created: Instant,
}

struct SentDatagram {
    wire: Vec<u8>,
    sent_at: Instant,
    retries: u8,
}

/// Active RakNet peer session tracked by [`crate::raknet::server::RakNetServer`].
pub struct RakNetPeer {
    pub addr: SocketAddr,
    pub mtu: u16,
    pub connected: bool,
    pub closed: bool,
    pub last_activity: Instant,
    next_seq: u32,
    next_reliable: u32,
    next_ordered: u32,
    next_split_id: u16,
    pending_acks: Vec<u32>,
    reliable_window_base: u32,
    seen_reliable: HashSet<u32>,
    next_ordered_recv: u32,
    ordered_buf: BTreeMap<u32, Vec<u8>>,
    splits: HashMap<u16, SplitBucket>,
    split_bytes_in_flight: usize,
    sent_history: BTreeMap<u32, SentDatagram>,
    /// Delivers inbound `0xFE` game batches to the Bedrock session task.
    game_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    /// Receives outbound `0xFE` game batches from the Bedrock session task.
    pub outbound_rx: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
}

impl RakNetPeer {
    pub fn new(addr: SocketAddr, mtu: u16) -> Self {
        Self {
            addr,
            mtu: mtu.clamp(400, 1492),
            connected: false,
            closed: false,
            last_activity: Instant::now(),
            next_seq: 0,
            next_reliable: 0,
            next_ordered: 0,
            next_split_id: 0,
            pending_acks: Vec::new(),
            reliable_window_base: 0,
            seen_reliable: HashSet::new(),
            next_ordered_recv: 0,
            ordered_buf: BTreeMap::new(),
            splits: HashMap::new(),
            split_bytes_in_flight: 0,
            sent_history: BTreeMap::new(),
            game_tx: None,
            outbound_rx: None,
        }
    }

    pub fn is_timed_out(&self) -> bool {
        self.closed || self.last_activity.elapsed() >= IDLE_TIMEOUT
    }

    /// Process one incoming connected RakNet UDP datagram; returns raw UDP packets to send back
    /// and optionally yields a newly established [`BedrockTransportConn`] once the client sends
    /// `NewIncomingConnection`.
    pub fn on_datagram(
        &mut self,
        buf: &[u8],
    ) -> (Vec<Vec<u8>>, Option<BedrockTransportConn>) {
        self.last_activity = Instant::now();
        let mut replies = Vec::new();
        let mut new_conn = None;

        if buf.is_empty() {
            return (replies, None);
        }
        let header = buf[0];
        if header == ID_ACK {
            if let Ok(ranges) = decode_ack_or_nack(buf) {
                for r in ranges {
                    for seq in r.start..=r.end.min(r.start.saturating_add(4096)) {
                        self.sent_history.remove(&seq);
                    }
                }
            }
            return (replies, None);
        }
        if header == ID_NACK {
            if let Ok(ranges) = decode_ack_or_nack(buf) {
                let mut retransmit_seen = HashSet::new();
                'nack_outer: for r in ranges {
                    for seq in r.start..=r.end.min(r.start.saturating_add(64)) {
                        if retransmit_seen.len() >= MAX_NACK_RETRANSMITS_PER_DATAGRAM {
                            break 'nack_outer;
                        }
                        if !retransmit_seen.insert(seq) {
                            continue;
                        }
                        if let Some(sent) = self.sent_history.get_mut(&seq) {
                            sent.sent_at = Instant::now();
                            replies.push(sent.wire.clone());
                        }
                    }
                }
            }
            return (replies, None);
        }
        if (header & 0x80) == 0 {
            return (replies, None);
        }

        let Ok(fs) = decode_frame_set(buf) else {
            return (replies, None);
        };
        self.pending_acks.push(fs.sequence_number);

        for frame in fs.frames {
            if let Some(ri) = frame.reliable_index {
                if ri < self.reliable_window_base {
                    continue; // replayed reliable index below sliding window
                }
                if !self.seen_reliable.insert(ri) {
                    continue; // duplicate reliable frame
                }
                if ri >= self.reliable_window_base.saturating_add(RELIABLE_WINDOW_SIZE) {
                    let new_base = ri.saturating_sub(RELIABLE_WINDOW_SIZE / 2);
                    self.reliable_window_base = new_base;
                    self.seen_reliable.retain(|&idx| idx >= new_base);
                }
            }
            let ord_idx = frame.ordered_index.filter(|_| frame.order_channel == 0);
            let payload = if let Some(sp) = frame.split {
                if !self.connected {
                    // Reject pre-auth split bombs before handshake completion.
                    continue;
                }
                match self.reassemble_split(sp, frame.payload) {
                    Some(full) => full,
                    None => continue,
                }
            } else {
                frame.payload
            };
            if payload.is_empty() {
                continue;
            }
            if let Some(ord) = ord_idx {
                let diff = ord.wrapping_sub(self.next_ordered_recv) & ORD_MASK;
                if diff == 0 {
                    self.deliver_payload(payload, &mut replies, &mut new_conn);
                    self.next_ordered_recv = self.next_ordered_recv.wrapping_add(1) & ORD_MASK;
                    while let Some(queued) = self.ordered_buf.remove(&self.next_ordered_recv) {
                        self.deliver_payload(queued, &mut replies, &mut new_conn);
                        self.next_ordered_recv = self.next_ordered_recv.wrapping_add(1) & ORD_MASK;
                    }
                } else if diff < 0x0080_0000 && self.ordered_buf.len() < MAX_ORDERED_BUF {
                    self.ordered_buf.entry(ord).or_insert(payload);
                }
            } else {
                self.deliver_payload(payload, &mut replies, &mut new_conn);
            }
        }

        // Flush ACKs promptly so the client does not stall its send window.
        if !self.pending_acks.is_empty() {
            let acks = std::mem::take(&mut self.pending_acks);
            replies.push(encode_ack_or_nack(ID_ACK, acks));
        }

        (replies, new_conn)
    }

    fn deliver_payload(
        &mut self,
        payload: Vec<u8>,
        replies: &mut Vec<Vec<u8>>,
        new_conn: &mut Option<BedrockTransportConn>,
    ) {
        if payload.is_empty() {
            return;
        }
        match payload[0] {
            ID_CONNECTION_REQUEST => {
                if self.connected {
                    return;
                }
                let req_time = if payload.len() >= 17 {
                    i64::from_be_bytes(payload[9..17].try_into().unwrap_or([0; 8]))
                } else {
                    0
                };
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64);
                let accepted = encode_connection_request_accepted(self.addr, req_time, now_ms);
                // Send ConnectionRequestAccepted Unreliable so it is NEVER cached in
                // `sent_history` and cannot be replayed via forged `ID_NACK` amplification.
                replies.extend(self.queue_unreliable(accepted));
            }
            ID_NEW_INCOMING_CONNECTION => {
                if !self.connected {
                    self.connected = true;
                    let (in_tx, in_rx) = mpsc::unbounded_channel();
                    let (out_tx, out_rx) = mpsc::unbounded_channel();
                    self.game_tx = Some(in_tx);
                    self.outbound_rx = Some(out_rx);
                    *new_conn = Some(BedrockTransportConn {
                        peer: self.addr,
                        transport_name: "raknet",
                        rx: in_rx,
                        tx: out_tx,
                        transport_identity: None,
                    });
                }
            }
            ID_CONNECTED_PING => {
                let ping_time = if payload.len() >= 9 {
                    i64::from_be_bytes(payload[1..9].try_into().unwrap_or([0; 8]))
                } else {
                    0
                };
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64);
                let pong = encode_connected_pong(ping_time, now_ms);
                replies.extend(self.queue_unreliable(pong));
            }
            ID_DISCONNECTION_NOTIFICATION => {
                self.closed = true;
                self.game_tx = None;
            }
            0xFE => {
                if let Some(tx) = &self.game_tx {
                    let _ = tx.send(payload);
                }
            }
            _ => {}
        }
    }

    /// Wrap an outbound payload into one or more ReliableOrdered FrameSet datagrams (splitting at MTU).
    pub fn queue_reliable(&mut self, payload: Vec<u8>) -> Vec<Vec<u8>> {
        let max_chunk = usize::from(self.mtu).saturating_sub(64).max(256);
        let ordered_idx = self.next_ordered;
        self.next_ordered = self.next_ordered.wrapping_add(1) & 0x00FF_FFFF;

        let mut datagrams = Vec::new();
        if payload.len() <= max_chunk {
            let rel_idx = self.next_reliable;
            self.next_reliable = self.next_reliable.wrapping_add(1) & 0x00FF_FFFF;
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
            let wire = encode_frame_set(&FrameSet {
                sequence_number: seq,
                frames: vec![Frame {
                    reliability: Reliability::ReliableOrdered,
                    reliable_index: Some(rel_idx),
                    sequenced_index: None,
                    ordered_index: Some(ordered_idx),
                    order_channel: 0,
                    split: None,
                    payload,
                }],
            });
            self.sent_history.insert(
                seq,
                SentDatagram {
                    wire: wire.clone(),
                    sent_at: Instant::now(),
                    retries: 0,
                },
            );
            datagrams.push(wire);
        } else {
            let split_id = self.next_split_id;
            self.next_split_id = self.next_split_id.wrapping_add(1);
            let chunks: Vec<&[u8]> = payload.chunks(max_chunk).collect();
            let total = chunks.len() as u32;
            for (idx, chunk) in chunks.into_iter().enumerate() {
                let rel_idx = self.next_reliable;
                self.next_reliable = self.next_reliable.wrapping_add(1) & 0x00FF_FFFF;
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
                let wire = encode_frame_set(&FrameSet {
                    sequence_number: seq,
                    frames: vec![Frame {
                        reliability: Reliability::ReliableOrdered,
                        reliable_index: Some(rel_idx),
                        sequenced_index: None,
                        ordered_index: Some(ordered_idx),
                        order_channel: 0,
                        split: Some(SplitInfo {
                            count: total,
                            id: split_id,
                            index: idx as u32,
                        }),
                        payload: chunk.to_vec(),
                    }],
                });
                self.sent_history.insert(
                    seq,
                    SentDatagram {
                        wire: wire.clone(),
                        sent_at: Instant::now(),
                        retries: 0,
                    },
                );
                datagrams.push(wire);
            }
        }
        datagrams
    }

    /// Wrap an outbound payload into an Unreliable FrameSet datagram without storing it
    /// in `sent_history` (immune to `ID_NACK` replay amplification).
    pub fn queue_unreliable(&mut self, payload: Vec<u8>) -> Vec<Vec<u8>> {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
        vec![encode_frame_set(&FrameSet {
            sequence_number: seq,
            frames: vec![Frame {
                reliability: Reliability::Unreliable,
                reliable_index: None,
                sequenced_index: None,
                ordered_index: None,
                order_channel: 0,
                split: None,
                payload,
            }],
        })]
    }

    /// Periodic tick: drain outbound game packets from the session task and retransmit stale datagrams.
    pub fn poll_tick(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut outbound_payloads = Vec::new();
        if let Some(rx) = self.outbound_rx.as_mut() {
            while let Ok(p) = rx.try_recv() {
                outbound_payloads.push(p);
            }
        }
        for p in outbound_payloads {
            out.extend(self.queue_reliable(p));
        }

        // Retransmit unacked reliable datagrams older than RTO.
        let now = Instant::now();
        let mut expired = Vec::new();
        for (&seq, sent) in &mut self.sent_history {
            if now.duration_since(sent.sent_at) >= RETRANSMIT_RTO {
                if sent.retries >= 8 {
                    expired.push(seq);
                } else {
                    sent.retries += 1;
                    sent.sent_at = now;
                    out.push(sent.wire.clone());
                }
            }
        }
        for seq in expired {
            self.sent_history.remove(&seq);
        }

        // Prune stale incomplete split buckets (>10s old) and update byte accounting.
        let mut stale_bytes = 0usize;
        self.splits.retain(|_, b| {
            let keep = now.duration_since(b.created) < Duration::from_secs(10);
            if !keep {
                stale_bytes = stale_bytes.saturating_add(
                    b.parts.iter().map(|p| p.as_ref().map_or(0, Vec::len)).sum::<usize>(),
                );
            }
            keep
        });
        self.split_bytes_in_flight = self.split_bytes_in_flight.saturating_sub(stale_bytes);

        out
    }

    fn reassemble_split(&mut self, sp: SplitInfo, data: Vec<u8>) -> Option<Vec<u8>> {
        let total = sp.count as usize;
        let index = sp.index as usize;
        if total == 0 || total > MAX_SPLIT_PARTS || index >= total {
            return None;
        }
        if !self.splits.contains_key(&sp.id) && self.splits.len() >= MAX_IN_FLIGHT_SPLITS {
            return None;
        }
        if self.split_bytes_in_flight.saturating_add(data.len()) > MAX_TOTAL_SPLIT_BYTES {
            return None;
        }
        let bucket = self.splits.entry(sp.id).or_insert_with(|| SplitBucket {
            total,
            parts: vec![None; total],
            received: 0,
            created: Instant::now(),
        });
        if bucket.total != total {
            return None;
        }
        if bucket.parts[index].is_none() {
            self.split_bytes_in_flight = self.split_bytes_in_flight.saturating_add(data.len());
            bucket.parts[index] = Some(data);
            bucket.received += 1;
        }
        if bucket.received == bucket.total {
            let done = self.splits.remove(&sp.id)?;
            let total_len: usize = done
                .parts
                .iter()
                .map(|p| p.as_ref().map_or(0, Vec::len))
                .sum();
            self.split_bytes_in_flight = self.split_bytes_in_flight.saturating_sub(total_len);
            let mut full = Vec::with_capacity(total_len);
            for part in done.parts.into_iter().flatten() {
                full.extend_from_slice(&part);
            }
            return Some(full);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raknet::codec::ID_CONNECTION_REQUEST_ACCEPTED;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn reorders_out_of_order_reliable_ordered_until_split_completes() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000);
        let mut peer = RakNetPeer::new(addr, 1200);

        // Complete handshake (NewIncomingConnection on ordered_index=0).
        let nic = encode_frame_set(&FrameSet {
            sequence_number: 0,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(0),
                sequenced_index: None,
                ordered_index: Some(0),
                order_channel: 0,
                split: None,
                payload: vec![ID_NEW_INCOMING_CONNECTION],
            }],
        });
        let (_replies, conn) = peer.on_datagram(&nic);
        let mut conn = conn.expect("expected BedrockTransportConn");

        // Send part 0 of split 0xFE batch (ordered_index=1).
        let part0 = encode_frame_set(&FrameSet {
            sequence_number: 1,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(1),
                sequenced_index: None,
                ordered_index: Some(1),
                order_channel: 0,
                split: Some(SplitInfo {
                    count: 2,
                    id: 9,
                    index: 0,
                }),
                payload: vec![0xFE, 0x01, 0x02],
            }],
        });
        peer.on_datagram(&part0);
        assert!(conn.rx.try_recv().is_err());

        // Small 0xFE batch (ordered_index=2) arrives BEFORE part 1 of ordered_index=1 -> MUST wait!
        let small = encode_frame_set(&FrameSet {
            sequence_number: 2,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(2),
                sequenced_index: None,
                ordered_index: Some(2),
                order_channel: 0,
                split: None,
                payload: vec![0xFE, 0xAA, 0xBB],
            }],
        });
        peer.on_datagram(&small);
        assert!(
            conn.rx.try_recv().is_err(),
            "ordered_index=2 must not overtake incomplete split ordered_index=1"
        );

        // Now part 1 of split ordered_index=1 arrives -> BOTH deliver in strict order (1 then 2)!
        let part1 = encode_frame_set(&FrameSet {
            sequence_number: 3,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(3),
                sequenced_index: None,
                ordered_index: Some(1),
                order_channel: 0,
                split: Some(SplitInfo {
                    count: 2,
                    id: 9,
                    index: 1,
                }),
                payload: vec![0x03, 0x04],
            }],
        });
        peer.on_datagram(&part1);
        assert_eq!(conn.rx.try_recv().unwrap(), vec![0xFE, 0x01, 0x02, 0x03, 0x04]);
        assert_eq!(conn.rx.try_recv().unwrap(), vec![0xFE, 0xAA, 0xBB]);
        assert!(conn.rx.try_recv().is_err());
    }

    #[test]
    fn connection_request_accepted_is_unreliable_and_immune_to_nack_replay() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40001);
        let mut peer = RakNetPeer::new(addr, 1200);

        // Client sends ConnectionRequest (0x09)
        let mut cr_payload = Vec::with_capacity(18);
        cr_payload.push(ID_CONNECTION_REQUEST);
        cr_payload.extend_from_slice(&0x1122_3344_5566_7788u64.to_be_bytes());
        cr_payload.extend_from_slice(&12345i64.to_be_bytes());
        cr_payload.push(0);
        let cr_wire = encode_frame_set(&FrameSet {
            sequence_number: 0,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(0),
                sequenced_index: None,
                ordered_index: Some(0),
                order_channel: 0,
                split: None,
                payload: cr_payload,
            }],
        });

        let (replies, new_conn) = peer.on_datagram(&cr_wire);
        assert!(new_conn.is_none());

        // Locate the FrameSet carrying ConnectionRequestAccepted
        let accepted_fs = replies
            .iter()
            .filter_map(|pkt| decode_frame_set(pkt).ok())
            .find(|fs| {
                fs.frames.iter().any(|f| {
                    f.payload.first().copied() == Some(ID_CONNECTION_REQUEST_ACCEPTED)
                })
            })
            .expect("ConnectionRequestAccepted FrameSet must be emitted");

        assert_eq!(accepted_fs.frames.len(), 1);
        assert_eq!(
            accepted_fs.frames[0].reliability,
            Reliability::Unreliable,
            "ConnectionRequestAccepted must be sent Unreliable"
        );
        assert!(
            peer.sent_history.is_empty(),
            "ConnectionRequestAccepted must NOT be stored in sent_history"
        );

        // Flooding ID_NACK for that sequence number must produce ZERO replayed datagrams!
        let nack = encode_ack_or_nack(ID_NACK, vec![accepted_fs.sequence_number]);
        let (nack_replies, _) = peer.on_datagram(&nack);
        assert!(
            nack_replies.is_empty(),
            "ID_NACK for ConnectionRequestAccepted sequence number must return 0 replays"
        );
    }
}
