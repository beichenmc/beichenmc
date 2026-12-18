//! Targeted regressions for post-v0.4.13 world, block-break, status-effect,
//! and crop-support bugs.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use beichen_server::gameplay::health;
use beichen_player::GAMEMODE_SURVIVAL;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::chunkio::IoResp;
use beichen_world::fluid;
use beichen_world::state::World;
use beichen_world::ticks::WorldTicks;
use beichen_world::update::flags;
use beichen_world::blocks;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::effects::{MobEffect, MobEffectInstance};
use mc_world::chunk::{Chunk, HeightRange};
use rustc_hash::FxHashSet;

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("beichen-w4-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp world dir");
    dir
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn farmland(moisture: u32) -> BlockState {
    named("minecraft:farmland")
        .with_property("moisture", &moisture.to_string())
        .expect("farmland moisture")
}

/// Bug 1: Placing a 2-stack (128-block) Nether bridge across 8 chunks, leaving
/// the Nether (0 viewers, ticking past unload grace so chunks save & evict),
/// and re-entering multiple times must persist every block — and any stale
/// in-flight `IoResp::Framed` carrying a prior residency's `cache_generation`
/// (including `0`) must be rejected instead of poisoning `framed_cache`.
#[test]
fn nether_bridge_persists_across_repeated_dimension_evictions_and_rejects_stale_frames() {
    let dir = unique_temp_dir("nether-bridge");
    let nether_range = HeightRange { min_y: 0, height: 256 };
    let mut world = World::open_at(
        dir.clone(),
        false,
        None,
        2,
        nether_range,
        false,
    )
    .expect("open nether world");
    let ticks = WorldTicks::new();
    let netherrack = named("minecraft:netherrack");
    let bridge_y = 64;
    let bridge_chunks: Vec<ChunkPos> = (0..8).map(|cx| ChunkPos::new(cx, 0)).collect();

    // Load #1: install 8 chunks and place a 128-block (2-stack) bridge.
    for &cp in &bridge_chunks {
        let mut ch = Chunk::new(cp, nether_range);
        ch.set_dirty(true);
        world.insert_offline_chunk(ch);
    }
    let gen_load1 = world
        .chunk(ChunkPos::new(0, 0))
        .expect("chunk loaded")
        .chunk
        .cache_generation();
    assert_ne!(gen_load1, 0, "installed chunks must receive a non-zero instance epoch");

    for x in 0..128 {
        let pos = BlockPos::new(x, bridge_y, 0);
        assert!(world.set_block(pos, netherrack), "place bridge block at {pos:?}");
    }
    let gen_after_edits = world
        .chunk(ChunkPos::new(0, 0))
        .expect("chunk loaded")
        .chunk
        .cache_generation();
    assert_ne!(gen_after_edits, gen_load1);

    let empty_viewed: FxHashSet<ChunkPos> = FxHashSet::default();
    let mut seen_saved: HashSet<ChunkPos> = HashSet::new();

    for cycle in 1..=3 {
        // Leave Nether (0 players in dimension): age past the 200-tick unload grace.
        let mut unloaded_total = 0usize;
        for _ in 0..220 {
            let unloaded = world.tick_with_unload_limits(&empty_viewed, &ticks, 256, 256, 200);
            unloaded_total += unloaded.len();
            if world.chunk(ChunkPos::new(0, 0)).is_none()
                && bridge_chunks.iter().all(|cp| world.chunk(*cp).is_none())
            {
                break;
            }
        }
        assert!(
            unloaded_total >= bridge_chunks.len(),
            "cycle {cycle}: expected all {} Nether chunks to evict, got {unloaded_total}",
            bridge_chunks.len()
        );

        // Immediately request reload (even before waiting for flush, exercising pending SaveOwned
        // lookup on cycle 1; subsequent cycles also hit on-disk Anvil).
        if cycle >= 2 {
            let kept = world.io.flush_and_wait();
            for resp in kept {
                if let IoResp::Saved { pos, error } = &resp {
                    assert!(error.is_none(), "save error on {pos:?}: {error:?}");
                    seen_saved.insert(*pos);
                }
                world.on_io_resp(resp);
            }
        }
        for &cp in &bridge_chunks {
            world.request_load(cp);
        }

        let mut loaded = 0usize;
        for _ in 0..200 {
            for resp in world.drain_io(64) {
                if let IoResp::Saved { pos, error } = &resp {
                    assert!(error.is_none(), "save error on {pos:?}: {error:?}");
                    seen_saved.insert(*pos);
                }
                let _ = world.on_io_resp(resp);
            }
            loaded = bridge_chunks
                .iter()
                .filter(|cp| world.chunk(**cp).is_some())
                .count();
            if loaded == bridge_chunks.len() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            loaded,
            bridge_chunks.len(),
            "cycle {cycle}: all 8 Nether chunks must reload"
        );

        // Verify all 128 bridge blocks survived the round-trip.
        for x in 0..128 {
            let pos = BlockPos::new(x, bridge_y, 0);
            assert_eq!(
                world.block_state(pos),
                netherrack,
                "cycle {cycle}: bridge block disappeared at {pos:?}"
            );
        }

        // Verify generation is distinct across every reload and stale frames are rejected.
        let reloaded_cp = ChunkPos::new(0, 0);
        let gen_now = world
            .chunk(reloaded_cp)
            .expect("chunk resident")
            .chunk
            .cache_generation();
        assert_ne!(gen_now, 0, "cycle {cycle}: reloaded chunk must not reset generation to 0");
        assert_ne!(gen_now, gen_load1, "cycle {cycle}: reloaded chunk must not alias load #1");
        assert_ne!(
            gen_now, gen_after_edits,
            "cycle {cycle}: reloaded chunk must not alias post-edit residency #1"
        );

        // Inject stale framed responses from generation 0 and load #1 (pre-edit and post-edit).
        for stale_gen in [0, gen_load1, gen_after_edits] {
            world.on_io_resp(IoResp::Framed {
                pos: reloaded_cp,
                generation: stale_gen,
                threshold: None,
                framed: bytes::Bytes::from_static(b"STALE_PRE_EDIT"),
            });
            assert!(
                !world.has_framed_cached(reloaded_cp, None),
                "cycle {cycle}: stale frame for gen {stale_gen} must not populate framed_cache"
            );
        }
    }

    assert_eq!(
        seen_saved.len(),
        bridge_chunks.len(),
        "every bridge chunk must have been saved cleanly"
    );
    let _ = world.io.flush_and_wait();
    drop(world);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Bug 2: Legitimate survival mining at 4.85..=5.5 blocks (inside
/// `handle_player_action`'s `4.5 + 1.0` reach buffer), mining Nether Quartz Ore,
/// and starting a new dig while a prior `delayed_destroy` is active must all
/// break cleanly on the first attempt without anticheat rollback.
#[test]
fn mining_reach_up_to_5_5_nether_quartz_and_delayed_destroy_break_first_try() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.server.0.services.anticheat.engine.config = serde_json::from_str(
        r#"{"enabled":true,"mode":"mitigate","checks":{"fast_break":{"enabled":true,"mode":"mitigate","mitigate_vl":0.0},"nuker":{"enabled":true,"mode":"mitigate","mitigate_vl":0.0}}}"#,
    )
    .expect("anticheat config");

    let mut c = FakeClient::connect(&mut srv, "Miner");
    srv.tp("Miner", 0.5, 201.0, 0.5);
    srv.player_mut("Miner").gamemode = GAMEMODE_SURVIVAL;
    srv.player_mut("Miner").on_ground = true;
    srv.give("Miner", "minecraft:diamond_pickaxe", 1);
    c.hold(&mut srv, "minecraft:diamond_pickaxe");
    c.sync(&mut srv, 4);

    // 1. Mine Nether Quartz Ore at normal distance (2 blocks): breaks first try.
    let quartz_near = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:nether_quartz_ore");
    c.sync(&mut srv, 1);
    srv.player_mut("Miner").on_ground = true;
    c.send_start_dig(quartz_near, 4);
    for _ in 0..13 {
        srv.player_mut("Miner").on_ground = true;
        c.sync(&mut srv, 1);
    }
    c.stop_dig_from_here(&mut srv, quartz_near, 4);
    c.sync(&mut srv, 1);
    assert!(
        srv.server.level(LevelId::OVERWORLD).world.block_state(quartz_near).is_air(),
        "nether_quartz_ore mined with diamond pickaxe must break on first try"
    );

    // 2. Mine Nether Quartz Ore at distance ~5.2 (inside 5.5 verification reach, outside old 4.85 cap).
    srv.tp("Miner", 0.5, 201.0, 0.5);
    let quartz_far = BlockPos::new(6, 202, 0); // eye (0.5, 202.62, 0.5) -> box [6..7, 202..203, 0..1]: dist = 5.5 -> use x=5 -> dist 4.5..5.5
    let _ = quartz_far;
    srv.tp("Miner", 0.1, 201.0, 0.5);
    let quartz_edge = BlockPos::new(5, 201, 0); // eye x=0.1 -> box x=5 => dx=4.9, dy=0.62 => dist=4.94 (in 4.85..5.5)
    srv.cmd(&format!("setblock {} {} {} minecraft:nether_quartz_ore", quartz_edge.x, quartz_edge.y, quartz_edge.z));
    c.sync(&mut srv, 1);
    srv.player_mut("Miner").on_ground = true;
    c.send_start_dig(quartz_edge, 4);
    for _ in 0..13 {
        srv.player_mut("Miner").on_ground = true;
        c.sync(&mut srv, 1);
    }
    c.stop_dig_from_here(&mut srv, quartz_edge, 4);
    c.sync(&mut srv, 1);
    assert!(
        srv.server.level(LevelId::OVERWORLD).world.block_state(quartz_edge).is_air(),
        "nether_quartz_ore at 4.94 blocks (inside 5.5 vanilla reach) must break without rollback"
    );

    // 3. Start a new dig on block B while block A has an active delayed_destroy:
    // B must still receive `on_dig_tick` and break cleanly on first STOP.
    srv.tp("Miner", 0.5, 201.0, 0.5);
    let blk_a = BlockPos::new(2, 201, 0);
    let blk_b = BlockPos::new(2, 201, 1);
    srv.cmd("setblock 2 201 0 minecraft:stone");
    srv.cmd("setblock 2 201 1 minecraft:nether_quartz_ore");
    c.sync(&mut srv, 1);

    // Arm delayed_destroy on A via early STOP.
    c.send_start_dig(blk_a, 4);
    c.sync(&mut srv, 2);
    c.stop_dig_from_here(&mut srv, blk_a, 4);
    assert!(
        srv.player("Miner").delayed_destroy.is_some_and(|(p, _)| p == blk_a),
        "early STOP on stone must arm delayed_destroy"
    );

    // Start digging B while A is delayed; flip airborne on STOP tick to prove on_dig_tick ran for B.
    srv.player_mut("Miner").on_ground = true;
    c.send_start_dig(blk_b, 4);
    for _ in 0..12 {
        srv.player_mut("Miner").on_ground = true;
        c.sync(&mut srv, 1);
    }
    srv.player_mut("Miner").on_ground = false;
    c.stop_dig_from_here(&mut srv, blk_b, 4);
    c.sync(&mut srv, 1);
    assert!(
        srv.server.level(LevelId::OVERWORLD).world.block_state(blk_b).is_air(),
        "dig B started during delayed_destroy A must still tick and break on first try"
    );
}

/// Bug 3: Timed Poison must always send `RemoveMobEffect` on natural expiry
/// (including alongside other active effects, at 1.0 HP where Poison stops
/// dealing damage, and when initialized with duration 0) as well as on clear.
#[test]
fn poison_natural_expiry_and_clear_always_send_remove_mob_effect() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "Tox");
    let eid = c.eid;
    srv.tp("Tox", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);

    let poison_def = MobEffect::from_name("minecraft:poison").expect("poison def");
    let speed_def = MobEffect::from_name("minecraft:speed").expect("speed def");

    // Case 1: Poison expires naturally while Speed is also active.
    assert!(health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(speed_def, 100, 0, false, true, true),
    ));
    assert!(health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(poison_def, 5, 0, false, true, true),
    ));
    c.sync(&mut srv, 10);
    assert!(
        !srv.player("Tox").effects.contains_key(&poison_def.id),
        "poison must be removed from server effects after duration expires"
    );
    let removals: Vec<wp::RemoveMobEffect> = c
        .all::<wp::RemoveMobEffect>()
        .into_iter()
        .filter(|p| p.entity_id == eid && p.effect == poison_def.id as i32)
        .collect();
    assert_eq!(
        removals.len(),
        1,
        "natural poison expiry must send exactly one RemoveMobEffect packet"
    );

    // Case 2: Poison expiring at health == 1.0 (apply_effect_tick returns Some(None)).
    srv.player_mut("Tox").health = 1.0;
    assert!(health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(poison_def, 4, 0, false, true, true),
    ));
    c.sync(&mut srv, 8);
    assert!(!srv.player("Tox").effects.contains_key(&poison_def.id));
    let removals_after_hp1 = c
        .all::<wp::RemoveMobEffect>()
        .into_iter()
        .filter(|p| p.entity_id == eid && p.effect == poison_def.id as i32)
        .count();
    assert_eq!(removals_after_hp1, 2, "poison expiry at 1 HP must send RemoveMobEffect");

    // Case 3: Poison inserted with duration == 0 expires immediately with RemoveMobEffect.
    assert!(health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(poison_def, 0, 0, false, true, true),
    ));
    c.sync(&mut srv, 2);
    assert!(!srv.player("Tox").effects.contains_key(&poison_def.id));
    let removals_after_zero = c
        .all::<wp::RemoveMobEffect>()
        .into_iter()
        .filter(|p| p.entity_id == eid && p.effect == poison_def.id as i32)
        .count();
    assert_eq!(removals_after_zero, 3, "0-duration poison must send RemoveMobEffect");

    // Case 4: clear_effects sends RemoveMobEffect for Poison.
    assert!(health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(poison_def, 200, 0, false, true, true),
    ));
    assert!(health::clear_effects(&mut srv.server, eid));
    c.sync(&mut srv, 1);
    assert!(!srv.player("Tox").effects.contains_key(&poison_def.id));
    let removals_after_clear = c
        .all::<wp::RemoveMobEffect>()
        .into_iter()
        .filter(|p| p.entity_id == eid && p.effect == poison_def.id as i32)
        .count();
    assert_eq!(removals_after_clear, 4, "clear_effects must send RemoveMobEffect for poison");
}

