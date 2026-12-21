//! Standalone `beichenmc-proxy` binary entrypoint.

use std::path::PathBuf;

use anyhow::{Context, Result};
use beichen_auth::{migrate_database, AuthConfig, AuthMode, AuthSchema};
use beichen_proxy::config::ProxyConfig;
use beichen_proxy::console::spawn_console;
use beichen_proxy::RunningProxy;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[cfg(all(target_os = "linux", feature = "mimalloc"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(all(target_os = "linux", feature = "mimalloc"))]
fn init_mimalloc_defaults() {
    use libmimalloc_sys::{
        _mi_option_last, mi_option_large_os_pages, mi_option_set_default, mi_option_t,
    };
    const MI_OPTION_ARENA_EAGER_COMMIT: mi_option_t = 4;
    const MI_OPTION_PURGE_DECOMMITS: mi_option_t = 5;
    const MI_OPTION_PURGE_DELAY: mi_option_t = 15;
    const MI_OPTION_ALLOW_THP: mi_option_t = if _mi_option_last == 47 { 43 } else { 37 };

    let disable_thp = std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/defrag")
        .map(|s| s.split_whitespace().any(|tok| tok == "[always]" || tok == "[madvise]"))
        .unwrap_or(false);

    // SAFETY: called once at process entry before Tokio spawns worker threads.
    unsafe {
        mi_option_set_default(MI_OPTION_PURGE_DELAY, 2000);
        mi_option_set_default(MI_OPTION_PURGE_DECOMMITS, 1);
        mi_option_set_default(MI_OPTION_ARENA_EAGER_COMMIT, 0);
        mi_option_set_default(mi_option_large_os_pages, 0);
        if disable_thp {
            mi_option_set_default(MI_OPTION_ALLOW_THP, 0);
        }
    }
}

fn parse_schema_arg(s: &str) -> Result<AuthSchema> {
    match s.to_ascii_lowercase().as_str() {
        "auto" => Ok(AuthSchema::Auto),
        "authme_fastlogin" | "authme-fastlogin" => Ok(AuthSchema::AuthmeFastlogin),
        "authme" => Ok(AuthSchema::Authme),
        "limboauth" | "veloauth" => Ok(AuthSchema::Limboauth),
        "fastlogin" => Ok(AuthSchema::Fastlogin),
        "nlogin" => Ok(AuthSchema::Nlogin),
        other => anyhow::bail!(
            "unknown schema `{other}` (expected auto|authme_fastlogin|authme|limboauth|fastlogin|nlogin)"
        ),
    }
}

fn main() -> Result<()> {
    #[cfg(all(target_os = "linux", feature = "mimalloc"))]
    init_mimalloc_defaults();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async_main())
}

async fn async_main() -> Result<()> {
    beichen_online_auth::install_default_crypto_provider();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let mut config_path = PathBuf::from("proxy.toml");
    let mut check_only = false;
    let mut extract_only = false;
    let mut data_dir: Option<PathBuf> = None;
    let mut accept_eula = matches!(
        std::env::var("BEICHEN_ACCEPT_EULA").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    );

    // Optional `--migrate-auth` subcommand
    if args.get(1).map(String::as_str) == Some("--migrate-auth") {
        let mut from_db: Option<String> = None;
        let mut to_db: Option<String> = None;
        let mut from_schema = AuthSchema::Auto;
        let mut to_schema = AuthSchema::Limboauth;
        let mut dry_run = false;

        let mut j = 2;
        while j < args.len() {
            match args[j].as_str() {
                "--from" => {
                    j += 1;
                    from_db = Some(args.get(j).context("--from requires a DB URL")?.clone());
                }
                "--to" => {
                    j += 1;
                    to_db = Some(args.get(j).context("--to requires a DB URL")?.clone());
                }
                "--from-schema" => {
                    j += 1;
                    from_schema = parse_schema_arg(
                        args.get(j).context("--from-schema requires a schema name")?,
                    )?;
                }
                "--to-schema" => {
                    j += 1;
                    to_schema = parse_schema_arg(
                        args.get(j).context("--to-schema requires a schema name")?,
                    )?;
                }
                "--dry-run" => {
                    dry_run = true;
                }
                other => anyhow::bail!("unknown --migrate-auth flag: {other}"),
            }
            j += 1;
        }

        let src_cfg = AuthConfig {
            mode: AuthMode::Hybrid,
            database: from_db.context("--migrate-auth requires --from <db_url>")?,
            schema: from_schema,
            auto_create_tables: Some(false),
            ..Default::default()
        };
        let dst_cfg = AuthConfig {
            mode: AuthMode::Hybrid,
            database: to_db.context("--migrate-auth requires --to <db_url>")?,
            schema: to_schema,
            auto_create_tables: Some(true),
            ..Default::default()
        };
        let rep = migrate_database(&src_cfg, &dst_cfg, dry_run).await?;
        println!(
            "Migration {}: source={} migrated_premium={} migrated_cracked={} skipped_existing={} skipped_empty={}",
            if rep.dry_run { "DRY-RUN" } else { "COMPLETE" },
            rep.source_total,
            rep.migrated_premium,
            rep.migrated_cracked,
            rep.skipped_existing,
            rep.skipped_empty_cracked,
        );
        return Ok(());
    }

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                i += 1;
                config_path = PathBuf::from(
                    args.get(i)
                        .context("--config requires a file path")?,
                );
            }
            "--generate-config" => {
                i += 1;
                let out = PathBuf::from(
                    args.get(i)
                        .context("--generate-config requires a file path")?,
                );
                let mut sample = ProxyConfig::default();
                sample
                    .servers
                    .backends
                    .insert("lobby".into(), "127.0.0.1:25600".into());
                sample
                    .servers
                    .backends
                    .insert("survival".into(), "127.0.0.1:25630".into());
                sample.servers.try_order = vec!["lobby".into(), "survival".into()];
                let toml_str = toml::to_string_pretty(&sample)?;
                std::fs::write(&out, toml_str)?;
                println!("Wrote default proxy config to {}", out.display());
                return Ok(());
            }
            "--generate-gate-config" => {
                i += 1;
                let out = PathBuf::from(
                    args.get(i)
                        .context("--generate-gate-config requires a file path")?,
                );
                let env_or = |key: &str, fallback: &str| {
                    std::env::var(key)
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| fallback.to_owned())
                };
                let bind = env_or("BEICHEN_GATE_BIND", "0.0.0.0:25565");
                let backend_name = env_or("BEICHEN_GATE_BACKEND_NAME", "standalone");
                let backend_addr = env_or("BEICHEN_GATE_BACKEND_ADDR", "127.0.0.1:25566");
                beichen_proxy::config::loopback_socket_addrs(&backend_addr, "gate backend")?;
                let online_mode = match env_or("BEICHEN_GATE_ONLINE_MODE", "true")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "true" | "1" | "yes" => true,
                    "false" | "0" | "no" => false,
                    other => {
                        anyhow::bail!("BEICHEN_GATE_ONLINE_MODE `{other}` (expected true|false)")
                    }
                };
                let mut sample = ProxyConfig::default();
                sample.bind = bind;
                let _ = sample.bind_addr()?;
                sample.online_mode = online_mode;
                sample.player_info_forwarding_mode =
                    beichen_proxy::config::ForwardingMode::Modern;
                // The secret itself is never written into the config (file reference only).
                sample.forwarding_secret = None;
                sample.forwarding_secret_file = Some(PathBuf::from(env_or(
                    "BEICHEN_GATE_SECRET_FILE",
                    "forwarding.secret",
                )));
                sample.servers.backends.insert(backend_name.clone(), backend_addr);
                sample.servers.try_order = vec![backend_name.clone()];
                // Obey top-level online-mode exactly like a standalone server would:
                // online-mode=true -> Mojang auth at the proxy (Disabled passes
                // through to it); online-mode=false -> Hybrid password auth, so a
                // generated gate config never forwards unauthenticated identities.
                sample.auth.mode = if online_mode {
                    AuthMode::Disabled
                } else {
                    AuthMode::Hybrid
                };
                sample.geyser.enabled = false;
                sample.limbo.enabled = true;
                sample.limbo.reconnect_on_backend_drop = true;
                sample.limbo.reconnect_on_initial_offline = true;
                sample.limbo.standalone_gate = true;
                sample.limbo.standalone_gate_backend = backend_name.clone();
                sample.limbo.restart_servers = vec![backend_name];
                let toml_str = toml::to_string_pretty(&sample)?;
                if let Some(parent) = out.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&out, toml_str)?;
                println!("Wrote standalone edge-gate proxy config to {}", out.display());
                println!("Next: create the forwarding secret file (never commit or log it):");
                println!(
                    "  openssl rand -hex 24 | tr -d '\\n' > forwarding.secret && chmod 600 forwarding.secret"
                );
                println!(
                    "and point the backend server.toml at the same file: loopback bind + gate backend port, \
                     online-mode = false, forwarding = {{ velocity_secret_file = \"<same secret path>\", \
                     trusted_proxies = [\"127.0.0.1\"] }} (see docs/hot-restart.md section 6)."
                );
                return Ok(());
            }
            "--check-config" => {
                check_only = true;
            }
            "--accept-eula" => {
                accept_eula = true;
            }
            "--extract" => {
                extract_only = true;
            }
            "nogui" | "--nogui" | "-nogui" => {}
            "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(
                    args.get(i)
                        .context("--data-dir requires a directory path")?,
                ));
            }
            "--help" | "-h" => {
                println!(
                    "beichenmc-proxy — Rust Velocity-compatible proxy with Java 1.20–26.4 translation, native Bedrock (beichen-geyser), beichen-auth & beichen-bans\n\
                     \n\
                     USAGE:\n\
                       beichenmc-proxy [--config <proxy.toml|velocity.toml>] [--data-dir <dir>] [--accept-eula] [--check-config]\n\
                       beichenmc-proxy --extract [--data-dir <dir>] --accept-eula\n\
                       beichenmc-proxy --generate-config <out.toml>\n\
                       beichenmc-proxy --generate-gate-config <proxy.toml>   (standalone edge gate; honors BEICHEN_GATE_* env)\n\
                       beichenmc-proxy --migrate-auth --from <url> --to <url> [--from-schema auto|authme_fastlogin|limboauth|nlogin] [--to-schema limboauth|authme_fastlogin] [--dry-run]"
                );
                return Ok(());
            }
            other => {
                if let Some(val) = other.strip_prefix("--data-dir=") {
                    data_dir = Some(PathBuf::from(val));
                } else {
                    anyhow::bail!("unknown argument: {other} (try --help)");
                }
            }
        }
        i += 1;
    }

    let cfg_dir = config_path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    if extract_only {
        check_or_init_eula(&cfg_dir, accept_eula)?;
        let out_dir = data_dir
            .or_else(|| {
                std::env::var("BEICHEN_DATA_DIR")
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| cfg_dir.join("vanilla-data"));
        let opts = beichen_vanilla_extract::ExtractOptions {
            out_dir,
            accept_eula: true,
            ..Default::default()
        };
        beichen_vanilla_extract::extract_to_runtime_dir(&opts)
            .map_err(|e| anyhow::anyhow!("vanilla asset extraction failed: {e}"))?;
        return Ok(());
    }

    let cfg = if config_path.exists() {
        ProxyConfig::load(&config_path)?
    } else if PathBuf::from("velocity.toml").exists() {
        config_path = PathBuf::from("velocity.toml");
        ProxyConfig::load(&config_path)?
    } else {
        anyhow::bail!(
            "config file {} not found (generate one with --generate-config proxy.toml)",
            config_path.display()
        );
    };

    if check_only {
        println!(
            "Config OK: bind={} backends={} forwarding={:?} via={}-{} geyser={} auth={:?}/{:?} bans={} gate={}",
            cfg.bind,
            cfg.servers.backends.len(),
            cfg.player_info_forwarding_mode,
            cfg.via.min_protocol,
            cfg.via.max_protocol,
            cfg.geyser.enabled,
            cfg.auth.mode,
            cfg.auth.schema,
            cfg.bans.enabled,
            if cfg.limbo.standalone_gate {
                cfg.limbo.standalone_gate_backend.as_str()
            } else {
                "-"
            },
        );
        return Ok(());
    }

    check_or_init_eula(&cfg_dir, accept_eula)?;

    let data_init = if let Some(dir) = data_dir.as_deref() {
        mc_data::init(dir)
    } else {
        mc_data::init_from_env()
    };
    data_init.map_err(|err| {
        anyhow::anyhow!(
            "Failed to load runtime Minecraft assets: {err}\n\
             Run `beichenmc-proxy --extract --accept-eula` (or `cargo run -p beichen-vanilla-extract -- extract --accept-eula`) \
             or set `BEICHEN_DATA_DIR` / `--data-dir <dir>`."
        )
    })?;
    if let Err(err) = beichen_via::ViaMappings::try_global() {
        tracing::warn!(
            "Optional multi-version `beichen-via` tables (`via/mappings.bin.zlib`) not found ({err}); \
             running in native MC 26.4.1 (protocol 779) passthrough + Bedrock mode. \
             To enable Java 1.20–26.4 cross-version translation, generate local mappings under the \
             Minecraft EULA via: python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib"
        );
        beichen_via::ViaMappings::init_native_26_3_fallback();
    }

    let proxy = RunningProxy::start(cfg, Some(config_path)).await?;
    let (stop_tx, mut stop_rx) = watch::channel(false);

    // Interactive stdin console (Pterodactyl / terminal operator commands)
    spawn_console(proxy.state.clone(), stop_tx.clone(), stop_rx.clone());
    spawn_proxy_update_checker(stop_rx.clone());

    // Unix SIGHUP hot-reload handler (`kill -HUP <pid>`)
    #[cfg(unix)]
    {
        let st_hup = proxy.state.clone();
        let mut sd_hup = stop_rx.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            let Ok(mut hup) = signal(SignalKind::hangup()) else {
                return;
            };
            loop {
                tokio::select! {
                    _ = sd_hup.changed() => {
                        if *sd_hup.borrow() {
                            break;
                        }
                    }
                    Some(()) = hup.recv() => {
                        match st_hup.reload_config() {
                            Ok(()) => {
                                let _ = st_hup.perms.sync_from_db().await;
                                tracing::info!("reloaded proxy config, server-icon.png, and permissions via SIGHUP");
                            }
                            Err(e) => {
                                tracing::error!(err = %e, "SIGHUP config reload failed");
                            }
                        }
                    }
                }
            }
        });
    }

    // Wait for Ctrl+C, SIGTERM, or console `stop`
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("received Ctrl+C, shutting down beichenmc-proxy...");
            }
            _ = sigterm.recv() => {
                tracing::info!("received SIGTERM, shutting down beichenmc-proxy...");
            }
            _ = stop_rx.changed() => {
                tracing::info!("received console stop, shutting down beichenmc-proxy...");
            }
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("received Ctrl+C, shutting down beichenmc-proxy...");
            }
            _ = stop_rx.changed() => {
                tracing::info!("received console stop, shutting down beichenmc-proxy...");
            }
        }
    }

    let _ = stop_tx.send(true);
    proxy.shutdown().await;
    Ok(())
}

