//! `world` interface — world reads/writes moved from
//! `modes/meetups/host.rs` (the `GameHost` world methods) plus the 0.2
//! `world.get-block`/`set-block` carry-overs. Writes take effect
//! immediately (a read after a write sees the write); `set-block`/
//! `set-blocks` spend the 0.2 per-plugin per-tick write budget at the WIT
//! boundary and answer its verdict.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::packets::play_clientbound_world as wp;

use beichen_plugin_types::host::{BorderSpec, FillOp};

use super::super::ctx::block_state_string;
use super::super::ctx::{
    ServerCtx, parse_block_state_str, stack_from_bytes, stack_to_bytes, uuid_by_any,
};
use super::level_id_for;
use super::{Api, ApiR};
use beichen_state::level::LevelId;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Cap on the block count of a `world.chiseled-shelves` box (S14): the scan
/// is O(volume) on the tick thread (see `chiseled_shelves`).
const MAX_SHELF_BOX_VOLUME: i64 = 4096;

/// Volume cap of one `world.replace-blocks` box (audit BMC-12): the scan
/// runs synchronously on the tick thread outside the guests' fuel accounting,
/// so an unbounded box stalls every player. 1,000,000 cells covers the
/// largest legitimate single caller with headroom (UHC `/meetupfill`'s plant-top
/// sweep is 201x17x201 = 686,517 cells, `plugins/lib/uhc/src/commands/roots.rs`)
/// while a scan of a capped box reads at most 1M resident states — with the
/// per-state match memo, single-digit milliseconds.
const REPLACE_BLOCKS_MAX_VOLUME: u64 = 1_000_000;

impl ApiR<'_> {
    /// `world.getBlockAt` — `World::block_state` (the `GameHost` shape:
    /// the mode is single-world).
    pub fn block_state_at(&self, pos: BlockPos) -> BlockState {
        self.server.overworld().world.block_state(pos)
    }

    /// WIT `world.get-block` — the state string, `""` for unknown worlds
    /// and unloaded columns (the API's air/unknown answer).
    pub fn block_at(&self, world: &str, pos: BlockPos) -> String {
        let Some(level) = level_id_for(self.server, world) else {
            return String::new();
        };
        let w = &self.server.level(level).world;
        let Some(lc) = w.chunks.get(&ChunkPos::new(pos.x >> 4, pos.z >> 4)) else {
            return String::new();
        };
        let state = if w.range.contains_y(pos.y) {
            lc.chunk.get_block(pos)
        } else {
            BlockState::AIR
        };
        block_state_string(state)
    }

    /// `world.getWorldBorder().getSize()`.
    pub fn world_border_size(&self, world: &str) -> f64 {
        self.get_world_border(world).size
    }

    /// `WorldBorder` read side — the full geometry
    /// (`getCenterX`/`getCenterZ`/`getSize`/`getDamageAmount`/`getDamageBuffer`/
    /// `getWarningDistance`/`getWarningTime`). `border-spec` is the same record
    /// `set-world-border` takes, so a guest can read-modify-write a field
    /// without re-deriving the rest. Each world has its own border (vanilla
    /// since 1.21.9, CraftBukkit before it); an unknown world answers the
    /// default border.
    pub fn get_world_border(&self, world: &str) -> BorderSpec {
        let default;
        let b = match level_id_for(self.server, world) {
            Some(level) => &self.server.level(level).border,
            None => {
                default = beichen_world::border::WorldBorderState::default();
                &default
            }
        };
        BorderSpec {
            center_x: b.center_x,
            center_z: b.center_z,
            size: b.size,
            damage_amount: b.damage_per_block,
            damage_buffer: b.safe_zone,
            warning_distance: b.warn_blocks,
            warning_time_ticks: b.warn_ticks,
        }
    }

    /// `VenueManager.groundAt` (`overworldGroundY`) in one level —
    /// MOTION_BLOCKING_NO_LEAVES column top (`top_solid` = first air above,
    /// like `getFirstAvailable`), walk up while feet/head are occupied,
    /// reject fluid/EMPTY floors (`ground.isLiquid() || ground.isEmpty()` →
    /// null; the empty check matters — the heightmap top can be a non-solid
    /// record like a tall-grass tuft floating over a dug-out cell). An
    /// unknown world is `None`.
    pub fn ground_at(&self, world: &str, x: i32, z: i32) -> Option<Vec3> {
        let level = level_id_for(self.server, world)?;
        let lvl = self.server.level(level);
        // Non-resident column → UNKNOWN (`None`), never a floor: callers
        // retry elsewhere (spread) or defer (lobby commit) instead of
        // planting players on the old world-top sentinel.
        let mut y = lvl.world.top_solid_opt(x, z)? - 1;
        let (min_y, max_y) = (lvl.spec.min_y, lvl.spec.max_y);
        if y <= min_y + 1 {
            return None;
        }
        // Java rejects liquid AND empty landing blocks (leaves count as solid
        // here — MOTION_BLOCKING_NO_LEAVES already excludes them from the top).
        // The floor must be re-read AFTER the walk-up: a water column's
        // heightmap entry is the lake bed (solid), the walk climbs to the
        // surface, and the pre-walk check alone would return a spot floating
        // on water — Java reads `world.getBlockAt(x, y, z)` post-loop so it
        // rejects the topmost liquid block instead.
        for _ in 0..8 {
            let feet = lvl.world.block_state(BlockPos::new(x, y + 1, z));
            let head = lvl.world.block_state(BlockPos::new(x, y + 2, z));
            let occupied = |s: BlockState| {
                let p = s.physics();
                p.blocks_motion || p.has_fluid
            };
            if !occupied(feet) && !occupied(head) {
                break;
            }
            y += 1;
            if y >= max_y {
                return None;
            }
        }
        let floor = lvl.world.block_state(BlockPos::new(x, y, z));
        if floor.physics().has_fluid || floor.is_air() {
            return None;
        }
        Some(Vec3::new(x as f64 + 0.5, y as f64 + 1.0, z as f64 + 0.5))
    }

    /// `safeSpawn` fallback in one level — column top regardless of floor
    /// kind, but still residency-gated: missing columns fall back to the fill
    /// level (62 + 1, Java `venueFillY + 1`), never the world-top sentinel.
    /// An unknown world answers the same fallback.
    pub fn safe_spawn(&self, world: &str, x: i32, z: i32) -> Vec3 {
        let y = level_id_for(self.server, world)
            .and_then(|level| self.server.level(level).world.top_solid_opt(x, z))
            .unwrap_or(62)
            .max(60)
            + 1;
        Vec3::new(x as f64 + 0.5, y as f64, z as f64 + 0.5)
    }

    /// `highestBlockYAt` in one level (world-surface heightmap — includes
    /// leaves). An unknown world answers the unloaded-column sentinel (the
    /// world top).
    pub fn highest_block_y(&self, world: &str, x: i32, z: i32) -> i32 {
        match level_id_for(self.server, world) {
            Some(level) => self.server.level(level).world.top_solid(x, z),
            None => mc_world::MIN_Y + mc_world::WORLD_HEIGHT as i32,
        }
    }

    /// `World#getTemperature` — biome base temperature at the point, in the
    /// named level.
    pub fn temperature_at(&self, world: &str, pos: BlockPos) -> f64 {
        biome_temperature(&self.biome_at(world, pos))
    }

    /// Biome registry name at a position in the named level (4×4×4 biome
    /// cell resolution — `LevelChunkSection.getBiome(>>2)`), through the
    /// level's own reader and the biome names the worldgen registry (and a
    /// datapack overlay) defines, like the natural spawner. An unknown world,
    /// an unloaded column or an absent section answers `minecraft:plains`.
    pub fn biome_at(&self, world: &str, pos: BlockPos) -> String {
        level_id_for(self.server, world)
            .and_then(|level| self.server.level(level).world.biome_at(pos))
            .and_then(mc_world::biome_name)
            .unwrap_or("minecraft:plains")
            .to_string()
    }

    /// `world.getDifficulty() == PEACEFUL` (`server.toml` difficulty).
    pub fn difficulty_is_peaceful(&self) -> bool {
        self.server.core().config.difficulty_id() == 0
    }

    /// `Bukkit.getWorlds()`: `(dimension id, folder-style name, dimension type
    /// id)` for every level, in `Server::levels` order.
    pub fn list_worlds(&self) -> Vec<(String, String, String)> {
        self.server
            .worlds().levels
            .iter()
            .map(|l| {
                let id = l.dimension.to_string();
                let name = beichen_state::world_names::world_name_of(&l.dimension);
                let dimension_type = dimension_type_name(l.dimension_type)
                    .unwrap_or_default()
                    .to_string();
                (id, name, dimension_type)
            })
            .collect()
    }

    /// `world.getSpawnLocation()` — the level's `level_dat.spawn`.
    pub fn spawn_location(&self, level: LevelId) -> BlockPos {
        self.server.level(level).world.level_dat.spawn
    }

    /// `world.getMinHeight()` and `getMaxHeight()` (the max is exclusive).
    pub fn height_range(&self, level: LevelId) -> (i32, i32) {
        let spec = &self.server.level(level).spec;
        (spec.min_y, spec.max_y)
    }

    /// `world.getTime()` — the level's day time in ticks.
    pub fn time_of_day(&self, level: LevelId) -> i64 {
        self.server.level(level).world.level_dat.time_of_day
    }

    /// `World.hasStorm`, `isThundering` and the weather durations of the
    /// level's `WeatherData`: `(storm, thundering, clear, rain, thunder)`.
    pub fn weather(&self, level: LevelId) -> (bool, bool, i32, i32, i32) {
        let w = &self.server.level(level).world.weather;
        (
            w.raining,
            w.thundering,
            w.clear_weather_time,
            w.rain_time,
            w.thunder_time,
        )
    }

    /// `World.getHighestBlockYAt(x, z, heightMap)` — the highest non-air block
    /// of the column: the heightmap's first-available row minus one. `None`
    /// when the column's chunk is not loaded.
    pub fn highest_block_with(
        &self,
        level: LevelId,
        x: i32,
        z: i32,
        heightmap: usize,
    ) -> Option<i32> {
        let chunk = self
            .server
            .level(level)
            .world
            .chunk(ChunkPos::new(x >> 4, z >> 4))?;
        let first =
            chunk.chunk.heightmaps[heightmap].first_available((x & 15) as usize, (z & 15) as usize);
        Some(first - 1)
    }

    /// `World.getGameRuleValue(name)` in string form: `"true"`/`"false"` for a
    /// boolean rule, the decimal value for an integer rule. None for an unknown
    /// world or an unknown rule. Gamerules are server-global (26.1), so the
    /// world only decides whether the answer exists.
    pub fn game_rule(&self, world: &str, name: &str) -> Option<String> {
        level_id_for(self.server, world)?;
        if !beichen_world::gamerules::is_rule(name) {
            return None;
        }
        let rules = &self.server.core().gamerules;
        Some(
            if beichen_world::gamerules::rule_type(name)
                == Some(beichen_world::gamerules::RuleType::Int)
            {
                beichen_world::gamerules::get_int(rules, name).to_string()
            } else {
                beichen_world::gamerules::get_bool(rules, name).to_string()
            },
        )
    }
}

