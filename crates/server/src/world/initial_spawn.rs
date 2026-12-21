//! `MinecraftServer.setInitialSpawn` (`MinecraftServer`): the
//! world spawn of a NEW world, chosen once when the overworld's level data is
//! not yet `initialized` (`MinecraftServer`).
//!
//! 1. The climate pick: `randomState().sampler().findSpawnPosition()`
//!    (`Climate.SpawnFinder`, [`mc_worldgen::climate::find_spawn_position`])
//!    gives the first spawn chunk.
//! 2. The spawn is set to that chunk's origin + `(8, getSpawnHeight, 8)`;
//!    `ChunkGenerator.getSpawnHeight` is 64 for the noise generator
//!    (`ChunkGenerator`, not overridden by
//!    `NoiseBasedChunkGenerator`).
//! 3. An 11×11 chunk spiral around it asks `PlayerSpawnFinder.getSpawnPosInChunk`
//!    (`PlayerSpawnFinder`) for a standable column; the first hit
//!    becomes the spawn.
//!
//! Vanilla loads each spiral chunk with a blocking `level.getChunk`, before
//! any player can connect. The port does the same here, from `Server::new`:
//! [`load_chunk_at_boot`] runs the server's own chunk-IO phase until the
//! chunk is resident.

use std::time::{Duration, Instant};

use mc_data::math::{BlockPos, ChunkPos};

use crate::server::Server;

/// `ChunkGenerator.getSpawnHeight` for the noise generator
/// (`ChunkGenerator`).
const SPAWN_HEIGHT: i32 = 64;

/// Wall-clock bound on one blocking chunk load at boot. Vanilla has none; this only
/// keeps a wedged generator from hanging the boot forever. A debug-build
/// generation of a chunk and its decoration ring takes tens of seconds on a
/// loaded host, so the bound is far above that.
const LOAD_GUARD: Duration = Duration::from_secs(600);

/// Wall-clock bound on one blocking chunk load on the command path. Measured with a release `beichenmc` (the
/// `hygiene` worktree's build, generate profile, same chunk path) on this 12-vCPU build host at load average 7-18:
/// five far-apart cold `forceload add`s took 0.71-1.46 s each, ring included. Sixty seconds is over 40 times the
/// slowest, still covers a debug build (the boot comment's "tens of seconds"), and bounds how long a wedged
/// generator can hold the tick thread.
const COMMAND_LOAD_GUARD: Duration = Duration::from_secs(60);

/// Run `setInitialSpawn` for the overworld and mark the level data
/// initialized (`MinecraftServer`).
pub fn set_initial_spawn(server: &mut Server) {
    // Boot-phase timing: vanilla prints `Preparing spawn area: N%` for the same
    // work (`LevelLoadListener`), and this line is the port's only account of
    // how long the spawn search took and how many chunk generations it cost.
    let started = std::time::Instant::now();
    if let Some(flat_y) = server
        .overworld()
        .world
        .generator
        .as_ref()
        .and_then(|g| g.flat_spawn_height())
    {
        let spawn = spawn_pos_in_chunk(server, ChunkPos::new(0, 0))
            .unwrap_or_else(|| BlockPos::new(8, flat_y, 8));
        let dat = &mut server.overworld_mut().world.level_dat;
        dat.spawn = spawn;
        dat.spawn_yaw = 0.0;
        dat.spawn_pitch = 0.0;
        dat.initialized = true;
        tracing::info!(
            "new flat world: initial spawn {spawn:?} ({} ms)",
            started.elapsed().as_millis()
        );
        return;
    }
    let (x, z) = climate_spawn(server);
    let climate_ms = started.elapsed().as_millis();
    let spawn_chunk = ChunkPos::new(x >> 4, z >> 4);
    // `height < level.getMinY()` cannot happen for the fixed 64.
    let mut spawn = BlockPos::new(spawn_chunk.x * 16 + 8, SPAWN_HEIGHT, spawn_chunk.z * 16 + 8);
    // `for (int i = 0; i < Mth.square(11); i++)` (`MinecraftServer`).
    let (mut dx_off, mut dz_off, mut step_x, mut step_z) = (0i32, 0i32, 0i32, -1i32);
    let mut candidates = 0u32;
    for _ in 0..121 {
        if (-5..=5).contains(&dx_off) && (-5..=5).contains(&dz_off) {
            let pos = ChunkPos::new(spawn_chunk.x + dx_off, spawn_chunk.z + dz_off);
            candidates += 1;
            if let Some(found) = spawn_pos_in_chunk(server, pos) {
                spawn = found;
                break;
            }
        }
        if dx_off == dz_off || (dx_off < 0 && dx_off == -dz_off) || (dx_off > 0 && dx_off == 1 - dz_off) {
            let old = step_x;
            step_x = -step_z;
            step_z = old;
        }
        dx_off += step_x;
        dz_off += step_z;
    }
    let dat = &mut server.overworld_mut().world.level_dat;
    // `RespawnData.of(dimension, pos, 0.0F, 0.0F)`.
    dat.spawn = spawn;
    dat.spawn_yaw = 0.0;
    dat.spawn_pitch = 0.0;
    dat.initialized = true;
    tracing::info!(
        "new world: initial spawn {spawn:?} (climate pick ({x}, {z}); climate sampler {climate_ms} ms, \
         {candidates} candidate chunk(s), spawn search {} ms)",
        started.elapsed().as_millis()
    );
}

