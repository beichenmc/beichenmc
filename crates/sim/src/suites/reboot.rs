//! Suite 1 (`reboot`): Save -> Clean Shutdown -> Reboot & Live Hot-Reload Survival.
//!
//! Catches:
//! - Entity duplication across `/plugin reload` and across full server reboot
//!   (e.g. chunk `.mca` restores hologram/NPC/grave entities AND plugin spawns fresh copies)
//! - State loss across reboot (regions, claims, homes, warps, economy, teams, holograms,
//!   NPCs, graves, chatcolor, blocklog)
//! - Crashes / traps when hot-reloading plugins while bots are online with open GUIs

use std::collections::BTreeMap;
use std::time::Instant;

use anyhow::{Context, Result};
use beichen_plugin_bridge::api::clock as virtual_clock;
use beichen_testkit::{FakeClient, TestServer, stage_world_copy};
use mc_data::math::BlockPos;

use crate::oracles::{
    Violation, check_chat_index_sanity, check_player_state_sanity, check_plugin_traps,
    check_sentinel_block, count_entities_by_kind,
};
use crate::stacks::{StackKind, stage_stack};
use crate::suites::{
    SIM_START_EPOCH_MS, SuiteClock, SuiteConfig, SuiteReport, VirtualClockGuard,
    run_player_cmd_capture,
};

const TRACKED_ENTITY_KINDS: &[&str] = &[
    "minecraft:text_display",
    "minecraft:item_display",
    "minecraft:block_display",
    "minecraft:armor_stand",
    "minecraft:marker",
    "minecraft:interaction",
    "minecraft:villager",
    "minecraft:mannequin",
];

fn compare_entity_duplication(
    phase: &str,
    before: &BTreeMap<String, usize>,
    after: &BTreeMap<String, usize>,
    tick: u32,
    violations: &mut Vec<Violation>,
    notes: &mut Vec<String>,
) {
    let mut diffs = Vec::new();
    for &kind in TRACKED_ENTITY_KINDS {
        let b = before.get(kind).copied().unwrap_or(0);
        let a = after.get(kind).copied().unwrap_or(0);
        if b > 0 || a > 0 {
            diffs.push(format!("{kind}:{b}->{a}"));
        }
        if a > b {
            violations.push(Violation {
                tick,
                oracle: format!("{phase}_entity_duplication"),
                detail: format!(
                    "{kind} count grew across {phase}: {b} -> {a} (duplicate plugin entity spawn?)"
                ),
            });
        }
    }
    if !diffs.is_empty() {
        notes.push(format!("{phase} entity census: {}", diffs.join(", ")));
    }
}

