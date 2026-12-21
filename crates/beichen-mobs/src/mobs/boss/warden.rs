//! Warden — `Warden`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Perf contract (AGENTS.md rule 11): the per-tick cost is bounded by the
//! *player count* and a fixed entity window, never by the world.
//! - Hearing is the vibration listener (`pre_tick`): the world crate queues the
//!   game events and the warden delivers them on its own tick, so the cost is
//!   the warden's own queue, never the entity store.
//! - The boom and the melee run from the `FIGHT` activity (`warden_brain.rs`);
//!   the boom's hit is a server action (`WardenSonicBoomHit`), so there is no
//!   ray and no entity scan on the tick path.
//!
//! Documented omissions:
//! - `Mob.checkDespawn` (`Mob`) discards in peaceful via
//!   the shared purge (the entity record's `allowed_in_peaceful` is false).

use beichen_player::anger_management::{AngerLevel, AngerManagement, Suspect, SuspectTick};
use beichen_player::pose;
use beichen_player::warden_spawn_tracker::{try_warn_shared, WardenSpawnTracker, MAX_WARNING_LEVEL};
use beichen_player::Player;
use beichen_world::access::PlayerProbe;
use beichen_world::sculk_shrieker::ShriekerResponse;
use beichen_world::vibration::{self, VibrationData};
use beichen_world::warden_vibration::{self, WardenReceive, WardenUser};
use mc_ai::brain::{Brain, LookTarget, MemoryModuleType, MemoryValue};
use mc_ai::world::WardenAngerView;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_rules::damage;
use mc_rules::effects::{MobEffect, MobEffectInstance};
use rustc_hash::FxHashMap;

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use crate::entities::{broadcast_entity_event, broadcast_sound};

/// `Entity.playSound(sound, volume, pitch)` (`Entity`) —
/// `Level.playSound(null, this.getX(), getY(), getZ(), sound,
/// this.getSoundSource(), volume, pitch)`: a POSITIONAL sound at the entity's
/// feet (not `ClientboundSoundEntityPacket`), which is what every `Warden`
/// sound is (`Warden`), on the warden's own level and
/// its `Monster` source (`Monster`).
fn warden_sound(server: &beichen_state::ServerState, eid: i32, sound: &str, volume: f32, pitch: f32) {
    let Some(e) = server.entity_of(eid) else { return };
    crate::entities::broadcast_sound(
        server,
        e.level,
        sound,
        e.feet_pos(),
        SoundSource::Hostile,
        volume,
        pitch,
    );
}
use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;
use crate::host::MobOps as _;
use beichen_state::misc_state::SoundSource;

/// The boom's damage (`SonicBoom` → `damageSources().sonicBoom`, 10.0 F,
/// `SonicBoom`).
pub const SONIC_BOOM_DAMAGE: f32 = 10.0;
/// `Warden.getEyeHeight()` standing: `EntityDimensions.scalable(0.9, 2.9)`
/// (`EntityTypes`) is `height * 0.85` (`EntityDimensions`).
/// The listener's `EntityPositionSource` y offset (`Warden`).
const EYE_HEIGHT: f64 = 2.9 * 0.85;

/// `AngerManagement.MAX_ANGER` (`AngerManagement`) — the anger cap.
pub const ANGER_CAP: i32 = beichen_player::anger_management::MAX_ANGER;

// ---- `AngerManagement`/`AngerLevel` (`Warden`) ----------------

/// `Warden.canTargetEntity` (`Warden`) — the `AngerManagement`
/// filter and `increaseAngerAt`'s gate: living, same
/// level, `NO_CREATIVE_OR_SPECTATOR`, not allied (the warden has no team,
/// so `isAlliedTo` is always false here), neither armor stand nor warden,
/// not invulnerable, not dead-or-dying, and inside the world border. A
/// hidden (vanished) player is no target either, as on every other mob path
/// (`player_can_be_seen_as_enemy`): vanilla has no such concept, and without
/// it a vanished player who hits the warden, or whose arrow it feels, is
/// roared at and sonic-boomed.
pub fn can_target_entity(server: &beichen_state::ServerState, warden: i32, target: Option<i32>) -> bool {
    // `@Contract("null->false")`.
    let Some(t) = target else { return false };
    let level = server.entity_level(warden);
    if let Some(p) = server.players().players.get(&t) {
        return p.level == level
            && !p.dead
            && !p.hidden_by_default
            && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
            && p.gamemode != beichen_player::GAMEMODE_CREATIVE;
    }
    let Some(e) = server.entity_of(t) else { return false };
    let EntData::Mob(m) = &e.data else { return false };
    let name = m.type_name();
    !e.removed
        && e.level == level
        && name != "minecraft:armor_stand"
        && name != "minecraft:warden"
        && !e.is_invulnerable()
        && !m.living.dead
        && !m.living.is_dead_or_dying()
        && server.level(level).border.is_within(BlockPos::new(
            e.pos.x.floor() as i32,
            e.pos.y.floor() as i32,
            e.pos.z.floor() as i32,
        ))
}

/// `Warden.getActiveAnger` (`Warden`) — the brain target's own
/// anger, else the table's `highestAnger`.
pub fn active_anger(server: &beichen_state::ServerState, eid: i32) -> i32 {
    with_anger(server, eid, |a| a.get_active_anger(get_target(server, eid)))
        .unwrap_or(0)
}

/// `Warden.getAngerLevel`.
pub fn anger_level(server: &beichen_state::ServerState, eid: i32) -> AngerLevel {
    AngerLevel::by_anger(active_anger(server, eid))
}

/// `Warden.getTarget` — `getTargetFromBrain`, the brain's
/// `ATTACK_TARGET`.
fn get_target(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.brain.as_ref().and_then(|b| b.get_entity(MemoryModuleType::AttackTarget)),
        _ => None,
    })
}

fn with_anger<T>(server: &beichen_state::ServerState, eid: i32, f: impl FnOnce(&AngerManagement) -> T) -> Option<T> {
    server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Warden { anger, .. } => Some(f(anger)),
            _ => None,
        },
        _ => None,
    })
}

fn with_anger_mut<T>(
    server: &mut beichen_state::ServerState,
    eid: i32,
    f: impl FnOnce(&mut AngerManagement) -> T,
) -> Option<T> {
    server.entity_of_mut(eid).and_then(|e| match &mut e.data {
        EntData::Mob(m) => match &mut m.variant {
            MobVariant::Warden { anger, .. } => Some(f(anger)),
            _ => None,
        },
        _ => None,
    })
}

