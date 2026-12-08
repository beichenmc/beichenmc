//! The vibration queue survives a save. `VibrationSystem.Data` is written as the `listener` node of
//! the warden (`Warden.addAdditionalSaveData`, `Warden`) and of the sculk sensor
//! (`SculkSensorBlockEntity.saveAdditional`, `SculkSensorBlockEntity`). A vibration still
//! travelling when the server saves is delivered after the reboot: the warden's source is found again
//! by its saved UUID (`VibrationInfo.getEntity`, `VibrationInfo`), and the sensor's phase
//! flips as it does without a restart.

use std::path::{Path, PathBuf};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::warden;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::game_event::{center_of, GameEvent, GameEventCtx};
use beichen_world::update::flags;
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::BlockPos;

const N: &str = "QueueBot";
/// Sculk sensor cell and an in-range source cell (3 blocks away: 3 travel ticks).
const SENSOR: BlockPos = BlockPos::new(0, 201, 0);
const SOURCE: BlockPos = BlockPos::new(3, 201, 0);

/// A dir under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-vibration-queue-{}-{}-{tag}",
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

fn warden_of(srv: &TestServer) -> Option<i32> {
    srv.server.overworld().entities.eids().into_iter().find(|&eid| {
        matches!(
            srv.server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Warden { .. })
        )
    })
}

/// The first live mob of `type_name` in the overworld (a cow, here: a source that stays put).
fn mob_of_type(srv: &TestServer, type_name: &str) -> Option<i32> {
    srv.server.overworld().entities.eids().into_iter().find(|&eid| {
        matches!(
            srv.server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Mob(m)) if m.type_name() == type_name
        )
    })
}

/// Whether the warden holds a vibration that is still travelling (`VibrationData.current`).
fn warden_in_flight(srv: &TestServer, eid: i32) -> bool {
    match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Warden { vibration, .. } => vibration.current.is_some(),
            _ => false,
        },
        _ => false,
    }
}

fn sensor_in_flight(srv: &TestServer) -> bool {
    srv.server
        .overworld()
        .world
        .sculk_sensors
        .iter()
        .find(|(p, _)| *p == SENSOR)
        .is_some_and(|(_, s)| s.vibration.current.is_some())
}

fn sensor_phase(srv: &TestServer) -> String {
    srv.server
        .overworld()
        .world
        .block_state(SENSOR)
        .property("sculk_sensor_phase")
        .unwrap_or("?")
        .to_string()
}

/// Joins the player on the platform, clear of the warden and the sensor. Chunks only tick near a
/// player, so the server stays idle (the vibrations do not advance) until this runs.
fn join_player(srv: &mut TestServer) -> FakeClient {
    let c = FakeClient::connect(srv, N);
    srv.tp(N, -12.5, 201.0, 0.5);
    c
}

/// A `STEP` at `at`, sourced to `source` (`GameEvent.Context.sourceEntity`).
fn post_step_from(srv: &mut TestServer, source: i32, at: BlockPos) {
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event(GameEvent::STEP, center_of(at), GameEventCtx::of_source(Some(source)));
}

#[test]
fn a_warden_vibration_in_flight_reaches_its_source_after_a_restart() {
    let dir = TempDir::new("warden");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        srv.setup_platform();
        for eid in srv.server.overworld().entities.eids() {
            srv.server.remove_entity(eid);
        }
        let mut c = join_player(&mut srv);
        srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
        srv.server.core.config.difficulty = "normal".to_string();
        srv.cmd("gamerule spawn_mobs false");
        let out = srv.cmd("summon minecraft:warden 14.5 201.0 0.5");
        assert!(out.contains("Summoned"), "warden summon: {out}");
        let out = srv.cmd("summon minecraft:cow 1.5 201.0 0.5 {}");
        assert!(out.contains("Summoned"), "cow summon: {out}");
        c.sync(&mut srv, 4);
        srv.tick_n(2);
        let eid = warden_of(&srv).expect("the summoned warden");
        let source = mob_of_type(&srv, "minecraft:cow").expect("the summoned cow");
        // 14 blocks from the warden's eye: 14 travel ticks, so the vibration is still in flight at the
        // save (two ticks in: the candidate is chosen on the second).
        post_step_from(&mut srv, source, BlockPos::new(-1, 201, 0));
        srv.tick_n(2);
        assert!(warden_in_flight(&srv, eid), "the vibration is still travelling at the save");
        // Drop setup_platform's persisted /forceload pin so the rebooted chunks stay idle until a player joins.
        srv.cmd("forceload remove all");
        srv.server.save_all();
    }

    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(BlockPos::new(14, 201, 0), 0);
    let eid = warden_of(&srv).expect("the warden survives the restart");
    // No player is near yet, so nothing ticks and the vibration waits.
    assert!(warden_in_flight(&srv, eid), "the queued vibration is restored from the listener node");
    let mut c = join_player(&mut srv);
    c.sync(&mut srv, 4);
    srv.tick_n(12);
    assert!(mob_of_type(&srv, "minecraft:cow").is_some(), "the source cow survives the restart");
    let a = warden::active_anger(&srv.server, eid);
    assert!((30..80).contains(&a), "the restored vibration angers the entity it came from (got {a})");
}

#[test]
fn a_sculk_sensor_vibration_in_flight_is_delivered_after_a_restart() {
    let dir = TempDir::new("sensor");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        srv.setup_platform();
        let _c = join_player(&mut srv);
        let sensor = Block::from_name("minecraft:sculk_sensor").expect("sensor").default_state();
        {
            let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
            ctx.set_block(SENSOR, sensor, flags::UPDATE_ALL);
            ctx.game_event_at(GameEvent::BLOCK_PLACE, SOURCE, GameEventCtx::default());
        }
        // Two ticks: the candidate is chosen on the second, travelling from then on.
        srv.tick_n(2);
        assert!(sensor_in_flight(&srv), "the sensor's vibration is still travelling at the save");
        // Drop setup_platform's persisted /forceload pin so the rebooted chunks stay idle until a player joins.
        srv.cmd("forceload remove all");
        srv.server.save_all();
    }

    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(SENSOR, 0);
    assert!(sensor_in_flight(&srv), "the sensor's queued vibration is restored from its listener node");
    let _c = join_player(&mut srv);
    let mut delivered = false;
    for _ in 0..10 {
        srv.tick();
        if sensor_phase(&srv) == "active" {
            delivered = true;
            break;
        }
    }
    assert!(delivered, "the restored vibration activates the sensor (phase {})", sensor_phase(&srv));
}
