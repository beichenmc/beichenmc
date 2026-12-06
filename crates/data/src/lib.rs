//! `mc-data` — Minecraft 26.3 (protocol 777) wire constants and runtime-loaded
//! vanilla data tables (`OnceLock<DataStore>`).
//!
//! Protocol-specification integer constants (`PROTOCOL_VERSION`, `packets`,
//! `components`, `entity_event`, `entity_data` slot/serializer IDs) live directly
//! in checked-in Rust modules. All extracted Mojang game data tables (blocks,
//! items, entities, registries, synced registries, tags, `en_us` lang,
//! `block_transformer`, `command_roots`, `datapack_ids`, and entity metadata
//! class layouts) are loaded at runtime from `$BEICHEN_DATA_DIR` / `./vanilla-data/`
//! via [`init`] or [`init_from_env`].

#![forbid(unsafe_code)]

pub mod block;
pub mod block_transformer;
pub mod command_roots;
pub mod components;
pub mod datapack_ids;
pub mod entity;
pub mod entity_data;
pub mod entity_event;
pub mod item;
pub mod javahash;
pub mod lang;
pub mod math;
pub mod packets;
pub mod registry;
pub mod registry_set;
pub mod synced;
pub mod tags;

pub(crate) mod blob;
mod entity_data_ids;
mod runtime;

pub use runtime::{
    DataError, init, init_from_env, is_initialized, resolve_asset_path, resolve_data_dir,
    set_data_dir,
};

/// Network protocol version this build targets.
pub const PROTOCOL_VERSION: i32 = 777;
/// Vanilla game version id, e.g. "26.3".
pub const GAME_VERSION: &str = "26.3";
/// Vanilla world/save data version.
pub const DATA_VERSION: i32 = 5023;
/// `Version` tag of `level.dat` (`PrimaryLevelData.writeVersionTag`): release name, series and stability.
pub const WORLD_VERSION_NAME: &str = "26.3";
pub const WORLD_VERSION_SERIES: &str = "main";
pub const WORLD_VERSION_STABLE: bool = true;
/// Release build timestamp as vanilla prints it (`WorldVersion.buildTime()`, `Date.toString()`).
pub const WORLD_VERSION_BUILD_TIME: &str = "Tue Sep 15 11:20:48 UTC 2026";
/// Resource pack format ("major.minor").
pub const PACK_VERSION_RESOURCE: &str = "97.1";
/// Data pack format ("major.minor").
pub const PACK_VERSION_DATA: &str = "121.0";
/// Known packs the server offers in ClientboundSelectKnownPacks (vanilla core pack).
pub const KNOWN_PACKS: &[(&str, &str, &str)] = &[("minecraft", "core", "26.3")];
