//! `/profiler` end-to-end over the harness command path: the slow-tick
//! spike ring, `start`/`stop` file writes, the `plugin:uhc` source bucket
//! with the real guest loaded, and the live HTTP viewer's token ACL.
//!
//! The sampler only signals threads registered with
//! `beichen_profiler::register_current_thread` — the harness drives ticks
//! on the test thread, so each test registers it once (thread-local) under
//! the name `tick`, the same name `Session`'s tick filter selects.
//! Sessions, perf-map files and the "tick" registry are process-global, so
//! every test here runs under one mutex — parallel profiler tests would
//! sample each other's threads.
//!
//! Linux x86_64/aarch64 only: `Session::start` errors off those targets.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use beichen_server::features::SystemEntry;
use beichen_server::tick::phase;
use beichen_testkit::TestServer;

/// One profiler session at a time per process.
static PROFILER_LOCK: Mutex<()> = Mutex::new(());

/// Register the test thread with the sampler once (`main.rs` does this for
/// the production tick thread; the harness ticks on whichever thread runs
/// the test).
fn register_tick_thread() {
    thread_local! {
        static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !REGISTERED.replace(true) {
        beichen_profiler::register_current_thread("tick");
        beichen_profiler::set_tag_fn(beichen_server::tick::sampler_tags);
    }
}

/// Parse a `profile.json`: its call trees nest one array per stack frame,
/// past serde_json's default recursion limit.
fn parse_profile(bytes: &[u8]) -> Result<serde_json::Value, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    de.disable_recursion_limit();
    <serde_json::Value as serde::Deserialize>::deserialize(&mut de)
}

/// Whether this build includes the opt-in Linux/glibc signal sampler.
fn sampling_available() -> bool {
    beichen_profiler::signal_sampler_compiled()
}

