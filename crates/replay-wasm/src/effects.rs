//! Immutable event times, not a forward simulation. World coordinates stay absolute
//! until sampling because an arena may arrive after the replay.
use super::{ENGINE, Engine, WorldStore, mesher, palette};
use beichen_replay::{BlockDelta, PoseSample, ReplayMarker, mob_flags, pose_flags as pf, projectile_kind as pk};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Kind {
    Hit = 1, Crit, Block, Bite, Splash, Shoot, Impact, Potion, Pearl, Blast, Mine, MobHit,
    Crack, Place, Consume, Bucket, Steam,
}

struct Event {
    tick: u32,
    pos: [f32; 3],
    kind: Kind,
    lead: u8,
    state: u16,
    miner: u16,
}

struct Crack {
    start: u32,
    end: u32,
    pos: [i32; 3],
    stage: u8,
}

struct Use {
    tick: u32,
    dim: u8,
    hand: u8,
    item: u16,
    active: bool,
}

#[derive(Deserialize)]
struct BlockAction {
    dim: u8, slot: u16, x: i32, y: i32, z: i32, state: u16, stage: i32,
}

#[derive(Deserialize)]
struct UseAction {
    dim: u8, slot: u16, hand: u8, item: u16,
}

#[derive(Deserialize)]
struct Feedback<'a> {
    dim: u8, x: f32, y: f32, z: f32,
    #[serde(default)] projectile: &'a str,
    #[serde(default)] sound: &'a str,
    #[serde(default)] crit: bool,
    #[serde(default)] blocked: bool,
    #[serde(default)] particles: u8,
    #[serde(default)] pitch: f32,
    #[serde(default)] volume: f32,
}

#[derive(Default)]
pub(super) struct Effects {
    events: [Vec<Event>; super::WORLD_COUNT],
    cracks: [Vec<Crack>; super::WORLD_COUNT],
    uses: Vec<Vec<Use>>,
    out: Vec<f32>,
}

// The client drops destruction overlays after 400 ticks without a refresh.
// This also bounds the seek window when a participant disconnects mid-dig.
const CRACK_TTL: u32 = 400;

const MAX_LEAD: u32 = 150;
const MAX_EVENTS: usize = 96;
const STRIDE: usize = 8;

fn food(name: &str) -> bool {
    matches!(name, "apple" | "golden_apple" | "enchanted_golden_apple" | "bread" | "cookie"
        | "melon_slice" | "dried_kelp" | "pumpkin_pie" | "chorus_fruit" | "rotten_flesh"
        | "sweet_berries" | "glow_berries" | "spider_eye" | "beetroot" | "beetroot_soup"
        | "tropical_fish" | "pufferfish" | "carrot" | "golden_carrot" | "potato"
        | "baked_potato" | "poisonous_potato" | "beef" | "porkchop" | "chicken" | "rabbit"
        | "mutton" | "cod" | "salmon") || name.starts_with("cooked_") || name.ends_with("_stew")
}

fn eye_y(p: &PoseSample) -> f32 {
    p.y + if p.flags & pf::SNEAKING != 0 { 1.27 } else { 1.62 }
}

// Slab intersection with the actual eye ray; a cone or nearest-player guess
// readily picks a neighbouring block when strip mining.
fn aims_at(p: &PoseSample, d: &BlockDelta) -> bool {
    if pf::dim_of(p.flags) != d.dim || p.flags & (pf::ALIVE | pf::SPECTATOR | pf::USING_ITEM | pf::RIDING) != pf::ALIVE {
        return false;
    }
    let (sy, cy) = p.yaw.to_radians().sin_cos();
    let (sp, cp) = p.pitch.to_radians().sin_cos();
    let mut near = 0.0_f32;
    let mut far = 4.5_f32;
    for (lo, dir) in [(d.x as f32 - p.x, -sy * cp), (d.y as f32 - eye_y(p), -sp), (d.z as f32 - p.z, cy * cp)] {
        if dir.abs() < 1e-6 {
            if !(-1.0..=0.0).contains(&lo) { return false; }
        } else {
            let a = lo / dir;
            let b = (lo + 1.0) / dir;
            near = near.max(a.min(b));
            far = far.min(a.max(b));
        }
    }
    near > 0.0 && near < far
}

