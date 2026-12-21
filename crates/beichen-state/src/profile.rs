//! Per-phase tick profiling — always compiled.
//!
//! Wraps `Server::timed_section` bodies in `Instant::now` pairs, accumulates
//! per `tick::phase` id into a fixed per-tick row, and folds each row into a
//! 1200-tick ring (one boxed allocation at startup, none per tick). Reports:
//! `/tps phases` (avg/max ms + % of measured tick over the trailing 100 and
//! 1200 ticks) and a one-line rollup every 1200 ticks. Per-tick schedstat
//! reads stay; the extra per-phase schedstat pair inside `time` runs only
//! while a profiler session is active (`profiling` flag).
//!
//! Plugin `on_tick` sections (`tick::label`, nested inside `GAME_HOOK`):
//! `section` marks a labelled section by name — the label interns into a
//! dynamic phase id; each mark closes the previous section, so a section's
//! row is the wall time from its mark to the next mark (or the end of the
//! hook); those rows are reported under the table but are not summed into
//! the total.

use std::collections::VecDeque;

use crate::domains::{PlayerSet, RuntimeServices, ServerCore, WorldSet};

/// Slot table indexed by `tick::phase` id: 0..=31 fixed ids, 32..=95
/// `tick::label` ids (`tick::label::SLOTS` = 96).
const SLOTS: usize = crate::tick_phase::label::SLOTS;

/// Ring depth — trailing 1200 ticks (1 min at 20 TPS).
const TICKS: usize = 1200;

/// The `timed_section` phases of `Server::tick`, in call order — drives the
/// report rows. Every registered system is listed so the rows add up to the
/// measured tick.
const PHASES: &[u8] = &[
    crate::tick_phase::phase::FUNCTIONS,
    crate::tick_phase::phase::EVENTS,
    crate::tick_phase::phase::CHUNK_IO,
    crate::tick_phase::phase::WORLD_BORDER,
    crate::tick_phase::phase::PLAYER_TICK,
    crate::tick_phase::phase::ENTITY_SYNC,
    crate::tick_phase::phase::WORLD_HOUSEKEEPING,
    crate::tick_phase::phase::SCHEDULED_TICKS,
    crate::tick_phase::phase::RANDOM_TICKS,
    crate::tick_phase::phase::BLOCK_EVENTS,
    crate::tick_phase::phase::EMPTY_TIME,
    crate::tick_phase::phase::BLOCK_ENTITIES,
    crate::tick_phase::phase::REGION_JOBS,
    crate::tick_phase::phase::LEVEL_EVENT_FLUSH,
    crate::tick_phase::phase::BLOCK_UPDATES,
    crate::tick_phase::phase::LIGHT_FLUSH,
    crate::tick_phase::phase::NATURAL_SPAWN,
    crate::tick_phase::phase::HEALTH,
    crate::tick_phase::phase::ENTITIES,
    crate::tick_phase::phase::GAME_HOOK,
    crate::tick_phase::phase::CROSS_LEVEL,
    crate::tick_phase::phase::REPLAY,
    crate::tick_phase::phase::DEFERRED_COMMANDS,
    crate::tick_phase::phase::NET_FLUSH,
    crate::tick_phase::phase::PLUGINS,
];

/// `on_tick` label sections are nested inside `GAME_HOOK` — their ids are
/// interned at runtime (`tick::label`), so `section_rows` lists them from
/// the label registry instead of a fixed table (see module docs).

/// `/debug` measures its own interval without starting a sampler or HTTP viewer.
struct DebugWindow {
    start: std::time::Instant,
    ticks: u64,
    totals: [u64; SLOTS],
}

/// Fixed-size phase profiler, always on `Server` (`crate::profile`).
pub struct Profile {
    debug: Option<Box<DebugWindow>>,
    /// Accumulating row for the in-flight tick — `finish_tick` folds it
    /// into `ring` and rezeroes it.
    cur: [u64; SLOTS],
    /// On-CPU ns of the in-flight tick per phase (the tick thread's schedstat around each
    /// `timed_section` body), so a phase's cost can be read without its waiting-for-CPU share.
    cur_cpu: [u64; SLOTS],
    /// `cur_cpu` summed over every tick since boot, and how many ticks that covers.
    sum_cpu: [u64; SLOTS],
    cpu_ticks: u64,
    /// Blocked (wall minus on-cpu minus run-queue wait) per phase: sum since boot,
    /// the worst tick, and how many ticks spent over 25 ms blocked in that phase.
    sum_blk: [u64; SLOTS],
    max_blk: [u64; SLOTS],
    over25_blk: [u32; SLOTS],
    /// `ring[t % TICKS]` = per-phase ns spent in tick `t` (`tick_count`
    /// starts at 1, so slot 0 holds the tick congruent to 0 mod 1200).
    ring: Box<[[u64; SLOTS]; TICKS]>,
    /// Open game-hook section: its phase id and the instant it started.
    open: Option<(u8, std::time::Instant)>,
    /// Start of the in-flight tick (`begin_tick`) — the wall time `finish_tick`
    /// compares against [`SLOW_NS`].
    t0: Option<std::time::Instant>,
    /// Slow-tick attribution (since boot): per dominant `PHASES` slot, how many
    /// ticks ran longer than 25 ms / 50 ms and the worst one (ns).
    slow25: [u32; SLOTS],
    slow50: [u32; SLOTS],
    slow_max: [u64; SLOTS],
    /// Ticks whose wall time exceeded the threshold but whose summed phases
    /// did not account for it (>= 5 ms unattributed: scheduler preemption,
    /// deferred commands, `tick_begin`/`tick_end` probes).
    slow_unattributed: u32,
    ticks_over25: u32,
    ticks_over50: u32,
    worst_ns: u64,
    /// `/proc/thread-self/schedstat` of the tick thread (opened on its first
    /// tick) and its reading at tick start: (on-CPU ns, runqueue-wait ns).
    sched: Option<std::fs::File>,
    sched0: (u64, u64),
    /// `/sys/fs/cgroup/cpu.stat` (opened lazily on Linux; inner `None` if absent)
    /// and its reading at tick start: (`nr_throttled`, `throttled_usec`).
    #[cfg(target_os = "linux")]
    cgroup_stat: Option<Option<std::fs::File>>,
    #[cfg(target_os = "linux")]
    cgroup0: (u64, u64),
    /// Slow ticks (>25 ms / >50 ms) by what the wall time was made of:
    /// [0] mostly on-CPU, [1] mostly waiting for a CPU (runqueue), [2] mostly
    /// off-CPU without being runnable (blocked on a lock, IO, futex), [3] mixed.
    kind25: [u32; 4],
    kind50: [u32; 4],
    /// Ticks whose own on-CPU time (schedstat) exceeded 25 / 50 ms, and the largest:
    /// compute spikes, independent of how long the thread then waited for a CPU.
    cpu_over25: u32,
    cpu_over50: u32,
    cpu_max_ns: u64,
    /// Whole-run sums over every tick: wall, on-CPU and runqueue-wait ns of the
    /// tick thread, for the contention-free mean (`cpu_sum_ns / ticks_seen`).
    cpu_sum_ns: u64,
    runq_sum_ns: u64,
    wall_sum_ns: u64,
    ticks_seen: u64,
    /// Set while a `/profiler` session runs: enables the per-phase
    /// schedstat pair in `time` (off, `time` is one Instant pair only).
    profiling: bool,
    /// Wall-time threshold of a "slow" tick in ns — set from
    /// `beichen.profiler.slow-tick-ms` at `Server` init.
    slow_ns: u64,
    /// Slow-tick WARN throttle: epoch-ms of the last emitted line and how
    /// many slow ticks were suppressed since it (printed on the next line).
    last_warn_ms: u64,
    warn_suppressed: u32,
    /// Ring of the last 256 slow ticks for `/profiler spikes` when no
    /// `/profiler` session is running (a live session reads its own
    /// session-scoped store in `crate::profiler` instead).
    spikes: VecDeque<beichen_profiler::SpikeRec>,
    /// Per-tick guest aggregates (reset at every `finish_tick` fold):
    /// closed [`PluginWindow`]s, their thread-CPU time for the measured
    /// subset (profiler session, or windows after the tick's guest wall
    /// passed the screen — see `GUEST_CPU_SCREEN_NS`), the wall that
    /// subset covers, and the longest single window with the phase it ran
    /// under (its source class: events dispatch, player-tick, game-hook…).
    cur_guest_calls: u64,
    cur_guest_cpu_ns: u64,
    cur_guest_cpu_wall_ns: u64,
    cur_guest_longest_ns: u64,
    cur_guest_longest_phase: u8,
    /// Since-boot sums of the measured guest CPU subset and its wall.
    sum_guest_cpu_ns: u64,
    sum_guest_cpu_wall_ns: u64,
    /// `pump_events` segment wall for the in-flight tick (`note_pump`):
    /// the drain+route loop (decode, move handling, guest event dispatch)
    /// versus the batched guest `tick-batch` flush at its tail.
    cur_pump_route_ns: u64,
    cur_pump_batch_ns: u64,
    sum_pump_route_ns: u64,
    sum_pump_batch_ns: u64,
    /// Last finished tick's (wall, on-cpu, runqueue-wait) split, for the
    /// pace loop's behind-schedule line (`tick.rs`).
    last_wall_ns: u64,
    last_cpu_ns: u64,
    last_runq_ns: u64,
}

