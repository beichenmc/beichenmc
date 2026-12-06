//! POI persistence acceptance (M6): the `PoiManager` region-file round trip
//! and the nether-portal pair built in one session still linking after a
//! restart.
//!
//! Vanilla anchors: `SectionStorage.writeChunk`/`unpackChunk` (the
//! `poi/r.x.z.mca` document: `DataVersion` + `Sections` → `{Valid, Records}`,
//! `SectionStorage`), `PoiRecord.Packed` codec
//! (`PoiRecord`), `PortalForcer.findClosestPortalPosition`
//! (`PortalForcer`).

use std::path::{Path, PathBuf};

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;

const N: &str = "PoiA";
const NETHER: LevelId = LevelId(1);

/// A dir under the system temp dir, removed on drop (same shape as the
/// entity-persistence harness).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-poi-{}-{}-{tag}",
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

fn player<'a>(s: &'a beichen_server::Server, name: &str) -> &'a beichen_player::Player {
    s.players.players
        .values()
        .find(|p| p.identity.name == name)
        .unwrap_or_else(|| panic!("no player {name}"))
}

/// `PoiManager` round trip through `poi/r.x.z.mca`: records (type, position,
/// free tickets) come back on a fresh manager over the same directory.
#[test]
fn poi_manager_round_trips_through_region_file() {
    let dir = TempDir::new("roundtrip");
    let range = HeightRange::OVERWORLD;
    let portal = beichen_world::poi::poi_type("minecraft:nether_portal").expect("portal poi");
    let librarian = beichen_world::poi::poi_type("minecraft:librarian").expect("librarian poi");
    let portal_pos = BlockPos::new(4, 70, 4);
    let lectern_pos = BlockPos::new(20, 65, -8);

    {
        let mut poi = beichen_world::poi::PoiManager::new(dir.path(), range);
        assert!(poi.add(portal_pos, portal), "portal record added");
        assert!(poi.add(lectern_pos, librarian), "lectern record added");
        // Take the single librarian ticket so the persisted `free_tickets`
        // value (0) is distinguishable from the max (1).
        let taken = poi.take(
            |t| t.name == "minecraft:librarian",
            |_, _| true,
            lectern_pos,
            8,
        );
        assert_eq!(taken, Some(lectern_pos), "ticket taken");
        // `PoiManager.take` acquires on the record; the next take finds none.
        assert_eq!(
            poi.take(|t| t.name == "minecraft:librarian", |_, _| true, lectern_pos, 8),
            None,
            "librarian is occupied"
        );
        poi.flush_all();
    }

    assert!(
        dir.path().join("poi").join("r.0.0.mca").is_file(),
        "poi region file written: {:?}",
        dir.path().join("poi")
    );

    let mut poi = beichen_world::poi::PoiManager::new(dir.path(), range);
    assert_eq!(
        poi.get_type(portal_pos).map(|t| t.name),
        Some("minecraft:nether_portal"),
        "portal record survives reopen"
    );
    assert_eq!(
        poi.get_type(lectern_pos).map(|t| t.name),
        Some("minecraft:librarian"),
        "lectern record survives reopen"
    );
    // The persisted ticket count: occupied → no space → take finds nothing,
    // release re-opens the single ticket.
    assert_eq!(
        poi.take(|t| t.name == "minecraft:librarian", |_, _| true, lectern_pos, 8),
        None,
        "persisted free_tickets:0 keeps the POI occupied"
    );
    assert!(poi.release(lectern_pos), "release re-opens the ticket");
    assert_eq!(
        poi.take(|t| t.name == "minecraft:librarian", |_, _| true, lectern_pos, 8),
        Some(lectern_pos),
        "released ticket is takeable"
    );
    // Range queries see the records (`findClosest` over the square).
    assert_eq!(
        poi.find_closest(
            |t| t.name == "minecraft:nether_portal",
            BlockPos::new(0, 70, 0),
            40,
            beichen_world::poi::Occupancy::Any,
        ),
        Some(portal_pos)
    );
}

