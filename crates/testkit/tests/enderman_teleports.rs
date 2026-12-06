//! Enderman teleports (`Enderman`, 26.3) that the part-3 wiring and the stare check decide:
//! - a far angry enderman with a player target teleports towards it once `teleportTime` reaches 15
//!   (`EndermanLookForPlayerGoal.tick`, `Enderman`; `Goal.adjustedTickDelay(30)` = 15, `Goal`);
//! - a player staring at the enderman from within 4 blocks makes it teleport (`Enderman`);
//! - a projectile hit cancels the damage and teleports (`Enderman.hurtServer`, `Enderman`);
//! - drowning (water) is a sourceless hurt, which teleports 90% of the time (`Enderman`);
//! - the bright-day teleport never fires in a fixed-time dimension (`Level.isBrightOutside`, `Level`).

use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "EndTp";

/// Teleports reach 32 blocks sideways and vertically, so the floor is wider than the test platform (x and z -16..16).
/// The chunks are pinned so the floor stays loaded for the whole test.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// A floor wider than the platform, for tests whose teleports can land up to 32 blocks away (x, z and y). The chunks
/// are made resident first: `forceload` and the fill run before the chunks load otherwise.
fn floor(srv: &mut TestServer) {
    srv.cmd("forceload add -48 -48 48 48");
    srv.ensure_chunks(mc_data::math::BlockPos::new(0, 199, 0), 4);
    srv.tick_n(20);
    let fill = srv.cmd("fill -48 199 -48 48 199 48 minecraft:stone");
    assert!(!fill.contains("not loaded") && !fill.contains("Error"), "the floor must be placed: {fill}");
}

fn at(srv: &TestServer, eid: i32) -> Option<(f64, f64, f64)> {
    let e = srv.server.entity_of(eid)?;
    Some((e.pos.x, e.pos.y, e.pos.z))
}

fn gap(a: (f64, f64, f64), b: (f64, f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)).sqrt()
}

fn horizontal_to_player(p: (f64, f64, f64)) -> f64 {
    ((p.0 - 0.5).powi(2) + (p.2 - 0.5).powi(2)).sqrt()
}

fn health_of(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("enderman").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

/// `NeutralMob.addPersistentAngerSaveData` writes the player's UUID as an int array (`angry_at`).
fn owner_of(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32)
}

#[test]
fn a_far_angry_enderman_teleports_towards_its_target_after_fifteen_counted_ticks() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    floor(&mut srv);
    let owner = owner_of(&srv);
    srv.cmd(&format!(
        "summon minecraft:enderman 26.5 201.0 0.5 {{Tags:[\"e\"],angry_at:{owner},anger_end_time:900000000L}}"
    ));
    srv.tick_n(1);
    let e = srv.eids_of("minecraft:enderman")[0];
    let start = at(&srv, e).expect("enderman");
    srv.tick_until("the angry enderman targets the player", 200, |s| {
        matches!(s.entity_of(e).map(|x| &x.data), Some(EntData::Mob(m)) if m.ai.state.target.is_some())
    });
    // The pending tick sets the target and does no teleport bookkeeping (`Enderman`). From the next tick,
    // `teleportTime` goes 0 -> 1 -> ... and `teleportTowards` runs when the pre-increment value is >= 15: the 16th.
    let mut prev = at(&srv, e).expect("enderman");
    let mut first_jump = None;
    for n in 1..=60 {
        srv.tick_n(1);
        let now = at(&srv, e).unwrap_or_else(|| {
            panic!("enderman {e} gone at n={n}; last {prev:?}; endermen {:?}", srv.eids_of("minecraft:enderman"))
        });
        if first_jump.is_none() && gap(prev, now) > 4.0 {
            first_jump = Some(n);
            break;
        }
        prev = now;
    }
    let n = first_jump.expect("a far enderman with a target teleports towards it");
    assert_eq!(n, 16, "teleportTime teleports on the 16th target tick (Enderman, Goal)");
    let after = at(&srv, e).expect("enderman");
    assert!(
        horizontal_to_player(after) < horizontal_to_player(start) - 8.0,
        "teleportTowards lands about 16 blocks nearer the player: {start:?} -> {after:?}"
    );
}

