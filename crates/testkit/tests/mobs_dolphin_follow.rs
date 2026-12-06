//! `FollowPlayerRiddenEntityGoal` (`FollowPlayerRiddenEntityGoal`) on a boat: a dolphin
//! engages with a player who drives a boat along +x. The rider rides the boat each tick, so its
//! horizontal movement (`hasMovedHorizontallyRecently`) and facing (`Direction.fromYRot`) feed the
//! goal; the boat-follow goal (priority 8, `Dolphin`) must run while the boat moves.

use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::Vec3;
use std::collections::HashSet;

const N: &str = "DolphinFollowT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("time set 6000");
    // A long water strip the boat and the dolphin share. `setup_platform` floors only x ∈ [-15, 15];
    // a 1-block strip over air lets a swimmer sink out of it (vanilla too), so floor the strip.
    srv.cmd("fill 0 200 -3 40 200 3 minecraft:stone");
    srv.cmd("fill 0 201 -3 40 201 3 minecraft:water");
    (srv, c)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, z: f64) -> i32 {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let (x, z) = (coord(x), coord(z));
    srv.cmd(&format!("summon minecraft:{kind} {x} 201.0 {z}"));
    srv.tick_n(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == format!("minecraft:{kind}"))
        .map(|e| e.eid)
        .expect("summoned entity")
}

fn pos(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").pos
}

/// One tick of driving: the boat moves 0.1 blocks east and the server ticks once. The rider
/// rides the boat (`tick_riders`), so the player's `lastKnownSpeed` (`Entity.computeSpeed`) is
/// non-zero on every tick, as a vanilla client keeps it by sending a vehicle packet each tick.
/// The packet path itself is `FakeClient::move_vehicle`, which barriers: the server then ticks
/// a timing-dependent number of times per packet, and the rider's speed reads zero on the extra
/// ticks, which made the drive flaky.
fn drive_one_tick(srv: &mut TestServer, boat: i32) {
    if let Some(e) = srv.server.entity_of_mut(boat) {
        e.pos.x += 0.1;
    }
    srv.tick_n(1);
}

/// Whether the dolphin's ridden-boat follow goal (`FollowPlayerRiddenEntityGoal` for `AbstractBoat`, priority 8,
/// `Dolphin`) is running. It holds no flags (`FollowPlayerRiddenEntityGoal` never calls `setFlags`), so
/// it is identified by its class; the other priority-8 goal, `PlayWithItemsGoal`, is a different class.
fn boat_follow_running(srv: &TestServer, eid: i32) -> bool {
    let Some(e) = srv.server.overworld().entities.iter().find(|e| e.eid == eid) else {
        return false;
    };
    let EntData::Mob(m) = &e.data else { return false };
    m.ai
        .goals
        .available
        .iter()
        .any(|w| w.running && w.priority == 8 && w.goal.class_name() == "FollowPlayerRiddenEntityGoal")
}

/// A dolphin beside a boat that a player drives along +x engages with the boat: the boat-follow
/// goal runs while the rider drives (it was stalled here: the boat was missing from the mob
/// queries, so the goal never found its rider), and the dolphin swims east with the boat.
///
/// The dolphin's route is random (random swim, jumps), so the test does not assert where it ends
/// up: a 1-block pool with open ends lets it leave the water, which the boat then outruns.
#[test]
fn a_dolphin_trails_a_boat_driven_along_plus_x() {
    let (mut srv, mut c) = boot();
    let boat = summon(&mut srv, "oak_boat", 4.5, 0.5);
    // Above the water surface (≈201.89), where the eye is out of the fluid and a rider fits.
    if let Some(e) = srv.server.entity_of_mut(boat) {
        e.pos.y = 202.0;
    }
    // A boat refuses riders while its eye is in water; it floats up over ~40 ticks (`vehicles.rs`).
    c.sync(&mut srv, 40);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(N).vehicle, Some(boat), "the player boarded the boat");
    // Face east (+x): yaw -90, `Direction.fromYRot(-90)` = east. The goal swims the dolphin
    // ten blocks ahead of the player in that direction once it is close.
    c.look_at(&mut srv, Vec3 { x: 40.0, y: 201.0, z: 0.5 });

    let dolphin = summon(&mut srv, "dolphin", 1.5, 0.5);
    let start_x = pos(&srv, dolphin).x;
    let mut engaged_ticks = 0;
    let mut furthest_x = start_x;
    for _ in 0..200 {
        drive_one_tick(&mut srv, boat);
        if boat_follow_running(&srv, dolphin) {
            engaged_ticks += 1;
        }
        furthest_x = furthest_x.max(pos(&srv, dolphin).x);
    }
    let b = pos(&srv, boat);
    assert!(
        engaged_ticks > 0,
        "the boat-follow goal ran while the boat was driven (boat x {:.2})",
        b.x
    );
    assert!(
        furthest_x > start_x + 1.0,
        "the dolphin swam east after the boat: {start_x:.2} → furthest {furthest_x:.2} (boat x {:.2})",
        b.x
    );
}


/// Control: the same dolphin in the same pool with no boat or rider. It moves on its own, so a
/// dolphin that stays put in the boat test is blocked by the boat or its rider, not the pool.
#[test]
fn control_dolphin_alone_in_the_pool_moves() {
    let (mut srv, _c) = boot();
    let dolphin = summon(&mut srv, "dolphin", 1.5, 0.5);
    let start = pos(&srv, dolphin);
    srv.tick_n(200);
    let end = pos(&srv, dolphin);
    let moved = ((end.x - start.x).powi(2) + (end.z - start.z).powi(2)).sqrt();
    assert!(moved > 0.5, "a lone dolphin moves in its pool: {moved:.2} blocks");
}

/// Control: an empty boat next to the dolphin, no rider. Separates the boat from its rider.
#[test]
fn control_dolphin_with_an_empty_boat_moves() {
    let (mut srv, _c) = boot();
    summon(&mut srv, "oak_boat", 4.5, 0.5);
    let dolphin = summon(&mut srv, "dolphin", 1.5, 0.5);
    let start = pos(&srv, dolphin);
    srv.tick_n(200);
    let end = pos(&srv, dolphin);
    let moved = ((end.x - start.x).powi(2) + (end.z - start.z).powi(2)).sqrt();
    assert!(moved > 0.5, "a dolphin moves past an empty boat: {moved:.2} blocks");
}
