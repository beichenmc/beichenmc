//! N07 flight diagnostic: how fast does terrain reach a fast-moving
//! spectator client, per chunk load/send rate profile?
//!
//! Isolated and bounded: boots in-process `TestServer`s on temp world
//! copies (never a live server), one real `FakeClient` at view distance 9 /
//! simulation distance 4 flying a straight out-and-back route in spectator
//! mode. The client is the harness client: it answers keepalives and
//! auto-ACKs every `ChunkBatchFinished` with `desired_chunks_per_tick=80`
//! on pump, so the production chunk sender runs with real ongoing feedback
//! — nothing here echoes or simulates the sender's arithmetic.
//!
//! Matrix (each cell is a fresh server boot):
//! - profiles (load/send chunks per second): 30/40, 80/40, 30/80, 80/80
//!   (set through the same `paper_global` knobs the config maps to, before
//!   connect, exactly where `Server` copies them into the chunk sender)
//! - speeds: 16, 32, 48 blocks/second (one position packet per tick)
//! - temperature: cold (fresh pregenerated route, no extra residency)
//!   vs warm (the same corridor pre-loaded via `ensure_chunks` first)
//! - plus a stationary control per profile (join fill at a fixed point)
//!
//! Route per flight run: settle at the start point, fly `LEGS_TICKS` ticks
//! along +X, turn 180 degrees, fly back `LEGS_TICKS` ticks, then stop
//! (no more move packets) and watch the view catch up. Per run it prints:
//! delay percentiles (view-entry -> client holds the chunk) in ticks and
//! nominal ms, the closest ahead-gap during flight (first missing chunk on
//! the heading row, in blocks from the centre chunk), missing chunks at
//! the stop split into ready-but-unsent vs still-loading, the nearest
//! holes at stop, catch-up ticks, chunk-batch ACKs, sends/duplicates/
//! forgets, and server tick-body wall times (mean/p50/p95/p99/max from
//! `tick_once_timed`, which excludes socket settling).
//!
//! Usage:
//!   flight [all]                       # full matrix (slow: ~25+ min at 50 ms pace)
//!   flight 30/40 48 cold               # one cell
//!   flight 80/80                       # one profile, all speeds/temperatures
//!   flight stationary [30/40]          # join-fill controls only
//! Env overrides: FLIGHT_LEGS_TICKS (48), FLIGHT_STOP_TICKS (300),
//! FLIGHT_SETTLE_TICKS (600), FLIGHT_PACE_MS (50; lower = faster than
//! real-time, load threads then get less wall time per tick — delays stay
//! comparable in ticks, wall-clock honesty does not).
//!
//! Build/run (WSL2, from the beichenmc root):
//!   cargo run --release -p beichen-testkit --example flight -- 30/40 48 cold

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;

const NAME: &str = "Flyer";
const VIEW_DISTANCE: i32 = 9;
const SIM_DISTANCE: i32 = 4;
// The fixture contains stored chunks out to x=20. Keep the whole
// view, including its extra edge column, inside the pregenerated area.
const START_X: f64 = 0.5;
const START_Z: f64 = 0.5;
const FLY_Y: f64 = 220.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Temp {
    Cold,
    Warm,
}

impl Temp {
    fn label(self) -> &'static str {
        match self {
            Temp::Cold => "cold",
            Temp::Warm => "warm",
        }
    }
}

struct Profile {
    label: &'static str,
    load_per_sec: f64,
    send_per_sec: f64,
}

const PROFILES: [Profile; 4] = [
    Profile { label: "30/40", load_per_sec: 30.0, send_per_sec: 40.0 },
    Profile { label: "80/40", load_per_sec: 80.0, send_per_sec: 40.0 },
    Profile { label: "30/80", load_per_sec: 30.0, send_per_sec: 80.0 },
    Profile { label: "80/80", load_per_sec: 80.0, send_per_sec: 80.0 },
];

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn chunk_of(x: f64, z: f64) -> ChunkPos {
    ChunkPos::new((x.floor() as i32) >> 4, (z.floor() as i32) >> 4)
}

fn percentile(mut sorted: Vec<u64>, q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    sorted.sort_unstable();
    let idx = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[idx]
}

fn stats_ms(durations: &[Duration]) -> (f64, u64, u64, u64, u64, usize) {
    if durations.is_empty() {
        return (0.0, 0, 0, 0, 0, 0);
    }
    let millis: Vec<u64> = durations.iter().map(|d| d.as_millis() as u64).collect();
    let mean = durations.iter().sum::<Duration>().as_secs_f64() * 1000.0 / durations.len() as f64;
    let over50 = durations.iter().filter(|d| **d > Duration::from_millis(50)).count();
    (
        mean,
        percentile(millis.clone(), 0.50),
        percentile(millis.clone(), 0.95),
        percentile(millis, 0.99),
        durations.iter().map(|d| d.as_millis() as u64).max().unwrap_or(0),
        over50,
    )
}

