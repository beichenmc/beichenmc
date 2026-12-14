//! `/profiler` — the built-in sampling profiler's server-side half
//! (`crates/profiler` does the signal sampling, symbolization and the
//! `beichen-profile/1` writers; this module owns the live session, the
//! report assembly and the on-disk/HTTP output).
//!
//! A session is a `beichen_profiler::Session` plus the command-line
//! metadata the report carries (`id`, `comment`, the thread filter, the
//! optional per-tick floor) and a per-tick wall/cpu/players log for the
//! report's `ticks[]`. `Server::tick` feeds it `tick_finished` from
//! `crate::profile::finish_tick`; a `--timeout` session is closed by the
//! same per-tick check (`tick_nudge`). `stop`/`timeout`/`open`/`report`
//! write `<server_root>/profiler/<id>/{profile.html,profile.json,report.md}`
//! and refresh `profiler/latest.{html,json,md}` (`open`/`report` leave the
//! session running).
//!
//! A dedicated worker owns Session startup/teardown, perf maps, symbolizers,
//! plugin file metadata, rendering and atomic file publication. The tick
//! thread captures only its own bounded counters/phase summaries and queues
//! requests. Command replies name the paths immediately; write failures and
//! the completed findings summary are logged by the worker.
//!
//! The live viewer (`beichen.profiler.http-enabled`) is a GET-only
//! responder on `beichen.profiler.http-bind` running on its own small
//! runtime (the tick thread owns no tokio context):
//! `/p/<token>/` serves the single-file viewer (it fetches `data.json`
//! beside itself every 5 s), `/p/<token>/data.json` a fresh
//! `beichen-profile/1` document; anything else — and every token but the
//! live session's random 128-bit one — is a 404.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, atomic::{AtomicU8, Ordering}, mpsc};
use std::time::{Duration, Instant};

use beichen_profiler::report::{EntryRec, ImportRec, PluginRec, ReportInput, SpikeRec};
use beichen_profiler::{Meta, PluginMeta, SamplerConfig, Session, ThreadFilter};

use crate::domains::{PlayerSet, RuntimeServices, ServerCore, WorldSet};
use crate::hooks::PluginProfileStats;

const TICK_LOG: usize = 72_000;

type PluginStatsVec = Vec<PluginProfileStats>;

/// Slow ticks recorded while one `/profiler` session is active, kept
/// independent of the since-boot live ring in `crate::profile`:
///
/// - `top` — the session's slowest 32 ticks, wall-descending (the report's
///   Slowest-ticks table; `beichen_profiler` caps that table at 32).
///   Bounded so slow ticks after the session's worst ones cannot evict
///   them from a 256-entry live ring: the table keeps the session's true
///   worst ticks even after that ring wraps many times over.
/// - `recent` — the newest 10 session ticks, chronological (backing
///   `/profiler spikes` while a session runs; it displays at most 10).
///
/// A fresh store is created by every `start`, so pre-session spikes (the
/// startup burst used to fill the whole table) and a previous session's
/// spikes never enter a report, and dropping the session discards the
/// store. The live ring and its slow-tick WARN/counters keep recording
/// regardless of any session.
#[derive(Default)]
struct SessionSpikes {
    top: Vec<SpikeRec>,
    recent: VecDeque<SpikeRec>,
}

/// Slowest ticks retained for the report's Slowest-ticks table.
const SESSION_SPIKE_TOP: usize = 32;
/// Newest session ticks retained for `/profiler spikes` (its display cap).
const SESSION_SPIKE_RECENT: usize = 10;

impl SessionSpikes {
    /// Record one slow tick that finished while the session was active.
    /// Cold path (slow ticks only): `recent` clones always; `top` clones
    /// only when the tick qualifies for the slowest 32 — a rejected tick
    /// pays no clone, and insertion shifts at most 31 records.
    fn record(&mut self, rec: &SpikeRec) {
        if self.recent.len() == SESSION_SPIKE_RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(rec.clone());
        // First index whose wall is NOT >= the new tick's: equal walls
        // keep the earlier tick, so a table full of ties rejects equals.
        let pos = self.top.partition_point(|r| r.wall_ms >= rec.wall_ms);
        if pos < SESSION_SPIKE_TOP {
            self.top.insert(pos, rec.clone());
            self.top.truncate(SESSION_SPIKE_TOP);
        }
    }

    /// The session's slowest ticks, wall-descending (at most 32).
    fn top(&self) -> &[SpikeRec] {
        &self.top
    }

    /// The newest session ticks, oldest first (at most 10).
    fn recent(&self) -> &VecDeque<SpikeRec> {
        &self.recent
    }
}

