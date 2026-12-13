//! Thin resident PID 1 supervisor (`beichenmc --supervise`).
//!
//! Keeps PID 1 alive across zero-drop worker restarts under Pterodactyl, Docker,
//! and systemd:
//! - Spawns worker children (`--worker --control-fd <fd>`),
//! - Proxies PID 1 stdin lines to the active worker (`SupervisorToWorker::ConsoleLine`),
//!   intercepting `supervisor status|maintenance on|off|resume|rollback` operator
//!   commands (see [`parse_supervisor_command`]) for diagnostics and holds,
//! - Routes `SIGTERM`/`SIGINT` to clean graceful shutdown (also during respawn
//!   backoff, where there is no worker to stop),
//! - Triggers overlapped standby boot + direct `SCM_RIGHTS` handoff on `SIGUSR2` or
//!   `WorkerToSupervisor::RequestHotRestart`, rolling back cleanly with 0 ms freeze
//!   if the standby worker fails before `StandbyReady`,
//! - Respawns unexpectedly-exited workers under a crash-loop budget with
//!   interruptible exponential backoff ([`SupervisorConfig::on_unexpected_exit`]),
//!   rolling back to the last stable ("known-good") binary when an upgraded
//!   worker dies early, and giving up nonzero once the budget is exhausted,
//! - Watchdogs hung workers via independent `WorkerToSupervisor::Heartbeat`
//!   tick-progress reports (armed per worker at its first nonzero tick),
//!   killing and respawning a worker whose tick counter or heartbeats stall,
//! - Chooses the standby binary for hot restarts only from trusted
//!   supervisor-side configuration ([`SupervisorConfig::upgrade_binary`],
//!   the `--supervise` launch arguments, or the operator-only
//!   `supervisor upgrade <path>` PID 1 stdin command) — never from a
//!   worker/control-socket request,

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Configuration for the resident PID 1 supervisor.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Executable path to spawn for workers (defaults to `std::env::current_exe()`).
    pub binary_path: PathBuf,
    /// Trusted *staged upgrade* binary used as the standby for hot restarts,
    /// set only by the supervisor's own launch configuration
    /// (`--supervise --upgrade-binary <path>`) or the operator-only
    /// `supervisor upgrade <path>` PID 1 stdin command. `None` means hot
    /// restarts reuse [`Self::binary_path`] (in-place file replacement).
    /// This is never accepted from a worker over the control socket or from
    /// an in-game command: those requests carry no path at all.
    pub upgrade_binary: Option<PathBuf>,
    /// Original server CLI arguments (with `--supervise` already stripped).
    pub worker_args: Vec<String>,
    /// Maximum wait for a standby worker to emit `StandbyReady` before aborting.
    pub standby_timeout: Duration,
    /// Maximum wait for Worker B to emit `TakeoverComplete` after `BeginTakeover`.
    pub takeover_timeout: Duration,
    /// Crash-loop budget: how many *consecutive quick crashes* (worker exits
    /// within [`Self::stable_after`] of spawn, without an intentional stop)
    /// are tolerated before the supervisor gives up and exits nonzero so the
    /// container/panel restarts the whole stack instead of hot-looping a
    /// broken binary. `0` means: never respawn after an unexpected exit.
    pub max_consecutive_crashes: usize,
    /// A worker whose tick counter has been *advancing* for at least this
    /// long (see [`TickProgress`]) is "stable": its crash counter resets
    /// and its binary is promoted to known-good (the rollback target for a
    /// later upgrade that fails early). Uptime alone never promotes: a
    /// worker that ticks once and then wedges past this duration is not
    /// stable, and neither is its eventual watchdog kill.
    pub stable_after: Duration,
    /// First respawn delay after a quick crash; doubles per consecutive crash.
    pub backoff_base: Duration,
    /// Upper bound for the exponential respawn backoff.
    pub backoff_max: Duration,
    /// Hung-worker watchdog threshold. Armed per worker only after its first
    /// heartbeat with a nonzero tick counter; afterwards a tick counter that
    /// stops advancing (tick thread wedged) or heartbeats that stop arriving
    /// (emitter thread wedged) for longer than this gets the worker killed
    /// and respawned (counting against the crash budget). The default sits
    /// above the tick thread's own 60 s max-tick-time watchdog so an
    /// in-process diagnostic dump gets to run first.
    pub heartbeat_timeout: Duration,
    /// Minimum interval between hot-restart (standby boot) attempts. Refused
    /// attempts do not consume a generation and do not spawn anything; this
    /// bounds restart spam from a malfunctioning caller or console script.
    pub hot_restart_cooldown: Duration,
    /// Start in maintenance hold: hot restarts are refused and crash respawns
    /// are deferred until an operator sends `supervisor resume` /
    /// `supervisor maintenance off` on PID 1 stdin. Already-running workers
    /// keep serving; only orchestration pauses.
    pub maintenance: bool,
}

impl SupervisorConfig {
    pub fn new(binary_path: PathBuf, worker_args: Vec<String>) -> Self {
        Self {
            binary_path,
            upgrade_binary: None,
            worker_args,
            standby_timeout: Duration::from_secs(20),
            takeover_timeout: Duration::from_secs(15),
            max_consecutive_crashes: 5,
            stable_after: Duration::from_secs(30),
            backoff_base: Duration::from_millis(500),
            backoff_max: Duration::from_secs(30),
            heartbeat_timeout: Duration::from_secs(75),
            hot_restart_cooldown: Duration::from_secs(2),
            maintenance: false,
        }
    }

    /// Decide what follows an *unexpected* active-worker exit (nonzero code,
    /// signal death, or watchdog kill — never an intentional clean stop,
    /// which the caller handles by exiting). Pure apart from mutating
    /// `budget` and promoting `known_good` for a worker that had earned
    /// stability through sustained tick progress (`stable`, from
    /// [`TickProgress`]) *before* it exited. A worker that merely stayed
    /// alive long enough — including one watchdog-killed after wedging —
    /// passes `stable == false` and neither resets the budget nor promotes
    /// its binary.
    pub fn on_unexpected_exit(
        &self,
        budget: &mut CrashBudget,
        known_good: &mut PathBuf,
        active_binary: &Path,
        stable: bool,
        exit_code: i32,
    ) -> WorkerExitAction {
        if stable {
            // Worker proved sustained tick progress before dying: not a
            // crash loop. Reset the counter and promote its binary before
            // recording this single fresh crash.
            budget.reset();
            *known_good = active_binary.to_path_buf();
        }
        if budget.record_quick_crash(self.max_consecutive_crashes) {
            return WorkerExitAction::Exit(exit_code.max(1));
        }
        // Roll back to the known-good binary when a promoted upgrade dies
        // early; respawning the same path the file may already have been
        // replaced at cannot roll back, so distinct upgrade paths matter.
        let rollback = active_binary != known_good.as_path();
        WorkerExitAction::Respawn {
            binary: if rollback {
                known_good.clone()
            } else {
                active_binary.to_path_buf()
            },
            delay: backoff_delay(self.backoff_base, self.backoff_max, budget.consecutive()),
            rollback,
        }
    }
}

/// Consecutive-quick-crash accounting for the crash-loop budget.
#[derive(Debug, Clone, Default)]
pub struct CrashBudget {
    consecutive: usize,
}

impl CrashBudget {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn consecutive(&self) -> usize {
        self.consecutive
    }

    pub fn reset(&mut self) {
        self.consecutive = 0;
    }

    /// Record one quick crash. Returns `true` when the budget is exhausted
    /// (`max` is the number of consecutive quick crashes tolerated; crash
    /// number `max` gives up, so `max = 3` spawns at most 3 workers in a
    /// crash loop, and `max = 0` never respawns).
    pub fn record_quick_crash(&mut self, max: usize) -> bool {
        self.consecutive += 1;
        max == 0 || self.consecutive >= max
    }
}

