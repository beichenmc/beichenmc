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
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

/// `LivingEntity.DEATH_DURATION` (`LivingEntity`).
pub(crate) const DEATH_DURATION: i32 = 20;
/// `LivingEntity.hurtDuration` on a full hit (`LivingEntity`).
pub(crate) const HURT_DURATION: i32 = 10;

/// One mob tick — `checkDespawn` → `Entity.tick` (`LivingEntity.baseTick`,
/// timers, death) → `Mob.serverAiStep` → `travel` → post-travel, in vanilla's
/// order. An EAR-inactive entity takes `inactiveTick()` instead of the whole
/// `tick()` (`0005-Entity-Activation-Range-2.0.patch`, `ServerLevel.tickNonPassenger`).
pub fn tick_mob(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    if !server.core().features.contains(Feature::Mobs) {
        return;
    }
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `ServerLevel.tick`'s per-entity `checkDespawn` (`ServerLevel`).
    // Paper keeps it in `ServerLevel.tick` for every entity, so it runs ahead
    // of the activation gate.
    check_despawn(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `ServerLevel.tickNonPassenger` (`ServerLevel`):
    // `entity.setOldPosAndRot(); entity.tickCount++; profiler.push(…);
    // entity.tick();` — and Paper's `0005-Entity-Activation-Range-2.0.patch`
    // splits at the same point (`checkIfActive` first, then `tick()` or
    // `inactiveTick()`). So `tickCount++` sits on the ENTRY path, ahead of the
    // active/inactive decision and ahead of every `travel` override.
    //
    // It used to live at the tail of `travel`, which only held while `travel`
    // ran on every mob: `checkIfActive`'s spawn grace is
    // `entity.tickCount < 20 * 10`, so a mob that never reaches `travel` froze
    // its own counter below 200 and stayed permanently "brand new" — always
    // active. That is exactly what the `NoAI` travel gate
    // (`LivingEntity.aiStep`, `LivingEntity`, `Mob.isEffectiveAi`
    // `Mob`) exposed: a `{NoAI:1b}` vehicle stopped bumping and
    // so granted its whole ride chain immunity to the activation gate forever.
    if let Some(e) = server.entity_of_mut(eid) {
        e.bump_tick();
    }
    // `ServerLevel.tickNonPassenger` → `checkIfActive`: an inactive entity
    // runs `inactiveTick()` in place of `tick()`. A passenger has no decision
    // of its own (`tickPassenger(…, isActive)` takes its root's).
    if !ear_tick_active(server, eid, level) {
        if beichen_gameplay_world::passengers::vehicle_of(server, eid).is_some() {
            // `tickPassenger`'s inactive arm: `setDeltaMovement(ZERO)`; the
            // seat position comes from `passengers::tick_riders`.
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::ZERO;
            }
        }
        mob_inactive_step(server, eid, level);
        return;
    }
    // `Mob.tick`'s control-flag refresh (`Mob`):
    // `if (!level().isClientSide() && this.tickCount % 5 == 0)
    // this.updateControlFlags();` — the `Mob.updateControlFlags` defaults
    // (`Mob`) plus the `Ravager` override
    // (`Ravager`) that keeps a ridden ravager's goals off while a
    // non-raider mob steers it.
    if server.entity_of(eid).map(|e| e.tick_count()).unwrap_or(0) % 5 == 0 {
        update_control_flags(server, eid);
    }
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // Per-type `tick()` prologue (`Creeper.tick`'s fuse).
    pre_tick(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    living_base_tick(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    mob_ai_step(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `LivingEntity.aiStep` gates `travel` on `isEffectiveAi()`
    // (`LivingEntity`), and `Mob` narrows that predicate to
    // `super.isEffectiveAi() && !this.isNoAi()` (`Mob`). So a
    // `{NoAI:1b}` mob on a dedicated server never travels: no gravity, no
    // drag, no collision resolution. Oracle check (`tools/lockstep` scenario
    // `mob_fall_noai`): a NoAI zombie at y 221 holds its Pos and a zero Motion
    // for every stepped tick, while the same body without `NoAI` falls.
    //
    // The `travelRidden` arm of the same `if` is separate (a controlling
    // player passenger travels regardless of `NoAI`), so a mob carrying a
    // player still runs `travel` and reaches its `travel_rodden` arms.
    // `LivingEntity.aiStep`'s `travel` prologue
    // (`LivingEntity`): `if (isFallFlying()) updateFallFlying();`
    // runs after `serverAiStep` and before the movement itself, and the
    // `LivingEntity.tick` tail advances `fallFlyTicks` on a
    // gliding tick (the hook reads `fallFlyTicks + 1`).
    let gliding = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(m) if m.living.fall_flying))
        .unwrap_or(false);
    if gliding {
        beichen_gameplay_world::glide::update_fall_flying(server, eid);
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            if mob.living.fall_flying {
                mob.living.fall_fly_ticks += 1;
            } else {
                mob.living.fall_fly_ticks = 0;
            }
        }
    } else if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.fall_fly_ticks = 0;
    }
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    let no_ai_and_unridden = server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if m.no_ai)
            && !e.passengers.iter().any(|r| server.players().players.contains_key(r))
    });
    // `LivingEntity.aiStep` → `pushEntities()` runs just before the movement
    // step (`LivingEntity`), so the impulse it adds is consumed by
    // this tick's `travel`. A player pusher does not push other players (their
    // motion is the client's); every other living entity pushes everything
    // pushable, players included.
    if let Some(level) = server.entity_of(eid).map(|e| e.level) {
        pushing::push_entities(server, level, eid, true);
    }
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `travel` runs only under `isEffectiveAi()` (`LivingEntity`), which is
    // false for NoAI; `pushEntities` above is not gated on it (`aiStep`, `LivingEntity`).
    if !no_ai_and_unridden {
        travel(server, eid);
    }
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    post_travel(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
}

