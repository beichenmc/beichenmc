//! `DefaultRedstoneWireEvaluator` (26.3) and the `RedstoneWireBlock` hooks that drive
//! it. Ports `world/level/redstone/DefaultRedstoneWireEvaluator`,
//! `world/level/redstone/RedstoneWireEvaluator`, and the power, placement,
//! removal, corner-update and neighbour-changed methods of `block/RedstoneWireBlock`.

use super::connect::offset;
use super::redstone::best_neighbor_signal;
use super::redstone_wire::{self, is_wire, power, sides_of, HORIZONTAL};
use super::{dir, set};
use crate::access::{LevelAccess, ShapeContext};
use crate::neighbor;
use crate::update::drop_block_resources;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

/// `POWER` values 0..=15 as property strings.
const POWER_VALUES: [&str; 16] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
];

/// `RedstoneWireEvaluator.getWireSignal` (`RedstoneWireEvaluator`):
/// `state.is(REDSTONE_WIRE) ? POWER : 0`.
fn wire_signal(state: BlockState) -> i32 {
    if is_wire(state) { power(state) } else { 0 }
}

/// `RedstoneWireEvaluator.getIncomingWireSignal` (RedstoneWireEvaluator).
fn incoming_wire_signal(world: &impl ShapeContext, pos: BlockPos) -> i32 {
    let above_conductor = world.get_block(offset(pos, dir::UP)).physics().is_redstone_conductor;
    let mut ws = 0;
    for d in HORIZONTAL {
        let np = offset(pos, d);
        let ns = world.get_block(np);
        let ns_conductor = ns.physics().is_redstone_conductor;
        ws = ws.max(wire_signal(ns));
        if ns_conductor && !above_conductor {
            ws = ws.max(wire_signal(world.get_block(offset(np, dir::UP))));
        } else if !ns_conductor {
            ws = ws.max(wire_signal(world.get_block(offset(np, dir::DOWN))));
        }
    }
    (ws - 1).max(0)
}

/// `RedstoneWireEvaluator.calculateTargetStrength` (DefaultRedstoneWireEvaluator).
fn calculate_target_strength(world: &impl ShapeContext, pos: BlockPos) -> i32 {
    // `RedstoneWireBlock.getBlockSignal` (RedstoneWireBlock) runs with
    // `shouldSignal` false, so wires contribute nothing here.
    let block_signal = best_neighbor_signal(world, pos, false);
    if block_signal == 15 {
        15
    } else {
        block_signal.max(incoming_wire_signal(world, pos))
    }
}

/// `Vec3i.hashCode` (Vec3i) bucket in a 16-slot `HashMap` (`HashMap.hash`
/// spreads it with `h ^ (h >>> 16)`).
fn hash_bucket(p: BlockPos) -> u32 {
    let h = p.y.wrapping_add(p.z.wrapping_mul(31)).wrapping_mul(31).wrapping_add(p.x) as u32;
    (h ^ (h >> 16)) & 15
}

/// Java `HashSet<BlockPos>` iteration order for the `toUpdate` set
/// (DefaultRedstoneWireEvaluator): `pos` then each `pos.relative(d)`,
/// deduplicated, iterated by bucket. Seven entries never resize the default table, so
/// buckets run 0..15 and keep insertion order within a bucket.
fn java_hash_order(pos: BlockPos) -> Vec<BlockPos> {
    let mut set: Vec<BlockPos> = Vec::with_capacity(7);
    for p in std::iter::once(pos).chain(dir::ALL.iter().map(|&d| offset(pos, d))) {
        if !set.contains(&p) {
            set.push(p);
        }
    }
    set.sort_by_key(|&p| hash_bucket(p));
    set
}

