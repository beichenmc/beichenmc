#![allow(unused_imports, dead_code)]
use bytes::Bytes;
use beichen_world::LevelAccess as _;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_physics::AabbExt;
use mc_protocol::Encode;
use mc_protocol::item::{DataComponent, ItemStack, Slot, SoundEvent};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue, ParticleData, ParticleOptions};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::consumables;
use mc_rules::damage::{self, DamageSource};
use mc_rules::effects::MobEffectInstance;
use mc_rules::explosion;
use mc_rules::projectile::{BREEZE_WIND_CHARGE_RADIUS, WIND_CHARGE_RADIUS};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, EntityKind, NonPlayerEntity, PhysicsWorld, ProjectileWorld, ThrowableKind};
use beichen_player::entity::{EntityTracker, TrackedEntity};
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_state::ServerState;
use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use crate::level_ctx::LevelCtx;
use super::*;

// ---------------------------------------------------------------------------
// FireworkRocket / AreaEffectCloud
// ---------------------------------------------------------------------------

/// `FireworkRocketEntity` position constructor
/// (`FireworkRocketEntity`): `life = 0`,
/// `flightCount = 1 + fireworks.flightDuration()`,
/// `lifetime = 10 * flightCount + random.nextInt(6) + random.nextInt(7)`
///  and the start velocity `triangle(0.0, 0.002297), 0.05,
/// triangle(0.0, 0.002297)` — `RandomSource.triangle(mean, spread)`
/// = `mean + spread * (u - u)` (`RandomSource`). `attached` =
/// the `(level, itemStack, stuckTo)` constructor's
/// `DATA_ATTACHED_TO_TARGET`: the elytra-boost rocket rides
/// `attached`, while `owner` stays the spawn-item holder. The ctor draws
/// run on the rocket's own `Entity.random` stream (`spawn_entity_built`).
pub fn spawn_firework(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    owner: Option<i32>,
    attached: Option<i32>,
    stack: &ItemStack,
) -> i32 {
    spawn_firework_at_angle(server, level, pos, owner, attached, stack, false)
}

/// [`spawn_firework`] with `FireworkRocketEntity`'s `shotAtAngle` (`DATA_SHOT_AT_ANGLE`): a shot rocket (crossbow,
/// dispenser, `FireworkRocketItem`, `CrossbowItem`) skips the free-flight acceleration.
pub fn spawn_firework_at_angle(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    owner: Option<i32>,
    attached: Option<i32>,
    stack: &ItemStack,
    shot_at_angle: bool,
) -> i32 {
    let flight = firework_flight_duration(stack);
    spawn_entity_built(server, level, owner, pos, |rng| {
        // The constructor draws the two triangles before the lifetime (`FireworkRocketEntity`).
        let vx = 0.002297 * (rng.next_f64() - rng.next_f64());
        let vz = 0.002297 * (rng.next_f64() - rng.next_f64());
        let lifetime = 10 * (1 + flight) + rng.next_int(6) + rng.next_int(7);
        (
            EntData::Firework {
                life: 0,
                lifetime,
                owner,
                attached,
                stack: stack.clone(),
                shot_at_angle,
            },
            Vec3::new(vx, 0.05, vz),
            0.0,
            0.0,
        )
    })
}

