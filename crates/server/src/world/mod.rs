//! World facade — re-exports `beichen-world` and `beichen-state::world_state`
//! plus `Server`-bound world glue (`update`, `spawn`, `light_glue`, `border`).

pub mod border;
pub mod initial_spawn;
pub mod light_glue;
pub mod persist;
pub mod spawn;
pub mod update;

pub use beichen_state::world_state::world_gen_settings;
pub use beichen_world::*;
