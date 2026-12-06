//! Facing of wall-mounted heads and hanging signs when they are placed, the rules the placement harness
//! (`tools/parity/test_place_parity.py`, `parity-probe place`) checks against vanilla:
//! - `WallSkullBlock.getStateForPlacement` (`WallSkullBlock`): the first horizontal nearest looking direction
//!   whose neighbour cannot be replaced makes the head face away from it; every neighbour replaceable refuses it;
//! - `WallHangingSignBlock.getStateForPlacement` (`WallHangingSignBlock`) with `canPlace` and
//!   `canAttachTo`: a hanging wall sign hangs from a sturdy side, not from a slab's side.

use beichen_testkit::TestServer;
use beichen_world::blocks::{dir, place, state_for_placement, PlaceContext};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn set(srv: &mut TestServer, pos: BlockPos, name: &str) {
    let state = Block::from_name(name).expect(name).default_state();
    srv.server.overworld_mut().world.set_block(pos, state);
}

/// A click on `clicked`'s `face`; the placed cell is `pos`, the player looks along `yaw` (pitch level).
fn click(pos: BlockPos, clicked: BlockPos, face: u8, yaw: f32, item: &str, block: &str) -> PlaceContext {
    PlaceContext {
        pos,
        clicked_pos: clicked,
        replacing_clicked: false,
        clicked_face: face,
        cursor: (0.5, 0.5, 0.5),
        yaw,
        x_rot: 0.0,
        item: Item::from_name(item).expect(item),
        block: Block::from_name(block).expect(block),
        secondary_use: false,
    }
}

fn facing_of(state: Option<BlockState>) -> Option<&'static str> {
    state.and_then(|s| s.property("facing")).map(|v| match v {
        "north" => "north",
        "south" => "south",
        "east" => "east",
        "west" => "west",
        other => panic!("unexpected facing {other}"),
    })
}

// The head goes east of a stone block. Looking north (yaw 180) the nearest horizontal direction is north, then the clicked
// face's opposite (west, where the stone is) moves to the front: the stone there is not replaceable, so the head faces east.
#[test]
fn wall_head_faces_away_from_the_nearest_side_that_is_not_replaceable() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 201, 0);
    set(&mut srv, stone, "minecraft:stone");
    let pos = BlockPos::new(1, 201, 0);
    let ctx = click(pos, stone, dir::EAST, 180.0, "minecraft:zombie_head", "minecraft:zombie_wall_head");
    let level = srv.server.level_ctx(srv.server.overworld().id);
    let state = place::wall_skull_place(&level, ctx.block.default_state(), &ctx);
    assert_eq!(facing_of(state), Some("east"), "the head turns its face away from the stone to its west");
}

// The west side is air (replaceable), so the next nearest side, north, decides: stone there makes the head face south.
#[test]
fn wall_head_turns_to_the_next_side_when_the_nearest_is_replaceable() {
    let mut srv = boot();
    set(&mut srv, BlockPos::new(1, 201, -1), "minecraft:stone");
    let stone = BlockPos::new(0, 201, 0);
    let pos = BlockPos::new(1, 201, 0);
    let ctx = click(pos, stone, dir::EAST, 180.0, "minecraft:zombie_head", "minecraft:zombie_wall_head");
    let level = srv.server.level_ctx(srv.server.overworld().id);
    let state = place::wall_skull_place(&level, ctx.block.default_state(), &ctx);
    assert_eq!(facing_of(state), Some("south"), "west is air, so the head takes the stone to its north");
}

#[test]
fn wall_head_is_refused_when_every_horizontal_neighbour_is_replaceable() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 201, 0);
    let pos = BlockPos::new(1, 201, 0);
    let ctx = click(pos, stone, dir::EAST, 180.0, "minecraft:zombie_head", "minecraft:zombie_wall_head");
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert_eq!(place::wall_skull_place(&level, ctx.block.default_state(), &ctx), None);
}

