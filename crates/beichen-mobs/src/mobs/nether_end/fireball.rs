//! `AbstractHurtingProjectile` behavior for the dragon fireball and the
//! blaze's small fireball (`DragonFireball`, `SmallFireball`,
//! `AbstractHurtingProjectile`, `ProjectileUtil`, 26.1.2).
//!
//! Vanilla anchors:
//! - `AbstractHurtingProjectile.tick`: `applyInertia`, the
//!   owner/chunk gate (else `discard`), the block clip + entity query over
//!   the movement vector, `rotateTowardsMovement(0.2)`, `setPos`,
//!   inside-block effects + `baseTick`, `shouldBurn` → `igniteForSeconds(1)`,
//!   then `hitTargetOrDeflectSelf`.
//! - `DragonFireball.onHit`: the dragon-breath `AreaEffectCloud`
//!   (radius 3, 600 ticks, `INSTANT_DAMAGE` amp 1, duration scale 0.25,
//!   radius-per-tick `(7 - r) / duration`, owner, recentered on the first
//!   living entity within 16 sq), level event 2006, `discard`. The body runs
//!   for BLOCK hits too — only a hit on the fireball's own owner skips it.
//! - `SmallFireball.onHitEntity/onHitBlock/onHit`: ignite 5 s +
//!   5 `fireball` damage (fire ticks restored when the hurt is refused); a
//!   block hit places fire in the cell it came from when the owner is not a
//!   mob or `mob_griefing` is on; every hit discards.

use mc_data::math::{Aabb, ChunkPos, Vec3};
use mc_physics::{AabbExt, Kinematics};

use beichen_player::entity::store::{EntData, INITIAL_ACCELERATION_POWER, NonPlayerEntity, PhysicsWorld, ProjectileWorld, ThrowableKind};
use beichen_gameplay_world::WorldOps as _;

/// `AbstractHurtingProjectile.DEFLECTION_SCALE`: a deflection halves the push.
const DEFLECTION_SCALE: f64 = 0.5;
/// `getInertia()`: a `float` `0.95F`, widened into the double arithmetic.
const INERTIA: f64 = 0.95_f32 as f64;
/// `getLiquidInertia()`.
const LIQUID_INERTIA: f64 = 0.8;

/// The dragon fireball's `EntityType` registry name — the breath cloud's
/// half-extents key (`EntityType.DRAGON_FIREBALL.sized(1.0F, 1.0F)`).
const FIREBALL_TYPE: &str = "minecraft:dragon_fireball";
/// `EntityType.AREA_EFFECT_CLOUD.sized(6.0F, 0.5F)` — only the height is
/// needed (the port keeps physics centers).
const CLOUD_TYPE: &str = "minecraft:area_effect_cloud";

/// The hurting-projectile flavors the shared tick drives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FireballKind {
    /// `DragonFireball` (`DragonFireball`) — breath cloud, no burn.
    Dragon,
    /// `SmallFireball` (`SmallFireball`) — ignite + 5 fire damage.
    Small,
    /// `LargeFireball` (`LargeFireball`) — 6 fireball damage +
    /// explosion (`shouldBurn` inherited from `Fireball`).
    Large,
    /// `WitherSkull` (`WitherSkull`) — 8 `wither_skull` damage (5 magic
    /// without an owner) + wither effect, power-1.0 explosion, `dangerous`
    /// = inertia 0.73 (`WitherSkull.getInertia`).
    WitherSkull { dangerous: bool },
}

impl FireballKind {
    /// `Fireball.shouldBurn()` (`Fireball`): true for the
    /// small and large fireballs, false for `DragonFireball`
    /// (`DragonFireball`) and `WitherSkull`.
    fn burns(self) -> bool {
        matches!(self, FireballKind::Small | FireballKind::Large)
    }

    /// `AbstractHurtingProjectile.applyInertia`: the per-medium
    /// inertia — the skull's dangerous form overrides `getInertia()` to 0.73.
    fn inertia(self, in_water: bool) -> f64 {
        if in_water {
            return LIQUID_INERTIA;
        }
        match self {
            FireballKind::WitherSkull { dangerous: true } => 0.73,
            _ => INERTIA,
        }
    }
}

