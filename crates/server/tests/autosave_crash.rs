//! Autosave crash safety: `beichenmc` killed with SIGKILL at several points of
//! a spread autosave sweep must leave a world that boots and whose region,
//! entity and POI files all parse, and a clean `stop` must flush what the
//! spread autosave left queued before the process exits.
//!
//! Vanilla anchors: `ChunkMap.saveAllChunks` marks a chunk saved before its
//! write lands (`chunk.tryMarkSaved`, `ChunkMap`), so a crash
//! mid-save may lose in-flight writes but never tears a region file; the
//! shutdown path is `MinecraftServer.stopServer` → `saveEverything(flush =
//! true)` (`MinecraftServer`), which is what `stop` exercises here.
//!
//! Every test runs in a fresh temp directory (game port 0, RCON off), like
//! `process_lifecycle.rs`; readiness is the `listening on` log line.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BINARY: &str = env!("CARGO_BIN_EXE_beichenmc");
/// The repo's committed `profiles/` directory, seen from `crates/server`.
const PROFILES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles");

/// Startup, and the save after `stop`, in a debug build.
const START_BOUND: Duration = Duration::from_secs(180);
const STOP_BOUND: Duration = Duration::from_secs(180);
/// Any single wait after boot (autosave sweep lines, command results).
const STEP_BOUND: Duration = Duration::from_secs(120);
/// Autosave every 200 ticks (10 s) so one boot sees several sweeps.
const AUTOSAVE_TICKS: &str = "200";
/// Force-loaded area: chunks -1..=1 on both axes, so the probes and the
/// marker block at (-4, 66, -4) are always in loaded chunks.
const FORCELOAD: &str = "forceload add -16 -16 31 31";
/// Fill replies that prove the chunk under the fill is loaded: a fill that
/// changes blocks says "Successfully filled", one that finds the blocks
/// already there says "No blocks were filled" (vanilla `FillCommand`). A
/// chunk that is not loaded gets neither.
const LOADED: &[&str] = &["Successfully filled", "No blocks were filled"];
/// A no-op air fill inside the force-loaded area, used as the readiness probe.
const PROBE: &str = "fill -10 80 -10 -10 80 -10 minecraft:air";

/// A fresh directory under the system temp dir, removed on drop (kept when the test panics, for inspection).
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "beichenmc-autosave-{name}-{}-{nanos}",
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