/// Exponential respawn delay: `base * 2^(consecutive-1)`, capped at `max`.
/// `consecutive` is the post-increment crash count (1 = first crash).
pub fn backoff_delay(base: Duration, max: Duration, consecutive: usize) -> Duration {
    if base.is_zero() || max.is_zero() {
        return Duration::ZERO;
    }
    let steps = consecutive.saturating_sub(1).min(31) as u32;
    base.checked_mul(1u32 << steps)
        .unwrap_or(Duration::MAX)
        .min(max)
}

/// Sustained tick-progress accounting for one worker: the evidence behind
/// both crash-budget resets and known-good promotion.
///
/// A streak starts at the first advancing heartbeat (a tick counter larger
/// than the streak's starting tick) and is credited only while successive
/// advancements arrive within `max_gap` of the previous one; a longer
/// silence restarts the streak at the next advancement. Promotion is
/// judged *only* at an advancing heartbeat, and only once the streak has
/// spanned `stable_after` with the tick counter having moved since the
/// streak began. Consequences, by construction:
///
/// - uptime alone never promotes — the loop performs no promotion check
///   between heartbeats, so a worker wedged after its first tick cannot
///   become "stable" merely by surviving past `stable_after`;
/// - a watchdog kill cannot promote — the exit path only honours
///   `promoted`, which is set exclusively inside [`Self::note`];
/// - steady ticking promotes exactly once, at the first advancing
///   heartbeat at or after `stable_after` into the streak.
#[derive(Debug, Clone, Copy, Default)]
pub struct TickProgress {
    /// Last nonzero tick counter reported by this worker.
    pub last_tick: Option<u64>,
    /// When the tick counter last advanced.
    pub last_progress_at: Option<std::time::Instant>,
    /// When the current advancing streak began.
    pub streak_started_at: Option<std::time::Instant>,
    /// Tick counter at streak start; promotion requires movement past it.
    pub streak_start_tick: Option<u64>,
    /// Set once sustained progress has earned stable/known-good status.
    pub promoted: bool,
}

impl TickProgress {
    /// Record one heartbeat's tick counter. Returns `true` only on the
    /// call that earns promotion. `max_gap` is the watchdog heartbeat
    /// timeout: advancements further apart than that restart the streak.
    pub fn note(
        &mut self,
        tick_count: u64,
        now: std::time::Instant,
        stable_after: Duration,
        max_gap: Duration,
    ) -> bool {
        if tick_count == 0 || self.last_tick == Some(tick_count) {
            return false;
        }
        let streak_continues = matches!(
            (self.streak_started_at, self.last_progress_at),
            (Some(_), Some(prev)) if now.duration_since(prev) <= max_gap
        );
        if !streak_continues {
            self.streak_started_at = Some(now);
            self.streak_start_tick = Some(tick_count);
        }
        self.last_tick = Some(tick_count);
        self.last_progress_at = Some(now);
        if self.promoted {
            return false;
        }
        let spanned_stable_window = self
            .streak_started_at
            .is_some_and(|start| now.duration_since(start) >= stable_after);
        let moved_past_streak_start = self
            .streak_start_tick
            .is_some_and(|start_tick| tick_count > start_tick);
        if spanned_stable_window && moved_past_streak_start {
            self.promoted = true;
            return true;
        }
        false
    }

    /// Break the current streak (e.g. a takeover freeze/abort paused tick
    /// progress): pre-pause advancements must not be credited as sustained
    /// progress across the pause. Earned promotion is kept.
    pub fn break_streak(&mut self) {
        self.streak_started_at = None;
        self.streak_start_tick = None;
    }
}

/// What the supervisor does after an unexpected active-worker exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerExitAction {
    /// Give up: exit the supervisor with this (nonzero) code.
    Exit(i32),
    /// Respawn after `delay` (interruptible by SIGTERM / operator commands)
    /// using `binary`; `rollback` marks a fall-back to the known-good binary.
    Respawn {
        binary: PathBuf,
        delay: Duration,
        rollback: bool,
    },
}

/// Operator commands intercepted on PID 1 stdin instead of being forwarded
/// to the worker console. Grammar (case-insensitive keywords,
/// leading/trailing space ignored): `supervisor status`,
/// `supervisor maintenance on|off`, `supervisor resume`,
/// `supervisor rollback`, `supervisor upgrade <path>|off`. PID 1 stdin is
/// the host operator's own console, so `upgrade` is a trusted supervisor-only
/// way to stage the binary future hot restarts boot as standby.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorCommand {
    /// Log phase, generations, binaries, crash counter, heartbeat state.
    Status,
    /// Engage (`true`) or release (`false`) the maintenance hold.
    Maintenance(bool),
    /// Release the hold and make any deferred respawn due immediately.
    Resume,
    /// Kill the active worker and cold-respawn the known-good binary.
    Rollback,
    /// Stage (`Some(path)`) or clear (`None`, via `upgrade off`) the trusted
    /// upgrade binary used as standby by subsequent hot restarts.
    Upgrade(Option<PathBuf>),
}

