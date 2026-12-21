//! LevelCtx — LevelAccess implementation bridging eichen-world
//! simulation against eichen-state::level::Level and eichen-server::gameplay.

use mc_rules::experience::{block_xp_range, BlockXp};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_world::access::{LevelAccess, PlayerProbe};
use beichen_world::blocks::BlockBehaviors;
use beichen_world::spawn::EntitySpawnRequest;
use beichen_world::state::World;
use beichen_world::ticks::WorldTicks;
use beichen_world::update::EntityId;

use beichen_player::entity::EntityTracker;
use beichen_state::misc_state::SoundSource;
use beichen_state::level::{
    Level, LevelId, ignores_block_triggers, is_destroyable, knobs_of_level,
    spectators_load_chunks, ticket_player_chunks,
};
use beichen_state::ServerState;

/// `LevelAccess` over a single [`Level`] — everything the world sim in
/// `beichen-world` needs, scoped to one dimension. Built by
/// [`Server::level_ctx`]; all references are disjoint borrows out of
/// `Server` fields so the level can be `&mut` while the rest stays shared.
pub struct LevelCtx<'a> {
    pub level: &'a mut Level,
    /// During a player harvest, fold loot from this exact companion cell
    /// into the player's drop hook. Neighbor destruction itself stays vanilla.
    pub companion_loot: Option<&'a mut (BlockPos, Vec<ItemStack>)>,
    /// Optional explicit player probes for synthetic/world-only callers (such as
    /// `level_parallel` tests). When `None` (all live [`level_ctx`] calls),
    /// probe-reading `LevelAccess` methods query `self.players` live on demand
    /// so constructing a `LevelCtx` is O(1) and never snapshots stale state.
    pub probes: Option<&'a [PlayerProbe]>,
    /// Read-only per-tick simulation constants (`TickContext`).
    pub sim: beichen_state::player_view::TickContext<'a>,
    /// The server's player records — `WardenSpawnTracker.tryWarn`
    /// (`WardenSpawnTracker`) updates the per-player warning
    /// trackers in place (see `LevelAccess::warden_try_warn`).
    pub players: &'a mut rustc_hash::FxHashMap<i32, beichen_player::Player>,
    /// `next_eid` — `Entity.entityCounter` (server-wide in vanilla).
    pub next_eid: &'a mut i32,
    /// The global tracker table (`Server.tracker`) — entity spawns pair
    /// against it; entries carry their own `level`.
    pub tracker: &'a mut EntityTracker,
    /// The installed game mode — the `LootGenerateEvent` seam
    /// ([`LevelAccess::block_loot_hook`]) reaches it without a `&mut Server`.
    pub game: &'a mut beichen_state::hooks::GameSlot,
    /// The server's named random sequences (`ServerLevel.getRandomSequence`).
    pub random_sequences: &'a mut beichen_world::random_sequences::RandomSequences,
    /// `WorldSet.chest_open_counts`: container opener count per block pos.
    pub chest_open_counts: &'a mut std::collections::HashMap<(LevelId, BlockPos), i32>,
    /// `WorldSet.container_opener_states`: recorded lid audience & recount identities.
    pub container_opener_states:
        &'a mut std::collections::HashMap<(LevelId, BlockPos), beichen_state::misc_state::ContainerOpenerState>,
    /// `WorldSet.container_rechecks`: pending 5-tick opener recounts.
    pub container_rechecks: &'a mut Vec<((LevelId, BlockPos), i64)>,
    /// Server-wide append-only deferred mutation queue (`Server.effects`).
    pub effects: &'a mut beichen_state::domains::EffectQueue,
}


