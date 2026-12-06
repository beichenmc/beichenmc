//! Standalone `beichen-geyser` binary entry point.

use std::path::PathBuf;

use anyhow::Result;
use beichen_geyser::config::GeyserConfig;
use beichen_geyser::RunningGeyser;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let cfg_path = args
        .windows(2)
        .find(|w| w[0] == "--config" || w[0] == "-c")
        .map(|w| PathBuf::from(&w[1]));

    let cfg = match cfg_path {
        Some(p) => GeyserConfig::load(&p)?,
        None => {
            let default_path = PathBuf::from("geyser.toml");
            if default_path.exists() {
                GeyserConfig::load(&default_path)?
            } else {
                GeyserConfig::default()
            }
        }
    };

    let running = RunningGeyser::start(cfg).await?;
    tracing::info!(
        raknet = ?running.raknet_addr,
        signaling = ?running.signaling_addr,
        guid = running.server_guid,
        "beichen-geyser ready; press Ctrl+C to stop"
    );

    tokio::signal::ctrl_c().await?;
    tracing::info!("shutting down beichen-geyser...");
    running.shutdown().await;
    Ok(())
}
