//! `NeutralMob` persistent anger (`NeutralMob`) for the mobs that carry it in the port:
//! bees (`Bee`) and wolves (`Wolf`).
//!
//! The anger target is the mob's `persistentAngerTarget`, held as a live entity id (`anger_target`)
//! and saved as the `angry_at` UUID (`angry_at`), as vanilla saves it (`NeutralMob`). The
//! anger runs until `anger_end_time` (the synched `DATA_ANGER_END_TIME`, `NeutralMob.isAngry`). A new
//! live target becomes the persistent target and starts the timer (`PERSISTENT_ANGER_TIME` =
//! `rangeOfSeconds(20, 39)`, 400..=780 ticks). A saved `angry_at` that names an entity online is
//! resolved to its id again (`EntityReference.getLivingEntity`).
//!
//! `GameRules.UNIVERSAL_ANGER` (`NeutralMob.isAngryAtAllPlayers`) and the reset goal
//! (`ResetUniversalAngerTargetGoal`) are wired for bees and wolves ([`reset_universal_anger`],
//! [`anger_at_all_players`]). The other vanilla users of the reset goal (`PolarBear`, `IronGolem`,
//! `ZombifiedPiglin`, `Enderman`) are not wired in this pass.

use uuid::Uuid;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::mobs::set_mob_target;

/// `PERSISTENT_ANGER_TIME` = `TimeUtil.rangeOfSeconds(20, 39)`, in ticks (`UniformInt` 400..=780).
fn persistent_anger_time(server: &mut beichen_state::ServerState, eid: i32) -> i64 {
    server.entity_random(eid).map(|r| 400 + r.next_int(381) as i64).unwrap_or(400)
}

/// The persistent anger state of a neutral variant: `(anger_target, anger_end_time, angry_at)`. Bees, wolves,
/// endermen and iron golems save `angry_at`; zombified piglins and polar bears carry no saved UUID (`None`).
fn anger_state(v: &MobVariant) -> Option<(Option<i32>, i64, Option<Uuid>)> {
    match v {
        MobVariant::Bee { anger_target, anger_end_time, angry_at, .. }
        | MobVariant::Wolf { anger_target, anger_end_time, angry_at, .. }
        | MobVariant::Enderman { anger_target, anger_end_time, angry_at, .. }
        | MobVariant::IronGolem { anger_target, anger_end_time, angry_at, .. } => {
            Some((*anger_target, *anger_end_time, *angry_at))
        }
        MobVariant::ZombifiedPiglin { anger_target, anger_end_time, .. }
        | MobVariant::PolarBear { anger_target, anger_end_time, .. } => {
            Some((*anger_target, *anger_end_time, None))
        }
        _ => None,
    }
}

fn set_anger_state(v: &mut MobVariant, target: Option<i32>, end: i64, angry: Option<Uuid>) {
    match v {
        MobVariant::Bee { anger_target, anger_end_time, angry_at, .. }
        | MobVariant::Wolf { anger_target, anger_end_time, angry_at, .. }
        | MobVariant::Enderman { anger_target, anger_end_time, angry_at, .. }
        | MobVariant::IronGolem { anger_target, anger_end_time, angry_at, .. } => {
            *anger_target = target;
            *anger_end_time = end;
            *angry_at = angry;
        }
        MobVariant::ZombifiedPiglin { anger_target, anger_end_time, .. }
        | MobVariant::PolarBear { anger_target, anger_end_time, .. } => {
            *anger_target = target;
            *anger_end_time = end;
        }
        _ => {}
    }
}

/// The `getPersistentAngerTarget()` of a neutral mob, as the goal pass reads it.
pub fn persistent_target(mob: &MobData) -> Option<i32> {
    anger_state(&mob.variant).and_then(|(t, _, _)| t)
}

/// The UUID an entity is known by in `angry_at` (`EntityReference.of`): a player's profile uuid, or
/// the entity's own uuid.
pub fn uuid_of(server: &beichen_state::ServerState, eid: i32) -> Option<Uuid> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(p.identity.uuid);
    }
    server.entity_of(eid).map(|e| e.uuid)
}