impl Api<'_> {
    // ------------------------------------------------------------ world

    /// `Skull.setPlayerProfile` — `player_head` block + `BlockEntityData`
    /// with the `profile` compound (a `ResolvableProfile` carrying the
    /// player's UUID and skin `textures` property when known), in the named
    /// level. An unknown world is a no-op.
    pub fn set_player_head(&mut self, world: &str, pos: BlockPos, name: &str) {
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        let Some(mut state) =
            mc_data::block::Block::from_name("minecraft:player_head").map(|b| b.default_state())
        else {
            return;
        };
        // Prefer the online player's identity (UUID + `textures` property) so
        // the head renders the real skin; fall back to `usercache.json` for the
        // UUID and let the client resolve the rest from the partial profile.
        let online = super::super::ctx::player_by_any(&*self.server, name).map(|(_, p)| {
            (p.identity.uuid, p.identity.properties.clone(), p.y_rot)
        });
        let (uuid, properties, yaw) = match online {
            Some((uuid, properties, yaw)) => (Some(uuid), properties, Some(yaw)),
            None => (
                self.server.core().usercache.get_by_name(name).map(|(uuid, _)| uuid),
                Vec::new(),
                None,
            ),
        };
        // Face an online player's head using vanilla's 16-step skull rotation
        // grid (`rotation * 22.5` degrees).
        if let Some(yaw) = yaw {
            let rotation = ((yaw.rem_euclid(360.0) / 22.5).round() as i32) & 15;
            if let Some(rotated) = state.with_property("rotation", &rotation.to_string()) {
                state = rotated;
            }
        }
        self.set_block(world, pos, state);
        // `Skull.setPlayerProfile` — the chunk packet + late-joiner sync both
        // read the stored BE, not the transient broadcast.
        let profile = mc_protocol::item::ResolvableProfile {
            profile: mc_protocol::item::ProfileOrPartial::Partial(
                mc_protocol::item::PartialProfile {
                    name: (!name.is_empty()).then(|| name.to_string()),
                    id: uuid,
                    properties: properties
                        .into_iter()
                        .take(mc_protocol::item::MAX_PROFILE_PROPERTIES)
                        .collect(),
                },
            ),
            skin_patch: mc_protocol::item::PlayerSkinPatch::default(),
        };
        let mut tag = mc_nbt::Compound::new();
        tag.insert(
            "id".to_string(),
            mc_nbt::Tag::String("minecraft:skull".to_string()),
        );
        tag.insert("x".to_string(), mc_nbt::Tag::Int(pos.x));
        tag.insert("y".to_string(), mc_nbt::Tag::Int(pos.y));
        tag.insert("z".to_string(), mc_nbt::Tag::Int(pos.z));
        tag.insert("profile".to_string(), profile.to_nbt());
        self.server
            .level_mut(level)
            .world
            .set_block_entity(pos, tag.clone());
        if let Some((entity_type, tag)) = self.server.block_entity_update( level, pos, &tag) {
            self.broadcast_level(
                level,
                wp::BlockEntityData::ID,
                &wp::BlockEntityData { pos, entity_type, tag },
            );
        }
    }

    /// Chest contents for death-chest scenarios in the named level —
    /// `minecraft:chest` with `facing`/`type` properties + an `Items`
    /// block-entity list (`ChestBlockEntity.saveAdditional`). An unknown
    /// world is a no-op.
    pub fn set_chest_contents(
        &mut self,
        world: &str,
        pos: BlockPos,
        stacks: &[ItemStack],
        facing: &str,
        half: Option<&str>,
        lock: Option<uuid::Uuid>,
    ) {
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        let Some(mut state) =
            mc_data::block::Block::from_name("minecraft:chest").map(|b| b.default_state())
        else {
            return;
        };
        if let Some(s) = state.with_property("facing", facing) {
            state = s;
        }
        if let Some(h) = half {
            if let Some(s) = state.with_property("type", h) {
                state = s;
            }
        }
        self.set_block(world, pos, state);
        // Build the server-side BE first: `Items` (CompoundContainer reads
        // it on open) + `id`/`x`/`y`/`z` so `flush_chest` can rewrite it in
        // place and `Chunk::set_block` doesn't replace it on next write.
        // `Lock` is a vanilla chest-lock component (not the DnD
        // `locked_chests` map — that gates open attempts by killer uuid).
        let mut tag = mc_nbt::Compound::new();
        tag.insert(
            "id".to_string(),
            mc_nbt::Tag::String("minecraft:chest".to_string()),
        );
        tag.insert("x".to_string(), mc_nbt::Tag::Int(pos.x));
        tag.insert("y".to_string(), mc_nbt::Tag::Int(pos.y));
        tag.insert("z".to_string(), mc_nbt::Tag::Int(pos.z));
        let mut items = Vec::new();
        for (i, st) in stacks.iter().enumerate() {
            let mut c = crate::api::stack_to_nbt(st);
            c.insert("Slot".to_string(), mc_nbt::Tag::Byte(i as i8));
            items.push(mc_nbt::Tag::Compound(c));
        }
        tag.insert("Items".to_string(), mc_nbt::Tag::List(mc_nbt::List(items)));
        if let Some(owner) = lock {
            tag.insert("Lock".to_string(), mc_nbt::Tag::String(owner.to_string()));
        }
        self.server
            .level_mut(level)
            .world
            .set_block_entity(pos, tag.clone());
        // A chest has no `getUpdatePacket` (`ChestBlockEntity` does not override it), so vanilla sends no
        // block-entity packet for it: a viewer gets these items when the menu opens, not from this write.
    }

    /// Place a named loot chest (`world.place-loot-chest`): `name` is a text
    /// component (the client reads `CustomName` as one). See [`place_named_chest_on`]. `false`,
    /// with nothing written, when the world is unknown or the block cannot be placed.
    pub fn place_named_chest(
        &mut self,
        world: &str,
        pos: BlockPos,
        name: mc_protocol::text::Text,
        stacks: &[ItemStack],
        facing: &str,
    ) -> bool {
        let Some(level) = level_id_for(self.server, world) else {
            return false;
        };
        place_named_chest_on(self.server, level, pos, name, stacks, Some(facing))
    }

    /// `block.setType(state, false)` — apply + queue the client update.
    /// Returns whether the write was issued.
    pub fn set_block(&mut self, world: &str, pos: BlockPos, state: BlockState) -> bool {
        let Some(level) = level_id_for(self.server, world) else {
            return false;
        };
        self.set_block_in(level, pos, state)
    }

    #[inline]
    fn set_block_in(&mut self, level: LevelId, pos: BlockPos, state: BlockState) -> bool {
        if self.server.level_mut(level).world.set_block(pos, state) {
            self.server.forget_replaced_container_counters(level);
            self.server.queue_block_update(level, pos);
            return true;
        }
        false
    }

    /// `world.replace-blocks`: replace every block of the
    /// inclusive box whose state string is in `from` with `to`, in one native
    /// pass. Unloaded columns and unknown worlds replace nothing. The writes go
    /// through the unjournaled batch used by `apply_fill` (the fill is the
    /// cell's own furniture), and the client updates are queued per position.
    ///
    /// A box over [`REPLACE_BLOCKS_MAX_VOLUME`] cells replaces nothing and
    /// returns 0 (audit BMC-12): the scan is synchronous on the tick thread
    /// and outside fuel accounting, so its size is capped rather than paced.
    /// Inverted or overflowing corners scan nothing.
    pub fn replace_blocks(
        &mut self,
        world: &str,
        min: BlockPos,
        max: BlockPos,
        from: &[String],
        to: BlockState,
    ) -> u32 {
        let Some(level) = level_id_for(self.server, world) else {
            return 0;
        };
        // Inclusive extents in i64: an inverted corner or one outside the i32
        // range scans nothing; a volume over the cap refuses the whole call,
        // so a guest cannot stall the tick with an unbounded scan.
        let (wx, hy, lz) = (
            i64::from(max.x) - i64::from(min.x) + 1,
            i64::from(max.y) - i64::from(min.y) + 1,
            i64::from(max.z) - i64::from(min.z) + 1,
        );
        if wx <= 0 || hy <= 0 || lz <= 0 {
            return 0;
        }
        let volume = wx.saturating_mul(hy).saturating_mul(lz);
        if volume > REPLACE_BLOCKS_MAX_VOLUME as i64 {
            tracing::warn!(
                plugin = self.plugin,
                volume,
                "world.replace-blocks over the {REPLACE_BLOCKS_MAX_VOLUME}-cell cap: nothing replaced"
            );
            return 0;
        }
        // Pre-parse `from` once into a set of raw `BlockState.0` u16 IDs — eliminates all
        // `block_state_string` formatting inside the up-to-1M-cell scan — and walk chunk-by-chunk
        // so each resident chunk is looked up once instead of per block.
        let mut from_ids: rustc_hash::FxHashSet<u16> =
            rustc_hash::FxHashSet::with_capacity_and_hasher(from.len(), Default::default());
        for f in from {
            if let Some(st) = parse_block_state_str(f)
                && block_state_string(st) == *f
            {
                from_ids.insert(st.0);
            }
        }
        if from_ids.is_empty() {
            return 0;
        }
        let mut changes: Vec<(BlockPos, BlockState)> = Vec::new();
        {
            let w = &self.server.level(level).world;
            let y0 = min.y.max(w.range.min_y);
            let y1 = max.y.min(w.range.min_y + w.range.height as i32 - 1);
            if y0 <= y1 {
                let cx0 = min.x >> 4;
                let cx1 = max.x >> 4;
                let cz0 = min.z >> 4;
                let cz1 = max.z >> 4;
                for cx in cx0..=cx1 {
                    let x0 = min.x.max(cx << 4);
                    let x1 = max.x.min((cx << 4) + 15);
                    for cz in cz0..=cz1 {
                        let cp = ChunkPos::new(cx, cz);
                        let z0 = min.z.max(cz << 4);
                        let z1 = max.z.min((cz << 4) + 15);
                        if let Some(lc) = w.chunks.get(&cp) {
                            for x in x0..=x1 {
                                for z in z0..=z1 {
                                    for y in y0..=y1 {
                                        let pos = BlockPos::new(x, y, z);
                                        if from_ids.contains(&lc.chunk.get_block(pos).0) {
                                            changes.push((pos, to));
                                        }
                                    }
                                }
                            }
                        } else if !w.cold_chunks.is_empty()
                            && let Some(cold) = w.cold_chunks.get(cp)
                        {
                            for x in x0..=x1 {
                                for z in z0..=z1 {
                                    for y in y0..=y1 {
                                        let pos = BlockPos::new(x, y, z);
                                        if from_ids.contains(&cold.read_block(pos).0) {
                                            changes.push((pos, to));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if changes.is_empty() {
            return 0;
        }
        let written = changes.len() as u32;
        let changed = self
            .server
            .level_mut(level)
            .world
            .set_blocks_unjournaled(changes.into_iter());
        self.server.forget_replaced_container_counters(level);
        for pos in changed {
            self.server.queue_block_update(level, pos);
        }
        written
    }

    /// `applyFill` batch — `World::set_blocks` once per column (one chunk
    /// probe per op, light queued and settled by the tick's LIGHT_FLUSH,
    /// identical final world), then position-level client updates.
    pub fn apply_fill(&mut self, world: &str, ops: &[FillOp]) {
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        // Unjournaled: the fill is the cell's own furniture and the journal
        // restore skips it by design (`journal_restore`'s `exclude` band);
        // recording its ~240k positions per arm exhausted `MAX_ENTRIES` and
        // pushed the round's real leftovers out of the journal (staging soak
        // 2026-10-21).
        let changed = self
            .server
            .level_mut(level)
            .world
            .set_blocks_unjournaled(ops.iter().map(|op| (op.pos, op.state)));
        self.server.forget_replaced_container_counters( level);
        for pos in changed {
            self.server.queue_block_update(level, pos);
        }
    }

    /// `WorldBorder` mutation in one world — update that level's model and
    /// diff-send the granular setters (`SetBorderCenter`/`Size`/`Warning*`) to
    /// the players in it (`PlayerList` border listeners). An unknown world is a
    /// no-op.
    pub fn set_world_border(&mut self, world: &str, b: &BorderSpec) {
        let Some(spec) = plugin_border(b) else {
            return;
        };
        let b = &spec;
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        let old = std::mem::replace(
            &mut self.server.level_mut(level).border,
            beichen_world::border::WorldBorderState {
                center_x: b.center_x,
                center_z: b.center_z,
                size: b.size,
                lerp_target: b.size,
                lerp_ticks_left: 0,
                lerp_ticks_total: 0,
                lerp_from: b.size,
                previous_size: b.size,
                moving: false,
                absolute_max_size: beichen_world::border::ABSOLUTE_MAX_SIZE,
                safe_zone: b.damage_buffer,
                damage_per_block: b.damage_amount,
                // `BorderSpec.warning_time_ticks` is already ticks; vanilla's
                // `WorldBorder.warningTime` is ticks too (`WorldBorder`).
                warn_ticks: b.warning_time_ticks,
                warn_blocks: b.warning_distance,
            },
        );
        self.server.sync_border_collision( level);
        if (old.center_x - b.center_x).abs() > 1e-6 || (old.center_z - b.center_z).abs() > 1e-6 {
            self.broadcast_level(
                level,
                cbui::SetBorderCenter::ID,
                &cbui::SetBorderCenter {
                    new_center_x: b.center_x,
                    new_center_z: b.center_z,
                },
            );
        }
        // `WorldBorder.setSize` always fires `onSetSize` (`WorldBorder`), and `PlayerList` sends the size
        // (`PlayerList`) even when it is unchanged: that packet is what ends a client's lerp. So a set
        // sends it when the size changed or a lerp was running.
        if old.moving || (old.size - b.size).abs() > 1e-6 {
            self.broadcast_level(
                level,
                cbui::SetBorderSize::ID,
                &cbui::SetBorderSize { size: b.size },
            );
        }
        if old.warn_blocks != b.warning_distance {
            self.broadcast_level(
                level,
                cbui::SetBorderWarningDistance::ID,
                &cbui::SetBorderWarningDistance {
                    warning_blocks: b.warning_distance,
                },
            );
        }
        if old.warn_ticks != b.warning_time_ticks {
            self.broadcast_level(
                level,
                cbui::SetBorderWarningDelay::ID,
                &cbui::SetBorderWarningDelay {
                    warning_delay: b.warning_time_ticks,
                },
            );
        }
    }

    /// `world.setGameRule` — parse/store and immediately push live protocol/state
    /// side effects (`advance_time`, `immediate_respawn`, `limited_crafting`,
    /// `locator_bar`, `reduced_debug_info`) to connected players.
    pub fn set_gamerule(&mut self, name: &str, value: &str) {
        beichen_gameplay_world::gamerule_sync::set_gamerule(self.server, name, value);
    }

    /// `WorldBorder.setSize(target, SECONDS, seconds)` with the safe-zone
    /// buffer, in one world (the retired compiled `move_world_border`): the
    /// same split as `/worldborder set` (`WorldBorderCommand.setSize`,
    /// `WorldBorderCommand`). `seconds > 0` lerps from the current
    /// size and sends `ClientboundSetBorderLerpSize` whose `lerp_time` is in
    /// TICKS (`getLerpTime()`, `WorldBorder`); a zero or negative
    /// time is an immediate `setSize` and sends `ClientboundSetBorderSize`.
    pub fn move_world_border(
        &mut self,
        world: &str,
        target: f64,
        seconds: i64,
        damage_buffer: f64,
    ) {
        let Some((target, damage_buffer)) = plugin_border_move(target, damage_buffer) else {
            return;
        };
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        // `seconds` is an untrusted `s64`: `* 20` must not overflow, and the lerp time is an int in vanilla (`/worldborder`
        // takes a `TimeArgument`, `WorldBorderCommand`), so a larger value is capped before it reaches the
        // `i64` wire cast in `lerp_time()` (a wrapped value would be sent and saved negative).
        let lerp_ticks = (seconds.max(0) as u64).saturating_mul(20).min(i32::MAX as u64);
        let (lerp, size) = {
            let border = &mut self.server.level_mut(level).border;
            border.move_size(target, lerp_ticks);
            border.safe_zone = damage_buffer;
            (border.lerp_packet(), border.size_packet())
        };
        self.server.sync_border_collision( level);
        if lerp_ticks > 0 {
            self.broadcast_level(level, cbui::SetBorderLerpSize::ID, &lerp);
        } else {
            self.broadcast_level(level, cbui::SetBorderSize::ID, &size);
        }
    }

    /// `world.setFullTime` + `setStorm`/`setThundering` in the named level —
    /// `LevelDat` time + `GameEvent` 1/2 + 7/8 broadcasts on change. An
    /// unknown world is a no-op.
    pub fn set_time_and_weather(
        &mut self,
        world: &str,
        time: Option<i64>,
        storm: bool,
        thunder: bool,
    ) {
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        if let Some(t) = time {
            self.server.level_mut(level).world.level_dat.time_of_day = t;
        }
        // `CraftWorld#setStorm`/`setThundering` write the LEVEL's `WeatherData`;
        // the flat `Server::weather_*` flags are only a mirror the weather tick
        // refreshes, so writing them alone would be overwritten next tick.
        {
            let lvl = self.server.level_mut(level);
            lvl.world.weather.raining = storm;
            lvl.world.weather.thundering = thunder;
        }
        if self.server.core().weather_rain != storm {
            self.server.core_mut().weather_rain = storm;
            self.broadcast(
                wp::GameEvent::ID,
                &wp::GameEvent {
                    event: if storm { 1 } else { 2 },
                    param: 0.0,
                },
            );
        }
        if self.server.core().weather_thunder != thunder {
            self.server.core_mut().weather_thunder = thunder;
            self.broadcast(
                wp::GameEvent::ID,
                &wp::GameEvent {
                    event: 8,
                    param: if thunder { 1.0 } else { 0.0 },
                },
            );
        }
    }

    /// `world.setSpawnLocation` → the named level's `level_dat.spawn`
    /// (`respawn` reads it). An unknown world is a no-op.
    pub fn set_world_spawn(&mut self, world: &str, pos: BlockPos) {
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        self.server.level_mut(level).world.level_dat.spawn = pos;
    }

    /// `setStorm`, `setThundering`, `setWeatherDuration` and
    /// `setThunderDuration` on the level's `WeatherData`. The overworld also
    /// mirrors its flags and sends the weather game events, as
    /// `set_time_and_weather` does (called with no time, so the time stays).
    pub fn set_weather(
        &mut self,
        level: LevelId,
        storm: bool,
        thundering: bool,
        clear: i32,
        rain: i32,
        thunder: i32,
    ) {
        {
            let w = &mut self.server.level_mut(level).world.weather;
            w.raining = storm;
            w.thundering = thundering;
            w.clear_weather_time = clear;
            w.rain_time = rain;
            w.thunder_time = thunder;
        }
        if level == LevelId::OVERWORLD {
            self.set_time_and_weather("minecraft:overworld", None, storm, thundering);
        }
    }

    /// `world.setDifficulty` — `config.difficulty` is server-wide, so every
    /// client is sent `ChangeDifficulty` with the new value.
    pub fn set_difficulty(&mut self, name: &str) {
        self.server.core_mut().config.difficulty = name.to_string();
        let difficulty = wp::Difficulty(self.server.core().config.difficulty_id());
        self.broadcast(
            wp::ChangeDifficulty::ID,
            &wp::ChangeDifficulty {
                difficulty,
                locked: false,
            },
        );
    }

    /// `ensure_chunk` (the retired compiled adapter): pin the chunk in `level` and queue
    /// its load. The overworld pin is also recorded in `shared.pinned`, the set
    /// `extras.release-chunk` drops from.
    pub fn request_chunk_in(&mut self, level: LevelId, cx: i32, cz: i32) {
        let pos = ChunkPos::new(cx, cz);
        if level == LevelId::OVERWORLD {
            self.shared.pinned.insert(pos);
        }
        let lvl = self.server.level_mut(level);
        lvl.world.force_loaded_mode.insert(pos);
        lvl.world.request_load(pos);
    }

    /// Drops a pin taken by `request_chunk_in`: the `force_loaded_mode` entry
    /// and, for the overworld, the `shared.pinned` entry.
    pub fn release_chunk_in(&mut self, level: LevelId, cx: i32, cz: i32) {
        let pos = ChunkPos::new(cx, cz);
        if level == LevelId::OVERWORLD {
            self.shared.pinned.remove(&pos);
        }
        self.server
            .level_mut(level)
            .world
            .force_loaded_mode
            .remove(&pos);
    }

    /// `ServerLevel.levelEvent(event, pos, data)` in one world: the players
    /// within 64 blocks of `pos` (`entities::broadcast_level_event`). An
    /// unknown world is a no-op.
    pub fn level_event(&mut self, world: &str, event: i32, pos: BlockPos, data: i32) {
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        self.server.broadcast_level_event( level, event, pos, data);
    }
}

// ---------------------------------------------------------------------------
// R95 — level folder snapshots (`world.snapshot-level-files` and friends)
// ---------------------------------------------------------------------------

/// The `dimensions/<namespace>/<path>` folder of a level key a plugin may
/// touch — the folder `Server::add_level_spec` opens a runtime level in
/// (`level.rs:1494-1516`; the boot loop builds the same path, `server.rs`
/// `createLevels`), through [`super::bundle::dimension_dir`].
///
/// The three root dimensions are refused: their files are the level root's
/// (`level.dat`, `region/` — the overworld) or the server's own
/// `dimensions/minecraft/<name>` tree, never a plugin's, and
/// `Server::add_level_spec` never creates them for a plugin.
fn plugin_level_dir(world_dir: &std::path::Path, key: &str) -> Result<std::path::PathBuf, String> {
    let dim: mc_protocol::Identifier = key
        .parse()
        .map_err(|_| format!("invalid level key: {key:?}"))?;
    let id = dim.to_string();
    if matches!(
        id.as_str(),
        "minecraft:overworld" | "minecraft:the_nether" | "minecraft:the_end"
    ) {
        return Err(format!("{id} is not a plugin level"));
    }
    super::bundle::dimension_dir(world_dir, &id)
        .ok_or_else(|| format!("invalid level key: {key:?}"))
}

/// The `name` rule of the level-snapshot calls: one plain path component —
/// not empty, no `/`, no `\`, and nothing `.`/`..` can express. Every
/// `LobbyWorldService` snapshot is one folder under `snapshotsRoot()`
/// (`LobbyWorldService`), so the guest's name may only select
/// that folder.
fn valid_snapshot_name(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return false;
    }
    let mut parts = std::path::Path::new(name).components();
    matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none()
}

/// `<plugin data dir>/level-snapshots` — `LobbyWorldService.snapshotsRoot()`
/// rooted where `storage.append-file` writes.
fn level_snapshots_root(store_dir: &std::path::Path) -> std::path::PathBuf {
    store_dir.join("level-snapshots")
}

/// `ServerLevel.save` (`ServerLevel`): flush what a level owns —
/// its chunk, entity and POI writes — before its folder is copied. The same
/// sequence `/save-all flush` runs (`command/admin_cmds.rs:56-75`): the entity chunks first (so the chunk flush is a
/// FIFO barrier behind them), then the chunk writer and the POI files. The chunk saves take the scheduled ticks
/// themselves.
fn flush_level_files(server: &mut dyn beichen_state::hooks::HostOps, level: LevelId) {
    let lvl = server.level_mut(level);
    lvl.save_all_entity_chunks();
    lvl.world.save_dirty(&lvl.world_ticks);
    lvl.world.save_level_dat();
    lvl.poi.flush_all();
}

/// `LobbyWorldService.snapshotLobby`: copy the level's dimension
/// folder into `<data dir>/level-snapshots/<name>/`, file by file,
/// `session.lock` skipped. A loaded level is saved first
/// a folder with no region data is refused, and a
/// copy that fails half way removes its partial snapshot.
fn snapshot_level_files(
    server: &mut dyn beichen_state::hooks::HostOps,
    store_dir: &std::path::Path,
    key: &str,
    name: &str,
) -> Result<(), String> {
    let dir = plugin_level_dir(&server.core().config.world_dir, key)?;
    if !valid_snapshot_name(name) {
        return Err(format!("invalid snapshot name: {name:?}"));
    }
    if let Some(level) = level_id_for(server, key) {
        flush_level_files(server, level);
    }
    if !dir.is_dir() {
        return Err(format!("level folder not found: {}", dir.display()));
    }
    if !super::bundle::has_region_data(&dir) {
        return Err(format!(
            "level has no region data to snapshot: {}",
            dir.display()
        ));
    }
    let root = level_snapshots_root(store_dir);
    beichen_state::bundle::reject_symlinks_under(store_dir, std::path::Path::new("level-snapshots"))?;
    let target = root.join(name);
    if target.exists() {
        return Err(format!("snapshot already exists: {name:?}"));
    }
    std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    if let Err(e) = super::bundle::copy_tree_over(&dir, &target, Some(store_dir)) {
        super::bundle::delete_tree(&target);
        return Err(format!("could not snapshot level folder: {e}"));
    }
    Ok(())
}

/// `LobbyWorldService.listSnapshots`: the snapshot folders under
/// `<data dir>/level-snapshots`, newest first, sorted on the directory mtime
/// with the name as the tie-break (`SNAPSHOT_AGE`) and then
/// reversed.
fn list_level_snapshots(store_dir: &std::path::Path) -> Vec<(String, i64)> {
    let Ok(entries) = std::fs::read_dir(level_snapshots_root(store_dir)) else {
        return Vec::new();
    };
    let mut out: Vec<(String, i64)> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let modified_ms = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (name, modified_ms)
        })
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out.reverse();
    out
}

/// `LobbyWorldService.deleteTree` on one snapshot folder.
fn remove_level_snapshot(store_dir: &std::path::Path, name: &str) -> Result<(), String> {
    if !valid_snapshot_name(name) {
        return Err(format!("invalid snapshot name: {name:?}"));
    }
    let target = level_snapshots_root(store_dir).join(name);
    if !target.is_dir() {
        return Err(format!("no snapshot named {name:?}"));
    }
    super::bundle::delete_tree(&target);
    if target.exists() {
        return Err(format!("could not remove snapshot {name:?}"));
    }
    Ok(())
}

/// Sweep staging/backup siblings an interrupted replacement left beside
/// `dest` (see [`replace_level_dir_staged`]). Level-file calls from a
/// guest run on the tick thread, so replacements are serialised in
/// practice and a same-prefix sibling can only be crash residue.
///
/// Only delete `.backup` siblings when `remove_backups` is `true` (i.e.
/// `dest` exists on disk); if a prior swap failed after moving `dest`
/// aside, keep `.backup` intact until `dest` exists or a new swap succeeds.
fn sweep_stale_level_staging(parent: &std::path::Path, stem: &str, remove_backups: bool) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let prefix = format!(".{stem}-");
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(&prefix) {
            continue;
        }
        if name.contains(".staging") || (remove_backups && name.contains(".backup")) {
            super::bundle::delete_tree(&entry.path());
        }
    }
}

/// Coherently replace the level folder at `dest`: build the new tree in a
/// staging sibling first (a staging failure deletes it and leaves `dest`
/// untouched), then rename the previous tree aside, rename the staging
/// tree into place and delete the old tree — rolling the previous folder
/// back if the install rename fails (G04). The outcome is either exactly
/// the staged tree or exactly the previous one, never a file-by-file mix
/// and never old-only files surviving the replacement.
fn replace_level_dir_staged(
    dest: &std::path::Path,
    stage: impl FnOnce(&std::path::Path) -> Result<(), String>,
) -> Result<(), String> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    std::fs::create_dir_all(&parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let stem = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "level".to_string());
    let dest_exists = dest.symlink_metadata().is_ok();
    sweep_stale_level_staging(&parent, &stem, dest_exists);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let unique = format!("{stem}-{}-{nanos}", std::process::id());
    let staging = parent.join(format!(".{unique}.staging"));
    let backup = parent.join(format!(".{unique}.backup"));
    if staging.symlink_metadata().is_ok() || backup.symlink_metadata().is_ok() {
        return Err(format!(
            "staging path already exists beside {}; refusing to replace",
            dest.display()
        ));
    }
    if let Err(e) = stage(&staging) {
        super::bundle::delete_tree(&staging);
        return Err(format!(
            "could not stage replacement for {} (previous level folder untouched): {e}",
            dest.display()
        ));
    }
    if dest.symlink_metadata().is_ok() {
        if let Err(e) = std::fs::rename(dest, &backup) {
            super::bundle::delete_tree(&staging);
            return Err(format!(
                "could not set aside {} for replacement (previous level folder untouched): {e}",
                dest.display()
            ));
        }
        if let Err(e) = std::fs::rename(&staging, dest) {
            let rollback = std::fs::rename(&backup, dest);
            super::bundle::delete_tree(&staging);
            return Err(match rollback {
                Ok(()) => format!(
                    "could not install replacement for {} (previous level folder restored): {e}",
                    dest.display()
                ),
                Err(re) => format!(
                    "could not install replacement for {} ({e}); rollback also failed ({re}); previous level folder kept at {}",
                    dest.display(),
                    backup.display()
                ),
            });
        }
        super::bundle::delete_tree(&backup);
    } else if let Err(e) = std::fs::rename(&staging, dest) {
        super::bundle::delete_tree(&staging);
        return Err(format!(
            "could not install replacement for {}: {e}",
            dest.display()
        ));
    } else {
        // `dest` is now safely installed; sweep any `.backup` residue left by an
        // earlier interrupted swap.
        sweep_stale_level_staging(&parent, &stem, true);
    }
    Ok(())
}

/// `LobbyWorldService.restoreLobby`'s replacement: the snapshot tree
/// replaces the dimension folder coherently (staged beside it and swapped
/// by rename, previous folder rolled back on failure — G04), so a file the
/// snapshot does not hold cannot linger from the old world and a failed
/// copy cannot leave a mixed tree. Java unloads the world before the
/// replacement; here a loaded level is refused before anything is staged.
fn restore_level_files(
    server: &mut dyn beichen_state::hooks::HostOps,
    store_dir: &std::path::Path,
    key: &str,
    name: &str,
) -> Result<(), String> {
    let dir = plugin_level_dir(&server.core().config.world_dir, key)?;
    if !valid_snapshot_name(name) {
        return Err(format!("invalid snapshot name: {name:?}"));
    }
    if level_id_for(server, key).is_some() {
        return Err(format!("the level {key:?} is loaded; unload it first"));
    }
    let source = level_snapshots_root(store_dir).join(name);
    if !source.is_dir() {
        return Err(format!("no snapshot named {name:?}"));
    }
    replace_level_dir_staged(&dir, |staging| {
        super::bundle::copy_tree_over(&source, staging, Some(store_dir))
    })
    .map_err(|e| format!("could not restore level folder: {e}"))
}

/// `LobbyWorldService.resetToBundledWorld` without its game-state
/// guard: the bundle — a path inside the plugin's data directory, confined
/// like `storage.read-file` — is unpacked the way `create-level-from-bundle`
/// unpacks it into a staging tree and swapped over the dimension folder
/// through the same coherent replacement as [`restore_level_files`]
/// (G04: exactly the bundle, or exactly the previous folder). A loaded
/// level is refused before anything is staged; a bundle that is absent or
/// holds no region data (Java's `Bundled lobby archive is incomplete`) is
/// refused while staging, leaving the previous folder untouched.
fn resolve_reset_bundle_source(
    world_dir: &std::path::Path,
    store_dir: &std::path::Path,
    plugin: &str,
    bundle: &str,
) -> Result<std::path::PathBuf, String> {
    // Same candidate order as `create-level-from-bundle`, with symmetric
    // symlink checks under `<world>/<plugin>` and `<store_dir>`.
    let world_plugin_root = world_dir.join(plugin);
    let rel_bundle = std::path::Path::new(bundle);
    let rel_tree = rel_bundle.with_extension("");
    beichen_state::bundle::reject_symlinks_under(&world_plugin_root, &rel_tree)?;
    let world_tree = world_plugin_root.join(&rel_tree);
    if super::bundle::has_region_data(&world_tree) {
        Ok(world_tree)
    } else {
        beichen_state::bundle::reject_symlinks_under(store_dir, rel_bundle)?;
        Ok(store_dir.join(bundle))
    }
}

fn reset_level_files_from_bundle(
    server: &mut dyn beichen_state::hooks::HostOps,
    store_dir: &std::path::Path,
    plugin: &str,
    key: &str,
    bundle: &str,
) -> Result<(), String> {
    let dir = plugin_level_dir(&server.core().config.world_dir, key)?;
    if !super::storage::valid_store_path(bundle) {
        return Err(format!("invalid bundle path: {bundle:?}"));
    }
    if level_id_for(server, key).is_some() {
        return Err(format!("the level {key:?} is loaded; unload it first"));
    }
    let source = resolve_reset_bundle_source(
        &server.core().config.world_dir,
        store_dir,
        plugin,
        bundle,
    )?;
    replace_level_dir_staged(&dir, |staging| {
        match super::bundle::install_bundle_over(&source, staging) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "bundle {bundle:?} is missing or holds no region data"
            )),
            Err(e) => Err(e),
        }
    })
    .map_err(|e| format!("could not reset level folder: {e}"))
}

