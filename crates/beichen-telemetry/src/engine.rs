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
use crate::histogram::{AtomicHdrHistogram, HistogramSnapshot};
use crate::kernel::{KernelSampler, KernelSnapshot};
use crate::net::{ConnectionQualitySnapshot, ConnectionQualityTracker};
use crate::tick::{DEFAULT_TICK_BUDGET_NS, PluginCostSnapshot, PluginCostTracker, TickTelemetry, TickTelemetrySnapshot};
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Snapshot of zero-drop hot-restart counters and latency quantiles.
#[derive(Clone, Debug, Serialize)]
pub struct HotRestartTelemetrySnapshot {
    pub success_total: u64,
    pub aborted_total: u64,
    pub failed_total: u64,
    pub last_duration_ms: u64,
    pub last_adopted_players: u64,
    pub last_preserved_entities: u64,
    pub generation: u64,
    pub duration_ms: HistogramSnapshot,
}

/// Lock-free recorder for zero-drop hot-restart outcomes and freeze latency.
pub struct HotRestartTelemetry {
    success_total: AtomicU64,
    aborted_total: AtomicU64,
    failed_total: AtomicU64,
    last_duration_ms: AtomicU64,
    last_adopted_players: AtomicU64,
    last_preserved_entities: AtomicU64,
    generation: AtomicU64,
    duration_ms: AtomicHdrHistogram,
}

impl Default for HotRestartTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl HotRestartTelemetry {
    pub fn new() -> Self {
        Self {
            success_total: AtomicU64::new(0),
            aborted_total: AtomicU64::new(0),
            failed_total: AtomicU64::new(0),
            last_duration_ms: AtomicU64::new(0),
            last_adopted_players: AtomicU64::new(0),
            last_preserved_entities: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            duration_ms: AtomicHdrHistogram::new(),
        }
    }

    pub fn record_success(
        &self,
        generation: u64,
        elapsed_ms: u64,
        adopted_players: usize,
        preserved_entities: usize,
    ) {
        self.success_total.fetch_add(1, Ordering::Relaxed);
        self.last_duration_ms.store(elapsed_ms, Ordering::Relaxed);
        self.last_adopted_players
            .store(adopted_players as u64, Ordering::Relaxed);
        self.last_preserved_entities
            .store(preserved_entities as u64, Ordering::Relaxed);
        self.generation.store(generation, Ordering::Relaxed);
        self.duration_ms.record(elapsed_ms);
    }

    pub fn record_aborted(&self) {
        self.aborted_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_failed(&self) {
        self.failed_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> HotRestartTelemetrySnapshot {
        HotRestartTelemetrySnapshot {
            success_total: self.success_total.load(Ordering::Relaxed),
            aborted_total: self.aborted_total.load(Ordering::Relaxed),
            failed_total: self.failed_total.load(Ordering::Relaxed),
            last_duration_ms: self.last_duration_ms.load(Ordering::Relaxed),
            last_adopted_players: self.last_adopted_players.load(Ordering::Relaxed),
            last_preserved_entities: self.last_preserved_entities.load(Ordering::Relaxed),
            generation: self.generation.load(Ordering::Relaxed),
            duration_ms: self.duration_ms.snapshot(),
        }
    }
}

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
    pub hot_restart: HotRestartTelemetrySnapshot,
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
    hot_restart: HotRestartTelemetry,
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
            hot_restart: HotRestartTelemetry::new(),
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

    #[inline]
    pub fn hot_restart(&self) -> &HotRestartTelemetry {
        &self.hot_restart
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
            hot_restart: self.hot_restart.snapshot(),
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
