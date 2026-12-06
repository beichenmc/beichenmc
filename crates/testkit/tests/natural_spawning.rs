//! M3 natural spawning, in-process: monsters spawn on a flat platform at
//! night under `difficulty normal` and never exceed the per-category cap;
//! `difficulty peaceful` and `gamerule spawn_mobs false` suppress them.
//!
//! Vanilla anchors:
//! - `ServerChunkCache.tickChunks` / `tickSpawningChunk`
//!   (`ServerChunkCache`) — the pass runs per tick for every
//!   category whose `ticks-per` interval hits (monsters: 1) and only for
//!   chunks a player is close enough to spawn in.
//! - `NaturalSpawner.spawnForChunk`/`spawnCategoryForChunk`/
//!   `spawnCategoryForPosition` (`NaturalSpawner`).
//! - `SpawnState.canSpawnForCategoryGlobal` (`NaturalSpawner`):
//!   `count < limit * spawnableChunks / 289`.
//! - `ServerLevel.isSpawningMonsters` (`ServerLevel`):
//!   `spawn_mobs && spawn_monsters` — 26.2 drops the `difficulty != PEACEFUL`
//!   term (the PEACEFUL gate moved into `EntityType.canSpawn`/
//!   `SpawnPlacements.checkSpawnRules`, `SpawnPlacements`).
//! - `GameRules.SPAWN_MOBS` (`GameRules`, rule key `spawn_mobs`).
//!
//! The counters in `beichen_server::gameplay::spawning` are process-wide, so
//! the three cases take a mutex and reset them.

use std::sync::{LazyLock, Mutex, MutexGuard};

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::spawning::{self, MobCategory};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::entity::EntityType;
use mc_data::math::{BlockPos, ChunkPos};
/// Upper bound on the monster run. The spawner's rate is a per-tick roll on the shared game stream, so 600 ticks
/// reach the 70 cap only in some runs (a loaded host shifts the stream: 57, 64, 69 at 600 in diagnostic runs). The run
/// stops at `TICKS` once the cap has been observed, and otherwise keeps observing up to this bound.
const MAX_TICKS: u32 = 3000;
/// Platform half-extent (blocks): 79×79 = the 5×5 chunk area the test's
/// view/simulation distance makes spawn-eligible, rounded up.
const PLATFORM: i32 = 39;
/// Chunk radius of the block the observer keeps loaded (9×9). Every chunk in
/// it is within the 8-chunk spawn radius, so all of it counts toward the
/// spawnable set that sets the cap `70 * spawnable / 289`
/// (`NaturalSpawner`, `MAGIC_NUMBER`).
const HOLD: i32 = 4;
/// Ticks observed per case (vanilla spawns a full monster cap in far fewer).
const TICKS: u32 = 600;
/// A tick may overshoot the global cap by the spawns of the chunks it visits
/// after the once-per-tick category filter (`NaturalSpawner`).
/// In practice this is 1-2; the bound leaves room for a chunk cluster.
const OVER_CAP_OVERSHOOT: i32 = 8;

fn case_lock() -> MutexGuard<'static, ()> {
    static LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    spawning::reset_spawn_stats();
    guard
}

/// Boot a vanilla-profile server, build the platform, set the case's
/// difficulty/gamerule, join the observation bot at the platform centre, and
/// then hold every resident chunk for the run.
fn boot(difficulty: &str, spawn_mobs: bool) -> (TestServer, FakeClient) {
    boot_full(difficulty, spawn_mobs, true)
}

