//! The recipe-book view of the recipe tables — `RecipeManager.finalizeRecipeLoading`
//!  and `getSynchronizedItemProperties`
//! `getSynchronizedStonecutterRecipes`, plus the display list
//! `unpackRecipeInfo` builds.
//!
//! One ordered table of every recipe we know (crafting-table + smithing
//! cooking + stonecutting), sorted by recipe id: the registry order
//! `RecipeMap.create` walks (datapack elements
//! register in `Identifier` order, path then namespace).
//! `allDisplays` numbers `RecipeDisplayEntry.id`
//! over that order, so a client's `RecipeDisplayId` means the same thing as
//! ours.
//!
//! Vanilla anchors:
//! - `RECIPE_PROPERTY_SETS` — smithing addition/base/template, the
//!   four single-input cooking sets, and the brewing input/reagent sets
//! each built by `IngredientCollector.asPropertySet`
//!   (`finalizeRecipeLoading` `) over the union of the extractor's ingredients.
//! - `finalizeRecipeLoading` stonecutter pass.
//! - `unpackRecipeInfo`: group ids assigned on first sight of the
//!   group string, one entry per display, `craftingRequirements` empty for
//!   special recipes.
//! - Each recipe's `display()` and `Ingredient.display`

use std::sync::{LazyLock, RwLock};

use mc_data::item::Item;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::Identifier;

use crate::cooking::{self, CookingKind};
use crate::recipes::{self, Ingredient, Recipe, TransmuteResult};
use crate::stonecutting;

/// `minecraft:recipe_book_category` registry ids.
pub mod category {
    use std::sync::LazyLock;

    fn id(name: &str) -> i32 {
        mc_data::registry::protocol_id("minecraft:recipe_book_category", &format!("minecraft:{name}"))
            .unwrap_or_else(|| panic!("recipe_book_category {name} is embedded"))
    }
    pub static CRAFTING_BUILDING_BLOCKS: LazyLock<i32> = LazyLock::new(|| id("crafting_building_blocks"));
    pub static CRAFTING_REDSTONE: LazyLock<i32> = LazyLock::new(|| id("crafting_redstone"));
    pub static CRAFTING_EQUIPMENT: LazyLock<i32> = LazyLock::new(|| id("crafting_equipment"));
    pub static CRAFTING_MISC: LazyLock<i32> = LazyLock::new(|| id("crafting_misc"));
    pub static FURNACE_FOOD: LazyLock<i32> = LazyLock::new(|| id("furnace_food"));
    pub static FURNACE_BLOCKS: LazyLock<i32> = LazyLock::new(|| id("furnace_blocks"));
    pub static FURNACE_MISC: LazyLock<i32> = LazyLock::new(|| id("furnace_misc"));
    pub static BLAST_FURNACE_BLOCKS: LazyLock<i32> = LazyLock::new(|| id("blast_furnace_blocks"));
    pub static BLAST_FURNACE_MISC: LazyLock<i32> = LazyLock::new(|| id("blast_furnace_misc"));
    pub static SMOKER_FOOD: LazyLock<i32> = LazyLock::new(|| id("smoker_food"));
    pub static STONECUTTER: LazyLock<i32> = LazyLock::new(|| id("stonecutter"));
    pub static SMITHING: LazyLock<i32> = LazyLock::new(|| id("smithing"));
    pub static CAMPFIRE: LazyLock<i32> = LazyLock::new(|| id("campfire"));
}

/// `RecipeManager.ServerDisplayInfo` — one display
/// entry plus the recipe it belongs to. The parent is reduced to its id: the
/// placement path resolves the recipe again (`byKey`).
#[derive(Clone, Debug)]
pub struct ServerDisplayInfo {
    pub display: up::RecipeDisplayEntry,
    /// `parent.id().identifier()`.
    pub recipe_id: String,
}

/// `Recipe`-level metadata the recipe book needs: `category()`/`group()` and
/// `showNotification()`. Parsed once from the embedded recipe tables (a side
/// table keyed by id keeps the `Recipe` variants — also built by plugins —
/// unchanged).
#[derive(Clone, Debug)]
pub struct BookMeta {
    /// `CraftingBookCategory`/`CookingBookCategory` serialized name.
    pub category: String,
    /// `Recipe.group()`, `""` when absent.
    pub group: String,
    /// `Recipe.showNotification()` (`show_notification`, default true).
    pub show_notification: bool,
}

static META: LazyLock<rustc_hash::FxHashMap<Box<str>, BookMeta>> = LazyLock::new(|| {
    let mut map: rustc_hash::FxHashMap<Box<str>, BookMeta> = rustc_hash::FxHashMap::default();
    fn field(v: &serde_json::Value, name: &str) -> Option<String> {
        v.get(name).and_then(|s| s.as_str()).map(str::to_owned)
    }
    fn parse_json_array(file: &str) -> Vec<serde_json::Value> {
        let text = crate::read_menu_asset(file)
            .unwrap_or_else(|e| panic!("failed to load {file}: {e}"));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{file}: {e}"))
    }
    // Parse each embedded JSON DOM transiently and drop it immediately after
    // extracting the compact `BookMeta` records (avoids pinning megabytes of
    // `serde_json::Value` trees for the server's lifetime).
    for file in ["recipes.json", "cooking.json"] {
        let rows = parse_json_array(file);
        for v in &rows {
            let Some(id) = v.get("_id").and_then(|s| s.as_str()) else { continue };
            map.insert(
                id.into(),
                BookMeta {
                    category: field(v, "category").unwrap_or_else(|| "misc".to_owned()),
                    group: field(v, "group").unwrap_or_default(),
                    show_notification: v.get("show_notification").and_then(|b| b.as_bool()).unwrap_or(true),
                },
            );
        }
    }
    for v in &parse_json_array("stonecutting.json") {
        let Some(id) = v.get("_id").and_then(|s| s.as_str()) else { continue };
        map.insert(
            id.into(),
            BookMeta { category: "stonecutter".to_owned(), group: String::new(), show_notification: true },
        );
    }
    map
});

/// `Recipe.getSerializer`-equivalent book metadata for `id`, `None` for a
/// plugin-registered recipe (defaults: `misc`/`""`/notify).
pub fn book_meta(id: &str) -> Option<BookMeta> {
    META.get(id).cloned()
}

/// Which embedded table a recipe id lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableRef {
    /// `recipes::recipes()` — crafting table + smithing.
    Crafting(usize),
    /// `cooking::recipes()`.
    Cooking(usize),
    /// `stonecutting::recipes()`.
    Stonecutting(usize),
    /// A runtime recipe (`Bukkit.addRecipe`); resolved through
    /// `recipes::custom_recipes()`.
    Custom,
    /// A datapack-loaded recipe (any family); resolved through the
    /// `datapack_recipes()` lists. Presence is what the playerdata load
    /// validator ([`table_ref`]) needs — the manager table never holds these,
    /// it is built from the vanilla assets only.
    Datapack,
}

/// Every known recipe, sorted by id: vanilla's `RecipeMap` iteration order
/// (`RecipeManager.finalizeRecipeLoading` walks `this.recipes.values()`).
#[derive(Clone, Copy, Debug)]
pub struct ManagerRecipe {
    pub id: &'static str,
    pub table: TableRef,
}

static MANAGER: LazyLock<Vec<ManagerRecipe>> = LazyLock::new(|| {
    let mut out: Vec<ManagerRecipe> = Vec::with_capacity(1600);
    for (i, r) in recipes::recipes().iter().enumerate() {
        out.push(ManagerRecipe { id: r.id(), table: TableRef::Crafting(i) });
    }
    for (i, r) in cooking::recipes().iter().enumerate() {
        if let std::borrow::Cow::Borrowed(id) = r.id {
            out.push(ManagerRecipe { id, table: TableRef::Cooking(i) });
        }
    }
    for (i, r) in stonecutting::recipes().iter().enumerate() {
        if let std::borrow::Cow::Borrowed(id) = r.id {
            out.push(ManagerRecipe { id, table: TableRef::Stonecutting(i) });
        }
    }
    out.sort_unstable_by(|a, b| a.id.cmp(b.id));
    out
});

/// The ordered recipe table (`RecipeManager.recipes.values()`).
pub fn manager_recipes() -> &'static [ManagerRecipe] {
    &MANAGER
}

