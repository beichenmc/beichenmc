//! The light engine's parked-layer, eviction and `hasSkyLight` rules, observed through the server.
//!
//! Vanilla anchors:
//! - `LayerLightSectionStorage` keeps the stored layers of a section whose state stays above 0 in
//!   the global `updatingSectionData` map, so a border section of a still-loaded neighbour keeps its
//!   light across an unload (`LayerLightSectionStorage`); a reloaded chunk adopts
//!   its queued rows again (`SerializableChunkData`).
//! - `ChunkMap.updateChunkStatus(pos, true)` reaches the light engine before the chunk leaves the map
//!   (`ThreadedLevelLightEngine`).
//! - `ChunkMap` gives the light engine `dimensionType().hasSkyLight()` (`ChunkMap`). Without
//!   it the sky half is the dummy listener: it reads 0, and light packets carry no sky bits
//!   (`LevelLightEngine`, `ClientboundLightUpdatePacketData`).
//!
//! Residency: a forced chunk's ticket holds every chunk within radius 2 (level 31 + 2 <= 33), so the
//! lamp chunk (11,10) is held by the forced chunk (13,10) and the border chunk (10,10), at radius 3,
//! is held by nothing: it unloads on its own (`World::tick`, 200 unviewed ticks).

use beichen_server::gameplay::spawning::light_at_of;
use beichen_server::level::LevelId;
use beichen_server::world::light_glue::light_update_data;
use beichen_testkit::{TestServer, IO_WAIT_TICKS};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::light::LightData;

const OVERWORLD: LevelId = LevelId(0);
const NETHER: LevelId = LevelId(1);
/// The lamp's y: open air above the platform and the generated terrain.
const LAMP_Y: i32 = 210;

fn left() -> ChunkPos {
    ChunkPos::new(10, 10)
}

fn right() -> ChunkPos {
    ChunkPos::new(11, 10)
}

/// Force-loads chunk (13,10): its ticket level reaches (11,10) at radius 2 and not (10,10) at radius 3.
const HOLDER: ChunkPos = ChunkPos::new(13, 10);

fn lamp() -> BlockPos {
    BlockPos::new(176, LAMP_Y, 168)
}

fn border() -> BlockPos {
    BlockPos::new(175, LAMP_Y, 168)
}

fn glowstone() -> mc_data::block::BlockState {
    mc_data::block::Block::from_name("minecraft:glowstone").unwrap().default_state()
}

fn air() -> mc_data::block::BlockState {
    mc_data::block::Block::from_name("minecraft:air").unwrap().default_state()
}

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn settle(srv: &mut TestServer, ticks: u32) {
    for _ in 0..ticks {
        srv.tick();
    }
}

fn resident(srv: &mut TestServer, level: LevelId, pos: ChunkPos) {
    srv.tick_until("the chunk is resident", IO_WAIT_TICKS, |s| {
        s.level(level).world.chunks.contains_key(&pos)
    });
}

fn evicted(srv: &mut TestServer, level: LevelId, pos: ChunkPos) {
    srv.tick_until("the chunk is evicted", IO_WAIT_TICKS, |s| {
        !s.level(level).world.chunks.contains_key(&pos)
    });
}

fn block_light(srv: &TestServer, level: LevelId, pos: BlockPos) -> i32 {
    light_at_of(&srv.server.level(level).world, pos, false)
}

/// The holder and the lamp chunk resident, the lamp placed and its light settled at the border
/// chunk's edge (14, one step below glowstone's 15). The border chunk is loaded last, so it holds
/// nothing but its own unviewed timer.
fn lit_pair(srv: &mut TestServer) {
    let out = srv.cmd("forceload add 208 160 223 175");
    assert!(!out.contains("Failed") && !out.contains("Unknown"), "forceload: {out}");
    srv.server.overworld_mut().world.request_load(HOLDER);
    srv.server.overworld_mut().world.request_load(right());
    resident(srv, OVERWORLD, HOLDER);
    resident(srv, OVERWORLD, right());
    load_left(srv);
    assert!(srv.server.overworld_mut().world.set_block(lamp(), glowstone()), "the lamp must land");
    srv.tick_until("the lamp lights the border", IO_WAIT_TICKS, |s| {
        light_at_of(&s.level(OVERWORLD).world, border(), false) == 14
    });
}

