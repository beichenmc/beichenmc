//! Lightweight async RakNet v11 client for integration testing against `beichen-geyser`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use tokio::net::UdpSocket;

use crate::raknet::codec::{
    decode_frame_set, encode_ack_or_nack, try_encode_frame_set, write_raknet_addr, Frame, FrameSet,
    Reliability, SplitInfo, ID_ACK, ID_CONNECTION_REQUEST, ID_CONNECTION_REQUEST_ACCEPTED,
    ID_DISCONNECTION_NOTIFICATION, ID_NEW_INCOMING_CONNECTION, ID_OPEN_CONNECTION_REPLY_1,
    ID_OPEN_CONNECTION_REPLY_2, ID_OPEN_CONNECTION_REQUEST_1, ID_OPEN_CONNECTION_REQUEST_2,
    ID_UNCONNECTED_PING, ID_UNCONNECTED_PONG, RAKNET_MAGIC, RAKNET_PROTOCOL_VERSION,
};

pub struct RakNetTestClient {
    sock: UdpSocket,
    server: SocketAddr,
    client_guid: u64,
    next_seq: u32,
    next_rel: u32,
    next_ord: u32,
    next_split_id: u16,
    seen_reliable: HashSet<u32>,
    split_buffers: HashMap<u16, (Vec<Option<Vec<u8>>>, usize)>,
    next_ordered_recv: u32,
    ordered_pending: BTreeMap<u32, Vec<u8>>,
    pending_payloads: VecDeque<Vec<u8>>,
}

