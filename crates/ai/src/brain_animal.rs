//! Brain behaviours shared by the animal brains (happy ghast, tadpole, …):
//! `Swim`, `AnimalPanic`, `FollowTemptation`, `RandomStroll.fly`/`swim`,
//! `TemptingSensor` and `BabyFollowAdult.create`.
//!
//! Vanilla anchors (26.3, `vanilla-reference`):
//! - `behavior/Swim` — `checkExtraStartConditions`,
//!   `canStillUse`, `tick`, 60-tick default duration.
//! - `behavior/AnimalPanic` — entry `IS_PANICKING`/`HURT_BY`
//!   registered, duration 100..=120, the `PANIC_CAUSES` damage gate
//!   `start`/`stop`/`tick`.
//! - `behavior/FollowTemptation` — `timedOut` is false, the
//!   `TEMPTATION_COOLDOWN` 100 on stop, the look/walk split.
//! - `behavior/RandomStroll` — `fly` (`getTargetFlyPos`).
//! - `sensing/TemptingSensor` — nearest tempting player.
//! - `behavior/BabyFollowAdult`.
//!
//! Not modelled (documented at the sites): `AnimalPanic`'s on-fire
//! `lookForWater` arm (`AnimalPanic`).

use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};

use crate::brain::{
    Behavior, Brain, LookTarget, MemoryModuleType, MemoryStatus, MemoryValue, OneShot, Sensor,
    WalkTarget,
};
use crate::mth;
use crate::pathfinder::PathComputationType;
use crate::random::RandomSource;
use crate::util::{AirAndWaterRandomPos, DefaultRandomPos, GoalUtils, LandRandomPos};
use crate::world::{is_pathfindable, MobWorld, PathMob};

/// `Behavior`'s `timedOut` override that never times out (`FollowTemptation`).
/// The duration window is pinned high so `tick_or_stop` only stops on `can_still_use`.
const NEVER_TIMES_OUT: i32 = i32::MAX / 4;

/// `Swim(chance)` — `Swim` with `FluidTags.ENTITY_FLOATABLE`.
/// Core activity: when the mob is deeper in fluid than its jump threshold (or
/// in lava) it jumps with probability `chance` each tick.
pub fn swim(chance: f32) -> Behavior {
    let mut b = Behavior::new("Swim", Vec::new());
    b.extra_start = Box::new(|_, mob, _, _| in_deep_fluid(mob));
    b.can_still_use = Box::new(|_, mob, _, _| in_deep_fluid(mob));
    b.on_tick = Box::new(move |_, _, env, _| {
        if env.rng.next_float() < chance {
            env.controls.jump_control.jump();
        }
    });
    b
}

/// `Entity.isInFluidDeeperThan(fluidJumpThreshold, ENTITY_FLOATABLE) || isInLava()`
/// (`Swim`). The port keeps the fluid height on the body.
fn in_deep_fluid(mob: &PathMob) -> bool {
    mob.fluid_height > mob.fluid_jump_threshold || mob.in_lava
}

/// `AnimalPanic` — `AnimalPanic`. `fly_height` picks the
/// `AirAndWaterRandomPos` arm; `None` is the land arm
/// (`LandRandomPos.getPos(mob, 5, 4)`).
pub fn animal_panic(speed: f32, fly_height: Option<i32>) -> Behavior {
    let mut b = Behavior::new(
        "AnimalPanic",
        vec![
            (MemoryModuleType::IsPanicking, MemoryStatus::Registered),
            (MemoryModuleType::HurtBy, MemoryStatus::Registered),
        ],
    );
    b.min_duration = 100;
    b.max_duration = 120;
    // `checkExtraStartConditions` (`AnimalPanic`): hurt by a
    // `#panic_causes` source, or already panicking.
    b.extra_start = Box::new(|brain, mob, _, _| {
        (brain.check_memory(MemoryModuleType::HurtBy, MemoryStatus::ValuePresent) && mob.last_damage_panics)
            || brain.check_memory(MemoryModuleType::IsPanicking, MemoryStatus::ValuePresent)
    });
    b.can_still_use = Box::new(|_, _, _, _| true);
    b.on_start = Box::new(|brain, _, env, _| {
        brain.set(MemoryModuleType::IsPanicking, MemoryValue::Bool(true));
        brain.erase(MemoryModuleType::WalkTarget);
        env.nav.stop();
    });
    b.on_stop = Box::new(|brain, _, _, _| {
        brain.erase(MemoryModuleType::IsPanicking);
    });
    b.on_tick = Box::new(move |brain, mob, env, _| {
        if !env.nav.is_done() {
            return;
        }
        let pos = match fly_height {
            Some(h) => {
                let view = mth::direction_from_rotation(mob.x_rot, mob.y_rot);
                AirAndWaterRandomPos::get_pos(mob, env.world, env.rng, 5, 4, h, view.x, view.z, std::f64::consts::FRAC_PI_2)
            }
            None => LandRandomPos::get_pos(mob, env.world, env.rng, 5, 4),
        };
        if let Some(pos) = pos {
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::position(pos),
                    speed_modifier: speed,
                    close_enough_dist: 0,
                }),
            );
        }
    });
    b
}

