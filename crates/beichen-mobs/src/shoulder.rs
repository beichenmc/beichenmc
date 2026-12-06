//! Shoulder riding — `ShoulderRidingEntity` (parrots) and the `Player` half of
//! it: `setEntityOnShoulder`, `handleShoulderEntities`,
//! `removeEntitiesOnShoulder` and `respawnEntityOnShoulder`
//! (`world/entity/animal/parrot/ShoulderRidingEntity`,
//! `world/entity/player/Player`,
//! `server/level/ServerPlayer`).
//!
//! A parrot that lands on a shoulder is **removed from the world** and its
//! whole entity NBT is stored in the player (`shoulderEntityLeft`/
//! `shoulderEntityRight`). The client draws it from the player's
//! `DATA_SHOULDER_PARROT_LEFT`/`_RIGHT` metadata (ids 19/20, an
//! `OptionalUnsignedInt` carrying the parrot variant), so no vehicle relation
//! and no entity packets are involved.

use mc_data::math::Vec3;
use mc_nbt::{Compound, Tag};

use beichen_player::entity::store::EntData;
use crate::entities;
use beichen_state::misc_state::SoundSource;

/// `ShoulderRidingEntity.RIDE_COOLDOWN` (`ShoulderRidingEntity`) — the
/// `rideCooldownCounter > 100` gate on `canSitOnShoulder`.
pub const RIDE_COOLDOWN: i32 = 100;

/// `ServerPlayer.removeEntitiesOnShoulder`'s 20-tick grace (`ServerPlayer`).
pub const SHOULDER_REMOVE_GRACE_TICKS: i64 = 20;

/// [`Player::setEntityOnShoulder`](net.minecraft) for our `Player`: the left
/// shoulder first, then the right, refusing a passenger/airborne/wet player
/// (`ServerPlayer`).
fn try_set_on_shoulder(server: &mut beichen_state::ServerState, player_eid: i32, tag: Compound) -> bool {
    // `isInWater()` — the same physics probe the rest of the player tick uses.
    if is_in_water(server, player_eid) {
        return false;
    }
    let (ok_left, ok_right) = {
        let Some(p) = server.players().players.get(&player_eid) else { return false };
        if p.vehicle.is_some() || !p.on_ground || p.is_in_powder_snow {
            return false;
        }
        (p.shoulder_entity_left.is_none(), p.shoulder_entity_right.is_none())
    };
    let game_time = server.core().tick_count as i64;
    let Some(p) = server.players_mut().players.get_mut(&player_eid) else { return false };
    if ok_left {
        p.shoulder_entity_left = Some(tag);
        p.time_entity_sat_on_shoulder = game_time;
        true
    } else if ok_right {
        p.shoulder_entity_right = Some(tag);
        p.time_entity_sat_on_shoulder = game_time;
        true
    } else {
        false
    }
}

/// `ShoulderRidingEntity.setEntityOnShoulder(ServerPlayer)`
/// (`ShoulderRidingEntity`): `saveWithoutId` + `id` into a tag, hand
/// it to the player, then `discard()` the entity. Returns whether it landed.
pub fn set_entity_on_shoulder(server: &mut beichen_state::ServerState, parrot_eid: i32, player_eid: i32) -> bool {
    let Some(tag) = server
        .entity_of(parrot_eid)
        .map(beichen_player::entity::nbt::entity_to_nbt)
    else {
        return false;
    };
    // `this.discard()` only runs when the player accepted the tag.
    if try_set_on_shoulder(server, player_eid, tag) {
        crate::entities::remove_entity(server, parrot_eid);
        // `setShoulderEntityLeft/Right` → `setShoulderParrotLeft/Right`
        // (`ServerPlayer`): the metadata the client draws from.
        push_shoulder_meta(server, player_eid);
        true
    } else {
        false
    }
}

/// The parrot variant a shoulder tag carries, for
/// `DATA_SHOULDER_PARROT_LEFT`/`_RIGHT` (`ServerPlayer.extractParrotVariant`,
/// `ServerPlayer` + `Parrot.Variant`).
pub fn shoulder_variant(tag: &Compound) -> Option<u32> {
    if tag.get_str("id") != Some("minecraft:parrot") {
        return None;
    }
    Some(tag.get("Variant").and_then(|t| t.as_f64()).unwrap_or(0.0) as u32)
}