/// One hurting-projectile tick (`AbstractHurtingProjectile.tick`).
pub fn tick_hurting_projectile(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    // `ServerLevel.tickNonPassenger`: `entity.tickCount++` before `tick()`
    // (`ServerLevel`). The hit query's `computeMargin` reads it,
    // so a fireball that never ages keeps a zero entity margin.
    match server.entity_of_mut(eid) {
        Some(e) => e.bump_tick(),
        None => return,
    }

    // --- `applyInertia()` (`AbstractHurtingProjectile`) ---
    // `movement.add(movement.normalize().scale(accelerationPower)).scale(inertia)`
    // — no gravity; 0.8 inertia inside water (plus the client-only bubble
    // particles).
    let (mut vel, feet, owner, tick_count, silent, kind, half, accel) = {
        let Some(e) = server.entity_of(eid) else { return };
        let (owner, kind) = match &e.data {
            EntData::DragonFireball { owner, .. } => (owner.or(e.owner), FireballKind::Dragon),
            EntData::SmallFireball { owner, .. } => (owner.or(e.owner), FireballKind::Small),
            EntData::LargeFireball { owner, .. } => (owner.or(e.owner), FireballKind::Large),
            EntData::WitherSkull { owner, dangerous } => {
                (owner.or(e.owner), FireballKind::WitherSkull { dangerous: *dangerous })
            }
            _ => return,
        };
        let half = Kinematics::default_half_extents(e.kind.type_name());
        (e.vel, e.feet_pos(), owner, e.tick_count(), e.silent, kind, half, e.acceleration_power)
    };
    let speed = (vel.x * vel.x + vel.y * vel.y + vel.z * vel.z).sqrt();
    if speed > 0.0 {
        // `Vec3.normalize()` yields the zero vector for a zero-length input,
        // so a fully damped fireball stays at rest.
        let s = accel / speed;
        vel = Vec3::new(vel.x + vel.x * s, vel.y + vel.y * s, vel.z + vel.z * s);
    }
    let in_water = {
        let world = &server.level(level).world;
        mc_physics::is_in_water(feet_box(feet, half), &PhysicsWorld { world })
    };
    let inertia = kind.inertia(in_water);
    vel = Vec3::new(vel.x * inertia, vel.y * inertia, vel.z * inertia);

    // `if (this.level().isClientSide() || (owner == null || !owner.isRemoved())
    //  && this.level().hasChunkAt(this.blockPosition()))` — else
    //  `discard()`. The owner may be a player (a deflected fireball is
    //  re-owned by the deflecting player, `Projectile.deflect`), so the
    //  check covers both stores.
    let owner_alive = owner
        .map(|o| {
            server.players().players.contains_key(&o)
                || server.entity_of(o).is_some_and(|e| !e.removed)
        })
        .unwrap_or(true);
    let chunk_loaded = server.level(level).world.chunks.contains_key(&ChunkPos::new(
        feet.x.floor() as i32 >> 4,
        feet.z.floor() as i32 >> 4,
    ));
    if !owner_alive || !chunk_loaded {
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }

    // `Projectile.checkLeftOwner` (`Projectile`) runs after `applyInertia` and
    // before the move; its result is read by this tick's hit test. `leftOwner` is a LATCH
    // on the projectile (`Projectile`): once the box has cleared the owner it stays
    // true for the rest of the flight. `setOwner` (a deflection re-owns the projectile,
    // `Projectile.deflect` → `setOwner`) does not reset it, so a fireball turned
    // back by a player stays hittable by that player only as vanilla allows.
    let left_owner = {
        let latched = server.entity_of(eid).is_some_and(|e| e.left_owner);
        if latched {
            true
        } else {
            let outside = left_owner(server, owner, feet, half, vel);
            if outside {
                if let Some(e) = server.entity_of_mut(eid) {
                    e.left_owner = true;
                }
            }
            outside
        }
    };

    // --- `ProjectileUtil.getHitResultOnMoveVector` ---
    let from = feet;
    let to = Vec3::new(feet.x + vel.x, feet.y + vel.y, feet.z + vel.z);
    // `level.clipIncludingBorder(new ClipContext(from, to, COLLIDER, NONE, this))` (`ProjectileUtil`).
    let block_hit = {
        let getter = ProjectileWorld {
            world: &server.level(level).world,
            border: server.level(level).border.bounds(),
        };
        mc_physics::clip_including_border(
            from,
            to,
            &getter,
            mc_physics::ShapeMode::Collider,
            mc_physics::FluidMode::None,
        )
    };
    let to_client = block_hit.map(|h| h.location).unwrap_or(to);
    // `getEntityHitResult(level, this, from, to, box.expandTowards(delta)
    //  .inflate(1.0), this::canHitEntity, computeMargin(this))` — an entity
    //  hit overrides the block hit entirely.
    let margin = mc_physics::spawn_margin(tick_count);
    let entity_hit = fireball_entity_hit(server, eid, from, to_client, margin, owner, left_owner, half, vel);

    // `ProjectileUtil.rotateTowardsMovement(this, 0.2F)` + `setPos`
    // .
    let new_feet = entity_hit.map(|(_, loc)| loc).unwrap_or(to_client);
    rotate_towards_movement(server, eid, vel);
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = vel;
        e.pos = Vec3::new(new_feet.x, new_feet.y + half.y, new_feet.z);
    }

    // `this.applyEffectsFromBlocks()` + `super.tick()`: the base
    // tick (fire state, `checkBelowWorld`, lava/fire inside effects) runs
    // before the hit handling. `hurtServer` is a no-op for hurting
    // projectiles, so contact can only ignite the projectile.
    let result = mc_physics::StepResult {
        rest_skip: false,
        applied: Vec3::default(),
        flags: Default::default(),
        on_ground: false,
        block_hit: None,
        stuck_in_ground: false,
    };
    crate::entities::entity_base_tick(server, eid, &result);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `shouldBurn()`: true for `Fireball`s (`AbstractHurtingProjectile:
    // 147-149`) → `igniteForSeconds(1.0F)` every tick; false for
    // `DragonFireball` (`DragonFireball`).
    if kind.burns() {
        crate::mobs::ignite_entity_seconds(server, eid, 1.0);
    }

    // `if (hitResult.getType() != MISS && this.isAlive()) this.hitTargetOrDeflectSelf(hitResult)`
    // . A breeze (`#deflects_projectiles`) turns the fireball around and the hit stops
    // here: no `onHit`, and no block hit this tick (`mobs/breeze.rs`).
    if let Some((victim, _)) = entity_hit {
        if crate::mobs::breeze::deflect_entity_hit(server, eid, victim) {
            return;
        }
    }
    if let Some((victim, _)) = entity_hit {
        crate::entities::notify_projectile_impact(server, eid, Some(victim), None);
    } else if let Some(hit) = block_hit {
        crate::entities::notify_projectile_impact(server, eid, None, Some(hit.pos));
    }
    match kind {
        FireballKind::Small => {
            if let Some((victim, _)) = entity_hit {
                small_fireball_hit_entity(server, eid, victim, owner);
            } else if let Some(hit) = block_hit {
                small_fireball_hit_block(server, eid, owner, hit);
            } else {
                return;
            }
            // `SmallFireball.onHit` → `discard()`.
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
            return;
        }
        FireballKind::Large => {
            // `Fireball.onHit` (`Fireball`) → `onHitEntity` /
            // `onHitBlock`; then `LargeFireball.onHit`'s explosion
            // (`LargeFireball`), followed by `discard()`.
            // The tick only reaches here on a real hit
            // (`hitResult != MISS`).
            if entity_hit.is_none() && block_hit.is_none() {
                return;
            }
            // `ProjectileHitEvent` fires before the hit applies (`Projectile.onHit`
            // → `Fireball.onHit`, `Fireball`): the Biden blast burst
            // plays before the damage and the explosion.
            if server.listens(beichen_state::hooks::EventKind::FireballHit) {
                let mut g = server.take_game_slot();
                if let Some(g) = g.as_mut() {
                    g.on_fireball_hit(server.as_host_ops_mut(), eid);
                }
                let _ = server.swap_game_slot(g);
            }
            if let Some((victim, _)) = entity_hit {
                large_fireball_hit_entity(server, eid, victim, owner);
            }
            large_fireball_explode(server, eid, owner);
            return;
        }
        FireballKind::WitherSkull { .. } => {
            // `WitherSkull.onHit`: damage the victim, then the power-1.0
            // explosion + discard (`WitherSkull`).
            if entity_hit.is_none() && block_hit.is_none() {
                return;
            }
            if let Some((victim, _)) = entity_hit {
                wither_skull_hit_entity(server, eid, victim, owner);
            }
            wither_skull_explode(server, eid, owner);
            return;
        }
        FireballKind::Dragon => {}
    }
    if let Some((victim, _)) = entity_hit {
        // `hitResult.getType() != ENTITY || !this.ownedBy(entity)`
        // (`DragonFireball`): a hit on the fireball's own owner
        // does nothing at all — no cloud, no discard.
        if Some(victim) == owner {
            return;
        }
        breath_cloud(server, eid, owner, silent);
    } else if block_hit.is_some() {
        breath_cloud(server, eid, owner, silent);
    }
}

