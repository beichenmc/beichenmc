//! `SculkSensorBlock` (`SculkSensorBlock`) + `SculkSensorBlockEntity`
//! (`SculkSensorBlockEntity`) — the vibration-driven phases.
//!
//! Covers:
//!   - activation from a block placed in range: `BLOCK_PLACE` (frequency
//!     13, `VibrationSystem`) schedules a candidate, travels
//!     `floor(distance)` ticks, then `activate` sets the ACTIVE phase with
//!     `getRedstoneStrengthForDistance` power (`SculkSensorBlock`)
//!     and records `lastVibrationFrequency` (`SculkSensorBlockEntity:
//!     118-119`);
//!   - occlusion: a `#minecraft:occludes_vibration_signals` block (wool,
//!     `tags.json`) on the line between source and sensor suppresses the
//!     vibration (`VibrationSystem.Listener.isOccluded`);
//!   - the cooldown: ACTIVE lasts `ACTIVE_TICKS` (30) then COOLDOWN for
//!     `COOLDOWN_TICKS` (10) during which `canActivate` is false
//!     (`SculkSensorBlock`).

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::update::flags;
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::BlockPos;

/// Sensor cell.
const SENSOR: BlockPos = BlockPos::new(0, 201, 0);
/// Source cell for an event posted in range (3 blocks away, `floor(3) = 3`
/// travel ticks).
const SOURCE: BlockPos = BlockPos::new(3, 201, 0);

const N: &str = "SensorBot";

/// `VibrationSystem.Listener.receiveVibration` delivers only when the
/// listener's chunk neighbourhood is ticking (`requiresAdjacentChunksToBeTicking`,
/// `shouldTickBlocksAt`, `VibrationSystem`), which needs a
/// player in simulation range — so the fixture connects one, clear of the
/// sensor cell.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -6.5, 201.0, 0.5);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let sensor = Block::from_name("minecraft:sculk_sensor").expect("sensor").default_state();
        ctx.set_block(SENSOR, sensor, flags::UPDATE_ALL);
    }
    (srv, c)
}

fn phase(srv: &TestServer) -> String {
    srv.server
        .overworld()
        .world
        .block_state(SENSOR)
        .property("sculk_sensor_phase")
        .unwrap_or("?")
        .to_string()
}

fn power(srv: &TestServer) -> String {
    srv.server
        .overworld()
        .world
        .block_state(SENSOR)
        .property("power")
        .unwrap_or("?")
        .to_string()
}

fn last_frequency(srv: &TestServer) -> u8 {
    srv.server
        .overworld()
        .world
        .sculk_sensors
        .iter()
        .find(|(p, _)| *p == SENSOR)
        .map(|(_, s)| s.last_vibration_frequency)
        .expect("sensor state")
}

/// Post `BLOCK_PLACE` at `at` the way `BlockItem.place` does (no source).
fn post_block_place(srv: &mut TestServer, at: BlockPos) {
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event_at(GameEvent::BLOCK_PLACE, at, GameEventCtx::default());
}

/// Post `STEP` at `at` (no source entity — the frequency-1 event).
fn post_step(srv: &mut TestServer, at: BlockPos) {
    let center = beichen_world::game_event::center_of(at);
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event(GameEvent::STEP, center, GameEventCtx::default());
}

/// Tick until the phase reads `want`, bounded; returns the tick count.
fn tick_until_phase(srv: &mut TestServer, want: &str, max: u32) -> Option<u32> {
    for t in 1..=max {
        srv.tick();
        if phase(srv) == want {
            return Some(t);
        }
    }
    None
}

#[test]
fn block_placed_in_range_activates_with_frequency_and_power() {
    let (mut srv, _client) = boot();
    assert_eq!(phase(&srv), "inactive");
    post_block_place(&mut srv, SOURCE);
    let ticks = tick_until_phase(&mut srv, "active", 20).expect("sensor activates");
    // Travel time = floor(3.0) = 3 ticks plus the selector's one-tick delay.
    assert!(ticks <= 6, "activated after {ticks} ticks");
    // BLOCK_PLACE frequency (VibrationSystem: 13).
    assert_eq!(last_frequency(&srv), 13);
    // power = max(1, 15 - floor(15/8 * 3.0)) = 15 - 5 = 10.
    assert_eq!(power(&srv), "10");
}

#[test]
fn event_out_of_range_does_not_activate() {
    let (mut srv, _client) = boot();
    // 9 blocks away: beyond the 8-block listener radius.
    post_block_place(&mut srv, BlockPos::new(9, 201, 0));
    assert!(tick_until_phase(&mut srv, "active", 20).is_none());
    assert_eq!(phase(&srv), "inactive");
}

