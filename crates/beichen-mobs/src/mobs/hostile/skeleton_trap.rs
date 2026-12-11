//! The skeleton trap: a thunderstorm's trap horse (`ServerLevel.tickThunder`,
//! `ServerLevel`) waits until a player comes near, then springs
//! `SkeletonTrapGoal` (`animal/equine/SkeletonTrapGoal`): a visual
//! bolt, the horse becomes tame, and it carries a skeleton horseman with three
//! more skeleton horses around it. An untrapped-and-unpersistent trap horse
//! decays after 18000 ticks (`SkeletonHorse`).
//!
//! `SkeletonTrapGoal` declares no goal flags, so it never locks another goal;
//! [`trap_step`] runs it from the same per-tick hook as the taming roll, before
//! the decay (vanilla's `aiStep` follows the goal selector in the same tick).

use beichen_player::entity::living::{MobData, MobVariant, SLOT_HEAD, SLOT_MAINHAND};
use beichen_player::entity::store::EntData;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, ItemStack};

use crate::mobs;
use crate::spawning::{self, DifficultyInstance};
use beichen_state::level::LevelId;

/// `SkeletonHorse.TRAP_MAX_LIFE` (`SkeletonHorse`).
const TRAP_MAX_LIFE: i32 = 18_000;
/// `SkeletonTrapGoal.LIGHTNING_INVULNERABLE_TICKS` (`SkeletonTrapGoal`),
/// the `setInvulnerableTime(60)` each trap-spawned mob gets.
const LIGHTNING_INVULNERABLE_TICKS: i32 = 60;
/// `SkeletonTrapGoal.canUse` (`SkeletonTrapGoal`): `hasNearbyAlivePlayer(..., 10.0)`.
const TRIGGER_RANGE: f64 = 10.0;

/// `ServerLevel.tickThunder` (`ServerLevel`): a storm trap is a
/// `SkeletonHorse` created with the `EVENT` reason, `setTrap(true)`,
/// `setAge(0)`, positioned on the strike and added. It is not finalized, so it
/// keeps the plain `AbstractHorse` attributes.
pub fn spawn_storm_trap(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3) {
    let Some(mut horse) = mobs::create_mob(server, level, "minecraft:skeleton_horse", pos, "event") else {
        return;
    };
    if let MobVariant::SkeletonHorse { trap, .. } = &mut horse.variant {
        *trap = true;
    }
    horse.age = 0;
    mobs::add_mob(server, level, horse, pos, 0.0, 0.0);
}

/// The per-tick trap hook for a mob: a trapped `SkeletonHorse` springs when a
/// player is within [`TRIGGER_RANGE`], otherwise it counts its life down.
pub fn trap_step(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, feet)) = trapped_horse(server, eid) else {
        return;
    };
    if crate::mobs::zombie::has_nearby_alive_player(server, level, feet, TRIGGER_RANGE) {
        spring_trap(server, eid, level, feet);
        return;
    }
    // `SkeletonHorse.aiStep` (`SkeletonHorse`):
    // `!isPersistenceRequired() && isTrap() && trapTime++ >= 18000` → discard.
    let Some(m) = mob_mut(server, eid) else {
        return;
    };
    if m.persistence_required {
        return;
    }
    let MobVariant::SkeletonHorse { trap_time, .. } = &mut m.variant else {
        return;
    };
    let old = *trap_time;
    *trap_time += 1;
    if old >= TRAP_MAX_LIFE {
        crate::entities::remove_entity(server, eid);
    }
}

/// `SkeletonTrapGoal.tick` (`SkeletonTrapGoal`).
fn spring_trap(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, feet: Vec3) {
    let block_pos = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    // `level.getCurrentDifficultyAt(horse.blockPosition())`.
    let difficulty = spawning::difficulty_instance(server, level, block_pos);
    // `setTrap(false)`, `setTamed(true)`, `setAge(0)`.
    if let Some(m) = mob_mut(server, eid) {
        if let MobVariant::SkeletonHorse { trap, tame, .. } = &mut m.variant {
            *trap = false;
            *tame = true;
        }
        m.age = 0;
    }
    // The visual-only `LightningBolt` at the horse.
    beichen_gameplay_world::lightning::spawn_lightning(server, level, feet, true, None);
    let Some(rider) = spawn_trap_skeleton(server, level, feet, &difficulty) else {
        return;
    };
    beichen_gameplay_world::passengers::mount(server, rider, eid);
    // Three more horsemen.
    for _ in 0..3 {
        let Some(horse) = spawn_trap_horse(server, level, feet, &difficulty) else {
            continue;
        };
        let Some(other_rider) = spawn_trap_skeleton(server, level, feet, &difficulty) else {
            crate::entities::remove_entity(server, horse);
            continue;
        };
        beichen_gameplay_world::passengers::mount(server, other_rider, horse);
        // `otherHorse.push(this.horse.getRandom().triangle(0.0, 1.1485), 0.0,
        // this.horse.getRandom().triangle(0.0, 1.1485))`: the trap horse's own stream.
        let (dx, dz) = match server.entity_random(eid) {
            Some(random) => (triangle(random, 0.0, 1.1485), triangle(random, 0.0, 1.1485)),
            None => (0.0, 0.0),
        };
        if let Some(e) = server.entity_of_mut(horse) {
            e.vel.x += dx;
            e.vel.z += dz;
        }
    }
}