/// Parse a PID 1 stdin line as a supervisor command, if it is one. Ordinary
/// console lines return `None` and are forwarded to the active worker.
pub fn parse_supervisor_command(line: &str) -> Option<SupervisorCommand> {
    let trimmed = line.trim();
    // `upgrade` keeps the operator's original casing (paths are
    // case-sensitive), so peel it off the un-lowered line first.
    if let Some(rest) = trimmed
        .get(.."supervisor ".len())
        .filter(|p| p.eq_ignore_ascii_case("supervisor "))
        .map(|_| trimmed["supervisor ".len()..].trim())
        .filter(|r| {
            r.get(..7)
                .is_some_and(|w| w.eq_ignore_ascii_case("upgrade"))
                && r[7..].starts_with(char::is_whitespace)
        })
    {
        let path = rest[7..].trim();
        if path.is_empty() {
            return None;
        }
        if path.eq_ignore_ascii_case("off") {
            return Some(SupervisorCommand::Upgrade(None));
        }
        return Some(SupervisorCommand::Upgrade(Some(PathBuf::from(path))));
    }
    // Remaining commands are pure ASCII words; normalize case once up front.
    let lowered = trimmed.to_ascii_lowercase();
    let rest = lowered.strip_prefix("supervisor ")?.trim();
    let mut words = rest.split_whitespace();
    match words.next()?.to_ascii_lowercase().as_str() {
        "status" if words.next().is_none() => Some(SupervisorCommand::Status),
        "resume" if words.next().is_none() => Some(SupervisorCommand::Resume),
        "rollback" if words.next().is_none() => Some(SupervisorCommand::Rollback),
        "maintenance" => match words.next() {
            Some("on") if words.next().is_none() => Some(SupervisorCommand::Maintenance(true)),
            Some("off") if words.next().is_none() => Some(SupervisorCommand::Maintenance(false)),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(not(unix))]
pub fn run_supervisor(_cfg: SupervisorConfig) -> anyhow::Result<i32> {
    anyhow::bail!(
        "--supervise zero-drop hot restart requires a Unix/Linux host (SCM_RIGHTS FD passing)"
    );
}

#[cfg(unix)]
mod unix_supervisor {
    use std::io::BufRead;
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use anyhow::{Context, Result};

    use crate::protocol::{SupervisorToWorker, WorkerToSupervisor};
    use crate::transport::{clear_cloexec, recv_msg, send_msg, socketpair};

    use super::{
        CrashBudget, SupervisorCommand, SupervisorConfig, TickProgress, WorkerExitAction,
        parse_supervisor_command,
    };

    /// Upper bound for one poll of a child that has been asked to exit
    /// (control-channel loss). Keeps EOF handling from blocking the loop
    /// forever behind a worker that closed its socket but stays alive.
    const CONTROL_LOSS_EXIT_WAIT: Duration = Duration::from_secs(5);
    /// Upper bound for reaping a SIGKILLed child.
    const KILL_REAP_WAIT: Duration = Duration::from_secs(5);

    static GOT_TERM: AtomicBool = AtomicBool::new(false);
    static GOT_HOT_RESTART: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_term(_sig: libc::c_int) {
        GOT_TERM.store(true, Ordering::SeqCst);
    }

    extern "C" fn handle_usr2(_sig: libc::c_int) {
        GOT_HOT_RESTART.store(true, Ordering::SeqCst);
    }

    fn install_signals() {
        GOT_TERM.store(false, Ordering::SeqCst);
        GOT_HOT_RESTART.store(false, Ordering::SeqCst);
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);

            let mut sa_term: libc::sigaction = std::mem::zeroed();
            sa_term.sa_sigaction = handle_term as *const () as usize;
            sa_term.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa_term.sa_mask);
            libc::sigaction(libc::SIGTERM, &sa_term, std::ptr::null_mut());
            libc::sigaction(libc::SIGINT, &sa_term, std::ptr::null_mut());

            let mut sa_usr2: libc::sigaction = std::mem::zeroed();
            sa_usr2.sa_sigaction = handle_usr2 as *const () as usize;
            sa_usr2.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa_usr2.sa_mask);
            libc::sigaction(libc::SIGUSR2, &sa_usr2, std::ptr::null_mut());
        }
    }

    struct WorkerProc {
        child: Child,
        control: UnixStream,
        generation: u64,
        protocol_version: Option<i32>,
        schema_version: Option<u32>,
        binary: PathBuf,
        spawned_at: Instant,
        ticks: TickProgress,
        promotion_applied: bool,
        last_heartbeat_at: Option<Instant>,
        /// Cached once reaped, so repeat bounded waits on an
        /// already-reaped child return instantly instead of polling
        /// `try_wait` (which errors after the reap) for the full timeout.
        exit_status: Option<ExitStatus>,
    }

    impl WorkerProc {
        fn pid(&self) -> u32 {
            self.child.id()
        }

        fn try_wait(&mut self) -> Option<ExitStatus> {
            if let Some(status) = self.exit_status {
                return Some(status);
            }
            let status = self.child.try_wait().ok().flatten()?;
            self.exit_status = Some(status);
            Some(status)
        }

        /// The hung-worker watchdog is armed once a nonzero tick counter
        /// has been reported.
        fn heartbeat_registered(&self) -> bool {
            self.ticks.last_tick.is_some()
        }

        /// SIGKILL the worker and reap it, bounded: if the child still has
        /// not exited after [`KILL_REAP_WAIT`] we log and move on rather
        /// than wedging the supervisor loop (and its SIGTERM handling)
        /// behind an uninterruptible child forever.
        fn kill_and_reap(&mut self) {
            let _ = self.child.kill();
            if wait_bounded(self, KILL_REAP_WAIT).is_none() {
                tracing::error!(
                    pid = self.pid(),
                    wait = ?KILL_REAP_WAIT,
                    "worker did not exit within grace period of SIGKILL; continuing without reap"
                );
            }
        }
    }

    /// Poll `try_wait` until the child exits or `timeout` elapses.
    /// Returns the exit status if reaped within the bound.
    fn wait_bounded(worker: &mut WorkerProc, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = worker.try_wait() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Reap a worker whose control channel was lost (EOF/decode error):
    /// brief bounded wait for it to exit on its own, then bounded kill.
    fn reap_after_control_loss(worker: &mut WorkerProc) -> Option<ExitStatus> {
        if let Some(status) = wait_bounded(worker, CONTROL_LOSS_EXIT_WAIT) {
            return Some(status);
        }
        let _ = worker.child.kill();
        wait_bounded(worker, KILL_REAP_WAIT)
    }

    /// Record a worker heartbeat. Registration (watchdog arming) requires a
    /// nonzero tick counter so a freshly booted worker still in startup —
    /// or a standby worker whose tick loop has not begun — is never judged.
    /// Promotion is evaluated inside [`TickProgress::note`]: sustained
    /// tick advancement only, never elapsed uptime.
    fn note_heartbeat(worker: &mut WorkerProc, tick_count: u64, cfg: &SupervisorConfig) {
        let now = Instant::now();
        worker.ticks.note(
            tick_count,
            now,
            cfg.stable_after,
            cfg.heartbeat_timeout,
        );
        worker.last_heartbeat_at = Some(now);
    }

    /// Apply a promotion the worker earned through sustained tick
    /// progress: reset the crash budget and adopt its binary as the
    /// known-good rollback target. Runs at most once per worker.
    fn apply_earned_promotion(
        worker: &mut WorkerProc,
        known_good: &mut PathBuf,
        budget: &mut CrashBudget,
    ) {
        if worker.ticks.promoted && !worker.promotion_applied {
            worker.promotion_applied = true;
            *known_good = worker.binary.clone();
            budget.reset();
            tracing::info!(
                pid = worker.pid(),
                binary = %worker.binary.display(),
                "worker stable via sustained tick progress; promoted to known-good, crash counter reset"
            );
        }
    }

    /// Why this worker counts as hung, if it does. Only registered workers
    /// (first nonzero heartbeat seen) are judged. A stalled tick counter
    /// means the tick thread is wedged while heartbeats may still arrive;
    /// missing heartbeats mean the emitter thread (or the whole control
    /// path) is wedged while the tick counter may still be advancing.
    fn hung_reason(worker: &WorkerProc, timeout: Duration) -> Option<String> {
        if !worker.heartbeat_registered() {
            return None;
        }
        let now = Instant::now();
        if let Some(at) = worker.last_heartbeat_at
            && now.duration_since(at) > timeout
        {
            return Some(format!(
                "no heartbeat for {}s (emitter thread wedged?)",
                timeout.as_secs()
            ));
        }
        if let Some(at) = worker.ticks.last_progress_at
            && now.duration_since(at) > timeout
        {
            return Some(format!(
                "tick counter stuck at {:?} for over {}s (tick thread wedged?)",
                worker.ticks.last_tick,
                timeout.as_secs()
            ));
        }
        None
    }

    /// Give a worker a fresh watchdog grace window after an aborted hot
    /// restart, during which its heartbeats were not being consumed for
    /// tick-progress purposes (standby boot / takeover freeze). The
    /// promotion streak is broken: progress before the freeze must not be
    /// credited as sustained progress across it.
    fn reset_tick_progress_grace(worker: &mut WorkerProc) {
        if worker.heartbeat_registered() {
            let now = Instant::now();
            worker.last_heartbeat_at = Some(now);
            worker.ticks.last_progress_at = Some(now);
            worker.ticks.break_streak();
        }
    }

    /// Refusal reason for a hot-restart attempt (maintenance hold or
    /// cooldown), `None` when the attempt may proceed.
    fn hot_restart_refusal(
        cfg: &SupervisorConfig,
        maintenance: bool,
        last_attempt: Option<Instant>,
    ) -> Option<String> {
        if maintenance {
            return Some(
                "supervisor is in maintenance hold (send `supervisor resume` on PID 1 stdin)"
                    .into(),
            );
        }
        if let Some(at) = last_attempt {
            let until = at + cfg.hot_restart_cooldown;
            let now = Instant::now();
            if now < until {
                return Some(format!(
                    "hot-restart cooldown: {} ms remaining",
                    until.duration_since(now).as_millis()
                ));
            }
        }
        None
    }

    /// Route an active-worker exit through the crash policy. Returns
    /// `Some(code)` when the supervisor itself should exit with `code`;
    /// `None` when a respawn was scheduled in `phase`.
    #[allow(clippy::too_many_arguments)]
    fn apply_active_exit(
        cfg: &SupervisorConfig,
        active_binary: &Path,
        stable: bool,
        exit_code: i32,
        clean: bool,
        stopping: bool,
        budget: &mut CrashBudget,
        known_good: &mut PathBuf,
        phase: &mut SupPhase,
    ) -> Option<i32> {
        if stopping || clean {
            // Intentional stop (GracefulStop honoured, or worker exited 0
            // on its own e.g. `/stop`): preserve exit-code propagation.
            return Some(exit_code);
        }
        match cfg.on_unexpected_exit(budget, known_good, active_binary, stable, exit_code) {
            WorkerExitAction::Exit(code) => {
                tracing::error!(
                    code,
                    consecutive_crashes = budget.consecutive(),
                    "crash-loop budget exhausted; supervisor giving up"
                );
                Some(code)
            }
            WorkerExitAction::Respawn {
                binary,
                delay,
                rollback,
            } => {
                if rollback {
                    tracing::error!(
                        from = %active_binary.display(),
                        to = %binary.display(),
                        code = exit_code,
                        delay_ms = delay.as_millis() as u64,
                        "worker failed early after upgrade; rolling back to known-good binary"
                    );
                } else {
                    tracing::error!(
                        binary = %binary.display(),
                        code = exit_code,
                        delay_ms = delay.as_millis() as u64,
                        consecutive_crashes = budget.consecutive(),
                        "active worker crashed; respawning after backoff"
                    );
                }
                *phase = SupPhase::Backoff {
                    until: Instant::now() + delay,
                    binary,
                    rollback,
                    last_exit_code: exit_code,
                    announced_hold: false,
                };
                None
            }
        }
    }

    enum SupPhase {
        Active,
        StandbyBooting {
            standby: WorkerProc,
            takeover_end_a: OwnedFd,
            started: Instant,
            caller: String,
        },
        TakingOver {
            new_worker: WorkerProc,
            started: Instant,
        },
        /// No worker running: waiting out a crash backoff (interruptible by
        /// SIGTERM, `supervisor resume`, or the deadline) before respawning
        /// `binary`. Maintenance hold defers the respawn past the deadline.
        Backoff {
            until: Instant,
            binary: PathBuf,
            rollback: bool,
            last_exit_code: i32,
            announced_hold: bool,
        },
    }

    fn unix_now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn exit_code_of(status: ExitStatus) -> i32 {
        if let Some(code) = status.code() {
            code
        } else if let Some(sig) = status.signal() {
            128 + sig
        } else {
            1
        }
    }

    fn spawn_worker(
        binary: &Path,
        base_args: &[String],
        generation: u64,
        takeover_fd_child: Option<UnixStream>,
    ) -> Result<WorkerProc> {
        let (ctrl_parent, ctrl_child) = socketpair().context("create worker control socketpair")?;
        let ctrl_child_raw: RawFd = ctrl_child.as_raw_fd();
        let takeover_child_raw: Option<RawFd> = takeover_fd_child.as_ref().map(|s| s.as_raw_fd());

        let mut cmd = Command::new(binary);
        cmd.arg("--worker")
            .arg("--control-fd")
            .arg(ctrl_child_raw.to_string())
            .arg("--worker-generation")
            .arg(generation.to_string());
        if let Some(tfd) = takeover_child_raw {
            cmd.arg("--takeover-fd").arg(tfd.to_string());
        }
        cmd.args(base_args);
        // Supervisor owns PID 1 stdin (forwards lines over control socket); worker inherits
        // stdout/stderr directly so container logs & Pterodactyl boot banner work natively.
        cmd.stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        // SAFETY: `pre_exec` runs between `fork` and `execve`; `clear_cloexec` calls only
        // async-signal-safe `fcntl`.
        unsafe {
            cmd.pre_exec(move || {
                clear_cloexec(ctrl_child_raw)?;
                if let Some(tfd) = takeover_child_raw {
                    clear_cloexec(tfd)?;
                }
                Ok(())
            });
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("spawn worker binary {}", binary.display()))?;
        // Parent drops its copy of the child socket ends immediately so EOF detection works.
        drop(ctrl_child);
        drop(takeover_fd_child);

        Ok(WorkerProc {
            child,
            control: ctrl_parent,
            generation,
            protocol_version: None,
            schema_version: None,
            binary: binary.to_path_buf(),
            spawned_at: Instant::now(),
            ticks: TickProgress::default(),
            promotion_applied: false,
            last_heartbeat_at: None,
            exit_status: None,
        })
    }

    fn poll_readable(fds: &[RawFd], timeout_ms: i32) -> Vec<bool> {
        let mut pfds: Vec<libc::pollfd> = fds
            .iter()
            .map(|&fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, timeout_ms) };
        if rc <= 0 {
            return vec![false; fds.len()];
        }
        pfds.iter()
            .map(|p| (p.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0)
            .collect()
    }

    /// Run the resident PID 1 supervisor loop until the active worker exits cleanly or
    /// `SIGTERM`/`SIGINT` triggers graceful shutdown.
    pub fn run_supervisor(cfg: SupervisorConfig) -> Result<i32> {
        install_signals();

        // Dedicated stdin proxy thread forwards console lines (Pterodactyl Stop/commands)
        // to whichever worker is currently active.
        let (stdin_tx, stdin_rx) = mpsc::channel::<String>();
        let _ = std::thread::Builder::new()
            .name("beichen-sup-stdin".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut line = String::new();
                let mut lock = stdin.lock();
                loop {
                    line.clear();
                    match lock.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim_end_matches(['\r', '\n']).to_owned();
                            if !trimmed.is_empty() && stdin_tx.send(trimmed).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });

        let mut next_generation: u64 = 1;
        let mut active = spawn_worker(&cfg.binary_path, &cfg.worker_args, next_generation, None)?;
        next_generation += 1;
        tracing::info!(
            pid = active.pid(),
            generation = active.generation,
            binary = %cfg.binary_path.display(),
            "hot-restart supervisor started initial worker"
        );

        let mut phase = SupPhase::Active;
        let mut stopping = false;
        let mut budget = CrashBudget::new();
        let mut known_good = cfg.binary_path.clone();
        // Trusted standby-binary selection lives only here, on the
        // supervisor side: launch config plus the operator-only
        // `supervisor upgrade` stdin command. Worker requests carry no path.
        let mut upgrade_binary = cfg.upgrade_binary.clone();
        let mut maintenance = cfg.maintenance;
        let mut last_hot_attempt: Option<Instant> = None;
        let mut buffered_console: Vec<String> = Vec::new();
        if maintenance {
            tracing::warn!("supervisor starting in maintenance hold; hot restarts refused and respawns deferred until `supervisor resume`");
        }

        loop {
            // 1. Handle SIGTERM / SIGINT: abort any standby boot and forward GracefulStop.
            if GOT_TERM.swap(false, Ordering::SeqCst) && !stopping {
                stopping = true;
                tracing::info!("supervisor received termination signal; stopping active worker");
                match std::mem::replace(&mut phase, SupPhase::Active) {
                    SupPhase::Active => {
                        let _ = send_msg(&active.control, &SupervisorToWorker::GracefulStop, &[]);
                    }
                    SupPhase::StandbyBooting { mut standby, .. } => {
                        standby.kill_and_reap();
                        let _ = send_msg(&active.control, &SupervisorToWorker::GracefulStop, &[]);
                    }
                    SupPhase::TakingOver { new_worker, started } => {
                        // Past commit point, but the transfer has not
                        // completed: the old worker is blocked in
                        // `send_handoff_bundle` awaiting the new worker's
                        // ack, and the new worker is blocked receiving it.
                        // Do not swap phases, stop the new worker, or reap
                        // (then SIGKILL) the old worker on a fixed grace
                        // here: that kills a transfer still legitimately
                        // within `takeover_timeout` — measured from
                        // `started`, unchanged — and blocks this loop
                        // behind the reap. Stay in TakingOver: its arm
                        // enforces that deadline and reaps both workers
                        // boundedly on failure, while on promotion the
                        // arm below sends `GracefulStop` to the newly
                        // active worker (consumed only after the transfer
                        // completes) and reaps the old worker, which has
                        // already seen the ack, boundedly.
                        phase = SupPhase::TakingOver { new_worker, started };
                    }
                    SupPhase::Backoff {
                        until,
                        binary,
                        rollback,
                        last_exit_code,
                        announced_hold,
                    } => {
                        // No worker running to stop; the Backoff arm exits
                        // cleanly when it sees `stopping`. Restore the
                        // pending respawn exactly as it was (the mem::replace
                        // above clobbered the phase).
                        phase = SupPhase::Backoff {
                            until,
                            binary,
                            rollback,
                            last_exit_code,
                            announced_hold,
                        };
                    }
                }
            }

            // 2. PID 1 stdin: intercept `supervisor ...` commands in every
            // phase; forward ordinary lines to the active worker, or buffer
            // them (bounded) while a takeover/backoff has no live console.
            while let Ok(line) = stdin_rx.try_recv() {
                let Some(cmd) = parse_supervisor_command(&line) else {
                    if matches!(phase, SupPhase::Active | SupPhase::StandbyBooting { .. }) {
                        let _ = send_msg(&active.control, &SupervisorToWorker::ConsoleLine(line), &[]);
                    } else if buffered_console.len() < 128 {
                        buffered_console.push(line);
                    } else {
                        tracing::warn!("dropping console line: supervisor stdin buffer full");
                    }
                    continue;
                };
                match cmd {
                    SupervisorCommand::Status => {
                        let phase_desc = match &phase {
                            SupPhase::Active => format!(
                                "active pid={} gen={} binary={}",
                                active.pid(),
                                active.generation,
                                active.binary.display()
                            ),
                            SupPhase::StandbyBooting { standby, caller, .. } => format!(
                                "standby pid={} gen={} binary={} caller={caller}",
                                standby.pid(),
                                standby.generation,
                                standby.binary.display()
                            ),
                            SupPhase::TakingOver { new_worker, .. } => format!(
                                "taking-over pid={} gen={} binary={}",
                                new_worker.pid(),
                                new_worker.generation,
                                new_worker.binary.display()
                            ),
                            SupPhase::Backoff {
                                until,
                                binary,
                                rollback,
                                last_exit_code,
                                ..
                            } => format!(
                                "backoff binary={} rollback={rollback} last_exit={last_exit_code} due_in={:?}",
                                binary.display(),
                                until.saturating_duration_since(Instant::now())
                            ),
                        };
                        tracing::info!(
                            %phase_desc,
                            maintenance,
                            known_good = %known_good.display(),
                            consecutive_crashes = budget.consecutive(),
                            heartbeat_registered = active.heartbeat_registered(),
                            active_uptime = ?active.spawned_at.elapsed(),
                            last_tick = ?active.ticks.last_tick,
                            upgrade_binary = ?upgrade_binary,
                            buffered_console_lines = buffered_console.len(),
                            "supervisor status"
                        );
                    }
                    SupervisorCommand::Maintenance(on) => {
                        maintenance = on;
                        if on {
                            tracing::warn!("maintenance hold engaged by operator: hot restarts refused, respawns deferred");
                        } else {
                            tracing::info!("maintenance hold released by operator");
                        }
                    }
                    SupervisorCommand::Resume => {
                        maintenance = false;
                        if let SupPhase::Backoff { until, .. } = &mut phase {
                            *until = Instant::now();
                        }
                        tracing::info!("supervisor resumed by operator");
                    }
                    SupervisorCommand::Upgrade(path) => {
                        match path {
                            Some(path) => {
                                if path.is_absolute() && path.is_file() {
                                    tracing::info!(
                                        binary = %path.display(),
                                        "operator staged trusted upgrade binary for future hot restarts"
                                    );
                                    upgrade_binary = Some(path);
                                } else {
                                    tracing::warn!(
                                        binary = %path.display(),
                                        "refusing supervisor upgrade: path must be an existing absolute file"
                                    );
                                }
                            }
                            None => {
                                tracing::info!("operator cleared staged upgrade binary; hot restarts reuse the supervisor binary");
                                upgrade_binary = None;
                            }
                        }
                    }
                    SupervisorCommand::Rollback => {
                        if stopping || !matches!(phase, SupPhase::Active) {
                            tracing::warn!("supervisor rollback ignored: no active worker in a rollback-able phase");
                        } else if active.binary == known_good {
                            tracing::warn!(binary = %active.binary.display(), "supervisor rollback ignored: active worker already runs the known-good binary");
                        } else {
                            tracing::error!(
                                from = %active.binary.display(),
                                to = %known_good.display(),
                                "operator rollback: killing active worker, respawning known-good binary"
                            );
                            active.kill_and_reap();
                            budget.reset();
                            phase = SupPhase::Backoff {
                                until: Instant::now(),
                                binary: known_good.clone(),
                                rollback: true,
                                last_exit_code: 0,
                                announced_hold: false,
                            };
                        }
                    }
                }
            }
            if matches!(phase, SupPhase::Active) && !buffered_console.is_empty() {
                for line in buffered_console.drain(..) {
                    let _ = send_msg(&active.control, &SupervisorToWorker::ConsoleLine(line), &[]);
                }
            }

            // 3. Handle SIGUSR2 hot-restart trigger when idle.
            if GOT_HOT_RESTART.swap(false, Ordering::SeqCst) && !stopping {
                if matches!(phase, SupPhase::Active) {
                    if let Some(reason) =
                        hot_restart_refusal(&cfg, maintenance, last_hot_attempt)
                    {
                        tracing::warn!(%reason, "ignoring SIGUSR2");
                    } else {
                        let bin = upgrade_binary
                            .clone()
                            .unwrap_or_else(|| cfg.binary_path.clone());
                        start_standby_boot(
                            &cfg,
                            &bin,
                            "SIGUSR2".into(),
                            &mut next_generation,
                            &active,
                            &mut phase,
                            &mut last_hot_attempt,
                        );
                    }
                } else {
                    tracing::warn!("ignoring SIGUSR2: hot restart already in progress or worker respawning");
                }
            }

            // 4. Backoff respawn, handled before the phase match so the
            // phase assignment is free of scrutinee borrows. Deferred by
            // maintenance; interruptible via SIGTERM (step 1) or
            // `supervisor resume` (step 2 makes it due immediately).
            let mut pending_exit = None;
            {
                let due = match &phase {
                    SupPhase::Backoff {
                        until, binary, rollback, ..
                    } if !stopping && !maintenance && Instant::now() >= *until => {
                        Some((binary.clone(), *rollback))
                    }
                    _ => None,
                };
                if let Some((binary, rollback)) = due {
                    // A rollback must not re-stage the failed upgrade for the
                    // next request. Preserve a replacement staged during backoff.
                    if rollback && upgrade_binary.as_ref() == Some(&active.binary) {
                        upgrade_binary = None;
                    }
                    tracing::info!(
                        binary = %binary.display(),
                        rollback,
                        "respawning worker after backoff"
                    );
                    match spawn_worker(&binary, &cfg.worker_args, next_generation, None) {
                        Ok(worker) => {
                            next_generation += 1;
                            active = worker;
                            phase = SupPhase::Active;
                        }
                        Err(err) => {
                            tracing::error!(%err, binary = %binary.display(), "respawn failed; counting against crash budget");
                            match cfg.on_unexpected_exit(
                                &mut budget,
                                &mut known_good,
                                &binary,
                                false,
                                1,
                            ) {
                                WorkerExitAction::Exit(code) => return Ok(code),
                                WorkerExitAction::Respawn {
                                    binary: next_binary,
                                    delay,
                                    rollback: next_rollback,
                                } => {
                                    phase = SupPhase::Backoff {
                                        until: Instant::now() + delay,
                                        binary: next_binary,
                                        rollback: next_rollback,
                                        last_exit_code: 1,
                                        announced_hold: false,
                                    };
                                }
                            }
                        }
                    }
                }
            }

            // 5. Poll worker control sockets and check timeouts / child exits.
            match &mut phase {
                SupPhase::Active => {
                    let ready = poll_readable(&[active.control.as_raw_fd()], 50);
                    if ready[0] {
                        match recv_msg::<WorkerToSupervisor>(&active.control, 0) {
                            Ok(Some((msg, _))) => match msg {
                                WorkerToSupervisor::StandbyReady {
                                    protocol_version,
                                    schema_version,
                                    ..
                                } => {
                                    active.protocol_version = Some(protocol_version);
                                    active.schema_version = Some(schema_version);
                                }
                                WorkerToSupervisor::LiveReady { generation, pid } => {
                                    tracing::info!(pid, generation, "worker live");
                                }
                                WorkerToSupervisor::Heartbeat { tick_count, .. } => {
                                    note_heartbeat(&mut active, tick_count, &cfg);
                                }
                                WorkerToSupervisor::RequestHotRestart { caller } => {
                                    if stopping {
                                        let _ = send_msg(
                                            &active.control,
                                            &SupervisorToWorker::HotRestartAborted {
                                                reason: "server is shutting down".into(),
                                            },
                                            &[],
                                        );
                                    } else if let Some(reason) = hot_restart_refusal(
                                        &cfg,
                                        maintenance,
                                        last_hot_attempt,
                                    ) {
                                        let _ = send_msg(
                                            &active.control,
                                            &SupervisorToWorker::HotRestartAborted { reason },
                                            &[],
                                        );
                                    } else {
                                        // The request carries no path (legacy
                                        // `binary_override` fields are ignored
                                        // at decode): the supervisor's trusted
                                        // upgrade selection alone decides.
                                        let bin = upgrade_binary
                                            .clone()
                                            .unwrap_or_else(|| cfg.binary_path.clone());
                                        start_standby_boot(
                                            &cfg,
                                            &bin,
                                            caller,
                                            &mut next_generation,
                                            &active,
                                            &mut phase,
                                            &mut last_hot_attempt,
                                        );
                                    }
                                }
                                WorkerToSupervisor::TakeoverComplete { .. }
                                | WorkerToSupervisor::HandoffFailed { .. } => {}
                            },
                            Ok(None) | Err(_) => {
                                // Control channel lost: bounded wait, then
                                // bounded kill — never block the loop (and
                                // its SIGTERM handling) on a worker that
                                // closed its socket but stays alive.
                                pending_exit = Some(match reap_after_control_loss(&mut active) {
                                    Some(status) => {
                                        (exit_code_of(status), status.code() == Some(0))
                                    }
                                    None => (1, false),
                                });
                            }
                        }
                    } else if let Some(status) = active.try_wait() {
                        pending_exit = Some((exit_code_of(status), status.code() == Some(0)));
                    }

                    // Stability promotion + hung-worker watchdog. Promotion
                    // was earned (or not) inside note_heartbeat from
                    // sustained tick progress — uptime is never consulted
                    // here, so a worker wedged after its first tick cannot
                    // promote itself by surviving past stable_after, and
                    // its watchdog kill below cannot promote it either.
                    // The watchdog only ever judges registered workers
                    // (first nonzero heartbeat seen).
                    if pending_exit.is_none() {
                        apply_earned_promotion(&mut active, &mut known_good, &mut budget);
                        if !stopping
                            && let Some(reason) = hung_reason(&active, cfg.heartbeat_timeout)
                        {
                            tracing::error!(
                                pid = active.pid(),
                                generation = active.generation,
                                %reason,
                                "hung-worker watchdog fired; killing worker"
                            );
                            let _ = active.child.kill();
                            pending_exit = Some(match wait_bounded(&mut active, KILL_REAP_WAIT) {
                                Some(status) => {
                                    (exit_code_of(status), status.code() == Some(0))
                                }
                                None => (137, false),
                            });
                        }
                    }
                }
                SupPhase::StandbyBooting {
                    standby,
                    started,
                    ..
                } => {
                    let ready = poll_readable(
                        &[active.control.as_raw_fd(), standby.control.as_raw_fd()],
                        50,
                    );
                    let mut abort_reason: Option<String> = None;
                    let mut standby_ready: Option<(i32, u32)> = None;

                    if ready[0] {
                        match recv_msg::<WorkerToSupervisor>(&active.control, 0) {
                            Ok(Some((WorkerToSupervisor::RequestHotRestart { .. }, _))) => {
                                let _ = send_msg(
                                    &active.control,
                                    &SupervisorToWorker::HotRestartAborted {
                                        reason: "hot restart already in progress".into(),
                                    },
                                    &[],
                                );
                            }
                            Ok(Some((WorkerToSupervisor::Heartbeat { tick_count, .. }, _))) => {
                                // Keep tick-progress fresh across a long
                                // standby boot so an abort back to Active
                                // cannot trip the watchdog spuriously.
                                note_heartbeat(&mut active, tick_count, &cfg);
                                apply_earned_promotion(
                                    &mut active,
                                    &mut known_good,
                                    &mut budget,
                                );
                            }
                            Ok(Some(_)) => {}
                            Ok(None) | Err(_) => {
                                // Active worker died (or lost its control
                                // channel) during standby boot: reap *both*
                                // workers, bounded, then exit with the
                                // active worker's code.
                                standby.kill_and_reap();
                                let status = reap_after_control_loss(&mut active);
                                return Ok(match status {
                                    Some(status) => exit_code_of(status),
                                    None => 1,
                                });
                            }
                        }
                    }

                    if ready[1] {
                        match recv_msg::<WorkerToSupervisor>(&standby.control, 0) {
                            Ok(Some((
                                WorkerToSupervisor::StandbyReady {
                                    protocol_version,
                                    schema_version,
                                    ..
                                },
                                _,
                            ))) => {
                                standby_ready = Some((protocol_version, schema_version));
                            }
                            Ok(Some((WorkerToSupervisor::HandoffFailed { reason }, _))) => {
                                abort_reason = Some(reason);
                            }
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                let status = reap_after_control_loss(standby);
                                abort_reason = Some(format!(
                                    "standby worker closed control channel before ready ({status:?})"
                                ));
                            }
                            Err(e) => {
                                let status = reap_after_control_loss(standby);
                                abort_reason = Some(format!(
                                    "standby worker control error before ready ({status:?}; {e:#})"
                                ));
                            }
                        }
                    } else if started.elapsed() >= cfg.standby_timeout {
                        abort_reason = Some(format!(
                            "standby worker timed out after {}s",
                            cfg.standby_timeout.as_secs()
                        ));
                    } else if let Some(status) = standby.try_wait() {
                        abort_reason = Some(format!("standby worker exited early ({status})"));
                    }

                    if let Some((proto, schema)) = standby_ready {
                        if let Some(active_proto) = active.protocol_version
                            && active_proto != proto
                        {
                            abort_reason = Some(format!(
                                "protocol mismatch: active={active_proto}, standby={proto}"
                            ));
                        } else if let Some(active_schema) = active.schema_version
                            && active_schema != schema
                        {
                            abort_reason = Some(format!(
                                "handoff schema mismatch: active=v{active_schema}, standby=v{schema}"
                            ));
                        }
                    }

                    if let Some(reason) = abort_reason {
                        tracing::error!(%reason, "hot restart aborted before commit; active worker untouched");
                        if let SupPhase::StandbyBooting { mut standby, .. } =
                            std::mem::replace(&mut phase, SupPhase::Active)
                        {
                            standby.kill_and_reap();
                        }
                        reset_tick_progress_grace(&mut active);
                        let _ = send_msg(
                            &active.control,
                            &SupervisorToWorker::HotRestartAborted { reason },
                            &[],
                        );
                    } else if let Some((proto, schema)) = standby_ready {
                        let SupPhase::StandbyBooting {
                            mut standby,
                            takeover_end_a,
                            caller,
                            ..
                        } = std::mem::replace(&mut phase, SupPhase::Active)
                        else {
                            unreachable!();
                        };
                        standby.protocol_version = Some(proto);
                        standby.schema_version = Some(schema);
                        let generation = standby.generation;
                        tracing::info!(
                            from_pid = active.pid(),
                            to_pid = standby.pid(),
                            generation,
                            %caller,
                            "standby worker ready; initiating live FD takeover"
                        );
                        if let Err(err) = send_msg(
                            &active.control,
                            &SupervisorToWorker::BeginTakeover {
                                generation,
                                trigger_unix_ms: unix_now_ms(),
                            },
                            &[takeover_end_a.as_raw_fd()],
                        ) {
                            tracing::error!(%err, "failed to send BeginTakeover to active worker");
                            standby.kill_and_reap();
                        } else {
                            // Supervisor drops its copy of takeover_end_a; only Worker A owns it now.
                            drop(takeover_end_a);
                            phase = SupPhase::TakingOver {
                                new_worker: standby,
                                started: Instant::now(),
                            };
                        }
                    }
                }
                SupPhase::TakingOver {
                    new_worker,
                    started,
                } => {
                    let ready = poll_readable(&[new_worker.control.as_raw_fd()], 50);
                    let mut promoted = false;
                    let mut failed_reason: Option<String> = None;

                    if ready[0] {
                        match recv_msg::<WorkerToSupervisor>(&new_worker.control, 0) {
                            Ok(Some((
                                WorkerToSupervisor::TakeoverComplete {
                                    generation,
                                    elapsed_ms,
                                    adopted_players,
                                },
                                _,
                            ))) => {
                                tracing::info!(
                                    pid = new_worker.pid(),
                                    generation,
                                    elapsed_ms,
                                    adopted_players,
                                    "hot restart takeover complete"
                                );
                                promoted = true;
                            }
                            Ok(Some((WorkerToSupervisor::HandoffFailed { reason }, _))) => {
                                failed_reason = Some(reason);
                            }
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                let status = reap_after_control_loss(new_worker);
                                failed_reason = Some(format!(
                                    "new worker closed control channel during takeover ({status:?})"
                                ));
                            }
                            Err(e) => {
                                let status = reap_after_control_loss(new_worker);
                                failed_reason = Some(format!(
                                    "new worker control error during takeover ({status:?}; {e:#})"
                                ));
                            }
                        }
                    } else if started.elapsed() >= cfg.takeover_timeout {
                        failed_reason = Some(format!(
                            "takeover timed out after {}s",
                            cfg.takeover_timeout.as_secs()
                        ));
                    } else if let Some(status) = new_worker.try_wait() {
                        failed_reason = Some(format!("new worker exited during takeover ({status})"));
                    }

                    if promoted {
                        let SupPhase::TakingOver { new_worker, .. } =
                            std::mem::replace(&mut phase, SupPhase::Active)
                        else {
                            unreachable!();
                        };
                        let mut old_worker = std::mem::replace(&mut active, new_worker);
                        if stopping {
                            // SIGTERM arrived mid-takeover and was deferred
                            // until ownership actually transferred: stop the
                            // new active worker now (it consumes this after
                            // adopting the FDs). The Active arm reaps it on
                            // exit and propagates the clean stop.
                            let _ =
                                send_msg(&active.control, &SupervisorToWorker::GracefulStop, &[]);
                        }
                        reap_bounded(&mut old_worker, Duration::from_secs(5));
                    } else if let Some(reason) = failed_reason {
                        tracing::error!(%reason, "hot restart failed during takeover");
                        let SupPhase::TakingOver { mut new_worker, .. } =
                            std::mem::replace(&mut phase, SupPhase::Active)
                        else {
                            unreachable!();
                        };
                        new_worker.kill_and_reap();
                        // BeginTakeover is irreversible: the old worker has
                        // left its control loop and cannot accept an abort.
                        // Never advertise it as Active, even if exit is slow.
                        reap_bounded(&mut active, Duration::from_secs(5));
                        return Ok(1);
                    }
                }
                SupPhase::Backoff { announced_hold, .. } => {
                    if stopping {
                        // Operator SIGTERM during backoff: no worker is
                        // running, so this is a clean supervisor exit.
                        return Ok(0);
                    }
                    if maintenance && !*announced_hold {
                        tracing::warn!("maintenance hold: deferring worker respawn until `supervisor resume`");
                        *announced_hold = true;
                    }
                    // Respawn itself is handled pre-match (step 4); sleep
                    // briefly so signal/command handling stays responsive.
                    std::thread::sleep(Duration::from_millis(20));
                }
            }

            // 6. Route any active-worker exit recorded this iteration
            // through the crash policy (respawn/backoff/rollback/give up,
            // or propagate an intentional stop's exit code).
            if let Some((exit_code, clean)) = pending_exit.take() {
                // Stability is whatever the worker earned via sustained
                // tick progress before exiting — never its uptime, and
                // never conferred by this exit (watchdog kills included).
                let stable = active.ticks.promoted;
                let active_binary = active.binary.clone();
                if let Some(code) = apply_active_exit(
                    &cfg,
                    &active_binary,
                    stable,
                    exit_code,
                    clean,
                    stopping,
                    &mut budget,
                    &mut known_good,
                    &mut phase,
                ) {
                    return Ok(code);
                }
            }
        }
    }

    fn reap_bounded(worker: &mut WorkerProc, budget: Duration) {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            if worker.try_wait().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        tracing::warn!(pid = worker.pid(), "old worker did not exit within grace period; sending SIGKILL");
        worker.kill_and_reap();
    }

    fn start_standby_boot(
        cfg: &SupervisorConfig,
        binary: &Path,
        caller: String,
        next_generation: &mut u64,
        active: &WorkerProc,
        phase: &mut SupPhase,
        last_attempt: &mut Option<Instant>,
    ) {
        *last_attempt = Some(Instant::now());
        let generation = *next_generation;
        *next_generation += 1;
        let pair = match socketpair() {
            Ok(p) => p,
            Err(err) => {
                let _ = send_msg(
                    &active.control,
                    &SupervisorToWorker::HotRestartAborted {
                        reason: format!("create takeover socketpair: {err}"),
                    },
                    &[],
                );
                return;
            }
        };
        let (end_a, end_b) = pair;
        match spawn_worker(binary, &cfg.worker_args, generation, Some(end_b)) {
            Ok(standby) => {
                tracing::info!(
                    standby_pid = standby.pid(),
                    generation,
                    binary = %binary.display(),
                    %caller,
                    "spawned standby worker for hot restart"
                );
                *phase = SupPhase::StandbyBooting {
                    standby,
                    takeover_end_a: OwnedFd::from(end_a),
                    started: Instant::now(),
                    caller,
                };
            }
            Err(err) => {
                let _ = send_msg(
                    &active.control,
                    &SupervisorToWorker::HotRestartAborted {
                        reason: format!("spawn standby worker failed: {err:#}"),
                    },
                    &[],
                );
            }
        }
    }
}

