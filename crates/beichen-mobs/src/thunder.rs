//! `ServerLevel.tickThunder` (`ServerLevel`) — the lightning
//! strikes of a thunderstorm.
//!
//! Per block-ticking chunk, during rain AND thunder:
//!
//! ```java
//! if (random.nextInt(100000) == 0) {
//!    BlockPos pos = findLightningTargetAround(getBlockRandomPos(minX, 0, minZ, 15));
//!    if (isRainingAt(pos)) {
//!       boolean trap = spawnMobs && random.nextDouble() < effectiveDifficulty * 0.01
//!                      && !below(pos).is(LIGHTNING_RODS);
//!       if (trap) { skeleton horse at pos }
//!       bolt at pos, visualOnly = trap
//!    }
//! }
//! ```
//!
//! `findLightningTargetAround` prefers a lightning rod within 128
//! blocks whose y is one below the WORLD_SURFACE height (the POI gate), then
//! the highest living entity in the column box, then the heightmap position.
//!
//! The `nextInt(100000)` draw happens only when it is actually raining and
//! thundering, so a clear world burns no randomness here.

use beichen_player::entity::store::EntData;
use mc_data::math::{Aabb, BlockPos, Vec3};

use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;

/// Heightmap index for `MOTION_BLOCKING` in `mc_world::Chunk::heightmaps`
/// (`mc_world::heightmap::HEIGHTMAP_KINDS` order).
const MOTION_BLOCKING: usize = 2;
/// Heightmap index for `WORLD_SURFACE` (the lightning-rod POI gate).
const WORLD_SURFACE: usize = 0;

/// The `THUNDER` system: `ServerLevel.tick` → `chunkSource.tick` runs
/// `tickThunder(chunk)` for every block-ticking chunk
/// (`ServerLevel`). Independent of the spawning gamerules: a
/// storm bolts the ground even with `doMobSpawning` off.
pub fn thunder_tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        let chunks: Vec<mc_data::math::ChunkPos> =
            server.level(id).world.tickets().block_ticking().to_vec();
        for cp in chunks {
            tick_thunder(server, id, cp);
        }
    }
}

/// Run `tickThunder` over one block-ticking chunk. Returns the strikes.
pub fn tick_thunder(server: &mut beichen_state::ServerState, level: LevelId, cp: mc_data::math::ChunkPos) -> usize {
    let raining = server.level(level).world.weather.raining;
    let thundering = server.level(level).world.weather.thundering;
    if !raining || !thundering {
        return 0;
    }
    // `this.random.nextInt(100000) == 0` — one draw, only inside the storm.
    let hit = {
        let rng = &mut server.level_mut(level).world_ticks.random;
        rng.next_int_bound(100_000) == 0
    };
    if !hit {
        return 0;
    }
    strike_chunk(server, level, cp)
}

/// The strike after the 1-in-100000 roll (`ServerLevel.tickThunder`, `ServerLevel`): the random
/// position in the chunk, the target, the rain check, the trap roll and the bolt. The parity probe drives it
/// directly with the roll forced.
pub fn strike_chunk(server: &mut beichen_state::ServerState, level: LevelId, cp: mc_data::math::ChunkPos) -> usize {
    let start = {
        let wt = &mut server.level_mut(level).world_ticks;
        wt.block_random_pos(cp.x << 4, 0, cp.z << 4, 15)
    };
    let target = find_lightning_target_around(server, level, start);
    if !is_raining_at(server, level, target) {
        return 0;
    }
    // `getCurrentDifficultyAt(pos).getEffectiveDifficulty()` (`ServerLevel`): the float
    // effective difficulty of the position's `DifficultyInstance` (`ServerLevel`).
    let effective_difficulty = crate::spawning::difficulty_instance(server, level, target).effective();
    let spawn_mobs = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::SPAWN_MOBS,
    );
    let below_is_rod = server
        .level(level)
        .world
        .block_state(BlockPos::new(target.x, target.y - 1, target.z))
        .block()
        .is_in_tag("minecraft:lightning_rods");
    // `&& !below.is(LIGHTNING_RODS)` (`ServerLevel`).
    let trap = if spawn_mobs {
        // `this.random.nextDouble() < difficulty.getEffectiveDifficulty() * 0.01`
        // (`ServerLevel`) on the LEVEL's random.
        let rng = &mut server.level_mut(level).world_ticks.random;
        rng.next_double() < effective_difficulty as f64 * 0.01
    } else {
        false
    } && !below_is_rod;
    if trap {
        // `SkeletonHorse.setTrap(true)` on a new horse (`ServerLevel`).
        crate::mobs::skeleton_trap::spawn_storm_trap(
            server,
            level,
            Vec3::new(target.x as f64, target.y as f64, target.z as f64),
        );
    }
    beichen_gameplay_world::lightning::spawn_lightning(
        server,
        level,
        Vec3::new(target.x as f64 + 0.5, target.y as f64, target.z as f64 + 0.5),
        trap,
        None,
    );
    1
}

