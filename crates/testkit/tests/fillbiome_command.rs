//! `/fillbiome` through the server (`FillBiomeCommand`): the
//! quantized box, the `replace <filter>` biome set, the
//! `max_block_modifications` volume cap and the `ChunksBiomes` resend.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const ALEX: &str = "BiomeAlex";

fn at(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

/// The synced biome id at a position (server-authoritative).
fn biome(srv: &TestServer, pos: BlockPos) -> u16 {
    srv.server
        .overworld()
        .world
        .biome_at(pos)
        .unwrap_or_else(|| panic!("no biome at {pos:?}"))
}

#[test]
fn fillbiome_sets_the_quantized_box() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    let plains = mc_data::synced::biome_id("minecraft:plains").expect("plains");
    let desert = mc_data::synced::biome_id("minecraft:desert").expect("desert");
    let pos = at(0, 200, 0);
    let adjacent_before = biome(&srv, at(1, 200, 0));

    // `fillbiome …` — MC 26.4 fills block-accurately (`commands.fillbiome.success.count`).
    let out = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:desert");
    assert!(out.contains("1 biome entry/entries set between"), "{out}");
    assert_eq!(biome(&srv, pos), desert);
    // Adjacent block inside the same 4×4×4 cell stays untouched in 26.4.
    assert_eq!(biome(&srv, at(1, 200, 0)), adjacent_before);

    // The clients tracking the chunk got the `ChunksBiomes` resend
    // (`ChunkMap.resendBiomesForChunks`, `FillBiomeCommand`).
    c.sync(&mut srv, 2);
    let packets: Vec<wp::ChunksBiomes> = c.all::<wp::ChunksBiomes>();
    assert_eq!(packets.len(), 1, "{packets:?}");
    assert_eq!(packets[0].chunks[0].x, 0);
    assert_eq!(packets[0].chunks[0].z, 0);
    assert!(!packets[0].chunks[0].buffer.is_empty());

    // `replace <biome>` — a non-matching filter leaves the cell alone.
    let out = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:plains replace minecraft:desert");
    assert!(out.contains("1 biome entry/entries set"), "{out}");
    assert_eq!(biome(&srv, pos), plains);

    // A matching filter converts.
    srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:desert");
    let out = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:plains replace minecraft:desert");
    assert!(out.contains("1 biome entry/entries set"), "{out}");
    assert_eq!(biome(&srv, pos), plains);

    // A `#tag` filter resolves through the biome tag table.
    let out = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:desert replace #minecraft:is_overworld");
    assert!(!out.contains("Unknown"), "{out}");
    assert_eq!(biome(&srv, pos), desert);
}

#[test]
fn the_gamerule_caps_the_volume_and_unknown_biomes_are_refused() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();

    let out = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:not_a_biome");
    assert!(out.contains("minecraft:worldgen/biome"), "{out}");

    let out = srv.cmd("gamerule max_block_modifications 4");
    assert!(out.contains("max_block_modifications"), "{out}");
    // Box 0..=8 along X spans 9 blocks, exceeding the 4-block cap.
    let out = srv.cmd("fillbiome 0 200 0 8 200 0 minecraft:desert");
    assert!(
        out.contains("Too many blocks in the specified volume"),
        "{out}"
    );
    // Inside the cap the same box passes.
    let out = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:desert");
    assert!(out.contains("biome entry/entries set"), "{out}");
}

/// `FillBiomeCommand`: a cell counts only when its biome differs from the target, and a fill
/// that changes no cell is `ERROR_NO_BIOMES_SET` (`commands.fillbiome.no_changes`), with no resend.
#[test]
fn a_fill_that_changes_no_biome_is_an_error() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let desert = mc_data::synced::biome_id("minecraft:desert").expect("desert");
    let first = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:desert");
    assert!(first.contains("1 biome entry/entries set"), "{first}");
    assert_eq!(biome(&srv, at(0, 200, 0)), desert);
    // Already desert: the cell does not count, so the reply is the error, not `0 entries set`.
    let again = srv.cmd("fillbiome 0 200 0 0 200 0 minecraft:desert");
    assert!(again.contains("No biome entries were changed"), "{again}");
    assert!(!again.contains("0 biome entry"), "{again}");
}
