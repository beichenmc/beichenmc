//! Tadpole brain (`TadpoleAi`, `Tadpole`).
//! - `FROG_TEMPTATIONS` (`FrogAi.getTemptations`, `#frog_food`) sets
//!   `TEMPTING_PLAYER`; `FollowTemptation` then looks at the player
//!   (`FollowTemptation.tick`);
//! - `AnimalPanic(2.0F)` (`TadpoleAi`) runs when a `#panic_causes`
//!   hit lands: `HURT_BY` is set from the last damage source (`HurtBySensor`,
//!   ), which need not come from a mob.

use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use mc_ai::brain::{MemoryModuleType, MemoryStatus};
use beichen_player::entity::store::EntData;

const N: &str = "TadpoleBrainT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn tadpole_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:tadpole" && !e.removed)
        .map(|e| e.eid)
        .expect("a tadpole")
}

fn with_brain<T>(srv: &TestServer, eid: i32, f: impl FnOnce(&mc_ai::brain::Brain) -> T) -> T {
    match &srv.server.entity_of(eid).expect("tadpole").data {
        EntData::Mob(m) => f(m.ai.brain.as_ref().expect("the tadpole brain")),
        _ => panic!("not a mob"),
    }
}

/// `FROG_TEMPTATIONS` (`SensorType`): a player holding slime balls (`#frog_food`)
/// becomes the tempting player, and `FollowTemptation` looks at them.
#[test]
fn a_tadpole_follows_a_player_holding_frog_food() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:tadpole 10.5 201.0 0.5 {Tags:[\"t\"]}");
    c.sync(&mut srv, 2);
    let eid = tadpole_eid(&srv);
    srv.give(N, "slime_ball", 1);
    c.until(&mut srv, "slime ball in inventory", 3000, |c| c.inv_slot("slime_ball").is_some());
    c.set_held(&mut srv, 0);
    c.barrier(&mut srv);
    let player = srv.player(N).eid;
    srv.tick_n(30);
    with_brain(&srv, eid, |b| {
        assert_eq!(
            b.get_entity(MemoryModuleType::TemptingPlayer),
            Some(player),
            "the frog-food sensor picks the holding player"
        );
        assert!(
            b.has_memory(MemoryModuleType::LookTarget),
            "FollowTemptation looks at the tempting player"
        );
    });
}

/// `AnimalPanic` (`TadpoleAi`): an arrow is a `#panic_causes` source, so the
/// hit starts a panic that holds `IS_PANICKING` for 100..=120 ticks.
#[test]
fn a_tadpole_panics_when_an_arrow_hits_it() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:tadpole 10.5 201.0 0.5 {Tags:[\"t\"]}");
    c.sync(&mut srv, 2);
    let eid = tadpole_eid(&srv);
    srv.tick_n(3);
    let src = mk_simple_source("minecraft:arrow");
    hurt_mob(&mut srv.server, eid, &src, 1.0, None);
    srv.tick_n(25);
    with_brain(&srv, eid, |b| {
        assert!(
            b.check_memory(MemoryModuleType::IsPanicking, MemoryStatus::ValuePresent),
            "the arrow hit starts the panic"
        );
    });
}
