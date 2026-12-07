//! serve/stop/status/suite/bots — slot-scoped server lifecycle.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use crate::front;
use crate::sys::{self, Rcon};
use crate::{Res, Slot, RCON_PASS};

/// Repo root (git top-level of the cwd) — all slot paths hang off this.
pub struct Ctx {
    pub root: PathBuf,
}

impl Ctx {
    pub fn new() -> Res<Ctx> {
        let out = sys::output("git", ["rev-parse", "--show-toplevel"])?;
        let line = out.lines().next().unwrap_or("").trim();
        if line.is_empty() {
            return Err("git rev-parse --show-toplevel returned nothing".into());
        }
        Ok(Ctx { root: PathBuf::from(line) })
    }
    pub fn rel<'a>(&self, p: &'a Path) -> String {
        p.strip_prefix(&self.root)
            .unwrap_or(p)
            .display()
            .to_string()
            .replace('\\', "/")
    }
}

fn read_pidfile(slot: Slot, ctx: &Ctx) -> Res<Option<u32>> {
    let path = slot.pidfile(&ctx.root);
    match fs::read_to_string(&path) {
        Ok(text) => match text.trim().parse::<u32>() {
            Ok(pid) => Ok(Some(pid)),
            Err(_) => Err(format!("pidfile {} is corrupt", ctx.rel(&path))),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", ctx.rel(&path))),
    }
}

/// Slots under `root` with a live backend or live front processes: the same
/// test `status` uses. A corrupt pidfile is an error, so callers fail closed.
pub fn alive_slots(root: &Path) -> Res<Vec<(u8, u32)>> {
    let ctx = Ctx { root: root.to_path_buf() };
    let mut alive = Vec::new();
    for k in 0..=crate::MAX_SLOT {
        let slot = Slot { k };
        if let Some(pid) = read_pidfile(slot, &ctx)? {
            if sys::is_running(pid)? {
                alive.push((k, pid));
            }
        }
        for (_, pid) in front::live(&ctx, slot)? {
            alive.push((k, pid));
        }
    }
    Ok(alive)
}

fn remove_pidfile(slot: Slot, ctx: &Ctx) {
    let _ = fs::remove_file(slot.pidfile(&ctx.root));
}

// --- serve -----------------------------------------------------------------

pub fn serve(args: &[String]) -> Res<i32> {
    let ctx = Ctx::new()?;
    let mut slot = None;
    let mut profile: Option<String> = None;
    let mut world: Option<String> = None;
    let mut fresh = false;
    let mut release = false;
    let mut max_players: Option<i32> = None;
    let mut bin: Option<PathBuf> = None;
    let mut perms_url_file: Option<PathBuf> = None;
    let mut server_set: Vec<(String, String, String)> = Vec::new();
    let mut front: Option<front::Forwarding> = None;
    let mut gate_lane = false;
    let mut plugins_from: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                profile = Some(args.get(i + 1).ok_or("--profile needs a value")?.clone());
                i += 1;
            }
            "--world" => {
                world = Some(args.get(i + 1).ok_or("--world needs a value")?.clone());
                i += 1;
            }
            "--max-players" => {
                max_players = Some(
                    args.get(i + 1)
                        .ok_or("--max-players needs a value")?
                        .parse()
                        .map_err(|_| "--max-players must be a number")?,
                );
                i += 1;
            }
            "--bin" => {
                bin = Some(PathBuf::from(args.get(i + 1).ok_or("--bin needs a value")?));
                i += 1;
            }
            // A guest bundle to stage instead of this checkout's build: `<name>.wasm`,
            // `<name>.toml` and `<name>/` per profile plugin. The gate's paired perf runs
            // an older `--bin` with the guest built from that binary's own tree (a guest
            // of a newer plugin ABI does not load in it).
            "--plugins-from" => {
                plugins_from = Some(PathBuf::from(args.get(i + 1).ok_or("--plugins-from needs a value")?));
                i += 1;
            }
            "--perms-url-file" => {
                perms_url_file = Some(PathBuf::from(
                    args.get(i + 1).ok_or("--perms-url-file needs a value")?,
                ));
                i += 1;
            }
            // `key=value` or `table.key=value` replaces that key in the rendered server.toml (repeatable): the way a run
            // sets a value serve does not render, e.g. `drop_second_position_packet = true`.
            "--server-set" => {
                let kv = args.get(i + 1).ok_or("--server-set needs key=value")?;
                let (key, value) = kv.split_once('=').ok_or("--server-set needs key=value")?;
                let (section, key) = key.trim().rsplit_once('.').unwrap_or(("", key.trim()));
                server_set.push((section.to_string(), key.to_string(), value.trim().to_string()));
                i += 1;
            }
            "--fresh" => fresh = true,
            "--front" | "--front-modern" => {
                let mode = if args[i] == "--front" { front::Forwarding::Offline } else { front::Forwarding::Modern };
                if front.is_some_and(|f| f != mode) {
                    return Err("--front and --front-modern are exclusive".into());
                }
                front = Some(mode);
            }
            "--release" => release = true,
            // Passed only by the gate (`Gate::serve_slot`): the lane slots are its alone.
            "--gate-lane" => gate_lane = true,
            other => {
                if other.starts_with('-') {
                    return Err(format!("unknown flag {other}"));
                }
                if slot.is_some() {
                    return Err(format!("unexpected argument {other}"));
                }
                slot = Some(Slot::parse(other)?);
            }
        }
        i += 1;
    }
    let slot = slot.ok_or("serve needs a slot <k>")?;
    let profile = profile.ok_or("serve needs --profile <name> (profiles/<name>.toml)")?;
    if slot.collides_oracle() {
        return Err("refusing oracle ports".into());
    }
    if crate::gate::is_gate_slot(slot.k) && !gate_lane {
        // Prevent worker servers from colliding with reserved gate slots.
        return Err(format!(
            "slot {} belongs to a gate lane (gate slots 7, 8, 10, 11); workers use 4, 5, 6 or 9 \
             (docs/plan/worker-contract.md rule 5)",
            slot.k
        ));
    }
    if front.is_some() {
        front::require_unix()?;
    }

    // The profile file must exist before we stage a world or spawn a
    // process — a missing profile must not surface as a log tail.
    let profile_path = ctx.root.join("profiles").join(format!("{profile}.toml"));
    if !profile_path.is_file() {
        return Err(format!(
            "profile '{profile}' not found at {}",
            ctx.rel(&profile_path)
        ));
    }
    // `plugins = ["<name>", …]` — wasm artifacts to stage into the slot's
    // `plugins/` dir (the profile's guest plugins).
    let plugins = profile_plugins(&profile_path);
    let stages: Vec<PluginStage> = plugins.iter()
        .map(|name| plugin_stage(&ctx.root, name)).collect::<Res<_>>()?;

    // Refuse a live pidfile even if the port is not bound yet (mid-boot),
    // so a second serve can never orphan a starting server.
    if let Some(pid) = read_pidfile(slot, &ctx)? {
        if sys::is_running(pid)? {
            return Err(format!(
                "slot {0} already has a live server (pid {pid}) — `cargo xtask stop {0}` first",
                slot.k
            ));
        }
    }
    // Front processes of an earlier serve would still hold the client and tap ports.
    if let Some((label, pid)) = front::live(&ctx, slot)?.into_iter().next() {
        return Err(format!(
            "slot {0} front still running ({label} pid {pid}) — `cargo xtask stop {0}` first",
            slot.k
        ));
    }

    // Port pre-flight: refuse to touch a busy slot.
    let listeners = sys::listeners()?;
    let mut ports = vec![slot.game_port(), slot.rcon_port()];
    if let Some(fwd) = front {
        ports.extend([fwd.client_port(slot), front::tap_port(slot)]);
    }
    for port in ports {
        if let Some(pid) = listeners.get(&port) {
            if read_pidfile(slot, &ctx)? == Some(*pid) {
                return Err(format!("slot {} already running (pid {pid})", slot.k));
            }
            return Err(format!(
                "port {port} already owned by pid {pid} — pick another slot \
                 (or `cargo xtask stop {k}` if it is ours)",
                k = slot.k
            ));
        }
    }

    // A CLI world overrides the plugins' staging defaults. Multiple plugins must agree.
    let mut staged_world = None;
    for stage in &stages {
        if let Some(name) = &stage.world {
            if staged_world.is_some_and(|previous| previous != name) {
                return Err("profile plugins specify conflicting staging worlds".into());
            }
            staged_world = Some(name);
        }
    }
    let src_name = world.unwrap_or_else(|| staged_world.cloned().unwrap_or_else(|| "oracle-copy".into()));
    let src = ctx.root.join("run").join("worlds").join(&src_name);
    if !src.is_dir() {
        return Err(format!("source world run/worlds/{src_name} missing"));
    }
    let dst = slot.world(&ctx.root);
    if src == dst {
        return Err("cannot stage a slot world onto itself".into());
    }
    let mut copied = false;
    if dst.exists() && fresh {
        fs::remove_dir_all(&dst).map_err(|e| format!("rm {}: {e}", ctx.rel(&dst)))?;
    }
    if !dst.exists() {
        println!("staging run/worlds/{src_name} → {}", ctx.rel(&dst));
        sys::copy_dir(&src, &dst)?;
        copied = true;
    }
    // Fresh plugin worlds must not carry stale plugin state or player saves.
    if staged_world.is_some() && (copied || fresh) {
        for sub in plugins.iter().map(String::as_str).chain(std::iter::once("players")) {
            let p = dst.join(sub);
            if p.exists() {
                fs::remove_dir_all(&p).map_err(|e| format!("rm {}: {e}", ctx.rel(&p)))?;
            }
        }
    }
    // A fresh serve restarts the front as well: its pidfiles, logs and tap report go.
    if front.is_some() && fresh {
        let dir = front::slot_dir(&ctx, slot);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("rm {}: {e}", ctx.rel(&dir)))?;
        }
    }

    // Write run/t<k>/server.toml (BeichenMC-only keys) and server.properties
    // (the vanilla keys, incl. the slot ports). A stale beichenmc.yml of an
    // earlier serve would shadow the new profile's seed, so it goes.
    fs::create_dir_all(slot.dir(&ctx.root)).map_err(|e| e.to_string())?;
    fs::create_dir_all(slot.dir(&ctx.root).join("plugins")).map_err(|e| e.to_string())?;
    let stale = slot.dir(&ctx.root).join("beichenmc.yml");
    if stale.exists() {
        fs::remove_file(&stale).map_err(|e| format!("remove stale {}: {e}", ctx.rel(&stale)))?;
    }
    // Stage the profile's wasm plugins: `<name>.wasm`, `<name>.toml` and the
    // `data/` dir (as `<name>/`) into run/t<k>/plugins/.
    unstage_foreign_profile_plugins(&ctx, slot, &plugins)?;
    for (name, stage) in plugins.iter().zip(&stages) {
        if let Some(dir) = plugins_from.as_deref() {
            if !dir.join(format!("{name}.wasm")).is_file() {
                // A paired perf run serves an older binary with the guests of its own tree; a guest the
                // current profile added after that tree has no build there (the baseline side runs
                // without it), and a copy staged by an earlier run must not leak into it.
                let staged = slot.dir(&ctx.root).join("plugins");
                let _ = fs::remove_file(staged.join(format!("{name}.wasm")));
                let _ = fs::remove_file(staged.join(format!("{name}.toml")));
                println!("plugin {name}: not in --plugins-from {} (its tree has no such guest), not staged", dir.display());
                continue;
            }
        }
        stage_plugin(&ctx, slot, name, stage, fresh, plugins_from.as_deref())?;
    }
    // Meetups runs the production LPC chat. Split slice 5 moved `[chat]` out of server.toml into the chat guest's
    // `plugins/chat/config.yml`, whose `enabled` is off by default (docs/plan/base-plugin-split.md, slice 5 ops step),
    // so switch it on there. A paired baseline whose tree has no chat guest stages none and gets no file.
    let staged = slot.dir(&ctx.root).join("plugins");
    if profile == "meetups" && staged.join("chat.wasm").is_file() {
        let dir = staged.join("chat");
        fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", ctx.rel(&dir)))?;
        let cfg = dir.join("config.yml");
        fs::write(&cfg, "enabled: true\n").map_err(|e| format!("write {}: {e}", ctx.rel(&cfg)))?;
    }
    let forwarding = front::backend_forwarding(&ctx, slot, front)?;
    let toml = render_config(&ctx, slot, &profile, perms_url_file.as_deref(), &forwarding, &server_set)?;
    let cfg_path = slot.config(&ctx.root);
    fs::write(&cfg_path, &toml).map_err(|e| format!("write {}: {e}", ctx.rel(&cfg_path)))?;
    let props_path = slot.dir(&ctx.root).join("server.properties");
    let props = render_properties(&ctx, slot, &profile, max_players)?;
    fs::write(&props_path, &props).map_err(|e| format!("write {}: {e}", ctx.rel(&props_path)))?;
    let eula_path = slot.dir(&ctx.root).join("eula.txt");
    fs::write(
        &eula_path,
        "# Auto-accepted for local test slot (https://aka.ms/MinecraftEULA)\neula=true\n",
    )
    .map_err(|e| format!("write {}: {e}", ctx.rel(&eula_path)))?;
    println!("wrote {}", ctx.rel(&cfg_path));

    // Build or locate the binary.
    let exe = match &bin {
        Some(p) => {
            let p = if p.is_absolute() { p.clone() } else { ctx.root.join(p) };
            if !p.is_file() {
                return Err(format!("--bin {} does not exist", p.display()));
            }
            p
        }
        None => build_server(&ctx, release)?,
    };
    println!("bin   {}", exe.display());

    // Spawn detached: null stdin, stdout+stderr → run/t<k>/server.log, and
    // (via sys::detach) no inherited copy of the caller's stdout/stderr
    // pipes — otherwise `cargo xtask serve … | cat` never sees EOF.
    let log_path = slot.log(&ctx.root);
    rotate_logs(&log_path, KEPT_LOGS);
    let log = fs::File::create(&log_path).map_err(|e| format!("open {}: {e}", ctx.rel(&log_path)))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = sys::scoped_command(slot.k, "", &exe);
    cmd.arg(slot.config(&ctx.root))
        .current_dir(&ctx.root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    sys::detach(&mut cmd);
    let mut child: Child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", exe.display()))?;
    let pid = child.id();
    fs::write(slot.pidfile(&ctx.root), format!("{pid}\n"))
        .map_err(|e| format!("write pidfile: {e}"))?;
    println!("spawned pid {pid} → {}", ctx.rel(&log_path));

    // Wait until the game port listens.
    let timeout = Duration::from_secs(
        std::env::var("XTASK_SERVE_TIMEOUT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60),
    );
    let deadline = Instant::now() + timeout;
    loop {
        if sys::listening_pids(slot.game_port())?.contains(&pid) {
            println!("listening on 127.0.0.1:{}", slot.game_port());
            break;
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                remove_pidfile(slot, &ctx);
                return Err(format!(
                    "server exited early ({st})\n--- log tail ---\n{}",
                    sys::tail(&log_path, 30)
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("try_wait: {e}")),
        }
        if Instant::now() > deadline {
            let _ = sys::kill_process(pid);
            remove_pidfile(slot, &ctx);
            return Err(format!(
                "timeout after {}s waiting for port {}\n--- log tail ---\n{}",
                timeout.as_secs(),
                slot.game_port(),
                sys::tail(&log_path, 30)
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Some(fwd) = front {
        if let Err(e) = front::start_slot(&ctx, slot, fwd) {
            let _ = stop(&[slot.k.to_string()]);
            return Err(format!("front failed; slot {} stopped: {e}", slot.k));
        }
    }
    Ok(0)
}

fn build_server(ctx: &Ctx, release: bool) -> Res<PathBuf> {
    // Default features: the profile config this writes sets `plugins_dir`,
    // so the binary must include the wasm plugin runtime (`wasm-plugins`).
    let mut args = vec!["build", "-p", "beichen-server"];
    if release {
        args.push("--release");
    }
    // `BEICHEN_SERVE_FEATURES=` adds cargo features for a serve build (`/profiler` and the
    // phase ring are always compiled; no feature turns them on).
    let features = std::env::var("BEICHEN_SERVE_FEATURES").unwrap_or_default();
    if !features.trim().is_empty() {
        args.push("--features");
        args.push(features.trim());
    }
    let mut cmd = Command::new("cargo");
    cmd.args(&args)
        .current_dir(&ctx.root)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR");
    println!("building beichen-server");
    let st = cmd.status().map_err(|e| format!("cargo build: {e}"))?;
    if !st.success() {
        return Err(format!("cargo build failed ({st})"));
    }
    let exe = ctx
        .root
        .join("target")
        .join(if release { "release" } else { "debug" })
        .join(format!("beichenmc{}", std::env::consts::EXE_SUFFIX));
    if !exe.is_file() {
        return Err(format!("expected binary {} missing", exe.display()));
    }
    Ok(exe)
}

/// The slot's `server.properties`: the profile's own `server-properties`
/// block, plus the keys only `serve` owns (the two listeners' ports, rcon,
/// the motd and the slot's world directory).
///
/// The profile block is `profiles/<profile>.yml`'s `server-properties` map,
/// resolved by the same settings loader the boot path uses
/// (`beichen_paper::load_settings`, which applies the eight wired keys over
/// the base defaults — `crates/paper/src/settings.rs`). Rendering it here is
/// load-bearing: `Config::load` writes a default `server.properties` only when
/// none exists, and `serve` deletes the slot's `beichenmc.yml`, so a value
/// this function omits is the value the slot runs with. It used to hard-code
/// `view-distance=7`, `simulation-distance=3` and `difficulty=easy` and write
/// no `entity-broadcast-range-percentage`, so every profile silently ran the
/// same server.properties (UHC's 8/4/hard/300% never applied).
fn render_properties(
    ctx: &Ctx,
    slot: Slot,
    profile: &str,
    max_players: Option<i32>,
) -> Res<String> {
    let seed = ctx.root.join("profiles").join(format!("{profile}.yml"));
    let settings = beichen_paper::load_settings(seed.is_file().then_some(seed.as_path()), None)
        .map_err(|e| format!("profile {profile} server-properties: {e}"))?;
    let p = settings.knobs.server;
    let mut out = format!(
        "#Minecraft server properties\n\
         server-ip=127.0.0.1\n\
         server-port={}\n\
         online-mode=false\n\
         motd=beichen t{} {profile}\n\
         gamemode=survival\n\
         difficulty={}\n\
         hardcore={}\n\
         allow-flight={}\n\
         allow-nether={}\n\
         spawn-protection={}\n\
         view-distance={}\n\
         simulation-distance={}\n\
         entity-broadcast-range-percentage={}\n\
         network-compression-threshold=256\n\
         level-name=run/worlds/t{}\n\
         enable-rcon=true\n\
         rcon.port={}\n\
         rcon.password={RCON_PASS}\n",
        slot.game_port(),
        slot.k,
        p.difficulty.name(),
        p.hardcore,
        p.allow_flight,
        p.allow_nether,
        p.spawn_protection,
        p.view_distance,
        p.simulation_distance,
        p.entity_broadcast_range_percentage,
        slot.k,
        slot.rcon_port(),
    );
    if let Some(mp) = max_players {
        out.push_str(&format!("max-players={mp}\n"));
    }
    Ok(out)
}

/// Patch server.example.toml slot keys, keeping every other key + comments.
/// Fails loudly if a key the server needs disappears from the example.
fn render_config(
    ctx: &Ctx,
    slot: Slot,
    profile: &str,
    perms_url_file: Option<&Path>,
    forwarding: &str,
    overrides: &[(String, String, String)],
) -> Res<String> {
    // `--perms-url-file` adds the `luckperms` database connection (`[db.luckperms]`), which the
    // LuckPerms guest reads through its manifest grant. The URL file holds a `mysql://` URL and is
    // gitignored. Forward slashes so a Windows absolute path stays a valid TOML string.
    let mut set: Vec<(&str, &str, String)> = vec![
        ("", "profile", format!("\"{profile}\"")),
        ("", "profiles_dir", "\"profiles\"".into()),
        ("", "ops_file", format!("\"run/t{}/ops.toml\"", slot.k)),
        ("", "server_root", format!("\"run/t{}\"", slot.k)),
        ("", "plugins_dir", format!("\"run/t{}/plugins\"", slot.k)),
        ("", "forwarding", forwarding.to_string()),
        ("rcon", "bind", "\"127.0.0.1\"".into()),
    ];
    // serve writes these keys itself; a `--server-set` for one of them would render it twice.
    if let Some((s, k, _)) = overrides
        .iter()
        .find(|(s, k, _)| set.iter().any(|(ss, kk, _)| *ss == s.as_str() && *kk == k.as_str()))
    {
        return Err(format!("--server-set {s}.{k}: serve sets this key itself"));
    }
    let mut extra: Vec<(&str, &str, String)> = overrides
        .iter()
        .map(|(s, k, v)| (s.as_str(), k.as_str(), v.clone()))
        .collect();

    let example = fs::read_to_string(ctx.root.join("server.example.toml"))
        .map_err(|e| format!("read server.example.toml: {e}"))?;
    let mut section = String::new();
    let mut out = String::new();
    for line in example.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            section = t[1..t.len() - 1].trim().to_string();
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let hit = set
            .iter()
            .position(|(s, k, _)| *s == section && t.starts_with(&format!("{k} =")));
        if let Some(i) = hit {
            let (_, k, v) = set.swap_remove(i);
            out.push_str(&format!("{k} = {v}\n"));
        } else if let Some(i) = extra
            .iter()
            .position(|(s, k, _)| *s == section && t.starts_with(&format!("{k} =")))
        {
            let (_, k, v) = extra.swap_remove(i);
            out.push_str(&format!("{k} = {v}\n"));
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !set.is_empty() {
        let missing: Vec<String> = set.iter().map(|(s, k, _)| format!("{s}.{k}")).collect();
        return Err(format!(
            "server.example.toml is missing keys: {} — update xtask render_config",
            missing.join(", ")
        ));
    }
    // Keys the example does not have: top-level ones go before the first table, table keys right under their header.
    let mut top = String::new();
    for (s, k, v) in &extra {
        if s.is_empty() {
            top.push_str(&format!("{k} = {v}\n"));
            continue;
        }
        let header = format!("[{s}]\n");
        let at = out
            .find(&header)
            .ok_or_else(|| format!("--server-set {s}.{k}: server.example.toml has no [{s}] table"))?
            + header.len();
        out.insert_str(at, &format!("{k} = {v}\n"));
    }
    out.insert_str(0, &top);
    if let Some(p) = perms_url_file {
        out.push_str(&format!(
            "\n[db.luckperms]\nurl_file = \"{}\"\n",
            p.display().to_string().replace('\\', "/")
        ));
    }
    Ok(out)
}

// --- stop ------------------------------------------------------------------

/// Graceful drain budget before a stalled stop is SIGKILLed.
const DRAIN_BUDGET: Duration = Duration::from_secs(300);
/// How long a SIGKILLed server may take to disappear before `stop` reports it.
const KILL_GRACE: Duration = Duration::from_secs(10);

pub fn stop(args: &[String]) -> Res<i32> {
    let slot = Slot::parse(args.first().ok_or("stop needs <k>")?)?;
    let result = stop_slot_processes(args);
    // Whatever the pid-based stop did, nothing of the slot may outlive it: stop its named scopes too.
    sys::stop_scopes(slot.k);
    result
}

fn stop_slot_processes(args: &[String]) -> Res<i32> {
    let ctx = Ctx::new()?;
    let slot = Slot::parse(args.first().ok_or("stop needs <k>")?)?;
    let force_kill = args.iter().skip(1).any(|a| a == "--kill");
    // Front first: no client reaches the backend while it drains.
    front::stop_slot(&ctx, slot)?;
    let Some(pid) = read_pidfile(slot, &ctx)? else {
        println!("slot {} has no pidfile — nothing to stop", slot.k);
        return Ok(0);
    };

    match sys::pid_matches_server(pid, slot.game_port())? {
        None => {
            println!("slot {} pid {pid} already dead — removing stale pidfile", slot.k);
            remove_pidfile(slot, &ctx);
            return Ok(0);
        }
        Some(false) => {
            return Err(format!(
                "slot {k}: pidfile pid {pid} is not this slot's beichenmc \
                 (pid reused?) — refusing to kill; remove {pf} by hand",
                k = slot.k,
                pf = ctx.rel(&slot.pidfile(&ctx.root))
            ));
        }
        Some(true) => {}
    }

    // Graceful: RCON `stop` saves the world. Send-only — the server can exit
    // before its reply arrives, which still counts as graceful.
    // --kill skips the drain for disposable test worlds.
    let mut graceful = false;
    if !force_kill && sys::listening_pids(slot.rcon_port())?.contains(&pid) {
        match Rcon::connect(slot.rcon_port(), RCON_PASS).and_then(|mut r| r.send("stop")) {
            Ok(_) => graceful = true,
            Err(e) => eprintln!("rcon stop failed ({e}); killing pid {pid}"),
        }
    }
    if !graceful {
        sys::kill_process(pid)?;
    }

    // A graceful stop gets DRAIN_BUDGET for the server's own save (vanilla
    // `stopServer` order, crates/server `close_world`); past that the pid is
    // SIGKILLed. Every path then gives the exit KILL_GRACE. A pid still running
    // after that is stuck in a kernel wait: report it, never claim it stopped.
    if graceful && !wait_for_exit(pid, DRAIN_BUDGET, "draining")? {
        eprintln!("… pid {pid} still draining after {}s; SIGKILL", DRAIN_BUDGET.as_secs());
        sys::kill_process(pid)?;
    }
    if !wait_for_exit(pid, KILL_GRACE, "exiting")? {
        return Err(format!(
            "pid {pid} still running {}s after SIGKILL: {}",
            KILL_GRACE.as_secs(),
            sys::describe(pid)
        ));
    }
    remove_pidfile(slot, &ctx);
    println!("slot {} stopped (pid {pid})", slot.k);
    Ok(0)
}

/// Polls until `pid` has exited or `budget` runs out; `true` if it exited.
/// Logs a progress line every 20 s while waiting.
fn wait_for_exit(pid: u32, budget: Duration, label: &str) -> Res<bool> {
    let deadline = Instant::now() + budget;
    let mut waited = 0u64;
    loop {
        if !sys::is_running(pid)? {
            return Ok(true);
        }
        if Instant::now() > deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(500));
        waited += 1;
        if waited % 40 == 0 {
            eprintln!("… pid {pid} still {label} ({}s)", waited / 2);
        }
    }
}

// --- status ----------------------------------------------------------------

pub fn status() -> Res<i32> {
    let ctx = Ctx::new()?;
    let listeners = sys::listeners()?;
    let starts = sys::start_times().unwrap_or_default();
    println!(
        "{:<5} {:>7} {:<20} {:<12} {:<9} {:<14} UPTIME",
        "SLOT", "PID", "ALIVE", "LISTENING", "PROFILE", "FRONT"
    );
    for k in 0..=crate::MAX_SLOT {
        let slot = Slot { k };
        let port = slot.game_port();
        let pid = read_pidfile(slot, &ctx)?;
        let profile = profile_of(&slot.config(&ctx.root));
        let front_live: Vec<&str> = front::live(&ctx, slot)?.into_iter().map(|(name, _)| name).collect();
        let front_s = if front_live.is_empty() { "-".to_string() } else { front_live.join(",") };
        let listener = listeners.get(&port);
        let (pid_s, alive, listen, uptime) = match pid {
            Some(pid) => {
                let alive = if sys::is_running(pid)? { sys::image_name(pid)?.unwrap_or_else(|| "dead".into()) } else { "dead".into() };
                let listen = match listener {
                    Some(owner) if *owner == pid => "yes".to_string(),
                    Some(owner) => format!("pid {owner}"),
                    None => "no".to_string(),
                };
                let up = starts
                    .get(&pid)
                    .and_then(|t| SystemTime::now().duration_since(*t).ok())
                    .map(fmt_duration)
                    .unwrap_or_else(|| "-".into());
                (pid.to_string(), alive, listen, up)
            }
            None => {
                let listen = match listener {
                    Some(owner) => format!("pid {owner}"),
                    None => "-".to_string(),
                };
                ("-".into(), "-".into(), listen, "-".into())
            }
        };
        println!(
            "{:<5} {:>7} {:<20} {:<12} {:<9} {:<14} {}",
            format!("t{k}"),
            pid_s,
            alive,
            listen,
            profile.unwrap_or_else(|| "-".into()),
            front_s,
            uptime
        );
    }
    Ok(0)
}

/// `profile = "…"` from an existing server.toml (top-level keys only).
fn profile_of(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            return None;
        }
        if let Some(rest) = t.strip_prefix("profile") {
            if let Some(rest) = rest.trim_start().strip_prefix('=') {
                let rest = rest.trim();
                // Quoted value, else bare token up to a comment/space.
                if let Some(q) = rest.strip_prefix('"') {
                    return q.split('"').next().map(str::to_string);
                }
                return rest.split(['#', ' ', '\t']).next().map(str::to_string);
            }
        }
    }
    None
}


/// Removes `<name>.wasm`/`<name>.toml` from the slot's `plugins/` for every
/// plugin some profile stages but this one does not, so a slot that last
/// served the Meetups guest does not load it under a profile that wants a
/// plain vanilla game (a compiled boot once loaded the guest too and ran
/// both games). Hand-staged fixtures that no profile names are left alone.
fn unstage_foreign_profile_plugins(ctx: &Ctx, slot: Slot, keep: &[String]) -> Res<()> {
    let dst_dir = slot.dir(&ctx.root).join("plugins");
    let Ok(entries) = fs::read_dir(ctx.root.join("profiles")) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "toml") {
            continue;
        }
        for name in profile_plugins(&path) {
            if keep.contains(&name) {
                continue;
            }
            for file in [format!("{name}.wasm"), format!("{name}.toml")] {
                let p = dst_dir.join(&file);
                if p.is_file() {
                    fs::remove_file(&p).map_err(|e| format!("rm {}: {e}", ctx.rel(&p)))?;
                    println!("unstaged {}", ctx.rel(&p));
                }
            }
        }
    }
    Ok(())
}

/// Optional per-plugin staging inputs. File paths are relative to the staged world.
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginStage {
    world: Option<String>,
    #[serde(default)]
    files: Vec<PathBuf>,
}

fn plugin_stage(root: &Path, name: &str) -> Res<PluginStage> {
    let path = root.join("plugins").join(name).join("stage.toml");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PluginStage::default()),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    toml::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))
}

