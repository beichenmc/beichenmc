//! `beichenmc` binary: load `server.toml`, start the tick thread,
//! the TCP listener and (optionally) the RCON listener; run until Ctrl-C or
//! `/stop`. Vanilla anchor: `MinecraftServer.runServer` + `DedicatedServer`.

use std::path::PathBuf;
use std::process::exit;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use beichen_server::boot;
use beichen_server::config::Config;
use beichen_server::net::{self, NetEvent, NetShared};
use beichen_server::server::Server;

#[cfg(all(target_os = "linux", feature = "mimalloc"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Returns `true` when Linux's `/sys/kernel/mm/transparent_hugepage/defrag`
/// policy will stall synchronously on `madvise(..., MADV_HUGEPAGE)` faults
/// (`[always]` or `[madvise]`, the default on Ubuntu/Debian/WSL2). Under
/// `defer` / `never`, THP reclamation happens asynchronously in `khugepaged`
/// without stalling the 50 ms game tick thread.
#[allow(dead_code)]
fn thp_defrag_is_synchronous(sysfs_content: &str) -> bool {
    sysfs_content
        .split_whitespace()
        .any(|tok| tok == "[always]" || tok == "[madvise]")
}

/// Returns `true` when a Linux THP / mTHP `enabled` sysfs policy permits
/// `MADV_HUGEPAGE` (`[always]` or `[madvise]`, i.e., not `[never]`/`[inherit]`-disabled).
#[allow(dead_code)]
fn thp_policy_enabled(sysfs_content: &str) -> bool {
    sysfs_content
        .split_whitespace()
        .any(|tok| tok == "[always]" || tok == "[madvise]")
}

/// Locate the front 2 MiB-aligned subrange (up to 8 MiB) of the current binary's
/// executable `r-xp` segment in `/proc/self/maps` so `MADV_HUGEPAGE` can back
/// PGO-ordered hot `.text` with 2 MiB hugepages (reducing iTLB misses without
/// touching cold sections or shared libraries).
#[allow(dead_code)]
fn find_hot_text_hugepage_range(
    maps_content: &str,
    exe_path: Option<&str>,
) -> Option<(usize, usize)> {
    const TWO_MIB: usize = 2 * 1024 * 1024;
    const MAX_HOT_TEXT_BYTES: usize = 8 * 1024 * 1024;

    for line in maps_content.lines() {
        let mut fields = line.split_whitespace();
        let range = fields.next()?;
        let perms = fields.next()?;
        if perms != "r-xp" {
            continue;
        }
        // Skip offset, dev, inode to reach optional pathname (handles spaces via splitn).
        let _offset = fields.next()?;
        let _dev = fields.next()?;
        let _inode = fields.next()?;
        let path = fields.next().unwrap_or("");
        if path.is_empty() || path.starts_with('[') {
            continue;
        }
        if let Some(exe) = exe_path {
            if path != exe {
                continue;
            }
        } else if path.contains(".so") {
            continue;
        }
        let (start_hex, end_hex) = range.split_once('-')?;
        let start = usize::from_str_radix(start_hex, 16).ok()?;
        let end = usize::from_str_radix(end_hex, 16).ok()?;
        let aligned_start = start.checked_add(TWO_MIB - 1)? & !(TWO_MIB - 1);
        let aligned_end = end & !(TWO_MIB - 1);
        if aligned_end > aligned_start {
            let len = (aligned_end - aligned_start).min(MAX_HOT_TEXT_BYTES);
            return Some((aligned_start, len));
        }
    }
    None
}

/// Best-effort boot-time `madvise(..., MADV_HUGEPAGE)` on the 2 MiB-aligned hot
/// front of our executable `.text` mapping on Linux (no-op when THP is `[never]`
/// or the binary was not linked with 2 MiB segment alignment).
#[cfg(target_os = "linux")]
fn advise_hot_text_hugepage() {
    let thp_enabled = std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/enabled")
        .map(|s| thp_policy_enabled(&s))
        .unwrap_or(false);
    if !thp_enabled {
        return;
    }
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return;
    };
    let exe = std::fs::read_link("/proc/self/exe")
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok());
    let Some((addr, len)) = find_hot_text_hugepage_range(&maps, exe.as_deref()) else {
        return;
    };
    unsafe extern "C" {
        fn madvise(
            addr: *mut std::ffi::c_void,
            length: usize,
            advice: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }
    const MADV_HUGEPAGE: std::ffi::c_int = 14;
    // SAFETY: `addr..addr+len` is a 2 MiB-aligned subrange of our live `r-xp`
    // executable mapping; `MADV_HUGEPAGE` is purely advisory.
    unsafe {
        let _ = madvise(addr as *mut std::ffi::c_void, len, MADV_HUGEPAGE);
    }
}

/// Tune mimalloc defaults before any worker thread spawns while preserving
/// operator `MIMALLOC_*` environment overrides (`mi_option_set_default`).
#[cfg(all(target_os = "linux", feature = "mimalloc"))]
fn init_mimalloc_defaults() {
    use libmimalloc_sys::{
        _mi_option_last, mi_option_large_os_pages, mi_option_set_default, mi_option_t,
    };
    // Exact `mi_option_e` ordinals verified against `libmimalloc-sys 0.1.49`:
    //   - v2 (`_mi_option_last == 38`): `mi_option_allow_thp == 37`
    //   - v3 (`_mi_option_last == 47`, default in `mimalloc 0.1.52`):
    //     `mi_option_page_reclaim_on_free == 36`, `mi_option_page_full_retain == 37`,
    //     `mi_option_allow_thp == 43`.
    // Both v2 and v3 share identical ordinals 4, 5, 6, 15.
    const MI_OPTION_ARENA_EAGER_COMMIT: mi_option_t = 4;
    const MI_OPTION_PURGE_DECOMMITS: mi_option_t = 5;
    const MI_OPTION_PURGE_DELAY: mi_option_t = 15;
    const MI_OPTION_PAGE_RECLAIM_ON_FREE: mi_option_t = 36;
    const MI_OPTION_PAGE_FULL_RETAIN: mi_option_t = 37;
    const MI_OPTION_ALLOW_THP: mi_option_t = if _mi_option_last == 47 { 43 } else { 37 };

    // Disable mimalloc v3's `MADV_HUGEPAGE` hinting whenever host THP defrag
    // is synchronous (`[madvise]` / `[always]`) AND Linux 6.8+ 64 KiB mTHP is
    // not enabled (64 KiB order-4 folios avoid 2 MiB direct-compaction stalls).
    // Operators with `defrag=defer` or 64 KiB mTHP keep THP enabled automatically,
    // and `MIMALLOC_ALLOW_THP=1` always overrides `mi_option_set_default`.
    let mthp_64k =
        std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/hugepages-64kB/enabled")
            .map(|s| thp_policy_enabled(&s))
            .unwrap_or(false);
    let sync_defrag = std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/defrag")
        .map(|s| thp_defrag_is_synchronous(&s))
        .unwrap_or(false);
    let disable_thp = sync_defrag && !mthp_64k;

    // SAFETY: called once at the start of `main()` before any worker threads spawn.
    unsafe {
        // 1000 ms purge delay reclaims idle RSS promptly without sub-second
        // `madvise(MADV_DONTNEED)` TLB-shootdown churn during steady ticks.
        mi_option_set_default(MI_OPTION_PURGE_DELAY, 1000);
        mi_option_set_default(MI_OPTION_PURGE_DECOMMITS, 1);
        mi_option_set_default(MI_OPTION_ARENA_EAGER_COMMIT, 0);
        mi_option_set_default(mi_option_large_os_pages, 0);
        if _mi_option_last == 47 {
            mi_option_set_default(MI_OPTION_PAGE_RECLAIM_ON_FREE, 1);
            mi_option_set_default(MI_OPTION_PAGE_FULL_RETAIN, 1);
        }
        if disable_thp {
            mi_option_set_default(MI_OPTION_ALLOW_THP, 0);
        }
    }
}

