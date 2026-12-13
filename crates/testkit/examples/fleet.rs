//! Build with `cargo build --locked --release -p beichen-testkit --features fleet-bench --example fleet`.
//! `tools/bench/fleet_matrix.py` runs the engine, proxy and real TCP clients
//! in separate processes on loopback. A private fixture directory supplies extracted data,
//! the oracle world, profiles and the two movement benchmark guests.
//!
//! Env profiles (all optional, fail-closed on invalid values; the matrix
//! driver inherits them into both children): `BEICHEN_FLEET_VIEW_DISTANCE`
//! / `BEICHEN_FLEET_SIM_DISTANCE` and `BEICHEN_FLEET_CHUNK_LOAD_RATE` /
//! `BEICHEN_FLEET_CHUNK_SEND_RATE` (chunks/sec) shape the server for any
//! case; `BEICHEN_FLEET_PROTOCOL=774|776|777|778|mixed` forces the client
//! protocol class (e.g. translated 774 for `spread`); the `flight` case
//! (spectator out-and-back at 48 blocks/s by default, view 9 / sim 4 by
//! default) additionally reads `BEICHEN_FLEET_FLIGHT_SPEED_BPS`,
//! `BEICHEN_FLEET_FLIGHT_LEGS_TICKS` and `BEICHEN_FLEET_FLIGHT_CATCHUP_TICKS`.
//! See `fleet/client.rs` and `fleet/flight.rs`.
use anyhow::{Context, Result, bail, ensure};
use beichen_server::gameplay::EventKind;
use beichen_testkit::TestServer;
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(feature = "fleet-alloc")]
#[path = "fleet/alloc.rs"]
mod alloc;
#[path = "fleet/client.rs"]
mod client;
#[path = "fleet/combat.rs"]
mod combat;
#[path = "fleet/flight.rs"]
mod flight;
#[path = "fleet/local_proxy.rs"]
mod local_proxy;
#[path = "fleet/proxy_child.rs"]
mod proxy_child;
#[path = "fleet/stress.rs"]
mod stress;
#[path = "fleet/terrain.rs"]
mod terrain;
#[path = "fleet/wire.rs"]
mod wire;
#[cfg(feature = "fleet-profile")]
#[path = "fleet/working_set.rs"]
mod working_set;

const PERIOD: Duration = Duration::from_millis(50);

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    ensure!(
        args.len() >= 5,
        "expected server CASE N WARMUP TICKS ROOT or client CASE N ADDRESS"
    );
    let case = args[2].as_str();
    ensure!(
        matches!(
            case,
            "idle"
                | "walk"
                | "pvp"
                | "uhc"
                | "scatter"
                | "spread"
                | "waves"
                | "stress"
                | "mixed"
                | "mixedwaves"
                | "legacy"
                | "native"
                | "v26_2"
                | "v26_3"
                | "gen"
                | "wasm"
                | "flight"
        ),
        "invalid case"
    );
    let n: usize = args[3].parse()?;
    ensure!((1..=200).contains(&n), "expected 1..=200 players");
    ensure!(
        !matches!(case, "spread" | "waves" | "mixedwaves") || n <= 100,
        "at most 100 scatter destinations"
    );
    ensure!(
        case != "flight" || n <= 8,
        "flight lanes are view-width apart (see fleet/flight.rs); at most 8 flyers"
    );
    let dir = std::env::var_os("BEICHEN_DATA_DIR").context("missing BEICHEN_DATA_DIR")?;
    mc_data::init(Path::new(&dir)).map_err(|e| anyhow::anyhow!("mc_data: {e:?}"))?;
    beichen_via::ViaMappings::try_multi_version().map_err(|e| anyhow::anyhow!("via: {e:?}"))?;
    match args[1].as_str() {
        "proxy" if args.len() == 5 => proxy_child::serve(args[4].parse()?),
        "client" if args.len() == 5 => {
            let addr: std::net::SocketAddr = args[4].parse()?;
            ensure!(addr.ip().is_loopback(), "local clients only");
            client::run(addr, n, case)
        }
        "server" if args.len() == 7 => run(
            if case == "mixedwaves" { "waves" } else { case },
            n,
            args[4].parse()?,
            args[5].parse()?,
            Path::new(&args[6]),
        ),
        _ => bail!("invalid fleet command"),
    }
}

/// Optional i32 env override: absent = `None`, unparsable = fail closed.
fn env_opt_i64(key: &str) -> Result<Option<i64>> {
    match std::env::var(key) {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e.into()),
        Ok(s) => Ok(Some(
            s.parse().with_context(|| format!("{key} must be an integer, got {s:?}"))?,
        )),
    }
}

/// Optional f64 env override: absent = `None`, unparsable = fail closed.
fn env_opt_f64(key: &str) -> Result<Option<f64>> {
    match std::env::var(key) {
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e.into()),
        Ok(s) => Ok(Some(
            s.parse().with_context(|| format!("{key} must be a number, got {s:?}"))?,
        )),
    }
}