/// Wall time above which a tick counts as slow for the `kind*`/`cpu_*`
/// attribution counters (`beichen.profiler.slow-tick-ms` gates the WARN line
/// and the spike ring).
const SLOW_NS: u64 = 25_000_000;
const OVER_NS: u64 = 50_000_000;

/// `/profiler spikes` ring depth.
const SPIKES: usize = 256;

/// Slow-tick WARN: at most one line per second; suppressed ticks count up
/// for the next line.
const WARN_EVERY_MS: u64 = 1000;

impl Profile {
    /// `slow_ms` = `beichen.profiler.slow-tick-ms` (knob, ms).
    pub fn new(slow_ms: u32) -> Self {
        Self {
            debug: None,
            cur: [0; SLOTS],
            cur_cpu: [0; SLOTS],
            sum_cpu: [0; SLOTS],
            cpu_ticks: 0,
            sum_blk: [0; SLOTS],
            max_blk: [0; SLOTS],
            over25_blk: [0; SLOTS],
            ring: Box::new([[0; SLOTS]; TICKS]),
            open: None,
            t0: None,
            slow25: [0; SLOTS],
            slow50: [0; SLOTS],
            slow_max: [0; SLOTS],
            slow_unattributed: 0,
            ticks_over25: 0,
            ticks_over50: 0,
            worst_ns: 0,
            sched: None,
            sched0: (0, 0),
            #[cfg(target_os = "linux")]
            cgroup_stat: None,
            #[cfg(target_os = "linux")]
            cgroup0: (0, 0),
            kind25: [0; 4],
            kind50: [0; 4],
            cpu_over25: 0,
            cpu_over50: 0,
            cpu_max_ns: 0,
            cpu_sum_ns: 0,
            runq_sum_ns: 0,
            wall_sum_ns: 0,
            ticks_seen: 0,
            profiling: false,
            slow_ns: u64::from(slow_ms) * 1_000_000,
            last_warn_ms: 0,
            warn_suppressed: 0,
            spikes: VecDeque::with_capacity(SPIKES),
            cur_guest_calls: 0,
            cur_guest_cpu_ns: 0,
            cur_guest_cpu_wall_ns: 0,
            cur_guest_longest_ns: 0,
            cur_guest_longest_phase: 0,
            sum_guest_cpu_ns: 0,
            sum_guest_cpu_wall_ns: 0,
            cur_pump_route_ns: 0,
            cur_pump_batch_ns: 0,
            sum_pump_route_ns: 0,
            sum_pump_batch_ns: 0,
            last_wall_ns: 0,
            last_cpu_ns: 0,
            last_runq_ns: 0,
        }
    }

    /// Record one `pump_events` call's segments (`server.rs`): `route_ns`
    /// is the drain+dispatch loop, `batch_ns` the batched guest
    /// `tick-batch` flush. Two `Instant` reads per tick at the call site;
    /// this is two adds.
    pub fn note_pump(&mut self, route_ns: u64, batch_ns: u64) {
        self.cur_pump_route_ns = self.cur_pump_route_ns.saturating_add(route_ns);
        self.cur_pump_batch_ns = self.cur_pump_batch_ns.saturating_add(batch_ns);
    }

    /// (wall, on-cpu, runqueue-wait) ns of the last finished tick.
    pub fn last_tick_split(&self) -> (u64, u64, u64) {
        (self.last_wall_ns, self.last_cpu_ns, self.last_runq_ns)
    }

    /// Begin a tick timing window unless one is already in progress.
    pub fn start_debug(&mut self) -> bool {
        if self.debug.is_some() {
            return false;
        }
        self.debug = Some(Box::new(DebugWindow {
            start: std::time::Instant::now(),
            ticks: 0,
            totals: [0; SLOTS],
        }));
        true
    }

    pub fn stop_debug(&mut self) -> Option<(f64, u64, String)> {
        use std::fmt::Write;
        let window = self.debug.take()?;
        let seconds = window.start.elapsed().as_secs_f64();
        let mut report = format!("Time span: {seconds:.3} s\nTick span: {} ticks\n", window.ticks);
        for &ph in PHASES {
            let ms = window.totals[ph as usize % SLOTS] as f64 / 1e6;
            let name = crate::tick_phase::phase::name(ph);
            let _ = writeln!(report, "{name}: {ms:.3} ms");
        }
        Some((seconds, window.ticks, report))
    }

    /// `/profiler` session flag — the per-phase schedstat pair in `time`.
    pub fn set_profiling(&mut self, on: bool) {
        self.profiling = on;
    }

    /// Ring of the last 256 slow ticks (oldest first) for `/profiler spikes`.
    pub fn spikes(&self) -> &VecDeque<beichen_profiler::SpikeRec> {
        &self.spikes
    }