/// `Warden.increaseAngerAt` (`Warden`): the `isNoAi` +
/// `canTargetEntity` gate, `WardenAi.setDigCooldown`, the anger bump and
/// the angry-at-a-player target drop, then the optional listening sound.
pub fn increase_anger_at(
    server: &mut beichen_state::ServerState,
    eid: i32,
    target: Option<i32>,
    amount: i32,
    play_sound: bool,
) {
    let no_ai = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.no_ai),
            _ => None,
        })
        .unwrap_or(true);
    if no_ai || !can_target_entity(server, eid, target) {
        return;
    }
    // `WardenAi.setDigCooldown(this)` (`WardenAi`).
    set_dig_cooldown(server, eid);
    // `boolean maybeSwitchTarget = !(this.getTarget() instanceof Player)`.
    let maybe_switch_target = !get_target(server, eid)
        .is_some_and(|t| server.players().players.contains_key(&t));
    // `int newAnger = this.angerManagement.increaseAnger(entity, amount)`.
    let Some(target) = target else { return };
    let uuid = entity_uuid(server, target);
    let is_player = server.players().players.contains_key(&target);
    let Some(new_anger) = with_anger_mut(server, eid, |a| {
        a.increase_anger(
            &Suspect {
                eid: target,
                uuid,
                anger: 0,
                is_player,
            },
            amount,
        )
    }) else {
        return;
    };
    // `if (entity instanceof Player && maybeSwitchTarget && AngerLevel
    // .byAnger(newAnger).isAngry()) this.getBrain().eraseMemory(ATTACK_TARGET)`
    // .
    if is_player && maybe_switch_target && AngerLevel::by_anger(new_anger).is_angry() {
        with_brain(server, eid, |b| b.erase(MemoryModuleType::AttackTarget));
    }
    if play_sound {
        // `playListeningSound`: not while ROARING.
        let roaring = warden_pose(server, eid) == pose::ROARING;
        if !roaring {
            let sound = anger_level(server, eid).listening_sound();
            warden_sound(server, eid, sound, 10.0, 1.0);
        }
    }
}

/// `Warden.clearAnger`.
pub fn clear_anger(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    with_anger_mut(server, eid, |a| a.clear_anger(target));
}

/// `Warden.getEntityAngryAt` — the top targetable suspect,
/// only while `ANGRY`.
pub fn get_entity_angry_at(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    if !anger_level(server, eid).is_angry() {
        return None;
    }
    with_anger(server, eid, |a| {
        a.get_active_entity(|s| can_target_entity(server, eid, Some(s.eid)))
    })
    .flatten()
}

/// The brain tick's anger snapshot ([`WardenAngerView`]): `isAngry()` and
/// `getEntityAngryAt()` as they stand before the tick. `None` for non-wardens.
pub fn anger_view(server: &beichen_state::ServerState, eid: i32) -> Option<WardenAngerView> {
    with_anger(server, eid, |_| ())?;
    // The tick-start attack target and its `canTargetEntity` (`WardenAi`).
    let attack_target = get_target(server, eid).map(|t| (t, can_target_entity(server, eid, Some(t))));
    Some(WardenAngerView {
        angry: anger_level(server, eid).is_angry(),
        angry_at: get_entity_angry_at(server, eid),
        attack_target,
    })
}

/// `WardenAi.setDigCooldown` (`WardenAi`) — re-arms the
/// `DIG_COOLDOWN` memory only while it is set.
fn set_dig_cooldown(server: &mut beichen_state::ServerState, eid: i32) {
    with_brain(server, eid, crate::mobs::warden_brain::set_dig_cooldown);
}

/// `Warden.setAttackTarget` (`Warden`): erase `ROAR_TARGET`,
/// set `ATTACK_TARGET`, erase `CANT_REACH_WALK_TARGET_SINCE` and arm the
/// 200-tick `SONIC_BOOM_COOLDOWN` (`SonicBoom.setCooldown`).
pub fn set_attack_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    with_brain(server, eid, |b| crate::mobs::warden_brain::set_attack_target(b, target));
}

fn with_brain<T>(server: &mut beichen_state::ServerState, eid: i32, f: impl FnOnce(&mut Brain) -> T) -> Option<T> {
    server.entity_of_mut(eid).and_then(|e| match &mut e.data {
        EntData::Mob(m) => m.ai.brain.as_mut().map(f),
        _ => None,
    })
}

/// `WardenAi.setDisturbanceLocation` (`WardenAi`): a disturbance
/// inside the world border while not angry and not attacking arms the dig
/// cooldown, `SNIFF_COOLDOWN`, the look target and `DISTURBANCE_LOCATION`
/// for 100 ticks each, and drops the walk target.
pub fn set_disturbance_location(server: &mut beichen_state::ServerState, eid: i32, position: BlockPos) {
    let level = server.entity_level(eid);
    if !server.level(level).border.is_within(position) || get_entity_angry_at(server, eid).is_some() {
        return;
    }
    let attacking = with_brain(server, eid, |b| b.has_memory(MemoryModuleType::AttackTarget));
    if attacking.unwrap_or(true) {
        return;
    }
    set_dig_cooldown(server, eid);
    with_brain(server, eid, |b| {
        b.set_with_expiry(MemoryModuleType::SniffCooldown, MemoryValue::Unit, 100);
        b.set_with_expiry(
            MemoryModuleType::LookTarget,
            MemoryValue::LookTarget(LookTarget::block(position)),
            100,
        );
        b.set_with_expiry(MemoryModuleType::DisturbanceLocation, MemoryValue::BlockPos(position), 100);
        b.erase(MemoryModuleType::WalkTarget);
    });
}

/// `Sniffing.stop`'s `NEAREST_ATTACKABLE` arm (`Sniffing`): while
/// the sniffed entity is still `canTargetEntity`, one within
/// `closerThan(6, 20)` takes `increaseAngerAt(entity)` (35, with sound), and
/// `set_disturbance` (no disturbance set when the sniff stopped) lands it on
/// the entity's block cell.
pub fn sniff_end(server: &mut beichen_state::ServerState, eid: i32, target: i32, set_disturbance: bool) {
    if !can_target_entity(server, eid, Some(target)) {
        return;
    }
    let (Some(me), Some(them)) = (feet_of(server, eid), feet_of(server, target)) else {
        return;
    };
    if closer_than_xz_y(me, them, 6.0, 20.0) {
        increase_anger_at(server, eid, Some(target), 35, true);
    }
    if set_disturbance {
        set_disturbance_location(
            server,
            eid,
            BlockPos::new(them.x.floor() as i32, them.y.floor() as i32, them.z.floor() as i32),
        );
    }
}

/// `Entity.getX/getY/getZ` — the feet position of a player or a store mob.
fn feet_of(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(p.pos);
    }
    server.entity_of(eid).map(|e| e.feet_pos())
}

/// `Entity.closerThan(Entity, xz, y)` (`Entity`): strict
/// `dx² + dz² < xz²` and `dy² < y²`.
pub fn closer_than_xz_y(a: Vec3, b: Vec3, xz: f64, y: f64) -> bool {
    let (dx, dy, dz) = (b.x - a.x, b.y - a.y, b.z - a.z);
    dx * dx + dz * dz < xz * xz && dy * dy < y * y
}