/// Resolves on Ctrl-C, or on SIGTERM on unix (systemd `stop` sends SIGTERM,
/// then SIGKILL after `TimeoutStopSec`). Both are clean stops: the caller
/// sets `stopping` and cancels the net runtime.
#[cfg(unix)]
async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[derive(Debug, PartialEq, Eq)]
struct CliArgs {
    perf_map: bool,
    accept_eula: bool,
    extract_only: bool,
    extract_bedrock_only: bool,
    supervise: bool,
    /// Trusted staged-upgrade binary from `--upgrade-binary` (supervisor
    /// launch only; never forwarded to workers, never settable by a worker
    /// control request or an in-game command).
    upgrade_binary: Option<PathBuf>,
    worker: bool,
    control_fd: Option<i32>,
    takeover_fd: Option<i32>,
    worker_generation: u64,
    data_dir: Option<PathBuf>,
    cfg_path: PathBuf,
}

/// Remove every `--upgrade-binary` occurrence (both `--upgrade-binary <path>`
/// and `--upgrade-binary=<path>` forms) from the arguments a supervisor
/// hands to its workers: the staged binary is supervisor configuration,
/// and a worker must never observe or inherit it.
fn strip_upgrade_binary_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--upgrade-binary" {
            i += 2;
        } else if arg.starts_with("--upgrade-binary=") {
            i += 1;
        } else {
            out.push(arg.clone());
            i += 1;
        }
    }
    out
}

#[cfg(test)]
fn parse_cli_args<I>(args: I, env_perf_map: bool, env_accept_eula: bool) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = String>,
{
    parse_cli_args_with_env(args, env_perf_map, env_accept_eula, false)
}

fn parse_cli_args_with_env<I>(
    args: I,
    env_perf_map: bool,
    env_accept_eula: bool,
    env_supervise: bool,
) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = String>,
{
    let mut perf_map = env_perf_map;
    let mut accept_eula = env_accept_eula;
    let mut extract_only = false;
    let mut extract_bedrock_only = false;
    let mut supervise = env_supervise;
    let mut upgrade_binary: Option<PathBuf> = None;
    let mut upgrade_binary_explicit = false;
    let mut worker = false;
    let mut control_fd: Option<i32> = None;
    let mut takeover_fd: Option<i32> = None;
    let mut worker_generation: u64 = 1;
    let mut data_dir: Option<PathBuf> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut cli_args = args.into_iter();
    while let Some(arg) = cli_args.next() {
        if arg == "--perf-map" {
            perf_map = true;
        } else if arg == "--accept-eula" {
            accept_eula = true;
        } else if arg == "--extract" {
            extract_only = true;
        } else if arg == "--extract-bedrock" {
            extract_bedrock_only = true;
        } else if arg == "--supervise" {
            supervise = true;
        } else if arg == "--no-supervise" {
            supervise = false;
        } else if arg == "--upgrade-binary" {
            let Some(val) = cli_args.next() else {
                return Err("--upgrade-binary requires a binary path".into());
            };
            upgrade_binary = Some(PathBuf::from(val));
            upgrade_binary_explicit = true;
        } else if let Some(val) = arg.strip_prefix("--upgrade-binary=") {
            if val.is_empty() {
                return Err("--upgrade-binary requires a binary path".into());
            }
            upgrade_binary = Some(PathBuf::from(val));
            upgrade_binary_explicit = true;
        } else if arg == "--worker" {
            worker = true;
        } else if arg == "--control-fd" {
            let Some(val) = cli_args.next() else {
                return Err("--control-fd requires an integer file descriptor".into());
            };
            control_fd = Some(
                val.parse::<i32>()
                    .map_err(|_| format!("invalid --control-fd value: {val}"))?,
            );
        } else if arg == "--takeover-fd" {
            let Some(val) = cli_args.next() else {
                return Err("--takeover-fd requires an integer file descriptor".into());
            };
            takeover_fd = Some(
                val.parse::<i32>()
                    .map_err(|_| format!("invalid --takeover-fd value: {val}"))?,
            );
        } else if arg == "--worker-generation" {
            let Some(val) = cli_args.next() else {
                return Err("--worker-generation requires a u64".into());
            };
            worker_generation = val
                .parse::<u64>()
                .map_err(|_| format!("invalid --worker-generation value: {val}"))?;
        } else if arg.eq_ignore_ascii_case("nogui")
            || arg.eq_ignore_ascii_case("--nogui")
            || arg.eq_ignore_ascii_case("-nogui")
        {
            // Vanilla/Paper panels and startup scripts pass `nogui` (or `--nogui`).
            // BeichenMC is always headless, so accept it as a no-op instead of
            // treating it as a positional `server.toml` config path.
        } else if arg == "--data-dir" {
            let Some(val) = cli_args.next() else {
                return Err("--data-dir requires a directory path".into());
            };
            data_dir = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--data-dir=") {
            data_dir = Some(PathBuf::from(val));
        } else {
            positional.push(arg);
        }
    }
    if worker {
        supervise = false;
    }
    if upgrade_binary_explicit && !supervise {
        return Err(
            "--upgrade-binary is a supervisor launch option and requires --supervise".into(),
        );
    }
    let cfg_path = positional
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("server.toml"));
    Ok(CliArgs {
        perf_map,
        accept_eula,
        extract_only,
        extract_bedrock_only,
        supervise,
        upgrade_binary,
        worker,
        control_fd,
        takeover_fd,
        worker_generation,
        data_dir,
        cfg_path,
    })
}

fn main() {
    #[cfg(windows)]
    {
        // Windows defaults the main thread to a 1 MiB stack, which `Server::new` can overflow in
        // unoptimized dev builds; run boot on an 8 MiB stack matching the tick and Tokio threads.
        let handle = std::thread::Builder::new()
            .name("beichenmc-main".into())
            .stack_size(mc_nbt::DECODE_THREAD_STACK)
            .spawn(run_main)
            .expect("spawn main boot thread");
        if let Err(payload) = handle.join() {
            std::panic::resume_unwind(payload);
        }
    }
    #[cfg(not(windows))]
    {
        // Linux/Unix already gives the main thread an 8 MiB stack; run directly so
        // no dormant boot-wrapper thread stays parked for the lifetime of the server.
        run_main();
    }
}

