//! Pure region-job data, sessions, clipboards, patterns, regions, and queue
//! bookkeeping (`RegionJobs`). Tick execution lives in `beichen-server::region_jobs`.

pub mod clipboard;
pub mod job;
pub mod pattern;
pub mod region;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use mc_data::math::ChunkPos;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::level::LevelId;

pub use clipboard::Clipboard;
pub use job::{Change, History, Job, JobKind, Kind, Recorder, WRITE_FLAGS};
pub use region::Region;

pub const MAX_LEVEL_SIZE: i32 = 30_000_000;

pub fn in_world_bounds_horizontal(x: i32, z: i32) -> bool {
    x >= -MAX_LEVEL_SIZE && z >= -MAX_LEVEL_SIZE && x < MAX_LEVEL_SIZE && z < MAX_LEVEL_SIZE
}

pub fn chunk_columns(min: mc_data::math::BlockPos, max: mc_data::math::BlockPos) -> Vec<ChunkPos> {
    let mut out = Vec::new();
    for cx in (min.x >> 4)..=(max.x >> 4) {
        for cz in (min.z >> 4)..=(max.z >> 4) {
            out.push(ChunkPos::new(cx, cz));
        }
    }
    out
}

pub const HISTORY_SIZE: usize = 10;
pub const HISTORY_BYTES: usize = 128 << 20;
pub const TARGET_TICK_NS: f64 = 10_000_000.0;
pub const TICK_TIME_BUDGET: Duration = Duration::from_millis(12);
pub const FIRST_TICK_SETS: u64 = 64;
pub const EWMA_NEW: f64 = 0.2;

#[derive(Default)]
pub struct Session {
    pub clipboard: Option<Arc<Clipboard>>,
    pub undo: VecDeque<History>,
    pub redo: Vec<History>,
    pub dropped_undo: u32,
    pub dropped_redo: u32,
}

impl Session {
    pub fn clear_redo(&mut self) {
        self.redo.clear();
        self.dropped_redo = 0;
    }
}

pub fn push_undo(s: &mut Session, history: History) {
    push_undo_within(s, history, HISTORY_BYTES);
}

pub fn push_undo_within(s: &mut Session, history: History, budget: usize) {
    s.undo.push_back(history);
    while s.undo.len() > HISTORY_SIZE {
        s.undo.pop_front();
        s.dropped_undo += 1;
    }
    let mut total: usize =
        s.undo.iter().map(|h| h.bytes).sum::<usize>() + s.redo.iter().map(|h| h.bytes).sum::<usize>();
    while total > budget {
        let freed = if s.undo.len() > 1 {
            s.dropped_undo += 1;
            s.undo.pop_front().map_or(0, |h| h.bytes)
        } else if !s.redo.is_empty() {
            s.dropped_redo += 1;
            s.redo.remove(0).bytes
        } else if let Some(h) = s.undo.pop_front() {
            s.dropped_undo += 1;
            h.bytes
        } else {
            break;
        };
        total -= freed;
    }
}

pub fn nothing_to_restore(s: Option<&Session>, forward: bool) -> String {
    let dropped = s.map_or(0, |s| if forward { s.dropped_redo } else { s.dropped_undo });
    let verb = if forward { "redo" } else { "undo" };
    if dropped == 0 {
        return format!("Nothing to {verb}.");
    }
    format!(
        "Nothing to {verb}: {dropped} earlier edit(s) were discarded to keep your history within \
         {HISTORY_SIZE} edits and {} MiB.",
        HISTORY_BYTES >> 20
    )
}

pub fn nbt_heap_bytes(c: &mc_nbt::Compound) -> usize {
    c.iter()
        .map(|(k, t)| {
            std::mem::size_of::<String>()
                + k.len()
                + std::mem::size_of::<mc_nbt::Tag>()
                + 16
                + tag_heap_bytes(t)
        })
        .sum()
}

