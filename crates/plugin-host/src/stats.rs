//! Per-plugin call statistics for the built-in profiler (`/profiler`).
//!
//! Replaces the `guest-counters` scaffolding: while a profiler session is
//! live (`PluginHost::set_profiling(true)`), every guest call adds its
//! wall time, guest CPU time and host-import time under its entry
//! (`event:<kind>`, `command:<label>`, `task`, `tab-complete`), and every
//! host-import call site in the server's `plugins/api` modules records its
//! elapsed time through [`Stats::import`]. `PluginHost::take_stats` drains
//! the table into the profile report.
//!
//! Off costs one atomic load per call: [`clock`] returns `None` and
//! [`Stats::import`]/the host's own record path bail before doing any work.
//!
//! The table is process-global (one `PluginHost` drives the tick thread);
//! `take_stats` drains it wholesale, so entries recorded since the last
//! drain all land in the report.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// Whether a profiler session is recording right now.
static PROFILING: AtomicBool = AtomicBool::new(false);

/// plugin name → its accumulated stats.
static TABLE: Mutex<Option<HashMap<String, PluginStats>>> = Mutex::new(None);

/// One plugin's accumulated statistics, as `PluginHost::take_stats`
/// returns it. All durations are nanoseconds.
#[derive(Clone, Debug, Default)]
pub struct PluginStats {
    /// Guest entry calls (`on-event`, `on-command`, `on-task`,
    /// `on-tab-complete`) while profiling was on.
    pub calls: u64,
    /// CPU time the guest itself burned (`CLOCK_THREAD_CPUTIME_ID` of the
    /// calling thread minus the measured host-import windows).
    pub guest_cpu_ns: u64,
    /// Wall time the guest call took minus the host-import windows.
    pub guest_wall_ns: u64,
    /// Wall time inside host imports (the windows `call_hook` measures).
    pub host_ns: u64,
    /// entry name (`event:<kind>`, `command:<label>`, `task`,
    /// `tab-complete`) → (calls, guest wall ns).
    pub by_entry: HashMap<String, (u64, u64)>,
    /// import name → (calls, host wall ns).
    pub by_import: HashMap<String, (u64, u64)>,
}

/// The recording flag — checked once per call (the whole off-path cost).
#[inline]
pub fn profiling() -> bool {
    PROFILING.load(Ordering::Relaxed)
}

/// Flip the recording flag (`PluginHost::set_profiling`).
pub(crate) fn set_profiling(on: bool) {
    PROFILING.store(on, Ordering::Relaxed);
    if on {
        // A new session starts with a clean table: leftovers of a previous
        // session (an uncancelled stop drains anyway) never pollute it.
        *TABLE.lock() = None;
    }
}

