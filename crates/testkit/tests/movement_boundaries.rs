//! Movement ordering at boundaries, through `FakeClient` packets against a
//! real booted server (no wire-level stubs): accepted claims land exactly
//! where claimed (`ServerGamePacketListenerImpl.handleMovePlayer`'s
//! `absSnapTo`), a moved-wrongly claim is set back to the position it started
//! from by a connection teleport, and position claims are ignored while that
//! teleport's acknowledgement is outstanding (`updateAwaitingTeleport`).
//!
//! The rejection/ack halves reuse the fixtures of `move_acceptance` and
//! `teleport_fall`; what's new here is the CHAIN: accepted -> rejected ->
//! pre-ack claim ignored -> ack -> accepted again, plus a chunk-load gate
//! claim and a dry -> water -> dry crossing.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "MoveBoundary";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

/// One position claim in its own client tick (move, then `ClientTickEnd`),
/// dispatched by one server tick — the `teleport_fall` pattern, so delivery
/// order (claim before/after an ack) is set by the test, not by socket timing.
fn send_pos(srv: &mut TestServer, c: &mut FakeClient, x: f64, y: f64, z: f64, on_ground: bool) {
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos {
            x,
            y,
            z,
            on_ground,
            horizontal_collision: false,
        },
    );
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    srv.tick();
}

fn assert_pos(srv: &TestServer, x: f64, y: f64, z: f64, what: &str) {
    let p = srv.player(N).pos;
    assert!(
        (p.x - x).abs() < 1e-9 && (p.y - y).abs() < 1e-9 && (p.z - z).abs() < 1e-9,
        "{what}: expected exactly ({x}, {y}, {z}), got {p:?}"
    );
}

/// Sequential chain across a wall: an accepted claim, a claim through the
/// wall (set back to the accepted start by a connection teleport), a claim
/// sent BEFORE the correction is acked (ignored, `updateAwaitingTeleport`),
/// then the same claim accepted once the client's ack has landed.
#[test]
fn a_claim_before_the_correction_ack_is_ignored_and_after_it_accepted() {
    let (mut srv, mut c) = boot();
    // Two-block wall at x = 2 over the player's lane (the `move_acceptance` fixture).
    for y in 201..=202 {
        for z in -2..=2 {
            srv.cmd(&format!("setblock 2 {y} {z} minecraft:stone"));
        }
    }
    c.sync(&mut srv, 4);

    // Accepted, in its own tick: the claim becomes the server position verbatim.
    c.move_to(&mut srv, 1.5, 201.0, 0.5, true);
    assert_pos(&srv, 1.5, 201.0, 0.5, "the accepted claim before the wall");
    assert!(
        srv.player(N).awaiting_pos.is_none(),
        "an accepted move arms no correction"
    );

    // Through the wall: moved-wrongly sets the player back to the start of
    // THIS claim (1.5, not the pre-wall 0.5) and arms the correction ack.
    send_pos(&mut srv, &mut c, 2.5, 201.0, 0.5, true);
    assert_pos(
        &srv,
        1.5,
        201.0,
        0.5,
        "the rejected claim restores the claim's start",
    );
    assert!(
        srv.player(N).awaiting_pos.is_some(),
        "the correction teleport waits for its ack"
    );

    // While the ack is outstanding a further claim is ignored outright
    // (`updateAwaitingTeleport`), even one that would be valid from the
    // corrected position: no pump, so no ack has been sent yet.
    send_pos(&mut srv, &mut c, 1.0, 201.0, 0.5, true);
    assert_pos(
        &srv,
        1.5,
        201.0,
        0.5,
        "a pre-ack claim must not move the player",
    );
    assert!(
        srv.player(N).awaiting_pos.is_some(),
        "the correction is still unacked"
    );

    // The client takes the correction and acks it; the next claim, in its own
    // tick, is accepted from the corrected anchor.
    c.sync(&mut srv, 4);
    assert!(
        srv.player(N).awaiting_pos.is_none(),
        "the client acked the correction"
    );
    assert_pos(
        &srv,
        1.5,
        201.0,
        0.5,
        "the ack snaps to the corrected position",
    );
    c.move_to(&mut srv, 1.0, 201.0, 0.5, true);
    assert_pos(
        &srv,
        1.0,
        201.0,
        0.5,
        "the first claim after the ack is accepted",
    );
    assert!(
        c.kicked.is_none(),
        "no claim in the chain kicks: {:?}",
        c.kicked
    );
}

