//! Generated leaves settle through the level's scheduler. A feature that places a leaf schedules its distance
//! update, `ticks.scheduleTick(pos, this, 1)` (`LeavesBlock.updateShape`, LeavesBlock). The proto chunk
//! keeps that tick and the level runs it once the chunk is installed (`ProtoChunk` ticks → `LevelChunk`,
//! `ChunkMap` promotion). The leaf's update (`LeavesBlock.tick`, LeavesBlock / `updateDistance`) sets its
//! distance from its six neighbours: 0 for a log, the neighbour leaf's distance + 1 otherwise, capped at 7.
//!
//! Settled means every block-ticking leaf already holds that value. The check is local: each leaf of the interior
//! chunks is compared with its own `updateDistance`. A global BFS is the wrong oracle here: the outer ring of the
//! loaded square is not block-ticking (it cannot be promoted without its own neighbours), so its leaves keep their
//! stored distances, and a BFS through them would demand updates the frozen ring never runs.
//!
//! Only the interior chunks are checked: each of their neighbours is in the loaded area.

use std::path::PathBuf;

use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, ChunkPos};

/// Chunks loaded around spawn, in each direction: the spawn square a joining client waits for (`SPAWN_VIEW`
/// in `chunkgen.rs`). Larger squares do not complete through the live pipeline without the view's ring.
const RADIUS: i32 = 2;
/// Chunks checked around spawn, in each direction. The 3x3 interior is block-ticking (checked by the test).
const CHECK: i32 = 1;
/// Ticks run after the area is resident, enough for every scheduled leaf update and its cascade.
const SETTLE_TICKS: u32 = 40;
/// Largest share of interior leaves allowed off their `updateDistance`, in parts per thousand. The live run leaves 2
/// of 2359 (0.08%): leaves next to a log another tree placed after their distance was computed. `TreeFeature.updateLeaves`
/// runs its BFS only from its own trunk logs (TreeFeature) and no shape update reaches them, so vanilla
/// keeps them stale too [INFERENCE]. With the leaf ticks not transferred, the same test leaves 633 of 2359 (26.8%).
const STALE_PERMILLE_MAX: u64 = 5;
/// `LeavesBlock.getDistanceAt` cap (LeavesBlock).
const MAX_DISTANCE: u32 = 7;

fn profiles_dir() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("profiles")
}

fn is_log(name: &str) -> bool {
    name.ends_with("_log") || name.ends_with("_wood")
}

fn is_leaves(name: &str) -> bool {
    name.ends_with("_leaves")
}

const NEIGHBOURS: [(i32, i32, i32); 6] = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)];

/// The interior leaves whose stored distance differs from their `updateDistance`, as `(pos, stored, want)`, and the
/// number of interior leaves checked.
fn settle_report(srv: &TestServer, c0: (i32, i32)) -> (u64, Vec<((i32, i32, i32), u32, u32)>) {
    let world = &srv.server.overworld().world;
    let (mut checked, mut wrong) = (0u64, Vec::new());
    for cx in c0.0 - CHECK..=c0.0 + CHECK {
        for cz in c0.1 - CHECK..=c0.1 + CHECK {
            for x in cx * 16..cx * 16 + 16 {
                for z in cz * 16..cz * 16 + 16 {
                    for y in mc_world::MIN_Y..mc_world::MIN_Y + mc_world::WORLD_HEIGHT as i32 {
                        let state = world.block_state(BlockPos::new(x, y, z));
                        if !is_leaves(state.block().name()) {
                            continue;
                        }
                        let stored = state.property("distance").and_then(|d| d.parse::<u32>().ok()).unwrap_or(0);
                        // `LeavesBlock.updateDistance`: min over the six neighbours, plus one, capped.
                        let mut want = MAX_DISTANCE;
                        for (dx, dy, dz) in NEIGHBOURS {
                            let n = world.block_state(BlockPos::new(x + dx, y + dy, z + dz));
                            let name = n.block().name();
                            let d = if is_log(name) {
                                0
                            } else if is_leaves(name) {
                                n.property("distance").and_then(|d| d.parse::<u32>().ok()).unwrap_or(0)
                            } else {
                                MAX_DISTANCE
                            };
                            want = want.min((d + 1).min(MAX_DISTANCE));
                        }
                        checked += 1;
                        if stored != want {
                            wrong.push(((x, y, z), stored, want));
                        }
                    }
                }
            }
        }
    }
    wrong.sort();
    (checked, wrong)
}

