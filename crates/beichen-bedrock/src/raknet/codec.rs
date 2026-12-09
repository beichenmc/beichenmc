//! RakNet v11 binary codec: offline handshake packets, FrameSet (`0x80..=0x8F`),
//! ACK (`0xC0`) / NACK (`0xA0`) range records, connected handshake, and ping/pong.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{bail, Result};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Standard 16-byte RakNet offline message magic (`0x00ffff00fefefefefdfdfdfd12345678`).
pub const RAKNET_MAGIC: [u8; 16] = [
    0x00, 0xFF, 0xFF, 0x00, 0xFE, 0xFE, 0xFE, 0xFE, 0xFD, 0xFD, 0xFD, 0xFD, 0x12, 0x34, 0x56,
    0x78,
];

pub const RAKNET_PROTOCOL_VERSION: u8 = 11;

// --- Offline packet IDs ---
pub const ID_CONNECTED_PING: u8 = 0x00;
pub const ID_UNCONNECTED_PING: u8 = 0x01;
pub const ID_UNCONNECTED_PING_OPEN: u8 = 0x02;
pub const ID_CONNECTED_PONG: u8 = 0x03;
pub const ID_OPEN_CONNECTION_REQUEST_1: u8 = 0x05;
pub const ID_OPEN_CONNECTION_REPLY_1: u8 = 0x06;
pub const ID_OPEN_CONNECTION_REQUEST_2: u8 = 0x07;
pub const ID_OPEN_CONNECTION_REPLY_2: u8 = 0x08;
pub const ID_CONNECTION_REQUEST: u8 = 0x09;
pub const ID_CONNECTION_REQUEST_ACCEPTED: u8 = 0x10;
pub const ID_NEW_INCOMING_CONNECTION: u8 = 0x13;
pub const ID_DISCONNECTION_NOTIFICATION: u8 = 0x15;
pub const ID_INCOMPATIBLE_PROTOCOL_VERSION: u8 = 0x19;
pub const ID_UNCONNECTED_PONG: u8 = 0x1C;
pub const ID_NACK: u8 = 0xA0;
pub const ID_ACK: u8 = 0xC0;

/// RakNet frame reliability modes (bits 5..7 of frame flags byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Reliability {
    Unreliable = 0,
    UnreliableSequenced = 1,
    Reliable = 2,
    ReliableOrdered = 3,
    ReliableSequenced = 4,
    UnreliableWithAck = 5,
    ReliableWithAck = 6,
    ReliableOrderedWithAck = 7,
}

impl Reliability {
    pub fn from_u8(v: u8) -> Self {
        match v & 0x07 {
            0 => Self::Unreliable,
            1 => Self::UnreliableSequenced,
            2 => Self::Reliable,
            3 => Self::ReliableOrdered,
            4 => Self::ReliableSequenced,
            5 => Self::UnreliableWithAck,
            6 => Self::ReliableWithAck,
            _ => Self::ReliableOrderedWithAck,
        }
    }

    pub fn is_reliable(self) -> bool {
        matches!(
            self,
            Self::Reliable
                | Self::ReliableOrdered
                | Self::ReliableSequenced
                | Self::ReliableWithAck
                | Self::ReliableOrderedWithAck
        )
    }

    pub fn is_sequenced(self) -> bool {
        matches!(self, Self::UnreliableSequenced | Self::ReliableSequenced)
    }

    pub fn is_ordered(self) -> bool {
        matches!(
            self,
            Self::UnreliableSequenced
                | Self::ReliableOrdered
                | Self::ReliableSequenced
                | Self::ReliableOrderedWithAck
        )
    }
}

/// Optional split-packet header inside a RakNet encapsulated frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitInfo {
    pub count: u32,
    pub id: u16,
    pub index: u32,
}

/// One encapsulated RakNet frame inside a `0x80..=0x8F` FrameSet datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub reliability: Reliability,
    pub reliable_index: Option<u32>,
    pub sequenced_index: Option<u32>,
    pub ordered_index: Option<u32>,
    pub order_channel: u8,
    pub split: Option<SplitInfo>,
    pub payload: Vec<u8>,
}

/// A RakNet FrameSet datagram (`0x80..=0x8F`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameSet {
    pub sequence_number: u32,
    pub frames: Vec<Frame>,
}

/// One inclusive `[start..=end]` sequence number range in an ACK/NACK packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeqRange {
    pub start: u32,
    pub end: u32,
}