/// [`boot`] with the second term of `ServerLevel.isSpawningMonsters`
/// (`spawn_monsters`, `ServerLevel`) under the test's control.
fn boot_full(difficulty: &str, spawn_mobs: bool, spawn_monsters: bool) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    // The platform fills need these chunks loaded.
    srv.ensure_chunks(BlockPos::new(0, 200, 0), HOLD);
    let f = |y: i32, block: &str| {
        format!(
            "fill {} {y} {} {} {y} {} {block}",
            -PLATFORM, -PLATFORM, PLATFORM, PLATFORM
        )
    };
    srv.cmd(&f(199, "minecraft:bedrock"));
    srv.cmd(&f(200, "minecraft:stone"));
    // Clear anything the world copy has above the platform (trees/terrain) so
    // every spawn column is open sky.
    srv.cmd(&f(201, "minecraft:air"));
    srv.cmd(&f(202, "minecraft:air"));
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 18000");
    srv.cmd(&format!(
        "gamerule spawn_mobs {}",
        if spawn_mobs { "true" } else { "false" }
    ));
    srv.cmd(&format!(
        "gamerule spawn_monsters {}",
        if spawn_monsters { "true" } else { "false" }
    ));
    srv.cmd(&format!("difficulty {difficulty}"));

    // The testkit default is view/simulation distance 2, which would clamp
    // Paper's reduced spawn range (`min(mob-spawn-range, view distance)`,
    // `ChunkMap`) to a 32-block radius — the ≥24-block
    // player-distance gate then leaves almost no spawn positions. 3 chunks
    // gives the 24..48 block annulus the run needs.
    srv.server.core.config.view_distance = 3;
    srv.server.core.config.simulation_distance = 3;
    let mut c = FakeClient::connect(&mut srv, "SpawnBot");
    srv.tp("SpawnBot", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 20);
    assert!(
        srv.server
            .core.systems
            .iter()
            .any(|s| s.phase == beichen_server::tick::phase::NATURAL_SPAWN),
        "the NATURAL_SPAWN system is not registered for the vanilla profile"
    );

    // The cap is read from the resident chunks at each tick, so any chunk that
    // loads or ages out mid-run moves it. The join clears every spawn hold once
    // its spawn area is ready, and an unviewed chunk unloads 200 ticks after its
    // last view. Re-load the block, then hold everything resident: from here on
    // no chunk is added or aged out, and the spawnable count is fixed.
    srv.ensure_chunks(BlockPos::new(0, 200, 0), HOLD);
    let resident: Vec<ChunkPos> = srv.server.overworld().world.chunks.keys().copied().collect();
    srv.server.overworld_mut().world.set_spawn_hold(resident);
    // The platform chunks' entity payloads are read asynchronously and would
    // land mid-run; wait for the reads as `TestServer::setup_platform` does.
    srv.tick_until("the platform's entity reads", 5000, |s| {
        s.overworld().world.entity_loads_pending() == 0
    });
    (srv, c)
}

fn category_of(e: &beichen_player::entity::store::NonPlayerEntity) -> Option<MobCategory> {
    match &e.data {
        EntData::Mob(mob) => {
            let rec = EntityType::from_name(mob.type_name())?.record();
            MobCategory::from_name(rec.category)
        }
        _ => None,
    }
}

/// Live mobs of one category in the overworld.
fn count_category(srv: &TestServer, category: MobCategory) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| category_of(e) == Some(category))
        .count() as i32
}

#[test]
fn monsters_spawn_at_night_and_hold_the_category_cap() {
    let _guard = case_lock();
    let (mut srv, mut c) = boot("normal", true);
    let level = beichen_server::level::LevelId::OVERWORLD;
    let cap = spawning::global_cap_for_category(&srv.server, level, MobCategory::Monster);
    assert!(cap > 0, "test setup: monster cap is {cap}");

    // Vanilla checks the global cap once per tick, in
    // `getFilteredSpawningCategories`, before visiting any chunk — so the
    // invariant the spawner maintains is "no spawn for a category that is at
    // or above its cap at the start of the tick", and a tick can overshoot by
    // the spawns of the chunks it then visits
    // (`NaturalSpawner`). Both halves are asserted.
    let mut reached_cap_ticks = 0u32;
    let mut max_count = 0;
    for tick in 0..MAX_TICKS {
        assert_eq!(
            spawning::global_cap_for_category(&srv.server, level, MobCategory::Monster),
            cap,
            "the spawnable chunk set changed mid-run, so the cap is no longer fixed"
        );
        let before = count_category(&srv, MobCategory::Monster);
        let spawned_before = spawning::spawn_stats().spawned[MobCategory::Monster.index()];
        c.sync(&mut srv, 1);
        let spawned_after = spawning::spawn_stats().spawned[MobCategory::Monster.index()];
        if before >= cap {
            reached_cap_ticks += 1;
            assert_eq!(
                spawned_after, spawned_before,
                "a monster spawned while the category was at/above its cap {cap} (count {before})"
            );
        }
        max_count = max_count.max(count_category(&srv, MobCategory::Monster));
        if tick + 1 >= TICKS && reached_cap_ticks > 0 {
            break;
        }
    }

    let stats = spawning::spawn_stats();
    assert!(
        stats.spawned[MobCategory::Monster.index()] > 0,
        "no monster spawned in {TICKS} ticks (cap {cap}): \
         chunks {} candidates {} distance {} validity {} charge {} inert {} {:?} fails {:?}",
        stats.chunks_tried,
        stats.candidates_tried,
        stats.passed_distance,
        stats.passed_validity,
        stats.passed_charge,
        stats.inert_skips,
        stats.inert_types,
        stats.validity_fails
    );
    assert!(
        reached_cap_ticks > 0,
        "the run never reached the monster cap {cap} (worst count {max_count}) — \
         the cap assertion proved nothing"
    );
    assert!(
        max_count <= cap + OVER_CAP_OVERSHOOT,
        "monster count {max_count} exceeded the cap {cap} by more than the \
         per-tick overshoot bound {OVER_CAP_OVERSHOOT}"
    );
}

