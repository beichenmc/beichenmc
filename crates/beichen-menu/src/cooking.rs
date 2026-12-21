//! Cooking recipes + furnace fuel values — ports of
//! `AbstractCookingRecipe` and the
//! `DataComponents.COOKING_FUEL` lookups of
//! `AbstractFurnaceBlockEntity`
//! (26.3, protocol 777).
//!
//! Recipes are embedded from `assets/cooking.json` — the four cooking types
//! of, sorted by recipe id
//! (the registry order `RecipeMap.create` walks,;
//! datapack elements register in `Identifier` order, path then namespace).
//! `RecipeManager.getRecipeFor` → `RecipeMap.getRecipesFor(...).findFirst()`
//! takes the first match, and
//! `finalizeRecipeLoading` feeds the furnace-input `RecipePropertySet` in that
//! same order.
//!
//! Fuel is embedded from `assets/fuel.json`: one row per item with a
//! `minecraft:cooking_fuel` component (347 in 26.3), with its burn time and
//! speed multiplier already evaluated for a normal furnace and for a
//! `minecraft:block/fast_cooking` block (smoker, blast furnace). Both files
//! come from `tools/extractor/gen_cooking.js`.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use mc_data::item::Item;
use mc_protocol::item::ItemStack;
use rustc_hash::FxHashMap;

use crate::recipes::{parse_ingredient, parse_result, Ingredient, ResultSpec, TableEntry};

/// `RecipeType` of one cooking family — picks the recipe table a furnace
/// consults (`AbstractFurnaceBlockEntity.quickCheck`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookingKind {
    /// `RecipeType.SMELTING` (furnace).
    Smelting,
    /// `RecipeType.BLASTING` (blast furnace).
    Blasting,
    /// `RecipeType.SMOKING` (smoker).
    Smoking,
    /// `RecipeType.CAMPFIRE_COOKING` (campfire).
    Campfire,
}

impl CookingKind {
    /// `RecipeType` registry name.
    pub fn recipe_type(self) -> &'static str {
        match self {
            CookingKind::Smelting => "minecraft:smelting",
            CookingKind::Blasting => "minecraft:blasting",
            CookingKind::Smoking => "minecraft:smoking",
            CookingKind::Campfire => "minecraft:campfire_cooking",
        }
    }
}

/// One `AbstractCookingRecipe` row.
#[derive(Clone, Debug)]
pub struct CookingRecipe {
    /// `ResourceKey<Recipe<?>>` — `minecraft:<file stem>`.
    pub id: Cow<'static, str>,
    pub kind: CookingKind,
    pub input: Ingredient,
    pub result: ResultSpec,
    /// `AbstractCookingRecipe.cookingTime()` (`cookingtime`).
    pub cooking_time: i32,
    /// `AbstractCookingRecipe.experience()` (`experience`).
    pub experience: f32,
}

impl CookingRecipe {
    /// `AbstractCookingRecipe.assemble(input)` — the result template with the
    /// input stack's count pinned to 1 (`ItemStackTemplate.create()`).
    pub fn assemble(&self) -> ItemStack {
        self.result.create()
    }

    /// `AbstractCookingRecipe.matches(input, level)`.
    pub fn matches(&self, input: &ItemStack) -> bool {
        self.input.test(input)
    }
}

/// Parse one cooking recipe JSON object (vanilla extracted row or datapack
/// `data/<ns>/recipe/*.json` with `"_id"` injected).
pub(crate) fn parse_cooking_recipe(v: &serde_json::Value) -> Option<CookingRecipe> {
    let kind = match v.get("type").and_then(|t| t.as_str()) {
        Some("minecraft:smelting") => CookingKind::Smelting,
        Some("minecraft:blasting") => CookingKind::Blasting,
        Some("minecraft:smoking") => CookingKind::Smoking,
        Some("minecraft:campfire_cooking") => CookingKind::Campfire,
        _ => return None,
    };
    let input = v.get("ingredient").and_then(parse_ingredient)?;
    let result = v.get("result").and_then(parse_result)?;
    let id = v.get("_id").and_then(|s| s.as_str())?;
    let default_time = match kind {
        CookingKind::Smelting => 200,
        CookingKind::Blasting | CookingKind::Smoking => 100,
        CookingKind::Campfire => 600,
    };
    let cooking_time = v
        .get("cookingtime")
        .and_then(|c| c.as_i64())
        .map(|c| c as i32)
        .unwrap_or(default_time);
    let experience = v.get("experience").and_then(|e| e.as_f64()).unwrap_or(0.0) as f32;
    Some(CookingRecipe {
        id: Cow::Owned(id.to_owned()),
        kind,
        input,
        result,
        cooking_time,
        experience,
    })
}