// ============================================================================
// Primitive Helpers (24-bit LE uint + RakNet SocketAddr)
// ============================================================================

#[inline]
pub fn read_u24_le(buf: &[u8]) -> Result<u32> {
    if buf.len() < 3 {
        bail!("EOF reading u24_le");
    }
    Ok(u32::from(buf[0]) | (u32::from(buf[1]) << 8) | (u32::from(buf[2]) << 16))
}

#[inline]
pub fn write_u24_le(out: &mut Vec<u8>, v: u32) {
    out.push((v & 0xFF) as u8);
    out.push(((v >> 8) & 0xFF) as u8);
    out.push(((v >> 16) & 0xFF) as u8);
}

pub fn write_raknet_addr(out: &mut Vec<u8>, addr: SocketAddr) {
    match addr {
        SocketAddr::V4(v4) => {
            out.push(4);
            for b in v4.ip().octets() {
                out.push(!b);
            }
            out.extend_from_slice(&v4.port().to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            out.push(6);
            out.extend_from_slice(&23u16.to_le_bytes()); // AF_INET6
            out.extend_from_slice(&v6.port().to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes()); // flowinfo
            out.extend_from_slice(&v6.ip().octets());
            out.extend_from_slice(&0u32.to_be_bytes()); // scope_id
        }
    }
}

pub fn read_raknet_addr(buf: &[u8], pos: &mut usize) -> Result<SocketAddr> {
    if *pos >= buf.len() {
        bail!("EOF reading raknet addr version");
    }
    let ver = buf[*pos];
    *pos += 1;
    match ver {
        4 => {
            if buf.len() - *pos < 6 {
                bail!("EOF reading ipv4 raknet addr");
            }
            let ip = Ipv4Addr::new(!buf[*pos], !buf[*pos + 1], !buf[*pos + 2], !buf[*pos + 3]);
            let port = u16::from_be_bytes([buf[*pos + 4], buf[*pos + 5]]);
            *pos += 6;
            Ok(SocketAddr::new(IpAddr::V4(ip), port))
        }
        6 => {
            if buf.len() - *pos < 28 {
                bail!("EOF reading ipv6 raknet addr");
            }
            let port = u16::from_be_bytes([buf[*pos + 2], buf[*pos + 3]]);
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&buf[*pos + 8..*pos + 24]);
            *pos += 28;
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => bail!("unknown raknet addr version {ver}"),
    }
}

// ============================================================================
// Offline Handshake Packets
// ============================================================================

pub fn encode_unconnected_pong(ping_time: i64, server_guid: u64, motd: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(35 + motd.len());
    out.push(ID_UNCONNECTED_PONG);
    out.extend_from_slice(&ping_time.to_be_bytes());
    out.extend_from_slice(&server_guid.to_be_bytes());
    out.extend_from_slice(&RAKNET_MAGIC);
    out.extend_from_slice(&(motd.len() as u16).to_be_bytes());
    out.extend_from_slice(motd.as_bytes());
    out
}

pub fn encode_open_connection_reply_1(server_guid: u64, mtu: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.push(ID_OPEN_CONNECTION_REPLY_1);
    out.extend_from_slice(&RAKNET_MAGIC);
    out.extend_from_slice(&server_guid.to_be_bytes());
    out.push(0); // use_security = false
    out.extend_from_slice(&mtu.to_be_bytes());
    out
}

/// Encode `OpenConnectionReply1` with `HasSecurity = true` and a 4-byte per-IP anti-spoofing cookie.
pub fn encode_open_connection_reply_1_with_cookie(
    server_guid: u64,
    cookie: u32,
    mtu: u16,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.push(ID_OPEN_CONNECTION_REPLY_1);
    out.extend_from_slice(&RAKNET_MAGIC);
    out.extend_from_slice(&server_guid.to_be_bytes());
    out.push(1); // use_security = true
    out.extend_from_slice(&cookie.to_be_bytes());
    out.extend_from_slice(&mtu.to_be_bytes());
    out
}

/// Parsed `OpenConnectionRequest2` packet (with or without `HasSecurity` cookie).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenConnectionRequest2 {
    pub cookie: Option<u32>,
    pub client_supports_security: bool,
    pub server_addr: SocketAddr,
    pub mtu: u16,
    pub client_guid: u64,
}