#[test]
fn a_stared_at_enderman_within_four_blocks_teleports() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    // `teleport()` lands anywhere within 32 blocks: the wide floor gives it ground, and the pinned entity stream
    // (`setup_platform` arms it; `reset_game_rng` restarts the counter) replays the same draws every run.
    floor(&mut srv);
    srv.server.reset_game_rng();
    // The enderman's feet are (3, 201, 3): 3.54 blocks away horizontally, so its squared distance is 12.5 < 16.
    // The player's eye (201 + 1.62) looks at the enderman's eye (201 + 2.55): yaw -45 is (+x, +z), and the pitch
    // is -atan(0.93 / 3.54) = -14.56.
    let e = srv.summon("minecraft:enderman", 3.0, 201.0, 3.0, "");
    {
        let p = srv.player_mut(N);
        p.y_rot = -45.0;
        p.x_rot = -14.56;
    }
    let start = at(&srv, e).expect("enderman");
    let mut jumped = None;
    for n in 1..=20 {
        srv.tick_n(1);
        if at(&srv, e).is_some_and(|now| gap(start, now) > 4.0) {
            jumped = Some(n);
            break;
        }
    }
    assert!(jumped.is_some(), "a stared-at enderman within 4 blocks teleports (Enderman)");
}

#[test]
fn a_projectile_hit_teleports_the_enderman_and_cancels_the_damage() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    let e = srv.summon("minecraft:enderman", 3.5, 201.0, 3.5, "");
    srv.tick_n(2);
    let start = at(&srv, e).expect("enderman");
    let hp0 = health_of(&srv, e);
    // `minecraft:arrow` is in `#is_projectile`: the hurt cancels the damage and runs `repeatedlyTryToTeleport`.
    srv.cmd("damage @e[type=minecraft:enderman,limit=1] 1 minecraft:arrow");
    assert_eq!(health_of(&srv, e), hp0, "a projectile hit on an enderman does no damage (Enderman)");
    assert!(at(&srv, e).is_some_and(|now| gap(start, now) > 4.0), "a projectile hit makes the enderman teleport");
}

#[test]
fn an_enderman_in_water_takes_drowning_damage_and_teleports_away() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("fill 2 201 2 5 203 5 minecraft:water");
    floor(&mut srv);
    srv.server.reset_game_rng();
    let e = srv.summon("minecraft:enderman", 3.5, 201.0, 3.5, "");
    let start = at(&srv, e).expect("enderman");
    let hp0 = health_of(&srv, e);
    let mut trace = vec![format!("start {start:?} hp {hp0}")];
    let mut moved = false;
    for _ in 0..6 {
        srv.tick_n(1);
        let now = at(&srv, e);
        trace.push(format!("{now:?} hp {:?}", srv.server.entity_of(e).map(|x| match &x.data {
            EntData::Mob(m) => m.living.health,
            _ => -1.0,
        })));
        if now.is_some_and(|p| gap(start, p) > 4.0) {
            moved = true;
            break;
        }
    }
    assert!(health_of(&srv, e) < hp0, "water is drowning damage (Entity.isInWaterOrRain): {trace:?}");
    assert!(moved, "a sourceless hurt makes the enderman teleport 9 times in 10 (Enderman): {trace:?}");
}

/// The enderman of the first non-overworld level that holds one (`Server::levels`, index = `LevelId`).
fn enderman_outside_overworld(srv: &TestServer) -> Option<(LevelId, i32)> {
    (1..srv.server.worlds.levels.len()).find_map(|i| {
        let id = LevelId(i as u8);
        srv.server
            .level(id)
            .entities
            .iter()
            .find(|e| !e.removed && e.kind.type_name() == "minecraft:enderman")
            .map(|e| (id, e.eid))
    })
}

#[test]
fn an_enderman_in_the_end_never_teleports_for_daylight() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("execute in minecraft:the_end run forceload add 0 0 15 15");
    srv.tick_n(60);
    srv.cmd("execute in minecraft:the_end run fill 0 99 0 15 99 15 minecraft:stone");
    let out = srv.cmd("execute in minecraft:the_end run summon minecraft:enderman 5.5 100.0 5.5");
    srv.tick_n(1);
    let (lvl, e) = enderman_outside_overworld(&srv).unwrap_or_else(|| panic!("the End's enderman; summon said {out:?}"));
    let pos = |srv: &TestServer| {
        let x = srv.server.level(lvl).entities.get(e).expect("the End's enderman");
        (x.pos.x, x.pos.y, x.pos.z)
    };
    // `Level.isBrightOutside` is `!hasFixedTime() && skyDarken < 4`: the End's fixed time means no day roll at all.
    let mut prev = pos(&srv);
    let mut jumps = 0;
    for _ in 0..700 {
        srv.tick_n(1);
        let now = pos(&srv);
        if gap(prev, now) > 4.0 {
            jumps += 1;
        }
        prev = now;
    }
    assert_eq!(jumps, 0, "the End is fixed-time, so `isBrightOutside` is false and the day teleport never rolls");
}
