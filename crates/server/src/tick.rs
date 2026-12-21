//! The 20 TPS tick loop — `MinecraftServer.runServer`'s spin loop, minus
//! the Java scheduler. Runs on a dedicated OS thread (it owns `Server`, so
//! nothing here is async); the connection tasks and RCON live on tokio.
//!
//! Pacing: vanilla sleeps `nextTick - now` between iterations
//! (`MinecraftServer.runServer` busy-waits on `nextTickTimeNanos`). We do
//! the same against a monotonic 50 ms interval and log a warning when the
//! tick overruns (`MinecraftServer` "Can't keep up!" equivalent).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use beichen_state::tick_phase::{
    TICK, clear_inbound, clear_work, counts_detail, current_phase, label, now_ms, phase,
    publish_counts, sampler_tags, set_inbound, set_phase, set_phase_only, set_pos, set_tick_no,
    set_work, stall_detail, tick_begin, tick_end, tick_start_ms, work,
};

use crate::features::{SystemEntry, SystemId};
use crate::hooks::HostOps;
use crate::server::Server;

/// Dispatch a built-in or custom [`SystemId`] against `server`.
#[inline]
pub fn dispatch_system(server: &mut Server, id: SystemId) {
    server.dispatch_system(id);
}

/// Spawn the watchdog daemon (vanilla `ServerWatchdog` thread). Runs until
/// `stopping` is set. `max_tick` is the halt bound (`max-tick-time`): a tick
/// running longer exits the process non-zero; `None` disables the halt.
fn spawn_watchdog(stopping: Arc<AtomicBool>, max_tick: Option<Duration>) {
    const SLOW_ONE_SHOT: Duration = Duration::from_secs(1);
    const WARN_AFTER: Duration = Duration::from_secs(2);
    const REPEAT: Duration = Duration::from_secs(5);
    std::thread::Builder::new()
        .name("tick-watchdog".into())
        .spawn(move || {
            let mut last_warn: Option<Instant> = None;
            let mut slow_logged = false;
            let mut stack_tick = 0;
            while !stopping.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                let start = tick_start_ms();
                if start == 0 {
                    last_warn = None;
                    slow_logged = false;
                    continue;
                }
                let elapsed = Duration::from_millis(now_ms().saturating_sub(start));
                // One-shot when a tick crosses 1 s: the probe names the
                // section running *now*, before the 5 s-repeat warnings below
                // can observe the tick having moved on to another phase.
                if elapsed >= SLOW_ONE_SHOT && !slow_logged {
                    slow_logged = true;
                    tracing::warn!(
                        "tick slow: single tick over {} ms ({})",
                        elapsed.as_millis(),
                        stall_detail()
                    );
                }
                // `ServerWatchdog.run` (`ServerWatchdog`, 26.2): past the bound
                // the tick is considered crashed and the process is halted. Nothing is saved
                // here: the wedged tick thread still owns `Server`, so this thread cannot
                // touch it safely. 26.2 only reworks `createWatchdogCrashReport`
                // (`ServerWatchdog`): thread dump via `Util.dumpThreadInfo()`,
                // sorted by the new `THREAD_INFO_COMPARATOR` (daemon, state, name), message
                // embedded in the `Error` name — crash-report text only; no Rust thread-dump
                // analogue exists, and `stall_detail()` below is the diagnostic substitute.
                if let Some(max) = max_tick.filter(|max| elapsed >= *max) {
                    // The queued file writes get two seconds to land: a death save or a win's removal still in the writer is what a restart
                    // resumes from. What has not landed by then is lost with the process, and the count says how much.
                    if let Err(e) = beichen_world::fswriter::drain_for(Duration::from_secs(2)) {
                        eprintln!("tick watchdog: {e}; {} queued file jobs dropped at the halt", beichen_world::fswriter::queued_jobs());
                    }
                    // Written straight to stderr, and the queued log lines are flushed first: the process exits right after, and a line
                    // left in the log queue is lost (review M5: the lines that explain the halt must survive it).
                    crate::fswriter::drain_logs(Duration::from_secs(2));
                    eprintln!(
                        "tick watchdog: single tick stuck for {} ms (max-tick-time {} ms; {}); halting",
                        elapsed.as_millis(),
                        max.as_millis(),
                        stall_detail()
                    );
                    eprintln!("considering the tick crashed; exiting non-zero without a save");
                    std::process::exit(1);
                }
                if elapsed < WARN_AFTER {
                    last_warn = None;
                    continue;
                }
                if last_warn.is_some_and(|t| t.elapsed() < REPEAT) {
                    continue;
                }
                last_warn = Some(Instant::now());
                tracing::warn!(
                    "tick watchdog: single tick stuck for {} ms ({})",
                    elapsed.as_millis(),
                    stall_detail()
                );
                #[cfg(feature = "signal-profiler")]
                if stack_tick != start {
                    stack_tick = start;
                    // Never symbolize on the tick thread or delay the watchdog's
                    // halt deadline. One diagnostic worker per stalled tick.
                    let _ = std::thread::Builder::new().name("tick-stall-stack".into()).spawn(move || {
                        match beichen_profiler::capture_tick_stack() {
                            Ok(frames) => {
                                let stack = frames.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join("\n  ");
                                tracing::warn!("tick watchdog stack (tick start {start} ms):\n  {stack}");
                            }
                            Err(error) => tracing::warn!(%error, "tick watchdog stack unavailable"),
                        }
                    });
                }
                #[cfg(not(feature = "signal-profiler"))]
                let _ = &mut stack_tick;
            }
        })
        .expect("spawn tick-watchdog");
}

