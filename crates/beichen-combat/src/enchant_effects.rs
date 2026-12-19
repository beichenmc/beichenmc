//! `EnchantmentEntityEffect` application (`world/item/enchantment/effects/*`).
//!
//! `mc_rules::enchant` decodes the data-driven effect components and
//! evaluates their `requirements` + `LevelBasedValue`s. This module owns the
//! world side of one evaluated [`AppliedEffect`]: status effects, impulses,
//! explosions, sounds, server-sent particles, block changes and entity
//! summons.
//!
//! Application points mirror vanilla:
//! - `post_attack` — `Enchantment.doPostAttack` (`Enchantment`)
//!   applies to the resolved `affected` entity at `target.position()`.
//! - `post_piercing_attack` — `Enchantment.doPostPiercingAttack`
//!   (`Enchantment`) applies to the user.
//! - `tick` — `Enchantment.tick` (`Enchantment`), once per tick
//!   for every worn/held piece.

use beichen_world::LevelId;
use beichen_state::misc_state::SoundSource;
use beichen_world::game_event::GameEvent;
use mc_data::math::{BlockPos, Vec3};
use mc_rules::attributes::EquipmentSlot;
use mc_rules::enchant::{
    AppliedEffect, BlockPredicate, BlockStateSpec, ExplodeEffectOutcome, LocationApplied,
    LocationOutcome, LocationQuery, PositionSource, SpawnParticlesOutcome,
};
use mc_rules::effects::{MobEffect, MobEffectInstance};
use mc_protocol::Encode;
use beichen_player::conn::ConnExt;

use beichen_player::entity::store::EntData;
use beichen_state::ServerState;
use crate::host::CombatOps as _;

/// Apply one evaluated effect to `target` at `position` (the affected
/// entity's feet position, vanilla `target.position()`).
pub fn apply(
    server: &mut ServerState,
    target: i32,
    owner: Option<i32>,
    effect: &AppliedEffect,
    position: Vec3,
) {
    apply_for_slot(server, target, owner, effect, position, None);
}

/// Apply one evaluated effect to `target` at `position`, attributing item
/// durability changes to `source_slot` (the enchanted armor/offhand/mainhand
/// stack) when known.
pub fn apply_for_slot(
    server: &mut ServerState,
    target: i32,
    owner: Option<i32>,
    effect: &AppliedEffect,
    position: Vec3,
    source_slot: Option<EquipmentSlot>,
) {
    match effect {
        AppliedEffect::ApplyMobEffect { effect, duration_ticks, amplifier } => {
            let Some(def) = MobEffect::from_name(effect) else { return };
            let inst = MobEffectInstance::with_details(
                def,
                *duration_ticks,
                *amplifier,
                false,
                true,
                true,
            );
            if server.players().players.contains_key(&target) {
                crate::health::apply_effect(server, target, inst);
            } else {
                server.apply_effect_mob(target, inst);
            }
        }
        AppliedEffect::ApplyExhaustion { amount } => {
            if server.players().players.contains_key(&target) {
                crate::health::cause_exhaustion(server, target, *amount);
            }
        }
        AppliedEffect::ApplyImpulse { direction, coordinate_scale, magnitude } => {
            apply_impulse(server, target, *direction, *coordinate_scale, *magnitude);
        }
        AppliedEffect::ChangeItemDamage { amount } => {
            if *amount > 0.0 {
                let slot = source_slot.unwrap_or(EquipmentSlot::Mainhand);
                crate::health::hurt_equipment_slot(server, target, slot, *amount as i32);
            }
        }
        AppliedEffect::DamageEntity { min_damage, max_damage, damage_type } => {
            let mut rng = crate::health::McRand(server.game_rng());
            let dmg = mc_rules::enchant::damage_entity_amount(*min_damage, *max_damage, &mut rng);
            hurt_by_enchantment(server, target, owner, damage_type, dmg);
        }
        AppliedEffect::Explode(outcome) => explode(server, target, owner, outcome, position),
        AppliedEffect::Ignite { duration_seconds } => {
            let before = server.entity_of(target).and_then(|e| e.meta_value_at(0));
            server.ignite_entity_seconds(target, *duration_seconds);
            // `Entity.setRemainingFireTicks` also raises the shared on-fire
            // flag the client renders without clobbering other shared flags
            // (invisibility, glowing, fall-flying).
            if let Some(p) = server.players_mut().players.get_mut(&target) {
                if p.fire_ticks > 0 {
                    p.shared_flag_bits |= beichen_player::shared_flags::ON_FIRE;
                    p.meta_dirty = true;
                }
            } else if let Some(e) = server.entity_of_mut(target) {
                e.push_meta_if_changed(0, before);
            }
        }
        AppliedEffect::PlaySound { sound, volume, pitch } => {
            let level = target_level(server, target);
            let source = sound_source(server, target);
            server.broadcast_sound(level, sound, position, source, *volume, *pitch);
            let _ = level;
        }
        AppliedEffect::ReplaceBlock { offset, predicate, block_state, trigger_game_event } => {
            let level = target_level(server, target);
            let pos = block_pos_at(position, *offset);
            if let Some(pred) = predicate {
                if !block_predicate_matches(server, level, pos, pred) {
                    return;
                }
            }
            let Some(state) = state_from_spec(block_state) else { return };
            if server.set_block(level, pos, state, beichen_world::update::flags::UPDATE_ALL).is_some() {
                trigger_event(server, level, target, pos, trigger_game_event.as_deref());
            }
        }
        AppliedEffect::SetBlockProperties { properties, offset, trigger_game_event } => {
            let level = target_level(server, target);
            let pos = block_pos_at(position, *offset);
            let state = server.level(level).world.block_state(pos);
            let mut modified = state;
            for (name, value) in properties {
                if let Some(next) = modified.with_property(name, value) {
                    modified = next;
                }
            }
            if modified != state
                && server.set_block(level, pos, modified, beichen_world::update::flags::UPDATE_ALL).is_some()
            {
                trigger_event(server, level, target, pos, trigger_game_event.as_deref());
            }
        }
        AppliedEffect::SpawnParticles(outcome) => {
            spawn_particles(server, target, outcome, position);
        }
        AppliedEffect::SummonEntity { entity_types, join_team: _ } => {
            let Some(name) = entity_types.first() else { return };
            let level = target_level(server, target);
            let block = BlockPos::new(
                position.x.floor() as i32,
                position.y.floor() as i32,
                position.z.floor() as i32,
            );
            // `Level.isInSpawnableBounds` (`Level`).
            let spec = &server.level(level).spec;
            if block.y < spec.min_y || block.y >= spec.max_y {
                return;
            }
            if name.strip_prefix("minecraft:").unwrap_or(name) == "lightning_bolt" {
                // `SummonEntityEffect.apply`: the bolt's cause is the item
                // owner (`SummonEntityEffect`).
                server.spawn_lightning(level, position, false, owner);
                return;
            }
            let mut tag = mc_nbt::Compound::new();
            tag.put_str("id", name.as_str());
            server.spawn_mob_from_spawner(level, &tag, name, position, 0.0, true,
            );
        }
        AppliedEffect::RunFunction { function } => {
            // `RunFunction.apply`: the function runs as the enchanted entity at `position`.
            let Ok(id) = function.parse::<mc_protocol::Identifier>() else { return };
            let (y_rot, x_rot) = entity_rotation_and_movement(server, target).map_or((0.0, 0.0), |(y, x, _)| (y, x));
            let level = target_level(server, target);
            server.run_function_as_entity(&id, target, (position.x, position.y, position.z), (y_rot, x_rot), level);
        }
    }
}