/// `chunkSource.randomState().sampler().findSpawnPosition()`
/// (`MinecraftServer`) for the overworld's noise settings and seed.
fn climate_spawn(server: &Server) -> (i32, i32) {
    let level = server.overworld();
    let data = &level.worldgen_data;
    let settings = data.settings_for_preset(crate::server::preset_for(&level.dimension));
    let wg_config = level.world.worldgen_config;
    let eff_seed = wg_config.effective_seed(level.world.level_dat.seed);
    let rs = mc_worldgen::random_state::RandomState::from_data_with_profile(
        data,
        &settings,
        eff_seed,
        wg_config.profile,
    );
    let sampler = mc_worldgen::climate::Sampler::from_router(rs.router());
    mc_worldgen::climate::find_spawn_position(&rs.spawn_target(), &sampler)
}

/// `PlayerSpawnFinder.getSpawnPosInChunk` (`PlayerSpawnFinder`):
/// the first column, x outer and z inner, that `getLevelRespawnPos` accepts.
fn spawn_pos_in_chunk(server: &mut Server, pos: ChunkPos) -> Option<BlockPos> {
    if let Err(e) = load_chunk_at_boot(server, crate::level::LevelId::OVERWORLD, pos) {
        tracing::warn!("initial spawn: {e}; skipping it");
        return None;
    }
    let world = &server.overworld().world;
    let chunk = &world.chunk(pos)?.chunk;
    let min_y = world.range.min_y;
    for lx in 0..16usize {
        for lz in 0..16usize {
            if let Some(found) = level_respawn_pos(chunk, min_y, pos.x * 16 + lx as i32, pos.z * 16 + lz as i32) {
                return Some(found);
            }
        }
    }
    None
}

/// `PlayerSpawnFinder.getLevelRespawnPos` (`PlayerSpawnFinder`)
/// for a level without a ceiling (the overworld): scan down from just above
/// the `MOTION_BLOCKING` top, stop at the first fluid, and stand on the first
/// block whose collision shape covers its top face. A column whose
/// `WORLD_SURFACE` is not above its `MOTION_BLOCKING` but is above its
/// `OCEAN_FLOOR` (a column topped by non-motion-blocking cover over a
/// floor, e.g. water) is rejected outright.
///
/// `ChunkAccess.getHeight` is `getFirstAvailable - 1` (`ChunkAccess`).
fn level_respawn_pos(chunk: &mc_world::chunk::Chunk, min_y: i32, x: i32, z: i32) -> Option<BlockPos> {
    let (lx, lz) = ((x & 15) as usize, (z & 15) as usize);
    let top_y = chunk.motion_blocking_first_available(lx, lz) - 1;
    if top_y < min_y {
        return None;
    }
    let surface = chunk.surface_first_available(lx, lz) - 1;
    // `HEIGHTMAP_KINDS` order: `WORLD_SURFACE`, `OCEAN_FLOOR`, … (`heightmap.rs`).
    let ocean_floor = chunk.heightmaps[1].first_available(lx, lz) - 1;
    if surface <= top_y && surface > ocean_floor {
        return None;
    }
    for y in (min_y..=top_y + 1).rev() {
        let state = chunk.get_block(BlockPos::new(x, y, z));
        if state.physics().has_fluid {
            break;
        }
        if collision_face_full_up(state) {
            return Some(BlockPos::new(x, y + 1, z));
        }
    }
    None
}