/// One booted server + client and the per-tick observation state.
struct Run {
    srv: TestServer,
    client: FakeClient,
    held: HashSet<ChunkPos>,
    entered_at: HashMap<ChunkPos, u64>,
    delays: Vec<u64>,
    missed: usize,
    chunk_bytes: usize,
    duplicates: u64,
    forgets: u64,
    sends: u64,
    acks: u64,
    tick_times: Vec<Duration>,
    tick: u64,
    pace_ms: u64,
}

impl Run {
    fn boot(profile: &Profile) -> anyhow::Result<Self> {
        let mut srv = TestServer::new()?;
        // The harness pins view/sim to 2 at boot; raise to the measured profile
        // before connect so the join clamp and the sender are built from
        // these values (the rates are copied into the chunk sender at join).
        srv.server.core.config.view_distance = VIEW_DISTANCE;
        srv.server.core.config.simulation_distance = SIM_DISTANCE;
        srv.server.core.knobs.paper_global.player_max_chunk_load_rate = profile.load_per_sec;
        srv.server.core.knobs.paper_global.player_max_chunk_send_rate = profile.send_per_sec;
        srv.setup_platform();
        let mut client = FakeClient::connect(&mut srv, NAME);
        srv.cmd(&format!("gamemode spectator {NAME}"));
        client.send_client_options(&mut srv, client_information());
        Ok(Self {
            srv,
            client,
            held: HashSet::new(),
            entered_at: HashMap::new(),
            delays: Vec::new(),
            missed: 0,
            chunk_bytes: 0,
            duplicates: 0,
            forgets: 0,
            sends: 0,
            acks: 0,
            tick_times: Vec::new(),
            tick: 0,
            pace_ms: env_u64("FLIGHT_PACE_MS", 50),
        })
    }

    fn view(&self) -> beichen_player::chunk_stream::TrackingView {
        self.srv.player(NAME).view
    }

    fn missing(&self) -> Vec<ChunkPos> {
        let mut out = Vec::new();
        self.view().for_each(|p| {
            if !self.held.contains(&p) {
                out.push(p);
            }
        });
        out
    }

    fn missing_breakdown(&self) -> String {
        let missing = self.missing();
        let sender = &self.srv.player(NAME).chunk_sender;
        let world = self.server_world();
        let n = |predicate: &dyn Fn(ChunkPos) -> bool| missing.iter().filter(|p| predicate(**p)).count();
        format!("missing={} seen={} pending={} load_queue={} loading={} resident={} sendable={} sends={} acks={} center={:?} io_backlog={} gen_backlog={} poi_wait={:?}",
            missing.len(), n(&|p| sender.seen.contains(&p)), n(&|p| sender.is_pending(p)),
            sender.pending_loads.len(), n(&|p| world.is_loading(p)), n(&|p| world.is_loaded(p)),
            n(&|p| world.is_sendable(p)), self.sends, self.acks, self.view().center,
            world.io_backlog_len(), world.gen_backlog_len(), world.front_loaded_pos().filter(|p| !self.srv.server.overworld().poi.is_resident(*p)))
    }

    fn complete(&self) -> bool {
        let mut complete = true;
        self.view().for_each(|p| complete &= self.held.contains(&p));
        complete
    }

    /// Applies one tick of client packets to the held/entered trackers.
    fn apply_packets(&mut self) {
        for (id, body) in self.client.packets() {
            if id == wp::LevelChunkWithLight::ID {
                let x = i32::from_be_bytes(body[0..4].try_into().expect("chunk x"));
                let z = i32::from_be_bytes(body[4..8].try_into().expect("chunk z"));
                let pos = ChunkPos::new(x, z);
                self.sends += 1;
                self.chunk_bytes += body.len();
                if !self.held.insert(pos) {
                    self.duplicates += 1;
                }
                if let Some(entered) = self.entered_at.remove(&pos) {
                    self.delays.push(self.tick - entered);
                } else if self.view().contains(pos.x, pos.z) {
                    self.delays.push(0);
                }
            } else if id == wp::ForgetLevelChunk::ID {
                let packed = i64::from_be_bytes(body[0..8].try_into().expect("forget pos"));
                self.forgets += 1;
                self.held.remove(&ChunkPos::new((packed & 0xffff_ffff) as i32, (packed >> 32) as i32));
            } else if id == wp::ChunkBatchFinished::ID {
                // The harness ACKs each finished batch on pump (see the
                // module doc), so batches seen == ACKs fed back.
                self.acks += 1;
            }
        }
        self.client.clear_journal();
        // Count each view visit separately: an unsent column left behind
        // on the outbound leg is not a cache hit on the return leg.
        let view = self.view();
        let before = self.entered_at.len();
        self.entered_at.retain(|p, _| view.contains(p.x, p.z));
        self.missed += before - self.entered_at.len();
        view.for_each(|p| {
            if !self.held.contains(&p) {
                self.entered_at.entry(p).or_insert(self.tick);
            }
        });
    }

