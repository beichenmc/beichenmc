//! `Server` level-lifecycle, tick-phase, and flush helpers.
//!
//! Concrete [`LevelCtx`] lives in `beichen-gameplay-world` and is re-exported here.

use bytes::Bytes;
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Encode;

pub use beichen_gameplay_world::LevelCtx;

use crate::entity::store::EntityStore;
use crate::level::{CrossLevelOp, Level, LevelId, knobs_of_level, transition_refused_rider};
use crate::player::conn::ConnExt;
use crate::server::Server;

impl Server {
    /// Borrow level `id` (index into `levels`; always present).
    pub fn level(&self, id: LevelId) -> &Level {
        &self.0.worlds.levels[id.0 as usize]
    }
    /// `Level.getWaypointManager()` (`Level`): the tracked
    /// locator-bar transmitters of `id` (`/waypoint`).
    pub fn waypoints(&self, id: LevelId) -> &crate::command::waypoint_cmds::WaypointManager {
        &self.level(id).waypoints
    }

    /// Mutable form of [`Server::waypoints`].
    pub fn waypoints_mut(&mut self, id: LevelId) -> &mut crate::command::waypoint_cmds::WaypointManager {
        &mut self.level_mut(id).waypoints
    }

    pub fn level_mut(&mut self, id: LevelId) -> &mut Level {
        &mut self.0.worlds.levels[id.0 as usize]
    }

    /// Runs `f` with the player `actor` as its level's acting entity (`Level::acting`), so every sound and level event
    /// `f` queues carries it. The previous acting entity is restored when `f` returns.
    pub fn with_acting<R>(&mut self, actor: i32, f: impl FnOnce(&mut Server) -> R) -> R {
        let Some(level) = self.0.players.players.get(&actor).map(|p| p.level) else {
            return f(self);
        };
        let prev = self.level_mut(level).acting.replace(actor);
        let out = f(self);
        self.level_mut(level).acting = prev;
        out
    }

    /// The knob set `id`'s world runs with — the profile's `worlds:` /
    /// `world-settings.<name>` entry resolved over [`Server::knobs`], or
    /// `knobs` itself when the world has none.
    #[inline]
    pub fn level_knobs(&self, id: LevelId) -> &beichen_paper::Knobs {
        knobs_of_level(&self.0.core.level_knobs, &self.0.core.knobs, id)
    }

    /// The knob set of the level `eid` lives in (players first, then the
    /// tracked-entity map; unknown eids fall back to the overworld, like
    /// [`Server::entity_level`]).
    #[inline]
    pub fn entity_knobs(&self, eid: i32) -> &beichen_paper::Knobs {
        let id = self
            .players.players
            .get(&eid)
            .map(|p| p.level)
            .unwrap_or_else(|| self.entity_level(eid));
        self.level_knobs(id)
    }
    /// `MinecraftServer.overworld()` — `levels[0]`, always present.
    pub fn overworld(&self) -> &Level {
        &self.0.worlds.levels[0]
    }

    /// Load one extra level at runtime under a free dimension key —
    /// Paper's `WorldCreator.createWorld` (a `ServerLevel` keyed by an
    /// arbitrary `ResourceKey<Level>`, backed by
    /// `<world>/dimensions/<namespace>/<path>`).
    ///
    /// `generate` selects the terrain source: `None` yields the empty-chunk
    /// path (`World::on_io_resp` falls through to `Chunk::new` when no
    /// generator pool is installed), which is the void-lobby behaviour the
    /// UHC plugin's `VoidChunkGenerator` provides.
    ///
    /// The new level takes `DimensionSpec::for_dimension(key)`: the key itself when
    /// it names a dimension type, else the overworld spec. The client needs no
    /// registry packet: the type ids are already in the synced `dimension_type`
    /// registry, and the key only has to appear in `ClientboundLoginPacket.levels`,
    /// which is rebuilt from `self.levels` on every join.
    ///
    /// Returns `None` when the key is not a valid `Identifier`, when that
    /// dimension is already loaded, or when the id space is exhausted.
    pub fn add_level(
        &mut self,
        key: &str,
        generate: Option<beichen_world::chunkgen::GenerateSpec>,
    ) -> Option<LevelId> {
        let dim: mc_protocol::Identifier = key.parse().ok()?;
        let spec = beichen_world::dimension::DimensionSpec::for_dimension(&dim.to_string());
        self.add_level_spec(dim, spec, generate)
    }

    /// `add_level` with a named vanilla dimension type (`minecraft:the_end`, …) in
    /// place of the key's own type. The level's sky, height, ambient light, sea level and
    /// the `dimension_type` id in `login`/`respawn` all come from that type. `None` for an unknown
    /// type, plus every refusal `add_level` makes.
    pub fn add_level_typed(
        &mut self,
        key: &str,
        dimension_type: &str,
        generate: Option<beichen_world::chunkgen::GenerateSpec>,
    ) -> Option<LevelId> {
        let dim: mc_protocol::Identifier = key.parse().ok()?;
        let spec = beichen_world::dimension::DimensionSpec::for_dimension_type(dimension_type)?;
        self.add_level_spec(dim, spec, generate)
    }