// Both sides of the sign are a bottom slab: its side is not a full face, so `canAttachTo` fails on both sides.
#[test]
fn hanging_wall_sign_does_not_hang_from_a_slab_side() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 201, 0);
    set(&mut srv, BlockPos::new(1, 201, 0), "minecraft:oak_slab");
    set(&mut srv, BlockPos::new(-1, 201, 0), "minecraft:oak_slab");
    let ctx = click(pos, BlockPos::new(0, 200, 0), dir::UP, 0.0, "minecraft:mangrove_hanging_sign", "minecraft:mangrove_wall_hanging_sign");
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert_eq!(place::wall_hanging_sign_place(&level, ctx.block.default_state(), &ctx), None);
}

// A stone block on the east side is a full sturdy face. Looking south (yaw 0) the first horizontal direction is south,
// so the sign faces north, its clockwise side (east) being the stone.
#[test]
fn hanging_wall_sign_hangs_from_a_stone_side() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 201, 0);
    set(&mut srv, BlockPos::new(1, 201, 0), "minecraft:stone");
    let ctx = click(pos, BlockPos::new(0, 200, 0), dir::UP, 0.0, "minecraft:mangrove_hanging_sign", "minecraft:mangrove_wall_hanging_sign");
    let level = srv.server.level_ctx(srv.server.overworld().id);
    let state = place::wall_hanging_sign_place(&level, ctx.block.default_state(), &ctx);
    assert_eq!(facing_of(state), Some("north"));
}

// `GrindstoneBlock.canSurvive` is `true` (`GrindstoneBlock`). A wall grindstone facing north is supported by the
// cell to its south; with that cell air (a copper torch placed there would be no support either) it still survives.
// Before the fix the shared face-attached rule popped it, and the placement harness saw the grindstone destroyed beside a torch.
#[test]
fn wall_grindstone_survives_without_its_support() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 201, -1);
    let state = Block::from_name("minecraft:grindstone")
        .expect("grindstone")
        .default_state()
        .with_property("face", "wall")
        .expect("face")
        .with_property("facing", "north")
        .expect("facing");
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(beichen_world::blocks::can_survive_state(&level, state, pos));
}

fn set_state(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn with(block: &str, props: &[(&str, &str)]) -> BlockState {
    props.iter().fold(Block::from_name(block).expect(block).default_state(), |s, (k, v)| {
        s.with_property(k, v).expect(k)
    })
}

// `StandingSignBlock.canSurvive` (`StandingSignBlock`): the block below must be solid. Before the fix every
// standing sign survived, so a sign next to a support it could not stand on won the placement over the wall sign.
#[test]
fn standing_sign_needs_a_solid_block_below() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 210, 0);
    let sign = with("minecraft:oak_sign", &[("rotation", "0"), ("waterlogged", "false")]);
    set_state(&mut srv, BlockPos::new(0, 209, 0), BlockState::AIR);
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(!beichen_world::blocks::can_survive_state(&level, sign, pos));
    set_state(&mut srv, BlockPos::new(0, 209, 0), Block::from_name("minecraft:stone").unwrap().default_state());
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(beichen_world::blocks::can_survive_state(&level, sign, pos));
}

// `WallSignBlock.canSurvive` (`WallSignBlock`): the block behind the sign (opposite FACING) must be solid.
#[test]
fn wall_sign_needs_a_solid_block_behind() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 210, 0);
    let sign = with("minecraft:oak_wall_sign", &[("facing", "north"), ("waterlogged", "false")]);
    set_state(&mut srv, BlockPos::new(0, 210, 1), BlockState::AIR);
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(!beichen_world::blocks::can_survive_state(&level, sign, pos));
    set_state(&mut srv, BlockPos::new(0, 210, 1), Block::from_name("minecraft:stone").unwrap().default_state());
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(beichen_world::blocks::can_survive_state(&level, sign, pos));
}

// `CeilingHangingSignBlock.canSurvive` (`CeilingHangingSignBlock`): the centre of the block above must be sturdy
// on its DOWN face. A ceiling sign against a side face (air above) is refused.
#[test]
fn ceiling_hanging_sign_needs_a_sturdy_block_above() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 210, 0);
    let sign = with("minecraft:oak_hanging_sign", &[("attached", "false"), ("rotation", "0"), ("waterlogged", "false")]);
    set_state(&mut srv, BlockPos::new(0, 211, 0), BlockState::AIR);
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(!beichen_world::blocks::can_survive_state(&level, sign, pos));
    set_state(&mut srv, BlockPos::new(0, 211, 0), Block::from_name("minecraft:stone").unwrap().default_state());
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(beichen_world::blocks::can_survive_state(&level, sign, pos));
}

