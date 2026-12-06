//! The custom-spawner list is per dimension. The overworld's list is `PhantomSpawner, PatrolSpawner, CatSpawner,
//! VillageSiege, WanderingTraderSpawner` (`MinecraftServer`); the nether and the end are derived levels
//! built with `ImmutableList.of()` (`MinecraftServer`). So phantoms, patrols, cats and village sieges never
//! run in the nether. The overworld runs the same loop as a control.

use beichen_server::gameplay::spawning::{natural_spawn_tick, CatSpawner, PatrolSpawner, PhantomSpawner, VillageSiege};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "ScopeBot";
const NETHER: LevelId = LevelId(1);
/// Natural-spawn passes per test. Each pass re-arms every custom spawner, so each one rolls at once.
const PASSES: i32 = 400;

/// The nether's build height is 0..128 (its dimension type), so its field sits low; the overworld's sits at 200.
fn base_y(level: LevelId) -> i32 {
    if level == NETHER { 60 } else { 200 }
}

/// The player's feet above the field's floor.
fn feet(level: LevelId) -> BlockPos {
    BlockPos::new(0, base_y(level) + 1, 0)
}

/// A stone floor under an air field, forceloaded so every chunk the spawners read stays resident. `in_nether` moves
/// the field into the nether and puts the player there. Pillager patrols are gated on the five-day `early_game`
/// track, so the game time is set past it.
fn boot(in_nether: bool) -> (TestServer, FakeClient, LevelId) {
    let mut srv = TestServer::new().expect("boot");
    let prefix = if in_nether { "execute in minecraft:the_nether run " } else { "" };
    let level = if in_nether { NETHER } else { LevelId::OVERWORLD };
    let base = base_y(level);
    srv.cmd(&format!("{prefix}forceload add -48 -48 48 48"));
    srv.cmd(&format!("{prefix}fill -47 {} -47 47 {} 47 minecraft:stone", base - 1, base));
    srv.cmd(&format!("{prefix}fill -47 {} -47 47 {} 47 minecraft:air", base + 1, base + 15));
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 6000");
    srv.cmd("gamerule spawn_mobs true");
    srv.cmd("gamerule spawn_phantoms true");
    srv.cmd("gamerule spawn_patrols true");
    srv.cmd("difficulty hard");
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    let eid = srv.eid(N);
    let at = feet(level);
    srv.server.teleport_player(eid, level, Vec3::new(0.5, at.y as f64, 0.5), 0.0, 0.0);
    c.sync(&mut srv, 4);
    srv.tick_n(20);
    srv.server.level_mut(level).world_ticks.set_game_time(120_000);
    (srv, c, level)
}

/// Occupy a HOME POI at every column of a `radius`-wide square around `at` in `level` (a village for `CatSpawner`
/// and `VillageSiege`).
fn home_field(srv: &mut TestServer, level: LevelId, at: BlockPos, radius: i32) {
    let home = beichen_world::poi::poi_type("minecraft:home").expect("home poi");
    for dx in -radius..=radius {
        for dz in -radius..=radius {
            let p = BlockPos::new(at.x + dx, at.y, at.z + dz);
            let poi = &mut srv.server.level_mut(level).poi;
            poi.add(p, home);
            poi.take(|t| t.name == "minecraft:home", |_, _| true, p, 4);
        }
    }
}

/// Re-biome every chunk the natural pass can spawn in around the player to `biome`, so the natural pass draws from that
/// biome's mob list and nothing else. `collect_spawning_chunks` walks the loaded chunks (`world.chunks`) within
/// `SPAWN_DISTANCE_CHUNK` (8) of a player (`spawning.rs`), so the 17 x 17 chunk ring around the origin covers every chunk
/// a natural spawn can land in. A chunk that is not loaded (`/fillbiome` answers "That position is not loaded") holds no
/// natural spawn and is skipped. `/fillbiome` caps a volume at 32768 blocks, and one chunk over the full build height is
/// exactly 16 x 128 x 16. `prefix` picks the dimension (`execute in ... run `).
fn rebiome_spawn_ring(srv: &mut TestServer, prefix: &str, biome: &str) {
    for cx in -8..=8 {
        for cz in -8..=8 {
            let (x0, z0) = (cx * 16, cz * 16);
            let r = srv.cmd(&format!("{prefix}fillbiome {x0} 0 {z0} {} 127 {} {biome}", x0 + 15, z0 + 15));
            // "No biome entries were changed": every cell already holds `biome`, which is the outcome the ring needs.
            let done = ["biome entry/entries set", "No biome entries were changed", "not loaded"];
            assert!(done.iter().any(|m| r.contains(m)), "fillbiome {cx} {cz}: {r}");
        }
    }
}

/// Live entities of `type_names` in `level`.
fn count(srv: &TestServer, level: LevelId, type_names: &[&str]) -> usize {
    srv.server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && type_names.contains(&e.kind.type_name()))
        .count()
}

/// Remove every live entity of `type_names` in `level`. `boot` ticks with natural spawning on, so mobs can already stand
/// in a field before the test re-biomes it.
fn remove_mobs(srv: &mut TestServer, level: LevelId, type_names: &[&str]) {
    let stale: Vec<i32> = srv
        .server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && type_names.contains(&e.kind.type_name()))
        .map(|e| e.eid)
        .collect();
    for eid in stale {
        srv.server.remove_entity(eid);
    }
}