    fn add_level_spec(
        &mut self,
        dim: mc_protocol::Identifier,
        spec: beichen_world::dimension::DimensionSpec,
        generate: Option<beichen_world::chunkgen::GenerateSpec>,
    ) -> Option<LevelId> {
        use beichen_world::state::World;
        // The validated charset keeps `..` out of the folder path (the same
        // guard the boot loop applies to `[world] dimensions`).
        if self.level_by_dimension(&dim.to_string()).is_some() {
            return None;
        }
        if self.0.worlds.levels.len() >= u8::MAX as usize {
            return None;
        }
        // `<world>/dimensions/<namespace>/<path>`, the folder the boot loop opens a configured
        // dimension at (`server.rs` createLevels). `config.world_dir` is the world root.
        let dir = self
            .core.config
            .world_dir
            .join("dimensions")
            .join(&dim.namespace)
            .join(&dim.path);
        // The dimension *type* also fixes `hasSkyLight` for the light engine
        // (`ChunkMap`) — the same reason `can_have_weather` below
        // reads `spec`, not the folder key.
        let mut world = World::open_at(dir, false, generate, 1, spec.height_range(), spec.has_skylight).ok()?;
        // `Level.canHaveWeather` follows the dimension *type* (`Level`), which a typed
        // runtime level may not share with its key (the UHC lobby: its own key, the End's type).
        world.can_have_weather = spec.has_skylight && !spec.has_ceiling && dim.path != "the_end";
        world.ambient_light = spec.ambient_light;
        // Sub-levels share the overworld seed/hardcore: the 26.1 layout has no
        // `level.dat` under `dimensions/` (the boot loop does the same).
        {
            let ld = &self.0.worlds.levels[0].world.level_dat;
            world.level_dat.seed = ld.seed;
            world.level_dat.seed_hash = ld.seed_hash;
            world.level_dat.hardcore = ld.hardcore;
        }
        let data = self.0.worlds.levels[0].worldgen_data.clone();
        let id = LevelId(self.0.worlds.levels.len() as u8);
        let mut level = Level::new(id, dim, spec, world, Some(data));
        level.entities.capture_removals(self.listens(crate::gameplay::EventKind::EntityRemove));
        level.load_chunk_tickets();
        let world_name = crate::gameplay::world_names::world_name_of(&level.dimension).to_string();
        self.0.worlds.levels.push(level);
        // Runtime-created worlds read their `worlds:` entry under the same
        // Bukkit name (`namespace_path` for a custom dimension).
        self.0.core.level_knobs.push(
            self.0.core.profile
                .world_knobs
                .get(world_name.as_str())
                .cloned(),
        );
        // `WorldLoadEvent` — the level is reachable now (world listing APIs
        // already lists it), so a scenario that owns level state can re-apply
        // it (`CustomWeatherScen`).
        self.world_load_event(&world_name);
        Some(id)
    }

    /// Drop a runtime level — Paper's `Bukkit.unloadWorld(world, save)`.
    ///
    /// The slot is **tombstoned**, not shifted: a stale `LevelId` in a saved
    /// player record or a tracked entity must not silently resolve to a
    /// different dimension. `level()` therefore keeps answering for the id
    /// (with an empty level), and [`Self::level_by_dimension`] stops finding
    /// it. Queued cross-level moves out of the level are applied first
    /// (only those — unrelated queued ops stay queued, in order); refuses
    /// while a player is still in the level afterwards, leaving the level
    /// fully intact.
    pub fn remove_level(&mut self, id: LevelId) -> bool {
        if id == LevelId::OVERWORLD || self.0.worlds.levels.get(id.0 as usize).is_none() {
            return false;
        }
        // Apply only the cross-level player moves already queued to leave
        // this level (a lobby swap teleports its players out and unloads in
        // the same guest call, before the `CROSS_LEVEL` phase would drain
        // the queue). Every other queued op stays put, in order. If anyone
        // is still inside afterwards the removal refuses below with the
        // level untouched — nothing is deleted on a failed unload.
        self.evacuate_queued_players(id);
        if self.0.players.players.values().any(|p| p.level == id) {
            return false;
        }
        // Flush what the level owns before dropping it, and wait until it is
        // on disk: callers copy or replace the folder next (`/uhc lobbysave`,
        // `lobbyreset`, `lobbyrestore`). Entity chunks are queued on the
        // world's IO thread, so they go before `save_dirty`, which waits for
        // that queue.
        {
            let level = &mut self.0.worlds.levels[id.0 as usize];
            level.save_all_entity_chunks();
            level.world.save_dirty(&level.world_ticks);
            level.poi.flush_all();
        }
        crate::gameplay::raids::save(self, id);
        crate::world::border::save(self, id);
        self.0.worlds.levels[id.0 as usize].save_chunk_tickets();
        crate::gameplay::end_fight::save(self, id);
        // Raids, the border and the rest go through the background writer
        // (`fswriter::write_atomic`: `<file>.tmp`, then a rename). A copy that
        // lists the folder before the rename fails on the vanished `.tmp`.
        beichen_world::fswriter::drain();
        // Tombstone: replace the level with an empty one under an
        // impossible-for-lookup key so the index stays valid.
        let dim = mc_protocol::Identifier::new("beichenmc", format!("unloaded_{}", id.0));
        let spec = beichen_world::dimension::DimensionSpec::for_dimension("minecraft:overworld");
        // Reuse the same folder path without opening files or spawning I/O threads.
        let dir = self.0.worlds.levels[id.0 as usize].world.dir.clone();
        let world = beichen_world::state::World::tombstone(dir, spec.height_range(), spec.has_skylight);
        let data = self.0.worlds.levels[0].worldgen_data.clone();
        // Removing a level must traverse the same store choke point as chunk unload.
        let ids = self.0.worlds.levels[id.0 as usize].entities.eids();
        for eid in ids {
            crate::gameplay::entities::remove_entity_with_cause(
                self, eid, crate::entity::store::RemovalCause::Unload,
            );
        }
        crate::gameplay::entities::drain_removal_events(self);
        // A guest may unload a level from its host call. Preserve queued notifications
        // on the empty tombstone until the outer dispatch can return safely.
        let entities = std::mem::take(&mut self.0.worlds.levels[id.0 as usize].entities);
        self.0.worlds.levels[id.0 as usize] = Level::new(id, dim, spec, world, Some(data));
        self.0.worlds.levels[id.0 as usize].entities = entities;
        // Only a successful unload invalidates pending transfers to this
        // slot. The next cross-level drain must not send anyone into a
        // tombstone, even when the same dimension key was re-created.
        self.0.effects.cross_level.retain(|op| match op {
            CrossLevelOp::MovePlayer { to, .. } => *to != id,
            CrossLevelOp::MoveEntity { from, to, .. } => *from != id && *to != id,
            CrossLevelOp::Sound { level, .. } => *level != id,
        });
        // Drop the tracker's knowledge of entities that lived there.
        let stale: Vec<i32> = self
            .players.tracker
            .tracked
            .iter()
            .filter(|(_, t)| t.level == id)
            .map(|(eid, _)| *eid)
            .collect();
        for eid in stale {
            self.0.players.tracker.tracked.remove(&eid);
        }
        crate::trim_allocator();
        true
    }
    /// Applies, in queue order, the queued `MovePlayer` ops that move a
    /// living player out of `id` — the evacuation half of [`Self::remove_level`].
    /// Unrelated ops (moves into `id`, same-level moves, entity moves,
    /// sounds) are put back in their original relative order, and ops
    /// queued while evacuating append behind them. The game-mode slot is
    /// held while the moves apply, so `change_level`'s dimension-change
    /// hook cannot reenter a guest (or compiled mode) that is
    /// mid-call in `remove_level`; the caller that queued the moves
    /// already knows where its players went.
    fn evacuate_queued_players(&mut self, id: LevelId) {
        let queued = std::mem::take(&mut self.0.effects.cross_level);
        if queued.is_empty() {
            return;
        }
        let mut evac: Vec<CrossLevelOp> = Vec::new();
        let mut keep: Vec<CrossLevelOp> = Vec::with_capacity(queued.len());
        for op in queued {
            let evacuate = matches!(&op, CrossLevelOp::MovePlayer { eid, to, .. }
                if *to != id
                    && self
                        .0
                        .players
                        .players
                        .get(eid)
                        .is_some_and(|p| !p.dead && p.level == id));
            if evacuate {
                evac.push(op);
            } else {
                keep.push(op);
            }
        }
        self.0.effects.cross_level = keep;
        if evac.is_empty() {
            return;
        }
        let slot = self.take_game_slot();
        for op in evac {
            let CrossLevelOp::MovePlayer { eid, to, pos, yaw, pitch } = op else {
                continue;
            };
            if self.0.players.players.get(&eid).is_none_or(|p| p.dead) {
                continue;
            }
            let cur = self.entity_level(eid);
            if to == cur {
                self.teleport_player(eid, to, pos, yaw, pitch);
            } else {
                self.change_level(eid, to, pos, yaw, pitch);
            }
        }
        let _ = self.swap_game_slot(slot);
    }