/// The acceptance case: a lit overworld frame is built, a player travels
/// through it (the forcer CREATES the nether side), `save_all` + restart, and
/// the pair still links — the forcer finds the same nether portal from the
/// persisted `poi/` files, and a second trip lands at the same nether cell.
#[test]
fn nether_portal_pair_still_links_after_restart() {
    let dir = TempDir::new("portal");
    let world_dir = dir.path().to_path_buf();
    let entry = BlockPos::new(1001, 202, 1000);

    // ---- session 1: build the pair, record it, save + stop
    let (cells, arrival) = {
        let mut srv = TestServer::over_world(world_dir.clone()).expect("boot");
        assert_eq!(srv.server.worlds.levels.len(), 3, "vanilla loads 3 dimensions");
        srv.setup_platform();
        let mut c = FakeClient::connect(&mut srv, N);
        srv.cmd(&format!("gamemode creative {N}"));
        srv.cmd("gamerule players_nether_portal_creative_delay 0");
        c.sync(&mut srv, 4);

        srv.ensure_chunks(BlockPos::new(1000, 200, 1000), 1);
        for cmd in [
            "fill 997 200 997 1006 200 1006 minecraft:stone",
            "fill 997 201 997 1006 215 1006 minecraft:air",
            "fill 1000 201 1000 1003 201 1000 minecraft:obsidian",
            "fill 1000 205 1000 1003 205 1000 minecraft:obsidian",
            "fill 1000 202 1000 1000 204 1000 minecraft:obsidian",
            "fill 1003 202 1000 1003 204 1000 minecraft:obsidian",
            "fill 1001 202 1000 1002 204 1000 minecraft:air",
            "setblock 1001 202 1000 minecraft:fire",
        ] {
            srv.cmd(&format!("execute in minecraft:overworld run {cmd}"));
        }
        srv.tick_n(5);
        assert_eq!(
            srv.server
                .overworld()
                .world
                .block_state(entry)
                .block()
                .name(),
            "minecraft:nether_portal",
            "frame lights"
        );

        // Nether pocket normalization (the same shape the portal-forcer test
        // uses): force-load, wait resident, carve a clean pocket.
        srv.cmd("execute in minecraft:the_nether run forceload add 85 85 165 165");
        srv.tick_until("nether pocket chunks resident", beichen_testkit::IO_WAIT_TICKS, |s| {
            let w = &s.level(NETHER).world;
            (100..=140).step_by(16).all(|x| {
                (100..=140)
                    .step_by(16)
                    .all(|z| w.chunks.contains_key(&ChunkPos::new(x >> 4, z >> 4)))
            })
        });
        for cmd in [
            "fill 109 1 109 141 29 141 minecraft:stone",
            "fill 109 30 109 141 54 141 minecraft:stone",
            "fill 109 55 109 141 79 141 minecraft:stone",
            "fill 109 80 109 141 98 141 minecraft:stone",
            "fill 109 99 109 141 99 141 minecraft:stone",
            "fill 109 100 109 141 113 141 minecraft:air",
            "fill 109 114 109 141 126 141 minecraft:air",
            "fill 109 127 109 141 127 141 minecraft:bedrock",
        ] {
            let out = srv.cmd(&format!("execute in minecraft:the_nether run {cmd}"));
            assert!(out.contains("filled"), "terrain fill must land: {cmd} -> {out}");
        }

        srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
        c.until_server(&mut srv, "arrive in the nether", 400, |s| {
            player(s, N).level == NETHER
        });
        srv.tick_n(2);

        // The created portal cell + the arrival position.
        let p = srv.player(N).pos;
        let (px, py, pz) = (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
        // Every portal cell of the created frame (the forcer's `min` picks
        // the cell closest to the scaled exit pos by `(distSqr, y)`, so the
        // assertion is "one of the frame's cells", not a fixed corner).
        let mut cells = Vec::new();
        for dx in -5..=5 {
            for dy in -3..=3 {
                for dz in -5..=5 {
                    if srv
                        .server
                        .level(NETHER)
                        .world
                        .block_state(BlockPos::new(px + dx, py + dy, pz + dz))
                        .block()
                        .name()
                        == "minecraft:nether_portal"
                    {
                        cells.push(BlockPos::new(px + dx, py + dy, pz + dz));
                    }
                }
            }
        }
        assert!(!cells.is_empty(), "nether portal created");
        let cell = cells[0];
        // Both sides carry a `nether_portal` POI record before the save.
        assert!(
            srv.server
                .overworld_mut()
                .poi
                .exists(entry, |t| t.name == "minecraft:nether_portal"),
            "overworld portal POI recorded"
        );
        assert!(
            srv.server
                .level_mut(NETHER)
                .poi
                .exists(cell, |t| t.name == "minecraft:nether_portal"),
            "nether portal POI recorded"
        );

        // `MinecraftServer.stopServer` — chunk + POI region files flushed.
        srv.server.save_all();
        let arrival = (p.x, p.y, p.z);
        drop(srv);
        (cells, arrival)
    };

    // The nether POI region file exists on disk (sub-dimension layout).
    let nether_poi = world_dir.join("dimensions/minecraft/the_nether/poi");
    assert!(
        nether_poi.join("r.0.0.mca").is_file() || nether_poi.join("r.3.3.mca").is_file(),
        "nether poi region file written: {nether_poi:?}"
    );

    // ---- session 2: reboot; the pair is found from the persisted POI data
    let mut srv = TestServer::over_world(world_dir.clone()).expect("reboot");

    // (a) A fresh manager over the same dir returns the records (this is the
    //     path `ensureLoadedAndValid` takes before the forcer's query).
    let scaled = BlockPos::new(entry.x.div_euclid(8), entry.y, entry.z.div_euclid(8));
    // The square's sections that hold no POI are absent, so vanilla loads each stored chunk once
    // (`getChunk(.., EMPTY)`): the server's IO has to answer before the square settles.
    let mut ready = false;
    for _ in 0..beichen_testkit::IO_WAIT_TICKS {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let l = srv.server.level_mut(NETHER);
        if l.poi.ensure_loaded_and_valid(&mut l.world, scaled, 16) {
            ready = true;
            break;
        }
    }
    assert!(ready, "the persisted square settles");
    let found = {
        let l = srv.server.level_mut(NETHER);
        beichen_world::portal::forcer::find_closest_portal_position(
            &mut l.poi,
            &l.border,
            scaled,
            16,
            // "not resident": the record itself is trusted, exactly like the
            // cold-chunk path in the live server.
            &|_| false,
            &|_| mc_data::block::BlockState::AIR,
        )
    };
    let found = found.expect("forcer finds a persisted nether portal");
    assert!(
        cells.contains(&found),
        "forcer links to the persisted nether portal: {found:?} not in {cells:?}"
    );
    // (b) A second trip through the same frame lands at the same nether
    //     portal (the full end-to-end link, POI read included).
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode creative {N}"));
    srv.cmd("gamerule players_nether_portal_creative_delay 0");
    c.sync(&mut srv, 4);
    srv.ensure_chunks(BlockPos::new(1000, 200, 1000), 2);
    assert_eq!(
        srv.server.overworld().world.block_state(entry).block().name(),
        "minecraft:nether_portal",
        "overworld frame still lit after the restart"
    );
    // A player who logged out in the Nether logs back in there (the saved dimension), so he is brought back to the
    // overworld first, standing beside the frame. The saved portal cooldown (`Entity.setPortalCooldown`,
    // `Player`) then counts down outside the portal: vanilla refreshes a positive cooldown while the player
    // stands in a portal and does not re-arm the process (`Entity.setAsInsidePortal`), so the trip can only start
    // once it has run out. Then the trip below starts from the overworld frame, as the test intends.
    let eid = srv.eid(N);
    srv.server.teleport_player(eid, LevelId::OVERWORLD, mc_data::math::Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    c.until_server(&mut srv, "back in the overworld", 400, |s| player(s, N).level == LevelId::OVERWORLD);
    c.sync(&mut srv, 20);
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    c.until_server(&mut srv, "second trip arrives in the nether", 500, |s| {
        player(s, N).level == NETHER
    });
    srv.tick_n(2);
    let p = srv.player(N).pos;
    assert!(
        (p.x - arrival.0).abs() <= 3.0 && (p.y - arrival.1).abs() <= 4.0 && (p.z - arrival.2).abs() <= 3.0,
        "second trip must reuse the persisted portal: expected {arrival:?}, got {:?}",
        (p.x, p.y, p.z)
    );
}