/// The warden's `DATA_POSE` (`MobData::pose`).
pub fn warden_pose(server: &beichen_state::ServerState, eid: i32) -> i32 {
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.pose()),
            _ => None,
        })
        .unwrap_or(pose::STANDING)
}

/// `Warden.isDiggingOrEmerging`.
pub fn is_digging_or_emerging(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(warden_pose(server, eid), p if p == pose::DIGGING || p == pose::EMERGING)
}

fn entity_uuid(server: &beichen_state::ServerState, eid: i32) -> uuid::Uuid {
    if let Some(p) = server.players().players.get(&eid) {
        return p.identity.uuid;
    }
    server.entity_of(eid).map(|e| e.uuid).unwrap_or_default()
}

/// `Warden.syncClientAngerLevel` — the `CLIENT_ANGER_LEVEL`
/// metadata.
fn sync_client_anger_level(server: &mut beichen_state::ServerState, eid: i32) {
    let level = active_anger(server, eid);
    // `Warden.syncClientAngerLevel` → `entityData.set(CLIENT_ANGER_LEVEL, level)` (index 16, INT): sent only
    // when the level changes.
    let changed = match server.entity_of_mut(eid).map(|e| &mut e.data) {
        Some(EntData::Mob(mob)) => match &mut mob.variant {
            MobVariant::Warden { client_anger_level, .. } if *client_anger_level != level => {
                *client_anger_level = level;
                true
            }
            _ => false,
        },
        _ => false,
    };
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Int(level),
            ));
        }
    }
}

/// `Warden.customServerAiStep`'s 20-tick half +
/// `WardenAi.updateActivity`.
pub fn custom_server_ai_step(server: &mut beichen_state::ServerState, eid: i32) {
    let tick_count = server
        .entity_of(eid)
        .map(|e| e.tick_count)
        .unwrap_or(0);
    // `if ((this.tickCount + this.getId()) % 120 == 0) applyDarknessAround(level,
    // this.position(), this, 20)` (`Warden`): the heartbeat pulse.
    if tick_count.wrapping_add(eid) % 120 == 0 {
        if let Some(feet) = feet_of(server, eid) {
            let level = server.entity_level(eid);
            apply_darkness_around(server, level, feet, Some(eid), 20);
        }
    }
    if tick_count % 20 == 0 {
        tick_anger_management(server, eid);
        sync_client_anger_level(server, eid);
    }
    with_brain(server, eid, crate::mobs::warden_brain::update_activity);
}

/// `this.angerManagement.tick(level, this::canTargetEntity)` —
/// the conversion + decay pass (`AngerManagement`).
fn tick_anger_management(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(mut table) = with_anger_mut(server, eid, std::mem::take) else {
        return;
    };
    let now = server.core().tick_count;
    let uuids: Vec<(i32, uuid::Uuid, bool)> = table.suspects.iter().map(|s| (s.eid, s.uuid, s.is_player)).collect();
    let mut seen: Vec<(i32, Seen)> = Vec::new();
    table.tick(
        |uuid| find_by_uuid(server, eid, uuid),
        |suspect| {
            // An online player: `ServerPlayer.teleport` removes the old player with `CHANGED_DIMENSION` and then
            // `unsetRemoved()` (`ServerPlayer`), so the removal reason is null again when the
            // table sweeps, `canTargetEntity` fails the level test, and the suspect is dropped, not parked.
            if let Some(p) = server.players().players.get(&suspect) {
                seen.push((suspect, Seen { level: p.level, cx: 0, cz: 0, tick: now, player: true }));
                return if can_target_entity(server, eid, Some(suspect)) { SuspectTick::Valid } else { SuspectTick::Invalid };
            }
            if let Some(e) = server.entity_of(suspect).filter(|e| !e.removed) {
                let pos = e.pos;
                seen.push((
                    suspect,
                    Seen { level: e.level, cx: (pos.x.floor() as i32) >> 4, cz: (pos.z.floor() as i32) >> 4, tick: now, player: false },
                ));
                return if can_target_entity(server, eid, Some(suspect)) { SuspectTick::Valid } else { SuspectTick::Invalid };
            }
            // A player that is neither online nor in a store logged out: `PlayerList.remove` removes it with
            // `UNLOADED_WITH_PLAYER` and no `unsetRemoved` (`PlayerList`), which parks its anger.
            let (uuid, flagged) = uuids.iter().find(|(id, ..)| *id == suspect).map(|&(_, u, p)| (u, p)).unzip();
            let was_player = flagged.unwrap_or(false) || server.mob_ai().warden_seen.at.get(&suspect).is_some_and(|s| s.player);
            if was_player {
                return SuspectTick::Unloaded;
            }
            // Gone from the store: parked only when it left without dying.
            if uuid.is_some_and(|u| left_without_dying(server, suspect, &u)) {
                SuspectTick::Unloaded
            } else {
                SuspectTick::Invalid
            }
        },
    );
    with_anger_mut(server, eid, |a| *a = table);
    let book = &mut server.mob_ai_mut().warden_seen.at;
    book.retain(|_, v| now.saturating_sub(v.tick) <= SEEN_KEEP_TICKS);
    book.extend(seen);
}

/// `ServerLevel.getEntity(UUID)` (`AngerManagement`) — a loaded
/// entity or player with this uuid in the warden's level.
fn find_by_uuid(server: &beichen_state::ServerState, warden: i32, uuid: &uuid::Uuid) -> Option<i32> {
    let level = server.entity_level(warden);
    if let Some((eid, _)) = server
        .players().players
        .iter()
        .find(|(_, p)| p.identity.uuid == *uuid && p.level == level)
    {
        return Some(*eid);
    }
    server
        .level(level)
        .entities
        .iter()
        .find(|e| e.uuid == *uuid && !e.removed)
        .map(|e| e.eid)
}

/// Where a warden's anger suspect was last seen, so a suspect that has left the store can be told apart
/// (`AngerManagement.tick`'s removal-reason `switch`, `AngerManagement`). The entity store keeps no
/// removal reason unless a plugin listens, so the sweep records each non-player suspect's level, chunk and the
/// tick it was seen on. Entries not refreshed for [`SEEN_KEEP_TICKS`] belong to suspects no warden tracks any
/// more and are dropped by the next sweep.
#[derive(Default)]
pub struct SuspectSeen {
    at: FxHashMap<i32, Seen>,
}

/// One sighting of an anger suspect: its level and chunk (mobs only), the tick, and whether it was a player.
#[derive(Clone, Copy)]
struct Seen {
    level: LevelId,
    cx: i32,
    cz: i32,
    tick: u64,
    player: bool,
}