/// Debug-only fault injection for the tick fault path (CI checks; not
/// reachable from the network or the console). `BEICHEN_DEBUG_TICK_FAULT=panic@N`
/// panics inside the tick thread at tick N; `stall@N` blocks it forever. Read
/// once at boot; unset registers nothing.
const DEBUG_FAULT_ENV: &str = "BEICHEN_DEBUG_TICK_FAULT";
static DEBUG_FAULT_TICK: AtomicU64 = AtomicU64::new(0);
static DEBUG_FAULT_STALL: AtomicBool = AtomicBool::new(false);

fn debug_fault_from_env() -> Option<SystemEntry> {
    let spec = std::env::var(DEBUG_FAULT_ENV).ok()?;
    let parsed = spec.split_once('@').and_then(|(kind, tick)| {
        let stall = match kind {
            "panic" => false,
            "stall" => true,
            _ => return None,
        };
        Some((stall, tick.parse::<u64>().ok()?))
    });
    let Some((stall, tick)) = parsed else {
        tracing::error!("{DEBUG_FAULT_ENV}={spec:?} is not panic@<tick> or stall@<tick>; ignored");
        return None;
    };
    DEBUG_FAULT_TICK.store(tick, Ordering::Relaxed);
    DEBUG_FAULT_STALL.store(stall, Ordering::Relaxed);
    tracing::warn!("debug tick fault armed: {spec}");
    Some(SystemEntry { phase: phase::EVENTS, id: SystemId::Custom(debug_fault_tick) })
}

