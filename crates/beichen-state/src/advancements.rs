//! Per-player advancement and recipe-book state store (`AdvancementStore`),
//! with datapack advancement overlay support (`P1-08`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use mc_advancements::{Advancement, AdvancementTree, PlayerAdvancements};
use mc_data::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};
use rustc_hash::FxHashMap;
use uuid::Uuid;

static HAS_CUSTOM_TREE: AtomicBool = AtomicBool::new(false);
static CUSTOM_TREE: RwLock<Option<Arc<AdvancementTree>>> = RwLock::new(None);

/// Active advancement tree handle (borrowed static vanilla tree, or an `Arc`
/// datapack overlay dropped cleanly on the next `/reload`).
#[derive(Clone)]
pub enum ActiveTree {
    Static(&'static AdvancementTree),
    Custom(Arc<AdvancementTree>),
}

impl std::ops::Deref for ActiveTree {
    type Target = AdvancementTree;

    #[inline]
    fn deref(&self) -> &AdvancementTree {
        match self {
            Self::Static(t) => t,
            Self::Custom(t) => t,
        }
    }
}

/// The active advancement tree: the datapack-overlaid tree when installed by
/// `/reload`, otherwise the vanilla tree parsed once.
#[inline]
pub fn tree() -> ActiveTree {
    if HAS_CUSTOM_TREE.load(Ordering::Relaxed)
        && let Some(t) = CUSTOM_TREE.read().unwrap_or_else(|e| e.into_inner()).clone()
    {
        return ActiveTree::Custom(t);
    }
    ActiveTree::Static(
        AdvancementTree::vanilla()
            .unwrap_or_else(|e| panic!("vanilla advancement data is malformed: {e}")),
    )
}

/// Install (or clear) the active datapack advancement tree.
pub fn install_tree(custom: Option<AdvancementTree>) {
    let mut guard = CUSTOM_TREE.write().unwrap_or_else(|e| e.into_inner());
    match custom {
        Some(t) => {
            *guard = Some(Arc::new(t));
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
    let vanilla = match mc_advancements::tree::vanilla_entries() {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("advancements reload: failed to load vanilla advancements: {e}");
            return None;
        }
    };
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

/// Capacity in `u64` words of [`RecipeSet`]'s inline vanilla recipe bitset
/// (`32 * 64 = 2048` bits covers all ~1,400+ vanilla recipes with zero heap allocs).
const RECIPE_BITSET_WORDS: usize = 32;
const RECIPE_BITSET_BITS: usize = RECIPE_BITSET_WORDS * 64;

struct VanillaRecipeIndex {
    ids: Box<[&'static str]>,
    by_id: FxHashMap<&'static str, u16>,
}

static VANILLA_RECIPE_INDEX: LazyLock<VanillaRecipeIndex> = LazyLock::new(|| {
    let table = beichen_menu::recipebook::manager_recipes();
    let count = table.len().min(RECIPE_BITSET_BITS);
    let mut ids = Vec::with_capacity(count);
    let mut by_id = FxHashMap::with_capacity_and_hasher(count, Default::default());
    for (idx, m) in table.iter().take(count).enumerate() {
        ids.push(m.id);
        by_id.insert(m.id, idx as u16);
    }
    VanillaRecipeIndex { ids: ids.into_boxed_slice(), by_id }
});

#[inline]
fn vanilla_recipe_bit(id: &str) -> Option<usize> {
    VANILLA_RECIPE_INDEX.by_id.get(id).map(|&idx| idx as usize)
}

/// Compact per-player set of recipe ids: inline 256-byte bitset for all
/// vanilla recipes (zero heap allocations, O(1) lookup) plus an empty-by-default
/// `BTreeSet<String>` overflow for custom/plugin/datapack recipes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecipeSet {
    bits: [u64; RECIPE_BITSET_WORDS],
    vanilla_len: u16,
    overflow: BTreeSet<String>,
}

impl RecipeSet {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.vanilla_len as usize + self.overflow.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.vanilla_len == 0 && self.overflow.is_empty()
    }

    #[inline]
    pub fn contains(&self, id: &str) -> bool {
        if let Some(bit) = vanilla_recipe_bit(id) {
            (self.bits[bit >> 6] & (1u64 << (bit & 63))) != 0
        } else {
            self.overflow.contains(id)
        }
    }

    #[inline]
    pub fn insert(&mut self, id: String) -> bool {
        if let Some(bit) = vanilla_recipe_bit(&id) {
            let word = &mut self.bits[bit >> 6];
            let mask = 1u64 << (bit & 63);
            if (*word & mask) == 0 {
                *word |= mask;
                self.vanilla_len += 1;
                true
            } else {
                false
            }
        } else {
            self.overflow.insert(id)
        }
    }

    #[inline]
    pub fn insert_str(&mut self, id: &str) -> bool {
        if let Some(bit) = vanilla_recipe_bit(id) {
            let word = &mut self.bits[bit >> 6];
            let mask = 1u64 << (bit & 63);
            if (*word & mask) == 0 {
                *word |= mask;
                self.vanilla_len += 1;
                true
            } else {
                false
            }
        } else {
            self.overflow.insert(id.to_owned())
        }
    }

    #[inline]
    pub fn remove(&mut self, id: &str) -> bool {
        if let Some(bit) = vanilla_recipe_bit(id) {
            let word = &mut self.bits[bit >> 6];
            let mask = 1u64 << (bit & 63);
            if (*word & mask) != 0 {
                *word &= !mask;
                self.vanilla_len -= 1;
                true
            } else {
                false
            }
        } else {
            self.overflow.remove(id)
        }
    }

    pub fn clear(&mut self) {
        self.bits = [0; RECIPE_BITSET_WORDS];
        self.vanilla_len = 0;
        self.overflow.clear();
    }

    pub fn iter(&self) -> RecipeSetIter<'_> {
        RecipeSetIter {
            bits: &self.bits,
            word_idx: 0,
            cur_word: self.bits[0],
            ids: &VANILLA_RECIPE_INDEX.ids,
            overflow: self.overflow.iter(),
        }
    }
}

pub struct RecipeSetIter<'a> {
    bits: &'a [u64; RECIPE_BITSET_WORDS],
    word_idx: usize,
    cur_word: u64,
    ids: &'a [&'static str],
    overflow: std::collections::btree_set::Iter<'a, String>,
}

