//! Portal-forcer acceptance (D3 parity with `tools/bots/portal_diff.js`):
//! a lit overworld frame teleports a player into the nether inside a
//! freshly CREATED obsidian portal (`NetherPortalBlock.getPortalDestination`
//! → `PortalForcer.createPortal`, PortalForcer), and the nether
//! level reports the synced `minecraft:dimension_type` id (3 = the_nether).
//!
//! The terrain normalization mirrors the diff bot: a solid stone column
//! under a cleared pocket, so no natural cavity or leftover portal POI can
//! win the forcer's search (vanilla's `getInSquare` radius ignores Y).

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::Identifier;

const N: &str = "PortalA";
const NETHER: LevelId = LevelId(1);

fn block(srv: &TestServer, x: i32, y: i32, z: i32) -> &'static str {
    srv.server
        .level(NETHER)
        .world
        .block_state(BlockPos::new(x, y, z))
        .block()
        .name()
}

/// The named player's record on the raw `Server` (the `until_server`
/// closures only get `&Server`, not the testkit wrapper).
fn player<'a>(s: &'a beichen_server::Server, name: &str) -> &'a beichen_player::Player {
    s.players.players
        .values()
        .find(|p| p.identity.name == name)
        .unwrap_or_else(|| panic!("no player {name}"))
}

#[test]
fn nether_trip_creates_destination_portal() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    assert_eq!(srv.server.worlds.levels.len(), 3, "vanilla loads 3 dimensions");
    assert_eq!(
        srv.server.level(NETHER).dimension,
        Identifier::new("minecraft", "the_nether")
    );
    // Synced-registry wire id (the Respawn `dimension_type` the client
    // decodes): overworld 0, overworld_caves 1, the_end 2, the_nether 3.
    assert_eq!(srv.server.level(NETHER).dimension_type, 3);

    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode creative {N}"));
    srv.cmd("gamerule players_nether_portal_creative_delay 0");
    c.sync(&mut srv, 4);

    // Overworld pad + lit 4x5 frame at (1000,201,1000) — same shape as the
    // diff bot (`buildFrame` + `lightFrame`).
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
            .block_state(BlockPos::new(1001, 202, 1000))
            .block()
            .name(),
        "minecraft:nether_portal",
        "frame must light"
    );

    // Nether destination normalization (portal_diff.js `forceloadArea` +
    // `terrain` fills): force-load the pocket chunks, wait for residency,
    // then solid below + stone floor + cleared pocket + bedrock cap.
    srv.cmd("execute in minecraft:the_nether run forceload add 85 85 165 165");
    srv.tick_until("nether pocket chunks resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        let w = &s.level(NETHER).world;
        (100..=140)
            .step_by(16)
            .all(|x| (100..=140).step_by(16).all(|z| {
                w.chunks.contains_key(&ChunkPos::new(x >> 4, z >> 4))
            }))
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
        assert!(
            out.contains("filled"),
            "terrain fill must land (chunks resident): {cmd} -> {out}"
        );
    }

    // Into the lit frame → the portal tick must carry the player to the
    // nether within the creative delay (0 ticks → first process tick).
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    c.until_server(&mut srv, "arrive in the nether", 400, |s| {
        player(s, N).level == NETHER
    });

    // The forcer must have WRITTEN a 4x5 obsidian frame + 6 portal cells at
    // the pocket (the vanilla-normalized site is the column minimum —
    // pocket centre (125,100,125)). Scan the arrival neighbourhood.
    let p = srv.player(N).pos;
    let (px, py, pz) = (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
    let (mut portals, mut obsidian) = (0, 0);
    for dx in -5..=5 {
        for dy in -3..=3 {
            for dz in -5..=5 {
                match block(&srv, px + dx, py + dy, pz + dz) {
                    "minecraft:nether_portal" => portals += 1,
                    "minecraft:obsidian" => obsidian += 1,
                    _ => {}
                }
            }
        }
    }
    assert_eq!(portals, 6, "created portal interior cells");
    assert_eq!(obsidian, 14, "created obsidian frame ring");

    // --- return leg: stand in the created portal; the forcer must LINK to
    // the lit overworld frame (POI lookup), not create a second portal in
    // natural terrain. Vanilla exit pos lands at the entry portal cell.
    let mut cell = None;
    'outer: for dx in -5..=5 {
        for dy in -3..=3 {
            for dz in -5..=5 {
                if block(&srv, px + dx, py + dy, pz + dz) == "minecraft:nether_portal" {
                    cell = Some(BlockPos::new(px + dx, py + dy, pz + dz));
                    break 'outer;
                }
            }
        }
    }
    let cell = cell.expect("no portal cell found");
    // Reproduce the live failure: while the player is away, the lit frame's
    // chunk ages out (200 unviewed ticks). The return leg must still LINK to
    // the lit frame (the POI record is trusted while the chunk is cold, the
    // residency gate reloads it) instead of creating a stray portal in the
    // scaled natural terrain at y≈100.
    let frame_cp = ChunkPos::new(1001 >> 4, 1000 >> 4);
    c.until_server(&mut srv, "overworld frame chunk unloads", 400, |s| {
        s.overworld().world.chunk(frame_cp).is_none()
    });
    // Step out of the portal first: `set_as_inside_portal` REFRESHES a
    // positive cooldown instead of arming (Entity.setAsInsidePortal), so a
    // tp straight into a cell while the arrival cooldown holds can never
    // transit — the player must leave until the cooldown reaches 0.
    srv.cmd(&format!("execute in minecraft:the_nether run tp {N} {px} 101 {}", pz + 8));
    c.until_server(&mut srv, "portal cooldown reaches 0", 40, |s| {
        player(s, N).portal_cooldown == 0
    });
    srv.cmd(&format!(
        "execute in minecraft:the_nether run tp {N} {}.5 {}.5 {}.5",
        cell.x, cell.y, cell.z
    ));
    // The deferred transition waits on real chunk-IO workers
    // (`nether_destination` requests the destination chunks and retries):
    // `until_server` ticks with a 1 ms real-time step per tick.
    c.until_server(&mut srv, "return through the nether portal", 400, |s| {
        player(s, N).level == LevelId::OVERWORLD
    });
    let rp = srv.player(N).pos;
    assert!(
        (rp.x - 1001.5).abs() <= 3.0 && (rp.y - 203.0).abs() <= 4.0 && (rp.z - 1000.5).abs() <= 3.0,
        "return must land at the lit frame (linked portal), got {rp:?}"
    );
    // create_portal must NOT have run on the return leg: no stray portal
    // near the scaled point in the overworld.
    let mut stray = 0;
    for dx in -8..=8 {
        for dy in -4..=4 {
            for dz in -8..=8 {
                if srv
                    .server
                    .overworld()
                    .world
                    .block_state(BlockPos::new(1004 + dx, 100 + dy, 1004 + dz))
                    .block()
                    .name()
                    == "minecraft:nether_portal"
                {
                    stray += 1;
                }
            }
        }
    }
    assert_eq!(stray, 0, "return leg must not create a new portal");
}

