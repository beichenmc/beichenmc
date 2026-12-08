//! NetherNet DataChannel message segmentation & RFC 5389 STUN Binding codec.
//!
//! NetherNet's `ReliableDataChannel` splits messages larger than 10,000 bytes into
//! segments prefixed by a single `u8 segments_remaining` byte (`0` = final segment).
//! STUN Binding Request / Response (RFC 5389) handles ICE connectivity checks.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{bail, Result};
use hmac::{Hmac, Mac};
use sha1::Sha1;

pub const NETHERNET_MAX_SEGMENT_BYTES: usize = 10_000;
/// Maximum segments representable by the single `u8 segments_remaining` header (255..=0).
pub const NETHERNET_MAX_SEGMENTS: usize = 256;
pub const NETHERNET_MAX_MESSAGE_BYTES: usize = NETHERNET_MAX_SEGMENTS * NETHERNET_MAX_SEGMENT_BYTES;
pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
pub const STUN_BINDING_REQUEST: u16 = 0x0001;
pub const STUN_BINDING_RESPONSE: u16 = 0x0101;

/// Split a Bedrock `0xFE` payload into NetherNet `ReliableDataChannel` segments
/// (`[u8 segments_remaining][chunk]`), failing if the message exceeds 256 segments.
pub fn try_segment_nethernet_message(payload: &[u8]) -> Result<Vec<Vec<u8>>> {
    if payload.is_empty() {
        return Ok(vec![vec![0u8]]);
    }
    if payload.len() > NETHERNET_MAX_MESSAGE_BYTES {
        bail!(
            "NetherNet payload ({} bytes) exceeds 256-segment wire limit ({NETHERNET_MAX_MESSAGE_BYTES} bytes)",
            payload.len()
        );
    }
    let chunks: Vec<&[u8]> = payload.chunks(NETHERNET_MAX_SEGMENT_BYTES).collect();
    let total = chunks.len();
    Ok(chunks
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let rem = (total - 1 - i) as u8;
            let mut seg = Vec::with_capacity(1 + c.len());
            seg.push(rem);
            seg.extend_from_slice(c);
            seg
        })
        .collect())
}

/// Split a Bedrock `0xFE` payload into NetherNet `ReliableDataChannel` segments
/// (`[u8 segments_remaining][chunk]`). Returns empty `Vec` if payload exceeds 256 segments.
pub fn segment_nethernet_message(payload: &[u8]) -> Vec<Vec<u8>> {
    try_segment_nethernet_message(payload).unwrap_or_default()
}

/// Stateful reassembler for NetherNet `ReliableDataChannel` segments.
#[derive(Debug, Default)]
pub struct NetherNetReassembler {
    buf: Vec<u8>,
    expected_rem: Option<u8>,
}

impl NetherNetReassembler {
    pub fn push(&mut self, segment: &[u8]) -> Result<Option<Vec<u8>>> {
        if segment.is_empty() {
            bail!("empty NetherNet segment");
        }
        let rem = segment[0];
        if let Some(prev) = self.expected_rem
            && prev != rem
        {
            self.buf.clear();
            self.expected_rem = None;
            bail!("out-of-order NetherNet segment (expected rem={prev}, got {rem})");
        }
        if self.buf.len() + segment.len() - 1 > 16 * 1024 * 1024 {
            self.buf.clear();
            self.expected_rem = None;
            bail!("NetherNet reassembled message exceeds 16 MiB limit");
        }
        self.buf.extend_from_slice(&segment[1..]);
        if rem == 0 {
            self.expected_rem = None;
            return Ok(Some(std::mem::take(&mut self.buf)));
        }
        self.expected_rem = Some(rem - 1);
        Ok(None)
    }
}

/// Parsed RFC 5389 STUN Binding Request header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunBindingRequest {
    pub transaction_id: [u8; 12],
    pub username: Option<String>,
}

/// Parse an incoming RFC 5389 STUN Binding Request.
pub fn parse_stun_binding_request(pkt: &[u8]) -> Option<StunBindingRequest> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    let cookie = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if msg_type != STUN_BINDING_REQUEST || cookie != STUN_MAGIC_COOKIE || pkt.len() < 20 + msg_len {
        return None;
    }
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&pkt[8..20]);

    let mut username = None;
    let mut pos = 20usize;
    let end = 20 + msg_len;
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let attr_len = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        if attr_type == 0x0006 {
            username = std::str::from_utf8(&pkt[pos..pos + attr_len])
                .ok()
                .map(str::to_owned);
        }
        pos += (attr_len + 3) & !3;
    }

    Some(StunBindingRequest {
        transaction_id: tx_id,
        username,
    })
}