fn target_level(server: &ServerState, target: i32) -> LevelId {
    if let Some(p) = server.players().players.get(&target) {
        return p.level;
    }
    server
        .entity_of(target)
        .map(|e| e.level)
        .unwrap_or(LevelId::OVERWORLD)
}

/// `Entity.getSoundSource()` — the entity's own channel (players PLAYERS,
/// `Monster` HOSTILE, everything else NEUTRAL), via the shared helper.
fn sound_source(server: &ServerState, target: i32) -> SoundSource {
    server.entity_sound_source(target)
}

/// `ApplyEntityImpulse.apply` (`ApplyEntityImpulse`):
/// `look.addLocalCoordinates(direction).multiply(coordinateScale).scale(magnitude)`
/// added to the delta movement, with a 10-tick post-impulse grace time.
fn apply_impulse(
    server: &mut ServerState,
    target: i32,
    direction: (f64, f64, f64),
    coordinate_scale: (f64, f64, f64),
    magnitude: f32,
) {
    let Some((y_rot, x_rot, _)) = entity_rotation_and_movement(server, target) else {
        return;
    };
    // `look.addLocalCoordinates(direction)` (`Vec3`) is
    // `applyLocalCoordinatesToRotation(look.rotation(), direction)`: the local
    // offset rotated into world space. It does not add the look vector.
    let local = beichen_state::entity_util::apply_local_rotation(
        x_rot,
        y_rot,
        beichen_state::entity_util::LocalCoord { left: direction.0, up: direction.1, forwards: direction.2 },
    );
    let scaled = Vec3::new(
        local.0 * coordinate_scale.0 * magnitude as f64,
        local.1 * coordinate_scale.1 * magnitude as f64,
        local.2 * coordinate_scale.2 * magnitude as f64,
    );
    add_delta(server, target, scaled);
    // `LivingEntity.applyPostImpulseGraceTime(10)` (`ApplyEntityImpulse`,
    // `LivingEntity`): the impulse's victim is exempt from the moved-wrongly
    // set-back for 10 ticks, and its launch position becomes the impulse impact
    // point (keeping a lower prior Y while airborne or under active grace,
    // matching `vitals::set_ignore_fall_damage_from_current_impulse`).
    if let Some(p) = server.players_mut().players.get_mut(&target) {
        let impact = next_impulse_impact(p.impulse_impact, p.on_ground, p.impulse_grace, p.pos);
        p.impulse_impact = Some(impact);
        p.impulse_grace = p.impulse_grace.max(10);
        p.fall_distance = 0.0;
    }
}

