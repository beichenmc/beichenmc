//! `beichenmc:arena@0.1.0` host implementation: copy-on-write chunk/region
//! snapshots, Sponge `.schem` template baking, multi-arena stamping, and
//! PvE/custom-kit helpers.

use beichen_player::entity::living::MobVariant;
use beichen_plugin_host::arena::beichenmc::arena::arena as arena_wit;
use beichen_world::snapshot::{RestoreReport, SnapshotEntity};
use mc_data::item::Item;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;
use mc_rules::effects::{MobEffect, MobEffectInstance};
use mc_world::chunk::HeightRange;
use mc_world::schematic::Schematic;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use beichen_player::entity::nbt::{entity_to_nbt, uuid_tag, vec3_tag};
use beichen_player::entity::store::EntData;
use beichen_state::level::LevelId;
use crate::ctx::uuid_by_any;
use beichen_state::hooks::HostOps;

use super::super::ctx::ServerCtx;
use super::Api;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Resolve a world id (`"minecraft:overworld"`, `"world"`, `"pve_nether"`, etc.) to a loaded `LevelId`.
fn resolve_level(server: &dyn HostOps, key: &str) -> Option<LevelId> {
    let lower = key.trim().to_ascii_lowercase();
    let normalized = if lower.contains(':') {
        lower.clone()
    } else {
        match lower.as_str() {
            "world" | "overworld" => "minecraft:overworld".to_string(),
            "world_nether" | "nether" | "the_nether" => "minecraft:the_nether".to_string(),
            "world_the_end" | "end" | "the_end" => "minecraft:the_end".to_string(),
            _ => format!("minecraft:{lower}"),
        }
    };
    server.worlds().levels.iter().find_map(|l| {
        if l.dimension_name == key || l.dimension_name == normalized {
            Some(l.id)
        } else {
            None
        }
    })
}

/// Force `PersistenceRequired = true` on a restored schematic/blueprint entity
/// tag (and any nested `Passengers`) so pre-warmed CoW arena mobs (e.g. Bastion
/// piglins/brutes) never despawn while waiting for a player. Non-mob entities
/// ignore `PersistenceRequired` during NBT decode.
pub(crate) fn force_arena_entity_persistence(tag: &mut Compound) {
    tag.put_bool("PersistenceRequired", true);
    if let Some(Tag::List(passengers)) = tag.get_mut("Passengers") {
        for p in &mut passengers.0 {
            if let Tag::Compound(ptag) = p {
                force_arena_entity_persistence(ptag);
            }
        }
    }
}

/// Items disallowed in custom kits (`4.25.1-B` `CreativeItems`: Operator
/// Utilities tab, hidden/unobtainable items, and `ender_chest` so duelists
/// cannot stash duel kit items into their real ender chest). `MH-007`: keep
/// the 19 vanilla creative-menu items Java allows (spawner, trial_spawner,
/// vault, bundle, player_head, farmland, dirt_path, budding_amethyst,
/// chorus_plant, frogspawn, reinforced_deepslate, and the 7 infested_* blocks).
const BLOCKED_CREATIVE_ITEMS: &[&str] = &[
    "minecraft:air",
    "minecraft:barrier",
    "minecraft:light",
    "minecraft:command_block",
    "minecraft:chain_command_block",
    "minecraft:repeating_command_block",
    "minecraft:command_block_minecart",
    "minecraft:structure_block",
    "minecraft:structure_void",
    "minecraft:jigsaw",
    "minecraft:test_block",
    "minecraft:test_instance_block",
    "minecraft:debug_stick",
    "minecraft:knowledge_book",
    "minecraft:petrified_oak_slab",
    "minecraft:ender_chest",
];

/// Whether `name` is an allowed vanilla creative-menu item for custom kits
/// (matches 4.25.1-B `CreativeItems`: non-operator vanilla creative items,
/// blocking operator utilities, hidden items, and `ender_chest`).
pub fn is_allowed_creative_menu_item(name: &str) -> bool {
    let full = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    if BLOCKED_CREATIVE_ITEMS.contains(&full.as_str()) {
        return false;
    }
    Item::from_name(&full).is_some()
}