impl LevelAccess for LevelCtx<'_> {
    fn is_within_world_border(&self, pos: mc_data::math::BlockPos) -> bool {
        self.level.border.is_within(pos)
    }

    fn neighbor_queue(&mut self) -> &mut beichen_world::neighbor::NeighborQueue {
        &mut self.level.neighbor_queue
    }

    fn take_random_sequence(&mut self, key: &str) -> Option<mc_random::XoroshiroRandomSource> {
        Some(self.random_sequences.get(key, self.sim.world_seed).clone())
    }
    fn put_random_sequence(&mut self, key: &str, rng: mc_random::XoroshiroRandomSource) {
        self.random_sequences.put(key, rng);
    }

    fn world(&self) -> &World {
        &self.level.world
    }
    fn world_mut(&mut self) -> &mut World {
        &mut self.level.world
    }
    fn behaviors(&self) -> &BlockBehaviors {
        self.sim.behaviors
    }
    fn world_ticks(&self) -> &WorldTicks {
        &self.level.world_ticks
    }
    fn world_ticks_mut(&mut self) -> &mut WorldTicks {
        &mut self.level.world_ticks
    }

    /// The level's seeded game-rng stream (`Server.rng_seed` → this level's
    /// `WorldTicks` at boot).
    fn game_rng(&mut self) -> mc_random::GameRng {
        self.level.world_ticks.game_rng()
    }

    /// `SaplingBlock.advanceTree`'s `TreeGrower.growTree` arm — the live
    /// `FeatureLevel` bridge (`gameplay::live_features`), the host-side
    /// half of the tree growth.
    fn grow_tree(&mut self, pos: mc_data::math::BlockPos, state: mc_data::block::BlockState) -> bool {
        crate::live_features::grow_tree(self, pos, state)
    }

    fn push_entities_up_from_soil(&mut self, pos: BlockPos) {
        let (x0, x1) = (f64::from(pos.x), f64::from(pos.x) + 1.0);
        let (z0, z1) = (f64::from(pos.z), f64::from(pos.z) + 1.0);
        let (y0, y1) = (f64::from(pos.y) + 15.0 / 16.0, f64::from(pos.y) + 1.0);
        let meets = |b: &mc_data::math::Aabb| {
            b.min_x < x1 && b.max_x > x0 && b.min_y < y1 && b.max_y > y0 && b.min_z < z1 && b.max_z > z0
        };
        let lift = |feet: f64| if feet >= f64::from(pos.y) { f64::from(pos.y) + 1.0 - feet } else { 1.0 };
        let level_id = self.level.id;
        for p in self.players.values_mut() {
            if p.level == level_id {
                let b = crate::piston_entities::player_box(p.pos);
                if meets(&b) {
                    p.pos.y += lift(b.min_y);
                }
            }
        }
        for e in self.level.entities.iter_mut() {
            let b = crate::piston_entities::store_box(e);
            if meets(&b) {
                e.pos.y += lift(b.min_y);
            }
        }
    }

    fn get_block(&self, pos: BlockPos) -> BlockState {
        self.level.world.block_state(pos)
    }

    /// `World::block_state` delegates to the hot chunk's `get_block` for a
    /// resident chunk; the height ranges must match for that identity to
    /// hold out of build height (cold-only/absent chunks stay on
    /// `get_block`, which reads the cold store).
    fn hot_chunk(&self, cp: ChunkPos) -> Option<&mc_world::Chunk> {
        let lc = self.level.world.chunk(cp)?;
        (lc.chunk.range == self.level.world.range).then_some(&lc.chunk)
    }

    fn dimension_name(&self) -> &str {
        &self.level.dimension_name
    }

    fn dimension(&self) -> &mc_protocol::Identifier {
        &self.level.dimension
    }
    fn dimension_spec(&self) -> beichen_world::dimension::DimensionSpec {
        self.level.spec
    }
    fn fluid_rules_at(&self, pos: BlockPos) -> Option<beichen_world::fluid_regions::FluidRegionRules> {
        self.level.fluid_regions.rules_at(pos)
    }
    fn lava_flow_allowed(&self, from_pos: BlockPos, to_pos: BlockPos) -> bool {
        self.level.fluid_regions.lava_flow_allowed(from_pos, to_pos)
    }
    fn grass_spread_rate(&self) -> i32 {
        self.sim.knobs.paper_world.tick_rates.grass_spread
    }
    fn dry_farmland_rate(&self) -> i32 {
        self.sim.knobs.paper_world.tick_rates.dry_farmland
    }
    fn wet_farmland_rate(&self) -> i32 {
        self.sim.knobs.paper_world.tick_rates.wet_farmland
    }
    fn min_y(&self) -> i32 {
        self.level.spec.min_y
    }
    fn max_y(&self) -> i32 {
        self.level.spec.max_y
    }

    /// `LevelChunk` and
    /// `Level`: write the section,
    /// remove the old block entity, run the block hooks, then create the new
    /// block entity before emitting updates.
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState> {
        use beichen_world::update::flags;
        let old = self.level.world.write_block_state(pos, state)?;
        if crate::containers::replaces_container_block_entity(old, state) {
            let jukebox = old.block().name() == "minecraft:jukebox" && self.level.world.jukebox(pos).is_some();
            if flags & flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS == 0 {
                self.block_entity_pre_remove(pos, old);
            }
            self.level.world.remove_replaced_block_entity(pos, old);
            // JukeboxBlockEntity.setRemoved fires even when flag 256 suppresses
            // preRemoveSideEffects (JukeboxBlockEntity).
            if jukebox {
                crate::jukebox::on_removed(self, pos, old);
            }
            // The removed block entity takes its transient `ContainerOpenersCounter` state with it
            // (`LevelChunk`): the counter, the recorded lid audience and any pending
            // recount belong to the entity that is gone, so a later container at this cell starts
            // clean instead of inheriting them.
            let key = (self.level.id, pos);
            crate::containers::forget_container_counter_in(
                self.chest_open_counts,
                self.container_opener_states,
                self.container_rechecks,
                key,
            );
        }
        beichen_world::behavior::notify_neighbors_after_replacement(self, pos, old, state, flags);
        // Like LevelChunk, abort before onPlace if a callback changed the kind.
        if self.level.world.block_state(pos).block() != state.block() {
            return None;
        }
        beichen_world::behavior::on_block_placed(self, pos, old, state, flags);
        let installed = self.level.world.block_state(pos);
        if state.physics().has_block_entity && installed.block() == state.block() {
            self.level.world.ensure_placed_block_entity(pos, old, state);
        }
        // Level.setBlock's tail requires the exact requested state.
        if installed != state {
            return Some(old);
        }
        if flags & flags::UPDATE_CLIENTS != 0 {
            self.level.block_updates.push(pos);
        }
        if flags & flags::UPDATE_NEIGHBORS != 0 {
            beichen_world::behavior::update_neighbors_at(self, pos, old.block());
            // `Level.setBlock` (Level): a new analog source re-runs the comparators.
            if beichen_world::blocks::analog::has_analog_output(state) {
                beichen_world::behavior::update_neighbour_for_output_signal(self, pos, state.block());
            }
        }
        if flags & flags::UPDATE_KNOWN_SHAPE == 0 {
            // `Level`: old indirect shapes, direct shape pass, new indirect shapes.
            let nf = flags & !33;
            beichen_world::behavior::update_indirect_neighbour_shapes(self, pos, old, nf);
            beichen_world::behavior::update_neighbour_shapes(self, pos, state, nf, flags::UPDATE_LIMIT - 1);
            beichen_world::behavior::update_indirect_neighbour_shapes(self, pos, state, nf);
        }
        self.level.poi.on_block_state_change(pos, old, state);
        Some(old)
    }



    /// `Level.destroyBlock(pos, dropResources, breaker, updateLimit=512)`
    /// (Level): the `dropResources` flag gates both
    /// `dropResources` halves — the item drops and `spawnAfterBreak`'s XP
    /// (`Block`) — so `drop_exp` follows it.
    fn destroy_block(&mut self, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool {
        self.destroy_block_with_drop_exp(pos, drop, drop, breaker, None, None, None)
    }

    /// `ServerLevel.levelEvent` — enqueue into `EffectQueue`; `LEVEL_EVENT_FLUSH` delivers.
    fn broadcast_level_event_at(&mut self, event: i32, pos: BlockPos, data: i32) {
        self.effects
            .push_level_event(self.level.id, event, pos, data, self.level.acting);
    }

    /// `LevelAccess::keep_plate_actor`: the player whose action pressed the plate at `pos` (`Level::acting`), kept for
    /// the release click; a press with no player clears the record.
    fn keep_plate_actor(&mut self, pos: BlockPos) {
        match self.level.acting {
            Some(actor) => {
                self.level.plate_actors.insert(pos, actor);
            }
            None => {
                self.level.plate_actors.remove(&pos);
            }
        }
    }

    /// `LevelAccess::take_plate_actor`: the player kept for the plate at `pos`, consumed by its release.
    fn take_plate_actor(&mut self, pos: BlockPos) -> Option<i32> {
        self.level.plate_actors.remove(&pos)
    }

    /// `Level.playSound(null, pos, ...)` — enqueue into `EffectQueue`; `flush_level_events`
    /// delivers to nearby players (`SoundSource.BLOCKS`).
    fn broadcast_sound_at(&mut self, pos: BlockPos, sound: &'static str, volume: f32, pitch: f32) {
        // `Level.playSound` BlockPos overload: the cell centre.
        let centre = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        self.effects.push_sound(
            self.level.id,
            centre,
            sound,
            SoundSource::Blocks,
            volume,
            pitch,
            self.level.acting,
        );
    }

    fn broadcast_sound_vec(&mut self, pos: Vec3, sound: &'static str, volume: f32, pitch: f32) {
        self.effects.push_sound(
            self.level.id,
            pos,
            sound,
            SoundSource::Blocks,
            volume,
            pitch,
            self.level.acting,
        );
    }

    fn set_acting(&mut self, actor: Option<i32>) -> Option<i32> {
        std::mem::replace(&mut self.level.acting, actor)
    }

    fn broadcast_block_event_at(&mut self, pos: BlockPos, b0: u8, b1: u8, block: mc_data::block::Block) {
        self.effects.push_block_event(self.level.id, pos, b0, b1, block);
    }

    /// `Block.popResource` — dropped stack at the block center with
    /// `popResource` scatter/throw (`Block:popResource` →
    /// `ItemEntity` spawn; jitter RNG is `tick_count`-derived splitmix,
    /// same as the old `spawn_item_entity`).
    fn spawn_item_entity_at(&mut self, pos: BlockPos, stack: ItemStack) {
        // Block center (`Block.popResource` spawns at (x+0.5, y+0.5, z+0.5)).
        let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        crate::entities::spawn_item_entity_ctx(self, center, stack);
    }

    /// `Containers.dropItemStack` at the raw block coordinates (`Containers`), no scatter.
    fn drop_item_stack_at(&mut self, pos: BlockPos, stack: ItemStack) {
        crate::entities::drop_item_stack_ctx(self, pos.x, pos.y, pos.z, stack);
    }

    fn push_spawn_request(&mut self, req: EntitySpawnRequest) {
        self.effects.push_spawn_request(self.level.id, req);
    }

    fn gamerule_int(&self, rule: &str) -> i64 {
        self.sim.gamerule_int(rule)
    }

    fn difficulty(&self) -> &str {
        self.sim.difficulty
    }
    fn simulation_distance(&self) -> i32 {
        self.sim.simulation_distance
    }

    fn any_player(&self, f: &mut dyn FnMut(&PlayerProbe) -> bool) -> bool {
        if let Some(probes) = self.probes {
            return probes.iter().any(f);
        }
        let level_id = self.level.id;
        self.players
            .values()
            .filter(|p| p.level == level_id)
            .any(|p| f(&player_to_probe(p)))
    }

    /// `ChestBlockEntity.getOpenCount` (`ChestBlockEntity`) reads the opener count of
    /// *this* block entity, and a double chest is a `CompoundContainer` whose `startOpen`/`stopOpen`
    /// run both halves (`CompoundContainer`), so a menu open on either half counts for
    /// both. `open_chest` holds the menu's `(pos, pos2)` pair — `pos` is the left half whatever half
    /// was clicked (`ChestBlock`'s `DoubleBlockCombiner`, `ChestBlock`) — hence both
    /// cells. `TrappedChestBlock.ownSignal` (`TrappedChestBlock`) is the only reader.
    fn chest_open_count(&self, pos: BlockPos) -> i32 {
        if let Some(probes) = self.probes {
            return probes
                .iter()
                .filter(|p| p.open_chest.is_some_and(|(a, b)| a == pos || b == pos))
                .count() as i32;
        }
        let level_id = self.level.id;
        self.players
            .values()
            .filter(|p| {
                p.level == level_id
                    && p.open_menu.as_ref().is_some_and(|m| match m.kind {
                        beichen_menu::MenuKind::Chest { pos: a, pos2, .. } => {
                            a == pos || pos2.unwrap_or(a) == pos
                        }
                        _ => false,
                    })
            })
            .count() as i32
    }

    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool {
        use beichen_player::entity::living::MobVariant;
        use beichen_player::entity::store::EntData;
        let area = mc_data::math::Aabb::new(
            pos.x as f64,
            pos.y as f64 + 1.0,
            pos.z as f64,
            pos.x as f64 + 1.0,
            pos.y as f64 + 2.0,
            pos.z as f64 + 1.0,
        );
        self.level.entities.iter().any(|e| {
            let EntData::Mob(mob) = &e.data else { return false };
            let MobVariant::Cat { sitting, sitting_pose, .. } = &mob.variant else { return false };
            // `Cat.isInSittingPose()`: the pose bit, which the ordered-to-sit flag also sets.
            !e.removed
                && (*sitting || *sitting_pose)
                && crate::piston_entities::store_box(e).intersects(&area)
        })
    }

    /// `WardenSpawnTracker.tryWarn` (`WardenSpawnTracker`) —
    /// assembled in `gameplay::mobs::warden::try_warn` from the player
    /// trackers (`self.players`), the level's probes and its entity store.
    /// `ComparatorBlock.getItemFrame` + `ItemFrame.getAnalogOutput` (`ItemFrame`): an
    /// item frame of this level whose cell is `cell` and whose facing is `facing` reads
    /// `rotation % 8 + 1` while it holds an item, else 0. The frame's cell is its `block_pos`.
    fn item_frame_analog_at(&self, cell: mc_data::math::BlockPos, facing: u8) -> Option<i32> {
        use beichen_player::entity::store::EntData;
        // `ComparatorBlock.getItemFrame` (`ComparatorBlock`): the frames in the cell that face
        // `facing`; exactly one counts (`itemFrames.size() == 1`), otherwise there is no frame reading.
        let mut readings = self.level.entities.iter().filter_map(|e| match &e.data {
            EntData::ItemFrame { block_pos, facing: f, item, rotation, .. }
                if !e.removed && *block_pos == cell && *f == facing =>
            {
                Some(if item.as_ref().is_some_and(|s| !s.is_empty()) { rotation % 8 + 1 } else { 0 })
            }
            _ => None,
        });
        let first = readings.next()?;
        if readings.next().is_some() { None } else { Some(first) }
    }

    fn entity_pos(&self, eid: i32) -> Option<mc_data::math::Vec3> {
        self.level.entities.get(eid).map(|e| e.pos)
    }

    fn minecart_in_box(&self, area: mc_data::math::Aabb) -> bool {
        use beichen_player::entity::store::EntData;
        self.level.entities.iter().any(|e| {
            !e.removed
                && matches!(e.data, EntData::Minecart(_) | EntData::MinecartTnt { .. })
                && crate::piston_entities::store_box(e).intersects(&area)
        })
    }

    fn container_minecart_signal_at(&self, pos: mc_data::math::BlockPos) -> Option<i32> {
        use beichen_player::entity::store::EntData;
        use beichen_player::entity::vehicle::MinecartKind;
        let search = beichen_world::blocks::rails::detector_search_box(pos);
        self.level.entities.iter().find_map(|e| match &e.data {
            EntData::Minecart(cart)
                if !e.removed
                    && matches!(cart.kind, MinecartKind::Chest | MinecartKind::Hopper)
                    && crate::piston_entities::store_box(e).intersects(&search) =>
            {
                Some(beichen_world::blocks::analog::redstone_signal_from_items(&cart.items))
            }
            _ => None,
        })
    }

    /// `ButtonBlock.checkPressed`'s arrow query (`AbstractArrow` entities of this level).
    fn arrow_in_box(&self, area: mc_data::math::Aabb) -> Option<i32> {
        use crate::piston_entities::store_box;
        use beichen_player::entity::store::EntData;
        self.level
            .entities
            .iter()
            .find(|e| {
                !e.removed
                    && matches!(e.data, EntData::Arrow { .. } | EntData::Trident { .. })
                    && store_box(e).intersects(&area)
            })
            .map(|e| e.eid)
    }

    /// `TripWireBlock.checkPressed(level, pos, entities)`'s scheduled recheck (`TripWireBlock`):
    /// `level.getEntities(null, shape.bounds().move(pos))` and `shouldBePressed` for any entity that is not
    /// `isIgnoringBlockTriggers()` — a player or store entity of this level whose box overlaps
    /// `area`, without the bats, markers, marker armor stands, displays, interactions and ominous item spawners
    /// ([`ignores_block_triggers`]). No spectator filter: `getEntities(null, ..)` has none.
    fn entity_in_trigger_box(&self, area: mc_data::math::Aabb) -> bool {
        use crate::piston_entities::{player_box, store_box};
        self.level
            .entities
            .iter()
            .any(|e| !e.removed && !ignores_block_triggers(&e.data) && store_box(e).intersects(&area))
            || self
                .players
                .values()
                .any(|p| {
                    p.level == self.level.id
                        && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                        && !p.hidden_by_default
                        && player_box(p.pos).intersects(&area)
                })
    }

    /// `BasePressurePlateBlock.getEntityCount` (`BasePressurePlateBlock`):
    /// `level.getEntitiesOfClass(entityClass, entityDetectionBox, EntitySelector.NO_SPECTATORS.and(e ->
    /// !e.isIgnoringBlockTriggers()))`. The number of this level's players and store entities whose boxes overlap
    /// `area`, without spectators and without the kinds that override `Entity.isIgnoringBlockTriggers` — bats
    /// (`Bat`), markers (`Marker`), marker armor stands (`ArmorStand`), displays
    /// (`Display`), interactions (`Interaction`) and ominous item spawners
    /// (`OminousItemSpawner`). With `living_only` the queried class is `LivingEntity`, else `Entity`:
    /// `PressurePlateBlock.getSignalStrength` picks it from `type.pressurePlateSensitivity()`
    /// (`PressurePlateBlock`) — `MOBS` for the stone and polished blackstone sets, `EVERYTHING` for the
    /// wooden ones (`BlockSetType`) — and `WeightedPressurePlateBlock.getSignalStrength`
    /// always asks for `Entity.class` (`WeightedPressurePlateBlock`).
    fn plate_entities_in_box(&self, area: mc_data::math::Aabb, living_only: bool) -> usize {
        use crate::piston_entities::{player_box, store_box};
        use beichen_player::entity::store::EntData;
        let stores = self
            .level
            .entities
            .iter()
            .filter(|e| {
                if e.removed || !store_box(e).intersects(&area) {
                    return false;
                }
                let ignoring_block_triggers = ignores_block_triggers(&e.data);
                // The store's `LivingEntity` kinds: mobs, armor stands, the ender dragon and the mannequin
                // (`Avatar extends LivingEntity`, `Mannequin`).
                let living = matches!(
                    &e.data,
                    EntData::Mob(_)
                        | EntData::ArmorStand { .. }
                        | EntData::Dragon(_)
                        | EntData::Mannequin(_)
                );
                (!living_only || living) && !ignoring_block_triggers
            })
            .count();
        let players = self
            .players
            .values()
            .filter(|p| {
                p.level == self.level.id
                    && !p.hidden_by_default
                    && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                    && player_box(p.pos).intersects(&area)
            })
            .count();
        stores + players
    }

    /// `PistonMovingBlockEntity.moveCollidedEntities` + `moveStuckEntities` over this
    /// level's players and store entities (`gameplay::piston_entities`).
    fn push_moving_piston_entities(
        &mut self,
        pos: BlockPos,
        piston: &beichen_world::piston_moving::MovingPiston,
        new_progress: f32,
    ) {
        crate::piston_entities::push(self, pos, piston, new_progress);
    }

    fn warden_try_warn(&mut self, pos: BlockPos, trigger: EntityId) -> Option<i32> {
        (crate::host::upcalls().warden_try_warn)(
            self.players,
            &self.level.entities,
            self.level.id,
            self.probes,
            pos,
            trigger,
        )
    }
    fn for_each_player_chunk(&self, f: &mut dyn FnMut(ChunkPos)) {
        let spectators_load = spectators_load_chunks(self.sim.gamerules, self.sim.knobs);
        if let Some(probes) = self.probes {
            for cp in ticket_player_chunks(probes, spectators_load) {
                f(cp);
            }
            return;
        }
        let level_id = self.level.id;
        for p in self.players.values() {
            if p.level == level_id
                && (spectators_load || p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
            {
                f(p.chunk_pos());
            }
        }
    }

    /// Rebuild the level's simulation ticket snapshot from the live players.
    /// `DistanceManager.addPlayer/removePlayer` (`DistanceManager`)
    /// keep one `PLAYER_SIMULATION` ticket per player at
    /// `getPlayerTicketLevel()`, so the player chunks are the only moving
    /// input; the ticket sets come from the `World`
    /// ([`World::refresh_tickets`]).
    fn refresh_tickets(&mut self) {
        let sim = self.sim.simulation_distance;
        let spectators_load = spectators_load_chunks(self.sim.gamerules, self.sim.knobs);
        let world = &mut self.level.world;
        if let Some(probes) = self.probes {
            world.refresh_tickets(ticket_player_chunks(probes, spectators_load), sim);
            return;
        }
        let level_id = self.level.id;
        let chunks = self.players.values().filter_map(move |p| {
            (p.level == level_id
                && (spectators_load || p.gamemode != beichen_player::GAMEMODE_SPECTATOR))
                .then(|| p.chunk_pos())
        });
        world.refresh_tickets(chunks, sim);
    }
    /// `LootModifierListener.onBlockDropItem` — the mode rewrites the drop
    /// list in place. No killer/tool context exists on this path (vanilla's
    /// `Block.dropResources` block-drop bridge runs without one in the
    /// current port), so `LootInfo` carries `None`s.
    fn loot_tables(&self) -> Option<&mc_loot::LootTables> {
        Some(self.sim.loot_tables)
    }

    fn loot_enchantments(&self) -> Option<&mc_loot::Enchantments> {
        Some(self.sim.enchantments)
    }

    fn loot_item_modifiers(&self) -> Option<&dyn mc_loot::ItemModifierLookup> {
        Some(self.sim.item_modifiers)
    }

    fn loot_predicates(&self) -> Option<&dyn mc_loot::PredicateLookup> {
        Some(self.sim.predicates)
    }

    fn loot_weather(&self) -> Option<(bool, bool)> {
        Some((self.sim.weather_rain, self.sim.weather_thunder))
    }

    fn loot_day_time(&self) -> Option<i64> {
        Some(self.level.world.level_dat.time_of_day)
    }

    fn block_loot_hook(&mut self, table: &str, drops: &mut Vec<ItemStack>) {
        let Some(mode) = self.game.as_deref_mut() else {
            return;
        };
        if !mode.listens().has(beichen_state::hooks::EventKind::Loot) {
            return;
        }
        mode.on_loot(beichen_state::hooks::LootInfo {
            table,
            killer: None,
            tool: None,
            killed_by_lightning: false,
            // Block drops have no entity victim at all.
            victim_is_baby: false,
            drops,
        });
    }

    /// `LeavesDecayEvent` veto/add for the world sim's leaf random tick
    /// (`LeavesBlock.randomTick`): the ctx runs inside its own borrow, so the
    /// mode is asked through the `game` slice it holds. Masked on
    /// `EventKind::LeavesDecay`, so an unlistened decay costs one mask test.
    fn leaves_decay_hook(
        &mut self,
        pos: BlockPos,
        state: BlockState,
        extra_drops: &mut Vec<ItemStack>,
    ) {
        let Some(mode) = self.game.as_deref_mut() else {
            return;
        };
        if !mode.listens().has(beichen_state::hooks::EventKind::LeavesDecay) {
            return;
        }
        mode.on_leaves_decay(beichen_state::hooks::LeavesDecayInfo {
            pos,
            state,
            extra_drops,
            level: self.level.id,
        });
    }

    /// `PortalCreateEvent` veto for the world sim's fire path
    /// (`BaseFireBlock.onPlace`): the ctx runs `try_light_portal` inside its
    /// own borrow, so the mode is asked through the `game` slice it holds.
    fn portal_create_allowed(&mut self, pos: BlockPos, reason: &str) -> bool {
        let Some(g) = self.game.as_deref_mut() else {
            return true;
        };
        if !g.listens().has(beichen_state::hooks::EventKind::PortalCreate) {
            return true;
        }
        g.portal_create_allowed_in(self.level.id, pos, reason)
    }

    fn block_piston_allowed(
        &mut self,
        piston: BlockPos,
        direction: u8,
        extending: bool,
        moved_from: &[BlockPos],
        moved_to: &[BlockPos],
        destroyed: &[BlockPos],
    ) -> bool {
        let Some(g) = self.game.as_deref_mut() else {
            return true;
        };
        g.block_piston_allowed(
            &self.level.dimension_name,
            piston,
            direction,
            extending,
            moved_from,
            moved_to,
            destroyed,
        )
    }

    fn block_from_to_allowed(&mut self, from: BlockPos, to: BlockPos, fluid: &str) -> bool {
        let Some(g) = self.game.as_deref_mut() else {
            return true;
        };
        g.block_from_to_allowed(&self.level.dimension_name, from, to, fluid)
    }

    fn block_spread_allowed(&mut self, source: BlockPos, target: BlockPos, block: &str) -> bool {
        let Some(g) = self.game.as_deref_mut() else {
            return true;
        };
        g.block_spread_allowed(&self.level.dimension_name, source, target, block)
    }

    /// `InventoryPickupItemEvent` veto for the hopper's ground pickup
    /// (`HopperBlockEntity.suckInItems`), answered through the same slice.
    fn hopper_pickup_allowed(&mut self, pos: BlockPos, stack: &ItemStack) -> bool {
        let Some(g) = self.game.as_deref_mut() else {
            return true;
        };
        if !g.listens().has(beichen_state::hooks::EventKind::HopperPickup) {
            return true;
        }
        g.hopper_pickup_allowed(pos, stack)
    }

    /// `GameEvent.Context.sourceEntity` flags for
    /// [`LevelAccess::game_event`] — the probe snapshot covers players,
    /// the level's `EntityStore` the rest.
    fn game_event_source(&self, eid: EntityId) -> Option<beichen_world::game_event::SourceFlags> {
        use beichen_world::game_event::SourceFlags;
        if let Some(p) = self.players.get(&eid).filter(|p| p.level == self.level.id) {
            return Some(SourceFlags {
                ignores_vibrations: p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.hidden_by_default,
                stepping_carefully: p.input_shift,
                player: true,
                living: true,
                // `Entity.dampensVibrations` (`Entity`) is
                // `false` for players.
                dampens_vibrations: false,
                // `Entity.getUUID()` of the player (`VibrationInfo.uuid`, `VibrationInfo`).
                uuid: Some(p.identity.uuid),
                projectile_owner: None,
                projectile_owner_uuid: None,
            });
        }
        let e = self.level.entities.get(eid)?;
        // `VibrationInfo.getProjectileOwner` (`VibrationInfo`): `Projectile.getOwner()` of a
        // projectile source, with its UUID for a save. An owner outside this level has no UUID here.
        let owner = e.projectile_owner();
        let owner_uuid = owner.and_then(|o| {
            self.players
                .get(&o)
                .map(|p| p.identity.uuid)
                .or_else(|| self.level.entities.get(o).map(|oe| oe.uuid))
        });
        Some(SourceFlags {
            // `Entity.isSpectator` (`Entity`) — non-players
            // are never spectators.
            ignores_vibrations: false,
            // `Entity.isSteppingCarefully` = `isShiftKeyDown`
            // (`Entity`); mobs never shift.
            stepping_carefully: false,
            // `Warden.dampensVibrations` (`Warden`) is always
            // true; `ItemEntity.dampensVibrations` (`ItemEntity`)
            // is the carried stack's `#minecraft:dampens_vibrations`.
            player: false,
            living: matches!(&e.data, beichen_player::entity::store::EntData::Mob(_)),
            // `Entity.getUUID()` (`VibrationInfo.uuid`) and the projectile owner captured above.
            uuid: Some(e.uuid),
            projectile_owner: owner,
            projectile_owner_uuid: owner_uuid,
            dampens_vibrations: match (&e.kind, &e.data) {
                (
                    beichen_player::entity::store::EntityKind::Item,
                    beichen_player::entity::store::EntData::Item { stack, .. },
                ) => {
                    !stack.is_empty()
                        && mc_data::tags::item_contains("dampens_vibrations", stack.item.0)
                }
                (kind, _) => kind.type_name() == "minecraft:warden",
            },
        })
    }

    /// `ServerLevel.getEntity(UUID)` (`VibrationInfo.getEntity`, `VibrationInfo`): the
    /// online players of this level, then the level's live entities.
    fn entity_eid_by_uuid(&self, uuid: uuid::Uuid) -> Option<EntityId> {
        if let Some((eid, _)) =
            self.players.iter().find(|(_, p)| p.identity.uuid == uuid && p.level == self.level.id)
        {
            return Some(*eid);
        }
        self.level.entities.iter().find(|e| e.uuid == uuid && !e.removed).map(|e| e.eid)
    }
}

impl LevelCtx<'_> {
    /// `Level.destroyBlock` runs any requested loot/XP before the write
    /// (`Level`). Player breaks pass
    /// neither here so their captured loot runs after the write and `block.destroy`
    /// (`ServerPlayerGameMode`).
    ///
    /// `particles_except` is the audience of the 2001 break event:
    /// `Some(player)` for a player's own break (`Block.playerWillDestroy` →
    /// `levelEvent(player, 2001, …)`, which leaves the breaker out because the
    /// breaker's client already plays the break locally); `None` for every
    /// other break (`Block.spawnDestroyParticles` → `levelEvent(null, …)`).
    ///
    /// Paper `Block.isDestroyable()` guard (`Block` #0): permanent
    /// blocks are refused before any side effect (no break particles either);
    /// the caller (`ServerPlayerGameMode.destroyAndAck`, `ServerPlayerGameMode
    ///  Java`) re-sends the block to revert the client's prediction.
    pub fn destroy_block_with_drop_exp(
        &mut self,
        pos: BlockPos,
        drop: bool,
        drop_exp: bool,
        breaker: Option<EntityId>,
        tool: Option<&ItemStack>,
        exp_override: Option<i32>,
        particles_except: Option<EntityId>,
    ) -> bool {
        self.destroy_block_announced(
            pos, drop, drop_exp, breaker, tool, exp_override, particles_except, true, false,
        )
    }

    /// Same as [`Self::destroy_block_with_drop_exp`], allowing callers to bypass
    /// the permanent-block `is_destroyable` guard (used only for Creative player breaks).
    #[allow(clippy::too_many_arguments)]
    pub fn destroy_block_with_drop_exp_bypass(
        &mut self,
        pos: BlockPos,
        drop: bool,
        drop_exp: bool,
        breaker: Option<EntityId>,
        tool: Option<&ItemStack>,
        exp_override: Option<i32>,
        particles_except: Option<EntityId>,
        bypass_indestructible: bool,
    ) -> bool {
        self.destroy_block_announced(
            pos,
            drop,
            drop_exp,
            breaker,
            tool,
            exp_override,
            particles_except,
            true,
            bypass_indestructible,
        )
    }

    /// `Level.setBlockAndUpdate(pos, Blocks.AIR.defaultBlockState())` for a block an explosion hits
    /// (`BlockBehaviour.onExplosionHit`, `BlockBehaviour`), then `wasExploded` by the caller. Vanilla does not
    /// run `Level.destroyBlock` here, so there is no break event (`Block.spawnDestroyParticles`, `Block`)
    /// and no `BLOCK_DESTROY` game event; the block-entity side effects of the removal still run.
    pub fn explosion_remove_block(&mut self, pos: BlockPos) -> bool {
        self.destroy_block_announced(pos, false, false, None, None, None, None, false, false)
    }

    /// The shared body of `Level.destroyBlock` (`Level`). `announce` gates the two halves a plain
    /// `setBlock` does not run: the break event and the `BLOCK_DESTROY` game event.
    #[allow(clippy::too_many_arguments)]
    fn destroy_block_announced(
        &mut self,
        pos: BlockPos,
        drop: bool,
        drop_exp: bool,
        breaker: Option<EntityId>,
        tool: Option<&ItemStack>,
        exp_override: Option<i32>,
        particles_except: Option<EntityId>,
        announce: bool,
        bypass_indestructible: bool,
    ) -> bool {
        use beichen_world::update::flags;
        let state = self.level.world.block_state(pos);
        if state.is_air() {
            return false;
        }
        if !bypass_indestructible && !is_destroyable(self.sim.knobs, state.block()) {
            return false;
        }
        // `Level.destroyBlock` (`Level`) runs `Block.spawnDestroyParticles`, whose default is
        // `levelEvent(2001, pos, getId(state))` (`Block`) and whose `StrawBedBlock` override is
        // `levelEvent(2014, …)` (`StrawBedBlock`). `#minecraft:fire` blocks suppress 2001 break
        // particles/sound (matching `end_structures.rs`; `blocks.rs` emits `1009` on player
        // extinguish).
        if announce && !state.is_in_tag("minecraft:fire") {
            match particles_except {
                Some(player) => {
                    self.effects.push_player_level_event(
                        self.level.id,
                        player,
                        2001,
                        pos,
                        state.0 as i32,
                    );
                }
                None => {
                    let event = beichen_world::blocks::destroy_particle_event(state.block());
                    self.broadcast_level_event_at(event, pos, state.0 as i32);
                }
            }
        }
        if announce && particles_except.is_some() {
            // The player's `Block.playerWillDestroy` raises the game event
            // before `removeBlock` (`Block`).
            self.game_event_at(
                beichen_world::game_event::GameEvent::BLOCK_DESTROY,
                pos,
                beichen_world::game_event::GameEventCtx::of(breaker, Some(state)),
            );
        }
        // `BlockEntity.preRemoveSideEffects` (`BlockEntity`) and
        // its overrides run from the `setBlock` below, inside
        // `LevelChunk.setBlockState` (`LevelChunk`) — after
        // `dropResources` (`Level` then), and
        // independent of `dropResources`, so creative and explosion breaks
        // spill containers too. See [`LevelCtx::block_entity_pre_remove`].
        if drop {
            // `Block.dropResources`' item half (`Block`).
            let entity = breaker.map(|_| &mc_loot::PRESENT_ENTITY);
            if self.companion_loot.as_ref().is_some_and(|capture| capture.0 == pos) {
                let capture = self.companion_loot.take().unwrap();
                capture.1 = beichen_world::update::block_drop_list(self, pos, state, tool, entity);
            } else {
                beichen_world::update::drop_block_resources_with_tool(self, pos, state, tool, entity);
            }
        }
        if drop_exp {
            // `state.spawnAfterBreak(serverLevel, pos, tool, dropExperience)`
            // (`Block`) — Paper's `dropExperience` gate (`includeDrops`
            // covers only the item half above). This call site is already gated
            // on `drop_exp`, so the XP arm always runs here (`true`).
            self.spawn_after_break(pos, state, tool, exp_override, true);
        }
        let destroyed = self
            .set_block(pos, beichen_world::update::legacy_block_for(state), flags::UPDATE_ALL)
            .is_some();
        if destroyed && announce && particles_except.is_none() {
            // `Level.destroyBlock`'s tail (`Level`):
            // `gameEvent(BLOCK_DESTROY, pos, Context.of(breaker, blockState))`
            // on a successful write.
            use beichen_world::LevelAccess as _;
            self.game_event_at(
                beichen_world::game_event::GameEvent::BLOCK_DESTROY,
                pos,
                beichen_world::game_event::GameEventCtx::of(breaker, Some(state)),
            );
        }
        destroyed
    }

    /// `state.spawnAfterBreak(serverLevel, pos, tool, dropExperience)`
    /// (`BlockBehaviour` dispatching to the block override,
    ///  the no-op base) — the XP half is `DropExperienceBlock`
    /// (`DropExperienceBlock`) and `RedStoneOreBlock`
    /// (`RedStoneOreBlock`), both `tryDropExperience(level,
    /// pos, tool, xpRange)` (`Block`):
    ///
    /// ```java
    /// int experience = EnchantmentHelper.processBlockExperience(level, tool,
    ///       xpRange.sample(level.getRandom()));
    /// if (experience > 0) this.popExperience(level, pos, experience);
    /// ```
    ///
    /// `InfestedBlock` and `SpawnerBlock` use their own overrides rather
    /// than `Block.tryDropExperience`.
    ///
    /// `drop_experience` is vanilla's `dropExperience` argument (`Block`,
    /// `BlockBehaviour`): only the XP arm reads it (`DropExperienceBlock`),
    /// while the infested arm below ignores it, as `InfestedBlock` does.
    pub fn spawn_after_break(
        &mut self,
        pos: BlockPos,
        state: BlockState,
        tool: Option<&ItemStack>,
        exp_override: Option<i32>,
        drop_experience: bool,
    ) {
        // `InfestedBlock.spawnAfterBreak` (`InfestedBlock`):
        // `super.spawnAfterBreak` is the `BlockBehaviour` no-op, then the
        // `BLOCK_DROPS` gamerule gate and
        // `EnchantmentHelper.hasTag(tool, EnchantmentTags
        // .PREVENTS_INFESTED_SPAWNS)` (`EnchantmentHelper`)
        // before `spawnInfestation` (`InfestedBlock`, queued
        // here as `EntitySpawnRequest`). The 26.2 tag's only member is
        // `silk_touch` (`VanillaEnchantmentTagsProvider`), so the
        // tag test composes to the silk-touch level check — the same
        // composition `process_block_experience` documents.
        //
        // The override is NOT gated on harvest — vanilla gates the call
        // site instead: a player break reaches `playerDestroy` only on
        // `changed && canDestroy` (`ServerPlayerGameMode`;
        // `break_block` maps that to `drop_exp = harvest`), and the infested
        // blocks carry no `requiresCorrectToolForDrops()`
        // (`Blocks`) so `canDestroy` passes with any tool
        // including the empty hand. The player-less `dropResources`
        // overloads (`Block`) call `spawnAfterBreak` with
        // `ItemStack.EMPTY`, and the override ignores the `dropExperience`
        // parameter entirely (the explosion path, `BlockBehaviour
        //  Java`, passes `doDropExperienceHack`) — unlike the XP
        // model above, this arm never reads it.
        if beichen_world::blocks::misc::is_infested(state.block()) {
            let silk = tool.is_some_and(|t| {
                !t.is_empty() && mc_loot::enchantment_level(t, "minecraft:silk_touch") > 0
            });
            if !silk && self.gamerule_int(beichen_world::gamerules::rules::BLOCK_DROPS) != 0 {
                self.push_spawn_request(EntitySpawnRequest::InfestedSilverfish { pos });
            }
            return;
        }
        // `DropExperienceBlock.spawnAfterBreak` (`DropExperienceBlock`): the XP arm runs only when
        // `dropExperience` is set. An explosion passes `indirectSourceEntity instanceof Player`
        // (`BlockBehaviour`); the infested arm above returned before this gate and ignores it.
        if !drop_experience {
            return;
        }
        // `SpawnerBlock`:
        // two draws on the level stream; this override never consults the tool.
        if state.block().name() == "minecraft:spawner" {
            let random = &mut self.level.world_ticks.random;
            let xp = 15 + random.next_int_bound(15) + random.next_int_bound(15);
            self.pop_block_experience(pos, exp_override.unwrap_or(xp));
            return;
        }
        // `xpRange.sample(level.getRandom())` — `UniformInt.sample`
        // (`UniformInt`) = `Mth.randomBetweenInclusive`
        // (`Mth`): `random.nextInt(max - min + 1) + min` on the
        // level's `RandomSource` (`Level.getRandom()` = the ported
        // `Level.random`); `ConstantInt.sample` returns its value without a
        // draw.
        //
        // The draw happens before the event value is applied because Paper
        // computes `event.setExpToDrop(block.getExpDrop(...))` when the
        // `BlockBreakEvent` is built (`ServerPlayerGameMode` #9,
        // ), before any listener can overwrite it.
        let sampled = block_xp_range(state.block().name()).map(|range| match range {
            BlockXp::Constant(v) => v,
            BlockXp::Uniform(min, max) => {
                self.level.world_ticks.random.next_int_bound(max - min + 1) + min
            }
        });
        // `BlockBreakEvent.getExpToDrop()` — a listener's value replaces the
        // vanilla amount (`event.setExpToDrop`, Paper #9); with no
        // listener the vanilla `EnchantmentHelper.processBlockExperience`
        // (`EnchantmentHelper`, silk touch sets 0) applies.
        let experience = match exp_override {
            Some(xp) => xp,
            None => match sampled {
                Some(sampled) => mc_loot::process_block_experience(tool, sampled),
                None => return,
            },
        };
        self.pop_block_experience(pos, experience);
    }

    pub(crate) fn pop_block_experience(&mut self, pos: BlockPos, experience: i32) {
        // `Block.popExperience` (`Block`): `doTileDrops`
        // gamerule gate, then `ExperienceOrb.award(level,
        // Vec3.atCenterOf(pos), amount)`.
        if experience <= 0
            || self.gamerule_int(beichen_world::gamerules::rules::BLOCK_DROPS) == 0
        {
            return;
        }
        let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        crate::entities::spawn_experience_orb_ctx(self, center, experience);
    }

    /// `ServerLevel.updateNeighboursOnBlockSet` (ServerLevel) — the
    /// trailing neighbor pulse after a non-`strict` write:
    /// `affectNeighborsAfterRemoval` on block change, then
    /// `updateNeighborsAt(newBlock)`.
    pub fn update_neighbours_on_block_set(&mut self, pos: BlockPos, old: BlockState) {
        // `ServerLevel.updateNeighboursOnBlockSet` (ServerLevel): a changed block runs its removal hook on
        // the old state (`oldState.affectNeighborsAfterRemoval(this, pos, false)`), then `updateNeighborsAt(pos, newBlock)`,
        // then the analog output pulse. `setblock`/`fill`/`clone` write without `UPDATE_NEIGHBORS`, so this is the only
        // place their removal hook runs.
        let new = self.level.world.block_state(pos);
        if old.block() != new.block() {
            beichen_world::behavior::affect_neighbors_after_removal(self, pos, old, false);
        }
        beichen_world::behavior::update_neighbors_at(self, pos, new.block());
        if beichen_world::blocks::analog::has_analog_output(new) {
            beichen_world::behavior::update_neighbour_for_output_signal(self, pos, new.block());
        }
    }

    /// `BlockEntity.preRemoveSideEffects` (`BlockEntity`) and
    /// its per-type overrides: what a removed block entity leaves behind.
    /// `LevelChunk.setBlockState` calls it whenever a block change removes
    /// the old block entity (`LevelChunk`), gated by
    /// `UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS` (256, `Block`), so a
    /// player break, an explosion, a piston-less replacement, fluid flow, a
    /// falling block, a structure write or `/clone`'s plain writes run it,
    /// while `/setblock`/`/fill` (flag 256) do not.
    ///
    /// The hook reads the old live block entity while the section already
    /// holds the new state (`LevelChunk`).
    fn block_entity_pre_remove(&mut self, pos: BlockPos, state: BlockState) {
        // `JukeboxBlockEntity.preRemoveSideEffects` (`JukeboxBlockEntity`).
        crate::jukebox::pre_remove_side_effects(self, pos, state);
        // `LecternBlockEntity.preRemoveSideEffects` (`LecternBlockEntity`)
        // pops the stored book out at the facing offset.
        crate::lectern::on_removed(self, pos, state);
        // `ChiseledBookShelfBlockEntity` is a `Container`, so its books spill
        // (`BlockEntity.preRemoveSideEffects`, `BlockEntity`); the
        // live slots are written into the stored compound first.
        crate::chiseled_bookshelf::on_removed(self, pos, state);
        // `ShelfBlockEntity` is a `Container` too (`ShelfBlockEntity`):
        // its three items spill through the same path, after the stored compound
        // is current.
        crate::shelf::on_removed(self, pos, state);
        // `DecoratedPotBlockEntity` is a `ContainerSingleItem`
        // (`DecoratedPotBlockEntity`), so `BlockEntity.preRemoveSideEffects`
        // spills its one stack, rolling a pending `LootTable` first (`getTheItem` →
        // `unpackLootTable`): an untouched trial-chamber pot rolls
        // `pots/trial_chamber` when it breaks.
        crate::decorated_pot::on_removed(self, pos, state);
        if matches!(state.block().name(), "minecraft:campfire" | "minecraft:soul_campfire") {
            beichen_world::campfire::pre_remove_side_effects(self, pos);
            return;
        }
        // `PistonMovingBlockEntity.preRemoveSideEffects`
        // (`PistonMovingBlockEntity`) is `finalTick`
        // : while replacing the block its moving-piston state
        // guard is false and it only removes the old block entity.
        if state.block().name() == "minecraft:moving_piston" {
            beichen_world::piston_moving::final_tick(self, pos);
        }
        // `SculkShriekerBlockEntity.preRemoveSideEffects` (`SculkShriekerBlockEntity`):
        // a shrieker removed while SHRIEKING answers immediately.
        beichen_world::sculk_shrieker::pre_remove_side_effects(&mut self.level.world, pos, state);
        if state.block().name() == "minecraft:creaking_heart" {
            (crate::host::upcalls().creaking_heart_pre_remove)(self, pos);
        }
        // `ShulkerBoxBlockEntity.preRemoveSideEffects` (`ShulkerBoxBlockEntity`)
        // is a no-op: the contents ride the dropped item (the loot table's
        // `copy_components` copies `container`).
        if !beichen_world::shulker::is_shulker_box(state.block().name()) {
            self.drop_block_entity_contents(pos, state);
        }
        if matches!(state.block().name(), "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker") {
            crate::furnace::pop_removed_xp(self, pos);
        }
    }

    /// `Containers`: visit every slot of the
    /// removed entity (even empty slots consume offsets), split its stacks
    /// and throw the pieces without `Block.popResource`'s gamerule gate.
    fn drop_block_entity_contents(&mut self, pos: BlockPos, old: BlockState) {
        let name = old.block().name();
        let stacks = if let Some(size) = crate::chest_loot::container_size(name) {
            let Some(be) = self.level.world.block_entity(pos) else { return };
            if let Some((table, seed)) = beichen_world::items_nbt::pending_loot_table(be) {
                // The first `getItem` unpacks a pending table with no player
                // (`RandomizableContainerBlockEntity`).
                let sequence = (seed == crate::chest_loot::RANDOMIZE_SEED)
                    .then(|| self.sim.loot_tables.named_random_sequence(&table))
                    .flatten();
                let mut stream = self.take_loot_stream(sequence.as_deref());
                let game = &mut *self.game;
                let stacks = crate::chest_loot::unpack_for_drop_with_hook(
                    &self.level.world,
                    &mut stream.rng(),
                    pos,
                    size,
                    self.sim.loot_tables,
                    self.sim.enchantments,
                    self.sim.item_modifiers,
                    self.sim.predicates,
                    self.sim.weather_rain,
                    self.sim.weather_thunder,
                    self.level.world.level_dat.time_of_day,
                    |loot_table, drops| {
                        let Some(mode) = game.as_deref_mut() else {
                            return;
                        };
                        if !mode.listens().has(beichen_state::hooks::EventKind::Loot) {
                            return;
                        }
                        mode.on_loot(beichen_state::hooks::LootInfo {
                            table: loot_table,
                            killer: None,
                            tool: None,
                            killed_by_lightning: false,
                            victim_is_baby: false,
                            drops,
                        });
                    },
                );
                self.put_loot_stream(stream);
                let Some(stacks) = stacks else { return };
                stacks
            } else {
                beichen_world::items_nbt::items_from_be(be, size)
            }
        } else {
            let size = match name {
                "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => 3,
                "minecraft:brewing_stand" => 5,
                "minecraft:chiseled_bookshelf" => 6,
                _ if beichen_world::shelf::is_shelf(name) => 3,
                _ => return,
            };
            let Some(be) = self.level.world.live_block_entity_for_state(pos, old) else { return };
            beichen_world::items_nbt::items_from_be(&be, size)
        };
        for stack in stacks {
            self.drop_item_stack_at(pos, stack);
        }
    }

    /// Takes the stream a loot draw of this level uses (`LootContext.Builder.create`): the named sequence `sequence` when
    /// given, else the level random. Pair with [`LevelCtx::put_loot_stream`].
    pub fn take_loot_stream<'k>(&mut self, sequence: Option<&'k str>) -> beichen_world::access::LootStream<'k> {
        let world_seed = self.sim.world_seed;
        let level_slot = &mut self.level.world_ticks.random;
        beichen_world::random_sequences::take_loot_stream(self.random_sequences, world_seed, sequence, || {
            std::mem::replace(level_slot, mc_random::LegacyRandomSource::new(0))
        })
    }

    /// Writes back the stream [`LevelCtx::take_loot_stream`] handed out.
    pub fn put_loot_stream(&mut self, stream: beichen_world::access::LootStream<'_>) {
        let level_slot = &mut self.level.world_ticks.random;
        beichen_world::random_sequences::put_loot_stream(self.random_sequences, stream, |rng| *level_slot = rng);
    }

    /// Fire `EventKind::Loot` (`on_loot`) for a container/pot loot table
    /// unpacked inside `LevelCtx` without a `&mut ServerState`.
    pub(crate) fn container_loot_hook(&mut self, table: &str, drops: &mut Vec<ItemStack>) {
        let Some(mode) = self.game.as_deref_mut() else {
            return;
        };
        if !mode.listens().has(beichen_state::hooks::EventKind::Loot) {
            return;
        }
        let table = crate::chest_loot::canonical_loot_table(table);
        mode.on_loot(beichen_state::hooks::LootInfo {
            table: &table,
            killer: None,
            tool: None,
            killed_by_lightning: false,
            victim_is_baby: false,
            drops,
        });
    }
}



