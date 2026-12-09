//! Per-peer RakNet v11 connection reliability, fragmentation/reassembly, ACK/NACK,
//! and handshake state machine.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::auth::VerifiedTransportIdentity;
use crate::raknet::codec::{
    decode_ack_or_nack, decode_frame_set, encode_ack_or_nack, encode_connected_pong,
    encode_connection_request_accepted, try_encode_frame_set, Frame, FrameSet, Reliability,
    SplitInfo, ID_ACK, ID_CONNECTED_PING, ID_CONNECTION_REQUEST, ID_DISCONNECTION_NOTIFICATION,
    ID_NACK, ID_NEW_INCOMING_CONNECTION, MAX_FRAME_PAYLOAD_BYTES,
};

const MAX_IN_FLIGHT_SPLITS: usize = 32;
const MAX_SPLIT_PARTS: usize = 256;
const MAX_TOTAL_SPLIT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ORDERED_BUF: usize = 512;
const ORD_MASK: u32 = 0x00FF_FFFF;
const MAX_NACK_RETRANSMITS_PER_DATAGRAM: usize = 16;
const MAX_RETRANSMIT_RETRIES: u8 = 8;
const RELIABLE_WINDOW_SIZE: u32 = 4096;
const RETRANSMIT_RTO: Duration = Duration::from_millis(250);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