/// `LootCratesScen`'s named loot chest (`LootCratesScen.placeCrate`, `named.customName(...)`,
/// `LootCratesScen`; R68): a `minecraft:chest` at `pos` in `level` whose
/// `CustomName` is `name` as a text component (`Text::to_nbt`, the form `BlockEntity.load` reads
/// back), with `stacks` in slots 0.. (zero-length stacks leave their slot empty), sent to the
/// players within 32 blocks. `facing` sets the chest's `facing` property; `None` keeps the default
/// state. `false`, with nothing written, when the block cannot be placed. Shared by the wasm API
/// and the retired compiled UHC adapter.
pub fn place_named_chest_on(
    server: &mut dyn beichen_state::hooks::HostOps,
    level: LevelId,
    pos: BlockPos,
    name: mc_protocol::text::Text,
    stacks: &[ItemStack],
    facing: Option<&str>,
) -> bool {
    let Some(mut state) =
        mc_data::block::Block::from_name("minecraft:chest").map(|b| b.default_state())
    else {
        return false;
    };
    if let Some(facing) = facing {
        if let Some(s) = state.with_property("facing", facing) {
            state = s;
        }
    }
    if !server.level_mut(level).world.set_block(pos, state) {
        return false;
    }
    server.forget_replaced_container_counters( level);
    server.queue_block_update(level, pos);
    let mut tag = mc_nbt::Compound::new();
    tag.insert(
        "id".to_string(),
        mc_nbt::Tag::String("minecraft:chest".to_string()),
    );
    tag.insert("x".to_string(), mc_nbt::Tag::Int(pos.x));
    tag.insert("y".to_string(), mc_nbt::Tag::Int(pos.y));
    tag.insert("z".to_string(), mc_nbt::Tag::Int(pos.z));
    tag.insert("CustomName".to_string(), name.to_nbt());
    let mut items = Vec::new();
    for (i, st) in stacks.iter().enumerate() {
        let mut c = crate::api::stack_to_nbt(st);
        c.insert("Slot".to_string(), mc_nbt::Tag::Byte(i as i8));
        items.push(mc_nbt::Tag::Compound(c));
    }
    tag.insert("Items".to_string(), mc_nbt::Tag::List(mc_nbt::List(items)));
    server
        .level_mut(level)
        .world
        .set_block_entity(pos, tag.clone());
    // A named chest sends no block-entity packet: `ChestBlockEntity` overrides no `getUpdatePacket`, so
    // vanilla's chunk and block updates carry no contents. A viewer sees the items when the menu opens.
    true
}

