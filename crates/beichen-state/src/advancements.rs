//! Per-player advancement and recipe-book state store (`AdvancementStore`),
//! with datapack advancement overlay support (`P1-08`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use mc_advancements::{Advancement, AdvancementTree, PlayerAdvancements};
use mc_data::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};
use rustc_hash::FxHashMap;
use uuid::Uuid;

static HAS_CUSTOM_TREE: AtomicBool = AtomicBool::new(false);
static CUSTOM_TREE: RwLock<Option<&'static AdvancementTree>> = RwLock::new(None);

/// The active advancement tree: the datapack-overlaid tree when installed by
/// `/reload`, otherwise the vanilla tree parsed once.
#[inline]
pub fn tree() -> &'static AdvancementTree {
    if HAS_CUSTOM_TREE.load(Ordering::Relaxed)
        && let Some(t) = *CUSTOM_TREE.read().unwrap_or_else(|e| e.into_inner())
    {
        return t;
    }
    AdvancementTree::vanilla()
        .unwrap_or_else(|e| panic!("vanilla advancement data is malformed: {e}"))
}

/// Install (or clear) the active datapack advancement tree.
pub fn install_tree(custom: Option<AdvancementTree>) {
    let mut guard = CUSTOM_TREE.write().unwrap_or_else(|e| e.into_inner());
    match custom {
        Some(t) => {
            let leaked: &'static AdvancementTree = Box::leak(Box::new(t));
            *guard = Some(leaked);
            HAS_CUSTOM_TREE.store(true, Ordering::Release);
        }
        None => {
            *guard = None;
            HAS_CUSTOM_TREE.store(false, Ordering::Release);
        }
    }
}

/// Build an overlaid [`AdvancementTree`] from `stack` (`data/<ns>/advancement/**/*.json`
/// + `filter.block` masks over the vanilla tree). Returns `None` if no pack added,
/// replaced, or filtered any advancement.
pub fn load_tree_from_stack(stack: &PackStack) -> Option<AdvancementTree> {
    if stack.is_empty() {
        return None;
    }
    let collected = stack.collect_latest_lenient("advancement", "json", MAX_ENTRY_BYTES);
    let vanilla = mc_advancements::tree::vanilla_entries().ok()?;
    let any_filtered = vanilla
        .iter()
        .any(|(id, _)| stack.is_vanilla_filtered("advancement", id, "json"));
    if collected.entries.is_empty() && !any_filtered {
        return None;
    }

    let mut merged: BTreeMap<String, Advancement> = BTreeMap::new();
    for (id, adv) in vanilla {
        if !stack.is_vanilla_filtered("advancement", &id, "json") {
            merged.insert(id, adv);
        }
    }

    let mut keys: Vec<String> = collected.entries.keys().cloned().collect();
    keys.sort();
    for id in keys {
        let Some(bytes) = collected.entries.get(&id) else {
            continue;
        };
        let text = match utf8_strip_bom(bytes.clone()) {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("Failed to read advancement {id}: invalid UTF-8: {e}");
                continue;
            }
        };
        let json = match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("Failed to parse advancement {id}: {e}");
                continue;
            }
        };
        match Advancement::from_json(&json) {
            Ok(adv) => {
                merged.insert(id, adv);
            }
            Err(e) => tracing::error!("Failed to parse advancement {id}: {e}"),
        }
    }

    let (built, warnings) = AdvancementTree::build_lenient(merged.into_iter().collect());
    for w in warnings {
        tracing::warn!("advancements reload: {w}");
    }
    Some(built)
}

/// Per-player advancement state, keyed by player UUID.
#[derive(Default)]
pub struct AdvancementStore {
    pub players: FxHashMap<Uuid, PlayerState>,
}

/// What the server keeps per player: advancement progress and the recipe book's unlocked set.
pub struct PlayerState {
    pub advancements: PlayerAdvancements,
    pub recipes: BTreeSet<String>,
    pub recipe_highlight: BTreeSet<String>,
    pub book_settings: mc_protocol::packets::play_clientbound_ui::RecipeBookSettings,
    pub joined_tick: u64,
}

impl AdvancementStore {
    /// Swap the active advancement tree and remap every loaded player's progress
    /// by advancement id into the new tree's arena indices.
    pub fn reload_tree(&mut self, custom: Option<AdvancementTree>) {
        let old_tree = tree();
        let saved: Vec<(Uuid, serde_json::Value)> = self
            .players
            .iter()
            .map(|(&uuid, st)| {
                (
                    uuid,
                    st.advancements.to_save(old_tree, mc_data::DATA_VERSION),
                )
            })
            .collect();
        install_tree(custom);
        let new_tree = tree();
        for (uuid, data) in saved {
            if let Some(st) = self.players.get_mut(&uuid) {
                st.advancements = PlayerAdvancements::from_save(new_tree, &data)
                    .unwrap_or_else(|_| PlayerAdvancements::new(new_tree));
            }
        }
    }

    pub fn state_mut(&mut self, uuid: Uuid) -> &mut PlayerState {
        self.players.entry(uuid).or_insert_with(|| PlayerState {
            advancements: PlayerAdvancements::new(tree()),
            recipes: BTreeSet::new(),
            recipe_highlight: BTreeSet::new(),
            book_settings: Default::default(),
            joined_tick: 0,
        })
    }

    pub fn recipes_of(&self, uuid: Uuid) -> Option<&BTreeSet<String>> {
        self.players.get(&uuid).map(|s| &s.recipes)
    }

    pub fn book_settings(
        &self,
        uuid: Uuid,
    ) -> Option<&mc_protocol::packets::play_clientbound_ui::RecipeBookSettings> {
        self.players.get(&uuid).map(|s| &s.book_settings)
    }

    pub fn book_settings_mut(
        &mut self,
        uuid: Uuid,
    ) -> Option<&mut mc_protocol::packets::play_clientbound_ui::RecipeBookSettings> {
        self.players.get_mut(&uuid).map(|s| &mut s.book_settings)
    }

    pub fn recipe_highlight(&self, uuid: Uuid) -> Option<&BTreeSet<String>> {
        self.players.get(&uuid).map(|s| &s.recipe_highlight)
    }
}
