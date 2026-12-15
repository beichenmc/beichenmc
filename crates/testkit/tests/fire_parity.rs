//! Fire rules against vanilla 26.3, on the live overworld:
//! - soul fire survives on its soul base alone (`SoulFireBlock.canSurvive`, `SoulFireBlock`);
//! - soul fire placed where it cannot survive pops at once (`BaseFireBlock.onPlace`, `BaseFireBlock`);
//! - the scaffold placement state has no bottom at distance 0 (`ScaffoldingBlock.isBottom`, `ScaffoldingBlock`);
//! - the infiniburn tag is the dimension's own (`FireBlock`): the End adds bedrock to the overworld set.

use std::path::{Path, PathBuf};

use beichen_server::level::LevelId;
use beichen_testkit::{TestServer, IO_WAIT_TICKS};
use beichen_world::access::LevelAccess;
use beichen_world::blocks::misc;
use beichen_world::dimension::DimensionSpec;
use beichen_world::fire;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_data::tags;
use mc_protocol::Identifier;

fn state(name: &str) -> BlockState {
    Block::from_name(name).unwrap_or_else(|| panic!("{name} exists")).default_state()
}

#[test]
fn soul_fire_survives_on_a_soul_base_only() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 1 201 0 minecraft:oak_planks");
    let soul = state("minecraft:soul_fire");
    let pos = BlockPos::new(0, 201, 0);

    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    assert!(!fire::can_survive(&ctx, soul, pos), "soul fire on stone, beside planks, does not survive");

    srv.cmd("setblock 0 200 0 minecraft:soul_sand");
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    assert!(fire::can_survive(&ctx, soul, pos), "soul fire on soul sand survives");
}

#[test]
fn soul_fire_placed_without_a_soul_base_pops_at_once() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:soul_fire");
    assert_eq!(srv.block_name(BlockPos::new(0, 201, 0)), "minecraft:air", "unsupported soul fire is removed");
}

#[test]
fn a_scaffold_at_distance_zero_is_never_a_bottom() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("setblock 0 200 0 minecraft:stone");
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    let pos = BlockPos::new(0, 201, 0);
    // `ScaffoldingBlock.getStateForPlacement` → `isBottom(level, pos, distance)` with distance 0 (sturdy below).
    let placed = misc::scaffold_place(&ctx, state("minecraft:scaffolding"), pos);
    assert_eq!(placed.property("distance"), Some("0"), "a scaffold on a sturdy block is at distance 0");
    assert_eq!(placed.property("bottom"), Some("false"), "distance 0 is not a bottom");
}

#[test]
fn infiniburn_is_the_dimension_tag_and_the_end_adds_bedrock() {
    let overworld = DimensionSpec::for_dimension("minecraft:overworld");
    let end = DimensionSpec::for_dimension("minecraft:the_end");
    let bedrock = state("minecraft:bedrock").block().0;
    let netherrack = state("minecraft:netherrack").block().0;
    assert_eq!(overworld.infiniburn_tag, "infiniburn_overworld");
    assert_eq!(end.infiniburn_tag, "infiniburn_end");
    assert!(tags::block_contains(overworld.infiniburn_tag, netherrack));
    assert!(!tags::block_contains(overworld.infiniburn_tag, bedrock), "bedrock is not infiniburn in the overworld");
    assert!(tags::block_contains(end.infiniburn_tag, bedrock), "bedrock is infiniburn in the End");
    assert!(tags::block_contains(end.infiniburn_tag, netherrack), "the End keeps the overworld set");
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

/// `FireBlock.tick` reads `dimensionType().infiniburn()` (`FireBlock`): on bedrock the End's fire does not go
/// out, the overworld's does. An age-5 fire with no flammable neighbour and no rain is removed by the age > 3 branch
/// (`FireBlock`) only where bedrock is not infiniburn.
#[test]
fn fire_on_bedrock_burns_out_in_the_overworld_but_not_in_the_end() {
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures_dir()).expect("boot cross-level server");
    let end = LevelId(2);
    assert_eq!(srv.server.level(end).dimension, Identifier::new("minecraft", "the_end"));
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("gamerule fire_spread_radius_around_player -1");
    let chunk = ChunkPos::new(0, 0);
    srv.cmd("execute in minecraft:the_end run forceload add 0 0 15 15");
    srv.tick_until("the end chunk is resident", IO_WAIT_TICKS, move |s| s.level(end).world.chunks.contains_key(&chunk));
    let pos = BlockPos::new(0, 201, 0);
    for prefix in ["", "execute in minecraft:the_end run "] {
        srv.cmd(&format!("{prefix}setblock 0 200 0 minecraft:bedrock"));
        srv.cmd(&format!("{prefix}setblock 0 201 0 minecraft:fire[age=5]"));
    }

    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    let state = ctx.get_block(pos);
    assert_eq!(state.block().name(), "minecraft:fire", "the overworld fire is placed");
    fire::tick(&mut ctx, pos, state);
    assert_eq!(ctx.get_block(pos).block().name(), "minecraft:air", "overworld bedrock is not infiniburn: the fire goes out");

    let mut ctx = srv.server.level_ctx(end);
    let state = ctx.get_block(pos);
    assert_eq!(state.block().name(), "minecraft:fire", "the End fire is placed");
    fire::tick(&mut ctx, pos, state);
    assert_eq!(ctx.get_block(pos).block().name(), "minecraft:fire", "End bedrock is infiniburn: the fire stays");
}

