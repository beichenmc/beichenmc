//! `DaylightDetectorBlock` (`minecraft:daylight_detector`) and `DaylightDetectorBlockEntity`, ported in
//! `beichen_world::daylight_detector` and `beichen_world::blocks::redstone`.
//!
//! Vanilla anchors: `DaylightDetectorBlock.updateSignalStrength` (`DaylightDetectorBlock`), the ticker that runs it
//! every 20 game ticks, `useWithoutItem`, and `getSignal` = `POWER` in every direction.
//! The rain and thunder darkening is the `SKY_LIGHT_LEVEL` weather layer (`WeatherAttributes`).
//!
//! The platform is stone at y=200 with air above, so a detector at `(x, 201, z)` sits under open sky. Its sky light is
//! checked before each expectation. Clicks go through the client's `UseItemOn` packet, so the production dispatch runs.

use beichen_server::Server;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::state::ChunkStatus;
use mc_data::block::Block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::{Chunk, HeightRange};

const N: &str = "DaylightBot";
const SURVIVAL: i32 = beichen_player::GAMEMODE_SURVIVAL;
const ADVENTURE: i32 = beichen_player::GAMEMODE_ADVENTURE;

/// The detector under test: a floor-level cell on the platform, at `x = 0`.
const DET: BlockPos = BlockPos::new(0, 201, 0);

fn boot(gamemode: i32) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = gamemode;
    // The clock stays where each test puts it.
    srv.cmd("gamerule advance_time false");
    (srv, c)
}

/// `POWER` of the block at `pos`, or -1 when it has no such property.
fn power(server: &Server, pos: BlockPos) -> i32 {
    server
        .overworld()
        .world
        .block_state(pos)
        .property("power")
        .and_then(|v| v.parse().ok())
        .unwrap_or(-1)
}

fn inverted(server: &Server, pos: BlockPos) -> bool {
    server
        .overworld()
        .world
        .block_state(pos)
        .property("inverted")
        == Some("true")
}

fn lit(server: &Server, pos: BlockPos) -> bool {
    server.overworld().world.block_state(pos).property("lit") == Some("true")
}

/// `Level.getBrightness(SKY, pos)` as the detector reads it (`LevelReader.getEffectiveSkyBrightness`).
fn sky_light(srv: &TestServer, pos: BlockPos) -> i32 {
    beichen_world::blocks::misc::sky_light_of(&srv.server.overworld().world, pos)
}

fn set_time(srv: &mut TestServer, ticks: i64) {
    srv.cmd(&format!("time set {ticks}"));
}

fn place_detector(srv: &mut TestServer, c: &mut FakeClient) {
    srv.cmd("setblock 0 201 0 minecraft:daylight_detector[inverted=false,power=0]");
    c.sync(srv, 2);
    assert_eq!(
        sky_light(srv, DET),
        15,
        "fixture: the detector cell is under open sky"
    );
}

/// `Level.blockEntityTickers` is stable: `tickBlockEntities` skips ineligible entries in place rather than
/// partitioning/re-appending them (`Level`). A dormant/active cycle must not change registration
/// order, because that order is observable when both chunks tick again.
#[test]
fn dormant_and_active_detectors_keep_their_registration_order() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let cold = ChunkPos::new(1, 0);
    let cold_pos = BlockPos::new(16, 201, 0);
    let active_pos = BlockPos::new(0, 201, 0);
    let state = Block::from_name("minecraft:daylight_detector").expect("detector").default_state();
    let chunk = Chunk::new(cold, HeightRange::OVERWORLD);
    let simulation_distance = srv.server.core.config.simulation_distance;
    let world = &mut srv.server.overworld_mut().world;
    world.insert_offline_chunk(chunk);
    world.chunk_mut(cold).expect("cold chunk").status = ChunkStatus::Decorated;
    world.daylight_detectors.push(cold_pos);
    world.set_block(active_pos, state);
    world.force_loaded.insert(ChunkPos::new(0, 0));
    world.chunk_mut(ChunkPos::new(0, 0)).expect("active chunk").status = ChunkStatus::Full;
    world.refresh_tickets(std::iter::empty(), simulation_distance);
    assert!(world.should_tick_block_entity_at(active_pos), "the active detector is eligible");
    let before = world.daylight_detectors.clone();

    beichen_server::gameplay::daylight_detector::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.daylight_detectors, before, "a dormant ticker is skipped in place");

    srv.server.overworld_mut().world.chunk_mut(cold).expect("cold chunk").status = ChunkStatus::Full;
    srv.server.overworld_mut().world.force_loaded.insert(cold);
    srv.tick_n(2);
    beichen_server::gameplay::daylight_detector::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.daylight_detectors, before, "reactivation preserves the same order");
}