/// Biome base temperature subset (`Biome.getBaseTemperature` — the
/// climate-rotation sampler only needs hot/cold/mild).
fn biome_temperature(name: &str) -> f64 {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    match n {
        "desert" | "badlands" | "wooded_badlands" | "eroded_badlands" | "nether_wastes"
        | "soul_sand_valley" | "crimson_forest" | "warped_forest" | "basalt_deltas" => 1.6,
        "jungle" | "bamboo_jungle" | "sparse_jungle" | "mangrove_swamp" => 0.95,
        "savanna" | "savanna_plateau" | "windswept_savanna" => 1.0,
        "warm_ocean" | "lukewarm_ocean" | "swamp" | "deep_lukewarm_ocean" => 0.8,
        "snowy_plains" | "ice_spikes" | "snowy_taiga" | "snowy_beach" | "snowy_slopes"
        | "frozen_peaks" | "jagged_peaks" | "grove" | "frozen_ocean" | "deep_frozen_ocean"
        | "frozen_river" | "cold_ocean" | "deep_cold_ocean" => 0.0,
        "taiga"
        | "old_growth_spruce_taiga"
        | "old_growth_pine_taiga"
        | "windswept_hills"
        | "windswept_gravelly_hills"
        | "windswept_forest"
        | "stony_peaks" => 0.25,
        _ => 0.6,
    }
}