#[inline]
fn next_impulse_impact(prev: Option<Vec3>, on_ground: bool, impulse_grace: i32, pos: Vec3) -> Vec3 {
    match prev {
        Some(p) if p.y <= pos.y && (!on_ground || impulse_grace > 0) => p,
        _ => pos,
    }
}

fn entity_rotation_and_movement(server: &ServerState, target: i32) -> Option<(f32, f32, Vec3)> {
    if let Some(p) = server.players().players.get(&target) {
        return Some((p.y_rot, p.x_rot, p.delta));
    }
    server
        .entity_of(target)
        .map(|e| (e.y_rot, e.x_rot, e.vel))
}

/// `ApplyEntityImpulse.apply`'s delta write and motion sync (`ApplyEntityImpulse`,
/// 26.3): `addDeltaMovement`, then a ServerPlayer gets `ClientboundSetEntityMotionPacket` at once
/// on its own connection only (`syncVelocity` stays false); any other entity sets `syncVelocity`,
/// which `ServerEntity.sendChanges` flushes to the tracking players and the entity itself
/// (`ServerEntity`). Only mobs carry that flag in this port.
fn add_delta(server: &mut ServerState, target: i32, delta: Vec3) {
    if let Some(p) = server.players_mut().players.get_mut(&target) {
        p.delta.x += delta.x;
        p.delta.y += delta.y;
        p.delta.z += delta.z;
        let mut body = Vec::with_capacity(16);
        mc_protocol::packets::play_clientbound_world::SetEntityMotion { id: target, movement: p.delta }
            .encode(&mut body);
        let new_delta = p.delta;
        p.conn.send_shared(
            mc_protocol::packets::play_clientbound_world::SetEntityMotion::ID,
            bytes::Bytes::from(body),
        );
        server.ac_on_player_velocity(target, new_delta);
        return;
    }
    if let Some(e) = server.entity_of_mut(target) {
        e.vel.x += delta.x;
        e.vel.y += delta.y;
        e.vel.z += delta.z;
    }
    server.mark_mob_velocity_synced(target);
}

fn block_pos_at(position: Vec3, offset: (i32, i32, i32)) -> BlockPos {
    BlockPos::new(
        position.x.floor() as i32 + offset.0,
        position.y.floor() as i32 + offset.1,
        position.z.floor() as i32 + offset.2,
    )
}

/// The `LootContextParams.ORIGIN` view the damage-context enchant conditions
/// read (`Enchantment.damageContext`, `Enchantment`: the victim's
/// position; `blockHitContext` for a block hit): the `block` predicate's
/// block, `canSeeSky` and the two `weather_check` flags
/// (`WeatherCheck`). Attack paths attach it to their `DamageSource`
/// so weather-gated weapon effects (channeling's lightning) and
/// `entity_properties location` predicates can fire.
pub fn location_query(server: &ServerState, level: LevelId, pos: Vec3) -> LocationQuery {
    let world = &server.level(level).world;
    let at = block_pos_at(pos, (0, 0, 0));
    LocationQuery {
        // `LocationPredicate.canSeeSky` → `level.canSeeSky(pos)`
        // (`LocationPredicate`), i.e. `getBrightness(SKY, pos) >= 15`
        // (`BlockAndLightGetter`): sky light, not the MOTION_BLOCKING
        // heightmap, so a light-transparent block that blocks motion (a
        // lightning rod on top of its column) still sees the sky.
        can_see_sky: Some(beichen_state::entity_util::light_at_of(world, at, true) >= 15),
        thundering: Some(server.core().weather_thunder),
        raining: Some(server.core().weather_rain),
        block: Some(world.block_state(at).block().0),
    }
}

fn state_from_spec(spec: &BlockStateSpec) -> Option<mc_data::block::BlockState> {
    let props: Vec<(&str, &str)> = spec
        .properties
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    mc_data::block::state_from_name_and_props(&spec.name, &props)
}

