//! `/pregen` pregeneration (crates/server/src/command/pregen_cmds.rs): the command replies, the task's walk over a
//! `source = "generate"` world, the chunks it leaves on disk fully generated, their release from memory, and
//! pause/continue.
//!
//! The command-level tests are cheap. The generation tests drive live worldgen and are heavy in a debug build:
//! run them with `cargo test -p beichen-testkit --release --test pregen_generation -- --ignored --nocapture`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use beichen_server::command::pregen_cmds;
use beichen_testkit::{FakeClient, TestServer};

use mc_data::math::ChunkPos;
use mc_world::chunk::HeightRange;
use mc_world::ChunkStore;

fn profiles_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("profiles")
}

/// The `Procesados: N` count of a `/pregen progress` line.
fn processed(progress: &str) -> Option<u64> {
    progress.split("Procesados: ").nth(1)?.split(' ').next()?.parse().ok()
}

/// The `Actual: x, z` part of a `/pregen progress` line: the last chunk a task requested.
fn current(progress: &str) -> Option<String> {
    progress.split("Actual: ").nth(1).map(str::to_string)
}

/// Tick until `/pregen progress` reports no task, at most `max_ticks` ticks.
fn run_until_finished(srv: &mut TestServer, max_ticks: u32) -> bool {
    for tick in 0..max_ticks {
        srv.tick();
        std::thread::sleep(Duration::from_millis(1));
        if tick % 16 == 0 && srv.cmd("pregen progress").contains("No hay tareas en curso.") {
            return true;
        }
    }
    false
}

/// The chunks of `/pregen radius 48` around the origin: each chunk whose 16×16 footprint meets the square
/// `[-48, 48]²` (chunks -3..=3 on each axis).
fn square_radius_48() -> Vec<ChunkPos> {
    let mut out = Vec::new();
    for cx in -3..=3 {
        for cz in -3..=3 {
            out.push(ChunkPos::new(cx, cz));
        }
    }
    out
}

#[test]
fn pregen_start_without_a_terrain_generator_is_refused() {
    let mut srv = TestServer::new().expect("boot the vanilla (region) profile");
    assert!(
        srv.server.overworld().world.generator.is_none(),
        "precondition: the vanilla profile's overworld has no generator"
    );
    srv.cmd("pregen radius 48");
    let out = srv.cmd("pregen start overworld");
    assert!(out.contains("no tiene generador de terreno"), "unexpected reply: {out}");
    assert!(srv.cmd("pregen progress").contains("No hay tareas en curso."));
}

#[test]
fn pregen_second_start_is_refused_and_cancel_forgets_the_task() {
    let mut srv = TestServer::with_profile_empty_world("test-generate", profiles_dir()).expect("boot test-generate");

    assert_eq!(srv.cmd("pregen world overworld"), "Mundo cambiado a minecraft:overworld.");
    assert_eq!(srv.cmd("pregen radius 48"), "Radio cambiado a 48.");
    assert_eq!(srv.cmd("pregen shape square"), "Forma cambiada a square.");

    let started = srv.cmd("pregen start");
    assert!(started.contains("Tarea iniciada en minecraft:overworld"), "unexpected reply: {started}");
    assert!(started.contains("Iniciando pregeneración."), "unexpected reply: {started}");

    let again = srv.cmd("pregen start overworld");
    assert_eq!(again, "Ya existe una tarea para minecraft:overworld!");

    let progress = srv.cmd("pregen progress");
    assert!(progress.contains("Tarea en curso para minecraft:overworld. Procesados: 0 chunks (0.00%)"), "{progress}");

    assert_eq!(srv.cmd("pregen cancel"), "Tarea cancelada para minecraft:overworld.");
    assert_eq!(srv.cmd("pregen progress"), "No hay tareas en curso.");
    assert_eq!(srv.cmd("pregen cancel"), "No hay tareas para cancelar.");
}

#[test]
#[ignore = "worldgen-heavy: run with --release --ignored"]
fn pregen_generation_stores_every_chunk_of_the_square_and_releases_it() {
    let mut srv = TestServer::with_profile_empty_world("test-generate", profiles_dir()).expect("boot test-generate");
    let world_dir = srv.server.overworld().world.dir.clone();

    srv.cmd("pregen radius 48");
    assert!(srv.cmd("pregen start overworld").contains("Tarea iniciada"));
    assert!(run_until_finished(&mut srv, 500_000), "the pregeneration task never finished");

    // Flush the queued region writes: `save_dirty` returns once every writer has flushed.
    let level = srv.server.overworld_mut();
    level.world.save_dirty(&level.world_ticks);
    let mut store = ChunkStore::open(&world_dir, HeightRange::OVERWORLD).expect("open the overworld regions");
    for pos in square_radius_48() {
        let chunk = store
            .load(pos)
            .expect("read the region file")
            .unwrap_or_else(|| panic!("chunk {pos:?} of the square is not on disk"));
        assert_eq!(chunk.status, "minecraft:full", "chunk {pos:?} is not fully generated on disk");
    }

    // Released: the unload sweep evicts every square chunk once its unviewed count passes 200 ticks.
    srv.tick_n(300);
    for pos in square_radius_48() {
        assert!(
            !srv.server.overworld().world.chunks.contains_key(&pos),
            "chunk {pos:?} of the square stayed resident after the task released it"
        );
    }

    let progress = srv.cmd("pregen progress");
    assert_eq!(progress, "No hay tareas en curso.");
}