/// Decode `OpenConnectionRequest2` (`0x07`). When `has_security` is `true`, expects the
/// 4-byte cookie and 1-byte `client_supports_security` flag immediately after `RAKNET_MAGIC`.
pub fn decode_open_connection_request_2(
    buf: &[u8],
    has_security: bool,
) -> Result<OpenConnectionRequest2> {
    if buf.len() < 17 || buf[0] != ID_OPEN_CONNECTION_REQUEST_2 || buf[1..17] != RAKNET_MAGIC {
        bail!("invalid OpenConnectionRequest2 header or magic");
    }
    let mut pos = 17usize;
    let (cookie, client_supports_security) = if has_security {
        if buf.len() < pos + 5 {
            bail!("truncated OpenConnectionRequest2 security cookie");
        }
        let c = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
        let sec = buf[pos + 4] != 0;
        pos += 5;
        (Some(c), sec)
    } else {
        (None, false)
    };
    let server_addr = read_raknet_addr(buf, &mut pos)?;
    if buf.len() < pos + 10 {
        bail!("truncated OpenConnectionRequest2 mtu/guid");
    }
    let mtu = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
    let client_guid = u64::from_be_bytes([
        buf[pos + 2],
        buf[pos + 3],
        buf[pos + 4],
        buf[pos + 5],
        buf[pos + 6],
        buf[pos + 7],
        buf[pos + 8],
        buf[pos + 9],
    ]);
    Ok(OpenConnectionRequest2 {
        cookie,
        client_supports_security,
        server_addr,
        mtu,
        client_guid,
    })
}

/// Encode `OpenConnectionRequest2` (`0x07`), optionally including a 4-byte security cookie.
pub fn encode_open_connection_request_2(
    server_addr: SocketAddr,
    mtu: u16,
    client_guid: u64,
    cookie: Option<u32>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(48);
    out.push(ID_OPEN_CONNECTION_REQUEST_2);
    out.extend_from_slice(&RAKNET_MAGIC);
    if let Some(c) = cookie {
        out.extend_from_slice(&c.to_be_bytes());
        out.push(0); // client_supports_security = false
    }
    write_raknet_addr(&mut out, server_addr);
    out.extend_from_slice(&mtu.to_be_bytes());
    out.extend_from_slice(&client_guid.to_be_bytes());
    out
}

