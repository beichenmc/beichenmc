//! Front for bots. `serve <k> --front` puts a Velocity proxy (ViaVersion and
//! ViaBackwards) in front of the slot's backend, with the decode tap between
//! the two when this checkout has `tools/decode-tap/run.sh`:
//!
//!   bot -> Velocity 256k5 -> tap 256k6 -> backend 256k0
//!
//! `oracle-front start|stop` fronts the vanilla oracle the same way, without a
//! tap: Velocity 25596 -> oracle 25590.
//!
//! `serve <k> --front-modern` starts the same front with Velocity's modern
//! forwarding on 256k7: the backend accepts only the identity Velocity signs with
//! the secret in run/t<k>/front/forwarding.secret, which both sides read.
//!
//! Layout, all git-ignored under `run/`:
//!   run/front-dist/          Velocity and Via jars, seeded once from the main checkout's run/play-proxy
//!   run/t<k>/front/          slot front: jars, velocity.toml, velocity.{log,pid}, tap.{log,pid}, tap-report.json
//!   run/front-oracle/        oracle front: same shape, no tap
//!
//! Velocity and the tap are stopped with `kill -TERM` and their pids are
//! checked against `ps` argv, so a reused pid is never signalled. Unix only.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::serve::Ctx;
use crate::sys;
use crate::worktree;
use crate::{Res, Slot, ORACLE_GAME_PORT};

/// A front's jars: the Velocity proxy plus the two Via plugins it stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JarSet {
    pub velocity: &'static str,
    /// ViaVersion (older client to a newer backend) and ViaBackwards (newer client to an older one).
    pub via: [&'static str; 2],
}

/// The front every release up to 26.2 runs: Velocity 4.2.0 build 30, ViaVersion/ViaBackwards 5.12.0.
pub const JARS_26_2: JarSet = JarSet {
    velocity: "velocity-4.2.0-30.jar",
    via: ["ViaVersion-5.12.0.jar", "ViaBackwards-5.12.0.jar"],
};

/// 26.3 (protocol 777): Velocity 4.2.0-30 with ViaVersion/ViaBackwards 5.12.2.
/// - Velocity 4.2.0-30 (build 30, 2026-09-14) already carries `MINECRAFT_26_3`; its `ProtocolVersion`
///   reports `MAXIMUM_VERSION = MINECRAFT_26_3, protocol 777` (dumped from the jar's own class), so it
///   accepts a 777 client and connects a 777 backend.
/// - ViaVersion 5.12.0 (2026-09-18, "Added 26.3 client support!") first shipped the forward chain
///   `v26_2to26_3` and ViaBackwards 5.12.0 its `26_3to26_2` twin. 5.12.2 (2026-10-27, both jars) is
///   the pin since 2026-11-09: 5.12.1 fixed recipe-book tag displays without a tag key in 26.3->26.2
///   (the 2026-11-08 playtest's red recipe book) and 5.12.2 item-atlas text components in
///   1.21.11->1.21.9 (that playtest's 1.21.9 client disconnect is a candidate). Release pages:
///   github.com/ViaVersion/ViaVersion/releases/tag/5.12.2 and .../ViaBackwards/releases/tag/5.12.2;
///   sha256 ViaVersion-5.12.2.jar 24e4876fefe73e08a4c87cd6c457ee0916e62dd69656631caf41e26f909d504b,
///   ViaBackwards-5.12.2.jar 9a148a80ea22074f4bd1626cdbe254a4cd998bf44e7ceaff4e285a1b6b35da42 (GitHub
///   asset digests). The seed dir (`run/play-proxy/` in the main checkout) holds both pairs.
/// Re-check on the next release: a tree whose protocol the pins do not speak needs new jars here, a
/// sha256 per jar in `tools/AGENTS`-visible form, and a proof run through the front.
pub const JARS_26_3: JarSet = JarSet {
    velocity: "velocity-4.2.0-30.jar",
    via: ["ViaVersion-5.12.2.jar", "ViaBackwards-5.12.2.jar"],
};

/// The jar set for a vanilla tree id (the tree's own release name, from `.vanilla/version.json`).
pub fn jars_for(tree: &str) -> Res<JarSet> {
    match tree {
        "26.1.2" | "26.2" => Ok(JARS_26_2),
        "26.3" => Ok(JARS_26_3),
        other => Err(format!(
            "no front jars for vanilla {other}: add its row to front::jars_for (which Velocity/Via build speaks its protocol)"
        )),
    }
}

