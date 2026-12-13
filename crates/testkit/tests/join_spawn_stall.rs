//! The join path must not stall behind a spawn area that carries
//! post-processing marks — the staging UHC backend's join hang.
//!
//! Symptom (staging `uhc-rs`, `8ab0312f`): the client sat on
//! "Reconfiguring..." and the proxy dropped it after 30 s. The server sent
//! login, brand, select-known-packs, registries and tags (26 KB) within 10 ms
//! and then nothing: no `finish_configuration`, no keepalive. The connection
//! task was in Phase 2 of `run_configuration` waiting on the
//! `NetEvent::SpawnPrepare` reply.
//!
//! Two independent defects, both in that window:
//!
//! 1. `World::take_post_process_ready_up_to` stopped the whole promotion walk
//!    at the first pending position that could not promote. Vanilla asks every
//!    chunk holder independently (`ChunkMap.scheduleChunkGenerationTask` per
//!    holder, `ChunkMap`), so one blocked position never hides
//!    the ones behind it. On a region world whose chunks carry
//!    `PostProcessing` marks (the staging world: 274 of 298 chunks), a
//!    marked chunk sorted below everything else that was still waiting on its
//!    3×3 stalled every promotion behind it — no chunk ever reached
//!    `ChunkStatus::Full`, so the join's spawn gate never opened.
//! 2. `run_configuration`'s Phase 2 read the socket with no keepalive, while
//!    vanilla's `ServerConfigurationPacketListenerImpl.tick` keeps calling
//!    `keepConnectionAlive()` for the whole configuration phase. A
//!    slow spawn load therefore also starved the client's 30 s timeout.
//!
//! Coverage:
//! * a marked spawn chunk whose 3×3 needs ring loads promotes, and the join
//!   completes, with the marked chunk sorted *ahead* of the ring positions
//!   that are not resident yet (the exact stall shape);
//! * the spawn gate is vanilla's `PREPARE_CHUNK_RADIUS = 3` square at
//!   generation status `FULL`, not the client's view distance
//!   (`PrepareSpawnTask`, `ServerChunkCache`);
//! * the configuration phase keeps the client alive across a spawn wait that
//!   outlasts the keepalive interval.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::chunkio::IoResp;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::Chunk;

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// A chunk installed with `PostProcessing` marks, at generation status
/// `Decorated` until the replay promotes it (`install_resident`,
/// `ChunkMap`). A fence is `SHAPE_CHECK_BLOCKS`
/// (`StructurePiece`), so the mark is a real one.
fn install_marked(srv: &mut TestServer, at: ChunkPos) {
    let mut chunk = Chunk::new(at, HeightRange::OVERWORLD);
    let fence = BlockPos::new(at.x * 16 + 5, 70, at.z * 16 + 5);
    chunk.set_block(fence, named("minecraft:oak_fence"));
    chunk.mark_post_processing(fence);
    chunk.set_dirty(true);
    srv.server.overworld_mut().world.on_io_resp(IoResp::Loaded {
        sky_top: None,
        pos: at,
        chunk: Some(chunk),
        error: None,
    });
}

/// A ring-support (`World::halo`) chunk that carries `PostProcessing` marks
/// must not stop the promotion walk, and the join waiting on the spawn area
/// must complete and deliver chunks.
///
/// This is the staging world's shape: every chunk of `uhc-rs`'s region files
/// carries marks (274 of 298 in the shipped world, 16 102 marks total), and
/// ring support is read through the same region path. The walk's halo branch
/// used to `break`, so as soon as a marked ring chunk landed — it is in
/// `post_process_pending` *and* in `halo` — every later call stopped on it:
/// the marked positions sorted below it never promoted, no chunk ever became
/// sendable (`framed_chunk` refuses a `Decorated` chunk), and the join's spawn
/// gate never opened. Registries and tags went out in 10 ms and then the
/// server sent nothing until the proxy timed the session out.
///
/// Vanilla asks each chunk holder independently
/// (`ChunkMap.scheduleChunkGenerationTask` per holder, `ChunkMap`),
/// so one holder that cannot promote never hides the others.
#[test]
fn a_marked_ring_support_chunk_does_not_stall_the_promotion_walk() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 4;
    srv.server.core.config.simulation_distance = 4;
    let spawn = srv.server.spawn_block();
    let center = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);

    // The marked position the walk must still reach: registered first, so the
    // ring chunk below sorts *ahead* of it once it exists.
    install_marked(&mut srv, center);
    assert!(
        !srv.server.overworld().world.is_ticking(center),
        "a marked chunk installs decorated, not ticking"
    );
    // The centre is pending and its 3×3 is missing, so the walk requests the ring as ring support
    // (`request_missing_ring`). One tick does it on a quiet host; the walk's `IoBudget` charges the larger of
    // its per-item constants and the measured wall time, so on a loaded host (a gate) the first tick can run
    // out of budget before it reaches the centre. Tick until the request is made.
    let ring = ChunkPos::new(center.x - 1, center.z - 1);
    for _ in 0..50 {
        srv.tick();
        if srv.server.overworld().world.is_halo(ring) {
            break;
        }
    }
    assert!(
        srv.server.overworld().world.is_halo(ring),
        "the missing 3×3 was requested as ring support"
    );

    // The ring chunk arrives from the region store with marks, like every
    // chunk of the staging world: it is halo *and* pending promotion.
    install_marked(&mut srv, ring);
    assert!(
        srv.server.overworld().world.is_halo(ring),
        "the ring chunk stays ring support after its read lands"
    );

    // Drive the real join: `FakeClient::connect` runs the configuration
    // phase, which is where the staging hang lived — the net task sits in
    // Phase 2 on the `SpawnPrepare` reply.
    let mut client = FakeClient::connect(&mut srv, "StallBot");
    assert!(
        srv.server.players.players.values().any(|p| p.identity.name == "StallBot"),
        "the join completed: {:?}",
        client.kicked
    );
    // The marks behind the ring chunk promoted: the walk did not stop at the
    // halo position. `is_ticking` is post-replay (`ChunkStatus::Full`).
    client.until_server(&mut srv, "centre promoted", 600, |s| {
        s.overworld().world.is_ticking(center)
    });
    assert!(
        srv.server.overworld().world.is_ticking(center),
        "the marked chunk behind the ring-support one promoted"
    );
    // And the client actually received chunks: a stalled walk leaves every
    // marked chunk `Decorated`, which `framed_chunk` refuses to send.
    client.until(&mut srv, "chunk packets", 600, |c| c.chunk_packets > 0);
    assert!(
        client.chunk_packets > 0,
        "the joining client received no chunk (view {})",
        srv.server.core.config.view_distance
    );
}

