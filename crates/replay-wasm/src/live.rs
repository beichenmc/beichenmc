//! Ordered, projected live batches. BCAR payloads go through load_arena_tile
//! separately; the same world, delta cursor and sample buffers serve both modes.
use super::*;
use beichen_replay::{BlockDelta, ReplayHeader, ReplayMarker, RosterEntry};
use rustc_hash::FxHashSet;
use serde::Deserialize;

const WINDOW: u32 = 120 * 20;
const COMPACT_EVERY: u32 = 5 * 20;
const MAX_SLOTS: usize = 4096;
// A discontinuity in a per-slot track. Never exported as a player.
pub(super) const ABSENT: u16 = u16::MAX;

#[derive(Default)]
pub(super) struct Stream {
    next: u64,
    floor: u32,
    ended: bool,
    tiles: FxHashSet<(u8, i32, i32)>,
    pub(super) map_dirty: bool,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind { Start, Batch, Finish, Cancel }

#[derive(Deserialize)]
struct Player {
    slot: u16,
    name: String,
    x: f32,
    y: f32,
    z: f32,
    yaw: f32,
    pitch: f32,
    hp: f32,
    flags: u16,
    team: u32,
    held: u16,
    dim: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum EventKind { Damage, Death, Win }

#[derive(Deserialize)]
struct Event {
    tick: u32,
    kind: EventKind,
    slot: u16,
    other: Option<u16>,
    #[serde(default)]
    amount: f32,
}

#[derive(Deserialize)]
struct Batch {
    seq: u64,
    tick: u32,
    kind: Kind,
    #[serde(default)]
    arena: Vec<f32>,
    #[serde(default)]
    border: Vec<f32>,
    #[serde(default)]
    players: Vec<Player>,
    #[serde(default)]
    blocks: Vec<(u8, i32, i16, i32, u16, u16)>,
    #[serde(default)]
    events: Vec<Event>,
}

fn bounds(data: &[f32]) -> Option<(u8, f32, f32, f32)> {
    let &[d, x, z, size] = data else { return None };
    (d >= 0.0 && d <= dimension::LOBBY as f32 && d.fract() == 0.0 && x.abs() <= 30_000_000.0 && z.abs() <= 30_000_000.0
        && size.is_finite() && size >= 0.0).then_some((d as u8, x, z, size))
}

impl Engine {
    pub(super) fn live_floor(&self) -> u32 {
        self.live.as_ref().map_or(0, |s| s.floor)
    }

    // Catch-up can append many batches without needing a JSON snapshot.
    pub(super) fn current_meta(&mut self) -> &[u8] {
        if let Some(stream) = &mut self.live && self.meta_json.is_empty() {
            if std::mem::take(&mut stream.map_dirty) {
                self.minimap_rgba.clear();
            }
            self.rebuild_meta_json();
        }
        &self.meta_json
    }

    fn reset_stream(&mut self) {
        *self = Self::with_atlas(std::mem::take(&mut self.atlas_rgba));
    }

    fn open_stream(&mut self, b: &Batch) {
        if self.replay.is_some() || self.arena_loaded { self.reset_stream(); }
        let (dim, x, z, radius) = bounds(&b.arena)
            .or_else(|| bounds(&b.border).map(|(d, x, z, size)| (d, x, z, size / 2.0)))
            .unwrap_or((0, 0.0, 0.0, 100.0));
        self.active_dim = dim as usize;
        self.dims_mask = 1 << dim;
        for world in &mut self.worlds {
            world.origin_x = x.round() as i32;
            world.origin_z = z.round() as i32;
        }
        self.replay = Some(ReplayFile {
            header: ReplayHeader {
                mc_data_version: 0, round_id: "live".into(), mode: "uhc".into(),
                started_at_ms: 0, duration_ticks: 0, origin_x: self.worlds[0].origin_x,
                origin_z: self.worlds[0].origin_z, half_size: radius.ceil().max(1.0) as u16,
                arena_sha256: [0; 32], roster: vec![], seeds: [0; 3],
            },
            deltas: vec![], poses: vec![], events: vec![], projectiles: vec![], mobs: vec![],
            markers: vec![], meta_json: String::new(), embedded_arena: None,
            item_meta: vec![], inv_deltas: vec![], hud_deltas: vec![],
        });
        self.live = Some(Stream::default());
    }