/// `FollowTemptation(speed, closeEnough, lookInTheEyes)` —
/// `FollowTemptation`. The per-tick speed and close distance are
/// read from the body (`Function<LivingEntity, …>` in vanilla).
pub fn follow_temptation(
    speed: impl Fn(&PathMob) -> f32 + Send + Sync + 'static,
    close_enough: impl Fn(&PathMob) -> f64 + Send + Sync + 'static,
    look_in_the_eyes: bool,
) -> Behavior {
    let mut b = Behavior::new(
        "FollowTemptation",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (MemoryModuleType::TemptationCooldownTicks, MemoryStatus::ValueAbsent),
            (MemoryModuleType::TemptingPlayer, MemoryStatus::ValuePresent),
            (MemoryModuleType::BreedTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::IsPanicking, MemoryStatus::ValueAbsent),
        ],
    );
    b.min_duration = NEVER_TIMES_OUT;
    b.max_duration = NEVER_TIMES_OUT;
    b.can_still_use = Box::new(|brain, _, _, _| {
        brain.check_memory(MemoryModuleType::TemptingPlayer, MemoryStatus::ValuePresent)
            && !brain.check_memory(MemoryModuleType::BreedTarget, MemoryStatus::ValuePresent)
            && !brain.check_memory(MemoryModuleType::IsPanicking, MemoryStatus::ValuePresent)
    });
    b.on_stop = Box::new(|brain, _, _, _| {
        brain.set(MemoryModuleType::TemptationCooldownTicks, MemoryValue::Int(100));
        brain.erase(MemoryModuleType::WalkTarget);
        brain.erase(MemoryModuleType::LookTarget);
    });
    b.on_tick = Box::new(move |brain, mob, env, _| {
        let Some(player) = brain.get_entity(MemoryModuleType::TemptingPlayer).and_then(|id| env.entity(id)) else {
            return;
        };
        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&player)));
        let close = close_enough(mob);
        if mob.distance_to_sqr_ref(&player) < close * close {
            brain.erase(MemoryModuleType::WalkTarget);
        } else {
            let target = if look_in_the_eyes {
                LookTarget::entity(&player)
            } else {
                LookTarget::entity_walk(&player)
            };
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target,
                    speed_modifier: speed(mob),
                    close_enough_dist: 2,
                }),
            );
        }
    });
    b
}

/// `RandomStroll.fly(speed)` — `RandomStroll`: an
/// `AirAndWaterRandomPos` 10×7 target along the view direction, flying at −2.
pub fn random_stroll_fly(speed: f32) -> OneShot {
    OneShot::new(
        "RandomStroll",
        vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
        move |brain, mob, env, _| {
            let view = mth::direction_from_rotation(mob.x_rot, mob.y_rot);
            let pos = AirAndWaterRandomPos::get_pos(
                mob,
                env.world,
                env.rng,
                10,
                7,
                -2,
                view.x,
                view.z,
                std::f64::consts::FRAC_PI_2,
            );
            brain.set_or_erase(
                MemoryModuleType::WalkTarget,
                pos.map(|p| {
                    MemoryValue::WalkTarget(WalkTarget {
                        target: LookTarget::position(p),
                        speed_modifier: speed,
                        close_enough_dist: 0,
                    })
                }),
            );
            true
        },
    )
}

/// `TemptingSensor.forAnimal`-style sensor (`TemptingSensor`): the
/// nearest non-spectator player within `range` (the body's `TEMPT_RANGE`)
/// holding a `is_tempt` item in either hand and not riding the body. Sets
/// `TEMPTING_PLAYER` to it, or erases it.
pub struct TemptingSensor {
    range: f64,
    is_tempt: fn(Item) -> bool,
}

impl TemptingSensor {
    pub fn new(range: f64, is_tempt: fn(Item) -> bool) -> Self {
        Self { range, is_tempt }
    }
}

impl Sensor for TemptingSensor {
    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let r = self.range;
        let mut best: Option<(f64, i32)> = None;
        for p in world.entities_in_box(mob.pos, r, r, r) {
            if !p.is_player || p.is_spectator || mob.passenger_ids.contains(&p.id) {
                continue;
            }
            // `TargetingConditions.test`: refused only when `distanceToSqr > range²`
            // (`TargetingConditions`), so a player exactly at range counts.
            let d = mob.distance_to_sqr_ref(&p);
            if d > r * r {
                continue;
            }
            if !(self.is_tempt)(p.main_hand) && !(self.is_tempt)(p.off_hand) {
                continue;
            }
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, p.id));
            }
        }
        brain.set_or_erase(
            MemoryModuleType::TemptingPlayer,
            best.map(|(_, id)| MemoryValue::Entity(id)),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[MemoryModuleType::TemptingPlayer]
    }
}