/// `Block.isFaceFull(state.getCollisionShape(level, pos), Direction.UP)`
/// (`Block`): the collision boxes that reach the top face cover
/// the whole unit square.
fn collision_face_full_up(state: mc_data::block::BlockState) -> bool {
    let top: Vec<_> = state.collision_shape().iter().filter(|b| b.max_y >= 1.0).collect();
    if top.is_empty() {
        return false;
    }
    // Split the square on every box edge and require each cell to be inside
    // some box: exact for the axis-aligned boxes shapes are made of.
    let mut xs: Vec<f64> = vec![0.0, 1.0];
    let mut zs: Vec<f64> = vec![0.0, 1.0];
    for b in &top {
        xs.extend([b.min_x.clamp(0.0, 1.0), b.max_x.clamp(0.0, 1.0)]);
        zs.extend([b.min_z.clamp(0.0, 1.0), b.max_z.clamp(0.0, 1.0)]);
    }
    xs.sort_by(f64::total_cmp);
    xs.dedup();
    zs.sort_by(f64::total_cmp);
    zs.dedup();
    xs.windows(2).all(|xw| {
        let mx = (xw[0] + xw[1]) * 0.5;
        zs.windows(2).all(|zw| {
            let mz = (zw[0] + zw[1]) * 0.5;
            top.iter().any(|b| b.min_x <= mx && mx <= b.max_x && b.min_z <= mz && mz <= b.max_z)
        })
    })
}

/// A chunk that did not become resident within its wait budget. Vanilla's `getChunk` blocks until the chunk is
/// resident and cannot fail, so there is no vanilla message for this: a command that gets it reports a failure
/// and never claims the work happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChunkLoadFailed {
    pub(crate) pos: ChunkPos,
    pub(crate) budget: Duration,
}

impl std::fmt::Display for ChunkLoadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "chunk [{}, {}] did not load within {:?}", self.pos.x, self.pos.z, self.budget)
    }
}

/// The chunk-IO surface a blocking load drives: [`Server`] is the live one, the unit tests use a fake.
pub(crate) trait ChunkLoader {
    /// The chunk is installed in the level.
    fn resident(&self, level: crate::level::LevelId, pos: ChunkPos) -> bool;
    /// Queue the load (`World::request_load`).
    fn request(&mut self, level: crate::level::LevelId, pos: ChunkPos);
    /// One chunk-IO phase (`Server::chunk_io_tick`).
    fn pump(&mut self);
}

impl ChunkLoader for Server {
    fn resident(&self, level: crate::level::LevelId, pos: ChunkPos) -> bool {
        self.level(level).world.chunk(pos).is_some()
    }
    fn request(&mut self, level: crate::level::LevelId, pos: ChunkPos) {
        self.level_mut(level).world.request_load(pos);
    }
    fn pump(&mut self) {
        self.chunk_io_tick();
    }
}