pub fn run_reboot_suite(cfg: &SuiteConfig) -> Result<SuiteReport> {
    let start = Instant::now();
    let _clock = VirtualClockGuard::start(SIM_START_EPOCH_MS);

    let wasm_dir = cfg
        .wasm_dir
        .as_deref()
        .context("reboot suite requires --wasm-dir (or auto-detected target dir)")?;
    let desired = StackKind::All.plugins();
    let staged = stage_stack(
        &desired,
        wasm_dir,
        cfg.manifests_root.as_deref(),
        &format!("reboot-{:08x}", cfg.seed as u32),
    )?;
    let world = stage_world_copy()?;

    let mut violations = Vec::new();
    let mut checks_passed = Vec::new();
    let mut notes = Vec::new();
    let mut sc = SuiteClock::new(512);

    // =========================================================================
    // PHASE 1: Boot Server #1 and create persistent state across all plugins
    // =========================================================================
    let pre_reboot_entities: BTreeMap<String, usize>;
    let grave_pos = BlockPos::new(32, 65, 32);
    let region_sentinel = BlockPos::new(10, 65, 10);
    let claim_sentinel = BlockPos::new(-24, 65, -24);
    let blocklog_pos = BlockPos::new(20, 65, 20);
    {
        let mut srv = TestServer::with_profile_over_world_plugins(
            &cfg.profile,
            world.path(),
            staged.dir(),
            cfg.seed,
        )?;
        beichen_server::plugins::install(&mut srv.server);
        sc.step(&mut srv, 5);
        check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);

        srv.setup_platform();
        srv.cmd("gamerule keep_inventory false");
        srv.cmd("gamerule spawn_mobs false");
        sc.step(&mut srv, 4);

        let mut admin = FakeClient::connect(&mut srv, "sim_admin");
        srv.cmd("op sim_admin");
        srv.tp("sim_admin", 2.5, 65.0, 2.5);
        admin.pump(&mut srv);

        let mut alice = FakeClient::connect(&mut srv, "sim_alice");
        srv.tp("sim_alice", 4.5, 65.0, 2.5);
        alice.pump(&mut srv);

        let mut bob = FakeClient::connect(&mut srv, "sim_bob");
        srv.tp("sim_bob", 6.5, 65.0, 2.5);
        bob.pump(&mut srv);
        sc.step(&mut srv, 4);

        // Give tools & items
        for who in ["sim_admin", "sim_alice", "sim_bob"] {
            srv.give(who, "diamond_pickaxe", 1);
            srv.give(who, "stone", 32);
            srv.give(who, "cooked_beef", 16);
        }
        sc.step(&mut srv, 2);

        // 1. Basics: spawn, warp, home, eco
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "setspawn", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "setwarp reboot_hub", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "eco set sim_alice 777", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "eco set sim_bob 333", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "sethome reboot_home", 2);

        // 2. Regions: protected zone around (8..14, 60..72, 8..14)
        srv.cmd("setblock 10 64 10 minecraft:stone");
        srv.cmd("setblock 10 65 10 minecraft:stone");
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg pos1 8 60 8", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg pos2 14 72 14", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg define reboot_zone", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg flag reboot_zone build deny", 2);
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg flag reboot_zone pvp deny", 2);

        // 3. Claims: grant alice bonus claim blocks so chunk claim succeeds cleanly
        let adj_reply = run_player_cmd_capture(
            &mut srv,
            &mut sc,
            &mut admin,
            "adjustbonusclaimblocks sim_alice 500",
            2,
        );
        notes.push(format!("claims bonus grant: {}", adj_reply.replace('\n', " | ")));
        srv.cmd("setblock -24 64 -24 minecraft:stone");
        srv.cmd("setblock -24 65 -24 minecraft:stone");
        srv.tp("sim_alice", -24.5, 65.0, -24.5);
        sc.step(&mut srv, 2);
        let claim_reply = run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "claim", 3);
        notes.push(format!("claims create: {}", claim_reply.replace('\n', " | ")));
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "trust sim_bob", 2);

        // 4. Teams
        let tc_reply =
            run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "team create RebootClan", 2);
        let ti_reply =
            run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "team invite sim_bob", 2);
        let tj_reply =
            run_player_cmd_capture(&mut srv, &mut sc, &mut bob, "team join RebootClan", 2);
        let tinfo_before =
            run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "team info", 2);
        notes.push(format!(
            "teams pre-reload: create='{}' invite='{}' join='{}' info='{}'",
            tc_reply.replace('\n', " | "),
            ti_reply.replace('\n', " | "),
            tj_reply.replace('\n', " | "),
            tinfo_before.replace('\n', " | "),
        ));

        // 5. Holograms
        srv.tp("sim_admin", 0.5, 66.0, -10.5);
        sc.step(&mut srv, 2);
        let _ = run_player_cmd_capture(
            &mut srv,
            &mut sc,
            &mut admin,
            "holo create reboot_holo Welcome Back",
            3,
        );
        let _ = run_player_cmd_capture(
            &mut srv,
            &mut sc,
            &mut admin,
            "holo addline reboot_holo Line Two",
            3,
        );

        // 6. NPCs
        srv.tp("sim_admin", -5.5, 65.0, -10.5);
        sc.step(&mut srv, 2);
        let _ = run_player_cmd_capture(
            &mut srv,
            &mut sc,
            &mut admin,
            "npc create reboot_npc villager",
            3,
        );
        let _ = run_player_cmd_capture(
            &mut srv,
            &mut sc,
            &mut admin,
            "npc action add reboot_npc [message] <green>Hello after reboot!",
            2,
        );

        // 7. Graves (bob dies with items at (32, 65, 32))
        srv.cmd("setblock 32 64 32 minecraft:stone");
        srv.cmd("setblock 32 65 32 minecraft:air");
        srv.tp("sim_bob", grave_pos.x as f64 + 0.5, 65.0, grave_pos.z as f64 + 0.5);
        sc.step(&mut srv, 2);
        srv.cmd("kill sim_bob");
        sc.step(&mut srv, 5);
        bob.pump(&mut srv);
        bob.respawn(&mut srv);
        sc.step(&mut srv, 4);
        bob.pump(&mut srv);

        // 8. Chatcolor + BlockLog real player block break
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "chatcolor blue", 2);
        srv.cmd("setblock 20 64 20 minecraft:stone");
        srv.cmd("setblock 20 65 20 minecraft:oak_planks");
        srv.tp("sim_alice", 20.5, 65.0, 22.5);
        sc.step(&mut srv, 3);
        alice.pump(&mut srv);
        alice.dig_ticks(&mut srv, blocklog_pos, 1, 25);
        alice.pump(&mut srv);
        sc.step(&mut srv, 6);

        // Advance virtual clock + ticks to trigger debounced autosaves / WAL flushes
        virtual_clock::advance_virtual_millis(5_000);
        sc.step(&mut srv, 10);

        // =====================================================================
        // PHASE 2: Live `/plugin reload` torture while bots are online + GUI open
        // =====================================================================
        let pre_reload_entities = count_entities_by_kind(&srv);

        // Open a live GUI on alice and keep it open across `/plugin reload menus`!
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "gui main", 3);
        let gui_was_open = alice.has_open_menu();
        notes.push(format!("hot-reload pre-state: alice gui_open={gui_was_open}"));

        for target in ["menus", "holograms", "npcs", "regions", "graves", "basics", "claims", "teams"] {
            let reload_out = srv.cmd(&format!("plugin reload {target}"));
            if reload_out.to_ascii_lowercase().contains("failed")
                || reload_out.to_ascii_lowercase().contains("error")
            {
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "hot_reload_command".into(),
                    detail: format!("`/plugin reload {target}` returned error: {reload_out}"),
                });
            }
            sc.step(&mut srv, 3);
        }

        // Alice tries clicking / closing after `menus` reloaded underneath her open GUI
        alice.pump(&mut srv);
        if alice.has_open_menu() {
            alice.click_open(&mut srv, 11);
            alice.pump(&mut srv);
            if alice.has_open_menu() {
                alice.close_menu(&mut srv);
            }
        }
        sc.step(&mut srv, 5);
        admin.pump(&mut srv);
        alice.pump(&mut srv);
        bob.pump(&mut srv);

        let post_reload_entities = count_entities_by_kind(&srv);
        compare_entity_duplication(
            "hotreload",
            &pre_reload_entities,
            &post_reload_entities,
            sc.tick,
            &mut violations,
            &mut notes,
        );
        check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);
        check_player_state_sanity(&mut srv, sc.tick, &mut violations);

        // Capture final pre-reboot entity counts before clean shutdown
        pre_reboot_entities = count_entities_by_kind(&srv);

        // Clean disconnect & production clean shutdown (`on_disable` + save + fswriter drain)
        admin.quit(&mut srv);
        alice.quit(&mut srv);
        bob.quit(&mut srv);
        sc.step(&mut srv, 4);
        srv.clean_shutdown();
    }

    // =========================================================================
    // PHASE 3: Boot Server #2 over the EXACT SAME world + plugins dir
    // =========================================================================
    let mut srv2 = TestServer::with_profile_over_world_plugins(
        &cfg.profile,
        world.path(),
        staged.dir(),
        cfg.seed ^ 0xBEEF,
    )?;
    beichen_server::plugins::install(&mut srv2.server);
    sc.step(&mut srv2, 10);

    // Ensure chunks holding hologram, NPC, region, claim, and grave are loaded before counting
    srv2.ensure_chunks(BlockPos::new(0, 65, 0), 3);
    srv2.ensure_chunks(grave_pos, 1);
    srv2.ensure_chunks(claim_sentinel, 1);
    sc.step(&mut srv2, 8);

    check_plugin_traps(&mut srv2, &staged.loaded, sc.tick, &mut violations);

    // Reconnect bots + a fresh non-trusted griefer
    let mut admin = FakeClient::connect(&mut srv2, "sim_admin");
    srv2.cmd("op sim_admin");
    srv2.tp("sim_admin", 2.5, 65.0, 2.5);
    admin.pump(&mut srv2);

    let mut alice = FakeClient::connect(&mut srv2, "sim_alice");
    srv2.tp("sim_alice", 4.5, 65.0, 2.5);
    alice.pump(&mut srv2);

    let mut bob = FakeClient::connect(&mut srv2, "sim_bob");
    srv2.tp("sim_bob", 6.5, 65.0, 2.5);
    bob.pump(&mut srv2);

    let mut griefer = FakeClient::connect(&mut srv2, "sim_griefer");
    srv2.give("sim_griefer", "diamond_pickaxe", 1);
    srv2.tp("sim_griefer", 10.5, 65.0, 12.5);
    griefer.pump(&mut srv2);
    sc.step(&mut srv2, 6);

    // Oracle 1: Entity Duplication across full reboot
    let post_reboot_entities = count_entities_by_kind(&srv2);
    compare_entity_duplication(
        "reboot",
        &pre_reboot_entities,
        &post_reboot_entities,
        sc.tick,
        &mut violations,
        &mut notes,
    );

    // Oracle 2: Regions persistence (`reboot_zone` still exists & still blocks non-op dig)
    let rg_info = run_player_cmd_capture(&mut srv2, &mut sc, &mut admin, "rg info reboot_zone", 3);
    if rg_info.to_ascii_lowercase().contains("reboot_zone") {
        checks_passed.push("reboot:regions_metadata_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_regions_persistence".into(),
            detail: format!("`rg info reboot_zone` lost after reboot: {rg_info}"),
        });
    }
    griefer.pump(&mut srv2);
    griefer.dig_ticks(&mut srv2, region_sentinel, 1, 25);
    griefer.pump(&mut srv2);
    sc.step(&mut srv2, 2);
    check_sentinel_block(
        &srv2,
        region_sentinel,
        "minecraft:stone",
        "reboot_regions_build_deny",
        sc.tick,
        &mut violations,
    );

    // Oracle 3: Claims persistence (claim still listed AND still blocks non-trusted griefer)
    let claims_list = run_player_cmd_capture(&mut srv2, &mut sc, &mut alice, "claimslist", 3);
    if claims_list.contains('#') || claims_list.contains("256") {
        checks_passed.push("reboot:claims_list_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_claims_persistence".into(),
            detail: format!("`claimslist` lost alice's claim after reboot: {claims_list}"),
        });
    }
    srv2.tp("sim_griefer", -24.5, 65.0, -22.5);
    sc.step(&mut srv2, 3);
    griefer.pump(&mut srv2);
    griefer.dig_ticks(&mut srv2, claim_sentinel, 1, 25);
    griefer.pump(&mut srv2);
    sc.step(&mut srv2, 2);
    check_sentinel_block(
        &srv2,
        claim_sentinel,
        "minecraft:stone",
        "reboot_claims_protection",
        sc.tick,
        &mut violations,
    );

    // Oracle 4: Basics persistence (homes, warps, economy)
    let homes_out = run_player_cmd_capture(&mut srv2, &mut sc, &mut alice, "homes", 3);
    if homes_out.to_ascii_lowercase().contains("reboot_home") {
        checks_passed.push("reboot:basics_homes_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_basics_homes".into(),
            detail: format!("home 'reboot_home' lost after reboot: {homes_out}"),
        });
    }
    let warps_out = run_player_cmd_capture(&mut srv2, &mut sc, &mut alice, "warps", 3);
    if warps_out.to_ascii_lowercase().contains("reboot_hub") {
        checks_passed.push("reboot:basics_warps_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_basics_warps".into(),
            detail: format!("warp 'reboot_hub' lost after reboot: {warps_out}"),
        });
    }
    let bal_out = run_player_cmd_capture(&mut srv2, &mut sc, &mut alice, "bal", 3);
    if bal_out.contains("777") {
        checks_passed.push("reboot:basics_economy_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_basics_economy".into(),
            detail: format!("alice balance 777 lost after reboot: {bal_out}"),
        });
    }

    // Oracle 5: Teams persistence
    let team_out = run_player_cmd_capture(&mut srv2, &mut sc, &mut alice, "team info", 3);
    if team_out.contains("RebootClan") {
        checks_passed.push("reboot:teams_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_teams_persistence".into(),
            detail: format!("team 'RebootClan' lost after reboot: {team_out}"),
        });
    }

    // Oracle 6: Holograms persistence
    let holo_out = run_player_cmd_capture(&mut srv2, &mut sc, &mut admin, "holo list", 3);
    if holo_out.to_ascii_lowercase().contains("reboot_holo") {
        checks_passed.push("reboot:holograms_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_holograms_persistence".into(),
            detail: format!("hologram 'reboot_holo' lost after reboot: {holo_out}"),
        });
    }

    // Oracle 7: NPCs persistence
    let npc_out = run_player_cmd_capture(&mut srv2, &mut sc, &mut admin, "npc list", 3);
    if npc_out.to_ascii_lowercase().contains("reboot_npc") {
        checks_passed.push("reboot:npcs_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_npcs_persistence".into(),
            detail: format!("NPC 'reboot_npc' lost after reboot: {npc_out}"),
        });
    }

    // Oracle 8: Graves persistence
    let graves_out = run_player_cmd_capture(&mut srv2, &mut sc, &mut bob, "graves", 3);
    let grave_gui = bob.has_open_menu();
    if grave_gui {
        bob.close_menu(&mut srv2);
    }
    if grave_gui || graves_out.contains("32") || graves_out.to_ascii_lowercase().contains("grave") {
        checks_passed.push("reboot:graves_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_graves_persistence".into(),
            detail: format!(
                "bob's pre-reboot grave disappeared (gui_open={grave_gui}, reply={graves_out})"
            ),
        });
    }

    // Oracle 9: BlockLog persistence
    let co_out = srv2.cmd("co lookup u:sim_alice a:block r:#global");
    if co_out.to_ascii_lowercase().contains("oak_planks")
        || co_out.to_ascii_lowercase().contains("sim_alice")
    {
        checks_passed.push("reboot:blocklog_persisted".into());
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "reboot_blocklog_persistence".into(),
            detail: format!("BlockLog lost sim_alice's pre-reboot block edit: {co_out}"),
        });
    }

    // Final health & chat sanity
    let plugin_health = check_plugin_traps(&mut srv2, &staged.loaded, sc.tick, &mut violations);
    check_player_state_sanity(&mut srv2, sc.tick, &mut violations);
    for (name, c) in [
        ("sim_admin", &admin),
        ("sim_alice", &alice),
        ("sim_bob", &bob),
        ("sim_griefer", &griefer),
    ] {
        check_chat_index_sanity(name, c, sc.tick, &mut violations);
    }

    let timing = sc.finish(start.elapsed().as_secs_f64() * 1000.0);
    Ok(SuiteReport {
        suite: "reboot".into(),
        passed: violations.is_empty(),
        plugins_loaded: staged.loaded.clone(),
        plugins_missing: staged.missing.clone(),
        plugin_health,
        timing,
        checks_passed,
        violations,
        notes,
        cpu_profile: Vec::new(),
    })
}
