//! The player's saved references to other entities: the mount (`RootVehicle`) and the ender pearls it owns (`ender_pearls`).
//!
//! Vanilla writes both from `ServerPlayer.addAdditionalSaveData` (`ServerPlayer` `saveParentVehicle`,
//! `saveEnderPearls`) and reads them back on join (`loadAndSpawnParentVehicle`, `loadAndSpawnEnderPearls`). The port keeps
//! the owner and the vehicle as entity ids, which do not survive a restart, so the loader binds both to the joining
//! player's new id.

use crate::host::WorldOps as _;
use crate::{entities, passengers};
use beichen_state::level::LevelId;
use beichen_player::entity::nbt::{entity_from_nbt, entity_to_nbt, read_uuid, uuid_tag, EntityLoad};
use beichen_player::entity::store::{EntData, ThrowableKind};
use mc_nbt::{Compound, List, Tag};
use uuid::Uuid;

/// `ServerPlayer.addAdditionalSaveData` (`ServerPlayer`): the mount, then the owned pearls. Stale keys from an
/// earlier save are dropped first, so a player who is no longer mounted or owns no pearls does not reload them.
pub fn save(server: &beichen_state::ServerState, eid: i32, root: &mut Compound) {
    root.remove("RootVehicle");
    root.remove("ender_pearls");
    save_root_vehicle(server, eid, root);
    save_ender_pearls(server, eid, root);
    save_last_hurt_by_player(server, eid, root);
}

/// `LivingEntity.addAdditionalSaveData` (`LivingEntity`): a player's `lastHurtByPlayer` is stored as the attacker's
/// UUID with the memory it has left (`lastHurtByPlayerMemoryTime` counts down from 100). The port keeps the attacker as an
/// entity id with the tick of the hit (`last_attacker`); the memory is the 100 ticks less the time since, and an attacker who
/// is not an online player, or a memory that has run out, is not stored.
fn save_last_hurt_by_player(server: &beichen_state::ServerState, eid: i32, root: &mut Compound) {
    let Some(&(att, tick)) = server.players().last_attacker.get(&eid) else { return };
    let elapsed = server.core().tick_count.saturating_sub(tick);
    if elapsed >= LAST_HURT_MEMORY as u64 {
        return;
    }
    if let Some(p) = server.players().players.get(&att) {
        root.insert("last_hurt_by_player", uuid_tag(p.identity.uuid));
        root.put_int("last_hurt_by_player_memory_time", LAST_HURT_MEMORY - elapsed as i32);
    }
}

/// `ServerPlayer.saveParentVehicle` (`ServerPlayer`): when the player rides a vehicle and the top of its chain
/// has exactly one player passenger, store the direct vehicle's UUID as `Attach` and the top vehicle as `Entity`.
fn save_root_vehicle(server: &beichen_state::ServerState, eid: i32, root: &mut Compound) {
    let Some(vehicle) = server.players().players.get(&eid).and_then(|p| p.vehicle) else { return };
    let Some(direct) = server.entity_of(vehicle) else { return };
    let mut top = direct;
    while let Some(up) = top.vehicle {
        match server.entity_of(up) {
            Some(e) => top = e,
            None => break,
        }
    }
    // `hasExactlyOnePlayerPassenger` (`Entity`): the whole tree under the top vehicle carries exactly one player.
    // A rider nested below another passenger counts too; `unload_quitter_entities` applies the same rule to decide
    // whether the vehicle leaves the world with the quitter.
    if !passengers::has_exactly_one_player_passenger(server, top.eid) {
        return;
    }
    let mut c = Compound::new();
    c.insert("Attach", uuid_tag(direct.uuid));
    let vehicle = beichen_player::entity::nbt::entity_tree_to_nbt(top, &|id| server.entity_of(id));
    c.insert("Entity", Tag::Compound(vehicle));
    root.insert("RootVehicle", Tag::Compound(c));
}

