//! `CreakingHeartBlockEntity.serverTick` (`world/level/block/entity/
//! CreakingHeartBlockEntity`) — the host driver.
//!
//! The data, the block-state machine and the resin spread live in
//! `beichen_world::creaking_heart`; this module adds what needs entities,
//! sounds and level events:
//!
//! * the `ticker` cadence (`nextInt(5) + 20`) and the block-state write
//!   bailing out at UPROOTED,
//! * the protector spawn (`spawnProtector`): `SpawnUtil
//!   .trySpawnMob(CREAKING, SPAWNER, level, pos, 5, 16, 8,
//!   ON_TOP_OF_COLLIDER_NO_LEAVES, true)` then `setTransient(pos)`,
//!   `ENTITY_PLACE` and entity event 60,
//! * the protector loss rules: the day (unless persistence is
//!   required), distance > 34, or a 30-tick unresolved link,
//! * the 100-tick hurt emitter,
//! * `removeProtector` and `creakingHurt`, which
//!   the creaking's hurt path calls.

use beichen_world::blocks::prop;
use beichen_world::creaking_heart::{
    self as ch, CreakingHeart, CreakingHeartState, ATTEMPTS_PER_SPAWN, SPAWN_RANGE_XZ,
    SPAWN_RANGE_Y, TICKS_GRACE_PERIOD, UPDATE_TICKS, UPDATE_TICKS_VARIANCE,
};
use mc_data::math::{BlockPos, Vec3};
use mc_rules::damage::DamageSource;

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `Level.tickBlockEntities` for creaking hearts (`CreakingHeartBlock
/// .getTicker`, `CreakingHeartBlock`: no ticker at UPROOTED).
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        if !server.worlds().levels[i].entities_tick()
            || server.worlds().levels[i].world.creaking_hearts.is_empty()
        {
            continue;
        }
        let time_of_day = server.worlds().levels[i].world.level_dat.time_of_day;
        let active = ch::creaking_active_at(time_of_day);
        let mut list = std::mem::take(&mut server.worlds_mut().levels[i].world.creaking_hearts);
        list.retain_mut(|(pos, heart)| {
            if !server.level(id).world.should_tick_block_entity_at(*pos) {
                return true;
            }
            let state = server.level(id).world.block_state(*pos);
            if state.block().name() != "minecraft:creaking_heart" {
                return false;
            }
            // `getTicker` returns null at UPROOTED; the delay-1 tick the
            // block's `updateShape`/`getStateForPlacement` schedules is what
            // wakes it (`CreakingHeartBlock`). The driver runs
            // that same state update here so a heart whose neighbour changed
            // while its chunk was not ticking still wakes.
            if ch::state_of(state) == CreakingHeartState::Uprooted {
                let mut ctx = server.level_ctx(id);
                let next = ch::update_state(&mut ctx, *pos, state, active);
                drop(ctx);
                if next != state {
                    server.set_block(id, *pos, next, beichen_world::update::flags::UPDATE_ALL);
                }
                return true;
            }
            server_tick(server, id, *pos, state, heart, active);
            true
        });
        server.worlds_mut().levels[i].world.creaking_hearts = list;
    }
}

