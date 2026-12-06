//! Chunk-batch pacing to a joining client — the port of `PlayerChunkSender`
//! (`PlayerChunkSender`) under the client's batch acks.
//!
//! Vanilla paces `ClientboundLevelChunkWithLightPacket`s by the client's
//! `ServerboundChunkBatchReceivedPacket`: `batchQuota` accumulates
//! `desiredChunksPerTick` per tick up to `max(1, desiredChunksPerTick)`, at
//! most `MAX_UNACKNOWLEDGED_BATCHES = 10` batches ride unacknowledged, and
//! until the first ack the start rate is `START_CHUNKS_PER_TICK = 9`. The
//! client acks every finished batch (`ClientPacketListener.handleChunkBatchFinished`),
//! so with a client reporting the cap (`MAX_CHUNKS_PER_TICK = 64`) a view of
//! `n` chunks that are already ticking and already framed goes out as
//!
//! ```text
//! tick 1: min(9, n)                       (START_CHUNKS_PER_TICK, one batch in flight)
//! tick 2: min(n - 9, 64)                  (the ack resets batchQuota and lifts the cap to 10)
//! ...
//! ```
//!
//! i.e. `1 + ceil((n - 9) / 64)` ticks plus the ack round trip. The bound
//! below is that formula, with one extra tick of slack for the join tick that
//! may already have written the first batch.
//!
//! Why this test exists: a live view of 49 resident chunks once took 3 904
//! ticks (20.4 s) to deliver. The batch pacing was not the cause — the chunks
//! were resident but not *ticking* (`ChunkMap.getChunkToSend` returns the
//! ticking chunk, `ChunkHolder`), and vanilla only promotes a
//! chunk to ticking once its 3×3 neighbourhood is at generation `FULL`
//! (`ChunkMap.prepareTickingChunk`, `ChunkMap`) — so delivery
//! tracked the worldgen fixture's single generator thread, one chunk at a
//! time. This test pins the other half of the contract: once chunks *are*
//! sendable, they leave at vanilla's acked pace, in vanilla's batch shape.
//!
//! The FakeClient acks the way a vanilla client does (one
//! `ServerboundChunkBatchReceived` per finished batch), but it reports a fixed
//! `80.0` — clamped to `MAX_CHUNKS_PER_TICK` — instead of modelling
//! `ChunkBatchSizeCalculator`'s measured ramp from ~2.5 chunks/tick. That is
//! the fastest rate a client may report, so the bound here is the tightest
//! one a vanilla server produces; a real client only widens it.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Decode;

/// `PlayerChunkSender.START_CHUNKS_PER_TICK` (PlayerChunkSender).
const START_CHUNKS_PER_TICK: usize = 9;
/// `PlayerChunkSender.MAX_CHUNKS_PER_TICK` (PlayerChunkSender).
const MAX_CHUNKS_PER_TICK: usize = 64;

/// Wall-clock bound on the settle wait below: chunk generation and the frame
/// jobs run on their own threads, so a tick budget is not a bound on them.
const SETTLE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn view_positions(center: ChunkPos, view_distance: i32) -> Vec<ChunkPos> {
    let view = beichen_player::chunk_stream::TrackingView { center, view_distance };
    let mut out = Vec::new();
    view.for_each(|p| out.push(p));
    out
}

/// Ticks the sender may take to write `n` sendable view chunks, from vanilla's
/// batch formula: the start batch, the ack round trip, then one batch per tick
/// at the client-reported rate, plus one tick of slack for the join's own
/// marking tick.
fn delivery_bound(chunks: usize) -> u32 {
    let first = START_CHUNKS_PER_TICK.min(chunks);
    let rest = chunks - first;
    1 + 1 + rest.div_ceil(MAX_CHUNKS_PER_TICK) as u32 + 1
}

/// Batches written by the server, in order: the chunks between
/// `ChunkBatchStart` and each `ChunkBatchFinished` (validated against the
/// packet's own size field).
fn batch_sequence(client: &FakeClient) -> Vec<usize> {
    let mut batches: Vec<usize> = Vec::new();
    let mut in_batch = 0usize;
    for (id, body) in client.packets() {
        if id == wp::ChunkBatchStart::ID {
            assert_eq!(in_batch, 0, "a chunk batch started before the previous one finished");
            in_batch = 0;
        } else if id == wp::LevelChunkWithLight::ID {
            in_batch += 1;
        } else if id == wp::ChunkBatchFinished::ID {
            let reported = wp::ChunkBatchFinished::decode(&mut &body[..])
                .expect("chunk batch finished body")
                .batch_size;
            assert_eq!(reported as usize, in_batch, "batch size must match the chunks in the batch");
            batches.push(in_batch);
            in_batch = 0;
        }
    }
    batches
}