/// Every Velocity jar any pin may name, so a front left behind by another tree's set is still
/// recognised as ours (stopped, or refused as a reused pid).
fn velocity_tokens() -> &'static [&'static str] {
    // Both pins are the same jar today; the union keeps the check correct when they diverge.
    if JARS_26_2.velocity == JARS_26_3.velocity {
        &[JARS_26_2.velocity]
    } else {
        &[JARS_26_2.velocity, JARS_26_3.velocity]
    }
}

/// Where the Velocity and Via jars were first fetched, inside the main checkout.
const SEED_DIR: &str = "run/play-proxy";
const TAP_SCRIPT: &str = "tools/decode-tap/run.sh";
/// argv fragment that proves a tap pidfile still names our process.
const TAP_TOKEN: &str = "DecodeTap";
/// The modern-forwarding secret of a slot front, in `run/t<k>/front/`.
const SECRET_FILE: &str = "forwarding.secret";
/// Client port of the oracle front.
pub const ORACLE_FRONT_PORT: u16 = 25596;

/// Refuses the front on non-unix hosts, where its signal and process handling does not exist.
pub fn require_unix() -> Res<()> {
    if cfg!(unix) {
        Ok(())
    } else {
        Err("the front needs unix: Velocity and the tap are stopped with kill -TERM and ps".into())
    }
}

/// How a slot front forwards player identity to its backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forwarding {
    /// The backend is offline behind the front: `player-info-forwarding-mode = "none"`.
    Offline,
    /// Velocity signs each login's identity with the slot's shared secret: `"modern"`.
    Modern,
}

impl Forwarding {
    /// Velocity's `player-info-forwarding-mode`.
    fn velocity_mode(self) -> &'static str {
        match self {
            Forwarding::Offline => "none",
            Forwarding::Modern => "modern",
        }
    }

    /// Client-facing Velocity port: `256<k>5` offline, `256<k>7` modern.
    pub fn client_port(self, slot: Slot) -> u16 {
        let offset = match self {
            Forwarding::Offline => 5,
            Forwarding::Modern => 7,
        };
        slot.game_port() + offset
    }
}

/// Decode-tap port of a slot: `256<k>6`.
pub fn tap_port(slot: Slot) -> u16 {
    slot.game_port() + 6
}

/// `run/t<k>/front/`.
pub fn slot_dir(ctx: &Ctx, slot: Slot) -> PathBuf {
    slot.dir(&ctx.root).join("front")
}

/// Front processes of `slot` that are alive and still ours, as `(label, pid)`.
pub fn live(ctx: &Ctx, slot: Slot) -> Res<Vec<(&'static str, u32)>> {
    let dir = slot_dir(ctx, slot);
    let mut out = Vec::new();
    if let Some(pid) = any_owned(&dir.join("velocity.pid"), velocity_tokens())? {
        out.push(("velocity", pid));
    }
    if let Owned::Ours(pid) = owned(&dir.join("tap.pid"), TAP_TOKEN)? {
        out.push(("tap", pid));
    }
    Ok(out)
}

/// The jar set the front must run for the vanilla tree this checkout serves: the tree's own
/// release id (`<root>/.vanilla/version.json`, a link in every worktree) picks it.
pub fn active_jars(root: &Path) -> Res<JarSet> {
    let tree = match crate::version::active_id_at(root) {
        Ok(id) => id,
        Err(_) => crate::version::active_id()?,
    };
    jars_for(&tree)
}

