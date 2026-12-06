//! `SkeletonTrapGoal` (`animal/equine/SkeletonTrapGoal`) and the trap
//! decay in `SkeletonHorse.aiStep` (`SkeletonHorse`): a thunderstorm's
//! trap horse waits for a player within 10 blocks, then springs into a tamed horse
//! carrying an armoured skeleton, with three more skeleton horsemen around it. A
//! trap horse nobody comes to dies after 18000 ticks.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SkeletonTrap";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// `(tame, trap, trap_time)` of a skeleton horse, or `None` once it is gone.
fn horse_state(server: &beichen_server::server::Server, eid: i32) -> Option<(bool, bool, i32)> {
    let e = server.entity_of(eid)?;
    match &e.data {
        beichen_player::entity::store::EntData::Mob(m) => match m.variant {
            beichen_player::entity::living::MobVariant::SkeletonHorse { tame, trap, trap_time, .. } => {
                Some((tame, trap, trap_time))
            }
            _ => None,
        },
        _ => None,
    }
}

/// A trap horse two blocks from a player (within `SkeletonTrapGoal`'s 10-block
/// `hasNearbyAlivePlayer` check) springs on its first tick: the horse becomes a
/// tamed non-trap, and it and three more horses each carry a skeleton rider.
#[test]
fn trap_horse_springs_when_a_player_comes_near() {
    let (mut srv, mut c) = boot();
    // Two blocks from the player: inside the trigger range.
    let horse = srv.summon("minecraft:skeleton_horse", 2.5, 201.0, 0.5, "{SkeletonTrap:1b}");
    assert_eq!(horse_state(&srv.server, horse), Some((false, true, 0)), "a storm trap horse waits untamed");

    srv.tick_until("the trap horse springs", 40, |s| {
        horse_state(s, horse).is_some_and(|(_, trap, _)| !trap)
    });
    assert_eq!(horse_state(&srv.server, horse).map(|(tame, _, _)| tame), Some(true), "a sprung trap horse is tamed");

    // Four skeleton horses (the trap horse and three more), each with a skeleton rider.
    srv.tick_n(2);
    let horses = srv.eids_of("minecraft:skeleton_horse");
    assert_eq!(horses.len(), 4, "the trap horse plus three more horsemen");
    for h in &horses {
        let rider_ok = srv
            .eids_of("minecraft:skeleton")
            .into_iter()
            .any(|s| srv.server.entity_of(s).is_some_and(|e| e.vehicle == Some(*h)));
        assert!(rider_ok, "skeleton horse {h} carries a skeleton");
    }
    c.sync(&mut srv, 2);
}

/// A trap horse with no player in range waits, and a trap horse whose
/// `SkeletonTrapTime` is already at the 18000-tick cap is discarded on its next
/// tick (`trapTime++ >= 18000`, `SkeletonHorse`).
#[test]
fn untriggered_trap_horse_decays_after_its_life() {
    let (mut srv, mut c) = boot();
    // Far outside the 10-block trigger range.
    let horse = srv.summon("minecraft:skeleton_horse", 40.5, 201.0, 0.5, "{SkeletonTrap:1b,SkeletonTrapTime:17999}");
    srv.tick_n(1);
    assert_eq!(horse_state(&srv.server, horse), Some((false, true, 18_000)), "the trap horse keeps waiting");
    srv.tick_until("the untriggered trap horse decays", 10, |s| horse_state(s, horse).is_none());
    c.sync(&mut srv, 2);
}

/// `ServerLevel.tickThunder` (`ServerLevel`): the storm's trap horse is
/// created untamed and trapped at the strike, age 0, with no finalize roll. Its
/// trap state lives in the variant, so it is the same entity the trap goal springs.
#[test]
fn a_storm_trap_horse_is_spawned_trapped_and_untamed() {
    let (mut srv, _c) = boot();
    let pos = mc_data::math::Vec3::new(40.5, 201.0, 0.5);
    beichen_server::gameplay::mobs::skeleton_trap::spawn_storm_trap(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        pos,
    );
    let horse = *srv.eids_of("minecraft:skeleton_horse").last().expect("the storm trap horse");
    assert_eq!(horse_state(&srv.server, horse), Some((false, true, 0)));
    let feet = srv.server.entity_of(horse).expect("horse").feet_pos();
    assert!((feet.x - 40.5).abs() < 1e-9 && (feet.y - 201.0).abs() < 1e-9, "spawned at the strike: {feet:?}");
}
