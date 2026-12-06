//! Stage 3 Step 3.4 proofs: batched `PlayerMove` / `ClientTickEnd` host wiring
//! (`GameHooks::on_tick_batch`).
//!
//! Verifies that:
//! 1. Multiple `MovePlayerPos` + `ClientTickEnd` packets across players arriving
//!    in one tick collapse into **exactly 1 `on_tick_batch` call** with zero
//!    per-packet `on_move_allowed` / `on_client_tick_end` calls.
//! 2. Cancelled moves in a batch roll back cleanly to the player's earliest
//!    cancelled `from` position while allowed moves commit.
//! 3. Legacy / unbatched `GameHooks` (`supports_tick_batch() == false`) keep
//!    immediate synchronous per-packet delivery with zero `on_tick_batch` calls.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beichen_server::hooks::{EventKind, EventMask, GameHooks, HostOps};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_serverbound as sb;

#[derive(Default)]
struct BatchLog {
    batch_calls: AtomicUsize,
    sync_move_calls: AtomicUsize,
    sync_tick_end_calls: AtomicUsize,
    batches: Mutex<Vec<(Vec<(i32, Vec3, Vec3)>, Vec<i32>)>>,
}

struct BatchedHooks {
    log: Arc<BatchLog>,
    /// Predicate returning `true` to ALLOW `(index, eid, from, to)`, `false` to cancel.
    allow_fn: Box<dyn Fn(usize, i32, Vec3, Vec3) -> bool + Send>,
}

impl GameHooks for BatchedHooks {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY
            .with(EventKind::MoveAllowed)
            .with(EventKind::CombatTelemetry)
    }

    fn supports_tick_batch(&self) -> bool {
        true
    }

    fn has_unbatched_move_handler(&self) -> bool {
        false
    }

    fn has_unbatched_client_tick_end_handler(&self) -> bool {
        false
    }

    fn on_move_allowed(&mut self, _host: &mut dyn HostOps, _player: i32, _to: Vec3) -> bool {
        self.log.sync_move_calls.fetch_add(1, Ordering::SeqCst);
        true
    }

    fn on_client_tick_end(&mut self, _host: &mut dyn HostOps, _player: i32) {
        self.log.sync_tick_end_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn on_tick_batch(
        &mut self,
        _host: &mut dyn HostOps,
        moves: &[(i32, Vec3, Vec3)],
        tick_ends: &[i32],
    ) -> Vec<bool> {
        self.log.batch_calls.fetch_add(1, Ordering::SeqCst);
        self.log
            .batches
            .lock()
            .unwrap()
            .push((moves.to_vec(), tick_ends.to_vec()));
        moves
            .iter()
            .enumerate()
            .map(|(i, &(eid, from, to))| (self.allow_fn)(i, eid, from, to))
            .collect()
    }
}

struct LegacyHooks {
    log: Arc<BatchLog>,
    max_x: f64,
}

impl GameHooks for LegacyHooks {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY
            .with(EventKind::MoveAllowed)
            .with(EventKind::CombatTelemetry)
    }

    fn on_move_allowed(&mut self, _host: &mut dyn HostOps, _player: i32, to: Vec3) -> bool {
        self.log.sync_move_calls.fetch_add(1, Ordering::SeqCst);
        to.x <= self.max_x
    }

    fn on_client_tick_end(&mut self, _host: &mut dyn HostOps, _player: i32) {
        self.log.sync_tick_end_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn on_tick_batch(
        &mut self,
        _host: &mut dyn HostOps,
        moves: &[(i32, Vec3, Vec3)],
        _tick_ends: &[i32],
    ) -> Vec<bool> {
        self.log.batch_calls.fetch_add(1, Ordering::SeqCst);
        vec![true; moves.len()]
    }
}

fn wait_inbound(srv: &TestServer, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while srv.server.services.inbound_rx.len() < expected {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} inbound packets (got {})",
            srv.server.services.inbound_rx.len()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn send_move_and_tick_end(c: &FakeClient, pos: Vec3) {
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos {
            x: pos.x,
            y: pos.y,
            z: pos.z,
            on_ground: true,
            horizontal_collision: false,
        },
    );
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
}

