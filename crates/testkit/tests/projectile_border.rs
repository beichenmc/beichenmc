//! Projectile flight stops at the world border (`CollisionGetter.clipIncludingBorder`,
//! `CollisionGetter`):
//!
//! ```java
//! default BlockHitResult clipIncludingBorder(final ClipContext c) {
//!    BlockHitResult hitResult = this.clip(c);
//!    WorldBorder worldBorder = this.getWorldBorder();
//!    if (worldBorder.isWithinBounds(c.getFrom()) && !worldBorder.isWithinBounds(hitResult.getLocation())) {
//!       ...
//!       Vec3 hit = worldBorder.clampVec3ToBound(hitResult.getLocation());
//!       return new BlockHitResult(hit, deltaDirection, BlockPos.containing(hit), false, true);
//! ```
//!
//! `ThrowableProjectile`'s move (`ProjectileUtil.getHitResultOnMoveVector`, `ProjectileUtil`)
//! clips through it, so a pearl thrown past the wall stops at the wall and its owner stays inside.

use beichen_server::gameplay::{fishing, projectiles};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "PearlB";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The platform is 31 blocks wide; the flight must cross the wall over stone.
    srv.cmd("fill -40 200 -40 40 200 40 minecraft:stone");
    srv.cmd("fill -40 201 -40 40 215 40 minecraft:air");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 10.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // `worldborder center 0 0` centres on the block (`Vec2Argument.vec2(true)`), so with a 32-wide
    // border the east wall is at x = 16.5.
    srv.cmd("worldborder center 0 0");
    srv.cmd("worldborder set 32 0");
    c.sync(&mut srv, 6);
    (srv, c)
}

/// Hold a pearl and throw it from the player's eye with the given rotation (`instant_throw` is the
/// same path a real throw takes).
fn throw_pearl(srv: &mut TestServer, c: &mut FakeClient, yaw: f32, pitch: f32) {
    srv.give(N, "ender_pearl", 1);
    c.hold(srv, "ender_pearl");
    let eid = srv.eid(N);
    let stack = {
        let p = srv.player_mut(N);
        p.y_rot = yaw;
        p.x_rot = pitch;
        p.inventory.slots[36 + p.inventory.selected as usize]
            .0
            .clone()
            .expect("pearl in hand")
    };
    assert!(projectiles::instant_throw(&mut srv.server, eid, 0, &stack), "the pearl is thrown");
}

/// A pearl thrown at the east wall (x = 16.5) stops on the inner side; its owner is teleported there.
#[test]
fn a_pearl_thrown_past_the_border_lands_on_the_inner_side() {
    let (mut srv, mut c) = boot();
    // Facing +x (yaw -90), level.
    throw_pearl(&mut srv, &mut c, -90.0, 0.0);
    srv.tick_n(30);
    let x = srv.player(N).pos.x;
    assert!(
        x > 15.0 && x < 16.5,
        "the pearl stops at the wall (x = 16.5) and teleports its owner to the inner side, got x={x}",
    );
}

/// `ThrownEnderpearl.onHit` → `onHitBlock` teleports the owner to the pearl's `oldPosition()`
/// (`ThrownEnderpearl`), the tick-start position, which is in front of the wall. The old
/// "just above the hit block" destination would put the owner on top of this 4-high wall (y 205).
#[test]
fn a_pearl_thrown_into_a_wall_leaves_the_thrower_in_front_of_it() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 5 201 -3 5 204 3 minecraft:stone");
    srv.tp(N, 0.5, 201.0, 0.5);
    throw_pearl(&mut srv, &mut c, -90.0, 0.0);
    srv.tick_n(30);
    let p = srv.player(N).pos;
    assert!(
        p.x > 0.5 && p.x < 5.0,
        "the thrower lands in front of the wall at x = 5, got x={}",
        p.x
    );
    assert!(p.y < 204.5, "the thrower is not on top of the wall, got y={}", p.y);
}

/// A pearl thrown straight up into a ceiling at y = 205 leaves the thrower under it. Teleporting to
/// "just above the hit block" would put the owner on the ceiling's top (y 206) instead.
#[test]
fn a_pearl_thrown_into_a_ceiling_leaves_the_thrower_under_it() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill -3 205 -3 3 205 3 minecraft:stone");
    srv.tp(N, 0.5, 201.0, 0.5);
    // Pitch -90 is straight up.
    throw_pearl(&mut srv, &mut c, 0.0, -90.0);
    srv.tick_n(30);
    let y = srv.player(N).pos.y;
    assert!(y < 205.0, "the thrower stays under the ceiling at y = 205, got y={y}");
}

/// An arrow that flies into the border is deflected, not embedded: `Projectile.hitTargetOrDeflectSelf`'s
/// border arm (`Projectile`) runs `deflect(REVERSE, ..., 0.2)`, which multiplies the
/// movement by `-0.2 * 0.5` (`ProjectileDeflection`), so the arrow comes back at about 10%.
#[test]
fn an_arrow_flying_into_the_border_bounces_back() {
    let (mut srv, _c) = boot();
    let eid = srv.summon_eid("minecraft:arrow", 12.5, 203.0, 0.5, "{NoGravity:1b}");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.vel = Vec3::new(3.0, 0.0, 0.0);
    }
    srv.tick_until("the arrow is deflected off the border", 10, |s| {
        s.entity_of(eid).is_some_and(|e| e.vel.x < 0.0)
    });
    let e = srv.server.entity_of(eid).expect("the deflected arrow survives");
    assert!(e.vel.x < 0.0 && e.vel.x > -0.31, "reversed and scaled by 0.1 of the 3.0 flight, got {}", e.vel.x);
    assert!(e.pos.x < 16.5, "the arrow stays on the inner side of the border, got x={}", e.pos.x);
}

/// A fishing hook flying into the border bounces too: `FishingHook.shouldBounceOnWorldBorder`
/// (`FishingHook`) is true, so the same REVERSE ×0.2 applies and `onHitBlock` does not run.
#[test]
fn a_fishing_hook_flying_into_the_border_bounces_back() {
    let (mut srv, mut c) = boot();
    // `tick_bobber` discards a hook with no owner, or one whose owner does not hold a rod
    // (`FishingHook`, `shouldStopFishing`), so the owner holds one.
    srv.give(N, "fishing_rod", 1);
    c.hold(&mut srv, "fishing_rod");
    let owner = srv.eid(N);
    let eid = fishing::debug_spawn(&mut srv.server, LevelId::OVERWORLD, Vec3::new(14.5, 203.0, 0.5), Some(owner));
    if let Some(e) = srv.server.entity_of_mut(eid) {
        // Fast enough that one sweep (14.5 → 17.5) crosses the wall; a 1.0 sweep ends on it exactly.
        e.vel = Vec3::new(3.0, 0.0, 0.0);
    }
    srv.tick_until("the hook is deflected off the border", 10, |s| {
        s.entity_of(eid).is_some_and(|e| e.vel.x < 0.0)
    });
    let e = srv.server.entity_of(eid).expect("the deflected hook survives");
    assert!(e.vel.x < 0.0 && e.vel.x >= -0.3 - 1e-6, "reversed and scaled by 0.1 of the 3.0 flight, got {}", e.vel.x);
    assert!(e.pos.x < 16.5, "the hook stays on the inner side of the border, got x={}", e.pos.x);
}
