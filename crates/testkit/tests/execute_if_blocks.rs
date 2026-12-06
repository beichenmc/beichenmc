//! `execute if|unless blocks <start> <end> <destination> <all|masked>` (`ExecuteCommand`): the box
//! between the corners is compared cell by cell with the same-sized box at the destination; the pass and fail
//! replies are the `createNumericConditionalHandler` keys, and an over-large box is refused.

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv
}

/// Source row (10,201,10)..(11,201,10): gold, air. Destination (12,201,20)..(13,201,20) starts the same.
fn same_regions(srv: &mut TestServer) {
    srv.cmd("setblock 10 201 10 minecraft:gold_block");
    srv.cmd("setblock 12 201 20 minecraft:gold_block");
}

#[test]
fn if_blocks_passes_with_the_matching_count_when_every_cell_matches() {
    let mut srv = boot();
    same_regions(&mut srv);
    // Both cells match (gold/gold, air/air): the pass reply carries the count (`checkIfRegions`).
    assert_eq!(
        srv.cmd("execute if blocks 10 201 10 11 201 10 12 201 20 all"),
        "Test passed. Count: 2"
    );
}

#[test]
fn if_blocks_fails_when_one_cell_differs() {
    let mut srv = boot();
    same_regions(&mut srv);
    srv.cmd("setblock 13 201 20 minecraft:stone");
    // The air source cell meets stone: no match, so the tail-less `if` is `conditional.fail`.
    assert_eq!(
        srv.cmd("execute if blocks 10 201 10 11 201 10 12 201 20 all"),
        "Test failed"
    );
}

#[test]
fn unless_blocks_reports_the_matching_count_when_the_regions_match() {
    let mut srv = boot();
    same_regions(&mut srv);
    // `checkUnlessRegions`: a present match is `ERROR_CONDITIONAL_FAILED_COUNT`.
    assert_eq!(
        srv.cmd("execute unless blocks 10 201 10 11 201 10 12 201 20 all"),
        "Test failed. Count: 2"
    );
    srv.cmd("setblock 12 201 20 minecraft:stone");
    assert_eq!(
        srv.cmd("execute unless blocks 10 201 10 11 201 10 12 201 20 all"),
        "Test passed"
    );
}

#[test]
fn masked_passes_over_air_sources() {
    let mut srv = boot();
    same_regions(&mut srv);
    // `masked` skips the air source cell (`!skipAir || !sourceBlock.is(AIR)`): one cell counted.
    assert_eq!(
        srv.cmd("execute if blocks 10 201 10 11 201 10 12 201 20 masked"),
        "Test passed. Count: 1"
    );
}

#[test]
fn an_area_over_the_cap_is_refused() {
    let mut srv = boot();
    // Both corners are loaded (`BlockPosArgument.getLoadedBlockPos`, checked before the area), and the box is
    // 16 x 16 x 261 = 66816 cells, over MAX_TEST_AREA = 32768 (ExecuteCommand).
    let out = srv.cmd("execute if blocks 0 -60 0 15 200 15 0 -60 0 all");
    assert_eq!(
        out,
        "Too many blocks in the specified area (maximum 32768, but specified 66816)"
    );
}

/// A generating boot: the default `vanilla` profile synthesizes an empty chunk for missing region data, so a cold
/// chunk is air there whether or not it is loaded; only the live generator makes the difference observable.
fn boot_generating() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla-generate").expect("boot vanilla-generate");
    srv.setup_platform();
    srv
}

/// The block a resident chunk holds at `x, -64, z`; `minecraft:air` for a chunk that is not resident
/// (`World::block_state` reads a missing chunk as air). The y = -64 layer of a generated overworld is bedrock.
fn floor_block(srv: &TestServer, x: i32, z: i32) -> &'static str {
    srv.block_name(mc_data::math::BlockPos::new(x, -64, z))
}

/// `forceload add <args>`, retried while the live generator is too slow for the command's own load guard (a
/// refused attempt changes nothing, so a retry is safe): the premises below need the chunks resident.
fn force(srv: &mut TestServer, args: &str) {
    let mut out = String::new();
    for _ in 0..6 {
        out = srv.cmd(&format!("forceload add {args}"));
        if out.starts_with("Marked") {
            return;
        }
    }
    panic!("forceload add {args} never succeeded: {out}");
}