#[test]
#[ignore = "worldgen-heavy: run with --release --ignored"]
fn generated_leaves_settle_to_vanilla_distances() {
    let mut srv = TestServer::with_profile_empty_world("test-generate-scheduled", profiles_dir()).expect("boot");
    let spawn = srv.server.spawn_block();
    let c0 = (spawn.x >> 4, spawn.z >> 4);
    // Generation runs on the worker pool: wait for the area with a generous tick budget (`ensure_chunks`
    // allows 2000 ticks, too few for this many chunks through the live pipeline). The spawn hold keeps the
    // area resident while it generates, as `ensure_chunks` does.
    let mut hold = Vec::new();
    for dx in -RADIUS..=RADIUS {
        for dz in -RADIUS..=RADIUS {
            let pos = ChunkPos::new(c0.0 + dx, c0.1 + dz);
            hold.push(pos);
            srv.server.overworld_mut().world.request_load(pos);
        }
    }
    srv.server.overworld_mut().world.set_spawn_hold(hold.clone());
    // A chunk runs its scheduled ticks only while it is block-ticking (`tickable_chunks`). No player is in this
    // test, so force the square, as `/forceload` does.
    for p in &hold {
        srv.server.overworld_mut().world.force_loaded.insert(*p);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(900);
    let mut resident = false;
    while std::time::Instant::now() < deadline {
        srv.tick();
        if hold.iter().all(|p| srv.server.overworld().world.chunks.contains_key(p)) {
            resident = true;
            break;
        }
    }
    assert!(resident, "generated chunk area around spawn never became resident");
    srv.server.overworld_mut().world.clear_spawn_hold();

    // The scheduled leaf updates run on the ticks after installation (`LeavesBlock` tick, delay 1).
    srv.tick_n(SETTLE_TICKS);

    // (1) Every scheduled block tick of the block-ticking interior has run: the level's queue holds nothing there.
    let interior: Vec<ChunkPos> = (-CHECK..=CHECK)
        .flat_map(|dx| (-CHECK..=CHECK).map(move |dz| ChunkPos::new(c0.0 + dx, c0.1 + dz)))
        .collect();
    let pending: usize = interior
        .iter()
        .map(|p| srv.server.overworld().world_ticks.saved_ticks_of(*p).0.len())
        .sum();
    assert_eq!(pending, 0, "scheduled block ticks still queued in the block-ticking interior");

    // (2) No interior leaf sits at distance 7 where its `updateDistance` is nearer.
    let (checked, stale) = settle_report(&srv, c0);
    let at_seven: Vec<_> = stale.iter().filter(|(_, stored, _)| *stored == MAX_DISTANCE).collect();
    eprintln!(
        "generated leaves: {checked} checked in the interior; {} differ from updateDistance, {} of them at distance 7",
        stale.len(),
        at_seven.len()
    );
    for (p, stored, want) in stale.iter().take(12) {
        eprintln!("  leaf {p:?}: stored distance {stored}, updateDistance {want}");
    }
    assert!(checked > 0, "no generated leaves in the interior chunks: the test would be vacuous");
    assert!(
        (stale.len() as u64) * 1000 <= checked * STALE_PERMILLE_MAX,
        "{} of {checked} interior leaves off their updateDistance (limit {STALE_PERMILLE_MAX} per thousand)",
        stale.len()
    );
    assert!(
        at_seven.is_empty(),
        "{} interior leaves end at distance 7 with a nearer updateDistance (first: {:?})",
        at_seven.len(),
        at_seven.first()
    );
}