/// Bug 4: Crops, stems, and seeds cannot survive above water or air and break
/// immediately when their supporting farmland is replaced with water or when
/// water fills/flows into their cell.
#[test]
fn crops_and_seeds_cannot_survive_above_water_or_under_flowing_water() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "Farm");
    let level = srv.server.overworld().id;
    let water = named("minecraft:water");

    let plants = [
        "minecraft:wheat",
        "minecraft:carrots",
        "minecraft:potatoes",
        "minecraft:beetroots",
        "minecraft:melon_stem",
        "minecraft:pumpkin_stem",
        "minecraft:sweet_berry_bush",
        "minecraft:wildflowers",
        "minecraft:short_grass",
        "minecraft:tall_grass",
    ];

    for (i, plant_name) in plants.iter().enumerate() {
        let x = 20 + (i as i32) * 3;
        let below = BlockPos::new(x, 200, 0);
        let pos = BlockPos::new(x, 201, 0);
        {
            let world = &mut srv.server.overworld_mut().world;
            world.set_block(below, farmland(7));
            world.set_block(pos, named(plant_name));
            if *plant_name == "minecraft:tall_grass" {
                let upper = named(plant_name).with_property("half", "upper").unwrap();
                world.set_block(BlockPos::new(x, 202, 0), upper);
            }
        }
        // Directly verify survival fails over water.
        {
            let mut ctx = srv.server.level_ctx(level);
            beichen_world::LevelAccess::set_block(&mut ctx, below, water, flags::UPDATE_ALL);
        }
        let after = srv.server.overworld().world.block_state(pos);
        assert!(
            after.is_air(),
            "{plant_name} must break immediately when farmland below is replaced by water (got {})",
            after.block().name()
        );
        let survives_over_water = {
            let ctx = srv.server.level_ctx(level);
            blocks::can_survive_state(&ctx, named(plant_name), pos)
        };
        assert!(
            !survives_over_water,
            "can_survive_state must return false for {plant_name} above water"
        );
    }

    // Placing water directly into a wheat cell via fill_source must destroy wheat and install water.
    let wf_below = BlockPos::new(0, 200, 20);
    let wf_pos = BlockPos::new(0, 201, 20);
    {
        let world = &mut srv.server.overworld_mut().world;
        world.set_block(wf_below, farmland(7));
        world.set_block(wf_pos, named("minecraft:wheat"));
    }
    {
        let mut ctx = srv.server.level_ctx(level);
        assert!(fluid::fill_source(&mut ctx, wf_pos, fluid::FluidKind::WATER));
    }
    assert_eq!(
        srv.server.overworld().world.block_state(wf_pos).block().name(),
        "minecraft:water",
        "water fill_source must replace wheat crop"
    );

    // Attempting to plant wheat_seeds directly on top of water must be refused.
    let w_pos = BlockPos::new(4, 200, 20);
    let above_water = BlockPos::new(4, 201, 20);
    {
        let world = &mut srv.server.overworld_mut().world;
        world.set_block(w_pos, water);
        world.set_block(above_water, BlockState::AIR);
    }
    let seeds_item = mc_data::item::Item::from_name("minecraft:wheat_seeds").expect("wheat_seeds");
    let wheat_block = Block::from_name("minecraft:wheat").expect("wheat");
    let click = blocks::place::ItemClick {
        clicked_pos: w_pos,
        face: blocks::dir::UP,
        cursor: (0.5, 1.0, 0.5),
        inside: false,
        yaw: 0.0,
        x_rot: 45.0,
        sneak: false,
        item: seeds_item,
        standing: wheat_block,
        can_use_game_master_blocks: false,
    };
    let plan = {
        let mut ctx = srv.server.level_ctx(level);
        blocks::place::plan_item_placement(&mut ctx, &click)
    };
    assert!(plan.is_none(), "wheat_seeds must not be plantable on top of water");
}
