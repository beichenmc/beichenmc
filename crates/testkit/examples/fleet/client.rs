//! Separate fleet client process for the `fleet` benchmark.
//!
//! Uses the shared wire helpers for handshakes and independently paced play.
//! - loopback addresses only (refuses to inject packets anywhere else);
//! - bots spawn in small staggered batches (5 every 100 ms, per-bot delay);
//! - every bot then runs a continuous paced loop: it keeps reading packets
//!   (teleports, keepalives, server pings, chunk batches, game events — all
//!   answered by `Bot::handle_play`) and emits one `ClientTickEnd` every
//!   50 ms (20 TPS) for the whole run, with no quiet/drain barriers;
//! - `walk`/`wasm`/`mixed`/`uhc`/`legacy`/`v26_2`/`v26_3`/`native` bots
//!   additionally send a seeded modest move step every tick toward a
//!   waypoint offset from their *latest* teleport position; all other
//!   scenarios (including `scatter`/`spread`) never move;
//! - each joined bot sends a real client-initiated play `PingRequest`
//!   (i64 nonce) roughly once a second and times the server's echoing
//!   `PongResponse` — a genuine request→response RTT sample. A bot with an
//!   unanswered ping for >10 s, no inbound packet for >60 s, or a closed /
//!   disconnected connection fails the whole run;
//! - stdin: `START` resets the measured window (wire counters, RTT samples,
//!   errors, window clock), `STOP` prints exactly one JSON object line to
//!   stdout, `QUIT` or stdin EOF ends the process (after `STOP` the bots
//!   keep draining until then). The only other stdout line ever printed is
//!   a single `READY` once every bot has entered play; all diagnostics go
//!   to stderr.
//!
//! Protocol classes: `mixed` (and non-walking `mixedwaves`) flies half
//! protocol 774 (even bot indices) and half 778; `legacy` flies all 774, `v26_2` all 776, `v26_3` all 777
//! (the Geyser Java-facing version) and `native` all 778; every other
//! scenario flies 778 only. The version-mix cases above (except
//! `mixedwaves`) walk identically to `mixed`.
//!
//! Env overrides (read once per process, fail closed on invalid values):
//! - `BEICHEN_FLEET_PROTOCOL` = `774|776|777|778|mixed` forces one protocol
//!   class (or the 774/778 alternation) for every bot, overriding the
//!   per-case class above. This is how a `spread` run flies translated
//!   774 clients instead of native 778. The proxy's translated-vs-
//!   passthrough counters (reported server-side) prove which class the
//!   packets actually took.
//! - `flight` case only: bots hold still until `START`, then fly a
//!   straight out-and-back route at `BEICHEN_FLEET_FLIGHT_SPEED_BPS`
//!   (default 48 blocks/s = one `MovePlayerPosRot` per client tick,
//!   `on_ground=false`, matching the spectator-flight diagnostic in
//!   `examples/flight.rs`), legs of `BEICHEN_FLEET_FLIGHT_LEGS_TICKS`
//!   ticks each (default 48), yaw -90 out / +90 back, then hold position.
//!   `flight` defaults to protocol 774 (translated); set
//!   `BEICHEN_FLEET_PROTOCOL=778` for the native comparison run. While
//!   flying, each bot tracks the chunks it actually holds
//!   (`LevelChunkWithLight` received minus `ForgetLevelChunk`), teleport
//!   corrections, chunk-batch ACKs fed back and view-entry-to-held delays
//!   (client ticks), reported additively in the `STOP` JSON under
//!   `flight`. The client computes the tracking footprint at its own
//!   position; only chunks observed on the wire count as held.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use beichen_proxy::framing::{McConn, PacketLimiter};
use beichen_via::{PlayClientbound, PlayServerbound, ProtocolVersion, ViaMappings};
use mc_protocol::packets::play_serverbound as sb;
use mc_protocol::{Decode, Encode};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::wire::{Bot, BotSpec, Counters, PacketIds};

/// Client tick period: one `ClientTickEnd` per bot per 50 ms (20 TPS).
const TICK_PERIOD: Duration = Duration::from_millis(50);
/// Bot spawn stagger: batches of this many bots, one batch every delay.
const SPAWN_BATCH: usize = 5;
const SPAWN_BATCH_DELAY: Duration = Duration::from_millis(100);
/// Client-initiated play ping cadence (~one per bot per second).
const PING_INTERVAL: Duration = Duration::from_secs(1);
/// A ping with no `PongResponse` for this long marks the bot unresponsive.
const PING_TIMEOUT: Duration = Duration::from_secs(10);
/// No inbound packet at all for this long marks the bot unresponsive
/// (joined bots hear a pong roughly every second, so this only fires when
/// the peer is truly silent or the bot never entered play).
const SILENCE_TIMEOUT: Duration = Duration::from_secs(60);
/// Deterministic waypoint seed base.
const FLEET_SEED: u64 = 332_303_982;

fn walking(case: &str) -> bool {
    matches!(
        case,
        "walk" | "wasm" | "mixed" | "uhc" | "legacy" | "v26_2" | "v26_3" | "native"
    )
}

fn version_for(case: &str, idx: usize) -> ProtocolVersion {
    match case {
        // `flight` defaults to the translated 774 class: the profile under
        // test is a translated spectator client. BEICHEN_FLEET_PROTOCOL=778
        // selects the native comparison run.
        "legacy" | "flight" => ProtocolVersion::V1_21_11, // 774
        "v26_2" => ProtocolVersion::V26_2,                 // 776
        "v26_3" => ProtocolVersion::V26_3,                 // 777 (Geyser Java-facing)
        "native" => ProtocolVersion::V26_4,                // 778
        "mixed" | "mixedwaves" if idx % 2 == 0 => ProtocolVersion::V1_21_11,
        _ => ProtocolVersion::V26_4,
    }
}

