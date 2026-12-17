//! Entity-chunk persistence glue — the `Server`-bound half of vanilla's
//! `PersistentEntitySectionManager` + `EntityStorage` (world
//! level/entity/PersistentEntitySectionManager, …/chunk/storage/
//! EntityStorage).
//!
//! Division of labour with `beichen-world`:
//!
//! - the `ChunkIo` pool owns the region files under `<world>/entities/`
//!   (`World::request_entities` queues a read with every chunk load, the
//!   worker decodes the NBT off-thread);
//! - [`Level::instantiate_entity_chunk`] is the tick-thread half
//!   (`processPendingLoads`): it turns the decoded compounds into live
//!   entities, keeps unmodelled ids as raw NBT (`EntityStorage` round-trip)
//!   and drops duplicate UUIDs;
//! - [`Level::save_entity_chunk`] is `storeChunkSections` (serialize the
//!   chunk's entities, or store the empty marker) and
//!   [`Level::unload_entity_chunk`] `processChunkUnload` (store, then drop
//!   the entities of the evicted chunk).
//!
//! Tick-thread cost: decode happened on the IO worker, so a load is O(entities
//! in the loaded chunk) `NonPlayerEntity` constructions + one store/tracker
//! insert each. Saves serialize the chunk's entities once per autosave
//! (`autosavePeriod` 6000) and once per unload.

use mc_data::math::ChunkPos;
use mc_nbt::Compound;
use rustc_hash::{FxHashMap, FxHashSet};

use beichen_player::entity::nbt::{entity_from_nbt, entity_tree_to_nbt, EntityLoad, LoadedEntity, RiderLoad};
use beichen_player::entity::store::{EntityStore, NonPlayerEntity};
use beichen_player::entity::EntityTracker;
use crate::level::{Level, LevelId};

/// Per-level `PersistentEntitySectionManager` state that has no place in the
/// world's IO bookkeeping: the raw compounds of stored entities this build
/// does not simulate.
#[derive(Default)]
pub struct EntityPersistence {
    /// `chunk → stored entities with no live model` (unknown/unported ids,
    /// or item stacks carrying components we cannot round-trip). Re-saved
    /// verbatim so nothing is lost.
    pub raw: FxHashMap<ChunkPos, Vec<Compound>>,
    /// `chunksToUnload` — evicted chunks whose store was deferred because
    /// their entity read was still in flight (vanilla keeps the chunk queued
    /// until the read lands instead of dropping its entities). The value is
    /// the retry count, so a store that never converges is reported once
    /// instead of logging every housekeeping tick.
    pub deferred_unloads: FxHashMap<ChunkPos, u32>,
    /// Chunks the entity autosave still has to store
    /// (`PersistentEntitySectionManager.autoSave` spread over ticks): filled
    /// by `Level::begin_entity_autosave`, drained by
    /// `Level::drain_entity_autosave`. Vanilla serializes every entity chunk
    /// on the autosave tick (`autoSave`, `PersistentEntitySectionManager
    ///  Java`); serializing them at a bounded count per tick keeps
    /// `world-housekeeping` under the tick budget the way the chunk drain
    /// already does.
    pub autosave_queue: std::collections::VecDeque<ChunkPos>,
    /// Incremental `BEICHEN_CHECKPOINT_TICKS` cycle state (see
    /// [`Level::checkpoint_step`]): cursors over integer-only snapshots taken
    /// at cycle start. No serialized entity state is retained here: a chunk
    /// flushed this cycle is serialized from the live store in the same
    /// step that writes it, so nothing can go stale mid-cycle. All of it is
    /// dropped when the cycle completes, so a checkpoint cycle retains no
    /// queues between cycles.
    pub checkpoint: CheckpointProgress,
    /// Server checkpoint *sweep* gate, stored on the overworld level (the
    /// checkpoint driver's cycle anchor): `true` from sweep start until the
    /// player queue is empty AND every level's cycle has completed. It must
    /// outlive any single level cycle — levels finish at different speeds
    /// than the player queue drains, and without the gate a finished level
    /// would look like "no cycle running" and re-enqueue/re-begin work the
    /// sweep already settled. Independent of [`CheckpointProgress`] (which
    /// resets per level cycle) so skipped steps (e.g. while a checkpoint
    /// writer batch is still in flight) keep the sweep high.
    pub checkpoint_sweep_active: bool,
}

/// Resident chunks whose positions one [`Level::checkpoint_step`] scans for
/// dirtiness. The scan itself is integer keys only; the chunk clones happen
/// in the bounded save slice below.
pub const CHECKPOINT_CHUNK_SCAN_PER_STEP: usize = 256;
/// Dirty chunks cloned+saved per checkpoint step (matches the autosave
/// sweep's `AUTOSAVE_CHUNKS_PER_TICK` clone budget).
pub const CHECKPOINT_CHUNK_SAVES_PER_STEP: usize = 4;
/// Entity-chunk candidates one checkpoint step visits (eligibility checks
/// only for chunks it skips; a visited eligible chunk is serialized whole,
/// see [`CHECKPOINT_ENTITY_ROOTS_PER_STEP`]).
pub const CHECKPOINT_ENTITY_SCAN_PER_STEP: usize = 256;
/// Root trees serialized per checkpoint step. A root's NBT is
/// ~0.1-0.3 ms of tick-thread encode, so 16 keeps a step near ~2-5 ms worst
/// case and under ~1 ms for typical chunks. The budget binds across
/// chunks, never within one: a chunk is flushed atomically from the live
/// store in a single step, so a chunk denser than the budget still
/// completes in that step (pushing it over budget) instead of being
/// deferred for ever or written from a partial tag set.
pub const CHECKPOINT_ENTITY_ROOTS_PER_STEP: usize = 16;
/// Entity chunks flushed (raw clone + root tags + limits + queue) per step.
pub const CHECKPOINT_ENTITY_WRITES_PER_STEP: usize = 8;

/// One level's in-flight checkpoint cycle. Snapshots are chunk positions
/// only (taken once at cycle start); everything expensive — chunk clones,
/// root serialization, raw-compound clones — happens in the bounded slices
/// of [`Level::checkpoint_step`], in FIFO cursor order, so every resident
/// chunk is reached fairly and no queue can grow mid-cycle. Entity work is
/// NOT snapshotted beyond candidate positions: a candidate chunk is
/// serialized from the live store in the very step that flushes it, so
/// entities that spawn, move or are picked up mid-cycle are captured (or
/// dropped) exactly as they stand at flush time. A chunk that only gains
/// an entity outside the candidate snapshot is not flushed this cycle at
/// all — it waits, live in memory, for the next cycle rather than being
/// overwritten empty.
#[derive(Default)]
pub struct CheckpointProgress {
    /// A cycle is running (snapshots taken, work remaining).
    pub active: bool,
    /// Resident chunk positions at cycle start + scan cursor.
    pub chunk_keys: Vec<ChunkPos>,
    pub chunk_cursor: usize,
    /// Dirty chunks found by the scan, awaiting their bounded save slice.
    pub chunk_queue: std::collections::VecDeque<ChunkPos>,
    /// Entity-chunk candidates at cycle start (live-entity chunks, read
    /// entity chunks and raw chunks) + flush cursor, sorted so the sweep
    /// order is stable.
    pub entity_keys: Vec<ChunkPos>,
    pub entity_cursor: usize,
}

/// `ChunkPos.pack(BlockPos)` — the chunk a stored entity lives in
/// (`SectionPos.asLong(entity.blockPosition()) >> 4`).
pub fn chunk_of(pos: mc_data::math::Vec3) -> ChunkPos {
    ChunkPos::new(pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4)
}

