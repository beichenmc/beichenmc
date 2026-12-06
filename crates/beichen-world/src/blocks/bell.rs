//! `BellBlock` (`BellBlock`).
//!
//! Modelled:
//! - `getStateForPlacement`: a click on the top face hangs the bell
//!   from the ceiling, any other face makes it a floor bell when the face is
//!   horizontal, or a single/double wall bell when both wall neighbours are
//!   sturdy; `FACING` is the placer's horizontal direction;
//! - `useWithoutItem` → `onHit` → `isProperHit`
//!   : the click must land under the bell body (`clickY <= 0.8124`)
//!   and, for floor bells, along the facing axis; for wall bells across it; a
//!   ceiling bell accepts any side;
//! - `attemptToRing`: `block.bell.use` at volume 2, the villagers'
//!   `HeardBellTime` memory (the existing `villagers::ring_bell`) and the
//!   `BLOCK_CHANGE` game event;
//! - `onProjectileHit`: a projectile rings it as its owner;
//! - `neighborChanged`: a redstone signal toggles `POWERED` and rings
//!   the bell on the rising edge.
//!
//! Documented omission: `BellBlockEntity`'s ring animation state
//! (`ringingTicks`/`ticks`/`clickDirection`, `BellBlockEntity`) is
//! client-facing (`levelEvent`/`blockEvent` 1 drives the shake); the server
//! effects above are what players hear and the villagers remember.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::access::{LevelAccess, ShapeContext};
use crate::game_event::{GameEvent, GameEventCtx};
use crate::blocks::{dir, prop, set, sturdy};

/// `BellBlock`'s horizontal `facing` (`HorizontalDirectionalBlock.FACING`).
pub fn facing(state: BlockState) -> &'static str {
    prop(state, "facing").unwrap_or("north")
}

/// `BellBlock.ATTACHMENT` (`BellAttachType`): `floor`, `ceiling`,
/// `single_wall`, `double_wall`.
pub fn attachment(state: BlockState) -> &'static str {
    prop(state, "attachment").unwrap_or("floor")
}

/// The axis a bell was clicked on: `0` = Y, `1` = Z, `2` = X (the
/// `Direction.Axis` ordinals vanilla compares).
fn axis_of(dir: u8) -> u8 {
    match crate::blocks::dir::axis(dir) {
        "y" => 0,
        "z" => 1,
        _ => 2,
    }
}

/// `BellBlock.isProperHit`: `clickedDirection.getAxis() != Y &&
/// clickY <= 0.8123999834060669`, and the horizontal axis rule per attachment.
pub fn is_proper_hit(state: BlockState, clicked_dir: u8, click_y: f64) -> bool {
    if axis_of(clicked_dir) == 0 || click_y > 0.8123999834060669 {
        return false;
    }
    let clicked_axis = axis_of(clicked_dir);
    let facing_axis = match facing(state) {
        "north" | "south" => 1,
        _ => 2,
    };
    match attachment(state) {
        "floor" => facing_axis == clicked_axis,
        "single_wall" | "double_wall" => facing_axis != clicked_axis,
        "ceiling" => true,
        _ => false,
    }
}

/// `BellBlock.getStateForPlacement`: the attachment from the
/// clicked face and the neighbouring walls, `FACING` = the placer's horizontal
/// direction (`getHorizontalDirection`, not the opposite). `None` when nothing
/// supports the bell.
pub fn placement_state(
    server: &impl ShapeContext,
    me: BlockState,
    pos: BlockPos,
    clicked_face: u8,
    yaw: f32,
) -> Option<BlockState> {
    let facing = crate::blocks::dir::name(crate::blocks::dir::from_yaw(f64::from(yaw)));
    let st = set(set(me, "facing", facing), "powered", "false");
    if crate::blocks::dir::axis(clicked_face) == "y" {
        let attach = if clicked_face == crate::blocks::dir::DOWN { "ceiling" } else { "floor" };
        let st = set(st, "attachment", attach);
        return can_survive(server, st, pos).then_some(st);
    }
    // Wall bell: both wall neighbours sturdy → DOUBLE_WALL.
    let (a, b) = match crate::blocks::dir::axis(clicked_face) {
        "x" => (crate::blocks::dir::WEST, crate::blocks::dir::EAST),
        _ => (crate::blocks::dir::NORTH, crate::blocks::dir::SOUTH),
    };
    let sturdy_at = |d: u8| {
        let n = crate::blocks::connect::offset(pos, d);
        sturdy(server, n, crate::blocks::dir::opposite(d))
    };
    if sturdy_at(a) && sturdy_at(b) {
        return Some(set(st, "attachment", "double_wall"));
    }
    let wall = if sturdy_at(a) { a } else if sturdy_at(b) { b } else { return None };
    Some(set(
        set(st, "attachment", "single_wall"),
        "facing",
        crate::blocks::dir::name(crate::blocks::dir::opposite(wall)),
    ))
}