/// Non-blocking update check for `beichenmc-proxy` and its embedded modules
/// (`beichen-via`, `beichen-geyser`, `beichen-auth`, `beichen-bans`).
fn spawn_proxy_update_checker(mut stop_rx: watch::Receiver<bool>) {
    if matches!(
        std::env::var("BEICHEN_DISABLE_UPDATE_CHECK").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    ) {
        return;
    }
    let url = std::env::var("BEICHEN_UPDATE_CHECK_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://beichen.uhce.top/versions.json".to_string());

    #[derive(serde::Deserialize)]
    struct RemoteVer {
        version: String,
        #[serde(default)]
        url: String,
    }
    #[derive(serde::Deserialize)]
    struct Manifest {
        #[serde(default)]
        modules: std::collections::HashMap<String, RemoteVer>,
    }
    fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
        let core = raw.trim().trim_start_matches(['v', 'V']).split(['-', '+']).next()?;
        let mut parts = core.split('.');
        Some((
            parts.next()?.parse().ok()?,
            parts.next().and_then(|s| s.parse().ok()).unwrap_or(0),
            parts.next().and_then(|s| s.parse().ok()).unwrap_or(0),
        ))
    }

    tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .user_agent("BeichenProxy-UpdateCheck")
            .build()
        else {
            return;
        };
        let current = env!("CARGO_PKG_VERSION");
        let modules = [
            "beichen-proxy",
            "beichen-via",
            "beichen-geyser",
            "beichen-auth",
            "beichen-bans",
        ];
        loop {
            if let Ok(resp) = client.get(&url).send().await
                && resp.status().is_success()
                && let Ok(manifest) = resp.json::<Manifest>().await
            {
                for name in modules {
                    if let Some(remote) = manifest.modules.get(name)
                        && let (Some(cur), Some(lat)) =
                            (parse_semver(current), parse_semver(&remote.version))
                        && lat > cur
                    {
                        tracing::info!(
                            "[{name}] There is a newer version available: {} (current: {current}) — {}",
                            remote.version,
                            remote.url
                        );
                    }
                }
            }
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(21_600)) => {}
            }
        }
    });
}