/// A table sweep runs every 20 ticks (`Warden`), so a tracked suspect is re-recorded far more often
/// than this.
const SEEN_KEEP_TICKS: u64 = 100;

/// A suspect no longer in its level's store, one of the three `AngerManagement.tick` park reasons
/// (`CHANGED_DIMENSION`, `UNLOADED_TO_CHUNK`, `UNLOADED_WITH_PLAYER`) as opposed to `KILLED` / `DISCARDED`: the same
/// uuid is alive in another level (a mob that crossed a portal is re-created with a new eid, `move_entity_across`),
/// or the chunk it was last seen in is no longer loaded (`unload_entity_chunk` saves the entity and drops it).
fn left_without_dying(server: &beichen_state::ServerState, suspect: i32, uuid: &uuid::Uuid) -> bool {
    if server.worlds().levels.iter().any(|l| l.entities.iter().any(|e| e.uuid == *uuid && !e.removed)) {
        return true;
    }
    server.mob_ai().warden_seen.at.get(&suspect).is_some_and(|s| {
        !s.player && server.level(s.level).world.chunk(mc_data::math::ChunkPos::new(s.cx, s.cz)).is_none()
    })
}

/// `Warden.hurtServer`'s reaction (`Warden`): `+100` anger at
/// the attacker (`ON_HURT_ANGER_BOOST + ANGRY.getMinimumAnger()`)
/// and an attack target when none is set.
pub fn on_hurt(server: &mut beichen_state::ServerState, eid: i32, attacker: Option<i32>, is_direct: bool) {
    // `if (!this.isNoAi() && !this.isDiggingOrEmerging())`.
    let no_ai = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.no_ai),
            _ => None,
        })
        .unwrap_or(true);
    if no_ai || is_digging_or_emerging(server, eid) {
        return;
    }
    // `this.increaseAngerAt(attacker, AngerLevel.ANGRY.getMinimumAnger() + 20, false)`.
    increase_anger_at(server, eid, attacker, 100, false);
    // `if (this.brain.getMemory(ATTACK_TARGET).isEmpty() && attacker instanceof
    // LivingEntity && (source.isDirect() || this.closerThan(livingAttacker, 5.0)))
    // this.setAttackTarget(livingAttacker)`.
    let Some(attacker) = attacker else { return };
    let has_target = get_target(server, eid).is_some();
    if has_target {
        return;
    }
    let close = server
        .entity_of(eid)
        .and_then(|e| {
            let target = if let Some(p) = server.players().players.get(&attacker) {
                Some(Vec3::new(p.pos.x, p.pos.y, p.pos.z))
            } else {
                server.entity_of(attacker).map(|m| m.pos)
            };
            target.map(|t| {
                let dx = t.x - e.pos.x;
                let dy = t.y - e.pos.y;
                let dz = t.z - e.pos.z;
                dx * dx + dy * dy + dz * dz < 25.0
            })
        })
        .unwrap_or(false);
    if is_direct || close {
        set_attack_target(server, eid, attacker);
    }
}

/// The warden's vibration listener tick — `Warden.tick` → `VibrationSystem.Ticker
/// .tick(serverLevel, vibrationData, vibrationUser)` (`Warden`), before
/// `super.tick()`. The listener follows the warden first
/// (`Warden.updateDynamicGameEventListener`); then the game events queued for it are
/// delivered (`VibrationSystem.Listener.handleGameEvent`, `VibrationSystem`),
/// the vibration ticks, and the `onReceiveVibration` calls it raised are applied.
/// `Warden.registerGoals` is empty in vanilla (the brain is the only AI —
/// `Warden.BRAIN_PROVIDER`, `Warden`).
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(level) = warden_level(server, eid) else {
        return;
    };
    sync_vibration_listener(server, eid);
    let mut data = take_vibration(server, eid);
    for c in server.level_mut(level).world.take_warden_vibrations(eid) {
        let user = receive_user(server, eid, c.source_pos, c.ctx.source);
        vibration::handle_game_event(
            &mut server.level_mut(level).world,
            &mut data,
            &user,
            c.event,
            &c.ctx,
            c.source,
            c.source_pos,
            c.game_time,
        );
    }
    let user = tick_user(server, eid);
    vibration::tick(&mut server.level_ctx(level), &mut data, &user);
    put_vibration(server, eid, data);
    // `Warden.tick` (`Warden`): after the vibration tick, a
    // warden that is `isPersistenceRequired()` or
    // `requiresCustomPersistence()` re-arms the dig cooldown every tick. The
    // custom half is `Mob.requiresCustomPersistence` (`Mob`) —
    // riding or leashed.
    let (persistence_required, riding_or_leashed) = {
        let e = server.entity_of(eid);
        if !matches!(e.map(|e| &e.data), Some(EntData::Mob(_))) {
            return;
        }
        let mob = match e.map(|e| &e.data) {
            Some(EntData::Mob(m)) => m,
            _ => return,
        };
        (
            mob.persistence_required,
            e.is_some_and(|e| {
                e.vehicle.is_some() || beichen_gameplay_world::leash::leash_of(e).is_some()
            }),
        )
    };
    if persistence_required || riding_or_leashed {
        set_dig_cooldown(server, eid);
    }
    for r in server.level_mut(level).world.take_warden_receives(eid) {
        on_receive_vibration(server, eid, r);
    }
}

/// The warden's level, `None` for anything that is not a live warden.
fn warden_level(server: &beichen_state::ServerState, eid: i32) -> Option<LevelId> {
    let e = server.entity_of(eid)?;
    match &e.data {
        EntData::Mob(mob) if matches!(mob.variant, MobVariant::Warden { .. }) => {
            Some(server.entity_level(eid))
        }
        _ => None,
    }
}

/// The warden's eye position: `EntityPositionSource(warden, getEyeHeight())`.
fn eye_pos(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    feet_of(server, eid).map(|f| Vec3::new(f.x, f.y + EYE_HEIGHT, f.z))
}

/// `Mth.floor` of a position — the block the entity stands in.
fn block_at(p: Vec3) -> BlockPos {
    BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32)
}

/// `Warden.updateDynamicGameEventListener`: the listener follows the warden's block
/// position (its registry section) and its eye position (`pre_tick`, and after the
/// warden's travel).
pub fn sync_vibration_listener(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(level) = warden_level(server, eid) else {
        return;
    };
    let Some(feet) = feet_of(server, eid) else {
        return;
    };
    let eye = Vec3::new(feet.x, feet.y + EYE_HEIGHT, feet.z);
    server
        .level_mut(level)
        .world
        .sync_entity_game_event_listener(eid, warden_vibration::listener(eid, block_at(feet), eye));
}

