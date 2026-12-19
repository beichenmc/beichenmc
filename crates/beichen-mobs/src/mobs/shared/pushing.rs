//! Entity-vs-entity pushing — `LivingEntity.pushEntities` /
//! `LivingEntity.doPush` / `Entity.push` (`LivingEntity`,
//! `Entity`) plus the `EntitySelector.pushableBy` filter that
//! applies team `collisionRule`.
//!
//! Vanilla runs this from `LivingEntity.aiStep`: each living entity collects
//! the entities whose box intersects its own, then pushes each one away. It is
//! O(entities × neighbours inside one box) per tick, which is what this does —
//! one pass over the level's entity list and the player map per living entity,
//! with the box test narrowing before anything is allocated beyond the reused
//! candidate vector.
//!
//! **Players are the exception on the push-RESPONSE side.** A player's own
//! movement comes from the client, and vanilla does not push a player from
//! `pushEntities`; but a player IS a pusher, so mobs get shoved out of its way.

use beichen_player::entity::store::EntData;
use crate::mobs::MobAiScratch;
use crate::host::MobOps as _;
use beichen_world::LevelId;
use mc_data::math::{Aabb, Vec3};

/// Test probe: the number of candidate entries the last `push_entities` call
/// inspected. With the spatial index this is the neighbours in the walked
/// cells, NOT the level size — the number the perf test asserts on.
#[doc(hidden)]
pub static LAST_CANDIDATES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// `Entity.push(Entity)`'s distance floor (`Entity`): below this the
/// two boxes are too close for the direction to mean anything.
const PUSH_EPSILON: f64 = 0.009999999776482582;
/// The impulse scale (`Entity`).
const PUSH_SCALE: f64 = 0.05000000074505806;

/// `EntitySelector.pushableBy` (`EntitySelector`) for one pair.
///
/// * the pusher's own rule `NEVER` disables all of its pushing;
/// * the target's rule `NEVER` refuses it outright;
/// * same team: neither rule may be `PUSH_OWN_TEAM`;
/// * different teams: at least one rule must be `PUSH_OTHER_TEAMS`.
///
/// Riding and spectator are excluded by the caller (`Entity.push`'s
/// `isPassengerOfSameVehicle` / `!isVehicle` gates and `NO_SPECTATORS`).
fn can_push(board: &beichen_state::scoreboard::Scoreboard, pusher: &str, target: &str) -> bool {
    use mc_protocol::packets::play_clientbound_ui::TeamCollisionRule as R;
    let own = board.team_of(pusher).map(|(_, t)| t.collision_rule).unwrap_or(R::Always);
    if own == R::Never {
        return false;
    }
    let their = board.team_of(target).map(|(_, t)| t.collision_rule).unwrap_or(R::Always);
    if their == R::Never {
        return false;
    }
    let same_team = matches!(
        (board.team_of(pusher), board.team_of(target)),
        (Some((a, _)), Some((b, _))) if a == b
    );
    if (own == R::PushOwnTeam || their == R::PushOwnTeam) && same_team {
        return false;
    }
    // The final term, verbatim:
    // `ownCollisionRule != PUSH_OTHER_TEAMS && theirCollisionRule !=
    // PUSH_OTHER_TEAMS || sameTeam` — i.e. two DIFFERENT teams still push
    // each other unless one of them opted into `pushOtherTeams`-only. An
    // unteamed pair (both `ALWAYS`) is therefore pushable.
    (own != R::PushOtherTeams && their != R::PushOtherTeams) || same_team
}

/// `Entity.push(Entity)` (`Entity`) for one ordered pair.
///
/// The impulse is `±0.05` along the normalised horizontal separation; each
/// side moves only while it is not riding and is pushable
/// (`!this.isVehicle() && this.isPushable()`).
pub fn push_pair(server: &mut beichen_state::ServerState, pusher: i32, target: i32, push_target: bool, push_pusher: bool) {
    push_pair_with_level(server, None, pusher, target, push_target, push_pusher);
}

