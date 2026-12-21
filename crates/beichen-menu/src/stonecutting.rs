//! Stonecutting recipes — port of
//! `StonecutterRecipe` + the
//! `SelectableRecipe.SingleInputSet` view `StonecutterMenu` consults
//! (`StonecutterMenu.setupRecipeList`).
//!
//! Rows are embedded from `assets/stonecutting.json` in vanilla recipe-id
//! order (the `RecipeManager` TreeMap order `RecipeMap.getRecipesFor` scans).

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use mc_protocol::item::ItemStack;

use crate::recipes::{parse_ingredient, parse_result, Ingredient, ResultSpec, TableEntry};

/// One `StonecutterRecipe`.
#[derive(Clone, Debug)]
pub struct StonecuttingRecipe {
    pub id: Cow<'static, str>,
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

pub(crate) fn parse_stonecutting_recipe(v: &serde_json::Value) -> Option<StonecuttingRecipe> {
    if v.get("type").and_then(|t| t.as_str()) != Some("minecraft:stonecutting") {
        return None;
    }
    let input = v.get("ingredient").and_then(parse_ingredient)?;
    let result = v.get("result").and_then(parse_result)?;
    let id = v.get("_id").and_then(|s| s.as_str())?;
    Some(StonecuttingRecipe {
        id: Cow::Owned(id.to_owned()),
        input,
        result,
    })
}

static HAS_DATAPACK_STONECUTTING: AtomicBool = AtomicBool::new(false);
static DATAPACK_STONECUTTING: RwLock<Vec<Arc<StonecuttingRecipe>>> = RwLock::new(Vec::new());

pub(crate) fn set_datapack_recipes(list: Vec<Arc<StonecuttingRecipe>>) {
    let has = !list.is_empty();
    *DATAPACK_STONECUTTING.write().unwrap_or_else(|e| e.into_inner()) = list;
    HAS_DATAPACK_STONECUTTING.store(has, Ordering::Release);
}

pub fn datapack_recipes() -> Vec<Arc<StonecuttingRecipe>> {
    if !HAS_DATAPACK_STONECUTTING.load(Ordering::Relaxed) {
        return Vec::new();
    }
    DATAPACK_STONECUTTING
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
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
        out.push(StonecuttingRecipe { id: Cow::Borrowed(id.to_owned().leak()), input, result });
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
pub fn select_by_input(input: &ItemStack) -> Vec<TableEntry<StonecuttingRecipe>> {
    let mut out: Vec<TableEntry<StonecuttingRecipe>> = Vec::new();
    if HAS_DATAPACK_STONECUTTING.load(Ordering::Relaxed) {
        let dp = DATAPACK_STONECUTTING.read().unwrap_or_else(|e| e.into_inner());
        for r in dp.iter() {
            if r.matches(input) {
                out.push(TableEntry::Dynamic(Arc::clone(r)));
            }
        }
    }
    let any_disabled = crate::recipes::has_disabled_vanilla();
    for r in RECIPES.iter() {
        if any_disabled && crate::recipes::is_vanilla_disabled(&r.id) {
            continue;
        }
        if r.matches(input) {
            out.push(TableEntry::Static(r));
        }
    }
    out
}

/// `RecipePropertySet.STONECUTTER_INPUT`-style test
/// (`StonecutterMenu.quickMoveStack`'s "can be cut" gate).
pub fn accepts_input(input: &ItemStack) -> bool {
    if input.is_empty() {
        return false;
    }
    if HAS_DATAPACK_STONECUTTING.load(Ordering::Relaxed) {
        let dp = DATAPACK_STONECUTTING.read().unwrap_or_else(|e| e.into_inner());
        if dp.iter().any(|r| r.matches(input)) {
            return true;
        }
    }
    let any_disabled = crate::recipes::has_disabled_vanilla();
    RECIPES.iter().any(|r| {
        !(any_disabled && crate::recipes::is_vanilla_disabled(&r.id)) && r.matches(input)
    })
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
