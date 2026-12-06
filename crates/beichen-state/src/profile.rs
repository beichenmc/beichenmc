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
    crate::tick_phase::phase::PLUGINS,
];

/// `on_tick` label sections are nested inside `GAME_HOOK` — their ids are
/// interned at runtime (`tick::label`), so `section_rows` lists them from
/// the label registry instead of a fixed table (see module docs).

/// Fixed-size phase profiler, always on `Server` (`crate::profile`).
pub struct Profile {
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
    /// Ring of the last 256 slow ticks for `/profiler spikes`.
    spikes: VecDeque<beichen_profiler::SpikeRec>,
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
        }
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

pub struct PluginWindow {
    t0: std::time::Instant,
    /// Phase published before the window opened (`0` between ticks).
    prev: u8,
    /// Wall time of native sections measured with [`Self::native`].
    native_ns: u64,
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
        Self { t0: std::time::Instant::now(), prev, native_ns: 0 }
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
        let slot = crate::tick_phase::phase::PLUGINS as usize % SLOTS;
        // SAFETY: caller's contract above.
        unsafe { (*profile).cur[slot] += ns.saturating_sub(self.native_ns) };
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
    p.t0 = Some(std::time::Instant::now());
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
    let mut rem_runq = runq;
    for i in 0..SLOTS {
        p.sum_cpu[i] += p.cur_cpu[i];
        let excess = p.cur[i].saturating_sub(p.cur_cpu[i]);
        let b = if rem_runq > 0 && !is_nested(i as u8) {
            let take = excess.min(rem_runq);
            rem_runq -= take;
            excess - take
        } else {
            excess
        };
        p.sum_blk[i] += b;
        p.max_blk[i] = p.max_blk[i].max(b);
        p.over25_blk[i] += (b > 25_000_000) as u32;
    }
    p.cur = [0; SLOTS];
    p.cur_cpu = [0; SLOTS];
    p.cpu_ticks += 1;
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
    if suppressed != u32::MAX {
        tracing::warn!(
            "slow tick {} {:.1} ms (cpu {:.1} runq {:.1} blocked {:.1}):{parts} unattributed {:.1};{} | players {} tracked {} entities {entities} chunks {chunks}{}{}{}",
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
            if suppressed == 0 { String::new() } else { format!(" (+{suppressed} suppressed)") },
        );
    }
    let mut phases: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    for (slot, &v) in cur.iter().enumerate() {
        if v >= 1_000_000 {
            phases.insert(crate::tick_phase::phase::name(slot as u8), v as f64 / 1e6);
        }
    }
    let p = &mut services.tick_profile;
    if p.spikes.len() == SPIKES {
        p.spikes.pop_front();
    }
    p.spikes.push_back(beichen_profiler::SpikeRec {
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
    });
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

    /// A window measures wall time into the `plugins` slot and leaves the
    /// enclosing phase published again afterwards.
    #[test]
    fn plugin_window_measures_and_restores_phase() {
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
}