/// Moves the warden's `VibrationSystem.Data` out for the tick (the host's live state
/// and the world are borrowed while it runs).
fn take_vibration(server: &mut beichen_state::ServerState, eid: i32) -> VibrationData {
    let Some(e) = server.entity_of_mut(eid) else {
        return VibrationData::default();
    };
    match &mut e.data {
        EntData::Mob(mob) => match &mut mob.variant {
            MobVariant::Warden { vibration, .. } => std::mem::take(vibration),
            _ => VibrationData::default(),
        },
        _ => VibrationData::default(),
    }
}

fn put_vibration(server: &mut beichen_state::ServerState, eid: i32, data: VibrationData) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Warden { vibration, .. } = &mut mob.variant {
                *vibration = data;
            }
        }
    }
}

fn brain_has(server: &beichen_state::ServerState, eid: i32, ty: MemoryModuleType) -> bool {
    server.entity_of(eid).is_some_and(|e| match &e.data {
        EntData::Mob(mob) => mob.ai.brain.as_ref().is_some_and(|b| b.has_memory(ty)),
        _ => false,
    })
}

fn is_dead_or_dying(server: &beichen_state::ServerState, eid: i32) -> bool {
    server.entity_of(eid).is_none_or(|e| match &e.data {
        EntData::Mob(mob) => mob.living.is_dead_or_dying(),
        _ => true,
    })
}

/// `source instanceof LivingEntity`: a player or a mob.
fn is_living(server: &beichen_state::ServerState, eid: i32) -> bool {
    server.players().players.contains_key(&eid)
        || server
            .entity_of(eid)
            .is_some_and(|e| matches!(e.data, EntData::Mob(_)))
}

/// `Warden.VibrationUser.canReceiveVibration` (`Warden`) for one
/// candidate: the warden's live state, the source block's world-border check, and
/// the source entity's `canTargetEntity` gate when it is living.
fn receive_user(server: &beichen_state::ServerState, eid: i32, source_pos: Vec3, source: Option<i32>) -> WardenUser {
    let level = server.entity_level(eid);
    let no_ai = server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.no_ai));
    let can_receive = !no_ai
        && !is_dead_or_dying(server, eid)
        && !brain_has(server, eid, MemoryModuleType::VibrationCooldown)
        && !is_digging_or_emerging(server, eid)
        && server.level(level).border.is_within(block_at(source_pos))
        && source.map_or(true, |s| !is_living(server, s) || can_target_entity(server, eid, Some(s)));
    WardenUser {
        eid,
        position: eye_pos(server, eid).unwrap_or(source_pos),
        can_receive,
    }
}

/// The tick-time user: `canReceiveVibration` is only read at delivery.
fn tick_user(server: &beichen_state::ServerState, eid: i32) -> WardenUser {
    WardenUser {
        eid,
        position: eye_pos(server, eid).unwrap_or(Vec3::new(0.0, 0.0, 0.0)),
        can_receive: false,
    }
}

/// `Warden.VibrationUser.onReceiveVibration` (`Warden`): the warden's
/// half of a received vibration — the 40-tick cooldown, the tendril event and
/// sound, the anger from the source or from the projectile owner, then the
/// disturbance location.
fn on_receive_vibration(server: &mut beichen_state::ServerState, eid: i32, r: WardenReceive) {
    if is_dead_or_dying(server, eid) {
        return;
    }
    // `brain.setMemoryWithExpiry(VIBRATION_COOLDOWN, Unit.INSTANCE, 40L)`.
    with_brain(server, eid, |b| {
        b.set_with_expiry(MemoryModuleType::VibrationCooldown, MemoryValue::Unit, 40)
    });
    // `level.broadcastEntityEvent(Warden.this, (byte)61)`.
    broadcast_entity_event(server, eid, 61);
    // `playSound(WARDEN_TENDRIL_CLICKS, 5.0F, getVoicePitch())`.
    let pitch = crate::mobs::voice_pitch(server, eid);
    warden_sound(server, eid, "minecraft:entity.warden.tendril_clicks", 5.0, pitch);
    let mut suspicious = r.pos;
    if let Some(owner) = r.projectile_owner {
        // `Warden.this.closerThan(projectileOwner, 30.0)`.
        let near = feet_of(server, eid)
            .zip(feet_of(server, owner))
            .is_some_and(|(a, b)| closer_than(a, b, 30.0));
        if near {
            if brain_has(server, eid, MemoryModuleType::RecentProjectile) {
                // `suspiciousPos = projectileOwner.blockPosition()`.
                if can_target_entity(server, eid, Some(owner)) {
                    if let Some(f) = feet_of(server, owner) {
                        suspicious = block_at(f);
                    }
                }
                // `increaseAngerAt(projectileOwner)` → `(entity, 35, true)`.
                increase_anger_at(server, eid, Some(owner), 35, true);
            } else {
                // `increaseAngerAt(projectileOwner, 10, true)`.
                increase_anger_at(server, eid, Some(owner), 10, true);
            }
        }
        // `setMemoryWithExpiry(RECENT_PROJECTILE, Unit, 100L)`.
        with_brain(server, eid, |b| {
            b.set_with_expiry(MemoryModuleType::RecentProjectile, MemoryValue::Unit, 100)
        });
    } else {
        // `increaseAngerAt(sourceEntity)` → `(entity, 35, true)`.
        increase_anger_at(server, eid, r.source_entity, 35, true);
    }
    if !anger_level(server, eid).is_angry() {
        // `angerManagement.getActiveEntity()`, filtered like `getEntityAngryAt`.
        let active = with_anger(server, eid, |a| {
            a.get_active_entity(|s| can_target_entity(server, eid, Some(s.eid)))
        })
        .flatten();
        if r.projectile_owner.is_some() || active.is_none() || active == r.source_entity {
            set_disturbance_location(server, eid, suspicious);
        }
    }
}

/// Host half of `DynamicGameEventListener` removal: a warden that left the level
/// (removed, unloaded or moved) drops its listener and its queued game events.
/// O(wardens), and free when there are none.
pub fn sweep_vibration_listeners(server: &mut beichen_state::ServerState, level: LevelId) {
    let world = &server.level(level).world;
    if world.entity_game_event_listeners.is_empty()
        && world.warden_vibrations.is_empty()
        && world.allay_vibrations.is_empty()
    {
        return;
    }
    let registered: Vec<i32> = world.entity_game_event_listeners.keys().copied().collect();
    let queued: Vec<i32> = world
        .warden_vibrations
        .iter()
        .map(|p| p.eid)
        .chain(world.allay_vibrations.iter().map(|p| p.eid))
        .collect();
    let stale: Vec<i32> = registered
        .into_iter()
        .filter(|&eid| vibration_listener_level(server, eid) != Some(level))
        .collect();
    let gone: Vec<i32> = queued
        .into_iter()
        .filter(|&eid| vibration_listener_level(server, eid) != Some(level))
        .collect();
    let world = &mut server.level_mut(level).world;
    for eid in stale {
        world.remove_entity_game_event_listener(eid);
    }
    if !gone.is_empty() {
        world.warden_vibrations.retain(|p| !gone.contains(&p.eid));
        world.allay_vibrations.retain(|p| !gone.contains(&p.eid));
    }
}

