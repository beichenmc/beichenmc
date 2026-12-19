//! Run-local state shared by gameplay hooks and end-of-tick sampling. No client
//! claims, NBT, profile blobs or private GUI contents belong in these tracks.
use super::{ActiveRunReplay, KILLER_WINDOW_TICKS, RecordingProfile};
use crate::ServerState;
use beichen_menu::{Backing, MenuKind};
use beichen_player::Player;
use beichen_replay::MatchRecorder;
use mc_protocol::item::Slot;
use rustc_hash::{FxHashMap, FxHasher};
use serde::Serialize;
use std::hash::{Hash, Hasher};

const MAX_ENTITIES: usize = 256;
const MAX_ASSISTS: usize = 32;

#[derive(Default)]
pub struct FidelityState {
    players: FxHashMap<(&'static str, u16), u64>,
    entities: FxHashMap<i32, (u64, u32, [u8; 16], u32)>,
    generation: u32,
    nearby: rustc_hash::FxHashSet<(u8, i32, i32)>,
    attackers: FxHashMap<u16, Vec<(u16, u32)>>,
    // Fan-out only has &ServerState. Never block it on writer I/O.
    cues: std::sync::Mutex<Vec<(&'static str, String)>>,
}

fn fingerprint(value: impl Hash) -> u64 {
    let mut hash = FxHasher::default();
    value.hash(&mut hash);
    hash.finish()
}

fn emit(rec: &mut MatchRecorder, tick: u32, kind: &str, data: impl Serialize) {
    if let Ok(label) = serde_json::to_string(&data)
        && label.len() <= u16::MAX as usize
    {
        rec.push_marker(tick, kind.into(), label);
    }
}

fn for_player(server: &mut ServerState, eid: i32, mut f: impl FnMut(&mut ActiveRunReplay, &Player, u32, u16)) {
    if server.services.replay.runs.is_empty() { return; }
    let Some(p) = server.players.players.get(&eid) else { return };
    for run in server.services.replay.runs.values_mut() {
        if !run.v8 || run.dim_for_level(p.level).is_none() { continue; }
        let Some(slot) = run.recorder.slot_of(p.identity.uuid.as_bytes()) else { continue };
        let tick = run.recorder.rel_tick(server.core.tick_count);
        f(run, p, tick, slot);
    }
}

impl FidelityState {
    /// A fixed set of channels per roster slot. Only build a payload when its
    /// wire-visible values change (in particular, not on every effect tick).
    pub fn changed(&mut self, kind: &'static str, slot: u16, key: impl Hash) -> bool {
        let hash = fingerprint(key);
        self.players.insert((kind, slot), hash) != Some(hash)
    }

    pub fn anchor(&mut self, dim: u8, x: i32, z: i32) {
        for cx in (x >> 5) - 1..=(x >> 5) + 1 {
            for cz in (z >> 5) - 1..=(z >> 5) + 1 {
                self.nearby.insert((dim, cx, cz));
            }
        }
    }

    pub fn near(&self, dim: u8, x: i32, z: i32) -> bool {
        self.nearby.contains(&(dim, x >> 5, z >> 5))
    }

    pub fn entity_changed(&mut self, eid: i32, uuid: [u8; 16], tick: u32, key: impl Hash) -> Option<u32> {
        let hash = fingerprint(key);
        if let Some((old, seen, identity, generation)) = self.entities.get_mut(&eid) {
            if *identity == uuid {
                *seen = tick;
                return (std::mem::replace(old, hash) != hash).then_some(*generation);
            }
        } else if self.entities.len() >= MAX_ENTITIES {
            return None;
        }
        self.generation += 1;
        self.entities.insert(eid, (hash, tick, uuid, self.generation));
        Some(self.generation)
    }

    pub fn finish_entities(&mut self, rec: &mut MatchRecorder, tick: u32) {
        #[derive(Serialize)]
        struct Removal { eid: i32, removed: bool }
        self.nearby.clear();
        self.entities.retain(|&eid, &mut (_, seen, _, _)| {
            if seen != tick {
                emit(rec, tick, "v8.entity", Removal { eid, removed: true });
            }
            seen == tick
        });
    }

    fn credit(&mut self, victim: u16, attacker: u16, tick: u32) {
        if victim == attacker { return; }
        let list = self.attackers.entry(victim).or_default();
        list.retain(|&(other, t)| other != attacker && u64::from(tick.saturating_sub(t)) <= KILLER_WINDOW_TICKS);
        if list.len() == MAX_ASSISTS { list.remove(0); }
        list.push((attacker, tick));
    }

    pub fn death(&mut self, rec: &mut MatchRecorder, tick: u32, slot: u16, killer: u16) {
        #[derive(Serialize)]
        struct Death { slot: u16, killer: Option<u16>, assists: Vec<u16> }
        let assists = self.attackers.remove(&slot).into_iter().flatten()
            .filter(|&(other, t)| other != killer && u64::from(tick.saturating_sub(t)) <= KILLER_WINDOW_TICKS)
            .map(|(other, _)| other).collect();
        emit(rec, tick, "v8.death", Death { slot, killer: (killer != u16::MAX).then_some(killer), assists });
    }

    /// Record the resolved damage before death processing, including hits
    /// wholly consumed by absorption and invulnerability-window top-ups.
    #[allow(clippy::too_many_arguments)]
    pub fn combat(
        server: &mut ServerState, eid: i32, owner: Option<i32>,
        source: &mc_rules::damage::DamageSource<'_>, raw: f32, result: &mc_rules::damage::HurtResult,
        swing: Option<(bool, f32)>, disabled: bool, velocity: Option<[f64; 3]>,
    ) {
        if server.services.replay.runs.is_empty() { return; }
        let owner_player = owner.and_then(|id| server.players.players.get(&id));
        let owner_uuid = owner_player.map(|p| *p.identity.uuid.as_bytes());
        let direct = source.direct_eid;
        let projectile = direct.and_then(|id| server.entity_of(id));
        let (weapon, crit) = match projectile.map(|e| &e.data) {
            Some(beichen_player::entity::store::EntData::Arrow { fired_from_weapon, crit, .. }) =>
                (fired_from_weapon.as_ref().map_or(0, |s| s.item.0), *crit),
            Some(beichen_player::entity::store::EntData::Trident { stack, .. }) => (stack.item.0, false),
            _ if swing.is_some() || source.is_direct() =>
                (owner_player.map_or(0, |p| pair(p.inventory.main_hand()).0), swing.is_some_and(|s| s.0)),
            _ => (0, false),
        };
        #[derive(Serialize)]
        struct Hit<'a> {
            slot: u16, attacker: Option<u16>, owner: Option<i32>, source: &'a str, direct: Option<i32>,
            weapon: u16, raw: f32, dealt: f32, absorbed: f32, blocked: f32, crit: bool,
            cooldown: Option<f32>, velocity: Option<[f64; 3]>, disabled: bool, success: bool,
        }
        for_player(server, eid, |run, _, tick, slot| {
            let rich = matches!(run.profile, RecordingProfile::Competitive | RecordingProfile::Cinematic);
            if !rich && result.dealt <= 0.0 && result.absorbed <= 0.0 && result.blocked <= 0.0 && !disabled { return; }
            let attacker = owner_uuid.and_then(|uuid| run.recorder.slot_of(&uuid));
            if let Some(other) = attacker && (result.dealt > 0.0 || result.absorbed > 0.0) {
                run.fidelity.credit(slot, other, tick);
            }
            emit(&mut run.recorder, tick, "v8.combat", Hit {
                slot, attacker, owner, source: source.ty.name, direct, weapon, raw, dealt: result.dealt,
                absorbed: result.absorbed, blocked: result.blocked, crit, cooldown: swing.map(|s| s.1),
                velocity: if run.profile == RecordingProfile::Compact { None } else { velocity },
                disabled, success: result.success,
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn explosion(
        server: &mut ServerState, level: crate::level::LevelId, center: mc_data::math::Vec3,
        radius: f32, direct: Option<i32>, owner: Option<i32>, particle: &str, sound: &str,
        pushes: &[(i32, mc_data::math::Vec3)],
    ) {
        #[derive(Serialize)]
        struct Blast<'a> {
            slot: Option<u16>, direct: Option<i32>, dim: u8, x: f64, y: f64, z: f64,
            radius: f32, particle: &'a str, sound: &'a str, impulses: Vec<(u16, f64, f64, f64)>,
        }
        let players = &server.players.players;
        for run in server.services.replay.runs.values_mut() {
            if !run.v8 { continue; }
            let Some(bound) = run.levels.iter().find(|b| b.level_id == level) else { continue };
            if !bound.region.contains(center.x.floor() as i32, center.y.floor() as i32, center.z.floor() as i32) { continue; }
            let rec = &mut run.recorder;
            let tick = rec.rel_tick(server.core.tick_count);
            let player_slot = |eid| players.get(&eid).and_then(|p| rec.slot_of(p.identity.uuid.as_bytes()));
            let slot = owner.and_then(player_slot);
            let impulses = pushes.iter().filter_map(|(eid, v)| {
                Some((player_slot(*eid)?, v.x, v.y, v.z))
            }).take(256).collect();
            let blast = Blast {
                slot, direct, dim: bound.dim, x: center.x - f64::from(rec.offset_x),
                y: center.y, z: center.z - f64::from(rec.offset_z), radius, particle, sound, impulses,
            };
            emit(rec, tick, "v8.explosion", blast);
        }
    }

    pub fn motion(server: &mut ServerState, eid: i32) {
        #[derive(Serialize)]
        struct Motion { slot: u16, velocity: [f64; 3] }
        for_player(server, eid, |run, p, tick, slot| {
            if run.profile != RecordingProfile::Compact {
                emit(&mut run.recorder, tick, "v8.knockback", Motion { slot, velocity: [p.delta.x, p.delta.y, p.delta.z] });
            }
        });
    }

    pub fn xp(server: &mut ServerState, player: i32, eid: i32, value: i32) {
        #[derive(Serialize)]
        struct Xp { slot: u16, eid: i32, value: i32 }
        for_player(server, player, |run, _, tick, slot| {
            if run.profile != RecordingProfile::Compact {
                emit(&mut run.recorder, tick, "v8.xp", Xp { slot, eid, value });
            }
        });
    }

    /// Called only from the actual send branch. The bitset is local to one
    /// fan-out and prevents recording the same packet once per recipient.
    #[allow(clippy::too_many_arguments)]
    fn cue(
        server: &ServerState, viewer: &Player, seen: &mut u64, actor: Option<i32>,
        pos: mc_data::math::Vec3, kind: &'static str, data: impl Serialize,
    ) {
        #[derive(Serialize)]
        struct Cue<T> {
            slot: Option<u16>, dim: u8, x: f64, y: f64, z: f64,
            #[serde(flatten)]
            data: T,
        }
        for (index, run) in server.services.replay.runs.values().take(64).enumerate() {
            let bit = 1u64 << index;
            if *seen & bit != 0 { continue; }
            if !run.v8 || run.profile != RecordingProfile::Cinematic {
                *seen |= bit;
                continue;
            }
            if !run.participants.contains(viewer.identity.uuid.as_bytes()) { continue; }
            *seen |= bit;
            let Some(b) = run.levels.iter().find(|b| b.level_id == viewer.level) else { continue };
            if !b.region.contains(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32) { continue; }
            let Ok(mut cues) = run.fidelity.cues.try_lock() else { continue };
            if cues.len() >= 64 { continue; }
            let slot = actor.and_then(|id| server.players.players.get(&id))
                .and_then(|p| run.recorder.slot_of(p.identity.uuid.as_bytes()));
            let cue = Cue {
                slot, dim: b.dim, x: pos.x - f64::from(run.recorder.offset_x),
                y: pos.y, z: pos.z - f64::from(run.recorder.offset_z), data: &data,
            };
            if let Ok(label) = serde_json::to_string(&cue) { cues.push((kind, label)); }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sound(
        server: &ServerState, viewer: &Player, seen: &mut u64, actor: Option<i32>,
        pos: mc_data::math::Vec3, sound: &str, volume: f32, pitch: f32, seed: i64,
    ) {
        #[derive(Serialize)]
        struct Sound<'a> {
            sound: &'a str, volume: f32, pitch: f32,
            #[serde(serialize_with = "seed_string")]
            seed: i64,
        }
        fn seed_string<S: serde::Serializer>(seed: &i64, s: S) -> Result<S::Ok, S::Error> {
            s.collect_str(seed)
        }
        if sound.len() <= 128 {
            Self::cue(server, viewer, seen, actor, pos, "v8.sound", Sound { sound, volume, pitch, seed });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn particle(
        server: &ServerState, viewer: &Player, seen: &mut u64, actor: Option<i32>,
        pos: mc_data::math::Vec3, particle: i32, count: i32, offset: mc_data::math::Vec3, speed: f32,
    ) {
        #[derive(Serialize)]
        struct Particle { particle: i32, count: i32, offset: [f64; 3], speed: f32 }
        Self::cue(server, viewer, seen, actor, pos, "v8.particle", Particle {
            particle, count, offset: [offset.x, offset.y, offset.z], speed,
        });
    }

    pub fn flush_cues(&mut self, rec: &mut MatchRecorder, tick: u32) {
        if let Ok(cues) = self.cues.get_mut() {
            for (kind, label) in cues.drain(..) { rec.push_marker(tick, kind.into(), label); }
        }
    }

    pub fn missed(server: &mut ServerState, eid: i32, target: i32, strength: f32) {
        #[derive(Serialize)]
        struct Miss { slot: u16, target: i32, cooldown: f32, weapon: u16 }
        for_player(server, eid, |run, p, tick, slot| {
            if run.profile != RecordingProfile::Compact {
                emit(&mut run.recorder, tick, "v8.miss", Miss {
                    slot, target, cooldown: strength, weapon: pair(p.inventory.main_hand()).0,
                });
            }
        });
    }

    pub fn heal(server: &mut ServerState, eid: i32, amount: f32) {
        #[derive(Serialize)]
        struct Heal { slot: u16, amount: f32 }
        for_player(server, eid, |run, _, tick, slot| {
            emit(&mut run.recorder, tick, "v8.heal", Heal { slot, amount });
        });
    }

    pub fn pickup(server: &mut ServerState, player: i32, eid: i32, item: u16, count: i32) {
        #[derive(Serialize)]
        struct Pickup { slot: u16, eid: i32, item: u16, count: i32 }
        for_player(server, player, |run, _, tick, slot| {
            if run.profile != RecordingProfile::Compact {
                emit(&mut run.recorder, tick, "v8.pickup", Pickup { slot, eid, item, count });
            }
        });
    }

    /// Hook after the click engine writes back the actual cursor/grid, before
    /// another accepted click in this tick can overwrite the intermediate state.
    pub fn transaction(server: &mut ServerState, eid: i32, index: i16, button: i8, input: i32) {
        #[derive(Serialize)]
        struct Click { slot: u16, id: i32, index: i16, button: i8, input: i32, stack: (u16, i32), cursor: (u16, i32) }
        for_player(server, eid, |run, p, tick, slot| {
            if run.profile == RecordingProfile::Compact || private_menu(p) { return; }
            let id = p.open_menu.as_ref().map_or(0, |m| m.id);
            let stack = usize::try_from(index).ok().and_then(|i| menu_slot(p, i)).map_or((0, 0), pair);
            emit(&mut run.recorder, tick, "v8.click", Click { slot, id, index, button, input, stack, cursor: cursor(p) });
            run.fidelity.menu(&mut run.recorder, tick, slot, p);
        });
    }

    pub fn menu(&mut self, rec: &mut MatchRecorder, tick: u32, slot: u16, p: &Player) {
        #[derive(Serialize)]
        struct Snapshot<'a> {
            slot: u16, id: i32, kind: &'static str, cursor: (u16, i32), items: Vec<(usize, u16, i32)>, data: &'a [i32],
        }
        let (id, kind, n, data) = if let Some(m) = &p.open_menu {
            let kind = menu_kind(&m.kind);
            if private_menu(p) { (m.id, kind, 0, &[][..]) } else {
                // Enchanting data includes a player RNG seed, not spectator state.
                let data = if matches!(m.kind, MenuKind::Enchant { .. }) { &m.data[..m.data.len().min(3)] }
                    else { &m.data[..m.data.len().min(32)] };
                (m.id, kind, m.slots.len().min(128), data)
            }
        } else { (0, "inventory", 5, &[][..]) };
        let cursor = if private_menu(p) { (0, 0) } else { cursor(p) };
        let mut hash = FxHasher::default();
        for i in 0..n {
            if let Some(s) = menu_slot(p, i) { (i, pair(s)).hash(&mut hash); }
        }
        if !self.changed("menu", slot, (id, kind, cursor, hash.finish(), data)) { return; }
        let items = (0..n).filter_map(|i| {
            let (item, count) = pair(menu_slot(p, i)?);
            (count > 0).then_some((i, item, count))
        }).collect();
        emit(rec, tick, "v8.menu", Snapshot { slot, id, kind, cursor, items, data });
    }
}

fn pair(s: &Slot) -> (u16, i32) {
    s.0.as_ref().map_or((0, 0), |stack| (stack.item.0, stack.count))
}

fn cursor(p: &Player) -> (u16, i32) {
    pair(p.open_menu.as_ref().map_or(&p.inventory.carried, |m| &m.carried))
}

fn menu_slot(p: &Player, i: usize) -> Option<&Slot> {
    if let Some(m) = &p.open_menu {
        match m.slots.get(i)?.backing {
            Backing::Local(index) => m.locals.get(index),
            Backing::Inv(index) => p.inventory.slots.get(index),
        }
    } else {
        match i {
            0 => Some(&p.craft_result),
            1..=4 => p.craft_grid.get(i - 1),
            _ => p.inventory.slots.get(i),
        }
    }
}

fn private_menu(p: &Player) -> bool {
    p.open_menu.as_ref().is_some_and(|m| matches!(m.kind, MenuKind::Gui { .. } | MenuKind::FreeGui { .. }))
}

fn menu_kind(kind: &MenuKind) -> &'static str {
    use MenuKind::*;
    match kind {
        Player => "inventory", Crafting { .. } => "crafting", Chest { .. } => "chest",
        Enchant { .. } => "enchanting", Anvil { .. } => "anvil", Smithing { .. } => "smithing",
        Grindstone { .. } => "grindstone", Brewing { .. } => "brewing", Furnace { kind, .. } => kind.block_name(),
        Shulker { .. } => "shulker", EnderChest { .. } => "ender_chest", EntityChest { .. } => "vehicle_chest",
        EntityHopper { .. } => "vehicle_hopper", MountInventory { .. } => "mount", Stonecutter { .. } => "stonecutter",
        Loom { .. } => "loom", Cartography { .. } => "cartography", Gui { .. } | FreeGui { .. } => "plugin",
        TeamInventory { .. } => "team_inventory", Merchant { .. } => "merchant", Beacon { .. } => "beacon",
        Lectern { .. } => "lectern", Hopper { .. } => "hopper", Dispenser { .. } => "dispenser", Crafter { .. } => "crafter",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assist_window_deduplicates_and_excludes_self_damage() {
        let mut state = FidelityState::default();
        state.credit(1, 1, 0);
        state.credit(1, 2, 0);
        state.credit(1, 3, 1);
        state.credit(1, 3, 10);
        state.credit(1, 4, KILLER_WINDOW_TICKS as u32 + 1);
        assert_eq!(state.attackers[&1], [(3, 10), (4, KILLER_WINDOW_TICKS as u32 + 1)]);
    }

    #[test]
    fn stationary_entities_dont_repeat_and_reused_ids_reseed() {
        let mut state = FidelityState::default();
        assert_eq!(state.entity_changed(42, [1; 16], 0, 7), Some(1));
        assert_eq!(state.entity_changed(42, [1; 16], 1, 7), None);
        assert_eq!(state.entity_changed(42, [2; 16], 2, 7), Some(2));
        for id in 100..100 + MAX_ENTITIES as i32 { state.entity_changed(id, [3; 16], 2, id); }
        assert_eq!(state.entities.len(), MAX_ENTITIES);
        assert_eq!(state.entity_changed(42, [2; 16], 3, 8), Some(2));
    }
}
