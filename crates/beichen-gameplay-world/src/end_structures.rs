//! Live-world End structures the dragon fight places at runtime
//! (`EndPodiumFeature`, `EndGatewayFeature`,
//! `EndSpikeFeature.placeSpike`; the same geometry the worldgen crate ports
//! for chunk generation).
//!
//! Write path: `Feature.setBlock` → `level.setBlock(pos, state, 3)`
//! (`Feature`) = `UPDATE_CLIENTS | UPDATE_NEIGHBORS`. The frozen
//! `&mut Level` signatures can build neither a `LevelCtx` nor the block
//! behaviour table, so the write is the world write (`World::set_block`
//! updates light + invalidates the chunk packet) plus the queued client
//! update (`Level.block_updates`, drained by the `BLOCK_UPDATES` system).
//! None of the End structures has a neighbour-sensitive shape (bedrock, end
//! stone, obsidian, air, end portal, end gateway, iron bars with explicit
//! properties, fire on solid ground); the neighbour pulse is the only omitted
//! flag effect.

use crate::host::WorldOps as _;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_physics::Kinematics;
use mc_worldgen::feature::end::EndSpike;
use mc_worldgen::feature::{Direction, PosExt};

use beichen_state::level::{Level, LevelId};

/// `EntityType.END_CRYSTAL` registry name — the spawn-position conversion key.
const CRYSTAL_TYPE: &str = "minecraft:end_crystal";

/// `Block.defaultBlockState()` for a registry name (`Feature.setBlock`'s
/// state argument).
fn block(name: &str) -> BlockState {
    mc_data::block::Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}

/// `StateHolder.setValue(name, value)` (`set_prop` in
/// `worldgen::feature::end`).
fn set_prop(state: BlockState, property: &str, value: &str) -> BlockState {
    state.with_property(property, value).unwrap_or(state)
}

/// `Feature.setBlock` — the live write + the queued client update.
fn set_block(level: &mut Level, pos: BlockPos, state: BlockState) {
    if level.world.set_block(pos, state) {
        level.block_updates.push(pos);
    }
}

/// `BlockPos.betweenClosed(a, b)` (`BlockPos`): per-axis
/// min/max normalisation, `x` fastest, then `y`, then `z`.
fn between_closed(a: BlockPos, b: BlockPos) -> impl Iterator<Item = BlockPos> {
    let min_x = a.x.min(b.x);
    let min_y = a.y.min(b.y);
    let min_z = a.z.min(b.z);
    let max_x = a.x.max(b.x);
    let max_y = a.y.max(b.y);
    let max_z = a.z.max(b.z);
    (min_x..=max_x).flat_map(move |x| {
        (min_y..=max_y).flat_map(move |y| (min_z..=max_z).map(move |z| BlockPos::new(x, y, z)))
    })
}

/// `Vec3i.distToLowCornerSqr` (`Vec3i`).
fn dist_to_low_corner_sqr(pos: BlockPos, x: i32, y: i32, z: i32) -> f64 {
    let dx = (pos.x - x) as f64;
    let dy = (pos.y - y) as f64;
    let dz = (pos.z - z) as f64;
    dx * dx + dy * dy + dz * dz
}

/// `Vec3i.closerThan(Vec3i, double)` (`Vec3i`) with `Mth.square`
/// — a low-corner (not center) distance test.
fn closer_than(pos: BlockPos, other: BlockPos, distance: f64) -> bool {
    dist_to_low_corner_sqr(pos, other.x, other.y, other.z) < distance * distance
}

/// `EndPodiumFeature.place` against the live level (`active` = the 20
/// `END_PORTAL` blocks; `EnderDragonFight.spawnExitPortal`,
/// `EnderDragonFight`).
pub fn place_exit_podium(
    level: &mut Level,
    effects: &mut beichen_state::effects::EffectQueue,
    pos: BlockPos,
    active: bool,
) {
    // `BlockPos.betweenClosed(origin ± (4, {1, 32}, 4))`
    // (`EndPodiumFeature`).
    for p in between_closed(pos.offset(-4, -1, -4), pos.offset(4, 32, 4)) {
        // `p.closerThan(origin, 2.5)` / `p.closerThan(origin, 3.5)`
        // (`EndPodiumFeature`).
        let inside_rim = closer_than(p, pos, 2.5);
        if !(inside_rim || closer_than(p, pos, 3.5)) {
            continue;
        }
        if p.y < pos.y {
            if inside_rim {
                set_block(level, p, block("minecraft:bedrock"));
            } else if active {
                drop_previous_and_set_block(level, effects, p, "minecraft:end_stone");
            } else {
                set_block(level, p, block("minecraft:end_stone"));
            }
        } else if p.y > pos.y {
            if active {
                drop_previous_and_set_block(level, effects, p, "minecraft:air");
            } else {
                set_block(level, p, block("minecraft:air"));
            }
        } else if !inside_rim {
            set_block(level, p, block("minecraft:bedrock"));
        } else if active {
            drop_previous_and_set_block(level, effects, p, "minecraft:end_portal");
        } else {
            set_block(level, p, block("minecraft:air"));
        }
    }

    // `for (int y = 0; y < 4; y++) setBlock(origin.above(y), BEDROCK)`
    // (`EndPodiumFeature`).
    for y in 0..4 {
        set_block(level, pos.above(y), block("minecraft:bedrock"));
    }

    // `centerOfPillar.relative(face)` with `WALL_TORCH.setValue(FACING, face)`
    // (`EndPodiumFeature`).
    let center_of_pillar = pos.above(2);
    for face in Direction::PLANE_HORIZONTAL {
        set_block(
            level,
            center_of_pillar.relative(face),
            set_prop(block("minecraft:wall_torch"), "facing", face.name()),
        );
    }
}