/// `BellBlock.updateShape` (`BellBlock`): the attachment drops to air when its connected side loses support
/// (not a double wall), and a wall bell flips between single and double wall as its side neighbours change.
pub fn update_shape(
    server: &impl ShapeContext,
    state: BlockState,
    pos: BlockPos,
    d: u8,
    neighbor_pos: BlockPos,
    _neighbor_state: BlockState,
) -> BlockState {
    let attachment = attachment(state);
    let face = dir::from_name(facing(state)).unwrap_or(dir::NORTH);
    // `getConnectedDirection(state).getOpposite()`: DOWN for a floor bell, UP for a ceiling bell, FACING for a wall.
    let connected = match attachment {
        "floor" => dir::DOWN,
        "ceiling" => dir::UP,
        _ => face,
    };
    if connected == d && !can_survive(server, state, pos) && attachment != "double_wall" {
        return BlockState::AIR;
    }
    if axis_of(d) == axis_of(face) {
        if attachment == "double_wall" && !sturdy(server, neighbor_pos, d) {
            return set(set(state, "attachment", "single_wall"), "facing", dir::name(dir::opposite(d)));
        }
        if attachment == "single_wall" && dir::opposite(connected) == d && sturdy(server, neighbor_pos, face) {
            return set(state, "attachment", "double_wall");
        }
    }
    state
}

/// `BellBlock.canSurvive`: the attachment's support rule.
pub fn can_survive(server: &impl ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    match attachment(state) {
        "ceiling" => {
            // `Block.canSupportCenter(level, pos.above(), DOWN)` (`BellBlock`).
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            crate::blocks::can_support_center(server, above, dir::DOWN)
        }
        "floor" => {
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            sturdy(server, below, dir::UP)
        }
        // `FaceAttachedHorizontalDirectionalBlock.canAttach(level, pos, FACING)`: the wall sits at FACING.
        "single_wall" | "double_wall" => {
            let face = dir::from_name(facing(state)).unwrap_or(dir::NORTH);
            sturdy(server, crate::neighbor::relative(pos, face), dir::opposite(face))
        }
        _ => false,
    }
}

/// `BellBlock.neighborChanged` (`BellBlock`): `hasNeighborSignal` toggles `POWERED`; the rising edge rings
/// the bell first (`attemptToRing(level, pos, null)`), then the state is written at flag 3 (`setBlockAndUpdate`).
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = crate::blocks::redstone::has_neighbor_signal(&*server, pos);
    let (next, ring) = powered_by_signal(state, signal);
    if next == state {
        return;
    }
    if ring {
        attempt_to_ring(server, pos, state);
    }
    server.set_block(pos, next, 3);
}

/// `BellBlock.attemptToRing` with a null direction (`BellBlock`): the direction is `FACING`;
/// `BellBlockEntity.onHit` queues block event 1 with the direction's 3D data value (`BellBlockEntity`);
/// `playSound(BELL_BLOCK, BLOCKS, 2, 1)`; the `BLOCK_CHANGE` game event with no source entity. The villagers'
/// `HeardBellTime` memory is host state (`villagers::ring_bell`) and is not run from the world layer.
fn attempt_to_ring(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let direction = facing(state);
    let direction = crate::blocks::dir::from_name(direction).unwrap_or(crate::blocks::dir::NORTH);
    server.queue_block_event(pos, 1, direction, state.block());
    server.broadcast_sound_at(pos, "minecraft:block.bell.use", 2.0, 1.0);
    server.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of_source(None));
}

/// `BellBlock.neighborChanged`: a signal toggles `POWERED`. Returns the new state
/// and whether the bell should ring on the rising edge.
pub fn powered_by_signal(state: BlockState, signal: bool) -> (BlockState, bool) {
    if signal == (prop(state, "powered") == Some("true")) {
        return (state, false);
    }
    (set(state, "powered", if signal { "true" } else { "false" }), signal)
}
