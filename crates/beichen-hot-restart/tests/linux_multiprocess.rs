//! Real multi-process Linux/Unix integration test for `beichen-hot-restart`:
//! Re-execs this test binary as mock `--worker` child processes under the real
//! `run_supervisor` loop to verify across separate OS PIDs:
//! 1. Cold start of Worker 1 -> live TCP client connection,
//! 2. 3 consecutive live hot restarts (Worker 1 -> 2 -> 3 -> 4) passing the live
//!    `TcpListener` FD, live client `TcpStream` FD, and `memfd` `HandoffSnapshotV1`
//!    via `SCM_RIGHTS` with zero dropped bytes and zero disconnects,
//! 3. Fail-closed rollback when a standby worker exits before `StandbyReady`
//!    (active worker continues serving the TCP client untouched!),
//! 4. Clean `GracefulStop` propagation.

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod unix_test {

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use beichen_hot_restart::protocol::{
    HANDOFF_SCHEMA_V1, SupervisorToWorker, WorkerToSupervisor,
};
use beichen_hot_restart::snapshot::{
    HandoffSnapshotV1, ServerCoreSnapshot, TickRateSnapshot, UiShadowSnapshot,
};
use beichen_hot_restart::supervisor::{SupervisorConfig, run_supervisor};
use beichen_hot_restart::transport::{
    adopt_inherited_unix_stream, recv_handoff_bundle, recv_msg, send_handoff_bundle, send_msg,
    send_takeover_ack,
};

const TEST_PROTO: i32 = 778;

/// Entry point invoked when `run_supervisor` spawns a mock `--worker` child.
/// Triggered via env var `BEICHEN_MOCK_WORKER=1` so the normal Rust test harness
/// delegates straight into the mock worker before running any tests.
fn run_mock_worker_from_args(args: &[String]) -> i32 {
    let mut control_fd: Option<i32> = None;
    let mut takeover_fd: Option<i32> = None;
    let mut generation: u64 = 1;
    let mut port_file: Option<PathBuf> = None;
    let mut fail_standby = false;
    let mut crash_always = false;
    let mut hang_ticks = false;
    let mut hang_after_first_tick = false;
    let mut slow_standby_ms: u64 = 0;
    let mut slow_takeover_ms: u64 = 0;
    let mut reject_takeover = false;
    let mut spawn_counter_file: Option<PathBuf> = None;
    let mut takeover_started_file: Option<PathBuf> = None;
    // A symlink/copy whose invoked argv[0] contains "bad-upgrade" simulates
    // an upgraded binary that completes takeover, then dies immediately —
    // the supervisor must roll back to the known-good binary cold.
    let bad_upgrade = args.first().is_some_and(|a0| a0.contains("bad-upgrade"));

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--control-fd" => {
                control_fd = args.get(i + 1).and_then(|s| s.parse().ok());
                i += 2;
            }
            "--takeover-fd" => {
                takeover_fd = args.get(i + 1).and_then(|s| s.parse().ok());
                i += 2;
            }
            "--worker-generation" => {
                generation = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(1);
                i += 2;
            }
            "--port-file" => {
                port_file = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--fail-standby" => {
                fail_standby = true;
                i += 1;
            }
            "--crash-always" => {
                crash_always = true;
                i += 1;
            }
            "--hang-ticks" => {
                hang_ticks = true;
                i += 1;
            }
            "--hang-after-first-tick" => {
                hang_after_first_tick = true;
                i += 1;
            }
            "--slow-standby-ms" => {
                slow_standby_ms = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
                i += 2;
            }
            "--slow-takeover-ms" => {
                slow_takeover_ms = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
                i += 2;
            }
            "--reject-takeover" => {
                reject_takeover = true;
                i += 1;
            }
            "--spawn-counter-file" => {
                spawn_counter_file = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--takeover-started-file" => {
                takeover_started_file = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            _ => i += 1,
        }
    }

    if let Some(cf) = &spawn_counter_file {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(cf) {
            let _ = f.write_all(b"x\n");
        }
    }

    if crash_always {
        return 7;
    }

    if fail_standby && takeover_fd.is_some() && generation == 2 {
        // Simulate a bad replacement binary crashing during Standby Boot:
        // only the first standby (gen=2) fails, so a later retry with the
        // same worker_args can succeed (cooldown-expiry phase).
        return 42;
    }

    let ctrl = unsafe { adopt_inherited_unix_stream(control_fd.expect("control-fd")) }
        .expect("adopt control-fd");

    if takeover_fd.is_some() && slow_standby_ms > 0 {
        std::thread::sleep(Duration::from_millis(slow_standby_ms));
    }

    // 1. Signal StandbyReady to Supervisor.
    send_msg(
        &ctrl,
        &WorkerToSupervisor::StandbyReady {
            protocol_version: TEST_PROTO,
            schema_version: HANDOFF_SCHEMA_V1,
            pid: std::process::id(),
        },
        &[],
    )
    .expect("send StandbyReady");

    // 2. Either adopt FDs via takeover-fd or bind fresh listener on 127.0.0.1:0.
    let (listener, mut clients): (TcpListener, HashMap<u64, TcpStream>) =
        if let Some(tfd) = takeover_fd {
            let tsock = unsafe { adopt_inherited_unix_stream(tfd) }.expect("adopt takeover-fd");
            if slow_takeover_ms > 0 {
                // Deterministic synchronization point for tests: the
                // transfer is now in flight (old worker blocked awaiting
                // ack, this worker blocked receiving).
                if let Some(marker) = &takeover_started_file {
                    let _ = std::fs::write(marker, b"takeover-started\n");
                }
                std::thread::sleep(Duration::from_millis(slow_takeover_ms));
            }
            let received = recv_handoff_bundle(&tsock, TEST_PROTO).expect("recv_handoff_bundle");
            if reject_takeover {
                beichen_hot_restart::transport::send_reject(&tsock, "mock rejection during takeover").unwrap();
                let _ = send_msg(
                    &ctrl,
                    &WorkerToSupervisor::HandoffFailed {
                        reason: "mock rejection during takeover".into(),
                    },
                    &[],
                );
                return 1;
            }
            let listener = received.game_listener.expect("game_listener FD");
            let count = received.clients.len();
            send_takeover_ack(&tsock, 5, count).expect("send TakeoverAck");
            send_msg(
                &ctrl,
                &WorkerToSupervisor::TakeoverComplete {
                    generation,
                    elapsed_ms: 5,
                    adopted_players: count,
                },
                &[],
            )
            .expect("send TakeoverComplete");
            if bad_upgrade {
                // Upgraded binary dies right after promotion: the
                // supervisor must roll back to the known-good binary.
                std::thread::sleep(Duration::from_millis(30));
                return 3;
            }
            (listener, received.clients)
        } else {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
            if let Some(pf) = port_file {
                std::fs::write(&pf, listener.local_addr().unwrap().to_string())
                    .expect("write port file");
            }
            send_msg(
                &ctrl,
                &WorkerToSupervisor::LiveReady {
                    generation,
                    pid: std::process::id(),
                },
                &[],
            )
            .expect("send LiveReady");
            (listener, HashMap::new())
        };

    listener.set_nonblocking(true).unwrap();
    ctrl.set_nonblocking(false).unwrap();
    let ctrl_read = ctrl.try_clone().unwrap();
    ctrl_read.set_nonblocking(true).unwrap();

    let mut next_id: u64 = clients.keys().copied().max().unwrap_or(0) + 1;
    let mut read_buf = [0u8; 256];
    let mut tick: u64 = if hang_ticks { 42 } else { 0 };
    let mut hb_counter: u64 = 0;

    loop {
        // Accept any new TCP client.
        if let Ok((stream, _)) = listener.accept() {
            stream.set_nonblocking(true).unwrap();
            let id = next_id;
            next_id += 1;
            clients.insert(id, stream);
        }

        // Echo commands from live TCP clients prefixed with `gen=<generation>:pid=<pid>:`.
        let mut trigger_restart: Option<Option<PathBuf>> = None;
        let mut trigger_stop = false;
        let mut trigger_die = false;
        let ids: Vec<u64> = clients.keys().copied().collect();
        for id in ids {
            let stream = clients.get_mut(&id).unwrap();
            match stream.read(&mut read_buf) {
                Ok(0) => {
                    clients.remove(&id);
                }
                Ok(n) => {
                    let msg = String::from_utf8_lossy(&read_buf[..n]).trim().to_owned();
                    if msg == "PING" {
                        let reply = format!("PONG gen={generation} pid={}\n", std::process::id());
                        stream.write_all(reply.as_bytes()).unwrap();
                    } else if msg == "HOTRESTART" {
                        trigger_restart = Some(None);
                        stream.write_all(b"ARMED\n").unwrap();
                    } else if let Some(path) = msg.strip_prefix("HOTRESTART_BIN ") {
                        trigger_restart = Some(Some(PathBuf::from(path)));
                        stream.write_all(b"ARMED_BAD\n").unwrap();
                    } else if msg == "DIE" {
                        trigger_die = true;
                    } else if msg == "STOP" {
                        trigger_stop = true;
                        stream.write_all(b"BYE\n").unwrap();
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => {
                    clients.remove(&id);
                }
            }
        }

        if let Some(bin_override) = trigger_restart {
            match bin_override {
                Some(path) => {
                    // Legacy frame carrying `binary_override`: the
                    // supervisor must ignore the path entirely (it chooses
                    // the standby binary from trusted config only).
                    let escaped = path
                        .to_string_lossy()
                        .replace('\\', "\\\\")
                        .replace('"', "\\\"");
                    let body = format!(
                        "{{\"RequestHotRestart\":{{\"binary_override\":\"{escaped}\",\"caller\":\"test\"}}}}"
                    );
                    let mut frame = Vec::with_capacity(4 + body.len());
                    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
                    frame.extend_from_slice(body.as_bytes());
                    (&ctrl).write_all(&frame).expect("send legacy RequestHotRestart");
                }
                None => {
                    send_msg(
                        &ctrl,
                        &WorkerToSupervisor::RequestHotRestart {
                            caller: "test".into(),
                        },
                        &[],
                    )
                    .expect("send RequestHotRestart");
                }
            }
        }
        if trigger_stop {
            return 0;
        }
        if trigger_die {
            // Simulate the active worker dying mid-standby-boot.
            return 5;
        }

        // Periodic heartbeat to the supervisor. `tick` advances once per
        // loop iteration unless `--hang-ticks` simulates a wedged tick
        // thread: the counter then freezes at 42 (after a ~1s grace with
        // no heartbeats at all, so the test's first PING lands before the
        // watchdog registers this worker).
        hb_counter += 1;
        if hang_after_first_tick {
            // Tick exactly once, then wedge with the counter frozen at 1
            // while heartbeats keep arriving.
            if tick < 1 {
                tick = 1;
            }
        } else if !hang_ticks {
            tick += 1;
        }
        if hb_counter % 10 == 0 && !(hang_ticks && hb_counter < 200) {
            let _ = send_msg(
                &ctrl,
                &WorkerToSupervisor::Heartbeat {
                    generation,
                    pid: std::process::id(),
                    tick_count: tick,
                    monotonic_ms: 0,
                },
                &[],
            );
        }

        // Poll control socket (non-blocking peek via poll) for Supervisor commands.
        let mut pfd = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&ctrl),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 5) };
        if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            match recv_msg::<SupervisorToWorker>(&ctrl, 1).expect("recv supervisor msg") {
                Some((SupervisorToWorker::GracefulStop, _)) => return 0,
                Some((SupervisorToWorker::HotRestartAborted { reason }, _)) => {
                    // Notify the live client that rollback succeeded without dropping it!
                    for stream in clients.values_mut() {
                        let _ = stream.write_all(format!("ABORTED:{reason}\n").as_bytes());
                    }
                }
                Some((
                    SupervisorToWorker::BeginTakeover {
                        generation: next_gen,
                        trigger_unix_ms,
                    },
                    mut fds,
                )) => {
                    let tsock = std::os::unix::net::UnixStream::from(
                        fds.pop().expect("takeover socketpair FD"),
                    );
                    let snap = HandoffSnapshotV1 {
                        schema_version: HANDOFF_SCHEMA_V1,
                        protocol_version: TEST_PROTO,
                        generation: next_gen,
                        freeze_start_unix_ms: trigger_unix_ms,
                        core: ServerCoreSnapshot {
                            tick_count: generation * 100,
                            next_eid: 10,
                            next_conn_id: next_id,
                            rng_seed: Some(1),
                            rng_base: 1,
                            rng_counter: 0,
                            sound_seed_counter: 0,
                            weather_rain: false,
                            weather_thunder: false,
                            tickrate: TickRateSnapshot {
                                tick_rate: 20.0,
                                frozen: false,
                                sprint_ticks_remaining: 0,
                            },
                        },
                        players: Vec::new(),
                        custom_bossbar_uuids: Vec::new(),
                        ui_shadow: UiShadowSnapshot::default(),
                        hidden_by_default: Vec::new(),
                        tier2_world_overlay: None,
                        plugin_states: Vec::new(),
                    };
                    let client_fds: Vec<(u64, OwnedFd)> = clients
                        .into_iter()
                        .map(|(id, s)| (id, OwnedFd::from(s)))
                        .collect();
                    let transfer = send_handoff_bundle(
                        &tsock,
                        &snap,
                        Some(OwnedFd::from(listener)),
                        None,
                        client_fds,
                    );
                    if reject_takeover {
                        assert!(transfer.is_err(), "rejected transfer must not be acknowledged");
                        // Keep the old worker alive beyond the previous one-second
                        // grace window without any way to consume an abort.
                        std::thread::sleep(Duration::from_millis(1300));
                        return 1;
                    }
                    transfer.expect("send_handoff_bundle");
                    return 0;
                }
                Some((SupervisorToWorker::ConsoleLine(_), _)) => {}
                None => return 0,
            }
        }
    }
}

