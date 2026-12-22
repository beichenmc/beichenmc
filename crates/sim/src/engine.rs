//! Seeded deterministic world + multi-plugin chaos simulation engine.

use std::collections::VecDeque;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use beichen_plugin_bridge::api::clock as virtual_clock;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::Serialize;

use crate::oracles::{
    PluginHealthRow, Violation, check_player_state_sanity, check_plugin_traps,
    check_sentinel_block, check_vanish_hidden, count_overworld_entities,
};
use crate::stacks::{StackKind, StagedPlugins, stage_stack};

/// Base simulated epoch timestamp (2026-01-01T00:00:00Z in ms).
const SIM_START_EPOCH_MS: i64 = 1_767_225_600_000;
const TICK_MS: i64 = 50;

#[derive(Debug, Clone)]
pub struct SimConfig {
    pub stack: StackKind,
    pub seed: u64,
    pub ticks: u32,
    pub bots: usize,
    pub profile: String,
    pub wasm_dir: Option<std::path::PathBuf>,
    pub manifests_root: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TickTiming {
    pub ticks_executed: usize,
    pub total_wall_ms: f64,
    pub ticks_per_sec: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SimReport {
    pub stack: String,
    pub seed: u64,
    pub seed_hex: String,
    pub passed: bool,
    pub plugins_loaded: Vec<String>,
    pub plugins_missing: Vec<String>,
    pub manifests_staged: usize,
    pub plugin_health: Vec<PluginHealthRow>,
    pub entities_start: usize,
    pub entities_end: usize,
    pub actions_executed: usize,
    pub timing: TickTiming,
    pub violations: Vec<Violation>,
    pub recent_actions: Vec<String>,
}

struct VirtualClockGuard;

impl VirtualClockGuard {
    fn start(epoch_ms: i64) -> Self {
        virtual_clock::set_virtual_millis(Some(epoch_ms));
        Self
    }
}

impl Drop for VirtualClockGuard {
    fn drop(&mut self) {
        virtual_clock::set_virtual_millis(None);
    }
}

struct Bot {
    name: String,
    is_admin: bool,
    client: Option<FakeClient>,
    has_open_menu: bool,
}

struct SimClock {
    tick: u32,
    samples_ms: Vec<f64>,
    actions: usize,
    recent: VecDeque<String>,
}

impl SimClock {
    fn new(capacity: usize) -> Self {
        Self {
            tick: 0,
            samples_ms: Vec::with_capacity(capacity),
            actions: 0,
            recent: VecDeque::with_capacity(40),
        }
    }

    fn step(&mut self, srv: &mut TestServer, n: u32) {
        for _ in 0..n {
            let t0 = Instant::now();
            virtual_clock::advance_virtual_millis(TICK_MS);
            srv.tick();
            self.samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            self.tick += 1;
        }
    }

    fn record(&mut self, msg: String) {
        self.actions += 1;
        if self.recent.len() == 40 {
            self.recent.pop_front();
        }
        self.recent.push_back(format!("[t={}] {msg}", self.tick));
    }
}

/// Run one full deterministic simulation for `(stack, seed)` and return a structured report.
pub fn run_simulation(cfg: &SimConfig) -> Result<SimReport> {
    let run_start = Instant::now();
    let _clock_guard = VirtualClockGuard::start(SIM_START_EPOCH_MS);

    let desired_plugins = cfg.stack.plugins();
    let staged: Option<StagedPlugins> = if desired_plugins.is_empty() {
        None
    } else {
        let wasm_dir = cfg
            .wasm_dir
            .as_deref()
            .context("plugin stack requires --wasm-dir (or auto-detected target dir)")?;
        let tag = format!("{}-{:08x}", cfg.stack.label().replace(['(', ')', ','], "_"), cfg.seed as u32);
        Some(stage_stack(
            &desired_plugins,
            wasm_dir,
            cfg.manifests_root.as_deref(),
            &tag,
        )?)
    };

    let loaded_names = staged.as_ref().map(|s| s.loaded.clone()).unwrap_or_default();
    let missing_names = staged.as_ref().map(|s| s.missing.clone()).unwrap_or_default();
    let manifests_staged = staged.as_ref().map(|s| s.manifest_count).unwrap_or(0);

    let mut srv = if let Some(ref st) = staged {
        let mut s = TestServer::with_profile_plugins_dir(&cfg.profile, st.dir(), cfg.seed)?;
        beichen_server::plugins::install(&mut s.server);
        s
    } else {
        TestServer::with_profile_seed(&cfg.profile, cfg.seed)?
    };

    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 0x9E37_79B9_7F4A_7C15);
    let mut violations: Vec<Violation> = Vec::new();
    let mut sc = SimClock::new(cfg.ticks as usize + 256);

    // --- Phase A: Boot health & platform setup ---
    sc.step(&mut srv, 5);
    if !loaded_names.is_empty() {
        check_plugin_traps(&mut srv, &loaded_names, sc.tick, &mut violations);
    }

    srv.setup_platform();
    srv.cmd("gamerule keep_inventory false");
    srv.cmd("gamerule spawn_mobs false");
    sc.step(&mut srv, 5);

    let entities_start = count_overworld_entities(&srv);

    // Connect bots: bot 0 is admin/staff, remaining are regular players/griefers/PvPers.
    let bot_count = cfg.bots.max(2).min(12);
    let default_names = [
        "sim_admin",
        "sim_alice",
        "sim_bob",
        "sim_griefer",
        "sim_charlie",
        "sim_dana",
        "sim_eve",
        "sim_frank",
        "sim_grace",
        "sim_heidi",
        "sim_ivan",
        "sim_judy",
    ];
    let mut bots: Vec<Bot> = Vec::with_capacity(bot_count);
    for (idx, &name) in default_names.iter().take(bot_count).enumerate() {
        let mut c = FakeClient::connect(&mut srv, name);
        let x = 2.0 + (idx as f64) * 2.5;
        srv.tp(name, x, 65.0, 2.0);
        c.pump(&mut srv);
        if idx == 0 {
            srv.cmd(&format!("op {name}"));
        }
        srv.give(name, "stone", 32);
        srv.give(name, "diamond_pickaxe", 1);
        srv.give(name, "iron_sword", 1);
        srv.give(name, "cooked_beef", 16);
        srv.give(name, "golden_shovel", 1);
        srv.give(name, "stick", 1);
        sc.step(&mut srv, 2);
        c.pump(&mut srv);
        bots.push(Bot {
            name: name.to_string(),
            is_admin: idx == 0,
            client: Some(c),
            has_open_menu: false,
        });
    }

    let has = |stem: &str| staged.as_ref().is_some_and(|s| s.has(stem));

    // --- Phase B: Directed Cross-Plugin Collision Probes ---
    let sentinel_pos = BlockPos::new(10, 65, 10);
    srv.cmd("setblock 10 65 10 minecraft:stone");
    srv.cmd("setblock 10 64 10 minecraft:stone");
    sc.step(&mut srv, 2);

    let mut region_protected = false;
    if has("regions") {
        // Test explicit coordinate arguments `/rg pos1 <x> <y> <z>` and `/rg pos2 <x> <y> <z>`.
        send_cmd(&mut bots, 0, &mut srv, "rg pos1 8 60 8");
        send_cmd(&mut bots, 0, &mut srv, "rg pos2 14 72 14");
        send_cmd(&mut bots, 0, &mut srv, "rg define sim_safezone");
        send_cmd(&mut bots, 0, &mut srv, "rg flag sim_safezone build deny");
        send_cmd(&mut bots, 0, &mut srv, "rg flag sim_safezone pvp deny");
        send_cmd(&mut bots, 0, &mut srv, "rg info sim_safezone");
        sc.step(&mut srv, 4);
        sc.record("regions: created sim_safezone (8..14, 60..72, 8..14)".into());
        region_protected = true;

        // Non-op griefer attempts to break the sentinel stone block inside sim_safezone.
        let griefer_idx = bot_count - 1;
        srv.tp(&bots[griefer_idx].name, 10.5, 65.0, 12.5);
        sc.step(&mut srv, 2);
        if let Some(c) = bots[griefer_idx].client.as_mut() {
            c.pump(&mut srv);
            c.dig_ticks(&mut srv, sentinel_pos, 1, 25);
            c.pump(&mut srv);
        }
        sc.step(&mut srv, 2);
        check_sentinel_block(&srv, sentinel_pos, "minecraft:stone", "regions_build_deny", sc.tick, &mut violations);
        sc.record("regions: verified non-op dig denied at sentinel".into());
    }

    // Chat priority collision: chat + chatcolor + teams + discordbridge.
    if has("chatcolor") {
        send_cmd(&mut bots, 1, &mut srv, "chatcolor red");
        sc.step(&mut srv, 2);
    }
    if has("teams") && bots.len() > 2 {
        send_cmd(&mut bots, 1, &mut srv, "team create Alpha");
        send_cmd(&mut bots, 1, &mut srv, "team invite sim_bob");
        send_cmd(&mut bots, 2, &mut srv, "team join Alpha");
        send_cmd(&mut bots, 1, &mut srv, "team pvp off");
        send_cmd(&mut bots, 1, &mut srv, "tc hello teammates from sim");
        sc.step(&mut srv, 4);
        sc.record("teams: created Alpha, joined sim_bob, pvp off, team chat".into());
    }
    if let Some(c) = bots[1].client.as_mut() {
        c.chat_send(&mut srv, "hello world @everyone <red>test</red>");
    }
    sc.step(&mut srv, 3);
    pump_all(&mut bots, &mut srv);
    sc.record("chat: sent cross-plugin formatted/mention chat message".into());

    // Basics: spawn, homes, warps, economy conservation & adversarial inputs.
    if has("basics") {
        send_cmd(&mut bots, 0, &mut srv, "setspawn");
        send_cmd(&mut bots, 0, &mut srv, "setwarp market");
        send_cmd(&mut bots, 0, &mut srv, "eco set sim_alice 1000");
        send_cmd(&mut bots, 0, &mut srv, "eco set sim_bob 500");
        send_cmd(&mut bots, 1, &mut srv, "sethome base");
        send_cmd(&mut bots, 1, &mut srv, "pay sim_bob 250");
        send_cmd(&mut bots, 1, &mut srv, "pay sim_bob -100");
        send_cmd(&mut bots, 1, &mut srv, "pay sim_bob 0");
        send_cmd(&mut bots, 1, &mut srv, "pay sim_bob 999999999999");
        send_cmd(&mut bots, 1, &mut srv, "pay sim_bob NaN");
        send_cmd(&mut bots, 1, &mut srv, "baltop");
        if bots.len() > 2 {
            send_cmd(&mut bots, 2, &mut srv, "tpa sim_alice");
            send_cmd(&mut bots, 1, &mut srv, "tpaccept");
        }
        sc.step(&mut srv, 5);
        virtual_clock::advance_virtual_millis(6_000);
        sc.step(&mut srv, 4);
        sc.record("basics: exercised spawn/warp/home/tpa/eco+adversarial pay".into());
    }

    // Claims: player land claim + trust + inspect.
    if has("claims") {
        srv.tp(&bots[1].name, -20.5, 65.0, -20.5);
        sc.step(&mut srv, 2);
        send_cmd(&mut bots, 1, &mut srv, "claim");
        send_cmd(&mut bots, 1, &mut srv, "trust sim_bob");
        send_cmd(&mut bots, 1, &mut srv, "claimslist");
        sc.step(&mut srv, 4);
        sc.record("claims: alice claimed chunk & trusted bob".into());
    }

    // Holograms + NPCs + Sit + Worlds + Tab + Menus + Builder + Blocklog.
    if has("holograms") {
        srv.tp(&bots[0].name, 0.5, 66.0, -10.5);
        sc.step(&mut srv, 2);
        send_cmd(&mut bots, 0, &mut srv, "holo create lobby_info Welcome {online}/{max_players}");
        send_cmd(&mut bots, 0, &mut srv, "holo addline lobby_info TPS: {tps}");
        send_cmd(&mut bots, 0, &mut srv, "holo list");
        sc.step(&mut srv, 5);
        sc.record("holograms: created dynamic hologram".into());
    }
    if has("npcs") {
        srv.tp(&bots[0].name, -5.5, 65.0, -10.5);
        sc.step(&mut srv, 2);
        send_cmd(&mut bots, 0, &mut srv, "npc create guide villager");
        send_cmd(&mut bots, 0, &mut srv, "npc action add guide [message] <green>Hello from NPC!");
        send_cmd(&mut bots, 0, &mut srv, "npc lookat guide true");
        send_cmd(&mut bots, 0, &mut srv, "npc list");
        sc.step(&mut srv, 6);
        sc.record("npcs: created click-command NPC with lookat".into());
    }
    if has("sit") {
        send_cmd(&mut bots, 1, &mut srv, "sit");
        sc.step(&mut srv, 3);
        send_cmd(&mut bots, 1, &mut srv, "sit");
        sc.step(&mut srv, 2);
        sc.record("sit: toggled /sit".into());
    }
    if has("worlds") {
        send_cmd(&mut bots, 0, &mut srv, "mv list");
        send_cmd(&mut bots, 0, &mut srv, "mv info minecraft:overworld");
        sc.step(&mut srv, 3);
        sc.record("worlds: queried /mv list & info".into());
    }
    if has("tab") {
        send_cmd(&mut bots, 0, &mut srv, "tab debug");
        send_cmd(&mut bots, 1, &mut srv, "sb");
        send_cmd(&mut bots, 1, &mut srv, "sb");
        sc.step(&mut srv, 4);
        sc.record("tab: ran /tab debug & toggled /sb".into());
    }
    if has("menus") {
        // Verify non-op can open `/gui main`, `/dm open main`, AND self-target `/dm open main sim_alice`.
        for open_cmd in ["gui main", "dm open main", "dm open main sim_alice"] {
            send_cmd(&mut bots, 1, &mut srv, open_cmd);
            sc.step(&mut srv, 3);
            if let Some(c) = bots[1].client.as_mut() {
                c.pump(&mut srv);
                if c.has_open_menu() {
                    c.click_open(&mut srv, 11);
                    c.pump(&mut srv);
                    if c.has_open_menu() {
                        c.close_menu(&mut srv);
                    }
                } else {
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "menus_open_gui".into(),
                        detail: format!("`/{open_cmd}` did not open a GUI screen for sim_alice"),
                    });
                }
            }
            sc.step(&mut srv, 2);
        }
        sc.record("menus: verified /gui main, /dm open main, and self-target /dm open main sim_alice".into());
    }
    if has("customcmd") {
        // Admin opens `/menu` (customcmd default perm is op) without colliding with `beichen-menus`.
        send_cmd(&mut bots, 0, &mut srv, "menu");
        sc.step(&mut srv, 3);
        if let Some(c) = bots[0].client.as_mut() {
            c.pump(&mut srv);
            if c.has_open_menu() {
                c.click_open(&mut srv, 11);
                c.pump(&mut srv);
                if c.has_open_menu() {
                    c.close_menu(&mut srv);
                }
            } else {
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "customcmd_open_menu".into(),
                    detail: "`/menu` by op did not open customcmd GUI screen".into(),
                });
            }
        }
        sc.step(&mut srv, 2);
        sc.record("customcmd: verified /menu opened by op".into());
    }
    if has("builder") {
        send_cmd(&mut bots, 0, &mut srv, "/pos1 25,65,25");
        send_cmd(&mut bots, 0, &mut srv, "/pos2 27,66,27");
        send_cmd(&mut bots, 0, &mut srv, "/set oak_planks");
        sc.step(&mut srv, 6);
        send_cmd(&mut bots, 0, &mut srv, "/undo");
        sc.step(&mut srv, 6);
        sc.record("builder: ran //set & //undo".into());
    }
    if has("blocklog") {
        send_cmd(&mut bots, 0, &mut srv, "co status");
        send_cmd(&mut bots, 0, &mut srv, "co lookup t:5m r:20");
        sc.step(&mut srv, 4);
        sc.record("blocklog: ran /co status & lookup".into());
    }

    // Vanish secrecy check.
    if has("vanish") {
        srv.tp(&bots[0].name, 3.0, 65.0, 3.0);
        srv.tp(&bots[1].name, 4.0, 65.0, 3.0);
        sc.step(&mut srv, 3);
        send_cmd(&mut bots, 0, &mut srv, "vanish");
        sc.step(&mut srv, 4);
        pump_all(&mut bots, &mut srv);
        if let Some(alice) = bots[1].client.as_ref() {
            check_vanish_hidden(alice, &bots[0].name, sc.tick, &mut violations);
        }
        send_cmd(&mut bots, 0, &mut srv, "vanish");
        sc.step(&mut srv, 3);
        sc.record("vanish: toggled /vanish & verified secrecy".into());
    }

    // PvP + CombatTag + Graves + Disconnect-mid-combat!
    {
        let fighter_a = 2.min(bot_count - 1);
        let fighter_b = bot_count - 1;
        if fighter_a != fighter_b {
            srv.tp(&bots[fighter_a].name, 30.0, 65.0, 30.0);
            srv.tp(&bots[fighter_b].name, 31.5, 65.0, 30.0);
            sc.step(&mut srv, 3);
            pump_all(&mut bots, &mut srv);
            let target_eid = srv.eid(&bots[fighter_b].name);
            if let Some(c) = bots[fighter_a].client.as_mut() {
                c.attack(&mut srv, target_eid);
            }
            sc.step(&mut srv, 3);
            if has("combattag") {
                send_cmd(&mut bots, fighter_b, &mut srv, "ct status");
                send_cmd(&mut bots, fighter_b, &mut srv, "spawn");
                sc.step(&mut srv, 2);
            }
            let b_name = bots[fighter_b].name.clone();
            if let Some(mut c) = bots[fighter_b].client.take() {
                c.quit(&mut srv);
            }
            sc.step(&mut srv, 5);
            let mut reconnected = FakeClient::connect(&mut srv, &b_name);
            reconnected.pump(&mut srv);
            if srv.health(&b_name) <= 0.0 {
                reconnected.respawn(&mut srv);
                sc.step(&mut srv, 3);
            }
            bots[fighter_b].client = Some(reconnected);
            sc.step(&mut srv, 3);
            virtual_clock::advance_virtual_millis(20_000);
            sc.step(&mut srv, 5);
            sc.record("pvp/combattag/graves: fought, combat-logged, reconnected, expired tag".into());
        }
    }

    if has("graves") {
        let victim = 1;
        let vname = bots[victim].name.clone();
        srv.tp(&vname, 35.0, 65.0, 35.0);
        sc.step(&mut srv, 2);
        let kill_out = srv.cmd(&format!("kill {vname}"));
        sc.step(&mut srv, 4);
        if let Some(c) = bots[victim].client.as_mut() {
            c.pump(&mut srv);
            c.respawn(&mut srv);
            c.pump(&mut srv);
        }
        sc.step(&mut srv, 4);
        send_cmd(&mut bots, victim, &mut srv, "graves");
        sc.step(&mut srv, 3);
        if let Some(c) = bots[victim].client.as_mut() {
            c.pump(&mut srv);
            if c.has_open_menu() {
                c.close_menu(&mut srv);
            } else {
                let chats: Vec<String> = c
                    .all::<mc_protocol::packets::play_clientbound_ui::SystemChat>()
                    .into_iter()
                    .rev()
                    .take(5)
                    .map(|p| format!("{:?}", p.content))
                    .collect();
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "graves_open_gui".into(),
                    detail: format!(
                        "`/graves` after death did not open a grave GUI screen (kill_out={kill_out:?}, recent_chat={chats:?})"
                    ),
                });
            }
        }
        sc.step(&mut srv, 2);
        sc.record("graves: killed alice, respawned, tested /graves GUI".into());
    }

    if has("inventorywatch") {
        send_cmd(&mut bots, 0, &mut srv, "invsee sim_alice");
        sc.step(&mut srv, 3);
        if let Some(c) = bots[0].client.as_mut() {
            c.pump(&mut srv);
            if c.has_open_menu() {
                c.close_menu(&mut srv);
            } else {
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "invsee_open_gui".into(),
                    detail: "`/invsee sim_alice` by op did not open an inventory GUI screen".into(),
                });
            }
        }
        sc.step(&mut srv, 2);
        sc.record("inventorywatch: admin tested /invsee sim_alice".into());
    }

    if has("discordbridge") {
        send_cmd(&mut bots, 1, &mut srv, "discord link");
        send_cmd(&mut bots, 1, &mut srv, "discord linked");
        sc.step(&mut srv, 3);
        sc.record("discordbridge: generated link code & checked status".into());
    }

    if !loaded_names.is_empty() {
        check_plugin_traps(&mut srv, &loaded_names, sc.tick, &mut violations);
    }
    check_player_state_sanity(&mut srv, sc.tick, &mut violations);

    // --- Phase C: Seeded Multi-Bot Chaos Fuzz Loop ---
    let chaos_commands = build_command_pool(&loaded_names);
    for tick_i in 0..cfg.ticks {
        sc.step(&mut srv, 1);

        if tick_i % 3 == 0 {
            let bot_idx = rng.random_range(0..bots.len());
            let roll: u32 = rng.random_range(0..100);
            let bname = bots[bot_idx].name.clone();

            if bots[bot_idx].client.is_none() {
                let mut c = FakeClient::connect(&mut srv, &bname);
                c.pump(&mut srv);
                if srv.health(&bname) <= 0.0 {
                    c.respawn(&mut srv);
                }
                bots[bot_idx].client = Some(c);
                bots[bot_idx].has_open_menu = false;
                sc.record(format!("reconnect {bname}"));
            } else if srv.health(&bname) <= 0.0 || !srv.player(&bname).has_client_loaded() {
                if srv.health(&bname) <= 0.0 {
                    if let Some(c) = bots[bot_idx].client.as_mut() {
                        c.pump(&mut srv);
                        c.respawn(&mut srv);
                        c.pump(&mut srv);
                    }
                    bots[bot_idx].has_open_menu = false;
                    sc.record(format!("auto-respawn {bname}"));
                }
            } else if roll < 22 {
                let nx = rng.random_range(-16.0..38.0);
                let nz = rng.random_range(-16.0..38.0);
                if let Some(c) = bots[bot_idx].client.as_mut() {
                    c.move_to(&mut srv, nx, 65.0, nz, true);
                }
                sc.record(format!("move {bname} -> ({nx:.1}, 65.0, {nz:.1})"));
            } else if roll < 38 {
                let msgs = [
                    "gg",
                    "@everyone test ping",
                    "hello <rainbow>world</rainbow>",
                    "&c&lcolor test",
                    "@team group up!",
                    "anyone selling iron?",
                ];
                let m = msgs[rng.random_range(0..msgs.len())];
                if let Some(c) = bots[bot_idx].client.as_mut() {
                    c.chat_send(&mut srv, m);
                }
                sc.record(format!("chat {bname}: {m}"));
            } else if roll < 68 && !chaos_commands.is_empty() {
                let cmd_template = &chaos_commands[rng.random_range(0..chaos_commands.len())];
                let target_idx = rng.random_range(0..bots.len());
                let cmd = cmd_template
                    .replace("{target}", &bots[target_idx].name)
                    .replace("{n}", &rng.random_range(1..25).to_string());
                send_cmd(&mut bots, bot_idx, &mut srv, &cmd);
                if cmd.starts_with("menu")
                    || cmd.starts_with("chatcolor")
                    || cmd.starts_with("graves")
                    || cmd.starts_with("invsee")
                {
                    bots[bot_idx].has_open_menu = true;
                }
                sc.record(format!("cmd {bname}: /{cmd}"));
            } else if roll < 78 {
                let bx = rng.random_range(-6..6);
                let bz = rng.random_range(-6..6);
                let pos = BlockPos::new(bx, 65, bz);
                srv.tp(&bname, bx as f64 + 1.5, 65.0, bz as f64 + 0.5);
                if let Some(c) = bots[bot_idx].client.as_mut() {
                    if rng.random_bool(0.5) {
                        c.place(&mut srv, BlockPos::new(bx, 64, bz), 1);
                        sc.record(format!("place {bname} at ({bx},65,{bz})"));
                    } else {
                        c.dig_ticks(&mut srv, pos, 1, 8);
                        sc.record(format!("dig {bname} at ({bx},65,{bz})"));
                    }
                }
            } else if roll < 86 {
                let other = (bot_idx + 1) % bots.len();
                if bots[other].client.is_some() {
                    let other_name = bots[other].name.clone();
                    let p = srv.player(&other_name).pos;
                    srv.tp(&bname, p.x + 1.2, p.y, p.z);
                    let other_eid = srv.eid(&other_name);
                    if let Some(c) = bots[bot_idx].client.as_mut() {
                        c.attack(&mut srv, other_eid);
                    }
                    sc.record(format!("attack {bname} -> {other_name}"));
                }
            } else if roll < 92 {
                let bot = &mut bots[bot_idx];
                if let Some(c) = bot.client.as_mut() {
                    c.pump(&mut srv);
                    if c.has_open_menu() {
                        let slot = rng.random_range(0..9) as i16;
                        c.click_open(&mut srv, slot);
                        c.pump(&mut srv);
                        if c.has_open_menu() && rng.random_bool(0.6) {
                            c.close_menu(&mut srv);
                        }
                        bot.has_open_menu = c.has_open_menu();
                        sc.record(format!("gui_click {bname} slot={slot}"));
                    } else {
                        bot.has_open_menu = false;
                    }
                }
            } else if roll < 96 && !bots[bot_idx].is_admin {
                if let Some(mut c) = bots[bot_idx].client.take() {
                    c.quit(&mut srv);
                }
                bots[bot_idx].has_open_menu = false;
                sc.record(format!("disconnect {bname}"));
            } else if !bots[bot_idx].is_admin {
                srv.cmd(&format!("kill {bname}"));
                sc.step(&mut srv, 2);
                if let Some(c) = bots[bot_idx].client.as_mut() {
                    c.pump(&mut srv);
                    if srv.health(&bname) <= 0.0 {
                        c.respawn(&mut srv);
                    }
                }
                sc.record(format!("death+respawn {bname}"));
            }

            pump_all(&mut bots, &mut srv);
        }

        if tick_i > 0 && tick_i % 100 == 0 {
            if region_protected {
                check_sentinel_block(&srv, sentinel_pos, "minecraft:stone", "regions_chaos", sc.tick, &mut violations);
            }
            check_player_state_sanity(&mut srv, sc.tick, &mut violations);
            if !loaded_names.is_empty() {
                check_plugin_traps(&mut srv, &loaded_names, sc.tick, &mut violations);
            }
            virtual_clock::advance_virtual_millis(5_000);
        }
    }

    // --- Phase D: Clean Disconnect, Expiry Sweep & Leak Audit ---
    if has("holograms") {
        send_cmd(&mut bots, 0, &mut srv, "holo delete lobby_info");
    }
    if has("npcs") {
        send_cmd(&mut bots, 0, &mut srv, "npc remove guide");
    }
    sc.step(&mut srv, 4);

    for bot in &mut bots {
        if let Some(mut c) = bot.client.take() {
            c.quit(&mut srv);
        }
    }
    virtual_clock::advance_virtual_millis(600_000);
    sc.step(&mut srv, 20);

    let plugin_health = if !loaded_names.is_empty() {
        check_plugin_traps(&mut srv, &loaded_names, sc.tick, &mut violations)
    } else {
        Vec::new()
    };
    if region_protected {
        check_sentinel_block(&srv, sentinel_pos, "minecraft:stone", "regions_final", sc.tick, &mut violations);
    }

    let entities_end = count_overworld_entities(&srv);
    if entities_end > entities_start + 50 {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "entity_leak".into(),
            detail: format!(
                "overworld entity count grew from {entities_start} to {entities_end} after disconnect & cleanup"
            ),
        });
    }

    let timing = compute_timing(&mut sc.samples_ms, run_start.elapsed().as_secs_f64() * 1000.0);

    Ok(SimReport {
        stack: cfg.stack.label(),
        seed: cfg.seed,
        seed_hex: format!("0x{:016X}", cfg.seed),
        passed: violations.is_empty(),
        plugins_loaded: loaded_names,
        plugins_missing: missing_names,
        manifests_staged,
        plugin_health,
        entities_start,
        entities_end,
        actions_executed: sc.actions,
        timing,
        violations,
        recent_actions: sc.recent.into_iter().collect(),
    })
}