/// The `minecraft:dimension_type` entry name behind a synced registry id (the
/// value `Level::dimension_type` holds).
fn dimension_type_name(id: i32) -> Option<&'static str> {
    let registry = mc_data::synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:dimension_type")?;
    registry.entries.get(usize::try_from(id).ok()?).copied()
}

/// The chunk heightmap kinds by their `Heightmap.Types` name, in the order
/// `mc_world` stores them (`HEIGHTMAP_KINDS`, `chunk.rs:14-15`).
fn heightmap_index(name: &str) -> Option<usize> {
    match name {
        "WORLD_SURFACE" => Some(0),
        "OCEAN_FLOOR" => Some(1),
        "MOTION_BLOCKING" => Some(2),
        "MOTION_BLOCKING_NO_LEAVES" => Some(3),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// WIT `world` interface
// ---------------------------------------------------------------------------

fn wit_pos(p: wt::BlockPos) -> BlockPos {
    BlockPos::new(p.x, p.y, p.z)
}

fn wit_out_block_pos(p: BlockPos) -> wt::BlockPos {
    wt::BlockPos {
        x: p.x,
        y: p.y,
        z: p.z,
    }
}

fn wit_difficulty_name(d: wt::Difficulty) -> &'static str {
    match d {
        wt::Difficulty::Peaceful => "peaceful",
        wt::Difficulty::Easy => "easy",
        wt::Difficulty::Normal => "normal",
        wt::Difficulty::Hard => "hard",
    }
}

fn wit_fill_op(op: wt::FillOp) -> Option<FillOp> {
    Some(FillOp {
        pos: wit_pos(op.pos),
        state: parse_block_state_str(&op.state)?,
    })
}

/// The generator of a level created at runtime, on the overworld seed and worldgen data
/// (`WorldCreator` with the level's generator): `void` gives `None` (`VoidChunkGenerator`, the
/// empty-chunk path), else the `preset_key` noise settings over the height band of `spec`.
fn runtime_generate(
    server: &dyn beichen_state::hooks::HostOps,
    preset_key: &str,
    spec: beichen_world::dimension::DimensionSpec,
    void: bool,
) -> Option<beichen_world::chunkgen::GenerateSpec> {
    if void {
        return None;
    }
    let seed = server.overworld().world.level_dat.seed;
    Some(beichen_world::chunkgen::GenerateSpec {
        // A plugin-created dimension has no old storage of its own.
        old_chunks: None,
        seed,
        threads: beichen_world::chunkgen::GenerateSpec::default_threads(),
        preset: beichen_state::level::preset_for(
            &preset_key
                .parse()
                .unwrap_or_else(|_| mc_protocol::Identifier::new("minecraft", "overworld")),
        ),
        level_min_y: spec.min_y,
        level_height: spec.max_y - spec.min_y,
        data: Some(server.overworld().worldgen_data.clone()),
        deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
        // A plugin-created dimension has no profile section of its own: the default budget, temp-dir spill.
        cache_budget_bytes: beichen_world::chunkgen::DEFAULT_CACHE_BUDGET_MB * 1024 * 1024,
        spill_dir: None,
        flat: None,
        worldgen_config: mc_worldgen::WorldgenConfig::vanilla(),
    })
}

impl wit::world::Host for ServerCtx {
    fn get_block(&mut self, world: wt::WorldId, pos: wt::BlockPos) -> R<wt::BlockState> {
        let api = self.api()?;
        Ok(api.r().block_at(&world, wit_pos(pos)))
    }

    fn set_block(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
        state: wt::BlockState,
    ) -> R<bool> {
        // 0.2 semantics: the bool is the per-plugin per-tick write-budget
        // verdict; unknown worlds, unloaded chunks and unparsable states
        // fail the same way.
        if !self.state.take_block_budget() {
            return Ok(false);
        }
        let Some(parsed) = parse_block_state_str(&state) else {
            return Ok(false);
        };
        let mut api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(false);
        };
        let pos = wit_pos(pos);
        if !api
            .server
            .level(level)
            .world
            .chunks
            .contains_key(&ChunkPos::new(pos.x >> 4, pos.z >> 4))
        {
            return Ok(false);
        }
        Ok(api.set_block_in(level, pos, parsed))
    }

    fn fill(&mut self, world: wt::WorldId, ops: Vec<wt::FillOp>) -> R<()> {
        let ops: Vec<FillOp> = ops.into_iter().filter_map(wit_fill_op).collect();
        beichen_plugin_host::stats::run_host_budget_exempt("world.fill", || {
            let mut api = self.api()?;
            api.apply_fill(&world, &ops);
            Ok(())
        })
    }

    fn get_blocks(
        &mut self,
        world: wt::WorldId,
        positions: Vec<wt::BlockPos>,
    ) -> R<Vec<wt::BlockState>> {
        beichen_plugin_host::stats::run_host_budget_exempt("world.get-blocks", || {
            let api = self.api()?;
            let Some(level) = level_id_for(api.server, &world) else {
                return Ok(vec![String::new(); positions.len()]);
            };
            let w = &api.server.level(level).world;
            let mut out = Vec::with_capacity(positions.len());
            let mut cached_cp: Option<(ChunkPos, Option<&beichen_world::state::LoadedChunk>)> = None;
            for p in &positions {
                let pos = wit_pos(*p);
                let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
                let lc = match cached_cp {
                    Some((prev_cp, prev_lc)) if prev_cp == cp => prev_lc,
                    _ => {
                        let fetched = w.chunks.get(&cp);
                        cached_cp = Some((cp, fetched));
                        fetched
                    }
                };
                match lc {
                    Some(lc) => {
                        let state = if w.range.contains_y(pos.y) {
                            lc.chunk.get_block(pos)
                        } else {
                            BlockState::AIR
                        };
                        out.push(block_state_string(state));
                    }
                    None => out.push(String::new()),
                }
            }
            Ok(out)
        })
    }

    fn set_blocks(
        &mut self,
        world: wt::WorldId,
        changes: Vec<(wt::BlockPos, wt::BlockState)>,
    ) -> R<u32> {
        beichen_plugin_host::stats::run_host_budget_exempt("world.set-blocks", || {
            let api = self.api()?;
            let Some(level) = level_id_for(api.server, &world) else {
                return Ok(0);
            };
            let mut written = 0u32;
            for (pos, state) in changes {
                if !api.shared.take_block_budget() {
                    break;
                }
                let Some(parsed) = parse_block_state_str(&state) else {
                    continue;
                };
                let pos = wit_pos(pos);
                let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
                let lvl = api.server.level_mut(level);
                if !lvl.world.chunks.contains_key(&cp) {
                    continue;
                }
                if lvl.world.set_block(pos, parsed) {
                    api.server.queue_block_update(level, pos);
                    written += 1;
                }
            }
            if written > 0 {
                api.server.forget_replaced_container_counters(level);
            }
            Ok(written)
        })
    }

    /// `world.replace-blocks`. The `from` and `to` states are the
    /// `get-block` strings; an unparsable `to` replaces nothing.
    fn replace_blocks(
        &mut self,
        world: wt::WorldId,
        min: wt::BlockPos,
        max: wt::BlockPos,
        from: Vec<wt::BlockState>,
        to: wt::BlockState,
    ) -> R<u32> {
        let Some(to) = parse_block_state_str(&to) else {
            return Ok(0);
        };
        beichen_plugin_host::stats::run_host_budget_exempt("world.replace-blocks", || {
            let mut api = self.api()?;
            Ok(api.replace_blocks(&world, wit_pos(min), wit_pos(max), &from, to))
        })
    }

    fn set_world_border(&mut self, world: wt::WorldId, border: wt::BorderSpec) -> R<()> {
        let mut api = self.api()?;
        api.set_world_border(
            &world,
            &BorderSpec {
                center_x: border.center_x,
                center_z: border.center_z,
                size: border.size,
                damage_amount: border.damage_amount,
                damage_buffer: border.damage_buffer,
                warning_distance: border.warning_distance,
                warning_time_ticks: border.warning_time_ticks,
            },
        );
        Ok(())
    }

    fn world_border_size(&mut self, world: wt::WorldId) -> R<f64> {
        let api = self.api()?;
        Ok(api.r().world_border_size(&world))
    }

    fn get_world_border(&mut self, world: wt::WorldId) -> R<wt::BorderSpec> {
        let _pc = beichen_plugin_host::stats::clock();
        let b = {
            let api = self.api()?;
            api.r().get_world_border(&world)
        };
        beichen_plugin_host::stats::import(&self.plugin, "get_world_border", _pc);
        Ok(wt::BorderSpec {
            center_x: b.center_x,
            center_z: b.center_z,
            size: b.size,
            damage_amount: b.damage_amount,
            damage_buffer: b.damage_buffer,
            warning_distance: b.warning_distance,
            warning_time_ticks: b.warning_time_ticks,
        })
    }

    fn set_game_rule(&mut self, _world: wt::WorldId, name: String, value: String) -> R<()> {
        // Game rules are server-global (26.1); the world argument is accepted
        // for interface symmetry and has no per-world effect.
        let mut api = self.api()?;
        api.set_gamerule(&name, &value);
        Ok(())
    }

    /// `WorldCreator.createWorld` — `Server::add_level`. `void` picks the
    /// empty-chunk path (`generate: None`) instead of the level's preset
    /// generator.
    fn create_level(&mut self, key: String, void: bool) -> R<Option<wt::WorldId>> {
        let api = self.api()?;
        let spec = beichen_world::dimension::DimensionSpec::for_dimension(&key);
        let generate = runtime_generate(api.server, &key, spec, void);
        Ok(api
            .server
            .add_level(&key, generate)
            .map(|id| api.server.level(id).dimension.to_string()))
    }

    /// `create-level-typed` — `Server::add_level_typed`: the level takes the named vanilla
    /// dimension type's spec and preset. `None` for an unknown type (no level is made).
    fn create_level_typed(
        &mut self,
        key: String,
        dimension_type: String,
        void: bool,
    ) -> R<Option<wt::WorldId>> {
        let api = self.api()?;
        let Some(spec) =
            beichen_world::dimension::DimensionSpec::for_dimension_type(&dimension_type)
        else {
            return Ok(None);
        };
        let generate = runtime_generate(api.server, &dimension_type, spec, void);
        Ok(api
            .server
            .add_level_typed(&key, &dimension_type, generate)
            .map(|id| api.server.level(id).dimension.to_string()))
    }

    /// A void level of `dimension_type` with the ender-dragon
    /// fight suppressed (`bundle::create_level_without_dragon_fight`), the
    /// guest `ensure_lobby_level`'s no-stadium branch.
    fn create_void_level(&mut self, key: String, dimension_type: String) -> R<Option<wt::WorldId>> {
        let api = self.api()?;
        Ok(
            super::bundle::create_level_without_dragon_fight(api.server, &key, &dimension_type)
                .map(|id| api.server.level(id).dimension.to_string()),
        )
    }

    /// `create-level-from-bundle` (R76) — Java's
    /// `LobbyWorldService.installBundledWorld` then
    /// `createWorld`: the ZIP in the plugin's data directory is unpacked into
    /// `<world>/dimensions/<namespace>/<path>` (a legacy top-level `DIM1/` is
    /// stripped, the level-root metadata skipped) and the level is created as the
    /// named vanilla type with the ender-dragon fight suppressed. A folder that
    /// already holds region data skips the unpack, so a second call after a
    /// restart costs nothing. None when the bundle name escapes the data
    /// directory, the file is absent or unreadable, holds no region data, the type
    /// is unknown, or the key is in use / invalid.
    fn create_level_from_bundle(
        &mut self,
        key: String,
        bundle: String,
        dimension_type: String,
    ) -> R<Option<wt::WorldId>> {
        let api = self.api()?;
        let Ok(dir) = plugin_level_dir(&api.server.core().config.world_dir, &key) else {
            return Ok(None);
        };
        if !super::bundle::has_region_data(&dir) {
            // A deployed `<world>/<plugin>/` bundle can be reused without
            // copying it into the plugin's data directory.
            if !super::storage::valid_store_path(&bundle) {
                return Ok(None);
            }
            if beichen_state::bundle::reject_symlinks_under(
                &api.shared.store_dir,
                std::path::Path::new(&bundle),
            )
            .is_err()
            {
                return Ok(None);
            }
            // Prefer the deployed tree, then the plugin copy, then the archive.
            let world_plugin_root = api.server.core().config.world_dir.join(api.plugin);
            let rel_bundle = std::path::Path::new(&bundle);
            let rel_tree = rel_bundle.with_extension("");
            if beichen_state::bundle::reject_symlinks_under(&world_plugin_root, &rel_tree).is_err()
                || beichen_state::bundle::reject_symlinks_under(&world_plugin_root, rel_bundle)
                    .is_err()
            {
                return Ok(None);
            }
            let world_copy = world_plugin_root.join(rel_bundle);
            let world_tree = world_plugin_root.join(&rel_tree);
            let in_plugin = api.shared.store_file(&bundle);
            let entry = if super::bundle::has_region_data(&world_tree) {
                world_tree
            } else if in_plugin.exists() {
                in_plugin
            } else {
                world_copy
            };
            if super::bundle::install_bundle(&entry, &dir) != Ok(true) {
                return Ok(None);
            }
        }
        Ok(
            super::bundle::create_level_without_dragon_fight(api.server, &key, &dimension_type)
                .map(|id| api.server.level(id).dimension.to_string()),
        )
    }

    /// `remove_level` applies only evacuations from this level, leaving unrelated queued moves alone.
    fn unload_level(&mut self, world: wt::WorldId) -> R<bool> {
        let api = self.api()?;
        let Some(id) = api.server.level_by_dimension(&world) else {
            return Ok(false);
        };
        Ok(api.server.remove_level(id))
    }

    fn set_time_and_weather(
        &mut self,
        world: wt::WorldId,
        time: Option<i64>,
        storm: bool,
        thunder: bool,
    ) -> R<()> {
        let mut api = self.api()?;
        api.set_time_and_weather(&world, time, storm, thunder);
        Ok(())
    }

    fn ground_at(&mut self, world: wt::WorldId, x: i32, z: i32) -> R<Option<wt::Vec3>> {
        let api = self.api()?;
        Ok(api.r().ground_at(&world, x, z).map(|v| wt::Vec3 {
            x: v.x,
            y: v.y,
            z: v.z,
        }))
    }

    fn safe_spawn(&mut self, world: wt::WorldId, x: i32, z: i32) -> R<wt::Vec3> {
        let api = self.api()?;
        let v = api.r().safe_spawn(&world, x, z);
        Ok(wt::Vec3 {
            x: v.x,
            y: v.y,
            z: v.z,
        })
    }

    fn highest_block_y(&mut self, world: wt::WorldId, x: i32, z: i32) -> R<i32> {
        let api = self.api()?;
        Ok(api.r().highest_block_y(&world, x, z))
    }

    fn get_temperature(&mut self, world: wt::WorldId, pos: wt::BlockPos) -> R<f64> {
        let api = self.api()?;
        Ok(api.r().temperature_at(&world, wit_pos(pos)))
    }

    fn biome_at(&mut self, world: wt::WorldId, pos: wt::BlockPos) -> R<String> {
        let api = self.api()?;
        Ok(api.r().biome_at(&world, wit_pos(pos)))
    }

    fn set_spawn_location(&mut self, world: wt::WorldId, pos: wt::BlockPos) -> R<()> {
        let mut api = self.api()?;
        api.set_world_spawn(&world, wit_pos(pos));
        Ok(())
    }

    fn difficulty_is_peaceful(&mut self, _world: wt::WorldId) -> R<bool> {
        // Difficulty is server-global (`server.toml`); the world argument is
        // accepted for interface symmetry and has no per-world effect.
        let api = self.api()?;
        Ok(api.r().difficulty_is_peaceful())
    }

    fn set_player_head(&mut self, world: wt::WorldId, pos: wt::BlockPos, name: String) -> R<()> {
        let mut api = self.api()?;
        api.set_player_head(&world, wit_pos(pos), &name);
        Ok(())
    }

    fn set_chest_contents(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
        stacks: Vec<wt::ItemStack>,
        facing: String,
        half: Option<String>,
        lock: Option<wt::PlayerId>,
    ) -> R<()> {
        let mut api = self.api()?;
        let lock = lock.as_deref().and_then(|l| uuid_by_any(api.server, l));
        let stacks: Vec<ItemStack> = stacks.iter().filter_map(|b| stack_from_bytes(b)).collect();
        api.set_chest_contents(
            &world,
            wit_pos(pos),
            &stacks,
            &facing,
            half.as_deref(),
            lock,
        );
        Ok(())
    }

    fn set_chest_named(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
        name: wt::Text,
        stacks: Vec<wt::ItemStack>,
        facing: String,
    ) -> R<bool> {
        use super::super::ctx::json_text;
        let mut api = self.api()?;
        // An empty stack keeps its slot: the chest's `Items` list is indexed by slot.
        let stacks: Vec<ItemStack> = stacks
            .iter()
            .map(|b| stack_from_bytes(b).unwrap_or_else(beichen_player::entity::living::empty_stack))
            .collect();
        Ok(api.place_named_chest(&world, wit_pos(pos), json_text(&name), &stacks, &facing))
    }

    fn list_worlds(&mut self) -> R<Vec<wt::WorldInfo>> {
        let api = self.api()?;
        Ok(api
            .r()
            .list_worlds()
            .into_iter()
            .map(|(id, name, dimension_type)| wt::WorldInfo {
                id,
                name,
                dimension_type,
            })
            .collect())
    }

    fn spawn_location(&mut self, world: wt::WorldId) -> R<Option<wt::BlockPos>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        Ok(Some(wit_out_block_pos(api.r().spawn_location(level))))
    }

    fn height_range(&mut self, world: wt::WorldId) -> R<Option<(i32, i32)>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        Ok(Some(api.r().height_range(level)))
    }

    fn get_time(&mut self, world: wt::WorldId) -> R<Option<i64>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        Ok(Some(api.r().time_of_day(level)))
    }

    fn get_weather(&mut self, world: wt::WorldId) -> R<Option<wt::WeatherState>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let (storm, thundering, clear_duration, rain_duration, thunder_duration) =
            api.r().weather(level);
        Ok(Some(wt::WeatherState {
            storm,
            thundering,
            clear_duration,
            rain_duration,
            thunder_duration,
        }))
    }

    fn set_weather(&mut self, world: wt::WorldId, weather: wt::WeatherState) -> R<()> {
        let mut api = self.api()?;
        if let Some(level) = level_id_for(api.server, &world) {
            api.set_weather(
                level,
                weather.storm,
                weather.thundering,
                weather.clear_duration,
                weather.rain_duration,
                weather.thunder_duration,
            );
        }
        Ok(())
    }

    fn set_difficulty(&mut self, world: wt::WorldId, difficulty: wt::Difficulty) -> R<()> {
        let mut api = self.api()?;
        if level_id_for(api.server, &world).is_some() {
            api.set_difficulty(wit_difficulty_name(difficulty));
        }
        Ok(())
    }

    fn highest_block_y_with(
        &mut self,
        world: wt::WorldId,
        x: i32,
        z: i32,
        heightmap: String,
    ) -> R<Option<i32>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let Some(index) = heightmap_index(&heightmap) else {
            return Ok(None);
        };
        Ok(api.r().highest_block_with(level, x, z, index))
    }

    fn request_chunk_in(&mut self, world: wt::WorldId, cx: i32, cz: i32) -> R<()> {
        let mut api = self.api()?;
        if let Some(level) = level_id_for(api.server, &world) {
            api.request_chunk_in(level, cx, cz);
        }
        Ok(())
    }

    fn release_chunk_in(&mut self, world: wt::WorldId, cx: i32, cz: i32) -> R<()> {
        let mut api = self.api()?;
        if let Some(level) = level_id_for(api.server, &world) {
            api.release_chunk_in(level, cx, cz);
        }
        Ok(())
    }

    fn move_world_border(
        &mut self,
        world: wt::WorldId,
        target_size: f64,
        seconds: i64,
        damage_buffer: f64,
    ) -> R<()> {
        let mut api = self.api()?;
        api.move_world_border(&world, target_size, seconds, damage_buffer);
        Ok(())
    }

    fn get_game_rule(&mut self, world: wt::WorldId, name: String) -> R<Option<String>> {
        let api = self.api()?;
        Ok(api.r().game_rule(&world, &name))
    }

    fn level_event(
        &mut self,
        world: wt::WorldId,
        event: i32,
        pos: wt::BlockPos,
        data: i32,
    ) -> R<()> {
        let mut api = self.api()?;
        api.level_event(&world, event, wit_pos(pos), data);
        Ok(())
    }

    /// R95 — `LobbyWorldService.snapshotLobby` over the level's
    /// dimension folder, then the plugin's data directory.
    fn snapshot_level_files(&mut self, key: String, name: String) -> R<Result<(), String>> {
        let api = self.api()?;
        let store_dir = api.shared.store_dir.clone();
        Ok(snapshot_level_files(api.server, &store_dir, &key, &name))
    }

    /// R95 — `LobbyWorldService.listSnapshots`, newest first.
    fn list_level_snapshots(&mut self) -> R<Vec<wit::world::LevelSnapshot>> {
        let api = self.api()?;
        Ok(list_level_snapshots(&api.shared.store_dir)
            .into_iter()
            .map(|(name, modified_ms)| wit::world::LevelSnapshot { name, modified_ms })
            .collect())
    }

    fn remove_level_snapshot(&mut self, name: String) -> R<Result<(), String>> {
        let api = self.api()?;
        Ok(remove_level_snapshot(&api.shared.store_dir, &name))
    }

    /// R95 — the snapshot copied back over the dimension folder
    /// (`restoreLobby`); a loaded level is refused.
    fn restore_level_files(&mut self, key: String, name: String) -> R<Result<(), String>> {
        let api = self.api()?;
        let store_dir = api.shared.store_dir.clone();
        Ok(restore_level_files(api.server, &store_dir, &key, &name))
    }

    /// R95 — the bundle unpacked over the dimension folder
    /// (`resetToBundledWorld`); a loaded level is refused.
    fn reset_level_files_from_bundle(
        &mut self,
        key: String,
        bundle: String,
    ) -> R<Result<(), String>> {
        let api = self.api()?;
        let store_dir = api.shared.store_dir.clone();
        Ok(reset_level_files_from_bundle(
            api.server, &store_dir, api.plugin, &key, &bundle,
        ))
    }

    /// Shelf scan across chiseled bookshelves in a region
    ///  over the compiled adapter's `library_shelves_in`
    /// (the retired compiled adapter): every chiseled
    /// bookshelf with a block entity inside the box, in x/y/z order. A chunk of
    /// the box that is not resident answers `Err("not-resident")` so the caller
    /// pins it and retries (`ShelfError::NotResident`).
    fn chiseled_shelves(
        &mut self,
        world: wt::WorldId,
        min: wt::BlockPos,
        max: wt::BlockPos,
    ) -> R<Result<Vec<wt::BlockPos>, String>> {
        let api = self.api()?;
        let Some(lid) = super::level_id_for(api.server, &world) else {
            return Ok(Err(format!("unknown world {world:?}")));
        };
        let (min, max) = (wit_pos(min), wit_pos(max));
        // S14: the scan is O(volume) on the tick thread and host imports
        // pause guest CPU accounting, so a guest-chosen box is bounded. The
        // library box is 11 x 3 x 15 = 495 blocks (`LobbyLibraryService`
        // ); 4096 leaves headroom for any real layout.
        if min.x > max.x || min.y > max.y || min.z > max.z {
            return Ok(Ok(Vec::new()));
        }
        let span = |lo: i32, hi: i32| (i64::from(hi) - i64::from(lo) + 1).max(0);
        let volume = span(min.x, max.x)
            .saturating_mul(span(min.y, max.y))
            .saturating_mul(span(min.z, max.z));
        if volume > MAX_SHELF_BOX_VOLUME {
            return Ok(Err(format!("box volume {volume} exceeds {MAX_SHELF_BOX_VOLUME}")));
        }
        let level = api.server.level(lid);
        for cx in (min.x >> 4)..=(max.x >> 4) {
            for cz in (min.z >> 4)..=(max.z >> 4) {
                if level
                    .world
                    .chunk(mc_data::math::ChunkPos::new(cx, cz))
                    .is_none()
                {
                    return Ok(Err("not-resident".to_string()));
                }
            }
        }
        let mut shelves = Vec::new();
        for x in min.x..=max.x {
            for y in min.y..=max.y {
                for z in min.z..=max.z {
                    let pos = BlockPos::new(x, y, z);
                    let is_shelf = level.world.block_state(pos).block().name() == "minecraft:chiseled_bookshelf"
                        && level.world.chiseled_bookshelf(pos).is_some();
                    if is_shelf {
                        shelves.push(wit_out_block_pos(pos));
                    }
                }
            }
        }
        Ok(Ok(shelves))
    }

    /// The six slots of the shelf at `pos`
    /// (`chiseled_bookshelf(pos).slot_items()`), `None` when there is no shelf.
    fn chiseled_shelf_slots(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
    ) -> R<Option<Vec<Vec<u8>>>> {
        let api = self.api()?;
        let Some(lid) = super::level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let Some(shelf) = api.server.level(lid).world.chiseled_bookshelf(wit_pos(pos)) else {
            return Ok(None);
        };
        let items = shelf.slot_items();
        Ok(Some(
            (0..beichen_world::chiseled_bookshelf::MAX_BOOKS_IN_STORAGE)
                .map(|slot| stack_to_bytes(&items[slot]))
                .collect(),
        ))
    }

    /// `ChiseledBookShelfBlockEntity.setItem`/`removeItem` plus
    /// the flags, the same hand-off the retired compiled `library_shelf_set` makes
    /// (the retired compiled adapter).
    fn chiseled_shelf_set(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
        slot: u32,
        stack: Vec<u8>,
    ) -> R<bool> {
        let api = self.api()?;
        if slot as usize >= beichen_world::chiseled_bookshelf::MAX_BOOKS_IN_STORAGE {
            return Ok(false);
        }
        let Some(lid) = super::level_id_for(api.server, &world) else {
            return Ok(false);
        };
        let pos = wit_pos(pos);
        if api
            .server
            .level(lid)
            .world
            .chiseled_bookshelf(pos)
            .is_none()
        {
            return Ok(false);
        }
        let stack = stack_from_bytes(&stack).unwrap_or_else(|| ItemStack {
            item: mc_data::item::Item::AIR,
            count: 0,
            patch: Default::default(),
        });
        Ok(api.server.chiseled_shelf_set(lid, pos, slot as usize, stack))
    }
}