/// Start is queued: wait for the worker before collecting short test samples.
fn wait_sampling(srv: &TestServer) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !srv.server.services.profiler.as_ref().is_some_and(|p| p.is_sampling()) {
        assert!(std::time::Instant::now() < deadline, "sampler failed to become ready");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Files are atomically published in the worker; latest.md is published last.
fn wait_reports(root: &std::path::Path, id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let ready = ["profile.html", "profile.json", "report.md"].iter()
            .all(|name| root.join(id).join(name).is_file());
        let latest = std::fs::read_to_string(root.join("latest.md")).unwrap_or_default();
        if ready && latest.starts_with(&format!("# Profile {id}\n")) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "reports for {id} were not published");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// One-shot gate for the sleeping test system.
static SLEEP: AtomicBool = AtomicBool::new(false);

/// A system that sleeps 60 ms once (the next tick that reads the armed
/// flag), binned under `empty-time` — a slot no registered system uses,
/// so it dominates its tick unambiguously.
fn sleep_system(_s: &mut dyn beichen_server::hooks::HostOps) {
    if SLEEP.swap(false, Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
}

/// A tick that sleeps 60 ms once lands in the `/profiler spikes` ring
/// with its sleeping phase dominant.
#[test]
fn slow_tick_lands_in_the_spike_ring() {
    let _guard = PROFILER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut srv = TestServer::new().expect("boot vanilla profile");
    srv.server.core.systems.push(SystemEntry {
        phase: phase::EMPTY_TIME,
        id: beichen_server::features::SystemId::Custom(sleep_system),
    });
    // One tick to clear any boot-time slow ticks out of the interesting set.
    srv.tick();
    let before: std::collections::HashSet<u64> = srv
        .server
        .services.tick_profile
        .spikes()
        .iter()
        .map(|r| r.tick)
        .collect();
    SLEEP.store(true, Ordering::SeqCst);
    srv.tick();
    let spike = srv
        .server
        .services.tick_profile
        .spikes()
        .iter()
        .find(|r| !before.contains(&r.tick))
        .expect("the 60 ms tick pushed a spike record");
    assert!(
        spike.wall_ms >= 50.0,
        "the spike records the sleep: wall {:.1} ms",
        spike.wall_ms
    );
    assert_eq!(
        spike.dominant_phase, "empty-time",
        "the sleeping phase dominates its tick"
    );
}

/// `profiler start`/`stop` over the command path writes the three files:
/// `profile.json` carries a `tick` thread with samples and a `Server::tick`
/// frame, and the newest 72 000-tick `ticks[]` log is populated.
#[test]
fn start_stop_writes_the_report_files() {
    if !sampling_available() {
        eprintln!("skipping: the sampler needs Linux x86_64/aarch64");
        return;
    }
    let _guard = PROFILER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    register_tick_thread();
    let mut srv = TestServer::new().expect("boot vanilla profile");
    srv.tick_n(2);

    let started = srv.cmd("profiler start --interval 1 --comment smoke-test");
    assert!(
        started.contains("started"),
        "profiler start answers the session id, got: {started}"
    );
    assert!(
        srv.server.services.profiler.is_some(),
        "the session lives on the server"
    );
    wait_sampling(&srv);
    // ~50 sampled ticks at a 1 ms interval: ~50 stacks on the tick thread.
    srv.tick_n(50);
    let report = srv.cmd("profiler report");
    assert!(
        report.starts_with("profile profiler-"),
        "report starts with the session and file paths, got: {report}"
    );
    assert!(srv.server.services.profiler.is_some(), "report keeps sampling");
    let summary = srv.cmd("profiler stop");
    assert!(
        summary.starts_with("profile profiler-"),
        "stop starts with the session and file paths, got: {summary}"
    );
    assert!(srv.server.services.profiler.is_none(), "stop clears the session");

    // The session directory named by the reply itself: `/tmp/profiler` is
    // shared by every test server (and earlier runs), so scanning it could
    // pick another session's files.
    let session = summary
        .strip_prefix("profile ")
        .and_then(|s| s.split_once(':'))
        .map(|(id, _)| id.to_string())
        .expect("stop reply names the session");
    let dir = srv
        .server
        .core.config
        .world_dir
        .parent()
        .expect("world dir has a parent")
        .join("profiler");
    let id_dir = dir.join(&session);
    wait_reports(&dir, &session);
    assert!(id_dir.is_dir(), "{} exists", id_dir.display());
    let expected_header = format!(
        "profile {}: {}, {}, {}",
        id_dir.file_name().unwrap().to_str().unwrap(),
        id_dir.join("profile.html").display(),
        id_dir.join("profile.json").display(),
        id_dir.join("report.md").display()
    );
    // Queued commands preserve all three paths, without waiting for findings
    // and symbolization. The complete summary is in report.md and the log.
    for reply in [&report, &summary] {
        let (header, body) = reply.split_once('\n').expect("header and status");
        assert_eq!(header, expected_header);
        assert_eq!(body, "writing reports in background");
    }
    for name in ["profile.html", "profile.json", "report.md"] {
        assert!(id_dir.join(name).is_file(), "{name} written");
    }
    for name in ["latest.html", "latest.json", "latest.md"] {
        assert!(dir.join(name).is_file(), "latest.* refreshed: {name}");
    }

    let json: serde_json::Value =
        parse_profile(&std::fs::read(id_dir.join("profile.json")).expect("read profile.json"))
            .expect("profile.json parses");
    assert_eq!(json["format"], "beichen-profile/1");
    assert!(
        json["ticks"]
            .as_array()
            .is_some_and(|t| t.len() >= 40),
        "ticks[] carries the session's tick log"
    );
    let tick_thread = json["threads"]
        .as_array()
        .and_then(|ts| ts.iter().find(|t| t["name"] == "tick"))
        .expect("the tick thread is in the report");
    assert!(
        tick_thread["samples"].as_u64().unwrap_or(0) > 0,
        "the tick thread gathered samples"
    );
    // A `<beichen_server::server::Server>::tick` frame somewhere in the
    // interned strings — the test ticks via the same method the production
    // loop calls (rustc-demangle writes inherent methods as `<Type>::name`).
    let saw_tick_frame = json["strings"]
        .as_array()
        .is_some_and(|ss| ss.iter().any(|s| {
            s.as_str()
                .is_some_and(|s| s.contains("Server>::tick") || s.contains("Server::tick"))
        }));
    assert!(
        saw_tick_frame,
        "a Server::tick frame appears in the sampled stacks"
    );
    // A second start while stopped works again; a second start while one
    // runs is an error line.
    let again = srv.cmd("profiler start");
    assert!(again.contains("started"), "restart works: {again}");
    let dupe = srv.cmd("profiler start");
    assert!(dupe.contains("already running"), "second start errors: {dupe}");
    srv.cmd("profiler cancel");
    let none = srv.cmd("profiler stop");
    assert!(none.contains("no profiling session"), "stop without a session errors: {none}");
}

/// Whether the `probe` guest fixture was built (`crates/plugin-fixtures`).
fn probe_guest_built() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .any(|p| target.join(p).join("probe.wasm").is_file())
}

/// With the `probe` test fixture loaded, sampled JIT frames attribute to the
/// exact `plugin:probe` source in the report's `sources` table.
#[test]
fn probe_guest_frames_get_a_plugin_source() {
    if !sampling_available() {
        eprintln!("skipping: the sampler needs Linux x86_64/aarch64");
        return;
    }
    if !probe_guest_built() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the probe fixture is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd crates/plugin-fixtures && cargo build --release -p probe --target wasm32-wasip2)"
        );
        eprintln!("skipping: crates/plugin-fixtures/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
        return;
    }
    let _guard = PROFILER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    register_tick_thread();
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    beichen_server::plugins::install(&mut srv.server);
    srv.cmd("profiler start --interval 1");
    wait_sampling(&srv);
    // Run a stretch of guest-busy ticks, then commands the guest owns so
    // some of the sampled stacks sit inside the probe wasm image.
    srv.tick_n(30);
    for _ in 0..80 {
        srv.cmd("probe whoami");
    }
    srv.tick_n(30);
    let summary = srv.cmd("profiler stop");
    let session = summary
        .strip_prefix("profile ")
        .and_then(|s| s.split_once(':'))
        .map(|(id, _)| id.to_string())
        .expect("stop reply names the session");

    let dir = srv
        .server
        .core.config
        .world_dir
        .parent()
        .expect("world dir has a parent")
        .join("profiler");
    wait_reports(&dir, &session);
    let json: serde_json::Value = parse_profile(
        &std::fs::read(dir.join(&session).join("profile.json")).expect("read profile.json"),
    )
    .expect("profile.json parses");
    let sources: Vec<&str> = json["sources"]
        .as_array()
        .map(|ss| ss.iter().filter_map(|s| s.as_str()).collect())
        .unwrap_or_default();
    assert!(
        sources.contains(&"plugin:probe"),
        "a plugin:probe source appears in the report, sources: {sources:?}"
    );
}

