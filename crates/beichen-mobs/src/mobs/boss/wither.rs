//! Wither boss — `WitherBoss`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Documented omissions:
//! - The head-rotation lerps (`xRotHeads`/`yRotHeads`) and the
//!   smoke/entity-effect particle trails are client cosmetics.
//! - `WitherBoss.moveControl = FlyingMoveControl(this, 10, false)` is
//!   approximated by the shared `travel_flying` step (gravity-free air drag
//!   0.91) plus the `aiStep` target-following acceleration below.
//! - `WitherBoss.setCustomName` renames the boss bar; custom
//!   names are not modelled, so the bar keeps the translatable entity name.
//! - `WitherBoss.addEffect` always returns false — the wither
//!   is immune to every potion effect; the damage pipeline still applies
//!   effects to it, see the `hurt_mob` note.

use std::sync::{Arc, LazyLock};

use mc_ai::goals::{
    HurtByTargetGoal, LookAtPlayerGoal, NearestAttackableTargetGoal, RandomLookAroundGoal,
    RandomStrollGoal, TargetKind,
};
use mc_ai::EntityRef;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::text::Text;
use mc_rules::damage;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, EntityKind};
use beichen_gameplay_world::block_pattern::{BlockPattern, BlockPatternBuilder};
use beichen_state::boss_bar::BossBar;
use crate::entities::{self, broadcast_level_event, broadcast_sound};
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `WitherBoss.INVULNERABLE_TICKS`.
pub const INVULNERABLE_TICKS: i32 = 220;

/// `WitherBoss.registerGoals` (`WitherBoss`).
pub fn register_goals(mob: &mut MobData) {
    // `WitherBoss` ctor (`WitherBoss`):
    // `this.moveControl = new FlyingMoveControl<>(this, 10, false)`. The
    // `false` matters in combat: the control RE-ENABLES gravity whenever it is
    // not steering, so a wither that stops steering falls (as vanilla's does),
    // while its `travel_flying` (LivingEntity) still owns the
    // actual motion.
    mob.ai.controls.flying_move_control =
        Some(mc_ai::control::FlyingMoveControl::new(10, false));
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    // `WitherDoNothingGoal` (priority 0) only gated the invulnerable phase; the
    // invulnerable branch in [`pre_tick`] owns that instead.
    // `new WaterAvoidingRandomFlyingGoal(this, 1.0)` (`WitherBoss`) —
    // the inherited `WaterAvoidingRandomStrollGoal(mob, 1.0)` scheduling
    // (120-tick interval, `checkNoActionTime`, `MOVE` flag) with only
    // `getPosition` overridden (`WaterAvoidingRandomFlyingGoal`),
    // so the wandering target is a `HoverRandomPos`/`AirAndWaterRandomPos`
    // point — a flying spot, not a `DefaultRandomPos` stroll.
    goals.add_goal(5, Box::new(RandomStrollGoal::water_avoiding_flying(1.0)));
    goals.add_goal(6, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(7, Box::new(RandomLookAroundGoal::new()));
    targets.add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new())));
    // `NearestAttackableTargetGoal<>(this, LivingEntity.class, 0, false,
    // false, LIVING_ENTITY_SELECTOR)` — the selector excludes
    // #wither_friends and requires `attackable()` (every LivingEntity).
    targets.add_goal(
        2,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Any, 0, false, false)
                .with_selector(is_wither_target),
        ),
    );
}

/// `LIVING_ENTITY_SELECTOR` (`WitherBoss`): every living candidate
/// except `#wither_friends` (the candidate set itself is living-only).
fn is_wither_target(e: &EntityRef) -> bool {
    !mc_data::tags::contains(
        "minecraft:entity_type",
        "minecraft:wither_friends",
        e.type_id,
    )
}

/// `WitherBoss.isPowered()` (`WitherBoss`).
pub fn is_powered(mob: &MobData) -> bool {
    let max = mob.living.attributes.value_now("max_health") as f32;
    mob.living.health <= max / 2.0
}