/// A rocket shot from a dispenser (`FireworkRocketItem.asProjectile` + `Projectile.spawnProjectileUsingShoot`,
/// `FireworkRocketItem`): the constructor's lifetime and launch draws run first (`shotAtAngle` true), then
/// `shoot(dir, power, uncertainty)` sets the velocity and the rotation.
pub fn spawn_dispensed_firework(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    dir: Vec3,
    power: f32,
    uncertainty: f32,
    stack: &ItemStack,
) -> i32 {
    let flight = firework_flight_duration(stack);
    spawn_entity_built(server, level, None, pos, |rng| {
        // The constructor's triangles, then its lifetime (`FireworkRocketEntity`); the velocity they set is
        // then replaced by `shoot`, so only the draws are kept.
        let _vx = 0.002297 * (rng.next_f64() - rng.next_f64());
        let _vz = 0.002297 * (rng.next_f64() - rng.next_f64());
        let lifetime = 10 * (1 + flight) + rng.next_int(6) + rng.next_int(7);
        let vel = mc_rules::projectile::movement_to_shoot(dir, power, uncertainty, rng);
        let sd = (vel.x * vel.x + vel.z * vel.z).sqrt();
        let yaw = (mc_rules::mth::atan2(vel.x, vel.z) * 57.2957763671875) as f32;
        let pitch = (mc_rules::mth::atan2(vel.y, sd) * 57.2957763671875) as f32;
        (
            EntData::Firework {
                life: 0,
                lifetime,
                owner: None,
                attached: None,
                stack: stack.clone(),
                shot_at_angle: true,
            },
            vel,
            yaw,
            pitch,
        )
    })
}

/// `ItemStack.get(DataComponents.FIREWORKS).flightDuration()` — the patch
/// override first, then the item's default component map (`components_snbt`
/// carries `minecraft:fireworks = {flight_duration: 1}` for a plain
/// rocket).
pub(super) fn firework_flight_duration(stack: &ItemStack) -> i32 {
    if let Some(mc_protocol::item::DataComponent::Fireworks(f)) = stack.patch.get_named("fireworks")
    {
        return f.flight_duration;
    }
    if stack.patch.removed().contains(&mc_data::components::FIREWORKS) {
        return 0;
    }
    let def = &beichen_menu::defaults::for_item(stack.item).patch;
    match def
        .get("fireworks")
        .or_else(|| def.get("minecraft:fireworks"))
    {
        Some(mc_nbt::Tag::Compound(c)) => c
            .get("flight_duration")
            .and_then(|t| t.as_f64())
            .unwrap_or(0.0) as i32,
        _ => 0,
    }
}

/// `FireworkRocketEntity.tick` (`FireworkRocketEntity`):
/// the attached elytra-boost branch or free-flight motion
/// (horizontal 1.15 accel + 0.04 y),
/// `ProjectileUtil.getHitResultOnMoveVector` (explode on entity hit, or
/// on block hit when the rocket has explosions), the launch sound at
/// `life == 0` and lifetime expiry → `explode`
/// .
pub(super) fn tick_firework(server: &mut beichen_state::ServerState, eid: i32, pre_pos: Vec3, pre_vel: Vec3, result: &mc_physics::StepResult) {
    // `FireworkRocketEntity.tick` runs `super.tick()` first (`FireworkRocketEntity`): `checkLeftOwner`
    // on the tick-start box.
    check_left_owner(server, eid, pre_pos, pre_vel);
    let level = server.entity_level(eid);
    let (life, lifetime, attached, has_explosions) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            EntData::Firework {
                life,
                lifetime,
                attached,
                stack,
                ..
            } => (*life, *lifetime, *attached, firework_explosion_count(stack) > 0),
            _ => return,
        }
    };
    //  — an attached rocket rides its boost target.
    if attached.is_some() {
        firework_tick_attached(server, eid, attached);
    }
    let (pos, vel) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        (e.feet_pos(), e.vel)
    };
    // `ProjectileUtil.getHitResultOnMoveVector` (`ProjectileUtil`).
    let prev = Vec3::new(pos.x - vel.x, pos.y - vel.y, pos.z - vel.z);
    let block_hit = (attached.is_none() && result.block_hit.is_some()) || {
        let getter = ProjectileWorld {
            world: &server.level(level).world,
            border: server.level(level).border.bounds(),
        };
        mc_physics::clip_including_border(
            prev,
            pos,
            &getter,
            mc_physics::clip::ShapeMode::Collider,
            mc_physics::clip::FluidMode::None,
        )
        .is_some()
    };
    let entity_hit = firework_entity_hit(server, eid);
    // A breeze deflection (`hitTargetOrDeflectSelf`) skips the explosion and the block hit this tick.
    let deflected = entity_hit
        .is_some_and(|victim| server.breeze_deflect_entity_hit( eid, victim));
    if !deflected && (entity_hit.is_some() || (block_hit && has_explosions)) {
        firework_explode(server, eid);
        return;
    }

    let life = life + 1;
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        if let EntData::Firework { life: l, .. } = &mut e.data {
            *l = life;
        }
    }
    // `if (this.life == 0 && !this.isSilent())` — the launch sound plays
    // once, on the rocket's first tick (`FireworkRocketEntity`).
    let silent = server.entity_of(eid).is_some_and(|e| e.silent);
    if life == 1 && !silent {
        broadcast_sound(
            server,
            level,
            "minecraft:entity.firework_rocket.launch",
            pos,
            SoundSource::Ambient,
            3.0,
            1.0,
        );
    }
    if life > lifetime {
        firework_explode(server, eid);
    }
}