    /// (avg ms, max ms) of phase `ph` over the newest `n` recorded ticks.
    /// Pub for `crate::profiler` report assembly (`phases[]`).
    pub fn slot_stats(&self, tick_count: u64, ph: u8, n: usize) -> (f64, f64) {
        let span = (tick_count as usize).min(n);
        if span == 0 {
            return (0.0, 0.0);
        }
        let slot = ph as usize % SLOTS;
        let mut sum = 0.0f64;
        let mut max = 0u64;
        for k in 0..span as u64 {
            let v = self.ring[(tick_count - k) as usize % TICKS][slot];
            sum += v as f64;
            max = max.max(v);
        }
        (sum / span as f64 / 1e6, max as f64 / 1e6)
    }

    /// On-CPU ms/tick of phase `ph` since boot (`sum_cpu`/`cpu_ticks`) —
    /// the report's `cpu_ms_avg` (a since-boot mean is all the cpu
    /// counters keep; the 1200-tick ring holds wall time only).
    pub fn cpu_avg(&self, ph: u8) -> f64 {
        self.sum_cpu[ph as usize % SLOTS] as f64 / self.cpu_ticks.max(1) as f64 / 1e6
    }

    /// Blocked ms/tick of phase `ph` since boot (`sum_blk`/`cpu_ticks`) —
    /// the report's `blocked_ms_avg`.
    pub fn blk_avg(&self, ph: u8) -> f64 {
        self.sum_blk[ph as usize % SLOTS] as f64 / self.cpu_ticks.max(1) as f64 / 1e6
    }

    /// (ph, avg ms, max ms) per phase + measured-tick total (avg), over
    /// the trailing `n` ticks. The nested `plugins` row is reported but not
    /// summed: its time sits inside `events`/`player-tick`/`game-hook`.
    fn stats_all(&self, tick_count: u64, n: usize) -> (Vec<(u8, f64, f64)>, f64) {
        let mut total = 0.0;
        let mut stats = Vec::with_capacity(PHASES.len());
        for &ph in PHASES {
            let (avg, max) = self.slot_stats(tick_count, ph, n);
            if !is_nested(ph) {
                total += avg;
            }
            stats.push((ph, avg, max));
        }
        (stats, total)
    }

    /// One row per phase: `name avg max (pct%)` for the trailing `n` ticks.
    fn rows(&self, tick_count: u64, n: usize) -> (Vec<String>, f64) {
        let (stats, total) = self.stats_all(tick_count, n);
        let rows = stats
            .into_iter()
            .map(|(ph, avg, max)| {
                format!(
                    "{:<18} {:>8.3} avg {:>8.3} max ({:>5.1}%)",
                    crate::tick_phase::phase::name(ph),
                    avg,
                    max,
                    100.0 * avg / total.max(1e-9)
                )
            })
            .collect();
        (rows, total)
    }
    /// Labelled `on_tick` section rows (`  name avg max`), not part of the
    /// total — one row per interned `tick::label`.
    fn section_rows(&self, tick_count: u64, n: usize) -> Vec<String> {
        crate::tick_phase::label::legend()
            .into_iter()
            .map(|(ph, name)| {
                let (avg, max) = self.slot_stats(tick_count, ph, n);
                format!("  {:<16} {:>8.3} avg {:>8.3} max", name, avg, max)
            })
            .collect()
    }

    /// `/tps phases` table: both windows side by side.
    fn table(&self, tick_count: u64) -> String {
        let (r100, t100) = self.rows(tick_count, 100);
        let (r1200, t1200) = self.rows(tick_count, TICKS);
        let mut out = String::with_capacity(2400);
        out += &format!("tick phases at tick {tick_count} — avg/max ms, % of measured tick | trailing 100 | trailing 1200\n");
        for (a, b) in r100.iter().zip(r1200.iter()) {
            out += a;
            out += " | ";
            out += b;
            out += "\n";
        }
        out += &format!("total-measured      {t100:>8.3} ms          | {t1200:>8.3} ms\n");
        out += "game-hook sections (inside game-hook; trailing 100 avg/max | trailing 1200 avg/max):\n";
        for (a, b) in self.section_rows(tick_count, 100).iter().zip(self.section_rows(tick_count, TICKS)) {
            out += &format!("{a} | {}\n", b.trim_start());
        }
        out += &self.slow_table();
        out
    }

    /// Slow-tick attribution since boot: wall time over 25 ms / 50 ms, binned
    /// by the phase that dominated the tick.
    fn slow_table(&self) -> String {
        let mut out = format!(
            "slow ticks since boot: >25ms {} | >50ms {} | worst {:.1} ms | unattributed (>=5ms outside phases) {}\n",
            self.ticks_over25,
            self.ticks_over50,
            self.worst_ns as f64 / 1e6,
            self.slow_unattributed
        );
        out += &format!(
            "  by cause (>25ms | >50ms): on-cpu {} | {}, waiting-for-cpu {} | {}, blocked-off-cpu {} | {}, mixed {} | {}\n",
            self.kind25[0], self.kind50[0], self.kind25[1], self.kind50[1], self.kind25[2], self.kind50[2], self.kind25[3], self.kind50[3]
        );
        out += &format!(
            "  on-cpu time of the tick itself: >25ms {} | >50ms {} | max {:.1} ms\n",
            self.cpu_over25,
            self.cpu_over50,
            self.cpu_max_ns as f64 / 1e6
        );
        let n = self.ticks_seen.max(1) as f64;
        out += &format!(
            "tick thread since boot over {} ticks: wall {:.3} ms/tick, on-cpu {:.3} ms/tick, waiting-for-cpu {:.3} ms/tick\n",
            self.ticks_seen,
            self.wall_sum_ns as f64 / n / 1e6,
            self.cpu_sum_ns as f64 / n / 1e6,
            self.runq_sum_ns as f64 / n / 1e6
        );
        // Guest CPU is a measured subset (profiler sessions + windows after
        // the per-tick screen), so it is reported against the wall it
        // covers, never as a whole-tick total.
        out += &format!(
            "guest cpu (measured subset) since boot: {:.3} ms cpu over {:.3} ms measured wall ({} ticks)\n",
            self.sum_guest_cpu_ns as f64 / 1e6,
            self.sum_guest_cpu_wall_ns as f64 / 1e6,
            self.ticks_seen
        );
        out += &format!(
            "pump_events since boot: route/dispatch {:.3} ms/tick, guest tick-batch flush {:.3} ms/tick ({} ticks)\n",
            self.sum_pump_route_ns as f64 / n / 1e6,
            self.sum_pump_batch_ns as f64 / n / 1e6,
            self.ticks_seen
        );
        for ph in PHASES.iter().copied().chain(crate::tick_phase::label::legend().into_iter().map(|(id, _)| id)) {
            let i = ph as usize % SLOTS;
            if self.slow25[i] > 0 {
                out += &format!(
                    "  dominant {:<18} >25ms {:>4} >50ms {:>4} max {:>8.3} ms\n",
                    crate::tick_phase::phase::name(ph),
                    self.slow25[i],
                    self.slow50[i],
                    self.slow_max[i] as f64 / 1e6
                );
            }
        }
        out
    }