/// `PortalForcer.findClosestPortalPosition` (`PortalForcer`) opens with
/// `PoiManager.ensureLoadedAndValid`, which unpacks the square's POI sections on the calling thread
/// (`PoiManager` → `SectionStorage.getOrLoad`), so vanilla's search can never miss a
/// portal that is on disk. The port reads a chunk whose region has a queued write on the fs-writer
/// *behind* that write (`poi.rs`); until the prefetch installs, the square must report "not ready"
/// so the caller retries, instead of reading "no record" as "no portal".
#[test]
fn a_queued_poi_region_write_makes_the_square_unready_until_the_read_lands() {
    use beichen_world::poi::poi_type;
    use beichen_world::portal::forcer;
    // 22 blocks out is inside this radius and outside the ±16 create spiral.
    const RADIUS: i32 = 32;

    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    let approx = BlockPos::new(1000, 201, 1000);
    // 22 blocks out: inside the 128-block search, outside the ±16 create spiral.
    let portal = BlockPos::new(1022, 201, 1000);
    let cp = ChunkPos::new(portal.x >> 4, portal.z >> 4);
    let ty = poi_type("minecraft:nether_portal").expect("nether portal poi");
    // A portal record whose chunk is cold: the forcer trusts the record (`is_loaded` false), so the
    // search's answer is exactly "the record is in memory or it is not".
    let search = |s: &mut beichen_server::Server| {
        let l = s.overworld_mut();
        if !l.poi.ensure_loaded_and_valid(&mut l.world, approx, RADIUS) {
            return None;
        }
        forcer::find_closest_portal_position(&mut l.poi, &l.border, approx, RADIUS, &|_| false, &|p| {
            l.world.block_state(p)
        })
    };
    assert!(search(&mut srv.server).is_none(), "control: no record yet");
    {
        let l = srv.server.overworld_mut();
        assert!(l.poi.add(portal, ty), "record added");
    }
    // Hold the fs-writer, then queue the chunk's region write: the write (and the read queued
    // behind it) stays in flight for as long as the test needs.
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    beichen_world::fswriter::submit(move || {
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(60));
    });
    let ready_while_queued;
    {
        let l = srv.server.overworld_mut();
        l.poi.unload_chunk(cp);
        assert!(!l.poi.is_resident(cp), "the unload dropped the sections");
        ready_while_queued = l.poi.ensure_loaded_and_valid(&mut l.world, approx, RADIUS);
    }
    assert!(!ready_while_queued, "the square is not resident while its region write is queued");
    // Release: the write lands, then the read queued behind it installs the sections.
    release_tx.send(()).expect("release the writer");
    assert!(beichen_world::fswriter::drain(), "the write and the read behind it land");
    let mut guard = 0;
    while !srv.server.overworld().poi.is_resident(cp) && guard < 400 {
        srv.server.overworld_mut().poi.poll_prefetched();
        std::thread::sleep(std::time::Duration::from_millis(1));
        guard += 1;
    }
    assert!(guard < 400, "the read queued behind the write installed");
    // The square's other chunks hold no POI sections either, so each is loaded once if stored (vanilla's
    // `getChunk(.., EMPTY)`); the server's IO has to run for those loads to answer.
    let mut ready = false;
    for _ in 0..beichen_testkit::IO_WAIT_TICKS {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let l = srv.server.overworld_mut();
        if l.poi.ensure_loaded_and_valid(&mut l.world, approx, RADIUS) {
            ready = true;
            break;
        }
    }
    assert!(ready, "the square is settled once the read installed and the chunk loads answered");
    assert_eq!(search(&mut srv.server), Some(portal), "the cold portal is found after the read");
}

