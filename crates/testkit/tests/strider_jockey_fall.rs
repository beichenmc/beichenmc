//! A strider with a rider falls and lands like any other strider (`LivingEntity.travel` / `Entity.move` gravity, with the
//! rider carried along by `Entity.rideTick` → `positionRider`, `Entity`). A jockey's own `onGround` is not
//! updated while it rides (`rideTick` zeroes its motion, ticks it, and positions it; it never runs its own `move`), so it
//! reads `false` after the landing, as in vanilla.
//!
//! The jockey is built through NBT `Passengers`, so no random `Strider.finalizeSpawn` roll is involved. The vehicle is the
//! strider that has passengers; the jockey is also a strider, so the lookup must not take the first one it finds.

use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

/// The strider with a rider, i.e. the vehicle (`Entity.getPassengers`), `None` when there is none.
fn vehicle_eid(server: &Server) -> Option<i32> {
    server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:strider" && !e.passengers.is_empty())
        .map(|e| e.eid)
}

fn y_on_ground(server: &Server, eid: i32) -> (f64, bool) {
    let e = server.entity_of(eid).expect("entity");
    (e.pos.y, e.on_ground)
}

#[test]
fn a_strider_with_a_zombified_piglin_jockey_lands_on_stone() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    let out = srv.cmd("summon minecraft:strider 0.5 203.0 0.5 {Passengers:[{id:\"minecraft:zombified_piglin\"}]}");
    assert!(out.contains("Summoned"), "{out}");
    srv.tick_until("the vehicle lands on the stone", 120, |s| {
        vehicle_eid(s).is_some_and(|v| s.entity_of(v).expect("vehicle").on_ground)
    });
    let v = vehicle_eid(&srv.server).expect("vehicle");
    let (vy, on) = y_on_ground(&srv.server, v);
    // The stone top is y 201; a strider's centre is 0.85 above its feet (height 1.7).
    assert!(on, "the vehicle stands on the stone");
    assert!((vy - 201.85).abs() < 1e-3, "the vehicle's centre is 201.85 on the stone, got {vy}");
    let rider = srv.server.entity_of(v).expect("vehicle").passengers[0];
    let (ry, _) = y_on_ground(&srv.server, rider);
    // The jockey sits above the vehicle's centre (the strider's passenger attachment is 0.65625 up, Strider).
    assert!(ry > vy, "the jockey rides above the vehicle, got {ry} vs {vy}");
}

#[test]
fn a_strider_with_a_baby_strider_jockey_lands_on_the_lava_surface() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "JockeyT");
    c.sync(&mut srv, 3);
    srv.wait_client_loaded("JockeyT");
    srv.cmd("gamerule spawn_mobs false");
    srv.ensure_chunks(BlockPos::new(70, 201, 0), 4);
    srv.cmd("fill 38 199 -2 108 199 2 minecraft:stone");
    srv.cmd("fill 38 200 -2 108 200 2 minecraft:lava");
    srv.tp("JockeyT", 41.5, 203.0, 0.5);
    c.sync(&mut srv, 2);
    let out = srv.cmd("summon minecraft:strider 41.5 203.0 0.5 {Passengers:[{id:\"minecraft:strider\",IsBaby:1b}]}");
    assert!(out.contains("Summoned"), "{out}");
    srv.tick_until("the vehicle settles on the lava surface", 160, |s| {
        vehicle_eid(s).is_some_and(|v| s.entity_of(v).expect("vehicle").on_ground)
    });
    let v = vehicle_eid(&srv.server).expect("vehicle");
    let (vy, on) = y_on_ground(&srv.server, v);
    // The lava top is y 201 here too (the lava block is the source at y 200); the strider floats on it.
    assert!(on, "the vehicle is on the lava surface");
    assert!((vy - 201.35).abs() < 1e-3, "the vehicle's centre is 201.35 on the lava, got {vy}");
    srv.tick_n(40);
    let (vy2, _) = y_on_ground(&srv.server, v);
    assert!((vy2 - vy).abs() < 1e-6, "the vehicle does not keep sinking or hovering: {vy} then {vy2}");
    let rider = srv.server.entity_of(v).expect("vehicle").passengers[0];
    let (ry, _) = y_on_ground(&srv.server, rider);
    assert!(ry > vy2, "the jockey rides above the vehicle, got {ry} vs {vy2}");
    assert!(
        (ry - vy2 - (ry - vy)).abs() < 1e-6,
        "the jockey keeps its offset from the vehicle, got {ry} - {vy2}"
    );
}