/// Compute a stateless 4-byte HMAC-SHA256 RakNet anti-spoofing cookie bound to `(src, bucket)`.
pub fn compute_raknet_cookie(secret: &[u8; 32], src: SocketAddr, bucket: u64) -> u32 {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC accepts 32-byte key");
    mac.update(&bucket.to_be_bytes());
    match src {
        SocketAddr::V4(v4) => {
            mac.update(&[4]);
            mac.update(&v4.ip().octets());
            mac.update(&v4.port().to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            mac.update(&[6]);
            mac.update(&v6.ip().octets());
            mac.update(&v6.port().to_be_bytes());
        }
    }
    let digest = mac.finalize().into_bytes();
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
}

/// Verify a 4-byte RakNet cookie against the current or immediately preceding time bucket.
pub fn verify_raknet_cookie(
    secret: &[u8; 32],
    src: SocketAddr,
    cookie: u32,
    current_bucket: u64,
) -> bool {
    let cur = compute_raknet_cookie(secret, src, current_bucket);
    if cookie == cur {
        return true;
    }
    if current_bucket > 0 {
        let prev = compute_raknet_cookie(secret, src, current_bucket - 1);
        if cookie == prev {
            return true;
        }
    }
    false
}

pub fn encode_open_connection_reply_2(server_guid: u64, client_addr: SocketAddr, mtu: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(35);
    out.push(ID_OPEN_CONNECTION_REPLY_2);
    out.extend_from_slice(&RAKNET_MAGIC);
    out.extend_from_slice(&server_guid.to_be_bytes());
    write_raknet_addr(&mut out, client_addr);
    out.extend_from_slice(&mtu.to_be_bytes());
    out.push(0); // encryption_enabled = false
    out
}

pub fn encode_incompatible_protocol(server_guid: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(26);
    out.push(ID_INCOMPATIBLE_PROTOCOL_VERSION);
    out.push(RAKNET_PROTOCOL_VERSION);
    out.extend_from_slice(&RAKNET_MAGIC);
    out.extend_from_slice(&server_guid.to_be_bytes());
    out
}

pub fn encode_connection_request_accepted(
    client_addr: SocketAddr,
    request_time: i64,
    reply_time: i64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(170);
    out.push(ID_CONNECTION_REQUEST_ACCEPTED);
    write_raknet_addr(&mut out, client_addr);
    out.extend_from_slice(&0u16.to_be_bytes()); // system_index
    let zero_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    for _ in 0..20 {
        write_raknet_addr(&mut out, zero_addr);
    }
    out.extend_from_slice(&request_time.to_be_bytes());
    out.extend_from_slice(&reply_time.to_be_bytes());
    out
}

pub fn encode_connected_pong(ping_time: i64, pong_time: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(17);
    out.push(ID_CONNECTED_PONG);
    out.extend_from_slice(&ping_time.to_be_bytes());
    out.extend_from_slice(&pong_time.to_be_bytes());
    out
}

// ============================================================================
// FrameSet (`0x80..=0x8F`) & ACK/NACK (`0xC0`/`0xA0`)
// ============================================================================

/// Maximum single RakNet frame payload size in bytes (`u16::MAX / 8 = 8191`, since the
/// wire header stores payload length in bits as a `u16`).
pub const MAX_FRAME_PAYLOAD_BYTES: usize = 8191;

pub fn try_encode_frame_set(fs: &FrameSet) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(64);
    out.push(0x84); // VALID | DATA
    write_u24_le(&mut out, fs.sequence_number);
    for f in &fs.frames {
        if f.payload.len() > MAX_FRAME_PAYLOAD_BYTES {
            bail!(
                "RakNet frame payload ({} bytes) exceeds 16-bit wire limit ({MAX_FRAME_PAYLOAD_BYTES} bytes)",
                f.payload.len()
            );
        }
        let mut flags = (f.reliability as u8) << 5;
        if f.split.is_some() {
            flags |= 0x10;
        }
        out.push(flags);
        let bit_len = (f.payload.len() as u16) * 8;
        out.extend_from_slice(&bit_len.to_be_bytes());
        if f.reliability.is_reliable() {
            write_u24_le(&mut out, f.reliable_index.unwrap_or(0));
        }
        if f.reliability.is_sequenced() {
            write_u24_le(&mut out, f.sequenced_index.unwrap_or(0));
        }
        if f.reliability.is_ordered() {
            write_u24_le(&mut out, f.ordered_index.unwrap_or(0));
            out.push(f.order_channel);
        }
        if let Some(sp) = f.split {
            out.extend_from_slice(&sp.count.to_be_bytes());
            out.extend_from_slice(&sp.id.to_be_bytes());
            out.extend_from_slice(&sp.index.to_be_bytes());
        }
        out.extend_from_slice(&f.payload);
    }
    Ok(out)
}

pub fn encode_frame_set(fs: &FrameSet) -> Vec<u8> {
    try_encode_frame_set(fs).expect("RakNet frame payload exceeds 8191-byte wire limit")
}

pub fn decode_frame_set(buf: &[u8]) -> Result<FrameSet> {
    if buf.len() < 4 || (buf[0] & 0x80) == 0 {
        bail!("invalid RakNet FrameSet header");
    }
    let sequence_number = read_u24_le(&buf[1..4])?;
    let mut pos = 4usize;
    let mut frames = Vec::new();

    while pos < buf.len() {
        if buf.len() - pos < 3 {
            bail!("truncated RakNet frame header");
        }
        let flags = buf[pos];
        let reliability = Reliability::from_u8(flags >> 5);
        let is_split = (flags & 0x10) != 0;
        let bit_len = u16::from_be_bytes([buf[pos + 1], buf[pos + 2]]);
        let byte_len = usize::from(bit_len).div_ceil(8);
        pos += 3;

        let reliable_index = if reliability.is_reliable() {
            let v = read_u24_le(&buf[pos..])?;
            pos += 3;
            Some(v)
        } else {
            None
        };
        let sequenced_index = if reliability.is_sequenced() {
            let v = read_u24_le(&buf[pos..])?;
            pos += 3;
            Some(v)
        } else {
            None
        };
        let (ordered_index, order_channel) = if reliability.is_ordered() {
            let v = read_u24_le(&buf[pos..])?;
            if buf.len() - pos < 4 {
                bail!("truncated ordered channel");
            }
            let ch = buf[pos + 3];
            pos += 4;
            (Some(v), ch)
        } else {
            (None, 0)
        };
        let split = if is_split {
            if buf.len() - pos < 10 {
                bail!("truncated split header");
            }
            let count = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
            let id = u16::from_be_bytes([buf[pos + 4], buf[pos + 5]]);
            let index = u32::from_be_bytes([buf[pos + 6], buf[pos + 7], buf[pos + 8], buf[pos + 9]]);
            pos += 10;
            Some(SplitInfo { count, id, index })
        } else {
            None
        };
        if buf.len() - pos < byte_len {
            bail!("truncated frame payload");
        }
        let payload = buf[pos..pos + byte_len].to_vec();
        pos += byte_len;

        frames.push(Frame {
            reliability,
            reliable_index,
            sequenced_index,
            ordered_index,
            order_channel,
            split,
            payload,
        });
    }

    Ok(FrameSet {
        sequence_number,
        frames,
    })
}

