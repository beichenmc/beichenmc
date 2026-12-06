//! Non-player half of `ServerExplosion.hurtEntities`
//! (`ServerExplosion`). Player knockback/damage stays in
//! `entities::explode_at_owned`; this pass runs against the entity store.

use beichen_player::entity::living::MobVariant;
use mc_data::math::{Aabb, Vec3};
use mc_rules::damage::{self, DamageSource};
use mc_rules::explosion::{self, BlockInteraction};

use beichen_player::entity::store::{EntData, EntityKind, NonPlayerEntity};
use beichen_state::ServerState;
use crate::host::CombatOps as _;

/// Paper `ServerExplosion.getBlockDensity` (`ServerExplosion` #8,
/// `environment.optimize-explosions`): memoize `getSeenPercent` per
/// (explosion centre, entity AABB).
///
/// Paper keeps `CacheKey` (world + centre + AABB) in a per-`ServerLevel`
/// `explosionDensityCache` cleared when the next explosion starts; ours is
/// scoped to one `explode_at_owned` call — same key set (one level, one
/// centre, one tick), so the values are identical while the cache lives
/// exactly as long as they are valid. Cached values are the exact
/// [`explosion::get_seen_percent`] result: the cache only skips recomputation,
/// it never rounds or approximates.
#[derive(Default)]
pub struct DensityCache {
    entries: rustc_hash::FxHashMap<DensityKey, f32>,
}

/// `ServerExplosion.CacheKey` (`ServerExplosion` #8): centre +
/// entity AABB, compared bitwise (`Double.compare`/`doubleToLongBits` in
/// Paper). The world is implicit — one cache per explosion call.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DensityKey {
    center: (u64, u64, u64),
    bb: (u64, u64, u64, u64, u64, u64),
}

impl DensityKey {
    fn new(center: Vec3, bb: &Aabb) -> Self {
        DensityKey {
            center: (center.x.to_bits(), center.y.to_bits(), center.z.to_bits()),
            bb: (
                bb.min_x.to_bits(),
                bb.min_y.to_bits(),
                bb.min_z.to_bits(),
                bb.max_x.to_bits(),
                bb.max_y.to_bits(),
                bb.max_z.to_bits(),
            ),
        }
    }
}

impl DensityCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// `getBlockDensity(vec, entity)` — the cached `getSeenPercent`.
    pub fn get_seen_percent<Clip>(&mut self, center: Vec3, bb: &Aabb, clip: Clip) -> f32
    where
        Clip: FnMut(Vec3, Vec3) -> bool,
    {
        let key = DensityKey::new(center, bb);
        if let Some(&cached) = self.entries.get(&key) {
            return cached;
        }
        let value = explosion::get_seen_percent(center, bb, clip);
        self.entries.insert(key, value);
        value
    }
}

