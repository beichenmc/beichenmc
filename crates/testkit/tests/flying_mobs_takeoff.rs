//! Regression tests verifying flying mobs do not stay frozen on the ground.
//!
//! Covers:
//! - Idle `minecraft:bee` (missing `BeeWanderGoal` kept `no_gravity == false`).
//! - Awake & resting `minecraft:bat` (no flight AI / ceiling-wake logic).
//! - Idle `minecraft:allay` (no wander goal, direct vel nudges left `no_gravity == false`).
//! - `minecraft:vex` (`post_travel_vex` only set `mob.ai.state.no_gravity`, not `e.no_gravity`).
//! - `minecraft:parrot` (sanity check that existing flying wander actually moves).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.server.reset_game_rng();
    srv.tick_n(2);
    srv
}

fn entity_state(srv: &TestServer, eid: i32) -> (f64, f64, f64, bool) {
    let e = srv.server.entity_of(eid).expect("entity exists");
    let feet = e.feet_pos();
    (feet.x, feet.y, feet.z, e.no_gravity)
}

fn bat_resting(srv: &TestServer, eid: i32) -> bool {
    let e = srv.server.entity_of(eid).expect("bat exists");
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Bat { resting } => resting,
            _ => panic!("not a bat"),
        },
        _ => panic!("not a mob"),
    }
}

#[test]
fn an_idle_bee_takes_off_and_flies_in_the_air() {
    let mut srv = boot();
    let eid = srv.summon_eid("minecraft:bee", 0.5, 201.0, 0.5, "{}");
    let (sx, sy, sz, _) = entity_state(&srv, eid);
    let mut max_y = sy;
    let mut max_h = 0.0f64;
    let mut saw_no_gravity = false;
    for _ in 0..200 {
        srv.tick();
        let (x, y, z, ng) = entity_state(&srv, eid);
        max_y = max_y.max(y);
        max_h = max_h.max(((x - sx).powi(2) + (z - sz).powi(2)).sqrt());
        saw_no_gravity |= ng;
    }
    assert!(saw_no_gravity, "idle bee must engage FlyingMoveControl and set no_gravity");
    assert!(max_y > sy + 0.5, "idle bee stayed on the ground: start_y={sy}, max_y={max_y}");
    assert!(max_h > 0.5, "idle bee did not fly horizontally: max_h={max_h}");
}

#[test]
fn an_idle_bat_takes_off_and_flies() {
    let mut srv = boot();
    let eid = srv.summon_eid("minecraft:bat", 0.5, 201.0, 0.5, "{}");
    let (sx, sy, sz, _) = entity_state(&srv, eid);
    let mut max_y = sy;
    let mut max_h = 0.0f64;
    for _ in 0..80 {
        srv.tick();
        let (x, y, z, _) = entity_state(&srv, eid);
        max_y = max_y.max(y);
        max_h = max_h.max(((x - sx).powi(2) + (z - sz).powi(2)).sqrt());
    }
    assert!(max_y > sy + 0.8, "awake bat stayed on the ground: start_y={sy}, max_y={max_y}");
    assert!(max_h > 1.0, "awake bat did not fly horizontally: max_h={max_h}");
}

#[test]
fn a_resting_bat_wakes_when_player_approaches_or_ceiling_breaks() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, "BatWatcher");
    srv.tp("BatWatcher", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    let out = srv.cmd("setblock 4 205 4 minecraft:stone");
    assert!(!out.contains("Failed"), "ceiling setblock: {out}");
    let eid = srv.summon_eid("minecraft:bat", 4.5, 204.0, 4.5, "{BatFlags:1b}");
    srv.tick_n(3);
    assert!(bat_resting(&srv, eid), "bat with solid ceiling and no nearby player stays resting");
    // Break the ceiling block: bat must wake and start flying.
    let out = srv.cmd("setblock 4 205 4 minecraft:air");
    assert!(!out.contains("Failed"), "ceiling clear: {out}");
    srv.tick_n(2);
    assert!(!bat_resting(&srv, eid), "bat must wake when its ceiling block is removed");

    // Re-place ceiling and test wake-on-player-approach.
    let out = srv.cmd("setblock 12 205 4 minecraft:stone");
    assert!(!out.contains("Failed"), "ceiling2 setblock: {out}");
    let eid2 = srv.summon_eid("minecraft:bat", 12.5, 204.0, 4.5, "{BatFlags:1b}");
    srv.tick_n(3);
    assert!(bat_resting(&srv, eid2), "second bat rests under ceiling");
    srv.tp("BatWatcher", 12.5, 203.0, 4.5);
    srv.tick_n(3);
    assert!(!bat_resting(&srv, eid2), "resting bat must wake when a player approaches within 4 blocks");
}

#[test]
fn an_idle_allay_takes_off_and_flies_in_the_air() {
    let mut srv = boot();
    let eid = srv.summon_eid("minecraft:allay", 0.5, 201.0, 0.5, "{}");
    let (sx, sy, sz, _) = entity_state(&srv, eid);
    let mut max_y = sy;
    let mut max_h = 0.0f64;
    let mut saw_no_gravity = false;
    for _ in 0..200 {
        srv.tick();
        let (x, y, z, ng) = entity_state(&srv, eid);
        max_y = max_y.max(y);
        max_h = max_h.max(((x - sx).powi(2) + (z - sz).powi(2)).sqrt());
        saw_no_gravity |= ng;
    }
    let last = entity_state(&srv, eid);
    let (nav_done, wanted) = match &srv.server.entity_of(eid).unwrap().data {
        EntData::Mob(m) => (m.ai.navigation.is_done(), (m.ai.controls.move_control_ref().wanted_x, m.ai.controls.move_control_ref().wanted_y, m.ai.controls.move_control_ref().wanted_z)),
        _ => (true, (0.0, 0.0, 0.0)),
    };
    assert!(saw_no_gravity, "idle allay must engage FlyingMoveControl and set no_gravity");
    assert!(max_y > sy + 0.5, "idle allay stayed on the ground: start_y={sy}, max_y={max_y}, max_h={max_h}, last={last:?}, nav_done={nav_done}, wanted={wanted:?}");
    assert!(max_h > 0.5, "idle allay did not fly horizontally: max_h={max_h}");
}

#[test]
fn a_vex_persists_no_gravity_across_ticks() {
    let mut srv = boot();
    let eid = srv.summon_eid("minecraft:vex", 0.5, 204.0, 0.5, "{}");
    srv.tick_n(4);
    let (_, _, _, ng) = entity_state(&srv, eid);
    assert!(ng, "vex must persist entity no_gravity=true across ticks");
}

#[test]
fn a_parrot_takes_off_and_flies_in_the_air() {
    let mut srv = boot();
    let eid = srv.summon_eid("minecraft:parrot", 0.5, 201.0, 0.5, "{}");
    let (sx, sy, sz, _) = entity_state(&srv, eid);
    let mut max_y = sy;
    let mut max_h = 0.0f64;
    for _ in 0..260 {
        srv.tick();
        let (x, y, z, _) = entity_state(&srv, eid);
        max_y = max_y.max(y);
        max_h = max_h.max(((x - sx).powi(2) + (z - sz).powi(2)).sqrt());
    }
    assert!(max_y > sy + 0.4, "parrot stayed on the ground: start_y={sy}, max_y={max_y}");
    assert!(max_h > 0.4, "parrot did not fly horizontally: max_h={max_h}");
}
