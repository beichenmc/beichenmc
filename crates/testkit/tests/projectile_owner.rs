//! A projectile never hits its own owner before `leftOwner` latches (`Projectile.canHitEntity`,
//! `Projectile`). `checkLeftOwner` (`Projectile`) latches it only once the
//! projectile's box, swept along its velocity and inflated by 1, misses every box of the owner. A
//! projectile that is still in that range keeps the owner excluded, however many ticks it has flown.

use beichen_server::gameplay::projectiles;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "OwnerHit";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("fill -40 200 -40 40 200 40 minecraft:stone");
    srv.cmd("fill -40 201 -40 40 215 40 minecraft:air");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 10.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 6);
    (srv, c)
}

/// Throws one `item` from the player (`instant_throw`, the path a real throw takes) and returns the
/// projectile's eid.
fn throw(srv: &mut TestServer, c: &mut FakeClient, item: &str) -> i32 {
    srv.give(N, item, 1);
    c.hold(srv, item);
    let eid = srv.eid(N);
    let stack = {
        let p = srv.player_mut(N);
        p.y_rot = 0.0;
        p.x_rot = 0.0;
        p.inventory.slots[36 + p.inventory.selected as usize]
            .0
            .clone()
            .expect("item in hand")
    };
    assert!(projectiles::instant_throw(&mut srv.server, eid, 0, &stack), "{item} is thrown");
    srv.server
        .level(LevelId::OVERWORLD)
        .entities
        .iter()
        .find(|e| e.owner == Some(eid))
        .map(|e| e.eid)
        .expect("the projectile is spawned for its owner")
}

/// Puts a flying projectile just outside the owner's box (x = 11.4: the owner's box ends at x = 10.8, the
/// projectile's box is 0.125 half-wide) and sends it west at 0.1 blocks per tick with no gravity. It reaches
/// the owner's box about tick 6, past the old 4-tick grace, and the whole crossing stays inside the owner's
/// inflated range, so `leftOwner` never latches and the owner is never a valid hit.
fn cross_owner_box(srv: &mut TestServer, eid: i32) {
    let e = srv.server.entity_of_mut(eid).expect("the projectile exists");
    e.pos = Vec3::new(11.4, e.pos.y, 0.5);
    e.vel = Vec3::new(-0.1, 0.0, 0.0);
    e.no_gravity = true;
}

/// Asserts the projectile survived 10 ticks (it crosses the owner's box in that window), never latched
/// `leftOwner`, and left the owner where it was.
fn assert_owner_never_hit(srv: &mut TestServer, eid: i32) {
    let before = srv.player(N).pos;
    srv.tick_n(10);
    let e = srv.server.entity_of(eid).expect("the projectile is still flying");
    assert!(!e.removed, "the projectile did not hit its owner and is still flying");
    assert!(!e.left_owner, "the projectile never left its owner's range, so leftOwner stays false");
    let after = srv.player(N).pos;
    assert_eq!(after, before, "the owner was not teleported or moved by its own projectile");
}

/// `ThrownEnderpearl` is a `ThrowableProjectile`: its hit query skips the owner until `leftOwner`.
#[test]
fn a_pearl_crossing_its_owners_box_never_hits_the_owner() {
    let (mut srv, mut c) = boot();
    let eid = throw(&mut srv, &mut c, "ender_pearl");
    cross_owner_box(&mut srv, eid);
    assert_owner_never_hit(&mut srv, eid);
}

/// `Snowball` shares the throwable hit query with the pearl.
#[test]
fn a_snowball_crossing_its_owners_box_never_hits_the_owner() {
    let (mut srv, mut c) = boot();
    let eid = throw(&mut srv, &mut c, "snowball");
    cross_owner_box(&mut srv, eid);
    assert_owner_never_hit(&mut srv, eid);
}

/// `AbstractArrow.canHitEntity` (`AbstractArrow`) reads the same `leftOwner` latch: an
/// arrow crossing its owner's box never hits the owner.
#[test]
fn an_arrow_crossing_its_owners_box_never_hits_the_owner() {
    let (mut srv, _c) = boot();
    let owner = srv.eid(N);
    let eid = srv.summon_eid("minecraft:arrow", 11.4, 202.0, 0.5, "{NoGravity:1b}");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.owner = Some(owner);
    }
    cross_owner_box(&mut srv, eid);
    assert_owner_never_hit(&mut srv, eid);
}