fn read_line_timeout(stream: &mut TcpStream, timeout: Duration) -> String {
    stream.set_read_timeout(Some(timeout)).unwrap();
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).expect("read line byte");
        if byte[0] == b'\n' {
            break;
        }
        out.push(byte[0]);
    }
    String::from_utf8(out).unwrap()
}

pub fn run_test() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--worker") {
        std::process::exit(run_mock_worker_from_args(&args));
    }

    // Supervisor resilience scenarios first (each runs its own real
    // supervisor thread + OS-process workers, sequentially), then the
    // original multi-restart flow below.
    scenario_crash_loop_budget();
    scenario_hung_tick_watchdog();
    scenario_hung_after_first_tick_budget();
    scenario_upgrade_rollback_to_known_good();
    scenario_legacy_binary_override_rejected();
    scenario_maintenance_refuses_hot_restart();
    scenario_hot_restart_cooldown_bounds_abuse();
    scenario_sigterm_during_standby_boot();
    scenario_worker_death_during_standby_boot();
    scenario_sigterm_during_takeover();
    scenario_sigterm_during_slow_takeover_past_old_grace();
    scenario_takeover_failure_bounded();

    let tmp = std::env::temp_dir().join(format!(
        "beichen-hr-mp-{}.port",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);

    let exe = std::env::current_exe().unwrap();
    let mut sup_cfg = SupervisorConfig::new(
        exe.clone(),
        vec![
            "--port-file".into(),
            tmp.to_string_lossy().into_owned(),
        ],
    );
    sup_cfg.standby_timeout = Duration::from_secs(5);
    sup_cfg.takeover_timeout = Duration::from_secs(5);
    sup_cfg.heartbeat_timeout = Duration::from_secs(5);
    sup_cfg.hot_restart_cooldown = Duration::from_millis(50);

    let sup_thread = std::thread::spawn(move || run_supervisor(sup_cfg));

    // Wait for Worker 1 to write its listening address.
    let deadline = Instant::now() + Duration::from_secs(10);
    let addr: SocketAddr = loop {
        if let Ok(text) = std::fs::read_to_string(&tmp)
            && let Ok(addr) = text.trim().parse::<SocketAddr>()
        {
            break addr;
        }
        assert!(Instant::now() < deadline, "Worker 1 never published its port");
        std::thread::sleep(Duration::from_millis(20));
    };

    // Connect ONE live TCP client and keep it open across 3 real OS-process restarts + 1 rollback!
    let mut client = TcpStream::connect(addr).expect("connect to Worker 1");
    client.set_nodelay(true).unwrap();

    client.write_all(b"PING\n").unwrap();
    let r1 = read_line_timeout(&mut client, Duration::from_secs(5));
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    let pid1 = r1.split("pid=").nth(1).unwrap().to_owned();

    // 1. Legacy-path rejection: a `binary_override` path in the request must
    // be ignored — the supervisor hot-restarts onto its *trusted* binary
    // (this test exe), so Worker 1 hands the live client to gen=2 instead
    // of spawning (or aborting on) the caller-chosen path.
    client
        .write_all(b"HOTRESTART_BIN /nonexistent/beichenmc-broken-bin\n")
        .unwrap();
    assert_eq!(
        read_line_timeout(&mut client, Duration::from_secs(5)),
        "ARMED_BAD"
    );
    std::thread::sleep(Duration::from_millis(80));
    client.write_all(b"PING\n").unwrap();
    let r_after_legacy = read_line_timeout(&mut client, Duration::from_secs(5));
    assert!(
        r_after_legacy.starts_with("PONG gen=2 pid="),
        "legacy binary_override must be ignored in favour of the trusted binary, got {r_after_legacy}"
    );
    assert_ne!(r_after_legacy, r1, "gen=2 must be a fresh OS process");

    // 2. Three consecutive REAL multi-process live hot restarts (gen=3, 4, 5 — gen=2 was the legacy-path attempt above).
    let pid2 = r_after_legacy.split("pid=").nth(1).unwrap().to_owned();
    let mut seen_pids = vec![pid1, pid2];
    for expected_gen in [3u64, 4, 5] {
        client.write_all(b"HOTRESTART\n").unwrap();
        assert_eq!(
            read_line_timeout(&mut client, Duration::from_secs(5)),
            "ARMED"
        );
        // Immediately pipeline PING on the SAME TCP connection — the new OS process must answer it!
        std::thread::sleep(Duration::from_millis(80));
        client.write_all(b"PING\n").unwrap();
        let reply = read_line_timeout(&mut client, Duration::from_secs(5));
        assert!(
            reply.starts_with(&format!("PONG gen={expected_gen} pid=")),
            "expected gen={expected_gen}, got {reply}"
        );
        let new_pid = reply.split("pid=").nth(1).unwrap().to_owned();
        assert!(
            !seen_pids.contains(&new_pid),
            "expected fresh OS PID for gen={expected_gen}, got duplicate {new_pid} in {seen_pids:?}"
        );
        seen_pids.push(new_pid);
    }

    // 3. Verify a brand-new 2nd TCP client can connect to the SAME original port on Worker gen=5!
    let mut client2 = TcpStream::connect(addr).expect("connect 2nd client after 3 process restarts");
    client2.write_all(b"PING\n").unwrap();
    let r2 = read_line_timeout(&mut client2, Duration::from_secs(5));
    assert!(
        r2.starts_with("PONG gen=5 pid="),
        "new client must be served by gen=5 worker, got {r2}"
    );

    // 4. Clean stop.
    client.write_all(b"STOP\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(5)), "BYE");
    drop(client);
    drop(client2);

    let exit_code = sup_thread.join().unwrap().expect("supervisor exited cleanly");
    assert_eq!(exit_code, 0);
    let _ = std::fs::remove_file(&tmp);
    eprintln!("Verified 3 consecutive real OS-process hot restarts across PIDs: {seen_pids:?}");
}

fn tmp_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("beichen-hr-{tag}-{}.port", std::process::id()))
}