fn mining_ticks(profile: palette::MiningProfile, held: &str) -> u32 {
    use palette::Material::*;
    let base = u32::from(profile.ticks);
    let effective = match profile.material {
        Wood => held.ends_with("_axe"),
        Earth | Sand => held.ends_with("_shovel"),
        Stone | Metal => held.ends_with("_pickaxe"),
        Foliage => held.ends_with("_hoe"),
        Wool | Glass => false,
    };
    let speed = if effective {
        match held.split_once('_').map(|(tier, _)| tier) {
            Some("golden") => 12,
            Some("netherite") => 9,
            Some("diamond") => 8,
            Some("iron") => 6,
            Some("copper") => 5,
            Some("stone") => 4,
            _ => 2,
        }
    } else {
        match (profile.material, held) {
            (Wool, "shears") => 5,
            (Foliage, "shears") => 15,
            (Stone | Metal, _) => return (base * 10).div_ceil(3).min(MAX_LEAD),
            _ => 1,
        }
    };
    base.div_ceil(speed).min(MAX_LEAD)
}

fn mining_lead(e: &Engine, swings_by_slot: &[Vec<u32>], d: &BlockDelta) -> Option<(u8, u16)> {
    for (slot, poses) in e.poses_by_slot.iter().enumerate() {
        let end = poses.partition_point(|p| p.tick < d.tick);
        let Some(last) = poses[..end].last() else { continue };
        if d.tick - last.tick > 3 || (last.x - d.x as f32).abs() > 5.5
            || (last.z - d.z as f32).abs() > 5.5 || !aims_at(last, d) { continue; }
        // Any held stack can mine. Its effectiveness limits the lookback,
        // never eligibility: require the actual eye ray and recent swings.
        let held = e.cached_items.get(&last.held_item).map_or("", String::as_str);
        let duration = mining_ticks(palette::mining_profile(d.old_state), held);
        let mut start = d.tick;
        let mut first_swing = None;
        let swings = &swings_by_slot[slot];
        let mut si = swings.partition_point(|&t| t <= d.tick);
        for p in poses[..end].iter().rev().take(MAX_LEAD as usize) {
            if start - p.tick > 3 || p.held_item != last.held_item || !aims_at(p, d) { break; }
            let mut swung = p.flags & pf::SWINGING != 0;
            while si > 0 && swings[si - 1] >= p.tick {
                si -= 1;
                swung = true;
            }
            if first_swing.unwrap_or(d.tick) - p.tick > super::SWING_TICKS { break; }
            if swung { first_swing = Some(p.tick); }
            start = p.tick;
            if d.tick - start >= duration { break; }
        }
        if let Some(t) = first_swing {
            let lead = (d.tick - t).min(duration);
            if lead >= duration.div_ceil(4).min(8) {
                return Some((lead as u8, slot as u16));
            }
        }
    }
    None
}

// Check intervening voxels at render time: streamed terrain isn't present
// when we build the index. Stop at the near face even after the block is gone.
fn unobstructed(w: &WorldStore, poses: &[PoseSample], ev: &Event) -> bool {
    let end = poses.partition_point(|p| p.tick < ev.tick);
    let p = poses[end - 1];
    let (sy, cy) = p.yaw.to_radians().sin_cos();
    let (sp, cp) = p.pitch.to_radians().sin_cos();
    let origin = [p.x, eye_y(&p), p.z];
    let dir = [-sy * cp, -sp, cy * cp];
    let target = ev.pos.map(|v| v.floor() as i32);
    let mut cell = origin.map(|v| v.floor() as i32);
    let step = dir.map(|v| if v < 0.0 { -1 } else { 1 });
    let delta = dir.map(|v| 1.0 / v.abs());
    let mut next = [f32::INFINITY; 3];
    for i in 0..3 {
        if dir[i].abs() >= 1e-6 {
            let face = cell[i] as f32 + if step[i] > 0 { 1.0 } else { 0.0 };
            next[i] = (face - origin[i]) / dir[i];
        }
    }
    for _ in 0..12 {
        if cell == target { return true; }
        if mineable_cube(w.get_block(cell[0], cell[1], cell[2])) { return false; }
        let mut axis = if next[0] < next[1] { 0 } else { 1 };
        if next[2] < next[axis] { axis = 2; }
        cell[axis] += step[axis];
        next[axis] += delta[axis];
    }
    false
}