/// `NeutralMob.updatePersistentAnger(level, stayAngryIfTargetPresent)` (`NeutralMob`).
/// Bees pass `false` (`Bee`), wolves `true` (`Wolf`). Run once per tick before the
/// goals; vanilla runs it after `super.aiStep()`, so the anger lags one tick.
pub fn update_persistent_anger(server: &mut beichen_state::ServerState, eid: i32, stay_angry_if_target_present: bool) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some(live) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some(mob.ai.state.target.as_ref().map(|t| t.id)),
        _ => None,
    }) else {
        return;
    };
    let Some((mut persistent, mut end, mut angry_at)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => anger_state(&mob.variant),
        _ => None,
    }) else {
        return;
    };
    let anger_before = anger_end_before(server, eid);
    // `EntityReference.getLivingEntity`: a saved `angry_at` names an online entity again.
    if persistent.is_none() {
        if let Some(u) = angry_at {
            persistent = server.find_entity_by_uuid(u);
        }
    }
    if let Some(target) = live {
        // `newTarget = persistentAngerTarget == null || !matches(target)`: a new target is recorded, and
        // the timer starts on a new target, or on every tick while `stayAngryIfTargetPresent`.
        let new_target = persistent != Some(target);
        if new_target {
            persistent = Some(target);
            angry_at = uuid_of(server, target);
        }
        if new_target || stay_angry_if_target_present {
            end = game_time + persistent_anger_time(server, eid);
        }
    }

    // The dead-mob branch (`NeutralMob`): the previous target died and is the persistent
    // target, and it is a mob.
    let target_is_dead_mob = live.is_some_and(|t| {
        persistent == Some(t)
            && server.entity_of(t).is_some_and(|te| match &te.data {
                EntData::Mob(m) => m.living.dead || m.living.health <= 0.0 || te.removed,
                _ => false,
            })
    });
    let peaceful = server.core().config.difficulty == "peaceful";
    let persistent_player = persistent.and_then(|p| server.players().players.get(&p));
    // `isAngry()` (`NeutralMob`): the end time is in the future.
    let angry = end > 0 && end > game_time;
    // The creative/spectator/peaceful stop (`NeutralMob`), and `playerDied` under
    // `forgive_dead_players` (`NeutralMob`).
    let player_gone = persistent_player.is_some_and(|pl| {
        peaceful
            || pl.gamemode == beichen_player::GAMEMODE_CREATIVE
            || pl.gamemode == beichen_player::GAMEMODE_SPECTATOR
            || (pl.dead && beichen_world::gamerules::get_bool(&server.core().gamerules, "forgive_dead_players"))
    });
    let live_valid_player = live.is_some_and(|t| {
        server.players().players.get(&t).is_some_and(|pl| {
            !peaceful && pl.gamemode != beichen_player::GAMEMODE_CREATIVE && pl.gamemode != beichen_player::GAMEMODE_SPECTATOR
        })
    });
    let not_angry_anymore = !angry && (live.is_none() || !live_valid_player || !stay_angry_if_target_present);
    if persistent.is_some() && (target_is_dead_mob || player_gone || not_angry_anymore) {
        // `stopBeingAngry` (`NeutralMob`): the hurt-by mob, the persistent target, the live
        // target and the end time are cleared.
        persistent = None;
        end = -1;
        angry_at = None;
        set_mob_target(server, eid, None);
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            mob.ai.state.last_hurt_by_mob = None;
            mob.living.last_hurt_by_mob_uuid = None;
            mob.living.last_hurt_by_mob_ticks = 0;
        }
    }
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        set_anger_state(&mut mob.variant, persistent, end, angry_at);
    }
    push_anger_end(server, eid, anger_before);
}

/// `NeutralMob.isAngryAtAllPlayers` (`NeutralMob`): `UNIVERSAL_ANGER`, `isAngry()` (the end time is
/// in the future, `NeutralMob`), and no persistent anger target.
pub fn anger_at_all_players(mob: &MobData, game_time: i64, universal_anger: bool) -> bool {
    universal_anger
        && anger_state(&mob.variant)
            .is_some_and(|(target, end, _)| target.is_none() && end > 0 && end > game_time)
}

/// `NeutralMob.forgetCurrentTargetAndRefreshUniversalAnger` (`NeutralMob`): `stopBeingAngry`
/// (no last-hurt-by, no persistent target, no live target, end time -1), then `startPersistentAngerTimer`.
fn forget_and_refresh(server: &mut beichen_state::ServerState, eid: i32) {
    let before = anger_end_before(server, eid);
    let end = server.level(server.entity_level(eid)).world_ticks.game_time() + persistent_anger_time(server, eid);
    set_mob_target(server, eid, None);
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.ai.state.last_hurt_by_mob = None;
        mob.living.last_hurt_by_mob_uuid = None;
        mob.living.last_hurt_by_mob_ticks = 0;
        set_anger_state(&mut mob.variant, None, end, None);
    }
    push_anger_end(server, eid, before);
}

/// A neutral variant's `DATA_ANGER_END_TIME` slot and the value it holds: the wolf's slot is 22
/// (`Wolf`, written by `Wolf.setPersistentAngerEndTime`, `Wolf`), the bee's is 19
/// (`Bee`, written by `Bee.setPersistentAngerEndTime`, `Bee`). `None` for a
/// variant with no such slot. The value is the one `full_meta` derives for the slot
/// (`crates/beichen-player/src/entity/living.rs`), read off the variant so the every-tick anger check
/// allocates nothing.
fn anger_end_value(v: &MobVariant) -> Option<(u8, mc_protocol::metadata::EntityDataValue)> {
    let (index, end) = match v {
        MobVariant::Wolf { anger_end_time, .. } => (22, *anger_end_time),
        MobVariant::Bee { anger_end_time, .. } => (19, *anger_end_time),
        _ => return None,
    };
    Some((index, mc_protocol::metadata::EntityDataValue::Long(end)))
}