/// `level.getChunk(x, z)`: queue the load and drive the chunk-IO phase (region installs, generator installs) until
/// the chunk is resident, or fail once `budget` has passed. Vanilla's `getChunk` waits for the chunk and cannot fail
/// (`ServerLevel.setChunkForced`, `ServerLevel`; `Level.getBlockState`, `Level`), so the
/// budget only keeps a wedged generator from hanging the server.
pub(crate) fn await_chunk<L: ChunkLoader>(
    loader: &mut L,
    level: crate::level::LevelId,
    pos: ChunkPos,
    budget: Duration,
) -> Result<(), ChunkLoadFailed> {
    if loader.resident(level, pos) {
        return Ok(());
    }
    let started = Instant::now();
    loader.request(level, pos);
    let deadline = started + budget;
    let mut io_ticks = 0u32;
    loop {
        loader.pump();
        io_ticks += 1;
        if loader.resident(level, pos) {
            let elapsed = started.elapsed();
            if elapsed >= Duration::from_secs(1) {
                tracing::info!("chunk {pos:?} resident after {elapsed:?} ({io_ticks} chunk-io passes)");
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(ChunkLoadFailed { pos, budget });
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Boot path: the spawn search waits up to [`LOAD_GUARD`] for each of its chunks, before any player connects
/// (`MinecraftServer.setInitialSpawn`, `MinecraftServer`).
pub(crate) fn load_chunk_at_boot(server: &mut Server, level: crate::level::LevelId, pos: ChunkPos) -> Result<(), ChunkLoadFailed> {
    await_chunk(server, level, pos, LOAD_GUARD)
}

/// Command path (`forceload add`, `fill`, `clone`, `spreadplayers`): waits up to [`COMMAND_LOAD_GUARD`].
pub(crate) fn load_chunk_for_command(server: &mut Server, level: crate::level::LevelId, pos: ChunkPos) -> Result<(), ChunkLoadFailed> {
    await_chunk(server, level, pos, COMMAND_LOAD_GUARD)
}

/// [`load_chunk_for_command`] over `chunks` in order, stopping at the first chunk that does not load.
pub(crate) fn load_chunks_for_command(server: &mut Server, level: crate::level::LevelId, chunks: &[ChunkPos]) -> Result<(), ChunkLoadFailed> {
    chunks.iter().try_for_each(|&pos| load_chunk_for_command(server, level, pos))
}

#[cfg(test)]
mod tests {
    use super::collision_face_full_up;
    use mc_data::block::BlockState;

    fn state(name: &str) -> BlockState {
        crate::command::world_cmds::parse_block_state(name).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// Full cubes and shapes whose top is full count; a bottom slab, a carpet
    /// and air do not (their collision never reaches y = 1), and neither does
    /// a bottom-half stair (its step covers half the top face).
    #[test]
    fn the_up_face_test_follows_the_collision_shape() {
        assert!(collision_face_full_up(state("minecraft:grass_block")));
        assert!(collision_face_full_up(state("minecraft:oak_slab[type=top]")));
        assert!(!collision_face_full_up(state("minecraft:oak_slab[type=bottom]")));
        assert!(!collision_face_full_up(state("minecraft:air")));
        assert!(!collision_face_full_up(state("minecraft:white_carpet")));
        assert!(!collision_face_full_up(state("minecraft:oak_stairs[half=bottom]")));
        assert!(collision_face_full_up(state("minecraft:oak_leaves")), "leaves collide as a full cube");
    }
}

/// The wait behind every blocking load: a resident chunk costs nothing, a missing one is requested once and then
/// driven by chunk-IO passes until it is installed or the budget is spent.
#[cfg(test)]
mod load_tests {
    use super::{await_chunk, ChunkLoadFailed, ChunkLoader};
    use crate::level::LevelId;
    use mc_data::math::ChunkPos;
    use std::time::Duration;

    /// A loader whose chunk becomes resident once `pumps` reaches `after`; `None` never loads it.
    struct Fake {
        after: Option<u32>,
        pumps: u32,
        requests: u32,
    }

    impl ChunkLoader for Fake {
        fn resident(&self, _: LevelId, _: ChunkPos) -> bool {
            self.after.is_some_and(|n| self.pumps >= n)
        }
        fn request(&mut self, _: LevelId, _: ChunkPos) {
            self.requests += 1;
        }
        fn pump(&mut self) {
            self.pumps += 1;
        }
    }

    const POS: ChunkPos = ChunkPos { x: 3, z: -7 };

    #[test]
    fn a_resident_chunk_is_not_requested_or_pumped() {
        let mut loader = Fake { after: Some(0), pumps: 0, requests: 0 };
        assert_eq!(await_chunk(&mut loader, LevelId::OVERWORLD, POS, Duration::ZERO), Ok(()));
        assert_eq!((loader.requests, loader.pumps), (0, 0));
    }

    #[test]
    fn a_chunk_that_loads_within_the_budget_is_resident_after_its_passes() {
        let mut loader = Fake { after: Some(3), pumps: 0, requests: 0 };
        assert_eq!(await_chunk(&mut loader, LevelId::OVERWORLD, POS, Duration::from_secs(600)), Ok(()));
        assert_eq!((loader.requests, loader.pumps), (1, 3));
    }

    /// The failure names the chunk and the budget, after exactly one request and the passes the budget allowed.
    #[test]
    fn a_chunk_that_never_loads_fails_once_the_budget_is_spent() {
        let mut loader = Fake { after: None, pumps: 0, requests: 0 };
        let err = await_chunk(&mut loader, LevelId::OVERWORLD, POS, Duration::ZERO);
        assert_eq!(err, Err(ChunkLoadFailed { pos: POS, budget: Duration::ZERO }));
        assert_eq!(loader.requests, 1);
    }

    /// A chunk that would load, but only after the budget, is still a failure: the budget bounds the wait.
    #[test]
    fn a_chunk_that_loads_after_the_budget_is_a_failure() {
        let mut loader = Fake { after: Some(5), pumps: 0, requests: 0 };
        assert!(await_chunk(&mut loader, LevelId::OVERWORLD, POS, Duration::ZERO).is_err());
        assert!(loader.pumps < 5);
    }
}