impl<'a> Iterator for RecipeSetIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        while self.word_idx < RECIPE_BITSET_WORDS {
            if self.cur_word != 0 {
                let tz = self.cur_word.trailing_zeros() as usize;
                self.cur_word &= self.cur_word - 1;
                let idx = (self.word_idx << 6) + tz;
                if let Some(&id) = self.ids.get(idx) {
                    return Some(id);
                }
            } else {
                self.word_idx += 1;
                if self.word_idx < RECIPE_BITSET_WORDS {
                    self.cur_word = self.bits[self.word_idx];
                }
            }
        }
        self.overflow.next().map(String::as_str)
    }
}

impl<'a> IntoIterator for &'a RecipeSet {
    type Item = &'a str;
    type IntoIter = RecipeSetIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl FromIterator<String> for RecipeSet {
    fn from_iter<T: IntoIterator<Item = String>>(iter: T) -> Self {
        let mut set = Self::new();
        for id in iter {
            set.insert(id);
        }
        set
    }
}

/// Per-player advancement state, keyed by player UUID.
#[derive(Default)]
pub struct AdvancementStore {
    pub players: FxHashMap<Uuid, PlayerState>,
}

/// What the server keeps per player: advancement progress and the recipe book's unlocked set.
pub struct PlayerState {
    pub advancements: PlayerAdvancements,
    pub recipes: RecipeSet,
    pub recipe_highlight: RecipeSet,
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
                    st.advancements.to_save(&old_tree, mc_data::DATA_VERSION),
                )
            })
            .collect();
        install_tree(custom);
        let new_tree = tree();
        for (uuid, data) in saved {
            if let Some(st) = self.players.get_mut(&uuid) {
                st.advancements = PlayerAdvancements::from_save(&new_tree, &data)
                    .unwrap_or_else(|_| PlayerAdvancements::new(&new_tree));
            }
        }
    }

    pub fn state_mut(&mut self, uuid: Uuid) -> &mut PlayerState {
        self.players.entry(uuid).or_insert_with(|| PlayerState {
            advancements: PlayerAdvancements::new(&tree()),
            recipes: RecipeSet::new(),
            recipe_highlight: RecipeSet::new(),
            book_settings: Default::default(),
            joined_tick: 0,
        })
    }

    pub fn recipes_of(&self, uuid: Uuid) -> Option<&RecipeSet> {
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

    pub fn recipe_highlight(&self, uuid: Uuid) -> Option<&RecipeSet> {
        self.players.get(&uuid).map(|s| &s.recipe_highlight)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_set_handles_vanilla_and_custom_recipes() {
        if mc_data::resolve_data_dir().is_err() {
            return;
        }
        let mut set = RecipeSet::new();
        assert!(set.is_empty());
        assert!(set.insert_str("minecraft:crafting_table"));
        assert!(!set.insert_str("minecraft:crafting_table"));
        assert!(set.insert("custom:magic_sword".to_string()));
        assert!(!set.insert("custom:magic_sword".to_string()));
        assert_eq!(set.len(), 2);
        assert!(set.contains("minecraft:crafting_table"));
        assert!(set.contains("custom:magic_sword"));
        let collected: Vec<&str> = set.iter().collect();
        assert!(collected.contains(&"minecraft:crafting_table"));
        assert!(collected.contains(&"custom:magic_sword"));
        assert!(set.remove("minecraft:crafting_table"));
        assert!(!set.contains("minecraft:crafting_table"));
        assert_eq!(set.len(), 1);
        assert!(set.remove("custom:magic_sword"));
        assert!(set.is_empty());
    }
}