/// `Entity.syncVelocity = true` for a mob (`Entity.markHurt`, `Entity`;
/// set by `HoglinBase.throwTarget` (`HoglinBase`) and `Ravager.blockedByItem`
/// (`Ravager`)). The velocity leaves in the next tracker pass, `ServerEntity.sendChanges`'s
/// tail (`ServerEntity`, `Server::entity_sync_tick`). Players take `hurt_marked` + `send_motion`.
pub fn mark_mob_velocity_synced(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.state.hurt_marked = true;
        }
    }
}

/// The per-type `tick()` prologue: vanilla type `tick` overrides run their
/// pre-`super.tick()` work before `LivingEntity.tick` (the creeper fuse,
/// `Creeper`; the endermite lifetime), plus the witch's
/// drink/dispenser pass that opens `Witch.aiStep` (`Witch`).
pub(crate) fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(name) = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(mob) => mob.type_name(),
            _ => "",
        })
    else {
        return;
    };
    match name {
        "minecraft:creeper" => creeper::pre_tick(server, eid),
        // `Skeleton.tick` reads the last completed movement scan, before
        // `baseTick` clears the powder-snow flag for this tick.
        "minecraft:skeleton" => skeleton::freezing_tick(server, eid),
        // `Pufferfish.tick`'s inflate/deflate ahead of `super.tick()` (`Pufferfish`).
        "minecraft:pufferfish" => {
            water::water_animal_air_supply_tick(server, eid);
            water::pufferfish_pre_tick(server, eid);
        }
        "minecraft:endermite" => silverfish::endermite_pre_tick(server, eid),
        // `Wolf.aiStep` → `updatePersistentAnger(level, true)` (`Wolf`).
        "minecraft:wolf" => {
            neutral::update_persistent_anger(server, eid, true);
            // `ResetUniversalAngerTargetGoal(this, true)` (`Wolf`).
            neutral::reset_universal_anger(server, eid, true);
        }
        // `ResetUniversalAngerTargetGoal` (`ZombifiedPiglin` alerting, `Enderman`,
        // `IronGolem`, `PolarBear`). The zombified piglin keeps its own anger updater
        // (`zombie.rs`, `ZombifiedPiglin`); the other three run `updatePersistentAnger(level, true)`
        // first (`Enderman`, `IronGolem`, `PolarBear`).
        "minecraft:zombified_piglin" => neutral::reset_universal_anger(server, eid, true),
        "minecraft:enderman" | "minecraft:iron_golem" | "minecraft:polar_bear" => {
            neutral::update_persistent_anger(server, eid, true);
            neutral::reset_universal_anger(server, eid, false);
        }
        "minecraft:vex" => illager::resolve_vex_owner(server, eid),
        "minecraft:witch" => witch::pre_tick(server, eid),
        "minecraft:blaze" => nether::pre_tick(server, eid),
        "minecraft:strider" => strider::pre_tick(server, eid),
        "minecraft:guardian" | "minecraft:elder_guardian" => guardian::pre_tick(server, eid),
        // `SulfurCube.tick`'s `tickFuse` + `primeWhenOnPoweredPosition` (`SulfurCube`).
        "minecraft:sulfur_cube" => sulfur_cube::pre_tick(server, eid),
        // `Nautilus.baseTick` → `handleAirSupply`, only when `!isNoAi()` (`Nautilus`), then
        // `AbstractNautilus.tick`'s dash block (`AbstractNautilus`).
        "minecraft:nautilus" => {
            let no_ai = server.entity_of(eid).is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.no_ai));
            if !no_ai {
                nautilus::air_supply_tick(server, eid);
            }
            nautilus::dash_tick(server, eid);
        }
        "minecraft:zombie_nautilus" => nautilus::dash_tick(server, eid),
        // `Dolphin.tick`'s NoAI air pin (`Dolphin`). It runs before
        // `super.tick()`, which never moves a dolphin's air (`handleAirSupply` is
        // a no-op, `Dolphin`), so the order is not observable.
        "minecraft:dolphin" => water::dolphin_pre_tick(server, eid),
        "minecraft:cod"
        | "minecraft:salmon"
        | "minecraft:tropical_fish"
        | "minecraft:squid"
        | "minecraft:glow_squid" => water::water_animal_air_supply_tick(server, eid),
        // `AbstractHorse.tick`'s `standCounter` countdown
        // (`AbstractHorse`).
        "minecraft:horse"
        | "minecraft:donkey"
        | "minecraft:mule"
        | "minecraft:skeleton_horse"
        | "minecraft:zombie_horse"
        | "minecraft:llama"
        | "minecraft:trader_llama" => {
            horse::pre_tick(server, eid);
            // `AbstractHorse`'s `standCounter` countdown; the camel's own
            // pose/dash machine lives in `mobs::camel` below.
        }
        "minecraft:camel" | "minecraft:camel_husk" => {
            horse::pre_tick(server, eid);
            camel::pre_tick(server, eid);
        }
        // `WitherBoss.aiStep` + `customServerAiStep` (`WitherBoss`).
        "minecraft:wither" => wither::pre_tick(server, eid),
        // `Panda.aiStep`'s sneeze counter (`Panda`).
        "minecraft:panda" => misc::panda_pre_tick(server, eid),
        // `Ravager.aiStep`'s counter trip, roar and leaf destruction
        // (`Ravager`).
        "minecraft:ravager" => ravager::pre_tick(server, eid),
        // `Warden`'s vibration listener (`VibrationSystem.Ticker.tick`,
        // `Warden`): delivery, the tick and `onReceiveVibration`.
        "minecraft:warden" => warden::pre_tick(server, eid),
        // `Breeze`'s `Shoot` cycle (`Shoot`) — the brain's remaining
        // behaviours are documented omissions.
        "minecraft:breeze" => breeze::pre_tick(server, eid),
        // `Bee`'s hive approach + nectar deposit (`Bee`); the
        // per-entity cost is one block read of the bee's own hive cell.
        "minecraft:bee" => bee::pre_tick(server, eid),
        // `Allay`'s wanted-item pickup (`Allay`).
        "minecraft:allay" => allay::pre_tick(server, eid),
        // `GoatAi`'s RAM / LONG_JUMP activities (`GoatAi`).
        "minecraft:goat" => goat::pre_tick(server, eid),
        // `FrogAi`'s TONGUE / LAY_SPAWN / LONG_JUMP activities
        // (`FrogAi`).
        "minecraft:frog" => frog::pre_tick(server, eid),
        // `AxolotlAi`'s FIGHT / PLAY_DEAD activities
        // (`AxolotlAi`).
        "minecraft:axolotl" => axolotl::pre_tick(server, eid),
        // `ArmadilloAi`'s PANIC ball-up + the scute timer
        // (`ArmadilloAi`, `Armadillo`).
        "minecraft:armadillo" => armadillo::pre_tick(server, eid),
        // `Sniffer`'s idle→dig cycle + the sniffer_digging gift table.
        "minecraft:sniffer" => sniffer::pre_tick(server, eid),
        // `Tadpole`'s growth counter + the frog conversion
        // (`Tadpole`).
        "minecraft:tadpole" => {
            water::water_animal_air_supply_tick(server, eid);
            tadpole::pre_tick(server, eid);
        }
        // `Creaking`'s heart link + freeze state (`Creaking`).
        "minecraft:creaking" => creaking::pre_tick(server, eid),
        // `CopperGolem.updateWeathering` (`CopperGolem`).
        "minecraft:copper_golem" => copper_golem::pre_tick(server, eid),
        // `HappyGhast.tick` (still timeout) + `customServerAiStep` (restriction,
        // the baby brain's activity update), `HappyGhast`.
        "minecraft:happy_ghast" => happy_ghast::pre_tick(server, eid),
        _ => {}
    }
}

