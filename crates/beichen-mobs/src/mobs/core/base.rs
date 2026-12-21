#[allow(unused_imports)]
use rustc_hash::FxHashMap;

#[allow(unused_imports)]
use mc_ai::brain::{MemoryModuleType, MemoryValue};
#[allow(unused_imports)]
use mc_ai::{AiAction, Difficulty as AiDifficulty, EntityRef, GoalCtx, MobWorld, PathMob, RandomSource};
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, Vec3};
#[allow(unused_imports)]
use mc_loot::{
    base_experience_reward, DamageSourceInfo, EntityEquipment, EntityFlagsState,
    EntityInfo, EquippedItem, LootContext,
};
#[allow(unused_imports)]
use mc_physics::{BlockGetter, Kinematics, StepKind};
#[allow(unused_imports)]
use mc_protocol::item::ItemStack;
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput};
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant;
#[allow(unused_imports)]
use rand::Rng;

#[allow(unused_imports)]
use beichen_combat::health::{self, McRand};
#[allow(unused_imports)]
use beichen_player::Player;
#[allow(unused_imports)]
use beichen_player::conn::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::living::{MobData, MobVariant};
#[allow(unused_imports)]
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt};
#[allow(unused_imports)]
use beichen_player::entity::store::{EntData, NonPlayerEntity, PhysicsWorld};
#[allow(unused_imports)]
use beichen_state::features::Feature;
#[allow(unused_imports)]
use beichen_state::level::{Level, LevelId};
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::LevelAccess as _;

#[allow(unused_imports)]
use crate::entities::{self, broadcast_entity_event, broadcast_sound};
#[allow(unused_imports)]
use beichen_state::ServerState;
use beichen_gameplay_world::WorldOps as _;
use crate::host::MobOps as _;
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// base tick / timers / death
// ---------------------------------------------------------------------------

/// `LivingEntity.detectEquipmentUpdates` (`LivingEntity`) →
/// `collectEquipmentChanges` for a store mob: compare the eight
/// `EquipmentSlot.VALUES` stacks (`ItemStack.matches`) against
/// `LivingState.last_equipment`, and for each changed slot remove the previous
/// stack's modifiers (`stopLocationBasedEffects`) and add the
/// current stack's `ItemAttributeModifiers` as transient modifiers
/// .
///
/// Vanilla runs this for every `LivingEntity`. The port kept the equivalent
/// only on the player path (`health::reconcile_attributes`, which returns
/// early without a `Player`), so a mob's attributes never saw its equipment: horse
/// armour (`minecraft:armor.body` +5) gave the horse nothing, and a
/// zombie/skeleton in armour took full damage in UHC.
///
/// Cost per mob per tick: eight stack compares (the shape vanilla's own loop
/// has) and no allocation on the unchanged path; on a change, one
/// `stack_attribute_modifiers` per changed slot plus the modifier writes.
pub fn mob_equipment_attributes(server: &mut beichen_state::ServerState, eid: i32) {
    use beichen_player::entity::living::{
        SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE,
    };
    // `EquipmentSlot.VALUES` ({MAINHAND, OFFHAND, FEET, LEGS, CHEST, HEAD,
    // BODY, SADDLE}, `EquipmentSlot`) with each slot's
    // living-equipment index.
    const SLOTS: [(usize, mc_rules::attributes::EquipmentSlot); 8] = [
        (SLOT_MAINHAND, mc_rules::attributes::EquipmentSlot::Mainhand),
        (SLOT_OFFHAND, mc_rules::attributes::EquipmentSlot::Offhand),
        (SLOT_FEET, mc_rules::attributes::EquipmentSlot::Feet),
        (SLOT_LEGS, mc_rules::attributes::EquipmentSlot::Legs),
        (SLOT_CHEST, mc_rules::attributes::EquipmentSlot::Chest),
        (SLOT_HEAD, mc_rules::attributes::EquipmentSlot::Head),
        (SLOT_BODY, mc_rules::attributes::EquipmentSlot::Body),
        // The saddle slot: only `any`/`saddle` modifier groups apply to it.
        (SLOT_SADDLE, mc_rules::attributes::EquipmentSlot::Saddle),
    ];
    let changed = {
        let srv = &*server;
        let Some(e) = srv.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        // O(1) skip when equipment hasn't changed since last tick (common case;
        // zero memory traffic when both LazyEquipment slots are unallocated).
        if mob.living.equipment.eq_pair(&mob.living.last_equipment) {
            return;
        }
        (0..SLOTS.len())
            .filter(|&i| mob.living.equipment[SLOTS[i].0] != mob.living.last_equipment[i])
            .map(|i| {
                let slot = SLOTS[i].1;
                let prev = health::stack_enchant_attribute_modifiers(srv, &mob.living.last_equipment[i], slot);
                let cur = health::stack_enchant_attribute_modifiers(srv, &mob.living.equipment[SLOTS[i].0], slot);
                (i, prev, cur)
            })
            .collect::<Vec<_>>()
    };
    if changed.is_empty() {
        return;
    }
    let mut touched = false;
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        for (i, prev_enchant, cur_enchant) in changed {
            let slot = SLOTS[i].1;
            // `stopLocationBasedEffects(previous, slot, attributes)`: the
            // previous stack's modifiers for this slot go away first.
            let previous = mob.living.last_equipment[i].clone();
            if !previous.is_empty() {
                for m in health::stack_attribute_modifiers(&previous) {
                    if let Some(def) = mc_rules::attributes::by_name(&m.attribute) {
                        mob.living.attributes.ensure(def).remove_modifier(&m.modifier_id);
                    }
                }
            }
            // `stopLocationBasedEffects` also drops the previous stack's enchantment
            // `minecraft:attributes` entries (same ids `reconcile_attributes` collects).
            for m in &prev_enchant {
                let Some(def) = mc_rules::attributes::by_name(&m.attribute) else { continue };
                mob.living.attributes.ensure(def).remove_modifier(&m.id);
                touched = true;
            }
            // The current stack's modifiers, `forEachModifier(slot, …)`.
            let stack = mob.living.equipment[SLOTS[i].0].clone();
            if !stack.is_empty() {
                let mods = health::stack_attribute_modifiers(&stack);
                let n = mc_rules::attributes::apply_item_modifiers(
                    &mut mob.living.attributes,
                    &mods,
                    slot,
                );
                touched |= n > 0;
            }
            // The current stack's enchantment `minecraft:attributes` entries.
            for m in &cur_enchant {
                let Some(def) = mc_rules::attributes::by_name(&m.attribute) else { continue };
                mob.living.attributes.ensure(def).add_or_update_transient_modifier(
                    mc_rules::attributes::AttributeModifier {
                        id: m.id.clone(),
                        amount: m.amount,
                        operation: m.operation,
                    },
                );
                touched = true;
            }
            mob.living.last_equipment.set_slot(i, stack);
        }
        if touched {
            // The AI body reads movement/step through the cached indices.
            let idx = beichen_player::entity::living::AttrIdx::from_map(&mob.living.attributes);
            mob.attr_idx = idx;
        }
    }
    if touched {
        health::sync_mob_attributes(server, eid);
    }
}

