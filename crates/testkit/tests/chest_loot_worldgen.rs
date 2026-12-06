//! End-to-end chest loot on a generated world (the W9 `vanilla-generate`
//! profile, seed 20260930): a real structure chest (a monster-room dungeon
//! chest on the live generator) rolls its pending `LootTable` on the first
//! open, and a restart never re-rolls it; an unopened chest keeps
//! `LootTable`/`LootTableSeed` across the same restart.
//!
//! Vanilla anchors: `RandomizableContainer.unpackLootTable`
//! (`RandomizableContainer`), `RandomizableContainerBlockEntity
//! .createMenu` (the `GENERATE_LOOT` key), `StructurePiece
//! .createChest`/`setLootBlockEntity` (`StructurePiece`),
//! `MonsterRoomFeature` (the dungeon chest's
//! `BuiltInLootTables.SIMPLE_DUNGEON`), `LevelChunk`'s block-entity save.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::items_nbt;
use mc_data::math::{BlockPos, ChunkPos};

const N: &str = "LootE2E";

/// A dir under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-chestloot-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `(pos, LootTable, LootTableSeed)` of every resident chest block entity
/// that still carries a pending loot table.
fn pending_chests(srv: &TestServer) -> Vec<(BlockPos, String, i64)> {
    let world = &srv.server.overworld().world;
    let mut out = Vec::new();
    for lc in world.chunks.values() {
        for (pos, tag) in &lc.chunk.block_entities {
            if world.block_state(*pos).block().name() != "minecraft:chest" {
                continue;
            }
            let Some((table, seed)) = items_nbt::pending_loot_table(tag) else {
                continue;
            };
            out.push((*pos, table, seed));
        }
    }
    out.sort_by_key(|(p, _, _)| (p.x, p.y, p.z));
    out
}

