//! Paced bulk block writes: the host's job engine behind the `region-jobs`
//! WIT interface. This is the FAWE-lite queue WorldEdit used to own, without
//! its commands: a guest decides what to write and the host paces the writes.
//!
//! - Jobs run FIFO per level. Each tick, every level drains an allowance of
//!   writes: the `[region_jobs] blocks_per_tick` cap, shrunk by the measured
//!   cost of one write (the set plus the light it causes) so a tick stays near
//!   [`TARGET_TICK_NS`]. [`TICK_TIME_BUDGET`] is a wall-clock valve on top. A
//!   job finishes before the next one on its level starts.
//! - A job pins its chunks in `World::force_loaded_mode` while it runs, so the
//!   unload sweep cannot drop them mid-edit.
//! - Every write goes through `Server::set_block`, the normal `Level.setBlock`
//!   pipeline, so the Meetups block journal sees it and `LIGHT_FLUSH` settles
//!   the light in the same tick.
//! - Per-owner state (the clipboard and the last [`HISTORY_SIZE`] edits, for
//!   undo) lives here and is dropped on disconnect.
//! - A finished or cancelled job reports to the guests that listen for
//!   `region-job-finished`, once per tick after the drain.
//!
//! Layout: [`region`] cuboid selections in Sponge cell order; [`pattern`]
//! weighted patterns and masks; [`clipboard`] the copied volume and its
//! rotation; [`job`] the queued work.

pub mod job;
pub use beichen_state::region_jobs::{
    Clipboard, EWMA_NEW, FIRST_TICK_SETS, HISTORY_BYTES, HISTORY_SIZE, JobReport,
    MAX_LEVEL_SIZE, Pin, Region, RegionJobs, Session, TARGET_TICK_NS, TICK_TIME_BUDGET,
    chunk_columns, clipboard, in_world_bounds_horizontal, nbt_heap_bytes, nothing_to_restore,
    pattern, push_undo, push_undo_within, region,
};
pub use job::{Change, History, Job, JobKind, JobRunExt, Kind};

use std::time::Instant;

use mc_data::math::ChunkPos;

use crate::gameplay::EventKind;
use crate::server::Server;

/// Pin a job's chunks and queue it. A job whose chunks are not resident yet
/// requests them and waits; it writes nothing until they are. The pins go into
/// `World::force_loaded_mode`, kept apart from `/forceload`'s `force_loaded`,
/// so `//forceload` never inherits a job's chunks and the unload sweeps still
/// skip them. Returns the job id.
pub(crate) fn submit(server: &mut Server, mut job: Job, chunks: &[ChunkPos]) -> u64 {
    server.0.services.region_jobs.last_id += 1;
    job.id = server.0.services.region_jobs.last_id;
    let (id, level) = (job.id, job.level);
    server.0.services.region_jobs.acquire(&mut server.0.worlds.levels[level.0 as usize].world.force_loaded_mode, level, chunks);
    job.pins = chunks.to_vec();
    server.0.services.region_jobs.queues.entry(level.0).or_default().push_back(job);
    id
}

/// Cancel a queued job. Its writes so far stay (recorded for undo), its pins
/// are released, and its report goes out with the next `region-job-finished`
/// dispatch. False when `id` is not queued, or when it is an undo or redo: the
/// history it replays is already off its stack, so it is not cancellable.
pub fn cancel(server: &mut Server, id: u64) -> bool {
    let found = server
        .services.region_jobs
        .queues
        .iter()
        .find_map(|(key, q)| q.iter().position(|j| j.id == id).map(|i| (*key, i)));
    let Some((key, index)) = found else { return false };
    let Some(queue) = server.0.services.region_jobs.queues.get_mut(&key) else { return false };
    if matches!(queue[index].kind.job_kind(), JobKind::Undo | JobKind::Redo) {
        return false;
    }
    let Some(job) = queue.remove(index) else { return false };
    if queue.is_empty() {
        server.0.services.region_jobs.queues.remove(&key);
    }
    let report = job.finish(server, true);
    server.0.services.region_jobs.reports.push(report);
    true
}

/// Writes this tick may drain on one level: the cap, and fewer when the
/// measured per-write cost (drain + light) says the predicted tick would exceed
/// [`TARGET_TICK_NS`].
fn tick_allowance(rj: &RegionJobs, cap: u64) -> u64 {
    let per_write = rj.set_ns + rj.light_ns;
    if per_write <= 0.0 {
        return FIRST_TICK_SETS.min(cap);
    }
    ((TARGET_TICK_NS / per_write) as u64).clamp(1, cap)
}