pub(crate) fn living_base_tick(server: &mut beichen_state::ServerState, eid: i32) {
    // `LivingEntity.baseTick` runs `EnchantmentHelper.tickEffects` before `super.baseTick()` (`LivingEntity`),
    // for mobs as for players; the enchanted pieces of the mob's equipment tick on it.
    beichen_combat::enchant_effects::run_tick(server, eid);
    // `Entity.baseTick` → `updateFluidInteraction` (`Entity`).
    beichen_gameplay_world::fluid_push::apply_mob(server, eid);
    // `Entity.baseTick` opens with `computeSpeed()` (`Entity`):
    // the per-tick position delta into `lastKnownSpeed`, anchored on
    // `lastKnownPosition` (`Entity`). The spear charge reads it
    // through `KineticWeapon.getMotion` (`KineticWeapon`).
    if let Some(e) = server.entity_of_mut(eid) {
        let prev = e.last_known_position.unwrap_or(e.pos);
        e.last_known_speed = Vec3::new(e.pos.x - prev.x, e.pos.y - prev.y, e.pos.z - prev.z);
        e.last_known_position = Some(e.pos);
    }

    // `LivingEntity.tick`'s stuck-arrow and stinger countdowns (`LivingEntity`), in its server block
    // ahead of `detectEquipmentUpdates`.
    crate::entities::tick_stuck_counts(server, eid);

    // `LivingEntity.detectEquipmentUpdates` (`LivingEntity`) —
    // the equipment→attribute diff, run for every living entity (not just
    // players). Sits here because vanilla calls it from `LivingEntity.tick`'s
    // server block, ahead of `aiStep`.
    mob_equipment_attributes(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // `Mob.baseTick` (`Mob`): the ambient-sound roll — one
    // counter read and one `nextInt(1000)` per mob per tick.
    ambient::tick_ambient(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // `Entity.baseTick`/`applyEffectsFromBlocks` — the shared fire, lava,
    // cactus, below-world and fall-distance pass. The mob's authoritative
    // fall distance is `LivingState.fall_distance` (updated by `travel`,
    // mirroring `Entity.move`), so the synthesized step result carries no
    // movement (see `entities::entity_base_tick`).
    let on_ground = server.entity_of(eid).map(|e| e.on_ground).unwrap_or(false);
    entities::entity_base_tick(
        server,
        eid,
        &mc_physics::StepResult {
            rest_skip: false,
            applied: Vec3::ZERO,
            flags: mc_physics::CollisionFlags::default(),
            on_ground,
            block_hit: None,
            stuck_in_ground: false,
        },
    );
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `Entity.applyEffectsFromBlocks`'s `stepOn` call (`Entity`,
    // the same entry the player tick uses): a mob standing on a block runs its
    // `stepOn` override — the shared table covers the sculk sensor's STEP
    // vibration (a warden excluded, `SculkSensorBlock`), the
    // shrieker's player gate (never true for a mob), magma, redstone ore,
    // slime and turtle eggs. The supporting cell is `getOnPosLegacy()`
    // (feet − 0.2).
    if on_ground {
        let (pos, delta) = match server.entity_of(eid) {
            Some(e) => (e.pos, e.vel),
            None => return,
        };
        let level = server.entity_level(eid);
        let on_pos = beichen_world::blocks::step_on::on_pos_legacy(pos);
        let state = server.level(level).world.block_state(on_pos);
        let has_step_on = matches!(
            state.block().name(),
            "minecraft:magma_block"
                | "minecraft:redstone_ore"
                | "minecraft:deepslate_redstone_ore"
                | "minecraft:slime_block"
                | "minecraft:turtle_egg"
                | "minecraft:sculk_sensor"
                | "minecraft:calibrated_sculk_sensor"
                | "minecraft:sculk_shrieker"
                | "minecraft:brittle_ice"
        );
        if has_step_on {
            let (warden, egg_immune) = match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Mob(m)) => (
                    matches!(m.variant, MobVariant::Warden { .. }),
                    // `TurtleEggBlock.canDestroyEgg` (`TurtleEggBlock`): a turtle or a bat never breaks an
                    // egg, and the egg is the one `stepOn` arm they would reach.
                    matches!(m.type_name(), "minecraft:turtle" | "minecraft:bat")
                        && state.block().name() == "minecraft:turtle_egg",
                ),
                _ => (false, false),
            };
            let entity_type_name = server
                .entity_of(eid)
                .map(|e| e.kind.type_name())
                .unwrap_or("minecraft:player");
            let effect = if egg_immune {
                beichen_world::blocks::step_on::StepOnEffect::Nothing
            } else {
                beichen_world::blocks::step_on::step_on(
                    &mut server.level_ctx(level),
                    on_pos,
                    state,
                    beichen_world::blocks::step_on::Stepper {
                        stepping_carefully: false,
                        living: true,
                        player: false,
                        warden,
                        entity_type_name,
                        delta,
                        position: pos,
                        entity: eid,
                    },
                )
            };
            beichen_combat::health::apply_step_on_effect(server, eid, pos, effect);
            if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
                return;
            }
        }
        // `SculkShriekerBlock.stepOn` → `tryGetPlayer` (`SculkShriekerBlockEntity`): a mob whose
        // controlling passenger is a player (a saddled horse, pig, strider, nautilus, a harnessed happy ghast)
        // shrieks the block under its feet for that player.
        beichen_gameplay_world::vehicle::controller_steps_on_shrieker(server, eid);
    }

    // `LivingEntity.baseTick` (`LivingEntity`): a living entity
    // whose eye box is inside a suffocating block takes 1 `in_wall` damage per
    // tick (the world-border branch of the vanilla `if` is player-only and
    // not modelled here).
    if let Some(eye) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => {
            let (w, h) = mob.dims();
            Some((
                Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0 + h as f64 * 0.85, e.pos.z),
                w,
            ))
        }
        _ => None,
    }) {
        let (eye, w) = eye;
        if beichen_combat::health::is_in_wall(&server.level(server.entity_level(eid)).world, eye, f64::from(w)) {
            let src = beichen_combat::health::mk_simple_source("minecraft:in_wall");
            hurt_mob(server, eid, &src, 1.0, None);
            if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
                return;
            }
        }
    }

    // `hurtTime--` (`LivingEntity`), `damageCooldownTime--`,
    // `lastHurtByPlayerMemoryTime--`.
    let game_time_now = server.level(server.entity_level(eid)).world_ticks.game_time();
    let (dying, death_time, protector_teardown) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        // `baseTick`'s `swingState.tick()` (`LivingEntity`), the first step.
        mob.living.swing_state.tick();
        if mob.living.hurt_time > 0 {
            mob.living.hurt_time -= 1;
        }
        if mob.living.damage_cooldown_time > 0 {
            mob.living.damage_cooldown_time -= 1;
        }
        let clear = match mob.living.last_hurt_by_player.as_mut() {
            Some((_, t)) if *t > 0 => {
                *t -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };
        if clear {
            mob.living.last_hurt_by_player = None;
        }
        // `LivingEntity.getLastDamageSource()`'s staleness
        // (`LivingEntity`): `gameTime - lastDamageStamp > 40`
        // drops the source, so `PanicGoal.shouldPanic` stops matching 40
        // ticks after the hit. The stamp itself stays (the panic flag is the
        // only reader).
        if mob.ai.state.last_damage_panics
            && game_time_now - mob.ai.state.last_damage_stamp > 40
        {
            mob.ai.state.last_damage_panics = false;
        }
        let dying = mob.living.is_dead_or_dying();
        let protector_teardown = dying && matches!(mob.variant,
            MobVariant::Creaking { home_pos: Some(_), is_tearing_down: true, .. });
        (dying, mob.living.death_time, protector_teardown)
    };
    // `LivingEntity.baseTick` (`LivingEntity`): a `lastHurtMob` that is no longer alive is forgotten.
    let hurt_mob_target = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.last_hurt_mob.map(|r| r.id),
        _ => None,
    });
    if let Some(target) = hurt_mob_target {
        let alive = match server.players().players.get(&target) {
            Some(p) => !p.dead,
            None => server.entity_of(target).is_some_and(|a| {
                !a.removed && !matches!(&a.data, EntData::Mob(m) if m.living.is_dead_or_dying())
            }),
        };
        if !alive {
            if let Some(EntData::Mob(m)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                m.ai.state.last_hurt_mob = None;
            }
        }
    }
    // `LivingEntity.baseTick`'s `lastHurtByMob` expiry (`LivingEntity`): a dead attacker, or a hit more than
    // 100 ticks old, is forgotten (`setLastHurtByMob(null)`). `last_hurt_by_mob_ticks` is `tickCount - timestamp`
    //  and counts only while a reference is held. A reference loaded from NBT has no live entity
    // yet: it resolves by UUID like `getLastHurtByMob`, throttled to every 10 ticks, and stays while unresolved.
    let held = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.living.last_hurt_by_mob_uuid.map(|uuid| {
            (uuid, m.ai.state.last_hurt_by_mob, m.living.last_hurt_by_mob_ticks)
        }),
        _ => None,
    });
    if let Some((uuid, held_ref, ticks)) = held {
        let ticks = ticks + 1;
        let resolved = match held_ref {
            Some(r) => Some(r),
            None if ticks % 10 == 0 => server.find_entity_by_uuid(uuid).and_then(|a| resolve_entity_ref(server, a)),
            None => None,
        };
        let forget = resolved.is_some_and(|r| {
            let alive = match server.players().players.get(&r.id) {
                Some(p) => !p.dead,
                None => server.entity_of(r.id).is_some_and(|a| {
                    !a.removed && !matches!(&a.data, EntData::Mob(m) if m.living.is_dead_or_dying())
                }),
            };
            !alive || ticks > 100
        });
        let now = server.core().tick_count as i32;
        if let Some(EntData::Mob(m)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            if forget {
                m.living.last_hurt_by_mob_uuid = None;
                m.living.last_hurt_by_mob_ticks = 0;
                m.ai.state.last_hurt_by_mob = None;
            } else {
                m.living.last_hurt_by_mob_ticks = ticks;
                if held_ref.is_none() {
                    if let Some(r) = resolved {
                        m.ai.state.last_hurt_by_mob = Some(r);
                        m.ai.state.last_hurt_by_mob_timestamp = now - ticks;
                    }
                }
            }
        }
    }
    // `this.tickEffects()` (`LivingEntity`): the mob-effect tick is the last act of `baseTick`, after the hurt,
    // damage-cooldown and player-memory countdowns above. Poison and wither therefore run one tick inside their window.
    tick_effects(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // `isDeadOrDying() && shouldTickDeath()` → `tickDeath`
    // (`LivingEntity`): the death animation (started by
    // `die`'s `EntityEvent` 3) runs for 20 ticks, then event 60 + removal.
    if dying {
        // `tickDeath` (`LivingEntity`): `deathTime++` then the
        // `>= 20` removal (event 60 first).
        let death_time = death_time + 1;
        // `Creaking`:
        // a heart-bound protector animates for 46 ticks, then crumbles rather
        // than running LivingEntity's 20-tick death poof.
        let duration = if protector_teardown { 46 } else { DEATH_DURATION };
        if death_time >= duration {
            complete_mob_death(server, eid, protector_teardown);
            return;
        }
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.living.death_time = death_time;
            }
        }
    }
}

/// Complete a mob's final death-animation tick (`death_time >= duration`):
/// creaking protector teardown, or `POOF` + slime/cube split + on-death mob
/// effects + `RemovalCause::Death`.
pub fn complete_mob_death(server: &mut beichen_state::ServerState, eid: i32, protector_teardown: bool) {
    if protector_teardown {
        let level = server.entity_level(eid);
        crate::creaking_heart::tear_down(&mut server.level_ctx(level), eid);
        return;
    }
    broadcast_entity_event(server, eid, mc_data::entity_event::POOF);
    // `LivingEntity.remove(KILLED)` → the per-type `remove` overrides
    // (`Slime.remove`'s split, `Slime`).
    let type_name = server.entity_of(eid).map(|e| match &e.data {
        EntData::Mob(mob) => mob.type_name(),
        _ => "",
    });
    match type_name {
        Some("minecraft:slime") | Some("minecraft:magma_cube") => {
            slime::on_remove(server, eid);
        }
        Some("minecraft:sulfur_cube") => {
            sulfur_cube::on_remove(server, eid);
        }
        _ => {}
    }
    // `LivingEntity.remove(KILLED)` → `triggerOnDeathMobEffects` (`LivingEntity`), before the
    // entity is marked removed.
    beichen_combat::health::trigger_on_death_mob_effects(server, eid);
    crate::entities::mark_removed(
        server, eid, beichen_player::entity::store::RemovalCause::Death,
    );
}

/// Push one status-effect `TickAction` for a store mob into `EffectQueue`.
#[inline]
pub(crate) fn queue_mob_tick_action(
    level: LevelId,
    eid: i32,
    action: TickAction,
    effects: &mut beichen_state::domains::EffectQueue,
) {
    match action {
        TickAction::Heal(n) => effects.push_heal(level, eid, n),
        TickAction::Damage { source, amount } => {
            let name = match source {
                effects::DamageType::Magic => "minecraft:magic",
                effects::DamageType::Wither => "minecraft:wither",
                _ => "minecraft:magic",
            };
            effects.push_damage(level, eid, name, None, amount, None);
        }
        TickAction::Exhaust(_) | TickAction::Eat { .. } => {}
    }
}

/// Pure narrow single-effect step for a mob: advances `id` in `mob.living.effects`,
/// queues any heal/damage intent into `effects`, and returns whether the instance
/// expired or downgraded (with its previous amplifier).
pub(crate) enum MobEffectStep {
    Alive,
    Expire,
    Downgraded { old_amp: i32 },
}

pub(crate) fn tick_one_mob_effect_into(
    e: &mut NonPlayerEntity,
    level: LevelId,
    tick_count: i32,
    inverted: bool,
    id: u16,
    effects: &mut beichen_state::domains::EffectQueue,
) -> Option<MobEffectStep> {
    let EntData::Mob(mob) = &mut e.data else { return None };
    let mut inst = mob.living.effects.get(&id)?.clone();
    let ctx = EffectTickCtx {
        entity_tick_count: tick_count,
        health: mob.living.health,
        max_health: mob.living.max_health(),
        absorption: mob.living.absorption,
        inverted_heal_and_harm: inverted,
        is_player: false,
        has_raid_omen_position: false,
        is_spectator: false,
    };
    let old_amp = inst.amplifier;
    let (outcome, _applied) = inst.tick_server(&ctx);
    if let Some(cur) = mob.living.effects.get_mut(&id) {
        *cur = inst;
    }
    Some(match outcome {
        TickOutcome::Applied(action) => {
            queue_mob_tick_action(level, e.eid, action, effects);
            MobEffectStep::Alive
        }
        TickOutcome::AppliedAndExpire(action) => {
            queue_mob_tick_action(level, e.eid, action, effects);
            MobEffectStep::Expire
        }
        TickOutcome::Downgraded(action) => {
            if let Some(action) = action {
                queue_mob_tick_action(level, e.eid, action, effects);
            }
            MobEffectStep::Downgraded { old_amp }
        }
        TickOutcome::Expire => MobEffectStep::Expire,
        TickOutcome::Alive => MobEffectStep::Alive,
    })
}