fn push_pair_with_level(
    server: &mut beichen_state::ServerState,
    level: Option<LevelId>,
    pusher: i32,
    target: i32,
    push_target: bool,
    push_pusher: bool,
) {
    let (Some(a), Some(b)) = (entity_pos_in(server, level, pusher), entity_pos_in(server, level, target)) else {
        return;
    };
    // `if (!entity.noPhysics && !this.noPhysics)`.
    if no_physics_in(server, level, pusher) || no_physics_in(server, level, target) {
        return;
    }
    let xa = b.x - a.x;
    let za = b.z - a.z;
    let mut dd = xa.abs().max(za.abs());
    if dd < PUSH_EPSILON {
        return;
    }
    dd = dd.sqrt();
    let (mut xa, mut za) = (xa / dd, za / dd);
    let mut pow = 1.0 / dd;
    if pow > 1.0 {
        pow = 1.0;
    }
    xa *= pow;
    za *= pow;
    xa *= PUSH_SCALE;
    za *= PUSH_SCALE;

    if push_pusher
        && !is_vehicle_in(server, level, pusher)
        && beichen_gameplay_world::vehicle::is_pushable(server, pusher)
    {
        add_delta_in(server, level, pusher, -xa, -za);
    }
    if push_target
        && !is_vehicle_in(server, level, target)
        && beichen_gameplay_world::vehicle::is_pushable(server, target)
    {
        add_delta_in(server, level, target, xa, za);
    }
}

#[inline]
fn level_entity(server: &beichen_state::ServerState, level: Option<LevelId>, eid: i32) -> Option<&beichen_player::entity::store::NonPlayerEntity> {
    match level {
        Some(lvl) => server.entities_of(lvl).get(eid),
        None => server.entity_of(eid),
    }
}

#[inline]
fn entity_pos_in(server: &beichen_state::ServerState, level: Option<LevelId>, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(p.pos);
    }
    level_entity(server, level, eid).map(|e| e.pos)
}

/// `Entity.noPhysics` — only the loyalty trident in the port sets it
/// (`ThrownTrident.setNoPhysics(true)`).
#[inline]
fn no_physics_in(server: &beichen_state::ServerState, level: Option<LevelId>, eid: i32) -> bool {
    matches!(
        level_entity(server, level, eid).map(|e| &e.data),
        Some(EntData::Trident { no_physics: true, .. })
    )
}

/// `Entity.isVehicle()` — the entity carries passengers. A player riding a
/// vehicle counts too.
#[inline]
fn is_vehicle_in(server: &beichen_state::ServerState, level: Option<LevelId>, eid: i32) -> bool {
    if let Some(p) = server.players().players.get(&eid) {
        return p.vehicle.is_some();
    }
    level_entity(server, level, eid)
        .map(|e| !e.passengers.is_empty())
        .unwrap_or(false)
}

/// `Entity.isPassenger()` — the entity rides a vehicle.
fn is_passenger(server: &beichen_state::ServerState, eid: i32) -> bool {
    if let Some(p) = server.players().players.get(&eid) {
        return p.vehicle.is_some();
    }
    server.entity_of(eid).is_some_and(|e| e.vehicle.is_some())
}

/// `Entity.push(xa, ya, za)` — add to the delta movement, which the next
/// movement step consumes.
///
/// A **player** target takes the impulse in two places, matching the two roles
/// `deltaMovement` has in vanilla and separating them where the port's
/// implementation forced a distinction:
///
/// * `p.delta` — what the server SENDS as the pushed player's `Motion`
///   (`ClientboundSetEntityMotion`, `ServerEntity.sendChanges`' `hurtMarked`).
///   The dedicated oracle proves this is observable: a survival player standing
///   at 0.5/201/0.5 reports `Motion = [0.0, -0.0784, 0.0]`, and a `{NoAI:1b}`
///   zombie at 0.6/201/0.5 turns it into `[-0.0655…, -0.0784, 0.0]` while `Pos`
///   and `OnGround` stay put.
/// * `p.expected_dist` — the move validator's `expectedDist` (`play.rs`).
///
/// They were one field, and that is why the push had to be suppressed: the
/// port advances `p.delta` through the `travelInAir` friction tail every tick
/// (`player_tick`), so a push written there leaked into the validator as a
/// standing 0.08-odd budget and legitimately-claimed walks stopped clearing
/// `moved too quickly`. With the split, `delta` carries the friction decay and
/// the send, while `expected_dist` is charged by the same impulses and cleared
/// at the tick boundary.
fn add_delta_in(server: &mut beichen_state::ServerState, level: Option<LevelId>, eid: i32, x: f64, z: f64) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        // `Entity.push`'s `setDeltaMovement(getDeltaMovement().add(x, y, z))`
        // (`Entity`): the impulse lands in the player's
        // `deltaMovement`, which the tracker sends as `ClientboundSetEntityMotion`
        // (that is the oracle's `Motion = [-0.0655, -0.0784, 0]`).
        //
        // Vanilla has ONE field for both roles, so the push also raises
        // `expectedDist`. The port keeps the validator's copy separate because
        // `delta` is decayed by the `travelInAir` friction tail here, which
        // would otherwise leak into the yardstick; `expected_dist` is charged by
        // the same impulses and cleared at the tick boundary (`player_tick`).
        p.delta.x += x;
        p.delta.z += z;
        p.expected_dist.x += x;
        p.expected_dist.z += z;
        // `Entity.push(double,double,double)` (`Entity`) sets
        // `needsSync`, NOT `hurtMarked`: `ServerEntity.sendChanges` then sends
        // the motion with `sendToTrackingPlayers`, i.e. to
        // everyone EXCEPT the entity itself. So a pushed player's own client
        // never receives `ClientboundSetEntityMotion` for the push — measured
        // on the dedicated oracle: with a zombie overlapping the player, every
        // `entity_velocity` on the wire is addressed to the ZOMBIE (its own
        // `pushEntities` reply), and the player receives none. Writing
        // `hurt_marked` here would go down the `sendToTrackingPlayersAndSelf`
        // tail and be a divergence, so it stays unset.
        return;
    }
    let ent = match level {
        Some(lvl) => server.entities_of_mut(lvl).get_mut(eid),
        None => server.entity_of_mut(eid),
    };
    if let Some(e) = ent {
        e.vel.x += x;
        e.vel.z += z;
    }
}