/// An overworld portal at `portal` whose chunk is saved and then cold in the world, with its POI records
/// flushed to the region file and the POI chunk unloaded: the state a returning traveller finds.
struct ColdPortal {
    srv: TestServer,
    portal: BlockPos,
    cp: ChunkPos,
    /// The chunk as saved, for tests that install it by hand instead of through the server's IO.
    saved: (mc_world::Chunk, u32, beichen_world::state::ChunkStatus),
    region_path: std::path::PathBuf,
}

/// The portal chunk's 3x3 chunk square: the readiness radius of these tests.
const COLD_RADIUS: i32 = 16;

impl ColdPortal {
    fn new() -> Self {
        use beichen_world::poi::poi_type;

        let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
        let portal = BlockPos::new(1023, 202, 1000);
        let cp = ChunkPos::new(portal.x >> 4, portal.z >> 4);
        srv.ensure_chunks(portal, 2);
        for cmd in [
            "fill 1022 201 1000 1025 205 1000 minecraft:obsidian",
            "fill 1023 202 1000 1024 204 1000 minecraft:air",
            "setblock 1023 202 1000 minecraft:nether_portal",
        ] {
            let out = srv.cmd(cmd);
            assert!(!out.contains("Failed"), "{cmd}: {out}");
        }
        srv.cmd("save-all flush");
        // The world chunk is cold too: only its saved blocks can rebuild the POI.
        let saved = {
            let lc = srv.server.overworld().world.chunks.get(&cp).expect("loaded portal chunk");
            (lc.chunk.clone(), lc.unviewed_ticks, lc.status)
        };
        srv.server.overworld_mut().world.chunks.remove(&cp);
        assert!(srv.server.overworld().world.chunk(cp).is_none());
        let region_path = srv.server.overworld().poi.dir().join(format!("r.{}.{}.mca", cp.x >> 5, cp.z >> 5));
        // Drain the world-load prefetch for this chunk first: its reply could otherwise install a
        // successful read in place of the one under test.
        assert!(beichen_world::fswriter::drain(), "the world-load reads land");
        srv.server.overworld_mut().poi.poll_prefetched();
        {
            let l = srv.server.overworld_mut();
            l.poi.remove(portal);
            assert!(l.poi.add(portal, poi_type("minecraft:nether_portal").expect("portal poi")));
            l.poi.unload_chunk(cp);
        }
        // Let the valid record's write land before a test damages the region (the write cannot then recreate it).
        assert!(beichen_world::fswriter::drain(), "the valid write lands");
        assert!(!srv.server.overworld().poi.is_resident(cp), "the unload dropped the sections");
        Self { srv, portal, cp, saved, region_path }
    }

    /// Replace the POI region file with a directory: every read of it fails with something other than "not found".
    fn make_region_unreadable(&mut self) {
        std::fs::remove_file(&self.region_path).expect("remove the valid POI region");
        std::fs::create_dir(&self.region_path).expect("make the POI region path unreadable");
        assert!(
            mc_world::RegionFile::open(&self.region_path, self.region_path.parent().unwrap(), false).is_err(),
            "the fixture region path must be unreadable"
        );
    }

    /// `PoiManager.ensureLoadedAndValid` over the portal's 3x3 chunk square.
    fn gate(&mut self) -> bool {
        let l = self.srv.server.overworld_mut();
        l.poi.ensure_loaded_and_valid(&mut l.world, self.portal, COLD_RADIUS)
    }

    /// Tick the server (its IO answers the gate's chunk loads) until the gate is ready.
    fn tick_until_ready(&mut self) -> bool {
        for _ in 0..beichen_testkit::IO_WAIT_TICKS {
            self.srv.tick();
            std::thread::sleep(std::time::Duration::from_millis(1));
            if self.gate() {
                return true;
            }
        }
        false
    }