    /// The loaded level whose dimension id is `dimension`
    /// (`minecraft:the_nether`, …), if that dimension is loaded
    /// (`MinecraftServer.getLevel`).
    pub fn level_by_dimension(&self, dimension: &str) -> Option<LevelId> {
        self.0.worlds.levels
            .iter()
            .find(|l| l.dimension.to_string() == dimension)
            .map(|l| l.id)
    }
    /// `levels[0]` mutable — overworld-only code paths.
    pub fn overworld_mut(&mut self) -> &mut Level {
        &mut self.0.worlds.levels[0]
    }

    /// The level a tracked entity lives in, `None` for an eid the tracker does not hold. Sound call sites use
    /// this to skip a sound they cannot place, rather than send it to the overworld.
    pub fn tracked_entity_level(&self, eid: i32) -> Option<LevelId> {
        self.0.players.tracker.tracked.get(&eid).map(|t| t.level)
    }

    /// The level a tracked entity lives in (player or non-player), read
    /// off the `TrackedEntity` record; `OVERWORLD` for unknown eids.
    pub fn entity_level(&self, eid: i32) -> LevelId {
        self.tracked_entity_level(eid).unwrap_or(LevelId::OVERWORLD)
    }

    /// Is the installed game mode listening to `k`? (`listen_mask`
    /// snapshot of `GameMode::listens()` — hook call sites use this to skip
    /// building hook arguments entirely.)
    #[inline]
    pub fn listens(&self, k: crate::gameplay::EventKind) -> bool {
        self.0.services.listen_mask.has(k)
    }

    /// The level a connected player is in (`Player.level`); `OVERWORLD`
    /// when the eid isn't a player — the convenience used by gameplay
    /// handlers that act on the acting player's level.
    pub fn player_level(&self, eid: i32) -> LevelId {
        self.0.players.players
            .get(&eid)
            .map(|p| p.level)
            .unwrap_or(LevelId::OVERWORLD)
    }

    /// Non-player entity store of `level`.
    pub fn entities_of(&self, level: LevelId) -> &EntityStore {
        &self.level(level).entities
    }
    /// Mutable non-player entity store of `level`.
    pub fn entities_of_mut(&mut self, level: LevelId) -> &mut EntityStore {
        &mut self.level_mut(level).entities
    }
    /// A non-player entity, resolved through its own level's store.
    pub fn entity_of(&self, eid: i32) -> Option<&crate::entity::store::NonPlayerEntity> {
        self.level(self.entity_level(eid)).entities.get(eid)
    }
    /// Mutable form of [`Server::entity_of`].
    pub fn entity_of_mut(&mut self, eid: i32) -> Option<&mut crate::entity::store::NonPlayerEntity> {
        let lvl = self.entity_level(eid);
        self.level_mut(lvl).entities.get_mut(eid)
    }