/// `SmallFireball.onHitEntity` (`SmallFireball`): ignite the
/// victim for 5 s, then `hurtServer(fireball(this, owner), 5.0)`; a refused
/// hurt restores the victim's previous fire ticks.
fn small_fireball_hit_entity(server: &mut beichen_state::ServerState, eid: i32, victim: i32, owner: Option<i32>) {
    use beichen_player::entity::store::EntityKind;
    let prev_fire = server
        .entity_of(victim)
        .map(|e| e.remaining_fire_ticks)
        .or_else(|| server.players().players.get(&victim).map(|p| p.fire_ticks));
    crate::mobs::ignite_entity_seconds(server, victim, 5.0);
    // `DamageSources.fireball(fireball, owner)` (DamageSources): `UNATTRIBUTED_FIREBALL` without an owner,
    // else `FIREBALL` attributed to the owner. `on_fire` is in the `no_knockback` tag, the fireball types are not.
    let ty_name = if owner.is_some() { "minecraft:fireball" } else { "minecraft:unattributed_fireball" };
    let ty = mc_rules::damage::damage_type(ty_name)
        .or_else(|| mc_rules::damage::damage_type("minecraft:generic"))
        .expect("generic damage type registered");
    let src_pos = server.entity_of(eid).map(|e| e.feet_pos());
    let causing_is_player = owner.is_some_and(|o| server.players().players.contains_key(&o));
    let source = mc_rules::damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: src_pos.map(|p| (p.x, p.y, p.z)),
        is_direct: Some(owner.is_none()),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: !causing_is_player && owner.is_some(),
        causing_is_player,
        direct_eid: Some(eid),
        direct_type_name: None,
        location: None,
    };
    let victim_kind = server.entity_of(victim).map(|e| e.kind);
    let hurt = match victim_kind {
        Some(EntityKind::EndCrystal) => {
            crate::mobs::crystal::hurt_crystal(server, victim, &source, 5.0, owner)
        }
        Some(k) if k.is_mob() => crate::mobs::hurt_mob(server, victim, &source, 5.0, owner),
        Some(_) => false,
        // A shield block, invulnerability window or refused hit answers `false`, which
        // restores the pre-ignite fire ticks below (`setRemainingFireTicks(i)`).
        None => beichen_combat::health::hurt_player_with_attacker(server, victim, source, 5.0, None, owner),
    };
    if let Some(prev) = prev_fire {
        if let Some(p) = server.players_mut().players.get_mut(&victim) {
            p.fire_ticks = fire_ticks_after_hit(hurt, prev, p.fire_ticks);
        } else if let Some(e) = server.entity_of_mut(victim) {
            e.remaining_fire_ticks = fire_ticks_after_hit(hurt, prev, e.remaining_fire_ticks);
        }
    }
}

/// `SmallFireball.onHitEntity`'s fire bookkeeping: the 5 s ignition only sticks when
/// `hurtServer` landed; a blocked (shield) or refused hit puts the previous
/// `remainingFireTicks` back.
fn fire_ticks_after_hit(hurt: bool, prev: i32, ignited: i32) -> i32 {
    if hurt { ignited } else { prev }
}

#[cfg(test)]
mod small_fireball_fire_tests {
    use super::fire_ticks_after_hit;

    #[test]
    fn shield_blocked_hit_restores_previous_fire() {
        assert_eq!(fire_ticks_after_hit(false, 0, 100), 0);
        assert_eq!(fire_ticks_after_hit(false, 40, 100), 40);
    }

    #[test]
    fn landed_hit_keeps_the_ignition() {
        assert_eq!(fire_ticks_after_hit(true, 0, 100), 100);
    }
}

/// `SmallFireball.onHitBlock` (`SmallFireball`): fire in the
/// air cell on the hit face's side, unless a mob shot it with
/// `mob_griefing` off.
fn small_fireball_hit_block(server: &mut beichen_state::ServerState, eid: i32, owner: Option<i32>, hit: mc_physics::BlockHit) {
    let owner_is_mob = owner
        .and_then(|o| server.entity_of(o))
        .is_some_and(|e| e.kind.is_mob());
    if owner_is_mob
        && !beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::MOB_GRIEFING,
        )
    {
        return;
    }
    let level = server.entity_level(eid);
    let (dx, dy, dz) = hit.face.step();
    let pos = mc_data::math::BlockPos::new(hit.pos.x + dx, hit.pos.y + dy, hit.pos.z + dz);
    if !server.level(level).world.block_state(pos).is_air() {
        return;
    }
    // `BaseFireBlock.getState(level, pos)` + `setBlockAndUpdate` (flags 3).
    let state = beichen_world::fire::state_for_position(&mut server.level_ctx(level), pos);
    server.set_block(level, pos, state, beichen_world::update::flags::UPDATE_ALL);
}