/// Narrow worker-compatible mob effect ticker (no `&mut Server`): advances all
/// active status effects on `e` and emits heal/damage intents into `effects`.
#[allow(dead_code)]
pub fn tick_mob_effects_into(
    e: &mut NonPlayerEntity,
    level: LevelId,
    tick_count: i32,
    effects: &mut beichen_state::domains::EffectQueue,
) -> Vec<(u16, i32)> {
    let (ids, inverted) = {
        let EntData::Mob(mob) = &e.data else { return Vec::new() };
        if mob.living.effects.is_empty() {
            return Vec::new();
        }
        let inverted = mc_data::entity::EntityType::from_name(mob.type_name())
            .map(effects::is_inverted_heal_and_harm)
            .unwrap_or(false);
        (mob.living.effects.keys().copied().collect::<Vec<_>>(), inverted)
    };
    let mut downgraded = Vec::new();
    for id in ids {
        let Some(step) = tick_one_mob_effect_into(e, level, tick_count, inverted, id, effects) else {
            continue;
        };
        match step {
            MobEffectStep::Expire => {
                if let EntData::Mob(mob) = &mut e.data
                    && let Some(inst) = mob.living.effects.remove(&id)
                {
                    detach_effect_attributes(mob, &inst);
                }
            }
            MobEffectStep::Downgraded { old_amp } => downgraded.push((id, old_amp)),
            MobEffectStep::Alive => {}
        }
    }
    downgraded
}

/// `LivingEntity.tickEffects` (`LivingEntity`) for mobs:
/// tick every instance, emit `EffectQueue` heal/damage intents, drop expired effects.
pub(crate) fn tick_effects(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let (ids, inverted) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if mob.living.effects.is_empty() {
            return;
        }
        let inverted = mc_data::entity::EntityType::from_name(mob.type_name())
            .map(effects::is_inverted_heal_and_harm)
            .unwrap_or(false);
        (mob.living.effects.keys().copied().collect::<Vec<_>>(), inverted)
    };

    let tick_count = server.core().tick_count as i32;
    let li = level.0 as usize;
    for id in ids {
        let step = {
            let (_, worlds, _, effects) = server.state_split_mut();
            let Some(e) = worlds.levels[li].entities.get_mut(eid) else { return };
            tick_one_mob_effect_into(e, level, tick_count, inverted, id, effects)
        };
        let Some(step) = step else { continue };
        // Flush this effect's heal/damage before detaching attributes or advancing
        // the next effect (`MobEffectInstance.tickServer` applies before expiring).
        server.flush_damage_and_heals();
        match step {
            MobEffectStep::Expire => {
                if let Some(e) = server.entity_of_mut(eid)
                    && let EntData::Mob(mob) = &mut e.data
                    && let Some(inst) = mob.living.effects.remove(&id)
                {
                    detach_effect_attributes(mob, &inst);
                }
            }
            MobEffectStep::Downgraded { old_amp } => {
                refresh_mob_effect_attributes(server, eid, id, old_amp);
            }
            MobEffectStep::Alive => {}
        }
    }
    push_effect_meta(server, eid);
}

/// Queue the effect metadata when it changed: `EFFECT_PARTICLES` and `EFFECT_AMBIENCE` (indices 10/11), with the base
/// shared flags (index 0) that carry the invisible and glowing bits. `LivingEntity.updateDirtyEffects`
/// (`LivingEntity`) runs on `effectsDirty`, and `SynchedEntityData` only dirties on a value change, so the
/// shadow `LivingState::effect_meta_shadow` keeps the wire quiet across ticks with nothing new.
pub fn push_effect_meta(server: &mut beichen_state::ServerState, eid: i32) {
    let next = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (
            mob.living
                .effects
                .values()
                .filter(|i| i.visible)
                .map(beichen_player::entity::living::effect_particle_color)
                .collect::<Vec<i32>>(),
            // `updateSynchronizedMobEffectParticles`'s ambience write.
            effects::all_effects_ambient(mob.living.effects.values()),
            mob.living.effects.contains_key(&health::effect_id("minecraft:invisibility")),
            mob.living.effects.contains_key(&health::effect_id("minecraft:glowing")),
        )
    };
    let changed = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let unchanged = match &mob.living.effect_meta_shadow {
            Some(sent) => *sent == next,
            None => next == (Vec::new(), false, false, false),
        };
        if !unchanged {
            mob.living.effect_meta_shadow = Some(next.clone());
        }
        !unchanged
    };
    if !changed {
        return;
    }
    // index 0 (the base shared flags) first, then the particles and ambience, the order
    // `updateSynchronizedMobEffectParticles` queues them in.
    push_shared_flags_meta(server, eid);
    if let Some(e) = server.entity_of_mut(eid) {
        let (colours, ambient, _, _) = next;
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            10,
            mc_protocol::metadata::EntityDataValue::Particles(
                colours
                    .into_iter()
                    .map(|colour| {
                        mc_protocol::metadata::ParticleOptions::named(
                            "minecraft:entity_effect",
                            mc_protocol::metadata::ParticleData::Color(colour),
                        )
                    })
                    .collect(),
            ),
        ));
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            11,
            mc_protocol::metadata::EntityDataValue::Boolean(ambient),
        ));
    }
}

/// Queue the base `DATA_SHARED_FLAGS_ID` byte (index 0) of a store mob.
/// Bit 0 is `Entity.setSharedFlagOnFire` (`Entity`). Bit 5 mirrors
/// `updateInvisibilityStatus` and bit 6 `updateGlowingStatus`
/// (`LivingEntity`); the base byte carries them
/// on the mob snapshot too. Bit 7 is `FLAG_FALL_FLYING` (`Entity`):
/// `setSharedFlag(7, …)` mirrors `isFallFlying()` for every `LivingEntity`.
/// Records the on-fire bit as sent (`fire_bit_sent`).
pub fn push_shared_flags_meta(server: &mut beichen_state::ServerState, eid: i32) {
    let (want_inv, want_glo, gliding) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (
            mob.living.effects.contains_key(&health::effect_id("minecraft:invisibility")),
            mob.living.effects.contains_key(&health::effect_id("minecraft:glowing")),
            mob.living.fall_flying,
        )
    };
    if let Some(e) = server.entity_of_mut(eid) {
        let fire = e.remaining_fire_ticks > 0;
        let flags = (if fire { beichen_player::shared_flags::ON_FIRE } else { 0 })
            | if want_inv { beichen_player::shared_flags::INVISIBLE } else { 0 }
            | if want_glo { beichen_player::shared_flags::GLOWING } else { 0 }
            | if gliding { beichen_player::shared_flags::FALL_FLYING } else { 0 };
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            0,
            mc_protocol::metadata::EntityDataValue::Byte(flags as i8),
        ));
        e.fire_bit_sent = fire;
    }
}

/// `LivingEntity.heal` (`LivingEntity`).
pub fn heal_mob(server: &mut beichen_state::ServerState, eid: i32, amount: f32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let new = {
        let EntData::Mob(mob) = &mut e.data else { return };
        if mob.living.is_dead_or_dying() {
            return;
        }
        let max = mob.living.max_health();
        let new = (mob.living.health + amount).min(max);
        if new == mob.living.health {
            return;
        }
        mob.living.health = new;
        new
    };
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        9,
        mc_protocol::metadata::EntityDataValue::Float(new),
    ));
}

/// `LivingEntity.addEffect` (`LivingEntity`) for a store mob:
/// `canBeAffected` ( — the entity-type-tag gates, plus
/// `WitherSkeleton`'s `Wither` immunity `WitherSkeleton`),
/// insert/`update` (`MobEffectInstance.update`), then the synced particle
/// metadata, and `onEffectStarted` (absorption, `AbsorptionMobEffect`) on every accepted add.
/// An `/effect give` target that is not a player: the store-mob path with the
/// same `canBeAffected` gate (`LivingEntity.addEffect`, `LivingEntity`).
pub fn apply_effect_to(server: &mut beichen_state::ServerState, eid: i32, inst: mc_rules::effects::MobEffectInstance) -> bool {
    if server.players().players.contains_key(&eid) {
        return beichen_combat::health::apply_effect(server, eid, inst);
    }
    apply_effect_mob(server, eid, inst)
}

/// `LivingEntity.removeEffect(MobEffects.WEAKNESS)` on a store mob — the
/// mob counterpart of [`beichen_combat::health::remove_effect`], which only
/// touches the player effect map. `ZombieVillager.startConverting` clears the
/// weakness it consumed (`ZombieVillager`), and a zombie villager is
/// a mob, so the player-only helper silently did nothing there.
pub fn remove_effect_mob(server: &mut beichen_state::ServerState, eid: i32, effect_id: u16) -> bool {
    // `LivingEntity.removeEffect` → `onEffectsRemoved` runs
    // `attributeMap.removeAttributeModifiers(effect.getAttributeModifiers())`
    // (`LivingEntity`), so the effect's entries leave the map with it.
    let removed = {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let EntData::Mob(mob) = &mut e.data else { return false };
        let Some(inst) = mob.living.effects.remove(&effect_id) else { return false };
        detach_effect_attributes(mob, &inst);
        true
    };
    if removed {
        push_effect_meta(server, eid);
    }
    removed
}

/// Remove every active status effect on a store mob and detach their attribute modifiers.
pub fn clear_effects_mob(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let cleared = {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let EntData::Mob(mob) = &mut e.data else { return false };
        if mob.living.effects.is_empty() {
            return false;
        }
        let old = std::mem::take(&mut mob.living.effects);
        for inst in old.values() {
            detach_effect_attributes(mob, inst);
        }
        true
    };
    if cleared {
        push_effect_meta(server, eid);
    }
    cleared
}

/// Whether `inst` is the effect named `name` (by registry id).
pub(crate) fn is_effect(inst: &mc_rules::effects::MobEffectInstance, name: &str) -> bool {
    mc_rules::effects::MobEffect::from_name(name).map(|e| e.id == inst.effect).unwrap_or(false)
}

/// `LivingEntity.onEffectsRemoved` → `attributeMap.removeAttributeModifiers(
/// effect.getAttributeModifiers())` (`LivingEntity`): an effect's attribute
/// entries leave the map with the effect, on every path — an explicit removal, the
/// `tickEffects` expiry, and the instance a downgrade dropped.
pub(crate) fn detach_effect_attributes(mob: &mut MobData, inst: &mc_rules::effects::MobEffectInstance) {
    detach_effect_attributes_at(mob, inst.effect, inst.amplifier);
    if effects::MOB_EFFECTS[inst.effect as usize]
        .modifiers_for(inst.amplifier)
        .any(|(attr, _, _, _)| attr == "minecraft:max_absorption")
    {
        let max_a = (mob
            .living
            .attributes
            .value_of_now(&mc_rules::attributes::MAX_ABSORPTION) as f32)
            .max(0.0);
        if mob.living.absorption > max_a {
            mob.living.absorption = max_a;
        }
    }
}

