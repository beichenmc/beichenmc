//! HAProxy PROXY protocol v1 (text) and v2 (binary) header parser.
//!
//! When `[advanced] haproxy-protocol = true`, reads the PROXY header before the
//! Minecraft handshake so `beichenmc-proxy` sees the real client IP behind edge relays.
//! Distinguishes HAProxy v2 `LOCAL` (`0x20`) health-check probes (`check-send-proxy`)
//! so frequent proxy health checks never trigger per-IP anti-bot rate limits!

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{bail, Result};
use bytes::BytesMut;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

const V2_SIG: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";

/// Decoded HAProxy header metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyHeader {
    pub real_peer: SocketAddr,
    /// `true` for HAProxy v2 `LOCAL` (command `0`) or v1 `PROXY UNKNOWN` health-check probes.
    pub is_local_healthcheck: bool,
}

/// Parse an optional HAProxy v1/v2 header from `stream`, leaving any leftover
/// Minecraft bytes inside `buf` for the frame decoder.
pub async fn read_proxy_protocol(
    stream: &mut TcpStream,
    peer: SocketAddr,
    buf: &mut BytesMut,
) -> Result<ProxyHeader> {
    // Read at least 16 bytes (or until `\r\n` for v1)
    while buf.len() < 16 {
        let n = stream.read_buf(buf).await?;
        if n == 0 {
            bail!("EOF reading HAProxy header");
        }
        if buf.starts_with(b"PROXY ") {
            if let Some(pos) = find_crlf(buf) {
                return parse_v1(buf, pos, peer);
            }
        } else if buf.len() >= 12 && !buf.starts_with(&V2_SIG) && !b"PROXY ".starts_with(buf) {
            bail!("invalid HAProxy protocol header");
        }
    }

    if buf.starts_with(b"PROXY ") {
        loop {
            if let Some(pos) = find_crlf(buf) {
                return parse_v1(buf, pos, peer);
            }
            if buf.len() > 108 {
                bail!("HAProxy v1 header exceeds 107 bytes");
            }
            let n = stream.read_buf(buf).await?;
            if n == 0 {
                bail!("EOF in HAProxy v1 header");
            }
        }
    }

    if buf.starts_with(&V2_SIG) {
        let ver_cmd = buf[12];
        if ver_cmd >> 4 != 2 {
            bail!("unsupported HAProxy v2 version {}", ver_cmd >> 4);
        }
        let fam_proto = buf[13];
        let payload_len = u16::from_be_bytes([buf[14], buf[15]]) as usize;
        let total = 16 + payload_len;
        if total > 4096 {
            bail!("HAProxy v2 header too large ({total} bytes)");
        }
        while buf.len() < total {
            let n = stream.read_buf(buf).await?;
            if n == 0 {
                bail!("EOF in HAProxy v2 payload");
            }
        }
        let hdr = buf.split_to(total);
        let cmd = ver_cmd & 0x0F;
        match cmd {
            0 => {
                // LOCAL command (e.g. HAProxy `check-send-proxy` health check)
                return Ok(ProxyHeader {
                    real_peer: SocketAddr::new(peer.ip().to_canonical(), peer.port()),
                    is_local_healthcheck: true,
                });
            }
            1 => {}
            other => bail!("invalid HAProxy v2 command nibble {other}"),
        }
        let fam = fam_proto >> 4;
        let addr_data = &hdr[16..];
        let real_peer = match fam {
            1 => {
                if addr_data.len() < 12 {
                    bail!("truncated HAProxy v2 IPv4 address block ({} bytes)", addr_data.len());
                }
                let ip = Ipv4Addr::new(addr_data[0], addr_data[1], addr_data[2], addr_data[3]);
                let port = u16::from_be_bytes([addr_data[8], addr_data[9]]);
                SocketAddr::new(IpAddr::V4(ip), port)
            }
            2 => {
                if addr_data.len() < 36 {
                    bail!("truncated HAProxy v2 IPv6 address block ({} bytes)", addr_data.len());
                }
                let octets: [u8; 16] = addr_data[0..16].try_into().unwrap();
                let ip = IpAddr::V6(Ipv6Addr::from(octets)).to_canonical();
                let port = u16::from_be_bytes([addr_data[32], addr_data[33]]);
                SocketAddr::new(ip, port)
            }
            other => bail!("unsupported HAProxy v2 address family {other} for PROXY command"),
        };
        return Ok(ProxyHeader {
            real_peer,
            is_local_healthcheck: false,
        });
    }

    bail!("unrecognized HAProxy header")
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

fn parse_v1(buf: &mut BytesMut, crlf_pos: usize, peer: SocketAddr) -> Result<ProxyHeader> {
    let line_bytes = buf.split_to(crlf_pos + 2);
    let line = std::str::from_utf8(&line_bytes[..crlf_pos])?;
    let parts: Vec<&str> = line.split(' ').collect();
    if parts.len() >= 2 && parts[1] == "UNKNOWN" {
        return Ok(ProxyHeader {
            real_peer: SocketAddr::new(peer.ip().to_canonical(), peer.port()),
            is_local_healthcheck: true,
        });
    }
    if parts.len() != 6 {
        bail!("malformed HAProxy v1 line: {line:?}");
    }
    let ip: IpAddr = match parts[1] {
        "TCP4" => IpAddr::V4(parts[2].parse::<Ipv4Addr>()?),
        "TCP6" => IpAddr::V6(parts[2].parse::<Ipv6Addr>()?).to_canonical(),
        other => bail!("unsupported HAProxy v1 protocol {other:?}"),
    };
    let port: u16 = parts[4].parse()?;
    Ok(ProxyHeader {
        real_peer: SocketAddr::new(ip, port),
        is_local_healthcheck: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn parses_haproxy_v1_v2_and_local_healthcheck() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // v1 PROXY test
        let t1 = tokio::spawn(async move {
            let mut c = TcpStream::connect(addr).await.unwrap();
            c.write_all(b"PROXY TCP4 203.0.113.42 10.0.0.1 54321 25565\r\nNEXT")
                .await
                .unwrap();
        });
        let (mut s, peer) = listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        let hdr = read_proxy_protocol(&mut s, peer, &mut buf).await.unwrap();
        assert_eq!(hdr.real_peer, "203.0.113.42:54321".parse::<SocketAddr>().unwrap());
        assert!(!hdr.is_local_healthcheck);
        assert_eq!(&buf[..], b"NEXT");
        t1.await.unwrap();

        // v2 PROXY test
        let t2 = tokio::spawn(async move {
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&V2_SIG);
            pkt.push(0x21); // v2 PROXY
            pkt.push(0x11); // AF_INET + STREAM
            pkt.extend_from_slice(&12u16.to_be_bytes());
            pkt.extend_from_slice(&[198, 51, 100, 7]);
            pkt.extend_from_slice(&[127, 0, 0, 1]);
            pkt.extend_from_slice(&40000u16.to_be_bytes());
            pkt.extend_from_slice(&25577u16.to_be_bytes());
            pkt.extend_from_slice(b"MC");
            c.write_all(&pkt).await.unwrap();
        });
        let (mut s2, peer2) = listener.accept().await.unwrap();
        let mut buf2 = BytesMut::new();
        let hdr2 = read_proxy_protocol(&mut s2, peer2, &mut buf2).await.unwrap();
        assert_eq!(hdr2.real_peer, "198.51.100.7:40000".parse::<SocketAddr>().unwrap());
        assert!(!hdr2.is_local_healthcheck);
        assert_eq!(&buf2[..], b"MC");
        t2.await.unwrap();

        // v2 LOCAL healthcheck test (`check-send-proxy`)
        let t3 = tokio::spawn(async move {
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&V2_SIG);
            pkt.push(0x20); // v2 LOCAL
            pkt.push(0x00); // UNSPEC
            pkt.extend_from_slice(&0u16.to_be_bytes());
            c.write_all(&pkt).await.unwrap();
        });
        let (mut s3, peer3) = listener.accept().await.unwrap();
        let mut buf3 = BytesMut::new();
        let hdr3 = read_proxy_protocol(&mut s3, peer3, &mut buf3).await.unwrap();
        assert!(hdr3.is_local_healthcheck);
        t3.await.unwrap();

        // v2 invalid command nibble (0x22) -> rejected
        let t4 = tokio::spawn(async move {
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&V2_SIG);
            pkt.push(0x22);
            pkt.push(0x11);
            pkt.extend_from_slice(&12u16.to_be_bytes());
            pkt.extend_from_slice(&[0u8; 12]);
            let _ = c.write_all(&pkt).await;
        });
        let (mut s4, peer4) = listener.accept().await.unwrap();
        let mut buf4 = BytesMut::new();
        assert!(read_proxy_protocol(&mut s4, peer4, &mut buf4).await.is_err());
        t4.await.unwrap();

        // v2 PROXY with AF_UNSPEC (0x00) -> rejected (no silent fallback to proxy peer!)
        let t5 = tokio::spawn(async move {
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&V2_SIG);
            pkt.push(0x21);
            pkt.push(0x00);
            pkt.extend_from_slice(&0u16.to_be_bytes());
            let _ = c.write_all(&pkt).await;
        });
        let (mut s5, peer5) = listener.accept().await.unwrap();
        let mut buf5 = BytesMut::new();
        assert!(read_proxy_protocol(&mut s5, peer5, &mut buf5).await.is_err());
        t5.await.unwrap();

        // v2 IPv4-mapped IPv6 (`::ffff:198.51.100.8`) -> canonicalized to IPv4
        let t6 = tokio::spawn(async move {
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&V2_SIG);
            pkt.push(0x21);
            pkt.push(0x21); // AF_INET6 + STREAM
            pkt.extend_from_slice(&36u16.to_be_bytes());
            let mapped: Ipv6Addr = "::ffff:198.51.100.8".parse().unwrap();
            pkt.extend_from_slice(&mapped.octets());
            pkt.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
            pkt.extend_from_slice(&44444u16.to_be_bytes());
            pkt.extend_from_slice(&25577u16.to_be_bytes());
            let _ = c.write_all(&pkt).await;
        });
        let (mut s6, peer6) = listener.accept().await.unwrap();
        let mut buf6 = BytesMut::new();
        let hdr6 = read_proxy_protocol(&mut s6, peer6, &mut buf6).await.unwrap();
        assert_eq!(hdr6.real_peer, "198.51.100.8:44444".parse::<SocketAddr>().unwrap());
        t6.await.unwrap();
    }
}
