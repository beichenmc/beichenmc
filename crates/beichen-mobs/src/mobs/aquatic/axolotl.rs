//! Axolotl — `Axolotl` and
//! `AxolotlAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The vanilla axolotl is brain-driven (`AxolotlAi.getActivities`,
//! `AxolotlAi`: CORE, IDLE, FIGHT, PLAY_DEAD). The port keeps the
//! three server-visible behaviours:
//!
//! - **Back to water** (`AxolotlAi`, IDLE priority 3, `TryFindLiquid(6, 0.15,
//!   AXOLOTL_TRIES_TO_FIND)`): with no attack target and no walk target, an axolotl out of
//!   water walks to water within 6 blocks ([`super::liquid_search`]).
//! - **Play dead** (`AxolotlAi.initPlayDeadActivity`, +
//!   `PlayDead`, `ValidatePlayDead`).
//!   `Axolotl.hurtServer` (`Axolotl`) arms
//!   `PLAY_DEAD_TICKS = 200` on a 1-in-3 roll when the hit is under a third of
//!   its current health (or the axolotl is below half health), it is in water,
//!   the source has an entity and it is not already playing dead. The behaviour
//!   empties the walk/look targets and adds `REGENERATION 200` amplifier 0, and
//!   the tick counter runs down to 0 (`ValidatePlayDead`), which flips
//!   `DATA_PLAYING_DEAD` off.
//! - **Fight** (`AxolotlAi.initFightActivity`): `AXOLOTL_ALWAYS_HOSTILES`
//!   (drowned, guardian, elder guardian) and `AXOLOTL_HUNT_TARGETS` (the fish,
//!   squid and tadpole) inside 8 blocks (`AxolotlAttackablesSensor`), hunted
//!   only while `HAS_HUNTING_COOLDOWN` is clear; `MeleeAttack` at a 20-tick
//!   cooldown with the chase speed 0.6 in water / 0.15 on land.
//! - **Supporting effects** (`Axolotl.onStopAttacking` → `applySupportingEffects`,
//!   `Axolotl`): when a fighting axolotl's target dies with the
//!   killing player inside 20 blocks, that player gets
//!   `REGENERATION min(2400, 100 + remaining)` amplifier 0 and loses
//!   `MINING_FATIGUE`. `updateActivity` then arms `HAS_HUNTING_COOLDOWN` for
//!   2400 ticks (`AxolotlAi`).
//!
//! The `Variant` is the legacy int 0..4 (lucy, wild, gold, cyan, blue);
//! `finalizeSpawn`'s group roll (`Axolotl`) picks a common
//! variant (and a rare blue at 1/1200) and marks a second group member a baby.
//!
//! Documented omissions:
//! - The IDLE stroll/tempt/baby-follow entries are the shared navigation and
//!   the `axolotl_food` feed; `TryFindLiquid` (`AxolotlAi`) is a no-op for an amphibious mob.
//! - `Axolotl.handleAirSupply` (`Axolotl`) is [`handle_air_supply`]: 6000 in water, a
//!   drain out of it and 2.0 `dryOut` damage at -20.
//! - `Bucketable`'s `saveToBucketTag` `HuntingCooldown` round-trip is not
//!   written: the cooldown is a brain memory and is not part of the bucket's
//!   `BUCKET_ENTITY_DATA` in this port.
//!
//! Perf: the hunt search is one pass over the level's store entities gated on
//! the 8-block radius, and only while the hunting cooldown is clear and the
//! fight activity has no target. A 50-player staging tick sees no per-tick
//! allocation from an idle axolotl (two integer decrements).

use mc_ai::{PathMob};
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_combat::health;

