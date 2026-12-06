//! `SideChainPartBlock` (`SideChainPartBlock`,
//! 26.2) and the `SideChainPart` property (`.../state/properties/SideChainPart`),
//! over the wooden shelves (`ShelfBlock`, `beichen_world::shelf`):
//! - the part switches (`SideChainPart`);
//! - the chain walk `getAllBlocksConnectedTo` (`SideChainPartBlock`) over
//!   preset chains, which stops at a shelf of another facing or without power
//!   (`ShelfBlock.isConnectable`, `ShelfBlock`);
//! - a joining shelf: `updateSelfAndNeighborsOnPoweringUp` runs from
//!   `onPlace`, but every chain write is `setBlock` flag 3, and that pulses the
//!   neighbour shelves' `neighborChanged`. The redstone signal is the stub `false`
//!   until redstone lands, so the joined shelves lose their power to their own
//!   pulses, as vanilla does with no signal source. A join therefore cannot persist
//!   in this port, and the test asserts that outcome rather than a chain.
//!
//! Chains are preset with raw `World::set_block` writes (no hooks), so the walk
//! reads exactly the states named here.

use beichen_testkit::TestServer;
use beichen_world::shelf::ShelfBlock;
use beichen_world::side_chain::{SideChainPart, SideChainPartBlock};
use beichen_world::{LevelAccess as _, LevelId};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const SHELF: &str = "minecraft:oak_shelf";

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn shelf(facing: &str, powered: bool, part: &str) -> BlockState {
    Block::from_name(SHELF)
        .expect(SHELF)
        .default_state()
        .with_property("facing", facing)
        .unwrap()
        .with_property("powered", if powered { "true" } else { "false" })
        .unwrap()
        .with_property("side_chain", part)
        .unwrap()
}

/// A raw preset with no hooks: the walk reads this state as written.
fn preset(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

/// A placement with the given flags (`onPlace` runs, `setBlock` flag 2 skips the pulse).
fn place(srv: &mut TestServer, pos: BlockPos, state: BlockState, flags: u32) {
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.set_block(pos, state, flags);
}

fn chain_from(srv: &mut TestServer, pos: BlockPos) -> Vec<BlockPos> {
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ShelfBlock.all_blocks_connected_to(&ctx, pos)
}

fn powered_at(srv: &TestServer, pos: BlockPos) -> Option<&'static str> {
    srv.server.overworld().world.block_state(pos).property("powered")
}

fn at(x: i32) -> BlockPos {
    BlockPos::new(x, 201, 0)
}

#[test]
fn side_chain_part_switches_match_vanilla() {
    use SideChainPart::*;
    // `isConnected` / `isChainEnd` (`SideChainPart`).
    for (part, connected, chain_end) in [(Unconnected, false, true), (Right, true, true), (Center, true, false), (Left, true, true)] {
        assert_eq!(part.is_connected(), connected, "{part:?} isConnected");
        assert_eq!(part.is_chain_end(), chain_end, "{part:?} isChainEnd");
    }
    // `isConnectionTowards`: CENTER joins both ways, otherwise only its own end.
    assert!(Center.is_connection_towards(Left) && Center.is_connection_towards(Right));
    assert!(Left.is_connection_towards(Left) && !Left.is_connection_towards(Right));
    assert!(!Unconnected.is_connection_towards(Left) && !Unconnected.is_connection_towards(Right));
    // `whenConnectedToTheRight` / `whenConnectedToTheLeft`.
    assert_eq!(Unconnected.when_connected_to_the_right(), Left);
    assert_eq!(Right.when_connected_to_the_right(), Center);
    assert_eq!(Left.when_connected_to_the_right(), Left);
    assert_eq!(Center.when_connected_to_the_right(), Center);
    assert_eq!(Unconnected.when_connected_to_the_left(), Right);
    assert_eq!(Left.when_connected_to_the_left(), Center);
    assert_eq!(Right.when_connected_to_the_left(), Right);
    assert_eq!(Center.when_connected_to_the_left(), Center);
    // `whenDisconnectedFromTheRight` / `...Left`.
    assert_eq!(Left.when_disconnected_from_the_right(), Unconnected);
    assert_eq!(Center.when_disconnected_from_the_right(), Right);
    assert_eq!(Right.when_disconnected_from_the_right(), Right);
    assert_eq!(Right.when_disconnected_from_the_left(), Unconnected);
    assert_eq!(Center.when_disconnected_from_the_left(), Left);
    assert_eq!(Left.when_disconnected_from_the_left(), Left);
    // The property values (`getSerializedName`).
    for part in [Unconnected, Right, Center, Left] {
        assert_eq!(SideChainPart::from_name(part.name()), Some(part));
    }
    assert_eq!(SideChainPart::from_name("middle"), None);
}

#[test]
fn a_preset_row_reads_back_as_one_chain() {
    let mut srv = boot();
    // North-facing: the clockwise (left) neighbour is +x, the counter-clockwise
    // (right) neighbour is -x (`Direction.getClockWise`, `Direction.getCounterClockWise`).
    preset(&mut srv, at(2), shelf("north", true, "right"));
    preset(&mut srv, at(3), shelf("north", true, "center"));
    preset(&mut srv, at(4), shelf("north", true, "left"));

    // `getAllBlocksConnectedTo` (`SideChainPartBlock`): far left first, from any member.
    let chain = vec![at(4), at(3), at(2)];
    assert_eq!(chain_from(&mut srv, at(2)), chain);
    assert_eq!(chain_from(&mut srv, at(3)), chain);
    assert_eq!(chain_from(&mut srv, at(4)), chain);
}

#[test]
fn the_chain_walk_stops_at_another_facing_or_an_unpowered_shelf() {
    let mut srv = boot();
    preset(&mut srv, at(2), shelf("north", true, "right"));
    preset(&mut srv, at(3), shelf("north", true, "center"));
    preset(&mut srv, at(4), shelf("north", true, "left"));
    // A powered south-facing shelf beyond the left end: `createNewNeighbor` needs the same facing.
    preset(&mut srv, at(5), shelf("south", true, "unconnected"));
    // An unpowered north-facing shelf beyond the right end: not connectable (`ShelfBlock`).
    preset(&mut srv, at(1), shelf("north", false, "unconnected"));

    assert_eq!(chain_from(&mut srv, at(3)), vec![at(4), at(3), at(2)], "the walk stops at both ends");
    assert_eq!(chain_from(&mut srv, at(5)), vec![at(5)], "a lone south-facing shelf is its own chain");
    assert!(chain_from(&mut srv, at(1)).is_empty(), "an unpowered shelf has no chain");
}

#[test]
fn a_joined_shelf_loses_its_power_without_a_redstone_signal() {
    let mut srv = boot();
    // `onPlace` on each write (`LevelChunk`); flag 2 skips the neighbour pulse
    // for the placement itself. The join's own chain write (flag 3) pulses the neighbour
    // shelves; `neighborChanged` (`ShelfBlock`) finds no signal (the stub),
    // so each powered shelf unpowers.
    place(&mut srv, at(2), shelf("north", true, "unconnected"), 2);
    assert_eq!(powered_at(&srv, at(2)), Some("true"), "a lone powered shelf keeps its power");
    place(&mut srv, at(3), shelf("north", true, "unconnected"), 2);
    assert_eq!(powered_at(&srv, at(2)), Some("false"), "the joined neighbour loses its power to the pulse");
    assert_eq!(powered_at(&srv, at(3)), Some("false"), "the joining shelf loses its power to its own join");
}
