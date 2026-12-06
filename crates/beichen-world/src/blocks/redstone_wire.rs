//! `RedstoneWireBlock` (26.3): connection state, shape updates, placement and
//! signal getters. Ports `block/RedstoneWireBlock`. The power evaluator and
//! neighbour hooks live in `redstone_wire_power.rs`.
//!
//! The vanilla `shouldSignal` field is passed as a `should_signal` argument instead
//! of living on the block instance. The experimental evaluator (`REDSTONE_EXPERIMENTS`)
//! is not ported.

use super::connect::offset;
use super::misc;
use super::{dir, prop, set, sturdy};
use crate::access::{LevelAccess, ShapeContext};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

/// `Blocks.REDSTONE_WIRE` registry name.
pub const NAME: &str = "minecraft:redstone_wire";

/// `RedstoneSide` (RedstoneWireBlock): one horizontal connection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Side {
    /// `NONE`.
    Off,
    /// `SIDE`.
    Side,
    /// `UP`.
    Up,
}

impl Side {
    pub(super) fn connected(self) -> bool {
        self != Side::Off
    }

    fn value(self) -> &'static str {
        match self {
            Side::Off => "none",
            Side::Side => "side",
            Side::Up => "up",
        }
    }
}

/// One side per direction constant; only N/E/S/W are used.
pub(super) type Sides = [Side; 6];

/// `Direction.Plane.HORIZONTAL` order.
pub(super) const HORIZONTAL: [u8; 4] = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST];

/// `state.is(REDSTONE_WIRE)`.
pub fn is_wire(state: BlockState) -> bool {
    state.block().name() == NAME
}

