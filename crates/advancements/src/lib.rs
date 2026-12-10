//! `mc-advancements` — the vanilla advancement data, its tree, and the per-player progress
//! model (`net.minecraft.advancements.*` and `server/PlayerAdvancements` in 26.2).
//!
//! The 1688 vanilla advancement files (`data/minecraft/advancement/**`: story, nether, end,
//! adventure, husbandry and the recipe unlocks) are loaded at runtime via
//! `mc_data::resolve_asset_path("advancements/advancement", ...)`.
//!
//! Modules:
//! - [`model`] — `Advancement`, `DisplayInfo`, `AdvancementRewards`, `AdvancementRequirements`,
//!   `Criterion` and their JSON parser.
//! - [`tree`] — `AdvancementTree` / `AdvancementNode`, parent linking, the grid layout.
//! - [`progress`] — `AdvancementProgress` / `CriterionProgress` and the save-file codec.
//! - [`player`] — `PlayerAdvancements`: award, revoke, dirty tracking, file round trip.
//! - [`triggers`] — criterion triggers: typed conditions, game events and their matching.
//! - [`visibility`] — `AdvancementVisibilityEvaluator`.

#![forbid(unsafe_code)]

pub mod model;
pub mod player;
pub mod progress;
pub mod tree;
pub mod triggers;
pub mod visibility;

mod layout;

pub use model::{
    Advancement, AdvancementRequirements, AdvancementRewards, AdvancementType, Criterion,
    DisplayInfo, ItemTemplate, ParseError, VANILLA_TRIGGERS,
};
pub use player::{AdvancementUpdate, AwardOutcome, PlayerAdvancements};
pub use progress::{AdvancementProgress, CriterionProgress, format_obtained, parse_obtained};
pub use tree::{AdvancementNode, AdvancementTree, vanilla_entries};
pub use triggers::{Conditions, Event, InventoryView, TriggerInstance, TriggerKind};
pub use visibility::evaluate_visibility;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

static ADVANCEMENTS_STORE: OnceLock<&'static [(&'static str, &'static str)]> = OnceLock::new();

fn walk_json(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), mc_data::DataError> {
    let entries = fs::read_dir(dir).map_err(|e| {
        mc_data::DataError(format!("read `{}`: {e}", dir.display()))
    })?;
    for entry in entries {
        let p = entry
            .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", dir.display())))?
            .path();
        if p.is_dir() {
            walk_json(&p, out)?;
        } else if p.extension().is_some_and(|e| e == "json") {
            out.push(p);
        }
    }
    Ok(())
}

pub(crate) fn read_advancement_files() -> Result<Vec<(String, String)>, mc_data::DataError> {
    let dir = mc_data::resolve_asset_path(
        "advancements/advancement",
        Some("crates/advancements/assets/advancement"),
    )?;
    let mut files = Vec::new();
    walk_json(&dir, &mut files)?;
    files.sort();

    let mut rows: Vec<(String, String)> = Vec::with_capacity(files.len());
    for path in &files {
        let rel = path
            .strip_prefix(&dir)
            .map_err(|e| mc_data::DataError(format!("{}: {e}", path.display())))?
            .with_extension("")
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(path)
            .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", path.display())))?;
        rows.push((format!("minecraft:{rel}"), text));
    }
    Ok(rows)
}

fn load_advancements() -> Result<&'static [(&'static str, &'static str)], mc_data::DataError> {
    if let Some(cached) = ADVANCEMENTS_STORE.get() {
        return Ok(cached);
    }
    let raw = read_advancement_files()?;
    let mut rows: Vec<(&'static str, &'static str)> = Vec::with_capacity(raw.len());
    for (k, v) in raw {
        let key: &'static str = Box::leak(k.into_boxed_str());
        let val: &'static str = Box::leak(v.into_boxed_str());
        rows.push((key, val));
    }
    let leaked: &'static [(&'static str, &'static str)] = Box::leak(rows.into_boxed_slice());
    let _ = ADVANCEMENTS_STORE.set(leaked);
    Ok(ADVANCEMENTS_STORE.get().copied().unwrap_or(leaked))
}

/// Validates that the vanilla advancement runtime data directory is available.
///
/// Does not leak raw JSON strings into a permanent process-global store:
/// [`AdvancementTree::vanilla`] parses directly from disk into typed structs
/// and drops the temporary JSON buffers immediately.
pub fn init() -> Result<(), mc_data::DataError> {
    mc_data::resolve_asset_path(
        "advancements/advancement",
        Some("crates/advancements/assets/advancement"),
    )
    .map(|_| ())
}

/// Every vanilla advancement file: `(minecraft:<path>, JSON)`, sorted by path.
pub static ADVANCEMENTS: LazyLock<&'static [(&'static str, &'static str)]> = LazyLock::new(|| {
    load_advancements().unwrap_or_else(|e| panic!("failed to load advancements runtime data: {e}"))
});
