//! Installed chunks get their saved ticks into the level's scheduler on quiet ticks too.
//!
//! The scheduler unpacks saved ticks at the current game time after
//! `ChunkMap.prepareTickingChunk` replays the chunk's marks (ChunkMap,
//! ServerLevel). On the tick-light path (`wants_housekeeping() == false`)
//! this still happens in the chunk-IO phase; the chunk must not wait for the next
//! autosave or unload to run its ticks.
//!
//! These are the deterministic forms, no worldgen worker and no restart: a region chunk staged
//! directly with a saved fluid tick (a spring's shape), a saved leaf-distance tick (a placed leaf's
//! shape), and a marked chunk that goes through the promotion replay. Every requested chunk is
//! `/forceload`ed (FORCED), so nothing ages toward unload and the 6000-tick autosave stays far away:
//! the whole run is the quiet window the bug lived in.

use beichen_testkit::TestServer;
use beichen_world::fluid::FluidKind;
use mc_data::block::Block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::{HeightRange, SavedTick};
use mc_world::{Chunk, ChunkStore};

/// A chunk far outside the spawn square (and its view) that the staged test world does not store.
fn far_chunk() -> ChunkPos {
    ChunkPos::new(40, 40)
}

/// Stage `chunk` in the server's world directory (the region write the later `request_load` reads).
fn stage(srv: &TestServer, chunk: &mut Chunk) {
    let dir = srv.server.overworld().world.dir.clone();
    let mut store = ChunkStore::open(&dir, HeightRange::OVERWORLD).expect("open the chunk store");
    store.save(chunk).expect("stage the chunk");
    store.flush().expect("flush the staged chunk");
}

fn stone() -> mc_data::block::BlockState {
    Block::from_name("minecraft:stone").expect("stone").default_state()
}

fn water() -> mc_data::block::BlockState {
    Block::from_name("minecraft:water").expect("water").default_state()
}

/// Queue `positions` for load and pin them: FORCED chunks never age toward unload, so
/// `wants_housekeeping()` stays false and the run never leaves the tick-light path.
fn load_quiet(srv: &mut TestServer, positions: &[ChunkPos]) {
    let w = &mut srv.server.overworld_mut().world;
    assert!(!w.wants_housekeeping(), "the quiet window must start clean");
    for &p in positions {
        w.request_load(p);
        w.force_loaded.insert(p);
    }
}

fn wait_resident(srv: &mut TestServer, positions: &[ChunkPos]) {
    srv.tick_until("staged chunks resident", 4000, |s| {
        let w = &s.overworld().world;
        positions.iter().all(|p| w.chunks.contains_key(p))
    });
}

fn assert_quiet(srv: &TestServer) {
    let w = &srv.server.overworld().world;
    assert!(
        !w.wants_housekeeping(),
        "the level left the tick-light path (an autosave or unload aged in): the window under test is gone"
    );
}

/// A water source with a saved fluid tick (`SpringFeature` schedules one at placement):
/// on a quiet install the tick must reach the level's queue and the source must spread.
#[test]
fn a_saved_fluid_tick_runs_on_a_quiet_tick() {
    let mut srv = TestServer::new().expect("boot");
    let cp = far_chunk();
    let water_pos = BlockPos::new(cp.x * 16 + 8, 70, cp.z * 16 + 8);
    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
    for dx in 6..=10 {
        for dz in 6..=10 {
            chunk.set_block(BlockPos::new(cp.x * 16 + dx, 69, cp.z * 16 + dz), stone());
        }
    }
    chunk.set_block(water_pos, water());
    chunk.fluid_ticks.push(SavedTick {
        name: "minecraft:water".to_string(),
        pos: water_pos,
        // `FlowingFluid.getTickDelay` for water in the overworld.
        delay: 5,
        priority: 0,
        extra: None,
    });
    stage(&srv, &mut chunk);
    load_quiet(&mut srv, &[cp]);
    wait_resident(&mut srv, &[cp]);
    assert!(
        srv.server
            .overworld()
            .world_ticks
            .fluids
            .has_scheduled(water_pos, FluidKind::WATER),
        "the saved fluid tick never reached the level's queue on a quiet install"
    );
    assert_quiet(&srv);
    // The tick runs at its saved delay: the source spreads over the floor onto a side cell.
    srv.tick_n(10);
    let side = BlockPos::new(water_pos.x + 1, water_pos.y, water_pos.z);
    assert_eq!(
        srv.block_name(side),
        "minecraft:water",
        "the saved fluid tick never ran: the spring's water did not flow"
    );
    assert_quiet(&srv);
}