fn start_supervisor(
    extra_args: Vec<String>,
    tweak: impl FnOnce(&mut SupervisorConfig) + Send + 'static,
) -> std::sync::mpsc::Receiver<Result<i32, String>> {
    let exe = std::env::current_exe().unwrap();
    let mut cfg = SupervisorConfig::new(exe, extra_args);
    tweak(&mut cfg);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run_supervisor(cfg).map_err(|e| e.to_string()));
    });
    rx
}

fn sup_result(rx: &std::sync::mpsc::Receiver<Result<i32, String>>, what: &str) -> i32 {
    rx.recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|e| panic!("supervisor ({what}) did not exit in time: {e}"))
        .expect("supervisor error")
}

fn wait_for_addr(path: &Path, changed_from: Option<SocketAddr>, timeout: Duration) -> SocketAddr {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(addr) = text.trim().parse::<SocketAddr>()
            && changed_from.is_none_or(|old| addr != old)
        {
            return addr;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for port file {} (changed_from={changed_from:?})",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_file(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if path.exists() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for marker file {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn ping(client: &mut TcpStream) -> String {
    client.write_all(b"PING\n").unwrap();
    read_line_timeout(client, Duration::from_secs(10))
}

fn stop_client(client: &mut TcpStream) {
    client.write_all(b"STOP\n").unwrap();
    assert_eq!(read_line_timeout(client, Duration::from_secs(10)), "BYE");
}

fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path).map(|t| t.lines().count()).unwrap_or(0)
}