    /// `PortalForcer.findClosestPortalPosition`'s search on the overworld, with the real residency filter.
    fn search(&mut self) -> Option<BlockPos> {
        let l = self.srv.server.overworld_mut();
        beichen_world::portal::forcer::find_closest_portal_position(
            &mut l.poi,
            &l.border,
            self.portal,
            COLD_RADIUS,
            &|p| l.world.chunk(ChunkPos::new(p.x >> 4, p.z >> 4)).is_some(),
            &|p| l.world.block_state(p),
        )
    }

    /// Install the saved chunk by hand, as the async load would.
    fn install_saved_chunk(&mut self) {
        let saved = self.saved.clone();
        let in_halo = self.srv.server.overworld().world.is_halo(self.cp);
        let lc = beichen_world::state::LoadedChunk { chunk: saved.0, unviewed_ticks: saved.1, status: saved.2, in_halo };
        self.srv.server.overworld_mut().world.chunks.insert(self.cp, lc);
    }
}

/// A failed queued POI read is not an authoritative "no portals": vanilla's
/// `ensureLoadedAndValid` loads the world chunk and `SerializableChunkData.read` rebuilds POI
/// records from its block sections (`SerializableChunkData`). The port must keep the
/// failed sections invalid, request the cold world chunk and defer; once it lands, the rescan finds
/// the existing portal instead of letting `createPortal` build a duplicate.
#[test]
fn a_failed_poi_read_requests_the_world_chunk_before_the_portal_search() {
    let mut f = ColdPortal::new();
    f.make_region_unreadable();
    let cp = f.cp;
    f.srv.server.overworld_mut().poi.request_chunk(cp);
    assert!(beichen_world::fswriter::drain(), "the queued failed read lands");
    let mut guard = 0;
    while !f.srv.server.overworld().poi.is_resident(cp) && guard < 400 {
        f.srv.server.overworld_mut().poi.poll_prefetched();
        std::thread::sleep(std::time::Duration::from_millis(1));
        guard += 1;
    }
    assert!(guard < 400, "the failed read still answers the install queue");
    assert!(f.srv.server.overworld().poi.chunk_needs_rescan(cp), "the failed read leaves invalid sections");
    assert!(!f.gate(), "a failed read stays unready until its world blocks are rescanned");
    assert!(f.srv.server.overworld().world.is_loading(cp), "the invalid POI sections request the cold world chunk");
    // Simulate the async load's install without depending on the harness's level-IO scheduling.
    f.install_saved_chunk();
    assert!(f.gate(), "the world-block rescan validates the failed sections");
    assert_eq!(f.search(), Some(f.portal), "the existing portal is found; createPortal must not run");
}

/// The common gate path reads a chunk's POI synchronously (no write is queued for its region). An open failure
/// there (EISDIR here; EACCES, EMFILE, EIO alike) is a failed read, not "this chunk has no portals": reading it
/// as empty made the gate answer ready, the search find nothing and `createPortal` build a duplicate.
#[test]
fn a_failed_synchronous_poi_read_is_not_an_empty_one() {
    let mut f = ColdPortal::new();
    f.make_region_unreadable();
    let cp = f.cp;
    // No `request_chunk`, no pending write: the gate itself takes the synchronous read.
    assert!(!f.gate(), "a failed synchronous read must not settle the square");
    assert!(f.srv.server.overworld().poi.is_resident(cp), "the failed read installed its sections");
    assert!(f.srv.server.overworld().poi.chunk_needs_rescan(cp), "the failed read leaves invalid sections");
    assert!(f.srv.server.overworld().world.is_loading(cp), "the invalid POI sections request the cold world chunk");
    f.install_saved_chunk();
    assert!(f.gate(), "the world-block rescan validates the failed sections");
    assert_eq!(f.search(), Some(f.portal), "the existing portal is found; createPortal must not run");
}

/// Vanilla treats an ABSENT POI section as invalid (`PoiManager`, `.orElse(false)`): the chunk is loaded
/// once and chunk deserialization rebuilds the records from its blocks (`SerializableChunkData`). A
/// portal whose POI region was lost is still found in a cold, stored chunk instead of being duplicated.
#[test]
fn a_portal_whose_poi_record_is_gone_is_found_by_loading_its_stored_chunk() {
    let mut f = ColdPortal::new();
    std::fs::remove_file(&f.region_path).expect("delete the POI region: the record is lost on disk");
    assert!(f.tick_until_ready(), "the stored chunk loads and the square settles");
    assert!(f.srv.server.overworld().world.chunk(f.cp).is_some(), "the stored portal chunk was loaded");
    assert_eq!(f.search(), Some(f.portal), "the rebuilt record finds the existing portal; createPortal must not run");
}