/// Chunk boundaries: crossing into the next loaded chunk (x = 0, chunk -1 ->
/// 0) is an ordinary accepted claim, while a claim whose target chunk is not
/// loaded is set back when `prevent_moving_into_unloaded_chunks` is on
/// (`ServerGamePacketListenerImpl.handleMovePlayer`'s unloaded-chunk gate),
/// and movement recovers after its ack.
#[test]
fn loaded_chunk_crossing_is_accepted_and_an_unloaded_target_is_set_back() {
    let (mut srv, mut c) = boot();
    srv.tp(N, -0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // x -0.5 (chunk -1) -> 0.5 (chunk 0): accepted verbatim, no correction armed.
    c.move_to(&mut srv, 0.5, 201.0, 0.5, true);
    assert_pos(&srv, 0.5, 201.0, 0.5, "the loaded chunk-boundary crossing");
    assert!(
        srv.player(N).awaiting_pos.is_none(),
        "a loaded crossing arms no correction"
    );

    // Arm the gate (global knobs, plus any per-level override the profile
    // carries) and pin the fixture: chunk (31, 0) must genuinely be unloaded.
    srv.server
        .core
        .knobs
        .paper_world
        .prevent_moving_into_unloaded_chunks = true;
    if let Some(lk) = srv
        .server
        .core
        .level_knobs
        .get_mut(0)
        .and_then(|o| o.as_mut())
    {
        lk.paper_world.prevent_moving_into_unloaded_chunks = true;
    }
    assert!(
        srv.server
            .level_knobs(LevelId::OVERWORLD)
            .paper_world
            .prevent_moving_into_unloaded_chunks,
        "fixture: the overworld runs with the unloaded-chunk gate on"
    );
    assert!(
        !srv.server
            .level(LevelId::OVERWORLD)
            .world
            .chunks
            .contains_key(&ChunkPos::new(31, 0)),
        "fixture: chunk (31, 0) is not loaded"
    );

    // A claim into chunk 31: set back to the claim's start, correction ack armed.
    send_pos(&mut srv, &mut c, 500.5, 201.0, 0.5, true);
    assert_pos(
        &srv,
        0.5,
        201.0,
        0.5,
        "the unloaded-chunk claim leaves the player at the start",
    );
    assert!(
        srv.player(N).awaiting_pos.is_some(),
        "the set-back waits for its ack"
    );

    c.sync(&mut srv, 4);
    assert!(
        srv.player(N).awaiting_pos.is_none(),
        "the client acked the set-back"
    );
    c.move_to(&mut srv, 1.5, 201.0, 0.5, true);
    assert_pos(
        &srv,
        1.5,
        201.0,
        0.5,
        "movement after the ack is accepted again",
    );
    assert!(
        c.kicked.is_none(),
        "the unloaded claim does not kick: {:?}",
        c.kicked
    );
}

/// Fluid boundary: sequential accepted claims dry -> in water -> dry land at
/// exactly the claimed positions with no correction armed, and entering the
/// water clears a banked fall distance on that accepted claim (the
/// `in_water` arm of the accept path, here reached by CROSSING into the pool
/// rather than by a stationary packet in it).
#[test]
fn sequential_moves_across_a_water_boundary_land_exactly() {
    let (mut srv, mut c) = boot();
    // A two-deep pool at x = 3..=5 on the player's lane; feet cell y = 201.
    let out = srv.cmd("fill 3 201 -1 5 202 1 minecraft:water");
    assert!(out.contains("filled"), "the pool lands: {out}");
    srv.tick_n(3);
    c.sync(&mut srv, 4);

    // Dry approach, accepted verbatim.
    c.move_to(&mut srv, 2.5, 201.0, 0.5, true);
    assert_pos(&srv, 2.5, 201.0, 0.5, "the dry claim beside the pool");

    // Crossing into the water: accepted verbatim, and because the accepted
    // box is in water the preset fall distance is cleared on this claim.
    srv.player_mut(N).fall_distance = 3.0;
    c.move_to(&mut srv, 3.5, 201.0, 0.5, false);
    assert_pos(&srv, 3.5, 201.0, 0.5, "the claim crossing into the water");
    assert_eq!(
        srv.player(N).fall_distance,
        0.0,
        "entering water clears the fall distance"
    );
    assert!(
        srv.player(N).awaiting_pos.is_none(),
        "the water crossing arms no correction"
    );

    // One more accepted step inside the pool, then back out across the
    // boundary to the dry claim position — all exact, none corrected.
    c.move_to(&mut srv, 4.5, 201.0, 0.5, false);
    assert_pos(&srv, 4.5, 201.0, 0.5, "the accepted claim inside the pool");
    c.move_to(&mut srv, 2.5, 201.0, 0.5, true);
    assert_pos(
        &srv,
        2.5,
        201.0,
        0.5,
        "the claim crossing back out of the water",
    );
    assert!(
        srv.player(N).awaiting_pos.is_none(),
        "the exit crossing arms no correction"
    );
    assert!(
        c.kicked.is_none(),
        "no claim in the crossing kicks: {:?}",
        c.kicked
    );
}