fn debug_fault_tick(host: &mut dyn HostOps) {
    let tc = host.core().tick_count;
    if tc != DEBUG_FAULT_TICK.load(Ordering::Relaxed) {
        return;
    }
    if DEBUG_FAULT_STALL.load(Ordering::Relaxed) {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    panic!("debug tick fault: forced panic at tick {tc}");
}

/// Tick-thread entry (`main`): installs the configured mode, arms the watchdog
/// and ticks until `stopping`. Returns the server after a clean stop. A tick
/// panic does not return: [`fail_stop`] logs it, makes a bounded save attempt
/// and exits the process non-zero.
pub fn run(mut server: Server) -> Server {
    // Install the configured game mode (a profile's wasm guests load here).
    crate::boot_plugins::install(&mut server);
    // Load Bukkit/Paper `commands.yml` aliases after plugins register theirs.
    server.load_command_aliases();
    run_with_plugins_installed(server)
}

/// Tick-thread entry when plugins and command aliases were already installed
/// ahead of time (used by hot-restart takeover so `adopt_hot_players` sees
/// plugin commands and scoreboards before Tick 1).
pub fn run_with_plugins_installed(mut server: Server) -> Server {
    spawn_update_checker(&server);
    tracing::info!("tick thread started");
    if let Some(fault) = debug_fault_from_env() {
        server.core.systems.insert(0, fault);
    }
    let max_tick = (server.core.config.max_tick_time_ms > 0)
        .then(|| Duration::from_millis(server.core.config.max_tick_time_ms));
    spawn_watchdog(server.core.stopping.clone(), max_tick);
    match run_loop(&mut server) {
        Ok(()) => {
            if server.core.handoff_armed.load(Ordering::Acquire) {
                tracing::info!(
                    "tick thread paused after {} ticks for zero-drop hot-restart handoff",
                    server.core.tick_count
                );
                crate::hot_restart::prepare_for_handoff_quiesce(&mut server);
                // Keep `net.cancel` clear so `main` sees the handoff quiesce path rather than a normal stop.
                return server;
            }
            tracing::info!("tick thread stopped after {} ticks", server.core.tick_count);
            // Ensure the network listeners always wake even if `stopping` was
            // flipped directly without calling `Server::request_stop`.
            server.services.net.cancel.cancel();
            server
        }
        Err(fault) => fail_stop(server, fault),
    }
}

/// Non-blocking background update checker: polls the single `versions.json` manifest
/// on boot and periodically, logging available core/plugin updates to console and
/// populating `server.services.updates` for OP join notices.
fn spawn_update_checker(server: &Server) {
    let cfg = &server.core.config.update_check;
    if !cfg.enabled || server.core.config.settings_file.is_none() {
        return;
    }
    if matches!(
        std::env::var("BEICHEN_DISABLE_UPDATE_CHECK").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    ) {
        return;
    }
    let url = cfg.url.clone();
    let interval_secs = cfg.interval_secs.max(300);
    let stopping = server.core.stopping.clone();
    let updates_state = server.services.updates.clone();
    let installed_modules = vec![("beichenmc".to_string(), env!("CARGO_PKG_VERSION").to_string())];
    let installed_plugins = server
        .services
        .game
        .as_deref()
        .map(|g| g.loaded_plugin_versions())
        .unwrap_or_default();

    let _ = std::thread::Builder::new()
        .name("update-checker".into())
        .spawn(move || {
            let mut last_logged = Vec::new();
            loop {
                let fetched = match beichen_fault::recoverable(|| {
                    crate::boot_plugins::fetch_update_manifest(&url, 5)
                }) {
                    Ok(body) => body,
                    Err(panic_msg) => {
                        tracing::warn!("update-checker panicked while fetching manifest: {panic_msg}");
                        None
                    }
                };
                if let Some(body) = fetched
                    && let Ok(manifest) =
                        serde_json::from_str::<beichen_state::update_check::VersionsManifest>(&body)
                {
                    let found = beichen_state::update_check::diff_updates(
                        &manifest,
                        &installed_modules,
                        &installed_plugins,
                    );
                    if found != last_logged {
                        for line in beichen_state::update_check::format_console_lines(&found) {
                            tracing::info!("{line}");
                        }
                        last_logged = found.clone();
                    }
                    updates_state.set(found);
                }
                let steps = (interval_secs / 5).max(1);
                for _ in 0..steps {
                    if stopping.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        });
}

/// A panic that ended the tick loop: the tick that was in flight, the phase
/// it was in, and the panic message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickPanic {
    /// `Server::tick_count` of the tick that panicked.
    pub tick: u64,
    /// `phase::name` of the section that was running.
    pub phase: String,
    /// The panic message (string payloads; a placeholder otherwise).
    pub message: String,
}
/// The pacing loop until `server.stopping`. A panic in any tick section is
/// caught at the recovery boundary here and returned as [`TickPanic`], so the
/// caller still owns the `Server` for the bounded drain. A panic outside
/// this boundary aborts the process (`beichen-fault`'s panic hook).
pub fn run_loop(server: &mut Server) -> Result<(), TickPanic> {
    beichen_fault::recoverable(|| pace_loop(server)).and_then(|result| result).map_err(|message| {
        let phase_name = phase::name(current_phase());
        // The panicked tick never reached `tick_end`: clear the stall probe
        // so the watchdog stays quiet during the drain, and stop it.
        tick_end();
        server.core.stopping.store(true, Ordering::Relaxed);
        // Restore ownership for callers that inspect the failed server.
        // The process fault path itself never re-enters the guest.
        server.services.game.adopt_parked();
        TickPanic { tick: server.core.tick_count, phase: phase_name, message }
    })
}

/// Completed loop iterations, including frozen ticks. The supervisor samples
/// this without taking a server lock or relying on the network runtime.
pub fn tick_progress_counter() -> &'static AtomicU64 {
    static PROGRESS: AtomicU64 = AtomicU64::new(0);
    &PROGRESS
}

fn checkpoint_interval() -> u64 {
    std::env::var("BEICHEN_CHECKPOINT_TICKS").ok()
        .map(|s| s.parse::<u64>().expect("BEICHEN_CHECKPOINT_TICKS must be an unsigned tick count"))
        .unwrap_or(0)
}

fn pace_loop(server: &mut Server) -> Result<(), String> {
    let interval = checkpoint_interval();
    let journal = (interval != 0).then(|| {
        beichen_world::checkpoint::Journal::new(server.core.config.world_dir.as_path())
    });
    let mut next = Instant::now();
    let mut checkpoint_pending = false;
    const RATE_WINDOW_TICKS: u64 = 100;
    let mut rate_window_start = next;
    let mut rate_window_ticks: u64 = 0;
    let mut rate_window_pace = server.core.tickrate.pace();
    while !server.core.stopping.load(Ordering::Relaxed)
        && !server.core.handoff_armed.load(Ordering::Acquire)
    {
        // `MinecraftServer.runServer` (`MinecraftServer`): a sprint
        // tick (only while `tickRateManager.isSprinting()`) runs with a zero
        // wait and its own clock; every other tick waits
        // `tickRateManager.nanosecondsPerTick()`, which is the historical 50 ms
        // at the default 20 TPS.
        if journal.as_ref().is_some_and(|j| j.failed()) {
            return Err("checkpoint writer failed; preserving committed journal for recovery".into());
        }
        let sprinting = server.core.tickrate.is_sprinting() && crate::tickrate::sprint_this_tick(server);
        // A sprint tick re-anchors its own clock; that read is the tick start.
        let t0 = if sprinting {
            next = Instant::now();
            next
        } else {
            Instant::now()
        };
        tick_begin();
        set_phase(phase::EVENTS);
        let batch = beichen_world::checkpoint::TickBatch::begin(journal.as_ref());
        let tick = server.core.tick_count;
        server.tick();
        if let Some(writer) = &journal && tick != server.core.tick_count {
            checkpoint_pending |= server.core.tick_count.is_multiple_of(interval);
            if checkpoint_pending && writer.can_snapshot() {
                checkpoint_pending = server.checkpoint_dirty();
            }
        }
        batch.commit();
        tick_end();
        tick_progress_counter().fetch_add(1, Ordering::Relaxed);
        if sprinting {
            // `MinecraftServer`: the sprint clock closes after the
            // tick's wait, which a sprint tick does not have.
            server.core.tickrate.end_tick_work();
            server.core.stats.push(t0.elapsed().as_nanos() as u64);
            rate_window_start = Instant::now();
            rate_window_ticks = 0;
            continue;
        }
        let tick_dur = t0.elapsed();
        server.core.stats.push(tick_dur.as_nanos() as u64);
        let pace = server.core.tickrate.pace();
        next += pace;
        // The instant `elapsed()` just read, without a second clock read.
        let now = t0 + tick_dur;
        if pace != rate_window_pace {
            rate_window_pace = pace;
            rate_window_start = now;
            rate_window_ticks = 0;
        } else {
            rate_window_ticks += 1;
            if rate_window_ticks >= RATE_WINDOW_TICKS {
                let elapsed = now.saturating_duration_since(rate_window_start);
                let expected = pace.saturating_mul(rate_window_ticks as u32);
                if elapsed > expected + Duration::from_millis(500) {
                    let lost = elapsed - expected;
                    let tps = if elapsed.is_zero() {
                        0.0
                    } else {
                        rate_window_ticks as f64 / elapsed.as_secs_f64()
                    };
                    let (wall_ns, cpu_ns, runq_ns) = server.services.tick_profile.last_tick_split();
                    tracing::warn!(
                        "tick rate behind: {} ticks in {:.0} ms ({:.1} TPS, lost {:.0} ms; last tick wall {:.1} ms cpu {:.1} runq {:.1} blocked {:.1})",
                        rate_window_ticks,
                        elapsed.as_secs_f64() * 1e3,
                        tps,
                        lost.as_secs_f64() * 1e3,
                        wall_ns as f64 / 1e6,
                        cpu_ns as f64 / 1e6,
                        runq_ns as f64 / 1e6,
                        wall_ns.saturating_sub(cpu_ns + runq_ns) as f64 / 1e6,
                    );
                }
                rate_window_start = now;
                rate_window_ticks = 0;
            }
        }
        if now < next {
            server.wait_until_next_tick(next);
        } else {
            // Overrun: keep `next` anchored (no catch-up burst).
            let behind = now - next;
            next = now;
            if behind > Duration::from_millis(500) && server.core.tick_count % 20 == 0 {
                // Wall vs on-CPU vs runqueue of the last finished tick: a
                // behind-schedule warn whose split is mostly runqueue is
                // host contention, not tick work (the slow-tick line in
                // `finish_tick` carries the same split per slow tick).
                let (wall_ns, cpu_ns, runq_ns) = server.services.tick_profile.last_tick_split();
                tracing::warn!(
                    "tick running behind by {} ms (last tick wall {:.1} ms cpu {:.1} runq {:.1} blocked {:.1})",
                    behind.as_millis(),
                    wall_ns as f64 / 1e6,
                    cpu_ns as f64 / 1e6,
                    runq_ns as f64 / 1e6,
                    wall_ns.saturating_sub(cpu_ns + runq_ns) as f64 / 1e6,
                );
            }
        }
    }
    // A final published batch may still be applying when the stop or
    // handoff signal arrives. Never start the next writer on top of it.
    if let Some(journal) = journal
        && (!beichen_world::fswriter::drain() || journal.failed())
    {
        return Err("could not finish the last checkpoint before shutdown".into());
    }
    Ok(())
}

/// Bounded wait for previously published writes after a tick panic.
const FAULT_DRAIN_BUDGET: Duration = Duration::from_secs(20);

/// Only previously published snapshots may reach storage after a fault.
/// Never call `save_all` or re-enter guest code on a half-mutated tick.
fn fail_stop(server: Server, fault: TickPanic) -> ! {
    tracing::error!(
        "tick thread panicked in phase {} at tick {} ({}): {}",
        fault.phase,
        fault.tick,
        beichen_fault::take_panic_site().as_deref().unwrap_or("unknown location"),
        fault.message
    );
    tracing::error!(
        "draining committed writes (budget {} s), then exiting non-zero",
        FAULT_DRAIN_BUDGET.as_secs()
    );
    match run_bounded("fault-drain", FAULT_DRAIN_BUDGET, move || drain_after_fault(server)) {
        Bounded::Done => tracing::error!("fault drain finished"),
        Bounded::Panicked(msg) => tracing::error!("fault drain panicked: {msg}"),
        Bounded::TimedOut => tracing::error!(
            "fault drain still running after {} s; abandoning it",
            FAULT_DRAIN_BUDGET.as_secs()
        ),
        Bounded::NotStarted => tracing::error!("could not start the fault drain thread"),
    }
    // The queued log lines (the save outcome above) are written before the process ends; a bounded wait, since stdout may be stuck.
    crate::fswriter::drain_logs(Duration::from_secs(2));
    std::process::exit(1)
}

/// Outcome of [`run_bounded`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bounded {
    Done,
    Panicked(String),
    TimedOut,
    NotStarted,
}