/// The level of a vibration-listener owner the sweep keeps: a warden or an allay.
fn vibration_listener_level(server: &beichen_state::ServerState, eid: i32) -> Option<LevelId> {
    warden_level(server, eid).or_else(|| crate::mobs::allay::vibration_listener_level(server, eid))
}

/// `Warden.doHurtTarget` before `super.doHurtTarget` (`Warden`):
/// entity event 4, the attack-impact sound at the voice pitch, and
/// `SonicBoom.setCooldown(this, 40)`.
pub fn do_hurt_target_pre(server: &mut beichen_state::ServerState, eid: i32) {
    broadcast_entity_event(server, eid, 4);
    let pitch = crate::mobs::voice_pitch(server, eid);
    warden_sound(server, eid, "minecraft:entity.warden.attack_impact", 10.0, pitch);
    with_brain(server, eid, |b| {
        crate::mobs::warden_brain::set_sonic_boom_cooldown(b, crate::mobs::warden_brain::SONIC_BOOM_COOLDOWN)
    });
}

/// `SonicBoom.tick`'s hit (`SonicBoom`): `hurtServer(level,
/// sonicBoom(body), 10.0)` on the attack target and, when that landed, a `push`
/// of the chest-to-eye direction scaled to the horizontal `2.5` and vertical
/// `0.5` knockback times `1 - knockbackResistance`. The chest is the
/// `WARDEN_CHEST` attachment `(0, 1.6, 0)` (`EntityTypes`,
/// `SonicBoom`). The boom type is in `#minecraft:bypasses_armor`,
/// so armour never reduces it.
pub fn sonic_boom_hit(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some(body) = server.entity_of(eid).map(|e| e.feet_pos()) else { return };
    let source = Vec3::new(body.x, body.y + 1.6, body.z);
    // `getEyePosition()` and `getAttributeValue(KNOCKBACK_RESISTANCE)`.
    let (eye, knockback_resistance, is_player) = if let Some(p) = server.players_mut().players.get_mut(&target) {
        let kr = p.attributes.value("knockback_resistance");
        (Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z), kr, true)
    } else {
        let Some(e) = server.entity_of(target) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let (_, h) = mob.dims();
        let kr = mob.living.attributes.value_now("knockback_resistance");
        (Vec3::new(e.pos.x, e.pos.y + h as f64 * 0.85, e.pos.z), kr, false)
    };
    let delta = Vec3::new(eye.x - source.x, eye.y - source.y, eye.z - source.z);
    let len = (delta.x * delta.x + delta.y * delta.y + delta.z * delta.z).sqrt();
    // `Vec3.normalize()` (`Vec3`): a delta under 1e-5 is zero.
    let dir = if len < 9.999999747378752E-6 {
        Vec3::default()
    } else {
        Vec3::new(delta.x / len, delta.y / len, delta.z / len)
    };
    let ty = damage::damage_type("minecraft:sonic_boom")
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    let src = damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: Some((body.x, body.y, body.z)),
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: true,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    }
    ;
    let landed = if is_player {
        beichen_combat::health::hurt_player_full(server, target, src, SONIC_BOOM_DAMAGE, None, Some(eid))
            .is_some_and(|r| r.success)
    } else {
        crate::mobs::hurt_mob(server, target, &src, SONIC_BOOM_DAMAGE, Some(eid))
    };
    if !landed {
        return;
    }
    let scale = 1.0 - knockback_resistance;
    let push = Vec3::new(dir.x * 2.5 * scale, dir.y * 0.5 * scale, dir.z * 2.5 * scale);
    if let Some(p) = server.players_mut().players.get_mut(&target) {
        p.delta.x += push.x;
        p.delta.y += push.y;
        p.delta.z += push.z;
        // `Entity.push` → `needsSync` (`SonicBoom`, `Entity`): the tracker pass sends the motion to the
        // viewers, not the victim. The victim's own copy is the hurt path's `syncVelocity` tail.
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&target) {
            tr.needs_sync = true;
        }
    } else if let Some(e) = server.entity_of_mut(target) {
        e.vel.x += push.x;
        e.vel.y += push.y;
        e.vel.z += push.z;
    }
}

// ---- sculk-shrieker warning + response -------------------------------------
// `WardenSpawnTracker.tryWarn` (`WardenSpawnTracker`),
// `SculkShriekerBlockEntity.tryRespond` (`SculkShriekerBlockEntity`)
// with `SpawnUtil.trySpawnMob` (`SpawnUtil`) and
// `Warden.applyDarknessAround` (`Warden` over
// `MobEffectUtil.addEffectToPlayersAround`, `MobEffectUtil`) all
// reach the host's player and entity stores, so they live here; the world
// sim calls in through `LevelAccess::warden_try_warn` and
// `World::take_shrieker_responses` (the `beacons_removed` queue convention).

/// `SculkShriekerBlockEntity.SOUND_BY_LEVEL` — the reply sound of
/// warning level 1..=4.
fn sound_by_level(warning_level: i32) -> Option<&'static str> {
    Some(match warning_level {
        1 => "minecraft:entity.warden.nearby_close",
        2 => "minecraft:entity.warden.nearby_closer",
        3 => "minecraft:entity.warden.nearby_closest",
        4 => "minecraft:entity.warden.listening_angry",
        _ => return None,
    })
}

/// `WardenSpawnTracker.tryWarn` (`WardenSpawnTracker`), assembled
/// from the host pieces the world sim cannot see:
/// * `hasNearbyWarden` — the `AABB.ofSize(center, 48, 48, 48)` box;
/// * `getNearbyPlayers` + `players.add(triggerPlayer)`;
/// * the sharing rule ([`try_warn_shared`]).
pub fn try_warn(
    players: &mut FxHashMap<i32, Player>,
    entities: &beichen_player::entity::store::EntityStore,
    level: LevelId,
    probes: Option<&[PlayerProbe]>,
    pos: BlockPos,
    trigger: i32,
) -> Option<i32> {
    if has_nearby_warden(entities, pos) {
        return None;
    }
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let mut participants: Vec<i32> = match probes {
        Some(probes) => probes
            .iter()
            .filter(|p| {
                !p.spectator
                    && p.alive
                    && closer_than(p.pos, center, beichen_player::warden_spawn_tracker::PLAYER_SEARCH_RADIUS)
            })
            .map(|p| p.eid)
            .collect(),
        None => players
            .values()
            .filter(|p| {
                p.level == level
                    && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                    && !p.dead
                    && closer_than(p.pos, center, beichen_player::warden_spawn_tracker::PLAYER_SEARCH_RADIUS)
            })
            .map(|p| p.eid)
            .collect(),
    };
    if !participants.contains(&trigger) {
        participants.push(trigger);
    }
    // `tryWarn`'s sharing rule over the participants' trackers;
    // the shared state goes back onto every participant.
    let trackers: Vec<WardenSpawnTracker> = participants
        .iter()
        .filter_map(|eid| players.get(eid).map(|p| p.warden_spawn_tracker))
        .collect();
    let shared = try_warn_shared(&trackers)?;
    for eid in &participants {
        if let Some(p) = players.get_mut(eid) {
            p.warden_spawn_tracker.copy_data(&shared);
        }
    }
    Some(shared.get_warning_level())
}