/// `EndPodiumFeature.dropPreviousAndSetBlock` (`EndPodiumFeature`).
///
/// `level.destroyBlock(pos, true, null)` drops the replaced block,
/// runs its `preRemoveSideEffects` (container contents) and sends the 2001
/// break event; the frozen `&mut Level` signature cannot spawn the dropped
/// item entity, so only the event + the replacement write happen here (see
/// the module header).
fn drop_previous_and_set_block(
    level: &mut Level,
    effects: &mut beichen_state::effects::EffectQueue,
    pos: BlockPos,
    name: &str,
) {
    let target = block(name);
    let old = level.world.block_state(pos);
    // `if (!level.getBlockState(pos).is(block))`.
    if old.block() == target.block() {
        return;
    }
    // `Level.destroyBlock`'s event half (`Level`,
    // `LevelCtx::destroy_block_with_drop_exp`): no 2001 for fire or
    // block-entity blocks.
    if !old.physics().has_block_entity
        && !matches!(old.block().name(), "minecraft:fire" | "minecraft:soul_fire")
    {
        effects.push_level_event(level.id, 2001, pos, old.0 as i32, None);
    }
    set_block(level, pos, target);
}

/// `EndFeatures.END_GATEWAY_DELAYED` placed at `pos`
/// (`EnderDragonFight.spawnNewGateway`, `EnderDragonFight`):
/// `EndGatewayFeature.place` with `EndGatewayConfiguration.delayedExitSearch()`
/// (no exit, exact false — the gateway picks its exit on first use, which the
/// port's block-entity layer does not model yet).
pub fn place_gateway_delayed(level: &mut Level, pos: BlockPos) {
    for p in between_closed(pos.offset(-1, -2, -1), pos.offset(1, 2, 1)) {
        let same_x = p.x == pos.x;
        let same_y = p.y == pos.y;
        let same_z = p.z == pos.z;
        let end = (p.y - pos.y).wrapping_abs() == 2;
        let state = if same_x && same_y && same_z {
            // `this.setBlock(level, immutable, END_GATEWAY.defaultBlockState())`
            // (`EndGatewayFeature`).
            block("minecraft:end_gateway")
        } else if same_y {
            block("minecraft:air")
        } else if end && same_x && same_z {
            block("minecraft:bedrock")
        } else if (same_x || same_z) && !end {
            block("minecraft:bedrock")
        } else {
            block("minecraft:air")
        };
        set_block(level, p, state);
    }
}

/// `EndIslandFeature.place` at an exact origin (`EndIslandFeature`)
/// — the `end_island` configured feature the gateway exit falls back to when
/// no `end_stone` spawn exists in the target chunk
/// (`TheEndGatewayBlockEntity`). Same geometry as
/// `worldgen::feature::end::place_end_island`, unrolled here because the live
/// call has no `FeaturePlaceContext`.
pub fn place_end_island_live(level: &mut Level, origin: BlockPos) {
    let mut size = level.world_ticks.random.next_int_bound(3) as f32 + 4.0;
    let mut y = 0;
    while size > 0.5 {
        // `Mth.floor(-size)` / `Mth.ceil(size)` (`Mth`) —
        // the same helpers the worldgen end-island port uses.
        let min = mc_worldgen::mth::floor_f32(-size);
        let max = -mc_worldgen::mth::floor_f32(-size);
        for x in min..=max {
            for z in min..=max {
                if (x * x + z * z) as f32 <= (size + 1.0) * (size + 1.0) {
                    set_block(level, origin.offset(x, y, z), block("minecraft:end_stone"));
                }
            }
        }
        size -= level.world_ticks.random.next_int_bound(2) as f32 + 0.5;
        y -= 1;
    }
}