/// A stored root: a live entity that is not a rider of an entity in the store. Vanilla writes a passenger only inside
/// its vehicle (`Entity.save` returns false for a passenger, `Entity`; `Entity.saveWithoutId` writes
/// `Passengers`), so a root carries its whole riders tree. A rider of a player, or of an entity not in
/// this store, is a root too: a player is never saved as a passenger.
fn is_root(store: &EntityStore, e: &NonPlayerEntity) -> bool {
    e.vehicle.is_none_or(|v| store.get(v).is_none())
}

/// The ids a set of roots takes with it when stored or unloaded: each root and, recursively, its riders. Removed entities
/// are skipped.
fn tree_eids(store: &EntityStore, roots: impl Iterator<Item = i32>) -> Vec<i32> {
    let mut out = Vec::new();
    let mut stack: Vec<i32> = roots.collect();
    while let Some(id) = stack.pop() {
        let Some(e) = store.get(id) else { continue };
        if e.removed {
            continue;
        }
        out.push(id);
        stack.extend(e.passengers.iter().copied());
    }
    out
}


impl Level {
    /// `PersistentEntitySectionManager.processPendingLoads` for one chunk:
    /// build live entities from the decoded payload, keep what the model does
    /// not cover as raw NBT, drop duplicate UUIDs
    /// (`addEntityUuid` refuses an already-known UUID) and entries vanilla
    /// discards on load. Returns the number of live entities added. Each live
    /// entity whose compound carries a `Team` key pushes `(entry, team)` onto
    /// `team_joins`; the caller owns the scoreboard and applies them
    /// (`Entity.load`'s `Team` read, `Entity`). `is_player_uuid` reports the level's online
    /// players, whose UUIDs `addEntityUuid` refuses like any live entity's.
    pub fn instantiate_entity_chunk_with(
        &mut self,
        tracker: &mut EntityTracker,
        next_eid: &mut i32,
        knobs: &beichen_paper::Knobs,
        pos: ChunkPos,
        payload: Vec<Compound>,
        team_joins: &mut Vec<(String, String)>,
        is_player_uuid: &dyn Fn(uuid::Uuid) -> bool,
        add_loaded_tree: &mut dyn FnMut(
            &mut EntityStore,
            &mut EntityTracker,
            &mut dyn Iterator<Item = i32>,
            LevelId,
            LoadedEntity,
            Option<String>,
            Vec<RiderLoad>,
            &beichen_paper::Knobs,
            u64,
            &mut Vec<(String, String)>,
            &dyn Fn(uuid::Uuid) -> bool,
        ) -> Option<i32>,
    ) -> usize {
        let mut live = Vec::with_capacity(payload.len());
        let mut raw = Vec::new();
        for tag in payload {
            let team = tag.get_str("Team").map(str::to_string);
            match entity_from_nbt(&tag) {
                EntityLoad::Live(e) => live.push((*e, team, beichen_player::entity::nbt::riders_from_nbt(&tag))),
                EntityLoad::Opaque => raw.push(tag),
                EntityLoad::Discard => {}
            }
        }
        if raw.is_empty() {
            self.persistence.raw.remove(&pos);
        } else {
            self.persistence.raw.insert(pos, raw);
        }
        let mut added = 0;
        for (mut e, team, riders) in live {
            let root_eid = *next_eid;
            *next_eid += 1;
            // Reserve the 8 consecutive part EIDs (`dragon_eid + 1 ..= + 8`)
            // immediately after the dragon's EID so subsequent entities in the
            // same chunk cannot claim them before `dragon::tick` runs.
            let dragon_parts =
                if let beichen_player::entity::store::EntData::Dragon(dragon) = &mut e.data {
                    let mut part_ids = [0i32; 8];
                    for slot in part_ids.iter_mut() {
                        *slot = *next_eid;
                        *next_eid += 1;
                    }
                    dragon.part_ids = part_ids;
                    Some(part_ids)
                } else {
                    None
                };
            let rider_count = beichen_player::entity::nbt::rider_tree_len(&riders);
            let mut eids = std::iter::once(root_eid).chain((0..rider_count).map(|_| {
                let eid = *next_eid;
                *next_eid += 1;
                eid
            }));
            let before = self.entities.len();
            let inserted = add_loaded_tree(
                &mut self.entities,
                tracker,
                &mut eids,
                LevelId(self.id.0),
                e,
                team,
                riders,
                knobs,
                self.world_ticks.game_seed(),
                team_joins,
                is_player_uuid,
            );
            if let Some(eid) = inserted {
                if let Some(part_ids) = dragon_parts {
                    for part in part_ids {
                        self.dragon_parts.insert(part, eid);
                    }
                }
                added += self.entities.len() - before;
            }
        }
        added
    }

    /// `storeChunkSections(chunkPos)`: write the chunk's live entities plus
    /// the raw compounds, or the empty marker when there is nothing left to
    /// store. Returns `false` when the chunk's entity file was never read —
    /// vanilla requests the load and defers the save, so a stored file can
    /// never be overwritten by a chunk we have not deserialized.
    pub fn save_entity_chunk(&mut self, pos: ChunkPos) -> bool {
        self.save_entity_chunk_with_roots(pos, None)
    }

    fn save_entity_chunk_with_roots(
        &mut self,
        pos: ChunkPos,
        preindexed_roots: Option<&[i32]>,
    ) -> bool {
        // `storeChunkSections` reads the status first and refuses a chunk whose
        // read is still in flight (`PersistentEntitySectionManager:
        // 179-184`): the stored file is authoritative until the answer lands,
        // so writing now would drop the entities it holds.
        if self.world.entity_chunks.get(&pos).is_some_and(|s| {
            matches!(s, beichen_world::state::EntityChunkState::Pending)
        }) {
            return false;
        }
        // Fast path when the caller pre-indexed root entities for a batch unload and
        // this chunk has neither live roots nor opaque raw compounds (95%+ of chunks).
        if let Some(roots) = preindexed_roots
            && roots.is_empty()
            && !self.persistence.raw.contains_key(&pos)
        {
            if self.world.entities_loaded(pos) && !self.world.entity_empty.contains(&pos) {
                self.world.save_entities(pos, None);
                self.world.mark_entities_empty(pos);
            }
            return true;
        }
        let mut raw_tags: Vec<Compound> = self.persistence.raw.remove(&pos).unwrap_or_default();
        let has_limits = self.entity_save_limits.values().any(|&v| v >= 0);
        let mut type_counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        let mut tags: Vec<Compound> = Vec::with_capacity(raw_tags.len());
        if has_limits {
            let mut raw_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for tag in raw_tags.drain(..) {
                let short = tag
                    .get_str("id")
                    .map(|s| s.strip_prefix("minecraft:").unwrap_or(s).to_string());
                if let Some(ref key) = short {
                    if let Some(&cap) = self.entity_save_limits.get(key) {
                        if cap >= 0 {
                            let c = raw_counts.entry(key.clone()).or_insert(0);
                            if *c >= cap as usize {
                                continue;
                            }
                            *c += 1;
                        }
                    }
                }
                tags.push(tag);
            }
            let mut push_live = |e: &NonPlayerEntity| {
                let short = e.kind.type_name().strip_prefix("minecraft:").unwrap_or(e.kind.type_name());
                if let Some(&cap) = self.entity_save_limits.get(short) {
                    if cap >= 0 {
                        let already = raw_counts.get(short).copied().unwrap_or(0);
                        let c = type_counts.entry(short).or_insert(already);
                        if *c >= cap as usize {
                            return;
                        }
                        *c += 1;
                    }
                }
                tags.push(entity_tree_to_nbt(e, &|id| self.entities.get(id)));
            };
            if let Some(roots) = preindexed_roots {
                for &eid in roots {
                    if let Some(e) = self.entities.get(eid)
                        && !e.removed
                    {
                        push_live(e);
                    }
                }
            } else {
                for e in self
                    .entities
                    .iter()
                    .filter(|e| !e.removed && chunk_of(e.feet_pos()) == pos && is_root(&self.entities, e))
                {
                    push_live(e);
                }
            }
        } else {
            tags = raw_tags;
            if let Some(roots) = preindexed_roots {
                for &eid in roots {
                    if let Some(e) = self.entities.get(eid)
                        && !e.removed
                    {
                        tags.push(entity_tree_to_nbt(e, &|id| self.entities.get(id)));
                    }
                }
            } else {
                let live = self
                    .entities
                    .iter()
                    .filter(|e| !e.removed && chunk_of(e.feet_pos()) == pos && is_root(&self.entities, e));
                for e in live {
                    tags.push(entity_tree_to_nbt(e, &|id| self.entities.get(id)));
                }
            }
        }
        // The live list is collected BEFORE the load status is consulted, and
        // an empty list returns true here. Only a chunk with
        // entities to save needs its file read first (FRESH →
        // `requestChunkLoad()` and defer). Deferring an empty chunk instead
        // queued it in `deferred_unloads` for ever on a generating world, where
        // most evicted chunks are fresh terrain with no entities yet.
        if tags.is_empty() {
            // LOADED + nothing to save → `STORE_EMPTY` (`emptyChunks.add`
            // skips the write once the chunk is known empty).
            if self.world.entities_loaded(pos) && !self.world.entity_empty.contains(&pos) {
                self.world.save_entities(pos, None);
                self.world.mark_entities_empty(pos);
            }
            return true;
        }
        if !self.world.entities_loaded(pos) {
            // `ChunkLoadStatus.FRESH` with entities present: request the read
            // and try again on the next pass.
            self.world.request_entities(pos);
            return false;
        }
        let tag = beichen_world::entityio::chunk_entities_nbt(pos, tags);
        // The NBT encode runs on the chunk I/O worker (`IOWorker.storeAsync`), not here.
        self.world.save_entities(pos, Some(tag));
        self.world.mark_entities_present(pos);
        true
    }