/// The pusher's box plus `(is_parrot, is_iron_golem)` without allocating a scoreboard key.
fn pusher_box(server: &beichen_state::ServerState, level: LevelId, eid: i32) -> Option<(Aabb, bool, bool)> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some((beichen_combat::health::player_hitbox(p.pos), false, false));
    }
    let e = server.entities_of(level).get(eid)?;
    if !e.collidable {
        return None;
    }
    let EntData::Mob(mob) = &e.data else { return None };
    if mob.living.is_dead_or_dying() {
        return None;
    }
    let (w, h) = mob.dims();
    let feet = e.feet_pos();
    let type_name = e.kind.type_name();
    Some((
        Aabb::new(feet.x - w as f64 / 2.0, feet.y, feet.z - w as f64 / 2.0, feet.x + w as f64 / 2.0, feet.y + h as f64, feet.z + w as f64 / 2.0),
        type_name == "minecraft:parrot",
        type_name == "minecraft:iron_golem",
    ))
}

/// Stack-formatted UUID or player profile name for scoreboard team lookup.
enum PushKey<'a> {
    Borrowed(&'a str),
    Uuid([u8; 36]),
}

impl<'a> PushKey<'a> {
    fn as_str(&self) -> &str {
        match self {
            PushKey::Borrowed(s) => s,
            PushKey::Uuid(buf) => std::str::from_utf8(buf).expect("ascii uuid"),
        }
    }
}

fn push_key_for(server: &beichen_state::ServerState, level: LevelId, eid: i32) -> Option<PushKey<'_>> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(PushKey::Borrowed(p.identity.name.as_str()));
    }
    let e = server.entities_of(level).get(eid)?;
    let mut buf = [0u8; 36];
    e.uuid.as_hyphenated().encode_lower(&mut buf);
    Some(PushKey::Uuid(buf))
}

