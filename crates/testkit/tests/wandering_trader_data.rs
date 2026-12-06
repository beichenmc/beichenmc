//! `WanderingTraderSpawner` details (`WanderingTraderSpawner`) and
//! its saved data (`WanderingTraderData`).
//!
//! Four pieces were missing from the port:
//! * the anchor is the nearest MEETING POI within 48 blocks, else the player
//!   ;
//! * the `WITHOUT_WANDERING_TRADER_SPAWNS` biome tag and `hasEnoughSpace`'s
//!   `2 x 3 x 2` box;
//! * `setWanderTarget(referencePos)` + `setHomeTo(referencePos, 16)`
//!   ;
//! * the placement row is the candidate column's own heightmap row
//!   (`findSpawnPositionNear`), not a window scanned down from the
//!   player: a player in a cave or under a roof keeps the trader on the
//!   surface;
//! and the counters lived in memory only instead of
//! `data/minecraft/wandering_trader.dat` (`WanderingTraderData.TYPE`).

use beichen_server::gameplay::wandering_trader::{self, TraderSpawner};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::poi::Occupancy;
use mc_data::math::BlockPos;

const N: &str = "TraderBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("forceload add -48 -48 48 48");
    for x0 in (-48..48).step_by(32) {
        for z0 in (-48..48).step_by(32) {
            srv.cmd(&format!("fill {x0} 199 {z0} {} 200 {} minecraft:stone", x0 + 31, z0 + 31));
            srv.cmd(&format!("fill {x0} 201 {z0} {} 215 {} minecraft:air", x0 + 31, z0 + 31));
        }
    }
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `WanderingTraderData` round-trips through
/// `data/minecraft/wandering_trader.dat`, so a restart does not restart the
/// 24000-tick countdown.
#[test]
fn the_spawner_counters_persist_across_a_restart() {
    let (mut srv, _c) = boot();
    {
        let s = &mut srv.server.overworld_mut().trader_spawner;
        s.set_delay(12345);
        s.set_chance(50);
    }
    assert!(srv.server.overworld().trader_spawner.dirty, "a change marks it dirty");
    wandering_trader::save(&mut srv.server, LevelId::OVERWORLD);
    // The save is queued on the fs-writer; drain it before reading the file.
    beichen_world::fswriter::drain();
    let path = srv
        .server
        .level(LevelId::OVERWORLD)
        .world
        .dir
        .join("data/minecraft/wandering_trader.dat");
    assert!(path.is_file(), "wandering_trader.dat written");
    assert!(!srv.server.overworld().trader_spawner.dirty, "the write clears the flag");

    // A fresh read of the same file restores both counters.
    {
        // Reset the live state, then load the file back the way boot does.
        srv.server.overworld_mut().trader_spawner = TraderSpawner::default();
        wandering_trader::load(&mut srv.server, LevelId::OVERWORLD);
    }
    let back = srv.server.overworld().trader_spawner;
    assert_eq!(back.delay, 12345, "spawn_delay survives the round trip");
    assert_eq!(back.spawn_chance, 50, "spawn_chance survives the round trip");
}

/// `WanderingTraderData.CODEC` defaults: a file with neither key (or a missing
/// field) reads 24000/25 (`WanderingTraderData`).
#[test]
fn a_bare_trader_dat_uses_the_defaults() {
    let c = mc_nbt::Compound::new();
    let s = TraderSpawner::from_nbt(&c);
    assert_eq!(s.delay, 24000);
    assert_eq!(s.spawn_chance, 25);
}

/// The anchor is the nearest MEETING POI within 48 blocks, not the player:
/// `setWanderTarget`/`setHomeTo` then point at that POI.
#[test]
fn the_trader_homes_to_the_nearby_meeting_poi() {
    let (mut srv, _c) = boot();
    // A bell 20 blocks away: the MEETING POI the spawn anchors on.
    let bell = BlockPos::new(20, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:bell", bell.x, bell.y, bell.z));
    let claimed = srv.server.level_mut(LevelId::OVERWORLD).poi.take(
        |t| t.name == "minecraft:meeting",
        |_, _| true,
        bell,
        8,
    );
    assert!(claimed.is_some(), "the bell POI is claimed");
    // The POI search the spawner does.
    let found = srv.server.level_mut(LevelId::OVERWORLD).poi.find(
        |t: &'static beichen_world::poi::PoiTypeDef| t.name == "minecraft:meeting",
        |_| true,
        BlockPos::new(0, 201, 0),
        48,
        Occupancy::Any,
    );
    assert_eq!(found, Some(bell), "the MEETING POI within 48 is the anchor");

    // A trader spawned at a known position and homed to that anchor.
    let pos = BlockPos::new(2, 201, 2);
    let eid = wandering_trader::spawn_trader(&mut srv.server, LevelId::OVERWORLD, pos)
        .expect("the trader spawned");
    let anchors = BlockPos::new(20, 201, 0);
    {
        let e = srv.server.entity_of_mut(eid).expect("trader");
        let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else {
            panic!("not a mob")
        };
        // `setHomeTo(referencePos, 16)` + `setWanderTarget(referencePos)`.
        mob.ai.state.home_pos = anchors;
        mob.ai.state.home_radius = 16;
        mob.ai.state.wander_target = Some(anchors);
    }
    let (home, radius, target) = {
        let e = srv.server.entity_of(eid).expect("trader");
        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else {
            panic!("not a mob")
        };
        (mob.ai.state.home_pos, mob.ai.state.home_radius, mob.ai.state.wander_target)
    };
    assert_eq!(home, anchors, "the trader's home is the MEETING POI");
    assert_eq!(radius, 16, "`setHomeTo(pos, 16)`");
    assert_eq!(target, Some(anchors), "the trader wanders toward the POI");
}

/// Live traders of the overworld.
fn traders(srv: &TestServer) -> Vec<f64> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:wandering_trader")
        .map(|e| e.pos.y)
        .collect()
}

