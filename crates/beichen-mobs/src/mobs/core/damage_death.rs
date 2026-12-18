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
// damage / death
// ---------------------------------------------------------------------------

/// `LivingEntity.hurtServer` (`LivingEntity`) for a store mob.
/// Returns the vanilla `hurtServer` boolean.
pub fn hurt_mob(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    amount: f32,
    attacker: Option<i32>,
) -> bool {
    hurt_mob_dealt(server, eid, source, amount, attacker).is_some()
}

/// A landed hit carries the health damage after mitigation
/// (`LivingEntity`).
pub fn hurt_mob_dealt(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    amount: f32,
    attacker: Option<i32>,
) -> Option<f32> {
    if !server.core().features.contains(Feature::Mobs) {
        return None;
    }
    // `Guardian.hurtServer` (`Guardian`): the thorns retaliation runs before
    // `super.hurtServer`, so it fires even when the guardian's own hurt is later refused.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Guardian { .. } | MobVariant::ElderGuardian { .. })
    ) {
        guardian::hurt_by_guardian_thorns(server, eid, source, attacker);
    }
    // `SulfurCube.hurtServer`'s override (`SulfurCube`) runs before
    // `LivingEntity.hurtServer`: priming, then the block-immune absorb.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if m.type_name() == "minecraft:sulfur_cube"
    ) {
        if let Some(absorbed) = sulfur_cube::hurt_override(server, eid, source, amount, attacker) {
            return absorbed.then_some(0.0);
        }
    }
    // `WitherBoss.hurtServer` immunities (`WitherBoss`).
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Wither { .. })
    ) {
        if !wither::hurt_immunity(server, eid, source) {
            return None;
        }
        // `destroyBlocksTick <= 0 → 20` and `idleHeadUpdates += 3`.
        wither::on_hurt(server, eid);
    }
    // `Creaking.hurtServer`'s heart-bound absorption (`Creaking`):
    // the hit reports as landed but health never drops while the heart
    // protects the creaking.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Creaking { .. })
    ) && creaking::heart_absorb(server, eid, source)
    {
        return Some(0.0);
    }
    // `Axolotl.hurtServer`'s play-dead roll (`Axolotl`) — the
    // override runs the roll, then `super.hurtServer`.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Axolotl { .. })
    ) {
        let in_water = server
            .entity_of(eid)
            .map(|e| match &e.data {
                EntData::Mob(m) => m.ai.state.in_water,
                _ => false,
            })
            .unwrap_or(false);
        let from_entity = source.causing.is_some() || source.direct.is_some();
        axolotl::hurt_roll(server, eid, amount, from_entity, in_water);
    }
    // `Warden.isInvulnerableTo` (`Warden`): a digging or
    // emerging warden takes nothing but `#bypasses_invulnerability` damage.
    if warden::is_digging_or_emerging(server, eid) && !source.is("bypasses_invulnerability") {
        return None;
    }
    // `Shulker.hurtServer`'s closed gate (`Shulker`): a closed shulker (raw peek 0) takes nothing from
    // an `AbstractArrow` (arrow, spectral arrow, trident) and `hurtServer` returns false before any damage.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Shulker { .. })
    ) {
        let direct = source.direct.as_ref().and_then(|d| d.entity_type_name).unwrap_or("");
        let is_arrow = matches!(direct, "minecraft:arrow" | "minecraft:spectral_arrow" | "minecraft:trident");
        if shulker::refuses_damage(server, eid, is_arrow) {
            return None;
        }
    }
    // `Enderman.hurtServer` (`Enderman`, 26.3) — the whole
    // override runs BEFORE the shared pipeline:
    // * a `#is_projectile` hit is cancelled outright (the enderman teleports
    //   instead, `repeatedlyTryToTeleport`), so a bow shot never lands;
    // * a thrown potion takes damage only when its contents are in
    //   `#hurts_water_sensitive_entities` (`hurtWithCleanWater`),
    //   and the teleports run either way;
    // * anything else falls through, and `super.hurtServer`'s
    //   `!(causing instanceof LivingEntity)` 90% teleport is the tail hook
    //   (`enderman::on_hurt`).
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Enderman { .. })
    ) {
        if source.is("is_projectile") {
            enderman::on_hurt(server, eid, true, false);
            return None;
        }
        if is_thrown_potion_source(source) {
            let hurts = potion_hurts_water_sensitive_entities(server, source);
            if !enderman::on_potion_hurt(server, eid, hurts) {
                return None;
            }
            // The potion is in the tag: `super.hurtServer` runs with this
            // damage, so the shared pipeline continues below.
        }
    }
    // --- victim snapshot the pipeline reads --------------------------------
    let (pos, yaw, feet_y, fire_resistance, resistance_amplifier, armor, toughness,
        knockback_resistance, dead, damage_cooldown, last_hurt, absorption, helmet_present,
        is_witch, equipment, entity_type_name) = {
        let e = server.entity_of(eid)?;
        let EntData::Mob(mob) = &e.data else { return None };
        let (_, h) = mob.dims();
        let entity_type_name = mob.type_name().to_string();
        (
            e.pos,
            e.y_rot,
            e.pos.y - h as f64 / 2.0,
            mob.living
                .effects
                .contains_key(&health::effect_id("minecraft:fire_resistance")),
            mob.living
                .effects
                .get(&health::effect_id("minecraft:resistance"))
                .map(|i| i.amplifier),
            mob.living.attributes.value_now("armor") as f32,
            mob.living.attributes.value_now("armor_toughness") as f32,
            mob.living.attributes.value_now("knockback_resistance"),
            mob.living.dead || mob.living.is_dead_or_dying(),
            mob.living.damage_cooldown_time,
            mob.living.last_hurt,
            mob.living.absorption,
            !mob.living.equipment[beichen_player::entity::living::SLOT_HEAD].is_empty(),
            mob.type_name() == "minecraft:witch",
            mob.living.equipment.clone(),
            entity_type_name,
        )
    };
    // `Wolf.canArmorAbsorb` (`Wolf`): the body armour takes this hit in
    // `Wolf.actuallyHurt` (`Wolf`) instead of `LivingEntity.actuallyHurt`.
    let wolf_absorbs = server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if pets::can_armor_absorb(m, source)));
    // `Ghast.hurtServer`/`Ghast.isInvulnerableTo` (`Ghast`):
    // a reflected `LargeFireball` (its direct entity is the fireball and
    // the causing entity is a player) skips `isInvulnerableTo` — fire
    // immunity included — and always deals 1000.
    let reflected_fireball = server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Ghast { .. }))
    }) && source
        .direct
        .as_ref()
        .is_some_and(|d| d.entity_type_name == Some("minecraft:fireball"))
        && source.causing.as_ref().is_some_and(|c| c.is_player);
    let mut amount = if reflected_fireball { 1000.0 } else { amount };
    // `Armadillo.hurtServer` (`Armadillo`): while balled up the
    // damage becomes `(damage - 1) / 2` — the override runs before the shared
    // `LivingEntity.hurtServer` body.
    if !reflected_fireball {
        if let Some(EntData::Mob(m)) = server.entity_of(eid).map(|e| &e.data) {
            if let MobVariant::Armadillo { state, .. } = m.variant {
                amount = armadillo::scared_damage(state, amount);
            }
        }
    }
    // `Entity.isInvulnerableToBase` (`Entity`): `source.is(IS_FIRE) &&
    // fireImmune()` — a fire-immune type refuses all fire damage outright.
    if !reflected_fireball
        && source.is("is_fire")
        && server
            .entity_of(eid)
            .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if entities::mob_fire_immune(m.type_name())))
    {
        return None;
    }
    let mut source = source.clone();
    if let Some(att) = attacker {
        if server.players().players.contains_key(&att) {
            source.causing_is_player = true;
        }
    }

    // --- armor pieces with their component compounds -----------------------
    let guard: Vec<mc_nbt::Compound> = [
        beichen_player::entity::living::SLOT_MAINHAND,
        beichen_player::entity::living::SLOT_OFFHAND,
        beichen_player::entity::living::SLOT_FEET,
        beichen_player::entity::living::SLOT_LEGS,
        beichen_player::entity::living::SLOT_CHEST,
        beichen_player::entity::living::SLOT_HEAD,
        beichen_player::entity::living::SLOT_BODY,
    ]
    .iter()
    .map(|&i| health::stack_components(&server.core().enchantments, &equipment[i]))
    .collect();
    let mut armor_pieces = [
        ArmorPiece::empty(mc_rules::attributes::EquipmentSlot::Mainhand),
        ArmorPiece::empty(mc_rules::attributes::EquipmentSlot::Offhand),
        ArmorPiece::empty(mc_rules::attributes::EquipmentSlot::Feet),
        ArmorPiece::empty(mc_rules::attributes::EquipmentSlot::Legs),
        ArmorPiece::empty(mc_rules::attributes::EquipmentSlot::Chest),
        ArmorPiece::empty(mc_rules::attributes::EquipmentSlot::Head),
        ArmorPiece::empty(mc_rules::attributes::EquipmentSlot::Body),
    ];
    for (i, comp) in guard.iter().enumerate() {
        let stack = &equipment[i];
        if stack.is_empty() || (wolf_absorbs && i == beichen_player::entity::living::SLOT_BODY) {
            continue;
        }
        armor_pieces[i].components = Some(comp);
        armor_pieces[i].is_damageable = beichen_menu::is_damageable(stack);
        armor_pieces[i].equippable_damage_on_hurt = beichen_menu::equippable_damage_on_hurt(stack);
        armor_pieces[i].can_be_hurt = source.item_can_be_hurt_by(stack.item);
    }
    // `EntityDamageEvent` (CraftBukkit `LivingEntity.hurtServer`
    // patch) — fired once the source is accepted, before the
    // armor/resistance pipeline. `damager` is the attacking
    // player's eid (the caller-resolved `attacker`; a
    // projectile's *owner*), `direct` the projectile entity
    // that landed the hit (`source.direct_eid`, e.g. the
    // fireball). `amount` is mutable so a scenario can scale
    // the hit before armor/resistance apply. Paper fires it only
    // for a hit `hurtServer` will apply
    // (`health::dropped_before_damage_event`).
    let reaches_event = !health::dropped_before_damage_event(
        &source,
        amount,
        dead,
        fire_resistance,
        damage_cooldown,
        last_hurt,
    );
    if reaches_event && server.listens(beichen_state::hooks::EventKind::EntityDamage) {
        let mut scaled = amount;
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| {
                g.on_entity_damage(
                    server.as_host_ops_mut(),
                    eid,
                    &entity_type_name,
                    source.ty.name,
                    attacker,
                    source.direct_eid,
                    &mut scaled,
                )
            })
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return None;
        }
        amount = scaled;
    }
    // `isInvulnerableToBase` (`Entity`): `isInvulnerable()` unless the
    // source bypasses invulnerability or a creative player caused the hit.
    let creative_attacker = attacker
        .and_then(|p| server.players().players.get(&p))
        .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
    let invulnerable = server.entity_of(eid).is_some_and(|e| e.is_invulnerable())
        && !source.is("bypasses_invulnerability")
        && !creative_attacker;
    let mut rng = McRand(server.game_rng());
    let melee_weapon = beichen_combat::health::melee_weapon_components(server, &source, attacker);
    let mut input = HurtInput {
        damage: amount,
        source: source.clone(),
        invulnerable,
        dead,
        fire_resistance,
        sleeping: false,
        damage_cooldown_time: damage_cooldown,
        last_hurt,
        // `Wolf.actuallyHurt`'s armour branch runs no armour, resistance or absorption
        // (`Wolf`): the pipeline gets none of them for an absorbing wolf.
        armor: if wolf_absorbs { 0.0 } else { armor },
        armor_toughness: if wolf_absorbs { 0.0 } else { toughness },
        absorption: if wolf_absorbs { 0.0 } else { absorption },
        resistance_amplifier: if wolf_absorbs { None } else { resistance_amplifier },
        // `#freeze_hurts_extra_types` membership — M0 has no freezing source.
        freeze_hurts_extra: false,
        helmet_present,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        armor_pieces: &armor_pieces,
        attacker_weapon_components: melee_weapon.as_ref(),
        // `Witch.getDamageAfterMagicAbsorb` (`Witch`).
        self_inflicted: attacker == Some(eid),
        witch_resistant: is_witch
            && matches!(
                source.ty.name,
                "minecraft:magic"
                    | "minecraft:indirect_magic"
                    | "minecraft:sonic_boom"
                    | "minecraft:thorns"
            ),
        victim_pos: (pos.x, feet_y, pos.z),
        // Mobs never block (no `blocks_attacks`), so Paper
        // `LivingEntity` #28's range gate never fires here.
        victim_attacker_dist_sq: f64::INFINITY,
        victim_yaw_deg: yaw,
        // Mobs are never difficulty-scaled (`Player.hurtServer` only).
        difficulty: damage::Difficulty::Normal,
        is_player: false,
        source_is_creative_player: source.causing_is_player,
        enchantments: &server.core().enchantments,
        rand: &mut rng,
        armor_absorb_max: beichen_combat::health::armor_absorb_max(server),
    };
    let result = damage::hurt(&mut input);

    // `resolvePlayerResponsibleForDamage` (`LivingEntity`):
    // record the attacking player for `die`'s loot/XP gate
    // (`lastHurtByPlayerMemoryTime` = 100).
    let record_player = result.resolve_responsible && source.causing_is_player;
    // `LivingEntity.resolveMobResponsibleForDamage` (`LivingEntity`): any living
    // attacker is the mob responsible for the hit, unless the damage is `#no_anger` or a wind
    // charge against a type in `#no_anger_from_wind_charge`. `setLastHurtByMob` stamps
    // the attacker and the tick; `HurtByTargetGoal` reads that snapshot.
    let wind_charge_exempt = source.ty.is_type("minecraft:wind_charge")
        && server
            .entity_of(eid)
            .is_some_and(|e| match &e.data {
                EntData::Mob(mob) => mc_data::tags::contains(
                    "minecraft:entity_type",
                    "minecraft:no_anger_from_wind_charge",
                    mob.type_id(),
                ),
                _ => false,
            });
    // `resolveMobResponsibleForDamage` runs only after the window accepted the hit (`LivingEntity`).
    let mob_responsible = result.resolve_responsible && !source.is("no_anger") && !wind_charge_exempt;
    // `setLastHurtByMob(attacker)` (`LivingEntity`) — resolved *before* the mutable
    // mob borrow below.
    let attacker_ref = if mob_responsible {
        resolve_entity_ref(server, attacker.unwrap_or(-1))
    } else {
        None
    };
    // The attacker's UUID, saved as `last_hurt_by_mob` (`EntityReference.store`, `LivingEntity`).
    let attacker_uuid = attacker_ref.and_then(|_| neutral::uuid_of(server, attacker.unwrap_or(-1)));

    // `hurtServer` commits the invulnerability window + `lastHurt` on every
    // hit past the early-outs (blocked ones included), resets `noActionTime`
    // and marks the hurt animation.
    let tick_count = server.core().tick_count;
    let level_game_time = server.level(server.entity_level(eid)).world_ticks.game_time();
    {
        let e = server.entity_of_mut(eid)?;
        let EntData::Mob(mob) = &mut e.data else { return None };
        mob.living.damage_cooldown_time = result.damage_cooldown_time_written;
        mob.living.last_hurt = result.last_hurt_written;
        mob.no_action_time = 0;
        // `LivingEntity.hurtServer`'s full-damage branch sets `hurtDuration = 10; hurtTime = hurtDuration`
        // (`LivingEntity`) with no block or impact gate. Only `markHurt` below is gated.
        if result.took_full_damage {
            mob.living.hurt_time = HURT_DURATION;
        }
        // `LivingEntity.hurtServer`'s `if (!source.is(NO_IMPACT) && (!blocked
        // || damage > 0.0F)) this.markHurt();` (`LivingEntity`)
        // → `Entity.hurtMarked = true` (`Entity`). Cleared by
        // the `ServerEntity.sendChanges` velocity tail (`ServerEntity`, `Server::entity_sync_tick`).
        if result.mark_hurt {
            mob.ai.state.hurt_marked = true;
        }
        // `LivingEntity.hurtServer`'s success tail (`LivingEntity`):
        // `boolean success = !blocked || damage > 0.0F; if (success) {
        // lastDamageSource = source; lastDamageStamp = gameTime(); }`. Only
        // the `PANIC_CAUSES` tag outcome is mirrored (`PanicGoal.shouldPanic`,
        // `PanicGoal`); `getLastDamageSource()`'s 40-tick staleness
        // window (`LivingEntity`) is applied per tick by the
        // 40-tick panic clear in `living_base_tick` (`mobs/mod.rs:761-765`).
        if result.success {
            mob.ai.state.last_damage_panics = source.is("panic_causes");
            mob.ai.state.last_damage_stamp = level_game_time;
        }
        // `resolvePlayerResponsibleForDamage` → `setLastHurtByPlayer(player, 100)` (`LivingEntity`):
        // the memory counts down from 100 (`PLAYER_HURT_EXPERIENCE_TIME`), not from the absolute tick.
        if record_player {
            mob.living.last_hurt_by_player = Some((attacker.unwrap_or(-1), 100));
        }
        if mob_responsible && attacker_ref.is_some() {
            // The AI-side mirror (`PathMob.last_hurt_by_mob`), persistent
            // across the per-tick `mem::swap` of the scratch state.
            mob.ai.state.last_hurt_by_mob = attacker_ref;
            mob.ai.state.last_hurt_by_mob_timestamp = tick_count as i32;
            // `setLastHurtByMob` (`LivingEntity`): the UUID that is saved, and `tickCount` restarts at 0.
            mob.living.last_hurt_by_mob_uuid = attacker_uuid;
            mob.living.last_hurt_by_mob_ticks = 0;
        }
    }
    // `Armadillo.actuallyHurt` (`Armadillo`) — after the damage
    // landed: an entity hit arms the danger memory and rolls up, an
    // environmental `#panic_environmental_causes` source rolls out.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Armadillo { .. })
    ) {
        // `source.getEntity() instanceof LivingEntity` (`Armadillo`): the
        // causing entity, living or a player (`DamageSource.getEntity`).
        let from_entity = source.causing_is_player || source.causing_is_living_non_player;
        let panics_environment = source.is("panic_environmental_causes");
        armadillo::on_actually_hurt(server, eid, from_entity, panics_environment);
    }
    // Post-hit 0.4 knockback (`LivingEntity`) — runs on
    // fully-blocked hits too (`tookFullDamage`). A frozen creaking takes
    // no push (`Creaking`).
    if result.apply_knockback && !creaking_frozen(server, eid) {
        let mut kb_rng = server.game_rng();
        // `this.knockback(0.4000000059604645, xd, zd, source, damage)` (`LivingEntity`);
        // the five-argument overload passes `comesFromEffect = false` (`LivingEntity`).
        let hit = KnockbackHit {
            power: 0.4000000059604645,
            dir: result.knockback_dir,
            attacker,
            damage: amount,
            comes_from_effect: false,
        };
        knockback_mob(server, eid, &hit, knockback_resistance, &mut kb_rng);
    }

    if result.took_full_damage {
        // Directional hurt packet carrying separate causing and direct entities.
        let direct = source.direct_eid;
        let causing = direct
            .and(attacker)
            .or_else(|| direct.filter(|_| source.is_direct()))
            .or(attacker);
        entities::broadcast_damage_event(
            server,
            eid,
            &source.ty,
            causing,
            direct,
            source.source_position.map(|(x, y, z)| Vec3::new(x, y, z)),
        );
    }

    if !result.success {
        return None;
    }

    // Record `LivingEntity.combatTracker` for mobs that emit vanilla death messages
    // (villagers on console via `Villager.die`, tamed pets to their owner via
    // `TamableAnimal.die`). Runs before health is reduced to 0 so `recordDamage`
    // sees the victim alive, matching `LivingEntity.actuallyHurt`.
    if result.dealt != 0.0
        && !wolf_absorbs
        && matches!(
            server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Mob(m))
                if matches!(
                    m.variant,
                    MobVariant::Villager { .. }
                        | MobVariant::Wolf { owner: Some(_), .. }
                        | MobVariant::Cat { owner: Some(_), .. }
                        | MobVariant::Parrot { owner: Some(_), .. }
                )
        )
    {
        use beichen_combat::combat_tracker_support::{
            entity_name_of, fall_location_of, held_custom_item_of, record_combat_damage,
        };
        use mc_rules::combat_tracker::{CombatEntryOwned, EntityName};
        if let Some((fall_location, fall_distance)) = fall_location_of(server, eid) {
            let causing = attacker.and_then(|a| entity_name_of(server, a));
            let direct = match (&causing, source.direct_type_name) {
                (None, Some(ty)) => Some(EntityName {
                    type_id: ty.to_string(),
                    uuid: uuid::Uuid::nil(),
                    name: mc_protocol::text::Text::translatable(format!(
                        "entity.{}",
                        ty.replace(':', ".")
                    )),
                    player_name: None,
                }),
                _ => None,
            };
            let causing_item = attacker.and_then(|a| held_custom_item_of(server, a));
            let causing_living = causing.is_some();
            let entry = CombatEntryOwned::record(
                &source,
                result.dealt,
                fall_location,
                fall_distance,
                causing,
                direct,
                causing_item,
                causing_living,
            );
            record_combat_damage(server, eid, entry);
        }
    }

    let new_health = if wolf_absorbs {
        // `Wolf.actuallyHurt`'s armour branch: the armour takes the damage, the health and
        // absorption are left as they were (`Wolf`).
        pets::absorb_hit(server, eid, result.dealt);
        crate::mobs::interact::mob_ref(server, eid)?.living.health
    } else {
        // Apply health + absorption split (`actuallyHurt`'s tail).
        let e = server.entity_of_mut(eid)?;
        let EntData::Mob(mob) = &mut e.data else { return None };
        mob.living.absorption = (mob.living.absorption - result.absorbed.max(0.0)).max(0.0);
        mob.living.health = (mob.living.health - result.dealt).max(0.0);
        let h = mob.living.health;
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            9,
            mc_protocol::metadata::EntityDataValue::Float(h),
        ));
        h
    };

    // `LivingEntity.hurtServer` (`LivingEntity`): `if (isDeadOrDying())` the totem check runs first; a fatal
    // hit that is not saved plays `getDeathSound()` (`makeSound`) when it took full damage. Otherwise a hit that
    // took full damage plays `playHurtSound`. The totem check runs once; `die` runs only when it did not save.
    let dying = new_health <= 0.0;
    let totem_saved = dying && check_totem_death_protection_mob(server, eid, &source);
    if result.took_full_damage && !totem_saved {
        let sound = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(m)) => {
                let baby = mob_is_baby_vanilla(m);
                let in_water = m.ai.state.in_water;
                if dying {
                    sounds::death_sound(m, in_water, baby)
                } else if wolf_absorbs {
                    "minecraft:item.wolf_armor.damage"
                } else {
                    sounds::hurt_sound(m, in_water, baby)
                }
            }
            _ => sounds::GENERIC_HURT,
        };
        let pitch = voice_pitch(server, eid);
        // `playHurtSound`/`makeSound` at `getSoundVolume()` (`LivingEntity`, overridden per type),
        // from the entity's own `getSoundSource()`.
        let volume = mob_sound_volume(server, eid);
        let sound_source = entities::entity_sound_source(server, eid);
        // `makeSound` (`LivingEntity`) → `Entity.playSound` (`Entity`): nothing plays
        // while the entity is silent (`Silent:1b`). The positional `Level.playSound` overload is what it calls.
        if !mob_is_silent(server, eid) {
            broadcast_sound(server, server.entity_level(eid), sound, pos, sound_source, volume, pitch);
        }
        if !dying {
            // `Mob.playHurtSound` (`Mob`): the hurt sound resets the ambient counter.
            ambient::reset_ambient_sound_time(server, eid);
        }
        // `playSecondaryHurtSound` (`LivingEntity`): a thorns hit that took full damage plays `THORNS_HIT` at the
        // mob from the `HOSTILE` source (`this instanceof Player ? PLAYERS : HOSTILE`), alive or dead.
        if source.ty.is_type("minecraft:thorns") {
            broadcast_sound(server, server.entity_level(eid), "minecraft:enchant.thorns.hit", pos, SoundSource::Hostile, 1.0, 1.0);
        }
    }

    // `LivingEntity.hurtServer`'s success tail (`LivingEntity`): every active effect's `onMobHurt`
    // (past the early return above, so `success` holds).
    beichen_combat::health::trigger_on_mob_hurt(server, eid);

    // `hurtArmor`/`doHurtEquipment` (`LivingEntity`) — the
    // per-piece durability damage the pipeline computed for armor slots.
    for i in 0..result.armor_damage_len {
        let (slot, n) = result.armor_damage[i];
        let idx = match slot {
            mc_rules::attributes::EquipmentSlot::Feet => beichen_player::entity::living::SLOT_FEET,
            mc_rules::attributes::EquipmentSlot::Legs => beichen_player::entity::living::SLOT_LEGS,
            mc_rules::attributes::EquipmentSlot::Chest => beichen_player::entity::living::SLOT_CHEST,
            mc_rules::attributes::EquipmentSlot::Head => beichen_player::entity::living::SLOT_HEAD,
            mc_rules::attributes::EquipmentSlot::Body => beichen_player::entity::living::SLOT_BODY,
            _ => continue,
        };
        hurt_mob_equipment(server, eid, idx, n);
    }
    // Armour durability changed (`doHurtEquipment` → `hurtAndBreak`): viewers need the new stack
    // (the crack texture and a broken piece both read the equipment), as `handleEquipmentChanges`
    // sends it (`LivingEntity`).
    if result.armor_damage_len > 0 {
        broadcast_mob_equipment(server, eid);
    }

    // `Enderman.hurtServer`'s tail (`Enderman`, 26.3):
    // `super.hurtServer` ran, and a hit whose causing entity is NOT a
    // `LivingEntity` teleports the enderman 90% of the time. Mob melee builds its
    // source with `causing: None` and the living flag set, so the flags count too:
    // otherwise an iron golem's (or any mob's) punch blinked the enderman away.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Enderman { .. })
    ) {
        enderman::on_hurt(server, eid, false, source_has_living_causer(&source));
    }
    // `Shulker.hurtServer`'s tail (`Shulker`): `super.hurtServer` landed, so below half health a 1-in-4
    // roll teleports, else a `#is_projectile` hit whose direct entity is a shulker bullet duplicates the shulker.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Shulker { .. })
    ) {
        let bullet = source.is("is_projectile")
            && source.direct.as_ref().and_then(|d| d.entity_type_name) == Some("minecraft:shulker_bullet");
        shulker::after_damage(server, eid, bullet);
    }

    // `Raider.hurtServer` (`Raider`): a landed hit refreshes the
    // raid's boss bar (no-op for non-raiders / raidless raiders).
    crate::raids::on_raider_hurt(server, eid);

    // `Zombie.hurtServer`'s reinforcement roll (`Zombie`): HARD
    // only, one summon per hit with the 50-attempt position search, and both
    // sides get the -0.05 charge so a chain decays.
    zombie::on_hurt_reinforcements(server, eid, attacker);

    // Per-type `hurtServer` overrides (`Piglin.hurtServer`,
    // `PiglinBrute.hurtServer`, `Hoglin.hurtServer`, `Zoglin.hurtServer`):
    // `wasHurt && source.getEntity() instanceof LivingEntity` → the family
    // reaction (`PiglinAi.wasHurtBy`, `HoglinAi.wasHurtBy`, zoglin
    // retaliation).
    if let Some(att) = attacker {
        let ty = server
            .entity_of(eid)
            .map(|e| match &e.data {
                EntData::Mob(m) => m.type_name(),
                _ => "",
            })
            .unwrap_or("");
        match ty {
            "minecraft:piglin" | "minecraft:piglin_brute" => piglin::on_hurt(server, eid, att),
            "minecraft:hoglin" | "minecraft:zoglin" => hoglin::on_hurt(server, eid, att),
            // `Villager.setLastHurtByMob` (`Villager`).
            "minecraft:villager" => villagers::on_hurt(server, eid, att),
            // `Warden.hurtServer`'s anger/target reaction
            // (`Warden`).
            "minecraft:warden" => warden::on_hurt(
                server,
                eid,
                Some(att),
                source.is_direct.unwrap_or(false),
            ),
            _ => {}
        }
    }

    // `LivingEntity.hurtServer`'s `PLAYER_HURT_ENTITY` (`LivingEntity`):
    // `source.getEntity() instanceof ServerPlayer` — the causing player with this mob as the
    // victim, after the health write and before the death branch. `after_shield` is vanilla's
    // `damage` (post-shield/difficulty, pre-armor; `LivingEntity`).
    if let Some(att) = attacker
        && server.players().players.contains_key(&att)
    {
        beichen_gameplay_world::advancements::hurt_entity(
            server,
            att,
            mc_advancements::TriggerKind::PlayerHurtEntity,
            Some(eid),
            &source,
            amount.max(0.0),
            result.after_shield,
            result.was_blocked,
        );
    }

    if dying && !totem_saved {
        // `LivingEntity.die` (`LivingEntity`); the totem check above already decided this.
        die(server, eid, &source, attacker);
    }
    // GlowSquid.hurtServer resets its glow even on damage without an attacker.
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(m) = &mut e.data
        && let MobVariant::GlowSquid { dark_ticks, .. } = &mut m.variant
        && *dark_ticks != 100
    {
        *dark_ticks = 100;
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18, mc_protocol::metadata::EntityDataValue::Int(100),
        ));
    }
    // `Squid.hurtServer` (`Squid`): `super.hurtServer(...) && getLastHurtByMob()
    // != null` → `spawnInk()`, after the death branch (the squid is still in the store then).
    if let Some(EntData::Mob(m)) = server.entity_of(eid).map(|e| &e.data)
        && matches!(m.variant, MobVariant::Squid { .. } | MobVariant::GlowSquid { .. })
        && m.ai.state.last_hurt_by_mob.is_some()
    {
        water::squid_spawn_ink(server, eid);
    }
    Some(if wolf_absorbs { 0.0 } else { result.dealt })
}

