//! Process lifecycle: drives the real `beichenmc` binary over its stdin and
//! signals. Each test runs in a fresh temp directory with its own `server.toml`
//! (BeichenMC-only keys) and `server.properties` (game port 0, RCON off), so
//! the tests can run in parallel. Readiness is the server's own `listening on`
//! log line, never a fixed sleep.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BINARY: &str = env!("CARGO_BIN_EXE_beichenmc");
/// The repo's committed `profiles/` directory, seen from `crates/server`.
const PROFILES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles");

/// Startup, and the save after `stop`, in a debug build.
const START_BOUND: Duration = Duration::from_secs(120);
const STOP_BOUND: Duration = Duration::from_secs(120);
/// Terrain-generating startup includes the first chunk's dependency neighbourhood.
/// After deferring rejected structure pieces (2026-11-16), a loaded debug
/// boot measured 62.283 s. Four times that shared-host measurement, rounded down
/// to a whole minute, leaves a generous hang guard without the old 480 s workaround.
const GENERATE_START_BOUND: Duration = Duration::from_secs(240);
/// Exit after SIGTERM with a pregeneration backlog queued.
const SIGNAL_EXIT_BOUND: Duration = Duration::from_secs(60);
/// The first `[Pregen]` progress line comes `beichen.pregen.progress-interval-seconds` (1 s by default) after the task starts.
const PROGRESS_BOUND: Duration = Duration::from_secs(120);

/// A fresh directory under the system temp dir, removed on drop (kept when the test panics, for inspection).
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "beichenmc-lifecycle-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// A running server. Dropping it kills the child if it is still alive, so a failing test never leaves a server behind.
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    output: Arc<Mutex<Vec<String>>>,
    dir: TempDir,
}

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

impl Running {
    /// Start `beichenmc` on a `server.toml`/`server.properties` pair for `profile`,
    /// with `console` as its stdin, and wait until it listens.
    fn start(name: &str, profile: &str, console: Stdio) -> Self {
        let dir = TempDir::new(name);
        std::fs::write(dir.0.join("server.toml"), config_toml(profile)).expect("write server.toml");
        std::fs::write(dir.0.join("server.properties"), server_properties())
            .expect("write server.properties");
        let mut child = Command::new(BINARY)
            .arg("server.toml")
            .current_dir(&dir.0)
            .stdin(console)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn beichenmc");
        let output = Arc::new(Mutex::new(Vec::new()));
        pump(
            child.stdout.take().expect("stdout is piped"),
            output.clone(),
        );
        pump(
            child.stderr.take().expect("stderr is piped"),
            output.clone(),
        );
        let stdin = child.stdin.take();
        let mut running = Running {
            child,
            stdin,
            output,
            dir,
        };
        let bound = if profile == "vanilla-generate" { GENERATE_START_BOUND } else { START_BOUND };
        running.wait_for("the game listener", bound, |line| {
            line.contains("listening on ")
        });
        running
    }

    /// Write one console line (the server reads it from its stdin).
    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin is piped");
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .expect("write console line");
    }

    /// The first output line matching `found`, if any so far.
    fn find_line(&self, found: impl Fn(&str) -> bool) -> Option<String> {
        let output = self.output.lock().expect("output lock");
        output.iter().find(|line| found(line.as_str())).cloned()
    }

    /// Wait until an output line matches `found`; panic (with the output so far) on timeout or early exit.
    fn wait_for(&mut self, what: &str, bound: Duration, found: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + bound;
        loop {
            if let Some(line) = self.find_line(&found) {
                return line;
            }
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                panic!(
                    "server exited ({status}) before {what}; output:\n{}",
                    self.dump()
                );
            }
            if Instant::now() >= deadline {
                panic!(
                    "timed out after {bound:?} waiting for {what}; output:\n{}",
                    self.dump()
                );
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Wait for the process to exit on its own; panic if it is still running after `bound`.
    fn wait_exit(&mut self, bound: Duration) -> ExitStatus {
        let deadline = Instant::now() + bound;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            if Instant::now() >= deadline {
                panic!("still running after {bound:?}; output:\n{}", self.dump());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Send SIGTERM, the way systemd's `stop` and `kill <pid>` do.
    #[cfg(unix)]
    fn terminate(&self) {
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(self.child.id().to_string())
            .status()
            .expect("run kill -TERM");
        assert!(
            status.success(),
            "kill -TERM {} failed: {status}",
            self.child.id()
        );
    }

    fn dump(&self) -> String {
        self.output.lock().expect("output lock").join("\n")
    }

    /// The world's `level.dat`, which a clean stop writes.
    fn level_dat(&self) -> PathBuf {
        self.dir.0.join("world").join("level.dat")
    }
}

/// `server.toml` for a loopback server: BeichenMC-only keys, the repo's profiles.
fn config_toml(profile: &str) -> String {
    format!("profile = \"{profile}\"\nprofiles_dir = {PROFILES_DIR:?}\n")
}

/// `server.properties` for a loopback server on an OS-chosen port, RCON off.
fn server_properties() -> String {
    "server-ip=127.0.0.1\nserver-port=0\n".to_string()
}

/// Copy a child stream into `output`, one line at a time, until the stream closes.
fn pump<R: Read + Send + 'static>(stream: R, output: Arc<Mutex<Vec<String>>>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut raw = Vec::new();
        loop {
            raw.clear();
            match reader.read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&raw);
            output
                .lock()
                .expect("output lock")
                .push(strip_ansi(text.trim_end()));
        }
    });
}