    /// One measured tick: timed server body, real-time pace, client pump.
    fn step(&mut self) {
        let start = std::time::Instant::now();
        self.client.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
        self.tick_times.push(self.srv.tick_once_timed());
        if let Some(remaining) = Duration::from_millis(self.pace_ms).checked_sub(start.elapsed()) {
            std::thread::sleep(remaining);
        }
        self.client.pump(&mut self.srv);
        assert!(self.client.kicked.is_none(), "disconnect at tick {}: {:?}", self.tick, self.client.kicked);
        self.tick += 1;
        self.apply_packets();
    }

    fn move_to(&mut self, x: f64, z: f64, y_rot: f32) {
        self.client.send(
            sb::MovePlayerPosRot::ID,
            &sb::MovePlayerPosRot {
                x,
                y: FLY_Y,
                z,
                y_rot,
                x_rot: 0.0,
                on_ground: false,
                horizontal_collision: false,
            },
        );
    }

    /// Ticks until the view sits at `center` and is fully held (or cap).
    /// Returns ticks spent and whether it completed.
    fn settle(&mut self, center: ChunkPos, cap: u64) -> (u64, bool) {
        let start = self.tick;
        while (self.view().center != center || !self.complete()) && self.tick - start < cap {
            self.step();
        }
        (self.tick - start, self.view().center == center && self.complete())
    }

    /// Corridor chunks (the flight path at view width) ready for delivery.
    fn resident_on_route(&self, from_x: i32, to_x: i32) -> usize {
        let w = self.server_world();
        let mut n = 0;
        for x in from_x..=to_x {
            for dz in -VIEW_DISTANCE - 1..=VIEW_DISTANCE + 1 {
                if w.is_sendable(ChunkPos::new(x, dz)) {
                    n += 1;
                }
            }
        }
        n
    }

    fn server_world(&self) -> &beichen_world::World {
        &self.srv.server.overworld().world
    }

    fn reset_phase_trackers(&mut self) {
        self.entered_at.clear();
        self.delays.clear();
        self.missed = 0;
        self.chunk_bytes = 0;
        self.duplicates = 0;
        self.forgets = 0;
        self.sends = 0;
        self.acks = 0;
        self.tick_times.clear();
    }

    fn delay_percentiles(&mut self) -> (u64, u64, u64, u64, usize) {
        self.delays.sort_unstable();
        let n = self.delays.len();
        if n == 0 {
            return (0, 0, 0, 0, 0);
        }
        let at = |q: f64| self.delays[((n - 1) as f64 * q).round() as usize];
        (at(0.50), at(0.95), at(0.99), self.delays[n - 1], n)
    }
}

fn client_information() -> mc_protocol::packets::configuration::ClientInformation {
    mc_protocol::packets::configuration::ClientInformation {
        language: "en_us".into(),
        view_distance: VIEW_DISTANCE as i8,
        chat_visibility: 0,
        chat_colors: true,
        model_customisation: 0x7f,
        main_hand: 1,
        text_filtering_enabled: false,
        allows_listing: true,
        particle_status: 0,
    }
}

struct Report {
    line: String,
}

fn stationary(profile: &Profile, settle_cap: u64) -> anyhow::Result<Report> {
    let mut run = Run::boot(profile)?;
    run.srv.tp(NAME, START_X, FLY_Y, START_Z);
    let start_center = chunk_of(START_X, START_Z);
    let (ticks, complete) = run.settle(start_center, settle_cap);
    anyhow::ensure!(complete, "stationary view incomplete: {}", run.missing_breakdown());
    let (p50, p95, p99, max, n) = run.delay_percentiles();
    let (mean, tp50, tp95, tp99, tmax, over50) = stats_ms(&run.tick_times);
    Ok(Report {
        line: format!(
            "mode=stationary profile={} settle_ticks={ticks} complete={complete} \
             delays(n={n})_ticks[p50={p50} p95={p95} p99={p99} max={max}] \
             nominal_ms[p95={}] sends={} dup={} acks={} \
             servertick_ms[mean={mean:.2} p50={tp50} p95={tp95} p99={tp99} max={tmax} over50ms={over50}]",
            profile.label,
            p95 * 50,
            run.sends,
            run.duplicates,
            run.acks,
        ),
    })
}

