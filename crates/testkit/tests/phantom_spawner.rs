//! The insomnia chain: `ServerStatsCounter`'s `time_since_rest` and the
//! `PhantomSpawner` that reads it.
//!
//! - `ServerStatsCounter.tick` (`ServerPlayer`): `time_since_rest`
//!   gains a tick per awake tick, freezes while asleep, and resets on death
//!   (`ServerPlayer`) and when sleep starts.
//! - `PhantomSpawner.tick` (`PhantomSpawner`): on a night tick with
//!   the spawner due, a player whose `time_since_rest` clears the 72000-tick
//!   roll gets a phantom group 20-34 blocks above; a freshly rested player
//!   (counter 0) never does.
//! - The counter persists to `<world>/stats/<uuid>.json` in the vanilla shape.

use beichen_testkit::TestServer;
use beichen_world::stats::{ServerStatsCounter, TIME_SINCE_DEATH, TIME_SINCE_REST};
use mc_data::math::BlockPos;

const N: &str = "PhantomT";

fn boot() -> (TestServer, beichen_testkit::FakeClient, BlockPos) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = beichen_testkit::FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 250 4 minecraft:air");
    (srv, c, BlockPos::new(0, 201, 0))
}

fn phantom_count(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:phantom")
        .count()
}

/// Set the world clock to a night time where `skyDarken >= 5` (18:00 = 18000
/// ticks; the keyframe track is dark from 13670 to 22330).
fn set_night(srv: &mut TestServer) {
    srv.server.overworld_mut().world.level_dat.time_of_day = 18000;
}

#[test]
fn stats_counter_ticks_on_the_server_player_and_resets_on_death() {
    let (mut srv, _c, _pos) = boot();
    let eid = srv.eid(N);
    srv.player_mut(N).stats = ServerStatsCounter::default();
    srv.tick_n(5);
    let p = srv.server.players.players.get(&eid).expect("player");
    assert_eq!(p.stats.get(TIME_SINCE_REST), 5, "awake ticks count (ServerPlayer)");
    assert_eq!(p.stats.get(TIME_SINCE_DEATH), 5, "alive ticks count");

    // A spectator still ticks the counter (vanilla gates on `isSleeping`, not on
    // the gamemode), so it keeps counting.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    srv.tick_n(2);
    assert_eq!(srv.server.players.players.get(&eid).expect("player").stats.get(TIME_SINCE_REST), 7);

    // `ServerPlayer.die`'s `resetStat(TIME_SINCE_DEATH)` / `(TIME_SINCE_REST)`
    // (`ServerPlayer`). `LivingEntity.die` needs a damage source.

    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    beichen_server::gameplay::health::die(&mut srv.server, eid, &src);
    let p = srv.server.players.players.get(&eid).expect("player");
    assert!(p.dead, "died");
    assert_eq!(p.stats.get(TIME_SINCE_REST), 0, "rest resets on death");
    assert_eq!(p.stats.get(TIME_SINCE_DEATH), 0, "death counter resets on death");
}

#[test]
fn rested_player_is_never_a_phantom_target() {
    let (mut srv, _c, _pos) = boot();
    set_night(&mut srv);
    srv.server.worlds.phantom_spawner = beichen_server::gameplay::spawning::PhantomSpawner::new();
    srv.player_mut(N).stats = ServerStatsCounter::default();
    // `time_since_rest` 0 → `nextInt(1)` is 0 < 72000: no spawn.
    beichen_server::gameplay::spawning::natural_spawn_tick(&mut srv.server);
    assert_eq!(phantom_count(&srv), 0, "a rested player is never a target");
}

#[test]
fn phantom_spawner_respects_the_gamerule() {
    let (mut srv, _c, _pos) = boot();
    set_night(&mut srv);
    srv.player_mut(N).stats = ServerStatsCounter::default();
    srv.player_mut(N).stats.award(TIME_SINCE_REST, i32::MAX);
    srv.cmd("gamerule spawn_phantoms false");
    for _ in 0..50 {
        srv.server.worlds.phantom_spawner = beichen_server::gameplay::spawning::PhantomSpawner::new();
        beichen_server::gameplay::spawning::natural_spawn_tick(&mut srv.server);
    }
    assert_eq!(phantom_count(&srv), 0, "spawn_phantoms false disables the spawner");
}

/// The positive half of `PhantomSpawner.tick` (`PhantomSpawner`): an
/// insomnia player gets a group 20-34 blocks up, east/south within ±10, and the
/// group survives the entity store's despawn sweep.
#[test]
fn insomnia_player_gets_a_phantom_group_above_the_player() {
    let (mut srv, _c, player_pos) = boot();
    set_night(&mut srv);
    srv.player_mut(N).stats = ServerStatsCounter::default();
    srv.player_mut(N).stats.award(TIME_SINCE_REST, i32::MAX);
    // `difficulty.isHarderThan(random.nextFloat() * 3.0F)` rejects roughly a
    // third of the nights on Normal; vanilla just waits for the next 60-120 s
    // cycle (`PhantomSpawner`). Re-arm the cycle and retry so
    // the difficulty roll cannot flake the test, bounded so a broken spawner
    // still fails instead of looping.
    let mut spawned = 0;
    for _ in 0..20 {
        srv.server.worlds.phantom_spawner =
            beichen_server::gameplay::spawning::PhantomSpawner::new();
        beichen_server::gameplay::spawning::natural_spawn_tick(&mut srv.server);
        spawned = phantom_count(&srv);
        if spawned > 0 {
            break;
        }
    }
    assert!(
        spawned >= 1,
        "time_since_rest at i32::MAX must clear the `nextInt(value) >= 72000` roll"
    );
    // `int groupSize = 1 + random.nextInt(difficulty.getDifficulty().getId() + 1)`
    // (`PhantomSpawner`); the platform runs Normal (id 2) → 1..=3.
    assert!(
        spawned <= 3,
        "normal difficulty caps the group at 1 + nextInt(3) = 3, got {spawned}"
    );
    let phantoms: Vec<_> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:phantom")
        .collect();
    for e in &phantoms {
        // `playerPos.above(20 + nextInt(15)).east(-10 + nextInt(21))
        //  .south(-10 + nextInt(21))` (`PhantomSpawner`).
        let (_w, h) = e.kind.dims();
        let feet_y = (e.pos.y - h as f64 / 2.0).floor() as i32;
        assert!(
            (player_pos.y + 20..=player_pos.y + 34).contains(&feet_y),
            "phantom y {feet_y} is outside the 20-34 block band above the player ({player_pos:?})"
        );
        let x = (e.pos.x - 0.5).floor() as i32;
        let z = (e.pos.z - 0.5).floor() as i32;
        assert!(
            (player_pos.x - 10..=player_pos.x + 10).contains(&x)
                && (player_pos.z - 10..=player_pos.z + 10).contains(&z),
            "phantom ({x}, {z}) is outside the ±10 east/south box around {:?}",
            player_pos
        );
    }
    // The store must keep the group: `Mob.checkDespawn` (`Mob`)
    // only discards past the 128-block despawn distance, and the group is
    // 20-34 blocks up. Ticking also runs the group's own physics/AI.
    srv.tick_n(20);
    assert_eq!(
        phantom_count(&srv),
        spawned,
        "the freshly spawned group must not be dropped by the entity store"
    );
}
