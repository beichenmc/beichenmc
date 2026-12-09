//! `beichen-geyser` — Rust Minecraft Bedrock Edition -> Java Edition 26.3 bridge.
//!
//! Runnable both embedded inside `beichenmc-proxy` (`[geyser]` config block) and as a
//! standalone binary (`beichen-geyser --config geyser.toml`).

pub use beichen_bedrock::{auth, config, crypto, forms, mapping, nethernet, proto, raknet};

pub mod chunk;
pub mod session;
pub mod translator;

use std::net::SocketAddr;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use anyhow::Result;
use rand::RngCore;
use tokio::sync::{mpsc, watch};

use crate::auth::JwksCache;
use crate::config::{GeyserConfig, TransportMode};
use crate::nethernet::signaling::{spawn_nethernet_signaling, SignalingState};
use crate::raknet::server::spawn_udp_transport;
use crate::raknet::session::BedrockTransportConn;

/// Running instance of `beichen-geyser` (RakNet v11 UDP and/or NetherNet WebRTC + HTTP signaling).
pub struct RunningGeyser {
    pub raknet_addr: Option<SocketAddr>,
    pub udp_addr: SocketAddr,
    pub signaling_addr: Option<SocketAddr>,
    pub server_guid: u64,
    pub online_players: Arc<AtomicU32>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl RunningGeyser {
    /// Start the configured Bedrock transport listener(s) and session dispatcher.
    pub async fn start(cfg: GeyserConfig) -> Result<Self> {
        Self::start_with_jwks(cfg, Arc::new(JwksCache::default())).await
    }

    /// Start the configured Bedrock transport listener(s) with an explicit [`JwksCache`]
    /// (used for offline OIDC testing or shared proxy-wide JWKS caching).
    pub async fn start_with_jwks(cfg: GeyserConfig, jwks: Arc<JwksCache>) -> Result<Self> {
        let server_guid = cfg
            .server_guid
            .unwrap_or_else(|| rand::rng().next_u64() | 1);
        let cfg = Arc::new(cfg);
        let online_players = Arc::new(AtomicU32::new(0));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (conn_tx, mut conn_rx) = mpsc::unbounded_channel::<BedrockTransportConn>();
        let mut tasks = Vec::new();

        // 1. Unified UDP listener (RakNet v11, NetherNet WebRTC str0m, or both multiplexed!)
        let udp_bind = cfg.bind_addr()?;
        let (udp_addr, media_hub, udp_handle) = spawn_udp_transport(
            Arc::clone(&cfg),
            udp_bind,
            server_guid,
            Arc::clone(&online_players),
            conn_tx,
            shutdown_rx.clone(),
        )
        .await?;
        tasks.push(udp_handle);

        let raknet_addr = match cfg.transport {
            TransportMode::RakNet | TransportMode::Both => Some(udp_addr),
            TransportMode::NetherNet => None,
        };

        // 2. Optional NetherNet built-in HTTP signaling TCP listener backed by `media_hub`
        let signaling_addr = match cfg.transport {
            TransportMode::NetherNet | TransportMode::Both => {
                let mut sig_bind = cfg.signaling_bind_addr()?;
                if sig_bind.port() == 0 && cfg.signaling.http_bind.is_none() {
                    sig_bind.set_port(udp_addr.port());
                }
                let sig_state = Arc::new(SignalingState::new(
                    Arc::clone(&cfg),
                    server_guid,
                    udp_addr.port(),
                    Arc::clone(&online_players),
                    media_hub,
                ));
                let (addr, h) =
                    spawn_nethernet_signaling(sig_state, sig_bind, shutdown_rx.clone()).await?;
                tasks.push(h);
                Some(addr)
            }
            TransportMode::RakNet => None,
        };

        // 3. Session dispatcher loop
        let sess_cfg = Arc::clone(&cfg);
        let sess_online = Arc::clone(&online_players);
        let sess_jwks = Arc::clone(&jwks);
        let mut disp_shutdown = shutdown_rx.clone();
        let disp = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = disp_shutdown.changed() => {
                        if *disp_shutdown.borrow() {
                            break;
                        }
                    }
                    maybe = conn_rx.recv() => {
                        let Some(conn) = maybe else { break };
                        let c = Arc::clone(&sess_cfg);
                        let o = Arc::clone(&sess_online);
                        let j = Arc::clone(&sess_jwks);
                        tokio::spawn(async move {
                            if let Err(e) = session::run_bedrock_session_with_jwks(conn, c, o, j).await {
                                tracing::debug!(err = %e, "Bedrock session ended with error");
                            }
                        });
                    }
                }
            }
        });
        tasks.push(disp);

        Ok(Self {
            raknet_addr,
            udp_addr,
            signaling_addr,
            server_guid,
            online_players,
            shutdown_tx,
            tasks,
        })
    }

    /// Gracefully stop all Bedrock listeners and background tasks.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for t in self.tasks {
            let _ = t.await;
        }
    }
}
