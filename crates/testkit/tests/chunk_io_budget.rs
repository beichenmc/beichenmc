//! The chunk-IO wall-clock budget must spread work over ticks without
//! starving a joining player.
//!
//! `Server::chunk_io_tick` spends a fixed share of the tick per level
//! (`CHUNK_INSTALL_SHARE_MS` on region-read installs and generated chunks,
//! `CHUNK_PROMOTE_SHARE_MS` on the post-processing walk and the ticking
//! half): the port's `haveTime` (`MinecraftServer`), spent the
//! way vanilla spends it through the `haveTime`-gated main-thread executor
//! (`ServerChunkCache`). Whatever does not fit stays queued
//! (`io_backlog`, `post_process_pending`, `promoted_pending`, `gen_backlog`).
//!
//! Coverage:
//! * a large batch of ready region reads drains through the budget, in order,
//!   without the backlog growing without bound (deferred, never lost);
//! * the spawn area still completes — the join path (`SpawnPrepare` →
//!   `queue_spawn_area` → `spawn_area_ready`) must not be starved, so a view
//!   request is pinned to a bounded tick count;
//! * promotions keep progressing while the install queue is saturated (the
//!   two halves have their own share, so neither can starve the other).

use beichen_testkit::TestServer;
use beichen_world::chunkio::IoResp;
use mc_data::math::{BlockPos, ChunkPos};

const VIEW: i32 = 2;

fn chunk_of(pos: BlockPos) -> ChunkPos {
    ChunkPos::new(pos.x >> 4, pos.z >> 4)
}

fn view_positions(center: ChunkPos, view: i32) -> Vec<ChunkPos> {
    let mut out = Vec::new();
    for dx in -view..=view {
        for dz in -view..=view {
            out.push(ChunkPos::new(center.x + dx, center.z + dz));
        }
    }
    out
}

/// A big batch of ready region reads is deferred by the budget and then
/// drained: nothing is dropped, no tick drains more than the install cap, and
/// the batch empties.
///
/// The budget itself is driven directly (`World::begin_io_tick` +
/// `next_io_resp` with the server's own share): driving it through
/// `Server::chunk_io_tick` would exercise the `SpawnPrepare` bypass instead,
/// which the harness's own client connection keeps armed
/// (`pending_spawns` non-empty ⇒ no count cap). The server path's
/// join guarantee is [`spawn_view_completes_within_a_bounded_tick_count`].
#[test]
fn a_large_batch_of_ready_reads_is_deferred_then_drained() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    let spawn = srv.server.spawn_block();
    let center = chunk_of(spawn);
    // 13×13 = 169 ready reads, far past one tick's install share.
    let batch = view_positions(center, 6);
    {
        let world = &mut srv.server.overworld_mut().world;
        for pos in &batch {
            world.defer_io_resp(IoResp::Loaded { sky_top: None, pos: *pos, chunk: None, error: None });
        }
        assert_eq!(world.io_backlog_len(), batch.len(), "every injected response is queued");
    }

    // The server's install share and per-tick cap, as `chunk_io_tick` uses
    // them (2 ms / 16 installs; see `Server::CHUNK_INSTALL_SHARE_MS`).
    let share_ms = 2.0;
    let cap = 16;
    let mut drained_at = None;
    let mut max_slice = 0usize;
    for tick in 1..=200u32 {
        let world = &mut srv.server.overworld_mut().world;
        let before = world.io_backlog_len();
        let mut budget = beichen_world::state::IoBudget::new(
            share_ms,
            cap,
            std::time::Duration::from_micros(150),
        );
        let mut taken = 0usize;
        while let Some(resp) = world.next_io_resp(&mut budget) {
            let ready = world.on_io_resp(resp);
            for _rc in ready {
                // `handle_ready_chunk` needs the Server; the queue behaviour
                // under test is the drain, and the residency event is already
                // applied by `on_io_resp`.
            }
            taken += 1;
        }
        assert!(
            taken <= cap,
            "tick {tick} installed {taken} chunks, past the per-tick cap of {cap}"
        );
        assert!(
            taken < batch.len(),
            "tick {tick} drained all {} injected chunks in one tick: the share never engaged",
            batch.len()
        );
        max_slice = max_slice.max(taken);
        let after = world.io_backlog_len();
        if after == 0 {
            drained_at = Some(tick);
            break;
        }
        assert!(
            after < before || taken == 0,
            "tick {tick} grew the backlog ({before} → {after}) with nothing answering"
        );
    }
    let drained_at = drained_at.expect("the injected batch never drained");
    assert!(max_slice > 0, "the budget installed nothing on any tick");
    assert!(
        max_slice <= cap,
        "one tick installed {max_slice} chunks, past the per-tick cap"
    );
    // The share spends more than one install per tick: a serialised budget
    // would need `batch.len()` ticks.
    assert!(
        drained_at < batch.len() as u32,
        "draining {} chunks took {drained_at} ticks (one per tick or slower)",
        batch.len()
    );
}