/// `LargeFireball.onHitEntity` (`LargeFireball`): 6.0
/// `fireball` damage (or `unattributed_fireball` without an owner), attributed to the
/// fireball + its owner. `EnchantmentHelper.doPostAttackEffects` is a
/// no-op here (an ownerless weapon has no post-attack effects).
fn large_fireball_hit_entity(server: &mut beichen_state::ServerState, eid: i32, victim: i32, owner: Option<i32>) {
    use beichen_player::entity::store::EntityKind;
    let ty_name = if owner.is_some() { "minecraft:fireball" } else { "minecraft:unattributed_fireball" };
    let ty = mc_rules::damage::damage_type(ty_name)
        .or_else(|| mc_rules::damage::damage_type("minecraft:generic"))
        .expect("generic damage type registered");
    let src_pos = server.entity_of(eid).map(|e| e.feet_pos());
    // `LivingEntity.dealDefaultKnockback` (LivingEntity): the direct entity is a `Projectile`, so the
    // push runs along its delta (`Projectile.calculateHorizontalHurtKnockbackDirection`, Projectile),
    // not from `source.getSourcePosition()`. The hit's knockback and hurt animation (`indicateDamage`) depend on it.
    let direct_vel = server.entity_of(eid).map(|e| (e.vel.x, e.vel.z));
    let causing_is_player = owner.is_some_and(|o| server.players().players.contains_key(&o));
    // `damageSources().fireball(fireball, owner)` carries BOTH entities:
    // `getDirectEntity() instanceof LargeFireball` and
    // `getEntity() instanceof Player` are what `Ghast.isReflectedFireball`
    // reads (`Ghast`).
    let direct = mc_rules::enchant::EntityQuery {
        entity_type_name: Some("minecraft:fireball"),
        ..Default::default()
    };
    let causing = owner.map(|o| {
        let name = if server.players().players.contains_key(&o) {
            "minecraft:player"
        } else {
            match server.entity_of(o) {
                Some(e) => e.kind.type_name(),
                None => "minecraft:player",
            }
        };
        mc_rules::enchant::EntityQuery {
            entity_type_name: Some(name),
            is_player: causing_is_player,
            ..Default::default()
        }
    });
    let source = mc_rules::damage::DamageSource {
        ty,
        causing,
        direct: Some(direct),
        source_position: None,
        direct_position: src_pos.map(|p| (p.x, p.y, p.z)),
        // The ownerless overload uses the fireball for both entities
        // (`DamageSources`).
        is_direct: Some(owner.is_none()),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: direct_vel,
        causing_is_living_non_player: !causing_is_player && owner.is_some(),
        causing_is_player,
        direct_eid: Some(eid),
        direct_type_name: None,
        location: None,
    };
    let victim_kind = server.entity_of(victim).map(|e| e.kind);
    match victim_kind {
        Some(EntityKind::EndCrystal) => {
            crate::mobs::crystal::hurt_crystal(server, victim, &source, 6.0, owner);
        }
        Some(k) if k.is_mob() => {
            crate::mobs::hurt_mob(server, victim, &source, 6.0, owner);
        }
        Some(_) => {}
        None => {
            beichen_combat::health::hurt_player_with_attacker(
                server, victim, source, 6.0, None, owner,
            );
        }
    }
}

