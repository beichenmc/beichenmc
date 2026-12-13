//! Promotion replay (`LevelChunk.postProcessGeneration`, LevelChunk).
//! Worldgen records the shape-check marks it places (`StructurePiece.placeBlock`
//! for `SHAPE_CHECK_BLOCKS`, StructurePiece); the replay runs
//! `Block.updateFromNeighbourShapes` over them when the chunk is promoted
//! (`ChunkMap.prepareTickingChunk`, ChunkMap).
//!
//! Coverage: an oak fence recorded as marked, placed with no arm next to a
//! solid stone-brick wall, gets `east=true` at promotion; the same fence
//! without a mark keeps its placement state; the replay consumes the marks.
//! A marked water source spreads into the air below (the liquid branch).

use beichen_testkit::{TestServer, IO_WAIT_TICKS};
use beichen_world::chunkio::IoResp;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::Chunk;

/// A chunk far from spawn; the fence and the wall sit inside it.
const CHUNK: ChunkPos = ChunkPos { x: 60, z: 60 };
const FENCE: BlockPos = BlockPos { x: 965, y: 70, z: 965 };
const WALL: BlockPos = BlockPos { x: 966, y: 70, z: 965 };

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// `ChunkMap.prepareTickingChunk` promotes a chunk only once its 3×3 is at
/// `FULL` (ChunkMap): install the eight neighbours of `center` as
/// resident chunks before the centre, so the centre's gate passes in the tick
/// that installs it.
fn install_ring(srv: &mut TestServer, center: ChunkPos) {
    for dx in -1..=1 {
        for dz in -1..=1 {
            if (dx, dz) == (0, 0) {
                continue;
            }
            let pos = ChunkPos::new(center.x + dx, center.z + dz);
            srv.server.overworld_mut().world.on_io_resp(IoResp::Loaded {
                sky_top: None,
                pos,
                chunk: Some(Chunk::new(pos, HeightRange::OVERWORLD)),
                error: None,
            });
        }
    }
}

/// Install a freshly generated chunk holding the fence and the wall, with the
/// fence optionally marked, then run one tick (the chunk IO phase promotes it).
/// Returns the fence state after promotion and whether marks remain.
fn promote(marked: bool) -> (BlockState, bool) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    install_ring(&mut srv, CHUNK);
    let mut chunk = Chunk::new(CHUNK, HeightRange::OVERWORLD);
    chunk.set_block(FENCE, named("minecraft:oak_fence"));
    chunk.set_block(WALL, named("minecraft:stone_bricks"));
    if marked {
        chunk.mark_post_processing(FENCE);
    }
    srv.server.overworld_mut().world.on_io_resp(IoResp::Loaded {
        sky_top: None,
        pos: CHUNK,
        chunk: Some(chunk),
        error: None,
    });
    // The promotion walk is paced by a wall-clock share of the tick (`IoBudget`, `state.rs`): under load one tick can
    // end before the centre is reached, so the test ticks until the chunk is promoted (ticking, marks replayed).
    srv.tick_until("the centre chunk is promoted and its marks replayed", IO_WAIT_TICKS, |s| {
        let world = &s.overworld().world;
        world.is_ticking(CHUNK) && world.chunk(CHUNK).is_some_and(|lc| !lc.chunk.has_post_processing())
    });
    let world = &srv.server.overworld().world;
    let remaining = world
        .chunk(CHUNK)
        .expect("chunk stays resident")
        .chunk
        .has_post_processing();
    (world.block_state(FENCE), remaining)
}

#[test]
fn marked_fence_gets_arm_flags_from_neighbour_shapes_on_promotion() {
    let (fence, remaining) = promote(true);
    assert_eq!(fence.property("east"), Some("true"), "east arm from the stone-brick wall");
    assert_eq!(fence.property("north"), Some("false"));
    assert_eq!(fence.property("south"), Some("false"));
    assert_eq!(fence.property("west"), Some("false"));
    assert!(!remaining, "the replay consumes the marks");
}

#[test]
fn unmarked_fence_keeps_its_placement_state() {
    let (fence, remaining) = promote(false);
    assert_eq!(fence.property("east"), Some("false"), "no mark, no shape replay");
    assert!(!remaining);
}