/// The load behind an absent section is `ChunkStatus.EMPTY`: a chunk that is not stored is not generated, and a
/// square of such chunks settles without any of them becoming resident.
#[test]
fn the_poi_gate_does_not_generate_chunks_that_are_not_stored() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    let center = BlockPos::new(5000, 64, 5000);
    let mut ready = false;
    for _ in 0..beichen_testkit::IO_WAIT_TICKS {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let l = srv.server.overworld_mut();
        if l.poi.ensure_loaded_and_valid(&mut l.world, center, 16) {
            ready = true;
            break;
        }
    }
    assert!(ready, "a square with nothing stored settles");
    let l = srv.server.overworld();
    for dx in -1..=1 {
        for dz in -1..=1 {
            let cp = ChunkPos::new((center.x >> 4) + dx, (center.z >> 4) + dz);
            assert!(l.world.chunk(cp).is_none(), "{cp:?} must not be generated by the gate");
            assert!(!l.world.is_loading(cp), "{cp:?} has no load in flight");
        }
    }
}

/// Vanilla runs the destination step synchronously once a survival player's 80-tick portal delay has elapsed
/// (`NetherPortalBlock.getPortalTransitionTime`, `Entity.handlePortal`). The port's residency gates defer it while
/// chunk IO answers; `prefetch_nether_destination` starts that IO when the delay starts, so the player still lands
/// within a few ticks of the delay, going out into fresh terrain and coming back through a cold 17x17-chunk POI square.
#[test]
fn a_survival_portal_trip_lands_within_a_few_ticks_of_the_portal_delay() {
    const DELAY: u32 = 80;
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    // Five chunks across, so the return finds the whole 5x5 area around the frame stored (a visited area).
    srv.ensure_chunks(BlockPos::new(1000, 200, 1000), 2);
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
    // A visited area is on disk: touch every chunk of the 5x5 area around the frame (an untouched generated chunk is
    // not saved) and save, so the return trip finds its chunks stored.
    for cx in 60..=64 {
        for cz in 60..=64 {
            srv.cmd(&format!("execute in minecraft:overworld run setblock {} 120 {} minecraft:stone", cx * 16 + 1, cz * 16 + 1));
        }
    }
    srv.cmd("save-all flush");
    // Out: stand in the frame and count the ticks until the nether.
    let ticks = std::cell::Cell::new(0u32);
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    c.until_server(&mut srv, "arrive in the nether", 600, |s| {
        ticks.set(ticks.get() + 1);
        player(s, N).level == NETHER
    });
    let out_ticks = ticks.get();
    eprintln!("PORTAL-TIMING out ticks={out_ticks}");
    let p = srv.player(N).pos;
    let (px, py, pz) = (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
    let mut cell = None;
    'outer: for dx in -5..=5 {
        for dy in -3..=3 {
            for dz in -5..=5 {
                if block(&srv, px + dx, py + dy, pz + dz) == "minecraft:nether_portal" {
                    cell = Some(BlockPos::new(px + dx, py + dy, pz + dz));
                    break 'outer;
                }
            }
        }
    }
    let cell = cell.expect("no portal cell found in the nether");
    // Back: the overworld frame's chunk ages out, so the return crosses a cold square.
    let frame_cp = ChunkPos::new(1001 >> 4, 1000 >> 4);
    c.until_server(&mut srv, "overworld frame chunk unloads", 600, |s| s.overworld().world.chunk(frame_cp).is_none());
    srv.cmd(&format!("execute in minecraft:the_nether run tp {N} {px} 101 {}", pz + 8));
    c.until_server(&mut srv, "portal cooldown reaches 0", 60, |s| player(s, N).portal_cooldown == 0);
    ticks.set(0);
    srv.cmd(&format!("execute in minecraft:the_nether run tp {N} {}.5 {}.5 {}.5", cell.x, cell.y, cell.z));
    c.until_server(&mut srv, "return through the nether portal", 900, |s| {
        ticks.set(ticks.get() + 1);
        player(s, N).level == LevelId::OVERWORLD
    });
    let back_ticks = ticks.get();
    eprintln!("PORTAL-TIMING back ticks={back_ticks}");
    assert!(out_ticks <= DELAY + 25, "out trip took {out_ticks} ticks");
    // The return crosses an area that is stored: the delay's prefetch loads it, so the trip lands on the 82-tick mark.
    assert!(back_ticks <= DELAY + 4, "return trip took {back_ticks} ticks");
}

/// Light the 4x5 frame at (1000..1003, 201..205, 1000) on a stone pad.
fn lit_frame(srv: &mut TestServer) {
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
}

/// What the nether level holds in memory: resident chunks and loads in flight.
fn nether_footprint(srv: &TestServer) -> (usize, usize) {
    let w = &srv.server.level(NETHER).world;
    (w.chunks.len(), w.loading.len())
}

/// Tick `n` times (paced to real time, so chunk IO answers) and return the peak of the nether's footprint.
fn watch_nether(srv: &mut TestServer, n: u32) -> (usize, usize) {
    let mut peak = nether_footprint(srv);
    for _ in 0..n {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let now = nether_footprint(srv);
        peak = (peak.0.max(now.0), peak.1.max(now.1));
    }
    peak
}