/// `LargeFireball.onHit`'s explosion (`LargeFireball`):
/// `level.explode(this, x, y, z, explosionPower, MOB_GRIEFING,
/// ExplosionInteraction.MOB)` then `discard()`.
fn large_fireball_explode(server: &mut beichen_state::ServerState, eid: i32, owner: Option<i32>) {
    let (level, center, power) = match server.entity_of(eid) {
        Some(e) => (
            e.level,
            // `this.getX()/getY()/getZ()` — the entity position (feet).
            e.feet_pos(),
            match &e.data {
                EntData::LargeFireball { explosion_power, .. } => *explosion_power,
                _ => return,
            },
        ),
        None => return,
    };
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
    // `ServerExplosion.damageSource = damageSources().explosion(this)` →
    // `PLAYER_EXPLOSION` when the fireball has an indirect source (its
    // owner), else `EXPLOSION` (`DamageSources` +
    // `Explosion.getIndirectSourceEntity`).
    let damage_type_name = if owner.is_some() {
        "minecraft:player_explosion"
    } else {
        "minecraft:explosion"
    };
    // `ExplosionPrimeEvent` (`LargeFireball.onHit`, `LargeFireball`):
    // the vanilla radius and fire flag, which a listener may rewrite or cancel.
    // `fire` is the mob-griefing rule (vanilla). A cancelled prime skips the
    // explosion; the fireball still ends (`discard()`).
    let vanilla = (power as f32, mob_griefing);
    let prime = if server.listens(beichen_state::hooks::EventKind::ExplosionPrime) {
        let mut g = server.take_game_slot();
        let prime = match g.as_mut() {
            Some(g) => g.on_explosion_prime(server.as_host_ops_mut(), eid, vanilla.0, vanilla.1),
            None => Some(vanilla),
        };
        let _ = server.swap_game_slot(g);
        prime
    } else {
        Some(vanilla)
    };
    if let Some((radius, fire)) = prime {
        // `level.explode(this, …, grief, MOB)` (`LargeFireball`): the fireball is the
        // direct source and is skipped by the blast.
        crate::entities::explode_at_owned(
            server,
            level,
            center,
            radius,
            damage_type_name,
            interaction,
            Some(eid),
            owner,
            fire,
        );
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// `WitherSkull.onHitEntity` (`WitherSkull`): with a living owner,
/// 8.0 `wither_skull` damage (the owner heals 5.0 when the victim dies);
/// without one, 5.0 `magic`. A landed hit applies Wither 1 for 10 s on normal
/// / 40 s on hard difficulty (`MobEffects.WITHER`, amplifier 1).
fn wither_skull_hit_entity(server: &mut beichen_state::ServerState, eid: i32, victim: i32, owner: Option<i32>) {
    use beichen_player::entity::store::EntityKind;
    let owner_is_living = owner
        .map(|o| server.players().players.contains_key(&o) || server.entity_of(o).is_some())
        .unwrap_or(false);
    let (damage, ty_name) = if owner_is_living {
        (8.0, "minecraft:wither_skull")
    } else {
        (5.0, "minecraft:magic")
    };
    let ty = mc_rules::damage::damage_type(ty_name)
        .or_else(|| mc_rules::damage::damage_type("minecraft:magic"))
        .or_else(|| mc_rules::damage::damage_type("minecraft:generic"))
        .expect("magic damage type registered");
    let src_pos = server.entity_of(eid).map(|e| e.feet_pos());
    let causing_is_player = owner.is_some_and(|o| server.players().players.contains_key(&o));
    let source = mc_rules::damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: src_pos.map(|p| (p.x, p.y, p.z)),
        is_direct: Some(!owner_is_living),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: owner_is_living && !causing_is_player,
        causing_is_player,
        direct_eid: Some(eid),
        direct_type_name: None,
        location: None,
    };
    let victim_kind = server.entity_of(victim).map(|e| e.kind);
    let hurt = match victim_kind {
        Some(EntityKind::EndCrystal) => {
            crate::mobs::crystal::hurt_crystal(server, victim, &source, damage, owner)
        }
        Some(k) if k.is_mob() => {
            crate::mobs::hurt_mob(server, victim, &source, damage, owner)
        }
        Some(_) => false,
        None => {
            let before = server.players().players.get(&victim).map(|p| p.health).unwrap_or(0.0);
            beichen_combat::health::hurt_player_with_attacker(
                server, victim, source, damage, None, owner,
            );
            server.players().players.get(&victim).map(|p| p.health < before).unwrap_or(false)
        }
    };
    if !hurt {
        return;
    }
    // `livingOwner.heal(5.0F)` when the victim died.
    let victim_dead = !server.players().players.contains_key(&victim)
        && server
            .entity_of(victim)
            .map(|e| e.removed || matches!(&e.data, EntData::Mob(m) if m.living.dead))
            .unwrap_or(true);
    if victim_dead {
        if let Some(o) = owner {
            if owner_is_living {
                crate::mobs::heal_mob(server, o, 5.0);
            }
        }
    }
    // `Difficulty.NORMAL` → 10 s, `HARD` → 40 s; wither amplifier 1
    // . The victim is a LivingEntity by construction (players and
    // mobs both hold effects).
    let seconds = match server.core().config.difficulty.as_str() {
        "normal" => 10,
        "hard" => 40,
        _ => 0,
    };
    if seconds > 0 {
        if let Some(wither) = mc_rules::effects::MobEffect::from_name("minecraft:wither") {
            let mut instance = mc_rules::effects::MobEffectInstance::new(wither, 20 * seconds);
            instance.amplifier = 1;
            // Players and mobs take different `addEffect` paths
            // (`health::apply_effect` is the player half).
            if server.players().players.contains_key(&victim) {
                beichen_combat::health::apply_effect(server, victim, instance);
            } else {
                crate::mobs::apply_effect_mob(server, victim, instance);
            }
        }
    }
}

/// `WitherSkull.onHit` (`WitherSkull`):
/// `level.explode(this, x, y, z, 1.0F, MOB_GRIEFING, MOB)` then `discard()`.
fn wither_skull_explode(server: &mut beichen_state::ServerState, eid: i32, owner: Option<i32>) {
    let (level, center) = match server.entity_of(eid) {
        Some(e) => (e.level, e.feet_pos()),
        None => return,
    };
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
    // `level.explode(this, …, 1.0F, false, MOB)` (`WitherSkull`): the skull is the
    // direct source and is skipped by the blast. Its owner, the wither, is the indirect source,
    // so the damage type is `player_explosion` when there is one
    // (`Explosion.getIndirectSourceEntity` + `DamageSources.explosion`).
    let damage_type_name = if owner.is_some() {
        "minecraft:player_explosion"
    } else {
        "minecraft:explosion"
    };
    crate::entities::explode_at_owned(
        server,
        level,
        center,
        1.0,
        damage_type_name,
        interaction,
        Some(eid),
        owner,
        false,
    );
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// `#minecraft:redirectable_projectile` (`EntityTypeTags.REDIRECTABLE_PROJECTILE`,
/// `redirectable_projectile.json`: `fireball`, `wind_charge`, `breeze_wind_charge`). The
/// tag is the authority (`Player.deflectProjectile`, `Player`); the match
/// below only maps our stored kinds onto the type names the tag is keyed by.
pub fn is_redirectable_projectile(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let name = match &e.data {
        EntData::LargeFireball { .. } => "minecraft:fireball",
        EntData::Throwable { kind: ThrowableKind::WindCharge, .. } => "minecraft:wind_charge",
        EntData::Throwable { kind: ThrowableKind::BreezeWindCharge, .. } => "minecraft:breeze_wind_charge",
        _ => return false,
    };
    mc_data::entity::EntityType::from_name(name).is_some_and(|ty| {
        mc_data::tags::contains(
            "minecraft:entity_type",
            "minecraft:redirectable_projectile",
            ty.0,
        )
    })
}

/// `Projectile.deflect(AIM_DEFLECT, deflectingEntity, newOwner, byAttack)`
/// (`Projectile` + `ProjectileDeflection`):
/// the projectile's velocity becomes the deflector's look angle (unit
/// length) and its owner is reassigned to the deflector.
///
/// `#redirectable_projectile` (`redirectable_projectile.json`) is
/// fireball / wind_charge / breeze_wind_charge. A `WindCharge` refuses while
/// `noDeflectTicks > 0` (`WindCharge`): it starts at 5 and loses
/// one per tick. `tick_throwable` increments `life` after each tick's physics,
/// so `life < 5` is exactly that window. Returns `false` when the projectile
/// is not redirectable or refuses.
pub fn deflect_aim(server: &mut beichen_state::ServerState, eid: i32, deflector: Option<i32>) -> bool {
    let look = deflector.and_then(|d| entity_look_angle(server, d));
    let Some(e) = server.entity_of_mut(eid) else { return false };
    match &mut e.data {
        EntData::LargeFireball { owner, .. } => *owner = deflector,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge,
            life,
            ..
        } if *life < 5 => return false,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge,
            owner,
            ..
        } => *owner = deflector,
        _ => return false,
    }
    if let Some(v) = look {
        e.vel = v;
    }
    // `setOwner(newOwner)`.
    e.owner = deflector;
    // `onDeflection(byAttack = true)`: a player's attack resets the push.
    on_deflection(e, true);
    // `AIM_DEFLECT` sets `needsSync` (`ProjectileDeflection`): the
    // tracker resends the motion (and, for a hurting projectile, the power)
    // this tick instead of on the next `updateInterval` boundary. Without it
    // the client keeps its own copy on the pre-deflection course for up to
    // `updateInterval` ticks — playtest row 28's "it turned around toward him
    // again".
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
        tr.needs_sync = true;
    }
    true
}