/// `ItemStack.hurtAndBreak` on a mob equipment slot (`LivingEntity.hurtArmor`
/// / `hurtHelmet`): adds the `damage` component, clears the slot on break.
pub fn hurt_mob_equipment(server: &mut beichen_state::ServerState, eid: i32, slot: usize, n: i32) {
    let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
    if n <= 0 {
        return;
    }
    let Some((max, comps, item_name)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => {
            let stack = &mob.living.equipment[slot];
            (!stack.is_empty() && beichen_menu::is_damageable(stack)).then(|| {
                (beichen_menu::max_damage(stack), health::stack_components(&server.core().enchantments, stack), stack.item.name())
            })
        }
        _ => None,
    }) else {
        return;
    };
    if max <= 0 {
        return;
    }
    // `ItemStack.hurtAndBreak` → `processDurabilityChange` (unbreaking, `EnchantmentHelper`),
    // on the level's random source.
    let mut rng = McRand(server.game_rng());
    let n = enchant::process_durability_change(reg, &comps, n, None, Some(item_name), &mut rng);
    if n <= 0 {
        return;
    }
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let stack = &mut mob.living.equipment[slot];
    let dmg = beichen_menu::damage(stack) + n;
    if dmg >= max {
        // `stack.shrink` — the piece breaks (`item.broken` needs a client
        // equipment update; the tracker's equipment diff carries the empty
        // slot).
        *stack = beichen_player::entity::living::empty_stack();
        server.players_mut().tracker.mark_dirty(eid);
    } else {
        stack
            .patch
            .set_named("damage", mc_protocol::item::DataComponent::Int(dmg));
    }
}

