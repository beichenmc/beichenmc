//! `TryFindLiquid` (`ai/behavior/TryFindLiquid`) and `TryFindLandNearLiquid`
//! (`ai/behavior/TryFindLandNearLiquid`): the two searches a mob out of its fluid runs
//! to walk back to it. The axolotl (`AxolotlAi`, `TryFindLiquid(6, 0.15,
//! AXOLOTL_TRIES_TO_FIND)`) and the frog's lay-spawn activity (`FrogAi`,
//! `TryFindLandNearLiquid(8, 1.0, FROG_TRIES_TO_FIND_LAND_NEAR)`) call them from their own tick
//! (both mobs have no brain in the port).
//!
//! Both fluid tags hold water only (`data/minecraft/tags/fluid/{axolotl,frog}_tries_to_find*.json`).
//! Each search keeps a `nextOkStartTime` (`MutableLong`) in its behaviour instance; here it is the
//! caller's `next_ok` slot. A search that is not due only pushes the slot forward and returns no
//! target, as vanilla returns `true` without searching.

use mc_ai::util::ManhattanBox;
use mc_data::math::{BlockPos, Vec3};

use beichen_world::World;

/// `TryFindLiquid` (`TryFindLiquid`): the water block to walk to, or `None`.
///
/// `body` is the mob's block position and `feet` its position (for `closerToCenterThan(body.position(), 1.5)`).
pub fn try_find_liquid(
    world: &World,
    body: BlockPos,
    feet: Vec3,
    range: i32,
    next_ok: &mut i64,
    timestamp: i64,
) -> Option<BlockPos> {
    // `level.getFluidState(body.blockPosition()).is(fluidTag)` → nothing to do.
    if mc_ai::world::is_water_state(world.block_state(body)) {
        return None;
    }
    if timestamp < *next_ok {
        *next_ok = timestamp + 20 + 2;
        return None;
    }
    let mut found: Option<BlockPos> = None;
    for pos in ManhattanBox::new(body, range, range, range) {
        // `filterPos(pos -> pos.differsHorizontally(bodyBlockPos))`.
        if pos.x == body.x && pos.z == body.z {
            continue;
        }
        // `filterState(state -> state.getBlock() instanceof LiquidBlock && state.getFluidState().is(tag))`.
        if world.block_state(pos).block().name() != "minecraft:water" {
            continue;
        }
        // The above cell is air: this one wins outright (`Continuation.ABORT`).
        if world.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z)).is_air() {
            found = Some(pos);
            break;
        }
        // Otherwise the first cell not within 1.5 blocks of the body is kept, scanning on.
        if found.is_none() && !closer_to_center_than(pos, feet, 1.5) {
            found = Some(pos);
        }
    }
    *next_ok = timestamp + 40;
    found
}

/// `TryFindLandNearLiquid` (`TryFindLandNearLiquid`): the first land cell (no collision
/// at the cell, a collision floor below it) with an air cell beside it that has water beneath.
pub fn try_find_land_near_liquid(
    world: &World,
    body: BlockPos,
    range: i32,
    next_ok: &mut i64,
    timestamp: i64,
) -> Option<BlockPos> {
    if mc_ai::world::is_water_state(world.block_state(body)) {
        return None;
    }
    if timestamp < *next_ok {
        *next_ok = timestamp + 40;
        return None;
    }
    let found = ManhattanBox::new(body, range, range, range)
        .filter(|pos| pos.x != body.x || pos.z != body.z)
        .find(|&pos| {
            if !world.block_state(pos).collision_shape().is_empty() {
                return false;
            }
            if world.block_state(below(pos)).collision_shape().is_empty() {
                return false;
            }
            // `Direction.Plane.HORIZONTAL`: north, east, south, west.
            [(0, -1), (1, 0), (0, 1), (-1, 0)].into_iter().any(|(dx, dz)| {
                let side = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
                world.block_state(side).is_air()
                    && mc_ai::world::is_water_state(world.block_state(below(side)))
            })
        });
    *next_ok = timestamp + 40;
    found
}

fn below(pos: BlockPos) -> BlockPos {
    BlockPos::new(pos.x, pos.y - 1, pos.z)
}

/// `BlockPos.closerToCenterThan(Position, d)`.
fn closer_to_center_than(block: BlockPos, pos: Vec3, d: f64) -> bool {
    let dx = block.x as f64 + 0.5 - pos.x;
    let dy = block.y as f64 + 0.5 - pos.y;
    let dz = block.z as f64 + 0.5 - pos.z;
    dx * dx + dy * dy + dz * dz < d * d
}

/// `WalkTarget(BlockPosTracker(pos), speed, 0)` as a navigation target: the block's bottom centre.
pub fn block_target(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5)
}
