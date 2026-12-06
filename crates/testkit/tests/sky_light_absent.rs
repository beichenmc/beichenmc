//! A sky section with no stored light row reads the first stored layer above
//! it, never full daylight.
//!
//! `SkyLightSectionStorage.getLightValue` (`SkyLightSectionStorage`)
//! reads the true local coordinate when the queried section has a row; for a
//! section without one it walks up to the first existing layer and reads that
//! layer's bottom row (`BlockPos.getFlatIndex`, `BlockPos`), and only
//! a column above all stored data reads 15.
//!
//! Rows can legitimately be missing for a section that is dark:
//! `SerializableChunkData` skips a layer whose `DataLayer.isEmpty()` is true
//! and `ThreadedLevelLightEngine.initializeLight` only sends
//! `updateSectionStatus(…, false)` for non-all-air sections, so the
//! inner sections of an all-air room carry no row at all. Answering 15 for them
//! lights every cave as daylight: hostile and bat spawns stop
//! (`Monster.isDarkEnoughToSpawn`, `Monster`; `Bat`),
//! daylight detectors read full power (`LevelReader.getEffectiveSkyBrightness`,
//! `LevelReader`), mushrooms pop (`MushroomBlock`) and crops
//! grow (`CropBlock`).
//!
//! The room is a 48x48 stone lid over open ground (three chunks square, chunk
//! `(1,1)` read at its centre): the nearest open column is 24 blocks away, past
//! the 15-block sky-light range, so the lid's shadow is genuinely dark, while
//! the room's own sections stay all-air.

use beichen_server::gameplay::spawning::light_at_of;
use beichen_testkit::{TempWorld, TestServer};
use beichen_world::blocks::misc::{block_light_of, sky_light_of};
use mc_data::math::BlockPos;

/// Centre of chunk `(1,1)`, the read column.
const X: i32 = 24;
const Z: i32 = 24;
/// Sealed room rows. The lid is section 17's bottom row (y 272..287); sections
/// 13..=16 (y 208..=271) are all air, and 14/15 have no row at all.
const ROOM_Y: [i32; 3] = [215, 230, 250];
/// Above the lid, still open to the sky (section 17's own row).
const SKY_Y: i32 = 280;

fn build_room(srv: &mut TestServer) {
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(X, 272, Z), 1);
    let out = srv.cmd("forceload add 0 0 47 47");
    assert!(
        !out.contains("Failed") && !out.contains("Unknown"),
        "forceload: {out}"
    );
    srv.cmd("fill 0 272 0 47 272 47 minecraft:stone");
    // Let the lid's shadow settle before the floor lands: a layer created from
    // the still-lit repeat row and never visited by the decrease pass would keep
    // reading 15 (an engine limitation both ports share).
    srv.tick_n(3);
    srv.cmd("fill 0 207 0 47 207 47 minecraft:stone");
    srv.tick_n(4);
}

fn assert_room_is_dark(srv: &TestServer, when: &str) {
    let world = &srv.server.overworld().world;
    for y in ROOM_Y {
        let pos = BlockPos::new(X, y, Z);
        assert_eq!(
            sky_light_of(world, pos),
            0,
            "{when}: sky light at y={y} must read the stored layer above, not 15"
        );
        assert_eq!(
            light_at_of(world, pos, true),
            0,
            "{when}: the spawn sky read at y={y}"
        );
        assert_eq!(
            block_light_of(world, pos),
            0,
            "{when}: block light at y={y}"
        );
        assert_eq!(
            light_at_of(world, pos, false),
            0,
            "{when}: the spawn block read at y={y}"
        );
    }
    assert_eq!(
        sky_light_of(world, BlockPos::new(X, SKY_Y, Z)),
        15,
        "{when}: open sky above the lid still reads 15"
    );
}

#[test]
fn a_sky_section_without_a_row_reads_the_first_layer_above_it() {
    let world = TempWorld::empty().expect("temp world");
    {
        let mut srv = TestServer::over_world(world.path()).expect("boot");
        build_room(&mut srv);
        assert_room_is_dark(&srv, "before the save");
        srv.server.save_all();
    }
    // Same files, fresh process-level state: this is the restart path the audit
    // describes (an absent row is read back after `SerializableChunkData` skipped
    // the homogeneous rows on save).
    let mut srv = TestServer::over_world(world.path()).expect("reboot");
    srv.ensure_chunks(BlockPos::new(X, ROOM_Y[2], Z), 0);
    srv.tick_n(4);
    assert_room_is_dark(&srv, "after the reload");
}
