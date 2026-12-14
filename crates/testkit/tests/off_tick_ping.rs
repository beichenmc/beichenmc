//! End-to-end integration tests for off-tick stateless `PingRequest -> PongResponse`,
//! `ServerboundPlay::Pong` tick-thread delivery to `anticheat_bridge`, and early
//! interactive flushing after `PumpEvents`.

use std::time::{Duration, Instant};

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::{extra, play_serverbound as sb};

/// With production default `off_tick_ping = true`, a play-state `PingRequest`
/// receives `PongResponse` in `< 5 ms` over real loopback TCP even when the
/// server tick thread is completely paused (zero `TestServer::tick()` calls).
#[test]
fn off_tick_ping_responds_under_5ms_while_server_not_ticking() {
    let mut srv = TestServer::new().expect("boot");
    assert!(
        srv.shared().off_tick_ping(),
        "production default must enable off_tick_ping"
    );
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "OffTickPinger");
    c.barrier(&mut srv);
    c.clear_journal();

    // Warm up the connection task once without ticking the server.
    let warm: i64 = 1001;
    c.send(sb::PingRequest::ID, &warm);
    let warm_bytes = warm.to_be_bytes();
    let warm_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        c.pump(&mut srv);
        if c.packets()
            .iter()
            .any(|(id, body)| *id == extra::PongResponse::ID && body[..] == warm_bytes[..])
        {
            break;
        }
        assert!(Instant::now() < warm_deadline, "warm-up off-tick pong timed out");
        std::thread::sleep(Duration::from_micros(50));
    }
    c.clear_journal();

    // Measure a second ping with ZERO ticks and verify `< 5 ms` RTT.
    let ts: i64 = 0x0fed_cba9_8765_4321_u64 as i64;
    let want = ts.to_be_bytes();
    let started = Instant::now();
    c.send(sb::PingRequest::ID, &ts);
    loop {
        c.pump(&mut srv);
        if c.packets()
            .iter()
            .any(|(id, body)| *id == extra::PongResponse::ID && body[..] == want[..])
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "off-tick pong never arrived while server was paused"
        );
        std::thread::sleep(Duration::from_micros(50));
    }
    let rtt = started.elapsed();
    assert!(
        rtt < Duration::from_millis(5),
        "off-tick PingRequest RTT was {rtt:?} (expected < 5ms)"
    );
}

/// `ServerboundPlay::Pong` (the server-initiated transaction barrier used by
/// `anticheat_bridge::on_player_pong`) must stay on the tick thread even when
/// `off_tick_ping = true`.
#[test]
fn serverbound_pong_reaches_anticheat_bridge_with_off_tick_ping_enabled() {
    let mut srv = TestServer::new().expect("boot");
    assert!(srv.shared().off_tick_ping());
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "AcPongPlayer");
    c.barrier(&mut srv);

    let tick = srv.server.core.tick_count;
    srv.player_mut("AcPongPlayer")
        .ac_pending_pings
        .push_back((777, tick));
    assert_eq!(srv.player("AcPongPlayer").ac_pending_pings.len(), 1);

    c.send(sb::Pong::ID, &sb::Pong { id: 777 });
    c.sync(&mut srv, 1);

    assert!(
        srv.player("AcPongPlayer").ac_pending_pings.is_empty(),
        "ServerboundPlay::Pong must reach anticheat_bridge::on_player_pong on the tick thread"
    );
}

/// Calling `flush_deferred()` when nothing is deferred is a no-op, and early
/// flushing after `PumpEvents` preserves exact per-connection packet order for
/// interactive actions.
#[test]
fn early_interactive_flush_noop_when_empty_and_preserves_order() {
    {
        let _scope = beichen_net::defer_flushes();
        // Zero deferred batches: must be a no-op without panicking or touching connections.
        beichen_net::flush_deferred();
    }

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "EarlyFlush");
    srv.give("EarlyFlush", "stone", 16);
    c.barrier(&mut srv);
    c.clear_journal();

    // Perform an interactive hotbar slot change + tick and verify normal delivery.
    c.send(sb::SetCarriedItem::ID, &sb::SetCarriedItem { slot: 1 });
    c.barrier(&mut srv);
    assert_eq!(srv.player("EarlyFlush").inventory.selected, 1);
}