/// `execute if blocks <args>`, retried while a chunk it generates misses the command's load guard (the chunks
/// that did load stay resident, so a retry only waits for the rest).
fn blocks(srv: &mut TestServer, args: &str) -> String {
    let mut out = String::new();
    for _ in 0..6 {
        out = srv.cmd(&format!("execute if blocks {args}"));
        if !out.contains("did not load within") {
            break;
        }
    }
    out
}

/// R6-28: `checkRegions` reads every cell through `level.getBlockState` (`ExecuteCommand`), a blocking
/// `getChunk(.., FULL, true)` (`Level`): a cold chunk is generated and read as terrain, not as air.
/// Only the three typed positions are residency-checked. The source row (0..95, -64, 0) crosses chunk 3, which is
/// cold (the platform and the forced end chunk 5 are the only resident ones, and a chunk beside a forced one
/// loads as halo, so chunk 3 is two chunks clear of both); the destination row (800..895, -64, 800) has its
/// matching chunk 53 forced. Generated bedrock equals bedrock in every pair, so vanilla says "Test passed. Count:
/// 96"; a port that reads the cold chunk as air sees bedrock against air at offsets 48..63 and says "Test failed".
#[test]
fn if_blocks_reads_cold_source_chunks_as_terrain_not_air() {
    let mut srv = boot_generating();
    force(&mut srv, "95 0");
    force(&mut srv, "800 800");
    force(&mut srv, "848 800");
    assert_eq!(floor_block(&srv, 56, 0), "minecraft:air", "premise: source chunk (3, 0) is cold");
    assert_eq!(floor_block(&srv, 856, 800), "minecraft:bedrock", "premise: destination chunk (53, 50) is resident");
    assert_eq!(blocks(&mut srv, "0 -64 0 95 -64 0 800 -64 800 all"), "Test passed. Count: 96");
    assert_eq!(floor_block(&srv, 56, 0), "minecraft:bedrock", "the read generated the cold chunk");
}

/// R6-28, destination side: the destination box `dest + (end - start)` crosses cold chunks past the typed
/// destination point. The source row (800..895, -64, 800) has both ends forced; the destination row (0..95, -64, 0)
/// starts on the platform and its chunk 5 (offsets 80..95, against the forced source chunk 55) is cold.
#[test]
fn if_blocks_reads_cold_destination_chunks_as_terrain_not_air() {
    let mut srv = boot_generating();
    force(&mut srv, "800 800");
    force(&mut srv, "895 800");
    assert_eq!(floor_block(&srv, 88, 0), "minecraft:air", "premise: destination chunk (5, 0) is cold");
    assert_eq!(floor_block(&srv, 888, 800), "minecraft:bedrock", "premise: source chunk (55, 50) is resident");
    assert_eq!(blocks(&mut srv, "800 -64 800 895 -64 800 0 -64 0 all"), "Test passed. Count: 96");
    assert_eq!(floor_block(&srv, 88, 0), "minecraft:bedrock", "the read generated the cold chunk");
}

/// Vanilla loads a chunk at the cell that reads it, not up front (`ExecuteCommand`): a `masked`
/// source of air never reads its destination, and the first differing cell ends the walk before the chunks past it
/// are touched. The destination row's chunks 52 and 53 stay cold in both walks.
#[test]
fn if_blocks_loads_chunks_only_where_a_cell_reads() {
    let mut srv = boot_generating();
    force(&mut srv, "0 0 95 0");
    force(&mut srv, "800 800");
    force(&mut srv, "895 800");
    assert_eq!(floor_block(&srv, 840, 800), "minecraft:air", "premise: chunk (52, 50) is cold");
    assert_eq!(floor_block(&srv, 856, 800), "minecraft:air", "premise: chunk (53, 50) is cold");
    // Air above the platform, `masked`: every source cell is skipped, so no destination cell is read.
    assert_eq!(blocks(&mut srv, "0 210 0 95 210 0 800 -64 800 masked"), "Test passed. Count: 0");
    assert_eq!(floor_block(&srv, 840, 800), "minecraft:air", "a masked air source reads nothing");
    // The first cell already differs (bedrock against air): the walk stops there.
    assert_eq!(blocks(&mut srv, "800 -64 800 895 -64 800 0 210 0 all"), "Test failed");
    assert_eq!(floor_block(&srv, 840, 800), "minecraft:air", "the walk ended at its first cell");
    assert_eq!(floor_block(&srv, 856, 800), "minecraft:air", "the walk ended at its first cell");
}