/// Vanilla loads nothing before the portal transition completes, and a trip that is cancelled loads nothing at all. A
/// mode that vetoes portals (Meetups) must therefore see no destination loads while a player stands in a frame.
#[test]
fn a_vetoed_portal_loads_nothing_at_the_destination() {
    use beichen_player::PortalKind;
    use beichen_server::gameplay::{EventKind, EventMask, GameMode};
    use beichen_server::Server;

    struct VetoPortals;
    impl GameMode for VetoPortals {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY.with(EventKind::Portal)
        }
        fn on_portal(&mut self, _: &mut Server, _: i32, _: PortalKind) -> bool {
            false
        }
    }

    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    lit_frame(&mut srv);
    srv.server.set_game(Box::new(VetoPortals));
    let before = nether_footprint(&srv);
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    let peak = watch_nether(&mut srv, 150);
    assert_eq!(player(&srv.server, N).level, LevelId::OVERWORLD, "the veto kept the player here");
    assert_eq!(peak, before, "a vetoed trip must not load or generate destination chunks, not even for a moment");
}

/// Vanilla with `allow_entering_nether_using_portals` false still runs the whole destination step once the delay ends:
/// `Entity.handlePortal` (`Entity`) asks `NetherPortalBlock.getPortalDestination` for the exit, which finds
/// or builds it (`PortalForcer.createPortal` loads and generates its chunks), and only `teleportToPortalDestination`
/// (`Entity`) tests `ServerLevel.isAllowedToEnterPortal` (`ServerLevel`) and skips the
/// teleport. The delay's prefetch is not a trip, so a forbidden one loads nothing before that.
#[test]
fn a_forbidden_portal_trip_builds_the_exit_but_does_not_teleport() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    lit_frame(&mut srv);
    srv.cmd("gamerule allow_entering_nether_using_portals false");
    let before = nether_footprint(&srv);
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    let delay = watch_nether(&mut srv, 70);
    assert_eq!(delay, before, "the delay's prefetch must not load anything for a forbidden trip");
    let after = watch_nether(&mut srv, 120);
    assert!(after.0 > before.0, "the real attempt loads and generates the destination chunks: {after:?}");
    let mut portals = 0;
    let w = &srv.server.level(NETHER).world;
    for x in 109..=141 {
        for z in 109..=141 {
            for y in 1..=127 {
                if w.block_state(BlockPos::new(x, y, z)).block().name() == "minecraft:nether_portal" {
                    portals += 1;
                }
            }
        }
    }
    assert!(portals > 0, "the real attempt builds the exit portal even though the teleport is forbidden");
    assert_eq!(player(&srv.server, N).level, LevelId::OVERWORLD, "the gamerule skips the teleport");
}

/// A game mode that listens to portals and answers every `on_portal` with `self.0`.
struct PortalMode(bool);
impl beichen_server::gameplay::GameMode for PortalMode {
    fn listens(&self) -> beichen_server::gameplay::EventMask {
        beichen_server::gameplay::EventMask::EMPTY.with(beichen_server::gameplay::EventKind::Portal)
    }
    fn on_portal(&mut self, _: &mut beichen_server::Server, _: i32, _: beichen_player::PortalKind) -> bool {
        self.0
    }
}

/// Peaks over `n` real-time-paced ticks of the nether's resident chunks, loads in flight and fresh generations.
fn watch_nether_peaks(srv: &mut TestServer, n: u32) -> (usize, usize, usize) {
    let mut peak = (0, 0, 0);
    for _ in 0..n {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let w = &srv.server.level(NETHER).world;
        peak = (peak.0.max(w.chunks.len()), peak.1.max(w.loading.len()), peak.2.max(w.generated_fresh.len()));
    }
    peak
}

/// A survival player who has made one trip through the frame, so a saved Nether exit portal exists, and whose Nether
/// chunks have since unloaded: the next trip finds the exit in POI data and its chunks only on disk. `mode` installs a
/// portal-listening game mode before the first trip.
fn stored_nether_exit(mode: Option<bool>) -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    lit_frame(&mut srv);
    if let Some(allow) = mode {
        srv.server.set_game(Box::new(PortalMode(allow)));
    }
    let baseline = nether_footprint(&srv);
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    c.until_server(&mut srv, "arrive in the nether", 600, |s| player(s, N).level == NETHER);
    srv.cmd(&format!("execute in minecraft:overworld run tp {N} 1005.5 201.0 1005.5"));
    c.until_server(&mut srv, "the nether unloads", 900, |s| {
        let w = &s.level(NETHER).world;
        w.chunks.len() == baseline.0 && w.loading.is_empty() && player(s, N).portal_cooldown == 0
    });
    // Let the unload's chunk saves land.
    srv.tick_n(20);
    std::thread::sleep(std::time::Duration::from_millis(200));
    (srv, c)
}