#[cfg(unix)]
pub use unix_supervisor::run_supervisor;

#[cfg(test)]
mod policy_tests {
    use super::*;
    use std::path::Path;

    fn test_cfg() -> SupervisorConfig {
        let mut cfg = SupervisorConfig::new(PathBuf::from("/good/beichenmc"), Vec::new());
        cfg.max_consecutive_crashes = 3;
        cfg.stable_after = Duration::from_secs(30);
        cfg.backoff_base = Duration::from_millis(100);
        cfg.backoff_max = Duration::from_secs(2);
        cfg
    }

    #[test]
    fn backoff_doubles_from_base_and_caps_without_overflow() {
        let base = Duration::from_millis(100);
        let max = Duration::from_secs(2);
        assert_eq!(backoff_delay(base, max, 0), Duration::from_millis(100));
        assert_eq!(backoff_delay(base, max, 1), Duration::from_millis(100));
        assert_eq!(backoff_delay(base, max, 2), Duration::from_millis(200));
        assert_eq!(backoff_delay(base, max, 3), Duration::from_millis(400));
        assert_eq!(backoff_delay(base, max, 6), Duration::from_secs(2));
        assert_eq!(backoff_delay(base, max, 10_000), Duration::from_secs(2));
        assert_eq!(backoff_delay(Duration::ZERO, max, 5), Duration::ZERO);
    }