    fn append_live(&mut self, bytes: &[u8]) -> i32 {
        let Ok(b) = serde_json::from_slice::<Batch>(bytes) else { return -1 };
        let next = self.live.as_ref().map_or(0, |s| s.next);
        if b.seq < next { return 1; }
        if b.seq > next { return -2; }
        let edge = self.replay.as_ref().map_or(0, |r| r.header.duration_ticks);
        let mut present = [false; MAX_SLOTS];
        if (next == 0) != (b.kind == Kind::Start) || (next == 0 && b.tick != 0)
            || (next != 0 && b.tick < edge) || self.live.as_ref().is_some_and(|s| s.ended)
            || (!b.arena.is_empty() && bounds(&b.arena).is_none())
            || (!b.border.is_empty() && bounds(&b.border).is_none())
            || b.blocks.iter().any(|&(d, x, y, z, _, _)| d > dimension::LOBBY || x.unsigned_abs() > 30_000_000
                || z.unsigned_abs() > 30_000_000 || !(-64..320).contains(&y))
            || b.events.iter().any(|e| e.tick > b.tick || !e.amount.is_finite())
        { return -1; }
        for p in &b.players {
            let slot = p.slot as usize;
            if slot >= MAX_SLOTS || present[slot] || p.dim > dimension::LOBBY || p.name.len() > 128
                || ![p.x, p.y, p.z, p.yaw, p.pitch, p.hp].into_iter().all(f32::is_finite)
            { return -1; }
            present[slot] = true;
        }
        if next == 0 { self.open_stream(&b); }
        let stream = self.live.as_mut().unwrap();
        stream.next += 1;
        stream.ended = matches!(b.kind, Kind::Finish | Kind::Cancel);
        let rep = self.replay.as_mut().unwrap();
        rep.header.duration_ticks = b.tick;
        if let Some((dim, x, z, size)) = bounds(&b.border) {
            self.dims_mask |= 1 << dim;
            self.borders_by_dim[dim as usize].push((b.tick, x, z, size));
        }
        for (dim, x, y, z, new_state, old_state) in b.blocks {
            self.dims_mask |= 1 << dim;
            self.deltas_by_chunk.entry((dim, x >> 4, z >> 4)).or_default().push(rep.deltas.len() as u32);
            rep.deltas.push(BlockDelta { tick: b.tick, dim, x, y, z, old_state, new_state });
        }
        // Terminal control frames need not contain a fresh pose snapshot.
        if !stream.ended || !b.players.is_empty() {
            for (slot, track) in self.poses_by_slot.iter_mut().enumerate() {
                if present[slot] { continue; }
                if let Some(&last) = track.last().filter(|p| p.slot != ABSENT) {
                    track.push(PoseSample { tick: b.tick, slot: ABSENT, flags: 0, ..last });
                    let distances = &mut self.distances_by_slot[slot];
                    distances.push(*distances.last().unwrap());
                    self.cached_pose_count += 1;
                }
            }
        }
        for p in b.players { self.live_player(b.tick, p); }
        for event in b.events { self.live_event(event); }
        let floor = b.tick.saturating_sub(WINDOW);
        if floor >= self.live_floor() + COMPACT_EVERY { self.compact_live(floor); }
        self.meta_json.clear();
        0
    }