/// Starts the front for `slot` after its backend listens: the tap (only when this
/// checkout has `tools/decode-tap/run.sh`), then Velocity on the client port.
pub fn start_slot(ctx: &Ctx, slot: Slot, fwd: Forwarding) -> Res<()> {
    require_unix()?;
    let dir = slot_dir(ctx, slot);
    fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", ctx.rel(&dir)))?;
    let jars = active_jars(&ctx.root)?;
    let dist = front_dist(ctx, jars)?;
    let game = slot.game_port();
    let client = fwd.client_port(slot);

    let tap_script = ctx.root.join(TAP_SCRIPT);
    let backend = if tap_script.is_file() {
        let tap = tap_port(slot);
        let mut child = spawn_tap(ctx, &tap_script, slot, &dir, tap)?;
        write_pid(&dir.join("tap.pid"), child.id())?;
        wait_listen(&mut child, tap, &dir.join("tap.log"), start_timeout(), "tap")?;
        println!(
            "tap      127.0.0.1:{tap} -> 127.0.0.1:{game}, report {} (pid {})",
            ctx.rel(&dir.join("tap-report.json")),
            child.id()
        );
        tap
    } else {
        println!(
            "front: tap unavailable ({TAP_SCRIPT} not in {}); velocity goes straight to the backend",
            ctx.root.display()
        );
        game
    };

    stage(&dist, &dir, jars, &velocity_toml(&format!("beichen t{} front", slot.k), client, "b", backend, fwd))?;
    let mut child = spawn_velocity(Some(slot), &dir, jars)?;
    write_pid(&dir.join("velocity.pid"), child.id())?;
    wait_listen(&mut child, client, &dir.join("velocity.log"), start_timeout(), "velocity")?;
    println!("front    127.0.0.1:{client} -> 127.0.0.1:{backend} (velocity pid {})", child.id());
    Ok(())
}

/// Stops the front of `slot`: Velocity first, so no client reaches the backend
/// while it drains, then the tap.
pub fn stop_slot(ctx: &Ctx, slot: Slot) -> Res<()> {
    let dir = slot_dir(ctx, slot);
    stop_velocity(&dir.join("velocity.pid"), &format!("slot {} front velocity", slot.k))?;
    stop_pidfile(&dir.join("tap.pid"), TAP_TOKEN, &format!("slot {} front tap", slot.k))?;
    Ok(())
}

/// `cargo xtask oracle-front start|stop`.
pub fn oracle_front(args: &[String]) -> Res<i32> {
    require_unix()?;
    let ctx = Ctx::new()?;
    let dir = ctx.root.join("run").join("front-oracle");
    match args.first().map(String::as_str) {
        Some("start") => oracle_start(&ctx, &dir)?,
        Some("stop") => stop_velocity(&dir.join("velocity.pid"), "oracle front")?,
        _ => return Err("usage: oracle-front start|stop".into()),
    }
    Ok(0)
}

fn oracle_start(ctx: &Ctx, dir: &Path) -> Res<()> {
    let pidfile = dir.join("velocity.pid");
    if let Some(pid) = any_owned(&pidfile, velocity_tokens())? {
        return Err(format!("oracle front already running (pid {pid}); `oracle-front stop` first"));
    }
    if let Owned::Foreign(pid) = owned(&pidfile, velocity_tokens()[0])? {
        return Err(format!(
            "{} names pid {pid}, which is not the oracle front — remove it by hand",
            ctx.rel(&pidfile)
        ));
    }
    if !sys::listening_pids(ORACLE_FRONT_PORT)?.is_empty() {
        return Err(format!("port {ORACLE_FRONT_PORT} is already listening"));
    }
    if sys::listening_pids(ORACLE_GAME_PORT)?.is_empty() {
        return Err(format!(
            "the oracle is not listening on {ORACLE_GAME_PORT} — start it first (`systemctl --user start beichen-oracle`)"
        ));
    }
    let jars = active_jars(&ctx.root)?;
    let dist = front_dist(ctx, jars)?;
    fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", ctx.rel(dir)))?;
    let toml = velocity_toml("beichen oracle front", ORACLE_FRONT_PORT, "o", ORACLE_GAME_PORT, Forwarding::Offline);
    stage(&dist, dir, jars, &toml)?;
    let mut child = spawn_velocity(None, dir, jars)?;
    write_pid(&pidfile, child.id())?;
    if let Err(e) = wait_listen(&mut child, ORACLE_FRONT_PORT, &dir.join("velocity.log"), start_timeout(), "oracle front") {
        let _ = stop_velocity(&pidfile, "oracle front");
        return Err(e);
    }
    println!("oracle front 127.0.0.1:{ORACLE_FRONT_PORT} -> 127.0.0.1:{ORACLE_GAME_PORT} (velocity pid {})", child.id());
    Ok(())
}

// --- files -----------------------------------------------------------------

