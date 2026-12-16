//! Spatial index, per-viewer chunk visibility mask, and reverse-seen index for [`crate::Server::entity_sync_tick`].
//!
//! Vanilla's `ChunkMap.move` re-evaluates every moving player against tracked entities. Scanning all `P` players
//! and all `E` tracked entities per dirty mover costs `O((D + V) * (P + E))` pair checks per tick, dominated by
//! `TrackedEntity::seen_by.contains(&cid)` and `Player::is_chunk_tracked` hash probes.
//!
//! This module keeps the exact `can_track` + `hideEntity` visibility predicate (`beichen_player::entity::can_track`)
//! while narrowing candidates with a per-tick `64x64`-block CSR spatial grid, replacing per-pair `ChunkPos` hash
//! probes with a view-fullness fast path / stack bitset (`ChunkSeenMask`), and checking removals only against the
//! entities a viewer actually sees (`viewer_seeing`).

use std::sync::LazyLock;

use beichen_player::chunk_stream::TrackingView;
use beichen_player::entity::{Broadcast, Change, EntitySnap};
use beichen_player::Player;
use mc_data::math::{ChunkPos, Vec3};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::level::LevelId;

/// Macro-cell shift (`2^6 = 64` blocks = 4x4 chunks), matching `MobQueryIndex`.
const CELL_SHIFT: i32 = 6;
/// Max `view_distance` supported by the compact bitset (`(2 * 32 + 3)^2 = 4489 <= 72 * 64 = 4608`).
const MAX_MASK_VD: i32 = 32;

/// Number of chunks inside `TrackingView` for `vd = 0..=32`. Since `PlayerChunkSender` only ever inserts
/// chunks inside `view` and removes leaving chunks via `TrackingView::difference`, `seen.len() == count`
/// means every chunk inside `view` is tracked.
#[inline]
fn view_chunk_count(vd: i32) -> Option<usize> {
    static COUNTS: LazyLock<[usize; 33]> = LazyLock::new(|| {
        let mut arr = [0usize; 33];
        for vd in 1..=32i32 {
            let v = TrackingView { center: ChunkPos::new(0, 0), view_distance: vd };
            let mut c = 0usize;
            v.for_each(|_| c += 1);
            arr[vd as usize] = c;
        }
        arr
    });
    (0..=32).contains(&vd).then(|| COUNTS[vd as usize])
}

#[inline]
pub fn cell_of(x: f64, z: f64) -> Option<(i32, i32)> {
    if !x.is_finite() || !z.is_finite() {
        return None;
    }
    let bx = x.floor().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
    let bz = z.floor().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
    Some((bx >> CELL_SHIFT, bz >> CELL_SHIFT))
}

#[inline]
pub fn cell_range(pos: Vec3, radius: f64) -> Option<(i32, i32, i32, i32)> {
    if !pos.x.is_finite() || !pos.z.is_finite() || !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let min_x = (pos.x - radius).floor().clamp(i32::MIN as f64, i32::MAX as f64) as i32 >> CELL_SHIFT;
    let max_x = (pos.x + radius).floor().clamp(i32::MIN as f64, i32::MAX as f64) as i32 >> CELL_SHIFT;
    let min_z = (pos.z - radius).floor().clamp(i32::MIN as f64, i32::MAX as f64) as i32 >> CELL_SHIFT;
    let max_z = (pos.z + radius).floor().clamp(i32::MIN as f64, i32::MAX as f64) as i32 >> CELL_SHIFT;
    Some((min_x, max_x, min_z, max_z))
}

/// Compact variant backing [`ChunkSeenMask`]: avoids allocating or zero-filling
/// a 576-byte `[u64; 72]` array on every player in the 99% `Empty` / `AllInView`
/// steady state, allocating a right-sized `Box<[u64]>` only while chunks are
/// actively streaming into a player's view.
#[derive(Clone)]
enum ChunkSeenMaskKind {
    Empty,
    AllInView(TrackingView),
    Fallback,
    Bits {
        min_x: i32,
        min_z: i32,
        side: u16,
        words: Box<[u64]>,
    },
}