impl Api<'_> {
    pub fn snapshot_region(
        &mut self,
        world_key: &str,
        min: BlockPos,
        max: BlockPos,
        include_entities: bool,
    ) -> Result<u64, String> {
        let lid = resolve_level(self.server, world_key)
            .ok_or_else(|| format!("unknown world {world_key:?}"))?;

        let min_x = min.x.min(max.x);
        let max_x = min.x.max(max.x);
        let min_y = min.y.min(max.y);
        let max_y = min.y.max(max.y);
        let min_z = min.z.min(max.z);
        let max_z = min.z.max(max.z);
        let origin_x = (min_x >> 4) as f64 * 16.0;
        let origin_z = (min_z >> 4) as f64 * 16.0;

        let entities = if include_entities {
            let level = self.server.level(lid);
            let mut out = Vec::new();
            for e in level.entities.iter() {
                if e.removed {
                    continue;
                }
                if e.pos.x >= min_x as f64
                    && e.pos.x <= (max_x as f64 + 1.0)
                    && e.pos.y >= min_y as f64
                    && e.pos.y <= (max_y as f64 + 1.0)
                    && e.pos.z >= min_z as f64
                    && e.pos.z <= (max_z as f64 + 1.0)
                {
                    let nbt = entity_to_nbt(e);
                    let id = nbt
                        .get_str("id")
                        .unwrap_or_default()
                        .to_string();
                    if id.is_empty() {
                        continue;
                    }
                    out.push(SnapshotEntity {
                        rel_pos: [e.pos.x - origin_x, e.pos.y, e.pos.z - origin_z],
                        id,
                        nbt,
                    });
                }
            }
            out
        } else {
            Vec::new()
        };

        let beichen_state::domains::WorldSet {
            levels,
            arena_snapshots,
            ..
        } = self.server.worlds_mut();
        arena_snapshots.snapshot_region(&levels[lid.0 as usize].world, min, max, entities)
    }

    pub fn bake_schematic(
        &mut self,
        path: &str,
        dimension_type: &str,
        base_y: i32,
    ) -> Result<u64, String> {
        if !super::storage::valid_store_path(path) {
            return Err(format!("invalid schematic path: {path:?}"));
        }
        // Check plugin store dir first, then `<world_dir>/<plugin>/<path>`.
        let cand_store = self.shared.store_dir.join(path);
        let world_plugin_root = self.server.core().config.world_dir.join(self.plugin);
        let cand_world = world_plugin_root.join(path);
        let resolved = if beichen_state::bundle::reject_symlinks_under(
            &self.shared.store_dir,
            std::path::Path::new(path),
        )
        .is_ok()
            && cand_store.is_file()
        {
            cand_store
        } else if beichen_state::bundle::reject_symlinks_under(
            &world_plugin_root,
            std::path::Path::new(path),
        )
        .is_ok()
            && cand_world.is_file()
        {
            cand_world
        } else {
            return Err(format!(
                "schematic {path:?} not found under plugin data dir"
            ));
        };

        let schem = Schematic::from_file(&resolved)
            .map_err(|e| format!("failed to decode schematic {path:?}: {e}"))?;
        let range = HeightRange::for_dimension(dimension_type);
        let has_sky_light = dimension_type != "minecraft:the_nether";
        self.server
            .worlds_mut().arena_snapshots
            .bake_schematic(range, &schem, base_y, has_sky_light)
    }

    pub fn start_bake_schematic(
        &mut self,
        path: &str,
        dimension_type: &str,
        base_y: i32,
    ) -> Result<u64, String> {
        if !super::storage::valid_store_path(path) {
            return Err(format!("invalid schematic path: {path:?}"));
        }
        let cand_store = self.shared.store_dir.join(path);
        let world_plugin_root = self.server.core().config.world_dir.join(self.plugin);
        let cand_world = world_plugin_root.join(path);
        let resolved = if beichen_state::bundle::reject_symlinks_under(
            &self.shared.store_dir,
            std::path::Path::new(path),
        )
        .is_ok()
            && cand_store.is_file()
        {
            cand_store
        } else if beichen_state::bundle::reject_symlinks_under(
            &world_plugin_root,
            std::path::Path::new(path),
        )
        .is_ok()
            && cand_world.is_file()
        {
            cand_world
        } else {
            return Err(format!(
                "schematic {path:?} not found under plugin data dir"
            ));
        };
        self.server.schematic_baker_mut().enqueue(
            resolved,
            path.to_string(),
            dimension_type.to_string(),
            base_y,
        )
    }

    pub fn poll_bake_schematic(&mut self, job_id: u64) -> Result<Option<u64>, String> {
        self.server.poll_bake_schematic(job_id)
    }

    pub fn restore_snapshot(
        &mut self,
        world_key: &str,
        snapshot_id: u64,
        target_chunk_x: i32,
        target_chunk_z: i32,
        clear_entities: bool,
        spawn_entities: bool,
        mark_dirty: bool,
    ) -> Result<(RestoreReport, u32, u32), String> {
        let lid = resolve_level(self.server, world_key)
            .ok_or_else(|| format!("unknown world {world_key:?}"))?;
        let snap = self
            .server
            .worlds().arena_snapshots
            .get(snapshot_id)
            .ok_or_else(|| format!("unknown snapshot id {snapshot_id}"))?;

        let (min_b, mut max_b) = snap.world_bounds(target_chunk_x, target_chunk_z);

        // 1. Restore CoW sections + heightmaps + light + block entities.
        let report = {
            let beichen_state::domains::WorldSet {
                levels,
                arena_snapshots,
                ..
            } = self.server.worlds_mut();
            let level = &mut levels[lid.0 as usize];
            // A non-overworld void world stamped with `mark_dirty = false` is an ephemeral
            // CoW template world: ignore stale `.mca` files and never persist mutated chunks.
            if !mark_dirty && lid != LevelId::OVERWORLD && level.world.generator.is_none() {
                level.world.ephemeral_void = true;
            }
            if let Some((prev_w, prev_d)) = level
                .world
                .stamped_footprints
                .get(&(target_chunk_x, target_chunk_z))
                .copied()
            {
                let prev_max_x = target_chunk_x * 16 + prev_w * 16 - 1;
                let prev_max_z = target_chunk_z * 16 + prev_d * 16 - 1;
                max_b.x = max_b.x.max(prev_max_x);
                max_b.z = max_b.z.max(prev_max_z);
            }
            let rep = arena_snapshots.restore_to_world(
                snapshot_id,
                &mut level.world,
                target_chunk_x,
                target_chunk_z,
                mark_dirty,
            )?;
            // Drop any stale scheduled block/fluid ticks in changed chunks.
            for &cp in &rep.changed_chunks {
                level.world_ticks.remove_chunk(cp);
            }
            rep
        };

        // 2. Clear non-player entities inside the restored region when requested,
        // and purge any saved on-disk entity chunks in the snapshot footprint so
        // unloaded entities from prior runs cannot resurrect on chunk revisit.
        let mut entities_cleared = 0u32;
        if clear_entities {
            let min_cx = min_b.x >> 4;
            let max_cx = max_b.x >> 4;
            let min_cz = min_b.z >> 4;
            let max_cz = max_b.z >> 4;
            {
                let level = self.server.level_mut(lid);
                for cx in min_cx..=max_cx {
                    for cz in min_cz..=max_cz {
                        let cp = ChunkPos::new(cx, cz);
                        level.persistence.raw.remove(&cp);
                        level.persistence.deferred_unloads.remove(&cp);
                        level.world.purge_entity_chunk(cp);
                    }
                }
            }
            let to_remove: Vec<i32> = self
                .server
                .level(lid)
                .entities
                .iter()
                .filter(|e| {
                    !e.removed
                        && e.pos.x >= min_b.x as f64
                        && e.pos.x <= (max_b.x as f64 + 1.0)
                        && e.pos.y >= min_b.y as f64
                        && e.pos.y <= (max_b.y as f64 + 1.0)
                        && e.pos.z >= min_b.z as f64
                        && e.pos.z <= (max_b.z as f64 + 1.0)
                })
                .map(|e| e.eid)
                .collect();
            for eid in to_remove {
                self.server.remove_entity(eid);
                entities_cleared += 1;
            }
        }

        // 3. Re-spawn blueprint entities with fresh UUIDs and translated coords.
        let mut entities_spawned = 0u32;
        if spawn_entities && !snap.entities.is_empty() {
            let origin_x = target_chunk_x as f64 * 16.0;
            let origin_z = target_chunk_z as f64 * 16.0;
            let mut by_chunk: FxHashMap<ChunkPos, Vec<Compound>> = FxHashMap::default();
            for ent in &snap.entities {
                let wx = origin_x + ent.rel_pos[0];
                let wy = ent.rel_pos[1];
                let wz = origin_z + ent.rel_pos[2];
                let cp = ChunkPos::new((wx.floor() as i32) >> 4, (wz.floor() as i32) >> 4);
                let mut tag = ent.nbt.clone();
                tag.put_str("id", &ent.id);
                tag.insert("Pos", vec3_tag(Vec3::new(wx, wy, wz)));
                tag.insert("UUID", uuid_tag(Uuid::new_v4()));
                force_arena_entity_persistence(&mut tag);
                by_chunk.entry(cp).or_default().push(tag);
            }
            for (cp, payload) in by_chunk {
                let added = self.server.instantiate_entity_chunk(lid, cp, payload);
                entities_spawned += added as u32;
            }
        }

        // 4. Resend ONLY changed chunks to online viewers watching them.
        if !report.changed_chunks.is_empty() {
            self.server
                .resend_chunks_to_viewers(lid, &report.changed_chunks);
        }

        Ok((report, entities_cleared, entities_spawned))
    }

    pub fn set_chest_loot_table(
        &mut self,
        world_key: &str,
        pos: BlockPos,
        loot_table: &str,
        seed: Option<i64>,
    ) -> bool {
        let Some(lid) = resolve_level(self.server, world_key) else {
            return false;
        };
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        let world = &mut self.server.level_mut(lid).world;
        let Some(lc) = world.chunks.get_mut(&cp) else {
            return false;
        };
        let state = lc.chunk.get_block(pos);
        let bname = state.block().name();
        if !matches!(
            bname,
            "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:barrel"
        ) {
            return false;
        }
        let kind = state.block().block_entity_type().unwrap_or("minecraft:chest");
        let mut tag = lc
            .chunk
            .block_entities
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, c)| c.clone())
            .unwrap_or_else(|| {
                let mut c = Compound::new();
                c.put_str("id", kind);
                c.put_int("x", pos.x);
                c.put_int("y", pos.y);
                c.put_int("z", pos.z);
                c
            });
        // Clear ONLY this single block's Items list (never touches a double chest's
        // sibling half, avoiding Paper's 4.22.2-B empty-half bug).
        tag.remove("Items");
        tag.put_str("LootTable", loot_table);
        if let Some(s) = seed {
            tag.insert("LootTableSeed", Tag::Long(s));
        } else {
            tag.remove("LootTableSeed");
        }
        lc.chunk.set_block_entity(pos, tag);
        world.wake_hoppers_near(pos);
        true
    }

    pub fn set_villager_data(
        &mut self,
        eid: i32,
        profession: &str,
        level: i32,
        xp: i32,
    ) -> bool {
        let Some(e) = self.server.entity_of_mut(eid) else {
            return false;
        };
        let before = e.meta_value_at(19);
        let EntData::Mob(m) = &mut e.data else {
            return false;
        };
        let MobVariant::Villager {
            profession: prof,
            level: lv,
            xp: vxp,
            ..
        } = &mut m.variant
        else {
            return false;
        };
        let full_prof = if profession.contains(':') {
            profession.to_string()
        } else {
            format!("minecraft:{profession}")
        };
        *prof = full_prof;
        *lv = level.clamp(1, 5);
        *vxp = xp.max(0);
        e.push_meta_if_changed(19, before);
        true
    }

    pub fn spawn_item_frame(
        &mut self,
        world_key: &str,
        pos: BlockPos,
        facing: &str,
        item_name: &str,
        fixed: bool,
    ) -> Option<i32> {
        let lid = resolve_level(self.server, world_key)?;
        let dir_u8: u8 = match facing.to_ascii_lowercase().as_str() {
            "down" => 0,
            "up" => 1,
            "north" => 2,
            "south" => 3,
            "west" => 4,
            "east" => 5,
            _ => 2,
        };
        let full_item = if item_name.contains(':') {
            item_name.to_string()
        } else {
            format!("minecraft:{item_name}")
        };
        let item = Item::from_name(&full_item).map(|it| ItemStack {
            item: it,
            count: 1,
            patch: Default::default(),
        });
        let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        let eid = self.server.spawn_entity(
            lid,
            EntData::ItemFrame {
                glow: false,
                block_pos: pos,
                facing: dir_u8,
                item,
                rotation: 0,
                invisible: false,
                fixed,
                drop_chance: 1.0,
            },
            center,
            Vec3::default(),
            0.0,
            0.0,
            None,
        );
        Some(eid)
    }

    pub fn set_end_gateway_exit(
        &mut self,
        world_key: &str,
        pos: BlockPos,
        exit: BlockPos,
        exact: bool,
    ) -> bool {
        let Some(lid) = resolve_level(self.server, world_key) else {
            return false;
        };
        let world = &mut self.server.level_mut(lid).world;
        if world.block_state(pos).block().name() != "minecraft:end_gateway" {
            return false;
        }
        world.ensure_end_gateway(pos);
        let Some(gw) = world.end_gateway_mut(pos) else {
            return false;
        };
        gw.exit_portal = Some(exit);
        gw.exact_teleport = exact;
        true
    }

    pub fn reset_warden_warning(&mut self, player_key: &str) -> bool {
        let Some(uuid) = uuid_by_any(self.server, player_key) else {
            return false;
        };
        let Some(eid) = self.eid(uuid) else {
            return false;
        };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return false;
        };
        p.warden_spawn_tracker.reset();
        true
    }

    pub fn set_mob_persistent(&mut self, eid: i32, persistent: bool) -> bool {
        let Some(e) = self.server.entity_of_mut(eid) else {
            return false;
        };
        let EntData::Mob(m) = &mut e.data else {
            return false;
        };
        m.persistence_required = persistent;
        true
    }

    pub fn set_glowing(&mut self, eid: i32, glowing: bool) -> bool {
        let Some(e) = self.server.entity_of_mut(eid) else {
            return false;
        };
        apply_entity_glowing(e, glowing)
    }
}