    fn live_player(&mut self, tick: u32, p: Player) {
        let slot = p.slot as usize;
        if slot >= self.poses_by_slot.len() {
            self.poses_by_slot.resize_with(slot + 1, Vec::new);
            self.distances_by_slot.resize_with(slot + 1, Vec::new);
            self.swings_by_slot.resize_with(slot + 1, Vec::new);
            self.hurts_by_slot.resize_with(slot + 1, Vec::new);
            self.blocks_by_slot.resize_with(slot + 1, Vec::new);
        }
        let poses = &mut self.poses_by_slot[slot];
        let distances = &mut self.distances_by_slot[slot];
        if poses.is_empty() {
            let roster = &mut self.replay.as_mut().unwrap().header.roster;
            let i = roster.partition_point(|r| r.slot < p.slot);
            roster.insert(i, RosterEntry { slot: p.slot, uuid: [0; 16], name: p.name, team_color_rgb: p.team });
        }
        self.dims_mask |= 1 << p.dim;
        if p.held != 0 { self.cached_items.entry(p.held).or_insert_with(|| mesher::item_name(p.held)); }
        let sample = PoseSample {
            tick, slot: p.slot, x: p.x, y: p.y, z: p.z, yaw: p.yaw, pitch: p.pitch,
            flags: pose_flags::with_dim(p.flags, p.dim), hp_half: p.hp.round() as u8,
            absorption: 0, held_item: p.held, off_hand: 0, armor: [0; 4],
        };
        let mut distance = distances.last().copied().unwrap_or_default();
        if let Some(prev) = poses.last().filter(|prev| Self::continuous(prev, &sample)) {
            distance += (p.x - prev.x).hypot(p.z - prev.z);
        }
        if p.flags & pose_flags::SWINGING != 0 {
            let swings = &mut self.swings_by_slot[slot];
            if swings.last().is_none_or(|&t| tick.saturating_sub(t) >= SWING_TICKS) { swings.push(tick); }
        }
        poses.push(sample);
        distances.push(distance);
        self.cached_pose_count += 1;
    }

    fn live_event(&mut self, e: Event) {
        let tick = e.tick;
        if tick < self.live_floor() { return; }
        let other = e.other.filter(|&s| s != ABSENT);
        let slot = e.slot as usize;
        match e.kind {
            EventKind::Damage => {
                if let Some(track) = self.hurts_by_slot.get_mut(slot) { insert_tick(track, tick); }
                if let Some(track) = other.and_then(|s| self.swings_by_slot.get_mut(s as usize)) {
                    insert_tick(track, tick);
                }
                let i = self.cached_hits.partition_point(|h| h.tick <= tick);
                self.cached_hits.insert(i, MetaHit { tick, victim: e.slot, attacker: other,
                    damage: e.amount, crit: false, blocked: false });
            }
            EventKind::Death => {
                let Some(track) = self.poses_by_slot.get_mut(slot) else { return };
                let Some((p, earlier)) = track.split_last_mut() else { return };
                // The publisher removes dead players from the next full snapshot,
                // but the death may have occurred between consecutive snapshots.
                if p.slot == ABSENT && p.tick > tick && earlier.last().is_some_and(|a| a.tick <= tick) {
                    p.tick = tick;
                }
                let i = self.cached_deaths.partition_point(|d| d.tick <= tick);
                self.cached_deaths.insert(i, RawDeath { tick, victim: e.slot, killer: other,
                    dim: pose_flags::dim_of(p.flags), x: p.x, y: p.y, z: p.z });
            }
            EventKind::Win => {
                let rep = self.replay.as_mut().unwrap();
                let label = rep.header.roster.iter().find(|r| r.slot == e.slot)
                    .map(|r| r.name.clone()).unwrap_or_default();
                rep.markers.push(ReplayMarker { tick, kind: "win".into(), label });
            }
        }
    }