// A busy server can update thousands of unrelated blocks during a real
// swing. Check simultaneous removals only within reach of this break, using
// the replay's chronological chunk index rather than scanning the whole tick.
fn nearby_removal(e: &Engine, deltas: &[BlockDelta], d: &BlockDelta) -> bool {
    for cx in (d.x - 8) >> 4..=(d.x + 8) >> 4 {
        for cz in (d.z - 8) >> 4..=(d.z + 8) >> 4 {
            let Some(indices) = e.deltas_by_chunk.get(&(d.dim, cx, cz)) else { continue };
            let start = indices.partition_point(|&i| deltas[i as usize].tick < d.tick);
            for &i in &indices[start..] {
                let b = &deltas[i as usize];
                if b.tick != d.tick { break; }
                if !std::ptr::eq(b, d) && b.new_state == 0 && b.old_state != 0
                    && b.x.abs_diff(d.x) <= 8 && b.z.abs_diff(d.z) <= 8 && b.y.abs_diff(d.y) <= 8
                {
                    return true;
                }
            }
        }
    }
    false
}

impl Effects {
    fn add(&mut self, dim: u8, tick: u32, kind: Kind, pos: [f32; 3]) {
        if let Some(events) = self.events.get_mut(dim as usize) {
            events.push(Event { tick, kind, pos, lead: 0, state: 0, miner: 0 });
        }
    }

    fn actions(&mut self, markers: &[ReplayMarker], slots: usize) {
        let mut active = HashMap::<(u16, u8, [i32; 3]), usize>::new();
        self.uses.resize_with(slots, Vec::new);
        for m in markers {
            let tick = m.tick;
            match m.kind.as_str() {
                "v8.dig" | "v8.progress" | "v8.abort" | "v8.break" | "v8.place" => {
                    let Ok(a) = serde_json::from_str::<BlockAction>(&m.label) else { continue };
                    if a.slot as usize >= slots || a.dim as usize >= super::WORLD_COUNT { continue; }
                    let pos = [a.x, a.y, a.z];
                    let key = (a.slot, a.dim, pos);
                    let cracks = &mut self.cracks[a.dim as usize];
                    if let Some(i) = active.remove(&key) {
                        cracks[i].end = cracks[i].end.min(tick);
                    }
                    match m.kind.as_str() {
                        "v8.dig" | "v8.progress" if (0..10).contains(&a.stage) => {
                            active.insert(key, cracks.len());
                            cracks.push(Crack {
                                start: tick, end: tick.saturating_add(CRACK_TTL),
                                pos, stage: a.stage as u8,
                            });
                        }
                        "v8.break" | "v8.place" if a.state != 0 => {
                            let kind = if m.kind == "v8.place" { Kind::Place } else { Kind::Mine };
                            self.events[a.dim as usize].push(Event {
                                tick, kind, pos: pos.map(|v| v as f32 + 0.5),
                                lead: 0, state: a.state, miner: a.slot,
                            });
                        }
                        _ => {}
                    }
                }
                "v8.use" | "v8.stop" => {
                    let Ok(a) = serde_json::from_str::<UseAction>(&m.label) else { continue };
                    let Some(track) = self.uses.get_mut(a.slot as usize) else { continue };
                    track.push(Use { tick, dim: a.dim, hand: a.hand, item: a.item, active: m.kind == "v8.use" });
                }
                "v8.hit" | "v8.bite" | "v8.launch" | "v8.impact" | "v8.bucket" => {
                    let Ok(a) = serde_json::from_str::<Feedback>(&m.label) else { continue };
                    let pos = [a.x, a.y, a.z];
                    if a.dim as usize >= super::WORLD_COUNT || !pos.iter().all(|v| v.is_finite()) { continue; }
                    let kind = match m.kind.as_str() {
                        "v8.bite" => {
                            // Store the two bounded audio parameters in thousandths.
                            self.events[a.dim as usize].push(Event {
                                tick, kind: Kind::Consume, pos, lead: a.particles,
                                state: (a.pitch.clamp(0.1, 4.0) * 1000.0) as u16,
                                miner: (a.volume.clamp(0.0, 4.0) * 1000.0) as u16,
                            });
                            continue;
                        }
                        "v8.bucket" => {
                            let kind = if a.sound == "minecraft:block.fire.extinguish" { Kind::Steam } else { Kind::Bucket };
                            self.add(a.dim, tick, kind, pos.map(|v| v + 0.5));
                            continue;
                        }
                        "v8.hit" if a.blocked => Kind::Block,
                        "v8.hit" if a.crit => Kind::Crit,
                        "v8.hit" => Kind::Hit,
                        "v8.launch" => Kind::Shoot,
                        _ => match a.projectile {
                            "minecraft:splash_potion" | "minecraft:lingering_potion" => Kind::Potion,
                            "minecraft:ender_pearl" => Kind::Pearl,
                            "minecraft:fireball" | "minecraft:dragon_fireball" => Kind::Blast,
                            _ => Kind::Impact,
                        },
                    };
                    self.add(a.dim, tick, kind, pos);
                }
                _ => {}
            }
        }
    }

