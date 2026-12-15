//! The session counters end to end: `play_time` / `total_world_time` gain
//! one per tick the player is ticked (`ServerPlayer`), and `leave_game`
//! gains one on every removal before the quit save (`PlayerList`). A quit
//! persists all three to `players/stats/<uuid>.json`, a rejoin reloads
//! them, and the next session advances every one — the reload chain the
//! interactive SMP save-diff gates on.
//!
//! Vanilla anchors: `ServerPlayer` (the per-tick awards),
//! `PlayerList` (the leave count before the save),
//! `ServerStatsCounter` (the file).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::stats::{LEAVE_GAME, PLAY_TIME, TIME_SINCE_REST, TOTAL_WORLD_TIME};

const N: &str = "StatSess";

/// Read the on-disk counter file after flushing every queued write, so the
/// values are the persisted ones, not the in-process queue's.
fn read_file(srv: &TestServer, uuid: uuid::Uuid) -> beichen_world::stats::ServerStatsCounter {
    beichen_world::fswriter::drain();
    let dir = srv.server.overworld().world.dir.clone();
    beichen_world::stats::ServerStatsCounter::read(&dir, &uuid)
}

#[test]
fn quitting_and_rejoining_advances_every_session_counter() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.tick_n(30);
    let uuid = srv.player(N).identity.uuid;
    let mem_play = srv.player(N).stats.get(PLAY_TIME);
    assert!(mem_play > 0, "play_time ticks while online");
    assert_eq!(
        srv.player(N).stats.get(TOTAL_WORLD_TIME),
        mem_play,
        "a dedicated server never splits the two session timers"
    );
    assert_eq!(srv.player(N).stats.get(LEAVE_GAME), 0, "no leave counted while online");

    // First quit: the removal counts the leave BEFORE the save
    // (`PlayerList`), so the file carries it.
    c.quit(&mut srv);
    srv.tick_n(4);
    let file1 = read_file(&srv, uuid);
    assert_eq!(file1.get(LEAVE_GAME), 1, "the quit counts one leave: {:?}", file1.to_json());
    assert!(file1.get(PLAY_TIME) >= mem_play, "the quit save keeps the ticking total");
    assert_eq!(
        file1.get(TOTAL_WORLD_TIME),
        file1.get(PLAY_TIME),
        "the timers stay paired on disk"
    );
    assert!(file1.get(TIME_SINCE_REST) > 0, "the rest timer persists alongside");

    // Rejoin: the login load restores the file, then ticking resumes from
    // it — never a restart at zero.
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 4);
    srv.tick_n(30);
    let mem2 = srv.player(N).stats.get(PLAY_TIME);
    assert!(
        mem2 > file1.get(PLAY_TIME),
        "the reloaded session keeps counting from the file: {} -> {mem2}",
        file1.get(PLAY_TIME)
    );
    assert_eq!(srv.player(N).stats.get(LEAVE_GAME), 1, "the rejoin reloads the leave count");

    // Negative control: ticking alone never rewrites the file. Only a quit,
    // an autosave or an explicit save may, and none of those ran here.
    let mid = read_file(&srv, uuid);
    assert_eq!(
        mid.get(PLAY_TIME),
        file1.get(PLAY_TIME),
        "the file is not rewritten per tick"
    );
    assert_eq!(mid.get(LEAVE_GAME), 1, "no phantom leave is written mid-session");

    // Second quit: the counters advance strictly across the reload —
    // the regression chain the interactive SMP diff observed frozen.
    c.quit(&mut srv);
    srv.tick_n(4);
    let file2 = read_file(&srv, uuid);
    assert_eq!(file2.get(LEAVE_GAME), 2, "every removal counts its own leave");
    assert!(
        file2.get(PLAY_TIME) > file1.get(PLAY_TIME),
        "play_time advances across the reload: {} -> {}",
        file1.get(PLAY_TIME),
        file2.get(PLAY_TIME)
    );
    assert!(
        file2.get(TOTAL_WORLD_TIME) > file1.get(TOTAL_WORLD_TIME),
        "total_world_time advances across the reload: {} -> {}",
        file1.get(TOTAL_WORLD_TIME),
        file2.get(TOTAL_WORLD_TIME)
    );
    assert_eq!(
        file2.get(TOTAL_WORLD_TIME),
        file2.get(PLAY_TIME),
        "the timers stay paired through the second session"
    );
}

/// A kicked player counts the same leave (`PlayerList`): the
/// duplicate-login kick of the older session is a removal like any other.
#[test]
fn a_duplicate_login_kick_counts_the_older_sessions_leave() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut first = FakeClient::connect(&mut srv, N);
    first.sync(&mut srv, 4);
    srv.tick_n(10);
    let uuid = srv.player(N).identity.uuid;

    // The second connection with the same name kicks the first
    // (`multiplayer.disconnect.duplicate_login`, `PlayerList`).
    let mut second = FakeClient::connect(&mut srv, N);
    second.sync(&mut srv, 4);
    srv.tick_n(10);
    second.quit(&mut srv);
    srv.tick_n(4);
    let file = read_file(&srv, uuid);
    assert_eq!(
        file.get(LEAVE_GAME),
        2,
        "the kick and the clean quit count one leave each: {:?}",
        file.to_json()
    );
    assert!(file.get(PLAY_TIME) > 0);
}
