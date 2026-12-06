//! Core mob machinery split out of the former 12.4K-LOC `mobs/mod.rs`.

pub mod ai_actions;
pub mod base;
pub mod damage_death;
pub mod despawn;
pub mod ear;
pub mod query_index;
pub mod summon;
pub mod sunburn;
pub mod tick;
pub mod travel;
pub mod world_view;

pub use ai_actions::*;
pub use base::*;
pub use damage_death::*;
pub use despawn::*;
pub use ear::*;
pub use summon::*;
pub(crate) use sunburn::*;
pub use tick::*;
pub use travel::*;
pub use world_view::*;

#[cfg(test)]
mod ear_tests;
#[cfg(test)]
mod ranged_aim_tests;