    /// Build a single-pass `chunk -> root entity ids` index restricted to `targets`,
    /// avoiding `O(U * E)` full-store entity scans during mass chunk eviction.
    pub fn index_root_entities_for_chunks(
        &self,
        targets: &FxHashSet<ChunkPos>,
    ) -> FxHashMap<ChunkPos, Vec<i32>> {
        let mut by_chunk: FxHashMap<ChunkPos, Vec<i32>> = FxHashMap::default();
        if targets.is_empty() || self.entities.is_empty() {
            return by_chunk;
        }
        for e in self.entities.iter() {
            if e.removed {
                continue;
            }
            let cp = chunk_of(e.feet_pos());
            if targets.contains(&cp) && is_root(&self.entities, e) {
                by_chunk.entry(cp).or_default().push(e.eid);
            }
        }
        by_chunk
    }

    /// `processChunkUnload` → `storeChunkSections` + `unloadEntity`: store
    /// the evicted chunk's entities, then forget them (the live entities are
    /// removed by the caller, which owns the tracker pairing).
    /// `payload` carries compounds that never reached
    /// [`Level::instantiate_entity_chunk`] — they are stored verbatim.
    ///
    /// Returns `false` when the store was deferred (the chunk's entity read
    /// is still in flight): vanilla keeps such a chunk in `chunksToUnload`,
    /// so the caller must keep its entities and retry — dropping them would
    /// lose every entity of the chunk.
    pub fn unload_entity_chunk(&mut self, pos: ChunkPos, payload: Option<Vec<Compound>>) -> bool {
        self.unload_entity_chunk_inner(pos, payload, None)
    }

    /// Batched variant of [`Self::unload_entity_chunk`] using pre-indexed `root_eids`
    /// from [`Self::index_root_entities_for_chunks`]. Returns `Some(eids_to_remove)`
    /// (the chunk's root entities and their rider trees) when the store succeeded, or
    /// `None` when deferred — avoiding both the `save_entity_chunk` and
    /// `entity_ids_in_chunk` full-store scans.
    pub fn unload_entity_chunk_with_roots(
        &mut self,
        pos: ChunkPos,
        payload: Option<Vec<Compound>>,
        root_eids: &[i32],
    ) -> Option<Vec<i32>> {
        if !self.unload_entity_chunk_inner(pos, payload, Some(root_eids)) {
            return None;
        }
        if root_eids.is_empty() {
            Some(Vec::new())
        } else {
            Some(tree_eids(&self.entities, root_eids.iter().copied()))
        }
    }

    fn unload_entity_chunk_inner(
        &mut self,
        pos: ChunkPos,
        payload: Option<Vec<Compound>>,
        preindexed_roots: Option<&[i32]>,
    ) -> bool {
        // `storeChunkSections` visits the *live* entities of the chunk
        // (`getExistingSectionsInChunk(...).filter(shouldBeSaved)`), and its
        // `savedEntityVisitor` is `unloadEntity` — an entity is stored once
        // and then unloaded, never stored and left live. This port has two
        // sources for the same chunk: the payload the read produced (handed
        // over by the eviction, `UnloadedChunk.entities`) and the live
        // entities still in the store. Appending both wrote every restored
        // entity twice under one UUID and the next load's `addEntityUuid`
        // refused the copy (`dropping duplicate UUID`, the staging soak of
        // 2026-10-21: 118 drops).
        //
        // The payload is only authoritative for compounds that never became
        // live (unknown/unported ids). Anything the store already holds is
        // rewritten from its live state by `save_entity_chunk` below, so the
        // payload's version of it is dropped here.
        if let Some(tags) = payload {
            // A compound whose UUID is live ANYWHERE in the store is a stale copy of an entity that moved to another chunk (its file was
            // not rewritten after it left): the live entity is authoritative, so the copy is dropped. Checking only this chunk's roots kept
            // the stale copy, which `save_entity_chunk` wrote back, so the next load met it as a duplicate UUID, and after a restart it
            // would have overridden the live state. Vanilla refuses a known UUID (`addEntityUuid`, PersistentEntitySectionManager).
            let unmodelled: Vec<Compound> = tags
                .into_iter()
                .filter(|tag| match tag.get("UUID") {
                    Some(mc_nbt::Tag::IntArray(u)) if u.len() == 4 => {
                        let mut bytes = [0u8; 16];
                        for (i, v) in u.iter().enumerate() {
                            bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
                        }
                        !self.entities.uuid_loaded(uuid::Uuid::from_bytes(bytes))
                    }
                    // No UUID to compare: keep the compound verbatim (the
                    // raw round-trip path owns it, vanilla would have
                    // refused it at `addEntityUuid`).
                    _ => true,
                })
                .collect();
            if !unmodelled.is_empty() {
                let entry = self.persistence.raw.entry(pos).or_default();
                entry.extend(unmodelled);
            }
        }
        if !self.save_entity_chunk_with_roots(pos, preindexed_roots) {
            // Vanilla retries (`chunksToUnload.removeIf` returns false); the
            // chunk stays queued and its entities stay loaded. A deferral is
            // an ordinary transient (the read is in flight), so it is only
            // logged at debug — `retry_deferred_unloads` warns if it sticks.
            self.persistence.deferred_unloads.entry(pos).or_insert(0);
            tracing::debug!("entity chunk {pos:?} unload deferred (read still in flight) — entities kept");
            return false;
        }
        // The stored form is authoritative from here on: the status goes with
        // the store (`chunkLoadStatuses.remove`, `processChunkUnload`,
        // `PersistentEntitySectionManager`), so the next load reads
        // the file back instead of a payload that predates this store.
        self.persistence.raw.remove(&pos);
        self.persistence.deferred_unloads.remove(&pos);
        self.world.forget_entities(pos);
        true
    }

