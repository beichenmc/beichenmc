//! Core non-player entity lifecycle, base tick, item entities, XP orbs,
//! arrows/tridents, throwables, TNT/falling blocks, and fireworks/clouds.
//!
//! Split out of `crates/server/src/gameplay/entities.rs` along verified
//! section boundaries; mob-tick orchestration (`tick()`, mob arms of
//! `tick_entity`) remains in `beichen-server::gameplay::entities` until
//! Step 2.6 (`beichen-mobs`).

pub mod arrows;
pub mod base_tick;
pub mod fireworks_clouds;
pub mod item_entity;
pub mod lifecycle;
pub mod throwables;
pub mod tnt_falling;
pub mod xp_orb;

#[cfg(test)]
mod tests;

pub use arrows::*;
pub use base_tick::*;
pub use fireworks_clouds::*;
pub use item_entity::*;
pub use lifecycle::*;
pub use throwables::*;
pub use tnt_falling::*;
pub use xp_orb::*;