/// Guest build root, shared with testkit's `BEICHEN_PLUGIN_WASM_DIR` contract.
/// An explicit private Cargo target is authoritative; no cross-worktree fallback.
pub(crate) fn plugin_wasm_dir(root: &Path) -> PathBuf {
    std::env::var_os("BEICHEN_PLUGIN_WASM_DIR")
        .map_or_else(|| root.join("crates/plugin-fixtures/target"), PathBuf::from)
        .join("wasm32-wasip2")
}

/// One profile plugin into the slot's `plugins/` dir: the built wasm, its
/// manifest as `<name>.toml`, and the `data/` directory as `<name>/` (the
/// plugin's `storage.read-config` root). A missing build fails with the
/// exact command that produces it.
fn stage_plugin(ctx: &Ctx, slot: Slot, name: &str, stage: &PluginStage, fresh: bool, from: Option<&Path>) -> Res<()> {
    let dst_dir = slot.dir(&ctx.root).join("plugins");
    let (wasm, manifest, src_data) = match from {
        Some(dir) => (dir.join(format!("{name}.wasm")), dir.join(format!("{name}.toml")), dir.join(name)),
        None => (
            plugin_wasm_dir(&ctx.root).join("release").join(format!("{name}.wasm")),
            ctx.root.join("crates/plugin-fixtures").join(name).join("plugin.toml"),
            ctx.root.join("crates/plugin-fixtures").join(name).join("data"),
        ),
    };
    if !wasm.is_file() {
        return Err(match from {
            Some(dir) => format!("missing plugin {name} in --plugins-from {}", dir.display()),
            None => format!("missing plugin {name}: run (cd crates/plugin-fixtures && cargo build --release -p {name}) or pass --plugins-from <dir>"),
        });
    }
    fs::copy(&wasm, dst_dir.join(format!("{name}.wasm")))
        .map_err(|e| format!("copy {}: {e}", ctx.rel(&wasm)))?;
    if !manifest.is_file() {
        return Err(format!(
            "missing plugin manifest {}: the plugin needs a plugin.toml",
            ctx.rel(&manifest)
        ));
    }
    fs::copy(&manifest, dst_dir.join(format!("{name}.toml")))
        .map_err(|e| format!("copy {}: {e}", ctx.rel(&manifest)))?;
    // `plugins/<name>/data/` → `run/t<k>/plugins/<name>/`. A fresh serve
    // drops the old data dir first so no stale runtime state (data.yml)
    // survives into the run.
    let dst_data = dst_dir.join(name);
    if fresh && dst_data.exists() {
        fs::remove_dir_all(&dst_data).map_err(|e| format!("rm {}: {e}", ctx.rel(&dst_data)))?;
    }
    if src_data.is_dir() {
        sys::copy_dir(&src_data, &dst_data)?;
    }
    // World-owned inputs override seeded plugin data so the two cannot diverge.
    for file in &stage.files {
        let src = slot.world(&ctx.root).join(file);
        if src.is_file() {
            let dst = dst_data.join(file);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", ctx.rel(parent)))?;
            }
            fs::copy(&src, &dst).map_err(|e| format!("copy {}: {e}", ctx.rel(&src)))?;
        }
    }
    Ok(())
}