fn run_main() {
    #[cfg(all(target_os = "linux", feature = "mimalloc"))]
    init_mimalloc_defaults();
    #[cfg(target_os = "linux")]
    advise_hot_text_hugepage();
    // Panics unwind to their recovery boundaries; anywhere else the hook aborts.
    beichen_fault::install_hook();
    // Install `ring` as the process-level rustls CryptoProvider before any worker
    // thread spawns (required when both `ring` and `aws-lc-rs` features are enabled).
    beichen_server::net::install_default_crypto_provider();
    // Process start for vanilla's boot-completion line (`boot::line`).
    boot::start();

    // Two layers, one filter: the console gets the short local-time layout, the
    // file copy keeps vanilla's full detail (UTC timestamp, module path, no
    // ANSI). RUST_LOG still overrides the level; the default is plain `info`.
    {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        let console = tracing_subscriber::fmt::layer()
            .with_writer(beichen_server::fswriter::console_writer)
            .event_format(beichen_server::console_fmt::ConsoleFormat);
        let file = tracing_subscriber::fmt::layer()
            .with_writer(beichen_server::fswriter::file_writer)
            .with_ansi(false);
        tracing_subscriber::registry().with(filter).with(console).with(file).init();
    }

    let env_perf_map = matches!(
        std::env::var("BEICHEN_PERF_MAP").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    );
    let env_accept_eula = matches!(
        std::env::var("BEICHEN_ACCEPT_EULA").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    );
    let env_supervise = matches!(
        std::env::var("BEICHEN_SUPERVISE").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    );
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_cli_args_with_env(
        raw_args.iter().cloned(),
        env_perf_map,
        env_accept_eula,
        env_supervise,
    ) {
        Ok(cli) => cli,
        Err(msg) => {
            eprintln!("{msg}");
            exit(2);
        }
    };
    let CliArgs {
        perf_map,
        accept_eula,
        extract_only,
        extract_bedrock_only,
        supervise,
        upgrade_binary,
        worker,
        control_fd,
        takeover_fd,
        worker_generation,
        data_dir,
        cfg_path,
    } = cli;

    let cfg_dir = cfg_path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    // Reject a missing acceptance before entering the supervisor's restart
    // loop. Direct workers and extract-only invocations use the same gate.
    if let Err(msg) = check_or_init_eula(&cfg_dir, accept_eula) {
        eprintln!("{msg}");
        exit(1);
    }

    // Resident PID 1 supervisor mode: stays ultra-thin (zero vanilla-data, zero wasmtime,
    // zero world state) and spawns worker children for zero-drop hot restarts.
    if supervise && !worker && !extract_only && !extract_bedrock_only {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("resolve current executable: {e}");
                exit(1);
            }
        };
        let worker_args: Vec<String> = raw_args
            .into_iter()
            .filter(|a| a != "--supervise" && a != "--no-supervise")
            .collect();
        // `--upgrade-binary` selects the trusted standby binary for future
        // hot restarts; it is supervisor configuration, not a worker arg.
        let worker_args = strip_upgrade_binary_args(&worker_args);
        let mut sup_cfg = beichen_hot_restart::supervisor::SupervisorConfig::new(exe, worker_args);
        sup_cfg.upgrade_binary = upgrade_binary;
        // `BEICHEN_SUPERVISE_MAINTENANCE=1` boots PID 1 into maintenance hold
        // (hot restarts refused, crash respawns deferred) for diagnostics;
        // the operator releases it with `supervisor resume` on stdin.
        sup_cfg.maintenance = matches!(
            std::env::var("BEICHEN_SUPERVISE_MAINTENANCE").as_deref(),
            Ok("1" | "true" | "TRUE" | "yes" | "YES")
        );
        match beichen_hot_restart::supervisor::run_supervisor(sup_cfg) {
            Ok(code) => exit(code),
            Err(e) => {
                eprintln!("supervisor: {e:#}");
                exit(1);
            }
        }
    }

    beichen_server::boot_plugins::init_process(perf_map);

    if extract_only || extract_bedrock_only {
        let out_dir = data_dir
            .or_else(|| {
                std::env::var("BEICHEN_DATA_DIR")
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| cfg_dir.join("vanilla-data"));
        if extract_only {
            let opts = beichen_vanilla_extract::ExtractOptions {
                out_dir: out_dir.clone(),
                accept_eula: true,
                ..Default::default()
            };
            if let Err(err) = beichen_vanilla_extract::extract_to_runtime_dir(&opts) {
                eprintln!("vanilla asset extraction failed: {err}");
                exit(1);
            }
        }
        if extract_bedrock_only {
            let opts = beichen_vanilla_extract::BedrockExtractOptions {
                out_dir,
                accept_eula: true,
                ..Default::default()
            };
            if let Err(err) = beichen_vanilla_extract::extract_bedrock_to_runtime_dir(&opts) {
                eprintln!("bedrock mapping extraction failed: {err}");
                exit(1);
            }
        }
        return;
    }

    let data_init = if let Some(dir) = data_dir.as_deref() {
        mc_data::init(dir)
    } else {
        mc_data::init_from_env()
    };
    if let Err(err) = data_init {
        eprintln!(
            "Failed to load runtime Minecraft assets: {err}\n\
             Run `beichenmc --extract --accept-eula` (or `cargo run -p beichen-vanilla-extract -- extract --accept-eula`) \
             or set `BEICHEN_DATA_DIR` / `--data-dir <dir>`."
        );
        exit(1);
    }

    if let Err(err) = init_runtime_asset_subsystems() {
        eprintln!(
            "Failed to initialize runtime Minecraft assets: {err}\n\
             Run `beichenmc --extract --accept-eula` (or `cargo run -p beichen-vanilla-extract -- extract --accept-eula`) \
             or set `BEICHEN_DATA_DIR` / `--data-dir <dir>`."
        );
        exit(1);
    }

    // `Config::load` reads `server.toml` when it exists and `server.properties`
    // either way (the vanilla/Paper layout is `server.properties` only); a
    // broken file is fatal, an absent one is the plain-vanilla root.
    let mut config = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e:#}");
            exit(2);
        }
    };
    // Validate the effective settings, not just the launcher's text
    // preflight: server.properties can override a bind, and an upgraded
    // worker must enforce the same boundary before opening any socket.
    if let Some(expected) = std::env::var_os("BEICHEN_REQUIRED_GATE_SECRET") {
        let valid = matches!(&config.forwarding,
            beichen_net::config::Forwarding::Velocity { secret_file, .. }
            if std::fs::canonicalize(secret_file).is_ok_and(|path| std::fs::canonicalize(&expected).is_ok_and(|p| p == path))
        ) && !config.online_mode && config.bind_addr().is_ok_and(|addr| {
            addr.ip().is_loopback() && addr.port() != 0
                && std::env::var("BEICHEN_GATE_BACKEND_ADDR").ok().is_some_and(|target| {
                    use std::net::ToSocketAddrs;
                    target.to_socket_addrs().is_ok_and(|mut addrs| addrs.any(|a| a == addr))
                })
        });
        if !valid {
            eprintln!("edge gate requires the configured loopback endpoint and matching Velocity forwarding secret");
            exit(2);
        }
    }
    if !cfg_path.is_file() {
        eprintln!(
            "{}: no server.toml; using defaults plus server.properties (write server.toml for the BeichenMC-only keys)",
            cfg_path.display()
        );
    }
    if let Some(warning) = config.exposure_warning() {
        tracing::warn!("{warning}");
    }
    if let Some(warning) = config.proxy_allowlist_warning() {
        tracing::warn!("{warning}");
    }

    // `beichenmc.yml` sits beside `server.toml`; a missing one is rendered
    // from the profile seed (`<profiles_dir>/<profile>.yml`) over its base.
    // The console colour comes from `beichen.console.color`; events logged
    // before this point use `auto`. Reuse the loaded settings when generating
    // a missing file so boot parses `beichenmc.yml` / `schema.json` once here.
    config.settings_file = Some(cfg_dir.join("beichenmc.yml"));
    let settings_file = config.settings_file.clone().expect("just set");
    let seed = config.profiles_dir.join(format!("{}.yml", config.profile));
    let color = if !settings_file.is_file() {
        match beichen_paper::load_settings(seed.is_file().then_some(seed.as_path()), None) {
            Ok(settings) => {
                let text = beichen_paper::render_file(&settings.tree);
                if let Err(e) = std::fs::write(&settings_file, text) {
                    eprintln!("writing {}: {e}", settings_file.display());
                    exit(2);
                }
                settings.knobs.beichen.console.color
            }
            Err(e) => {
                eprintln!("profile seed for {}: {e}", settings_file.display());
                exit(2);
            }
        }
    } else {
        // A broken settings file keeps the defaults here: `Server::new` reports it fatally right after.
        beichen_paper::load_settings(
            seed.is_file().then_some(seed.as_path()),
            Some(settings_file.as_path()),
        )
        .map(|s| s.knobs.beichen.console.color)
        .unwrap_or_default()
    };
    beichen_server::console_fmt::set_color_preference(color);

    // The environment assets (dimension, biome, and timeline tracks) load before the first tick:
    // a bad asset stops the start here, not inside a tick.
    if let Err(e) = beichen_world::environment::validate() {
        eprintln!("environment assets: {e}");
        exit(2);
    }
    if let Err(e) = beichen_server::gameplay::mobs::villagers::validate_schedule() {
        eprintln!("villager schedule: {e}");
        exit(2);
    }
    let config = Arc::new(config);
    if config.bedrock.enabled {
        let bdir = data_dir
            .clone()
            .or_else(|| mc_data::resolve_data_dir().ok())
            .unwrap_or_else(|| PathBuf::from("vanilla-data"));
        let mappings = beichen_bedrock::mapping::BedrockMappings::init_from_data_dir(&bdir);
        tracing::info!(
            protocol = mappings.bedrock_protocol,
            version = %mappings.bedrock_version,
            loaded_from_archive = mappings.loaded_from_archive,
            items = mappings.item_registry.len(),
            "Bedrock crossplay mappings initialized"
        );
    }

    // Tick-thread inbox: connection tasks produce `NetEvent`s here. The channel
    // itself stays unbounded so control events (Join/Quit/Command/…) can never be
    // dropped; play packets are bounded per connection by `InGate` in beichen-net
    // (a connection that floods past it is disconnected).
    let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded::<NetEvent>();
    let shared = NetShared::new(inbound_tx).with_receiver(inbound_rx);
    let stopping = Arc::new(AtomicBool::new(false));
    let handoff_armed = Arc::new(AtomicBool::new(false));

    // `[db.<name>]`: open each configured connection's pool before anything accepts. A missing or
    // malformed url_file aborts the boot, so a configured database is never silently absent.
    let db_slot = match beichen_server::boot_plugins::open_db(&config.db) {
        Ok(slot) => slot,
        Err(e) => {
            eprintln!("db: {e:#}");
            exit(1);
        }
    };
    // Vanilla ban/whitelist JSON files live beside the ops file (the server directory).
    let access_dir = config.ops_file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let server_properties = cfg_dir.join("server.properties");
    shared.set_access(Arc::new(
        net::access::AccessControl::load(access_dir, config.white_list)
            .with_server_properties(&server_properties),
    ));

    // Tokio runtime: created before StandbyBoot so standby workers can pre-generate
    // online-mode X25519/HTTP state off the freeze path.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("tokio-worker")
        .thread_stack_size(mc_nbt::DECODE_THREAD_STACK)
        .on_thread_start(|| beichen_profiler::register_current_thread("tokio-worker"))
        .enable_all()
        .build()
        .expect("tokio runtime");

    let prewarmed_online = if worker {
        match rt.block_on(net::prewarm_online_auth(&config)) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("online auth prewarm: {e:#}");
                exit(1);
            }
        }
    } else {
        None
    };

    // World-independent Standby Boot (touches zero world/region/playerdata files).
    let standby = match beichen_server::hot_restart::StandbyBoot::prepare(
        (*config).clone(),
        db_slot,
        prewarmed_online.clone(),
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("server standby init: {e:#}");
            exit(1);
        }
    };
    // Reclaim temporary boot/config/asset-load heap pages on the exact boot
    // thread that allocated them before entering the steady-state runtime.
    beichen_server::trim_allocator();

    // Parse the lazily-built vanilla advancement tree off the tick thread
    // (`beichen_menu::prewarm()` already ran in `init_runtime_asset_subsystems`).
    // Its first touch would otherwise stall the first player's join (`on_join`).
    // On takeover the tree was already warmed during standby boot, so build
    // it synchronously here (still off the freeze path) instead of racing it.
    if takeover_fd.is_some() {
        let _ = beichen_server::gameplay::advancements::tree();
    } else {
        let _ = std::thread::Builder::new().name("prewarm".into()).spawn(|| {
            beichen_server::gameplay::advancements::tree();
        });
    }

    #[cfg(unix)]
    struct PendingTakeover {
        generation: u64,
        trigger_unix_ms: u64,
        takeover_sock: std::os::unix::net::UnixStream,
    }

    #[cfg(unix)]
    let control_tx: Option<Arc<std::sync::Mutex<std::os::unix::net::UnixStream>>> = if worker {
        let fd = match control_fd {
            Some(fd) => fd,
            None => {
                eprintln!("--worker requires --control-fd <fd>");
                exit(2);
            }
        };
        let sock = match unsafe { beichen_hot_restart::transport::adopt_inherited_unix_stream(fd) }
        {
            Ok(s) => s,
            Err(e) => {
                eprintln!("adopt --control-fd: {e:#}");
                exit(1);
            }
        };
        let _ = beichen_hot_restart::transport::send_msg(
            &sock,
            &beichen_hot_restart::WorkerToSupervisor::StandbyReady {
                protocol_version: mc_data::PROTOCOL_VERSION,
                schema_version: beichen_hot_restart::HANDOFF_SCHEMA_V1,
                pid: std::process::id(),
            },
            &[],
        );
        Some(Arc::new(std::sync::Mutex::new(sock)))
    } else {
        None
    };

    #[cfg(not(unix))]
    let _ = (control_fd, takeover_fd, worker_generation);

    // Independent heartbeat emitter (unix worker only): a dedicated thread
    // reports tick-loop progress to the supervisor about once a second over
    // the same serialized control socket (`control_tx`'s mutex serializes
    // every frame, so heartbeats can never interleave with RequestHotRestart
    // or readiness messages). It deliberately does NOT run on the tick
    // thread: if the tick thread wedges, heartbeats keep arriving with a
    // frozen counter and the supervisor watchdog kills + respawns this
    // worker; if this thread wedges, heartbeats stop and the supervisor
    // detects that too (once the first nonzero counter registered us).
    #[cfg(unix)]
    if let Some(ctrl) = &control_tx {
        let ctrl_hb = Arc::clone(ctrl);
        let generation_hb = worker_generation;
        let _ = std::thread::Builder::new()
            .name("hot-restart-heartbeat".into())
            .spawn(move || {
                loop {
                    let tick_count =
                        beichen_server::tick::tick_progress_counter().load(Ordering::Relaxed);
                    let msg = beichen_hot_restart::WorkerToSupervisor::Heartbeat {
                        generation: generation_hb,
                        pid: std::process::id(),
                        tick_count,
                        monotonic_ms: beichen_server::hot_restart::unix_now_ms(),
                    };
                    let sent = {
                        let sock = ctrl_hb.lock().unwrap();
                        beichen_hot_restart::transport::send_msg(&sock, &msg, &[])
                    };
                    if sent.is_err() {
                        // Control channel gone: the supervisor is gone too;
                        // the control-receiver thread owns shutdown.
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            });
    }

    // If this worker was spawned with `--takeover-fd`, block here until Worker A
    // finishes quiescing & flushing the world, then adopt all FDs + Play state.
    #[allow(unused_mut)]
    let mut adopted_game_listener: Option<std::net::TcpListener> = None;
    #[allow(unused_mut)]
    let mut adopted_rcon_listener: Option<std::net::TcpListener> = None;
    #[allow(unused_mut)]
    let mut prepared_adopted_conns: Vec<net::PreparedAdoptedConn> = Vec::new();
    #[allow(unused_mut)]
    let mut plugins_already_installed = false;
    #[cfg(unix)]
    let mut takeover_ack_info: Option<(std::os::unix::net::UnixStream, u64, usize)> = None;

    #[allow(unused_mut)]
    let mut server = {
        #[cfg(unix)]
        if let Some(tfd) = takeover_fd {
            let takeover_sock =
                match unsafe { beichen_hot_restart::transport::adopt_inherited_unix_stream(tfd) } {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("adopt --takeover-fd: {e:#}");
                        exit(1);
                    }
                };
            let received = match beichen_hot_restart::transport::recv_handoff_bundle(
                &takeover_sock,
                mc_data::PROTOCOL_VERSION,
            ) {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!("hot-restart handoff receive failed: {e:#}");
                    if let Some(ref ctrl) = control_tx {
                        let _ = beichen_hot_restart::transport::send_msg(
                            &ctrl.lock().unwrap(),
                            &beichen_hot_restart::WorkerToSupervisor::HandoffFailed {
                                reason: format!("{e:#}"),
                            },
                            &[],
                        );
                    }
                    exit(1);
                }
            };
            shared.set_next_conn_id(received.snapshot.core.next_conn_id);
            let adopted_conns = beichen_server::hot_restart::build_adopted_conns(
                &received.snapshot,
                received.clients,
            );
            let (prepared, conn_handles) = shared.prepare_adopted_conns(adopted_conns);
            prepared_adopted_conns = prepared;
            adopted_game_listener = received.game_listener;
            adopted_rcon_listener = received.rcon_listener;

            let mut srv = match Server::from_standby(
                standby,
                shared.clone(),
                stopping.clone(),
                handoff_armed.clone(),
            ) {
                Ok(s) => s,
                Err(e) => {
                    let msg = format!("server takeover init: {e:#}");
                    let _ = beichen_hot_restart::transport::send_reject(&takeover_sock, &msg);
                    if let Some(ref ctrl) = control_tx {
                        let _ = beichen_hot_restart::transport::send_msg(
                            &ctrl.lock().unwrap(),
                            &beichen_hot_restart::WorkerToSupervisor::HandoffFailed { reason: msg },
                            &[],
                        );
                    }
                    exit(1);
                }
            };

            // Install plugins & command aliases BEFORE adopting players so command trees
            // and plugin scoreboards/bossbars reconcile accurately on Tick 1.
            beichen_server::boot_plugins::install(&mut srv);
            srv.load_command_aliases();
            plugins_already_installed = true;

            let elapsed_ms = beichen_server::hot_restart::unix_now_ms()
                .saturating_sub(received.freeze_start_unix_ms);
            let adopted_count = conn_handles.len();
            if let Err(e) = beichen_server::hot_restart::adopt_hot_players(
                &mut srv,
                &received.snapshot,
                conn_handles,
                elapsed_ms,
            ) {
                let reason = format!("invalid takeover snapshot: {e:#}");
                let _ = beichen_hot_restart::transport::send_reject(&takeover_sock, &reason);
                if let Some(ctrl) = &control_tx {
                    let _ = beichen_hot_restart::transport::send_msg(
                        &ctrl.lock().unwrap(),
                        &beichen_hot_restart::WorkerToSupervisor::HandoffFailed { reason },
                        &[],
                    );
                }
                exit(1);
            }
            takeover_ack_info = Some((takeover_sock, elapsed_ms, adopted_count));
            srv
        } else {
            match Server::from_standby(
                standby,
                shared.clone(),
                stopping.clone(),
                handoff_armed.clone(),
            ) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("server init: {e:#}");
                    exit(1);
                }
            }
        }
        #[cfg(not(unix))]
        match Server::from_standby(
            standby,
            shared.clone(),
            stopping.clone(),
            handoff_armed.clone(),
        ) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("server init: {e:#}");
                exit(1);
            }
        }
    };

    #[cfg(unix)]
    let pending_takeover: Arc<std::sync::Mutex<Option<PendingTakeover>>> =
        Arc::new(std::sync::Mutex::new(None));

    // Wire `/hotrestart` and the supervisor control-socket listener when running as `--worker`.
    // The request carries no binary path: the supervisor chooses the standby
    // binary from its trusted configuration alone. Console/RCON lines that
    // reach this worker therefore have no binary authority — the only
    // upgrade-selection paths are the OS-level `--supervise --upgrade-binary`
    // launch argument and `supervisor upgrade` on PID 1 stdin, both handled
    // by the supervisor itself.
    #[cfg(unix)]
    if let Some(ref ctrl) = control_tx {
        let ctrl_cb = Arc::clone(ctrl);
        server.services.hot_restart_request = Some(Arc::new(move |caller| {
            let msg = beichen_hot_restart::WorkerToSupervisor::RequestHotRestart {
                caller: caller.to_owned(),
            };
            beichen_hot_restart::transport::send_msg(&ctrl_cb.lock().unwrap(), &msg, &[])
                .map_err(|e| format!("failed to contact supervisor: {e:#}"))?;
            Ok("Starting standby worker for zero-drop hot restart...".into())
        }));

        if let Ok(ctrl_rx) = ctrl.lock().unwrap().try_clone() {
            let shared_ctrl = shared.clone();
            let stopping_ctrl = stopping.clone();
            let handoff_armed_ctrl = handoff_armed.clone();
            let pending_ctrl = Arc::clone(&pending_takeover);
            let telemetry_ctrl = Arc::clone(&server.services.telemetry);
            let _ = std::thread::Builder::new()
                .name("hot-restart-ctrl".into())
                .spawn(move || {
                    loop {
                        match beichen_hot_restart::transport::recv_msg::<
                            beichen_hot_restart::SupervisorToWorker,
                        >(&ctrl_rx, 1)
                        {
                            Ok(Some((msg, mut fds))) => match msg {
                                beichen_hot_restart::SupervisorToWorker::ConsoleLine(line) => {
                                    let (tx, _rx) = tokio::sync::oneshot::channel();
                                    let _ = shared_ctrl.send_command("console".into(), line, tx);
                                }
                                beichen_hot_restart::SupervisorToWorker::GracefulStop => {
                                    tracing::info!("received GracefulStop from supervisor");
                                    stopping_ctrl.store(true, Ordering::Relaxed);
                                    shared_ctrl.cancel.cancel();
                                    shared_ctrl.wake_command();
                                    break;
                                }
                                beichen_hot_restart::SupervisorToWorker::HotRestartAborted {
                                    reason,
                                } => {
                                    telemetry_ctrl.hot_restart().record_aborted();
                                    tracing::error!(
                                        %reason,
                                        "hot restart aborted before commit; continuing normally"
                                    );
                                }
                                beichen_hot_restart::SupervisorToWorker::BeginTakeover {
                                    generation,
                                    trigger_unix_ms,
                                } => {
                                    let Some(fd) = fds.pop() else {
                                        tracing::error!(
                                            "BeginTakeover missing takeover socketpair FD"
                                        );
                                        continue;
                                    };
                                    let sock = std::os::unix::net::UnixStream::from(fd);
                                    *pending_ctrl.lock().unwrap() = Some(PendingTakeover {
                                        generation,
                                        trigger_unix_ms,
                                        takeover_sock: sock,
                                    });
                                    handoff_armed_ctrl.store(true, Ordering::Release);
                                    shared_ctrl.wake_command();
                                    break;
                                }
                            },
                            Ok(None) | Err(_) => {
                                // Supervisor disconnected unexpectedly -> graceful stop.
                                stopping_ctrl.store(true, Ordering::Relaxed);
                                shared_ctrl.cancel.cancel();
                                shared_ctrl.wake_command();
                                break;
                            }
                        }
                    }
                });
        }
    }

    // Sampling profiler (`/profiler`): install the per-sample tag fn once and register the tick thread
    // with the sampler. `tick::sampler_tags` only loads atomics — it runs inside the SIGPROF handler, and
    // its tags name the in-flight tick, its phase and its sub-phase work.
    beichen_profiler::set_tag_fn(beichen_server::tick::sampler_tags);

    // Dedicated tick thread owns `Server` end-to-end.
    let tick_handle = std::thread::Builder::new()
        .name("tick".into())
        .stack_size(mc_nbt::DECODE_THREAD_STACK)
        .spawn(move || {
            beichen_profiler::register_current_thread("tick");
            if plugins_already_installed {
                beichen_server::tick::run_with_plugins_installed(server)
            } else {
                beichen_server::tick::run(server)
            }
        })
        .expect("spawn tick thread");

    // In standalone mode (non-worker), handle Ctrl-C/SIGTERM and stdin directly.
    // Under `--supervise`, PID 1 owns stdin and signal delivery via `--control-fd`:
    // forwarding GracefulStop there sets `stopping` + cancels `shared`, and the
    // supervisor also forwards PID 1 stdin console lines over the control socket,
    // so a worker must never read its own (null) stdin.
    if !worker {
        {
            let stopping = stopping.clone();
            let cancel = shared.cancel.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("signal rt")
                    .block_on(async {
                        shutdown_signal().await;
                        tracing::info!("stopping…");
                        stopping.store(true, Ordering::Relaxed);
                        cancel.cancel();
                    });
            });
        }

        // Console lines from stdin (Pterodactyl's Stop button writes `stop` here) run like RCON lines.
        beichen_server::console::spawn_stdin_reader(shared.clone());
    }

    enum NetRunOutcome {
        Normal { listener_failed: bool },
        Handoff(net::HandoffQuiesceResult),
    }

    let net_outcome = rt.block_on(async move {
        let mut tasks = tokio::task::JoinSet::new();
        {
            let cfg = config.clone();
            let shared = shared.clone();
            let prewarmed = prewarmed_online.clone();
            tasks.spawn(async move {
                let listener = match adopted_game_listener {
                    Some(std_l) => {
                        std_l.set_nonblocking(true)?;
                        tokio::net::TcpListener::from_std(std_l)?
                    }
                    None => {
                        cfg.validate()?;
                        tokio::net::TcpListener::bind(cfg.bind_addr()?).await?
                    }
                };
                net::serve_with_handoff(listener, prepared_adopted_conns, prewarmed, cfg, shared)
                    .await
            });
        }
        if config.rcon.enabled {
            let rcfg = config.rcon.clone();
            let shared = shared.clone();
            tasks.spawn(async move {
                match adopted_rcon_listener {
                    Some(std_l) => {
                        std_l.set_nonblocking(true)?;
                        let listener = tokio::net::TcpListener::from_std(std_l)?;
                        net::rcon::serve(listener, rcfg, shared).await
                    }
                    None => net::rcon::listen(rcfg, shared).await,
                }
            });
        }
        if config.bedrock.enabled {
            let bcfg = config.clone();
            let shared = shared.clone();
            tasks.spawn(async move { net::bedrock_listener::listen_bedrock(bcfg, shared).await });
        }
        // Vanilla's boot-completion line (initial boot) + worker supervisor readiness notification.
        {
            let shared = shared.clone();
            #[cfg(unix)]
            let ctrl_ready = control_tx.clone();
            tasks.spawn(async move {
                let mut up = shared.listener_up();
                if !*up.borrow_and_update() {
                    let _ = up.changed().await;
                }
                if !plugins_already_installed {
                    boot::print();
                    // Return temporary boot/worldgen/prewarm heap pages to the OS once startup completes (I5).
                    beichen_server::trim_allocator();
                }
                #[cfg(unix)]
                if let Some((sock, elapsed_ms, adopted_count)) = takeover_ack_info {
                    let _ = beichen_hot_restart::transport::send_takeover_ack(
                        &sock,
                        elapsed_ms,
                        adopted_count,
                    );
                    if let Some(ref ctrl) = ctrl_ready {
                        let _ = beichen_hot_restart::transport::send_msg(
                            &ctrl.lock().unwrap(),
                            &beichen_hot_restart::WorkerToSupervisor::TakeoverComplete {
                                generation: worker_generation,
                                elapsed_ms,
                                adopted_players: adopted_count,
                            },
                            &[],
                        );
                    }
                } else if let Some(ref ctrl) = ctrl_ready {
                    let _ = beichen_hot_restart::transport::send_msg(
                        &ctrl.lock().unwrap(),
                        &beichen_hot_restart::WorkerToSupervisor::LiveReady {
                            generation: worker_generation,
                            pid: std::process::id(),
                        },
                        &[],
                    );
                }
                // The select below treats the first finished task as the end of the server,
                // so this one lives until shutdown like the listeners.
                tokio::select! {
                    _ = shared.cancel.cancelled() => {}
                    _ = shared.handoff_quiesce.cancelled() => {}
                }
                Ok(())
            });
        }
        // Wait for cancellation, hot-restart quiesce, or the standalone shutdown signal, or the first task to finish.
        let mut listener_failed = false;
        let mut is_handoff = false;
        tokio::select! {
            biased;
            _ = shared.handoff_quiesce.cancelled() => {
                is_handoff = true;
            }
            _ = shutdown_signal(), if !worker => {
                tracing::info!("stopping…");
                stopping.store(true, Ordering::Relaxed);
                shared.cancel.cancel();
            }
            _ = shared.cancel.cancelled() => {}
            r = tasks.join_next() => {
                match r {
                    Some(Err(e)) => {
                        tracing::error!("listener task panicked: {e}");
                        if e.is_panic() {
                            exit(1);
                        }
                        listener_failed = true;
                    }
                    Some(Ok(Err(e))) => {
                        tracing::error!("listener failed: {e:#}");
                        eprintln!("listener failed: {e:#}");
                        listener_failed = true;
                    }
                    Some(Ok(Ok(()))) | None => {}
                }
            }
        }
        if is_handoff {
            shared
                .wait_for_handoff_conns(std::time::Duration::from_secs(3))
                .await;
            // Cancel non-TCP auxiliary tasks (e.g., standalone Bedrock UDP listener) cleanly.
            // Listener tasks check `handoff_quiesce` biased before `cancel`, so joining all
            // tasks first guarantees both `game_listener` and `rcon_listener` are stashed.
            shared.cancel.cancel();
            while tasks.join_next().await.is_some() {}
            let quiesced = shared.take_handoff_quiesce_result();
            return NetRunOutcome::Handoff(quiesced);
        }
        shared.cancel.cancel();
        if listener_failed {
            stopping.store(true, Ordering::Relaxed);
        }
        while tasks.join_next().await.is_some() {}
        NetRunOutcome::Normal { listener_failed }
    });

    match net_outcome {
        #[allow(unused_mut)]
        NetRunOutcome::Handoff(mut quiesced) => {
            #[cfg(unix)]
            {
                use std::os::fd::OwnedFd;
                let mut server = tick_handle.join().expect("tick thread panicked");
                beichen_server::hot_restart::drain_inbound_into_quiesced(
                    &mut server,
                    &mut quiesced.conns,
                );
                let Some(pending) = pending_takeover.lock().unwrap().take() else {
                    tracing::error!("handoff armed without PendingTakeover; falling back to close_world");
                    beichen_server::tick::close_world(server);
                    beichen_server::boot_plugins::shutdown_process(perf_map);
                    beichen_server::fswriter::drain_logs(std::time::Duration::from_secs(2));
                    exit(1);
                };
                let snapshot = beichen_server::hot_restart::capture_snapshot(
                    &server,
                    &quiesced.conns,
                    pending.generation,
                    pending.trigger_unix_ms,
                );
                let tier2_active = snapshot.tier2_world_overlay.is_some();
                // Release all ChunkIo/region handles before Worker B opens disk.
                beichen_server::hot_restart::flush_worlds_for_handoff(server, tier2_active);

                let game_fd = quiesced.game_listener.map(OwnedFd::from);
                let rcon_fd = quiesced.rcon_listener.map(OwnedFd::from);
                let client_fds: Vec<(u64, OwnedFd)> = quiesced
                    .conns
                    .into_iter()
                    .map(|c| (c.id, OwnedFd::from(c.stream)))
                    .collect();

                match beichen_hot_restart::transport::send_handoff_bundle(
                    &pending.takeover_sock,
                    &snapshot,
                    game_fd,
                    rcon_fd,
                    client_fds,
                ) {
                    Ok((elapsed_ms, adopted_players)) => {
                        tracing::info!(
                            elapsed_ms,
                            adopted_players,
                            generation = pending.generation,
                            "hot-restart handoff complete; old worker exiting cleanly"
                        );
                    }
                    Err(e) => {
                        tracing::error!("hot-restart handoff transfer failed: {e:#}");
                        beichen_server::boot_plugins::shutdown_process(perf_map);
                        beichen_server::fswriter::drain_logs(std::time::Duration::from_secs(2));
                        exit(1);
                    }
                }
                beichen_server::boot_plugins::shutdown_process(perf_map);
                beichen_server::fswriter::drain_logs(std::time::Duration::from_secs(2));
                return;
            }
            #[cfg(not(unix))]
            {
                let _ = quiesced;
                let server = tick_handle.join().expect("tick thread panicked");
                beichen_server::tick::close_world(server);
                beichen_server::boot_plugins::shutdown_process(perf_map);
                beichen_server::fswriter::drain_logs(std::time::Duration::from_secs(2));
                return;
            }
        }
        NetRunOutcome::Normal { listener_failed } => {
            let server = tick_handle.join().expect("tick thread panicked");
            // Shared with the tick-panic fault exit (`tick::fail_stop`).
            beichen_server::tick::close_world(server);
            beichen_server::boot_plugins::shutdown_process(perf_map);
            tracing::info!("stopped");
            // `close_world` drained every file write before this line; the queued log lines follow, with a bounded wait: stdout may be stuck.
            beichen_server::fswriter::drain_logs(std::time::Duration::from_secs(2));
            if listener_failed {
                exit(1);
            }
        }
    }
}

