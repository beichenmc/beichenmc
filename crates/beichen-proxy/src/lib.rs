//! `beichen-proxy` (`beichenmc-proxy`): Standalone Velocity-compatible Rust Minecraft proxy
//! with built-in 1.20–26.4 bidirectional protocol translation (`beichen-via`),
//! 3-in-1 FastLogin/LimboAuth/AuthMe (`beichen-auth`), AdvancedBan (`beichen-bans`),
//! Skins, LuckPerms (MySQL + Redis), Anti-Bot firewall, BungeeCord messaging,
//! full Brigadier PlHide, interactive console, and Linux kernel `TCP_INFO` edge telemetry bridge.

pub mod antibot;
pub mod auth;
pub mod backend;
pub mod bungee_channel;
pub mod chat_signing;
pub mod commands;
pub mod config;
pub mod console;
pub mod crypto;
pub mod forwarding;
pub mod framing;
pub mod haproxy;
pub mod limbo;
pub mod metrics;
pub mod permissions;
pub mod plhide;
pub mod session;
pub mod skins;
pub mod state;
pub mod status;
pub mod telemetry_bridge;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::watch;

use crate::config::ProxyConfig;
use crate::state::ProxyState;

/// Apply optional Linux `SO_BUSY_POLL` to a listening or accepted TCP socket.
#[cfg(target_os = "linux")]
fn apply_linux_busy_poll(fd: std::os::fd::RawFd, busy_poll_us: u32) {
    if busy_poll_us == 0 {
        return;
    }
    let val: libc::c_int = busy_poll_us.min(i32::MAX as u32) as libc::c_int;
    // SAFETY: valid socket fd and properly sized `c_int` option value.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_BUSY_POLL,
            (&val as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        tracing::debug!(
            err = %std::io::Error::last_os_error(),
            busy_poll_us,
            "SO_BUSY_POLL could not be enabled; continuing"
        );
    }
}

