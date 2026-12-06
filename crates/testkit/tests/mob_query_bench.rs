//! `--release` tick-cost bench for the per-mob item/orb passes
//! (plan: perf slice after `wt/perf4`).
//!
//! ## What it measures
//!
//! A flat world with N mobs and M items/orbs, ticked in-process through the
//! real `Server`, reporting **thread CPU time per tick** — not wall clock, so
//! a scheduler wait (or another worker's build landing on the same core) does
//! not move the number. Run it through `tools/cpuset.sh run bench` so the
//! process sits on cpus 10-15 (the bench set) and compare ABBA pairs against
//! the same binary built from the other tree.
//!
//! ## Why these numbers are the ones to watch
//!
//! `Mob.aiStep`'s loot pass (`mob_pickup_pass`, `Mob`) runs for
//! every mob every tick, and `Tick`'s orb pass (`tick_orb`,
//! `ExperienceOrb`) runs for every orb. Both used to walk the level's
//! whole ordered `EntityStore`; the mob half is now gated by type first, and
//! this bench is the reading that says whether the surviving full scans are
//! still worth an index.
//!
//! Ignored by default (`#[ignore]`) so `cargo test` never runs it; the bench
//! driver passes `--ignored --nocapture`.

use std::time::Duration;

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

/// Thread CPU time, not wall clock: the tick loop is single-threaded, so this
/// is the only number that separates "the pass got cheaper" from "the box got
/// quieter".
fn thread_cpu() -> Duration {
    #[cfg(unix)]
    {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `CLOCK_THREAD_CPUTIME_ID` writes one timespec to a valid pointer
        // and needs no other setup.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
        assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID) failed");
        Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
    }
    #[cfg(not(unix))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }
}

/// `(mobs, items, orbs)` in a square whose side the caller picks.
struct Scene {
    srv: TestServer,
}

fn boot(mobs: usize, items: usize, orbs: usize, side: i32) -> Scene {
    // A connected player is what makes the scene tick at all: the activation
    // pass only advances entities inside a player's simulation distance
    // (`activate_entities`), so without a client the whole entity phase is
    // skipped and every pass reads zero. The player stands at the origin, in
    // the middle of the scatter.
    // An IO-empty world: no generation, so the bench measures the entity
    // passes and not terrain. `vanilla` keeps the profile knobs at their
    // base values, which is the reference the paper profile is compared with
    // elsewhere.
    let mut srv = TestServer::with_profile_empty_world("vanilla", concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles"))
        .expect("boot");
    let mut player = FakeClient::connect(&mut srv, "Bench");
    srv.tp("Bench", 0.5, 201.0, 0.5);
    player.sync(&mut srv, 8);
    // `MOB_GRIEFING` on: the pickup pass returns early when it is off, and
    // this bench wants the real work.
    srv.server.core.gamerules.insert(
        beichen_server::world::gamerules::rules::MOB_GRIEFING.to_string(),
        1,
    );
    let half = side / 2;
    let mut n = 0usize;
    let spread = |i: usize| -> (f64, f64) {
        // A deterministic scatter that fills the square: the index has to
        // bucket across many cells, not one.
        let x = ((i * 37) % side as usize) as f64 - half as f64 + 0.5;
        let z = ((i * 91) % side as usize) as f64 - half as f64 + 0.5;
        (x, z)
    };
    for i in 0..mobs {
        let (x, z) = spread(i);
        // Piglin is a loot picker (`LOOT_PICKERS`), so the pass does real work
        // instead of returning at the type gate; every 4th is a cow so the
        // gate's fast path is measured too.
        let name = if i % 4 == 0 { "minecraft:cow" } else { "minecraft:piglin" };
        let spawned = beichen_server::gameplay::mobs::summon_mob(
            &mut srv.server,
            LevelId::OVERWORLD,
            name,
            Vec3::new(x, 201.0, z),
        );
        let eid = spawned.unwrap_or_else(|| panic!("summon {name} at ({x}, 201, {z}) failed"));
        // `Mob.setCanPickUpLoot(true)`: piglins only pick up loot when the
        // flag is set (`PiglinAi.canPickUpLoot`), and a plain summon leaves it
        // at the constructor default. Without this the pass returns at its
        // cheapest gate and the bench measures nothing.
        if name != "minecraft:cow" {
            if let Some(e) = srv.server.entity_of_mut(eid) {
                if let beichen_server::entity::store::EntData::Mob(m) = &mut e.data {
                    m.can_pick_up_loot = true;
                }
            }
        }
        n += 1;
    }
    let _ = n;
    for i in 0..items {
        let (x, z) = spread(i * 3 + 1);
        beichen_server::gameplay::entities::spawn_item_entity(
            &mut srv.server,
            LevelId::OVERWORLD,
            Vec3::new(x, 201.0, z),
            mc_protocol::item::ItemStack {
                item: mc_data::item::Item::from_name("minecraft:stone").expect("stone"),
                count: 1,
                patch: Default::default(),
            },
        );
    }
    for i in 0..orbs {
        let (x, z) = spread(i * 7 + 2);
        beichen_server::gameplay::entities::spawn_experience_orb(
            &mut srv.server,
            LevelId::OVERWORLD,
            Vec3::new(x, 201.0, z),
            1,
        );
    }
    Scene { srv }
}

fn bench(label: &str, mobs: usize, items: usize, orbs: usize, side: i32, ticks: u32) {
    let mut scene = boot(mobs, items, orbs, side);
    // Warm up: let chunk/entity bookkeeping settle so the first ticks (which
    // register entities) do not land in the measurement.
    scene.srv.tick_n(40);
    let before = thread_cpu();
    scene.srv.tick_n(ticks);
    let after = thread_cpu();
    let per_tick = (after - before).as_secs_f64() / f64::from(ticks);
    println!(
        "bench {label}: mobs={mobs} items={items} orbs={orbs} side={side} ticks={ticks} \
         cpu_per_tick_us={:.2} tps_equiv={:.1}",
        per_tick * 1e6,
        1.0 / per_tick
    );
}

#[test]
#[ignore = "bench: run with --release --ignored --nocapture via tools/cpuset.sh run bench"]
fn mob_query_bench() {
    // The plan's scene, then two scales so a linear pass shows up as a line.
    bench("200mob-200item", 200, 200, 0, 96, 400);
    bench("200mob-200orb", 200, 0, 200, 96, 400);
    bench("200mob-400mixed", 200, 200, 200, 96, 400);
    bench("400mob-800mixed", 400, 400, 400, 160, 300);
    bench("50mob-50mixed", 50, 50, 50, 48, 600);
}
