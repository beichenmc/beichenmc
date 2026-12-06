//! The per-mob natural spawn predicates that `SpawnPlacements.register` binds to each
//! type (`SpawnPlacements`), asserted through `natural_spawn_rules_for_test`
//! as `bat_spawn_rules.rs` does. A one-in-N draw is counted over a spread of seeds, so a
//! predicate that draws a different odds shows as a different count.
//!
//! - `Ghast.checkGhastSpawnRules` (`monster/Ghast`): `nextInt(20) == 0`.
//! - `Drowned.checkDrownedSpawnRules` (`monster/zombie/Drowned`): water below,
//!   then the biome odds (`nextInt(15)` in `#is_river`, else `nextInt(40)` below `seaLevel - 5`).
//! - `Piglin` / `Hoglin` / `ZombifiedPiglin` predicates: refused on `nether_wart_block`.
//! - `MagmaCube.checkMagmaCubeSpawnRules` (`cubemob/MagmaCube`): `!= PEACEFUL`
//!   only, so no light test.
//! - `Silverfish.checkSilverfishSpawnRules` (`monster/Silverfish`): the
//!   `checkAnyLightMonsterSpawnRules` floor plus no survival player within 5.0.

use beichen_server::gameplay::spawning::natural_spawn_rules_for_test;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_random::LegacyRandomSource;

const SEEDS: i64 = 2000;
const N: &str = "Silv";

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn type_of(name: &str) -> u16 {
    mc_data::entity::EntityType::from_name(name).expect(name).0
}

/// The golden-ratio spread `bat_spawn_rules.rs` uses: consecutive small seeds share their
/// first draws, so the seeds are spread over the whole 63-bit range.
fn spread_seed(i: i64) -> i64 {
    i.wrapping_mul(0x9E37_79B9_7F4A_7C15_u64 as i64) & i64::MAX
}

/// How many of the spread seeds the natural predicate allows at `pos`.
fn allowed(srv: &TestServer, type_id: u16, pos: BlockPos) -> usize {
    (0..SEEDS)
        .map(spread_seed)
        .filter(|&seed| {
            natural_spawn_rules_for_test(&srv.server, LevelId::OVERWORLD, type_id, pos, seed)
        })
        .count()
}

/// Stamp the section of chunk (0, 0) holding `y` with `biome` (the stamp `villager_breed.rs`
/// uses for y 201, here for any y).
fn set_biome_at(srv: &mut TestServer, biome: &str, y: i32) {
    let id = mc_data::synced::biome_id(biome).expect("biome registry id");
    let lc = srv
        .server
        .overworld_mut()
        .world
        .chunks
        .get_mut(&ChunkPos::new(0, 0))
        .expect("spawn chunk loaded");
    let idx = lc.chunk.section_index(y).expect("section holding y");
    let section = lc.chunk.section_mut(idx).expect("section present");
    for qx in 0..4 {
        for qy in 0..4 {
            for qz in 0..4 {
                section.biomes.set(qx, qy, qz, id);
            }
        }
    }
}

/// A sealed 5x5 stone box on column (`cx`, `cz`) whose 3x3 interior spans `y0..=y1` and is
/// filled with `fill`. The roof and walls block the sky, so the interior reads 0 sky light.
fn sealed_cell(srv: &mut TestServer, cx: i32, cz: i32, y0: i32, y1: i32, fill: BlockState) {
    for x in cx - 2..=cx + 2 {
        for y in y0 - 1..=y1 + 1 {
            for z in cz - 2..=cz + 2 {
                set(srv, BlockPos::new(x, y, z), named("minecraft:stone"));
            }
        }
    }
    for x in cx - 1..=cx + 1 {
        for y in y0..=y1 {
            for z in cz - 1..=cz + 1 {
                set(srv, BlockPos::new(x, y, z), fill);
            }
        }
    }
}

#[test]
fn ghasts_draw_one_seed_in_twenty_before_the_mob_rule() {
    let srv = boot();
    let ghast = type_of("minecraft:ghast");
    let pos = BlockPos::new(0, 201, 0);
    // `Ghast.checkGhastSpawnRules`: `random.nextInt(20) == 0`, then `checkMobSpawnRules`
    // (stone below is a valid spawn block). The count of seeds whose first draw is 0 is the
    // allowed count exactly.
    let expected = (0..SEEDS)
        .map(spread_seed)
        .filter(|&seed| LegacyRandomSource::new(seed).next_int_bound(20) == 0)
        .count();
    assert!(expected > 0 && expected < SEEDS as usize / 10, "the spread draws 1/20 ({expected})");
    assert_eq!(
        allowed(&srv, ghast, pos),
        expected,
        "a ghast is allowed exactly where its nextInt(20) draw is 0, not on the generic Mob odds"
    );
}