/// `run/front-dist/`: Velocity and the Via jars. Seeded once from the main
/// checkout's `run/play-proxy/`, since `run/` is git-ignored per checkout.
fn front_dist(ctx: &Ctx, jars: JarSet) -> Res<PathBuf> {
    let dist = ctx.root.join("run").join("front-dist");
    let dist_files = dist_layout(jars, &dist);
    if dist_files.iter().all(|(_, dst)| dst.is_file()) {
        return Ok(dist);
    }
    let seed = worktree::main_checkout()?.join(SEED_DIR);
    for (rel, dst) in &dist_files {
        let src = seed.join(rel);
        if !src.is_file() {
            return Err(format!(
                "cannot seed run/front-dist: {} missing (the play proxy jars live in the main checkout's {SEED_DIR})",
                src.display()
            ));
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::copy(&src, dst).map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
    }
    println!("seeded {} from {}", ctx.rel(&dist), seed.display());
    Ok(dist)
}

/// `(path relative to the seed dir, path under the dist dir)` for each jar of `jars`.
fn dist_layout(jars: JarSet, dist: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut v = vec![(PathBuf::from(jars.velocity), dist.join(jars.velocity))];
    for jar in jars.via {
        v.push((PathBuf::from("plugins").join(jar), dist.join("plugins").join(jar)));
    }
    v
}

/// Copies the jars of `jars` into `dir` and writes its `velocity.toml`. Each jar goes
/// through a temp file and a rename, so a JVM still running from `dir` keeps its inode.
/// A jar of an earlier set left in `dir` is removed first: Velocity loads every jar in
/// `plugins/`, and two Via builds at once refuse to start.
fn stage(dist: &Path, dir: &Path, jars: JarSet, toml: &str) -> Res<()> {
    fs::create_dir_all(dir.join("plugins")).map_err(|e| format!("mkdir {}: {e}", dir.join("plugins").display()))?;
    let keep = dist_layout(jars, dir);
    for entry in fs::read_dir(dir.join("plugins")).map_err(|e| format!("read {}/plugins: {e}", dir.display()))? {
        let path = entry.map_err(|e| format!("read {}/plugins: {e}", dir.display()))?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let wanted = name.starts_with("ViaVersion-") || name.starts_with("ViaBackwards-");
        if wanted && !keep.iter().any(|(_, dst)| dst == &path) {
            fs::remove_file(&path).map_err(|e| format!("remove stale {}: {e}", path.display()))?;
        }
    }
    for (rel, dst) in &keep {
        let src = dist.join(rel);
        let tmp = dst.with_extension("part");
        fs::copy(&src, &tmp).map_err(|e| format!("copy {} -> {}: {e}", src.display(), tmp.display()))?;
        fs::rename(&tmp, dst).map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), dst.display()))?;
    }
    // The proxy jar of another release, if a slot was last served by a different tree.
    for entry in fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        let path = entry.map_err(|e| format!("read {}: {e}", dir.display()))?.path();
        if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("velocity-"))
            && path.file_name().and_then(|n| n.to_str()) != Some(jars.velocity)
        {
            fs::remove_file(&path).map_err(|e| format!("remove stale {}: {e}", path.display()))?;
        }
    }
    fs::write(dir.join("velocity.toml"), toml).map_err(|e| format!("write {}/velocity.toml: {e}", dir.display()))
}

/// The `forwarding` value of a backend's server.toml. Modern forwarding writes the
/// slot's shared secret into the front dir first; Velocity reads the same file.
pub fn backend_forwarding(ctx: &Ctx, slot: Slot, fwd: Option<Forwarding>) -> Res<String> {
    if fwd != Some(Forwarding::Modern) {
        return Ok("\"none\"".into());
    }
    let dir = slot_dir(ctx, slot);
    fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", ctx.rel(&dir)))?;
    let path = dir.join(SECRET_FILE);
    fs::write(&path, forwarding_secret()?).map_err(|e| format!("write {}: {e}", ctx.rel(&path)))?;
    Ok(format!("{{ velocity_secret_file = \"run/t{}/front/{SECRET_FILE}\" }}", slot.k))
}

