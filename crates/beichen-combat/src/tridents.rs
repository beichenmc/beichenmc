//! `ThrownTrident` (`ThrownTrident`) on the server: the entity hit
//! (`onHitEntity`), the loyalty return (the top half of `tick`) and the pickup of the
//! thrown stack. The flight, stuck and despawn ticks of `AbstractArrow` stay in
//! `entities.rs`; this module owns what is trident-specific.

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_rules::damage::{self, DamageSource};
use mc_rules::enchant::{self, EntityQuery};

use super::combat::{apply_post_attack, weapon_components};
use super::health;
use beichen_player::entity::store::EntData;
use beichen_state::ServerState;
use crate::host::CombatOps as _;
use beichen_state::misc_state::SoundSource;

/// The thrown stack of trident `eid` (`getPickupItemStackOrigin`, `ThrownTrident`).
pub fn trident_stack(server: &ServerState, eid: i32) -> Option<ItemStack> {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Trident { stack, .. }) => Some(stack.clone()),
        _ => None,
    }
}

/// `ThrownTrident.isAcceptibleReturnOwner` (`ThrownTrident`): the owner
/// exists, is alive, and a server player is not a spectator. The same-level gate is
/// this port's cross-dimension guard: an entity in another level cannot be reached
/// by the trident, whose ALLOWED pickup then drops in its own level (`tick`).
fn acceptable_return_owner(
    server: &ServerState,
    owner: i32,
    level: beichen_world::LevelId,
) -> bool {
    if let Some(p) = server.players().players.get(&owner) {
        return p.level == level
            && !p.dead
            && p.health > 0.0
            && p.gamemode != beichen_player::GAMEMODE_SPECTATOR;
    }
    server
        .entity_of(owner)
        .is_some_and(|e| e.level == level && matches!(&e.data, EntData::Mob(m) if !m.living.dead && !m.living.is_dead_or_dying()))
}

/// The owner's eye position and horizontal width (`Entity.getEyePosition`, `getBbWidth`),
/// only while the owner is in the trident's `level`.
fn owner_eye(
    server: &ServerState,
    owner: i32,
    level: beichen_world::LevelId,
) -> Option<(Vec3, f64)> {
    if let Some(p) = server.players().players.get(&owner) {
        if p.level != level {
            return None;
        }
        return Some((p.eye_pos(), 0.6));
    }
    let e = server.entity_of(owner)?;
    if e.level != level {
        return None;
    }
    let EntData::Mob(mob) = &e.data else { return None };
    let (w, h) = mob.dims();
    let (w, h) = (w as f64, h as f64);
    // `e.pos` is the box centre; the eye sits at 85% of the height from the feet.
    Some((Vec3::new(e.pos.x, e.pos.y - h / 2.0 + h * 0.85, e.pos.z), w))
}

/// `Vec3.normalize` (`Vec3`): the zero vector below `1e-4` length.
fn normalize_or_zero(v: Vec3) -> Vec3 {
    let len = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if len < 1e-4 {
        Vec3::default()
    } else {
        Vec3::new(v.x / len, v.y / len, v.z / len)
    }
}

