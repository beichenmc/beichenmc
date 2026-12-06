//! `LlamaSpit` (`LlamaSpit`): the 0.06-gravity projectile, its 1.0
//! `spit` damage on a living-entity hit, and the discard on block/water
//! contact.
//!
//! Vanilla anchors:
//! - `LlamaSpit` ctor + `getDefaultGravity`, `tick`.
//! - `onHitEntity` — `damageSources().spit(this, owner)`, 1.0.
//! - `onHitBlock` / `isInWater` → `discard`.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "Spit";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// Summon a mob and return its eid.
fn summon(srv: &mut TestServer, what: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`; see `TestServer::summon_plain`.
    srv.summon_plain(what, x, y, z)
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("not a mob"),
    }
}

fn spawn_spit(server: &mut beichen_server::server::Server, owner: i32, from: Vec3, vel: Vec3) -> i32 {
    let level = server.overworld().id;
    beichen_server::gameplay::entities::spawn_entity(
        server,
        level,
        EntData::LlamaSpit { owner: Some(owner), life: 0 },
        from,
        vel,
        0.0,
        0.0,
        Some(owner),
    )
}

/// `LlamaSpit.onHitEntity`: the swept spit strikes the first living
/// entity on its path for 1.0 `spit` damage and discards itself.
#[test]
fn llama_spit_damages_a_mob_for_one() {
    let (mut srv, _c) = boot();
    let cow = summon(&mut srv, "cow", 4.5, 201.0, 0.5);
    srv.tick_n(3);
    let before = mob_health(&srv, cow);
    let owner = srv.eid(N);
    // Aim straight down +X at the cow from two blocks away.
    let spit = spawn_spit(
        &mut srv.server,
        owner,
        Vec3::new(2.5, 201.6, 0.5),
        Vec3::new(0.6, 0.0, 0.0),
    );
    srv.tick_until("spit hit", 40, |s| {
        s.entity_of(cow).map(|e| match &e.data {
            EntData::Mob(m) => m.living.health < 10.0,
            _ => false,
        }) == Some(true)
    });
    let after = mob_health(&srv, cow);
    assert_eq!(before - after, 1.0, "spit deals exactly 1.0");
    assert!(
        srv.server.entity_of(spit).is_none_or(|e| e.removed),
        "the spit discarded on the hit"
    );
    let _ = MobVariant::Cow { variant: None, sound_variant: None };
}

/// `LlamaSpit.onHitBlock` → `discard`.
#[test]
fn llama_spit_discards_against_a_block() {
    let (mut srv, _c) = boot();
    // A wall two blocks east of the spawn point.
    srv.cmd("fill 6 201 0 6 203 6 minecraft:stone");
    srv.tick_n(2);
    let owner = srv.eid(N);
    let spit = spawn_spit(
        &mut srv.server,
        owner,
        Vec3::new(4.5, 202.0, 3.5),
        Vec3::new(0.5, 0.0, 0.0),
    );
    srv.tick_until("spit gone", 60, |s| {
        s.entity_of(spit).is_none_or(|e| e.removed)
    });
    assert!(srv.server.entity_of(spit).is_none_or(|e| e.removed));
}

/// `isInWater` → `discard` (`LlamaSpit`).
#[test]
fn llama_spit_discards_in_water() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 8 201 0 12 203 4 minecraft:water");
    srv.tick_n(3);
    let owner = srv.eid(N);
    let spit = spawn_spit(
        &mut srv.server,
        owner,
        Vec3::new(9.5, 202.0, 2.5),
        Vec3::new(0.0, 0.0, 0.0),
    );
    srv.tick_n(2);
    assert!(
        srv.server.entity_of(spit).is_none_or(|e| e.removed),
        "a spit in water discards"
    );
}

/// The `/summon llama_spit` arm spawns the projectile with the command
/// source's owner, and its gravity is 0.06. The command line is vanilla
/// `SummonCommand` syntax (`summon <entity> [<pos>] [<nbt>]`,
/// `SummonCommand`) — the old non-vanilla `<mx> <my> <mz>` debug
/// motion was removed by the command-tree port (9687569); the initial
/// velocity is irrelevant to the measurement below.
#[test]
fn summon_llama_spit_flies_under_its_own_gravity() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:llama_spit 2.5 205.0 2.5");
    assert!(out.contains("Summoned"), "summon: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:llama_spit")
        .map(|e| e.eid)
        .expect("spit spawned");
    // The command may already have ticked the entity once, so solve for the
    // gravity from one tick's transition instead of assuming a start value:
    // `LlamaSpit.tick` scales by the 0.99 inertia and *then* applies gravity
    // i.e. `v' = 0.99v - g`.
    let (y0, vy0) = {
        let e = srv.server.entity_of(eid).unwrap();
        (e.pos.y, e.vel.y)
    };
    srv.tick_n(1);
    let vy1 = srv.server.entity_of(eid).unwrap().vel.y;
    let g = -(vy1 - vy0 * 0.99);
    assert!(
        (g - 0.06).abs() < 1e-9,
        "`LlamaSpit.getDefaultGravity()` is 0.06, measured {g}"
    );
    srv.tick_n(3);
    let (y1, vy) = {
        let e = srv.server.entity_of(eid).expect("still flying");
        (e.pos.y, e.vel.y)
    };
    assert!(y1 < y0, "the spit falls ({y0} → {y1})");
    // `v_n = -0.06 * (1 - 0.99^n) / 0.01` — after four ticks ≈ -0.236.
    assert!(
        vy < -0.2 && vy > -0.26,
        "four ticks of gravity 0.06 with the 0.99 inertia: vy={vy}"
    );
}