/// Fast `Player::is_chunk_tracked` predicate:
/// - `AllInView`: every chunk in `view` is in `chunk_sender.seen`, so `view.contains(cx, cz)` suffices.
/// - `Empty`: `chunk_sender.seen` is empty.
/// - `Bits`: right-sized boxed bitset of `view` built once per viewer while chunks are still streaming in.
#[derive(Clone)]
pub struct ChunkSeenMask {
    pub empty: bool,
    kind: ChunkSeenMaskKind,
}

impl ChunkSeenMask {
    pub fn from_player(p: &Player) -> Self {
        let vd = p.view.view_distance;
        if vd <= 0 || p.chunk_sender.seen.is_empty() {
            return Self { empty: true, kind: ChunkSeenMaskKind::Empty };
        }
        if view_chunk_count(vd).is_some_and(|full| p.chunk_sender.seen.len() == full) {
            return Self { empty: false, kind: ChunkSeenMaskKind::AllInView(p.view) };
        }
        if vd > MAX_MASK_VD {
            return Self { empty: false, kind: ChunkSeenMaskKind::Fallback };
        }
        let min_x = p.view.center.x - vd - 1;
        let min_z = p.view.center.z - vd - 1;
        let side = (2 * vd + 3) as usize;
        let n_words = (side * side).div_ceil(64);
        let mut words = vec![0u64; n_words].into_boxed_slice();
        let mut any = false;
        for pos in p.chunk_sender.seen.iter() {
            if p.view.contains(pos.x, pos.z) {
                let dx = (pos.x - min_x) as usize;
                let dz = (pos.z - min_z) as usize;
                if dx < side && dz < side {
                    let idx = dx * side + dz;
                    words[idx >> 6] |= 1u64 << (idx & 63);
                    any = true;
                }
            }
        }
        if !any {
            return Self { empty: true, kind: ChunkSeenMaskKind::Empty };
        }
        Self {
            empty: false,
            kind: ChunkSeenMaskKind::Bits { min_x, min_z, side: side as u16, words },
        }
    }

    #[inline(always)]
    pub fn contains(&self, pos: ChunkPos, player: &Player) -> bool {
        match &self.kind {
            ChunkSeenMaskKind::Empty => false,
            ChunkSeenMaskKind::AllInView(view) => view.contains(pos.x, pos.z),
            ChunkSeenMaskKind::Fallback => player.is_chunk_tracked(pos),
            ChunkSeenMaskKind::Bits { min_x, min_z, side, words } => {
                Self::contains_bits(*min_x, *min_z, *side as usize, words, pos)
            }
        }
    }

    #[inline(always)]
    pub fn contains_or_lookup(&self, pos: ChunkPos, cid: i32, players: &FxHashMap<i32, Player>) -> bool {
        match &self.kind {
            ChunkSeenMaskKind::Empty => false,
            ChunkSeenMaskKind::AllInView(view) => view.contains(pos.x, pos.z),
            ChunkSeenMaskKind::Fallback => players.get(&cid).is_some_and(|p| p.is_chunk_tracked(pos)),
            ChunkSeenMaskKind::Bits { min_x, min_z, side, words } => {
                Self::contains_bits(*min_x, *min_z, *side as usize, words, pos)
            }
        }
    }

    #[inline(always)]
    fn contains_bits(min_x: i32, min_z: i32, side: usize, words: &[u64], pos: ChunkPos) -> bool {
        let dx = pos.x - min_x;
        let dz = pos.z - min_z;
        if dx < 0 || dz < 0 {
            return false;
        }
        let (ux, uz) = (dx as usize, dz as usize);
        if ux >= side || uz >= side {
            return false;
        }
        let idx = ux * side + uz;
        (words[idx >> 6] & (1u64 << (idx & 63))) != 0
    }
}

#[derive(Clone, Copy, Default)]
struct CellSpan {
    start: u32,
    len: u32,
    cursor: u32,
}