fn load_left(srv: &mut TestServer) {
    srv.server.overworld_mut().world.request_load(left());
    resident(srv, OVERWORLD, left());
}

/// The border chunk is unviewed and held by nothing, so it unloads on its own; the lamp's light
/// stays parked with it.
fn unload_left(srv: &mut TestServer) {
    evicted(srv, OVERWORLD, left());
}

/// A flat Nether room: stone floor at y=100, air above, a lamp at (8,110,8), one chunk force-loaded.
fn nether_room(srv: &mut TestServer) {
    let out = srv.cmd("execute in minecraft:the_nether run forceload add 0 0 15 15");
    assert!(!out.contains("Failed") && !out.contains("Unknown"), "forceload: {out}");
    resident(srv, NETHER, ChunkPos::new(0, 0));
    for cmd in [
        "execute in minecraft:the_nether run fill 0 100 0 15 100 15 minecraft:stone",
        "execute in minecraft:the_nether run fill 0 101 0 15 116 15 minecraft:air",
        "execute in minecraft:the_nether run setblock 8 110 8 minecraft:glowstone",
    ] {
        let out = srv.cmd(cmd);
        assert!(!out.contains("Failed") && !out.contains("Unknown"), "nether room: {cmd} -> {out}");
    }
    settle(srv, 10);
}

/// A border section's parked layer survives its chunk's unload and is read back when the chunk
/// reloads: `unload_chunk` moves the chunk's rows into `deferred`, and the reloaded chunk's empty
/// slots must still reach them (`initialize_chunk` adopts queued rows, `stored_layer` reads them).
/// Without that, the reloaded border reads 0 although the neighbour's lamp still lights it.
#[test]
fn a_parked_border_layer_is_read_after_its_chunk_reloads() {
    let mut srv = boot();
    lit_pair(&mut srv);
    unload_left(&mut srv);
    load_left(&mut srv);
    settle(&mut srv, 10);
    assert_eq!(
        block_light(&srv, OVERWORLD, border()),
        14,
        "the reloaded chunk adopts the border layer its neighbour's lamp lit"
    );
}

/// `updateChunkStatus(pos, true)` reaches the light engine before the chunk leaves the map: after
/// the eviction the engine holds no work for the evicted column, so a lamp that goes out in the
/// neighbour raises no light update for it and never resurrects it.
#[test]
fn the_server_eviction_notifies_the_engine_before_the_chunk_leaves() {
    let mut srv = boot();
    lit_pair(&mut srv);
    unload_left(&mut srv);
    assert!(srv.server.overworld_mut().world.set_block(lamp(), air()), "the lamp must go out");
    settle(&mut srv, 20);
    assert!(
        !srv.server.overworld().world.chunks.contains_key(&left()),
        "the evicted chunk stays out of the map while its neighbour changes"
    );
    assert_eq!(block_light(&srv, OVERWORLD, lamp()), 0, "the neighbour's own cell reads the removed lamp");
    let dirty = srv.server.overworld_mut().world.tick_light();
    for d in dirty {
        let (sx, sz) = (mc_world::light::engine::sec_x(d.node), mc_world::light::engine::sec_z(d.node));
        assert!(
            (sx, sz) != (left().x, left().z),
            "no light update may target the evicted column (section {sx},{sz})"
        );
    }
}

/// A Nether chunk has no sky engine, so its light packets carry no sky bits, and its block light
/// still rides the packet (`prepareSectionData` reads the dummy listener for SKY only).
#[test]
fn the_nethers_light_packets_carry_no_sky_bits() {
    let mut srv = boot();
    nether_room(&mut srv);
    let world = &srv.server.level(NETHER).world;
    assert!(!world.has_sky_light(), "the Nether's dimension type has no skylight");
    let data = light_update_data(world, ChunkPos::new(0, 0), u64::MAX, u64::MAX).expect("resident chunk");
    assert!(data.sky_y_mask.0.is_empty(), "no sky mask bits");
    assert!(data.empty_sky_y_mask.0.is_empty(), "no empty-sky mask bits");
    assert!(data.sky_updates.is_empty(), "no sky arrays");
    assert!(!data.block_y_mask.0.is_empty(), "the lamp's block light still goes out");
}

