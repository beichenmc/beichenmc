//! `LevelChunk.postProcessGeneration` (LevelChunk): the replay
//! that runs when a proto chunk is promoted to a full chunk.
//!
//! Worldgen only records the marks (`ProtoChunk.markPosForPostProcessing`,
//! `ProtoChunk`): `StructurePiece.placeBlock` for
//! `SHAPE_CHECK_BLOCKS`, the feature `markAboveForPostProcessing` /
//! `markPosForPostProcessing` calls, carvers, multiface spreads and the
//! `WorldGenRegion.setBlock` post-process position. The marks travel with
//! the chunk (`Chunk::post_processing`, persisted as `PostProcessing`), and
//! the replay runs here, once per chunk, when the chunk is promoted and its
//! neighbours are final — the port's equivalent of
//! `ChunkMap.prepareTickingChunk` (ChunkMap), gated in
//! `World::take_post_process_ready`.
//!
//! Both halves run: the marked fluids tick (`fluidState.tick` /
//! `LiquidBlock` ticks, LevelChunk) and every other mark takes
//! the neighbour-shape pass. The replay's fluid scheduling needs the
//! chunk's tick containers registered first — vanilla's
//! `registerTickContainerInLevel` runs at FULL (ChunkStatusTasks),
//! before `prepareTickingChunk`'s replay (ChunkMap).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};

use crate::access::LevelAccess;
use crate::blocks::dir;
use crate::blocks::update_shape;
use crate::update::flags;

/// `level.setBlock(blockPos, blockStateNew, 276)` (LevelChunk):
/// `UPDATE_INVISIBLE | UPDATE_KNOWN_SHAPE | UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS`.
/// No client update, no neighbour update and no shape cascade: the chunk
/// is sent after the replay, so clients see the settled state.
pub const POST_PROCESS_FLAGS: u32 =
    flags::UPDATE_INVISIBLE | flags::UPDATE_KNOWN_SHAPE | flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS;

/// Replay the marks of the chunk at `pos` (`LevelChunk.postProcessGeneration`):
/// sections in index order, each section's marks in insertion order, every
/// mark cleared once its section is done. Chunks that are not resident or
/// hold no marks are left alone.
pub fn post_process_generation(server: &mut impl LevelAccess, pos: ChunkPos) {
    #[cfg(feature = "fleet-profile")]
    let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::Postprocess);
    let Some(lc) = server.world().chunk(pos) else {
        return;
    };
    if !lc.chunk.has_post_processing() {
        return;
    }
    let min_section = lc.chunk.range.min_section();
    let section_count = lc.chunk.range.section_count();
    for section in 0..section_count {
        let section_y = min_section + section as i32;
        // Index loop over the live list: `postProcessingSection.iterator()`
        // (LevelChunk) sees marks appended while it runs.
        let mut index = 0;
        loop {
            let packed = match server.world().chunk(pos) {
                Some(lc) => lc.chunk.post_processing_section(section).get(index).copied(),
                None => None,
            };
            let Some(packed) = packed else { break };
            index += 1;
            let block_pos = unpack(pos, section_y, packed);
            // `BlockState blockState = this.getBlockState(blockPos)` (LevelChunk).
            let state = server.get_block(block_pos);
            // `FluidState fluidState = blockState.getFluidState(); if (!fluidState.isEmpty())
            // fluidState.tick(level, blockPos, blockState)` (LevelChunk). The
            // branch below keeps the pre-tick `blockState`, as vanilla does.
            if let Some(kind) = crate::fluid::FluidKind::of(state) {
                crate::fluid::tick(server, block_pos, state, kind);
            }
            if crate::fluid::is_liquid_block(state) {
                // `blockState.getBlock() instanceof LiquidBlock` → `blockState.tick(...)`
                // (LevelChunk): the liquid tick, not the shape pass.
                crate::fluid::liquid_block_tick(server, block_pos, state);
            } else {
                // `Block.updateFromNeighbourShapes` (Block) on the pre-tick state.
                let next = update_from_neighbour_shapes(server, block_pos, state);
                if next != state {
                    server.set_block(block_pos, next, POST_PROCESS_FLAGS);
                }
            }
        }
        if let Some(lc) = server.world_mut().chunk_mut(pos) {
            lc.chunk.take_post_processing(section);
        }
    }
}

/// `ProtoChunk.unpackOffsetCoordinates` (ProtoChunk): the
/// packed `dx | dy << 4 | dz << 8` offset inside the section at `section_y`.
fn unpack(chunk: ChunkPos, section_y: i32, packed: u16) -> BlockPos {
    let packed = packed as i32;
    BlockPos::new(
        chunk.x * 16 + (packed & 15),
        section_y * 16 + ((packed >> 4) & 15),
        chunk.z * 16 + ((packed >> 8) & 15),
    )
}

/// `Block.updateFromNeighbourShapes` (Block): `updateShape`
/// for each face in `BlockBehaviour.UPDATE_SHAPE_ORDER`
/// (BlockBehaviour), each time with the neighbour read from the
/// level at that moment. The cell itself is written by the caller.
pub(crate) fn update_from_neighbour_shapes(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
) -> BlockState {
    // `AirBlock` keeps the inherited `BlockBehaviour.updateShape`, which returns
    // `state` (BlockBehaviour; AirBlock has no override), so
    // the six neighbour dispatches cannot change air: skip them.
    if state.is_air() {
        return state;
    }
    let mut next = state;
    for d in dir::UPDATE_SHAPE_ORDER {
        let (dx, dy, dz) = dir::step(d);
        let neighbour = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let neighbour_state = server.get_block(neighbour);
        next = update_shape(server, pos, next, d, neighbour, neighbour_state);
    }
    next
}
