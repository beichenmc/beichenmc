//! Edge Linux kernel `TCP_INFO` telemetry wire codec (`beichen:tcp_info`).
//!
//! Byte-compatible with `beichen-proxy`'s `telemetry_bridge` (v1, 53 bytes):
//! `[version: u8][timestamp_us: u64 BE][7 × u32 BE][HMAC-SHA256 tag: 16 bytes]`.
//! Because the proxy terminates the player's real edge TCP socket, authenticated
//! snapshots let the backend detect PingSpoof and separate genuine TCP stalls
//! from client-side Blink/FakeLag.

#![forbid(unsafe_code)]

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Serverbound plugin channel carrying authenticated edge `TCP_INFO` snapshots.
pub const TCP_INFO_CHANNEL: &str = "beichen:tcp_info";

/// Wire format version for `beichen:tcp_info` payloads.
pub const TCP_INFO_WIRE_VERSION: u8 = 1;

/// Fixed payload byte length (`1 + 8 + 7*4 + 16`).
pub const TCP_INFO_PAYLOAD_LEN: usize = 53;

/// Serverbound plugin channel carrying authenticated proxy client-version metadata.
/// Lets `beichen-anticheat` apply tiered tolerances for translated Java (`1.21.4–26.2`)
/// and Bedrock (Geyser/Floodgate) clients behind a protocol-translating proxy.
pub const CLIENT_META_CHANNEL: &str = "beichen:client_meta";

/// Wire format version for `beichen:client_meta` payloads.
pub const CLIENT_META_WIRE_VERSION: u8 = 1;

/// Fixed payload byte length (`1 + 4 + 1 + 1 + 16`).
pub const CLIENT_META_PAYLOAD_LEN: usize = 23;

/// `flags` bit 0: client is a Bedrock edition player bridged via Geyser/Floodgate.
pub const CLIENT_META_FLAG_BEDROCK: u8 = 1 << 0;

/// `translator_kind`: native/passthrough (client protocol == backend protocol).
pub const TRANSLATOR_NATIVE: u8 = 0;
/// `translator_kind`: external ViaVersion/ViaBackwards-style translation.
pub const TRANSLATOR_VIA: u8 = 1;
/// `translator_kind`: the edge proxy's built-in `beichen-via` translator.
pub const TRANSLATOR_BEICHEN_VIA: u8 = 2;
/// `translator_kind`: Geyser/Floodgate Bedrock bridge.
pub const TRANSLATOR_GEYSER: u8 = 3;

/// Authenticated client protocol & platform metadata pushed once by the edge proxy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeClientMeta {
    /// Real client Minecraft protocol version before proxy translation (e.g. 769 = 1.21.4, 777 = 26.3).
    pub protocol_version: i32,
    /// `true` when bridged from Bedrock Edition (Geyser/Floodgate).
    pub is_bedrock: bool,
    /// Proxy translator identifier (`0` = native/passthrough, `1` = ViaVersion/ViaBackwards, `2` = beichen-via, `3` = Geyser).
    pub translator_kind: u8,
}

/// Edge Linux kernel `TCP_INFO` snapshot forwarded by the proxy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeTcpTelemetry {
    pub timestamp_us: u64,
    pub rtt_us: u32,
    pub rttvar_us: u32,
    pub min_rtt_us: u32,
    pub total_retrans: u32,
    pub lost: u32,
    pub retrans: u32,
    /// Microseconds elapsed since the kernel last received a TCP ACK (`u32::MAX` = unknown).
    pub last_ack_age_us: u32,
}

/// Encode an HMAC-SHA256-authenticated `beichen:tcp_info` payload (53 bytes).
pub fn encode_tcp_info_payload(sample: &EdgeTcpTelemetry, secret: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(TCP_INFO_PAYLOAD_LEN);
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
    body.extend_from_slice(&tag[..16]);
    body
}

