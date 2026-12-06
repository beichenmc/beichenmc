//! Unified [`TelemetryEngine`] combining tick-phase HDR histograms, WASM plugin cost
//! attribution, Linux kernel `TCP_INFO` connection quality, and `/proc` + `getrusage` noisy-neighbor
//! diagnostics.
//!
//! # Example Integration
//!
//! ```ignore
//! // 1. At startup (`beichen-server` or `beichen-proxy`):
//! let telemetry = Arc::new(TelemetryEngine::new("node-01", "survival"));
//! let _http = MetricsHttpServer::bind_loopback(9100, telemetry.clone())?;
//!
//! // 2. Register plugin or module scopes:
//! let mod_id = telemetry.plugins().register("example-plugin");
//!
//! // 3. Inside the tick loop (`crates/server/src/tick.rs`):
//! telemetry.ticks().record_tick_phases(&phases_ns, active_ns);
//! telemetry.plugins().record(mod_id, plugin_cpu_ns, fuel_consumed);
//!
//! // 4. On packet receive / KeepAlive (`crates/beichen-net` or `crates/beichen-proxy`):
//! telemetry.network().record_packet_phase_offset(Some(player_uuid), offset_ns);
//! telemetry.network().sample_fd(player_uuid, &player_name, raw_fd);
//!
//! // 5. Periodically (e.g. every 5 seconds off-tick) or on scrape:
//! let snapshot = telemetry.snapshot(true);
//! ```

use crate::export::render_prometheus;
use crate::kernel::{KernelSampler, KernelSnapshot};
use crate::net::{ConnectionQualitySnapshot, ConnectionQualityTracker};
use crate::tick::{DEFAULT_TICK_BUDGET_NS, PluginCostSnapshot, PluginCostTracker, TickTelemetry, TickTelemetrySnapshot};
use serde::Serialize;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize)]
pub struct TelemetrySnapshot {
    pub server_id: String,
    pub gamemode: String,
    pub start_epoch_ms: u64,
    pub captured_epoch_ms: u64,
    pub tick: TickTelemetrySnapshot,
    pub plugins: Vec<PluginCostSnapshot>,
    pub network: ConnectionQualitySnapshot,
    pub kernel: KernelSnapshot,
}

/// Central telemetry coordinator safe for lock-free recording on the tick & network threads.
pub struct TelemetryEngine {
    server_id: String,
    gamemode: String,
    start_epoch_ms: u64,
    ticks: TickTelemetry,
    plugins: PluginCostTracker,
    network: ConnectionQualityTracker,
    kernel: KernelSampler,
}

impl TelemetryEngine {
    pub fn new(server_id: impl Into<String>, gamemode: impl Into<String>) -> Self {
        Self::with_budget(server_id, gamemode, DEFAULT_TICK_BUDGET_NS)
    }

    pub fn with_budget(server_id: impl Into<String>, gamemode: impl Into<String>, tick_budget_ns: u64) -> Self {
        Self {
            server_id: server_id.into(),
            gamemode: gamemode.into(),
            start_epoch_ms: epoch_ms(),
            ticks: TickTelemetry::new(tick_budget_ns),
            plugins: PluginCostTracker::new(),
            network: ConnectionQualityTracker::new(),
            kernel: KernelSampler::new(),
        }
    }

    #[inline]
    pub fn ticks(&self) -> &TickTelemetry {
        &self.ticks
    }

    #[inline]
    pub fn plugins(&self) -> &PluginCostTracker {
        &self.plugins
    }

    #[inline]
    pub fn network(&self) -> &ConnectionQualityTracker {
        &self.network
    }

    #[inline]
    pub fn kernel(&self) -> &KernelSampler {
        &self.kernel
    }

    /// Capture a unified snapshot (samples fresh kernel stats and sorts plugins by CPU cost).
    pub fn snapshot(&self, include_players: bool) -> TelemetrySnapshot {
        let mut plugins = self.plugins.snapshot_all(false);
        plugins.sort_by_key(|a| std::cmp::Reverse(a.total_cpu_ns));
        TelemetrySnapshot {
            server_id: self.server_id.clone(),
            gamemode: self.gamemode.clone(),
            start_epoch_ms: self.start_epoch_ms,
            captured_epoch_ms: epoch_ms(),
            tick: self.ticks.snapshot(),
            plugins,
            network: self.network.snapshot(include_players),
            kernel: self.kernel.sample(),
        }
    }

    /// Render the current telemetry snapshot as JSON.
    pub fn snapshot_json(&self, include_players: bool) -> String {
        let snap = self.snapshot(include_players);
        serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".to_string())
    }

    /// Render the current telemetry snapshot in Prometheus text exposition format (`0.0.4`).
    pub fn render_prometheus(&self) -> String {
        let snap = self.snapshot(false);
        render_prometheus(&snap)
    }
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