    #[test]
    fn quick_crashes_exhaust_budget_on_third_with_max_three() {
        let cfg = test_cfg();
        let mut budget = CrashBudget::new();
        let mut known_good = PathBuf::from("/good/beichenmc");
        let bin = Path::new("/good/beichenmc");

        let a1 = cfg.on_unexpected_exit(&mut budget, &mut known_good, bin, false, 7);
        assert_eq!(
            a1,
            WorkerExitAction::Respawn {
                binary: bin.to_path_buf(),
                delay: Duration::from_millis(100),
                rollback: false,
            }
        );
        let a2 = cfg.on_unexpected_exit(&mut budget, &mut known_good, bin, false, 7);
        assert_eq!(
            a2,
            WorkerExitAction::Respawn {
                binary: bin.to_path_buf(),
                delay: Duration::from_millis(200),
                rollback: false,
            }
        );
        let a3 = cfg.on_unexpected_exit(&mut budget, &mut known_good, bin, false, 7);
        assert_eq!(a3, WorkerExitAction::Exit(7));
    }

    #[test]
    fn upgraded_binary_crashing_early_rolls_back_to_known_good() {
        let cfg = test_cfg();
        let mut budget = CrashBudget::new();
        let mut known_good = PathBuf::from("/good/beichenmc");
        let bad = Path::new("/upgrade/beichenmc-v2");
        let action = cfg.on_unexpected_exit(&mut budget, &mut known_good, bad, false, 3);
        assert_eq!(
            action,
            WorkerExitAction::Respawn {
                binary: PathBuf::from("/good/beichenmc"),
                delay: Duration::from_millis(100),
                rollback: true,
            }
        );
        assert_eq!(known_good, PathBuf::from("/good/beichenmc"));
    }