fn send_cmd(bots: &mut [Bot], idx: usize, srv: &mut TestServer, cmd: &str) {
    if let Some(c) = bots[idx].client.as_mut() {
        c.command(srv, cmd);
    }
}

fn pump_all(bots: &mut [Bot], srv: &mut TestServer) {
    for b in bots.iter_mut() {
        if let Some(c) = b.client.as_mut() {
            c.pump(srv);
        }
    }
}

fn build_command_pool(loaded: &[String]) -> Vec<String> {
    let mut cmds = Vec::new();
    let has = |name: &str| loaded.iter().any(|s| s == name);

    if has("basics") {
        cmds.extend([
            "spawn",
            "home base",
            "warp market",
            "bal",
            "baltop",
            "pay {target} {n}",
            "afk",
            "back",
            "tpa {target}",
            "tpaccept",
            "seen {target}",
            "heal",
            "feed",
            "msg {target} hi from sim",
        ].into_iter().map(String::from));
    }
    if has("regions") {
        cmds.extend(["rg info sim_safezone", "rg list"].into_iter().map(String::from));
    }
    if has("claims") {
        cmds.extend(["claimslist", "trustlist"].into_iter().map(String::from));
    }
    if has("graves") {
        cmds.extend(["graves", "graves list"].into_iter().map(String::from));
    }
    if has("combattag") {
        cmds.extend(["ct status"].into_iter().map(String::from));
    }
    if has("teams") {
        cmds.extend([
            "team info",
            "team list",
            "team top",
            "tc ping {n}",
        ].into_iter().map(String::from));
    }
    if has("tab") {
        cmds.extend(["sb", "tab debug"].into_iter().map(String::from));
    }
    if has("menus") {
        cmds.extend(["gui main", "dm open main"].into_iter().map(String::from));
    }
    if has("customcmd") {
        cmds.extend(["menu"].into_iter().map(String::from));
    }
    if has("chatcolor") {
        cmds.extend(["chatcolor", "chatcolor aqua", "chatcolor clear"].into_iter().map(String::from));
    }
    if has("sit") {
        cmds.extend(["sit"].into_iter().map(String::from));
    }
    if has("holograms") {
        cmds.extend(["holo list"].into_iter().map(String::from));
    }
    if has("npcs") {
        cmds.extend(["npc list"].into_iter().map(String::from));
    }
    if has("worlds") {
        cmds.extend(["mv list"].into_iter().map(String::from));
    }
    if has("blocklog") {
        cmds.extend(["co status", "co lookup t:5m r:10"].into_iter().map(String::from));
    }
    if has("discordbridge") {
        cmds.extend(["discord linked"].into_iter().map(String::from));
    }
    cmds
}

fn compute_timing(samples: &mut [f64], total_wall_ms: f64) -> TickTiming {
    if samples.is_empty() {
        return TickTiming {
            ticks_executed: 0,
            total_wall_ms,
            ticks_per_sec: 0.0,
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            max_ms: 0.0,
        };
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round().clamp(0.0, (n - 1) as f64) as usize;
        samples[idx]
    };
    let tick_sum_sec: f64 = samples.iter().sum::<f64>() / 1000.0;
    let ticks_per_sec = if tick_sum_sec > 0.0 {
        n as f64 / tick_sum_sec
    } else {
        0.0
    };
    TickTiming {
        ticks_executed: n,
        total_wall_ms,
        ticks_per_sec,
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        max_ms: samples[n - 1],
    }
}

/// Write a structured JSON summary report to `path`.
pub fn write_json_report(path: &Path, reports: &[SimReport]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(reports)?;
    std::fs::write(path, json).with_context(|| format!("write JSON report {}", path.display()))
}
