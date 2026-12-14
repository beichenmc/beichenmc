//! Level-seam determinism: N levels ticked sequentially vs. one thread per
//! level must produce identical per-level state.
//!
//! Phase 5's `Level` seam exists so dimensions can later tick in parallel.
//! This test proves the seam today: it builds two independent sets of four
//! `Level`s (separate temp copies of `run/worlds/oracle-copy`, each with a
//! fixed `Level.random`/`randValue` seed), scripts the same per-level block
//! edits into both sets (water + lava sources on slopes, a fire patch on
//! planks, sand columns, random-tick crops), runs 400 ticks of the
//! world-only systems over one set sequentially and over the other with
//! `std::thread::scope` (one thread per level), then hashes each level
//! (SHA-256 over every loaded chunk's section palettes + block entities +
//! tick queues, in `ChunkPos` order) and requires the hashes to match.
//!
//! Production stays single-threaded — this only pins the `Send` + no-shared-
//! state contract the seam promises.

use std::path::{Path, PathBuf};

use beichen_server::level::{Level, LevelCtx};
use beichen_world::access::PlayerProbe;
use beichen_world::blocks::{BehaviorGates, BlockBehaviors};
use beichen_world::ticks::WorldTicks;
use beichen_world::update::flags;
use beichen_world::LevelAccess;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use sha2::{Digest, Sha256};

/// Source world — the committed oracle copy the testkit harness also uses.
fn source_world() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("run/worlds/oracle-copy")
}