    /// Compact one-liner for the periodic log: `name avg/max` per phase.
    fn rollup(&self, tick_count: u64) -> String {
        let (stats, total) = self.stats_all(tick_count, TICKS);
        let parts: Vec<String> = stats
            .into_iter()
            .map(|(ph, avg, max)| format!("{} {avg:.2}/{max:.2}", crate::tick_phase::phase::name(ph)))
            .collect();
        format!("{} | total {total:.2}ms", parts.join("; "))
    }
}
/// Profiled `timed_section` body: bracket `f` in an `Instant` pair and
/// accumulate into the tick row. Per-phase CPU time uses `CLOCK_THREAD_CPUTIME_ID`
/// (zero procfs `pread64` syscalls) only while a `/profiler` session is active
/// (`tick_profile.profiling`) — off costs the flag check and one clock pair.
impl Profile {
    #[inline]
    pub fn record_sample(&mut self, ph: u8, wall: u64, cpu: u64) {
        let slot = ph as usize % SLOTS;
        self.cur[slot] += wall;
        self.cur_cpu[slot] += cpu;
    }

    #[inline]
    pub fn is_profiling(&self) -> bool {
        self.profiling
    }

    /// Fold the in-flight tick's per-phase `cur_cpu` and blocked time
    /// (`wall - cpu - runq`) into the cumulative since-boot tables. Only called
    /// on ticks where per-phase CPU was actually measured (`self.profiling`), so
    /// unprofiled CPU work is never misclassified as blocked time.
    fn fold_phase_cpu_blk(&mut self, runq: u64) {
        let mut rem_runq = runq;
        for i in 0..SLOTS {
            self.sum_cpu[i] += self.cur_cpu[i];
            let excess = self.cur[i].saturating_sub(self.cur_cpu[i]);
            let b = if rem_runq > 0 && !is_nested(i as u8) {
                let take = excess.min(rem_runq);
                rem_runq -= take;
                excess - take
            } else {
                excess
            };
            self.sum_blk[i] += b;
            self.max_blk[i] = self.max_blk[i].max(b);
            self.over25_blk[i] += (b > 25_000_000) as u32;
        }
        self.cpu_ticks += 1;
    }
}

#[inline]
pub fn section_on(profile: &mut Profile, label: &str) {
    let ph = crate::tick_phase::label::section(label);
    crate::tick_phase::set_phase_only(ph);
    let now = std::time::Instant::now();
    if let Some((prev, t0)) = profile.open.replace((ph, now)) {
        profile.cur[prev as usize % SLOTS] += now.duration_since(t0).as_nanos() as u64;
    }
}

#[inline]
pub fn section_close_on(profile: &mut Profile) {
    let now = std::time::Instant::now();
    if let Some((prev, t0)) = profile.open.take() {
        profile.cur[prev as usize % SLOTS] += now.duration_since(t0).as_nanos() as u64;
    }
}


// ---------------------------------------------------------------------------
// Nested plugin windows — the `plugins` phase.
//
// The WASM guest calls (event dispatch, the per-tick scheduler, the join-time
// state replay, command routing) run inside `events`/`player-tick`/`game-hook`,
// so their cost used to land in those rows. A [`PluginWindow`] brackets one
// host call with the same `Instant` pair + `cur[slot]` accumulation `time`
// uses (no allocation), publishes `phase::PLUGINS` while the guest runs so a
// watchdog stall names the guest instead of the enclosing section, and
// restores the enclosing phase on the way out.
//
// The row is *nested*: its nanoseconds are a subset of the enclosing phase's
// row, so `stats_all`/`log_slow_tick` print it but leave it out of
// `total-measured` and of the dominant-phase choice. Native code that runs
// inside a window (a wrapped compiled mode's NORMAL-slot hook) is measured by
// [`PluginWindow::native`] and subtracted, so the row is guest-only.
// (The old `tick-profile` feature is gone — this was its only gated part;
// the type and every call site are always compiled now.)
// ---------------------------------------------------------------------------

/// Guest wall time in the current tick after which later windows also
/// snapshot thread CPU (`CLOCK_THREAD_CPUTIME_ID`): ticks whose guest
/// wall stays below the screen pay no CPU-clock syscall per window —
/// their total wall still lands in the `plugins` row — while a tick
/// already over the screen is exactly the tick worth splitting into
/// guest CPU vs waiting. A `/profiler` session measures every window.
const GUEST_CPU_SCREEN_NS: u64 = 5_000_000;