/// `RecipeManager.getLearnableRecipes`:
/// the table minus `isSpecial()` recipes, which `/recipe give *` and
/// `/recipe take *` walk. The `CustomRecipe`
/// family is special here; `BrewingRecipe` is special in vanilla too, but
/// brewing recipes are not in this table (`recipes.rs` skips `recipe/brewing/`).
/// Vanilla fixes the list in the constructor, so a recipe a plugin adds at
/// runtime (`RecipeManager.addRecipe`) is not in it either.
pub fn learnable_recipes() -> impl Iterator<Item = &'static ManagerRecipe> {
    let any_disabled = recipes::has_disabled_vanilla();
    MANAGER
        .iter()
        .filter(move |m| !any_disabled || !recipes::is_vanilla_disabled(m.id))
        .filter(|m| match m.table {
            TableRef::Crafting(i) => !recipes::recipes()[i].is_special(),
            _ => true,
        })
}

/// All learnable recipe ids (active vanilla recipes minus special/disabled/masked
/// ones, plus all non-special datapack and plugin custom crafting, cooking, and
/// stonecutting recipes).
pub fn learnable_recipe_ids() -> Vec<String> {
    let mut out: Vec<String> = learnable_recipes().map(|m| m.id.to_owned()).collect();
    for r in recipes::custom_recipes() {
        if !r.is_special() {
            out.push(r.id().to_owned());
        }
    }
    for r in recipes::datapack_recipes() {
        if !r.is_special() {
            out.push(r.id().to_owned());
        }
    }
    for r in cooking::datapack_recipes() {
        out.push(r.id.to_string());
    }
    for r in stonecutting::datapack_recipes() {
        out.push(r.id.to_string());
    }
    out.sort();
    out.dedup();
    out
}

/// `RecipeManager.byKey` — the crafting/smithing recipe behind an id, datapack
/// and plugin recipes included. A vanilla recipe a scenario removed at runtime
/// (`Bukkit.removeRecipe`, `recipes::disable_vanilla`) or a datapack masked is
/// not in the manager any more, so its id resolves to `None` until it is restored.
pub fn recipe_by_id(id: &str) -> Option<Recipe> {
    if let Some(r) = recipes::custom_recipes().into_iter().find(|r| r.id() == id) {
        return Some(r);
    }
    if let Some(r) = recipes::datapack_recipes().into_iter().find(|r| r.id() == id) {
        return Some((*r).clone());
    }
    if let Some(&mr) = MANAGER.iter().find(|m| m.id == id) {
        if recipes::is_vanilla_disabled(id) {
            return None;
        }
        return match mr.table {
            TableRef::Crafting(i) => Some(recipes::recipes()[i].clone()),
            _ => None,
        };
    }
    None
}

/// `RecipeManager.byKey` for any recipe family: `None` when the id is unknown
/// or its vanilla recipe is currently removed. Datapack recipes of every
/// family count as known: vanilla's manager holds them, and the playerdata
/// loader drops ids the manager no longer knows — without the datapack
/// lists here, a datapack recipe unlocked in vanilla would vanish from the
/// player's book on the first beichen load/save cycle.
pub fn table_ref(id: &str) -> Option<TableRef> {
    if let Some(&mr) = MANAGER.iter().find(|m| m.id == id) {
        if recipes::is_vanilla_disabled(id) {
            return None;
        }
        return Some(mr.table);
    }
    if recipes::custom_recipes().iter().any(|r| r.id() == id) {
        return Some(TableRef::Custom);
    }
    if recipes::datapack_recipes().iter().any(|r| r.id() == id)
        || cooking::datapack_recipes().iter().any(|r| r.id == id)
        || stonecutting::datapack_recipes().iter().any(|r| r.id == id)
    {
        return Some(TableRef::Datapack);
    }
    None
}

// ---------------------------------------------------------------------------
// Slot displays
// ---------------------------------------------------------------------------

fn item(name: &str) -> Item {
    Item::from_name(name).unwrap_or_else(|| panic!("{name} is a vanilla item"))
}

fn item_display(item: Item) -> up::SlotDisplay {
    up::SlotDisplay::Item(item.0 as i32)
}

fn template_display(item: Item, count: i32, patch: &mc_protocol::item::DataComponentPatch) -> up::SlotDisplay {
    up::SlotDisplay::ItemStack(mc_protocol::item::ItemStackTemplate { item: item.0 as i32, count, patch: patch.clone() })
}

/// `TransmuteResult` as a result slot (`resultDisplay`): the
/// result item with the result's count and patch, or — when the result keeps the input's item
/// (`KEEP_INPUT_ITEM`) — a `Composite` of one such slot per item the
/// input ingredient admits (`this.input.items()`).
fn transmute_result_display(input: &Ingredient, result: &TransmuteResult, count: i32) -> up::SlotDisplay {
    match result.item {
        Some(item) => template_display(item, count, &result.patch),
        None => up::SlotDisplay::Composite(
            input
                .item_ids()
                .into_iter()
                .map(|id| template_display(Item(id), count, &result.patch))
                .collect(),
        ),
    }
}

/// `Ingredient.display()` — 26.3:
/// `return new SlotDisplay.TagSlotDisplay(this.values);`, i.e. the ingredient
/// is ALWAYS a `TagSlotDisplay` over its `HolderSet<Item>` — a tag stays a
/// named holder set, and a direct item list becomes a direct holder set with
/// one entry per item. 26.2 ( of the 26.2 tree)
/// mapped the direct case to a `Composite` of per-item displays instead; that
/// shape no longer matches the 26.3 codec, and the tag case sent a bare
/// `TagKey` location instead of a holder set.
pub fn ingredient_display(ing: &Ingredient) -> up::SlotDisplay {
    match ing {
        Ingredient::Tag(tag) => {
            let id: Identifier = tag.parse().unwrap_or_else(|_| Identifier::vanilla(tag.clone()));
            up::SlotDisplay::Tag(mc_protocol::item::HolderSet::NamedTag(id))
        }
        Ingredient::Items(items) => {
            up::SlotDisplay::Tag(mc_protocol::item::HolderSet::Direct(items.iter().map(|i| i.0 as i32).collect()))
        }
    }
}

/// `Ingredient.optionalIngredientToDisplay`.
fn optional_ingredient_display(ing: &Option<Ingredient>) -> up::SlotDisplay {
    ing.as_ref().map_or(up::SlotDisplay::Empty, ingredient_display)
}

fn crafting_table() -> up::SlotDisplay {
    item_display(item("minecraft:crafting_table"))
}

fn smithing_table() -> up::SlotDisplay {
    item_display(item("minecraft:smithing_table"))
}

// ---------------------------------------------------------------------------
// PlacementInfo
// ---------------------------------------------------------------------------

/// `PlacementInfo`: the present ingredients plus
/// the grid-slot → ingredient-index map (`-1` = empty pattern cell).
#[derive(Clone, Debug, Default)]
pub struct PlacementInfo {
    pub ingredients: Vec<Ingredient>,
    pub slots_to_ingredient_index: Vec<i32>,
}

impl PlacementInfo {
    /// `PlacementInfo.isImpossibleToPlace`.
    pub fn is_impossible_to_place(&self) -> bool {
        self.slots_to_ingredient_index.is_empty()
    }
}

/// `PlacementInfo.create(list)`: one ingredient per slot, index i.
fn placement_from_list(ingredients: Vec<Ingredient>) -> PlacementInfo {
    let slots = (0..ingredients.len() as i32).collect();
    PlacementInfo { ingredients, slots_to_ingredient_index: slots }
}

/// `PlacementInfo.createFromOptionals`.
fn placement_from_optionals(ingredients: &[Option<Ingredient>]) -> PlacementInfo {
    let mut present = Vec::with_capacity(ingredients.len());
    let mut slots = Vec::with_capacity(ingredients.len());
    let mut placement_index = 0i32;
    for maybe in ingredients {
        match maybe {
            Some(ing) => {
                present.push(ing.clone());
                slots.push(placement_index);
                placement_index += 1;
            }
            None => slots.push(-1),
        }
    }
    PlacementInfo { ingredients: present, slots_to_ingredient_index: slots }
}