impl<'a> LevelCtx<'a> {
    #[inline]
    pub fn level(&self) -> &Level {
        self.level
    }

    #[inline]
    pub fn level_mut(&mut self) -> &mut Level {
        self.level
    }

    #[inline]
    pub fn sim(&self) -> &beichen_state::player_view::TickContext<'_> {
        &self.sim
    }

    #[inline]
    pub fn players(&self) -> &rustc_hash::FxHashMap<i32, beichen_player::Player> {
        self.players
    }

    #[inline]
    pub fn players_mut(&mut self) -> &mut rustc_hash::FxHashMap<i32, beichen_player::Player> {
        self.players
    }

    #[inline]
    pub fn knobs(&self) -> &beichen_paper::Knobs {
        self.sim.knobs
    }

    #[inline]
    pub fn spawn_ctx_parts(
        &mut self,
    ) -> (
        &mut Level,
        &beichen_state::player_view::TickContext<'_>,
        &mut i32,
        &mut EntityTracker,
    ) {
        (self.level, &self.sim, self.next_eid, self.tracker)
    }

    #[inline]
    pub fn piston_ctx_parts(
        &mut self,
    ) -> (
        &mut Level,
        &mut rustc_hash::FxHashMap<i32, beichen_player::Player>,
        &mut EntityTracker,
        &mut beichen_state::domains::EffectQueue,
    ) {
        (self.level, self.players, self.tracker, self.effects)
    }
}