/// A running server. Dropping it kills the child if it is still alive, so a failing test never leaves one behind.
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    output: Arc<Mutex<Vec<String>>>,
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
    /// Start `beichenmc` in `work_dir` (which holds `server.toml` and
    /// `server.properties`) and wait until it listens.
    fn spawn_in(work_dir: &Path) -> Self {
        let mut child = Command::new(BINARY)
            .arg("server.toml")
            .current_dir(work_dir)
            .env("BEICHEN_AUTOSAVE_TICKS", AUTOSAVE_TICKS)
            // The sweep markers this test waits on are DEBUG lines (the
            // console-quiet pass demoted them, 2026-11-21).
            .env("RUST_LOG", "info,beichen_server=debug,beichen_world=debug")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn beichenmc");
        let output = Arc::new(Mutex::new(Vec::new()));
        pump(child.stdout.take().expect("stdout is piped"), output.clone());
        pump(child.stderr.take().expect("stderr is piped"), output.clone());
        let stdin = child.stdin.take();
        let mut running = Running {
            child,
            stdin,
            output,
        };
        running.wait_for("the game listener", START_BOUND, |line| {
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

    /// Send `line` and repeat it until a line printed after the send contains
    /// one of `expects`. A command on a chunk that is still loading reports
    /// "not loaded" and does nothing, so the retry is the readiness wait.
    fn send_until(&mut self, line: &str, expects: &[&str]) {
        let deadline = Instant::now() + STEP_BOUND;
        loop {
            let mark = self.output.lock().expect("output lock").len();
            self.send(line);
            let window = Instant::now() + Duration::from_secs(2);
            loop {
                let found = self.output.lock().expect("output lock")[mark..]
                    .iter()
                    .any(|l| expects.iter().any(|e| l.contains(e)));
                if found {
                    return;
                }
                if Instant::now() >= window {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if Instant::now() >= deadline {
                panic!("`{line}` never printed one of {expects:?}; output:\n{}", self.dump());
            }
        }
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

    /// The first output line matching `found`, if any so far.
    fn find_line(&self, found: impl Fn(&str) -> bool) -> Option<String> {
        let output = self.output.lock().expect("output lock");
        output.iter().find(|line| found(line.as_str())).cloned()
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

    /// SIGKILL (`kill -9`), reaped before returning.
    fn sigkill(&mut self) -> ExitStatus {
        self.child.kill().expect("SIGKILL the child");
        self.child.wait().expect("reap the killed child")
    }

    fn dump(&self) -> String {
        self.output.lock().expect("output lock").join("\n")
    }
}

/// A test world: the work dir holds the config; the world is `work/world`.
struct Rig {
    work: TempDir,
}

impl Rig {
    fn new(name: &str) -> Self {
        let work = TempDir::new(name);
        std::fs::write(
            work.0.join("server.toml"),
            format!("profile = \"vanilla\"\nprofiles_dir = {PROFILES_DIR:?}\n"),
        )
        .expect("write server.toml");
        std::fs::write(
            work.0.join("server.properties"),
            "server-ip=127.0.0.1\nserver-port=0\n",
        )
        .expect("write server.properties");
        Self { work }
    }

    fn world(&self) -> PathBuf {
        self.work.0.join("world")
    }

    fn start(&self) -> Running {
        Running::spawn_in(&self.work.0)
    }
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

/// Load the area around spawn, then dirty four chunk columns and add a POI
/// block and an entity, so each autosave sweep has chunk, entity and POI work
/// to spread. Every region is filled to air and back to bedrock: the net state
/// is unchanged, but each boot really changes blocks, so the chunks are dirty
/// even when an earlier boot already left bedrock there. Each fill is repeated
/// until the chunk it touches is loaded.
fn dirty_chunks(s: &mut Running) {
    s.send(FORCELOAD);
    s.send_until(PROBE, LOADED);
    for region in [
        "0 64 0 15 64 15",
        "16 64 0 31 64 15",
        "0 64 16 15 64 31",
        "16 64 16 31 64 31",
    ] {
        s.send_until(&format!("fill {region} minecraft:air"), LOADED);
        s.send_until(&format!("fill {region} minecraft:bedrock"), LOADED);
    }
    s.send("setblock 2 65 2 minecraft:air");
    s.send("setblock 2 65 2 minecraft:bell");
    s.send("summon minecraft:cow 4 66 4");
}

/// `r.<x>.<z>.mca` coordinate part `which` (1 = x, 2 = z).
fn region_coord(path: &Path, which: usize) -> i32 {
    let name = path.file_stem().unwrap().to_string_lossy();
    name.trim_start_matches("r.")
        .split('.')
        .nth(which - 1)
        .and_then(|s| s.parse().ok())
        .expect("region filename r.<x>.<z>.mca")
}

/// Every `.mca` under the world (overworld, nether, end; region, entities,
/// poi) must open, and every stored chunk must read and parse as NBT — a
/// torn kill -9 write must never leave a file the next boot cannot walk.
/// `read_chunk` returns the decompressed payload, so the NBT check covers the
/// zlib stream too.
fn assert_regions_parse(world: &Path) {
    let mut checked = 0usize;
    for dim in [
        world.to_path_buf(),
        world.join("dimensions/minecraft/the_nether"),
        world.join("dimensions/minecraft/the_end"),
    ] {
        for sub in ["region", "entities", "poi"] {
            let dir = dim.join(sub);
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|e| e.to_str()) != Some("mca") {
                    continue;
                }
                let mut rf = mc_world::anvil::RegionFile::open(&path, &dir, false)
                    .unwrap_or_else(|e| panic!("region {} unreadable: {e}", path.display()));
                let mut scratch = mc_world::ReadScratch::new();
                for cx in 0..32 {
                    for cz in 0..32 {
                        let pos = mc_data::math::ChunkPos::new(
                            region_coord(&path, 1) * 32 + cx,
                            region_coord(&path, 2) * 32 + cz,
                        );
                        let data = rf.read_chunk(pos, &mut scratch).unwrap_or_else(|e| {
                            panic!("chunk {pos:?} of {} unreadable: {e}", path.display())
                        });
                        if let Some(bytes) = data {
                            checked += 1;
                            mc_nbt::read_named(bytes).unwrap_or_else(|_| {
                                panic!("chunk {pos:?} of {} is not NBT", path.display())
                            });
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 0, "no stored chunks found under {}", world.display());
}

/// After a crash the world must have a parseable `level.dat` and every stored
/// chunk must parse, and the server must boot on it (the listener comes up)
/// and stop cleanly.
fn assert_world_recovers(rig: &Rig) {
    let bytes = std::fs::read(rig.world().join("level.dat")).expect("level.dat exists");
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(&bytes[..])
        .read_to_end(&mut raw)
        .expect("level.dat is gzip");
    mc_nbt::read_named(&raw).expect("level.dat is NBT");
    assert_regions_parse(&rig.world());
    let mut s = rig.start();
    s.send("stop");
    let status = s.wait_exit(STOP_BOUND);
    assert!(status.success(), "stop after recovery: {status}");
}

/// kill -9 while the autosave sweep is spread over ticks, at three points:
/// right after an `autosave level` report (a drain tick just ran; the rest of
/// the sweep is still queued), two seconds after that report (mid-drain), and
/// right after `autosave sweep done` (writes queued to the IO workers, nothing
/// guaranteed on disk yet). The three points are relative to the autosave
/// timer, not exact tick numbers.
#[test]
fn kill9_during_spread_save_leaves_a_bootable_world() {
    let rig = Rig::new("kill9-spread");
    {
        // Build the world and let one sweep land before the kill points.
        let mut s = rig.start();
        dirty_chunks(&mut s);
        s.wait_for("an autosave sweep", STEP_BOUND, |l| {
            l.contains("autosave sweep done")
        });
        s.send("stop");
        let status = s.wait_exit(STOP_BOUND);
        assert!(status.success(), "first stop: {status}");
    }

    // Point 1: right after an autosave report.
    {
        let mut s = rig.start();
        dirty_chunks(&mut s);
        s.wait_for("the autosave report", STEP_BOUND, |l| {
            l.contains("autosave level ")
        });
        assert!(!s.sigkill().success(), "SIGKILL must not exit cleanly");
        assert_world_recovers(&rig);
    }

    // Point 2: mid-drain, two seconds after the report.
    {
        let mut s = rig.start();
        dirty_chunks(&mut s);
        s.wait_for("the autosave report", STEP_BOUND, |l| {
            l.contains("autosave level ")
        });
        thread::sleep(Duration::from_secs(2));
        assert!(!s.sigkill().success(), "SIGKILL must not exit cleanly");
        assert_world_recovers(&rig);
    }

    // Point 3: right after the sweep completes.
    {
        let mut s = rig.start();
        dirty_chunks(&mut s);
        s.wait_for("the sweep completion", STEP_BOUND, |l| {
            l.contains("autosave sweep done")
        });
        assert!(!s.sigkill().success(), "SIGKILL must not exit cleanly");
        assert_world_recovers(&rig);
    }
}

/// A clean `stop` flushes what the spread autosave left queued: a block
/// placed just before `stop` must be in the world on the next boot, and every
/// stored region/entity/POI chunk must parse.
#[test]
fn clean_stop_flushes_the_spread_save() {
    let rig = Rig::new("clean-stop");
    {
        let mut s = rig.start();
        dirty_chunks(&mut s);
        s.send("setblock -4 66 -4 minecraft:bedrock");
        s.send("stop");
        let status = s.wait_exit(STOP_BOUND);
        assert!(status.success(), "clean stop: {status}");
    }
    assert_regions_parse(&rig.world());
    {
        let mut s = rig.start();
        s.send(FORCELOAD);
        s.send_until(PROBE, LOADED);
        // `say` with no players online writes nothing to the log, so the
        // marker is checked by a fill that succeeds only if the block is there.
        s.send("execute if block -4 66 -4 minecraft:bedrock run fill -10 81 -10 -10 81 -10 minecraft:gold_block");
        s.wait_for("the marker check", STEP_BOUND, |l| l.contains("Successfully filled"));
        s.send("stop");
        let status = s.wait_exit(STOP_BOUND);
        assert!(status.success(), "stop after restart: {status}");
    }
}