/// Drop the `ESC [ … letter` colour codes the tracing subscriber writes to stdout.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `stop` on the console stops the server through the builtin `/stop`, and the stop saves the world.
#[test]
fn console_stop_stops_the_server_and_saves_the_world() {
    let mut server = Running::start("console-stop", "vanilla", Stdio::piped());
    server.send("stop");
    let status = server.wait_exit(STOP_BOUND);
    assert!(
        status.success(),
        "exit status {status}; output:\n{}",
        server.dump()
    );
    assert!(
        server.level_dat().is_file(),
        "no saved world at {}",
        server.level_dat().display()
    );
    assert!(
        server.find_line(|line| line.ends_with("stopped")).is_some(),
        "no clean `stopped` line; output:\n{}",
        server.dump()
    );
}

/// Stdin at EOF (systemd's `/dev/null`) must not stop the server; only a signal does, and it stops cleanly.
#[cfg(unix)]
#[test]
fn stdin_eof_keeps_the_server_running_until_sigterm() {
    let mut server = Running::start("stdin-eof", "vanilla", Stdio::null());
    thread::sleep(Duration::from_secs(3));
    assert!(
        server.child.try_wait().expect("try_wait").is_none(),
        "server exited after stdin EOF; output:\n{}",
        server.dump()
    );
    server.terminate();
    let status = server.wait_exit(SIGNAL_EXIT_BOUND);
    assert!(
        status.success(),
        "exit status {status} after SIGTERM; output:\n{}",
        server.dump()
    );
    assert!(
        server.find_line(|line| line.ends_with("stopped")).is_some(),
        "no clean `stopped` line after SIGTERM; output:\n{}",
        server.dump()
    );
}

/// SIGTERM during a queued `/pregen` backlog stops within the bound and still saves the world.
#[cfg(unix)]
#[test]
fn sigterm_during_a_pregeneration_backlog_stops_and_saves() {
    let mut server = Running::start("pregen-sigterm", "vanilla-generate", Stdio::piped());
    server.send("pregen radius 400");
    server.send("pregen start");
    server.wait_for("the pregeneration task to start", START_BOUND, |line| {
        line.contains("Iniciando pregeneración.")
    });
    server.wait_for("generation to get under way", PROGRESS_BOUND, |line| {
        line.contains("[Pregen] ")
    });
    server.terminate();
    let status = server.wait_exit(SIGNAL_EXIT_BOUND);
    assert!(
        status.success(),
        "exit status {status} after SIGTERM; output:\n{}",
        server.dump()
    );
    assert!(
        server.level_dat().is_file(),
        "no saved world at {}",
        server.level_dat().display()
    );
    assert!(
        server.find_line(|line| line.ends_with("stopped")).is_some(),
        "no clean `stopped` line after SIGTERM; output:\n{}",
        server.dump()
    );
}

/// Vanilla's boot-completion line, once per boot, exactly when the server is
/// ready. Pterodactyl's egg marks the container running on the substring
/// `)! For help, type ` (plan item 4); a server that never prints it stays yellow.
#[test]
fn boot_prints_vanillas_done_line_once_after_listening() {
    let mut server = Running::start("boot-done", "vanilla", Stdio::piped());
    // Readiness itself comes from the listener; the banner must follow it in
    // the same stream (vanilla prints Done after its world is loaded and the
    // port is open).
    let listening = server.find_line(|line| line.contains("listening on ")).expect("the game listener");
    let done = server.wait_for("vanilla's Done line", START_BOUND, |line| {
        line.contains(")! For help, type \"help\"")
    });
    let dump = server.dump();
    let lines: Vec<&str> = dump.lines().collect();
    let listening_at = lines.iter().position(|l| *l == listening.as_str()).expect("the listening line");
    let done_at = lines.iter().position(|l| *l == done.as_str()).expect("the Done line");
    assert!(
        done_at >= listening_at,
        "Done printed before the listener was up:\n{dump}"
    );
    assert_eq!(
        lines.iter().filter(|l| l.contains(")! For help, type \"help\"")).count(),
        1,
        "the Done line printed more than once:\n{dump}"
    );
    // Three decimals, like `DedicatedServer`'s `{0,number,0.000}`.
    let secs = done
        .split("Done (")
        .nth(1)
        .and_then(|s| s.split("s)! For help").next())
        .expect("the seconds field");
    assert_eq!(secs.split('.').nth(1).map(str::len), Some(3), "three decimals: {done}");
    // The banner task runs in the listeners' task set, and the first task to end
    // shuts the network down: after the banner the port must still accept.
    let addr = listening.rsplit(' ').next().expect("the listening address").trim().to_string();
    std::thread::sleep(std::time::Duration::from_millis(500));
    if let Err(e) = std::net::TcpStream::connect(&addr) {
        panic!("the listener closed after the Done line ({addr}): {e}\n{}", server.dump());
    }
    assert!(
        !server.dump().contains("listener stopped"),
        "the listener stopped before `stop`:\n{}",
        server.dump()
    );
    // A clean stop does not print the banner again.
    server.send("stop");
    let status = server.wait_exit(STOP_BOUND);
    assert!(status.success(), "exit status {status}; output:\n{}", server.dump());
}