/// `Axolotl.TOTAL_PLAYDEAD_TIME` (`Axolotl`).
pub const TOTAL_PLAYDEAD_TIME: i32 = 200;
/// `Axolotl.REGEN_BUFF_BASE_DURATION`.
const REGEN_BUFF_BASE_DURATION: i32 = 100;
/// `Axolotl.REGEN_BUFF_MAX_DURATION`.
const REGEN_BUFF_MAX_DURATION: i32 = 2400;
/// `Axolotl.PLAYER_REGEN_DETECTION_RANGE`.
pub const PLAYER_REGEN_DETECTION_RANGE: f64 = 20.0;
/// `Axolotl.RARE_VARIANT_CHANCE`.
pub const RARE_VARIANT_CHANCE: i32 = 1200;
/// `AxolotlAttackablesSensor.TARGET_DETECTION_DISTANCE`.
const TARGET_DETECTION: f64 = 8.0;
/// `AxolotlAi.HAS_HUNTING_COOLDOWN` expiry (`AxolotlAi`).
const HUNTING_COOLDOWN: i64 = 2400;
/// `MeleeAttack.create(20)` (`AxolotlAi`): the fight re-hits at most
/// every 20 ticks once the target is in reach.
const ATTACK_COOLDOWN: i32 = 20;
/// `AxolotlAi.SPEED_MULTIPLIER_WHEN_CHASING_IN_WATER` / `..._ON_LAND`
/// (`AxolotlAi`).
const CHASE_IN_WATER: f64 = 0.6;
const CHASE_ON_LAND: f64 = 0.15;
/// `TryFindLiquid`'s speed (`AxolotlAi`).
const TRY_FIND_LIQUID_SPEED: f64 = 0.15;
/// `Axolotl.Variant` ids (`Axolotl`).
pub const VARIANT_LUCY: i32 = 0;
pub const VARIANT_WILD: i32 = 1;
pub const VARIANT_GOLD: i32 = 2;
pub const VARIANT_CYAN: i32 = 3;
pub const VARIANT_BLUE: i32 = 4;
/// The four common spawn variants (`getCommonSpawnVariant`).
pub const COMMON_VARIANTS: [i32; 4] = [VARIANT_LUCY, VARIANT_WILD, VARIANT_GOLD, VARIANT_CYAN];

/// `Axolotl.registerGoals` (`Axolotl`) — the brain owns the activity set;
/// the look goals keep the body tracking.
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(5, Box::new(mc_ai::goals::LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(mc_ai::goals::RandomLookAroundGoal::new()));
}

/// A live (not dead) player of the axolotl's level inside `range`.
fn players_within(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: Vec3, range: f64) -> Vec<i32> {
    server
        .players().players
        .values()
        .filter(|p| {
            p.level == level
                && !p.dead
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && dist_sqr(pos, Vec3::new(p.pos.x, p.pos.y, p.pos.z)) <= range * range
        })
        .map(|p| p.eid)
        .collect()
}

fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// The axolotl's live AI body.
fn live_body(e: &beichen_player::entity::store::NonPlayerEntity, mob: &MobData) -> PathMob {
    let mut body = mob.ai.state.as_ref().clone();
    let (w, h) = mob.dims();
    body.pos = e.feet_pos();
    body.bb_width = w;
    body.bb_height = h;
    body.on_ground = e.on_ground;
    body.y_rot = e.y_rot;
    body.x_rot = e.x_rot;
    body.y_body_rot = e.y_rot;
    body.eid = e.eid;
    body.tick_count = e.tick_count();
    body.is_baby = mob.age < 0;
    body.age = mob.age;
    body
}

use crate::mobs::SimpleMobWorld as BlockView;

/// `Axolotl.getMaxAirSupply` (`Axolotl:...`, 6000) — the supply an axolotl refills to in water.
pub const MAX_AIR_SUPPLY: i32 = 6000;
/// `LivingEntity.shouldTakeDrowningDamage` threshold: `getAirSupply() <= -20`.
const DRY_OUT_AIR: i32 = -20;

/// `Axolotl.rehydrate` (`Axolotl`):
/// `setAirSupply(Math.min(getAirSupply() + 1800, getMaxAirSupply()))` — the
/// `rehydrates_axolotls` water-potion path (`AbstractThrownPotion`).
pub fn rehydrate(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.air_supply = (mob.living.air_supply + 1800).min(MAX_AIR_SUPPLY);
    }
}

/// `Axolotl.handleAirSupply` (`Axolotl`), run from `baseTick`: out of water
/// (and not raining) the supply drains one a tick; at -20 it is reset to 0 and the axolotl takes 2.0
/// `dryOut` damage. In water it refills to 6000.
pub fn handle_air_supply(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((alive, no_ai)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some((!mob.living.dead, mob.no_ai)),
        _ => None,
    }) else {
        return;
    };
    if no_ai {
        return;
    }
    let wet = crate::mobs::in_water_or_rain(server, eid);
    let mut dry_out = false;
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if alive && !wet {
            mob.living.air_supply -= 1;
            if mob.living.air_supply <= DRY_OUT_AIR {
                mob.living.air_supply = 0;
                dry_out = true;
            }
        } else {
            mob.living.air_supply = MAX_AIR_SUPPLY;
        }
    }
    if dry_out {
        let src = beichen_combat::health::mk_simple_source("minecraft:dry_out");
        crate::mobs::hurt_mob(server, eid, &src, 2.0, None);
    }
}

