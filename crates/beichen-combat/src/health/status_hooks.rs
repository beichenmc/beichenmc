#[allow(unused_imports)]
use bytes::Bytes;
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
#[allow(unused_imports)]
use mc_nbt::{Compound, Tag};
#[allow(unused_imports)]
use mc_protocol::item::{DataComponent, ItemStack, Slot};
#[allow(unused_imports)]
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
#[allow(unused_imports)]
use mc_protocol::packets::play_clientbound_world as wp;
#[allow(unused_imports)]
use mc_protocol::{Encode, Identifier};
#[allow(unused_imports)]
use mc_rules::attributes::{self, AttributeMap, EquipmentSlot};
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput, HurtResult};
#[allow(unused_imports)]
use mc_rules::durability;
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, MobEffectInstance, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant::Rand;
#[allow(unused_imports)]
use mc_rules::food::{self, FoodData, FoodTickAction, FoodTickCtx};

#[allow(unused_imports)]
use beichen_player::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::store::EntData;
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::gamerules;

#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::CombatOps as _;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// Death and hurt hooks of the Oozing, Weaving and Infested effects
// (`OozingMobEffect`, `WeavingMobEffect`, `InfestedMobEffect`). Entities without
// these effects pay one map lookup on the hurt path and nothing per tick.
// ---------------------------------------------------------------------------

/// Entity id of a living player or mob's feet and its level (`Entity.getX/getY/getZ`, the feet
/// position; a mob's store keeps the physics centre, so the feet sit half a height below it).
pub(super) fn feet_and_level(server: &ServerState, eid: i32) -> Option<(Vec3, beichen_state::level::LevelId)> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some((p.pos, server.player_level(eid)));
    }
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let (_, h) = mob.dims();
    Some((Vec3::new(e.pos.x, e.pos.y - f64::from(h) / 2.0, e.pos.z), server.entity_level(eid)))
}

/// `Entity.getBoundingBox()` of a living player or mob.
pub(super) fn living_box(server: &ServerState, eid: i32) -> Option<Aabb> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(player_hitbox(p.pos));
    }
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let (w, h) = mob.dims();
    let (hw, hh) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    Some(Aabb::new(e.pos.x - hw, e.pos.y - hh, e.pos.z - hw, e.pos.x + hw, e.pos.y + hh, e.pos.z + hw))
}

/// `Entity.getBbHeight()`, `getXRot()` and `getYRot()` of a living player or mob.
pub(super) fn height_and_rotation(server: &ServerState, eid: i32) -> Option<(f32, f32, f32)> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some((1.8, p.x_rot, p.y_rot));
    }
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    Some((mob.dims().1, e.x_rot, e.y_rot))
}

/// `Entity.calculateViewVector(xRot, yRot)` (`Entity`), the look direction.
pub(super) fn look_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    let real_x = x_rot * 0.017453292;
    let real_y = -y_rot * 0.017453292;
    let (y_sin, y_cos) = (mc_rules::mth::sin(f64::from(real_y)), mc_rules::mth::cos(f64::from(real_y)));
    let (x_sin, x_cos) = (mc_rules::mth::sin(f64::from(real_x)), mc_rules::mth::cos(f64::from(real_x)));
    Vec3::new(f64::from(y_sin * x_cos), f64::from(-x_sin), f64::from(y_cos * x_cos))
}

/// `RandomSource.nextInt(bound)` on the entity's own random stream (`Entity.random`; players
/// keep theirs too). An entity without a stream draws 0.
pub(super) fn entity_draw_int(server: &mut ServerState, eid: i32, bound: i32) -> i32 {
    server.entity_random(eid).map(|r| r.next_int(bound)).unwrap_or(0)
}

/// `RandomSource.nextFloat()` on the entity's own random stream.
pub(super) fn entity_draw_f32(server: &mut ServerState, eid: i32) -> f32 {
    server.entity_random(eid).map(|r| r.next_f32()).unwrap_or(1.0)
}

/// Whether a living player or mob carries the effect `name`. The effect id is only resolved when the
/// entity has any active effect.
pub(super) fn has_active_effect(server: &ServerState, eid: i32, name: &str) -> bool {
    if let Some(p) = server.players().players.get(&eid) {
        return !p.effects.is_empty() && p.effects.contains_key(&effect_id(name));
    }
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => !m.living.effects.is_empty() && m.living.effects.contains_key(&effect_id(name)),
        _ => false,
    }
}

/// The ids of every active effect (`LivingEntity.getActiveEffects`); no allocation when there are none.
pub(super) fn active_effect_ids(server: &ServerState, eid: i32) -> Vec<u16> {
    if let Some(p) = server.players().players.get(&eid) {
        return p.effects.keys().copied().collect();
    }
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.effects.keys().copied().collect(),
        _ => Vec::new(),
    }
}

pub(super) fn clear_active_effects(server: &mut ServerState, eid: i32) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.effects.clear();
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.effects.clear();
        }
    }
}