/// Toggle the glowing outline on any non-player entity.
///
/// For `EntData::Mob`, maintains the `minecraft:glowing` effect (and clears
/// `e.glowing` when disabling so NBT-loaded `Glowing:1b` mobs also stop
/// glowing). For all other `EntData` variants (displays, item frames, end
/// crystals, armor stands, etc.), toggles `e.glowing` directly so `base_meta`
/// emits the shared `GLOWING` flag bit (index 0, bit 6).
fn apply_entity_glowing(
    e: &mut beichen_player::entity::store::NonPlayerEntity,
    glowing: bool,
) -> bool {
    let before = e.meta_value_at(0);
    if let EntData::Mob(m) = &mut e.data {
        let Some(eff) = MobEffect::from_name("minecraft:glowing") else {
            return false;
        };
        if glowing {
            let mut inst = MobEffectInstance::new(eff, -1);
            inst.visible = false;
            inst.show_icon = false;
            m.living.effects.insert(eff.id, inst);
        } else {
            m.living.effects.remove(&eff.id);
            e.glowing = false;
        }
    } else {
        e.glowing = glowing;
    }
    e.push_meta_if_changed(0, before);
    true
}

impl arena_wit::Host for ServerCtx {
    fn snapshot_region(
        &mut self,
        world: String,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
        include_entities: bool,
    ) -> R<Result<u64, String>> {
        let mut api = self.api()?;
        Ok(api.snapshot_region(
            &world,
            BlockPos::new(min_x, min_y, min_z),
            BlockPos::new(max_x, max_y, max_z),
            include_entities,
        ))
    }