/// Run `f` on a named thread and wait at most `budget` for it. A panic in `f`
/// is caught and reported. On timeout the thread keeps running; the caller
/// exits the process, which reaps it.
pub fn run_bounded<F>(name: &str, budget: Duration, f: F) -> Bounded
where
    F: FnOnce() + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<Result<(), String>>();
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = tx.send(beichen_fault::recoverable(f));
    });
    if spawned.is_err() {
        return Bounded::NotStarted;
    }
    match rx.recv_timeout(budget) {
        Ok(Ok(())) => Bounded::Done,
        Ok(Err(msg)) => Bounded::Panicked(msg),
        Err(RecvTimeoutError::Timeout) => Bounded::TimedOut,
        Err(RecvTimeoutError::Disconnected) => {
            Bounded::Panicked("thread exited without reporting".into())
        }
    }
}

/// Run `/pregen` and mode shutdown with live players. Consuming the mode here lets guests
/// flush or close their own menus during `on_disable`; they cannot get quit or menu-close
/// events from the subsequent host removal. Native modes also finish in `on_shutdown`.
/// A panic in either hook is contained so the stop can keep going.
pub(crate) fn run_stop_hooks(server: &mut Server) {
    // A panic caught anywhere else (a hook `recoverable` contains, a command) may
    // have left the game parked instead of in the slot; the stop still runs it.
    server.services.game.adopt_parked();
    // `/pregen` tasks: each running one is saved unfinished, so it resumes after the next boot.
    if let Err(msg) = beichen_fault::recoverable(|| crate::command::pregen_cmds::on_shutdown(server)) {
        tracing::error!("pregen shutdown panicked; the stop carries on: {msg}");
    }
    if let Some(mut game) = server.services.game.take().into_inner()
        && let Err(msg) = beichen_fault::recoverable(|| game.on_shutdown(server))
    {
        tracing::error!("mode shutdown panicked; the stop carries on: {msg}");
    }
}