thread_local! {
    /// Guest wall accumulated this tick (screen input + reset by
    /// `begin_tick_on`). Tick-thread only in practice: guest windows run
    /// on the thread that owns the `Profile` they close into.
    static GUEST_TICK_WALL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A `/profiler` session is live (set by `begin_tick_on` from the
    /// profile flag): measure CPU for every window.
    static GUEST_MEASURE_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Reset the per-tick guest screen at tick start.
fn reset_guest_tick(measure_all: bool) {
    GUEST_TICK_WALL.with(|w| w.set(0));
    GUEST_MEASURE_ALL.with(|m| m.set(measure_all));
}

/// Wall time spent in completed guest windows this tick, excluding nested native work.
pub fn elapsed_guest_wall() -> std::time::Duration {
    std::time::Duration::from_nanos(GUEST_TICK_WALL.with(std::cell::Cell::get))
}

/// Whether a window opening now should snapshot thread CPU: session on,
/// or this tick's guest wall already passed [`GUEST_CPU_SCREEN_NS`].
fn guest_cpu_wanted() -> bool {
    GUEST_MEASURE_ALL.with(|m| m.get())
        || GUEST_TICK_WALL.with(|w| w.get() >= GUEST_CPU_SCREEN_NS)
}

pub struct PluginWindow {
    t0: std::time::Instant,
    /// Phase published before the window opened (`0` between ticks).
    prev: u8,
    /// Wall time of native sections measured with [`Self::native`].
    native_ns: u64,
    /// Thread-CPU snapshot at open, when the screen wanted the split.
    cpu0: Option<u64>,
}

impl PluginWindow {
    /// Publish `plugins` and start the clock.
    #[inline]
    pub fn new() -> Self {
        let prev = crate::tick_phase::current_phase();
        crate::tick_phase::set_phase_only(crate::tick_phase::phase::PLUGINS);
        // Belt-and-braces: a guest call that wedges should not name a stale
        // inbound packet as well (the packet probe is per-packet and this
        // window is a whole dispatch).
        let cpu0 = guest_cpu_wanted().then(beichen_profiler::thread_cpu_ns);
        Self { t0: std::time::Instant::now(), prev, native_ns: 0, cpu0 }
    }

    /// Time a native section that runs inside the window; its time is
    /// subtracted from the guest total when the window closes.
    #[inline]
    pub fn native<R>(&mut self, f: impl FnOnce() -> R) -> R {
        let t = std::time::Instant::now();
        let r = f();
        self.native_ns += t.elapsed().as_nanos() as u64;
        r
    }

    /// Restore the enclosing phase and add the guest time to the `plugins`
    /// row of the in-flight tick.
    ///
    /// # Safety
    /// `profile` is null, or points to a live [`Profile`] unaliased for the duration of this call.
    #[inline]
    pub unsafe fn close(self, profile: *mut Profile) {
        crate::tick_phase::set_phase_only(self.prev);
        if profile.is_null() {
            return;
        }
        let ns = self.t0.elapsed().as_nanos() as u64;
        let guest_ns = ns.saturating_sub(self.native_ns);
        let slot = crate::tick_phase::phase::PLUGINS as usize % SLOTS;
        GUEST_TICK_WALL.with(|w| w.set(w.get().saturating_add(guest_ns)));
        // SAFETY: caller's contract above.
        unsafe {
            let p = &mut *profile;
            p.cur[slot] += guest_ns;
            p.cur_guest_calls = p.cur_guest_calls.saturating_add(1);
            if guest_ns > p.cur_guest_longest_ns {
                p.cur_guest_longest_ns = guest_ns;
                p.cur_guest_longest_phase = self.prev;
            }
            if let Some(c0) = self.cpu0 {
                // Native sections run on this thread inside the window;
                // their wall stands in for their CPU (the same convention
                // as the guest-call budget in plugin-host).
                p.cur_guest_cpu_ns = p.cur_guest_cpu_ns.saturating_add(
                    beichen_profiler::thread_cpu_ns()
                        .saturating_sub(c0)
                        .saturating_sub(self.native_ns),
                );
                p.cur_guest_cpu_wall_ns = p.cur_guest_cpu_wall_ns.saturating_add(guest_ns);
            }
        }
    }
}

#[inline]
fn is_nested(p: u8) -> bool {
    p == crate::tick_phase::phase::PLUGINS
}

#[inline]
pub fn begin_tick_on(core: &ServerCore, services: &mut RuntimeServices) {
    crate::tick_phase::set_tick_no(core.tick_count);
    let p = &mut services.tick_profile;
    p.sched0 = read_sched(&mut p.sched);
    #[cfg(target_os = "linux")]
    {
        p.cgroup0 = read_cgroup_cpu_stat(&mut p.cgroup_stat);
    }
    p.t0 = Some(std::time::Instant::now());
    reset_guest_tick(p.profiling);
    if let Some(g) = services.game.as_deref_mut() {
        g.reset_longest_host_call();
    }
}

/// (on-CPU ns, runqueue-wait ns) of the calling thread so far (`schedstat`
/// fields 1 and 2); (0, 0) where the kernel has no schedstat.
fn read_sched(file: &mut Option<std::fs::File>) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        let f = file.get_or_insert_with(|| {
            std::fs::File::open("/proc/thread-self/schedstat")
                .unwrap_or_else(|_| std::fs::File::open("/dev/null").expect("/dev/null"))
        });
        let mut buf = [0u8; 64];
        let n = f.read_at(&mut buf, 0).unwrap_or(0);
        parse_schedstat_pair(&buf[..n])
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        (0, 0)
    }
}

/// Parse the first two decimal integers from `/proc/thread-self/schedstat`.
#[cfg(unix)]
#[inline]
fn parse_schedstat_pair(bytes: &[u8]) -> (u64, u64) {
    let mut i = 0;
    let mut next_u64 = || -> u64 {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = 0u64;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            val = val.saturating_mul(10).saturating_add(u64::from(bytes[i] - b'0'));
            i += 1;
        }
        val
    };
    (next_u64(), next_u64())
}

/// (`nr_throttled`, `throttled_usec`) from `/sys/fs/cgroup/cpu.stat` (cgroup v2).
/// Returns `(0, 0)` when the file is unavailable or does not expose those counters.
#[cfg(target_os = "linux")]
fn read_cgroup_cpu_stat(file: &mut Option<Option<std::fs::File>>) -> (u64, u64) {
    use std::os::unix::fs::FileExt;
    let cached = file.get_or_insert_with(|| std::fs::File::open("/sys/fs/cgroup/cpu.stat").ok());
    let Some(f) = cached.as_ref() else {
        return (0, 0);
    };
    let mut buf = [0u8; 512];
    let n = f.read_at(&mut buf, 0).unwrap_or(0);
    parse_cgroup_cpu_stat(&buf[..n])
}

/// Parse `nr_throttled` and `throttled_usec` from cgroup v2 `cpu.stat` contents.
#[cfg(any(target_os = "linux", test))]
#[inline]
fn parse_cgroup_cpu_stat(bytes: &[u8]) -> (u64, u64) {
    let mut nr_throttled = 0u64;
    let mut throttled_usec = 0u64;
    for line in bytes.split(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(b"nr_throttled ") {
            nr_throttled = parse_leading_u64(rest);
        } else if let Some(rest) = line.strip_prefix(b"throttled_usec ") {
            throttled_usec = parse_leading_u64(rest);
        }
    }
    (nr_throttled, throttled_usec)
}

#[cfg(any(target_os = "linux", test))]
#[inline]
fn parse_leading_u64(bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut val = 0u64;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        val = val.saturating_mul(10).saturating_add(u64::from(bytes[i] - b'0'));
        i += 1;
    }
    val
}

#[cfg(any(target_os = "linux", test))]
#[inline]
fn cgroup_throttle_note(delta_nr: u64, delta_usec: u64) -> String {
    if delta_nr == 0 && delta_usec == 0 {
        return String::new();
    }
    format!(" cgroup_throttled={:.1}ms (+{delta_nr})", delta_usec as f64 / 1000.0)
}

/// End-of-tick fold + slow-tick report + every-1200-ticks rollup log.
#[inline]
pub fn finish_tick_on(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
) {
    let wall = services.tick_profile.t0.take().map_or(0, |t| t.elapsed().as_nanos() as u64);
    let (cpu, runq) = {
        let p = &mut services.tick_profile;
        let now = read_sched(&mut p.sched);
        let d = (now.0.saturating_sub(p.sched0.0), now.1.saturating_sub(p.sched0.1));
        p.cpu_sum_ns += d.0;
        p.runq_sum_ns += d.1;
        p.wall_sum_ns += wall;
        p.ticks_seen += 1;
        d
    };
    let slow_ns = services.tick_profile.slow_ns;
    if wall > slow_ns {
        log_slow_tick_on(core, worlds, players, services, wall, cpu, runq);
    }
    if let Some(session) = services.profiler.as_mut() {
        session.tick_finished(core.tick_count, wall, cpu, players.players.len() as u32);
    }
    let p = &mut services.tick_profile;
    p.ring[core.tick_count as usize % TICKS] = p.cur;
    if let Some(window) = &mut p.debug {
        window.ticks += 1;
        for &ph in PHASES {
            let i = ph as usize % SLOTS;
            window.totals[i] += p.cur[i];
        }
    }
    if p.profiling {
        p.fold_phase_cpu_blk(runq);
    }
    p.cur = [0; SLOTS];
    p.cur_cpu = [0; SLOTS];
    p.sum_guest_cpu_ns = p.sum_guest_cpu_ns.saturating_add(p.cur_guest_cpu_ns);
    p.sum_guest_cpu_wall_ns = p.sum_guest_cpu_wall_ns.saturating_add(p.cur_guest_cpu_wall_ns);
    p.sum_pump_route_ns = p.sum_pump_route_ns.saturating_add(p.cur_pump_route_ns);
    p.sum_pump_batch_ns = p.sum_pump_batch_ns.saturating_add(p.cur_pump_batch_ns);
    p.cur_guest_calls = 0;
    p.cur_guest_cpu_ns = 0;
    p.cur_guest_cpu_wall_ns = 0;
    p.cur_guest_longest_ns = 0;
    p.cur_guest_longest_phase = 0;
    p.cur_pump_route_ns = 0;
    p.cur_pump_batch_ns = 0;
    p.last_wall_ns = wall;
    p.last_cpu_ns = cpu;
    p.last_runq_ns = runq;
    if core.tick_count % TICKS as u64 == 0 {
        tracing::debug!("tick phases (1m avg/max ms): {}", services.tick_profile.rollup(core.tick_count));
    }
    if let Some(msg) = crate::profiler::tick_nudge_on(core, worlds, players, services) {
        tracing::info!("{msg}");
    }
}