/// `LivingEntity.triggerOnDeathMobEffects` (`LivingEntity`): every active effect is offered
/// the removal, then the effects are cleared. Called where vanilla removes a living entity with `KILLED`
/// (`LivingEntity.remove`): a mob's death-tick removal (`tickDeath`) and a
/// player's respawn (`PlayerList.respawn` → `removePlayerImmediately`, `PlayerList`).
pub fn trigger_on_death_mob_effects(server: &mut ServerState, eid: i32) {
    for id in active_effect_ids(server, eid) {
        match effects::MobEffect::from_id(id).map(|e| e.name) {
            Some("minecraft:oozing") => oozing_on_mob_removed(server, eid),
            Some("minecraft:weaving") => weaving_on_mob_removed(server, eid),
            Some("minecraft:wind_charged") => wind_charged_on_mob_removed(server, eid),
            _ => {}
        }
    }
    clear_active_effects(server, eid);
}

/// `WindChargedMobEffect.onMobRemoved` (`WindChargedMobEffect`):
/// emit a wind burst (`radius = 3.0 + rand * 2.0`, `TRIGGER`) at the entity's
/// center when it dies with the Wind Charged effect.
pub(super) fn wind_charged_on_mob_removed(server: &mut ServerState, eid: i32) {
    let target = if let Some(p) = server.players().players.get(&eid) {
        Some((p.level, Vec3::new(p.pos.x, p.pos.y + 0.9, p.pos.z)))
    } else {
        server.entity_of(eid).map(|e| (e.level, e.pos))
    };
    let Some((level, pos)) = target else { return };
    let radius = {
        let mut rng = server.game_rng();
        mc_rules::projectile::wind_charged_burst_power(&mut rng)
    };
    server.wind_charged_burst(level, pos, eid, radius);
}

/// `LivingEntity.hurtServer`'s success tail (`LivingEntity`): every active effect's
/// `onMobHurt`. Only the Infested effect hooks it.
pub fn trigger_on_mob_hurt(server: &mut ServerState, eid: i32) {
    if has_active_effect(server, eid, "minecraft:infested") {
        infested_on_mob_hurt(server, eid);
    }
}

/// `OozingMobEffect.numberOfSlimesToSpawn` (`OozingMobEffect`): no cap when cramming is
/// off (`maxEntityCramming < 1`); otherwise `Mth.clamp(0, max - nearby, requested)`.
pub(super) fn oozing_slimes_to_spawn(max_cramming: i64, nearby: i32, requested: i32) -> i32 {
    if max_cramming < 1 {
        requested
    } else {
        ((max_cramming - i64::from(nearby)).max(0) as i32).min(requested)
    }
}

/// `NearbySlimes.closeTo(mob)` (`OozingMobEffect`): slimes of exactly the slime type
/// (`EntityTypes.SLIME`, not magma cubes) whose box meets the mob's box inflated by 2, up to `max`.
pub(super) fn nearby_slime_count(server: &ServerState, eid: i32, level: beichen_state::level::LevelId, max: i32) -> i32 {
    let Some(me) = living_box(server, eid) else { return 0 };
    let search = Aabb::new(
        me.min_x - 2.0,
        me.min_y - 2.0,
        me.min_z - 2.0,
        me.max_x + 2.0,
        me.max_y + 2.0,
        me.max_z + 2.0,
    );
    let mut count = 0;
    for e in server.level(level).entities.iter() {
        if e.removed || e.eid == eid || e.kind.type_name() != "minecraft:slime" {
            continue;
        }
        if living_box(server, e.eid).is_some_and(|b| b.intersects(&search)) {
            count += 1;
            if count >= max {
                break;
            }
        }
    }
    count
}

/// `OozingMobEffect.onMobRemoved` (`OozingMobEffect`) for `KILLED`: `spawnedCount` is the
/// constant 2 (no draw), capped by `numberOfSlimesToSpawn`; each slime spawns at the mob's feet + 0.5 with
/// a level-random yaw and size 2 (`spawnSlimeOffspring`).
pub(super) fn oozing_on_mob_removed(server: &mut ServerState, eid: i32) {
    const REQUESTED: i32 = 2;
    let Some((feet, level)) = feet_and_level(server, eid) else { return };
    let max_cramming = beichen_world::gamerules::get_int(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MAX_ENTITY_CRAMMING,
    );
    let nearby = if max_cramming < 1 {
        0
    } else {
        nearby_slime_count(server, eid, level, max_cramming.min(i64::from(i32::MAX)) as i32)
    };
    let count = oozing_slimes_to_spawn(max_cramming, nearby, REQUESTED);
    for _ in 0..count {
        let yaw = server.level_mut(level).world_ticks.random.next_float() * 360.0;
        let spawn = Vec3::new(feet.x, feet.y + 0.5, feet.z);
        let Some(slime) = server.spawn_mob_inner(
            level,
            &Compound::new(),
            "minecraft:slime",
            spawn,
            yaw,
            false,
            "oozing",
            false,
        ) else {
            continue;
        };
        // `slime.setSize(2, true)` (`OozingMobEffect`).
        server.slime_set_size(slime, 2);
    }
}

