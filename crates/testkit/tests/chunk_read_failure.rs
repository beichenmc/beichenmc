//! M3: a chunk whose region entry does not decode is generated in place of the unreadable copy (`World::on_io_resp`, the
//! generator branch), and its damaged entry stays on disk until the generated chunk is complete. Before the fix the failed read
//! installed an empty chunk (void), which the next save wrote over the damaged entry.
//!
//! The payload of one chunk in region (0,0) is overwritten on disk, its header kept, so the read succeeds and decoding fails.
//! Region (0,0) is open in the server; the damage is read back fresh when the chunk is requested.

use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, ChunkPos};

const SECTOR_BYTES: usize = 4096;

/// A chunk in the region's upper-right quadrant (far from spawn, not loaded at boot) whose header entry is set: its position,
/// its header index, and the entry's (sector, count).
fn pick_stored_chunk(region: &[u8]) -> (ChunkPos, usize, usize, usize) {
    for lz in 16..32usize {
        for lx in 16..32usize {
            let idx = lx + lz * 32;
            let entry = u32::from_be_bytes(region[idx * 4..idx * 4 + 4].try_into().unwrap());
            if entry != 0 {
                let pos = ChunkPos::new(lx as i32, lz as i32);
                return (pos, idx, (entry >> 8) as usize, (entry & 0xff) as usize);
            }
        }
    }
    panic!("region (0,0) stores no chunk in its upper-right quadrant");
}

fn header_entry(region: &[u8], idx: usize) -> u32 {
    u32::from_be_bytes(region[idx * 4..idx * 4 + 4].try_into().unwrap())
}

#[test]
fn a_chunk_whose_read_fails_is_generated_and_its_damaged_entry_is_kept_until_then() {
    let profiles = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-regen-missing", profiles).expect("boot");
    let region_path = srv.server.overworld().world.dir.join("dimensions/minecraft/overworld/region/r.0.0.mca");

    // Overwrite the chunk's compressed payload (after the 4-byte length and 1-byte compression type) with bytes that do not
    // inflate. The length and the header entry are kept, so the region read succeeds and the decode fails.
    let mut region = std::fs::read(&region_path).expect("read region (0,0)");
    let (pos, idx, sector, count) = pick_stored_chunk(&region);
    let entry_before = header_entry(&region, idx);
    let start = sector * SECTOR_BYTES;
    let end = (sector + count) * SECTOR_BYTES;
    let length = u32::from_be_bytes(region[start..start + 4].try_into().unwrap()) as usize;
    assert!(length > 1 && start + 4 + length <= end, "the entry is well formed");
    region[start + 5..start + 4 + length].fill(0xff);
    std::fs::write(&region_path, &region).unwrap();
    let damaged = region[start..end].to_vec();

    // Load the chunk: the region read answers the damaged payload, and the generator takes its place.
    let at = BlockPos::new(pos.x * 16 + 8, 64, pos.z * 16 + 8);
    srv.ensure_chunks(at, 0);

    // Generated, not void: the bottom layer of the overworld is bedrock in every column.
    for x in 0..16 {
        for z in 0..16 {
            let block = BlockPos::new(pos.x * 16 + x, -64, pos.z * 16 + z);
            assert_eq!(srv.block_name(block), "minecraft:bedrock", "{block:?} is generated bedrock, not void");
        }
    }

    // The damaged entry is still on disk: nothing has saved the chunk over it.
    let now = std::fs::read(&region_path).unwrap();
    assert_eq!(&now[start..end], &damaged[..], "the damaged entry is not overwritten before the chunk is generated");
    assert_eq!(header_entry(&now, idx), entry_before, "its header entry is unchanged");

    // Once the generated chunk is in the world, a save writes it: the entry is rewritten in place or moved.
    srv.cmd("save-all flush");
    beichen_world::fswriter::drain();
    let repaired = std::fs::read(&region_path).unwrap();
    assert!(
        header_entry(&repaired, idx) != entry_before || repaired[start..end] != damaged[..],
        "the generated chunk replaces the damaged entry on save"
    );
}