/// `WitherBoss.aiStep`'s per-type half (movement + head updates + shooting),
/// then `customServerAiStep` (invulnerable countdown, block destruction,
/// regen, boss bar). Both run before `travel`, matching vanilla's
/// `aiStep` → `serverAiStep` → `travel` order.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((mut vel, pos, tick_count, health, max_health, invul, target_a, heads, idle, destroy_tick, main_head)) =
        server.entity_of(eid).and_then(|e| match &e.data {
            EntData::Mob(mob) => match mob.variant {
                MobVariant::Wither {
                    target_a,
                    next_head_update,
                    idle_head_updates,
                    destroy_blocks_tick,
                    main_head_update,
                    invulnerable_ticks,
                    ..
                } => Some((
                    e.vel,
                    e.pos,
                    e.tick_count(),
                    mob.living.health,
                    mob.living.attributes.value_now("max_health") as f32,
                    invulnerable_ticks,
                    target_a,
                    next_head_update,
                    idle_head_updates,
                    destroy_blocks_tick,
                    main_head_update,
                )),
                _ => None,
            },
            _ => None,
        })
    else {
        return;
    };
    let powered = health <= max_health / 2.0;
    // --- `Mob.aiStep`'s `WitherBoss.aiStep` movement ---------------------
    // `Vec3 deltaMovement = this.getDeltaMovement().multiply(1.0, 0.6, 1.0)`
    // .
    let mut dm = Vec3::new(vel.x, vel.y * 0.6, vel.z);
    let target_entity = if target_a > 0 {
        entity_pos(server, target_a)
    } else {
        None
    };
    if target_a > 0 && invul <= 0 {
        if let Some(tp) = target_entity {
            let mut yd = dm.y;
            if pos.y < tp.y || (!powered && pos.y < tp.y + 5.0) {
                yd = yd.max(0.0);
                yd += 0.3 - yd * 0.6000000238418579;
            }
            dm = Vec3::new(dm.x, yd, dm.z);
            let dx = tp.x - pos.x;
            let dz = tp.z - pos.z;
            if dx * dx + dz * dz > 9.0 {
                let len = (dx * dx + dz * dz).sqrt();
                let (nx, nz) = (dx / len, dz / len);
                dm = Vec3::new(
                    dm.x + nx * 0.3 - dm.x * 0.6,
                    dm.y,
                    dm.z + nz * 0.3 - dm.z * 0.6,
                );
            }
        }
    }
    vel = dm;
    // `if (deltaMovement.horizontalDistanceSqr() > 0.05) setYRot`.
    let mut y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
    if dm.x * dm.x + dm.z * dm.z > 0.05 {
        y_rot = (mc_ai::mth::atan2(dm.z, dm.x) as f32) * 57.295776 - 90.0;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = vel;
        e.y_rot = y_rot;
        // The movement override precedes the effective-AI gate. NoAI
        // freezes the spawn shield as well as healing and head attacks.
        if matches!(&e.data, EntData::Mob(mob) if mob.no_ai) {
            return;
        }
    }
 
    // --- `customServerAiStep` ------------------------------
    if invul > 0 {
        let new_count = invul - 1;
        let progress = 1.0 - new_count as f32 / INVULNERABLE_TICKS as f32;
        if new_count <= 0 {
            // `WitherBoss.customServerAiStep` (`WitherBoss`):
            // the blast is level-local, but the spawn cue is a global event unless the wither is silent.
            explode(server, eid, 7.0, pos);
            if let Some(e) = server.entity_of(eid).filter(|e| !e.silent) {
                let (level, pos) = (e.level, entities::block_pos_of(e.feet_pos()));
                server.broadcast_global_level_event_at(level, 1023, pos, 0);
            }
        }
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Wither { invulnerable_ticks, .. } = &mut mob.variant {
                    *invulnerable_ticks = new_count;
                }
            }
        }
        // `if (this.tickCount % 10 == 0) this.heal(10.0F);`.
        if tick_count % 10 == 0 {
            crate::mobs::heal_mob(server, eid, 10.0);
        }
        bar_sync_progress(server, eid, progress);
        return;
    }
    // `if (this.tickCount % 20 == 0) this.heal(1.0F)`.
    if tick_count % 20 == 0 {
        crate::mobs::heal_mob(server, eid, 1.0);
    }
    // The main target mirrors `getTarget()`.
    let live_target = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => mob.ai.state.target.map(|t| t.id),
        _ => None,
    });
    // `if (this.getTarget() != null) this.setAlternativeTarget(0, this.getTarget().getId());
    // else this.setAlternativeTarget(0, 0)` (`WitherBoss`).
    set_alternative_target(server, eid, 0, live_target.unwrap_or(0));

    // --- head targeting + shooting --------------------------
    let difficulty = server.core().config.difficulty.clone();
    let mut next_heads = heads;
    let mut idle_heads = idle;
    let mut main_head_next = main_head;
    let mut shots: Vec<(usize, f64, f64, f64, bool)> = Vec::new();
    // `WitherBoss`'s head-update rolls (`WitherBoss`:
    // `tickCount + 10 + this.random.nextInt(10)`, `Mth.nextDouble(this.random,
    // ...)`, `+ 40 + this.random.nextInt(20)`) are `this.random` — the
    // wither's own `Entity.random` stream.
    entities::with_entity_random(server, eid, |server, rng| {
    for i in 1..3usize {
        if (tick_count as i32) < next_heads[i - 1] {
            continue;
        }
        next_heads[i - 1] = tick_count as i32 + 10 + rng.next_int(10);
        // `if ((level.getDifficulty() == Difficulty.NORMAL || level.getDifficulty()
        // == Difficulty.HARD) && this.idleHeadUpdates[i - 1]++ > 15)`
        // (`WitherBoss`): Java's `&&` short-circuits, so the
        // post-increment — i.e. the counter's whole rise — happens only on
        // normal/hard, and the compare reads the pre-increment value. Off
        // those difficulties vanilla neither counts nor draws `this.random`
        // for the shot, so neither may we.
        if difficulty == "normal" || difficulty == "hard" {
            let idle_ticks = idle_heads[i - 1];
            idle_heads[i - 1] = idle_ticks + 1;
            if idle_ticks > 15 {
                let xt = pos.x + rng.next_f64() * 20.0 - 10.0;
                let yt = pos.y + rng.next_f64() * 10.0 - 5.0;
                let zt = pos.z + rng.next_f64() * 20.0 - 10.0;
                shots.push((i + 1, xt, yt, zt, true));
                idle_heads[i - 1] = 0;
            }
        }
        let head_target = head_target(server, eid, i);
        let valid = head_target.and_then(|t| head_target_valid(server, eid, t));
        match valid {
            Some(t) => {
                if let Some(tp) = entity_pos(server, t) {
                    shots.push((i + 1, tp.x, tp.y + 1.0, tp.z, false));
                }
                next_heads[i - 1] = tick_count as i32 + 40 + rng.next_int(20);
                idle_heads[i - 1] = 0;
            }
            None => {
                set_alternative_target(server, eid, i, 0);
                // `getNearbyEntities(LivingEntity.class, TARGETING_CONDITIONS,
                // this, boundingBox.inflate(20, 8, 20))`.
                let candidates = nearby_living_targets(server, eid, pos);
                if !candidates.is_empty() {
                    let pick = candidates[rng.next_int(candidates.len() as i32) as usize];
                    set_alternative_target(server, eid, i, pick);
                }
            }
        }
    }
    // `RangedAttackGoal(this, 1.0, 40, 20.0F)` — the main head's
    // shot at the current target, folded into the step.
    if (tick_count as i32) >= main_head_next {
        if let Some(t) = live_target {
            if let Some(tp) = entity_pos(server, t) {
                if (pos.x - tp.x).powi(2) + (pos.z - tp.z).powi(2) <= 400.0 {
                    let dangerous = rng.next_f32() < 0.001;
                    shots.push((0, tp.x, tp.y, tp.z, dangerous));
                    main_head_next = tick_count as i32 + 40;
                }
            }
        }
    }
    });
    for (head, tx, ty, tz, dangerous) in shots {
        perform_ranged_attack(server, eid, head, tx, ty, tz, dangerous);
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Wither {
                next_head_update,
                idle_head_updates,
                main_head_update,
                destroy_blocks_tick,
                ..
            } = &mut mob.variant
            {
                *next_head_update = next_heads;
                *idle_head_updates = idle_heads;
                *main_head_update = main_head_next;
                *destroy_blocks_tick = destroy_tick;
            }
        }
    }

    // --- block destruction --------------------------------
    let destroy_tick = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => match mob.variant {
                MobVariant::Wither { destroy_blocks_tick, .. } => Some(destroy_blocks_tick),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(0);
    if destroy_tick > 0 {
        let next = destroy_tick - 1;
        if next == 0 {
            let mob_griefing = beichen_world::gamerules::get_bool(
                &server.core().gamerules,
                beichen_world::gamerules::rules::MOB_GRIEFING,
            );
            if mob_griefing {
                destroy_wither_blocks(server, eid, pos);
            }
        }
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Wither { destroy_blocks_tick, .. } = &mut mob.variant {
                    *destroy_blocks_tick = next;
                }
            }
        }
    }

    bar_sync_progress(server, eid, health_of(server, eid) / max_health);
}

