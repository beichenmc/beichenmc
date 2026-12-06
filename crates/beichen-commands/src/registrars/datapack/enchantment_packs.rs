//! Datapack enchantments: `data/<ns>/enchantment/**/*.json` from the packs
//! `function_packs` resolves (the profile list plus the `/datapack`
//! selection), merged over the vanilla synced set by
//! `mc_rules::enchant::Enchantments::build`.
//!
//! `RegistryDataLoader` reads the `minecraft:enchantment` registry the same
//! way (`Enchantment.DIRECT_CODEC` over each file); `Server::reload_functions`
//! rebuilds the per-server registry with the rest of the pack content, so
//! `/reload` and `/datapack enable|disable` pick a changed file up.

use std::path::PathBuf;

use mc_nbt::Tag;
use mc_protocol::Identifier;

/// The enchantment pack definitions as `(id, value)` for `Enchantments::build`.
pub fn collect_enchantments(packs: &[PathBuf]) -> Vec<(String, Tag)> {
    collect_registry_json(packs, "enchantment")
}

/// One datapack registry as `(id, NBT)`: every `data/<ns>/<dir>/**/*.json` across the packs, read the way
/// `RegistryDataLoader.load` reads a registry (`dir` is the registry's directory, e.g. `enchantment`, `dialog`).
pub fn collect_registry_json(packs: &[PathBuf], dir: &str) -> Vec<(String, Tag)> {
    let mut files = std::collections::HashMap::new();
    for pack in packs {
        let Ok(namespaces) = std::fs::read_dir(pack.join("data")) else { continue };
        let mut ns_dirs: Vec<PathBuf> = namespaces.flatten().map(|e| e.path()).collect();
        ns_dirs.sort();
        for ns_path in ns_dirs {
            let Some(ns) = ns_path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            collect(&ns_path.join(dir), &ns, &mut files);
        }
    }
    let mut ids: Vec<Identifier> = files.keys().cloned().collect();
    ids.sort_by_key(|id| id.to_string());
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(path) = files.remove(&id) else { continue };
        let json = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(json) => json,
                Err(e) => {
                    tracing::error!("Failed to parse {dir} {id} at {}: {e}", path.display());
                    continue;
                }
            },
            Err(e) => {
                tracing::error!("Failed to read {dir} {id} at {}: {e}", path.display());
                continue;
            }
        };
        // `Enchantment.CODEC` (and each registry codec) reads an NBT-shaped map; the pack file is JSON.
        let tag = mc_nbt::json::json_to_nbt(&json);
        if let Tag::Compound(_) = tag {
            out.push((id.to_string(), tag));
        } else {
            tracing::error!("{dir} {id} is not a JSON object");
        }
    }
    out
}

/// Every `*.json` under `dir`, id = `<ns>:<rel/path>` (`FileToIdConverter`).
fn collect(dir: &std::path::Path, ns: &str, out: &mut std::collections::HashMap<Identifier, PathBuf>) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(rel) = path.strip_prefix(dir) else { continue };
            let stem = rel.with_extension("").to_string_lossy().replace('\\', "/");
            let Ok(id) = format!("{ns}:{stem}").parse::<Identifier>() else { continue };
            out.insert(id, path);
        }
    }
}