/// `LivingEntity.getVoicePitch` adult branch (`LivingEntity`):
/// `(nextFloat() - nextFloat()) * 0.2 + 1.0` — the entity's own
/// `Entity.random` stream.
/// `LivingEntity.getSoundVolume()` (`LivingEntity`) for a
/// mob id — 1.0 for anything that is not a modelled mob.
pub fn mob_sound_volume(server: &beichen_state::ServerState, eid: i32) -> f32 {
    server
        .entity_of(eid)
        .map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => sound_volume::sound_volume(&m.variant),
            _ => 1.0,
        })
        .unwrap_or(1.0)
}

pub fn voice_pitch(server: &mut beichen_state::ServerState, eid: i32) -> f32 {
    if let Some(entity) = server.entity_of_mut(eid) {
        return voice_pitch_of(entity);
    }
    server
        .entity_random(eid)
        .map(|rng| (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0)
        .unwrap_or(1.0)
}

/// `AgeableMob.canBeABaby()` (`AgeableMob`): true for every `AgeableMob` except the
/// subclasses that override it to false — `Frog`, `Parrot`,
/// `CamelHusk` and `ZombieNautilus`.
pub(crate) fn can_be_a_baby(mob: &MobData) -> bool {
    mob.is_ageable()
        && !matches!(
            mob.variant,
            MobVariant::Frog { .. }
                | MobVariant::Parrot { .. }
                | MobVariant::CamelHusk { .. }
                | MobVariant::ZombieNautilus { .. }
        )
}

/// `LivingEntity.isBaby()` (`LivingEntity`) as each type defines it: the synched baby
/// flags (`Zombie` and its subclasses, `Piglin`, `Zoglin`)
/// and `AgeableMob.isBaby()` = `canBeABaby() && getAge() < 0` (`AgeableMob`).
///
/// This is the sound chain's predicate. [`mob_is_baby`] is the port's looser AI/loot read
/// (`variant.is_baby() || age < 0`), which counts a non-ageable mob's `Age:<0` NBT that vanilla
/// never reads (`Age` is an `AgeableMob` key) and a frog/parrot age vanilla's `canBeABaby()` vetoes.
pub fn mob_is_baby_vanilla(mob: &MobData) -> bool {
    match &mob.variant {
        MobVariant::Zoglin { baby } => *baby,
        _ if mob.is_ageable() => can_be_a_baby(mob) && mob.age < 0,
        v => v.is_baby(),
    }
}

/// `LivingEntity.getVoicePitch()` (`LivingEntity`) and every 26.3 override:
/// - base: `(nextFloat() - nextFloat()) * 0.2 + 1.0`, the baby branch `+ 1.5`, two draws on the
///   entity's own random;
/// - `Bat.getVoicePitch` (`Bat`): the base pair `* 0.95`;
/// - `Parrot.getVoicePitch` (`Parrot`): the base pair — no baby branch, because
///   `canBeABaby()` is false;
/// - `ZombieVillager.getVoicePitch` (`ZombieVillager`): the baby pair's base is `2.0`;
/// - `HappyGhast.getVoicePitch` (`HappyGhast`): a constant `1.0` and **no draws**;
/// - `Player.getVoicePitch` (`Player`): `1.0`, no draws — players never reach
///   [`make_sound`] (`play_mob_sound` needs a store entity).
/// Pure `LivingEntity.getVoicePitch` on a store mob without borrowing `Server`.
pub fn voice_pitch_of(entity: &mut NonPlayerEntity) -> f32 {
    let EntData::Mob(mob) = &entity.data else { return 1.0 };
    if matches!(mob.variant, MobVariant::HappyGhast { .. }) {
        return 1.0;
    }
    let bat = matches!(mob.variant, MobVariant::Bat { .. });
    let base = match &mob.variant {
        MobVariant::ZombieVillager { baby: true, .. } => 2.0,
        _ if mob_is_baby_vanilla(mob) => 1.5,
        _ => 1.0,
    };
    let pitch = (entity.random.next_f32() - entity.random.next_f32()) * 0.2 + base;
    if bat { pitch * 0.95 } else { pitch }
}

/// Pure narrow `LivingEntity.makeSound` (no `&mut Server`): draws voice pitch
/// from `entity.random` unconditionally (matching vanilla RNG order), and when
/// not silent pushes a `SoundEffect` into `effects`.
pub fn queue_mob_sound(
    level: LevelId,
    entity: &mut NonPlayerEntity,
    sound: impl Into<std::borrow::Cow<'static, str>>,
    volume: f32,
    effects: &mut beichen_state::domains::EffectQueue,
) {
    let pitch = voice_pitch_of(entity);
    if entity.silent {
        return;
    }
    let feet = entity.feet_pos();
    let source = crate::entities::entity_sound_source_of(entity);
    effects.push_sound(level, feet, sound, source, volume, pitch, None);
}

/// `LivingEntity.makeSound(SoundEvent)` (`LivingEntity`).
pub fn make_sound(server: &mut beichen_state::ServerState, eid: i32, sound: &str) {
    let volume = mob_sound_volume(server, eid);
    make_sound_at(server, eid, sound, volume);
}

/// [`make_sound`] with an explicit volume, routed through `EffectQueue`.
pub fn make_sound_at(server: &mut beichen_state::ServerState, eid: i32, sound: &str, volume: f32) {
    let level = server.entity_level(eid);
    let li = level.0 as usize;
    let (_, worlds, _, effects) = server.state_split_mut();
    if let Some(entity) = worlds.levels[li].entities.get_mut(eid) {
        queue_mob_sound(level, entity, sound.to_string(), volume, effects);
    }
    server.flush_sounds();
}

/// `Creaking.knockback` (`Creaking`): `canMove()` gates the
/// `super.knockback` call, so a creaking that may not move (watched by a
/// player) takes the hit without the push. The gate draws no RNG.
pub(crate) fn creaking_frozen(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Creaking { can_move: false, .. })
    )
}