// Placements waterlog by `getFluidState(pos).is(Fluids.WATER)` (for example `StairBlock`, `IronBarsBlock`), which holds for the
// water source only: flowing water (level 1) is `FLOWING_WATER`, so a glass pane placed into it stays dry.
#[test]
fn placement_waterlogs_from_source_water_only() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 210, 0);
    let stone = BlockPos::new(-1, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:stone").unwrap().default_state());
    set_state(&mut srv, pos, with("minecraft:water", &[("level", "1")]));
    let level = srv.server.level_ctx(srv.server.overworld().id);
    assert!(!beichen_world::blocks::is_water_source(&level, pos));
    let ctx = click(pos, stone, dir::EAST, 90.0, "minecraft:brown_stained_glass_pane", "minecraft:brown_stained_glass_pane");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("pane");
    assert_eq!(state.property("waterlogged"), Some("false"), "flowing water does not waterlog");
    set_state(&mut srv, pos, with("minecraft:water", &[("level", "0")]));
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("pane");
    assert_eq!(state.property("waterlogged"), Some("true"), "source water waterlogs");
}

// `TrapDoorBlock.getStateForPlacement` (`TrapDoorBlock`) reads `context.getClickedPos()`, the cell the
// trapdoor goes into (`BlockPlaceContext`): a signal beside that cell opens and powers it.
#[test]
fn trapdoor_placed_beside_a_powered_block_is_open_and_powered() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:stone").unwrap().default_state());
    set_state(&mut srv, BlockPos::new(2, 210, 0), Block::from_name("minecraft:redstone_block").unwrap().default_state());
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, 180.0, "minecraft:oak_trapdoor", "minecraft:oak_trapdoor");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("trapdoor");
    assert_eq!(state.property("open"), Some("true"));
    assert_eq!(state.property("powered"), Some("true"));
}

// The same trapdoor with the signal only beside the clicked stone (`(0,211,0)` is diagonal to the placed cell): vanilla
// reads the placed cell, so the trapdoor stays closed. Before the fix the clicked cell's signal opened it.
#[test]
fn trapdoor_ignores_a_signal_beside_only_the_clicked_block() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:stone").unwrap().default_state());
    set_state(&mut srv, BlockPos::new(0, 211, 0), Block::from_name("minecraft:redstone_block").unwrap().default_state());
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, 180.0, "minecraft:oak_trapdoor", "minecraft:oak_trapdoor");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("trapdoor");
    assert_eq!(state.property("open"), Some("false"));
    assert_eq!(state.property("powered"), Some("false"));
}

// `FarmlandBlock.getStateForPlacement` (`FarmlandBlock`): farmland that cannot survive at the placed cell is
// dirt. A grass block above it is solid and not `maintains_farmland`, so the farmland never forms. Before the fix
// `soil_survives` read the cell's old block (air) and kept farmland.
#[test]
fn farmland_placed_under_a_solid_block_becomes_dirt() {
    let mut srv = boot();
    let grass = BlockPos::new(0, 210, 0);
    set_state(&mut srv, grass, Block::from_name("minecraft:grass_block").unwrap().default_state());
    let ctx = click(BlockPos::new(0, 209, 0), grass, dir::DOWN, 0.0, "minecraft:farmland", "minecraft:farmland");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("farmland");
    assert_eq!(state.block().name(), "minecraft:dirt");
}

// `SlabBlock.getStateForPlacement` (`SlabBlock`): a bottom slab already in the placed cell doubles up with
// waterlogging cleared, whatever the clicked block is. Before the fix the clicked cell decided and the slab stayed single.
#[test]
fn slab_placed_into_a_bottom_slab_doubles_it_and_clears_waterlogging() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 210, 0);
    let placed = BlockPos::new(1, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:oak_slab").unwrap().default_state());
    set_state(&mut srv, placed, with("minecraft:oak_slab", &[("type", "bottom"), ("waterlogged", "true")]));
    let ctx = click(placed, stone, dir::EAST, 0.0, "minecraft:oak_slab", "minecraft:oak_slab");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("slab");
    assert_eq!(state.property("type"), Some("double"));
    assert_eq!(state.property("waterlogged"), Some("false"));
}

