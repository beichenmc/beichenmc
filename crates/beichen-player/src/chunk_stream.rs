//! Chunk streaming — ports of `ChunkTrackingView.Positioned` +
//! `PlayerChunkSender` (vanilla/vanilla-reference
//! PlayerChunkSender).

use mc_data::math::ChunkPos;
use mc_protocol::packets::play_clientbound_world as wp;
use rustc_hash::FxHashSet;

use beichen_net::ConnHandle;
use crate::conn::ConnExt;

/// `PlayerChunkSender` constants (PlayerChunkSender).
const MIN_CHUNKS_PER_TICK: f32 = 0.01;
const MAX_CHUNKS_PER_TICK: f32 = 64.0;
const START_CHUNKS_PER_TICK: f32 = 9.0;
const MAX_UNACKNOWLEDGED_BATCHES: i32 = 10;
/// `PlayerChunkSender.sendNextChunks` attempt cap per batch slot (see `collect_next`).
const RESOLVE_ATTEMPTS_PER_SLOT: usize = 4;
/// Minimum lookahead probes per tick so parallel off-thread chunk framing stays saturated.
const MIN_RESOLVE_ATTEMPTS: usize = 16;
/// Consecutive send ticks blocked at the unacknowledged-batch gate (with
/// chunks still pending) before the gate is assumed to have lost an ack
/// and reset. ~10 s at 20 ticks/s: far above any real ack round trip,
/// well inside the 30 s keepalive timeout that bounds a dead client.
/// Recovery never re-queues an already-sent (`seen`) chunk — it only
/// re-opens the pacing gate for chunks still in `pending`.
const ACK_STALL_RECOVERY_TICKS: u32 = 200;

/// One tick of the fractional `player-max-chunk-load-rate` token bucket.
///
/// Whole credits never exceed `ceil(per_tick)`, but the fraction carries
/// over even when the tick spends that many. Callers accrue only while the deferred
/// queue is non-empty, so an idle player banks no burst credit.
pub fn load_quota_after_accrual(current: f64, rate_per_sec: f64) -> f64 {
    if !(rate_per_sec > 0.0) || !rate_per_sec.is_finite() {
        return current.max(0.0);
    }
    let per_tick = rate_per_sec / 20.0;
    // Keep fractional credit even when the next spend is ceil(per_tick)
    // (e.g. at 35/s: 1.75, 2.50, 2.25, 2). Never bank a whole idle tick.
    (current.max(0.0) + per_tick).min((per_tick + 1.0).next_down())
}

/// What the resolver knows about one pending chunk
/// (`ChunkMap.getChunkToSend`, ChunkMap, plus the port's
/// off-thread frame cache):
///
/// - `Send` — the chunk's framed bytes are ready: it is written,
///   nearest-first among the batch's ready candidates, like a
///   `LevelChunk` out of `getChunkToSend`.
/// - `Wait` — the chunk is sendable but its packet is still being built
///   (`getChunkToSend` cannot hit this: vanilla's pending set only ever
///   holds already-sendable chunks — `markChunkPendingToSend` looks the
///   chunk up first, ChunkMap). A `Wait` chunk stays pending and is
///   retried on a later tick, but it does NOT end the batch's candidate
///   walk: already-ready chunks behind it are sent in the same batch,
///   nearest-first among themselves (`collectChunksToSend` sorts the
///   batch nearest-first, PlayerChunkSender). Blocking the batch behind
///   one in-flight frame would stall the whole view on the slowest
///   off-thread framing.
/// - `Gone` — the chunk cannot be sent right now for a reason a frame job
///   will not fix (unloaded, halo, still `Decorated`): vanilla's
///   `getChunkToSend` analogue returning null. It stays pending
///   (isChunkTracked stays false — `ChunkMap`) and is skipped
///   without stopping the batch, exactly like a stale `pendingChunks`
///   entry in vanilla.
pub enum Probe {
    Send(bytes::Bytes),
    Wait,
    Gone,
}

/// `ChunkTrackingView.isWithinDistance` (ChunkTrackingView).
#[inline]
pub fn is_within_distance(
    center_x: i32,
    center_z: i32,
    view_distance: i32,
    chunk_x: i32,
    chunk_z: i32,
    include_neighbors: bool,
) -> bool {
    let buffer_range = if include_neighbors { 2 } else { 1 };
    let dx = (chunk_x - center_x).abs() as i64 - buffer_range;
    let dz = (chunk_z - center_z).abs() as i64 - buffer_range;
    let dx = dx.max(0);
    let dz = dz.max(0);
    let dist_sq = dx * dx + dz * dz;
    let radius_sq = view_distance as i64 * view_distance as i64;
    dist_sq < radius_sq
}

/// Whether a player's tracking view requests its chunks. While `spectators_load` is false (the `vanilla` knob with
/// `spectators_generate_chunks` off) a spectator is an ignored player (`ChunkMap.skipPlayer`, `ChunkMap`):
/// `updatePlayerStatus` gives it no `DistanceManager` entry, so its view loads nothing. It is still
/// tracked and receives the chunks that are loaded anyway (`updateChunkTracking`).
pub fn view_loads_chunks(gamemode: i32, spectators_load: bool) -> bool {
    spectators_load || gamemode != crate::GAMEMODE_SPECTATOR
}

/// `ChunkTrackingView.Positioned` — a square-ish view region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackingView {
    pub center: ChunkPos,
    pub view_distance: i32,
}

impl TrackingView {
    #[inline]
    pub fn contains(&self, x: i32, z: i32) -> bool {
        is_within_distance(self.center.x, self.center.z, self.view_distance, x, z, true)
    }
    #[inline]
    pub fn contains_inner(&self, x: i32, z: i32) -> bool {
        is_within_distance(self.center.x, self.center.z, self.view_distance, x, z, false)
    }
    fn min_x(&self) -> i32 {
        self.center.x - self.view_distance - 1
    }
    fn min_z(&self) -> i32 {
        self.center.z - self.view_distance - 1
    }
    fn max_x(&self) -> i32 {
        self.center.x + self.view_distance + 1
    }
    fn max_z(&self) -> i32 {
        self.center.z + self.view_distance + 1
    }
    fn square_intersects(&self, o: &TrackingView) -> bool {
        self.min_x() <= o.max_x()
            && self.max_x() >= o.min_x()
            && self.min_z() <= o.max_z()
            && self.max_z() >= o.min_z()
    }
    /// Iterate every chunk in view.
    pub fn for_each(&self, mut f: impl FnMut(ChunkPos)) {
        for x in self.min_x()..=self.max_x() {
            for z in self.min_z()..=self.max_z() {
                if self.contains(x, z) {
                    f(ChunkPos::new(x, z));
                }
            }
        }
    }
    /// `ChunkTrackingView.difference` (ChunkTrackingView).
    pub fn difference(
        from: Option<TrackingView>,
        to: TrackingView,
        mut on_enter: impl FnMut(ChunkPos),
        mut on_leave: impl FnMut(ChunkPos),
    ) {
        match from {
            Some(last) if last.square_intersects(&to) => {
                if last == to {
                    return;
                }
                let min_x = last.min_x().min(to.min_x());
                let min_z = last.min_z().min(to.min_z());
                let max_x = last.max_x().max(to.max_x());
                let max_z = last.max_z().max(to.max_z());
                for x in min_x..=max_x {
                    for z in min_z..=max_z {
                        let saw = last.contains(x, z);
                        let sees = to.contains(x, z);
                        if saw != sees {
                            if sees {
                                on_enter(ChunkPos::new(x, z));
                            } else {
                                on_leave(ChunkPos::new(x, z));
                            }
                        }
                    }
                }
            }
            _ => {
                if let Some(last) = from {
                    last.for_each(&mut on_leave);
                }
                to.for_each(&mut on_enter);
            }
        }
    }
}

/// Compact seen-chunk set (`DM5b`): a 32×32 inline bitset (128 B, zero heap
/// alloc for view distances ≤ 14) with automatic re-centering and a cold
/// `FxHashSet` overflow for very large view distances (>14).
#[derive(Clone, Debug)]
pub struct ChunkSeenSet {
    origin: ChunkPos,
    bits: [u64; 16],
    bit_count: usize,
    overflow: FxHashSet<ChunkPos>,
}

impl Default for ChunkSeenSet {
    fn default() -> Self {
        Self {
            origin: ChunkPos::new(i32::MIN / 2, i32::MIN / 2),
            bits: [0u64; 16],
            bit_count: 0,
            overflow: FxHashSet::default(),
        }
    }
}

impl ChunkSeenSet {
    #[inline]
    fn bit_index(&self, pos: ChunkPos) -> Option<usize> {
        let dx = pos.x.wrapping_sub(self.origin.x);
        let dz = pos.z.wrapping_sub(self.origin.z);
        if (0..32).contains(&dx) && (0..32).contains(&dz) {
            Some(((dz as usize) << 5) | (dx as usize))
        } else {
            None
        }
    }

    #[inline]
    pub fn contains(&self, pos: &ChunkPos) -> bool {
        if let Some(idx) = self.bit_index(*pos) {
            (self.bits[idx >> 6] & (1u64 << (idx & 63))) != 0
        } else {
            !self.overflow.is_empty() && self.overflow.contains(pos)
        }
    }

    #[inline]
    fn insert_no_reinit(&mut self, pos: ChunkPos) -> bool {
        if let Some(idx) = self.bit_index(pos) {
            let word = &mut self.bits[idx >> 6];
            let mask = 1u64 << (idx & 63);
            if (*word & mask) != 0 {
                return false;
            }
            *word |= mask;
            self.bit_count += 1;
            true
        } else {
            self.overflow.insert(pos)
        }
    }

    pub fn insert(&mut self, pos: ChunkPos) -> bool {
        if self.bit_count == 0 && self.overflow.is_empty() {
            self.origin = ChunkPos::new(pos.x.saturating_sub(16), pos.z.saturating_sub(16));
        }
        self.insert_no_reinit(pos)
    }

