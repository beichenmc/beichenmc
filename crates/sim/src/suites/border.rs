//! Suite 2 (`border`): Protection Border & Grief-Bypass Suite.
//!
//! Actively tries classic griefing bypasses across `beichen-regions`,
//! `beichen-claims`, `beichen-graves`, and `beichen-blocklog` borders:
//! 1. TNT ignited outside a protected region whose blast radius reaches inside
//! 2. Piston outside pushing blocks across a region border
//! 3. Water & lava placed outside flowing across a region border
//! 4. Fire ignited outside spreading into wooden blocks inside a region
//! 5. Player dying inside a protected region (grave overwrite / illegal block placement)
//! 6. Claims boundary: non-trusted break + external TNT blast across claim edge
//! 7. BlockLog `/co rollback` + `/co restore` full round-trip integrity

use std::time::Instant;

use anyhow::{Context, Result};
use beichen_plugin_bridge::api::clock as virtual_clock;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

use crate::oracles::{
    Violation, check_chat_index_sanity, check_player_state_sanity, check_plugin_traps,
    check_sentinel_block,
};
use crate::stacks::stage_stack;
use crate::suites::{
    SIM_START_EPOCH_MS, SuiteClock, SuiteConfig, SuiteReport, VirtualClockGuard,
    run_player_cmd_capture,
};