/// `PASSES` natural-spawn passes, each re-arming the phantom, patrol, cat and siege spawners so every pass rolls.
fn run_passes(srv: &mut TestServer) {
    for _ in 0..PASSES {
        srv.server.worlds.phantom_spawner = PhantomSpawner::new();
        srv.server.worlds.patrol_spawner = PatrolSpawner::new();
        srv.server.worlds.cat_spawner = CatSpawner::new();
        srv.server.worlds.village_siege = VillageSiege::new();
        natural_spawn_tick(&mut srv.server);
    }
}

/// Phantoms and patrols never spawn in the nether: `PhantomSpawner` and `PatrolSpawner` sit in the overworld's
/// custom-spawner list only (`MinecraftServer`).
#[test]
fn no_patrol_or_phantom_spawns_in_the_nether() {
    let (mut srv, _c, _nether) = boot(true);
    run_passes(&mut srv);
    assert_eq!(count(&srv, NETHER, &["minecraft:pillager"]), 0, "no patrol in the nether");
    assert_eq!(count(&srv, NETHER, &["minecraft:phantom"]), 0, "no phantom in the nether");
}

/// `CatSpawner` ignores `spawnEnemies` (`CatSpawner`), so a nether cat walk would draw from the nether's
/// stream even with mob spawning off. With `spawn_mobs false` (which also stops the monster pass and the
/// `spawnEnemies` walks before their first draw), a natural pass must leave the nether stream untouched.
#[test]
fn natural_pass_leaves_the_nether_stream_alone_without_mob_spawning() {
    let (mut srv, _c, _nether) = boot(true);
    srv.cmd("gamerule spawn_mobs false");
    let before = srv.server.level(NETHER).world_ticks.random;
    srv.server.worlds.cat_spawner = CatSpawner::new();
    natural_spawn_tick(&mut srv.server);
    let after = srv.server.level(NETHER).world_ticks.random;
    let (mut a, mut b) = (before, after);
    assert_eq!(
        [a.next_int_bound(1 << 30), a.next_int_bound(1 << 30)],
        [b.next_int_bound(1 << 30), b.next_int_bound(1 << 30)],
        "the custom spawners run in the overworld only"
    );
}

/// Cats (`CatSpawner`) spawn in an overworld village. The same village in the nether gets none.
#[test]
fn no_cat_spawns_in_a_nether_village_but_does_in_the_overworld() {
    let (mut srv, _c, _nether) = boot(true);
    home_field(&mut srv, NETHER, feet(NETHER), 4);
    run_passes(&mut srv);
    assert_eq!(count(&srv, NETHER, &["minecraft:cat"]), 0, "no cat in a nether village");

    let (mut srv, _c, _overworld) = boot(false);
    home_field(&mut srv, LevelId::OVERWORLD, feet(LevelId::OVERWORLD), 4);
    run_passes(&mut srv);
    assert!(count(&srv, LevelId::OVERWORLD, &["minecraft:cat"]) > 0, "the control village spawns a cat");
}

/// Village sieges (`VillageSiege`) run in the overworld only: a nether village at night gets none.
///
/// The siege and the natural monster pass both spawn zombies, so the natural pass is taken out of the count first:
/// the chunks around the field are re-biomed (`rebiome_spawn_ring`) to a biome whose mob list has no zombie, husk,
/// vindicator or zombie villager. In the nether that is `nether_wastes`; in the overworld control it is `the_void`,
/// which has no mobs, so the control's zombies can only come from the siege. A world border would not do this:
/// `SpawnPlacementTypes.ON_GROUND` also reads it (`SpawnPlacementTypes`), which siege placement uses too.
#[test]
fn no_village_siege_in_the_nether() {
    let siege_mobs = ["minecraft:zombie", "minecraft:husk", "minecraft:vindicator", "minecraft:zombie_villager"];
    let (mut srv, _c, _nether) = boot(true);
    rebiome_spawn_ring(&mut srv, "execute in minecraft:the_nether run ", "minecraft:nether_wastes");
    remove_mobs(&mut srv, NETHER, &siege_mobs);
    // `/time set` writes the overworld clock only (`player_cmds.rs` `clock_total_mut`), while the siege reads its own
    // level's `time_of_day` (`VillageSiege.tick`), so the nether's clock is set on its level data.
    srv.server.level_mut(NETHER).world.level_dat.time_of_day = 18000;
    home_field(&mut srv, NETHER, feet(NETHER), 4);
    run_passes(&mut srv);
    assert_eq!(count(&srv, NETHER, &siege_mobs), 0, "no siege in the nether");

    let (mut srv, _c, _overworld) = boot(false);
    rebiome_spawn_ring(&mut srv, "", "minecraft:the_void");
    remove_mobs(&mut srv, LevelId::OVERWORLD, &siege_mobs);
    srv.cmd("time set 18000");
    home_field(&mut srv, LevelId::OVERWORLD, feet(LevelId::OVERWORLD), 4);
    run_passes(&mut srv);
    assert!(count(&srv, LevelId::OVERWORLD, &siege_mobs) > 0, "the control village spawns a siege zombie at night");
}
