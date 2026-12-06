//! The datapack `predicate` registry: `data/<ns>/predicate/**/*.json`
//! (`RegistryDataLoader` layer `minecraft:predicate`, files matching
//! `LootItemCondition.DIRECT_CODEC`).
//!
//! Vanilla reads it through the reloadable registries; `predicate=` in an
//! entity selector resolves its id there and tests the condition with a
//! `LootContextParamSets.SELECTOR` context — `THIS_ENTITY` and `ORIGIN` of
//! the candidate entity, no other params
//! (`EntitySelectorOptions`, the `predicate` option). The port loads the
//! same files from the pack list the function library uses, so `/reload`
//! rebuilds both.

use std::collections::HashMap;
use std::path::PathBuf;

use mc_loot::LootCondition;
use mc_protocol::Identifier;
use serde_json::Value;

/// `predicate id → the parsed condition` (`Holder<LootItemCondition>`).
#[derive(Default)]
pub struct PredicateLibrary {
    conditions: HashMap<Identifier, LootCondition>,
}

impl PredicateLibrary {
    /// `reloadableRegistries().lookup().get(id)`.
    pub fn get(&self, id: &Identifier) -> Option<&LootCondition> {
        // `minecraft` is the default namespace, like every id lookup.
        self.conditions.get(id)
    }

    /// Every loaded predicate id (`PredicateLibrary` keys), for tab completion of `execute if predicate`.
    pub fn ids(&self) -> impl Iterator<Item = &Identifier> {
        self.conditions.keys()
    }

    pub fn len(&self) -> usize {
        self.conditions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.conditions.is_empty()
    }

    /// `RegistryDataLoader.load`: every `data/<ns>/predicate/**/*.json` across
    /// `packs`, later packs winning per id.
    pub fn load(packs: &[PathBuf]) -> Self {
        let mut files: HashMap<Identifier, PathBuf> = HashMap::new();
        for pack in packs {
            let Ok(namespaces) = std::fs::read_dir(pack.join("data")) else { continue };
            let mut ns_dirs: Vec<PathBuf> = namespaces.flatten().map(|e| e.path()).collect();
            ns_dirs.sort();
            for ns_path in ns_dirs {
                let Some(ns) = ns_path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                let root = ns_path.join("predicate");
                collect(&root, &ns, &mut files);
            }
        }
        let mut ids: Vec<Identifier> = files.keys().cloned().collect();
        ids.sort_by_key(|id| id.to_string());
        let mut conditions = HashMap::with_capacity(ids.len());
        for id in ids {
            let Some(path) = files.remove(&id) else { continue };
            let json = match std::fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(json) => json,
                    Err(e) => {
                        tracing::error!("Failed to parse predicate {id} at {}: {e}", path.display());
                        continue;
                    }
                },
                Err(e) => {
                    tracing::error!("Failed to read predicate {id} at {}: {e}", path.display());
                    continue;
                }
            };
            match mc_loot::parse_predicate_condition(&json) {
                Ok(condition) => {
                    conditions.insert(id, condition);
                }
                Err(e) => tracing::error!("Failed to parse predicate {id}: {e}"),
            }
        }
        Self { conditions }
    }
}

/// Every `*.json` under `dir`, id = `<ns>:<rel/path>` (`FileToIdConverter`).
pub fn collect(dir: &std::path::Path, ns: &str, out: &mut HashMap<Identifier, PathBuf>) {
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