#[cold]
fn log_slow_tick_on(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
    wall: u64,
    cpu: u64,
    runq: u64,
) {
    let cur = services.tick_profile.cur;
    let mut dominant = (PHASES[0], 0u64);
    let mut sum = 0u64;
    let mut parts = String::new();
    let mut plugins = String::new();
    for &ph in PHASES {
        let v = cur[ph as usize % SLOTS];
        if is_nested(ph) {
            if v >= 1_000_000 {
                plugins = format!(" plugins {:.1};", v as f64 / 1e6);
            }
            continue;
        }
        sum += v;
        if v > dominant.1 {
            dominant = (ph, v);
        }
        if v >= 1_000_000 {
            parts += &format!(" {} {:.1};", crate::tick_phase::phase::name(ph), v as f64 / 1e6);
        }
    }
    let mut sections = String::new();
    for (ph, name) in crate::tick_phase::label::legend() {
        let v = cur[ph as usize % SLOTS];
        if v >= 1_000_000 {
            sections += &format!(" {name} {:.1};", v as f64 / 1e6);
        }
    }
    let unattributed = wall.saturating_sub(sum);
    let entities: usize = worlds.levels.iter().map(|l| l.entities.len()).sum();
    let chunks: usize = worlds.levels.iter().map(|l| l.world.chunks.len()).sum();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let suppressed;
    if services.tick_profile.last_warn_ms.abs_diff(now_ms) >= WARN_EVERY_MS {
        suppressed = std::mem::take(&mut services.tick_profile.warn_suppressed);
        services.tick_profile.last_warn_ms = now_ms;
    } else {
        services.tick_profile.warn_suppressed += 1;
        suppressed = u32::MAX;
    }
    let longest = services.game.as_deref().and_then(|g| g.longest_host_call());
    let imports_agg = services.game.as_deref().map(|g| g.tick_host_agg()).unwrap_or((0, 0));
    if suppressed != u32::MAX {
        #[cfg(target_os = "linux")]
        let cgroup_note = {
            let p = &mut services.tick_profile;
            let now = read_cgroup_cpu_stat(&mut p.cgroup_stat);
            cgroup_throttle_note(
                now.0.saturating_sub(p.cgroup0.0),
                now.1.saturating_sub(p.cgroup0.1),
            )
        };
        #[cfg(not(target_os = "linux"))]
        let cgroup_note = "";
        let guest = guest_note(&services.tick_profile, imports_agg);
        tracing::warn!(
            "slow tick {} {:.1} ms (cpu {:.1} runq {:.1} blocked {:.1}{cgroup_note}):{parts} unattributed {:.1};{} | players {} tracked {} entities {entities} chunks {chunks}{}{}{}{}",
            core.tick_count,
            wall as f64 / 1e6,
            cpu as f64 / 1e6,
            runq as f64 / 1e6,
            wall.saturating_sub(cpu + runq) as f64 / 1e6,
            unattributed as f64 / 1e6,
            if sections.is_empty() { String::new() } else { format!(" [game-hook:{sections}]") },
            players.players.len(),
            players.tracker.tracked.len(),
            if plugins.is_empty() { String::new() } else { format!(" [{plugins}]") },
            host_note(longest),
            guest,
            if suppressed == 0 { String::new() } else { format!(" (+{suppressed} suppressed)") },
        );
    }
    let mut phases: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    for (slot, &v) in cur.iter().enumerate() {
        if v >= 1_000_000 {
            phases.insert(crate::tick_phase::phase::name(slot as u8), v as f64 / 1e6);
        }
    }
    let spike = beichen_profiler::SpikeRec {
        tick: core.tick_count,
        wall_ms: wall as f64 / 1e6,
        cpu_ms: cpu as f64 / 1e6,
        runq_ms: runq as f64 / 1e6,
        blocked_ms: wall.saturating_sub(cpu + runq) as f64 / 1e6,
        dominant_phase: crate::tick_phase::phase::name(dominant.0),
        phases,
        players: players.players.len() as u32,
        entities: entities as u32,
        pending_io: worlds
            .levels
            .iter()
            .map(|l| l.world.io_backlog_len() + l.world.entity_loads_pending())
            .sum::<usize>() as u64,
        tree: None,
    };
    // `/profiler` session scope: while a session is live this tick also
    // lands in the session's own slowest/recent store (its Slowest-ticks
    // table plus mid-session reports/snapshots and `/profiler spikes`),
    // captured now so that store is unaffected by the live ring wrapping
    // below. The live ring keeps recording regardless — it backs
    // `/profiler spikes` when no session runs, and the WARN/counters in
    // this fn are session-independent.
    if let Some(session) = services.profiler.as_mut() {
        session.record_spike(&spike);
    }
    let p = &mut services.tick_profile;
    if p.spikes.len() == SPIKES {
        p.spikes.pop_front();
    }
    p.spikes.push_back(spike);
    let blocked = wall.saturating_sub(cpu + runq);
    let kind = if cpu * 10 >= wall * 7 {
        0
    } else if runq * 2 >= wall {
        1
    } else if blocked * 10 >= wall * 3 && blocked > runq {
        2
    } else {
        3
    };
    let p = &mut services.tick_profile;
    p.kind25[kind] += 1;
    if wall > OVER_NS {
        p.kind50[kind] += 1;
    }
    p.cpu_over25 += (cpu > SLOW_NS) as u32;
    p.cpu_over50 += (cpu > OVER_NS) as u32;
    p.cpu_max_ns = p.cpu_max_ns.max(cpu);
    let i = dominant.0 as usize % SLOTS;
    p.ticks_over25 += 1;
    p.slow25[i] += 1;
    if wall > OVER_NS {
        p.ticks_over50 += 1;
        p.slow50[i] += 1;
    }
    p.slow_max[i] = p.slow_max[i].max(wall);
    p.worst_ns = p.worst_ns.max(wall);
    if unattributed >= 5_000_000 {
        p.slow_unattributed += 1;
    }
}