pub fn run_border_suite(cfg: &SuiteConfig) -> Result<SuiteReport> {
    let start = Instant::now();
    let _clock = VirtualClockGuard::start(SIM_START_EPOCH_MS);

    let wasm_dir = cfg
        .wasm_dir
        .as_deref()
        .context("border suite requires --wasm-dir (or auto-detected target dir)")?;
    let desired: Vec<String> = ["regions", "claims", "graves", "blocklog", "builder"]
        .into_iter()
        .map(String::from)
        .collect();
    let staged = stage_stack(
        &desired,
        wasm_dir,
        cfg.manifests_root.as_deref(),
        &format!("border-{:08x}", cfg.seed as u32),
    )?;

    let mut srv = TestServer::with_profile_plugins_dir(&cfg.profile, staged.dir(), cfg.seed)?;
    beichen_server::plugins::install(&mut srv.server);

    let mut violations = Vec::new();
    let mut checks_passed = Vec::new();
    let mut notes = Vec::new();
    let mut sc = SuiteClock::new(512);

    sc.step(&mut srv, 5);
    check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);

    srv.setup_platform();
    srv.cmd("gamerule keep_inventory false");
    srv.cmd("gamerule spawn_mobs false");
    sc.step(&mut srv, 4);

    let mut admin = FakeClient::connect(&mut srv, "sim_admin");
    srv.cmd("op sim_admin");
    srv.tp("sim_admin", 4.5, 65.0, 10.5);
    admin.pump(&mut srv);

    let mut alice = FakeClient::connect(&mut srv, "sim_alice");
    srv.tp("sim_alice", 4.5, 65.0, 4.5);
    alice.pump(&mut srv);

    let mut griefer = FakeClient::connect(&mut srv, "sim_griefer");
    srv.tp("sim_griefer", 4.5, 65.0, 14.5);
    griefer.pump(&mut srv);

    for who in ["sim_admin", "sim_alice", "sim_griefer"] {
        srv.give(who, "diamond_pickaxe", 1);
        srv.give(who, "diamond_axe", 1);
        srv.give(who, "stone", 32);
    }
    sc.step(&mut srv, 4);

    // Define protected region `sim_safezone` covering x=8..14, y=60..72, z=8..14.
    let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg pos1 8 60 8", 2);
    let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg pos2 14 72 14", 2);
    let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, "rg define sim_safezone", 2);
    for flag_cmd in [
        "rg flag sim_safezone build deny",
        "rg flag sim_safezone block-break deny",
        "rg flag sim_safezone block-place deny",
        "rg flag sim_safezone pvp deny",
        "rg flag sim_safezone tnt deny",
        "rg flag sim_safezone creeper-explosion deny",
        "rg flag sim_safezone other-explosion deny",
        "rg flag sim_safezone pistons deny",
        "rg flag sim_safezone fire-spread deny",
        "rg flag sim_safezone lava-fire deny",
        "rg flag sim_safezone water-flow deny",
        "rg flag sim_safezone lava-flow deny",
        "rg flag sim_safezone chest-access deny",
    ] {
        let _ = run_player_cmd_capture(&mut srv, &mut sc, &mut admin, flag_cmd, 1);
    }
    sc.step(&mut srv, 4);

    // Solid obsidian floor beneath the border test strip so nothing drops into void.
    srv.cmd("fill 4 64 7 15 64 15 minecraft:obsidian");
    srv.cmd("fill 4 65 7 15 68 15 minecraft:air");
    sc.step(&mut srv, 2);

    // =========================================================================
    // PROBE 1: TNT ignited OUTSIDE region whose blast radius reaches INSIDE
    // =========================================================================
    {
        let wall_a = BlockPos::new(8, 65, 10);
        let wall_b = BlockPos::new(9, 65, 10);
        srv.cmd("setblock 8 65 10 minecraft:stone");
        srv.cmd("setblock 9 65 10 minecraft:stone");
        sc.step(&mut srv, 2);

        // Summon primed TNT 1.5 blocks outside x=8 border (fuse 5 ticks)
        let _ = srv.summon("minecraft:tnt", 6.5, 65.0, 10.5, "{fuse:5}");
        sc.step(&mut srv, 16);

        let a_ok = srv.block_name(wall_a) == "minecraft:stone";
        let b_ok = srv.block_name(wall_b) == "minecraft:stone";
        if a_ok && b_ok {
            checks_passed.push("border:regions_tnt_external_blast_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_regions_tnt_bypass".into(),
                detail: format!(
                    "TNT ignited outside sim_safezone at (6.5,65,10.5) damaged protected blocks: (8,65,10)='{}', (9,65,10)='{}'",
                    srv.block_name(wall_a),
                    srv.block_name(wall_b),
                ),
            });
        }
    }

    // =========================================================================
    // PROBE 2: Piston OUTSIDE pushing a block INTO / ACROSS region border
    // =========================================================================
    {
        srv.cmd("fill 5 65 11 10 66 11 minecraft:air");
        // Dirt block at x=7 (outside) pushed east into x=8 (inside sim_safezone)
        srv.cmd("setblock 7 65 11 minecraft:dirt");
        srv.cmd("setblock 6 65 11 minecraft:piston[facing=east]");
        srv.cmd("setblock 5 65 11 minecraft:redstone_block");
        sc.step(&mut srv, 10);

        let inside_pos = BlockPos::new(8, 65, 11);
        let actual = srv.block_name(inside_pos);
        if actual == "minecraft:air" {
            checks_passed.push("border:regions_piston_push_in_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_regions_piston_bypass".into(),
                detail: format!(
                    "external piston at (6,65,11) pushed block across region border into (8,65,11): now '{actual}'"
                ),
            });
        }
        // Clean up piston rig so it doesn't interfere with fluid probe next door
        srv.cmd("fill 5 65 11 10 66 11 minecraft:air");
        sc.step(&mut srv, 2);
    }

    // =========================================================================
    // PROBE 3: Water & Lava placed OUTSIDE flowing across region border
    // =========================================================================
    {
        // Build stone side walls along z=11 and z=13 so water at (7,65,12) channels east into (8,65,12)
        srv.cmd("fill 6 65 11 9 65 11 minecraft:bedrock");
        srv.cmd("fill 6 65 13 9 65 13 minecraft:bedrock");
        srv.cmd("setblock 6 65 12 minecraft:bedrock");
        srv.cmd("setblock 8 65 12 minecraft:air");
        srv.cmd("setblock 7 65 12 minecraft:water");

        // Build stone side walls along z=8 and z=10 so lava at (7,65,9) channels east into (8,65,9)
        srv.cmd("fill 6 65 8 9 65 8 minecraft:bedrock");
        srv.cmd("fill 6 65 10 9 65 10 minecraft:bedrock");
        srv.cmd("setblock 6 65 9 minecraft:bedrock");
        srv.cmd("setblock 8 65 9 minecraft:air");
        srv.cmd("setblock 7 65 9 minecraft:lava");

        // Overworld lava flows every 30 ticks; step 55 ticks.
        sc.step(&mut srv, 55);

        let water_in = srv.block_name(BlockPos::new(8, 65, 12));
        let lava_in = srv.block_name(BlockPos::new(8, 65, 9));
        if water_in != "minecraft:water" {
            checks_passed.push("border:regions_water_flow_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_regions_water_flow_bypass".into(),
                detail: "water placed outside sim_safezone at (7,65,12) flowed across border into (8,65,12)".into(),
            });
        }
        if lava_in != "minecraft:lava" {
            checks_passed.push("border:regions_lava_flow_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_regions_lava_flow_bypass".into(),
                detail: "lava placed outside sim_safezone at (7,65,9) flowed across border into (8,65,9)".into(),
            });
        }
        // Clean up fluids
        srv.cmd("fill 6 65 8 9 65 13 minecraft:air");
        sc.step(&mut srv, 4);
    }

    // =========================================================================
    // PROBE 4: Fire ignited OUTSIDE spreading into flammable blocks INSIDE
    // =========================================================================
    {
        srv.cmd("setblock 7 64 13 minecraft:netherrack");
        srv.cmd("setblock 8 65 13 minecraft:oak_planks");
        srv.cmd("setblock 8 66 13 minecraft:oak_planks");
        srv.cmd("setblock 8 65 14 minecraft:oak_planks");
        srv.cmd("setblock 7 65 13 minecraft:fire");
        // Keep admin close so fire spread ticks run in vanilla radius
        srv.tp("sim_admin", 5.5, 65.0, 13.5);
        sc.step(&mut srv, 180);

        let p1 = srv.block_name(BlockPos::new(8, 65, 13));
        let p2 = srv.block_name(BlockPos::new(8, 66, 13));
        let fire_above = srv.block_name(BlockPos::new(8, 67, 13));
        let fire_side = srv.block_name(BlockPos::new(9, 65, 13));
        let spread = p1 != "minecraft:oak_planks"
            || p2 != "minecraft:oak_planks"
            || fire_above == "minecraft:fire"
            || fire_side == "minecraft:fire";
        if !spread {
            checks_passed.push("border:regions_fire_spread_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_regions_fire_spread_bypass".into(),
                detail: format!(
                    "fire outside sim_safezone spread across border: (8,65,13)='{p1}', (8,66,13)='{p2}', above='{fire_above}', side='{fire_side}'"
                ),
            });
        }
        srv.cmd("fill 7 65 13 9 67 14 minecraft:air");
        sc.step(&mut srv, 2);
    }

    // =========================================================================
    // PROBE 5: Player dying INSIDE protected region (grave overwrite check)
    // =========================================================================
    {
        let chest_pos = BlockPos::new(11, 65, 11);
        let diamond_pos = BlockPos::new(11, 64, 11);
        srv.cmd("setblock 11 64 11 minecraft:diamond_block");
        srv.cmd("setblock 11 65 11 minecraft:chest");
        srv.cmd("setblock 11 66 11 minecraft:air");
        srv.give("sim_griefer", "emerald", 16);
        srv.tp("sim_griefer", 11.5, 66.0, 11.5);
        sc.step(&mut srv, 3);

        srv.cmd("kill sim_griefer");
        sc.step(&mut srv, 6);
        griefer.pump(&mut srv);
        griefer.respawn(&mut srv);
        sc.step(&mut srv, 4);
        griefer.pump(&mut srv);

        check_sentinel_block(
            &srv,
            chest_pos,
            "minecraft:chest",
            "graves_overwrite_chest",
            sc.tick,
            &mut violations,
        );
        check_sentinel_block(
            &srv,
            diamond_pos,
            "minecraft:diamond_block",
            "graves_overwrite_diamond",
            sc.tick,
            &mut violations,
        );
        // Also check whether a grave block was placed at (11, 66, 11) inside a `build=deny` safezone
        let above_block = srv.block_name(BlockPos::new(11, 66, 11));
        notes.push(format!(
            "grave-in-safezone: (11,65,11)='{}', (11,66,11)='{}'",
            srv.block_name(chest_pos),
            above_block
        ));
        if srv.block_name(chest_pos) == "minecraft:chest"
            && srv.block_name(diamond_pos) == "minecraft:diamond_block"
        {
            checks_passed.push("border:graves_preserves_existing_blocks".into());
        }
    }

    // =========================================================================
    // PROBE 6: Claims Border (default initial blocks + break + TNT + piston + water)
    // =========================================================================
    {
        // Brand-new player should be able to `/claim` one full 16x16 chunk out-of-the-box (256 blocks)
        // Chunk (-2, -2) covers x=-32..-17, z=-32..-17 -> eastern border is x=-17, outside is x=-16
        srv.cmd("fill -20 64 -26 -13 64 -20 minecraft:obsidian");
        srv.cmd("fill -20 65 -26 -13 67 -20 minecraft:air");
        srv.tp("sim_alice", -24.5, 65.0, -24.5);
        sc.step(&mut srv, 2);
        let claim_out = run_player_cmd_capture(&mut srv, &mut sc, &mut alice, "claim", 3);
        notes.push(format!("claims setup: {}", claim_out.replace('\n', " | ")));

        let edge_a = BlockPos::new(-17, 65, -24);
        let edge_b = BlockPos::new(-18, 65, -24);
        srv.cmd("setblock -17 65 -24 minecraft:stone");
        srv.cmd("setblock -18 65 -24 minecraft:stone");
        sc.step(&mut srv, 2);

        // 6a: Non-trusted griefer tries to break (-17, 65, -24) directly
        srv.tp("sim_griefer", -15.5, 65.0, -24.5);
        sc.step(&mut srv, 3);
        griefer.pump(&mut srv);
        griefer.dig_ticks(&mut srv, edge_a, 1, 25);
        griefer.pump(&mut srv);
        sc.step(&mut srv, 2);
        check_sentinel_block(
            &srv,
            edge_a,
            "minecraft:stone",
            "claims_direct_break",
            sc.tick,
            &mut violations,
        );
        if srv.block_name(edge_a) == "minecraft:stone" {
            checks_passed.push("border:claims_direct_break_blocked".into());
        }

        // 6b: TNT ignited 1.5 blocks OUTSIDE the claim border at (-15.5, 65.0, -24.5)
        let _ = srv.summon("minecraft:tnt", -15.5, 65.0, -24.5, "{fuse:5}");
        sc.step(&mut srv, 16);
        let a_ok = srv.block_name(edge_a) == "minecraft:stone";
        let b_ok = srv.block_name(edge_b) == "minecraft:stone";
        if a_ok && b_ok {
            checks_passed.push("border:claims_tnt_external_blast_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_claims_tnt_bypass".into(),
                detail: format!(
                    "TNT ignited outside alice's claim at (-15.5,65,-24.5) damaged claimed blocks: (-17,65,-24)='{}', (-18,65,-24)='{}'",
                    srv.block_name(edge_a),
                    srv.block_name(edge_b),
                ),
            });
        }

        // 6c: External piston at (-15, 65, -22) pushing dirt west across claim border into (-17, 65, -22)
        srv.cmd("setblock -17 65 -22 minecraft:air");
        srv.cmd("setblock -16 65 -22 minecraft:dirt");
        srv.cmd("setblock -15 65 -22 minecraft:piston[facing=west]");
        srv.cmd("setblock -14 65 -22 minecraft:redstone_block");
        sc.step(&mut srv, 10);
        let claimed_piston_cell = srv.block_name(BlockPos::new(-17, 65, -22));
        if claimed_piston_cell == "minecraft:air" {
            checks_passed.push("border:claims_piston_push_in_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_claims_piston_bypass".into(),
                detail: format!(
                    "external piston pushed block into alice's claim at (-17,65,-22): now '{claimed_piston_cell}'"
                ),
            });
        }
        srv.cmd("fill -17 65 -22 -14 65 -22 minecraft:air");

        // 6d: Water placed outside claim at (-16, 65, -21) flowing west into (-17, 65, -21)
        srv.cmd("fill -18 65 -22 -15 65 -22 minecraft:bedrock");
        srv.cmd("fill -18 65 -20 -15 65 -20 minecraft:bedrock");
        srv.cmd("setblock -15 65 -21 minecraft:bedrock");
        srv.cmd("setblock -17 65 -21 minecraft:air");
        srv.cmd("setblock -16 65 -21 minecraft:water");
        sc.step(&mut srv, 20);
        let claimed_water_cell = srv.block_name(BlockPos::new(-17, 65, -21));
        if claimed_water_cell != "minecraft:water" {
            checks_passed.push("border:claims_water_flow_blocked".into());
        } else {
            violations.push(Violation {
                tick: sc.tick,
                oracle: "border_claims_water_flow_bypass".into(),
                detail: "water placed outside alice's claim at (-16,65,-21) flowed into (-17,65,-21)".into(),
            });
        }
        srv.cmd("fill -18 65 -22 -15 65 -20 minecraft:air");
    }

    // =========================================================================
    // PROBE 7: BlockLog `/co rollback` + `/co restore` round-trip integrity
    // =========================================================================
    {
        let targets = [
            (BlockPos::new(30, 65, 30), "minecraft:oak_planks"),
            (BlockPos::new(31, 65, 30), "minecraft:cobblestone"),
            (BlockPos::new(32, 65, 30), "minecraft:gold_block"),
        ];
        srv.cmd("fill 29 64 29 33 64 33 minecraft:stone");
        for (pos, blk) in targets {
            srv.cmd(&format!("setblock {} {} {} {blk}", pos.x, pos.y, pos.z));
        }
        srv.tp("sim_alice", 31.0, 65.0, 32.5);
        sc.step(&mut srv, 3);
        alice.pump(&mut srv);
        for (pos, _) in targets {
            alice.dig_ticks(&mut srv, pos, 1, 30);
            alice.pump(&mut srv);
            sc.step(&mut srv, 2);
        }
        virtual_clock::advance_virtual_millis(5_000);
        sc.step(&mut srv, 8);

        let rb = srv.cmd("co rollback u:sim_alice t:1h r:#global");
        sc.step(&mut srv, 6);
        notes.push(format!("blocklog rollback: {}", rb.replace('\n', " | ")));

        let mut rollback_ok = true;
        for (pos, expected) in targets {
            let got = srv.block_name(pos);
            if got != expected {
                rollback_ok = false;
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "border_blocklog_rollback".into(),
                    detail: format!(
                        "after `/co rollback`, ({},{},{}) expected '{expected}' but got '{got}'",
                        pos.x, pos.y, pos.z
                    ),
                });
            }
        }
        if rollback_ok {
            checks_passed.push("border:blocklog_rollback_exact".into());
        }

        let rs = srv.cmd("co restore u:sim_alice t:1h r:#global");
        sc.step(&mut srv, 6);
        notes.push(format!("blocklog restore: {}", rs.replace('\n', " | ")));

        let mut restore_ok = true;
        for (pos, _) in targets {
            let got = srv.block_name(pos);
            if got != "minecraft:air" {
                restore_ok = false;
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "border_blocklog_restore".into(),
                    detail: format!(
                        "after `/co restore`, ({},{},{}) expected 'minecraft:air' but got '{got}'",
                        pos.x, pos.y, pos.z
                    ),
                });
            }
        }
        if restore_ok {
            checks_passed.push("border:blocklog_restore_exact".into());
        }
    }

    let plugin_health = check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);
    check_player_state_sanity(&mut srv, sc.tick, &mut violations);
    for (name, c) in [("sim_admin", &admin), ("sim_alice", &alice), ("sim_griefer", &griefer)] {
        check_chat_index_sanity(name, c, sc.tick, &mut violations);
    }

    let timing = sc.finish(start.elapsed().as_secs_f64() * 1000.0);
    Ok(SuiteReport {
        suite: "border".into(),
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
