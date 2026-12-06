//! `Strider.tick`'s suffocation rule with a rider strider (`Strider`):
//! `onWarmStrider = getVehicle() instanceof Strider strider && !strider.isSuffocating()`, and the
//! strider suffocates unless it is in warm blocks or on a warm strider.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::passengers;
use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.tick_n(2);
    srv
}

fn striders(srv: &TestServer) -> Vec<i32> {
    srv.server.overworld().entities.iter().filter(|e| !e.removed && e.kind.type_name() == "minecraft:strider").map(|e| e.eid).collect()
}

fn suffocating(srv: &TestServer, eid: i32) -> bool {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).is_some_and(|e| match &e.data {
        EntData::Mob(m) => matches!(m.variant, MobVariant::Strider { suffocating: true, .. }),
        _ => false,
    })
}

/// A cold strider riding a strider that stands in lava (warm) does not suffocate; once the vehicle
/// is cold too, the rider suffocates.
#[test]
fn a_rider_strider_is_warm_only_while_its_vehicle_is_warm() {
    let mut srv = boot();
    srv.cmd("setblock 5 201 0 minecraft:lava");
    srv.cmd("summon minecraft:strider 5.5 201.0 0.5 {NoGravity:1b}");
    srv.cmd("summon minecraft:strider 1.5 201.0 0.5 {NoGravity:1b}");
    let s = striders(&srv);
    assert_eq!(s.len(), 2, "two striders summoned");
    let (rider, vehicle) = (s[1], s[0]);
    assert!(passengers::mount(&mut srv.server, rider, vehicle), "the cold strider mounts the warm one");
    srv.tick_n(3);
    assert!(!suffocating(&srv, vehicle), "the vehicle stands in lava, so it is warm");
    assert!(!suffocating(&srv, rider), "a strider riding a warm strider is warm (onWarmStrider)");

    srv.cmd("setblock 5 201 0 minecraft:air");
    srv.tick_n(3);
    assert!(suffocating(&srv, vehicle), "the vehicle out of the lava is cold");
    assert!(suffocating(&srv, rider), "a cold vehicle no longer warms its rider");
}