pub fn phases_report_on(p: &Profile, tick_count: u64) -> String {
    let mut out = p.table(tick_count);
    let n = p.cpu_ticks.max(1) as f64;
    out += &format!("on-cpu per phase since boot over {} ticks (ms/tick):", p.cpu_ticks);
    let mut total = 0.0f64;
    for &ph in PHASES {
        if is_nested(ph) {
            continue;
        }
        let ms = p.sum_cpu[ph as usize % SLOTS] as f64 / n / 1e6;
        total += ms;
        out += &format!("\n  oncpu {:<20} {ms:.3}", crate::tick_phase::phase::name(ph));
    }
    out += &format!("\n  oncpu total-measured {total:.3}");
    out += &format!("\nblocked per phase since boot over {} ticks (wall - on-cpu - run-queue; ms):", p.cpu_ticks);
    for &ph in PHASES {
        if is_nested(ph) {
            continue;
        }
        let i = ph as usize % SLOTS;
        if p.max_blk[i] == 0 {
            continue;
        }
        out += &format!(
            "\n  blk {:<20} avg {:.3}  max {:.1}  ticks>25ms {}",
            crate::tick_phase::phase::name(ph),
            p.sum_blk[i] as f64 / n / 1e6,
            p.max_blk[i] as f64 / 1e6,
            p.over25_blk[i]
        );
    }
    out
}