/// 24 random bytes as lowercase hex, the shape of `openssl rand -hex 24`
/// (deploy/proxy/velocity.toml). Velocity reads the file as-is, so no newline.
fn forwarding_secret() -> Res<String> {
    let mut bytes = [0u8; 24];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("read /dev/urandom: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// `velocity.toml` for one front: offline auth, one server `name` at `backend`,
/// and player info forwarded as `fwd` says (the secret is read from `forwarding-secret-file`).
/// Keys follow Velocity 4.2's `default-velocity.toml` (config-version 2.9).
pub fn velocity_toml(motd: &str, bind: u16, name: &str, backend: u16, fwd: Forwarding) -> String {
    let mode = fwd.velocity_mode();
    format!(
        r#"config-version = "2.9"
bind = "127.0.0.1:{bind}"
motd = "{motd}"
show-max-players = 100
online-mode = false
force-key-authentication = false
prevent-client-proxy-connections = false
player-info-forwarding-mode = "{mode}"
forwarding-secret-file = "forwarding.secret"
announce-forge = false
kick-existing-players = false
sample-players-in-ping = false
enable-player-address-logging = true

[ping-passthrough]
version = false
players = false
description = false
favicon = false
modinfo = false

[packet-limiter]
interval = 7
packets-per-second = -1
bytes-per-second = -1
decompressed-bytes-per-second = 5242880

[servers]
{name} = "127.0.0.1:{backend}"
try = ["{name}"]

[forced-hosts]

[advanced]
compression-threshold = 256
compression-level = -1
login-ratelimit = 0
connection-timeout = 5000
read-timeout = 30000
haproxy-protocol = false
tcp-fast-open = false
bungee-plugin-message-channel = true
show-ping-requests = false
failover-on-unexpected-server-disconnect = true
announce-proxy-commands = true
log-command-executions = false
log-player-connections = true
accepts-transfers = false
enable-reuse-port = false
command-rate-limit = 50
forward-commands-if-rate-limited = true
kick-after-rate-limited-commands = 0
tab-complete-rate-limit = 10
kick-after-rate-limited-tab-completes = 0
"#
    )
}

// --- processes -------------------------------------------------------------

/// `JAVA_HOME` when it names a JDK with a `java` binary.
fn java_home() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("JAVA_HOME")?);
    home.join("bin").join(format!("java{}", std::env::consts::EXE_SUFFIX)).is_file().then_some(home)
}