#[test]
fn a_joining_client_receives_sendable_view_chunks_at_the_acked_batch_pace() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Random ticks change blocks in the view (crops, grass, snow). Each change drops the chunk's frame, and the sender
    // then waits for a frame job on the IO pool: wall-clock work that is not part of the batch pace measured below.
    srv.cmd("gamerule random_tick_speed 0");

    // The view the joining client will get (`TrackingView` of the player's
    // chunk at the server view distance; the harness pins it to 2, so 7×7).
    let spawn = srv.server.spawn_block();
    let center = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
    let view_distance = srv.server.core.config.view_distance;
    let view = view_positions(center, view_distance);
    let threshold = (srv.server.core.config.compression_threshold >= 0)
        .then_some(srv.server.core.config.compression_threshold as usize);

    // Settle the view before the client joins, so the tick bound measures the
    // sender's pacing and not chunk loading: every view chunk resident,
    // promoted to ticking (vanilla's `prepareTickingChunk`) and with its
    // frame built (the IO pool's zlib pass).
    for pos in &view {
        srv.server.overworld_mut().world.request_load(*pos);
    }
    // Hold the view resident while it settles, as `TestServer::ensure_chunks` does: an
    // unviewed chunk unloads after 200 ticks (`World::tick`), and generation runs on its
    // own threads, so under load the settle loop's ticks can outlast a chunk's grace.
    srv.server.overworld_mut().world.set_spawn_hold(view.iter().copied());
    let deadline = std::time::Instant::now() + SETTLE_WAIT;
    let mut settled = false;
    while !settled && std::time::Instant::now() < deadline {
        let world = &mut srv.server.overworld_mut().world;
        settled = view.iter().all(|pos| {
            world.is_ticking(*pos) && world.framed_chunk(*pos, threshold).is_some()
        });
        if !settled {
            srv.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    assert!(settled, "the test view must be ticking and framed before the join");
    // Pin the view (vanilla `/forceload`, as `setup_platform` pins the platform). The join replaces the spawn-prepare hold
    // and then releases it before the joiner's own view holds its chunks, so an aged view chunk unloads in that gap and
    // is read back afterwards with no frame: a fresh chunk has none. A pinned chunk never unloads.
    let (min_x, max_x) = (view.iter().map(|p| p.x).min().unwrap(), view.iter().map(|p| p.x).max().unwrap());
    let (min_z, max_z) = (view.iter().map(|p| p.z).min().unwrap(), view.iter().map(|p| p.z).max().unwrap());
    srv.cmd(&format!("forceload add {} {} {} {}", min_x * 16, min_z * 16, max_x * 16 + 15, max_z * 16 + 15));

    let mut client = FakeClient::connect(&mut srv, "Pace");
    // Wait, wall-clock bounded, until every view chunk is ticking with its frame built: the state the bound assumes at
    // the sender's first tick.
    let deadline = std::time::Instant::now() + SETTLE_WAIT;
    loop {
        let world = &srv.server.overworld().world;
        let ready = view.iter().all(|pos| {
            world.is_ticking(*pos)
                && world.has_framed_cached(*pos, threshold)
        });
        if ready {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the view's frames were not rebuilt after the join");
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    srv.server.overworld_mut().world.clear_spawn_hold();
    let joined_center = srv
        .server
        .players.players
        .get(&client.eid)
        .expect("joined player")
        .view;
    assert_eq!(
        joined_center,
        beichen_player::chunk_stream::TrackingView { center, view_distance },
        "the joiner's view must be the one settled above"
    );

    let n = view.len();
    let bound = delivery_bound(n);
    // Count the ticks until the sender has written every view chunk, not until
    // this client has read them: the read rides the socket and the client's own
    // decode, which under load trails the server by several ticks of wall time
    // after the server has written the whole view. `pump` still delivers the
    // acks, so the batch pace is the acked one.
    //
    // Each counted tick is followed by a delivery barrier: the client acks every batch on arrival, and the ack is
    // applied on the server's next tick. Vanilla's ack round trip is one tick (the `+ 1` of `delivery_bound`); here the
    // socket ferry takes wall-clock time, so without the barrier a loaded host spends extra counted ticks waiting for
    // an ack that has not yet crossed the socket. The barrier's own ticks are that round trip, so they are not counted.
    let mut left_at = None;
    for tick in 1..=200u32 {
        client.sync(&mut srv, 1);
        let sender = &srv.server.players.players.get(&client.eid).expect("joined player").chunk_sender;
        // Written means sent (`seen`, set by the batch send) and no longer queued: a
        // chunk the sender has not marked yet is not pending either.
        if view.iter().all(|pos| sender.seen.contains(pos) && !sender.is_pending(*pos)) {
            left_at = Some(tick);
            break;
        }
        client.barrier(&mut srv);
    }
    let ticks = left_at.unwrap_or_else(|| {
        panic!("the sender still held view chunks after 200 ticks (vanilla's batch formula bounds it at {bound})")
    });
    assert!(
        ticks <= bound,
        "{n} sendable view chunks left the sender in {ticks} ticks; vanilla's batch formula bounds it at {bound}"
    );
    // The batch-shape checks below read the journal: wait, wall-clock bounded, for the rest of the view.
    client.until(&mut srv, "the whole view received", 2000, |c| c.chunk_packets as usize >= n);

    // The batch shape itself: every chunk packet rides a batch whose reported
    // size matches it, the first batch is the start rate, no batch exceeds the
    // client-reported rate, and the whole view is written once.
    let batches = batch_sequence(&client);
    assert!(!batches.is_empty(), "no chunk batches were sent");
    assert!(
        batches[0] <= START_CHUNKS_PER_TICK,
        "the first batch carried {} chunks, above the start rate {START_CHUNKS_PER_TICK}",
        batches[0]
    );
    for (i, size) in batches.iter().enumerate() {
        assert!(
            *size <= MAX_CHUNKS_PER_TICK,
            "batch {i} carried {size} chunks, above the client-reported rate {MAX_CHUNKS_PER_TICK}"
        );
    }
    assert_eq!(batches.iter().sum::<usize>(), n, "every view chunk is sent once (batches {batches:?})");
    // The start batch, then one per acked rate-sized batch, plus one slack
    // batch: a sender that crawls a chunk at a time needs {n} of them.
    let expected_batches = 1 + (n - START_CHUNKS_PER_TICK.min(n)).div_ceil(MAX_CHUNKS_PER_TICK) + 1;
    assert!(
        batches.len() <= expected_batches,
        "{} batches for {n} sendable chunks, vanilla's batch formula allows {expected_batches} (batches {batches:?})",
        batches.len()
    );
}
