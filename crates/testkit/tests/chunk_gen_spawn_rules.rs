//! The SPAWN step's rule surface (`NaturalSpawner.spawnMobsForChunkGeneration`,
//! `NaturalSpawner`):
//!
//! - `SpawnPlacements.checkSpawnRules(type, level, CHUNK_GENERATION, pos, level.getRandom())`
//!   reads the **WorldGenRegion** random (`WorldGenRegion`), not the decoration
//!   random the same pass draws its herd/type/position picks from
//!   (`NoiseBasedChunkGenerator.spawnOriginalMobs`, `NoiseBasedChunkGenerator`).
//!   `check_chunk_generation_spawn_rules` is that entry point with the caller supplying the
//!   `RandomSource`, so a test can prove WHICH values a rule reads.
//! - `Ocelot::checkOcelotSpawnRules` (`animal/feline/Ocelot`) is
//!   `random.nextInt(3) != 0` — the only 26.3 predicate with a draw whose entity can appear in
//!   a chunk-generation pass, and the port used to register the ocelot as a plain
//!   `Mob::checkMobSpawnRules` (no draw, no refusal).
//! - `Ocelot.checkSpawnObstruction` (`Ocelot`) narrows the generic test: above sea
//!   level and standing on a grass block or `#leaves`.

use beichen_server::gameplay::spawning::{
    check_chunk_generation_spawn_rules, check_spawn_obstruction, max_spawn_cluster_size,
    mob_instance_check_spawn_rules, spawner_check_spawn_rules, spawnable_chunk_count,
};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_random::RandomSource;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A grass surface: `Animal::checkAnimalSpawnRules` wants `#animals_spawnable_on` below,
    // and `Ocelot.checkSpawnObstruction` wants a grass block (or leaves) below.
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:grass_block");
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");
    srv.cmd("difficulty normal");
    srv.cmd("time set 6000");
    srv
}

fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).expect(name) as u16
}

/// The lowest legacy seed whose FIRST `nextInt(3)` is `want`.
fn source_drawing(want: i32) -> RandomSource {
    for seed in 0..10_000i64 {
        let mut r = RandomSource::create(seed);
        if r.next_int_bound(3) == want {
            return RandomSource::create(seed);
        }
    }
    panic!("no seed draws {want} first");
}

/// `Ocelot::checkOcelotSpawnRules` (`animal/feline/Ocelot`):
/// `random.nextInt(3) != 0`, exactly one draw, whatever the source is.
#[test]
fn the_ocelot_spawn_rule_draws_next_int_three_once() {
    let srv = boot();
    let pos = BlockPos::new(0, 201, 0);
    let mut zero = source_drawing(0);
    assert!(
        !check_chunk_generation_spawn_rules(
            &srv.server,
            LevelId::OVERWORLD,
            type_id("minecraft:ocelot"),
            pos,
            &mut zero,
        ),
        "a 0 draw refuses the ocelot"
    );
    let mut nonzero = source_drawing(1);
    assert!(
        check_chunk_generation_spawn_rules(
            &srv.server,
            LevelId::OVERWORLD,
            type_id("minecraft:ocelot"),
            pos,
            &mut nonzero,
        ),
        "a non-zero draw accepts the ocelot"
    );
    // Exactly one draw: the stream's next value is the value one `nextInt(3)` later.
    let mut manual = source_drawing(1);
    manual.next_int_bound(3);
    assert_eq!(
        nonzero.next_int(),
        manual.next_int(),
        "the ocelot predicate consumes exactly one draw"
    );
}

/// `Animal::checkAnimalSpawnRules` (`Animal`) has no random draw: the pass must
/// not advance the source it is given (vanilla hands it one, but nothing reads it).
#[test]
fn an_animal_spawn_rule_consumes_no_draw() {
    let srv = boot();
    let pos = BlockPos::new(0, 201, 0);
    let mut rng = RandomSource::create(0x5EED);
    let mut manual = rng;
    assert!(
        check_chunk_generation_spawn_rules(
            &srv.server,
            LevelId::OVERWORLD,
            type_id("minecraft:cow"),
            pos,
            &mut rng,
        ),
        "a cow on a lit grass block passes its rule"
    );
    assert_eq!(
        rng.next_int(),
        manual.next_int(),
        "the animal predicate must not advance the source"
    );
}