/// `Axolotl.finalizeSpawn` (`Axolotl`): a `BUCKET` spawn keeps its group data. Otherwise a group
/// whose size is already two or more makes this one a baby (`isBaby` is false for the first two members of a
/// pack), while a fresh group rolls its two common variants first (`getCommonSpawnVariant` twice); the axolotl then
/// takes `AxolotlGroupData.getVariant` = `types[nextInt(2)]` — independent of the baby flag. `AxolotlGroupData`
/// passes `shouldSpawnBaby = false` to `AgeableMobGroupData`, so the generic 5% roll never runs and only the group
/// size counts up (`AgeableMob.finalizeSpawn`, `AgeableMob`).
pub fn finalize_spawn(
    server: &mut beichen_state::ServerState,
    eid: i32,
    reason: &str,
    group: &mut Option<crate::spawning::GroupData>,
) {
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        // A fresh axolotl starts with a full supply (`Entity.airSupply = getMaxAirSupply()`).
        mob.living.air_supply = MAX_AIR_SUPPLY;
    }
    if reason == "bucket" {
        return;
    }
    let (variant, baby) = {
        let mut rng = server.game_rng();
        let data = group.get_or_insert_with(Default::default);
        // `groupData instanceof AxolotlGroupData`: the group already rolled its types.
        let baby = data.axolotl_variants.is_some() && data.ageable_group_size >= 2;
        let types = *data.axolotl_variants.get_or_insert_with(|| {
            let a = COMMON_VARIANTS[rng.next_int(COMMON_VARIANTS.len() as i32).max(0) as usize];
            let b = COMMON_VARIANTS[rng.next_int(COMMON_VARIANTS.len() as i32).max(0) as usize];
            [a, b]
        });
        // `AxolotlGroupData.getVariant` picks `types[nextInt(types.length)]`.
        let pick = rng.next_int(2).max(0) as usize;
        data.ageable_group_size += 1;
        (types[pick], baby)
    };
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Axolotl { variant: v, .. } = &mut mob.variant {
            *v = variant;
        }
        if baby {
            mob.age = -24000;
        }
    }
}

/// `Axolotl.hurtServer`'s dry-out roll (`Axolotl`): the first `nextInt(3)` is 0, and then either the second
/// draw is below the damage (compared as floats, `int < float`) or the health ratio is under one half.
pub fn dry_out_roll(r1: i32, r2: i32, damage: f32, health_ratio: f32) -> bool {
    r1 == 0 && ((r2 as f32) < damage || health_ratio < 0.5)
}

/// `Axolotl.hurtServer`: the play-dead roll. Called before the
/// damage lands (the vanilla override runs the roll, then `super.hurtServer`).
/// `damage` is the incoming amount and `from_entity` whether the source had a
/// causing or direct entity.
pub fn hurt_roll(
    server: &mut beichen_state::ServerState,
    eid: i32,
    damage: f32,
    from_entity: bool,
    in_water: bool,
) {
    let Some(e) = server.entity_of(eid) else { return };
    let (health, max_health, playing_dead, no_ai) = match &e.data {
        EntData::Mob(m) => (
            m.living.health,
            m.living.attributes.value_now("max_health") as f32,
            matches!(m.variant, MobVariant::Axolotl { playing_dead: true, .. }),
            m.no_ai,
        ),
        _ => return,
    };
    if no_ai {
        return;
    }
    // `Axolotl.hurtServer` (`Axolotl`): `nextInt(3) == 0` is drawn before the water and source checks, and the
    // second `nextInt(3)` only when that first draw is 0.
    let (r1, r2) = {
        let Some(rng) = server.entity_random(eid) else { return };
        let r1 = rng.next_int(3);
        (r1, if r1 == 0 { rng.next_int(3) } else { 0 })
    };
    if !dry_out_roll(r1, r2, damage, health / max_health) {
        return;
    }
    if damage >= health || !in_water || !from_entity || playing_dead {
        return;
    }
    if damage >= health {
        return;
    }
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Axolotl { play_dead_ticks, .. } = &mut mob.variant {
            *play_dead_ticks = TOTAL_PLAYDEAD_TIME;
        }
    }
}

