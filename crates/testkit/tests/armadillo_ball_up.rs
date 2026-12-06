//! `ArmadilloAi.ArmadilloBallUp` (`ArmadilloAi`) runs as a `Behavior` with `BALL_UP_STAY_IN_STATE`
//! (5 minutes). At the timeout, `stop` rolls out only when the armadillo cannot stay rolled up
//! (`canStayRolledUp`, `Armadillo`). A leashed armadillo cannot stay rolled up.

use beichen_player::entity::leash::{LeashData, LeashHolder};
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::armadillo;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn scared_armadillo(srv: &mut TestServer) -> i32 {
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("summon minecraft:armadillo 2.5 201.0 2.5 {NoAI:1b}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:armadillo")
        .map(|e| e.eid)
        .expect("armadillo");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("armadillo").data {
        if let MobVariant::Armadillo { state, danger_ticks, ball_up_ticks, .. } = &mut m.variant {
            *state = armadillo::STATE_SCARED;
            // The danger memory stays present for the whole check.
            *danger_ticks = 1000;
            // One tick left in the ball-up behaviour.
            *ball_up_ticks = 1;
        }
    }
    eid
}

fn state_of(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("armadillo").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Armadillo { state, .. } => state,
            _ => panic!("not an armadillo"),
        },
        _ => panic!("not a mob"),
    }
}

/// A leashed armadillo cannot stay rolled up, so the ball-up timeout rolls it out (`stop`, `ArmadilloAi`).
#[test]
fn a_leashed_armadillo_rolls_out_when_its_ball_up_times_out() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let eid = scared_armadillo(&mut srv);
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("armadillo").data {
        m.leash = Some(LeashData {
            holder: Some(LeashHolder::Knot(BlockPos::new(2, 201, 2))),
            deferred: None,
            angular_momentum: 0.0,
            holder_uuid: None,
        });
    }
    srv.tick_n(1);
    assert_eq!(state_of(&srv, eid), armadillo::STATE_IDLE, "the timed-out ball-up rolls out a leashed armadillo");
}

/// An unleashed armadillo can stay rolled up, so its ball-up restarts and the scared state holds.
#[test]
fn an_unleashed_armadillo_stays_scared_when_its_ball_up_times_out() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let eid = scared_armadillo(&mut srv);
    srv.tick_n(1);
    assert_eq!(state_of(&srv, eid), armadillo::STATE_SCARED, "the timeout keeps an armadillo that can stay rolled up");
}
