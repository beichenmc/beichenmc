//! Iron golem — `IronGolem`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Documented omissions:
//! - `OfferFlowerGoal.stop`'s copper-golem antenna gift
//!   (`OfferFlowerGoal`) needs the copper golem's antenna slot,
//!   which the port does not model; the offer itself (the 1/8000 roll, the
//!   400-tick offer and entity events 11/34) is ported.
//! - `IronGolem.decreaseAirSupply` (`IronGolem`) — the golem
//!   never drowns; the port's air-supply tick still runs.
//! - `doPush`'s `random.nextInt(20) == 0` retarget — collision
//!   pushing between mobs is not modelled in this port.
//! - The `PLAYER_CREATED` canAttack gate is honoured through
//!   [`is_player_created`] only for the target selector the port registers;
//!   the vanilla `NearestAttackableTargetGoal<>(Player.class, …, this::isAngryAt)`
//!   arm is omitted (no universal-anger tracking without a village).

use mc_ai::goals::{
    DefendVillageTargetGoal, GolemRandomStrollInVillageGoal, HurtByTargetGoal, LookAtPlayerGoal,
    MeleeAttackGoal, MoveBackToVillageGoal, NearestAttackableTargetGoal, OfferFlowerGoal,
    RandomLookAroundGoal, TargetKind,
};
use mc_ai::EntityRef;
use mc_data::math::Vec3;
use mc_rules::damage::{self, DamageSource};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::entities::broadcast_sound;
use beichen_state::misc_state::SoundSource;

/// `IronGolem.registerGoals` (`IronGolem`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    // `new MeleeAttackGoal(this, 1.0, true)`.
    goals.add_goal(1, Box::new(MeleeAttackGoal::new(1.0, true)));
    // `new MoveTowardsTargetGoal(this, 0.9, 32.0F)` is folded into
    // the melee goal (see the module docs).
    // `new MoveBackToVillageGoal(this, 0.6, false)`.
    goals.add_goal(2, Box::new(MoveBackToVillageGoal::new(0.6)));
    // `new GolemRandomStrollInVillageGoal(this, 0.6)`.
    goals.add_goal(4, Box::new(GolemRandomStrollInVillageGoal::new(0.6)));
    // `new OfferFlowerGoal(this)`.
    goals.add_goal(5, Box::new(OfferFlowerGoal::new()));
    goals.add_goal(7, Box::new(LookAtPlayerGoal::new(6.0)));
    goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
    // `new DefendVillageTargetGoal(this)`.
    targets.add_goal(1, Box::new(DefendVillageTargetGoal::new()));
    // `NearestAttackableTargetGoal<>(this, Player.class, 10, true, false, this::isAngryAt)` (`IronGolem`).
    targets.add_goal(
        3,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, true, false)
                .with_neutral_anger(),
        ),
    );
    // `new HurtByTargetGoal(this)`.
    targets.add_goal(2, Box::new(HurtByTargetGoal::new(Vec::new())));
    // `NearestAttackableTargetGoal<>(this, Mob.class, 5, false, false,
    // (target, var1) -> target instanceof Enemy && !(target instanceof
    // Creeper))` — the shared `Enemy` classifier (`mc_data::entity::is_enemy`, the one `doPush` uses).
    targets.add_goal(
        3,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Any, 5, false, false)
                .with_selector(is_enemy_not_creeper),
        ),
    );
}

/// `target instanceof Enemy && !(target instanceof Creeper)` (`IronGolem`).
fn is_enemy_not_creeper(e: &EntityRef) -> bool {
    golem_target_name(mc_data::entity::EntityType(e.type_id).record().name)
}

/// The golem's target test by type name: the shared `Enemy` classifier ([`mc_data::entity::is_enemy`]) minus the
/// creeper. Camel husks, zombie horses, sulfur cubes and zombie nautiluses are monsters by category but not `Enemy`.
fn golem_target_name(name: &str) -> bool {
    mc_data::entity::is_enemy(name) && name != "minecraft:creeper"
}

#[cfg(test)]
mod tests {
    use super::golem_target_name;

    /// `IronGolem`: `Enemy` (Monster subclasses and the direct implementers) minus `Creeper`. `CamelHusk`
    /// extends `Camel`, `ZombieHorse` extends `AbstractHorse`, `SulfurCube` extends `AbstractCubeMob` and
    /// `ZombieNautilus` extends `AbstractNautilus`: none is an `Enemy`.
    #[test]
    fn golem_targets_enemies_but_not_creepers_or_monster_category_non_enemies() {
        for enemy in ["minecraft:zombie", "minecraft:husk", "minecraft:slime", "minecraft:ghast", "minecraft:enderman"] {
            assert!(golem_target_name(enemy), "{enemy} is an Enemy");
        }
        for other in [
            "minecraft:creeper",
            "minecraft:camel_husk",
            "minecraft:zombie_horse",
            "minecraft:sulfur_cube",
            "minecraft:zombie_nautilus",
            "minecraft:cow",
        ] {
            assert!(!golem_target_name(other), "{other} is not a golem target");
        }
    }
}