/// `BlockPredicate.test` subset — matching blocks/tags/fluids, unobstructed
/// and the combinators. Predicates outside that subset fail closed.
fn block_predicate_matches(
    server: &ServerState,
    level: LevelId,
    pos: BlockPos,
    pred: &BlockPredicate,
) -> bool {
    let world = &server.level(level).world;
    match pred {
        BlockPredicate::MatchingBlocks { offset, blocks } => {
            let at = offset_pos(pos, *offset);
            let state = world.block_state(at);
            let name = state.block().name();
            blocks.iter().any(|b| strip_ns(b) == strip_ns(name))
        }
        BlockPredicate::MatchingBlockTag { offset, tag } => {
            let at = offset_pos(pos, *offset);
            let state = world.block_state(at);
            let tag = tag.strip_prefix('#').unwrap_or(tag);
            mc_data::tags::block_contains(tag, state.block().0)
        }
        BlockPredicate::MatchingFluids { offset, fluids } => {
            let at = offset_pos(pos, *offset);
            let state = world.block_state(at);
            if !state.physics().has_fluid {
                return false;
            }
            // Only water/lava carry fluids in this data set.
            let name = state.block().name();
            // `minecraft:water` / `minecraft:lava` name the still fluids (`Fluids.WATER`, `Fluids.LAVA`); the flowing
            // variants are separate registry entries, so a flowing block (`level` 1..15) never matches. Only the
            // fluid blocks themselves carry a `level`; a waterlogged block has a still-water fluid state.
            let still = !matches!(name, "minecraft:water" | "minecraft:lava") || state.property("level") == Some("0");
            still
                && fluids.iter().any(|f| {
                    let f = strip_ns(f);
                    (f == "water" && name.contains("water")) || (f == "lava" && name.contains("lava"))
                })
        }
        BlockPredicate::Unobstructed { offset } => {
            let at = offset_pos(pos, *offset);
            let box_min = Vec3::new(at.x as f64, at.y as f64, at.z as f64);
            let box_max = Vec3::new(at.x as f64 + 1.0, at.y as f64 + 1.0, at.z as f64 + 1.0);
            for eid in server.level(level).entities.eids() {
                let Some(e) = server.entity_of(eid) else { continue };
                if e.removed {
                    continue;
                }
                let (w, h) = e.kind.dims();
                let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
                if e.pos.x + hw > box_min.x
                    && e.pos.x - hw < box_max.x
                    && e.pos.y + hh > box_min.y
                    && e.pos.y - hh < box_max.y
                    && e.pos.z + hw > box_min.z
                    && e.pos.z - hw < box_max.z
                {
                    return false;
                }
            }
            // `Level.isUnobstructed` (`Level`): every entity with `blocksBuilding` counts, and players are
            // `LivingEntity`s that block building unless they spectate (`ServerPlayer.setGameMode`).
            for p in server.players().players.values() {
                if p.level != level || p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
                    continue;
                }
                let b = beichen_player::movement::player_box(p.pose, p.pos);
                if b.max_x > box_min.x
                    && b.min_x < box_max.x
                    && b.max_y > box_min.y
                    && b.min_y < box_max.y
                    && b.max_z > box_min.z
                    && b.min_z < box_max.z
                {
                    return false;
                }
            }
            true
        }
        BlockPredicate::AllOf(list) => list.iter().all(|p| block_predicate_matches(server, level, pos, p)),
        BlockPredicate::AnyOf(list) => list.iter().any(|p| block_predicate_matches(server, level, pos, p)),
        BlockPredicate::Not(inner) => !block_predicate_matches(server, level, pos, inner),
    }
}

fn offset_pos(pos: BlockPos, offset: (i32, i32, i32)) -> BlockPos {
    BlockPos::new(pos.x + offset.0, pos.y + offset.1, pos.z + offset.2)
}

fn strip_ns(s: &str) -> &str {
    s.strip_prefix("minecraft:").unwrap_or(s)
}

fn trigger_event(
    server: &mut ServerState,
    level: LevelId,
    source: i32,
    pos: BlockPos,
    event: Option<&str>,
) {
    let Some(name) = event else { return };
    let ev = match strip_ns(name) {
        "block_place" => GameEvent::BLOCK_PLACE,
        "block_change" => GameEvent::BLOCK_CHANGE,
        "block_destroy" => GameEvent::BLOCK_DESTROY,
        "block_activate" => GameEvent::BLOCK_ACTIVATE,
        "block_deactivate" => GameEvent::BLOCK_DEACTIVATE,
        _ => return,
    };
    let state = server.level(level).world.block_state(pos);
    server.emit_game_event_at(level, 
        ev,
        pos,
        beichen_world::game_event::GameEventCtx::of(Some(source), Some(state)),
    );
}