/// One live `/profiler start` session on `Server` (`Server.profiler`).
pub struct Profiling {
    worker: mpsc::Sender<WorkerMsg>,
    state: Arc<AtomicU8>,
    /// Report id (`profiler-<utc>`); names `<server_root>/profiler/<id>/`.
    pub id: String,
    /// `--comment` text, verbatim into `meta.comment`.
    pub comment: String,
    /// `interval_us` of the session, for `meta` and `/profiler info`.
    pub interval_us: u32,
    /// `"tick"` | `"all"` — `meta.threads` and `/profiler info`.
    pub threads_label: &'static str,
    /// `--only-ticks-over` floor, for `meta` and `/profiler info`.
    pub only_ticks_over_ms: Option<u32>,
    /// UTC timestamp the session started, for `meta.started_utc`.
    pub started_utc: String,
    started: Instant,
    /// Wall-clock deadline of a `--timeout` session (`tick_nudge` closes it).
    deadline: Option<Instant>,
    /// Set inside `tick_finished` once `deadline` passed; `tick_nudge` reads
    /// it right after (it needs `&mut Server` for the write-out).
    timed_out: bool,
    /// `[tick_no, wall_us, cpu_us, players]` per finished tick — the
    /// report's `ticks[]` timeline, newest 72 000 kept.
    tick_log: VecDeque<(u64, u64, u64, u32)>,
    /// Slow ticks that finished during this session (report table +
    /// `/profiler spikes` while running); see [`SessionSpikes`].
    session_spikes: SessionSpikes,
    /// The HTTP viewer's 128-bit path token; `None` when the viewer is off.
    pub token: Option<u128>,
    /// Cancel flag for the viewer task: dropped sessions stop serving
    /// immediately.
    pub viewer_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// The session fields the report needs that are not the `Profile` itself.
/// `report_input` borrows `&mut Server` for the plugin-stat reads, so it
/// cannot hold `&Profiling` (a `Server` field) at the same time — the
/// metadata is cloned out first (`stop` moves it instead).
struct SessionMeta {
    id: String,
    comment: String,
    interval_us: u32,
    threads: String,
    only_ticks_over_ms: Option<u32>,
    started_utc: String,
    duration_ms: u64,
    ticks: Vec<(u64, u64, u64, u32)>,
    /// Session-scoped slowest ticks (see [`SessionSpikes`]), cloned out
    /// for both mid-session snapshots and the final `stop` report.
    spikes: Vec<SpikeRec>,
}

impl Profiling {
    /// Whether the background worker has finished preparing the sampler.
    pub fn is_sampling(&self) -> bool {
        self.state.load(Ordering::Acquire) == 1
    }

    /// `Session::tick_finished` forwarder + the per-tick log append —
    /// called from `crate::profile::finish_tick` once per tick.
    #[inline]
    pub fn tick_finished(&mut self, tick: u64, wall_ns: u64, cpu_ns: u64, players: u32) {
        let _ = self.worker.send(WorkerMsg::Tick(tick, wall_ns));
        if self.tick_log.len() == TICK_LOG {
            self.tick_log.pop_front();
        }
        self.tick_log
            .push_back((tick, wall_ns / 1_000, cpu_ns / 1_000, players));
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            // Marked for `tick_nudge` in the same call — `finish_tick` runs
            // it right after (it needs `&mut Server` for the write-out).
            self.deadline = None;
            self.timed_out = true;
        }
    }

    /// Record one slow tick for this session's report/spikes scope.
    /// Called from `crate::profile::log_slow_tick` only while this
    /// session is the live one, so the session boundary is exactly
    /// "`services.profiler` was present when the tick finished".
    pub fn record_spike(&mut self, rec: &SpikeRec) {
        self.session_spikes.record(rec);
    }

    /// Milliseconds since the session started (`/profiler info`).
    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Clone the report metadata out of the session for a mid-session
    /// snapshot (`open`/`report`/the live `data.json`).
    fn meta(&self) -> SessionMeta {
        SessionMeta {
            id: self.id.clone(),
            comment: self.comment.clone(),
            interval_us: self.interval_us,
            threads: self.threads_label.to_string(),
            only_ticks_over_ms: self.only_ticks_over_ms,
            started_utc: self.started_utc.clone(),
            duration_ms: self.elapsed_ms(),
            ticks: self.tick_log.iter().copied().collect(),
            spikes: self.session_spikes.top().to_vec(),
        }
    }
}
impl Drop for Profiling {
    fn drop(&mut self) {
        if let Some(stop) = &self.viewer_stop {
            stop.store(true, Ordering::Relaxed);
        }
        let _ = self.worker.send(WorkerMsg::Cancel(self.id.clone()));
    }
}

enum WorkerMsg {
    Start(String, SamplerConfig, Arc<AtomicU8>),
    Tick(u64, u64),
    Report(Box<ReportJob>),
    Cancel(String),
}

struct ReportJob {
    id: String,
    root: PathBuf,
    input: ReportInput,
    stats: PluginStatsVec,
    plugin_files: Vec<(String, PathBuf)>,
    stop: bool,
    reply: Option<tokio::sync::oneshot::Sender<Vec<u8>>>,
}

/// The sampler is process-global, so one worker serializes its lifecycle and
/// output. No Session/Symbolizer crosses threads. Start, stop, cancel and a
/// subsequent start stay ordered even while files are being built.
fn worker() -> Result<mpsc::Sender<WorkerMsg>, String> {
    static WORKER: LazyLock<Result<mpsc::Sender<WorkerMsg>, String>> = LazyLock::new(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("profiler-reports".into()).spawn(move || {
            let mut live: Option<(String, Session)> = None;
            while let Ok(msg) = rx.recv() {
                match msg {
                    WorkerMsg::Start(id, config, state) => {
                        match Session::start(config) {
                            Ok(session) => {
                                match beichen_profiler::stack_read_mode() {
                                    beichen_profiler::StackReadMode::RemoteVm => tracing::info!(
                                        %id,
                                        "profiler: stacks are read with process_vm_readv"
                                    ),
                                }
                                live = Some((id, session));
                                state.store(1, Ordering::Release);
                            }
                            Err(error) => {
                                tracing::error!(%id, %error, "profiler failed to start");
                                state.store(2, Ordering::Release);
                            }
                        }
                    }
                    WorkerMsg::Tick(tick, wall) => {
                        if let Some((_, session)) = &live {
                            session.tick_finished(tick, wall);
                        }
                    }
                    WorkerMsg::Cancel(id) => {
                        if live.as_ref().is_some_and(|(current, _)| *current == id) {
                            // Drop tears down sampling without symbolizing a cancelled session.
                            live = None;
                        }
                    }
                    WorkerMsg::Report(job) => {
                        let ReportJob { id, root, mut input, stats, plugin_files, stop, reply } = *job;
                        if !live.as_ref().is_some_and(|(current, _)| *current == id) {
                            tracing::error!(%id, "profiler report unavailable: session did not start");
                            continue;
                        }
                        let profile = if stop {
                            live.take().unwrap().1.stop()
                        } else {
                            live.as_ref().unwrap().1.snapshot()
                        };
                        input.meta.host = beichen_profiler::HostMeta {
                            cpu_model: cpu_model(),
                            cores: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(0),
                            mem_total_mb: mem_total_mb(),
                        };
                        input.meta.rss_mb = rss_mb();
                        input.meta.symbols = profile.symbols.as_str().into();
                        input.meta.dropped_samples = profile.dropped_samples;
                        input.meta.truncated_stacks_pct = profile.truncated_stacks_pct;
                        input.profile = profile;
                        input.plugins = plugin_recs(stats);
                        input.meta.plugins = plugin_files.into_iter().map(|(name, path)| PluginMeta {
                            name, wasm_bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
                        }).collect();
                        if let Some(reply) = reply {
                            let mut json = Vec::new();
                            if beichen_profiler::write_json(&input, &mut json).is_ok() {
                                let _ = reply.send(json);
                            }
                        } else {
                            match write_reports(&root, &id, &input) {
                                Ok(summary) => tracing::info!("{summary}"),
                                Err(error) => tracing::error!(%id, %error, "profiler report write failed"),
                            }
                        }
                    }
                }
            }
        }).map_err(|e| format!("spawn profiler worker: {e}"))?;
        Ok(tx)
    });
    WORKER.clone()
}

