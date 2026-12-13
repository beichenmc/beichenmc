//! Process-isolated proxy for the fleet harness.
//!
//! The parent dispatches into this module two ways:
//! - child process: `fleet proxy CASE N BACKEND_ADDR` → [`serve`]. `Proxy::start`
//!   passes the dummy `idle 1` (it has no case/count of its own; the parent's
//!   `main` validates them before dispatching to `serve(backend)`).
//! - parent process: [`Proxy`] spawns `current_exe`, owns the child's
//!   stdin/stdout handshake and every timeout, and reaps it on all paths.
//!
//! Wire protocol (one line per message, either direction):
//! `LISTEN <addr>` (child→parent, once at boot), `BEGIN`/`BEGIN_OK`,
//! `FINISH`/`RESULT <json>`, `QUIT`. Stray child stdout lines (e.g. a
//! `println!` from proxy code) are skipped by the parent's expectations.
//! Child stderr stays inherited for diagnostics; only stdout is protocol.
//!
//! Metric separation: [`Proxy::finish`] reports proxy-leg counters from the
//! real `RunningProxy` state plus this process's wall/CPU/RSS. Backend-leg
//! wire bytes are the parent's to measure from the server connections
//! (`backend_s2c_bytes` in `fleet.rs`); they are never recomputed here.
//! The optional cache snapshot includes the join and warmup, so misses
//! that populated the first measured hits aren't lost.
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const START_TIMEOUT: Duration = Duration::from_secs(30);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);
const KILL_GRACE: Duration = Duration::from_secs(5);

/// One-line command to the child process over its stdin.
fn write_line(stdin: &mut ChildStdin, line: &str) -> Result<()> {
    writeln!(stdin, "{line}").context("writing to proxy child stdin")?;
    stdin.flush().context("flushing proxy child stdin")
}

