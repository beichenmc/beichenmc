//! `beichen-combat` — player vitals, damage/armor/shield pipelines, death and
//! respawn, melee/spear/mace/trident/projectile combat, explosions, item
//! consumption, fishing, enchantment effects, ominous bottles, spectator camera,
//! and interaction-range gates.
//!
//! Deliberately carries **zero** dependency on `beichen-server`, `beichen-commands`,
//! `beichen-plugin-bridge`, `wasmtime`, `beichen-plugin-host`, `mysql_async`,
//! `minreq`, or `mc-ai`.

pub mod host;

pub mod combat;
pub mod combat_tracker_support;
pub mod consume;
pub mod enchant_effects;
pub mod explosion;
pub mod fishing;
pub mod health;
pub mod interaction_range;
pub mod mace;
pub mod ominous;
pub mod post_effects;
pub mod projectiles;
pub mod spear;
pub mod spectator;
pub mod tridents;

pub use host::{CombatOps, CombatUpcalls, register_upcalls};