/// `RedstoneWireBlock.updatePowerStrength` (`RedstoneWireBlock`):
/// the default-evaluator branch (line 274). The experimental-evaluator branch (lines 271-272, behind
/// `REDSTONE_EXPERIMENTS`) is not modelled.
/// `DefaultRedstoneWireEvaluator.updatePowerStrength` (`DefaultRedstoneWireEvaluator`).
/// The vanilla `skipShapeUpdates` argument is unused by the default evaluator and dropped.
pub(super) fn update_power_strength(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let target = calculate_target_strength(&*server, pos);
    // `if (state.getValue(POWER) != targetStrength)`: the write and the neighbour pulse run only on a change.
    // Pulsing on every call re-enters the wire and runs the chained-update budget dry (see the redstone
    // parity case that ended at count 1000017).
    if power(state) != target {
        if server.get_block(pos) == state {
            server.set_block(pos, set(state, "power", POWER_VALUES[target as usize]), 2);
        }
        let block = state.block();
        for p in java_hash_order(pos) {
            neighbor::update_neighbors_at(server, p, block);
        }
    }
}

/// `RedstoneWireBlock.checkCornerChangeAt` (RedstoneWireBlock).
fn check_corner_change_at(server: &mut impl LevelAccess, pos: BlockPos, block: Block) {
    // `RedstoneWireBlock.checkCornerChangeAt` (RedstoneWireBlock): the whole pulse, the block's own and
    // the six faces, runs only when `pos` holds a wire. A non-wire `pos` pulses nothing.
    if is_wire(server.get_block(pos)) {
        neighbor::update_neighbors_at(server, pos, block);
        for d in dir::ALL {
            neighbor::update_neighbors_at(server, offset(pos, d), block);
        }
    }
}

/// `RedstoneWireBlock.updateNeighborsOfNeighboringWires` (RedstoneWireBlock).
pub(super) fn update_neighbors_of_neighboring_wires(server: &mut impl LevelAccess, pos: BlockPos, block: Block) {
    for d in HORIZONTAL {
        check_corner_change_at(server, offset(pos, d), block);
    }
    for d in HORIZONTAL {
        let target = offset(pos, d);
        if server.get_block(target).physics().is_redstone_conductor {
            check_corner_change_at(server, offset(target, dir::UP), block);
        } else {
            check_corner_change_at(server, offset(target, dir::DOWN), block);
        }
    }
}

/// `RedstoneWireBlock.onPlace` (RedstoneWireBlock). The caller has already
/// checked `flags & UPDATE_SKIP_ON_PLACE`, the client side, and `old.block != state.block`
/// is re-checked here for the power update.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, old: BlockState) {
    let block = state.block();
    if old.block() != block {
        update_power_strength(server, pos, state);
    }
    for d in [dir::UP, dir::DOWN] {
        neighbor::update_neighbors_at(server, offset(pos, d), block);
    }
    update_neighbors_of_neighboring_wires(server, pos, block);
}

/// `RedstoneWireBlock.affectNeighborsAfterRemoval` (RedstoneWireBlock).
pub fn affect_neighbors_after_removal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, moved: bool) {
    let block = state.block();
    if !moved {
        for d in dir::ALL {
            neighbor::update_neighbors_at(server, offset(pos, d), block);
        }
    }
    update_power_strength(server, pos, state);
    update_neighbors_of_neighboring_wires(server, pos, block);
}

/// `RedstoneWireBlock.neighborChanged` (RedstoneWireBlock) for the default
/// evaluator, where the `block != this || !useExperimentalEvaluator` gate is always true.
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if redstone_wire::can_survive(&*server, pos) {
        update_power_strength(server, pos, state);
    } else {
        // `dropResources(state, level, pos)` then `removeBlock(pos, false)`.
        drop_block_resources(server, pos, state, None);
        server.set_block(pos, BlockState::AIR, 3);
    }
}

/// `RedstoneWireBlock.updateIndirectNeighbourShapes` (RedstoneWireBlock).
pub fn update_indirect_neighbour_shapes(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, flags: u32) {
    let sides = sides_of(state);
    for d in HORIZONTAL {
        if !sides[d as usize].connected() {
            continue;
        }
        let side_pos = offset(pos, d);
        if is_wire(server.get_block(side_pos)) {
            continue;
        }
        let opposite = dir::opposite(d);
        for block_pos in [offset(side_pos, dir::DOWN), offset(side_pos, dir::UP)] {
            if !is_wire(server.get_block(block_pos)) {
                continue;
            }
            let neighbor_pos = offset(block_pos, opposite);
            let neighbor_state = server.get_block(neighbor_pos);
            neighbor::neighbor_shape_changed(server, opposite, block_pos, neighbor_pos, neighbor_state, flags);
        }
    }
}
