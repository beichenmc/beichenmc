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
// Throwables (ThrowableProjectile + wind charge; potion gravity variants)
// ---------------------------------------------------------------------------

/// `ThrowableProjectile.tick` post-step: entity hit first (nearest), then
/// block hit, then despawn at high life.
/// `LlamaSpit.tick` (`LlamaSpit`): age, face along motion,
/// then `hitTargetOrDeflectSelf(getHitResultOnMoveVector())` — the first
/// living entity in the swept box takes 1.0 `spit` damage — and discard
/// on a block hit, inside a solid block, or in water.
pub(super) fn tick_llama_spit(server: &mut beichen_state::ServerState, eid: i32, pre_pos: Vec3, pre_vel: Vec3, result: &mc_physics::StepResult) {
    // `LlamaSpit.tick` runs `super.tick()` first (`LlamaSpit`): `checkLeftOwner` on the tick-start box.
    check_left_owner(server, eid, pre_pos, pre_vel);
    // `super.tick()` (`LlamaSpit`) runs `updateFluidInteraction` before `updateRotation`: the currents apply first.
    crate::fluid_push::projectile(server, eid, true, pre_pos);
    {
        let Some(e) = server.entity_of_mut(eid) else {
            return;
        };
        match &mut e.data {
            EntData::LlamaSpit { life, .. } => *life += 1,
            _ => return,
        }
        // `Projectile.updateRotation()` (`LlamaSpit`).
        let sp2 = e.vel.x * e.vel.x + e.vel.z * e.vel.z;
        if sp2 > 1e-8 {
            e.y_rot = (mc_rules::mth::atan2(e.vel.x, e.vel.z) * 57.2957763671875) as f32;
            e.x_rot = (mc_rules::mth::atan2(e.vel.y, sp2.sqrt()) * 57.2957763671875) as f32;
        }
    }
    // `hitTargetOrDeflectSelf(getHitResultOnMoveVector())` (`LlamaSpit`): the nearest living
    // entity the move vector crosses (the owner is excluded via `canHitEntity`) is hit, unless a
    // breeze deflects it. A deflected spit keeps flying: no `onHit`, and no block hit this tick.
    let entity = spit_entity_hit(server, eid);
    let deflected =
        entity.is_some_and(|victim| server.breeze_deflect_entity_hit( eid, victim));
    if let Some(victim) = entity.filter(|_| !deflected) {
        // `Projectile.onHit` ENTITY arm (`Projectile`).
        projectile_land(server, eid, Some(victim), None);
        let (owner, _) = {
            let Some(e) = server.entity_of(eid) else {
                return;
            };
            (e.owner, e.pos)
        };
        let src = beichen_combat::health::mk_simple_source("minecraft:spit");
        if server.players().players.contains_key(&victim) {
            beichen_combat::health::hurt_player(server, victim, src, 1.0, None);
        } else {
            server.hurt_mob( victim, &src, 1.0, owner);
        }
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }
    if !deflected && result.block_hit.is_some() {
        // `onHitBlock` → discard; `Projectile.onHit` BLOCK arm
        // (`Projectile`) first.
        projectile_land(server, eid, None, result.block_hit.map(|h| h.pos));
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }
    // `isInWater` → discard.
    let in_water = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        let pos = block_pos_of(e.pos);
        let state = server.level(e.level).world.block_state(pos);
        let phys = state.physics();
        // `Entity.isInWater` = the `#water` fluid (`WATER` 1 in 26.4 `BlockStatePhysics::fluid_type`).
        beichen_world::fluid::FluidKind::from_id(phys.fluid_type)
            == Some(beichen_world::fluid::FluidKind::WATER)
    };
    if in_water {
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
    }
}

/// `ProjectileUtil.getEntityHitResult` over the spit's move vector:
/// every living entity whose box the swept spit box crosses, nearest
/// first (players and mobs; the owner is skipped until it has left, `Projectile.canHitEntity`).
pub(super) fn spit_entity_hit(server: &mut beichen_state::ServerState, eid: i32) -> Option<i32> {
    let (pos, vel, owner, left_owner, tick_count, level) = {
        let e = server.entity_of(eid)?;
        (e.pos, e.vel, e.owner, e.left_owner, e.tick_count(), e.level)
    };
    let prev = Vec3::new(pos.x - vel.x, pos.y - vel.y, pos.z - vel.z);
    let margin = mc_physics::spawn_margin(tick_count) as f64;
    let sweep = mc_data::math::Aabb::new(
        prev.x.min(pos.x) - 0.125 - margin,
        prev.y.min(pos.y) - 0.125 - margin,
        prev.z.min(pos.z) - 0.125 - margin,
        prev.x.max(pos.x) + 0.125 + margin,
        prev.y.max(pos.y) + 0.125 + margin,
        prev.z.max(pos.z) + 0.125 + margin,
    );
    let nearby = server.level_mut(level).entities.nearby_entity_eids_in_order(sweep);
    let blocked = OwnerBlock::new(server, owner, left_owner);
    let mut best: Option<(i32, f64)> = None;
    {
        let srv = &*server;
        let entities = &srv.level(level).entities;
        for id in nearby {
            let Some(e) = entities.get(id) else { continue };
            if e.removed || e.eid == eid || blocked.blocks(srv, e.eid) {
                continue;
            }
            if !e.kind.is_mob() {
                continue;
            }
            if !crate::vehicle::entity_aabb_of(e.kind, e.pos).intersects(&sweep) {
                continue;
            }
            let dd = (e.pos.x - pos.x).powi(2) + (e.pos.y - pos.y).powi(2) + (e.pos.z - pos.z).powi(2);
            if best.map(|(_, b)| dd < b).unwrap_or(true) {
                best = Some((e.eid, dd));
            }
        }
    }
    crate::host::find_nearby_player_position(
        server,
        level,
        (sweep.min_x - 0.3, sweep.min_z - 0.3),
        (sweep.max_x + 0.3, sweep.max_z + 0.3),
        |pid, _, _, srv| {
            let p = srv.players().players.get(&pid)?;
            if p.level != level
                || p.dead
                || p.pos.y + 1.8 < sweep.min_y
                || p.pos.y > sweep.max_y
                || blocked.blocks(srv, p.eid)
                || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
            {
                return None::<()>;
            }
            if !beichen_combat::health::player_hitbox(p.pos).intersects(&sweep) {
                return None::<()>;
            }
            let dd = (p.pos.x - pos.x).powi(2) + (p.pos.y - pos.y).powi(2) + (p.pos.z - pos.z).powi(2);
            if best.map(|(_, b)| dd < b).unwrap_or(true) {
                best = Some((p.eid, dd));
            }
            None::<()>
        },
    );
    best.map(|(eid, _)| eid)
}

pub(super) fn tick_throwable(server: &mut beichen_state::ServerState, eid: i32, result: &mc_physics::StepResult, pre_pos: Vec3) {
    // Age.
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        match &mut e.data {
            EntData::Throwable { life, .. } => *life += 1,
            _ => return,
        }
    }
    // Face along motion (`Projectile.updateRotation`, `Projectile`): the movement after the step, lerped
    // from the stored rotation (`mc_rules::projectile::facing`).
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        (e.x_rot, e.y_rot) = mc_rules::projectile::facing(e.x_rot, e.y_rot, e.vel);
    }
    // `super.tick()` (ThrowableProjectile) runs `updateFluidInteraction` after `updateRotation`.
    crate::fluid_push::projectile(server, eid, true, pre_pos);
    // Entity hit wins over block hit at equal distance (vanilla resolves
    // nearest of the two; entity scan first is the common case).
    let entity = throwable_entity_hit(server, eid);
    let deflected = entity.is_some_and(|(victim, _)| {
        server.breeze_deflect_entity_hit( eid, victim)
    });
    // `Projectile.checkLeftOwner` runs in `super.tick()`, after the hit query and the move
    // (`ThrowableProjectile.tick`, `ThrowableProjectile`): the query above read last tick's
    // latch, and the box tested here is this tick's end position.
    if let Some((pos, vel)) = server.entity_of(eid).map(|e| (e.pos, e.vel)) {
        check_left_owner(server, eid, pos, vel);
    }
    if let Some((victim, location)) = entity.filter(|_| !deflected) {
        throwable_hit_entity(server, eid, victim, location, pre_pos);
        return;
    }
    if let Some(hit) = result.block_hit.clone().filter(|_| !deflected) {
        throwable_hit_block(server, eid, hit, pre_pos);
        return;
    }
    // `ThrownEnderpearl.tick`'s ticket arm (`ThrownEnderpearl`):
    // while the pearl is alive and its owner is a `ServerPlayer`, place the
    // `ENDER_PEARL` ticket at the pearl's chunk
    // (`ServerPlayer.registerAndUpdateEnderPearlTicket` →
    // `placeEnderPearlTicket`, `ServerPlayer`, radius 2) and
    // `resetEmptyTime` on the pearl's level.
    //
    // Vanilla re-arms on a 39-tick countdown and on a chunk crossing; placing
    // every tick is the same observable (the ticket is always live while the
    // pearl flies, `addTicket` on a live ticket only resets `ticksLeft`,
    // `TicketStorage`) and costs one map probe per pearl per
    // tick — the chunk loads only happen when the ticket chunk is new.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Throwable {
            kind: ThrowableKind::EnderPearl,
            ..
        })
    ) {
        let alive_owner = server
            .entity_of(eid)
            .and_then(|e| e.owner)
            .filter(|o| server.players().players.contains_key(o));
        if let Some(_owner) = alive_owner {
            let (pos, lvl) = match server.entity_of(eid) {
                Some(e) => (e.pos, e.level),
                None => return,
            };
            let cp = chunk_pos_of(pos);
            server.worlds_mut().levels[lvl.0 as usize]
                .world
                .place_ender_pearl_ticket(cp);
            // `ServerPlayer.registerAndUpdateEnderPearlTicket` →
            // `enderPearlLevel.resetEmptyTime()` (`ServerPlayer`).
            server.worlds_mut().levels[lvl.0 as usize].reset_empty_time();
        }
    }
    // Snowball/egg/pearl despawn after ~1200 ticks in flight (vanilla has
    // no hard cap for throwables, but unloaded-chunk leaks are worse;
    // potions break on first contact anyway — keep a generous cap).
    let life = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Throwable { life, .. }) => *life,
        _ => return,
    };
    if life > 1200 {
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
    }
}

/// `ProjectileUtil.getEntityHitResult` (`ProjectileUtil`)
/// queries the projectile's own level. Players precede store entities here; nearest hit wins.
/// The exact clip point is `HitResult.getLocation()`, where `ThrownExperienceBottle.onHit` awards XP.
pub(super) fn throwable_entity_hit(server: &mut beichen_state::ServerState, eid: i32) -> Option<(i32, Vec3)> {
    let (pos, vel, owner, left_owner, tick_count, wind_charge) = {
        let e = server.entity_of(eid)?;
        let wind_charge = matches!(
            &e.data,
            EntData::Throwable { kind: ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge, .. }
        );
        (e.pos, e.vel, e.owner, e.left_owner, e.tick_count(), wind_charge)
    };
    let level = server.entity_level(eid);
    let prev = Vec3::new(pos.x - vel.x, pos.y - vel.y, pos.z - vel.z);
    let margin = f64::from(mc_physics::spawn_margin(tick_count));
    let sweep = Aabb::new(
        prev.x.min(pos.x),
        prev.y.min(pos.y),
        prev.z.min(pos.z),
        prev.x.max(pos.x),
        prev.y.max(pos.y),
        prev.z.max(pos.z),
    )
    .inflated_uniform(margin + mc_physics::EPS);
    let nearby = server.level_mut(level).entities.nearby_entity_eids_in_order(sweep);
    let blocked = OwnerBlock::new(server, owner, left_owner);
    let mut nearest = f64::INFINITY;
    let mut hit: Option<(i32, Vec3)> = None;
    let mut consider = |id: i32, bounds: Aabb| {
        if let Some((point, _)) = bounds.inflated_uniform(margin).clip(prev, pos) {
            let dx = point.x - prev.x;
            let dy = point.y - prev.y;
            let dz = point.z - prev.z;
            let distance = dx * dx + dy * dy + dz * dz;
            if distance < nearest {
                nearest = distance;
                hit = Some((id, point));
            }
        }
    };
    crate::host::find_nearby_player_position(
        server,
        level,
        (sweep.min_x - 0.3, sweep.min_z - 0.3),
        (sweep.max_x + 0.3, sweep.max_z + 0.3),
        |pid, _, _, srv| {
            let p = srv.players().players.get(&pid)?;
            if p.level == level
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && !p.dead
                && p.pos.y + 1.8 >= sweep.min_y
                && p.pos.y <= sweep.max_y
                && !blocked.blocks(srv, pid)
            {
                consider(pid, player_aabb(p.pos));
            }
            None::<()>
        },
    );
    let srv = &*server;
    let entities = &srv.level(level).entities;
    for id in nearby {
        let Some(e) = entities.get(id) else { continue };
        if e.eid == eid || blocked.blocks(srv, e.eid) {
            continue;
        }
        if wind_charge && matches!(e.data, EntData::Crystal(_)) {
            continue;
        }
        if !beichen_state::entity_util::can_be_hit_by_projectile(e) {
            continue;
        }
        consider(e.eid, beichen_state::entity_util::store_box(e));
    }
    hit
}

