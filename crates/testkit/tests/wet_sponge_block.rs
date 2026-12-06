//! `WetSpongeBlock` (`minecraft:wet_sponge`) — `onPlace`
//! (`WetSpongeBlock`): where
//! `EnvironmentAttributes.WATER_EVAPORATES` is set (the nether dimension
//! type) a placed wet sponge dries at once — `setBlock(sponge, 3)`, steam
//! level event 2009 and `block.wet_sponge.dries` at pitch
//! `(1 + Level.getRandom().nextFloat() * 0.2) * 0.7`. Everywhere else it
//! stays wet. `animateTick` is client-only dripping particles.

use std::path::{Path, PathBuf};

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};

const N: &str = "WetSpongeBot";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

#[test]
fn stays_wet_outside_the_nether() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // The overworld dimension type sets no `water_evaporates`
    // (`dimension.rs:88-93`), so `onPlace` is a no-op there.
    let pos = BlockPos::new(2, 201, 0);
    let level = srv.server.overworld().id;
    beichen_world::LevelAccess::set_block(
        &mut srv.server.level_ctx(level),
        pos,
        named("minecraft:wet_sponge"),
        3,
    );
    assert_eq!(
        srv.server.overworld().world.block_state(pos).block().name(),
        "minecraft:wet_sponge",
        "no evaporation outside the nether"
    );
}

#[test]
fn dries_to_a_sponge_in_the_nether() {
    // The `test-crosslevel` fixture profile loads all three dimensions;
    // `the_nether` is `levels[1]` with `water_evaporates: true`
    // (`dimension.rs:122-127`).
    let mut srv =
        TestServer::with_profile_dir("test-crosslevel", fixtures_dir()).expect("boot nether");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    assert_eq!(srv.server.worlds.levels.len(), 3, "fixture must load 3 dimensions");
    let nether = LevelId(1);

    // Make the nether cells around (32, 201, 32) resident — a setblock in an
    // unloaded chunk silently misses.
    let pos = BlockPos::new(32, 201, 32);
    let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
    for dx in -1..=1 {
        for dz in -1..=1 {
            srv.server.level_mut(nether).world.request_load(ChunkPos::new(cp.x + dx, cp.z + dz));
        }
    }
    for _ in 0..200 {
        c.sync(&mut srv, 1);
        if srv.server.level(nether).world.chunks.contains_key(&cp) {
            break;
        }
    }
    assert!(
        srv.server.level(nether).world.chunks.contains_key(&cp),
        "the nether chunk never loaded"
    );

    // `WetSpongeBlock.onPlace` (`WetSpongeBlock`) via the real
    // `set_block` pipeline: the wet sponge dries to `minecraft:sponge`
    // (flag 3) and the trailing `SpongeBlock.onPlace` re-entry keeps it dry
    // (no water here).
    beichen_world::LevelAccess::set_block(
        &mut srv.server.level_ctx(nether),
        pos,
        named("minecraft:wet_sponge"),
        3,
    );
    assert_eq!(
        srv.server.level(nether).world.block_state(pos).block().name(),
        "minecraft:sponge",
        "the wet sponge dried on placement in the nether"
    );
}
