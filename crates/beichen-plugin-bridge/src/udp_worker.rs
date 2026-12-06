//! `beichenmc:udp@0.1.0` — bounded, capability-gated off-tick UDP socket worker
//! for WASM plugins (e.g. proximity voice chat).
//!
//! Security & performance invariants:
//! - Disabled by default: a plugin manifest must explicitly list matching
//!   `[egress] allow-udp-bind = [...]` entries (`"ip:port"`, `"0.0.0.0:*"`,
//!   `"*:25567"`, or `"*"`).
//! - Hard caps: at most 4 bound sockets per plugin, 2048 B max datagram,
//!   bounded 2048-packet receive ring (excess dropped off-tick on flood), and
//!   bounded 4096-packet outbound `sync_channel` (`try_send` never blocks the
//!   tick thread).
//! - Clean teardown: `close` and `Drop` signal receiver threads and drop the
//!   sender channel so OS ports release immediately on disable/reload/stop.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use std::sync::Mutex;

const MAX_SOCKETS_PER_PLUGIN: usize = 4;
const MAX_DATAGRAM_BYTES: usize = 2048;
const RECV_RING_CAP: usize = 2048;
const SEND_QUEUE_CAP: usize = 4096;
const RECV_POLL_TIMEOUT: Duration = Duration::from_millis(50);

/// One UDP datagram exchanged between a plugin and a remote peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UdpDatagram {
    pub peer: String,
    pub data: Vec<u8>,
}

struct BoundSocket {
    stop: Arc<AtomicBool>,
    allow_loopback_peers: bool,
    recv_ring: Arc<Mutex<VecDeque<UdpDatagram>>>,
    send_tx: Option<SyncSender<(SocketAddr, Vec<u8>)>>,
    recv_thread: Option<JoinHandle<()>>,
    send_thread: Option<JoinHandle<()>>,
}

