//! Conduit host — `ConduitBlockEntity.serverTick` (`ConduitBlockEntity`).
//! The stored state (the frame count, the activation flag, the target eid)
//! lives in `beichen_world::conduit`. This module owns the parts that touch
//! players, mobs and sounds:
//!
//! - `tick` — the 40-tick activation scan + the 80-tick and randomised
//!   ambient sounds.
//! - `apply_effects` — `applyEffects`.
//! - `update_and_attack_target` — `updateAndAttackTarget`/`updateDestroyTarget`
//!   /`selectNewTarget`: the hostile pick and the 4-point magic hit.

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_rules::effects::{MobEffect, MobEffectInstance};

use beichen_player::entity::store::{mob_type_name, EntData};
use crate::entities::{block_pos_of, broadcast_sound};
use beichen_combat::health;
use beichen_state::level::LevelId;
use beichen_world::access::LevelAccess;
use beichen_world::conduit::{self, Conduit, KILL_RANGE, MIN_ACTIVE_SIZE, MIN_KILL_SIZE};
use beichen_state::misc_state::SoundSource;

/// `SoundEvents.CONDUIT_*` (`SoundEvents`).
const SOUND_ACTIVATE: &str = "minecraft:block.conduit.activate";
const SOUND_DEACTIVATE: &str = "minecraft:block.conduit.deactivate";
const SOUND_AMBIENT: &str = "minecraft:block.conduit.ambient";
const SOUND_AMBIENT_SHORT: &str = "minecraft:block.conduit.ambient.short";
const SOUND_ATTACK_TARGET: &str = "minecraft:block.conduit.attack.target";

/// `Level.playSound(null, pos, event, SoundSource.BLOCKS, 1, 1)` at the block
/// centre (`Level`).
fn play_sound(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, name: &str) {
    broadcast_sound(
        server,
        level,
        name,
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks, // `SoundSource.BLOCKS`
        1.0,
        1.0,
    );
}

/// `BlockPos.closerThan(Vec3i, double)` (`Vec3i`): strict
/// squared distance against `range²`.
fn closer_than(a: BlockPos, b: BlockPos, range: f64) -> bool {
    let (dx, dy, dz) = ((a.x - b.x) as f64, (a.y - b.y) as f64, (a.z - b.z) as f64);
    dx * dx + dy * dy + dz * dz < range * range
}