/// `WitherBoss.performRangedAttack` (`WitherBoss`): a
/// `WitherSkull` from the head's position, normalized direction, level event
/// 1024.
pub fn perform_ranged_attack(
    server: &mut beichen_state::ServerState,
    eid: i32,
    head: usize,
    tx: f64,
    ty: f64,
    tz: f64,
    dangerous: bool,
) {
    let Some((pos, body_rot)) = server.entity_of(eid).map(|e| {
        let body_rot = match &e.data {
            EntData::Mob(m) => m.ai.state.y_body_rot,
            _ => e.y_rot,
        };
        (e.pos, body_rot)
    }) else {
        return;
    };
    let level = server.entity_level(eid);
    broadcast_level_event(server, level, 1024, BlockPos::new(
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    ), 0);
    let hx = head_x(pos, body_rot, head);
    let hy = head_y(pos, head);
    let hz = head_z(pos, body_rot, head);
    let (xd, yd, zd) = (tx - hx, ty - hy, tz - hz);
    let len = (xd * xd + yd * yd + zd * zd).sqrt();
    if len == 0.0 {
        return;
    }
    let dir = Vec3::new(xd / len, yd / len, zd / len);
    // `assignDirectionalMovement(direction, 0.1)` at spawn: velocity = dir*0.1
    // (`AbstractHurtingProjectile`).
    let vel = Vec3::new(dir.x * 0.1, dir.y * 0.1, dir.z * 0.1);
    let (yaw, pitch) = crate::mobs::velocity_rotations(vel);
    let center = Vec3::new(hx, hy, hz);
    entities::spawn_entity(
        server,
        level,
        EntData::WitherSkull { owner: Some(eid), dangerous },
        center,
        vel,
        yaw,
        pitch,
        Some(eid),
    );
}