/// `LivingEntity.knockback(power, xd, zd, source, damage, comesFromEffect)` inputs
/// (`LivingEntity`); the sulfur cube's override reads the same ones
/// (`SulfurCube`).
pub use beichen_state::entity_util::KnockbackHit;

/// `LivingEntity.knockback` (`LivingEntity`) — resistance
/// scaling, the degenerate-direction reroll, then the velocity write. A sulfur
/// cube with a body item and an attacker takes its override first
/// (`SulfurCube.knockback`, `SulfurCube`).
pub fn knockback_mob(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hit: &KnockbackHit,
    resistance: f64,
    rng: &mut mc_random::GameRng,
) {
    if hit.attacker.is_some() && sulfur_cube::knockback(server, eid, hit, resistance) {
        return;
    }
    let power = hit.power * (1.0 - resistance);
    if power <= 0.0 {
        return;
    }
    let Some((mut xd, mut zd)) = hit.dir else { return };
    while xd * xd + zd * zd < 9.999999747378752e-6 {
        xd = (rng.next_f64() - rng.next_f64()) * 0.01;
        zd = (rng.next_f64() - rng.next_f64()) * 0.01;
    }
    let len = (xd * xd + zd * zd).sqrt();
    let (nx, nz) = (xd / len * power, zd / len * power);
    if let Some(e) = server.entity_of_mut(eid) {
        let vy = if e.on_ground {
            (0.4f64).min(e.vel.y / 2.0 + power)
        } else {
            e.vel.y
        };
        e.vel.x = e.vel.x / 2.0 - nx;
        e.vel.y = vy;
        e.vel.z = e.vel.z / 2.0 - nz;
    }
    // `needsSync` → the tracker's next movement update.
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
        tr.needs_sync = true;
    }
    server.players_mut().tracker.mark_dirty(eid);
}

/// `LivingEntity.checkTotemDeathProtection` for a store mob (`LivingEntity`):
/// a `death_protection` component on the main-hand (then off-hand) item consumes one, sets the
/// mob's health to 1, runs the component's death effects and broadcasts entity event 35. The
/// `Stats.ITEM_USED` line and `USED_TOTEM` are `ServerPlayer`-gated in vanilla, so
/// a mob fires neither. Returns true when the death was prevented.
pub fn check_totem_death_protection_mob(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
) -> bool {
    // `killingDamage.is(DamageTypeTags.BYPASSES_INVULNERABILITY)`.
    if source.ty.is("bypasses_invulnerability") {
        return false;
    }
    // `for (InteractionHand hand : InteractionHand.values())` — main hand, then off hand.
    let found = {
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        [
            beichen_player::entity::living::SLOT_MAINHAND,
            beichen_player::entity::living::SLOT_OFFHAND,
        ]
        .into_iter()
        .find_map(|slot| {
            let stack = &mob.living.equipment[slot];
            health::effective_death_protection(stack).map(|effects| (slot, effects))
        })
    };
    let Some((slot, effects)) = found else { return false };
    // `itemStack.shrink(1)`.
    {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let EntData::Mob(mob) = &mut e.data else { return false };
        let stack = &mut mob.living.equipment[slot];
        stack.count -= 1;
        if stack.count <= 0 {
            *stack = beichen_player::entity::living::empty_stack();
        }
    }
    // The equipment diff carries the shrunken/empty hand to trackers.
    server.players_mut().tracker.mark_dirty(eid);
    // `this.setHealth(1.0F)` + the synced `DATA_HEALTH_ID` write.
    {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let EntData::Mob(mob) = &mut e.data else { return false };
        mob.living.health = 1.0;
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            9,
            mc_protocol::metadata::EntityDataValue::Float(1.0),
        ));
    }
    // `protection.applyEffects(protectionItem, this)` — `DeathProtection.applyEffects`
    // (`DeathProtection`): each `ConsumeEffect.apply` in list order.
    let mut target = MobConsumer { server, eid };
    mc_rules::consumables::apply_consume_effects(&effects, &mut target);
    // `this.level().broadcastEntityEvent(this, (byte)35)`.
    broadcast_entity_event(server, eid, 35);
    true
}