/// `plugins = ["a", "b"]` from a profile file (top-level key) — the
/// artifacts `serve` stages into the slot's `plugins/` directory.
pub(crate) fn profile_plugins(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut in_array = false;
    for line in text.lines() {
        let t = line.trim();
        if in_array {
            names.extend(quoted_strings(t));
            if t.contains(']') {
                in_array = false;
            }
            continue;
        }
        if t.starts_with('[') {
            break; // top-level keys end at the first table header
        }
        if let Some(rest) = t.strip_prefix("plugins") {
            if let Some(rest) = rest.trim_start().strip_prefix('=') {
                let rest = rest.trim();
                if let Some(q) = rest.strip_prefix('[') {
                    names.extend(quoted_strings(q));
                    if !q.contains(']') {
                        in_array = true;
                    }
                }
            }
        }
    }
    names
}

/// Every `"…"` literal in `s`.
fn quoted_strings(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(q) = rest.find('"') {
        rest = &rest[q + 1..];
        match rest.find('"') {
            Some(end) => {
                out.push(rest[..end].to_string());
                rest = &rest[end + 1..];
            }
            None => break,
        }
    }
    out
}

fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h{}m", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{}m{}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

// --- suite / bots ----------------------------------------------------------

/// Removes `--front` from `args` and reports whether it was there. `--front`
/// aims the bots at the slot's Velocity front instead of the backend.
fn split_front(args: &[String]) -> (bool, Vec<String>) {
    let front = args.iter().any(|a| a == "--front");
    (front, args.iter().filter(|a| a.as_str() != "--front").cloned().collect())
}