fn tag_heap_bytes(t: &mc_nbt::Tag) -> usize {
    use mc_nbt::Tag;
    match t {
        Tag::String(s) => s.len(),
        Tag::ByteArray(v) => v.len(),
        Tag::IntArray(v) => v.len() * 4,
        Tag::LongArray(v) => v.len() * 8,
        Tag::List(l) => l.0.iter().map(|t| std::mem::size_of::<Tag>() + tag_heap_bytes(t)).sum(),
        Tag::Compound(c) => nbt_heap_bytes(c),
        _ => 0,
    }
}

#[derive(Default)]
pub struct Pin {
    pub refs: u32,
    pub owned: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct JobReport {
    pub job: u64,
    pub owner: Uuid,
    pub kind: JobKind,
    pub changed: u64,
    pub cancelled: bool,
}

#[derive(Default)]
pub struct RegionJobs {
    pub sessions: FxHashMap<Uuid, Session>,
    pub queues: BTreeMap<u8, VecDeque<Job>>,
    pub pins: FxHashMap<(u8, ChunkPos), Pin>,
    pub last_id: u64,
    pub reports: Vec<JobReport>,
    pub set_ns: f64,
    pub light_ns: f64,
    pub sets_pending_light: u64,
}

impl RegionJobs {
    pub fn session_mut(&mut self, owner: Uuid) -> &mut Session {
        self.sessions.entry(owner).or_default()
    }

    pub fn session(&self, owner: Uuid) -> Option<&Session> {
        self.sessions.get(&owner)
    }

    pub fn forget(&mut self, owner: Uuid) {
        self.sessions.remove(&owner);
    }

    pub fn is_idle(&self) -> bool {
        self.queues.values().all(|q| q.is_empty())
    }

    pub fn busy(&self, owner: Uuid) -> bool {
        self.queues.values().any(|q| q.iter().any(|j| j.owner == owner))
    }

    pub fn progress(&self, id: u64) -> Option<(JobKind, u64, u64)> {
        self.queues.values().flatten().find(|j| j.id == id).map(|j| {
            let (done, total) = j.progress();
            (j.kind.job_kind(), done, total)
        })
    }

    pub fn acquire(&mut self, force: &mut FxHashSet<ChunkPos>, level: LevelId, chunks: &[ChunkPos]) {
        for &cp in chunks {
            let pin = self.pins.entry((level.0, cp)).or_default();
            if pin.refs == 0 {
                pin.owned = force.insert(cp);
            }
            pin.refs += 1;
        }
    }

    pub fn release(&mut self, force: &mut FxHashSet<ChunkPos>, level: LevelId, chunks: &[ChunkPos]) {
        for &cp in chunks {
            let key = (level.0, cp);
            let Some(pin) = self.pins.get_mut(&key) else { continue };
            pin.refs -= 1;
            if pin.refs == 0 {
                if pin.owned {
                    force.remove(&cp);
                }
                self.pins.remove(&key);
            }
        }
    }

    pub fn record_set_cost(&mut self, sets: u64, elapsed_ns: u64) {
        if sets == 0 {
            return;
        }
        let sample = elapsed_ns as f64 / sets as f64;
        self.set_ns = if self.set_ns == 0.0 {
            sample
        } else {
            self.set_ns * (1.0 - EWMA_NEW) + sample * EWMA_NEW
        };
    }

    pub fn record_light_cost(&mut self, sets: u64, elapsed_ns: u64) {
        if sets == 0 {
            return;
        }
        let sample = elapsed_ns as f64 / sets as f64;
        self.light_ns = if self.light_ns == 0.0 {
            sample
        } else {
            self.light_ns * (1.0 - EWMA_NEW) + sample * EWMA_NEW
        };
    }

    pub fn allowance(&self, cap: u64) -> u64 {
        let cap = cap.max(1);
        let cost = self.set_ns + self.light_ns;
        if cost <= 0.0 {
            return FIRST_TICK_SETS.min(cap);
        }
        ((TARGET_TICK_NS / cost) as u64).clamp(1, cap)
    }
}