/// `Level.getEntitiesOfClass`'s default selector excludes spectators
/// (`EntityGetter`, `NO_SPECTATORS`); creative players stay in.
fn is_applicable_player(server: &beichen_state::ServerState, pid: i32, level: LevelId) -> bool {
    server
        .players().players
        .get(&pid)
        .is_some_and(|p| p.level == level && p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
}

/// `Entity.isInWaterOrRain` for a player: water in the feet cells, or rain
/// at a sky-visible feet block (the same read-off the mob path uses). Also
/// gates the riptide `use`/release (`TridentItem`).
pub fn player_in_water_or_rain(server: &beichen_state::ServerState, pid: i32) -> bool {
    let Some(p) = server.players().players.get(&pid) else { return false };
    beichen_state::entity_util::player_in_water_or_rain_in(
        &server.level(p.level).world,
        server.core().weather_rain,
        p.pos,
    )
}

/// `Level.getEntitiesOfClass(Player.class, bb)` + `applyEffects`
/// (`ConduitBlockEntity`): every non-spectator player whose hitbox
/// meets the `effectRange` box and who is within `effectRange` of the conduit
/// while in water or rain gets `conduit_power` for 260 ticks at amplifier 0.
fn apply_effects(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, active_size: usize) {
    // `activeSize / 7 * 16` (int division).
    let effect_range = (active_size / 7 * 16) as i32;
    let range = effect_range as f64;
    // `AABB(x, y, z, x+1, y+1, z+1).inflate(effectRange).expandTowards(0, getHeight, 0)`.
    let height = {
        let ctx = server.level_ctx(level);
        // `Level.getHeight()` is the dimension height (`LevelHeightAccessor`).
        (ctx.max_y() - ctx.min_y()) as f64
    };
    let (x, y, z) = (pos.x as f64, pos.y as f64, pos.z as f64);
    let bb = Aabb::new(
        x - range,
        y - range,
        z - range,
        x + 1.0 + range,
        y + 1.0 + range + height,
        z + 1.0 + range,
    );
    let victims: Vec<i32> = server
        .players().players
        .iter()
        .filter(|(pid, _)| is_applicable_player(server, **pid, level))
        .filter(|(_, p)| bb.intersects(&health::player_hitbox(p.pos)))
        .map(|(pid, _)| *pid)
        .collect();
    for pid in victims {
        let Some(p) = server.players().players.get(&pid) else { continue };
        if !closer_than(pos, block_pos_of(p.pos), range) || !player_in_water_or_rain(server, pid) {
            continue;
        }
        // `new MobEffectInstance(CONDUIT_POWER, 260, 0, true, true)` — ambient,
        // visible, and the icon follows visibility.
        if let Some(effect) = MobEffect::from_name("minecraft:conduit_power") {
            let inst = MobEffectInstance::with_details(effect, 260, 0, true, true, true);
            health::apply_effect(server, pid, inst);
        }
    }
}

/// The `Enemy` mob the conduit may hunt: alive, in the level, and standing in
/// water or rain. Returns `None` for a missing or dead entity.
fn living_mob_at(server: &beichen_state::ServerState, level: LevelId, eid: i32) -> Option<&beichen_player::entity::store::NonPlayerEntity> {
    let e = server.level(level).entities.get(eid)?;
    if e.removed {
        return None;
    }
    match &e.data {
        EntData::Mob(mob) if !mob.living.is_dead_or_dying() => Some(e),
        _ => None,
    }
}

/// `ConduitBlockEntity.updateDestroyTarget`: with too few frame
/// blocks there is no target; a missing target picks a new one; otherwise the
/// current target is kept while alive and within `KILL_RANGE` of the block.
fn update_destroy_target(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, target: Option<i32>, hunting: bool) -> Option<i32> {
    if !hunting {
        return None;
    }
    match target {
        None => select_new_target(server, level, pos),
        Some(eid) => {
            let e = living_mob_at(server, level, eid)?;
            if closer_than(pos, block_pos_of(e.pos), KILL_RANGE) {
                Some(eid)
            } else {
                None
            }
        }
    }
}

/// `ConduitBlockEntity.selectNewTarget`: the `Enemy` living
/// entities in `AABB(pos).inflate(8)` that are in water or rain, one picked
/// with `Util.getRandom` (`nextInt(size)`).
fn select_new_target(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<i32> {
    // `new AABB(worldPosition).inflate(8.0)`.
    let bb = Aabb::new(
        pos.x as f64 - KILL_RANGE,
        pos.y as f64 - KILL_RANGE,
        pos.z as f64 - KILL_RANGE,
        pos.x as f64 + 1.0 + KILL_RANGE,
        pos.y as f64 + 1.0 + KILL_RANGE,
        pos.z as f64 + 1.0 + KILL_RANGE,
    );
    let nearby = server.level_mut(level).entities.nearby_entity_eids_in_order(bb);
    let mut candidates: Vec<i32> = Vec::new();
    for eid in nearby {
        let Some(e) = server.level(level).entities.get(eid) else {
            continue;
        };
        if e.removed {
            continue;
        }
        let EntData::Mob(mob) = &e.data else { continue };
        if !mc_data::entity::is_enemy(mob_type_name(mob.type_id())) {
            continue;
        }
        if !bb.intersects(&crate::vehicle::entity_aabb_of(e.kind, e.pos)) {
            continue;
        }
        if server.mob_in_water_or_rain(e.eid) {
            candidates.push(e.eid);
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let idx = server.level_ctx(level).game_rng().next_int(candidates.len() as i32) as usize;
    Some(candidates[idx])
}

/// `ConduitBlockEntity.updateAndAttackTarget`: re-pick or keep
/// the target, play `CONDUIT_ATTACK_TARGET` at the target and hit it for 4
/// magic damage (`damageSources().magic()`), then sync the BE when the
/// target changed (`level.sendBlockUpdated(..., 2)`).
fn update_and_attack_target(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, hunting: bool) {
    let old = server.level(level).world.conduit(pos).and_then(|c| c.destroy_target);
    let new = update_destroy_target(server, level, pos, old, hunting);
    if let Some(eid) = new {
        if let Some(target) = living_mob_at(server, level, eid) {
            let at = target.pos;
            broadcast_sound(server, level, SOUND_ATTACK_TARGET, at, SoundSource::Blocks, 1.0, 1.0);
            let src = health::mk_simple_source("minecraft:magic");
            server.hurt_mob(eid, &src, 4.0, None);
        }
    }
    if new != old {
        if let Some(c) = server.level_mut(level).world.conduit_mut(pos) {
            c.destroy_target = new;
        }
        let uuid = new.and_then(|eid| server.level(level).entities.get(eid)).map(|e| e.uuid);
        crate::blocks::broadcast_block_entity(server, level, pos, Conduit::to_client_nbt(pos, uuid));
    }
}

/// `Level.tickBlockEntities` for conduits (`ConduitBlockEntity.serverTick`,
/// ). Every conduit is visited by index, so the effect and attack
/// paths can borrow the whole server between steps.
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `ServerLevel.tick`'s `emptyTime < 300` gate, as the other BE hosts.
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let game_time = server.worlds().levels[i].world_ticks.game_time();
        let n = server.worlds().levels[i].world.conduits.len();
        for j in 0..n {
            let pos = match server.worlds().levels[i].world.conduits.get(j) {
                Some((p, _)) => *p,
                None => break,
            };
            if !server.worlds().levels[i].world.should_tick_block_entity_at(pos) {
                continue;
            }
            if server.worlds().levels[i].world.block_state(pos).block().name() != "minecraft:conduit" {
                continue;
            }
            if game_time % 40 == 0 {
                let count = {
                    let ctx = server.level_ctx(id);
                    conduit::frame_count(&ctx, pos)
                };
                let active = count >= MIN_ACTIVE_SIZE;
                let was_active = {
                    let w = &server.worlds().levels[i].world;
                    w.conduits
                        .get(j)
                        .filter(|(p, _)| *p == pos)
                        .map(|(_, c)| c)
                        .or_else(|| w.conduit(pos))
                        .is_some_and(|c| c.is_active)
                };
                if active != was_active {
                    play_sound(server, id, pos, if active { SOUND_ACTIVATE } else { SOUND_DEACTIVATE });
                }
                {
                    let w = &mut server.worlds_mut().levels[i].world;
                    if let Some((_, c)) = w.conduits.get_mut(j).filter(|(p, _)| *p == pos) {
                        c.is_active = active;
                    } else if let Some(c) = w.conduit_mut(pos) {
                        c.is_active = active;
                    }
                }
                if active {
                    apply_effects(server, id, pos, count);
                    update_and_attack_target(server, id, pos, count >= MIN_KILL_SIZE);
                }
            }
            let (is_active, next) = {
                let w = &server.worlds().levels[i].world;
                w.conduits
                    .get(j)
                    .filter(|(p, _)| *p == pos)
                    .map(|(_, c)| (c.is_active, c.next_ambient_sound_activation))
                    .or_else(|| w.conduit(pos).map(|c| (c.is_active, c.next_ambient_sound_activation)))
                    .unwrap_or((false, 0))
            };
            if !is_active {
                continue;
            }
            if game_time % 80 == 0 {
                play_sound(server, id, pos, SOUND_AMBIENT);
            }
            if game_time > next {
                let roll = server.level_ctx(id).game_rng().next_int(40) as i64;
                {
                    let w = &mut server.worlds_mut().levels[i].world;
                    if let Some((_, c)) = w.conduits.get_mut(j).filter(|(p, _)| *p == pos) {
                        c.next_ambient_sound_activation = game_time + 60 + roll;
                    } else if let Some(c) = w.conduit_mut(pos) {
                        c.next_ambient_sound_activation = game_time + 60 + roll;
                    }
                }
                play_sound(server, id, pos, SOUND_AMBIENT_SHORT);
            }
        }
    }
}