static HAS_DATAPACK_COOKING: AtomicBool = AtomicBool::new(false);
static DATAPACK_COOKING: RwLock<Vec<Arc<CookingRecipe>>> = RwLock::new(Vec::new());

pub(crate) fn set_datapack_recipes(list: Vec<Arc<CookingRecipe>>) {
    let has = !list.is_empty();
    *DATAPACK_COOKING.write().unwrap_or_else(|e| e.into_inner()) = list;
    HAS_DATAPACK_COOKING.store(has, Ordering::Release);
}

pub fn datapack_recipes() -> Vec<Arc<CookingRecipe>> {
    if !HAS_DATAPACK_COOKING.load(Ordering::Relaxed) {
        return Vec::new();
    }
    DATAPACK_COOKING
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Every cooking recipe in vanilla id order (`RecipeManager.prepare` order
/// across all four types — the order `find_cooking` scans).
static RECIPES: LazyLock<Vec<CookingRecipe>> = LazyLock::new(|| {
    let text = crate::read_menu_asset("cooking.json")
        .unwrap_or_else(|e| panic!("failed to load cooking.json: {e}"));
    let json: Vec<serde_json::Value> = serde_json::from_str(&text)
        .expect("cooking.json");
    let mut out = Vec::with_capacity(json.len());
    for v in &json {
        match parse_cooking_recipe(v) {
            Some(mut r) => {
                // Static vanilla table is constructed once per process; leak once
                // so `ManagerRecipe` keeps `&'static str` ids with zero reload leaks.
                r.id = Cow::Borrowed(Box::leak(r.id.into_owned().into_boxed_str()));
                out.push(r);
            }
            None => tracing::warn!("dropped cooking recipe: {v}"),
        }
    }
    tracing::info!("loaded {} cooking recipes", out.len());
    out
});

/// All cooking recipes in vanilla id order.
pub fn recipes() -> &'static [CookingRecipe] {
    &RECIPES
}

/// O(1) vanilla cooking lookup table `[CookingKind as usize][Item.0 as usize]`.
/// Holds the first matching recipe in vanilla `RECIPES` order for every item.
static COOKING_LUT: LazyLock<[Box<[Option<&'static CookingRecipe>]>; 4]> = LazyLock::new(|| {
    let count = Item::count();
    let mut luts = [
        vec![None; count].into_boxed_slice(),
        vec![None; count].into_boxed_slice(),
        vec![None; count].into_boxed_slice(),
        vec![None; count].into_boxed_slice(),
    ];
    for r in RECIPES.iter() {
        let slot = &mut luts[r.kind as usize];
        for id in r.input.item_ids() {
            if let Some(cell) = slot.get_mut(id as usize)
                && cell.is_none()
            {
                *cell = Some(r);
            }
        }
    }
    luts
});

static RECIPE_BY_ID: LazyLock<FxHashMap<&'static str, &'static CookingRecipe>> = LazyLock::new(|| {
    let mut map = FxHashMap::with_capacity_and_hasher(RECIPES.len(), Default::default());
    for r in RECIPES.iter() {
        if let Cow::Borrowed(id) = r.id {
            map.entry(id).or_insert(r);
        }
    }
    map
});

/// `RecipeManager.CachedCheck.getRecipeFor` / `RecipeMap.getRecipesFor` →
/// `findFirst` — the first recipe of `kind` whose ingredient matches.
/// Datapack cooking recipes are checked first; disabled/masked vanilla ids are skipped.
pub fn find_cooking(kind: CookingKind, input: &ItemStack) -> Option<TableEntry<CookingRecipe>> {
    if input.is_empty() {
        return None;
    }
    if HAS_DATAPACK_COOKING.load(Ordering::Relaxed) {
        let dp = DATAPACK_COOKING.read().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = dp.iter().find(|r| r.kind == kind && r.matches(input)) {
            return Some(TableEntry::Dynamic(Arc::clone(r)));
        }
    }
    let any_disabled = crate::recipes::has_disabled_vanilla();
    if !any_disabled {
        return COOKING_LUT[kind as usize]
            .get(input.item.0 as usize)
            .copied()
            .flatten()
            .map(TableEntry::Static);
    }
    RECIPES
        .iter()
        .find(|r| {
            r.kind == kind
                && !crate::recipes::is_vanilla_disabled(&r.id)
                && r.matches(input)
        })
        .map(TableEntry::Static)
}

/// `RecipeManager.byKey` — recipe id → row (used by the furnace XP award,
/// which stores ids in `RecipesUsed`).
pub fn recipe_by_id(id: &str) -> Option<TableEntry<CookingRecipe>> {
    if HAS_DATAPACK_COOKING.load(Ordering::Relaxed) {
        let dp = DATAPACK_COOKING.read().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = dp.iter().find(|r| r.id == id) {
            return Some(TableEntry::Dynamic(Arc::clone(r)));
        }
    }
    if crate::recipes::has_disabled_vanilla() && crate::recipes::is_vanilla_disabled(id) {
        return None;
    }
    RECIPE_BY_ID.get(id).copied().map(TableEntry::Static)
}

/// `RecipePropertySet` membership for a cooking input set — `AbstractFurnaceMenu
/// .canSmelt` / `SmokerBlock` gates. The set is exactly the union of the
/// family's recipe ingredients, so a match test is equivalent.
pub fn accepts_input(kind: CookingKind, input: &ItemStack) -> bool {
    find_cooking(kind, input).is_some()
}

// ---------------------------------------------------------------------------
// Furnace fuel
// ---------------------------------------------------------------------------

/// One `minecraft:cooking_fuel` item, resolved for
/// a normal furnace and for a `minecraft:block/fast_cooking` block (smoker,
/// blast furnace).
#[derive(Clone, Copy, Debug)]
struct FuelEntry {
    /// Item id; the table is sorted by it for `binary_search`.
    item: u16,
    /// `CookingFuel.burnTime` for a normal furnace
    /// (`AbstractFurnaceBlockEntity.getBurnDuration`).
    burn_time: i32,
    /// The same reference resolved with `fast_cooking` true.
    fast_burn_time: i32,
    /// `CookingFuel.speedMultiplier` for a normal furnace
    /// (`AbstractFurnaceBlockEntity.getSpeedMultiplier`).
    speed_multiplier: f32,
    /// The same reference resolved with `fast_cooking` true.
    fast_speed_multiplier: f32,
}

/// The `minecraft:cooking_fuel` table, built once from `assets/fuel.json`
/// (`tools/extractor/gen_cooking.js`).
pub struct FuelValues {
    /// Sorted by item id.
    entries: Vec<FuelEntry>,
    /// `minecraft:block/fast_cooking` block names (smoker, blast furnace).
    fast_blocks: Vec<String>,
}

static FUEL: LazyLock<FuelValues> = LazyLock::new(|| {
    let text = crate::read_menu_asset("fuel.json")
        .unwrap_or_else(|e| panic!("failed to load fuel.json: {e}"));
    let json: serde_json::Value =
        serde_json::from_str(&text).expect("fuel.json");
    let fast_blocks = json["fast_cooking_blocks"]
        .as_array()
        .expect("fast_cooking_blocks")
        .iter()
        .map(|b| b.as_str().expect("fast_cooking block name").to_owned())
        .collect();
    let rows = json["fuel"].as_array().expect("fuel rows");
    let mut entries: Vec<FuelEntry> = rows
        .iter()
        .filter_map(|v| {
            let name = v["item"].as_str().expect("fuel item");
            let Some(item) = Item::from_name(name) else {
                tracing::warn!("dropped fuel row for unknown item {name}");
                return None;
            };
            Some(FuelEntry {
                item: item.0,
                burn_time: v["burn_time"].as_i64().expect("burn_time") as i32,
                fast_burn_time: v["fast_burn_time"].as_i64().expect("fast_burn_time") as i32,
                speed_multiplier: v["speed_multiplier"].as_f64().expect("speed_multiplier") as f32,
                fast_speed_multiplier: v["fast_speed_multiplier"]
                    .as_f64()
                    .expect("fast_speed_multiplier") as f32,
            })
        })
        .collect();
    entries.sort_unstable_by_key(|e| e.item);
    FuelValues { entries, fast_blocks }
});

/// `FuelValues` for the 26.3 `minecraft:cooking_fuel` component.
pub fn fuel_values() -> &'static FuelValues {
    &FUEL
}

