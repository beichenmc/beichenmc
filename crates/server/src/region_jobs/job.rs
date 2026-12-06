//! Server-side region-job execution (`step` / `finish`) over pure data types
//! from `beichen_state::region_jobs::job`.

use std::time::Instant;

use beichen_world::state::BlockEntityLoad;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use uuid::Uuid;

pub use beichen_state::region_jobs::job::{
    Change, History, Job, JobKind, Kind, Recorder, WRITE_FLAGS,
};

use crate::level::LevelId;
use crate::server::Server;

use super::clipboard::Clipboard;
use super::{JobReport, push_undo};

trait RecorderRunExt {
    fn write(&mut self, server: &mut Server, level: LevelId, pos: BlockPos, state: BlockState);
    fn capture_be(&mut self, server: &Server, level: LevelId, pos: BlockPos);
}

impl RecorderRunExt for Recorder {
    fn write(&mut self, server: &mut Server, level: LevelId, pos: BlockPos, state: BlockState) {
        let old = server.get_block(level, pos);
        if old == state {
            return;
        }
        if self.records {
            self.capture_be(server, level, pos);
        }
        if server.set_block(level, pos, state, WRITE_FLAGS).is_some() {
            self.changed += 1;
            if self.records {
                self.changes.push(Change { pos, old, new: state });
            }
        }
    }

    fn capture_be(&mut self, server: &Server, level: LevelId, pos: BlockPos) {
        if !self.records || self.be_seen.contains(&pos) {
            return;
        }
        if let Some(tag) = server.level(level).world.live_block_entity(pos) {
            self.be_seen.insert(pos);
            self.old_be.push((pos, tag.into_owned()));
        }
    }
}

pub trait JobRunExt {
    fn chunks_ready(&mut self, server: &mut Server) -> bool;
    fn step(&mut self, server: &mut Server, budget: u64, deadline: Instant) -> u64;
    fn run_one(&mut self, server: &mut Server);
    fn finish(self, server: &mut Server, cancelled: bool) -> JobReport;
}

impl JobRunExt for Job {
    fn chunks_ready(&mut self, server: &mut Server) -> bool {
        if self.resident {
            return true;
        }
        let world = &mut server.0.worlds.levels[self.level.0 as usize].world;
        let mut all = true;
        for &cp in &self.pins {
            if world.chunk(cp).is_none() {
                world.request_load(cp);
                all = false;
            }
        }
        self.resident = all;
        all
    }

    fn step(&mut self, server: &mut Server, budget: u64, deadline: Instant) -> u64 {
        if !self.chunks_ready(server) {
            return 0;
        }
        let mut done = 0u64;
        while done < budget && !self.is_done() {
            if done & 63 == 63 && Instant::now() >= deadline {
                break;
            }
            let len = self.len_of(self.phase);
            if self.cursor >= len {
                self.phase += 1;
                self.cursor = 0;
                continue;
            }
            self.run_one(server);
            self.cursor += 1;
            done += 1;
        }
        while !self.is_done() && self.cursor >= self.len_of(self.phase) {
            self.phase += 1;
            self.cursor = 0;
        }
        done
    }

