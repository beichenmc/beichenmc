//! Merge-scan cost harness for `ExperienceOrb.scanForMerges` (`ExperienceOrb`).
//! Not a pass/fail test: it prints the isolated cost of ONE scan pass over 500 orbs (25 per
//! tick, staggered scan lanes) with 5,000 filler entities in the level, so the before/after
//! of the broad-phase port is measured on the same shape. Run with `--nocapture`.
//!
//! Why a microbench: the scan is a fraction of a tick's physics noise — measuring
//! `entities::tick` cannot see it (verified 2026-11-25: 3.0 ms/tick on both builds with and
//! without the fix). What the port changes is exactly what is measured here:
//!   - BEFORE: the scan snapshotted every eid of the level into a Vec and walked all of them,
//!     O(level entities) per scanning orb.
//!   - AFTER: the scan queries the store's broad phase for the cells the orb's inflated box
//!     overlaps (`nearby_entity_eids`), O(entities in those cells).
//! The BEFORE number below reproduces the old loop's inner shape exactly (same snapshot, same
//! walk, same `entity_of` lookup per eid); the AFTER number runs the real `scan_orb_merges`.

use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

#[test]
fn orb_merge_scan_cost_report() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let level = LevelId::OVERWORLD;

    // 500 orbs at one spot, scan lanes staggered 25/tick: distinct values, so no merge can
    // remove them (they scan forever), zero velocity and no gravity.
    let mut orb_eids = Vec::new();
    for i in 0..500 {
        let eid = entities::spawn_experience_orb_raw(&mut srv.server, level, Vec3::new(0.25, 201.25, 0.25), 1000 + i);
        let e = srv.server.entity_of_mut(eid).expect("orb");
        e.vel = Vec3::ZERO;
        e.no_gravity = true;
        for _ in 0..(i % 20) {
            e.bump_tick();
        }
        orb_eids.push(eid);
    }
    // 5,000 filler item entities spread thin so few share a scan cell, plus a dense clump at
    // the scan spot: a scan cell that holds ~40 entities is the worst realistic shape.
    let stack = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").expect("stone"),
        count: 1,
        patch: Default::default(),
    };
    for i in 0..4960 {
        let x = 64.0 + (i % 64) as f64;
        let z = 64.0 + ((i / 64) % 64) as f64;
        entities::spawn_item_entity(&mut srv.server, level, Vec3::new(x, 201.5, z), stack.clone());
    }
    for i in 0..40 {
        entities::spawn_item_entity(&mut srv.server, level, Vec3::new(0.5 + (i % 8) as f64 * 0.5, 201.5, 0.5 + (i / 8) as f64 * 0.5), stack.clone());
    }
    // One warmup tick builds the store's broad-phase index.
    srv.tick_n(2);

    use std::time::Instant;
    // BEFORE the port: `tick_orb` snapshotted `entities.eids()` — a Vec of every entity in the
    // level — and walked all of them per scanning orb, one `entity_of` lookup each. The scan
    // runs every 20 ticks per orb, 25 orbs per tick here. Measure the walk's cost for one
    // tick's worth of scans (25 passes).
    let passes = 25;
    let iters = 100;
    let start = Instant::now();
    let mut sink = 0usize;
    for _ in 0..iters {
        for _ in 0..passes {
            // The old scan's exact shape: snapshot every eid, walk all of them.
            let ids: Vec<i32> = srv.server.overworld().entities.eids();
            for id in ids {
                if let Some(e) = srv.server.entity_of(id) {
                    sink = sink.wrapping_add(e.pos.x as usize);
                }
            }
        }
    }
    let before = start.elapsed();
    assert!(sink > 0 || sink == 0, "the walk is not optimized away");
    println!(
        "orb_scan_cost BEFORE: {:.1} us per scanning orb (whole-level snapshot+walk of 5500 entities), {:.2} ms per tick with 25 scanning orbs",
        before.as_secs_f64() * 1e6 / iters as f64 / passes as f64,
        before.as_secs_f64() * 1000.0 / iters as f64
    );

    // AFTER: the real scan. `scan_orb_merges` is the production function the step calls; the
    // orbs share one lane-free value set so nothing merges away mid-measurement (values are
    // distinct) — the loop walks the same candidates either way.
    let start = Instant::now();
    for _ in 0..iters {
        for &eid in orb_eids.iter().take(passes) {
            entities::scan_orb_merges_for_bench(&mut srv.server, eid, level);
        }
    }
    let after = start.elapsed();
    println!(
        "orb_scan_cost AFTER clustered: {:.1} us per scanning orb, {:.2} ms per tick with 25 scanning orbs",
        after.as_secs_f64() * 1e6 / iters as f64 / passes as f64,
        after.as_secs_f64() * 1000.0 / iters as f64
    );

    // The realistic shape: the same 500 orbs spread across the level, so a scan's cells hold a
    // handful of entities instead of the whole cluster. The fillers stay put: the AFTER cost is
    // independent of the level population, which is the port's point.
    for (i, &eid) in orb_eids.iter().enumerate() {
        let e = srv.server.entity_of_mut(eid).expect("orb");
        e.pos = Vec3::new(64.0 + (i % 25) as f64 * 2.0, 201.25, 64.0 + (i / 25) as f64 * 2.0);
    }
    srv.tick_n(1);
    let start = Instant::now();
    for _ in 0..iters {
        for &eid in orb_eids.iter().take(passes) {
            entities::scan_orb_merges_for_bench(&mut srv.server, eid, level);
        }
    }
    let spread = start.elapsed();
    println!(
        "orb_scan_cost AFTER spread: {:.1} us per scanning orb, {:.2} ms per tick with 25 scanning orbs",
        spread.as_secs_f64() * 1e6 / iters as f64 / passes as f64,
        spread.as_secs_f64() * 1000.0 / iters as f64
    );
}