    /// Re-center the 32×32 inline bitset around `center` once the player has
    /// moved ≥8 chunks from the current origin center so roamed views stay in
    /// the zero-alloc 128 B bitset instead of permanently spilling into `overflow`.
    pub fn recenter(&mut self, center: ChunkPos) {
        let new_origin = ChunkPos::new(center.x.saturating_sub(16), center.z.saturating_sub(16));
        if self.bit_count == 0 && self.overflow.is_empty() {
            self.origin = new_origin;
            return;
        }
        let dx = new_origin.x.wrapping_sub(self.origin.x);
        let dz = new_origin.z.wrapping_sub(self.origin.z);
        if dx.abs() < 8 && dz.abs() < 8 {
            return;
        }
        let old_origin = self.origin;
        let old_bits = self.bits;
        let mut old_overflow = std::mem::take(&mut self.overflow);
        self.origin = new_origin;
        self.bits = [0u64; 16];
        self.bit_count = 0;
        for (wi, &word) in old_bits.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let tz = w.trailing_zeros() as usize;
                w &= w - 1;
                let idx = (wi << 6) | tz;
                let pos = ChunkPos::new(
                    old_origin.x + (idx & 31) as i32,
                    old_origin.z + (idx >> 5) as i32,
                );
                self.insert_no_reinit(pos);
            }
        }
        for pos in old_overflow.drain() {
            self.insert_no_reinit(pos);
        }
        if self.overflow.is_empty() && old_overflow.capacity() <= 64 {
            self.overflow = old_overflow;
        }
    }

    pub fn remove(&mut self, pos: &ChunkPos) -> bool {
        if let Some(idx) = self.bit_index(*pos) {
            let word = &mut self.bits[idx >> 6];
            let mask = 1u64 << (idx & 63);
            if (*word & mask) == 0 {
                return false;
            }
            *word &= !mask;
            self.bit_count -= 1;
            true
        } else {
            self.overflow.remove(pos)
        }
    }

    pub fn clear(&mut self) {
        self.bits = [0u64; 16];
        self.bit_count = 0;
        self.overflow.clear();
        if self.overflow.capacity() > 64 {
            self.overflow.shrink_to_fit();
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.bit_count + self.overflow.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bit_count == 0 && self.overflow.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        let origin = self.origin;
        let bit_iter = self.bits.iter().enumerate().flat_map(move |(wi, &word)| {
            let mut w = word;
            std::iter::from_fn(move || {
                if w == 0 {
                    return None;
                }
                let tz = w.trailing_zeros() as usize;
                w &= w - 1;
                let idx = (wi << 6) | tz;
                let dx = (idx & 31) as i32;
                let dz = (idx >> 5) as i32;
                Some(ChunkPos::new(origin.x + dx, origin.z + dz))
            })
        });
        bit_iter.chain(self.overflow.iter().copied())
    }
}

/// Port of `PlayerChunkSender` — batch pacing for `level_chunk_with_light`.
pub struct ChunkSender {
    /// `pendingChunks` — chunks queued for send (packed pos set).
    pending: FxHashSet<i64>,
    /// `desiredChunksPerTick` — client-reported via `chunk_batch_received`.
    desired_chunks_per_tick: f32,
    /// `batchQuota` — accumulates until a whole chunk fits.
    batch_quota: f32,
    unacknowledged_batches: i32,
    max_unacknowledged_batches: i32,
    /// Consecutive send calls refused by the unacknowledged-batch gate
    /// while `pending` was non-empty; see [`ACK_STALL_RECOVERY_TICKS`].
    unacked_stall_ticks: u32,
    /// Paper `paper-global.chunk-loading-basic.player-max-chunk-send-rate`
    /// (chunks/sec; `<= 0.0` = unlimited).
    pub max_send_rate_per_sec: f64,
    /// Paper `paper-global.chunk-loading-basic.player-max-chunk-load-rate`
    /// (chunks/sec; `<= 0.0` = unlimited).
    pub max_load_rate_per_sec: f64,
    /// Fractional token bucket for `player-max-chunk-load-rate`.
    pub load_quota: f64,
    /// Deferred chunk-load requests queued when `max_load_rate_per_sec` throttles.
    pub pending_loads: std::collections::VecDeque<ChunkPos>,
    /// Current tracking view.
    pub view: Option<TrackingView>,
    /// Chunks the player currently sees (post-diff); compact 32×32 inline bitset.
    pub seen: ChunkSeenSet,
    /// Level id this sender's queued chunks belong to (`LevelId.0`).
    /// Checked on every chunk batch send so a stale cross-dimension chunk
    /// can never be transmitted after a level switch.
    level: u8,
    /// Monotonic counter incremented on every dimension/level reset.
    dimension_gen: u64,
    /// Scratch for `collect_next`'s distance-sorted candidate keys, cached across
    /// ticks while `player_pos` is unchanged and no new chunks enter `pending`.
    candidates: Vec<(i64, i32, i32)>,
    /// `player_pos` for which `candidates` is currently sorted.
    candidates_pos: Option<ChunkPos>,
    /// Leading index into `candidates` past already-sent/dropped prefix entries.
    candidates_cursor: usize,
    /// True whenever `pending` gains a new chunk or is cleared/shrunk.
    candidates_dirty: bool,
    /// Scratch for one batch's `(chunk, body)` pairs, reused across calls so a sending tick allocates nothing.
    sent: Vec<(ChunkPos, bytes::Bytes)>,
}

impl Default for ChunkSender {
    fn default() -> Self {
        Self {
            pending: FxHashSet::default(),
            desired_chunks_per_tick: START_CHUNKS_PER_TICK,
            batch_quota: 0.0,
            unacknowledged_batches: 0,
            max_unacknowledged_batches: 1,
            unacked_stall_ticks: 0,
            max_send_rate_per_sec: -1.0,
            max_load_rate_per_sec: -1.0,
            load_quota: 0.0,
            pending_loads: std::collections::VecDeque::new(),
            view: None,
            seen: ChunkSeenSet::default(),
            level: 0,
            dimension_gen: 0,
            candidates: Vec::new(),
            candidates_pos: None,
            candidates_cursor: 0,
            candidates_dirty: true,
            sent: Vec::new(),
        }
    }
}

fn pack(pos: ChunkPos) -> i64 {
    ((pos.z as i64 & 0xFFFF_FFFF) << 32) | (pos.x as i64 & 0xFFFF_FFFF)
}

fn unpack(p: i64) -> ChunkPos {
    ChunkPos::new((p & 0xFFFF_FFFF) as i32, ((p >> 32) & 0xFFFF_FFFF) as i32)
}

impl ChunkSender {
    /// `markChunkPendingToSend` (PlayerChunkSender). Callers mark only
    /// a chunk that is sendable now: `ChunkMap.markChunkPendingToSend`
    /// (ChunkMap) looks up `getChunkToSend`, which is null for a
    /// chunk still loading. A view chunk that is not ready yet is marked when
    /// it becomes ready (`ChunkMap.onChunkReadyToSend`, ChunkMap).
    pub fn mark_pending(&mut self, pos: ChunkPos) {
        // `seen` means the client already holds this chunk: re-pending it
        // would resend the full packet. Callers re-mark seen chunks on
        // view-resize re-entry, eligibility regain, and stale deferred
        // load drains — all must be no-ops here. A chunk only becomes
        // re-markable after `drop_chunk` removes it from `seen`.
        if self.seen.contains(&pos) {
            return;
        }
        self.pending.insert(pack(pos));
        // Even when already pending: a promotion (`handle_ready_chunk`)
        // re-marks a chunk that was `Probe::Gone`/`Wait`, and the
        // candidate cursor may already have deferred past it. Forcing a
        // rebuild re-probes it on the next send instead of stranding it.
        self.candidates_dirty = true;
    }

    /// Queue one deferred (rate-limited) load request, deduplicated
    /// against the existing queue and against `seen`. The `contains`
    /// scan is over the deferred queue (bounded by the view) and runs
    /// only on view-change events (enter/resize), never per tick.
    /// Returns true when the request was newly queued.
    pub fn queue_pending_load(&mut self, pos: ChunkPos) -> bool {
        if self.seen.contains(&pos) || self.pending_loads.contains(&pos) {
            return false;
        }
        self.pending_loads.push_back(pos);
        true
    }

    /// A blocked movement can overtake edge loads, but still spends a normal
    /// load credit. `seen` describes client delivery, not server residency.
    pub fn prioritize_load(&mut self, pos: ChunkPos) {
        if let Some(i) = self.pending_loads.iter().position(|&old| old == pos) {
            if i == 0 {
                return;
            }
            self.pending_loads.remove(i);
        }
        self.pending_loads.push_front(pos);
    }

    /// Pop the oldest deferred load request.
    pub fn pop_pending_load(&mut self) -> Option<ChunkPos> {
        self.pending_loads.pop_front()
    }

    /// Drop deferred load requests outside `view`. Runs on view-change
    /// events (move crossing / resize) only, so the queue cannot grow
    /// without bound during sustained flight: entries behind the player
    /// leave with the view instead of waiting to be popped at the front.
    pub fn retain_pending_loads_in_view(&mut self, view: TrackingView) {
        if !self.pending_loads.is_empty() {
            self.pending_loads.retain(|c| view.contains(c.x, c.z));
            // A turn or teleport can place yesterday's tail right beside the
            // player. Reprioritize the surviving backlog on view changes only.
            self.pending_loads.make_contiguous().sort_unstable_by_key(|pos| {
                let dx = i64::from(pos.x) - i64::from(view.center.x);
                let dz = i64::from(pos.z) - i64::from(view.center.z);
                (dx * dx + dz * dz, pos.x, pos.z)
            });
        }
    }