#[test]
#[ignore = "worldgen-heavy: run with --release --ignored"]
fn pregen_pause_stops_requests_and_continue_resumes_them() {
    let mut srv = TestServer::with_profile_empty_world("test-generate", profiles_dir()).expect("boot test-generate");

    srv.cmd("pregen radius 48");
    assert!(srv.cmd("pregen start overworld").contains("Tarea iniciada"));
    srv.tick_n(40);

    assert_eq!(srv.cmd("pregen pause"), "Tarea pausada para minecraft:overworld.");
    // Requests in flight may still land while paused, but no new request is issued: `Current` stops moving.
    srv.tick_n(20);
    let paused_at = current(&srv.cmd("pregen progress")).expect("a running task reports Current");
    srv.tick_n(200);
    let later = srv.cmd("pregen progress");
    assert_eq!(current(&later).as_deref(), Some(paused_at.as_str()), "a paused task issued a request: {later}");
    assert!(processed(&later).is_some(), "progress reports Procesados: {later}");

    let resumed = srv.cmd("pregen continue");
    assert!(resumed.contains("Continuando tarea para minecraft:overworld"), "unexpected reply: {resumed}");
    assert!(resumed.contains("Continuando pregeneración."), "unexpected reply: {resumed}");
    assert!(run_until_finished(&mut srv, 500_000), "the resumed task never finished");
    // The walk covers the square and nothing else; `pregen_generation_stores_every_chunk_of_the_square_and_releases_it`
    // checks the chunks that were written.
}

/// The interval progress line reaches the player who ran `/pregen start`
/// (Chunky `GenerationTask.owner` → `progress.sendUpdate(player)`,
/// `GenerationTask`) at `beichen.pregen.progress-interval-seconds`
/// (Chunky `update-interval`, default 1 s), in the same Spanish wording
/// `/pregen progress` prints.
#[test]
fn pregen_progress_line_reaches_the_starting_player_each_interval() {
    let mut srv = TestServer::with_profile_empty_world("test-generate", profiles_dir()).expect("boot test-generate");
    let mut alex = FakeClient::connect(&mut srv, "Alex");
    srv.cmd("op Alex");
    alex.chat.clear();

    alex.command(&mut srv, "pregen radius 400");
    alex.command(&mut srv, "pregen start");
    assert!(
        alex.chat.iter().any(|(_, m)| m.contains("Tarea iniciada")),
        "the start reply reached the player: {:?}",
        alex.chat
    );

    // A large walk that cannot finish inside the test: the interval report
    // must fire while the task is still running. `rewind_report` ages the
    // report clock so the next tick crosses `progress-interval-seconds`
    // without a wall-clock wait.
    for _report in 1..=2 {
        alex.chat.retain(|(_, m)| !m.contains("Tarea en curso"));
        srv.server.services.pregen.tasks_mut()[0].rewind_report(Duration::from_secs(60));
        // Wait for the line, not one fixed sync: the tick queues the
        // SystemChat on the conn's async ferry, which under load lands a
        // pump or two later — a single `sync(1)` can read an empty socket
        // before the write crosses.
        alex.until(
            &mut srv,
            "the interval report",
            400,
            |c| c.chat.iter().any(|(_, m)| m.contains("Tarea en curso para minecraft:overworld")),
        );
    }

    // A console-started task has no owner: no player sees the interval line.
    srv.cmd("pregen cancel");
    alex.chat.clear();
    srv.cmd("pregen radius 400");
    srv.cmd("pregen start overworld");
    srv.server.services.pregen.tasks_mut()[0].rewind_report(Duration::from_secs(60));
    alex.sync(&mut srv, 3);
    assert!(
        !alex.chat.iter().any(|(_, m)| m.contains("Tarea en curso")),
        "a console-started task reported to a player: {:?}",
        alex.chat
    );
}

/// Stress: `BEICHEN_PREGEN_STRESS_RUNS` fresh `/pregen` walks of `BEICHEN_PREGEN_STRESS_RADIUS` blocks (default 256)
/// over four generator threads, the live server's `gen_threads` with the guard-band dispatch. A walk that completes
/// no chunk for 30 s fails with the stall dump ([`pregen_cmds::stall_reports`]). Run with
/// `cargo test -p beichen-testkit --release --test worldgen -- pregen_walks_finish_under_four_threads --ignored --nocapture`.
#[test]
#[ignore = "stress: BEICHEN_PREGEN_STRESS_RUNS walks, release --ignored"]
fn pregen_walks_finish_under_four_threads() {
    let runs: u32 = std::env::var("BEICHEN_PREGEN_STRESS_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let radius: i32 = std::env::var("BEICHEN_PREGEN_STRESS_RADIUS").ok().and_then(|v| v.parse().ok()).unwrap_or(256);
    const STALL: Duration = Duration::from_secs(30);
    for run in 1..=runs {
        let mut srv = TestServer::with_profile_empty_world("test-generate-4t", profiles_dir())
            .expect("boot test-generate-4t");
        srv.cmd(&format!("pregen radius {radius}"));
        assert!(srv.cmd("pregen start overworld").contains("Tarea iniciada"), "run {run}: start refused");
        let mut best = 0;
        let mut progressed = std::time::Instant::now();
        let mut finished = false;
        for tick in 0..u32::MAX {
            srv.tick();
            std::thread::sleep(Duration::from_millis(1));
            if tick % 16 != 0 {
                continue;
            }
            let progress = srv.cmd("pregen progress");
            if progress.contains("No hay tareas en curso.") {
                finished = true;
                break;
            }
            let done = processed(&progress).unwrap_or(0);
            if done > best {
                best = done;
                progressed = std::time::Instant::now();
            } else if progressed.elapsed() >= STALL {
                panic!(
                    "run {run}: no chunk completed for {STALL:?} at {done} processed; {}\n{}",
                    progress,
                    pregen_cmds::stall_reports(&srv.server).join("\n"),
                );
            }
        }
        assert!(finished, "run {run} did not finish");
    }
}
