//! Per-player advancement and recipe-book state store (`AdvancementStore`).

use std::collections::BTreeSet;

use mc_advancements::{AdvancementTree, PlayerAdvancements};
use rustc_hash::FxHashMap;
use uuid::Uuid;

/// The vanilla tree, parsed once.
pub fn tree() -> &'static AdvancementTree {
    AdvancementTree::vanilla()
        .unwrap_or_else(|e| panic!("vanilla advancement data is malformed: {e}"))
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