/// `ThrownTrident.onHitEntity` (`ThrownTrident`) for one target of the trident's
/// hit list. The thrown stack is the weapon (`getWeaponItem`): `modifyDamage` reads
/// its enchantments (impaling), the hit's post-attack effects run once the hurt lands
/// (channeling's lightning), then the trident deflects and slows.
/// Returns `true`: a trident stays in flight after a hit and falls, since `dealtDamage` keeps
/// `findHitEntity` from picking another target.
pub fn trident_hit_entity(server: &mut ServerState, eid: i32, victim: i32) -> bool {
    // `Projectile.onHit` ENTITY arm (`Projectile`).
    server.projectile_land(eid, Some(victim), None);
    let (owner, stack, base, pos, vel) = {
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Trident { owner, stack, base_damage, .. } = &e.data else { return false };
        (*owner, stack.clone(), *base_damage as f32, e.feet_pos(), e.vel)
    };
    // `dealtDamage = true` before the hurt (`ThrownTrident`).
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Trident { dealt, .. } = &mut e.data {
            *dealt = true;
        }
    }
    // `currentOwner == null ? this : currentOwner` (`ThrownTrident`).
    let causing = owner.unwrap_or(eid);
    let causing_is_player = server.players().players.contains_key(&causing);
    let components = weapon_components(&server.core().enchantments, &stack);
    let ty = damage::damage_type("minecraft:trident")
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    // `Enchantment.damageContext`'s ORIGIN (`Enchantment`) is the
    // VICTIM's position — the weather/sky the hit's post-attack effects see
    // (channeling's lightning needs a thunderstorm + the victim in the open).
    let victim_pos = server
        .players().players
        .get(&victim)
        .map(|p| (p.pos, p.level))
        .or_else(|| server.entity_of(victim).map(|e| (e.feet_pos(), e.level)));
    let location =
        victim_pos.map(|(p, level)| crate::enchant_effects::location_query(server, level, p));
    let source = DamageSource {
        ty,
        causing: server.entity_query(causing),
        direct: Some(EntityQuery { entity_type_name: Some("minecraft:trident"), ..Default::default() }),
        source_position: None,
        direct_position: Some((pos.x, pos.y, pos.z)),
        is_direct: Some(owner.is_none()),
        weapon_components: Some(&components),
        direct_has_weapon: true,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: Some((vel.x, vel.z)),
        causing_is_living_non_player: owner.is_some() && !causing_is_player,
        causing_is_player,
        direct_eid: None,
        direct_type_name: None,
        location,
    };
    let victim_is_enderman = server
        .entity_of(victim)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:enderman"));
    let victim_query = server.entity_query(victim).unwrap_or(EntityQuery {
        is_player: server.players().players.contains_key(&victim),
        ..Default::default()
    });
    // `EnchantmentHelper.modifyDamage` over the thrown stack (`ThrownTrident`).
    let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
    let dmg = enchant::modify_damage(reg, &components, victim_query, source.query(), base, &mut health::McRand(server.game_rng()));
    let hit = server.hurt_projectile_victim(victim, &source, dmg, owner);
    if hit {
        // `doPostAttackEffectsWithItemSourceOnBreak` (`ThrownTrident`): the
        // victim's worn `post_attack` effects (thorns) and the trident's own (channeling).
        let mut rng = health::McRand(server.game_rng());
        let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
        let outcomes = enchant::post_attack_effects(reg, Some(&components), victim_query, source.query(), &mut rng);
        apply_post_attack(server, causing, victim, &outcomes, source.query());
    }
    // `Enderman.projectileReceivesSideEffectsOnHit(wasHurt)` (`Enderman`) gates the bounce
    // (`ThrownTrident`): an enderman the trident did not hurt keeps its flight untouched.
    if victim_is_enderman && !hit {
        return true;
    }
    // `playSound(SoundEvents.TRIDENT_HIT, 1.0F, 1.0F)` (`ThrownTrident`) comes first.
    if let Some(level) = server.tracked_entity_level(eid) {
        server.broadcast_sound(level, "minecraft:item.trident.hit", pos, SoundSource::Neutral, 1.0, 1.0);
    }
    // `deflect(REVERSE, entity, owner, false, new Vec3(0.02, 0.2, 0.02))` (`ThrownTrident`).
    server.deflect_reverse(eid, (0.02, 0.2, 0.02));
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
        tr.needs_sync = true;
    }
    true
}

