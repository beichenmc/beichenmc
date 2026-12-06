//! Bundled level archives used by `world.create-level-from-bundle`.
//!
//! Pure ZIP/directory unpacking lives in [`beichen_state::bundle`] so
//! `fuzz/fuzz_targets/zip_bundle.rs` stays `wasmtime`-free under
//! `--no-default-features`; this module re-exports it and adds the
//! `HostOps`-bound [`create_level_without_dragon_fight`] helper.

pub use beichen_state::bundle::{
    MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES, copy_tree_over, delete_tree, dimension_dir,
    has_region_data, install_bundle, install_bundle_over, plan_unpack, unpack_bundle,
};

use beichen_state::hooks::HostOps;
use beichen_state::level::LevelId;

/// Create the level `key` as the named vanilla dimension type and suppress the
/// ender-dragon fight a dragon-fight type would start. `None` for an unknown
/// type, a key in use, or an invalid key.
pub fn create_level_without_dragon_fight(
    server: &mut dyn HostOps,
    key: &str,
    dimension_type: &str,
) -> Option<LevelId> {
    let lid = server.add_level_typed(key, dimension_type, None)?;
    let level = server.level_mut(lid);
    if level.spec.has_ender_dragon_fight {
        level.spec.has_ender_dragon_fight = false;
        level.dragon_fight = None;
    }
    Some(lid)
}