    // A resumed publisher may send the same chunk again with changed blocks.
    // Append its differences at the new edge, without moving a rewound viewer.
    pub(super) fn prepare_live_tile(&mut self, arena: &ArenaSnapshot) -> bool {
        let Some(stream) = self.live.as_mut() else { return false };
        let rep = self.replay.as_mut().unwrap();
        let [ch] = arena.chunks.as_slice() else { return false };
        if ch.dim > dimension::LOBBY || ch.cx.unsigned_abs() > 1_875_000 || ch.cz.unsigned_abs() > 1_875_000
            || ch.sections.iter().any(|s| !(-4..20).contains(&s.sy))
        { return false; }
        let key = (ch.dim, ch.cx, ch.cz);
        if stream.tiles.insert(key) { return true; }
        let indices = self.deltas_by_chunk.entry(key).or_default();
        let mut pending = rustc_hash::FxHashMap::default();
        for &idx in &indices[indices.partition_point(|&i| (i as usize) < self.delta_cursor)..] {
            let d = rep.deltas[idx as usize];
            pending.insert((d.x, d.y, d.z), d.new_state);
        }
        let w = &mut self.worlds[ch.dim as usize];
        let cut = std::mem::replace(&mut w.cut_y, 320);
        for sy in -4..20 {
            let voxels = ch.sections.iter().find(|s| s.sy as i32 == sy).map(|s| s.to_voxels());
            for i in 0..4096 {
                let x = ch.cx * 16 + (i & 15);
                let y = (sy * 16 + (i >> 8)) as i16;
                let z = ch.cz * 16 + ((i >> 4) & 15);
                let old_state = pending.get(&(x, y, z)).copied()
                    .unwrap_or_else(|| w.get_block(x, y as i32, z));
                let new_state = voxels.as_ref().map_or(0, |v| v[i as usize]);
                if old_state != new_state {
                    indices.push(rep.deltas.len() as u32);
                    rep.deltas.push(BlockDelta {
                        tick: rep.header.duration_ticks, dim: ch.dim, x, y, z, old_state, new_state,
                    });
                }
            }
        }
        w.cut_y = cut;
        self.meta_json.clear();
        true
    }

