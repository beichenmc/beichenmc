//! `ServerLevel.getCurrentDifficultyAt` (`ServerLevel`) builds `DifficultyInstance` from three
//! inputs: the difficulty, `Level.getOverworldClockTime()` (the overworld clock's total ticks,
//! `Level`), and the chunk's inhabited time and moon brightness, both read only while the
//! position's chunk is loaded at `FULL` (`ServerLevel`). An unloaded position has
//! `localTime = 0` and `moonBrightness = 0.0F`.
//!
//! The formula is `DifficultyInstance.calculateDifficulty` (`DifficultyInstance`).

use beichen_server::gameplay::spawning::difficulty_instance;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, ChunkPos};

/// Day 63 at 1000 ticks into the day: `1_513_000 / 24000 = 63`. The moon phase is
/// `(time mod 8 * 24000) / 24000 = 7` (`Timelines`: period `24000 * MoonPhase.COUNT`,
/// `MoonPhase.startTick = index * 24000`), WAXING_GIBBOUS, brightness `0.75`
/// (`DimensionType`, index 7).
const CLOCK: i64 = 1_513_000;
/// `ChunkAccess.getInhabitedTime()` → `localGameTime / 3600000 = 0.25`.
const INHABITED: i64 = 900_000;

/// Vanilla, loaded chunk, NORMAL: globalScale = clamp((1513000 - 72000) / 1440000) * 0.25 = 0.25,
/// scale = 0.75 + 0.25 = 1.0; localScale = 0.25 * 0.75 (not hard) + clamp(0.75 * 0.25, 0, 0.25) = 0.375;
/// effective = 2 * (1.0 + 0.375) = 2.75.
#[test]
fn normal_local_difficulty_in_a_loaded_chunk_matches_vanilla() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.server.core.config.difficulty = "normal".to_string();
    srv.server.overworld_mut().world.level_dat.time_of_day = CLOCK;
    srv.server
        .overworld_mut()
        .world
        .chunk_mut(ChunkPos::new(0, 0))
        .expect("the platform chunk is loaded")
        .chunk
        .inhabited_time = INHABITED;
    let d = difficulty_instance(&srv.server, LevelId::OVERWORLD, BlockPos::new(0, 201, 0));
    assert_eq!(d.effective(), 2.75, "NORMAL, loaded chunk, day 63");
}

/// Vanilla, loaded chunk, EASY: the same terms, then localScale *= 0.5 and the base is 1:
/// localScale = (0.1875 + 0.1875) * 0.5 = 0.1875, scale = 1.0 + 0.1875 = 1.1875, effective = 1.1875.
#[test]
fn easy_local_difficulty_halves_the_local_term() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.server.core.config.difficulty = "easy".to_string();
    srv.server.overworld_mut().world.level_dat.time_of_day = CLOCK;
    srv.server
        .overworld_mut()
        .world
        .chunk_mut(ChunkPos::new(0, 0))
        .expect("the platform chunk is loaded")
        .chunk
        .inhabited_time = INHABITED;
    let d = difficulty_instance(&srv.server, LevelId::OVERWORLD, BlockPos::new(0, 201, 0));
    assert_eq!(d.effective(), 1.1875, "EASY, loaded chunk, day 63");
}

/// Vanilla, unloaded chunk (`getChunk(..., FULL, false)` is null): `localTime = 0` and
/// `moonBrightness = 0.0F` (`ServerLevel`), so only the global term is left:
/// effective = 2 * (0.75 + 0.25) = 2.0. The moon brightness of day 63 must not leak into the sum.
#[test]
fn an_unloaded_chunk_has_no_local_or_moon_term() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.server.core.config.difficulty = "normal".to_string();
    srv.server.overworld_mut().world.level_dat.time_of_day = CLOCK;
    // Chunk x = 100: far outside the platform's forceloaded -16..16 area.
    let far = ChunkPos::new(100, 0);
    assert!(srv.server.overworld().world.chunk(far).is_none(), "the far chunk is not loaded");
    let d = difficulty_instance(&srv.server, LevelId::OVERWORLD, BlockPos::new(1600, 201, 0));
    assert_eq!(d.effective(), 2.0, "NORMAL, unloaded chunk: no local term, no moon term");
}