/// `ServerLevel.explode` from `ExplodeEffect` (`ExplodeEffect`).
fn explode(
    server: &mut ServerState,
    target: i32,
    owner: Option<i32>,
    outcome: &ExplodeEffectOutcome,
    position: Vec3,
) {
    let center = Vec3::new(
        position.x + outcome.offset.0,
        position.y + outcome.offset.1,
        position.z + outcome.offset.2,
    );
    let level = target_level(server, target);
    let interaction = match outcome.block_interaction {
        "none" => mc_rules::explosion::ExplosionInteraction::None,
        "block" => mc_rules::explosion::ExplosionInteraction::Block,
        "mob" => {
            let grieffing = beichen_world::gamerules::get_bool(
                &server.core().gamerules,
                beichen_world::gamerules::rules::MOB_GRIEFING,
            );
            mc_rules::explosion::ExplosionInteraction::Mob { mob_griefing: grieffing }
        }
        "tnt" => mc_rules::explosion::ExplosionInteraction::Tnt,
        _ => mc_rules::explosion::ExplosionInteraction::Trigger,
    };
    let drop_decay = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_EXPLOSION_DROP_DECAY,
    );
    let interaction = mc_rules::explosion::block_interaction(interaction, drop_decay);
    let source_entity = if outcome.attribute_to_user { Some(target) } else { None };
    server.explode_effect(
        level,
        center,
        outcome.radius,
        outcome.knockback_multiplier,
        outcome.immune_blocks.as_deref(),
        outcome.create_fire,
        interaction,
        outcome.damage_type.as_deref(),
        owner,
        source_entity,
        &outcome.small_particle,
        &outcome.large_particle,
        &outcome.sound,
    );
}

/// `SpawnParticlesEffect.apply` (`SpawnParticlesEffect`):
/// `sendParticles(particle, x, y, z, 0, dx, dy, dz, speed)`, server-sent.
fn spawn_particles(
    server: &mut ServerState,
    target: i32,
    outcome: &SpawnParticlesOutcome,
    position: Vec3,
) {
    let Some((bb_width, bb_height, movement)) = entity_box_and_movement(server, target) else {
        return;
    };
    let level = target_level(server, target);
    let mut rand = server.game_rng();
    let x = position_coordinate(outcome.horizontal_position, position.x, position.x, bb_width, &mut rand);
    let y = position_coordinate(
        outcome.vertical_position,
        position.y,
        position.y + bb_height as f64 / 2.0,
        bb_height,
        &mut rand,
    );
    let z = position_coordinate(outcome.horizontal_position, position.z, position.z, bb_width, &mut rand);
    let dx = movement.x * outcome.horizontal_velocity.movement_scale as f64
        + outcome.horizontal_velocity.base as f64;
    let dy = movement.y * outcome.vertical_velocity.movement_scale as f64
        + outcome.vertical_velocity.base as f64;
    let dz = movement.z * outcome.horizontal_velocity.movement_scale as f64
        + outcome.horizontal_velocity.base as f64;
    crate::fishing::send_particles(
        server,
        level,
        &outcome.particle,
        Vec3::new(x, y, z),
        0,
        Vec3::new(dx, dy, dz),
        outcome.speed,
    );
}

/// Entities have no `getKnownMovement` in the store; the current delta
/// movement is the closest equivalent.
fn entity_box_and_movement(server: &ServerState, target: i32) -> Option<(f32, f32, Vec3)> {
    if let Some(p) = server.players().players.get(&target) {
        return Some((0.6, 1.8, p.delta));
    }
    let e = server.entity_of(target)?;
    let (w, h) = e.kind.dims();
    Some((w, h as f32, e.vel))
}

fn position_coordinate(
    source: PositionSource,
    pos: f64,
    center: f64,
    span: f32,
    rand: &mut mc_random::GameRng,
) -> f64 {
    let span = span as f64 * source.scale as f64;
    let value = if source.in_bounding_box {
        center + (rand.next_f64() - 0.5) * span
    } else {
        pos
    };
    value + source.offset as f64
}

/// The equipped pieces that carry an `enchantments` component, as `(slot, components)`: the
/// `runIterationOnEquipment` input for a player (`EnchantmentHelper.runIterationOnEquipment`,
/// `EnchantmentHelper`), in `EquipmentSlot.VALUES`
/// order. Only enchanted stacks are cloned, so an unenchanted player costs six slot reads per call.
fn enchanted_equipment(server: &ServerState, eid: i32) -> Vec<(EquipmentSlot, mc_nbt::Compound)> {
    let Some(p) = server.players().players.get(&eid) else { return Vec::new() };
    let mainhand = 36 + p.inventory.selected.max(0) as usize;
    let slots = [
        (EquipmentSlot::Mainhand, mainhand),
        (EquipmentSlot::Offhand, 45),
        (EquipmentSlot::Feet, 8),
        (EquipmentSlot::Legs, 7),
        (EquipmentSlot::Chest, 6),
        (EquipmentSlot::Head, 5usize),
    ];
    let mut out = Vec::new();
    for (slot, idx) in slots {
        let Some(stack) = p.inventory.slots.get(idx).and_then(|s| s.0.as_ref()) else { continue };
        if stack.patch.get(mc_data::components::ENCHANTMENTS).is_some() {
            out.push((slot, crate::health::stack_components(&server.core().enchantments, stack)));
        }
    }
    out
}