/// The attached (elytra-boost) half of `FireworkRocketEntity.tick`
/// (`FireworkRocketEntity`): a fall-flying target is boosted
///  and the rocket rides `getHandHoldingItemAngle`
/// (`Entity` — `calculateViewVector(0,
/// yRot + 80) * 0.5` for the default right main arm; the main-arm
/// preference and the offhand case are not modelled), copying the
/// target's delta. Players only: the item paths attach the
/// rocket to a player (`FireworkRocketItem.use`), and mobs never
/// fall-fly. The boost rides the client's own rocket too (vanilla
/// clients simulate it locally); here it is applied server-side so the
/// validated moves see it.
pub(super) fn firework_tick_attached(server: &mut beichen_state::ServerState, eid: i32, attached: Option<i32>) {
    let Some(target) = attached else { return };
    // `attachedToEntity == null` after resolution keeps the rocket where
    // it is until `lifetime` expires (`FireworkRocketEntity`).
    let Some(p) = server.players_mut().players.get_mut(&target) else {
        return;
    };
    let (x_rot, y_rot) = (p.x_rot, p.y_rot);
    if p.pose == beichen_player::pose::FALL_FLYING {
        // `getLookAngle` = `calculateViewVector(xRot, yRot)`
        // (`Entity`) and the
        // `movement.add(look*0.1 + (look*1.5 - movement)*0.5)` boost
        // (`FireworkRocketEntity`).
        let look = beichen_state::entity_util::view_vector(x_rot, y_rot);
        let m = p.delta;
        p.delta = Vec3::new(
            m.x + look.x * 0.1 + (look.x * 1.5 - m.x) * 0.5,
            m.y + look.y * 0.1 + (look.y * 1.5 - m.y) * 0.5,
            m.z + look.z * 0.1 + (look.z * 1.5 - m.z) * 0.5,
        );
    }
    let boosted = p.pose == beichen_player::pose::FALL_FLYING;
    // `FireworkRocketEntity`: the hand offset is
    // `getHandHoldingItemAngle` only while the target is fall-flying; otherwise
    // `Vec3.ZERO`, so the rocket stays on the player.
    let hand = if boosted {
        firework_hand_angle(p)
    } else {
        Vec3::ZERO
    };
    let pos = Vec3::new(p.pos.x + hand.x, p.pos.y + hand.y, p.pos.z + hand.z);
    let vel = p.delta;
    if boosted {
        server.ac_on_player_firework_boost( target);
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = pos;
        e.vel = vel;
    }
}

/// `Entity.getHandHoldingItemAngle` (`Entity`) for a player: the
/// rocket hand is the main arm, or its opposite when the firework is only in the
/// offhand; the view direction at `yRot ± 80` (right `+80`, left `-80`), scaled
/// by 0.5. `main_hand` is `HumanoidArm` (0 left, 1 right).
pub(super) fn firework_hand_angle(p: &beichen_player::Player) -> Vec3 {
    let is_rocket = |slot: usize| {
        p.inventory.slots[slot]
            .0
            .as_ref()
            .is_some_and(|s| s.item.name() == "minecraft:firework_rocket")
    };
    let main_slot = 36 + p.inventory.selected as usize;
    let item_only_in_offhand = is_rocket(45) && !is_rocket(main_slot);
    let main_is_right = p.main_hand != 0;
    let right = if item_only_in_offhand { !main_is_right } else { main_is_right };
    let look = beichen_state::entity_util::view_vector(0.0, p.y_rot + if right { 80.0 } else { -80.0 });
    Vec3::new(look.x * 0.5, look.y * 0.5, look.z * 0.5)
}