    #[test]
    fn tick_progress_stable_worker_crash_resets_budget_and_promotes_its_binary() {
        // `stable == true` means the worker earned promotion through
        // sustained tick progress before exiting (see TickProgress);
        // uptime is deliberately not an input anymore.
        let cfg = test_cfg();
        let mut budget = CrashBudget::new();
        assert!(!budget.record_quick_crash(3));
        assert!(!budget.record_quick_crash(3));
        let mut known_good = PathBuf::from("/good/beichenmc");
        let veteran = Path::new("/upgrade/beichenmc-v2");
        let action = cfg.on_unexpected_exit(&mut budget, &mut known_good, veteran, true, 9);
        assert_eq!(known_good, PathBuf::from("/upgrade/beichenmc-v2"));
        assert_eq!(budget.consecutive(), 1);
        assert_eq!(
            action,
            WorkerExitAction::Respawn {
                binary: veteran.to_path_buf(),
                delay: Duration::from_millis(100),
                rollback: false,
            }
        );
    }

    #[test]
    fn zero_budget_never_respawns_and_exit_code_is_forced_nonzero() {
        let mut cfg = test_cfg();
        cfg.max_consecutive_crashes = 0;
        let mut budget = CrashBudget::new();
        let mut known_good = PathBuf::from("/good/beichenmc");
        let action = cfg.on_unexpected_exit(
            &mut budget,
            &mut known_good,
            Path::new("/good/beichenmc"),
            false,
            0,
        );
        assert_eq!(action, WorkerExitAction::Exit(1));
    }