/// `CreakingHeartBlockEntity.serverTick`.
fn server_tick(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    heart: &mut CreakingHeart,
    creaking_active: bool,
) {
    heart.ticks_existed += 1;
    tick_emitter(server, level, pos, heart);
    // `if (entity.ticker-- < 0)`: the body runs when the stored value is
    // negative; the next value is `nextInt(5) + 20`.
    let due = heart.ticker < 0;
    heart.ticker -= 1;
    if !due {
        return;
    }
    let mut random = server.level(level).world_ticks.random;
    heart.ticker = random.next_int_bound(UPDATE_TICKS_VARIANCE) + UPDATE_TICKS;
    server.level_mut(level).world_ticks.random = random;

    let protector = protector_pos(server, level, heart);
    let updated = {
        let mut ctx = server.level_ctx(level);
        ch::update_creaking_state(&mut ctx, pos, state, protector.is_some(), creaking_active)
    };
    if updated != state {
        server.set_block(level, pos, updated, beichen_world::update::flags::UPDATE_ALL);
        if ch::state_of(updated) == CreakingHeartState::Uprooted {
            return;
        }
    }
    if heart.creaking.is_none() {
        try_spawn_protector(server, level, pos, updated, heart);
    } else if let Some(p) = protector {
        let persistence = server
            .entity_of(protector_eid(server, level, heart))
            .and_then(|e| match &e.data {
                EntData::Mob(mob) => Some(mob.persistence_required),
                _ => None,
            })
            .unwrap_or(false);
        if ((!creaking_active && !persistence)
            || heart.distance_to_creaking(pos, p) > ch::DISTANCE_CREAKING_TOO_FAR)
            && remove_protector(server, level, heart)
        {
            server
                .level_mut(level)
                .world
                .persist_creaking_heart(pos, heart);
            return;
        }
    } else if heart.ticks_existed >= TICKS_GRACE_PERIOD {
        // `getCreakingProtector`'s grace window.
        heart.clear_creaking();
    }
    server
        .level_mut(level)
        .world
        .persist_creaking_heart(pos, heart);
}

/// `serverTick`'s emitter arm.
fn tick_emitter(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, heart: &mut CreakingHeart) {
    if heart.emitter <= 0 {
        return;
    }
    if heart.emitter % 10 == 0 && heart.emitter_target.is_some() {
        if let Some(center) = protector_pos(server, level, heart) {
            heart.emitter_target = Some(center);
        }
        if let Some(target) = heart.emitter_target {
            // `heartPosition.subtract(emitterTarget).scale(progress)
            // .add(emitterTarget)` with `progress = 0.2 + 0.8*(100-emitter)/100`
            // .
            let heart_pos =
                Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
            let progress =
                0.2 + 0.8 * (ch::HURT_CALL_TOTAL_TICKS - heart.emitter) as f64 / 100.0;
            let sound = Vec3::new(
                (heart_pos.x - target.x) * progress + target.x,
                (heart_pos.y - target.y) * progress + target.y,
                (heart_pos.z - target.z) * progress + target.z,
            );
            let volume = heart.emitter as f32 / 2.0 / 100.0 + 0.5;
            crate::entities::broadcast_sound(
                server,
                level,
                "minecraft:block.creaking_heart.hurt",
                sound,
                SoundSource::Blocks,
                volume,
                1.0,
            );
        }
    }
    heart.emitter -= 1;
}

/// The eid the stored UUID resolves to in the heart's own level (`ServerLevel.getEntity(uuid)`).
fn protector_eid(server: &beichen_state::ServerState, level: LevelId, heart: &CreakingHeart) -> i32 {
    protector_eid_in_level(server.level(level), heart)
}

fn protector_eid_in_level(level: &beichen_state::level::Level, heart: &CreakingHeart) -> i32 {
    let Some(uuid) = heart.creaking else { return 0 };
    level
        .entities
        .iter()
        .find(|e| {
            e.uuid == uuid
                && !e.removed
                && matches!(&e.data, EntData::Mob(mob) if matches!(mob.variant, MobVariant::Creaking { .. }))
        })
        .map_or(0, |e| e.eid)
}

/// `getCreakingProtector()`: the same-level Creaking's centre while live.
fn protector_pos(server: &beichen_state::ServerState, level: LevelId, heart: &CreakingHeart) -> Option<Vec3> {
    let eid = protector_eid(server, level, heart);
    if eid == 0 {
        return None;
    }
    server.level(level).entities.get(eid).map(|e| e.pos)
}

