//! Pure data structures for queued region jobs (`Job`, `JobKind`, `Kind`,
//! `Change`, `History`, `Recorder`). Execution (`step` / `finish`) lives in
//! `beichen-server::region_jobs`.

use std::sync::Arc;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::Compound;
use mc_random::GameRng;
use rustc_hash::FxHashSet;
use uuid::Uuid;

use crate::level::LevelId;

use super::clipboard::{ClipBe, Clipboard};
use super::pattern::{Mask, Pattern};
use super::region::Region;

/// `Level.setBlock` flags for every job write:
/// `UPDATE_CLIENTS (2) | UPDATE_KNOWN_SHAPE (16) | UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS (256)`.
pub const WRITE_FLAGS: u32 = 2 | 16 | 256;

/// A job's kind, as the `region-job-finished` event names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Fill,
    Replace,
    SetBlocks,
    Copy,
    Cut,
    Paste,
    Undo,
    Redo,
}

/// One block whose state changed: `old` before the job, `new` after it.
#[derive(Clone, Copy, Debug)]
pub struct Change {
    pub pos: BlockPos,
    pub old: BlockState,
    pub new: BlockState,
}

/// One finished, undoable edit.
pub struct History {
    pub level: LevelId,
    pub changes: Vec<Change>,
    pub old_be: Vec<(BlockPos, Compound)>,
    pub new_be: Vec<(BlockPos, Compound)>,
    pub bytes: usize,
}

impl History {
    pub fn new(
        level: LevelId,
        mut changes: Vec<Change>,
        mut old_be: Vec<(BlockPos, Compound)>,
        mut new_be: Vec<(BlockPos, Compound)>,
    ) -> Self {
        changes.shrink_to_fit();
        old_be.shrink_to_fit();
        new_be.shrink_to_fit();
        let be_bytes = |list: &[(BlockPos, Compound)]| {
            list.iter()
                .map(|(_, c)| std::mem::size_of::<(BlockPos, Compound)>() + super::nbt_heap_bytes(c))
                .sum::<usize>()
        };
        let bytes = std::mem::size_of::<Self>()
            + changes.len() * std::mem::size_of::<Change>()
            + be_bytes(&old_be)
            + be_bytes(&new_be);
        Self { level, changes, old_be, new_be, bytes }
    }
}

pub enum Kind {
    Fill { region: Region, pattern: Pattern },
    Replace { region: Region, mask: Mask, pattern: Pattern },
    Set { pairs: Vec<(BlockPos, BlockState)> },
    Copy {
        region: Region,
        origin: BlockPos,
        cut: bool,
        blocks: Vec<BlockState>,
        be: Vec<ClipBe>,
    },
    Paste { clip: Arc<Clipboard>, base: BlockPos, skip_air: bool },
    Restore { history: History, forward: bool },
}

impl Kind {
    pub fn job_kind(&self) -> JobKind {
        match self {
            Kind::Fill { .. } => JobKind::Fill,
            Kind::Replace { .. } => JobKind::Replace,
            Kind::Set { .. } => JobKind::SetBlocks,
            Kind::Copy { cut: true, .. } => JobKind::Cut,
            Kind::Copy { cut: false, .. } => JobKind::Copy,
            Kind::Paste { .. } => JobKind::Paste,
            Kind::Restore { forward: true, .. } => JobKind::Redo,
            Kind::Restore { forward: false, .. } => JobKind::Undo,
        }
    }
}

/// Recording state for a job: captured changes and block entities.
pub struct Recorder {
    pub records: bool,
    pub changes: Vec<Change>,
    pub old_be: Vec<(BlockPos, Compound)>,
    pub new_be: Vec<(BlockPos, Compound)>,
    pub be_seen: FxHashSet<BlockPos>,
    pub changed: u64,
}

impl Recorder {
    pub fn new(records: bool) -> Self {
        Self {
            records,
            changes: Vec::new(),
            old_be: Vec::new(),
            new_be: Vec::new(),
            be_seen: FxHashSet::default(),
            changed: 0,
        }
    }
}

pub struct Job {
    pub id: u64,
    pub owner: Uuid,
    pub level: LevelId,
    pub kind: Kind,
    pub pins: Vec<ChunkPos>,
    pub rng: GameRng,
    pub rec: Recorder,
    pub cursor: u64,
    pub phase: u8,
    pub resident: bool,
}

impl Job {
    pub fn new(owner: Uuid, level: LevelId, kind: Kind, rng: GameRng) -> Self {
        let records = !matches!(kind, Kind::Restore { .. });
        Self {
            id: 0,
            owner,
            level,
            kind,
            pins: Vec::new(),
            rng,
            rec: Recorder::new(records),
            cursor: 0,
            phase: 0,
            resident: false,
        }
    }

    pub fn phase_count(&self) -> u8 {
        match self.kind {
            Kind::Paste { .. } | Kind::Restore { .. } => 2,
            _ => 1,
        }
    }

    pub fn len_of(&self, phase: u8) -> u64 {
        match (&self.kind, phase) {
            (Kind::Fill { region, .. } | Kind::Replace { region, .. } | Kind::Copy { region, .. }, _) => {
                region.volume()
            }
            (Kind::Set { pairs }, _) => pairs.len() as u64,
            (Kind::Paste { clip, .. }, 0) => clip.volume(),
            (Kind::Paste { clip, .. }, _) => clip.be.len() as u64,
            (Kind::Restore { history, .. }, 0) => history.changes.len() as u64,
            (Kind::Restore { history, forward }, _) => {
                let list = if *forward { &history.new_be } else { &history.old_be };
                list.len() as u64
            }
        }
    }

    pub fn is_done(&self) -> bool {
        self.phase >= self.phase_count()
    }

    pub fn progress(&self) -> (u64, u64) {
        let total: u64 = (0..self.phase_count()).map(|p| self.len_of(p)).sum();
        let before: u64 = (0..self.phase.min(self.phase_count())).map(|p| self.len_of(p)).sum();
        (before + self.cursor.min(self.len_of(self.phase)), total)
    }
}
