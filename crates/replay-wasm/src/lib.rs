//! `beichen-replay-wasm` — browser WebAssembly engine for BeichenMC 3D Replays.
//!
//! Supports PvE runs, Meetups rounds, and multi-dimension live-world UHC matches
//! (Overworld / Nether / End) with camera-prioritized meshing for 2000×2000+ worlds.
//!
//! Plain C-ABI exports (no `wasm-bindgen` CLI required):
//! - `alloc(len) / dealloc(ptr, len)`
//! - `atlas_rgba_ptr() / atlas_width() / atlas_height()` — bundled CC0 16×16 atlas
//! - `load_replay(ptr, len) -> i32` (0 = ok, <0 = error)
//! - `load_arena(ptr, len) -> i32`
//! - `meta_json_ptr() / meta_json_len()`
//! - `dimensions_mask() / active_dimension() / set_dimension(dim)`
//! - `set_cut_y(y: i32) -> u32` (dirty section count)
//! - `seek_tick(tick: u32) -> u32` (dirty section count)
//! - `mesh_dirty(budget: u32) -> u32` / `mesh_dirty_near(cx, cz, max_dist, budget) -> u32`
//! - `mark_chunk_dirty(cx, cz)`
//! - `sample_poses(tick_f32: f32) -> u32` (interpolated player poses at any tick)
//! - `sample_projectiles(tick_f32: f32) -> u32` (active-dimension projectiles)
//! - `sample_mobs(tick_f32: f32) -> u32` (active-dimension mobs)
//! - `sample_border(tick_f32: f32)` (active-dimension `[cx, cz, size]`)

pub mod atlas;
pub mod mesher;
pub mod palette;

use std::cell::RefCell;

use beichen_replay::{
    ArenaSnapshot, HudState, INV_SLOTS, ItemSlot, MobSample, PoseSample, ProjectileSample,
    ReplayEvent, ReplayFile, dimension, item_meta_flags, pose_flags,
};
use serde::Serialize;

use crate::atlas::{ATLAS_H, ATLAS_W, build_atlas_rgba};
use crate::mesher::WorldStore;

#[derive(Serialize)]
struct MetaRoster {
    slot: u16,
    name: String,
    color: String,
}

#[derive(Serialize)]
struct MetaDeath {
    tick: u32,
    victim: u16,
    killer: Option<u16>,
    dim: u8,
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Serialize)]
struct MetaHit {
    tick: u32,
    victim: u16,
    attacker: Option<u16>,
    damage: f32,
    crit: bool,
    blocked: bool,
}

#[derive(Serialize)]
struct MetaMarker {
    tick: u32,
    kind: String,
    label: String,
}

#[derive(Serialize)]
struct MetaItemMeta {
    name: String,
    detail: String,
    glint: bool,
}

#[derive(Serialize)]
struct MetaJson {
    round_id: String,
    mode: String,
    dimension: &'static str,
    dimensions: Vec<&'static str>,
    dimensions_mask: u8,
    started_at_ms: u64,
    duration_ticks: u32,
    origin_x: i32,
    origin_z: i32,
    half_size: u16,
    min_y: i32,
    max_y: i32,
    delta_count: usize,
    pose_count: usize,
    projectile_count: usize,
    mob_count: usize,
    has_arena: bool,
    has_inventory: bool,
    inv_delta_count: usize,
    arena_sha256: String,
    roster: Vec<MetaRoster>,
    deaths: Vec<MetaDeath>,
    hits: Vec<MetaHit>,
    markers: Vec<MetaMarker>,
    pve_meta: serde_json::Value,
    items: std::collections::BTreeMap<u16, String>,
    item_meta: Vec<MetaItemMeta>,
    seeds: [String; 3],
}

/// Number of `u32` words written by `sample_player_inv`:
/// `[selected_hotbar, food, xp_level, 41 * (item_id, count, meta_id)]`.
pub const PLAYER_INV_WORDS: usize = 3 + INV_SLOTS * 3;

/// Per-meshed-section header packed as 11 `i32`s.
pub const DESC_INTS: usize = 11;
/// Interpolated player pose stride (19 f32s).
pub const POSE_FLOATS: usize = 19;
/// Interpolated projectile stride (7 f32s).
pub const PROJ_FLOATS: usize = 7;
/// Interpolated mob stride (9 f32s):
/// `[entity_id, kind, x, y, z, yaw, hp_half, max_hp_half, flags]`
pub const MOB_FLOATS: usize = 9;

