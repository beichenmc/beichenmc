//! Edge Linux kernel `TCP_INFO` telemetry bridge (`MH-057`: Blink & PingSpoof).
//!
//! Because a proxy terminates the player's real TCP socket at the edge, game backends
//! cannot read the player's true `TCP_INFO` RTT / retransmits / ACK age directly.
//! `beichenmc-proxy` samples `getsockopt(IPPROTO_TCP, TCP_INFO)` on the client-facing
//! socket and injects HMAC-SHA256-authenticated binary snapshots on serverbound plugin
//! channel `beichen:tcp_info` (while stripping any spoofed client-originated packets on
//! that channel!).

#[cfg(target_os = "linux")]
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Full edge kernel `TCP_INFO` sample including `last_ack_age_us` for `beichen-anticheat`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeTcpTelemetry {
    pub timestamp_us: u64,
    pub rtt_us: u32,
    pub rttvar_us: u32,
    pub min_rtt_us: u32,
    pub total_retrans: u32,
    pub lost: u32,
    pub retrans: u32,
    /// Microseconds elapsed since the kernel last received a TCP ACK on this socket
    /// (`u32::MAX` when unavailable).
    pub last_ack_age_us: u32,
}

/// Wire format version for `beichen:tcp_info` plugin channel payloads.
pub const TCP_INFO_WIRE_VERSION: u8 = 1;

/// Serverbound plugin channel carrying authenticated proxy client-version metadata
/// (fixed name, mirroring `beichen_net::CLIENT_META_CHANNEL`; not configurable
/// like `beichen:tcp_info` because the backend routes on the exact string).
/// Lets `beichen-anticheat` apply tiered tolerances for translated Java (`1.20–26.4`)
/// and Bedrock (Geyser/Floodgate) clients behind a protocol-translating proxy.
pub const CLIENT_META_CHANNEL: &str = "beichen:client_meta";

/// Wire format version for `beichen:client_meta` payloads.
pub const CLIENT_META_WIRE_VERSION: u8 = 1;

/// Fixed payload byte length for `beichen:client_meta` (`1 + 4 + 1 + 1 + 16`).
pub const CLIENT_META_PAYLOAD_LEN: usize = 23;

/// `flags` bit 0: client is a Bedrock edition player bridged via Geyser/Floodgate.
pub const CLIENT_META_FLAG_BEDROCK: u8 = 1 << 0;

/// Proxy translator kind identifiers for `EdgeClientMeta::translator_kind`.
pub const TRANSLATOR_KIND_NATIVE: u8 = 0;
pub const TRANSLATOR_KIND_BEICHEN_VIA: u8 = 2;
pub const TRANSLATOR_KIND_GEYSER: u8 = 3;

/// Authenticated client protocol & platform metadata pushed once per backend join by the edge proxy.
/// Byte-identical mirror of `beichen_net::EdgeClientMeta`
/// (`crates/beichen-net/src/tcp_info.rs`): the backend verifies these
/// bytes with that decoder, so field order, endianness and the truncated
/// HMAC tag must never diverge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeClientMeta {
    /// Real client Minecraft protocol version before proxy translation (e.g. 769 = 1.21.4, 778 = 26.4).
    pub protocol_version: i32,
    /// `true` when bridged from Bedrock Edition (Geyser/Floodgate).
    pub is_bedrock: bool,
    /// Proxy translator identifier (`0` = native/passthrough, `1` = ViaVersion/ViaBackwards, `2` = beichen-via, `3` = Geyser).
    pub translator_kind: u8,
}

/// Sample real Linux kernel `TCP_INFO` from the client TCP socket file descriptor.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn sample_edge_tcp_info(raw_fd: i32) -> Option<EdgeTcpTelemetry> {
    if raw_fd < 0 {
        return None;
    }
    let mut info: libc::tcp_info = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            raw_fd,
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            (&raw mut info).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if rc != 0 || len == 0 {
        return None;
    }
    let timestamp_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64;

    // `tcpi_last_ack_recv` is in milliseconds (Linux jiffies-derived).
    let last_ack_age_us = info.tcpi_last_ack_recv.saturating_mul(1000);

    Some(EdgeTcpTelemetry {
        timestamp_us,
        rtt_us: info.tcpi_rtt,
        rttvar_us: info.tcpi_rttvar,
        min_rtt_us: info.tcpi_min_rtt,
        total_retrans: info.tcpi_total_retrans,
        lost: info.tcpi_lost,
        retrans: info.tcpi_retrans,
        last_ack_age_us,
    })
}

