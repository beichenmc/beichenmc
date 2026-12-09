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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};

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