pub fn suite(args: &[String]) -> Res<i32> {
    let ctx = Ctx::new()?;
    let (front, args) = split_front(args);
    let slot = Slot::parse(args.first().ok_or("suite needs <k>")?)?;
    let port = ensure_listening(slot, front)?;
    let dir = ctx.root.join("tools").join("bots");
    let script = dir.join("suite.sh");
    sys::run_in(
        "bash",
        &[
            script.into_os_string(),
            "127.0.0.1".into(),
            port.to_string().into(),
            slot.rcon_port().to_string().into(),
            RCON_PASS.into(),
        ],
        &dir,
    )
}

pub fn bots(args: &[String]) -> Res<i32> {
    let ctx = Ctx::new()?;
    let (front, args) = split_front(args);
    let slot = Slot::parse(args.first().ok_or("bots needs <k> <script.js>")?)?;
    let script = args.get(1).ok_or("bots needs <k> <script.js>")?;
    let port = ensure_listening(slot, front)?;
    let dir = ctx.root.join("tools").join("bots");
    let path = {
        let p = dir.join(script);
        if p.is_file() { p } else { dir.join(format!("{script}.js")) }
    };
    if !path.is_file() {
        return Err(format!("bot script {} not found in tools/bots", ctx.rel(&path)));
    }
    let mut argv: Vec<OsString> = vec![
        path.into_os_string(),
        "127.0.0.1".into(),
        port.to_string().into(),
        slot.rcon_port().to_string().into(),
        RCON_PASS.into(),
    ];
    argv.extend(args[2..].iter().map(OsString::from));
    sys::run_in("node", &argv, &dir)
}

