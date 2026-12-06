//! `region-jobs` interface: the host's paced bulk-write queue (`crate::region_jobs`).
//! A guest submits a job and the host paces its writes; the guest's clipboard
//! and undo history live host-side, per owner. Block-entity bytes are a named
//! binary NBT compound, and palette strings are full block states
//! (`minecraft:oak_log[axis=x,...]`), so a schematic round-trips in the guest.

use std::sync::Arc;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use rustc_hash::FxHashSet;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use beichen_state::level::LevelId;
use beichen_state::region_jobs::clipboard::Clipboard;
use beichen_state::region_jobs::clipboard::{state_key, ClipBe};
use beichen_state::region_jobs::job::{Change, Job, Kind};
use beichen_state::region_jobs::pattern::{Mask, Pattern};
use beichen_state::region_jobs::pattern::state_of;
use beichen_state::region_jobs::{self, in_world_bounds_horizontal, JobKind, Region};

use super::{level_id_for, Api};

use super::super::ctx::ServerCtx;
use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// A `region-jobs` submit with its block states already parsed. The WIT layer
/// builds it; [`Api::region_submit`] validates it against the world.
pub enum RegionOp {
    Fill { min: BlockPos, max: BlockPos, pattern: Vec<(f64, BlockState)> },
    Replace { min: BlockPos, max: BlockPos, mask: Vec<String>, pattern: Vec<(f64, BlockState)> },
    SetBlocks(Vec<(BlockPos, BlockState)>),
    Copy { min: BlockPos, max: BlockPos, origin: BlockPos, cut: bool },
    Paste { at: BlockPos, skip_air: bool },
    Undo,
    Redo,
}