/// `ServerExplosion.hurtEntities` for items / orbs / arrows / TNT minecarts.
/// Vanilla iterates every entity in the blast AABB that does not
/// `ignoreExplosion`; we only have those four non-player kinds that can
/// take this damage today.
///
/// Items ignore KEEP explosions (`ItemEntity`); orbs never
/// ignore; arrows use `Projectile.hurtServer` (mark-hurt, no discard);
/// minecarts ignite on fire/explosion (`MinecartTNT`).
///
/// `density` is the per-explosion memo table shared with the player pass
/// (`ServerExplosion` #8) — consulted only when
/// `environment.optimize-explosions` is on for a Paper-based knob set.
#[allow(clippy::too_many_arguments)]
pub fn hurt_nonplayers(
    server: &mut ServerState,
    level: beichen_state::level::LevelId,
    center: Vec3,
    radius: f32,
    calc: explosion::ExplosionDamageCalculator,
    damage_type_name: &str,
    interaction: BlockInteraction,
    source: Option<i32>,
    owner: Option<i32>,
    density: &mut DensityCache,
    snapshot: Vec<i32>,
) {
    if radius < explosion::MIN_RADIUS {
        return;
    }
    // Paper's blast query also drops dead mobs (`paper_filters` below). The
    // source exclusion is vanilla and unconditional (`ServerExplosion`).
    let lk = server.level_knobs(level);
    let paper_filters = lk.base != beichen_paper::KnobBase::Vanilla;
    // Paper `ServerExplosion` #8 (`environment.optimize-explosions`).
    let optimize = paper_filters && lk.paper_world.optimize_explosions;
    let ty = damage::damage_type(damage_type_name)
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    let src = DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: source
            .and_then(|s| server.entity_of(s).map(|e| e.feet_pos()))
            .or(Some(center))
            .map(|p| (p.x, p.y, p.z)),
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: owner.and_then(|o| server.players().players.get(&o)).is_some(),
        direct_eid: None,
        // `DamageSource.getDirectEntity()` of a blast is the exploding entity
        // (`ServerExplosion.source`), which `EntityDamageEvent` reports as the
        // damager.
        direct_type_name: source.and_then(|s| {
            if server.players().players.contains_key(&s) {
                return Some("minecraft:player");
            }
            server.entity_of(s).map(|e| e.kind.type_name())
        }),
        location: None,
    }
    ;
    let affect_blocklike = interaction.should_affect_blocklike_entities();
    // `ServerExplosion.hurtEntities` (`ServerExplosion`): the store entities of the blast box, in store order.
    // The box is a superset of the reach test below (`dist <= 1` puts the feet inside it), and the store returns the
    // candidates in the order a whole-store walk visits them.
    // `snapshot` is that list, taken by the caller before the player pass: entities spawned by the blast's own damage (a
    // killed player's death drops and XP orbs) are not in it.
    for eid in snapshot {
        // `getEntities(this.source, …)` (`ServerExplosion`): the source
        // entity is never in the blast query, whatever the server flavour.
        if source == Some(eid) {
            continue;
        }
        let Some(e) = server.entity_of(eid) else { continue };
        if e.removed {
            continue;
        }
        // `isAlive()` — `Entity.isAlive` = `!isRemoved()`; a `LivingEntity`
        // additionally needs `getHealth() > 0` (`LivingEntity`).
        if paper_filters {
            if let beichen_player::entity::store::EntData::Mob(mob) = &e.data
                && mob.living.is_dead_or_dying()
            {
                continue;
            }
        }
        let kind = e.kind;
        // `ItemEntity.ignoreExplosion` (`ItemEntity`): an
        // interaction that does not `shouldAffectBlocklikeEntities` ignores items.
        if matches!(kind, EntityKind::Item) && !affect_blocklike {
            continue;
        }
        // `BlockAttachedEntity.ignoreExplosion` (`BlockAttachedEntity`):
        // a direct source in water ignores hangings; otherwise they follow
        // `shouldAffectBlocklikeEntities`.
        if matches!(kind, EntityKind::ItemFrame | EntityKind::GlowItemFrame | EntityKind::Painting | EntityKind::Cushion)
            && (!affect_blocklike || direct_source_in_water(server, source))
        {
            continue;
        }
        // `ArmorStand.ignoreExplosion` (`ArmorStand`): `shouldAffectBlocklikeEntities
        // ? isInvisible() : true`.
        if matches!(kind, EntityKind::ArmorStand)
            && (!affect_blocklike || matches!(e.data, EntData::ArmorStand { invisible: true, .. }))
        {
            continue;
        }
        // `VehicleEntity.ignoreExplosion` (`VehicleEntity`): a mob
        // source with `mobGriefing` off leaves boats and minecarts alone.
        if matches!(kind, EntityKind::Boat(_) | EntityKind::Minecart(_))
            && server.mob_griefing_denies(owner)
        {
            continue;
        }
        if !matches!(
            kind,
            EntityKind::Item
                | EntityKind::ExperienceOrb
                | EntityKind::Arrow
                | EntityKind::SpectralArrow
                | EntityKind::TntMinecart
                | EntityKind::ItemFrame
                | EntityKind::GlowItemFrame
                | EntityKind::Painting
                // `ArmorStand.hurtServer` takes the blast (`ArmorStand`).
                | EntityKind::ArmorStand
                | EntityKind::Cushion
                // Push-only kinds (`Entity.push`, no explosion hurt yet):
                // primed TNT, falling blocks, boats and minecarts.
                | EntityKind::Tnt
                | EntityKind::FallingBlock
                | EntityKind::Boat(_)
                | EntityKind::Minecart(_)
                // Redirectable projectiles (`#redirectable_projectile`): `Projectile.hurtServer`
                // marks them hurt; `setOwner` follows the push (`ServerExplosion`).
                | EntityKind::LargeFireball
                | EntityKind::WindCharge
                | EntityKind::BreezeWindCharge
                // Living mobs take `ServerExplosion.hurtEntities` damage
                // through the living damage pipeline.
                | EntityKind::Mob(_)
                // `EndCrystal` takes the blast (`EndCrystal.hurtServer`, `EndCrystal`); an explosion
                // removes it without a second blast (`is_explosion`).
                | EntityKind::EndCrystal
        ) {
            continue;
        }
        // `ServerExplosion.hurtEntities` measures the distance from the feet
        // (`distanceToSqr`, `ServerExplosion`) and takes the knockback
        // origin from the eye (`getEyePosition()`), or from the feet
        // for primed TNT (`position()`).
        let feet = e.feet_pos();
        let dx = feet.x - center.x;
        let dy = feet.y - center.y;
        let dz = feet.z - center.z;
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        // `if (!(dist > 1.0))` (`ServerExplosion`): an entity out of reach is never asked for its
        // exposure, so the level is not raycast for it.
        if explosion::blast_dist(distance, radius) > 1.0 {
            continue;
        }
        let pos = e.pos;
        // `Entity.getBoundingBox()`: a hanging's box is its wall box
        // (`HangingEntity`), not the kind's default size.
        let aabb = match kind {
            EntityKind::ItemFrame | EntityKind::GlowItemFrame | EntityKind::Painting => {
                beichen_player::entity::hanging::box_of(&e.data)
            }
            _ => kind_aabb(kind, pos),
        };
        let eye = Vec3::new(feet.x, feet.y + eye_height(e, kind), feet.z);
        let world = &server.level(level).world;
        let mut clip = |from: Vec3, to: Vec3| {
            mc_physics::clip_blocks(
                from,
                to,
                &beichen_player::entity::store::PhysicsWorld { world },
                mc_physics::clip::ShapeMode::Collider,
                mc_physics::clip::FluidMode::None,
            )
            .is_none()
        };
        let exposure = if optimize {
            density.get_seen_percent(center, &aabb, &mut clip)
        } else {
            explosion::get_seen_percent(center, &aabb, &mut clip)
        };
        // `getAttributeValue(EXPLOSION_KNOCKBACK_RESISTANCE)` (`ServerExplosion`):
        // a `LivingEntity` target's blast-protection resistance (non-mobs: 0.0).
        let kb_resist = match &e.data {
            EntData::Mob(m) => m.living.attributes.value_now("explosion_knockback_resistance"),
            _ => 0.0,
        };
        let Some(hit) = explosion::hurt_entity(
            center,
            radius,
            &calc,
            distance,
            feet,
            eye,
            kind == EntityKind::Tnt,
            false,
            matches!(kind, EntityKind::Mob(_)),
            kb_resist,
            exposure,
            true,
        ) else {
            continue;
        };
        // `ServerExplosion.hurtEntities`: `entity.hurtServer`
        // first, then `pushFromExplosion`. The push also runs when
        // the hit killed the entity; `push_from_explosion` skips removed ones.
        // `if (shouldDamageEntity && (this.source == null || this.source.doTeamsAllowDamage(entity)))`
        // (`ServerExplosion`): a team-mate of the blast's source is knocked back but not hurt.
        let team_ok = source.is_none_or(|s| server.do_teams_allow_damage(s, eid));
        if let Some(amount) = hit.damage.filter(|_| team_ok) {
            match kind {
                EntityKind::Item => {
                    let _ = server.hurt_item_entity(eid, &src, source, amount);
                }
                EntityKind::ExperienceOrb => {
                    let _ = server.hurt_orb_entity(eid, &src, amount);
                }
                EntityKind::Arrow
                | EntityKind::SpectralArrow
                | EntityKind::LargeFireball
                | EntityKind::WindCharge
                | EntityKind::BreezeWindCharge => {
                    // `Projectile.hurtServer` (`Projectile`): mark
                    // hurt, do not discard. Redirectable projectiles share it.
                }
                EntityKind::TntMinecart => {
                    server.hurt_minecart_tnt(eid, &src, None, None);
                }
                // `BlockAttachedEntity.hurtServer` / `ItemFrame.hurtServer`:
                // an explosion breaks the frame and drops its contents.
                EntityKind::ItemFrame | EntityKind::GlowItemFrame => {
                    let _ = server.frame_hurt(level, eid, owner, true);
                }
                // `BlockAttachedEntity.hurtServer` for a painting
                // (`BlockAttachedEntity`): the blast breaks it.
                EntityKind::Painting => {
                    server.painting_hurt(level, eid, owner);
                }
                // `ArmorStand.hurtServer` (`ArmorStand`): an unignored blast
                // breaks the stand (`IS_EXPLOSION`) and drops no stand item.
                EntityKind::ArmorStand => {
                    server.hurt_armor_stand(eid, &src, owner);
                }
                // `BlockAttachedEntity.hurtServer` for a cushion (`BlockAttachedEntity`,
                // `Cushion.hurtServer` `Cushion`): the blast breaks it.
                EntityKind::Cushion => {
                    // `explosion` is not in `#minecraft:bypasses_invulnerability` (out_of_world, generic_kill).
                    server.cushion_hurt(eid, owner, false);
                }
                // `VehicleEntity.hurtServer` (`VehicleEntity`): a
                // creative owner discards the vehicle; otherwise it breaks
                // past 40 damage.
                EntityKind::Boat(_) => {
                    server.hurt_boat(
                        eid,
                        amount,
                        server.creative_player(owner),
                    );
                }
                EntityKind::Minecart(_) => {
                    server.hurt_minecart(
                        eid,
                        amount,
                        server.creative_player(owner),
                        owner,
                    );
                }
                // `LivingEntity.hurtServer` — the explosion source's
                // `getSourcePosition` drives the knockback direction.
                EntityKind::Mob(_) => {
                    server.hurt_mob(eid, &src, amount, owner);
                }
                // `EnderDragon.hurt` (explosions are in
                // `ALWAYS_HURTS_ENDER_DRAGONS`) and `EndCrystal.hurtServer`
                // (an explosion source skips the crystal's own blast).
                EntityKind::EnderDragon => {
                    server.hurt_dragon(eid, None, &src, amount, owner);
                }
                EntityKind::EndCrystal => {
                    server.hurt_crystal(eid, &src, amount, owner);
                }
                _ => {}
            }
        }
        push_from_explosion(server, level, eid, kind, hit.knockback);
        // `if (entity.is(REDIRECTABLE_PROJECTILE) && entity instanceof Projectile)
        // projectile.setOwner(damageSource.getEntity())` (`ServerExplosion`).
        if matches!(
            kind,
            EntityKind::LargeFireball | EntityKind::WindCharge | EntityKind::BreezeWindCharge
        ) {
            server.set_projectile_owner(eid, owner);
        }
    }
}