/// Drain the table into `(plugin name, stats)` pairs, load order sorted
/// by name for a deterministic report.
pub(crate) fn take() -> Vec<(String, PluginStats)> {
    let mut out: Vec<(String, PluginStats)> = TABLE
        .lock()
        .take()
        .unwrap_or_default()
        .into_iter()
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Clone the table without draining it — `data.json` snapshots and
/// mid-session `open`/`report` must not lose counts.
pub(crate) fn snapshot() -> Vec<(String, PluginStats)> {
    let mut out: Vec<(String, PluginStats)> = TABLE
        .lock()
        .clone()
        .unwrap_or_default()
        .into_iter()
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The wall clock for an import window, or `None` when profiling is off.
/// Returning `Option` keeps the off path at the single [`profiling`] load:
/// callers pass it straight to [`Stats::import`].
#[inline]
pub fn clock() -> Option<Instant> {
    profiling().then(Instant::now)
}

/// Record one guest entry call. Called by `PluginHost` after each guest
/// call returns (never on the trap path — a trapped call's times are
/// indistinguishable from its host time).
pub(crate) fn record_call(
    plugin: &str,
    entry: String,
    guest_cpu: Duration,
    guest_wall: Duration,
    host: Duration,
) {
    if !profiling() {
        return;
    }
    let mut table = TABLE.lock();
    let stats = table.get_or_insert_with(HashMap::new).entry(plugin.into()).or_default();
    stats.calls += 1;
    stats.guest_cpu_ns += guest_cpu.as_nanos() as u64;
    stats.guest_wall_ns += guest_wall.as_nanos() as u64;
    stats.host_ns += host.as_nanos() as u64;
    let e = stats.by_entry.entry(entry).or_default();
    e.0 += 1;
    e.1 += guest_wall.as_nanos() as u64;
}

/// Per-plugin handle the server context carries — `stats.import("name", t)`
/// at a host-import site records that import's elapsed time under the
/// plugin the context belongs to.
#[derive(Clone, Debug)]
pub struct Stats {
    plugin: String,
}

impl Stats {
    /// Handle bound to `plugin` (`ServerCtx::new`).
    pub fn new(plugin: impl Into<String>) -> Self {
        Self {
            plugin: plugin.into(),
        }
    }

    /// The plugin this handle records under.
    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    /// Record a host import's elapsed time. `started` comes from
    /// [`clock`] — `None` (profiling off) is a one-load no-op.
    #[inline]
    pub fn import(&self, name: &str, started: Option<Instant>) {
        import(&self.plugin, name, started);
    }
}

/// Record a host import's elapsed time under `plugin` — the free-function
/// form for host sites that know the plugin name without a [`Stats`]
/// handle (`ServerCtx.plugin`). `started` comes from [`clock`].
#[inline]
pub fn import(plugin: &str, name: &str, started: Option<Instant>) {
    let Some(t0) = started else { return };
    let elapsed = t0.elapsed();
    let mut table = TABLE.lock();
    let stats = table
        .get_or_insert_with(HashMap::new)
        .entry(plugin.into())
        .or_default();
    let e = stats.by_import.entry(name.into()).or_default();
    e.0 += 1;
    e.1 += elapsed.as_nanos() as u64;
}

thread_local! {
    /// The name the host import running now gave itself (`name_host_call`); empty when its site named nothing.
    static HOST_NAME: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
    /// The longest host window of the tick (since `reset_longest_host`) and the import that ran in it.
    static LONGEST_HOST: std::cell::Cell<(Duration, &'static str)> = const { std::cell::Cell::new((Duration::ZERO, "")) };
    /// Aggregate host-import wall time of the tick (since `reset_longest_host`):
    /// summed ns and window count over every [`record_host_window`] fold — the
    /// call-hook windows while a profiler session runs, plus the epoch
    /// callback's ≥20 ms stall windows otherwise. Two cell adds per recorded
    /// window; nothing is recorded on the unprofiled hot path beyond the
    /// stall detector that already existed.
    static TICK_HOST_SUM: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    /// Host wall time credited by CPU-bound synchronous host imports via
    /// [`run_host_budget_exempt`] while `!profiling()` (so `store.call_hook` is
    /// not attached). Drained into `StoreData::host_wall` inside
    /// `epoch_deadline_callback` and `record_entry`.
    static PENDING_HOST_WALL: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    /// Nesting guard for [`run_host_budget_exempt`] so nested exempt calls do
    /// not double-count elapsed time.
    static HOST_EXEMPT_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Name the host import that is running, for the slow-tick attribution: a host call site calls this first thing. One thread-local
/// store; the name is read when the call's window closes (`record_host_window`).
#[inline]
pub fn name_host_call(name: &'static str) {
    HOST_NAME.with(|n| n.set(name));
}

/// Whether the current thread has a named host call active (zero syscalls).
#[inline]
pub(crate) fn has_host_name() -> bool {
    HOST_NAME.with(|n| !n.get().is_empty())
}

/// Clear any stale named host call before starting a fresh guest call window.
#[inline]
pub(crate) fn clear_host_name() {
    HOST_NAME.with(|n| n.set(""));
}

/// Clear any unconsumed exempt host-import time before starting a fresh guest call.
#[inline]
pub(crate) fn clear_pending_host_wall() {
    PENDING_HOST_WALL.with(|p| p.set(Duration::ZERO));
    HOST_EXEMPT_DEPTH.with(|d| d.set(0));
}

/// Drain host-import wall time accumulated since the last check (outside `call_hook`).
#[inline]
pub(crate) fn take_pending_host_wall() -> Duration {
    PENDING_HOST_WALL.with(|p| p.replace(Duration::ZERO))
}

/// Run a synchronous, CPU-bound host import (such as `world.replace-blocks`)
/// outside the guest's CPU/wall call budget even when `/profiler` is off and
/// Wasmtime's `call_hook` is not attached.
///
/// When `/profiler` is active, `call_hook` already measures the outermost host
/// window, so this only sets the import name for attribution (no double count).
/// Nested calls share the outermost frame.
pub fn run_host_budget_exempt<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    name_host_call(name);
    if profiling() {
        return f();
    }
    let depth = HOST_EXEMPT_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur.saturating_add(1));
        cur
    });
    struct Guard {
        started: Option<Instant>,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            HOST_EXEMPT_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
            if let Some(t0) = self.started {
                let elapsed = t0.elapsed();
                if !profiling() {
                    PENDING_HOST_WALL.with(|p| p.set(p.get().saturating_add(elapsed)));
                }
                if elapsed >= Duration::from_millis(20) {
                    record_host_window(elapsed);
                }
            }
        }
    }
    let _guard = Guard {
        started: (depth == 0).then(Instant::now),
    };
    f()
}