impl Api<'_> {
    /// Validate `op` for `owner` in `world` and queue it. Returns the job id.
    pub fn region_submit(&mut self, owner: Uuid, world: &str, op: RegionOp) -> Result<u64, String> {
        match op {
            RegionOp::Undo | RegionOp::Redo => self.region_history(owner, world, matches!(op, RegionOp::Redo)),
            op => {
                let level = level_id_for(self.server, world).ok_or("Unknown world.")?;
                match op {
                    RegionOp::Fill { min, max, pattern } => {
                        let region = self.region_in(level, min, max)?;
                        let pattern = Pattern::from_weighted(pattern)?;
                        let chunks = region.chunks();
                        Ok(self.queue(owner, level, &chunks, Kind::Fill { region, pattern }))
                    }
                    RegionOp::Replace { min, max, mask, pattern } => {
                        let region = self.region_in(level, min, max)?;
                        let mask = Mask::from_entries(&mask)?;
                        let pattern = Pattern::from_weighted(pattern)?;
                        let chunks = region.chunks();
                        Ok(self.queue(owner, level, &chunks, Kind::Replace { region, mask, pattern }))
                    }
                    RegionOp::SetBlocks(pairs) => {
                        if pairs.is_empty() {
                            return Err("Nothing to set.".into());
                        }
                        let max = self.server.core().config.region_jobs.max_blocks;
                        if pairs.len() as u64 > max {
                            return Err(format!("Too many blocks: {} (max {max}).", pairs.len()));
                        }
                        // Out-of-world positions (`isInWorldBoundsHorizontal`,
                        // `Level`) would
                        // pin and generate chunks vanilla refuses to touch.
                        if let Some((p, _)) = pairs.iter().find(|(p, _)| !in_world_bounds_horizontal(p.x, p.z)) {
                            return Err(format!("Position ({}, {}, {}) is outside the world.", p.x, p.y, p.z));
                        }
                        let mut seen = FxHashSet::default();
                        let chunks: Vec<ChunkPos> = pairs
                            .iter()
                            .map(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4))
                            .filter(|c| seen.insert(*c))
                            .collect();
                        Ok(self.queue(owner, level, &chunks, Kind::Set { pairs }))
                    }
                    RegionOp::Copy { min, max, origin, cut } => {
                        let region = self.region_in(level, min, max)?;
                        let chunks = region.chunks();
                        let kind = Kind::Copy {
                            region,
                            origin,
                            cut,
                            blocks: Vec::with_capacity(region.volume() as usize),
                            be: Vec::new(),
                        };
                        Ok(self.queue(owner, level, &chunks, kind))
                    }
                    RegionOp::Paste { at, skip_air } => {
                        let clip = self
                            .server
                            .region_jobs_mut()
                            .session(owner)
                            .and_then(|s| s.clipboard.clone())
                            .ok_or("Nothing copied yet (use //copy).")?;
                        // Cell (0,0,0) lands at `at` plus the clipboard offset.
                        let base = paste_base(at, &clip)?;
                        let target = Region { min: base, w: clip.w, h: clip.h, l: clip.l };
                        // A target entirely above or below the build height can only
                        // no-op (every write is refused): reject it instead of queueing
                        // an empty edit, as `region_in` does for the other ops.
                        let lvl = self.server.level(level);
                        // i64:  can sit near the i32 edges and  is
                        // a validated positive extent, but their sum must not wrap.
                        let y_hi = i64::from(base.y) + i64::from(clip.h) - 1;
                        if y_hi < i64::from(lvl.spec.min_y) || i64::from(base.y) >= i64::from(lvl.spec.max_y) {
                            return Err("The paste target is outside the world's build height.".into());
                        }
                        let chunks = target.chunks();
                        Ok(self.queue(owner, level, &chunks, Kind::Paste { clip, base, skip_air }))
                    }
                    RegionOp::Undo | RegionOp::Redo => unreachable!("handled above"),
                }
            }
        }
    }

    /// `//undo` / `//redo`: the owner's newest entry, which must be in `world`.
    /// The entry is taken off its stack only once the job is queued.
    fn region_history(&mut self, owner: Uuid, world: &str, forward: bool) -> Result<u64, String> {
        if self.server.region_jobs_mut().busy(owner) {
            return Err("Wait for your current edit to finish.".into());
        }
        let target_level = level_id_for(self.server, world);
        let (level, chunks) = {
            let s = self.server.region_jobs_mut().session(owner);
            let entry = s.and_then(|s| if forward { s.redo.last() } else { s.undo.back() });
            let entry = entry.ok_or_else(|| region_jobs::nothing_to_restore(s, forward))?;
            if target_level != Some(entry.level) {
                return Err("Your last edit is in another world.".into());
            }
            (entry.level, chunks_of_changes(&entry.changes))
        };
        let s = self.server.region_jobs_mut().session_mut(owner);
        let history = if forward { s.redo.pop() } else { s.undo.pop_back() }
            .ok_or_else(|| region_jobs::nothing_to_restore(Some(&*s), forward))?;
        Ok(self.queue(owner, level, &chunks, Kind::Restore { history, forward }))
    }

    /// The box `min..=max` clamped to the level's build height, within the
    /// horizontal world bounds, and within the host's block cap.
    fn region_in(&self, level: LevelId, a: BlockPos, b: BlockPos) -> Result<Region, String> {
        let lvl = self.server.level(level);
        let region = Region::from_corners(a, b)
            .ok_or("The box's span does not fit the world (more than 2^31 blocks on an axis).")?
            .clamp_y(lvl.spec.min_y, lvl.spec.max_y)
            .ok_or("The box is outside the world's build height.")?;
        // `Level.isInWorldBoundsHorizontal` (`Level`):
        // a box reaching beyond +/- 30,000,000 would pin and generate chunks
        // vanilla never writes.
        let hi = region.max();
        if !in_world_bounds_horizontal(region.min.x, region.min.z) || !in_world_bounds_horizontal(hi.x, hi.z) {
            return Err("The box is outside the world's bounds.".into());
        }
        let max = self.server.core().config.region_jobs.max_blocks;
        if region.volume() > max {
            return Err(format!("Too many blocks in the box: {} (max {max}).", region.volume()));
        }
        Ok(region)
    }

    fn queue(&mut self, owner: Uuid, level: LevelId, chunks: &[ChunkPos], kind: Kind) -> u64 {
        self.server.region_jobs_mut().session_mut(owner);
        let rng = self.server.game_rng();
        self.server
            .submit_region_job(Job::new(owner, level, kind, rng), chunks)
    }

    /// `(kind, done, total)` of a queued job.
    pub fn region_status(&self, job: u64) -> Option<(JobKind, u64, u64)> {
        self.server.region_jobs().progress(job)
    }

    pub fn region_cancel(&mut self, job: u64) -> bool {
        self.server.cancel_region_job(job)
    }

    pub fn region_clipboard(&self, owner: Uuid) -> Option<Arc<Clipboard>> {
        self.server.region_jobs().session(owner).and_then(|s| s.clipboard.clone())
    }

    /// Replace the owner's clipboard. A box larger than the host's cap is refused.
    pub fn region_set_clipboard(&mut self, owner: Uuid, clip: Clipboard) -> Result<(), String> {
        let max = self.server.core().config.region_jobs.max_blocks;
        if clip.volume() > max {
            return Err(format!("Too many blocks: {} (max {max}).", clip.volume()));
        }
        self.server.region_jobs_mut().session_mut(owner).clipboard = Some(Arc::new(clip));
        Ok(())
    }

    pub fn region_rotate(&mut self, owner: Uuid, turns: u8) -> Result<(), String> {
        let s = self.server.region_jobs_mut().session_mut(owner);
        let rotated = s.clipboard.as_ref().ok_or("Nothing copied yet (use //copy).")?.rotated(turns);
        s.clipboard = Some(Arc::new(rotated));
        Ok(())
    }
}