/// Per-tick drain: each level's FIFO runs at most its allowance of writes (see
/// [`tick_allowance`]) and [`TICK_TIME_BUDGET`] of wall time. A job finishes
/// before the next one on its level starts, so the final world state does not
/// depend on how the budget falls across ticks. Finished jobs report at the
/// end of the tick.
pub fn tick(server: &mut Server) {
    if !server.0.services.region_jobs.queues.is_empty() {
        let cap = u64::from(server.0.core.config.region_jobs.blocks_per_tick.max(1));
        let keys: Vec<u8> = server.0.services.region_jobs.queues.keys().copied().collect();
        for key in keys {
            let Some(mut queue) = server.0.services.region_jobs.queues.remove(&key) else { continue };
            let allowance = tick_allowance(&server.0.services.region_jobs, cap);
            let started = Instant::now();
            let deadline = started + TICK_TIME_BUDGET;
            let mut left = allowance;
            while left > 0 {
                let Some(job) = queue.front_mut() else { break };
                left -= job.step(server, left, deadline);
                if !job.is_done() {
                    break;
                }
                if let Some(job) = queue.pop_front() {
                    let report = job.finish(server, false);
                    server.0.services.region_jobs.reports.push(report);
                }
            }
            let drained = allowance - left;
            if drained > 0 {
                let rj = &mut server.0.services.region_jobs;
                rj.set_ns = ewma(rj.set_ns, started.elapsed().as_nanos() as f64 / drained as f64);
                rj.sets_pending_light += drained;
            }
            if !queue.is_empty() {
                server.0.services.region_jobs.queues.insert(key, queue);
            }
        }
    }
    dispatch_reports(server);
}

/// Hand the finished-job reports to the guests that listen for
/// `region-job-finished`. Runs after the drain, never inside a write.
fn dispatch_reports(server: &mut Server) {
    let reports = std::mem::take(&mut server.0.services.region_jobs.reports);
    if reports.is_empty() || !server.listens(EventKind::RegionJobFinished) {
        return;
    }
    for report in &reports {
        let mut g = server.0.services.game.take();
        if let Some(g) = g.as_mut() {
            g.on_region_job_finished(server, report);
        }
        server.0.services.game = g;
    }
}

/// `LIGHT_FLUSH` system: the normal light flush, timed, so the next tick's
/// drain learns what light costs per write it drained.
pub fn light_flush(server: &mut Server) {
    let started = Instant::now();
    crate::world::light_glue::flush_light_updates(server);
    let rj = &mut server.0.services.region_jobs;
    if rj.sets_pending_light > 0 {
        let per_write = started.elapsed().as_nanos() as f64 / rj.sets_pending_light as f64;
        rj.light_ns = ewma(rj.light_ns, per_write);
        rj.sets_pending_light = 0;
    }
}

/// Blend a new per-write sample into an average (the first sample is taken as is).
fn ewma(avg: f64, sample: f64) -> f64 {
    if avg <= 0.0 {
        sample
    } else {
        avg * (1.0 - EWMA_NEW) + sample * EWMA_NEW
    }
}