pub fn encode_ack_or_nack(packet_id: u8, mut seqs: Vec<u32>) -> Vec<u8> {
    if seqs.is_empty() {
        return vec![packet_id, 0, 0];
    }
    seqs.sort_unstable();
    seqs.dedup();
    let mut ranges: Vec<SeqRange> = Vec::new();
    for s in seqs {
        if let Some(last) = ranges.last_mut()
            && s == last.end + 1
        {
            last.end = s;
            continue;
        }
        ranges.push(SeqRange { start: s, end: s });
    }
    let mut out = Vec::with_capacity(3 + ranges.len() * 7);
    out.push(packet_id);
    out.extend_from_slice(&(ranges.len() as u16).to_be_bytes());
    for r in ranges {
        if r.start == r.end {
            out.push(1); // single
            write_u24_le(&mut out, r.start);
        } else {
            out.push(0); // range
            write_u24_le(&mut out, r.start);
            write_u24_le(&mut out, r.end);
        }
    }
    out
}

pub fn decode_ack_or_nack(buf: &[u8]) -> Result<Vec<SeqRange>> {
    if buf.len() < 3 {
        bail!("truncated ACK/NACK");
    }
    let count = u16::from_be_bytes([buf[1], buf[2]]) as usize;
    let mut pos = 3usize;
    let mut out = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        if pos >= buf.len() {
            bail!("truncated ACK record");
        }
        let single = buf[pos] != 0;
        pos += 1;
        if single {
            let s = read_u24_le(&buf[pos..])?;
            pos += 3;
            out.push(SeqRange { start: s, end: s });
        } else {
            let start = read_u24_le(&buf[pos..])?;
            pos += 3;
            let end = read_u24_le(&buf[pos..])?;
            pos += 3;
            out.push(SeqRange { start, end });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_connection_cookie_wire_format_and_hmac_verification() {
        let secret = [0x42u8; 32];
        let client: SocketAddr = "203.0.113.10:54321".parse().unwrap();
        let other: SocketAddr = "203.0.113.11:54321".parse().unwrap();
        let server: SocketAddr = "198.51.100.1:19132".parse().unwrap();

        let cookie = compute_raknet_cookie(&secret, client, 100);
        assert!(verify_raknet_cookie(&secret, client, cookie, 100));
        assert!(verify_raknet_cookie(&secret, client, cookie, 101));
        assert!(!verify_raknet_cookie(&secret, client, cookie, 102));
        assert!(!verify_raknet_cookie(&secret, other, cookie, 100));

        let reply1 = encode_open_connection_reply_1_with_cookie(0x11223344, cookie, 1200);
        assert_eq!(reply1.len(), 32);
        assert_eq!(reply1[0], ID_OPEN_CONNECTION_REPLY_1);
        assert_eq!(reply1[25], 1);
        assert_eq!(u32::from_be_bytes(reply1[26..30].try_into().unwrap()), cookie);
        assert_eq!(u16::from_be_bytes(reply1[30..32].try_into().unwrap()), 1200);

        let req2 = encode_open_connection_request_2(server, 1200, 0xAABBCCDDEEFF0011, Some(cookie));
        let parsed = decode_open_connection_request_2(&req2, true).expect("decode with cookie");
        assert_eq!(parsed.cookie, Some(cookie));
        assert_eq!(parsed.server_addr, server);
        assert_eq!(parsed.mtu, 1200);
        assert_eq!(parsed.client_guid, 0xAABBCCDDEEFF0011);

        let req2_plain = encode_open_connection_request_2(server, 1400, 77, None);
        let parsed_plain =
            decode_open_connection_request_2(&req2_plain, false).expect("decode without cookie");
        assert_eq!(parsed_plain.cookie, None);
        assert_eq!(parsed_plain.mtu, 1400);
        assert_eq!(parsed_plain.client_guid, 77);
    }
}