/// `WorldBorder.MAX_SIZE` (`WorldBorder`), the bound `/worldborder set|add` enforces (`WorldBorderCommand`).
const BORDER_MAX_SIZE: f64 = 59_999_968.0;
/// `WorldBorder.MAX_CENTER_COORDINATE` (`WorldBorder`), the bound of the saved center codec and of `/worldborder center`.
const BORDER_MAX_CENTER: f64 = 29_999_984.0;

/// The border a plugin asks for, as the engine takes it. `None` (the call is refused, the border untouched) when any
/// value is NaN or infinite: a NaN size makes `bounds()` NaN, so every `is_within` is false, block break and use are refused
/// in the whole world, and the NaN is broadcast and saved. A finite value is clamped to what the commands accept: the size
/// to `[1, MAX_SIZE]` (`/worldborder set` fails `.small` / `.big`, and a size under 1 leaves `min > max`), the center to
/// `±MAX_CENTER_COORDINATE`, the damage fields to `[0, f32::MAX]` (`Float min 0`).
fn plugin_border(b: &BorderSpec) -> Option<BorderSpec> {
    let finite = [b.center_x, b.center_z, b.size, b.damage_amount, b.damage_buffer].iter().all(|v| v.is_finite());
    finite.then(|| BorderSpec {
        center_x: b.center_x.clamp(-BORDER_MAX_CENTER, BORDER_MAX_CENTER),
        center_z: b.center_z.clamp(-BORDER_MAX_CENTER, BORDER_MAX_CENTER),
        size: b.size.clamp(1.0, BORDER_MAX_SIZE),
        damage_amount: b.damage_amount.clamp(0.0, f64::from(f32::MAX)),
        damage_buffer: b.damage_buffer.clamp(0.0, f64::from(f32::MAX)),
        ..*b
    })
}