/// A marked water source above air: the fluid branch of the replay
/// (`LevelChunk.postProcessGeneration`, LevelChunk) ticks it, and
/// `FlowingFluid.spread` (FlowingFluid) fills the air below with
/// flowing water. The source itself is not rewritten.
#[test]
fn marked_water_source_spreads_into_air_below_on_promotion() {
    const WATER_CHUNK: ChunkPos = ChunkPos { x: 60, z: 60 };
    const SOURCE: BlockPos = BlockPos { x: 965, y: 100, z: 968 };
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    install_ring(&mut srv, WATER_CHUNK);
    let mut chunk = Chunk::new(WATER_CHUNK, HeightRange::OVERWORLD);
    chunk.set_block(SOURCE, named("minecraft:water"));
    chunk.mark_post_processing(SOURCE);
    srv.server.overworld_mut().world.on_io_resp(IoResp::Loaded {
        sky_top: None,
        pos: WATER_CHUNK,
        chunk: Some(chunk),
        error: None,
    });
    // The promotion walk is paced by a wall-clock share of the tick (`IoBudget`): tick until the marks are replayed.
    srv.tick_until("the water chunk is promoted and its marks replayed", IO_WAIT_TICKS, |s| {
        let world = &s.overworld().world;
        world.is_ticking(WATER_CHUNK) && world.chunk(WATER_CHUNK).is_some_and(|lc| !lc.chunk.has_post_processing())
    });
    let world = &srv.server.overworld().world;
    let below = BlockPos::new(SOURCE.x, SOURCE.y - 1, SOURCE.z);
    let source = world.block_state(SOURCE);
    let spread = world.block_state(below);
    assert_eq!(source.property("level"), Some("0"), "the source stays a source");
    assert_eq!(spread.block().name(), "minecraft:water", "air below takes water");
    assert_ne!(spread.property("level"), Some("0"), "the spread is flowing, not a source");
    assert!(!world.chunk(WATER_CHUNK).expect("resident").chunk.has_post_processing());
}

/// A torch on a fence post survives the shape replay: `BaseTorchBlock.canSurvive`
/// is `Block.canSupportCenter` = `SupportType.CENTER` (`BaseTorchBlock`,
/// `Block`), and a fence post covers the 2×2 px centre column of
/// its UP face (`SupportType`) while its FULL `sturdy` bits are 0.
/// Both halves matter: the torch must classify as `Kind::Torch` (not the
/// `BelowSturdy` FULL-sturdy default) and `support_center_down` must read the
/// CENTER bit. This is the stronghold library case: 12 torches on fence tops
/// that vanilla keeps.
#[test]
fn marked_torch_on_a_fence_post_survives_the_shape_replay() {
    const C: ChunkPos = ChunkPos { x: 61, z: 61 };
    let fence = BlockPos::new(C.x * 16 + 3, 70, C.z * 16 + 3);
    let torch = BlockPos::new(fence.x, 71, fence.z);
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    install_ring(&mut srv, C);
    let mut chunk = Chunk::new(C, HeightRange::OVERWORLD);
    let mut fence_state = named("minecraft:oak_fence");
    for side in ["east", "north", "south", "west"] {
        fence_state = fence_state.with_property(side, "false").expect(side);
    }
    chunk.set_block(fence, fence_state);
    chunk.set_block(torch, named("minecraft:torch"));
    chunk.mark_post_processing(torch);
    srv.server.overworld_mut().world.on_io_resp(IoResp::Loaded {
        sky_top: None,
        pos: C,
        chunk: Some(chunk),
        error: None,
    });
    // The promotion walk is paced by a wall-clock share of the tick (`IoBudget`): tick until the marks are replayed.
    srv.tick_until("the torch chunk is promoted and its marks replayed", IO_WAIT_TICKS, |s| {
        let world = &s.overworld().world;
        world.is_ticking(C) && world.chunk(C).is_some_and(|lc| !lc.chunk.has_post_processing())
    });
    let world = &srv.server.overworld().world;
    assert_eq!(
        world.block_state(torch).block().name(),
        "minecraft:torch",
        "a torch on a fence post keeps its support (CENTER), it does not pop"
    );
    assert!(!world.chunk(C).expect("resident").chunk.has_post_processing());
}