/// The existing-exit branch of the delay's prefetch loads the exit's STORED chunks. A player who brushes the portal and
/// leaves must generate nothing, and what was loaded must unload again after the grace period.
#[test]
fn leaving_a_portal_with_a_stored_exit_generates_nothing_and_releases_the_chunks() {
    let (mut srv, _c) = stored_nether_exit(None);
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    let inside = watch_nether_peaks(&mut srv, 25);
    assert!(inside.0 > 0, "the prefetch loaded the stored exit chunks while the player stood in the portal: {inside:?}");
    assert_eq!(player(&srv.server, N).level, LevelId::OVERWORLD, "still inside the delay");
    srv.cmd(&format!("execute in minecraft:overworld run tp {N} 1005.5 201.0 1005.5"));
    let after = watch_nether_peaks(&mut srv, 300);
    assert_eq!(inside.2.max(after.2), 0, "nothing was generated for a trip that never happened");
    let w = &srv.server.level(NETHER).world;
    assert!(w.chunks.is_empty() && w.loading.is_empty(), "the stored chunks unloaded after the grace period");
}

/// The same for a trip a game mode vetoes: the mode has not allowed a trip yet, so nothing is prefetched, even though the
/// exit is stored and would load cheaply.
#[test]
fn a_vetoed_portal_with_a_stored_exit_loads_nothing() {
    let (mut srv, _c) = stored_nether_exit(None);
    srv.server.set_game(Box::new(PortalMode(false)));
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    let peaks = watch_nether_peaks(&mut srv, 150);
    assert_eq!(player(&srv.server, N).level, LevelId::OVERWORLD, "the veto kept the player here");
    assert_eq!(peaks, (0, 0, 0), "a vetoed trip must not load anything at the destination");
}

/// A listening mode is trusted per player and only after it allowed one of that player's trips; a change of mode drops the
/// trust. Allowed once, a mode that allows prefetches the stored exit; after a swap to a vetoing mode, or back to an
/// allowing one that has not allowed a trip yet, nothing is prefetched.
#[test]
fn portal_prefetch_trust_follows_the_mode_that_allowed_a_trip() {
    let (mut srv, _c) = stored_nether_exit(Some(true));
    let leave = format!("execute in minecraft:overworld run tp {N} 1005.5 201.0 1005.5");
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    let trusted = watch_nether_peaks(&mut srv, 25);
    assert!(trusted.0 > 0, "the mode allowed this player's trip, so the stored exit is prefetched: {trusted:?}");
    srv.cmd(&leave);
    watch_nether_peaks(&mut srv, 300);
    srv.server.set_game(Box::new(PortalMode(false)));
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    assert_eq!(watch_nether_peaks(&mut srv, 70), (0, 0, 0), "a vetoing mode is not trusted");
    srv.cmd(&leave);
    watch_nether_peaks(&mut srv, 30);
    srv.server.set_game(Box::new(PortalMode(true)));
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    assert_eq!(watch_nether_peaks(&mut srv, 70), (0, 0, 0), "a new mode has not allowed a trip yet");
}

/// Regression test (B1): `portal_trusted` must be cleared both when:
/// (a) a game mode is replaced with another mode that exposes the exact same
///     `{Portal}` listen mask (`was == mask`),
/// (c) `set_native_listen_mask` changes while `base_listen_mask` already has
///     `EventKind::Portal` set, and
/// (d) the native host publishes a new portal-handler identity version
///     while every listen mask stays exactly the same (a second native
///     portal listener enabling its veto behind the already-set `Portal`
///     bit, or a swap of listeners) — and must be retained when the same
///     version is re-published (the steady-state per-tick sync).
#[test]
fn portal_trust_invalidated_on_same_mask_mode_replacement_and_native_mask_change() {
    use beichen_server::gameplay::{EventKind, EventMask};

    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let client = FakeClient::connect(&mut srv, N);
    let eid = client.eid;

    // Install allowing PortalMode and record trust for `eid`.
    srv.server.set_game(Box::new(PortalMode(true)));
    assert!(srv.server.listens(EventKind::Portal));
    srv.server.players_mut().portal_trusted.insert(eid);
    assert!(srv.server.players().portal_trusted.contains(&eid));

    // (a) Replacing with a second mode carrying the identical `{Portal}` mask
    //     MUST still invalidate `portal_trusted`.
    srv.server.set_game(Box::new(PortalMode(false)));
    assert!(
        !srv.server.players().portal_trusted.contains(&eid),
        "same-mask mode replacement must clear portal_trusted"
    );

    // (c) Changing `native_listen_mask` while `base_listen_mask` already has
    //     `EventKind::Portal` MUST also invalidate `portal_trusted`.
    srv.server.players_mut().portal_trusted.insert(eid);
    srv.server
        .set_native_listen_mask(EventMask::EMPTY.with(EventKind::Portal));
    assert!(
        !srv.server.players().portal_trusted.contains(&eid),
        "enabling native Portal listener must clear portal_trusted even when base mask already had Portal"
    );

    srv.server.players_mut().portal_trusted.insert(eid);
    srv.server.set_native_listen_mask(EventMask::EMPTY);
    assert!(
        !srv.server.players().portal_trusted.contains(&eid),
        "clearing native Portal listener must clear portal_trusted even when base mask still has Portal"
    );

    // (d) A new native portal-handler identity version, with base and
    //     native listen masks completely unchanged, must clear trust;
    //     re-publishing the same version must not.
    srv.server.players_mut().portal_trusted.insert(eid);
    srv.server.set_native_portal_handler_version(41);
    assert!(
        !srv.server.players().portal_trusted.contains(&eid),
        "new native portal-handler identity must clear portal_trusted even with unchanged masks"
    );
    srv.server.players_mut().portal_trusted.insert(eid);
    srv.server.set_native_portal_handler_version(41);
    assert!(
        srv.server.players().portal_trusted.contains(&eid),
        "re-publishing the same portal-handler version must retain portal_trusted"
    );
    srv.server.set_native_portal_handler_version(42);
    assert!(
        !srv.server.players().portal_trusted.contains(&eid),
        "a further identity change (e.g. listener swap) must clear portal_trusted again"
    );
}