/// Request a square of chunks around spawn and tick until resident. Worldgen
/// in a debug build is slow, so (like the W9 `chunkgen` acceptance test) the
/// bound is wall-clock, not the 2000-tick `ensure_chunks` budget. The square
/// is held for the rest of the test (`spawn_hold`) so a generated chunk is
/// not evicted by the 200-tick unviewed sweep between generation, the scan
/// and the save.
fn generate_square(srv: &mut TestServer, radius: i32) -> Vec<ChunkPos> {
    let want: Vec<ChunkPos> = (-radius..=radius)
        .flat_map(|dx| (-radius..=radius).map(move |dz| ChunkPos::new(dx, dz)))
        .collect();
    srv.server.overworld_mut().world.set_spawn_hold(want.clone());
    for pos in &want {
        srv.server.overworld_mut().world.request_load(*pos);
    }
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut last_report = Instant::now();
    loop {
        let missing = want
            .iter()
            .filter(|p| !srv.server.overworld().world.chunks.contains_key(p))
            .count();
        if missing == 0 {
            return want;
        }
        if last_report.elapsed() >= Duration::from_secs(10) {
            last_report = Instant::now();
            let generator = srv.server.overworld().world.generator.as_ref().expect("generator");
            eprintln!(
                "[chestloot] generating: {}/{} resident, {} pending, {} generated, {} failed",
                want.len() - missing,
                want.len(),
                generator.pending(),
                generator.generated.load(std::sync::atomic::Ordering::Relaxed),
                generator.failed.load(std::sync::atomic::Ordering::Relaxed),
            );
        }
        assert!(
            Instant::now() < deadline,
            "chunk generation timed out with {missing}/{} chunks still missing",
            want.len()
        );
        srv.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Generate the spawn area outwards until at least `want` pending chests are
/// resident (dungeon chests are cave features, so they need real generation).
fn chests_near(srv: &mut TestServer, want: usize) -> Vec<(BlockPos, String, i64)> {
    let mut found = Vec::new();
    for radius in 1..=5 {
        generate_square(srv, radius);
        found = pending_chests(srv);
        eprintln!(
            "[chestloot] radius {radius}: {} resident chunks, {} pending chests: {:?}",
            srv.server.overworld().world.chunks.len(),
            found.len(),
            found.iter().map(|(p, t, _)| (*p, t.clone())).collect::<Vec<_>>()
        );
        if found.len() >= want {
            break;
        }
    }
    assert!(
        found.len() >= want,
        "the live generator produced {} pending dungeon chests near spawn, wanted {want}",
        found.len()
    );
    found
}

/// A spot the player can stand in to reach `chest`: the block above it when
/// the room is open, otherwise a free horizontal neighbour. Returns the
/// clicked face (`Direction` id) and positions the player.
fn stand_near(srv: &mut TestServer, c: &mut FakeClient, chest: BlockPos) -> u8 {
    let world = &srv.server.overworld().world;
    // `(offset, face)`: face 1 = up, 5 = east, 4 = west, 3 = south, 2 = north.
    for (dx, dy, dz, face) in [(0, 1, 0, 1), (1, 0, 0, 5), (-1, 0, 0, 4), (0, 0, 1, 3), (0, 0, -1, 2)] {
        let p = BlockPos::new(chest.x + dx, chest.y + dy, chest.z + dz);
        let below = BlockPos::new(p.x, p.y - 1, p.z);
        if world.block_state(p).is_air()
            && world.block_state(BlockPos::new(p.x, p.y + 1, p.z)).is_air()
            && !world.block_state(below).is_air()
        {
            srv.tp(N, p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5);
            c.sync(srv, 4);
            return face;
        }
    }
    panic!("no standing spot beside the dungeon chest at {chest:?}");
}

/// `(item name, count)` of the non-empty stacks in a block entity.
fn be_contents(tag: &mc_nbt::Compound) -> Vec<(String, i32)> {
    items_nbt::items_from_be(tag, 27)
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| (s.item.name().to_string(), s.count))
        .collect()
}

#[test]
#[ignore = "worldgen-heavy: run with --release --ignored (debug worldgen is ~8x slower; the default suite skips it, like tests/chunkgen.rs)"]
fn a_worldgen_chest_rolls_once_and_never_rerolls_across_a_restart() {
    let dir = TempDir::new("restart");
    let (chest, table, seed, unopened, unopened_table, unopened_seed, rolled) = {
        let mut srv = TestServer::with_profile_over_world("vanilla-generate", dir.path())
            .expect("boot vanilla-generate");
        // Two pending chests: one to open, one to leave untouched across the
        // restart.
        let chests = chests_near(&mut srv, 2);
        let (chest, table, seed) = chests[0].clone();
        let (unopened, unopened_table, unopened_seed) = chests[1].clone();
        assert_ne!(chest, unopened, "two distinct chests");

        let mut c = FakeClient::connect(&mut srv, N);
        // The join queues the spawn view and replaces the hold; keep both loot
        // chunks resident through the save (`spawn_hold`).
        srv.server.overworld_mut().world.set_spawn_hold(vec![
            ChunkPos::new(chest.x >> 4, chest.z >> 4),
            ChunkPos::new(unopened.x >> 4, unopened.z >> 4),
        ]);
        // A dungeon is dark and hostile; creative keeps the test about loot.
        srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
        c.sync(&mut srv, 2);

        // The unopened chest is untouched: table + seed are still on the BE.
        {
            let be = srv
                .server
                .overworld()
                .world
                .block_entity(unopened)
                .expect("the unopened chest's block entity");
            assert_eq!(
                items_nbt::pending_loot_table(be),
                Some((unopened_table.clone(), unopened_seed)),
                "worldgen stored the pending table on the block entity"
            );
            assert!(
                be_contents(be).is_empty(),
                "an unopened loot chest has no items yet"
            );
        }

        // Open the real dungeon chest through the block-use path.
        let face = stand_near(&mut srv, &mut c, chest);
        c.place(&mut srv, chest, face);
        c.sync(&mut srv, 2);
        assert!(srv.player(N).open_menu.is_some(), "the dungeon chest opens a menu");
        assert_ne!(c.open_id, 0, "the client saw the open_screen");

        let be = srv
            .server
            .overworld()
            .world
            .block_entity(chest)
            .cloned()
            .expect("the chest's block entity");
        assert_eq!(
            items_nbt::pending_loot_table(&be),
            None,
            "the first open consumed the pending table"
        );
        let rolled = be_contents(&be);
        assert!(
            !rolled.is_empty(),
            "the dungeon table rolled at least one stack into {chest:?}"
        );
        // The menu's 27 container slots mirror the rolled block entity.
        let items = items_nbt::items_from_be(&be, 27);
        for (slot, stack) in items.iter().enumerate() {
            assert_eq!(
                c.open_slot_name(slot).map(str::to_string),
                (!stack.is_empty()).then(|| stack.item.name().to_string()),
                "menu slot {slot} mirrors the rolled chest"
            );
        }

        c.close_menu(&mut srv);
        c.sync(&mut srv, 2);
        srv.server.save_all();
        (chest, table, seed, unopened, unopened_table, unopened_seed, rolled)
    };

    // --- restart over the same directory ---------------------------------
    let mut srv = TestServer::with_profile_over_world("vanilla-generate", dir.path())
        .expect("reboot vanilla-generate");

    // The opened chest: the table is gone, the exact rolled stacks return.
    srv.ensure_chunks(chest, 0);
    let be = srv
        .server
        .overworld()
        .world
        .block_entity(chest)
        .expect("the opened chest survives the restart");
    assert_eq!(
        items_nbt::pending_loot_table(be),
        None,
        "a looted chest never regains LootTable {table:?} (seed {seed}) after a restart"
    );
    assert_eq!(
        be_contents(be),
        rolled,
        "the rolled contents survive the restart unchanged (no re-roll)"
    );

    // The unopened chest: LootTable + LootTableSeed round-trip verbatim.
    srv.ensure_chunks(unopened, 0);
    let be = srv
        .server
        .overworld()
        .world
        .block_entity(unopened)
        .expect("the unopened chest survives the restart");
    assert_eq!(
        items_nbt::pending_loot_table(be),
        Some((unopened_table, unopened_seed)),
        "an unopened chest keeps its LootTable across a restart"
    );
    assert!(
        be_contents(be).is_empty(),
        "an unopened chest still holds no items after the restart"
    );
}