/// `ServerPlayer.saveEnderPearls` (`ServerPlayer`): one child per pearl this player owns, with the pearl's
/// entity data and the dimension it is in (`ender_pearl_dimension`).
fn save_ender_pearls(server: &beichen_state::ServerState, eid: i32, root: &mut Compound) {
    let mut list = Vec::new();
    for level in &server.worlds().levels {
        let dim = format!("{}:{}", level.dimension.namespace, level.dimension.path);
        for e in level.entities.iter() {
            if let EntData::Throwable { kind: ThrowableKind::EnderPearl, owner: Some(o), .. } = &e.data {
                if *o != eid {
                    continue;
                }
                let mut c = entity_to_nbt(e);
                c.insert("ender_pearl_dimension", Tag::String(dim.clone()));
                list.push(Tag::Compound(c));
            }
        }
    }
    if !list.is_empty() {
        root.insert("ender_pearls", Tag::List(List::from_vec(list)));
    }
}

/// `ServerPlayer.loadAndSpawnParentVehicle` (`ServerPlayer-`) and `loadAndSpawnEnderPearls`, run on join
/// once the player is in the world.
pub fn load(server: &mut beichen_state::ServerState, eid: i32, root: &Compound) {
    load_ender_pearls(server, eid, root);
    load_root_vehicle(server, eid, root);
    load_last_hurt_by_player(server, eid, root);
}

/// `LivingEntity.readAdditionalSaveData`'s `last_hurt_by_player` (`LivingEntity` writes it): the attacker is
/// matched by UUID among the online players, and its memory resumes where the save left it. An attacker who is not online
/// leaves nothing to remember.
fn load_last_hurt_by_player(server: &mut beichen_state::ServerState, eid: i32, root: &Compound) {
    let Some(uuid) = read_uuid(root.get("last_hurt_by_player")) else { return };
    let memory = root.get_int("last_hurt_by_player_memory_time").unwrap_or(0).clamp(0, LAST_HURT_MEMORY) as u64;
    if memory == 0 {
        return;
    }
    let attacker = server.players().players.iter().find(|(id, p)| **id != eid && p.identity.uuid == uuid).map(|(id, _)| *id);
    if let Some(att) = attacker {
        let now = server.core().tick_count;
        server.players_mut().last_attacker.insert(eid, (att, now.saturating_sub(LAST_HURT_MEMORY as u64 - memory)));
    }
}

/// `LivingEntity.lastHurtByPlayerMemoryTime`'s full span (`LivingEntity`, the countdown from 100).
const LAST_HURT_MEMORY: i32 = 100;

/// `ServerPlayer.loadAndSpawnEnderPearl` (`ServerPlayer`): a pearl whose UUID is already in its level is the
/// chunk's copy (`addWithUUID` refuses it) and keeps its place; the link to this player is set in both cases.
fn load_ender_pearls(server: &mut beichen_state::ServerState, eid: i32, root: &Compound) {
    let Some(Tag::List(list)) = root.get("ender_pearls") else { return };
    for tag in list.iter() {
        let Tag::Compound(c) = tag else { continue };
        let Some(dim) = c.get_str("ender_pearl_dimension") else { continue };
        let Some(level) = server.level_for_dimension(dim) else { continue };
        let Some(uuid) = read_uuid(c.get("UUID")) else { continue };
        let pearl = match existing_by_uuid(server, level, uuid) {
            Some(e) => Some(e),
            None => spawn_new(server, level, c).map(|(e, _)| e),
        };
        if let Some(pearl) = pearl {
            set_owner(server, pearl, eid);
        }
    }
}