fn flight(profile: &Profile, speed: u32, temp: Temp, legs_ticks: u64, stop_cap: u64, settle_cap: u64) -> anyhow::Result<Report> {
    let step_per_tick = f64::from(speed) / 20.0;
    let leg_blocks = step_per_tick * legs_ticks as f64;
    let end_x = START_X + leg_blocks;
    let mut run = Run::boot(profile)?;
    run.srv.tp(NAME, START_X, FLY_Y, START_Z);
    let start_center = chunk_of(START_X, START_Z);
    anyhow::ensure!(run.settle(start_center, settle_cap).1, "initial view incomplete: {}", run.missing_breakdown());
    anyhow::ensure!(run.view().view_distance == VIEW_DISTANCE, "view distance clamped: {:?}", run.view());

    if temp == Temp::Warm {
        // Pre-load the whole corridor (both legs share it) so flight sends
        // race only the send rate, not generation.
        let end = chunk_of(end_x, START_Z);
        run.srv.ensure_chunks(BlockPos::new(end.x * 16 + 8, 220, 8), VIEW_DISTANCE + 1);
        run.srv.tp(NAME, START_X, FLY_Y, START_Z);
        run.step();
        anyhow::ensure!(run.settle(start_center, settle_cap).1, "preloaded view incomplete: {}", run.missing_breakdown());
    }

    let from_chunk = chunk_of(START_X, START_Z).x - VIEW_DISTANCE - 1;
    let to_chunk = chunk_of(end_x, START_Z).x + VIEW_DISTANCE + 1;
    let resident = run.resident_on_route(from_chunk, to_chunk);
    let corridor = ((to_chunk - from_chunk + 1) * (2 * VIEW_DISTANCE + 3)) as usize;

    run.reset_phase_trackers();
    let flight_start_tick = run.tick;
    let mut min_gap_blocks = i64::MAX;
    let mut gap_ticks = 0u64;

    // Legs: out along +X, turn 180, back along -X.
    for leg in 0..2 {
        let dir: f64 = if leg == 0 { 1.0 } else { -1.0 };
        let yaw = if leg == 0 { -90.0 } else { 90.0 };
        let heading = ChunkPos::new(dir as i32, 0);
        for i in 1..=legs_ticks {
            let travelled = if leg == 0 {
                step_per_tick * i as f64
            } else {
                leg_blocks - step_per_tick * i as f64
            };
            run.move_to(START_X + travelled, START_Z, yaw);
            run.step();
            // Ahead clearance on the heading row through the view centre:
            // consecutive held chunks from the centre towards the facing edge.
            let view = run.view();
            let mut clearance = 0i32;
            loop {
                let next = ChunkPos::new(
                    view.center.x + heading.x * (clearance + 1),
                    view.center.z + heading.z * (clearance + 1),
                );
                if view.contains(next.x, next.z) && run.held.contains(&next) {
                    clearance += 1;
                } else {
                    break;
                }
            }
            let reaches_edge = !view.contains(
                view.center.x + heading.x * (clearance + 1),
                view.center.z + heading.z * (clearance + 1),
            );
            if !reaches_edge {
                gap_ticks += 1;
                min_gap_blocks = min_gap_blocks.min(i64::from(clearance) * 16);
            }
        }
    }
    let flight_ticks = run.tick - flight_start_tick;
    if min_gap_blocks == i64::MAX {
        min_gap_blocks = -1; // never gapped: report -1 instead of a fake 0
    }

    // Stop phase: no move packets, watch the backlog drain.
    let missing_at_stop = run.missing();
    let world = run.server_world();
    let ready_unsent = missing_at_stop.iter().filter(|p| world.is_sendable(**p)).count();
    let still_loading = missing_at_stop.len() - ready_unsent;
    let center = run.view().center;
    let mut nearest: Vec<ChunkPos> = missing_at_stop.clone();
    nearest.sort_by_key(|p| (p.x - center.x).pow(2) + (p.z - center.z).pow(2));
    let nearest_str = nearest
        .iter()
        .take(5)
        .map(|p| format!("({},{})", p.x, p.z))
        .collect::<Vec<_>>()
        .join(",");

    let stop_start = run.tick;
    while !run.complete() && run.tick - stop_start < stop_cap {
        run.step();
    }
    let catchup_ticks = run.tick - stop_start;
    let final_missing = run.missing().len();
    anyhow::ensure!(final_missing == 0, "view never caught up: {}", run.missing_breakdown());
    let left_unheld = run.missed + run.entered_at.len();
    let chunk_bytes = run.chunk_bytes;
    anyhow::ensure!(run.forgets > 0 && run.view().center == start_center, "flight did not return to the start");

    let (p50, p95, p99, max, n) = run.delay_percentiles();
    let (mean, tp50, tp95, tp99, tmax, over50) = stats_ms(&run.tick_times);
    Ok(Report {
        line: format!(
            "mode=flight profile={} speed={speed} temp={} resident={resident}/{corridor} \
             flight_ticks={flight_ticks} min_ahead_gap_blocks={min_gap_blocks} gap_ticks={gap_ticks}/{flight_ticks} \
             at_stop[missing={} ready_unsent={ready_unsent} still_loading={still_loading} nearest={nearest_str}] \
             catchup_ticks={catchup_ticks} final_missing={final_missing} entered_unheld={left_unheld} \
             delays(n={n})_ticks[p50={p50} p95={p95} p99={p99} max={max}] nominal_ms[p50={} p95={} p99={}] \
             sends={} dup={} forgets={} acks={} chunk_body_bytes={chunk_bytes} \
             servertick_ms[mean={mean:.2} p50={tp50} p95={tp95} p99={tp99} max={tmax} over50ms={over50}]",
            profile.label,
            temp.label(),
            missing_at_stop.len(),
            p50 * 50,
            p95 * 50,
            p99 * 50,
            run.sends,
            run.duplicates,
            run.forgets,
            run.acks,
        ),
    })
}