/// `LivingEntity.createWitherRose` (`LivingEntity`), for a kill by a wither. With MOB_GRIEFING,
/// the rose is placed at the dead mob's block when that cell is air and the cell below is in
/// `#minecraft:supports_wither_rose` (`WitherRoseBlock.mayPlaceOn`); otherwise an `ItemEntity` of the rose
/// spawns at the feet, a bare constructor (pickup delay 0).
pub(crate) fn create_wither_rose(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let level = e.level;
    let feet = e.feet_pos();
    let cell = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    if beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::MOB_GRIEFING) {
        let below = server.get_block(level, BlockPos::new(cell.x, cell.y - 1, cell.z));
        if server.get_block(level, cell).is_air() && below.is_in_tag("minecraft:supports_wither_rose") {
            if let Some(rose) = mc_data::block::Block::from_name("minecraft:wither_rose") {
                server.set_block(level, cell, rose.default_state(), 3);
                return;
            }
        }
    }
    if let Some(item) = mc_data::item::Item::from_name("minecraft:wither_rose") {
        let stack = ItemStack { item, count: 1, patch: Default::default() };
        entities::spawn_item_ctor(server, level, feet, 0, stack);
    }
}

/// `TamableAnimal.die` (`TamableAnimal`): a tamed pet whose owner is an online player of its level sends
/// the owner the pet's death message (`sendSystemMessage`) while `showDeathMessages` is on. The message is the pet's own
/// `CombatTracker.getDeathMessage`, the tracker `LivingEntity.die` reads at `LivingEntity`.
pub(crate) fn send_pet_death_message(server: &beichen_state::ServerState, eid: i32, killer: Option<i32>) {
    if !beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::SHOW_DEATH_MESSAGES) {
        return;
    }
    let Some(pet) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &pet.data else { return };
    let owner_uuid = match &mob.variant {
        MobVariant::Wolf { owner, .. } | MobVariant::Cat { owner, .. } | MobVariant::Parrot { owner, .. } => *owner,
        _ => return,
    };
    let Some(owner) = owner_uuid
        .and_then(|uuid| server.players().players.values().find(|p| p.level == pet.level && p.identity.uuid == uuid))
    else {
        return;
    };
    let Some(victim) = beichen_combat::combat_tracker_support::entity_name_of(server, eid) else { return };
    let kill_credit = killer.and_then(|k| beichen_combat::combat_tracker_support::entity_name_of(server, k));
    let default_tracker = mc_rules::combat_tracker::CombatTracker::default();
    let tracker = mob.combat.as_ref().unwrap_or(&default_tracker);
    let content = tracker.death_message(&victim, kill_credit.as_ref());
    owner.conn.send(
        mc_protocol::packets::play_clientbound_ui::SystemChat::ID,
        &mc_protocol::packets::play_clientbound_ui::SystemChat { content, overlay: false },
    );
}