/// Apply the benchmark environment overrides to a freshly booted server,
/// before the proxy starts and any client joins (the join clamp and the
/// per-player chunk sender are both built from these values at join):
///
/// - `BEICHEN_FLEET_VIEW_DISTANCE` / `BEICHEN_FLEET_SIM_DISTANCE`
///   (2..=32, sim <= view). Unset keeps the harness boot values (2/2),
///   except the `flight` case, which defaults to the measured 9/4
///   profile from `examples/flight.rs`.
/// - `BEICHEN_FLEET_CHUNK_LOAD_RATE` / `BEICHEN_FLEET_CHUNK_SEND_RATE`
///   (chunks/sec, the `paper_global` knobs the config maps to; `<= 0` =
///   unlimited, production semantics). Unset keeps the profile defaults.
///
/// Returns the effective `(view, sim)` distances. The same values are
/// read back into every RESULT, so a run self-describes the profile it
/// actually measured.
fn apply_env_config(s: &mut TestServer, case: &str) -> Result<(i32, i32)> {
    let view_env = env_opt_i64("BEICHEN_FLEET_VIEW_DISTANCE")?;
    if let Some(v) = view_env {
        ensure!((2..=32).contains(&v), "BEICHEN_FLEET_VIEW_DISTANCE must be in 2..=32, got {v}");
    }
    let sim_env = env_opt_i64("BEICHEN_FLEET_SIM_DISTANCE")?;
    if let Some(v) = sim_env {
        ensure!((2..=32).contains(&v), "BEICHEN_FLEET_SIM_DISTANCE must be in 2..=32, got {v}");
    }
    let flight_default = case == "flight";
    let view = view_env
        .or(if flight_default { Some(9) } else { None })
        .unwrap_or(i64::from(s.server.core.config.view_distance)) as i32;
    let sim = sim_env
        .or(if flight_default { Some(4) } else { None })
        .unwrap_or(i64::from(s.server.core.config.simulation_distance)) as i32;
    ensure!(
        sim <= view,
        "simulation distance {sim} exceeds view distance {view}"
    );
    s.server.core.config.view_distance = view;
    s.server.core.config.simulation_distance = sim;
    if let Some(load) = env_opt_f64("BEICHEN_FLEET_CHUNK_LOAD_RATE")? {
        ensure!(
            load.is_finite() && load >= -1.0 && load <= 100_000.0,
            "BEICHEN_FLEET_CHUNK_LOAD_RATE must be finite and in -1..=100000 chunks/sec, got {load}"
        );
        s.server.core.knobs.paper_global.player_max_chunk_load_rate = load;
    }
    if let Some(send) = env_opt_f64("BEICHEN_FLEET_CHUNK_SEND_RATE")? {
        ensure!(
            send.is_finite() && send >= -1.0 && send <= 100_000.0,
            "BEICHEN_FLEET_CHUNK_SEND_RATE must be finite and in -1..=100000 chunks/sec, got {send}"
        );
        s.server.core.knobs.paper_global.player_max_chunk_send_rate = send;
    }
    Ok((view, sim))
}

fn send(line: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}")?;
    Ok(out.flush()?)
}

fn run(case: &str, n: usize, warmup: u32, ticks: u32, root: &Path) -> Result<()> {
    ensure!(
        (1..=100_000).contains(&ticks) && warmup <= 10_000,
        "invalid duration"
    );
    let threshold: i32 = match std::env::var("BEICHEN_FLEET_THRESHOLD") {
        Ok(s) => s.parse()?,
        Err(std::env::VarError::NotPresent) => 256,
        Err(e) => return Err(e.into()),
    };
    ensure!(
        matches!(threshold, -1 | 256 | 2048),
        "unexpected backend threshold {threshold}"
    );
    let mut s = TestServer::bench_fleet(root, n, case == "gen", case == "wasm", threshold)?;
    // View/sim distances and chunk load/send rates, before any client
    // joins: the join clamp and chunk sender are built from these.
    let (view_distance, _sim_distance) = apply_env_config(&mut s, case)?;
    if case == "wasm" {
        // The fixture runs tick_once, not the dedicated server's tick::run,
        // so perform its mode installation explicitly before admitting clients.
        beichen_server::boot_plugins::install(&mut s.server);
        let g = s.server.services.game.as_deref().context("no guest host")?;
        ensure!(
            s.server.listens(EventKind::MoveAllowed)
                && s.server.listens(EventKind::CombatTelemetry)
                && g.supports_tick_batch()
                && g.has_unbatched_move_handler(),
            "both benchmark WASM hooks must be active"
        );
    }
    let mut proxy = proxy_child::Proxy::start(s.addr())?;
    send(&format!("LISTEN {}", proxy.addr()))?;
    let join = Instant::now();
    loop {
        s.tick();
        let online = &s.server.players.players;
        if online.len() == n && online.values().all(|p| p.client_loaded) {
            break;
        }
        ensure!(
            join.elapsed() < Duration::from_secs(90),
            "join timed out: {}/{} loaded",
            online.values().filter(|p| p.client_loaded).count(),
            n
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let join_ms = join.elapsed().as_secs_f64() * 1000.0;
    match case {
        "pvp" => combat::prepare(&mut s, n)?,
        "uhc" | "gen" | "scatter" | "spread" | "waves" => terrain::prepare(&mut s, n, case)?,
        "flight" => flight::prepare(&mut s, n, view_distance)?,
        "stress" => stress::prepare(&mut s, n)?,
        _ => {}
    }
    for _ in 0..warmup {
        let start = Instant::now();
        s.tick();
        std::thread::sleep(PERIOD.saturating_sub(start.elapsed()));
    }
    ensure!(
        s.server
            .players
            .players
            .values()
            .all(|p| p.conn.threshold() == usize::try_from(threshold).ok()),
        "backend compression negotiation mismatch"
    );
    if case == "flight" || std::env::var_os("BEICHEN_FLEET_VIEW_DISTANCE").is_some() {
        for p in s.server.players.players.values() {
            ensure!(p.view.view_distance == view_distance, "view clamped to {}", p.view.view_distance);
            if case == "flight" {
                ensure!(p.gamemode == beichen_player::GAMEMODE_SPECTATOR, "not a spectator");
            }
        }
    }
    // A cold join is a different workload. Both flight legs must begin
    // with an equally complete starting view, irrespective of the caps.
    let fill_ticks = if case == "flight" {
        let (fill, ready) = flight::drain(&mut s, n, 600, PERIOD);
        ensure!(ready, "incomplete starting view: {}", flight::missing_stats(&s, n, view_distance));
        fill
    } else {
        0
    };
    let mut metrics = measure(&mut s, case, n, ticks, join_ms, &mut proxy)?;
    metrics["backend_threshold"] = json!(threshold);
    if case == "flight" {
        // Post-window catch-up: the measured percentiles above cover only
        // the configured ticks. Now snapshot what was still missing at
        // window end, tick (bounded, clients still ACKing) until every
        // flyer's view is fully delivered, and verify the route home.
        let catchup_cap = env_opt_i64("BEICHEN_FLEET_FLIGHT_CATCHUP_TICKS")?
            .unwrap_or(400);
        ensure!(
            (0..=100_000).contains(&catchup_cap),
            "BEICHEN_FLEET_FLIGHT_CATCHUP_TICKS must be in 0..=100000, got {catchup_cap}"
        );
        // Verify every flyer already completed its route and reached hold at
        // its start point inside the measured window — before `drain` ticks
        // again, so a too-short `ticks` window fails closed instead of
        // silently absorbing remaining flight moves during catch-up.
        flight::verify_return(&s, n, view_distance)?;
        let at_stop = flight::missing_stats(&s, n, view_distance);
        let (catchup_ticks, complete) =
            flight::drain(&mut s, n, catchup_cap as u32, PERIOD);
        let after_drain = flight::missing_stats(&s, n, view_distance);
        ensure!(
            complete,
            "flight view never caught up within {catchup_cap} ticks: at_stop={at_stop} after_drain={after_drain}"
        );
        metrics["flight"] = json!({
            "initial_fill_ticks_after_warmup": fill_ticks,
            "at_stop": at_stop,
            "catchup_ticks": catchup_ticks,
            "catchup_cap_ticks": catchup_cap,
            "after_drain": after_drain,
        });
    }
    if case == "spread" {
        metrics["views_at_stop"] = flight::missing_stats(&s, n, view_distance);
    }
    send(&format!("RESULT {metrics}"))?;
    let mut done = String::new();
    std::io::stdin().read_line(&mut done)?;
    ensure!(
        done.trim() == "DONE",
        "driver disconnected before finishing"
    );
    proxy.shutdown()
}

#[cfg(not(target_os = "linux"))]
fn cpu_seconds() -> Result<f64> {
    bail!("fleet requires Linux process clocks and /proc")
}

#[cfg(target_os = "linux")]
fn cpu_seconds() -> Result<f64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the process clock fills a single writable timespec.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    ensure!(rc == 0, "process CPU clock unavailable");
    Ok(ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9)
}

/// One measured outer tick under `BC_WAVE_PROFILE=1` (all ns, stack values
/// collected into one preallocated `Vec` — nothing allocated per tick).
/// `outer` is the existing loop span (workload `step` + server `tick()`,
/// ending where the historical `dt`/`tick_cpu` are taken); `srv` is only
/// `s.tick()`, `phase_sum` the non-nested `tick_profile` phases of that
/// same tick, and `schedule` the preceding gap (tick-profile scan plus
/// pacing sleep until the next outer tick) whose on-CPU part is read from
/// the thread clock, so wall-minus-CPU there is genuine off-CPU waiting.
#[derive(Default, Clone, Copy)]
struct WaveTickProfile {
    outer_wall_ns: u64,
    outer_cpu_ns: u64,
    step_wall_ns: u64,
    step_cpu_ns: u64,
    srv_wall_ns: u64,
    srv_cpu_ns: u64,
    phase_sum_ns: u64,
    schedule_wall_ns: u64,
    schedule_cpu_ns: u64,
    combat_sustain_wall_ns: u64,
    combat_handler_wall_ns: u64,
    combat_residual_wall_ns: u64,
    combat_sustain_cpu_ns: u64,
    combat_handler_cpu_ns: u64,
    combat_residual_cpu_ns: u64,
}

fn wave_profile_enabled() -> bool {
    wave_profile_value(std::env::var("BC_WAVE_PROFILE").ok().as_deref())
}

fn wave_profile_value(v: Option<&str>) -> bool {
    v == Some("1")
}

/// Per-counter saturating deltas of `beichen_net::wave_snapshot()`:
/// (enqueue_count, enqueue_ns, writer_batches, writer_flush_ns,
/// writer_bytes, enqueue_failures).
fn wave_deltas(after: [u64; 6], before: [u64; 6]) -> [u64; 6] {
    let mut out = [0u64; 6];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = after[i].saturating_sub(before[i]);
    }
    out
}

