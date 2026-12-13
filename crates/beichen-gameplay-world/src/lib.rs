//! `beichen-gameplay-world` — world/block/item/inventory/container/vehicle/
//! dimension/block-entity gameplay and non-mob entity core (`entity_core`).
//!
//! Deliberately carries **zero** dependency on `beichen-server`, `beichen-commands`,
//! `beichen-plugin-bridge`, `wasmtime`, `beichen-plugin-host`, `mysql_async`,
//! `minreq`, or `mc-ai`.

pub mod host;
pub mod level_ctx;

pub mod dimension;
pub mod entity_core;

pub mod advancements;
pub mod adventure;
pub mod armor_stand;
pub mod beacon;
pub mod block_pattern;
pub mod blocks;
pub mod bonemeal;
pub mod book;
pub mod brewing;
pub mod brushable;
pub mod buckets;
pub mod campfire;
pub mod carved_pumpkin;
pub mod cauldron;
pub mod chest_loot;
pub mod chiseled_bookshelf;
pub mod command_block;
pub mod conduit;
pub mod containers;
pub mod copper_golem_statue;
pub mod crafter;
pub mod cushion;
pub mod daylight_detector;
pub mod decorated_pot;
pub mod dispenser;
pub mod end_gateway;
pub mod end_structures;
pub mod entity_events;
pub mod eye_of_ender;
pub mod fluid_push;
pub mod furnace;
pub mod gamerule_sync;
pub mod gamerule_values;
pub mod glide;
pub mod hanging;
pub mod hopper;
pub mod interaction;
pub mod inventory;
pub mod items;
pub mod jukebox;
pub mod leash;
pub mod lectern;
pub mod lightning;
pub mod live_features;
pub mod loot_environment;
pub mod maps;
pub mod note_block;
pub mod passengers;
pub mod piston_entities;
pub mod player_persist;
pub mod poses;
pub mod potent_sulfur;
pub mod recipebook;
pub mod sculk_sensor;
pub mod shelf;
pub mod skin_mask;
pub mod skin_update;
pub mod sleep;
pub mod statistics;
pub mod vault;
pub mod vehicle;
pub mod waypoints;

/// Alias for internal `entity_core` module, mirroring `crate::gameplay::entities`.
pub use entity_core as entities;

pub use host::{MobBlockEvent, MobDispenserOp, WorldOps, WorldUpcalls, register_upcalls};
pub use level_ctx::LevelCtx;