/// The chunk columns the changed blocks sit in, one entry per distinct column
/// (empty for an empty history). This is NOT one AABB over every change:
/// undoing two distant `SetBlocks` would otherwise pin and generate every
/// column between them — millions of chunks for an edit of two blocks
/// (audit BMC-09b).
fn chunks_of_changes(changes: &[Change]) -> Vec<ChunkPos> {
    let mut seen = FxHashSet::default();
    changes
        .iter()
        .map(|c| ChunkPos::new(c.pos.x >> 4, c.pos.z >> 4))
        .filter(|c| seen.insert(*c))
        .collect()
}

/// The paste target's cell-(0,0,0) position: `at` plus the clipboard offset,
/// in checked arithmetic. Rejects (audit BMC-09c):
/// - an offset sum that does not fit a `BlockPos` (the wrapping base landed
///   outside the pinned chunks, so the write ran unpinned or inverted the box),
/// - a target box whose far corner does not fit a `BlockPos`,
/// - a target box outside the horizontal world bounds (vanilla
///   `isInWorldBoundsHorizontal`, `Level`).
/// Writes above or below the build height no-op per cell (vanilla
/// `Level.setBlock` refuses them), so a paste partially out of the vertical
/// range still lands its in-height cells.
fn paste_base(at: BlockPos, clip: &Clipboard) -> Result<BlockPos, String> {
    let xyz = (
        i64::from(at.x) + i64::from(clip.offset.x),
        i64::from(at.y) + i64::from(clip.offset.y),
        i64::from(at.z) + i64::from(clip.offset.z),
    );
    let fit = |v: i64| i64::from(i32::MIN) <= v && v <= i64::from(i32::MAX);
    if !fit(xyz.0) || !fit(xyz.1) || !fit(xyz.2) {
        return Err("The paste target is outside the world's bounds.".into());
    }
    let base = BlockPos::new(xyz.0 as i32, xyz.1 as i32, xyz.2 as i32);
    // The far horizontal corner: `base + (w - 1)`/`(l - 1)` in i64. The y end
    // may leave the build height (its cells no-op) but must stay a BlockPos.
    let ex = i64::from(base.x) + i64::from(clip.w) - 1;
    let ey = i64::from(base.y) + i64::from(clip.h) - 1;
    let ez = i64::from(base.z) + i64::from(clip.l) - 1;
    if !fit(ex) || !fit(ey) || !fit(ez) {
        return Err("The paste target is outside the world's bounds.".into());
    }
    if !in_world_bounds_horizontal(base.x, base.z) || !in_world_bounds_horizontal(ex as i32, ez as i32) {
        return Err("The paste target is outside the world's bounds.".into());
    }
    Ok(base)
}

pub(crate) fn wit_job_kind(kind: JobKind) -> wit::region_jobs::JobKind {
    match kind {
        JobKind::Fill => wit::region_jobs::JobKind::Fill,
        JobKind::Replace => wit::region_jobs::JobKind::Replace,
        JobKind::SetBlocks => wit::region_jobs::JobKind::SetBlocks,
        JobKind::Copy => wit::region_jobs::JobKind::Copy,
        JobKind::Cut => wit::region_jobs::JobKind::Cut,
        JobKind::Paste => wit::region_jobs::JobKind::Paste,
        JobKind::Undo => wit::region_jobs::JobKind::Undo,
        JobKind::Redo => wit::region_jobs::JobKind::Redo,
    }
}

fn block_pos_in(p: wit::types::BlockPos) -> BlockPos {
    BlockPos::new(p.x, p.y, p.z)
}