/// The spawn view completes: the join path waits on `is_ticking` for every
/// chunk of the area, and the budget must not stretch that into a hang.
#[test]
fn spawn_view_completes_within_a_bounded_tick_count() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = VIEW;
    srv.server.core.config.simulation_distance = VIEW;
    srv.setup_platform();

    let spawn = srv.server.spawn_block();
    let center = chunk_of(spawn);
    let view = srv.server.core.config.view_distance.min(32);
    let wanted = view_positions(center, view);
    let mut hold = Vec::new();
    for pos in &wanted {
        hold.push(*pos);
        srv.server.overworld_mut().world.request_load(*pos);
    }
    srv.server.overworld_mut().world.set_spawn_hold(hold);

    // Bound: well past what the budget needs (the view is 25 chunks and the
    // install share fits several per tick), short enough to fail on a hang.
    let bound = 600u32;
    let mut ticks = 0u32;
    loop {
        let all = wanted.iter().all(|p| srv.server.overworld().world.is_ticking(*p));
        if all || ticks >= bound {
            break;
        }
        srv.tick();
        // Pace like `TestServer::tick_until`: a tick loop that never yields
        // gives the region/generation workers no wall time, and then the tick
        // count measures the scheduler rather than the budget.
        std::thread::sleep(std::time::Duration::from_millis(1));
        ticks += 1;
    }
    srv.server.overworld_mut().world.clear_spawn_hold();

    let missing: Vec<ChunkPos> = wanted
        .iter()
        .copied()
        .filter(|p| !srv.server.overworld().world.is_ticking(*p))
        .collect();
    assert!(
        missing.is_empty(),
        "the spawn view never became ticking: {} of {} chunks missing after {ticks} ticks \
         (first: {:?})",
        missing.len(),
        wanted.len(),
        missing.first(),
    );
    assert!(
        ticks <= bound,
        "the spawn view took {ticks} ticks (bound {bound})"
    );
}

/// Promotions keep progressing while the install queue is saturated: the two
/// halves have their own share, so a full install queue cannot starve the
/// ticking half (a chunk that installs but never promotes never sends, and
/// the join waits on exactly that).
#[test]
fn promotion_progresses_while_the_install_queue_is_saturated() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    let spawn = srv.server.spawn_block();
    let center = chunk_of(spawn);

    // Saturate the install queue with positions that are already resident
    // (an empty read for a resident chunk is an install attempt that changes
    // nothing but still spends the share), so the install half is busy for
    // many ticks.
    for pos in view_positions(center, 6) {
        srv.server
            .overworld_mut()
            .world
            .defer_io_resp(IoResp::Loaded { sky_top: None, pos, chunk: None, error: None });
    }
    let queued = srv.server.overworld().world.io_backlog_len();
    assert!(queued > 16, "the queue must be past one tick's cap ({queued})");

    // A view request has to promote: the ring is already resident, so the
    // very first tick that reaches the promotion half must mark it promotable.
    let target = ChunkPos::new(center.x + 1, center.z);
    srv.server.overworld_mut().world.request_load(target);

    let mut progressed = false;
    for _ in 0..40 {
        srv.tick();
        if srv.server.overworld().world.is_ticking(target) {
            progressed = true;
            break;
        }
    }
    assert!(
        progressed,
        "the promoted chunk never became ticking while the install queue held {queued} entries"
    );
    assert!(
        srv.server.overworld().world.io_backlog_len() > 0,
        "the install queue drained in the same window, so this case did not exercise saturation"
    );
}