/// Build an RFC 5389 STUN Binding Success Response with `XOR-MAPPED-ADDRESS`,
/// optional `MESSAGE-INTEGRITY` (HMAC-SHA1 with ICE password), and `FINGERPRINT` (CRC32 ^ `0x5354554E`).
pub fn encode_stun_binding_response(
    tx_id: &[u8; 12],
    mapped_addr: SocketAddr,
    ice_pwd: Option<&str>,
) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(64);

    // Attribute 0x0020: XOR-MAPPED-ADDRESS
    match mapped_addr {
        SocketAddr::V4(v4) => {
            attrs.extend_from_slice(&0x0020u16.to_be_bytes());
            attrs.extend_from_slice(&8u16.to_be_bytes());
            attrs.push(0);
            attrs.push(0x01); // IPv4
            let xport = v4.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            attrs.extend_from_slice(&xport.to_be_bytes());
            let xip = u32::from_be_bytes(v4.ip().octets()) ^ STUN_MAGIC_COOKIE;
            attrs.extend_from_slice(&xip.to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            attrs.extend_from_slice(&0x0020u16.to_be_bytes());
            attrs.extend_from_slice(&20u16.to_be_bytes());
            attrs.push(0);
            attrs.push(0x02); // IPv6
            let xport = v6.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            attrs.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(tx_id);
            for (o, m) in v6.ip().octets().iter().zip(mask.iter()) {
                attrs.push(o ^ m);
            }
        }
    }

    let mut pkt = Vec::with_capacity(20 + attrs.len() + 32);
    pkt.extend_from_slice(&STUN_BINDING_RESPONSE.to_be_bytes());
    let len_with_mi = attrs.len() + if ice_pwd.is_some() { 24 } else { 0 };
    pkt.extend_from_slice(&(len_with_mi as u16).to_be_bytes());
    pkt.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    pkt.extend_from_slice(tx_id);
    pkt.extend_from_slice(&attrs);

    // Optional Attribute 0x0008: MESSAGE-INTEGRITY (HMAC-SHA1)
    if let Some(pwd) = ice_pwd
        && let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(pwd.as_bytes())
    {
        mac.update(&pkt);
        let tag = mac.finalize().into_bytes();
        pkt.extend_from_slice(&0x0008u16.to_be_bytes());
        pkt.extend_from_slice(&20u16.to_be_bytes());
        pkt.extend_from_slice(&tag);
    }

    // Attribute 0x8028: FINGERPRINT (CRC32 XOR 0x5354554E)
    let final_len = (pkt.len() - 20 + 8) as u16;
    pkt[2..4].copy_from_slice(&final_len.to_be_bytes());
    let crc = crc32fast::hash(&pkt) ^ 0x5354_554E;
    pkt.extend_from_slice(&0x8028u16.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&crc.to_be_bytes());
    pkt
}

/// Extract the IPv4/IPv6 mapped address from a STUN Binding Response (for unit testing).
pub fn parse_stun_xor_mapped_address(pkt: &[u8]) -> Option<SocketAddr> {
    if pkt.len() < 20 || u16::from_be_bytes([pkt[0], pkt[1]]) != STUN_BINDING_RESPONSE {
        return None;
    }
    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    let end = (20 + msg_len).min(pkt.len());
    let mut pos = 20usize;
    while pos + 4 <= end {
        let ty = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let len = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        pos += 4;
        if pos + len > end {
            break;
        }
        if ty == 0x0020 && len >= 8 {
            let family = pkt[pos + 1];
            let port =
                u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 && len == 8 {
                let ip = u32::from_be_bytes([
                    pkt[pos + 4],
                    pkt[pos + 5],
                    pkt[pos + 6],
                    pkt[pos + 7],
                ]) ^ STUN_MAGIC_COOKIE;
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port));
            } else if family == 0x02 && len == 20 {
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
                mask[4..16].copy_from_slice(&pkt[8..20]);
                let mut ip = [0u8; 16];
                for i in 0..16 {
                    ip[i] = pkt[pos + 4 + i] ^ mask[i];
                }
                return Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip)), port));
            }
        }
        pos += (len + 3) & !3;
    }
    None
}
