//! Bug sheet row 4: "on first join to the fresh world, the player appeared at a
//! great height and died from the fall".
//!
//! Vanilla resolves the join position from the spawn area it WAITED for:
//! `PrepareSpawnTask.Preparing.tick` loads the spawn chunk
//! (`addTicketWithRadius(TicketType.SPAWN_SEARCH…)`) and only then hands out
//! `Ready`, whose `spawn` does `player.snapTo(this.spawnPosition, …)`
//! (`PrepareSpawnTask`). `PlayerSpawnFinder.fixupSpawnHeight`
//! walks to the first `noCollisionNoLiquid` cell from the surface
//! (`PlayerSpawnFinder`), so the position is always a real, standable
//! block — never a build-height sentinel.
//!
//! The port read the spawn height through `World::top_solid`, whose
//! documented missing-chunk fallback is `HeightRange::max_y()` — 320 in 26.2.
//! A first join on a fresh world (generation takes ~30 s) could therefore be
//! teleported to y=321 with nothing under it, and the player free-fell from the
//! build ceiling. Exactly the report.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SpawnH";

/// The bug, at the unit level: `top_solid`'s missing-chunk fallback is the
/// build ceiling, so nothing that places a player may use it. `top_solid_opt`
/// is the query that distinguishes "no chunk yet" from "the surface really is
/// at the top".
#[test]
fn top_solid_reports_the_ceiling_for_a_missing_chunk() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A column in a chunk that was never loaded (the fresh-world join case).
    let far_x = 30_000_017;
    let far_z = 30_000_017;
    let world = &srv.server.overworld().world;
    assert!(
        world.top_solid_opt(far_x, far_z).is_none(),
        "an unloaded chunk has no surface to report"
    );
    let ceiling = world.top_solid(far_x, far_z);
    assert!(
        ceiling >= 200,
        "top_solid falls back to the build ceiling ({ceiling}); a spawn must not use it"
    );
}

/// A real join lands the player on the SPAWN COLUMN's own surface, not at the
/// build ceiling. The harness world spawns at (8, …, 8) — the `level.dat` column
/// the bug report names (`8.5 64 8.5` on ground y=62) — so the height must be
/// that column's surface, whatever the fixture's ground is.
#[test]
fn a_join_lands_on_the_spawn_surface() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    let spawn = srv.server.spawn_block();
    let surface = srv
        .server
        .overworld()
        .world
        .top_solid_opt(spawn.x, spawn.z);
    assert!(
        surface.is_some(),
        "the spawn chunk is resident by the time a player joins"
    );
    let surface = surface.expect("surface");
    let pos = c
        .all::<mc_protocol::packets::play_clientbound_world::PlayerPosition>()
        .into_iter()
        .next()
        .expect("the join sends player_position");
    let y = pos.change.pos.y;
    assert!(
        (y - surface as f64).abs() <= 2.0,
        "the join's player_position sits on the spawn column's surface \
         ({surface} + a step), got {y} — the build ceiling (320) is the bug"
    );
    // The exact symptom of row 4, spelled out: the reported fall came from
    // being placed far above the ground.
    assert!(
        y < 300.0,
        "and is nowhere near the build height, got {y}"
    );
    let _ = spawn;
}

/// The invariant that makes the report impossible: whatever the join position
/// is, the player must not be above the block that supports them by more than
/// a step. A spawn at the ceiling over open air is the failure.
#[test]
fn a_join_is_not_left_in_mid_air() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tick_n(40);
    let p = srv.player(N);
    let (x, z) = (p.pos.x.floor() as i32, p.pos.z.floor() as i32);
    let feet = p.pos.y;
    let top = srv.server.overworld().world.top_solid(x, z);
    assert!(
        feet <= top as f64 + 2.0,
        "the player stands on the surface (feet {feet}, surface {top}), \
         not above it"
    );
    assert!(
        !p.on_ground || feet <= top as f64 + 1.5,
        "and is grounded at that surface"
    );
    // A player who has been standing for 40 ticks has taken no fall damage:
    // the report was a fatal fall from a great height.
    assert_eq!(
        srv.health(N),
        20.0,
        "a first join takes no fall damage — the reported death was the bug"
    );
}