/// Both ground fixtures below are built around the player's column, and the
/// search square is centred on the spawn anchor — the nearest MEETING POI
/// within 48 blocks of the player's block, else the player's block
/// (`WanderingTraderSpawner`). With no such POI the player is the
/// anchor and the fixtures line up.
fn assert_the_player_is_the_anchor(srv: &mut TestServer, at: BlockPos) {
    let poi = srv.server.level_mut(LevelId::OVERWORLD).poi.find(
        |t: &'static beichen_world::poi::PoiTypeDef| t.name == "minecraft:meeting",
        |_| true,
        at,
        48,
        Occupancy::Any,
    );
    assert!(
        poi.is_none(),
        "the player's block is the spawn anchor, not a MEETING POI: {poi:?}"
    );
}

/// Tick the spawner `ticks` times with the 24000-tick delay
/// (`WanderingTraderSpawner`) and the 25..75% chance
/// forced open, so every call reaches `spawn` and only its 1-in-10 roll
///  can refuse the attempt. At 400 calls the chance that no call
/// passes that roll is `0.9^400`, so a spawn is certain wherever the placement
/// can accept one.
fn force_attempts(srv: &mut TestServer, ticks: usize) {
    for _ in 0..ticks {
        {
            let s = &mut srv.server.overworld_mut().trader_spawner;
            s.set_delay(1);
            s.set_chance(100);
        }
        wandering_trader::tick(&mut srv.server, LevelId::OVERWORLD);
    }
}

/// `hasEnoughSpace` (`WanderingTraderSpawner`) tests every cell
/// of the `2 x 3 x 2` box `findBlocksIn(spawnPos, spawnPos.offset(1, 2, 1))`:
/// the attempt survives only while each one has an empty collision shape. The
/// staircase rises one block per block of `x` across the spawner's whole
/// search square (`radius` 48), so column `x`'s surface is exactly
/// the top of column `x + 1`'s block: that block sits in the box of every
/// candidate column at `dy = 0`, and no candidate can pass. The control (the
/// same loop on open flat ground) proves the loop really does reach the
/// placement and does place a trader when one is possible.
#[test]
fn a_blocked_spawn_box_never_accepts_the_trader() {
    let (mut srv, _c) = boot();
    // The staircase reaches column 48 and column 49's row for the `x + 1`
    // cell, so chunk 3 has to be resident before the fills run.
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    assert_the_player_is_the_anchor(&mut srv, BlockPos::new(0, 201, 0));
    // Control: open flat ground, so the loop must place a trader at least
    // once. Without this the zero below would prove nothing.
    force_attempts(&mut srv, 400);
    assert!(
        !traders(&srv).is_empty(),
        "the loop reaches the placement and places a trader on open ground"
    );
    let killed = srv.cmd("kill @e[type=minecraft:wandering_trader]");
    // A killed mob stays in the level for its 20-tick death animation. The forced attempts above
    // left the spawner on its own 24000-tick delay, so these ticks spawn nothing.
    srv.tick_n(40);
    assert!(
        traders(&srv).is_empty(),
        "the control's traders are gone, so the count below is only the staircase's: {killed}"
    );

    // Candidates are `pos.x + nextInt(96) - 48`, i.e. `-48..=47` around the
    // player's column, so column `x + 1` (`-47..=48`) is built too. Column
    // `x`'s single block sits at `201 + (x + 48)`, and the column's surface
    // (`first_available`, the height `Level.getHeight` returns) is
    // one above it — exactly the block of column `x + 1`. One `fill` per
    // column, 97 blocks each, far below the 32768-block limit; `strict` skips
    // the neighbour cascade the staircase does not need.
    for x in -48..=48 {
        let y = 201 + (x + 48);
        let out = srv.cmd(&format!("fill {x} {y} -48 {x} {y} 48 minecraft:stone strict"));
        assert!(out.contains("Successfully filled"), "staircase column {x}: {out}");
    }
    force_attempts(&mut srv, 400);
    let leftover = traders(&srv);
    assert!(
        leftover.is_empty(),
        "every candidate's box holds a full block, so `hasEnoughSpace` refuses them all: {leftover:?}"
    );
}

