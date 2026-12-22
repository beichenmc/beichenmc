//! Suite 4 (`scale`): 50-Bot Scale & Per-Plugin CPU Profiler Gate.
//!
//! Spawns 50 live protocol-777 `FakeClient` bots moving, fighting, chatting,
//! and running commands concurrently against `smp` (12 plugins) and `all`
//! (27 plugins), with `GameHooks::set_plugin_profiling(true)` active.
//!
//! Checks:
//! - Tick time budget at 50 players: `p95 < 25 ms`, `p99 < 45 ms`
//! - Ranked per-plugin CPU breakdown (`guest_cpu_ms`, `host_ms`, `us/tick`,
//!   hottest WIT entry hook, hottest host import)
//! - Zero plugin traps, zero disabled plugins, player/chat sanity at scale

use std::time::Instant;

use anyhow::{Context, Result};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_serverbound as sb;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use crate::oracles::{
    Violation, check_chat_index_sanity, check_player_state_sanity, check_plugin_traps,
};
use crate::stacks::{StackKind, stage_stack};
use crate::suites::{
    PluginCpuRow, SIM_START_EPOCH_MS, SuiteClock, SuiteConfig, SuiteReport, VirtualClockGuard,
    run_player_cmd_capture,
};

const P95_BUDGET_MS: f64 = 25.0;
const P99_BUDGET_MS: f64 = 45.0;