impl FuelValues {
    fn entry(&self, stack: &ItemStack) -> Option<&FuelEntry> {
        if stack.is_empty() {
            return None;
        }
        self.entries
            .binary_search_by_key(&stack.item.0, |e| e.item)
            .ok()
            .map(|i| &self.entries[i])
    }

    /// `AbstractFurnaceBlockEntity.canPlaceItem` fuel test
    /// : the item has a `minecraft:cooking_fuel` component.
    pub fn is_fuel(&self, stack: &ItemStack) -> bool {
        self.entry(stack).is_some()
    }

    /// `AbstractFurnaceBlockEntity.getBurnDuration`; 0 for a
    /// non-fuel stack.
    pub fn burn_duration(&self, stack: &ItemStack, fast: bool) -> i32 {
        self.entry(stack).map_or(0, |e| if fast { e.fast_burn_time } else { e.burn_time })
    }

    /// `AbstractFurnaceBlockEntity.getSpeedMultiplier`; 1.0
    /// (the `ResolvableFloat` default) for a non-fuel stack.
    pub fn speed_multiplier(&self, stack: &ItemStack, fast: bool) -> f32 {
        self.entry(stack)
            .map_or(1.0, |e| if fast { e.fast_speed_multiplier } else { e.speed_multiplier })
    }