fn block_pos_out(p: BlockPos) -> wit::types::BlockPos {
    wit::types::BlockPos { x: p.x, y: p.y, z: p.z }
}

fn weighted(parts: Vec<wit::region_jobs::WeightedState>) -> Result<Vec<(f64, BlockState)>, String> {
    parts.into_iter().map(|w| Ok((w.weight, state_of(&w.state)?))).collect()
}

/// The WIT op as the host op: block states parsed, the rest unchanged.
fn region_op_in(op: wit::region_jobs::RegionOp) -> Result<RegionOp, String> {
    use wit::region_jobs::RegionOp as W;
    Ok(match op {
        W::Fill(f) => RegionOp::Fill {
            min: block_pos_in(f.min),
            max: block_pos_in(f.max),
            pattern: weighted(f.pattern)?,
        },
        W::Replace(r) => RegionOp::Replace {
            min: block_pos_in(r.min),
            max: block_pos_in(r.max),
            mask: r.mask,
            pattern: weighted(r.pattern)?,
        },
        W::SetBlocks(pairs) => RegionOp::SetBlocks(
            pairs
                .into_iter()
                .map(|(p, s)| Ok((block_pos_in(p), state_of(&s)?)))
                .collect::<Result<_, String>>()?,
        ),
        W::Copy(c) => RegionOp::Copy {
            min: block_pos_in(c.min),
            max: block_pos_in(c.max),
            origin: block_pos_in(c.origin),
            cut: c.cut,
        },
        W::Paste(p) => RegionOp::Paste { at: block_pos_in(p.at), skip_air: p.skip_air },
        W::Undo => RegionOp::Undo,
        W::Redo => RegionOp::Redo,
    })
}

/// A host clipboard in the WIT schematic shape: a palette of full block states
/// and one palette index per cell, in Sponge order.
fn volume_out(clip: &Clipboard) -> wit::region_jobs::ClipboardVolume {
    let mut palette: Vec<String> = Vec::new();
    let mut index: FxHashMap<u16, u16> = FxHashMap::default();
    let mut cells = Vec::with_capacity(clip.blocks.len());
    for state in &clip.blocks {
        let i = *index.entry(state.0).or_insert_with(|| {
            palette.push(state_key(*state));
            (palette.len() - 1) as u16
        });
        cells.push(i);
    }
    let block_entities = clip
        .be
        .iter()
        .filter_map(|be: &ClipBe| {
            let mut bytes = Vec::new();
            mc_nbt::binary::write_named("", &be.tag, &mut bytes).ok()?;
            Some((block_pos_out(be.pos), bytes))
        })
        .collect();
    wit::region_jobs::ClipboardVolume {
        width: clip.w,
        height: clip.h,
        length: clip.l,
        offset: block_pos_out(clip.offset),
        palette,
        cells,
        block_entities,
    }
}

/// A WIT clipboard as the host clipboard. Every palette entry, cell and block
/// entity is checked against the box.
fn volume_in(clip: wit::region_jobs::ClipboardVolume, cap: u64) -> Result<Clipboard, String> {
    let (w, h, l) = (clip.width, clip.height, clip.length);
    if w <= 0 || h <= 0 || l <= 0 {
        return Err("The clipboard box must have positive sizes.".into());
    }
    // Checked multiplication (audit BMC-09a): crafted extents wrapped the
    // product down to a small `volume`, so the cell-count check passed for a
    // box whose cells a paste would later index out of (and whose write loop
    // scanned the wrapping positions).
    let volume = [w, h, l]
        .iter()
        .try_fold(1u64, |v, d| v.checked_mul(u64::from(*d as u32)))
        .ok_or("The clipboard volume overflows u64.")?;
    if volume > cap {
        return Err(format!("Too many blocks: {volume} (max {cap})."));
    }
    let volume = volume as usize;
    if clip.palette.len() > 65_536 {
        return Err(format!("Palette of {} states (max 65536).", clip.palette.len()));
    }
    let palette: Vec<BlockState> = clip.palette.iter().map(|s| state_of(s)).collect::<Result<_, _>>()?;
    if clip.cells.len() != volume {
        return Err(format!("{} cells for a {w}x{h}x{l} box.", clip.cells.len()));
    }
    let mut blocks = Vec::with_capacity(volume);
    for &i in &clip.cells {
        let state = palette.get(usize::from(i)).ok_or("Palette index out of range.")?;
        blocks.push(*state);
    }
    let mut be = Vec::with_capacity(clip.block_entities.len());
    for (pos, bytes) in clip.block_entities {
        let pos = block_pos_in(pos);
        if pos.x < 0 || pos.y < 0 || pos.z < 0 || pos.x >= w || pos.y >= h || pos.z >= l {
            return Err(format!("Block entity at ({}, {}, {}) is outside the box.", pos.x, pos.y, pos.z));
        }
        let (_, tag) = mc_nbt::binary::read_named(&bytes).map_err(|e| format!("Block entity NBT: {e}"))?;
        be.push(ClipBe { pos, tag });
    }
    Ok(Clipboard {
        w,
        h,
        l,
        blocks,
        offset: block_pos_in(clip.offset),
        be,
    })
}

