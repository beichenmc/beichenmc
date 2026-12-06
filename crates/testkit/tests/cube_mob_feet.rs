//! `AbstractCubeMob.setSize` (`AbstractCubeMob`) keeps the feet where they are: the box
//! scales with the size and `Entity.refreshDimensions` rebuilds it from the position, so a slime that
//! grows or shrinks stays on its floor. The store keeps the physics centre, so the shift is applied
//! to the centre (half the height change).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::slime;
use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv
}

fn feet_y(srv: &TestServer, eid: i32) -> f64 {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("slime").feet_pos().y
}

fn size_of(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("slime").data {
        EntData::Mob(m) => match m.variant {
            beichen_player::entity::living::MobVariant::Slime { size, .. } => size,
            _ => panic!("not a slime"),
        },
        _ => panic!("not a mob"),
    }
}

/// Growing and shrinking a slime with `setSize` keeps its feet on the floor.
#[test]
fn a_slime_resized_keeps_its_feet() {
    let mut srv = boot();
    let eid = srv.summon_eid("minecraft:slime", 0.5, 201.0, 0.5, "{NoAI:1b}");
    let before = feet_y(&srv, eid);
    slime::set_size(&mut srv.server, eid, 4);
    assert_eq!(size_of(&srv, eid), 4, "the size slot is written");
    assert!((feet_y(&srv, eid) - before).abs() < 1e-6, "growing keeps the feet at {before} (now {})", feet_y(&srv, eid));
    slime::set_size(&mut srv.server, eid, 2);
    assert!((feet_y(&srv, eid) - before).abs() < 1e-6, "shrinking keeps the feet at {before} (now {})", feet_y(&srv, eid));
}