/// `RandomSource.triangle(mode, deviation)` (`RandomSource`):
/// `mode + deviation * (nextDouble() - nextDouble())`.
fn triangle(random: &mut mc_random::GameRng, mode: f64, deviation: f64) -> f64 {
    mode + deviation * (random.next_f64() - random.next_f64())
}

/// `SkeletonTrapGoal.createHorse`: a trap-spawned skeleton horse
/// finalized with the spring's reason, placed on the trap horse, invulnerable
/// for 60 ticks, persistent, tamed and age 0.
fn spawn_trap_horse(server: &mut beichen_state::ServerState, level: LevelId, feet: Vec3, difficulty: &DifficultyInstance) -> Option<i32> {
    let horse = mobs::spawn_mob_with_reason(server, level, "minecraft:skeleton_horse", feet, "trap")?;
    let before = mobs::MobSyncSnapshot::capture(server, horse);
    crate::spawning::finalize_spawn_unsynced(server, horse, difficulty, None, "trap");
    if let Some(m) = mob_mut(server, horse) {
        m.persistence_required = true;
        m.age = 0;
        if let MobVariant::SkeletonHorse { tame, .. } = &mut m.variant {
            *tame = true;
        }
    }
    if let Some(e) = server.entity_of_mut(horse) {
        e.invulnerable_time = LIGHTNING_INVULNERABLE_TICKS;
    }
    // Age/tame flags written after pairing reach the trackers as one diff.
    if let Some(before) = before {
        mobs::sync_mob_since(server, horse, &before);
    }
    Some(horse)
}

/// `SkeletonTrapGoal.createSkeleton`: a trap skeleton finalized with
/// the spring's reason, invulnerable for 60 ticks, persistent, wearing an iron
/// helmet when its head is empty, with mainhand and head enchanted from
/// `minecraft:mob_spawn_equipment` (`enchant`).
fn spawn_trap_skeleton(server: &mut beichen_state::ServerState, level: LevelId, feet: Vec3, difficulty: &DifficultyInstance) -> Option<i32> {
    let skeleton = mobs::spawn_mob_with_reason(server, level, "minecraft:skeleton", feet, "trap")?;
    let before = mobs::MobSyncSnapshot::capture(server, skeleton);
    crate::spawning::finalize_spawn_unsynced(server, skeleton, difficulty, None, "trap");
    if let Some(e) = server.entity_of_mut(skeleton) {
        e.invulnerable_time = LIGHTNING_INVULNERABLE_TICKS;
    }
    let helmet = mc_data::item::Item::from_name("minecraft:iron_helmet");
    if let Some(m) = mob_mut(server, skeleton) {
        m.persistence_required = true;
        if m.living.equipment[SLOT_HEAD].is_empty()
            && let Some(item) = helmet
        {
            m.living.equipment[SLOT_HEAD] = ItemStack { item, count: 1, patch: Default::default() };
        }
    }
    let special = difficulty.special_multiplier();
    enchant_slot(server, skeleton, SLOT_MAINHAND, special);
    enchant_slot(server, skeleton, SLOT_HEAD, special);
    // Helmet + enchanted gear written after pairing: one equipment diff.
    if let Some(before) = before {
        mobs::sync_mob_since(server, skeleton, &before);
    }
    Some(skeleton)
}

/// `SkeletonTrapGoal.enchant`: clear the item's enchantments, then
/// enchant it from `MOB_SPAWN_EQUIPMENT` with the entity's own stream. An empty
/// slot has nothing to enchant.
fn enchant_slot(server: &mut beichen_state::ServerState, eid: i32, slot: usize, special: f32) {
    let Some(mut stack) = (match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => Some(m.living.equipment[slot].clone()),
        _ => None,
    }) else {
        return;
    };
    if stack.is_empty() {
        return;
    }
    // `stack.set(DataComponents.ENCHANTMENTS, ItemEnchantments.EMPTY)`.
    stack.patch.set(mc_data::components::ENCHANTMENTS, DataComponent::Enchantments(Vec::new()));
    if let Some(random) = server.entity_random(eid) {
        mc_loot::enchant_item_from_provider(&mut stack, "minecraft:mob_spawn_equipment", special, random);
    }
    if let Some(m) = mob_mut(server, eid) {
        m.living.equipment[slot] = stack;
    }
}

/// The trap horse's level and feet, when `eid` is a live trapped `SkeletonHorse`.
fn trapped_horse(server: &beichen_state::ServerState, eid: i32) -> Option<(LevelId, Vec3)> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(m) = &e.data else {
        return None;
    };
    match m.variant {
        MobVariant::SkeletonHorse { trap: true, .. } if !m.living.dead => Some((e.level, e.feet_pos())),
        _ => None,
    }
}

fn mob_mut(server: &mut beichen_state::ServerState, eid: i32) -> Option<&mut MobData> {
    match &mut server.entity_of_mut(eid)?.data {
        EntData::Mob(m) => Some(m),
        _ => None,
    }
}