/// Remove the attribute entries of `effect` at `amplifier` by modifier id (`MobEffect.removeAttributeModifiers`).
pub(crate) fn detach_effect_attributes_at(mob: &mut MobData, effect: u16, amplifier: i32) {
    for (attr, id, _, _) in effects::MOB_EFFECTS[effect as usize].modifiers_for(amplifier) {
        if let Some(def) = mc_rules::attributes::by_name(attr) {
            mob.living.attributes.ensure(def).remove_modifier(id);
        }
    }
}

pub fn apply_effect_mob(
    server: &mut beichen_state::ServerState,
    eid: i32,
    inst: mc_rules::effects::MobEffectInstance,
) -> bool {
    let effect_id = inst.effect;
    let changed = {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let EntData::Mob(mob) = &mut e.data else { return false };
        let can_affect = mc_data::entity::EntityType::from_name(mob.type_name())
            .map(|t| effects::can_be_affected(t, &inst))
            .unwrap_or(true)
            // `WitherSkeleton.canBeAffected` (`WitherSkeleton`), and the other per-class overrides:
            // `Spider.canBeAffected` (`Spider`, POISON, cave spiders included), `AbstractNautilus.canBeAffected`
            // (`AbstractNautilus`, POISON), `Parched.canBeAffected` (`Parched`, WEAKNESS) and
            // `WitherBoss.canBeAffected` (`WitherBoss`, WITHER).
            && !(matches!(mob.variant, MobVariant::WitherSkeleton) && is_effect(&inst, "minecraft:wither"))
            && !(matches!(mob.type_name(), "minecraft:spider" | "minecraft:cave_spider" | "minecraft:nautilus" | "minecraft:zombie_nautilus")
                && is_effect(&inst, "minecraft:poison"))
            && !(mob.type_name() == "minecraft:parched" && is_effect(&inst, "minecraft:weakness"))
            && !(mob.type_name() == "minecraft:wither" && is_effect(&inst, "minecraft:wither"));
        let absorption_amp = (can_affect && is_effect(&inst, "minecraft:absorption")).then_some(inst.amplifier);
        let updated = effects::add_effect(&mut mob.living.effects, inst, can_affect);
        // `onEffectStarted` runs on every accepted add (`LivingEntity`), changed or not.
        if let Some(amp) = absorption_amp {
            mob.living.absorption = effects::absorption_on_effect_started(mob.living.absorption, amp);
        }
        updated
    };
    if changed {
        // `LivingEntity.addEffect` → `onEffectAdded`/`onEffectUpdated` runs
        // `attributeMap.addTransientAttributeModifiers(effect.getAttributeModifiers())`
        // (`LivingEntity`): the port had that only on the player path, so a
        // potion's attribute effects (speed, weakness, …) were inert on every store mob.
        // The write marks the instance dirty, which is what a client is told next
        // (`ServerEntity.sendDirtyEntityData`, `ServerEntity`).
        // `onEffectUpdated(effect, true)` runs on the STORED instance (`LivingEntity`), which after a
        // merge can differ from `inst`: a lower amplifier with a visibility change leaves the higher one in place.
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let Some(stored) = mob.living.effects.get(&effect_id).map(|i| i.amplifier) {
                    attach_effect_attributes(mob, effect_id, stored);
                }
            }
        }
        push_effect_meta(server, eid);
    }
    changed
}

/// `attributeMap.addTransientAttributeModifiers(effect.getAttributeModifiers())` at `amplifier`
/// (`LivingEntity`).
pub(crate) fn attach_effect_attributes(mob: &mut MobData, effect_id: u16, amplifier: i32) {
    for (attr, id, amount, operation) in effects::MOB_EFFECTS[effect_id as usize].modifiers_for(amplifier) {
        let Some(def) = mc_rules::attributes::by_name(attr) else { continue };
        mob.living.attributes.ensure(def).add_or_update_transient_modifier(mc_rules::attributes::AttributeModifier {
            id: id.to_string(),
            amount,
            operation: effects::to_rules_op(operation),
        });
    }
}

/// `LivingEntity.onEffectUpdated(effect, true)` for a store mob (`LivingEntity`): the attribute
/// entries of the old amplifier leave the map and those of the instance's current amplifier enter. The modifier
/// ids belong to the effect, so the removal matches whatever amplifier added them.
pub(crate) fn refresh_mob_effect_attributes(server: &mut beichen_state::ServerState, eid: i32, effect_id: u16, old_amplifier: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let Some(amplifier) = mob.living.effects.get(&effect_id).map(|inst| inst.amplifier) else { return };
    detach_effect_attributes_at(mob, effect_id, old_amplifier);
    attach_effect_attributes(mob, effect_id, amplifier);
}

/// `PotionAction::Instant` (`applyInstantenousEffect`) on a store mob — the
/// tipped-arrow path (`Arrow.doPostHurtEffects` → `addEffect` →
/// `onEffectStarted` → `applyEffectTick` resolves instant effects
/// immediately).
pub fn apply_instant_mob(
    server: &mut beichen_state::ServerState,
    eid: i32,
    outcome: mc_rules::effects::InstantOutcome,
    attacker: Option<i32>,
) {
    use mc_rules::effects::InstantOutcome;
    match outcome {
        InstantOutcome::Heal(n) => heal_mob(server, eid, n as f32),
        InstantOutcome::Damage(n) => {
            hurt_mob(server, eid, &health::mk_simple_source("minecraft:magic"), n as f32, attacker);
        }
        InstantOutcome::DamageIndirect(n) => {
            let mut src = health::mk_simple_source("minecraft:indirect_magic");
            src.is_direct = Some(false);
            hurt_mob(server, eid, &src, n as f32, attacker);
        }
        // Hunger/saturation are player-only (`HungerMobEffect`/
        // `SaturationMobEffect`); `Nothing` is a no-op.
        InstantOutcome::Eat(_) | InstantOutcome::Nothing => {}
    }
}

/// `Entity.dropFromGiftLootTable(level, table, this::spawnAtLocation)`: roll the gift table (its
/// named random sequence, `LivingEntity`) with the mob's feet as the loot origin, and
/// spawn each stack with `spawnAtLocation` (`Entity`) at the mob's feet.
pub fn drop_gift_loot(server: &mut beichen_state::ServerState, eid: i32, table: &str) {
    let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) else { return };
    let level = server.entity_level(eid);
    let info = mob_entity_info(server, eid);
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let sequence = tables.named_random_sequence(table);
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let ctx = mc_loot::LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        origin: Some([feet.x, feet.y, feet.z]),
        this_entity: info.as_ref(),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let drops = tables.named_table_drops_with_enchantments(table, &ctx, &enchantments, &mut stream.rng());
    server.put_loot_stream(level, stream);
    for stack in drops {
        entities::spawn_at_location(server, eid, stack);
    }
}

/// `AgeableMob.setAge`'s `ageBoundaryReached()` at the baby→adult crossing (`AgeableMob`).
/// `Turtle.ageBoundaryReached` (`Turtle`): an adult turtle with MOB_DROPS drops a
/// `gameplay/turtle_grow` gift.
pub fn age_boundary_reached(server: &mut beichen_state::ServerState, eid: i32) {
    let is_turtle = server.entity_of(eid).is_some_and(|e| e.kind.type_name() == "minecraft:turtle");
    if is_turtle && beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::MOB_DROPS) {
        drop_gift_loot(server, eid, "minecraft:gameplay/turtle_grow");
    }
}

/// `AgeableMob.aiStep`'s server branch (`AgeableMob`) +
/// `Animal.aiStep` (`Animal`), for every ageable mob:
///
/// - a non-zero age wipes the love timer, then the love timer counts down
///   (the 10-tick `HEART` particle is server-invisible — vanilla
///   `Level.addParticle` only spawns on the client);
/// - a baby advances `age` by +1/tick unless age-locked, an adult by −1;
/// - crossing the 0 boundary flips `DATA_BABY_ID` (metadata 16) exactly like
///   `AgeableMob.setAge`; the `forcedAge` deposit is applied at
///   the crossing.
pub fn ageable_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    if e.removed {
        return;
    }
    let EntData::Mob(mob) = &mut e.data else { return };
    if mob.living.dead || mob.living.health <= 0.0 || !mob.is_ageable() {
        return;
    }
    // `Animal.aiStep` (`Animal`).
    if mob.age != 0 {
        mob.in_love = 0;
    }
    // `Animal.aiStep` (`Animal`).
    if mob.in_love > 0 {
        mob.in_love -= 1;
    }
    // `AgeableMob.aiStep`'s particle arms (`AgeableMob`, 26.3):
    // every fourth tick of a forced-age window emits one `HAPPY_VILLAGER`
    // at the mob, and `makeAgeLockedParticle` ticks the
    // age-lock timer down, emitting `PAUSE_MOB_GROWTH`/`RESET_MOB_GROWTH`
    // every other tick. 26.3 turned these from `level.addParticle` loops
    // into `sendParticles`, so they reach every nearby player. The emission
    // itself runs after the `&mut e` borrow ends.
    let mut emit: Option<(&'static str, f64, bool)> = None;
    if mob.forced_age_timer > 0 {
        if mob.forced_age_timer % 4 == 0 {
            emit = Some(("minecraft:happy_villager", 0.0, true));
        }
        mob.forced_age_timer -= 1;
    }
    if mob.age_lock_particle_timer > 0 {
        if mob.age_lock_particle_timer % 2 == 0 {
            emit = Some(if mob.age_locked {
                ("minecraft:pause_mob_growth", 0.2, false)
            } else {
                ("minecraft:reset_mob_growth", 0.0, false)
            });
        }
        mob.age_lock_particle_timer -= 1;
    }
    // `AgeableMob.aiStep` (`AgeableMob`).
    let age = mob.age;
    let new_age = if mob.can_age_up() {
        age + 1
    } else if age > 0 {
        age - 1
    } else {
        age
    };
    let mut became_adult = false;
    if new_age != age {
        let baby_flag = set_age(mob, new_age);
        became_adult = baby_flag == Some(false);
        if let Some(baby) = baby_flag {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Boolean(baby),
            ));
        }
    }
    if became_adult {
        age_boundary_reached(server, eid);
    }
    if let Some((particle, offset, forced_age)) = emit {
        emit_ageable_particle(server, eid, particle, offset, forced_age);
    }
}