/// Paper clean stop: disable plugins, save and remove players, then flush the resulting drops
/// with the world. Vanilla 26.3 can miss the removal on stop: channel close is asynchronous
/// (`ServerCommonPacketListenerImpl`,
/// `Connection`).
pub fn save_on_stop(server: &mut Server) {
    let journal = (checkpoint_interval() != 0).then(|| {
        beichen_world::checkpoint::Journal::new(server.core.config.world_dir.as_path())
    });
    let cut = journal.as_ref().map(|j| (j.as_ref(), beichen_world::checkpoint::TickBatch::begin_shutdown(j)));
    run_stop_hooks(server);
    server.set_listen_mask(crate::gameplay::EventMask::EMPTY);
    server.set_native_listen_mask(crate::gameplay::EventMask::EMPTY);
    server.save_all_on_stop(cut);
}

fn drain_after_fault(mut server: Server) {
    for l in server.worlds.levels.drain(..) {
        l.world.io.shutdown();
    }
    beichen_world::fswriter::drain();
}

/// Stop: [`save_on_stop`], then every level's region I/O pool (`shutdown` consumes it) and a final fs-writer drain, so every
/// queued file write has landed when this returns.
pub fn close_world(mut server: Server) {
    save_on_stop(&mut server);
    for l in server.worlds.levels.drain(..) {
        l.world.io.shutdown();
    }
    beichen_world::fswriter::drain();
}

