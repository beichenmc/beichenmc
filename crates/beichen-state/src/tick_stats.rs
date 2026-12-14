//! Rolling tick duration statistics ([`TickStats`]) and periodic autosave
//! aggregation ([`AutosaveCycle`]).

use rustc_hash::FxHashSet;

use crate::level::LevelId;

/// Rolling-average MSPT/TPS window (~100 ticks, vanilla `tickTimes` = last
/// 100 nanosecond samples averaged → `getAverageTickTimeMillis`).
pub struct TickStats {
    /// Last 100 tick durations in ns.
    times: std::collections::VecDeque<f64>,
    /// Current TPS estimate (clamped 0..20).
    pub tps: f64,
    pub mspt: f64,
    /// Worst single tick in the trailing 5 s window (ns) — MAX over the
    /// 100-sample ring.
    worst_5s_ns: u64,
    /// Worst single tick in the trailing 1 min window (ns) — front of the
    /// monotonic `worst_1m` deque below.
    worst_1m_ns: u64,
    /// Monotonic deque of `(tick_index, elapsed_ns)` for the exact trailing
    /// 1200-tick (1 min) worst.
    worst_1m: std::collections::VecDeque<(u64, u64)>,
    /// Monotonic tick counter feeding the 1 min window.
    worst_tick: u64,
    /// Fast EMA of non-`CHUNK_IO` tick duration (ms), used by `chunk_io_tick`
    /// to size adaptive install + promote wall budgets from remaining tick headroom.
    pub non_chunk_io_ema_ms: f64,
    non_chunk_io_initialized: bool,
}

impl Default for TickStats {
    fn default() -> Self {
        Self {
            times: std::collections::VecDeque::with_capacity(101),
            tps: 20.0,
            mspt: 0.0,
            worst_5s_ns: 0,
            worst_1m_ns: 0,
            worst_1m: std::collections::VecDeque::with_capacity(1201),
            worst_tick: 0,
            non_chunk_io_ema_ms: 0.0,
            non_chunk_io_initialized: false,
        }
    }
}

impl TickStats {
    const WORST_5S_TICKS: usize = 100;
    const WORST_1M_TICKS: usize = 1200;
    const NON_CHUNK_IO_EMA_ALPHA: f64 = 0.25;

    /// Update the fast EMA of non-`CHUNK_IO` tick duration (in milliseconds).
    #[inline]
    pub fn record_non_chunk_io_ms(&mut self, sample_ms: f64) {
        let clamped = sample_ms.max(0.0);
        if !self.non_chunk_io_initialized {
            self.non_chunk_io_ema_ms = clamped;
            self.non_chunk_io_initialized = true;
        } else {
            self.non_chunk_io_ema_ms = (1.0 - Self::NON_CHUNK_IO_EMA_ALPHA) * self.non_chunk_io_ema_ms
                + Self::NON_CHUNK_IO_EMA_ALPHA * clamped;
        }
    }

    pub fn push(&mut self, elapsed_ns: u64) {
        self.times.push_back(elapsed_ns as f64);
        while self.times.len() > Self::WORST_5S_TICKS {
            self.times.pop_front();
        }
        let avg_ns = self.times.iter().sum::<f64>() / self.times.len() as f64;
        self.mspt = avg_ns / 1e6;
        self.tps = (1000.0 / self.mspt.max(1e-6)).min(20.0);
        self.worst_5s_ns = self
            .times
            .iter()
            .map(|v| *v as u64)
            .max()
            .unwrap_or(0);
        let tick = self.worst_tick + 1;
        self.worst_tick = tick;
        while let Some(&front) = self.worst_1m.front() {
            if tick - front.0 > Self::WORST_1M_TICKS as u64 {
                self.worst_1m.pop_front();
            } else {
                break;
            }
        }
        while let Some(&back) = self.worst_1m.back() {
            if back.1 <= elapsed_ns {
                self.worst_1m.pop_back();
            } else {
                break;
            }
        }
        self.worst_1m.push_back((tick, elapsed_ns));
        self.worst_1m_ns = self.worst_1m.front().map(|&(_, v)| v).unwrap_or(0);
    }

    pub fn average_nanos(&self) -> f64 {
        if self.times.is_empty() {
            return 0.0;
        }
        self.times.iter().sum::<f64>() / self.times.len() as f64
    }

    pub fn percentiles(&self) -> (f64, f64, f64, usize) {
        let mut samples: Vec<f64> = self.times.iter().copied().collect();
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if samples.is_empty() {
            return (0.0, 0.0, 0.0, 0);
        }
        let at = |frac: f64| {
            samples[((samples.len() as f64 * frac) as usize).min(samples.len() - 1)]
        };
        (at(0.5), at(0.95), at(0.99), samples.len())
    }

    /// `MinecraftServer.getAverageTickTimeNanos`.
    pub fn average_tick_nanos(&self) -> u64 {
        if self.times.is_empty() {
            return 0;
        }
        (self.times.iter().sum::<f64>() / self.times.len() as f64) as u64
    }

    /// `getTickTimesNanos` — the 100-sample ring.
    pub fn tick_samples(&self) -> Vec<u64> {
        self.times.iter().map(|v| *v as u64).collect()
    }

    pub fn tps_string(&self) -> String {
        format!(
            "TPS from last 1m, 5s, 1s: {0:.1} ({1:.1} MSPT) worst 5s/1m: {2:.1}/{3:.1}ms",
            self.tps,
            self.mspt,
            self.worst_5s_ns as f64 / 1e6,
            self.worst_1m_ns as f64 / 1e6
        )
    }
}

/// One periodic autosave cycle (`MinecraftServer.autoSave`), aggregated across levels.
pub struct AutosaveCycle {
    /// Levels whose sweep report the cycle is still waiting on.
    pub pending: FxHashSet<LevelId>,
    /// Dirty chunks the finished sweeps wrote so far.
    pub chunks: u64,
    /// Worst single-tick drain time (ns) over the finished sweeps.
    pub worst_drain_ns: u64,
}