#[test]
fn at_noon_full_sun_drives_the_detector_to_15_and_midnight_back_to_0() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    set_time(&mut srv, 6000);
    place_detector(&mut srv, &mut c);

    // Noon: the sun angle is 0, so `Mth.cos` is 1 and the effective brightness (15 - skyDarken 0) is the power.
    srv.tick_until("the detector reads full sun at noon", 60, |s| {
        power(s, DET) == 15
    });
    assert_eq!(
        power(&srv.server, DET),
        15,
        "noon: full sun reads 15 (updateSignalStrength)"
    );

    // Midnight: the sun is below the horizon, so the cosine is negative and the power clamps to 0.
    set_time(&mut srv, 18000);
    srv.tick_until("the detector reads 0 at midnight", 60, |s| {
        power(s, DET) == 0
    });
    assert_eq!(
        power(&srv.server, DET),
        0,
        "midnight: the sun is below the horizon, so the power is 0"
    );
}

#[test]
fn a_lamp_beside_the_detector_follows_the_sun() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    let lamp = BlockPos::new(1, 201, 0);
    srv.cmd("setblock 1 201 0 minecraft:redstone_lamp[lit=false]");
    set_time(&mut srv, 6000);
    place_detector(&mut srv, &mut c);
    c.sync(&mut srv, 2);

    // The detector's POWER is its signal in every direction (`getSignal`), so the lamp lights at noon.
    srv.tick_until("the lamp lights from the detector at noon", 80, |s| {
        lit(s, lamp)
    });
    assert!(
        lit(&srv.server, lamp),
        "a detector at 15 powers the lamp beside it"
    );

    set_time(&mut srv, 18000);
    srv.tick_until("the lamp goes dark at midnight", 120, |s| !lit(s, lamp));
    assert!(!lit(&srv.server, lamp), "a detector at 0 unpowers the lamp");
}

#[test]
fn rain_lowers_the_reading_at_noon() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    set_time(&mut srv, 6000);
    place_detector(&mut srv, &mut c);
    srv.cmd("weather rain 3000");
    c.sync(&mut srv, 2);

    // Rain ramps `rainLevel` up by 0.01 a tick (`weather.rs`). At full rain the sky light blends toward 4.0 with alpha
    // 0.3125 (`WeatherAttributes.RAIN`), so the level is 15 - 3.4375 = 11.5625, skyDarken is (int)3.4375 = 3, and noon's
    // reading is 15 - 3 = 12.
    srv.tick_until("the rain lowers the detector to 12", 400, |s| {
        power(s, DET) == 12
    });
    assert!(
        srv.server.overworld().world.rain_level > 0.8,
        "fixture: the rain has ramped up"
    );
    assert_eq!(
        power(&srv.server, DET),
        12,
        "full rain at noon reads 12 (skyDarken 3)"
    );
}