/// `POWER` property (0..=15).
pub(super) fn power(state: BlockState) -> i32 {
    prop(state, "power").and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn facing(state: BlockState) -> Option<u8> {
    prop(state, "facing").and_then(dir::from_name)
}

/// The four horizontal `NONE`/`SIDE`/`UP` properties.
pub(super) fn sides_of(state: BlockState) -> Sides {
    let mut sides = [Side::Off; 6];
    for d in HORIZONTAL {
        sides[d as usize] = match prop(state, dir::name(d)) {
            Some("side") => Side::Side,
            Some("up") => Side::Up,
            _ => Side::Off,
        };
    }
    sides
}

/// Rewrites the four horizontal properties; `power` and the rest are kept.
fn with_sides(state: BlockState, sides: &Sides) -> BlockState {
    HORIZONTAL
        .iter()
        .fold(state, |s, &d| set(s, dir::name(d), sides[d as usize].value()))
}

/// `RedstoneWireBlock.isDot` (`RedstoneWireBlock`): no
/// horizontal side connected.
fn is_dot(sides: &Sides) -> bool {
    HORIZONTAL.iter().all(|&d| !sides[d as usize].connected())
}

/// `RedstoneWireBlock.isCross` (`RedstoneWireBlock`):
/// all four horizontal sides connected.
fn is_cross(sides: &Sides) -> bool {
    HORIZONTAL.iter().all(|&d| sides[d as usize].connected())
}

fn is_trapdoor(state: BlockState) -> bool {
    state.block().name().ends_with("trapdoor")
}

/// `RedstoneWireBlock.canSurviveOn` (`RedstoneWireBlock`):
/// a sturdy top face, or a hopper.
fn can_survive_on(world: &impl ShapeContext, pos: BlockPos) -> bool {
    sturdy(world, pos, dir::UP) || world.get_block(pos).block().name() == "minecraft:hopper"
}

/// `RedstoneWireBlock.canSurvive` (RedstoneWireBlock).
pub fn can_survive(world: &impl ShapeContext, pos: BlockPos) -> bool {
    can_survive_on(world, offset(pos, dir::DOWN))
}

/// `RedstoneWireBlock.shouldConnectTo` (`RedstoneWireBlock`):
/// `state.shouldRedstoneWireConnectTo(level, pos, direction)`, where the two-argument form passes a null
/// `direction` (`probe` is `None`). The per-block overrides are the arms below, each cited on its own line.
/// `RedstoneWireBlock.shouldRedstoneWireConnectTo` (`RedstoneWireBlock`): always true.
/// `RepeaterBlock.shouldRedstoneWireConnectTo` (`RepeaterBlock`): the repeater's own axis; a null direction never matches.
/// `ObserverBlock.shouldRedstoneWireConnectTo` (`ObserverBlock`): only the observer's FACING side.
/// `BlockBehaviour.shouldRedstoneWireConnectTo` (`BlockBehaviour`): `isSignalSource() && direction != null`.
fn should_connect_to(state: BlockState, probe: Option<u8>) -> bool {
    match state.block().name() {
        NAME => true,
        "minecraft:repeater" => {
            probe.is_some_and(|d| facing(state) == Some(d) || facing(state) == Some(dir::opposite(d)))
        }
        "minecraft:observer" => probe.is_some() && facing(state) == probe,
        _ => probe.is_some() && is_signal_source(state),
    }
}

/// `Block.isSignalSource` overrides (26.3), name-keyed. Pressure plates use the tag. Every lightning rod variant
/// (`LightningRodBlock`, the weathering and waxed forms included) is a signal source.
pub fn is_signal_source(state: BlockState) -> bool {
    let block = state.block();
    let name = block.name();
    misc::is_pressure_plate(block)
        || name.ends_with("_button")
        || name.ends_with("lightning_rod")
        || matches!(
            name,
            "minecraft:trapped_chest"
                | "minecraft:detector_rail"
                | "minecraft:daylight_detector"
                | "minecraft:sculk_sensor"
                | "minecraft:calibrated_sculk_sensor"
                | "minecraft:target"
                | "minecraft:lectern"
                | "minecraft:redstone_torch"
                | "minecraft:redstone_wall_torch"
                | "minecraft:jukebox"
                | "minecraft:tripwire_hook"
                | "minecraft:redstone_block"
                | "minecraft:lever"
                | "minecraft:observer"
                | "minecraft:repeater"
                | "minecraft:comparator"
        )
}

/// `RedstoneWireBlock.getConnectingSide(level, pos, d, canConnectUp)`
/// (RedstoneWireBlock).
fn connecting_side(world: &impl ShapeContext, pos: BlockPos, d: u8, can_connect_up: bool) -> Side {
    let rel = offset(pos, d);
    let rel_state = world.get_block(rel);
    if can_connect_up {
        let placeable = is_trapdoor(rel_state) || can_survive_on(world, rel);
        if placeable && should_connect_to(world.get_block(offset(rel, dir::UP)), None) {
            return if sturdy(world, rel, dir::opposite(d)) { Side::Up } else { Side::Side };
        }
    }
    let blocked = !should_connect_to(rel_state, Some(d))
        && (rel_state.physics().is_redstone_conductor
            || !should_connect_to(world.get_block(offset(rel, dir::DOWN)), None));
    if blocked { Side::Off } else { Side::Side }
}

/// `RedstoneWireBlock.getConnectingSide(level, pos, d)` (RedstoneWireBlock).
fn connecting_side_at(world: &impl ShapeContext, pos: BlockPos, d: u8) -> Side {
    let can_connect_up = !world.get_block(offset(pos, dir::UP)).physics().is_redstone_conductor;
    connecting_side(world, pos, d, can_connect_up)
}

/// `RedstoneWireBlock.getMissingConnections` (RedstoneWireBlock), from an
/// all-NONE base, so all four sides are computed.
fn missing_connections(world: &impl ShapeContext, pos: BlockPos) -> Sides {
    let can_connect_up = !world.get_block(offset(pos, dir::UP)).physics().is_redstone_conductor;
    let mut sides = [Side::Off; 6];
    for d in HORIZONTAL {
        sides[d as usize] = connecting_side(world, pos, d, can_connect_up);
    }
    sides
}

/// `RedstoneWireBlock.getConnectionState` (RedstoneWireBlock). Keeps `power`.
pub fn connection_state(world: &impl ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    let was_dot = is_dot(&sides_of(state));
    let mut sides = missing_connections(world, pos);
    if was_dot && is_dot(&sides) {
        return with_sides(state, &sides);
    }
    let (n, e, s, w) = (dir::NORTH as usize, dir::EAST as usize, dir::SOUTH as usize, dir::WEST as usize);
    let ns_empty = !sides[n].connected() && !sides[s].connected();
    let ew_empty = !sides[e].connected() && !sides[w].connected();
    if !sides[w].connected() && ns_empty {
        sides[w] = Side::Side;
    }
    if !sides[e].connected() && ns_empty {
        sides[e] = Side::Side;
    }
    if !sides[n].connected() && ew_empty {
        sides[n] = Side::Side;
    }
    if !sides[s].connected() && ew_empty {
        sides[s] = Side::Side;
    }
    with_sides(state, &sides)
}

/// `RedstoneWireBlock.updateShape` (RedstoneWireBlock).
pub fn update_shape(
    world: &impl ShapeContext,
    state: BlockState,
    pos: BlockPos,
    d: u8,
    _neighbor_state: BlockState,
) -> BlockState {
    if d == dir::DOWN {
        return if can_survive_on(world, offset(pos, dir::DOWN)) { state } else { BlockState::AIR };
    }
    if d == dir::UP {
        return connection_state(world, state, pos);
    }
    let side = connecting_side_at(world, pos, d);
    let sides = sides_of(state);
    if side.connected() == sides[d as usize].connected() && !is_cross(&sides) {
        let mut next = sides;
        next[d as usize] = side;
        return with_sides(state, &next);
    }
    // `crossState.setValue(POWER, state.POWER).setValue(d, sc)`: all four SIDE, then `d`.
    let mut cross = [Side::Side; 6];
    cross[d as usize] = side;
    connection_state(world, with_sides(state, &cross), pos)
}

/// `RedstoneWireBlock.getStateForPlacement`: the all-SIDE cross with `power` 0 (the
/// default state), then `getConnectionState`.
pub fn state_for_placement(world: &impl ShapeContext, pos: BlockPos, default: BlockState) -> BlockState {
    connection_state(world, with_sides(default, &[Side::Side; 6]), pos)
}

/// `RedstoneWireBlock.useWithoutItem` (`RedstoneWireBlock`), past the
/// `mayBuild` gate the caller checks: a cross becomes the default dot, a dot becomes the all-SIDE cross, `power` is
/// kept, and `getConnectionState` rebuilds the sides. A changed state is written (`setBlockAndUpdate`, flags 3) and
/// `updatesOnShapeChange` runs. Returns false (`PASS`) for a wire that is neither a cross nor a dot, or when the
/// rebuilt state equals the current one.
pub fn use_without_item(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let sides = sides_of(state);
    if !is_cross(&sides) && !is_dot(&sides) {
        return false;
    }
    let default = Block::from_name(NAME).expect("minecraft:redstone_wire").default_state();
    let base = if is_cross(&sides) { default } else { with_sides(default, &[Side::Side; 6]) };
    let base = set(base, "power", &power(state).to_string());
    let new_state = connection_state(&*server, base, pos);
    if new_state == state {
        return false;
    }
    server.set_block(pos, new_state, 3);
    updates_on_shape_change(server, pos, state, new_state);
    true
}

/// `RedstoneWireBlock.updatesOnShapeChange` (`RedstoneWireBlock`): a
/// horizontal side whose connection flipped, and whose cell is a redstone conductor, pulses that cell's neighbours
/// except the face toward the wire (`updateNeighborsAtExceptFromFacing`).
fn updates_on_shape_change(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState, new: BlockState) {
    let (old_sides, new_sides) = (sides_of(old), sides_of(new));
    for &d in HORIZONTAL.iter() {
        let cell = offset(pos, d);
        let conductor = LevelAccess::get_block(&*server, cell).physics().is_redstone_conductor;
        if old_sides[d as usize].connected() != new_sides[d as usize].connected() && conductor {
            crate::neighbor::update_neighbors_at_except_from_facing(server, cell, new.block(), dir::opposite(d));
        }
    }
}

/// `RedstoneWireBlock.getSignal` (RedstoneWireBlock). The vanilla
/// `getDirectSignal` (RedstoneWireBlock) is `shouldSignal ? getSignal : 0`,
/// which this already returns, so callers use it directly.
pub fn get_signal(world: &impl ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    if !should_signal || d == dir::DOWN {
        return 0;
    }
    let own = power(state);
    if own == 0 {
        return 0;
    }
    if d != dir::UP && !sides_of(connection_state(world, state, pos))[dir::opposite(d) as usize].connected() {
        return 0;
    }
    own
}
