//! The spawn hold must outlive the `SpawnPrepare` reply until the joiner's
//! own view holds its chunks — vanilla's ticket handover.
//!
//! Vanilla's `PLAYER_SPAWN` ticket does not expire when `PrepareSpawnTask`
//! answers: `Ready.keepAlive` re-adds it while the task object is retained
//! (`PrepareSpawnTask`), and it only lapses (20-tick
//! `TicketType` timeout, `TicketType`) after `placeNewPlayer` →
//! `ChunkMap.updatePlayerStatus` has already installed the player's
//! `PLAYER_SIMULATION` ticket (`ChunkMap` →
//! `DistanceManager.addPlayer`, `DistanceManager`) and the
//! tracking view's `PLAYER_LOADING` tickets (`DistanceManager`).
//! The area is never un-ticketed between "prepare answered" and "player
//! placed".
//!
//! The port released its `spawn_hold` in the same tick that resolved the
//! `SpawnPrepare` reply, before the client's `FinishConfiguration`
//! acknowledgement ran `join_player`'s view `request_load` pass. Aged view
//! chunks — chunks that had sat unviewed past the 200-tick grace before the
//! join — were evicted by the first housekeeping pass in that window, then
//! re-read and re-encoded by the view request: ~14 unload/reloads per join
//! to an otherwise idle area, and every pre-built chunk frame lost
//! (playtest, 2026-11-22). This test withholds the finish ack to hold
//! the reply→Join window open, ages the view chunks past the grace inside
//! it, and asserts none entered the unload journal.
//!
//! The second half of the gap: `World::tick_fast` aged `spawn_hold` chunks
//! while `tick` reset them to 0 — and the hold itself kept
//! `wants_housekeeping` false, so `tick` never ran to correct it. Held chunks
//! sat at `unviewed_ticks = 201`, primed to evict on the first full pass
//! after release. The hold's chunks now skip ageing on the fast path too.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_protocol::packets::configuration as cfg;
use mc_protocol::packets::play_clientbound_world as wp;

/// Wall-clock bound on the settle wait: the frame jobs run on the io pool's
/// threads, so a tick count is not a bound on them.
const SETTLE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
/// The client's tracking view — NOT the naive `(2·vd+1)²` square: vanilla's
/// `ChunkTrackingView.isWithinDistance` (ChunkTrackingView) takes
/// the buffer-ring Euclidean test, which at vd=2 covers the whole 7×7
/// square — `prepareTickingChunk`'s 49 chunks.
fn view_positions(center: ChunkPos, view_distance: i32) -> Vec<ChunkPos> {
    let view = beichen_player::chunk_stream::TrackingView { center, view_distance };
    let mut out = Vec::new();
    view.for_each(|p| out.push(p));
    out
}

