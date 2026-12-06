//! Mob fall damage — `Entity.checkFallDamage` (`Entity`) →
//! `LivingEntity.causeFallDamage` (`LivingEntity`) +
//! `calculateFallDamage`: an `h`-block drop onto stone deals
//! `floor(h - safe_fall_distance 3)`. `#fall_damage_immune` (magma cube)
//! takes none, `Goat` subtracts 10 (`Goat`), and hay scales the
//! damage by 0.2 (`HayBlock.fallOn`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "FallT";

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
    // `{}` skips `finalizeSpawn`; fall damage depends on the mob's box and
    // health, which the rolls (baby, size, equipment) can change.
    srv.summon_plain(kind, x, y, z)
}

/// `/summon` with entity NBT (vanilla `/summon <entity> <pos> <nbt>`).
fn summon_nbt(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
    srv.summon_eid(kind, x, y, z, nbt)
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

#[test]
fn fall_damage_by_type_and_block() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);

    // The landing tick's descent counts: an exact 10-block fall is 10.
    assert_eq!(drop(&mut srv, &mut c, "zombie", 6.5, 6.5, 10.0), 7.0, "zombie: floor(10 - 3)");
    assert_eq!(drop(&mut srv, &mut c, "magma_cube", -6.5, 6.5, 10.0), 0.0, "#fall_damage_immune");
    assert_eq!(drop(&mut srv, &mut c, "goat", 6.5, -6.5, 15.0), 2.0, "goat: floor(15 - 3) - 10");

    // Hay: `fallOn` → `causeFallDamage(dist, 0.2)` → floor(7 * 0.2) = 1.
    srv.cmd("setblock -7 200 -7 minecraft:hay_block");
    assert_eq!(drop(&mut srv, &mut c, "zombie", -6.5, -6.5, 10.0), 1.0, "hay scales by 0.2");
}

#[test]
fn size_4_magma_cube_lands_on_the_platform() {
    // `Size:3` NBT pins the cube size roll (`Slime.readAdditionalSaveData`,
    // `Slime` — `setSize(Size + 1, false)`) to the size-4 box
    // the L11 hoisted roll started hitting. It must land on the platform
    // like any other box: the airborne `moveRelative` scale used to feed the
    // raw movement speed instead of `getFlyingSpeed()`
    // (`LivingEntity`, `0.02F`), so the cube accelerated to
    // ~2 blocks/tick mid-fall, left the platform edge and reached the void
    // without ever touching down.
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let eid = summon_nbt(&mut srv, "magma_cube", -6.5, 211.0, 6.5, "{Size:3}");
    c.sync(&mut srv, 2);
    srv.tick_until("size-4 magma cube lands", 200, |s| {
        s.entity_of(eid).is_some_and(|e| e.on_ground)
    });
    let e = srv.server.entity_of(eid).expect("mob");
    let feet = e.feet_pos();
    assert!((feet.y - 201.0).abs() < 1e-6, "feet on the platform top 201, got {}", feet.y);
    assert!(
        feet.x.abs() <= 15.0 && feet.z.abs() <= 15.0,
        "lands ON the platform, got ({}, {})",
        feet.x,
        feet.z
    );
}