/// `Recipe.placementInfo()` for each variant. `None` = `NOT_PLACEABLE`
/// (special recipes: `CustomRecipe.placementInfo`).
pub fn placement_info(recipe: &Recipe) -> Option<PlacementInfo> {
    Some(match recipe {
        Recipe::Shaped { ingredients, .. } => placement_from_optionals(ingredients),
        Recipe::Shapeless { ingredients, .. } => placement_from_list(ingredients.clone()),
        // `DyeRecipe.createPlacementInfo` (`PlacementInfo.create(List.of(target, dye))`).
        Recipe::Dye { target, dye, .. } => placement_from_list(vec![target.clone(), dye.clone()]),
        Recipe::Transmute { input, material, material_max, .. } => {
            // `TransmuteRecipe.createPlacementInfo`: `[input]` +
            // `maxMaterialCount` copies of the material.
            let mut list = Vec::with_capacity(1 + *material_max as usize);
            list.push(input.clone());
            for _ in 0..*material_max {
                list.push(material.clone());
            }
            placement_from_list(list)
        }
        Recipe::Imbue { source, material, .. } => {
            // `ImbueRecipe.createPlacementInfo`: material ×4,
            // source, material ×4 (row-major centre slot).
            let mut list = Vec::with_capacity(9);
            for i in 0..9 {
                list.push(if i == 4 { source.clone() } else { material.clone() });
            }
            placement_from_list(list)
        }
        Recipe::Repair { .. }
        | Recipe::ShieldDecoration { .. }
        | Recipe::BannerDuplicate { .. }
        | Recipe::BookCloning { .. }
        | Recipe::DecoratedPot { .. }
        | Recipe::FireworkRocket { .. }
        | Recipe::FireworkStar { .. }
        | Recipe::FireworkStarFade { .. }
        | Recipe::MapExtending { .. } => return None,
        Recipe::SmithingTransform { template, base, addition, .. } => {
            placement_from_optionals(&[template.clone(), Some(base.clone()), addition.clone()])
        }
        Recipe::SmithingTrim { template, base, addition, .. } => {
            placement_from_list(vec![template.clone(), base.clone(), addition.clone()])
        }
    })
}

// ---------------------------------------------------------------------------
// Displays (unpackRecipeInfo)
// ---------------------------------------------------------------------------

/// `Recipe.display()` — the displays one recipe contributes, in order.
fn recipe_displays(recipe: &Recipe) -> Vec<up::RecipeDisplay> {
    match recipe {
        Recipe::Shaped { width, height, ingredients, result, .. } => vec![up::RecipeDisplay::ShapedCrafting {
            width: *width as i32,
            height: *height as i32,
            ingredients: ingredients.iter().map(optional_ingredient_display).collect(),
            result: Box::new(template_display(result.item, result.count, &result.patch)),
            crafting_station: Box::new(crafting_table()),
        }],
        Recipe::Shapeless { ingredients, result, .. } => vec![up::RecipeDisplay::ShapelessCrafting {
            ingredients: ingredients.iter().map(ingredient_display).collect(),
            result: Box::new(template_display(result.item, result.count, &result.patch)),
            crafting_station: Box::new(crafting_table()),
        }],
        Recipe::Dye { target, dye, .. } => {
            // `DyeRecipe.display()`: a shapeless display of the target and the
            // dye ingredient restricted to stacks with the `dye` component
            // (`OnlyWithComponent`). The result slot is the dyed-slot demo
            // (`SlotDisplay.DyedSlotDemo`, `SlotDisplay::Dyed`).
            let Some(component) = mc_protocol::item::component_id("dye") else {
                return Vec::new();
            };
            let target_display = ingredient_display(target);
            let dye_display = up::SlotDisplay::OnlyWithComponent {
                source: Box::new(ingredient_display(dye)),
                component,
            };
            vec![up::RecipeDisplay::ShapelessCrafting {
                ingredients: vec![target_display.clone(), dye_display.clone()],
                result: Box::new(up::SlotDisplay::Dyed {
                    dye: Box::new(dye_display),
                    target: Box::new(target_display),
                }),
                crafting_station: Box::new(crafting_table()),
            }]
        }
        Recipe::Transmute { input, material, material_min, material_max, add_material_count, result, .. } => {
            // `TransmuteRecipe.display()`: one shapeless display
            // per material count, the result growing by the count when
            // `add_material_count_to_result`.
            let source = ingredient_display(input);
            let material_display = ingredient_display(material);
            let mut slots = vec![source];
            let mut out = Vec::with_capacity((material_max - material_min + 1).max(0) as usize);
            for count in *material_min..=*material_max {
                slots.push(material_display.clone());
                let result_count = if *add_material_count { count + result.count } else { result.count };
                out.push(up::RecipeDisplay::ShapelessCrafting {
                    ingredients: slots.clone(),
                    result: Box::new(transmute_result_display(input, result, result_count)),
                    crafting_station: Box::new(crafting_table()),
                });
            }
            out
        }
        Recipe::Imbue { source, material, result, .. } => {
            // `ImbueRecipe.display()`.
            let m = ingredient_display(material);
            let src = up::SlotDisplay::WithAnyPotion(Box::new(ingredient_display(source)));
            let mut cells = Vec::with_capacity(9);
            for i in 0..9 {
                cells.push(if i == 4 { src.clone() } else { m.clone() });
            }
            vec![up::RecipeDisplay::ShapedCrafting {
                width: 3,
                height: 3,
                ingredients: cells,
                result: Box::new(up::SlotDisplay::WithAnyPotion(Box::new(template_display(result.item, result.count, &result.patch)))),
                crafting_station: Box::new(crafting_table()),
            }]
        }
        // `CustomRecipe` inherits `Recipe.display()`'s empty default (and is
        // special, so it never reaches the display list).
        Recipe::Repair { .. }
        | Recipe::ShieldDecoration { .. }
        | Recipe::BannerDuplicate { .. }
        | Recipe::BookCloning { .. }
        | Recipe::DecoratedPot { .. }
        | Recipe::FireworkRocket { .. }
        | Recipe::FireworkStar { .. }
        | Recipe::FireworkStarFade { .. }
        | Recipe::MapExtending { .. } => Vec::new(),
        Recipe::SmithingTransform { template, base, addition, result, .. } => vec![up::RecipeDisplay::Smithing {
            template: Box::new(optional_ingredient_display(template)),
            base: Box::new(ingredient_display(base)),
            addition: Box::new(optional_ingredient_display(addition)),
            result: Box::new(template_display(result.item, result.count, &result.patch)),
            crafting_station: Box::new(smithing_table()),
        }],
        Recipe::SmithingTrim { template, base, addition, pattern, .. } => {
            // `SlotDisplay.SmithingTrimDemoSlotDisplay(base, material, pattern)`
            // the pattern is a `Holder<TrimPattern>`
            // reference (`TrimPattern.STREAM_CODEC` = id + 1).
            let pattern_id = mc_data::synced::entry_id("minecraft:trim_pattern", pattern)
                .map_or(0, |id| id as i32 + 1);
            let base_d = ingredient_display(base);
            vec![up::RecipeDisplay::Smithing {
                template: Box::new(ingredient_display(template)),
                base: Box::new(base_d.clone()),
                addition: Box::new(ingredient_display(addition)),
                result: Box::new(up::SlotDisplay::SmithingTrim {
                    base: Box::new(base_d.clone()),
                    material: Box::new(ingredient_display(addition)),
                    pattern: pattern_id,
                }),
                crafting_station: Box::new(smithing_table()),
            }]
        }
    }
}

/// `AbstractCookingRecipe.display()`.
fn cooking_display(r: &cooking::CookingRecipe) -> up::RecipeDisplay {
    let icon = match r.kind {
        CookingKind::Smelting => "minecraft:furnace",
        CookingKind::Blasting => "minecraft:blast_furnace",
        CookingKind::Smoking => "minecraft:smoker",
        CookingKind::Campfire => "minecraft:campfire",
    };
    up::RecipeDisplay::Furnace {
        ingredient: Box::new(ingredient_display(&r.input)),
        fuel: Box::new(up::SlotDisplay::AnyFuel),
        result: Box::new(template_display(r.result.item, r.result.count, &r.result.patch)),
        crafting_station: Box::new(item_display(item(icon))),
        duration: r.cooking_time,
        experience: r.experience,
    }
}

