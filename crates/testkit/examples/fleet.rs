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
        beichen_world::tick_profile::Summary::start()
    };
    proxy.begin()?;
    send("START")?;
    #[cfg(feature = "fleet-alloc")]
    alloc::reset();
    let cpu0 = cpu_seconds()?;
    let start = Instant::now();
    let mut deadline = start;
    for t in 0..ticks {
        let t0 = Instant::now();
        let c0 = beichen_profiler::thread_cpu_ns();
        // Include the workload itself in MSPT, not just the subsequent world tick.
        work += match case {
            "pvp" => combat::step(s, n, t)?,
            "uhc" | "gen" | "scatter" | "spread" | "waves" => terrain::step(s, n, case, t)?,
            "stress" => stress::step(s, n, t)?,
            _ => 0,
        };
        s.tick();
        let dt = t0.elapsed();
        tick_cpu += beichen_profiler::thread_cpu_ns().saturating_sub(c0);
        ensure!(
            s.server.players.players.len() == n,
            "player loss on tick {t}"
        );
        samples.push(dt.as_secs_f64() * 1000.0);
        over_budget += u32::from(dt > PERIOD);
        let profile = &s.server.services.tick_profile;
        let mut top = (0.0, 0u8);
        for ph in 1..beichen_server::tick::label::FIRST {
            let ms = profile.slot_stats(s.server.core.tick_count, ph, 1).0;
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
        world_profile.finish_tick(t);
        deadline += PERIOD;
        let now = Instant::now();
        if now >= deadline {
            // Count every missed slot. Do not hide overload by catch-up bursts.
            late += 1 + now.duration_since(deadline).as_millis() / PERIOD.as_millis();
            deadline = now;
        } else {
            std::thread::sleep(deadline - now);
        }
    }
    let wall = start.elapsed().as_secs_f64();
    let cpu = cpu_seconds()? - cpu0;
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
    #[cfg(feature = "fleet-profile")]
    {
        result["movement"] = json!(beichen_server::movement_profile::take());
        result["spawning"] = json!(beichen_server::gameplay::spawning::spawn_profile_take());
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