/// `WitherBoss.getHeadX(index)` (`WitherBoss`): `Mth.cos((yBodyRot + 180 * (index - 1)) * 0.017453292F) * 1.3`.
fn head_x(pos: Vec3, body_rot: f32, index: usize) -> f64 {
    if index == 0 {
        return pos.x;
    }
    let head_angle = (body_rot + 180.0 * (index as f32 - 1.0)) * 0.017_453_292_f32;
    pos.x + f64::from(mc_rules::mth::cos(f64::from(head_angle))) * 1.3
}

/// `WitherBoss.getHeadY(index)`.
fn head_y(pos: Vec3, index: usize) -> f64 {
    let height = if index == 0 { 3.0 } else { 2.2 };
    pos.y + height
}

/// `WitherBoss.getHeadZ(index)` (`WitherBoss`): `Mth.sin((yBodyRot + 180 * (index - 1)) * 0.017453292F) * 1.3`.
fn head_z(pos: Vec3, body_rot: f32, index: usize) -> f64 {
    if index == 0 {
        return pos.z;
    }
    let head_angle = (body_rot + 180.0 * (index as f32 - 1.0)) * 0.017_453_292_f32;
    pos.z + f64::from(mc_rules::mth::sin(f64::from(head_angle))) * 1.3
}

/// `WitherBoss.hurtServer`'s `destroyBlocksTick = 20` / `idleHeadUpdates +3`
/// bookkeeping.
pub fn on_hurt(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Wither { destroy_blocks_tick, idle_head_updates, .. } = &mut mob.variant
            {
                if *destroy_blocks_tick <= 0 {
                    *destroy_blocks_tick = 20;
                }
                for v in idle_head_updates.iter_mut() {
                    *v += 3;
                }
            }
        }
    }
}

/// `WitherBoss.canDestroy`: `!state.isAir() && !state.is(WITHER_IMMUNE)`.
fn can_destroy(state: mc_data::block::BlockState) -> bool {
    !state.is_air() && !state.block().is_in_tag("minecraft:wither_immune")
}

/// `WitherBoss.customServerAiStep`'s destruction box: every
/// destroyable block in the `floor(width/2 + 1)` × `floor(height)` box.
fn destroy_wither_blocks(server: &mut beichen_state::ServerState, eid: i32, pos: Vec3) {
    let Some((width, height)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some(mob.dims()),
        _ => None,
    }) else {
        return;
    };
    let level = server.entity_level(eid);
    let bx = pos.x.floor() as i32;
    let by = pos.y.floor() as i32;
    let bz = pos.z.floor() as i32;
    let half = (width as f64 / 2.0 + 1.0).floor() as i32;
    let tall = height.floor() as i32;
    let mut destroyed = false;
    let mut to_break: Vec<BlockPos> = Vec::new();
    for x in (bx - half)..=(bx + half) {
        for y in by..=(by + tall) {
            for z in (bz - half)..=(bz + half) {
                let pos = BlockPos::new(x, y, z);
                if can_destroy(server.level(level).world.block_state(pos)) {
                    to_break.push(pos);
                }
            }
        }
    }
    for pos in to_break {
        let state = server.level(level).world.block_state(pos);
        if state.is_air() {
            continue;
        }
        // `level.destroyBlock(pos, true, this)` — drops + removal.
        destroyed |= server.destroy_block(level, pos, true, Some(eid));
    }
    if destroyed {
        broadcast_level_event(server, level, 1022, BlockPos::new(bx, by, bz), 0);
    }
}