/// `ServerExplosion.hurtEntities`' query box (`ServerExplosion`): `center ± (2r + 1)` per axis, each bound
/// floored (`Mth.floor`). Every entity that passes the reach test (`dist <= 1`, its feet within `2r` of the centre)
/// lies inside it.
pub fn blast_query_area(center: Vec3, radius: f32) -> Aabb {
    let double_radius = f64::from(radius * 2.0);
    Aabb::new(
        (center.x - double_radius - 1.0).floor(),
        (center.y - double_radius - 1.0).floor(),
        (center.z - double_radius - 1.0).floor(),
        (center.x + double_radius + 1.0).floor(),
        (center.y + double_radius + 1.0).floor(),
        (center.z + double_radius + 1.0).floor(),
    )
}

fn kind_aabb(kind: EntityKind, pos: Vec3) -> Aabb {
    let (w, h) = kind.dims();
    Aabb::new(
        pos.x - w as f64 / 2.0,
        pos.y - h as f64 / 2.0,
        pos.z - w as f64 / 2.0,
        pos.x + w as f64 / 2.0,
        pos.y + h as f64 / 2.0,
        pos.z + w as f64 / 2.0,
    )
}

/// `explosion.getDirectSourceEntity().isInWater()` (`BlockAttachedEntity`):
/// a direct source in water ignores hangings. A player uses its swim state,
/// any other entity the fluid test on its box.
fn direct_source_in_water(server: &ServerState, source: Option<i32>) -> bool {
    let Some(id) = source else { return false };
    if server.players().players.contains_key(&id) {
        return server.player_is_in_water(id);
    }
    server.entity_is_in_water_nonplayer(id)
}

