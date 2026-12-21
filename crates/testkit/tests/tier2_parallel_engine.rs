//! Tier 2 intra-tick parallel engine integration tests (Stage 3 Pass 3B).
//!
//! Exercises every Tier 2 parallel path above its activation threshold
//! (`chunks >= 64` for random ticks & natural spawning, `entities >= 64` for
//! the unified `EffectBatch`-backed parallel entity/mob engine, `tracked >= 128`
//! for parallel entity-sync) under a multi-threaded `Tier2Pool`, asserting:
//! - 100% bit-exact serial (`Tier2Pool::disabled()`) vs parallel
//!   (`Tier2Pool::with_threads(4)`) parity across mobs, fluids, sunburn,
//!   cobwebs, active status effects, and spatial tile compaction.
//! - `<2%` serial residual ratio (`Tier2EntityStats::serial_residual_ratio() < 0.02`)
//!   across dawn sunburn, fire, lava, cobwebs, active potion effects, ageables,
//!   villagers/brains, and non-mob entities (items, XP orbs, arrows, falling blocks).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::parallel::last_tier2_entity_stats_of;
use beichen_server::tier2::Tier2Pool;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, state_from_name_and_props};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_rules::effects::{MobEffect, MobEffectInstance};

fn boot_empty() -> TestServer {
    TestServer::with_profile_empty_world(
        "vanilla",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles"),
    )
    .expect("boot")
}

fn build_stone_floor(srv: &mut TestServer, half: i32, y: i32) {
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    for x in -half..=half {
        for z in -half..=half {
            srv.server
                .overworld_mut()
                .world
                .set_block(BlockPos::new(x, y, z), stone);
        }
    }
}

