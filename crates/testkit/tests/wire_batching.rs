//! Wire identity of the tick's deferred flush: with one writer wake per
//! connection per tick (`beichen_net::FlushScope` inside `Server::tick`,
//! the port of vanilla's `suspendFlushing`/`resumeFlushing`,
//! MinecraftServer), the packet stream a client
//! receives on its socket is exactly the framed sequence the server queued
//! on its connection, in order.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;

use beichen_net::{ConnHandle, OutBatch, OutMsg};
use beichen_testkit::{FakeClient, TestServer};
use bytes::{Bytes, BytesMut};
use mc_protocol::codec::FrameDecoder;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{Decode, VarInt};
use parking_lot::Mutex;

const NAME: &str = "WirePlayer";

/// Decode every frame of one channel message into `(id, body)`; returns how
/// many frames the message carried.
fn decode(msg: &OutMsg, dec: &mut FrameDecoder, out: &mut Vec<(i32, Bytes)>) -> usize {
    let OutMsg::Frame(frame) = msg else { return 0 };
    let mut buf = BytesMut::from(&frame[..]);
    let frames = dec.decode(&mut buf).expect("tap frames decode");
    let n = frames.len();
    for body in frames {
        let mut r = &body[..];
        let id = VarInt::decode(&mut r).map(|v| v.0).unwrap_or(-1);
        out.push((id, Bytes::copy_from_slice(&body[body.len() - r.len()..])));
    }
    n
}

#[test]
fn tick_batching_delivers_the_queued_stream_intact() {
    let mut srv = TestServer::new().expect("boot test server");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    let mut client = FakeClient::connect(&mut srv, NAME);
    srv.tp(NAME, 0.5, 201.0, 0.5);
    client.sync(&mut srv, 8);

    // Tap: every frame the server queues for this player is recorded and
    // forwarded to the real connection, so the client still gets the whole
    // stream (`capture_output`'s interception, respawn_blocks.rs).
    let original = srv.player(NAME).conn.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let intercepted = Arc::new(ConnHandle {
        id: original.id,
        tx: tx.clone(),
        addr: original.addr,
        compression: AtomicI32::new(original.compression.load(Ordering::Relaxed)),
        closed: AtomicBool::new(false),
        terminal: AtomicBool::new(false),
        recv_play: AtomicU64::new(0),
        uuid: Mutex::new(Some(srv.player(NAME).identity.uuid)),
        name: Mutex::new(Some(NAME.into())),
        out: OutBatch::new(tx),
        protocol: original.protocol.clone(),
        sink: false,
    });
    srv.player_mut(NAME).conn = intercepted.clone();
    // Settle: wait until a tick passes with nothing in flight from before the
    // tap (so no straggler can land inside the comparison window), then start
    // the window with an empty journal.
    for _ in 0..50 {
        client.sync(&mut srv, 1);
        client.pump(&mut srv);
        if client.packets().is_empty() {
            break;
        }
        client.clear_journal();
    }
    client.clear_journal();

    // Scripted session — everything the server answers lands in ticks, i.e.
    // inside the deferred-flush scope: a mob pairing, teleports across chunk
    // borders (the tracker's viewer pass) out of and back into the mob's
    // tracking range, and the chunk streaming those teleports trigger (many
    // frames per tick = a real batch).
    // `{}` skips `finalizeSpawn`: a chicken jockey would add its own packets to
    // the stream this batching test counts.
    assert!(srv.cmd("summon minecraft:zombie 40 201 0.5 {}").contains("Summoned"), "summon");
    client.sync(&mut srv, 2);
    for x in [40.5f64, 80.5, 120.5, 160.5] {
        srv.tp(NAME, x, 201.0, 0.5);
        client.sync(&mut srv, 2);
    }
    srv.cmd("give @a minecraft:diamond 3");
    srv.tp(NAME, 0.5, 201.0, 0.5);
    client.sync(&mut srv, 8);

    // Drain the tap: decode what the server queued and forward the very same
    // messages to the real writer.
    let mut dec = FrameDecoder::new();
    if let Some(t) = original.threshold() {
        dec.set_threshold(t);
    }
    let mut queued = Vec::new();
    let mut batched_messages = 0usize;
    while let Ok(msg) = rx.try_recv() {
        let frames = decode(&msg, &mut dec, &mut queued);
        if frames > 1 {
            batched_messages += 1;
        }
        intercepted.forward_captured(msg, &original);
    }
    assert!(!queued.is_empty(), "the scripted session must produce output");
    assert!(
        batched_messages > 0,
        "the session must exercise a real batch (one writer wake for several frames)"
    );

    // The forwarded frames cross the writer task and the client's socket:
    // wait for the tail instead of racing it. The tap is still installed, so
    // anything the server sends while waiting goes to the undrained tap and
    // stays out of both sides of the comparison.
    for _ in 0..400 {
        if client.packets().len() >= queued.len() {
            break;
        }
        client.sync(&mut srv, 1);
    }
    client.pump(&mut srv);
    let wire = client.packets();

    assert_eq!(
        queued, wire,
        "the client's wire stream must be exactly the frames the server queued, in order"
    );
    // The tracker really paired and unpaired inside the window (both
    // directions of the entity-tracker pass).
    assert!(queued.iter().any(|(id, _)| *id == wp::AddEntity::ID), "add-entity in window");
    assert!(queued.iter().any(|(id, _)| *id == wp::RemoveEntities::ID), "remove-entities in window");
}