/// `ServerLevel.findLightningTargetAround`: the rod, then the
/// highest living entity under open sky in the column box, then the heightmap
/// position (lifted two above the build floor).
pub fn find_lightning_target_around(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> BlockPos {
    let center = heightmap_pos(server, level, MOTION_BLOCKING, pos);
    if let Some(rod) = find_lightning_rod(server, level, center) {
        return rod;
    }
    // `AABB.encapsulatingFullBlocks(center, center.atY(getMaxY() + 1)).inflate(3)`
    // (`ServerLevel`): the full-block box runs to `getMaxY() + 2`, then every side grows by 3.
    let min_y = server.level(level).spec.min_y;
    let max_y = server.level(level).spec.max_y;
    let box_ = Aabb {
        min_x: center.x as f64 - 3.0,
        min_y: center.y as f64 - 3.0,
        min_z: center.z as f64 - 3.0,
        max_x: (center.x + 1) as f64 + 3.0,
        max_y: (max_y + 2) as f64 + 3.0,
        max_z: (center.z + 1) as f64 + 3.0,
    };
    let mut candidates: Vec<BlockPos> = Vec::new();
    // `getEntitiesOfClass(LivingEntity.class, search, input -> input.isAlive() && canSeeSky(...))`
    // (`ServerLevel`): mobs and armor stands first, then players.
    for e in server.level(level).entities.iter() {
        if e.removed {
            continue;
        }
        let living = match &e.data {
            EntData::Mob(m) => !(m.living.dead || m.living.is_dead_or_dying()),
            _ => matches!(e.kind, beichen_player::entity::store::EntityKind::ArmorStand),
        };
        if !living || !box_.intersects(&crate::entities::entity_aabb_for_test(e.kind, e.pos)) {
            continue;
        }
        // `entity.blockPosition()` is the FEET cell (`Entity`); `e.pos` is the box centre.
        let feet = block_pos_floor(e.feet_pos());
        if can_see_sky(server, level, feet) {
            candidates.push(feet);
        }
    }
    for p in server.players().players.values() {
        if p.level != level || p.dead || !box_.intersects(&beichen_combat::health::player_hitbox(p.pos)) {
            continue;
        }
        let feet = block_pos_floor(p.pos);
        if can_see_sky(server, level, feet) {
            candidates.push(feet);
        }
    }
    if !candidates.is_empty() {
        // `entities.get(this.random.nextInt(entities.size()))`.
        let rng = &mut server.level_mut(level).world_ticks.random;
        let idx = rng.next_int_bound(candidates.len() as i32) as usize;
        return candidates[idx.min(candidates.len() - 1)];
    }
    if center.y == min_y - 1 {
        return BlockPos::new(center.x, center.y + 2, center.z);
    }
    center
}

/// `ServerLevel.findLightningRod` (`ServerLevel`): the closest rod within 128
/// blocks whose y is one below its column's WORLD_SURFACE height, returned as the cell ABOVE it.
/// The height test is the POI search's own filter (`PoiManager.findClosest`'s position
/// predicate), so the closest rod that PASSES it wins, not the closest rod overall.
fn find_lightning_rod(server: &mut beichen_state::ServerState, level: LevelId, center: BlockPos) -> Option<BlockPos> {
    let lvl = server.level_mut(level);
    let min_y = lvl.spec.min_y;
    let world = &lvl.world;
    let rods = lvl.poi.find_all_closest_first_with_type(
        |ty| ty.name == "minecraft:lightning_rod",
        |pos| pos.y == surface_y(world, min_y, pos) - 1,
        center,
        128,
        beichen_world::poi::Occupancy::Any,
    );
    rods.first().map(|(pos, _)| BlockPos::new(pos.x, pos.y + 1, pos.z))
}

/// `Level.getHeight(WORLD_SURFACE, x, z)` (`Level`): the column's first available
/// height, or the build floor for an unloaded chunk.
fn surface_y(world: &beichen_world::state::World, min_y: i32, pos: BlockPos) -> i32 {
    world
        .chunk(mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4))
        .map_or(min_y, |lc| {
            lc.chunk.heightmaps[WORLD_SURFACE].first_available((pos.x & 15) as usize, (pos.z & 15) as usize)
        })
}

/// `Level.getHeightmapPos(type, pos)` (`Level`).
fn heightmap_pos(server: &beichen_state::ServerState, level: LevelId, kind: usize, pos: BlockPos) -> BlockPos {
    let world = &server.level(level).world;
    let Some(lc) = world.chunk(mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4)) else {
        return pos;
    };
    let y = lc.chunk.heightmaps[kind].first_available((pos.x & 15) as usize, (pos.z & 15) as usize);
    BlockPos::new(pos.x, y, pos.z)
}

/// `BlockAndLightGetter.canSeeSky` (`BlockAndLightGetter`): the SKY light at the cell is 15.
fn can_see_sky(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    beichen_world::blocks::misc::sky_light_of(&server.level(level).world, pos) >= 15
}

/// `Entity.blockPosition()`: the floor of each coordinate (`Entity`).
fn block_pos_floor(pos: Vec3) -> BlockPos {
    BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32)
}

fn is_raining_at(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let (raining, sea) = {
        let l = server.level(level);
        (l.world.weather.raining, l.spec.sea_level)
    };
    beichen_world::weather::is_raining_at(&server.level_ctx(level), raining, pos, sea)
}