/// `BabyFollowAdult.create(followRange, speed, memory, targetEye)` —
/// `BabyFollowAdult`. Follows the adult in `memory` when it is
/// `>= range_min` and `< range_max + 1` blocks away (vanilla `closerThan`).
pub fn baby_follow(
    memory: MemoryModuleType,
    range_min: i32,
    range_max: i32,
    speed: impl Fn(&PathMob) -> f32 + Send + Sync + 'static,
    target_eye: bool,
) -> OneShot {
    OneShot::new(
        "BabyFollowAdult",
        vec![
            (memory, MemoryStatus::ValuePresent),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
        ],
        move |brain, mob, env, _| {
            if !mob.is_baby {
                return false;
            }
            let Some(adult) = brain.get_entity(memory).and_then(|id| env.entity(id)) else {
                return false;
            };
            let d = mob.distance_to_sqr_ref(&adult);
            let max = (range_max + 1) as f64;
            let min = range_min as f64;
            if !(d < max * max && d >= min * min) {
                return false;
            }
            let walk = if target_eye {
                LookTarget::entity(&adult)
            } else {
                LookTarget::entity_walk(&adult)
            };
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: walk,
                    speed_modifier: speed(mob),
                    close_enough_dist: range_min - 1,
                }),
            );
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&adult)));
            true
        },
    )
}

/// `RandomStroll.SWIM_XY_DISTANCE_TIERS` (`RandomStroll`).
const SWIM_XY_DISTANCE_TIERS: [(i32, i32); 6] = [(1, 1), (3, 3), (5, 5), (6, 5), (7, 7), (10, 7)];

/// `RandomStroll.swim(speed)` — `RandomStroll`, `strollFlyOrSwim` with
/// `Entity::isInWater` and `getTargetSwimPos`.
pub fn random_stroll_swim(speed: f32) -> OneShot {
    OneShot::new(
        "RandomStroll",
        vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
        move |brain, mob, env, _| {
            if !mob.in_water {
                return false;
            }
            let pos = target_swim_pos(mob, env.world, env.rng);
            brain.set_or_erase(
                MemoryModuleType::WalkTarget,
                pos.map(|p| {
                    MemoryValue::WalkTarget(WalkTarget {
                        target: LookTarget::position(p),
                        speed_modifier: speed,
                        close_enough_dist: 0,
                    })
                }),
            );
            true
        },
    )
}

/// `RandomStroll.getTargetSwimPos` (`RandomStroll`): walk outward through
/// the distance tiers while every candidate stays in water and unrestricted, and
/// keep the last good one.
fn target_swim_pos(mob: &PathMob, world: &dyn MobWorld, rng: &mut dyn RandomSource) -> Option<Vec3> {
    let mut fallback: Option<Vec3> = None;
    let mut target: Option<Vec3> = None;
    for (h, v) in SWIM_XY_DISTANCE_TIERS {
        target = match fallback {
            None => random_swimmable_pos(mob, world, rng, h, v),
            Some(f) => {
                // `body.position().add(body.position().vectorTo(fallback).normalize()
                //  .multiply(d0, d1, d0))`.
                let (dx, dy, dz) = (f.x - mob.pos.x, f.y - mob.pos.y, f.z - mob.pos.z);
                let len = (dx * dx + dy * dy + dz * dz).sqrt();
                if len > 0.0 {
                    Some(Vec3::new(
                        mob.pos.x + dx / len * h as f64,
                        mob.pos.y + dy / len * v as f64,
                        mob.pos.z + dz / len * h as f64,
                    ))
                } else {
                    Some(mob.pos)
                }
            }
        };
        let restrict = GoalUtils::mob_restricted(mob, h as f64);
        match target {
            Some(t) if world.is_water(BlockPos::new(
                mth::floor_f64(t.x),
                mth::floor_f64(t.y),
                mth::floor_f64(t.z),
            )) && !GoalUtils::is_restricted_vec(restrict, mob, t) => fallback = Some(t),
            _ => return fallback,
        }
    }
    target
}

/// `BehaviorUtils.getRandomSwimmablePos` (`BehaviorUtils`): a
/// `DefaultRandomPos` draw, redrawn up to ten times while the block is not
/// `isPathfindable(WATER)`.
pub(crate) fn random_swimmable_pos(
    mob: &PathMob,
    world: &dyn MobWorld,
    rng: &mut dyn RandomSource,
    h: i32,
    v: i32,
) -> Option<Vec3> {
    let mut target = DefaultRandomPos::get_pos(mob, world, rng, h, v);
    let mut count = 0;
    while let Some(t) = target {
        let cell = BlockPos::new(mth::floor_f64(t.x), mth::floor_f64(t.y), mth::floor_f64(t.z));
        if is_pathfindable(world.block_state(cell), PathComputationType::Water) || count >= 10 {
            break;
        }
        count += 1;
        target = DefaultRandomPos::get_pos(mob, world, rng, h, v);
    }
    target
}

/// `BehaviorBuilder.triggerIf(predicate)` (`BehaviorBuilder`): a behaviour with
/// no memory entry that starts when the predicate holds and does nothing else.
pub fn trigger_if_in_water() -> OneShot {
    OneShot::new("TriggerIf", Vec::new(), |_, mob, _, _| mob.in_water)
}
