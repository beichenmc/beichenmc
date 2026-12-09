//! Datapack registry collectors (`enchantment`, `dialog`, etc.) backed by
//! [`mc_data::pack::PackStack`] so both unpacked directories and `.zip` packs
//! work identically.

use std::path::PathBuf;

use mc_data::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};
use mc_nbt::Tag;
use mc_protocol::Identifier;

/// The enchantment pack definitions as `(id, value)` for `Enchantments::build`.
pub fn collect_enchantments(packs: &[PathBuf]) -> Vec<(String, Tag)> {
    collect_registry_json(packs, "enchantment")
}

/// Same, from an already-opened [`PackStack`].
pub fn collect_enchantments_from_stack(stack: &PackStack) -> Vec<(String, Tag)> {
    collect_registry_json_from_stack(stack, "enchantment")
}

/// One datapack registry as `(id, NBT)`: every `data/<ns>/<dir>/**/*.json` across
/// the packs (directories or `.zip` archives).
pub fn collect_registry_json(packs: &[PathBuf], dir: &str) -> Vec<(String, Tag)> {
    let stack = PackStack::open_lenient(packs);
    collect_registry_json_from_stack(&stack, dir)
}

/// Same, from an already-opened [`PackStack`].
pub fn collect_registry_json_from_stack(stack: &PackStack, dir: &str) -> Vec<(String, Tag)> {
    let collected = stack.collect_latest_lenient(dir, "json", MAX_ENTRY_BYTES);
    let mut keys: Vec<String> = collected.entries.keys().cloned().collect();
    keys.sort();
    let mut out = Vec::with_capacity(keys.len());
    for raw_id in keys {
        let Ok(id) = raw_id.parse::<Identifier>() else {
            continue;
        };
        let Some(bytes) = collected.entries.get(&raw_id) else {
            continue;
        };
        let text = match utf8_strip_bom(bytes.clone()) {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("Failed to read {dir} {id}: invalid UTF-8: {e}");
                continue;
            }
        };
        let json = match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(json) => json,
            Err(e) => {
                tracing::error!("Failed to parse {dir} {id}: {e}");
                continue;
            }
        };
        let tag = mc_nbt::json::json_to_nbt(&json);
        if let Tag::Compound(_) = tag {
            out.push((id.to_string(), tag));
        } else {
            tracing::error!("{dir} {id} is not a JSON object");
        }
    }
    out
}