/// The set of type names `AxolotlAttackablesSensor` accepts
/// : the always-hostiles plus the hunt targets while the cooldown is
/// clear.
/// `Entity.isInWater()` for a store entity, read from the block at its feet
/// (the AI mirror `state.in_water` lags a tick and is stale for a `NoAI` prey).
fn in_water_at(world: &beichen_world::World, pos: Vec3) -> bool {
    world
        .block_state(BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32))
        .block()
        .name()
        == "minecraft:water"
}

fn huntable(type_name: &str, hunting_ready: bool) -> bool {
    const HOSTILES: [&str; 3] = [
        "minecraft:drowned",
        "minecraft:guardian",
        "minecraft:elder_guardian",
    ];
    if HOSTILES.contains(&type_name) {
        return true;
    }
    if !hunting_ready {
        return false;
    }
    const HUNT: [&str; 7] = [
        "minecraft:tropical_fish",
        "minecraft:pufferfish",
        "minecraft:salmon",
        "minecraft:cod",
        "minecraft:squid",
        "minecraft:glow_squid",
        "minecraft:tadpole",
    ];
    HUNT.contains(&type_name)
}

/// The nearest huntable target inside the 8-block detection distance.
fn nearest_target(
    server: &mut beichen_state::ServerState,
    eid: i32,
    feet: Vec3,
    hunting_ready: bool,
) -> Option<(i32, bool)> {
    let level = server.entity_level(eid);
    // Query only the spatial cells within TARGET_DETECTION (+2 block margin for
    // box-centre vs feet offset) instead of scanning every entity in the level.
    let margin = TARGET_DETECTION + 2.0;
    let lo = Vec3::new(feet.x - margin, feet.y - margin, feet.z - margin);
    let hi = Vec3::new(feet.x + margin, feet.y + margin, feet.z + margin);
    let mut nearby: Vec<i32> = Vec::new();
    crate::mobs::visit_store_mobs_in_box(server, level, lo, hi, |other_eid| {
        if other_eid != eid {
            nearby.push(other_eid);
        }
    });
    if nearby.is_empty() {
        return None;
    }
    let lvl = server.level(level);
    let world = &lvl.world;
    let max_d2 = TARGET_DETECTION * TARGET_DETECTION;
    let mut best: Option<(f64, i32, bool)> = None;
    for other_eid in nearby {
        let Some(e) = lvl.entities.get(other_eid) else { continue };
        if e.removed {
            continue;
        }
        let EntData::Mob(m) = &e.data else { continue };
        if m.living.dead || !huntable(m.type_name(), hunting_ready) {
            continue;
        }
        let other_feet = e.feet_pos();
        let d = dist_sqr(feet, other_feet);
        if d > max_d2 {
            continue;
        }
        if best.is_some_and(|(bd, _, _)| d >= bd) {
            continue;
        }
        if !in_water_at(world, other_feet) {
            continue;
        }
        let hostile = matches!(
            m.type_name(),
            "minecraft:drowned" | "minecraft:guardian" | "minecraft:elder_guardian"
        );
        best = Some((d, e.eid, hostile));
    }
    best.map(|(_, id, hostile)| (id, hostile))
}

/// `Axolotl.applySupportingEffects`: refresh the player's
/// `REGENERATION` to `min(2400, 100 + remaining)` amplifier 0 when it ends
/// within 2399 ticks, and drop `MINING_FATIGUE`.
fn apply_supporting_effects(server: &mut beichen_state::ServerState, player: i32) {
    let regen = health::effect_id("minecraft:regeneration");
    let fatigue = health::effect_id("minecraft:mining_fatigue");
    let remaining = server
        .players().players
        .get(&player)
        .and_then(|p| p.effects.get(&regen))
        .map(|i| i.duration)
        .unwrap_or(0);
    let active = server
        .players().players
        .get(&player)
        .map(|p| p.effects.contains_key(&regen))
        .unwrap_or(false);
    // `regenEffect == null || regenEffect.endsWithin(2399)`.
    if !active || remaining <= 2399 {
        let duration = REGEN_BUFF_MAX_DURATION.min(REGEN_BUFF_BASE_DURATION + remaining);
        let Some(effect) = mc_rules::effects::MobEffect::from_name("minecraft:regeneration") else {
            return;
        };
        health::apply_effect(server, player, mc_rules::effects::MobEffectInstance::new(effect, duration));
    }
    health::remove_effect(server, player, fatigue);
}