/// `Projectile.setOwner(damageSource.getEntity())` for the explosion redirect
/// (`ServerExplosion`): a `#redirectable_projectile` pushed by a blast is reassigned
/// to the blast's indirect source. Velocity is untouched and there is no `noDeflectTicks` gate,
/// unlike [`deflect_aim`].
pub fn set_projectile_owner(server: &mut beichen_state::ServerState, eid: i32, owner: Option<i32>) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    match &mut e.data {
        EntData::LargeFireball { owner: o, .. } => *o = owner,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge,
            owner: o,
            ..
        } => *o = owner,
        _ => {}
    }
    e.owner = owner;
}

/// `AbstractHurtingProjectile.onDeflection(byAttack)`: a
/// player's attack resets the push to `INITIAL_ACCELERATION_POWER`; any other
/// deflection (a breeze's `ProjectileDeflection.REVERSE`) halves it. The fireball
/// kinds keep it in `acceleration_power`; the wind charges keep it in
/// `Throwable.accel`, which the wind-charge step reads (`AbstractWindCharge`
/// extends `AbstractHurtingProjectile`, `AbstractWindCharge`). The other
/// projectiles keep their own empty `onDeflection` (`Projectile`).
pub fn on_deflection(e: &mut NonPlayerEntity, by_attack: bool) {
    if let EntData::Throwable {
        kind: ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge,
        accel,
        ..
    } = &mut e.data
    {
        if by_attack {
            *accel = INITIAL_ACCELERATION_POWER;
        } else {
            *accel *= DEFLECTION_SCALE;
        }
        return;
    }
    if !matches!(
        e.data,
        EntData::DragonFireball { .. }
            | EntData::SmallFireball { .. }
            | EntData::LargeFireball { .. }
            | EntData::WitherSkull { .. }
    ) {
        return;
    }
    if by_attack {
        e.acceleration_power = INITIAL_ACCELERATION_POWER;
    } else {
        e.acceleration_power *= DEFLECTION_SCALE;
    }
}

/// `Entity.getLookAngle()` (`Entity`) =
/// `calculateViewVector(getXRot(), getYRot())`.
fn entity_look_angle(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(view_vector(p.x_rot, p.y_rot));
    }
    let e = server.entity_of(eid)?;
    Some(view_vector(e.x_rot, e.y_rot))
}

/// `Entity.calculateViewVector(xRot, yRot)` (`Entity`).
pub fn view_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    let real_x = x_rot * 0.017453292;
    let real_y = -y_rot * 0.017453292;
    let y_cos = mc_rules::mth::cos(f64::from(real_y));
    let y_sin = mc_rules::mth::sin(f64::from(real_y));
    let x_cos = mc_rules::mth::cos(f64::from(real_x));
    let x_sin = mc_rules::mth::sin(f64::from(real_x));
    Vec3::new(
        (y_sin * x_cos) as f64,
        (-x_sin) as f64,
        (y_cos * x_cos) as f64,
    )
}

/// The fireball's own AABB at a feet position — vanilla
/// `EntityDimensions.makeBoundingBox(x, y, z)`.
fn feet_box(feet: Vec3, half: Vec3) -> Aabb {
    Aabb::new(
        feet.x - half.x,
        feet.y,
        feet.z - half.z,
        feet.x + half.x,
        feet.y + half.y * 2.0,
        feet.z + half.z,
    )
}

/// Store-entry AABB from the physics CENTER (the `entities::entity_aabb`
/// convention; mobs carry their own `MobData` dimensions).
pub fn store_box(e: &NonPlayerEntity) -> Aabb {
    let (w, h) = match &e.data {
        EntData::Mob(mob) => mob.dims(),
        _ => e.kind.dims(),
    };
    let (w2, h2) = (w as f64 / 2.0, h as f64 / 2.0);
    Aabb::new(
        e.pos.x - w2,
        e.pos.y - h2,
        e.pos.z - w2,
        e.pos.x + w2,
        e.pos.y + h2,
        e.pos.z + w2,
    )
}

/// A store entry's box as a projectile query sees it (players use the port's
/// `player_hitbox`).
fn entry_box(server: &beichen_state::ServerState, eid: i32) -> Option<Aabb> {
    if let Some(e) = server.entity_of(eid) {
        return Some(store_box(e));
    }
    server
        .players().players
        .get(&eid)
        .map(|p| beichen_combat::health::player_hitbox(p.pos))
}

/// `Entity.canBeHitByProjectile()` (`Entity`) =
/// `isAlive() && isPickable()`; the per-kind `isPickable` overrides
/// (`LivingEntity` → `!isRemoved()`; `Player` →
/// also `!isSpectator()`; `EndCrystal` → always true;
/// `EnderDragon` → false; base `Entity` → false;
/// `AbstractArrow` → `super && !inGround`).
///
/// `AbstractHurtingProjectile.canHitEntity` additionally rejects
/// `entity.noPhysics`; the port has no per-entity `noPhysics`
/// flag, so every store entity counts as physical. `EnderDragonPart`s are
/// not in the entity store (`Level.dragon_parts` only), so the dragon — and
/// its parts — never enter the query.
pub fn can_be_hit_by_projectile(e: &NonPlayerEntity) -> bool {
    if e.removed {
        return false;
    }
    match &e.data {
        // `LivingEntity.isPickable` — dead mobs are removed by the despawn
        // pass; the store briefly keeps a `mob.living.dead` body.
        EntData::Mob(mob) => !mob.living.dead,
        // `ArmorStand extends LivingEntity`.
        EntData::ArmorStand { .. } => true,
        // `EndCrystal.isPickable` = true.
        EntData::Crystal(_) => true,
        // `AbstractArrow.isPickable` = `super && !inGround`.
        EntData::Arrow { in_ground, .. } => !in_ground,
        // `ThrownTrident` inherits `AbstractArrow.isPickable` (`!inGround`).
        EntData::Trident { in_ground, .. } => !in_ground,
        // `Projectile.isPickable()` = `is(#redirectable_projectile)`
        // (`Projectile`) — ghast `LargeFireball` and wind charges are
        // redirectable, so projectiles can hit and deflect them.
        EntData::LargeFireball { .. }
        | EntData::Throwable {
            kind: beichen_player::entity::store::ThrowableKind::WindCharge
                | beichen_player::entity::store::ThrowableKind::BreezeWindCharge,
            ..
        } => true,
        // `EnderDragon.isPickable` = false; `Projectile` (base) and every
        // other store kind (items, orbs, clouds, TNT, falling blocks,
        // fireworks, minecarts, thrown items) → `Entity.isPickable` false.
        _ => false,
    }
}