/// `StonecutterRecipe.display()`.
fn stonecutter_display(r: &stonecutting::StonecuttingRecipe) -> up::RecipeDisplay {
    up::RecipeDisplay::Stonecutter {
        input: Box::new(ingredient_display(&r.input)),
        result: Box::new(template_display(r.result.item, r.result.count, &r.result.patch)),
        crafting_station: Box::new(item_display(item("minecraft:stonecutter"))),
    }
}

/// `CraftingRecipe.recipeBookCategory`.
fn crafting_category(category: &str) -> i32 {
    match category {
        "building" => *category::CRAFTING_BUILDING_BLOCKS,
        "redstone" => *category::CRAFTING_REDSTONE,
        "equipment" => *category::CRAFTING_EQUIPMENT,
        _ => *category::CRAFTING_MISC,
    }
}

/// `recipeBookCategory()` for the cooking kinds
fn cooking_category(kind: CookingKind, category: &str) -> i32 {
    match kind {
        CookingKind::Smelting => match category {
            "blocks" => *category::FURNACE_BLOCKS,
            "food" => *category::FURNACE_FOOD,
            _ => *category::FURNACE_MISC,
        },
        CookingKind::Blasting => match category {
            "blocks" => *category::BLAST_FURNACE_BLOCKS,
            _ => *category::BLAST_FURNACE_MISC,
        },
        CookingKind::Smoking => *category::SMOKER_FOOD,
        CookingKind::Campfire => *category::CAMPFIRE,
    }
}

fn book_category(recipe: &Recipe, meta: Option<&BookMeta>) -> i32 {
    match recipe {
        // `SmithingRecipe.recipeBookCategory`.
        Recipe::SmithingTransform { .. } | Recipe::SmithingTrim { .. } => *category::SMITHING,
        _ => crafting_category(meta.map_or("misc", |m| m.category.as_str())),
    }
}

/// `unpackRecipeInfo`'s placement check: `Optional.empty()` for
/// special recipes, else the present ingredients.
fn crafting_requirements(recipe: &Recipe) -> Option<Vec<mc_protocol::item::HolderSet>> {
    if recipe.is_special() {
        return None;
    }
    let info = placement_info(recipe)?;
    Some(info.ingredients.iter().map(ingredient_holder_set).collect())
}

/// `Ingredient.CONTENTS_STREAM_CODEC` form of an ingredient
/// a tag reference or the direct item set.
fn ingredient_holder_set(ing: &Ingredient) -> mc_protocol::item::HolderSet {
    match ing {
        Ingredient::Tag(tag) => {
            mc_protocol::item::HolderSet::NamedTag(tag.parse().unwrap_or_else(|_| Identifier::vanilla(tag.clone())))
        }
        Ingredient::Items(items) => mc_protocol::item::HolderSet::Direct(items.iter().map(|i| i.0 as i32).collect()),
    }
}

/// The static `allDisplays`: every enabled display of every embedded recipe,
/// numbered (`RecipeDisplayId.index`) and grouped like `unpackRecipeInfo`.
static DISPLAYS: LazyLock<Vec<ServerDisplayInfo>> = LazyLock::new(|| {
    let mut out: Vec<ServerDisplayInfo> = Vec::with_capacity(2600);
    // `Object2IntMap<String> recipeGroups` — `computeIfAbsent(group, idx ->
    // recipeGroups.size())` assigns ids in first-sight order.
    let mut groups: rustc_hash::FxHashMap<String, i32> = rustc_hash::FxHashMap::default();
    for mr in manager_recipes() {
        let meta = book_meta(mr.id);
        let group_id = match meta.as_ref().map_or("", |m| m.group.as_str()) {
            "" => None,
            g => {
                let next = groups.len() as i32;
                Some(*groups.entry(g.to_owned()).or_insert(next))
            }
        };
        let (displays, category, requirements) = match mr.table {
            TableRef::Crafting(i) => {
                let r = &recipes::recipes()[i];
                let displays = recipe_displays(r);
                let requirements = crafting_requirements(r);
                (displays, book_category(r, meta.as_ref()), requirements)
            }
            TableRef::Cooking(i) => {
                let r = &cooking::recipes()[i];
                let category = cooking_category(r.kind, meta.as_ref().map_or("misc", |m| m.category.as_str()));
                // `SingleItemRecipe.placementInfo` = `PlacementInfo.create(input)`.
                let requirements = Some(vec![ingredient_holder_set(&r.input)]);
                (vec![cooking_display(r)], category, requirements)
            }
            TableRef::Stonecutting(i) => {
                let r = &stonecutting::recipes()[i];
                let requirements = Some(vec![ingredient_holder_set(&r.input)]);
                (vec![stonecutter_display(r)], *category::STONECUTTER, requirements)
            }
            TableRef::Custom | TableRef::Datapack => (Vec::new(), *category::CRAFTING_MISC, None),
        };
        for display in displays {
            let id = out.len() as i32;
            out.push(ServerDisplayInfo {
                display: up::RecipeDisplayEntry {
                    id,
                    display,
                    group: group_id,
                    category,
                    crafting_requirements: requirements.clone(),
                },
                recipe_id: mr.id.to_owned(),
            });
        }
    }
    tracing::info!("recipe book: {} display entries", out.len());
    out
});

/// recipe id → display indices, built once (`RecipeManager.recipeToDisplay`). A join or `/recipe give *` asks for one id at a
/// time; without the index each ask is a linear scan of every display.
static DISPLAYS_BY_RECIPE: LazyLock<rustc_hash::FxHashMap<String, Vec<i32>>> = LazyLock::new(|| {
    let mut map: rustc_hash::FxHashMap<String, Vec<i32>> = rustc_hash::FxHashMap::default();
    for d in DISPLAYS.iter() {
        map.entry(d.recipe_id.clone()).or_default().push(d.display.id);
    }
    map
});

/// Displays of plugin-registered and datapack-loaded recipes, appended after the
/// static block so a client's ids stay valid for the whole process (`allDisplays`
/// grows in vanilla too when a datapack reloads).
static CUSTOM_DISPLAYS: RwLock<Vec<ServerDisplayInfo>> = RwLock::new(Vec::new());
/// Strictly monotonic high-water mark for dynamic display ids so removing and
/// re-registering a custom recipe never reuses an id a client may still cache.
static NEXT_CUSTOM_DISPLAY_ID: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(0);

fn alloc_custom_display_id(table: &[ServerDisplayInfo]) -> i32 {
    use std::sync::atomic::Ordering;
    let floor = DISPLAYS.len() as i32;
    let table_max = table
        .iter()
        .map(|d| d.display.id + 1)
        .max()
        .unwrap_or(floor)
        .max(floor);
    let mut cur = NEXT_CUSTOM_DISPLAY_ID.load(Ordering::Relaxed);
    loop {
        let next = cur.max(table_max);
        match NEXT_CUSTOM_DISPLAY_ID.compare_exchange_weak(
            cur,
            next + 1,
            Ordering::SeqCst,
            Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(observed) => cur = observed,
        }
    }
}

/// Remove cached display entries for `recipe_id`, returning the removed display
/// ids so callers can emit `ClientboundRecipeBookRemovePacket`.
pub fn remove_custom_displays(recipe_id: &str) -> Vec<i32> {
    let mut table = CUSTOM_DISPLAYS.write().expect("custom display lock poisoned");
    let mut removed = Vec::new();
    table.retain(|d| {
        if d.recipe_id == recipe_id {
            removed.push(d.display.id);
            false
        } else {
            true
        }
    });
    removed
}