const MOJANG_EULA_URL: &str = "https://aka.ms/MinecraftEULA";
const DEFAULT_EULA_TXT: &str = "\
# By changing the setting below to TRUE you are indicating your agreement to the Minecraft EULA (https://aka.ms/MinecraftEULA).
# BeichenMC is an independent, unofficial Minecraft server implementation and is not affiliated with Mojang AB or Microsoft.
eula=false
";

/// Require Minecraft EULA acceptance before booting the dedicated server.
/// Accepts `--accept-eula`, `BEICHEN_ACCEPT_EULA=1|true|yes`, or `eula=true` in
/// `<cfg_dir>/eula.txt`. Creates a default `eula.txt` with `eula=false` when absent.
fn check_or_init_eula(cfg_dir: &std::path::Path, accepted_override: bool) -> Result<(), String> {
    if accepted_override {
        return Ok(());
    }
    let eula_path = cfg_dir.join("eula.txt");
    if let Ok(text) = std::fs::read_to_string(&eula_path) {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim().eq_ignore_ascii_case("eula")
                && v.trim().eq_ignore_ascii_case("true")
            {
                return Ok(());
            }
        }
        return Err(format!(
            "You need to agree to the Minecraft EULA ({MOJANG_EULA_URL}) in order to run the server.\n\
             Edit {} and set `eula=true` (or pass `--accept-eula` / `BEICHEN_ACCEPT_EULA=1`).",
            eula_path.display()
        ));
    }
    if let Some(parent) = eula_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&eula_path, DEFAULT_EULA_TXT);
    Err(format!(
        "Created {}. You need to agree to the Minecraft EULA ({MOJANG_EULA_URL}) in order to run the server.\n\
         Set `eula=true` in {} (or pass `--accept-eula` / `BEICHEN_ACCEPT_EULA=1`) and restart.",
        eula_path.display(),
        eula_path.display()
    ))
}