/// `Entity.getEyeHeight` for `getEyePosition()` (`ServerExplosion`): a mob's own eye height, else the type's
/// `EntityType.eyeHeight` from the release table, which is not always `0.85 * height`. `EntityDimensions.defaultEyeHeight`
/// (`EntityDimensions`) applies only to a kind without a table row.
pub fn eye_height(e: &NonPlayerEntity, kind: EntityKind) -> f64 {
    match &e.data {
        EntData::Mob(mob) => f64::from(mob.eye_height()),
        _ => mc_data::entity::EntityType::from_name(kind.type_name())
            .map_or(f64::from(kind.dims().1) * 0.85, |ty| f64::from(ty.record().eye_height)),
    }
}

/// `pushFromExplosion` (`ServerExplosion`) → `Entity.push(Vec3)`
/// (`Entity`), honouring the per-type `push(x, y, z)`
/// overrides that refuse the impulse: an `AbstractArrow` once it is in the
/// ground (`AbstractArrow`) and a `Creaking` that cannot move
/// (`Creaking`). Item frames and paintings take `BlockAttachedEntity.push`.
fn push_from_explosion(
    server: &mut ServerState,
    level: beichen_state::level::LevelId,
    eid: i32,
    kind: EntityKind,
    impulse: Vec3,
) {
    if !(impulse.x.is_finite() && impulse.y.is_finite() && impulse.z.is_finite()) {
        return;
    }
    let Some(e) = server.entity_of(eid) else { return };
    if e.removed {
        return;
    }
    let accepted = match &e.data {
        EntData::Arrow { in_ground, .. } => !*in_ground,
        EntData::Mob(mob) => match &mob.variant {
            MobVariant::Creaking { can_move, .. } => *can_move,
            _ => true,
        },
        _ => true,
    };
    if !accepted {
        return;
    }
    if matches!(kind, EntityKind::ItemFrame | EntityKind::GlowItemFrame) {
        server.push_frame(level, eid, impulse);
        return;
    }
    // `BlockAttachedEntity.push` (`BlockAttachedEntity`): a painting
    // breaks on any non-zero impulse, with no cause.
    if kind == EntityKind::Painting {
        server.push_painting(level, eid, impulse);
        return;
    }
    // `BlockAttachedEntity.push` (`BlockAttachedEntity`): a cushion
    // breaks on any non-zero impulse, with no cause.
    if kind == EntityKind::Cushion {
        server.cushion_push(eid, impulse);
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel.x += impulse.x;
        e.vel.y += impulse.y;
        e.vel.z += impulse.z;
    }
    server.players_mut().tracker.mark_dirty(eid);
}