/// Rebuild display entries for active datapack recipes (crafting, cooking,
/// stonecutting) whenever `/reload` refreshes the datapack recipe overlay.
pub(crate) fn rebuild_datapack_displays() {
    let mut table = CUSTOM_DISPLAYS.write().expect("custom display lock poisoned");
    // Drop previously generated datapack displays while keeping plugin custom displays.
    let plugin_ids: std::collections::HashSet<String> = recipes::custom_recipes()
        .into_iter()
        .map(|r| r.id().to_owned())
        .collect();
    table.retain(|d| plugin_ids.contains(&d.recipe_id));

    let mut next_id = (DISPLAYS.len() as i32)
        .max(
            table
                .iter()
                .map(|d| d.display.id + 1)
                .max()
                .unwrap_or(0),
        )
        .max(NEXT_CUSTOM_DISPLAY_ID.load(std::sync::atomic::Ordering::SeqCst));

    for r in recipes::datapack_recipes() {
        if r.is_special() {
            continue;
        }
        let category = book_category(&r, book_meta(r.id()).as_ref());
        let requirements = crafting_requirements(&r);
        for display in recipe_displays(&r) {
            table.push(ServerDisplayInfo {
                display: up::RecipeDisplayEntry {
                    id: next_id,
                    display,
                    group: None,
                    category,
                    crafting_requirements: requirements.clone(),
                },
                recipe_id: r.id().to_owned(),
            });
            next_id += 1;
        }
    }
    for r in cooking::datapack_recipes() {
        let category = cooking_category(r.kind, "");
        table.push(ServerDisplayInfo {
            display: up::RecipeDisplayEntry {
                id: next_id,
                display: cooking_display(&r),
                group: None,
                category,
                crafting_requirements: Some(vec![ingredient_holder_set(&r.input)]),
            },
            recipe_id: r.id.to_string(),
        });
        next_id += 1;
    }
    for r in stonecutting::datapack_recipes() {
        table.push(ServerDisplayInfo {
            display: up::RecipeDisplayEntry {
                id: next_id,
                display: stonecutter_display(&r),
                group: None,
                category: *category::STONECUTTER,
                crafting_requirements: Some(vec![ingredient_holder_set(&r.input)]),
            },
            recipe_id: r.id.to_string(),
        });
        next_id += 1;
    }
    NEXT_CUSTOM_DISPLAY_ID.fetch_max(next_id, std::sync::atomic::Ordering::SeqCst);
}

/// Vanilla display entries for `recipe_id` ignoring `is_vanilla_disabled`, so
/// callers disabling a vanilla recipe can capture the display ids to send in
/// `RecipeBookRemove` before hiding the recipe (`P2-16`).
pub fn displays_for_vanilla_unfiltered(recipe_id: &str) -> Vec<ServerDisplayInfo> {
    match DISPLAYS_BY_RECIPE.get(recipe_id) {
        Some(ids) => ids.iter().map(|id| DISPLAYS[*id as usize].clone()).collect(),
        None => Vec::new(),
    }
}

/// Make sure `recipe_id` (a plugin recipe) has display entries, and return
/// them.
pub fn custom_displays(recipe_id: &str) -> Vec<ServerDisplayInfo> {
    if let Some(existing) = custom_displays_read(recipe_id) {
        return existing;
    }
    let mut table = CUSTOM_DISPLAYS.write().expect("custom display lock poisoned");
    if table.iter().any(|d| d.recipe_id == recipe_id) {
        return table.iter().filter(|d| d.recipe_id == recipe_id).cloned().collect();
    }
    let Some(recipe) = recipes::custom_recipes().into_iter().find(|r| r.id() == recipe_id) else {
        return Vec::new();
    };
    let base = alloc_custom_display_id(&table);
    let category = book_category(&recipe, book_meta(recipe_id).as_ref());
    let requirements = crafting_requirements(&recipe);
    let mut next = base;
    for (idx, display) in recipe_displays(&recipe).into_iter().enumerate() {
        let id = if idx == 0 {
            next
        } else {
            next = alloc_custom_display_id(&table);
            next
        };
        table.push(ServerDisplayInfo {
            display: up::RecipeDisplayEntry {
                id,
                display,
                group: None,
                category,
                crafting_requirements: requirements.clone(),
            },
            recipe_id: recipe_id.to_owned(),
        });
    }
    table.iter().filter(|d| d.recipe_id == recipe_id).cloned().collect()
}

fn custom_displays_read(recipe_id: &str) -> Option<Vec<ServerDisplayInfo>> {
    let table = CUSTOM_DISPLAYS.read().expect("custom display lock poisoned");
    let mut found = table.iter().filter(|d| d.recipe_id == recipe_id).peekable();
    found.peek()?;
    Some(found.cloned().collect())
}

/// `RecipeManager.listDisplaysForRecipe`: the display entries of
/// one recipe (`ServerRecipeBook.DisplayResolver`). A vanilla recipe a
/// scenario removed at runtime has no display, so the initial recipe-book
/// send cannot hand the client a craft the server would refuse.
pub fn displays_for_recipe(recipe_id: &str) -> Vec<ServerDisplayInfo> {
    if let Some(custom) = custom_displays_read(recipe_id) {
        return custom;
    }
    if recipes::custom_recipes().iter().any(|r| r.id() == recipe_id) {
        return custom_displays(recipe_id);
    }
    if recipes::is_vanilla_disabled(recipe_id) {
        return Vec::new();
    }
    match DISPLAYS_BY_RECIPE.get(recipe_id) {
        Some(ids) => ids.iter().map(|id| DISPLAYS[*id as usize].clone()).collect(),
        None => Vec::new(),
    }
}

/// `RecipeManager.getRecipeFromDisplay`.
pub fn display_by_id(id: i32) -> Option<ServerDisplayInfo> {
    if id < 0 {
        return None;
    }
    let id = id as usize;
    if id < DISPLAYS.len() {
        return Some(DISPLAYS[id].clone());
    }
    let table = CUSTOM_DISPLAYS.read().expect("custom display lock poisoned");
    table
        .iter()
        .find(|d| d.display.id as usize == id)
        .cloned()
}

/// `RecipeManager.allDisplays` as a snapshot: the initial recipe-book send and
/// `/recipe give *` walk it.
pub fn all_displays() -> Vec<ServerDisplayInfo> {
    let mut out = DISPLAYS.clone();
    out.extend(CUSTOM_DISPLAYS.read().expect("custom display lock poisoned").iter().cloned());
    out
}

// ---------------------------------------------------------------------------
// Synchronized property sets + stonecutter entries
// ---------------------------------------------------------------------------

/// `RecipePropertySet` keys in `RecipeManager.RECIPE_PROPERTY_SETS` declaration
/// order.
pub const PROPERTY_SET_KEYS: [&str; 9] = [
    "smithing_addition",
    "smithing_base",
    "smithing_template",
    "furnace_input",
    "blast_furnace_input",
    "smoker_input",
    "campfire_input",
    "brewing_input",
    "brewing_reagent",
];

/// `getSynchronizedItemProperties`: key → item-id set.
static PROPERTY_SETS: LazyLock<Vec<(Identifier, up::RecipePropertySet)>> = LazyLock::new(|| {
    // `RecipeManager.RECIPE_PROPERTY_SETS`: index 0..2 smithing
    // addition/base/template, 3..6 the four single-input cooking sets, 7..8
    // the brewing input/reagent sets.
    let mut sets: [Vec<i32>; 9] = Default::default();
    for r in recipes::recipes() {
        match r {
            Recipe::SmithingTransform { template, base, addition, .. } => {
                if let Some(t) = template {
                    sets[2].extend(t.item_ids().into_iter().map(i32::from));
                }
                sets[1].extend(base.item_ids().into_iter().map(i32::from));
                if let Some(a) = addition {
                    sets[0].extend(a.item_ids().into_iter().map(i32::from));
                }
            }
            Recipe::SmithingTrim { template, base, addition, .. } => {
                sets[2].extend(template.item_ids().into_iter().map(i32::from));
                sets[1].extend(base.item_ids().into_iter().map(i32::from));
                sets[0].extend(addition.item_ids().into_iter().map(i32::from));
            }
            _ => {}
        }
    }
    for r in cooking::recipes() {
        let slot = match r.kind {
            CookingKind::Smelting => 3,
            CookingKind::Blasting => 4,
            CookingKind::Smoking => 5,
            CookingKind::Campfire => 6,
        };
        sets[slot].extend(r.input.item_ids().into_iter().map(i32::from));
    }
    // `BREWING_INPUTS`/`BREWING_REAGENTS`: the
    // union of every brewing recipe's input/reagent ingredient items. Only
    // the items matter (`RecipePropertySet.create` flat-maps
    // `Ingredient::items`), so the potion predicates the table carries are
    // irrelevant here.
    let brewing_text = crate::read_menu_asset("brewing.json")
        .unwrap_or_else(|e| panic!("failed to load brewing.json: {e}"));
    let brewing_rows: Vec<serde_json::Value> = serde_json::from_str(&brewing_text).expect("brewing.json");
    for v in &brewing_rows {
        if let Some(ing) = v.get("input").and_then(|p| p.get("item")).and_then(recipes::parse_ingredient) {
            sets[7].extend(ing.item_ids().into_iter().map(i32::from));
        }
        if let Some(ing) = v.get("reagent").and_then(|p| p.get("item")).and_then(recipes::parse_ingredient) {
            sets[8].extend(ing.item_ids().into_iter().map(i32::from));
        }
    }
    // `RecipePropertySet.create` collects into a `Set<Holder<Item>>`; the wire
    // order is the set's iteration order, which the client only indexes by
    // membership — keep it sorted so the packet is stable across runs.
    PROPERTY_SET_KEYS
        .iter()
        .zip(sets)
        .map(|(key, mut items)| {
            items.sort_unstable();
            items.dedup();
            (Identifier::vanilla(*key), up::RecipePropertySet { items })
        })
        .collect()
});