/// The port `suite`/`bots` connect to. Refuses when nothing listens there.
pub(crate) fn ensure_listening(slot: Slot, front: bool) -> Res<u16> {
    let port = if front { front::Forwarding::Offline.client_port(slot) } else { slot.game_port() };
    if sys::listening_pids(port)?.is_empty() {
        return Err(format!(
            "slot {0} is not listening on {port} — `cargo xtask serve {0} --profile <name>{1}` first",
            slot.k,
            if front { " --front" } else { "" },
        ));
    }
    Ok(port)
}

/// Previous server logs a slot keeps (`server.log.1` newest … `server.log.5`). A gate restarts its slot for each
/// step and for a retried suite, so without these the log of a server that died mid-step was overwritten by the
/// next start (nextwave6, 2026-11-23: the suite's server went away during `anvil_diff` and no log was left).
const KEPT_LOGS: usize = 5;

/// Shift `log` to `log.1`, `log.1` to `log.2`, … dropping `log.<keep>`. Missing or empty files are skipped;
/// rename errors are ignored (a log we cannot keep must not stop the server from starting).
fn rotate_logs(log: &Path, keep: usize) {
    if keep == 0 || fs::metadata(log).map(|m| m.len() == 0).unwrap_or(true) {
        return;
    }
    let numbered = |n: usize| {
        let mut name = log.as_os_str().to_owned();
        name.push(format!(".{n}"));
        PathBuf::from(name)
    };
    let _ = fs::remove_file(numbered(keep));
    for n in (1..keep).rev() {
        let _ = fs::rename(numbered(n), numbered(n + 1));
    }
    let _ = fs::rename(log, numbered(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_logs_keeps_the_newest_previous_logs() {
        let dir = std::env::temp_dir().join(format!("xtask-rotate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("server.log");
        for run in 1..=4 {
            fs::write(&log, format!("run {run}")).unwrap();
            rotate_logs(&log, 2);
        }
        // Runs 4 and 3 are kept, newest first; run 2 and older are gone, and an empty log is not rotated.
        assert_eq!(fs::read_to_string(dir.join("server.log.1")).unwrap(), "run 4");
        assert_eq!(fs::read_to_string(dir.join("server.log.2")).unwrap(), "run 3");
        assert!(!dir.join("server.log.3").exists());
        fs::write(&log, "").unwrap();
        rotate_logs(&log, 2);
        assert_eq!(fs::read_to_string(dir.join("server.log.1")).unwrap(), "run 4");
        let _ = fs::remove_dir_all(&dir);
    }

    fn repo_ctx() -> Ctx {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask sits under the repo root")
            .to_path_buf();
        Ctx { root }
    }

    /// `--server-set` replaces a rendered key in place, and inserts a top-level key the example lacks above its first table.
    #[test]
    fn server_set_replaces_or_inserts_top_level_keys() {
        let ctx = repo_ctx();
        let overrides = vec![
            (String::new(), "drop_second_position_packet".to_string(), "true".to_string()),
            (String::new(), "not_in_the_example".to_string(), "1".to_string()),
        ];
        let toml = render_config(&ctx, Slot { k: 6 }, "vanilla", None, "\"offline\"", &overrides).expect("render");
        let lines: Vec<&str> = toml.lines().collect();
        assert_eq!(lines.iter().filter(|l| l.starts_with("drop_second_position_packet =")).count(), 1);
        assert!(lines.contains(&"drop_second_position_packet = true"));
        let inserted = lines.iter().position(|l| *l == "not_in_the_example = 1").expect("inserted");
        let first_table = lines.iter().position(|l| l.starts_with('[')).expect("a table");
        assert!(inserted < first_table);
    }

    fn value<'a>(props: &'a str, key: &str) -> Option<&'a str> {
        props
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(str::trim)
    }

    /// Every profile value comes from `profiles/<name>.yml`'s `server-properties`
    /// block, while the keys `serve` owns (ports, level dir) always win.
    #[test]
    fn properties_come_from_the_profile_block() {
        let tmp = std::env::temp_dir().join(format!(
            "beichen-serve-props-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("profiles")).expect("profiles dir");
        fs::write(
            tmp.join("profiles/custom.yml"),
            "config-version: 1\nbase: purpur\nserver-properties:\n  view-distance: 8\n  simulation-distance: 4\n  difficulty: hard\n  hardcore: true\n  allow-flight: true\n  spawn-protection: 0\n  entity-broadcast-range-percentage: 300\n",
        )
        .expect("custom.yml");
        fs::write(
            tmp.join("profiles/vanilla.yml"),
            "config-version: 1\nbase: vanilla\n",
        )
        .expect("vanilla.yml");
        let ctx = Ctx { root: tmp.clone() };
        let props = render_properties(&ctx, Slot { k: 5 }, "custom", None).expect("custom");
        assert_eq!(value(&props, "view-distance"), Some("8"));
        assert_eq!(value(&props, "simulation-distance"), Some("4"));
        assert_eq!(value(&props, "difficulty"), Some("hard"));
        assert_eq!(value(&props, "hardcore"), Some("true"));
        assert_eq!(value(&props, "allow-flight"), Some("true"));
        assert_eq!(value(&props, "spawn-protection"), Some("0"));
        assert_eq!(
            value(&props, "entity-broadcast-range-percentage"),
            Some("300")
        );
        // The keys `serve` owns still win: both listeners and the level dir.
        assert_eq!(value(&props, "server-port"), Some("25650"));
        assert_eq!(value(&props, "rcon.port"), Some("25750"));
        assert_eq!(value(&props, "level-name"), Some("run/worlds/t5"));
        assert_eq!(value(&props, "max-players"), None);

        // A profile with no `server-properties` block keeps the vanilla defaults.
        let vanilla = render_properties(&ctx, Slot { k: 5 }, "vanilla", Some(12)).expect("vanilla");
        let _ = fs::remove_dir_all(&tmp);
        assert_eq!(value(&vanilla, "view-distance"), Some("10"));
        assert_eq!(value(&vanilla, "simulation-distance"), Some("10"));
        assert_eq!(value(&vanilla, "difficulty"), Some("easy"));
        assert_eq!(
            value(&vanilla, "entity-broadcast-range-percentage"),
            Some("100")
        );
        assert_eq!(value(&vanilla, "max-players"), Some("12"));
    }
}