    fn run_one(&mut self, server: &mut Server) {
        let idx = self.cursor;
        let level = self.level;
        match &mut self.kind {
            Kind::Fill { region, pattern } => {
                let pos = region.pos_at(idx);
                let state = pattern.pick(&mut self.rng);
                self.rec.write(server, level, pos, state);
            }
            Kind::Replace { region, mask, pattern } => {
                let pos = region.pos_at(idx);
                if mask.matches(server.get_block(level, pos)) {
                    let state = pattern.pick(&mut self.rng);
                    self.rec.write(server, level, pos, state);
                }
            }
            Kind::Set { pairs } => {
                let (pos, state) = pairs[idx as usize];
                self.rec.write(server, level, pos, state);
            }
            Kind::Copy { region, cut, blocks, be, .. } => {
                let pos = region.pos_at(idx);
                let state = server.get_block(level, pos);
                blocks.push(state);
                if state.block().block_entity_type().is_some() {
                    if let Some(tag) = server.level(level).world.live_block_entity(pos) {
                        let mut tag = tag.into_owned();
                        tag.remove("x");
                        tag.remove("y");
                        tag.remove("z");
                        be.push(super::clipboard::ClipBe {
                            pos: region.rel(pos),
                            tag,
                        });
                    }
                }
                if *cut && !state.is_air() {
                    self.rec.write(server, level, pos, BlockState::AIR);
                }
            }
            Kind::Paste { clip, base, skip_air } => {
                if self.phase == 0 {
                    let state = clip.blocks[idx as usize];
                    if *skip_air && state.is_air() {
                        return;
                    }
                    let (x, y, z) = clip.coords(idx as usize);
                    self.rec.write(
                        server,
                        level,
                        BlockPos::new(base.x + x, base.y + y, base.z + z),
                        state,
                    );
                } else {
                    let entry = &clip.be[clip.be.len() - 1 - idx as usize];
                    let pos = BlockPos::new(
                        base.x + entry.pos.x,
                        base.y + entry.pos.y,
                        base.z + entry.pos.z,
                    );
                    let is_be_block = server.get_block(level, pos).block().block_entity_type().is_some();
                    if !is_be_block {
                        return;
                    }
                    self.rec.capture_be(server, level, pos);
                    let mut tag = entry.tag.clone();
                    tag.insert("x", Tag::Int(pos.x));
                    tag.insert("y", Tag::Int(pos.y));
                    tag.insert("z", Tag::Int(pos.z));
                    if self.rec.records {
                        self.rec.new_be.push((pos, tag.clone()));
                    }
                    server.level_mut(level).world.replace_block_entity(
                        pos,
                        tag,
                        BlockEntityLoad::Fresh,
                    );
                }
            }
            Kind::Restore { history, forward } => {
                if self.phase == 0 {
                    let change = history.changes[idx as usize];
                    let target = if *forward { change.new } else { change.old };
                    if server.get_block(level, change.pos) != target {
                        if server.set_block(level, change.pos, target, WRITE_FLAGS).is_some() {
                            self.rec.changed += 1;
                        }
                    }
                } else {
                    let list = if *forward { &history.new_be } else { &history.old_be };
                    let (pos, tag) = &list[list.len() - 1 - idx as usize];
                    server.level_mut(level).world.replace_block_entity(
                        *pos,
                        tag.clone(),
                        BlockEntityLoad::Fresh,
                    );
                }
            }
        }
    }

    fn finish(self, server: &mut Server, cancelled: bool) -> JobReport {
        let (id, owner, level, kind, pins, mut rec) =
            (self.id, self.owner, self.level, self.kind, self.pins, self.rec);
        let force = &mut server.0.worlds.levels[level.0 as usize].world.force_loaded_mode;
        server.0.services.region_jobs.release(force, level, &pins);
        let job_kind = kind.job_kind();
        let changed = rec.changed;
        let count = match kind {
            Kind::Restore { history, forward } => {
                if let Some(s) = server.0.services.region_jobs.sessions.get_mut(&owner) {
                    if forward {
                        push_undo(s, history);
                    } else {
                        s.redo.push(history);
                    }
                }
                changed
            }
            Kind::Copy { region, origin, cut, blocks, be } => {
                let read = blocks.len() as u64;
                if !cancelled {
                    let clip = Clipboard {
                        w: region.w,
                        h: region.h,
                        l: region.l,
                        offset: BlockPos::new(
                            region.min.x - origin.x,
                            region.min.y - origin.y,
                            region.min.z - origin.z,
                        ),
                        blocks,
                        be,
                    };
                    if let Some(s) = server.0.services.region_jobs.sessions.get_mut(&owner) {
                        s.clipboard = Some(std::sync::Arc::new(clip));
                    }
                }
                if cut {
                    record_edit(server, owner, level, rec.changes, rec.old_be, rec.new_be);
                }
                read
            }
            Kind::Paste { .. } => {
                rec.new_be.reverse();
                record_edit(server, owner, level, rec.changes, rec.old_be, rec.new_be);
                changed
            }
            Kind::Fill { .. } | Kind::Replace { .. } | Kind::Set { .. } => {
                record_edit(server, owner, level, rec.changes, rec.old_be, rec.new_be);
                changed
            }
        };
        JobReport { job: id, owner, kind: job_kind, changed: count, cancelled }
    }
}

fn record_edit(
    server: &mut Server,
    owner: Uuid,
    level: LevelId,
    changes: Vec<Change>,
    old_be: Vec<(BlockPos, Compound)>,
    new_be: Vec<(BlockPos, Compound)>,
) {
    if changes.is_empty() && old_be.is_empty() && new_be.is_empty() {
        return;
    }
    let history = History::new(level, changes, old_be, new_be);
    if let Some(s) = server.0.services.region_jobs.sessions.get_mut(&owner) {
        s.clear_redo();
        push_undo(s, history);
    }
}
