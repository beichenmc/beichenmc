//! The datapack `predicate` registry: `data/<ns>/predicate/**/*.json`, loaded
//! from unpacked directories and `.zip` packs via [`PackStack`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use mc_data::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};
use mc_loot::LootCondition;
use mc_protocol::Identifier;
use rustc_hash::FxHashSet;
use serde_json::Value;

/// `predicate id → the parsed condition`, shared via `Arc` so callers can clone
/// cheaply across server borrows.
#[derive(Default, Clone)]
pub struct PredicateLibrary {
    conditions: Arc<HashMap<Identifier, LootCondition>>,
    /// Vanilla predicate ids masked out by a pack's `filter.block`.
    masked_vanilla: Arc<FxHashSet<String>>,
}

impl PredicateLibrary {
    /// Look up a pack-loaded predicate by [`Identifier`].
    pub fn get(&self, id: &Identifier) -> Option<&LootCondition> {
        self.conditions.get(id)
    }

    /// Resolve a predicate id against pack overrides first, respecting
    /// `filter.block` masks, and falling back to the embedded vanilla predicate
    /// table when unmasked (`execute if predicate`, selector `predicate=`).
    pub fn resolve(&self, id: &Identifier) -> Option<&LootCondition> {
        if let Some(cond) = self.conditions.get(id) {
            return Some(cond);
        }
        let full = id.to_string();
        if self.masked_vanilla.contains(&full) {
            return None;
        }
        mc_loot::vanilla_predicate(&full)
    }

    /// Whether a vanilla predicate id was explicitly masked out by a pack's
    /// `pack.mcmeta` `filter.block`.
    pub fn is_vanilla_masked(&self, id: &str) -> bool {
        self.masked_vanilla.contains(id)
    }

    /// Every loaded pack predicate id, for tab completion and parse registries.
    pub fn ids(&self) -> impl Iterator<Item = &Identifier> {
        self.conditions.keys()
    }

    pub fn len(&self) -> usize {
        self.conditions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.conditions.is_empty()
    }

    /// Load every `data/<ns>/predicate/**/*.json` across `packs` (directories or
    /// `.zip` archives), later packs winning per id.
    pub fn load(packs: &[PathBuf]) -> Self {
        let stack = PackStack::open_lenient(packs);
        Self::load_from_stack(&stack)
    }

    /// Load predicates from an already-opened [`PackStack`].
    pub fn load_from_stack(stack: &PackStack) -> Self {
        let collected = stack.collect_latest_lenient("predicate", "json", MAX_ENTRY_BYTES);
        let mut keys: Vec<String> = collected.entries.keys().cloned().collect();
        keys.sort();
        let mut conditions = HashMap::with_capacity(keys.len());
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
                    tracing::error!("Failed to read predicate {id}: invalid UTF-8: {e}");
                    continue;
                }
            };
            let json = match serde_json::from_str::<Value>(&text) {
                Ok(json) => json,
                Err(e) => {
                    tracing::error!("Failed to parse predicate {id}: {e}");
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
        let mut masked_vanilla = FxHashSet::default();
        if let Some(vanilla_ids) = mc_data::datapack_ids::vanilla("minecraft:predicate") {
            for vid in vanilla_ids {
                if !collected.entries.contains_key(vid)
                    && stack.is_vanilla_filtered("predicate", vid, "json")
                {
                    masked_vanilla.insert(vid.to_string());
                }
            }
        }
        Self {
            conditions: Arc::new(conditions),
            masked_vanilla: Arc::new(masked_vanilla),
        }
    }
}

impl mc_loot::PredicateLookup for PredicateLibrary {
    fn resolve_predicate(&self, name: &str) -> mc_loot::PredicateResolve<'_> {
        if let Ok(id) = name.parse::<Identifier>() {
            if let Some(cond) = self.conditions.get(&id) {
                return mc_loot::PredicateResolve::Found(cond);
            }
        }
        if self.masked_vanilla.contains(name) {
            return mc_loot::PredicateResolve::Masked;
        }
        mc_loot::PredicateResolve::NotOverridden
    }
}