/// The per-type `tick()` epilogue — everything vanilla runs *after*
/// `super.tick()` (the spider climb flag, the slime jump-and-squish pass, the
/// enderman's water/teleport checks).
pub fn post_travel(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(name) = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(mob) => mob.type_name(),
            _ => "",
        })
    else {
        return;
    };
    // `LivingEntity.aiStep`'s last statement (`LivingEntity`) —
    // after `travel`, `pushEntities` and the spin-attack countdown, so it reads
    // the tick's final position. One site for all four `isSensitiveToWater`
    // types.
    water_sensitivity(server, eid);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    match name {
        "minecraft:spider" | "minecraft:cave_spider" => spider::post_tick(server, eid),
        "minecraft:slime" | "minecraft:magma_cube" => {
            slime::post_tick(server, eid);
            // `Player.aiStep`'s touch → `AbstractCubeMob.playerTouch` (`Player`); see `touch_players`.
            cubemob::touch_players(server, eid);
        }
        "minecraft:sulfur_cube" => sulfur_cube::post_tick(server, eid),
        "minecraft:enderman" => enderman::post_tick(server, eid),
        "minecraft:strider" => strider::post_travel(server, eid),
        // `Squid.aiStep`'s tail (`Squid`): the tentacle cycle and the body
        // motion, after `super.aiStep()` ends in `travel`.
        "minecraft:squid" | "minecraft:glow_squid" => water::squid_post_travel(server, eid),
        // `Pufferfish.aiStep`'s sting after `super.aiStep()` (`Pufferfish`).
        "minecraft:pufferfish" => water::pufferfish_post_travel(server, eid),
        // `Fox.tick` → `wakeUp` (`Fox`), then `Fox.aiStep`'s mouth block (`Fox`).
        "minecraft:fox" => {
            fox::tick_wake(server, eid);
            fox::tick_eat(server, eid);
        }
        // `Vex.tick`'s tail: `setNoGravity(true)` + the limited-life damage
        // (`Vex`).
        "minecraft:vex" => illager::post_travel_vex(server, eid),
        // `ElderGuardian.customServerAiStep`'s curse + home
        // (`ElderGuardian`); run after travel so it sees the tick's
        // final position (ordering documented in the module).
        "minecraft:elder_guardian" => guardian::post_tick(server, eid),
        // `Shulker.tick`'s attachment/peek machine (`Shulker`).
        "minecraft:shulker" => shulker::post_tick(server, eid),
        // `SnowGolem.aiStep`'s snow trail + water sensitivity
        // (`SnowGolem`).
        "minecraft:snow_golem" => snowgolem::post_tick(server, eid),
        // Villager job-site acquisition + restock (the brain's `Work`
        // activity slice; see `villagers.rs`).
        "minecraft:villager" => villagers::post_travel(server, eid),
        // `Warden.updateDynamicGameEventListener` after its travel (the listener
        // follows the warden's new block and eye position), then
        // `Warden.customServerAiStep` (`Warden`): the heartbeat pulse,
        // the 20-tick `AngerManagement.tick` + `syncClientAngerLevel` and
        // `WardenAi.updateActivity` (the brain tick itself runs inside
        // `MobAi::server_ai_step`).
        "minecraft:warden" => {
            warden::sync_vibration_listener(server, eid);
            warden::custom_server_ai_step(server, eid)
        }
        // `Zombie.tick`'s `drowningTracker.tick()` (`Zombie`,
        // 26.3) — the 600-tick affliction buildup then the 300-tick
        // conversion; `Husk` overrides the target type and sound
        // (`Husk`), and Drowned/ZombieVillager/ZombifiedPiglin
        // return false from `convertsInWater`.
        "minecraft:zombie" | "minecraft:husk" => {
            zombie::drowning_tick(server, eid);
            // Powder-snow conversion to a frostbite (26.4).
            frostbite::freezing_conversion_tick(server, eid);
        }
        // `Frostbite` submerged in water converts to a zombie through
        // the same drowning tracker (26.4).
        "minecraft:frostbite" => zombie::drowning_tick(server, eid),
        // `ZombieVillager.tick`'s inherited drowning tracker dry-land reset
        // plus its villager-curing conversion countdown (`ZombieVillager`).
        "minecraft:zombie_villager" => {
            zombie::drowning_tick(server, eid);
            zombie::conversion_tick(server, eid);
        }
        // `WanderingTrader.tick` → `maybeDespawn`.
        "minecraft:wandering_trader" => crate::wandering_trader::maybe_despawn(server, eid),
        _ => {}
    }
}