    /// Level id currently bound to this sender (`LevelId.0`).
    #[inline]
    pub fn level_id(&self) -> u8 {
        self.level
    }

    /// Monotonic generation bumped on every dimension/level change reset.
    #[inline]
    pub fn dimension_gen(&self) -> u64 {
        self.dimension_gen
    }

    /// Bind this sender's initial level id (on player join).
    #[inline]
    pub fn set_level(&mut self, level: u8) {
        self.level = level;
    }

    /// Pending chunk coordinates queued for send (captured for hot-restart handoff).
    pub fn pending_positions(&self) -> Vec<(i32, i32)> {
        self.pending
            .iter()
            .map(|&p| {
                let cp = unpack(p);
                (cp.x, cp.z)
            })
            .collect()
    }

    #[inline]
    pub fn desired_chunks_per_tick(&self) -> f32 {
        self.desired_chunks_per_tick
    }

    #[inline]
    pub fn batch_quota(&self) -> f32 {
        self.batch_quota
    }

    #[inline]
    pub fn unacknowledged_batches(&self) -> i32 {
        self.unacknowledged_batches
    }

    #[inline]
    pub fn max_unacknowledged_batches(&self) -> i32 {
        self.max_unacknowledged_batches
    }

    /// Restore exact client chunk-tracking and batch-pacing state during hot-restart adoption.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_handoff_state(
        &mut self,
        level: u8,
        view: Option<TrackingView>,
        seen: impl IntoIterator<Item = ChunkPos>,
        pending: impl IntoIterator<Item = ChunkPos>,
        desired_chunks_per_tick: f32,
        batch_quota: f32,
        unacknowledged_batches: i32,
        max_unacknowledged_batches: i32,
    ) {
        self.level = level;
        self.view = view;
        self.seen.clear();
        for pos in seen {
            self.seen.insert(pos);
        }
        self.pending.clear();
        for pos in pending {
            self.pending.insert(pack(pos));
        }
        // The cached nearest-first order was built from the pre-restore
        // pending set at the old player position: drop it exactly like
        // `clear_for_dimension_change` does, or restored chunks absent from
        // the cache would never be sent while the cursor walks stale entries.
        self.candidates.clear();
        self.candidates_pos = None;
        self.candidates_cursor = 0;
        self.candidates_dirty = true;
        self.desired_chunks_per_tick = if desired_chunks_per_tick.is_nan() {
            MIN_CHUNKS_PER_TICK
        } else {
            desired_chunks_per_tick.clamp(MIN_CHUNKS_PER_TICK, MAX_CHUNKS_PER_TICK)
        };
        self.batch_quota = if batch_quota.is_nan() { 0.0 } else { batch_quota.max(0.0) };
        self.unacknowledged_batches = unacknowledged_batches.max(0);
        self.max_unacknowledged_batches = max_unacknowledged_batches.clamp(1, MAX_UNACKNOWLEDGED_BATCHES);
    }

    /// Clear every pending/seen chunk and reset batch pacing BEFORE sending
    /// `ClientboundRespawn` so no old-dimension chunk can leak across the
    /// dimension boundary or leave stale unacknowledged batch counts behind.
    pub fn clear_for_dimension_change(&mut self, next_level: u8) {
        self.pending.clear();
        self.pending_loads.clear();
        self.candidates.clear();
        self.candidates_pos = None;
        self.candidates_cursor = 0;
        self.candidates_dirty = true;
        self.seen.clear();
        self.view = None;
        self.unacknowledged_batches = 0;
        self.unacked_stall_ticks = 0;
        self.batch_quota = 0.0;
        self.load_quota = 0.0;
        self.level = next_level;
        self.dimension_gen = self.dimension_gen.wrapping_add(1);
    }

    /// Dimension change: the sender's `seen`/`pending` sets and batch pacing are
    /// reset with the new view, and no `ForgetLevelChunk` goes out for the old view.
    pub fn reset_for_dimension_change(&mut self, center: ChunkPos, view_distance: i32) {
        self.clear_for_dimension_change(self.level);
        self.view = Some(TrackingView { center, view_distance });
    }

    /// Dimension change binding the new `level` id atomically with the fresh view.
    pub fn reset_for_level_change(&mut self, level: u8, center: ChunkPos, view_distance: i32) {
        self.clear_for_dimension_change(level);
        self.view = Some(TrackingView { center, view_distance });
    }

    /// `dropChunk` (PlayerChunkSender): a pending chunk is removed
    /// silently; otherwise `ForgetLevelChunk` goes out only while the player
    /// is alive (`player.isAlive()`, LivingEntity: not removed
    /// and health above 0). `alive` is that test, computed by the caller.
    pub fn drop_chunk(&mut self, conn: &ConnHandle, pos: ChunkPos, alive: bool) {
        self.seen.remove(&pos);
        if self.pending.remove(&pack(pos)) {
            self.candidates_dirty = true;
            return;
        }
        if alive {
            conn.send(wp::ForgetLevelChunk::ID, &wp::ForgetLevelChunk { pos });
        }
    }

    /// Drain up to `max_chunks` nearest-first ready Bedrock chunks from `pending`,
    /// emitting each via `emit` and marking it `seen`.
    pub fn drain_bedrock_chunks(
        &mut self,
        player_pos: ChunkPos,
        max_chunks: usize,
        resolve: &mut dyn FnMut(ChunkPos) -> Probe,
        emit: &mut dyn FnMut(ChunkPos, bytes::Bytes),
    ) -> usize {
        let mut pending: Vec<ChunkPos> = self.pending.iter().copied().map(unpack).collect();
        pending.sort_by_key(|c| {
            let dx = c.x - player_pos.x;
            let dz = c.z - player_pos.z;
            dx * dx + dz * dz
        });
        let mut sent = 0usize;
        for pos in pending {
            if sent >= max_chunks {
                break;
            }
            let key = pack(pos);
            match resolve(pos) {
                Probe::Send(body) => {
                    self.pending.remove(&key);
                    self.seen.insert(pos);
                    emit(pos, body);
                    sent += 1;
                }
                Probe::Wait => {}
                // Same contract as the Java path: a `Gone` chunk stays
                // pending and is re-probed later (it becomes sendable when
                // its promotion lands), never silently dropped.
                Probe::Gone => {}
            }
        }
        sent
    }

    /// `isPending` — used by `isChunkTracked` (ChunkMap).
    pub fn is_pending(&self, pos: ChunkPos) -> bool {
        self.pending.contains(&pack(pos))
    }

    /// `onChunkBatchReceivedByClient` (PlayerChunkSender).
    pub fn on_batch_received(&mut self, desired: f32) {
        self.unacked_stall_ticks = 0;
        self.unacknowledged_batches -= 1;
        // 26.2 clamp (PlayerChunkSender): a client acking more
        // batches than were sent must not drive the counter negative — a
        // negative count never reaches 0 again, so `batch_quota` would stop
        // being reset on acks.
        if self.unacknowledged_batches < 0 {
            self.unacknowledged_batches = 0;
        }

        self.desired_chunks_per_tick = if desired.is_nan() {
            MIN_CHUNKS_PER_TICK
        } else {
            desired.clamp(MIN_CHUNKS_PER_TICK, MAX_CHUNKS_PER_TICK)
        };
        if self.unacknowledged_batches == 0 {
            self.batch_quota = 1.0;
        }
        self.max_unacknowledged_batches = MAX_UNACKNOWLEDGED_BATCHES;
    }

    /// `sendNextChunks` (PlayerChunkSender) — returns how many
    /// chunks actually left the pending set this call (sendable chunks only;
    /// a pending chunk whose frame is still in flight stays pending).
    ///
    /// This variant's resolver answers `Option`: `None` is unsendable-now
    /// (there is no in-flight frame for a body the caller encodes), i.e.
    /// `Probe::Gone` — it stays pending and does not hold the batch back.
    pub fn send_next_chunks(&mut self, player_pos: ChunkPos, conn: &ConnHandle,
                            resolve: &mut dyn FnMut(ChunkPos) -> Option<bytes::Bytes>) -> usize {
        self.send_next_chunks_inner(player_pos, conn, &mut |pos| match resolve(pos) {
            Some(b) => Probe::Send(b),
            None => Probe::Gone,
        }, false)
    }

    /// Framed-batch variant of `send_next_chunks`: `resolve` answers a
    /// [`Probe`], and `Send` carries the chunk's PRE-FRAMED packet bytes (the
    /// caller framed once per chunk) so every chunk packet is queued WITHOUT
    /// re-framing — a chunk shared by K viewers costs 1 resolve + 1 framing,
    /// not K.
    pub fn send_next_chunks_framed(&mut self, player_pos: ChunkPos, conn: &ConnHandle,
                            resolve: &mut dyn FnMut(ChunkPos) -> Probe) -> usize {
        self.send_next_chunks_inner(player_pos, conn, resolve, true)
    }

    /// Level-guarded framed chunk batch send: refuses to transmit if `level`
    /// does not match the sender's bound [`Self::level_id`]. The pending
    /// queues are left intact: the dimension-change path resets this
    /// sender (and re-queues the new view) before the switch, so a
    /// mismatched call is a stale caller for one tick, and clearing here
    /// would silently discard still-wanted chunks of the bound level.
    pub fn send_next_chunks_framed_for_level(
        &mut self,
        level: u8,
        player_pos: ChunkPos,
        conn: &ConnHandle,
        resolve: &mut dyn FnMut(ChunkPos) -> Probe,
    ) -> usize {
        if self.level != level {
            return 0;
        }
        self.send_next_chunks_inner(player_pos, conn, resolve, true)
    }

    /// `collectChunksToSend` (PlayerChunkSender): the nearest
    /// pending chunks, up to `floor(batchQuota)`, appended to `sent`.
    ///
    /// Vanilla's pending set holds only sendable chunks
    /// (`markChunkPendingToSend` looks the chunk up first,
    /// ChunkMap), so a vanilla batch IS the nearest-first
    /// prefix of pending — the client never sees a farther chunk before a
    /// nearer one. The port's resolver frames off-thread, so a pending
    /// chunk can be sendable-but-not-framed ([`Probe::Wait`]): it stays
    /// pending, but it does not close the batch: the walk continues past
    /// it and already-ready chunks behind it are sent this tick,
    /// nearest-first among the ready candidates. The `Wait` chunk is
    /// retried on a later tick (the candidate cursor does not advance
    /// past it). This deliberately departs from vanilla's nearest-first
    /// prefix — vanilla's pending set cannot hold an unframed chunk, so
    /// it never has a `Wait` to skip — because blocking every ready
    /// chunk behind one off-thread frame job would stall the view.
    /// A [`Probe::Gone`]
    /// answer is vanilla's stale-pending case (`getChunkToSend` null): it
    /// stays pending, costs an attempt, and the walk continues. Attempts
    /// are capped at `RESOLVE_ATTEMPTS_PER_SLOT` per slot, so a poisoned
    /// pending set cannot resolve every entry in one tick.
    fn collect_into(&mut self, player_pos: ChunkPos,
                    max_slots: usize,
                    resolve: &mut dyn FnMut(ChunkPos) -> Probe,
                    sent: &mut Vec<(ChunkPos, bytes::Bytes)>) {
        let slots = (self.batch_quota.floor().max(1.0) as usize).min(max_slots.max(1));
        let attempts = (slots * RESOLVE_ATTEMPTS_PER_SLOT).max(MIN_RESOLVE_ATTEMPTS);
        // Nearest first; the chunk coordinates break ties, so the order does not depend on hash iteration.
        // Cache the full sorted order while `player_pos` is unchanged and no new chunks enter `pending`,
        // avoiding per-tick FxHashSet scans and repeated sorts during join/scatter/stationary draining.
        let mut order = std::mem::take(&mut self.candidates);
        if self.candidates_dirty || self.candidates_pos != Some(player_pos) {
            order.clear();
            order.extend(self.pending.iter().map(|p| {
                let pos = unpack(*p);
                let dx = (pos.x - player_pos.x) as i64;
                let dz = (pos.z - player_pos.z) as i64;
                (dx * dx + dz * dz, pos.x, pos.z)
            }));
            order.sort_unstable();
            self.candidates_pos = Some(player_pos);
            self.candidates_cursor = 0;
            self.candidates_dirty = false;
        }
        // A cursor deferred past the end (see the starved walk below)
        // wraps: deferred entries are re-probed on this walk, in order.
        if self.candidates_cursor >= order.len() {
            self.candidates_cursor = 0;
        }
        // Do not head-of-line block ready chunks behind an in-flight `Probe::Wait`
        // chunk: a waiting chunk stays pending (and its frame job runs in parallel)
        // while already-ready chunks continue streaming in nearest-first order.
        let mut probed = 0usize;
        let mut new_cursor = self.candidates_cursor;
        // Set when the attempt cap, not the slot cap, ends the walk with
        // slots unfilled: every probed entry was `Wait`/`Gone`. The next
        // walk then starts past that unresolved prefix (deferring it, not
        // dropping it — it stays in `pending` and is re-probed after the
        // cursor wraps or a promotion re-marks it) so a cluster of
        // not-yet-sendable chunks cannot starve ready chunks behind it
        // forever. One walk's sends/resolve order are unchanged.
        let mut starved_at: Option<usize> = None;
        for (offset, &(_, x, z)) in order[self.candidates_cursor..].iter().enumerate() {
            let idx = self.candidates_cursor + offset;
            let pos = ChunkPos::new(x, z);
            let key = pack(pos);
            if !self.pending.contains(&key) {
                if idx == new_cursor {
                    new_cursor += 1;
                }
                continue;
            }
            if sent.len() == slots {
                break;
            }
            if probed == attempts {
                starved_at = Some(idx);
                break;
            }
            probed += 1;
            match resolve(pos) {
                Probe::Send(body) => {
                    self.pending.remove(&key);
                    sent.push((pos, body));
                    if idx == new_cursor {
                        new_cursor += 1;
                    }
                }
                // Still framing on background worker: stays pending for the next tick
                // without stalling already-ready chunks behind it.
                Probe::Wait => {}
                // Vanilla's `getChunkToSend` null (stale pending): skip it.
                Probe::Gone => {}
            }
        }
        if let Some(idx) = starved_at {
            new_cursor = idx;
        }
        self.candidates_cursor = new_cursor;
        if self.pending.is_empty() {
            order.clear();
            self.candidates_cursor = 0;
            self.candidates_dirty = true;
        }
        self.candidates = order;
    }

    /// `collect_next` with a fresh batch vector, for the unit tests: production always goes through `collect_into`.
    #[cfg(test)]
    fn collect_next(&mut self, player_pos: ChunkPos,
                    resolve: &mut dyn FnMut(ChunkPos) -> Probe) -> Vec<(ChunkPos, bytes::Bytes)> {
        let mut sent = Vec::new();
        self.collect_into(player_pos, usize::MAX, resolve, &mut sent);
        sent
    }

    /// Shared body of both senders. A chunk whose frame is empty was rejected
    /// by the encoder; vanilla's encoder exception disconnects
    /// (`Connection`), so the chunk stays pending/unseen rather
    /// than being silently lost.
    fn send_next_chunks_inner(&mut self, player_pos: ChunkPos, conn: &ConnHandle,
                            resolve: &mut dyn FnMut(ChunkPos) -> Probe,
                            framed: bool) -> usize {
        self.seen.recenter(player_pos);
        if self.unacknowledged_batches >= self.max_unacknowledged_batches {
            if self.pending.is_empty() {
                return 0;
            }
            self.unacked_stall_ticks = self.unacked_stall_ticks.saturating_add(1);
            if self.unacked_stall_ticks < ACK_STALL_RECOVERY_TICKS {
                return 0;
            }
            // Lost-ack recovery: a batch finished on the wire but its
            // `ChunkBatchReceived` never arrived (dropped in translation,
            // a client that stopped acking) would otherwise stall every
            // still-pending chunk until reconnect. Resetting the gate
            // sends only chunks still in `pending` — chunks in the lost
            // batch stay `seen` and are never resent.
            self.unacknowledged_batches = 0;
            self.unacked_stall_ticks = 0;
            if self.batch_quota < 1.0 {
                self.batch_quota = 1.0;
            }
        }
        let rate_cap = if self.max_send_rate_per_sec > 0.0 {
            (self.max_send_rate_per_sec / 20.0) as f32
        } else {
            f32::INFINITY
        };
        let per_tick = self.desired_chunks_per_tick.min(rate_cap);
        let max_batch = (per_tick * 2.0).clamp(1.0, MAX_CHUNKS_PER_TICK);
        self.batch_quota = (self.batch_quota + per_tick).min(max_batch);
        if self.batch_quota < 1.0 || self.pending.is_empty() {
            return 0;
        }
        // Prevent multi-MB TCP send-buffer head-of-line blocking ahead of interactive
        // packets (`ContainerSetSlot`, `BlockChangedAck`) when the client still has
        // unacknowledged chunk batches in flight. Fast-acking clients (`unacknowledged == 0`)
        // keep full vanilla burst speed (up to 64 chunks/tick), while backed-up sockets
        // taper smoothly (24 -> 12 -> 6) so sustained throughput stays >200 ch/s without
        // piling 10 × 64 = 640 chunks into the TCP send buffer.
        let congestion_cap: usize = match self.unacknowledged_batches {
            0 => MAX_CHUNKS_PER_TICK as usize,
            1 => 24,
            2 => 12,
            _ => 6,
        };
        // Taken out of `self` for the call and put back at the end: a sending tick allocates nothing once the
        // buffer has grown to the largest batch this player has been sent.
        let mut sent = std::mem::take(&mut self.sent);
        sent.clear();
        self.collect_into(player_pos, congestion_cap, resolve, &mut sent);
        let written = sent.len();
        // An empty frame is the codec's rejection sentinel for a packet over
        // the 2 MiB wire / 8 MiB inflated caps. Vanilla's encoder throws and
        // disconnects (`Connection`); never count that chunk as
        // seen or finish a batch that contains it.
        if sent.iter().any(|(_, body)| body.is_empty()) {
            for (pos, _) in &sent {
                if self.pending.insert(pack(*pos)) {
                    self.candidates_dirty = true;
                }
            }
            conn.disconnect("Packet too large");
            sent.clear();
            self.sent = sent;
            return 0;
        }
        if written > 0 {
            self.unacked_stall_ticks = 0;
            self.unacknowledged_batches += 1;
            conn.send(wp::ChunkBatchStart::ID, &wp::ChunkBatchStart);
            for (pos, body) in &sent {
                self.seen.insert(*pos);
                if framed {
                    // Pre-framed by the caller: queue bytes verbatim.
                    beichen_net::send_frame(conn, body);
                } else {
                    // `data` covers everything after x,z
                    // (`encode_chunk_packet_body` output — heightmaps + section
                    // data + block entities + light).
                    conn.send(wp::LevelChunkWithLight::ID, &wp::LevelChunkWithLight {
                        x: pos.x,
                        z: pos.z,
                        data: body.clone(),
                    });
                }
            }
            conn.send(wp::ChunkBatchFinished::ID, &wp::ChunkBatchFinished {
                batch_size: written as i32,
            });
            self.batch_quota -= written as f32;
        }
        sent.clear();
        self.sent = sent;
        // Reclaim join-storm scratch capacity once the pending queue drains.
        if self.pending.is_empty() && self.pending.capacity() > 64 {
            self.pending.shrink_to(32);
        }
        if self.candidates.capacity() > 128 && self.pending.len() <= 32 {
            self.candidates.clear();
            self.candidates_cursor = 0;
            self.candidates_dirty = true;
            self.candidates.shrink_to(32);
        }
        written
    }
}