/// `Entity.getRootVehicle()` (`Entity`) via the port's
/// `passengers` links.
pub fn root_vehicle(server: &beichen_state::ServerState, eid: i32) -> i32 {
    let mut cur = eid;
    // `Entity.mount` refuses cycles; the cap is defensive only.
    for _ in 0..32 {
        match beichen_gameplay_world::passengers::vehicle_of(server, cur) {
            Some(v) => cur = v,
            None => break,
        }
    }
    cur
}

/// `Projectile.isOutsideOwnerCollisionRange()` (`Projectile`):
/// true when the owner's root vehicle and its pickable self+passengers do not
/// intersect the flight box (`bb.expandTowards(delta).inflate(1.0)`).
///
/// `CAN_BE_PICKED` is `Entity::isPickable` (`EntitySelector`), so the
/// ender dragon (not pickable) never blocks its own fireball.
fn left_owner(server: &beichen_state::ServerState, owner: Option<i32>, feet: Vec3, half: Vec3, vel: Vec3) -> bool {
    let Some(owner) = owner else { return true };
    let flight = feet_box(feet, half)
        .expanded_towards_vec(vel)
        .inflated_uniform(1.0);
    let root = root_vehicle(server, owner);
    // `getSelfAndPassengers()` — the root plus every transitive passenger.
    let mut stack = vec![root];
    let mut seen: Vec<i32> = Vec::new();
    while let Some(id) = stack.pop() {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let pickable = match server.entity_of(id) {
            Some(e) => can_be_hit_by_projectile(e),
            None => server
                .players().players
                .get(&id)
                .is_some_and(|p| p.gamemode != beichen_player::GAMEMODE_SPECTATOR),
        };
        if pickable {
            if let Some(bb) = entry_box(server, id) {
                if flight.intersects(&bb) {
                    return false;
                }
            }
        }
        if let Some(e) = server.entity_of(id) {
            for p in &e.passengers {
                stack.push(*p);
            }
        }
    }
    true
}

/// `ProjectileUtil.getEntityHitResult`: the nearest candidate
/// AABB (inflated by `computeMargin`) clipped against `from → to`, skipping
/// entities that fail `canHitEntity` (`Projectile` +
/// `AbstractHurtingProjectile.canHitEntity`: `owner == null || leftOwner ||
/// !owner.isPassengerOfSameVehicle(entity)`).
///
/// Candidates are pre-filtered by the search box exactly like
/// `Level.getEntities(except, box, predicate)`; players first, then store
/// entities (vanilla's chunk-section order is not observable).
#[allow(clippy::too_many_arguments)]
fn fireball_entity_hit(
    server: &beichen_state::ServerState,
    eid: i32,
    from: Vec3,
    to: Vec3,
    margin: f32,
    owner: Option<i32>,
    left_owner: bool,
    half: Vec3,
    vel: Vec3,
) -> Option<(i32, Vec3)> {
    let level = server.entity_level(eid);
    let feet = from;
    let search = feet_box(feet, half)
        .expanded_towards_vec(vel)
        .inflated_uniform(1.0);
    let owner_root = owner.map(|o| root_vehicle(server, o));
    let blocked_by_owner = |candidate: i32| {
        if left_owner {
            return false;
        }
        match owner_root {
            Some(r) => r == root_vehicle(server, candidate),
            None => false,
        }
    };
    let mut candidates: Vec<(u64, Aabb)> = Vec::new();
    for (pid, p) in server.players().players.iter() {
        if p.level != level || p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.dead {
            continue;
        }
        if blocked_by_owner(*pid) {
            continue;
        }
        let bb = beichen_combat::health::player_hitbox(p.pos);
        if search.intersects(&bb) {
            candidates.push((*pid as u64, bb));
        }
    }
    for e in server.level(level).entities.iter() {
        if e.eid == eid || !can_be_hit_by_projectile(e) {
            continue;
        }
        if blocked_by_owner(e.eid) {
            continue;
        }
        let bb = store_box(e);
        if search.intersects(&bb) {
            candidates.push((e.eid as u64, bb));
        }
    }
    // `bb.inflate(entityMargin).clip(from, to)`, nearest to `from` (strict
    // `<`) wins — `mc_physics::entity_hit`.
    mc_physics::entity_hit(from, to, candidates, margin)
        .map(|(id, loc)| (id as i32, loc))
}

/// `ProjectileUtil.rotateTowardsMovement(this, 0.2F)`.
fn rotate_towards_movement(server: &mut beichen_state::ServerState, eid: i32, movement: Vec3) {
    let lsq = movement.x * movement.x + movement.y * movement.y + movement.z * movement.z;
    if lsq == 0.0 {
        return;
    }
    // `Mth.atan2`'s degree factor (`Mth`).
    const RAD_TO_DEG: f64 = 57.2957763671875;
    let sd = (movement.x * movement.x + movement.z * movement.z).sqrt();
    let new_y = (mc_ai::mth::atan2(movement.z, movement.x) * RAD_TO_DEG) as f32 + 90.0;
    let new_x = (mc_ai::mth::atan2(sd, movement.y) * RAD_TO_DEG) as f32 - 90.0;
    let Some(e) = server.entity_of_mut(eid) else { return };
    // `xRotO`/`yRotO` were set from the current rotation before this tick
    // (`Entity.setOldPosAndRot`), so the stored rotation doubles as the "O"
    // value; the wrap loops adjust that local copy only.
    let mut y_old = e.y_rot;
    let mut x_old = e.x_rot;
    while new_x - x_old < -180.0 {
        x_old -= 360.0;
    }
    while new_x - x_old >= 180.0 {
        x_old += 360.0;
    }
    while new_y - y_old < -180.0 {
        y_old -= 360.0;
    }
    while new_y - y_old >= 180.0 {
        y_old += 360.0;
    }
    // `Mth.lerp(0.2, old, new)`.
    e.x_rot = x_old + 0.2 * (new_x - x_old);
    e.y_rot = y_old + 0.2 * (new_y - y_old);
}