    /// `minecraft:block/fast_cooking` (`predicate/block/fast_cooking.json`):
    /// the furnace block is a smoker or blast furnace.
    pub fn is_fast_cooking_block(&self, block_name: &str) -> bool {
        self.fast_blocks.iter().any(|b| b == block_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    #[test]
    fn cooking_tables_load() {
        let all = recipes();
        assert!(all.len() >= 100, "expected the full cooking corpus, got {}", all.len());
        // Iron ore: smelting 200t/0.7xp, blasting 200t/0.7xp (26.3 `cookingtime`;
        // a blast furnace halves it through the fuel speed, not the recipe).
        let smelt = find_cooking(CookingKind::Smelting, &stack("minecraft:iron_ore")).unwrap();
        assert_eq!(smelt.cooking_time, 200);
        assert!((smelt.experience - 0.7).abs() < 1e-6);
        assert_eq!(smelt.assemble().item, Item::from_name("minecraft:iron_ingot").unwrap());
        let blast = find_cooking(CookingKind::Blasting, &stack("minecraft:iron_ore")).unwrap();
        assert_eq!(blast.cooking_time, 200);
        // A smelting-only input is not a blasting input.
        assert!(find_cooking(CookingKind::Blasting, &stack("minecraft:porkchop")).is_none());
        assert!(find_cooking(CookingKind::Smoking, &stack("minecraft:porkchop")).is_some());
        assert!(find_cooking(CookingKind::Campfire, &stack("minecraft:porkchop")).is_some());
        assert_eq!(
            find_cooking(CookingKind::Campfire, &stack("minecraft:porkchop")).unwrap().cooking_time,
            600
        );
    }

    #[test]
    fn cooking_lut_matches_linear_scan_for_every_item() {
        for kind in [CookingKind::Smelting, CookingKind::Blasting, CookingKind::Smoking, CookingKind::Campfire] {
            for id in 0..Item::count() {
                let s = ItemStack { item: Item(id as u16), count: 1, patch: Default::default() };
                let fast = find_cooking(kind, &s).map(|r| r.id.clone());
                let slow = recipes().iter().find(|r| r.kind == kind && r.matches(&s)).map(|r| r.id.clone());
                assert_eq!(fast, slow, "mismatch for kind={kind:?} item={}", s.item.name());
            }
        }
    }

    #[test]
    fn fuel_table_resolves_every_row() {
        let text = crate::read_menu_asset("fuel.json").expect("fuel.json");
        let rows: serde_json::Value = serde_json::from_str(&text).unwrap();
        let n = rows["fuel"].as_array().unwrap().len();
        assert_eq!(fuel_values().entries.len(), n);
        assert_eq!(n, 347, "347 items carry minecraft:cooking_fuel in 26.3");
    }

    #[test]
    fn fuel_values_match_26_3_components() {
        let f = fuel_values();
        // Normal furnace: `burn_time` and `speed_multiplier` from the component.
        assert_eq!(f.burn_duration(&stack("minecraft:coal"), false), 1600);
        assert_eq!(f.burn_duration(&stack("minecraft:charcoal"), false), 1600);
        assert_eq!(f.burn_duration(&stack("minecraft:coal_block"), false), 16000);
        assert_eq!(f.burn_duration(&stack("minecraft:lava_bucket"), false), 20000);
        assert_eq!(f.burn_duration(&stack("minecraft:blaze_rod"), false), 2400);
        assert_eq!(f.burn_duration(&stack("minecraft:oak_planks"), false), 300);
        assert_eq!(f.burn_duration(&stack("minecraft:oak_log"), false), 300);
        assert_eq!(f.burn_duration(&stack("minecraft:oak_slab"), false), 150);
        assert_eq!(f.burn_duration(&stack("minecraft:stick"), false), 100);
        assert_eq!(f.burn_duration(&stack("minecraft:white_wool"), false), 100);
        assert_eq!(f.burn_duration(&stack("minecraft:white_carpet"), false), 67);
        assert_eq!(f.burn_duration(&stack("minecraft:dried_kelp_block"), false), 4001);
        assert_eq!(f.burn_duration(&stack("minecraft:bamboo"), false), 50);
        assert_eq!(f.burn_duration(&stack("minecraft:oak_boat"), false), 1200);
        assert_eq!(f.speed_multiplier(&stack("minecraft:coal"), false), 1.0);
        // Smoker / blast furnace (`fast_cooking`): half the burn time, double speed.
        assert_eq!(f.burn_duration(&stack("minecraft:coal"), true), 800);
        assert_eq!(f.burn_duration(&stack("minecraft:white_carpet"), true), 33);
        assert_eq!(f.speed_multiplier(&stack("minecraft:coal"), true), 2.0);
        assert!(f.is_fast_cooking_block("minecraft:smoker"));
        assert!(f.is_fast_cooking_block("minecraft:blast_furnace"));
        assert!(!f.is_fast_cooking_block("minecraft:furnace"));
        // Not fuel: burn time 0, speed 1.0. Crimson/warped wood carry no
        // `cooking_fuel` component in 26.3, so the non-flammable removal is data.
        assert!(!f.is_fuel(&stack("minecraft:crimson_planks")));
        assert!(!f.is_fuel(&stack("minecraft:warped_stem")));
        assert!(!f.is_fuel(&stack("minecraft:iron_ingot")));
        assert!(!f.is_fuel(&stack("minecraft:bucket")));
        assert_eq!(f.burn_duration(&stack("minecraft:crimson_planks"), false), 0);
        assert_eq!(f.speed_multiplier(&stack("minecraft:crimson_planks"), true), 1.0);
    }
}