    #[test]
    fn supervisor_command_parser_accepts_own_grammar_only() {
        assert_eq!(parse_supervisor_command("supervisor status"), Some(SupervisorCommand::Status));
        assert_eq!(
            parse_supervisor_command("  SUPERVISOR Maintenance ON "),
            Some(SupervisorCommand::Maintenance(true))
        );
        assert_eq!(
            parse_supervisor_command("supervisor maintenance off"),
            Some(SupervisorCommand::Maintenance(false))
        );
        assert_eq!(parse_supervisor_command("supervisor resume"), Some(SupervisorCommand::Resume));
        assert_eq!(
            parse_supervisor_command("supervisor rollback"),
            Some(SupervisorCommand::Rollback)
        );
        // Ordinary console lines (incl. lookalikes) forward to the worker.
        assert_eq!(parse_supervisor_command("stop"), None);
        assert_eq!(parse_supervisor_command("supervisor"), None);
        assert_eq!(parse_supervisor_command("supervisorstatus"), None);
        assert_eq!(parse_supervisor_command("supervisor maintenance"), None);
        assert_eq!(parse_supervisor_command("supervisor status extra"), None);
        assert_eq!(parse_supervisor_command("say supervisor status"), None);
        // Trusted upgrade staging: operator casing (a case-sensitive path)
        // is preserved; bare/lookalike forms are not commands.
        assert_eq!(
            parse_supervisor_command("supervisor upgrade /opt/BeichenMC-V2"),
            Some(SupervisorCommand::Upgrade(Some(PathBuf::from(
                "/opt/BeichenMC-V2"
            ))))
        );
        assert_eq!(
            parse_supervisor_command("  SUPERVISOR Upgrade /opt/My Server/beichenmc "),
            Some(SupervisorCommand::Upgrade(Some(PathBuf::from(
                "/opt/My Server/beichenmc"
            ))))
        );
        assert_eq!(
            parse_supervisor_command("supervisor upgrade off"),
            Some(SupervisorCommand::Upgrade(None))
        );
        assert_eq!(parse_supervisor_command("supervisor upgrade"), None);
        assert_eq!(parse_supervisor_command("supervisor upgrades /opt/x"), None);
    }