/// Reusable CSR spatial grid keyed by `(LevelId, cell_x, cell_z)` storing `u32` indices into an external slice.
#[derive(Default)]
pub struct SpatialGrid {
    cells: FxHashMap<(LevelId, i32, i32), CellSpan>,
    placements: Vec<(u32, LevelId, i32, i32)>,
    items: Vec<u32>,
}

impl SpatialGrid {
    pub fn clear(&mut self) {
        self.cells.clear();
        self.placements.clear();
        self.items.clear();
    }

    pub fn push(&mut self, index: u32, level: LevelId, pos: Vec3) {
        if let Some((cx, cz)) = cell_of(pos.x, pos.z) {
            self.cells.entry((level, cx, cz)).or_default().len += 1;
            self.placements.push((index, level, cx, cz));
        }
    }

    pub fn finish(&mut self) {
        let mut off = 0u32;
        for span in self.cells.values_mut() {
            span.start = off;
            span.cursor = off;
            off += span.len;
        }
        self.items.resize(off as usize, 0);
        for &(idx, level, cx, cz) in &self.placements {
            let span = self.cells.get_mut(&(level, cx, cz)).expect("cell counted");
            self.items[span.cursor as usize] = idx;
            span.cursor += 1;
        }
    }

    #[inline]
    pub fn cell(&self, level: LevelId, cx: i32, cz: i32) -> &[u32] {
        self.cells
            .get(&(level, cx, cz))
            .map_or(&[], |s| &self.items[s.start as usize..(s.start + s.len) as usize])
    }
}

#[derive(Clone, Copy)]
pub struct PlayerSnap {
    pub cid: i32,
    pub pos: Vec3,
    pub level: LevelId,
    pub view_blocks: f64,
    pub spectator: bool,
    pub has_hidden: bool,
    pub mask_idx: u32,
}

#[inline(always)]
fn min_finite_f64(a: f64, b: f64) -> f64 {
    if a <= b { a } else { b }
}