/// The selected variant's anger-end slot and the value the client holds there right now, captured
/// BEFORE an anger write so [`push_anger_end`] can apply `SynchedEntityData.set`'s change guard
/// (`SynchedEntityData`).
pub fn anger_end_before(server: &beichen_state::ServerState, eid: i32) -> Option<(u8, mc_protocol::metadata::EntityDataValue)> {
    match &server.entity_of(eid)?.data {
        EntData::Mob(mob) => anger_end_value(&mob.variant),
        _ => None,
    }
}

/// `NeutralMob.setPersistentAngerEndTime`: `DATA_ANGER_END_TIME` follows the variant's `anger_end_time`
/// whenever the anger state changes, so an angry mob's pose reaches the client, and the clear to -1
/// reaches it too. Only a real change leaves (`SynchedEntityData.set`, `SynchedEntityData`).
pub fn push_anger_end(
    server: &mut beichen_state::ServerState,
    eid: i32,
    before: Option<(u8, mc_protocol::metadata::EntityDataValue)>,
) {
    let Some((index, old)) = before else { return };
    let now = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => anger_end_value(&mob.variant).map(|(_, value)| value),
        _ => None,
    });
    let Some(now) = now else { return };
    if now == old {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(index, now));
    }
}

/// `NeutralMob.stopBeingAngry` (`NeutralMob`): clear the last-hurt-by, the persistent anger
/// target, the live target and the anger end time (seen by clients as `DATA_ANGER_END_TIME` = -1).
pub fn stop_being_angry(server: &mut beichen_state::ServerState, eid: i32) {
    let before = anger_end_before(server, eid);
    set_mob_target(server, eid, None);
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.ai.state.last_hurt_by_mob = None;
        mob.living.last_hurt_by_mob_uuid = None;
        mob.living.last_hurt_by_mob_ticks = 0;
        set_anger_state(&mut mob.variant, None, -1, None);
    }
    push_anger_end(server, eid, before);
}

/// `ResetUniversalAngerTargetGoal.getNearbyMobsOfSameType` (`ResetUniversalAngerTargetGoal`): the same
/// entity class within `FOLLOW_RANGE` on x/z and 10 blocks on y, of the box `unitCubeFromLowerCorner(position)`.
fn nearby_same_type_mobs(server: &beichen_state::ServerState, eid: i32) -> Vec<i32> {
    let Some(me) = server.entity_of(eid) else { return Vec::new() };
    let (level, pos) = (me.level, me.pos);
    let (type_name, follow) = match &me.data {
        EntData::Mob(m) => (m.type_name().to_string(), m.ai.state.follow_range),
        _ => return Vec::new(),
    };
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| {
            e.eid != eid
                && e.kind.type_name() == type_name
                && e.pos.x >= pos.x - follow
                && e.pos.x <= pos.x + 1.0 + follow
                && e.pos.z >= pos.z - follow
                && e.pos.z <= pos.z + 1.0 + follow
                && e.pos.y >= pos.y - 10.0
                && e.pos.y <= pos.y + 1.0 + 10.0
        })
        .map(|e| e.eid)
        .collect()
}

/// `ResetUniversalAngerTargetGoal` (`ResetUniversalAngerTargetGoal`): under `UNIVERSAL_ANGER`, a hit
/// by a player newer than the last one handled forgets the current target and restarts the anger timer with no
/// persistent target, so the mob is angry at every player. `alert_others` (`Bee`, `Wolf`) also
/// resets the same-type mobs nearby.
pub fn reset_universal_anger(server: &mut beichen_state::ServerState, eid: i32, alert_others: bool) {
    if !beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::UNIVERSAL_ANGER) {
        return;
    }
    let Some((hurt_timestamp, hurt_by, last_reset)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some((
            m.ai.state.last_hurt_by_mob_timestamp,
            m.ai.state.last_hurt_by_mob.as_ref().map(|r| r.id),
            m.ai.state.universal_reset_timestamp,
        )),
        _ => None,
    }) else {
        return;
    };
    // `wasHurtByPlayer` (`ResetUniversalAngerTargetGoal`): the last hurt was a player's and is newer.
    let hurt_by_player = hurt_by.is_some_and(|id| server.players().players.contains_key(&id));
    if !hurt_by_player || hurt_timestamp <= last_reset {
        return;
    }
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.ai.state.universal_reset_timestamp = hurt_timestamp;
    }
    forget_and_refresh(server, eid);
    if alert_others {
        for other in nearby_same_type_mobs(server, eid) {
            forget_and_refresh(server, other);
        }
    }
}
