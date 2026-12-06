//! Per-tick phase HDR latency histograms and per-WASM-plugin CPU/fuel attribution.

use crate::histogram::{AtomicHdrHistogram, HistogramSnapshot};
use serde::Serialize;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Fixed fast-path capacity for lock-free plugin slots (overflow falls back to a dynamic list).
const MAX_INLINE_PLUGINS: usize = 64;
/// Default tick budget (20 TPS = 50 ms).
pub const DEFAULT_TICK_BUDGET_NS: u64 = 50_000_000;

/// Ordered phases of a single server tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TickPhase {
    PlayerTick = 0,
    Entities = 1,
    World = 2,
    Events = 3,
    Plugins = 4,
    ChunkSend = 5,
    NetFlush = 6,
    IdlePark = 7,
}

impl TickPhase {
    pub const COUNT: usize = 8;

    pub const ALL: [TickPhase; Self::COUNT] = [
        Self::PlayerTick,
        Self::Entities,
        Self::World,
        Self::Events,
        Self::Plugins,
        Self::ChunkSend,
        Self::NetFlush,
        Self::IdlePark,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlayerTick => "player_tick",
            Self::Entities => "entities",
            Self::World => "world",
            Self::Events => "events",
            Self::Plugins => "plugins",
            Self::ChunkSend => "chunk_send",
            Self::NetFlush => "net_flush",
            Self::IdlePark => "idle_park",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PhaseSnapshot {
    pub phase: &'static str,
    pub last_ns: u64,
    pub histogram_ns: HistogramSnapshot,
}

#[derive(Clone, Debug, Serialize)]
pub struct TickTelemetrySnapshot {
    pub tick_count: u64,
    pub over_budget_ticks: u64,
    pub budget_ns: u64,
    pub last_tick_ns: u64,
    pub estimated_tps: f64,
    pub total_ns: HistogramSnapshot,
    pub phases: Vec<PhaseSnapshot>,
}

/// Lock-free tick-phase latency tracker.
pub struct TickTelemetry {
    total_ns: AtomicHdrHistogram,
    phases_ns: [AtomicHdrHistogram; TickPhase::COUNT],
    tick_count: AtomicU64,
    over_budget_ticks: AtomicU64,
    budget_ns: AtomicU64,
    last_tick_ns: AtomicU64,
    last_phases_ns: [AtomicU64; TickPhase::COUNT],
}

impl Default for TickTelemetry {
    fn default() -> Self {
        Self::new(DEFAULT_TICK_BUDGET_NS)
    }
}

impl TickTelemetry {
    pub fn new(budget_ns: u64) -> Self {
        #[allow(clippy::declare_interior_mutable_const)]
        const ZERO_U64: AtomicU64 = AtomicU64::new(0);
        Self {
            total_ns: AtomicHdrHistogram::new(),
            phases_ns: std::array::from_fn(|_| AtomicHdrHistogram::new()),
            tick_count: AtomicU64::new(0),
            over_budget_ticks: AtomicU64::new(0),
            budget_ns: AtomicU64::new(budget_ns.max(1)),
            last_tick_ns: AtomicU64::new(0),
            last_phases_ns: [ZERO_U64; TickPhase::COUNT],
        }
    }

    /// Record a single tick phase duration in nanoseconds.
    #[inline]
    pub fn record_phase(&self, phase: TickPhase, elapsed_ns: u64) {
        let idx = phase.index();
        self.phases_ns[idx].record(elapsed_ns);
        self.last_phases_ns[idx].store(elapsed_ns, Ordering::Relaxed);
    }

    /// Record the total active tick duration (excluding idle park) at the end of a tick.
    #[inline]
    pub fn record_tick_complete(&self, active_ns: u64) {
        self.total_ns.record(active_ns);
        self.last_tick_ns.store(active_ns, Ordering::Relaxed);
        self.tick_count.fetch_add(1, Ordering::Relaxed);
        if active_ns > self.budget_ns.load(Ordering::Relaxed) {
            self.over_budget_ticks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Batch-record all 8 phase durations and the total active tick duration in one call.
    #[inline]
    pub fn record_tick_phases(&self, phases_ns: &[u64; TickPhase::COUNT], active_ns: u64) {
        for (idx, &ns) in phases_ns.iter().enumerate() {
            self.phases_ns[idx].record(ns);
            self.last_phases_ns[idx].store(ns, Ordering::Relaxed);
        }
        self.record_tick_complete(active_ns);
    }

    pub fn tick_count(&self) -> u64 {
        self.tick_count.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> TickTelemetrySnapshot {
        self.build_snapshot(false)
    }

    pub fn snapshot_and_reset(&self) -> TickTelemetrySnapshot {
        self.build_snapshot(true)
    }

    fn build_snapshot(&self, reset: bool) -> TickTelemetrySnapshot {
        let total_ns = if reset {
            self.total_ns.snapshot_and_reset()
        } else {
            self.total_ns.snapshot()
        };
        let phases = TickPhase::ALL
            .iter()
            .map(|&p| {
                let idx = p.index();
                let histogram_ns = if reset {
                    self.phases_ns[idx].snapshot_and_reset()
                } else {
                    self.phases_ns[idx].snapshot()
                };
                PhaseSnapshot {
                    phase: p.as_str(),
                    last_ns: self.last_phases_ns[idx].load(Ordering::Relaxed),
                    histogram_ns,
                }
            })
            .collect();

        let budget_ns = self.budget_ns.load(Ordering::Relaxed);
        let mean_ns = total_ns.mean;
        let estimated_tps = if mean_ns <= budget_ns as f64 {
            20.0
        } else {
            (1_000_000_000.0 / mean_ns).min(20.0)
        };

        TickTelemetrySnapshot {
            tick_count: self.tick_count.load(Ordering::Relaxed),
            over_budget_ticks: self.over_budget_ticks.load(Ordering::Relaxed),
            budget_ns,
            last_tick_ns: self.last_tick_ns.load(Ordering::Relaxed),
            estimated_tps,
            total_ns,
            phases,
        }
    }
}

/// Opaque handle returned by [`PluginCostTracker::register`], enabling zero-lookup recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PluginId(pub usize);

pub struct PluginSlot {
    pub name: String,
    invocations: AtomicU64,
    total_cpu_ns: AtomicU64,
    last_tick_ns: AtomicU64,
    max_cpu_ns: AtomicU64,
    total_fuel: AtomicU64,
    last_tick_fuel: AtomicU64,
    max_fuel: AtomicU64,
    cpu_hist: AtomicHdrHistogram,
}

impl PluginSlot {
    fn new(name: String) -> Self {
        Self {
            name,
            invocations: AtomicU64::new(0),
            total_cpu_ns: AtomicU64::new(0),
            last_tick_ns: AtomicU64::new(0),
            max_cpu_ns: AtomicU64::new(0),
            total_fuel: AtomicU64::new(0),
            last_tick_fuel: AtomicU64::new(0),
            max_fuel: AtomicU64::new(0),
            cpu_hist: AtomicHdrHistogram::new(),
        }
    }

    #[inline]
    fn record(&self, cpu_ns: u64, fuel: u64) {
        self.invocations.fetch_add(1, Ordering::Relaxed);
        self.total_cpu_ns.fetch_add(cpu_ns, Ordering::Relaxed);
        self.last_tick_ns.store(cpu_ns, Ordering::Relaxed);
        if cpu_ns > self.max_cpu_ns.load(Ordering::Relaxed) {
            self.max_cpu_ns.fetch_max(cpu_ns, Ordering::Relaxed);
        }
        self.total_fuel.fetch_add(fuel, Ordering::Relaxed);
        self.last_tick_fuel.store(fuel, Ordering::Relaxed);
        if fuel > self.max_fuel.load(Ordering::Relaxed) {
            self.max_fuel.fetch_max(fuel, Ordering::Relaxed);
        }
        self.cpu_hist.record(cpu_ns);
    }

    fn snapshot(&self, reset_hist: bool) -> PluginCostSnapshot {
        let cpu_hist_ns = if reset_hist {
            self.cpu_hist.snapshot_and_reset()
        } else {
            self.cpu_hist.snapshot()
        };
        PluginCostSnapshot {
            name: self.name.clone(),
            invocations: self.invocations.load(Ordering::Relaxed),
            total_cpu_ns: self.total_cpu_ns.load(Ordering::Relaxed),
            last_tick_ns: self.last_tick_ns.load(Ordering::Relaxed),
            max_cpu_ns: self.max_cpu_ns.load(Ordering::Relaxed),
            total_fuel: self.total_fuel.load(Ordering::Relaxed),
            last_tick_fuel: self.last_tick_fuel.load(Ordering::Relaxed),
            max_fuel: self.max_fuel.load(Ordering::Relaxed),
            cpu_hist_ns,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PluginCostSnapshot {
    pub name: String,
    pub invocations: u64,
    pub total_cpu_ns: u64,
    pub last_tick_ns: u64,
    pub max_cpu_ns: u64,
    pub total_fuel: u64,
    pub last_tick_fuel: u64,
    pub max_fuel: u64,
    pub cpu_hist_ns: HistogramSnapshot,
}

/// Per-WASM-plugin CPU nanosecond and Wasmtime fuel attribution tracker.
pub struct PluginCostTracker {
    inline: [OnceLock<Box<PluginSlot>>; MAX_INLINE_PLUGINS],
    inline_len: AtomicUsize,
    overflow: Mutex<Vec<Box<PluginSlot>>>,
    reg_lock: Mutex<()>,
}

impl Default for PluginCostTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginCostTracker {
    pub fn new() -> Self {
        Self {
            inline: std::array::from_fn(|_| OnceLock::new()),
            inline_len: AtomicUsize::new(0),
            overflow: Mutex::new(Vec::new()),
            reg_lock: Mutex::new(()),
        }
    }

    /// Register a plugin name (idempotent) and return its fast [`PluginId`] handle.
    pub fn register(&self, name: &str) -> PluginId {
        let _guard = self.reg_lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur = self.inline_len.load(Ordering::Acquire);
        for i in 0..cur {
            if let Some(slot) = self.inline[i].get()
                && slot.name == name
            {
                return PluginId(i);
            }
        }
        if cur < MAX_INLINE_PLUGINS {
            let _ = self.inline[cur].set(Box::new(PluginSlot::new(name.to_string())));
            self.inline_len.store(cur + 1, Ordering::Release);
            return PluginId(cur);
        }
        let mut ov = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
        for (i, slot) in ov.iter().enumerate() {
            if slot.name == name {
                return PluginId(MAX_INLINE_PLUGINS + i);
            }
        }
        const MAX_OVERFLOW_PLUGINS: usize = 1024;
        if ov.len() >= MAX_OVERFLOW_PLUGINS {
            // Bound overflow growth; fold excess dynamic names into the final overflow bucket.
            return PluginId(MAX_INLINE_PLUGINS + MAX_OVERFLOW_PLUGINS - 1);
        }
        let id = MAX_INLINE_PLUGINS + ov.len();
        ov.push(Box::new(PluginSlot::new(name.to_string())));
        PluginId(id)
    }

    /// Record CPU nanoseconds and WASM fuel consumed by `id` during a tick.
    /// Lock-free and allocation-free for all inline plugin slots (`0..64`).
    #[inline]
    pub fn record(&self, id: PluginId, cpu_ns: u64, fuel: u64) {
        if id.0 < MAX_INLINE_PLUGINS {
            if let Some(slot) = self.inline[id.0].get() {
                slot.record(cpu_ns, fuel);
            }
            return;
        }
        let ov = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = ov.get(id.0 - MAX_INLINE_PLUGINS) {
            slot.record(cpu_ns, fuel);
        }
    }

    /// Convenience helper when the caller only has the plugin name (registers on first sight).
    pub fn record_by_name(&self, name: &str, cpu_ns: u64, fuel: u64) {
        let cur = self.inline_len.load(Ordering::Acquire);
        for i in 0..cur {
            if let Some(slot) = self.inline[i].get()
                && slot.name == name
            {
                slot.record(cpu_ns, fuel);
                return;
            }
        }
        let id = self.register(name);
        self.record(id, cpu_ns, fuel);
    }

    /// Return plugins ordered from highest cumulative CPU time to lowest.
    pub fn top_offenders(&self, limit: usize) -> Vec<PluginCostSnapshot> {
        let mut all = self.snapshot_all(false);
        all.sort_by(|a, b| b.total_cpu_ns.cmp(&a.total_cpu_ns).then_with(|| b.total_fuel.cmp(&a.total_fuel)));
        all.truncate(limit);
        all
    }

    pub fn snapshot_all(&self, reset_hist: bool) -> Vec<PluginCostSnapshot> {
        let cur = self.inline_len.load(Ordering::Acquire);
        let mut out = Vec::with_capacity(cur);
        for i in 0..cur {
            if let Some(slot) = self.inline[i].get() {
                out.push(slot.snapshot(reset_hist));
            }
        }
        let ov = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
        for slot in ov.iter() {
            out.push(slot.snapshot(reset_hist));
        }
        out
    }
}
