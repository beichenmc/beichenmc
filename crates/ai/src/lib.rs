//! `mc-ai` — vanilla 26.1.2 entity AI / pathfinding, pure crate.
//!
//! Ports `ai**` and `world/level/pathfinder/**`.
//! World access is [`world::MobWorld`]; no dependency on `beichen-server`.
//! Entity/level mutations a goal performs are deferred as [`action::AiAction`]s
//! because the world view is shared (`&self`).

pub mod action;
pub mod brain;
pub mod brain_animal;
pub mod brain_sensing;
pub mod control;
pub mod goal;
pub mod goals;
pub mod mth;
pub mod mob;
pub mod navigation;
pub mod pathfinder;
pub mod random;
pub mod sensing;
pub mod targeting;
pub mod util;
pub mod world;

pub use action::{AiAction, AlertRecipients, Hand, HeldItem};
pub use brain::{
    Activity, Behavior, BehaviorControl, Brain, BrainEnv, MemoryModuleType, MemoryStatus, MemoryValue,
};
pub use brain_sensing::{
    find_nearest_repellent, is_loved_item, is_player_holding_loved_item, is_wearing_safe_armor,
    is_zombified, AdultSensorAnyType, HoglinSpecificSensor, HurtBySensor, NearestItemSensor,
    NearestLivingEntitySensor, PiglinBruteSpecificSensor, PiglinSpecificSensor, PlayerSensor,
};
pub use control::{BodyRotationControl, Controls, FlyingMoveControl, JumpControl, LookControl, MoveControl, MoveOp};
pub use goal::{Flag, Flags, Goal, GoalCtx, GoalSelector, WrappedGoal};
pub use goals::{
    AvoidEntityGoal, BreedGoal, BreakDoorGoal, DoorInteractGoal, FleeSunGoal, FloatGoal,
    FollowParentGoal, HurtByTargetGoal, LeapAtTargetGoal, LookAtPlayerGoal, MeleeAttackGoal,
    MoveToBlockGoal, MoveTowardsRestrictionGoal, NearestAttackableTargetGoal, OpenDoorGoal,
    RaiderOpenDoorGoal, VindicatorBreakDoorGoal,
    PanicGoal, RandomLookAroundGoal, RandomStrollGoal, RangedAttackGoal,
    RangedBowAttackGoal, RangedCrossbowAttackGoal, RemoveBlockGoal, RestrictSunGoal, TargetGoalBase,
    TargetKind, TemptGoal, WaterAvoidingRandomStrollGoal, ZombieAttackGoal,
    InteractGoal, LookAtTradingPlayerGoal, TradeWithPlayerGoal, UseItemGoal,
};
pub use mob::MobAi;
pub use navigation::PathNavigation;
pub use pathfinder::{
    AmphibiousNodeEvaluator, FlyNodeEvaluator, Node, Path, PathFinder, PathType, SwimNodeEvaluator,
    WalkNodeEvaluator, find_swim_path, find_walk_path,
};
pub use random::{RandomSource, SimpleRng};
pub use sensing::Sensing;
pub use targeting::TargetingConditions;
pub use util::{AirAndWaterRandomPos, DefaultRandomPos, GoalUtils, LandRandomPos, RandomPos};
pub use world::{Difficulty, EntityRef, GridWorld, MobWorld, PathMob, RaidView, SectionPos};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod goal_tests;

#[cfg(test)]
mod brain_tests;

#[cfg(test)]
mod door_tests;