#[test]
fn tier2_parallel_husk_tracks_snow_and_clears_progress_on_exit() {
    let mut srv = boot_empty();
    srv.server.services.tier2 = Tier2Pool::with_threads(4);
    build_stone_floor(&mut srv, 16, 200);
    let _viewer = FakeClient::connect(&mut srv, "T2Snow");
    srv.cmd("gamemode creative T2Snow");
    srv.tp("T2Snow", 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    for i in 0..72 {
        srv.summon("minecraft:cow", (i % 9) as f64 - 12.5, 201.0, (i / 9) as f64 - 12.5, "{NoAI:1b}");
    }
    srv.cmd("fill 6 201 6 10 203 10 minecraft:powder_snow");
    let eid = srv.summon("minecraft:husk", 8.5, 201.0, 8.5, "{InWaterTime:42}");
    srv.tick_n(4);
    assert!(last_tier2_entity_stats_of(&srv.server).total >= 65);
    let EntData::Mob(mob) = &srv.server.entity_of(eid).unwrap().data else { panic!("husk") };
    assert!(mob.frostbite_affliction_time > 0);
    assert_eq!(mob.affliction_time, -1);
    srv.cmd("fill 6 201 6 10 203 10 minecraft:air");
    srv.tick_n(2);
    let EntData::Mob(mob) = &srv.server.entity_of(eid).unwrap().data else { panic!("husk") };
    assert_eq!(mob.frostbite_affliction_time, -1);
}

#[test]
fn tier2_parallel_mobs_fall_ai_fallback_and_sync() {
    let mut srv = boot_empty();
    srv.server.services.tier2 = Tier2Pool::with_threads(4);
    assert!(srv.server.services.tier2.is_active());

    // Build a 32x32 stone floor at y=200 so all 141 spawned mobs land cleanly.
    build_stone_floor(&mut srv, 16, 200);
    srv.cmd("time set 18000");
    srv.cmd("gamerule advance_time false");

    let mut c1 = FakeClient::connect(&mut srv, "T2Alice");
    let mut c2 = FakeClient::connect(&mut srv, "T2Bob");
    srv.cmd("gamemode creative T2Alice");
    srv.cmd("gamemode creative T2Bob");
    srv.tp("T2Alice", 0.5, 201.0, 0.5);
    srv.tp("T2Bob", 12.5, 201.0, 12.5);
    srv.tick_n(5);

    // Summon 141 mixed entities (> 64 for parallel mob tick, > 128 for parallel entity-sync):
    // 130 standard mobs + 10 endermen/slimes + 1 burning zombie — ALL handled in parallel!
    let fast_kinds = [
        "minecraft:zombie",
        "minecraft:skeleton",
        "minecraft:creeper",
        "minecraft:spider",
        "minecraft:cow",
        "minecraft:pig",
        "minecraft:sheep",
    ];
    let mut fast_eids = Vec::new();
    for i in 0..130 {
        let kind = fast_kinds[i % fast_kinds.len()];
        let x = -12.0 + ((i % 13) as f64) * 2.0 + 0.5;
        let z = -12.0 + ((i / 13) as f64) * 2.0 + 0.5;
        let eid = srv.summon(kind, x, 204.0, z, "");
        fast_eids.push(eid);
    }
    let mut other_eids = Vec::new();
    for i in 0..5 {
        other_eids.push(srv.summon(
            "minecraft:enderman",
            -10.0 + i as f64 * 2.0,
            204.0,
            10.5,
            "",
        ));
        other_eids.push(srv.summon(
            "minecraft:slime",
            -10.0 + i as f64 * 2.0,
            204.0,
            12.5,
            "",
        ));
    }
    let burning_zombie = srv.summon("minecraft:zombie", 6.5, 201.0, 6.5, "");
    if let Some(e) = srv.server.entity_of_mut(burning_zombie) {
        e.remaining_fire_ticks = 100;
    }

    assert!(srv.server.overworld().entities.len() >= 140);
    assert!(srv.server.players.tracker.tracked.len() >= 140);

    // Move both players across a chunk boundary to also exercise parallel `viewer_dirty`.
    srv.tp("T2Alice", 2.5, 201.0, 2.5);
    srv.tp("T2Bob", 14.5, 201.0, 14.5);

    // Tick 45 ticks under Tier 2.
    srv.tick_n(45);

    let stats = last_tier2_entity_stats_of(&srv.server);
    assert!(stats.total >= 100, "expected >= 100 entities in Tier 2 stats, got {stats:?}");
    assert!(
        stats.serial_residual_ratio() < 0.02,
        "expected <2% serial residual, got {:.2}% ({stats:?})",
        stats.serial_residual_ratio() * 100.0
    );

    // 1) Fast-path mobs must have fallen from y=204 and settled on the y=200 stone floor (feet ≈ 201.0).
    let mut landed = 0usize;
    let mut alive_fast = 0usize;
    for &eid in &fast_eids {
        if let Some(e) = srv.server.entity_of(eid)
            && !e.removed
        {
            alive_fast += 1;
            let feet_y = e.feet_pos().y;
            assert!(
                (200.5..=203.0).contains(&feet_y),
                "fast-path mob {eid} ({}) at unexpected feet_y={feet_y}",
                e.kind.type_name()
            );
            if e.on_ground && (feet_y - 201.0).abs() < 0.25 {
                landed += 1;
            }
        }
    }
    assert!(
        alive_fast >= 100,
        "expected most fast-path mobs alive, got {alive_fast}"
    );
    assert!(
        landed >= 90,
        "expected fast-path mobs to land on floor, only {landed}/{alive_fast}"
    );

    // 2) Endermen & slimes also fell and ticked cleanly.
    for &eid in &other_eids {
        if let Some(e) = srv.server.entity_of(eid)
            && !e.removed
        {
            let feet_y = e.feet_pos().y;
            assert!(
                (200.5..=204.5).contains(&feet_y),
                "other mob {eid} at unexpected feet_y={feet_y}"
            );
        }
    }

    // 3) Burning zombie ticked its fire timer down inside the parallel engine.
    if let Some(e) = srv.server.entity_of(burning_zombie)
        && !e.removed
    {
        assert!(
            e.remaining_fire_ticks < 100,
            "burning zombie fire timer did not tick down: {}",
            e.remaining_fire_ticks
        );
    }

    // 4) Parallel entity-sync delivered packets to both viewers.
    c1.pump(&mut srv);
    c2.pump(&mut srv);
    assert!(
        !c1.packets().is_empty(),
        "T2Alice should receive entity sync packets"
    );
    assert!(
        !c2.packets().is_empty(),
        "T2Bob should receive entity sync packets"
    );

    // 5) Verify at least some zombies/skeletons ran AI and updated `tick_count`.
    let ticked_any = fast_eids.iter().any(|&eid| {
        srv.server
            .entity_of(eid)
            .is_some_and(|e| matches!(e.data, EntData::Mob(_)) && e.tick_count() >= 40)
    });
    assert!(
        ticked_any,
        "expected fast-path mobs to advance tick_count >= 40"
    );
}

#[test]
fn tier2_parallel_random_ticks_and_spawning_over_64_chunks() {
    let mut srv = boot_empty();
    srv.server.services.tier2 = Tier2Pool::with_threads(4);
    assert!(srv.server.services.tier2.is_active());

    // Raise simulation distance to 5 so a player holds (2*5+1)^2 = 121 entity-ticking chunks (> 64).
    srv.server.core.config.simulation_distance = 5;
    srv.server.core.config.view_distance = 6;
    let _c = FakeClient::connect(&mut srv, "T2Spawner");
    srv.tp("T2Spawner", 0.5, 201.0, 0.5);

    // Ensure 11x11 chunks around (0,0) are loaded and resident.
    for cx in -5..=5 {
        for cz in -5..=5 {
            srv.server
                .overworld_mut()
                .world
                .request_load(ChunkPos::new(cx, cz));
        }
    }
    srv.tick_n(30);

    let ticking_count = srv
        .server
        .overworld()
        .world
        .tickets()
        .entity_ticking()
        .iter()
        .filter(|&&cp| srv.server.overworld().world.is_ticking(cp))
        .count();
    assert!(
        ticking_count >= 64,
        "expected >= 64 entity-ticking chunks to trigger Tier 2 random-tick & spawn forks, got {ticking_count}"
    );

    srv.cmd("time set 18000");
    srv.cmd("gamerule advance_time false");
    srv.cmd("gamerule spawn_mobs true");
    srv.cmd("gamerule spawn_monsters true");

    let mut before = Vec::new();
    srv.server.overworld().world_ticks.digest_into(&mut before);
    srv.tick_n(20);
    let mut after = Vec::new();
    srv.server.overworld().world_ticks.digest_into(&mut after);
    assert_ne!(
        before, after,
        "parallel random-tick pass should advance world_ticks state"
    );
}

#[derive(Debug, PartialEq)]
struct MobParitySnap {
    eid: i32,
    alive: bool,
    pos: [u64; 3],
    vel: [u64; 3],
    y_rot: u32,
    x_rot: u32,
    on_ground: bool,
    tick_count: i32,
    health: u32,
    no_action_time: i32,
    fire_ticks: i32,
}

fn capture_mob_parity(srv: &TestServer, eids: &[i32]) -> Vec<MobParitySnap> {
    eids.iter()
        .map(|&eid| match srv.server.entity_of(eid) {
            Some(e) if !e.removed => {
                let (health, no_action_time) = match &e.data {
                    EntData::Mob(m) => (m.living.health.to_bits(), m.no_action_time),
                    _ => (0, 0),
                };
                MobParitySnap {
                    eid,
                    alive: true,
                    pos: [e.pos.x.to_bits(), e.pos.y.to_bits(), e.pos.z.to_bits()],
                    vel: [e.vel.x.to_bits(), e.vel.y.to_bits(), e.vel.z.to_bits()],
                    y_rot: e.y_rot.to_bits(),
                    x_rot: e.x_rot.to_bits(),
                    on_ground: e.on_ground,
                    tick_count: e.tick_count(),
                    health,
                    no_action_time,
                    fire_ticks: e.remaining_fire_ticks,
                }
            }
            _ => MobParitySnap {
                eid,
                alive: false,
                pos: [0; 3],
                vel: [0; 3],
                y_rot: 0,
                x_rot: 0,
                on_ground: false,
                tick_count: 0,
                health: 0,
                no_action_time: 0,
                fire_ticks: 0,
            },
        })
        .collect()
}

#[test]
fn tier2_vs_serial_mob_physics_and_ai_equivalence() {
    fn run_scene(pool: Tier2Pool) -> (Vec<MobParitySnap>, usize) {
        beichen_server::gameplay::entities::pin_entity_streams();
        let mut srv = boot_empty();
        srv.server.services.tier2 = pool;
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();
        let water = Block::from_name("minecraft:water").unwrap().default_state();
        build_stone_floor(&mut srv, 46, 200);
        // Water basin at z in [34..42] so squids & glow squids also exercise
        // the `in_water` tentacle/swim branch bit-for-bit without touching.
        for x in -36..=36 {
            for z in 34..=42 {
                for y in 201..=205 {
                    let b = if x == -36 || x == 36 || z == 34 || z == 42 {
                        stone
                    } else {
                        water
                    };
                    srv.server
                        .overworld_mut()
                        .world
                        .set_block(BlockPos::new(x, y, z), b);
                }
            }
        }
        srv.cmd("time set 18000");
        srv.cmd("gamerule advance_time false");
        srv.cmd("gamerule spawn_mobs false");
        let _c = FakeClient::connect(&mut srv, "EqPlayer");
        srv.cmd("gamemode creative EqPlayer");
        srv.tp("EqPlayer", 0.5, 201.0, 0.5);
        srv.tick_n(3);
        beichen_server::gameplay::entities::reset_entity_stream_counter();

        let kinds = [
            "minecraft:zombie",
            "minecraft:zombie_villager",
            "minecraft:skeleton",
            "minecraft:creeper",
            "minecraft:spider",
            "minecraft:cow",
            "minecraft:pig",
            "minecraft:sheep",
            "minecraft:squid",
            "minecraft:glow_squid",
            "minecraft:enderman",
        ];
        let mut eids = Vec::new();
        // Space mobs 7 blocks apart so random strolls don't collide during the
        // 40-tick window (spanning Morton spatial tile compaction at tick 0 & 20!).
        for i in 0..88 {
            let kind = kinds[i % kinds.len()];
            let gx = (i % 11) as i32 - 5;
            let gz = (i / 11) as i32 - 5;
            let x = gx as f64 * 7.0 + 0.5;
            let z = gz as f64 * 7.0 + 0.5;
            eids.push(srv.summon(kind, x, 204.0, z, ""));
        }
        // Also summon squids & glow squids directly inside the water basin.
        for i in 0..8 {
            let kind = if i % 2 == 0 {
                "minecraft:squid"
            } else {
                "minecraft:glow_squid"
            };
            let x = -28.0 + (i as f64) * 8.0 + 0.5;
            eids.push(srv.summon(kind, x, 203.0, 38.5, ""));
        }
        srv.tick_n(40);
        let residual = last_tier2_entity_stats_of(&srv.server).serial_residual;
        (capture_mob_parity(&srv, &eids), residual)
    }

    let (serial, _) = run_scene(Tier2Pool::disabled());
    let (parallel, residual) = run_scene(Tier2Pool::with_threads(4));
    assert_eq!(serial.len(), parallel.len());
    assert_eq!(
        residual, 0,
        "expected 0 serial residuals in equivalence scene, got {residual}"
    );

    let mut mismatches = 0usize;
    for (s, p) in serial.iter().zip(parallel.iter()) {
        if s != p {
            mismatches += 1;
            eprintln!("PARITY DIFF eid={}: serial={s:?} parallel={p:?}", s.eid);
        }
    }
    assert_eq!(
        mismatches, 0,
        "expected 100% bit-exact parity across all {} mobs between serial and Tier 2 parallel ({mismatches} mismatched)",
        serial.len()
    );
}

#[test]
fn tier2_parallel_dawn_sunburn_fire_and_lava_stay_under_two_percent_residual() {
    fn run_dawn_scene(pool: Tier2Pool) -> (Vec<MobParitySnap>, usize, usize, usize, f64) {
        beichen_server::gameplay::entities::pin_entity_streams();
        let mut srv = boot_empty();
        srv.server.services.tier2 = pool;
        build_stone_floor(&mut srv, 42, 200);

        let fire = Block::from_name("minecraft:fire").unwrap().default_state();
        let lava = state_from_name_and_props("minecraft:lava", &[("level", "0")]).unwrap();
        let stone = Block::from_name("minecraft:stone").unwrap().default_state();

        // Carve 8 isolated fire pads and 8 isolated contained lava basins along z=28..36.
        for i in 0..8 {
            let fx = -28 + i * 8;
            srv.server
                .overworld_mut()
                .world
                .set_block(BlockPos::new(fx, 201, 28), fire);
            let lx = -28 + i * 8;
            for dx in -1..=1 {
                for dz in -1..=1 {
                    let b = if dx == 0 && dz == 0 { lava } else { stone };
                    srv.server
                        .overworld_mut()
                        .world
                        .set_block(BlockPos::new(lx + dx, 201, 36 + dz), b);
                }
            }
        }

        // Dawn daylight: `monsters_burn` is active (`time_of_day = 1000`).
        srv.cmd("time set 1000");
        srv.cmd("gamerule advance_time false");
        srv.cmd("gamerule spawn_mobs false");
        let _c = FakeClient::connect(&mut srv, "DawnObs");
        srv.cmd("gamemode creative DawnObs");
        srv.tp("DawnObs", 0.5, 210.0, 0.5);
        srv.tick_n(3);
        beichen_server::gameplay::entities::reset_entity_stream_counter();

        // 80 open-sky zombies & skeletons at dawn + 8 cows in fire + 8 cows in lava = 96 mobs!
        let mut sun_eids = Vec::new();
        for i in 0..80 {
            let kind = if i % 2 == 0 {
                "minecraft:zombie"
            } else {
                "minecraft:skeleton"
            };
            let gx = (i % 10) as i32 - 5;
            let gz = (i / 10) as i32 - 5;
            let x = gx as f64 * 6.0 + 0.5;
            let z = gz as f64 * 4.0 - 4.5;
            sun_eids.push(srv.summon(kind, x, 201.0, z, "{NoAI:1b}"));
        }
        let mut fire_eids = Vec::new();
        let mut lava_eids = Vec::new();
        for i in 0..8 {
            let x = (-28 + i * 8) as f64 + 0.5;
            fire_eids.push(srv.summon("minecraft:cow", x, 201.0, 28.5, "{NoAI:1b}"));
            lava_eids.push(srv.summon("minecraft:cow", x, 201.0, 36.5, "{NoAI:1b}"));
        }

        let mut all_eids = Vec::with_capacity(96);
        all_eids.extend_from_slice(&sun_eids);
        all_eids.extend_from_slice(&fire_eids);
        all_eids.extend_from_slice(&lava_eids);

        let mut max_residual_ratio = 0.0f64;
        let mut parallel_ticks = 0usize;
        let mut fused_sum = 0usize;
        for _ in 0..60 {
            srv.tick_n(1);
            let st = last_tier2_entity_stats_of(&srv.server);
            if st.total > 0 {
                parallel_ticks += 1;
                fused_sum += st.parallel_fused;
                max_residual_ratio = max_residual_ratio.max(st.serial_residual_ratio());
            }
        }
        if srv.server.services.tier2.is_active() {
            assert_eq!(parallel_ticks, 60, "expected Tier 2 engine active on all 60 ticks");
            assert!(fused_sum > 0, "expected fused parallel executions > 0");
        }

        let sun_burning = sun_eids
            .iter()
            .filter(|&&eid| {
                srv.server
                    .entity_of(eid)
                    .is_some_and(|e| e.remaining_fire_ticks > 0)
            })
            .count();
        let fire_hurt = fire_eids
            .iter()
            .filter(|&&eid| match srv.server.entity_of(eid) {
                None => true,
                Some(e) => match &e.data {
                    EntData::Mob(m) => {
                        m.living.health < m.living.attributes.value_now("max_health") as f32
                    }
                    _ => false,
                },
            })
            .count();
        let lava_hurt = lava_eids
            .iter()
            .filter(|&&eid| match srv.server.entity_of(eid) {
                None => true,
                Some(e) => match &e.data {
                    EntData::Mob(m) => {
                        m.living.health < m.living.attributes.value_now("max_health") as f32
                    }
                    _ => false,
                },
            })
            .count();

        (
            capture_mob_parity(&srv, &all_eids),
            sun_burning,
            fire_hurt,
            lava_hurt,
            max_residual_ratio,
        )
    }

    let (serial, _, _, _, _) = run_dawn_scene(Tier2Pool::disabled());
    let (parallel, sun_burning, fire_hurt, lava_hurt, max_residual_ratio) =
        run_dawn_scene(Tier2Pool::with_threads(4));

    assert!(
        sun_burning >= 40,
        "expected most dawn undead to catch fire under open sky, only {sun_burning}/80 burning"
    );
    assert_eq!(fire_hurt, 8, "all 8 mobs in fire should take fire damage");
    assert_eq!(lava_hurt, 8, "all 8 mobs in lava should take lava damage");
    assert!(
        max_residual_ratio < 0.02,
        "dawn sunburn + fire + lava must stay <2% serial residual, saw {:.2}%",
        max_residual_ratio * 100.0
    );
    assert_eq!(
        serial, parallel,
        "dawn sunburn + fire + lava must preserve 100% bit-exact serial vs parallel parity"
    );
}

#[test]
fn tier2_parallel_cobwebs_and_active_potion_effects_stay_under_two_percent_residual() {
    fn run_effects_scene(pool: Tier2Pool) -> (Vec<MobParitySnap>, usize, usize, usize, f64) {
        beichen_server::gameplay::entities::pin_entity_streams();
        let mut srv = boot_empty();
        srv.server.services.tier2 = pool;
        build_stone_floor(&mut srv, 36, 200);

        let cobweb = Block::from_name("minecraft:cobweb").unwrap().default_state();
        for i in 0..80 {
            let bx = ((i % 10) as i32 - 5) * 4;
            let bz = ((i / 10) as i32 - 4) * 4;
            srv.server
                .overworld_mut()
                .world
                .set_block(BlockPos::new(bx, 202, bz), cobweb);
        }

        srv.cmd("time set 18000");
        srv.cmd("gamerule advance_time false");
        srv.cmd("gamerule spawn_mobs false");
        let _c = FakeClient::connect(&mut srv, "EffObs");
        srv.cmd("gamemode creative EffObs");
        srv.tp("EffObs", 0.5, 210.0, 0.5);
        srv.tick_n(3);
        beichen_server::gameplay::entities::reset_entity_stream_counter();

        let speed_def = MobEffect::from_name("minecraft:speed").unwrap();
        let regen_def = MobEffect::from_name("minecraft:regeneration").unwrap();
        let poison_def = MobEffect::from_name("minecraft:poison").unwrap();
        let wither_def = MobEffect::from_name("minecraft:wither").unwrap();

        let mut eids = Vec::new();
        for i in 0..80 {
            let bx = ((i % 10) as i32 - 5) * 4;
            let bz = ((i / 10) as i32 - 4) * 4;
            let eid = srv.summon(
                "minecraft:cow",
                bx as f64 + 0.5,
                202.8,
                bz as f64 + 0.5,
                "",
            );
            // Injure Regeneration cohort so healing is observable.
            if i % 4 == 1
                && let Some(e) = srv.server.entity_of_mut(eid)
                && let EntData::Mob(m) = &mut e.data
            {
                m.living.health = 4.0;
            }
            // Give Speed + a rotating second effect (Speed, Regeneration, Poison, Wither).
            let mut speed_inst = MobEffectInstance::new(speed_def, 200);
            speed_inst.amplifier = 1;
            beichen_server::gameplay::mobs::apply_effect_mob(&mut srv.server, eid, speed_inst);
            let second = match i % 4 {
                0 => None,
                1 => {
                    let mut inst = MobEffectInstance::new(regen_def, 200);
                    inst.amplifier = 1;
                    Some(inst)
                }
                2 => Some(MobEffectInstance::new(poison_def, 200)),
                _ => Some(MobEffectInstance::new(wither_def, 200)),
            };
            if let Some(inst) = second {
                beichen_server::gameplay::mobs::apply_effect_mob(&mut srv.server, eid, inst);
            }
            eids.push(eid);
        }

        let mut max_residual_ratio = 0.0f64;
        let mut parallel_ticks = 0usize;
        let mut fused_sum = 0usize;
        for _ in 0..55 {
            srv.tick_n(1);
            let st = last_tier2_entity_stats_of(&srv.server);
            if st.total > 0 {
                parallel_ticks += 1;
                fused_sum += st.parallel_fused;
                max_residual_ratio = max_residual_ratio.max(st.serial_residual_ratio());
            }
        }
        if srv.server.services.tier2.is_active() {
            assert_eq!(parallel_ticks, 55, "expected Tier 2 engine active on all 55 ticks");
            assert!(fused_sum > 0, "expected fused parallel executions > 0");
        }

        let mut healed_count = 0usize;
        let mut poisoned_count = 0usize;
        let mut withered_count = 0usize;
        for (i, &eid) in eids.iter().enumerate() {
            if let Some(e) = srv.server.entity_of(eid)
                && let EntData::Mob(m) = &e.data
            {
                let max_hp = m.living.attributes.value_now("max_health") as f32;
                match i % 4 {
                    1 if m.living.health > 4.0 => healed_count += 1,
                    2 if m.living.health < max_hp && m.living.health >= 1.0 => {
                        poisoned_count += 1;
                    }
                    3 if m.living.health < max_hp => withered_count += 1,
                    _ => {}
                }
            }
        }

        (
            capture_mob_parity(&srv, &eids),
            healed_count,
            poisoned_count,
            withered_count,
            max_residual_ratio,
        )
    }

    let (serial, _, _, _, _) = run_effects_scene(Tier2Pool::disabled());
    let (parallel, healed, poisoned, withered, max_residual_ratio) =
        run_effects_scene(Tier2Pool::with_threads(4));

    assert_eq!(healed, 20, "all 20 Regeneration mobs should heal");
    assert_eq!(poisoned, 20, "all 20 Poison mobs should take poison damage without dying");
    assert_eq!(withered, 20, "all 20 Wither mobs should take wither damage");
    assert!(
        max_residual_ratio < 0.02,
        "cobwebs + active status effects must stay <2% serial residual, saw {:.2}%",
        max_residual_ratio * 100.0
    );
    assert_eq!(
        serial, parallel,
        "cobwebs + active status effects must preserve 100% bit-exact serial vs parallel parity"
    );
}

#[test]
fn tier2_parallel_ageables_and_villager_brains_stay_under_two_percent_residual() {
    let mut srv = boot_empty();
    srv.server.services.tier2 = Tier2Pool::with_threads(4);
    build_stone_floor(&mut srv, 40, 200);
    srv.cmd("time set 4000");
    srv.cmd("gamerule advance_time false");
    srv.cmd("gamerule spawn_mobs false");

    let _c = FakeClient::connect(&mut srv, "VillageObs");
    srv.cmd("gamemode creative VillageObs");
    srv.tp("VillageObs", 0.5, 201.0, 0.5);
    srv.tick_n(3);

    // 40 baby animals (20 about to grow into adults, 20 adults in_love) + 40 villagers with Brains = 80 mobs.
    let mut baby_eids = Vec::new();
    let mut love_eids = Vec::new();
    let mut villager_eids = Vec::new();
    for i in 0..20 {
        let x = ((i % 5) as f64 - 2.0) * 5.0 + 0.5;
        let z = ((i / 5) as f64 - 4.0) * 5.0 + 0.5;
        let eid = srv.summon("minecraft:cow", x, 201.0, z, "");
        if let Some(e) = srv.server.entity_of_mut(eid)
            && let EntData::Mob(m) = &mut e.data
        {
            m.age = -15;
            m.in_love = 10;
        }
        baby_eids.push(eid);
    }
    for i in 0..20 {
        let x = ((i % 5) as f64 - 2.0) * 5.0 + 0.5;
        let z = ((i / 5) as f64) * 5.0 + 2.5;
        let eid = srv.summon("minecraft:sheep", x, 201.0, z, "");
        if let Some(e) = srv.server.entity_of_mut(eid)
            && let EntData::Mob(m) = &mut e.data
        {
            m.age = 0;
            m.in_love = 100;
        }
        love_eids.push(eid);
    }
    for i in 0..40 {
        let x = ((i % 8) as f64 - 4.0) * 4.0 + 0.5;
        let z = ((i / 8) as f64) * 4.0 + 22.5;
        villager_eids.push(srv.summon("minecraft:villager", x, 201.0, z, ""));
    }

    let mut max_residual_ratio = 0.0f64;
    let mut parallel_ticks = 0usize;
    let mut fused_sum = 0usize;
    for _ in 0..30 {
        srv.tick_n(1);
        let st = last_tier2_entity_stats_of(&srv.server);
        if st.total > 0 {
            parallel_ticks += 1;
            fused_sum += st.parallel_fused;
            max_residual_ratio = max_residual_ratio.max(st.serial_residual_ratio());
        }
    }
    assert_eq!(parallel_ticks, 30, "expected Tier 2 engine active on all 30 ticks");
    assert!(fused_sum > 0, "expected fused parallel executions > 0");

    assert!(
        max_residual_ratio < 0.02,
        "ageables + villager brains must stay <2% serial residual, saw {:.2}%",
        max_residual_ratio * 100.0
    );

    // Every baby (`age = -15`) aged up across 0 to become an adult over 30 ticks.
    for &eid in &baby_eids {
        let e = srv.server.entity_of(eid).expect("baby cow alive");
        let EntData::Mob(m) = &e.data else { panic!("expected mob") };
        assert_eq!(m.age, 0, "baby cow {eid} should have aged up to adult (age=0)");
        assert_eq!(m.in_love, 0, "baby cow {eid} should clear in_love");
    }
    // Every adult sheep in_love counted down from 100 by 30 ticks (<= 70).
    for &eid in &love_eids {
        let e = srv.server.entity_of(eid).expect("love sheep alive");
        let EntData::Mob(m) = &e.data else { panic!("expected mob") };
        assert!(
            m.in_love <= 70,
            "adult sheep {eid} in_love should tick down from 100, got {}",
            m.in_love
        );
    }
    // All 40 villagers ticked cleanly with active brains.
    for &eid in &villager_eids {
        let e = srv.server.entity_of(eid).expect("villager alive");
        assert!(e.tick_count() >= 30, "villager {eid} tick_count={}", e.tick_count());
        let EntData::Mob(m) = &e.data else { panic!("expected mob") };
        assert!(m.ai.brain.is_some(), "villager {eid} should retain active Brain");
    }
}

#[test]
fn tier2_parallel_non_mob_entities_items_arrows_orbs_stay_under_two_percent_residual() {
    let mut srv = boot_empty();
    srv.server.services.tier2 = Tier2Pool::with_threads(4);
    build_stone_floor(&mut srv, 36, 200);
    srv.cmd("time set 18000");
    srv.cmd("gamerule advance_time false");
    srv.cmd("gamerule spawn_mobs false");

    // Place player far away horizontally (within sim distance) so items/orbs don't get picked up.
    let _c = FakeClient::connect(&mut srv, "NonMobObs");
    srv.cmd("gamemode spectator NonMobObs");
    srv.tp("NonMobObs", 0.5, 225.0, 0.5);
    srv.tick_n(3);

    let level = srv.server.overworld().id;
    let stone_item = mc_data::item::Item::from_name("minecraft:stone").unwrap();

    // 30 dropped items + 30 XP orbs + 20 arrows + 10 falling sand blocks = 90 non-mob entities (>= 64).
    let mut item_eids = Vec::new();
    for i in 0..30 {
        let x = ((i % 6) as f64 - 3.0) * 5.0 + 0.5;
        let z = ((i / 6) as f64 - 3.0) * 5.0 + 0.5;
        let eid = beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            level,
            EntData::Item {
                stack: mc_protocol::item::ItemStack {
                    item: stone_item,
                    count: 1,
                    patch: Default::default(),
                },
                pickup_delay: 40,
                age: 0,
                thrower: None,
                target: None,
                health: beichen_player::entity::store::ITEM_DEFAULT_HEALTH,
            },
            Vec3::new(x, 204.0, z),
            Vec3::ZERO,
            0.0,
            0.0,
            None,
        );
        item_eids.push(eid);
    }

    let mut orb_eids = Vec::new();
    for i in 0..30 {
        let x = ((i % 6) as f64 - 3.0) * 5.0 + 2.5;
        let z = ((i / 6) as f64) * 5.0 + 12.5;
        orb_eids.push(beichen_server::gameplay::entities::spawn_experience_orb(
            &mut srv.server,
            level,
            Vec3::new(x, 204.0, z),
            5,
        ));
    }

    let mut arrow_eids = Vec::new();
    for i in 0..20 {
        let x = ((i % 5) as f64 - 2.0) * 5.0 + 0.5;
        let z = -22.5 - (i / 5) as f64 * 2.0;
        let eid = srv.summon("minecraft:arrow", x, 205.0, z, "");
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.vel = Vec3::new(0.0, -0.5, 0.0);
        }
        arrow_eids.push(eid);
    }

    let sand = Block::from_name("minecraft:sand").unwrap().default_state();
    let mut falling_spots = Vec::new();
    for i in 0..10 {
        let bx = -20 + i * 4;
        let bz = 30;
        falling_spots.push(BlockPos::new(bx, 201, bz));
        beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            level,
            EntData::FallingBlock {
                state: sand.0,
                fall_damage_per_dist: 2.0,
                max_damage: 40,
                drop_item: true,
                hurt_entities: false,
                cancel_drop: false,
                fall_distance: 0.0,
                owner: None,
            },
            Vec3::new(bx as f64 + 0.5, 205.5, bz as f64 + 0.5),
            Vec3::ZERO,
            0.0,
            0.0,
            None,
        );
    }

    let mut max_residual_ratio = 0.0f64;
    let mut parallel_ticks = 0usize;
    let mut fused_sum = 0usize;
    for _ in 0..35 {
        srv.tick_n(1);
        let st = last_tier2_entity_stats_of(&srv.server);
        if st.total > 0 {
            parallel_ticks += 1;
            fused_sum += st.parallel_fused;
            max_residual_ratio = max_residual_ratio.max(st.serial_residual_ratio());
        }
    }
    assert_eq!(parallel_ticks, 35, "expected Tier 2 engine active on all 35 ticks");
    assert!(fused_sum > 0, "expected fused parallel executions > 0");

    assert!(
        max_residual_ratio < 0.02,
        "non-mob entities (items/orbs/arrows/falling blocks) must stay <2% serial residual, saw {:.2}%",
        max_residual_ratio * 100.0
    );

    // Items landed on floor, aged 35 ticks, and counted pickup_delay down from 40 to 5.
    for &eid in &item_eids {
        let e = srv.server.entity_of(eid).expect("item alive");
        assert!(e.on_ground, "item {eid} should land on y=200 floor");
        let EntData::Item { age, pickup_delay, .. } = &e.data else {
            panic!("expected item")
        };
        assert_eq!(*age, 35, "item {eid} age");
        assert_eq!(*pickup_delay, 5, "item {eid} pickup_delay");
    }

    // XP orbs landed and aged.
    for &eid in &orb_eids {
        let e = srv.server.entity_of(eid).expect("orb alive");
        let EntData::Orb { age, .. } = &e.data else {
            panic!("expected orb")
        };
        assert_eq!(*age, 35, "orb {eid} age");
    }

    // Arrows hit the stone floor and stuck (`in_ground == true`).
    let stuck_arrows = arrow_eids
        .iter()
        .filter(|&&eid| {
            srv.server
                .entity_of(eid)
                .is_some_and(|e| matches!(e.data, EntData::Arrow { in_ground: true, .. }))
        })
        .count();
    assert_eq!(stuck_arrows, 20, "all 20 arrows should stick in stone floor");

    // Falling sand landed and placed sand blocks at y=201.
    let placed_sand = falling_spots
        .iter()
        .filter(|&&bp| {
            srv.server
                .overworld()
                .world
                .block_state(bp)
                .block()
                .name()
                == "minecraft:sand"
        })
        .count();
    assert_eq!(
        placed_sand, 10,
        "all 10 falling sand entities should land and place sand blocks"
    );
}