/// Exact equivalent of [`beichen_player::entity::can_track`] using pre-built viewer fields and [`ChunkSeenMask`].
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn can_track_masked(
    viewer_level: LevelId,
    vp: Vec3,
    view_blocks: f64,
    viewer_spectator: bool,
    mask: &ChunkSeenMask,
    viewer: &Player,
    e: &EntitySnap,
) -> bool {
    if e.range <= 0.0 || e.level != viewer_level {
        return false;
    }
    let dx = vp.x - e.pos.x;
    let dz = vp.z - e.pos.z;
    let dist_sq = dx * dx + dz * dz;
    let visible = min_finite_f64(e.range, view_blocks);
    if dist_sq > visible * visible {
        return false;
    }
    let bc: Broadcast = e.broadcast();
    let broadcast_ok = if viewer_spectator { bc.to_spectators } else { bc.to_players };
    if !broadcast_ok {
        return false;
    }
    mask.contains(e.chunk, viewer)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn can_track_masked_lazy(
    viewer_cid: i32,
    viewer_level: LevelId,
    vp: Vec3,
    view_blocks: f64,
    viewer_spectator: bool,
    mask: &ChunkSeenMask,
    players: &FxHashMap<i32, Player>,
    e: &EntitySnap,
) -> bool {
    if e.range <= 0.0 || e.level != viewer_level {
        return false;
    }
    let dx = vp.x - e.pos.x;
    let dz = vp.z - e.pos.z;
    let dist_sq = dx * dx + dz * dz;
    let visible = min_finite_f64(e.range, view_blocks);
    if dist_sq > visible * visible {
        return false;
    }
    let bc: Broadcast = e.broadcast();
    let broadcast_ok = if viewer_spectator { bc.to_spectators } else { bc.to_players };
    if !broadcast_ok {
        return false;
    }
    mask.contains_or_lookup(e.chunk, viewer_cid, players)
}

/// Server-owned scratch + reverse-seen index for [`crate::Server::entity_sync_tick`].
#[derive(Default)]
pub struct EntitySyncIndex {
    /// `viewer_cid -> exact set of tracked eids` whose `seen_by` contains `viewer_cid`.
    /// Reconciled automatically by `expected_seen_len` whenever `tr.seen_by` is cleared or re-inserted outside
    /// `server.rs` (`health.rs`, `dimension/mod.rs`, `entities.rs`).
    pub viewer_seeing: FxHashMap<i32, FxHashSet<i32>>,
    /// `eid -> tr.seen_by.len()` expected from `server.rs` pairing/unpairing.
    pub expected_seen_len: FxHashMap<i32, u32>,
    pub eid_to_snap: FxHashMap<i32, u32>,
    pub entity_grid: SpatialGrid,
    pub max_entity_range: f64,
    pub player_snaps: Vec<PlayerSnap>,
    pub player_masks: Vec<ChunkSeenMask>,
    pub player_by_cid: FxHashMap<i32, u32>,
    pub player_grid: SpatialGrid,
    pub player_grid_built: bool,
    pub max_view_blocks: f64,
    pub dirty_bits: Vec<u64>,
    pub seen_stamp: Vec<u32>,
    pub stamp_gen: u32,
    pub eids_scratch: Vec<i32>,
    pub attr_dirty_scratch: Vec<i32>,
    pub prune_scratch: Vec<i32>,
    /// Reusable output of one direct `NearbyEntities` broad-phase query. Kept
    /// across viewer passes so continuous movement does not allocate a fresh
    /// candidate vector per player per tick.
    pub nearby_scratch: Vec<i32>,
    /// Reusable key copy for draining the tracker's positional viewer set
    /// without dropping the set's allocation every movement tick.
    pub viewer_pos_scratch: Vec<i32>,
}

impl EntitySyncIndex {
    /// Record a new `seen_by.insert(viewer_cid)` (call only when `insert` returned `true`).
    #[inline]
    pub fn record_pair(&mut self, viewer_cid: i32, eid: i32) {
        if self.viewer_seeing.entry(viewer_cid).or_default().insert(eid) {
            *self.expected_seen_len.entry(eid).or_insert(0) += 1;
        }
    }

    /// Record a `seen_by.remove(&viewer_cid)` (call only when `remove` returned `true`).
    #[inline]
    pub fn record_unpair(&mut self, viewer_cid: i32, eid: i32) {
        if let Some(set) = self.viewer_seeing.get_mut(&viewer_cid) {
            if set.remove(&eid) {
                if let Some(cnt) = self.expected_seen_len.get_mut(&eid) {
                    *cnt = cnt.saturating_sub(1);
                }
            }
        }
    }

    /// Decrement `expected_seen_len` when `remove_player` removes `viewer_cid` from every `tr.seen_by`.
    #[inline]
    pub fn dec_expected_seen(&mut self, eid: i32) {
        if let Some(cnt) = self.expected_seen_len.get_mut(&eid) {
            *cnt = cnt.saturating_sub(1);
        }
    }

    pub fn remove_viewer(&mut self, viewer_cid: i32) {
        self.viewer_seeing.remove(&viewer_cid);
    }

    /// Reconcile `viewer_seeing` for an entity whose `tr.seen_by` was cleared or replaced externally.
    pub fn reconcile_entity_seen(&mut self, eid: i32, actual: &beichen_player::entity::SmallSeenBy) {
        for set in self.viewer_seeing.values_mut() {
            set.remove(&eid);
        }
        for &cid in actual {
            self.viewer_seeing.entry(cid).or_default().insert(eid);
        }
        self.expected_seen_len.insert(eid, actual.len() as u32);
    }

    pub fn build_player_grid(&mut self, players: &FxHashMap<i32, Player>) {
        self.player_snaps.clear();
        self.player_masks.clear();
        self.player_by_cid.clear();
        self.player_grid.clear();
        self.max_view_blocks = 0.0;
        for (&cid, p) in players {
            let idx = self.player_snaps.len() as u32;
            let view_blocks = (p.view.view_distance * 16) as f64;
            if view_blocks > self.max_view_blocks {
                self.max_view_blocks = view_blocks;
            }
            let mask = ChunkSeenMask::from_player(p);
            self.player_masks.push(mask);
            self.player_snaps.push(PlayerSnap {
                cid,
                pos: p.pos,
                level: p.level,
                view_blocks,
                spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                has_hidden: !p.hidden_entities.is_empty(),
                mask_idx: idx,
            });
            self.player_by_cid.insert(cid, idx);
            self.player_grid.push(idx, p.level, p.pos);
        }
        self.player_grid.finish();
        self.player_grid_built = true;
    }
}

/// Evaluate `entity_changes` using `player_grid` for additions and `seen_by` for removals, matching
/// [`beichen_player::entity::entity_changes`] on every `(eid, cid)` pair.
pub fn entity_changes_indexed(
    e: &EntitySnap,
    seen_by: Option<&beichen_player::entity::SmallSeenBy>,
    players: &FxHashMap<i32, Player>,
    sync: &EntitySyncIndex,
    out: &mut Vec<Change>,
) {
    // 1) Removals: only players currently in `seen_by` can transition `true -> false`.
    if let Some(seen) = seen_by {
        for &cid in seen {
            if cid == e.eid {
                continue;
            }
            let Some(&pidx) = sync.player_by_cid.get(&cid) else { continue };
            let ps = &sync.player_snaps[pidx as usize];
            let mask = &sync.player_masks[ps.mask_idx as usize];
            let visible = can_track_masked_lazy(cid, ps.level, ps.pos, ps.view_blocks, ps.spectator, mask, players, e)
                && (!ps.has_hidden || players.get(&cid).is_some_and(|p| !p.hides_entity(e.eid)));
            if !visible {
                out.push(Change { id: cid, add: false });
            }
        }
    }

    // 2) Additions: only players within `e.range.min(max_view_blocks)` in `e.level` can transition `false -> true`.
    if e.range <= 0.0 || sync.max_view_blocks <= 0.0 {
        return;
    }
    let search_r = min_finite_f64(e.range, sync.max_view_blocks);
    let Some((cx0, cx1, cz0, cz1)) = cell_range(e.pos, search_r) else { return };
    let bc = e.broadcast();
    let check_player = |ps: &PlayerSnap, out: &mut Vec<Change>| {
        if ps.cid == e.eid {
            return;
        }
        let mask = &sync.player_masks[ps.mask_idx as usize];
        if mask.empty {
            return;
        }
        let dx = ps.pos.x - e.pos.x;
        let dz = ps.pos.z - e.pos.z;
        let visible = min_finite_f64(e.range, ps.view_blocks);
        if dx * dx + dz * dz > visible * visible {
            return;
        }
        if seen_by.is_some_and(|s| s.contains(&ps.cid)) {
            return;
        }
        let broadcast_ok = if ps.spectator { bc.to_spectators } else { bc.to_players };
        if !broadcast_ok {
            return;
        }
        if mask.contains_or_lookup(e.chunk, ps.cid, players)
            && (!ps.has_hidden || players.get(&ps.cid).is_some_and(|p| !p.hides_entity(e.eid)))
        {
            out.push(Change { id: ps.cid, add: true });
        }
    };
    // Player-linear fast path: when `entity-broadcast-range-percentage` is high (e.g. 300%),
    // the spatial box spans 25-81 empty hash cells per dirty entity while `player_snaps` holds
    // ~25 contiguous L1-resident entries. Scan `player_snaps` directly whenever it beats probing cells.
    let cell_w = (cx1 as i64 - cx0 as i64 + 1).max(0) as usize;
    let cell_h = (cz1 as i64 - cz0 as i64 + 1).max(0) as usize;
    let cell_count = cell_w.saturating_mul(cell_h);
    if sync.player_snaps.len() <= cell_count.saturating_mul(2) {
        for ps in &sync.player_snaps {
            if ps.level != e.level {
                continue;
            }
            check_player(ps, out);
        }
        return;
    }
    for cx in cx0..=cx1 {
        for cz in cz0..=cz1 {
            for &pidx in sync.player_grid.cell(e.level, cx, cz) {
                let ps = &sync.player_snaps[pidx as usize];
                check_player(ps, out);
            }
        }
    }
}

/// Evaluate `viewer_changes` using `viewer_seeing` for removals (zero per-entity `tracked` / `seen_by` hash
/// probes!), `dirty_bits` + `seen_stamp` (zero `HashSet::contains` probes in inner loops), and `entity_grid`.
pub fn viewer_changes_indexed(
    cid: i32,
    viewer: &Player,
    snaps: &[EntitySnap],
    sync: &mut EntitySyncIndex,
    out: &mut Vec<Change>,
) {
    let computed_mask;
    let mask = if sync.player_grid_built {
        if let Some(&pidx) = sync.player_by_cid.get(&cid) {
            &sync.player_masks[sync.player_snaps[pidx as usize].mask_idx as usize]
        } else {
            computed_mask = ChunkSeenMask::from_player(viewer);
            &computed_mask
        }
    } else {
        computed_mask = ChunkSeenMask::from_player(viewer);
        &computed_mask
    };
    let vp = viewer.pos;
    let viewer_level = viewer.level;
    let view_blocks = (viewer.view.view_distance * 16) as f64;
    let viewer_spectator = viewer.gamemode == beichen_player::GAMEMODE_SPECTATOR;
    let has_hidden = !viewer.hidden_entities.is_empty();

    sync.stamp_gen = sync.stamp_gen.wrapping_add(1);
    if sync.stamp_gen == 0 {
        sync.seen_stamp.fill(0);
        sync.stamp_gen = 1;
    }
    let stamp = sync.stamp_gen;
    let has_dirty = !sync.dirty_bits.is_empty();

    // 1) Removals + lazy prune of entities that despawned (`eid_to_snap` missing or `!e.present`).
    //    `snapshot_tracked` already reconciled any external `seen_by.clear()`.
    sync.prune_scratch.clear();
    if let Some(seeing) = sync.viewer_seeing.get(&cid) {
        for &eid in seeing {
            let Some(&sidx) = sync.eid_to_snap.get(&eid) else {
                sync.prune_scratch.push(eid);
                continue;
            };
            let usize_idx = sidx as usize;
            let e = &snaps[usize_idx];
            if !e.present || e.eid == cid {
                sync.prune_scratch.push(eid);
                continue;
            }
            sync.seen_stamp[usize_idx] = stamp;
            if has_dirty && ((sync.dirty_bits[usize_idx >> 6] >> (usize_idx & 63)) & 1) != 0 {
                continue;
            }
            let visible = can_track_masked(viewer_level, vp, view_blocks, viewer_spectator, mask, viewer, e)
                && (!has_hidden || !viewer.hides_entity(eid));
            if !visible {
                out.push(Change { id: eid, add: false });
            }
        }
    }
    if !sync.prune_scratch.is_empty() {
        if let Some(seeing) = sync.viewer_seeing.get_mut(&cid) {
            for &eid in &sync.prune_scratch {
                seeing.remove(&eid);
            }
        }
        sync.prune_scratch.clear();
    }

    // 2) Additions: only entities in cells overlapping `viewer`'s tracking box.
    if mask.empty || view_blocks <= 0.0 || sync.max_entity_range <= 0.0 {
        return;
    }
    let search_r = min_finite_f64(view_blocks, sync.max_entity_range);
    let Some((cx0, cx1, cz0, cz1)) = cell_range(vp, search_r) else { return };
    for cx in cx0..=cx1 {
        for cz in cz0..=cz1 {
            for &sidx in sync.entity_grid.cell(viewer_level, cx, cz) {
                let usize_idx = sidx as usize;
                if has_dirty && ((sync.dirty_bits[usize_idx >> 6] >> (usize_idx & 63)) & 1) != 0 {
                    continue;
                }
                if sync.seen_stamp[usize_idx] == stamp {
                    continue;
                }
                let e = &snaps[usize_idx];
                if e.eid == cid {
                    continue;
                }
                let dx = vp.x - e.pos.x;
                let dz = vp.z - e.pos.z;
                let visible = min_finite_f64(e.range, view_blocks);
                if dx * dx + dz * dz > visible * visible {
                    continue;
                }
                let bc = e.broadcast();
                let broadcast_ok = if viewer_spectator { bc.to_spectators } else { bc.to_players };
                if !broadcast_ok {
                    continue;
                }
                if mask.contains(e.chunk, viewer) && (!has_hidden || !viewer.hides_entity(e.eid)) {
                    out.push(Change { id: e.eid, add: true });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_of_and_range_cover_negative_and_boundary_coords() {
        assert_eq!(cell_of(0.0, 0.0), Some((0, 0)));
        assert_eq!(cell_of(63.999, -0.001), Some((0, -1)));
        assert_eq!(cell_of(64.0, -64.0), Some((1, -1)));
        assert_eq!(cell_of(f64::NAN, 0.0), None);
        assert_eq!(cell_of(0.0, f64::INFINITY), None);

        let (x0, x1, z0, z1) = cell_range(Vec3::new(64.0, 0.0, 0.0), 64.0).unwrap();
        assert!((x0..=x1).contains(&0));
        assert!((x0..=x1).contains(&2));
        assert!((z0..=z1).contains(&-1));
        assert!((z0..=z1).contains(&1));
        assert!(cell_range(Vec3::ZERO, 0.0).is_none());
        assert!(cell_range(Vec3::new(f64::NAN, 0.0, 0.0), 10.0).is_none());
    }

    #[test]
    fn spatial_grid_csr_groups_by_level_and_cell_across_resets() {
        let mut grid = SpatialGrid::default();
        for round in 0..3 {
            grid.clear();
            let shift = (round * 64) as f64;
            grid.push(10, LevelId::OVERWORLD, Vec3::new(1.0 + shift, 0.0, 1.0));
            grid.push(11, LevelId::OVERWORLD, Vec3::new(63.5 + shift, 0.0, 63.5));
            grid.push(12, LevelId::OVERWORLD, Vec3::new(64.0 + shift, 0.0, 0.0));
            grid.push(13, LevelId(1), Vec3::new(1.0 + shift, 0.0, 1.0));
            grid.finish();

            let c0 = cell_of(1.0 + shift, 1.0).unwrap();
            let c1 = cell_of(64.0 + shift, 0.0).unwrap();
            let mut got0 = grid.cell(LevelId::OVERWORLD, c0.0, c0.1).to_vec();
            got0.sort_unstable();
            assert_eq!(got0, vec![10, 11]);
            assert_eq!(grid.cell(LevelId::OVERWORLD, c1.0, c1.1), &[12]);
            assert_eq!(grid.cell(LevelId(1), c0.0, c0.1), &[13]);
            assert!(grid.cell(LevelId(1), c1.0, c1.1).is_empty());
        }
    }

    #[test]
    fn viewer_seeing_and_reconcile_stay_exact() {
        let mut sync = EntitySyncIndex::default();
        sync.record_pair(1, 100);
        sync.record_pair(1, 101);
        sync.record_pair(2, 100);
        assert_eq!(sync.expected_seen_len.get(&100), Some(&2));
        sync.record_unpair(1, 100);
        assert_eq!(sync.expected_seen_len.get(&100), Some(&1));

        let empty = beichen_player::entity::SmallSeenBy::default();
        sync.reconcile_entity_seen(100, &empty);
        assert_eq!(sync.expected_seen_len.get(&100), Some(&0));
        assert!(sync.viewer_seeing.get(&2).is_some_and(|s| !s.contains(&100)));
    }

    #[test]
    fn chunk_seen_mask_is_compact() {
        assert!(
            std::mem::size_of::<ChunkSeenMask>() <= 48,
            "ChunkSeenMask must not inline 576B array: got {} B",
            std::mem::size_of::<ChunkSeenMask>()
        );
    }
}