/// `spawnProtector`.
fn try_spawn_protector(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    heart: &mut CreakingHeart,
) {
    // `if (serverLevel.isSpawningMonsters() && difficulty != PEACEFUL)`.
    if ch::state_of(state) != CreakingHeartState::Awake
        || !beichen_world::gamerules::get_bool(&server.core().gamerules, "spawn_mobs")
        || crate::spawning::difficulty_is_peaceful(server)
    {
        return;
    }
    // `level.getNearestPlayer(x, y, z, 32.0, false)`.
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let near_player = server.players().players.values().any(|p| {
        if p.dead || p.level != level {
            return false;
        }
        let dx = p.pos.x - center.x;
        let dy = p.pos.y - center.y;
        let dz = p.pos.z - center.z;
        dx * dx + dy * dy + dz * dz <= ch::PLAYER_DETECTION_RANGE * ch::PLAYER_DETECTION_RANGE
    });
    if !near_player {
        return;
    }
    let Some(feet) = spawn_util_position(server, level, pos) else {
        return;
    };
    let Some(eid) = crate::mobs::spawn_mob_with_reason(
        server,
        level,
        "minecraft:creaking",
        feet,
        "spawner",
    ) else {
        return;
    };
    // `SpawnUtil.trySpawnMob`: `level
    // .addFreshEntityWithPassengers(mob); mob.playAmbientSound()`. A fresh
    // creaking is not active, so `getAmbientSound` is `CREAKING_AMBIENT`
    // (`Creaking`) and `Mob.playAmbientSound` (`Mob`)
    // is `makeSound`: its two `getVoicePitch` draws come BEFORE
    // `serverTick`'s `CREAKING_SPAWN` draw (`CreakingHeartBlockEntity`).
    super::mobs::ambient::play_ambient_sound(server, eid);
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Creaking { home_pos, .. } = &mut mob.variant {
                *home_pos = Some(pos);
            }
        }
    }
    // `level.gameEvent(spawnedCreaking, ENTITY_PLACE, position())` +
    // `broadcastEntityEvent(60)`.
    let at = server.entity_of(eid).map(|e| e.pos).unwrap_or(feet);
    let mut ctx = server.level_ctx(level);
    use beichen_world::LevelAccess as _;
    ctx.game_event(
        beichen_world::game_event::GameEvent::ENTITY_PLACE,
        at,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    drop(ctx);
    crate::entities::broadcast_entity_event(server, eid, 60);
    let uuid = server.entity_of(eid).map(|e| e.uuid).unwrap_or_default();
    heart.set_creaking_uuid(uuid, false);
    // `creaking.makeSound(CREAKING_SPAWN)` (`CreakingHeartBlockEntity`):
    // positional at the creaking, HOSTILE, at its voice pitch, nothing while it
    // is silent — then the heart block's own sound at the block centre
    // .
    super::mobs::make_sound(server, eid, "minecraft:entity.creaking.spawn");
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.creaking_heart.spawn",
        center,
        SoundSource::Blocks,
        1.0,
        1.0,
    );
}

/// `SpawnUtil.trySpawnMob`'s search (`SpawnUtil`) with
/// `Strategy.ON_TOP_OF_COLLIDER_NO_LEAVES`.
fn spawn_util_position(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<Vec3> {
    let type_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:creaking")?
        as u16;
    let mut random = server.level(level).world_ticks.random;
    let mut out = None;
    'attempts: for _ in 0..ATTEMPTS_PER_SPAWN {
        let dx = random.next_int_bound(SPAWN_RANGE_XZ * 2 + 1) - SPAWN_RANGE_XZ;
        let dz = random.next_int_bound(SPAWN_RANGE_XZ * 2 + 1) - SPAWN_RANGE_XZ;
        let mut y = pos.y + SPAWN_RANGE_Y;
        let mut above = server
            .level(level)
            .world
            .block_state(BlockPos::new(pos.x + dx, y, pos.z + dz));
        let mut found = None;
        for _ in 0..=SPAWN_RANGE_Y * 2 {
            y -= 1;
            let current = server
                .level(level)
                .world
                .block_state(BlockPos::new(pos.x + dx, y, pos.z + dz));
            if on_top_of_collider_no_leaves(current, above) {
                found = Some(y + 1);
                break;
            }
            above = current;
        }
        let Some(feet_y) = found else { continue };
        let feet = Vec3::new(
            pos.x as f64 + dx as f64 + 0.5,
            feet_y as f64,
            pos.z as f64 + dz as f64 + 0.5,
        );
        // `level.noCollision(entityType.getSpawnAABB(...))`.
        if !crate::spawning::no_collision(
            server,
            level,
            crate::spawning::spawn_aabb(type_id, feet.x, feet.y, feet.z),
        ) {
            continue 'attempts;
        }
        out = Some(feet);
        break;
    }
    server.level_mut(level).world_ticks.random = random;
    out
}