/// Default Bedrock chunks dispatched per server tick (20 ticks/s -> up to 160 chunks/s burst).
pub const BEDROCK_DEFAULT_CHUNKS_PER_TICK: usize = 8;

/// Payload for Bedrock `NetworkChunkPublisherUpdate` (`0x79`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockPublisherUpdate {
    pub center_x: i32,
    pub center_y: i32,
    pub center_z: i32,
    pub radius_blocks: u32,
}

/// Bedrock-native chunk streaming state.
///
/// Unlike Java's [`ChunkSender`], Bedrock has no `ChunkBatchStart`/`ChunkBatchFinished`
/// ack loop (which would stall Bedrock clients after one batch) and unloads out-of-range
/// chunks client-side via `NetworkChunkPublisherUpdate` (`0x79`) instead of `ForgetLevelChunk`.
pub struct BedrockChunkSender {
    pending: FxHashSet<i64>,
    /// Chunks currently sent to this Bedrock client.
    pub seen: FxHashSet<ChunkPos>,
    /// Current tracking view.
    pub view: Option<TrackingView>,
    /// Negotiated chunk radius (`2..=max_radius`).
    pub radius: i32,
    /// Server-enforced maximum Bedrock chunk radius.
    pub max_radius: i32,
    /// Target chunks per tick (default [`BEDROCK_DEFAULT_CHUNKS_PER_TICK`]).
    pub chunks_per_tick: usize,
    /// Optional chunks/sec rate cap (`<= 0.0` = unlimited).
    pub max_send_rate_per_sec: f64,
    batch_quota: f32,
    last_publisher: Option<(ChunkPos, i32)>,
    candidates: Vec<(i64, i32, i32)>,
    sent: Vec<(ChunkPos, bytes::Bytes)>,
}