fn writing_reply(root: &Path, id: &str) -> String {
    let dir = root.join("profiler").join(id);
    format!("profile {id}: {}, {}, {}\nwriting reports in background",
        dir.join("profile.html").display(), dir.join("profile.json").display(),
        dir.join("report.md").display())
}


/// Start a session: the sampler config comes from the parsed flags (the
/// `default_interval_ms` knob is resolved by the caller). Errors are the
/// command's error line verbatim.
pub fn start_on(
    core: &ServerCore,
    services: &mut RuntimeServices,
    interval_ms: u32,
    threads: ThreadFilter,
    only_ticks_over_ms: Option<u32>,
    timeout: Option<Duration>,
    comment: String,
) -> Result<String, String> {
    if let Some(p) = &services.profiler {
        return Err(format!("a profiling session is already running ({})", p.id));
    }
    if only_ticks_over_ms.is_some() && threads == ThreadFilter::All {
        return Err(
            "--only-ticks-over forces --thread tick: samples are kept per tick of the tick thread"
                .into(),
        );
    }
    let worker = worker()?;
    let state = Arc::new(AtomicU8::new(0));

    let id = report_id();
    let started_utc = utc_now();
    let pf = &core.knobs.beichen.profiler;
    let (token, viewer_stop) = if pf.http_enabled {
        let token = rand_token();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if spawn_viewer(&pf.http_bind, token, stop.clone(), services.viewer_tx.clone()) {
            (Some(token), Some(stop))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    worker
        .send(WorkerMsg::Start(
            id.clone(),
            SamplerConfig {
                interval_us: interval_ms.saturating_mul(1000),
                threads,
                only_ticks_over_ms,
                ..SamplerConfig::default()
            },
            state.clone(),
        ))
        .map_err(|_| "profiler worker stopped")?;

    services.profiler = Some(Profiling {
        worker,
        state,
        id: id.clone(),
        comment,
        interval_us: interval_ms.saturating_mul(1000),
        threads_label: if threads == ThreadFilter::All { "all" } else { "tick" },
        only_ticks_over_ms,
        started_utc,
        started: Instant::now(),
        deadline: timeout.map(|t| Instant::now() + t),
        timed_out: false,
        tick_log: VecDeque::new(),
        session_spikes: SessionSpikes::default(),
        token,
        viewer_stop,
    });
    services.tick_profile.set_profiling(true);
    plugin_profiling(services, true);
    Ok(id)
}

pub fn stop_on(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
) -> Result<String, String> {
    let Some(p) = services.profiler.take() else {
        return Err("no profiling session is running".into());
    };
    if let Some(stop) = &p.viewer_stop {
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    services.tick_profile.set_profiling(false);
    plugin_profiling(services, false);
    let stats = take_plugin_stats(services);
    let plugin_files = plugin_meta(services);
    let mut meta = p.meta();
    let input = report_input(core, worlds, players, services, &mut meta);
    let root = server_root(core);
    let reply = writing_reply(&root, &meta.id);
    p.worker
        .send(WorkerMsg::Report(Box::new(ReportJob {
            id: meta.id,
            root,
            input,
            stats,
            plugin_files,
            stop: true,
            reply: None,
        })))
        .map_err(|_| "profiler worker stopped")?;
    Ok(reply)
}

fn snapshot_report(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
    reply: Option<tokio::sync::oneshot::Sender<Vec<u8>>>,
) -> Result<String, String> {
    let Some(p) = services.profiler.as_ref() else {
        return Err("no profiling session is running".into());
    };
    let mut meta = p.meta();
    let worker = p.worker.clone();
    let stats = peek_plugin_stats(services);
    let plugin_files = plugin_meta(services);
    let input = report_input(core, worlds, players, services, &mut meta);
    let root = server_root(core);
    let text = writing_reply(&root, &meta.id);
    worker
        .send(WorkerMsg::Report(Box::new(ReportJob {
            id: meta.id,
            root,
            input,
            stats,
            plugin_files,
            stop: false,
            reply,
        })))
        .map_err(|_| "profiler worker stopped")?;
    Ok(text)
}

pub fn open_on(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
) -> Result<String, String> {
    let link = services.profiler.as_ref().and_then(|p| {
        p.token
            .map(|t| format!("{}/p/{t:032x}/", public_base(&core.knobs.beichen.profiler)))
    });
    let summary = snapshot_report(core, worlds, players, services, None)?;
    Ok(match link {
        Some(l) => format!("live view: {l}\n{summary}"),
        None => summary,
    })
}

pub fn report_on(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
) -> Result<String, String> {
    snapshot_report(core, worlds, players, services, None)
}

pub fn cancel_on(services: &mut RuntimeServices) -> Result<String, String> {
    let Some(p) = services.profiler.take() else {
        return Err("no profiling session is running".into());
    };
    if let Some(stop) = &p.viewer_stop {
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    services.tick_profile.set_profiling(false);
    plugin_profiling(services, false);
    take_plugin_stats(services);
    Ok(format!("profiling session {} cancelled — nothing written", p.id))
}

pub fn info_on(services: &RuntimeServices) -> String {
    match &services.profiler {
        None => "no profiling session is running".into(),
        Some(p) => format!(
            "session {}: {:.1}s elapsed, interval {}µs, threads {}, only-ticks-over {}, comment {:?}",
            p.id,
            p.elapsed_ms() as f64 / 1000.0,
            p.interval_us,
            p.threads_label,
            p.only_ticks_over_ms.map_or("off".into(), |ms| format!("{ms}ms")),
            p.comment,
        ),
    }
}

pub fn spikes_on(services: &RuntimeServices) -> String {
    // While a session runs, show only ticks recorded during it (the
    // session-scoped store); otherwise the independent since-boot live
    // ring. Either way: newest first, at most 10 rows, same format.
    let rows: Vec<&SpikeRec> = match &services.profiler {
        Some(p) => p.session_spikes.recent().iter().rev().take(10).collect(),
        None => services.tick_profile.spikes().iter().rev().take(10).collect(),
    };
    if rows.is_empty() {
        return "no slow ticks recorded".into();
    }
    let mut out = String::from("slow ticks (newest first):\n");
    for r in rows {
        out += &format!(
            "  tick {} {:.1} ms (cpu {:.1} runq {:.1} blocked {:.1}) dominant {} | players {} entities {} pending-io {}\n",
            r.tick, r.wall_ms, r.cpu_ms, r.runq_ms, r.blocked_ms,
            r.dominant_phase, r.players, r.entities, r.pending_io,
        );
    }
    out
}

pub fn tick_nudge_on(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
) -> Option<String> {
    let timed = services.profiler.as_ref().is_some_and(|p| p.timed_out);
    if services.profiler.as_ref().is_some_and(|p| p.state.load(Ordering::Acquire) == 2) {
        let _ = cancel_on(services);
        return Some("profiler failed to start; see server log".into());
    }
    if timed {
        match stop_on(core, worlds, players, services) {
            Ok(summary) => return Some(format!("session timed out; {summary}")),
            Err(e) => return Some(format!("session timeout close failed: {e}")),
        }
    }
    None
}

// ---------------------------------------------------------------------------

/// `profiler-<yyyymmdd>-<hhmmss>` — filesystem- and sort-friendly.
fn report_id() -> String {
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil date from unix seconds (Howard Hinnant's algorithm) — no chrono.
    let days = (d / 86400) as i64;
    let secs = d % 86400;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "profiler-{year:04}{m:02}{:02}-{:02}{:02}{:02}-{:x}-{:x}",
        doy - (153 * mp + 2) / 5 + 1,
        secs / 3600,
        secs % 3600 / 60,
        secs % 60,
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}

/// RFC-3339-ish UTC timestamp (`meta.started_utc`).
fn utc_now() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (d / 86400) as i64;
    let secs = d % 86400;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{m:02}-{:02}T{:02}:{:02}:{:02}Z",
        doy - (153 * mp + 2) / 5 + 1,
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// `<server_root>` — the directory `world_dir` lives in (`world_dir`
/// itself when it has no parent, e.g. a bare `world`).
fn server_root(core: &ServerCore) -> PathBuf {
    core.config
        .world_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn plugin_meta(services: &RuntimeServices) -> Vec<(String, PathBuf)> {
    services
        .game
        .as_deref()
        .map(|g| g.profiler_plugin_files())
        .unwrap_or_default()
}

fn plugin_profiling(services: &mut RuntimeServices, on: bool) {
    if let Some(g) = services.game.as_deref_mut() {
        g.set_plugin_profiling(on);
    }
}

fn take_plugin_stats(services: &mut RuntimeServices) -> PluginStatsVec {
    services
        .game
        .as_deref_mut()
        .map(|g| g.take_plugin_stats())
        .unwrap_or_default()
}

fn peek_plugin_stats(services: &RuntimeServices) -> PluginStatsVec {
    services
        .game
        .as_deref()
        .map(|g| g.peek_plugin_stats())
        .unwrap_or_default()
}

fn plugin_recs(stats: PluginStatsVec) -> Vec<PluginRec> {
    stats
        .into_iter()
        .map(|st| {
            let mut calls = st.calls;
            let mut by_entry: Vec<EntryRec> = st
                .by_entry
                .into_iter()
                .map(|(entry, (n, ns))| EntryRec {
                    entry,
                    calls: n,
                    guest_ms: ns as f64 / 1e6,
                })
                .collect();
            by_entry.sort_by(|a, b| a.entry.cmp(&b.entry));
            calls = calls.max(by_entry.iter().map(|e| e.calls).sum());
            let mut by_import: Vec<ImportRec> = st
                .by_import
                .into_iter()
                .map(|(import, (n, ns))| ImportRec {
                    import,
                    calls: n,
                    ms: ns as f64 / 1e6,
                })
                .collect();
            by_import.sort_by(|a, b| a.import.cmp(&b.import));
            PluginRec {
                name: st.name,
                calls,
                guest_cpu_ms: st.guest_cpu_ns as f64 / 1e6,
                guest_wall_ms: st.guest_wall_ns as f64 / 1e6,
                host_ms: st.host_ns as f64 / 1e6,
                by_entry,
                by_import,
            }
        })
        .collect()
}

fn report_input(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &RuntimeServices,
    p: &mut SessionMeta,
) -> ReportInput {
    let player_count = players.players.len() as u32;
    let entities: u32 = worlds.levels.iter().map(|l| l.entities.len() as u32).sum();
    let chunks: u32 = worlds.levels.iter().map(|l| l.world.chunks.len() as u32).sum();
    let mut phases: Vec<beichen_profiler::PhaseRec> = Vec::new();
    let tp = &services.tick_profile;
    let span = core.tick_count.min(1200) as usize;
    if span > 0 {
        let mut total = 0.0f64;
        let mut rows = Vec::new();
        let legend: Vec<(u8, String)> = (0..crate::tick_phase::label::SLOTS as u8)
            .map(|id| (id, crate::tick_phase::phase::name(id)))
            .collect();
        for (id, name) in legend {
            let (avg, max) = tp.slot_stats(core.tick_count, id, 1200);
            let cpu = tp.cpu_avg(id);
            let blk = tp.blk_avg(id);
            if avg == 0.0 && cpu == 0.0 && blk == 0.0 {
                continue;
            }
            total += avg;
            rows.push(beichen_profiler::PhaseRec {
                id: id as u32,
                name,
                wall_ms_avg: avg,
                wall_ms_max: max,
                cpu_ms_avg: cpu,
                blocked_ms_avg: blk,
                pct: 0.0,
            });
        }
        for r in rows.iter_mut() {
            r.pct = 100.0 * r.wall_ms_avg / total.max(1e-9);
        }
        phases = rows;
    }
    let phase_names: Vec<String> = crate::tick_phase::label::legend()
        .into_iter()
        .map(|(id, name)| format!("{id}:{name}"))
        .collect();
    // Session-scoped slowest ticks (captured from `start` on; snapshot
    // and stop both arrive here via `SessionMeta`): never the since-boot
    // live ring, whose pre-session startup spikes used to fill all 32
    // rows — and unaffected by that ring wrapping during a long session.
    let mut spikes = std::mem::take(&mut p.spikes);
    spikes.sort_by(|a, b| b.wall_ms.total_cmp(&a.wall_ms));
    spikes.truncate(SESSION_SPIKE_TOP);
    ReportInput {
        meta: Meta {
            id: p.id.clone(),
            server_sha: option_env!("BEICHEN_GIT_SHA").unwrap_or("unknown").to_string(),
            mc_version: mc_data::GAME_VERSION.to_string(),
            started_utc: std::mem::take(&mut p.started_utc),
            duration_ms: p.duration_ms,
            interval_us: p.interval_us,
            threads: std::mem::take(&mut p.threads),
            only_ticks_over_ms: p.only_ticks_over_ms,
            comment: std::mem::take(&mut p.comment),
            players: player_count,
            entities,
            chunks_loaded: chunks,
            view_distance: core.config.view_distance.max(0) as u32,
            simulation_distance: core.config.simulation_distance.max(0) as u32,
            base: "beichenmc".into(),
            ..Meta::default()
        },
        profile: Default::default(),
        ticks: std::mem::take(&mut p.ticks),
        phases,
        spikes,
        plugins: Vec::new(),
        phase_names,
    }
}

/// Write `profiler/<id>/{profile.html,profile.json,report.md}` and refresh
/// `profiler/latest.*`; the reply starts with the session and all three paths,
/// followed by the ≤ 3,500-char summary (findings, self-time frames, phases).
fn write_reports(root: &Path, id: &str, input: &ReportInput) -> Result<String, String> {
    let dir = root.join("profiler").join(id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let mut html = Vec::new();
    beichen_profiler::write_html(input, &mut html).map_err(|e| format!("render profile.html: {e}"))?;
    let mut json = Vec::new();
    beichen_profiler::write_json(input, &mut json).map_err(|e| format!("render profile.json: {e}"))?;
    let mut md = Vec::new();
    beichen_profiler::write_markdown(input, &mut md).map_err(|e| format!("render report.md: {e}"))?;
    write_file(&dir.join("profile.html"), &html)?;
    write_file(&dir.join("profile.json"), &json)?;
    write_file(&dir.join("report.md"), &md)?;
    let latest = root.join("profiler");
    write_file(&latest.join("latest.html"), &html)?;
    write_file(&latest.join("latest.json"), &json)?;
    write_file(&latest.join("latest.md"), &md)?;
    Ok(format!(
        "profile {id}: {}/profile.html, {}/profile.json, {}/report.md\n{}",
        dir.display(),
        dir.display(),
        dir.display(),
        summary(input, &md)
    ))
}

/// The chat-facing summary: the `## Findings` block of the markdown report
/// (the rules live in `write_markdown` — reusing its text keeps the chat
/// lines identical to the file), the top 10 frames by self time across
/// every sampled thread and the top 5 phases. Hard cap 3,500 chars.
fn summary(input: &ReportInput, md: &[u8]) -> String {
    let mut out = String::with_capacity(1200);
    // `## Findings` … up to the next `##` heading.
    let text = String::from_utf8_lossy(md);
    if let Some(start) = text.find("## Findings") {
        let rest = &text[start + "## Findings".len()..];
        let end = rest.find("\n## ").unwrap_or(rest.len());
        out += "findings:";
        for line in rest[..end].lines().take(12) {
            if !line.trim().is_empty() {
                out += &format!("\n {}", line.trim());
            }
        }
        out += "\n";
    }
    // Self time per frame name over every thread's tree.
    let mut by_name: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    fn walk<'a>(n: &'a beichen_profiler::Node, out: &mut std::collections::HashMap<&'a str, u64>) {
        *out.entry(n.name.as_str()).or_default() += n.self_samples;
        for c in &n.children {
            walk(c, out);
        }
    }
    for t in &input.profile.threads {
        for n in &t.tree.roots {
            walk(n, &mut by_name);
        }
    }
    let total = input
        .profile
        .threads
        .iter()
        .map(|t| t.samples)
        .sum::<u64>()
        .max(1) as f64;
    let mut tops: Vec<(&str, u64)> = by_name.into_iter().collect();
    tops.sort_by(|a, b| b.1.cmp(&a.1));
    out += "top frames (self %):";
    for (name, n) in tops.iter().take(10) {
        out += &format!("\n  {name} {:.1}%", *n as f64 / total * 100.0);
    }
    let mut phases: Vec<&beichen_profiler::PhaseRec> = input.phases.iter().collect();
    phases.sort_by(|a, b| b.pct.total_cmp(&a.pct));
    out += "\ntop phases:";
    for p in phases.into_iter().take(5) {
        out += &format!("\n  {} {:.2} ms avg ({:.1}%)", p.name, p.wall_ms_avg, p.pct);
    }
    if out.len() > 3_400 {
        let mut end = 3_400;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // Publish complete files so asynchronous writers and live readers never
    // observe a truncated JSON/HTML document. The single worker owns the temp.
    let tmp = path.with_extension(format!("{}.tmp", path.extension().unwrap_or_default().to_string_lossy()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("publish {}: {e}", path.display()))
}

/// Resident set size, MiB (`/proc/self/status` `VmRSS`; 0 off Linux).
fn rss_mb() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|kb| kb.parse::<u64>().ok())
        .unwrap_or(0)
        / 1024
}

/// First `model name` of `/proc/cpuinfo` (host meta; empty off Linux).
fn cpu_model() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|c| {
            c.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split(':').nth(1))
                .map(|m| m.trim().to_string())
        })
        .unwrap_or_default()
}

/// `MemTotal` of `/proc/meminfo` in MiB (0 off Linux).
fn mem_total_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|c| {
            c.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<u64>().ok())
        })
        .unwrap_or(0)
        / 1024
}