/// Fold a finished host window into the tick's longest one and its
/// aggregate sum. The store's call hook calls it when control returns to
/// the guest, and the window's name is whatever `name_host_call` set
/// during it.
#[inline]
pub(crate) fn record_host_window(elapsed: Duration) {
    let name = HOST_NAME.with(|n| n.replace(""));
    LONGEST_HOST.with(|l| {
        if elapsed > l.get().0 {
            l.set((elapsed, if name.is_empty() { "host import" } else { name }));
        }
    });
    TICK_HOST_SUM.with(|s| {
        let (ns, calls) = s.get();
        s.set((ns.saturating_add(elapsed.as_nanos() as u64), calls.saturating_add(1)));
    });
}

/// Aggregate host-import time of the current tick: (summed ns, windows
/// recorded) since the last [`reset_longest_host`]. While a profiler
/// session runs this is every outermost host-import window; otherwise it
/// holds only the epoch callback's stall windows (≥20 ms), so a nonzero
/// value outside a session means "a blocking import stalled the tick",
/// not a complete total.
pub fn tick_host_agg() -> (u64, u64) {
    TICK_HOST_SUM.with(|s| s.get())
}

/// The longest host window since the last [`reset_longest_host`] on this thread, with its import's name, or `None` when none ran.
pub fn longest_host_call() -> Option<(Duration, &'static str)> {
    LONGEST_HOST.with(|l| {
        let (elapsed, name) = l.get();
        (elapsed > Duration::ZERO).then_some((elapsed, name))
    })
}

/// Start a new tick's window: forget the previous longest host window and
/// the aggregate host-import sum on this thread.
pub fn reset_longest_host() {
    LONGEST_HOST.with(|l| l.set((Duration::ZERO, "")));
    TICK_HOST_SUM.with(|s| s.set((0, 0)));
}

#[cfg(test)]
mod longest_host_tests {
    use super::*;

    /// The longest window of a tick keeps the name its site gave it; a later shorter window does not replace it, and a window whose site
    /// named nothing reports as `host import`. A reset forgets the tick.
    #[test]
    fn longest_window_keeps_the_name_of_the_slow_import() {
        reset_longest_host();
        assert!(longest_host_call().is_none(), "no window, no longest call");
        name_host_call("storage.append-file");
        record_host_window(Duration::from_millis(40));
        name_host_call("storage.read-file");
        record_host_window(Duration::from_millis(10));
        let (elapsed, name) = longest_host_call().expect("two windows ran");
        assert_eq!(name, "storage.append-file");
        assert!(elapsed >= Duration::from_millis(40));
        record_host_window(Duration::from_millis(60));
        assert_eq!(longest_host_call().map(|(_, n)| n), Some("host import"), "an unnamed site reports as a host import");
        reset_longest_host();
        assert!(longest_host_call().is_none(), "a reset forgets the tick");
    }

    /// The tick aggregate sums every recorded window (named or not) and a
    /// reset zeroes it with the longest window — the slow-tick line reads
    /// the pair to tell one blocking import from many small ones.
    #[test]
    fn tick_aggregate_sums_windows_and_resets() {
        reset_longest_host();
        assert_eq!(tick_host_agg(), (0, 0));
        name_host_call("storage.append-file");
        record_host_window(Duration::from_millis(40));
        record_host_window(Duration::from_millis(10));
        let (ns, calls) = tick_host_agg();
        assert_eq!(calls, 2);
        assert!(ns >= 50_000_000, "40ms + 10ms summed, got {ns}");
        reset_longest_host();
        assert_eq!(tick_host_agg(), (0, 0), "a reset forgets the aggregate too");
    }

    #[test]
    fn host_budget_exempt_credits_outermost_only_and_clears() {
        clear_pending_host_wall();
        set_profiling(false);
        let out = run_host_budget_exempt("world.replace-blocks", || {
            run_host_budget_exempt("world.fill", || {
                std::thread::sleep(Duration::from_millis(5));
                42
            })
        });
        assert_eq!(out, 42);
        let credited = take_pending_host_wall();
        assert!(credited >= Duration::from_millis(4), "credited={credited:?}");
        assert!(credited < Duration::from_millis(500), "no double-count: {credited:?}");
        assert_eq!(take_pending_host_wall(), Duration::ZERO, "drain zeroes pending wall");

        set_profiling(true);
        let _ = run_host_budget_exempt("world.replace-blocks", || {
            std::thread::sleep(Duration::from_millis(2));
        });
        set_profiling(false);
        assert_eq!(take_pending_host_wall(), Duration::ZERO, "profiling mode uses call_hook instead");

        run_host_budget_exempt("world.replace-blocks", || {});
        clear_pending_host_wall();
        assert_eq!(take_pending_host_wall(), Duration::ZERO, "arm clears pending wall");
    }
}