/// Re-push the player's shoulder metadata (ids 19/20) from the stored tags.
fn push_shoulder_meta(server: &mut beichen_state::ServerState, eid: i32) {
    let (left, right) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        (
            p.shoulder_entity_left.as_ref().and_then(shoulder_variant),
            p.shoulder_entity_right.as_ref().and_then(shoulder_variant),
        )
    };
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    p.meta_queue.push(mc_protocol::metadata::EntityDataItem::new(
        beichen_player::meta::SHOULDER_PARROT_LEFT,
        mc_protocol::metadata::EntityDataValue::OptionalUnsignedInt(left),
    ));
    p.meta_queue.push(mc_protocol::metadata::EntityDataItem::new(
        beichen_player::meta::SHOULDER_PARROT_RIGHT,
        mc_protocol::metadata::EntityDataValue::OptionalUnsignedInt(right),
    ));
    p.meta_dirty = true;
}

/// `ServerPlayer.respawnEntityOnShoulder(CompoundTag)`
/// (`ServerPlayer`): recreate the entity from its tag, re-own it
/// when it is a `TamableAnimal`, place it 0.7 above the player's feet and add
/// it back to the level.
fn respawn_on_shoulder(server: &mut beichen_state::ServerState, player_eid: i32, tag: Compound) {
    if tag.is_empty() {
        return;
    }
    let (pos, level) = {
        let Some(p) = server.players().players.get(&player_eid) else { return };
        (p.pos, p.level)
    };
    let Some(eid) = crate::mobs::spawn_entity_from_nbt(server, level, &tag) else { return };
    // `entity.setPos(this.getX(), this.getY() + 0.7, this.getZ())`.
    let at = Vec3::new(pos.x, pos.y + 0.699999988079071, pos.z);
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = at;
    }
    // `if (entity instanceof TamableAnimal tamed) tamed.setOwner(this)`.
    let owner_uuid = server.players().players.get(&player_eid).map(|p| p.identity.uuid);
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
        && let beichen_player::entity::living::MobVariant::Parrot { tame, owner, .. } = &mut mob.variant
    {
        *owner = owner_uuid;
        *tame = true;
    }
    crate::mobs::broadcast_mob_equipment(server, eid);
}

/// `ServerPlayer.removeEntitiesOnShoulder` (`ServerPlayer`): once
/// `timeEntitySatOnShoulder + 20 < gameTime`, every shoulder tag is respawned
/// beside the player and cleared.
pub fn remove_entities_on_shoulder(server: &mut beichen_state::ServerState, eid: i32) {
    let (due, left, right) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let due = p.time_entity_sat_on_shoulder + SHOULDER_REMOVE_GRACE_TICKS < server.core().tick_count as i64;
        (due, p.shoulder_entity_left.clone(), p.shoulder_entity_right.clone())
    };
    if !due || (left.is_none() && right.is_none()) {
        return;
    }
    if let Some(tag) = left {
        respawn_on_shoulder(server, eid, tag);
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.shoulder_entity_left = None;
    }
    if let Some(tag) = right {
        respawn_on_shoulder(server, eid, tag);
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.shoulder_entity_right = None;
    }
    push_shoulder_meta(server, eid);
}

/// `Parrot.getAmbient` (`Parrot`): 1 in 1000 (outside peaceful)
/// a random imitated mob sound, otherwise `entity.parrot.ambient`.
fn ambient_sound(difficulty_peaceful: bool, ri: i32, pick: i32) -> &'static str {
    if !difficulty_peaceful && ri == 0 {
        crate::mobs::pets::imitation_sound_at(pick)
    } else {
        "minecraft:entity.parrot.ambient"
    }
}

