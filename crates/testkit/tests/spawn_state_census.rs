//! The census still walks current entities once per tick, as in
//! `NaturalSpawner.createState` (26.3 `NaturalSpawner`).

use beichen_player::entity::leash::{LeashData, LeashHolder};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::passengers;
use beichen_server::gameplay::spawning::{PlayerSnapshot, SpawnState};
use beichen_testkit::TestServer;
use mc_data::entity::EntityType;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_worldgen::mob_spawns::{MobCategory, MOB_CATEGORY_COUNT};

fn reference(srv: &TestServer) -> [i32; MOB_CATEGORY_COUNT] {
    let mut counts = [0; MOB_CATEGORY_COUNT];
    for entity in srv.server.overworld().entities.iter() {
        let EntData::Mob(mob) = &entity.data else { continue };
        if mob.persistence_required { continue; }
        let category = MobCategory::from_name(EntityType(mob.type_id()).record().category).unwrap();
        if category != MobCategory::Misc {
            counts[category.index()] += 1;
        }
    }
    counts
}

#[test]
fn census_observes_persistence_removal_and_movement_without_stale_counts() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.cmd("gamerule spawn_mobs false");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 2);
    let mut mobs = Vec::new();
    for (i, name) in ["minecraft:cow", "minecraft:zombie", "minecraft:enderman", "minecraft:pig"].into_iter().enumerate() {
        for j in 0..4 {
            mobs.push(srv.summon(name, i as f64 * 16.0, 201.0, j as f64, "{NoAI:1b}"));
        }
    }
    srv.summon("minecraft:armor_stand", 0.5, 201.0, 0.5, "{}");
    let players = [PlayerSnapshot {
        eid: 1,
        pos: Vec3::new(0.5, 201.0, 0.5),
        chunk: ChunkPos::new(0, 0),
        view_distance: 2,
        mob_counts: [0; MOB_CATEGORY_COUNT],
    }];
    for step in 0..3 {
        let want = reference(&srv);
        for per_player in [false, true] {
            let state = SpawnState::create(srv.server.overworld(), 25, &players, per_player);
            assert_eq!(*state.mob_category_counts(), want, "step {step}, per_player {per_player}");
            assert_eq!(state.spawnable_chunk_count(), 25);
        }
        if step == 0 {
            if let EntData::Mob(mob) = &mut srv.server.entity_of_mut(mobs[0]).unwrap().data {
                mob.persistence_required = true;
            }
            srv.server.remove_entity(mobs[1]);
            srv.server.entity_of_mut(mobs[2]).unwrap().pos = Vec3::new(-31.5, 220.0, -16.5);
        } else if step == 1 {
            if let EntData::Mob(mob) = &mut srv.server.entity_of_mut(mobs[0]).unwrap().data {
                mob.persistence_required = false;
            }
        }
    }
}

/// Paper's per-player mode (`0027-Optional-per-player-mob-spawns`) uses
/// `ChunkMap.getPlayersCloseForSpawning` for both halves of the math:
///
/// * the census adds a mob to every player whose chunk is within the
///   euclidean 128-block radius of the mob's chunk
///   (`ChunkMap`), not to a view-distance box, and
/// * a spawn bumps those counts immediately
///   (`updatePlayerMobTypeMap`), so the chunks later in the same pass see
///   `limit - mobCounts` shrink instead of reading the tick's opening census.
#[test]
fn per_player_counts_follow_the_128_block_rule_and_apply_at_spawn_time() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.cmd("gamerule spawn_mobs false");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 2);
    let cow = srv.summon("minecraft:cow", 0.5, 201.0, 0.5, "{NoAI:1b}");
    let at_origin = PlayerSnapshot {
        eid: 1,
        pos: Vec3::new(0.5, 201.0, 0.5),
        chunk: ChunkPos::new(0, 0),
        view_distance: 2,
        mob_counts: [0; MOB_CATEGORY_COUNT],
    };
    // 9 chunks out with a 10-chunk view: inside the view box, 145 blocks from
    // the origin chunk's centre, i.e. outside the euclidean 128-block set.
    let corner = PlayerSnapshot {
        eid: 2,
        pos: Vec3::new(152.5, 201.0, 0.5),
        chunk: ChunkPos::new(9, 0),
        view_distance: 10,
        mob_counts: [0; MOB_CATEGORY_COUNT],
    };
    let players = [at_origin, corner];
    let state = SpawnState::create(srv.server.overworld(), 289, &players, true);
    let creature = MobCategory::Creature.index();
    assert_eq!(state.player_mob_counts()[&1][creature], 1, "the origin cow counts for the origin player");
    assert_eq!(
        state.player_mob_counts()[&2][creature], 0,
        "a cow 145 blocks from the corner player's chunk is outside its 128-block set"
    );

    // A spawn counts at spawn time for the players the rule resolves: the
    // origin chunk (centre 8,8) is 145 blocks from the corner player, so only
    // the origin player grows.
    let mut state = state;
    let cow_type = EntityType::from_name("minecraft:cow").expect("cow").0;
    state.after_spawn(cow_type, BlockPos::new(0, 201, 0), srv.server.overworld(), &players);
    assert_eq!(state.player_mob_counts()[&1][creature], 2, "the spawn is counted immediately");
    assert_eq!(state.player_mob_counts()[&2][creature], 0, "…and not for a player outside 128 blocks");
    let _ = cow;
}