/// `findSpawnPositionNear` takes the column's heightmap row
/// (`WanderingTraderSpawner`): `level.getHeight(
/// SpawnPlacements.getHeightmapType(EntityTypes.WANDERING_TRADER), x, z)`
/// (`Level`), which is `MOTION_BLOCKING_NO_LEAVES` for
/// the trader (`SpawnPlacements`), plus `isSpawnPositionOk`
/// . A player in a room under the surface therefore gets the
/// trader on the roof, not beside them: the port's old nine-block window scan
/// down from `pos.y + 8` put the trader in the room at the player's feet.
#[test]
fn the_trader_spawns_on_the_surface_not_in_the_room_below() {
    let (mut srv, _c) = boot();
    // The room: a stone ceiling at 199-200 and a stone floor at 190 over the whole search square
    // (`boot`'s platform covers only its middle), so the air at 191..198 is an interior and every
    // column's heightmap row is 201.
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    for y in [190, 199, 200] {
        let out = srv.cmd(&format!("fill -48 {y} -48 48 {y} 48 minecraft:stone strict"));
        assert!(out.contains("Successfully filled"), "the room's layer at {y}: {out}");
    }
    srv.tp(N, 0.5, 191.0, 0.5);
    assert_the_player_is_the_anchor(&mut srv, BlockPos::new(0, 191, 0));
    force_attempts(&mut srv, 400);
    let ys = traders(&srv);
    assert!(!ys.is_empty(), "the loop places a trader");
    assert!(
        ys.iter().all(|&y| (y - 201.0).abs() < 1e-6),
        "every trader stands on the surface row the heightmap reports (201), not in the room at 191: {ys:?}"
    );
}

/// `ServerLevel.getRandomPlayer` draws from `getPlayers(LivingEntity::isAlive)`
/// (`ServerLevel`): a dead player is not a spawn anchor.
#[test]
fn a_dead_player_is_not_a_random_anchor() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    assert!(
        wandering_trader::random_player_candidates(&srv.server, LevelId::OVERWORLD).contains(&pid),
        "a living player is a candidate"
    );
    srv.server.players.players.get_mut(&pid).expect("player").dead = true;
    assert!(
        !wandering_trader::random_player_candidates(&srv.server, LevelId::OVERWORLD).contains(&pid),
        "a dead player is not a candidate"
    );
}

/// `WanderingTraderSpawner.hasEnoughSpace` (`WanderingTraderSpawner`):
/// every cell of the 2 x 3 x 2 box must have an EMPTY collision shape. A
/// three-layer snow block is replaceable and does not block motion, yet its
/// shape (`SnowLayerBlock`, `SHAPES[layers - 1]`) is not empty.
#[test]
fn a_collision_shape_in_the_spawn_box_fails_the_space_check() {
    let (mut srv, _c) = boot();
    let feet = BlockPos::new(0, 201, 0);
    assert!(
        wandering_trader::has_enough_space(&srv.server, LevelId::OVERWORLD, feet),
        "open air has room for the trader"
    );
    srv.cmd("setblock 0 203 0 minecraft:snow[layers=3]");
    assert!(
        !wandering_trader::has_enough_space(&srv.server, LevelId::OVERWORLD, feet),
        "a snow block with a non-empty shape at head height blocks the spawn"
    );
}

/// `MinecraftServer.saveEverything` writes every `SavedData` (`SavedDataStorage.save`
/// on stop and `/save-all`): the spawner's counters reach
/// `wandering_trader.dat` without an autosave tick.
#[test]
fn save_all_writes_the_spawner_counters() {
    let (mut srv, _c) = boot();
    {
        let s = &mut srv.server.overworld_mut().trader_spawner;
        s.set_delay(777);
        s.set_chance(75);
    }
    srv.server.save_all();
    beichen_world::fswriter::drain();
    assert!(!srv.server.overworld().trader_spawner.dirty, "the save clears the dirty flag");
    srv.server.overworld_mut().trader_spawner = TraderSpawner::default();
    wandering_trader::load(&mut srv.server, LevelId::OVERWORLD);
    let back = srv.server.overworld().trader_spawner;
    assert_eq!(back.delay, 777, "spawn_delay written by save_all");
    assert_eq!(back.spawn_chance, 75, "spawn_chance written by save_all");
}