/// One tick without pacing — the same `tick_begin`/`tick`/`tick_end`/
/// `stats.push` sequence as [`pace_loop`]'s loop body, for the in-process test
/// harness (`beichen-testkit`) which drives ticks synchronously instead
/// of sleeping on the 50 ms cadence. Mode install stays the harness's job
/// (it owns `Server` from `Server::new`).
#[doc(hidden)]
pub fn tick_once(server: &mut Server) {
    let t0 = Instant::now();
    tick_begin();
    set_phase(phase::EVENTS);
    server.tick();
    tick_end();
    server.core.stats.push(t0.elapsed().as_nanos() as u64);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stall line must name the phase, the sub-phase work and the
    /// tick-start counts, so a wedged tick's log identifies the hot loop
    /// without a debugger (the wave9 gate stall named only `entities`, which
    /// covers three systems and the whole entity loop). One test owns the
    /// process-global probes — there is no parallel user in this binary.
    #[test]
    fn stall_detail_names_work_and_counts() {
        set_phase(phase::ENTITIES);
        set_work(work::ENTITY_TICK, 295);
        publish_counts(4, 123, 512, 3);
        let d = stall_detail();
        assert!(d.contains("phase entities"), "{d}");
        assert!(d.contains("work entity-tick id 295"), "{d}");
        assert!(d.contains("4 players, 123 entities, 512 chunks, 3 pending io"), "{d}");
        // `set_phase` clears work so a stale probe cannot outlive its section.
        set_phase(phase::HEALTH);
        let d = stall_detail();
        assert!(!d.contains("work "), "{d}");
        assert!(d.contains("phase health"), "{d}");
        assert_eq!(work::name(work::SPAWN_DRAIN), "spawn-drain");
        assert_eq!(work::name(work::DEAD_SWEEP), "dead-sweep");
        assert_eq!(work::name(work::RIDERS_SCAN), "riders-scan");
        assert_eq!(work::name(work::RIDER_SEAT), "rider-seat");
        assert_eq!(work::name(work::FIGHT_TICK), "fight-tick");
        tick_end();
    }
}