/// `ServerLevel.explode(this, x, y, z, power, false, MOB)` — only the damage
/// + knockback half (the invulnerability-end explosion uses `MOB_GRIEFING`).
fn explode(server: &mut beichen_state::ServerState, eid: i32, power: f32, pos: Vec3) {
    let level = server.entity_level(eid);
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    let drop_decay = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_EXPLOSION_DROP_DECAY,
    );
    let interaction = mc_rules::explosion::block_interaction(
        mc_rules::explosion::ExplosionInteraction::Mob { mob_griefing },
        drop_decay,
    );
    entities::explode_at_owned(
        server,
        level,
        Vec3::new(pos.x, pos.y + 1.75, pos.z),
        power,
        "minecraft:explosion",
        interaction,
        Some(eid),
        Some(eid),
        false,
    );
}

/// The live position of an entity id (player or store mob/entity).
fn entity_pos(server: &beichen_state::ServerState, id: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&id) {
        return Some(Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z));
    }
    server.entity_of(id).map(|e| e.pos)
}

fn head_target(server: &beichen_state::ServerState, eid: i32, head: usize) -> Option<i32> {
    server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::Wither { target_b, target_c, .. } => {
                Some(if head == 1 { target_b } else { target_c })
            }
            _ => None,
        },
        _ => None,
    })
}

/// `WitherBoss.setAlternativeTarget(headIndex, entityId)` (`WitherBoss`):
/// store the head's target in `DATA_TARGETS.get(headIndex)` — wire 16 (main head),
/// 17 and 18 — and let the change reach the client.
///
/// The write goes through `push_meta_if_changed` because `SynchedEntityData.set`
/// dirties a slot only when the value differs (`SynchedEntityData`):
/// `customServerAiStep` rewrites head 0 on **every** tick, so a blind
/// push would put a `set_entity_data` on the wire each tick for a value the client
/// already holds. Vanilla's writers are the head loop and the main
/// target block.
pub fn set_alternative_target(server: &mut beichen_state::ServerState, eid: i32, head: usize, target: i32) {
    let index = 16 + head.min(2) as u8;
    let before = server.entity_of(eid).and_then(|e| e.meta_value_at(index));
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Wither { target_a, target_b, target_c, .. } = &mut mob.variant {
                match head {
                    0 => *target_a = target,
                    1 => *target_b = target,
                    _ => *target_c = target,
                }
            }
        }
        e.push_meta_if_changed(index, before);
    }
}

/// `this.canAttack(current) && !(distanceToSqr > 900) && hasLineOfSight`
/// (`WitherBoss`). `level.getEntity(headTarget)`
/// resolves PLAYERS in the target's dimension — `ServerLevel.getEntity` reads
/// that level's own lookup, so nothing across dimensions — and the store
/// lookup alone would reject every player, since players are not in
/// `level.entities`.
fn head_target_valid(server: &beichen_state::ServerState, eid: i32, target: i32) -> Option<i32> {
    let (t_level, t_pos) = if let Some(p) = server.players().players.get(&target) {
        // `canAttack` gates on `canBeSeenAsEnemy` → `isAlive`
        // (`LivingEntity`); a dead player is invalid.
        if p.dead {
            return None;
        }
        (p.level, p.pos)
    } else {
        let t = server.entity_of(target)?;
        if t.removed {
            return None;
        }
        if !matches!(&t.data, EntData::Mob(m) if !m.living.dead) {
            return None;
        }
        // Friends of the wither are never attackable (`#wither_friends`,
        // `LIVING_ENTITY_SELECTOR`, `WitherBoss`).
        if let Some(ty) = mc_data::entity::EntityType::from_name(t.kind.type_name()) {
            if mc_data::tags::contains("minecraft:entity_type", "minecraft:wither_friends", ty.0) {
                return None;
            }
        }
        (t.level, t.pos)
    };
    // `level.getEntity(headTarget)` of the WITHER's level is null for a
    // target in another dimension (`WitherBoss`).
    if t_level != server.entity_level(eid) {
        return None;
    }
    let pos = server.entity_of(eid).map(|e| e.pos)?;
    let d = (pos.x - t_pos.x).powi(2) + (pos.y - t_pos.y).powi(2) + (pos.z - t_pos.z).powi(2);
    if d > 900.0 {
        return None;
    }
    Some(target)
}