const MOJANG_EULA_URL: &str = "https://aka.ms/MinecraftEULA";
const DEFAULT_EULA_TXT: &str = "\
# By changing the setting below to TRUE you are indicating your agreement to the Minecraft EULA (https://aka.ms/MinecraftEULA).
# BeichenMC is an independent, unofficial Minecraft proxy implementation and is not affiliated with Mojang AB or Microsoft.
eula=false
";

/// Require Minecraft EULA acceptance before extracting assets or booting the proxy.
fn check_or_init_eula(cfg_dir: &std::path::Path, accepted_override: bool) -> Result<()> {
    if beichen_vanilla_extract::is_eula_accepted(cfg_dir, accepted_override) {
        return Ok(());
    }
    let eula_path = cfg_dir.join("eula.txt");
    if eula_path.is_file() {
        anyhow::bail!(
            "You need to agree to the Minecraft EULA ({MOJANG_EULA_URL}) in order to run beichenmc-proxy.\n\
             Edit {} and set `eula=true` (or pass `--accept-eula` / `BEICHEN_ACCEPT_EULA=1`).",
            eula_path.display()
        );
    }
    if let Some(parent) = eula_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&eula_path, DEFAULT_EULA_TXT);
    anyhow::bail!(
        "Created {}. You need to agree to the Minecraft EULA ({MOJANG_EULA_URL}) in order to run beichenmc-proxy.\n\
         Set `eula=true` in {} (or pass `--accept-eula` / `BEICHEN_ACCEPT_EULA=1`) and restart.",
        eula_path.display(),
        eula_path.display()
    );
}
