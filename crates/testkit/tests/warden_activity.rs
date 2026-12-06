//! The warden's Investigate activity (`WardenAi.initInvestigateActivity`) and an
//! end-to-end idle run (`WardenAi.initIdleActivity`, `RandomStroll` + `DoNothing`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::warden;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_ai::brain::{Activity, Brain, MemoryModuleType};
use mc_data::math::BlockPos;

const N: &str = "ActBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    for eid in srv.server.overworld().entities.eids() {
        srv.server.remove_entity(eid);
    }
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -12.5, 201.0, 0.5);
    // A creative player is no sensor target, so the wandering warden never sniffs
    // it (a sniff would add its own disturbance and muddy the investigate timing).
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.server.core.config.difficulty = "normal".to_string();
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

fn summon_at(srv: &mut TestServer, x: f64) -> i32 {
    let x = coord(x);
    let out = srv.cmd(&format!("summon minecraft:warden {x} 201.0 0.5"));
    assert!(out.contains("Summoned"), "warden summon: {out}");
    srv.server
        .overworld()
        .entities
        .eids()
        .into_iter()
        .find(|&eid| {
            matches!(
                srv.server.entity_of(eid).map(|e| &e.data),
                Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Warden { .. })
            )
        })
        .expect("the summoned warden")
}

fn brain(srv: &TestServer, eid: i32) -> &Brain {
    match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => m.ai.brain.as_ref().expect("warden brain"),
        _ => panic!("not a mob"),
    }
}

fn feet_x(srv: &TestServer, eid: i32) -> f64 {
    srv.server.entity_of(eid).expect("warden").pos.x
}

/// A disturbance at (8, 201, 0) activates INVESTIGATE: the warden walks toward the
/// cell (`GoToTargetLocation`, speed 0.7). The memory expires after 100 ticks
/// (`DISTURBANCE_LOCATION_EXPIRY_TIME`), and INVESTIGATE stops with it.
#[test]
fn disturbance_drives_the_investigate_walk_then_expires() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    srv.tick_n(2);
    assert!(!brain(&srv, eid).is_active(Activity::Investigate));
    warden::set_disturbance_location(&mut srv.server, eid, BlockPos::new(8, 201, 0));
    srv.tick_n(2);
    assert!(brain(&srv, eid).is_active(Activity::Investigate), "a disturbance activates INVESTIGATE");
    assert!(brain(&srv, eid).has_memory(MemoryModuleType::WalkTarget), "GoToTargetLocation sets the walk target");
    srv.tick_n(40);
    let x = feet_x(&srv, eid);
    assert!(x < 12.0, "the warden walks toward the disturbance (x {x})");
    srv.tick_n(80);
    assert!(
        !brain(&srv, eid).is_active(Activity::Investigate),
        "INVESTIGATE stops when DISTURBANCE_LOCATION expires"
    );
}

/// With no player near, an idle warden wanders: `RandomStroll` (weight 2) and
/// `DoNothing` (weight 1) run under the IDLE `RunOne`, so over 300 ticks it leaves
/// its spawn cell and never digs (`DIG_COOLDOWN`, 1200 ticks, is still armed).
#[test]
fn idle_warden_wanders_while_nothing_is_around() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    let start = srv.server.entity_of(eid).expect("warden").pos;
    let mut moved = 0.0_f64;
    for _ in 0..30 {
        srv.tick_n(10);
        let p = srv.server.entity_of(eid).expect("warden").pos;
        moved = moved.max((p.x - start.x).abs().max((p.z - start.z).abs()));
    }
    assert!(moved >= 0.5, "the idle warden strolls away from its cell (moved {moved})");
    assert!(brain(&srv, eid).is_active(Activity::Idle), "IDLE is the active activity");
    assert!(!brain(&srv, eid).is_active(Activity::Dig), "DIG_COOLDOWN keeps it from digging");
}
