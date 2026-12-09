//! `MaceItem`'s smash consequences (`MaceItem`): a landed mace
//! hit on a smashing attacker runs `hurtEnemy` (the attacker's Y impulse and its
//! impact-point fall grace, the smash sound, the knockback ring and its `2013`
//! particles) and then `postHurtEnemy` (the attacker's fall distance resets). The
//! fall-scaled damage bonus is `mc_rules::attack::mace_attack_bonus`
//! (`getAttackDamageBonus`); the `mace_smash` damage type is chosen in
//! `combat::player_attack_source` (`getItemDamageSource`, `MaceItem`).

use beichen_world::LevelId;
use beichen_state::misc_state::SoundSource;
use mc_data::math::{BlockPos, Vec3};
use mc_rules::projectile::{MACE_HEAVY_THRESHOLD, MACE_KNOCKBACK_POWER, MACE_KNOCKBACK_RADIUS, can_smash_attack};

use super::health;
use beichen_player::entity::store::EntData;
use beichen_state::ServerState;
use crate::host::CombatOps as _;

/// `MaceItem.hurtEnemy`'s `setDeltaMovement(... with(Y, 0.009999999776482582))`
/// (`MaceItem`).
const SMASH_Y_VELOCITY: f64 = 0.009999999776482582;
/// `levelEvent(2013, entity.getOnPos(), 750)` — the smash particles' data (`MaceItem`).
const SMASH_PARTICLES_DATA: i32 = 750;
/// `SoundSource.PLAYERS` ordinal (`SoundSource`), the mace attacker's `getSoundSource()`.
const SOUND_SOURCE_PLAYERS: SoundSource = SoundSource::Players;
/// `Entity.normalize` threshold: a shorter vector normalises to zero (`Vec3.normalize`).
const NORMALIZE_EPSILON: f64 = 1.0e-4;

/// `MaceItem.hurtEnemy` (`MaceItem`) for the attacker `player` after a
/// landed hit on `victim`. A no-op unless the attacker smashes
/// (`canSmashAttack`, `MaceItem`).
pub fn hurt_enemy(server: &mut ServerState, player: i32, victim: i32) {
    let Some(p) = server.players().players.get(&player) else { return };
    if !can_smash_attack(p.fall_distance, p.pose == beichen_player::pose::FALL_FLYING) {
        return;
    }
    let (level, attacker_pos, fall_distance) = (p.level, p.pos, p.fall_distance);
    let Some((victim_pos, victim_on_ground)) = living_feet_and_ground(server, victim) else {
        return;
    };

    // `attacker.setDeltaMovement(... Y 0.01)` then `setIgnoreFallDamageFromCurrentImpulse(true,
    // calculateImpactPosition(attacker))` (`MaceItem`); the impact point
    // keeps an earlier impulse point that is still at or below the attacker
    // (`calculateImpactPosition`, `MaceItem`).
    if let Some(p) = server.players_mut().players.get_mut(&player) {
        p.delta.y = SMASH_Y_VELOCITY;
        let impact = match p.impulse_impact {
            Some(prev) if prev.y <= p.pos.y => prev,
            _ => p.pos,
        };
        p.impulse_impact = Some(impact);
        p.impulse_grace = p.impulse_grace.max(health::POST_IMPULSE_GRACE_TICKS);
    }
    health::send_motion(server, player);
    // `if (mob.onGround()) player.setSpawnExtraParticlesOnFall(true)` (MaceItem).
    if victim_on_ground {
        if let Some(p) = server.players_mut().players.get_mut(&player) {
            p.spawn_extra_particles_on_fall = true;
        }
    }

    // `level.playSound(null, attacker…)`: the heavy sound past 5 blocks of fall,
    // the ground sound on a grounded victim, the air sound otherwise (`MaceItem`).
    let sound = if !victim_on_ground {
        "minecraft:item.mace.smash_air"
    } else if fall_distance > MACE_HEAVY_THRESHOLD {
        "minecraft:item.mace.smash_ground_heavy"
    } else {
        "minecraft:item.mace.smash_ground"
    };
    server.broadcast_sound(level, sound, attacker_pos, SOUND_SOURCE_PLAYERS, 1.0, 1.0);

    knockback(server, level, player, victim, victim_pos, fall_distance);
}

/// `MaceItem.postHurtEnemy` (`MaceItem`): a smash resets the attacker's
/// fall distance (`Entity.resetFallDistance`, `Entity`). Runs after
/// the smash's `post_attack` effects, which still read the fall (`Player`).
pub fn post_hurt_enemy(server: &mut ServerState, player: i32) {
    let Some(p) = server.players_mut().players.get_mut(&player) else { return };
    if can_smash_attack(p.fall_distance, p.pose == beichen_player::pose::FALL_FLYING) {
        p.fall_distance = 0.0;
    }
}

