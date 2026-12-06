//! The datapack `item_modifier` registry: `data/<ns>/item_modifier/**/*.json`, one loot
//! function per file (`Registries.ITEM_MODIFIER`, read as `LootItemFunctions.ROOT_CODEC`).
//! `/item modify` and its `from … <modifier>` tails resolve their id here
//! (`ResourceOrIdArgument.lootModifier`), and `/reload` rebuilds the registry with the
//! functions. Vanilla ships no item modifiers, so every entry comes from a pack.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use mc_loot::LootFunction;
use mc_protocol::Identifier;

/// `modifier id → the parsed function`. Shared, so a command can hold one across a
/// borrow of the server it applies to.
#[derive(Default, Clone)]
pub struct ItemModifierLibrary {
    modifiers: Arc<HashMap<Identifier, Arc<LootFunction>>>,
}

impl ItemModifierLibrary {
    /// `ResourceOrIdArgument.ReferenceResult.resolve`: the registry entry for `id`.
    pub fn get(&self, id: &Identifier) -> Option<Arc<LootFunction>> {
        self.modifiers.get(id).cloned()
    }

    /// Every loaded modifier id (the parser's registry check, `ParseRegistries::load`).
    pub fn ids(&self) -> impl Iterator<Item = &Identifier> {
        self.modifiers.keys()
    }

    pub fn len(&self) -> usize {
        self.modifiers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.modifiers.is_empty()
    }

    /// `RegistryDataLoader.load`: every `data/<ns>/item_modifier/**/*.json` across `packs`,
    /// later packs winning per id. A file the function parser rejects (a function the loot
    /// model does not implement, say) is logged and left out, as the predicate registry does.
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
                crate::predicate_library::collect(&ns_path.join("item_modifier"), &ns, &mut files);
            }
        }
        let mut ids: Vec<Identifier> = files.keys().cloned().collect();
        ids.sort_by_key(|id| id.to_string());
        let mut modifiers = HashMap::with_capacity(ids.len());
        for id in ids {
            let Some(path) = files.remove(&id) else { continue };
            let json = match std::fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                    Ok(json) => json,
                    Err(e) => {
                        tracing::error!("Failed to parse item modifier {id} at {}: {e}", path.display());
                        continue;
                    }
                },
                Err(e) => {
                    tracing::error!("Failed to read item modifier {id} at {}: {e}", path.display());
                    continue;
                }
            };
            match mc_loot::parse_item_modifier(&json) {
                Ok(function) => {
                    modifiers.insert(id, Arc::new(function));
                }
                Err(e) => tracing::error!("Failed to parse item modifier {id}: {e}"),
            }
        }
        Self { modifiers: Arc::new(modifiers) }
    }
}

impl mc_loot::ItemModifierLookup for ItemModifierLibrary {
    /// `FunctionReference` resolution: `name` is the `minecraft:`-qualified modifier id.
    fn item_modifier(&self, name: &str) -> Option<&LootFunction> {
        let id: Identifier = name.parse().ok()?;
        self.modifiers.get(&id).map(|f| &**f)
    }
}