    fn bake_schematic(
        &mut self,
        path: String,
        dimension_type: String,
        base_y: i32,
    ) -> R<Result<u64, String>> {
        let mut api = self.api()?;
        Ok(api.bake_schematic(&path, &dimension_type, base_y))
    }

    fn start_bake_schematic(
        &mut self,
        path: String,
        dimension_type: String,
        base_y: i32,
    ) -> R<Result<u64, String>> {
        let mut api = self.api()?;
        Ok(api.start_bake_schematic(&path, &dimension_type, base_y))
    }

    fn poll_bake_schematic(&mut self, job_id: u64) -> R<Result<Option<u64>, String>> {
        let mut api = self.api()?;
        Ok(api.poll_bake_schematic(job_id))
    }

    fn restore_snapshot(
        &mut self,
        world: String,
        snapshot: u64,
        target_chunk_x: i32,
        target_chunk_z: i32,
        clear_entities: bool,
        spawn_entities: bool,
        mark_dirty: bool,
    ) -> R<Result<arena_wit::RestoreStats, String>> {
        let mut api = self.api()?;
        Ok(api
            .restore_snapshot(
                &world,
                snapshot,
                target_chunk_x,
                target_chunk_z,
                clear_entities,
                spawn_entities,
                mark_dirty,
            )
            .map(|(rep, cleared, spawned)| arena_wit::RestoreStats {
                chunks_total: rep.chunks_total,
                chunks_restored: rep.chunks_restored,
                chunks_skipped: rep.chunks_skipped,
                sections_restored: rep.sections_restored,
                block_entities_restored: rep.block_entities_restored,
                entities_cleared: cleared,
                entities_spawned: spawned,
                elapsed_us: rep.elapsed_us,
            }))
    }

