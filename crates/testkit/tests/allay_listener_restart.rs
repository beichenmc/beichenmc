//! The allay's vibration queue survives a save. `Allay.addAdditionalSaveData` stores the
//! listener (`output.store("listener", VibrationSystem.Data.CODEC, this.vibrationData)`,
//! `Allay`) and `readAdditionalSaveData` reads it back
//! (`input.<VibrationSystem.Data>read("listener", …)`, `Allay`), the same
//! `VibrationSystem.Data` node the warden writes (`Warden`). A note block the
//! allay heard but has not received yet is therefore still delivered after a reboot, and
//! `AllayAi.hearNoteblock` runs then (`Allay`).
//!
//! The allay's own listener is re-registered on its first tick
//! (`Allay.updateDynamicGameEventListener`), so the restarted server hears new vibrations
//! through the same path.

use std::path::{Path, PathBuf};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::game_event::{center_of, GameEvent, GameEventCtx};
use beichen_world::vibration::VibrationData;
use beichen_world::LevelAccess as _;
use mc_data::math::BlockPos;

const N: &str = "AllayQ";

/// The note block cell the allay hears from 9 blocks away (9 travel ticks).
const NOTE: BlockPos = BlockPos::new(9, 201, 0);
/// The allay's summon cell.
const ALLAY_AT: (f64, f64, f64) = (0.5, 201.0, 0.5);

/// A dir under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-allay-listener-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn allay_of(srv: &TestServer) -> Option<i32> {
    srv.server.overworld().entities.eids().into_iter().find(|&eid| {
        matches!(
            srv.server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Allay { .. })
        )
    })
}

/// The allay's saved listener node (`Allay.vibrationData`).
fn vibration(srv: &TestServer, eid: i32) -> VibrationData {
    match &srv.server.entity_of(eid).expect("allay").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Allay { vibration, .. } => vibration.clone(),
            _ => panic!("not an allay"),
        },
        _ => panic!("not a mob"),
    }
}

/// Whether a vibration is still travelling (`VibrationSystem.Data.current`).
fn in_flight(srv: &TestServer, eid: i32) -> bool {
    vibration(srv, eid).current.is_some()
}

/// The liked note block cell (`LIKED_NOTEBLOCK_POSITION`).
fn liked(srv: &TestServer, eid: i32) -> Option<BlockPos> {
    match &srv.server.entity_of(eid)?.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Allay { liked_noteblock, .. } => liked_noteblock.map(|(_, p)| p),
            _ => None,
        },
        _ => None,
    }
}

/// Joins the player clear of the allay so the platform's chunks tick but nothing walks into
/// the allay's 16-block listener radius by accident.
fn join_player(srv: &mut TestServer) -> FakeClient {
    let c = FakeClient::connect(srv, N);
    srv.tp(N, -12.5, 201.0, 0.5);
    c
}

/// A `NOTE_BLOCK_PLAY` at `NOTE` (the event `GameEventTags.ALLAY_CAN_LISTEN` carries,
/// `Allay`), unsourced: the allay hears the block, not a player.
fn post_note_block(srv: &mut TestServer) {
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event(GameEvent::NOTE_BLOCK_PLAY, center_of(NOTE), GameEventCtx::default());
}

#[test]
fn an_allay_vibration_in_flight_is_delivered_after_a_restart() {
    let dir = TempDir::new("in-flight");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        srv.setup_platform();
        for eid in srv.server.overworld().entities.eids() {
            srv.server.remove_entity(eid);
        }
        let _c = join_player(&mut srv);
        srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
        srv.cmd("gamerule spawn_mobs false");
        // Stone above the note block cell is not required: an air cell above is what
        // `NoteBlock.playNote` needs, and here the event is posted straight onto the cell.
        let out = srv.cmd(&format!(
            "summon minecraft:allay {} {} {}",
            ALLAY_AT.0, ALLAY_AT.1, ALLAY_AT.2
        ));
        assert!(out.contains("Summoned"), "allay summon: {out}");
        srv.tick_n(2);
        let eid = allay_of(&srv).expect("the summoned allay");
        // The listener is registered on the allay's first tick; the queue needs one tick
        // more to take the candidate (`VibrationSystem.Ticker.trySelectAndSchedule`), and a
        // second to be travelling rather than chosen.
        post_note_block(&mut srv);
        srv.tick_n(2);
        assert!(in_flight(&srv, eid), "the vibration is still travelling at the save");
        assert_eq!(liked(&srv, eid), None, "it has not been received yet");
        srv.server.save_all();
    }

    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(NOTE, 0);
    let eid = allay_of(&srv).expect("the allay survives the restart");
    // No player is near yet: the allay's chunk does not tick, so the vibration waits in the
    // restored listener node exactly as it did before the save.
    assert!(in_flight(&srv, eid), "the queued vibration is restored from the listener node");
    let mut c = join_player(&mut srv);
    c.sync(&mut srv, 4);
    let mut delivered = false;
    for _ in 0..20 {
        srv.tick();
        if liked(&srv, eid) == Some(NOTE) {
            delivered = true;
            break;
        }
    }
    assert!(
        delivered,
        "the restored vibration reaches the allay and it likes the note block (liked {:?})",
        liked(&srv, eid)
    );
    assert!(!in_flight(&srv, eid), "the queue is empty once the vibration is received");
}

#[test]
fn an_allay_left_alone_has_no_saved_listener_node() {
    // The load half must not invent a queue when the save carried none: a fresh allay saves
    // an empty `VibrationSystem.Data` (`VibrationData::default`) and reboots empty.
    let dir = TempDir::new("empty");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        srv.setup_platform();
        for eid in srv.server.overworld().entities.eids() {
            srv.server.remove_entity(eid);
        }
        let _c = join_player(&mut srv);
        srv.cmd("gamerule spawn_mobs false");
        let out = srv.cmd(&format!(
            "summon minecraft:allay {} {} {}",
            ALLAY_AT.0, ALLAY_AT.1, ALLAY_AT.2
        ));
        assert!(out.contains("Summoned"), "allay summon: {out}");
        srv.tick_n(2);
        let eid = allay_of(&srv).expect("the summoned allay");
        assert!(!in_flight(&srv, eid), "nothing was heard");
        srv.server.save_all();
    }
    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 0);
    let eid = allay_of(&srv).expect("the allay survives the restart");
    assert!(!in_flight(&srv, eid), "the restored listener starts empty");
    let _c = join_player(&mut srv);
    srv.tick_n(4);
    assert_eq!(liked(&srv, eid), None, "no spurious note block memory after the restart");
}
