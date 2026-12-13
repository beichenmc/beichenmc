//! Prometheus text exposition (`0.0.4`), JSON snapshot rendering, and a zero-dependency
//! `127.0.0.1` HTTP `/metrics` & `/telemetry.json` scrape server.

use crate::engine::{TelemetryEngine, TelemetrySnapshot};
use crate::histogram::HistogramSnapshot;
use crate::kernel::NoisyNeighborVerdict;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;
use std::thread::{self, JoinHandle};
use std::time::Duration;

fn escape_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

fn write_hist_quantiles(out: &mut String, metric: &str, labels: Option<&str>, h: &HistogramSnapshot) {
    let prefix = match labels {
        Some(l) => format!("{l},"),
        None => String::new(),
    };
    let _ = writeln!(out, "{metric}{{{prefix}quantile=\"0.5\"}} {:.2}", h.p50);
    let _ = writeln!(out, "{metric}{{{prefix}quantile=\"0.9\"}} {:.2}", h.p90);
    let _ = writeln!(out, "{metric}{{{prefix}quantile=\"0.95\"}} {:.2}", h.p95);
    let _ = writeln!(out, "{metric}{{{prefix}quantile=\"0.99\"}} {:.2}", h.p99);
    let _ = writeln!(out, "{metric}{{{prefix}quantile=\"0.999\"}} {:.2}", h.p999);
    match labels {
        Some(l) => {
            let _ = writeln!(out, "{metric}_count{{{l}}} {}", h.count);
            let _ = writeln!(out, "{metric}_sum{{{l}}} {}", h.sum);
            let _ = writeln!(out, "{metric}_max{{{l}}} {}", h.max);
        }
        None => {
            let _ = writeln!(out, "{metric}_count {}", h.count);
            let _ = writeln!(out, "{metric}_sum {}", h.sum);
            let _ = writeln!(out, "{metric}_max {}", h.max);
        }
    }
}