    /// Retry the deferred `processChunkUnload`s (vanilla's `chunksToUnload`
    /// sweep). Returns the chunks whose store finally succeeded — the caller
    /// unloads their entities (`unloadEntity`).
    pub fn retry_deferred_unloads(&mut self) -> Vec<ChunkPos> {
        self.retry_deferred_unloads_inner().0
    }

    /// Batched variant of [`Self::retry_deferred_unloads`] that returns the live
    /// entity IDs to remove directly, using a single `O(E + D)` entity scan across
    /// all ready deferred chunks instead of `O(D * E)`.
    pub fn retry_deferred_unloads_with_eids(&mut self) -> Vec<i32> {
        self.retry_deferred_unloads_inner().1
    }

    fn retry_deferred_unloads_inner(&mut self) -> (Vec<ChunkPos>, Vec<i32>) {
        if self.persistence.deferred_unloads.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut list: Vec<ChunkPos> = self.persistence.deferred_unloads.keys().copied().collect();
        list.sort_by_key(|c| (c.x, c.z));
        let mut ready: Vec<ChunkPos> = Vec::new();
        for pos in list {
            // `processUnloads` (`PersistentEntitySectionManager`):
            // `chunksToUnload.removeIf` drops a chunk that is visible again,
            // and its entities stay live (`updateChunkStatus` removes the
            // queue entry).
            if self.world.chunk(pos).is_some() {
                self.persistence.deferred_unloads.remove(&pos);
                continue;
            }
            if self.world.entities_loaded(pos) {
                ready.push(pos);
                continue;
            }
            // Read still in flight — count the retry. A store that stays
            // deferred for 30 s is a genuine anomaly worth one warning.
            let attempts = self
                .persistence
                .deferred_unloads
                .entry(pos)
                .or_insert(0);
            *attempts += 1;
            if *attempts == 600 {
                tracing::warn!(
                    "entity chunk {pos:?} entity store still deferred after {attempts} retries — entity read wedged?"
                );
            }
        }
        if ready.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let ready_set: FxHashSet<ChunkPos> = ready.iter().copied().collect();
        let roots_by_chunk = self.index_root_entities_for_chunks(&ready_set);
        let mut done = Vec::with_capacity(ready.len());
        let mut eids = Vec::new();
        for pos in ready {
            // The read landed: its payload is the chunk's stored state
            // that was never instantiated, and it goes through the same
            // store as an ordinary unload (which forgets the status).
            let payload = self.world.take_entities(pos);
            let roots = roots_by_chunk.get(&pos).map(Vec::as_slice).unwrap_or(&[]);
            if let Some(chunk_eids) = self.unload_entity_chunk_with_roots(pos, payload, roots) {
                done.push(pos);
                eids.extend(chunk_eids);
            }
        }
        (done, eids)
    }

    /// Live entity ids the chunk `pos` takes with it when it unloads (the caller unloads them: vanilla `unloadEntity`):
    /// the roots in `pos` and, through each, their riders, wherever those ride. A rider whose vehicle stays loaded is not
    /// unloaded with its own chunk; it is saved inside its vehicle's tree.
    pub fn entity_ids_in_chunk(&self, pos: ChunkPos) -> Vec<i32> {
        let roots = self
            .entities
            .iter()
            .filter(|e| !e.removed && chunk_of(e.feet_pos()) == pos && is_root(&self.entities, e))
            .map(|e| e.eid);
        tree_eids(&self.entities, roots)
    }

    /// The chunk set `PersistentEntitySectionManager.getAllChunksToSave`
    ///  returns: every chunk that has entities
    /// (`getExistingSectionsInChunk`), raw compounds, or a read entity file
    /// (`ChunkLoadStatus.LOADED`). Sorted so the region writes stay
    /// per-region FIFO.
    fn entity_save_targets(&self) -> Vec<ChunkPos> {
        let mut targets: FxHashSet<ChunkPos> = self
            .entities
            .iter()
            .filter(|e| !e.removed)
            .map(|e| chunk_of(e.feet_pos()))
            .collect();
        targets.extend(self.persistence.raw.keys().copied());
        for pos in self.world.chunks.keys() {
            if self.world.entities_loaded(*pos) {
                targets.insert(*pos);
            }
        }
        let mut list: Vec<ChunkPos> = targets.into_iter().collect();
        list.sort_by_key(|c| (c.x, c.z));
        list
    }

    /// Queue FRESH entity chunks before the bounded clean-stop drain. A removal can drop an
    /// item just after a teleport, before the destination ever had a view ticket.
    /// `PersistentEntitySectionManager.saveAll` retries stores after processing pending reads
    /// (`PersistentEntitySectionManager`).
    pub fn queue_live_entity_reads_for_save(&mut self) {
        for e in self.entities.iter().filter(|e| !e.removed) {
            self.world.request_entities(chunk_of(e.feet_pos()));
        }
    }

    /// Whether a checkpoint cycle is part-way through this level. The
    /// server's `checkpoint_dirty` uses the overworld's sweep gate (below),
    /// not this per-level flag, to decide cycle start: a level can finish
    /// its cycle while the sweep's player queue is still draining.
    pub fn checkpoint_cycle_active(&self) -> bool {
        self.persistence.checkpoint.active
    }

    /// The server checkpoint sweep gate (see
    /// [`EntityPersistence::checkpoint_sweep_active`]). Meaningful on the
    /// overworld level, which anchors the driver's sweep.
    pub fn checkpoint_sweep_active(&self) -> bool {
        self.persistence.checkpoint_sweep_active
    }

    /// Set the server checkpoint sweep gate (driver: overworld level only).
    pub fn set_checkpoint_sweep_active(&mut self, on: bool) {
        self.persistence.checkpoint_sweep_active = on;
    }

    /// Begin this level's checkpoint cycle: snapshot resident chunk
    /// positions and live entity ids (integers only) into
    /// [`CheckpointProgress`]. No-op when a cycle is already running or the
    /// level does not save. The driver begins every level exactly once per
    /// sweep; [`Self::checkpoint_step`] never begins a cycle on its own, so
    /// a finished level stays finished until the next sweep.
    pub fn begin_checkpoint_cycle(&mut self) {
        if self.world.no_save || self.world.ephemeral_void || self.persistence.checkpoint.active {
            return;
        }
        let chunk_keys: Vec<ChunkPos> = self.world.chunks.keys().copied().collect();
        // Flush candidates only (positions — never entity state): every
        // chunk that could hold stored entities at cycle start. A chunk
        // that gains its first entity mid-cycle is absent here and is
        // therefore never flushed this cycle; the entity stays resident
        // for the next cycle instead of being overwritten empty.
        let mut entity_set: FxHashSet<ChunkPos> = self
            .entities
            .iter()
            .filter(|e| !e.removed)
            .map(|e| chunk_of(e.feet_pos()))
            .collect();
        entity_set.extend(self.world.entity_chunks.keys().copied());
        entity_set.extend(self.persistence.raw.keys().copied());
        let mut entity_keys: Vec<ChunkPos> = entity_set.into_iter().collect();
        entity_keys.sort_by_key(|c| (c.x, c.z));
        self.persistence.checkpoint = CheckpointProgress {
            active: true,
            chunk_keys,
            entity_keys,
            ..CheckpointProgress::default()
        };
    }

    /// An entity chunk may be flushed this cycle when its read has landed
    /// with an empty payload: a still-unconsumed non-empty payload is
    /// authoritative (never overwritten here), and a quarantined read
    /// (entity or terrain — `World::save_entities` refuses both) keeps its
    /// stored file untouched.
    fn checkpoint_flush_eligible(&self, pos: ChunkPos) -> bool {
        matches!(
            self.world.entity_chunks.get(&pos),
            Some(beichen_world::state::EntityChunkState::Loaded(tags)) if tags.is_empty()
        ) && !self.world.entity_read_quarantined(pos)
            && !self.world.terrain_quarantined(pos)
    }

