//! Creaking — `Creaking`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The heart link is driven by the heart's block entity
//! (`crate::creaking_heart` + `beichen_world::creaking_heart`):
//! - `Creaking.tick` (`Creaking`): a heart-bound creaking whose
//!   `home_pos` no longer holds a `minecraft:creaking_heart` dies
//!   (`setHealth(0.0F)`).
//! - `Creaking.hurtServer`: while the heart protects it, damage is
//!   absorbed — the hurt animation plays (8 ticks) and the hit reports as
//!   landed, but health never drops; a player-attributed hit runs
//!   `CreakingHeartBlockEntity.creakingHurt` (resin spread + hurt emitter).
//! - `Creaking.checkCanMove`: the creaking freezes while a player
//!   looks at it (the port's bounded player scan + a block-clipped ray).
//!
//! Documented omissions:
//! - The `CreakingAi` brain activities beyond attack/freeze.

use mc_ai::goals::{LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal, TargetKind};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_rules::damage;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;

/// `Creaking.INVULNERABILITY_ANIMATION_TICKS` (`Creaking`: 8).
const INVULNERABILITY_TICKS: i32 = 8;
/// The freeze watch range (`Creaking.checkCanMove`'s player memory range).
const WATCH_RANGE: f64 = 16.0;

/// `Creaking.registerGoals` — the brain owns the activity set; the port keeps
/// the melee goal and the player target.
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(1, Box::new(MeleeAttackGoal::new(1.0, true)));
    goals.add_goal(4, Box::new(LookAtPlayerGoal::new(8.0)));
    mob.ai
        .targets
        .add_goal(2, Box::new(NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, true, false)));
}

/// The counters, the heart link and the freeze state.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((home, mut invuln_ticks, mut attack_ticks)) =
        server.entity_of(eid).and_then(|e| match &e.data {
            EntData::Mob(mob) => match mob.variant {
                MobVariant::Creaking { home_pos, invulnerability_ticks, attack_ticks, .. } => {
                    Some((home_pos, invulnerability_ticks, attack_ticks))
                }
                _ => None,
            },
            _ => None,
        })
    else {
        return;
    };
    if invuln_ticks > 0 {
        invuln_ticks -= 1;
    }
    if attack_ticks > 0 {
        attack_ticks -= 1;
    }
    // `Creaking.tick`: a heart-bound creaking dies when the heart is gone or
    // no longer names it the protector (`CreakingHeartBlockEntity
    // .isProtector`; `Creaking` — the vanilla call is
    // `level.getBlockEntity(homePos) instanceof CreakingHeartBlockEntity
    // heart && heart.isProtector(this)`).
    let mut heart_gone = false;
    if let Some(h) = home {
        let level = server.entity_level(eid);
        let home_pos = BlockPos::new(h.x, h.y, h.z);
        // `Level.getBlockEntity` resolves the home chunk with `getChunk(x, z)`, i.e.
        // `getChunk(x, z, ChunkStatus.FULL, true)` — it LOADS a cold chunk, so vanilla's test
        // never sees an unloaded heart. Chunk IO is async here and `block_state` reads a cold
        // chunk as AIR, which would report "the heart is gone" on the tick after its chunk
        // unloads (`World::unload_creaking_hearts_in_chunk` drops the block entity with the
        // chunk) and kill a creaking whose heart is still on disk. Request the load — the same
        // work vanilla's query does — and leave the link undecided until the chunk is back.
        let home_chunk = ChunkPos::new(home_pos.x >> 4, home_pos.z >> 4);
        if server.level(level).world.chunk(home_chunk).is_none() {
            server.level_mut(level).world.request_load(home_chunk);
        } else {
            let still_heart = server
                .level(level)
                .world
                .block_state(home_pos)
                .block()
                .name()
                == "minecraft:creaking_heart";
            if !still_heart || !crate::creaking_heart::is_protector(server, level, home_pos, eid) {
                heart_gone = true;
            }
        }
    }
    // `checkCanMove`: freeze while a player has line of sight.
    let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    let level = server.entity_level(eid);
    let watched = {
        let mut watched = false;
        for p in server.players().players.values() {
            if p.dead || p.level != level {
                continue;
            }
            let eye = Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z);
            let dx = pos.x - eye.x;
            let dy = pos.y + 1.3 - eye.y;
            let dz = pos.z - eye.z;
            if dx * dx + dy * dy + dz * dz > WATCH_RANGE * WATCH_RANGE {
                continue;
            }
            // A block-clipped ray: watching through walls does not freeze.
            let world = &server.level(level).world;
            let to = Vec3::new(pos.x, pos.y + 1.3, pos.z);
            let hit = mc_physics::clip_blocks(
                eye,
                to,
                &beichen_player::entity::store::PhysicsWorld { world },
                mc_physics::ShapeMode::Collider,
                mc_physics::FluidMode::None,
            );
            if hit.is_none() {
                watched = true;
                break;
            }
        }
        watched
    };
    let mut transition: Option<bool> = None;
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Creaking {
                can_move,
                invulnerability_ticks,
                attack_ticks: at,
                ..
            } = &mut mob.variant
            {
                let now_can_move = !watched;
                if now_can_move != *can_move {
                    transition = Some(now_can_move);
                }
                *can_move = now_can_move;
                *invulnerability_ticks = invuln_ticks;
                *at = attack_ticks;
            }
        }
    }
    if let Some(now_can_move) = transition {
        // `Creaking.aiStep`: `makeSound(CREAKING_UNFREEZE)` /
        // `makeSound(CREAKING_FREEZE)`.
        let snd = if now_can_move {
            "minecraft:entity.creaking.unfreeze"
        } else {
            "minecraft:entity.creaking.freeze"
        };
        crate::mobs::make_sound(server, eid, snd);
    }
    if heart_gone {
        // `this.setHealth(0.0F)` (`Creaking`) — the death path runs
        // from the next `tickDeath`.
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.living.health = 0.0;
            }
        }
    }
}