/// `ThrownTrident.hitBlockEnchantmentEffects` (`ThrownTrident`): the trident's
/// `hit_block` effects (channeling's lightning-rod strike) at the compensated hit position
/// `hitResult.getBlockPos().clampLocationWithin(hitResult.getLocation())` (`ThrownTrident`),
/// applied to the trident itself (`Enchantment.onHitBlock`, `Enchantment`).
pub fn trident_hit_block(server: &mut ServerState, eid: i32, block: BlockPos, hit: Option<Vec3>) {
    let Some(stack) = trident_stack(server, eid) else { return };
    let Some((owner, level)) = server.entity_of(eid).map(|e| (e.owner, e.level)) else { return };
    let center = Vec3::new(block.x as f64 + 0.5, block.y as f64 + 0.5, block.z as f64 + 0.5);
    let at = clamp_location_within(block, hit.unwrap_or(center));
    let location = crate::enchant_effects::location_query(server, level, at);
    let components = weapon_components(&server.core().enchantments, &stack);
    let projectile = EntityQuery { entity_type_name: Some("minecraft:trident"), ..Default::default() };
    let mut rng = health::McRand(server.game_rng());
    let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
    let effects = enchant::hit_block_effects(reg, &components, projectile, location, &mut rng);
    for effect in &effects {
        crate::enchant_effects::apply(server, eid, owner, effect, at);
    }
}

/// `BlockPos.clampLocationWithin` (`BlockPos`): each axis is clamped into the
/// block's `[1.0E-5F, 1 - 9.999999747378752E-6]` span. The low bound is `this.getX() + 1.0E-5F`,
/// a float add, so it is taken in f32 before widening.
fn clamp_location_within(block: BlockPos, loc: Vec3) -> Vec3 {
    let axis = |v: f64, base: i32| {
        let lo = (base as f32 + 1.0E-5_f32) as f64;
        let hi = base as f64 + (1.0 - 9.999999747378752E-6);
        v.clamp(lo, hi)
    };
    Vec3::new(axis(loc.x, block.x), axis(loc.y, block.y), axis(loc.z, block.z))
}

/// `ThrownTrident.getOwner()` (`ThrownTrident`/`Projectile`): the runtime
/// owner id, resolving a persisted `Owner` UUID (`Projectile`'s save key)
/// when the runtime id is absent — a trident loaded from chunk NBT or
/// `/summon`ed with an `Owner` carries `owner_uuid` but no eid
/// (`Entity.load` leaves the owner reference unresolved; `Projectile`
/// resolves it per use). A player owner resolves through the O(1)
/// `player_uuid_index`, never a player scan; a non-player owner is found
/// in the trident's own level once and cached into both owner fields, so
/// no lookup repeats per tick. A persisted owner that resolves nowhere
/// (offline or unloaded) stays `None`; the caller applies the
/// unacceptable-owner arm, as for a stale runtime id.
fn resolve_trident_owner(
    server: &mut ServerState,
    eid: i32,
    owner: Option<i32>,
    owner_uuid: Option<uuid::Uuid>,
    level: beichen_world::LevelId,
) -> Option<i32> {
    if let Some(o) = owner.filter(|o| server.players().players.contains_key(o) || server.entity_of(*o).is_some()) {
        // Backfill the persisted UUID for spawn paths that set only the
        // runtime id, so the save half (`Owner`) keeps the link.
        if owner_uuid.is_none() {
            let uuid = server
                .players()
                .players
                .get(&o)
                .map(|p| p.identity.uuid)
                .or_else(|| server.entity_of(o).map(|e| e.uuid));
            if let Some(u) = uuid {
                if let Some(e) = server.entity_of_mut(eid) {
                    e.owner_uuid = Some(Box::new(u));
                }
            }
        }
        return Some(o);
    }
    let uuid = owner_uuid?;
    let resolved = server
        .players()
        .player_uuid_index
        .get(&uuid)
        .copied()
        .or_else(|| {
            server
                .level(level)
                .entities
                .iter()
                .find(|e| !e.removed && e.uuid == uuid)
                .map(|e| e.eid)
        });
    if let Some(o) = resolved {
        if let Some(e) = server.entity_of_mut(eid) {
            e.owner = Some(o);
            if let EntData::Trident { owner, .. } = &mut e.data {
                *owner = Some(o);
            }
        }
    }
    resolved
}