/// `beichen.profiler.http` on: `data.json` answers a
/// `beichen-profile/1` document, a wrong token is a 404.
#[test]
fn http_viewer_serves_data_json_and_404s_bad_tokens() {
    if !sampling_available() {
        eprintln!("skipping: the sampler needs Linux x86_64/aarch64");
        return;
    }
    let _guard = PROFILER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    register_tick_thread();
    let mut srv = TestServer::new().expect("boot vanilla profile");
    // Loopback bind on a free port, straight into the knobs the session reads.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("probe a free port")
        .local_addr()
        .expect("probe addr")
        .port();
    srv.server.core.knobs.beichen.profiler.http_enabled = true;
    srv.server.core.knobs.beichen.profiler.http_bind = format!("127.0.0.1:{port}");
    srv.server.core.knobs.beichen.profiler.http_public_url.clear();

    let started = srv.cmd("profiler start");
    assert!(started.contains("started"), "session starts: {started}");
    wait_sampling(&srv);
    let token = srv
        .server
        .services.profiler
        .as_ref()
        .and_then(|p| p.token)
        .expect("http-enabled session carries a viewer token");

    /// One GET against the viewer; (status, body).
    fn get(port: u16, path: &str) -> (u16, String) {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("timeout");
        stream
            .write_all(format!("GET {path} HTTP/1.1\r\nconnection: close\r\n\r\n").as_bytes())
            .expect("write request");
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).expect("read reply");
        let text = String::from_utf8_lossy(&buf).to_string();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    // The listener thread needs a moment after start.
    for attempt in 0..20 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        assert!(attempt < 19, "viewer never came up on {port}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // `data.json` asks the tick thread for a snapshot through the channel:
    // run the request on a side thread and tick until it lands.
    let path = format!("/p/{token:032x}/data.json");
    let req = std::thread::spawn(move || get(port, &path));
    for _ in 0..100 {
        if req.is_finished() {
            break;
        }
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (status, body) = req.join().expect("request thread");
    assert_eq!(status, 200, "data.json answers 200");
    assert!(
        body.contains("\"format\":\"beichen-profile/1\""),
        "data.json is a beichen-profile/1 document, got: {}",
        &body[..body.len().min(200)]
    );

    // Any other path or token is a 404.
    let (status, _) = get(port, "/p/00000000000000000000000000000000/data.json");
    assert_eq!(status, 404, "a wrong token is a 404");
    let (status, _) = get(port, "/elsewhere");
    assert_eq!(status, 404, "an unknown path is a 404");

    srv.cmd("profiler stop");
}

/// A stop/restart issued before asynchronous startup finishes remains ordered;
/// it neither waits for the worker nor cancels the next session by accident.
#[test]
fn queued_start_stop_restart_preserves_each_session() {
    if !sampling_available() {
        return;
    }
    let _guard = PROFILER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    register_tick_thread();
    let mut srv = TestServer::new().expect("boot vanilla profile");
    let root = srv.server.core.config.world_dir.parent().unwrap().join("profiler");
    let mut ids = Vec::new();
    for _ in 0..3 {
        assert!(srv.cmd("profiler start --thread all").contains("started"));
        let reply = srv.cmd("profiler stop");
        let id = reply.strip_prefix("profile ").unwrap().split_once(':').unwrap().0.to_owned();
        assert!(!ids.contains(&id), "session ids must not collide within a second");
        ids.push(id);
    }
    let last = ids.last().unwrap();
    wait_reports(&root, last);
    for id in ids {
        let bytes = std::fs::read(root.join(&id).join("profile.json")).expect("queued report exists");
        let json = parse_profile(&bytes).expect("queued report is complete JSON");
        assert_eq!(json["meta"]["id"], id);
    }
}