#[test]
fn thunder_lowers_the_reading_further_than_rain() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    set_time(&mut srv, 6000);
    place_detector(&mut srv, &mut c);
    srv.cmd("weather thunder 3000");
    c.sync(&mut srv, 2);

    // Thunder blends toward 4.0 with alpha 0.52734375 and replaces the rain weight (`rainLevel - thunderLevel`), so the
    // level is 15 - 5.80078125 = 9.19921875, skyDarken is (int)5.80078125 = 5, and noon's reading is 15 - 5 = 10.
    srv.tick_until("the thunder lowers the detector to 10", 400, |s| {
        power(s, DET) == 10
    });
    assert_eq!(
        power(&srv.server, DET),
        10,
        "full thunder at noon reads 10 (skyDarken 5)"
    );
}

#[test]
fn a_survival_click_inverts_the_reading_and_a_second_click_restores_it() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    set_time(&mut srv, 6000);
    place_detector(&mut srv, &mut c);
    srv.tick_until("the detector reads full sun", 60, |s| power(s, DET) == 15);

    // `DaylightDetectorBlock.useWithoutItem`: INVERTED cycles and the signal is recomputed from the new
    // state, so the reading is 15 - 15 = 0 at once.
    c.place(&mut srv, DET, 1);
    assert!(
        inverted(&srv.server, DET),
        "the first click inverts the detector"
    );
    assert_eq!(
        power(&srv.server, DET),
        0,
        "an inverted detector at noon reads 15 - 15 = 0"
    );

    c.place(&mut srv, DET, 1);
    assert!(
        !inverted(&srv.server, DET),
        "the second click restores the detector"
    );
    assert_eq!(
        power(&srv.server, DET),
        15,
        "a detector back at noon reads 15 again"
    );
}

#[test]
fn an_inverted_detector_at_midnight_reads_the_complement_of_the_darkened_sky() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    set_time(&mut srv, 18000);
    place_detector(&mut srv, &mut c);

    c.place(&mut srv, DET, 1);
    assert!(inverted(&srv.server, DET), "the click inverts the detector");
    // The effective brightness is sky light minus skyDarken, floored at 0 (`LevelReader`); inverted, the
    // reading is 15 minus that (`DaylightDetectorBlock`).
    let darken = srv.server.overworld().world.sky_darken();
    let effective = (sky_light(&srv, DET) - darken).max(0);
    assert_eq!(
        power(&srv.server, DET),
        15 - effective,
        "the inverted reading at midnight"
    );
}

#[test]
fn an_adventure_player_cannot_invert_the_detector() {
    let (mut srv, mut c) = boot(ADVENTURE);
    c.sync(&mut srv, 8);
    set_time(&mut srv, 6000);
    place_detector(&mut srv, &mut c);

    // `DaylightDetectorBlock.useWithoutItem` returns `super.useWithoutItem` (PASS) when `!player.mayBuild()`.
    c.place(&mut srv, DET, 1);
    assert!(
        !inverted(&srv.server, DET),
        "an adventure click does not toggle INVERTED"
    );

    // Control: the same click by a survival player toggles it.
    srv.player_mut(N).gamemode = SURVIVAL;
    c.place(&mut srv, DET, 1);
    assert!(
        inverted(&srv.server, DET),
        "a survival click toggles INVERTED"
    );
}

#[test]
fn a_detector_placed_again_after_removal_reads_the_sun() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    set_time(&mut srv, 6000);
    place_detector(&mut srv, &mut c);
    srv.tick_until("the first detector reads full sun", 60, |s| {
        power(s, DET) == 15
    });

    // Breaking it leaves the ticker's list (`remove_daylight_detector`); the new block registers again on placement.
    srv.cmd("setblock 0 201 0 minecraft:air");
    c.sync(&mut srv, 2);
    place_detector(&mut srv, &mut c);
    srv.tick_until("the replaced detector reads full sun", 60, |s| {
        power(s, DET) == 15
    });
    assert_eq!(
        power(&srv.server, DET),
        15,
        "a detector placed after removal is ticked again"
    );
}