/// `SpawnUtil.Strategy.ON_TOP_OF_COLLIDER_NO_LEAVES` (`SpawnUtil`):
/// the cell above has no collision, the cell itself is not leaves, and its
/// UP face is full.
fn on_top_of_collider_no_leaves(
    state: mc_data::block::BlockState,
    above: mc_data::block::BlockState,
) -> bool {
    above.collision_shape().is_empty()
        && !state.block().is_in_tag("minecraft:leaves")
        && state.is_face_sturdy(beichen_world::blocks::dir::UP)
}

/// `setTransient(pos)` (`Creaking`) + `Entity.discard()`:
/// `Creaking.tearDown` plays the death sound and discards.
/// `removeProtector(null)` (`CreakingHeartBlockEntity`) reaches it
/// through `tearDown`; the last statement there is
/// `makeSound(getDeathSound())` (`Creaking`), i.e. `playSound(sound,
/// getSoundVolume(), getVoicePitch())` (`LivingEntity`,
/// ) at `Monster`'s HOSTILE source (`Monster`) and
/// nothing while the entity is silent (`Entity`).
fn remove_protector(server: &mut beichen_state::ServerState, level: LevelId, heart: &mut CreakingHeart) -> bool {
    let eid = protector_eid(server, level, heart);
    if eid != 0 {
        // `removeProtector(null)` → `creaking.tearDown()` (`CreakingHeartBlockEntity`,
        // `Creaking`): the 100 pale-oak + 10 heart `block_crumble` bursts, then the death
        // sound, then `remove(DISCARDED)`. The daytime/out-of-range arm above must emit the same
        // particles as the block-removal arm (`pre_remove_side_effects`), so both go through `tear_down`
        // and its queued flush (`Level::creaking_teardowns`).
        let mut ctx = server.level_ctx(level);
        tear_down(&mut ctx, eid);
    }
    heart.clear_creaking();
    heart.emitter = 0;
    heart.emitter_target = None;
    eid != 0
}

/// `CreakingHeartBlockEntity.creakingHurt`: an AWAKE heart
/// spreads 2-3 resin clumps and arms the 100-tick emitter. Reached from the
/// creaking's hurt path (`Creaking.hurtServer` → `isProtector`).
pub fn creaking_hurt(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let Some(mut heart) = server.level(level).world.creaking_heart(pos).cloned() else {
        return;
    };
    if heart.emitter > 0 || heart.creaking.is_none() {
        return;
    }
    let state = ch::state_of(server.level(level).world.block_state(pos));
    let target = protector_pos(server, level, &heart);
    let mut random = server.level(level).world_ticks.random;
    let mut placed = Vec::new();
    if state == CreakingHeartState::Awake {
        let clumps = random.next_int_bound(2) + 2;
        for _ in 0..clumps {
            let mut ctx = server.level_ctx(level);
            if let Some(p) = ch::spread_resin(&mut ctx, pos, &mut random) {
                placed.push(p);
            }
        }
    }
    server.level_mut(level).world_ticks.random = random;
    for p in placed {
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:block.resin.place",
            Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5),
            SoundSource::Blocks,
            1.0,
            1.0,
        );
        let mut ctx = server.level_ctx(level);
        use beichen_world::LevelAccess as _;
        ctx.game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_PLACE,
            p,
            beichen_world::game_event::GameEventCtx::default(),
        );
    }
    heart.emitter = ch::HURT_CALL_TOTAL_TICKS;
    heart.emitter_target = target;
    if let Some(h) = server.level_mut(level).world.creaking_heart_mut(pos) {
        *h = heart.clone();
    }
    server
        .level_mut(level)
        .world
        .persist_creaking_heart(pos, &heart);
}