pub(super) fn firework_explosion_count(stack: &ItemStack) -> usize {
    match stack.patch.get_named("fireworks") {
        Some(mc_protocol::item::DataComponent::Fireworks(fw)) => fw.explosions.len(),
        _ => 0,
    }
}

/// `ProjectileUtil.getEntityHitResult` (`ProjectileUtil`)
/// only queries the entities around the rocket's movement in its level.
pub(super) fn firework_entity_hit(server: &mut beichen_state::ServerState, eid: i32) -> Option<i32> {
    let (pos, vel, owner, attached, left_owner, tick_count) = {
        let e = server.entity_of(eid)?;
        let attached = match &e.data {
            EntData::Firework { attached, .. } => *attached,
            _ => None,
        };
        (e.feet_pos(), e.vel, e.owner, attached, e.left_owner, e.tick_count())
    };
    let blocked = OwnerBlock::new(server, owner, left_owner);
    let level = server.entity_level(eid);
    let prev = Vec3::new(pos.x - vel.x, pos.y - vel.y, pos.z - vel.z);
    let margin = mc_physics::spawn_margin(tick_count);
    let sweep = Aabb::new(
        prev.x.min(pos.x), prev.y.min(pos.y), prev.z.min(pos.z),
        prev.x.max(pos.x), prev.y.max(pos.y), prev.z.max(pos.z),
    )
    .inflated_uniform(f64::from(margin) + mc_physics::EPS);
    let mut nearest = f64::INFINITY;
    let mut hit = None;
    // The same nearest-hit comparison as `entity_hit`, in player-map then
    // entity-store order. No per-rocket heap list of candidate boxes.
    let mut consider = |id, bounds: Aabb| {
        if let Some((point, _)) = bounds.inflated_uniform(f64::from(margin)).clip(prev, pos) {
            let dx = point.x - prev.x;
            let dy = point.y - prev.y;
            let dz = point.z - prev.z;
            let distance = dx * dx + dy * dy + dz * dz;
            if distance < nearest {
                nearest = distance;
                hit = Some(id);
            }
        }
    };
    crate::host::find_nearby_player_position(
        server,
        level,
        (sweep.min_x - 0.3, sweep.min_z - 0.3),
        (sweep.max_x + 0.3, sweep.max_z + 0.3),
        |pid, _, _, server| {
            let p = server.players().players.get(&pid)?;
            // `Projectile.canHitEntity` (`Projectile`): skip
            // the owner until `checkLeftOwner` latches, and the attached rider.
            if p.level == level
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && !p.dead
                && p.pos.y + 1.8 >= sweep.min_y
                && p.pos.y <= sweep.max_y
                && attached != Some(pid)
                && !blocked.blocks(server, pid)
            {
                consider(pid, player_aabb(p.pos));
            }
            None::<()>
        },
    );
    for id in server.level_mut(level).entities.nearby_entity_eids_in_order(sweep) {
        let Some(e) = server.entity_of(id) else { continue };
        if id != eid && beichen_state::entity_util::can_be_hit_by_projectile(e) && !blocked.blocks(server, id) {
            consider(id, beichen_state::entity_util::store_box(e));
        }
    }
    hit
}

