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
const RESOLVE_ATTEMPTS_PER_SLOT: usize = 2;

/// What the resolver knows about one pending chunk
/// (`ChunkMap.getChunkToSend`, ChunkMap, plus the port's
/// off-thread frame cache):
///
/// - `Send` — the chunk's framed bytes are ready: it is written, in
///   nearest-first order, like a `LevelChunk` out of `getChunkToSend`.
/// - `Wait` — the chunk is sendable but its packet is still being built
///   (`getChunkToSend` cannot hit this: vanilla's pending set only ever
///   holds already-sendable chunks — `markChunkPendingToSend` looks the
///   chunk up first, ChunkMap). A `Wait` chunk stays pending
///   AND ends the batch's candidate walk: sending the farther chunk behind
///   it would put a farther chunk on the wire before a nearer one, which
///   vanilla never does (`collectChunksToSend` sorts the batch
///   nearest-first, PlayerChunkSender).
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
    pub fn contains(&self, x: i32, z: i32) -> bool {
        is_within_distance(self.center.x, self.center.z, self.view_distance, x, z, true)
    }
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
    /// Chunks the player currently sees (post-diff); used for the world
    /// unload bookkeeping.
    pub seen: FxHashSet<ChunkPos>,
    /// Scratch for `collect_next`'s candidate keys, reused across calls.
    candidates: Vec<(i64, i32, i32)>,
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
            max_send_rate_per_sec: -1.0,
            max_load_rate_per_sec: -1.0,
            load_quota: 0.0,
            pending_loads: std::collections::VecDeque::new(),
            view: None,
            seen: FxHashSet::default(),
            candidates: Vec::new(),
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
        self.pending.insert(pack(pos));
    }

    /// Dimension change: the sender's `seen`/`pending` sets are reset with the
    /// view, and no `ForgetLevelChunk` goes out for the old view. Vanilla's
    /// `removePlayerImmediately(CHANGED_DIMENSION)` runs `Entity.setRemoved`,
    /// whose level callback drops the view while `isAlive()` is already false
    /// (`Entity`, `ChunkMap.removeEntity`), so `dropChunk`
    /// sends nothing. The respawn packet unloads the chunks client-side, and
    /// `ServerPlayer.teleport` re-sends the new dimension's view from scratch.
    pub fn reset_for_dimension_change(&mut self, center: ChunkPos, view_distance: i32) {
        self.pending.clear();
        self.pending_loads.clear();
        self.seen.clear();
        self.view = Some(TrackingView { center, view_distance });
    }

    /// `dropChunk` (PlayerChunkSender): a pending chunk is removed
    /// silently; otherwise `ForgetLevelChunk` goes out only while the player
    /// is alive (`player.isAlive()`, LivingEntity: not removed
    /// and health above 0). `alive` is that test, computed by the caller.
    pub fn drop_chunk(&mut self, conn: &ConnHandle, pos: ChunkPos, alive: bool) {
        self.seen.remove(&pos);
        if self.pending.remove(&pack(pos)) {
            return;
        }
        if alive {
            conn.send(wp::ForgetLevelChunk::ID, &wp::ForgetLevelChunk { pos });
        }
    }

    /// `isPending` — used by `isChunkTracked` (ChunkMap).
    pub fn is_pending(&self, pos: ChunkPos) -> bool {
        self.pending.contains(&pack(pos))
    }

    /// `onChunkBatchReceivedByClient` (PlayerChunkSender).
    pub fn on_batch_received(&mut self, desired: f32) {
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

    /// `collectChunksToSend` (PlayerChunkSender): the nearest
    /// pending chunks, up to `floor(batchQuota)`, appended to `sent`.
    ///
    /// Vanilla's pending set holds only sendable chunks
    /// (`markChunkPendingToSend` looks the chunk up first,
    /// ChunkMap), so a vanilla batch IS the nearest-first
    /// prefix of pending — the client never sees a farther chunk before a
    /// nearer one. The port's resolver frames off-thread, so a pending
    /// chunk can be sendable-but-not-framed ([`Probe::Wait`]): it stays
    /// pending and closes the batch's send prefix — letting the chunks
    /// behind it pass would be the out-of-order wire the vanilla rule
    /// forbids — while the walk keeps resolving past it so the blocked
    /// chunks' frame jobs still start this tick. A [`Probe::Gone`]
    /// answer is vanilla's stale-pending case (`getChunkToSend` null): it
    /// stays pending, costs an attempt, and the walk continues. Attempts
    /// are capped at `RESOLVE_ATTEMPTS_PER_SLOT` per slot, so a poisoned
    /// pending set cannot resolve every entry in one tick.
    fn collect_into(&mut self, player_pos: ChunkPos,
                    resolve: &mut dyn FnMut(ChunkPos) -> Probe,
                    sent: &mut Vec<(ChunkPos, bytes::Bytes)>) {
        let slots = self.batch_quota.floor().max(1.0) as usize;
        let attempts = slots * RESOLVE_ATTEMPTS_PER_SLOT;
        // Nearest first; the chunk coordinates break ties, so the order does not depend on hash iteration.
        // The keys are unique (one per pending position), so the `attempts` smallest keys are exactly the first
        // `attempts` entries of a full sort: select them and sort only those.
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
        // A `Wait` blocks the SEND prefix, not the walk: past the first
        // waiting chunk nothing may be written (that would reorder the
        // wire), but the remaining candidates are still resolved, so a
        // sendable-but-unframed chunk behind it gets its frame job started
        // now instead of one per tick — without this, a fresh view drained
        // at exactly one chunk per tick (265 one-chunk batches on a Nether
        // join, measured).
        let mut blocked = false;
        for &(_, x, z) in &order {
            if sent.len() == slots {
                break;
            }
            let pos = ChunkPos::new(x, z);
            match resolve(pos) {
                Probe::Send(body) => {
                    // Ready but behind a waiting nearer chunk: stays pending
                    // unsent (wire order), the probe cost was a cache hit.
                    if blocked {
                        continue;
                    }
                    self.pending.remove(&pack(pos));
                    sent.push((pos, body));
                }
                // A nearer sendable-but-unframed chunk closes the batch's
                // send prefix: sending past it reorders the wire (the old
                // `None`-skip produced 109-256 inversions per fresh view
                // against the 26.3 oracle — measured).
                Probe::Wait => blocked = true,
                // Vanilla's `getChunkToSend` null (stale pending): skip it.
                Probe::Gone => {}
            }
        }
        self.candidates = order;
    }

    /// `collect_next` with a fresh batch vector, for the unit tests: production always goes through `collect_into`.
    #[cfg(test)]
    fn collect_next(&mut self, player_pos: ChunkPos,
                    resolve: &mut dyn FnMut(ChunkPos) -> Probe) -> Vec<(ChunkPos, bytes::Bytes)> {
        let mut sent = Vec::new();
        self.collect_into(player_pos, resolve, &mut sent);
        sent
    }

    /// Shared body of both senders. A chunk whose frame is empty was rejected
    /// by the encoder; vanilla's encoder exception disconnects
    /// (`Connection`), so the chunk stays pending/unseen rather
    /// than being silently lost.
    fn send_next_chunks_inner(&mut self, player_pos: ChunkPos, conn: &ConnHandle,
                            resolve: &mut dyn FnMut(ChunkPos) -> Probe,
                            framed: bool) -> usize {
        if self.unacknowledged_batches >= self.max_unacknowledged_batches {
            return 0;
        }
        let rate_cap = if self.max_send_rate_per_sec > 0.0 {
            (self.max_send_rate_per_sec / 20.0) as f32
        } else {
            f32::INFINITY
        };
        let per_tick = self.desired_chunks_per_tick.min(rate_cap);
        let max_batch = per_tick.max(1.0);
        self.batch_quota = (self.batch_quota + per_tick).min(max_batch);
        if self.batch_quota < 1.0 || self.pending.is_empty() {
            return 0;
        }
        // Taken out of `self` for the call and put back at the end: a sending tick allocates nothing once the
        // buffer has grown to the largest batch this player has been sent.
        let mut sent = std::mem::take(&mut self.sent);
        sent.clear();
        self.collect_into(player_pos, resolve, &mut sent);
        let written = sent.len();
        // An empty frame is the codec's rejection sentinel for a packet over
        // the 2 MiB wire / 8 MiB inflated caps. Vanilla's encoder throws and
        // disconnects (`Connection`); never count that chunk as
        // seen or finish a batch that contains it.
        if sent.iter().any(|(_, body)| body.is_empty()) {
            for (pos, _) in &sent {
                self.pending.insert(pack(*pos));
            }
            conn.disconnect("Packet too large");
            sent.clear();
            self.sent = sent;
            return 0;
        }
        if written > 0 {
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

    /// `collectChunksToSend` takes the nearest pending chunks that are
    /// sendable (PlayerChunkSender). A nearer chunk whose frame
    /// is still in flight is `Probe::Wait`: it stays pending AND closes the
    /// batch's send prefix — sending the ready farther chunk past it would
    /// put a farther chunk on the wire before a nearer one, which vanilla's
    /// nearest-first batch never does. The walk itself continues past the
    /// wait, so every sendable candidate behind it still gets resolved (its
    /// frame job starts this tick, not one per tick).
    /// (Before: a `None` skipped the unresolved chunk, so the far chunk
    /// went first — the 109-256 inversions measured against the 26.3
    /// oracle.)
    #[test]
    fn a_nearer_waiting_chunk_is_not_passed_by_a_farther_ready_one() {
        let mut sender = ChunkSender::default();
        sender.batch_quota = 9.0;
        for x in 0..10 {
            sender.mark_pending(ChunkPos::new(x, 0));
        }
        sender.mark_pending(ChunkPos::new(40, 0));
        let mut resolves = Vec::new();
        let sent = sender.collect_next(ChunkPos::new(0, 0), &mut |p| {
            resolves.push(p);
            if p.x == 40 { Probe::Send(bytes::Bytes::new()) } else { Probe::Wait }
        });
        assert!(sent.is_empty(), "nothing leaves past a waiting nearer chunk");
        assert_eq!(
            resolves,
            (0..10).chain([40]).map(|x| ChunkPos::new(x, 0)).collect::<Vec<_>>(),
            "the walk still probes every candidate nearest-first (warming their frame jobs)"
        );
        assert_eq!(sender.pending.len(), 11, "every chunk stays pending");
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

    /// The full-sort `collect_next` that the selection replaced: sort every pending chunk, then take the first
    /// `floor(batchQuota) * 2` attempts. Kept here as the reference the randomized test compares against.
    fn reference_collect(pending: &mut FxHashSet<i64>, batch_quota: f32, player_pos: ChunkPos,
                         resolve: &mut dyn FnMut(ChunkPos) -> Probe) -> Vec<(ChunkPos, bytes::Bytes)> {
        let slots = batch_quota.floor().max(1.0) as usize;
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
        let mut blocked = false;
        for (_, x, z) in order.into_iter().take(slots * RESOLVE_ATTEMPTS_PER_SLOT) {
            if sent.len() == slots {
                break;
            }
            let pos = ChunkPos::new(x, z);
            match resolve(pos) {
                Probe::Send(body) => {
                    if blocked {
                        continue;
                    }
                    pending.remove(&pack(pos));
                    sent.push((pos, body));
                }
                Probe::Wait => blocked = true,
                Probe::Gone => {}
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
}