/// `LivingEntity.pushEntities` (`LivingEntity`) for one living
/// entity: collect the pushable neighbours intersecting its box, apply the
/// cramming roll, then push each one.
///
/// `push_players` is false for a PLAYER pusher — see the module docs.
pub fn push_entities(server: &mut beichen_state::ServerState, level: LevelId, eid: i32, push_players: bool) {
    let Some((box_, parrot, golem)) = pusher_box(server, level, eid) else {
        return;
    };

    // Spatial narrowing, NOT a level scan: the per-tick `MobQueryIndex` cell
    // grid yields only the entries whose cells overlap the pusher's box (both
    // halves — snapshot mobs and live players), then each candidate is
    // box-tested against the real entity. Vanilla's `getEntities(this, box)`
    // is exactly this: `LevelEntityGetter.get(AABB)` over the section grid,
    // cost proportional to the neighbours rather than to the level.
    //
    // The snapshot's eid list is only a key→eid map, so it is read by value;
    // the box test then uses the LIVE store entry, which is what the physics
    // step will move.
    let mut nearby = std::mem::take(&mut server.mob_ai_mut().push_nearby);
    nearby.clear();
    if !push_players {
        // Player pusher (`players_tick()`): runs BEFORE `NATURAL_SPAWN` and
        // `ENTITIES`. Calling `ensure_mob_snapshot` here would build an entire
        // 8,000-mob `MobQueryIndex` snapshot only to have `NATURAL_SPAWN`
        // invalidate it a few phases later! Instead, query `EntityStore`'s
        // always-maintained 32-block `NearbyEntities` spatial grid directly
        // plus nearby players in O(neighbours) with zero snapshot rebuild.
        for (&other_eid, p) in &server.players().players {
            if other_eid != eid
                && p.level == level
                && !p.dead
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && (p.pos.x - box_.min_x) >= -1.0
                && (p.pos.x - box_.max_x) <= 1.0
                && (p.pos.z - box_.min_z) >= -1.0
                && (p.pos.z - box_.max_z) <= 1.0
            {
                nearby.push(other_eid);
            }
        }
        let ent_box = Aabb::new(
            box_.min_x - 2.0,
            box_.min_y - 2.0,
            box_.min_z - 2.0,
            box_.max_x + 2.0,
            box_.max_y + 2.0,
            box_.max_z + 2.0,
        );
        server.level_mut(level).entities.nearby_entity_eids(ent_box, &mut nearby);
    } else {
        // Ensure the index describes THIS level and this tick before reading
        // it: a player pusher may run before any mob in its level has built
        // the snapshot, and the mob half is per level.
        crate::mobs::ensure_mob_snapshot(server, level);
        // The index and the snapshot live in the same `MobAiScratch`, so both
        // are borrowed from ONE split borrow of it; reading the snapshot slice
        // directly is what keeps this O(neighbours) instead of copying every
        // snapshot entry per pusher per tick (wave85: O(entities²) `EntityRef`
        // clones per tick, visible in the `tick_entities` profile).
        let MobAiScratch { snapshot, query, .. } = server.mob_ai();
        query.collect_eids(
            (box_.min_x, box_.min_z),
            (box_.max_x, box_.max_z),
            snapshot,
            &mut nearby,
        );
    }
    let nearby_len = nearby.len();
    let mut candidates = std::mem::take(&mut server.mob_ai_mut().push_candidates);
    candidates.clear();
    {
        let ents = server.entities_of(level);
        for &other in &nearby {
            if other == eid {
                continue;
            }
            if let Some(p) = server.players().players.get(&other) {
                if p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
                    continue;
                }
                if !beichen_combat::health::player_hitbox(p.pos).intersects(&box_) {
                    continue;
                }
                candidates.push(other);
                continue;
            }
            let Some(e) = ents.get(other) else { continue };
            if e.removed || e.level != level {
                continue;
            }
            // A dead mob is not a push candidate (`isAlive()`).
            if matches!(&e.data, EntData::Mob(m) if m.living.dead) {
                continue;
            }
            let (w, h) = e.kind.dims();
            let feet = e.feet_pos();
            let b = Aabb::new(
                feet.x - w as f64 / 2.0,
                feet.y,
                feet.z - w as f64 / 2.0,
                feet.x + w as f64 / 2.0,
                feet.y + h as f64,
                feet.z + w as f64 / 2.0,
            );
            if !b.intersects(&box_) {
                continue;
            }
            candidates.push(other);
        }
    }
    server.mob_ai_mut().push_nearby = nearby;
    LAST_CANDIDATES.store(nearby_len, std::sync::atomic::Ordering::Relaxed);
    if candidates.is_empty() {
        server.mob_ai_mut().push_candidates = candidates;
        return;
    }

    // `EntitySelector.pushableBy`: pushability, the riding/spectator
    // exclusions and the team collision rule.
    // `Parrot.doPush` (`Parrot`): `if (!(entity instanceof
    // Player)) super.doPush(entity)` — a parrot never pushes a player. It is
    // the one mob that overrides `doPush` to skip players outright.
    let has_teams = server.players().scoreboard.member_names().len() > 0;
    let lk = server.level_knobs(level);
    let fix_climbing_cramming = lk.paper_world.fix_climbing_bypassing_cramming_rule;
    let allow_player_cramming = lk.paper_world.allow_player_cramming_damage;
    let max_collisions = lk.paper_world.max_entity_collisions;
    let armor_stand_collisions = lk.paper_world.armor_stands_do_collision_entity_lookups;
    let mut pushable = std::mem::take(&mut server.mob_ai_mut().push_pushable);
    pushable.clear();
    let mut extra_cramming_climbable = 0usize;
    // A player pusher never shoves another player (`push_players` false — module docs), but the
    // other player is still part of `getPushableEntities`, so it stays in the list and counts
    // toward `maxEntityCramming`; the push loop below skips it.
    for &other in &candidates {
        if !armor_stand_collisions
            && server
                .entity_of(other)
                .is_some_and(|e| matches!(e.data, EntData::ArmorStand { .. }))
        {
            continue;
        }
        let is_player = server.players().players.contains_key(&other);
        if parrot && is_player {
            continue;
        }
        let normal_pushable = beichen_gameplay_world::vehicle::is_pushable(server, other);
        if !normal_pushable {
            if fix_climbing_cramming
                && beichen_gameplay_world::vehicle::is_pushable_ignoring_climbable(server, other)
                && !is_passenger(server, other)
            {
                let team_ok = if has_teams {
                    match (push_key_for(server, level, eid), push_key_for(server, level, other)) {
                        (Some(pk), Some(tk)) => {
                            can_push(&server.players().scoreboard, pk.as_str(), tk.as_str())
                        }
                        _ => false,
                    }
                } else {
                    true
                };
                if team_ok {
                    extra_cramming_climbable += 1;
                }
            }
            continue;
        }
        if has_teams {
            let (Some(pusher_k), Some(target_k)) =
                (push_key_for(server, level, eid), push_key_for(server, level, other))
            else {
                continue;
            };
            if !can_push(&server.players().scoreboard, pusher_k.as_str(), target_k.as_str()) {
                continue;
            }
        }
        pushable.push(other);
    }
    server.mob_ai_mut().push_candidates = candidates;
    if pushable.is_empty() && extra_cramming_climbable == 0 {
        server.mob_ai_mut().push_pushable = pushable;
        return;
    }

    // `maxEntityCramming` (`LivingEntity`): more than
    // `max - 1` non-riding entities hugging this one, then a 1-in-4 roll for
    // 6.0 cramming damage.
    let max_cramming = beichen_world::gamerules::get_int(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MAX_ENTITY_CRAMMING,
    );
    if max_cramming > 0 && (pushable.len() + extra_cramming_climbable) as i64 > max_cramming - 1 {
        let roll = server.entity_random(eid).map(|r| r.next_int(4)).unwrap_or(1);
        if roll == 0 {
            // `if (!entity.isPassenger()) count++` (`LivingEntity`).
            let riding = pushable.iter().filter(|o| is_passenger(server, **o)).count();
            let count = pushable.len() - riding + extra_cramming_climbable;
            if count as i64 > max_cramming - 1 {
                // `damageSources().cramming()`. A player is a `LivingEntity` too: `ServerPlayer.doTick`
                // → `aiStep` → `pushEntities` reaches this on the player the same as on a mob.
                let src = beichen_combat::health::mk_simple_source("minecraft:cramming");
                if server.players().players.contains_key(&eid) {
                    if allow_player_cramming {
                        beichen_combat::health::hurt_player(server, eid, src, 6.0, None);
                    }
                } else {
                    crate::mobs::hurt_mob(server, eid, &src, 6.0, None);
                }
            }
        }
    }

    // `IronGolem.doPush` runs on the golem for each pushable entity before `super.doPush`
    // (`LivingEntity`).
    let mut collisions = 0i32;
    for &other in &pushable {
        if max_collisions >= 0 && collisions >= max_collisions {
            break;
        }
        if !push_players && server.players().players.contains_key(&other) {
            continue;
        }
        // Boats and rolling rideable minecarts run their own `Entity.push`
        // overrides in `vehicle::boat` and `vehicle::minecart`. Keep all
        // vehicles in `pushable` for the `maxEntityCramming` count above; when
        // a walking player contacts a non-rideable or stationary minecart (such
        // as a TNT cart), `push_and_pickup_entities` skips non-cart entities, so
        // apply `AbstractMinecart.push` to the cart here without doubling the
        // rolling-rideable-cart exchange.
        enum VehiclePush {
            None,
            Skip,
            PushCart,
        }
        let vp = match server.entity_of(other) {
            Some(e) if matches!(e.data, EntData::Boat(_)) => VehiclePush::Skip,
            Some(e) if matches!(e.data, EntData::Minecart(_) | EntData::MinecartTnt { .. }) => {
                if !push_players
                    && !beichen_gameplay_world::vehicle::minecart::handles_entity_push_on_tick(e)
                {
                    VehiclePush::PushCart
                } else {
                    VehiclePush::Skip
                }
            }
            _ => VehiclePush::None,
        };
        match vp {
            VehiclePush::Skip => continue,
            VehiclePush::PushCart => {
                beichen_gameplay_world::vehicle::minecart::push_cart_by_entity(
                    server, other, eid,
                );
                collisions += 1;
                continue;
            }
            VehiclePush::None => {}
        }
        if golem {
            iron_golem_target_enemy(server, eid, other);
        }
        push_pair_with_level(server, Some(level), eid, other, true, true);
        collisions += 1;
    }
    server.mob_ai_mut().push_pushable = pushable;
}

