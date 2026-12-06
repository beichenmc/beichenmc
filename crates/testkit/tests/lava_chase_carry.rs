//! KNOWN GAP (ignored): a zombie chasing a villager through a lava pool.
//!
//! The 26.3 oracle (`tools/lockstep/known_gaps/zombie_in_lava.json`, Motion field) keeps a steady stored horizontal velocity
//! of 0.0023 per tick once the chase is underway, and it moves 0.0046 per tick (the fresh `moveRelative(0.02, input)` with
//! input 0.23). It does not carry the previous tick's horizontal velocity: each tick it moves by the fresh acceleration.
//! This port carries the velocity and settles at 0.0046 stored, moving about twice as fast as the oracle. The vertical
//! motion (-0.02 per tick in lava, `LivingEntity.travelInLava`) already matches. The vanilla code that drops the carry has
//! not been found; see `travelInLava` in `crates/physics/src/kinematics.rs` for the port.
//!
//! Run with `cargo test -p beichen-testkit --test lava_chase_carry -- --ignored` to see the gap.

use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

/// The zombie's (feet x, stored horizontal x velocity) in the overworld.
fn zombie_state(srv: &TestServer, eid: i32) -> (f64, f64) {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid && !e.removed)
        .expect("zombie");
    assert!(matches!(e.data, EntData::Mob(_)), "a mob");
    (e.pos.x, e.vel.x)
}

#[test]
#[ignore = "known gap: horizontal carry in lava differs from the 26.3 oracle (zombie_in_lava lockstep)"]
fn a_zombie_chasing_through_lava_carries_the_oracle_velocity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("fill -6 201 -1 -2 201 1 minecraft:lava");
    srv.cmd("summon minecraft:villager 3.5 201.0 0.5 {NoAI:1b}");
    let eid = srv.summon_eid(
        "minecraft:zombie",
        -4.5,
        201.0,
        0.5,
        r#"{Health:200.0f,attributes:[{id:"minecraft:max_health",base:200.0}]}"#,
    );
    // The chase starts when the zombie reaches the floor and finds its path (the oracle's start is a random tick).
    let (x0, _) = zombie_state(&srv, eid);
    let mut moved = false;
    for _ in 0..300 {
        srv.tick();
        if (zombie_state(&srv, eid).0 - x0).abs() > 0.05 {
            moved = true;
            break;
        }
    }
    assert!(moved, "the zombie never started its chase through the lava");
    // Steady state a few ticks in: the oracle stores 0.0023 horizontal velocity.
    srv.tick_n(10);
    let (_, vx) = zombie_state(&srv, eid);
    assert!(
        (vx - 0.0023).abs() < 1.0e-4,
        "the stored horizontal velocity in lava is the oracle's 0.0023 per tick, got {vx}"
    );
}