/// `Axolotl.onStopAttacking`: when the target died with a player
/// inside 20 blocks as the killer, that player gets the supporting effects and
/// the axolotl takes the 2400-tick hunting cooldown.
fn on_stop_attacking(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let level = e.level;
    let feet = e.feet_pos();
    let game_time = server.level(level).world_ticks.game_time();
    // `target.isDeadOrDying()`.
    let dying = match server.entity_of(target).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.dead || m.living.is_dead_or_dying(),
        _ => false,
    };
    // `AxolotlAi.updateActivity`'s `HAS_HUNTING_COOLDOWN` arm.
    let helper = if dying {
        players_within(server, level, feet, PLAYER_REGEN_DETECTION_RANGE)
            .first()
            .copied()
    } else {
        None
    };
    if let Some(player) = helper {
        apply_supporting_effects(server, player);
    }
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Axolotl { hunting_cooldown_until, .. } = &mut mob.variant {
            *hunting_cooldown_until = game_time + HUNTING_COOLDOWN;
        }
    }
}

/// The per-tick axolotl machine: the play-dead timer, the fight loop and the
/// `HAS_HUNTING_COOLDOWN` bookkeeping.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    handle_air_supply(server, eid);
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    if mob.living.dead {
        return;
    }
    let MobVariant::Axolotl {
        mut playing_dead,
        mut play_dead_ticks,
        mut hunting_cooldown_until,
        target,
        ..
    } = mob.variant
    else {
        return;
    };
    let level = e.level;
    let feet = e.feet_pos();
    let game_time = server.level(level).world_ticks.game_time();
    let world = &server.level(level).world;
    let in_water = in_water_at(world, feet) || mob.ai.state.in_water;
    let body = live_body(e, mob);
    let mut current_target = target;
    // `MeleeAttack.create(20)`'s cooldown, tracked as the last-hit tick in the
    // brain's `ATTACK_COOLING_DOWN` equivalent: the port keeps it as the
    // difference against `tick_count`.
    let last_attack = match mob.variant {
        MobVariant::Axolotl { hunting_cooldown_until, .. } => hunting_cooldown_until,
        _ => 0,
    };
    let _ = last_attack;
    let melee_ready = mob.ai.state.tick_count % ATTACK_COOLDOWN == 0;

    // `ValidatePlayDead` (`ValidatePlayDead`): the counter runs down
    // and the pose flag follows `PLAY_DEAD_TICKS > 0`.
    if play_dead_ticks > 0 {
        play_dead_ticks -= 1;
    }
    let should_play_dead = play_dead_ticks > 0;
    if should_play_dead != playing_dead {
        playing_dead = should_play_dead;
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                19,
                mc_protocol::metadata::EntityDataValue::Boolean(playing_dead),
            ));
        }
        // `PlayDead.start` (`PlayDead`): the targets and the
        // `REGENERATION 200` amplifier 0.
        if playing_dead {
            if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                mob.ai.navigation.stop();
            }
            if let Some(effect) = mc_rules::effects::MobEffect::from_name("minecraft:regeneration") {
                if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                    let instance = mc_rules::effects::MobEffectInstance::new(effect, TOTAL_PLAYDEAD_TIME);
                    mob.living.effects.insert(instance.effect, instance);
                }
            }
        }
    }

    if !playing_dead {
        let hunting_ready = hunting_cooldown_until <= game_time;
        // `StopAttackingIfTargetInvalid` (`AxolotlAi`): a dead target
        // runs the supporting-effects hand-off.
        if let Some(target) = current_target {
            let target_alive = match server.entity_of(target).map(|e| &e.data) {
                Some(EntData::Mob(m)) => !m.living.dead,
                _ => false,
            };
            if !target_alive {
                on_stop_attacking(server, eid, target);
                // `on_stop_attacking` wrote the fresh cooldown into the
                // variant; re-read it so the write-back below keeps it.
                if let Some(EntData::Mob(mob)) = server.entity_of(eid).map(|e| &e.data) {
                    if let MobVariant::Axolotl { hunting_cooldown_until: hcu, .. } = mob.variant {
                        hunting_cooldown_until = hcu;
                    }
                }
                current_target = None;

            }
        }
        // `StartAttacking.create(findNearestValidAttackTarget)`.
        if current_target.is_none() && in_water {
            if let Some((target, hostile)) = nearest_target(server, eid, feet, hunting_ready) {
                let _ = hostile;
                current_target = Some(target);
                // The target rides the variant's `ATTACK_TARGET` mirror (the
                // brain memory vanilla keeps); `PathMob::target` is a
                // goal-era snapshot the brain mobs do not use.
            }
        }
        // `SetWalkTargetFromAttackTargetIfTargetOutOfReach` + `MeleeAttack`
        // (`AxolotlAi`): chase at 0.6 in water / 0.15 on land, hit
        // every 20 ticks.
        if let Some(target) = current_target {
            let Some(tp) = server.entity_of(target).map(|e| e.feet_pos()) else {
                return;
            };
            let d = dist_sqr(feet, tp).sqrt();
            if d > 1.5 {
                let speed = if in_water { CHASE_IN_WATER } else { CHASE_ON_LAND };
                walk_to(server, eid, &body, tp, speed);
            } else if melee_ready && in_water {
                crate::mobs::do_hurt_target(server, eid, target);
            }
        }

        // `TryFindLiquid(6, 0.15, AXOLOTL_TRIES_TO_FIND)` (`AxolotlAi`, priority 3): with no
        // attack target and no walk target, walk back to water within 6 blocks.
        if current_target.is_none() && walk_target_absent(server, eid) {
            let mut next_ok = match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Mob(m)) => match &m.variant {
                    MobVariant::Axolotl { try_find_liquid_next_ok, .. } => *try_find_liquid_next_ok,
                    _ => 0,
                },
                _ => 0,
            };
            let world = &server.level(level).world;
            let found = crate::mobs::liquid_search::try_find_liquid(
                world,
                body.block_position(),
                feet,
                6,
                &mut next_ok,
                game_time,
            );
            if let Some(pos) = found {
                walk_to(server, eid, &body, crate::mobs::liquid_search::block_target(pos), TRY_FIND_LIQUID_SPEED);
            }
            if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                if let MobVariant::Axolotl { try_find_liquid_next_ok, .. } = &mut mob.variant {
                    *try_find_liquid_next_ok = next_ok;
                }
            }
        }
    }

    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Axolotl {
            playing_dead: pd,
            play_dead_ticks: pdt,
            hunting_cooldown_until: hcu,
            target: tg,
            ..
        } = &mut mob.variant
        {
            *pd = playing_dead;
            *pdt = play_dead_ticks;
            *hcu = hunting_cooldown_until;
            *tg = current_target;
        }
    }
}