/// `ServerLevel.sendParticles` for one `AgeableMob` growth particle
/// (`AgeableMob`, 26.3), with zero spread and zero speed.
///
/// The two vanilla call sites differ in the Y term:
/// - the forced-age arm is `getRandomY() + 0.5`, i.e.
///   `getY(random.nextDouble()) + 0.5` = `feetY + bbHeight * r + 0.5` — ONE
///   draw;
/// - `makeAgeLockedParticle` is
///   `getRandomY(0.2) + bbHeight + offset`, i.e.
///   `feetY + bbHeight * ((2r - 1) * 0.2) + bbHeight + offset`.
///
/// `getRandomX/Z(spread)` are `getX/Z((2 * random.nextDouble() - 1) * spread)`
/// (`Entity`), drawn off the mob's own `Entity.random` in the
/// order X, Y, Z.
pub(crate) fn emit_ageable_particle(server: &mut beichen_state::ServerState, eid: i32, particle: &str, offset: f64, forced_age: bool) {
    let Some((level, pos, w, h)) = server.entity_of(eid).map(|e| {
        let (w, h) = match &e.data {
            EntData::Mob(mob) => {
                let (w, h) = mob.dims();
                (w as f64, h as f64)
            }
            _ => (0.6, 1.8),
        };
        (e.level, e.pos, w, h)
    }) else {
        return;
    };
    let (feet_x, feet_y, feet_z) = (pos.x, pos.y - h / 2.0, pos.z);
    let at = match server.entity_random(eid) {
        Some(rng) => {
            // `getRandomX(1.0)` = `getX((2r-1) * 1.0)`, scaled by bbWidth (`Entity`).
            let dx = (2.0 * rng.next_f64() - 1.0) * w;
            let y = if forced_age {
                feet_y + h * rng.next_f64() + 0.5
            } else {
                feet_y + h * ((2.0 * rng.next_f64() - 1.0) * 0.2) + h + offset
            };
            let dz = (2.0 * rng.next_f64() - 1.0) * w;
            Vec3::new(feet_x + dx, y, feet_z + dz)
        }
        None => Vec3::new(feet_x, feet_y + h, feet_z),
    };
    beichen_combat::fishing::send_particles(
        server,
        level,
        particle,
        at,
        1,
        Vec3::new(0.0, 0.0, 0.0),
        0.0,
    );
}

/// `AgeableMob.setAge` (`AgeableMob`) + the forced-age/// `AgeableMob.setAge` (`AgeableMob`) + the forced-age
/// application: returns `Some(baby)` when the 0 boundary was
/// crossed, so the caller can sync `DATA_BABY_ID`.
pub fn set_age(mob: &mut MobData, new_age: i32) -> Option<bool> {
    debug_assert!(mob.is_ageable(), "setAge on a non-AgeableMob");
    let old_age = mob.age;
    mob.age = new_age;
    if (old_age < 0 && new_age >= 0) || (old_age >= 0 && new_age < 0) {
        // `if (this.getAge() == 0) this.setAge(this.forcedAge);` — the
        // forcedAge deposit becomes the age the moment the baby/adult
        // boundary is reached.
        if new_age == 0 && mob.forced_age != 0 {
            mob.age = mob.forced_age;
        }
        return Some(mob.age < 0);
    }
    None
}

/// [`set_age`] on a live store mob, with the synched baby flag: across the baby/adult boundary the entity's
/// `DATA_BABY_ID` (index 16) is queued for every client already tracking it (`AgeableMob.setAge`,
/// `AgeableMob`). A caller that sets age on a spawned entity must use this, or the client keeps the
/// flag from the spawn packet.
pub fn set_age_synced(server: &mut beichen_state::ServerState, eid: i32, new_age: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let crossed = match &mut e.data {
        EntData::Mob(mob) => set_age(mob, new_age),
        _ => None,
    };
    if let Some(baby) = crossed {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::Boolean(baby),
        ));
    }
}

/// [`AgeableMob.ageUp`] (`AgeableMob`): `seconds * 20` ticks
/// toward 0; `forced` deposits the delta into `forcedAge` (baby ageing from
/// feeding). The client-side `forcedAgeTimer` shrinks to a no-op server-side.
pub fn age_up(mob: &mut MobData, seconds: i32, forced: bool) -> Option<bool> {
    let old_age = mob.age;
    let mut age = old_age + seconds * 20;
    if age > 0 {
        age = 0;
    }
    let delta = age - old_age;
    let crossed = set_age(mob, age);
    if forced && delta != 0 {
        mob.forced_age += delta;
        // `if (this.forcedAgeTimer == 0) this.forcedAgeTimer = 40`
        // (`AgeableMob`, 26.3 — the happy-villager particle
        // window).
        if mob.forced_age_timer == 0 {
            mob.forced_age_timer = 40;
        }
    }
    if crossed.is_some() && mob.age == 0 && mob.forced_age != 0 {
        let forced = mob.forced_age;
        mob.age = forced.min(0);
    }
    crossed
}

