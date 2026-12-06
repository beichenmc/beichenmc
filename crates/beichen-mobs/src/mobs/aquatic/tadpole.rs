//! Tadpole — `Tadpole` and
//! `TadpoleAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Brain (`TadpoleAi`, `Tadpole.BRAIN_PROVIDER`): the
//! sensors `NEAREST_LIVING_ENTITIES`, `NEAREST_PLAYERS`, `HURT_BY` and
//! `FROG_TEMPTATIONS`; CORE is panic (2.0, land arm), look and move sinks and
//! the temptation cooldown; IDLE is the look-at-player glance, `FollowTemptation`
//! at 1.25 and the `GateBehavior` (ORDERED, TRY_ALL) of swim-roam 0.5, look-target
//! walk 0.5 and `triggerIf(isInWater)`. `customServerAiStep` ticks the brain and
//! `TadpoleAi.updateActivity` picks IDLE (`Tadpole`); the port runs
//! the activity update from [`pre_tick`] (same memories, one step earlier).
//!
//! Modelled: the brain above, `Tadpole.aiStep`'s growth counter (`Tadpole`) and
//! `Tadpole.ageUp`: at `ticksToBeFrog` (24000) the tadpole
//! converts to a `Frog` in place (`EntityType.convertTo`), plays the grow-up
//! sound and becomes persistent.
//!
//! Documented omissions:
//! - The frog variant picked from the biome tags (`FrogVariants` /
//!   `getBiomeVariant`) is not resolved — the converted frog keeps the
//!   temperate default (`Frog.createAttributes`' default variant 0).
//! - Bucket interactions ride the shared water-family `mob_interact`
//!   (`Tadpole.mobInteract`'s feed/age-lock halves are not wired).

use mc_ai::brain::{
    count_down_cooldown_ticks, look_at_target_sink, move_to_target_sink, set_walk_target_from_look_target,
    Activity, BehaviorControl, Brain, GateBehavior, GateOrder, GateRunning, MemoryModuleType, MemoryStatus,
    SetEntityLookTargetSometimes,
};
use mc_ai::brain_animal::{animal_panic, follow_temptation, random_stroll_swim, trigger_if_in_water, TemptingSensor};
use mc_ai::brain_sensing::{HurtBySensor, NearestLivingEntitySensor, PlayerSensor};
use mc_data::item::Item;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_state::misc_state::SoundSource;

/// `Tadpole.ticksToBeFrog` (`Tadpole`).
pub const TICKS_TO_BE_FROG: i32 = 24000;
/// `Attributes.TEMPT_RANGE` default (`Mob.createMobAttributes`, 10.0).
const TEMPT_RANGE: f64 = 10.0;

/// `ItemTags.FROG_FOOD` — `FrogAi.getTemptations` (`FrogAi`).
fn is_frog_food(item: Item) -> bool {
    mc_data::tags::contains("minecraft:item", "frog_food", item.0)
}

fn boxed(b: impl BehaviorControl + 'static) -> Box<dyn BehaviorControl> {
    Box::new(b)
}

/// `Tadpole.registerGoals` — no goal set (brain-driven in vanilla); the brain is
/// built here, the way `Tadpole`'s `BRAIN_PROVIDER` is applied at construction.
pub fn register_goals(mob: &mut MobData) {
    mob.ai.brain = Some(make_brain());
}

/// `TadpoleAi.getActivities` (`TadpoleAi`) with the sensor list of
/// `Tadpole.BRAIN_PROVIDER` (`Tadpole`).
fn make_brain() -> Brain {
    let mut brain = Brain::new();
    brain.add_sensor(Box::new(NearestLivingEntitySensor));
    brain.add_sensor(Box::new(PlayerSensor));
    brain.add_sensor(Box::new(HurtBySensor));
    brain.add_sensor(Box::new(TemptingSensor::new(TEMPT_RANGE, is_frog_food)));

    // `initCoreActivity` (`TadpoleAi`): `ActivityData.create(CORE, 0, …)`.
    brain.add_activity_data(
        Activity::Core,
        0,
        vec![
            boxed(animal_panic(2.0, None)),
            boxed(look_at_target_sink(45, 90)),
            move_to_target_sink(150, 250),
            boxed(count_down_cooldown_ticks(MemoryModuleType::TemptationCooldownTicks)),
        ],
        Vec::new(),
        Vec::new(),
    );

    // `initIdleActivity` (`TadpoleAi`).
    brain.add_activity(
        Activity::Idle,
        vec![
            (0, boxed(SetEntityLookTargetSometimes::new(6.0, 30, 60))),
            (1, boxed(follow_temptation(|_| 1.25, |_| 2.5, false))),
            (
                2,
                boxed(GateBehavior::new(
                    vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
                    Vec::new(),
                    GateOrder::Ordered,
                    GateRunning::TryAll,
                    vec![
                        (boxed(random_stroll_swim(0.5)), 2),
                        (boxed(set_walk_target_from_look_target(0.5, 3)), 3),
                        (boxed(trigger_if_in_water()), 5),
                    ],
                )),
            ),
        ],
        Vec::new(),
        Vec::new(),
    );
    brain
}

/// `TadpoleAi.updateActivity` (`TadpoleAi`).
fn update_activity(brain: &mut Brain) {
    brain.set_active_activity_to_first_valid(&[Activity::Idle]);
}

/// The growth tick + conversion, after the brain's activity update.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let Some(brain) = &mut mob.ai.brain {
            update_activity(brain);
        }
    }
    let Some((age, age_locked, dead)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::Tadpole { .. } => Some((mob.age, mob.age_locked, mob.living.dead)),
            _ => None,
        },
        _ => None,
    }) else {
        return;
    };
    if dead || age_locked {
        return;
    }
    // `Tadpole.aiStep`: `setAge(this.age + 1)`.
    let new_age = age.saturating_add(1);
    if new_age >= TICKS_TO_BE_FROG {
        // `Tadpole.ageUp()` → `convertTo(EntityType.FROG, single(this, false,
        // false), frog -> { finalizeSpawn; setPersistenceRequired; … })`.
        crate::mobs::convert_mob(server, eid, "minecraft:frog", false, false, 0);
        // `frog.finalizeSpawn(level, difficulty, CONVERSION, null)`: the biome variant and `FrogAi.initMemories`.
        crate::mobs::frog::finalize_spawn(server, eid);
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.persistence_required = true;
            }
        }
        let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
        crate::entities::broadcast_sound(
            server,
            server.entity_level(eid),
            "minecraft:entity.tadpole.grow_up",
            pos,
            SoundSource::Neutral,
            0.15,
            1.0,
        );
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.age = new_age;
        }
    }
}