/// Parse a Linux cgroup memory limit file (`/sys/fs/cgroup/memory.max` or cgroup v1
/// `memory.limit_in_bytes`) into MiB. Returns `None` for `"max"`, unparseable text,
/// `0`, or kernel "unlimited" sentinel values (`>= 1 << 60`).
pub fn parse_cgroup_memory_limit_mb(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("max") {
        return None;
    }
    let bytes = trimmed.parse::<u64>().ok()?;
    // Linux cgroup v1 exposes ~2^63-4096 when unconstrained; ignore >= 1 EiB.
    if bytes == 0 || bytes >= (1u64 << 60) {
        return None;
    }
    let mb = bytes / (1024 * 1024);
    (mb > 0).then_some(mb)
}

/// Effective memory ceiling available to this server container/host in MiB.
///
/// Precedence:
/// 1. `BEICHEN_CONTAINER_MEMORY_MB` environment override (when a positive integer).
/// 2. Linux cgroup v2 (`/sys/fs/cgroup/memory.max`) or cgroup v1
///    (`/sys/fs/cgroup/memory/memory.limit_in_bytes`), clamped to `/proc/meminfo` `MemTotal`.
/// 3. Host `/proc/meminfo` `MemTotal` when cgroup is unconstrained (`max`).
/// 4. `None` when unavailable (e.g. non-Linux hosts without an override).
pub fn container_memory_limit_mb() -> Option<u64> {
    if let Ok(raw) = std::env::var("BEICHEN_CONTAINER_MEMORY_MB")
        && let Ok(mb) = raw.trim().parse::<u64>()
        && mb > 0
    {
        return Some(mb);
    }
    let cgroup_mb = std::fs::read_to_string("/sys/fs/cgroup/memory.max")
        .ok()
        .and_then(|s| parse_cgroup_memory_limit_mb(&s))
        .or_else(|| {
            std::fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes")
                .ok()
                .and_then(|s| parse_cgroup_memory_limit_mb(&s))
        });
    let host_mb = {
        let m = mem_total_mb();
        (m > 0).then_some(m)
    };
    match (cgroup_mb, host_mb) {
        (Some(c), Some(h)) => Some(c.min(h)),
        (Some(c), None) => Some(c),
        (None, Some(h)) => Some(h),
        (None, None) => None,
    }
}