enum SplitOutcome {
    Complete(Vec<u8>),
    Buffered,
    Rejected,
}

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
                let mut retry_exhausted = false;
                'nack_outer: for r in ranges {
                    for seq in r.start..=r.end.min(r.start.saturating_add(64)) {
                        if retransmit_seen.len() >= MAX_NACK_RETRANSMITS_PER_DATAGRAM {
                            break 'nack_outer;
                        }
                        if !retransmit_seen.insert(seq) {
                            continue;
                        }
                        if let Some(sent) = self.sent_history.get_mut(&seq) {
                            if sent.retries >= MAX_RETRANSMIT_RETRIES {
                                retry_exhausted = true;
                                break 'nack_outer;
                            }
                            sent.retries += 1;
                            sent.sent_at = Instant::now();
                            replies.push(sent.wire.clone());
                        }
                    }
                }
                if retry_exhausted {
                    self.close_peer();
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
        let mut ack_datagram = true;

        for frame in fs.frames {
            if let Some(ri) = frame.reliable_index {
                let ri_masked = ri & ORD_MASK;
                let rel_diff = ri_masked.wrapping_sub(self.reliable_window_base) & ORD_MASK;
                if rel_diff >= 0x0080_0000 {
                    continue; // replayed reliable index below 24-bit sliding window
                }
                if !self.seen_reliable.insert(ri_masked) {
                    continue; // duplicate reliable frame
                }
                if rel_diff >= RELIABLE_WINDOW_SIZE {
                    let new_base = ri_masked.wrapping_sub(RELIABLE_WINDOW_SIZE / 2) & ORD_MASK;
                    self.reliable_window_base = new_base;
                    self.seen_reliable
                        .retain(|&idx| (idx.wrapping_sub(new_base) & ORD_MASK) < 0x0080_0000);
                }
            }
            let ord_idx = frame.ordered_index.filter(|_| frame.order_channel == 0);
            let payload = if let Some(sp) = frame.split {
                if !self.connected {
                    // Reject pre-auth split bombs before handshake completion without ACKing.
                    ack_datagram = false;
                    continue;
                }
                match self.reassemble_split(sp, frame.payload) {
                    SplitOutcome::Complete(full) => full,
                    SplitOutcome::Buffered => continue,
                    SplitOutcome::Rejected => {
                        ack_datagram = false;
                        self.close_peer();
                        break;
                    }
                }
            } else {
                frame.payload
            };
            if payload.is_empty() {
                if frame.reliable_index.is_some() {
                    ack_datagram = false;
                }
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
                } else if diff < 0x0080_0000 {
                    if self.ordered_buf.len() < MAX_ORDERED_BUF {
                        self.ordered_buf.entry(ord).or_insert(payload);
                    } else {
                        // Ordered-buffer overflow: do NOT ACK a dropped reliable frame; close peer
                        // so the client reconnects cleanly instead of stalling forever on an index gap.
                        ack_datagram = false;
                        self.close_peer();
                        break;
                    }
                }
            } else {
                self.deliver_payload(payload, &mut replies, &mut new_conn);
            }
        }

        if ack_datagram && !self.closed {
            self.pending_acks.push(fs.sequence_number);
        }

        // Flush ACKs promptly so the client does not stall its send window.
        if !self.pending_acks.is_empty() {
            let acks = std::mem::take(&mut self.pending_acks);
            replies.push(encode_ack_or_nack(ID_ACK, acks));
        }

        (replies, new_conn)
    }

    fn close_peer(&mut self) {
        self.closed = true;
        self.game_tx = None;
        self.outbound_rx = None;
        self.sent_history.clear();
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
                self.close_peer();
            }
            0xFE => {
                if let Some(tx) = &self.game_tx
                    && tx.send(payload).is_err()
                {
                    self.close_peer();
                }
            }
            _ => {}
        }
    }

    /// Wrap an outbound payload into one or more ReliableOrdered FrameSet datagrams (splitting at MTU).
    pub fn queue_reliable(&mut self, payload: Vec<u8>) -> Vec<Vec<u8>> {
        let max_chunk = usize::from(self.mtu)
            .saturating_sub(64)
            .clamp(256, MAX_FRAME_PAYLOAD_BYTES);
        let ordered_idx = self.next_ordered;
        self.next_ordered = self.next_ordered.wrapping_add(1) & 0x00FF_FFFF;

        let mut datagrams = Vec::new();
        if payload.len() <= max_chunk {
            let rel_idx = self.next_reliable;
            self.next_reliable = self.next_reliable.wrapping_add(1) & 0x00FF_FFFF;
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
            let Ok(wire) = try_encode_frame_set(&FrameSet {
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
            }) else {
                return datagrams;
            };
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
                let Ok(wire) = try_encode_frame_set(&FrameSet {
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
                }) else {
                    break;
                };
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

    /// Wrap an outbound payload into Unreliable FrameSet datagram(s) without storing them
    /// in `sent_history` (immune to `ID_NACK` replay amplification), splitting if over wire cap.
    pub fn queue_unreliable(&mut self, payload: Vec<u8>) -> Vec<Vec<u8>> {
        let max_chunk = usize::from(self.mtu)
            .saturating_sub(64)
            .clamp(256, MAX_FRAME_PAYLOAD_BYTES);
        if payload.len() <= max_chunk {
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
            match try_encode_frame_set(&FrameSet {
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
            }) {
                Ok(wire) => vec![wire],
                Err(_) => Vec::new(),
            }
        } else {
            let split_id = self.next_split_id;
            self.next_split_id = self.next_split_id.wrapping_add(1);
            let chunks: Vec<&[u8]> = payload.chunks(max_chunk).collect();
            let total = chunks.len() as u32;
            let mut out = Vec::with_capacity(chunks.len());
            for (idx, chunk) in chunks.into_iter().enumerate() {
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
                if let Ok(wire) = try_encode_frame_set(&FrameSet {
                    sequence_number: seq,
                    frames: vec![Frame {
                        reliability: Reliability::Unreliable,
                        reliable_index: None,
                        sequenced_index: None,
                        ordered_index: None,
                        order_channel: 0,
                        split: Some(SplitInfo {
                            count: total,
                            id: split_id,
                            index: idx as u32,
                        }),
                        payload: chunk.to_vec(),
                    }],
                }) {
                    out.push(wire);
                }
            }
            out
        }
    }

    /// Periodic tick: drain outbound game packets from the session task and retransmit stale datagrams.
    pub fn poll_tick(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut outbound_payloads = Vec::new();
        let mut outbound_disconnected = false;
        if let Some(rx) = self.outbound_rx.as_mut() {
            loop {
                match rx.try_recv() {
                    Ok(p) => outbound_payloads.push(p),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        outbound_disconnected = true;
                        break;
                    }
                }
            }
        }
        for p in outbound_payloads {
            out.extend(self.queue_reliable(p));
        }
        if outbound_disconnected {
            self.close_peer();
            return out;
        }

        // Retransmit unacked reliable datagrams older than RTO; close peer on retry exhaustion
        // instead of silently dropping reliable history and leaving an ordered-delivery gap.
        let now = Instant::now();
        let mut retry_exhausted = false;
        for sent in self.sent_history.values_mut() {
            if now.duration_since(sent.sent_at) >= RETRANSMIT_RTO {
                if sent.retries >= MAX_RETRANSMIT_RETRIES {
                    retry_exhausted = true;
                    break;
                } else {
                    sent.retries += 1;
                    sent.sent_at = now;
                    out.push(sent.wire.clone());
                }
            }
        }
        if retry_exhausted {
            self.close_peer();
            return out;
        }

        // Prune stale incomplete split buckets (>10s old); if a reliable split expired after
        // earlier parts were ACKed, close the peer so it reconnects cleanly without a permanent gap.
        let mut stale_bytes = 0usize;
        let mut pruned_any = false;
        self.splits.retain(|_, b| {
            let keep = now.duration_since(b.created) < Duration::from_secs(10);
            if !keep {
                pruned_any = true;
                stale_bytes = stale_bytes.saturating_add(
                    b.parts.iter().map(|p| p.as_ref().map_or(0, Vec::len)).sum::<usize>(),
                );
            }
            keep
        });
        self.split_bytes_in_flight = self.split_bytes_in_flight.saturating_sub(stale_bytes);
        if pruned_any {
            self.close_peer();
        }

        out
    }

    fn reassemble_split(&mut self, sp: SplitInfo, data: Vec<u8>) -> SplitOutcome {
        let total = sp.count as usize;
        let index = sp.index as usize;
        if total == 0 || total > MAX_SPLIT_PARTS || index >= total {
            return SplitOutcome::Rejected;
        }
        if !self.splits.contains_key(&sp.id) && self.splits.len() >= MAX_IN_FLIGHT_SPLITS {
            return SplitOutcome::Rejected;
        }
        if self.split_bytes_in_flight.saturating_add(data.len()) > MAX_TOTAL_SPLIT_BYTES {
            return SplitOutcome::Rejected;
        }
        let bucket = self.splits.entry(sp.id).or_insert_with(|| SplitBucket {
            total,
            parts: vec![None; total],
            received: 0,
            created: Instant::now(),
        });
        if bucket.total != total {
            return SplitOutcome::Rejected;
        }
        if bucket.parts[index].is_none() {
            self.split_bytes_in_flight = self.split_bytes_in_flight.saturating_add(data.len());
            bucket.parts[index] = Some(data);
            bucket.received += 1;
        }
        if bucket.received == bucket.total {
            let Some(done) = self.splits.remove(&sp.id) else {
                return SplitOutcome::Rejected;
            };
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
            return SplitOutcome::Complete(full);
        }
        SplitOutcome::Buffered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raknet::codec::{encode_frame_set, ID_CONNECTION_REQUEST_ACCEPTED};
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

    #[test]
    fn ordered_overflow_does_not_ack_and_closes_peer() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40002);
        let mut peer = RakNetPeer::new(addr, 1200);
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
        let (_r, conn) = peer.on_datagram(&nic);
        let _conn = conn.expect("established");

        // Skip ordered_index=1 so indices 2..=513 fill MAX_ORDERED_BUF (512).
        for i in 0..MAX_ORDERED_BUF as u32 {
            let fs = encode_frame_set(&FrameSet {
                sequence_number: 1 + i,
                frames: vec![Frame {
                    reliability: Reliability::ReliableOrdered,
                    reliable_index: Some(1 + i),
                    sequenced_index: None,
                    ordered_index: Some(2 + i),
                    order_channel: 0,
                    split: None,
                    payload: vec![0xFE, 1],
                }],
            });
            let (replies, _) = peer.on_datagram(&fs);
            assert!(
                replies.iter().any(|r| r.first() == Some(&ID_ACK)),
                "buffered datagram {i} should be ACKed"
            );
            assert!(!peer.closed);
        }

        // One more out-of-order frame overflows MAX_ORDERED_BUF -> MUST NOT ACK and MUST close peer!
        let overflow_seq = 1 + MAX_ORDERED_BUF as u32;
        let overflow = encode_frame_set(&FrameSet {
            sequence_number: overflow_seq,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(overflow_seq),
                sequenced_index: None,
                ordered_index: Some(2 + MAX_ORDERED_BUF as u32),
                order_channel: 0,
                split: None,
                payload: vec![0xFE, 2],
            }],
        });
        let (replies, _) = peer.on_datagram(&overflow);
        assert!(
            !replies.iter().any(|r| r.first() == Some(&ID_ACK)),
            "dropped overflow datagram must NOT be ACKed"
        );
        assert!(peer.closed, "overflow must close peer instead of zombifying");
    }

    #[test]
    fn nack_exhaustion_and_session_disconnect_close_peer() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40003);
        let mut peer = RakNetPeer::new(addr, 1200);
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
        let (_r, conn) = peer.on_datagram(&nic);
        let conn = conn.expect("established");

        // Enqueue one reliable outbound batch and flush into sent_history.
        conn.tx.send(vec![0xFE, 0x11, 0x22]).unwrap();
        let out = peer.poll_tick();
        let sent_seq = decode_frame_set(&out[0]).unwrap().sequence_number;
        assert!(peer.sent_history.contains_key(&sent_seq));

        // Repeated NACKs consume retry budget and close the peer on exhaustion (P1-9).
        let nack = encode_ack_or_nack(ID_NACK, vec![sent_seq]);
        for _ in 0..MAX_RETRANSMIT_RETRIES {
            let (replays, _) = peer.on_datagram(&nack);
            assert_eq!(replays.len(), 1);
            assert!(!peer.closed);
        }
        let (after, _) = peer.on_datagram(&nack);
        assert!(after.is_empty());
        assert!(peer.closed, "NACK retry exhaustion must close peer");

        // Separate peer: dropping BedrockTransportConn closes peer on next poll_tick (P1-10).
        let mut peer2 = RakNetPeer::new(addr, 1200);
        let (_r, conn2) = peer2.on_datagram(&nic);
        drop(conn2.expect("established"));
        let _ = peer2.poll_tick();
        assert!(peer2.closed, "outbound channel disconnect must close peer");
    }

    #[test]
    fn reliable_index_wraps_across_24bit_boundary_and_oversize_frame_errors() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40004);
        let mut peer = RakNetPeer::new(addr, 1200);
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
        let (_r, conn) = peer.on_datagram(&nic);
        let mut conn = conn.expect("established");

        // Position reliable window right before the 24-bit wrap boundary (0xFF_FFFE).
        peer.reliable_window_base = 0x00FF_FFFE;
        peer.seen_reliable.clear();
        peer.next_ordered_recv = 1;

        for (step, rel_idx) in [0x00FF_FFFEu32, 0x00FF_FFFF, 0, 1].into_iter().enumerate() {
            let fs = encode_frame_set(&FrameSet {
                sequence_number: 10 + step as u32,
                frames: vec![Frame {
                    reliability: Reliability::ReliableOrdered,
                    reliable_index: Some(rel_idx),
                    sequenced_index: None,
                    ordered_index: Some(1 + step as u32),
                    order_channel: 0,
                    split: None,
                    payload: vec![0xFE, step as u8],
                }],
            });
            peer.on_datagram(&fs);
            assert_eq!(conn.rx.try_recv().unwrap(), vec![0xFE, step as u8]);
        }
        // Advance across RELIABLE_WINDOW_SIZE so base wraps cleanly from 0x00FF_FFFE past 0 -> 2048.
        let far_rel = RELIABLE_WINDOW_SIZE;
        let far_fs = encode_frame_set(&FrameSet {
            sequence_number: 20,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(far_rel),
                sequenced_index: None,
                ordered_index: Some(5),
                order_channel: 0,
                split: None,
                payload: vec![0xFE, 0x99],
            }],
        });
        peer.on_datagram(&far_fs);
        assert_eq!(conn.rx.try_recv().unwrap(), vec![0xFE, 0x99]);
        assert_eq!(peer.reliable_window_base, RELIABLE_WINDOW_SIZE / 2);
        assert!(!peer.seen_reliable.contains(&0x00FF_FFFE));
        assert!(peer.seen_reliable.contains(&far_rel));

        // Oversize frame (> 8191 bytes) must be rejected by try_encode_frame_set (P2-10).
        let oversize = try_encode_frame_set(&FrameSet {
            sequence_number: 1,
            frames: vec![Frame {
                reliability: Reliability::Unreliable,
                reliable_index: None,
                sequenced_index: None,
                ordered_index: None,
                order_channel: 0,
                split: None,
                payload: vec![0u8; MAX_FRAME_PAYLOAD_BYTES + 1],
            }],
        });
        assert!(oversize.is_err());
    }
}