/// `(target size, damage buffer)` of `move-world-border`, with [`plugin_border`]'s rules.
fn plugin_border_move(target: f64, damage_buffer: f64) -> Option<(f64, f64)> {
    (target.is_finite() && damage_buffer.is_finite())
        .then(|| (target.clamp(1.0, BORDER_MAX_SIZE), damage_buffer.clamp(0.0, f64::from(f32::MAX))))
}

#[cfg(test)]
mod border_float_tests {
    use super::*;

    fn spec() -> BorderSpec {
        BorderSpec {
            center_x: 0.0,
            center_z: 0.0,
            size: 200.0,
            damage_amount: 0.2,
            damage_buffer: 5.0,
            warning_distance: 5,
            warning_time_ticks: 300,
        }
    }

    #[test]
    fn a_non_finite_border_value_is_refused() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(plugin_border_move(bad, 5.0).is_none(), "{bad}");
            assert!(plugin_border_move(100.0, bad).is_none(), "{bad}");
            for field in 0..5 {
                let mut b = spec();
                match field {
                    0 => b.size = bad,
                    1 => b.center_x = bad,
                    2 => b.center_z = bad,
                    3 => b.damage_amount = bad,
                    _ => b.damage_buffer = bad,
                }
                assert!(plugin_border(&b).is_none(), "{bad} in field {field}");
            }
        }
    }

    #[test]
    fn a_finite_border_is_clamped_to_the_command_ranges() {
        assert_eq!(plugin_border_move(0.0, -1.0), Some((1.0, 0.0)));
        assert_eq!(plugin_border_move(1.0e300, 1.0e300), Some((BORDER_MAX_SIZE, f64::from(f32::MAX))));
        assert_eq!(plugin_border_move(200.0, 5.0), Some((200.0, 5.0)));
        let mut b = spec();
        b.size = -10.0;
        b.center_x = 1.0e12;
        b.damage_amount = -0.5;
        let c = plugin_border(&b).expect("finite");
        assert_eq!((c.size, c.center_x, c.damage_amount), (1.0, BORDER_MAX_CENTER, 0.0));
        assert_eq!((c.warning_distance, c.warning_time_ticks), (5, 300));
    }
}