/// `Mob.serverAiStep` (`Mob`) — the M1 body.
///
/// Vanilla order: `burnUndead` (`Mob`, in `aiStep`) →
/// `noActionTime++` → `sensing.tick` → selectors → `navigation.tick` →
/// `customServerAiStep` → controls; the goal/control output lands on the
/// shared body and the deferred [`AiAction`]s are drained after the step.
///
/// Borrow shape: the [`LevelMobWorld`] view borrows the level `World`, the
/// player map and the per-level store-mob snapshot; the ticking mob's body is
/// *swapped* (no copy) out of `MobAi::state` into the reusable
/// [`MobAiScratch`] slot for the duration of the step.
pub(crate) fn mob_ai_step(server: &mut beichen_state::ServerState, eid: i32) {
    // `Parrot.aiStep`'s imitation tick (`Parrot`): drop a stale jukebox link, then every
    // 1 in 400 ticks have the parrot imitate a nearby mob. Both read the LEVEL's random, before the
    // rest of `aiStep` (`super.aiStep()` follows), so they run ahead of the goal pass.
    if server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:parrot"))
    {
        pets::parrot_ai_step_preamble(server, eid);
    }
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    if !server.core().features.contains(Feature::MobAi) {
        // `AgeableMob.aiStep` (server branch) + `Animal.aiStep`'s love
        // countdown — M0 keeps the whole body sync (the feature-off path is the
        // vanilla-equivalent baseline; the activation gate ran in `tick_mob`).
        ageable_tick(server, eid);
        if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
            return;
        }
        // M0: no goals are registered; only the path state is kept in sync.
        let Some(e) = server.entity_of_mut(eid) else { return };
        let (pos, on_ground, y_rot, x_rot, tick_count) =
            (e.pos, e.on_ground, e.y_rot, e.x_rot, e.tick_count());
        let EntData::Mob(mob) = &mut e.data else { return };
        // `noActionTime++` (`Mob`).
        mob.no_action_time += 1;
        let (w, h) = mob.dims();
        mob.ai.state.pos = Vec3::new(pos.x, pos.y - h as f64 / 2.0, pos.z);
        mob.ai.state.bb_width = w;
        mob.ai.state.bb_height = h;
        mob.ai.state.on_ground = on_ground;
        mob.ai.state.y_rot = y_rot;
        mob.ai.state.x_rot = x_rot;
        mob.ai.state.eid = eid;
        mob.ai.state.tick_count = tick_count;
        mob.ai.state.nav_kind = mob.ai.navigation.kind;
        return;
    }

    // `AgeableMob.aiStep` (server branch) + `Animal.aiStep`'s love countdown.
    // Vanilla `aiStep` runs for every living entity, with or without goals
    // (`Mob.tick` → `LivingEntity.tick` → `aiStep`).
    ageable_tick(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // `LivingEntity.aiStep`'s `isImmobile()` (`isDeadOrDying()`): a dying mob
    // keeps ticking its death animation and passive `travel` (gravity /
    // knockback), but zeroes AI steering and skips `burnUndead` + `serverAiStep`
    // so it can never swing, shoot, or steer during its 20-tick death animation.
    let dying = server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.living.is_dead_or_dying()));
    if dying {
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.ai.state.zza = 0.0;
            mob.ai.state.xxa = 0.0;
            mob.ai.state.jumping = false;
            mob.ai.state.target = None;
        }
        refresh_fluid_state(server, eid);
        return;
    }

    // `Mob.aiStep`'s `burnUndead` (`Mob`) precedes the
    // goal tick; a mob that dies to fire later in the tick is removed by
    // `tickDeath`, so only the removal check is needed here.
    sun_burn(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // `LivingEntity.aiStep`'s water sensitivity (`LivingEntity`)
    // runs at the very END of `aiStep`, after `travel` and `pushEntities` — so
    // it lives in the per-type `post_travel` epilogue next to the other
    // `isSensitiveToWater` mobs (blaze, strider, snow golem), reading the LIVE
    // level rather than the AI snapshot. Running it here as well would deal
    // the drown damage twice per tick.

    // `serverAiStep` runs only while `isEffectiveAi()` (`LivingEntity`,
    // `Mob`: `!isNoAi()`). A NoAI mob keeps the `aiStep` work
    // above and skips the goal/control step.
    let no_ai = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(m) if m.no_ai))
        .unwrap_or(true);
    if no_ai {
        refresh_fluid_state(server, eid);
        return;
    }

    let level_id = server.entity_level(eid);
    ensure_mob_snapshot(server, level_id);
    // `ServerLevel.getCurrentDifficultyAt(pos).getEffectiveDifficulty()` and
    // the rain flag are `Server`-level reads taken before the split borrow.
    let difficulty_effective = {
        let pos = server
            .entity_of(eid)
            .map(|e| {
                BlockPos::new(
                    e.pos.x.floor() as i32,
                    e.pos.y.floor() as i32,
                    e.pos.z.floor() as i32,
                )
            })
            .unwrap_or(BlockPos::ZERO);
        crate::spawning::difficulty_instance(server, level_id, pos).effective()
    };
    let rain = server.core().weather_rain;
    let li = level_id.0 as usize;
    // `EnvironmentAttributes.PIGLINS_ZOMBIFY` at the mob's position
    // (`AbstractPiglin.isConverting`): default true, the nether's
    // `dimension_type` overrides it to false.
    let zombify = piglin::piglins_zombify(server, level_id);
    // `Raider.aiStep` (`Raider`): the can-join auto-attach and the
    // player/iron-golem `noActionTime` reset, before `super.aiStep()`'s loot
    // pass and the goal tick.
    crate::raids::raider_ai_step(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // Raid view before the split borrow: `snapshot` reads the level's raids
    // state and fills the HOME-POI cache the village-walk goal borrows below
    // (`Raider.getCurrentRaid`, `PathfindToRaidGoal`, `RaiderCelebration`).
    let raid_snap = crate::raids::snapshot(server, eid);
    // `Villager.getSchedule`'s current activity (`Schedule.getActivityAt`),
    // read by `ResetRaidStatus`/`SetHiddenState`'s
    // `updateActivityFromSchedule` calls.
    let scheduled = villagers::scheduled_activity(server, eid);
    // The villager `LocateHidingPlace` search reads the HOME POIs of the
    // mob's own section (the same cache the raider village walk uses);
    // resolve it before the split borrow.
    let villager_home_section = villagers::ensure_home_section(server, eid);
    // The iron golem's village goals read three level facts the `MobWorld`
    // borrow cannot compute itself (`&self`): the section distance to the
    // nearest village (`PoiManager.sectionsToVillage`), the occupied POIs
    // around the golem, and the villagers' reputations / golem wants. Fill
    // them only for a golem — every other mob leaves the maps empty and the
    // hooks inert.
    let (village_sections, occupied_pois, villager_reputation, golem_wanters) =
        village_view_for_golem(server, eid);
    // Bound once so the `LevelMobWorld` literal below can borrow them; the
    // tuple keeps the four maps alive for the whole tick.
    let village_view = (
        village_sections,
        occupied_pois,
        villager_reputation,
        golem_wanters,
    );
    // `InteractWithDoor`'s other-mob check (only a mob that remembers doors needs it).
    let door_walkers = door_walker_view(server, eid);

    // `Mob.aiStep`'s loot pass (`Mob`) runs before
    // `serverAiStep`; only the piglin family implements `pickUpItem` in the
    // port so far.
    mob_pickup_pass(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // The split borrows (level world + entity store, players, gamerules,
    // knobs, AI scratch) end at this block so `apply_ai_actions` can take
    // `&mut Server` again. The AI draws run on the mob's own `Entity.random`
    // stream (`Mob.getRandom()` — `Entity`), borrowed from the
    // entity below.
    // The warden's anger snapshot for this brain tick (`None` for other mobs).
    let warden_anger = warden::anger_view(server, eid);
    // The fox's goal view for this brain tick (`None` for other mobs).
    let fox_view = fox::view(server, eid);
    let mut bat_takeoff_event: Option<(LevelId, BlockPos)> = None;
    let mut drained: Vec<AiAction> = {
        let (core, worlds, players_dom, _) = server.state_split_mut();
        let beichen_state::domains::WorldSet { levels, mob_ai, .. } = worlds;
        let mob_ai = mob_ai.get_mut::<MobAiScratch>().expect("MobAiScratch");
        let players = &players_dom.players;
        let scoreboard = &players_dom.scoreboard;
        let gamerules = &core.gamerules;
        let config = &core.config;
        let tick_count = &core.tick_count;
        let level_knobs = beichen_state::level::knobs_of_level(&core.level_knobs, &core.knobs, level_id);
        let server_lagging = core.stats.tps < 19.0;
        let Level {
            world,
            entities,
            world_ticks,
            raids,
            home_pois: raid_home_cache,
            dimension,
            ..
        } = &mut levels[li];
        let Some(e) = entities.get_mut(eid) else { return };
        // The `&mut` borrow of `e.data` below blocks passing `e` itself to
        // `sync_mob_body`, so the volatile scalar fields are copied first.
        let live = LiveEntitySync {
            eid: e.eid,
            tick_count: e.tick_count(),
            on_ground: e.on_ground,
            y_rot: e.y_rot,
            x_rot: e.x_rot,
            remaining_fire_ticks: e.remaining_fire_ticks,
            vel: e.vel,
            no_gravity: e.no_gravity,
            is_passenger: e.vehicle.is_some(),
        };
        // `Mob.getRandom()` — the mob's own `Entity.random` stream for this
        // tick's goal/control/sensor draws (`Entity`).
        let mut ai_rng = MobRng(&mut e.random);
        let EntData::Mob(mob) = &mut e.data else { return };
        mob.ai.state.warden_anger = warden_anger;
        mob.ai.state.fox = fox_view;

        let (w, h) = mob.dims();
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);

        // Swap the persistent body into the scratch slot (`mem::swap`, no
        // copy) and refresh the volatile fields from the live entity + world.
        let MobAiScratch {
            state,
            actions,
            snapshot,
            vehicles,
            llama_caravan,
            ally,
            query,
            ..
        } = mob_ai;
        std::mem::swap(state, &mut mob.ai.state);
        sync_mob_body(
            state,
            world,
            &live,
            mob,
            feet,
            w,
            h,
            rain,
            difficulty_effective,
            difficulty_of(config),
            raid_snap,
        );
        // The species snapshot the goals read (`PathMob.species`), from the persisted variant.
        bee::fill_species(state, mob, world_ticks.game_time());
        pets::fill_tamable(state, mob, live.is_passenger);
        cat::fill_species(state, mob);
        misc::fill_panda(state, mob);
        state.dolphin_got_fish = matches!(&mob.variant, MobVariant::Dolphin { got_fish: true, .. });
        state.persistent_anger_target = neutral::persistent_target(mob);
        state.persistent_anger_all = neutral::anger_at_all_players(
            mob,
            world_ticks.game_time(),
            beichen_world::gamerules::get_bool(gamerules, beichen_world::gamerules::rules::UNIVERSAL_ANGER),
        );
        // `Entity.isLeashed()` for the goals that gate on it (`LandOnOwnersShoulderGoal`).
        state.is_leashed = mob.leash.as_ref().is_some_and(|l| l.holder.is_some());
        state.leashed_to_knot = matches!(
            mob.leash.as_ref().and_then(|l| l.holder.as_ref()),
            Some(beichen_player::entity::leash::LeashHolder::Knot(_))
        );
        // `TemptingSensor`'s `!body.hasPassenger(player)` and the happy ghast's
        // still-timeout / harness reads (`HappyGhast`).
        state.passenger_ids.clear();
        state.passenger_ids.extend_from_slice(&e.passengers);
        state.stays_still = happy_ghast::is_on_still_timeout(mob);
        state.has_body_armour = !mob.living.equipment[beichen_player::entity::living::SLOT_BODY].is_empty();
        // `IronGolem.isPlayerCreated()` (`IronGolem`), the
        // `canAttack` gate.
        state.player_created =
            matches!(mob.variant, MobVariant::IronGolem { player_created: true, .. });
        // `Monster.aiStep` → `Raider.updateNoActionTime`
        // (`Raider`): `noActionTime += 2` before `serverAiStep`'s
        // own `++` (`Mob`).
        if crate::raids::raider(mob).is_some() {
            state.no_action_time += 2;
        }
        let home_pois: &[BlockPos] = villager_home_section
            .or(raid_snap.home_section)
            .and_then(|key| raid_home_cache.get(&key))
            .map(|(list, _)| list.as_slice())
            .unwrap_or(&[]);

        let (trading_player, display_offers) = villagers::trade_view(mob, eid, players);
        let view = LevelMobWorld {
            level_id,
            world: &*world,
            players,
            mobs: &snapshot[..],
            vehicles: &vehicles[..],
            llama_caravan: &*llama_caravan,
            ally: &*ally,
            mob_eid: eid,
            mob_type: mob.type_id(),
            query: &*query,
            difficulty: difficulty_of(config),
            scoreboard,
            pvp: beichen_world::gamerules::get_bool(gamerules, beichen_world::gamerules::rules::PVP),
            game_time: world_ticks.game_time(),
            mob_griefing: beichen_world::gamerules::get_bool(
                gamerules,
                beichen_world::gamerules::rules::MOB_GRIEFING,
            ),
            universal_anger: beichen_world::gamerules::get_bool(
                gamerules,
                beichen_world::gamerules::rules::UNIVERSAL_ANGER,
            ),
            rng: mc_ai::SimpleRng::new(*tick_count ^ ((eid as u64) << 32)),
            raids: raids.as_ref(),
            home_pois: home_pois,
            village_sections: &village_view.0,
            occupied_pois: &village_view.1,
            villager_reputation: &village_view.2,
            golem_wanters: &village_view.3,
            door_walkers: &door_walkers,
            scheduled_activity: scheduled,
            trading_player,
            display_offers,
            dimension: &*dimension,
            raining: rain,
            knobs: level_knobs,
            server_lagging,
        };

        // `Mob.serverAiStep` (`Mob`).
        mob.ai.server_ai_step(state, &view, &mut ai_rng, actions);
        // Brain mobs: `AbstractPiglin.getTarget` / `Hoglin.getTarget` read
        // the brain's `ATTACK_TARGET` (`getTargetFromBrain`); mirror it onto
        // the shared body so the goal-era readers (activation range,
        // `store_mob_entity_ref`, despawn) see the live target.
        if let Some(brain) = &mob.ai.brain {
            state.target = brain
                .get_entity(mc_ai::MemoryModuleType::AttackTarget)
                .and_then(|id| view.entity_ref(id));
        }
        // `LivingEntity.tick`'s use-item countdown: `useItemRemaining--` each
        // tick → `getTicksUsingItem()` grows 1/tick while using
        // (`LivingEntity`). The port models the elapsed side
        // directly, so it increments here — `RangedBowAttackGoal` releases at
        // `pull_time >= 20` (`RangedBowAttackGoal`).
        if state.is_using_item {
            state.use_item_ticks += 1;
            // `LivingEntity.updateUsingItem`'s completion
            // (`LivingEntity`): once the use reaches the item's
            // duration (`getUseItemRemainingTicks() == 0`), the stack finishes
            // using. The mob half is `ItemStack.finishUsingItem` →
            // `Consumable.onConsume` with `LivingEntity.handleExtraItemsCreatedOnUse`
            // being a no-op (`LivingEntity`), so a
            // `use_remainder` (the potion's empty bottle) replaces the emptied
            // hand slot. Queued as an action because the server owns the
            // effects and the equipment broadcast; the goal's own `stop`
            // (`UseItemGoal`) runs right after and empties the slot
            // like vanilla's `setItemSlot(MAINHAND, EMPTY)`.
            let duration =
                health::use_duration_ticks(&ItemStack {
                    item: state.use_item,
                    count: 1,
                    patch: Default::default(),
                });
            if duration > 0 && state.use_item_ticks >= duration {
                state.is_using_item = false;
                state.use_item_ticks = 0;
                actions.push(AiAction::FinishUsingItem(state.use_item_hand));
            }
        }

        // Control output → the live entity, then the body goes back.
        e.y_rot = state.y_rot;
        e.x_rot = state.x_rot;
        if state.delta_movement != Vec3::ZERO {
            // `Entity.setDeltaMovement` (LeapAtTargetGoal / RemoveBlockGoal).
            e.vel = state.delta_movement;
            state.delta_movement = Vec3::ZERO;
        }
        mob.no_action_time = state.no_action_time;
        // --- M5 family write-back: the goals own these mirrors
        // (`SpellcasterIllager.spellCastingTickCount`, the patrol fields,
        // `Vindicator.isJohnny`, the vex's bound origin, `Evoker.wololoTarget`)
        // — the synched ones (`current_spell`, `vex_charging`) go through their
        // `AiAction`s instead so the metadata diff fires.
        let (spell_ticks, patrolling, patrol_leader, patrol_target, johnny_flag, vex_bound, wololo) = (
            state.spell_casting_tick_count,
            state.patrolling,
            state.patrol_leader,
            state.patrol_target,
            state.johnny,
            state.vex_bound_origin,
            state.wololo_target_id,
        );
        let squid_vector = state.squid_movement_vector;
        let (pufferfish_inflate, pufferfish_deflate) =
            (state.pufferfish_inflate_counter, state.pufferfish_deflate_timer);
        match &mut mob.variant {
            MobVariant::Evoker { spell_casting_tick_count, raider, .. }
            | MobVariant::Illusioner { spell_casting_tick_count, raider, .. } => {
                *spell_casting_tick_count = spell_ticks;
                raider.patrolling = patrolling;
                raider.patrol_leader = patrol_leader;
                raider.patrol_target = patrol_target;
            }
            MobVariant::Vindicator { johnny, raider } => {
                *johnny = johnny_flag;
                raider.patrolling = patrolling;
                raider.patrol_leader = patrol_leader;
                raider.patrol_target = patrol_target;
            }
            MobVariant::Pillager { raider, .. } => {
                raider.patrolling = patrolling;
                raider.patrol_leader = patrol_leader;
                raider.patrol_target = patrol_target;
            }
            MobVariant::Vex { bound_origin, .. } => {
                *bound_origin = vex_bound;
            }
            // `Squid.movementVector` (`Squid`), written by the squid goals.
            MobVariant::Squid { motion, .. } | MobVariant::GlowSquid { motion, .. } => {
                motion.movement_vector = squid_vector;
            }
            // `Pufferfish.inflateCounter`/`deflateTimer` (`Pufferfish`), set by `PufferfishPuffGoal`.
            MobVariant::Pufferfish { inflate_counter, deflate_timer, .. } => {
                *inflate_counter = pufferfish_inflate;
                *deflate_timer = pufferfish_deflate;
            }
            _ => {}
        }
        let _ = wololo;
        // `Entity.setNoGravity` writes entity DATA (`Entity`),
        // so whatever the move control decided this tick PERSISTS: a
        // `FlyingMoveControl` with `hoversInPlace = true` never clears it while
        // idle (`FlyingMoveControl`), which is how an idle bee or
        // allay hovers instead of dropping.
        let no_gravity_now = state.no_gravity;
        std::mem::swap(state, &mut mob.ai.state);
        e.no_gravity = no_gravity_now;

        // `customServerAiStep` (`Mob`) — per-type extras. Vanilla
        // runs them between `navigation.tick` and the control ticks; the
        // mc-ai runtime ticks the controls inside `server_ai_step`, so the
        // extras (anger bookkeeping, alerting) run one step later here — they
        // only append actions, so the observable order is unchanged.
        match mob.type_name() {
            "minecraft:zombified_piglin" => {
                zombie::custom_server_ai_step(mob, actions, world_ticks.game_time(), &mut ai_rng)
            }
            "minecraft:cow"
            | "minecraft:mooshroom"
            | "minecraft:pig"
            | "minecraft:sheep"
            | "minecraft:chicken"
            | "minecraft:rabbit" => farm::custom_server_ai_step(
                mob,
                actions,
                world_ticks.game_time(),
                &mut ai_rng,
                difficulty_effective,
            ),
            "minecraft:wolf"
            | "minecraft:cat"
            | "minecraft:ocelot"
            | "minecraft:fox"
            | "minecraft:parrot" => pets::custom_server_ai_step(mob, actions, &mut ai_rng),
            "minecraft:bat" => {
                let feet_now = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
                let player_near_4 = query
                    .find_player(
                        (feet_now.x - 4.0, feet_now.z - 4.0),
                        (feet_now.x + 4.0, feet_now.z + 4.0),
                        |pid, px, pz| {
                            let p = players.get(&pid)?;
                            if p.dead {
                                return None;
                            }
                            let dx = px - feet_now.x;
                            let dy = p.pos.y - feet_now.y;
                            let dz = pz - feet_now.z;
                            (dx * dx + dy * dy + dz * dz <= 16.0).then_some(())
                        },
                    )
                    .is_some();
                let outcome = misc::bat_custom_server_ai_step(
                    mob,
                    feet_now,
                    &mut e.vel,
                    &mut e.y_rot,
                    e.on_ground,
                    |p| world.block_state(p),
                    world.range.min_y,
                    world.range.max_y(),
                    player_near_4,
                    &mut ai_rng,
                );
                if let Some(resting) = outcome.meta_resting {
                    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                        16,
                        mc_protocol::metadata::EntityDataValue::Byte(i8::from(resting)),
                    ));
                }
                if outcome.takeoff_event && !e.silent {
                    bat_takeoff_event = Some((
                        level_id,
                        BlockPos::new(
                            feet_now.x.floor() as i32,
                            feet_now.y.floor() as i32,
                            feet_now.z.floor() as i32,
                        ),
                    ));
                }
            }
            "minecraft:axolotl"
            | "minecraft:armadillo"
            | "minecraft:turtle"
            | "minecraft:polar_bear"
            | "minecraft:panda" => misc::custom_server_ai_step(mob, actions, &mut ai_rng),
            "minecraft:squid"
            | "minecraft:glow_squid"
            | "minecraft:dolphin"
            | "minecraft:cod"
            | "minecraft:salmon"
            | "minecraft:tropical_fish"
            | "minecraft:pufferfish" => water::custom_server_ai_step(mob, actions, &mut ai_rng),
            "minecraft:blaze" => nether::custom_server_ai_step(mob, &mut e.vel, &mut ai_rng),
            // `Piglin.customServerAiStep` / `PiglinBrute.customServerAiStep`
            // (`Piglin`, `PiglinBrute`) and
            // `Hoglin.customServerAiStep` / `Zoglin.customServerAiStep`.
            "minecraft:piglin" | "minecraft:piglin_brute" => {
                piglin::custom_server_ai_step(mob, actions, zombify, world_ticks.game_time(), &mut ai_rng)
            }
            "minecraft:hoglin" | "minecraft:zoglin" => {
                hoglin::custom_server_ai_step(mob, actions, zombify, world_ticks.game_time(), &mut ai_rng)
            }
            // `SpellcasterIllager.customServerAiStep` — the spell
            // countdown (after the goals, vanilla order).
            "minecraft:evoker" | "minecraft:illusioner" => illager::custom_server_ai_step(mob),
            // `IronGolem.aiStep`'s counter countdowns (`IronGolem`).
            "minecraft:iron_golem" => golem::custom_server_ai_step(mob),
            // `SulfurCube.customServerAiStep` (`SulfurCube`) —
            // the `pickupTimer` countdown.
            "minecraft:sulfur_cube" => sulfur_cube::custom_server_ai_step(mob),
            _ => {}
        }

        std::mem::take(actions)
    };
    if let Some((lvl, bp)) = bat_takeoff_event {
        entities::broadcast_level_event(server, lvl, 1025, bp, 0);
    }

    // `RunAroundLikeCrazyGoal.canUse`/`tick`
    // (`RunAroundLikeCrazyGoal`) — the mounted-untamed
    // taming roll for the equine family. The goal runtime cannot
    // read the variant's tame/temper state through `PathMob`, so
    // the roll runs here against the live `MobData` (the split
    // borrows have ended at the block above).
    horse::taming_step_for(server, eid);

    // `SkeletonTrapGoal` and the `SkeletonHorse.aiStep` trap decay (`SkeletonHorse`).
    skeleton_trap::trap_step(server, eid);

    // `Vindicator.customServerAiStep` (`Vindicator`) — the
    // `level.isRaided(blockPosition())` door flag. Vanilla runs it between
    // `navigation.tick` and the control ticks; the port runs it after the
    // step's drain because it needs `&mut Server` (the raids state) and the
    // flag is only read by the NEXT tick's path computation, so the
    // observable order is unchanged.
    if server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:vindicator"))
    {
        illager::can_open_doors_step(server, eid);
    }

    // `LivingEntity.updateUsingItem` → `ItemStack.onUseTick` for a mob that
    // holds a spear (`KineticWeapon.damageEntities`): the AI step has armed or
    // advanced the use.
    beichen_combat::spear::mob_charge_tick(server, eid);

    // Drain the deferred actions (`Mob.setTarget`, `doHurtTarget`, ranged
    // attacks, door/block writes, swings, alerts).
    if !drained.is_empty() {
        apply_ai_actions(server, eid, &drained);
        drained.clear();
    }
    server.mob_ai_mut().actions = drained;
}

