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
    data_dir: Option<PathBuf>,
    cfg_path: PathBuf,
}

fn parse_cli_args<I>(args: I, env_perf_map: bool, env_accept_eula: bool) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = String>,
{
    let mut perf_map = env_perf_map;
    let mut accept_eula = env_accept_eula;
    let mut extract_only = false;
    let mut extract_bedrock_only = false;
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
    let cfg_path = positional
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("server.toml"));
    Ok(CliArgs {
        perf_map,
        accept_eula,
        extract_only,
        extract_bedrock_only,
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
    let cli = match parse_cli_args(std::env::args().skip(1), env_perf_map, env_accept_eula) {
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
        data_dir,
        cfg_path,
    } = cli;

    beichen_server::boot_plugins::init_process(perf_map);

    let cfg_dir = cfg_path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    // Minecraft EULA gate: require `eula=true` in `eula.txt` (or `--accept-eula` /
    // `BEICHEN_ACCEPT_EULA=1`) before extracting assets or booting the server.
    if let Err(msg) = check_or_init_eula(&cfg_dir, accept_eula) {
        eprintln!("{msg}");
        exit(1);
    }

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

    let server = match Server::new((*config).clone(), shared.clone(), stopping.clone()) {
        Ok(mut s) => {
            s.services.db = db_slot;
            s
        }
        Err(e) => {
            eprintln!("server init: {e:#}");
            exit(1);
        }
    };
    // Reclaim temporary boot/config/asset-load heap pages on the exact boot
    // thread that allocated them before entering the steady-state runtime.
    beichen_server::trim_allocator();

    // Parse the lazily-built vanilla advancement tree off the tick thread
    // (`beichen_menu::prewarm()` already ran in `init_runtime_asset_subsystems`).
    // Its first touch would otherwise stall the first player's join (`on_join`).
    let _ = std::thread::Builder::new().name("prewarm".into()).spawn(|| {
        beichen_server::gameplay::advancements::tree();
    });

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
            beichen_server::tick::run(server)
        })
        .expect("spawn tick thread");

    // Console lines from stdin (Pterodactyl's Stop button writes `stop` here) run like RCON lines.
    beichen_server::console::spawn_stdin_reader(shared.clone());

    // Tokio runtime: TCP accept loop + optional RCON. Every worker registers with the sampler, so a
    // `--thread all` session samples them too (a `--thread tick` session ignores them).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("tokio-worker")
        .thread_stack_size(mc_nbt::DECODE_THREAD_STACK)
        .on_thread_start(|| beichen_profiler::register_current_thread("tokio-worker"))
        .enable_all()
        .build()
        .expect("tokio runtime");
    let listener_failed = rt.block_on(async move {
        let mut tasks = tokio::task::JoinSet::new();
        {
            let cfg = config.clone();
            let shared = shared.clone();
            tasks.spawn(async move { net::listen(cfg, shared).await });
        }
        if config.rcon.enabled {
            let rcfg = config.rcon.clone();
            let shared = shared.clone();
            tasks.spawn(async move { net::rcon::listen(rcfg, shared).await });
        }
        if config.bedrock.enabled {
            let bcfg = config.clone();
            let shared = shared.clone();
            tasks.spawn(async move { net::bedrock_listener::listen_bedrock(bcfg, shared).await });
        }
        // Vanilla's boot-completion line, once the game listener has bound: every Minecraft egg
        // waits for `)! For help, type ` before it marks the container running (plan item 4).
        {
            let shared = shared.clone();
            tasks.spawn(async move {
                let mut up = shared.listener_up();
                if !*up.borrow_and_update() {
                    let _ = up.changed().await;
                }
                boot::print();
                // Return temporary boot/worldgen/prewarm heap pages to the OS once startup completes (I5).
                beichen_server::trim_allocator();
                // The select below treats the first finished task as the end of the server,
                // so this one lives until shutdown like the listeners.
                shared.cancel.cancelled().await;
                Ok(())
            });
        }
        // Wait for Ctrl-C/SIGTERM, cancellation, or the first listener task to finish.
        let mut listener_failed = false;
        tokio::select! {
            _ = shutdown_signal() => {
                tracing::info!("stopping…");
                stopping.store(true, Ordering::Relaxed);
                shared.cancel.cancel();
            }
            _ = shared.cancel.cancelled() => {}
            r = tasks.join_next() => {
                match r {
                    Some(Err(e)) => {
                        tracing::error!("listener task panicked: {e}");
                        // A panicked listener is a fault, not a clean stop: exit non-zero so the
                        // supervisor restarts the server (tokio catches the panic, the hook does not abort).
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
        shared.cancel.cancel();
        if listener_failed {
            stopping.store(true, Ordering::Relaxed);
        }
        while tasks.join_next().await.is_some() {}
        listener_failed
    });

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