    /// `Entity.getRandom()` (`Entity`) — the entity's own
    /// `Entity.random` stream, for players and store entities alike. Every
    /// draw vanilla takes from `this.random`/`getRandom()` of an entity runs
    /// through here (or through `&mut e.random` in split-borrowed code);
    /// draws vanilla takes from `level.getRandom()` stay on the level stream
    /// (`LevelAccess::game_rng` / `WorldTicks`).
    pub fn entity_random(&mut self, eid: i32) -> Option<&mut mc_random::GameRng> {
        let lvl = self.entity_level(eid);
        if self.0.players.players.contains_key(&eid) {
            self.0.players.players.get_mut(&eid).map(|p| &mut p.random)
        } else {
            self.level_mut(lvl).entities.get_mut(eid).map(|e| &mut e.random)
        }
    }
    /// `(&World, &mut NonPlayerEntity)` of one entity's own level — the
    /// split borrow physics stepping needs (`PhysicsWorld` reads the level
    /// while the entity is mutated in the same pass).
    pub fn entity_and_world_mut(
        &mut self,
        eid: i32,
    ) -> Option<(&beichen_world::state::World, &mut crate::entity::store::NonPlayerEntity)> {
        let lvl = self.entity_level(eid);
        let l = &mut self.0.worlds.levels[lvl.0 as usize];
        let world: &beichen_world::state::World = &l.world;
        let ent = l.entities.get_mut(eid)?;
        Some((world, ent))
    }