/// `LivingEntity.die` (`LivingEntity`) + `dropAllDeathLoot`
/// (`1480-1500`) + `Mob.dropCustomDeathLoot` (`Mob`).
///
/// `attacker` is the killing entity the damage pipeline was given
/// (`LivingEntity.die`'s `damageSource.getEntity()`), used for the
/// `killedEntity` callback.
pub fn die(server: &mut beichen_state::ServerState, eid: i32, source: &DamageSource<'_>, attacker: Option<i32>) {
    // A dying wither drops its boss bar (`ServerBossEvent` lives as long as
    // the seen-by pairing; the death removes it).
    wither::remove_bar(server, eid);
    let level = server.entity_level(eid);
    let (pos, type_name, killer, player_killed, equipment, drop_chances, variant_flags, victim_is_baby, victim_on_fire) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        // `if (!this.isRemoved() && !this.dead)`.
        if mob.living.dead {
            return;
        }
        let (_, h) = mob.dims();
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
        let killer = mob.living.last_hurt_by_player.map(|(id, _)| id);
        let game_time = server.level(level).world_ticks.game_time();
        let angry_piglin_player_kill = server
            .level_knobs(level)
            .purpur
            .zombified_piglin_count_as_player_kill_when_angry
            && matches!(
                mob.variant,
                MobVariant::ZombifiedPiglin { anger_end_time, .. } if anger_end_time > game_time
            );
        let flags = (
            match mob.variant {
                MobVariant::Slime { size, .. }
                | MobVariant::MagmaCube { size, .. }
                | MobVariant::SulfurCube { size, .. } => Some(size),
                _ => None,
            },
            match mob.variant {
                MobVariant::Sheep { sheared, .. } => Some(sheared),
                _ => None,
            },
            match mob.variant {
                // `Sheep.getColor()` (`Sheep`): the `minecraft:sheep/color` component the
                // `entities/sheep` dispatch reads (`sheep.json`).
                MobVariant::Sheep { color, .. } => Some(color),
                _ => None,
            },
        );
        // `Entity.isOnFire()` (`Entity`): `remainingFireTicks > 0`, unless fire immune.
        let on_fire = e.remaining_fire_ticks > 0 && !entities::mob_fire_immune(mob.type_name());
        (
            feet,
            mob.type_name(),
            killer,
            killer.is_some() || angry_piglin_player_kill,
            mob.living.equipment.clone(),
            mob.living.drop_chances,
            flags,
            // `shouldDropLoot`'s `isBaby()` (`LivingEntity`) and the victim's
            // `EntityFlagsPredicate.is_baby`: `AgeableMob.isBaby()` (`AgeableMob`) for
            // every ageable mob, the zombie family's synched flag, and the sulfur cube's age.
            mob_is_baby(mob),
            on_fire,
        )
    };
    // `TamableAnimal.die` runs before `LivingEntity.die` (`TamableAnimal`): the owner hears the pet's death.
    send_pet_death_message(server, eid, killer);
    // `LivingEntity.die` → `killer.awardKillScore(this, source)` (LivingEntity): a player killer's kill objectives.
    if let Some(k) = killer {
        beichen_state::scoreboard::award_kill(server.players_mut(), k, eid);
        // `Player.killedEntity` → `awardStat(Stats.ENTITY_KILLED.get(entity.getType()))`
        // (`Player`). One map increment (+ a stat-objective write
        // only when such an objective exists).
        beichen_gameplay_world::statistics::award_entity_killed(server, k, &type_name);
    }


    // `dead = true` + `broadcastEntityEvent(3)` — the death animation
    // (`deathTime` stays 0; `tickDeath` increments it).
    let pose_before = server.entity_of(eid).and_then(|e| e.meta_value_at(6));
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.living.dead = true;
        }
    }
    broadcast_entity_event(server, eid, mc_data::entity_event::DEATH);
    // `LivingEntity.die` ends with `setPose(Pose.DYING)` (`LivingEntity`): the pose item
    // (index 6) goes out with the death, in the same tick as the 0-health float.
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta_if_changed(6, pose_before);
    }
    // `Villager.die` (`Villager`): the witnesses' gossip + POI
    // release.
    villagers::on_death(server, eid, killer);
    // `Raider.die` (`Raider`): leader/hero/group-map bookkeeping.
    // No Bad Omen is granted for a captain kill — the captain's ominous
    // bottle comes from the loot below. Runs before the generic death
    // drops, as vanilla does before `super.die`.
    crate::raids::on_raider_died(server, eid, killer);
    // `LivingEntity.die` (`LivingEntity`): the source entity's
    // `killedEntity` runs before the victim's death loot and XP, and `false`
    // suppresses both. A zombie-family killer converts a villager
    // (`Zombie.killedEntity`, `Zombie`) by replacing the body in
    // place, so this death ends here. A creeper's charged-head drop
    // (`Creeper`) is the other ported override.
    if let Some(att) = attacker
        && att != eid
        && !server.players().players.contains_key(&att)
    {
        let killer_type = server.entity_of(att).map(|e| match &e.data {
            EntData::Mob(m) => m.type_name(),
            _ => "",
        });
        let perished = match killer_type {
            Some("minecraft:creeper") => {
                creeper::killed_entity(server, att, eid, type_name);
                true
            }
            Some(
                "minecraft:zombie"
                | "minecraft:husk"
                | "minecraft:drowned"
                | "minecraft:frostbite"
                | "minecraft:zombie_villager"
                | "minecraft:zombified_piglin",
            ) => zombie::killed_entity(server, att, eid, type_name),
            _ => true,
        };
        if !perished {
            return;
        }
    }
    // `RaiderPredicate` (`type_specific/raider`) for the entity loot table —
    // `entities/pillager` drops the ominous bottle when `is_captain` is true.
    // `hasRaid()` is re-read after `removeFromRaid`, so it falls back to the
    // nearby active raid (`Raider`).
    let raid_pos = BlockPos::new(
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    );
    let had_nearby_raid =
        crate::raids::get_raid_at(server, level, raid_pos).is_some();
    let raider_loot = server.entity_of(eid).and_then(|e| {
        let EntData::Mob(mob) = &e.data else { return None };
        crate::raids::raider(mob)?;
        Some(mc_loot::RaiderState {
            has_raid: had_nearby_raid,
            is_captain: crate::raids::is_captain(mob),
        })
    });

    let mob_drops = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_DROPS,
    );
    // `EnchantmentHelper.getEnchantmentLevel(enchantment, attacker)` for the loot context's
    // `enchantment_level` providers (`EnchantedCountIncreaseFunction`, the looting bonus of
    // `random_chance_with_enchanted_bonus`): the killer's selected main-hand stack, the slot group
    // looting is defined on (`Enchantments`, MAINHAND). A snapshot, so the closure holds
    // no borrow of the server across the drop spawns below.
    let killer_equip: [Option<mc_protocol::item::ItemStack>; 6] = killer
        .and_then(|k| server.players().players.get(&k))
        .map(|p| [
            p.inventory.slots[5].0.clone(),
            p.inventory.slots[6].0.clone(),
            p.inventory.slots[7].0.clone(),
            p.inventory.slots[8].0.clone(),
            p.inventory.slots[36 + p.inventory.selected as usize].0.clone(),
            p.inventory.slots[45].0.clone(),
        ])
        .unwrap_or_default();
    let killer_enchantment_level =
        |name: &str| killer_equip[4].as_ref().map_or(0, |s| mc_loot::enchantment_level(s, name));
    let killer_info = killer
        .filter(|k| server.players().players.contains_key(k))
        .and_then(|k| player_entity_info(server, k))
        .map(|info| EntityInfo {
            enchantment_level: Some(&killer_enchantment_level as &dyn Fn(&str) -> i32),
            equipment: EntityEquipment::of(
                killer_equip[0].as_ref(),
                killer_equip[1].as_ref(),
                killer_equip[2].as_ref(),
                killer_equip[3].as_ref(),
                None,
                killer_equip[4].as_ref(),
                killer_equip[5].as_ref(),
                None,
            ),
            ..info
        });
    // Resolve the actual killing attacker (including non-player mobs such as skeletons
    // for creeper music disc drops) separately from last_hurt_by_player.
    let attacker_mob_info = attacker
        .filter(|a| !server.players().players.contains_key(a))
        .and_then(|a| server.entity_of(a))
        .and_then(beichen_state::entity_util::mob_entity_info_of);
    let attacker_info = if attacker.is_some_and(|a| server.players().players.contains_key(&a)) {
        killer_info.as_ref()
    } else {
        attacker_mob_info.as_ref().or(killer_info.as_ref())
    };
    // `LootContext.THIS_ENTITY` components (`LootItemEntityPropertiesCondition`'s `minecraft:components`): a sheep's
    // `minecraft:sheep/color` component, which picks its colour subtable (`entities/sheep.json`).
    let victim_colour = variant_flags.2;
    let victim_components = move |name: &str| -> Option<serde_json::Value> {
        match (name, victim_colour) {
            ("minecraft:sheep/color", Some(c)) => {
                Some(serde_json::Value::String(crate::mobs::interact::dye_name(c).to_string()))
            }
            _ => None,
        }
    };
    let victim_info = EntityInfo {
        type_name: Some(type_name),
        is_living: true,
        flags: EntityFlagsState {
            is_baby: victim_is_baby,
            is_on_fire: victim_on_fire,
            ..Default::default()
        },
        components: Some(&victim_components),
        equipment: EntityEquipment {
            head: equip(&equipment, beichen_player::entity::living::SLOT_HEAD, drop_chances[beichen_player::entity::living::SLOT_HEAD]),
            chest: equip(&equipment, beichen_player::entity::living::SLOT_CHEST, drop_chances[beichen_player::entity::living::SLOT_CHEST]),
            legs: equip(&equipment, beichen_player::entity::living::SLOT_LEGS, drop_chances[beichen_player::entity::living::SLOT_LEGS]),
            feet: equip(&equipment, beichen_player::entity::living::SLOT_FEET, drop_chances[beichen_player::entity::living::SLOT_FEET]),
            body: equip(&equipment, beichen_player::entity::living::SLOT_BODY, drop_chances[beichen_player::entity::living::SLOT_BODY]),
            mainhand: equip(&equipment, beichen_player::entity::living::SLOT_MAINHAND, drop_chances[beichen_player::entity::living::SLOT_MAINHAND]),
            offhand: equip(&equipment, beichen_player::entity::living::SLOT_OFFHAND, drop_chances[beichen_player::entity::living::SLOT_OFFHAND]),
            saddle: equip(&equipment, beichen_player::entity::living::SLOT_SADDLE, drop_chances[beichen_player::entity::living::SLOT_SADDLE]),
        },
        slime_size: variant_flags.0,
        sheared: variant_flags.1,
        raider: raider_loot,
        pos: Some([pos.x, pos.y, pos.z]),
        ..Default::default()
    };
    // `KilledTrigger`'s `killing_blow` reads `getDirectEntity()`: the fireball
    // for a reflected projectile, the killer for melee. See
    // [`direct_entity_info`].
    let direct_info = direct_entity_info(server, source, killer_info.as_ref());
    let damage_info = DamageSourceInfo {
        damage_type: Some(source.ty.name),
        direct_entity: direct_info.as_ref(),
        source_entity: killer_info.as_ref(),
        is_direct: source.is_direct(),
    };
    // `ServerPlayer.awardKillScore` → `PLAYER_KILLED_ENTITY` for the credited player.
    if let Some(k) = killer.filter(|k| server.players().players.contains_key(k)) {
        beichen_gameplay_world::advancements::killed(
            server,
            k,
            mc_advancements::TriggerKind::PlayerKilledEntity,
            &victim_info,
            &damage_info,
        );
    }
    // Owned handle: the mob-death handler mutates the server while the context is alive.
    let item_modifiers = server.core().item_modifiers.clone();
    // `copy_name` from the victim (`this`): a snapshot, because the context outlives the server
    // mutations below.
    let victim_name = server.entity_of(eid).and_then(|e| e.custom_name.clone());
    let loot_parts = move |role: mc_loot::EntityRole, name: &str| -> Option<mc_protocol::item::DataComponent> {
        match (role, name) {
            (mc_loot::EntityRole::This, "minecraft:custom_name") => victim_name
                .clone()
                .map(|text| mc_protocol::item::DataComponent::Component(text)),
            _ => None,
        }
    };
    let loot_tables = server.core().loot_tables.clone();
    let predicates = server.core().predicates.clone();
    let enchantments = server.core().enchantments.clone();
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let loot_level = server.entity_level(eid);
    let day_time = server.level(loot_level).world.level_dat.time_of_day;
    let victim_holder = server.entity_of(eid).map(|e| e.uuid.to_string());
    let killer_holder = killer.and_then(|k| {
        server
            .players()
            .players
            .get(&k)
            .map(|p| p.identity.name.clone())
            .or_else(|| server.entity_of(k).map(|e| e.uuid.to_string()))
    });
    let loot_ctx = LootContext {
        item_modifiers: Some(&item_modifiers),
        predicates: Some(&predicates),
        bundle_set_contents: Some(&beichen_gameplay_world::containers::loot_bundle_set_contents),
        entity_components: Some(&loot_parts),
        this_entity: Some(&victim_info),
        attacker: attacker_info,
        direct_attacker: direct_info.as_ref().or(attacker_info),
        attacking_player: killer_info.as_ref(),
        damage_source: Some(&damage_info),
        origin: Some([pos.x, pos.y, pos.z]),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    // `shouldDropLoot`: `LivingEntity` drops no loot for a baby (`LivingEntity`: `!isBaby() && MOB_DROPS`), but
    // `Monster` overrides it to the gamerule alone (`Monster`), so a baby zombie still drops.
    let should_drop_loot =
        mob_drops && (!victim_is_baby || mc_data::entity::is_monster(type_name));
    // The roll is held until the death event below, so a guest sees and edits the pre-scatter list.
    let mut loot_drops: Vec<ItemStack> = Vec::new();
    if should_drop_loot {
        let (override_table, death_seed) = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(mob)) => (mob.death_loot_table.clone(), mob.death_loot_table_seed),
            _ => (None, 0),
        };
        let roll_table = override_table.unwrap_or_else(|| {
            format!("minecraft:entities/{}", type_name.rsplit(':').next().unwrap_or(type_name))
        });
        let mut drops = if death_seed != 0 {
            let scoreboard = &server.players().scoreboard;
            let score_fn = |target: mc_loot::EntityTarget, obj: &str| {
                let holder = match target {
                    mc_loot::EntityTarget::This => victim_holder.as_deref(),
                    mc_loot::EntityTarget::Attacker
                    | mc_loot::EntityTarget::DirectAttacker
                    | mc_loot::EntityTarget::AttackingPlayer => killer_holder.as_deref(),
                    _ => None,
                };
                holder.and_then(|h| scoreboard.score(h, obj)).map(|s| s.value)
            };
            let roll_ctx = LootContext {
                item_modifiers: Some(&item_modifiers),
                predicates: Some(&predicates),
                bundle_set_contents: Some(&beichen_gameplay_world::containers::loot_bundle_set_contents),
                entity_components: Some(&loot_parts),
                this_entity: Some(&victim_info),
                attacker: attacker_info,
                direct_attacker: direct_info.as_ref().or(attacker_info),
                attacking_player: killer_info.as_ref(),
                damage_source: Some(&damage_info),
                origin: Some([pos.x, pos.y, pos.z]),
                raining: Some(raining),
                thundering: Some(thundering),
                day_time: Some(day_time),
                entity_score: Some(&score_fn),
                ..Default::default()
            };
            let mut seeded = mc_random::RandomSource::create(death_seed);
            let mut rng = beichen_gameplay_world::brushable::VanillaRng(&mut seeded);
            loot_tables.named_table_drops_with_enchantments(&roll_table, &roll_ctx, &enchantments, &mut rng)
        } else {
            let sequence = loot_tables.named_random_sequence(&roll_table);
            let mut stream = server.take_loot_stream(loot_level, sequence.as_deref());
            let drops = {
                let scoreboard = &server.players().scoreboard;
                let score_fn = |target: mc_loot::EntityTarget, obj: &str| {
                    let holder = match target {
                        mc_loot::EntityTarget::This => victim_holder.as_deref(),
                        mc_loot::EntityTarget::Attacker
                        | mc_loot::EntityTarget::DirectAttacker
                        | mc_loot::EntityTarget::AttackingPlayer => killer_holder.as_deref(),
                        _ => None,
                    };
                    holder.and_then(|h| scoreboard.score(h, obj)).map(|s| s.value)
                };
                let roll_ctx = LootContext {
                    item_modifiers: Some(&item_modifiers),
                    predicates: Some(&predicates),
                    bundle_set_contents: Some(&beichen_gameplay_world::containers::loot_bundle_set_contents),
                    entity_components: Some(&loot_parts),
                    this_entity: Some(&victim_info),
                    attacker: attacker_info,
                    direct_attacker: direct_info.as_ref().or(attacker_info),
                    attacking_player: killer_info.as_ref(),
                    damage_source: Some(&damage_info),
                    origin: Some([pos.x, pos.y, pos.z]),
                    raining: Some(raining),
                    thundering: Some(thundering),
                    day_time: Some(day_time),
                    entity_score: Some(&score_fn),
                    ..Default::default()
                };
                loot_tables.named_table_drops_with_enchantments(
                    &roll_table,
                    &roll_ctx,
                    &enchantments,
                    &mut stream.rng(),
                )
            };
            server.put_loot_stream(loot_level, stream);
            drops
        };
        // `Mob.dropFromLootTable` (`Mob`) clears the override once the death roll has run.
        if let Some(mob) = interact::mob_mut(server, eid) {
            mob.death_loot_table = None;
        }
        // `LootModifierListener.onEntityDeath` synthetic `LootGenerateEvent`
        // — the UHC loot modifiers rewrite the drop list.
        if server.listens(beichen_state::hooks::EventKind::Loot) {
            let tool = killer
                .and_then(|k| server.players().players.get(&k))
                .and_then(|p| p.inventory.slots[36 + p.inventory.selected as usize].0.clone());
            let table = roll_table.clone();
            let lightning = source.ty.name == "minecraft:lightning_bolt";
            let mut info = beichen_state::hooks::LootInfo {
                table: &table,
                killer,
                tool: tool.as_ref(),
                killed_by_lightning: lightning,
                victim_is_baby,
                drops: &mut drops,
            };
            let mut g = server.take_game_slot();
            if let Some(mode) = g.as_mut() {
                // The compiled mode's hook first, then the guests (a guest
                // sees the mode's rewritten list, matching how every other
                // bridged hook orders them).
                mode.on_loot(beichen_state::hooks::LootInfo {
                    table: info.table,
                    killer: info.killer,
                    tool: info.tool,
                    killed_by_lightning: info.killed_by_lightning,
                    victim_is_baby: info.victim_is_baby,
                    drops: info.drops,
                });
            }
            // Guest `loot-generate` — dispatched after the compiled mode's
            // hook, so a guest sees the mode's rewritten list.
            if let Some(mode) = g.as_mut() {
                mode.on_loot_with_host(server.as_host_ops_mut(), &mut info);
            }
            let _ = server.swap_game_slot(g);
        }
        loot_drops = drops;
    }
    // `EntityDeathEvent` on a non-player entity — the death-completion notification, fired once per death
    // before the drops spawn. The compiled hook and the guests see the pre-scatter list with the credited
    // killer: the scenario may append drops (the spawn-egg family), and a guest may replace the list.
    if server.listens(beichen_state::hooks::EventKind::MobDeath) {
        let killer = attacker.filter(|a| server.players().players.contains_key(a));
        let mut g = server.take_game_slot();
        if let Some(mode) = g.as_mut() {
            mode.on_mob_death(server.as_host_ops_mut(), eid, type_name, killer, &mut loot_drops);
        }
        let _ = server.swap_game_slot(g);
    }
    // The loot spawns at the death position (`LivingEntity.dropAllDeathLoot`, the loot half).
    for stack in loot_drops {
        entities::drop_item(server, eid, stack, true, 40);
    }
    // The equipment and the wither's star follow the loot, under the same `shouldDropLoot` gate.
    // `spawnAtLocation` of each equipment roll EMPTIES the live slot (`Mob`): a
    // corpse that kept the piece would let an already-open mount menu read it back out and hand
    // out a second copy of the same item.
    let mut cleared_equipment = false;
    if should_drop_loot {
        // `Mob.dropCustomDeathLoot` (`Mob`) — equipment drop
        // rolls. M0 mobs spawn unequipped, so this is a faithful port of the
        // unreachable branch (`processEquipmentDropChance`'s looting bonus is
        // applied from the killer's held stack).
        let looting = killer_enchantment_level("minecraft:looting");
        for slot in 0..8 {
            let chance = drop_chances[slot];
            if chance == 0.0
                || equipment[slot].is_empty()
                // `!EnchantmentHelper.has(itemStack, PREVENT_EQUIPMENT_DROP)` (`Mob`):
                // an actively cursed piece never drops, whatever the slot's chance says.
                || beichen_combat::health::prevents_equipment_drop(&equipment[slot])
            {
                continue;
            }
            // `isPreserved(slot)` reads the slot's own chance, before the looting bonus
            // (`Mob.dropCustomDeathLoot`): a guaranteed (`> 1.0`) piece drops intact.
            let preserved = chance > 1.0;
            let chance = chance + looting as f32 * 0.01;
            // `(killedByPlayer || preserved) && this.random.nextFloat() < chance`: the roll on the
            // mob's own `Entity.random` stream is only drawn once the first arm passes.
            if !(player_killed || preserved) {
                continue;
            }
            let roll = server.entity_random(eid).map(|r| r.next_f32());
            if roll.is_some_and(|r| r < chance) {
                let mut stack = equipment[slot].clone();
                // `if (!preserved && itemStack.isDamageableItem())`: the dropped piece is worn down to
                // `maxDamage - random.nextInt(1 + random.nextInt(max(maxDamage - 3, 1)))`.
                if !preserved && beichen_menu::is_damageable(&stack) {
                    if let Some(rng) = server.entity_random(eid) {
                        apply_random_drop_wear(&mut stack, &mut |n| rng.next_int(n));
                    }
                }
                entities::drop_item(server, eid, stack, true, 40);
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        mob.living.equipment[slot] = beichen_player::entity::living::empty_stack();
                    }
                }
                cleared_equipment = true;
            }
        }
        // `WitherBoss.dropCustomDeathLoot` (`WitherBoss`): after `super.dropCustomDeathLoot`,
        // `spawnAtLocation(level, NETHER_STAR)` and `setExtendedLifetime()` (`ItemEntity`: age -6000).
        if type_name == "minecraft:wither" {
            if let Some(item) = mc_data::item::Item::from_name(wither::NETHER_STAR) {
                let star = mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() };
                if let Some(star_eid) = entities::spawn_at_location(server, eid, star) {
                    if let Some(e) = server.entity_of_mut(star_eid) {
                        if let EntData::Item { age, .. } = &mut e.data {
                            *age = -6000;
                        }
                    }
                }
            }
        }
        // `Enderman.dropCustomDeathLoot` (`Enderman`): the carried block, after `super`'s equipment drops.
        if type_name == "minecraft:enderman" {
            enderman::drop_carried_block(server, eid);
        }
    }
    if cleared_equipment {
        // `setItemSlot(EMPTY)` dirties the equipment metadata (`SynchedEntityData.set`): viewers of
        // the dying corpse must see the piece disappear with the drop, not after a respawn.
        broadcast_mob_equipment(server, eid);
    }
    // `LivingEntity.dropEquipment` (`LivingEntity`) runs outside `shouldDropLoot`, so it ignores a
    // baby and MOB_DROPS. `AbstractHorse.dropEquipment` (`AbstractHorse`) spawns every storage item
    // that does not carry `PREVENT_EQUIPMENT_DROP`, and `AbstractChestedHorse.dropEquipment`
    // (`AbstractChestedHorse`) then spawns the chest block itself and clears the chest flag
    // (`setChest(false)`); a death with a chest deletes nothing. The clear dirties the chest metadata
    // bit (`SynchedEntityData.set`, `SynchedEntityData`; the boolean is metadata 19,
    // `AbstractChestedHorse`) so viewers see the chest leave the corpse.
    let chest_meta_before = server.entity_of(eid).and_then(|e| e.meta_value_at(19));
    let chested_drop = server.entity_of_mut(eid).and_then(|e| match &mut e.data {
        EntData::Mob(mob) => match &mut mob.variant {
            MobVariant::Donkey { chested, items, .. }
            | MobVariant::Mule { chested, items, .. }
            | MobVariant::Llama { chested, items, .. }
            | MobVariant::TraderLlama { chested, items, .. } => {
                Some((std::mem::replace(chested, false), std::mem::take(items)))
            }
            _ => None,
        },
        _ => None,
    });
    if let Some((had_chest, items)) = chested_drop {
        for stack in items {
            if stack.is_empty() || beichen_combat::health::prevents_equipment_drop(&stack) {
                continue;
            }
            entities::spawn_at_location(server, eid, stack);
        }
        if had_chest {
            if let Some(e) = server.entity_of_mut(eid) {
                e.push_meta_if_changed(19, chest_meta_before);
            }
            if let Some(chest) = mc_data::item::Item::from_name("minecraft:chest") {
                entities::spawn_at_location(
                    server,
                    eid,
                    mc_protocol::item::ItemStack { item: chest, count: 1, patch: Default::default() },
                );
            }
        }
    }
    // `CopperGolem.dropEquipment` (`CopperGolem`) calls `dropPreservedEquipment(level)`
    // (`Mob`), which is OUTSIDE `shouldDropLoot`: every equipment slot whose drop
    // chance is preserved (`DropChances.isPreserved`: `> 1.0`, `DropChances`, set by
    // `setGuaranteedDrop` when the golem offers its poppy, `OfferFlowerGoal`) spawns and
    // empties, whatever killed the golem and whatever MOB_DROPS says. A slot the equipment roll
    // above already dropped was emptied there, so nothing drops twice.
    if type_name == "minecraft:copper_golem" || type_name == "minecraft:fox" {
        let preserved: Vec<(usize, mc_protocol::item::ItemStack)> = server
            .entity_of(eid)
            .and_then(|e| match &e.data {
                EntData::Mob(mob) => Some(
                    (0..8)
                        .filter(|&slot| {
                            mob.living.drop_chances[slot] > 1.0
                                && !mob.living.equipment[slot].is_empty()
                        })
                        .map(|slot| (slot, mob.living.equipment[slot].clone()))
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        for (slot, stack) in preserved {
            entities::spawn_at_location(server, eid, stack);
            if let Some(e) = server.entity_of_mut(eid) {
                if let EntData::Mob(mob) = &mut e.data {
                    mob.living.equipment[slot] = beichen_player::entity::living::empty_stack();
                }
            }
            broadcast_mob_equipment(server, eid);
        }
    }
    // `Allay.dropEquipment` (`Allay`): the held stack spawns at the feet and
    // the slot empties, unless it carries `PREVENT_EQUIPMENT_DROP`. It runs AFTER the equipment roll
    // (`LivingEntity.dropAllDeathLoot`: `dropCustomDeathLoot` then `dropEquipment`), so it reads the
    // LIVE slot: a roll that already spawned the item left the slot empty and nothing drops twice.
    if type_name == "minecraft:allay" {
        // `this.inventory.removeAllItems().forEach(stack -> this.spawnAtLocation(level, stack))` (`Allay`),
        // before the main-hand stack.
        for stack in allay::remove_all_inventory_items(server, eid) {
            entities::spawn_at_location(server, eid, stack);
        }
        let held = server
            .entity_of(eid)
            .and_then(|e| match &e.data {
                EntData::Mob(mob) => Some(mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone()),
                _ => None,
            })
            .unwrap_or_else(beichen_player::entity::living::empty_stack);
        if !held.is_empty() && !beichen_combat::health::prevents_equipment_drop(&held) {
            entities::spawn_at_location(server, eid, held);
            if let Some(e) = server.entity_of_mut(eid) {
                if let EntData::Mob(mob) = &mut e.data {
                    mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = beichen_player::entity::living::empty_stack();
                }
            }
            broadcast_mob_equipment(server, eid);
        }
    }
    // `LivingEntity.createWitherRose(killer)` (`LivingEntity`): `killer` is `getKillCredit()`, the
    // last player who hurt the mob, else the last mob who did. A wither's kill leaves a rose.
    let wither_killed = killer.is_none()
        && server
            .entity_of(eid)
            .and_then(|e| match &e.data {
                EntData::Mob(mob) => mob.living.last_hurt_by_mob_uuid,
                _ => None,
            })
            .and_then(|uuid| server.find_entity_by_uuid(uuid))
            .is_some_and(|k| server.entity_of(k).is_some_and(|e| e.kind.type_name() == "minecraft:wither"));
    if wither_killed {
        create_wither_rose(server, eid);
    }

    // `gameEvent(ENTITY_DIE)` (`LivingEntity`), posted here where
    // the loot context is in scope. Each catalyst hit resolves in delivery
    // order (`CatalystListener.handleGameEvent`, `SculkCatalystBlockEntity
    //  Java`): the reward is `getExperienceReward` from this mob's
    // loot context, computed only while the experience is unconsumed, and the
    // first hit consumes it (`skipDropExperience`, `LivingEntity`).
    // `LivingEntity.shouldDropExperience` is per class (`loot::should_drop_experience`). A zombie-family
    // mob's `isBaby` is its own flag (`Zombie`), not `AgeableMob.age`, which zombies do not carry.
    let baby = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => {
                let zombie_family = matches!(
                    m.variant,
                    MobVariant::Zombie { .. }
                        | MobVariant::Husk { .. }
                        | MobVariant::Drowned { .. }
                        | MobVariant::ZombieVillager { .. }
                );
                m.variant.is_baby() || (!zombie_family && m.age < 0)
            }
            _ => false,
        })
        .unwrap_or(false);
    let drops = mc_loot::should_drop_experience(type_name, baby);
    let mut experience_consumed = server.entity_of(eid).map(|e| e.experience_consumed).unwrap_or(false);
    if let Some(e) = server.entity_of(eid) {
        let (feet, level) = (e.feet_pos(), e.level);
        // `SculkCatalystBlockEntity`'s `mob.getLastHurtByMob() instanceof
        // ServerPlayer` — the killer recorded in the last 100 ticks.
        let killer = match &e.data {
            EntData::Mob(m) => m.living.last_hurt_by_player.map(|(k, _)| k),
            _ => None,
        };
        let hits = beichen_world::sculk_catalyst::post_collect(
            &mut server.level_ctx(level),
            beichen_world::game_event::GameEvent::ENTITY_DIE,
            feet,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        for hit in hits {
            if experience_consumed {
                break;
            }
            // `getExperienceReward` → `Mob.getBaseExperienceReward` on the
            // mob's own `Entity.random` stream (`Mob`).
            let reward = match server.entity_random(eid) {
                Some(rng) => base_experience_reward(type_name, &loot_ctx, &mut |n| rng.next_int(n)),
                None => 0,
            };
            // `SculkCatalystBlockEntity`: the same branch that adds the cursors
            // (`shouldDropExperience() && experienceWouldDrop > 0`) awards the killer.
            if reward > 0 && drops && let Some(killer) = killer {
                beichen_gameplay_world::advancements::killed_mob_near_sculk_catalyst(server, killer, eid);
            }
            experience_consumed = beichen_world::sculk_catalyst::apply_hit(
                &mut server.level_ctx(level),
                hit,
                reward,
                drops,
            );
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.experience_consumed = experience_consumed;
    }
    // `dropExperience` (`LivingEntity`): player kill +
    // MOB_DROPS. `EntityDeathEvent.setDroppedExp(0)` suppression
    // (`InfestationNerf`) zeroes the award.
    let award_xp = if server.listens(beichen_state::hooks::EventKind::EntityDeath) {
        let mut g = server.take_game_slot();
        let award = g
            .as_mut()
            .map(|mode| mode.on_entity_death(server.as_host_ops_mut(), eid, type_name))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        award
    } else {
        true
    };
    // `dropExperience`'s `!wasExperienceConsumed()` gate (`LivingEntity`).
    if player_killed && mob_drops && award_xp && drops && !experience_consumed {
        // `Mob.getBaseExperienceReward` (`Mob`) draws
        // `1 + this.random.nextInt(3)` per equipment slot — the mob's own
        // `Entity.random` stream.
        let xp = match server.entity_random(eid) {
            Some(rng) => base_experience_reward(type_name, &loot_ctx, &mut |n| rng.next_int(n)),
            None => 0,
        };
        if xp > 0 {
            entities::spawn_experience_orb(server, level, pos, xp);
        }
    }
}

/// The random wear `Mob.dropCustomDeathLoot` puts on a non-guaranteed damageable
/// equipment drop: `setDamageValue(max - nextInt(1 + nextInt(max(max - 3, 1))))`,
/// clamped to `[0, max]` like `ItemStack.setDamageValue`. `next_int(n)` draws in `[0, n)`.
pub(crate) fn apply_random_drop_wear(stack: &mut ItemStack, next_int: &mut dyn FnMut(i32) -> i32) {
    let max = beichen_menu::max_damage(stack);
    if max <= 0 {
        return;
    }
    let inner = next_int((max - 3).max(1));
    let left = next_int(1 + inner);
    let damage = (max - left).clamp(0, max);
    stack.patch.set(mc_data::components::DAMAGE, mc_protocol::item::DataComponent::Int(damage));
}

/// `source.getEntity() instanceof LivingEntity`: the causing entity is known, or the
/// source carries the player / living-non-player flag (mob melee builds its source
/// with `causing: None` and the flag).
pub(crate) fn source_has_living_causer(source: &DamageSource<'_>) -> bool {
    source.causing.is_some() || source.causing_is_player || source.causing_is_living_non_player
}

#[cfg(test)]
mod drop_and_causer_tests {
    use super::*;

    fn bow() -> ItemStack {
        ItemStack { item: mc_data::item::Item::from_name("minecraft:bow").expect("bow"), count: 1, patch: Default::default() }
    }

    #[test]
    fn random_drop_wear_follows_the_nested_roll() {
        let mut stack = bow();
        assert!(beichen_menu::is_damageable(&stack), "a bow takes the drop wear");
        let max = beichen_menu::max_damage(&stack);
        assert_eq!(max, 384);
        // `nextInt(381)` -> 200, then `nextInt(201)` -> 37: 37 durability left.
        let mut draws = vec![200, 37].into_iter();
        let mut bounds = Vec::new();
        apply_random_drop_wear(&mut stack, &mut |n| {
            bounds.push(n);
            draws.next().unwrap()
        });
        assert_eq!(bounds, vec![381, 201]);
        assert_eq!(beichen_menu::damage(&stack), 384 - 37);
    }

    #[test]
    fn random_drop_wear_never_leaves_the_valid_range() {
        let mut stack = bow();
        apply_random_drop_wear(&mut stack, &mut |_| 0);
        assert_eq!(beichen_menu::damage(&stack), 384, "worst roll leaves 0 durability (vanilla allows it)");
        let mut stack = bow();
        apply_random_drop_wear(&mut stack, &mut |n| n - 1);
        assert!(beichen_menu::damage(&stack) >= 0);
    }

    #[test]
    fn non_damageable_stacks_are_untouched() {
        let mut stick =
            ItemStack { item: mc_data::item::Item::from_name("minecraft:stick").expect("stick"), count: 1, patch: Default::default() };
        apply_random_drop_wear(&mut stick, &mut |_| panic!("no draw for an undamageable item"));
        assert_eq!(beichen_menu::damage(&stick), 0);
    }

    #[test]
    fn living_causer_counts_flagged_mob_melee() {
        let mut src = beichen_combat::health::mk_simple_source("minecraft:mob_attack");
        assert!(!source_has_living_causer(&src));
        src.causing_is_living_non_player = true;
        assert!(source_has_living_causer(&src));
        let mut src = beichen_combat::health::mk_simple_source("minecraft:drown");
        assert!(!source_has_living_causer(&src));
        src.causing_is_player = true;
        assert!(source_has_living_causer(&src));
    }
}

/// `EntityEquipment` slot entry (`ItemStack.EMPTY` → `None`).
pub(crate) fn equip(equipment: &[ItemStack; 8], slot: usize, chance: f32) -> Option<EquippedItem<'_>> {
    let stack = &equipment[slot];
    if stack.is_empty() {
        return None;
    }
    Some(EquippedItem {
        stack,
        drop_chance: chance,
    })
}

/// `EntityInfo` view of an online player (killer / last damage player).
/// Every borrowed field is a `'static` literal or owned value, so the view
/// never borrows the server.
/// `DamageSource.getDirectEntity()` as an `EntityInfo` for `KilledTrigger`'s
/// `killing_blow.direct_entity` predicate. A projectile kill answers the
/// PROJECTILE (that is what `nether/return_to_sender` tests: `direct =
/// minecraft:fireball`, `VanillaNetherAdvancements`); a melee kill
/// answers the killer. `source.direct` is the authority — only when it names no
/// resolvable type does this fall back to the killer.
pub fn direct_entity_info<'a>(
    server: &beichen_state::ServerState,
    source: &mc_rules::damage::DamageSource<'a>,
    killer_info: Option<&'a EntityInfo<'a>>,
) -> Option<EntityInfo<'a>> {
    let direct = source.direct.as_ref()?;
    let name = direct.entity_type_name?;
    // A player direct entity IS the killer (melee); reuse their info rather
    // than rebuilding it.
    if direct.is_player {
        return killer_info.map(|k| EntityInfo {
            type_name: k.type_name,
            is_living: k.is_living,
            pos: k.pos,
            xp_level: k.xp_level,
            spectator: k.spectator,
            enchantment_level: k.enchantment_level,
            equipment: EntityEquipment {
                head: k.equipment.head,
                chest: k.equipment.chest,
                legs: k.equipment.legs,
                feet: k.equipment.feet,
                body: k.equipment.body,
                mainhand: k.equipment.mainhand,
                offhand: k.equipment.offhand,
                saddle: k.equipment.saddle,
            },
            ..Default::default()
        });
    }
    let _ = server;
    Some(EntityInfo {
        type_name: Some(name),
        is_living: false,
        ..Default::default()
    })
}

pub fn player_entity_info(server: &beichen_state::ServerState, eid: i32) -> Option<EntityInfo<'static>> {
    let p = server.players().players.get(&eid)?;
    Some(EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        xp_level: p.xp_level,
        spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
        pos: Some([p.pos.x, p.pos.y, p.pos.z]),
        ..Default::default()
    })
}