/// Copy `level.dat` + the region dir into a fresh temp dir (mirrors
/// `harness::stage_world`; kept local so this test owns no server).
fn stage_world(tag: &str) -> anyhow::Result<PathBuf> {
    let src = source_world();
    let dst = std::env::temp_dir().join(format!(
        "beichen-level-parallel-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dst)?;
    for entry in std::fs::read_dir(&src)? {
        let entry = entry?;
        let name = entry.file_name();
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(dst)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Work area: chunk (0,0) .. (2,2) at y 90..=110 (well inside the world
/// height; the oracle copy synthesizes empty chunks when the region has no
/// data, so this always resolves).
const WORK_CHUNKS: i32 = 2;
const BASE_Y: i32 = 100;

/// Load every chunk in the work area and wait for the I/O workers (missing
/// region data synthesizes empty chunks, so this always completes).
fn load_work_area(level: &mut Level) {
    for cx in -1..=WORK_CHUNKS {
        for cz in -1..=WORK_CHUNKS {
            level.world.request_load(ChunkPos::new(cx, cz));
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        for resp in level.world.io.drain() {
            level.world.on_io_resp(resp);
        }
        let all = (-1..=WORK_CHUNKS)
            .flat_map(|cx| (-1..=WORK_CHUNKS).map(move |cz| ChunkPos::new(cx, cz)))
            .all(|cp| level.world.chunks.contains_key(&cp));
        if all {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "work-area chunks never became resident"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Fabricated probes: the seam only ever reads position/chunk/spectator, and
/// the world-only systems need a viewer whose sim-range covers the work
/// area (`tickable_chunks` / `tickChunk` expansion).
fn probes() -> Vec<PlayerProbe> {
    vec![PlayerProbe {
        eid: 0,
        pos: Vec3::new(16.0, BASE_Y as f64, 16.0),
        chunk: ChunkPos::new(1, 1),
        spectator: false,
        creative: false,
        alive: true,
        sneaking: false,
        open_chest: None,
    }]
}

fn block(name: &str) -> BlockState {
    mc_data::block::Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}

/// Per-level scripted edits: a stone slope with water + lava sources, a
/// planks patch lit on fire, two sand columns (gravity queues falling
/// blocks), and farmland + crops for the random-tick pass.
fn script_edits(level: &mut Level, shift: i32) {
    let x0 = 8 + shift;
    let z0 = 8;
    let y = BASE_Y;
    let probes = probes();
    let mut next_eid = 1;
    let mut tracker = beichen_player::entity::EntityTracker::default();
    // World-only test: no players in the level (`LevelCtx.players`).
    let mut players: rustc_hash::FxHashMap<i32, beichen_player::Player> = rustc_hash::FxHashMap::default();
    let rules = gamerules();
    let behaviors = behaviors();
    // No game mode in a world-only test (the block-loot hook sees `None`).
    let mut no_game = beichen_server::gameplay::GameSlot::new(None);
    let mut random_sequences = beichen_server::command::random_cmds::RandomSequences::default();
    // No containers in a world-only test: empty `ContainerOpenersCounter` state.
    let mut chest_open_counts = std::collections::HashMap::new();
    let mut opener_states = std::collections::HashMap::new();
    let mut opener_rechecks = Vec::new();
    let mut effects = beichen_server::effects::EffectQueue::default();
    let knobs = beichen_paper::Knobs::base(beichen_paper::KnobBase::Vanilla);
    let item_modifiers = beichen_server::command::item_modifier_library::ItemModifierLibrary::default();
    let predicates = beichen_server::command::predicate_library::PredicateLibrary::default();
    let loot_tables = mc_loot::LootTables::vanilla_overlay();
    let sim = beichen_server::player_view::TickContext {
        tick_count: 0,
        game_time: level.world_ticks.game_time(),
        difficulty: "normal",
        simulation_distance: 2,
        knobs: &knobs,
        gamerules: &rules,
        weather_rain: false,
        weather_thunder: false,
        dimension_spec: level.spec,
        behaviors: &behaviors,
        enchantments: mc_rules::enchant::registry(),
        item_modifiers: &item_modifiers,
        predicates: &predicates,
        loot_tables: &loot_tables,
        world_seed: 0,
    };
    let mut ctx = LevelCtx {
        level,
        companion_loot: None,
        probes: Some(&probes),
        sim,
        next_eid: &mut next_eid,
        tracker: &mut tracker,
        players: &mut players,
        game: &mut no_game,
        random_sequences: &mut random_sequences,
        chest_open_counts: &mut chest_open_counts,
        container_opener_states: &mut opener_states,
        container_rechecks: &mut opener_rechecks,
        effects: &mut effects,
    };
    let place = |ctx: &mut LevelCtx<'_>, pos: BlockPos, state: BlockState| {
        ctx.set_block(pos, state, flags::UPDATE_ALL);
    };
    // Slope: three descending steps so the fluids have somewhere to flow.
    for i in 0..3 {
        let yy = y + i;
        for dx in 0..3 {
            for dz in 0..3 {
                place(&mut ctx, BlockPos::new(x0 + i + dx, yy, z0 + dz), block("minecraft:stone"));
            }
        }
    }
    // Water source on the top step, lava source two blocks away (they meet
    // and harden through the fluid tick path).
    place(&mut ctx, BlockPos::new(x0 + 1, y + 3, z0 + 1), block("minecraft:water"));
    place(&mut ctx, BlockPos::new(x0 + 6, y + 2, z0 + 1), block("minecraft:lava"));
    place(&mut ctx, BlockPos::new(x0 + 2, y + 3, z0 + 2), block("minecraft:water"));
    // Fire patch on planks.
    for dx in 0..3 {
        for dz in 0..3 {
            place(&mut ctx, BlockPos::new(x0 + 10 + dx, y, z0 + dz), block("minecraft:oak_planks"));
        }
    }
    place(&mut ctx, BlockPos::new(x0 + 11, y + 1, z0 + 1), block("minecraft:fire"));
    // Sand columns (falling-block behavior queues spawn requests).
    for dy in 0..4 {
        place(&mut ctx, BlockPos::new(x0 + 16, y + 1 + dy, z0), block("minecraft:sand"));
        place(&mut ctx, BlockPos::new(x0 + 17, y + 1 + dy, z0 + 2), block("minecraft:sand"));
    }
    // Farmland + crops for the random-tick pass.
    for dx in 0..4 {
        place(&mut ctx, BlockPos::new(x0 + 20 + dx, y, z0), block("minecraft:farmland"));
        place(&mut ctx, BlockPos::new(x0 + 20 + dx, y + 1, z0), block("minecraft:wheat"));
    }
}

/// Fluid + fire + falling + scheduled ticks enabled (the vanilla profile's
/// world sim).
fn behaviors() -> BlockBehaviors {
    BlockBehaviors::build(BehaviorGates {
        fluids: true,
        fire: true,
        falling: true,
        scheduled_ticks: true,
    })
}

/// Build one level on its own temp world copy with a fixed seed.
fn build_level(tag: &str, seed: i64, rand_value: i32) -> anyhow::Result<(Level, PathBuf)> {
    let dir = stage_world(tag)?;
    let world = beichen_world::World::open(dir.clone(), None)?;
    let mut level = Level::overworld(world);
    level.world_ticks = WorldTicks::with_seed(seed, rand_value);
    load_work_area(&mut level);
    Ok((level, dir))
}

/// 400 ticks of the world-only systems (scheduled + random ticks + light +
/// the block-update drain) for one level.
fn tick_level(level: &mut Level, behaviors: &BlockBehaviors, gamerules: &rustc_hash::FxHashMap<String, i64>, ticks: u32) {
    let probes = probes();
    let mut next_eid = 1;
    let mut tracker = beichen_player::entity::EntityTracker::default();
    let mut players: rustc_hash::FxHashMap<i32, beichen_player::Player> = rustc_hash::FxHashMap::default();
    let mut no_game = beichen_server::gameplay::GameSlot::new(None);
    let mut random_sequences = beichen_server::command::random_cmds::RandomSequences::default();
    let mut chest_open_counts = std::collections::HashMap::new();
    let mut opener_states = std::collections::HashMap::new();
    let mut opener_rechecks = Vec::new();
    let mut effects = beichen_server::effects::EffectQueue::default();
    let item_modifiers = beichen_server::command::item_modifier_library::ItemModifierLibrary::default();
    let predicates = beichen_server::command::predicate_library::PredicateLibrary::default();
    let loot_tables = mc_loot::LootTables::vanilla_overlay();
    for _ in 0..ticks {
        {
            let knobs = beichen_paper::Knobs::base(beichen_paper::KnobBase::Vanilla);
            let sim = beichen_server::player_view::TickContext {
                tick_count: 0,
                game_time: level.world_ticks.game_time(),
                difficulty: "normal",
                simulation_distance: 2,
                knobs: &knobs,
                gamerules,
                weather_rain: false,
                weather_thunder: false,
                dimension_spec: level.spec,
                behaviors,
                enchantments: mc_rules::enchant::registry(),
                item_modifiers: &item_modifiers,
                predicates: &predicates,
                loot_tables: &loot_tables,
                world_seed: 0,
            };
            let mut ctx = LevelCtx {
                level,
                companion_loot: None,
                probes: Some(&probes),
                sim,
                next_eid: &mut next_eid,
                tracker: &mut tracker,
                players: &mut players,
                game: &mut no_game,
                random_sequences: &mut random_sequences,
                chest_open_counts: &mut chest_open_counts,
                container_opener_states: &mut opener_states,
                container_rechecks: &mut opener_rechecks,
                effects: &mut effects,
            };
            let _due = beichen_world::ticks::tick_level_scheduled(&mut ctx);
            beichen_world::ticks::tick_level_random(&mut ctx);
        }
        // `BLOCK_UPDATES` + `LIGHT_FLUSH` equivalents (no players to send to).
        level.block_updates.clear();
        level.world.tick_light();
        effects.clear();
    }
}

/// SHA-256 over every loaded chunk's section palettes + block entities +
/// the level's tick queues, in `ChunkPos` order.
fn hash_level(level: &Level) -> String {
    let mut h = Sha256::new();
    let mut cps: Vec<&ChunkPos> = level.world.chunks.keys().collect();
    cps.sort_by_key(|c| (c.x, c.z));
    for cp in cps {
        h.update(cp.x.to_le_bytes());
        h.update(cp.z.to_le_bytes());
        let chunk = &level.world.chunks[cp].chunk;
        for section in chunk.sections.iter() {
            match section {
                None => h.update([0u8]),
                Some(sec) => {
                    h.update([1u8]);
                    // Palette content = the value histogram (order-free).
                    let mut counts: Vec<(u16, u32)> = Vec::new();
                    sec.states.count(|v, n| counts.push((v, n)));
                    counts.sort();
                    for (v, n) in counts {
                        h.update(v.to_le_bytes());
                        h.update(n.to_le_bytes());
                    }
                }
            }
        }
        let mut bes = chunk.block_entities.to_vec();
        bes.sort_by_key(|(p, _)| (p.x, p.y, p.z));
        for (pos, tag) in bes {
            h.update(pos.x.to_le_bytes());
            h.update(pos.y.to_le_bytes());
            h.update(pos.z.to_le_bytes());
            let mut bytes = Vec::new();
            let _ = mc_nbt::binary::write_network(&mc_nbt::Tag::Compound(tag), &mut bytes);
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
        }
    }
    let mut tq = Vec::new();
    level.world_ticks.digest_into(&mut tq);
    h.update((tq.len() as u64).to_le_bytes());
    h.update(&tq);
    format!("{:x}", h.finalize())
}

fn gamerules() -> rustc_hash::FxHashMap<String, i64> {
    beichen_world::gamerules::defaults()
}

#[test]
fn four_levels_sequential_and_threaded_agree() {
    // Compile-time `Send` proof for the threaded pass.
    fn assert_send<T: Send>() {}
    assert_send::<Level>();

    let behaviors = behaviors();
    let rules = gamerules();

    // --- sequential set ---
    let mut seq_levels: Vec<(Level, PathBuf)> = Vec::new();
    for i in 0..4 {
        let (mut level, dir) = build_level(&format!("seq{i}"), 1000 + i as i64, 7 + i as i32).expect("build");
        load_work_area(&mut level);
        script_edits(&mut level, i as i32 * 32);
        seq_levels.push((level, dir));
    }
    for (level, _) in seq_levels.iter_mut() {
        tick_level(level, &behaviors, &rules, 400);
    }
    let seq_hashes: Vec<String> = seq_levels.iter().map(|(l, _)| hash_level(l)).collect();

    // --- threaded set (one thread per level) ---
    let mut par_levels: Vec<(Level, PathBuf)> = Vec::new();
    for i in 0..4 {
        let (mut level, dir) = build_level(&format!("par{i}"), 1000 + i as i64, 7 + i as i32).expect("build");
        load_work_area(&mut level);
        script_edits(&mut level, i as i32 * 32);
        par_levels.push((level, dir));
    }
    let par_hashes: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = par_levels
            .iter_mut()
            .map(|(level, _)| {
                let behaviors = &behaviors;
                let rules = &rules;
                scope.spawn(move || {
                    tick_level(level, behaviors, rules, 400);
                    hash_level(level)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("level thread")).collect()
    });

    for i in 0..4 {
        assert_eq!(
            seq_hashes[i], par_hashes[i],
            "level {i}: sequential and threaded runs diverged"
        );
    }
    // Sanity: the scripted edits actually made levels differ from each other
    // (a hash that ignores the level's own script would hide divergence).
    assert_ne!(seq_hashes[0], seq_hashes[1], "per-level scripts must differ");

    for (_, dir) in seq_levels.into_iter().chain(par_levels.into_iter()) {
        let _ = std::fs::remove_dir_all(dir);
    }
}