/// `Ocelot.checkSpawnObstruction` (`Ocelot`): above sea level and standing on
/// grass or leaves; every other mob keeps the generic liquid/collision test.
#[test]
fn the_ocelot_obstruction_needs_grass_or_leaves_above_sea_level() {
    let mut srv = boot();
    let ocelot = type_id("minecraft:ocelot");
    let feet = Vec3::new(0.5, 201.0, 0.5);
    assert!(
        check_spawn_obstruction(&srv.server, LevelId::OVERWORLD, ocelot, feet),
        "grass below accepts the ocelot"
    );
    // Stone below: the generic test still passes, the ocelot override refuses.
    srv.cmd("setblock 0 200 0 minecraft:stone");
    assert!(
        !check_spawn_obstruction(&srv.server, LevelId::OVERWORLD, ocelot, feet),
        "stone below refuses the ocelot (`Ocelot`)"
    );
    assert!(
        check_spawn_obstruction(
            &srv.server,
            LevelId::OVERWORLD,
            type_id("minecraft:villager"),
            feet
        ),
        "a mob without the override keeps the generic test"
    );
    // Below sea level: refused even on grass.
    srv.cmd("fill -1 59 -1 1 66 1 minecraft:air");
    srv.cmd("setblock 0 61 0 minecraft:grass_block");
    let low = Vec3::new(0.5, 62.0, 0.5);
    assert!(
        !check_spawn_obstruction(&srv.server, LevelId::OVERWORLD, ocelot, low),
        "an ocelot below sea level is refused (`Ocelot`)"
    );
    assert!(
        check_spawn_obstruction(
            &srv.server,
            LevelId::OVERWORLD,
            type_id("minecraft:villager"),
            low
        ),
        "the sea-level clause is the ocelot's own"
    );
}

/// `WaterAnimal.checkSpawnObstruction` (`WaterAnimal`), `AgeableWaterCreature` (`AgeableWaterCreature`),
/// `Strider` (`Strider`) and `Drowned` (`Drowned`) test `isUnobstructed` alone, so the fluid they
/// live in is no refusal. The generic `Mob` test still refuses a land mob in water (`Mob`).
#[test]
fn water_and_lava_dwellers_keep_their_fluid_in_the_obstruction_test() {
    let mut srv = boot();
    let feet = Vec3::new(0.5, 201.0, 0.5);
    srv.cmd("setblock 0 201 0 minecraft:water");
    for name in ["minecraft:squid", "minecraft:cod", "minecraft:dolphin", "minecraft:drowned"] {
        assert!(
            check_spawn_obstruction(&srv.server, LevelId::OVERWORLD, type_id(name), feet),
            "{name} in water passes its own obstruction test"
        );
    }
    assert!(
        !check_spawn_obstruction(&srv.server, LevelId::OVERWORLD, type_id("minecraft:zombie"), feet),
        "a zombie in water is refused by the generic liquid test"
    );
    srv.cmd("setblock 0 201 0 minecraft:lava");
    assert!(
        check_spawn_obstruction(&srv.server, LevelId::OVERWORLD, type_id("minecraft:strider"), feet),
        "a strider in lava passes (Strider.checkSpawnObstruction is isUnobstructed alone)"
    );
    assert!(
        !check_spawn_obstruction(&srv.server, LevelId::OVERWORLD, type_id("minecraft:zombie"), feet),
        "a zombie in lava is refused"
    );
}