/// `MaceItem.knockback` (`MaceItem`): the `2013` smash particles at the
/// victim's ground block, then every living entity within 3.5 blocks of the victim
/// is pushed away from it by `(3.5 - distance) * 0.7 * (fall > 5 ? 2 : 1) *
/// (1 - knockback resistance)`, with a 0.7 upward kick. The attacker, the victim,
/// spectators, creative flyers, marker armor stands, the attacker's own tamed
/// animals and its teammates (`Entity.isAlliedTo`) are skipped
/// (`knockbackPredicate`, `MaceItem`).
fn knockback(server: &mut ServerState, level: LevelId, attacker: i32, victim: i32, victim_pos: Vec3, fall_distance: f64) {
    // `Entity.getOnPos()` is the block under the feet.
    let on_pos = BlockPos::new(
        victim_pos.x.floor() as i32,
        (victim_pos.y - 0.2).floor() as i32,
        victim_pos.z.floor() as i32,
    );
    server.broadcast_level_event_at(level, 2013, on_pos, SMASH_PARTICLES_DATA);

    let radius_sq = MACE_KNOCKBACK_RADIUS * MACE_KNOCKBACK_RADIUS;
    // (entity id, feet position, knockback resistance, is a player)
    let mut nearby: Vec<(i32, Vec3, f64, bool)> = Vec::new();
    // `attacker.isAlliedTo(nearby)` (`MaceItem`): the attacker's scoreboard team.
    let attacker_team = scoreboard_team(server, attacker);
    let player_ids: Vec<i32> = server.players().players.keys().copied().collect();
    for pid in player_ids {
        if pid == attacker || pid == victim || allied_to_attacker(server, attacker_team.as_deref(), pid) {
            continue;
        }
        let Some(p) = server.players_mut().players.get_mut(&pid) else { continue };
        if p.level != level
            || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
            || (p.gamemode == beichen_player::GAMEMODE_CREATIVE && p.is_flying)
        {
            continue;
        }
        if dist_sq(victim_pos, p.pos) > radius_sq {
            continue;
        }
        let resistance = p.attributes.value("knockback_resistance");
        nearby.push((pid, p.pos, resistance, true));
    }
    for eid in server.level(level).entities.eids() {
        if eid == attacker || eid == victim || allied_to_attacker(server, attacker_team.as_deref(), eid) {
            continue;
        }
        let Some(e) = server.entity_of(eid) else { continue };
        if e.removed {
            continue;
        }
        let resistance = match &e.data {
            EntData::Mob(m) => m.living.attributes.value_now("knockback_resistance"),
            // A marker stand is not a LivingEntity target (`knockbackPredicate`).
            EntData::ArmorStand { marker: true, .. } => continue,
            EntData::ArmorStand { .. } => 0.0,
            _ => continue,
        };
        if server.is_tame_of_player(attacker, eid) {
            continue;
        }
        let pos = e.feet_pos();
        if dist_sq(victim_pos, pos) > radius_sq {
            continue;
        }
        nearby.push((eid, pos, resistance, false));
    }

    let heavy = if fall_distance > MACE_HEAVY_THRESHOLD { 2.0 } else { 1.0 };
    for (eid, pos, resistance, is_player) in nearby {
        let dx = pos.x - victim_pos.x;
        let dy = pos.y - victim_pos.y;
        let dz = pos.z - victim_pos.z;
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        // `getKnockbackPower` (`MaceItem`).
        let power = (MACE_KNOCKBACK_RADIUS - len) * MACE_KNOCKBACK_POWER * heavy * (1.0 - resistance);
        if power <= 0.0 {
            continue;
        }
        // `direction.normalize().scale(power)`: a degenerate direction is the zero vector.
        let (nx, nz) = if len < NORMALIZE_EPSILON {
            (0.0, 0.0)
        } else {
            (dx / len * power, dz / len * power)
        };
        push(server, eid, is_player, nx, MACE_KNOCKBACK_POWER, nz);
    }
}

/// `Entity.getTeam()` (`Entity`): the scoreboard team of the entity's scoreboard
/// name, which is a player's name or the entity UUID (`Entity.getScoreboardName`).
fn scoreboard_team(server: &ServerState, eid: i32) -> Option<String> {
    let name = server.scoreboard_name(eid)?;
    server.players().scoreboard.team_of(&name).map(|(team, _)| team.to_string())
}

/// `attacker.isAlliedTo(nearby)` (`MaceItem`) for a team-mate: both entities are on the
/// same `PlayerTeam` (`Entity.isAlliedTo(Team)` → `Team.isAlliedTo`, `Entity`,
/// `Team`). The `considersEntityAsAlly` overrides (allays, illagers, tamed animals)
/// are not modelled here.
fn allied_to_attacker(server: &ServerState, attacker_team: Option<&str>, eid: i32) -> bool {
    attacker_team.is_some() && scoreboard_team(server, eid).as_deref() == attacker_team
}

/// `Entity.push` (`Entity`): add the impulse to the velocity. A player
/// is told its new motion (`ClientboundSetEntityMotionPacket(otherPlayer)`,
/// `MaceItem`).
fn push(server: &mut ServerState, eid: i32, is_player: bool, x: f64, y: f64, z: f64) {
    if is_player {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.delta.x += x;
            p.delta.y += y;
            p.delta.z += z;
        }
        health::send_motion(server, eid);
    } else if let Some(e) = server.entity_of_mut(eid) {
        e.vel.x += x;
        e.vel.y += y;
        e.vel.z += z;
    }
}

/// Feet position and on-ground state of a living target (players and store mobs).
fn living_feet_and_ground(server: &ServerState, eid: i32) -> Option<(Vec3, bool)> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some((p.pos, p.on_ground));
    }
    let e = server.entity_of(eid)?;
    Some((e.feet_pos(), e.on_ground))
}

fn dist_sq(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (b.x - a.x, b.y - a.y, b.z - a.z);
    dx * dx + dy * dy + dz * dz
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mace_smash_gate_and_bonus_depend_on_authoritative_fall_distance() {
        assert!(!can_smash_attack(0.0, false));
        assert!(!can_smash_attack(1.5, false));
        assert!(can_smash_attack(1.51, false));
        assert!(!can_smash_attack(10.0, true));

        let shallow = mc_rules::attack::mace_bonus_total(3.0, 0.0);
        let medium = mc_rules::attack::mace_bonus_total(5.0, 0.0);
        let heavy = mc_rules::attack::mace_bonus_total(10.0, 0.0);
        assert!(shallow > 0.0);
        assert!(medium > shallow);
        assert!(heavy > medium);
    }
}