    #[test]
    fn hung_after_first_tick_never_promotes_even_past_stable_after() {
        // Regression: tick once, then wedge. Heartbeats keep arriving with
        // the frozen counter for far longer than stable_after; no uptime-
        // based check may promote this worker.
        let mut ticks = TickProgress::default();
        let t0 = std::time::Instant::now();
        let stable_after = Duration::from_secs(1);
        let max_gap = Duration::from_secs(5);
        assert!(!ticks.note(42, t0, stable_after, max_gap));
        for later in [2u64, 10, 60] {
            assert!(
                !ticks.note(42, t0 + Duration::from_secs(later), stable_after, max_gap),
                "frozen counter at +{later}s must not promote"
            );
            assert!(!ticks.promoted);
        }
    }

    #[test]
    fn sustained_tick_progress_promotes_once_at_stable_after() {
        let mut ticks = TickProgress::default();
        let t0 = std::time::Instant::now();
        let stable_after = Duration::from_secs(1);
        let max_gap = Duration::from_secs(5);
        assert!(!ticks.note(1, t0, stable_after, max_gap));
        assert!(!ticks.note(2, t0 + Duration::from_millis(600), stable_after, max_gap));
        // First advancing heartbeat at/after stable_after into the streak.
        assert!(ticks.note(3, t0 + Duration::from_millis(1100), stable_after, max_gap));
        assert!(ticks.promoted);
        // Promotion is earned exactly once; later progress reports false.
        assert!(!ticks.note(4, t0 + Duration::from_millis(1200), stable_after, max_gap));
        assert!(ticks.promoted);
    }

    #[test]
    fn long_tick_gap_restarts_the_streak() {
        let mut ticks = TickProgress::default();
        let t0 = std::time::Instant::now();
        let stable_after = Duration::from_secs(1);
        let max_gap = Duration::from_millis(500);
        assert!(!ticks.note(1, t0, stable_after, max_gap));
        // Advancement resumes after a long wedge: the pre-wedge streak
        // must not be credited across the gap.
        assert!(!ticks.note(2, t0 + Duration::from_secs(10), stable_after, max_gap));
        assert!(!ticks.promoted);
        // Steady advancements every 400 ms from the restarted streak:
        // only at/after 1 s into the *new* streak may it promote.
        assert!(!ticks.note(3, t0 + Duration::from_millis(10_400), stable_after, max_gap));
        assert!(!ticks.note(4, t0 + Duration::from_millis(10_800), stable_after, max_gap));
        assert!(ticks.note(5, t0 + Duration::from_millis(11_200), stable_after, max_gap));
    }

    #[test]
    fn watchdog_killed_hung_upgrade_rolls_back_without_budget_reset() {
        // Regression at the policy seam: an upgraded worker that ticked
        // once, wedged past stable_after, and was watchdog-killed exits
        // with stable=false. It must count against the budget (no reset,
        // no promotion of its binary) and roll back to known-good.
        let cfg = test_cfg();
        let mut budget = CrashBudget::new();
        assert!(!budget.record_quick_crash(3));
        let mut known_good = PathBuf::from("/good/beichenmc");
        let hung_upgrade = Path::new("/upgrade/beichenmc-v2");
        let action =
            cfg.on_unexpected_exit(&mut budget, &mut known_good, hung_upgrade, false, 137);
        assert_eq!(known_good, PathBuf::from("/good/beichenmc"));
        assert_eq!(budget.consecutive(), 2, "watchdog kill must not reset the budget");
        assert_eq!(
            action,
            WorkerExitAction::Respawn {
                binary: PathBuf::from("/good/beichenmc"),
                delay: Duration::from_millis(200),
                rollback: true,
            }
        );
    }
}