/// `Mob.getMaxSpawnClusterSize` (`Mob`) and its overrides: `Ghast`, `Pillager`,
/// `HappyGhast` (1); `AbstractHorse` for the horse family, the camel (`Camel`) and llamas through
/// `AbstractChestedHorse` (6); `AbstractFish` for pufferfish and tadpoles, `Wolf` (8); `Salmon`
/// (`getMaxSchoolSize` 5); cod and tropical fish inherit the fish 8 through `AbstractSchoolingFish`.
#[test]
fn cluster_size_follows_the_26_3_overrides() {
    let cases = [
        ("minecraft:ghast", 1),
        ("minecraft:pillager", 1),
        ("minecraft:happy_ghast", 1),
        ("minecraft:horse", 6),
        ("minecraft:camel", 6),
        ("minecraft:llama", 6),
        ("minecraft:wolf", 8),
        ("minecraft:cod", 8),
        ("minecraft:tropical_fish", 8),
        ("minecraft:pufferfish", 8),
        ("minecraft:tadpole", 8),
        ("minecraft:salmon", 5),
        ("minecraft:zombie", 4),
        ("minecraft:squid", 4),
    ];
    for (name, want) in cases {
        assert_eq!(max_spawn_cluster_size(type_id(name)), want, "{name}");
    }
}

/// `DistanceManager.getNaturalSpawnChunkCount` (`DistanceManager`) over the tracker of radius 8
/// (`DistanceManager`): one player counts its whole 17x17 chunk box, resident or not. A spectator is tracked
/// unless `spectators_generate_chunks` is off (`ChunkMap.skipPlayer`, `ChunkMap`).
#[test]
fn spawnable_chunk_count_is_the_player_box_whether_or_not_resident() {
    let mut srv = boot();
    let _scout = FakeClient::connect(&mut srv, "Scout");
    srv.tp("Scout", 0.5, 201.0, 0.5);
    assert_eq!(spawnable_chunk_count(&srv.server, LevelId::OVERWORLD), 289);
    srv.cmd("gamemode spectator Scout");
    assert_eq!(
        spawnable_chunk_count(&srv.server, LevelId::OVERWORLD),
        289,
        "spectators are tracked while spectators_generate_chunks is on (its default)"
    );
    srv.cmd("gamerule spectators_generate_chunks false");
    assert_eq!(
        spawnable_chunk_count(&srv.server, LevelId::OVERWORLD),
        0,
        "a spectator is skipped once spectators_generate_chunks is off"
    );
}

/// `Slime.checkSlimeSpawnRules` (`Slime`): a spawner returns `Mob.checkMobSpawnRules`, which is true for every
/// spawner (`Mob`), before any draw. At y 80 a natural check would take the swamp and slime-chunk draws and
/// usually refuse, so the spawner answer and the untouched source are both observable.
#[test]
fn a_slime_spawner_check_draws_nothing_and_always_passes() {
    let srv = boot();
    let slime = type_id("minecraft:slime");
    let pos = BlockPos::new(0, 80, 0);
    let mut rng = RandomSource::create(7);
    let mut manual = RandomSource::create(7);
    assert!(
        spawner_check_spawn_rules(&srv.server, LevelId::OVERWORLD, slime, pos, &mut rng),
        "a spawner always passes the slime rule"
    );
    assert_eq!(rng.next_int(), manual.next_int(), "the spawner check must not advance the source");
}

/// Timing probe for `spawnable_chunk_count` with 50 players in 50 distinct chunks: the call every natural-spawn tick
/// makes (`tick_level`) and every global-cap read makes. Players are moved in place (no chunk loads), 17 chunks apart so
/// the 17x17 boxes stay disjoint. Run with `-- --ignored --nocapture` and compare the printed cost before and after.
#[test]
#[ignore = "timing probe: prints the per-call cost"]
fn spawnable_chunk_count_cost_with_fifty_players() {
    let mut srv = boot();
    srv.server.core.config.max_players = 64;
    let mut clients: Vec<FakeClient> = (0..50)
        .map(|i| FakeClient::connect(&mut srv, &format!("P{i:02}")))
        .collect();
    for c in &mut clients {
        c.sync(&mut srv, 4);
    }
    for (i, p) in srv.server.players.players.values_mut().enumerate() {
        p.pos = Vec3::new(i as f64 * 272.0 + 0.5, 201.0, 0.5);
    }
    assert_eq!(spawnable_chunk_count(&srv.server, LevelId::OVERWORLD), 50 * 289);
    const CALLS: u32 = 2000;
    let mut sink = 0i64;
    let start = std::time::Instant::now();
    for _ in 0..CALLS {
        sink += i64::from(spawnable_chunk_count(&srv.server, LevelId::OVERWORLD));
    }
    let per_call = start.elapsed() / CALLS;
    std::hint::black_box(sink);
    eprintln!("spawnable_chunk_count: {per_call:?} per call (50 players, 50 chunks)");
}