#[test]
fn drowned_need_water_below_and_deep_water_or_a_river() {
    let mut srv = boot();
    let drowned = type_of("minecraft:drowned");

    // Dry sealed cave at y 37..41: nothing below the pos is water, so no seed allows it.
    sealed_cell(&mut srv, 0, 0, 37, 41, BlockState::AIR);
    set_biome_at(&mut srv, "minecraft:plains", 40);
    assert_eq!(
        allowed(&srv, drowned, BlockPos::new(0, 40, 0)),
        0,
        "a drowned needs water below its position (Drowned)"
    );

    // Water-filled sealed cave at y 37..41, pos y 40 < seaLevel(63) - 5 = 58, a plains biome:
    // `nextInt(40) == 0` and deep enough, so some seeds allow it, about 1 in 40.
    sealed_cell(&mut srv, 0, 0, 37, 41, named("minecraft:water"));
    let deep = allowed(&srv, drowned, BlockPos::new(0, 40, 0));
    assert!(
        deep > 0 && deep < SEEDS as usize / 10,
        "a deep plains-biome drowned spawns about 1 in 40 seeds, got {deep}"
    );

    // The same water at y 60..63 is above seaLevel - 5 in a plains biome: never.
    sealed_cell(&mut srv, 8, 0, 60, 63, named("minecraft:water"));
    set_biome_at(&mut srv, "minecraft:plains", 62);
    assert_eq!(
        allowed(&srv, drowned, BlockPos::new(8, 62, 0)),
        0,
        "a shallow drowned outside #is_river is refused (isDeepEnoughToSpawn, Drowned)"
    );

    // In a river the depth test is off and the odds are `nextInt(15)`: about 1 in 15 seeds.
    set_biome_at(&mut srv, "minecraft:river", 62);
    let river = allowed(&srv, drowned, BlockPos::new(8, 62, 0));
    assert!(
        river > 0 && river < SEEDS as usize / 4,
        "a river drowned spawns about 1 in 15 seeds, got {river}"
    );
}

#[test]
fn piglins_and_hoglins_refuse_a_nether_wart_floor() {
    let mut srv = boot();
    // Floors at y 200 under two air cells: nether wart at (0,200,0), stone at (4,200,0).
    set(&mut srv, BlockPos::new(0, 200, 0), named("minecraft:nether_wart_block"));
    set(&mut srv, BlockPos::new(4, 200, 0), named("minecraft:stone"));
    let wart = BlockPos::new(0, 201, 0);
    let stone = BlockPos::new(4, 201, 0);
    for name in [
        "minecraft:piglin",
        "minecraft:hoglin",
        "minecraft:zombified_piglin",
    ] {
        let type_id = type_of(name);
        assert_eq!(allowed(&srv, type_id, wart), 0, "{name} is refused on nether_wart_block");
        assert_eq!(allowed(&srv, type_id, stone), SEEDS as usize, "{name} is allowed on stone");
    }
}

#[test]
fn magma_cubes_spawn_under_open_sky_with_no_light_test() {
    let srv = boot();
    let magma = type_of("minecraft:magma_cube");
    // Open sky over stone: sky light 15 would fail a `Monster` light test on every seed.
    assert_eq!(
        allowed(&srv, magma, BlockPos::new(0, 201, 0)),
        SEEDS as usize,
        "MagmaCube.checkMagmaCubeSpawnRules is `!= PEACEFUL` only"
    );
}

#[test]
fn silverfish_spawn_in_open_light_but_not_near_a_survival_player() {
    let mut srv = boot();
    let silverfish = type_of("minecraft:silverfish");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // Under open sky (no light test), with the survival player 0.7 blocks away: refused.
    assert_eq!(
        allowed(&srv, silverfish, BlockPos::new(0, 201, 0)),
        0,
        "a survival player within 5.0 blocks refuses the silverfish (Silverfish)"
    );
    // The same open ground 8 blocks from the player: allowed on every seed.
    assert_eq!(
        allowed(&srv, silverfish, BlockPos::new(0, 201, 8)),
        SEEDS as usize,
        "beyond 5.0 blocks the silverfish has no player gate"
    );
    // Creative players are filtered out of `getNearestPlayer(..., true)`.
    srv.cmd(&format!("gamemode creative {N}"));
    srv.tick_n(2);
    assert_eq!(
        allowed(&srv, silverfish, BlockPos::new(0, 201, 0)),
        SEEDS as usize,
        "a creative player does not block the silverfish (NO_CREATIVE_OR_SPECTATOR)"
    );
}