impl BoundSocket {
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.send_tx.take();
        if let Some(h) = self.send_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.recv_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for BoundSocket {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Per-plugin registry of off-tick host UDP sockets (owned by `PluginState`).
#[derive(Default)]
pub struct UdpEgress {
    next_handle: AtomicU64,
    sockets: HashMap<u64, BoundSocket>,
}

/// Check whether `addr` is permitted by at least one `[egress] allow-udp-bind` rule.
///
/// Supported forms:
/// - `"*"` — any bind address and port
/// - `"<ip>:*"` (e.g. `"0.0.0.0:*"`, `"127.0.0.1:*"`, `"[::]:*"`) — exact IP, any port
/// - `"*:<port>"` (e.g. `"*:25567"`) — any IP, exact port
/// - `"<ip>:<port>"` (e.g. `"0.0.0.0:25567"`, `"127.0.0.1:0"`) — exact match
pub fn bind_allowed(addr: SocketAddr, allow: &[String]) -> bool {
    for raw in allow {
        let rule = raw.trim();
        if rule.is_empty() {
            continue;
        }
        if rule == "*" {
            return true;
        }
        if let Some(port_str) = rule.strip_prefix("*:") {
            if port_str == "*" {
                return true;
            }
            if let Ok(port) = port_str.parse::<u16>() {
                if addr.port() == port {
                    return true;
                }
            }
            continue;
        }
        if let Some(ip_str) = rule.strip_suffix(":*") {
            let clean = ip_str.trim_start_matches('[').trim_end_matches(']');
            if let Ok(ip) = clean.parse::<IpAddr>() {
                if addr.ip() == ip {
                    return true;
                }
            }
            continue;
        }
        if let Ok(exact) = rule.parse::<SocketAddr>() {
            if exact == addr {
                return true;
            }
        }
    }
    false
}

impl UdpEgress {
    pub fn bind(
        &mut self,
        plugin: &str,
        bind_addr: &str,
        allow: &[String],
    ) -> Result<(u64, String), String> {
        let parsed: SocketAddr = bind_addr
            .trim()
            .parse()
            .map_err(|e| format!("invalid bind address {bind_addr:?}: {e}"))?;
        if !bind_allowed(parsed, allow) {
            return Err(format!(
                "udp bind refused for {parsed}: not permitted by manifest [egress] allow-udp-bind"
            ));
        }
        if self.sockets.len() >= MAX_SOCKETS_PER_PLUGIN {
            return Err(format!(
                "udp socket limit reached (max {MAX_SOCKETS_PER_PLUGIN} per plugin)"
            ));
        }

        let recv_sock = UdpSocket::bind(parsed)
            .map_err(|e| format!("failed to bind UDP {parsed}: {e}"))?;
        let local_addr = recv_sock
            .local_addr()
            .map_err(|e| format!("failed to read local UDP address: {e}"))?;
        recv_sock
            .set_read_timeout(Some(RECV_POLL_TIMEOUT))
            .map_err(|e| format!("failed to set UDP read timeout: {e}"))?;
        let send_sock = recv_sock
            .try_clone()
            .map_err(|e| format!("failed to clone UDP socket: {e}"))?;

        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed) + 1;
        let stop = Arc::new(AtomicBool::new(false));
        let recv_ring = Arc::new(Mutex::new(VecDeque::with_capacity(256)));
        let (send_tx, send_rx) = sync_channel::<(SocketAddr, Vec<u8>)>(SEND_QUEUE_CAP);

        let recv_stop = Arc::clone(&stop);
        let ring_bg = Arc::clone(&recv_ring);
        let recv_name = format!("plugin-udp-rx-{plugin}-{handle}");
        let recv_thread = std::thread::Builder::new()
            .name(recv_name)
            .spawn(move || {
                let mut buf = [0u8; MAX_DATAGRAM_BYTES + 1];
                while !recv_stop.load(Ordering::Relaxed) {
                    match recv_sock.recv_from(&mut buf) {
                        Ok((n, peer)) => {
                            if n == 0 || n > MAX_DATAGRAM_BYTES {
                                continue;
                            }
                            let mut q = ring_bg.lock().unwrap_or_else(|e| e.into_inner());
                            if q.len() >= RECV_RING_CAP {
                                // Drop oldest under flood so fresh audio frames survive.
                                q.pop_front();
                            }
                            q.push_back(UdpDatagram {
                                peer: peer.to_string(),
                                data: buf[..n].to_vec(),
                            });
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => {
                            if recv_stop.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn UDP recv thread: {e}"))?;

        let send_name = format!("plugin-udp-tx-{plugin}-{handle}");
        let send_thread = std::thread::Builder::new()
            .name(send_name)
            .spawn(move || {
                while let Ok((peer, data)) = send_rx.recv() {
                    if data.len() <= MAX_DATAGRAM_BYTES {
                        let _ = send_sock.send_to(&data, peer);
                    }
                }
            })
            .map_err(|e| format!("failed to spawn UDP send thread: {e}"))?;

        self.sockets.insert(
            handle,
            BoundSocket {
                stop,
                allow_loopback_peers: local_addr.ip().is_loopback(),
                recv_ring,
                send_tx: Some(send_tx),
                recv_thread: Some(recv_thread),
                send_thread: Some(send_thread),
            },
        );
        tracing::info!("[{plugin}] udp bound on {local_addr} (handle {handle})");
        Ok((handle, local_addr.to_string()))
    }

    pub fn close(&mut self, handle: u64) {
        if let Some(mut s) = self.sockets.remove(&handle) {
            s.shutdown();
        }
    }

    pub fn recv_batch(&self, handle: u64, max_count: u32) -> Vec<UdpDatagram> {
        let Some(sock) = self.sockets.get(&handle) else {
            return Vec::new();
        };
        let cap = (max_count as usize).min(RECV_RING_CAP);
        if cap == 0 {
            return Vec::new();
        }
        let mut q = sock.recv_ring.lock().unwrap_or_else(|e| e.into_inner());
        let n = q.len().min(cap);
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            if let Some(d) = q.pop_front() {
                out.push(d);
            }
        }
        out
    }

    pub fn send_batch(&self, handle: u64, datagrams: Vec<UdpDatagram>) -> u32 {
        let Some(sock) = self.sockets.get(&handle) else {
            return 0;
        };
        let Some(tx) = sock.send_tx.as_ref() else {
            return 0;
        };
        let mut sent = 0u32;
        for d in datagrams {
            if d.data.is_empty() || d.data.len() > MAX_DATAGRAM_BYTES {
                continue;
            }
            let Ok(peer) = d.peer.parse::<SocketAddr>() else {
                continue;
            };
            if crate::http_worker::is_forbidden_ip(peer.ip())
                && !(sock.allow_loopback_peers && peer.ip().is_loopback())
            {
                continue;
            }
            match tx.try_send((peer, d.data)) {
                Ok(()) => sent += 1,
                Err(TrySendError::Full(_)) => break,
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_rules_enforce_bind_policy() {
        let a: SocketAddr = "0.0.0.0:25567".parse().unwrap();
        let b: SocketAddr = "127.0.0.1:0".parse().unwrap();
        assert!(!bind_allowed(a, &[]));
        assert!(bind_allowed(a, &["0.0.0.0:25567".into()]));
        assert!(!bind_allowed(b, &["0.0.0.0:25567".into()]));
        assert!(bind_allowed(a, &["*:25567".into()]));
        assert!(bind_allowed(b, &["127.0.0.1:*".into()]));
        assert!(bind_allowed(a, &["*".into()]));
    }

    #[test]
    fn udp_egress_loopback_roundtrip_and_close() {
        let mut egress = UdpEgress::default();
        let allow = vec!["127.0.0.1:*".to_string()];
        let (h, bound) = egress.bind("test", "127.0.0.1:0", &allow).expect("bind");
        let client = UdpSocket::bind("127.0.0.1:0").expect("client bind");
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let client_addr = client.local_addr().unwrap().to_string();

        client.send_to(b"hello-udp", &bound).expect("send");
        let mut got = Vec::new();
        for _ in 0..40 {
            got = egress.recv_batch(h, 16);
            if !got.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].peer, client_addr);
        assert_eq!(got[0].data, b"hello-udp");

        let sent = egress.send_batch(
            h,
            vec![UdpDatagram {
                peer: client_addr,
                data: b"pong-udp".to_vec(),
            }],
        );
        assert_eq!(sent, 1);

        let mut buf = [0u8; 64];
        let (n, _) = client.recv_from(&mut buf).expect("recv reply");
        assert_eq!(&buf[..n], b"pong-udp");
        egress.close(h);
    }
}