/// Convert a live [`beichen_player::Player`] into a [`PlayerProbe`] on demand.
#[inline]
fn player_to_probe(p: &beichen_player::Player) -> PlayerProbe {
    PlayerProbe {
        eid: p.eid,
        pos: p.pos,
        chunk: p.chunk_pos(),
        spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
        creative: p.gamemode == beichen_player::GAMEMODE_CREATIVE,
        alive: !p.dead,
        sneaking: p.input_shift,
        open_chest: p.open_menu.as_ref().and_then(|m| match m.kind {
            beichen_menu::MenuKind::Chest { pos, pos2, .. } => {
                Some((pos, pos2.unwrap_or(pos)))
            }
            _ => None,
        }),
    }
}

/// Build a [`LevelCtx`] over level `id` by split-borrowing [`ServerState`].
///
/// Constructing a `LevelCtx` is O(1): it drains replaced container counters
/// only when `world.has_replaced_block_entities()` is true, and never builds a
/// per-call `PlayerProbe` snapshot. Probe-reading `LevelAccess` methods query
/// `self.players` live on demand.
pub fn level_ctx(state: &mut ServerState, id: LevelId) -> LevelCtx<'_> {
    if state.level(id).world.has_replaced_block_entities() {
        crate::containers::forget_replaced_container_counters(state, id);
    }
    let li = id.0 as usize;
    let (core, worlds, players, services, effects) = state.split_mut();
    let level = &mut worlds.levels[li];
    let sim = beichen_state::player_view::TickContext {
        tick_count: core.tick_count,
        game_time: level.world_ticks.game_time(),
        difficulty: core.config.difficulty.as_str(),
        simulation_distance: core.config.simulation_distance,
        knobs: knobs_of_level(&core.level_knobs, &core.knobs, id),
        gamerules: &core.gamerules,
        weather_rain: core.weather_rain,
        weather_thunder: core.weather_thunder,
        dimension_spec: level.spec,
        behaviors: &core.behaviors,
        enchantments: &core.enchantments,
        item_modifiers: &core.item_modifiers,
        predicates: &core.predicates,
        loot_tables: &core.loot_tables,
        world_seed: core.profile.world.seed,
    };
    LevelCtx {
        level,
        companion_loot: None,
        probes: None,
        sim,
        players: &mut players.players,
        next_eid: &mut core.next_eid,
        tracker: &mut players.tracker,
        game: &mut services.game,
        random_sequences: &mut core.random_sequences,
        chest_open_counts: &mut worlds.chest_open_counts,
        container_opener_states: &mut worlds.container_opener_states,
        container_rechecks: &mut worlds.container_rechecks,
        effects,
    }
}