impl BedrockChunkSender {
    pub fn new(initial_radius: i32, max_radius: i32) -> Self {
        let max_r = max_radius.max(2);
        let init_r = initial_radius.clamp(2, max_r);
        Self {
            pending: FxHashSet::default(),
            seen: FxHashSet::default(),
            view: None,
            radius: init_r,
            max_radius: max_r,
            chunks_per_tick: BEDROCK_DEFAULT_CHUNKS_PER_TICK,
            max_send_rate_per_sec: -1.0,
            batch_quota: 0.0,
            last_publisher: None,
            candidates: Vec::new(),
            sent: Vec::new(),
        }
    }

    pub fn mark_pending(&mut self, pos: ChunkPos) {
        if self.seen.contains(&pos) {
            return;
        }
        self.pending.insert(pack(pos));
    }

    pub fn is_pending(&self, pos: ChunkPos) -> bool {
        self.pending.contains(&pack(pos))
    }

    /// Remove a chunk from tracking (Bedrock clients unload out-of-radius chunks
    /// automatically on `NetworkChunkPublisherUpdate`, so no forget packet is sent).
    pub fn drop_chunk(&mut self, pos: ChunkPos) {
        self.seen.remove(&pos);
        self.pending.remove(&pack(pos));
    }

    /// Reset streaming state on dimension change; forces a fresh publisher update.
    pub fn reset_for_dimension_change(&mut self, center: ChunkPos) {
        self.pending.clear();
        self.seen.clear();
        self.last_publisher = None;
        self.view = Some(TrackingView {
            center,
            view_distance: self.radius,
        });
    }

    /// Handle inbound Bedrock `RequestChunkRadius` (`0x45`).
    ///
    /// Clamps `requested` to `2..=self.max_radius`, updates `self.radius`, invalidates
    /// `last_publisher` if the radius changed, and returns the clamped radius to send
    /// in `ChunkRadiusUpdated` (`0x46`).
    pub fn on_request_chunk_radius(&mut self, requested: i32) -> i32 {
        let clamped = requested.clamp(2, self.max_radius.max(2));
        if clamped != self.radius {
            self.radius = clamped;
            self.last_publisher = None;
        }
        clamped
    }

    /// Return `Some(BedrockPublisherUpdate)` whenever the player has crossed into a new
    /// chunk or their negotiated radius changed since the last `NetworkChunkPublisherUpdate`.
    pub fn take_publisher_update(
        &mut self,
        player_chunk: ChunkPos,
        player_y: i32,
    ) -> Option<BedrockPublisherUpdate> {
        let key = (player_chunk, self.radius);
        if self.last_publisher == Some(key) {
            return None;
        }
        self.last_publisher = Some(key);
        Some(BedrockPublisherUpdate {
            center_x: player_chunk.x * 16,
            center_y: player_y,
            center_z: player_chunk.z * 16,
            radius_blocks: (self.radius.max(1) as u32) * 16,
        })
    }

