//! Mob simulation, AI, activation range, combat/death/despawn, and entity families.
//!
//! Organized by domain (`core/`, `hostile/`, `passive/`, `aquatic/`, `boss/`,
//! `villager/`, `nether_end/`, `shared/`) while preserving flat `mobs::<module>`
//! re-exports for 100% source compatibility across callers and tests.

pub mod aquatic;
pub mod boss;
pub mod core;
pub mod hostile;
pub mod nether_end;
pub mod parallel;
pub mod passive;
pub mod shared;
pub mod villager;

pub use core::*;
pub use core::query_index;
pub(crate) use beichen_player::entity::store::PhysicsWorld;

pub use aquatic::{axolotl, nautilus, tadpole, water};
pub use boss::{dragon, crystal, warden, warden_brain, wither};
pub use hostile::{breeze, breeze_jump, creaking, creeper, cubemob, frostbite, guardian, illager, phantom, ravager, silverfish, skeleton, skeleton_trap, slime, spider, sulfur_cube, witch, zombie};
pub use nether_end::{enderman, fireball, ghast, hoglin, nether, piglin, piglin_spear, shulker, strider};
pub use passive::{allay, ambient, armadillo, bee, bee_flowers, camel, cat, copper_golem, equine_breed, farm, fox, frog, goat, golem, happy_ghast, horse, misc, pets, sniffer, snowgolem};
pub use shared::{alert, ally, equipment, interact, liquid_search, long_jump, neutral, pushing, sound_volume, sounds, steer, step_sounds};
pub use villager::{villager_brain, villagers, wandering_trader_goals};