#[test]
fn wool_between_source_and_sensor_occludes_the_vibration() {
    let (mut srv, _client) = boot();
    // Wool on the line between the source and the sensor (tags.json:
    // minecraft:occludes_vibration_signals).
    let wool = Block::from_name("minecraft:white_wool").expect("wool").default_state();
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.set_block(BlockPos::new(2, 201, 0), wool, flags::UPDATE_ALL);
    }
    post_block_place(&mut srv, SOURCE);
    assert!(tick_until_phase(&mut srv, "active", 20).is_none(), "wool must occlude");
    assert_eq!(phase(&srv), "inactive");
}

#[test]
fn step_frequency_is_one() {
    let (mut srv, _client) = boot();
    post_step(&mut srv, SOURCE);
    tick_until_phase(&mut srv, "active", 20).expect("STEP activates");
    assert_eq!(last_frequency(&srv), 1);
}

#[test]
fn vanished_player_step_does_not_reach_the_sensor_until_unvanish() {
    let (mut srv, _client) = boot();
    srv.tick_n(2);
    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    let emit = |srv: &mut TestServer| {
        srv.server.level_ctx(LevelId::OVERWORLD).game_event_at(GameEvent::STEP, SOURCE, GameEventCtx::of_source(Some(eid)));
    };
    srv.server.set_hidden_by_default(uuid, true);
    emit(&mut srv);
    assert!(tick_until_phase(&mut srv, "active", 20).is_none(), "a vanished player's game event activated the sensor");

    srv.server.set_hidden_by_default(uuid, false);
    emit(&mut srv);
    assert!(tick_until_phase(&mut srv, "active", 20).is_some());
    assert_eq!(last_frequency(&srv), 1);
}

#[test]
fn cooldown_holds_the_sensor_closed() {
    let (mut srv, _client) = boot();
    post_block_place(&mut srv, SOURCE);
    tick_until_phase(&mut srv, "active", 20).expect("activates");
    // ACTIVE_TICKS = 30 from activation to COOLDOWN.
    let mut active_ticks = 0;
    while phase(&srv) == "active" && active_ticks < 40 {
        srv.tick();
        active_ticks += 1;
    }
    assert_eq!(phase(&srv), "cooldown", "active phase must end");
    assert!((28..=32).contains(&active_ticks), "active lasted {active_ticks} ticks");
    assert_eq!(power(&srv), "0", "cooldown drops the power");
    // A new event during the cooldown must not re-activate the sensor
    // (`canActivate` is INACTIVE-only, SculkSensorBlock).
    post_block_place(&mut srv, SOURCE);
    for _ in 0..4 {
        srv.tick();
        assert_eq!(phase(&srv), "cooldown", "no activation inside the cooldown");
    }
    // COOLDOWN_TICKS = 10 then back to INACTIVE.
    tick_until_phase(&mut srv, "inactive", 20).expect("cooldown ends");
}

/// `CalibratedSculkSensorBlockEntity.VibrationUser.getListenerRadius` is 16
/// (`CalibratedSculkSensorBlockEntity`), its ACTIVE phase lasts
/// `CalibratedSculkSensorBlock.getActiveTicks` = 10, and the power
/// is `max(1, 15 - floor(15/16 * d))`.
#[test]
fn calibrated_sensor_hears_twelve_blocks_out_and_stays_active_ten_ticks() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _client = FakeClient::connect(&mut srv, N);
    srv.tp(N, -6.5, 201.0, 0.5);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let cal = Block::from_name("minecraft:calibrated_sculk_sensor")
            .expect("calibrated sensor")
            .default_state();
        ctx.set_block(SENSOR, cal, flags::UPDATE_ALL);
    }
    let far = BlockPos::new(12, 201, 0);
    post_block_place(&mut srv, far);
    tick_until_phase(&mut srv, "active", 40).expect("calibrated sensor hears 12 blocks");
    // power = max(1, 15 - floor(15/16 * 12.0)) = 15 - floor(11.25) = 4.
    assert_eq!(power(&srv), "4");
    let mut active_ticks = 0;
    while phase(&srv) == "active" && active_ticks < 40 {
        srv.tick();
        active_ticks += 1;
    }
    assert!((9..=11).contains(&active_ticks), "calibrated active lasted {active_ticks} ticks");
}

