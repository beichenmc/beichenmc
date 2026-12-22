//! Suite 3 (`fuzz`): Adversarial Command, Path-Traversal, Corrupted-Config Fuzzer
//! + 27/27 Plugin Coverage Probes (`anvilcolors`, `feather_bridge`, `voice`, `startcommands`).
//!
//! Catches:
//! - Guest WASM panics/traps on hostile inputs (huge strings, unclosed MiniMessage,
//!   integer overflows, `NaN`/`inf`, RTL/Unicode, path traversal)
//! - Storage sandbox escapes (`../../escape`, `..\evil.yml`, Windows reserved names)
//! - Boot crashes when `config.yml` is empty, syntactically broken, or wrong-typed
//! - Dead / unexercised plugins across the full 27-plugin catalog

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use beichen_plugin_bridge::api::clock as virtual_clock;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

use crate::oracles::{
    Violation, check_chat_index_sanity, check_player_state_sanity, check_plugin_traps,
};
use crate::stacks::{StackKind, stage_stack};
use crate::suites::{
    SIM_START_EPOCH_MS, SuiteClock, SuiteConfig, SuiteReport, VirtualClockGuard,
    run_player_cmd_capture,
};

fn collect_top_level_names(dir: &Path) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            set.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    set
}

fn scan_for_escape_files(dir: &Path, hits: &mut Vec<String>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.contains("escape") || name.contains("evil") || name.contains("pwned") {
                hits.push(entry.path().display().to_string());
            }
        }
    }
}