    /// Pace and emit the next nearest ready Bedrock `LevelChunk` bodies without any
    /// Java batch-ack stall. Returns the number of chunks emitted this tick.
    pub fn send_next_chunks(
        &mut self,
        player_pos: ChunkPos,
        resolve: &mut dyn FnMut(ChunkPos) -> Probe,
        emit: &mut dyn FnMut(ChunkPos, bytes::Bytes),
    ) -> usize {
        let rate_cap = if self.max_send_rate_per_sec > 0.0 {
            (self.max_send_rate_per_sec / 20.0) as f32
        } else {
            f32::INFINITY
        };
        let per_tick = (self.chunks_per_tick.max(1) as f32).min(rate_cap);
        let max_batch = per_tick.max(1.0);
        self.batch_quota = (self.batch_quota + per_tick).min(max_batch);
        if self.batch_quota < 1.0 || self.pending.is_empty() {
            return 0;
        }

        let slots = self.batch_quota.floor().max(1.0) as usize;
        let attempts = slots * RESOLVE_ATTEMPTS_PER_SLOT;

        let mut order = std::mem::take(&mut self.candidates);
        order.clear();
        order.extend(self.pending.iter().map(|p| {
            let pos = unpack(*p);
            let dx = (pos.x - player_pos.x) as i64;
            let dz = (pos.z - player_pos.z) as i64;
            (dx * dx + dz * dz, pos.x, pos.z)
        }));
        if order.len() > attempts {
            order.select_nth_unstable(attempts - 1);
            order.truncate(attempts);
        }
        order.sort_unstable();

        let mut sent = std::mem::take(&mut self.sent);
        sent.clear();
        for &(_, x, z) in &order {
            if sent.len() == slots {
                break;
            }
            let pos = ChunkPos::new(x, z);
            match resolve(pos) {
                Probe::Send(body) => {
                    if body.is_empty() {
                        continue;
                    }
                    self.pending.remove(&pack(pos));
                    sent.push((pos, body));
                }
                Probe::Wait | Probe::Gone => {}
            }
        }
        self.candidates = order;

        let written = sent.len();
        for (pos, body) in sent.drain(..) {
            self.seen.insert(pos);
            emit(pos, body);
        }
        self.sent = sent;
        if written > 0 {
            self.batch_quota -= written as f32;
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 26.2 clamps `unacknowledgedBatches` at 0
    /// (`PlayerChunkSender`): a client acking more batches than
    /// were sent must not leave the counter negative, or it would never
    /// reach 0 again and `batch_quota` would stop being reset on acks.
    #[test]
    fn extra_batch_acks_clamp_unacknowledged_at_zero() {
        let mut sender = ChunkSender::default();
        // One in-flight batch, then two acks (one more than was sent).
        sender.unacknowledged_batches = 1;
        sender.on_batch_received(1.0);
        assert_eq!(sender.unacknowledged_batches, 0);
        assert_eq!(sender.batch_quota, 1.0);
        sender.on_batch_received(1.0);
        assert_eq!(sender.unacknowledged_batches, 0);
        assert_eq!(sender.batch_quota, 1.0);
    }

    /// A chunk whose encoded frame exceeds the protocol limit is not silently marked seen: vanilla's
    /// encoder exception disconnects the client (`Connection`).
    #[test]
    fn oversized_chunk_frame_disconnects_without_marking_seen() {
        use beichen_net::{ConnHandle, OutBatch, OutMsg};
        use parking_lot::Mutex;
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let conn = ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: beichen_net::ClientProtocol::Java777,
            sink: false,
        };
        let pos = ChunkPos::new(0, 0);
        let mut sender = ChunkSender::default();
        sender.batch_quota = 1.0;
        sender.mark_pending(pos);
        let sent = sender.send_next_chunks_framed(pos, &conn, &mut |_| Probe::Send(bytes::Bytes::new()));
        assert_eq!(sent, 0);
        assert!(sender.seen.is_empty(), "an oversized chunk is not acknowledged as sent");
        assert!(sender.is_pending(pos), "the failed chunk stays pending");
        assert!(conn.terminal.load(std::sync::atomic::Ordering::Relaxed));
        assert!(matches!(rx.try_recv(), Ok(OutMsg::Disconnect { .. })));
    }

    /// Restoring handoff state replaces the pending set wholesale, so the
    /// cached nearest-first candidate order (built from the pre-restore set
    /// at the same player position) must be rebuilt: restored chunks would
    /// otherwise never be reached by the cursor walk.
    #[test]
    fn restore_handoff_state_rebuilds_the_cached_candidate_order() {
        let mut sender = ChunkSender::default();
        sender.batch_quota = 9.0;
        for x in 0..4 {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        // Prime the cached order + cursor at this player position.
        let sent = sender.collect_next(ChunkPos::new(0, 0), &mut |_| Probe::Wait);
        assert!(sent.is_empty());
        assert!(!sender.candidates_dirty && sender.candidates_pos == Some(ChunkPos::new(0, 0)));

        sender.restore_handoff_state(
            3,
            Some(TrackingView { center: ChunkPos::new(0, 0), view_distance: 4 }),
            [ChunkPos::new(9, 0)],
            [ChunkPos::new(7, 0), ChunkPos::new(8, 0)],
            2.0,
            9.0,
            1,
            2,
        );
        assert_eq!(sender.level_id(), 3);
        assert!(sender.seen.contains(&ChunkPos::new(9, 0)));
        assert_eq!(sender.unacknowledged_batches(), 1);
        assert_eq!(sender.max_unacknowledged_batches(), 2);
        let sent = sender.collect_next(ChunkPos::new(0, 0), &mut |_| Probe::Send(bytes::Bytes::new()));
        assert_eq!(
            sent.iter().map(|(p, _)| p.x).collect::<Vec<_>>(),
            vec![7, 8],
            "restored pending chunks send nearest-first instead of walking the stale cache"
        );
        assert!(sender.pending.is_empty());
        assert!(sender.pending_positions().is_empty());
    }

    /// A poisoned snapshot cannot wedge pacing: NaN desired rate falls back
    /// to the floor (as in `on_batch_received`), a negative quota clamps to
    /// zero, and the batch counters clamp into their valid ranges.
    #[test]
    fn restore_handoff_state_sanitizes_poisoned_pacing_values() {
        let mut sender = ChunkSender::default();
        sender.restore_handoff_state(0, None, [], [], f32::NAN, -3.0, -2, 0);
        assert_eq!(sender.desired_chunks_per_tick(), MIN_CHUNKS_PER_TICK);
        assert_eq!(sender.batch_quota(), 0.0);
        assert_eq!(sender.unacknowledged_batches(), 0);
        assert_eq!(sender.max_unacknowledged_batches(), 1);
    }

    /// An in-flight `Probe::Wait` chunk stays pending (and its frame job runs in
    /// parallel) without head-of-line blocking already-ready chunks behind it.
    #[test]
    fn a_nearer_waiting_chunk_does_not_hol_block_ready_chunks() {
        let mut sender = ChunkSender::default();
        sender.batch_quota = 9.0;
        for x in 0..10 {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        sender.mark_pending(ChunkPos::new(40, 0));
        let mut resolves = Vec::new();
        let sent = sender.collect_next(ChunkPos::new(0, 0), &mut |p| {
            resolves.push(p);
            if p.x == 40 { Probe::Send(bytes::Bytes::from_static(&[1])) } else { Probe::Wait }
        });
        assert_eq!(sent.len(), 1, "ready chunk sends immediately instead of stalling behind Wait");
        assert_eq!(sent[0].0, ChunkPos::new(40, 0));
        assert_eq!(
            resolves,
            (0..10).chain([40]).map(|x| ChunkPos::new(x, 0)).collect::<Vec<_>>(),
            "the walk still probes every candidate nearest-first (warming their frame jobs)"
        );
        assert_eq!(sender.pending.len(), 10, "waiting chunks stay pending for the next tick");
        assert!(!sender.is_pending(ChunkPos::new(40, 0)));
    }

    /// Cached candidate cursor retries a previously `Probe::Wait` chunk on the next tick
    /// and skips already-sent chunks without losing or duplicating any chunk.
    #[test]
    fn cached_cursor_retries_wait_chunk_without_re_sending_completed_chunks() {
        let mut sender = ChunkSender::default();
        sender.batch_quota = 4.0;
        for x in 0..4 {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        let mut ready_zero = false;
        let first = sender.collect_next(ChunkPos::new(0, 0), &mut |p| {
            if p.x == 0 && !ready_zero {
                Probe::Wait
            } else {
                Probe::Send(bytes::Bytes::from(vec![p.x as u8]))
            }
        });
        assert_eq!(
            first.iter().map(|(p, _)| p.x).collect::<Vec<_>>(),
            vec![1, 2, 3],
            "ready chunks behind Wait stream immediately"
        );
        assert!(sender.is_pending(ChunkPos::new(0, 0)));
        assert_eq!(sender.pending.len(), 1);

        ready_zero = true;
        let second = sender.collect_next(ChunkPos::new(0, 0), &mut |p| {
            if p.x == 0 && !ready_zero {
                Probe::Wait
            } else {
                Probe::Send(bytes::Bytes::from(vec![p.x as u8]))
            }
        });
        assert_eq!(
            second.iter().map(|(p, _)| p.x).collect::<Vec<_>>(),
            vec![0],
            "waiting chunk delivers as soon as it becomes ready"
        );
        assert!(sender.pending.is_empty());
    }

    /// A `Probe::Gone` chunk is vanilla's stale-pending case
    /// (`getChunkToSend` null — a leftover `pendingChunks` entry): it stays
    /// pending and does NOT stop the walk, so a farther ready chunk still
    /// sends past it.
    #[test]
    fn a_gone_chunk_stays_pending_without_holding_back_a_farther_one() {
        let mut sender = ChunkSender::default();
        sender.batch_quota = 9.0;
        for x in 0..10 {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        sender.mark_pending(ChunkPos::new(40, 0));
        let sent = sender.collect_next(ChunkPos::new(0, 0), &mut |p| {
            if p.x == 40 { Probe::Send(bytes::Bytes::new()) } else { Probe::Gone }
        });
        assert_eq!(sent.len(), 1, "the ready chunk is sent in this batch");
        assert_eq!(sent[0].0, ChunkPos::new(40, 0));
        assert_eq!(sender.pending.len(), 10, "the gone chunks stay pending");
    }

    /// Nearest first, at most `floor(batchQuota)` per batch, and a batch that finds nothing sendable is empty.
    #[test]
    fn batch_takes_nearest_sendable_up_to_quota() {
        let mut sender = ChunkSender::default();
        sender.batch_quota = 3.0;
        for x in [5, 1, 3, 2, 4] {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        let sent = sender.collect_next(ChunkPos::new(0, 0), &mut |_| Probe::Send(bytes::Bytes::new()));
        let xs: Vec<i32> = sent.iter().map(|(p, _)| p.x).collect();
        assert_eq!(xs, vec![1, 2, 3]);
        assert!(sender.collect_next(ChunkPos::new(0, 0), &mut |_| Probe::Gone).is_empty());
    }

    /// The full-sort `collect_next` that the cached selection replaced: sort every pending chunk, then take up to
    /// `max(floor(batchQuota) * RESOLVE_ATTEMPTS_PER_SLOT, MIN_RESOLVE_ATTEMPTS)` attempts. Kept here as the reference
    /// the randomized test compares against.
    fn reference_collect(pending: &mut FxHashSet<i64>, batch_quota: f32, player_pos: ChunkPos,
                         resolve: &mut dyn FnMut(ChunkPos) -> Probe) -> Vec<(ChunkPos, bytes::Bytes)> {
        let slots = batch_quota.floor().max(1.0) as usize;
        let attempts = (slots * RESOLVE_ATTEMPTS_PER_SLOT).max(MIN_RESOLVE_ATTEMPTS);
        let mut order: Vec<(i64, i32, i32)> = pending
            .iter()
            .map(|p| {
                let pos = unpack(*p);
                let dx = (pos.x - player_pos.x) as i64;
                let dz = (pos.z - player_pos.z) as i64;
                (dx * dx + dz * dz, pos.x, pos.z)
            })
            .collect();
        order.sort_unstable();
        let mut sent = Vec::new();
        for (_, x, z) in order.into_iter().take(attempts) {
            if sent.len() == slots {
                break;
            }
            let pos = ChunkPos::new(x, z);
            match resolve(pos) {
                Probe::Send(body) => {
                    pending.remove(&pack(pos));
                    sent.push((pos, body));
                }
                Probe::Wait | Probe::Gone => {}
            }
        }
        sent
    }

    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Deterministic per-position answer: roughly `1/mw` of positions
    /// `Wait` (a frame still in flight) and `1/mg` `Gone` (a stale pending
    /// entry). `0` disables that outcome.
    fn decide(pos: ChunkPos, salt: u64, mw: u64, mg: u64) -> Probe {
        let h = (pos.x as i64).wrapping_mul(73_856_093) ^ (pos.z as i64).wrapping_mul(19_349_663) ^ salt as i64;
        let h = (h as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        if mw > 0 && (h >> 40) % mw == 0 {
            Probe::Wait
        } else if mg > 0 && (h >> 30) % mg == 0 {
            Probe::Gone
        } else {
            Probe::Send(bytes::Bytes::from(vec![pos.x as u8, pos.z as u8]))
        }
    }

    /// The selection gives the same resolve order, the same sent batch and the same leftover pending set as the
    /// full sort it replaced, for random pending sets (dense enough for equal distances), player positions,
    /// fractional quotas and unresolved patterns. Keys are unique per position, so there is no tie to break.
    #[test]
    fn selection_matches_the_full_sort_it_replaced() {
        let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
        let mut selected_rounds = 0;
        for round in 0..600u64 {
            let span = 4 + rng.below(60);
            let count = rng.below(1200) as usize;
            let player = ChunkPos::new(rng.below(40) as i32 - 20, rng.below(40) as i32 - 20);
            let quota = 1.0 + rng.below(6300) as f32 / 100.0;
            let salt = rng.next();
            let mw = [0u64, 2, 3, 5][rng.below(4) as usize];
            let mg = [0u64, 4, 7, 9][rng.below(4) as usize];
            let mut pending = FxHashSet::default();
            for _ in 0..count {
                let x = rng.below(span) as i32 - (span / 2) as i32;
                let z = rng.below(span) as i32 - (span / 2) as i32;
                pending.insert(pack(ChunkPos::new(x, z)));
            }
            if pending.len() > (quota.floor().max(1.0) as usize) * RESOLVE_ATTEMPTS_PER_SLOT {
                selected_rounds += 1;
            }

            let mut sender = ChunkSender::default();
            sender.batch_quota = quota;
            sender.pending = pending.clone();
            let mut new_calls = Vec::new();
            let new_sent = sender.collect_next(player, &mut |p| {
                new_calls.push(p);
                decide(p, salt, mw, mg)
            });

            let mut ref_pending = pending.clone();
            let mut ref_calls = Vec::new();
            let ref_sent = reference_collect(&mut ref_pending, quota, player, &mut |p| {
                ref_calls.push(p);
                decide(p, salt, mw, mg)
            });

            assert_eq!(new_calls, ref_calls, "round {round}: resolve order");
            assert_eq!(new_sent, ref_sent, "round {round}: sent batch");
            assert_eq!(sender.pending, ref_pending, "round {round}: leftover pending set");
        }
        assert!(selected_rounds > 100, "the selection branch ran in {selected_rounds} rounds");
    }

    /// Timing for the change notes (run `--release --ignored --nocapture`): per-call cost of `collect_next` with
    /// about 1,100 pending chunks, and the same work summed over 50 players, against the full-sort reference.
    /// Both sides clone the pending set per call, so the clone cost is in both numbers.
    #[test]
    #[ignore = "timing only"]
    fn collect_next_timing() {
        let mut rng = XorShift(0xD1B5_4A32_D192_ED03);
        let mut senders = Vec::new();
        let mut pendings = Vec::new();
        for _ in 0..50 {
            let player = ChunkPos::new(rng.below(64) as i32, rng.below(64) as i32);
            let mut pending = FxHashSet::default();
            for x in -16..=16 {
                for z in -16..=16 {
                    if x * x + z * z <= 16 * 16 + 1 && rng.below(10) < 9 {
                        pending.insert(pack(ChunkPos::new(player.x + x, player.z + z)));
                    }
                }
            }
            let mut sender = ChunkSender::default();
            sender.batch_quota = 9.0;
            pendings.push((player, pending.clone()));
            sender.pending = pending;
            senders.push(sender);
        }
        let n = pendings[0].1.len();
        let iters = 2000;
        let mut sink = 0usize;
        let t = std::time::Instant::now();
        for _ in 0..iters {
            for (sender, (player, _)) in senders.iter_mut().zip(&pendings) {
                let before = sender.pending.clone();
                sink += sender.collect_next(*player, &mut |p| decide(p, 7, 1_000_000, 0)).len();
                sender.pending = before;
            }
        }
        let new_ns = t.elapsed().as_nanos() as f64 / (iters * 50) as f64;
        let t = std::time::Instant::now();
        for _ in 0..iters {
            for (player, pending) in &pendings {
                let mut p = pending.clone();
                sink += reference_collect(&mut p, 9.0, *player, &mut |q| decide(q, 7, 1_000_000, 0)).len();
            }
        }
        let ref_ns = t.elapsed().as_nanos() as f64 / (iters * 50) as f64;
        println!("collect_next pending~{n}: selection {new_ns:.0} ns/call, full sort {ref_ns:.0} ns/call; sink {sink}");
    }

    #[test]
    fn bedrock_chunk_sender_paces_without_batch_ack_stall_and_tracks_publisher_updates() {
        let mut sender = BedrockChunkSender::new(8, 12);
        assert_eq!(sender.radius, 8);

        // First publisher update emitted on initial chunk.
        let u1 = sender.take_publisher_update(ChunkPos::new(0, 0), 64);
        assert_eq!(
            u1,
            Some(BedrockPublisherUpdate {
                center_x: 0,
                center_y: 64,
                center_z: 0,
                radius_blocks: 128,
            })
        );
        // Same chunk + radius -> no duplicate update.
        assert_eq!(sender.take_publisher_update(ChunkPos::new(0, 0), 65), None);

        // Moving to a new chunk triggers a fresh publisher update.
        let u2 = sender.take_publisher_update(ChunkPos::new(1, 0), 64);
        assert_eq!(
            u2,
            Some(BedrockPublisherUpdate {
                center_x: 16,
                center_y: 64,
                center_z: 0,
                radius_blocks: 128,
            })
        );

        // RequestChunkRadius clamps to 2..=max_radius and forces a fresh publisher update.
        assert_eq!(sender.on_request_chunk_radius(32), 12);
        assert_eq!(sender.on_request_chunk_radius(1), 2);
        let u3 = sender.take_publisher_update(ChunkPos::new(1, 0), 64);
        assert_eq!(u3.unwrap().radius_blocks, 32);

        // Queue 15 chunks and send across multiple ticks without any Java batch ack.
        sender.chunks_per_tick = 4;
        for x in 0..15 {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        let mut emitted = Vec::new();
        let n1 = sender.send_next_chunks(
            ChunkPos::new(0, 0),
            &mut |p| Probe::Send(bytes::Bytes::from(vec![p.x as u8])),
            &mut |p, _| emitted.push(p),
        );
        let n2 = sender.send_next_chunks(
            ChunkPos::new(0, 0),
            &mut |p| Probe::Send(bytes::Bytes::from(vec![p.x as u8])),
            &mut |p, _| emitted.push(p),
        );
        assert_eq!(n1, 4);
        assert_eq!(n2, 4);
        assert_eq!(emitted.len(), 8);
        assert_eq!(
            emitted.iter().map(|p| p.x).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 5, 6, 7],
            "nearest-first ordering across consecutive ticks without batch-ack stall"
        );
        assert_eq!(sender.seen.len(), 8);

        // Dimension change clears state and re-arms publisher update.
        sender.reset_for_dimension_change(ChunkPos::new(0, 0));
        assert!(sender.seen.is_empty());
        assert!(!sender.is_pending(ChunkPos::new(8, 0)));
        assert!(sender.take_publisher_update(ChunkPos::new(0, 0), 64).is_some());
    }

    #[test]
    fn cross_dimension_reset_drops_stale_chunks_and_guards_level_id() {
        use beichen_net::{ConnHandle, OutBatch};
        use parking_lot::Mutex;
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let conn = ConnHandle {
            id: 42,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: beichen_net::ClientProtocol::Java777,
            sink: false,
        };

        let mut sender = ChunkSender::default();
        // Bind to level 1 (e.g. height-256 End world) and send one batch.
        sender.set_level(1);
        let old_pos = ChunkPos::new(0, 0);
        sender.mark_pending(old_pos);
        sender.mark_pending(ChunkPos::new(1, 0));
        let sent_old = sender.send_next_chunks_framed_for_level(
            1,
            old_pos,
            &conn,
            &mut |_| Probe::Send(bytes::Bytes::from_static(&[1, 2, 3, 4])),
        );
        assert_eq!(sent_old, 2);
        assert_eq!(sender.unacknowledged_batches, 1);
        assert_eq!(sender.seen.len(), 2);
        while rx.try_recv().is_ok() {}

        // Queue another old-dimension chunk, then switch to level 0 (height-384 Overworld)
        // BEFORE sending Respawn.
        sender.mark_pending(ChunkPos::new(2, 0));
        let prev_gen = sender.dimension_gen();
        sender.clear_for_dimension_change(0);
        assert_eq!(sender.level_id(), 0);
        assert_eq!(sender.dimension_gen(), prev_gen + 1);
        assert!(sender.seen.is_empty());
        assert!(!sender.is_pending(ChunkPos::new(2, 0)));
        assert_eq!(sender.unacknowledged_batches, 0);

        // Any stale attempt to stream level 1 chunks after switching to level 0 is rejected.
        sender.mark_pending(ChunkPos::new(3, 0));
        let leaked = sender.send_next_chunks_framed_for_level(
            1,
            old_pos,
            &conn,
            &mut |_| Probe::Send(bytes::Bytes::from_static(&[9, 9, 9, 9])),
        );
        assert_eq!(leaked, 0, "stale level chunks must never transmit after dimension change");
        assert!(rx.try_recv().is_err(), "no wire frames emitted on mismatched level");

        // Re-attach on level 0 and verify fresh chunks stream cleanly without stalling.
        let new_center = ChunkPos::new(10, -5);
        sender.reset_for_level_change(0, new_center, 4);
        sender.mark_pending(new_center);
        let sent_new = sender.send_next_chunks_framed_for_level(
            0,
            new_center,
            &conn,
            &mut |_| Probe::Send(bytes::Bytes::from_static(&[5, 6, 7, 8])),
        );
        assert_eq!(sent_new, 1);
        assert!(sender.seen.contains(&new_center));
        assert!(rx.try_recv().is_ok(), "fresh destination chunks transmit cleanly");
    }

    fn test_conn() -> (beichen_net::ConnHandle, tokio::sync::mpsc::UnboundedReceiver<beichen_net::OutMsg>) {
        use beichen_net::{ConnHandle, OutBatch};
        use parking_lot::Mutex;
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            ConnHandle {
            id: 7,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
                protocol: beichen_net::ClientProtocol::Java777,
                sink: false,
            },
            rx,
        )
    }

    /// The load token bucket issues exactly the configured rate: the
    /// fraction must survive the cap (30/s at 20 TPS is 1.5/tick — a cap
    /// at 1.5 floors to 1/tick = 20/s forever), for sub- and super-tick
    /// rates alike, and the idle burst stays bounded by one tick.
    #[test]
    fn load_quota_preserves_fraction_at_the_configured_rate() {
        for rate in [10.0f64, 15.0, 20.0, 25.0, 30.0, 35.0, 40.0, 50.0] {
            let mut quota = 0.0f64;
            let mut issued = 0usize;
            for _ in 0..200 {
                quota = load_quota_after_accrual(quota, rate);
                let budget = quota.floor() as usize;
                for _ in 0..budget {
                    issued += 1;
                    quota -= 1.0;
                }
            }
            assert_eq!(issued as f64, rate * 10.0, "rate {rate}/s over 200 ticks");
        }
        // No spending: the balance still caps at one tick's whole requests.
        let mut quota = 0.0f64;
        for _ in 0..200 {
            quota = load_quota_after_accrual(quota, 30.0);
        }
        assert_eq!(quota.floor(), 2.0, "30/s bursts at most ceil(1.5) after idle accrual");
        assert_eq!(load_quota_after_accrual(0.5, 0.0), 0.5);
        assert_eq!(load_quota_after_accrual(0.5, f64::NAN), 0.5);
    }

    /// A `seen` chunk (the client already holds it) is never re-pended:
    /// resize re-entry, eligibility regain, and stale deferred-load
    /// drains all re-mark seen chunks and must be no-ops. After the
    /// chunk leaves (`drop_chunk` removes it from `seen`) it is
    /// markable again, exactly once.
    #[test]
    fn seen_chunk_is_never_re_pended_until_it_leaves() {
        let mut sender = ChunkSender::default();
        let pos = ChunkPos::new(3, -2);
        sender.seen.insert(pos);
        sender.mark_pending(pos);
        assert!(!sender.is_pending(pos), "seen chunk must not be re-pended (duplicate full send)");
        assert!(!sender.queue_pending_load(pos), "seen chunk needs no load request");
        sender.seen.remove(&pos);
        sender.mark_pending(pos);
        assert!(sender.is_pending(pos), "after leaving, the chunk is markable again");
    }

    /// Deferred load requests dedupe on the view-change events that
    /// (re)queue them, and retaining to the current view drops the
    /// entries a turn/resize left behind.
    #[test]
    fn deferred_load_queue_dedupes_and_retains_in_view_only() {
        let mut sender = ChunkSender::default();
        assert!(sender.queue_pending_load(ChunkPos::new(5, 0)));
        assert!(!sender.queue_pending_load(ChunkPos::new(5, 0)), "duplicate queue entry");
        assert!(sender.queue_pending_load(ChunkPos::new(100, 0)));
        sender.retain_pending_loads_in_view(TrackingView { center: ChunkPos::new(0, 0), view_distance: 4 });
        assert_eq!(sender.pop_pending_load(), Some(ChunkPos::new(5, 0)));
        assert_eq!(sender.pop_pending_load(), None, "out-of-view entry was retained away");
        let near = ChunkPos::new(1, 0);
        let edge = ChunkPos::new(4, 0);
        sender.queue_pending_load(edge);
        sender.queue_pending_load(near);
        sender.retain_pending_loads_in_view(TrackingView { center: ChunkPos::new(0, 0), view_distance: 4 });
        assert_eq!(sender.pending_loads.front(), Some(&near));
        sender.prioritize_load(edge);
        sender.prioritize_load(edge);
        assert_eq!(sender.pop_pending_load(), Some(edge));
        assert_eq!(sender.pop_pending_load(), Some(near));
        assert_eq!(sender.pop_pending_load(), None);
    }

    /// A probe window full of `Gone` chunks (attempt cap exhausted with
    /// slots unfilled) defers instead of re-probing the same prefix
    /// forever: ready chunks behind the prefix send, and every deferred
    /// chunk is still delivered once it becomes sendable.
    #[test]
    fn gone_prefix_defers_instead_of_starving_ready_chunks_behind_it() {
        let mut sender = ChunkSender::default();
        sender.batch_quota = 1.0;
        for x in 0..20 {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        let first = sender.collect_next(ChunkPos::new(0, 0), &mut |p| {
            if p.x < 16 { Probe::Gone } else { Probe::Send(bytes::Bytes::from(vec![p.x as u8])) }
        });
        assert!(first.is_empty(), "the attempt-capped first walk reaches only the Gone prefix");
        let second = sender.collect_next(ChunkPos::new(0, 0), &mut |p| {
            if p.x < 16 { Probe::Gone } else { Probe::Send(bytes::Bytes::from(vec![p.x as u8])) }
        });
        assert_eq!(second.iter().map(|(p, _)| p.x).collect::<Vec<_>>(), vec![16], "ready chunk behind the Gone prefix sends next walk");
        let mut delivered: Vec<i32> = second.iter().map(|(p, _)| p.x).collect();
        for _ in 0..100 {
            if sender.pending.is_empty() {
                break;
            }
            delivered.extend(sender.collect_next(ChunkPos::new(0, 0), &mut |p| Probe::Send(bytes::Bytes::from(vec![p.x as u8]))).iter().map(|(p, _)| p.x));
        }
        assert!(sender.pending.is_empty(), "deferred chunks are not stranded: {delivered:?}");
        delivered.sort_unstable();
        assert_eq!(delivered, (0..20).collect::<Vec<_>>(), "every chunk delivered exactly once");
    }

    /// A lost batch ack must not stall still-pending chunks forever:
    /// after the recovery bound the gate resets and pending chunks
    /// flow, while chunks from the unacked batch stay `seen` and are
    /// never resent.
    #[test]
    fn lost_batch_ack_recovers_without_resending_seen_chunks() {
        let (conn, _rx) = test_conn();
        let mut sender = ChunkSender::default();
        sender.mark_pending(ChunkPos::new(0, 0));
        let first = sender.send_next_chunks_framed(ChunkPos::new(0, 0), &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[1])));
        assert_eq!(first, 1);
        assert_eq!(sender.unacknowledged_batches, 1, "pre-ack cap is one batch");
        sender.mark_pending(ChunkPos::new(1, 0));
        sender.mark_pending(ChunkPos::new(2, 0));
        for _ in 0..ACK_STALL_RECOVERY_TICKS - 1 {
            assert_eq!(
                sender.send_next_chunks_framed(ChunkPos::new(0, 0), &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[2]))),
                0,
                "gate stays closed inside the recovery bound"
            );
        }
        let recovered = sender.send_next_chunks_framed(ChunkPos::new(0, 0), &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[3])));
        assert_eq!(recovered, 2, "only the still-pending chunks send after recovery");
        assert_eq!(sender.seen.len(), 3, "the lost batch's chunk is held exactly once, not resent");
        assert!(sender.pending.is_empty());
    }

    /// A level-mismatched send refuses to transmit but keeps the queues:
    /// the dimension path owns the reset, and a stale caller for one
    /// tick must not silently discard still-wanted chunks.
    #[test]
    fn level_mismatched_send_keeps_pending_for_the_bound_level() {
        let (conn, _rx) = test_conn();
        let mut sender = ChunkSender::default();
        sender.set_level(0);
        let pos = ChunkPos::new(4, 4);
        sender.mark_pending(pos);
        assert!(sender.queue_pending_load(ChunkPos::new(9, 9)));
        let leaked = sender.send_next_chunks_framed_for_level(1, pos, &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[9])));
        assert_eq!(leaked, 0);
        assert!(sender.is_pending(pos), "pending survives a mismatched stale call");
        assert_eq!(sender.pending_loads.len(), 1, "deferred loads survive too");
        let sent = sender.send_next_chunks_framed_for_level(0, pos, &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[9])));
        assert_eq!(sent, 1, "the bound level sends on the next call");
    }

    /// Congestion-aware batch slot cap: full 64 chunks when unacked == 0, then tapers
    /// (`24 -> 12 -> 6`) as unacknowledged batches build up so roaming bots don't
    /// pack multi-MB chunk bursts into loopback TCP buffers ahead of interactive packets.
    #[test]
    fn congestion_aware_batch_cap_tapers_on_unacked_batches() {
        let (conn, _rx) = test_conn();
        let mut sender = ChunkSender::default();
        sender.desired_chunks_per_tick = 64.0;
        sender.max_unacknowledged_batches = 10;
        for i in 0..200 {
            sender.mark_pending(ChunkPos::new(i, 0));
        }
        let s0 = sender.send_next_chunks_framed(ChunkPos::new(0, 0), &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[1])));
        assert_eq!(s0, 64, "unacked=0 emits full 64-chunk batch");
        assert_eq!(sender.unacknowledged_batches, 1);

        let s1 = sender.send_next_chunks_framed(ChunkPos::new(0, 0), &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[1])));
        assert_eq!(s1, 24, "unacked=1 tapers to 24 chunks");
        assert_eq!(sender.unacknowledged_batches, 2);

        let s2 = sender.send_next_chunks_framed(ChunkPos::new(0, 0), &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[1])));
        assert_eq!(s2, 12, "unacked=2 tapers to 12 chunks");
        assert_eq!(sender.unacknowledged_batches, 3);

        let s3 = sender.send_next_chunks_framed(ChunkPos::new(0, 0), &conn, &mut |_| Probe::Send(bytes::Bytes::from_static(&[1])));
        assert_eq!(s3, 6, "unacked>=3 tapers to 6 chunks");
        assert_eq!(sender.unacknowledged_batches, 4);
    }

    #[test]
    fn chunk_seen_set_recenters_and_drains_overflow_after_walk() {
        let mut set = ChunkSeenSet::default();
        // Start around (0, 0), keep it resident while walking to (40, -32) so
        // `seen` never becomes empty (matching continuous player travel).
        set.insert(ChunkPos::new(0, 0));
        let mut expected = Vec::new();
        for dx in -4..=4 {
            for dz in -4..=4 {
                let p = ChunkPos::new(40 + dx, -32 + dz);
                assert!(set.insert(p));
                expected.push(p);
            }
        }
        // Now drop the old chunk at (0, 0): all 81 active chunks sit in `overflow`.
        assert!(set.remove(&ChunkPos::new(0, 0)));
        assert_eq!(set.overflow.len(), expected.len());
        set.recenter(ChunkPos::new(40, -32));
        assert!(
            set.overflow.is_empty(),
            "recenter must pull all nearby chunks back into the 32x32 inline bitset"
        );
        assert_eq!(set.len(), expected.len());
        for &p in &expected {
            assert!(set.contains(&p), "missing {p:?} after recenter");
        }
        // Far chunk stays in overflow alongside inline entries.
        let far = ChunkPos::new(200, 200);
        assert!(set.insert(far));
        set.recenter(ChunkPos::new(40, -32)); // within 8 chunks of center: no-op
        assert!(set.contains(&far));
        assert_eq!(set.len(), expected.len() + 1);
    }
}