/// The enchanted worn pieces of `eid` as `(slot, components)`: a player's equipment, or a mob's
/// equipment array. This is the `runIterationOnEquipment` input
/// (`EnchantmentHelper.runIterationOnEquipment`, `EnchantmentHelper`),
/// in `EquipmentSlot.VALUES` order over the slots this port models: Mainhand, Offhand, Feet, Legs, Chest,
/// Head, Body. The Saddle slot is not modelled (the rules `EquipmentSlot` has no saddle variant). It feeds
/// thorns and the `post_attack` input of a projectile hit.
pub fn equipment_components(server: &ServerState, eid: i32) -> Vec<(EquipmentSlot, mc_nbt::Compound)> {
    if server.players().players.contains_key(&eid) {
        return enchanted_equipment(server, eid);
    }
    let Some(e) = server.entity_of(eid) else { return Vec::new() };
    // `ArmorStand extends LivingEntity`: its equipment is walked like a mob's (`EnchantmentHelper.runIterationOnEquipment`
    // over `getEquipmentSlots`), so Thorns on a stand's armour runs when it is hit.
    let equipment: &[mc_protocol::item::ItemStack] = match &e.data {
        EntData::Mob(mob) => &mob.living.equipment[..],
        EntData::ArmorStand { equipment, .. } => &equipment[..],
        _ => return Vec::new(),
    };
    use beichen_player::entity::living::{SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND};
    let slots = [
        (SLOT_MAINHAND, EquipmentSlot::Mainhand),
        (SLOT_OFFHAND, EquipmentSlot::Offhand),
        (SLOT_FEET, EquipmentSlot::Feet),
        (SLOT_LEGS, EquipmentSlot::Legs),
        (SLOT_CHEST, EquipmentSlot::Chest),
        (SLOT_HEAD, EquipmentSlot::Head),
        (SLOT_BODY, EquipmentSlot::Body),
    ];
    let mut out = Vec::new();
    for (idx, slot) in slots {
        let stack = &equipment[idx];
        if !stack.is_empty() && stack.patch.get(mc_data::components::ENCHANTMENTS).is_some() {
            out.push((slot, crate::health::stack_components(&server.core().enchantments, stack)));
        }
    }
    out
}

/// `EnchantmentHelper.tickEffects` (`EnchantmentHelper`), run by
/// `LivingEntity.baseTick` for every living entity (`LivingEntity`, before
/// `super.baseTick()`): every equipped piece's `tick` effects run on its wearer, once per tick. Players and mobs share
/// `equipment_components`; a mob with no enchanted equipment returns before any allocation.
pub fn run_tick(server: &mut ServerState, eid: i32) {
    let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
    if !reg.has_tick_effects() {
        return;
    }
    let equipment = equipment_components(server, eid);
    if equipment.is_empty() {
        return;
    }
    let Some(wearer) = server.entity_query(eid) else { return };
    let pos = server
        .players().players
        .get(&eid)
        .map(|p| p.pos)
        .or_else(|| server.entity_of(eid).map(|e| e.feet_pos()))
        .unwrap_or_default();
    let mut rng = crate::health::McRand(server.game_rng());
    let mut per_slot_outcomes = Vec::new();
    for (slot, c) in &equipment {
        let outs = mc_rules::enchant::tick_effects(reg, &[(*slot, c)], wearer, &mut rng);
        for out in outs {
            per_slot_outcomes.push((*slot, out));
        }
    }
    for (slot, out) in &per_slot_outcomes {
        apply_for_slot(server, eid, Some(eid), &out.effect, pos, Some(*slot));
    }
}

/// Every equipment slot a player can wear an enchantment in, in `EquipmentSlot.VALUES` order (the
/// `runIterationOnEquipment` slots, `EnchantmentHelper`,
/// without the Body slot that only mobs have).
const EQUIPMENT_SLOTS: [EquipmentSlot; 6] = [
    EquipmentSlot::Mainhand,
    EquipmentSlot::Offhand,
    EquipmentSlot::Feet,
    EquipmentSlot::Legs,
    EquipmentSlot::Chest,
    EquipmentSlot::Head,
];

/// `LivingEntity.baseTick` (`LivingEntity`): when the block position differs
/// from the last pass (`lastPos`), `onChangedBlock` runs `EnchantmentHelper
/// .runLocationChangedEffects` over every equipped piece (`LivingEntity`).
pub fn run_location_if_moved(server: &mut ServerState, eid: i32) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let pos = p.pos;
    let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    if p.last_block_pos == Some(block) {
        return;
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.last_block_pos = Some(block);
    }
    run_location_pass(server, eid, &EQUIPMENT_SLOTS);
}

/// `LivingEntity.collectEquipmentChanges` (`LivingEntity`): a changed slot
/// stops its previous stack's location effects and runs the new stack's; untouched slots
/// are not re-run.
pub fn run_location_on_equipment(server: &mut ServerState, eid: i32, changed: &[EquipmentSlot]) {
    run_location_pass(server, eid, changed);
}