/// `CreakingHeartBlock.getAnalogOutputSignal` (`CreakingHeartBlock:
/// 181-190`): 0 at UPROOTED, else `computeAnalogOutputSignal`.
pub fn analog_output_signal(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> i32 {
    let state = server.level(level).world.block_state(pos);
    if ch::state_of(state) == CreakingHeartState::Uprooted {
        return 0;
    }
    let Some(heart) = server.level(level).world.creaking_heart(pos) else {
        return 0;
    };
    heart.compute_analog_output_signal(pos, protector_pos(server, level, heart))
}

/// `CreakingHeartBlockEntity`:
/// a write without an attacker tears down the linked protector immediately.
pub fn pre_remove_side_effects(ctx: &mut beichen_gameplay_world::LevelCtx<'_>, pos: BlockPos) {
    if let Some(eid) = linked_protector(ctx.level(), pos) {
        tear_down(ctx, eid);
    }
}

/// `CreakingHeartBlock`:
/// a player break or a destructive explosion kills the protector with the
/// damage source before replacing the block. The later BE hook must not
/// discard the now-dying protector, so clear the link here.
pub fn on_damaged_removal(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    source: &DamageSource<'_>,
    attacker: Option<i32>,
) {
    let Some(heart) = server.level(level).world.creaking_heart(pos) else { return };
    if heart.creaking.is_some()
        && let Some(eid) = linked_protector(server.level(level), pos)
    {
        // `LivingEntity.resolveMobResponsibleForDamage` / `resolvePlayerResponsibleForDamage`
        // (`LivingEntity`), which `Creaking.creakingDeathEffects`'s
        // `blameSourceForDamage` runs (`Creaking`) before `die`.
        // `attacker` is vanilla's `DamageSource.getEntity()` (the causing entity): a
        // player, a living mob, or nothing. `#no_anger` sources leave the memory alone.
        let player = attacker.filter(|id| server.players().players.contains_key(id));
        let responsible_uuid = attacker.filter(|_| !source.is("no_anger")).and_then(|id| {
            server
                .players().players
                .get(&id)
                .map(|p| p.identity.uuid)
                .or_else(|| {
                    server
                        .entity_of(id)
                        .filter(|e| matches!(e.data, EntData::Mob(_)))
                        .map(|e| e.uuid)
                })
        });
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            if let Some(uuid) = responsible_uuid {
                // `setLastHurtByMob` (`LivingEntity`).
                mob.living.last_hurt_by_mob_uuid = Some(uuid);
                mob.living.last_hurt_by_mob_ticks = 0;
            }
            if let Some(player) = player {
                mob.living.last_hurt_by_player = Some((player, 100));
            }
        }
        super::mobs::die(server, eid, source, attacker);
        // `this.makeSound(SoundEvents.CREAKING_TWITCH)` (`Creaking`)
        // runs after `die`: a positional HOSTILE sound at `getVoicePitch()`
        // (`LivingEntity`), nothing while silent
        // (`Entity`).
        super::mobs::make_sound(server, eid, "minecraft:entity.creaking.twitch");
        if let Some(e) = server.entity_of_mut(eid) {
            let old_health = e.meta_value_at(9);
            let old_tearing_down = e.meta_value_at(18);
            if let EntData::Mob(mob) = &mut e.data
                && let MobVariant::Creaking { is_tearing_down, .. } = &mut mob.variant
            {
                mob.living.health = 0.0;
                *is_tearing_down = true;
            }
            e.push_meta_if_changed(9, old_health);
            e.push_meta_if_changed(18, old_tearing_down);
        }
        if let Some(heart) = server.level_mut(level).world.creaking_heart_mut(pos) {
            heart.clear_creaking();
        }
    }
    if prop(state, ch::NATURAL) == Some("true")
        && attacker.and_then(|id| server.players().players.get(&id)).is_some_and(|p| {
            !matches!(p.gamemode, beichen_player::GAMEMODE_CREATIVE | beichen_player::GAMEMODE_SPECTATOR)
        })
    {
        let xp = 20 + server.level_mut(level).world_ticks.random.next_int_bound(5);
        if xp > 0
            && beichen_world::gamerules::get_bool(
                &server.core().gamerules,
                beichen_world::gamerules::rules::BLOCK_DROPS,
            )
        {
            let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
            let mut ctx = server.level_ctx(level);
            beichen_gameplay_world::entity_core::spawn_experience_orb_ctx(&mut ctx, center, xp);
        }
    }
}