/// `IronGolem.doPush` (`IronGolem`): `entity instanceof Enemy && !(entity
/// instanceof Creeper) && random.nextInt(20) == 0` → `setTarget(entity)`. Players are not
/// `Enemy`, and the roll is only drawn after the class checks, as the `&&` chain does.
fn iron_golem_target_enemy(server: &mut beichen_state::ServerState, golem: i32, other: i32) {
    if server.players().players.contains_key(&other) {
        return;
    }
    let enemy = server
        .entity_of(other)
        .map(|e| e.kind.type_name())
        .is_some_and(|name| name != "minecraft:creeper" && mc_data::entity::is_enemy(name));
    if !enemy {
        return;
    }
    let roll = server.entity_random(golem).is_some_and(|r| r.next_int(20) == 0);
    if roll {
        crate::mobs::set_mob_target(server, golem, Some(other));
    }
}

#[cfg(test)]
mod tests {
    use super::PUSH_EPSILON;

    /// `Entity.push`'s impulse magnitude for a given separation: `0.05` once
    /// the distance clears the epsilon, scaled down by `1/d`.
    fn impulse(dx: f64, dz: f64) -> Option<(f64, f64)> {
        let mut dd = dx.abs().max(dz.abs());
        if dd < PUSH_EPSILON {
            return None;
        }
        dd = dd.sqrt();
        let (mut xa, mut za) = (dx / dd, dz / dd);
        let mut pow = 1.0 / dd;
        if pow > 1.0 {
            pow = 1.0;
        }
        xa *= pow;
        za *= pow;
        Some((xa * super::PUSH_SCALE, za * super::PUSH_SCALE))
    }

