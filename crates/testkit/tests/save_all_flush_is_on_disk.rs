//! M3: `save-all flush` (`World::save_dirty`) returns only once the chunk writers have flushed. A chunk it saved is on disk the moment
//! it returns, with no other wait. Before the fix, `save_dirty` sent the writers a Flush and returned at once, so the chunk could
//! still be waiting in a writer's queue when `/save-all flush` reported done.

use beichen_testkit::TestServer;
use mc_data::math::ChunkPos;
use mc_world::RegionFile;
use beichen_server::gameplay::{EventMask, GameMode};
use beichen_server::server::Server;

#[test]
fn a_chunk_saved_by_save_dirty_is_on_disk_when_it_returns() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 3 201 3 minecraft:stone");
    srv.tick_n(2);
    let world_dir = srv.server.overworld().world.dir.clone();

    let level = srv.server.overworld_mut();
    level.world.save_dirty(&level.world_ticks);
    // save_dirty waits for each writer's Flushed ack and consumes it. An ack left in the channel means it returned before the
    // writers had flushed: the deterministic form of the M3 bug, independent of how fast the writer happens to be.
    // The writers answer within a few ms; 200 ms lets an unwaited flush's acks arrive before the check looks.
    std::thread::sleep(std::time::Duration::from_millis(200));
    let leftover = srv.server.overworld_mut().world.io.drain();
    assert!(
        !leftover.iter().any(|r| matches!(r, beichen_world::chunkio::IoResp::Flushed)),
        "save_dirty returned before the writers flushed: a Flushed ack is still queued"
    );

    let region_dir = world_dir.join("dimensions").join("minecraft").join("overworld").join("region");
    let mut rf = RegionFile::open(&region_dir.join("r.0.0.mca"), &region_dir, false)
        .expect("the region file is on disk when save_dirty returns");
    let mut scratch = mc_world::ReadScratch::new();
    let chunk = rf.read_chunk(ChunkPos::new(0, 0), &mut scratch).expect("read the chunk entry");
    assert!(chunk.is_some(), "the chunk the flush saved is on disk when save_dirty returns");
}

/// M5: a mode's `on_shutdown` write (a donor settings file, the UHC `saves.yml`) is on disk when the stop returns. The write sits
/// behind a slow job in the fs writer, so a stop that returned before draining the writer would return while it is still queued
/// (the drain used to run only at process exit, after `stopped` was logged).
struct ShutdownWrite(std::path::PathBuf);

impl GameMode for ShutdownWrite {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY
    }
    fn on_shutdown(&mut self, _server: &mut Server) {
        let path = self.0.clone();
        beichen_world::fswriter::submit(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            std::fs::write(&path, b"saved").expect("the shutdown write");
        });
    }
}

#[test]
fn a_shutdown_write_is_on_disk_when_the_stop_returns() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let target = srv.server.overworld().world.dir.join("shutdown-probe.dat");
    srv.server.set_game(Box::new(ShutdownWrite(target.clone())));

    beichen_server::tick::save_on_stop(&mut srv.server);

    assert_eq!(
        std::fs::read(&target).ok().as_deref(),
        Some(&b"saved"[..]),
        "the mode's shutdown write is on disk when the stop returns"
    );
}

/// M6: a mode's `on_shutdown` that panics does not skip the final save. The chunk changed before the stop is on disk when the stop
/// returns; before the fix the panic unwound through `save_on_stop` and `save_all` never ran.
struct PanickingShutdown;

impl GameMode for PanickingShutdown {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY
    }
    fn on_shutdown(&mut self, _server: &mut Server) {
        panic!("a shutdown hook that panics");
    }
}

#[test]
fn a_panicking_shutdown_hook_still_leaves_the_world_saved() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 3 201 3 minecraft:stone");
    srv.tick_n(2);
    let world_dir = srv.server.overworld().world.dir.clone();
    srv.server.set_game(Box::new(PanickingShutdown));

    beichen_server::tick::save_on_stop(&mut srv.server);

    let region_dir = world_dir.join("dimensions").join("minecraft").join("overworld").join("region");
    let mut rf = RegionFile::open(&region_dir.join("r.0.0.mca"), &region_dir, false)
        .expect("the region file is on disk after a stop whose hook panicked");
    let mut scratch = mc_world::ReadScratch::new();
    let chunk = rf.read_chunk(ChunkPos::new(0, 0), &mut scratch).expect("read the chunk entry");
    assert!(chunk.is_some(), "the chunk changed before the stop is saved although the hook panicked");
}