impl RakNetTestClient {
    /// Send a RakNet `UnconnectedPing` and return the decoded Bedrock MOTD string.
    pub async fn ping(server: SocketAddr) -> Result<String> {
        let sock = UdpSocket::bind("127.0.0.1:0").await?;
        let mut ping = Vec::with_capacity(33);
        ping.push(ID_UNCONNECTED_PING);
        ping.extend_from_slice(&12345i64.to_be_bytes());
        ping.extend_from_slice(&RAKNET_MAGIC);
        ping.extend_from_slice(&0xCAFE_BABEu64.to_be_bytes());
        sock.send_to(&ping, server).await?;

        let mut buf = [0u8; 2048];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), sock.recv_from(&mut buf)).await??;
        if n < 35 || buf[0] != ID_UNCONNECTED_PONG {
            bail!("unexpected pong packet");
        }
        let str_len = u16::from_be_bytes([buf[33], buf[34]]) as usize;
        if n < 35 + str_len {
            bail!("truncated pong motd");
        }
        Ok(String::from_utf8(buf[35..35 + str_len].to_vec())?)
    }

    /// Perform the full RakNet v11 offline + connected handshake.
    pub async fn connect(server: SocketAddr) -> Result<Self> {
        let sock = UdpSocket::bind("127.0.0.1:0").await?;
        let client_guid: u64 = 0x1122_3344_5566_7788;
        let mut buf = [0u8; 2048];

        // 1. OpenConnectionRequest1
        let mut req1 = vec![0u8; 1200];
        req1[0] = ID_OPEN_CONNECTION_REQUEST_1;
        req1[1..17].copy_from_slice(&RAKNET_MAGIC);
        req1[17] = RAKNET_PROTOCOL_VERSION;
        sock.send_to(&req1, server).await?;
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), sock.recv_from(&mut buf)).await??;
        if n < 28 || buf[0] != ID_OPEN_CONNECTION_REPLY_1 {
            bail!("expected OpenConnectionReply1");
        }
        let mtu = u16::from_be_bytes([buf[26], buf[27]]);

        // 2. OpenConnectionRequest2
        let mut req2 = Vec::with_capacity(40);
        req2.push(ID_OPEN_CONNECTION_REQUEST_2);
        req2.extend_from_slice(&RAKNET_MAGIC);
        write_raknet_addr(&mut req2, server);
        req2.extend_from_slice(&mtu.to_be_bytes());
        req2.extend_from_slice(&client_guid.to_be_bytes());
        sock.send_to(&req2, server).await?;
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), sock.recv_from(&mut buf)).await??;
        if n < 28 || buf[0] != ID_OPEN_CONNECTION_REPLY_2 {
            bail!("expected OpenConnectionReply2");
        }

        let mut client = Self {
            sock,
            server,
            client_guid,
            next_seq: 0,
            next_rel: 0,
            next_ord: 0,
            next_split_id: 0,
            seen_reliable: HashSet::new(),
            split_buffers: HashMap::new(),
            next_ordered_recv: 0,
            ordered_pending: BTreeMap::new(),
            pending_payloads: VecDeque::new(),
        };

        // 3. ConnectionRequest (reliable)
        let mut cr = Vec::with_capacity(18);
        cr.push(ID_CONNECTION_REQUEST);
        cr.extend_from_slice(&client.client_guid.to_be_bytes());
        cr.extend_from_slice(&1000i64.to_be_bytes());
        cr.push(0); // use_security
        client.send_reliable(cr).await?;

        // 4. Wait for ConnectionRequestAccepted
        let accepted = client.recv_payload(Duration::from_secs(2)).await?;
        if accepted.first().copied() != Some(ID_CONNECTION_REQUEST_ACCEPTED) {
            bail!("expected ConnectionRequestAccepted");
        }

        // 5. Send NewIncomingConnection
        let mut nic = Vec::with_capacity(170);
        nic.push(ID_NEW_INCOMING_CONNECTION);
        write_raknet_addr(&mut nic, server);
        let zero = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        for _ in 0..20 {
            write_raknet_addr(&mut nic, zero);
        }
        nic.extend_from_slice(&1000i64.to_be_bytes());
        nic.extend_from_slice(&1001i64.to_be_bytes());
        client.send_reliable(nic).await?;

        Ok(client)
    }

    pub async fn send_reliable(&mut self, payload: Vec<u8>) -> Result<()> {
        const MAX_CHUNK: usize = 1200;
        let ord = self.next_ord;
        self.next_ord = self.next_ord.wrapping_add(1) & 0x00FF_FFFF;

        if payload.len() <= MAX_CHUNK {
            let seq = self.next_seq;
            let rel = self.next_rel;
            self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
            self.next_rel = self.next_rel.wrapping_add(1) & 0x00FF_FFFF;
            let wire = try_encode_frame_set(&FrameSet {
                sequence_number: seq,
                frames: vec![Frame {
                    reliability: Reliability::ReliableOrdered,
                    reliable_index: Some(rel),
                    sequenced_index: None,
                    ordered_index: Some(ord),
                    order_channel: 0,
                    split: None,
                    payload,
                }],
            })?;
            self.sock.send_to(&wire, self.server).await?;
            return Ok(());
        }

        let chunks: Vec<&[u8]> = payload.chunks(MAX_CHUNK).collect();
        let count = u32::try_from(chunks.len())
            .map_err(|_| anyhow!("RakNet reliable payload has too many fragments"))?;
        let split_id = self.next_split_id;
        self.next_split_id = self.next_split_id.wrapping_add(1);
        for (idx, chunk) in chunks.into_iter().enumerate() {
            let seq = self.next_seq;
            let rel = self.next_rel;
            self.next_seq = self.next_seq.wrapping_add(1) & 0x00FF_FFFF;
            self.next_rel = self.next_rel.wrapping_add(1) & 0x00FF_FFFF;
            let wire = try_encode_frame_set(&FrameSet {
                sequence_number: seq,
                frames: vec![Frame {
                    reliability: Reliability::ReliableOrdered,
                    reliable_index: Some(rel),
                    sequenced_index: None,
                    ordered_index: Some(ord),
                    order_channel: 0,
                    split: Some(SplitInfo {
                        count,
                        id: split_id,
                        index: idx as u32,
                    }),
                    payload: chunk.to_vec(),
                }],
            })?;
            self.sock.send_to(&wire, self.server).await?;
        }
        Ok(())
    }

    pub async fn recv_payload(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        if let Some(payload) = self.pending_payloads.pop_front() {
            return Ok(payload);
        }
        let mut buf = [0u8; 2048];
        let deadline = tokio::time::Instant::now() + timeout;

        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err(anyhow!("timeout waiting for RakNet payload"));
            }
            let (n, _) = tokio::time::timeout(rem, self.sock.recv_from(&mut buf)).await??;
            let data = &buf[..n];
            if data.is_empty() || data[0] == ID_ACK || (data[0] & 0x80) == 0 {
                continue;
            }
            let fs = decode_frame_set(data)?;
            let ack = encode_ack_or_nack(ID_ACK, vec![fs.sequence_number]);
            let _ = self.sock.send_to(&ack, self.server).await;

            for frame in fs.frames {
                if let Some(rel_idx) = frame.reliable_index {
                    if !self.seen_reliable.insert(rel_idx) {
                        continue;
                    }
                }
                let ord_idx = frame.ordered_index.filter(|_| frame.order_channel == 0);
                let assembled = if let Some(sp) = frame.split {
                    let total = sp.count as usize;
                    let idx = sp.index as usize;
                    if total == 0 || idx >= total {
                        continue;
                    }
                    let entry = self
                        .split_buffers
                        .entry(sp.id)
                        .or_insert_with(|| (vec![None; total], 0));
                    if entry.0.len() != total {
                        *entry = (vec![None; total], 0);
                    }
                    if entry.0[idx].is_none() {
                        entry.0[idx] = Some(frame.payload);
                        entry.1 += 1;
                    }
                    if entry.1 == total {
                        self.split_buffers.remove(&sp.id).map(|(parts, _)| {
                            let mut full = Vec::new();
                            for p in parts.into_iter().flatten() {
                                full.extend_from_slice(&p);
                            }
                            full
                        })
                    } else {
                        None
                    }
                } else {
                    Some(frame.payload)
                };

                if let Some(payload) = assembled {
                    if let Some(ord) = ord_idx {
                        const ORD_MASK: u32 = 0x00FF_FFFF;
                        const MAX_ORDERED_PENDING: usize = 512;
                        let diff = ord.wrapping_sub(self.next_ordered_recv) & ORD_MASK;
                        if diff == 0 {
                            self.pending_payloads.push_back(payload);
                            self.next_ordered_recv =
                                self.next_ordered_recv.wrapping_add(1) & ORD_MASK;
                            while let Some(next_p) =
                                self.ordered_pending.remove(&self.next_ordered_recv)
                            {
                                self.pending_payloads.push_back(next_p);
                                self.next_ordered_recv =
                                    self.next_ordered_recv.wrapping_add(1) & ORD_MASK;
                            }
                        } else if diff < 0x0080_0000
                            && self.ordered_pending.len() < MAX_ORDERED_PENDING
                        {
                            self.ordered_pending.entry(ord).or_insert(payload);
                        }
                    } else {
                        self.pending_payloads.push_back(payload);
                    }
                }
            }

            if let Some(payload) = self.pending_payloads.pop_front() {
                return Ok(payload);
            }
        }
    }

    pub async fn disconnect(&mut self) {
        let _ = self
            .send_reliable(vec![ID_DISCONNECTION_NOTIFICATION])
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raknet::codec::{encode_frame_set, SplitInfo};

    #[tokio::test]
    async fn dedups_reliable_preserves_multi_frame_and_resumes_split_after_timeout() {
        let server_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server_sock.local_addr().unwrap();
        let client_addr = client_sock.local_addr().unwrap();

        let mut client = RakNetTestClient {
            sock: client_sock,
            server: server_addr,
            client_guid: 1,
            next_seq: 0,
            next_rel: 0,
            next_ord: 0,
            next_split_id: 0,
            seen_reliable: HashSet::new(),
            split_buffers: HashMap::new(),
            next_ordered_recv: 0,
            ordered_pending: BTreeMap::new(),
            pending_payloads: VecDeque::new(),
        };

        // 1. Duplicate reliable frame (reliable_index=0 sent twice) + new frame (reliable_index=1)
        let f0 = Frame {
            reliability: Reliability::ReliableOrdered,
            reliable_index: Some(0),
            sequenced_index: None,
            ordered_index: Some(0),
            order_channel: 0,
            split: None,
            payload: b"first".to_vec(),
        };
        let fs0 = encode_frame_set(&FrameSet {
            sequence_number: 0,
            frames: vec![f0.clone()],
        });
        let fs0_dup = encode_frame_set(&FrameSet {
            sequence_number: 1,
            frames: vec![f0],
        });
        let fs1 = encode_frame_set(&FrameSet {
            sequence_number: 2,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(1),
                sequenced_index: None,
                ordered_index: Some(1),
                order_channel: 0,
                split: None,
                payload: b"second".to_vec(),
            }],
        });
        server_sock.send_to(&fs0, client_addr).await.unwrap();
        server_sock.send_to(&fs0_dup, client_addr).await.unwrap();
        server_sock.send_to(&fs1, client_addr).await.unwrap();

        assert_eq!(
            client.recv_payload(Duration::from_secs(1)).await.unwrap(),
            b"first"
        );
        assert_eq!(
            client.recv_payload(Duration::from_secs(1)).await.unwrap(),
            b"second"
        );

        // 2. Multi-frame FrameSet (2 frames in one UDP datagram) -> neither dropped
        let multi = encode_frame_set(&FrameSet {
            sequence_number: 3,
            frames: vec![
                Frame {
                    reliability: Reliability::ReliableOrdered,
                    reliable_index: Some(2),
                    sequenced_index: None,
                    ordered_index: Some(2),
                    order_channel: 0,
                    split: None,
                    payload: b"multi-a".to_vec(),
                },
                Frame {
                    reliability: Reliability::ReliableOrdered,
                    reliable_index: Some(3),
                    sequenced_index: None,
                    ordered_index: Some(3),
                    order_channel: 0,
                    split: None,
                    payload: b"multi-b".to_vec(),
                },
            ],
        });
        server_sock.send_to(&multi, client_addr).await.unwrap();
        assert_eq!(
            client.recv_payload(Duration::from_secs(1)).await.unwrap(),
            b"multi-a"
        );
        assert_eq!(
            client.recv_payload(Duration::from_secs(1)).await.unwrap(),
            b"multi-b"
        );

        // 3. Split packet interrupted by a recv_payload timeout -> resumes cleanly on next call
        let part0 = encode_frame_set(&FrameSet {
            sequence_number: 4,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(4),
                sequenced_index: None,
                ordered_index: Some(4),
                order_channel: 0,
                split: Some(SplitInfo {
                    count: 2,
                    id: 7,
                    index: 0,
                }),
                payload: b"hello-".to_vec(),
            }],
        });
        server_sock.send_to(&part0, client_addr).await.unwrap();
        // Send ordered_index=5 BEFORE part1 of ordered_index=4 arrives -> must be buffered!
        let later = encode_frame_set(&FrameSet {
            sequence_number: 5,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(5),
                sequenced_index: None,
                ordered_index: Some(5),
                order_channel: 0,
                split: None,
                payload: b"after-split".to_vec(),
            }],
        });
        server_sock.send_to(&later, client_addr).await.unwrap();
        // Should time out waiting for part 1 of ordered_index=4 without delivering ordered_index=5 early
        assert!(client.recv_payload(Duration::from_millis(25)).await.is_err());

        let part1 = encode_frame_set(&FrameSet {
            sequence_number: 6,
            frames: vec![Frame {
                reliability: Reliability::ReliableOrdered,
                reliable_index: Some(6),
                sequenced_index: None,
                ordered_index: Some(4),
                order_channel: 0,
                split: Some(SplitInfo {
                    count: 2,
                    id: 7,
                    index: 1,
                }),
                payload: b"world".to_vec(),
            }],
        });
        server_sock.send_to(&part1, client_addr).await.unwrap();
        assert_eq!(
            client.recv_payload(Duration::from_secs(1)).await.unwrap(),
            b"hello-world"
        );
        assert_eq!(
            client.recv_payload(Duration::from_secs(1)).await.unwrap(),
            b"after-split"
        );
    }
}