/// `WitherBoss.customServerAiStep` (`WitherBoss`):
/// `level.getNearbyEntities` only sees living targets in the wither's level.
fn nearby_living_targets(server: &beichen_state::ServerState, eid: i32, pos: Vec3) -> Vec<i32> {
    let level = server.entity_level(eid);
    let mut out = Vec::new();
    for p in server.players().players.values() {
        if p.level != level || p.dead {
            continue;
        }
        if (p.pos.x - pos.x).abs() <= 20.0
            && (p.pos.y - pos.y).abs() <= 8.0
            && (p.pos.z - pos.z).abs() <= 20.0
        {
            out.push(p.eid);
        }
    }
    for e in server.level(level).entities.iter() {
        if e.eid == eid || e.removed {
            continue;
        }
        let EntData::Mob(mob) = &e.data else { continue };
        if mob.living.dead || mob.living.health <= 0.0 {
            continue;
        }
        if let Some(t) = mc_data::entity::EntityType::from_name(e.kind.type_name()) {
            if mc_data::tags::contains(
                "minecraft:entity_type",
                "minecraft:wither_friends",
                t.0,
            ) {
                continue;
            }
        }
        if (e.pos.x - pos.x).abs() <= 20.0
            && (e.pos.y - pos.y).abs() <= 8.0
            && (e.pos.z - pos.z).abs() <= 20.0
        {
            out.push(e.eid);
        }
    }
    out
}

fn health_of(server: &beichen_state::ServerState, eid: i32) -> f32 {
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => Some(mob.living.health),
            _ => None,
        })
        .unwrap_or(0.0)
}

/// Create the wither's `ServerBossEvent` lazily (the bar's id uses
/// `Mth.createInsecureUUID(this.random)`, `WitherBoss`), then keep
/// it in step with `getHealth()/getMaxHealth()` and the tracker's viewer set.
pub fn bar_sync_progress(server: &mut beichen_state::ServerState, eid: i32, progress: f32) {
    ensure_bar(server, eid);
    let viewers = viewer_ids(server, eid);
    // The bar is taken out of the map: its methods need `&Server` for the
    // packet sends while the map lookup is a mutable borrow.
    if let Some(mut bar) = server.players_mut().wither_bars.remove(&eid) {
        bar.sync_viewers(server.players(), &viewers);
        bar.set_progress(server.players(), progress);
        server.players_mut().wither_bars.insert(eid, bar);
    }
}

/// The tracker's `seen_by` set for this entity (the same pairing that drives
/// `startSeenByPlayer`/`stopSeenByPlayer`, `WitherBoss`).
fn viewer_ids(server: &beichen_state::ServerState, eid: i32) -> Vec<i32> {
    server
        .players().tracker
        .tracked
        .get(&eid)
        .map(|t| t.seen_by.iter().copied().collect())
        .unwrap_or_default()
}

fn ensure_bar(server: &mut beichen_state::ServerState, eid: i32) {
    if server.players().wither_bars.contains_key(&eid) {
        return;
    }
    let (most, least) = {
        // The boss-bar id: vanilla generates it out of band
        // (`ServerBossEvent`), the port draws it from the shared stream
        // (a port-side stand-in, not an entity draw).
        let mut rng = server.game_rng();
        (rng.next_u64() as i64, rng.next_u64() as i64)
    };
    let mut bar = BossBar::new(
        Text::translatable("entity.minecraft.wither"),
        mc_protocol::packets::play_clientbound_ui::BossBarColor::Purple,
        mc_protocol::packets::play_clientbound_ui::BossBarOverlay::Progress,
        mc_protocol::packets::play_clientbound_ui::BossBarProperties {
            darken_screen: true,
            play_music: false,
            create_world_fog: false,
        },
    );
    bar.id = BossBar::insecure_uuid(most, least);
    bar.set_progress(server.players(), 1.0);
    server.players_mut().wither_bars.insert(eid, bar);
}

/// Drop the wither's bar (death/despawn) — `ServerBossEvent.removeAllPlayers`
/// + the bar's removal from the server table.
pub fn remove_bar(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(mut bar) = server.players_mut().wither_bars.remove(&eid) {
        bar.remove_all(server.players());
    }
}

