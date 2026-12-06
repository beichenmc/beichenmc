//! Fox sleep, perch and seek shelter (`Fox`): a fox under a roof in daylight, with nothing alertable
//! near it, falls asleep (`SleepGoal`); an open-sky fox sits to look around now and then (`PerchAndSearchGoal`); and a
//! fox in the open walks to a covered cell (`SeekShelterGoal`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

const N: &str = "FoxBot";

fn boot() -> (TestServer, beichen_testkit::FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = beichen_testkit::FakeClient::connect(&mut srv, N);
    // Creative: never alertable (`FoxAlertableEntitiesSelector`, `Fox`).
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 1000");
    (srv, c)
}

/// The first fox's `(sleeping, sitting, x)`.
fn fox_state(srv: &TestServer) -> (bool, bool, f64) {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:fox")
        .expect("a fox");
    let EntData::Mob(m) = &e.data else { panic!("the fox is a mob") };
    let MobVariant::Fox { sleeping, sitting, .. } = m.variant else { panic!("not a fox") };
    (sleeping, sitting, e.pos.x)
}

#[test]
fn a_fox_under_a_roof_in_daylight_falls_asleep() {
    let (mut srv, _c) = boot();
    // A stone roof at y=203 with walls around it: the fox stays under the roof, with no sky above it.
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 203 -4 4 203 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 202 -4 minecraft:stone");
    srv.cmd("fill -4 201 4 4 202 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 -4 202 4 minecraft:stone");
    srv.cmd("fill 4 201 -4 4 202 4 minecraft:stone");
    srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    // `SleepGoal.canSleep` (`Fox`): the countdown (under 70 ticks) then sleep.
    let mut slept = false;
    for _ in 0..400 {
        srv.tick();
        if fox_state(&srv).0 {
            slept = true;
            break;
        }
    }
    assert!(slept, "the fox falls asleep under the roof within 400 ticks");
}

#[test]
fn a_fox_in_the_open_perches_now_and_then() {
    let (mut srv, _c) = boot();
    srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    // `PerchAndSearchGoal.canUse` rolls a 2% chance a tick (`Fox`): it sits (`Sitting`, flag 1).
    let mut sat = false;
    for _ in 0..1500 {
        srv.tick();
        if fox_state(&srv).1 {
            sat = true;
            break;
        }
    }
    assert!(sat, "the fox sits to look around within 1500 ticks");
}

#[test]
fn a_fox_in_the_open_seeks_a_covered_cell() {
    let (mut srv, _c) = boot();
    // A roof over x,z in [-6, 6] at y=204: the platform outside it is open sky. The fox starts outside.
    srv.cmd("fill -6 204 -6 6 204 6 minecraft:stone");
    srv.summon_eid("minecraft:fox", -8.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    // `SeekShelterGoal` runs on a 50-tick interval (`reducedTickDelay(100)`), then flees the sky (`FleeSunGoal`). The
    // fox re-seeks every 100 ticks and wanders in between, so the test asks whether it reaches a covered cell at any
    // point in the window, not where it ends up.
    let mut under_roof = false;
    for _ in 0..1500 {
        srv.tick();
        if fox_state(&srv).2 > -6.0 {
            under_roof = true;
            break;
        }
    }
    assert!(under_roof, "the fox walks under the roof within 1500 ticks");
}