fn linked_protector(level: &beichen_state::level::Level, pos: BlockPos) -> Option<i32> {
    let heart = level.world.creaking_heart(pos)?;
    let eid = protector_eid_in_level(level, heart);
    (eid != 0).then_some(eid)
}

/// `Creaking`:
/// discard now; send the crumble and death sound through the level's
/// existing event-flush phase, outside the split world borrow.
///
/// `tearDown` ends with `makeSound(getDeathSound())`
/// (`Creaking`): `playSound(sound, getSoundVolume(),
/// getVoicePitch())` (`LivingEntity`) — `(nextFloat() -
/// nextFloat()) * 0.2 + 1.0` on the entity's own random, drawn
/// here while the entity still exists, even when it is silent; `Entity
/// .playSound` (`Entity`) then sends nothing for `isSilent()`,
/// so the queued pitch is `None` there. The sound is sent from `getX/getY/
/// getZ` — the feet — while the crumble particles above use the bounding-box
/// centre, so the queue carries both points.
pub fn tear_down(ctx: &mut beichen_gameplay_world::LevelCtx<'_>, eid: i32) {
    let (level, _, _, effects) = ctx.piston_ctx_parts();
    let Some(entity) = level.entities.get_mut(eid) else { return };
    let EntData::Mob(mob) = &entity.data else { return };
    let (width, height) = mob.dims();
    let spread = Vec3::new(f64::from(width) * 0.3, f64::from(height) * 0.3, f64::from(width) * 0.3);
    let draw_a = entity.random.next_f32();
    let draw_b = entity.random.next_f32();
    let pitch = (!entity.silent).then_some((draw_a - draw_b) * 0.2 + 1.0);
    effects.push_creaking_teardown(
        level.id,
        entity.pos,
        entity.feet_pos(),
        spread,
        level.acting,
        pitch,
    );
    entity.removed = true;
}

pub fn send_teardown_effects(server: &beichen_state::ServerState, level: LevelId, center: Vec3, feet: Vec3, spread: Vec3, actor: Option<i32>, pitch: Option<f32>) {
    use mc_data::block::{state_from_name_and_props, Block};
    use mc_protocol::metadata::{ParticleData, ParticleOptions};

    let wood = Block::from_name("minecraft:pale_oak_wood").expect("pale oak wood").default_state();
    let heart = state_from_name_and_props("minecraft:creaking_heart", &[(ch::STATE, "awake")]).expect("awake heart");
    for (state, count) in [(wood, 100), (heart, 10)] {
        beichen_combat::fishing::send_particle_options(
            server, level, ParticleOptions::named("minecraft:block_crumble", ParticleData::BlockState(state.0 as i32)),
            center, count, spread, 0.0,
        );
    }
    // `makeSound` skipped the broadcast for a silent creaking; the particles
    // above are unconditional (`Creaking`).
    if let Some(pitch) = pitch {
        super::entities::broadcast_actor_sound(
            server, level, "minecraft:entity.creaking.death", feet, SoundSource::Hostile, 1.0, pitch, actor,
        );
    }
}

/// A creaking's persisted `home_pos` (the heart cell).
pub fn home_pos(server: &beichen_state::ServerState, eid: i32) -> Option<BlockPos> {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => match mob.variant {
            MobVariant::Creaking { home_pos, .. } => home_pos,
            _ => None,
        },
        _ => None,
    }
}

/// `isProtector` (`CreakingHeartBlockEntity`):
/// `getCreakingProtector().map(c -> c == creaking)` — the stored reference
/// resolves to this entity. Comparing the stored UUID against the entity's own
/// UUID is the same test without `protector_eid`'s entity-store scan, so a live
/// creaking's per-tick link check stays O(1).
pub fn is_protector(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, eid: i32) -> bool {
    let Some(uuid) = server.entity_of(eid).map(|e| e.uuid) else { return false };
    match server.level(level).world.creaking_heart(pos) {
        Some(heart) => heart.creaking == Some(uuid),
        None => false,
    }
}