/// `EnchantmentHelper.stopLocationBasedEffects`
/// (`EnchantmentHelper`, `ServerPlayer`): entering
/// spectator deactivates every equipped piece's location effects — the
/// attribute modifiers a soul-speed pair carries leave with the mode, and a
/// `run_location_pass` over an empty scope drops them.
pub fn stop_location_based_effects(server: &mut ServerState, eid: i32) {
    run_location_pass(server, eid, &[]);
}

/// `EnchantmentHelper.runLocationChangedEffects`
/// (`EnchantmentHelper`, `ServerPlayer`): leaving
/// spectator re-evaluates every equipped piece, re-activating the location
/// effects the entry pass dropped.
pub fn run_location_changed_effects(server: &mut ServerState, eid: i32) {
    run_location_pass(server, eid, &EQUIPMENT_SLOTS);
}

/// One `runLocationChangedEffects` pass over the slots in `scope`: the enchanted pieces in
/// those slots are evaluated, and active effects in those slots whose piece is gone are
/// deactivated (`Enchantment.stopLocationBasedEffects`, `Enchantment`).
fn run_location_pass(server: &mut ServerState, eid: i32, scope: &[EquipmentSlot]) {
    let Some(pos) = server.players().players.get(&eid).map(|p| p.pos) else { return };
    let mut equipment = enchanted_equipment(server, eid);
    equipment.retain(|(slot, _)| scope.contains(slot));
    let had_active = server.players().players.get(&eid).is_some_and(|p| !p.active_location.is_empty());
    if equipment.is_empty() && !had_active {
        return;
    }
    let Some(entity) = server.entity_query(eid) else { return };
    let mut rng = crate::health::McRand(server.game_rng());
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    let mut active = std::mem::take(&mut p.active_location);
    let refs: Vec<(EquipmentSlot, &mc_nbt::Compound)> =
        equipment.iter().map(|(slot, c)| (*slot, c)).collect();
    let outcomes = mc_rules::enchant::location_changed_effects(
        &server.core().enchantments,
        &refs,
        scope,
        entity,
        &mut active,
        &mut rng,
    );
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.active_location = active;
    }
    let mut attributes_changed = false;
    for outcome in outcomes {
        match outcome {
            LocationOutcome::Changed { applied, .. } => {
                for effect in applied {
                    match effect {
                        LocationApplied::Attribute(_) => attributes_changed = true,
                        LocationApplied::ReplaceDisk(disk) => place_disk(server, eid, pos, &disk),
                    }
                }
            }
            LocationOutcome::Deactivated(key) => {
                attributes_changed |= !key.attributes.is_empty();
            }
        }
    }
    // The modifiers live in `Player::active_location`, which `reconcile_attributes`
    // folds into the live map — the refresh marks the ones that moved dirty.
    if attributes_changed {
        crate::health::refresh_attributes(server, eid);
    }
}

/// `ReplaceDisk.apply` (`ReplaceDisk`): the disk of radius `radius` around
/// `BlockPos.containing(position) + offset`, `min(height - 1, 0)` levels high. A block in the
/// disk is replaced when its center is closer than `radius` to the entity's horizontal
/// position, its predicate holds, and `setBlockAndUpdate` changes it; each change fires the
/// trigger game event at that block.
fn place_disk(
    server: &mut ServerState,
    target: i32,
    position: Vec3,
    disk: &mc_rules::enchant::ReplaceDisk,
) {
    let level = target_level(server, target);
    let cx = position.x.floor() as i32 + disk.offset.0;
    let cy = position.y.floor() as i32 + disk.offset.1;
    let cz = position.z.floor() as i32 + disk.offset.2;
    let r = disk.radius;
    let top = cy + (disk.height - 1).min(0);
    let r_sq = f64::from(r * r);
    for x in (cx - r)..=(cx + r) {
        for y in cy..=top {
            for z in (cz - r)..=(cz + r) {
                // `pos.distToCenterSqr(position.x, pos.y + 0.5, position.z) < square(dist)`.
                let dx = f64::from(x) + 0.5 - position.x;
                let dz = f64::from(z) + 0.5 - position.z;
                if dx * dx + dz * dz >= r_sq {
                    continue;
                }
                let pos = BlockPos::new(x, y, z);
                if let Some(pred) = &disk.predicate {
                    if !block_predicate_matches(server, level, pos, pred) {
                        continue;
                    }
                }
                let Some(state) = state_from_spec(&disk.block_state) else { return };
                if server.set_block(level, pos, state, beichen_world::update::flags::UPDATE_ALL).is_some() {
                    trigger_event(server, level, target, pos, disk.trigger_game_event.as_deref());
                }
            }
        }
    }
}