/// 128 bits of OS randomness for the viewer path token.
fn rand_token() -> u128 {
    rand::random::<u128>()
}

/// Constant-time byte-slice equality (for secret token paths).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// The link's public base: `http.public-url` when configured, else
/// `http://<bind>` (a `0.0.0.0` bind reads as `127.0.0.1` for the link).
fn public_base(pf: &beichen_paper::BeichenProfiler) -> String {
    if !pf.http_public_url.is_empty() {
        return pf.http_public_url.trim_end_matches('/').to_string();
    }
    let bind = pf.http_bind.trim_start_matches("http://");
    let bind = if bind.starts_with("0.0.0.0") {
        bind.replacen("0.0.0.0", "127.0.0.1", 1)
    } else {
        bind.to_string()
    };
    format!("http://{bind}")
}

// ---------------------------------------------------------------------------
// Live viewer — GET-only responder on `beichen.profiler.http-bind`.
//
// The tick thread owns no tokio runtime (the testkit harness drives ticks
// on the test thread too), so the responder runs its own single-thread
// runtime on a `beichen-prof-http` thread. The session's token is the whole
// ACL. `/p/<t>/` serves the embedded viewer, `/p/<t>/data.json` a live
// `beichen-profile/1` document. The tick thread captures server/plugin counters
// on demand via viewer_tx; the report worker snapshots and serializes sampling
// data, so neither sampling nor symbolizer locks can delay a tick.
// ---------------------------------------------------------------------------