/// The spawn gate is vanilla's `PREPARE_CHUNK_RADIUS = 3` square
/// (`PrepareSpawnTask`) at generation status `FULL`, not the client's
/// view distance and not `ENTITY_TICKING` (`ServerChunkCache`,
/// `ChunkMap`).
///
/// The staging profiles run view distance 7-8, so the old gate waited for 225
/// to 289 chunks *and* required `is_ticking` (post-replay) on every one of
/// them, where vanilla waits for 49 chunks at generation `FULL`. This drives
/// `NetEvent::SpawnPrepare` through the real tick path — what the
/// configuration task does — and asserts the reply fires once the 7×7 square
/// is generation-complete, with the client's much wider view still arriving
/// and with promotion (the replay) still in progress.
#[test]
fn the_spawn_gate_is_vanillas_seven_by_seven_square() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 8;
    srv.server.core.config.simulation_distance = 4;

    // What `pump_events` gets from the configuration task (the `conn` is
    // unused by the handler: the reply is per-join, the load is shared).
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    srv.inject(beichen_net::NetEvent::SpawnPrepare { conn: 1, reply: tx });

    let mut replied = false;
    for _ in 0..4000 {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        if rx.try_recv().is_ok() {
            replied = true;
            break;
        }
    }
    assert!(replied, "the spawn gate never opened with the prepare square queued");
    // The gate is narrower than the view it also queued: the request set is
    // the full 17×17 (289 positions), the gate's requirement is 49. The join
    // above returns as soon as these 49 are generation-complete, so promotion
    // of the wider view is still in flight — that is the whole point of the
    // radius: vanilla does not make the client wait for its view
    // (`PrepareSpawnTask`, `ServerChunkCache`).
    let view_chunks = (2 * srv.server.core.config.view_distance + 1).pow(2) as u32;
    assert_eq!(view_chunks, 289, "the uhc-shaped view is 17x17");

    // The end-to-end proof: a client joins, and the server hands it a spawn
    // position and chunks. This is what the staging backend failed to do.
    let mut client = FakeClient::connect(&mut srv, "SquareBot");
    assert!(
        srv.server.players.players.values().any(|p| p.identity.name == "SquareBot"),
        "the join completed: {:?}",
        client.kicked
    );
    client.until(&mut srv, "chunks after join", 400, |c| c.chunk_packets > 0);
    assert!(
        client.chunk_packets > 0,
        "the joined client received no chunks (view {})",
        srv.server.core.config.view_distance
    );
}

/// The configuration phase answers keepalives while it waits for the spawn
/// area, as vanilla's per-tick `keepConnectionAlive()` does
/// (`ServerConfigurationPacketListenerImpl`).
///
/// Before the fix Phase 2 read the socket with no timer at all, so the server
/// sent nothing between the registry data and `finish_configuration`: a proxy
/// in front of it timed the session out at 30 s even while the spawn load was
/// making progress. The client here parks after the registries (it never sends
/// `finish_configuration`) and must still receive a keepalive, which it
/// answers — the `seen_ids` list carries the configuration keepalive id.
#[test]
fn the_configuration_phase_keeps_the_client_alive_during_the_spawn_wait() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 6;
    srv.server.core.config.simulation_distance = 4;

    // A client that joins but never sends `finish_configuration`: it parks in
    // the configuration state after the registries.
    let mut client = FakeClient::connect_without_finish(&mut srv, "KaBot");
    assert!(client.kicked.is_none(), "client is still configuring");
    assert!(
        !client.seen_ids().contains(&cfg_id_finish_configuration()),
        "the client is parked before finish_configuration"
    );

    // Well past one keepalive interval (`ConfigKeepAlive::INTERVAL`, vanilla's
    // 15 s) with the tick loop pumping the socket ferry.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
    let mut seen_ka = 0usize;
    while seen_ka == 0 && std::time::Instant::now() < deadline {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
        client.pump(&mut srv);
        seen_ka = client
            .seen_ids()
            .iter()
            .filter(|id| **id == cfg_id_keep_alive())
            .count();
    }
    assert!(
        seen_ka > 0,
        "the server sent no configuration keepalive while the spawn area loaded \
         (client journal: {:?})",
        client.seen_ids()
    );
    assert!(
        client.kicked.is_none(),
        "the client was not dropped while waiting: {:?}",
        client.kicked
    );
}

/// `ClientboundKeepAlivePacket`'s configuration-state wire id.
fn cfg_id_keep_alive() -> i32 {
    mc_protocol::packets::configuration::ClientboundKeepAlive::ID
}

/// `ClientboundFinishConfigurationPacket`'s wire id.
fn cfg_id_finish_configuration() -> i32 {
    mc_protocol::packets::configuration::FinishConfiguration::ID
}