/// The wither's death-drop extra (`WitherBoss.dropCustomDeathLoot`,
/// ): a nether star with the extended lifetime flag. Handled by the
/// loot path; see the `hurt_mob`/`die` hook.
pub const NETHER_STAR: &str = "minecraft:nether_star";

/// `WitherBoss.hurtServer` immunity checks applied by
/// [`crate::mobs::hurt_mob`] before the damage pipeline.
pub fn hurt_immunity(server: &beichen_state::ServerState, eid: i32, source: &damage::DamageSource<'_>) -> bool {
    // `source.is(DamageTypeTags.WITHER_IMMUNE_TO)` or the source entity is a
    // wither.
    if source.ty.is("minecraft:wither_immune_to") {
        return false;
    }
    if let Some(direct) = source.direct {
        if direct.entity_type_name.as_deref() == Some("minecraft:wither") {
            return false;
        }
    }
    if let Some(causing) = &source.causing {
        if causing.entity_type_name.as_deref() == Some("minecraft:wither") {
            return false;
        }
    }
    // `getInvulnerableTicks() > 0 && !source.is(BYPASSES_INVULNERABILITY)`
    // .
    let invul = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => match mob.variant {
                MobVariant::Wither { invulnerable_ticks, .. } => Some(invulnerable_ticks),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(0);
    if invul > 0 && !source.ty.is("minecraft:bypasses_invulnerability") {
        return false;
    }
    // `isPowered()` blocks arrows and wind charges.
    let powered = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => Some(is_powered(mob)),
            _ => None,
        })
        .unwrap_or(false);
    if powered {
        let direct_name = source
            .direct
            .as_ref()
            .and_then(|d| d.entity_type_name)
            .unwrap_or("");
        let is_arrow = matches!(
            direct_name,
            "minecraft:arrow" | "minecraft:spectral_arrow" | "minecraft:trident"
        );
        let is_wind = matches!(
            direct_name,
            "minecraft:wind_charge" | "minecraft:breeze_wind_charge"
        );
        if is_arrow || is_wind {
            return false;
        }
    }
    // `sourceEntity.is(EntityTypeTags.WITHER_FRIENDS)`.
    if let Some(causing) = &source.causing {
        if let Some(name) = causing.entity_type_name {
            if let Some(t) = mc_data::entity::EntityType::from_name(name) {
                if mc_data::tags::contains(
                    "minecraft:entity_type",
                    "minecraft:wither_friends",
                    t.0,
                ) {
                    return false;
                }
            }
        }
    }
    true
}

/// The wither's `checkDespawn` override (`WitherBoss`): a
/// peaceful-difficulty wither discards itself, and otherwise it is persistent.
pub fn check_despawn(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    if server.core().config.difficulty == "peaceful" {
        crate::mobs::discard_mob(server, eid);
        return true;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.no_action_time = 0;
        }
    }
    false
}

/// `EntityType.WITHER_SKULL` name for the projectile-kind check.
pub const WITHER_SKULL: EntityKind = EntityKind::WitherSkull;

/// `WitherSkullBlock.checkSpawn`'s wither construction (see the placement hook
/// in `gameplay::blocks`): the fresh wither is invulnerable, faces the pattern
/// and spawns at the pattern block +0.5/+0.55.
pub fn make_invulnerable(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Wither { invulnerable_ticks, .. } = &mut mob.variant {
                *invulnerable_ticks = INVULNERABLE_TICKS;
            }
            mob.living.health = mob.living.max_health() / 3.0;
        }
    }
    ensure_bar(server, eid);
    if let Some(mut bar) = server.players_mut().wither_bars.remove(&eid) {
        bar.set_progress(server.players(), 0.0);
        server.players_mut().wither_bars.insert(eid, bar);
    }
}

/// The wither's per-tick flight (used by `travel`): the ghast's gravity-free
/// flying step (0.91 air drag) with the delta movement the AI step wrote.
pub fn travel_flying(server: &mut beichen_state::ServerState, eid: i32) {
    crate::mobs::ghast::travel_flying(server, eid);
}