fn main() -> anyhow::Result<()> {
    let legs_ticks = env_u64("FLIGHT_LEGS_TICKS", 48);
    anyhow::ensure!((20..=64).contains(&legs_ticks), "use 20..=64 ticks per leg within the stored corridor");
    let stop_cap = env_u64("FLIGHT_STOP_TICKS", 300);
    let settle_cap = env_u64("FLIGHT_SETTLE_TICKS", 600);
    let pace_ms = env_u64("FLIGHT_PACE_MS", 50);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut only_profile: Option<&str> = None;
    let mut only_speed: Option<u32> = None;
    let mut only_temp: Option<Temp> = None;
    let mut stationary_only = false;
    for arg in &args {
        match arg.as_str() {
            "stationary" => stationary_only = true,
            "cold" => only_temp = Some(Temp::Cold),
            "warm" => only_temp = Some(Temp::Warm),
            "16" | "32" | "48" => only_speed = Some(arg.parse().expect("speed token")),
            "30/40" | "80/40" | "30/80" | "80/80" => only_profile = Some(match arg.as_str() {
                "30/40" => "30/40",
                "80/40" => "80/40",
                "30/80" => "30/80",
                _ => "80/80",
            }),
            "all" => {}
            other => anyhow::bail!("unknown argument {other:?} (expected a profile like 30/40, a speed 16/32/48, cold|warm, stationary, or all)"),
        }
    }

    println!(
        "# N07 flight diagnostic: view={VIEW_DISTANCE} sim={SIM_DISTANCE} legs_ticks={legs_ticks} \
         stop_cap={stop_cap} settle_cap={settle_cap} pace_ms={pace_ms} \
         (acks: harness auto-ACK desired=80/tick; delays in server ticks, nominal ms = ticks*50 at 20 TPS)"
    );

    let mut reports = 0usize;
    for profile in &PROFILES {
        if let Some(only) = only_profile {
            if profile.label != only {
                continue;
            }
        }
        if stationary_only || only_speed.is_none() && args.iter().all(|a| a != "cold" && a != "warm") {
            println!("{}", stationary(profile, settle_cap)?.line);
            reports += 1;
            if stationary_only {
                continue;
            }
        }
        for speed in [16u32, 32, 48] {
            if let Some(only) = only_speed {
                if speed != only {
                    continue;
                }
            }
            for temp in [Temp::Cold, Temp::Warm] {
                if let Some(only) = only_temp {
                    if temp != only {
                        continue;
                    }
                }
                // A bare profile token (or `all`) runs the full flight matrix
                // for that profile; an explicit speed/temp narrows it.
                println!("{}", flight(profile, speed, temp, legs_ticks, stop_cap, settle_cap)?.line);
                reports += 1;
            }
        }
    }
    println!("# done: {reports} case(s)");
    Ok(())
}
