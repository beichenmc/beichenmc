//! The datapack `item_modifier` registry: `data/<ns>/item_modifier/**/*.json`,
//! loaded from unpacked directories and `.zip` packs via [`PackStack`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use mc_data::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};
use mc_loot::LootFunction;
use mc_protocol::Identifier;

/// `modifier id → the parsed function`. Shared, so a command can hold one across a
/// borrow of the server it applies to.
#[derive(Default, Clone)]
pub struct ItemModifierLibrary {
    modifiers: Arc<HashMap<Identifier, Arc<LootFunction>>>,
}

impl ItemModifierLibrary {
    /// Look up a loaded item modifier by [`Identifier`].
    pub fn get(&self, id: &Identifier) -> Option<Arc<LootFunction>> {
        self.modifiers.get(id).cloned()
    }

    /// Every loaded modifier id (used by `ParseRegistries::load` and tab completion).
    pub fn ids(&self) -> impl Iterator<Item = &Identifier> {
        self.modifiers.keys()
    }

    pub fn len(&self) -> usize {
        self.modifiers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.modifiers.is_empty()
    }

    /// Load every `data/<ns>/item_modifier/**/*.json` across `packs` (directories
    /// or `.zip` archives), later packs winning per id.
    pub fn load(packs: &[PathBuf]) -> Self {
        let stack = PackStack::open_lenient(packs);
        Self::load_from_stack(&stack)
    }

    /// Load item modifiers from an already-opened [`PackStack`].
    pub fn load_from_stack(stack: &PackStack) -> Self {
        let collected = stack.collect_latest_lenient("item_modifier", "json", MAX_ENTRY_BYTES);
        let mut keys: Vec<String> = collected.entries.keys().cloned().collect();
        keys.sort();
        let mut modifiers = HashMap::with_capacity(keys.len());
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
                    tracing::error!("Failed to read item modifier {id}: invalid UTF-8: {e}");
                    continue;
                }
            };
            let json = match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(json) => json,
                Err(e) => {
                    tracing::error!("Failed to parse item modifier {id}: {e}");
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
