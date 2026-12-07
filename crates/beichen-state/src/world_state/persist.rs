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
        for (e, team, riders) in live {
            let count = 1 + beichen_player::entity::nbt::rider_tree_len(&riders);
            let mut eids = (0..count).map(|_| {
                let eid = *next_eid;
                *next_eid += 1;
                eid
            });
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
            )
            .is_some();
            if inserted {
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
        // `storeChunkSections` reads the status first and refuses a chunk whose
        // read is still in flight (`PersistentEntitySectionManager:
        // 179-184`): the stored file is authoritative until the answer lands,
        // so writing now would drop the entities it holds.
        if self.world.entity_chunks.get(&pos).is_some_and(|s| {
            matches!(s, beichen_world::state::EntityChunkState::Pending)
        }) {
            return false;
        }
        let mut raw_tags: Vec<Compound> = self.persistence.raw.remove(&pos).unwrap_or_default();
        let has_limits = self.entity_save_limits.values().any(|&v| v >= 0);
        let mut type_counts: std::collections::HashMap<&str, usize> =
            if has_limits { std::collections::HashMap::new() } else { std::collections::HashMap::new() };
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
            let live = self
                .entities
                .iter()
                .filter(|e| !e.removed && chunk_of(e.feet_pos()) == pos && is_root(&self.entities, e));
            for e in live {
                let short = e.kind.type_name().strip_prefix("minecraft:").unwrap_or(e.kind.type_name());
                if let Some(&cap) = self.entity_save_limits.get(short) {
                    if cap >= 0 {
                        let already = raw_counts.get(short).copied().unwrap_or(0);
                        let c = type_counts.entry(short).or_insert(already);
                        if *c >= cap as usize {
                            continue;
                        }
                        *c += 1;
                    }
                }
                tags.push(entity_tree_to_nbt(e, &|id| self.entities.get(id)));
            }
        } else {
            tags = raw_tags;
            let live = self
                .entities
                .iter()
                .filter(|e| !e.removed && chunk_of(e.feet_pos()) == pos && is_root(&self.entities, e));
            for e in live {
                tags.push(entity_tree_to_nbt(e, &|id| self.entities.get(id)));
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
        if !self.save_entity_chunk(pos) {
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
        if self.persistence.deferred_unloads.is_empty() {
            return Vec::new();
        }
        let mut list: Vec<ChunkPos> = self.persistence.deferred_unloads.keys().copied().collect();
        list.sort_by_key(|c| (c.x, c.z));
        let mut done = Vec::new();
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
                // The read landed: its payload is the chunk's stored state
                // that was never instantiated, and it goes through the same
                // store as an ordinary unload (which forgets the status).
                let payload = self.world.take_entities(pos);
                if self.unload_entity_chunk(pos, payload) {
                    done.push(pos);
                }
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
        done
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