fn join_two(srv: &mut TestServer) -> (FakeClient, FakeClient, i32, i32) {
    let mut alice = FakeClient::connect(srv, "Alice");
    let mut bob = FakeClient::connect(srv, "Bob");
    // Place them far enough apart so player-push colliders do not interfere,
    // then settle their pending teleports.
    srv.tp("Alice", 0.5, 201.0, 0.5);
    srv.tp("Bob", 6.5, 201.0, 0.5);
    alice.pump(srv);
    bob.pump(srv);
    srv.settle_teleport("Alice");
    srv.settle_teleport("Bob");
    let alice_eid = srv.player("Alice").eid;
    let bob_eid = srv.player("Bob").eid;
    assert!(srv.player("Alice").awaiting_pos.is_none());
    assert!(srv.player("Bob").awaiting_pos.is_none());
    (alice, bob, alice_eid, bob_eid)
}

#[test]
fn batched_moves_and_client_tick_ends_collapse_into_one_call() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let (alice, bob, alice_eid, bob_eid) = join_two(&mut srv);

    let log = Arc::new(BatchLog::default());
    srv.server.set_game_hooks(Box::new(BatchedHooks {
        log: Arc::clone(&log),
        allow_fn: Box::new(|_, _, _, _| true),
    }));

    let a0 = srv.player("Alice").pos;
    let a1 = Vec3::new(a0.x + 0.4, a0.y, a0.z);
    let a2 = Vec3::new(a0.x + 0.8, a0.y, a0.z);
    let b0 = srv.player("Bob").pos;
    let b1 = Vec3::new(b0.x, b0.y, b0.z + 0.4);

    // Queue 3 MovePlayerPos + 3 ClientTickEnd packets (6 packets) before a single tick.
    send_move_and_tick_end(&alice, a1);
    send_move_and_tick_end(&alice, a2);
    send_move_and_tick_end(&bob, b1);
    wait_inbound(&srv, 6);

    srv.tick();

    assert_eq!(
        log.batch_calls.load(Ordering::SeqCst),
        1,
        "multiple moves + client_tick_ends in one tick must collapse into 1 on_tick_batch call"
    );
    assert_eq!(log.sync_move_calls.load(Ordering::SeqCst), 0);
    assert_eq!(log.sync_tick_end_calls.load(Ordering::SeqCst), 0);

    let batches = log.batches.lock().unwrap();
    assert_eq!(batches.len(), 1);
    let (moves, tick_ends) = &batches[0];
    assert_eq!(moves.len(), 3, "all 3 moves buffered into the single batch");
    assert_eq!(tick_ends.len(), 3, "all 3 ClientTickEnd packets buffered into the single batch");

    let alice_moves: Vec<(Vec3, Vec3)> = moves
        .iter()
        .filter(|(e, _, _)| *e == alice_eid)
        .map(|(_, f, t)| (*f, *t))
        .collect();
    assert_eq!(alice_moves, vec![(a0, a1), (a1, a2)]);

    let bob_moves: Vec<(Vec3, Vec3)> = moves
        .iter()
        .filter(|(e, _, _)| *e == bob_eid)
        .map(|(_, f, t)| (*f, *t))
        .collect();
    assert_eq!(bob_moves, vec![(b0, b1)]);

    assert_eq!(
        tick_ends.iter().filter(|&&e| e == alice_eid).count(),
        2
    );
    assert_eq!(
        tick_ends.iter().filter(|&&e| e == bob_eid).count(),
        1
    );

    assert!((srv.player("Alice").pos.x - a2.x).abs() < 1e-6);
    assert!((srv.player("Bob").pos.z - b1.z).abs() < 1e-6);
    assert!(srv.server.effects.move_batch.is_empty());
    assert!(srv.server.effects.client_tick_ends.is_empty());
}