/// Request the tick thread send a fresh snapshot to a waiting viewer.
/// Carries the oneshot the HTTP task awaits; `Server::pump_events` drains
/// the channel (`crate::profiler::drain_viewer`).
pub enum ViewerMsg {
    /// Respond with the serialized `beichen-profile/1` document.
    Snapshot(tokio::sync::oneshot::Sender<Vec<u8>>),
}

/// Spawn the responder thread. `viewer_tx` is the channel the tick thread
/// drains for `Snapshot` requests. `false` on a spawn failure (the session
/// then runs with no viewer and `open` prints only the file path).
pub fn spawn_viewer(
    bind: &str,
    token: u128,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    viewer_tx: tokio::sync::mpsc::UnboundedSender<ViewerMsg>,
) -> bool {
    let bind = bind.to_string();
    std::thread::Builder::new()
        .name("beichen-prof-http".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::warn!("profiler viewer runtime: {e}");
                    return;
                }
            };
            rt.block_on(viewer_loop(bind, token, stop, viewer_tx));
        })
        .is_ok()
}

/// Accept loop: 500 ms accept timeout so `stop` is observed even on an
/// idle listener; one connection task per request (close-delimited HTTP/1.1).
async fn viewer_loop(
    bind: String,
    token: u128,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    viewer_tx: tokio::sync::mpsc::UnboundedSender<ViewerMsg>,
) {
    use std::sync::atomic::Ordering;
    let addr: SocketAddr = match bind.parse() {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!("profiler http bind {bind:?}: {e}");
            return;
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("profiler http bind {bind}: {e}");
            return;
        }
    };
    const MAX_CONCURRENT_HTTP: usize = 16;
    const MAX_INFLIGHT_SNAPSHOTS: usize = 4;
    const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(2);
    const MAX_HEADER_BYTES: usize = 8192;

    tracing::info!("profiler viewer listening on http://{addr}/p/<redacted>/");
    let conn_sem = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HTTP));
    let snap_sem = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_INFLIGHT_SNAPSHOTS));
    let viewer_path = format!("/p/{token:032x}/");
    let data_path = format!("/p/{token:032x}/data.json");

    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let accept = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await;
        let Ok(Ok((mut stream, _))) = accept else {
            continue;
        };
        let Ok(permit) = conn_sem.clone().try_acquire_owned() else {
            use tokio::io::AsyncWriteExt;
            let resp = b"HTTP/1.1 503 Service Unavailable\r\ncontent-type: text/plain\r\ncontent-length: 11\r\nconnection: close\r\n\r\nserver busy";
            let _ = tokio::time::timeout(Duration::from_millis(200), stream.write_all(resp)).await;
            continue;
        };
        let viewer_tx = viewer_tx.clone();
        let snap_sem = snap_sem.clone();
        let viewer_path = viewer_path.clone();
        let data_path = data_path.clone();
        tokio::spawn(async move {
            let _permit = permit;
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = Vec::with_capacity(1024);
            let mut tmp = [0u8; 1024];
            let deadline = tokio::time::Instant::now() + HTTP_IO_TIMEOUT;
            loop {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    return;
                }
                match tokio::time::timeout(rem, stream.read(&mut tmp)).await {
                    Ok(Ok(0)) => break,
                    Ok(Ok(n)) => {
                        if buf.len() + n > MAX_HEADER_BYTES {
                            let resp = b"HTTP/1.1 431 Request Header Fields Too Large\r\ncontent-type: text/plain\r\ncontent-length: 17\r\nconnection: close\r\n\r\nheaders too large";
                            let _ = tokio::time::timeout(HTTP_IO_TIMEOUT, stream.write_all(resp)).await;
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n")
                            || buf.windows(2).any(|w| w == b"\n\n")
                        {
                            break;
                        }
                    }
                    _ => return,
                }
            }
            if buf.is_empty() {
                return;
            }
            let req = String::from_utf8_lossy(&buf);
            let first_line = req.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("");
            let (status, ctype, body): (&str, &str, Vec<u8>) = if !matches!(method, "GET" | "HEAD") {
                ("405 Method Not Allowed", "text/plain", b"method not allowed".to_vec())
            } else if ct_eq(path.as_bytes(), viewer_path.as_bytes()) {
                (
                    "200 OK",
                    "text/html; charset=utf-8",
                    beichen_profiler::report::VIEWER_HTML.as_bytes().to_vec(),
                )
            } else if ct_eq(path.as_bytes(), data_path.as_bytes()) {
                match snap_sem.try_acquire() {
                    Err(_) => ("503 Service Unavailable", "text/plain", b"server busy".to_vec()),
                    Ok(_snap_permit) => {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        if viewer_tx.send(ViewerMsg::Snapshot(tx)).is_err() {
                            ("503 Service Unavailable", "text/plain", b"server busy".to_vec())
                        } else {
                            match tokio::time::timeout(Duration::from_secs(2), rx).await {
                                Ok(Ok(json)) => ("200 OK", "application/json", json),
                                _ => (
                                    "503 Service Unavailable",
                                    "text/plain",
                                    b"snapshot timed out".to_vec(),
                                ),
                            }
                        }
                    }
                }
            } else {
                ("404 Not Found", "text/plain", b"not found".to_vec())
            };
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = tokio::time::timeout(HTTP_IO_TIMEOUT, async {
                let _ = stream.write_all(head.as_bytes()).await;
                if method != "HEAD" {
                    let _ = stream.write_all(&body).await;
                }
            })
            .await;
        });
    }
}