/// Bind the proxy listening socket with optional `SO_REUSEPORT`, Linux `TCP_FASTOPEN`,
/// and optional Linux `SO_BUSY_POLL`.
fn bind_proxy_listener(
    addr: SocketAddr,
    enable_reuse_port: bool,
    tcp_fast_open: bool,
    linux_busy_poll_us: u32,
) -> Result<TcpListener> {
    let sock = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    sock.set_reuseaddr(true)?;

    #[cfg(unix)]
    if enable_reuse_port {
        if let Err(e) = sock.set_reuseport(true) {
            tracing::warn!(err = %e, "SO_REUSEPORT could not be enabled; continuing");
        } else {
            tracing::info!(bind = %addr, "enabled SO_REUSEPORT on proxy listener");
        }
    }
    #[cfg(not(unix))]
    let _ = enable_reuse_port;

    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if tcp_fast_open {
            let qlen: libc::c_int = 256;
            // SAFETY: valid listening socket fd and properly sized `c_int` option value.
            let rc = unsafe {
                libc::setsockopt(
                    sock.as_raw_fd(),
                    libc::IPPROTO_TCP,
                    libc::TCP_FASTOPEN,
                    (&qlen as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            if rc == 0 {
                tracing::info!(bind = %addr, qlen, "enabled TCP_FASTOPEN on proxy listener");
            } else {
                tracing::warn!(
                    err = %std::io::Error::last_os_error(),
                    "TCP_FASTOPEN could not be enabled; continuing"
                );
            }
        }
        apply_linux_busy_poll(sock.as_raw_fd(), linux_busy_poll_us);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (tcp_fast_open, linux_busy_poll_us);

    sock.bind(addr)?;
    Ok(sock.listen(1024)?)
}

/// Running instance of `beichenmc-proxy` (usable both from CLI and integration tests).
pub struct RunningProxy {
    pub local_addr: SocketAddr,
    pub state: Arc<ProxyState>,
    pub geyser: Option<beichen_geyser::RunningGeyser>,
    shutdown_tx: watch::Sender<bool>,
    join_handles: Vec<tokio::task::JoinHandle<()>>,
}

impl RunningProxy {
    /// Bind and start the proxy asynchronously.
    pub async fn start(cfg: ProxyConfig, config_path: Option<PathBuf>) -> Result<Self> {
        // Fail closed even for programmatically built configs (the file loader
        // already validates): a gate proxy must never start with downgraded
        // forwarding, a non-loopback backend, or limbo reconnects switched off.
        if cfg.limbo.standalone_gate {
            cfg.validate_security()?;
            tracing::info!(
                backend = %cfg.limbo.standalone_gate_backend,
                "standalone edge gate enabled: public listener fronts the loopback backend; \
                 Restart-Limbo holds players across backend crash/restart"
            );
        }
        let boot_started = std::time::Instant::now();
        let bind_addr = cfg.bind_addr()?;
        let reuse_port = cfg.advanced.enable_reuse_port;
        let tcp_fast_open = cfg.advanced.tcp_fast_open;
        let linux_busy_poll_us = cfg.advanced.linux_busy_poll_us;
        let metrics_bind = cfg.telemetry.metrics_bind.clone();
        let mut geyser_cfg = cfg.geyser.clone();
        let lp_poll_secs = cfg.luckperms.poll_interval_secs.max(5);
        let lp_has_db = cfg.luckperms.database.starts_with("mysql://")
            || cfg.luckperms.database.starts_with("mariadb://")
            || cfg.luckperms.database.starts_with("sqlite:");
        let lp_has_redis = cfg.luckperms.redis_url.is_some();
        let bans_has_redis = cfg.bans.enabled && cfg.bans.redis_url.is_some();

        let state = ProxyState::new(cfg, config_path)?;

        // 1. Initialize beichen-auth (fail-closed retry loop if MySQL starts later)
        if state.auth.mode() != crate::config::AuthMode::Disabled {
            match state.auth.initialize().await {
                Ok(schema) => {
                    tracing::info!(schema = ?schema, "beichen-auth initialized and login gate open");
                }
                Err(e) => {
                    tracing::error!(
                        err = %e,
                        "beichen-auth initial DB connection failed (login gate stays fail-closed while retrying)"
                    );
                    let st_retry = state.clone();
                    tokio::spawn(async move {
                        let mut backoff = Duration::from_secs(2);
                        while !st_retry.auth.is_ready() {
                            tokio::time::sleep(backoff).await;
                            if st_retry.auth.initialize().await.is_ok() {
                                break;
                            }
                            backoff = (backoff * 2).min(Duration::from_secs(30));
                        }
                    });
                }
            }
        }

        // 2. Initialize beichen-bans (AdvancedBan 1:1, fail-closed via lockdown_on_error while retrying)
        if state.bans.enabled() {
            match state.bans.initialize().await {
                Ok(()) => {
                    tracing::info!("beichen-bans initialized and moderation gate ready");
                }
                Err(e) => {
                    tracing::error!(
                        err = %e,
                        "beichen-bans initial DB connection failed (retrying in background)"
                    );
                    let st_retry = state.clone();
                    tokio::spawn(async move {
                        let mut backoff = Duration::from_secs(2);
                        while !st_retry.bans.is_ready() {
                            tokio::time::sleep(backoff).await;
                            if st_retry.bans.initialize().await.is_ok() {
                                tracing::info!("beichen-bans reconnected to DB");
                                break;
                            }
                            backoff = (backoff * 2).min(Duration::from_secs(30));
                        }
                    });
                }
            }
        }

        // 3. Initial LuckPerms DB sync
        if lp_has_db
            && let Err(e) = state.perms.sync_from_db().await
        {
            tracing::warn!(err = %e, "initial LuckPerms DB sync failed (will retry)");
        }

        let primary_listener =
            bind_proxy_listener(bind_addr, reuse_port, tcp_fast_open, linux_busy_poll_us)?;
        let local_addr = primary_listener.local_addr()?;
        #[allow(unused_mut)]
        let mut listeners = vec![primary_listener];
        #[cfg(target_os = "linux")]
        if reuse_port && local_addr.port() != 0 {
            let acceptor_shards = std::thread::available_parallelism()
                .map(|n| n.get().clamp(1, 8))
                .unwrap_or(1);
            for _ in 1..acceptor_shards {
                match bind_proxy_listener(local_addr, true, tcp_fast_open, linux_busy_poll_us) {
                    Ok(l) => listeners.push(l),
                    Err(e) => {
                        tracing::warn!(err = %e, "extra SO_REUSEPORT listener bind failed; continuing");
                        break;
                    }
                }
            }
        }
        let boot_secs = boot_started.elapsed().as_secs_f64();
        let via_range = {
            let cfg = state.config.read();
            status::format_via_range(
                beichen_via::ViaMappings::has_multi_version(),
                cfg.via.enabled,
                cfg.via.min_protocol,
                cfg.via.max_protocol,
            )
        };
        // Matches BOTH Pterodactyl BungeeCord/Velocity eggs (`Listening on /...`) AND Vanilla eggs (`Done (...s)!`)
        tracing::info!(
            bind = %local_addr,
            acceptors = listeners.len(),
            via_range = %via_range,
            favicon = state.favicon.read().is_some(),
            "Listening on /{local_addr} — Done ({boot_secs:.3}s)! beichenmc-proxy listening"
        );

        if let Some(mbind) = metrics_bind {
            tokio::spawn(metrics::serve_metrics(mbind, state.clone()));
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        if lp_has_db {
            let st_lp = state.clone();
            let mut sd_lp = shutdown_rx.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(lp_poll_secs));
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = sd_lp.changed() => break,
                        _ = tick.tick() => {
                            if let Err(e) = st_lp.perms.poll_messenger().await {
                                tracing::debug!(err = %e, "LuckPerms messenger poll failed");
                            }
                        }
                    }
                }
            });
        }

        if lp_has_redis {
            let st_redis = state.clone();
            let sd_redis = shutdown_rx.clone();
            tokio::spawn(async move {
                st_redis.perms.run_redis_subscriber(sd_redis).await;
            });
        }

        if bans_has_redis {
            let st_bans = state.clone();
            let st_cb = state.clone();
            let sd_bans = shutdown_rx.clone();
            tokio::spawn(async move {
                st_bans
                    .bans
                    .run_redis_subscriber(sd_bans, move |ev| {
                        if let Some(ref line) = ev.broadcast_line {
                            st_cb.broadcast_chat(line);
                        }
                        if let Some(ref kick_msg) = ev.kick_message {
                            if let Some(ref ip_pat) = ev.target_ip {
                                for p in st_cb.all_players() {
                                    if !st_cb.bans.is_exempt_name(&p.username)
                                        && beichen_bans::ip_matches_cidr_or_exact(p.peer.ip(), ip_pat)
                                    {
                                        let _ = p
                                            .control_tx
                                            .send(crate::state::PlayerControl::Kick(kick_msg.clone()));
                                    }
                                }
                            } else if let Some(p) = st_cb.find_player(&ev.target_name) {
                                let _ = p
                                    .control_tx
                                    .send(crate::state::PlayerControl::Kick(kick_msg.clone()));
                            }
                        }
                    })
                    .await;
            });
        }

        let mut join_handles = Vec::with_capacity(listeners.len());
        for listener in listeners {
            let st_accept = state.clone();
            let mut sd_accept = shutdown_rx.clone();
            join_handles.push(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = sd_accept.changed() => {
                            tracing::info!("beichenmc-proxy shutting down accept loop");
                            break;
                        }
                        accepted = listener.accept() => {
                            match accepted {
                                Ok((stream, peer)) => {
                                    #[cfg(target_os = "linux")]
                                    {
                                        use std::os::fd::AsRawFd;
                                        apply_linux_busy_poll(stream.as_raw_fd(), linux_busy_poll_us);
                                    }
                                    let st = st_accept.clone();
                                    tokio::spawn(session::handle_client(st, stream, peer));
                                }
                                Err(e) => {
                                    tracing::warn!(err = %e, "accept error");
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                            }
                        }
                    }
                }
            }));
        }
        drop(shutdown_rx);

        let geyser = if geyser_cfg.enabled {
            if geyser_cfg.java_backend.trim().is_empty() {
                geyser_cfg.java_backend = format!("127.0.0.1:{}", local_addr.port());
            }
            Some(beichen_geyser::RunningGeyser::start(geyser_cfg).await?)
        } else {
            None
        };

        Ok(Self {
            local_addr,
            state,
            geyser,
            shutdown_tx,
            join_handles,
        })
    }

    pub async fn shutdown(self) {
        if let Some(g) = self.geyser {
            g.shutdown().await;
        }
        let _ = self.shutdown_tx.send(true);
        for h in self.join_handles {
            let _ = h.await;
        }
    }
}