    /// Apply `entity_save_limits` to a chunk's tags about to be written
    /// (raw compounds first, then live roots, in serialization order — the
    /// same order `save_entity_chunk` counts them in).
    fn apply_checkpoint_limits(&self, tags: &mut Vec<Compound>) {
        if tags.is_empty() {
            return;
        }
        let limits = &self.entity_save_limits;
        if !limits.values().any(|&v| v >= 0) {
            return;
        }
        let mut counts = FxHashMap::default();
        tags.retain(|tag| {
            let Some(id) = tag.get_str("id") else { return true };
            let Some((name, &cap)) =
                limits.get_key_value(id.strip_prefix("minecraft:").unwrap_or(id))
            else {
                return true;
            };
            if cap < 0 {
                return true;
            }
            let count = counts.entry(name).or_insert(0usize);
            *count += 1;
            *count <= cap as usize
        });
    }

    /// One bounded slice of this level's checkpoint cycle
    /// (`BEICHEN_CHECKPOINT_TICKS`; terrain chunks + entity chunks). The
    /// cycle must have been begun with [`Self::begin_checkpoint_cycle`]
    /// (the driver does so once per sweep); with no cycle active this is a
    /// no-op returning `false`. Returns `true` while work remains — the
    /// caller calls again next tick until it settles to `false`.
    ///
    /// Fairness/no-loss contract: cursors only move forward over chunk
    /// snapshots taken at cycle start (positions only, bounded by what is
    /// resident). Per step: at most
    /// [`CHECKPOINT_CHUNK_SCAN_PER_STEP`] chunk keys scanned and
    /// [`CHECKPOINT_CHUNK_SAVES_PER_STEP`] dirty chunks cloned+saved (via
    /// `World::save_chunk`, inside the caller's tick batch when one is
    /// staging); at most [`CHECKPOINT_ENTITY_SCAN_PER_STEP`] entity-chunk
    /// candidates visited and [`CHECKPOINT_ENTITY_WRITES_PER_STEP`] entity
    /// chunks flushed, with at most
    /// [`CHECKPOINT_ENTITY_ROOTS_PER_STEP`] root trees serialized across
    /// chunks — except that one chunk is always serialized whole (see the
    /// constant), so a dense chunk makes progress every step instead of
    /// being split or deferred. A chunk that becomes dirty mid-cycle waits
    /// for the next cycle while staying live in memory, and a chunk whose
    /// save is refused (quarantined/gone) stays dirty for the
    /// unload/next cycle — nothing queued here is ever the only copy of
    /// anything.
    ///
    /// Entity freshness: a candidate chunk is serialized from the live
    /// store in the same step that flushes it (maintained spatial lookup,
    /// exact-chunk/root filtering on live positions, current rider trees),
    /// never from tags cached by an earlier step. An entity picked up,
    /// removed or moved out mid-cycle therefore cannot be resurrected into
    /// its old chunk; an entity spawned or moved into a candidate chunk
    /// before its flush is captured there; and an entity appearing in a
    /// chunk outside the candidate snapshot cannot tombstone that chunk
    /// this cycle (the chunk is simply not flushed). Unknown raw compounds
    /// stay resident across cycles and are cloned only for the chunk being
    /// flushed this step. Block-entity persists ride the existing per-tick
    /// autosave BE drain rather than an unbounded whole-world persist on
    /// the checkpoint tick; a BE persist landing after its chunk was saved
    /// re-dirties the chunk for the next cycle.
    pub fn checkpoint_step(&mut self) -> bool {
        if self.world.no_save || self.world.ephemeral_void {
            return false;
        }
        let mut cp = std::mem::take(&mut self.persistence.checkpoint);
        if !cp.active {
            self.persistence.checkpoint = cp;
            return false;
        }

        // Terrain: bounded dirty scan, then bounded clone+saves.
        let mut scanned = 0;
        while scanned < CHECKPOINT_CHUNK_SCAN_PER_STEP && cp.chunk_cursor < cp.chunk_keys.len() {
            let pos = cp.chunk_keys[cp.chunk_cursor];
            cp.chunk_cursor += 1;
            scanned += 1;
            if self.world.chunks.get(&pos).is_some_and(|lc| lc.chunk.is_dirty())
                && !self.world.terrain_quarantined(pos)
            {
                cp.chunk_queue.push_back(pos);
            }
        }
        let mut saved = 0;
        for _ in 0..CHECKPOINT_CHUNK_SCAN_PER_STEP {
            if saved >= CHECKPOINT_CHUNK_SAVES_PER_STEP { break; }
            let Some(pos) = cp.chunk_queue.pop_front() else { break };
            // Re-check at save time: the chunk may have been saved (or
            // unloaded) since the scan queued it; a clean resident chunk
            // needs no second clone.
            if !self.world.chunks.get(&pos).is_some_and(|lc| lc.chunk.is_dirty()) {
                continue;
            }
            if self.world.save_chunk(pos, &self.world_ticks) {
                saved += 1;
            }
        }

        // Entities: flush candidate chunks one bounded slice at a time.
        // Each eligible chunk is serialized from the live store NOW, in
        // this step — never from tags cached across ticks — so a pickup,
        // move or spawn landing between steps is reflected exactly. Roots
        // are found through the store's maintained spatial index (one
        // locality-bounded query per chunk, never a whole-store scan per
        // chunk) and re-filtered on live removed/chunk/root state; each
        // root's rider tree is serialized from current links. Candidates
        // whose read has not landed request it and are captured by a later
        // cycle. Budgets are checked BEFORE a candidate is consumed, so a
        // chunk deferred by an exhausted root budget is peeked, not
        // dropped, and is never written from a partial or empty tag set;
        // the first chunk of a step always serializes whole, so dense
        // chunks progress instead of starving.
        let mut visits = 0;
        let mut writes = 0;
        let mut roots = 0usize;
        let mut candidates: Vec<i32> = Vec::new();
        while cp.entity_cursor < cp.entity_keys.len()
            && visits < CHECKPOINT_ENTITY_SCAN_PER_STEP
            && writes < CHECKPOINT_ENTITY_WRITES_PER_STEP
        {
            if roots >= CHECKPOINT_ENTITY_ROOTS_PER_STEP {
                break;
            }
            let pos = cp.entity_keys[cp.entity_cursor];
            cp.entity_cursor += 1;
            visits += 1;
            if !self.checkpoint_flush_eligible(pos) {
                // No read landed yet: request it for a resident chunk so a
                // later cycle can flush. Pending reads are already in
                // flight, unconsumed payloads are authoritative, and
                // quarantined reads stay untouched.
                if self.world.entity_chunks.get(&pos).is_none()
                    && self.world.chunks.contains_key(&pos)
                    && !self.world.entity_read_quarantined(pos)
                {
                    self.world.request_entities(pos);
                }
                continue;
            }
            // Raw compounds are cloned only for the chunk flushed now and
            // stay resident for the next cycle.
            let mut tags: Vec<Compound> =
                self.persistence.raw.get(&pos).cloned().unwrap_or_default();
            candidates.clear();
            let x0 = f64::from(pos.x * 16);
            let z0 = f64::from(pos.z * 16);
            self.entities.nearby_entity_eids(
                mc_data::math::Aabb::new(x0, 0.0, z0, x0 + 16.0, 0.0, z0 + 16.0),
                &mut candidates,
            );
            // Store order, matching `save_entity_chunk`'s iteration (and
            // therefore which same-type entities a save limit keeps).
            candidates.sort_unstable_by_key(|&eid| self.entities.position_of(eid));
            let mut live_roots = 0usize;
            for eid in candidates.iter().copied() {
                let Some(e) = self.entities.get(eid) else { continue };
                if e.removed || chunk_of(e.feet_pos()) != pos || !is_root(&self.entities, e) {
                    continue;
                }
                tags.push(entity_tree_to_nbt(e, &|id| self.entities.get(id)));
                live_roots += 1;
            }
            roots += live_roots;
            writes += 1;
            self.apply_checkpoint_limits(&mut tags);
            if !tags.is_empty() {
                self.world.save_entities(pos, Some(beichen_world::entityio::chunk_entities_nbt(pos, tags)));
                self.world.entity_empty.remove(&pos);
            } else if self.world.entity_empty.insert(pos) {
                self.world.save_entities(pos, None);
            }
        }

        let done = cp.chunk_cursor >= cp.chunk_keys.len()
            && cp.chunk_queue.is_empty()
            && cp.entity_cursor >= cp.entity_keys.len();
        if done {
            cp = CheckpointProgress::default();
        }
        let active = cp.active;
        self.persistence.checkpoint = cp;
        active
    }