#[test]
fn cancelled_batched_move_rolls_back_while_allowed_commits() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let (mut alice, mut bob, alice_eid, _bob_eid) = join_two(&mut srv);

    let a0 = srv.player("Alice").pos;
    let a1 = Vec3::new(a0.x + 0.4, a0.y, a0.z);
    let a2 = Vec3::new(a0.x + 0.8, a0.y, a0.z);
    let b0 = srv.player("Bob").pos;
    let b1 = Vec3::new(b0.x, b0.y, b0.z + 0.4);

    // Allow Alice's first move (a0 -> a1) and Bob's move (b0 -> b1),
    // but cancel Alice's second move (a1 -> a2).
    let log = Arc::new(BatchLog::default());
    let cancel_x = a1.x + 0.1;
    srv.server.set_game_hooks(Box::new(BatchedHooks {
        log: Arc::clone(&log),
        allow_fn: Box::new(move |_, eid, _from, to| !(eid == alice_eid && to.x > cancel_x)),
    }));

    let alice_tp_before = srv.player("Alice").awaiting_teleport;
    let bob_tp_before = srv.player("Bob").awaiting_teleport;

    send_move_and_tick_end(&alice, a1);
    send_move_and_tick_end(&alice, a2);
    send_move_and_tick_end(&bob, b1);
    wait_inbound(&srv, 6);

    srv.tick();

    assert_eq!(log.batch_calls.load(Ordering::SeqCst), 1);
    // Alice rolled back to a1 (the `from` of her earliest cancelled move), with a rollback teleport.
    assert!(
        (srv.player("Alice").pos.x - a1.x).abs() < 1e-6,
        "Alice should roll back to a1 ({:.2}), got {:.2}",
        a1.x,
        srv.player("Alice").pos.x
    );
    assert!(
        srv.player("Alice").awaiting_teleport > alice_tp_before,
        "cancelled batched move must issue a teleport rollback to the client"
    );
    // Bob's allowed move committed cleanly without any rollback teleport.
    assert!((srv.player("Bob").pos.z - b1.z).abs() < 1e-6);
    assert_eq!(srv.player("Bob").awaiting_teleport, bob_tp_before);

    // Settle Alice's teleport ack, then cancel her FIRST move of a 2-move batch
    // while allowing her second move — must roll back to the earliest cancelled `from`.
    alice.pump(&mut srv);
    bob.pump(&mut srv);
    srv.settle_teleport("Alice");
    srv.settle_teleport("Bob");
    let a_start = srv.player("Alice").pos;
    let a_step1 = Vec3::new(a_start.x + 0.4, a_start.y, a_start.z);
    let a_step2 = Vec3::new(a_start.x + 0.8, a_start.y, a_start.z);
    let log2 = Arc::new(BatchLog::default());
    srv.server.set_game_hooks(Box::new(BatchedHooks {
        log: Arc::clone(&log2),
        allow_fn: Box::new(move |idx, eid, _, _| !(eid == alice_eid && idx == 0)),
    }));
    send_move_and_tick_end(&alice, a_step1);
    send_move_and_tick_end(&alice, a_step2);
    wait_inbound(&srv, 4);

    srv.tick();

    assert_eq!(log2.batch_calls.load(Ordering::SeqCst), 1);
    assert!(
        (srv.player("Alice").pos.x - a_start.x).abs() < 1e-6,
        "earliest cancelled move's `from` ({:.2}) must win over later moves, got {:.2}",
        a_start.x,
        srv.player("Alice").pos.x
    );
}

#[test]
fn unbatched_legacy_game_hooks_keep_immediate_per_packet_delivery() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let (alice, _bob, _alice_eid, _bob_eid) = join_two(&mut srv);

    let a0 = srv.player("Alice").pos;
    let a1 = Vec3::new(a0.x + 0.4, a0.y, a0.z);
    let a2 = Vec3::new(a0.x + 0.8, a0.y, a0.z);

    let log = Arc::new(BatchLog::default());
    srv.server.set_game_hooks(Box::new(LegacyHooks {
        log: Arc::clone(&log),
        max_x: a1.x + 0.1,
    }));

    send_move_and_tick_end(&alice, a1);
    send_move_and_tick_end(&alice, a2);
    wait_inbound(&srv, 4);

    srv.tick();

    assert_eq!(
        log.batch_calls.load(Ordering::SeqCst),
        0,
        "legacy unbatched GameHooks must not be routed through on_tick_batch"
    );
    assert_eq!(log.sync_move_calls.load(Ordering::SeqCst), 2);
    assert_eq!(log.sync_tick_end_calls.load(Ordering::SeqCst), 2);
    assert!(
        (srv.player("Alice").pos.x - a1.x).abs() < 1e-6,
        "first move allowed, second cancelled synchronously: expected {:.2}, got {:.2}",
        a1.x,
        srv.player("Alice").pos.x
    );
}