/// Poll `child` until it exits or `timeout` passes, then SIGKILL it and wait
/// (bounded, then a blocking `wait` as last resort so it is never orphaned).
fn wait_bounded(child: &mut Child, timeout: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().context("polling proxy child")? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let deadline = Instant::now() + KILL_GRACE;
    loop {
        if let Some(status) = child.try_wait().context("polling killed proxy child")? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return child.wait().context("waiting for killed proxy child");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Parent-side handle to the isolated proxy child process.
pub struct Proxy {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    addr: SocketAddr,
}

impl Proxy {
    /// Spawn `current_exe proxy idle 1 <backend>` and await its `LISTEN` line.
    pub fn start(backend: SocketAddr) -> Result<Self> {
        ensure!(backend.ip().is_loopback(), "proxy backend must be loopback");
        let exe = std::env::current_exe().context("locating fleet executable")?;
        let mut child = Command::new(exe)
            .args(["proxy", "idle", "1", &backend.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("spawning proxy child")?;
        let stdin = child.stdin.take().context("proxy child stdin missing")?;
        let stdout: ChildStdout = child.stdout.take().context("proxy child stdout missing")?;
        // One reader thread owns the pipe for the child's whole life; the
        // parent awaits lines with `recv_timeout` instead of blocking reads.
        let (tx, lines) = channel::<String>();
        std::thread::Builder::new()
            .name("proxy-child-io".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if tx.send(line.trim_end_matches(['\r', '\n']).to_owned()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .context("spawning proxy child io thread")?;
        let mut proxy = Self {
            child: Some(child),
            stdin: Some(stdin),
            lines,
            addr: "127.0.0.1:0".parse()?,
        };
        let line = proxy.expect("LISTEN", START_TIMEOUT)?;
        let addr: SocketAddr = line
            .split_whitespace()
            .nth(1)
            .context("proxy child LISTEN line has no address")?
            .parse()
            .context("parsing proxy child LISTEN address")?;
        ensure!(addr.ip().is_loopback(), "proxy child bound non-loopback {addr}");
        proxy.addr = addr;
        Ok(proxy)
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Open the measurement window in the child (counter snapshot + alloc reset).
    pub fn begin(&mut self) -> Result<()> {
        self.send("BEGIN")?;
        self.expect("BEGIN_OK", COMMAND_TIMEOUT)?;
        Ok(())
    }

    /// Close the window and return the child's metrics JSON object.
    pub fn finish(&mut self) -> Result<serde_json::Value> {
        self.send("FINISH")?;
        let line = self.expect("RESULT", COMMAND_TIMEOUT)?;
        let value: serde_json::Value =
            serde_json::from_str(line["RESULT".len()..].trim()).context("parsing proxy RESULT")?;
        ensure!(value.is_object(), "proxy RESULT is not a JSON object");
        Ok(value)
    }

    /// Send `QUIT`, drop stdin (EOF also ends the child), and reap it within
    /// [`SHUTDOWN_TIMEOUT`] (SIGKILL past that). Errors if it exits non-zero.
    pub fn shutdown(mut self) -> Result<()> {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = writeln!(stdin, "QUIT");
            let _ = stdin.flush();
        }
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let status = wait_bounded(&mut child, SHUTDOWN_TIMEOUT)?;
        ensure!(status.success(), "proxy child exited with {status}");
        Ok(())
    }

    fn send(&mut self, line: &str) -> Result<()> {
        let stdin = self.stdin.as_mut().context("proxy child stdin closed")?;
        write_line(stdin, line).with_context(|| format!("sending {line} to proxy child ({})", self.status_note()))
    }

    /// Await the next line starting with `prefix`, skipping stray lines.
    fn expect(&mut self, prefix: &str, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(
                !remaining.is_zero(),
                "timed out awaiting proxy child {prefix} ({})",
                self.status_note()
            );
            let line = self.lines.recv_timeout(remaining).map_err(|e| {
                anyhow::anyhow!("proxy child {prefix} read failed ({e}; {})", self.status_note())
            })?;
            if line.starts_with(prefix) {
                return Ok(line);
            }
        }
    }

    fn status_note(&mut self) -> String {
        match self.child.as_mut().map(|c| c.try_wait()) {
            Some(Ok(Some(status))) => format!("child exited: {status}"),
            Some(Ok(None)) => "child still running".into(),
            Some(Err(e)) => format!("child status unknown: {e}"),
            None => "child already reaped".into(),
        }
    }
}

impl Drop for Proxy {
    /// Error paths must never orphan the child: SIGKILL and reap, bounded.
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = wait_bounded(&mut child, KILL_GRACE);
        }
    }
}

/// Cumulative counters mirrored from `RunningProxy.state.metrics`.
#[derive(Clone, Copy)]
struct Snapshot {
    connections_accepted: u64,
    status_pings: u64,
    logins_succeeded: u64,
    packets_passthrough: u64,
    packets_translated: u64,
    server_switches: u64,
}

fn snapshot(proxy: &beichen_proxy::RunningProxy) -> Snapshot {
    use std::sync::atomic::Ordering::Relaxed;
    let m = &proxy.state.metrics;
    Snapshot {
        connections_accepted: m.connections_accepted.load(Relaxed),
        status_pings: m.status_pings.load(Relaxed),
        logins_succeeded: m.logins_succeeded.load(Relaxed),
        packets_passthrough: m.packets_passthrough.load(Relaxed),
        packets_translated: m.packets_translated.load(Relaxed),
        server_switches: m.server_switches.load(Relaxed),
    }
}

struct Window {
    started: Instant,
    cpu_s: f64,
    base: Snapshot,
}

impl Window {
    fn new(proxy: &beichen_proxy::RunningProxy) -> Result<Self> {
        Ok(Self {
            started: Instant::now(),
            cpu_s: super::cpu_seconds()?,
            base: snapshot(proxy),
        })
    }
}

#[cfg(target_os = "linux")]
fn rss_kib() -> Result<u64> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .context("no VmRSS in /proc/self/status")?
        .parse()
        .context("parsing VmRSS")
}

#[cfg(not(target_os = "linux"))]
fn rss_kib() -> Result<u64> {
    bail!("fleet requires Linux process clocks and /proc")
}

fn finish_value(proxy: &beichen_proxy::RunningProxy, window: &Window) -> Result<serde_json::Value> {
    let wall_s = window.started.elapsed().as_secs_f64();
    let cpu_s = (super::cpu_seconds()? - window.cpu_s).max(0.0);
    let now = snapshot(proxy);
    let delta = |now: u64, base: u64| now.saturating_sub(base);
    let value = json!({
        "wall_s": wall_s,
        "cpu_s": cpu_s,
        "cpu_cores": if wall_s > 0.0 { cpu_s / wall_s } else { 0.0 },
        "rss_kib": rss_kib()?,
        "connections_accepted": delta(now.connections_accepted, window.base.connections_accepted),
        "status_pings": delta(now.status_pings, window.base.status_pings),
        "logins_succeeded": delta(now.logins_succeeded, window.base.logins_succeeded),
        "packets_passthrough": delta(now.packets_passthrough, window.base.packets_passthrough),
        "packets_translated": delta(now.packets_translated, window.base.packets_translated),
        "server_switches": delta(now.server_switches, window.base.server_switches),
    });
    #[cfg(any(feature = "fleet-cache-stats", feature = "fleet-alloc"))]
    let mut value = value;
    #[cfg(feature = "fleet-cache-stats")]
    {
        let mut cache = serde_json::Map::new();
        for (name, count) in proxy.state.fleet_cache_stats() {
            cache.insert(name.to_owned(), json!(count));
        }
        value["cache"] = serde_json::Value::Object(cache);
    }
    #[cfg(feature = "fleet-alloc")]
    {
        let (allocations, allocated_bytes) = super::alloc::take();
        value["allocations"] = json!(allocations);
        value["allocated_bytes"] = json!(allocated_bytes);
    }
    Ok(value)
}

/// Child-process entry: start the real proxy against `backend` and serve the
/// parent protocol until `QUIT`/EOF, then shut the proxy down.
pub fn serve(backend: SocketAddr) -> Result<()> {
    ensure!(backend.ip().is_loopback(), "proxy backend must be loopback");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let proxy = rt.block_on(beichen_proxy::RunningProxy::start(
        super::local_proxy::config(backend, 256),
        None,
    ))?;
    let mut window = Window::new(&proxy)?;
    super::send(&format!("LISTEN {}", proxy.local_addr))?;
    let stdin = BufReader::new(std::io::stdin());
    for line in stdin.lines() {
        match line?.trim() {
            "" => continue,
            "BEGIN" => {
                window = Window::new(&proxy)?;
                #[cfg(feature = "fleet-alloc")]
                super::alloc::reset();
                super::send("BEGIN_OK")?;
            }
            "FINISH" => {
                let value = finish_value(&proxy, &window)?;
                super::send(&format!("RESULT {value}"))?;
            }
            "QUIT" | "DONE" => break,
            other => bail!("unknown proxy child command {other:?}"),
        }
    }
    rt.block_on(proxy.shutdown());
    Ok(())
}