pub fn run_scale_suite(cfg: &SuiteConfig, stack: StackKind) -> Result<SuiteReport> {
    let start = Instant::now();
    let _clock = VirtualClockGuard::start(SIM_START_EPOCH_MS);

    let wasm_dir = cfg
        .wasm_dir
        .as_deref()
        .context("scale suite requires --wasm-dir (or auto-detected target dir)")?;
    let desired = stack.plugins();
    let stack_label = stack.label();
    let staged = stage_stack(
        &desired,
        wasm_dir,
        cfg.manifests_root.as_deref(),
        &format!("scale-{stack_label}-{:08x}", cfg.seed as u32),
    )?;

    let mut srv = TestServer::with_profile_plugins_dir(&cfg.profile, staged.dir(), cfg.seed)?;
    let bot_count = cfg.scale_bots.max(10);
    let measured_ticks = cfg.scale_ticks.max(60);
    srv.server.core.config.max_players = (bot_count as i32) + 16;
    beichen_server::plugins::install(&mut srv.server);

    let mut violations = Vec::new();
    let mut checks_passed = Vec::new();
    let mut notes = Vec::new();

    // Warmup clock (kept separate from measured 50-bot tick percentiles!)
    let mut warmup = SuiteClock::new(256);
    warmup.step(&mut srv, 5);
    check_plugin_traps(&mut srv, &staged.loaded, 0, &mut violations);

    srv.setup_platform();
    // Large flat obsidian/stone arena so all 50 bots have solid footing everywhere
    srv.cmd("fill -30 64 -30 30 64 30 minecraft:stone");
    srv.cmd("fill -30 65 -30 30 68 30 minecraft:air");
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("gamerule keep_inventory true");
    warmup.step(&mut srv, 4);

    // Connect 50 bots in a ring around (0, 65, 0)
    let mut bots: Vec<(String, FakeClient)> = Vec::with_capacity(bot_count);
    for i in 0..bot_count {
        let name = format!("sim_bot_{i:02}");
        let mut c = FakeClient::connect(&mut srv, &name);
        let angle = (i as f64) * std::f64::consts::TAU / (bot_count as f64);
        let radius = 4.0 + ((i % 5) as f64) * 3.0;
        let x = angle.cos() * radius;
        let z = angle.sin() * radius;
        srv.tp(&name, x, 65.0, z);
        warmup.step(&mut srv, 1);
        c.pump(&mut srv);
        if let Some(eid) = srv.server.find_player(&name)
            && let Some(p) = srv.server.players.players.get(&eid)
        {
            c.pos = p.pos;
        }
        if i == 0 {
            srv.cmd(&format!("op {name}"));
        }
        bots.push((name, c));
        if (i + 1) % 10 == 0 {
            warmup.step(&mut srv, 2);
            for (_, b) in bots.iter_mut() {
                b.pump(&mut srv);
            }
        }
    }
    warmup.step(&mut srv, 5);
    for (name, b) in bots.iter_mut() {
        b.pump(&mut srv);
        if let Some(eid) = srv.server.find_player(name)
            && let Some(p) = srv.server.players.players.get(&eid)
        {
            b.pos = p.pos;
        }
    }

    // Seed active world features so region/hologram/NPC/team listeners do real work at 50 players!
    if staged.has("regions") {
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "rg pos1 -6 60 -6", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "rg pos2 6 72 6", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "rg define scale_zone", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "rg flag scale_zone build deny", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "rg flag scale_zone greeting Welcome!", 2);
    }
    if staged.has("holograms") {
        let _ = run_player_cmd_capture(
            &mut srv,
            &mut warmup,
            &mut bots[0].1,
            "holo create scale_holo Online: {online} TPS: {tps}",
            2,
        );
    }
    if staged.has("npcs") {
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "npc create scale_npc villager", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "npc lookat scale_npc true", 2);
    }
    if staged.has("teams") {
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[1].1, "team create ScaleRed", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[2].1, "team create ScaleBlue", 2);
    }
    if staged.has("basics") {
        let _ = run_player_cmd_capture(&mut srv, &mut warmup, &mut bots[0].1, "eco set sim_bot_01 10000", 2);
    }
    warmup.step(&mut srv, 5);
    for (_, b) in bots.iter_mut() {
        b.pump(&mut srv);
    }

    // Enable per-plugin profiler and reset warmup counters
    if let Some(g) = srv.server.services.game.as_deref_mut() {
        g.set_plugin_profiling(true);
        let _ = g.take_plugin_stats();
    }

    // =========================================================================
    // MEASURED 50-BOT STEADY-STATE LOAD LOOP
    // =========================================================================
    let mut sc = SuiteClock::new(measured_ticks as usize + 16);
    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 0x5CA1_E050);
    let player_cmds = ["bal", "homes", "team list", "sb", "claimslist", "ct status"];

    let mut total_moves = 0usize;
    let mut total_chats = 0usize;
    let mut total_cmds = 0usize;
    let mut total_attacks = 0usize;

    for t in 0..measured_ticks {
        // 1. 25 bots move simultaneously on every single tick (crossing region border + triggering NPC lookat)
        let stride = (t as usize * 7) % bot_count;
        for k in 0..(bot_count / 2) {
            let idx = (stride + k) % bot_count;
            let (ref _name, ref mut client) = bots[idx];
            let dx = rng.random_range(-0.35_f64..=0.35_f64);
            let dz = rng.random_range(-0.35_f64..=0.35_f64);
            let nx = (client.pos.x + dx).clamp(-22.0, 22.0);
            let nz = (client.pos.z + dz).clamp(-22.0, 22.0);
            client.send(
                sb::MovePlayerPos::ID,
                &sb::MovePlayerPos {
                    x: nx,
                    y: 65.0,
                    z: nz,
                    on_ground: true,
                    horizontal_collision: false,
                },
            );
            client.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
            client.pos = Vec3 { x: nx, y: 65.0, z: nz };
            total_moves += 1;
        }

        // 2. Every 5 ticks: 2 bots send chat messages (hits chat, chatcolor, teams, blocklog, discordbridge)
        if t % 5 == 0 {
            let speaker = (t as usize / 5) % bot_count;
            bots[speaker].1.send(
                sb::Chat::ID,
                &sb::Chat {
                    message: format!("scale msg tick {t} from bot {speaker}"),
                    time_stamp: mc_protocol::Instant(0),
                    salt: 0,
                    signature: None,
                    last_seen_offset: 0,
                    last_seen_acknowledged: Default::default(),
                    last_seen_checksum: 0,
                },
            );
            total_chats += 1;
        }

        // 3. Every 4 ticks: 2 bots execute plugin commands concurrently
        if t % 4 == 0 {
            let caller = (t as usize / 4) % bot_count;
            let cmd = player_cmds[(t as usize / 4) % player_cmds.len()];
            bots[caller].1.send(
                sb::ChatCommand::ID,
                &sb::ChatCommand {
                    command: cmd.to_string(),
                },
            );
            total_cmds += 1;
        }

        // 4. Every 10 ticks: 2 bots swing at neighboring bots (hits combattag, teams, regions PvP)
        if t % 10 == 0 && bot_count >= 4 {
            let a = (t as usize / 10) % (bot_count - 1);
            let b = a + 1;
            if let Some(target_eid) = srv.server.find_player(&bots[b].0) {
                bots[a].1.attack_queued(target_eid);
                total_attacks += 1;
            }
        }

        // Measure ONE simultaneous 50-bot server tick
        sc.step(&mut srv, 1);

        // Drain client TCP read buffers periodically so OS loopback buffers never stall
        if t % 10 == 9 {
            for (name, c) in bots.iter_mut() {
                c.pump(&mut srv);
                if srv.server.find_player(name).is_some() && srv.health(name) <= 0.0 {
                    c.respawn(&mut srv);
                }
            }
        }
    }

    // Check if any bot got unexpectedly disconnected/kicked during the 50-bot run
    let mut disconnected = 0usize;
    for (name, c) in bots.iter_mut() {
        c.pump(&mut srv);
        if srv.server.find_player(name).is_none() {
            disconnected += 1;
            if disconnected <= 5 {
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "scale_bot_disconnected".into(),
                    detail: format!(
                        "bot '{name}' disconnected during 50-bot run (kicked={:?})",
                        c.kicked
                    ),
                });
            }
        }
    }
    if disconnected > 5 {
        notes.push(format!("total disconnected bots: {disconnected}/{bot_count}"));
    }

    // Snapshot & disable per-plugin profiler
    let raw_stats = if let Some(g) = srv.server.services.game.as_deref_mut() {
        let s = g.take_plugin_stats();
        g.set_plugin_profiling(false);
        s
    } else {
        Vec::new()
    };

    for (_, c) in bots.iter_mut() {
        c.pump(&mut srv);
    }

    let timing = sc.finish(start.elapsed().as_secs_f64() * 1000.0);

    // Build ranked per-plugin CPU profile
    let mut cpu_profile: Vec<PluginCpuRow> = raw_stats
        .into_iter()
        .map(|s| {
            let guest_cpu_ms = s.guest_cpu_ns as f64 / 1_000_000.0;
            let guest_wall_ms = s.guest_wall_ns as f64 / 1_000_000.0;
            let host_ms = s.host_ns as f64 / 1_000_000.0;
            let total_ns = s.guest_wall_ns.max(s.guest_cpu_ns) + s.host_ns;
            let total_ms = total_ns as f64 / 1_000_000.0;
            let us_per_tick = if measured_ticks > 0 {
                (total_ns as f64 / 1000.0) / (measured_ticks as f64)
            } else {
                0.0
            };
            let top_entry = s
                .by_entry
                .iter()
                .max_by_key(|(_, (_, ns))| *ns)
                .map(|(k, (cnt, ns))| format!("{k}({cnt}x,{:.2}ms)", *ns as f64 / 1e6))
                .unwrap_or_else(|| "-".into());
            let top_import = s
                .by_import
                .iter()
                .max_by_key(|(_, (_, ns))| *ns)
                .map(|(k, (cnt, ns))| format!("{k}({cnt}x,{:.2}ms)", *ns as f64 / 1e6))
                .unwrap_or_else(|| "-".into());
            PluginCpuRow {
                name: s.name,
                calls: s.calls,
                guest_cpu_ms,
                guest_wall_ms,
                host_ms,
                total_ms,
                us_per_tick,
                top_entry,
                top_import,
            }
        })
        .collect();
    cpu_profile.sort_by(|a, b| {
        b.total_ms
            .partial_cmp(&a.total_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    notes.push(format!(
        "50-bot load ({bot_count} bots x {measured_ticks} ticks): moves={total_moves}, chats={total_chats}, cmds={total_cmds}, attacks={total_attacks}"
    ));

    // Performance gate checks
    if timing.p95_ms <= P95_BUDGET_MS {
        checks_passed.push(format!(
            "scale:p95_{:.2}ms_under_{:.0}ms",
            timing.p95_ms, P95_BUDGET_MS
        ));
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "scale_p95_budget".into(),
            detail: format!(
                "{stack_label} at {bot_count} bots exceeded p95 budget: {:.2} ms > {:.1} ms (p50={:.2} ms, p99={:.2} ms, max={:.2} ms)",
                timing.p95_ms, P95_BUDGET_MS, timing.p50_ms, timing.p99_ms, timing.max_ms
            ),
        });
    }
    if timing.p99_ms <= P99_BUDGET_MS {
        checks_passed.push(format!(
            "scale:p99_{:.2}ms_under_{:.0}ms",
            timing.p99_ms, P99_BUDGET_MS
        ));
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "scale_p99_budget".into(),
            detail: format!(
                "{stack_label} at {bot_count} bots exceeded p99 budget: {:.2} ms > {:.1} ms (max={:.2} ms)",
                timing.p99_ms, P99_BUDGET_MS, timing.max_ms
            ),
        });
    }

    let plugin_health = check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);
    check_player_state_sanity(&mut srv, sc.tick, &mut violations);
    for (name, c) in &bots {
        check_chat_index_sanity(name, c, sc.tick, &mut violations);
    }

    Ok(SuiteReport {
        suite: format!("scale:{stack_label}"),
        passed: violations.is_empty(),
        plugins_loaded: staged.loaded.clone(),
        plugins_missing: staged.missing.clone(),
        plugin_health,
        timing,
        checks_passed,
        violations,
        notes,
        cpu_profile,
    })
}