#[cfg(not(target_os = "linux"))]
pub fn sample_edge_tcp_info(_raw_fd: i32) -> Option<EdgeTcpTelemetry> {
    None
}

/// Encode an HMAC-SHA256-authenticated `beichen:tcp_info` payload (1 + 8 + 7*4 + 16 = 53 bytes).
pub fn encode_tcp_info_payload(sample: &EdgeTcpTelemetry, secret: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(53);
    body.push(TCP_INFO_WIRE_VERSION);
    body.extend_from_slice(&sample.timestamp_us.to_be_bytes());
    body.extend_from_slice(&sample.rtt_us.to_be_bytes());
    body.extend_from_slice(&sample.rttvar_us.to_be_bytes());
    body.extend_from_slice(&sample.min_rtt_us.to_be_bytes());
    body.extend_from_slice(&sample.total_retrans.to_be_bytes());
    body.extend_from_slice(&sample.lost.to_be_bytes());
    body.extend_from_slice(&sample.retrans.to_be_bytes());
    body.extend_from_slice(&sample.last_ack_age_us.to_be_bytes());

    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret)
        .expect("HMAC-SHA256 accepts any key length");
    mac.update(&body);
    let tag = mac.finalize().into_bytes();
    body.extend_from_slice(&tag[..16]); // 128-bit truncated HMAC tag
    body
}

/// Decode and verify an authenticated `beichen:tcp_info` payload on the backend side.
pub fn decode_and_verify_tcp_info(payload: &[u8], secret: &[u8]) -> Option<EdgeTcpTelemetry> {
    if secret.is_empty() || payload.len() != 53 || payload[0] != TCP_INFO_WIRE_VERSION {
        return None;
    }
    let (data, tag) = payload.split_at(37);
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).ok()?;
    mac.update(data);
    let expected = mac.finalize().into_bytes();
    // Constant-time compare on 16-byte tag
    let mut diff = 0u8;
    for i in 0..16 {
        diff |= expected[i] ^ tag[i];
    }
    if diff != 0 {
        return None;
    }

    Some(EdgeTcpTelemetry {
        timestamp_us: u64::from_be_bytes(data[1..9].try_into().ok()?),
        rtt_us: u32::from_be_bytes(data[9..13].try_into().ok()?),
        rttvar_us: u32::from_be_bytes(data[13..17].try_into().ok()?),
        min_rtt_us: u32::from_be_bytes(data[17..21].try_into().ok()?),
        total_retrans: u32::from_be_bytes(data[21..25].try_into().ok()?),
        lost: u32::from_be_bytes(data[25..29].try_into().ok()?),
        retrans: u32::from_be_bytes(data[29..33].try_into().ok()?),
        last_ack_age_us: u32::from_be_bytes(data[33..37].try_into().ok()?),
    })
}

/// Encode an HMAC-SHA256-authenticated `beichen:client_meta` payload (1 + 4 + 1 + 1 + 16 = 23 bytes).
pub fn encode_client_meta_payload(meta: &EdgeClientMeta, secret: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(CLIENT_META_PAYLOAD_LEN);
    body.push(CLIENT_META_WIRE_VERSION);
    body.extend_from_slice(&meta.protocol_version.to_be_bytes());
    body.push(if meta.is_bedrock {
        CLIENT_META_FLAG_BEDROCK
    } else {
        0
    });
    body.push(meta.translator_kind);

    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret)
        .expect("HMAC-SHA256 accepts any key length");
    mac.update(&body);
    let tag = mac.finalize().into_bytes();
    body.extend_from_slice(&tag[..16]);
    body
}