/// Decode and constant-time-verify an authenticated `beichen:tcp_info` payload.
pub fn decode_and_verify_tcp_info(payload: &[u8], secret: &[u8]) -> Option<EdgeTcpTelemetry> {
    if secret.is_empty() || payload.len() != TCP_INFO_PAYLOAD_LEN || payload[0] != TCP_INFO_WIRE_VERSION {
        return None;
    }
    let (data, tag) = payload.split_at(37);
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

/// Encode an HMAC-SHA256-authenticated `beichen:client_meta` payload (23 bytes).
pub fn encode_client_meta_payload(meta: &EdgeClientMeta, secret: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(CLIENT_META_PAYLOAD_LEN);
    body.push(CLIENT_META_WIRE_VERSION);
    body.extend_from_slice(&meta.protocol_version.to_be_bytes());
    body.push(if meta.is_bedrock { CLIENT_META_FLAG_BEDROCK } else { 0 });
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

    #[test]
    fn tcp_info_round_trip_and_tamper_rejection() {
        let secret = b"edge-shared-secret";
        let sample = EdgeTcpTelemetry {
            timestamp_us: 1_733_000_000_000_000,
            rtt_us: 28_500,
            rttvar_us: 3_200,
            min_rtt_us: 24_000,
            total_retrans: 1,
            lost: 0,
            retrans: 0,
            last_ack_age_us: 12_000,
        };
        let mut wire = encode_tcp_info_payload(&sample, secret);
        assert_eq!(wire.len(), TCP_INFO_PAYLOAD_LEN);
        assert_eq!(decode_and_verify_tcp_info(&wire, secret), Some(sample));
        assert_eq!(decode_and_verify_tcp_info(&wire, b"wrong-secret"), None);
        assert_eq!(decode_and_verify_tcp_info(&wire, b""), None);
        wire[12] ^= 0x01;
        assert_eq!(decode_and_verify_tcp_info(&wire, secret), None);
    }

    #[test]
    fn client_meta_round_trip_and_tamper_rejection() {
        let secret = b"edge-shared-secret";
        let java_old = EdgeClientMeta {
            protocol_version: 769, // 1.21.4
            is_bedrock: false,
            translator_kind: 2,
        };
        let mut wire = encode_client_meta_payload(&java_old, secret);
        assert_eq!(wire.len(), CLIENT_META_PAYLOAD_LEN);
        assert_eq!(decode_and_verify_client_meta(&wire, secret), Some(java_old));
        assert_eq!(decode_and_verify_client_meta(&wire, b"wrong"), None);
        assert_eq!(decode_and_verify_client_meta(&wire, b""), None);
        wire[3] ^= 0x01;
        assert_eq!(decode_and_verify_client_meta(&wire, secret), None);

        let bedrock = EdgeClientMeta {
            protocol_version: 777,
            is_bedrock: true,
            translator_kind: 3,
        };
        let bwire = encode_client_meta_payload(&bedrock, secret);
        assert_eq!(decode_and_verify_client_meta(&bwire, secret), Some(bedrock));
    }

    #[test]
    fn client_meta_golden_vectors_match_proxy_encoder() {
        // Golden vectors shared with the proxy/Geyser `client_meta` encoder:
        // any drift between the proxy signer and this verifier fails here (and in
        // the proxy's mirror test) before it can silently drop client metadata.
        let secret = b"edge-shared-secret";
        let cases: [(EdgeClientMeta, [u8; CLIENT_META_PAYLOAD_LEN]); 3] = [
            (
                EdgeClientMeta { protocol_version: 769, is_bedrock: false, translator_kind: TRANSLATOR_BEICHEN_VIA },
                [0x01, 0x00, 0x00, 0x03, 0x01, 0x00, 0x02, 0xe0, 0xab, 0xad, 0x96, 0x5a, 0xa7, 0x59, 0xed, 0xcc, 0xd8, 0xf5, 0xeb, 0x3c, 0x4b, 0xa2, 0xb3],
            ),
            (
                EdgeClientMeta { protocol_version: 778, is_bedrock: true, translator_kind: TRANSLATOR_GEYSER },
                [0x01, 0x00, 0x00, 0x03, 0x0a, 0x01, 0x03, 0x28, 0xa3, 0xc8, 0xdc, 0x4c, 0x0d, 0xd7, 0x29, 0x54, 0xda, 0x63, 0x0a, 0x8c, 0x01, 0x8e, 0x63],
            ),
            (
                EdgeClientMeta { protocol_version: 778, is_bedrock: false, translator_kind: TRANSLATOR_NATIVE },
                [0x01, 0x00, 0x00, 0x03, 0x0a, 0x00, 0x00, 0x12, 0x36, 0xf8, 0x9e, 0x32, 0x65, 0xbd, 0x6c, 0xa1, 0x23, 0x46, 0x30, 0x68, 0xd1, 0xe7, 0x26],
            ),
        ];
        for (meta, golden) in cases {
            assert_eq!(encode_client_meta_payload(&meta, secret), golden, "{meta:?}");
            assert_eq!(decode_and_verify_client_meta(&golden, secret), Some(meta));
        }
    }
}