    fn compact_live(&mut self, floor: u32) {
        self.live.as_mut().unwrap().floor = floor;
        // Preserve the playhead if it is still within the window. An expired
        // playhead must apply changes before their undo history is discarded.
        if self.replay.as_ref().unwrap().deltas.get(self.delta_cursor).is_some_and(|d| d.tick <= floor) {
            self.seek_tick(floor);
        }
        let rep = self.replay.as_mut().unwrap();
        let prefix = rep.deltas.partition_point(|d| d.tick <= floor);
        if prefix > 0 {
            // One checkpoint value per changed voxel, including unloaded chunks.
            // A late BCAR or a reloaded tile can still be reconciled at any seek.
            let mut seen = FxHashSet::default();
            let mut dst = prefix;
            for i in (0..prefix).rev() {
                let d = rep.deltas[i];
                if seen.insert((d.dim, d.x, d.y, d.z)) {
                    dst -= 1;
                    rep.deltas[dst] = BlockDelta { tick: floor, ..d };
                }
            }
            rep.deltas.drain(..dst);
            self.delta_cursor -= dst;
            self.deltas_by_chunk.clear();
            for (i, d) in rep.deltas.iter().enumerate() {
                self.deltas_by_chunk.entry((d.dim, d.x >> 4, d.z >> 4)).or_default().push(i as u32);
            }
        }
        for (poses, distances) in self.poses_by_slot.iter_mut().zip(&mut self.distances_by_slot) {
            let cut = poses.partition_point(|p| p.tick <= floor.saturating_sub(64)).saturating_sub(1);
            poses.drain(..cut);
            distances.drain(..cut);
            self.cached_pose_count -= cut;
        }
        for track in &mut self.borders_by_dim {
            let cut = track.partition_point(|b| b.0 <= floor).saturating_sub(1);
            track.drain(..cut);
        }
        for track in self.hurts_by_slot.iter_mut().chain(&mut self.swings_by_slot) {
            let cut = track.partition_point(|&t| t < floor.saturating_sub(10));
            track.drain(..cut);
        }
        self.cached_hits.retain(|h| h.tick >= floor);
        self.cached_deaths.retain(|d| d.tick >= floor);
        rep.markers.retain(|m| m.tick >= floor);
    }
}

fn insert_tick(track: &mut Vec<u32>, tick: u32) {
    let i = track.partition_point(|&t| t < tick);
    if track.get(i) != Some(&tick) { track.insert(i, tick); }
}

#[unsafe(no_mangle)]
pub extern "C" fn live_reset() {
    ENGINE.with(|e| e.borrow_mut().reset_stream());
}

/// 0 accepted, 1 retransmission, -1 invalid frame, -2 missing predecessor.
/// # Safety
/// `ptr` must reference `len` readable bytes during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn live_append(ptr: *const u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 { return -1; }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    ENGINE.with(|e| e.borrow_mut().append_live(bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn live_floor_tick() -> u32 {
    ENGINE.with(|e| e.borrow().live_floor())
}

/// Camera visibility against the current cut and dimension. Traverse voxels in
/// relative space so even large map origins retain sub-block camera precision.
#[unsafe(no_mangle)]
pub extern "C" fn live_los(x: f32, y: f32, z: f32, tx: f32, ty: f32, tz: f32) -> u32 {
    let start = [x, y, z];
    let end = [tx, ty, tz];
    if !start.into_iter().chain(end).all(|v| v.abs() <= 60_000_000.0) { return 0; }
    let mut cell = start.map(|v| v.floor() as i32);
    let target = end.map(|v| v.floor() as i32);
    let dir = [tx - x, ty - y, tz - z];
    let step = dir.map(|d| if d < 0.0 { -1 } else { 1 });
    let delta = dir.map(|d| d.abs().recip());
    let mut next = [f32::INFINITY; 3];
    for i in 0..3 {
        if cell[i] != target[i] {
            let face = cell[i] + i32::from(step[i] > 0);
            next[i] = (face as f32 - start[i]) / dir[i];
        }
    }
    ENGINE.with(|e| {
        let e = e.borrow();
        let w = e.active_world();
        for _ in 0..1024 {
            let state = w.get_block(w.origin_x + cell[0], cell[1], w.origin_z + cell[2]);
            if state != 0 && palette::render_desc(state).class == mesher::CLASS_OPAQUE { return 0; }
            if cell == target { return 1; }
            let t = next[0].min(next[1]).min(next[2]);
            for i in 0..3 {
                if next[i] == t && cell[i] != target[i] {
                    cell[i] += step[i];
                    next[i] = if cell[i] == target[i] { f32::INFINITY } else { next[i] + delta[i] };
                }
            }
        }
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_replay::{ArenaChunk, ArenaSection, SECTION_VOXELS};
    use serde_json::{Value, json};

    fn push(engine: &mut Engine, frame: Value) -> i32 {
        engine.append_live(&serde_json::to_vec(&frame).unwrap())
    }

    fn player(slot: u16, x: f32) -> Value {
        json!({"slot":slot,"name":format!("P{slot}"),"x":x,"y":64,"z":0,
            "yaw":0,"pitch":0,"hp":17,"flags":1,"team":123,"held":2,"dim":0})
    }

    #[test]
    fn ordered_frames_preserve_sparse_slots_and_rewind_hud() {
        let mut e = Engine::new();
        let start = json!({"kind":"start","seq":0,"tick":0,"arena":[0,8,0,50],
            "border":[0,8,0,100],"players":[player(3, 8.0)]});
        assert_eq!(push(&mut e, start.clone()), 0);
        assert_eq!(push(&mut e, start), 1);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":2,"tick":10})), -2);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":1,"tick":5,
            "players":[player(3, 10.0),player(3, 12.0)]})), -1);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":1,"tick":5,"border":[0,8,0,90],
            "players":[player(3, 10.0),player(6, 9.0)],
            "events":[{"kind":"damage","slot":3,"other":6,"tick":5,"amount":3}]})), 0);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":2,"tick":10,
            "players":[player(6, 40.0)],"events":[{"kind":"death","slot":3,"other":6,"tick":9}]})), 0);
        assert_eq!(e.sample_poses(9.0), 1);
        assert_eq!(e.sample_poses(10.0), 1);
        assert_eq!(&e.pose_out[..2], &[6.0, 32.0]);
        assert_eq!(e.sample_poses(7.5), 2);
        assert_eq!(e.pose_out[POSE_FLOATS + 1], 1.0); // no tween across teleport
        assert!(e.pose_out[16] > 0.0);
        assert_eq!(e.sample_poses(2.5), 1);
        assert_eq!(&e.pose_out[..2], &[3.0, 1.0]);
        assert_eq!(e.pose_out[7], 17.0);
        assert_eq!(e.pose_out[9], 2.0);
        assert_eq!(e.pose_out[16], 0.0);
        e.sample_border(2.5);
        assert_eq!(e.border_out, [0.0, 0.0, 95.0]);
        let meta: Value = serde_json::from_slice(e.current_meta()).unwrap();
        assert_eq!(meta["roster"][1]["slot"], 6);
        assert_eq!(meta["hits"][0]["damage"], 3.0);
        assert_eq!(meta["deaths"][0]["x"], 2.0);
        assert_eq!(meta["has_inventory"], false);
    }

    #[test]
    fn lobby_only_stream_does_not_alias_overworld() {
        let mut e = Engine::new();
        let mut p = player(0, 0.0);
        p["dim"] = json!(3);
        assert_eq!(push(&mut e, json!({"kind":"start","seq":0,"tick":0,
            "arena":[3,0,0,32],"border":[3,0,0,64],"players":[p]})), 0);
        let mut arena = ArenaSnapshot::decode_gzip(&tile(1)).unwrap();
        arena.chunks[0].dim = dimension::LOBBY;
        assert_eq!(e.load_arena_tile_bytes(&arena.encode_gzip().unwrap()), 1);
        assert_eq!(e.sample_poses(0.0), 1);
        assert_eq!(pose_flags::dim_of(e.pose_out[6] as u16), dimension::LOBBY);
        let meta: Value = serde_json::from_slice(e.current_meta()).unwrap();
        assert_eq!(meta["dimensions"], json!(["lobby"]));
        assert_eq!(meta["dimensions_mask"], 8);
        assert_eq!(e.active_world().get_block(-1, 64, 0), 1);
        assert_eq!(e.worlds[0].get_block(-1, 64, 0), 0);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":1,"tick":5,
            "blocks":[[3,-1,64,0,0,1]]})), 0);
        e.seek_tick(5);
        assert_eq!(e.active_world().get_block(-1, 64, 0), 0);
        e.seek_tick(0);
        assert_eq!(e.active_world().get_block(-1, 64, 0), 1);
        assert_eq!(e.worlds[0].get_block(-1, 64, 0), 0);
    }

    fn tile(state: u16) -> Vec<u8> {
        let mut voxels = [0; SECTION_VOXELS];
        voxels[15] = state;
        ArenaSnapshot {
            mc_data_version: 4700, origin_x: 0, origin_z: 0,
            min_cx: -1, max_cx: -1, min_cz: 0, max_cz: 0,
            chunks: vec![ArenaChunk {
                dim: 0, cx: -1, cz: 0, biomes_4x4: [0; 16],
                sections: vec![ArenaSection::from_voxels(4, &voxels).unwrap()],
            }],
        }.encode_gzip().unwrap()
    }

    #[test]
    fn resumed_terrain_is_reversible_and_compaction_preserves_checkpoint() {
        let mut e = Engine::new();
        let state = |e: &Engine| e.active_world().get_block(-1, 64, 0);
        assert_eq!(push(&mut e, json!({"kind":"start","seq":0,"tick":0})), 0);
        assert_eq!(e.load_arena_tile_bytes(&tile(1)), 1);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":1,"tick":5,
            "blocks":[[0,-1,64,0,2,1],[0,-1,64,0,3,2]]})), 0);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":2,"tick":10})), 0);
        assert_eq!(e.load_arena_tile_bytes(&tile(4)), 0);
        assert_eq!(state(&e), 1);
        e.seek_tick(10);
        assert_eq!(state(&e), 4);
        e.seek_tick(7);
        assert_eq!(state(&e), 3);
        e.seek_tick(0);
        assert_eq!(state(&e), 1);
        assert_eq!(push(&mut e, json!({"kind":"batch","seq":3,"tick":2500,
            "blocks":[[0,-1,64,0,0,4]]})), 0);
        assert_eq!(e.live_floor(), 100);
        assert_eq!(state(&e), 4);
        assert_eq!(e.replay.as_ref().unwrap().deltas.len(), 2);
        e.seek_tick(2500);
        assert_eq!(state(&e), 0);
        e.seek_tick(0);
        assert_eq!(state(&e), 4);
    }
}