/// The JDK `java`: `$JAVA_HOME/bin/java`, else the first `java` on PATH.
fn java_bin() -> Res<PathBuf> {
    let exe = format!("java{}", std::env::consts::EXE_SUFFIX);
    if let Some(home) = java_home() {
        return Ok(home.join("bin").join(exe));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(&exe);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err("no java: set JAVA_HOME to a JDK 25 or put one on PATH".into())
}

/// Velocity's JVM arguments, as one fn so a test can pin them: `-Dterminal.jline=false`
/// (BEFORE `-jar`, so the JVM takes it) keeps TerminalConsoleAppender from building a
/// JLine terminal at all — `initializeTerminal` reads the property, the documented
/// "Supported environments" override (github.com/Minecrell/TerminalConsoleAppender README).
/// With the front's stdin at /dev/null JLine's input pump (the `JLine terminal` thread)
/// loops on EOF and burns ~0.2 core on the bench cpus (tools/bench/RESULTS.md 2026-11-21).
/// With no terminal, `SimpleTerminalConsole.start()` falls back to a BufferedReader on
/// System.in whose `readLine()` returns null at EOF, so the console loop exits instead of
/// spinning (`readCommands(InputStream)` checks the line for null; an EOF here does NOT
/// shut the proxy down — the lifecycle is our SIGTERM on the pidfile, unchanged).
fn velocity_args(jar: &str) -> Vec<&str> {
    vec!["-Dterminal.jline=false", "-jar", jar]
}

/// `slot` is `None` for the oracle front (WSL, never scoped).
fn spawn_velocity(slot: Option<Slot>, dir: &Path, jars: JarSet) -> Res<Child> {
    let java = java_bin()?;
    let log_path = dir.join("velocity.log");
    let log = File::create(&log_path).map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = match slot {
        Some(slot) => sys::scoped_command(slot.k, "front", &java),
        None => Command::new(&java),
    };
    cmd.args(velocity_args(jars.velocity))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    sys::detach(&mut cmd);
    cmd.spawn().map_err(|e| format!("spawn {}: {e}", java.display()))
}

/// `tools/decode-tap/run.sh` execs the JVM, so the child pid is the tap itself
/// and its shutdown hook writes the final report on TERM.
fn spawn_tap(ctx: &Ctx, script: &Path, slot: Slot, dir: &Path, tap: u16) -> Res<Child> {
    let log_path = dir.join("tap.log");
    let log = File::create(&log_path).map_err(|e| format!("create {}: {e}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = sys::scoped_command(slot.k, "tap", "bash");
    cmd.arg(script)
        .arg("--listen")
        .arg(format!("127.0.0.1:{tap}"))
        .arg("--target")
        .arg(format!("127.0.0.1:{}", slot.game_port()))
        .arg("--report")
        .arg(dir.join("tap-report.json"))
        .current_dir(&ctx.root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    // The tap decodes with the vanilla tree the server speaks: `run.sh` reads
    // VANILLA_DIR (default `.vanilla`, the active release), so pass it through.
    cmd.env("VANILLA_DIR", std::env::var_os("VANILLA_DIR").unwrap_or_else(|| ".vanilla".into()));
    if let Some(home) = java_home() {
        cmd.env("JDK", home);
    }
    sys::detach(&mut cmd);
    cmd.spawn().map_err(|e| format!("spawn tap: {e}"))
}

/// Waits until `port` is owned by the child, the child exits, or the timeout passes.
fn wait_listen(child: &mut Child, port: u16, log: &Path, timeout: Duration, what: &str) -> Res<()> {
    let pid = child.id();
    let deadline = Instant::now() + timeout;
    loop {
        if sys::listening_pids(port)?.contains(&pid) {
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                return Err(format!("{what} exited early ({st})\n--- log tail ---\n{}", sys::tail(log, 30)));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("try_wait: {e}")),
        }
        if Instant::now() > deadline {
            let _ = sys::kill_process(pid);
            return Err(format!(
                "{what}: timeout after {}s waiting for port {port}\n--- log tail ---\n{}",
                timeout.as_secs(),
                sys::tail(log, 30)
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn start_timeout() -> Duration {
    Duration::from_secs(
        std::env::var("XTASK_SERVE_TIMEOUT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(120),
    )
}

fn write_pid(path: &Path, pid: u32) -> Res<()> {
    fs::write(path, format!("{pid}\n")).map_err(|e| format!("write {}: {e}", path.display()))
}

/// What a front pidfile says about its process.
enum Owned {
    Absent,
    Dead,
    Ours(u32),
    /// Alive, but its argv no longer names our process: a reused pid.
    Foreign(u32),
}

fn owned(pidfile: &Path, token: &str) -> Res<Owned> {
    let text = match fs::read_to_string(pidfile) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Owned::Absent),
        Err(e) => return Err(format!("read {}: {e}", pidfile.display())),
    };
    let pid: u32 = text
        .trim()
        .parse()
        .map_err(|_| format!("pidfile {} is corrupt", pidfile.display()))?;
    if !sys::is_running(pid)? {
        return Ok(Owned::Dead);
    }
    // `-ww` keeps the full argv: the tap's class name sits after a long classpath.
    let argv = sys::output("ps", ["-ww", "-o", "args=", "-p", &pid.to_string()])?;
    Ok(if argv.contains(token) { Owned::Ours(pid) } else { Owned::Foreign(pid) })
}

/// The pid of `pidfile` when its process is ours under any of `tokens`.
fn any_owned(pidfile: &Path, tokens: &[&str]) -> Res<Option<u32>> {
    for token in tokens {
        if let Owned::Ours(pid) = owned(pidfile, token)? {
            return Ok(Some(pid));
        }
    }
    Ok(None)
}

/// Stops a Velocity process whose jar came from any pin's jar set (a front started before the
/// active tree changed still names its own jar in argv).
fn stop_velocity(pidfile: &Path, label: &str) -> Res<()> {
    for token in velocity_tokens() {
        if let Owned::Ours(_) = owned(pidfile, token)? {
            return stop_pidfile(pidfile, token, label);
        }
    }
    // Absent, dead, or a reused pid: `stop_pidfile` reports each of those itself.
    stop_pidfile(pidfile, velocity_tokens()[0], label)
}

/// SIGTERM, wait for the process to exit (Velocity and the tap write their
/// final state on TERM), then SIGKILL after 30 s. A reused pid is refused.
fn stop_pidfile(pidfile: &Path, token: &str, label: &str) -> Res<()> {
    match owned(pidfile, token)? {
        Owned::Absent => {}
        Owned::Dead => {
            let _ = fs::remove_file(pidfile);
            println!("{label}: process already dead — pidfile removed");
        }
        Owned::Foreign(pid) => {
            return Err(format!(
                "{label}: pid {pid} is not ours (argv no longer names {token}) — refusing to kill; remove {} by hand",
                pidfile.display()
            ));
        }
        Owned::Ours(pid) => {
            signal(pid, "TERM")?;
            let deadline = Instant::now() + Duration::from_secs(30);
            while sys::is_running(pid)? {
                if Instant::now() > deadline {
                    signal(pid, "KILL")?;
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let _ = fs::remove_file(pidfile);
            println!("{label} stopped (pid {pid})");
        }
    }
    Ok(())
}

fn signal(pid: u32, sig: &str) -> Res<()> {
    let st = Command::new("kill")
        .args([format!("-{sig}"), pid.to_string()])
        .status()
        .map_err(|e| format!("kill: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("kill -{sig} {pid} failed ({st})"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_four_front_ports() {
        let slot = Slot { k: 4 };
        assert_eq!(slot.game_port(), 25640);
        assert_eq!(Forwarding::Offline.client_port(slot), 25645);
        assert_eq!(Forwarding::Modern.client_port(slot), 25647);
        assert_eq!(tap_port(slot), 25646);
    }

    #[test]
    fn front_ports_stay_inside_their_slot_and_clear_the_oracle_front() {
        for k in 0..=crate::MAX_SLOT {
            let slot = Slot { k };
            assert_eq!(Forwarding::Offline.client_port(slot) - slot.game_port(), 5);
            assert_eq!(Forwarding::Modern.client_port(slot) - slot.game_port(), 7);
            assert_eq!(tap_port(slot) - slot.game_port(), 6);
            for fwd in [Forwarding::Offline, Forwarding::Modern] {
                assert_ne!(fwd.client_port(slot), ORACLE_FRONT_PORT);
            }
            assert_ne!(tap_port(slot), ORACLE_FRONT_PORT);
        }
    }

    #[test]
    fn slot_ports_never_overlap_across_both_blocks() {
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for k in 0..=crate::MAX_SLOT {
            let slot = Slot { k };
            assert!(!slot.collides_oracle());
            // game, game+5 (front), game+6 (tap), game+7 (modern front), RCON
            for port in [slot.game_port(), slot.game_port() + 5, slot.game_port() + 6, slot.game_port() + 7, slot.rcon_port()] {
                assert!(Slot::is_slot_port(port), "slot {k} port {port} outside the slot ranges");
                assert!(seen.insert(port), "slot {k} port {port} used twice");
            }
        }
        // Lane 2 of the gate: slots 10 and 11 sit in their own block.
        assert_eq!(Slot { k: 10 }.game_port(), 25800);
        assert_eq!(Slot { k: 11 }.game_port(), 25810);
        assert_eq!(Slot { k: 10 }.rcon_port(), 25900);
        assert_eq!(Slot { k: 11 }.rcon_port(), 25910);
        assert_eq!(Forwarding::Offline.client_port(Slot { k: 11 }), 25815);
        assert!(Slot::parse("12").is_err());
    }

    #[test]
    fn velocity_toml_routes_to_the_given_backend_with_its_forwarding_mode() {
        for fwd in [Forwarding::Offline, Forwarding::Modern] {
            let text = velocity_toml("t4", 25645, "b", 25646, fwd);
            let t: toml::Table = text.parse().expect("velocity.toml must be valid TOML");
            assert_eq!(t["config-version"].as_str(), Some("2.9"));
            assert_eq!(t["bind"].as_str(), Some("127.0.0.1:25645"));
            assert_eq!(t["online-mode"].as_bool(), Some(false));
            assert_eq!(t["player-info-forwarding-mode"].as_str(), Some(fwd.velocity_mode()));
            assert_eq!(t["forwarding-secret-file"].as_str(), Some(SECRET_FILE));
            let servers = t["servers"].as_table().expect("[servers]");
            assert_eq!(servers["b"].as_str(), Some("127.0.0.1:25646"));
            let try_list: Vec<&str> = servers["try"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
            assert_eq!(try_list, vec!["b"]);
        }
    }

    #[test]
    fn forwarding_secret_is_24_random_bytes_as_lowercase_hex() {
        let secret = forwarding_secret().expect("read /dev/urandom");
        assert_eq!(secret.len(), 48);
        assert!(secret.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_ne!(secret, forwarding_secret().unwrap());
    }

    #[test]
    fn dist_layout_names_the_seeded_jars() {
        let names: Vec<String> = dist_layout(JARS_26_2, Path::new("/d"))
            .into_iter()
            .map(|(rel, _)| rel.display().to_string())
            .collect();
        assert_eq!(
            names,
            vec![
                "velocity-4.2.0-30.jar",
                "plugins/ViaVersion-5.12.0.jar",
                "plugins/ViaBackwards-5.12.0.jar",
            ]
        );
    }

    /// The 26.3 stack is a measured choice, not a placeholder: Velocity 4.2.0-30 reports
    /// `MAXIMUM_VERSION = MINECRAFT_26_3` (777) and ViaVersion/ViaBackwards 5.12.x ship the
    /// `v26_2to26_3` forward chain and its backwards twin (26.3 pins 5.12.2, see `JARS_26_3`). This
    /// test pins the mapping so a later edit has to state a new jar set AND prove it through the
    /// front (`tools/AGENT-HARNESS.md`, "Gate at 26.3").
    #[test]
    fn a_tree_id_picks_its_front_jars_and_unknown_trees_fail_closed() {
        assert_eq!(jars_for("26.2").unwrap(), JARS_26_2);
        assert_eq!(jars_for("26.1.2").unwrap(), JARS_26_2);
        assert_eq!(jars_for("26.3").unwrap(), JARS_26_3);
        // Every pinned release must resolve: an unlisted pin would make every front fail at 03:00.
        for pin in ["26.1.2", "26.2", "26.3"] {
            assert!(jars_for(pin).is_ok(), "{pin} has no front jar set");
        }
        let err = jars_for("26.4").unwrap_err();
        assert!(err.contains("no front jars for vanilla 26.4"), "{err}");
        // The tap token is independent of the proxy jar, so a jar bump never orphans a tap.
        assert!(!TAP_TOKEN.is_empty());
        assert!(velocity_tokens().contains(&JARS_26_2.velocity));
        assert!(velocity_tokens().contains(&JARS_26_3.velocity));
    }

    /// `stage` must drop a jar of the other set: Velocity loads every jar in `plugins/`, and two
    /// Via builds at once refuse to start.
    #[test]
    fn stage_removes_the_other_release_jars_and_keeps_its_own() {
        let dir = std::env::temp_dir().join(format!("xtask-front-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dist = dir.join("dist");
        fs::create_dir_all(dist.join("plugins")).unwrap();
        for name in [JARS_26_2.velocity, "velocity-9.9.9-1.jar"] {
            fs::write(dist.join(name), "proxy").unwrap();
        }
        for name in ["ViaVersion-5.12.0.jar", "ViaBackwards-5.12.0.jar"] {
            fs::write(dist.join("plugins").join(name), "via").unwrap();
        }
        let slot = dir.join("t4");
        fs::create_dir_all(slot.join("plugins")).unwrap();
        fs::write(slot.join("velocity-9.9.9-1.jar"), "old proxy").unwrap();
        fs::write(slot.join("plugins/ViaVersion-5.11.0.jar"), "old via").unwrap();
        fs::write(slot.join("plugins/ViaVersion-5.12.0.jar"), "old via").unwrap();
        stage(&dist, &slot, JARS_26_2, "toml").expect("stage");
        let mut jars: Vec<String> = fs::read_dir(&slot)
            .unwrap()
            .chain(fs::read_dir(slot.join("plugins")).unwrap())
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".jar"))
            .collect();
        jars.sort();
        assert_eq!(jars, vec!["ViaBackwards-5.12.0.jar", "ViaVersion-5.12.0.jar", "velocity-4.2.0-30.jar"]);
        assert_eq!(fs::read_to_string(slot.join("velocity.toml")).unwrap(), "toml");
        let _ = fs::remove_dir_all(&dir);
    }

    /// `-Dterminal.jline=false` is what keeps a /dev/null stdin from spinning JLine's
    /// input pump; it must stay a JVM `-D` (before `-jar`), not a program arg Velocity's
    /// option parser would see.
    #[test]
    fn velocity_args_disable_jline_before_the_jar() {
        let args = velocity_args(JARS_26_2.velocity);
        assert_eq!(args, vec!["-Dterminal.jline=false", "-jar", "velocity-4.2.0-30.jar"]);
    }
}