/// Chunk columns covering the inclusive block box `[min, max]` (x/z only).


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_tick_drains_a_small_batch() {
        let rj = RegionJobs::default();
        assert_eq!(tick_allowance(&rj, 50_000), FIRST_TICK_SETS);
        assert_eq!(tick_allowance(&rj, 10), 10);
    }

    #[test]
    fn a_tick_stays_near_the_target_cost() {
        // About 3 us per write (set plus light): 10 ms is about 3,300 writes.
        let rj = RegionJobs { set_ns: 2_000.0, light_ns: 1_000.0, ..Default::default() };
        let a = tick_allowance(&rj, 50_000);
        assert!((a as f64) * 3_000.0 <= TARGET_TICK_NS, "allowance {a}");
        assert!(a > 0 && a < 50_000);
    }

    #[test]
    fn the_cap_bounds_a_cheap_job() {
        let rj = RegionJobs { set_ns: 1.0, light_ns: 0.0, ..Default::default() };
        assert_eq!(tick_allowance(&rj, 50_000), 50_000);
    }

    #[test]
    fn a_million_block_job_spans_many_ticks_at_the_target_cost() {
        let rj = RegionJobs { set_ns: 2_000.0, light_ns: 1_000.0, ..Default::default() };
        let per_tick = tick_allowance(&rj, 50_000);
        let ticks = 1_000_000u64.div_ceil(per_tick);
        assert!(ticks > 20, "{ticks} ticks at {per_tick} writes per tick");
    }

    fn entry(cells: usize) -> History {
        let change = Change { pos: mc_data::math::BlockPos::new(0, 64, 0), old: mc_data::block::BlockState::AIR, new: mc_data::block::BlockState::AIR };
        History::new(crate::level::LevelId(0), vec![change; cells], Vec::new(), Vec::new())
    }

    /// R6-81: ten entries of up to `max_blocks` cells each were kept with no byte bound. The oldest entries now
    /// go first once the owner's history passes the budget, and the count of discarded edits is kept.
    #[test]
    fn the_oldest_undo_entries_are_evicted_past_the_byte_budget() {
        let one = entry(1000).bytes;
        let budget = 3 * one + one / 2;
        let mut s = Session::default();
        for _ in 0..5 {
            push_undo_within(&mut s, entry(1000), budget);
        }
        assert_eq!(s.undo.len(), 3, "only whole entries within the budget stay");
        assert_eq!(s.dropped_undo, 2);
        assert!(s.undo.iter().map(|h| h.bytes).sum::<usize>() <= budget);
    }

    /// Redo entries count against the same budget, and go before the newest edit.
    #[test]
    fn redo_entries_share_the_budget_and_go_before_the_newest_edit() {
        let one = entry(1000).bytes;
        let mut s = Session::default();
        s.redo.push(entry(1000));
        s.redo.push(entry(1000));
        push_undo_within(&mut s, entry(1000), 2 * one + one / 2);
        assert_eq!(s.undo.len(), 1);
        assert_eq!(s.redo.len(), 1, "the older redo entry went");
        assert_eq!((s.dropped_undo, s.dropped_redo), (0, 1));
    }

    /// One edit over the whole budget cannot be kept: it is discarded, and `//undo` says why.
    #[test]
    fn an_edit_over_the_budget_is_discarded_and_undo_explains() {
        let mut s = Session::default();
        push_undo_within(&mut s, entry(1000), 100);
        assert!(s.undo.is_empty());
        assert_eq!(s.dropped_undo, 1);
        let msg = nothing_to_restore(Some(&s), false);
        assert!(msg.starts_with("Nothing to undo: 1 earlier edit(s) were discarded"), "{msg}");
        assert_eq!(nothing_to_restore(Some(&Session::default()), false), "Nothing to undo.");
        assert_eq!(nothing_to_restore(None, true), "Nothing to redo.");
    }

    /// The entry cap still holds, and counts what it drops.
    #[test]
    fn the_entry_cap_counts_dropped_edits() {
        let mut s = Session::default();
        for _ in 0..HISTORY_SIZE + 3 {
            push_undo_within(&mut s, entry(1), usize::MAX);
        }
        assert_eq!(s.undo.len(), HISTORY_SIZE);
        assert_eq!(s.dropped_undo, 3);
    }

    /// Block-entity NBT is counted: a history holding a large container compound weighs more than its cells.
    #[test]
    fn block_entity_nbt_counts_against_an_entry() {
        let mut chest = mc_nbt::Compound::new();
        chest.put_str("id", "minecraft:chest");
        chest.insert("big", mc_nbt::Tag::String("x".repeat(10_000)));
        let with_be = History::new(crate::level::LevelId(0), Vec::new(), vec![(mc_data::math::BlockPos::new(0, 64, 0), chest)], Vec::new());
        assert!(with_be.bytes >= 10_000, "{}", with_be.bytes);
    }

    /// A new edit clears redo and the count of redo entries discarded with it, so a later `//redo` does not claim
    /// edits were discarded that no longer exist.
    #[test]
    fn a_new_edit_resets_the_discarded_redo_count() {
        let mut s = Session::default();
        s.dropped_redo = 2;
        s.redo.push(entry(1));
        assert!(nothing_to_restore(Some(&s), true).starts_with("Nothing to redo: 2 earlier edit(s)"));
        s.clear_redo();
        assert!(s.redo.is_empty());
        assert_eq!(nothing_to_restore(Some(&s), true), "Nothing to redo.");
    }

    /// The recorder's vectors keep the slack of their doubling growth; a stored history trims it, so the
    /// counted bytes are the held bytes.
    #[test]
    fn a_stored_history_holds_no_spare_capacity() {
        let change = Change { pos: mc_data::math::BlockPos::new(0, 64, 0), old: mc_data::block::BlockState::AIR, new: mc_data::block::BlockState::AIR };
        let mut changes = Vec::with_capacity(100_000);
        changes.extend(std::iter::repeat(change).take(10));
        let h = History::new(crate::level::LevelId(0), changes, Vec::new(), Vec::new());
        assert!(h.changes.capacity() < 1000, "{}", h.changes.capacity());
    }
}