pub(super) fn firework_explode(server: &mut beichen_state::ServerState, eid: i32) {
    let (pos, owner, explosion_count, attached) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            EntData::Firework {
                owner,
                attached,
                stack,
                ..
            } => (e.feet_pos(), *owner, firework_explosion_count(stack), *attached),
            _ => return,
        }
    };
    // `FireworkRocketEntity.explode` (`FireworkRocketEntity`) sends
    // only event 17. The blast is played client-side in `handleEntityEvent`
    //  as `createFireworks(..., !isSilent())`, so the server sends
    // no blast `Sound` and a silent rocket stays quiet on the client.
    broadcast_entity_event(server, eid, mc_data::entity_event::FIREWORKS_EXPLODE);
    firework_deal_explosion_damage(server, eid, pos, owner, attached, explosion_count);
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// `FireworkRocketEntity.dealExplosionDamage` (`FireworkRocketEntity`). `pos` is the
/// rocket's `position()`, its feet.
pub(super) fn firework_deal_explosion_damage(
    server: &mut beichen_state::ServerState,
    eid: i32,
    pos: Vec3,
    owner: Option<i32>,
    attached: Option<i32>,
    explosion_count: usize,
) {
    let level = server.entity_level(eid);
    if explosion_count == 0 {
        return;
    }
    let amount = 5.0 + explosion_count as f32 * 2.0;
    let ty = damage::damage_type("minecraft:fireworks")
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    let causing_is_player = owner.is_some_and(|o| server.players().players.contains_key(&o));
    let source = || DamageSource {
        ty: ty.clone(),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: Some((pos.x, pos.y, pos.z)),
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    // `attachedToEntity.hurtServer(level, fireworks, 5.0F + explosions.size() * 2)`.
    if let Some(a) = attached {
        firework_hurt(server, a, source(), amount, owner);
    }
    // `this.level().getEntitiesOfClass(LivingEntity.class, boundingBox.inflate(5.0))`
    // (`FireworkRocketEntity`): players and mobs,
    // minus the attached target. `distanceToSqr(target) > 25` is measured from the target's
    // feet (`Entity.distanceToSqr(Entity)`).
    let radius = 5.0;
    let distance_sqr = |feet: Vec3| {
        let (dx, dy, dz) = (feet.x - pos.x, feet.y - pos.y, feet.z - pos.z);
        dx * dx + dy * dy + dz * dz
    };
    let mut targets = Vec::new();
    crate::host::find_nearby_player_position(
        server,
        level,
        (pos.x - radius, pos.z - radius),
        (pos.x + radius, pos.z + radius),
        |pid, _, _, server| {
            let p = server.players().players.get(&pid)?;
            if p.level == level && !p.dead && p.gamemode != beichen_player::GAMEMODE_SPECTATOR && Some(pid) != attached {
                let dist_sq = distance_sqr(p.pos);
                if dist_sq <= radius * radius {
                    let b = beichen_player::movement::player_box(p.pose, p.pos);
                    targets.push((pid, p.pos, b.max_y - b.min_y, dist_sq));
                }
            }
            None::<()>
        },
    );
    let blast = Aabb::new(pos.x, pos.y, pos.z, pos.x, pos.y, pos.z).inflated_uniform(radius);
    for id in server.level_mut(level).entities.nearby_entity_eids_in_order(blast) {
        if Some(id) == attached {
            continue;
        }
        let Some(e) = server.entity_of(id) else { continue };
        let (EntData::Mob(mob), false) = (&e.data, e.removed) else { continue };
        let feet = e.feet_pos();
        let dist_sq = distance_sqr(feet);
        if dist_sq <= radius * radius {
            targets.push((id, feet, f64::from(mob.dims().1), dist_sq));
        }
    }
    for (victim, feet, height, dist_sq) in targets {
        // Two-sample LOS: `target.getY(0.5 * testStep)` is `feet + height * 0.5 * step`.
        let world = &server.level(level).world;
        let getter = PhysicsWorld { world };
        let mut can_see = false;
        for step in 0..2 {
            let to = Vec3::new(feet.x, feet.y + height * 0.5 * step as f64, feet.z);
            if mc_physics::clip_blocks(
                pos,
                to,
                &getter,
                mc_physics::clip::ShapeMode::Collider,
                mc_physics::clip::FluidMode::None,
            )
            .is_none()
            {
                can_see = true;
                break;
            }
        }
        if !can_see {
            continue;
        }
        // `damageAmount * (float)Math.sqrt((5.0 - distanceTo(target)) / 5.0)`.
        let dmg = amount * ((5.0_f64 - dist_sq.sqrt()) / 5.0_f64).sqrt() as f32;
        firework_hurt(server, victim, source(), dmg, owner);
    }
}

/// `LivingEntity.hurtServer` for a firework blast's victim: a player through the player path, a mob
/// through `hurt_mob`.
pub(super) fn firework_hurt(server: &mut beichen_state::ServerState, victim: i32, source: DamageSource<'_>, amount: f32, owner: Option<i32>) {
    if server.players().players.contains_key(&victim) {
        beichen_combat::health::hurt_player_with_attacker(server, victim, source, amount, None, owner);
    } else {
        server.hurt_mob( victim, &source, amount, owner);
    }
}

/// `AreaEffectCloud.serverTick` (`AreaEffectCloud`) via
/// `mc_rules::consumables::{cloud_tick, cloud_apply}`.
pub(super) fn tick_area_effect_cloud(server: &mut beichen_state::ServerState, eid: i32) {
    let (
        age,
        duration,
        radius,
        effects_empty,
        wait_time,
        reapplication_delay,
        radius_on_use,
        radius_per_tick,
        duration_on_use,
        pos,
        level,
    ) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            EntData::AreaCloud {
                age,
                duration,
                radius,
                effects,
                wait_time,
                reapplication_delay,
                radius_on_use,
                radius_per_tick,
                duration_on_use,
                ..
            } => (
                *age,
                *duration,
                *radius,
                effects.is_empty(),
                *wait_time,
                *reapplication_delay,
                *radius_on_use,
                *radius_per_tick,
                *duration_on_use,
                e.pos,
                e.level,
            ),
            _ => return,
        }
    };
    let tick_count = age + 1;
    // `serverTick` (`AreaEffectCloud`): the duration check runs
    // before the waiting write, so a cloud that discards this tick never
    // flips `DATA_WAITING` on its way out.
    if duration != -1 && tick_count - wait_time >= duration {
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }
    // `boolean shouldWait = this.tickCount < this.waitTime; if (isWaiting != shouldWait)
    // this.setWaiting(shouldWait)` (`AreaEffectCloud`): the client renders a
    // waiting cloud's particles without velocity, so the slot must flip on exactly this tick.
    {
        let before = server.entity_of(eid).and_then(|e| e.meta_value_at(9));
        if let Some(e) = server.entity_of_mut(eid) {
            let should_wait = tick_count < wait_time;
            if let EntData::AreaCloud { waiting, .. } = &mut e.data {
                if *waiting != should_wait {
                    *waiting = should_wait;
                }
            }
            e.push_meta_if_changed(9, before);
        }
    }
    // Hologram stand-in: empty effects + zero radius must not discard
    // (plugins use radius-0 clouds as nametags).
    if effects_empty {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::AreaCloud { age: a, .. } = &mut e.data {
                *a = tick_count;
            }
        }
        return;
    }

    // `getEntitiesOfClass(LivingEntity.class, getBoundingBox())` (`AreaEffectCloud`; box =
    // `scalable(radius*2, 0.5)`) on the cloud's level, filtered like the victim test: not
    // `victims.containsKey`, `isAffectedByPotions`, and `canBeAffected` by at least one effect. The
    // horizontal `dist <= radius²` test runs per entity inside the sweep, against the live radius.
    // Entries are `(eid, None)` for a player, `(eid, Some(isInvertedHealAndHarm))` for a store mob.
    let (kind, new_radius) =
        consumables::cloud_tick(tick_count, wait_time, duration, radius, radius_per_tick);
    if kind == consumables::CloudTick::Dead {
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }
    let mut candidates: Vec<(i32, Option<bool>, f64, f64)> = Vec::new();
    if kind == consumables::CloudTick::Apply {
        let r = new_radius as f64;
        let cloud_box = mc_data::math::Aabb::new(
            pos.x - r,
            pos.y - 0.25,
            pos.z - r,
            pos.x + r,
            pos.y + 0.25,
            pos.z + r,
        );
        let mob_targets =
            beichen_state::entity_util::potion_mob_targets_in(server.level_mut(level), &cloud_box);
        let mut nearby_players: Vec<i32> = Vec::new();
        crate::host::find_nearby_player_position(
            server,
            level,
            (cloud_box.min_x - 0.3, cloud_box.min_z - 0.3),
            (cloud_box.max_x + 0.3, cloud_box.max_z + 0.3),
            |pid, _, _, _| {
                nearby_players.push(pid);
                None::<()>
            },
        );
        let srv = &*server;
        let Some((effects_ref, victims_ref)) = srv.entity_of(eid).and_then(|e| match &e.data {
            EntData::AreaCloud { effects, victims, .. } => Some((effects.as_slice(), victims.as_slice())),
            _ => None,
        }) else {
            return;
        };
        let immune = |id: i32| {
            victims_ref
                .iter()
                .any(|(v, until)| *v == id && tick_count < *until)
        };
        let affected_by_any = |ty: Option<mc_data::entity::EntityType>| {
            ty.map(|t| {
                effects_ref
                    .iter()
                    .any(|inst| mc_rules::effects::can_be_affected(t, inst))
            })
            .unwrap_or(true)
        };
        let player_ty = mc_data::entity::EntityType::from_name("minecraft:player");
        if affected_by_any(player_ty) {
            for pid in nearby_players {
                let Some(p) = srv.players().players.get(&pid) else { continue };
                if p.level != level || p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
                    continue;
                }
                if immune(pid)
                    || !cloud_box.intersects(&beichen_combat::health::player_hitbox(p.pos))
                {
                    continue;
                }
                candidates.push((pid, None, p.pos.x, p.pos.z));
            }
        }
        for (mid, mob_box, inverted) in mob_targets {
            if immune(mid) {
                continue;
            }
            let ty = srv.entity_of(mid).and_then(|e| match &e.data {
                EntData::Mob(m) => mc_data::entity::EntityType::from_name(m.type_name()),
                _ => None,
            });
            if !affected_by_any(ty) {
                continue;
            }
            let (cx, cz) = (
                (mob_box.min_x + mob_box.max_x) / 2.0,
                (mob_box.min_z + mob_box.max_z) / 2.0,
            );
            candidates.push((mid, Some(inverted), cx, cz));
        }
    }
    // The sweep (`AreaEffectCloud`): each candidate inside the live radius becomes a victim; then the
    // cloud's `radiusOnUse` and `durationOnUse` apply once for that victim, before the next candidate is tested.
    let mut hits: Vec<(i32, Option<bool>)> = Vec::new();
    let mut radius_now = new_radius;
    let mut duration_now = duration;
    let mut ended = false;
    for (id, inverted, x, z) in candidates {
        let (dx, dz) = (x - pos.x, z - pos.z);
        if dx * dx + dz * dz > (radius_now * radius_now) as f64 {
            continue;
        }
        hits.push((id, inverted));
        match consumables::cloud_radius_on_use(radius_now, radius_on_use) {
            Some(r) => radius_now = r,
            None => {
                ended = true;
                break;
            }
        }
        match consumables::cloud_duration_on_use(duration_now, duration_on_use) {
            Some(d) => duration_now = d,
            None => {
                ended = true;
                break;
            }
        }
    }
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        if let EntData::AreaCloud {
            age: a,
            radius: r,
            duration: d,
            victims: vs,
            ..
        } = &mut e.data
        {
            *a = tick_count;
            *r = radius_now;
            *d = duration_now;
            vs.retain(|(_, until)| tick_count < *until);
            for (id, _) in &hits {
                vs.push((*id, tick_count + reapplication_delay));
            }
        }
        if (radius_now - radius).abs() > 1.0e-6 {
            e.push_meta(EntityDataItem::new(8, EntityDataValue::Float(radius_now)));
            e.meta_rev += 1;
        }
        if ended {
            e.removed = true;
        }
    }
    if kind != consumables::CloudTick::Apply || hits.is_empty() {
        return;
    }
    let effects = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::AreaCloud { effects, .. }) => effects.clone(),
        _ => return,
    };
    let contents = consumables::PotionContents {
        potion: None,
        custom_color: None,
        custom_effects: effects,
        custom_name: None,
    };
    // `applyInstantenousEffect(level, this, getOwner(), entity, amp, 0.5)`
    // (`AreaEffectCloud`): the cloud is always the source, so
    // instant harm is `indirectMagic(cloud, owner)` and the owner is the
    // attacker. A victim hit before the cloud ended still gets its effects.
    let owner = server.entity_of(eid).and_then(|e| e.owner);
    for (v, mob_inverted) in hits {
        use consumables::PotionAction;
        match mob_inverted {
            None => {
                for action in consumables::cloud_apply(&contents, 1.0, false, true) {
                    match action {
                        PotionAction::Apply(inst) => {
                            server.apply_effect_to( v, inst);
                        }
                        PotionAction::Instant(out) => {
                            crate::items::apply_instant(server, v, out, owner)
                        }
                    }
                }
            }
            Some(inverted) => {
                for action in consumables::cloud_apply(&contents, 1.0, inverted, true) {
                    match action {
                        PotionAction::Apply(inst) => {
                            server.apply_effect_mob( v, inst);
                        }
                        PotionAction::Instant(out) => {
                            server.apply_instant_mob( v, out, owner);
                        }
                    }
                }
            }
        }
    }
}