fn owner_in(owner: &str) -> Option<Uuid> {
    Uuid::parse_str(owner).ok()
}

impl wit::region_jobs::Host for ServerCtx {
    fn submit(&mut self, owner: String, world: String, op: wit::region_jobs::RegionOp) -> R<Result<u64, String>> {
        let Some(owner) = owner_in(&owner) else { return Ok(Err("Unknown owner.".into())) };
        let op = match region_op_in(op) {
            Ok(op) => op,
            Err(e) => return Ok(Err(e)),
        };
        let mut api = self.api()?;
        Ok(api.region_submit(owner, &world, op))
    }

    fn job_status(&mut self, job: u64) -> R<Option<wit::region_jobs::JobProgress>> {
        let api = self.api()?;
        Ok(api.region_status(job).map(|(kind, done, total)| wit::region_jobs::JobProgress {
            kind: wit_job_kind(kind),
            done,
            total,
        }))
    }

    fn cancel_job(&mut self, job: u64) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.region_cancel(job))
    }

    fn get_clipboard(&mut self, owner: String) -> R<Option<wit::region_jobs::ClipboardVolume>> {
        let Some(owner) = owner_in(&owner) else { return Ok(None) };
        let api = self.api()?;
        Ok(api.region_clipboard(owner).map(|c| volume_out(&c)))
    }

    fn set_clipboard(&mut self, owner: String, clip: wit::region_jobs::ClipboardVolume) -> R<Result<(), String>> {
        let Some(owner) = owner_in(&owner) else { return Ok(Err("Unknown owner.".into())) };
        let cap = {
            let api = self.api()?;
            api.server.core().config.region_jobs.max_blocks
        };
        let clip = match volume_in(clip, cap) {
            Ok(clip) => clip,
            Err(e) => return Ok(Err(e)),
        };
        let mut api = self.api()?;
        Ok(api.region_set_clipboard(owner, clip))
    }

    fn rotate_clipboard(&mut self, owner: String, quarter_turns: u8) -> R<Result<(), String>> {
        let Some(owner) = owner_in(&owner) else { return Ok(Err("Unknown owner.".into())) };
        if !(1..=3).contains(&quarter_turns) {
            return Ok(Err("Quarter turns must be 1, 2 or 3.".into()));
        }
        let mut api = self.api()?;
        Ok(api.region_rotate(owner, quarter_turns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::BlockState;

    fn change(x: i32, z: i32) -> Change {
        Change { pos: BlockPos::new(x, 64, z), old: BlockState::AIR, new: BlockState::AIR }
    }

    /// Audit BMC-09b: the undo of two distant writes pins only the columns the
    /// writes touched. Before the fix one `(lo, hi)` AABB over every change
    /// pinned every column between them — about 2,500 columns for these two
    /// blocks, and millions for a cross-world edit.
    #[test]
    fn distant_changes_pin_only_their_own_columns() {
        let changes = vec![change(0, 0), change(10_000, 10_000)];
        let chunks = chunks_of_changes(&changes);
        assert_eq!(chunks.len(), 2);
        assert!(chunks.contains(&ChunkPos::new(0, 0)));
        assert!(chunks.contains(&ChunkPos::new(10_000 >> 4, 10_000 >> 4)));
    }

    /// Two changes in one column pin it once.
    #[test]
    fn same_column_changes_pin_once() {
        let changes = vec![change(3, 3), change(15, 15), change(0, 15)];
        assert_eq!(chunks_of_changes(&changes).len(), 1);
    }

    #[test]
    fn an_empty_history_pins_nothing() {
        assert!(chunks_of_changes(&[]).is_empty());
    }

    fn clip(w: i32, h: i32, l: i32, offset: BlockPos) -> Clipboard {
        // The validation under test never reads the cells, so the blocks vec
        // stays empty (a crafted extent must not allocate here).
        Clipboard { w, h, l, blocks: Vec::new(), offset, be: Vec::new() }
    }

    /// A paste inside the world keeps its base: cell (0,0,0) at `at + offset`.
    #[test]
    fn an_in_world_paste_keeps_its_base() {
        let c = clip(4, 3, 2, BlockPos::new(-2, 0, -1));
        let base = paste_base(BlockPos::new(100, 64, 100), &c).expect("in world");
        assert_eq!(base, BlockPos::new(98, 64, 99));
    }

    /// Audit BMC-09c: a paste whose target reaches past the horizontal world
    /// bound is rejected. Before the fix the target box was never validated,
    /// so the job pinned whatever wrapped `chunk_columns` came out (often
    /// nothing) and wrote unpinned.
    #[test]
    fn a_paste_past_the_world_edge_is_rejected() {
        let c = clip(16, 2, 16, BlockPos::new(0, 0, 0));
        // Base inside, far corner outside (+x).
        assert!(paste_base(BlockPos::new(29_999_990, 64, 0), &c).is_err());
        // Base already outside.
        assert!(paste_base(BlockPos::new(30_000_000, 64, 0), &c).is_err());
        assert!(paste_base(BlockPos::new(-30_000_005, 64, 0), &c).is_err());
        // Just inside: base at -30M exactly is the first in-bounds column.
        let near = clip(1, 1, 1, BlockPos::new(0, 0, 0));
        assert!(paste_base(BlockPos::new(-30_000_000, 64, 0), &near).is_ok());
    }

    /// Audit BMC-09c: `at + clip.offset` and `base + extent` are checked in
    /// i64; a sum that does not fit a `BlockPos` is rejected instead of
    /// wrapping the target into a different (unpinned) region.
    #[test]
    fn an_overflowing_paste_offset_is_rejected() {
        let c = clip(2, 2, 2, BlockPos::new(i32::MAX, 0, 0));
        assert!(paste_base(BlockPos::new(100, 64, 0), &c).is_err());
        let far = clip(i32::MAX / 2, 2, 2, BlockPos::new(0, 0, 0));
        assert!(paste_base(BlockPos::new(i32::MAX / 2 + 100, 64, 0), &far).is_err());
    }
}

#[cfg(test)]
mod wit_tests {
    use super::*;

    fn volume(w: i32, h: i32, l: i32, cells: usize) -> wit::region_jobs::ClipboardVolume {
        wit::region_jobs::ClipboardVolume {
            width: w,
            height: h,
            length: l,
            offset: wit::types::BlockPos { x: 0, y: 0, z: 0 },
            palette: vec!["minecraft:air".into()],
            cells: vec![0u16; cells],
            block_entities: Vec::new(),
        }
    }

    /// Audit BMC-09a: crafted clipboard extents must not wrap the volume. A
    /// 4194304^3 box is exactly 2^66 cells, which wraps to exactly 0 in u64,
    /// so before the fix an empty cell list passed validation and the host
    /// held a clipboard whose paste would index out of its own cells.
    #[test]
    fn crafted_clipboard_extents_are_rejected() {
        // 4194304 = 2^22; (2^22)^3 = 2^66 == 0 mod 2^64.
        let v = volume(4194304, 4194304, 4194304, 0);
        assert!(volume_in(v, u64::MAX).is_err(), "the wrapped volume must not pass");
    }

    /// A clipboard over the caller's cap is rejected before the cells are read.
    #[test]
    fn an_over_cap_clipboard_is_rejected() {
        let v = volume(200, 200, 200, 8_000_000);
        assert!(volume_in(v, 4_000_000).is_err());
        let v = volume(200, 200, 200, 8_000_000);
        assert!(volume_in(v, 8_000_000).is_ok(), "exactly at the cap passes");
    }

    /// An ordinary clipboard still round-trips in.
    #[test]
    fn a_normal_clipboard_is_accepted() {
        let v = volume(4, 3, 2, 24);
        let c = volume_in(v, 4_000_000).expect("valid clipboard");
        assert_eq!((c.w, c.h, c.l), (4, 3, 2));
        assert_eq!(c.volume(), 24);
    }
}
