//! POI order of an autosave cycle. `Server::note_autosave_sweep` queues `level.dat` only once the level's POI is encoded and queued:
//! `poi.tick` drains four dirty POI chunks a tick, so a cycle with more dirty POI chunks than that spans several ticks, and `level.dat`
//! must wait for the last of them. Vanilla saves the POI inside the chunk save, before `saveDataTag` writes the level data
//! (`ChunkMap.saveAllChunks` → `poiManager.flushAll`, `ChunkMap`; `MinecraftServer.saveAllChunks`, `MinecraftServer`).
//! The trace is process-global, so this file is a binary of its own with one test.

use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use beichen_world::savetrace;
use mc_data::math::BlockPos;

#[test]
fn an_autosave_cycle_writes_its_poi_before_level_dat() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A first cycle saves what the platform setup left dirty, so the cycle under test starts from a saved world.
    srv.server.overworld_mut().world.autosave_ticks = 1;
    srv.tick();
    srv.tick_n(300);
    beichen_world::fswriter::drain();
    // Forty dirty POI chunks. `poi.tick` drains up to eight a tick (two budgets of four), so the drain outlasts the chunk sweep that
    // would otherwise let `level.dat` go, and only the POI gate keeps `level.dat` behind the last of them.
    let home = beichen_world::poi::poi_type("minecraft:home").expect("home poi");
    for i in 0..40 {
        let p = BlockPos::new(i * 16 + 3, 201, 3);
        srv.server.level_mut(LevelId::OVERWORLD).poi.add(p, home);
    }

    // The next tick is the autosave (`World::tick`: the countdown reaches zero).
    srv.server.overworld_mut().world.autosave_ticks = 1;
    savetrace::arm();
    srv.tick();
    // The cycle's POI drain and the writers run over the following ticks; the drain makes the file writes land.
    srv.tick_n(300);
    beichen_world::fswriter::drain();
    let events = savetrace::take();

    let level_dat = events
        .iter()
        .position(|e| e == "written level.dat")
        .unwrap_or_else(|| panic!("the cycle did not finish within 300 ticks: {events:?}"));
    let poi_written: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.starts_with("written poi "))
        .map(|(i, _)| i)
        .collect();
    assert!(poi_written.len() >= 40, "all forty dirty POI chunks are written: {events:?}");
    assert!(
        poi_written.iter().all(|&i| i < level_dat),
        "a POI chunk reached the disk after level.dat (disk order {events:?})"
    );

    let queued_dat = events.iter().position(|e| e == "queued level.dat").expect("level.dat is queued");
    let last_queued_poi = events.iter().rposition(|e| e.starts_with("queued poi ")).expect("POI is queued");
    assert!(
        last_queued_poi < queued_dat,
        "level.dat was queued before the last POI chunk (queue order {events:?})"
    );
}