/// `ScaffoldingBlock.onPlace` schedules tick 1 on every write (`ScaffoldingBlock`), the same block included:
/// `LevelChunk.setBlockState` skips only an identical state and gates `onPlace` on flag 512 alone
/// (`LevelChunk`). A scaffold rewritten in place (its own tick changes the distance) re-arms its tick.
#[test]
fn a_scaffold_rewritten_in_place_schedules_its_own_tick() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:scaffolding");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let scaffold = state("minecraft:scaffolding");
    let rewritten = scaffold.with_property("distance", "3").expect("distance is a scaffold property");
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    let _ = ctx.set_block(pos, rewritten, beichen_world::update::flags::UPDATE_CLIENTS);
    assert!(beichen_world::access::ShapeContext::has_scheduled_block_tick(&ctx, pos, scaffold.block()), "the rewrite schedules the scaffold's tick");
}

/// `ScaffoldingBlock` declares `onPlace` and `updateShape` only (`ScaffoldingBlock`): a neighbour change
/// reaches no scheduling code, so a settled scaffold keeps no pending tick. A neighbour change must not re-arm it.
#[test]
fn a_neighbour_change_does_not_reschedule_a_scaffold() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:scaffolding");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let scaffold = state("minecraft:scaffolding");
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    assert!(!beichen_world::access::ShapeContext::has_scheduled_block_tick(&ctx, pos, scaffold.block()), "the settled scaffold has no tick");
    beichen_world::neighbor::neighbor_changed(&mut ctx, pos, BlockPos::new(1, 201, 0), Block::from_name("minecraft:stone").expect("stone"));
    assert!(!beichen_world::access::ShapeContext::has_scheduled_block_tick(&ctx, pos, scaffold.block()), "a neighbour change schedules nothing");
}

/// `LeavesBlock.updateShape` (`LeavesBlock`): `distanceFromNeighbor` is not capped at 7, so a stone
/// neighbour (distance 7) gives 8, which never equals the stored 7: the leaf schedules its delay-1 tick. A capped 7
/// compared equal to the stored 7 and skipped the tick. The leaf is persistent so no random tick can decay it.
#[test]
fn a_leaf_reschedules_when_a_stone_neighbour_appears() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    let pos = BlockPos::new(0, 201, 0);
    let leaf = state("minecraft:oak_leaves");
    srv.cmd("setblock 0 201 0 minecraft:oak_leaves[persistent=true]");
    srv.tick_n(2);
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    assert!(!beichen_world::access::ShapeContext::has_scheduled_block_tick(&ctx, pos, leaf.block()), "the settled leaf has no tick");
    srv.cmd("setblock 1 201 0 minecraft:stone");
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    assert!(beichen_world::access::ShapeContext::has_scheduled_block_tick(&ctx, pos, leaf.block()), "a neighbour at distance 7 reschedules the leaf");
}

/// `LeavesBlock.getOptionalDistanceAt` (`LeavesBlock`): `hasProperty(DISTANCE)` compares Property references
/// (`StateHolder.valueIndex`), and a scaffold's `distance` is `STABILITY_DISTANCE`, another object. A leaf beside a
/// distance-5 scaffold reads that neighbour as 7, so its distance stays 7 and it is unchanged.
#[test]
fn a_scaffold_neighbour_does_not_set_leaf_distance() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    let pos = BlockPos::new(0, 201, 0);
    srv.cmd("setblock 0 201 0 minecraft:oak_leaves[persistent=true]");
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    let scaffold = state("minecraft:scaffolding").with_property("distance", "5").expect("distance is a scaffold property");
    let _ = ctx.set_block(BlockPos::new(1, 201, 0), scaffold, beichen_world::update::flags::UPDATE_CLIENTS);
    let leaf = ctx.get_block(pos);
    let next = beichen_world::blocks::leaves::leaf_distance(&ctx, leaf, pos);
    assert!(next == leaf, "the scaffold's distance 5 is not a leaf distance: the leaf stays at 7");
}

/// `ScaffoldingBlock.getDistance` (`ScaffoldingBlock`): a scaffold below gives its own distance, so a
/// scaffold at distance 3 supports a scaffold above it at 3, not 0 (only a face-sturdy support gives 0).
#[test]
fn a_scaffold_on_a_scaffold_takes_its_distance() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("setblock 0 200 0 minecraft:scaffolding[distance=3]");
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    assert_eq!(misc::scaffold_distance_for(&ctx, BlockPos::new(0, 201, 0)), 3, "the scaffold below gives distance 3");
}

/// `ScaffoldingBlock.tick` (`ScaffoldingBlock`, `tick`): a distance-7 scaffold that stays at 7 calls
/// `FallingBlockEntity.fall` at once. Unlike `FallingBlock.tick` it does not check the cell below for `isFree`, so
/// a scaffold over oak leaves (not free, not sturdy) still falls.
#[test]
fn a_bottom_scaffold_at_distance_seven_falls_over_a_cell_that_is_not_free() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("setblock 0 200 0 minecraft:oak_leaves[persistent=true]");
    srv.cmd("setblock 0 201 0 minecraft:scaffolding");
    let pos = BlockPos::new(0, 201, 0);
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    let falling = state("minecraft:scaffolding").with_property("distance", "7").expect("distance is a scaffold property");
    misc::scaffold_tick(&mut ctx, pos, falling);
    assert_eq!(ctx.get_block(pos).block().name(), "minecraft:air", "the distance-7 scaffold falls without a free cell below");
}