/// Decode and constant-time-verify an authenticated `beichen:client_meta` payload.
pub fn decode_and_verify_client_meta(payload: &[u8], secret: &[u8]) -> Option<EdgeClientMeta> {
    if secret.is_empty()
        || payload.len() != CLIENT_META_PAYLOAD_LEN
        || payload[0] != CLIENT_META_WIRE_VERSION
    {
        return None;
    }
    let (data, tag) = payload.split_at(7);
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).ok()?;
    mac.update(data);
    let expected = mac.finalize().into_bytes();

    let mut diff = 0u8;
    for i in 0..16 {
        diff |= expected[i] ^ tag[i];
    }
    if diff != 0 {
        return None;
    }

    Some(EdgeClientMeta {
        protocol_version: i32::from_be_bytes(data[1..5].try_into().ok()?),
        is_bedrock: (data[5] & CLIENT_META_FLAG_BEDROCK) != 0,
        translator_kind: data[6],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    /// Golden vector pinned against the backend decoder's format
    /// (`beichen_net::encode_client_meta_payload`): version byte, big-endian
    /// i32 protocol (769), zero flags, translator kind 2, then the first 16
    /// HMAC-SHA256 bytes over those 7 bytes under the test secret. If this
    /// ever changes, `beichen-net` changed first — keep the mirror identical.
    #[test]
    fn client_meta_encoding_matches_the_backend_wire_format() {
        let secret = b"beichen-proxy-secret";
        let meta = EdgeClientMeta {
            protocol_version: 769,
            is_bedrock: false,
            translator_kind: TRANSLATOR_KIND_BEICHEN_VIA,
        };
        let wire = encode_client_meta_payload(&meta, secret);
        assert_eq!(
            wire,
            vec![
                1, 0, 0, 3, 1, 0, 2, //
                15, 73, 94, 185, 8, 168, 108, 166, 96, 63, 66, 67, 62, 144, 101, 12,
            ]
        );
        assert_eq!(decode_and_verify_client_meta(&wire, secret), Some(meta));
    }

    #[test]
    fn client_meta_round_trip_and_tamper_rejection() {
        let secret = b"edge-shared-secret";
        let java_via = EdgeClientMeta {
            protocol_version: 769, // 1.21.4
            is_bedrock: false,
            translator_kind: TRANSLATOR_KIND_BEICHEN_VIA,
        };
        let wire = encode_client_meta_payload(&java_via, secret);
        assert_eq!(wire.len(), CLIENT_META_PAYLOAD_LEN);
        assert_eq!(wire[0], CLIENT_META_WIRE_VERSION);
        assert_eq!(&wire[1..5], &769i32.to_be_bytes());
        assert_eq!(wire[5], 0);
        assert_eq!(wire[6], TRANSLATOR_KIND_BEICHEN_VIA);
        assert_eq!(decode_and_verify_client_meta(&wire, secret), Some(java_via));
        // Wrong secret, empty secret (backend drops meta entirely then), a
        // flipped protocol byte and a flipped tag byte all fail closed.
        assert_eq!(decode_and_verify_client_meta(&wire, b"wrong-secret"), None);
        assert_eq!(decode_and_verify_client_meta(&wire, b""), None);
        let mut tampered_proto = wire.clone();
        tampered_proto[4] ^= 0x01;
        assert_eq!(decode_and_verify_client_meta(&tampered_proto, secret), None);
        let mut tampered_tag = wire;
        tampered_tag[22] ^= 0x01;
        assert_eq!(decode_and_verify_client_meta(&tampered_tag, secret), None);

        let bedrock = EdgeClientMeta {
            protocol_version: 778, // 26.4
            is_bedrock: true,
            translator_kind: TRANSLATOR_KIND_GEYSER,
        };
        let bwire = encode_client_meta_payload(&bedrock, secret);
        assert_eq!(bwire[5], CLIENT_META_FLAG_BEDROCK);
        assert_eq!(bwire[6], TRANSLATOR_KIND_GEYSER);
        assert_eq!(decode_and_verify_client_meta(&bwire, secret), Some(bedrock));
    }

    #[tokio::test]
    async fn samples_real_linux_tcp_info_and_verifies_hmac() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client_fut = TcpStream::connect(addr);
        let (server_res, client_res) = tokio::join!(listener.accept(), client_fut);
        let (server, _) = server_res.unwrap();
        let _client = client_res.unwrap();

        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let sample = sample_edge_tcp_info(server.as_raw_fd()).expect("TCP_INFO on Linux");
            let secret = b"beichen-proxy-secret";
            let wire = encode_tcp_info_payload(&sample, secret);
            assert_eq!(wire.len(), 53);
            assert_eq!(decode_and_verify_tcp_info(&wire, secret), Some(sample));
            assert_eq!(decode_and_verify_tcp_info(&wire, b"wrong-secret"), None);
        }
    }
}