fn init_runtime_asset_subsystems() -> Result<(), String> {
    mc_worldgen::init().map_err(|e| format!("worldgen: {e}"))?;
    mc_advancements::init().map_err(|e| format!("advancements: {e}"))?;
    mc_loot::init().map_err(|e| format!("loot: {e}"))?;
    beichen_world::trial_spawner::init_configs().map_err(|e| format!("trial_spawner: {e}"))?;
    beichen_world::environment::validate().map_err(|e| format!("world environment: {e}"))?;
    for file in [
        "brewing.json",
        "cooking.json",
        "fuel.json",
        "enchant_tags.json",
        "recipes.json",
        "stonecutting.json",
    ] {
        mc_data::resolve_asset_path(
            &format!("menu/{file}"),
            Some(&format!("crates/beichen-menu/assets/{file}")),
        )
        .map_err(|e| format!("menu ({file}): {e}"))?;
    }
    beichen_menu::prewarm();
    Ok(())
}

#[cfg(test)]
mod eula_tests {
    use super::*;

    #[test]
    fn creates_eula_txt_rejects_false_and_accepts_true_or_flag() {
        let dir = std::env::temp_dir().join(format!("beichen-srv-eula-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Missing eula.txt -> creates eula=false and rejects
        let err = check_or_init_eula(&dir, false).unwrap_err();
        assert!(err.contains("aka.ms/MinecraftEULA"));
        let created = std::fs::read_to_string(dir.join("eula.txt")).unwrap();
        assert!(created.contains("eula=false"));

        // 2. eula=false -> still rejects
        assert!(check_or_init_eula(&dir, false).is_err());

        // 3. --accept-eula override -> accepts even with eula=false on disk
        assert!(check_or_init_eula(&dir, true).is_ok());

        // 4. eula=true -> accepts
        std::fs::write(dir.join("eula.txt"), "# accepted\neula=true\n").unwrap();
        assert!(check_or_init_eula(&dir, false).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_ignores_nogui_and_keeps_server_toml() {
        let parse = |items: &[&str]| {
            parse_cli_args(items.iter().map(|s| s.to_string()), false, false).unwrap()
        };
        assert_eq!(parse(&["nogui"]).cfg_path, PathBuf::from("server.toml"));
        assert_eq!(parse(&["--nogui"]).cfg_path, PathBuf::from("server.toml"));
        assert_eq!(parse(&["-nogui"]).cfg_path, PathBuf::from("server.toml"));
        assert_eq!(parse(&["NOGUI"]).cfg_path, PathBuf::from("server.toml"));
        assert_eq!(
            parse(&["nogui", "custom.toml"]).cfg_path,
            PathBuf::from("custom.toml")
        );
        assert_eq!(
            parse(&["custom.toml", "--nogui"]).cfg_path,
            PathBuf::from("custom.toml")
        );
    }

    #[test]
    fn cli_upgrade_binary_is_supervisor_only_and_stripped_from_workers() {
        let parse = |items: &[&str]| {
            parse_cli_args(items.iter().map(|s| s.to_string()), false, false)
        };
        let cli = parse(&["--supervise", "--upgrade-binary", "/opt/beichenmc-v2"]).unwrap();
        assert_eq!(cli.upgrade_binary, Some(PathBuf::from("/opt/beichenmc-v2")));
        let cli = parse(&["--supervise", "--upgrade-binary=/opt/beichenmc-v2"]).unwrap();
        assert_eq!(cli.upgrade_binary, Some(PathBuf::from("/opt/beichenmc-v2")));
        // Without --supervise the staged binary is refused outright: it is
        // not a worker option a spawned child may be tricked into honouring.
        let err = parse(&["--upgrade-binary", "/opt/beichenmc-v2"]).unwrap_err();
        assert!(err.contains("--supervise"), "unexpected error: {err}");
        let err = parse(&["--worker", "--upgrade-binary", "/opt/beichenmc-v2"]).unwrap_err();
        assert!(err.contains("--supervise"), "unexpected error: {err}");
        // Supervisor hands workers the remaining args only.
        let stripped = strip_upgrade_binary_args(&[
            "--supervise".to_string(),
            "--upgrade-binary".to_string(),
            "/opt/beichenmc-v2".to_string(),
            "server.toml".to_string(),
            "--upgrade-binary=/opt/beichenmc-v3".to_string(),
        ]);
        assert_eq!(stripped, vec!["--supervise".to_string(), "server.toml".to_string()]);
    }

    #[test]
    fn thp_defrag_parser_flags_synchronous_policies_only() {
        assert!(thp_defrag_is_synchronous("always defer defer+madvise [madvise] never\n"));
        assert!(thp_defrag_is_synchronous("[always] defer defer+madvise madvise never\n"));
        assert!(!thp_defrag_is_synchronous("always [defer] defer+madvise madvise never\n"));
        assert!(!thp_defrag_is_synchronous("always defer [defer+madvise] madvise never\n"));
        assert!(!thp_defrag_is_synchronous("always defer defer+madvise madvise [never]\n"));
        assert!(!thp_defrag_is_synchronous(""));
    }

    #[test]
    fn thp_policy_enabled_detects_madvise_and_always() {
        assert!(thp_policy_enabled("always [madvise] never\n"));
        assert!(thp_policy_enabled("[always] madvise never\n"));
        assert!(!thp_policy_enabled("always madvise [never]\n"));
        assert!(!thp_policy_enabled("always [inherit] madvise never\n"));
    }

    #[test]
    fn hot_text_hugepage_range_aligns_and_caps_at_8mib() {
        let maps = "\
555555400000-555555500000 r--p 00000000 08:01 100 /usr/local/bin/beichenmc
555555500000-555556300000 r-xp 00100000 08:01 100 /usr/local/bin/beichenmc
7f0000000000-7f0000800000 r-xp 00000000 08:01 200 /lib/x86_64-linux-gnu/libc.so.6
";
        // 0x555555500000 rounds up to 0x555555600000; 0x555556300000 rounds down to 0x555556200000 (12 MiB -> capped at 8 MiB).
        assert_eq!(
            find_hot_text_hugepage_range(maps, Some("/usr/local/bin/beichenmc")),
            Some((0x5555_5560_0000, 8 * 1024 * 1024))
        );
        // Sub-2MiB segment returns None.
        let small = "555555500000-555555680000 r-xp 00100000 08:01 100 /usr/local/bin/beichenmc\n";
        assert_eq!(
            find_hot_text_hugepage_range(small, Some("/usr/local/bin/beichenmc")),
            None
        );
        // Shared libraries are ignored when exe_path is None.
        let only_so = "7f0000000000-7f0000800000 r-xp 00000000 08:01 200 /lib/libc.so.6\n";
        assert_eq!(find_hot_text_hugepage_range(only_so, None), None);
    }
}