    fn drop_snapshot(&mut self, snapshot: u64) -> R<bool> {
        let api = self.api()?;
        Ok(api.server.worlds_mut().arena_snapshots.drop_snapshot(snapshot))
    }

    fn set_chest_loot_table(
        &mut self,
        world: String,
        x: i32,
        y: i32,
        z: i32,
        loot_table: String,
        seed: Option<i64>,
    ) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.set_chest_loot_table(&world, BlockPos::new(x, y, z), &loot_table, seed))
    }

    fn set_villager_data(
        &mut self,
        entity_id: i32,
        profession: String,
        level: i32,
        xp: i32,
    ) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.set_villager_data(entity_id, &profession, level, xp))
    }

    fn spawn_item_frame(
        &mut self,
        world: String,
        x: i32,
        y: i32,
        z: i32,
        facing: String,
        item_name: String,
        fixed: bool,
    ) -> R<Option<i32>> {
        let mut api = self.api()?;
        Ok(api.spawn_item_frame(&world, BlockPos::new(x, y, z), &facing, &item_name, fixed))
    }

    fn set_end_gateway_exit(
        &mut self,
        world: String,
        x: i32,
        y: i32,
        z: i32,
        exit_x: i32,
        exit_y: i32,
        exit_z: i32,
        exact: bool,
    ) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.set_end_gateway_exit(
            &world,
            BlockPos::new(x, y, z),
            BlockPos::new(exit_x, exit_y, exit_z),
            exact,
        ))
    }

    fn reset_warden_warning(&mut self, player: String) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.reset_warden_warning(&player))
    }

    fn set_mob_persistent(&mut self, entity_id: i32, persistent: bool) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.set_mob_persistent(entity_id, persistent))
    }

    fn set_glowing(&mut self, entity_id: i32, glowing: bool) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.set_glowing(entity_id, glowing))
    }

    fn is_creative_menu_item(&mut self, item_name: String) -> R<bool> {
        Ok(is_allowed_creative_menu_item(&item_name))
    }

    fn start_run_replay(
        &mut self,
        world: String,
        snapshot: u64,
        target_chunk_x: i32,
        target_chunk_z: i32,
        player: String,
        run_id: String,
        meta_json: String,
    ) -> R<bool> {
        let api = self.api()?;
        let Some(lid) = resolve_level(api.server, &world) else {
            return Ok(false);
        };
        Ok(api.server.replay_op(beichen_state::hooks::ReplayOp::StartPveRun {
            level: lid,
            snapshot_id: snapshot,
            target_chunk_x,
            target_chunk_z,
            player_name: &player,
            run_id,
            meta_json,
        }))
    }

    fn record_run_replay_event(
        &mut self,
        run_id: String,
        kind: String,
        label: String,
    ) -> R<bool> {
        let api = self.api()?;
        Ok(api.server.replay_op(beichen_state::hooks::ReplayOp::RecordPveEvent {
            run_id: &run_id,
            kind,
            label,
        }))
    }

    fn start_match_replay(
        &mut self,
        world: String,
        snapshot: u64,
        origin_chunk_x: i32,
        origin_chunk_z: i32,
        mode: String,
        run_id: String,
        roster_json: String,
        meta_json: String,
    ) -> R<bool> {
        let api = self.api()?;
        let Some(lid) = resolve_level(api.server, &world) else {
            return Ok(false);
        };
        Ok(api.server.replay_op(beichen_state::hooks::ReplayOp::StartMatch {
            level: lid,
            snapshot_id: snapshot,
            origin_chunk_x,
            origin_chunk_z,
            mode,
            run_id,
            roster_json: &roster_json,
            meta_json,
        }))
    }

    fn start_world_replay(
        &mut self,
        worlds: Vec<String>,
        half_size: u32,
        mode: String,
        run_id: String,
        roster_json: String,
        meta_json: String,
    ) -> R<bool> {
        let api = self.api()?;
        let mut level_dims: Vec<(LevelId, u8)> = Vec::new();
        for w in &worlds {
            if let Some(lid) = resolve_level(api.server, w) {
                let dim = beichen_replay::dimension::from_name(&api.server.level(lid).dimension_name);
                level_dims.push((lid, dim));
            }
        }
        // Fallback: if guest passed no resolvable world names, include primary overworld.
        if level_dims.is_empty() && !api.server.worlds().levels.is_empty() {
            let l0 = &api.server.worlds().levels[0];
            level_dims.push((l0.id, beichen_replay::dimension::from_name(&l0.dimension_name)));
        }
        Ok(api.server.replay_op(beichen_state::hooks::ReplayOp::StartLiveMatch {
            level_dims,
            half_size,
            mode,
            run_id,
            roster_json: &roster_json,
            meta_json,
        }))
    }

    fn add_replay_participant(
        &mut self,
        run_id: String,
        uuid: String,
        name: String,
        color: u32,
    ) -> R<bool> {
        let api = self.api()?;
        Ok(api.server.replay_op(beichen_state::hooks::ReplayOp::AddParticipant {
            run_id: &run_id,
            uuid_str: &uuid,
            name: &name,
            color,
        }))
    }

    fn finish_run_replay(&mut self, run_id: String, summary_json: String) -> R<bool> {
        let api = self.api()?;
        Ok(api.server.replay_op(beichen_state::hooks::ReplayOp::FinishPveRun {
            run_id: &run_id,
            summary_json,
        }))
    }
}


