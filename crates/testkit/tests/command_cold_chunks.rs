//! Commands on a cold (ungenerated, unloaded) chunk: vanilla runs its block reads and writes through
//! `level.getBlockState`/`setBlock`, each a blocking `getChunk` on the command's tick
//! (`Level` → `ChunkSource.getChunk(x, z, ChunkStatus.FULL, true)`),
//! while the argument positions themselves go through `BlockPosArgument.getLoadedBlockPos`
//! (`BlockPosArgument`) — a residency refusal,
//! never a load, with `argument.pos.outofworld` for a loaded position outside the build height or the
//! ±30,000,000 horizontal bounds (`Level`). These tests pin which
//! commands refuse a cold chunk, which ones load it synchronously, and which never consult the chunk.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    srv
}

fn at(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

/// `/fill` — `fillBlocks` iterates every cell through `level.getBlockState`/`place`
/// (`FillCommand`) with no chunk check past the two typed
/// corners: a cold interior chunk is generated on the command's tick and written, as vanilla's own
/// reads do (`FillCommand` checks `from`/`to` only).
#[test]
fn fill_with_loaded_corners_writes_through_cold_interior_chunks() {
    let mut srv = boot();

    // Chunks (50, 50) and (51, 51) cold; only the two corner chunks of the box are forced resident.
    assert_eq!(srv.cmd("execute if loaded 816 64 816"), "Test failed");
    srv.cmd("forceload add 800 800");
    srv.cmd("forceload add 831 831");

    // The box corners sit in chunks (50, 50) and (51, 51); the interior crosses the cold (50, 51) and (51, 50).
    // High above the surface so the real terrain cannot intersect the box: all 3072 writes must land.
    let out = srv.cmd("fill 800 200 800 831 202 831 minecraft:stone");
    assert!(out.starts_with("Successfully filled 3072 block(s)"), "{out}");
    // Interior cells of chunks the fill generated on its own tick are stone, not the pre-fix air.
    assert_eq!(srv.block_name(at(824, 201, 808)), "minecraft:stone", "interior (50, 51)");
    assert_eq!(srv.block_name(at(808, 201, 824)), "minecraft:stone", "interior (51, 50)");
    assert_eq!(srv.block_name(at(815, 200, 815)), "minecraft:stone", "centre of the box");

    // `forceload remove` keeps the test world as it booted.
    srv.cmd("forceload remove 800 800 831 831");
}

/// `/fill` — `getLoadedBlockPos` refuses a typed corner in no loaded chunk with the exact vanilla
/// message (`argument.pos.unloaded`), before any interior work.
#[test]
fn fill_refuses_a_cold_corner_with_the_vanilla_unloaded_message() {
    let mut srv = boot();
    assert_eq!(srv.cmd("fill 800 60 800 831 62 831 minecraft:stone"), "That position is not loaded");
    assert_eq!(srv.cmd("fill 1000000 60 1000000 1000001 60 1000001 minecraft:stone"), "That position is not loaded");
}

/// `/setblock` — `getLoadedBlockPos` (`SetBlockCommand`) refuses unloaded, then out-of-world
/// (`argument.pos.outofworld` is checked only after the chunk check, `BlockPosArgument`).
#[test]
fn setblock_refuses_unloaded_and_out_of_world_with_the_vanilla_messages() {
    let mut srv = boot();
    // Cold chunk: "That position is not loaded".
    assert_eq!(srv.cmd("setblock 800 201 800 minecraft:stone"), "That position is not loaded");
    // The platform chunk is resident, so a y above the build height is "That position is out of this world!".
    assert_eq!(srv.cmd("setblock 0 400 0 minecraft:stone"), "That position is out of this world!");
    assert_eq!(srv.cmd("setblock 0 -100 0 minecraft:stone"), "That position is out of this world!");
    // The same for a horizontal position past ±30,000,000 in a loaded-looking spot: the cold-chunk
    // refusal comes first, so use a platform x/z within bounds and prove the cold message wins there.
    assert_eq!(srv.cmd("setblock 30000001 201 0 minecraft:stone"), "That position is not loaded");
}

/// `/clone` — `hasChunksAt(startPos, endPos)` / `hasChunksAt(destPos, destEndPos)`
/// (`CloneCommands`, `LevelReader`)
/// requires EVERY chunk column of the span, not just the corners: a cold interior chunk refuses the clone.
#[test]
fn clone_refuses_when_an_interior_chunk_of_the_span_is_cold() {
    let mut srv = boot();

    // Corner chunks (50, 50) and (51, 51) resident; the interior (50, 51) and (51, 50) stay cold.
    srv.cmd("forceload add 800 800");
    srv.cmd("forceload add 831 831");
    // The destination is fully loaded on the platform.
    let out = srv.cmd("clone 800 200 800 831 200 831 0 210 0");
    assert_eq!(out, "That position is not loaded");

    // With the interior forced too, the same clone runs.
    srv.cmd("forceload add 800 800 831 831");
    srv.cmd("setblock 810 200 810 minecraft:gold_block");
    let out = srv.cmd("clone 800 200 800 831 200 831 0 210 0");
    assert!(out.starts_with("Successfully cloned"), "{out}");
    assert_eq!(srv.block_name(at(10, 210, 10)), "minecraft:gold_block");
    srv.cmd("forceload remove 800 800 831 831");
}

/// `/summon` into an unloaded chunk — `createEntity` checks `Level.isInSpawnableBounds`, never the chunk
/// (`SummonCommand`): the summon succeeds, and only an
/// out-of-spawnable-bounds position is `commands.summon.invalidPosition`.
#[test]
fn summon_into_a_cold_chunk_succeeds_but_out_of_bounds_is_refused() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if loaded 800 64 800"), "Test failed");
    let out = srv.cmd("summon minecraft:zombie 800 64 800");
    assert!(out.starts_with("Summoned"), "{out}");
    // `Level.isInSpawnableBounds`: y past ±20,000,000 or x/z past ±30,000,000 is invalid
    // (`Level`).
    assert_eq!(srv.cmd("summon minecraft:zombie 0 20000000 0"), "Invalid position for summon");
    assert_eq!(srv.cmd("summon minecraft:zombie 30000000 64 0"), "Invalid position for summon");
}