/// `Entity.inactiveTick()` for an inactive store mob
/// (`0005-Entity-Activation-Range-2.0.patch`'s `ServerLevel.tickNonPassenger`
/// `else { entity.inactiveTick(); }` arm). The whole vanilla tick —
/// `Entity.baseTick` (fire/air/contact), `LivingEntity.baseTick` (effect and
/// hurt timers, `tickDeath`), `aiStep`, `travel` — is skipped; what remains
/// is the per-class `inactiveTick` chain:
///
/// * `Entity.inactiveTick()` — empty;
/// * `LivingEntity.inactiveTick()` — `++noActionTime`;
/// * `Mob.inactiveTick()` — `goalSelector`/`targetSelector.inactiveTick()`
///   (1-in-3 cadence, full selector pass) for an aware mob;
/// * `AgeableMob.inactiveTick()` — the age counter still advances;
/// * `Villager.inactiveTick()` — the unhappy counter, the optional
///   `customServerAiStep(level, true)` and the gossip decay.
pub(crate) fn mob_inactive_step(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let (is_mob, ageable, villager, no_ai) = {
        let Some(e) = server.entity_of(eid) else { return };
        match &e.data {
            EntData::Mob(mob) => (
                true,
                mob.is_ageable(),
                mob.type_name() == "minecraft:villager",
                mob.no_ai,
            ),
            _ => (false, false, false, false),
        }
    };
    if !is_mob {
        // Non-mob entities are not EAR-gated in the port yet (see the
        // port-deviations note) — they keep their full tick.
        return;
    }
    // `Entity.tickCount++` already ran on the entry path of [`tick_mob`]
    // (`ServerLevel.tickNonPassenger`, `ServerLevel`), ahead of the
    // active/inactive split — it is not repeated here.
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            // `LivingEntity.inactiveTick` → `++this.noActionTime`
            // (`0005-Entity-Activation-Range-2.0.patch`, `LivingEntity`).
            mob.no_action_time += 1;
        }
    }
    // `AgeableMob.inactiveTick` (`AgeableMob` hunk: `setAge(++age)` for
    // a can-age-up baby, `setAge(--age)` for an adult).
    if ageable {
        ageable_tick_inactive(server, eid);
    }
    // `Mob.inactiveTick` — `if (!this.aware) return;` (the port's `no_ai`
    // stands in for `aware`; vanilla `Mob.setAware` is the CraftBukkit
    // nerfed-mob flag, never set without a plugin).
    if no_ai {
        return;
    }
    if villager {
        // `Villager.inactiveTick`'s `customServerAiStep(level, true)` — the
        // unhappy counter and `maybeDecayGossip`, plus the brain tick only
        // when `tick-inactive-villagers` is on. The goal selectors still
        // run through the shared inactive goal step below.
        let tick_brain = server.level_knobs(level).spigot.entity_activation_range.tick_inactive_villagers;
        villagers::inactive_tick(server, eid, tick_brain);
    }
    mob_inactive_goal_step(server, eid);
}

/// The goal-selector half of `Mob.inactiveTick` — `goalSelector` and
/// `targetSelector` `inactiveTick()` (1-in-3 cadence, full selector pass),
/// with the same body sync / action drain the active `serverAiStep` uses so
/// the goal mutations (targets, door writes, swings) still land.
pub(crate) fn mob_inactive_goal_step(server: &mut beichen_state::ServerState, eid: i32) {
    // Paper advances both selectors independently and does no other goal work
    // between their 1-in-3 passes (0003-Entity-Activation-Range-2.0.patch).
    // In particular, do not build the world/body view on the two skipped ticks.
    let pass = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        // Preserve the existing raider idle-time bookkeeping even on skipped
        // selector ticks; it does not require a body/world snapshot.
        if crate::raids::raider(mob).is_some() {
            mob.no_action_time += 2;
        }
        SelectorPass::Inactive { goals: mob.ai.goals.inactive_tick(), targets: mob.ai.targets.inactive_tick() }
    };
    if let SelectorPass::Inactive { goals: false, targets: false } = pass {
        return;
    }
    selector_step(server, eid, pass);
}