/// `NaturalSpawner.createState` skips a mob that is `isPersistenceRequired() ||
/// requiresCustomPersistence()` (`NaturalSpawner`), and
/// `Mob.requiresCustomPersistence` is `isPassenger() || isLeashed()`
/// (`Mob`). A leashed cow and a cow riding a pig are therefore
/// outside the creature cap; only the pig (a plain creature) and the free cow count.
#[test]
fn leashed_and_ridden_mobs_do_not_count_toward_the_category_cap() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.cmd("gamerule spawn_mobs false");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 2);
    let creature = MobCategory::Creature.index();
    let before = SpawnState::create(srv.server.overworld(), 25, &[], false).mob_category_counts()[creature];

    srv.summon("minecraft:cow", 0.5, 201.0, 0.5, "{NoAI:1b}");
    let leashed = srv.summon("minecraft:cow", 2.5, 201.0, 0.5, "{NoAI:1b}");
    let ridden = srv.summon("minecraft:cow", 4.5, 201.0, 0.5, "{NoAI:1b}");
    let pig = srv.summon("minecraft:pig", 6.5, 201.0, 0.5, "{NoAI:1b}");
    if let EntData::Mob(mob) = &mut srv.server.entity_of_mut(leashed).unwrap().data {
        mob.leash = Some(LeashData {
            holder: Some(LeashHolder::Knot(BlockPos::new(2, 201, 0))),
            ..Default::default()
        });
    }
    assert!(passengers::mount(&mut srv.server, ridden, pig), "the cow must mount the pig");
    assert_eq!(passengers::vehicle_of(&srv.server, ridden), Some(pig));

    let counted = SpawnState::create(srv.server.overworld(), 25, &[], false).mob_category_counts()[creature];
    assert_eq!(
        counted - before, 2,
        "the pig and the free cow count; the leashed and the ridden cow do not"
    );
}

/// A mob a game hook discards is out of the census at the moment it is marked
/// removed, not one phase later.
///
/// `NaturalSpawner.createState` walks `level.getAllEntities()`
/// (`NaturalSpawner`), the visible lookup `EntityLookup.getAllEntities`
/// behind `ServerLevel.getAllEntities` (`LevelEntityGetterAdapter.getAll`,
/// `EntityLookup`). `Entity.setRemoved` takes the entity out of that
/// lookup through
/// `PersistentEntitySectionManager.EntityCallbacks.onRemove` → `stopTracking`
/// → `visibleEntityStorage.remove` (`PersistentEntitySectionManager`
/// ), so a `PlayerDiscardEntity`/game-hook removal never reaches
/// the next tick's `createState`.
///
/// The port marks the store row (`entities::mark_removed`, the WIT `remove`
/// path) and sweeps it in the `ENTITIES` phase, which runs *after*
/// `NATURAL_SPAWN`; without the `removed` guard the dead mob counts toward the
/// category caps for one census too many.
#[test]
fn a_game_hook_removed_mob_is_not_in_the_next_census() {
    use beichen_player::entity::store::RemovalCause;
    use beichen_server::gameplay::entities;

    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.cmd("gamerule spawn_mobs false");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 2);
    let monster = MobCategory::Monster.index();
    let zombie = srv.summon("minecraft:zombie", 0.5, 201.0, 0.5, "{NoAI:1b}");
    assert_eq!(
        SpawnState::create(srv.server.overworld(), 25, &[], false).mob_category_counts()[monster],
        1,
        "a live zombie counts"
    );

    entities::mark_removed(&mut srv.server, zombie, RemovalCause::Plugin);
    assert_eq!(
        SpawnState::create(srv.server.overworld(), 25, &[], false).mob_category_counts()[monster],
        0,
        "a mob marked removed is gone from getAllEntities() before the ENTITIES sweep"
    );
}

