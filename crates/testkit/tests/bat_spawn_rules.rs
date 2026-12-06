//! `Bat.checkBatSpawnRules` (`ambient/Bat`): a bat spawns only BELOW the
//! column's `WORLD_SURFACE` heightmap, on a `#bats_spawnable_on` block, in darkness
//! (`getMaxLocalRawBrightness(pos) <= nextInt(4)`), with a `nextBoolean` gate first. The
//! registration is `SpawnPlacements` (`Bat::checkBatSpawnRules`).
//!
//! Before the fix the bat row used the generic `Mob` predicate, which has no surface,
//! light or tag test, so a bat could spawn on open ground under the sky.

use beichen_server::gameplay::spawning::natural_spawn_rules_for_test;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::light::LightData;

/// `(block, sky)` light at `pos` (`LevelLightEngine.getRawBrightness` rows).
fn light_at(srv: &TestServer, pos: BlockPos) -> (i32, i32) {
    let world = &srv.server.overworld().world;
    let lc = world.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4)).expect("resident chunk");
    let idx = lc.chunk.light_index(pos.y >> 4).expect("light row");
    let layer = lc.chunk.light_for(idx);
    let get = |l: &LightData| match l {
        LightData::Absent => -1,
        l => l.get((pos.x & 15) as usize, (pos.y & 15) as usize, (pos.z & 15) as usize) as i32,
    };
    (get(&layer.block), get(&layer.sky))
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// The seeds the predicate draws from. Small consecutive seeds are unusable: their first
/// `nextBoolean` is the same for all of 0..64 (the seeds differ only in low bits), so the
/// spread multiples of the golden-ratio constant are used instead (31 of 64 give `false`).
fn allowed_seeds(srv: &TestServer, bat: u16, pos: BlockPos) -> usize {
    (0..64i64)
        .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15_u64 as i64) & i64::MAX)
        .filter(|&seed| natural_spawn_rules_for_test(&srv.server, LevelId::OVERWORLD, bat, pos, seed))
        .count()
}

#[test]
fn a_bat_is_refused_on_the_open_surface_and_allowed_in_a_dark_cave() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let bat = mc_data::entity::EntityType::from_name("minecraft:bat").expect("bat type").0;

    // A sealed 5x5x5 stone shell with a 3x3x3 air cave inside, centred on (0, 40, 0): the
    // cave floor (y=38 shell) is stone, the cave reads 0 block and 0 sky light, and the
    // platform above the column blocks the sky. The cave is below sea level (63).
    for x in -2..=2 {
        for y in 38..=42 {
            for z in -2..=2 {
                set(&mut srv, BlockPos::new(x, y, z), named("minecraft:stone"));
            }
        }
    }
    for x in -1..=1 {
        for y in 39..=41 {
            for z in -1..=1 {
                set(&mut srv, BlockPos::new(x, y, z), BlockState::AIR);
            }
        }
    }
    srv.tick_n(4);

    let surface = BlockPos::new(0, 201, 0);
    let cave = BlockPos::new(0, 39, 0);
    // Preconditions: the surface cell is open to the sky (the platform top is y=200, so
    // `WORLD_SURFACE` is 201 here); the cave cell is dark with stone beneath it.
    assert_eq!(light_at(&srv, surface).1, 15, "the surface cell is under open sky");
    assert_eq!(light_at(&srv, cave), (0, 0), "the cave cell is dark");
    assert!(
        srv.server.overworld().world.block_state(BlockPos::new(0, 38, 0)).is_in_tag("minecraft:bats_spawnable_on"),
        "the cave floor is a bat-spawnable block"
    );

    assert_eq!(
        allowed_seeds(&srv, bat, surface),
        0,
        "a bat is refused above WORLD_SURFACE even with the floor and sky light a bat can use"
    );
    assert!(
        allowed_seeds(&srv, bat, cave) > 0,
        "a bat is allowed in a dark cave below the surface on a bats_spawnable_on floor"
    );
}
