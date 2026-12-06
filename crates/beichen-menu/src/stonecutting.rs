//! Stonecutting recipes — port of
//! `StonecutterRecipe` + the
//! `SelectableRecipe.SingleInputSet` view `StonecutterMenu` consults
//! (`StonecutterMenu.setupRecipeList`).
//!
//! Rows are embedded from `assets/stonecutting.json` in vanilla recipe-id
//! order (the `RecipeManager` TreeMap order `RecipeMap.getRecipesFor` scans).

use std::sync::LazyLock;

use mc_protocol::item::ItemStack;

use crate::recipes::{parse_ingredient, parse_result, Ingredient, ResultSpec};

/// One `StonecutterRecipe`.
#[derive(Clone, Debug)]
pub struct StonecuttingRecipe {
    pub id: &'static str,
    pub input: Ingredient,
    pub result: ResultSpec,
}

impl StonecuttingRecipe {
    /// `StonecutterRecipe.assemble(input)`.
    pub fn assemble(&self) -> ItemStack {
        self.result.create()
    }

    pub fn matches(&self, input: &ItemStack) -> bool {
        self.input.test(input)
    }
}

static RECIPES: LazyLock<Vec<StonecuttingRecipe>> = LazyLock::new(|| {
    let text = crate::read_menu_asset("stonecutting.json")
        .unwrap_or_else(|e| panic!("failed to load stonecutting.json: {e}"));
    let json: Vec<serde_json::Value> =
        serde_json::from_str(&text).expect("stonecutting.json");
    let mut out = Vec::with_capacity(json.len());
    for v in &json {
        let Some(input) = v.get("ingredient").and_then(parse_ingredient) else {
            tracing::warn!("dropped stonecutting recipe without a parsable ingredient: {v}");
            continue;
        };
        let Some(result) = v.get("result").and_then(parse_result) else {
            tracing::warn!("dropped stonecutting recipe without a parsable result: {v}");
            continue;
        };
        let Some(id) = v.get("_id").and_then(|s| s.as_str()) else {
            tracing::warn!("dropped stonecutting recipe without an id: {v}");
            continue;
        };
        out.push(StonecuttingRecipe { id: id.to_owned().leak(), input, result });
    }
    tracing::info!("loaded {} stonecutting recipes", out.len());
    out
});

/// All stonecutting recipes in vanilla id order.
pub fn recipes() -> &'static [StonecuttingRecipe] {
    &RECIPES
}

/// `SelectableRecipe.SingleInputSet.selectByInput(item)` — the recipes whose
/// ingredient matches, in recipe-id order (the order the menu's
/// `selectedRecipeIndex` indexes into).
pub fn select_by_input(input: &ItemStack) -> Vec<&'static StonecuttingRecipe> {
    RECIPES.iter().filter(|r| r.matches(input)).collect()
}

/// `RecipePropertySet.STONECUTTER_INPUT`-style test
/// (`StonecutterMenu.quickMoveStack`'s "can be cut" gate).
pub fn accepts_input(input: &ItemStack) -> bool {
    !input.is_empty() && RECIPES.iter().any(|r| r.matches(input))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    #[test]
    fn stonecutting_tables_load() {
        assert!(recipes().len() >= 250, "got {}", recipes().len());
        let stone = select_by_input(&stack("minecraft:stone"));
        assert!(!stone.is_empty());
        assert!(stone.iter().all(|r| r.input.test(&stack("minecraft:stone"))));
        assert!(accepts_input(&stack("minecraft:andesite")));
        assert!(!accepts_input(&stack("minecraft:diamond")));
    }
}