/// Render a [`TelemetrySnapshot`] in Prometheus text exposition format (`0.0.4`).
pub fn render_prometheus(snap: &TelemetrySnapshot) -> String {
    let mut out = String::with_capacity(8192);
    let srv = escape_label(&snap.server_id);
    let mode = escape_label(&snap.gamemode);

    let _ = writeln!(out, "# HELP beichen_server_info Server identity and gamemode.");
    let _ = writeln!(out, "# TYPE beichen_server_info gauge");
    let _ = writeln!(out, "beichen_server_info{{server=\"{srv}\",gamemode=\"{mode}\"}} 1");

    let _ = writeln!(out, "# HELP beichen_tps Estimated server ticks per second.");
    let _ = writeln!(out, "# TYPE beichen_tps gauge");
    let _ = writeln!(out, "beichen_tps {:.3}", snap.tick.estimated_tps);

    let _ = writeln!(out, "# HELP beichen_tick_total Total ticks completed.");
    let _ = writeln!(out, "# TYPE beichen_tick_total counter");
    let _ = writeln!(out, "beichen_tick_total {}", snap.tick.tick_count);

    let _ = writeln!(out, "# HELP beichen_tick_over_budget_total Ticks exceeding the tick budget.");
    let _ = writeln!(out, "# TYPE beichen_tick_over_budget_total counter");
    let _ = writeln!(out, "beichen_tick_over_budget_total {}", snap.tick.over_budget_ticks);

    let _ = writeln!(out, "# HELP beichen_tick_duration_ns Active tick duration quantiles in nanoseconds.");
    let _ = writeln!(out, "# TYPE beichen_tick_duration_ns summary");
    write_hist_quantiles(&mut out, "beichen_tick_duration_ns", None, &snap.tick.total_ns);

    let _ = writeln!(out, "# HELP beichen_tick_phase_duration_ns Per-phase tick duration quantiles in nanoseconds.");
    let _ = writeln!(out, "# TYPE beichen_tick_phase_duration_ns summary");
    for p in &snap.tick.phases {
        let lbl = format!("phase=\"{}\"", escape_label(p.phase));
        write_hist_quantiles(&mut out, "beichen_tick_phase_duration_ns", Some(&lbl), &p.histogram_ns);
    }

    let _ = writeln!(out, "# HELP beichen_plugin_cpu_ns_total Cumulative CPU nanoseconds per WASM plugin.");
    let _ = writeln!(out, "# TYPE beichen_plugin_cpu_ns_total counter");
    for pl in &snap.plugins {
        let _ = writeln!(out, "beichen_plugin_cpu_ns_total{{plugin=\"{}\"}} {}", escape_label(&pl.name), pl.total_cpu_ns);
    }

    let _ = writeln!(out, "# HELP beichen_plugin_fuel_total Cumulative Wasmtime fuel consumed per plugin.");
    let _ = writeln!(out, "# TYPE beichen_plugin_fuel_total counter");
    for pl in &snap.plugins {
        let _ = writeln!(out, "beichen_plugin_fuel_total{{plugin=\"{}\"}} {}", escape_label(&pl.name), pl.total_fuel);
    }

    let _ = writeln!(out, "# HELP beichen_plugin_cpu_ns_max Peak single-tick CPU nanoseconds per plugin.");
    let _ = writeln!(out, "# TYPE beichen_plugin_cpu_ns_max gauge");
    for pl in &snap.plugins {
        let _ = writeln!(out, "beichen_plugin_cpu_ns_max{{plugin=\"{}\"}} {}", escape_label(&pl.name), pl.max_cpu_ns);
    }

    let _ = writeln!(out, "# HELP beichen_net_connections Active tracked player connections.");
    let _ = writeln!(out, "# TYPE beichen_net_connections gauge");
    let _ = writeln!(out, "beichen_net_connections {}", snap.network.active_connections);

    let _ = writeln!(out, "# HELP beichen_net_retransmits_total Total TCP retransmits across tracked connections.");
    let _ = writeln!(out, "# TYPE beichen_net_retransmits_total counter");
    let _ = writeln!(out, "beichen_net_retransmits_total {}", snap.network.total_retransmits);

    let _ = writeln!(out, "# HELP beichen_net_tcp_rtt_us Kernel TCP_INFO RTT quantiles in microseconds.");
    let _ = writeln!(out, "# TYPE beichen_net_tcp_rtt_us summary");
    write_hist_quantiles(&mut out, "beichen_net_tcp_rtt_us", None, &snap.network.tcp_rtt_us);

    let _ = writeln!(out, "# HELP beichen_net_pong_vs_tcp_abs_delta_us Absolute Pong-vs-TCP RTT delta in microseconds.");
    let _ = writeln!(out, "# TYPE beichen_net_pong_vs_tcp_abs_delta_us summary");
    write_hist_quantiles(&mut out, "beichen_net_pong_vs_tcp_abs_delta_us", None, &snap.network.pong_vs_tcp_abs_delta_us);

    let _ = writeln!(out, "# HELP beichen_net_packet_phase_offset_abs_us Packet-to-tick phase offset magnitude in microseconds.");
    let _ = writeln!(out, "# TYPE beichen_net_packet_phase_offset_abs_us summary");
    write_hist_quantiles(
        &mut out,
        "beichen_net_packet_phase_offset_abs_us",
        None,
        &snap.network.packet_phase_offset_abs_us,
    );

    let k = &snap.kernel;
    let _ = writeln!(out, "# HELP beichen_kernel_rss_bytes Process resident set size in bytes.");
    let _ = writeln!(out, "# TYPE beichen_kernel_rss_bytes gauge");
    let _ = writeln!(out, "beichen_kernel_rss_bytes {}", k.current.status.vm_rss_bytes);
    let _ = writeln!(out, "beichen_kernel_rss_anon_bytes {}", k.current.status.rss_anon_bytes);
    let _ = writeln!(out, "beichen_kernel_rss_file_bytes {}", k.current.status.rss_file_bytes);
    let _ = writeln!(out, "beichen_kernel_swap_bytes {}", k.current.status.vm_swap_bytes);

    let _ = writeln!(out, "# HELP beichen_kernel_runqueue_wait_ns_delta Run-queue wait time in the last sample interval.");
    let _ = writeln!(out, "# TYPE beichen_kernel_runqueue_wait_ns_delta gauge");
    let _ = writeln!(out, "beichen_kernel_runqueue_wait_ns_delta {}", k.delta_runqueue_wait_ns);
    let _ = writeln!(
        out,
        "beichen_kernel_involuntary_ctxt_switches_delta {}",
        k.delta_involuntary_ctxt_switches
    );

    let _ = writeln!(out, "# HELP beichen_kernel_noisy_neighbor_verdict One-hot noisy-neighbor classification.");
    let _ = writeln!(out, "# TYPE beichen_kernel_noisy_neighbor_verdict gauge");
    for v in [
        NoisyNeighborVerdict::Healthy,
        NoisyNeighborVerdict::EngineOrPluginBound,
        NoisyNeighborVerdict::HostCpuStealContention,
        NoisyNeighborVerdict::MemorySwapPressure,
    ] {
        let val = if k.verdict == v { 1 } else { 0 };
        let _ = writeln!(out, "beichen_kernel_noisy_neighbor_verdict{{verdict=\"{}\"}} {val}", v.as_str());
    }

    let hr = &snap.hot_restart;
    let _ = writeln!(out, "# HELP beichen_hot_restart_total Total zero-drop hot-restart outcomes.");
    let _ = writeln!(out, "# TYPE beichen_hot_restart_total counter");
    let _ = writeln!(out, "beichen_hot_restart_total{{outcome=\"success\"}} {}", hr.success_total);
    let _ = writeln!(out, "beichen_hot_restart_total{{outcome=\"aborted\"}} {}", hr.aborted_total);
    let _ = writeln!(out, "beichen_hot_restart_total{{outcome=\"failed\"}} {}", hr.failed_total);

    let _ = writeln!(out, "# HELP beichen_hot_restart_last_duration_ms Most recent hot-restart freeze duration in milliseconds.");
    let _ = writeln!(out, "# TYPE beichen_hot_restart_last_duration_ms gauge");
    let _ = writeln!(out, "beichen_hot_restart_last_duration_ms {}", hr.last_duration_ms);

    let _ = writeln!(out, "# HELP beichen_hot_restart_duration_ms Hot-restart freeze duration quantiles in milliseconds.");
    let _ = writeln!(out, "# TYPE beichen_hot_restart_duration_ms summary");
    write_hist_quantiles(&mut out, "beichen_hot_restart_duration_ms", None, &hr.duration_ms);

    let _ = writeln!(out, "# HELP beichen_hot_restart_last_adopted_players Live players adopted on the most recent hot restart.");
    let _ = writeln!(out, "# TYPE beichen_hot_restart_last_adopted_players gauge");
    let _ = writeln!(out, "beichen_hot_restart_last_adopted_players {}", hr.last_adopted_players);

    let _ = writeln!(out, "# HELP beichen_hot_restart_last_preserved_entities Live non-player entities preserved via Tier 2 memfd.");
    let _ = writeln!(out, "# TYPE beichen_hot_restart_last_preserved_entities gauge");
    let _ = writeln!(out, "beichen_hot_restart_last_preserved_entities {}", hr.last_preserved_entities);

    let _ = writeln!(out, "# HELP beichen_hot_restart_generation Current worker generation number.");
    let _ = writeln!(out, "# TYPE beichen_hot_restart_generation gauge");
    let _ = writeln!(out, "beichen_hot_restart_generation {}", hr.generation);

    out
}