    /// `PersistentEntitySectionManager.saveAll` — the synchronous store
    /// (`/save-all`, shutdown): every entity chunk in this tick.
    pub fn save_all_entity_chunks(&mut self) {
        for pos in self.entity_save_targets() {
            self.save_entity_chunk(pos);
        }
    }

    /// `PersistentEntitySectionManager.autoSave` — queue every entity chunk
    /// for the per-tick drain. Vanilla runs `autoSave` on the autosave tick
    /// and serializes them all there; the drain below is the same store
    /// spread over ticks (`ChunkMap.CHUNK_SAVED_*` style budgeting), which
    /// is what keeps the periodic save off the slow-tick list.
    pub fn begin_entity_autosave(&mut self) {
        self.persistence.autosave_queue.extend(self.entity_save_targets());
    }

    /// Whether the entity chunks queued by [`Self::begin_entity_autosave`] are not all stored yet.
    pub fn entity_autosave_pending(&self) -> bool {
        !self.persistence.autosave_queue.is_empty()
    }

    /// Store up to `budget` queued entity chunks. A chunk whose store is
    /// deferred (its entity read is still in flight, `storeChunkSections`
    /// `false`) is dropped from the queue like vanilla drops it from
    /// `autoSave`'s loop — the next autosave picks it up, and an eviction
    /// still retries through `deferred_unloads`. Returns the chunks stored
    /// this call (for the autosave report).
    pub fn drain_entity_autosave(&mut self, budget: usize) -> usize {
        let mut stored = 0;
        while stored < budget {
            let Some(pos) = self.persistence.autosave_queue.pop_front() else { break };
            if self.save_entity_chunk(pos) {
                stored += 1;
            }
        }
        stored
    }

