//! Audit BMC-09 / BMC-12 regression tests: crafted region-job extents must be
//! rejected with an error the guest sees, not wrap under the caps, and
//! `world.replace-blocks` is volume-capped so no guest call can stall the tick
//! thread with an unbounded synchronous scan.
//!
//! Before the fixes:
//! - `Region::from_corners` computed `max - min + 1` in wrapping i32: a box
//!   spanning the i32 range came out with extent 0/negative, a volume of 0
//!   (passing `max_blocks`), and `chunks()` iterated most of the 32-bit range
//!   (an effective OOM); in a debug build the subtraction panics outright,
//!   which is the fail-before evidence here.
//! - `Paste` added `at + clip.offset` in wrapping i32 with no world-bounds
//!   check: a paste at or past +/-30,000,000 wrote unpinned or into the
//!   wrapped region.
//! - `world.replace-blocks` scanned any box, so a crafted call scanned the
//!   whole 32-bit range on the tick thread.

use beichen_server::plugins::api::region_jobs::RegionOp;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn api<'a>(
    srv: &'a mut TestServer,
    state: &'a mut beichen_server::plugins::PluginState,
) -> beichen_server::plugins::api::Api<'a> {
    beichen_server::plugins::api::Api::new(&mut srv.server, state, "region-job-bounds-test")
}

fn stone() -> mc_data::block::BlockState {
    mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state()
}

/// BMC-09a: a fill whose corners span the i32 range is rejected. Pre-fix the
/// wrapping extent arithmetic panics in a debug build (and OOMs a release
/// build in `chunk_columns`).
#[test]
fn fill_spanning_the_i32_range_is_rejected() {
    let mut srv = boot();
    let mut state = beichen_server::plugins::PluginState::load(std::env::temp_dir().join("region-bounds-test"), Some(7));
    let owner = uuid::Uuid::from_u128(7);
    let err = api(&mut srv, &mut state)
        .region_submit(
            owner,
            "minecraft:overworld",
            RegionOp::Fill {
                min: BlockPos::new(i32::MIN, 64, 0),
                max: BlockPos::new(i32::MAX, 64, 16),
                pattern: vec![(1.0, stone())],
            },
        )
        .expect_err("the crafted box must be rejected, not wrap under the cap");
    assert!(err.contains("span") || err.contains("Too many") || err.contains("outside"), "unexpected error: {err}");
}

/// BMC-09/13: a fill reaching past the horizontal world bound (vanilla
/// `Level.isInWorldBoundsHorizontal`, `Level`)
/// is rejected, because its columns must never be pinned or generated.
#[test]
fn fill_past_the_world_edge_is_rejected() {
    let mut srv = boot();
    let mut state = beichen_server::plugins::PluginState::load(std::env::temp_dir().join("region-bounds-test"), Some(7));
    let owner = uuid::Uuid::from_u128(7);
    let err = api(&mut srv, &mut state)
        .region_submit(
            owner,
            "minecraft:overworld",
            RegionOp::Fill {
                min: BlockPos::new(29_999_990, 64, 0),
                max: BlockPos::new(30_000_010, 64, 8),
                pattern: vec![(1.0, stone())],
            },
        )
        .expect_err("the out-of-world box must be rejected");
    assert!(err.contains("outside"), "unexpected error: {err}");
    // Just inside the edge still queues: x in [29_999_990, 29_999_999] < 30M.
    api(&mut srv, &mut state)
        .region_submit(
            owner,
            "minecraft:overworld",
            RegionOp::Fill {
                min: BlockPos::new(29_999_990, 64, 0),
                max: BlockPos::new(29_999_999, 64, 8),
                pattern: vec![(1.0, stone())],
            },
        )
        .expect("an in-world box at the edge still queues");
}

/// BMC-09: `set-blocks` positions outside the horizontal world bounds are
/// rejected instead of pinning and generating chunks vanilla never writes.
#[test]
fn set_blocks_outside_the_world_is_rejected() {
    let mut srv = boot();
    let mut state = beichen_server::plugins::PluginState::load(std::env::temp_dir().join("region-bounds-test"), Some(7));
    let owner = uuid::Uuid::from_u128(7);
    let err = api(&mut srv, &mut state)
        .region_submit(
            owner,
            "minecraft:overworld",
            RegionOp::SetBlocks(vec![(BlockPos::new(31_000_000, 64, 0), stone())]),
        )
        .expect_err("an out-of-world position must be rejected");
    assert!(err.contains("outside"), "unexpected error: {err}");
}