/// The Nether's sky light reads 0 everywhere, even in a chunk whose sky slots are unlit (the
/// unlit fallback alone would read 15 above the room).
#[test]
fn the_nethers_sky_light_reads_zero() {
    let mut srv = boot();
    nether_room(&mut srv);
    let world = &srv.server.level(NETHER).world;
    assert_eq!(light_at_of(world, BlockPos::new(8, 120, 8), true), 0, "no sky engine reads 0");
    assert_eq!(light_at_of(world, BlockPos::new(8, 111, 8), false), 14, "block light beside the lamp");
}

/// Stale `SkyLight` rows in a Nether chunk (a world written before the dimension gate) are masked:
/// the packet ignores them and the sky read stays 0.
#[test]
fn a_nether_chunk_masks_stale_sky_rows_on_the_wire() {
    let mut srv = boot();
    nether_room(&mut srv);
    let cp = ChunkPos::new(0, 0);
    {
        let lc = srv.server.level_mut(NETHER).world.chunk_mut(cp).expect("resident chunk");
        for light in lc.chunk.light.iter_mut() {
            light.sky = LightData::Filled(15);
        }
    }
    let world = &srv.server.level(NETHER).world;
    let data = light_update_data(world, cp, u64::MAX, u64::MAX).expect("resident chunk");
    assert!(data.sky_y_mask.0.is_empty(), "stale sky rows raise no mask bit");
    assert!(data.empty_sky_y_mask.0.is_empty(), "stale sky rows raise no empty bit");
    assert!(data.sky_updates.is_empty(), "stale sky rows send no arrays");
    assert_eq!(light_at_of(world, BlockPos::new(8, 120, 8), true), 0, "the sky read stays 0");
}

/// Removing the lamp after the neighbour reloaded settles the reloaded border to the fresh value:
/// the removal propagates into the adopted layer rather than leaving the parked one behind.
#[test]
fn a_block_edit_beside_a_reloaded_chunk_settles_to_the_fresh_light() {
    let mut srv = boot();
    lit_pair(&mut srv);
    unload_left(&mut srv);
    load_left(&mut srv);
    settle(&mut srv, 10);
    assert_eq!(block_light(&srv, OVERWORLD, border()), 14, "precondition: the reloaded border is lit");
    assert!(srv.server.overworld_mut().world.set_block(lamp(), air()), "the lamp must go out");
    srv.tick_until("the removal reaches the reloaded border", IO_WAIT_TICKS, |s| {
        light_at_of(&s.level(OVERWORLD).world, border(), false) == 0
    });
    settle(&mut srv, 10);
    assert_eq!(block_light(&srv, OVERWORLD, border()), 0, "the border goes dark with the lamp");
    assert_eq!(
        block_light(&srv, OVERWORLD, BlockPos::new(177, LAMP_Y, 168)),
        0,
        "the neighbour's cells go dark too"
    );
}

/// The sky column under a glass roof reads 15. Vanilla `TransparentBlock` overrides `propagatesSkylightDown` to true
/// (TransparentBlock) and glass is not `canOcclude`, so `ChunkSkyLightSources.isEdgeOccluded`
/// (ChunkSkyLightSources) passes the source straight through it. Tinted glass is the one glass that does
/// not pass it (TintedGlassBlock), so it casts a shadow and the cell under it reads below 15.
#[test]
fn sky_light_passes_straight_through_a_glass_roof() {
    let mut srv = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    srv.cmd("setblock 0 205 0 minecraft:glass");
    srv.cmd("setblock 2 205 0 minecraft:tinted_glass");
    settle(&mut srv, 6);
    let world = &srv.server.overworld_mut().world;
    assert_eq!(light_at_of(world, BlockPos::new(0, 204, 0), true), 15, "under glass");
    assert_eq!(light_at_of(world, BlockPos::new(0, 205, 0), true), 15, "the glass itself");
    assert!(light_at_of(world, BlockPos::new(2, 204, 0), true) < 15, "under tinted glass");
}
