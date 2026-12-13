//! Fail-stop on a tick-thread panic, through the real binary. The panic is
//! caught at the tick loop's recovery boundary, the bounded fault save runs,
//! and the process exits 1: not an abort, and not a clean stop that would skip
//! the supervisor's restart. `cargo test --release` builds the binary with the
//! release profile, where `panic = "unwind"` must hold for this to pass.

use std::fs::File;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BINARY: &str = env!("CARGO_BIN_EXE_beichenmc");
/// The repo's committed `profiles/` directory, seen from `crates/server`.
const PROFILES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles");
/// Tick 40 is about two seconds after boot; the fault save and exit follow.
const EXIT_BOUND: Duration = Duration::from_secs(240);

#[test]
fn tick_panic_saves_then_exits_nonzero() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir: PathBuf = std::env::temp_dir().join(format!("beichen-tick-fault-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the temp dir");
    std::fs::write(
        dir.join("server.toml"),
        format!("profile = \"vanilla\"\nprofiles_dir = {PROFILES_DIR:?}\n"),
    )
    .expect("write server.toml");
    std::fs::write(dir.join("server.properties"), "server-ip=127.0.0.1\nserver-port=0\n")
        .expect("write server.properties");

    let log = File::create(dir.join("output.log")).expect("create the output log");
    let mut child = Command::new(BINARY)
        .arg("server.toml")
        .current_dir(&dir)
        .env("BEICHEN_DEBUG_TICK_FAULT", "panic@40")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().expect("clone the log handle")))
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn beichenmc");

    let deadline = Instant::now() + EXIT_BOUND;
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("still running after {EXIT_BOUND:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let output = std::fs::read_to_string(dir.join("output.log")).unwrap_or_default();

    assert_eq!(
        status.code(),
        Some(1),
        "a tick panic fail-stops with exit 1 (not a signal, not a clean stop); output:\n{output}"
    );
    let diagnostic = output.lines().find(|line| line.contains("tick thread panicked in phase"))
        .expect("the fault is logged");
    assert!(diagnostic.contains("tick.rs:"), "missing source location: {diagnostic}");
    assert!(output.contains("best-effort save finished"), "the bounded save ran:\n{output}");
    assert!(dir.join("world").join("level.dat").is_file(), "the fault save wrote the world");
    std::fs::remove_dir_all(&dir).ok();
}