/// `ServerPlayer.playShoulderEntityAmbientSound` (`ServerPlayer`):
/// for a non-empty, non-`Silent` shoulder tag, one time in 200 the stored parrot
/// makes an ambient sound — unless it imitates a nearby mob instead
/// (`Parrot.imitateNearbyMobs` consumes the same roll). The sound plays at the
/// player on `Player.getSoundSource()` = PLAYERS with pitch `getPitch`
/// (`Parrot`).
fn play_shoulder_ambient_sound(server: &mut beichen_state::ServerState, eid: i32, tag: &Compound) {
    if tag.is_empty() || matches!(tag.get("Silent"), Some(Tag::Byte(b)) if *b != 0) {
        return;
    }
    let peaceful = crate::spawning::difficulty_is_peaceful(server);
    // `this.random` — the player's own `Entity.random` stream.
    let (roll, ambient_roll, pick, pitch) = entities::with_entity_random(server, eid, |_, rng| {
        let roll = rand::Rng::random_range(rng, 0..200i32);
        let ambient_roll = rand::Rng::random_range(rng, 0..1000i32);
        let pick = rand::Rng::random_range(rng, 0..40i32);
        // `Parrot.getPitch`: `(nextFloat() - nextFloat()) * 0.2 + 1`.
        let pitch = (rand::Rng::random::<f32>(rng) - rand::Rng::random::<f32>(rng)) * 0.2 + 1.0;
        (roll, ambient_roll, pick, pitch)
    });
    if roll != 0 {
        return;
    }
    // `entityType == EntityTypes.PARROT` — only parrots are stored on shoulders.
    if tag.get_str("id") != Some("minecraft:parrot") {
        return;
    }
    // `!Parrot.imitateNearbyMobs(level, this)` — when a nearby mob is imitated
    // that path already played its sound, so nothing more happens here.
    if crate::mobs::pets::imitate_nearby_mobs(server, eid) {
        return;
    }
    let sound = ambient_sound(peaceful, ambient_roll, pick);
    let pos = server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default();
    entities::broadcast_sound(server, server.player_level(eid), sound, pos, SoundSource::Players, 1.0, pitch);
}

/// `ServerPlayer.handleShoulderEntities` (`ServerPlayer`): a
/// player falling more than 0.5, in water, flying, sleeping or in powder snow
/// drops the parrots. (The ambient imitation sound is not ported.)
pub fn handle_shoulder_entities(server: &mut beichen_state::ServerState, eid: i32) {
    let (falls, flying, sleeping, powder) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        (
            p.fall_distance > 0.5,
            p.is_flying,
            p.sleeping_pos.is_some(),
            p.is_in_powder_snow,
        )
    };
    let wet = is_in_water(server, eid);
    let drop = falls || wet || flying || sleeping || powder;
    // `playShoulderEntityAmbientSound(this.getShoulderEntityLeft())` and the
    // right tag, before the drop check (`ServerPlayer`).
    let (left, right) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        (p.shoulder_entity_left.clone(), p.shoulder_entity_right.clone())
    };
    if let Some(tag) = &left {
        play_shoulder_ambient_sound(server, eid, tag);
    }
    if let Some(tag) = &right {
        play_shoulder_ambient_sound(server, eid, tag);
    }
    if drop {
        remove_entities_on_shoulder(server, eid);
    }
}

/// `Entity.isInWater()` for a player: fluid in the feet cells (the mob-path
/// probe, `mobs::fluid_state`).
pub fn is_in_water(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(p) = server.players().players.get(&eid) else { return false };
    let world = &server.level(p.level).world;
    crate::mobs::fluid_state(world, p.pos, 0.6).0
}

/// The player-side `setEntityOnShoulder` used by the goal
/// (`LandOnOwnersShoulderGoal.tick`, `LandOnOwnersShoulderGoal`).
pub fn land_on_shoulder(server: &mut beichen_state::ServerState, parrot_eid: i32) -> bool {
    let Some(owner) = server
        .entity_of(parrot_eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => match &mob.variant {
                beichen_player::entity::living::MobVariant::Parrot { owner, .. } => *owner,
                _ => None,
            },
            _ => None,
        })
    else {
        return false;
    };
    let Some(player_eid) = server
        .players().players
        .values()
        .find(|p| p.identity.uuid == owner)
        .map(|p| p.eid)
    else {
        return false;
    };
    set_entity_on_shoulder(server, parrot_eid, player_eid)
}

/// Persist both shoulder tags into the player's NBT root
/// (`ServerPlayer.addAdditionalSaveData`, `ServerPlayer`).
pub fn write_shoulder_nbt(root: &mut Compound, p: &beichen_player::Player) {
    if let Some(tag) = &p.shoulder_entity_left {
        root.insert("ShoulderEntityLeft", Tag::Compound(tag.clone()));
    }
    if let Some(tag) = &p.shoulder_entity_right {
        root.insert("ShoulderEntityRight", Tag::Compound(tag.clone()));
    }
}