/// `Creaking.hurtServer`'s heart-bound absorption (`Creaking`):
/// true when the creaking is heart-bound and the source cannot bypass
/// invulnerability — the caller must *not* run the damage pipeline.
///
/// Called from [`crate::mobs::hurt_mob`].
pub fn heart_absorb(server: &mut beichen_state::ServerState, eid: i32, source: &damage::DamageSource<'_>) -> bool {
    let home = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::Creaking { home_pos, .. } => Some(home_pos),
            _ => None,
        },
        _ => None,
    });
    let Some(Some(home)) = home else { return false };
    if source.ty.is("minecraft:bypasses_invulnerability") {
        return false;
    }
    // `Creaking.hurtServer`: the absorption needs only a stored
    // `homePos` (the `home != null` test above). The `getBlockEntity(homePos)
    // instanceof CreakingHeartBlockEntity heart && heart.isProtector(this)`
    // test inside the branch gates only the hurt sound and the resin spread.
    let level = server.entity_level(eid);
    let home_pos = BlockPos::new(home.x, home.y, home.z);
    let protector = crate::creaking_heart::is_protector(server, level, home_pos, eid);
    // `in vulnerabilityAnimationRemainingTicks = 8; broadcastEntityEvent(66)`.
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Creaking { invulnerability_ticks, .. } = &mut mob.variant {
                *invulnerability_ticks = INVULNERABILITY_TICKS;
            }
        }
    }
    // `creakingHeartBlockEntity.creakingHurt()` (`Creaking`)
    // fires only when `blameSourceForDamage` finds a responsible player.
    let by_player = source
        .causing
        .is_some_and(|q| q.is_player)
        || source.ty.is_type("minecraft:player_attack");
    if by_player && protector {
        crate::creaking_heart::creaking_hurt(
            server,
            level,
            BlockPos::new(home.x, home.y, home.z),
        );
    }
    crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::SHAKE);
    // `this.playHurtSound(source)` (`Creaking`) sits inside the
    // protector test. `playHurtSound` (`LivingEntity`) is
    // `makeSound(getHurtSound(source))`, and `getHurtSound` is `CREAKING_SWAY`
    // while `isHeartBound()` (`Creaking`) — always true here,
    // since the `home != null` check above is the heart-bound test. Every
    // `SoundEvents.CREAKING_*` row is `entity.creaking.*`
    // (`SoundEvents`). The old name
    // `minecraft:entity.creaking.hurt` is not a registry entry at all, so it
    // encoded as `VarInt 0` (an inline-event marker) and the client threw
    // "failed to decode packet clientbound/minecraft:sound".
    if !protector {
        return true;
    }
    // `makeSound` → `playSound(sound, 1.0, getVoicePitch())`: the pitch draw
    // advances the creaking's random, and a `Silent:1b` creaking plays nothing.
    crate::mobs::make_sound(server, eid, "minecraft:entity.creaking.sway");
    true
}