#[cfg(test)]
mod level_replace_tests {
    use super::*;

    fn temp_base(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "beichen-level-replace-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base).expect("temp base");
        base
    }

    fn write(path: &std::path::Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, text).expect("write");
    }

    fn files_under(root: &std::path::Path) -> Vec<String> {
        fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .expect("read dir")
                .filter_map(|e| e.ok())
                .collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, base, out);
                } else {
                    out.push(
                        path.strip_prefix(base)
                            .expect("under base")
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        let mut out = Vec::new();
        if root.is_dir() {
            walk(root, root, &mut out);
        }
        out
    }

    fn staging_leftovers(parent: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(parent)
            .expect("parent")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".staging") || n.contains(".backup"))
            .collect()
    }

    /// G04: the staged swap installs exactly the staged tree — a region
    /// file the replacement does not hold cannot linger from the old world.
    #[test]
    fn staged_replace_installs_exactly_the_staged_tree() {
        let base = temp_base("ok");
        let dest = base.join("uhcmundo_lobby");
        write(&dest.join("region/r.0.0.mca"), "old-region");
        write(&dest.join("region/r.9.9.mca"), "old-only-region");
        write(&dest.join("level.dat"), "old-dat");

        replace_level_dir_staged(&dest, |staging| {
            write(&staging.join("region/r.0.0.mca"), "new-region");
            write(&staging.join("level.dat"), "new-dat");
            Ok(())
        })
        .expect("staged replace");

        assert_eq!(files_under(&dest), vec!["level.dat", "region/r.0.0.mca"]);
        assert_eq!(
            std::fs::read_to_string(dest.join("region/r.0.0.mca")).expect("read"),
            "new-region"
        );
        assert!(
            staging_leftovers(&base).is_empty(),
            "no staging siblings left: {:?}",
            staging_leftovers(&base)
        );
        super::super::bundle::delete_tree(&base);
    }

    /// G04: a staging failure leaves the previous folder byte-for-byte
    /// intact (never a mixed tree) and says so.
    #[test]
    fn staged_replace_failure_leaves_the_previous_folder_intact() {
        let base = temp_base("fail");
        let dest = base.join("uhcmundo_lobby");
        write(&dest.join("region/r.0.0.mca"), "old-region");
        write(&dest.join("level.dat"), "old-dat");

        let err = replace_level_dir_staged(&dest, |staging| {
            write(&staging.join("level.dat"), "partial-dat");
            Err("simulated copy failure".to_string())
        })
        .expect_err("staging must fail");
        assert!(err.contains("untouched"), "truthful status: {err}");
        assert_eq!(files_under(&dest), vec!["level.dat", "region/r.0.0.mca"]);
        assert_eq!(
            std::fs::read_to_string(dest.join("level.dat")).expect("read"),
            "old-dat"
        );
        assert!(staging_leftovers(&base).is_empty());
        super::super::bundle::delete_tree(&base);
    }

    /// A replacement into a folder that does not exist yet installs the
    /// staged tree (restore onto a never-created lobby dimension).
    #[test]
    fn staged_replace_into_a_missing_folder_installs_it() {
        let base = temp_base("missing");
        let dest = base.join("uhcmundo_lobby");
        replace_level_dir_staged(&dest, |staging| {
            write(&staging.join("level.dat"), "fresh-dat");
            Ok(())
        })
        .expect("install into missing dest");
        assert_eq!(files_under(&dest), vec!["level.dat"]);
        super::super::bundle::delete_tree(&base);
    }

    /// When `dest` does not exist yet (e.g. a previous swap failed after moving
    /// `dest` aside), `sweep_stale_level_staging` must NOT delete `.backup`
    /// while staging can still fail; once a replacement succeeds, stale
    /// `.backup` siblings are cleaned up.
    #[test]
    fn stale_backup_is_preserved_while_dest_is_missing_until_swap_succeeds() {
        let base = temp_base("backup-preserve");
        let dest = base.join("uhcmundo_lobby");
        let old_backup = base.join(".uhcmundo_lobby-999-1.backup");
        let old_staging = base.join(".uhcmundo_lobby-999-1.staging");
        write(&old_backup.join("level.dat"), "preserved-backup");
        write(&old_staging.join("level.dat"), "stale-staging");

        // Staging fails while `dest` is absent: `.staging` is swept, `.backup` stays!
        let err = replace_level_dir_staged(&dest, |_staging| Err("bad bundle".to_string()))
            .expect_err("staging must fail");
        assert!(err.contains("bad bundle"));
        assert!(!dest.exists(), "dest still absent");
        assert!(!old_staging.exists(), "stale staging is swept");
        assert_eq!(
            std::fs::read_to_string(old_backup.join("level.dat")).expect("backup kept"),
            "preserved-backup"
        );

        // Once a subsequent replacement succeeds into `dest`, `.backup` is swept.
        replace_level_dir_staged(&dest, |staging| {
            write(&staging.join("level.dat"), "recovered-dat");
            Ok(())
        })
        .expect("install replacement");
        assert_eq!(
            std::fs::read_to_string(dest.join("level.dat")).expect("new dest"),
            "recovered-dat"
        );
        assert!(
            staging_leftovers(&base).is_empty(),
            "backup cleaned up once dest exists: {:?}",
            staging_leftovers(&base)
        );
        super::super::bundle::delete_tree(&base);
    }

    #[cfg(unix)]
    #[test]
    fn reset_bundle_source_rejects_symlinks_under_world_plugin_dir() {
        use std::os::unix::fs::symlink;

        let base = temp_base("world-tree-symlink");
        let world_dir = base.join("world");
        let store_dir = base.join("store");
        let outside = base.join("outside-tree");
        write(&outside.join("region/r.0.0.mca"), "secret");
        std::fs::create_dir_all(world_dir.join("myplug")).expect("mkdir plugin world dir");
        std::fs::create_dir_all(&store_dir).expect("mkdir store dir");
        symlink(&outside, world_dir.join("myplug/lobby")).expect("create symlink");

        let err = resolve_reset_bundle_source(&world_dir, &store_dir, "myplug", "lobby.zip")
            .expect_err("symlink under world_dir/<plugin> must be refused");
        assert!(err.contains("symlink"), "unexpected error: {err}");
        super::super::bundle::delete_tree(&base);
    }
}