/// Probe hook (`parity-probe mob_combat`, the `stare` op): one pass of the target selector alone, on
/// `Mob.serverAiStep`'s cadence (`Mob`) for the mob id `cadence_id` (vanilla reads `getId()`, so the oracle's
/// id is passed). The goal pass does not run, so the mob does not move.
pub fn targets_probe_tick(server: &mut beichen_state::ServerState, eid: i32, cadence_id: i32) {
    selector_step(server, eid, SelectorPass::TargetsCadence { cadence_id });
}

/// Which selector pass the shared body runs: the 1-in-3 inactive cadence (`GoalSelector.inactiveTick`) or the target
/// selector alone on the active cadence (the probe).
#[derive(Clone, Copy)]
pub(crate) enum SelectorPass {
    Inactive { goals: bool, targets: bool },
    TargetsCadence { cadence_id: i32 },
}

/// The world view, body sync, selector pass and action drain shared by the inactive and probe passes.
pub(crate) fn selector_step(server: &mut beichen_state::ServerState, eid: i32, pass: SelectorPass) {
    let level_id = server.entity_level(eid);
    ensure_mob_snapshot(server, level_id);
    let rain = server.core().weather_rain;
    let raid_snap = crate::raids::snapshot(server, eid);
    let scheduled = villagers::scheduled_activity(server, eid);
    let villager_home_section = villagers::ensure_home_section(server, eid);
    let li = level_id.0 as usize;
    let mut drained: Vec<AiAction> = {
        let (core, worlds, players_dom, _) = server.state_split_mut();
        let beichen_state::domains::WorldSet { levels, mob_ai, .. } = worlds;
        let mob_ai = mob_ai.get_mut::<MobAiScratch>().expect("MobAiScratch");
        let players = &players_dom.players;
        let scoreboard = &players_dom.scoreboard;
        let gamerules = &core.gamerules;
        let config = &core.config;
        let tick_count = &core.tick_count;
        let level_knobs = beichen_state::level::knobs_of_level(&core.level_knobs, &core.knobs, level_id);
        let server_lagging = core.stats.tps < 19.0;
        let Level {
            world,
            entities,
            world_ticks,
            raids,
            home_pois: raid_home_cache,
            dimension,
            ..
        } = &mut levels[li];
        let Some(e) = entities.get_mut(eid) else { return };
        let live = LiveEntitySync {
            eid: e.eid,
            tick_count: e.tick_count(),
            on_ground: e.on_ground,
            y_rot: e.y_rot,
            x_rot: e.x_rot,
            remaining_fire_ticks: e.remaining_fire_ticks,
            vel: e.vel,
            no_gravity: e.no_gravity,
            is_passenger: e.vehicle.is_some(),
        };
        // `Mob.getRandom()` — the mob's own `Entity.random` stream (same as
        // the active `serverAiStep` path).
        let mut ai_rng = MobRng(&mut e.random);
        let EntData::Mob(mob) = &mut e.data else { return };
        let (w, h) = mob.dims();
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
        let MobAiScratch {
            state,
            actions,
            snapshot,
            vehicles,
            llama_caravan,
            ally,
            query,
            ..
        } = mob_ai;
        std::mem::swap(state, &mut mob.ai.state);
        sync_mob_body(state, world, &live, mob, feet, w, h, rain, 0.0, difficulty_of(config), raid_snap);
        // The species snapshot the goals read (`PathMob.species`), from the persisted variant.
        bee::fill_species(state, mob, world_ticks.game_time());
        pets::fill_tamable(state, mob, live.is_passenger);
        cat::fill_species(state, mob);
        misc::fill_panda(state, mob);
        state.dolphin_got_fish = matches!(&mob.variant, MobVariant::Dolphin { got_fish: true, .. });
        state.persistent_anger_target = neutral::persistent_target(mob);
        state.persistent_anger_all = neutral::anger_at_all_players(
            mob,
            world_ticks.game_time(),
            beichen_world::gamerules::get_bool(gamerules, beichen_world::gamerules::rules::UNIVERSAL_ANGER),
        );
        // `Entity.isLeashed()` for the goals that gate on it (`LandOnOwnersShoulderGoal`).
        state.is_leashed = mob.leash.as_ref().is_some_and(|l| l.holder.is_some());
        state.leashed_to_knot = matches!(
            mob.leash.as_ref().and_then(|l| l.holder.as_ref()),
            Some(beichen_player::entity::leash::LeashHolder::Knot(_))
        );
        state.passenger_ids.clear();
        state.passenger_ids.extend_from_slice(&e.passengers);
        state.stays_still = happy_ghast::is_on_still_timeout(mob);
        state.has_body_armour = !mob.living.equipment[beichen_player::entity::living::SLOT_BODY].is_empty();
        state.player_created =
            matches!(mob.variant, MobVariant::IronGolem { player_created: true, .. });
        let home_pois: &[BlockPos] = villager_home_section
            .or(raid_snap.home_section)
            .and_then(|key| raid_home_cache.get(&key))
            .map(|(list, _)| list.as_slice())
            .unwrap_or(&[]);
        let (trading_player, display_offers) = villagers::trade_view(mob, eid, players);
        // This path (an inactive mob running its brain) leaves the golem
        // village hooks inert: the maps are empty, so `sectionsToVillage` is
        // "no village" and no POI is in reach. The active path fills them.
        let no_village: std::collections::HashMap<(i32, i32, i32), i32> =
            std::collections::HashMap::new();
        let no_pois: std::collections::HashMap<(i32, i32, i32), Vec<BlockPos>> =
            std::collections::HashMap::new();
        let no_reputation: std::collections::HashMap<(i32, i32), i32> =
            std::collections::HashMap::new();
        let no_wanters: std::collections::HashSet<i32> = std::collections::HashSet::new();
        // The inactive path has no `Server` borrow to scan the level's brains with (the
        // `DOORS_TO_CLOSE` other-mob check then sees no walkers).
        let no_walkers: std::collections::HashMap<i32, (Option<BlockPos>, BlockPos)> =
            std::collections::HashMap::new();
        let view = LevelMobWorld {
            level_id,
            world: &*world,
            players,
            mobs: &snapshot[..],
            vehicles: &vehicles[..],
            llama_caravan: &*llama_caravan,
            ally: &*ally,
            mob_eid: eid,
            mob_type: mob.type_id(),
            query: &*query,
            difficulty: difficulty_of(config),
            scoreboard,
            pvp: beichen_world::gamerules::get_bool(gamerules, beichen_world::gamerules::rules::PVP),
            game_time: world_ticks.game_time(),
            mob_griefing: beichen_world::gamerules::get_bool(
                gamerules,
                beichen_world::gamerules::rules::MOB_GRIEFING,
            ),
            universal_anger: beichen_world::gamerules::get_bool(
                gamerules,
                beichen_world::gamerules::rules::UNIVERSAL_ANGER,
            ),
            rng: mc_ai::SimpleRng::new(*tick_count ^ ((eid as u64) << 32)),
            raids: raids.as_ref(),
            home_pois: home_pois,
            village_sections: &no_village,
            occupied_pois: &no_pois,
            villager_reputation: &no_reputation,
            golem_wanters: &no_wanters,
            door_walkers: &no_walkers,
            scheduled_activity: scheduled,
            trading_player,
            display_offers,
            dimension: &*dimension,
            raining: rain,
            knobs: level_knobs,
            server_lagging,
        };
        // Only the selectors whose own cadence fired run a full tick.
        {
            let mut ctx = GoalCtx {
                mob: state,
                world: &view,
                nav: &mut mob.ai.navigation,
                controls: &mut mob.ai.controls,
                actions,
                random: &mut ai_rng,
                sensing: None,
            };
            match pass {
                SelectorPass::Inactive { goals, targets } => {
                    if goals {
                        mob.ai.goals.tick(&mut ctx);
                    }
                    if targets {
                        mob.ai.targets.tick(&mut ctx);
                    }
                }
                SelectorPass::TargetsCadence { cadence_id } => {
                    let tick_count = ctx.mob.tick_count;
                    mob.ai.targets.server_ai_step(tick_count, cadence_id, &mut ctx);
                }
            }
        }
        // Mirror the brain's `ATTACK_TARGET` the same way the active step
        // does (`AbstractPiglin.getTarget`/`Hoglin.getTarget` read it).
        if let Some(brain) = &mob.ai.brain {
            state.target = brain
                .get_entity(mc_ai::MemoryModuleType::AttackTarget)
                .and_then(|id| view.entity_ref(id));
        }
        // Control output → the live entity, then the body goes back (the
        // same tail `mob_ai_step` runs; goals on the inactive cadence can
        // still set rotation and a leap delta).
        e.y_rot = state.y_rot;
        e.x_rot = state.x_rot;
        if state.delta_movement != Vec3::ZERO {
            e.vel = state.delta_movement;
            state.delta_movement = Vec3::ZERO;
        }
        mob.no_action_time = state.no_action_time;
        let squid_vector = state.squid_movement_vector;
        let pufferfish_inflate = state.pufferfish_inflate_counter;
        let pufferfish_deflate = state.pufferfish_deflate_timer;
        let (spell_ticks, patrolling, patrol_leader, patrol_target, johnny_flag, vex_bound) = (
            state.spell_casting_tick_count,
            state.patrolling,
            state.patrol_leader,
            state.patrol_target,
            state.johnny,
            state.vex_bound_origin,
        );
        match &mut mob.variant {
            MobVariant::Evoker { spell_casting_tick_count, raider, .. }
            | MobVariant::Illusioner { spell_casting_tick_count, raider, .. } => {
                *spell_casting_tick_count = spell_ticks;
                raider.patrolling = patrolling;
                raider.patrol_leader = patrol_leader;
                raider.patrol_target = patrol_target;
            }
            MobVariant::Vindicator { johnny, raider } => {
                *johnny = johnny_flag;
                raider.patrolling = patrolling;
                raider.patrol_leader = patrol_leader;
                raider.patrol_target = patrol_target;
            }
            MobVariant::Pillager { raider, .. } => {
                raider.patrolling = patrolling;
                raider.patrol_leader = patrol_leader;
                raider.patrol_target = patrol_target;
            }
            MobVariant::Vex { bound_origin, .. } => {
                *bound_origin = vex_bound;
            }
            // `Squid.movementVector` (`Squid`), written by the squid goals.
            MobVariant::Squid { motion, .. } | MobVariant::GlowSquid { motion, .. } => {
                motion.movement_vector = squid_vector;
            }
            // `Pufferfish.inflateCounter`/`deflateTimer` (`Pufferfish`), set by `PufferfishPuffGoal`.
            MobVariant::Pufferfish { inflate_counter, deflate_timer, .. } => {
                *inflate_counter = pufferfish_inflate;
                *deflate_timer = pufferfish_deflate;
            }
            _ => {}
        }
        std::mem::swap(state, &mut mob.ai.state);
        std::mem::take(actions)
    };
    if !drained.is_empty() {
        apply_ai_actions(server, eid, &drained);
        drained.clear();
    }
    server.mob_ai_mut().actions = drained;
}

