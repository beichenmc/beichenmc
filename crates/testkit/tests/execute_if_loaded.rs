//! `execute if|unless loaded <pos>` (`ExecuteCommand`, `isChunkLoaded`): the chunk
//! holding the position must be resident at `FullChunkStatus.ENTITY_TICKING` with its entities loaded. A position in no
//! loaded chunk is a false condition, not an error, because `BlockPosArgument.getBlockPos` does not check the chunk.

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "LoadedCondAlex";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn if_loaded_passes_in_the_pinned_platform_chunk() {
    let (mut srv, _c) = boot();
    // The platform chunks are pinned (`setup_platform`, vanilla `/forceload`), so their status is ENTITY_TICKING.
    assert_eq!(srv.cmd("execute if loaded 0 201 0"), "Test passed");
}

#[test]
fn loaded_is_false_outside_every_loaded_chunk_without_an_error() {
    let (mut srv, _c) = boot();
    // No chunk exists at x = 1000000: `chunk == null` makes `isChunkLoaded` false, so `if` fails and `unless` passes.
    assert_eq!(srv.cmd("execute if loaded 1000000 201 1000000"), "Test failed");
    assert_eq!(srv.cmd("execute unless loaded 1000000 201 1000000"), "Test passed");
}

/// `ServerLevel.setChunkForced` (`ServerLevel`) ends a fresh force-load in `getChunk`, so the chunk is
/// resident when `forceload add` replies. The next command of the same tick (the UHC Nether room's `fill` after its
/// `forceload add`, `packet_diff.js` `uhcNetherRoom`) must not see "That position is not loaded".
#[test]
fn forceload_add_has_the_chunk_resident_before_the_next_command() {
    let (mut srv, _c) = boot();
    // Chunk (50, 50) is far from the platform and not loaded yet.
    assert_eq!(srv.cmd("execute if loaded 800 201 800"), "Test failed");
    srv.cmd("forceload add 800 800");
    // `BlockPosArgument.getLoadedBlockPos` (residency, `check_loaded`), not the ENTITY_TICKING status `execute if loaded` reads.
    let set = srv.cmd("setblock 800 201 800 minecraft:stone");
    assert!(set.contains("Changed the block at 800, 201, 800"), "setblock after forceload: {set}");
}