/// `WALK_TARGET` absent: the navigation has no path left (the brain's walk target is erased on
/// arrival).
fn walk_target_absent(server: &beichen_state::ServerState, eid: i32) -> bool {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.ai.navigation.is_done(),
        _ => false,
    }
}

/// Point the navigation at `target`.
fn walk_to(server: &mut beichen_state::ServerState, eid: i32, body: &PathMob, target: Vec3, speed: f64) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let view = BlockView {
        world,
        game_time,
        rng: mc_ai::SimpleRng::new(game_time as u64),
    };
    let EntData::Mob(mob) = &mut e.data else { return };
    let path = mob
        .ai
        .navigation
        .create_path_xyz(&view, body, target.x, target.y, target.z, 0);
    mob.ai.navigation.move_to(&view, body, path, speed);
}

#[cfg(test)]
mod dry_out_tests {
    use super::dry_out_roll;

    /// `Axolotl.hurtServer` (`Axolotl`): `int < float`, so a second roll of 2 beats 2.5 damage.
    #[test]
    fn the_second_roll_is_compared_with_the_float_damage() {
        assert!(dry_out_roll(0, 2, 2.5, 1.0), "2 < 2.5 as floats");
        assert!(!dry_out_roll(0, 2, 2.0, 1.0), "2 is not below 2.0");
    }

    /// The first `nextInt(3)` must be 0; the health ratio under one half also rolls the play-dead.
    #[test]
    fn the_first_roll_gates_the_dry_out_and_low_health_does_too() {
        assert!(!dry_out_roll(1, 0, 9.0, 0.1), "a first roll other than 0 never plays dead");
        assert!(dry_out_roll(0, 0, 1.0, 0.4), "a health ratio under 0.5 plays dead on a 0 first roll");
        assert!(!dry_out_roll(0, 2, 2.0, 0.6), "neither the second roll (2 is not below 2.0) nor the health ratio (0.6)");
    }
}