/// `getSynchronizedItemProperties`.
pub fn property_sets() -> &'static [(Identifier, up::RecipePropertySet)] {
    &PROPERTY_SETS
}

/// `RecipePropertySet.test(stack)` for one of the nine sets.
pub fn property_set_test(key: &str, item: Item) -> bool {
    PROPERTY_SETS
        .iter()
        .find(|(id, _)| id.path == key)
        .is_some_and(|(_, set)| set.items.binary_search(&(item.0 as i32)).is_ok())
}

/// `getSynchronizedStonecutterRecipes`: every stonecutter recipe
/// whose input and result are enabled (no feature flags in the port).
static STONECUTTER_ENTRIES: LazyLock<Vec<up::StonecutterEntry>> = LazyLock::new(|| {
    stonecutting::recipes()
        .iter()
        .map(|r| up::StonecutterEntry {
            input: ingredient_holder_set(&r.input),
            option_display: up::SlotDisplay::ItemStack(mc_protocol::item::ItemStackTemplate {
                item: r.result.item.0 as i32,
                count: r.result.count,
                patch: r.result.patch.clone(),
            }),
        })
        .collect()
});

/// `SelectableRecipe.SingleInputSet.entries`.
pub fn stonecutter_entries() -> &'static [up::StonecutterEntry] {
    &STONECUTTER_ENTRIES
}

/// The `ClientboundUpdateRecipesPacket` body, including any active datapack
/// smithing, cooking, and stonecutting recipes (and skipping masked vanilla
/// stonecutter entries).
pub fn update_recipes_packet() -> up::UpdateRecipes {
    let dp_craft = recipes::datapack_recipes();
    let dp_cook = cooking::datapack_recipes();
    let dp_cut = stonecutting::datapack_recipes();
    let dp_craft_refs: Vec<&Recipe> = dp_craft.iter().map(|r| r.as_ref()).collect();
    let dp_cook_refs: Vec<&cooking::CookingRecipe> = dp_cook.iter().map(|r| r.as_ref()).collect();
    let dp_cut_refs: Vec<&stonecutting::StonecuttingRecipe> = dp_cut.iter().map(|r| r.as_ref()).collect();
    let any_disabled = recipes::has_disabled_vanilla();
    build_update_recipes_packet(
        &dp_craft_refs,
        &dp_cook_refs,
        &dp_cut_refs,
        any_disabled,
        recipes::is_vanilla_disabled,
    )
}

fn build_update_recipes_packet(
    dp_craft: &[&Recipe],
    dp_cook: &[&cooking::CookingRecipe],
    dp_cut: &[&stonecutting::StonecuttingRecipe],
    any_disabled: bool,
    is_disabled: impl Fn(&str) -> bool,
) -> up::UpdateRecipes {
    if dp_craft.is_empty() && dp_cook.is_empty() && dp_cut.is_empty() && !any_disabled {
        return up::UpdateRecipes {
            item_sets: property_sets().to_vec(),
            stonecutter_recipes: stonecutter_entries().to_vec(),
        };
    }

    let mut item_sets = property_sets().to_vec();
    for r in dp_craft {
        match r {
            Recipe::SmithingTransform { template, base, addition, .. } => {
                if let Some(t) = template {
                    item_sets[2].1.items.extend(t.item_ids().into_iter().map(i32::from));
                }
                item_sets[1].1.items.extend(base.item_ids().into_iter().map(i32::from));
                if let Some(a) = addition {
                    item_sets[0].1.items.extend(a.item_ids().into_iter().map(i32::from));
                }
            }
            Recipe::SmithingTrim { template, base, addition, .. } => {
                item_sets[2].1.items.extend(template.item_ids().into_iter().map(i32::from));
                item_sets[1].1.items.extend(base.item_ids().into_iter().map(i32::from));
                item_sets[0].1.items.extend(addition.item_ids().into_iter().map(i32::from));
            }
            _ => {}
        }
    }
    for r in dp_cook {
        let slot = match r.kind {
            CookingKind::Smelting => 3,
            CookingKind::Blasting => 4,
            CookingKind::Smoking => 5,
            CookingKind::Campfire => 6,
        };
        item_sets[slot].1.items.extend(r.input.item_ids().into_iter().map(i32::from));
    }
    for (_, set) in &mut item_sets {
        set.items.sort_unstable();
        set.items.dedup();
    }

    let mut stonecutter_recipes: Vec<up::StonecutterEntry> = stonecutting::recipes()
        .iter()
        .filter(|r| !any_disabled || !is_disabled(&r.id))
        .map(|r| up::StonecutterEntry {
            input: ingredient_holder_set(&r.input),
            option_display: up::SlotDisplay::ItemStack(mc_protocol::item::ItemStackTemplate {
                item: r.result.item.0 as i32,
                count: r.result.count,
                patch: r.result.patch.clone(),
            }),
        })
        .collect();
    for r in dp_cut {
        stonecutter_recipes.push(up::StonecutterEntry {
            input: ingredient_holder_set(&r.input),
            option_display: up::SlotDisplay::ItemStack(mc_protocol::item::ItemStackTemplate {
                item: r.result.item.0 as i32,
                count: r.result.count,
                patch: r.result.patch.clone(),
            }),
        });
    }
    up::UpdateRecipes { item_sets, stonecutter_recipes }
}