/// `BEICHEN_FLEET_PROTOCOL` override: one fixed class for every bot, or the
/// 774/778 alternation. Anything else fails closed before bots spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProtocolOverride {
    Fixed(ProtocolVersion),
    Mixed,
}

fn protocol_override() -> Result<Option<ProtocolOverride>> {
    match std::env::var("BEICHEN_FLEET_PROTOCOL") {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e.into()),
        Ok(s) => match s.trim() {
            "774" => Ok(Some(ProtocolOverride::Fixed(ProtocolVersion::V1_21_11))),
            "776" => Ok(Some(ProtocolOverride::Fixed(ProtocolVersion::V26_2))),
            "777" => Ok(Some(ProtocolOverride::Fixed(ProtocolVersion::V26_3))),
            "778" => Ok(Some(ProtocolOverride::Fixed(ProtocolVersion::V26_4))),
            "mixed" => Ok(Some(ProtocolOverride::Mixed)),
            other => bail!(
                "BEICHEN_FLEET_PROTOCOL must be 774, 776, 777, 778 or mixed, got {other:?}"
            ),
        },
    }
}

fn version_for_with(case: &str, idx: usize, ov: Option<ProtocolOverride>) -> ProtocolVersion {
    match ov {
        Some(ProtocolOverride::Fixed(v)) => v,
        Some(ProtocolOverride::Mixed) => {
            if idx % 2 == 0 {
                ProtocolVersion::V1_21_11
            } else {
                ProtocolVersion::V26_4
            }
        }
        None => version_for(case, idx),
    }
}

/// Spectator-flight parameters (`flight` case), from the environment with
/// the defaults documented in the module docs. Parsed once, fail closed.
#[derive(Clone, Copy, Debug)]
struct FlightParams {
    speed_bps: f64,
    legs_ticks: u32,
    view_distance: i32,
}

fn env_f64(key: &str, default: f64) -> Result<f64> {
    match std::env::var(key) {
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(e) => Err(e.into()),
        Ok(s) => s.parse().with_context(|| format!("{key} must be a number, got {s:?}")),
    }
}

fn env_i64(key: &str, default: i64) -> Result<i64> {
    match std::env::var(key) {
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(e) => Err(e.into()),
        Ok(s) => s.parse().with_context(|| format!("{key} must be an integer, got {s:?}")),
    }
}