/// Tick-thread side: capture server counters for queued viewer requests.
/// The report worker snapshots the sampler and answers the oneshot.
/// Called from `Server::pump_events` once per tick.
pub fn drain_viewer_on(
    core: &ServerCore,
    worlds: &WorldSet,
    players: &PlayerSet,
    services: &mut RuntimeServices,
) {
    while let Ok(msg) = services.viewer_rx.try_recv() {
        match msg {
            ViewerMsg::Snapshot(reply) => {
                let _ = snapshot_report(core, worlds, players, services, Some(reply));
            }
        }
    }
}

#[cfg(test)]
mod memory_limit_tests {
    use super::parse_cgroup_memory_limit_mb;

    #[test]
    fn parses_cgroup_v2_and_v1_memory_limits() {
        assert_eq!(parse_cgroup_memory_limit_mb("max\n"), None);
        assert_eq!(parse_cgroup_memory_limit_mb("0\n"), None);
        assert_eq!(parse_cgroup_memory_limit_mb("9223372036854771712\n"), None);
        assert_eq!(parse_cgroup_memory_limit_mb("3221225472\n"), Some(3072));
        assert_eq!(parse_cgroup_memory_limit_mb("7516192768\n"), Some(7168));
        assert_eq!(parse_cgroup_memory_limit_mb("2415919104"), Some(2304));
        assert_eq!(parse_cgroup_memory_limit_mb("not-a-number"), None);
    }
}