/// Per-kind `onHitEntity` for throwables. `location` is the entity clip's
/// exact point (`HitResult.getLocation()`); `old_pos` is the entity's
/// position at the start of the tick (`Entity.oldPosition`,
/// `Entity`, set by `commonTick` before the move,
/// `Entity`) — the pearl's teleport destination.
pub(super) fn throwable_hit_entity(server: &mut beichen_state::ServerState, eid: i32, victim: i32, location: Vec3, old_pos: Vec3) {
    // `Projectile.onHit` ENTITY arm (`Projectile`).
    projectile_land(server, eid, Some(victim), None);
    let level = server.entity_level(eid);
    let (kind, owner, pos) = match server.entity_of(eid).map(|e| (&e.data, e.owner, e.owner_uuid.as_deref().copied(), e.feet_pos())) {
        Some((EntData::Throwable { kind, .. }, owner, owner_uuid, pos)) => {
            let resolved = owner.or_else(|| resolve_owner_uuid(server, owner_uuid));
            (*kind, resolved, pos)
        }
        _ => return,
    };
    let causing_is_player = owner.and_then(|o| server.players().players.get(&o)).is_some();
    match kind {
        ThrowableKind::Snowball => {
            // `Snowball.onHitEntity`: 3 vs blaze, else 0
            // (`damageSources().thrown(this, owner)`).
            let ty = damage::damage_type("minecraft:thrown")
                .or_else(|| damage::damage_type("minecraft:generic"))
                .unwrap();
            let amount = match server.entity_of(victim).map(|e| &e.data) {
                Some(EntData::Mob(mob)) if mob.type_name() == "minecraft:blaze" => 3.0,
                _ => 0.0,
            };
            // `DamageSources.thrown(this, owner)` (`Snowball`): the thrower is the causing entity.
            let causing = owner.map(|o| mc_rules::enchant::EntityQuery {
                entity_type_name: Some(if server.players().players.contains_key(&o) {
                    "minecraft:player"
                } else {
                    server.entity_of(o).map(|e| e.kind.type_name()).unwrap_or("minecraft:player")
                }),
                is_player: causing_is_player,
                ..Default::default()
            });
            hurt_projectile_victim(
                server,
                victim,
                &DamageSource {
                    ty,
                    causing,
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
                },
                amount,
                owner,
            );
            if let Some(shooter) = owner
                && server.listens(beichen_state::hooks::EventKind::ProjectileHit)
            {
                let mut g = server.take_game_slot();
                if let Some(g) = g.as_mut() {
                    g.on_projectile_hit(server.as_host_ops_mut(), shooter, victim);
                }
                let _ = server.swap_game_slot(g);
            }
            broadcast_entity_event(server, eid, mc_data::entity_event::DEATH); // snowball poof
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
        ThrowableKind::IceBall => {
            // `IceBall.onHitEntity` (26.4 public specs): damage scales
            // with travel speed — `ceil(1.3 * |velocity|)` (blocks per
            // tick) — plus knockback, through a `thrown` source whose
            // causing entity is the thrower.
            let ty = damage::damage_type("minecraft:thrown")
                .or_else(|| damage::damage_type("minecraft:generic"))
                .unwrap();
            let speed = server
                .entity_of(eid)
                .map(|e| (e.vel.x * e.vel.x + e.vel.y * e.vel.y + e.vel.z * e.vel.z).sqrt())
                .unwrap_or(0.0);
            let amount = (speed * 1.3).ceil() as f32;
            let causing = owner.map(|o| mc_rules::enchant::EntityQuery {
                entity_type_name: Some(if server.players().players.contains_key(&o) {
                    "minecraft:player"
                } else {
                    server.entity_of(o).map(|e| e.kind.type_name()).unwrap_or("minecraft:player")
                }),
                is_player: causing_is_player,
                ..Default::default()
            });
            hurt_projectile_victim(
                server,
                victim,
                &DamageSource {
                    ty,
                    causing,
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
                },
                amount,
                owner,
            );
            if let Some(shooter) = owner
                && server.listens(beichen_state::hooks::EventKind::ProjectileHit)
            {
                let mut g = server.take_game_slot();
                if let Some(g) = g.as_mut() {
                    g.on_projectile_hit(server.as_host_ops_mut(), shooter, victim);
                }
                let _ = server.swap_game_slot(g);
            }
            broadcast_entity_event(server, eid, mc_data::entity_event::DEATH);
            broadcast_sound(
                server,
                level,
                "minecraft:entity.ice_ball.break",
                location,
                SoundSource::Neutral,
                0.5,
                0.5,
            );
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
        ThrowableKind::Egg => {
            let ty = damage::damage_type("minecraft:thrown")
                .or_else(|| damage::damage_type("minecraft:generic"))
                .unwrap();
            // `DamageSources.thrown(this, owner)` (`ThrownEgg`): the thrower is the causing entity.
            let causing = owner.map(|o| mc_rules::enchant::EntityQuery {
                entity_type_name: Some(if server.players().players.contains_key(&o) {
                    "minecraft:player"
                } else {
                    server.entity_of(o).map(|e| e.kind.type_name()).unwrap_or("minecraft:player")
                }),
                is_player: causing_is_player,
                ..Default::default()
            });
            hurt_projectile_victim(
                server,
                victim,
                &DamageSource {
                    ty,
                    causing,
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
                },
                0.0,
                owner,
            );
            // `ProjectileHitEvent` fires for egg entity hits too
            // (`ThrownEgg.onHitEntity` → `hitTargetOrDeflectSelf`) — the
            // SWITCHEROO scenario hook must see them like snowballs.
            if let Some(shooter) = owner
                && server.listens(beichen_state::hooks::EventKind::ProjectileHit)
            {
                let mut g = server.take_game_slot();
                if let Some(g) = g.as_mut() {
                    g.on_projectile_hit(server.as_host_ops_mut(), shooter, victim);
                }
                let _ = server.swap_game_slot(g);
            }
            // `ThrownEgg.onHit` (`ThrownEgg`): the hatch roll runs
            // for entity hits too (`onHitEntity` is dispatched from
            // `super.onHit` before it), then event 3 + discard.
            egg_hatch(server, eid);
            broadcast_entity_event(server, eid, mc_data::entity_event::DEATH);
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
        ThrowableKind::EnderPearl => {
            // `ThrownEnderpearl.onHitEntity`: 0 damage, then teleport.
            let ty = damage::damage_type("minecraft:thrown")
                .or_else(|| damage::damage_type("minecraft:generic"))
                .unwrap();
            hurt_projectile_victim(
                server,
                victim,
                &DamageSource {
                    ty,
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
                },
                0.0,
                owner,
            );
            if let Some(shooter) = owner
                && server.listens(beichen_state::hooks::EventKind::ProjectileHit)
            {
                let mut g = server.take_game_slot();
                if let Some(g) = g.as_mut() {
                    g.on_projectile_hit(server.as_host_ops_mut(), shooter, victim);
                }
                let _ = server.swap_game_slot(g);
            }
            throwable_hit_entity_pearl_tp(server, eid, old_pos);
        }
        ThrowableKind::ThrownPotion | ThrowableKind::LingeringPotion => {
            splash_potion_hit(server, eid, location, Some(victim), None);
        }
        ThrowableKind::ThrownExpBottle => {
            // `ThrownExperienceBottle.onHit` (`ThrownExperienceBottle`):
            // an entity hit awards along `getDeltaMovement().scale(-1.0)` at the
            // clip's exact location.
            let velocity = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
            experience_bottle_break(
                server,
                eid,
                location,
                Vec3::new(-velocity.x, -velocity.y, -velocity.z),
            );
        }
        ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge => {
            // `AbstractWindCharge.onHitEntity` hurts the struck
            // entity for a flat 1.0 BEFORE the burst, then explodes:
            // `DamageSource source = this.damageSources().windCharge(this, owner);
            //  if (entity.hurtServer(serverLevel, source, 1.0F) && entity instanceof
            //  LivingEntity mob) EnchantmentHelper.doPostAttackEffects(...);
            //  this.explode(this.position());`
            //
            // The burst itself never damages: its calculator has
            // `damagesEntities` false (`WindCharge`,
            // `AbstractWindCharge`), so this direct hit is the
            // whole damage of the projectile. Both wind-charge kinds share
            // the body; only the burst radius and knockback differ
            // (`WindCharge.RADIUS` 1.2 vs `BreezeWindCharge.RADIUS` 3.0).
            let ty = damage::damage_type("minecraft:wind_charge")
                .or_else(|| damage::damage_type("minecraft:generic"))
                .unwrap();
            // `AbstractWindCharge.onHitEntity` (`AbstractWindCharge`): `owner.setLastHurtMob(entity)` before the hit.
            // A player's own thrown wind charge must not deal direct self-damage (0.0 on self; 1.0 on other targets).
            let self_hit_player_charge =
                matches!(kind, ThrowableKind::WindCharge) && owner == Some(victim);
            if !self_hit_player_charge {
                if let Some(o) = owner {
                    server.set_last_hurt_mob( o, victim);
                }
                hurt_projectile_victim(
                    server,
                    victim,
                    &DamageSource {
                        ty,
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
                    },
                    1.0,
                    owner,
                );
            }
            // `AbstractWindCharge.onHitEntity` (`AbstractWindCharge`): `this.explode(this.position())` at the
            // entity hit's location, not the charge's pre-move position.
            wind_charge_burst(server, level, location, kind, eid, owner);
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
    }
}

/// Per-kind `onHitBlock` for throwables. `old_pos` is the entity's
/// position at the start of the tick (`Entity.oldPosition`, `Entity`).
pub(super) fn throwable_hit_block(server: &mut beichen_state::ServerState, eid: i32, hit: mc_physics::BlockHit, old_pos: Vec3) {
    let at = hit.pos;
    // `Projectile.onHit` BLOCK arm (`Projectile`).
    projectile_land(server, eid, None, Some(at));
    // `Projectile.onHitBlock` (`Projectile`) runs the block's
    // `onProjectileHit` hook before the per-kind body, with the clip's exact location and
    // face (`BlockHitResult.getLocation()/getDirection()`), which
    // `TargetBlock.getRedstoneStrength` reads.
    let hit_vel = server.entity_of(eid).map(|e| e.vel).unwrap_or_default();
    block_on_projectile_hit_with_location(
        server,
        eid,
        at,
        Some(hit.location),
        Some(hit.face),
        hit_vel,
    );
    let level = server.entity_level(eid);
    let (kind, owner, item_name) =
        match server.entity_of(eid).map(|e| (&e.data, e.owner)) {
            Some((EntData::Throwable { kind, stack, .. }, owner)) => {
                (*kind, owner, stack.item.name())
            }
            _ => return,
        };
    // `ProjectileHitEvent` block half — mode hook (snowball block drops /
    // cobweb balls / mystery eggs) before the per-kind `onHitBlock` runs.
    if server.listens(beichen_state::hooks::EventKind::ProjectileHitBlock) {
        let shooter = owner.and_then(|o| {
            if server.players().players.contains_key(&o) {
                Some(o)
            } else {
                None
            }
        });
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            g.on_projectile_hit_block(server.as_host_ops_mut(), shooter, at, item_name);
        }
        let _ = server.swap_game_slot(g);
    }
    match kind {
        ThrowableKind::Snowball => {
            broadcast_entity_event(server, eid, mc_data::entity_event::DEATH); // poof
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
        ThrowableKind::IceBall => {
            // `IceBall.onHit` (26.4): breaks on block impact with the
            // particle event and break sound, then discards.
            broadcast_entity_event(server, eid, mc_data::entity_event::DEATH);
            broadcast_sound(
                server,
                level,
                "minecraft:entity.ice_ball.break",
                hit.location,
                SoundSource::Neutral,
                0.5,
                0.5,
            );
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
        ThrowableKind::Egg => {
            // `ThrownEgg.onHit` (`ThrownEgg`) — hatch roll, then
            // event 3 + discard.
            egg_hatch(server, eid);
            broadcast_entity_event(server, eid, mc_data::entity_event::DEATH); // poof
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
        ThrowableKind::EnderPearl => {
            // `ThrownEnderpearl.onHit` (`ThrownEnderpearl`): the owner
            // teleports to the pearl's `oldPosition()` — its position at the
            // start of the tick — for block AND entity hits, border hits
            // included (the clipped step leaves `oldPosition` inside the
            // border, the same place `hit.location` put it).
            let half_y = server
                .entity_of(eid)
                .map(|e| mc_physics::Kinematics::default_half_extents(e.kind.type_name()).y)
                .unwrap_or(0.125);
            pearl_teleport(server, eid, Vec3::new(old_pos.x, old_pos.y - half_y, old_pos.z));
        }
        ThrowableKind::ThrownPotion | ThrowableKind::LingeringPotion => {
            splash_potion_hit(server, eid, hit.location, None, Some((hit.pos, hit.face)));
        }
        ThrowableKind::ThrownExpBottle => {
            // `ThrownExperienceBottle.onHit` (`ThrownExperienceBottle`):
            // a block hit awards along `getDirection().getUnitVec3()` at the
            // clip's exact location.
            let (dx, dy, dz) = hit.face.step();
            experience_bottle_break(
                server,
                eid,
                hit.location,
                Vec3::new(dx as f64, dy as f64, dz as f64),
            );
        }
        ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge => {
            // `AbstractWindCharge.onHitBlock` (`AbstractWindCharge`): the burst is at the clip location
            // plus `Vec3.atLowerCornerOf(normal) * 0.25` (`scaledNormal`).
            let (dx, dy, dz) = hit.face.step();
            let burst = Vec3::new(hit.location.x + dx as f64 * 0.25, hit.location.y + dy as f64 * 0.25, hit.location.z + dz as f64 * 0.25);
            wind_charge_burst(server, level, burst, kind, eid, owner);
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
        }
    }
}

/// `ThrownEgg.onHit`'s hatch (`ThrownEgg`): a
/// `random.nextInt(8) == 0` roll spawns 1 baby chicken (a `nextInt(32) == 0`
/// sub-roll spawns 4) at the egg, each taking the stack's `chicken_variant`
/// component (`ThrownEgg`), gated on the chicken fitting the space
/// (`fudgePositionAfterSizeChange(ZERO_SIZED_DIMENSIONS)`,
/// `Entity`).
pub(super) fn egg_hatch(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let (pos, y_rot, stack) = match server.entity_of(eid).map(|e| (&e.data, e.y_rot, e.pos)) {
        Some((EntData::Throwable { stack, .. }, y_rot, pos)) => (pos, y_rot, stack.clone()),
        _ => return,
    };
    // `ThrownEgg.onHit` (`ThrownEgg`): `random.nextInt(8) == 0` hatches; only then does
    // `random.nextInt(32) == 0` make it four. The second draw happens only after a hatch, as in vanilla
    // (`mc_rules::projectile::egg_hatch_count` runs both rolls on the egg's own stream).
    let Some(count) = server.entity_random(eid).map(|r| mc_rules::projectile::egg_hatch_count(r)) else {
        return;
    };
    if count == 0 {
        return;
    }
    let variant = hatch_chicken_variant(&stack);
    // `chicken.snapTo(this.getX(), this.getY(), this.getZ(), this.getYRot(),
    // 0.0F)` (`ThrownEgg`) then
    // `fudgePositionAfterSizeChange(ZERO_SIZED_DIMENSIONS)`
    // (`ThrownEgg`, `Entity`): with the zero-sized
    // old dimensions `oldCenter` is the egg's position (the store CENTER —
    // at the block-face hit it is the face point, the vanilla `position()`
    // value), and `Level.findFreePosition` (`CollisionGetter`)
    // places the chicken's 0.4 x 0.7 x 0.4 box at the free center closest to
    // it inside `AABB.ofSize(oldCenter, 0.4, 0.7, 0.4)`.
    for _ in 0..count {
        let Some(center) = chicken_fit_center(server, level, pos) else {
            break;
        };
        // `findFreePosition` returns the box CENTER and the store keeps
        // centers; the summon seam wants feet (`center - 0.35`).
        let feet = Vec3::new(center.x, center.y - 0.35, center.z);
        // `EntityTypes.CHICKEN.create(level, EntitySpawnReason.TRIGGERED)`
        // (`ThrownEgg`) — no `finalizeSpawn`, so the variant comes
        // from the item, not the biome.
        let Some(chicken) =
            server.summon_mob_raw( level, "minecraft:chicken", feet)
        else {
            break;
        };
        // `chicken.setAge(-24000)` (`ThrownEgg`) — baby. The age write queues the synched baby flag, so a client
        // that already got the spawn packet (`summon_mob_raw` sends it) sees the baby.
        server.set_mob_age_synced( chicken, -24000);
        if let (Some(v), Some(EntData::Mob(m))) = (&variant, server.entity_of_mut(chicken).map(|e| &mut e.data)) {
            if let MobVariant::Chicken { variant, .. } = &mut m.variant {
                *variant = Some(v.clone());
            }
        }
        if let Some(e) = server.entity_of_mut(chicken) {
            e.y_rot = y_rot;
            e.x_rot = 0.0;
        }
    }
}

/// A 0.05 lattice of box-centre offsets inside `±range` per axis, nearest to
/// the preferred centre first. The sampled stand-in for
/// `VoxelShape.closestPointTo(preferred)` over `CollisionGetter.findFreePosition`'s
/// free-centre set (`CollisionGetter`).
pub fn lattice_offsets(range: (f64, f64, f64)) -> Vec<(f64, f64, f64)> {
    let mut v = Vec::new();
    let mut y = -range.1;
    while y <= range.1 + 1e-9 {
        let mut x = -range.0;
        while x <= range.0 + 1e-9 {
            let mut z = -range.2;
            while z <= range.2 + 1e-9 {
                v.push((x, y, z));
                z += 0.05;
            }
            x += 0.05;
        }
        y += 0.05;
    }
    v.sort_by(|a, b| {
        let da = a.0 * a.0 + a.1 * a.1 + a.2 * a.2;
        let db = b.0 * b.0 + b.1 * b.1 + b.2 * b.2;
        da.partial_cmp(&db).unwrap()
    });
    v
}

/// `CollisionGetter.findFreePosition` (`CollisionGetter`): the
/// centre of the `w` x `h` x `w` box closest to `preferred` among the
/// collision-free centres inside the allowed-centres box the caller names by
/// its lattice `offsets`. Vanilla intersects the allowed box with the free
/// set exactly; the port walks a 0.05 lattice, nearest first — the same
/// approximation the egg hatch already uses.
pub fn find_free_center(
    world: &beichen_world::World,
    preferred: Vec3,
    w: f64,
    h: f64,
    offsets: &[(f64, f64, f64)],
) -> Option<Vec3> {
    for &(x, y, z) in offsets {
        let center = Vec3::new(preferred.x + x, preferred.y + y, preferred.z + z);
        let box_ = Aabb::new(
            center.x - w / 2.0,
            center.y - h / 2.0,
            center.z - w / 2.0,
            center.x + w / 2.0,
            center.y + h / 2.0,
            center.z + w / 2.0,
        );
        if beichen_state::entity_util::no_collision_in_world(world, box_) {
            return Some(center);
        }
    }
    None
}

/// The free chicken-box centre `Level.findFreePosition`
/// (`CollisionGetter`) picks inside
/// `AABB.ofSize(oldCenter, 0.4, 0.7, 0.4)`: the point closest to `preferred`
/// whose 0.4 x 0.7 x 0.4 box is collision-free (`Shapes.closestPointTo`).
pub(super) fn chicken_fit_center(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    preferred: Vec3,
) -> Option<Vec3> {
    static OFFSETS: std::sync::LazyLock<Vec<(f64, f64, f64)>> =
        std::sync::LazyLock::new(|| lattice_offsets((0.2, 0.35, 0.2)));
    find_free_center(&server.level(level).world, preferred, 0.4, 0.7, &OFFSETS)
}

/// The hatch chicken's variant (`ThrownEgg` → `Chicken.setVariant`):
/// the stack's `chicken/variant` component when present
/// (`DataComponents.CHICKEN_VARIANT`, a plain holder-registry VarInt entry id
/// = `DataComponent::RegistryEntry`), else the `delayedHolderComponent` default
/// of the item (`Items`: egg → temperate, blue_egg → cold,
/// brown_egg → warm — the component is code-set and absent from the dumped
/// `items.json`).
pub(super) fn hatch_chicken_variant(stack: &ItemStack) -> Option<String> {
    if let Some(DataComponent::RegistryEntry(id)) = stack.patch.get_named("chicken/variant") {
        // `chicken_variant` is a data-driven registry, so its entries come from
        // `mc_data::synced` (not the built-in `mc_data::registry` tables).
        let name = mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:chicken_variant")
            .and_then(|r| r.entries.get(usize::try_from(*id).ok()?).copied());
        if let Some(name) = name {
            return Some(name.to_string());
        }
    }
    match stack.item.name() {
        "minecraft:blue_egg" => Some("minecraft:cold".to_string()),
        "minecraft:brown_egg" => Some("minecraft:warm".to_string()),
        _ => Some("minecraft:temperate".to_string()),
    }
}

/// Ender pearl teleport shared by entity-hit and block-hit paths.
/// `ThrownEnderpearl.onHit`: teleport owner to the pearl's old position,
/// 5.0 `ender_pearl` fall damage (`EnderPearl` — `hurt(enderPearl,
/// 5.0F)` after `teleport`), pearl particles via event 46? (we use the
/// `level_event` 2003 splash + sound).
pub(super) fn throwable_hit_entity_pearl_tp(server: &mut beichen_state::ServerState, eid: i32, old_pos: Vec3) {
    // `old_pos` is the store CENTER at tick start; `Entity.oldPosition()` is
    // the feet position (`Entity`).
    let half_y = server
        .entity_of(eid)
        .map(|e| mc_physics::Kinematics::default_half_extents(e.kind.type_name()).y)
        .unwrap_or(0.125);
    pearl_teleport(server, eid, Vec3::new(old_pos.x, old_pos.y - half_y, old_pos.z));
}

/// `ThrownEnderpearl.isAllowedToTeleportOwner` (`ThrownEnderpearl`)
/// for a non-player owner: same dimension → `isAlive()`; another dimension →
/// `canUsePortal(true)` (`Entity`, passenger term ignored, plus
/// the dragon/wither overrides).
pub(super) fn pearl_owner_can_travel(server: &beichen_state::ServerState, owner: i32, pearl_level: LevelId) -> bool {
    let Some(e) = server.entity_of(owner) else {
        return false;
    };
    let same_dimension = server.entity_level(owner) == pearl_level;
    if same_dimension {
        // `Entity.isAlive` / `LivingEntity.isAlive` (`Entity`,
        // `LivingEntity`).
        return match &e.data {
            EntData::Mob(mob) => !e.removed && mob.living.health > 0.0,
            EntData::Dragon(d) => !e.removed && d.health > 0.0,
            _ => !e.removed,
        };
    }
    crate::dimension::portal::can_use_portal(server, owner)
}

/// Test seam: the entity-hit half of `ThrownEnderpearl.onHit` for the pearl
/// `eid` — exactly what `throwable_entity_hit` runs when a pearl lands on a
/// player, so the `player_position` relative mask on the wire is the real one.
pub fn pearl_hit_entity_for_test(server: &mut beichen_state::ServerState, eid: i32) {
    let old_pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    throwable_hit_entity_pearl_tp(server, eid, old_pos);
}

/// Test seam: run the gateway-aware teleport half of `pearl_teleport` for
/// `owner` landing at `dest` (the pearl entity itself is not needed — the
/// routing only reads the block at the landing position).
pub fn pearl_landed_in_gateway_for_test(server: &mut beichen_state::ServerState, owner: i32, dest: Vec3) {
    let lvl = server.player_level(owner);
    let bp = block_pos_of(dest);
    let target =
        if server.level(lvl).world.block_state(bp).block().name() == "minecraft:end_gateway" {
            crate::end_gateway::portal_position(server, lvl, bp)
        } else {
            None
        };
    server.teleport_player(owner, lvl, target.unwrap_or(dest), 0.0, 0.0);
}

/// The `player_position` relative mask `ThrownEnderpearl.onHit` asks for
/// (`ThrownEnderpearl`): `Relative.ROTATION`, i.e.
/// `Y_ROT|X_ROT` = 3<<3 = **24** on the wire (`Relative`).
///
/// 26.2 passed `Relative.union(Relative.ROTATION, Relative.DELTA)` = 504; 26.3
/// dropped the DELTA half. Oracle check (packet_diff `enderpearl`):
/// `position.flags._value = 24` against our old `504`.
pub fn pearl_teleport_relatives() -> i32 {
    wp::Relatives::Y_ROT | wp::Relatives::X_ROT
}

/// Resolve a persisted projectile `Owner` UUID across online players (any
/// dimension) and loaded store entities when the runtime `owner` EID is absent.
fn resolve_owner_uuid(server: &beichen_state::ServerState, owner_uuid: Option<uuid::Uuid>) -> Option<i32> {
    let uuid = owner_uuid?;
    server
        .players()
        .players
        .iter()
        .find(|(_, p)| p.identity.uuid == uuid)
        .map(|(&peid, _)| peid)
        .or_else(|| {
            server.worlds().levels.iter().find_map(|l| {
                l.entities
                    .iter()
                    .find(|e| !e.removed && e.uuid == uuid)
                    .map(|e| e.eid)
            })
        })
}

/// `ThrownEnderpearl.onHit`'s portal particles (`ThrownEnderpearl`): 32
/// particles, each drawing a `nextDouble` y-offset roll and two
/// `nextGaussian` velocity rolls on the pearl's own `Entity.random` stream
/// (`mc_rules::projectile::pearl_portal_particle_draws`). The draws run
/// unconditionally — vanilla sends the burst whether or not the owner
/// travels — and after the endermite roll on the player-owner arm, as in
/// vanilla's `onHit` order.
fn pearl_portal_particles(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((pos, level)) = server.entity_of(eid).map(|e| (e.pos, e.level)) else {
        return;
    };
    let Some(draws) = server
        .entity_random(eid)
        .map(|rng| mc_rules::projectile::pearl_portal_particle_draws(rng))
    else {
        return;
    };
    // Send a single burst, not a player scan and packet per sample.
    let count = draws.len();
    let n = count as f64;
    let (mut y, mut xx, mut zz) = (0.0, 0.0, 0.0);
    for (height, vx, vz) in draws {
        y += height;
        xx += vx * vx;
        zz += vz * vz;
    }
    send_particles_at(
        server,
        level,
        Vec3::new(pos.x, pos.y + 2.0 * y / n, pos.z),
        ParticleOptions::named("minecraft:portal", ParticleData::None),
        count as i32,
        Vec3::new((xx / n).sqrt() * 0.02, 1.0 / 3.0_f64.sqrt(), (zz / n).sqrt() * 0.02),
        0.0,
        false,
        None,
    );
}

/// `ThrownEnderpearl.onHit`'s teleport half for the pearl `eid` landing at `dest` (also the testkit seam).
pub fn pearl_teleport(server: &mut beichen_state::ServerState, eid: i32, dest: Vec3) {
    // `ThrownEnderpearl.onHit` reads `getOwner()`, a live lookup by the
    // pearl's owner UUID: a pearl frozen in an unloaded chunk while its
    // owner relogged still teleports the rejoined player. The stored EID
    // owner names the pre-relog session (EIDs are never reused), so prefer
    // a live UUID owner whenever the EID owner is no longer online.
    let owner = server.entity_of(eid).and_then(|e| {
        let by_eid = e.owner.filter(|o| {
            server.players().players.contains_key(o) || server.entity_of(*o).is_some()
        });
        by_eid
            .or_else(|| resolve_owner_uuid(server, e.owner_uuid.as_deref().copied()))
            .or(e.owner)
    });
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
    let Some(owner) = owner else {
        pearl_portal_particles(server, eid);
        return;
    };
    let pearl_level = server.entity_level(eid);
    if server.players().players.contains_key(&owner) {
        // `isAllowedToTeleportOwner` (`ThrownEnderpearl`):
        // same dimension → alive and not sleeping (`livingOwner.isSleeping()`); another dimension →
        // `canUsePortal(true)` (an alive player).
        let refused = server.players().players.get(&owner).map_or(true, |p| {
            // `player.connection.isAcceptingMessages()` (`ThrownEnderpearl`,
            // `ServerGamePacketListenerImpl`): a player whose connection is
            // closing gets no teleport, no 5-damage and no endermite roll.
            p.dead || p.disconnected || (server.player_level(owner) == pearl_level && p.sleeping_pos.is_some())
        });
        if refused {
            pearl_portal_particles(server, eid);
            return;
        }
    } else if server.entity_of(owner).is_some() {
        // `owner.teleport(new TeleportTransition(level, teleportPos, Vec3.ZERO,
        // owner.getYRot(), owner.getXRot(), TeleportTransition.DO_NOTHING))`
        // (`ThrownEnderpearl`) —
        // the non-player owner arm. `isAllowedToTeleportOwner` gates it the
        // same way: same dimension → `isAlive()`, another dimension →
        // `canUsePortal(true)` (a dead, removed, dragon or wither owner
        // refuses; passengers are allowed because of `ignorePassenger`).
        if !pearl_owner_can_travel(server, owner, pearl_level) {
            pearl_portal_particles(server, eid);
            return;
        }
        // `if (this.isOnPortalCooldown()) owner.setPortalCooldown()` (`ThrownEnderpearl`):
        // a pearl still on its own portal cooldown hands it to the owner.
        let pearl_on_cooldown = server.entity_of(eid).map(|e| e.portal_cooldown > 0).unwrap_or(false);
        if pearl_on_cooldown && let Some(e) = server.entity_of_mut(owner) {
            // `Entity.setPortalCooldown` → `getDimensionChangingDelay`, 300 for a non-player
            // (`Entity`, `beichen-player/src/lib.rs` player 10).
            e.portal_cooldown = 300;
        }
        // `newOwner.resetFallDistance()` — the owner lands where
        // the pearl hit, at the pearl's level, keeping its own look. The
        // transition's motion is `Vec3.ZERO`, so the owner
        // arrives at rest.
        let (yaw, pitch, owner_pos, passengers) = server
            .entity_of(owner)
            .map(|e| (e.y_rot, e.x_rot, e.feet_pos(), e.passengers.clone()))
            .unwrap_or_default();
        // The passengers `Entity.teleport` carries (`Entity.teleportSameDimension`,
        // `Entity` / `teleportCrossDimension`, eject +
        // re-seat): each takes `calculatePassengerTransition`
        // (`Entity`) — under the absolute non-rotation set the
        // passenger keeps its own rotation and its offset from the owner.
        let riders: Vec<beichen_state::level::CrossLevelRider> = passengers
            .iter()
            .filter_map(|&r| {
                let (rpos, ryaw, rpitch) = if let Some(p) = server.players().players.get(&r) {
                    (p.pos, p.y_rot, p.x_rot)
                } else {
                    server.entity_of(r).map(|e| (e.feet_pos(), e.y_rot, e.x_rot))?
                };
                Some(beichen_state::level::CrossLevelRider {
                    eid: r,
                    pos: Vec3::new(
                        dest.x + (rpos.x - owner_pos.x),
                        dest.y + (rpos.y - owner_pos.y),
                        dest.z + (rpos.z - owner_pos.z),
                    ),
                    yaw: ryaw,
                    pitch: rpitch,
                })
            })
            .collect();
        let from = server.entity_level(owner);
        if from == pearl_level {
            // `teleportSameDimension` (`Entity`): same-store
            // move for the owner, then each passenger's own (same-dimension)
            // `teleport` — a `ServerPlayer` passenger goes through
            // `connection.teleport`, a store entity through `teleportSetPosition`.
            server.move_entity_across(owner, from, pearl_level, dest, Vec3::default(), Some((yaw, pitch)), true, None, true);
            for rider in &riders {
                if server.players().players.contains_key(&rider.eid) {
                    // A passenger moves as a passenger (`Entity`, `asPassenger`): it keeps its seat.
                    server.teleport_player_keeping_seat(rider.eid, pearl_level, rider.pos, rider.yaw, rider.pitch, 0);
                } else {
                    server.move_entity_across(rider.eid, from, pearl_level, rider.pos, Vec3::default(), Some((rider.yaw, rider.pitch)), true, None, false);
                }
            }
        } else {
            server
                .effects_mut()
                .cross_level
                .push(beichen_state::level::CrossLevelOp::MoveEntity {
                    eid: owner,
                    from,
                    to: pearl_level,
                    pos: dest,
                    vel: Vec3::default(),
                    rot: Some((yaw, pitch)),
                    // `Entity.teleport` with a non-passenger transition: `stopRiding`
                    // (`Entity`).
                    stop_riding: true,
                    riders,
                    // `ThrownEnderpearl.teleport` also places a PORTAL ticket at the
                    // new position.
                    ticket: None,
                    place_ticket: true,
                });
        }
        broadcast_sound(
            server,
            pearl_level,
            "minecraft:entity.player.teleport",
            dest,
            SoundSource::Players,
            1.0,
            1.0,
        );
        pearl_portal_particles(server, eid);
        return;
    } else {
        pearl_portal_particles(server, eid);
        return;
    }
    // `ThrownEnderpearl.onHit`'s endermite roll
    // (`ThrownEnderpearl`), which vanilla runs BEFORE the
    // teleport: 5% on a non-peaceful pearl level that is spawning monsters.
    // Vanilla creates and adds the mite in `this.level()` (the pearl's
    // ServerLevel), but snaps it to the owner's pre-teleport position.
    {
        // `endermite.snapTo(owner.getX(), owner.getY(), owner.getZ(),
        // owner.getYRot(), owner.getXRot())` (`ThrownEnderpearl`).
        let (owner_pos, owner_rot) = server
            .players().players
            .get(&owner)
            .map(|p| (p.pos, (p.y_rot, p.x_rot)))
            .unwrap_or_default();
        let peaceful = server.difficulty_is_peaceful();
        let spawning_monsters =
            !peaceful && server.core().features.contains(beichen_state::features::Feature::Mobs);
        let roll = server
            .entity_random(eid)
            .map(|rng| rng.next_f32())
            .unwrap_or(1.0);
        if roll < 0.05 && spawning_monsters {
            // `EntityTypes.ENDERMITE.create(level, ...)` and
            // `level.addFreshEntity(endermite)` (`ThrownEnderpearl`).
            // The source coordinates are intentional even across dimensions.
            let level = server.entity_level(eid);
            if let Some(mite) = server.summon_mob_with_reason(
                level,
                "minecraft:endermite",
                owner_pos,
                "triggered",
            ) && let Some(e) = server.entity_of_mut(mite)
            {
                e.y_rot = owner_rot.0;
                e.x_rot = owner_rot.1;
            }
        }
    }
    // `if (this.isOnPortalCooldown()) owner.setPortalCooldown()` (`ThrownEnderpearl`):
    // the pearl's cooldown becomes the thrower's (players: `getDimensionChangingDelay` = 10,
    // `Player` via `beichen-player`'s `dimension_changing_delay(true)`).
    if server.entity_of(eid).map(|e| e.portal_cooldown > 0).unwrap_or(false)
        && let Some(p) = server.players_mut().players.get_mut(&owner)
    {
        p.portal_cooldown = beichen_player::dimension_changing_delay(true);
    }
    // `ServerPlayer.teleport` drops the vehicle on a non-passenger transition
    // (`this.removeVehicle()`, `ServerPlayer`; the pearl
    // transition's `asPassenger` is false, `TeleportTransition`):
    // a pearling rider leaves the mount behind.
    crate::passengers::dismount(server, owner);
    // Duel-dome containment (`DuelManager.onDuelTeleport` — pearls land inside
    // the dome or not at all). Denied: skip `teleport_player` (pearl is still
    // consumed, 5.0 damage + sound still apply as today).
    let allow = if server.listens(beichen_state::hooks::EventKind::TeleportAllowed) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_teleport_allowed(server.as_host_ops_mut(), owner, dest))
            .unwrap_or(true);
        if !allow {
            if let Some(g) = g.as_mut() {
                g.on_teleport_denied(server.as_host_ops_mut(), owner);
            }
        }
        let _ = server.swap_game_slot(g);
        allow
    } else {
        true
    };
    if allow {
        // `ThrownEnderpearl.onHit` (`ThrownEnderpearl`): the
        // owner travels to the PEARL's level — a pearl that crossed a portal
        // drags its owner through the same dimension change.
        let lvl = pearl_level;
        // `EndGatewayBlock.entityInside` (`EndGatewayBlock`) puts
        // every `canUsePortal` entity into the gateway, and the pearl's own
        // `teleport` then carries the owner to `TheEndGatewayBlockEntity
        // .getPortalPosition` — the destination the gateway selected, NOT the
        // pearl's landing point. Without this a pearl thrown into an End
        // gateway strands the player at the gateway block.
        let gateway_pos = {
            let bp = block_pos_of(dest);
            let lv = server.level(lvl);
            if lv.world.block_state(bp).block().name() == "minecraft:end_gateway" {
                crate::end_gateway::portal_position(server, lvl, bp)
            } else {
                None
            }
        };
        // `ThrownEnderpearl.onHit` (`ThrownEnderpearl`):
        // `player.teleport(new TeleportTransition(level, teleportPos,
        // Vec3.ZERO, 0.0F, 0.0F, Relative.ROTATION,
        // TeleportTransition.DO_NOTHING))`.
        //
        // 26.3 carries ROTATION ONLY. 26.2 passed ROTATION | DELTA (504);
        // 26.3 now passes the bare ROTATION bitmask (Y_ROT | X_ROT = bits 3,4
        // = 0b1_1000 = 24), matching the 26.3 wire flags (`flags._value = 24`).
        let rel = pearl_teleport_relatives();
        match gateway_pos {
            Some(target) => server.teleport_player_with(owner, lvl, target, 0.0, 0.0, rel),
            None => server.teleport_player_with(owner, lvl, dest, 0.0, 0.0, rel),
        }
    }
    // Reset fall distance (vanilla `resetFallDistance` on teleport), then
    // 5.0 ender-pearl damage.
    if let Some(p) = server.players_mut().players.get_mut(&owner) {
        p.fall_distance = 0.0;
        p.last_fall_distance = 0.0;
    }
    let ty = damage::damage_type("minecraft:ender_pearl")
        .or_else(|| damage::damage_type("minecraft:fall"))
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    beichen_combat::health::hurt_player(
        server,
        owner,
        DamageSource {
            ty,
            causing: None,
            direct: None,
            // `DamageSources.enderPearl()` is `source(DamageTypes.ENDER_PEARL)`
            // (`DamageSources`) — the bare constructor, so
            // `sourcePositionRaw()` is null (`DamageSource`) and
            // `ClientboundDamageEventPacket` encodes an EMPTY
            // `sourcePosition`. Vanilla's packet has no position for
            // the pearl's 5 damage; ours carried the landing point.
            source_position: None,
            direct_position: None,
            is_direct: Some(true),
            weapon_components: None,
            direct_has_weapon: false,
            direct_is_piercing_arrow: false,
            direct_projectile_velocity: None,
            causing_is_living_non_player: false,
            causing_is_player: false,
            direct_eid: None,
            direct_type_name: None,
            location: None,
        },
        5.0,
        None,
    );
    // `this.playSound(level, teleportPos)` (`ThrownEnderpearl`) follows the owner's teleport and
    // has no except. A cross-level owner's move is only queued (`CrossLevelOp::MovePlayer`), so until the
    // `CROSS_LEVEL` flush the owner is still in the source level, where the audience would filter it out:
    // the sound waits for the flush, after the owner has landed in `pearl_level`.
    if server.player_level(owner) == pearl_level {
        broadcast_actor_sound(
            server,
            pearl_level,
            "minecraft:entity.player.teleport",
            dest,
            SoundSource::Players,
            1.0,
            1.0,
            Some(owner),
        );
    } else {
        server.effects_mut().cross_level.push(beichen_state::level::CrossLevelOp::Sound {
            level: pearl_level,
            name: "minecraft:entity.player.teleport",
            pos: dest,
            source: SoundSource::Players,
            volume: 1.0,
            pitch: 1.0,
            actor: owner,
        });
    }
    pearl_portal_particles(server, eid);
}

/// `ThrownExperienceBottle.onHit` (`ThrownExperienceBottle`): the
/// break events at the bottle's block position, `3 + nextInt(5) + nextInt(5)`
/// experience awarded with `ExperienceOrb.awardWithDirection` at the hit's
/// exact location, pushed along `direction` (the block face's normal, or the
/// reverse of the bottle's velocity for an entity hit), then the bottle
/// discards.
pub(super) fn experience_bottle_break(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hit_location: Vec3,
    direction: Vec3,
) {
    let level = server.entity_level(eid);
    let silent = match server.entity_of(eid) {
        Some(e) => e.silent,
        None => return,
    };
    // `level.levelEvent(2002, this.blockPosition(), -13083194)` then the
    // glass-break sound `1053` unless silent (`ThrownExperienceBottle`).
    // `blockPosition()` is the projectile's position at the hit, which
    // `ThrowableProjectile.tick` sets to `HitResult.getLocation()`.
    let at = block_pos_of(hit_location);
    broadcast_level_event(server, level, 2002, at, consumables::WATER_COLOR);
    if !silent {
        broadcast_level_event(server, level, 1053, at, 0);
    }
    // `int xpCount = 3 + this.random.nextInt(5) + this.random.nextInt(5);`
    let count = match server.entity_random(eid) {
        Some(r) => 3 + r.next_int(5) + r.next_int(5),
        None => 3,
    };
    award_experience_with_direction(server, level, hit_location, direction, count);
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// `AbstractThrownPotion.onHit`: the water tags' entity behaviour around the
/// impact, then the class body — `ThrownSplashPotion` splashes its effects
/// over every living entity in range with distance falloff, while
/// `ThrownLingeringPotion` only leaves an `AreaEffectCloud` (radius 3,
/// 600-tick base) and applies no box. The body runs only when the contents
/// have effects (`AbstractThrownPotion`).
pub(super) fn splash_potion_hit(
    server: &mut beichen_state::ServerState,
    eid: i32,
    pos: Vec3,
    direct_hit: Option<i32>,
    block_hit: Option<(BlockPos, mc_physics::Face)>,
) {
    let level = server.entity_level(eid);
    let (kind, owner, stack, tick_count, silent) = match server.entity_of(eid) {
        Some(e) => match &e.data {
            EntData::Throwable { kind, stack, .. } => {
                (*kind, e.owner, stack.clone(), e.tick_count(), e.silent)
            }
            _ => return,
        },
        None => return,
    };
    // `potion_contents` come off the thrown stack (`item` entity data) —
    // defaults are empty.
    let ci = crate::items::consumables_parse(&stack);
    // `ThrownLingeringPotion` is its own entity type in 26.3
    // (`EntityType.LINGERING_POTION`, `EntityTypes`); the class,
    // not the item stack, decides that the impact leaves a cloud
    // (`ThrownLingeringPotion.onHitAsPotion`, `ThrownLingeringPotion`).
    let lingering = kind == ThrowableKind::LingeringPotion;
    // `PotionContents.hasEffects` (`PotionContents`): custom
    // effects, or the registered potion's own list.
    let has_effects = ci
        .potion_contents
        .as_ref()
        .is_some_and(|c| !consumables::potion_contents_effects(c).is_empty());
    if let Some(contents) = &ci.potion_contents {
        // `super.onHit`'s BLOCK arm (`AbstractThrownPotion`):
        // `#douses_fire` potions douse the hit block and its sides.
        if let Some((block, face)) = block_hit {
            potion_douse_fire(server, level, block, face, contents, eid, owner);
        }
        // `this.affectEntitiesAround(level, potion)`: every potion,
        // both hit kinds, before the class body.
        potion_affect_entities_around(server, eid, level, pos, owner, kind, contents);
    }
    // `PotionSplashEvent` result — `onHitAsPotion` returns
    // `!event.isCancelled()` (Paper `ThrownSplashPotion` patch #3); a
    // cancel also suppresses the splash level events below.
    let mut splash_allowed = true;
    if has_effects
        && let Some(contents) = &ci.potion_contents
    {
        if lingering {
            // `ThrownLingeringPotion.onHitAsPotion` (`ThrownLingeringPotion`):
            // the impact leaves an AreaEffectCloud (radius 3, 600-tick base;
            // effects scaled by `potion_duration_scale`).
            let effects: Vec<MobEffectInstance> = consumables::potion_contents_effects(contents)
                .iter()
                .map(|i| i.with_scaled_duration(ci.potion_duration_scale))
                .collect();
            // `onHitAsPotion` (`ThrownLingeringPotion`): an entity hit centres the cloud on that entity's
            // feet (`entity.getX/Y/Z`: a player's feet, a store mob's `feet_pos`), a block hit on the projectile, which
            // is the impact (`pos`). The store keeps the centre of the cloud (`consumables::cloud_spawn_centre`).
            let cloud_feet = direct_hit
                .and_then(|v| server.players().players.get(&v).map(|p| p.pos).or_else(|| server.entity_of(v).map(|e| e.feet_pos())))
                .unwrap_or(pos);
            // `cloud.setOwner(owner)` (`ThrownLingeringPotion`).
            spawn_area_effect_cloud(server, level, consumables::cloud_spawn_centre(cloud_feet), effects, 3.0, 600, owner);
        } else {
            // `ThrownSplashPotion.onHitAsPotion` (`ThrownSplashPotion`):
            // splash range box = impact bbox inflate(4,2,4); per-player distance
            // falloff `1 - sqrt(d)/4`; instant effects scale amount, timed scale
            // duration (drop when ≤20 ticks).
            // The impact box: the projectile's 0.25 box rising from the hit location (`ThrownSplashPotion`).
            let potion_box = consumables::splash_impact_box(pos);
            let margin = consumables::projectile_margin(tick_count) as f64;
            // `effectAabb = potionAabb.inflate(4, 2, 4)` and
            // `getEntitiesOfClass(LivingEntity.class, effectAabb)`
            // (`ThrownSplashPotion`): only entities intersecting the
            // effect box on this level are candidates; `isAffectedByPotions`
            // (`!isDeadOrDying`) gates each.
            let effect_box = mc_data::math::Aabb::new(
                potion_box.min_x - 4.0,
                potion_box.min_y - 2.0,
                potion_box.min_z - 4.0,
                potion_box.max_x + 4.0,
                potion_box.max_y + 2.0,
                potion_box.max_z + 4.0,
            );
            let victims: Vec<(i32, mc_data::math::Aabb)> = server
                .players().players
                .iter()
                .filter(|(_, p)| {
                    p.level == level && p.gamemode != beichen_player::GAMEMODE_SPECTATOR && !p.dead
                })
                .map(|(id, p)| (*id, beichen_combat::health::player_hitbox(p.pos)))
                .filter(|(_, vbox)| effect_box.intersects(vbox))
                .collect();
            let mob_victims =
                beichen_state::entity_util::potion_mob_targets_in(server.level_mut(level), &effect_box);
            // `PotionSplashEvent` (`ThrownSplashPotion`, Paper patch #3
            // adds `return !event.isCancelled()`): fired once the impacted
            // entities are collected and before any effect lands. A cancel drops
            // the per-entity application.
            splash_allowed = if server.listens(beichen_state::hooks::EventKind::PotionSplash) {
                let mut g = server.take_game_slot();
                let allow = g
                    .as_mut()
                    .map(|g| g.on_potion_splash(server.as_host_ops_mut(), owner, pos))
                    .unwrap_or(true);
                let _ = server.swap_game_slot(g);
                allow
            } else {
                true
            };
            if splash_allowed {
                for (v, vbox) in victims {
                    let Some((_scale, app)) = consumables::splash_effect(
                        &potion_box,
                        &vbox,
                        margin,
                        contents,
                        ci.potion_duration_scale,
                        false,
                    ) else {
                        continue;
                    };
                    for action in app.actions {
                        match action {
                            consumables::SplashAction::Apply(inst) => {
                                server.apply_effect_to( v, inst);
                            }
                            consumables::SplashAction::Instant(out) => match out {
                                mc_rules::effects::InstantOutcome::DamageIndirect(n) => {
                                    let src = potion_indirect_magic(server, eid, kind, owner, pos);
                                    beichen_combat::health::hurt_player_with_attacker(
                                        server, v, src, n as f32, None, owner,
                                    );
                                }
                                out => crate::items::apply_instant(server, v, out, owner),
                            },
                        }
                    }
                }
                // Mobs: same falloff, with the per-type `isInvertedHealAndHarm`
                // flipping instant health/harming for undead.
                for (v, vbox, inverted) in mob_victims {
                    let Some((_scale, app)) = consumables::splash_effect(
                        &potion_box,
                        &vbox,
                        margin,
                        contents,
                        ci.potion_duration_scale,
                        inverted,
                    ) else {
                        continue;
                    };
                    for action in app.actions {
                        match action {
                            consumables::SplashAction::Apply(inst) => {
                                server.apply_effect_mob( v, inst);
                            }
                            consumables::SplashAction::Instant(out) => {
                                // `HealOrHarmMobEffect`: the thrown potion is the direct entity, so an
                                // Enderman's `hurtWithCleanWater` (Enderman) reads its tag.
                                match out {
                                    mc_rules::effects::InstantOutcome::DamageIndirect(n) => {
                                        let src = potion_indirect_magic(server, eid, kind, owner, pos);
                                        server.hurt_mob( v, &src, n as f32, owner);
                                    }
                                    out => server.apply_instant_mob( v, out, owner),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // Paper patch #3 (`ThrownSplashPotion`): the caller gates the
    // splash particle/sound event on `!event.isCancelled()`.
    if splash_allowed {
        // `AbstractThrownPotion.onHit` (`AbstractThrownPotion`): a
        // registered potion with an instant effect fires particle event 2007 and
        // the instant break sound 1054, everything else 2002 + 1053. The
        // particle event's data is `PotionContents.getColor()`
        // (`PotionContents`), the sound's is 0. Custom effects
        // alone never pick the instant arm: `hasInstantEffects` reads the
        // potion's own effects (`Potion`).
        let at = block_pos_of(pos);
        let color = ci
            .potion_contents
            .as_ref()
            .map_or(consumables::WATER_COLOR, consumables::potion_contents_color);
        let instant = ci
            .potion_contents
            .as_ref()
            .and_then(|c| c.potion.as_deref())
            .and_then(consumables::potion_by_name)
            .is_some_and(|p| p.has_instant_effects);
        let (particle_event, sound_event) = if instant { (2007, 1054) } else { (2002, 1053) };
        broadcast_level_event(server, level, particle_event, at, color);
        if !silent {
            broadcast_level_event(server, level, sound_event, at, 0);
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// `AbstractThrownPotion.affectEntitiesAround` (`AbstractThrownPotion`):
/// the four water tags' entity behaviour around the potion. `onHit` calls it
/// for every potion before the class body, on entity and block hits alike.
pub(super) fn potion_affect_entities_around(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: LevelId,
    pos: Vec3,
    owner: Option<i32>,
    kind: ThrowableKind,
    contents: &mc_rules::consumables::PotionContents,
) {
    // `PotionContents.is(PotionTags.*)`; each of the four
    // water tags holds `minecraft:water` alone (`PotionTagsProvider`).
    let hurts = beichen_state::entity_util::potion_in_tag(contents, "hurts_water_sensitive_entities");
    let extinguishes = beichen_state::entity_util::potion_in_tag(contents, "extinguishes_entities");
    let rehydrates = beichen_state::entity_util::potion_in_tag(contents, "rehydrates_axolotls");
    if !hurts && !extinguishes && !rehydrates {
        return;
    }
    // `AABB aabb = this.getBoundingBox().inflate(4.0, 2.0, 4.0)`.
    let potion_box = consumables::splash_impact_box(pos);
    let aabb = inflate(&potion_box, 4.0, 2.0, 4.0);
    // `getEntitiesOfClass(LivingEntity.class, aabb)` — snapshotted first, since
    // a hurt runs the whole damage pipeline over the store.
    let mut living: Vec<(i32, Vec3)> = Vec::new();
    let players: Vec<i32> = server
        .players().players
        .iter()
        .filter(|(_, p)| {
            p.level == level && p.gamemode != beichen_player::GAMEMODE_SPECTATOR && !p.dead
        })
        .map(|(id, _)| *id)
        .collect();
    // The living store entities whose box can reach `aabb`, in store order: the grid's candidates sorted back. Players
    // came first above; the victim loop below keeps that order.
    let entities: Vec<i32> = server
        .level_mut(level)
        .entities
        .nearby_entity_eids_in_order(aabb)
        .into_iter()
        .filter(|&eid| server.entity_of(eid).is_some_and(|e| !e.removed && e.data.is_living()))
        .collect();
    for id in players.iter().chain(entities.iter()) {
        let Some(bb) = beichen_combat::interaction_range::entity_box(server, *id) else {
            continue;
        };
        if !aabb.intersects(&bb) {
            continue;
        }
        if let Some(p) = server.players().players.get(id) {
            living.push((*id, p.pos));
        } else if let Some(e) = server.entity_of(*id) {
            living.push((*id, e.feet_pos()));
        }
    }
    for (victim, vpos) in living {
        // `this.distanceToSqr(entity) < 16.0` — positions, not boxes.
        let (dx, dy, dz) = (vpos.x - pos.x, vpos.y - pos.y, vpos.z - pos.z);
        let dist_sq = dx * dx + dy * dy + dz * dz;
        let sensitive = server.is_sensitive_to_water( victim);
        let (on_fire, alive) = entity_on_fire_and_alive(server, victim);
        // `WATER_SENSITIVE_OR_ON_FIRE` predicate, then the distance gate over
        // both bodies.
        if (hurts || extinguishes) && (sensitive || on_fire) && dist_sq < 16.0 {
            // `entity.hurtServer(level, this.damageSources().indirectMagic(this, this.getOwner()), 1.0F)`
            // .
            if hurts && sensitive {
                let src = potion_indirect_magic(server, eid, kind, owner, pos);
                server.hurt_mob( victim, &src, 1.0, owner);
            }
            // `if (extinguishesEntities && entity.isOnFire() && entity.isAlive()) entity.extinguishFire()`
            // .
            if extinguishes && on_fire && alive {
                extinguish_entity(server, victim);
            }
        }
        // `if (potion.is(PotionTags.REHYDRATES_AXOLOTLS)) for (Axolotl axolotl :
        // this.level().getEntitiesOfClass(Axolotl.class, aabb)) axolotl.rehydrate()`
        //  — this query has no distance gate.
        if rehydrates
            && matches!(
                server.entity_of(victim).map(|e| &e.data),
                Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Axolotl { .. })
            )
        {
            server.axolotl_rehydrate( victim);
        }
    }
}

/// `Entity.isOnFire()` / `LivingEntity.isAlive()` for a player or a store entity.
pub(super) fn entity_on_fire_and_alive(server: &beichen_state::ServerState, eid: i32) -> (bool, bool) {
    if let Some(p) = server.players().players.get(&eid) {
        return (p.fire_ticks > 0, !p.dead);
    }
    server
        .entity_of(eid)
        .map(|e| {
            let alive = match &e.data {
                EntData::Mob(m) => !m.living.is_dead_or_dying(),
                _ => !e.removed,
            };
            (e.remaining_fire_ticks > 0 && !entity_fire_immune(e), alive)
        })
        .unwrap_or((false, false))
}

/// `this.damageSources().indirectMagic(this, this.getOwner())`
/// (`AbstractThrownPotion`): `indirect_magic` with the potion as the
/// direct entity and its thrower as the causing entity. The direct entity type
/// is what `Enderman.hurtWithCleanWater` (`Enderman`) resolves the
/// stack from, so both the query and the eid are filled.
pub(super) fn potion_indirect_magic(
    server: &beichen_state::ServerState,
    eid: i32,
    kind: ThrowableKind,
    owner: Option<i32>,
    pos: Vec3,
) -> DamageSource<'static> {
    let mut src = beichen_combat::health::mk_simple_source("minecraft:indirect_magic");
    let type_name = kind.kind().type_name();
    src.is_direct = Some(false);
    src.direct = Some(mc_rules::enchant::EntityQuery {
        entity_type_name: Some(type_name),
        ..Default::default()
    });
    src.direct_type_name = Some(type_name);
    src.direct_eid = Some(eid);
    src.direct_position = Some((pos.x, pos.y, pos.z));
    if let Some(o) = owner {
        let is_player = server.players().players.contains_key(&o);
        src.causing = Some(mc_rules::enchant::EntityQuery {
            is_player,
            ..Default::default()
        });
        src.causing_is_player = is_player;
        src.causing_is_living_non_player = !is_player;
    }
    src
}

/// `Entity.extinguishFire` (`Entity`): the extinguish sound
/// while the entity is burning, then `clearFire()`.
pub(super) fn extinguish_entity(server: &mut beichen_state::ServerState, eid: i32) {
    let player_pos = server
        .players().players
        .get(&eid)
        .filter(|p| p.fire_ticks > 0)
        .map(|p| p.pos);
    if let Some(pos) = player_pos {
        // `playEntityOnFireExtinguishedSound`: the player's
        // `getSoundSource()` is PLAYERS (`Player`), volume 0.7,
        // pitch `1.6 + (rand - rand) * 0.4`.
        let pitch = 1.6 + (server.game_rng().next_f32() - server.game_rng().next_f32()) * 0.4;
        broadcast_actor_sound(
            server,
            server.player_level(eid),
            "minecraft:entity.generic.extinguish_fire",
            pos,
            SoundSource::Players,
            0.7,
            pitch,
            Some(eid),
        );
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.fire_ticks = 0;
        }
        return;
    }
    if server.entity_of(eid).is_some_and(|e| e.remaining_fire_ticks > 0) {
        mob_fire_extinguished_sound(server, eid);
        if let Some(e) = server.entity_of_mut(eid) {
            e.remaining_fire_ticks = 0;
        }
    }
}

/// `AbstractThrownPotion.onHitBlock` (`AbstractThrownPotion`):
/// `#douses_fire` contents douse the cell in front of the hit face, the hit
/// block itself, and that cell's four horizontal neighbours.
pub(super) fn potion_douse_fire(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    hit_block: BlockPos,
    face: mc_physics::Face,
    contents: &mc_rules::consumables::PotionContents,
    eid: i32,
    owner: Option<i32>,
) {
    if !beichen_state::entity_util::potion_in_tag(contents, "douses_fire") {
        return;
    }
    // `BlockPos blockEffectPos = blockHitPos.relative(hitDirection)`.
    let (dx, dy, dz) = face.step();
    let effect = BlockPos::new(hit_block.x + dx, hit_block.y + dy, hit_block.z + dz);
    douse_fire_at(server, level, effect, eid, owner);
    // `this.douseFire(blockEffectPos.relative(hitDirection.getOpposite()))`
    //  — the hit block itself.
    douse_fire_at(server, level, hit_block, eid, owner);
    // `for (Direction direction : Direction.Plane.HORIZONTAL)`.
    for (dx, dz) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
        douse_fire_at(
            server,
            level,
            BlockPos::new(effect.x + dx, effect.y, effect.z + dz),
            eid,
            owner,
        );
    }
}

/// `AbstractThrownPotion.douseFire` (`AbstractThrownPotion`: a
/// `#minecraft:fire` block is destroyed without drops, a lit candle is
/// extinguished with no player, a lit campfire gets level event 1009 plus
/// `CampfireBlock.douse` and `LIT=false`.
pub(super) fn douse_fire_at(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    potion: i32,
    owner: Option<i32>,
) {
    let state = server.level(level).world.block_state(pos);
    if state.is_in_tag("minecraft:fire") {
        // `this.level().destroyBlock(pos, false, this)`.
        server.destroy_block(level, pos, false, Some(potion));
    } else if beichen_world::blocks::misc::is_candle_block(state.block())
        || beichen_world::blocks::misc::is_candle_cake(state.block())
    {
        // `AbstractCandleBlock.isLit`: `LIT` set on a candle/cake.
        if state.property("lit") == Some("true") {
            // `AbstractCandleBlock.extinguish(null, state, level, pos)`.
            crate::blocks::candle_extinguish(server, level, pos, state, None);
        }
    } else if beichen_world::beehive::is_lit_campfire(state) {
        // `this.level().levelEvent(null, 1009, pos, 0)`.
        server.broadcast_level_event_at(level, 1009, pos, 0);
        // `CampfireBlock.douse(this.getOwner(), this.level(), pos, blockState)`.
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_CHANGE,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(owner),
        );
        // `this.level().setBlockAndUpdate(pos, blockState.setValue(LIT, false))`
        //  — flag 3.
        let doused = beichen_world::blocks::set(state, "lit", "false");
        server.set_block(level, pos, doused, beichen_world::update::flags::UPDATE_ALL);
    }
}

/// `clientboundLevelEvent`/`level_event` — block/particle/sound events (`2001`
/// block break, `2002`/`2007` splash potion, `2003` eye-of-ender...). Sends to
/// players within 64 blocks (`ServerLevel.levelEvent` radius).
pub fn broadcast_level_event(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    event: i32,
    pos: BlockPos,
    data: i32,
) {
    server.broadcast_level_event_at(level, event, pos, data);
}

/// A vault proximity transition or trial spawner detection is shared by its participants.
/// Attribute it to a hidden player only when every participant is hidden: a nearby
/// hidden player must not suppress the effect a visible participant also caused.
pub fn step_actor<'a>(server: &beichen_state::ServerState, uuids: impl IntoIterator<Item = &'a uuid::Uuid>) -> Option<i32> {
    let mut uuids = uuids.into_iter();
    let first = uuids.next()?;
    if !server.players().hidden_by_default.contains(first) || uuids.any(|u| !server.players().hidden_by_default.contains(u)) {
        return None;
    }
    server.players().player_uuid_index.get(first).copied()
}

/// `f` with `actor` as the acting entity (`Server::with_acting`), or plainly when a step has no player.
pub fn with_step_actor<R>(server: &mut beichen_state::ServerState, actor: Option<i32>, f: impl FnOnce(&mut beichen_state::ServerState) -> R) -> R {
    match actor {
        Some(actor) => crate::host::with_acting(server, actor, f),
        None => f(server),
    }
}

/// Wind charge burst — `WindCharge.explode` (`WindCharge`) and the breeze charge's
/// (`AbstractWindCharge`) explosion with the charge's own calculator: `kb` 1.22 for the
/// player charge (`WindCharge`), default for the breeze charge. `damagesEntities` is
/// false, so the burst only knocks back; the 1.0 hit is the direct hit (`AbstractWindCharge`).
/// No block damage (`Keep`). `cause` is the charge entity (`level().explode(this, …)`), the
/// direct source; `owner` is the charge's owner, the damage cause (`WindCharge.getOwner()`).
pub(super) fn wind_charge_burst(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    kind: ThrowableKind,
    cause: i32,
    owner: Option<i32>,
) {
    let (radius, calc) = if matches!(kind, ThrowableKind::BreezeWindCharge) {
        (
            BREEZE_WIND_CHARGE_RADIUS,
            explosion::BREEZE_WIND_CHARGE_CALCULATOR,
        )
    } else {
        (WIND_CHARGE_RADIUS, explosion::WIND_CHARGE_CALCULATOR)
    };
    // `WindCharge.explode` / `BreezeWindCharge.explode` (`WindCharge`,
    // `BreezeWindCharge`): `Level.ExplosionInteraction.TRIGGER` — the blast
    // destroys no block, toggles the interactable ones (doors, trapdoors, fence gates,
    // buttons, levers, bells, lit candles) and knocks entities back with the
    // calculator's multiplier. The burst particle and sound ride on the `explode`
    // packet (`ClientboundExplodePacket`), which is what the client renders and plays;
    // the server does not broadcast a second sound.
    let fx = if matches!(kind, ThrowableKind::BreezeWindCharge) {
        BREEZE_WIND_CHARGE_FX
    } else {
        WIND_CHARGE_FX
    };
    explode_at_owned_fx(
        server,
        level,
        pos,
        radius,
        "minecraft:explosion",
        mc_rules::projectile::WIND_CHARGE_INTERACTION,
        Some(cause),
        owner,
        false,
        calc,
        fx,
    );
}

/// `WindChargedMobEffect.onMobRemoved` (`WindChargedMobEffect`):
/// wind-burst explosion with `TRIGGER` interaction at the dying mob's center.
pub fn wind_charged_burst(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    cause: i32,
    radius: f32,
) {
    // `explode_at_owned_fx` only arms post-impulse fall-damage grace when the
    // blast `source` entity is a `WindCharge` / `BreezeWindCharge`. Because a
    // Wind Charged death burst passes the dying mob as `source`, snapshot the
    // impulse state of players in blast range so affected players get the same
    // grace and lower-Y impact tracking as a direct wind charge hit.
    let mut candidates: Vec<(i32, i32, Option<Vec3>, Option<Vec3>)> = Vec::new();
    for (&pid, p) in server.players_mut().players.iter_mut() {
        if p.level != level || pid == cause {
            continue;
        }
        let dx = p.pos.x - pos.x;
        let dy = p.pos.y - pos.y;
        let dz = p.pos.z - pos.z;
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        if explosion::blast_dist(distance, radius) <= 1.0 {
            let prev_explosion_impact = p.current_explosion_impact_pos.take();
            candidates.push((pid, p.impulse_grace, p.impulse_impact, prev_explosion_impact));
        }
    }
    explode_at_owned_fx(
        server,
        level,
        pos,
        radius,
        "minecraft:explosion",
        mc_rules::projectile::WIND_CHARGE_INTERACTION,
        Some(cause),
        None,
        false,
        explosion::WIND_CHARGE_CALCULATOR,
        WIND_CHARGE_FX,
    );
    for (pid, prev_grace, prev_impact, prev_explosion_impact) in candidates {
        let hit_pos = server
            .players()
            .players
            .get(&pid)
            .and_then(|p| p.current_explosion_impact_pos);
        if let Some(hit_pos) = hit_pos {
            if let Some(p) = server.players_mut().players.get_mut(&pid) {
                p.impulse_grace = prev_grace;
                p.impulse_impact = prev_impact;
            }
            beichen_combat::health::set_ignore_fall_damage_from_current_impulse(
                server,
                pid,
                true,
                hit_pos,
            );
        } else if let Some(p) = server.players_mut().players.get_mut(&pid) {
            p.current_explosion_impact_pos = prev_explosion_impact;
        }
    }
}

/// The `EntityQuery` view of a live player or store entity — the predicate
/// context the enchantment engine reads.
pub fn entity_query(server: &beichen_state::ServerState, eid: i32) -> Option<mc_rules::enchant::EntityQuery<'static>> {
    use mc_rules::enchant::EntityQuery;
    if let Some(p) = server.players().players.get(&eid) {
        let fall_flying = beichen_state::entity_util::player_is_fall_flying(p)
            || p.pose == beichen_player::pose::FALL_FLYING;
        let in_water = server.player_is_in_water(eid);
        return Some(EntityQuery {
            entity_type_name: Some("minecraft:player"),
            entity_type_id: mc_data::entity::EntityType::from_name("minecraft:player")
                .map(|t| t.0 as u32),
            is_player: true,
            is_fall_flying: fall_flying,
            on_ground: p.on_ground,
            on_fire: p.fire_ticks > 0,
            sneaking: p.is_sneaking(),
            sprinting: p.is_sprinting(),
            swimming: p.pose == beichen_player::pose::SWIMMING,
            flying: fall_flying || p.is_flying,
            in_water,
            vehicle: p.vehicle.is_some(),
            player_gamemode: Some(p.gamemode.clamp(0, 3) as u8),
            player_food_level: Some(p.food),
            tick_count: p.tick_count,
            fall_distance: p.fall_distance,
            horizontal_speed_sqr: p.delta.x * p.delta.x + p.delta.z * p.delta.z,
            movement_affected_by: Some(block_name_below_feet(server, p)),
            ..Default::default()
        });
    }
    let e = server.entity_of(eid)?;
    Some(EntityQuery {
        entity_type_name: Some(e.kind.type_name()),
        entity_type_id: mc_data::entity::EntityType::from_name(e.kind.type_name())
            .map(|t| t.0 as u32),
        is_player: false,
        on_ground: e.on_ground,
        fall_distance: e.fall_distance,
        tick_count: e.tick_count,
        horizontal_speed_sqr: e.vel.x * e.vel.x + e.vel.z * e.vel.z,
        ..Default::default()
    })
}

/// `Entity.getBlockStateOn` for a player: the block 0.2 below the feet, which the
/// `movement_affected_by` predicate reads (`EntityPredicate`, soul speed).
pub(super) fn block_name_below_feet(server: &beichen_state::ServerState, p: &beichen_player::Player) -> &'static str {
    let pos = mc_data::math::BlockPos::new(
        p.pos.x.floor() as i32,
        (p.pos.y - 0.2).floor() as i32,
        p.pos.z.floor() as i32,
    );
    server.level(p.level).world.block_state(pos).block().name()
}

/// Map the data-driven `immune_blocks` value to the calculator's static tag
/// slot (`#minecraft:blocks_wind_charge_explosions` is the only tag the
/// vanilla enchantment data uses).
pub(super) fn static_immune_tag(name: Option<&str>) -> Option<&'static str> {
    let name = name?
        .strip_prefix('#')
        .unwrap_or_else(|| name.unwrap_or(""));
    match name.strip_prefix("minecraft:").unwrap_or(name) {
        "blocks_wind_charge_explosions" => Some("blocks_wind_charge_explosions"),
        _ => None,
    }
}

/// `ServerLevel.explode` from `ExplodeEffect` (`effects/ExplodeEffect`)
/// — a `SimpleExplosionDamageCalculator`: `damage_type = None` means the blast
/// deals no entity damage and only the knockback pass runs (wind burst).
#[allow(clippy::too_many_arguments)]
pub fn explode_effect(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    center: Vec3,
    radius: f32,
    knockback_multiplier: Option<f32>,
    immune_blocks: Option<&str>,
    create_fire: bool,
    interaction: explosion::BlockInteraction,
    damage_type: Option<&str>,
    owner: Option<i32>,
    attribute_entity: Option<i32>,
    small_particle: &str,
    large_particle: &str,
    sound: &str,
) {
    if radius < explosion::MIN_RADIUS {
        return;
    }
    let calc = explosion::ExplosionDamageCalculator {
        // `ServerExplosion.explode` always runs the ray pass: the calculator's `shouldBlockExplode` is true for every
        // explosion, and the interaction only gates the block pass (`ServerExplosion`).
        explodes_blocks: true,
        damages_entities: damage_type.is_some(),
        knockback_multiplier,
        immune_block_tag: static_immune_tag(immune_blocks),
        position_resistance: None,
        block_hook: explosion::BlockHook::None,
        simple: true,
    };
    // 1) Exploded blocks — only for interactions that affect blocklike
    //    entities (DESTROY / DESTROY_WITH_DECAY). TRIGGER/KEEP leave the
    //    world untouched, which is wind burst's `block_interaction: trigger`.
    // `ServerExplosion.calculateExplodedPositions` draws the ray power from `level.random` (`ServerExplosion`).
    let mut rays = server.take_level_random(level);
    // `ServerExplosion` bounds every explosion's rays by `Level.isInWorldBounds`, this data-driven path included.
    let (min_y, max_y) = (server.level(level).spec.min_y, server.level(level).spec.max_y);
    let mut blocks: Vec<BlockPos> = if calc.explodes_blocks {
        explosion::calculate_exploded_positions(
            center,
            radius,
            &calc,
            |pos| server.level(level).world.block_state(pos),
            |pos| {
                let s = server.level(level).world.block_state(pos);
                if s.physics().has_fluid { 100.0 } else { 0.0 }
            },
            |pos| explosion_in_world_bounds(pos, min_y, max_y),
            // Paper `ServerExplosion` #9 (`Block` #0).
            |state| beichen_state::level::is_destroyable(server.level_knobs(level), state.block()),
            &mut rays,
        )
    } else {
        Vec::new()
    };
    server.put_level_random(level, rays);
    let damages = damage_type.is_some();
    let ty = damage_type
        .and_then(damage::damage_type)
        .or_else(|| damage::damage_type("minecraft:explosion"));
    // The damage source: `attributeToUser ? (type, entity) : (type, position)`
    // (`ExplodeEffect`).
    let src = ty.map(|ty| DamageSource {
        ty,
        causing: attribute_entity.and_then(|eid| entity_query(server, eid)),
        direct: attribute_entity.and_then(|eid| entity_query(server, eid)),
        source_position: attribute_entity.is_none().then_some((center.x, center.y, center.z)),
        direct_position: attribute_entity.and_then(|eid| server.players().players.get(&eid).map(|p| p.pos).or_else(|| server.entity_of(eid).map(|e| e.feet_pos()))).or(Some(center)).map(|p| (p.x, p.y, p.z)),
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: attribute_entity
            .and_then(|eid| server.players().players.get(&eid))
            .is_some(),
        direct_eid: attribute_entity,
        direct_type_name: None,
        location: None,
    });
    let mut density_cache = beichen_combat::explosion::DensityCache::new();
    let lk = server.level_knobs(level);
    let optimize = lk.base != beichen_paper::KnobBase::Vanilla && lk.paper_world.optimize_explosions;
    // 2) Players — knockback always, damage only when the calculator says so.
    // `ServerExplosion.hurtEntities` queries `this.level` only
    // (`ServerExplosion`).
    let player_ids: Vec<i32> = server.players().players.keys().copied().collect();
    // Per-player knockback for the explode packet (`ServerExplosion.hitPlayers`, `ServerExplosion`).
    let mut per_player_kb: Vec<(i32, Vec3)> = Vec::new();
    for pid in player_ids {
        let (ppos, spectator, creative, dead) = match server.players().players.get(&pid) {
            Some(p) if p.level == level => (
                p.pos,
                p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                p.gamemode == beichen_player::GAMEMODE_CREATIVE,
                p.dead,
            ),
            _ => continue,
        };
        // `ServerExplosion.hitPlayers` gate (`ServerExplosion`): `!isSpectator() && (!isCreative() || !abilities.flying)`.
        let flying = server.players().players.get(&pid).is_some_and(|p| p.is_flying);
        if dead || spectator {
            continue;
        }
        let pose_eye = server.players().players.get(&pid).map_or(1.62, |p| beichen_player::pose_eye_height(p.pose));
        let eye = Vec3::new(ppos.x, ppos.y + pose_eye, ppos.z);
        // `getAttributeValue(EXPLOSION_KNOCKBACK_RESISTANCE)` (`ServerExplosion`).
        let kb_resistance = server.players().players.get(&pid).map_or(0.0, |p| p.attributes.value_now("explosion_knockback_resistance"));
        let dx = ppos.x - center.x;
        let dy = ppos.y - center.y;
        let dz = ppos.z - center.z;
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        // `if (!(dist > 1.0))` (`ServerExplosion`): a player out of reach is never asked for its exposure.
        if explosion::blast_dist(distance, radius) > 1.0 {
            continue;
        }
        let aabb = beichen_combat::health::player_hitbox(ppos);
        let world = &server.level(level).world;
        let mut clip = |from: Vec3, to: Vec3| {
            mc_physics::clip_blocks(
                from,
                to,
                &PhysicsWorld { world },
                mc_physics::clip::ShapeMode::Collider,
                mc_physics::clip::FluidMode::None,
            )
            .is_none()
        };
        let exposure = if optimize {
            density_cache.get_seen_percent(center, &aabb, &mut clip)
        } else {
            explosion::get_seen_percent(center, &aabb, &mut clip)
        };
        let Some(hit) = explosion::hurt_entity(
            center,
            radius,
            &calc,
            distance,
            ppos,
            eye,
            false,
            flying,
            true,
            kb_resistance,
            exposure,
            !spectator && (!creative || !flying),
        ) else {
            continue;
        };
        if let Some(p) = server.players_mut().players.get_mut(&pid) {
            p.delta.x += hit.knockback.x;
            p.delta.y += hit.knockback.y;
            p.delta.z += hit.knockback.z;
            p.hurt_marked = true;
        }
        // `hitPlayers.put(player, knockback)` (`ServerExplosion`): the explode packet carries it.
        if let Some(kb) = hit.player_knockback {
            per_player_kb.push((pid, kb));
        }
        // `Entity.pushFromExplosion` → `push` sets `needsSync` (Entity): the tracker pass sends the
        // impulse to the viewers on its motion branch (ServerEntity).
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&pid) {
            tr.needs_sync = true;
        }
        if damages {
            if let (Some(damage), Some(src)) = (hit.damage, src.clone()) {
                beichen_combat::health::hurt_player_full(server, pid, src, damage, None, owner);
            }
        }
    }
    // 3) Mobs — `ServerExplosion.hurtEntities` for living store mobs.
    let eids = crate::vehicle::nearby_store_eids(server, level, beichen_combat::explosion::blast_query_area(center, radius));
    for eid in eids {
        let Some(e) = server.entity_of(eid) else {
            continue;
        };
        if e.removed || !matches!(e.data, EntData::Mob(_)) {
            continue;
        }
        let pos = e.pos;
        let kind = e.kind;
        // `Entity.getEyePosition` (`ServerExplosion`): knockback runs from the eye, not the feet.
        let eye = Vec3::new(pos.x, pos.y + beichen_combat::explosion::eye_height(e, kind), pos.z);
        let kb_resistance = match &e.data {
            EntData::Mob(m) => m.living.attributes.value_now("explosion_knockback_resistance"),
            _ => 0.0,
        };
        let aabb = entity_aabb(kind, pos);
        let dx = pos.x - center.x;
        let dy = pos.y - center.y;
        let dz = pos.z - center.z;
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        if explosion::blast_dist(distance, radius) > 1.0 {
            continue;
        }
        let world = &server.level(level).world;
        let mut clip = |from: Vec3, to: Vec3| {
            mc_physics::clip_blocks(
                from,
                to,
                &PhysicsWorld { world },
                mc_physics::clip::ShapeMode::Collider,
                mc_physics::clip::FluidMode::None,
            )
            .is_none()
        };
        let exposure = if optimize {
            density_cache.get_seen_percent(center, &aabb, &mut clip)
        } else {
            explosion::get_seen_percent(center, &aabb, &mut clip)
        };
        let Some(hit) = explosion::hurt_entity(
            center,
            radius,
            &calc,
            distance,
            pos,
            eye,
            false,
            false,
            true,
            kb_resistance,
            exposure,
            true,
        ) else {
            continue;
        };
        if let Some(e) = server.entity_of_mut(eid) {
            e.vel.x += hit.knockback.x;
            e.vel.y += hit.knockback.y;
            e.vel.z += hit.knockback.z;
        }
        if damages {
            if let (Some(damage), Some(src)) = (hit.damage, src.as_ref()) {
                server.hurt_mob( eid, src, damage, owner);
            }
        }
    }
    // 4) Destroyed blocks + drops (same order as `explode_at_owned`), or — for a
    //    `TRIGGER_BLOCK` blast — the interactable overrides only
    //    (`ServerExplosion.explode` `ServerExplosion`).
    if interaction == explosion::BlockInteraction::TriggerBlock {
        if !blocks.is_empty() {
            let mut shuffle_random = server.take_level_random(level);
            explosion::shuffle(&mut blocks, &mut shuffle_random);
            server.put_level_random(level, shuffle_random);
            if can_trigger_blocks(server, attribute_entity) {
                for pos in &blocks {
                    crate::blocks::explosion_trigger(server, level, *pos);
                }
            }
        }
    } else if interaction != explosion::BlockInteraction::Keep && !blocks.is_empty() {
        // `ServerExplosion.interactWithBlocks` shuffles the list with `level.random` (ServerExplosion), so the
        // drop rolls and the fire rolls of this explosion follow the vanilla block order.
        let mut shuffle_random = server.take_level_random(level);
        explosion::shuffle(&mut blocks, &mut shuffle_random);
        server.put_level_random(level, shuffle_random);
        let decay = matches!(interaction, explosion::BlockInteraction::DestroyWithDecay);
        let indirect = explosion_indirect_source(server, attribute_entity, owner);
        let stacks = explosion_destroy_blocks(
            server,
            level,
            &blocks,
            decay,
            radius,
            damage_type.unwrap_or("minecraft:explosion"),
            attribute_entity,
            indirect,
        );
        // `ServerExplosion.interactWithBlocks` pops the merged stacks after every block is hit (ServerExplosion).
        for c in stacks {
            spawn_item_at(server, level, block_center(c.pos), c.stack);
        }
    }
    if create_fire {
        for pos in &blocks {
            if !level_roll_fire(server, level) {
                continue;
            }
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            let is_air = server.level(level).world.block_state(*pos).is_air();
            let below_solid = server
                .level(level)
                .world
                .block_state(below)
                .physics()
                .solid_render;
            if is_air && below_solid {
                let fs = beichen_world::fire::state_for_position(&mut server.level_ctx(level), *pos);
                server.set_block(level, *pos, fs, beichen_world::update::flags::UPDATE_ALL);
            }
        }
    }
    // 5) `ClientboundExplodePacket` — the packet carries the explosion sound
    // (`ClientboundExplodePacket.explosionSound` + `playSound`), so there is no
    // separate `sound` packet (`ServerLevel.explode`, `ServerLevel`).
    // Vanilla reaches the players of that level within 64 blocks
    // (`player.distanceToSqr(center) < 4096.0`).
    for p in server.players().players.values() {
        if p.level != level {
            continue;
        }
        let (dx, dy, dz) = (p.pos.x - center.x, p.pos.y - center.y, p.pos.z - center.z);
        if dx * dx + dy * dy + dz * dz >= 4096.0 {
            continue;
        }
        let kb = per_player_kb.iter().find(|(id, _)| *id == p.eid).map(|(_, k)| *k);
        p.conn.send(
            wp::Explode::ID,
            &wp::Explode {
                center,
                radius,
                block_count: blocks.len() as i32,
                particle: Some(ParticleOptions::named(
                    if explosion::is_small(radius, interaction) { small_particle } else { large_particle },
                    ParticleData::None,
                )),
                sound: Some(SoundEvent::named(sound)),
                block_particles: explosion_block_particles(DEFAULT_BLOCK_PARTICLES),
            },
        );
        if let Some(impulse) = kb {
            p.conn.send(wp::AddEntityMotion::ID, &wp::AddEntityMotion { id: p.eid, impulse });
        }
    }
    // `MH-053` / `MH-037`: notify anticheat of additive explosion knockback so legit players
    // taking TNT/creeper/crystal/fireball/wind-charge KB don't flag Fly/Speed and anti-KB is caught.
    for (pid, kb) in per_player_kb {
        server.ac_on_player_explosion_velocity( pid, kb);
    }

}

pub(super) fn mk_source<'a>(name: &str, _owner: Option<i32>, pos: Option<Vec3>) -> DamageSource<'a> {
    let ty = damage::damage_type(name)
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: pos.map(|p| (p.x, p.y, p.z)),
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    }
}