#[test]
fn tier2_parallel_census_matches_serial_over_256_mobs() {
    use beichen_server::tier2::Tier2Pool;

    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.cmd("gamerule spawn_mobs false");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 3);

    let kinds = [
        "minecraft:zombie",
        "minecraft:skeleton",
        "minecraft:cow",
        "minecraft:pig",
        "minecraft:squid",
        "minecraft:bat",
    ];
    for i in 0..280 {
        let kind = kinds[i % kinds.len()];
        let x = -24.0 + ((i % 20) as f64) * 2.5 + 0.5;
        let z = -24.0 + ((i / 20) as f64) * 3.0 + 0.5;
        srv.summon(kind, x, 201.0, z, "{NoAI:1b}");
    }
    assert!(srv.server.overworld().entities.len() >= 280);

    let players = [
        PlayerSnapshot {
            eid: 1,
            pos: Vec3::new(0.5, 201.0, 0.5),
            chunk: ChunkPos::new(0, 0),
            view_distance: 8,
            mob_counts: [0; MOB_CATEGORY_COUNT],
        },
        PlayerSnapshot {
            eid: 2,
            pos: Vec3::new(160.5, 201.0, 0.5),
            chunk: ChunkPos::new(10, 0),
            view_distance: 8,
            mob_counts: [0; MOB_CATEGORY_COUNT],
        },
    ];
    let pool = Tier2Pool::with_threads(4);
    for per_player in [false, true] {
        let serial = SpawnState::create(srv.server.overworld(), 289, &players, per_player);
        let parallel = SpawnState::create_with_pool(
            srv.server.overworld(),
            289,
            &players,
            per_player,
            pool.pool(),
        );
        assert_eq!(
            serial.mob_category_counts(),
            parallel.mob_category_counts(),
            "parallel census category counts mismatch (per_player={per_player})"
        );
        assert_eq!(
            serial.player_mob_counts(),
            parallel.player_mob_counts(),
            "parallel census per-player counts mismatch (per_player={per_player})"
        );
    }
}

#[test]
fn tier2_parallel_random_ticks_spawning_and_entity_sync_end_to_end() {
    use beichen_server::tier2::Tier2Pool;
    use beichen_testkit::FakeClient;
    use mc_data::block::Block;

    let mut srv = TestServer::with_profile_empty_world(
        "vanilla",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles"),
    )
    .expect("boot");
    srv.server.services.tier2 = Tier2Pool::with_threads(4);
    assert!(srv.server.services.tier2.is_active());

    // Simulation distance 5 -> 11x11 = 121 entity-ticking chunks (> 64 parallel threshold).
    srv.server.core.config.simulation_distance = 5;
    srv.server.core.config.view_distance = 6;

    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    for x in -16..=16 {
        for z in -16..=16 {
            srv.server
                .overworld_mut()
                .world
                .set_block(BlockPos::new(x, 200, z), stone);
        }
    }

    let mut c1 = FakeClient::connect(&mut srv, "T2Pass3A_1");
    let mut c2 = FakeClient::connect(&mut srv, "T2Pass3A_2");
    srv.tp("T2Pass3A_1", 0.5, 201.0, 0.5);
    srv.tp("T2Pass3A_2", 12.5, 201.0, 12.5);

    for cx in -5..=5 {
        for cz in -5..=5 {
            srv.server.overworld_mut().world.request_load(ChunkPos::new(cx, cz));
        }
    }
    srv.tick_n(30);

    let ticking_count = srv
        .server
        .overworld()
        .world
        .tickets()
        .entity_ticking()
        .iter()
        .filter(|&&cp| srv.server.overworld().world.is_ticking(cp))
        .count();
    assert!(
        ticking_count >= 64,
        "expected >= 64 entity-ticking chunks, got {ticking_count}"
    );

    // Summon 135 mobs (> 128 tracked threshold for parallel entity sync framing).
    for i in 0..135 {
        let x = -12.0 + ((i % 13) as f64) * 2.0 + 0.5;
        let z = -12.0 + ((i / 13) as f64) * 2.0 + 0.5;
        srv.summon("minecraft:zombie", x, 203.0, z, "");
    }
    assert!(
        srv.server.players.tracker.tracked.len() >= 128,
        "expected >= 128 tracked entities, got {}",
        srv.server.players.tracker.tracked.len()
    );

    srv.cmd("time set 18000");
    srv.cmd("gamerule advance_time false");
    srv.cmd("gamerule spawn_mobs true");
    srv.cmd("gamerule spawn_monsters true");

    let mut before = Vec::new();
    srv.server.overworld().world_ticks.digest_into(&mut before);
    srv.tick_n(20);
    let mut after = Vec::new();
    srv.server.overworld().world_ticks.digest_into(&mut after);
    assert_ne!(
        before, after,
        "parallel random-tick + spawning pass should advance world_ticks state"
    );

    c1.pump(&mut srv);
    c2.pump(&mut srv);
    assert!(!c1.packets().is_empty(), "viewer 1 should receive entity sync frames");
    assert!(!c2.packets().is_empty(), "viewer 2 should receive entity sync frames");
}