    /// Build a [`LevelCtx`] over level `id` — split borrows out of
    /// `self`, so callers keep `&mut self` scoped to the ctx lifetime.
    /// `probes` snapshots players in that level (`DistanceManager`
    /// reachability tests + sim-range chunk expansion).
    pub fn level_ctx(&mut self, id: LevelId) -> LevelCtx<'_> {
        beichen_gameplay_world::level_ctx::level_ctx(&mut self.0, id)
    }

    /// Takes the stream a loot table draws from out of the server (`LootContext.Builder.create`, `LootContext`):
    /// the table's named `random_sequence` (`RandomSequences.get`) when `sequence` names one, else the level random of
    /// `level`. The draw's context must not hold the server; pair with [`Server::put_loot_stream`] after the draw.
    pub fn take_loot_stream<'k>(&mut self, level: LevelId, sequence: Option<&'k str>) -> beichen_world::access::LootStream<'k> {
        let world_seed = self.0.core.profile.world.seed;
        let level_slot = &mut self.0.worlds.levels[level.0 as usize].world_ticks.random;
        beichen_world::random_sequences::take_loot_stream(&mut self.0.core.random_sequences, world_seed, sequence, || {
            std::mem::replace(level_slot, mc_random::LegacyRandomSource::new(0))
        })
    }

    /// Writes back the stream [`Server::take_loot_stream`] handed out, advanced by the draw.
    pub fn put_loot_stream(&mut self, level: LevelId, stream: beichen_world::access::LootStream<'_>) {
        let level_slot = &mut self.0.worlds.levels[level.0 as usize].world_ticks.random;
        beichen_world::random_sequences::put_loot_stream(&mut self.0.core.random_sequences, stream, |rng| *level_slot = rng);
    }

    /// `Level.getRandom()` for one roll (`ServerExplosion` draws the ray power, the shuffle and the fire roll from it,
    /// `ServerExplosion`). Take it, draw, then put it back before the next write.
    pub fn take_level_random(&mut self, level: LevelId) -> mc_random::LegacyRandomSource {
        std::mem::replace(&mut self.level_mut(level).world_ticks.random, mc_random::LegacyRandomSource::new(0))
    }

    /// Writes back the level random [`Server::take_level_random`] handed out.
    pub fn put_level_random(&mut self, level: LevelId, rng: mc_random::LegacyRandomSource) {
        self.level_mut(level).world_ticks.random = rng;
    }

    /// `fn(&mut Server)` wrappers for the per-level sim entry points —
    /// the `systems` vector stores plain fn pointers. One `LevelCtx` per
    /// level per tick (Phase 10 iterates; today only the overworld).
    pub(crate) fn tick_level_scheduled_sys(server: &mut Server) {
        for i in 0..server.0.worlds.levels.len() {
            let id = server.0.worlds.levels[i].id;
            // `CommandBlock.tick` (`CommandBlock`) needs the command
            // dispatcher, which `LevelCtx` cannot reach: collect the command
            // blocks whose scheduled tick is due, then run them on `Server`.
            let due = {
                let mut ctx = server.level_ctx(id);
                beichen_world::ticks::tick_level_scheduled(&mut ctx)
            };
            for pos in due {
                match server.level(id).world.block_state(pos).block().name() {
                    "minecraft:lectern" => {
                        // `LecternBlock.tick` (`LecternBlock`): clears the `POWERED` pulse.
                        crate::gameplay::lectern::scheduled_tick(server, id, pos);
                    }
                    "minecraft:dispenser" | "minecraft:dropper" => {
                        crate::gameplay::dispenser::dispense_from(server, id, pos);
                    }
                    "minecraft:crafter" => {
                        crate::gameplay::crafter::dispense_from(server, id, pos);
                    }
                    "minecraft:bell" => {
                        // `BellBlockEntity`'s scheduled ticks: a redstone
                        // ring's one-tick-out heard-bell write cascades the
                        // resonation end; a manual ring arms it directly.
                        crate::gameplay::mobs::villagers::bell_scheduled_tick(&mut server.0, id, pos);
                    }
                    _ => crate::gameplay::command_block::scheduled_tick(server, id, pos),
                }
            }
        }
    }
    /// `WorldLoadEvent` (`Server.addLevel` → `ServerLevel` ready): fire the
    /// mode hook for the level that just appeared. Masked on
    /// [`crate::gameplay::EventKind::WorldLoad`] at the call site.
    fn world_load_event(&mut self, world: &str) {
        if !self.listens(crate::gameplay::EventKind::WorldLoad) {
            return;
        }
        let mut g = self.0.services.game.take();
        if let Some(mode) = g.as_mut() {
            mode.on_world_load(self, world);
        }
        self.0.services.game = g;
    }

    pub(crate) fn tick_level_random_sys(server: &mut Server) {
        let tier2_pool = server.0.services.tier2.pool_arc();
        let tier2_scratch = server.0.services.tier2.scratch_arc();
        for i in 0..server.0.worlds.levels.len() {
            let id = server.0.worlds.levels[i].id;
            let mut ctx = server.level_ctx(id);
            if let Some(pool) = tier2_pool.as_deref() {
                beichen_world::ticks::tick_level_random_parallel_with_scratch(
                    &mut ctx,
                    pool,
                    tier2_scratch.slot_count(),
                    || tier2_scratch.checkout(),
                );
            } else {
                beichen_world::ticks::tick_level_random(&mut ctx);
            }
        }
    }

    /// `ServerLevel.handlingTick = true` (`ServerLevel`).
    pub(crate) fn handling_tick_begin_sys(server: &mut Server) {
        for i in 0..server.0.worlds.levels.len() {
            let id = server.0.worlds.levels[i].id;
            let mut ctx = server.level_ctx(id);
            beichen_world::block_event::set_handling_tick(&mut ctx, true);
        }
    }
    /// `ServerLevel.runBlockEvents` (`ServerLevel`), `BLOCK_EVENTS` phase.
    pub(crate) fn tick_level_block_events_sys(server: &mut Server) {
        for i in 0..server.0.worlds.levels.len() {
            let id = server.0.worlds.levels[i].id;
            let mut ctx = server.level_ctx(id);
            beichen_world::block_event::run_block_events(&mut ctx);
        }
    }
    /// `ServerLevel.handlingTick = false` (`ServerLevel`).
    pub(crate) fn handling_tick_end_sys(server: &mut Server) {
        for i in 0..server.0.worlds.levels.len() {
            let id = server.0.worlds.levels[i].id;
            let mut ctx = server.level_ctx(id);
            beichen_world::block_event::set_handling_tick(&mut ctx, false);
        }
    }
    /// `Level.tickBlockEntities` for moving pistons, `BLOCK_ENTITIES` phase.
    pub(crate) fn tick_level_moving_pistons_sys(server: &mut Server) {
        for i in 0..server.0.worlds.levels.len() {
            let id = server.0.worlds.levels[i].id;
            {
                let mut ctx = server.level_ctx(id);
                beichen_world::piston_moving::tick_level(&mut ctx);
            }
            // Moving pistons can push players (`piston_entities`), so the mob query index's player half is stale from
            // here; entity ticking bumps it at its own start too, but this keeps the index correct whatever the phase order.
            server.mob_ai_players_changed();
            // `BlockAttachedEntity.move` kills a hanging entity the sweep reached; the break
            // runs here, where the `Server` helpers (sounds, events, drops) are reachable.
            server.flush_pending_hanging_moves();
        }
    }

    /// `LEVEL_EVENT_FLUSH` — drain queued sounds, `Level.blockEvent`s, global and plain/sourced
    /// `level_events` from `EffectQueue` into packets (`ClientboundLevelEventPacket` within 64 blocks).
    pub(crate) fn flush_level_events(&mut self) {
        self.flush_queued_level_events(true);
    }

    /// The part of `LEVEL_EVENT_FLUSH` that runs before `BLOCK_UPDATES`: the sounds and level events queued so far
    /// this tick. Vanilla sends a `levelEvent` at call time (`ServerLevel`), so a break's 2001 and its
    /// sound reach the client before the block update and the block-change ack its action queued. Block events stay
    /// for `LEVEL_EVENT_FLUSH`: vanilla sends one only after the block change it runs (`runBlockEvents`,
    /// `ServerLevel`).
    pub(crate) fn flush_level_events_before_block_updates(&mut self) {
        self.flush_queued_level_events(false);
    }

    fn flush_queued_level_events(&mut self, with_block_events: bool) {
        // 1. Queued sounds (`Level.playSound`).
        self.flush_sounds();

        // 2. Queued creaking protector teardowns (`Creaking.tearDown`).
        if !self.0.effects.post_hooks.is_empty() {
            let mut teardowns = Vec::new();
            self.0.effects.post_hooks.retain(|hook| match *hook {
                crate::effects::PostEntityHook::CreakingTeardown {
                    level,
                    center,
                    feet,
                    spread,
                    actor,
                    pitch,
                } => {
                    teardowns.push((level, center, feet, spread, actor, pitch));
                    false
                }
                _ => true,
            });
            for (id, center, feet, spread, actor, pitch) in teardowns {
                crate::gameplay::creaking_heart::send_teardown_effects(
                    self, id, center, feet, spread, actor, pitch,
                );
            }
        }

        // 3. Queued `Level.blockEvent` (`ClientboundBlockEventPacket`), only on full flush.
        if with_block_events && !self.0.effects.block_events.is_empty() {
            let block_events = std::mem::take(&mut self.0.effects.block_events);
            for ev in block_events {
                crate::gameplay::containers::broadcast_block_event(
                    self, ev.level, ev.pos, ev.b0, ev.b1, ev.block,
                );
            }
        }

        if self.0.effects.level_events.is_empty() {
            return;
        }
        let queued = std::mem::take(&mut self.0.effects.level_events);

        // 4. Server-wide `globalLevelEvent`s first (matching prior flush order).
        for ev in &queued {
            if let crate::effects::LevelEventKind::Global { event, pos, data } = ev.kind {
                let id = ev.level;
                let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
                for p in self.0.players.players.values() {
                    let send_pos = if p.level == id {
                        let dx = center.x - p.pos.x;
                        let dy = center.y - p.pos.y;
                        let dz = center.z - p.pos.z;
                        let dist_sqr = dx * dx + dy * dy + dz * dz;
                        if dist_sqr < 32.0 * 32.0 {
                            pos
                        } else {
                            let dist = dist_sqr.sqrt();
                            crate::gameplay::entities::block_pos_of(Vec3::new(
                                p.pos.x + dx / dist * 32.0,
                                p.pos.y + dy / dist * 32.0,
                                p.pos.z + dz / dist * 32.0,
                            ))
                        }
                    } else {
                        crate::gameplay::entities::block_pos_of(p.pos)
                    };
                    p.conn.send(
                        wp::LevelEvent::ID,
                        &wp::LevelEvent { event_type: event, pos: send_pos, data, global_event: true },
                    );
                }
            }
        }

        // 5. Plain and sourced `levelEvent`s in exact call order.
        for ev in queued {
            let (event, pos, data, source, except) = match ev.kind {
                crate::effects::LevelEventKind::Global { .. } => continue,
                crate::effects::LevelEventKind::Plain { event, pos, data } => {
                    (event, pos, data, None, false)
                }
                crate::effects::LevelEventKind::Sourced { event, pos, data, actor, except } => {
                    (event, pos, data, Some(actor), except)
                }
            };
            let id = ev.level;
            let mut body = Vec::with_capacity(16);
            wp::LevelEvent { event_type: event, pos, data, global_event: false }.encode(&mut body);
            let bytes = Bytes::from(body);
            let (cx, cy, cz) = (pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
            for (pid, p) in self.0.players.players.iter() {
                if p.level != id
                    || (except && source == Some(*pid))
                    || source.is_some_and(|s| p.hides_entity(s))
                {
                    continue;
                }
                let (dx, dy, dz) = (p.pos.x - cx, p.pos.y - cy, p.pos.z - cz);
                if dx * dx + dy * dy + dz * dz <= 64.0 * 64.0 {
                    p.conn.send_shared(wp::LevelEvent::ID, bytes.clone());
                }
            }
        }
    }

    /// `Entity.teleport(TeleportTransition)` for a non-player store entity
    /// (`Entity`): the same-level arm is
    /// `teleportSameDimension` (position write only), the cross-level arm is
    /// `teleportCrossDimension` (remove + re-create under a fresh eid, with
    /// `restoreFrom`'s portal pair carried over). Returns the eid the entity
    /// now lives under, or `None` when it was not there.
    ///
    /// Deliberately NOT the whole `teleportCrossDimension`: the caller owns
    /// the passenger ejection/re-seat and the `postTeleportTransition`, since
    /// only it knows the rider list.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn move_entity_across(
        &mut self,
        eid: i32,
        from: LevelId,
        to: LevelId,
        pos: Vec3,
        vel: Vec3,
        rot: Option<(f32, f32)>,
        stop_riding: bool,
        ticket: Option<mc_data::math::BlockPos>,
        place_ticket: bool,
    ) -> Option<i32> {
        if from == to {
            // `teleportSameDimension` (`Entity`): no re-create,
            // just `teleportSetPosition` and then the post-transition hook.
            let e = self.entity_of_mut(eid)?;
            e.pos = e.feet_to_center(pos);
            e.vel = vel;
            if let Some((yaw, pitch)) = rot {
                e.y_rot = yaw;
                e.x_rot = pitch;
            }
            // `Entity.setPos`/`setOldPosAndRot` reset the interpolated speed.
            e.fall_distance = 0.0;
            e.last_known_position = None;
            if let Some(tr) = self.0.players.tracker.tracked.get_mut(&eid) {
                tr.codec.set_base(pos);
                tr.teleport_delay = 401;
            }
            if place_ticket {
                let at = ticket.unwrap_or_else(|| crate::gameplay::entities::block_pos_of(pos));
                let cp = mc_data::math::ChunkPos::new(at.x >> 4, at.z >> 4);
                self.level_mut(to).world.place_portal_ticket(cp);
                self.level_mut(to).reset_empty_time();
            }
            return Some(eid);
        }
        self.level_mut(from).entities.set_removal_cause(
            eid, crate::entity::store::RemovalCause::DimensionChange,
        );
        let mut ent = self.level_mut(from).entities.remove(eid)?;
        crate::gameplay::leash::restore_transferred_leash(self, &mut ent);
        if stop_riding {
            // `this.stopRiding()` (`Entity`) — the caller has
            // already detached the links; the re-created entity starts free.
            ent.vehicle = None;
        }
        let new_eid = self.alloc_eid();
        let old_tr = self.0.players.tracker.tracked.remove(&eid);
        self.0.players.tracker.dirty.remove(&eid);
        // `newLevel.addDuringTeleport(newEntity)` → `PersistentEntitySectionManager.addEntity`
        // refuses a UUID the destination already knows (`addEntityUuid`), entities and
        // online players alike. The result is ignored by `teleportCrossDimension`, so the old
        // entity is gone (`removeAfterChangingDimensions`) and the new one never enters the
        // world: the move discards it. A rider hitting this is kept as raw NBT by the caller.
        if self.uuid_known_in_level(to, ent.uuid) {
            tracing::warn!(
                "dropping {} (UUID {}) moving to another level: the destination already holds that UUID (PersistentEntitySectionManager.addEntityUuid)",
                ent.kind.type_name(),
                ent.uuid
            );
            self.unpair_old_viewers(eid, old_tr);
            // `newLevel.resetEmptyTime()` and `postTeleportTransition().onTransition(newEntity)`
            // (`Entity`) run whether or not the add was refused: the portal ticket
            // still goes down.
            self.level_mut(to).reset_empty_time();
            if place_ticket {
                let at = ticket.unwrap_or_else(|| crate::gameplay::entities::block_pos_of(pos));
                let cp = mc_data::math::ChunkPos::new(at.x >> 4, at.z >> 4);
                self.level_mut(to).world.place_portal_ticket(cp);
            }
            return None;
        }
        // `Entity.restoreFrom` (`Entity`) keeps the UUID and
        // every saved field; the two it copies by hand are the portal pair —
        // which live on the entry already, so the move carries them free.
        ent.eid = new_eid;
        // `newEntity.teleportSetPosition(...)` writes the ENTITY position
        // (`setPosRaw`, `Entity`); the store keeps the physics
        // CENTER, so convert back.
        ent.pos = ent.feet_to_center(pos);
        ent.vel = vel;
        ent.level = to;
        if let Some((yaw, pitch)) = rot {
            ent.y_rot = yaw;
            ent.x_rot = pitch;
            if let crate::entity::store::EntData::Mob(mob) = &mut ent.data {
                mob.ai.state.y_head_rot = yaw;
            }
        }
        ent.fall_distance = 0.0;
        ent.last_known_position = None;
        // `newEntity.passengers` starts empty; the caller's re-seat loop
        // fills it (`Entity`). The retained raw NBT of a rider refused at
        // load is cleared with it: `cross_level_flush` re-creates those riders in the
        // destination (they are real passengers in vanilla, `Entity`).
        ent.passengers.clear();
        ent.passenger_save_order.clear();
        ent.vehicle = None;
        let type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", ent.kind.type_name()).unwrap_or(0);
        let type_name = ent.kind.type_name();
        let living = ent.data.is_living();
        // `ServerEntity` constructor (ServerEntity) reads the entity as it stands in its new level: the
        // position base, the rotations, `wasOnGround` and `lastSentMovement` (the delta). Head rotation is 0 for
        // non-mobs, as in `gameplay::entities::retrack_type`.
        let baseline = (
            ent.feet_pos(),
            ent.y_rot,
            ent.x_rot,
            crate::entity::head_yaw_of(&ent.data),
            ent.on_ground,
            ent.vel,
        );
        self.level_mut(to).entities.insert(ent);
        // `Entity.changeDimension` → `newLevel.resetEmptyTime()` (`Entity`).
        self.level_mut(to).reset_empty_time();
        let mut te = crate::entity::TrackedEntity::new(new_eid, type_id, type_name, pos, to);
        te.range = crate::gameplay::entities::tracking_range_for_knobs(self.level_knobs(to), type_name);
        if living {
            te.enable_stepped();
        }
        te.init_from_entity(
            baseline.0,
            baseline.1,
            baseline.2,
            baseline.3,
            baseline.4,
            baseline.5,
            crate::entity::track_deltas_for(type_name),
        );
        self.0.players.tracker.tracked.insert(new_eid, te);
        self.0.players.tracker.mark_dirty(new_eid);
        self.0.players.tracker.mark_riders_dirty(new_eid);
        self.unpair_old_viewers(eid, old_tr);
        // `transition.postTeleportTransition().onTransition(newEntity)`
        // (`Entity`) — for a portal that is
        // `Entity.placePortalTicket(BlockPos.containing(newEntity.position()))`
        // (`TeleportTransition`).
        if place_ticket {
            let at = ticket.unwrap_or_else(|| crate::gameplay::entities::block_pos_of(pos));
            let cp = mc_data::math::ChunkPos::new(at.x >> 4, at.z >> 4);
            self.level_mut(to).world.place_portal_ticket(cp);
        }
        Some(new_eid)
    }

    /// The level's `PersistentEntitySectionManager.knownUuids`: a non-player entity in the level's store
    /// or a player online in that level (`ServerLevel.addPlayer` registers players there too).
    pub(crate) fn uuid_known_in_level(&self, level: LevelId, uuid: uuid::Uuid) -> bool {
        self.level(level).entities.uuid_loaded(uuid)
            || crate::gameplay::entities::online_player_uuid_in_level(&self.0.players.player_uuid_index, &self.0.players.players, level, uuid)
    }

    /// Unpair the old eid's viewers (`Entity.discard`-style remove) so nothing tracks a stale id.
    fn unpair_old_viewers(&self, eid: i32, old_tr: Option<crate::entity::TrackedEntity>) {
        if let Some(t) = old_tr {
            if !t.seen_by.is_empty() {
                let mut body = Vec::with_capacity(8);
                wp::RemoveEntities { entity_ids: vec![eid] }.encode(&mut body);
                let bytes = Bytes::from(body);
                for cid in t.seen_by {
                    if let Some(p) = self.0.players.players.get(&cid) {
                        p.conn.send_shared(wp::RemoveEntities::ID, bytes.clone());
                    }
                }
            }
        }
    }

    /// `CROSS_LEVEL` — drain `cross_level` ops after `GAME_HOOK`. `MovePlayer`
    /// between different levels runs `Server::change_level` (the Respawn
    /// sequence, `dimension/mod.rs`); same-level ops fall through to
    /// `teleport_player`. `MoveEntity` relocates a
    /// non-player entity between per-level stores under a fresh eid.
    pub(crate) fn cross_level_flush(&mut self) {
        if self.0.effects.cross_level.is_empty() {
            return;
        }
        let ops = std::mem::take(&mut self.0.effects.cross_level);
        for op in ops {
            match op {
                CrossLevelOp::Sound { level, name, pos, source, volume, pitch, actor } => {
                    // Queued behind the owner's move, so the audience is taken after the move.
                    crate::gameplay::entities::broadcast_actor_sound(self, level, name, pos, source, volume, pitch, Some(actor));
                }
                CrossLevelOp::MovePlayer { eid, to, pos, yaw, pitch } => {
                    if self.0.players.players.get(&eid).is_none_or(|p| p.dead) {
                        continue;
                    }
                    let cur = self.entity_level(eid);
                    if to == cur {
                        self.teleport_player(eid, to, pos, yaw, pitch);
                    } else {
                        // `ServerPlayer.teleport` cross-level sequence.
                        self.change_level(eid, to, pos, yaw, pitch);
                    }
                }
                CrossLevelOp::MoveEntity {
                    eid,
                    from,
                    to,
                    pos,
                    vel,
                    rot,
                    stop_riding,
                    riders,
                    ticket,
                    place_ticket,
                } => {
                    // `AbstractVillager.teleport` → `stopTrading` (`AbstractVillager`): a trader that
                    // changes dimension (portal or `/tp`) ends its trade before it moves.
                    crate::gameplay::merchant::stop_trading(self, eid);
                    // `Entity.teleportCrossDimension` (`Entity`)
                    // order: eject, send every passenger through its OWN
                    // transition, re-create the entity, re-seat the survivors
                    // on the new entity.
                    let mut moved_riders: Vec<i32> = Vec::new();
                    // The vehicle's rotation before the move: a re-created refused rider takes the same
                    // rotation delta as a live one (`Entity.calculatePassengerTransition`, `Entity`).
                    let (old_rot, old_feet) = self
                        .entity_of(eid)
                        .map(|e| ((e.y_rot, e.x_rot), e.feet_pos()))
                        .unwrap_or_default();
                    // Riders that cannot be re-created live in the destination, as NBT, in seat order.
                    let mut refused: Vec<mc_nbt::Compound> = Vec::new();
                    for rider in &riders {
                        let rider_from = if let Some(p) = self.0.players.players.get(&rider.eid) {
                            p.level
                        } else if let Some(e) = self.entity_of(rider.eid) {
                            e.level
                        } else {
                            continue;
                        };
                        if self.0.players.players.contains_key(&rider.eid) {
                            // `passenger.teleport(...)` for a `ServerPlayer` is
                            // the full respawn-packet sequence; run it inline so
                            // the re-seat below sees the player in `to`.
                            if rider_from == to {
                                self.teleport_player(rider.eid, to, rider.pos, rider.yaw, rider.pitch);
                            } else {
                                self.change_level(rider.eid, to, rider.pos, rider.yaw, rider.pitch);
                            }
                            moved_riders.push(rider.eid);
                        } else {
                            // `addDuringTeleport` refuses a UUID the destination already holds
                            // (`PersistentEntitySectionManager`), but the passenger stays
                            // attached to the new vehicle (`Entity`): keep it as NBT.
                            if rider_from != to {
                                let store = &self.level(rider_from).entities;
                                if let Some(tag) = store
                                    .get(rider.eid)
                                    .filter(|e| self.uuid_known_in_level(to, e.uuid))
                                    .map(|e| beichen_player::entity::nbt::entity_tree_to_nbt(e, &|id| store.get(id)))
                                {
                                    refused.push(tag);
                                }
                            }
                            if let Some(new_rider) = self.move_entity_across(
                                rider.eid,
                                rider_from,
                                to,
                                rider.pos,
                                self.entity_of(rider.eid).map(|e| e.vel).unwrap_or_default(),
                                Some((rider.yaw, rider.pitch)),
                                true,
                                None,
                                false,
                            ) {
                                moved_riders.push(new_rider);
                            }
                        }
                    }
                    // `oldPassengers = getPassengers()` also holds a rider whose UUID insert was
                    // refused at load (`EntityType.loadPassengersRecursive` attached it,
                    // `EntityType`): it is teleported with the rest (`Entity`).
                    // The port keeps it as raw NBT on the vehicle; take it before the move clears it.
                    if from != to
                        && let Some(e) = self.entity_of(eid)
                    {
                        refused.extend(e.passenger_save_order.iter().filter_map(|s| match s {
                            crate::entity::store::PassengerSave::Raw(raw) => Some(raw.clone()),
                            crate::entity::store::PassengerSave::Live(_) => None,
                        }));
                    }
                    if let Some(new_eid) = self.move_entity_across(
                        eid,
                        from,
                        to,
                        pos,
                        vel,
                        rot,
                        stop_riding,
                        ticket,
                        place_ticket,
                    ) {
                        // `for (Entity newPassenger : newPassengers)
                        //      newPassenger.startRiding(newEntity, true, false);`
                        // (`Entity`) — force-mount, no event.
                        for rider in moved_riders {
                            crate::gameplay::passengers::remount_forced(self, rider, new_eid);
                        }
                        // The refused riders are re-created in the destination and re-mounted
                        // (`Entity`); the destination's `knownUuids` does not hold
                        // the duplicate, so they go live unless its UUID is taken there too, which
                        // keeps the rider as raw NBT on the moved vehicle.
                        for raw in refused {
                            // The load path (no `finalizeSpawn`, no new UUID) with the passenger transition
                            // applied to the compound and cascaded down its own riders: destination position
                            // (the seat is fixed below) and the vehicle's rotation delta,
                            // `transition.yRot + (rider.yRot - vehicle.yRot)`.
                            let tag = transition_refused_rider(&raw, pos, rot, old_rot);
                            match crate::gameplay::mobs::spawn_entity_from_nbt(self, to, &tag) {
                                Some(rider) => {
                                    crate::gameplay::passengers::remount_forced(self, rider, new_eid);
                                    crate::gameplay::passengers::seat_entity_rider(self, rider, new_eid);
                                }
                                None => {
                                    if let Some(v) = self.entity_of_mut(new_eid) {
                                        v.passenger_save_order.push(crate::entity::store::PassengerSave::Raw(raw));
                                    }
                                }
                            }
                        }
                    } else {
                        // `teleportCrossDimension` ignores the result of `addDuringTeleport` and teleports every
                        // old passenger regardless (`Entity`): the riders that were NBT-only
                        // arrive in the destination on their own, at their old offset from the vehicle, and only
                        // a UUID taken there too loses one (that add is refused as well).
                        for raw in refused {
                            let raw_pos = beichen_player::entity::nbt::read_vec3(raw.get("Pos")).unwrap_or(old_feet);
                            let at = Vec3::new(
                                pos.x + (raw_pos.x - old_feet.x),
                                pos.y + (raw_pos.y - old_feet.y),
                                pos.z + (raw_pos.z - old_feet.z),
                            );
                            let tag = transition_refused_rider(&raw, at, rot, old_rot);
                            if crate::gameplay::mobs::spawn_entity_from_nbt(self, to, &tag).is_none() {
                                tracing::warn!(
                                    "dropping a passenger of a refused vehicle: its UUID is already held in the destination (PersistentEntitySectionManager.addEntityUuid)"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