/// `LivingEntity.hurtServer(level, new DamageSource(damageType, owner), amount)` for a `damage_entity` effect
/// (`effects/DamageEntity`): the owner is the causing entity, the target is the entity hurt.
pub fn hurt_by_enchantment(server: &mut ServerState, target: i32, owner: Option<i32>, damage_type: &str, amount: f32) {
    let src = crate::health::mk_simple_source(damage_type);
    if server.players().players.contains_key(&target) {
        crate::health::hurt_player_full(server, target, src, amount, None, owner);
    } else if server.entity_of(target).is_some() {
        server.hurt_mob(target, &src, amount, owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_player::entity::living::MobData;
    use beichen_player::entity::store::{INITIAL_ACCELERATION_POWER, NonPlayerEntity};
    use mc_protocol::metadata::EntityDataValue;
    use uuid::Uuid;

    fn test_zombie(eid: i32, center_pos: Vec3) -> NonPlayerEntity {
        let data = EntData::Mob(Box::new(MobData::new("minecraft:zombie").expect("zombie")));
        let kind = data.kind();
        NonPlayerEntity {
            eid,
            uuid: Uuid::from_u128(eid as u128),
            kind,
            data,
            random: mc_random::GameRng::stream(0, eid as u64),
            pos: center_pos,
            vel: Vec3::default(),
            level: LevelId(0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: true,
            owner: None,
            owner_uuid: None,
            left_owner: false,
            last_deflected_by: None,
            acceleration_power: INITIAL_ACCELERATION_POWER,
            passengers: Vec::new(),
            passenger_save_order: Vec::new(),
            vehicle: None,
            meta_dirty: Vec::new(),
            meta_rev: 0,
            removed: false,
            spawn_data: 0,
            tick_count: 0,
            remaining_fire_ticks: 0,
            fire_bit_sent: false,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: Vec3::default(),
            first_tick: true,
            item_last_move: None,
            last_known_speed: Vec3::ZERO,
            last_known_position: None,
            recent_kinetic_enemies: Default::default(),
            fall_distance: 0.0,
            step: beichen_world::game_event::StepTracker::default(),
            experience_consumed: false,
            custom_name: None,
            custom_name_visible: false,
            silent: false,
            no_gravity: false,
            glowing: false,
            collidable: true,
            permanently_invulnerable: false,
            invulnerable_time: 0,
            portal_cooldown: 0,
            portal_process: None,
            tags: Vec::new(),
            check_interval: 0,
        }
    }

    /// Igniting a mob that is already invisible and glowing must preserve both
    /// shared-flag bits when queueing metadata index 0 (not clobber with `1`).
    #[test]
    fn ignite_meta_preserves_invisibility_and_glowing_flags() {
        let mut z = test_zombie(1, Vec3::new(0.0, 65.0, 0.0));
        z.glowing = true;
        if let EntData::Mob(m) = &mut z.data {
            let invis = MobEffect::from_name("minecraft:invisibility").expect("invisibility");
            m.living.effects.insert(invis.id, MobEffectInstance::new(invis, 200));
        }

        let before = z.meta_value_at(0);
        z.remaining_fire_ticks = 80;
        z.push_meta_if_changed(0, before);

        assert_eq!(z.meta_dirty.len(), 1);
        assert_eq!(z.meta_dirty[0].index, 0);
        let EntityDataValue::Byte(flags) = z.meta_dirty[0].value else {
            panic!("expected Byte at meta index 0");
        };
        let bits = flags as u8;
        assert_ne!(bits & beichen_player::shared_flags::ON_FIRE, 0);
        assert_ne!(bits & beichen_player::shared_flags::INVISIBLE, 0);
        assert_ne!(bits & beichen_player::shared_flags::GLOWING, 0);
    }

    /// Non-player entities store physics center in `pos`; `feet_pos()` subtracts
    /// half the live hitbox height so enchantment effects target feet, not chest.
    #[test]
    fn mob_feet_pos_is_below_physics_center() {
        let z = test_zombie(2, Vec3::new(10.0, 65.0, -4.0));
        let feet = z.feet_pos();
        assert_eq!(feet.x, 10.0);
        assert_eq!(feet.z, -4.0);
        assert!(feet.y < z.pos.y - 0.9, "zombie feet {} should be ~0.975 below center {}", feet.y, z.pos.y);
    }

    #[test]
    fn next_impulse_impact_keeps_lower_y_while_airborne_or_graced() {
        let low = Vec3::new(0.0, 64.0, 0.0);
        let high = Vec3::new(0.0, 72.0, 0.0);
        let lower = Vec3::new(0.0, 60.0, 0.0);

        assert_eq!(next_impulse_impact(None, true, 0, high), high);
        assert_eq!(next_impulse_impact(Some(low), false, 0, high), low);
        assert_eq!(next_impulse_impact(Some(low), true, 10, high), low);
        assert_eq!(next_impulse_impact(Some(low), true, 0, high), high);
        assert_eq!(next_impulse_impact(Some(low), false, 10, lower), lower);
    }
}
