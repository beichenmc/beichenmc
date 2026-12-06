//! Server-only tick loops (no client pump) must not let the server's 15 s keepalive
//! rule disconnect a live client. `TestServer::tick` answers each connected client's
//! pending KeepAlive (`ClientLink::answer_keepalives`); the server rule itself is unchanged.
//! Before the fix this loop removed the player at server tick 931, about 19.5 s wall.

use beichen_testkit::{FakeClient, TestServer};
use std::time::{Duration, Instant};

#[test]
fn server_only_ticks_past_15s_wall_keep_an_unpumped_client_connected() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "Probe");
    let present = |s: &TestServer| s.server.players.players.values().any(|p| p.identity.name == "Probe");
    assert!(present(&srv), "connected");

    // At least 25 s of wall time and past tick 300: the server sends at least one KeepAlive (every 300 ticks) and
    // the 15 s rule would fire if nothing answered it. On a loaded host 25 s can hold fewer than 300 ticks, so the
    // loop also waits for the tick count (bounded at 180 s; the assert below then reports it).
    let start = Instant::now();
    while (start.elapsed() < Duration::from_secs(25) || srv.server.core.tick_count <= 300)
        && start.elapsed() < Duration::from_secs(180)
    {
        srv.tick();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(srv.server.core.tick_count > 300, "the loop crossed a keepalive interval");
    assert!(present(&srv), "the unpumped client survived 25 s of server-only ticks");
}

/// A play keepalive that stays unanswered for 15 s ends the connection with vanilla's `TIMEOUT_DISCONNECTION_MESSAGE`,
/// the `disconnect.timeout` translatable, not a literal (`ServerCommonPacketListenerImpl, 118-130`).
#[test]
fn unanswered_play_keepalive_kicks_with_disconnect_timeout() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "SilentKa");
    let now = srv.server.millis();
    let player = srv
        .server
        .players.players
        .values_mut()
        .find(|p| p.identity.name == "SilentKa")
        .expect("player present");
    player.keepalive.pending_id = 0x5eed;
    player.keepalive.pending = true;
    player.keepalive.sent_ms = now - 15_001;

    c.until(&mut srv, "keepalive timeout disconnect", 20, |c| c.kicked.is_some());
    assert_eq!(c.kicked.as_deref(), Some("disconnect.timeout"));
}

/// Vanilla keeps `ReadTimeoutHandler(30)` in the play pipeline (`ServerConnectionListener`): 30 s without a byte
/// from the client closes the connection. A real client never reaches it, because it ends every tick with
/// `ServerboundClientTickEndPacket` and re-sends its position at least every 20 ticks. A fake client sends only when its
/// test pumps it, and the test thread stalls for tens of seconds in synchronous work that never ticks (a `cmd` filling a
/// nether pocket, a debug-build `tick_until`) on a loaded host. The server then closed the connection ("no socket read
/// progress for 30s"), which dropped the player and failed the test with "no player X" (gate nextwave56, 2026-11-29;
/// `poi_persistence`, `plugin_uhc_apple_rate`). The harness now boots every server with `HANG_GUARD` as its read timeout.
///
/// This stalls the test thread for 31 s, a second past vanilla's deadline, with the client unpumped and no tick running.
/// Before the fix the player was gone afterwards.
#[test]
fn a_client_survives_a_stall_past_vanillas_30s_read_timeout() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "Quiet");
    let present = |s: &TestServer| s.server.players.players.values().any(|p| p.identity.name == "Quiet");
    assert!(present(&srv), "connected");

    std::thread::sleep(Duration::from_secs(31));
    srv.tick_n(3);
    assert!(present(&srv), "the client was dropped by the server's read timeout during a 31 s stall");
}