fn wave_ns_mean_ms(total_ns: u64, ticks: u32) -> f64 {
    total_ns as f64 * 1e-6 / f64::from(ticks.max(1))
}

fn wave_signed_mean_ms(total_ns: i128, ticks: u32) -> f64 {
    total_ns as f64 * 1e-6 / f64::from(ticks.max(1))
}

/// JSON numbers are i64/u64-based; residuals are clamped into i64 range.
fn wave_i128_to_i64(v: i128) -> i64 {
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Worst tick by outer wall; strict `>` keeps the first maximum, matching
/// the historical `worst_tick` in `measure`.
fn wave_worst_outer_tick(ticks: &[WaveTickProfile]) -> Option<(usize, WaveTickProfile)> {
    let mut best: Option<(usize, WaveTickProfile)> = None;
    for (i, w) in ticks.iter().enumerate() {
        if best.is_none_or(|(_, b)| w.outer_wall_ns > b.outer_wall_ns) {
            best = Some((i, *w));
        }
    }
    best
}

/// Columnar per-tick arrays for `wave_profile_json`. `srv_residual_wall_ns`
/// is signed, so it is inserted between the two unsigned column groups
/// instead of joining the table.
fn wave_per_tick_ns_json(ticks: &[WaveTickProfile]) -> serde_json::Value {
    let columns: [(&str, fn(&WaveTickProfile) -> u64); 15] = [
        ("outer_wall_ns", |w| w.outer_wall_ns),
        ("outer_cpu_ns", |w| w.outer_cpu_ns),
        ("step_wall_ns", |w| w.step_wall_ns),
        ("step_cpu_ns", |w| w.step_cpu_ns),
        ("srv_wall_ns", |w| w.srv_wall_ns),
        ("srv_cpu_ns", |w| w.srv_cpu_ns),
        ("phase_sum_ns", |w| w.phase_sum_ns),
        ("schedule_wall_ns", |w| w.schedule_wall_ns),
        ("schedule_cpu_ns", |w| w.schedule_cpu_ns),
        ("combat_sustain_wall_ns", |w| w.combat_sustain_wall_ns),
        ("combat_handler_wall_ns", |w| w.combat_handler_wall_ns),
        ("combat_residual_wall_ns", |w| w.combat_residual_wall_ns),
        ("combat_sustain_cpu_ns", |w| w.combat_sustain_cpu_ns),
        ("combat_handler_cpu_ns", |w| w.combat_handler_cpu_ns),
        ("combat_residual_cpu_ns", |w| w.combat_residual_cpu_ns),
    ];
    let mut per_tick = json!({});
    let (head, tail) = columns.split_at(7);
    for &(name, get) in head {
        per_tick[name] = json!(ticks.iter().map(get).collect::<Vec<_>>());
    }
    per_tick["srv_residual_wall_ns"] = json!(
        ticks
            .iter()
            .map(|w| wave_i128_to_i64(i128::from(w.srv_wall_ns) - i128::from(w.phase_sum_ns)))
            .collect::<Vec<_>>()
    );
    for &(name, get) in tail {
        per_tick[name] = json!(ticks.iter().map(get).collect::<Vec<_>>());
    }
    per_tick
}

/// Build the `wave_profile` object from the owned per-tick snapshots:
/// takes the tick slice plus plain `Copy` scalars (`tick_count`, window
/// bounds, net counters), so nothing is moved out of the caller's
/// profile state and no borrowed profile value outlives the call.
///
/// Reconciliation identities (main thread, per outer tick):
///   outer  = step + srv
///   srv    = phase_sum + srv_residual (signed; untimed srv spans)
///   step   = sustain + handler + combat_residual (pvp; all zero for
///            other cases; the residual includes the once-per-step
///            deferred flush dropped at the end of `step_with_profile`,
///            before `s.tick()` opens production's own tick scope)
///   window = sum(outer) + sum(schedule preceding gaps) + unattributed
///            (head before tick 0 / tail after the last outer end)
/// The net deltas are writer-thread durations over the whole measured
/// window; they overlap wall and are not part of any sum.
///
/// Built as several small `json!` objects attached one key at a time:
/// a single literal with the means, `net`, `worst_tick` and the
/// per-tick columns recurses past the compiler's macro limit in
/// `json_internal` under both `fleet-bench` and `fleet-profile`.
fn wave_profile_json(
    ticks: &[WaveTickProfile],
    tick_count: u32,
    window_wall_ns: u64,
    window_cpu_ns: u64,
    net: [u64; 6],
) -> serde_json::Value {
    let mut totals = WaveTickProfile::default();
    let mut srv_residual_total_ns: i128 = 0;
    for w in ticks {
        totals.outer_wall_ns += w.outer_wall_ns;
        totals.outer_cpu_ns += w.outer_cpu_ns;
        totals.step_wall_ns += w.step_wall_ns;
        totals.step_cpu_ns += w.step_cpu_ns;
        totals.srv_wall_ns += w.srv_wall_ns;
        totals.srv_cpu_ns += w.srv_cpu_ns;
        totals.phase_sum_ns += w.phase_sum_ns;
        totals.schedule_wall_ns += w.schedule_wall_ns;
        totals.schedule_cpu_ns += w.schedule_cpu_ns;
        totals.combat_sustain_wall_ns += w.combat_sustain_wall_ns;
        totals.combat_handler_wall_ns += w.combat_handler_wall_ns;
        totals.combat_residual_wall_ns += w.combat_residual_wall_ns;
        totals.combat_sustain_cpu_ns += w.combat_sustain_cpu_ns;
        totals.combat_handler_cpu_ns += w.combat_handler_cpu_ns;
        totals.combat_residual_cpu_ns += w.combat_residual_cpu_ns;
        srv_residual_total_ns += i128::from(w.srv_wall_ns) - i128::from(w.phase_sum_ns);
    }
    let (worst_idx, worst) =
        wave_worst_outer_tick(ticks).unwrap_or((0, WaveTickProfile::default()));

    let mut profile = json!({ "ticks": tick_count });
    for (name, mean_ms) in [
        (
            "outer_wall_ms_mean",
            wave_ns_mean_ms(totals.outer_wall_ns, tick_count),
        ),
        (
            "outer_cpu_ms_mean",
            wave_ns_mean_ms(totals.outer_cpu_ns, tick_count),
        ),
        (
            "step_wall_ms_mean",
            wave_ns_mean_ms(totals.step_wall_ns, tick_count),
        ),
        (
            "step_cpu_ms_mean",
            wave_ns_mean_ms(totals.step_cpu_ns, tick_count),
        ),
        (
            "srv_wall_ms_mean",
            wave_ns_mean_ms(totals.srv_wall_ns, tick_count),
        ),
        (
            "srv_cpu_ms_mean",
            wave_ns_mean_ms(totals.srv_cpu_ns, tick_count),
        ),
        (
            "phase_sum_ms_mean",
            wave_ns_mean_ms(totals.phase_sum_ns, tick_count),
        ),
        (
            "srv_residual_ms_mean",
            wave_signed_mean_ms(srv_residual_total_ns, tick_count),
        ),
        (
            "schedule_wall_ms_mean",
            wave_ns_mean_ms(totals.schedule_wall_ns, tick_count),
        ),
        (
            "schedule_cpu_ms_mean",
            wave_ns_mean_ms(totals.schedule_cpu_ns, tick_count),
        ),
        (
            "combat_sustain_wall_ms_mean",
            wave_ns_mean_ms(totals.combat_sustain_wall_ns, tick_count),
        ),
        (
            "combat_handler_wall_ms_mean",
            wave_ns_mean_ms(totals.combat_handler_wall_ns, tick_count),
        ),
        (
            "combat_residual_wall_ms_mean",
            wave_ns_mean_ms(totals.combat_residual_wall_ns, tick_count),
        ),
        (
            "combat_sustain_cpu_ms_mean",
            wave_ns_mean_ms(totals.combat_sustain_cpu_ns, tick_count),
        ),
        (
            "combat_handler_cpu_ms_mean",
            wave_ns_mean_ms(totals.combat_handler_cpu_ns, tick_count),
        ),
        (
            "combat_residual_cpu_ms_mean",
            wave_ns_mean_ms(totals.combat_residual_cpu_ns, tick_count),
        ),
    ] {
        profile[name] = json!(mean_ms);
    }
    profile["window_wall_ns"] = json!(window_wall_ns);
    profile["window_thread_cpu_ns"] = json!(window_cpu_ns);
    profile["sum_outer_wall_ns"] = json!(totals.outer_wall_ns);
    profile["sum_schedule_wall_ns"] = json!(totals.schedule_wall_ns);
    profile["unattributed_wall_ns"] = json!(
        window_wall_ns.saturating_sub(totals.outer_wall_ns.saturating_add(totals.schedule_wall_ns))
    );
    profile["unattributed_thread_cpu_ns"] = json!(
        window_cpu_ns.saturating_sub(totals.outer_cpu_ns.saturating_add(totals.schedule_cpu_ns))
    );
    profile["net"] = json!({
        "enqueue_count": net[0],
        "enqueue_ns": net[1],
        "writer_batches": net[2],
        "writer_flush_ns": net[3],
        "writer_bytes": net[4],
        "enqueue_failures": net[5],
    });
    profile["worst_tick"] = json!({
        "index": worst_idx,
        "outer_wall_ns": worst.outer_wall_ns,
        "outer_cpu_ns": worst.outer_cpu_ns,
        "step_wall_ns": worst.step_wall_ns,
        "step_cpu_ns": worst.step_cpu_ns,
        "srv_wall_ns": worst.srv_wall_ns,
        "srv_cpu_ns": worst.srv_cpu_ns,
        "phase_sum_ns": worst.phase_sum_ns,
        "srv_residual_wall_ns": wave_i128_to_i64(
            i128::from(worst.srv_wall_ns) - i128::from(worst.phase_sum_ns)
        ),
        "schedule_wall_ns": worst.schedule_wall_ns,
        "schedule_cpu_ns": worst.schedule_cpu_ns,
        "combat_sustain_wall_ns": worst.combat_sustain_wall_ns,
        "combat_handler_wall_ns": worst.combat_handler_wall_ns,
        "combat_residual_wall_ns": worst.combat_residual_wall_ns,
        "combat_sustain_cpu_ns": worst.combat_sustain_cpu_ns,
        "combat_handler_cpu_ns": worst.combat_handler_cpu_ns,
        "combat_residual_cpu_ns": worst.combat_residual_cpu_ns,
    });
    profile["per_tick_ns"] = wave_per_tick_ns_json(ticks);
    profile
}

fn measure(
    s: &mut TestServer,
    case: &str,
    n: usize,
    ticks: u32,
    join_ms: f64,
    proxy: &mut proxy_child::Proxy,
) -> Result<serde_json::Value> {
    let players = |s: &TestServer| {
        s.server
            .players
            .players
            .values()
            .map(|p| i64::from(p.received_move_packet_count))
            .sum::<i64>()
    };
    let initial_moves = players(s);
    let before_chunks = terrain::resident(s);
    if case == "wasm" {
        let game = s
            .server
            .services
            .game
            .as_deref_mut()
            .context("guest host lost")?;
        game.set_plugin_profiling(true);
        game.take_plugin_stats();
    }
    let mut work = 0usize;
    let mut samples = Vec::with_capacity(ticks as usize);
    let mut tick_cpu = 0;
    let mut late = 0;
    let mut over_budget = 0;
    let mut worst_phase = (0.0, 0u8);
    let mut worst_tick = (Duration::ZERO, 0u32, 0.0, 0u8);
    let bytes_sent = |s: &TestServer| {
        s.server
            .players
            .players
            .values()
            .map(|p| p.conn.sent_wire_bytes())
            .sum::<u64>()
    };
    let backend_start = bytes_sent(s);
    #[cfg(feature = "fleet-profile")]
    let mut world_profile = {
        beichen_server::movement_profile::take();
        beichen_server::gameplay::spawning::spawn_profile_take();
        beichen_net::fleet_packets::reset();
        beichen_world::state::World::take_frame_stats();
        beichen_server::world::light_glue::take_light_stats();
        beichen_world::ticks::take_random_tick_chunks();
        beichen_world::tick_profile::Summary::start()
    };
    #[cfg(feature = "fleet-profile")]
    let mut memory = {
        let mut memory = working_set::WorkingSet::new(ticks, backend_start);
        memory.capture(0, s);
        memory
    };
    #[cfg(feature = "fleet-profile")]
    let mut misses = Vec::with_capacity(ticks.min(128) as usize);
    #[cfg(feature = "fleet-profile")]
    let mut spread = (case == "spread").then(|| terrain::SpreadProgress::new(s, n)).transpose()?;
    #[cfg(feature = "fleet-profile")]
    let mut phase_totals_ns = [0u64; beichen_server::tick::label::FIRST as usize - 1];
    #[cfg(feature = "fleet-profile")]
    let mut cumulative_ticking_chunk_ticks = 0u64;
    #[cfg(feature = "fleet-profile")]
    let mut cumulative_entity_ticks = 0u64;
    #[cfg(feature = "fleet-profile")]
    let mut cumulative_mob_ticks = 0u64;
    #[cfg(feature = "fleet-profile")]
    let mut worst_entity_tick: Option<(u32, u64, u64, u64, beichen_server::gameplay::mobs::parallel::EntityTickProfile)> = None;
    proxy.begin()?;
    send("START")?;
    #[cfg(feature = "fleet-alloc")]
    alloc::reset();
    // Opt-in wave profiling (`BC_WAVE_PROFILE=1`): when off, no snapshot is
    // taken, no per-tick values are kept, and RESULT gains no keys.
    let wave_enabled = wave_profile_enabled();
    let wave_net_before = if wave_enabled {
        beichen_net::wave_snapshot()
    } else {
        [0; 6]
    };
    let mut wave_ticks: Vec<WaveTickProfile> = if wave_enabled {
        Vec::with_capacity(ticks as usize)
    } else {
        Vec::new()
    };
    let mut wave_combat = combat::StepProfile::default();
    let mut wave_prev_outer_end: Option<(Instant, u64)> = None;
    let wave_window_cpu0 = if wave_enabled {
        beichen_profiler::thread_cpu_ns()
    } else {
        0
    };
    let cpu0 = cpu_seconds()?;
    let start = Instant::now();
    let mut deadline = start;
    for t in 0..ticks {
        let t0 = Instant::now();
        let c0 = beichen_profiler::thread_cpu_ns();
        // Preceding schedule gap (profile scan + pacing sleep of the
        // previous iteration), split by the thread clock into on-CPU and
        // off-CPU waiting. Zero on the first tick.
        let (wave_schedule_wall_ns, wave_schedule_cpu_ns) = if wave_enabled {
            match wave_prev_outer_end {
                Some((end_wall, end_cpu)) => (
                    t0.duration_since(end_wall).as_nanos() as u64,
                    c0.saturating_sub(end_cpu),
                ),
                None => (0, 0),
            }
        } else {
            (0, 0)
        };
        let wave_step_t0 = if wave_enabled {
            Some(Instant::now())
        } else {
            None
        };
        let wave_step_c0 = if wave_enabled {
            beichen_profiler::thread_cpu_ns()
        } else {
            0
        };
        // Include the workload itself in MSPT, not just the subsequent world tick.
        // For pvp, `combat::step_with_profile` holds its deferred-flush
        // scope for the whole step and drops it before returning, so the
        // flush is inside the step/outer timings here and lands before
        // the `s.tick()` below (production flushes at tick end instead).
        work += match case {
            "pvp" => combat::step_with_profile(
                s,
                n,
                t,
                if wave_enabled {
                    Some(&mut wave_combat)
                } else {
                    None
                },
            )?,
            "uhc" | "gen" | "scatter" | "spread" | "waves" => terrain::step(s, n, case, t)?,
            "stress" => stress::step(s, n, t)?,
            _ => 0,
        };
        let wave_step_wall_ns = wave_step_t0.map_or(0, |i| i.elapsed().as_nanos() as u64);
        let wave_step_cpu_ns = if wave_enabled {
            beichen_profiler::thread_cpu_ns().saturating_sub(wave_step_c0)
        } else {
            0
        };
        let wave_srv_t0 = if wave_enabled {
            Some(Instant::now())
        } else {
            None
        };
        let wave_srv_c0 = if wave_enabled {
            beichen_profiler::thread_cpu_ns()
        } else {
            0
        };
        s.tick();
        let wave_srv_wall_ns = wave_srv_t0.map_or(0, |i| i.elapsed().as_nanos() as u64);
        let wave_srv_cpu_ns = if wave_enabled {
            beichen_profiler::thread_cpu_ns().saturating_sub(wave_srv_c0)
        } else {
            0
        };
        let dt = t0.elapsed();
        let cpu_ns = beichen_profiler::thread_cpu_ns().saturating_sub(c0);
        let wave_outer_cpu_ns = cpu_ns;
        tick_cpu += cpu_ns;
        if wave_enabled {
            // Next tick's schedule segment starts at the outer end above:
            // the phase scan and pacing sleep below fall in it.
            wave_prev_outer_end = Some((Instant::now(), beichen_profiler::thread_cpu_ns()));
        }
        ensure!(
            s.server.players.players.len() == n,
            "player loss on tick {t}"
        );
        samples.push(dt.as_secs_f64() * 1000.0);
        over_budget += u32::from(dt > PERIOD);
        let profile = &s.server.services.tick_profile;
        let mut top = (0.0, 0u8);
        #[cfg(feature = "fleet-profile")]
        let mut phase_ns = [0u64; beichen_server::tick::label::FIRST as usize - 1];
        // Non-nested phase sum for this tick: `slot_stats(.., 1)` is the
        // newest ring row. `plugins` is nested inside events/player-tick/
        // game-hook and label ids (>= FIRST) inside game-hook, so both are
        // excluded — the same total `Profile::stats_all` reports.
        let mut wave_phase_sum_ns = 0u64;
        for ph in 1..beichen_server::tick::label::FIRST {
            let ms = profile.slot_stats(s.server.core.tick_count, ph, 1).0;
            #[cfg(feature = "fleet-profile")]
            {
                let ns = (ms * 1e6).round() as u64;
                phase_ns[usize::from(ph - 1)] = ns;
                phase_totals_ns[usize::from(ph - 1)] =
                    phase_totals_ns[usize::from(ph - 1)].saturating_add(ns);
            }
            if wave_enabled && ph != beichen_server::tick::phase::PLUGINS {
                wave_phase_sum_ns += (ms * 1e6).round() as u64;
            }
            if ms > top.0 {
                top = (ms, ph);
            }
        }
        if top.0 > worst_phase.0 {
            worst_phase = top;
        }
        if dt > worst_tick.0 {
            worst_tick = (dt, t, top.0, top.1);
        }
        #[cfg(feature = "fleet-profile")]
        let world_ns = world_profile.finish_tick(t);
        #[cfg(feature = "fleet-profile")]
        let entity_prof = {
            let ep = beichen_server::gameplay::mobs::parallel::last_entity_profile();
            let ent_ph_ns = phase_ns[usize::from(beichen_server::tick::phase::ENTITIES - 1)];
            if worst_entity_tick.as_ref().is_none_or(|w| ent_ph_ns > w.1) {
                worst_entity_tick = Some((t, ent_ph_ns, dt.as_nanos() as u64, cpu_ns, ep));
            }
            for level in &s.server.worlds.levels {
                cumulative_ticking_chunk_ticks += level
                    .world
                    .chunks
                    .values()
                    .filter(|lc| lc.is_ticking())
                    .count() as u64;
                for e in level.entities.iter() {
                    if !e.removed {
                        cumulative_entity_ticks += 1;
                        if matches!(e.data, beichen_player::entity::store::EntData::Mob(_)) {
                            cumulative_mob_ticks += 1;
                        }
                    }
                }
            }
            ep
        };
        #[cfg(feature = "fleet-profile")]
        if let Some(progress) = &mut spread {
            progress.observe(s, t);
        }
        if wave_enabled {
            wave_ticks.push(WaveTickProfile {
                outer_wall_ns: dt.as_nanos() as u64,
                outer_cpu_ns: wave_outer_cpu_ns,
                step_wall_ns: wave_step_wall_ns,
                step_cpu_ns: wave_step_cpu_ns,
                srv_wall_ns: wave_srv_wall_ns,
                srv_cpu_ns: wave_srv_cpu_ns,
                phase_sum_ns: wave_phase_sum_ns,
                schedule_wall_ns: wave_schedule_wall_ns,
                schedule_cpu_ns: wave_schedule_cpu_ns,
                combat_sustain_wall_ns: wave_combat.sustain_wall_ns,
                combat_handler_wall_ns: wave_combat.handler_wall_ns,
                combat_residual_wall_ns: wave_combat.residual_wall_ns(),
                combat_sustain_cpu_ns: wave_combat.sustain_cpu_ns,
                combat_handler_cpu_ns: wave_combat.handler_cpu_ns,
                combat_residual_cpu_ns: wave_combat.residual_cpu_ns(),
            });
        }
        deadline += PERIOD;
        let now = Instant::now();
        if now >= deadline {
            // Count every missed slot. Do not hide overload by catch-up bursts.
            let overrun = now.duration_since(deadline);
            let slots = 1 + overrun.as_millis() / PERIOD.as_millis();
            late += slots;
            #[cfg(feature = "fleet-profile")]
            misses.push((t, slots, dt.as_nanos(), cpu_ns, overrun.as_nanos(), phase_ns, world_ns, entity_prof));
            #[cfg(feature = "fleet-profile")]
            if (t + 1) % 100 == 0 || t + 1 == ticks {
                memory.capture(t + 1, s);
                deadline = Instant::now();
            } else {
                deadline = now;
            }
            #[cfg(not(feature = "fleet-profile"))]
            {
                deadline = now;
            }
        } else {
            #[cfg(feature = "fleet-profile")]
            if (t + 1) % 100 == 0 || t + 1 == ticks {
                memory.capture(t + 1, s);
            }
            let sleep_for = deadline.saturating_duration_since(Instant::now());
            if !sleep_for.is_zero() {
                std::thread::sleep(sleep_for);
            }
        }
    }
    let wall = start.elapsed().as_secs_f64();
    let cpu = cpu_seconds()? - cpu0;
    let wave_window_wall_ns = if wave_enabled {
        start.elapsed().as_nanos() as u64
    } else {
        0
    };
    let wave_window_cpu_ns = if wave_enabled {
        beichen_profiler::thread_cpu_ns().saturating_sub(wave_window_cpu0)
    } else {
        0
    };
    // Net window delta only: enqueue/flush durations run on the writer
    // threads, overlapping this thread's wall — never added to tick wall.
    let wave_net_after = if wave_enabled {
        beichen_net::wave_snapshot()
    } else {
        [0; 6]
    };
    #[cfg(feature = "fleet-alloc")]
    let allocations = alloc::take();
    let backend_s2c_bytes = bytes_sent(s)
        .checked_sub(backend_start)
        .context("backend connections changed")?;
    let proxy_stats = proxy.finish()?;
    let after_chunks = terrain::resident(s);
    terrain::verify_destinations(s, n, case, ticks)?;
    let moves = players(s) - initial_moves;
    let mut guest_calls = std::collections::BTreeMap::new();
    if case == "wasm" {
        let game = s
            .server
            .services
            .game
            .as_deref_mut()
            .context("guest host lost")?;
        game.set_plugin_profiling(false);
        for stats in game.take_plugin_stats() {
            guest_calls.insert(stats.name, stats.calls);
        }
        ensure!(
            guest_calls.values().filter(|&&calls| calls > 0).count() == 2,
            "missing guest calls: {guest_calls:?}"
        );
    }
    match case {
        "pvp" | "stress" | "scatter" | "gen" | "waves" | "spread" => {
            ensure!(work > 0, "no {case} actions")
        }
        "walk" | "native" | "mixed" | "legacy" | "v26_2" | "v26_3" | "uhc" | "wasm" | "flight" => {
            ensure!(moves > 0, "no movement")
        }
        _ => {}
    }
    samples.sort_unstable_by(f64::total_cmp);
    let percentile = |per_mille: usize| samples[(per_mille * samples.len()).div_ceil(1000) - 1];
    let status = std::fs::read_to_string("/proc/self/status")?;
    let rss = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .context("no RSS")?
        .parse::<u64>()?;
    let mut result = json!({
        "players": n, "ticks": ticks, "join_ms": join_ms, "wall_s": wall, "tps": f64::from(ticks) / wall,
        "view_distance": s.server.core.config.view_distance,
        "simulation_distance": s.server.core.config.simulation_distance,
        "chunk_load_rate_per_sec": s.server.core.knobs.paper_global.player_max_chunk_load_rate,
        "chunk_send_rate_per_sec": s.server.core.knobs.paper_global.player_max_chunk_send_rate,
        "p50_ms": percentile(500), "p99_ms": percentile(990), "p999_ms": percentile(999), "max_ms": samples.last(),
        "mean_ms": samples.iter().sum::<f64>() / f64::from(ticks), "over_50_ms": over_budget, "missed_slots": late,
        "tick_cpu_ms": tick_cpu as f64 * 1e-6 / f64::from(ticks), "engine_cpu_cores": cpu / wall, "engine_rss_kib": rss,
        "backend_s2c_bytes": backend_s2c_bytes,
        "worst_tick": worst_tick.1, "worst_tick_phase_ms": worst_tick.2,
        "worst_tick_phase": beichen_server::tick::phase::name(worst_tick.3),
        "largest_phase": beichen_server::tick::phase::name(worst_phase.1), "largest_phase_ms": worst_phase.0,
        "tier2_threads": s.server.services.tier2.threads(), "moves": moves, "actions": work,
        "resident_start": before_chunks, "resident_end": after_chunks, "loading_end": terrain::loading(s), "guest_calls": guest_calls
    });
    result["proxy"] = proxy_stats;
    if wave_enabled {
        let net = wave_deltas(wave_net_after, wave_net_before);
        result["wave_profile"] = wave_profile_json(
            &wave_ticks,
            ticks,
            wave_window_wall_ns,
            wave_window_cpu_ns,
            net,
        );
    }
    #[cfg(feature = "fleet-profile")]
    {
        result["movement"] = json!(beichen_server::movement_profile::take());
        result["spawning"] = json!(beichen_server::gameplay::spawning::spawn_profile_take());
        result["working_set"] = memory.report();
        if let Some(progress) = spread {
            result["spread"] = progress.report();
        }
        result["miss_phases"] = json!((1..beichen_server::tick::label::FIRST)
            .map(beichen_server::tick::phase::name).collect::<Vec<_>>());
        result["phase_totals_ns"] = json!(phase_totals_ns);
        let (frames_built, frame_invalidations) = beichen_world::state::World::take_frame_stats();
        let [light_dirty_sections, light_dirty_chunks, light_chunks_with_viewers, light_packets_sent] =
            beichen_server::world::light_glue::take_light_stats();
        let pkt_snap = beichen_net::fleet_packets::snapshot();
        let mut pkt_map = serde_json::Map::new();
        for (i, name) in beichen_net::fleet_packets::NAMES.iter().enumerate() {
            pkt_map.insert((*name).to_owned(), json!({
                "packets": pkt_snap[i].0,
                "wire_bytes": pkt_snap[i].1,
            }));
        }
        result["packet_classes"] = serde_json::Value::Object(pkt_map);
        result["chunk_frames"] = json!({
            "frames_built": frames_built,
            "frame_invalidations": frame_invalidations,
        });
        result["light_stats"] = json!({
            "dirty_sections": light_dirty_sections,
            "dirty_chunks": light_dirty_chunks,
            "chunks_with_viewers": light_chunks_with_viewers,
            "packets_sent": light_packets_sent,
        });
        result["active_work"] = json!({
            "cumulative_ticking_chunk_ticks": cumulative_ticking_chunk_ticks,
            "cumulative_entity_ticks": cumulative_entity_ticks,
            "cumulative_mob_ticks": cumulative_mob_ticks,
            "cumulative_random_tick_chunks": beichen_world::ticks::take_random_tick_chunks(),
        });
        let format_entity_prof = |ep: &beichen_server::gameplay::mobs::parallel::EntityTickProfile| {
            let n = ep.fork_join.num_threads.min(beichen_world::fork_join::MAX_PROFILED_WORKERS);
            let workers: Vec<_> = ep.fork_join.workers[..n].iter().enumerate().map(|(i, w)| {
                json!({
                    "id": i,
                    "wake_delay_ns": w.wake_delay_ns,
                    "exec_wall_ns": w.exec_wall_ns,
                    "exec_cpu_ns": w.exec_cpu_ns,
                    "items_claimed": w.items_claimed,
                })
            }).collect();
            json!({
                "pre_parallel_wall_ns": ep.pre_parallel_wall_ns,
                "pre_parallel_cpu_ns": ep.pre_parallel_cpu_ns,
                "stage0_wall_ns": ep.stage0_wall_ns,
                "stage0_cpu_ns": ep.stage0_cpu_ns,
                "pass1_wall_ns": ep.pass1_wall_ns,
                "pass1_cpu_ns": ep.pass1_cpu_ns,
                "join_flush_wall_ns": ep.join_flush_wall_ns,
                "join_flush_cpu_ns": ep.join_flush_cpu_ns,
                "join_deferred_wall_ns": ep.join_deferred_wall_ns,
                "join_deferred_cpu_ns": ep.join_deferred_cpu_ns,
                "join_residual_wall_ns": ep.join_residual_wall_ns,
                "join_residual_cpu_ns": ep.join_residual_cpu_ns,
                "dead_sweep_wall_ns": ep.dead_sweep_wall_ns,
                "dead_sweep_cpu_ns": ep.dead_sweep_cpu_ns,
                "num_batches": ep.num_batches,
                "stats": {
                    "total": ep.stats.total,
                    "fused": ep.stats.parallel_fused,
                    "deferred": ep.stats.parallel_deferred_travel,
                    "residual": ep.stats.serial_residual,
                },
                "slowest_batch": {
                    "batch_idx": ep.slowest_batch.batch_idx,
                    "entities": ep.slowest_batch.entities,
                    "wall_ns": ep.slowest_batch.wall_ns,
                    "cpu_ns": ep.slowest_batch.cpu_ns,
                },
                "slowest_entity": {
                    "eid": ep.slowest_entity.eid,
                    "type_id": ep.slowest_entity.type_id,
                    "wall_ns": ep.slowest_entity.wall_ns,
                    "cpu_ns": ep.slowest_entity.cpu_ns,
                },
                "fork_join": {
                    "num_threads": ep.fork_join.num_threads,
                    "total_items": ep.fork_join.total_items,
                    "dispatch_wall_ns": ep.fork_join.dispatch_wall_ns,
                    "join_wait_wall_ns": ep.fork_join.join_wait_wall_ns,
                    "join_wait_cpu_ns": ep.fork_join.join_wait_cpu_ns,
                    "notified_sleepers": ep.fork_join.notified_sleepers,
                    "workers": workers,
                },
            })
        };
        if let Some((wt, went, wwall, wcpu, ep)) = worst_entity_tick {
            result["worst_entity_tick"] = json!({
                "tick": wt,
                "entities_phase_ns": went,
                "wall_ns": wwall,
                "cpu_ns": wcpu,
                "profile": format_entity_prof(&ep),
            });
        }
        // World times are nested in the server phases, not additive. Send
        // one record per missed deadline *after* measurement so even a fully
        // overloaded long run cannot overflow the driver's RESULT line.
        for (tick, slots, wall_ns, cpu_ns, late_ns, phases, world, entity_prof) in misses {
            let row = json!({
                "tick": tick, "slots": slots, "wall_ns": wall_ns, "cpu_ns": cpu_ns,
                "late_ns": late_ns, "phase_ns": phases, "world_ns": world,
                "entity_profile": format_entity_prof(&entity_prof),
            });
            send(&format!("MISS {row}"))?;
        }
        result["world"] = json!(world_profile.rows());
        result["worst_scheduled_tick"] = json!(world_profile.worst_tick());
        result["worst_scheduled_blocks"] = json!(world_profile.worst_blocks());
    }
    #[cfg(feature = "fleet-alloc")]
    {
        result["allocations"] = json!(allocations.0);
        result["allocated_bytes"] = json!(allocations.1);
    }
    Ok(result)
}

#[cfg(test)]
mod wave_profile_tests {
    use super::{
        WaveTickProfile, wave_deltas, wave_i128_to_i64, wave_ns_mean_ms, wave_profile_value,
        wave_worst_outer_tick,
    };

    #[test]
    fn wave_env_accepts_only_exact_one() {
        assert!(wave_profile_value(Some("1")));
        assert!(!wave_profile_value(Some("0")));
        assert!(!wave_profile_value(Some("true")));
        assert!(!wave_profile_value(Some(" 1")));
        assert!(!wave_profile_value(Some("")));
        assert!(!wave_profile_value(None));
    }

    #[test]
    fn wave_deltas_saturate_per_counter() {
        assert_eq!(
            wave_deltas([10, 0, 7, 5, 9, 3], [4, 6, 7, 9, 1, 3]),
            [6, 0, 0, 0, 8, 0]
        );
        assert_eq!(wave_deltas([0; 6], [u64::MAX; 6]), [0; 6]);
    }

    #[test]
    fn wave_worst_keeps_first_max_and_empty_is_none() {
        assert!(wave_worst_outer_tick(&[]).is_none());
        let ticks = [
            WaveTickProfile {
                outer_wall_ns: 10,
                ..WaveTickProfile::default()
            },
            WaveTickProfile {
                outer_wall_ns: 30,
                ..WaveTickProfile::default()
            },
            WaveTickProfile {
                outer_wall_ns: 30,
                ..WaveTickProfile::default()
            },
        ];
        assert_eq!(wave_worst_outer_tick(&ticks).map(|(i, _)| i), Some(1));
    }

    #[test]
    fn wave_means_and_clamp_handle_edges() {
        assert_eq!(wave_ns_mean_ms(0, 0), 0.0);
        assert_eq!(wave_ns_mean_ms(2_000_000, 2), 1.0);
        assert_eq!(wave_i128_to_i64(-5), -5);
        assert_eq!(wave_i128_to_i64(i128::MAX), i64::MAX);
        assert_eq!(wave_i128_to_i64(i128::MIN), i64::MIN);
    }
}