#[test]
fn a_join_into_an_aged_view_evicts_no_view_chunk() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    // Pin the world spawn WELL away from the platform: `setup_platform`'s
    // `/forceload` stamps FORCED tickets whose level-31 propagation keeps a
    // 5×5 around each pinned chunk resident (`ChunkTracker`'s minimum
    // propagation, `TicketStorage`) — a blanket over chunks
    // (-3..2)² that would hide every eviction the bug under test produces.
    // A spawn at block 168 lands the joiner's view in chunks (8..12)²,
    // clear of the blanket, and `spawn_block` follows `level.dat` (a fresh
    // world also scatters it, which was the other 4/30 flake).
    srv.server
        .set_world_spawn(mc_data::math::BlockPos::new(168, 200, 168), 0.0, 0.0);
    let spawn = srv.server.spawn_block();
    let center = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
    let view_distance = srv.server.core.config.view_distance;
    // The view the joining client will get (the harness pins view_distance to
    // 2 — `isWithinDistance` covers 49 chunks, wider than the prepare square;
    // anything outside it is allowed to evict once the hold lifts and is
    // filtered out below).
    let view = view_positions(center, view_distance);
    let threshold = (srv.server.core.config.compression_threshold >= 0)
        .then_some(srv.server.core.config.compression_threshold as usize);

    // Settle the view: resident, ticking and framed — the state a long-idle
    // server's spawn area is in when a player joins.
    for pos in &view {
        srv.server.overworld_mut().world.request_load(*pos);
    }
    srv.server.overworld_mut().world.set_spawn_hold(view.iter().copied());
    let deadline = std::time::Instant::now() + SETTLE_WAIT;
    loop {
        let world = &mut srv.server.overworld_mut().world;
        if view.iter().all(|pos| world.is_ticking(*pos) && world.framed_chunk(*pos, threshold).is_some()) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the test view never settled to ticking+framed");
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    // The test's hold STAYS on through the join: it keeps the view resident
    // until the client's own SpawnPrepare re-installs the hold on its
    // (larger) prepare square — the same coverage, continuous. Clearing it
    // first would leave the view unprotected through the whole handshake.

    // The window the bug needs is the reply→Join stretch — a socket round
    // trip, timing-dependent in a plain `connect` (it flaked 4/30 both ways).
    // `connect_without_finish` parks the client in configuration while the
    // server answers `SpawnPrepare`, so the ack is withheld on purpose and
    // every run spends ten housekeeping ticks inside the window.
    let mut client = FakeClient::connect_without_finish(&mut srv, "Hold");
    client.until(&mut srv, "finish_configuration (the spawn gate answered)", 30_000, |c| {
        c.seen_ids().contains(&cfg::FinishConfiguration::ID)
    });
    // The reply is out. Age every view chunk past the 200-tick grace NOW —
    // inside the window, not before it: `World::tick` resets held chunks to
    // `unviewed_ticks = 0` on every housekeeping pass, so an injection that
    // ran during the handshake is undone before it can matter. Injected here,
    // the buggy server's first housekeeping pass (its hold already released)
    // evicts the whole view; a correct one still holds it and the age resets.
    {
        let world = &mut srv.server.overworld_mut().world;
        for pos in &view {
            world.chunks.get_mut(pos).expect("settled chunk").unviewed_ticks = 210;
        }
        world.unload_journal.clear();
    }

    srv.tick_n(10);
    client.send(
        cfg::ServerboundFinishConfiguration::ID,
        &cfg::ServerboundFinishConfiguration,
    );
    // The ack runs `NetEvent::Join` → `join_player`: the view's request_load
    // pass, then (post-fix) the hold release.
    let login: wp::Login = client.expect(&mut srv, 30_000);
    let eid = login.player_id;
    srv.tick_n(5);

    // Assert on the joiner's ACTUAL view (post-join ground truth): even with
    // the spawn pinned, an eviction outside the player's tracking view —
    // the outer prepare ring — is correct and must not count.
    let joined_view: Vec<ChunkPos> = {
        let p = srv.server.players.players.get(&eid).expect("joined player");
        let mut out = Vec::new();
        p.view.for_each(|cp| out.push(cp));
        out
    };
    let journal = &srv.server.overworld().world.unload_journal;
    let evicted: Vec<ChunkPos> = joined_view
        .iter()
        .copied()
        .filter(|pos| journal.contains(pos))
        .collect();
    assert!(
        evicted.is_empty(),
        "view chunks evicted during the join (the spawn-hold gap): {evicted:?} (journal {journal:?})"
    );

    // And every settled view chunk the player actually tracks is still
    // ticking — an evicted chunk re-requested by the view pass is resident
    // but not yet ticking (`prepareTickingChunk` must replay it first), so
    // this catches an eviction the journal somehow missed. (The frame cache
    // is NOT asserted: fluid and block ticks on real terrain invalidate
    // frames continuously, so a missing frame is ambient noise.)
    let world = &mut srv.server.overworld_mut().world;
    let unticking: Vec<ChunkPos> = view
        .iter()
        .copied()
        .filter(|pos| joined_view.contains(pos) && !world.is_ticking(*pos))
        .collect();
    assert!(
        unticking.is_empty(),
        "settled view chunks stopped ticking during the join: {unticking:?}"
    );
}