/// `EndSpikeFeature.placeSpike` against the live level — returns the crystal
/// spawn position (`Some`) when the spike carries a crystal
/// (`EndSpikeFeature`).
///
/// `seed` + `crystal_invulnerable` mirror the live feature's
/// `RandomSource.create()` draw and `EndSpikeConfiguration.crystalInvulnerable`
/// both configure the crystal ENTITY, which the frozen split
/// spawns in [`spawn_spike_crystal`] (the caller passes the same flag; the
/// ported entity model carries no spawn yaw). The block half below is
/// flag-independent, exactly as in vanilla.
pub fn place_end_spike_live(
    level: &mut Level,
    seed: i64,
    spike: &EndSpike,
    crystal_invulnerable: bool,
) -> Option<Vec3> {
    let _ = (seed, crystal_invulnerable);
    let radius = spike.radius;

    for p in between_closed(
        BlockPos::new(spike.center_x - radius, level.spec.min_y, spike.center_z - radius),
        BlockPos::new(spike.center_x + radius, spike.height + 10, spike.center_z + radius),
    ) {
        // `p.distToLowCornerSqr(centerX, p.getY(), centerZ) <= radius*radius + 1
        //  && p.getY() < spike.getHeight()` (`EndSpikeFeature`).
        if dist_to_low_corner_sqr(p, spike.center_x, p.y, spike.center_z)
            <= (radius * radius + 1) as f64
            && p.y < spike.height
        {
            set_block(level, p, block("minecraft:obsidian"));
        } else if p.y > 65 {
            set_block(level, p, block("minecraft:air"));
        }
    }

    // Guarded spikes get their 5×5×4 iron-bar cage (`EndSpikeFeature`).
    if spike.guarded {
        for dx in -2i32..=2 {
            for dz in -2i32..=2 {
                for dy in 0..=3 {
                    let is_x_side = dx.abs() == 2;
                    let is_z_side = dz.abs() == 2;
                    let top = dy == 3;
                    if !(is_x_side || is_z_side || top) {
                        continue;
                    }
                    let x_edge = dx == -2 || dx == 2 || top;
                    let z_edge = dz == -2 || dz == 2 || top;
                    // `Blocks.IRON_BARS.defaultBlockState().setValue(NORTH, ...)`
                    // chain (`EndSpikeFeature`).
                    let state = set_prop(
                        set_prop(
                            set_prop(
                                set_prop(block("minecraft:iron_bars"), "north", bool_str(x_edge && dz != -2)),
                                "south",
                                bool_str(x_edge && dz != 2),
                            ),
                            "west",
                            bool_str(z_edge && dx != -2),
                        ),
                        "east",
                        bool_str(z_edge && dx != 2),
                    );
                    set_block(
                        level,
                        BlockPos::new(
                            spike.center_x + dx,
                            spike.height + dy,
                            spike.center_z + dz,
                        ),
                        state,
                    );
                }
            }
        }
    }

    // `endCrystal.snapTo(centerX + 0.5, height + 1, centerZ + 0.5, ...)`
    // (`EndSpikeFeature`) — the crystal's feet.
    let feet = Vec3::new(
        spike.center_x as f64 + 0.5,
        spike.height as f64 + 1.0,
        spike.center_z as f64 + 0.5,
    );
    // `BlockPos.containing(feet)` = floor per axis; `this.setBlock(level,
    // crystalPos.below(), BEDROCK)` + `this.setBlock(level, crystalPos,
    // FireBlock.getState(level, crystalPos))` (`EndSpikeFeature`)
    // are part of the `addFreshEntity` block, so they are written with the
    // entity spawn half (`spawn_spike_crystal`).
    let half_y = Kinematics::default_half_extents(CRYSTAL_TYPE).y;
    Some(Vec3::new(feet.x, feet.y + half_y, feet.z))
}

/// `'true'/'false'` for `StateHolder.setValue` (BooleanProperty).
fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// Spawn the spike crystal entity via the crystal module (server-side half
/// of `EndSpikeFeature.placeSpike`'s `EndCrystal` spawn,
/// `EndSpikeFeature`).
///
/// `pos` is the crystal's spawn CENTER as returned by
/// [`place_end_spike_live`]; the bedrock under the crystal and the fire at
/// its block position are part of the same vanilla block
/// (`EndSpikeFeature`), so they are written here in the vanilla
/// order (entity first, then the two blocks read off its `blockPosition()`).
pub fn spawn_spike_crystal(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    invulnerable: bool,
) -> i32 {
    let eid = server.spawn_crystal( level, pos, invulnerable, None);
    // `BlockPos crystalPos = endCrystal.blockPosition()` — the crystal's
    // feet block (`Vec3` → floor per axis).
    let half_y = Kinematics::default_half_extents(CRYSTAL_TYPE).y;
    let feet_y = pos.y - half_y;
    let crystal_pos = BlockPos::new(pos.x.floor() as i32, feet_y.floor() as i32, pos.z.floor() as i32);
    // `this.setBlock(level, crystalPos.below(), BEDROCK)`.
    let below = BlockPos::new(crystal_pos.x, crystal_pos.y - 1, crystal_pos.z);
    server.set_block(
        level,
        below,
        block("minecraft:bedrock"),
        beichen_world::update::flags::UPDATE_ALL,
    );
    // `this.setBlock(level, crystalPos, FireBlock.getState(level, crystalPos))`.
    let fire = beichen_world::fire::state_for_position(&mut server.level_ctx(level), crystal_pos);
    server.set_block(
        level,
        crystal_pos,
        fire,
        beichen_world::update::flags::UPDATE_ALL,
    );
    eid
}