/// Prewarm the tables (called from [`crate::prewarm`] on the boot thread).
pub fn prewarm() {
    let _ = &*META;
    let _ = &*MANAGER;
    let _ = &*DISPLAYS;
    let _ = &*DISPLAYS_BY_RECIPE;
    let _ = &*PROPERTY_SETS;
    let _ = &*STONECUTTER_ENTRIES;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_table_is_sorted_and_complete() {
        let table = manager_recipes();
        assert!(table.len() > 1400, "got {}", table.len());
        assert!(table.windows(2).all(|w| w[0].id < w[1].id), "ids are unique and sorted");
        assert!(table.iter().any(|m| m.id == "minecraft:crafting_table"));
        assert!(table.iter().any(|m| m.id == "minecraft:stonecutter" || m.table != TableRef::Crafting(usize::MAX)));
        // Every stonecutter recipe is in the table with the stonecutter kind.
        assert_eq!(
            table.iter().filter(|m| matches!(m.table, TableRef::Stonecutting(_))).count(),
            stonecutting::recipes().len()
        );
        assert_eq!(
            table.iter().filter(|m| matches!(m.table, TableRef::Cooking(_))).count(),
            cooking::recipes().len()
        );
    }

    #[test]
    fn displays_are_numbered_in_id_order() {
        let all = all_displays();
        for (i, d) in all.iter().enumerate() {
            assert_eq!(d.display.id, i as i32, "display ids are dense and in order");
            assert!(display_by_id(i as i32).is_some());
        }
        assert!(display_by_id(-1).is_none());
        assert!(display_by_id(all.len() as i32 + 1000).is_none());
        // crafting_table: shaped 2x2 of planks, and `show_notification=false` is
        // not a display property (it rides the add packet's notification flag).
        let table = displays_for_recipe("minecraft:crafting_table");
        assert_eq!(table.len(), 1);
        match &table[0].display.display {
            up::RecipeDisplay::ShapedCrafting { width, height, ingredients, .. } => {
                assert_eq!((*width, *height), (2, 2));
                assert_eq!(ingredients.len(), 4);
                // `#minecraft:planks` is a tag → TagSlotDisplay.
                assert!(matches!(ingredients[0], up::SlotDisplay::Tag(_)));
            }
            other => panic!("crafting_table display is shaped, got {other:?}"),
        }
        assert_eq!(table[0].recipe_id, "minecraft:crafting_table");
        // The book category is the `misc` one, and the group is absent.
        assert_eq!(table[0].display.category, *category::CRAFTING_MISC);
        assert_eq!(table[0].display.group, None);
        // `crafting_requirements` carries the present ingredient list.
        assert_eq!(table[0].display.crafting_requirements.as_ref().map(Vec::len), Some(4));
    }

    #[test]
    fn groups_are_assigned_on_first_sight() {
        // `boat` is the first group in id order? — assert the invariant rather
        // than the number: the same group string always maps to one id, ids
        // start at 0 and are dense.
        let all = all_displays();
        let mut seen: rustc_hash::FxHashMap<i32, String> = rustc_hash::FxHashMap::default();
        for d in &all {
            if let Some(g) = d.display.group {
                match seen.get(&g) {
                    Some(prev) => assert_eq!(
                        book_meta(&d.recipe_id).map(|m| m.group),
                        Some((*prev).to_owned()),
                        "{} group id {g} reused for another group",
                        d.recipe_id
                    ),
                    None => {
                        seen.insert(g, book_meta(&d.recipe_id).map_or_else(String::new, |m| m.group));
                    }
                }
            }
        }
        let mut ids: Vec<i32> = seen.keys().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids.first().copied(), Some(0), "group ids start at 0");
        assert!(ids.windows(2).all(|w| w[1] == w[0] + 1), "group ids are dense: {ids:?}");
        assert!(ids.len() > 50, "vanilla has many groups, got {}", ids.len());
    }

    #[test]
    fn property_sets_match_vanilla_membership() {
        // furnace_input carries every smelting ingredient; cobblestone smelts.
        assert!(property_set_test("furnace_input", Item::from_name("minecraft:cobblestone").unwrap()));
        assert!(property_set_test("blast_furnace_input", Item::from_name("minecraft:iron_ore").unwrap()));
        assert!(property_set_test("smoker_input", Item::from_name("minecraft:porkchop").unwrap()));
        assert!(property_set_test("campfire_input", Item::from_name("minecraft:porkchop").unwrap()));
        // A diamond is not a smelting input.
        assert!(!property_set_test("furnace_input", Item::from_name("minecraft:diamond").unwrap()));
        // Smithing sets: netherite upgrade template / diamond gear / netherite scrap.
        assert!(property_set_test(
            "smithing_template",
            Item::from_name("minecraft:netherite_upgrade_smithing_template").unwrap()
        ));
        assert!(property_set_test("smithing_base", Item::from_name("minecraft:diamond_axe").unwrap()));
        assert!(property_set_test("smithing_addition", Item::from_name("minecraft:netherite_ingot").unwrap()));
        // Brewing sets: every recipe input / reagent.
        assert!(property_set_test("brewing_input", Item::from_name("minecraft:potion").unwrap()));
        assert!(property_set_test("brewing_input", Item::from_name("minecraft:splash_potion").unwrap()));
        assert!(property_set_test("brewing_input", Item::from_name("minecraft:lingering_potion").unwrap()));
        assert!(property_set_test("brewing_reagent", Item::from_name("minecraft:nether_wart").unwrap()));
        assert!(property_set_test("brewing_reagent", Item::from_name("minecraft:blaze_powder").unwrap()));
        assert!(property_set_test("brewing_reagent", Item::from_name("minecraft:redstone").unwrap()));
        // A glass bottle is NOT in the set: `PotionIngredient.isPotionInput` also
        // accepts `#minecraft:brewing_potion_inputs`,
        // but that tag is not part of the property set.
        assert!(!property_set_test("brewing_input", Item::from_name("minecraft:glass_bottle").unwrap()));
        // All nine sets are sent, in declaration order.
        let keys: Vec<&str> = property_sets().iter().map(|(id, _)| id.path.as_str()).collect();
        assert_eq!(keys, PROPERTY_SET_KEYS);
    }

    #[test]
    fn stonecutter_entries_cover_the_table() {
        let entries = stonecutter_entries();
        assert_eq!(entries.len(), stonecutting::recipes().len());
        // Every entry's display is the recipe result.
        let first = &entries[0];
        match &first.option_display {
            up::SlotDisplay::ItemStack(t) => {
                assert_eq!(t.item, stonecutting::recipes()[0].result.item.0 as i32);
                assert_eq!(t.count, stonecutting::recipes()[0].result.count);
            }
            other => panic!("stonecutter option display is an item stack, got {other:?}"),
        }
        // The packet body carries both halves.
        let pkt = update_recipes_packet();
        assert_eq!(pkt.item_sets.len(), 9);
        assert_eq!(pkt.stonecutter_recipes.len(), entries.len());
        // Encoding is non-empty and starts with the 9-set count.
        let mut bytes = Vec::new();
        mc_protocol::Encode::encode(&pkt, &mut bytes);
        assert_eq!(bytes[0], 9);
    }

    #[test]
    fn cooking_and_smithing_displays() {
        let iron = displays_for_recipe("minecraft:iron_ingot_from_smelting_iron_ore");
        assert_eq!(iron.len(), 1);
        match &iron[0].display.display {
            up::RecipeDisplay::Furnace { duration, experience, crafting_station, fuel, .. } => {
                assert_eq!(*duration, 200);
                assert!((*experience - 0.7).abs() < 1e-6);
                assert!(matches!(**fuel, up::SlotDisplay::AnyFuel));
                let furnace_id = mc_data::item::Item::from_name("minecraft:furnace").unwrap().0 as i32;
                assert!(matches!(**crafting_station, up::SlotDisplay::Item(id) if id == furnace_id), "furnace icon");
            }
            other => panic!("smelting display is a furnace, got {other:?}"),
        }
        assert_eq!(iron[0].display.category, *category::FURNACE_MISC);
        // Netherite upgrade: smithing table icon + template/base/addition.
        let neth = displays_for_recipe("minecraft:netherite_axe_smithing");
        assert_eq!(neth.len(), 1);
        match &neth[0].display.display {
            up::RecipeDisplay::Smithing { crafting_station, .. } => {
                assert!(matches!(**crafting_station, up::SlotDisplay::Item(_)));
            }
            other => panic!("smithing display is smithing, got {other:?}"),
        }
        assert_eq!(neth[0].display.category, *category::SMITHING);
        // A trim recipe's result is the SmithingTrimDemo display.
        let trim = displays_for_recipe("minecraft:bolt_armor_trim_smithing_template_smithing_trim");
        assert_eq!(trim.len(), 1);
        match &trim[0].display.display {
            up::RecipeDisplay::Smithing { result, .. } => {
                assert!(matches!(**result, up::SlotDisplay::SmithingTrim { .. }));
            }
            other => panic!("trim display is smithing, got {other:?}"),
        }
        // Stonecutting: the display is the stonecutter station.
        let cut = displays_for_recipe("minecraft:andesite_slab_from_andesite_stonecutting");
        assert_eq!(cut.len(), 1);
        match &cut[0].display.display {
            up::RecipeDisplay::Stonecutter { result, .. } => match &**result {
                up::SlotDisplay::ItemStack(t) => assert_eq!(t.count, 2),
                other => panic!("stonecutter result is an item stack, got {other:?}"),
            },
            other => panic!("stonecutting display, got {other:?}"),
        }
        assert_eq!(cut[0].display.category, *category::STONECUTTER);
    }

    #[test]
    fn placement_infos() {
        // Shaped: the 2x2 crafting table pattern has no empty cells.
        let table = recipe_by_id("minecraft:crafting_table").unwrap();
        let info = placement_info(&table).expect("placeable");
        assert_eq!(info.slots_to_ingredient_index, vec![0, 1, 2, 3]);
        assert_eq!(info.ingredients.len(), 4);
        // Shaped with holes: the boat pattern `# #` / `###` keeps a -1 slot.
        let boat = recipe_by_id("minecraft:acacia_boat").unwrap();
        let info = placement_info(&boat).unwrap();
        assert_eq!(info.slots_to_ingredient_index, vec![0, -1, 1, 2, 3, 4]);
        assert_eq!(info.ingredients.len(), 5);
        // Special recipes are not placeable.
        let repair = recipe_by_id("minecraft:repair_item").unwrap();
        assert!(placement_info(&repair).is_none());
        // Transmute: input + max material copies (default 1 → 2 slots).
        let bundle = recipe_by_id("minecraft:black_bundle").unwrap();
        let info = placement_info(&bundle).unwrap();
        assert_eq!(info.slots_to_ingredient_index, vec![0, 1]);
        // Imbue: the source sits in the centre of a 3x3 placement.
        let arrow = recipe_by_id("minecraft:tipped_arrow").unwrap();
        let info = placement_info(&arrow).unwrap();
        assert_eq!(info.slots_to_ingredient_index.len(), 9);
        assert_eq!(info.slots_to_ingredient_index[4], 4, "centre slot is the source");
    }

    /// 26.3 `Ingredient.display()` is `new SlotDisplay.TagSlotDisplay(this.values)`
    /// a tag ingredient stays a *named* holder set, and a direct item list
    /// becomes a *direct* holder set of item entry ids. The 26.2
    /// `Composite`-of-`displayForSingleItem` shape and the `WithRemainder`
    /// wrapper are gone — `displayForSingleItem` still exists in 26.3
    ///  but has no caller.
    #[test]
    fn ingredient_displays_are_holder_set_tags() {
        // A direct item list becomes a direct HolderSet, ids verbatim.
        let ing = Ingredient::Items(vec![
            Item::from_name("minecraft:water_bucket").unwrap(),
            Item::from_name("minecraft:stick").unwrap(),
        ]);
        match ingredient_display(&ing) {
            up::SlotDisplay::Tag(mc_protocol::item::HolderSet::Direct(ids)) => {
                assert_eq!(
                    ids,
                    vec![
                        Item::from_name("minecraft:water_bucket").unwrap().0 as i32,
                        Item::from_name("minecraft:stick").unwrap().0 as i32,
                    ]
                );
            }
            other => panic!("items form a direct holder set, got {other:?}"),
        }
        // No remainder wrapper is produced any more, even for a water bucket.
        assert!(matches!(ingredient_display(&Ingredient::Items(vec![
            Item::from_name("minecraft:water_bucket").unwrap()
        ])), up::SlotDisplay::Tag(_)));
        // Tags stay named holder sets.
        let tag = Ingredient::Tag("minecraft:planks".into());
        match ingredient_display(&tag) {
            up::SlotDisplay::Tag(mc_protocol::item::HolderSet::NamedTag(id)) => assert_eq!(id.path, "planks"),
            other => panic!("tags form a named holder set, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod dye_display_tests {
    use super::*;

    #[test]
    fn the_dye_recipe_is_placeable_and_displays_a_dyed_demo() {
        let recipe = recipe_by_id("minecraft:leather_helmet_dyed").expect("dye recipe");
        let info = placement_info(&recipe).expect("crafting_dye is placeable");
        assert_eq!(info.ingredients.len(), 2, "target + dye");
        let shown = displays_for_recipe("minecraft:leather_helmet_dyed");
        assert_eq!(shown.len(), 1);
        match &shown[0].display.display {
            up::RecipeDisplay::ShapelessCrafting { ingredients, result, .. } => {
                assert_eq!(ingredients.len(), 2);
                assert!(matches!(ingredients[1], up::SlotDisplay::OnlyWithComponent { .. }));
                assert!(matches!(**result, up::SlotDisplay::Dyed { .. }));
            }
            other => panic!("expected a shapeless display, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod special_recipe_tests {
    use super::*;

    #[test]
    fn shield_decoration_is_special_so_it_is_neither_placed_nor_listed() {
        let recipe = recipe_by_id("minecraft:shield_decoration").expect("shield decoration");
        assert!(recipe.is_special());
        assert!(placement_info(&recipe).is_none(), "a CustomRecipe has no placement");
        assert!(displays_for_recipe("minecraft:shield_decoration").is_empty());
        // The dye recipe is placeable, so it is not special.
        assert!(!recipe_by_id("minecraft:leather_helmet_dyed").expect("dye recipe").is_special());
    }

    #[test]
    fn learnable_recipes_are_the_manager_table_minus_the_special_ones() {
        // `RecipeManager.learnableRecipes`: `!isSpecial()`.
        let ids: Vec<&str> = learnable_recipes().map(|m| m.id).collect();
        assert!(ids.contains(&"minecraft:crafting_table"));
        assert!(ids.contains(&"minecraft:leather_helmet_dyed"));
        assert!(!ids.contains(&"minecraft:shield_decoration"));
        assert!(ids.len() < manager_recipes().len(), "the special recipes are dropped");
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "the manager order is kept");
    }
}

#[cfg(test)]
mod custom_family_tests {
    use super::*;

    #[test]
    fn the_custom_crafting_recipes_are_never_placed_or_listed() {
        for id in [
            "minecraft:shield_decoration",
            "minecraft:red_banner_duplicate",
            "minecraft:book_cloning",
            "minecraft:decorated_pot",
            "minecraft:firework_rocket",
            "minecraft:firework_star",
            "minecraft:firework_star_fade",
            "minecraft:map_extending",
        ] {
            let recipe = recipe_by_id(id).unwrap_or_else(|| panic!("{id} is in the table"));
            assert!(recipe.is_special(), "{id} is a CustomRecipe");
            assert!(placement_info(&recipe).is_none(), "{id} has no placement");
            assert!(displays_for_recipe(id).is_empty(), "{id} is not listed");
        }
    }

    #[test]
    fn update_recipes_packet_includes_datapack_entries_and_respects_filter() {
        let echo = Item::from_name("minecraft:echo_shard").unwrap();
        let amethyst = Item::from_name("minecraft:amethyst_shard").unwrap();
        let diamond = Item::from_name("minecraft:diamond").unwrap();
        let wooden_sword = Item::from_name("minecraft:wooden_sword").unwrap();
        let iron_sword = Item::from_name("minecraft:iron_sword").unwrap();
        let paper = Item::from_name("minecraft:paper").unwrap();

        let smelt = cooking::CookingRecipe {
            id: std::borrow::Cow::Borrowed("test:smelt_echo"),
            kind: CookingKind::Smelting,
            input: Ingredient::Items(vec![echo]),
            result: recipes::ResultSpec { item: diamond, count: 1, patch: Default::default() },
            cooking_time: 200,
            experience: 0.0,
        };
        let cut = stonecutting::StonecuttingRecipe {
            id: std::borrow::Cow::Borrowed("test:cut_echo"),
            input: Ingredient::Items(vec![echo]),
            result: recipes::ResultSpec { item: amethyst, count: 2, patch: Default::default() },
        };
        let smith = Recipe::SmithingTransform {
            id: "test:smith_echo".into(),
            template: Some(Ingredient::Items(vec![paper])),
            base: Ingredient::Items(vec![wooden_sword]),
            addition: Some(Ingredient::Items(vec![echo])),
            result: recipes::ResultSpec { item: iron_sword, count: 1, patch: Default::default() },
        };

        let pkt = build_update_recipes_packet(
            &[&smith],
            &[&smelt],
            &[&cut],
            true,
            |id| id == "minecraft:andesite_slab_from_andesite_stonecutting",
        );
        let echo_id = echo.0 as i32;
        let amethyst_id = amethyst.0 as i32;
        assert!(pkt.item_sets[0].1.items.contains(&echo_id), "smithing_addition must include datapack item");
        assert!(pkt.item_sets[3].1.items.contains(&echo_id), "furnace_input must include datapack item");
        assert!(
            pkt.stonecutter_recipes.iter().any(|e| matches!(
                &e.option_display,
                up::SlotDisplay::ItemStack(t) if t.item == amethyst_id && t.count == 2
            )),
            "stonecutter entries must include datapack recipe"
        );
        assert_eq!(
            pkt.stonecutter_recipes.len(),
            stonecutting::recipes().len(),
            "one filtered vanilla stonecutter entry replaced by one datapack entry"
        );
    }
}