/// Replay ticks the marked water cell (`LevelChunk`); separately,
/// the saved tick must still enter the scheduler when the chunk starts ticking.
#[test]
fn a_marked_chunk_keeps_its_saved_fluid_tick_through_the_replay() {
    let mut srv = TestServer::new().expect("boot");
    let cp = far_chunk();
    let water_pos = BlockPos::new(cp.x * 16 + 8, 70, cp.z * 16 + 8);
    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
    for dx in 6..=10 {
        for dz in 6..=10 {
            chunk.set_block(BlockPos::new(cp.x * 16 + dx, 69, cp.z * 16 + dz), stone());
        }
    }
    chunk.set_block(water_pos, water());
    chunk.mark_post_processing(water_pos);
    chunk.fluid_ticks.push(SavedTick {
        name: "minecraft:water".to_string(),
        pos: water_pos,
        delay: 5,
        priority: 0,
        extra: None,
    });
    stage(&srv, &mut chunk);
    // The mark makes the chunk `Decorated` until its 3x3 is resident: request the square.
    let mut square = Vec::new();
    for dx in -1..=1 {
        for dz in -1..=1 {
            square.push(ChunkPos::new(cp.x + dx, cp.z + dz));
        }
    }
    load_quiet(&mut srv, &square);
    srv.tick_until("marked chunk starts ticking", 4000, |s| {
        let world = &s.overworld().world;
        world.is_ticking(cp) && world.chunk(cp).is_some_and(|lc| lc.chunk.fluid_ticks.is_empty())
    });
    assert!(
        srv.server
            .overworld()
            .world_ticks
            .fluids
            .has_scheduled(water_pos, FluidKind::WATER),
        "the saved fluid tick never reached the level's queue on a quiet install"
    );
    assert_quiet(&srv);
    // Promotion replay ticks the marked fluid directly.
    srv.tick_n(30);
    let side = BlockPos::new(water_pos.x + 1, water_pos.y, water_pos.z);
    assert_eq!(
        srv.block_name(side),
        "minecraft:water",
        "the marked spring's water did not flow after the promotion replay"
    );
    assert_quiet(&srv);
}

/// A leaf placed next to a log carries a saved delay-1 distance update (`LeavesBlock.updateShape`,
/// `LeavesBlock`); on a quiet install it must run and settle the stored distance.
#[test]
fn a_saved_leaf_tick_runs_on_a_quiet_tick() {
    let mut srv = TestServer::new().expect("boot");
    let cp = far_chunk();
    let log_pos = BlockPos::new(cp.x * 16 + 8, 70, cp.z * 16 + 8);
    let leaf_pos = BlockPos::new(log_pos.x + 1, 70, log_pos.z);
    let log = Block::from_name("minecraft:oak_log").expect("oak_log").default_state();
    let leaf = Block::from_name("minecraft:oak_leaves").expect("oak_leaves").default_state();
    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
    chunk.set_block(log_pos, log);
    chunk.set_block(leaf_pos, leaf);
    chunk.block_ticks.push(SavedTick {
        name: "minecraft:oak_leaves".to_string(),
        pos: leaf_pos,
        // Vanilla schedules the retick at delay 1 (`LeavesBlock.updateShape`); a saved
        // tick is what a save mid-flight keeps, with its remaining delay.
        delay: 5,
        priority: 0,
        extra: None,
    });
    stage(&srv, &mut chunk);
    load_quiet(&mut srv, &[cp]);
    wait_resident(&mut srv, &[cp]);
    assert!(
        srv.server
            .overworld()
            .world_ticks
            .blocks
            .has_scheduled(leaf_pos, leaf.block()),
        "the saved leaf tick never reached the level's queue on a quiet install"
    );
    assert_quiet(&srv);
    srv.tick_n(10);
    let state = srv.server.overworld().world.block_state(leaf_pos);
    assert_eq!(
        state.property("distance"),
        Some("1"),
        "the saved leaf tick never ran: the leaf kept its stale distance"
    );
    assert_quiet(&srv);
}