/// `getOrCreateWitherFull` (`WitherSkullBlock`): the
/// `^^^ / ### / ~#~` pattern. `^` is either skull block, `#` a
/// `#minecraft:wither_summon_base_blocks` block and `~` air.
/// `WitherSkullBlock.getOrCreateWitherBase` (`WitherSkullBlock`): `"   " / "###" / "~#~"` on the summon base.
static WITHER_BASE: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&["   ", "###", "~#~"])
        .where_char('#', Arc::new(|s: BlockState| s.is_in_tag("minecraft:wither_summon_base_blocks")))
        .where_char('~', Arc::new(|s: BlockState| s.is_air()))
        .build()
});

/// `WitherSkullBlock.canSpawnMob(level, pos, stack)` (`WitherSkullBlock`) for a wither skeleton skull:
/// high enough, not peaceful, and the wither base under `pos`. The dispenser asks this before placing the skull.
pub fn can_spawn_mob(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    if server.core().config.difficulty == "peaceful" {
        return false;
    }
    if pos.y < server.level(level).spec.min_y + 2 {
        return false;
    }
    WITHER_BASE.find(server, level, pos).is_some()
}

static WITHER_PATTERN: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&["^^^", "###", "~#~"])
        .where_char(
            '^',
            Arc::new(|s: mc_data::block::BlockState| {
                matches!(
                    s.block().name(),
                    "minecraft:wither_skeleton_skull" | "minecraft:wither_skeleton_wall_skull"
                )
            }),
        )
        .where_char(
            '#',
            Arc::new(|s: mc_data::block::BlockState| {
                s.is_in_tag("minecraft:wither_summon_base_blocks")
            }),
        )
        .where_char('~', Arc::new(|s: mc_data::block::BlockState| s.is_air()))
        .build()
});

/// `WitherSkullBlock.checkSpawn` (`WitherSkullBlock`): a placed
/// wither-skeleton skull completes the `^^^ / ### / ~#~` pattern
///  → the pattern blocks are cleared, a fresh invulnerable wither
/// spawns above the bottom sand and the pattern blocks pulse.
pub fn check_spawn(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    if server.core().config.difficulty == "peaceful" {
        return false;
    }
    let state = server.level(level).world.block_state(pos);
    let block = state.block().name();
    if block != "minecraft:wither_skeleton_skull"
        && block != "minecraft:wither_skeleton_wall_skull"
    {
        return false;
    }
    let min_y = server.level(level).spec.min_y;
    if pos.y < min_y {
        return false;
    }
    // `getOrCreateWitherFull().find(level, pos)`.
    let Some(m) = WITHER_PATTERN.find(server, level, pos) else {
        return false;
    };
    // `match.getBlock(1, 2, 0).getPos()` — the bottom sand cell.
    let (spawn_cell, _) = m.get_block(1, 2, 0);
    let spawn_pos = Vec3::new(
        spawn_cell.x as f64 + 0.5,
        spawn_cell.y as f64 + 0.55,
        spawn_cell.z as f64 + 0.5,
    );
    // `EntityTypes.WITHER.create(level, EntitySpawnReason.TRIGGERED)` — no
    // finalizeSpawn. A failed create leaves the pattern untouched.
    let Some(mob) =
        crate::mobs::create_mob(server, level, "minecraft:wither", spawn_pos, "natural")
    else {
        return false;
    };
    // `snapTo(…)` + `yBodyRot` — the facing depends on the forwards axis
    // (`WitherSkullBlock`).
    let y_rot = if beichen_world::blocks::dir::axis(m.forwards()) == "x" {
        0.0
    } else {
        90.0
    };
    beichen_gameplay_world::carved_pumpkin::clear_pattern_blocks(server, level, &m);
    let eid = crate::mobs::add_mob(server, level, mob, spawn_pos, y_rot, 0.0);
    make_invulnerable(server, eid);
    // `WitherSkullBlock`: every `ServerPlayer` whose box intersects
    // the wither's box inflated by 50 gets `SUMMONED_ENTITY`.
    if beichen_gameplay_world::advancements::listening_any(server, mc_advancements::TriggerKind::SummonedEntity)
    {
        for pid in crate::mobs::players_near_entity(server, eid, 50.0) {
            beichen_gameplay_world::advancements::summoned_entity(server, pid, eid);
        }
    }
    // `CarvedPumpkinBlock.updatePatternBlocks(level, match)`.
    beichen_gameplay_world::carved_pumpkin::update_pattern_blocks(server, level, &m);
    true
}

/// Sound helper for the head-shot level event / targeted shots.
pub fn play_shoot_sound(server: &mut beichen_state::ServerState, eid: i32) {
    let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    broadcast_sound(server, server.entity_level(eid), "minecraft:entity.wither.shoot", pos, SoundSource::Hostile, 1.0, 1.0);
}