    /// Raw (unmodelled) entity compounds currently held for a chunk — test
    /// and diagnostic accessor.
    pub fn raw_entities(&self, pos: ChunkPos) -> Option<&Vec<Compound>> {
        self.persistence.raw.get(&pos)
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;
    use beichen_player::entity::store::{EntData, EntityKind};
    use beichen_world::state::{ChunkStatus, EntityChunkState, LoadedChunk};
    use mc_data::math::Vec3;
    use mc_world::chunk::{Chunk, HeightRange};

    fn level(suffix: &str) -> (Level, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("beichen-checkpoint-{suffix}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let world =
            beichen_world::World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, false).unwrap();
        (Level::overworld(world), dir)
    }

    fn clean_chunks(level: &Level, positions: &[ChunkPos]) -> usize {
        positions.iter().filter(|p| level.world.chunks.get(p).is_some_and(|lc| !lc.chunk.is_dirty())).count()
    }

    fn run_to_completion(level: &mut Level) -> usize {
        level.begin_checkpoint_cycle();
        let mut steps = 0;
        while level.checkpoint_step() {
            steps += 1;
            assert!(steps < 100, "checkpoint cycle must terminate");
        }
        steps
    }

    /// Finish the already-begun cycle (tests mutate the world mid-sweep
    /// between steps, like a pickup/move/spawn landing between ticks).
    fn finish_cycle(level: &mut Level) -> usize {
        let mut steps = 0;
        while level.checkpoint_step() {
            steps += 1;
            assert!(steps < 1000, "checkpoint cycle must terminate");
        }
        steps
    }

    fn loaded_empty_entity_chunk(level: &mut Level, pos: ChunkPos) {
        level.world.entity_chunks.insert(pos, EntityChunkState::Loaded(Vec::new()));
    }

    /// Entity chunks sorting before any target chunk (targets use x >= 100),
    /// so the bounded first step (8 entity writes) cannot reach the targets:
    /// a mutation applied after step one still lands before their flush.
    fn filler_chunks(level: &mut Level, count: i32) {
        for i in 0..count {
            loaded_empty_entity_chunk(level, ChunkPos::new(i, 0));
        }
    }

    fn chunk_center(pos: ChunkPos) -> (f64, f64) {
        (f64::from(pos.x * 16 + 8), f64::from(pos.z * 16 + 8))
    }

    /// A real item entity at feet `(x, y=64, z)` — the store side of what a
    /// dropped stack looks like live (mirrors the store's own test helper).
    fn item_entity(eid: i32, x: f64, z: f64) -> NonPlayerEntity {
        NonPlayerEntity {
            eid,
            uuid: uuid::Uuid::from_u128(eid as u128 + 1),
            kind: EntityKind::Item,
            data: EntData::Item {
                stack: mc_protocol::item::ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:stone").expect("stone"),
                    count: 1,
                    patch: Default::default(),
                },
                pickup_delay: 0,
                age: 0,
                thrower: None,
                target: None,
                health: 5,
            },
            random: mc_random::GameRng::stream(0, eid as u64),
            pos: Vec3::new(x, 64.0, z),
            vel: Vec3::default(),
            level: beichen_world::LevelId(0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: false,
            owner: None,
            owner_uuid: None,
            left_owner: false,
            last_deflected_by: None,
            acceleration_power: beichen_player::entity::store::INITIAL_ACCELERATION_POWER,
            passengers: Vec::new(),
            passenger_save_order: Vec::new(),
            vehicle: None,
            meta_dirty: Vec::new(),
            meta_rev: 0,
            removed: false,
            spawn_data: 0,
            tick_count: 0,
            remaining_fire_ticks: 0,
            fire_bit_sent: false,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: Vec3::default(),
            first_tick: true,
            item_last_move: None,
            last_known_speed: Vec3::ZERO,
            last_known_position: None,
            recent_kinetic_enemies: Default::default(),
            fall_distance: 0.0,
            step: beichen_world::game_event::StepTracker::default(),
            experience_consumed: false,
            custom_name: None,
            custom_name_visible: false,
            silent: false,
            no_gravity: false,
            glowing: false,
            collidable: true,
            permanently_invulnerable: false,
            invulnerable_time: 0,
            portal_cooldown: 0,
            portal_process: None,
            tags: Vec::new(),
            check_interval: 0,
        }
    }

    /// The dirty-chunk slice of a checkpoint cycle clones+saves at most
    /// `CHECKPOINT_CHUNK_SAVES_PER_STEP` chunks per step and reaches every
    /// dirty chunk fairly (FIFO) before the cycle settles.
    #[test]
    fn checkpoint_saves_dirty_chunks_at_bounded_rate() {
        let (mut level, dir) = level("bounded");
        let positions: Vec<ChunkPos> = (0..10).map(|i| ChunkPos::new(i, 0)).collect();
        for pos in &positions {
            let mut chunk = Chunk::new(*pos, HeightRange::OVERWORLD);
            chunk.set_dirty(true);
            level.world.chunks.insert(
                *pos,
                LoadedChunk { chunk, unviewed_ticks: 0, status: ChunkStatus::Full, in_halo: false },
            );
        }

        level.begin_checkpoint_cycle();
        let mut cleaned = 0;
        let mut steps = 0;
        loop {
            let active = level.checkpoint_step();
            steps += 1;
            assert!(steps < 100);
            let now_clean = clean_chunks(&level, &positions);
            assert!(
                now_clean - cleaned <= CHECKPOINT_CHUNK_SAVES_PER_STEP,
                "step {steps} saved {} chunks, over the {CHECKPOINT_CHUNK_SAVES_PER_STEP} bound",
                now_clean - cleaned
            );
            cleaned = now_clean;
            if !active {
                break;
            }
            assert!(level.checkpoint_cycle_active());
        }
        assert_eq!(cleaned, positions.len(), "every dirty chunk is reached, none dropped");
        assert!(!level.checkpoint_cycle_active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Entity flushes are bounded per step, empty chunks take the empty
    /// marker exactly once, and raw compounds stay resident for the next
    /// cycle (never consumed by flushing).
    #[test]
    fn checkpoint_flushes_entities_at_bounded_rate_and_keeps_raw_resident() {
        let (mut level, dir) = level("flush");
        let positions: Vec<ChunkPos> = (0..10).map(|i| ChunkPos::new(0, i)).collect();
        for pos in &positions {
            level.world.entity_chunks.insert(*pos, EntityChunkState::Loaded(Vec::new()));
        }
        // The first three chunks carry raw (unmodelled) compounds.
        for pos in &positions[..3] {
            let mut tag = Compound::new();
            tag.insert("id", mc_nbt::Tag::String("beichen:unmodelled".into()));
            level.persistence.raw.insert(*pos, vec![tag]);
        }

        level.begin_checkpoint_cycle();
        let mut steps = 0;
        loop {
            let active = level.checkpoint_step();
            steps += 1;
            assert!(steps < 100);
            assert!(
                level.world.entity_empty.len() <= CHECKPOINT_ENTITY_WRITES_PER_STEP * steps,
                "entity writes per step must stay bounded"
            );
            if !active {
                break;
            }
        }

        for pos in &positions[3..] {
            assert!(level.world.entity_empty.contains(pos), "empty chunk {pos:?} took the empty marker");
        }
        for pos in &positions[..3] {
            assert!(!level.world.entity_empty.contains(pos), "chunk with raw entities is not marked empty");
            assert_eq!(level.raw_entities(*pos).map(Vec::len), Some(1), "raw compounds stay resident");
        }
        assert!(!level.checkpoint_cycle_active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A chunk whose entity payload landed but was not consumed yet is
    /// authoritative: the checkpoint must not overwrite it (not even with
    /// the empty marker), and its raw compounds stay resident.
    #[test]
    fn checkpoint_never_overwrites_an_unconsumed_entity_payload() {
        let (mut level, dir) = level("payload");
        let pos = ChunkPos::new(3, 3);
        let mut payload_tag = Compound::new();
        payload_tag.insert("id", mc_nbt::Tag::String("minecraft:pig".into()));
        level.world.entity_chunks.insert(pos, EntityChunkState::Loaded(vec![payload_tag]));
        let mut raw_tag = Compound::new();
        raw_tag.insert("id", mc_nbt::Tag::String("beichen:unmodelled".into()));
        level.persistence.raw.insert(pos, vec![raw_tag]);

        run_to_completion(&mut level);

        assert!(!level.world.entity_empty.contains(&pos));
        assert_eq!(level.raw_entities(pos).map(Vec::len), Some(1));
        assert!(!level.checkpoint_cycle_active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An item picked up after the checkpoint sweep began must not be
    /// resurrected into its old chunk's file by tags serialized in an
    /// earlier step: the chunk flushes the empty marker instead.
    #[test]
    fn checkpoint_pickup_mid_sweep_is_not_resurrected() {
        let (mut level, dir) = level("pickup");
        filler_chunks(&mut level, 10);
        let a = ChunkPos::new(100, 0);
        loaded_empty_entity_chunk(&mut level, a);
        let (ax, az) = chunk_center(a);
        level.entities.insert(item_entity(1, ax, az));

        level.begin_checkpoint_cycle();
        assert!(level.checkpoint_step(), "first bounded step leaves the target unflushed");

        // Pickup between checkpoint steps: the entity leaves the store.
        let _ = level.entities.remove(1);
        finish_cycle(&mut level);

        assert!(
            level.world.entity_empty.contains(&a),
            "picked-up item must not be resurrected into its old chunk"
        );
        assert!(!level.checkpoint_cycle_active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An entity moving chunks mid-sweep is written under its destination,
    /// not its source: the source flushes without it (no stale duplicate)
    /// and the destination captures it live (no empty tombstone).
    #[test]
    fn checkpoint_move_mid_sweep_writes_destination_not_source() {
        let (mut level, dir) = level("move");
        filler_chunks(&mut level, 10);
        let a = ChunkPos::new(100, 0);
        let b = ChunkPos::new(101, 0);
        loaded_empty_entity_chunk(&mut level, a);
        loaded_empty_entity_chunk(&mut level, b);
        // The destination's file was previously stored empty; a present
        // write must clear that marker.
        level.world.entity_empty.insert(b);
        let (ax, az) = chunk_center(a);
        let (bx, bz) = chunk_center(b);
        level.entities.insert(item_entity(1, ax, az));

        level.begin_checkpoint_cycle();
        assert!(level.checkpoint_step(), "first bounded step leaves the targets unflushed");

        level.entities.get_mut(1).unwrap().pos = Vec3::new(bx, 64.0, bz);
        finish_cycle(&mut level);

        assert!(level.world.entity_empty.contains(&a), "source chunk no longer holds the moved entity");
        assert!(
            !level.world.entity_empty.contains(&b),
            "destination chunk took the moved entity (not an empty tombstone)"
        );
        assert!(!level.checkpoint_cycle_active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An entity spawned mid-sweep into a candidate chunk is captured by
    /// that chunk's live flush; one spawned into a chunk outside the
    /// candidate snapshot is not flushed (and not tombstoned) this cycle —
    /// it stays live for the next cycle.
    #[test]
    fn checkpoint_spawn_mid_sweep_captured_in_covered_chunk_and_waits_in_uncovered_chunk() {
        let (mut level, dir) = level("spawn");
        filler_chunks(&mut level, 10);
        let b = ChunkPos::new(101, 0);
        let c = ChunkPos::new(200, 0);
        loaded_empty_entity_chunk(&mut level, b);
        level.world.entity_empty.insert(b);
        let (bx, bz) = chunk_center(b);
        let (cx, cz) = chunk_center(c);

        level.begin_checkpoint_cycle();
        assert!(level.checkpoint_step(), "first bounded step leaves the targets unflushed");

        level.entities.insert(item_entity(7, bx, bz));
        level.entities.insert(item_entity(8, cx, cz));
        finish_cycle(&mut level);

        assert!(
            !level.world.entity_empty.contains(&b),
            "spawned entity captured live by its covered chunk's flush"
        );
        assert!(!level.world.entity_empty.contains(&c), "uncovered chunk not tombstoned this cycle");
        assert!(
            !level.world.entity_chunks.contains_key(&c),
            "uncovered chunk not flushed or read this cycle"
        );
        assert!(level.entities.get(8).is_some(), "uncovered spawn stays live for the next cycle");
        assert!(!level.checkpoint_cycle_active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A chunk denser than the per-step root budget is still flushed whole
    /// in one step (atomically — never partially written, never deferred
    /// for ever): every step flushes at least one dense chunk and the cycle
    /// settles within one step per chunk.
    #[test]
    fn checkpoint_dense_chunks_flush_atomically_and_cycle_always_progresses() {
        let (mut level, dir) = level("dense");
        let chunks: Vec<ChunkPos> = (0..10).map(|i| ChunkPos::new(300 + i, 0)).collect();
        let mut eid = 0;
        for pos in &chunks {
            loaded_empty_entity_chunk(&mut level, *pos);
            level.world.entity_empty.insert(*pos);
            for j in 0..40 {
                eid += 1;
                let x = f64::from(pos.x * 16) + 1.0 + f64::from(j % 14);
                let z = f64::from(pos.z * 16) + 1.0 + f64::from(j / 14);
                level.entities.insert(item_entity(eid, x, z));
            }
        }

        level.begin_checkpoint_cycle();
        let mut steps = 0;
        let mut present = 0;
        loop {
            let active = level.checkpoint_step();
            steps += 1;
            assert!(steps < 100, "dense checkpoint cycle must terminate");
            let now_present = chunks.iter().filter(|p| !level.world.entity_empty.contains(p)).count();
            assert!(now_present > present, "step {steps} flushed no dense chunk");
            present = now_present;
            if !active {
                break;
            }
        }
        assert_eq!(present, chunks.len(), "every dense chunk was written present");
        assert!(
            steps <= chunks.len(),
            "dense cycle took {steps} steps for {} chunks (a chunk must finish whole per step)",
            chunks.len()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An empty world completes its begun cycle in a single step, a step
    /// with no begun cycle is a no-op, and the next begun cycle completes
    /// the same way — no state leaks between cycles.
    #[test]
    fn empty_checkpoint_cycle_completes_in_one_step() {
        let (mut level, dir) = level("empty");
        assert!(!level.checkpoint_step(), "no begun cycle: step is a no-op");
        level.begin_checkpoint_cycle();
        assert!(level.checkpoint_cycle_active());
        assert!(!level.checkpoint_step());
        assert!(!level.checkpoint_cycle_active());
        level.begin_checkpoint_cycle();
        assert!(!level.checkpoint_step());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batched_entity_unload_indexes_once_preserves_trees_and_retries_deferred() {
        let (mut level, dir) = level("batch_unload");
        // Populate 200 chunks with 2,000 live entities total (10 per chunk),
        // half unloaded now, half staying resident.
        let mut unload_targets = FxHashSet::default();
        let mut eid = 1i32;
        let mut expected_eids: FxHashSet<i32> = FxHashSet::default();
        for c in 0..200i32 {
            let pos = ChunkPos::new(c, 0);
            loaded_empty_entity_chunk(&mut level, pos);
            let (cx, cz) = chunk_center(pos);
            for k in 0..10 {
                let id = eid;
                eid += 1;
                let mut e = item_entity(id, cx + f64::from(k) * 0.1, cz);
                // Attach k==1 as a passenger of k==0 to verify rider-tree expansion.
                if k == 1 {
                    let veh = id - 1;
                    e.vehicle = Some(veh);
                    level.entities.get_mut(veh).unwrap().passengers.push(id);
                }
                level.entities.insert(e);
                if c < 100 {
                    expected_eids.insert(id);
                }
            }
            if c < 100 {
                unload_targets.insert(pos);
            }
        }
        // Also add a chunk whose entity read is still Pending so it defers, then lands.
        let deferred_pos = ChunkPos::new(500, 0);
        level
            .world
            .entity_chunks
            .insert(deferred_pos, beichen_world::state::EntityChunkState::Pending);
        let (dx, dz) = chunk_center(deferred_pos);
        let deferred_eid = eid;
        level.entities.insert(item_entity(deferred_eid, dx, dz));
        unload_targets.insert(deferred_pos);

        let roots_by_chunk = level.index_root_entities_for_chunks(&unload_targets);
        let mut removed_eids: FxHashSet<i32> = FxHashSet::default();
        for &pos in &unload_targets {
            let roots = roots_by_chunk.get(&pos).map(Vec::as_slice).unwrap_or(&[]);
            match level.unload_entity_chunk_with_roots(pos, None, roots) {
                Some(eids) => {
                    assert_ne!(pos, deferred_pos, "pending read must defer");
                    removed_eids.extend(eids);
                }
                None => {
                    assert_eq!(pos, deferred_pos, "only pending chunk should defer");
                }
            }
        }
        assert_eq!(removed_eids, expected_eids, "must return exact root+rider eids for all 100 chunks");
        assert!(level.persistence.deferred_unloads.contains_key(&deferred_pos));

        // Now mark the deferred read as landed and verify batched retry returns its eid.
        level.world.entity_chunks.insert(
            deferred_pos,
            beichen_world::state::EntityChunkState::Loaded(Vec::new()),
        );
        let retried = level.retry_deferred_unloads_with_eids();
        assert_eq!(retried, vec![deferred_eid]);
        assert!(!level.persistence.deferred_unloads.contains_key(&deferred_pos));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dragon_chunk_reload_reserves_consecutive_part_eids_before_subsequent_entities() {
        let (mut level, dir) = level("dragon-eids");
        let pos = ChunkPos::new(0, 0);
        let (cx, cz) = chunk_center(pos);
        let mut tracker = EntityTracker::default();
        let knobs = beichen_paper::Knobs::base(beichen_paper::KnobBase::Vanilla);
        let mut next_eid = 100i32;
        let mut team_joins = Vec::new();

        let make_tag = |id: &str, u: [i32; 4]| {
            let mut tag = Compound::new();
            tag.put_str("id", id);
            tag.insert("UUID", mc_nbt::Tag::IntArray(u.to_vec()));
            tag.insert(
                "Pos",
                mc_nbt::Tag::List(mc_nbt::List::from_vec(vec![
                    mc_nbt::Tag::Double(cx as f64),
                    mc_nbt::Tag::Double(64.0),
                    mc_nbt::Tag::Double(cz as f64),
                ])),
            );
            tag
        };

        let payload = vec![
            make_tag("minecraft:ender_dragon", [1, 2, 3, 4]),
            make_tag("minecraft:enderman", [5, 6, 7, 8]),
            make_tag("minecraft:end_crystal", [9, 10, 11, 12]),
        ];

        let added = level.instantiate_entity_chunk_with(
            &mut tracker,
            &mut next_eid,
            &knobs,
            pos,
            payload,
            &mut team_joins,
            &|_| false,
            &mut |store, _tracker, eids, _lid, loaded, _team, _riders, _knobs, _seed, _joins, _is_player| {
                let eid = eids.next().unwrap();
                let mut ent = item_entity(eid, loaded.pos.x, loaded.pos.z);
                ent.uuid = loaded.uuid;
                ent.kind = loaded.data.kind();
                ent.data = loaded.data;
                store.insert(ent);
                Some(eid)
            },
        );
        assert_eq!(added, 3);
        assert_eq!(next_eid, 111, "dragon (1) + 8 parts + enderman (1) + crystal (1) = 11 eids");

        let dragon_eid = 100;
        let expected_parts = [101, 102, 103, 104, 105, 106, 107, 108];
        let dragon = level.entities.get(dragon_eid).expect("dragon inserted at 100");
        let beichen_player::entity::store::EntData::Dragon(d) = &dragon.data else {
            panic!("expected dragon at eid 100");
        };
        assert_eq!(d.part_ids, expected_parts);
        for part in expected_parts {
            assert_eq!(
                level.dragon_parts.get(&part),
                Some(&dragon_eid),
                "part {part} must be registered in level.dragon_parts"
            );
            assert!(
                level.entities.get(part).is_none(),
                "part eid {part} must not be claimed by another entity"
            );
        }
        assert!(level.entities.get(109).is_some(), "enderman must get eid 109");
        assert!(level.entities.get(110).is_some(), "end_crystal must get eid 110");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