// `RotatedPillarBlock.getStateForPlacement`: muddy mangrove roots take the axis of the clicked face (`Blocks`).
// Before the fix they took the soil route and kept the default `y` axis.
#[test]
fn muddy_mangrove_roots_take_the_axis_of_the_clicked_face() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:stone").unwrap().default_state());
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, 0.0, "minecraft:muddy_mangrove_roots", "minecraft:muddy_mangrove_roots");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("roots");
    assert_eq!(state.property("axis"), Some("x"));
}

// `AnvilBlock.getStateForPlacement` (`AnvilBlock`): `getHorizontalDirection().getClockWise()`. Yaw -111 looks east,
// so the anvil faces south. Before the fix the anvil (a falling block) kept the default north.
#[test]
fn anvil_faces_clockwise_from_the_player_direction() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:stone").unwrap().default_state());
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, -111.0, "minecraft:anvil", "minecraft:anvil");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("anvil");
    assert_eq!(state.property("facing"), Some("south"));
}

// `VineBlock.getStateForPlacement` (`VineBlock`): the vine takes the face whose neighbour can hold it. Before the
// fix a vine placed with no face of its own (the default state) and was refused by `canSurvive`.
#[test]
fn vine_takes_the_face_toward_a_sturdy_neighbour() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:stone").unwrap().default_state());
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, 90.0, "minecraft:vine", "minecraft:vine");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("vine");
    assert_eq!(state.property("west"), Some("true"));
    assert_eq!(state.property("east"), Some("false"));
}

// `AbstractSkullBlock.getStateForPlacement` (`AbstractSkullBlock`): a head is powered by the signal at the clicked
// block, the same rule for wall heads.
#[test]
fn wall_head_placed_beside_a_powered_block_is_powered() {
    let mut srv = boot();
    let stone = BlockPos::new(0, 210, 0);
    set_state(&mut srv, stone, Block::from_name("minecraft:stone").unwrap().default_state());
    set_state(&mut srv, BlockPos::new(0, 211, 0), Block::from_name("minecraft:redstone_block").unwrap().default_state());
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, 180.0, "minecraft:zombie_head", "minecraft:zombie_wall_head");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("head");
    assert_eq!(state.property("powered"), Some("true"));
}

// `CeilingHangingSignBlock.getStateForPlacement` (`CeilingHangingSignBlock`): a full stone face above leaves the
// sign unattached unless the placer sneaks, which attaches it to the middle of that face. Before the fix every ceiling sign
// had the default `attached=false`.
#[test]
fn ceiling_hanging_sign_under_a_full_block_is_attached_only_when_sneaking() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 210, 0);
    set_state(&mut srv, BlockPos::new(0, 211, 0), Block::from_name("minecraft:stone").unwrap().default_state());
    let mut ctx = click(pos, BlockPos::new(1, 210, 0), dir::EAST, 0.0, "minecraft:oak_hanging_sign", "minecraft:oak_hanging_sign");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("sign");
    assert_eq!(state.property("attached"), Some("false"));
    ctx.secondary_use = true;
    let state = state_for_placement(&mut level, &ctx).expect("sign");
    assert_eq!(state.property("attached"), Some("true"));
}

// A hanging sign above on the placer's axis hangs this one from its side (`CeilingHangingSignBlock`, `Axis.test`).
#[test]
fn ceiling_hanging_sign_hangs_from_a_sign_on_the_same_axis() {
    let mut srv = boot();
    let pos = BlockPos::new(0, 210, 0);
    set_state(
        &mut srv,
        BlockPos::new(0, 211, 0),
        with("minecraft:oak_hanging_sign", &[("attached", "true"), ("rotation", "0"), ("waterlogged", "false")]),
    );
    let ctx = click(pos, BlockPos::new(1, 210, 0), dir::EAST, 0.0, "minecraft:oak_hanging_sign", "minecraft:oak_hanging_sign");
    let mut level = srv.server.level_ctx(srv.server.overworld().id);
    let state = state_for_placement(&mut level, &ctx).expect("sign");
    assert_eq!(state.property("attached"), Some("false"));
}