/// `hasNearbyWarden`: the 48-cube around the shrieker against the
/// wardens of the level's entity store (`getEntitiesOfClass`'s box test).
fn has_nearby_warden(entities: &beichen_player::entity::store::EntityStore, pos: BlockPos) -> bool {
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let half = beichen_player::warden_spawn_tracker::WARNING_CHECK_DIAMETER / 2.0;
    let area = Aabb::new(
        center.x - half,
        center.y - half,
        center.z - half,
        center.x + half,
        center.y + half,
        center.z + half,
    );
    entities.iter().any(|e| {
        if e.removed || e.kind.type_name() != "minecraft:warden" {
            return false;
        }
        let (w, h) = e.kind.dims();
        let (w, h) = (w as f64 / 2.0, h as f64 / 2.0);
        let box_ = Aabb::new(
            e.pos.x - w,
            e.pos.y - h,
            e.pos.z - w,
            e.pos.x + w,
            e.pos.y + h,
            e.pos.z + w,
        );
        box_.intersects(&area)
    })
}

/// `Vec3.closerThan(Vec3, double)` (`Vec3`): strict squared distance.
fn closer_than(a: Vec3, b: Vec3, radius: f64) -> bool {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz < radius * radius
}

/// `SculkShriekerBlockEntity.tryRespond` — the queued response
/// body ([`ShriekerResponse`]): `trySummonWarden` or the reply
/// sound, then `Warden.applyDarknessAround(…, 40)`.
pub fn shrieker_response(server: &mut beichen_state::ServerState, level: LevelId, r: ShriekerResponse) {
    // `canRespond` + `warningLevel > 0`.
    let spawn_wardens = beichen_world::gamerules::get_bool(&server.core().gamerules, "spawn_wardens");
    if !beichen_world::sculk_shrieker::can_respond(
        r.can_summon,
        &server.core().config.difficulty,
        spawn_wardens,
    ) || r.warning_level <= 0
    {
        return;
    }
    // `if (!this.trySummonWarden(level)) { this.playWardenReplySound(level); }`
    //  — `trySummonWarden`'s level-4 gate.
    if !(r.warning_level >= MAX_WARNING_LEVEL && try_spawn_warden(server, level, r.pos)) {
        play_warden_reply_sound(server, level, r.pos, r.warning_level);
    }
    // `Warden.applyDarknessAround(level, Vec3.atCenterOf(pos), null, 40)`.
    let center = Vec3::new(r.pos.x as f64 + 0.5, r.pos.y as f64 + 0.5, r.pos.z as f64 + 0.5);
    apply_darkness_around(server, level, center, None, 40);
}

/// `playWardenReplySound` — `SOUND_BY_LEVEL` at a
/// random `WARNING_SOUND_RADIUS` (10) cell offset,
/// `SoundSource.HOSTILE`, volume 5.0.
fn play_warden_reply_sound(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, warning_level: i32) {
    let Some(sound) = sound_by_level(warning_level) else {
        return;
    };
    let mut random = server.level(level).world_ticks.random;
    let at = Vec3::new(
        (pos.x + random_between_inclusive(&mut random, -10, 10)) as f64,
        (pos.y + random_between_inclusive(&mut random, -10, 10)) as f64,
        (pos.z + random_between_inclusive(&mut random, -10, 10)) as f64,
    );
    server.level_mut(level).world_ticks.random = random;
    broadcast_sound(server, level, sound, at, SoundSource::Hostile, 5.0, 1.0);
}

/// `Mth.randomBetweenInclusive(random, min, max)` (`Mth`):
/// `random.nextInt(max - min + 1) + min`.
fn random_between_inclusive(
    random: &mut mc_random::LegacyRandomSource,
    min: i32,
    max: i32,
) -> i32 {
    random.next_int_bound(max - min + 1) + min
}

/// `Warden.applyDarknessAround` (`Warden`): DARKNESS 260/0,
/// ambient=false visible=false, over
/// `MobEffectUtil.addEffectToPlayersAround` (`MobEffectUtil`) —
/// `gameMode.isSurvival()` (`GameType`), `source == null ||
/// !source.isAlliedTo(input)`, strict `closerThan`, and the running-effect
/// filter (`endsWithin(displayEffectLimit - 1)`, `MobEffectInstance`).
pub fn apply_darkness_around(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    position: Vec3,
    source: Option<i32>,
    radius: i32,
) {
    let Some(effect) = MobEffect::from_name("darkness") else {
        return;
    };
    // `new MobEffectInstance(MobEffects.DARKNESS, 260, 0, false, false)`
    //  — the 5-arg constructor sets `showIcon = visible`.
    let instance = MobEffectInstance::with_details(effect, 260, 0, false, false, false);
    let radius = radius as f64;
    let mut hits = Vec::new();
    for p in server.players().players.values() {
        if p.level != level {
            continue;
        }
        // `input.gameMode.isSurvival()` (`GameType`).
        if p.gamemode != beichen_player::GAMEMODE_SURVIVAL
            && p.gamemode != beichen_player::GAMEMODE_ADVENTURE
        {
            continue;
        }
        // `!source.isAlliedTo(input)` — a mob source is never allied with a
        // player here (no shared scoreboard team).
        let _ = source;
        if !closer_than(p.pos, position, radius) {
            continue;
        }
        // `!input.hasEffect(effect) || input.getEffect(effect).getAmplifier()
        // < effectInstance.getAmplifier() ||
        // input.getEffect(effect).endsWithin(displayEffectLimit - 1)`.
        let eligible = match p.effects.get(&effect.id) {
            None => true,
            Some(cur) => {
                cur.amplifier < instance.amplifier || cur.ends_within(200 - 1)
            }
        };
        if eligible {
            hits.push(p.eid);
        }
    }
    for eid in hits {
        // `player.addEffect(new MobEffectInstance(effectInstance), source)`.
        beichen_combat::health::apply_effect(server, eid, instance.clone());
    }
}

