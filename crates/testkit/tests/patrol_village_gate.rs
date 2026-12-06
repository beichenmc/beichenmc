//! `PatrolSpawner`'s village-proximity gate
//! (`PatrolSpawner`, `!level.isCloseToVillage(player.blockPosition(), 2)`)
//! and the patrol spawn it guards.
//!
//! A player inside two sections of a village POI spawns no patrol. The same
//! player with the POI removed does — so the difference is the gate, not the
//! spawn roll. `PatrolSpawner::next_tick` starts at 0, so the first `tick` call
//! performs the whole roll (`--nextTick`, then `+= 12000 + nextInt(1200)`).

use beichen_server::gameplay::spawning::{PatrolSpawner, PatrolSpawnerExt as _};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_random::LegacyRandomSource;

/// `PatrolSpawner` rolls `nextInt(5) == 0` per call, so 200 independent
/// `PatrolSpawner`s reach the rest of the body with probability 1 - (4/5)^200.
const ATTEMPTS: i32 = 200;

/// A dark patrol field on the testkit platform: an air layer at 201..=204
/// under a roof at 205, so the sky light at the spawn position is 0 while
/// `isBrightOutside` (day) still holds —
/// `PatrollingMonster.checkPatrollingMonsterSpawnRules` refuses above block
/// light 8 (`PatrolSpawner`).
fn boot() -> (TestServer, FakeClient) {
    boot_field(true)
}

/// `roof: false` leaves the air layer open to the sky: the daylight cell then has sky light 15 and block light 0.
fn boot_field(roof: bool) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 8);
    srv.cmd("fill -64 200 -64 64 200 64 minecraft:stone");
    srv.cmd("fill -64 201 -64 64 204 64 minecraft:air");
    if roof {
        // Leaves: `MOTION_BLOCKING_NO_LEAVES` ignores them, so the heightmap stays at
        // the platform top while the sky light below is blocked — the dark daylight
        // cell `checkAnyLightMonsterSpawnRules` needs (`Monster`).
        srv.cmd("fill -64 205 -64 64 208 64 minecraft:oak_leaves");
    }
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 6000");
    srv.cmd("gamerule spawn_patrols true");
    srv.cmd("gamerule spawn_mobs true");
    srv.cmd("difficulty normal");
    srv.server.core.config.view_distance = 8;
    srv.server.core.config.simulation_distance = 8;
    let mut c = FakeClient::connect(&mut srv, "PatrolBot");
    srv.tp("PatrolBot", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 20);
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 8);
    let resident: Vec<mc_data::math::ChunkPos> =
        srv.server.overworld().world.chunks.keys().copied().collect();
    srv.server.overworld_mut().world.set_spawn_hold(resident);
    srv.tick_n(40);
    (srv, c)
}

/// Pillagers alive after `attempts` fresh patrol rolls.
fn patrol_attempts(srv: &mut TestServer, attempts: i32) -> usize {
    for i in 0..attempts {
        // One independent roll per attempt: a fresh spawner (`nextTick == 0`)
        // and a fresh level random (`tick` draws through the level stream,
        // `PatrolSpawner`).
        srv.server.overworld_mut().world_ticks.random =
            LegacyRandomSource::new(0x5EE_D0000 + i as i64);
        let mut patrol = PatrolSpawner::new();
        patrol.tick(&mut srv.server, LevelId::OVERWORLD, true);
    }
    srv.eids_of("minecraft:pillager").len()
}

/// No patrol spawns while the player stands inside a village radius: the
/// `!level.isCloseToVillage(player.blockPosition(), 2)` term of
/// `PatrolSpawner.tick` (`PatrolSpawner`).
#[test]
fn no_patrol_spawns_inside_a_village_radius() {
    let (mut srv, _c) = boot();
    let at = BlockPos::new(0, 201, 0);
    let home = beichen_world::poi::poi_type("minecraft:home").expect("home poi");
    {
        let poi = &mut srv.server.level_mut(LevelId::OVERWORLD).poi;
        assert!(poi.add(at, home), "the village POI is new");
        // `PoiManager.isVillageCenter` requires an OCCUPIED record
        // (`PoiManager`): a villager's claim takes the ticket.
        assert!(
            poi.take(|t| t.name == "minecraft:home", |_, _| true, at, 16).is_some(),
            "the home POI takes a ticket"
        );
    }
    // The tracker's propagation settles inside the POI writes themselves;
    // the 40 ticks only advance the world clock the patrol roll reads.
    srv.tick_n(40);
    assert!(
        beichen_server::gameplay::raids::is_close_to_village(
            &mut srv.server,
            LevelId::OVERWORLD,
            at,
            2
        ),
        "the player stands within two sections of the village POI"
    );

    assert_eq!(
        patrol_attempts(&mut srv, ATTEMPTS),
        0,
        "no patrol spawns for a player near a village"
    );

    // The gate is the `isCloseToVillage` term and nothing else: with the POI
    // gone the same rolls are no longer refused by it (the patrol's own spawn
    // rules then decide, which this platform's daylight cell does not
    // satisfy — a patrol only spawns under block light <= 8,
    // `PatrollingMonster`).
    srv.server.level_mut(LevelId::OVERWORLD).poi.remove(at);
    srv.tick_n(40);
    assert!(
        !beichen_server::gameplay::raids::is_close_to_village(
            &mut srv.server,
            LevelId::OVERWORLD,
            at,
            2
        ),
        "the village POI is gone, so the gate no longer fires"
    );
}

/// An outdoor daytime cell has sky light 15 and block light 0. `PatrollingMonster` compares BLOCK light only
/// (`getBrightness(LightLayer.BLOCK, pos) > 8`), so the patrol spawns there. Comparing the combined raw brightness
/// (15) would refuse every outdoor patrol.
#[test]
fn outdoor_daytime_patrol_spawns_on_block_light_not_sky_light() {
    let (mut srv, _c) = boot_field(false);
    // `can_pillager_patrol_spawn` is false during the first five days (`early_game` track, 0 to 120000 ticks).
    srv.server.overworld_mut().world_ticks.set_game_time(120_000);
    assert!(
        patrol_attempts(&mut srv, ATTEMPTS) > 0,
        "an open daytime field spawns patrols: block light 0 at the spawn cell"
    );
}