/// `DragonFireball.onHit`'s effect body (`DragonFireball`):
/// the breath cloud at the fireball's position (recentered on the first
/// living entity within 16 sq), level event 2006, `discard`.
///
/// `super.onHit(hitResult)` (`Projectile.onHitBlock` →
/// `BlockState.onProjectileHit`) has no ported block behaviour — vanilla's
/// base is a no-op and no End block overrides it.
fn breath_cloud(server: &mut beichen_state::ServerState, eid: i32, owner: Option<i32>, silent: bool) {
    let level = server.entity_level(eid);
    let half = Kinematics::default_half_extents(FIREBALL_TYPE);
    let cloud_half = Kinematics::default_half_extents(CLOUD_TYPE);
    let (feet, fire_pos) = {
        let Some(e) = server.entity_of(eid) else { return };
        (
            e.feet_pos(),
            crate::entities::block_pos_of(e.feet_pos()),
        )
    };

    // `List<LivingEntity> entitiesOfClass = level.getEntitiesOfClass(
    //  LivingEntity.class, getBoundingBox().inflate(4.0, 2.0, 4.0))`.
    // The port's cloud victim scan applies effects to players only, but the
    // recenter pick is vanilla's living-entity query: players and mobs.
    let search = feet_box(feet, half).inflated(4.0, 2.0, 4.0);
    let mut recenter: Option<Vec3> = None;
    for p in server.players().players.values() {
        if p.level != level || p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        let bb = beichen_combat::health::player_hitbox(p.pos);
        if !search.intersects(&bb) {
            continue;
        }
        // `this.distanceToSqr(entity) < 16.0` — feet positions, 4 blocks.
        let dx = p.pos.x - feet.x;
        let dy = p.pos.y - feet.y;
        let dz = p.pos.z - feet.z;
        if dx * dx + dy * dy + dz * dz < 16.0 {
            recenter = Some(p.pos);
            break;
        }
    }
    if recenter.is_none() {
        for e in server.level(level).entities.iter() {
            let EntData::Mob(mob) = &e.data else { continue };
            if mob.living.dead {
                continue;
            }
            let bb = store_box(e);
            if !search.intersects(&bb) {
                continue;
            }
            let victim_feet = e.feet_pos();
            let dx = victim_feet.x - feet.x;
            let dy = victim_feet.y - feet.y;
            let dz = victim_feet.z - feet.z;
            if dx * dx + dy * dy + dz * dz < 16.0 {
                recenter = Some(victim_feet);
                break;
            }
        }
    }

    // `level.levelEvent(2006, this.blockPosition(), this.isSilent() ? -1 : 1)`
    // .
    crate::entities::broadcast_level_event(
        server,
        level,
        2006,
        fire_pos,
        if silent { -1 } else { 1 },
    );

    // `cloud.setCustomParticle(PowerParticleOption.create(DRAGON_BREATH, 1.0))`,
    // `setRadius(3.0F)`, `setDuration(600)`,
    // `setRadiusPerTick((7.0F - radius) / duration)`,
    // `setPotionDurationScale(0.25F)`,
    // `addEffect(new MobEffectInstance(INSTANT_DAMAGE, 1, 1))`.
    // `custom_particle` carries `DATA_PARTICLE` (index 10) as `minecraft:dragon_breath`
    // (`Power(1.0)`) so clients render purple dragon breath instead of `entity_effect`.
    let cloud_data = dragon_breath_cloud_data(owner);
    // `cloud.setPos(...)` — the cloud's FEET at the fireball's feet (or the
    // recentered victim's); the store keeps centers.
    let cloud_feet = recenter.unwrap_or(feet);
    let cloud_center = Vec3::new(
        cloud_feet.x,
        cloud_feet.y + cloud_half.y,
        cloud_feet.z,
    );
    // `level.addFreshEntity(cloud)`.
    crate::entities::spawn_entity(
        server,
        level,
        cloud_data,
        cloud_center,
        Vec3::default(),
        0.0,
        0.0,
        owner,
    );
    // `this.discard()`.
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// Builds the `EntData::AreaCloud` payload for a dragon fireball's breath cloud.
fn dragon_breath_cloud_data(owner: Option<i32>) -> EntData {
    let effects = match mc_rules::effects::MobEffect::from_name("instant_damage") {
        Some(effect) => vec![mc_rules::effects::MobEffectInstance::with_details(
            effect, 1, 1, false, true, true,
        )],
        // The effect registry always carries `instant_damage`; a missing
        // entry means unparsed data — the cloud still spawns (a cloud without
        // effects) rather than panicking mid-tick.
        None => Vec::new(),
    };
    let radius = 3.0f32;
    let duration = 600i32;
    EntData::AreaCloud {
        effects,
        radius,
        duration,
        age: 0,
        owner,
        wait_time: mc_rules::consumables::cloud::WAIT_TIME,
        waiting: false,
        reapplication_delay: mc_rules::consumables::cloud::REAPPLICATION_DELAY,
        radius_on_use: 0.0,
        radius_per_tick: (7.0 - radius) / duration as f32,
        duration_on_use: 0,
        victims: Vec::new(),
        custom_particle: Some(Box::new(mc_protocol::metadata::ParticleOptions::named(
            "minecraft:dragon_breath",
            mc_protocol::metadata::ParticleData::Power(1.0),
        ))),
    }
}

#[cfg(test)]
mod dragon_breath_cloud_tests {
    use super::dragon_breath_cloud_data;
    use beichen_player::entity::store::EntData;
    use mc_protocol::metadata::{ParticleData, ParticleOptions};

    #[test]
    fn breath_cloud_uses_dragon_breath_custom_particle() {
        let cloud_data = dragon_breath_cloud_data(Some(42));
        let expected = ParticleOptions::named("minecraft:dragon_breath", ParticleData::Power(1.0));
        match cloud_data {
            EntData::AreaCloud {
                owner,
                custom_particle,
                radius,
                duration,
                ..
            } => {
                assert_eq!(owner, Some(42));
                assert_eq!(radius, 3.0);
                assert_eq!(duration, 600);
                assert_eq!(custom_particle.as_deref(), Some(&expected));
            }
            _ => panic!("expected EntData::AreaCloud"),
        }
    }
}
