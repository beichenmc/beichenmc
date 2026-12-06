//! `LivingEntity.baseTick`'s border hurt (`LivingEntity`):
//!
//! ```java
//! } else if (isPlayer && !level.getWorldBorder().isWithinBounds(this.getBoundingBox())) {
//!    double dist = level.getWorldBorder().getDistanceToBorder(this) + level.getWorldBorder().getSafeZone();
//!    if (dist < 0.0) {
//!       double damagePerBlock = level.getWorldBorder().getDamagePerBlock();
//!       if (damagePerBlock > 0.0) {
//!          this.hurtServer(level, this.damageSources().outOfBorder(),
//!              Math.max(1, Mth.floor(-dist * damagePerBlock)));
//! ```
//!
//! The packet_diff `border` scenario puts a player outside the border and the
//! oracle hurts them; ours did not. These tests are the minimal form.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "BorderDmg";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("worldborder center 0 0");
    srv.cmd("worldborder set 32 0");
    srv.cmd("worldborder damage amount 0.2");
    srv.cmd("worldborder damage buffer 0");
    c.sync(&mut srv, 6);
    (srv, c)
}

/// A player teleported OUTSIDE a settled border takes `outside_border` damage on
/// the following ticks, and is not silently moved back inside first.
#[test]
fn a_player_outside_the_border_takes_damage() {
    let (mut srv, _c) = boot();
    // 40 blocks out on x, radius is 16.
    srv.tp(N, 40.5, 201.0, 0.5);
    let before = srv.health(N);
    srv.tick_n(5);
    assert!(
        srv.health(N) < before,
        "outside the border the player must be hurt (LivingEntity); \
         health stayed {} at x={}",
        before,
        srv.player(N).pos.x,
    );
}

/// Vanilla does NOT teleport a player back inside: the border is a collision
/// shape, so a `/tp` outside leaves them outside (and hurt). Our post-move clamp
/// used to snap them back on the boundary, which made the damage above
/// unreachable — a UHC game could never be ended by its border.
#[test]
fn a_teleport_outside_the_border_is_not_undone() {
    let (mut srv, _c) = boot();
    srv.tp(N, 40.5, 201.0, 0.5);
    srv.tick_n(3);
    let x = srv.player(N).pos.x;
    assert!(
        x > 30.0,
        "a `/tp` outside the border must leave the player outside (vanilla's \
         border collision only stops MOVEMENT), got x={x}",
    );
}

fn entity_x(srv: &TestServer, eid: i32) -> f64 {
    srv.server.entity_of(eid).expect("entity still tracked").pos.x
}

/// The border never relocates an entity that is not crossing it: the wall is a
/// collision shape (`Entity.collectAllColliders` adds
/// `WorldBorder.getCollisionShape` only while `isInsideCloseToBorder`), so a box
/// already outside — here one the wall shrank past — stays where it is. The
/// port's post-move clamp used to put every entity in the loaded area onto the
/// edge: the meetups lobby border dragged cave bats and squid into the rock
/// along the wall, where they suffocated.
#[test]
fn an_entity_outside_the_border_is_not_dragged_onto_it() {
    let (mut srv, _c) = boot();
    srv.cmd("worldborder set 64 0");
    srv.tick_n(2);
    // Inside the 64-wide border (edge at x = 32), outside the 32-wide one.
    let cow = srv.summon("minecraft:cow", 24.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick_n(3);
    let x0 = entity_x(&srv, cow);
    srv.cmd("worldborder set 32 0");
    srv.tick_n(5);
    let x = entity_x(&srv, cow);
    assert!(
        (x - x0).abs() < 1e-9,
        "a shrinking wall passes a resting cow; nothing pulls it in (x {x0} -> {x})",
    );
    // An entity that first shows up outside is not moved either.
    let pig = srv.summon("minecraft:pig", 20.5, 201.0, 4.5, "{NoAI:1b}");
    srv.tick_n(5);
    let x = entity_x(&srv, pig);
    assert!((x - 20.5).abs() < 1e-9, "a pig summoned outside the border stays there, got x={x}");
}

/// The wall still stops an entity moving out from inside. The port's clamp runs
/// in the border phase, ahead of the entity phase, so the observation after a
/// tick can sit one tick of travel past the edge; without the wall a 1 block/tick
/// throw from x = 15 would end ~7 blocks further out.
#[test]
fn an_entity_moving_out_is_stopped_at_the_border() {
    let (mut srv, _c) = boot();
    // Edge at x = 16; item half width 0.125.
    let item = srv.summon(
        "minecraft:item",
        15.0,
        201.0,
        0.5,
        "{Item:{id:\"minecraft:stone\",count:1},Motion:[1.0d,0.0d,0.0d],PickupDelay:32767s}",
    );
    srv.tick_n(10);
    let x = entity_x(&srv, item);
    assert!(x < 17.0, "an item moving out must be held at the wall, got x={x}");
}