/// `IronGolem.doHurtTarget` (`IronGolem`): the rolled damage
/// `attackDamage > 0 ? attackDamage / 2 + random.nextInt((int)attackDamage) :
/// attackDamage`, the upward shove `0.4 * (1 - knockbackResistance)` on a
/// landed hit, and the attack sound.
pub fn iron_golem_attack(server: &mut beichen_state::ServerState, eid: i32, target: i32) -> bool {
    let Some((damage_attr, src_pos)) = ({
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        if mob.living.is_dead_or_dying() {
            return false;
        }
        // `DamageSources.mobAttack(this)` (`IronGolem`): the golem is the direct entity, so its feet.
        Some((mob.living.attributes.value_now("attack_damage") as f32, e.feet_pos()))
    }) else {
        return false;
    };
    let int_damage = damage_attr as i32;
    // `IronGolem.doHurtTarget` (`IronGolem`) —
    // `attackDamage / 2 + this.random.nextInt((int)attackDamage)`, the
    // golem's own `Entity.random` stream.
    let damage = if int_damage > 0 {
        let roll = server
            .entity_random(eid)
            .map(|rng| rng.next_int(int_damage))
            .unwrap_or(0);
        damage_attr / 2.0 + roll as f32
    } else {
        damage_attr
    };
    let ty = damage::damage_type("minecraft:mob_attack")
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    let source = DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: Some((src_pos.x, src_pos.y, src_pos.z)),
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: true,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    }
    ;
    let hurt = if server.players().players.contains_key(&target) {
        let before = server.players().players.get(&target).map(|p| p.health).unwrap_or(0.0);
        beichen_combat::health::hurt_player_with_attacker(server, target, source, damage, None, Some(eid));
        server.players().players.get(&target).map(|p| p.health < before).unwrap_or(false)
    } else if server.entity_of(target).is_some() {
        crate::mobs::hurt_mob(server, target, &source, damage, Some(eid))
    } else {
        false
    };
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::IronGolem { attack_animation_tick, .. } = &mut mob.variant {
                *attack_animation_tick = 10;
            }
        }
    }
    beichen_gameplay_world::entities::broadcast_entity_event(
        server,
        eid,
        mc_data::entity_event::START_ATTACKING,
    );
    if hurt {
        // `target.setDeltaMovement(target.getDeltaMovement().add(0, 0.4 * scale, 0))`
        // the knockback-resistance attribute of the victim
        // (`LivingEntity.getAttributeValue(Attributes.KNOCKBACK_RESISTANCE)`).
        let resistance = knockback_resistance(server, target);
        let scale = (1.0 - resistance).max(0.0);
        // A player's delta is on the player record, not the entity store (`Player.getDeltaMovement`); its motion
        // leaves on the tracker pass's velocity tail (`hurt_marked`).
        if let Some(p) = server.players_mut().players.get_mut(&target) {
            p.delta.y += 0.4 * scale;
            p.hurt_marked = true;
            p.velocity_sync = true;
        } else if let Some(e) = server.entity_of_mut(target) {
            e.vel.y += 0.4 * scale;
        }
    }
    broadcast_sound(server, server.entity_level(eid), "minecraft:entity.iron_golem.attack", src_pos, SoundSource::Neutral, 1.0, 1.0);
    hurt
}

/// `LivingEntity.getAttributeValue(Attributes.KNOCKBACK_RESISTANCE)` — the
/// variant armour attribute table for mobs, the player attribute otherwise.
pub fn knockback_resistance(server: &beichen_state::ServerState, eid: i32) -> f64 {
    if let Some(p) = server.players().players.get(&eid) {
        return p.attributes.value_now("knockback_resistance");
    }
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => Some(mob.living.attributes.value_now("knockback_resistance")),
            _ => None,
        })
        .unwrap_or(0.0)
}

/// `IronGolem.mobInteract`'s iron-ingot branch (`IronGolem`):
/// heal 25, consume the ingot, play the repair sound at the rolled pitch.
/// Returns true when the interaction consumed the stack.
pub fn iron_ingot_heal(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let Some((health, max_health)) = (match server.entity_of_mut(eid) {
        Some(e) => match &mut e.data {
            EntData::Mob(mob) => Some((mob.living.health, mob.living.max_health())),
            _ => None,
        },
        None => None,
    }) else {
        return false;
    };
    if health >= max_health {
        return false;
    }
    // `IronGolem.mobInteract`'s repair sound (`IronGolem`) —
    // `1.0F + (this.random.nextFloat() - this.random.nextFloat()) * 0.2F`,
    // the golem's own `Entity.random` stream.
    let pitch = server
        .entity_random(eid)
        .map(|rng| 1.0 + (rng.next_f32() - rng.next_f32()) * 0.2)
        .unwrap_or(1.0);
    crate::mobs::heal_mob(server, eid, 25.0);
    let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    broadcast_sound(server, server.entity_level(eid), "minecraft:entity.iron_golem.repair", pos, SoundSource::Neutral, 1.0, pitch);
    // `itemStack.consume(1, player)` (`IronGolem`): a creative player (`hasInfiniteMaterials`) keeps the ingot.
    crate::mobs::interact::use_player_item(server, player_id, hand);
    true
}

/// `IronGolem.aiStep`'s counter countdowns (`IronGolem`).
pub fn custom_server_ai_step(mob: &mut MobData) {
    if let MobVariant::IronGolem { attack_animation_tick, offer_flower_tick, .. } = &mut mob.variant
    {
        if *attack_animation_tick > 0 {
            *attack_animation_tick -= 1;
        }
        if *offer_flower_tick > 0 {
            *offer_flower_tick -= 1;
        }
    }
}

/// `IronGolem.isPlayerCreated` — the DATA_FLAGS_ID bit 0.
pub fn is_player_created(mob: &MobData) -> bool {
    matches!(mob.variant, MobVariant::IronGolem { player_created: true, .. })
}

/// Feet-centred summon position helper for tests (the `pos` is the physics
/// centre).
pub fn feet(pos: Vec3, mob: &MobData) -> Vec3 {
    let (_, h) = mob.dims();
    Vec3::new(pos.x, pos.y - h as f64 / 2.0, pos.z)
}