/// `ThrownTrident.tick` before `super.tick` (`ThrownTrident`). A trident with
/// loyalty that has hit something (`dealtDamage`, or stuck past its fifth ground tick,
/// ) or is already returning (`noPhysics`) flies back to its owner: the owner is
/// approached at `0.05 * loyalty` per tick with the vertical pull `0.015 * loyalty`, and the
/// return sound plays once. A gone or spectating owner drops an ALLOWED trident and discards
/// it; a non-player owner the trident reaches takes it with no drop.
pub fn trident_loyalty(server: &mut ServerState, eid: i32) {
    let (loyalty, owner, owner_uuid, pickup, dealt, no_physics, return_ticks, level) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let level = e.level;
        let owner_uuid = e.owner_uuid.as_deref().copied();
        let EntData::Trident { loyalty, owner, pickup, in_ground_time, dealt, no_physics, return_ticks, .. } =
            &mut e.data
        else {
            return;
        };
        if *in_ground_time > 4 {
            *dealt = true;
        }
        (*loyalty, *owner, owner_uuid, *pickup, *dealt, *no_physics, *return_ticks, level)
    };
    if loyalty == 0 || !(dealt || no_physics) {
        return;
    }
    let Some(owner) = resolve_trident_owner(server, eid, owner, owner_uuid, level) else {
        // A persisted owner UUID that resolves nowhere is an unacceptable
        // owner (offline or unloaded): the ALLOWED trident drops where it
        // lies instead of waiting in the world forever. A trident with no
        // owner at all keeps the leave-it behaviour.
        if owner_uuid.is_some() {
            if pickup == 1 {
                drop_trident(server, eid);
            }
            remove(server, eid);
        }
        return;
    };
    if !acceptable_return_owner(server, owner, level) {
        if pickup == 1 {
            drop_trident(server, eid);
        }
        remove(server, eid);
        return;
    }
    let Some((eye, width)) = owner_eye(server, owner, level) else {
        remove(server, eid);
        return;
    };
    let Some(pos) = server.entity_of(eid).map(|e| e.pos) else { return };
    let is_player = server.players().players.contains_key(&owner);
    let dist = ((eye.x - pos.x).powi(2) + (eye.y - pos.y).powi(2) + (eye.z - pos.z).powi(2)).sqrt();
    if !is_player && dist < width + 1.0 {
        remove(server, eid);
        return;
    }
    let vec = Vec3::new(eye.x - pos.x, eye.y - pos.y, eye.z - pos.z);
    let accel = 0.05 * f64::from(loyalty);
    let step = normalize_or_zero(vec);
    if let Some(e) = server.entity_of_mut(eid) {
        // `setNoPhysics(true)`, `setPosRaw(x, y + vec.y * 0.015 * loyalty, z)`,
        // `setDeltaMovement(delta.scale(0.95).add(vec.normalize().scale(accel)))`.
        e.pos.y = pos.y + vec.y * 0.015 * f64::from(loyalty);
        e.vel = Vec3::new(
            e.vel.x * 0.95 + step.x * accel,
            e.vel.y * 0.95 + step.y * accel,
            e.vel.z * 0.95 + step.z * accel,
        );
        if let EntData::Trident { no_physics, return_ticks: rt, .. } = &mut e.data {
            *no_physics = true;
            *rt = return_ticks + 1;
        }
        e.on_ground = false;
    }
    if return_ticks == 0 {
        // `playSound(SoundEvents.TRIDENT_RETURN, 10.0F, 1.0F)`.
        if let Some(level) = server.tracked_entity_level(eid) {
            server.broadcast_sound(level, "minecraft:item.trident.return", pos, SoundSource::Neutral, 10.0, 1.0);
        }
    }
}

/// `AbstractArrow.spawnAtLocation(level, pickupItem, 0.1F)` for a trident: the thrown stack
/// drops 0.1 blocks above the trident.
fn drop_trident(server: &mut ServerState, eid: i32) {
    let Some(stack) = trident_stack(server, eid) else { return };
    // `AbstractArrow` → `spawnAtLocation(level, getPickupItem(), 0.1F)`: the feet + 0.1.
    let Some((level, feet)) = server.entity_of(eid).map(|e| (e.level, e.feet_pos())) else { return };
    server.spawn_at_location_offset(eid, level, feet, 0.1, stack);
}

fn remove(server: &mut ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}
