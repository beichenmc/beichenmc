//! `HoneyBlock` (`HoneyBlock`) — the soft landing and the sticky slide.
//! - `fallOn`: `entity.causeFallDamage(fallDistance, 0.2F, …)` —
//!   a fifth of the fall damage (`rules::fall::landing_modifiers`).
//! - `entityInside`: an entity sliding down the side of the
//!   14/16-wide column (`isSlidingDown` — falling, below the 15/16
//!   top and hanging over the edge) gets `doSlideMovement`:
//!   the vertical speed throttled to `getNewDeltaY(-0.05) = -0.1274` and
//!   the horizontal scaled by `-0.05 / getOldDeltaY(y)`; `resetFallDistance`
//!    clears the fall.
//! NOT modelled: the `fallOn` `HONEY_BLOCK_SLIDE` sound + byte 54
//! the client particle cues (`showSlideParticles`,
//! bytes 53/54), and `maybeDoSlideAchievement` (an advancement
//! trigger).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "HoneyT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Night: no zombie sunburn mixing into the health checks.
    srv.cmd("time set 18000");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    (srv, c)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // The NBT form (`{}`) skips `finalizeSpawn` (`SummonCommand`, `createEntity(..., false)`):
    // without it a zombie is a baby ~5% of the time and then a chicken jockey ~5% of those
    // (`Zombie.finalizeSpawn`), and a passenger never reports `onGround`, so "lands" never came
    // (~1 run in 100; gate wa1116i hit it).
    srv.summon_plain(kind, x, y, z)
}

/// `(health, max_health)` of a live mob.
fn state(srv: &mut TestServer, eid: i32) -> (f32, f32) {
    let e = srv.server.entity_of_mut(eid).expect("mob");
    match &mut e.data {
        EntData::Mob(m) => (m.living.health, m.living.max_health()),
        _ => panic!("not a mob"),
    }
}

/// Drop `kind` from `height` blocks above the floor (feet `201 + height` →
/// 201) and return the health it lost.
fn drop(srv: &mut TestServer, c: &mut FakeClient, kind: &str, x: f64, z: f64, height: f64) -> f32 {
    let eid = summon(srv, kind, x, 201.0 + height, z);
    c.sync(srv, 2);
    let (_, max) = state(srv, eid);
    srv.tick_until(&format!("{kind} lands"), 200, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    c.sync(srv, 2);
    max - state(srv, eid).0
}

/// Drop one item entity at `pos` (feet) with `vel`.
fn drop_item(srv: &mut TestServer, pos: Vec3, vel: Vec3) -> i32 {
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    beichen_server::gameplay::entities::spawn_item_entity_exact(
        &mut srv.server, level, pos, vel, stack,
    )
    .expect("spawn item")
}

#[test]
fn fall_on_honey_cuts_the_damage_to_a_fifth() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);

    // Stone baseline: `floor(10 - 3)` = 7.
    assert_eq!(drop(&mut srv, &mut c, "zombie", 6.5, 6.5, 10.0), 7.0, "stone: floor(10 - 3)");

    // `HoneyBlock.fallOn` — `causeFallDamage(10, 0.2F, …)`:
    // `floor((10 - 3) * 0.2)` = 1.
    srv.cmd("setblock -7 200 -7 minecraft:honey_block");
    assert_eq!(drop(&mut srv, &mut c, "zombie", -6.5, -6.5, 10.0), 1.0, "honey scales by 0.2");
}

#[test]
fn sliding_down_the_side_throttles_the_fall() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);

    // The honey column on the platform at (2, 201, 0); a dropped item
    // hugging its side at x = 3.09 — its box clips the honey cell (the
    // `checkInsideBlocks` sweep visits it) while `isSlidingDown`
    // counts it as off the column: dx = 0.59 > 0.4375 + width/2 = 0.5625.
    // No horizontal push: the box must still clip the cell when the sweep
    // runs at the end of the move.
    srv.cmd("setblock 2 201 0 minecraft:honey_block");
    srv.tick_n(2);
    let eid = drop_item(
        &mut srv,
        Vec3::new(3.09, 201.6, 0.5),
        Vec3::new(0.0, -0.5, 0.0),
    );
    srv.tick_n(1);

    let e = srv.server.entity_of(eid).expect("item");
    // `doSlideMovement` — `getNewDeltaY(-0.05)` = `(-0.05 - 0.08) *
    // 0.98` whatever the fall speed was (the item's move runs before the
    // sweep, so the write is the tick's last velocity).
    let expect_y = (-0.05 - 0.08) * 0.9800000190734863;
    assert!(
        (e.vel.y - expect_y).abs() < 1e-9,
        "the slide throttles deltaY to {expect_y}, got {}",
        e.vel.y
    );
    assert_eq!(e.fall_distance, 0.0, "doSlideMovement resets the fall");

    // The horizontal branch is pure math over the fall speed —
    // re-derived from the vanilla formula: the faster fall scales x by
    // `-0.05 / getOldDeltaY(y)`.
    let slid = beichen_world::blocks::misc::honey_slide_velocity(Vec3::new(0.2, -0.5, 0.0));
    let old_y = -0.5_f64 / 0.9800000190734863 + 0.08;
    let expect_x = 0.2 * (-0.05 / old_y);
    assert!((slid.x - expect_x).abs() < 1e-12, "horizontal scaled to {expect_x}, got {}", slid.x);
    assert!(slid.x > 0.0 && slid.x.abs() < 0.2, "the slide slows the side drift");
    // A slow slide keeps the horizontal speed untouched.
    let slow = beichen_world::blocks::misc::honey_slide_velocity(Vec3::new(0.2, -0.05, 0.0));
    assert!((slow.x - 0.2).abs() < 1e-12, "a gentle slide keeps the drift");
}