    #[test]
    fn the_impulse_matches_vanilla() {
        // Vanilla's arithmetic, traced against `Entity.push`
        // (`Entity`): `dd = sqrt(max(|dx|,|dz|))`, the impulse
        // is `dx/dd * clamp(1/dd, ..1) * 0.05`. A sub-1-block separation
        // therefore falls SHORT of the full 0.05, and only a separation of
        // 1.0 or more reaches it.
        let (x, z) = impulse(0.4, 0.0).expect("outside the epsilon");
        assert!((x - 0.031622777072899885).abs() < 1e-12, "0.4 separation (got {x})");
        assert_eq!(z, 0.0);

        let (x, _) = impulse(1.0, 0.0).expect("outside the epsilon");
        assert!((x - 0.05000000074505806).abs() < 1e-12, "1.0 separation is the full impulse (got {x})");

        let (x, _) = impulse(4.0, 0.0).expect("outside the epsilon");
        assert!((x - 0.05000000074505806).abs() < 1e-12, "so is 4.0 (clamped, got {x})");

        // A 1.0 diagonal: `max(|dx|,|dz|)` is 1.0, `pow` clamps to 1.0, and
        // each axis takes the full 0.05 — vanilla normalises by
        // `sqrt(max(|dx|,|dz|))`, not by the vector length, so the resulting
        // magnitude is 0.05*sqrt(2).
        let (x, z) = impulse(1.0, 1.0).expect("outside the epsilon");
        assert!((x - z).abs() < 1e-12, "symmetric diagonal");
        assert!(
            (x - 0.05000000074505806).abs() < 1e-12,
            "each axis takes the full impulse on a diagonal (got {x})"
        );

        // Inside the epsilon: no push at all.
        assert!(impulse(0.005, 0.0).is_none());
        assert!(impulse(0.0099, 0.0099).is_none());
    }
}