/// `WeavingMobEffect.onMobRemoved` (`WeavingMobEffect`) for `KILLED`: a player victim, or any
/// victim while `mob_griefing` is on, leaves cobwebs around its block position.
pub(super) fn weaving_on_mob_removed(server: &mut ServerState, eid: i32) {
    let griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    if !server.players().players.contains_key(&eid) && !griefing {
        return;
    }
    let Some((feet, level)) = feet_and_level(server, eid) else { return };
    // `mob.blockPosition()`: the feet's block.
    let pos = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    spawn_cobwebs_randomly_around(server, eid, level, pos);
}

/// `WeavingMobEffect.spawnCobwebsRandomlyAround` (`WeavingMobEffect`): `Mth.randomBetweenInclusive(2, 3)`
/// cobwebs go to the first free cells drawn by `BlockPos.randomInCube(random, 15, pos, 1)`: a replaceable cell
/// with a sturdy top face below it. Every draw comes off the victim's own stream, in the vanilla order (x, y, z).
pub(super) fn spawn_cobwebs_randomly_around(
    server: &mut ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
) {
    const DRAWS: i32 = 15;
    let cobweb_count = 2 + entity_draw_int(server, eid, 2);
    let mut chosen: Vec<BlockPos> = Vec::new();
    for _ in 0..DRAWS {
        let x = pos.x - 1 + entity_draw_int(server, eid, 3);
        let y = pos.y - 1 + entity_draw_int(server, eid, 3);
        let z = pos.z - 1 + entity_draw_int(server, eid, 3);
        let cell = BlockPos::new(x, y, z);
        let below = BlockPos::new(x, y - 1, z);
        let free = server.get_block(level, cell).physics().replaceable;
        let sturdy = server
            .get_block(level, below)
            .is_face_sturdy(beichen_world::blocks::dir::UP);
        if !chosen.contains(&cell) && free && sturdy {
            chosen.push(cell);
            if chosen.len() as i32 >= cobweb_count {
                break;
            }
        }
    }
    let Some(cobweb) = mc_data::block::Block::from_name("minecraft:cobweb").map(|b| b.default_state())
    else {
        return;
    };
    for cell in chosen {
        // `level.setBlockAndUpdate(pos, COBWEB)` and `levelEvent(3018, pos, 0)`.
        server.set_block(level, cell, cobweb, 3);
        server.broadcast_level_event_at(level, 3018, cell, 0);
    }
}

/// `InfestedMobEffect.onMobHurt` (`InfestedMobEffect`): with `nextFloat() <= 0.1F` on the
/// victim's stream, `randomBetweenInclusive(1, 2)` silverfish spawn at the centre height.
pub(super) fn infested_on_mob_hurt(server: &mut ServerState, eid: i32) {
    const CHANCE: f32 = 0.1;
    if entity_draw_f32(server, eid) > CHANCE {
        return;
    }
    let count = 1 + entity_draw_int(server, eid, 2);
    for _ in 0..count {
        spawn_silverfish(server, eid);
    }
}

/// `InfestedMobEffect.spawnSilverfish` (`InfestedMobEffect`): a silverfish at `(x, y + h/2, z)`
/// with a level-random yaw, and the velocity `lookAngle * 0.3 * (1, 1.5, 1)` rotated about Y by a victim-random
/// angle in `[-π/2, π/2)` (`Mth.randomBetween`, `Vector3f.rotateY`).
pub(super) fn spawn_silverfish(server: &mut ServerState, eid: i32) {
    let Some((feet, level)) = feet_and_level(server, eid) else { return };
    let Some((height, x_rot, y_rot)) = height_and_rotation(server, eid) else { return };
    const HALF_PI: f32 = 1.5707964;
    // `Mth.randomBetween(random, -π/2, π/2)` = `nextFloat() * (max - min) + min`.
    let random_angle = entity_draw_f32(server, eid) * (HALF_PI - -HALF_PI) + -HALF_PI;
    let look = look_vector(x_rot, y_rot);
    let (x, y, z) = (look.x * 0.3, look.y * 0.3 * 1.5, look.z * 0.3);
    let (sin, cos) = (f64::from(random_angle).sin(), f64::from(random_angle).cos());
    let velocity = Vec3::new(x * cos + z * sin, y, z * cos - x * sin);
    let yaw = server.level_mut(level).world_ticks.random.next_float() * 360.0;
    let spawn = Vec3::new(feet.x, feet.y + f64::from(height) / 2.0, feet.z);
    let Some(silverfish) = server.spawn_mob_inner(
        level,
        &Compound::new(),
        "minecraft:silverfish",
        spawn,
        yaw,
        false,
        "infested",
        false,
    ) else {
        return;
    };
    if let Some(e) = server.entity_of_mut(silverfish) {
        e.vel = velocity;
    }
    // `silverfish.playSound(SoundEvents.SILVERFISH_HURT)`: a hostile source, volume and pitch 1.
    server.broadcast_sound(level, "minecraft:entity.silverfish.hurt", spawn, SoundSource::Hostile, 1.0, 1.0);
}