/// A worker binary that crashes instantly forever must be respawned only
/// up to the crash budget (3 spawns), with exponential backoff, after
/// which the supervisor exits nonzero instead of hot-looping it.
fn scenario_crash_loop_budget() {
    let counter = tmp_path("crash-counter");
    let _ = std::fs::remove_file(&counter);
    let started = Instant::now();
    let rx = start_supervisor(
        vec![
            "--crash-always".into(),
            "--spawn-counter-file".into(),
            counter.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.max_consecutive_crashes = 3;
            cfg.stable_after = Duration::from_secs(60);
            cfg.backoff_base = Duration::from_millis(10);
            cfg.backoff_max = Duration::from_millis(40);
            cfg.heartbeat_timeout = Duration::from_secs(5);
        },
    );
    let code = sup_result(&rx, "crash-loop");
    assert_eq!(code, 7, "supervisor must propagate the crash exit code");
    assert!(started.elapsed() < Duration::from_secs(15), "backoff must pace respawns, not spin");
    assert_eq!(
        count_lines(&counter),
        3,
        "budget of 3 consecutive crashes must mean exactly 3 spawns"
    );
    let _ = std::fs::remove_file(&counter);
    eprintln!("crash-loop budget verified: 3 spawns, supervisor exited 7");
}

/// A worker whose tick counter freezes while heartbeats keep arriving
/// (wedged tick thread, live process) must be killed by the watchdog and
/// respawned as a fresh OS process serving the (new) listener.
fn scenario_hung_tick_watchdog() {
    let pf = tmp_path("hang");
    let _ = std::fs::remove_file(&pf);
    let rx = start_supervisor(
        vec![
            "--hang-ticks".into(),
            "--port-file".into(),
            pf.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.heartbeat_timeout = Duration::from_millis(800);
            cfg.stable_after = Duration::from_secs(60);
            cfg.backoff_base = Duration::from_millis(10);
            cfg.backoff_max = Duration::from_millis(50);
            cfg.max_consecutive_crashes = 5;
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr1 = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr1).expect("connect to hung worker gen=1");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    let pid1 = r1.split("pid=").nth(1).unwrap().to_owned();

    // Watchdog kills gen=1; the respawned (also --hang-ticks) gen=2 writes
    // a fresh port file before its own watchdog window expires.
    let addr2 = wait_for_addr(&pf, Some(addr1), Duration::from_secs(15));
    let mut client2 = TcpStream::connect(addr2).expect("connect to respawned gen=2");
    let r2 = ping(&mut client2);
    assert!(r2.starts_with("PONG gen=2 pid="), "expected respawn gen=2, got {r2}");
    assert!(!r2.contains(&format!("pid={pid1}\n")), "respawn must be a fresh OS process");
    stop_client(&mut client2);
    assert_eq!(sup_result(&rx, "hung-tick"), 0);
    drop(client);
    let _ = std::fs::remove_file(&pf);
    eprintln!("hung-tick watchdog verified: gen=1 {r1} replaced by gen=2 {r2}");
}

/// An upgraded binary that completes takeover and then dies within the
/// stable window must trigger a cold rollback respawn of the known-good
/// binary (previous active binary), as a fresh generation/process.
fn scenario_upgrade_rollback_to_known_good() {
    let exe = std::env::current_exe().unwrap();
    let bad = tmp_path("bad-upgrade");
    let _ = std::fs::remove_file(&bad);
    std::os::unix::fs::symlink(&exe, &bad).unwrap();
    let pf = tmp_path("rollback");
    let _ = std::fs::remove_file(&pf);
    // The bad binary reaches the standby only through the supervisor's
    // trusted `upgrade_binary` configuration — never through the worker's
    // hot-restart request, which carries no path at all.
    let bad_cfg = bad.clone();
    let rx = start_supervisor(
        vec!["--port-file".into(), pf.to_string_lossy().into_owned()],
        move |cfg| {
            cfg.upgrade_binary = Some(bad_cfg);
            cfg.stable_after = Duration::from_secs(60);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.backoff_base = Duration::from_millis(10);
            cfg.backoff_max = Duration::from_millis(50);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr1 = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr1).expect("connect to known-good gen=1");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    let pid1 = r1.split("pid=").nth(1).unwrap().to_owned();

    client.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");

    // The bad upgrade adopts the connection, then exits: our socket must
    // reach EOF (no silent hang, no zombie service).
    client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(client.read(&mut byte).unwrap(), 0, "old connection must drop with the bad worker");

    // Supervisor rolls back: cold known-good worker (gen=3) on a new port.
    let addr2 = wait_for_addr(&pf, Some(addr1), Duration::from_secs(15));
    let mut client2 = TcpStream::connect(addr2).expect("connect to rolled-back worker");
    let r2 = ping(&mut client2);
    assert!(
        r2.starts_with("PONG gen=3 pid="),
        "rollback respawn must be gen=3 known-good binary, got {r2}"
    );
    assert!(!r2.contains(&format!("pid={pid1}\n")), "rollback must be a fresh OS process");
    // A normal request after rollback must not load the failed binary again.
    std::thread::sleep(Duration::from_millis(100));
    client2.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client2, Duration::from_secs(5)), "ARMED");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ping(&mut client2).starts_with("PONG gen=4 pid=") {
        assert!(Instant::now() < deadline, "rollback did not clear staged binary");
        std::thread::sleep(Duration::from_millis(10));
    }
    stop_client(&mut client2);
    assert_eq!(sup_result(&rx, "rollback"), 0);
    let _ = std::fs::remove_file(&bad);
    let _ = std::fs::remove_file(&pf);
    eprintln!("upgrade rollback verified: {r1} -> bad gen=2 died -> {r2}");
}