/// `SpawnUtil.trySpawnMob(EntityTypes.WARDEN, EntitySpawnReason.TRIGGERED,
/// level, pos, 20, 5, 6, ON_TOP_OF_COLLIDER, false)`
/// (`SculkShriekerBlockEntity`, `SpawnUtil`): 20
/// attempts at `start + (dx, 6, dz)`, `dx/dz ∈ [-5,5]`, each scanned down
/// over `±6` cells with `ON_TOP_OF_COLLIDER`, world-border
/// checked, then the warden's spawn rules — `checkSpawnRules`
/// (`Mob`, always true for the warden) and `Warden.checkSpawnObstruction`
/// (`Warden`) — before the entity joins the level.
fn try_spawn_warden(server: &mut beichen_state::ServerState, level: LevelId, start: BlockPos) -> bool {
    // `level.getRandom()` (`SpawnUtil`) — the level's RNG travels
    // with the loop so the draws keep the vanilla order (dx, dz per attempt,
    // then the create-time yaw).
    let mut random = server.level(level).world_ticks.random;
    let mut spawned = false;
    for _ in 0..20 {
        let dx = random_between_inclusive(&mut random, -5, 5);
        let dz = random_between_inclusive(&mut random, -5, 5);
        let search = BlockPos::new(start.x + dx, start.y + 6, start.z + dz);
        // `level.getWorldBorder().isWithinBounds(searchPos)`.
        if !server.level(level).border.is_within(search) {
            continue;
        }
        let Some(cell) = move_to_possible_spawn_position(server, level, search) else {
            continue;
        };
        // `entityType.create(..., spawnReason, false, false)`:
        // `EntityType.create`'s snapTo yaw (`EntityType`) and the
        // TRIGGERED half of `Warden.finalizeSpawn` (`Warden`).
        let yaw = random.next_float() * 360.0;
        let feet = Vec3::new(cell.x as f64 + 0.5, cell.y as f64, cell.z as f64 + 0.5);
        let Some(eid) = crate::mobs::spawn_mob_inner(
            server,
            level,
            &mc_nbt::Compound::new(),
            "minecraft:warden",
            feet,
            yaw,
            true,
            "triggered",
            false,
        ) else {
            continue;
        };
        // `mob.checkSpawnRules(level, spawnReason)` — `Mob
        // .checkSpawnRules` is `true` for the warden.
        // `Warden.checkSpawnObstruction` (`Warden`):
        // `level.noCollision(this, getDimensions().makeBoundingBox(pos))`.
        if !spawn_obstruction_clear(server, level, feet) {
            // `mob.discard()` — never added to the tracker's
            // viewers (the pairing pass has not run yet).
            crate::entities::remove_entity(server, eid);
            continue;
        }
        // `mob.playAmbientSound()` — `Warden.getAmbientSound` is
        // null while EMERGING (`Warden`), so it plays nothing.
        spawned = true;
        break;
    }
    server.level_mut(level).world_ticks.random = random;
    spawned
}

/// `SpawnUtil.moveToPossibleSpawnPosition` with
/// `ON_TOP_OF_COLLIDER`: from `search` scan `6..=-6` cells down;
/// the first support whose block has a full UP face (`Block.isFaceFull`'s
/// sturdy-face equivalent) with a collision-free cell above wins, and the
/// spawn cell is that cell above.
fn move_to_possible_spawn_position(
    server: &beichen_state::ServerState,
    level: LevelId,
    search: BlockPos,
) -> Option<BlockPos> {
    let world = &server.level(level).world;
    let mut search = search;
    let mut above_state = world.block_state(search);
    for _ in -6..=6 {
        search = BlockPos::new(search.x, search.y - 1, search.z);
        let current = world.block_state(search);
        if above_state.collision_shape().is_empty()
            && current.is_face_sturdy(beichen_world::blocks::dir::UP)
        {
            return Some(BlockPos::new(search.x, search.y + 1, search.z));
        }
        above_state = current;
    }
    None
}

/// `Warden.checkSpawnObstruction` (`Warden`) on the type's
/// 0.9×2.9 box (`EntityTypes.WARDEN`'s `sized(0.9F, 2.9F)`).
fn spawn_obstruction_clear(server: &beichen_state::ServerState, level: LevelId, feet: Vec3) -> bool {
    let (w, h) = (0.9 / 2.0, 2.9);
    let box_ = Aabb::new(
        feet.x - w,
        feet.y,
        feet.z - w,
        feet.x + w,
        feet.y + h,
        feet.z + w,
    );
    let world = &server.level(level).world;
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    !mc_physics::box_collides(box_, &getter, &[], None)
}

/// `Warden.setPose` — the pose rides the variant state
/// ([`MobData::pose`]) so every later pairing ships it; the `push_meta` diff
/// updates the already-paired viewers.
pub fn set_warden_pose(server: &mut beichen_state::ServerState, eid: i32, new_pose: i32) {
    use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Warden { pose, .. } = &mut mob.variant {
                *pose = new_pose;
            }
        }
        e.push_meta(EntityDataItem::new(6, EntityDataValue::Pose(new_pose)));
    }
}

/// `Warden.finalizeSpawn` (`Warden`), run by `spawn_mob_inner`
/// once the entity is in the level: every spawn arms `DIG_COOLDOWN`
/// the `TRIGGERED` arm emerges — `setPose(EMERGING)`,
/// `IS_EMERGING` for `EMERGE_DURATION` (`WardenAi`) and the
/// `WARDEN_AGITATED` cue.
pub fn finalize_spawn(server: &mut beichen_state::ServerState, eid: i32, triggered: bool) {
    with_brain(server, eid, |b| {
        b.set_with_expiry(
            MemoryModuleType::DigCooldown,
            MemoryValue::Unit,
            crate::mobs::warden_brain::DIGGING_COOLDOWN,
        );
    });
    if !triggered {
        return;
    }
    set_warden_pose(server, eid, pose::EMERGING);
    with_brain(server, eid, |b| {
        b.set_with_expiry(
            MemoryModuleType::IsEmerging,
            MemoryValue::Unit,
            crate::mobs::warden_brain::EMERGE_DURATION,
        );
    });
    if let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) {
        broadcast_sound(server, server.entity_level(eid), "minecraft:entity.warden.agitated", feet, SoundSource::Hostile, 5.0, 1.0);
    }
}

/// `if (body.hasPose(from)) body.setPose(Pose.STANDING)` — the `stop` arms
/// of `Emerging` (`Emerging`), `Roar` (`Roar`) and
/// `Sniffing` (`Sniffing`).
pub fn clear_warden_pose(server: &mut beichen_state::ServerState, eid: i32, from: i32) {
    if warden_pose(server, eid) == from {
        set_warden_pose(server, eid, pose::STANDING);
    }
}

/// Whether `eid` is a warden, by its entity type (the command path passes
/// the bare or namespaced id, so the name alone is not a reliable test).
pub fn is_warden(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if m.type_name() == "minecraft:warden"
    )
}