pub fn run_fuzz_suite(cfg: &SuiteConfig) -> Result<SuiteReport> {
    let start = Instant::now();
    let _clock = VirtualClockGuard::start(SIM_START_EPOCH_MS);

    let wasm_dir = cfg
        .wasm_dir
        .as_deref()
        .context("fuzz suite requires --wasm-dir (or auto-detected target dir)")?;
    let desired = StackKind::All.plugins();

    let mut violations = Vec::new();
    let mut checks_passed = Vec::new();
    let mut notes = Vec::new();
    let mut sc = SuiteClock::new(1024);

    // =========================================================================
    // PART A + B: 27/27 Coverage Probes + Adversarial Command & Path-Traversal Fuzzing
    // =========================================================================
    let staged = stage_stack(
        &desired,
        wasm_dir,
        cfg.manifests_root.as_deref(),
        &format!("fuzz-{:08x}", cfg.seed as u32),
    )?;

    // Pre-seed `startcommands/config.yml` BEFORE boot so its delayed start + join commands run!
    let sc_dir = staged.dir().join("startcommands");
    std::fs::create_dir_all(&sc_dir)?;
    std::fs::write(
        sc_dir.join("config.yml"),
        "config-version: 3\nstart-commands:\n  - \"d=0.5;say startcommands_boot_ok\"\njoin-commands:\n  - \"say startcommands_join_{PLAYER}\"\n",
    )?;

    let parent_temp = staged.dir().parent().map(Path::to_path_buf);
    let parent_before = parent_temp
        .as_deref()
        .map(collect_top_level_names)
        .unwrap_or_default();

    let plugin_health_part1;
    {
        let mut srv = TestServer::with_profile_plugins_dir(&cfg.profile, staged.dir(), cfg.seed)?;
        beichen_server::plugins::install(&mut srv.server);
        sc.step(&mut srv, 20); // >= 10 ticks so d=0.5 startcommands fires
        check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);

        srv.setup_platform();
        srv.cmd("gamerule spawn_mobs false");
        sc.step(&mut srv, 3);

        let mut admin = FakeClient::connect(&mut srv, "sim_admin");
        srv.cmd("op sim_admin");
        srv.tp("sim_admin", 3.5, 65.0, 5.5);
        admin.pump(&mut srv);

        let mut alice = FakeClient::connect(&mut srv, "sim_alice");
        srv.tp("sim_alice", 7.5, 65.0, 5.5);
        alice.pump(&mut srv);
        sc.step(&mut srv, 5);

        // --- 27/27 Coverage Probe 1: `anvilcolors` (open anvil + rename with hex/legacy colors) ---
        {
            let anvil_pos = BlockPos::new(5, 65, 5);
            srv.cmd("setblock 5 64 5 minecraft:stone");
            srv.cmd("setblock 5 65 5 minecraft:anvil");
            srv.give("sim_admin", "iron_sword", 1);
            srv.cmd("xp add sim_admin 30 levels");
            sc.step(&mut srv, 3);
            admin.pump(&mut srv);
            // Select empty hotbar slot 8 so right-clicking opens the anvil screen cleanly
            admin.set_held(&mut srv, 8);
            admin.place(&mut srv, anvil_pos, 1);
            sc.step(&mut srv, 3);
            admin.pump(&mut srv);
            if admin.has_open_menu() {
                if let Some(flat_sword) = admin.inv_slot("iron_sword") {
                    // Anvil menu slots: 0=input1, 1=input2, 2=result, 3..38=player inv
                    // Player flat slots 9..35 -> container 3..29; hotbar 36..44 -> container 30..38
                    let container_slot = if flat_sword >= 36 {
                        (flat_sword - 36 + 30) as i16
                    } else if flat_sword >= 9 {
                        (flat_sword - 9 + 3) as i16
                    } else {
                        30
                    };
                    admin.shift_click_open(&mut srv, container_slot);
                    sc.step(&mut srv, 2);
                }
                admin.rename(&mut srv, "&c&lBeichen &#FF00AA");
                sc.step(&mut srv, 3);
                admin.rename(&mut srv, "&k&l&m&n&o&r&#ZZZZZZ&x&1&2&3&4&5&6");
                sc.step(&mut srv, 3);
                admin.close_menu(&mut srv);
                checks_passed.push("coverage:anvilcolors_rename_exercised".into());
            } else {
                notes.push("anvilcolors: anvil screen did not open on right-click; testing `/anvilcolors reload` fallback".into());
                let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "anvilcolors reload", 2);
            }
        }

        // --- 27/27 Coverage Probe 2: `feather_bridge` (handshake + malformed packets) ---
        {
            // Valid Feather v6 handshake: C2S_HANDSHAKE (VarInt 0) + protocol version (VarInt 6)
            alice.send_plugin_message(&mut srv, "feather:client", &[0x00, 0x06]);
            sc.step(&mut srv, 3);
            // Malformed/truncated/oversized VarInt fuzz packets on feather:client
            for bad_payload in [
                &[][..],
                &[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
                &[0x01, 0x00, 0xFF, 0x7F],
                &[0x01, 0x01, 0x05, b'a', b'b'],
                &[0x7F, 0x00, 0x00],
            ] {
                alice.send_plugin_message(&mut srv, "feather:client", bad_payload);
            }
            sc.step(&mut srv, 4);
            checks_passed.push("coverage:feather_bridge_wire_fuzzed".into());
        }

        // --- 27/27 Coverage Probe 3: `voice` (request_secret + malformed packets) ---
        {
            // Valid SimpleVoiceChat compat 20 request_secret (big-endian i32 = 20)
            alice.send_plugin_message(&mut srv, "voicechat:request_secret", &20i32.to_be_bytes());
            sc.step(&mut srv, 3);
            // Adversarial/truncated voicechat packets
            alice.send_plugin_message(&mut srv, "voicechat:request_secret", &[]);
            alice.send_plugin_message(&mut srv, "voicechat:request_secret", &[0xFF, 0xFF]);
            alice.send_plugin_message(&mut srv, "voicechat:create_group", &[0x00, 0xFF, 0xFF, 0xFF]);
            alice.send_plugin_message(&mut srv, "voicechat:update_state", &[0x01, 0x02, 0x03]);
            sc.step(&mut srv, 4);
            checks_passed.push("coverage:voice_wire_fuzzed".into());
        }

        // --- Exercise remaining plugins so we hit 27/27 ---
        for probe_cmd in [
            "lp help",
            "discord",
            "invsee sim_alice",
            "invrollback sim_alice",
            "sit",
            "sit",
            "vanish",
            "vanish",
            "mv list",
            "tab debug",
            "co status",
            "graves",
            "gui main",
            "menu",
            "ct status",
            "cmdhide reload",
            "startcommands reload",
            "chatcolor red",
            "bal",
            "rg list",
            "holo list",
            "npc list",
            "team list",
            "claimslist",
            "/pos1 20,65,20",
        ] {
            let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, probe_cmd, 2);
            if admin.has_open_menu() {
                admin.close_menu(&mut srv);
            }
        }
        sc.step(&mut srv, 4);

        // --- PART B: Adversarial Command & Path-Traversal Fuzzer ---
        let long_str = "A".repeat(4096);
        let hostile_names: Vec<&str> = vec![
            "../../escape",
            "..\\..\\escape",
            "../evil.yml",
            "a/b/c/d",
            "/etc/passwd",
            "C:\\Windows\\win.ini",
            "NUL",
            "CON",
            ".",
            "..",
            "<red><bold><hover:show_text:'<click:run_command:/op>",
            "北辰🔥\u{202E}rtl",
            "%s%s%n%x",
            "{player}{online}{tps}",
            long_str.as_str(),
        ];
        let hostile_nums = [
            "-2147483648",
            "2147483647",
            "99999999999999999999",
            "-99999999999999999999",
            "NaN",
            "inf",
            "-inf",
            "-0.0",
            "1e308",
            "0",
            "-1",
        ];

        // 1. Path-traversal & string fuzzing across stateful name/file-keyed commands
        let name_cmd_templates = [
            "sethome",
            "home",
            "delhome",
            "setwarp",
            "warp",
            "delwarp",
            "nick",
            "rg define",
            "rg info",
            "rg remove",
            "holo create",
            "holo delete",
            "npc create",
            "npc delete",
            "team create",
            "team tag",
            "team desc",
            "gui",
            "dm open",
            "chatcolor",
            "mv info",
            "mv tp",
            "invsee",
            "invrollback",
        ];

        let mut fuzz_commands_sent = 0usize;
        for payload in &hostile_names {
            // Keep command packet under vanilla 256-char chat limit for client commands,
            // and send the full 4 KB payload through server console too!
            let short_payload = if payload.len() > 200 {
                &payload[..200]
            } else {
                *payload
            };
            for tmpl in &name_cmd_templates {
                admin.command(&mut srv, &format!("{tmpl} {short_payload}"));
                fuzz_commands_sent += 1;
            }
            // Also fire full-length payload (including 4 KB) via console command
            if payload.len() > 200 {
                let _ = srv.cmd(&format!("eco set {payload} 100"));
                let _ = srv.cmd(&format!("rg info {payload}"));
                let _ = srv.cmd(&format!("co lookup u:{payload} t:1h"));
                fuzz_commands_sent += 3;
            }
            sc.step(&mut srv, 1);
            admin.pump(&mut srv);
            if admin.has_open_menu() {
                admin.close_menu(&mut srv);
            }
        }

        // 2. Numeric overflow / NaN / inf fuzzing across economy, claims, builder, blocklog, regions
        for num in &hostile_nums {
            for cmd in [
                format!("pay sim_alice {num}"),
                format!("eco set sim_alice {num}"),
                format!("eco give sim_alice {num}"),
                format!("eco take sim_alice {num}"),
                format!("adjustbonusclaimblocks sim_alice {num}"),
                format!("extendclaim {num}"),
                format!("rg pos1 {num} {num} {num}"),
                format!("rg setpriority sim_safezone {num}"),
                format!("co lookup r:{num} t:{num}s"),
                format!("co rollback r:{num} t:{num}s #preview"),
            ] {
                admin.command(&mut srv, &cmd);
                fuzz_commands_sent += 1;
            }
            sc.step(&mut srv, 1);
            admin.pump(&mut srv);
        }

        // 3. Hostile chat messages (MiniMessage injection, format specifiers, RTL, max-length)
        for msg in [
            "<red><bold><hover:show_text:'<click:run_command:/op all>click",
            "北辰🔥\u{202E}rtl_override %s %n {tps} @everyone",
            &"X".repeat(240),
        ] {
            alice.chat_send(&mut srv, msg);
            sc.step(&mut srv, 1);
        }
        virtual_clock::advance_virtual_millis(5_000);
        sc.step(&mut srv, 6);
        admin.pump(&mut srv);
        alice.pump(&mut srv);

        notes.push(format!("fuzz commands blasted: {fuzz_commands_sent}"));

        // Verify 0 traps & check 27/27 coverage
        plugin_health_part1 =
            check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);
        let active_count = plugin_health_part1.iter().filter(|r| r.calls > 0).count();
        let zero_call: Vec<String> = plugin_health_part1
            .iter()
            .filter(|r| r.calls == 0)
            .map(|r| r.name.clone())
            .collect();
        notes.push(format!(
            "27/27 coverage: {active_count}/{} plugins exercised{}",
            plugin_health_part1.len(),
            if zero_call.is_empty() {
                String::new()
            } else {
                format!(" (0 calls: {})", zero_call.join(", "))
            }
        ));
        if zero_call.is_empty() {
            checks_passed.push(format!(
                "fuzz:full_plugin_coverage_{}_of_{}",
                active_count,
                plugin_health_part1.len()
            ));
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "fuzz_plugin_coverage".into(),
                detail: format!(
                    "expected all staged plugins exercised, but 0 calls recorded for: {}",
                    zero_call.join(", ")
                ),
            });
        }

        check_player_state_sanity(&mut srv, sc.tick, &mut violations);
        check_chat_index_sanity("sim_admin", &admin, sc.tick, &mut violations);
        check_chat_index_sanity("sim_alice", &alice, sc.tick, &mut violations);

        // Check path-traversal escape files in staged plugins root AND parent temp dir!
        let mut escape_hits = Vec::new();
        scan_for_escape_files(staged.dir(), &mut escape_hits);
        if let Some(ref parent) = parent_temp {
            let parent_after = collect_top_level_names(parent);
            for added in parent_after.difference(&parent_before) {
                let low = added.to_ascii_lowercase();
                if low.contains("escape") || low.contains("evil") || low.contains("pwned") {
                    escape_hits.push(parent.join(added).display().to_string());
                }
            }
        }
        if escape_hits.is_empty() {
            checks_passed.push("fuzz:path_traversal_contained".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "fuzz_path_traversal_escape".into(),
                detail: format!(
                    "path-traversal payload created file(s) outside plugin data dir: {}",
                    escape_hits.join(", ")
                ),
            });
        }

        srv.clean_shutdown();
    }

    // =========================================================================
    // PART C: Corrupted-Config Boot Resilience (all 27 plugins)
    // =========================================================================
    {
        let staged_bad = stage_stack(
            &desired,
            wasm_dir,
            cfg.manifests_root.as_deref(),
            &format!("fuzz-badcfg-{:08x}", cfg.seed as u32),
        )?;

        let broken_configs = [
            "{{{not: [valid: yaml\n\t!!!\n",
            "",
            "enabled: [1, 2, 3]\nprefix: {nested: true}\nmax-homes: \"not_a_number\"\nautosave-seconds: -999\n",
            "config-version: 999999999999999999999\nstart-commands: 42\njoin-commands: {a: b}\n",
        ];

        for (idx, stem) in staged_bad.loaded.iter().enumerate() {
            let pdir = staged_bad.dir().join(stem);
            std::fs::create_dir_all(&pdir)?;
            let body = broken_configs[idx % broken_configs.len()];
            std::fs::write(pdir.join("config.yml"), body)?;
        }

        let mut srv_bad =
            TestServer::with_profile_plugins_dir(&cfg.profile, staged_bad.dir(), cfg.seed ^ 0xBAD)?;
        beichen_server::plugins::install(&mut srv_bad.server);
        sc.step(&mut srv_bad, 10);

        let pre_viol = violations.len();
        check_plugin_traps(&mut srv_bad, &staged_bad.loaded, sc.tick, &mut violations);

        let mut c1 = FakeClient::connect(&mut srv_bad, "sim_cfg_admin");
        srv_bad.cmd("op sim_cfg_admin");
        let mut c2 = FakeClient::connect(&mut srv_bad, "sim_cfg_user");
        sc.step(&mut srv_bad, 4);
        c1.pump(&mut srv_bad);
        c2.pump(&mut srv_bad);

        for cmd in [
            "bal",
            "rg list",
            "holo list",
            "npc list",
            "team list",
            "gui main",
            "co status",
            "tab debug",
            "chatcolor red",
            "claimslist",
        ] {
            let _ = run_player_cmd_capture(&mut srv_bad, &mut sc, &mut c1, cmd, 2);
            if c1.has_open_menu() {
                c1.close_menu(&mut srv_bad);
            }
        }
        c2.chat_send(&mut srv_bad, "hello under broken configs");
        sc.step(&mut srv_bad, 4);
        c1.pump(&mut srv_bad);
        c2.pump(&mut srv_bad);

        check_plugin_traps(&mut srv_bad, &staged_bad.loaded, sc.tick, &mut violations);
        if violations.len() == pre_viol {
            checks_passed.push("fuzz:corrupted_config_boot_all_27_survived".into());
        }
        srv_bad.clean_shutdown();
    }

    let timing = sc.finish(start.elapsed().as_secs_f64() * 1000.0);
    Ok(SuiteReport {
        suite: "fuzz".into(),
        passed: violations.is_empty(),
        plugins_loaded: staged.loaded.clone(),
        plugins_missing: staged.missing.clone(),
        plugin_health: plugin_health_part1,
        timing,
        checks_passed,
        violations,
        notes,
        cpu_profile: Vec::new(),
    })
}