fn flight_params(case: &str) -> Result<Option<FlightParams>> {
    if case != "flight" {
        return Ok(None);
    }
    let speed_bps = env_f64("BEICHEN_FLEET_FLIGHT_SPEED_BPS", 48.0)?;
    anyhow::ensure!(
        speed_bps.is_finite() && (1.0..=240.0).contains(&speed_bps),
        "BEICHEN_FLEET_FLIGHT_SPEED_BPS must be in 1..=240, got {speed_bps}"
    );
    let legs_ticks = env_i64("BEICHEN_FLEET_FLIGHT_LEGS_TICKS", 48)?;
    anyhow::ensure!(
        (1..=100_000).contains(&legs_ticks),
        "BEICHEN_FLEET_FLIGHT_LEGS_TICKS must be in 1..=100000, got {legs_ticks}"
    );
    let view = env_i64("BEICHEN_FLEET_VIEW_DISTANCE", 9)?;
    anyhow::ensure!(
        (2..=32).contains(&view),
        "BEICHEN_FLEET_VIEW_DISTANCE must be in 2..=32, got {view}"
    );
    Ok(Some(FlightParams {
        speed_bps,
        legs_ticks: legs_ticks as u32,
        view_distance: view as i32,
    }))
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn make_waypoints(bot_index: usize) -> Vec<(f64, f64)> {
    let mut rng = SplitMix64(
        FLEET_SEED
            ^ (bot_index as u64)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .wrapping_add(0xA076_1D64_78BD_642F),
    );
    (0..24)
        .map(|_| {
            (
                (rng.next_u64() % 13) as f64 - 6.0,
                (rng.next_u64() % 13) as f64 - 6.0,
            )
        })
        .collect()
}

fn percentile_nearest_rank(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((q * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

/// Per-bot flight summary slot, rewritten by the owning bot each tick so
/// `STOP` can report the last observed state without querying bot tasks.
#[derive(Clone, Copy, Default)]
struct FlightSlot {
    phase: u8, // 0 pre-start, 1 out, 2 back, 3 hold
    moves_sent: u64,
    teleports: u64,
    chunks_received: u64,
    forgets: u64,
    duplicates: u64,
    batch_acks: u64,
    teleport_acks: u64,
    gap_ticks: u64,
    /// -1 = never gapped (or no gap sample yet); set from `i64::MAX` seed.
    min_gap_blocks: i64,
    missing_at_stop: Option<u64>,
    catchup_ticks: Option<u64>,
    final_missing: Option<u64>,
    max_correction_blocks: f64,
}

/// Measured-window state shared by every bot task and the controller.
struct Shared {
    counters: Arc<Counters>,
    rtt_ms: Mutex<Vec<f64>>,
    errors: AtomicU64,
    /// Bumped on every `START`; a pong only counts toward the window it was
    /// pinged in, so a boundary-straddling sample never leaks across resets.
    generation: AtomicU64,
    window_start: Mutex<Instant>,
    /// Flight mode only: protocol number per bot index (native-vs-
    /// translated evidence on the client leg; the proxy counters in the
    /// server RESULT are the authoritative leg check).
    protocols: Vec<i32>,
    flight_slots: Mutex<Vec<FlightSlot>>,
    flight_delays_ticks: Mutex<Vec<u64>>,
    flight_params: Option<FlightParams>,
}

impl Shared {
    fn new(
        players: usize,
        flight_params: Option<FlightParams>,
        protocols: Vec<i32>,
    ) -> Self {
        Self {
            counters: Arc::new(Counters::new()),
            rtt_ms: Mutex::new(Vec::new()),
            errors: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            window_start: Mutex::new(Instant::now()),
            protocols,
            flight_slots: Mutex::new(vec![
                FlightSlot {
                    min_gap_blocks: i64::MAX,
                    ..FlightSlot::default()
                };
                players
            ]),
            flight_delays_ticks: Mutex::new(Vec::new()),
            flight_params,
        }
    }

    fn reset_window(&self) {
        self.counters.reset();
        let mut samples = self.rtt_ms.lock().expect("rtt mutex poisoned");
        self.generation.fetch_add(1, Ordering::Relaxed);
        samples.clear();
        if self.flight_params.is_some() {
            self.flight_delays_ticks
                .lock()
                .expect("flight delay mutex poisoned")
                .clear();
            // Per-bot slots keep counting: each bot reinitialises its own
            // tracker when it observes the generation bump.
        }
        *self.window_start.lock().expect("window mutex poisoned") = Instant::now();
    }

    fn record_rtt(&self, ms: f64, generation: u64) {
        let mut samples = self.rtt_ms.lock().expect("rtt mutex poisoned");
        if generation == self.generation.load(Ordering::Relaxed) {
            samples.push(ms);
        }
    }

    /// Print the single `STOP` JSON object line to stdout.
    fn emit_stop(&self, players: usize) {
        let (s2c, c2s) = self.counters.load();
        let mut samples = std::mem::take(&mut *self.rtt_ms.lock().expect("rtt mutex poisoned"));
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let duration_s = self
            .window_start
            .lock()
            .expect("window mutex poisoned")
            .elapsed()
            .as_secs_f64();
        let mut obj = serde_json::json!({
            "players": players,
            "rtt_samples": samples.len(),
            "rtt_p50_ms": percentile_nearest_rank(&samples, 0.50),
            "rtt_p99_ms": percentile_nearest_rank(&samples, 0.99),
            "c2s_bytes": c2s,
            "s2c_bytes": s2c,
            "duration_s": duration_s,
            "errors": self.errors.load(Ordering::Relaxed),
        });
        if let Some(p) = self.flight_params {
            let slots = self.flight_slots.lock().expect("flight slot mutex poisoned");
            let mut delays = std::mem::take(
                &mut *self.flight_delays_ticks
                    .lock()
                    .expect("flight delay mutex poisoned"),
            );
            delays.sort_unstable();
            let delay_at = |q: f64| -> u64 {
                if delays.is_empty() {
                    return 0;
                }
                let idx = ((q * delays.len() as f64).ceil() as usize)
                    .saturating_sub(1)
                    .min(delays.len() - 1);
                delays[idx]
            };
            let sum = |f: &dyn Fn(&FlightSlot) -> u64| slots.iter().map(f).sum::<u64>();
            let min_gap = slots
                .iter()
                .map(|s| s.min_gap_blocks)
                .filter(|g| *g != i64::MAX)
                .min()
                .unwrap_or(-1);
            let phase_name = |phase: u8| match phase {
                0 => "pre-start",
                1 => "out",
                2 => "back",
                _ => "hold",
            };
            let mut per_bot = Vec::with_capacity(slots.len());
            for (i, s) in slots.iter().enumerate() {
                per_bot.push(serde_json::json!({
                    "bot": i,
                    "protocol": self.protocols.get(i).copied().unwrap_or(-1),
                    "phase": phase_name(s.phase),
                    "moves_sent": s.moves_sent,
                    "teleports": s.teleports,
                    "chunks_received": s.chunks_received,
                    "forgets": s.forgets,
                    "duplicates": s.duplicates,
                    "batch_acks": s.batch_acks,
                    "teleport_acks": s.teleport_acks,
                    "gap_ticks": s.gap_ticks,
                    "min_gap_blocks": if s.min_gap_blocks == i64::MAX { -1 } else { s.min_gap_blocks },
                    "missing_at_stop": s.missing_at_stop,
                    "catchup_ticks": s.catchup_ticks,
                    "final_missing": s.final_missing,
                    "max_correction_blocks": s.max_correction_blocks,
                }));
            }
            obj["flight"] = serde_json::json!({
                "speed_bps": p.speed_bps,
                "legs_ticks": p.legs_ticks,
                "view_distance": p.view_distance,
                "moves_sent": sum(&|s| s.moves_sent),
                "teleports": sum(&|s| s.teleports),
                "chunks_received": sum(&|s| s.chunks_received),
                "forgets": sum(&|s| s.forgets),
                "duplicates": sum(&|s| s.duplicates),
                "batch_acks": sum(&|s| s.batch_acks),
                "teleport_acks": sum(&|s| s.teleport_acks),
                "gap_ticks": sum(&|s| s.gap_ticks),
                "min_gap_blocks": min_gap,
                "delay_samples": delays.len(),
                "delay_p50_ticks": delay_at(0.50),
                "delay_p95_ticks": delay_at(0.95),
                "delay_p99_ticks": delay_at(0.99),
                "delay_max_ticks": delays.last().copied().unwrap_or(0),
                "bots": per_bot,
            });
        } else if !self.protocols.is_empty() {
            // Non-flight cases: record the flown protocol mix so a
            // BEICHEN_FLEET_PROTOCOL override run is self-describing.
            let mut by_protocol: serde_json::Map<String, serde_json::Value> =
                serde_json::Map::new();
            for p in &self.protocols {
                let e = by_protocol
                    .entry(p.to_string())
                    .or_insert_with(|| serde_json::json!(0));
                *e = serde_json::json!(e.as_u64().unwrap_or(0) + 1);
            }
            obj["protocols"] = serde_json::Value::Object(by_protocol);
        }
        println!("{obj}");
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
    }
}

enum Event {
    /// A bot handled its play `Login` packet (entered play).
    Ready(String),
    /// A bot failed; carries its full diagnostic (run fails closed).
    Error(String),
}

enum StdinCmd {
    Start,
    Stop,
    Quit,
}

/// Run the fleet client process to completion (blocks; builds and owns its
/// tokio runtime). `mc_data` and the via mappings must already be
/// initialised by the caller. `addr` must be loopback.
pub fn run(addr: SocketAddr, n: usize, case: &str) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build fleet client tokio runtime")?;
    let result = rt.block_on(run_async(addr, n, case));
    rt.shutdown_background();
    result
}

async fn run_async(addr: SocketAddr, n: usize, case: &str) -> Result<()> {
    // Fail closed before spawning anything when a needed packet id or the
    // Via mappings are absent.
    let maps = ViaMappings::try_multi_version().map_err(|e| {
        anyhow::anyhow!("via multi-version mappings unavailable (fail closed): {e}")
    })?;
    if !ViaMappings::has_multi_version() {
        bail!("via mappings loaded but has_multi_version() is false (fail closed)");
    }
    let resolve = |version| -> Result<_> {
        Ok((
            PacketIds::resolve(maps, version)?,
            maps.play_c2s(version, PlayServerbound::PingRequest)
                .context("no ping request mapping")?,
            maps.play_s2c(version, PlayClientbound::PongResponse)
                .context("no pong response mapping")?,
        ))
    };
    // Fail closed before spawning anything if the mappings for any
    // distinct protocol this case actually flies are unavailable:
    // resolve each needed version exactly once, up front.
    let ov = protocol_override()?;
    let flight = flight_params(case)?;
    let mut by_version: HashMap<ProtocolVersion, (PacketIds, i32, i32)> = HashMap::new();
    let mut protocols: Vec<i32> = Vec::with_capacity(n);
    for idx in 0..n {
        let version = version_for_with(case, idx, ov);
        protocols.push(version.protocol());
        if !by_version.contains_key(&version) {
            by_version.insert(version, resolve(version)?);
        }
    }

    let shared = Arc::new(Shared::new(n, flight, protocols));
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Event>();
    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<StdinCmd>();

    // Stdin reader on its own blocking thread: line commands arrive at the
    // async controller promptly regardless of bot load. EOF is a quit.
    {
        let stdin = std::io::stdin();
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            let mut lock = stdin.lock();
            let mut line = String::new();
            loop {
                line.clear();
                match lock.read_line(&mut line) {
                    Ok(0) => {
                        let _ = stdin_tx.send(StdinCmd::Quit);
                        break;
                    }
                    Ok(_) => {
                        let cmd = match line.trim().to_ascii_uppercase().as_str() {
                            "START" => StdinCmd::Start,
                            "STOP" => StdinCmd::Stop,
                            "QUIT" => StdinCmd::Quit,
                            _ => continue,
                        };
                        if stdin_tx.send(cmd).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = stdin_tx.send(StdinCmd::Quit);
                        break;
                    }
                }
            }
        });
    }

    let walk = walking(case);
    let mut handles = Vec::with_capacity(n);
    for idx in 0..n {
        let version = version_for_with(case, idx, ov);
        let spec = BotSpec {
            name: format!("Fleet{idx:03}"),
            version,
            waypoints: make_waypoints(idx),
        };
        let ids = *by_version
            .get(&version)
            .with_context(|| format!("missing packet ids for protocol {}", version.protocol()))?;
        let bot_shared = shared.clone();
        let bot_events = event_tx.clone();
        handles.push(tokio::spawn(async move {
            // Small staggered batches: delay the connect, not the loop, so
            // the controller stays responsive while the fleet comes up.
            let batch = (idx / SPAWN_BATCH) as u64;
            if batch > 0 {
                tokio::time::sleep(SPAWN_BATCH_DELAY * batch as u32).await;
            }
            match bot_main(spec, ids, walk, flight, idx, addr, &bot_shared, &bot_events).await {
                Ok(()) => {}
                Err(e) => {
                    bot_shared.errors.fetch_add(1, Ordering::Relaxed);
                    let _ = bot_events.send(Event::Error(format!("{e:#}")));
                }
            }
        }));
    }
    drop(event_tx);

    let mut entered_play = 0usize;
    let mut failure: Option<anyhow::Error> = None;
    'controller: loop {
        tokio::select! {
            cmd = stdin_rx.recv() => {
                match cmd {
                    Some(StdinCmd::Start) => {
                        shared.reset_window();
                        eprintln!("[fleet-client] START: measured window reset");
                    }
                    Some(StdinCmd::Stop) => {
                        shared.emit_stop(n);
                    }
                    Some(StdinCmd::Quit) | None => break 'controller,
                }
            }
            ev = event_rx.recv() => {
                match ev {
                    Some(Event::Ready(_name)) => {
                        entered_play += 1;
                        if entered_play == n {
                            // The one unsolicited stdout line.
                            println!("READY");
                            use std::io::Write as _;
                            let _ = std::io::stdout().flush();
                            *shared.window_start.lock().expect("window mutex poisoned") =
                                Instant::now();
                            eprintln!("[fleet-client] all {n} bots entered play (READY)");
                        }
                    }
                    Some(Event::Error(msg)) => {
                        failure = Some(anyhow::anyhow!("fleet bot failed: {msg}"));
                        break 'controller;
                    }
                    None => {
                        failure = Some(anyhow::anyhow!(
                            "fleet bot event channel closed with only {entered_play}/{n} bots in play"
                        ));
                        break 'controller;
                    }
                }
            }
        }
    }

    for h in &handles {
        h.abort();
    }
    for h in handles {
        let _ = h.await;
    }
    match failure {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Use floor before shifting: negative fractional coordinates cross a chunk edge at zero.
fn chunk_coord(x: f64) -> i32 {
    (x.floor() as i32) >> 4
}

fn flight_view(x: f64, z: f64, view_distance: i32) -> beichen_player::chunk_stream::TrackingView {
    beichen_player::chunk_stream::TrackingView {
        center: mc_data::math::ChunkPos::new(chunk_coord(x), chunk_coord(z)),
        view_distance,
    }
}

fn flight_view_missing(
    pos: (f64, f64, f64),
    view: i32,
    held: &HashSet<(i32, i32)>,
) -> u64 {
    let mut missing = 0u64;
    flight_view(pos.0, pos.2, view).for_each(|p| {
        missing += u64::from(!held.contains(&(p.x, p.z)));
    });
    missing
}

/// Consecutive held chunks from the view centre toward `heading_x`
/// (1 out-bound, -1 back-bound), plus whether the run reaches the edge.
fn flight_ahead_clearance(
    pos: (f64, f64, f64),
    view: i32,
    heading_x: i32,
    held: &HashSet<(i32, i32)>,
) -> (i32, bool) {
    let (cx, cz) = (chunk_coord(pos.0), chunk_coord(pos.2));
    let mut clearance = 0i32;
    loop {
        let next = (cx + heading_x * (clearance + 1), cz);
        if next.0 < cx - view || next.0 > cx + view {
            return (clearance, true);
        }
        if held.contains(&next) {
            clearance += 1;
        } else {
            return (clearance, false);
        }
    }
}

/// One bot's continuous life: connect through the proxy, then forever
/// drain-and-answer inbound packets while emitting a paced 20 TPS tick end
/// (plus a seeded move step on walking scenarios and a ~1 Hz ping; the
/// `flight` case instead holds still until `START`, then flies its
/// out-and-back route - see module docs).
/// Returns only on error/EOF — there is no shutdown path mid-run.
async fn bot_main(
    spec: BotSpec,
    (ids, ping_id, pong_id): (PacketIds, i32, i32),
    walking: bool,
    flight: Option<FlightParams>,
    idx: usize,
    addr: SocketAddr,
    shared: &Shared,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<()> {
    let name = spec.name.clone();
    let stream = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(addr))
        .await
        .with_context(|| format!("{name}: connect to proxy timed out"))??;
    let mut bot = Bot {
        conn: McConn::new(stream, Duration::from_secs(30), PacketLimiter::unlimited()),
        ids,
        version: spec.version,
        counters: shared.counters.clone(),
        threshold: None,
        pos: None,
        home: None,
        joined: false,
    };
    let view = env_i64("BEICHEN_FLEET_VIEW_DISTANCE", if flight.is_some() { 9 } else { 8 })?;
    anyhow::ensure!((2..=32).contains(&view), "client view distance out of range: {view}");
    tokio::time::timeout(Duration::from_secs(60), bot.connect(&name, addr, view as i8))
        .await
        .map_err(|_| anyhow::anyhow!("{name}: login+configuration exceeded 60s"))??;

    let mut tick = tokio::time::interval(TICK_PERIOD);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_inbound = Instant::now();
    let mut ready_sent = false;
    // Latest teleport position (resolved). `Bot::home` keeps first-teleport
    // semantics; the fleet walks relative to the latest one.
    let mut latest_home: Option<(f64, f64, f64)> = None;
    let mut move_count: u64 = 0;
    let mut waypoint_idx: usize = 0;
    let mut ping_seq: i64 = 0;
    let mut outstanding_ping: Option<(i64, Instant, u64)> = None;
    // Stagger each bot's first ping across the first second so a 200-bot
    // fleet does not ping in lockstep.
    let mut next_ping_at = Instant::now() + Duration::from_millis(((idx % 20) as u64) * 50);

    // Flight tracker state (`flight` case only; inert otherwise). Held
    // chunks are tracked from connect so the initial join view is seeded
    // when START arrives; counters only advance after the flight phase
    // begins, so join/warmup traffic never enters the measured evidence.
    let gen0 = shared.generation.load(Ordering::Relaxed);
    let mut flight_slot = FlightSlot {
        min_gap_blocks: i64::MAX,
        ..FlightSlot::default()
    };
    let mut held_chunks: HashSet<(i32, i32)> = HashSet::new();
    let mut entered_at: HashMap<(i32, i32), u64> = HashMap::new();
    let mut local_tick: u64 = 0;
    let mut flight_start: Option<(f64, f64, f64)> = None;
    let mut intended: Option<(f64, f64, f64)> = None;
    let mut leg_moves: u32 = 0;
    let mut stop_tick: Option<u64> = None;

    loop {
        tokio::select! {
            pkt_res = bot.next_packet() => {
                let pkt = pkt_res?
                    .with_context(|| format!("{name}: disconnected (EOF) in play"))?;
                last_inbound = Instant::now();

                // Client-observed RTT: match the echoed nonce.
                if pkt.id == pong_id {
                    let mut r = &pkt.body[..];
                    let echoed: i64 = i64::decode(&mut r)
                        .with_context(|| format!("{name}: decoding PongResponse"))?;
                    if let Some((nonce, sent_at, generation)) = outstanding_ping {
                        if echoed == nonce {
                            shared.record_rtt(
                                sent_at.elapsed().as_secs_f64() * 1000.0,
                                generation,
                            );
                            outstanding_ping = None;
                        }
                    }
                }
                // Track the latest teleport home before handle_play updates
                // the bot's position (decode errors surface there).
                if pkt.id == bot.ids.play_player_position_s2c {
                    if let Ok((_, resolved)) = bot.resolved_position(&pkt) {
                        latest_home = Some((resolved.0, resolved.1, resolved.2));
                        if flight.is_some() && flight_slot.phase != 0 {
                            flight_slot.teleports += 1;
                            flight_slot.teleport_acks += 1;
                            if let Some(want) = intended {
                                let d = ((resolved.0 - want.0).powi(2)
                                    + (resolved.1 - want.1).powi(2)
                                    + (resolved.2 - want.2).powi(2))
                                .sqrt();
                                if d > flight_slot.max_correction_blocks {
                                    flight_slot.max_correction_blocks = d;
                                }
                            }
                        }
                    }
                }
                // Flight delivery evidence: chunks actually held by this
                // client, batch ACKs fed back (handle_play sends them).
                if flight.is_some() {
                    let counting = flight_slot.phase != 0;
                    if pkt.id == bot.ids.play_level_chunk_with_light_s2c {
                        anyhow::ensure!(
                            pkt.body.len() >= 8,
                            "{name}: LevelChunkWithLight body {} bytes < 8",
                            pkt.body.len()
                        );
                        let pos = (
                            i32::from_be_bytes(pkt.body[0..4].try_into().expect("chunk x")),
                            i32::from_be_bytes(pkt.body[4..8].try_into().expect("chunk z")),
                        );
                        let fresh = held_chunks.insert(pos);
                        if counting {
                            flight_slot.chunks_received += 1;
                            if !fresh {
                                flight_slot.duplicates += 1;
                            } else if let Some(entered) = entered_at.remove(&pos) {
                                shared
                                    .flight_delays_ticks
                                    .lock()
                                    .expect("flight delay mutex poisoned")
                                    .push(local_tick.saturating_sub(entered));
                            }
                        }
                    } else if pkt.id == bot.ids.play_forget_level_chunk_s2c {
                        anyhow::ensure!(
                            pkt.body.len() >= 8,
                            "{name}: ForgetLevelChunk body {} bytes < 8",
                            pkt.body.len()
                        );
                        let packed =
                            i64::from_be_bytes(pkt.body[0..8].try_into().expect("forget pos"));
                        held_chunks.remove(&(
                            (packed & 0xffff_ffff) as i32,
                            (packed >> 32) as i32,
                        ));
                        if counting {
                            flight_slot.forgets += 1;
                        }
                    } else if counting && pkt.id == bot.ids.play_chunk_batch_finished_s2c {
                        flight_slot.batch_acks += 1;
                    }
                }
                bot.handle_play(&pkt)
                    .await
                    .with_context(|| format!("{name}: handling play packet"))?;

                if bot.joined && !ready_sent {
                    ready_sent = true;
                    let _ = events.send(Event::Ready(name.clone()));
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();

                // Unresponsiveness watchdogs (checked on the paced tick, so
                // a wedged peer fails even if no packet ever arrives).
                if now.duration_since(last_inbound) > SILENCE_TIMEOUT {
                    bail!(
                        "{name}: unresponsive: no inbound packet for {:?} (ticks {:?})",
                        now.duration_since(last_inbound),
                        TICK_PERIOD,
                    );
                }
                if let Some((_, sent_at, _)) = outstanding_ping {
                    if now.duration_since(sent_at) > PING_TIMEOUT {
                        bail!(
                            "{name}: unresponsive: play ping unanswered for {:?}",
                            now.duration_since(sent_at),
                        );
                    }
                }

                // Flight route (`flight` case only): hold still until the
                // START generation bump, then one move per tick out along
                // +X, back along -X, then hold. Delays/gaps are sampled on
                // this bot's own tick count against its last known position.
                if let Some(fp) = flight {
                    local_tick += 1;
                    if flight_slot.phase == 0
                        && shared.generation.load(Ordering::Relaxed) > gen0
                    {
                        if let Some(home) = latest_home {
                            flight_slot.phase = 1;
                            flight_start = Some(home);
                            intended = Some(home);
                            entered_at.clear();
                            leg_moves = 0;
                        }
                    }
                    if flight_slot.phase != 0 {
                        if let Some(start) = flight_start {
                            let step = fp.speed_bps / 20.0;
                            let mut finished_leg = false;
                            if flight_slot.phase == 1 || flight_slot.phase == 2 {
                                leg_moves += 1;
                                let travelled = if flight_slot.phase == 1 {
                                    step * f64::from(leg_moves)
                                } else {
                                    step * f64::from(fp.legs_ticks - leg_moves)
                                };
                                let yaw: f32 = if flight_slot.phase == 1 { -90.0 } else { 90.0 };
                                let target = (start.0 + travelled, start.1, start.2);
                                let mv = sb::MovePlayerPosRot {
                                    x: target.0,
                                    y: target.1,
                                    z: target.2,
                                    y_rot: yaw,
                                    x_rot: 0.0,
                                    on_ground: false,
                                    horizontal_collision: false,
                                };
                                let mut body = Vec::with_capacity(32);
                                mv.encode(&mut body);
                                bot.send(bot.ids.play_move_player_pos_rot_c2s, &body)
                                    .await
                                    .with_context(|| format!("{name}: sending flight move"))?;
                                bot.pos = Some((target.0, target.1, target.2, yaw, 0.0));
                                intended = Some(target);
                                flight_slot.moves_sent += 1;
                                finished_leg = leg_moves >= fp.legs_ticks;
                            }
                            // View-entry bookkeeping against the latest
                            // known position (teleports resolve into
                            // bot.pos via handle_play, moves set it above).
                            if let Some(cur) = bot.pos {
                                let view = flight_view(cur.0, cur.2, fp.view_distance);
                                entered_at.retain(|&(x, z), _| view.contains(x, z));
                                let mut missing = 0u64;
                                view.for_each(|p| {
                                    let key = (p.x, p.z);
                                    if !held_chunks.contains(&key) {
                                        entered_at.entry(key).or_insert(local_tick);
                                        missing += 1;
                                    }
                                });
                                // Run ahead-clearance BEFORE advancing `flight_slot.phase`
                                // on leg boundary ticks (`legs_ticks` and `2 * legs_ticks`)
                                // so heading and gap checks cover the final moving tick.
                                if flight_slot.phase == 1 || flight_slot.phase == 2 {
                                    let heading = if flight_slot.phase == 1 { 1 } else { -1 };
                                    let (clearance, reaches_edge) = flight_ahead_clearance(
                                        (cur.0, cur.1, cur.2),
                                        fp.view_distance,
                                        heading,
                                        &held_chunks,
                                    );
                                    if !reaches_edge {
                                        flight_slot.gap_ticks += 1;
                                        let gap = i64::from(clearance) * 16;
                                        if gap < flight_slot.min_gap_blocks {
                                            flight_slot.min_gap_blocks = gap;
                                        }
                                    }
                                }
                                if finished_leg {
                                    if flight_slot.phase == 1 {
                                        flight_slot.phase = 2;
                                        leg_moves = 0;
                                    } else {
                                        flight_slot.phase = 3;
                                        stop_tick = Some(local_tick);
                                        flight_slot.missing_at_stop = Some(
                                            flight_view_missing(
                                                (cur.0, cur.1, cur.2),
                                                fp.view_distance,
                                                &held_chunks,
                                            ),
                                        );
                                    }
                                }
                                if flight_slot.phase == 3 {
                                    flight_slot.final_missing = Some(missing);
                                    if missing == 0 && flight_slot.catchup_ticks.is_none() {
                                        if let Some(stopped) = stop_tick {
                                            flight_slot.catchup_ticks =
                                                Some(local_tick.saturating_sub(stopped));
                                        }
                                    }
                                }
                            }
                        }
                        shared.flight_slots.lock().expect("flight slot mutex poisoned")[idx] =
                            flight_slot;
                    }
                }

                // Seeded modest walking step (walking scenarios only),
                // relative to the latest teleport home.
                if walking {
                    if let (Some(home), Some(cur)) = (latest_home, bot.pos) {
                        if !spec.waypoints.is_empty() {
                            if move_count > 0 && move_count % 20 == 0 {
                                waypoint_idx += 1;
                            }
                            let (dx, dz) =
                                spec.waypoints[waypoint_idx % spec.waypoints.len()];
                            let (tx, tz) = (home.0 + dx, home.2 + dz);
                            let step = 0.45f64;
                            let (mx, mz) = (tx - cur.0, tz - cur.2);
                            let dist = (mx * mx + mz * mz).sqrt();
                            let (nx, nz) = if dist <= step {
                                (tx, tz)
                            } else {
                                (cur.0 + mx / dist * step, cur.2 + mz / dist * step)
                            };
                            let yaw = (-mx.atan2(mz)).to_degrees() as f32;
                            let mv = sb::MovePlayerPosRot {
                                x: nx,
                                y: home.1,
                                z: nz,
                                y_rot: yaw,
                                x_rot: 0.0,
                                on_ground: true,
                                horizontal_collision: false,
                            };
                            let mut body = Vec::with_capacity(32);
                            mv.encode(&mut body);
                            bot.send(bot.ids.play_move_player_pos_rot_c2s, &body)
                                .await
                                .with_context(|| format!("{name}: sending move"))?;
                            bot.pos = Some((nx, home.1, nz, yaw, 0.0));
                            move_count += 1;
                        }
                    }
                }

                // Paced tick end throughout, joined or not (the backend is
                // in play state from configuration-finish onwards).
                bot.send(bot.ids.play_client_tick_end_c2s, &[])
                    .await
                    .with_context(|| format!("{name}: sending ClientTickEnd"))?;

                // ~1 Hz client-initiated play ping once in play.
                if bot.joined && outstanding_ping.is_none() && now >= next_ping_at {
                    ping_seq += 1;
                    let nonce: i64 = (((idx as i64) + 1) << 32) | (ping_seq & 0xFFFF_FFFF);
                    let sent = Instant::now();
                    let generation = shared.generation.load(Ordering::Relaxed);
                    bot.send(ping_id, &nonce.to_be_bytes())
                        .await
                        .with_context(|| format!("{name}: sending PingRequest"))?;
                    outstanding_ping = Some((nonce, sent, generation));
                    next_ping_at = Instant::now() + PING_INTERVAL;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FlightSlot, ProtocolOverride, flight_ahead_clearance, flight_view_missing,
        version_for, version_for_with, walking,
    };
    use beichen_via::ProtocolVersion;
    use std::collections::HashSet;

    #[test]
    fn version_mix_cases_fly_one_protocol_each() {
        for (case, expected) in [
            ("legacy", ProtocolVersion::V1_21_11),
            // `flight` defaults to the translated class; the native
            // comparison run selects 778 via BEICHEN_FLEET_PROTOCOL.
            ("flight", ProtocolVersion::V1_21_11),
            ("v26_2", ProtocolVersion::V26_2),
            ("v26_3", ProtocolVersion::V26_3),
            ("native", ProtocolVersion::V26_4),
        ] {
            for idx in 0..8 {
                assert_eq!(version_for(case, idx), expected, "{case} bot {idx}");
            }
        }
        // Protocol numbers verified against the beichen-via enum.
        assert_eq!(ProtocolVersion::V1_21_11.protocol(), 774);
        assert_eq!(ProtocolVersion::V26_2.protocol(), 776);
        assert_eq!(ProtocolVersion::V26_3.protocol(), 777);
        assert_eq!(ProtocolVersion::V26_4.protocol(), 778);
    }

    #[test]
    fn mixed_still_alternates_774_and_778() {
        for case in ["mixed", "mixedwaves"] {
            for idx in 0..8 {
                let expected = if idx % 2 == 0 {
                    ProtocolVersion::V1_21_11
                } else {
                    ProtocolVersion::V26_4
                };
                assert_eq!(version_for(case, idx), expected, "{case} bot {idx}");
            }
        }
    }

    #[test]
    fn other_cases_still_fly_native_778() {
        for case in [
            "idle", "walk", "wasm", "uhc", "scatter", "spread", "gen", "pvp", "stress",
        ] {
            for idx in [0, 1, 7] {
                assert_eq!(
                    version_for(case, idx),
                    ProtocolVersion::V26_4,
                    "{case} bot {idx}"
                );
            }
        }
    }

    #[test]
    fn version_mix_cases_walk_like_mixed() {
        for case in ["legacy", "v26_2", "v26_3", "native", "mixed"] {
            assert!(walking(case), "{case} must walk");
        }
        // scatter/spread (and other non-moving scenarios) stay nonwalking;
        // mixedwaves alternates versions like mixed but does not walk.
        // `flight` uses its own route mode, not the waypoint walk.
        for case in [
            "scatter",
            "spread",
            "idle",
            "pvp",
            "stress",
            "gen",
            "mixedwaves",
            "flight",
        ] {
            assert!(!walking(case), "{case} must not walk");
        }
    }

    #[test]
    fn protocol_override_forces_every_bot_class() {
        // Fixed override wins over the per-case class (spread normally
        // flies 778; flight defaults to 774).
        let fixed = Some(ProtocolOverride::Fixed(ProtocolVersion::V26_4));
        for case in ["spread", "flight", "mixed", "legacy"] {
            for idx in 0..4 {
                assert_eq!(
                    version_for_with(case, idx, fixed),
                    ProtocolVersion::V26_4,
                    "{case} bot {idx} under fixed 778 override"
                );
            }
        }
        let fixed774 = Some(ProtocolOverride::Fixed(ProtocolVersion::V1_21_11));
        for idx in 0..4 {
            assert_eq!(
                version_for_with("spread", idx, fixed774),
                ProtocolVersion::V1_21_11,
                "spread bot {idx} under fixed 774 override"
            );
        }
        // Mixed override alternates regardless of case; no override keeps
        // the per-case behaviour untouched.
        for idx in 0..4 {
            let expected = if idx % 2 == 0 {
                ProtocolVersion::V1_21_11
            } else {
                ProtocolVersion::V26_4
            };
            assert_eq!(
                version_for_with("spread", idx, Some(ProtocolOverride::Mixed)),
                expected
            );
            assert_eq!(version_for_with("spread", idx, None), version_for("spread", idx));
        }
    }

    #[test]
    fn flight_view_helpers_count_holes_and_clearance() {
        // The tracking view extends one past the nominal radius on
        // the axes and excludes distant corners.
        let pos = (8.5, 220.0, 8.5);
        let held: HashSet<(i32, i32)> = [(0, 0), (1, 0), (2, 0), (-1, 0)]
            .into_iter()
            .collect();
        assert_eq!(flight_view_missing(pos, 1, &held), 21);
        let mut held_view = HashSet::new();
        super::flight_view(pos.0, pos.2, 9).for_each(|p| { held_view.insert((p.x, p.z)); });
        assert!(!held_view.contains(&(9, 9)));
        assert!(held_view.remove(&(10, 0)));
        assert_eq!(flight_view_missing(pos, 9, &held_view), 1);
        // Heading +X: (1,0) held, then edge - reaches it with clearance 1.
        assert_eq!(flight_ahead_clearance(pos, 1, 1, &held), (1, true));
        let held: HashSet<(i32, i32)> = [(0, 0), (-1, 0)].into_iter().collect();
        // Heading +X: (1,0) missing at once - clearance 0, edge not reached.
        assert_eq!(flight_ahead_clearance(pos, 1, 1, &held), (0, false));
        // Heading -X reaches the edge through (-1,0).
        assert_eq!(flight_ahead_clearance(pos, 1, -1, &held), (1, true));
        // Slot seed: untouched slots report the never-gapped sentinel.
        assert_eq!(
            FlightSlot {
                min_gap_blocks: i64::MAX,
                ..FlightSlot::default()
            }
            .min_gap_blocks,
            i64::MAX
        );
    }
}