/// The count is memoised on the player chunks it was built from (`spawnable_chunk_count`), so it must follow players
/// as they move. A single 17x17 box is 289 wherever it stands; two boxes one chunk apart union to 17 x 18 = 306, and
/// two far apart are 578. The mover crosses into the stay player's neighbourhood and back.
#[test]
fn the_spawnable_count_follows_players_across_chunk_borders() {
    let mut srv = boot();
    let mut stay = FakeClient::connect(&mut srv, "Stay");
    stay.sync(&mut srv, 4);
    let mut mover = FakeClient::connect(&mut srv, "Mover");
    mover.sync(&mut srv, 4);
    let mut eids: Vec<i32> = srv.server.players.players.keys().copied().collect();
    eids.sort_unstable();
    assert_eq!(eids.len(), 2, "two players");
    let (stay_eid, mover_eid) = (eids[0], eids[1]);
    let place = |srv: &mut TestServer, eid: i32, x: f64| {
        srv.server.players.players.get_mut(&eid).expect("player").pos = Vec3::new(x, 201.0, 0.5);
    };
    place(&mut srv, stay_eid, 0.5);
    place(&mut srv, mover_eid, 1600.5);
    assert_eq!(spawnable_chunk_count(&srv.server, LevelId::OVERWORLD), 2 * 289);
    place(&mut srv, mover_eid, 16.5);
    assert_eq!(spawnable_chunk_count(&srv.server, LevelId::OVERWORLD), 17 * 18);
    place(&mut srv, mover_eid, 1600.5);
    assert_eq!(spawnable_chunk_count(&srv.server, LevelId::OVERWORLD), 2 * 289);
}

/// `PathfinderMob.checkSpawnRules` (`PathfinderMob`): the instance half of the natural rules, a
/// `getWalkTargetValue(blockPosition()) >= 0`. A monster needs the dark (its value is `-cost`, `Monster`), an
/// animal the light or grass below (`Animal`). A stone roof at y 205 makes (0, 201, 0) dark (raw brightness
/// 0, cost -0.5); (-12, 201, -12), stone under open sky, is lit (raw 15, cost +0.5); (5, 201, 5) is lit grass.
#[test]
fn the_walk_target_check_is_the_instance_half_of_the_natural_rules() {
    let mut srv = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -3 205 -3 3 205 3 minecraft:stone");
    srv.cmd("fill -14 200 -14 -10 200 -10 minecraft:stone");
    for _ in 0..4 {
        srv.tick();
    }
    let dark = BlockPos::new(0, 201, 0);
    let lit_stone = BlockPos::new(-12, 201, -12);
    let lit_grass = BlockPos::new(5, 201, 5);
    let check = |name: &str, pos: BlockPos| {
        mob_instance_check_spawn_rules(&srv.server, LevelId::OVERWORLD, type_id(name), pos)
    };
    assert!(check("minecraft:zombie", dark), "a monster passes in the dark");
    assert!(!check("minecraft:zombie", lit_stone), "a monster is refused in the light");
    assert!(!check("minecraft:cow", dark), "an animal on stone needs the light");
    assert!(check("minecraft:cow", lit_stone), "an animal on stone passes in the light");
    assert!(check("minecraft:cow", lit_grass), "grass below always passes for an animal");
    assert!(check("minecraft:silverfish", lit_stone), "a silverfish on a host block passes in the light");
    assert!(check("minecraft:bee", dark), "a bee never answers below zero");
    assert!(check("minecraft:ghast", dark), "a class without a walk target passes");
}