/// Spawn a lingering `AreaEffectCloud` (lingering potions, the dragon's
/// sitting-flaming breath). `owner` is `AreaEffectCloud.setOwner` — the
/// thrower or the dragon; it drives indirect-magic attribution and the
/// dragon's-breath bottle check (`BottleItem`).
pub fn spawn_area_effect_cloud(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    effects: Vec<MobEffectInstance>,
    radius: f32,
    duration: i32,
    owner: Option<i32>,
) -> i32 {
    spawn_entity(
        server,
        level,
        lingering_cloud_data(effects, radius, duration, owner),
        pos,
        Vec3::default(),
        0.0,
        0.0,
        owner,
    )
}

/// `Creeper.spawnLingeringCloud` (`Creeper`): an
/// `AreaEffectCloud` carrying the creeper's own active effects, radius 2.5,
/// `radiusOnUse` -0.5, `waitTime` 10, duration 300, `radiusPerTick =
/// -radius / duration` and owner = the creeper.
pub fn spawn_creeper_cloud(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    effects: Vec<MobEffectInstance>,
    owner: i32,
) -> i32 {
    let duration = 300;
    let radius = 2.5f32;
    let mut data = lingering_cloud_data(effects, radius, duration, Some(owner));
    if let EntData::AreaCloud {
        radius_on_use,
        wait_time,
        radius_per_tick,
        ..
    } = &mut data
    {
        *radius_on_use = -0.5;
        *wait_time = 10;
        *radius_per_tick = -radius / duration as f32;
    }
    spawn_entity(
        server,
        level,
        data,
        pos,
        Vec3::default(),
        0.0,
        0.0,
        Some(owner),
    )
}

#[cfg(test)]
mod tests {
    use super::firework_flight_duration;
    use mc_protocol::item::{DataComponentPatch, ItemStack};

    #[test]
    fn removed_fireworks_component_clears_default_flight_duration() {
        let mut rocket = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:firework_rocket").expect("firework_rocket"),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        assert_eq!(firework_flight_duration(&rocket), 1);
        rocket.patch.removed_mut().push(mc_data::components::FIREWORKS);
        assert_eq!(firework_flight_duration(&rocket), 0);
    }
}