/// `/setworldspawn` — `getSpawnablePos` (`SetWorldSpawnCommand`)
/// never consults the chunk: a cold position is accepted.
#[test]
fn setworldspawn_accepts_a_cold_position() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if loaded 800 64 800"), "Test failed");
    let out = srv.cmd("setworldspawn 800 64 800");
    assert!(out.starts_with("Set the world spawn point to 800, 64, 800"), "{out}");
    // Restore the boot spawn for the rest of the suite sharing nothing: the test world is per-test, so
    // there is nothing to restore — the assertion above is the whole contract.
}

/// `/fill` — vanilla's `keep` mode reads every cell (`FillCommand`); on cold interior chunks the
/// reads are the same blocking loads, and cells above the generated surface read air and are filled.
#[test]
fn fill_keep_reads_the_generated_terrain_through_cold_interior() {
    let mut srv = boot();
    // Corner chunks (50, 50) and (51, 51) resident; the interior (50, 51), (51, 50) cold.
    srv.cmd("forceload add 800 800");
    srv.cmd("forceload add 831 831");
    // A high box over real terrain: every cell is air, so `keep` fills all of it once the interior chunks
    // load (before the fix the count still read full — `keep` read cold chunks as air — but the writes
    // silently failed, leaving air).
    let out = srv.cmd("fill 800 300 800 831 302 831 minecraft:stone keep");
    assert!(out.starts_with("Successfully filled 3072 block(s)"), "{out}");
    assert_eq!(srv.block_name(at(824, 301, 808)), "minecraft:stone", "interior write landed");
    srv.cmd("forceload remove 800 800 831 831");
}