#[cfg(test)]
mod session_spike_tests {
    use super::*;

    fn spike(tick: u64, wall_ms: f64) -> SpikeRec {
        SpikeRec { tick, wall_ms, ..Default::default() }
    }

    /// A fresh session store is empty: no pre-session (startup) tick can
    /// appear in its report, and a second session starts from empty too.
    #[test]
    fn session_spikes_empty_at_start_and_second_session() {
        let first = SessionSpikes::default();
        assert!(first.top().is_empty() && first.recent().is_empty());

        let mut second = SessionSpikes::default();
        second.record(&spike(900, 42.0));
        assert_eq!(second.top().len(), 1);
        assert_eq!(second.top()[0].tick, 900);
        assert_eq!(second.recent().back().unwrap().tick, 900);
    }

    /// The slowest-32 table survives the live ring wrapping many times
    /// over: an early session worst tick stays first after 300 later,
    /// smaller slow ticks (far past the 256-entry live ring depth).
    #[test]
    fn session_spikes_top_survives_live_ring_wrap() {
        let mut s = SessionSpikes::default();
        s.record(&spike(1, 500.0));
        for i in 0..300u64 {
            // Walls cycle 30..=59 ms — always over the slow-tick floor,
            // never near the session worst tick.
            s.record(&spike(2 + i, 30.0 + (i % 30) as f64));
        }
        let top = s.top();
        assert_eq!(top.len(), SESSION_SPIKE_TOP);
        assert_eq!(top[0].tick, 1, "earliest worst tick kept after wrap");
        assert_eq!(top[0].wall_ms, 500.0);
        // Ten 59 ms ticks follow, then 58s and 57s; the cut lands on a 56.
        assert!(top[1..11].iter().all(|r| r.wall_ms == 59.0));
        assert_eq!(top.last().unwrap().wall_ms, 56.0);
        assert!(top.windows(2).all(|w| w[0].wall_ms >= w[1].wall_ms), "wall-descending");
    }

    /// Exactly the 32 slowest are kept, worst first, as the table prints.
    #[test]
    fn session_spikes_top_keeps_exactly_the_slowest_32() {
        let mut s = SessionSpikes::default();
        for i in 0..40u64 {
            s.record(&spike(i + 1, 100.0 + i as f64)); // tick 40 is slowest (139 ms)
        }
        let ticks: Vec<u64> = s.top().iter().map(|r| r.tick).collect();
        assert_eq!(ticks.len(), SESSION_SPIKE_TOP);
        assert_eq!(ticks.first(), Some(&40));
        assert_eq!(ticks.last(), Some(&9), "139..=108 ms kept, 100..=107 evicted");
    }

    /// Ties at the cut keep the earlier tick; a strictly worse tick
    /// displaces the last tie.
    #[test]
    fn session_spikes_top_ties_keep_earlier_ticks() {
        let mut s = SessionSpikes::default();
        for tick in 1..=32 {
            s.record(&spike(tick, 50.0));
        }
        s.record(&spike(33, 50.0));
        assert!(s.top().iter().all(|r| r.tick <= 32), "equal 32nd tick does not displace");
        s.record(&spike(34, 51.0));
        assert_eq!(s.top()[0].tick, 34);
        assert_eq!(s.top().len(), SESSION_SPIKE_TOP);
        assert_eq!(s.top().last().unwrap().tick, 31, "tick 32 (last tie) evicted");
    }

    /// `/profiler spikes` during a session shows the newest 10 session
    /// ticks, newest first — small recent ticks included even when they
    /// never made the slowest-32 table.
    #[test]
    fn session_spikes_recent_is_newest_ten_chronological() {
        let mut s = SessionSpikes::default();
        for tick in 1..=25u64 {
            s.record(&spike(tick, 26.0));
        }
        let recent: Vec<u64> = s.recent().iter().map(|r| r.tick).collect();
        assert_eq!(recent.len(), SESSION_SPIKE_RECENT);
        assert_eq!(recent, (16..=25).collect::<Vec<_>>());
        let newest_first: Vec<u64> = s.recent().iter().rev().map(|r| r.tick).collect();
        assert_eq!(newest_first.first(), Some(&25));
    }
}