pub use beichen_state::schematic_baker::SchematicBaker;

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_player::entity::crystal::CrystalData;
    use beichen_player::entity::living::MobData;
    use beichen_player::entity::store::{
        DisplayKind, INITIAL_ACCELERATION_POWER, NonPlayerEntity,
    };
    use mc_protocol::metadata::EntityDataValue;

    fn entity_for_test(eid: i32, data: EntData) -> NonPlayerEntity {
        let kind = data.kind();
        NonPlayerEntity {
            eid,
            uuid: Uuid::from_u128(eid as u128),
            kind,
            data,
            random: mc_random::GameRng::stream(0, eid as u64),
            pos: Vec3::new(0.0, 64.0, 0.0),
            vel: Vec3::default(),
            level: LevelId(0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: false,
            owner: None,
            owner_uuid: None,
            left_owner: false,
            last_deflected_by: None,
            acceleration_power: INITIAL_ACCELERATION_POWER,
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

    fn shared_flags(e: &NonPlayerEntity) -> u8 {
        match e.meta_value_at(0) {
            Some(EntityDataValue::Byte(b)) => b as u8,
            other => panic!("expected Byte at meta index 0, got {other:?}"),
        }
    }

    #[test]
    fn set_glowing_toggles_non_mob_entities_and_queues_meta() {
        let non_mobs = vec![
            entity_for_test(
                1,
                EntData::Display {
                    kind: Box::new(DisplayKind::Block(mc_data::block::BlockState::AIR)),
                    interpolation_start: 0,
                    interpolation_duration: 0,
                    pos_rot_interpolation_duration: 0,
                    translation: [0.0; 3],
                    scale: [1.0; 3],
                    left_rotation: [0.0, 0.0, 0.0, 1.0],
                    right_rotation: [0.0, 0.0, 0.0, 1.0],
                    billboard: 0,
                    brightness: -1,
                    view_range: 1.0,
                    shadow_radius: 0.0,
                    shadow_strength: 1.0,
                    width: 0.0,
                    height: 0.0,
                    glow_color: -1,
                },
            ),
            entity_for_test(
                2,
                EntData::ItemFrame {
                    glow: false,
                    block_pos: BlockPos::new(0, 64, 0),
                    facing: 2,
                    item: None,
                    rotation: 0,
                    invisible: false,
                    fixed: true,
                    drop_chance: 1.0,
                },
            ),
            entity_for_test(3, EntData::Crystal(Box::new(CrystalData::default()))),
        ];

        for mut ent in non_mobs {
            assert_eq!(shared_flags(&ent) & beichen_player::shared_flags::GLOWING, 0);

            assert!(apply_entity_glowing(&mut ent, true));
            assert!(ent.glowing);
            assert_ne!(shared_flags(&ent) & beichen_player::shared_flags::GLOWING, 0);
            assert_eq!(ent.meta_dirty.len(), 1);
            assert_eq!(ent.meta_dirty[0].index, 0);

            // Re-applying true does not emit redundant dirty metadata.
            ent.meta_dirty.clear();
            assert!(apply_entity_glowing(&mut ent, true));
            assert!(ent.meta_dirty.is_empty());

            // Disabling clears both `glowing` and the shared flag bit.
            assert!(apply_entity_glowing(&mut ent, false));
            assert!(!ent.glowing);
            assert_eq!(shared_flags(&ent) & beichen_player::shared_flags::GLOWING, 0);
            assert_eq!(ent.meta_dirty.len(), 1);
            assert_eq!(ent.meta_dirty[0].index, 0);
        }
    }

    #[test]
    fn set_glowing_toggles_mob_effect_and_clears_nbt_glowing_tag() {
        let mut mob = entity_for_test(
            10,
            EntData::Mob(Box::new(MobData::new("minecraft:zombie").expect("zombie"))),
        );
        mob.glowing = true; // e.g., loaded from NBT `Glowing:1b`

        assert!(apply_entity_glowing(&mut mob, true));
        let eff_id = MobEffect::from_name("minecraft:glowing").unwrap().id;
        if let EntData::Mob(m) = &mob.data {
            assert!(m.living.effects.contains_key(&eff_id));
        } else {
            unreachable!();
        }
        assert_ne!(shared_flags(&mob) & beichen_player::shared_flags::GLOWING, 0);

        mob.meta_dirty.clear();
        assert!(apply_entity_glowing(&mut mob, false));
        assert!(!mob.glowing);
        if let EntData::Mob(m) = &mob.data {
            assert!(!m.living.effects.contains_key(&eff_id));
        } else {
            unreachable!();
        }
        assert_eq!(shared_flags(&mob) & beichen_player::shared_flags::GLOWING, 0);
        assert_eq!(mob.meta_dirty.len(), 1);
        assert_eq!(mob.meta_dirty[0].index, 0);
    }

    #[test]
    fn force_arena_entity_persistence_sets_flag_recursively_for_mobs_and_passengers() {
        let mut passenger = Compound::new();
        passenger.put_str("id", "minecraft:piglin");
        passenger.put_bool("PersistenceRequired", false);

        let mut root = Compound::new();
        root.put_str("id", "minecraft:hoglin");
        root.put_bool("PersistenceRequired", false);
        root.insert(
            "Passengers",
            Tag::List(mc_nbt::List::from_vec(vec![Tag::Compound(passenger)])),
        );

        force_arena_entity_persistence(&mut root);

        assert_eq!(root.get("PersistenceRequired"), Some(&Tag::Byte(1)));
        let loaded_root = beichen_player::entity::living::mob_from_nbt("minecraft:hoglin", &root)
            .expect("hoglin decoded");
        assert!(loaded_root.persistence_required);

        let Tag::List(passengers) = root.get("Passengers").expect("passengers") else {
            panic!("expected passengers list");
        };
        let Tag::Compound(ptag) = &passengers.0[0] else {
            panic!("expected passenger compound");
        };
        assert_eq!(ptag.get("PersistenceRequired"), Some(&Tag::Byte(1)));
        let loaded_pass = beichen_player::entity::living::mob_from_nbt("minecraft:piglin", ptag)
            .expect("piglin decoded");
        assert!(loaded_pass.persistence_required);
    }
}