/// In maintenance hold the supervisor refuses hot restarts (worker told
/// why, keeps serving the same pid) until an operator resumes it.
fn scenario_maintenance_refuses_hot_restart() {
    let pf = tmp_path("maintenance");
    let _ = std::fs::remove_file(&pf);
    let rx = start_supervisor(
        vec!["--port-file".into(), pf.to_string_lossy().into_owned()],
        |cfg| {
            cfg.maintenance = true;
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.stable_after = Duration::from_secs(60);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to maintenance worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");

    for _ in 0..2 {
        client.write_all(b"HOTRESTART\n").unwrap();
        assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
        let abort = read_line_timeout(&mut client, Duration::from_secs(10));
        assert!(
            abort.starts_with("ABORTED:") && abort.contains("maintenance"),
            "expected maintenance refusal, got {abort}"
        );
        assert_eq!(ping(&mut client), r1, "worker pid/generation must be untouched");
    }
    stop_client(&mut client);
    assert_eq!(sup_result(&rx, "maintenance"), 0);
    let _ = std::fs::remove_file(&pf);
    eprintln!("maintenance hold verified: hot restarts refused, worker untouched");
}

/// Restart spam must be bounded: rapid repeat hot-restart requests are
/// refused by the cooldown (no standby spawns, no generations consumed),
/// the active worker is never disturbed, and a legitimate restart works
/// normally once the cooldown expires.
///
/// Flake-proofing: the refusal phase runs inside a long (3 s) cooldown
/// window with only local round-trips in between, so scheduler jitter
/// cannot push a spam attempt across the expiry boundary mid-loop (the
/// old 700 ms window flaked exactly there). The expiry phase is kept
/// separate: it waits out the *full* cooldown plus a 1 s margin computed
/// from the first attempt's timestamp before issuing the legitimate
/// restart. The first attempt is made to fail in standby boot
/// (`--fail-standby`) so it records the attempt without a takeover; the
/// post-expiry restart then lands on gen=3.
fn scenario_hot_restart_cooldown_bounds_abuse() {
    let pf = tmp_path("cooldown");
    let _ = std::fs::remove_file(&pf);
    let counter = tmp_path("cooldown-counter");
    let _ = std::fs::remove_file(&counter);
    let rx = start_supervisor(
        vec![
            "--port-file".into(),
            pf.to_string_lossy().into_owned(),
            "--spawn-counter-file".into(),
            counter.to_string_lossy().into_owned(),
            "--fail-standby".into(),
        ],
        |cfg| {
            cfg.hot_restart_cooldown = Duration::from_millis(3000);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.stable_after = Duration::from_secs(60);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to cooldown worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");

    let first_attempt = Instant::now();
    for i in 0..5 {
        client.write_all(b"HOTRESTART\n").unwrap();
        assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
        let abort = read_line_timeout(&mut client, Duration::from_secs(10));
        assert!(abort.starts_with("ABORTED:"), "attempt {i}: expected ABORTED, got {abort}");
        if i > 0 {
            assert!(
                abort.contains("cooldown"),
                "attempt {i} must be refused by cooldown, got {abort}"
            );
        }
    }
    assert_eq!(ping(&mut client), r1, "spam must not disturb the active worker");
    assert_eq!(
        count_lines(&counter),
        2,
        "only the initial worker and the first (failed) standby may spawn; refusals spawn nothing"
    );

    // After the cooldown — waited out in full, plus margin, from the
    // first attempt — a legitimate restart works and lands on gen=3:
    // gen=2 was the first (failed-standby) attempt; refusals consumed none.
    let expiry = first_attempt + Duration::from_millis(3000 + 1000);
    let now = Instant::now();
    if expiry > now {
        std::thread::sleep(expiry - now);
    }
    client.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
    std::thread::sleep(Duration::from_millis(80));
    let r2 = ping(&mut client);
    assert!(
        r2.starts_with("PONG gen=3 pid="),
        "post-cooldown restart must be gen=3 (refusals consume no generation), got {r2}"
    );
    stop_client(&mut client);
    assert_eq!(sup_result(&rx, "cooldown"), 0);
    let _ = std::fs::remove_file(&pf);
    let _ = std::fs::remove_file(&counter);
    eprintln!("hot-restart cooldown verified: spam refused, gen=1 -> gen=3 after expiry");
}

/// Regression: a worker that ticks once and then wedges (heartbeats keep
/// arriving with the frozen counter) stays alive past `stable_after`.
/// Uptime-based promotion used to reset the crash budget on every cycle,
/// so the supervisor respawned it forever without ever giving up. With
/// tick-progress promotion it earns nothing: each watchdog kill counts
/// against the budget and the supervisor exits nonzero after exactly
/// `max_consecutive_crashes` spawns.
fn scenario_hung_after_first_tick_budget() {
    let counter = tmp_path("hung-first-counter");
    let _ = std::fs::remove_file(&counter);
    let rx = start_supervisor(
        vec![
            "--hang-after-first-tick".into(),
            "--spawn-counter-file".into(),
            counter.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.heartbeat_timeout = Duration::from_millis(1200);
            cfg.stable_after = Duration::from_millis(400);
            cfg.max_consecutive_crashes = 3;
            cfg.backoff_base = Duration::from_millis(10);
            cfg.backoff_max = Duration::from_millis(40);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let code = sup_result(&rx, "hung-after-first-tick");
    assert_ne!(code, 0, "supervisor must give up once the budget is exhausted");
    assert_eq!(
        count_lines(&counter),
        3,
        "each watchdog kill must count as a crash: exactly 3 spawns for a budget of 3"
    );
    let _ = std::fs::remove_file(&counter);
    eprintln!("hung-after-first-tick verified: no promotion, budget exhausted after 3 spawns (exit {code})");
}

/// Regression: a legacy hot-restart request carrying `binary_override`
/// pointing at a *real* (observable) binary must never execute that path.
/// The supervisor restarts onto its trusted binary instead, and the
/// would-be bad upgrade (which dies right after takeover if run) never
/// gets to run — the same gen=2 pid keeps serving afterwards.
fn scenario_legacy_binary_override_rejected() {
    let exe = std::env::current_exe().unwrap();
    let bad = tmp_path("bad-upgrade-legacy");
    let _ = std::fs::remove_file(&bad);
    std::os::unix::fs::symlink(&exe, &bad).unwrap();
    let pf = tmp_path("legacy-override");
    let _ = std::fs::remove_file(&pf);
    let rx = start_supervisor(
        vec!["--port-file".into(), pf.to_string_lossy().into_owned()],
        |cfg| {
            cfg.stable_after = Duration::from_secs(60);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.backoff_base = Duration::from_millis(10);
            cfg.backoff_max = Duration::from_millis(50);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to legacy-override worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");

    client
        .write_all(format!("HOTRESTART_BIN {}\n", bad.display()).as_bytes())
        .unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED_BAD");

    // Trusted-binary takeover: gen=2 (this exe) adopts the live client.
    std::thread::sleep(Duration::from_millis(80));
    let r2 = ping(&mut client);
    assert!(
        r2.starts_with("PONG gen=2 pid="),
        "legacy path must be ignored in favour of the trusted binary, got {r2}"
    );
    // The bad-upgrade mock dies ~30 ms after a takeover it performs; if
    // the supervisor had honoured the legacy path this pid would be gone.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ping(&mut client), r2, "the rejected path must never have executed");
    assert_ne!(r2, r1);
    stop_client(&mut client);
    assert_eq!(sup_result(&rx, "legacy-override"), 0);
    let _ = std::fs::remove_file(&bad);
    let _ = std::fs::remove_file(&pf);
    eprintln!("legacy binary_override rejected: trusted gen=2 kept serving ({r2})");
}

fn sigterm_self() {
    // SAFETY: signalling our own process; the running supervisor thread has
    // a SIGTERM handler installed (it sets an atomic flag), so this cannot
    // terminate the test process.
    unsafe {
        libc::kill(std::process::id() as i32, libc::SIGTERM);
    }
}

/// Regression: SIGTERM while a standby is still booting must kill/reap
/// the standby (bounded) and gracefully stop the active worker — the
/// supervisor exits 0 promptly instead of hanging on the standby.
fn scenario_sigterm_during_standby_boot() {
    let pf = tmp_path("sigterm-standby");
    let _ = std::fs::remove_file(&pf);
    let rx = start_supervisor(
        vec![
            "--slow-standby-ms".into(),
            "1500".into(),
            "--port-file".into(),
            pf.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.stable_after = Duration::from_secs(60);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(10);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to sigterm-standby worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    client.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
    std::thread::sleep(Duration::from_millis(250));
    sigterm_self();
    assert_eq!(sup_result(&rx, "sigterm-standby"), 0);
    drop(client);
    let _ = std::fs::remove_file(&pf);
    eprintln!("SIGTERM during StandbyBooting verified: bounded exit 0");
}

/// Regression: the active worker dying while a standby is booting must
/// reap *both* workers (bounded) and exit with the active worker's code,
/// without waiting out the slow standby.
fn scenario_worker_death_during_standby_boot() {
    let pf = tmp_path("death-standby");
    let _ = std::fs::remove_file(&pf);
    let rx = start_supervisor(
        vec![
            "--slow-standby-ms".into(),
            "2000".into(),
            "--port-file".into(),
            pf.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.stable_after = Duration::from_secs(60);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(10);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to death-standby worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    client.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
    std::thread::sleep(Duration::from_millis(150));
    let died_at = Instant::now();
    client.write_all(b"DIE\n").unwrap();
    assert_eq!(sup_result(&rx, "death-standby"), 5);
    assert!(
        died_at.elapsed() < Duration::from_millis(1500),
        "supervisor must reap the slow standby instead of waiting for it"
    );
    drop(client);
    let _ = std::fs::remove_file(&pf);
    eprintln!("worker death during StandbyBooting verified: both reaped, exit 5");
}

/// Regression: SIGTERM during the takeover freeze must still terminate
/// cleanly and boundedly: the old worker is reaped, the pending
/// GracefulStop reaches the new worker once it starts serving, and the
/// supervisor exits 0 without hanging.
fn scenario_sigterm_during_takeover() {
    let pf = tmp_path("sigterm-takeover");
    let marker = tmp_path("sigterm-takeover-started");
    let _ = std::fs::remove_file(&pf);
    let _ = std::fs::remove_file(&marker);
    let rx = start_supervisor(
        vec![
            "--slow-takeover-ms".into(),
            "1500".into(),
            "--takeover-started-file".into(),
            marker.to_string_lossy().into_owned(),
            "--port-file".into(),
            pf.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.stable_after = Duration::from_secs(60);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(10);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to sigterm-takeover worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    client.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
    wait_for_file(&marker, Duration::from_secs(10));
    sigterm_self();
    assert_eq!(sup_result(&rx, "sigterm-takeover"), 0);
    drop(client);
    let _ = std::fs::remove_file(&pf);
    let _ = std::fs::remove_file(&marker);
    eprintln!("SIGTERM during TakingOver verified: bounded exit 0");
}

/// Regression: SIGTERM during TakingOver must not cut a transfer that is
/// still within `takeover_timeout` at the old fixed 5 s reap grace.
/// The standby's receive is delayed past 5 s (signalled deterministically
/// via its marker file, no fixed sleep): the supervisor must let the
/// transfer complete, then stop the new worker and exit 0 with both
/// workers reaped — instead of SIGKILLing the old worker at 5 s and
/// failing the takeover.
fn scenario_sigterm_during_slow_takeover_past_old_grace() {
    let pf = tmp_path("sigterm-slow-takeover");
    let marker = tmp_path("sigterm-slow-takeover-started");
    let _ = std::fs::remove_file(&pf);
    let _ = std::fs::remove_file(&marker);
    let rx = start_supervisor(
        vec![
            "--slow-takeover-ms".into(),
            "6500".into(),
            "--takeover-started-file".into(),
            marker.to_string_lossy().into_owned(),
            "--port-file".into(),
            pf.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.stable_after = Duration::from_secs(60);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(12);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to sigterm-slow-takeover worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    client.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
    wait_for_file(&marker, Duration::from_secs(10));
    let sigterm_at = Instant::now();
    sigterm_self();
    assert_eq!(sup_result(&rx, "sigterm-slow-takeover"), 0);
    let elapsed = sigterm_at.elapsed();
    assert!(
        elapsed >= Duration::from_secs(5),
        "supervisor exited after {elapsed:?}: transfer was cut at the old 5s grace instead of completing within takeover_timeout"
    );
    assert!(
        elapsed < Duration::from_secs(17),
        "supervisor must stop the new worker and reap both boundedly well within takeover_timeout + reap grace, took {elapsed:?}"
    );
    drop(client);
    let _ = std::fs::remove_file(&pf);
    let _ = std::fs::remove_file(&marker);
    eprintln!("SIGTERM during slow TakingOver past old grace verified: transfer completed, new worker stopped, exit 0 in {elapsed:?}");
}

/// Regression: the new worker failing after the commit point (during
/// TakingOver) must be reaped boundedly and the supervisor must propagate
/// failure nonzero once the old worker's exit lands — the old-worker's
/// bounded grace window closes the single-try_wait race.
fn scenario_takeover_failure_bounded() {
    let pf = tmp_path("takeover-failure");
    let _ = std::fs::remove_file(&pf);
    let rx = start_supervisor(
        vec![
            "--reject-takeover".into(),
            "--port-file".into(),
            pf.to_string_lossy().into_owned(),
        ],
        |cfg| {
            cfg.stable_after = Duration::from_secs(60);
            cfg.heartbeat_timeout = Duration::from_secs(10);
            cfg.hot_restart_cooldown = Duration::from_millis(50);
            cfg.standby_timeout = Duration::from_secs(5);
            cfg.takeover_timeout = Duration::from_secs(5);
        },
    );
    let addr = wait_for_addr(&pf, None, Duration::from_secs(10));
    let mut client = TcpStream::connect(addr).expect("connect to takeover-failure worker");
    let r1 = ping(&mut client);
    assert!(r1.starts_with("PONG gen=1 pid="), "unexpected r1: {r1}");
    client.write_all(b"HOTRESTART\n").unwrap();
    assert_eq!(read_line_timeout(&mut client, Duration::from_secs(10)), "ARMED");
    client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(
        client.read(&mut byte).unwrap(),
        0,
        "connection must drop when the takeover fails post-commit"
    );
    let code = sup_result(&rx, "takeover-failure");
    assert_ne!(code, 0, "post-commit takeover failure must propagate nonzero");
    drop(client);
    let _ = std::fs::remove_file(&pf);
    eprintln!("takeover failure verified: bounded reap, supervisor exited {code}");
}
}

#[cfg(unix)]
fn main() {
    unix_test::run_test();
}