/// BMC-09c: paste targets are validated. Copy a small box, then submit a paste
/// whose target reaches past +/-30,000,000: rejected with an error the guest
/// sees. Pre-fix the submit wrapped the target box and queued a job pinning
/// nothing (or the wrong columns).
#[test]
fn paste_past_the_world_edge_is_rejected() {
    let mut srv = boot();
    let mut state = beichen_server::plugins::PluginState::load(std::env::temp_dir().join("region-bounds-test"), Some(7));
    let owner = uuid::Uuid::from_u128(7);
    // Copy a 2x2x2 box at the origin corner the player would stand on.
    api(&mut srv, &mut state)
        .region_submit(
            owner,
            "minecraft:overworld",
            RegionOp::Copy {
                min: BlockPos::new(0, 200, 0),
                max: BlockPos::new(1, 201, 1),
                origin: BlockPos::new(0, 200, 0),
                cut: false,
            },
        )
        .expect("the copy queues");
    for _ in 0..40 {
        srv.tick();
        if beichen_server::plugins::api::Api::new(&mut srv.server, &mut state, "region-job-bounds-test")
            .region_clipboard(owner)
            .is_some()
        {
            break;
        }
    }
    assert!(
        beichen_server::plugins::api::Api::new(&mut srv.server, &mut state, "region-job-bounds-test")
            .region_clipboard(owner)
            .is_some(),
        "the copy finished into the clipboard"
    );
    let err = api(&mut srv, &mut state)
        .region_submit(
            owner,
            "minecraft:overworld",
            RegionOp::Paste { at: BlockPos::new(29_999_999, 64, 0), skip_air: false },
        )
        .expect_err("the out-of-world paste must be rejected");
    assert!(err.contains("outside"), "unexpected error: {err}");
}

/// BMC-12: `world.replace-blocks` over the 1,000,000-cell cap replaces nothing
/// and returns 0, so the tick thread never scans an unbounded box. Pre-fix the
/// same call scanned the box and replaced the water block, returning 1.
#[test]
fn replace_blocks_over_the_cap_replaces_nothing() {
    let mut srv = boot();
    let mut state = beichen_server::plugins::PluginState::load(std::env::temp_dir().join("region-bounds-test"), Some(7));
    // The water sits in a forceloaded platform chunk (setup_platform pins
    // chunks -1..=1); the scan covers it, so pre-fix it would be replaced.
    let water_pos = BlockPos::new(8, 100, 8);
    srv.cmd(&format!("setblock {} {} {} minecraft:water", water_pos.x, water_pos.y, water_pos.z));
    assert_eq!(srv.server.overworld().world.block_state(water_pos).block().name(), "minecraft:water");
    // 1024 x 1 x 1024 = 1,048,576 cells, just over the 1,000,000 cap.
    let written = api(&mut srv, &mut state).replace_blocks(
        "minecraft:overworld",
        BlockPos::new(0, 100, 0),
        BlockPos::new(1023, 100, 1023),
        &["minecraft:water".to_string()],
        stone(),
    );
    assert_eq!(written, 0, "an over-cap box must replace nothing");
    assert_eq!(
        srv.server.overworld().world.block_state(water_pos).block().name(),
        "minecraft:water",
        "the water is untouched"
    );
}

/// BMC-12 companion: under the cap the replace still works — the same water
/// block inside a small box is replaced and counted.
#[test]
fn replace_blocks_under_the_cap_still_replaces() {
    let mut srv = boot();
    let mut state = beichen_server::plugins::PluginState::load(std::env::temp_dir().join("region-bounds-test"), Some(7));
    let water_pos = BlockPos::new(8, 100, 8);
    srv.cmd(&format!("setblock {} {} {} minecraft:water", water_pos.x, water_pos.y, water_pos.z));
    let written = api(&mut srv, &mut state).replace_blocks(
        "minecraft:overworld",
        BlockPos::new(0, 100, 0),
        BlockPos::new(15, 100, 15),
        &["minecraft:water".to_string()],
        stone(),
    );
    assert_eq!(written, 1, "the one water block of the box is replaced");
    assert_eq!(srv.server.overworld().world.block_state(water_pos).block().name(), "minecraft:stone");
}