#[test]
fn peaceful_spawns_no_monsters() {
    let _guard = case_lock();
    let (mut srv, mut c) = boot("peaceful", true);
    c.sync(&mut srv, TICKS);
    let n = count_category(&srv, MobCategory::Monster);
    let stats = spawning::spawn_stats();
    assert_eq!(
        stats.spawned[MobCategory::Monster.index()],
        0,
        "monsters spawned under difficulty peaceful"
    );
    assert_eq!(n, 0, "monsters present under difficulty peaceful");
}

/// The second half of `ServerLevel.isSpawningMonsters`
/// (`ServerLevel`): `gamerule spawn_monsters false` suppresses
/// natural monster spawns on its own, with `spawn_mobs` left true.
///
/// `spawn_monsters` was in `beichen_world::gamerules::RULES` but the spawner
/// never read it, so the rule was a no-op: this test failed before the fix and
/// the rule's absence is also why wave85's `selector_options`
/// `predicate_option_reads_the_datapack_registry` started selecting a
/// naturally-spawned creeper (four of them, at y≈8.9 in the world copy).
#[test]
fn spawn_monsters_gamerule_suppresses_monsters() {
    let _guard = case_lock();
    let (mut srv, mut c) = boot_full("normal", true, false);
    c.sync(&mut srv, TICKS);
    let n = count_category(&srv, MobCategory::Monster);
    let stats = spawning::spawn_stats();
    assert_eq!(
        stats.spawned[MobCategory::Monster.index()],
        0,
        "monsters spawned with gamerule spawn_monsters false"
    );
    assert_eq!(n, 0, "monsters present with gamerule spawn_monsters false");
}

/// 26.2 reorganisation of the PEACEFUL gate (`NaturalSpawner`,
/// `ServerLevel`, `SpawnPlacements`): the category
/// filter no longer carries a difficulty term (`spawnFriendlies` parameter
/// gone; `spawnEnemies` = `isSpawningMonsters`), so every category reaches
/// the attempt loop and the refusal is the rules/create gate on the type's
/// `allowedInPeaceful` flag. The category half is asserted here; the refusal
/// half is `peaceful_spawns_no_monsters` above (the create gate in
/// `summon_mob_raw` and the `checkSpawnRules` top gate both feed it).
#[test]
fn peaceful_category_filter_admits_all_categories() {
    let _guard = case_lock();
    let (srv, _c) = boot("peaceful", true);
    let knobs = spawning::spawn_knobs(&srv.server, beichen_server::level::LevelId::OVERWORLD);
    let state = spawning::SpawnState::create(srv.server.overworld(), 5, &[], true);
    // `spawnPersistent` (`ServerChunkCache`, `gameTime % 400 == 0`):
    // CREATURE is persistent (`MobCategory`), so it is admitted only on
    // that tick; MONSTER is not persistent and passes either way.
    let cats = spawning::get_filtered_spawning_categories(&state, true, true, 0, &knobs, true);
    assert!(
        cats.contains(&MobCategory::Monster),
        "26.2's filter admits every category when spawnEnemies is set; the \
         PEACEFUL gate is the type's allowedInPeaceful at rules/create"
    );
    assert!(
        cats.contains(&MobCategory::Creature),
        "creature category must survive the 26.2 filter shape"
    );
}

#[test]
fn spawn_mobs_gamerule_off_spawns_nothing() {
    let _guard = case_lock();
    let (mut srv, mut c) = boot("normal", false);
    c.sync(&mut srv, TICKS);
    let stats = spawning::spawn_stats();
    assert_eq!(
        stats.spawned,
        [0; 8],
        "spawn_mobs=false still spawned {:?} (inert skips {})",
        stats.spawned,
        stats.inert_skips
    );
    for category in MobCategory::ALL {
        assert_eq!(
            count_category(&srv, category),
            0,
            "spawn_mobs=false left a {} mob in the world",
            category.name()
        );
    }
}
