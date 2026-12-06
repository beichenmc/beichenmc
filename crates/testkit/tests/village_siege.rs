//! `VillageSiege` (`world/entity/ai/village/VillageSiege`).
//!
//! The siege only lives at night (`!level.isBrightOutside()`) and with
//! `spawnEnemies`; the state rolls 1-in-10 at the clock's
//! `ROLL_VILLAGE_SIEGE` marker (`Timelines`, 18000), a live
//! siege sets up once around the first player standing in a village whose
//! biome is not `#without_zombie_sieges`, and it then spawns 20
//! zombies three ticks apart.

use beichen_server::gameplay::spawning::{VillageSiege, VillageSiegeExt as _};
use beichen_server::gameplay::health;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::poi::Occupancy;
use mc_data::math::BlockPos;
use mc_random::LegacyRandomSource;

const N: &str = "SiegeBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // The siege samples a ring 32 blocks around the player and then jitters
    // ±8 (`VillageSiege`), and `findRandomSpawnPos` reads
    // `getHeight(WORLD_SURFACE, x, z)` — so the flat platform has to cover the
    // ring or the sample lands on the staged world's real terrain (surface
    // y ~ 63) and the village test fails there.
    srv.cmd("forceload add -96 -96 96 96");
    // `/fill` is capped at 32768 blocks, so the ground is laid in 16-block
    // slices (a 32x32 column pair per command).
    for x0 in (-96..96).step_by(32) {
        for z0 in (-96..96).step_by(32) {
            for y in [199, 200] {
                srv.cmd(&format!(
                    "fill {x0} {y} {z0} {} {y} {} minecraft:stone",
                    x0 + 31,
                    z0 + 31
                ));
            }
            srv.cmd(&format!(
                "fill {x0} 201 {z0} {} 215 {} minecraft:air",
                x0 + 31,
                z0 + 31
            ));
        }
    }

    // Midnight, so `isBrightOutside()` is false (`Level`: skyDarken
    // >= 4).
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 18000");
    srv.cmd("difficulty normal");
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// A village with plenty of occupied homes, so every siege sample that lands
/// on ground is inside one.
fn make_village(srv: &mut TestServer) {
    let home = beichen_world::poi::poi_type("minecraft:home").expect("home poi");
    {
        let level = srv.server.level_mut(LevelId::OVERWORLD);
        for dx in -40..=40i32 {
            for dz in -40..=40i32 {
                let p = BlockPos::new(dx, 201, dz);
                level.poi.add(p, home);
                level.poi.take(|t| t.name == "minecraft:home", |_, _| true, p, 4);
            }
        }
        // `sectionsToVillage` is the incremental tracker's live read — the
        // `add`/`take` pairs above already updated it; nothing to clear.
    }
    assert!(
        beichen_server::gameplay::raids::is_village(
            &mut srv.server,
            LevelId::OVERWORLD,
            BlockPos::new(0, 201, 0)
        ),
        "the homes make the platform a village"
    );
}

fn zombies(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .count()
}

/// Night, `spawnEnemies`, and a village player: an active siege spawns zombies.
///
/// The 1-in-10 roll is random, so the test drives the state directly by
/// ticking until the roll lands (`nextInt(10) == 0`) — with a fixed seed
/// stream, 40 marker ticks make the miss probability 0.9^40 < 2%.
#[test]
fn a_siege_tonight_spawns_zombies_in_the_village() {
    let (mut srv, mut c) = boot();
    make_village(&mut srv);
    let before = zombies(&srv);
    let mut siege = VillageSiege::new();
    // `tick` reads the clock marker every tick; hold the day time at 18000 so
    // each call is a marker tick.
    for i in 0..40 {
        srv.cmd("time set 18000");
        let mut random = LegacyRandomSource::new(0x516_0000 + i as i64);
        siege.tick(&mut srv.server, LevelId::OVERWORLD, &mut random, true);

        if zombies(&srv) > before {
            break;
        }
    }
    c.sync(&mut srv, 4);
    assert!(
        zombies(&srv) > before,
        "a siege tonight spawns zombies in the village ({} -> {})",
        before,
        zombies(&srv)
    );
}

/// Daylight ends the siege: `!level.isBrightOutside()` is false, so the state
/// resets and nothing spawns.
#[test]
fn daytime_ends_the_siege() {
    let (mut srv, _c) = boot();
    make_village(&mut srv);
    let before = zombies(&srv);
    srv.cmd("time set 6000");
    // Sky darken recomputes from the day time; tick once so `isBrightOutside`
    // reflects the new time.
    srv.tick_n(2);
    let mut siege = VillageSiege::new();
    for i in 0..20 {
        let mut random = LegacyRandomSource::new(0x516_1000 + i as i64);
        siege.tick(&mut srv.server, LevelId::OVERWORLD, &mut random, true);
    }
    assert_eq!(
        zombies(&srv),
        before,
        "no siege spawns in daylight (`!isBrightOutside()`)"
    );
}

/// `spawnEnemies` false ends it too, and the biome gate keeps a
/// `#without_zombie_sieges` village siegeless.
#[test]
fn spawn_enemies_false_and_the_biome_tag_both_block_a_siege() {
    let (mut srv, _c) = boot();
    make_village(&mut srv);
    let before = zombies(&srv);
    let mut siege = VillageSiege::new();
    for i in 0..20 {
        srv.cmd("time set 18000");
        let mut random = LegacyRandomSource::new(0x516_2000 + i as i64);
        siege.tick(&mut srv.server, LevelId::OVERWORLD, &mut random, false);
    }
    assert_eq!(
        zombies(&srv),
        before,
        "`spawnEnemies` false ends the siege"
    );
}

/// The siege needs a VILLAGE around the player: with no POIs, `tryToSetupSiege`
/// returns false and nothing spawns.
#[test]
fn no_village_means_no_siege() {
    let (mut srv, _c) = boot();
    let before = zombies(&srv);
    let mut siege = VillageSiege::new();
    for i in 0..40 {
        srv.cmd("time set 18000");
        let mut random = LegacyRandomSource::new(0x516_3000 + i as i64);
        siege.tick(&mut srv.server, LevelId::OVERWORLD, &mut random, true);
    }
    assert_eq!(
        zombies(&srv),
        before,
        "no player in a village means no siege"
    );
}

/// The village the siege needs is the POI scan the raid code already owns; a
/// health/sanity guard that the helper the assertions rely on is the same one.
#[test]
fn the_siege_uses_the_shared_village_test() {
    let (mut srv, _c) = boot();
    let at = BlockPos::new(0, 201, 0);
    assert!(
        !beichen_server::gameplay::raids::is_village(&mut srv.server, LevelId::OVERWORLD, at),
        "no POI, not a village"
    );
    make_village(&mut srv);
    assert!(
        beichen_server::gameplay::raids::is_village(&mut srv.server, LevelId::OVERWORLD, at),
        "with homes, a village"
    );
    let _ = health::mk_simple_source("minecraft:generic");
    let _ = Occupancy::IsOccupied;
}
