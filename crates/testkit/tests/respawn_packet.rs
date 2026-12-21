//! `client_command` PERFORM_RESPAWN on an ALIVE player — vanilla ignores the
//! request entirely: `handleClientCommand` `case PERFORM_RESPAWN` returns at
//! `if (this.player.getHealth() > 0.0F) { return; }`
//! (`ServerGamePacketListenerImpl`, inside).
//!
//! A stray request must therefore run no `GameMode::on_respawn` hook and
//! apply no `RespawnChoice` — the Meetups shape (`mode_impl.rs on_respawn` →
//! `RespawnChoice::Spectate(death spot + 1.5)`) used to flip ALIVE survivors
//! into spectators whenever a client sent a respawn outside a death
//! (`tools/bots/meetups_duels.js` step 2 depended on that bug).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use beichen_server::gameplay::{EventKind, EventMask, GameMode, RespawnChoice};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "RespawnBot";

/// `GameMode` double with the Meetups respawn shape: counts `on_respawn`
/// entries and answers `RespawnChoice::Spectate(pos + 1.5)`
/// (`modes/meetups/mode_impl.rs on_respawn`).
struct RespawnMode {
    calls: Arc<AtomicUsize>,
    mask: EventMask,
}

impl GameMode for RespawnMode {
    fn listens(&self) -> EventMask {
        self.mask
    }

    fn on_respawn(&mut self, server: &mut Server, player: i32) -> RespawnChoice {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let pos = server.players.players.get(&player).map(|p| p.pos).unwrap_or(Vec3::ZERO);
        RespawnChoice::Spectate(Vec3::new(pos.x, pos.y + 1.5, pos.z))
    }
}

/// An alive player's PERFORM_RESPAWN is ignored: no hook entry, no gamemode
/// flip, no teleport, no vitals change (vanilla).
#[test]
fn alive_player_respawn_request_is_ignored() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let calls = Arc::new(AtomicUsize::new(0));
    srv.server.set_game(Box::new(RespawnMode {
        calls: calls.clone(),
        mask: EventMask::EMPTY.with(EventKind::Respawn),
    }));
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 5);

    let gamemode = srv.player(N).gamemode;
    let pos = srv.player(N).pos;
    let health = srv.health(N);

    // The stray request the duels bot used to send on a survivor.
    c.respawn(&mut srv);

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "on_respawn must not run for an alive player's PERFORM_RESPAWN"
    );
    assert_eq!(
        srv.player(N).gamemode, gamemode,
        "a stray respawn must not flip the gamemode (vanilla ignores it)"
    );
    assert_eq!(srv.player(N).pos, pos, "a stray respawn must not teleport");
    assert_eq!(srv.health(N), health, "a stray respawn must not touch vitals");
    assert!(!srv.player(N).dead, "an alive player stays alive");
}

/// A death respawn in the SAME level re-runs vanilla's level join:
/// `PlayerList.respawn` always calls `this.sendLevelInfo(player, level)` (the
/// `LEVEL_CHUNKS_LOAD_START` game event 13 the client's respawn loading screen
/// waits for) and `level.addRespawnedPlayer(player)`, whose fresh
/// `ChunkTrackingView` makes `ChunkMap` send the whole view again
/// (`PlayerList`). Before, both were gated on a dimension change,
/// so dying and respawning in the overworld left the client on "Loading
/// terrain…" forever (staging playtest 2026-10-24).
#[test]
fn a_same_level_respawn_sends_the_chunk_load_sentinel_and_the_view_again() {
    use mc_protocol::packets::play_clientbound_world as wp;
    const LEVEL_CHUNKS_LOAD_START: u8 = 13;
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 10);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let out = srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 3);
    assert!(srv.player(N).dead, "the kill must land: {out}");
    let level = srv.player(N).level;

    c.clear_journal();
    c.respawn(&mut srv);
    let view = srv.player(N).view.view_distance;
    let want_chunks = ((2 * view + 1) * (2 * view + 1)) as usize;
    let mut ticks = 0;
    let load_starts = |c: &FakeClient| {
        c.all::<wp::GameEvent>().iter().filter(|g| g.event == LEVEL_CHUNKS_LOAD_START).count()
    };
    while (load_starts(&c) == 0 || c.count_id(&srv, wp::LevelChunkWithLight::ID) < want_chunks) && ticks < 200 {
        c.sync(&mut srv, 1);
        ticks += 1;
    }
    assert!(!srv.player(N).dead, "the respawn must land");
    assert_eq!(srv.player(N).level, level, "a same-level respawn");
    assert_eq!(load_starts(&c), 1, "exactly one LEVEL_CHUNKS_LOAD_START after the respawn");
    assert!(
        c.count_id(&srv, wp::LevelChunkWithLight::ID) >= want_chunks,
        "the whole {want_chunks}-chunk view is sent again, got {}",
        c.count_id(&srv, wp::LevelChunkWithLight::ID)
    );
}

#[test]
fn same_level_respawn_resends_nearby_entities() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 10);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;

    let boat = srv.summon_eid("minecraft:oak_boat", 4.5, 201.0, 0.5, "{}");
    let stand = srv.summon_eid("minecraft:armor_stand", 4.5, 201.0, 2.5, "{NoGravity:1b}");
    c.sync(&mut srv, 8);
    let saw_add = |c: &FakeClient, eid: i32| {
        c.all::<wp::AddEntity>().iter().any(|p| p.id == eid)
    };
    assert!(saw_add(&c, boat), "player initially sees oak_boat");
    assert!(saw_add(&c, stand), "player initially sees armor_stand");

    let out = srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 3);
    assert!(srv.player(N).dead, "kill must land: {out}");

    c.clear_journal();
    c.respawn(&mut srv);
    c.sync(&mut srv, 20);
    assert!(!srv.player(N).dead, "respawn must land");
    assert!(
        saw_add(&c, boat),
        "same-dimension respawn must re-send AddEntity for nearby oak_boat"
    );
    assert!(
        saw_add(&c, stand),
        "same-dimension respawn must re-send AddEntity for nearby armor_stand"
    );
}