/// A player who brushes a portal and leaves before the delay ends leaves nothing behind: the delay's prefetch loads no
/// terrain (vanilla loads nothing until the transition completes), so no destination chunk is generated, saved or held.
#[test]
fn leaving_a_portal_before_the_delay_ends_leaves_no_destination_chunks() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    lit_frame(&mut srv);
    let before = nether_footprint(&srv);
    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    let inside = watch_nether(&mut srv, 25);
    assert_eq!(player(&srv.server, N).level, LevelId::OVERWORLD, "still inside the delay");
    srv.cmd(&format!("tp {N} 1005.5 201.0 1005.5"));
    // Past the 200-tick unload grace: anything the prefetch held would have been released by now.
    let after = watch_nether(&mut srv, 260);
    // Only resident chunks count: the gate's stored-chunk probes are in flight for a moment, and miss.
    assert_eq!(inside.0, before.0, "no destination chunk is generated while the player stands in the portal");
    assert_eq!(after.0, before.0, "no destination chunk was generated or is still held after the player left");
}

/// `PoiManager.loadedChunks` is never cleared (`PoiManager`): a chunk the gate has looked at is not loaded
/// again for sections that merely hold no POI, so a second trip through an area that unloaded in between requests no
/// stored chunk loads, where each return trip used to re-read, re-light and re-instantiate up to 289 chunks.
#[test]
fn a_second_trip_through_an_unloaded_area_requests_no_stored_loads() {
    let mut f = ColdPortal::new();
    std::fs::remove_file(&f.region_path).expect("delete the POI region: the record is lost on disk");
    assert!(f.tick_until_ready(), "the first trip loads the stored chunk and settles the square");
    // The square unloads: world chunks and their POI sections leave memory.
    let cc = ChunkPos::new(f.portal.x >> 4, f.portal.z >> 4);
    for dx in -1..=1 {
        for dz in -1..=1 {
            let cp = ChunkPos::new(cc.x + dx, cc.z + dz);
            f.srv.server.overworld_mut().world.chunks.remove(&cp);
            f.srv.server.overworld_mut().poi.unload_chunk(cp);
        }
    }
    assert!(beichen_world::fswriter::drain(), "the unload writes land");
    assert!(f.gate(), "the second trip settles at once: every chunk was already looked at");
    for dx in -1..=1 {
        for dz in -1..=1 {
            let cp = ChunkPos::new(cc.x + dx, cc.z + dz);
            assert!(!f.srv.server.overworld().world.is_loading(cp), "{cp:?}: no stored load is requested again");
            assert!(f.srv.server.overworld().world.chunk(cp).is_none(), "{cp:?}: nothing was loaded");
        }
    }
    // The POI sections still reload from the POI file on demand.
    assert!(f.srv.server.overworld().poi.is_resident(cc), "the POI sections of the portal chunk reload on demand");
    assert_eq!(f.search(), Some(f.portal), "the rebuilt record was persisted and is found again");
}

/// A real load request (a view, a ticket, the exit chunks of a portal trip) upgrades an in-flight gate probe to a normal
/// load, so a chunk that is not stored is generated for it instead of being dropped as a probe miss.
#[test]
fn a_real_load_request_upgrades_a_pending_gate_probe() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    let cp = ChunkPos::new(312, 312);
    {
        let world = &mut srv.server.overworld_mut().world;
        world.request_stored_load(cp);
        assert!(world.is_loading(cp), "the probe is in flight");
        world.request_load(cp);
    }
    let mut resident = false;
    for _ in 0..beichen_testkit::IO_WAIT_TICKS {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        if srv.server.overworld().world.chunk(cp).is_some() {
            resident = true;
            break;
        }
    }
    assert!(resident, "the upgraded request generates the chunk the probe alone would have dropped");
}