fn hex_sha256(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

struct Engine {
    atlas_rgba: Vec<u8>,
    replay: Option<ReplayFile>,
    arena_loaded: bool,
    poses_by_slot: Vec<Vec<PoseSample>>,
    swings_by_slot: Vec<Vec<u32>>,
    hurts_by_slot: Vec<Vec<u32>>,
    blocks_by_slot: Vec<Vec<u32>>,
    projectiles_by_id: Vec<Vec<ProjectileSample>>,
    mobs_by_id: Vec<Vec<MobSample>>,
    borders_by_dim: [Vec<(u32, f32, f32, f32)>; 3],
    worlds: [WorldStore; 3],
    active_dim: usize,
    dims_mask: u8,
    single_dim_theme: &'static str,
    delta_cursor: usize,
    meta_json: Vec<u8>,
    batch_descs: Vec<i32>,
    batch_verts: Vec<f32>,
    batch_indices: Vec<u32>,
    pose_out: Vec<f32>,
    proj_out: Vec<f32>,
    mob_out: Vec<f32>,
    border_out: [f32; 3],
    trail_out: Vec<f32>,
    minimap_rgba: Vec<u8>,
    minimap_size: usize,
    // v6: live per-player 41-slot inventory & HUD state synced in O(Δ) during seek_tick
    player_inv: Vec<[ItemSlot; INV_SLOTS]>,
    player_hud: Vec<HudState>,
    inv_cursor: usize,
    hud_cursor: usize,
    inv_rev: u32,
    inv_out: [u32; PLAYER_INV_WORDS],
    // v7: distant heightmap LOD skirt buffers ([x, y, z, rgba_bits])
    lod_verts: Vec<f32>,
    lod_indices: Vec<u32>,
}

impl Engine {
    fn new() -> Self {
        Self {
            atlas_rgba: build_atlas_rgba(),
            replay: None,
            arena_loaded: false,
            poses_by_slot: Vec::new(),
            swings_by_slot: Vec::new(),
            hurts_by_slot: Vec::new(),
            blocks_by_slot: Vec::new(),
            projectiles_by_id: Vec::new(),
            mobs_by_id: Vec::new(),
            borders_by_dim: [Vec::new(), Vec::new(), Vec::new()],
            worlds: [
                WorldStore::default(),
                WorldStore::default(),
                WorldStore::default(),
            ],
            active_dim: 0,
            dims_mask: 1,
            single_dim_theme: "overworld",
            delta_cursor: 0,
            meta_json: Vec::new(),
            batch_descs: Vec::new(),
            batch_verts: Vec::new(),
            batch_indices: Vec::new(),
            pose_out: Vec::new(),
            proj_out: Vec::new(),
            mob_out: Vec::new(),
            border_out: [0.0, 0.0, 200.0],
            trail_out: Vec::new(),
            minimap_rgba: Vec::new(),
            minimap_size: 128,
            player_inv: Vec::new(),
            player_hud: Vec::new(),
            inv_cursor: 0,
            hud_cursor: 0,
            inv_rev: 0,
            inv_out: [0u32; PLAYER_INV_WORDS],
            lod_verts: Vec::new(),
            lod_indices: Vec::new(),
        }
    }

    #[inline]
    fn active_world(&self) -> &WorldStore {
        &self.worlds[self.active_dim]
    }

    #[inline]
    fn active_world_mut(&mut self) -> &mut WorldStore {
        &mut self.worlds[self.active_dim]
    }

    fn is_active_nether(&self) -> bool {
        if self.dims_mask > 1 {
            self.active_dim == dimension::NETHER as usize
        } else {
            self.single_dim_theme == "nether"
        }
    }

    fn rebuild_minimap(&mut self) {
        let Some(ref rep) = self.replay else {
            self.minimap_rgba.clear();
            return;
        };
        if !self.arena_loaded {
            self.minimap_rgba.clear();
            return;
        }
        let half = rep.header.half_size as i32;
        // Higher resolution 2D minimap for 2000x2000+ UHC maps (~8 blocks/pixel)
        self.minimap_size = if half > 256 { 256 } else { 128 };
        let is_nether = self.is_active_nether();
        self.minimap_rgba = self.worlds[self.active_dim].render_minimap_rgba(
            self.minimap_size,
            half,
            is_nether,
        );
    }

    fn rebuild_meta_and_indices(&mut self) {
        let Some(ref rep) = self.replay else {
            self.meta_json.clear();
            return;
        };

        /// Bound per-slot index tables against sparse/crafted roster slot ids (e.g. `u16::MAX`).
        const MAX_REPLAY_SLOTS: usize = 4096;
        let slot_count = rep
            .header
            .roster
            .iter()
            .map(|r| (r.slot as usize).saturating_add(1))
            .max()
            .unwrap_or(0)
            .min(MAX_REPLAY_SLOTS);
        self.poses_by_slot = vec![Vec::new(); slot_count];
        self.swings_by_slot = vec![Vec::new(); slot_count];
        self.hurts_by_slot = vec![Vec::new(); slot_count];
        self.blocks_by_slot = vec![Vec::new(); slot_count];
        self.player_inv = vec![[ItemSlot::EMPTY; INV_SLOTS]; slot_count];
        self.player_hud = vec![HudState::default(); slot_count];
        self.inv_cursor = 0;
        self.hud_cursor = 0;
        self.inv_rev = self.inv_rev.wrapping_add(1);
        let mut mask: u8 = 0;
        for d in 0..3 {
            if !self.worlds[d].is_empty() {
                mask |= 1 << d;
            }
        }
        for &p in &rep.poses {
            let pd = dimension::clamp(pose_flags::dim_of(p.flags));
            mask |= 1 << pd;
            if let Some(v) = self.poses_by_slot.get_mut(p.slot as usize) {
                v.push(p);
            }
        }
        for d in &rep.deltas {
            mask |= 1 << dimension::clamp(d.dim);
        }
        if mask == 0 {
            mask = 1;
        }
        self.dims_mask = mask;
        if (mask & (1 << self.active_dim)) == 0 {
            self.active_dim = (0..3).find(|&d| (mask & (1 << d)) != 0).unwrap_or(0);
        }
        for v in &mut self.poses_by_slot {
            v.sort_by_key(|p| p.tick);
        }

        // Index 20 Hz projectiles by entity_id
        let mut proj_map: std::collections::BTreeMap<u32, Vec<ProjectileSample>> =
            std::collections::BTreeMap::new();
        for &pr in &rep.projectiles {
            proj_map.entry(pr.entity_id).or_default().push(pr);
        }
        self.projectiles_by_id = proj_map
            .into_values()
            .map(|mut v| {
                v.sort_by_key(|s| s.tick);
                v
            })
            .collect();

        // Index 10 Hz / 5 Hz mobs by entity_id
        let mut mob_map: std::collections::BTreeMap<u32, Vec<MobSample>> =
            std::collections::BTreeMap::new();
        for &mb in &rep.mobs {
            mob_map.entry(mb.entity_id).or_default().push(mb);
        }
        self.mobs_by_id = mob_map
            .into_values()
            .map(|mut v| {
                v.sort_by_key(|s| s.tick);
                v
            })
            .collect();

        for b in &mut self.borders_by_dim {
            b.clear();
        }
        let mut deaths = Vec::new();
        let mut hits = Vec::new();
        for ev in &rep.events {
            match *ev {
                ReplayEvent::Border {
                    tick,
                    dim,
                    center_x,
                    center_z,
                    size,
                } => {
                    let d = dimension::clamp(dim) as usize;
                    self.borders_by_dim[d].push((tick, center_x, center_z, size));
                }
                ReplayEvent::Death {
                    tick,
                    victim,
                    killer,
                    dim,
                    x,
                    y,
                    z,
                } => {
                    let d = dimension::clamp(dim);
                    let w = &self.worlds[d as usize];
                    deaths.push(MetaDeath {
                        tick,
                        victim,
                        killer: if killer == u16::MAX { None } else { Some(killer) },
                        dim: d,
                        x: x - w.origin_x as f32,
                        y,
                        z: z - w.origin_z as f32,
                    });
                }
                ReplayEvent::Damage {
                    tick,
                    victim,
                    attacker,
                    amount_tenths,
                    is_crit,
                    blocked,
                } => {
                    if blocked {
                        if let Some(v) = self.blocks_by_slot.get_mut(victim as usize) {
                            v.push(tick);
                        }
                    } else if let Some(v) = self.hurts_by_slot.get_mut(victim as usize) {
                        v.push(tick);
                    }
                    if attacker != u16::MAX
                        && let Some(v) = self.swings_by_slot.get_mut(attacker as usize)
                    {
                        v.push(tick);
                    }
                    hits.push(MetaHit {
                        tick,
                        victim,
                        attacker: if attacker == u16::MAX {
                            None
                        } else {
                            Some(attacker)
                        },
                        damage: amount_tenths as f32 * 0.1,
                        crit: is_crit,
                        blocked,
                    });
                }
                ReplayEvent::Swing { tick, slot, .. } => {
                    if let Some(v) = self.swings_by_slot.get_mut(slot as usize) {
                        v.push(tick);
                    }
                }
            }
        }
        for v in &mut self.swings_by_slot {
            v.sort_unstable();
        }
        for v in &mut self.hurts_by_slot {
            v.sort_unstable();
        }
        for v in &mut self.blocks_by_slot {
            v.sort_unstable();
        }
        for b in &mut self.borders_by_dim {
            b.sort_by_key(|x| x.0);
        }

        let mut items = std::collections::BTreeMap::new();
        for p in &rep.poses {
            for &id in &[
                p.held_item,
                p.off_hand,
                p.armor[0],
                p.armor[1],
                p.armor[2],
                p.armor[3],
            ] {
                if id != 0 {
                    items.entry(id).or_insert_with(|| mesher::item_name(id));
                }
            }
        }
        for d in &rep.inv_deltas {
            for id in [d.old_item.item_id, d.new_item.item_id] {
                if id != 0 {
                    items.entry(id).or_insert_with(|| mesher::item_name(id));
                }
            }
        }
        let item_meta: Vec<MetaItemMeta> = rep
            .item_meta
            .iter()
            .map(|m| MetaItemMeta {
                name: m.custom_name.clone(),
                detail: m.detail.clone(),
                glint: (m.flags & item_meta_flags::GLINT) != 0,
            })
            .collect();
        let has_inventory = !rep.inv_deltas.is_empty() || !rep.hud_deltas.is_empty();

        let pve_meta: serde_json::Value = if rep.meta_json.trim().is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(&rep.meta_json).unwrap_or(serde_json::Value::Null)
        };

        let meta_dim = pve_meta
            .get("dimension")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let detected_dim = if self.dims_mask > 1 {
            dimension::name(self.active_dim as u8)
        } else if meta_dim == "nether"
            || rep.header.mode.contains("nether")
            || rep.header.round_id.contains("nether")
        {
            "nether"
        } else if meta_dim == "end"
            || rep.header.mode.contains("end")
            || rep.header.round_id.contains("end_")
        {
            "end"
        } else if meta_dim == "overworld" {
            "overworld"
        } else {
            self.worlds[self.active_dim].detect_dimension()
        };
        self.single_dim_theme = detected_dim;

        let dimensions: Vec<&'static str> = if self.dims_mask > 1 {
            (0..3u8)
                .filter(|&d| (self.dims_mask & (1 << d)) != 0)
                .map(dimension::name)
                .collect()
        } else {
            vec![detected_dim]
        };

        let markers: Vec<MetaMarker> = rep
            .markers
            .iter()
            .map(|m| MetaMarker {
                tick: m.tick,
                kind: m.kind.clone(),
                label: m.label.clone(),
            })
            .collect();

        let aw = self.active_world();
        let meta = MetaJson {
            round_id: rep.header.round_id.clone(),
            mode: rep.header.mode.clone(),
            dimension: detected_dim,
            dimensions,
            dimensions_mask: self.dims_mask,
            started_at_ms: rep.header.started_at_ms,
            duration_ticks: rep.header.duration_ticks,
            origin_x: if self.arena_loaded { aw.origin_x } else { rep.header.origin_x },
            origin_z: if self.arena_loaded { aw.origin_z } else { rep.header.origin_z },
            half_size: rep.header.half_size,
            min_y: aw.min_y,
            max_y: aw.max_y,
            delta_count: rep.deltas.len(),
            pose_count: rep.poses.len(),
            projectile_count: rep.projectiles.len(),
            mob_count: self.mobs_by_id.len(),
            has_arena: self.arena_loaded,
            has_inventory,
            inv_delta_count: rep.inv_deltas.len(),
            arena_sha256: hex_sha256(&rep.header.arena_sha256),
            roster: rep
                .header
                .roster
                .iter()
                .map(|r| MetaRoster {
                    slot: r.slot,
                    name: r.name.clone(),
                    color: format!("#{:06x}", r.team_color_rgb & 0xFFFFFF),
                })
                .collect(),
            deaths,
            hits,
            markers,
            pve_meta,
            items,
            item_meta,
            seeds: [
                rep.header.seeds[0].to_string(),
                rep.header.seeds[1].to_string(),
                rep.header.seeds[2].to_string(),
            ],
        };
        self.meta_json = serde_json::to_vec(&meta).unwrap_or_default();
        self.rebuild_minimap();
    }

    fn load_arena_into_worlds(&mut self, arena: &ArenaSnapshot) {
        self.delta_cursor = 0;
        for d in 0..3 {
            self.worlds[d].load_arena_for_dim(arena, d as u8);
        }
        self.arena_loaded = true;
    }

    fn load_replay_bytes(&mut self, bytes: &[u8]) -> i32 {
        match ReplayFile::decode_gzip(bytes) {
            Ok(rep) => {
                self.active_dim = 0;
                self.delta_cursor = 0;
                if let Some(ref arena) = rep.embedded_arena {
                    self.load_arena_into_worlds(arena);
                } else {
                    for w in &mut self.worlds {
                        *w = WorldStore::default();
                        w.origin_x = rep.header.origin_x;
                        w.origin_z = rep.header.origin_z;
                    }
                    self.arena_loaded = false;
                }
                self.replay = Some(rep);
                self.rebuild_meta_and_indices();
                0
            }
            Err(_) => -1,
        }
    }

    fn load_arena_bytes(&mut self, bytes: &[u8]) -> i32 {
        match ArenaSnapshot::decode_gzip(bytes) {
            Ok(arena) => {
                self.load_arena_into_worlds(&arena);
                self.rebuild_meta_and_indices();
                0
            }
            Err(_) => -1,
        }
    }

    /// Incrementally merge an 8×8-chunk region tile `.bcarena` into the worlds
    /// without clearing already-loaded tiles, replaying already-applied deltas
    /// inside newly loaded chunks. Returns number of chunks added (`>= 0`) or `-1`.
    fn load_arena_tile_bytes(&mut self, bytes: &[u8]) -> i32 {
        let Ok(arena) = ArenaSnapshot::decode_gzip(bytes) else {
            return -1;
        };
        let deltas_prefix: &[beichen_replay::BlockDelta] = self
            .replay
            .as_ref()
            .map(|r| &r.deltas[..self.delta_cursor.min(r.deltas.len())])
            .unwrap_or(&[]);
        let mut added = 0u32;
        for d in 0..3 {
            let n = self.worlds[d].merge_arena_tile(&arena, d as u8, deltas_prefix);
            if n > 0 {
                added += n;
                self.dims_mask |= 1u8 << d;
            }
        }
        self.arena_loaded = true;
        added as i32
    }

    fn evict_far_chunks(&mut self, center_cx: i32, center_cz: i32, max_dist: i32) -> u32 {
        self.worlds[self.active_dim].evict_far_chunks(center_cx, center_cz, max_dist)
    }

    fn build_lod_skirt(&mut self) -> u32 {
        let is_nether = self.active_dim == dimension::NETHER as usize
            || (self.dims_mask <= 1 && self.single_dim_theme == "nether");
        let (verts, idxs) = self.worlds[self.active_dim].build_lod_skirt(is_nether);
        self.lod_verts = verts;
        self.lod_indices = idxs;
        self.lod_indices.len() as u32
    }

    fn set_dimension(&mut self, dim: u32) -> u32 {
        let d = (dim.min(2)) as usize;
        if d != self.active_dim {
            self.active_dim = d;
            self.worlds[d].mark_all_dirty();
            self.rebuild_minimap();
        }
        self.worlds[self.active_dim].dirty.len() as u32
    }

    fn seek_tick(&mut self, tick: u32) -> u32 {
        let Some(ref rep) = self.replay else {
            return 0;
        };

        // v6: Always sync bidirectional inventory & HUD cursors even before arena loads.
        let mut inv_changed = false;
        let inv_deltas = &rep.inv_deltas;
        while self.inv_cursor < inv_deltas.len() && inv_deltas[self.inv_cursor].tick <= tick {
            let d = inv_deltas[self.inv_cursor];
            if let Some(inv) = self.player_inv.get_mut(d.player_slot as usize)
                && (d.inv_slot as usize) < INV_SLOTS
            {
                inv[d.inv_slot as usize] = d.new_item;
                inv_changed = true;
            }
            self.inv_cursor += 1;
        }
        while self.inv_cursor > 0 && inv_deltas[self.inv_cursor - 1].tick > tick {
            self.inv_cursor -= 1;
            let d = inv_deltas[self.inv_cursor];
            if let Some(inv) = self.player_inv.get_mut(d.player_slot as usize)
                && (d.inv_slot as usize) < INV_SLOTS
            {
                inv[d.inv_slot as usize] = d.old_item;
                inv_changed = true;
            }
        }
        let hud_deltas = &rep.hud_deltas;
        while self.hud_cursor < hud_deltas.len() && hud_deltas[self.hud_cursor].tick <= tick {
            let h = hud_deltas[self.hud_cursor];
            if let Some(st) = self.player_hud.get_mut(h.player_slot as usize) {
                *st = h.new;
                inv_changed = true;
            }
            self.hud_cursor += 1;
        }
        while self.hud_cursor > 0 && hud_deltas[self.hud_cursor - 1].tick > tick {
            self.hud_cursor -= 1;
            let h = hud_deltas[self.hud_cursor];
            if let Some(st) = self.player_hud.get_mut(h.player_slot as usize) {
                *st = h.old;
                inv_changed = true;
            }
        }
        if inv_changed {
            self.inv_rev = self.inv_rev.wrapping_add(1);
        }

        let deltas = &rep.deltas;
        while self.delta_cursor < deltas.len() && deltas[self.delta_cursor].tick <= tick {
            let d = deltas[self.delta_cursor];
            if self.arena_loaded {
                let wi = dimension::clamp(d.dim) as usize;
                self.worlds[wi].set_block_in_loaded_chunk(d.x, d.y as i32, d.z, d.new_state);
            }
            self.delta_cursor += 1;
        }
        while self.delta_cursor > 0 && deltas[self.delta_cursor - 1].tick > tick {
            self.delta_cursor -= 1;
            if self.arena_loaded {
                let d = deltas[self.delta_cursor];
                let wi = dimension::clamp(d.dim) as usize;
                self.worlds[wi].set_block_in_loaded_chunk(d.x, d.y as i32, d.z, d.old_state);
            }
        }
        if !self.arena_loaded {
            return 0;
        }
        self.worlds[self.active_dim].dirty.len() as u32
    }

    fn sample_player_inv(&mut self, slot: usize) -> u32 {
        let Some(inv) = self.player_inv.get(slot) else {
            return 0;
        };
        let hud = self.player_hud.get(slot).copied().unwrap_or_default();
        self.inv_out[0] = hud.selected_hotbar as u32;
        self.inv_out[1] = hud.food as u32;
        self.inv_out[2] = hud.xp_level as u32;
        for (i, st) in inv.iter().enumerate() {
            let o = 3 + i * 3;
            self.inv_out[o] = st.item_id as u32;
            self.inv_out[o + 1] = st.count as u32;
            self.inv_out[o + 2] = st.meta_id as u32;
        }
        1
    }

    fn pack_meshes(&mut self, meshes: Vec<crate::mesher::SectionMesh>) -> u32 {
        self.batch_descs.clear();
        self.batch_verts.clear();
        self.batch_indices.clear();
        let count = meshes.len() as u32;
        for m in meshes {
            let op_v_off = self.batch_verts.len() as i32;
            let op_v_len = m.opaque_verts.len() as i32;
            self.batch_verts.extend_from_slice(&m.opaque_verts);

            let op_i_off = self.batch_indices.len() as i32;
            let op_i_len = m.opaque_indices.len() as i32;
            self.batch_indices.extend_from_slice(&m.opaque_indices);

            let tr_v_off = self.batch_verts.len() as i32;
            let tr_v_len = m.trans_verts.len() as i32;
            self.batch_verts.extend_from_slice(&m.trans_verts);

            let tr_i_off = self.batch_indices.len() as i32;
            let tr_i_len = m.trans_indices.len() as i32;
            self.batch_indices.extend_from_slice(&m.trans_indices);

            self.batch_descs.extend_from_slice(&[
                m.cx, m.sy, m.cz, op_v_off, op_v_len, op_i_off, op_i_len, tr_v_off, tr_v_len,
                tr_i_off, tr_i_len,
            ]);
        }
        count
    }

    fn mesh_dirty(&mut self, budget: usize) -> u32 {
        let meshes = self.worlds[self.active_dim].mesh_dirty(budget);
        self.pack_meshes(meshes)
    }

    fn mesh_dirty_near(&mut self, cx: i32, cz: i32, max_dist: i32, budget: usize) -> u32 {
        let meshes = self.worlds[self.active_dim].mesh_dirty_near(cx, cz, max_dist, budget);
        self.pack_meshes(meshes)
    }

    fn recent_progress(events: &[u32], tick_f: f32, duration_ticks: f32) -> f32 {
        let idx = events.partition_point(|&t| (t as f32) <= tick_f);
        if idx == 0 {
            return 0.0;
        }
        let dt = tick_f - events[idx - 1] as f32;
        if dt >= 0.0 && dt < duration_ticks {
            (dt / duration_ticks).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn sample_poses(&mut self, tick_f: f32) -> u32 {
        self.pose_out.clear();
        let mut count = 0u32;
        for (slot, samples) in self.poses_by_slot.iter().enumerate() {
            if samples.is_empty() {
                continue;
            }
            let idx = samples.partition_point(|s| (s.tick as f32) <= tick_f);
            let (p0, p1, t, speed) = if idx == 0 {
                (samples[0], samples[0], 0.0f32, 0.0f32)
            } else if idx >= samples.len() {
                let last = samples[samples.len() - 1];
                (last, last, 0.0f32, 0.0f32)
            } else {
                let a = samples[idx - 1];
                let b = samples[idx];
                let dim_a = pose_flags::dim_of(a.flags);
                let dim_b = pose_flags::dim_of(b.flags);
                let span = (b.tick - a.tick).max(1) as f32;
                let frac = ((tick_f - a.tick as f32) / span).clamp(0.0, 1.0);
                let dx = b.x - a.x;
                let dy = b.y - a.y;
                let dz = b.z - a.z;
                // Never interpolate across a portal transition or huge teleport (>16b/step).
                if dim_a != dim_b || dx * dx + dy * dy + dz * dz > 256.0 {
                    (a, a, 0.0, 0.0)
                } else {
                    let horiz_speed = (dx * dx + dz * dz).sqrt() * (20.0 / span);
                    (a, b, frac, horiz_speed)
                }
            };
            let p_dim = dimension::clamp(pose_flags::dim_of(p0.flags)) as usize;
            let ox = self.worlds[p_dim].origin_x as f32;
            let oz = self.worlds[p_dim].origin_z as f32;
            let x = p0.x + (p1.x - p0.x) * t - ox;
            let y = p0.y + (p1.y - p0.y) * t;
            let z = p0.z + (p1.z - p0.z) * t - oz;
            let dyaw = ((p1.yaw - p0.yaw + 540.0) % 360.0) - 180.0;
            let yaw = p0.yaw + dyaw * t;
            let pitch = p0.pitch + (p1.pitch - p0.pitch) * t;

            let mut swing_prog = Self::recent_progress(&self.swings_by_slot[slot], tick_f, 6.0);
            if swing_prog == 0.0 && (p0.flags & pose_flags::SWINGING) != 0 {
                swing_prog = ((tick_f * 0.18).fract()).max(0.05);
            }
            let mut hurt_prog = Self::recent_progress(&self.hurts_by_slot[slot], tick_f, 10.0);
            if hurt_prog == 0.0 && (p0.flags & pose_flags::HURT) != 0 {
                hurt_prog = 0.25;
            }
            let block_prog = Self::recent_progress(&self.blocks_by_slot[slot], tick_f, 8.0);

            self.pose_out.extend_from_slice(&[
                slot as f32,
                x,
                y,
                z,
                yaw,
                pitch,
                p0.flags as f32,
                p0.hp_half as f32,
                p0.absorption as f32,
                p0.held_item as f32,
                p0.off_hand as f32,
                p0.armor[0] as f32,
                p0.armor[1] as f32,
                p0.armor[2] as f32,
                p0.armor[3] as f32,
                swing_prog,
                hurt_prog,
                block_prog,
                speed,
            ]);
            count += 1;
        }
        count
    }

    fn sample_projectiles(&mut self, tick_f: f32) -> u32 {
        self.proj_out.clear();
        let active_d = self.active_dim as u8;
        let ox = self.worlds[self.active_dim].origin_x as f32;
        let oz = self.worlds[self.active_dim].origin_z as f32;
        let mut count = 0u32;
        for track in &self.projectiles_by_id {
            if track.is_empty() {
                continue;
            }
            let first = track[0];
            let last = track[track.len() - 1];
            if tick_f < first.tick as f32 || tick_f > last.tick as f32 + 1.0 {
                continue;
            }
            let idx = track.partition_point(|s| (s.tick as f32) <= tick_f);
            let (a, b, t) = if idx == 0 {
                (first, first, 0.0)
            } else if idx >= track.len() {
                (last, last, 0.0)
            } else {
                let s0 = track[idx - 1];
                let s1 = track[idx];
                if s0.dim != s1.dim {
                    (s0, s0, 0.0)
                } else {
                    let span = (s1.tick - s0.tick).max(1) as f32;
                    (s0, s1, ((tick_f - s0.tick as f32) / span).clamp(0.0, 1.0))
                }
            };
            if a.dim != active_d {
                continue;
            }
            let x = a.x + (b.x - a.x) * t - ox;
            let y = a.y + (b.y - a.y) * t;
            let z = a.z + (b.z - a.z) * t - oz;
            let dyaw = ((b.yaw - a.yaw + 540.0) % 360.0) - 180.0;
            let yaw = a.yaw + dyaw * t;
            let pitch = a.pitch + (b.pitch - a.pitch) * t;
            self.proj_out.extend_from_slice(&[
                a.entity_id as f32,
                a.kind as f32,
                x,
                y,
                z,
                yaw,
                pitch,
            ]);
            count += 1;
        }
        count
    }

    fn sample_mobs(&mut self, tick_f: f32) -> u32 {
        self.mob_out.clear();
        let active_d = self.active_dim as u8;
        let ox = self.worlds[self.active_dim].origin_x as f32;
        let oz = self.worlds[self.active_dim].origin_z as f32;
        let mut count = 0u32;
        for track in &self.mobs_by_id {
            if track.is_empty() {
                continue;
            }
            let first = track[0];
            let last = track[track.len() - 1];
            // Mobs are sampled at 10 Hz (PvE/Meetups) or 5 Hz (UHC); allow 5.5-tick grace.
            if tick_f < first.tick as f32 - 0.5 || tick_f > last.tick as f32 + 5.5 {
                continue;
            }
            let idx = track.partition_point(|s| (s.tick as f32) <= tick_f);
            let (a, b, t) = if idx == 0 {
                (first, first, 0.0)
            } else if idx >= track.len() {
                (last, last, 0.0)
            } else {
                let s0 = track[idx - 1];
                let s1 = track[idx];
                let span = (s1.tick - s0.tick).max(1) as f32;
                let dx = s1.x - s0.x;
                let dy = s1.y - s0.y;
                let dz = s1.z - s0.z;
                if s0.dim != s1.dim || dx * dx + dy * dy + dz * dz > 64.0 || span > 12.0 {
                    (s0, s0, 0.0)
                } else {
                    (s0, s1, ((tick_f - s0.tick as f32) / span).clamp(0.0, 1.0))
                }
            };
            if a.dim != active_d {
                continue;
            }
            let x = a.x + (b.x - a.x) * t - ox;
            let y = a.y + (b.y - a.y) * t;
            let z = a.z + (b.z - a.z) * t - oz;
            let dyaw = ((b.yaw - a.yaw + 540.0) % 360.0) - 180.0;
            let yaw = a.yaw + dyaw * t;
            self.mob_out.extend_from_slice(&[
                a.entity_id as f32,
                a.kind as f32,
                x,
                y,
                z,
                yaw,
                a.hp_half as f32,
                a.max_hp_half as f32,
                a.flags as f32,
            ]);
            count += 1;
        }
        count
    }

    fn sample_border(&mut self, tick_f: f32) {
        let ox = self.worlds[self.active_dim].origin_x as f32;
        let oz = self.worlds[self.active_dim].origin_z as f32;
        let borders = if !self.borders_by_dim[self.active_dim].is_empty() {
            &self.borders_by_dim[self.active_dim]
        } else {
            &self.borders_by_dim[0]
        };
        if borders.is_empty() {
            let sz = self
                .replay
                .as_ref()
                .map(|r| (r.header.half_size as f32) * 2.0)
                .unwrap_or(200.0);
            self.border_out = [0.0, 0.0, sz];
            return;
        }
        let idx = borders.partition_point(|b| (b.0 as f32) <= tick_f);
        if idx == 0 {
            let b = borders[0];
            self.border_out = [b.1 - ox, b.2 - oz, b.3];
        } else if idx >= borders.len() {
            let b = borders[borders.len() - 1];
            self.border_out = [b.1 - ox, b.2 - oz, b.3];
        } else {
            let a = borders[idx - 1];
            let b = borders[idx];
            let span = (b.0 - a.0).max(1) as f32;
            let t = ((tick_f - a.0 as f32) / span).clamp(0.0, 1.0);
            self.border_out = [
                a.1 + (b.1 - a.1) * t - ox,
                a.2 + (b.2 - a.2) * t - oz,
                a.3 + (b.3 - a.3) * t,
            ];
        }
    }

    fn build_trail(&mut self, slot: usize, up_to_tick: u32, window_ticks: u32) -> u32 {
        self.trail_out.clear();
        let Some(samples) = self.poses_by_slot.get(slot) else {
            return 0;
        };
        let min_tick = up_to_tick.saturating_sub(window_ticks);
        let active_d = self.active_dim as u8;
        let ox = self.worlds[self.active_dim].origin_x as f32;
        let oz = self.worlds[self.active_dim].origin_z as f32;
        let mut count = 0u32;
        for s in samples {
            if s.tick < min_tick {
                continue;
            }
            if s.tick > up_to_tick {
                break;
            }
            if pose_flags::dim_of(s.flags) != active_d {
                // Reset trail segment if player came from another dimension within window.
                self.trail_out.clear();
                count = 0;
                continue;
            }
            self.trail_out.push(s.x - ox);
            self.trail_out.push(s.y + 0.25);
            self.trail_out.push(s.z - oz);
            count += 1;
        }
        count
    }
}

thread_local! {
    static ENGINE: RefCell<Engine> = RefCell::new(Engine::new());
}

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        unsafe {
            let _ = Vec::from_raw_parts(ptr, 0, len);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn atlas_width() -> u32 {
    ATLAS_W as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn atlas_height() -> u32 {
    ATLAS_H as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn atlas_rgba_ptr() -> *const u8 {
    ENGINE.with(|e| e.borrow().atlas_rgba.as_ptr())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_blocks_json(ptr: *const u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return -2;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    match palette::load_blocks_json(bytes) {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_items_json(ptr: *const u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return -2;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    match palette::load_items_json(bytes) {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_replay(ptr: *const u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return -2;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    ENGINE.with(|e| e.borrow_mut().load_replay_bytes(bytes))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_arena(ptr: *const u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return -2;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    ENGINE.with(|e| e.borrow_mut().load_arena_bytes(bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn meta_json_ptr() -> *const u8 {
    ENGINE.with(|e| e.borrow().meta_json.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn meta_json_len() -> u32 {
    ENGINE.with(|e| e.borrow().meta_json.len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn dimensions_mask() -> u32 {
    ENGINE.with(|e| e.borrow().dims_mask as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn active_dimension() -> u32 {
    ENGINE.with(|e| e.borrow().active_dim as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn set_dimension(dim: u32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().set_dimension(dim))
}

#[unsafe(no_mangle)]
pub extern "C" fn set_cut_y(cut_y: i32) -> u32 {
    ENGINE.with(|e| {
        let mut eng = e.borrow_mut();
        eng.active_world_mut().set_cut_y(cut_y);
        eng.active_world().dirty.len() as u32
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn has_ceiling(rx: f32, ry: f32, rz: f32) -> u32 {
    ENGINE.with(|e| {
        let eng = e.borrow();
        let w = eng.active_world();
        let wx = (rx + w.origin_x as f32).floor() as i32;
        let wy = ry.floor() as i32;
        let wz = (rz + w.origin_z as f32).floor() as i32;
        u32::from(w.has_ceiling(wx, wy, wz))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn minimap_rgba_ptr() -> *const u8 {
    ENGINE.with(|e| e.borrow().minimap_rgba.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn minimap_size() -> u32 {
    ENGINE.with(|e| e.borrow().minimap_size as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn seek_tick(tick: u32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().seek_tick(tick))
}

#[unsafe(no_mangle)]
pub extern "C" fn dirty_count() -> u32 {
    ENGINE.with(|e| e.borrow().active_world().dirty.len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn mesh_dirty(budget: u32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().mesh_dirty(budget as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn mesh_dirty_near(
    center_cx: i32,
    center_cz: i32,
    max_dist: i32,
    budget: u32,
) -> u32 {
    ENGINE.with(|e| {
        e.borrow_mut()
            .mesh_dirty_near(center_cx, center_cz, max_dist, budget as usize)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn mark_chunk_dirty(cx: i32, cz: i32) {
    ENGINE.with(|e| e.borrow_mut().active_world_mut().mark_chunk_dirty(cx, cz));
}

#[unsafe(no_mangle)]
pub extern "C" fn batch_descs_ptr() -> *const i32 {
    ENGINE.with(|e| e.borrow().batch_descs.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn batch_verts_ptr() -> *const f32 {
    ENGINE.with(|e| e.borrow().batch_verts.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn batch_indices_ptr() -> *const u32 {
    ENGINE.with(|e| e.borrow().batch_indices.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sample_poses(tick_f: f32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().sample_poses(tick_f))
}

#[unsafe(no_mangle)]
pub extern "C" fn poses_ptr() -> *const f32 {
    ENGINE.with(|e| e.borrow().pose_out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sample_projectiles(tick_f: f32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().sample_projectiles(tick_f))
}

#[unsafe(no_mangle)]
pub extern "C" fn projectiles_ptr() -> *const f32 {
    ENGINE.with(|e| e.borrow().proj_out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sample_mobs(tick_f: f32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().sample_mobs(tick_f))
}

#[unsafe(no_mangle)]
pub extern "C" fn mobs_ptr() -> *const f32 {
    ENGINE.with(|e| e.borrow().mob_out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sample_border(tick_f: f32) -> *const f32 {
    ENGINE.with(|e| {
        let mut eng = e.borrow_mut();
        eng.sample_border(tick_f);
        eng.border_out.as_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn build_trail(slot: u32, up_to_tick: u32, window_ticks: u32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().build_trail(slot as usize, up_to_tick, window_ticks))
}

#[unsafe(no_mangle)]
pub extern "C" fn trail_ptr() -> *const f32 {
    ENGINE.with(|e| e.borrow().trail_out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn has_inventory() -> u32 {
    ENGINE.with(|e| {
        let eng = e.borrow();
        let has = eng
            .replay
            .as_ref()
            .is_some_and(|r| !r.inv_deltas.is_empty() || !r.hud_deltas.is_empty());
        u32::from(has)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn inv_rev() -> u32 {
    ENGINE.with(|e| e.borrow().inv_rev)
}

#[unsafe(no_mangle)]
pub extern "C" fn sample_player_inv(slot: u32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().sample_player_inv(slot as usize))
}

#[unsafe(no_mangle)]
pub extern "C" fn player_inv_ptr() -> *const u32 {
    ENGINE.with(|e| e.borrow().inv_out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn load_arena_tile(ptr: *const u8, len: usize) -> i32 {
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    ENGINE.with(|e| e.borrow_mut().load_arena_tile_bytes(bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn evict_far_chunks(center_cx: i32, center_cz: i32, max_dist: i32) -> u32 {
    ENGINE.with(|e| e.borrow_mut().evict_far_chunks(center_cx, center_cz, max_dist))
}

#[unsafe(no_mangle)]
pub extern "C" fn loaded_chunk_count() -> u32 {
    ENGINE.with(|e| e.borrow().active_world().loaded_chunk_count())
}

#[unsafe(no_mangle)]
pub extern "C" fn build_lod_skirt() -> u32 {
    ENGINE.with(|e| e.borrow_mut().build_lod_skirt())
}

#[unsafe(no_mangle)]
pub extern "C" fn lod_verts_ptr() -> *const f32 {
    ENGINE.with(|e| e.borrow().lod_verts.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn lod_verts_len() -> u32 {
    ENGINE.with(|e| e.borrow().lod_verts.len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn lod_indices_ptr() -> *const u32 {
    ENGINE.with(|e| e.borrow().lod_indices.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn lod_indices_len() -> u32 {
    ENGINE.with(|e| e.borrow().lod_indices.len() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_replay::{
        ArenaChunk, ArenaSection, BlockDelta, MobSample, ReplayHeader, ReplayMarker, RosterEntry,
        SECTION_VOXELS, mob_kind,
    };

    #[test]
    fn wasm_engine_meshes_scrubs_and_samples_mobs() {
        let mut eng = Engine::new();
        assert_eq!(eng.atlas_rgba.len(), ATLAS_W * ATLAS_H * 4);

        let mut voxels = [0u16; SECTION_VOXELS];
        for z in 0..16 {
            for x in 0..16 {
                voxels[(z << 4) | x] = 1;
            }
        }
        let arena = ArenaSnapshot {
            mc_data_version: 4700,
            origin_x: 8,
            origin_z: 8,
            min_cx: 0,
            max_cx: 0,
            min_cz: 0,
            max_cz: 0,
            chunks: vec![ArenaChunk {
                dim: dimension::OVERWORLD,
                cx: 0,
                cz: 0,
                biomes_4x4: [0; 16],
                sections: vec![ArenaSection::from_voxels(4, &voxels).unwrap()],
            }],
        };
        let rep = ReplayFile {
            header: ReplayHeader {
                mc_data_version: 4700,
                round_id: "pve-r1".into(),
                mode: "pve".into(),
                started_at_ms: 0,
                duration_ticks: 100,
                origin_x: 8,
                origin_z: 8,
                half_size: 32,
                arena_sha256: arena.sha256(),
                roster: vec![RosterEntry {
                    slot: 0,
                    uuid: [7; 16],
                    name: "PlayerOne".into(),
                    team_color_rgb: 0xef4444,
                }],
                seeds: [0; 3],
            },
            deltas: vec![BlockDelta {
                tick: 20,
                dim: dimension::OVERWORLD,
                x: 5,
                y: 65,
                z: 5,
                old_state: 0,
                new_state: 1,
            }],
            poses: vec![],
            events: vec![],
            projectiles: vec![],
            mobs: vec![
                MobSample {
                    tick: 0,
                    entity_id: 99,
                    kind: mob_kind::PIGLIN_BRUTE,
                    dim: dimension::OVERWORLD,
                    x: 10.0,
                    y: 65.0,
                    z: 10.0,
                    yaw: 90.0,
                    hp_half: 50,
                    max_hp_half: 50,
                    flags: 0,
                },
                MobSample {
                    tick: 10,
                    entity_id: 99,
                    kind: mob_kind::PIGLIN_BRUTE,
                    dim: dimension::OVERWORLD,
                    x: 14.0,
                    y: 65.0,
                    z: 10.0,
                    yaw: 90.0,
                    hp_half: 40,
                    max_hp_half: 50,
                    flags: 1,
                },
            ],
            markers: vec![ReplayMarker {
                tick: 20,
                kind: "gold".into(),
                label: "Oro 1/4".into(),
            }],
            meta_json: r#"{"dimension":"nether","structure_name":"Bastion Treasure","score":1800}"#.into(),
            embedded_arena: None,
            item_meta: vec![],
            inv_deltas: vec![],
            hud_deltas: vec![],
        };
        let rep_gz = rep.encode_gzip().unwrap();
        let arena_gz = arena.encode_gzip().unwrap();
        assert_eq!(eng.load_replay_bytes(&rep_gz), 0);
        assert!(!eng.arena_loaded);
        assert_eq!(eng.load_arena_bytes(&arena_gz), 0);
        assert!(eng.arena_loaded);
        assert_eq!(eng.mesh_dirty(64), 1);

        // Interpolated mob at tick 5 -> x = 12.0 - origin_x(8) = 4.0
        assert_eq!(eng.sample_mobs(5.0), 1);
        assert!((eng.mob_out[2] - 4.0).abs() < 0.05);
        assert_eq!(eng.mob_out[1] as u16, mob_kind::PIGLIN_BRUTE);
    }

    #[test]
    fn wasm_engine_multidim_uhc_switching_and_near_meshing() {
        let mut eng = Engine::new();
        let mut voxels = [0u16; SECTION_VOXELS];
        for z in 0..16 {
            for x in 0..16 {
                voxels[(z << 4) | x] = 1;
            }
        }
        let sec = ArenaSection::from_voxels(4, &voxels).unwrap();
        let arena = ArenaSnapshot {
            mc_data_version: 4700,
            origin_x: 0,
            origin_z: 0,
            min_cx: -50,
            max_cx: 50,
            min_cz: -50,
            max_cz: 50,
            chunks: vec![
                ArenaChunk {
                    dim: dimension::OVERWORLD,
                    cx: 0,
                    cz: 0,
                    biomes_4x4: [0; 16],
                    sections: vec![sec.clone()],
                },
                ArenaChunk {
                    dim: dimension::OVERWORLD,
                    cx: 50,
                    cz: 50,
                    biomes_4x4: [0; 16],
                    sections: vec![sec.clone()],
                },
                ArenaChunk {
                    dim: dimension::NETHER,
                    cx: 2,
                    cz: 2,
                    biomes_4x4: [0; 16],
                    sections: vec![sec],
                },
            ],
        };
        let rep = ReplayFile {
            header: ReplayHeader {
                mc_data_version: 4700,
                round_id: "uhc-multi-1".into(),
                mode: "uhc".into(),
                started_at_ms: 0,
                duration_ticks: 200,
                origin_x: 0,
                origin_z: 0,
                half_size: 1000,
                arena_sha256: arena.sha256(),
                roster: vec![RosterEntry {
                    slot: 0,
                    uuid: [9; 16],
                    name: "PlayerOne".into(),
                    team_color_rgb: 0xef4444,
                }],
                seeds: [0; 3],
            },
            deltas: vec![],
            poses: vec![
                PoseSample {
                    tick: 0,
                    slot: 0,
                    x: 8.0,
                    y: 65.0,
                    z: 8.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    flags: pose_flags::with_dim(pose_flags::ALIVE, dimension::OVERWORLD),
                    hp_half: 20,
                    absorption: 0,
                    held_item: 0,
                    off_hand: 0,
                    armor: [0; 4],
                },
                PoseSample {
                    tick: 50,
                    slot: 0,
                    x: 34.0,
                    y: 70.0,
                    z: 34.0,
                    yaw: 90.0,
                    pitch: 0.0,
                    flags: pose_flags::with_dim(pose_flags::ALIVE, dimension::NETHER),
                    hp_half: 18,
                    absorption: 0,
                    held_item: 0,
                    off_hand: 0,
                    armor: [0; 4],
                },
            ],
            events: vec![
                ReplayEvent::Border {
                    tick: 0,
                    dim: dimension::OVERWORLD,
                    center_x: 0.0,
                    center_z: 0.0,
                    size: 2000.0,
                },
                ReplayEvent::Border {
                    tick: 0,
                    dim: dimension::NETHER,
                    center_x: 0.0,
                    center_z: 0.0,
                    size: 250.0,
                },
            ],
            projectiles: vec![],
            mobs: vec![MobSample {
                tick: 50,
                entity_id: 7,
                kind: mob_kind::BLAZE,
                dim: dimension::NETHER,
                x: 36.0,
                y: 70.0,
                z: 36.0,
                yaw: 0.0,
                hp_half: 20,
                max_hp_half: 20,
                flags: 0,
            }],
            markers: vec![],
            meta_json: r#"{"kind":"uhc","team_mode":"FFA"}"#.into(),
            embedded_arena: Some(arena),
            item_meta: vec![],
            inv_deltas: vec![],
            hud_deltas: vec![],
        };
        let gz = rep.encode_gzip().unwrap();
        assert_eq!(eng.load_replay_bytes(&gz), 0);
        assert_eq!(eng.dims_mask, 0b011); // Overworld + Nether
        assert_eq!(eng.minimap_size, 256); // Large UHC minimap!

        // Near meshing at chunk (0,0) radius 10 only meshes (0,0), skipping far (50,50).
        assert_eq!(eng.mesh_dirty_near(0, 0, 10, 64), 1);
        assert_eq!(eng.active_world().dirty.len(), 1); // (50,50) still dirty until camera nears it

        // Overworld has 0 mobs and border = 2000.
        assert_eq!(eng.sample_mobs(50.0), 0);
        eng.sample_border(50.0);
        assert!((eng.border_out[2] - 2000.0).abs() < 0.1);

        // Portal transition does NOT interpolate OW(8,8) -> Nether(34,34) at tick 25!
        assert_eq!(eng.sample_poses(25.0), 1);
        assert!((eng.pose_out[1] - 8.0).abs() < 0.01);
        assert_eq!(pose_flags::dim_of(eng.pose_out[6] as u16), dimension::OVERWORLD);

        // Switch active dimension to Nether -> blaze appears, border = 250, Nether chunk meshes!
        assert_eq!(eng.set_dimension(dimension::NETHER as u32), 1);
        assert_eq!(eng.sample_mobs(50.0), 1);
        eng.sample_border(50.0);
        assert!((eng.border_out[2] - 250.0).abs() < 0.1);
        assert_eq!(eng.mesh_dirty_near(2, 2, 10, 64), 1);
    }

    #[test]
    fn wasm_engine_v6_inventory_and_hud_bidirectional_scrub() {
        use beichen_replay::{HudDelta, InvDelta, ItemMetaEntry};
        let mut eng = Engine::new();
        let rep = ReplayFile {
            header: ReplayHeader {
                mc_data_version: 4700,
                round_id: "uhc-v6-inv".into(),
                mode: "uhc".into(),
                started_at_ms: 0,
                duration_ticks: 100,
                origin_x: 0,
                origin_z: 0,
                half_size: 200,
                arena_sha256: [0; 32],
                roster: vec![RosterEntry {
                    slot: 0,
                    uuid: [1; 16],
                    name: "Alice".into(),
                    team_color_rgb: 0x38bdf8,
                }],
                seeds: [0; 3],
            },
            deltas: vec![],
            poses: vec![],
            events: vec![],
            projectiles: vec![],
            mobs: vec![],
            markers: vec![],
            meta_json: r#"{"kind":"uhc"}"#.into(),
            embedded_arena: None,
            item_meta: vec![ItemMetaEntry {
                custom_name: "Golden Head".into(),
                detail: "Regen III".into(),
                flags: item_meta_flags::GLINT,
            }],
            inv_deltas: vec![
                InvDelta {
                    tick: 0,
                    player_slot: 0,
                    inv_slot: 0,
                    old_item: ItemSlot::EMPTY,
                    new_item: ItemSlot { item_id: 750, count: 1, meta_id: 0 },
                },
                InvDelta {
                    tick: 0,
                    player_slot: 0,
                    inv_slot: 2,
                    old_item: ItemSlot::EMPTY,
                    new_item: ItemSlot { item_id: 803, count: 3, meta_id: 1 },
                },
                InvDelta {
                    tick: 40,
                    player_slot: 0,
                    inv_slot: 2,
                    old_item: ItemSlot { item_id: 803, count: 3, meta_id: 1 },
                    new_item: ItemSlot { item_id: 803, count: 2, meta_id: 1 },
                },
            ],
            hud_deltas: vec![
                HudDelta {
                    tick: 0,
                    player_slot: 0,
                    old: HudState::default(),
                    new: HudState { selected_hotbar: 0, food: 20, xp_level: 1 },
                },
                HudDelta {
                    tick: 40,
                    player_slot: 0,
                    old: HudState { selected_hotbar: 0, food: 20, xp_level: 1 },
                    new: HudState { selected_hotbar: 2, food: 18, xp_level: 5 },
                },
            ],
        };
        let gz = rep.encode_gzip().unwrap();
        assert_eq!(eng.load_replay_bytes(&gz), 0);

        // Scrub forward to tick 0
        eng.seek_tick(0);
        assert_eq!(eng.sample_player_inv(0), 1);
        assert_eq!(eng.inv_out[0], 0); // selected_hotbar
        assert_eq!(eng.inv_out[1], 20); // food
        assert_eq!(eng.inv_out[2], 1); // xp_level
        assert_eq!(eng.inv_out[3 + 2 * 3 + 1], 3); // 3 golden heads in slot 2
        assert_eq!(eng.inv_out[3 + 2 * 3 + 2], 1); // meta_id = 1

        // Scrub forward to tick 50
        eng.seek_tick(50);
        assert_eq!(eng.sample_player_inv(0), 1);
        assert_eq!(eng.inv_out[0], 2); // hotbar slot 2
        assert_eq!(eng.inv_out[1], 18); // food 18
        assert_eq!(eng.inv_out[2], 5); // xp 5
        assert_eq!(eng.inv_out[3 + 2 * 3 + 1], 2); // ate 1 -> 2 left

        // Scrub BACKWARD to tick 10 -> exact rewind!
        eng.seek_tick(10);
        assert_eq!(eng.sample_player_inv(0), 1);
        assert_eq!(eng.inv_out[0], 0);
        assert_eq!(eng.inv_out[1], 20);
        assert_eq!(eng.inv_out[2], 1);
        assert_eq!(eng.inv_out[3 + 2 * 3 + 1], 3);
    }

    #[test]
    fn greedy_meshing_tile_streaming_eviction_and_lod_skirt() {
        let mut eng = Engine::new();
        // Build a flat 16x16 stone slab in chunk (0, 0) and chunk (10, 0).
        let mut flat = [0u16; SECTION_VOXELS];
        for z in 0..16 {
            for x in 0..16 {
                flat[(z << 4) | x] = 1; // stone
            }
        }
        let sec = ArenaSection::from_voxels(4, &flat).unwrap();

        // Replay with a delta at tick 25 inside chunk (10, 0) BEFORE chunk (10, 0) tile streams in!
        let rep = ReplayFile {
            header: ReplayHeader {
                mc_data_version: 4700,
                round_id: "v7-greedy-tile".into(),
                mode: "uhc".into(),
                started_at_ms: 0,
                duration_ticks: 100,
                origin_x: 0,
                origin_z: 0,
                half_size: 512,
                arena_sha256: [0; 32],
                roster: vec![],
                seeds: [111, 222, 333],
            },
            deltas: vec![BlockDelta {
                tick: 25,
                dim: dimension::OVERWORLD,
                x: 165, // chunk (10, 0), lx=5
                y: 64,
                z: 5,
                old_state: 1,
                new_state: 0,
            }],
            poses: vec![],
            events: vec![],
            projectiles: vec![],
            mobs: vec![],
            markers: vec![],
            meta_json: String::new(),
            embedded_arena: None,
            item_meta: vec![],
            inv_deltas: vec![],
            hud_deltas: vec![],
        };
        assert_eq!(eng.load_replay_bytes(&rep.encode_gzip().unwrap()), 0);
        let meta_str = std::str::from_utf8(&eng.meta_json).unwrap();
        assert!(meta_str.contains("\"seeds\":[\"111\",\"222\",\"333\"]"));

        // Tile 1: chunk (0, 0)
        let tile1 = ArenaSnapshot {
            mc_data_version: 4700,
            origin_x: 0,
            origin_z: 0,
            min_cx: 0,
            max_cx: 0,
            min_cz: 0,
            max_cz: 0,
            chunks: vec![ArenaChunk {
                dim: dimension::OVERWORLD,
                cx: 0,
                cz: 0,
                biomes_4x4: [0; 16],
                sections: vec![sec.clone()],
            }],
        };
        assert_eq!(eng.load_arena_tile_bytes(&tile1.encode_gzip().unwrap()), 1);

        // Greedy meshing: a 16x16x1 flat stone slab has 6 outer faces ONLY (6 quads = 36 indices)
        // instead of 256*2 + 64 = 576 quads = 3,456 indices!
        assert_eq!(eng.mesh_dirty(16), 1);
        let op_idx_count = eng.batch_descs[6] as usize;
        assert_eq!(
            op_idx_count, 36,
            "16x16x1 flat slab should greedy-merge into exactly 6 quads (36 indices), got {op_idx_count}"
        );

        // Scrub to tick 50 BEFORE tile 2 arrives -> chunk (10, 0) is unloaded so no ghost chunk!
        eng.seek_tick(50);
        assert_eq!(eng.active_world().loaded_chunk_count(), 1);

        // Stream tile 2: chunk (10, 0). Its delta at tick 25 MUST be applied automatically!
        let tile2 = ArenaSnapshot {
            mc_data_version: 4700,
            origin_x: 0,
            origin_z: 0,
            min_cx: 10,
            max_cx: 10,
            min_cz: 0,
            max_cz: 0,
            chunks: vec![ArenaChunk {
                dim: dimension::OVERWORLD,
                cx: 10,
                cz: 0,
                biomes_4x4: [0; 16],
                sections: vec![sec],
            }],
        };
        assert_eq!(eng.load_arena_tile_bytes(&tile2.encode_gzip().unwrap()), 1);
        assert_eq!(eng.active_world().loaded_chunk_count(), 2);
        assert_eq!(
            eng.active_world().get_block(165, 64, 5),
            0,
            "delta at tick 25 must be replayed onto streamed tile"
        );

        // Build distant heightmap LOD skirt across both loaded chunks (2 chunks * 4 quads * 6 indices = 48)
        let lod_idxs = eng.build_lod_skirt();
        assert_eq!(lod_idxs, 48);
        assert_eq!(eng.lod_verts.len(), 2 * 4 * 4 * 4);

        // Evict far chunks around (0, 0) max_dist 4 -> drops chunk (10, 0)
        assert_eq!(eng.evict_far_chunks(0, 0, 4), 1);
        assert_eq!(eng.active_world().loaded_chunk_count(), 1);
    }
}