/// A ring-only chunk can sit resident longer than all its saved delays. Saving
/// it in that window must keep the delays, and an eventual view request must
/// unpack the block and fluid ticks at their separate deadlines, not in a burst.
#[test]
fn halo_saved_ticks_keep_their_delays_until_promotion() {
    let mut srv = TestServer::new().expect("boot");
    let center = far_chunk();
    let cp = ChunkPos::new(center.x + 1, center.z);
    let at = |x: i32, z: i32| BlockPos::new(cp.x * 16 + x, 70, cp.z * 16 + z);
    let log = Block::from_name("minecraft:oak_log").expect("oak_log").default_state();
    let leaf = Block::from_name("minecraft:oak_leaves")
        .expect("oak_leaves")
        .default_state()
        .with_property("persistent", "true")
        .expect("persistent leaves");
    let leaf_pos = at(4, 4);
    let water_pos = at(10, 10);
    let below = BlockPos::new(water_pos.x, water_pos.y - 1, water_pos.z);
    let mut chunk = Chunk::new(cp, HeightRange::OVERWORLD);
    chunk.set_block(at(3, 4), log);
    chunk.set_block(leaf_pos, leaf);
    chunk.set_block(water_pos, water());
    // Shape replay tries to schedule this same leaf at delay one; the saved tick already owns its key.
    chunk.mark_post_processing(leaf_pos);
    chunk.block_ticks.push(SavedTick {
        name: leaf.block().name().to_string(),
        pos: leaf_pos,
        delay: 4,
        priority: 0,
        extra: None,
    });
    chunk.fluid_ticks.push(SavedTick {
        name: "minecraft:water".to_string(),
        pos: water_pos,
        delay: 7,
        priority: 0,
        extra: None,
    });
    stage(&srv, &mut chunk);
    let mut marked = Chunk::new(center, HeightRange::OVERWORLD);
    marked.mark_post_processing(BlockPos::new(center.x * 16 + 4, 70, center.z * 16 + 4));
    stage(&srv, &mut marked);
    load_quiet(&mut srv, &[center]);
    wait_resident(&mut srv, &[cp]);
    srv.tick_n(20);
    assert!(srv.server.overworld().world.is_halo(cp));

    let level = srv.server.overworld_mut();
    let live = at(6, 4);
    level.world_ticks.schedule_block(live, stone().block(), 20, 0, true);
    let saved_dir = level.world.dir.clone();
    let (done, written) = std::sync::mpsc::channel();
    assert!(level.world.save_chunk(cp, &level.world_ticks));
    level.world.io.after_writes(move || {
        let _ = done.send(());
    });
    written.recv_timeout(beichen_testkit::HANG_GUARD).expect("halo save completed");
    let saved = ChunkStore::open(&saved_dir, HeightRange::OVERWORLD)
        .expect("open saved chunk store")
        .load(cp)
        .expect("read halo")
        .expect("halo stored");
    assert_eq!(saved.block_ticks.first().map(|t| t.delay), Some(4), "block delay must not age in a halo");
    assert_eq!(saved.fluid_ticks.first().map(|t| t.delay), Some(7), "fluid delay must not age in a halo");
    assert_eq!(
        saved.block_ticks.get(1).map(|t| (t.pos, t.delay)),
        Some((live, 20)),
        "the save also packs live ticks after the dormant ticks"
    );

    let w = &mut srv.server.overworld_mut().world;
    w.request_load(cp);
    w.force_loaded.insert(cp);
    srv.tick_until("decorated halo promoted", 4000, |s| {
        let world = &s.overworld().world;
        world.is_ticking(cp) && world.chunk(cp).is_some_and(|lc| lc.chunk.block_ticks.is_empty())
    });
    let level = srv.server.overworld();
    assert!(level.world.is_ticking(cp));
    assert!(level.world_ticks.blocks.has_scheduled(leaf_pos, leaf.block()));
    assert!(level.world_ticks.fluids.has_scheduled(water_pos, FluidKind::WATER));
    assert_eq!(level.world.block_state(leaf_pos).property("distance"), Some("7"));
    assert_eq!(srv.block_name(below), "minecraft:air");
    srv.tick_n(2);
    assert_eq!(srv.server.overworld().world.block_state(leaf_pos).property("distance"), Some("7"));
    srv.tick();
    assert_eq!(srv.server.overworld().world.block_state(leaf_pos).property("distance"), Some("1"));
    assert_eq!(srv.block_name(below), "minecraft:air");
    srv.tick_n(2);
    assert_eq!(srv.block_name(below), "minecraft:air");
    srv.tick();
    assert_eq!(srv.block_name(below), "minecraft:water");
}
