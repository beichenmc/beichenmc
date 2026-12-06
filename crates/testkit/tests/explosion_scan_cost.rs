//! `ServerExplosion.hurtEntities` (`ServerExplosion`) walks only the entities in the blast box
//! `center ± (2r + 1)` and skips any with `dist > 1` before it asks `getSeenPercent` for them. The port's
//! blast must not raycast the rest of the level.
//!
//! `guard_` pins the victim set (near entities hit, far ones untouched) and runs in every build. `probe_`
//! is the cost measurement: `cargo test --release -p beichen-testkit --test combat -- --ignored --nocapture
//! probe_` prints the per-blast time with 20 entities near the blast, with and without 5,000 far ones.

use std::time::Instant;

use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::Vec3;
use mc_rules::explosion::BlockInteraction;

fn centre() -> Vec3 {
    Vec3::new(0.5, 201.0, 0.5)
}

/// `NoAI` + `Invulnerable`: the mob stays where it is and survives every blast, so its velocity is the only
/// thing a blast changes.
const MOB_NBT: &str = "{NoAI:1b,Invulnerable:1b}";

fn vel_x(srv: &TestServer, eid: i32) -> f64 {
    srv.server.entity_of(eid).expect("mob is alive").vel.x
}

/// Summon the store entity straight into the level: `/summon` re-reads the whole store per call, which makes
/// 5,000 summons quadratic.
fn summon_fast(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    beichen_server::gameplay::mobs::summon_mob(&mut srv.server, LevelId::OVERWORLD, "minecraft:zombie", Vec3::new(x, 201.0, z))
        .expect("zombie spawns")
}

#[test]
fn guard_blast_hits_entities_in_reach_and_ignores_the_rest() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Reach of a radius-4 blast is `2 * 4 = 8` from the centre (`dist > 1` is out, `ServerExplosion`).
    let near = srv.summon("minecraft:zombie", 5.5, 201.0, 0.5, MOB_NBT);
    let edge_out = srv.summon("minecraft:zombie", -8.5, 201.0, 0.5, MOB_NBT);
    let far = srv.summon("minecraft:zombie", 40.5, 201.0, 0.5, MOB_NBT);
    let (near_before, out_before, far_before) = (vel_x(&srv, near), vel_x(&srv, edge_out), vel_x(&srv, far));
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    assert!(vel_x(&srv, near) > near_before, "the zombie 5 blocks out is inside the blast and is pushed");
    assert_eq!(vel_x(&srv, edge_out), out_before, "a zombie 9 blocks from the centre is past reach 8");
    assert_eq!(vel_x(&srv, far), far_before, "a zombie 40 blocks out is never reached");
}

/// Cost probe (ignored by default; see the module docs). Prints the mean time of one TNT-sized blast with 20
/// entities near it, before and after 5,000 far entities join the level.
#[test]
#[ignore = "perf probe: run in release with --ignored --nocapture"]
fn probe_blast_cost_with_5000_far_entities() {
    const ITER: u32 = 200;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    for i in 0..20 {
        let a = f64::from(i) * 0.3;
        summon_fast(&mut srv, 2.5 + a, 0.5 + f64::from(i % 5) * 0.5);
    }
    let time_blasts = |srv: &mut TestServer| {
        let start = Instant::now();
        for _ in 0..ITER {
            entities::explode_at(
                &mut srv.server,
                LevelId::OVERWORLD,
                centre(),
                4.0,
                "minecraft:explosion",
                BlockInteraction::Keep,
            );
        }
        start.elapsed().as_secs_f64() * 1e6 / f64::from(ITER)
    };
    let near_only = time_blasts(&mut srv);
    for i in 0..5000 {
        let x = 40.0 + f64::from(i % 100) * 12.0;
        let z = 40.0 + f64::from(i / 100) * 12.0;
        summon_fast(&mut srv, x, z);
    }
    let with_far = time_blasts(&mut srv);
    println!(
        "explosion_scan_cost: 20 near entities: {near_only:.1} us/blast; + 5000 far entities: {with_far:.1} us/blast"
    );
}