fn host_note(longest: Option<(u64, &'static str)>) -> String {
    match longest {
        Some((ns, name)) if ns >= 1_000_000 => format!(" [host {name} {:.1} ms]", ns as f64 / 1e6),
        _ => String::new(),
    }
}

/// Slow-tick guest/import/pump attribution from the in-flight tick's
/// aggregates. Names are phases and import *classes* only (the longest
/// import's site name rides in [`host_note`]) — never player, plugin
/// payload, or packet data. Empty when nothing reached a millisecond.
/// `imports` is `(summed ns, windows)` from `GameHooks::tick_host_agg`:
/// complete while a profiler session runs, stall windows only otherwise.
fn guest_note(p: &Profile, imports: (u64, u64)) -> String {
    let mut out = String::new();
    if p.cur_guest_calls > 0 {
        let phase = match p.cur_guest_longest_phase {
            0 | crate::tick_phase::phase::PLUGINS => "tick".to_string(),
            ph => crate::tick_phase::phase::name(ph),
        };
        if p.cur_guest_cpu_wall_ns >= 1_000_000 {
            out += &format!(
                " [guest cpu {:.1}ms/{:.1}ms calls {} longest {:.1}ms in {}",
                p.cur_guest_cpu_ns as f64 / 1e6,
                p.cur_guest_cpu_wall_ns as f64 / 1e6,
                p.cur_guest_calls,
                p.cur_guest_longest_ns as f64 / 1e6,
                phase
            );
        } else {
            out += &format!(
                " [guest calls {} longest {:.1}ms in {}",
                p.cur_guest_calls,
                p.cur_guest_longest_ns as f64 / 1e6,
                phase
            );
        }
        if imports.0 >= 1_000_000 {
            out += &format!(" imports {:.1}ms/{}", imports.0 as f64 / 1e6, imports.1);
        }
        out += "]";
    }
    if p.cur_pump_route_ns >= 1_000_000 || p.cur_pump_batch_ns >= 1_000_000 {
        out += &format!(
            " [pump route {:.1}ms batch {:.1}ms]",
            p.cur_pump_route_ns as f64 / 1e6,
            p.cur_pump_batch_ns as f64 / 1e6
        );
    }
    out
}

#[cfg(test)]
mod tests {

    use super::*;

    /// The `plugins` row is a subset of the enclosing phase: `/tps phases`
    /// must report it without adding it to `total-measured` (the guest time
    /// already sits inside `events`/`player-tick`/`game-hook`), and a tick
    /// whose guest call dominates must not be binned under `plugins`.
    #[test]
    fn plugins_row_is_reported_but_not_summed() {
        let mut p = Profile::new(25);
        let tick = 1u64;
        let row = &mut p.ring[tick as usize % TICKS];
        row[crate::tick_phase::phase::EVENTS as usize % SLOTS] = 2_000_000;
        row[crate::tick_phase::phase::PLUGINS as usize % SLOTS] = 1_500_000;
        row[crate::tick_phase::phase::ENTITIES as usize % SLOTS] = 500_000;

        let (stats, total) = p.stats_all(tick, 100);
        let get = |ph: u8| stats.iter().find(|(p, _, _)| *p == ph).copied().expect("row present");
        assert_eq!(get(crate::tick_phase::phase::PLUGINS).1, 1.5, "the plugins row is reported");
        assert!(
            (total - 2.5).abs() < 1e-9,
            "total-measured is events + entities only, got {total}"
        );
        assert!(is_nested(crate::tick_phase::phase::PLUGINS));
        assert!(!is_nested(crate::tick_phase::phase::EVENTS), "ordinary phases stay additive");

        // The table prints the row (a reader must see the guest's share).
        let table = p.table(tick);
        assert!(table.contains("plugins"), "{table}");
    }

    // The stall watchdog reads a process-wide phase. Simulate a single
    // tick thread, even when the Rust test runner parallelizes these cases.
    static PHASE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A window measures wall time into the `plugins` slot and leaves the
    /// enclosing phase published again afterwards.
    #[test]
    fn plugin_window_measures_and_restores_phase() {
        let _phase_guard = PHASE_TEST.lock().unwrap();
        use crate::tick_phase::{current_phase, phase, set_phase};

        // Closes over a null server: the clock still runs, nothing is stored.
        let w = PluginWindow::new();
        assert_eq!(current_phase(), phase::PLUGINS, "the window publishes its phase");
        // SAFETY: a null server is the documented no-op.
        unsafe { w.close(std::ptr::null_mut()) };
        assert_eq!(current_phase(), 0, "null server: the previous phase (0) is restored");

        set_phase(phase::EVENTS);
        let w = PluginWindow::new();
        assert_eq!(current_phase(), phase::PLUGINS);
        // SAFETY: as above.
        unsafe { w.close(std::ptr::null_mut()) };
        assert_eq!(current_phase(), phase::EVENTS, "the enclosing phase comes back");
        set_phase(0);

        // Native time inside the window is subtracted from the guest total.
        let mut w = PluginWindow::new();
        w.native(|| std::thread::sleep(std::time::Duration::from_millis(20)));
        assert!(w.native_ns >= 20_000_000, "native section is measured");
        // SAFETY: as above.
        unsafe { w.close(std::ptr::null_mut()) };
    }

    /// The slow-tick note names the longest host call and its time, and says nothing for a call under a millisecond.
    #[test]
    fn slow_tick_note_names_the_longest_host_call() {
        assert_eq!(host_note(Some((749_100_000, "storage.append-file"))), " [host storage.append-file 749.1 ms]");
        assert_eq!(host_note(Some((999_999, "storage.read-file"))), "");
        assert_eq!(host_note(None), "");
    }

    /// A measured window (profiler session on) lands guest calls, thread
    /// CPU over its wall, and its enclosing phase as the longest window's
    /// source class.
    #[test]
    fn plugin_window_records_guest_aggregates_when_measured() {
        let _phase_guard = PHASE_TEST.lock().unwrap();
        use crate::tick_phase::{phase, set_phase};

        reset_guest_tick(true);
        set_phase(phase::EVENTS);
        let mut p = Profile::new(25);
        let w = PluginWindow::new();
        // Busy-wait (not sleep) so thread CPU actually accrues.
        let spin = std::time::Instant::now();
        while spin.elapsed() < std::time::Duration::from_millis(2) {
            std::hint::spin_loop();
        }
        // SAFETY: `p` outlives the call and is unaliased here.
        unsafe { w.close(&mut p) };
        set_phase(0);
        assert_eq!(p.cur_guest_calls, 1);
        assert!(p.cur_guest_cpu_wall_ns >= 2_000_000, "measured wall covers the window");
        assert!(p.cur_guest_cpu_ns > 0, "thread CPU was snapshotted");
        assert!(p.cur_guest_longest_ns >= 2_000_000);
        assert_eq!(p.cur_guest_longest_phase, phase::EVENTS, "source class is the enclosing phase");
        reset_guest_tick(false);
    }

    /// Below the screen and outside a session, windows still count calls
    /// and wall (the screen input) but pay no CPU snapshot; once the
    /// tick's guest wall passes the screen, later windows are measured.
    #[test]
    fn plugin_window_cpu_screen_arms_after_guest_wall() {
        let _phase_guard = PHASE_TEST.lock().unwrap();
        reset_guest_tick(false);
        let mut p = Profile::new(25);
        let w = PluginWindow::new();
        std::thread::sleep(std::time::Duration::from_millis(6));
        // SAFETY: `p` outlives the call and is unaliased here.
        unsafe { w.close(&mut p) };
        assert_eq!(p.cur_guest_calls, 1);
        assert_eq!(p.cur_guest_cpu_wall_ns, 0, "first window opened below the screen: unmeasured");
        let w = PluginWindow::new();
        std::thread::sleep(std::time::Duration::from_millis(1));
        // SAFETY: `p` outlives the call and is unaliased here.
        unsafe { w.close(&mut p) };
        assert_eq!(p.cur_guest_calls, 2);
        assert!(p.cur_guest_cpu_wall_ns >= 1_000_000, "second window opened past the screen: measured");
        reset_guest_tick(false);
    }

    /// `note_pump` accumulates the tick's route/batch segments, and the
    /// guest note renders cpu/imports/pump segments only past 1 ms —
    /// phase and import-class names only, never payloads.
    #[test]
    fn pump_notes_and_guest_note_render() {
        let mut p = Profile::new(25);
        assert_eq!(p.last_tick_split(), (0, 0, 0));
        assert_eq!(guest_note(&p, (0, 0)), "");
        p.note_pump(3_000_000, 2_000_000);
        p.note_pump(1_000_000, 500_000);
        assert_eq!(p.cur_pump_route_ns, 4_000_000);
        assert_eq!(p.cur_pump_batch_ns, 2_500_000);

        p.cur_guest_calls = 7;
        p.cur_guest_cpu_ns = 9_000_000;
        p.cur_guest_cpu_wall_ns = 12_000_000;
        p.cur_guest_longest_ns = 8_000_000;
        p.cur_guest_longest_phase = crate::tick_phase::phase::PLAYER_TICK;
        let note = guest_note(&p, (20_000_000, 42));
        assert!(note.contains("guest cpu 9.0ms/12.0ms calls 7"), "{note}");
        assert!(note.contains("longest 8.0ms in player-tick"), "{note}");
        assert!(note.contains("imports 20.0ms/42"), "{note}");
        assert!(note.contains("[pump route 4.0ms batch 2.5ms]"), "{note}");

        // Unmeasured guest work still reports calls + longest, no cpu split.
        p.cur_guest_cpu_wall_ns = 0;
        p.cur_pump_route_ns = 0;
        p.cur_pump_batch_ns = 0;
        let note = guest_note(&p, (0, 0));
        assert!(note.contains("guest calls 7 longest 8.0ms in player-tick"), "{note}");
        assert!(!note.contains("cpu"), "{note}");
        assert!(!note.contains("pump"), "{note}");
    }

    #[test]
    fn post_system_phases_are_named_and_in_phases_table() {
        use crate::tick_phase::phase;
        for (id, expected) in [
            (phase::REPLAY, "replay"),
            (phase::DEFERRED_COMMANDS, "deferred-commands"),
            (phase::NET_FLUSH, "net-flush"),
        ] {
            assert_eq!(phase::name(id), expected);
            assert!(PHASES.contains(&id), "PHASES must include {expected}");
            assert!(!is_nested(id), "{expected} must be additive");
        }
    }

    #[test]
    fn fold_phase_cpu_blk_only_counts_profiled_ticks() {
        use crate::tick_phase::phase;
        let mut p = Profile::new(25);
        // Simulate a profiled tick with 10ms wall, 7ms cpu, 1ms runq -> 2ms blocked.
        p.record_sample(phase::EVENTS, 10_000_000, 7_000_000);
        p.fold_phase_cpu_blk(1_000_000);
        assert_eq!(p.cpu_ticks, 1);
        assert!((p.cpu_avg(phase::EVENTS) - 7.0).abs() < 1e-6);
        assert!((p.blk_avg(phase::EVENTS) - 2.0).abs() < 1e-6);
        assert_eq!(p.max_blk[phase::EVENTS as usize], 2_000_000);
    }

    #[test]
    fn parse_cgroup_cpu_stat_and_format_note() {
        let sample = b"usage_usec 98765432\n\
user_usec 80000000\n\
system_usec 18765432\n\
nr_periods 1024\n\
nr_throttled 17\n\
throttled_usec 235200\n\
nr_bursts 0\n\
burst_usec 0\n";
        assert_eq!(parse_cgroup_cpu_stat(sample), (17, 235_200));
        assert_eq!(parse_cgroup_cpu_stat(b""), (0, 0));
        assert_eq!(parse_cgroup_cpu_stat(b"usage_usec 42\n"), (0, 0));
        assert_eq!(cgroup_throttle_note(0, 0), "");
        assert_eq!(cgroup_throttle_note(3, 235_200), " cgroup_throttled=235.2ms (+3)");
        assert_eq!(cgroup_throttle_note(1, 0), " cgroup_throttled=0.0ms (+1)");
    }

    #[test]
    fn functions_phase_is_tracked_and_skipped_when_frozen() {
        use crate::tick_phase::phase;
        assert!(PHASES.contains(&phase::FUNCTIONS), "functions phase must appear in reports");
        assert_eq!(phase::name(phase::FUNCTIONS), "functions");
        assert!(crate::tickrate::frozen_skips(phase::FUNCTIONS));
    }
}
