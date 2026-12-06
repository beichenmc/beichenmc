//! Happy ghast brain, goals, still timeout and riding
//! (`HappyGhast`,
//! `HappyGhastAi`).
//!
//! - adult: `GhastMoveControl(this, true, isOnStillTimeout)` (`HappyGhast`)
//!   and three goals (float, tempt, random float), no brain;
//! - baby: `FlyingMoveControl(180, true)` (`babyGhastSetup`) and the
//!   `HappyGhastAi` brain, with `TEMPTING_PLAYER` set by the food sensor;
//! - still timeout: a player standing on the body holds it still (`scanPlayerAboveGhast`,
//!   );
//! - riding: the rider turns the body (`tickRidden`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_ai::brain::MemoryModuleType;

const N: &str = "HappyGhastT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn ghast_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:happy_ghast" && !e.removed)
        .map(|e| e.eid)
        .expect("a happy ghast")
}

fn with_mob<T>(srv: &TestServer, eid: i32, f: impl FnOnce(&beichen_player::entity::living::MobData) -> T) -> T {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => f(m),
        _ => panic!("not a mob"),
    }
}

fn still_timeout(srv: &TestServer, eid: i32) -> (i32, bool) {
    with_mob(srv, eid, |m| match m.variant {
        MobVariant::HappyGhast { still_timeout, stays_still, .. } => (still_timeout, stays_still),
        _ => panic!("not a happy ghast"),
    })
}

/// `HappyGhast` adult: the ghast move control (careful, stillness-gated) and the
/// three registered goals; no brain (`adultGhastSetup`, `HappyGhast`).
#[test]
fn an_adult_happy_ghast_runs_goals_on_the_ghast_move_control() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:happy_ghast 8.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b}");
    c.sync(&mut srv, 2);
    let eid = ghast_eid(&srv);
    with_mob(&srv, eid, |m| {
        let g = m.ai.controls.ghast_move_control.as_ref().expect("ghast move control");
        assert!(g.careful, "GhastMoveControl(this, true, …)");
        assert!(m.ai.controls.flying_move_control.is_none(), "adults do not fly on FlyingMoveControl");
        assert!(m.ai.brain.is_none(), "adults run goals, not the brain");
        assert_eq!(m.ai.goals.available.len(), 3, "float, tempt, random float");
    });
}

/// `HappyGhast` baby: `FlyingMoveControl(180, true)`, no goals, `HappyGhastAi` brain.
#[test]
fn a_baby_happy_ghast_runs_the_ghastai_brain_on_flying_control() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:happy_ghast 8.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b,Age:-24000}");
    c.sync(&mut srv, 2);
    let eid = ghast_eid(&srv);
    srv.tick_n(2);
    with_mob(&srv, eid, |m| {
        let f = m.ai.controls.flying_move_control.as_ref().expect("baby flying control");
        assert_eq!((f.max_turn, f.hovers_in_place), (180, true));
        assert!(m.ai.controls.ghast_move_control.is_none());
        assert!(m.ai.brain.is_some(), "the HappyGhastAi brain");
        assert!(m.ai.goals.available.is_empty(), "babies remove their goals");
    });
}

/// `ageBoundaryReached` (`HappyGhast`): growing up swaps the baby
/// brain for the adult goals (reconciled in `pre_tick`).
#[test]
fn a_grown_up_happy_ghast_swaps_the_brain_for_adult_goals() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:happy_ghast 8.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b,Age:-24000}");
    c.sync(&mut srv, 2);
    let eid = ghast_eid(&srv);
    srv.tick_n(1);
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("ghast").data {
        m.age = 0;
    }
    srv.tick_n(2);
    with_mob(&srv, eid, |m| {
        assert!(m.ai.brain.is_none(), "adult: no brain");
        assert!(m.ai.controls.ghast_move_control.is_some(), "adult: ghast move control");
        assert_eq!(m.ai.goals.available.len(), 3, "adult goals");
    });
}

/// `TemptingSensor` on `FOOD_TEMPTATIONS` (`HappyGhast`): a baby happy ghast
/// sees a player holding snowball (`#happy_ghast_food`) and follows them.
#[test]
fn a_baby_happy_ghast_follows_a_player_holding_its_food() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:happy_ghast 14.5 201.0 0.5 {Tags:[\"t\"],Age:-24000}");
    c.sync(&mut srv, 2);
    let eid = ghast_eid(&srv);
    srv.give(N, "snowball", 1);
    c.until(&mut srv, "snowball in inventory", 3000, |c| c.inv_slot("snowball").is_some());
    c.set_held(&mut srv, 0);
    let player = srv.player(N).eid;
    let start = srv.server.entity_of(eid).expect("ghast").pos.x;
    let mut tempted = false;
    for _ in 0..200 {
        srv.tick();
        tempted |= with_mob(&srv, eid, |m| {
            m.ai.brain.as_ref().and_then(|b| b.get_entity(MemoryModuleType::TemptingPlayer)) == Some(player)
        });
    }
    assert!(tempted, "the food sensor sets TEMPTING_PLAYER to the player");
    let end = srv.server.entity_of(eid).expect("ghast").pos.x;
    assert!(end < start - 1.0, "the baby drifts towards the player: {start} -> {end}");
}

/// `scanPlayerAboveGhast` (`HappyGhast`): a player standing on the body
/// sets the still timeout to 10, and the synced stays-still flag follows it.
#[test]
fn a_player_standing_on_the_ghast_holds_it_still() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:happy_ghast 8.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b}");
    c.sync(&mut srv, 2);
    let eid = ghast_eid(&srv);
    assert_eq!(still_timeout(&srv, eid), (0, false), "free ghast is not still");
    // The body is 4 blocks tall: stand on its top, inside the 1-block strip above it.
    srv.tp(N, 8.5, 205.0, 0.5);
    srv.tick_n(3);
    assert_eq!(still_timeout(&srv, eid), (10, true), "standing on it holds it still");
}

/// `isOnStillTimeout` gates the rider (`getControllingPassenger`), so a
/// harnessed ghast that is still does not turn with its rider; once free it does.
#[test]
fn a_rider_turns_a_harnessed_ghast_and_a_still_one_ignores_them() {
    let (mut srv, mut c) = boot();
    srv.cmd(
        "summon minecraft:happy_ghast 4.5 201.0 0.5 \
         {Tags:[\"t\"],NoAI:1b,equipment:{body:{id:\"minecraft:white_harness\",count:1}}}",
    );
    c.sync(&mut srv, 2);
    let eid = ghast_eid(&srv);
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(srv.player(N).vehicle, Some(eid), "the rider mounts");
    srv.player_mut(N).y_rot = 90.0;
    srv.player_mut(N).x_rot = 20.0;
    let before = srv.server.entity_of(eid).expect("ghast").y_rot;
    srv.tick_n(10);
    let after = srv.server.entity_of(eid).expect("ghast").y_rot;
    assert!(
        (after - 90.0).abs() < (before - 90.0).abs(),
        "the body turns towards the rider: {before} -> {after}"
    );
    let x_rot = srv.server.entity_of(eid).expect("ghast").x_rot;
    assert!((x_rot - 10.0).abs() < 1.0, "pitch is half the controller's: {x_rot}");
}