/// `CalibratedSculkSensorBlockEntity.VibrationUser.canReceiveVibration`
/// (`CalibratedSculkSensorBlockEntity`): the redstone signal of the
/// cell behind the sensor (opposite FACING) gates the event frequency. A
/// back signal of 15 (a redstone block) accepts ENTITY_DIE (15) and rejects
/// STEP (1); a zero back signal filters nothing.
#[test]
fn calibrated_back_signal_filters_the_event_frequency() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _client = FakeClient::connect(&mut srv, N);
    srv.tp(N, -6.5, 201.0, 0.5);
    let sensors = [BlockPos::new(0, 201, 0), BlockPos::new(4, 201, 0)];
    for pos in sensors {
        let cal = Block::from_name("minecraft:calibrated_sculk_sensor")
            .expect("calibrated sensor")
            .default_state();
        let back = BlockPos::new(pos.x, pos.y, pos.z + 1);
        {
            let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
            ctx.set_block(pos, cal, flags::UPDATE_ALL);
        }
        // The cell behind the north-facing sensor holds a redstone block,
        // whose steady 15 cannot be recalculated away by the sensor's own
        // phase changes (a manually powered wire can).
        let power = Block::from_name("minecraft:redstone_block")
            .expect("redstone block")
            .default_state();
        srv.server.overworld_mut().world.set_block(back, power);
        let signal = {
            let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
            beichen_world::blocks::redstone::signal(
                &ctx,
                back,
                beichen_world::blocks::dir::SOUTH,
            )
        };
        assert_eq!(signal, 15, "fixture back signal at {back:?}");
    }

    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.game_event_at(
            GameEvent::ENTITY_DIE,
            BlockPos::new(3, 201, 0),
            GameEventCtx::default(),
        );
    }
    tick_until_phase(&mut srv, "active", 20).expect("frequency 15 matches back signal 15");
    assert_eq!(last_frequency(&srv), 15);
    for _ in 0..50 {
        srv.tick();
        if phase(&srv) == "inactive" {
            break;
        }
    }
    assert_eq!(phase(&srv), "inactive", "sensor must leave cooldown before the mismatch probe");

    post_step(&mut srv, BlockPos::new(3, 201, 0));
    srv.tick_n(20);
    assert_eq!(phase(&srv), "inactive", "frequency 1 must not pass a back signal of 15");
    for pos in sensors {
        assert_eq!(
            srv.server.overworld().world.block_state(pos).property("sculk_sensor_phase"),
            Some("inactive"),
            "calibrated sensor at {pos:?}"
        );
    }
}

/// `VibrationSystem.Ticker.receiveVibration` (`VibrationSystem`)
/// does not recheck the back signal: the post-time decision stands when the
/// back input changes while the vibration travels.
#[test]
fn calibrated_back_signal_decision_stands_when_the_back_changes() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _client = FakeClient::connect(&mut srv, N);
    srv.tp(N, -6.5, 201.0, 0.5);
    let cal = Block::from_name("minecraft:calibrated_sculk_sensor")
        .expect("calibrated sensor")
        .default_state();
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.set_block(SENSOR, cal, flags::UPDATE_ALL);
    }
    // Post with no back input: the event is admitted regardless of frequency.
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.game_event_at(GameEvent::ENTITY_DIE, SOURCE, GameEventCtx::default());
    }
    // It becomes powered while the vibration is still travelling. Vanilla has
    // already decided, so the activation must still happen.
    let back = BlockPos::new(SENSOR.x, SENSOR.y, SENSOR.z + 1);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let power = Block::from_name("minecraft:redstone_block")
            .expect("redstone block")
            .default_state();
        ctx.set_block(back, power, flags::UPDATE_ALL);
    }
    tick_until_phase(&mut srv, "active", 20).expect("post-time acceptance survives the back change");
    assert_eq!(last_frequency(&srv), 15);
}

/// The post-time sample must use the host's opener count, not a World-only
/// default: an open trapped chest behind the sensor has signal 1, so STEP (1)
/// is admitted and BLOCK_PLACE (13) is rejected.
#[test]
fn calibrated_back_signal_reads_a_trapped_chest_opener_count() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 2.5);
    let back = BlockPos::new(SENSOR.x, SENSOR.y, SENSOR.z + 1);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:trapped_chest",
        back.x, back.y, back.z
    ));
    let cal = Block::from_name("minecraft:calibrated_sculk_sensor")
        .expect("calibrated sensor")
        .default_state();
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.set_block(SENSOR, cal, flags::UPDATE_ALL);
    }
    c.place(&mut srv, back, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the trapped chest opened");
    // CONTAINER_OPEN is frequency 10 and must not pass this signal of 1.
    for _ in 0..50 {
        srv.tick();
        if phase(&srv) == "inactive" {
            break;
        }
    }
    assert_eq!(phase(&srv), "inactive", "CONTAINER_OPEN must not pass a back signal of 1");
    post_block_place(&mut srv, BlockPos::new(3, 201, 0));
    srv.tick_n(20);
    assert_eq!(phase(&srv), "inactive", "BLOCK_PLACE 13 must not pass a back signal of 1");
    post_step(&mut srv, BlockPos::new(3, 201, 0));
    tick_until_phase(&mut srv, "active", 20).expect("STEP 1 matches the open chest's signal");
    assert_eq!(last_frequency(&srv), 1);
}
