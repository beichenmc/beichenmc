//! Lightweight async RakNet v11 client for integration testing against `beichen-geyser`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use tokio::net::UdpSocket;

use crate::raknet::codec::{
    decode_frame_set, encode_ack_or_nack, encode_frame_set, write_raknet_addr, Frame, FrameSet,
    Reliability, ID_ACK, ID_CONNECTION_REQUEST, ID_CONNECTION_REQUEST_ACCEPTED,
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
        let seq = self.next_seq;
        let rel = self.next_rel;
        let ord = self.next_ord;
        self.next_seq += 1;
        self.next_rel += 1;
        self.next_ord += 1;
        let wire = encode_frame_set(&FrameSet {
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
        });
        self.sock.send_to(&wire, self.server).await?;
        Ok(())
    }

    pub async fn recv_payload(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let mut buf = [0u8; 2048];
        let deadline = tokio::time::Instant::now() + timeout;
        let mut split_parts: Vec<Option<Vec<u8>>> = Vec::new();
        let mut split_got = 0usize;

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
                if let Some(sp) = frame.split {
                    let total = sp.count as usize;
                    if split_parts.len() != total {
                        split_parts = vec![None; total];
                        split_got = 0;
                    }
                    let idx = sp.index as usize;
                    if idx < total && split_parts[idx].is_none() {
                        split_parts[idx] = Some(frame.payload);
                        split_got += 1;
                    }
                    if split_got == total {
                        let mut full = Vec::new();
                        for p in split_parts.drain(..).flatten() {
                            full.extend_from_slice(&p);
                        }
                        return Ok(full);
                    }
                } else {
                    return Ok(frame.payload);
                }
            }
        }
    }

    pub async fn disconnect(&mut self) {
        let _ = self
            .send_reliable(vec![ID_DISCONNECTION_NOTIFICATION])
            .await;
    }
}