/// `ServerPlayer.loadAndSpawnParentVehicle`: the top vehicle is loaded and the player is mounted on it when `Attach` names it.
/// A vehicle whose UUID is already in the level is the chunk's copy of the same boat; the player takes that copy, and only a
/// vehicle this load spawned is discarded when the mount fails (`ServerPlayer`).
fn load_root_vehicle(server: &mut beichen_state::ServerState, eid: i32, root: &Compound) {
    let Some(rv) = root.get_compound("RootVehicle") else { return };
    let Some(level) = server.players().players.get(&eid).map(|p| p.level) else { return };
    let Some(ent) = rv.get_compound("Entity") else { return };
    let Some(uuid) = read_uuid(ent.get("UUID")) else { return };
    let attach = read_uuid(rv.get("Attach"));
    let (vehicle, fresh) = match existing_by_uuid(server, level, uuid) {
        Some(e) => (e, false),
        None => match spawn_new(server, level, ent) {
            Some(spawned) => spawned,
            None => return,
        },
    };
    let is_attach = attach == Some(uuid);
    let mounted = is_attach && passengers::mount(server, eid, vehicle);
    if fresh && !mounted {
        entities::remove_entity(server, vehicle);
        return;
    }
    load_passengers(server, level, vehicle, ent);
}

/// `EntityType.loadEntityRecursive`'s `Passengers` (`Entity` writes them): each rider is the level's copy when
/// its UUID is already loaded (a chunk-saved rider, the same rule as the vehicle), else a fresh spawn, and it is mounted on
/// the vehicle it rode. Its own riders are loaded the same way.
fn load_passengers(server: &mut beichen_state::ServerState, level: LevelId, vehicle: i32, tag: &Compound) {
    let Some(Tag::List(list)) = tag.get("Passengers") else { return };
    for child in list.iter() {
        let Tag::Compound(c) = child else { continue };
        let Some(uuid) = read_uuid(c.get("UUID")) else { continue };
        let rider = match existing_by_uuid(server, level, uuid) {
            Some(e) => Some(e),
            None => spawn_new(server, level, c).map(|(e, _)| e),
        };
        if let Some(rider) = rider {
            passengers::mount(server, rider, vehicle);
            load_passengers(server, level, rider, c);
        }
    }
}

/// The entity in `level` with `uuid`, if one is loaded there.
fn existing_by_uuid(server: &beichen_state::ServerState, level: LevelId, uuid: Uuid) -> Option<i32> {
    server.level(level).entities.iter().find(|e| e.uuid == uuid).map(|e| e.eid)
}

/// `EntityType.loadEntityRecursive` followed by `ServerLevel.addWithUUID` (`ServerPlayer`): a fresh eid and the
/// level insert. Returns the new eid with `true`, or `None` when the data does not load or its UUID is already in the level.
fn spawn_new(server: &mut beichen_state::ServerState, level: LevelId, tag: &Compound) -> Option<(i32, bool)> {
    let uuid = read_uuid(tag.get("UUID"))?;
    if existing_by_uuid(server, level, uuid).is_some() {
        return None;
    }
    let loaded = match entity_from_nbt(tag) {
        EntityLoad::Live(e) => e,
        _ => return None,
    };
    let eid = server.alloc_eid();
    let rng_base = server.rng_base();
    let entry = loaded.uuid.to_string();
    let team = tag.get_str("Team").map(str::to_string);
    {
        let goals = server.mob_goals_fn();
        let (core, worlds, players, _) = server.state_split_mut();
        let lk = beichen_state::level::knobs_of_level(&core.level_knobs, &core.knobs, level);
        // A refused add (the level holds the UUID) is a failed `addWithUUID`: no tracker state, no team join.
        entities::add_loaded_entity_with_goals(
            &mut worlds.levels[level.0 as usize].entities,
            &mut players.tracker,
            eid,
            level,
            *loaded,
            lk,
            rng_base,
            goals,
        )?;
    }
    // `Entity.load`'s `Team` key (`Entity`), as the other load paths do.
    if let Some(team) = team {
        beichen_state::scoreboard::join_loaded_entity(server.players_mut(), &entry, &team);
    }
    Some((eid, true))
}

/// The pearl's owner link is an entity id, so it is bound to the joining player's new id.
fn set_owner(server: &mut beichen_state::ServerState, pearl: i32, owner: i32) {
    if let Some(e) = server.entity_of_mut(pearl) {
        if let EntData::Throwable { owner: o, .. } = &mut e.data {
            *o = Some(owner);
        }
    }
}