    pub(super) fn apply_use(&self, slot: usize, tick: f32, pose: &mut PoseSample) -> Option<f32> {
        let track = self.uses.get(slot)?;
        let end = track.partition_point(|a| a.tick as f32 <= tick);
        let action = track.get(end.checked_sub(1)?)?;
        pose.flags &= !(pf::USING_ITEM | pf::USING_OFFHAND);
        if !action.active || action.dim != pf::dim_of(pose.flags) || pose.flags & pf::ALIVE == 0 {
            return Some(0.0);
        }
        pose.flags |= pf::USING_ITEM;
        if action.hand == 1 {
            pose.flags |= pf::USING_OFFHAND;
            pose.off_hand = action.item;
        } else {
            pose.held_item = action.item;
        }
        Some((tick - action.tick as f32).min(64.0))
    }

    pub(super) fn index(e: &Engine, mut main_swings: Vec<Vec<u32>>) -> Self {
        for swings in &mut main_swings { swings.sort_unstable(); }
        let mut fx = Self::default();
        let Some(rep) = &e.replay else { return fx };
        let explicit = rep.markers.iter().any(|m| m.kind == "v8.actions");
        if explicit {
            fx.actions(&rep.markers, e.poses_by_slot.len());
        }
        let inferred_hits = if explicit { &[][..] } else { e.cached_hits.as_slice() };
        for h in inferred_hits {
            let Some(v) = e.poses_by_slot.get(h.victim as usize) else { continue };
            let i = v.partition_point(|p| p.tick <= h.tick);
            let Some(p) = v.get(i.saturating_sub(1)) else { continue };
            if p.tick.abs_diff(h.tick) > 5 { continue; }
            let k = if h.blocked { Kind::Block } else if h.crit { Kind::Crit } else { Kind::Hit };
            fx.add(pf::dim_of(p.flags), h.tick, k, [p.x, p.y + 1.15, p.z]);
        }
        for poses in &e.poses_by_slot {
            let mut next_bite = 0;
            let mut using = None;
            for (i, p) in poses.iter().enumerate() {
                let dim = pf::dim_of(p.flags);
                if p.flags & (pf::ALIVE | pf::SPECTATOR | pf::RIDING) != pf::ALIVE {
                    using = None;
                    continue;
                }
                if i > 0 {
                    let prev = &poses[i - 1];
                    if pf::dim_of(prev.flags) == dim && p.tick - prev.tick <= 3
                        && p.y.floor() < prev.y.floor() && (0.12..4.0).contains(&(prev.y - p.y)) {
                        fx.add(dim, p.tick, Kind::Splash, [p.x, p.y.floor() + 1.0, p.z]);
                    }
                }
                if explicit { continue; }
                if p.flags & pf::USING_ITEM == 0 { using = None; continue; }
                let id = if p.flags & pf::USING_OFFHAND != 0 { p.off_hand } else { p.held_item };
                if using != Some(id) {
                    using = Some(id);
                    next_bite = p.tick.saturating_add(3);
                }
                if p.tick >= next_bite {
                    next_bite = p.tick.saturating_add(5);
                    if e.cached_items.get(&id).is_some_and(|s| food(s)) {
                        let (s, c) = p.yaw.to_radians().sin_cos();
                        fx.add(dim, p.tick, Kind::Bite, [p.x - s * 0.4, eye_y(p) - 0.2, p.z + c * 0.4]);
                    }
                }
            }
        }
        for tr in &e.mob_tracks {
            let track = &e.mob_samples[tr.off as usize..(tr.off + tr.len) as usize];
            for pair in track.windows(2) {
                let [a, b] = [pair[0], pair[1]];
                if a.dim == b.dim && b.tick - a.tick <= 6 && (b.hp_half < a.hp_half
                    || (b.flags & !a.flags & mob_flags::HURT != 0 && b.hp_half == a.hp_half)) {
                    fx.add(b.dim, b.tick, Kind::MobHit, [b.x, b.y + 0.85, b.z]);
                }
            }
        }
        for tr in &e.proj_tracks {
            let track = &e.proj_samples[tr.off as usize..(tr.off + tr.len) as usize];
            let first = track[0];
            if explicit && first.kind != pk::PRIMED_TNT { continue; }
            let mut last = track[track.len() - 1];
            if track.len() < 2 || last.dim != first.dim { continue; }
            let kind = match first.kind {
                pk::ARROW | pk::SPECTRAL_ARROW | pk::TRIDENT => {
                    let mut moved = false;
                    for pair in track.windows(2) {
                        let a = pair[0];
                        let b = pair[1];
                        if (a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs() > 0.04 {
                            moved = true;
                        } else if moved {
                            last = a;
                            break;
                        }
                    }
                    if !moved { continue; }
                    fx.add(first.dim, first.tick, Kind::Shoot, [first.x, first.y, first.z]);
                    Kind::Impact
                }
                pk::SPLASH_POTION => Kind::Potion,
                pk::ENDER_PEARL => Kind::Pearl,
                pk::SNOWBALL | pk::EGG | pk::WIND_CHARGE => Kind::Impact,
                pk::PRIMED_TNT | pk::FIREBALL | pk::DRAGON_FIREBALL => Kind::Blast,
                _ => continue,
            };
            if last.tick < rep.header.duration_ticks {
                fx.add(last.dim, last.tick, kind, [last.x, last.y, last.z]);
            }
        }
        // Reject bulk changes before doing pose lookups. Also exclude isolated
        // removals near a recorded explosion, and recently replaced blocks.
        for events in &mut fx.events { events.sort_unstable_by_key(|ev| ev.tick); }
        if explicit { return fx; }
        let before_mining = fx.events.each_ref().map(Vec::len);
        for d in &rep.deltas {
            if d.new_state != 0 || d.old_state == 0 || d.dim as usize >= super::WORLD_COUNT || !mineable_cube(d.old_state)
                || nearby_removal(e, &rep.deltas, d) { continue; }
            let events = &mut fx.events[d.dim as usize];
            let prior = &events[..before_mining[d.dim as usize]];
            let lo = prior.partition_point(|ev| ev.tick < d.tick.saturating_sub(3));
            if prior[lo..].iter().take_while(|ev| ev.tick <= d.tick.saturating_add(3)).any(|ev|
                ev.kind == Kind::Blast && (ev.pos[0] - d.x as f32).abs() <= 9.0 && (ev.pos[2] - d.z as f32).abs() <= 9.0) { continue; }
            let Some((lead, miner)) = mining_lead(e, &main_swings, d) else { continue };
            if let Some(indices) = e.deltas_by_chunk.get(&(d.dim, d.x >> 4, d.z >> 4)) {
                let end = indices.partition_point(|&j| rep.deltas[j as usize].tick <= d.tick);
                if indices[..end].iter().rev().map(|&j| &rep.deltas[j as usize])
                    .take_while(|b| b.tick >= d.tick - lead as u32)
                    .any(|b| !std::ptr::eq(b, d) && (b.x, b.y, b.z) == (d.x, d.y, d.z)) { continue; }
            }
            events.push(Event { tick: d.tick, kind: Kind::Mine, lead, state: d.old_state, miner,
                pos: [d.x as f32 + 0.5, d.y as f32 + 0.5, d.z as f32 + 0.5] });
        }
        for events in &mut fx.events { events.sort_unstable_by_key(|ev| ev.tick); }
        fx
    }

    fn sample(&mut self, dim: usize, w: &WorldStore, poses: &[Vec<PoseSample>], tick: u32, eye: [f32; 3]) -> u32 {
        self.out.clear();
        let cracks = &self.cracks[dim];
        let first = cracks.partition_point(|c| c.start.saturating_add(CRACK_TTL) <= tick);
        for c in cracks[first..].iter().take_while(|c| c.start <= tick) {
            if tick >= c.end { continue; }
            let [wx, y, wz] = c.pos;
            let x = wx as f32 + 0.5 - w.origin_x as f32;
            let z = wz as f32 + 0.5 - w.origin_z as f32;
            if y > w.cut_y as i32 || (eye[0] - x).abs() > 96.0 || (eye[1] - y as f32).abs() > 96.0
                || (eye[2] - z).abs() > 96.0 || w.get_block(wx, y, wz) == 0 { continue; }
            // Two miners can own the same target. Render one overlay, at the furthest stage.
            if let Some(other) = self.out.chunks_exact_mut(STRIDE).find(|row|
                row[2] == x && row[3] == y as f32 + 0.5 && row[4] == z) {
                other[5] = other[5].max(c.stage as f32);
                continue;
            }
            self.out.extend_from_slice(&[
                c.start as f32, Kind::Crack as u8 as f32, x, y as f32 + 0.5, z, c.stage as f32, 0.0, 0.0,
            ]);
            if self.out.len() == STRIDE * MAX_EVENTS { return MAX_EVENTS as u32; }
        }
        let events = &self.events[dim];
        let start = events.partition_point(|ev| ev.tick < tick.saturating_sub(12));
        for ev in events[start..].iter().take(2048) {
            if ev.tick > tick.saturating_add(MAX_LEAD) { break; }
            if ev.tick > tick && (ev.kind != Kind::Mine || ev.tick.saturating_sub(ev.lead as u32) > tick) { continue; }
            let [wx, y, wz] = ev.pos;
            let x = wx - w.origin_x as f32;
            let z = wz - w.origin_z as f32;
            if y > w.cut_y as f32 + 1.0 || (eye[0] - x).abs() > 96.0 || (eye[1] - y).abs() > 96.0
                || (eye[2] - z).abs() > 96.0 { continue; }
            let block = |y: f32| w.get_block(wx.floor() as i32, y.floor() as i32, wz.floor() as i32);
            if ev.kind == Kind::Splash {
                let water = |y| palette::render_desc(block(y)).flags & mesher::F_BIOME_WATER != 0;
                if !water(y - 1.0) || water(y) { continue; }
            }
            let mut rgb = 0;
            let mut material = 0;
            if matches!(ev.kind, Kind::Mine | Kind::Place) {
                if tick < ev.tick && block(y) != ev.state { continue; }
                if ev.lead != 0 && !unobstructed(w, &poses[ev.miner as usize], ev) { continue; }
                let desc = palette::render_desc(ev.state);
                rgb = u32::from_be_bytes([0, desc.map_r, desc.map_g, desc.map_b]);
                material = palette::mining_profile(ev.state).material as u8;
            }
            self.out.extend_from_slice(&[
                ev.tick as f32, ev.kind as u8 as f32, x, y, z,
                ev.lead as f32,
                if ev.kind == Kind::Consume { ev.state as f32 / 1000.0 } else { rgb as f32 },
                if ev.kind == Kind::Consume { ev.miner as f32 / 1000.0 } else { material as f32 },
            ]);
            if self.out.len() == STRIDE * MAX_EVENTS { break; }
        }
        (self.out.len() / STRIDE) as u32
    }
}

fn mineable_cube(state: u16) -> bool {
    state != 0 && (full_block(state) || matches!(palette::mining_profile(state).material,
        palette::Material::Glass | palette::Material::Foliage))
}

fn full_block(state: u16) -> bool {
    let desc = palette::render_desc(state);
    desc.class == mesher::CLASS_OPAQUE && desc.flags & (mesher::F_HALF_SLAB | mesher::F_TOP_SLAB | mesher::F_THIN_LAYER | mesher::F_FLUID) == 0
}

/// [tick, kind, x, y, z, a, b, c]. Block: lead, RGB24, material;
/// crack: stage, 0, 0; consume: particle count, pitch, volume.
#[unsafe(no_mangle)]
pub extern "C" fn sample_effects(tick: u32, x: f32, y: f32, z: f32) -> u32 {
    ENGINE.with(|cell| {
        let e = &mut *cell.borrow_mut();
        e.effects.sample(e.active_dim, &e.worlds[e.active_dim], &e.poses_by_slot, tick, [x, y, z])
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn effects_ptr() -> *const f32 {
    ENGINE.with(|cell| cell.borrow().effects.out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn shadow_floor(x: f32, y: f32, z: f32) -> f32 {
    ENGINE.with(|cell| {
        let e = cell.borrow();
        let w = e.active_world();
        let x = (x + w.origin_x as f32).floor() as i32;
        let z = (z + w.origin_z as f32).floor() as i32;
        for depth in 0..=3 {
            let by = y.floor() as i32 - depth;
            let state = w.get_block(x, by, z);
            if state == 0 { continue; }
            let desc = palette::render_desc(state);
            let top = if desc.flags & mesher::F_HALF_SLAB != 0 && desc.flags & mesher::F_TOP_SLAB == 0 {
                0.5
            } else if full_block(state) || desc.flags & mesher::F_TOP_SLAB != 0 {
                1.0
            } else if desc.flags & mesher::F_FLUID != 0 { break } else { continue };
            let floor = by as f32 + top;
            if floor <= y + 0.08 { return floor; }
            break;
        }
        f32::NAN
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(tick: u32, kind: &str, label: &str) -> ReplayMarker {
        ReplayMarker { tick, kind: kind.into(), label: label.into() }
    }

    #[test]
    fn explicit_cracks_survive_rewind_switches_and_competing_miners() {
        let dig = |tick, kind, slot, x, stage| action(tick, kind, &format!(
            r#"{{"slot":{slot},"dim":0,"x":{x},"y":65,"z":3,"state":1,"stage":{stage}}}"#
        ));
        let mut fx = Effects::default();
        fx.actions(&[
            dig(1, "v8.dig", 0, 0, 2),
            dig(2, "v8.dig", 1, 0, 1),
            dig(3, "v8.progress", 1, 0, 6),
            dig(4, "v8.abort", 1, 0, -1),
            dig(4, "v8.dig", 1, 1, 3),
            dig(5, "v8.abort", 0, 0, -1),
            dig(6, "v8.break", 1, 1, -1),
        ], 2);
        let mut world = WorldStore::default();
        world.set_block(0, 65, 3, 1);
        world.set_block(1, 65, 3, 1);
        for (tick, count, stage) in [(3, 1, 6.), (4, 2, 2.), (5, 1, 3.), (2, 1, 2.)] {
            assert_eq!(fx.sample(0, &world, &[], tick, [0., 65., 0.]), count);
            assert_eq!(fx.out[1], Kind::Crack as u8 as f32);
            assert_eq!(fx.out[5], stage);
        }
        assert_eq!(fx.events[0].len(), 1);
        assert_eq!(fx.events[0][0].tick, 6);
        assert_eq!(fx.events[0][0].pos, [1.5, 65.5, 3.5]);
        assert_eq!(fx.sample(0, &world, &[], 6, [0., 65., 0.]), 1);
        assert_eq!(fx.out[1], Kind::Mine as u8 as f32);
    }

    #[test]
    fn cancelled_use_and_instant_projectile_are_seekable_between_pose_samples() {
        let mut fx = Effects::default();
        let item = r#"{"slot":0,"dim":0,"hand":1,"item":31}"#;
        let projectile = r#"{"dim":0,"x":1,"y":64,"z":2,"projectile":"minecraft:ender_pearl"}"#;
        fx.actions(&[
            action(2, "v8.use", item), action(3, "v8.stop", item),
            action(3, "v8.launch", projectile), action(3, "v8.impact", projectile),
            action(4, "v8.bite", r#"{"dim":0,"x":1,"y":64,"z":2,"particles":16,"pitch":0.95,"volume":0.5}"#),
        ], 1);
        let mut p = PoseSample {
            slot: 0, tick: 1, flags: pf::ALIVE | pf::RIDING, hp_half: 20, absorption: 0,
            x: 0., y: 64., z: 0., yaw: 0., pitch: 0., held_item: 1, off_hand: 31, armor: [0; 4],
        };
        assert_eq!(fx.apply_use(0, 3., &mut p), Some(0.));
        assert_eq!(p.flags & pf::USING_ITEM, 0);
        assert_eq!(fx.apply_use(0, 2.5, &mut p), Some(0.5));
        assert_ne!(p.flags & pf::USING_OFFHAND, 0);
        let world = WorldStore::default();
        assert_eq!(fx.sample(0, &world, &[], 3, [0., 64., 0.]), 2);
        assert_eq!(fx.out[1], Kind::Shoot as u8 as f32);
        assert_eq!(fx.out[9], Kind::Pearl as u8 as f32);
        assert_eq!(fx.sample(0, &world, &[], 4, [0., 64., 0.]), 3);
        assert_eq!(&fx.out[21..], &[16., 0.95, 0.5]);
    }

    #[test]
    fn simultaneous_removals_only_suppress_nearby_breaks() {
        let mut engine = Engine::new();
        let log = BlockDelta {
            tick: 255, dim: 0, x: -1, y: 70, z: 15, old_state: 140, new_state: 0,
        };
        let mut changes = vec![log, BlockDelta { tick: 254, x: 1, z: 16, ..log }];
        changes.extend((0..60).map(|i| BlockDelta { x: 50 + i, ..log }));
        changes.push(BlockDelta { x: 1, z: 16, new_state: 2, ..log });
        for (i, d) in changes.iter().enumerate() {
            engine.deltas_by_chunk.entry((d.dim, d.x >> 4, d.z >> 4)).or_default().push(i as u32);
        }
        assert!(!nearby_removal(&engine, &changes, &changes[0]));
        changes.last_mut().unwrap().new_state = 0;
        assert!(nearby_removal(&engine, &changes, &changes[0]));
    }

    #[test]
    fn mining_requires_a_visible_target_and_uses_the_held_items_speed() {
        palette::load_blocks_json(br#"{
            "state_fields":["props","light","solid_render","blocks_motion","air","map_color","emissive","fluid"],
            "blocks":[{"name":"minecraft:oak_log","state_min":1,"state_max":1}],
            "states":[[[],0,false,false,true,0,false,"minecraft:empty"],
                      [[],0,true,true,false,9402184,false,"minecraft:empty"]]
        }"#).unwrap();
        let mut engine = Engine::new();
        let delta = BlockDelta {
            tick: 80, dim: 0, x: 0, y: 65, z: 3, old_state: 1, new_state: 0,
        };
        engine.poses_by_slot = vec![(0..80).step_by(2).map(|tick| PoseSample {
            tick, slot: 0, x: 0.5, y: 64.0, z: 0.5, yaw: 0.0, pitch: 0.0,
            flags: pf::ALIVE | pf::SWINGING, hp_half: 20, absorption: 0,
            held_item: 42, off_hand: 0, armor: [0; 4],
        }).collect()];
        let lead = |e: &Engine| mining_lead(e, &[vec![]], &delta);
        engine.cached_items.insert(42, "oak_boat".into());
        assert_eq!(lead(&engine), Some((60, 0)));
        engine.cached_items.insert(42, "iron_axe".into());
        assert_eq!(lead(&engine), Some((10, 0)));
        engine.cached_items.insert(42, "diamond_pickaxe".into());
        assert_eq!(lead(&engine), Some((60, 0)));

        let mut effects = Effects::default();
        effects.events[0].push(Event {
            tick: 80, kind: Kind::Mine, lead: 60, state: 1, miner: 0, pos: [0.5, 65.5, 3.5],
        });
        let mut world = WorldStore::default();
        world.set_block(0, 65, 3, 1);
        let sample = |fx: &mut Effects, w: &WorldStore, t| {
            fx.sample(0, w, &engine.poses_by_slot, t, [0.5, 65.62, 0.5])
        };
        assert_eq!(sample(&mut effects, &world, 19), 0);
        assert_eq!(sample(&mut effects, &world, 20), 1);
        assert_eq!(&effects.out[5..], &[60.0, 9402184.0, 1.0]);
        world.set_block(0, 65, 2, 1);
        assert_eq!(sample(&mut effects, &world, 79), 0);
        for p in &mut engine.poses_by_slot[0] { p.flags = pf::ALIVE; }
        assert_eq!(lead(&engine), None);
        for p in &mut engine.poses_by_slot[0] {
            p.flags |= pf::SWINGING;
            p.yaw = 90.0;
        }
        assert_eq!(lead(&engine), None);
    }
}