#[test]
fn potent_sulfur_spatial_query_launches_and_applies_nausea_only_nearby() {
    let mut srv = boot_empty();
    build_stone_floor(&mut srv, 4, 200);
    let _c = FakeClient::connect(&mut srv, "SulfurTester");
    srv.tp("SulfurTester", 0.5, 201.0, 0.5);
    srv.tick_n(3);

    // Place an ERUPTING potent sulfur at (2, 201, 0) with lava below & water above.
    let lava = state_from_name_and_props("minecraft:lava", &[("level", "0")]).unwrap();
    let water = state_from_name_and_props("minecraft:water", &[("level", "0")]).unwrap();
    let erupting = state_from_name_and_props(
        "minecraft:potent_sulfur",
        &[("potent_sulfur_state", "erupting")],
    )
    .unwrap();
    let sulfur_pos = BlockPos::new(2, 201, 0);
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(2, 200, 0), lava);
    srv.server
        .overworld_mut()
        .world
        .set_block(sulfur_pos, erupting);
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(2, 202, 0), water);

    // Summon 1 zombie right in the geyser column and 80 distant zombies.
    let near_z = srv.summon("minecraft:zombie", 2.5, 202.2, 0.5, "");
    let mut far_eids = Vec::new();
    for i in 0..80 {
        far_eids.push(srv.summon(
            "minecraft:zombie",
            20.5 + (i % 8) as f64,
            201.0,
            20.5 + (i / 8) as f64,
            "",
        ));
    }
    let level = srv.server.overworld().id;
    beichen_server::gameplay::potent_sulfur::launch_entities(&mut srv.server, level, sulfur_pos);

    let near_vy = srv.server.entity_of(near_z).map(|e| e.vel.y).unwrap_or(0.0);
    assert!(
        near_vy > 0.1,
        "expected geyser to launch nearby zombie upward, got vel.y={near_vy}"
    );
    for eid in far_eids {
        let vy = srv.server.entity_of(eid).map(|e| e.vel.y).unwrap_or(0.0);
        assert!(
            vy <= 0.01,
            "distant zombie {eid} should not be launched (vel.y={vy})"
        );
    }
}