/// Lightweight `127.0.0.1` HTTP scrape endpoint serving `/metrics`, `/telemetry.json`, and `/healthz`.
pub struct MetricsHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MetricsHttpServer {
    /// Bind to `127.0.0.1:<port>` (pass `0` for an ephemeral port) and start serving on a background thread.
    pub fn bind_loopback(port: u16, engine: Arc<TelemetryEngine>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        let handle = thread::Builder::new()
            .name("beichen-telemetry-http".into())
            .spawn(move || serve_loop(listener, stop_bg, engine))?;

        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for MetricsHttpServer {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

const MAX_CONCURRENT_HTTP: usize = 16;
const MAX_HTTP_HEADER_BYTES: usize = 4096;

struct ActiveGuard(Arc<AtomicUsize>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn serve_loop(listener: TcpListener, stop: Arc<AtomicBool>, engine: Arc<TelemetryEngine>) {
    let active = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                // Atomically reserve a concurrency slot so slow HTTP clients cannot stall /metrics.
                let mut cur = active.load(Ordering::Acquire);
                let mut reserved = false;
                while cur < MAX_CONCURRENT_HTTP {
                    match active.compare_exchange_weak(
                        cur,
                        cur + 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => {
                            reserved = true;
                            break;
                        }
                        Err(actual) => cur = actual,
                    }
                }
                if !reserved {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                    write_response(
                        &mut stream,
                        "503 Service Unavailable",
                        "text/plain; charset=utf-8",
                        b"too many concurrent telemetry requests\n",
                    );
                    continue;
                }
                let guard = ActiveGuard(active.clone());
                let eng = engine.clone();
                if thread::Builder::new()
                    .name("beichen-telemetry-req".into())
                    .spawn(move || {
                        let _guard = guard;
                        handle_client(stream, &eng);
                    })
                    .is_err()
                {
                    // Guard drops automatically and releases the slot.
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
}

fn handle_client(mut stream: TcpStream, engine: &TelemetryEngine) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut req = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        let _ = stream.set_read_timeout(Some(rem));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if req.len() + n > MAX_HTTP_HEADER_BYTES {
                    write_response(
                        &mut stream,
                        "431 Request Header Fields Too Large",
                        "text/plain; charset=utf-8",
                        b"request headers too large\n",
                    );
                    return;
                }
                req.extend_from_slice(&chunk[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n")
                    || req.windows(2).any(|w| w == b"\n\n")
                {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if !req.is_empty() && req.contains(&b'\n') {
                    break;
                }
                return;
            }
            Err(_) => return,
        }
    }
    if req.is_empty() {
        return;
    }
    let req_str = String::from_utf8_lossy(&req);
    let first_line = req_str.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/");

    if method != "GET" {
        write_response(&mut stream, "405 Method Not Allowed", "text/plain; charset=utf-8", b"method not allowed\n");
        return;
    }

    match path {
        "/metrics" => {
            let body = engine.render_prometheus();
            write_response(
                &mut stream,
                "200 OK",
                "text/plain; version=0.0.4; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/telemetry.json" => {
            let body = engine.snapshot_json(true);
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        "/healthz" => {
            write_response(&mut stream, "200 OK", "text/plain; charset=utf-8", b"ok\n");
        }
        _ => {
            write_response(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"not found\n");
        }
    }
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}


#[cfg(test)]
mod security_tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn slow_client_does_not_block_healthz_and_oversized_headers_return_431() {
        let engine = Arc::new(TelemetryEngine::new("test-node", "proxy"));
        let srv = MetricsHttpServer::bind_loopback(0, engine).unwrap();
        let addr = srv.local_addr();

        // 1. Open a slow client that sends nothing and holds the socket open.
        let _slow = TcpStream::connect(addr).unwrap();

        // 2. A second client must get /healthz immediately without waiting 2s!
        let start = Instant::now();
        let mut fast = TcpStream::connect(addr).unwrap();
        fast.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        fast.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        fast.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("200 OK"), "resp={resp}");
        assert!(
            start.elapsed() < Duration::from_millis(800),
            "slow client blocked concurrent /healthz ({:?})",
            start.elapsed()
        );

        // 3. Oversized request header must be rejected with 431.
        let mut big = TcpStream::connect(addr).unwrap();
        big.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut payload = b"GET /healthz HTTP/1.1\r\nX-Pad: ".to_vec();
        payload.extend(std::iter::repeat_n(b'A', MAX_HTTP_HEADER_BYTES + 256));
        payload.extend_from_slice(b"\r\n\r\n");
        let _ = big.write_all(&payload);
        let mut resp431 = String::new();
        let _ = big.read_to_string(&mut resp431);
        assert!(resp431.contains("431"), "expected 431, got {resp431}");

        srv.shutdown();
    }

    #[test]
    fn hot_restart_metrics_render_in_prometheus() {
        let engine = TelemetryEngine::new("node-01", "vanilla");
        engine.hot_restart().record_success(3, 94, 42, 310);
        engine.hot_restart().record_aborted();
        let text = engine.render_prometheus();
        assert!(text.contains("beichen_hot_restart_total{outcome=\"success\"} 1"));
        assert!(text.contains("beichen_hot_restart_total{outcome=\"aborted\"} 1"));
        assert!(text.contains("beichen_hot_restart_total{outcome=\"failed\"} 0"));
        assert!(text.contains("beichen_hot_restart_last_duration_ms 94"));
        assert!(text.contains("beichen_hot_restart_last_adopted_players 42"));
        assert!(text.contains("beichen_hot_restart_last_preserved_entities 310"));
        assert!(text.contains("beichen_hot_restart_generation 3"));
    }
}
