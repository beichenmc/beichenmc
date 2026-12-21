//! Vanilla recipe parsing + matching (26.1 data-driven recipes).
//!
//! Recipes are embedded from `assets/recipes.json` — the filtered subset of
//!  (shaped, shapeless,
//! transmute, smithing transform/trim, repairitem), sorted by recipe id
//! which is the registry order vanilla's `RecipeMap.create` walks
//! datapack elements register in `Identifier`
//! order, path then namespace. `getRecipeFor` iterates that order and takes
//! the first match (calls `RecipeMap.getRecipesFor(...).findFirst()`).
//!
//! Vanilla anchors: `ShapedRecipe`/`ShapedRecipePattern`,
//! `ShapelessRecipe` (+ `StackedItemContents.canCraft` slot bipartite
//! matching — `accountStack(item,1)` means each grid slot counts once),
//! `TransmuteRecipe`, `SmithingTransformRecipe`, `SmithingTrimRecipe`,
//! `ArmorDyeRecipe`/`crafting_special_repairitem` (RepairItemRecipe).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

use mc_data::item::Item;
use mc_protocol::item::{DataComponent, ItemStack, WrittenBookContent};

use crate::click::MapSource;

/// Handle to either a static vanilla recipe row or an `Arc`-backed datapack
/// recipe row dropped cleanly on the next `/reload` (zero leak, zero vanilla clone).
#[derive(Debug)]
pub enum TableEntry<T: 'static> {
    Static(&'static T),
    Dynamic(Arc<T>),
}

impl<T: 'static> Clone for TableEntry<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Static(r) => Self::Static(r),
            Self::Dynamic(a) => Self::Dynamic(Arc::clone(a)),
        }
    }
}

impl<T: 'static> std::ops::Deref for TableEntry<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        match self {
            Self::Static(r) => r,
            Self::Dynamic(a) => a,
        }
    }
}

/// An `Ingredient` — a holder-set of items. `Item(item)` for `"id"`,
/// `Tag(name)` for `"#tag"`, `AnyOf` for `[..]` lists
/// (`Ingredient.CODEC` = nonEmptyHolderSet).
#[derive(Clone, Debug)]
pub enum Ingredient {
    Items(Vec<Item>),
    /// `minecraft:…` tag name.
    Tag(String),
}

impl Ingredient {
    /// `Ingredient.test(stack)` — `stack.is(holderSet)`.
    pub fn test(&self, stack: &ItemStack) -> bool {
        if stack.is_empty() {
            return false;
        }
        match self {
            Ingredient::Items(items) => items.iter().any(|i| *i == stack.item),
            Ingredient::Tag(tag) => mc_data::tags::item_contains(tag, stack.item.0),
        }
    }

    /// All item ids this ingredient admits (for the synchronized
    /// `RecipePropertySet`s).
    pub fn item_ids(&self) -> Vec<u16> {
        match self {
            Ingredient::Items(v) => v.iter().map(|i| i.0).collect(),
            Ingredient::Tag(t) => mc_data::tags::get("minecraft:item", t)
                .map(|ids| ids.iter().map(|i| *i as u16).collect())
                .unwrap_or_default(),
        }
    }
}

/// `ItemStackTemplate` parsed from a recipe `result` object.
#[derive(Clone, Debug)]
pub struct ResultSpec {
    pub item: Item,
    pub count: i32,
    /// `components` patch entries we can encode; unsupported entries are
    /// dropped.
    pub patch: mc_protocol::item::DataComponentPatch,
}

fn overlay_patch(
    base: &mc_protocol::item::DataComponentPatch,
    extra: &mc_protocol::item::DataComponentPatch,
) -> mc_protocol::item::DataComponentPatch {
    let mut patch = base.clone();
    for &id in extra.removed() {
        patch.added_mut().retain(|(i, _)| *i != id);
        if !patch.removed().contains(&id) {
            patch.removed_mut().push(id);
        }
    }
    for (id, value) in extra.added() {
        patch.removed_mut().retain(|i| *i != *id);
        match patch.added_mut().iter_mut().find(|(i, _)| *i == *id) {
            Some((_, v)) => *v = value.clone(),
            None => patch.added_mut().push((*id, value.clone())),
        }
    }
    patch
}

impl ResultSpec {
    /// `ItemStackTemplate.create()` — result item + count + patch.
    pub fn create(&self) -> ItemStack {
        ItemStack {
            item: self.item,
            count: self.count,
            patch: self.patch.clone(),
        }
    }

    /// `ItemStackTemplate.apply(count, input.getComponentsPatch())` —
    /// result item, count param, the INPUT's patch with this template's own
    /// added/removed components overlaid on top (smithing and the other
    /// non-transmute kinds).
    pub fn with_input_patch(&self, count: i32, input: &ItemStack) -> ItemStack {
        ItemStack {
            item: self.item,
            count,
            patch: overlay_patch(&input.patch, &self.patch),
        }
    }
}

/// `TransmuteResult`: the
/// result of `crafting_transmute` and `crafting_special_mapextending`. Its item is
/// optional; `KEEP_INPUT_ITEM` keeps the input's own item.
#[derive(Clone, Debug)]
pub struct TransmuteResult {
    /// `Optional<Holder<Item>> item`; `None` keeps the input's item.
    pub item: Option<Item>,
    /// `int count`, default 1.
    pub count: i32,
    /// `DataComponentPatch components`. The assembled result overlays it on the
    /// input's patch (`with_input_patch`).
    pub patch: mc_protocol::item::DataComponentPatch,
}

impl TransmuteResult {
    /// `TransmuteRecipe.createWithOriginalComponents(target, input, extra)`
    /// `target.apply(count, input.getComponentsPatch())`.
    /// The item is the result's, or the input's when absent (`resolve`).
    ///
    /// `ItemStackTemplate.apply(count, additionalPatch)`
    /// builds the stack from `additionalPatch` (the input's patch), then applies the template's
    /// own components on top: added entries replace, removed entries drop.
    pub fn with_input_patch(&self, count: i32, input: &ItemStack) -> ItemStack {
        ItemStack {
            item: self.item.unwrap_or(input.item),
            count,
            patch: overlay_patch(&input.patch, &self.patch),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Recipe {
    /// `ShapedRecipe` — pattern (already shrunk) + ingredients row-major.
    Shaped {
        id: String,
        width: usize,
        height: usize,
        /// `Option<Ingredient>` per pattern cell.
        ingredients: Vec<Option<Ingredient>>,
        /// Non-empty pattern cells (`ingredientCount`).
        ingredient_count: usize,
        /// `Util.isSymmetrical` — when true, the pattern matches mirrored
        /// anyway; when false vanilla tries unmirrored first, then mirrored.
        symmetrical: bool,
        result: ResultSpec,
    },
    /// `ShapelessRecipe`.
    Shapeless {
        id: String,
        ingredients: Vec<Ingredient>,
        result: ResultSpec,
    },
    /// `TransmuteRecipe` (crafting_transmute — e.g. dyed bundles, shulkers).
    Transmute {
        id: String,
        input: Ingredient,
        material: Ingredient,
        /// `material_count` bounds `[min,max]` (`Ints` min/max, defaults 1..1).
        material_min: i32,
        material_max: i32,
        add_material_count: bool,
        result: TransmuteResult,
    },
    /// `SmithingTransformRecipe` (netherite upgrades, custom armor trims…).
    SmithingTransform {
        id: String,
        template: Option<Ingredient>,
        base: Ingredient,
        addition: Option<Ingredient>,
        result: ResultSpec,
    },
    /// `SmithingTrimRecipe`.
    SmithingTrim {
        id: String,
        template: Ingredient,
        base: Ingredient,
        addition: Ingredient,
        /// `minecraft:trim_pattern` registry name.
        pattern: String,
    },
    /// `RepairItemRecipe` (`crafting_special_repairitem`) — combine two
    /// damaged copies of the same damageable item.
    Repair { id: String },
    /// `ImbueRecipe` (`crafting_imbue` — the tipped-arrow recipe):
    /// a full 3×3 grid of `material` with one `source` in the
    /// centre; the result copies the source's `potion_contents`.
    Imbue {
        id: String,
        source: Ingredient,
        material: Ingredient,
        result: ResultSpec,
    },
    /// `DyeRecipe` (`crafting_dye`): one `target` (a leather, wolf or horse
    /// armour piece) and one or more dyes. The result takes the target's
    /// components and its `dyed_color` is re-blended with the dyes. Placeable,
    /// unlike the special recipes above (`DyeRecipe.createPlacementInfo`).
    Dye {
        id: String,
        target: Ingredient,
        dye: Ingredient,
        result: ResultSpec,
    },
    /// `ShieldDecorationRecipe` (`crafting_special_shielddecoration`): a banner
    /// (`#minecraft:banners`) and a plain shield. The result is the shield with
    /// the banner's patterns and base colour. A `CustomRecipe`, so it is never
    /// placed or listed in the recipe book.
    ShieldDecoration {
        id: String,
        banner: Ingredient,
        target: Ingredient,
        result: ResultSpec,
    },
    /// `BannerDuplicateRecipe` (`crafting_special_bannerduplicate`): a patterned
    /// banner and a plain banner of one colour. The result is a copy of the
    /// patterned banner; the patterned one stays in the grid. A `CustomRecipe`.
    BannerDuplicate {
        id: String,
        banner: Ingredient,
        result: ResultSpec,
    },
    /// `BookCloningRecipe` (`crafting_special_bookcloning`): one written book in
    /// `allowed_generations` (0-1 by default) and one or more materials. The result
    /// is the book's components one generation on, once per material; the book stays
    /// in the grid. A `CustomRecipe`.
    BookCloning {
        id: String,
        source: Ingredient,
        material: Ingredient,
        allowed_generations: std::ops::RangeInclusive<i32>,
        result: ResultSpec,
    },
    /// `DecoratedPotRecipe` (`crafting_decorated_pot`): a full 3x3 crafting grid with
    /// one decorated-pot ingredient in each of the back, left, right and front slots.
    /// The result carries those four items as `pot_decorations`. A `CustomRecipe`.
    DecoratedPot {
        id: String,
        back: Ingredient,
        left: Ingredient,
        right: Ingredient,
        front: Ingredient,
        result: ResultSpec,
    },
    /// `FireworkRocketRecipe` (`crafting_special_firework_rocket`): one paper shell, one to
    /// three gunpowder (the flight duration) and any firework stars (their explosions).
    FireworkRocket {
        id: String,
        shell: Ingredient,
        fuel: Ingredient,
        star: Ingredient,
        result: ResultSpec,
    },
    /// `FireworkStarRecipe` (`crafting_special_firework_star`): dyes for the colours, one
    /// shape (`shapes`), optional trail and twinkle, and gunpowder.
    FireworkStar {
        id: String,
        shapes: Vec<(i32, Ingredient)>,
        trail: Ingredient,
        twinkle: Ingredient,
        fuel: Ingredient,
        dye: Ingredient,
        result: ResultSpec,
    },
    /// `FireworkStarFadeRecipe` (`crafting_special_firework_star_fade`): dyes that become
    /// the fade colours of one firework star. Both are special (`CustomRecipe`).
    FireworkStarFade {
        id: String,
        dye: Ingredient,
        target: Ingredient,
        result: ResultSpec,
    },
    /// `MapExtendingRecipe` (`crafting_special_mapextending`): a filled map in the centre
    /// of eight paper. The result is the map, post-processed to scale up. A `CustomRecipe`.
    MapExtending {
        id: String,
        map: Ingredient,
        material: Ingredient,
        result: TransmuteResult,
    },
}

impl Recipe {
    pub fn id(&self) -> &str {
        match self {
            Recipe::Shaped { id, .. }
            | Recipe::Shapeless { id, .. }
            | Recipe::Transmute { id, .. }
            | Recipe::SmithingTransform { id, .. }
            | Recipe::SmithingTrim { id, .. }
            | Recipe::Repair { id }
            | Recipe::Imbue { id, .. }
            | Recipe::Dye { id, .. }
            | Recipe::ShieldDecoration { id, .. }
            | Recipe::BannerDuplicate { id, .. }
            | Recipe::BookCloning { id, .. }
            | Recipe::DecoratedPot { id, .. }
            | Recipe::FireworkRocket { id, .. }
            | Recipe::FireworkStar { id, .. }
            | Recipe::FireworkStarFade { id, .. }
            | Recipe::MapExtending { id, .. } => id,
        }
    }

    /// `Recipe.isSpecial()`: a `CustomRecipe` subclass, never placed in the
    /// recipe book or sent to the client. `DyeRecipe` is not special.
    pub fn is_special(&self) -> bool {
        matches!(
            self,
            Recipe::Repair { .. }
                | Recipe::ShieldDecoration { .. }
                | Recipe::BannerDuplicate { .. }
                | Recipe::BookCloning { .. }
                | Recipe::DecoratedPot { .. }
                | Recipe::FireworkRocket { .. }
                | Recipe::FireworkStar { .. }
                | Recipe::FireworkStarFade { .. }
                | Recipe::MapExtending { .. }
        )
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

pub(crate) fn parse_ingredient(v: &serde_json::Value) -> Option<Ingredient> {
    match v {
        serde_json::Value::String(s) => {
            if let Some(tag) = s.strip_prefix('#') {
                Some(Ingredient::Tag(tag.to_string()))
            } else {
                let name = if s.contains(':') { s.clone() } else { format!("minecraft:{s}") };
                Item::from_name(&name).map(|i| Ingredient::Items(vec![i]))
            }
        }
        serde_json::Value::Array(arr) => {
            let mut items = Vec::new();
            for e in arr {
                if let serde_json::Value::String(s) = e {
                    let name = if s.contains(':') { s.clone() } else { format!("minecraft:{s}") };
                    if let Some(i) = Item::from_name(&name) {
                        items.push(i);
                    }
                }
            }
            if items.is_empty() { None } else { Some(Ingredient::Items(items)) }
        }
        // 26.1 also emits `{"item": "..."}`-style objects nowhere in vanilla
        // data, but be permissive for tagged objects.
        serde_json::Value::Object(o) => o
            .get("item")
            .or_else(|| o.get("tag"))
            .and_then(|v| v.as_str())
            .and_then(|s| parse_ingredient(&serde_json::Value::String(s.to_string()))),
        _ => None,
    }
}

/// `Item.getCraftingRemainder`:
/// an item property, NOT a data component. The five registered templates are
/// `Items`; each has
/// count one and an empty component patch.
pub fn crafting_remainder(item: Item) -> Option<ResultSpec> {
    let name = match item.name() {
        "minecraft:water_bucket" | "minecraft:lava_bucket" | "minecraft:milk_bucket" => "minecraft:bucket",
        "minecraft:dragon_breath" | "minecraft:honey_bottle" => "minecraft:glass_bottle",
        _ => return None,
    };
    Some(ResultSpec { item: Item::from_name(name)?, count: 1, patch: Default::default() })
}

pub(crate) fn parse_result(v: &serde_json::Value) -> Option<ResultSpec> {
    // `ItemStackTemplate.CODEC`: `{id, count?, components?}`.
    let obj = v.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let item = Item::from_name(id)?;
    let count = obj.get("count").and_then(|c| c.as_i64()).unwrap_or(1) as i32;
    Some(ResultSpec { item, count, patch: parse_components(obj.get("components")) })
}

/// `TransmuteResult.CODEC`: the `MAP_CODEC` object
/// `{id?, count?, components?}`, or a bare item id (the `Item.CODEC`
/// alternative: count 1, no components). An absent `id` is `KEEP_INPUT_ITEM`
/// which keeps the input's item.
pub(crate) fn parse_transmute_result(v: &serde_json::Value) -> Option<TransmuteResult> {
    if let Some(name) = v.as_str() {
        let item = Item::from_name(name)?;
        return Some(TransmuteResult { item: Some(item), count: 1, patch: Default::default() });
    }
    let obj = v.as_object()?;
    let item = match obj.get("id") {
        Some(id) => Some(Item::from_name(id.as_str()?)?),
        None => None,
    };
    let count = obj.get("count").and_then(|c| c.as_i64()).unwrap_or(1) as i32;
    Some(TransmuteResult { item, count, patch: parse_components(obj.get("components")) })
}

/// `DataComponentPatch` from a recipe's `components` object; unsupported entries are dropped.
fn parse_components(v: Option<&serde_json::Value>) -> mc_protocol::item::DataComponentPatch {
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    if let Some(serde_json::Value::Object(comps)) = v {
        for (name, val) in comps {
            if let Some(removed) = name.strip_prefix('!') {
                let full = if removed.contains(':') {
                    removed.to_string()
                } else {
                    format!("minecraft:{removed}")
                };
                if !patch.remove_named(&full) {
                    tracing::warn!("recipes: unknown removed component `{name}` skipped");
                }
                continue;
            }
            if let Some(dc) = component_from_json(name, val) {
                patch.set_named(name, dc);
            } else {
                tracing::warn!("recipes: unsupported result component `{name}` skipped");
            }
        }
    }
    patch
}

/// Decode a JSON `components` entry using the persistent item-component codec
/// (`beichen_world::item_components::component_from_nbt`), matching the shape
/// saved on disk and produced by loot/commands. Returns `None` = skip.
fn component_from_json(name: &str, val: &serde_json::Value) -> Option<mc_protocol::item::DataComponent> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    let tag = mc_nbt::json_to_nbt(val);
    beichen_world::item_components::component_from_nbt(short, &tag)
}

fn parse_recipe(v: &serde_json::Value) -> Option<Recipe> {
    let id: String = v.get("_id")?.as_str()?.to_string();
    let ty = v.get("type")?.as_str()?;
    match ty {
        "minecraft:crafting_shaped" => {
            let pattern: Vec<String> = v
                .get("pattern")?
                .as_array()?
                .iter()
                .filter_map(|r| r.as_str().map(str::to_string))
                .collect();
            let key = v.get("key")?.as_object()?;
            // `ShapedRecipePattern.unpack` + `shrink`.
            let (pattern, _left, _top) = shrink_pattern(&pattern);
            let height = pattern.len();
            let width = pattern.first().map(|r| r.chars().count()).unwrap_or(0);
            if width == 0 || height == 0 || width > 3 || height > 3 {
                return None;
            }
            let mut ingredients = Vec::with_capacity(width * height);
            let mut count = 0;
            for row in &pattern {
                let chars: Vec<char> = row.chars().collect();
                for x in 0..width {
                    let c = chars[x];
                    if c == ' ' {
                        ingredients.push(None);
                    } else {
                        let ing = key
                            .get(&c.to_string())
                            .and_then(parse_ingredient)?;
                        ingredients.push(Some(ing));
                        count += 1;
                    }
                }
            }
            let symmetrical = is_symmetrical(width, height, &ingredients);
            Some(Recipe::Shaped {
                id,
                width,
                height,
                ingredient_count: count,
                ingredients,
                symmetrical,
                result: parse_result(v.get("result")?)?,
            })
        }
        "minecraft:crafting_shapeless" => {
            let ingredients = v
                .get("ingredients")?
                .as_array()?
                .iter()
                .map(parse_ingredient)
                .collect::<Option<Vec<_>>>()?;
            Some(Recipe::Shapeless {
                id,
                ingredients,
                result: parse_result(v.get("result")?)?,
            })
        }
        "minecraft:crafting_transmute" => {
            // `TransmuteRecipe.minMaterialCount`/`maxMaterialCount`: an object's
            // missing `min` is 1 and missing `max` is 8. An absent field is
            // `DEFAULT_MATERIAL_COUNT = Ints.exactly(1)`, which the `_` arm keeps.
            let (material_min, material_max) = match v.get("material_count") {
                Some(serde_json::Value::Object(o)) => (
                    o.get("min").and_then(|v| v.as_i64()).unwrap_or(1) as i32,
                    o.get("max").and_then(|v| v.as_i64()).unwrap_or(8) as i32,
                ),
                Some(serde_json::Value::Number(n)) => (n.as_i64()? as i32, n.as_i64()? as i32),
                _ => (1, 1),
            };
            Some(Recipe::Transmute {
                id,
                input: parse_ingredient(v.get("input")?)?,
                material: parse_ingredient(v.get("material")?)?,
                material_min,
                material_max,
                add_material_count: v
                    .get("add_material_count_to_result")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                result: parse_transmute_result(v.get("result")?)?,
            })
        }
        "minecraft:smithing_transform" => Some(Recipe::SmithingTransform {
            id,
            template: v.get("template").and_then(parse_ingredient),
            base: parse_ingredient(v.get("base")?)?,
            addition: v.get("addition").and_then(parse_ingredient),
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:smithing_trim" => Some(Recipe::SmithingTrim {
            id,
            template: parse_ingredient(v.get("template")?)?,
            base: parse_ingredient(v.get("base")?)?,
            addition: parse_ingredient(v.get("addition")?)?,
            pattern: v.get("pattern")?.as_str()?.to_string(),
        }),
        "minecraft:crafting_special_repairitem" => Some(Recipe::Repair { id }),
        "minecraft:crafting_imbue" => {
            // `ImbueRecipe.MAP_CODEC` — `source`, `material`,
            // `result`.
            Some(Recipe::Imbue {
                id,
                source: parse_ingredient(v.get("source")?)?,
                material: parse_ingredient(v.get("material")?)?,
                result: parse_result(v.get("result")?)?,
            })
        }
        "minecraft:crafting_dye" => Some(Recipe::Dye {
            id,
            target: parse_ingredient(v.get("target")?)?,
            dye: parse_ingredient(v.get("dye")?)?,
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:crafting_special_shielddecoration" => Some(Recipe::ShieldDecoration {
            id,
            banner: parse_ingredient(v.get("banner")?)?,
            target: parse_ingredient(v.get("target")?)?,
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:crafting_special_bannerduplicate" => Some(Recipe::BannerDuplicate {
            id,
            banner: parse_ingredient(v.get("banner")?)?,
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:crafting_special_bookcloning" => Some(Recipe::BookCloning {
            id,
            source: parse_ingredient(v.get("source")?)?,
            material: parse_ingredient(v.get("material")?)?,
            allowed_generations: parse_generations(v.get("allowed_generations"))?,
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:crafting_decorated_pot" => Some(Recipe::DecoratedPot {
            id,
            back: parse_ingredient(v.get("back")?)?,
            left: parse_ingredient(v.get("left")?)?,
            right: parse_ingredient(v.get("right")?)?,
            front: parse_ingredient(v.get("front")?)?,
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:crafting_special_firework_rocket" => Some(Recipe::FireworkRocket {
            id,
            shell: parse_ingredient(v.get("shell")?)?,
            fuel: parse_ingredient(v.get("fuel")?)?,
            star: parse_ingredient(v.get("star")?)?,
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:crafting_special_firework_star" => {
            // `shapes` maps each `FireworkExplosion.Shape` name to its ingredient.
            let shapes = v
                .get("shapes")?
                .as_object()?
                .iter()
                .map(|(name, ing)| Some((firework_shape_id(name)?, parse_ingredient(ing)?)))
                .collect::<Option<Vec<_>>>()?;
            Some(Recipe::FireworkStar {
                id,
                shapes,
                trail: parse_ingredient(v.get("trail")?)?,
                twinkle: parse_ingredient(v.get("twinkle")?)?,
                fuel: parse_ingredient(v.get("fuel")?)?,
                dye: parse_ingredient(v.get("dye")?)?,
                result: parse_result(v.get("result")?)?,
            })
        }
        "minecraft:crafting_special_firework_star_fade" => Some(Recipe::FireworkStarFade {
            id,
            dye: parse_ingredient(v.get("dye")?)?,
            target: parse_ingredient(v.get("target")?)?,
            result: parse_result(v.get("result")?)?,
        }),
        "minecraft:crafting_special_mapextending" => Some(Recipe::MapExtending {
            id,
            map: parse_ingredient(v.get("map")?)?,
            material: parse_ingredient(v.get("material")?)?,
            result: parse_transmute_result(v.get("result")?)?,
        }),
        _ => None,
    }
}

/// `BookCloningRecipe.allowedGenerations`: `DEFAULT_BOOK_GENERATION_RANGES`
/// (`between(0, 1)`) when absent; otherwise a `MinMaxBounds.Ints` value, either an
/// exact number or an object whose `min` and `max` are each optional.
fn parse_generations(v: Option<&serde_json::Value>) -> Option<std::ops::RangeInclusive<i32>> {
    let Some(v) = v else { return Some(0..=1) };
    if let Some(n) = v.as_i64() {
        let n = n as i32;
        return Some(n..=n);
    }
    if !v.is_object() {
        return None;
    }
    let min = v.get("min").and_then(|x| x.as_i64()).map_or(i32::MIN, |x| x as i32);
    let max = v.get("max").and_then(|x| x.as_i64()).map_or(i32::MAX, |x| x as i32);
    Some(min..=max)
}

/// `ShapedRecipePattern.shrink`: trim
/// empty rows/columns. Returns (pattern rows, left, top).
fn shrink_pattern(pattern: &[String]) -> (Vec<String>, usize, usize) {
    let mut left = usize::MAX;
    let mut right = 0usize;
    let mut top = 0usize;
    let mut bottom = 0usize;
    for (i, line) in pattern.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let first = chars.iter().position(|c| *c != ' ').unwrap_or(chars.len());
        left = left.min(first);
        let last = chars.iter().rposition(|c| *c != ' ').map(|p| p as i32).unwrap_or(-1);
        right = right.max(last.max(0) as usize);
        if last < 0 {
            if top == i {
                top += 1;
            }
            bottom += 1;
        } else {
            bottom = 0;
        }
    }
    if pattern.len() == bottom {
        return (Vec::new(), 0, 0);
    }
    let out: Vec<String> = pattern[top..pattern.len() - bottom]
        .iter()
        .map(|line| line.chars().skip(left).take(right - left + 1).collect())
        .collect();
    (out, left, top)
}

/// `Util.isSymmetrical` — true when the pattern is its own mirror.
fn is_symmetrical(width: usize, height: usize, ings: &[Option<Ingredient>]) -> bool {
    if width == 1 {
        return true;
    }
    for y in 0..height {
        for x in 0..width {
            let a = &ings[x + y * width];
            let b = &ings[width - x - 1 + y * width];
            match (a, b) {
                (None, None) => {}
                (Some(a), Some(b)) if ingredient_eq(a, b) => {}
                _ => return false,
            }
        }
    }
    true
}

fn ingredient_eq(a: &Ingredient, b: &Ingredient) -> bool {
    match (a, b) {
        (Ingredient::Tag(x), Ingredient::Tag(y)) => x == y,
        (Ingredient::Items(x), Ingredient::Items(y)) => x == y,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// The recipe table
// ---------------------------------------------------------------------------

static RECIPES: LazyLock<Vec<Recipe>> = LazyLock::new(|| {
    let text = crate::read_menu_asset("recipes.json")
        .unwrap_or_else(|e| panic!("failed to load recipes.json: {e}"));
    let json: Vec<serde_json::Value> = serde_json::from_str(&text).expect("recipes.json");
    let mut out = Vec::with_capacity(json.len());
    for v in &json {
        match parse_recipe(v) {
            Some(r) => out.push(r),
            None => tracing::warn!(
                id = v.get("_id").and_then(|v| v.as_str()).unwrap_or("?"),
                ty = v.get("type").and_then(|v| v.as_str()).unwrap_or("?"),
                "dropped crafting recipe: unknown type or malformed fields"
            ),
        }
    }
    tracing::info!("loaded {} crafting/smithing recipes", out.len());
    out
});

/// All recipes in vanilla load order (sorted by id).
pub fn recipes() -> &'static [Recipe] {
    &RECIPES
}

/// Pre-indexed vanilla crafting buckets preserving exact `RECIPES` first-match order.
struct VanillaCraftIndex {
    /// Direct O(1) index into `RECIPES` for 1-item crafts (`count == 1`), indexed by `Item.0`.
    single_item_lut: Box<[Option<u16>]>,
    /// Candidate `RECIPES` indices in strictly ascending order, bucketed by
    /// `shape_idx = (width - 1) * 3 + (height - 1)` (`0..9`) and `ingredient_count` (`0..=9`).
    buckets: [[Box<[u16]>; 10]; 9],
}

static VANILLA_CRAFT_INDEX: LazyLock<VanillaCraftIndex> = LazyLock::new(|| {
    let all = recipes();
    let mut raw: [[Vec<u16>; 10]; 9] = std::array::from_fn(|_| std::array::from_fn(|_| Vec::new()));
    for (idx, r) in all.iter().enumerate() {
        let idx16 = idx as u16;
        match r {
            Recipe::Shaped { width, height, ingredient_count, .. } => {
                if (1..=3).contains(width) && (1..=3).contains(height) && (1..=9).contains(ingredient_count) {
                    let s = (*width - 1) * 3 + (*height - 1);
                    raw[s][*ingredient_count].push(idx16);
                }
            }
            Recipe::Shapeless { ingredients, .. } => {
                let c = ingredients.len();
                if (1..=9).contains(&c) {
                    for s in 0..9 {
                        let w = s / 3 + 1;
                        let h = s % 3 + 1;
                        if c <= w * h {
                            raw[s][c].push(idx16);
                        }
                    }
                }
            }
            Recipe::Transmute { material_min, material_max, .. } => {
                let lo = (*material_min + 1).clamp(1, 9) as usize;
                let hi = (*material_max + 1).clamp(1, 9) as usize;
                for c in lo..=hi {
                    for s in 0..9 {
                        let w = s / 3 + 1;
                        let h = s % 3 + 1;
                        if c <= w * h {
                            raw[s][c].push(idx16);
                        }
                    }
                }
            }
            Recipe::Repair { .. } | Recipe::ShieldDecoration { .. } | Recipe::BannerDuplicate { .. } => {
                for s in 0..9 {
                    let w = s / 3 + 1;
                    let h = s % 3 + 1;
                    if 2 <= w * h {
                        raw[s][2].push(idx16);
                    }
                }
            }
            Recipe::Imbue { .. } | Recipe::MapExtending { .. } => {
                // Full 3×3 grid (`s = (3-1)*3 + (3-1) = 8`, `c = 9`).
                raw[8][9].push(idx16);
            }
            Recipe::DecoratedPot { .. } => {
                // Trimmed bounding box of (1,0),(0,1),(2,1),(1,2) is always 3×3 (`s = 8`, `c = 4`).
                raw[8][4].push(idx16);
            }
            Recipe::Dye { .. }
            | Recipe::BookCloning { .. }
            | Recipe::FireworkRocket { .. }
            | Recipe::FireworkStar { .. }
            | Recipe::FireworkStarFade { .. } => {
                for c in 2..=9 {
                    for s in 0..9 {
                        let w = s / 3 + 1;
                        let h = s % 3 + 1;
                        if c <= w * h {
                            raw[s][c].push(idx16);
                        }
                    }
                }
            }
            Recipe::SmithingTransform { .. } | Recipe::SmithingTrim { .. } => {}
        }
    }
    // Build O(1) `single_item_lut` over the `1x1, count=1` bucket (only Shaped(1x1) & Shapeless(1)).
    let item_count = Item::count();
    let mut single = vec![None; item_count];
    for &idx16 in &raw[0][1] {
        let ing = match &all[idx16 as usize] {
            Recipe::Shaped { ingredients, .. } => ingredients.first().and_then(Option::as_ref),
            Recipe::Shapeless { ingredients, .. } => ingredients.first(),
            _ => None,
        };
        if let Some(ing) = ing {
            for id in ing.item_ids() {
                if let Some(slot) = single.get_mut(id as usize)
                    && slot.is_none()
                {
                    *slot = Some(idx16);
                }
            }
        }
    }
    let buckets = raw.map(|row| row.map(|v| v.into_boxed_slice()));
    VanillaCraftIndex { single_item_lut: single.into_boxed_slice(), buckets }
});

/// Dedicated slice of vanilla smithing recipe indices into `RECIPES`.
static SMITHING_INDICES: LazyLock<Box<[u16]>> = LazyLock::new(|| {
    recipes()
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, Recipe::SmithingTransform { .. } | Recipe::SmithingTrim { .. }))
        .map(|(i, _)| i as u16)
        .collect::<Vec<_>>()
        .into_boxed_slice()
});

/// `1` = `BannerDuplicate`, `2` = `BookCloning` (O(1) lookup for [`grid_keeps`]).
static GRID_KEEP_KINDS: LazyLock<rustc_hash::FxHashMap<&'static str, u8>> = LazyLock::new(|| {
    let mut map = rustc_hash::FxHashMap::default();
    for r in recipes() {
        match r {
            Recipe::BannerDuplicate { id, .. } => {
                map.insert(id.as_str(), 1u8);
            }
            Recipe::BookCloning { id, .. } => {
                map.insert(id.as_str(), 2u8);
            }
            _ => {}
        }
    }
    map
});

// ---------------------------------------------------------------------------
// Runtime custom recipes (the UHC plugin's `GameRecipes`)
// ---------------------------------------------------------------------------

/// Fast lock-free check when no custom recipes are registered.
static HAS_CUSTOM_RECIPES: AtomicBool = AtomicBool::new(false);

/// Custom recipes registered at runtime by scenarios/items (the
/// Java plugin's `ShapedRecipeBuilder`/`ShapelessRecipeBuilder`
/// + `RegistryManager.registerAll`). Checked BEFORE the vanilla
/// table so a custom recipe can shadow a vanilla one.
/// Stored in `Arc<Vec<Recipe>>` so `find_crafting_in` clones only the `Arc` pointer.
static CUSTOM_RECIPES: LazyLock<RwLock<Arc<Vec<Recipe>>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Vec::new())));

/// Bumped by every runtime mutation of the two tables ([`add_recipe`],
/// [`remove_recipe`], [`disable_vanilla`], [`enable_vanilla`],
/// [`clear_custom_recipes`]).
///
/// A guest's copy of the table lives in the guest's linear memory, so a host
/// that owns the craft engine and the recipe book has to be told about each
/// change (`plugins/uhc/src/recipes_bridge.rs`). The counter lets the guest
/// compare once a tick instead of sprinkling a full diff at every mutation
/// site (`Bukkit.addRecipe`/`removeRecipe` are immediate in the Java plugin).
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The current mutation generation (`0` = never mutated).
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

fn bump() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Register a custom crafting recipe (`Bukkit.addRecipe`).
pub fn add_recipe(recipe: Recipe) {
    let mut guard = CUSTOM_RECIPES
        .write()
        .expect("custom recipe lock poisoned");
    Arc::make_mut(&mut *guard).push(recipe);
    HAS_CUSTOM_RECIPES.store(true, Ordering::Release);
    drop(guard);
    bump();
}

/// Remove every custom recipe with this id.
pub fn remove_recipe(id: &str) {
    let mut guard = CUSTOM_RECIPES
        .write()
        .expect("custom recipe lock poisoned");
    let vec = Arc::make_mut(&mut *guard);
    let before = vec.len();
    vec.retain(|r| r.id() != id);
    let changed = vec.len() != before;
    HAS_CUSTOM_RECIPES.store(!vec.is_empty(), Ordering::Release);
    drop(guard);
    if changed {
        bump();
    }
}

/// Fast lock-free flag tracking whether `DISABLED_VANILLA` is non-empty.
static HAS_DISABLED_VANILLA: AtomicBool = AtomicBool::new(false);

/// Vanilla recipe ids a scenario hides at runtime (`Bukkit.removeRecipe` on a
/// vanilla key, `RecipeManager.removeRecipe(NamespacedKey.minecraft(...))`). A disabled id is skipped by [`find_crafting`]'s
/// vanilla pass and by every `recipebook` lookup, exactly like a recipe Bukkit
/// removed from `RecipeManager`; the embedded table itself stays untouched (it
/// is shared, immutable, and a `Home` recipe must come back when the scenario
/// is disabled).
static DISABLED_VANILLA: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Datapack-loaded crafting/smithing recipes (`data/<ns>/recipe/**/*.json`).
static HAS_DATAPACK_RECIPES: AtomicBool = AtomicBool::new(false);
static DATAPACK_RECIPES: RwLock<Vec<Arc<Recipe>>> = RwLock::new(Vec::new());

/// Vanilla recipe ids overridden or `filter.block`-masked by active datapacks.
static HAS_DATAPACK_MASKED: AtomicBool = AtomicBool::new(false);
static DATAPACK_MASKED_VANILLA: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// `Bukkit.removeRecipe(key)` for a vanilla recipe — the id stops matching and
/// leaves the recipe book. Disabling an unknown or already-disabled id is a
/// no-op.
pub fn disable_vanilla(id: &str) {
    let mut guard = DISABLED_VANILLA
        .write()
        .expect("disabled recipe lock poisoned");
    let inserted = guard.insert(id.to_string());
    if inserted {
        HAS_DISABLED_VANILLA.store(true, Ordering::Release);
    }
    drop(guard);
    if inserted {
        bump();
    }
}

/// `Bukkit.addRecipe(original)` — the restore half of [`disable_vanilla`].
pub fn enable_vanilla(id: &str) {
    let mut guard = DISABLED_VANILLA
        .write()
        .expect("disabled recipe lock poisoned");
    let removed = guard.remove(id);
    if removed {
        HAS_DISABLED_VANILLA.store(!guard.is_empty(), Ordering::Release);
    }
    drop(guard);
    if removed {
        bump();
    }
}

/// Whether a vanilla recipe id is currently hidden by a plugin or overridden/masked by a datapack.
pub fn is_vanilla_disabled(id: &str) -> bool {
    if HAS_DATAPACK_MASKED.load(Ordering::Relaxed)
        && DATAPACK_MASKED_VANILLA
            .read()
            .expect("datapack masked recipe lock poisoned")
            .contains(id)
    {
        return true;
    }
    if !HAS_DISABLED_VANILLA.load(Ordering::Relaxed) {
        return false;
    }
    DISABLED_VANILLA
        .read()
        .expect("disabled recipe lock poisoned")
        .contains(id)
}

/// Whether any vanilla recipe is hidden right now — the craft path's cheap
/// guard: with nothing hidden (the normal case) it never takes any lock.
#[inline]
pub fn has_disabled_vanilla() -> bool {
    HAS_DATAPACK_MASKED.load(Ordering::Relaxed) || HAS_DISABLED_VANILLA.load(Ordering::Relaxed)
}

/// Snapshot of active datapack crafting/smithing recipes.
pub fn datapack_recipes() -> Vec<Arc<Recipe>> {
    if !HAS_DATAPACK_RECIPES.load(Ordering::Relaxed) {
        return Vec::new();
    }
    DATAPACK_RECIPES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Load datapack `data/<ns>/recipe/**/*.json` overlays and `filter.block` masks
/// across crafting, smithing, cooking, stonecutting, and the recipe book (`P1-09`).
pub fn load_datapack_recipes_from_stack(stack: &mc_data::pack::PackStack) {
    let mut crafting_out: Vec<Arc<Recipe>> = Vec::new();
    let mut cooking_out: Vec<Arc<crate::cooking::CookingRecipe>> = Vec::new();
    let mut stonecutting_out: Vec<Arc<crate::stonecutting::StonecuttingRecipe>> = Vec::new();
    let mut masked: HashSet<String> = HashSet::new();

    if !stack.is_empty() {
        let collected =
            stack.collect_latest_lenient("recipe", "json", mc_data::pack::MAX_ENTRY_BYTES);
        let mut keys: Vec<String> = collected.entries.keys().cloned().collect();
        keys.sort();

        for id in &keys {
            // Any pack entry sharing a vanilla id masks the vanilla row (even if
            // the replacement fails to parse or changes recipe family).
            masked.insert(id.clone());
            let Some(bytes) = collected.entries.get(id) else {
                continue;
            };
            let text = match mc_data::pack::utf8_strip_bom(bytes.clone()) {
                Ok(t) => t,
                Err(e) => {
                    tracing::error!("Failed to read recipe {id}: invalid UTF-8: {e}");
                    continue;
                }
            };
            let mut json: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("Failed to parse recipe {id}: {e}");
                    continue;
                }
            };
            if let Some(obj) = json.as_object_mut() {
                obj.insert("_id".to_string(), serde_json::Value::String(id.clone()));
            } else {
                tracing::error!("Failed to parse recipe {id}: top-level value is not an object");
                continue;
            }
            let ty = json.get("type").and_then(|t| t.as_str()).unwrap_or("");
            match ty {
                "minecraft:smelting"
                | "minecraft:blasting"
                | "minecraft:smoking"
                | "minecraft:campfire_cooking" => {
                    if let Some(r) = crate::cooking::parse_cooking_recipe(&json) {
                        cooking_out.push(Arc::new(r));
                    } else {
                        tracing::error!("Failed to parse cooking recipe {id}");
                    }
                }
                "minecraft:stonecutting" => {
                    if let Some(r) = crate::stonecutting::parse_stonecutting_recipe(&json) {
                        stonecutting_out.push(Arc::new(r));
                    } else {
                        tracing::error!("Failed to parse stonecutting recipe {id}");
                    }
                }
                _ => {
                    if let Some(r) = parse_recipe(&json) {
                        crafting_out.push(Arc::new(r));
                    } else {
                        tracing::error!("Failed to parse crafting/smithing recipe {id} (type={ty:?})");
                    }
                }
            }
        }

        // Apply `pack.mcmeta` `filter.block` masks against vanilla recipes across all families.
        for r in recipes() {
            if !masked.contains(r.id()) && stack.is_vanilla_filtered("recipe", r.id(), "json") {
                masked.insert(r.id().to_string());
            }
        }
        for r in crate::cooking::recipes() {
            if !masked.contains(r.id.as_ref()) && stack.is_vanilla_filtered("recipe", &r.id, "json") {
                masked.insert(r.id.to_string());
            }
        }
        for r in crate::stonecutting::recipes() {
            if !masked.contains(r.id.as_ref()) && stack.is_vanilla_filtered("recipe", &r.id, "json") {
                masked.insert(r.id.to_string());
            }
        }
    }

    let has_crafting = !crafting_out.is_empty();
    let has_masked = !masked.is_empty();
    *DATAPACK_RECIPES.write().unwrap_or_else(|e| e.into_inner()) = crafting_out;
    HAS_DATAPACK_RECIPES.store(has_crafting, Ordering::Release);
    *DATAPACK_MASKED_VANILLA.write().unwrap_or_else(|e| e.into_inner()) = masked;
    HAS_DATAPACK_MASKED.store(has_masked, Ordering::Release);
    crate::cooking::set_datapack_recipes(cooking_out);
    crate::stonecutting::set_datapack_recipes(stonecutting_out);
    crate::recipebook::rebuild_datapack_displays();
    bump();
}

/// Every currently hidden vanilla id (snapshot; for tests and diagnostics).
pub fn disabled_vanilla() -> Vec<String> {
    DISABLED_VANILLA
        .read()
        .expect("disabled recipe lock poisoned")
        .iter()
        .cloned()
        .collect()
}

/// Drop every custom recipe (`Bukkit.clearRecipes`-style reset) and restore
/// every hidden vanilla recipe (a per-match reset never leaves the table
/// shadowed between games).
pub fn clear_custom_recipes() {
    let mut custom_guard = CUSTOM_RECIPES
        .write()
        .expect("custom recipe lock poisoned");
    let had_custom = !custom_guard.is_empty();
    if had_custom {
        *custom_guard = Arc::new(Vec::new());
        HAS_CUSTOM_RECIPES.store(false, Ordering::Release);
    }
    drop(custom_guard);
    let mut disabled_guard = DISABLED_VANILLA
        .write()
        .expect("disabled recipe lock poisoned");
    let had_disabled = !disabled_guard.is_empty();
    if had_disabled {
        disabled_guard.clear();
        HAS_DISABLED_VANILLA.store(false, Ordering::Release);
    }
    drop(disabled_guard);
    if had_custom || had_disabled {
        bump();
    }
}

/// Zero-copy `Arc` handle to the active custom recipes.
#[inline]
fn custom_recipes_arc() -> Option<Arc<Vec<Recipe>>> {
    if !HAS_CUSTOM_RECIPES.load(Ordering::Relaxed) {
        return None;
    }
    Some(Arc::clone(
        &CUSTOM_RECIPES
            .read()
            .expect("custom recipe lock poisoned"),
    ))
}

/// The custom recipes (snapshot).
pub fn custom_recipes() -> Vec<Recipe> {
    custom_recipes_arc().map(|a| (*a).clone()).unwrap_or_default()
}

/// `SuspiciousStewEffects` (`SuspiciousStewEffects.Entry.STREAM_CODEC`):
/// one `(effect, duration)` entry per effect, where the effect is its plain
/// registry id (`holderRegistry(MOB_EFFECT)` = `Registry.getId`, no +1 — the +1
/// lives in the separate `ByteBufCodecs.holder` inline-or-reference codec) and
/// the duration is a VarInt. `mob_effect` is a built-in registry, so the id
/// comes from `mc_data::registry` (the `synced` tables only cover data-driven
/// registries). `None` when an effect id is unknown.
pub fn suspicious_stew_component(entries: &[(String, i32)]) -> Option<mc_protocol::item::DataComponent> {
    let effects = entries
        .iter()
        .map(|(id, duration)| Some((mc_data::registry::protocol_id("minecraft:mob_effect", id)? as i32, *duration)))
        .collect::<Option<Vec<_>>>()?;
    Some(mc_protocol::item::DataComponent::SuspiciousStewEffects(effects))
}

/// `SuspiciousEffectHolder.tryGet(item).getSuspiciousEffects()`
///  as `(effect id, duration)` entries.
/// Vanilla generates one `suspicious_stew_from_<holder>` recipe per holder
/// (`VanillaRecipeProvider` iterates `getAllEffectHolders()`), so the
/// embedded recipe table is the exact holder set: the effects are the
/// recipe result's `suspicious_stew_effects`, the holder the ingredient that
/// is not the bowl or the mushroom tag (`#minecraft:mushrooms`, the 26.3 data form).
pub fn suspicious_effects(item: &str) -> Option<&'static [(String, i32)]> {
    static HOLDERS: LazyLock<rustc_hash::FxHashMap<String, Vec<(String, i32)>>> = LazyLock::new(|| {
        let text = crate::read_menu_asset("recipes.json")
            .unwrap_or_else(|e| panic!("failed to load recipes.json: {e}"));
        let json: Vec<serde_json::Value> = serde_json::from_str(&text).expect("recipes.json");
        let mut out = rustc_hash::FxHashMap::default();
        for v in &json {
            let Some(result) = v.get("result") else { continue };
            if result.get("id").and_then(|i| i.as_str()) != Some("minecraft:suspicious_stew") {
                continue;
            }
            let Some(effects) = result
                .get("components")
                .and_then(|c| c.get("minecraft:suspicious_stew_effects"))
                .and_then(|e| e.as_array())
            else {
                continue;
            };
            let entries: Vec<(String, i32)> = effects
                .iter()
                .filter_map(|e| {
                    let id = e.get("id")?.as_str()?.to_string();
                    let duration = e.get("duration").and_then(|d| d.as_i64()).unwrap_or(160) as i32;
                    Some((id, duration))
                })
                .collect();
            let holder = v
                .get("ingredients")
                .and_then(|i| i.as_array())
                .into_iter()
                .flatten()
                .filter_map(|i| i.as_str())
                .find(|i| !matches!(*i, "minecraft:bowl" | "minecraft:brown_mushroom" | "minecraft:red_mushroom" | "#minecraft:mushrooms"));
            if let Some(holder) = holder {
                out.insert(holder.to_string(), entries);
            }
        }
        out
    });
    HOLDERS.get(item).map(Vec::as_slice)
}

// ---------------------------------------------------------------------------
// Crafting input + matching
// ---------------------------------------------------------------------------

/// `CraftingInput` — the trimmed grid view.
#[derive(Clone)]
pub struct CraftInput {
    pub width: usize,
    pub height: usize,
    /// Row-major, already positioned/trimmed.
    pub items: Vec<ItemStack>,
    /// Non-empty slot count (`ingredientCount`).
    pub ingredient_count: usize,
    /// `Positioned.left`/`top` — offset of the trimmed region inside the
    /// original grid (needed to consume the right slots on take).
    pub left: usize,
    pub top: usize,
    pub grid_width: usize,
}

/// `CraftingInput.ofPositioned` — trim the grid
/// to the bounding box of non-empty slots.
pub fn positioned_input(width: usize, height: usize, items: &[ItemStack]) -> Option<CraftInput> {
    if width == 0 || height == 0 {
        return None;
    }
    let (mut left, mut right, mut top, mut bottom) = (width as i32 - 1, 0i32, height as i32 - 1, 0i32);
    let mut ingredient_count = 0;
    for y in 0..height {
        let mut row_empty = true;
        for x in 0..width {
            if !items[x + y * width].is_empty() {
                ingredient_count += 1;
                left = left.min(x as i32);
                right = right.max(x as i32);
                row_empty = false;
            }
        }
        if !row_empty {
            top = top.min(y as i32);
            bottom = bottom.max(y as i32);
        }
    }
    let new_width = right - left + 1;
    let new_height = bottom - top + 1;
    if new_width <= 0 || new_height <= 0 {
        return None;
    }
    let (nw, nh) = (new_width as usize, new_height as usize);
    let mut new_items = Vec::with_capacity(nw * nh);
    if nw == width && nh == height {
        new_items.extend_from_slice(items);
    } else {
        for y in 0..nh {
            for x in 0..nw {
                new_items.push(items[x + left as usize + (y + top as usize) * width].clone());
            }
        }
    }
    Some(CraftInput {
        width: nw,
        height: nh,
        items: new_items,
        ingredient_count,
        left: left as usize,
        top: top as usize,
        grid_width: width,
    })
}

/// `Ingredient.testOptionalIngredient`.
fn test_optional(ing: &Option<Ingredient>, stack: &ItemStack) -> bool {
    match ing {
        Some(i) => i.test(stack),
        None => stack.is_empty(),
    }
}

/// `ShapedRecipePattern.matches`
/// unmirrored first when asymmetric, then mirrored.
fn shaped_matches(
    input: &CraftInput,
    width: usize,
    height: usize,
    ingredients: &[Option<Ingredient>],
    ingredient_count: usize,
    symmetrical: bool,
) -> bool {
    if input.ingredient_count != ingredient_count {
        return false;
    }
    if input.width != width || input.height != height {
        return false;
    }
    if !symmetrical && shaped_matches_dir(input, width, height, ingredients, true) {
        return true;
    }
    shaped_matches_dir(input, width, height, ingredients, false)
}

fn shaped_matches_dir(
    input: &CraftInput,
    width: usize,
    height: usize,
    ingredients: &[Option<Ingredient>],
    x_flip: bool,
) -> bool {
    for y in 0..height {
        for x in 0..width {
            let idx = if x_flip { width - x - 1 + y * width } else { x + y * width };
            let expected = &ingredients[idx];
            let actual = &input.items[x + y * input.width];
            if !test_optional(expected, actual) {
                return false;
            }
        }
    }
    true
}

/// `ShapelessRecipe.matches` — `StackedItemContents.canCraft` bipartite
/// matching: each ingredient consumes ONE non-empty slot (stacks count once
/// per slot — `accountStack(item, 1)`), each slot satisfies at most one
/// ingredient. `ingredientCount` = slot count equality first.
fn shapeless_matches(input: &CraftInput, ingredients: &[Ingredient]) -> bool {
    if input.ingredient_count != ingredients.len() {
        return false;
    }
    if input.items.len() == 1 && ingredients.len() == 1 {
        return ingredients[0].test(&input.items[0]);
    }
    let n = ingredients.len();
    // Zero-allocation stack path for all 2×2 and 3×3 crafting grids (`n <= 9`).
    if n <= 9 {
        let mut slot_stacks: [&ItemStack; 9] = [&input.items[0]; 9];
        let mut m = 0usize;
        for s in &input.items {
            if !s.is_empty() {
                if m >= 9 {
                    return false;
                }
                slot_stacks[m] = s;
                m += 1;
            }
        }
        if m != n {
            return false;
        }
        let mut match_slot = [u8::MAX; 9];
        fn try_assign_small(
            ing_idx: usize,
            ingredients: &[Ingredient],
            slot_stacks: &[&ItemStack],
            match_slot: &mut [u8; 9],
            seen_mask: &mut u16,
        ) -> bool {
            for s in 0..slot_stacks.len() {
                let bit = 1u16 << s;
                if (*seen_mask & bit) != 0 || !ingredients[ing_idx].test(slot_stacks[s]) {
                    continue;
                }
                *seen_mask |= bit;
                let prev = match_slot[s];
                if prev == u8::MAX
                    || try_assign_small(prev as usize, ingredients, slot_stacks, match_slot, seen_mask)
                {
                    match_slot[s] = ing_idx as u8;
                    return true;
                }
            }
            false
        }
        for ing_idx in 0..n {
            let mut seen_mask = 0u16;
            if !try_assign_small(ing_idx, ingredients, &slot_stacks[..m], &mut match_slot, &mut seen_mask) {
                return false;
            }
        }
        return true;
    }

    // Fallback for oversized grids (> 9 slots).
    let slot_stacks: Vec<&ItemStack> = input.items.iter().filter(|s| !s.is_empty()).collect();
    let m = slot_stacks.len();
    if m != n {
        return false;
    }
    let mut match_slot = vec![usize::MAX; m];
    fn try_assign(
        ing_idx: usize,
        ingredients: &[Ingredient],
        slot_stacks: &[&ItemStack],
        match_slot: &mut [usize],
        seen_slots: &mut [bool],
    ) -> bool {
        for s in 0..slot_stacks.len() {
            if seen_slots[s] || !ingredients[ing_idx].test(slot_stacks[s]) {
                continue;
            }
            seen_slots[s] = true;
            if match_slot[s] == usize::MAX
                || try_assign(match_slot[s], ingredients, slot_stacks, match_slot, seen_slots)
            {
                match_slot[s] = ing_idx;
                return true;
            }
        }
        false
    }
    let mut seen_slots = vec![false; m];
    for ing_idx in 0..n {
        seen_slots.fill(false);
        if !try_assign(ing_idx, ingredients, &slot_stacks, &mut match_slot, &mut seen_slots) {
            return false;
        }
    }
    true
}

/// `TransmuteRecipe.matches`.
fn transmute_matches<'a>(input: &'a CraftInput, input_ing: &Ingredient, material: &Ingredient, min: i32, max: i32) -> Option<(&'a ItemStack, i32)> {
    if input.ingredient_count < (min + 1) as usize || input.ingredient_count > (max + 1) as usize {
        return None;
    }
    let mut found: Option<&ItemStack> = None;
    let mut material_count = 0i32;
    for s in &input.items {
        if s.is_empty() {
            continue;
        }
        if input_ing.test(s) {
            if found.is_some() {
                return None;
            }
            found = Some(s);
        } else {
            if !material.test(s) {
                return None;
            }
            material_count += 1;
            if material_count > max {
                return None;
            }
        }
    }
    let found = found?;
    if found.is_empty() || !(min..=max).contains(&material_count) {
        return None;
    }
    Some((found, material_count))
}

/// `RepairItemRecipe.matches`:
/// two non-empty slots that `canCombine`.
fn repair_matches(input: &CraftInput) -> Option<(&ItemStack, &ItemStack)> {
    // `RepairItemRecipe.getItemsToCombine`: exactly two non-empty slots.
    if input.ingredient_count != 2 {
        return None;
    }
    let mut it = input.items.iter().filter(|s| !s.is_empty());
    let a = it.next()?;
    let b = it.next()?;
    // `canCombine`: the same item, both single, both with
    // `MAX_DAMAGE` and `DAMAGE`. The durable prototype carries `damage: 0`, so an undamaged pair
    // combines too; there is no enchantment gate.
    let combinable = a.item == b.item
        && a.count == 1
        && b.count == 1
        && crate::has_component_id(a, mc_data::components::MAX_DAMAGE)
        && crate::has_component_id(b, mc_data::components::MAX_DAMAGE)
        && crate::has_component_id(a, mc_data::components::DAMAGE)
        && crate::has_component_id(b, mc_data::components::DAMAGE);
    combinable.then_some((a, b))
}

/// `ImbueRecipe.matches`: a full
/// 3×3 grid (9 non-empty slots), the centre slot matching
/// `source` and every other slot matching `material`. Returns
/// the centre stack so `assemble` can copy its
/// `potion_contents`.
fn imbue_matches<'a>(
    input: &'a CraftInput,
    source: &Ingredient,
    material: &Ingredient,
) -> Option<&'a ItemStack> {
    // `input.width() == 3 && input.height() == 3 && input.ingredientCount() == 9`
    //  — a shrunk 3×3 is only 3×3 when the bounding
    // box was already the full grid (no empty outer rows/cols).
    if input.width != 3 || input.height != 3 || input.ingredient_count != 9 {
        return None;
    }
    for y in 0..input.height {
        for x in 0..input.width {
            let idx = x + y * input.width;
            let stack = input.items.get(idx)?;
            if stack.is_empty() {
                return None;
            }
            let ingredient = if x == 1 && y == 1 { source } else { material };
            if !ingredient.test(stack) {
                return None;
            }
        }
    }
    let centre = 1 + input.width;
    input.items.get(centre)
}

/// `RepairItemRecipe.assemble`: a fresh stack of the first item,
/// not a copy of it, so a custom name or any other component does not carry over. `MAX_DAMAGE` is
/// the larger of the two; the damage is `max(durability - remaining, 0)`, where `remaining` sums the
/// two REMAINING durabilities plus a flat 5% of `durability`. The damage values are not
/// summed (summing them gave two half-damaged diamond swords 1622 damage instead of 61). Only curse
/// enchantments carry over, each at the higher level of the two.
fn repair_assemble(a: &ItemStack, b: &ItemStack) -> ItemStack {
    let durability = crate::max_damage(a).max(crate::max_damage(b));
    let remaining1 = crate::max_damage(a) - crate::damage(a);
    let remaining2 = crate::max_damage(b) - crate::damage(b);
    let remaining = remaining1 + remaining2 + durability * 5 / 100;
    let mut out = ItemStack { item: a.item, count: 1, patch: Default::default() };
    // `itemStack.set(MAX_DAMAGE, durability)`; the prototype value is the empty patch.
    if durability != crate::default_int_id(a.item, mc_data::components::MAX_DAMAGE) {
        out.patch.set(mc_data::components::MAX_DAMAGE, mc_protocol::item::DataComponent::Int(durability));
    }
    // `setDamageValue(max(durability - remaining, 0))`, clamped to `[0, getMaxDamage()]`;
    // the prototype damage is 0, so a zero damage leaves the patch empty.
    let damage = (durability - remaining).clamp(0, durability);
    if damage > 0 {
        out.patch.set(mc_data::components::DAMAGE, mc_protocol::item::DataComponent::Int(damage));
    }
    for (id, level) in crate::enchantments_for_crafting(a).into_iter().chain(crate::enchantments_for_crafting(b)) {
        if crate::enchant::is_curse(id) {
            crate::enchant(&mut out, id, level);
        }
    }
    out
}

/// `DyeRecipe.matches`: at least two items, exactly one
/// `target`, and every other item a `dye` that carries the `dye` component.
/// Returns the target and the dyes' diffuse RGBs (`DYE_TEXTURE_DIFFUSE`).
fn dye_matches<'a>(
    input: &'a CraftInput,
    target: &Ingredient,
    dye: &Ingredient,
) -> Option<(&'a ItemStack, Vec<i32>)> {
    if input.ingredient_count < 2 {
        return None;
    }
    let mut target_stack: Option<&ItemStack> = None;
    let mut dyes = Vec::new();
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if target.test(stack) {
            if target_stack.is_some() {
                return None;
            }
            target_stack = Some(stack);
        } else {
            // `ItemStack.get(DataComponents.DYE)` — the patch first, then the
            // item's own default components (`DYE` is a default on every dye
            // item), which is where a plain `/give white_dye`
            // stack gets its colour from.
            let Some(id) = dye_component_id(stack) else {
                return None;
            };
            if !dye.test(stack) {
                return None;
            }
            dyes.push(mc_protocol::item::DYE_TEXTURE_DIFFUSE[id.clamp(0, 15) as usize]);
        }
    }
    let target_stack = target_stack?;
    if dyes.is_empty() {
        return None;
    }
    Some((target_stack, dyes))
}

/// `ShieldDecorationRecipe.matches`: exactly two
/// items, one banner (the `banner` ingredient and a `BannerItem`) and one shield
/// that carries no banner patterns. Returns the banner and the shield.
fn shield_decoration_matches<'a>(
    input: &'a CraftInput,
    banner: &Ingredient,
    target: &Ingredient,
) -> Option<(&'a ItemStack, &'a ItemStack)> {
    if input.ingredient_count != 2 {
        return None;
    }
    let mut pattern_banner: Option<&ItemStack> = None;
    let mut clear_target: Option<&ItemStack> = None;
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if banner.test(stack) && banner_color(stack).is_some() {
            if pattern_banner.is_some() {
                return None;
            }
            pattern_banner = Some(stack);
        } else {
            if !target.test(stack) || clear_target.is_some() {
                return None;
            }
            if banner_patterns(stack).is_some_and(|layers| !layers.is_empty()) {
                return None;
            }
            clear_target = Some(stack);
        }
    }
    Some((pattern_banner?, clear_target?))
}

/// The `banner_patterns` layers a stack carries, when it has the component.
fn banner_patterns(stack: &ItemStack) -> Option<&Vec<(i32, i32)>> {
    match stack.patch.get(mc_data::components::BANNER_PATTERNS) {
        Some(mc_protocol::item::DataComponent::BannerPatterns(layers)) => Some(layers),
        _ => None,
    }
}

/// `BannerItem.getColor()`: the `DyeColor` id of a `<color>_banner` item. Any other
/// item (including the wall and block variants) has no banner colour.
fn banner_color(stack: &ItemStack) -> Option<i32> {
    let color = stack.item.name().strip_suffix("_banner")?.strip_prefix("minecraft:")?;
    crate::loom::dye_name_to_id(color)
}

/// `BannerDuplicateRecipe.matches`: exactly two
/// banners of the recipe's colour, one with 1-6 pattern layers (the source) and
/// one plain (the target). Returns the source.
fn banner_duplicate_matches<'a>(input: &'a CraftInput, banner: &Ingredient) -> Option<&'a ItemStack> {
    if input.ingredient_count != 2 {
        return None;
    }
    let mut colour: Option<i32> = None;
    let mut source: Option<&ItemStack> = None;
    let mut has_target = false;
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if !banner.test(stack) {
            return None;
        }
        let this = banner_color(stack)?;
        if colour.is_some_and(|c| c != this) {
            return None;
        }
        colour = Some(this);
        let layers = banner_patterns(stack).map_or(0, |l| l.len());
        if layers > 6 {
            return None;
        }
        if layers > 0 {
            if source.is_some() {
                return None;
            }
            source = Some(stack);
        } else {
            if has_target {
                return None;
            }
            has_target = true;
        }
    }
    source.filter(|_| has_target)
}

/// `DataComponents.WRITTEN_BOOK_CONTENT` of a stack, when it has one.
fn written_book(stack: &ItemStack) -> Option<&WrittenBookContent> {
    match stack.patch.get(mc_data::components::WRITTEN_BOOK_CONTENT) {
        Some(DataComponent::WrittenBookContent(content)) => Some(content),
        _ => None,
    }
}

/// `BookCloningRecipe.matches` / `assemble`: one written
/// book whose generation is in `allowed`, and at least one material item. Returns
/// the book and the material count.
fn book_cloning_matches<'a>(
    input: &'a CraftInput,
    source: &Ingredient,
    material: &Ingredient,
    allowed: &std::ops::RangeInclusive<i32>,
) -> Option<(&'a ItemStack, i32)> {
    if input.ingredient_count < 2 {
        return None;
    }
    let mut book: Option<&ItemStack> = None;
    let mut materials = 0i32;
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if source.test(stack) {
            // `canCraftCopy`: the book needs content in an allowed generation.
            if !allowed.contains(&written_book(stack)?.generation) || book.is_some() {
                return None;
            }
            book = Some(stack);
        } else if material.test(stack) {
            materials += 1;
        } else {
            return None;
        }
    }
    let book = book?;
    (materials > 0).then_some((book, materials))
}

/// The non-empty stack at slot (`x`, `y`) of the full crafting grid, when the trimmed
/// input covers that slot.
fn grid_slot(input: &CraftInput, x: usize, y: usize) -> Option<&ItemStack> {
    let tx = x.checked_sub(input.left)?;
    let ty = y.checked_sub(input.top)?;
    if tx >= input.width || ty >= input.height {
        return None;
    }
    input.items.get(ty * input.width + tx).filter(|s| !s.is_empty())
}

/// `DecoratedPotRecipe.matches`: the full 3x3 crafting
/// grid (`grid_width` 3) with exactly four items, one `decorated_pot_ingredients`
/// item each in the back (top middle), left, right and front (bottom middle) slots.
/// Returns the four stacks in that order.
fn decorated_pot_matches<'a>(
    input: &'a CraftInput,
    back: &Ingredient,
    left: &Ingredient,
    right: &Ingredient,
    front: &Ingredient,
) -> Option<[&'a ItemStack; 4]> {
    if input.grid_width != 3 || input.ingredient_count != 4 {
        return None;
    }
    let at = |x: usize, y: usize, ing: &Ingredient| grid_slot(input, x, y).filter(|s| ing.test(s));
    Some([at(1, 0, back)?, at(0, 1, left)?, at(2, 1, right)?, at(1, 2, front)?])
}

/// `FireworkExplosion.Shape` id of a recipe's shape name.
fn firework_shape_id(name: &str) -> Option<i32> {
    Some(match name {
        "small_ball" => 0,
        "large_ball" => 1,
        "star" => 2,
        "creeper" => 3,
        "burst" => 4,
        _ => return None,
    })
}

/// `FireworkExplosion.DEFAULT`.
fn default_firework_explosion() -> mc_protocol::item::FireworkExplosion {
    mc_protocol::item::FireworkExplosion {
        shape: 0,
        colors: Vec::new(),
        fade_colors: Vec::new(),
        has_trail: false,
        has_twinkle: false,
    }
}

/// The `FIREWORK_EXPLOSION` a stack carries, when it has one.
fn firework_explosion(stack: &ItemStack) -> Option<&mc_protocol::item::FireworkExplosion> {
    match stack.patch.get(mc_data::components::FIREWORK_EXPLOSION) {
        Some(DataComponent::FireworkExplosion(explosion)) => Some(explosion),
        _ => None,
    }
}

/// The colour id of a dye stack: the patch's `dye` component when present,
/// else the item's own default — the defaults table stores the colour NAME
/// (`"white"`, which is `Components.DYE`'s codec input), not the packed id.
///
/// Reading only the patch made a normally obtained dye (a plain `/give`
/// red_dye) invisible to every dye-consuming matcher.
fn dye_component_id(stack: &ItemStack) -> Option<i32> {
    if let Some(patch) = stack.patch.get(mc_data::components::DYE) {
        return match patch {
            DataComponent::Dye(id) => Some(*id),
            _ => None,
        };
    }
    // An explicit removal (`!minecraft:dye`) wins over the item default:
    // `ItemStack.get` consults the patch's removed set before the defaults.
    if stack
        .patch
        .removed()
        .contains(&(mc_protocol::item::component_id("minecraft:dye")?))
    {
        return None;
    }
    let defaults = &crate::defaults::for_item(stack.item).patch;
    defaults
        .get("minecraft:dye")
        .or_else(|| defaults.get("dye"))
        .and_then(|t| t.as_str())
        .and_then(crate::loom::dye_name_to_id)
}

/// `DyeColor.getFireworkColor` of a dye stack; white (id 0) when it has no `dye`.
fn dye_firework_color(stack: &ItemStack) -> i32 {
    let id = dye_component_id(stack).unwrap_or(0);
    mc_protocol::item::DYE_FIREWORK_COLOR[id.clamp(0, 15) as usize]
}

/// Whether a stack carries the `dye` component (`itemStack.has(DataComponents.DYE)`)
/// — including as an item DEFAULT, which is where every real dye item gets it.
fn has_dye_component(stack: &ItemStack) -> bool {
    dye_component_id(stack).is_some()
}

/// `FireworkRocketRecipe.matches`: one `shell`, one to three `fuel`, and any number of
/// `star`s. Returns the fuel count and the stars in slot order.
fn firework_rocket_matches<'a>(
    input: &'a CraftInput,
    shell: &Ingredient,
    fuel: &Ingredient,
    star: &Ingredient,
) -> Option<(i32, Vec<&'a ItemStack>)> {
    if input.ingredient_count < 2 {
        return None;
    }
    let mut has_shell = false;
    let mut fuel_count = 0i32;
    let mut stars = Vec::new();
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if shell.test(stack) {
            if has_shell {
                return None;
            }
            has_shell = true;
        } else if fuel.test(stack) {
            fuel_count += 1;
            if fuel_count > 3 {
                return None;
            }
        } else if star.test(stack) {
            stars.push(stack);
        } else {
            return None;
        }
    }
    (has_shell && fuel_count >= 1).then_some((fuel_count, stars))
}

/// The `shape` of the first `shapes` entry that a stack satisfies.
fn firework_shape_of(shapes: &[(i32, Ingredient)], stack: &ItemStack) -> Option<i32> {
    shapes.iter().find(|(_, ing)| ing.test(stack)).map(|(shape, _)| *shape)
}

/// `FireworkStarRecipe.matches`: at most one twinkle, one trail, one fuel and one shape;
/// any number of dyes that carry the `dye` component; and fuel with at least one dye.
fn firework_star_matches(
    input: &CraftInput,
    shapes: &[(i32, Ingredient)],
    trail: &Ingredient,
    twinkle: &Ingredient,
    fuel: &Ingredient,
    dye: &Ingredient,
) -> bool {
    if input.ingredient_count < 2 {
        return false;
    }
    let (mut has_fuel, mut has_dye, mut has_shape, mut has_trail, mut has_twinkle) =
        (false, false, false, false, false);
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if twinkle.test(stack) {
            if has_twinkle {
                return false;
            }
            has_twinkle = true;
        } else if trail.test(stack) {
            if has_trail {
                return false;
            }
            has_trail = true;
        } else if fuel.test(stack) {
            if has_fuel {
                return false;
            }
            has_fuel = true;
        } else if dye.test(stack) && has_dye_component(stack) {
            has_dye = true;
        } else {
            if has_shape || firework_shape_of(shapes, stack).is_none() {
                return false;
            }
            has_shape = true;
        }
    }
    has_fuel && has_dye
}

/// `FireworkStarRecipe.assemble`: the shape (small ball by default), the twinkle and
/// trail flags, and the colour of every dye in slot order.
fn firework_star_explosion(
    input: &CraftInput,
    shapes: &[(i32, Ingredient)],
    trail: &Ingredient,
    twinkle: &Ingredient,
    dye: &Ingredient,
) -> mc_protocol::item::FireworkExplosion {
    let mut explosion = default_firework_explosion();
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if let Some(shape) = firework_shape_of(shapes, stack) {
            explosion.shape = shape;
        } else if twinkle.test(stack) {
            explosion.has_twinkle = true;
        } else if trail.test(stack) {
            explosion.has_trail = true;
        } else if dye.test(stack) {
            explosion.colors.push(dye_firework_color(stack));
        }
    }
    explosion
}

/// `FireworkStarFadeRecipe.matches`: one target (a firework star) and dyes that carry
/// the `dye` component. Returns the target.
fn firework_fade_target<'a>(input: &'a CraftInput, dye: &Ingredient, target: &Ingredient) -> Option<&'a ItemStack> {
    if input.ingredient_count < 2 {
        return None;
    }
    let mut has_dye = false;
    let mut target_stack: Option<&ItemStack> = None;
    for stack in input.items.iter().filter(|s| !s.is_empty()) {
        if dye.test(stack) && has_dye_component(stack) {
            has_dye = true;
        } else {
            if target_stack.is_some() || !target.test(stack) {
                return None;
            }
            target_stack = Some(stack);
        }
    }
    let target_stack = target_stack?;
    has_dye.then_some(target_stack)
}

/// `MapExtendingRecipe.matches`: the full 3x3
/// grid with a `map` in the centre and `material` in the other eight cells
/// (`"###" "#x#" "###"`). The map's saved data must exist and have a scale below
/// 4 (`return data == null? false: data.scale < 4`); 26.3 dropped the
/// `isExplorationMap()` gate, so an exploration map is extendable again. Returns
/// the map.
fn map_extending_matches<'a, M: MapSource + ?Sized>(
    input: &'a CraftInput,
    map: &Ingredient,
    material: &Ingredient,
    maps: Option<&mut M>,
) -> Option<&'a ItemStack> {
    if input.grid_width != 3 || input.ingredient_count != 9 {
        return None;
    }
    for y in 0..3 {
        for x in 0..3 {
            let stack = grid_slot(input, x, y)?;
            let ingredient = if (x, y) == (1, 1) { map } else { material };
            if !ingredient.test(stack) {
                return None;
            }
        }
    }
    let centre = grid_slot(input, 1, 1)?;
    let Some(DataComponent::MapId(id)) = centre.patch.get(mc_data::components::MAP_ID) else {
        return None;
    };
    let flags = maps?.map_flags(*id)?;
    // 26.3 keeps only the scale test.
    (flags.scale < 4).then_some(centre)
}

/// `ShapelessRecipe.matches`'s bipartite half over a positioned input, for a
/// plan's ingredient list: slot count equality first, then the augmenting-path
/// matching (shared with the recipe table's shapeless check).
pub fn ingredients_match(ingredients: &[Ingredient], input: &CraftInput) -> bool {
    shapeless_matches(input, ingredients)
}

/// `Recipe.matches(input, level)` for one recipe: the produced stack when it
/// matches (`assemble` included), `None` otherwise.
pub fn matches(recipe: &Recipe, input: &CraftInput) -> Option<ItemStack> {
    // No map store here: a map-extending recipe needs one, so it never matches.
    craft_result::<dyn MapSource>(recipe, input, None)
}

/// `RecipeManager.getRecipeFor(CRAFTING, input)` — first matching recipe in
/// id order. Custom recipes (`GameRecipes`) are checked first, then the
/// vanilla table. Returns the recipe id + the produced stack. `maps` is the
/// map store the map-extending recipe reads (`MapItem.getSavedData`); `None`
/// where none is reachable, which refuses that recipe as vanilla does for
/// missing data.
pub fn find_crafting(input: &CraftInput, maps: Option<&mut dyn MapSource>) -> Option<(String, ItemStack)> {
    find_crafting_in(input, maps)
}

fn find_crafting_in<M: MapSource + ?Sized>(input: &CraftInput, mut maps: Option<&mut M>) -> Option<(String, ItemStack)> {
    if input.ingredient_count == 0 {
        return None;
    }
    // Custom plugin recipes first (`Bukkit.addRecipe` recipes take
    // precedence over datapack and vanilla tables). Zero clone via `Arc`.
    if let Some(customs) = custom_recipes_arc() {
        for r in customs.iter() {
            if let Some(stack) = craft_result(r, input, maps.as_deref_mut()) {
                return Some((r.id().to_string(), stack));
            }
        }
    }
    // Datapack crafting recipes next.
    if HAS_DATAPACK_RECIPES.load(Ordering::Relaxed) {
        let dp = datapack_recipes();
        for r in dp {
            if let Some(stack) = craft_result(&r, input, maps.as_deref_mut()) {
                return Some((r.id().to_string(), stack));
            }
        }
    }
    let all = recipes();
    let any_disabled = has_disabled_vanilla();
    // O(1) direct LUT for 1-item crafts (`count == 1`, no disabled vanilla).
    if input.ingredient_count == 1 && !any_disabled && input.items.len() == 1 {
        let item = input.items[0].item;
        if let Some(idx) = VANILLA_CRAFT_INDEX
            .single_item_lut
            .get(item.0 as usize)
            .copied()
            .flatten()
        {
            let r = &all[idx as usize];
            if let Some(stack) = craft_result(r, input, maps.as_deref_mut()) {
                return Some((r.id().to_string(), stack));
            }
        }
        return None;
    }
    // Indexed `(width, height, ingredient_count)` bucket scan preserving exact vanilla order.
    if (1..=3).contains(&input.width)
        && (1..=3).contains(&input.height)
        && (1..=9).contains(&input.ingredient_count)
    {
        let shape_idx = (input.width - 1) * 3 + (input.height - 1);
        for &idx in VANILLA_CRAFT_INDEX.buckets[shape_idx][input.ingredient_count].iter() {
            let r = &all[idx as usize];
            if any_disabled && is_vanilla_disabled(r.id()) {
                continue;
            }
            if let Some(stack) = craft_result(r, input, maps.as_deref_mut()) {
                return Some((r.id().to_string(), stack));
            }
        }
        return None;
    }
    for r in all {
        if any_disabled && is_vanilla_disabled(r.id()) {
            continue;
        }
        if let Some(stack) = craft_result(r, input, maps.as_deref_mut()) {
            return Some((r.id().to_string(), stack));
        }
    }
    None
}

/// `Recipe.assemble(input)` for a crafting recipe — the produced
/// stack, or None when the recipe does not match. Mirrors the
/// per-variant `matches` + `assemble` pair in
/// `RecipeManager.getRecipeFor`.
fn craft_result<M: MapSource + ?Sized>(r: &Recipe, input: &CraftInput, maps: Option<&mut M>) -> Option<ItemStack> {
    let result = match r {
        Recipe::Shaped { width, height, ingredients, ingredient_count, symmetrical, result, .. } => {
            if shaped_matches(input, *width, *height, ingredients, *ingredient_count, *symmetrical) {
                result.create()
            } else {
                return None;
            }
        }
        Recipe::Shapeless { ingredients, result, .. } => {
            if shapeless_matches(input, ingredients) {
                result.create()
            } else {
                return None;
            }
        }
        Recipe::Transmute { input: ing, material, material_min, material_max, add_material_count, result, .. } => {
            match transmute_matches(input, ing, material, *material_min, *material_max) {
                Some((found, material_count)) => {
                    let count = if *add_material_count {
                        material_count + result.count
                    } else {
                        result.count
                    };
                    // `TransmuteRecipe.matches`: a single-item result must change the
                    // input, judged on `computeResult(found, 0)` (no material count added).
                    if count == 1 {
                        let check = result.with_input_patch(result.count, found);
                        if check.is_empty() || crate::same_item_same_components(found, &check) {
                            return None;
                        }
                    }
                    result.with_input_patch(count, found)
                }
                None => return None,
            }
        }
        Recipe::Repair { .. } => match repair_matches(input) {
            Some((a, b)) => repair_assemble(a, b),
            None => return None,
        },
        Recipe::Imbue { source, material, result, .. } => {
            match imbue_matches(input, source, material) {
                Some(source_stack) => {
                    // `ImbueRecipe.assemble`:
                    // the result copies the source's `potion_contents`.
                    let mut res = result.create();
                    if let Some(pc) = source_stack.patch.get(mc_data::components::POTION_CONTENTS) {
                        res.patch.set(mc_data::components::POTION_CONTENTS, pc.clone());
                    }
                    res
                }
                None => return None,
            }
        }
        Recipe::Dye { target, dye, result, .. } => match dye_matches(input, target, dye) {
            // `DyeRecipe.assemble`: the result keeps the target's components
            // (`TransmuteRecipe.createWithOriginalComponents`), then its
            // `dyed_color` is re-blended with the new dyes.
            Some((target_stack, dyes)) => {
                let current = match target_stack.patch.get(mc_data::components::DYED_COLOR) {
                    Some(mc_protocol::item::DataComponent::DyedColor(rgb)) => Some(*rgb),
                    _ => None,
                };
                let mut res = result.with_input_patch(result.count, target_stack);
                if let Some(rgb) = mc_protocol::item::apply_dyes(current, &dyes) {
                    res.patch.set(mc_data::components::DYED_COLOR, mc_protocol::item::DataComponent::DyedColor(rgb));
                }
                res
            }
            None => return None,
        },
        Recipe::ShieldDecoration { banner, target, result, .. } => {
            match shield_decoration_matches(input, banner, target) {
                // `ShieldDecorationRecipe.assemble`: the shield keeps its components
                // (`TransmuteRecipe.createWithOriginalComponents`); the banner's
                // patterns are set, or removed when it has none, and its colour
                // becomes the base colour.
                Some((banner_stack, shield)) => {
                    let mut res = result.with_input_patch(result.count, shield);
                    match banner_patterns(banner_stack) {
                        Some(layers) => {
                            let layers = mc_protocol::item::DataComponent::BannerPatterns(layers.clone());
                            res.patch.set(mc_data::components::BANNER_PATTERNS, layers);
                        }
                        None => {
                            if res.patch.get(mc_data::components::BANNER_PATTERNS).is_some() {
                                res.patch.clear(mc_data::components::BANNER_PATTERNS);
                            }
                        }
                    }
                    let color = banner_color(banner_stack)?;
                    res.patch.set(mc_data::components::BASE_COLOR, mc_protocol::item::DataComponent::BaseColor(color));
                    res
                }
                None => return None,
            }
        }
        Recipe::BannerDuplicate { banner, result, .. } => match banner_duplicate_matches(input, banner) {
            // `BannerDuplicateRecipe.assemble`: the result takes the patterned
            // source banner's components (`createWithOriginalComponents`).
            Some(source) => result.with_input_patch(result.count, source),
            None => return None,
        },
        Recipe::BookCloning { source, material, allowed_generations, result, .. } => {
            match book_cloning_matches(input, source, material, allowed_generations) {
                // `BookCloningRecipe.assemble`: the result takes the book's components
                // one generation on (`craftCopy`), and the count is
                // `createWithOriginalComponents(this.result, source, count - 1)`
                // That third argument is an
                // EXTRA count, so the assembled
                // total is `result.count + (count - 1)` — with the vanilla
                // result.count of 1, N materials yield N books.
                Some((book, materials)) => {
                    let content = written_book(book)?.clone();
                    let mut res = result.with_input_patch(result.count + (materials - 1), book);
                    let copied = WrittenBookContent { generation: content.generation + 1, ..content };
                    res.patch.set(mc_data::components::WRITTEN_BOOK_CONTENT, DataComponent::WrittenBookContent(copied));
                    res
                }
                None => return None,
            }
        }
        Recipe::DecoratedPot { back, left, right, front, result, .. } => {
            match decorated_pot_matches(input, back, left, right, front) {
                // `DecoratedPotRecipe.assemble`: the back, left, right and front items
                // become the pot's `pot_decorations` on top of the result template.
                Some(stacks) => {
                    let mut res = result.create();
                    // `DecoratedPotRecipe.convertToOptional`: each side is
                    // a count-1 template of its input, the input's patch kept.
                    let decorations = stacks.map(|s| {
                        Some(mc_protocol::item::ItemStackTemplate { item: s.item.0 as i32, count: 1, patch: s.patch.clone() })
                    });
                    // `DataComponentPatch` never stores a value equal to the item's prototype: the decorated pot's
                    // prototype is four bricks (vanilla's patch is empty for a brick pot), so four bricks add nothing.
                    if !stacks.iter().all(|s| s.item.name() == "minecraft:brick" && s.patch.is_empty()) {
                        res.patch.set(mc_data::components::POT_DECORATIONS, DataComponent::PotDecorations(decorations));
                    }
                    res
                }
                None => return None,
            }
        }
        Recipe::FireworkRocket { shell, fuel, star, result, .. } => match firework_rocket_matches(input, shell, fuel, star) {
            // `FireworkRocketRecipe.assemble`: the flight duration is the fuel count,
            // and the explosions are those of the stars, in slot order.
            Some((flight_duration, stars)) => {
                let explosions: Vec<_> = stars.iter().filter_map(|s| firework_explosion(s).cloned()).collect();
                let mut res = result.create();
                // The rocket's prototype is `Fireworks(1, [])`, which a patch never stores.
                if flight_duration != 1 || !explosions.is_empty() {
                    let fireworks = mc_protocol::item::Fireworks { flight_duration, explosions };
                    res.patch.set(mc_data::components::FIREWORKS, DataComponent::Fireworks(fireworks));
                }
                res
            }
            None => return None,
        },
        Recipe::FireworkStar { shapes, trail, twinkle, fuel, dye, result, .. } => {
            if !firework_star_matches(input, shapes, trail, twinkle, fuel, dye) {
                return None;
            }
            let mut res = result.create();
            let explosion = firework_star_explosion(input, shapes, trail, twinkle, dye);
            res.patch.set(mc_data::components::FIREWORK_EXPLOSION, DataComponent::FireworkExplosion(explosion));
            res
        }
        Recipe::FireworkStarFade { dye, target, result, .. } => {
            // `FireworkStarFadeRecipe.assemble`: the target keeps its components; its
            // explosion gets the dyes' colours as fade colours.
            let Some(target_stack) = firework_fade_target(input, dye, target) else { return None };
            let fades: Vec<i32> = input.items.iter().filter(|s| !s.is_empty() && dye.test(s)).map(dye_firework_color).collect();
            let mut res = result.with_input_patch(result.count, target_stack);
            let mut explosion = firework_explosion(target_stack).cloned().unwrap_or(default_firework_explosion());
            explosion.fade_colors = fades;
            res.patch.set(mc_data::components::FIREWORK_EXPLOSION, DataComponent::FireworkExplosion(explosion));
            res
        }
        Recipe::MapExtending { map, material, result, .. } => {
            match map_extending_matches(input, map, material, maps) {
                // `MapExtendingRecipe.assemble`: the map keeps its components and is
                // marked for scaling; the server stores the scaled datum when the
                // result is taken (`MapItem.onCraftedPostProcess`).
                Some(source) => {
                    let mut res = result.with_input_patch(result.count, source);
                    let post = DataComponent::MapPostProcessing(crate::click::MAP_POST_SCALE);
                    res.patch.set(mc_data::components::MAP_POST_PROCESSING, post);
                    res
                }
                None => return None,
            }
        }
        _ => return None,
    };
    if result.is_empty() {
        return None;
    }
    Some(result)
}

/// `Recipe.getRemainingItems(input)` for the crafting recipe `recipe_id` over the trimmed grid: `(index, stack)` for
/// each slot that leaves something behind. The index is trimmed-relative (`x + y * input.width`), as the vanilla list
/// is: `CraftingInput.of` trims, and `CraftingRecipe.defaultCraftingReminder` is indexed
/// by it; `ResultSlot.onTake` maps it back with `left`/`top`.
pub fn remaining_items(recipe_id: &str, input: &CraftInput) -> Vec<(usize, ItemStack)> {
    let mut out = Vec::new();
    for y in 0..input.height {
        for x in 0..input.width {
            let stack = &input.items[x + y * input.width];
            if let Some(remainder) = slot_remainder(stack, &|s| grid_keeps(recipe_id, s)) {
                out.push((x + y * input.width, remainder));
            }
        }
    }
    out
}

/// One grid slot's remainder: the item's crafting remainder (`Item.getCraftingRemainder`), else
/// the source stack a special recipe keeps in its slot (`keeps_in_grid`, one copy), else nothing.
pub fn slot_remainder(stack: &ItemStack, keeps_in_grid: &dyn Fn(&ItemStack) -> bool) -> Option<ItemStack> {
    match crafting_remainder(stack.item) {
        Some(template) => Some(template.create()),
        None if keeps_in_grid(stack) => Some(ItemStack { count: 1, ..stack.clone() }),
        None => None,
    }
}

/// Whether a special recipe keeps `stack` in its grid slot after a craft:
/// `BannerDuplicateRecipe.getRemainingItems` keeps a patterned banner (the
/// source; `BookCloningRecipe` keeps the written book); every other recipe consumes its stacks.
pub fn grid_keeps(recipe_id: &str, stack: &ItemStack) -> bool {
    match GRID_KEEP_KINDS.get(recipe_id).copied() {
        Some(1) => banner_patterns(stack).is_some_and(|layers| !layers.is_empty()),
        Some(2) => written_book(stack).is_some(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Smithing
// ---------------------------------------------------------------------------

/// `SmithingRecipeInput` — template/base/addition.
pub struct SmithingInput<'a> {
    pub template: &'a ItemStack,
    pub base: &'a ItemStack,
    pub addition: &'a ItemStack,
}

/// `RecipeType.SMITHING` lookup (`RecipeManager.getRecipeFor(SMITHING)`).
pub fn find_smithing(input: &SmithingInput) -> Option<(TableEntry<Recipe>, ItemStack)> {
    let eval_smithing = |r: &Recipe| -> Option<ItemStack> {
        match r {
            Recipe::SmithingTransform { template, base, addition, result, .. } => {
                let t_ok = match template {
                    Some(t) => t.test(input.template),
                    None => input.template.is_empty(),
                };
                let a_ok = match addition {
                    Some(a) => a.test(input.addition),
                    None => input.addition.is_empty(),
                };
                if t_ok && base.test(input.base) && a_ok {
                    let stack = result.with_input_patch(result.count, input.base);
                    if !stack.is_empty() {
                        return Some(stack);
                    }
                }
            }
            Recipe::SmithingTrim { template, base, addition, pattern, .. } => {
                if template.test(input.template)
                    && base.test(input.base)
                    && addition.test(input.addition)
                {
                    if let Some(stack) = apply_trim(input.base, input.addition, pattern) {
                        return Some(stack);
                    }
                }
            }
            _ => {}
        }
        None
    };
    if HAS_DATAPACK_RECIPES.load(Ordering::Relaxed) {
        for r in datapack_recipes() {
            if let Some(stack) = eval_smithing(&r) {
                return Some((TableEntry::Dynamic(r), stack));
            }
        }
    }
    let all = recipes();
    let any_disabled = has_disabled_vanilla();
    for &idx in SMITHING_INDICES.iter() {
        let r = &all[idx as usize];
        if any_disabled && is_vanilla_disabled(r.id()) {
            continue;
        }
        if let Some(stack) = eval_smithing(r) {
            return Some((TableEntry::Static(r), stack));
        }
    }
    None
}

/// `SmithingTrimRecipe.applyTrim` — base copy + `trim` component when the
/// addition provides a trim material and the trim differs.
fn apply_trim(base: &ItemStack, addition: &ItemStack, pattern: &str) -> Option<ItemStack> {
    // `addition.get(PROVIDES_TRIM_MATERIAL)`:
    // a `Holder<TrimMaterial>`. A patched reference carries the wire holder id
    // (`entry_id + 1`); an item default is the registry-name string.
    let material_id = match crate::patched_id(addition, mc_data::components::PROVIDES_TRIM_MATERIAL) {
        Some(mc_protocol::item::DataComponent::ProvidesTrimMaterial(
            mc_protocol::item::Holder::Reference(holder_id),
        )) => holder_id - 1,
        Some(_) => return None,
        None => {
            let material = crate::defaults::provides_trim_material(addition.item)?;
            mc_data::synced::entry_id("minecraft:trim_material", &material)? as i32
        }
    };
    let pattern_id = mc_data::synced::entry_id("minecraft:trim_pattern", pattern)? as i32;
    // `SmithingTrimRecipe.applyTrim` writes `minecraft:trim` = `ArmorTrim{material, pattern}`
    // (`ArmorTrim.STREAM_CODEC`): two `ByteBufCodecs.holder` references, wire
    // `VarInt entry_id + 1` (`RegistryHolder::for_entry`). trim_material/trim_pattern
    // are not synced registries — entry_id() resolves the configuration-phase order.
    let trim = mc_protocol::item::ArmorTrim::reference(material_id, pattern_id);
    let mut out = base.clone();
    out.count = 1;
    out.patch.set(mc_data::components::TRIM, mc_protocol::item::DataComponent::ArmorTrim(trim));
    Some(out)
}

// ---------------------------------------------------------------------------
// Smithing property sets (`RecipePropertySet.SMITHING_TEMPLATE/BASE/ADDITION`)
// ---------------------------------------------------------------------------

/// Which smithing input slot a property set gates.
#[derive(Clone, Copy)]
pub enum SmithingProp {
    Template,
    Base,
    Addition,
}

/// `RecipePropertySet.test(stack)` — stack's item is in the union of the
/// slot's recipe ingredients (RecipeManager.buildSmithing* sets).
pub fn smithing_property_test(stack: &ItemStack, which: SmithingProp) -> bool {
    static SETS: LazyLock<[rustc_hash::FxHashSet<u16>; 3]> = LazyLock::new(|| {
        let mut sets: [rustc_hash::FxHashSet<u16>; 3] = Default::default();
        for r in recipes() {
            match r {
                Recipe::SmithingTransform { template, base, addition, .. } => {
                    if let Some(t) = template {
                        sets[0].extend(t.item_ids());
                    }
                    sets[1].extend(base.item_ids());
                    if let Some(a) = addition {
                        sets[2].extend(a.item_ids());
                    }
                }
                Recipe::SmithingTrim { template, base, addition, .. } => {
                    sets[0].extend(template.item_ids());
                    sets[1].extend(base.item_ids());
                    sets[2].extend(addition.item_ids());
                }
                _ => {}
            }
        }
        sets
    });
    let set = &SETS[which as usize];
    set.contains(&stack.item.0)
}

#[cfg(test)]
mod dye_tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::DataComponent;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    /// A dye item carrying its `DyeColor` id (`DataComponents.DYE`).
    fn dye(name: &str, color: i32) -> ItemStack {
        let mut s = stack(name);
        s.patch.set_named("dye", DataComponent::Dye(color));
        s
    }

    /// Items laid out in a 2x2 grid, then positioned like the crafting menu does.
    fn grid(items: Vec<ItemStack>) -> CraftInput {
        let mut cells = items;
        cells.resize_with(4, crate::empty_stack);
        positioned_input(2, 2, &cells).expect("2x2 grid")
    }

    fn dye_recipe(id: &str) -> &'static Recipe {
        recipes().iter().find(|r| r.id() == id).expect("dye recipe is in the table")
    }

    /// `DyeColor.RED` (id 14): texture diffuse 11546150.
    const RED: i32 = 14;
    /// `DyeColor.BLUE` (id 11): texture diffuse 3949738.
    const BLUE: i32 = 11;

    #[test]
    fn all_six_dye_recipes_load() {
        for id in [
            "minecraft:leather_boots_dyed",
            "minecraft:leather_chestplate_dyed",
            "minecraft:leather_helmet_dyed",
            "minecraft:leather_horse_armor_dyed",
            "minecraft:leather_leggings_dyed",
            "minecraft:wolf_armor_dyed",
        ] {
            assert!(matches!(dye_recipe(id), Recipe::Dye { .. }), "{id} is a crafting_dye recipe");
        }
    }

    #[test]
    fn a_dye_on_undyed_leather_takes_the_dye_colour() {
        let input = grid(vec![stack("minecraft:leather_helmet"), dye("minecraft:red_dye", RED)]);
        let out = matches(dye_recipe("minecraft:leather_helmet_dyed"), &input).expect("dye recipe matches");
        assert_eq!(out.item.0, Item::from_name("minecraft:leather_helmet").unwrap().0);
        assert_eq!(out.count, 1);
        assert!(matches!(out.patch.get_named("dyed_color"), Some(DataComponent::DyedColor(11546150))));
    }

    #[test]
    fn a_second_dye_blends_with_the_existing_colour() {
        // Red leather (`dyed_color` 11546150) + blue dye. `DyedItemColor.applyDyes`
        // averages the two diffuse colours (RGB 236/2, 114/2, 208/2 = 118, 57, 104),
        // then rescales them so the largest channel is the mean intensity (173):
        // RGB (173, 83, 152) = 11359128.
        let mut leather = stack("minecraft:leather_helmet");
        leather.patch.set_named("dyed_color", DataComponent::DyedColor(11546150));
        let input = grid(vec![leather, dye("minecraft:blue_dye", BLUE)]);
        let out = matches(dye_recipe("minecraft:leather_helmet_dyed"), &input).expect("matches");
        assert!(matches!(out.patch.get_named("dyed_color"), Some(DataComponent::DyedColor(11359128))));
    }

    #[test]
    fn the_dye_recipe_refuses_what_vanilla_refuses() {
        let helmet = dye_recipe("minecraft:leather_helmet_dyed");
        // A lone target is not a dye craft (`ingredientCount() < 2`).
        assert!(matches(helmet, &grid(vec![stack("minecraft:leather_helmet")])).is_none());
        // Two targets and no dye.
        assert!(matches(helmet, &grid(vec![stack("minecraft:leather_helmet"), stack("minecraft:leather_helmet")])).is_none());
        // A non-dye item beside the target.
        assert!(matches(helmet, &grid(vec![stack("minecraft:leather_helmet"), stack("minecraft:stone")])).is_none());
        // A plain red_dye IS a dye: `DataComponents.DYE` is one of the item's
        // DEFAULT components, so `ItemStack.has(DYE)` is true for
        // a normally obtained dye as well as for a patched one. Only an item
        // whose patch explicitly REMOVES the component stops being a dye.
        let mut stripped = stack("minecraft:red_dye");
        stripped.patch.remove_named("dye");
        assert!(
            matches(helmet, &grid(vec![stack("minecraft:leather_helmet"), stripped])).is_none(),
            "a red_dye whose patch removes `dye` is not a dye"
        );
        // Another armour piece's recipe does not take a helmet.
        let boots = dye_recipe("minecraft:leather_boots_dyed");
        assert!(matches(boots, &grid(vec![stack("minecraft:leather_helmet"), dye("minecraft:red_dye", RED)])).is_none());
    }
}

#[cfg(test)]
mod shield_tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::DataComponent;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    /// An item carrying `banner_patterns` layers, when given.
    fn with_patterns(name: &str, layers: Option<Vec<(i32, i32)>>) -> ItemStack {
        let mut s = stack(name);
        if let Some(layers) = layers {
            s.patch.set_named("banner_patterns", DataComponent::BannerPatterns(layers));
        }
        s
    }

    fn grid(items: Vec<ItemStack>) -> CraftInput {
        let mut cells = items;
        cells.resize_with(4, crate::empty_stack);
        positioned_input(2, 2, &cells).expect("2x2 grid")
    }

    fn shield_decoration() -> &'static Recipe {
        recipes()
            .iter()
            .find(|r| r.id() == "minecraft:shield_decoration")
            .expect("shield decoration is in the table")
    }

    #[test]
    fn the_banner_patterns_and_colour_move_onto_the_shield() {
        // `DyeColor.RED` is id 14: the base colour follows the banner item's colour.
        let input = grid(vec![
            with_patterns("minecraft:red_banner", Some(vec![(0, 1)])),
            stack("minecraft:shield"),
        ]);
        let out = matches(shield_decoration(), &input).expect("shield decoration matches");
        assert_eq!(out.item.0, Item::from_name("minecraft:shield").unwrap().0);
        assert!(matches!(
            out.patch.get_named("banner_patterns"),
            Some(DataComponent::BannerPatterns(layers)) if layers == &vec![(0, 1)]
        ));
        assert!(matches!(out.patch.get_named("base_color"), Some(DataComponent::BaseColor(14))));
    }

    #[test]
    fn a_plain_banner_sets_the_colour_and_leaves_no_patterns() {
        // `DyeColor.BLUE` is id 11; the banner has no patterns to copy.
        let input = grid(vec![with_patterns("minecraft:blue_banner", None), stack("minecraft:shield")]);
        let out = matches(shield_decoration(), &input).expect("shield decoration matches");
        assert!(out.patch.get_named("banner_patterns").is_none());
        assert!(matches!(out.patch.get_named("base_color"), Some(DataComponent::BaseColor(11))));
    }

    #[test]
    fn the_shield_decoration_refuses_what_vanilla_refuses() {
        let recipe = shield_decoration();
        // A lone banner: exactly two items are required.
        assert!(matches(recipe, &grid(vec![stack("minecraft:red_banner")])).is_none());
        // Two banners and no shield.
        assert!(matches(recipe, &grid(vec![stack("minecraft:red_banner"), stack("minecraft:blue_banner")])).is_none());
        // A shield that already carries patterns is not a clear target.
        let decorated = with_patterns("minecraft:shield", Some(vec![(0, 1)]));
        assert!(matches(recipe, &grid(vec![stack("minecraft:red_banner"), decorated])).is_none());
        // A non-shield target.
        assert!(matches(recipe, &grid(vec![stack("minecraft:red_banner"), stack("minecraft:stone")])).is_none());
    }
}

#[cfg(test)]
mod banner_duplicate_tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::DataComponent;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    fn with_patterns(name: &str, layers: Option<Vec<(i32, i32)>>) -> ItemStack {
        let mut s = stack(name);
        if let Some(layers) = layers {
            s.patch.set_named("banner_patterns", DataComponent::BannerPatterns(layers));
        }
        s
    }

    fn cells(items: Vec<ItemStack>) -> Vec<ItemStack> {
        let mut cells = items;
        cells.resize_with(4, crate::empty_stack);
        cells
    }

    fn grid_input(items: Vec<ItemStack>) -> CraftInput {
        positioned_input(2, 2, &cells(items)).expect("2x2 grid")
    }

    fn duplicate() -> &'static Recipe {
        recipes()
            .iter()
            .find(|r| r.id() == "minecraft:red_banner_duplicate")
            .expect("red banner duplicate is in the table")
    }

    #[test]
    fn the_patterned_banner_is_copied_whatever_the_slot_order() {
        let layers = vec![(0, 1), (5, 3)];
        let out = matches(duplicate(), &grid_input(vec![stack("minecraft:red_banner"), with_patterns("minecraft:red_banner", Some(layers.clone()))]))
            .expect("banner duplicate matches");
        assert_eq!(out.item.0, Item::from_name("minecraft:red_banner").unwrap().0);
        assert!(matches!(
            out.patch.get_named("banner_patterns"),
            Some(DataComponent::BannerPatterns(got)) if got == &layers
        ));
    }

    #[test]
    fn only_the_patterned_banner_stays_in_the_grid() {
        assert!(grid_keeps("minecraft:red_banner_duplicate", &with_patterns("minecraft:red_banner", Some(vec![(0, 1)]))));
        assert!(!grid_keeps("minecraft:red_banner_duplicate", &stack("minecraft:red_banner")));
        // Not a banner-duplicate recipe: nothing is kept.
        assert!(!grid_keeps("minecraft:shield_decoration", &with_patterns("minecraft:red_banner", Some(vec![(0, 1)]))));
    }

    #[test]
    fn a_craft_uses_up_the_plain_banner_and_keeps_the_source() {
        let source = with_patterns("minecraft:red_banner", Some(vec![(0, 1)]));
        let items = cells(vec![stack("minecraft:red_banner"), source]);
        let input = positioned_input(2, 2, &items).expect("2x2 grid");
        let remaining = remaining_items("minecraft:red_banner_duplicate", &input);
        assert!(remaining.iter().all(|(index, _)| *index != 0), "the plain banner is consumed");
        assert_eq!(remaining.iter().find(|(index, _)| *index == 1).map(|(_, s)| s.count), Some(1), "the patterned banner stays");
    }

    #[test]
    fn banner_duplicate_refuses_what_vanilla_refuses() {
        let recipe = duplicate();
        // Two plain banners: no source.
        assert!(matches(recipe, &grid_input(vec![stack("minecraft:red_banner"), stack("minecraft:red_banner")])).is_none());
        // Two patterned banners: no target.
        let patterned = || with_patterns("minecraft:red_banner", Some(vec![(0, 1)]));
        assert!(matches(recipe, &grid_input(vec![patterned(), patterned()])).is_none());
        // A different colour.
        assert!(matches(recipe, &grid_input(vec![stack("minecraft:blue_banner"), patterned()])).is_none());
        // Seven layers is over the six-layer limit.
        let seven = with_patterns("minecraft:red_banner", Some(vec![(0, 1); 7]));
        assert!(matches(recipe, &grid_input(vec![stack("minecraft:red_banner"), seven])).is_none());
        // A lone banner.
        assert!(matches(recipe, &grid_input(vec![stack("minecraft:red_banner")])).is_none());
    }
}

#[cfg(test)]
mod book_cloning_tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::Filterable;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    /// A written book at `generation` (`WrittenBookContent`).
    fn written(generation: i32) -> ItemStack {
        let mut s = stack("minecraft:written_book");
        s.patch.set_named(
            "written_book_content",
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable { raw: "Log".to_string(), filtered: None },
                author: "Steve".to_string(),
                generation,
                pages: Vec::new(),
                resolved: true,
            }),
        );
        s
    }

    fn grid_input(items: Vec<ItemStack>) -> CraftInput {
        let mut cells = items;
        cells.resize_with(4, crate::empty_stack);
        positioned_input(2, 2, &cells).expect("2x2 grid")
    }

    fn cloning() -> &'static Recipe {
        recipes().iter().find(|r| r.id() == "minecraft:book_cloning").expect("book cloning is in the table")
    }

    fn generation_of(out: &ItemStack) -> Option<i32> {
        match out.patch.get_named("written_book_content") {
            Some(DataComponent::WrittenBookContent(content)) => Some(content.generation),
            _ => None,
        }
    }

    #[test]
    fn a_copy_is_one_generation_on_and_one_item_per_material() {
        let input = grid_input(vec![written(0), stack("minecraft:writable_book"), stack("minecraft:writable_book")]);
        let out = matches(cloning(), &input).expect("book cloning matches");
        assert_eq!(out.item.0, Item::from_name("minecraft:written_book").unwrap().0);
        assert_eq!(out.count, 2, "one copy per writable book");
        assert_eq!(generation_of(&out), Some(1));
    }

    #[test]
    fn a_copy_of_generation_one_is_allowed_and_gives_generation_two() {
        let out = matches(cloning(), &grid_input(vec![written(1), stack("minecraft:writable_book")])).expect("matches");
        assert_eq!(out.count, 1);
        assert_eq!(generation_of(&out), Some(2));
    }

    #[test]
    fn book_cloning_refuses_what_vanilla_refuses() {
        let recipe = cloning();
        // Generation 2 (a copy of a copy) and 3 (tattered) are outside the default 0..=1.
        assert!(matches(recipe, &grid_input(vec![written(2), stack("minecraft:writable_book")])).is_none());
        assert!(matches(recipe, &grid_input(vec![written(3), stack("minecraft:writable_book")])).is_none());
        // Two books.
        assert!(matches(recipe, &grid_input(vec![written(0), written(0)])).is_none());
        // A book with no material.
        assert!(matches(recipe, &grid_input(vec![written(0)])).is_none());
        // A non-material item beside the book.
        assert!(matches(recipe, &grid_input(vec![written(0), stack("minecraft:stone")])).is_none());
        // A book without written content is not a source.
        assert!(matches(recipe, &grid_input(vec![stack("minecraft:written_book"), stack("minecraft:writable_book")])).is_none());
    }

    #[test]
    fn only_the_written_book_stays_in_the_grid() {
        assert!(grid_keeps("minecraft:book_cloning", &written(0)));
        assert!(!grid_keeps("minecraft:book_cloning", &stack("minecraft:writable_book")));
    }

    #[test]
    fn allowed_generations_parse_like_minmax_ints() {
        assert_eq!(parse_generations(None), Some(0..=1), "DEFAULT_BOOK_GENERATION_RANGES");
        assert_eq!(parse_generations(Some(&serde_json::json!(2))), Some(2..=2));
        assert_eq!(parse_generations(Some(&serde_json::json!({ "min": 1 }))), Some(1..=i32::MAX));
        assert_eq!(parse_generations(Some(&serde_json::json!("x"))), None);
    }
}

#[cfg(test)]
mod decorated_pot_tests {
    use super::*;
    use mc_data::item::Item;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    /// A full 3x3 crafting grid, row-major, with `cells` (index, stack) filled in.
    fn grid3(cells: &[(usize, ItemStack)]) -> CraftInput {
        let mut items = vec![crate::empty_stack(); 9];
        for (i, s) in cells {
            items[*i] = s.clone();
        }
        positioned_input(3, 3, &items).expect("3x3 grid")
    }

    fn pot() -> &'static Recipe {
        recipes().iter().find(|r| r.id() == "minecraft:decorated_pot").expect("decorated pot is in the table")
    }

    fn decorations(out: &ItemStack) -> Option<[Option<i32>; 4]> {
        match out.patch.get_named("pot_decorations") {
            Some(DataComponent::PotDecorations(d)) => Some(d.each_ref().map(|side| side.as_ref().map(|t| t.item))),
            _ => None,
        }
    }

    fn item_id(name: &str) -> Option<i32> {
        Some(Item::from_name(name).unwrap().0 as i32)
    }

    #[test]
    fn the_back_left_right_and_front_items_become_the_pot_decorations() {
        // Slots: back 1 (top middle), left 3, right 5, front 7 (bottom middle).
        let input = grid3(&[
            (1, stack("minecraft:angler_pottery_sherd")),
            (3, stack("minecraft:brick")),
            (5, stack("minecraft:brick")),
            (7, stack("minecraft:arms_up_pottery_sherd")),
        ]);
        let out = matches(pot(), &input).expect("decorated pot matches");
        assert_eq!(out.item.0, Item::from_name("minecraft:decorated_pot").unwrap().0);
        assert_eq!(
            decorations(&out),
            Some([
                item_id("minecraft:angler_pottery_sherd"),
                item_id("minecraft:brick"),
                item_id("minecraft:brick"),
                item_id("minecraft:arms_up_pottery_sherd"),
            ])
        );
    }

    #[test]
    fn a_sherd_in_a_stack_becomes_a_count_one_template() {
        // `DecoratedPotRecipe.convertToOptional`: the
        // side is a count-1 template of the input, whatever count the slot held.
        let mut back = stack("minecraft:angler_pottery_sherd");
        back.count = 3;
        let input = grid3(&[
            (1, back),
            (3, stack("minecraft:brick")),
            (5, stack("minecraft:brick")),
            (7, stack("minecraft:arms_up_pottery_sherd")),
        ]);
        let out = matches(pot(), &input).expect("decorated pot matches");
        match out.patch.get_named("pot_decorations") {
            Some(DataComponent::PotDecorations(d)) => assert_eq!(d[0].as_ref().map(|t| t.count), Some(1)),
            other => panic!("pot_decorations missing: {other:?}"),
        }
    }

    #[test]
    fn decorated_pot_refuses_what_vanilla_refuses() {
        let recipe = pot();
        let brick = || stack("minecraft:brick");
        // A side is empty: all four sides are required.
        assert!(matches(recipe, &grid3(&[(1, brick()), (3, brick()), (5, brick())])).is_none());
        // A fifth item in a corner.
        assert!(matches(recipe, &grid3(&[(0, brick()), (1, brick()), (3, brick()), (5, brick()), (7, brick())])).is_none());
        // A non-ingredient on a side.
        assert!(matches(recipe, &grid3(&[(1, stack("minecraft:stone")), (3, brick()), (5, brick()), (7, brick())])).is_none());
        // The 2x2 player grid is never a decorated pot (vanilla needs a 3x3 grid).
        let two_by_two = positioned_input(2, 2, &[brick(), brick(), brick(), brick()]).expect("2x2 grid");
        assert!(matches(recipe, &two_by_two).is_none());
    }
}

#[cfg(test)]
mod firework_tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::FireworkExplosion;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    fn dye(name: &str, color: i32) -> ItemStack {
        let mut s = stack(name);
        s.patch.set_named("dye", DataComponent::Dye(color));
        s
    }

    /// A firework star carrying `explosion` (`FIREWORK_EXPLOSION`).
    fn star(explosion: FireworkExplosion) -> ItemStack {
        let mut s = stack("minecraft:firework_star");
        s.patch.set_named("firework_explosion", DataComponent::FireworkExplosion(explosion));
        s
    }

    fn explosion(shape: i32, colors: Vec<i32>) -> FireworkExplosion {
        FireworkExplosion { shape, colors, fade_colors: Vec::new(), has_trail: false, has_twinkle: false }
    }

    fn grid(items: Vec<ItemStack>) -> CraftInput {
        let mut cells = items;
        cells.resize_with(9, crate::empty_stack);
        positioned_input(3, 3, &cells).expect("3x3 grid")
    }

    fn recipe(id: &str) -> &'static Recipe {
        recipes().iter().find(|r| r.id() == id).unwrap_or_else(|| panic!("{id} is in the table"))
    }

    fn fireworks_of(out: &ItemStack) -> Option<(i32, Vec<FireworkExplosion>)> {
        match out.patch.get_named("fireworks") {
            Some(DataComponent::Fireworks(f)) => Some((f.flight_duration, f.explosions.clone())),
            _ => None,
        }
    }

    fn explosion_of(out: &ItemStack) -> Option<FireworkExplosion> {
        match out.patch.get_named("firework_explosion") {
            Some(DataComponent::FireworkExplosion(e)) => Some(e.clone()),
            _ => None,
        }
    }

    /// `DyeColor.RED.getFireworkColor()` (id 14) and `BLUE` (id 11).
    const RED_FIREWORK: i32 = 11743532;
    const BLUE_FIREWORK: i32 = 2437522;

    #[test]
    fn a_rocket_takes_its_flight_from_the_fuel_and_its_explosions_from_the_stars() {
        let red = explosion(2, vec![RED_FIREWORK]);
        let input = grid(vec![
            stack("minecraft:paper"),
            stack("minecraft:gunpowder"),
            stack("minecraft:gunpowder"),
            star(red.clone()),
        ]);
        let out = matches(recipe("minecraft:firework_rocket"), &input).expect("rocket matches");
        // The recipe's result is three rockets (`firework_rocket.json`).
        assert_eq!(out.count, 3);
        assert_eq!(fireworks_of(&out), Some((2, vec![red])));
    }

    #[test]
    fn a_rocket_refuses_no_fuel_too_much_fuel_two_shells_and_other_items() {
        let rocket = recipe("minecraft:firework_rocket");
        let paper = || stack("minecraft:paper");
        let fuel = || stack("minecraft:gunpowder");
        assert!(matches(rocket, &grid(vec![paper(), star(explosion(0, vec![]))])).is_none(), "no fuel");
        assert!(matches(rocket, &grid(vec![paper(), fuel(), fuel(), fuel(), fuel()])).is_none(), "four fuel");
        assert!(matches(rocket, &grid(vec![paper(), paper(), fuel()])).is_none(), "two shells");
        assert!(matches(rocket, &grid(vec![paper(), fuel(), stack("minecraft:stone")])).is_none(), "not a star");
    }

    #[test]
    fn a_star_takes_its_shape_trail_twinkle_and_dye_colours() {
        let input = grid(vec![
            stack("minecraft:gunpowder"),
            dye("minecraft:red_dye", 14),
            dye("minecraft:blue_dye", 11),
            stack("minecraft:fire_charge"),
            stack("minecraft:diamond"),
            stack("minecraft:glowstone_dust"),
        ]);
        let out = matches(recipe("minecraft:firework_star"), &input).expect("star matches");
        let got = explosion_of(&out).expect("explosion set");
        assert_eq!(got.shape, 1, "fire charge is a large ball");
        assert_eq!(got.colors, vec![RED_FIREWORK, BLUE_FIREWORK]);
        assert!(got.has_trail && got.has_twinkle);
        assert!(got.fade_colors.is_empty());
    }

    #[test]
    fn a_star_without_a_shape_is_a_small_ball_and_refuses_no_dye_or_two_shapes() {
        let star_recipe = recipe("minecraft:firework_star");
        let plain = matches(
            star_recipe,
            &grid(vec![stack("minecraft:gunpowder"), dye("minecraft:red_dye", 14)]),
        )
        .expect("star matches");
        assert_eq!(explosion_of(&plain).expect("explosion").shape, 0, "small ball");
        // Gunpowder without a dye is no star.
        assert!(matches(star_recipe, &grid(vec![stack("minecraft:gunpowder"), stack("minecraft:diamond")])).is_none());
        // Two shapes.
        let two = grid(vec![
            stack("minecraft:gunpowder"),
            dye("minecraft:red_dye", 14),
            stack("minecraft:fire_charge"),
            stack("minecraft:gold_nugget"),
        ]);
        assert!(matches(star_recipe, &two).is_none());
    }

    #[test]
    fn a_fade_adds_the_dyes_as_fade_colours_and_keeps_the_star() {
        let target = star(explosion(2, vec![1]));
        let input = grid(vec![target, dye("minecraft:red_dye", 14), dye("minecraft:blue_dye", 11)]);
        let out = matches(recipe("minecraft:firework_star_fade"), &input).expect("fade matches");
        assert_eq!(out.item.0, Item::from_name("minecraft:firework_star").unwrap().0);
        let got = explosion_of(&out).expect("explosion set");
        assert_eq!((got.shape, got.colors), (2, vec![1]), "the star's own shape and colours stay");
        assert_eq!(got.fade_colors, vec![RED_FIREWORK, BLUE_FIREWORK]);
    }

    #[test]
    fn a_fade_refuses_no_target_two_targets_or_no_dye() {
        let fade = recipe("minecraft:firework_star_fade");
        let target = || star(explosion(0, vec![]));
        assert!(matches(fade, &grid(vec![dye("minecraft:red_dye", 14), stack("minecraft:stone")])).is_none(), "no target");
        assert!(matches(fade, &grid(vec![target(), target(), dye("minecraft:red_dye", 14)])).is_none(), "two targets");
        assert!(matches(fade, &grid(vec![target(), stack("minecraft:paper")])).is_none(), "no dye");
    }
}

#[cfg(test)]
mod smithing_trim_tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::{ArmorTrim, DataComponent, Holder};

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    /// `SmithingTrimRecipe.applyTrim` reads `PROVIDES_TRIM_MATERIAL` as a
    /// `Holder<TrimMaterial>`, including an
    /// item-patch override; it is not an Identifier component.
    #[test]
    fn a_patched_trim_material_holder_is_applied() {
        let base = stack("minecraft:diamond_chestplate");
        let mut addition = stack("minecraft:stone");
        let material_id = mc_data::synced::entry_id("minecraft:trim_material", "minecraft:amethyst").unwrap() as i32;
        addition.patch.set_named(
            "provides_trim_material",
            DataComponent::ProvidesTrimMaterial(Holder::reference_entry(material_id)),
        );
        let out = apply_trim(&base, &addition, "minecraft:bolt").expect("trim applies");
        assert_eq!(out.count, 1);
        match out.patch.get_named("trim") {
            Some(DataComponent::ArmorTrim(ArmorTrim { material, pattern, .. })) => {
                assert_eq!(material.entry_id(), material_id);
                assert_eq!(pattern.entry_id(), mc_data::synced::entry_id("minecraft:trim_pattern", "minecraft:bolt").unwrap() as i32);
            }
            other => panic!("trim component missing: {other:?}"),
        }
    }
}


#[cfg(test)]
mod map_extending_tests {
    use super::*;
    use crate::click::{MapFlags, MapSource};
    use mc_data::item::Item;

    /// A map store holding one datum (or none), with the flags the test chooses.
    struct Maps(Option<MapFlags>);

    impl MapSource for Maps {
        fn map_flags(&mut self, _map_id: i32) -> Option<MapFlags> {
            self.0
        }
        fn crafted_post_process(&mut self, _stack: &mut ItemStack) {}
    }

    fn flags(scale: u8) -> MapFlags {
        MapFlags { locked: false, scale }
    }

    fn paper() -> ItemStack {
        ItemStack { item: Item::from_name("minecraft:paper").unwrap(), count: 1, patch: Default::default() }
    }

    /// A filled map with `map_id` `id`.
    fn filled_map(id: i32) -> ItemStack {
        let mut s = ItemStack { item: Item::from_name("minecraft:filled_map").unwrap(), count: 1, patch: Default::default() };
        s.patch.set_named("map_id", DataComponent::MapId(id));
        s
    }

    /// The 3x3 ring: the map in the centre, paper in the other eight cells.
    fn ring() -> Vec<ItemStack> {
        let mut cells: Vec<ItemStack> = (0..9).map(|_| paper()).collect();
        cells[4] = filled_map(7);
        cells
    }

    fn grid(cells: Vec<ItemStack>) -> CraftInput {
        positioned_input(3, 3, &cells).expect("3x3 grid")
    }

    #[test]
    fn a_map_ringed_with_paper_extends_to_a_scaled_copy() {
        let mut maps = Maps(Some(flags(1)));
        let (id, out) = find_crafting(&grid(ring()), Some(&mut maps)).expect("map extending matches");
        assert_eq!(id, "minecraft:map_extending");
        assert_eq!(out.item.0, Item::from_name("minecraft:filled_map").unwrap().0);
        assert!(matches!(out.patch.get_named("map_id"), Some(DataComponent::MapId(7))), "the map keeps its id");
        assert!(matches!(
            out.patch.get_named("map_post_processing"),
            Some(DataComponent::MapPostProcessing(post)) if *post == crate::click::MAP_POST_SCALE
        ));
    }

    #[test]
    fn map_extending_refuses_what_vanilla_refuses() {
        let extends = |maps: Option<&mut dyn MapSource>, cells: Vec<ItemStack>| {
            find_crafting(&grid(cells), maps).is_some_and(|(id, _)| id == "minecraft:map_extending")
        };
        // Scale 4 is the largest a map may reach.
        assert!(!extends(Some(&mut Maps(Some(flags(4)))), ring()), "scale 4");
        // 26.3 has no `isExplorationMap()` gate: a scale-1 map IS extendable whatever it points at.
        assert!(extends(Some(&mut Maps(Some(flags(1)))), ring()), "scale 1");
        // No saved datum for the map.
        assert!(!extends(Some(&mut Maps(None)), ring()), "no datum");
        // No map store is reachable at all (`MapItem.getSavedData` is null).
        assert!(!extends(None, ring()), "no store");
        // A ring with a missing cell.
        let mut short = ring();
        short[0] = crate::empty_stack();
        assert!(!extends(Some(&mut Maps(Some(flags(1)))), short), "a missing ring cell");
    }
}

#[cfg(test)]
mod corpus_guard_tests {
    use super::*;
    use std::collections::HashSet;

    /// Every vanilla crafting and smithing recipe must be served by the table and must
    /// parse to a known variant. The table used to drop the special recipes without an
    /// error (`parse_recipe` fell through to `None`), so this fails on that kind of gap.
    fn vanilla_recipe_corpus_dir() -> std::path::PathBuf {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let primary = root.join(".vanilla/generated/data/minecraft/recipe");
        if primary.is_dir() {
            primary
        } else {
            root.join(".vanilla-cache").join(mc_data::GAME_VERSION).join("generated/data/minecraft/recipe")
        }
    }

    #[test]
    fn every_vanilla_crafting_and_smithing_recipe_is_served_and_parses() {
        let dir = vanilla_recipe_corpus_dir();
        let table: HashSet<&str> = recipes().iter().map(Recipe::id).collect();
        let mut checked = 0usize;
        let mut missing = Vec::new();
        let mut unparsed = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("vanilla 26.3 recipe corpus missing (run `cargo run -p beichen-vanilla-extract -- extract --accept-eula`)") {
            let path = entry.expect("readable directory entry").path();
            // `recipe/brewing/` (26.3) is a directory of the `minecraft:brewing` family, not a
            // crafting/smithing recipe. `brewing::tests::every_vanilla_brewing_recipe_file_is_served_by_the_table`
            // serves it; the `is_file` gate skips the directory here.
            if !path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("readable recipe file");
            let json: serde_json::Value = serde_json::from_str(&text).expect("recipe file is JSON");
            let ty = json["type"].as_str().unwrap_or_default().to_string();
            let family = ty.strip_prefix("minecraft:").unwrap_or(&ty);
            if !(family.starts_with("crafting_") || family.starts_with("smithing_")) {
                continue;
            }
            checked += 1;
            let id = format!("minecraft:{}", path.file_stem().expect("file stem").to_string_lossy());
            if !table.contains(id.as_str()) {
                missing.push(format!("{id} ({ty})"));
                continue;
            }
            let mut v = json.clone();
            v["_id"] = serde_json::Value::String(id.clone());
            if parse_recipe(&v).is_none() {
                unparsed.push(format!("{id} ({ty})"));
            }
        }
        assert_eq!(checked, recipes().len(), "the table holds exactly the corpus crafting and smithing recipes");
        assert!(missing.is_empty(), "vanilla recipes the table does not serve: {missing:?}");
        assert!(unparsed.is_empty(), "served recipes with no known variant: {unparsed:?}");
    }

    /// The cooking tables (`smelting`, `blasting`, `smoking`, `campfire_cooking`) and the
    /// stonecutting table must hold exactly the corpus recipes of those types, in both
    /// directions: a served recipe vanilla lacks is as wrong as a dropped one.
    #[test]
    fn every_vanilla_cooking_and_stonecutting_recipe_is_served() {
        let dir = vanilla_recipe_corpus_dir();
        let mut cooking_ids: HashSet<String> = HashSet::new();
        let mut stonecut_ids: HashSet<String> = HashSet::new();
        for entry in std::fs::read_dir(&dir).expect("vanilla 26.3 recipe corpus missing (run `cargo run -p beichen-vanilla-extract -- extract --accept-eula`)") {
            let path = entry.expect("readable directory entry").path();
            if !path.is_file() {
                continue; // `recipe/brewing/` — the 26.3 brewing family, not a cooking recipe.
            }
            let json: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("readable recipe file")).expect("recipe file is JSON");
            let ty = json["type"].as_str().unwrap_or_default();
            let id = format!("minecraft:{}", path.file_stem().expect("file stem").to_string_lossy());
            match ty.strip_prefix("minecraft:").unwrap_or(ty) {
                "smelting" | "blasting" | "smoking" | "campfire_cooking" => {
                    cooking_ids.insert(id);
                }
                "stonecutting" => {
                    stonecut_ids.insert(id);
                }
                _ => {}
            }
        }
        assert!(!cooking_ids.is_empty() && !stonecut_ids.is_empty(), "the corpus has both families");
        let served_cooking: HashSet<String> = crate::cooking::recipes().iter().map(|r| r.id.to_string()).collect();
        let served_stonecut: HashSet<String> = crate::stonecutting::recipes().iter().map(|r| r.id.to_string()).collect();
        let diff = |want: &HashSet<String>, have: &HashSet<String>| {
            let mut missing: Vec<String> = want.difference(have).cloned().collect();
            let mut extra: Vec<String> = have.difference(want).cloned().collect();
            missing.sort();
            extra.sort();
            (missing, extra)
        };
        let (missing, extra) = diff(&cooking_ids, &served_cooking);
        assert!(missing.is_empty() && extra.is_empty(), "cooking: missing {missing:?}, extra {extra:?}");
        let (missing, extra) = diff(&stonecut_ids, &served_stonecut);
        assert!(missing.is_empty() && extra.is_empty(), "stonecutting: missing {missing:?}, extra {extra:?}");
    }
}

#[cfg(test)]
mod uhc_staples {
    use super::*;

    fn stack_for(name: &str) -> ItemStack {
        ItemStack {
            item: mc_data::item::Item::from_name(name).unwrap_or_else(|| panic!("{name} exists")),
            count: 1,
            patch: Default::default(),
        }
    }

    fn empty() -> ItemStack {
        ItemStack { item: mc_data::item::Item(0), count: 0, patch: Default::default() }
    }

    fn grid_3x3(items: Vec<ItemStack>) -> CraftInput {
        let mut cells = items;
        cells.resize_with(9, empty);
        positioned_input(3, 3, &cells).expect("3x3 grid")
    }

    /// The golden apple: 8 gold ingots around one apple
    /// (`data/minecraft/recipe/golden_apple.json`'s `###/#X#/###`). UHC's
    /// healing item, so an off-by-one in the pattern is a game-breaking bug.
    #[test]
    fn golden_apple_is_eight_ingots_around_an_apple() {
        let ingot = stack_for("minecraft:gold_ingot");
        let apple = stack_for("minecraft:apple");
        let g = grid_3x3(vec![
            ingot.clone(), ingot.clone(), ingot.clone(),
            ingot.clone(), apple.clone(), ingot.clone(),
            ingot.clone(), ingot.clone(), ingot.clone(),
        ]);
        let out = find_crafting(&g, None).expect("crafts").1;
        assert_eq!(out.item.name(), "minecraft:golden_apple");
        assert_eq!(out.count, 1);

        // One ingot missing -> no craft.
        let mut hole_items = vec![
            ingot.clone(), ingot.clone(), ingot.clone(),
            ingot.clone(), apple.clone(), ingot.clone(),
            ingot.clone(), ingot.clone(), ingot.clone(),
        ];
        hole_items[0] = empty();
        let hole = grid_3x3(hole_items);
        let got = find_crafting(&hole, None);
        assert!(
            got.as_ref().map(|(_, s)| s.item.name()) != Some("minecraft:golden_apple"),
            "seven ingots must not craft a golden apple (got {got:?})"
        );
        // The apple in the middle is mandatory.
        let no_apple = grid_3x3(vec![
            ingot.clone(), ingot.clone(), ingot.clone(),
            ingot.clone(), ingot.clone(), ingot.clone(),
            ingot.clone(), ingot.clone(), ingot.clone(),
        ]);
        let got = find_crafting(&no_apple, None);
        assert!(
            got.as_ref().map(|(_, s)| s.item.name()) != Some("minecraft:golden_apple"),
            "gold alone is not a golden apple (got {got:?})"
        );
    }
}

#[cfg(test)]
mod transmute_material_count_tests {
    use super::*;

    /// Parses a `crafting_transmute` recipe whose `material_count` is `material_count`
    /// (`None` leaves the field absent) and returns its `(min, max)` bounds.
    fn material_bounds(material_count: Option<serde_json::Value>) -> (i32, i32) {
        let mut v = serde_json::json!({
            "_id": "t",
            "type": "minecraft:crafting_transmute",
            "input": "minecraft:stone",
            "material": "minecraft:gold_ingot",
            "result": "minecraft:diamond",
        });
        if let Some(mc) = material_count {
            v["material_count"] = mc;
        }
        match parse_recipe(&v) {
            Some(Recipe::Transmute { material_min, material_max, .. }) => (material_min, material_max),
            _ => panic!("the transmute recipe did not parse"),
        }
    }

    /// An absent `material_count` is `DEFAULT_MATERIAL_COUNT = Ints.exactly(1)`
    /// min 1, max 1.
    #[test]
    fn absent_material_count_is_exactly_one() {
        assert_eq!(material_bounds(None), (1, 1));
    }

    /// A bare number is `Ints.exactly(n)`.
    #[test]
    fn a_plain_number_is_exact() {
        assert_eq!(material_bounds(Some(serde_json::json!(3))), (3, 3));
    }

    /// With only `min`, `max` is `orElse(8)`, not `min`.
    #[test]
    fn min_only_caps_max_at_eight() {
        assert_eq!(material_bounds(Some(serde_json::json!({ "min": 2 }))), (2, 8));
    }

    /// With only `max`, `min` is `orElse(1)`.
    #[test]
    fn max_only_floors_min_at_one() {
        assert_eq!(material_bounds(Some(serde_json::json!({ "max": 5 }))), (1, 5));
    }
}

#[cfg(test)]
mod disabled_vanilla_tests {
    use super::*;

    fn stack(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() }
    }

    /// The vanilla `minecraft:recovery_compass` grid (`SSS / SCS / SSS` —
    /// echo shards around a compass; `assets/recipes.json`).
    fn recovery_compass_grid() -> CraftInput {
        let cells = vec![
            stack("minecraft:echo_shard"), stack("minecraft:echo_shard"), stack("minecraft:echo_shard"),
            stack("minecraft:echo_shard"), stack("minecraft:compass"), stack("minecraft:echo_shard"),
            stack("minecraft:echo_shard"), stack("minecraft:echo_shard"), stack("minecraft:echo_shard"),
        ];
        positioned_input(3, 3, &cells).expect("3x3 grid")
    }

    /// `Bukkit.removeRecipe(NamespacedKey.minecraft("recovery_compass"))`
    /// the vanilla recipe stops matching, the
    /// restore (`RecipeManager.addRecipe(original)`) brings it back,
    /// and an empty disabled set (the normal case) changes nothing.
    #[test]
    fn disabling_a_vanilla_recipe_hides_it_until_restored() {
        let id = "minecraft:recovery_compass";
        let grid = recovery_compass_grid();
        // Baseline: the vanilla recipe matches.
        assert_eq!(find_crafting(&grid, None).map(|(id, _)| id).as_deref(), Some(id));
        assert!(!is_vanilla_disabled(id), "nothing disabled by default");

        disable_vanilla(id);
        assert!(is_vanilla_disabled(id));
        assert!(disabled_vanilla().iter().any(|d| d == id));
        assert_eq!(find_crafting(&grid, None), None, "a removed vanilla recipe does not craft");

        enable_vanilla(id);
        assert!(!is_vanilla_disabled(id));
        assert_eq!(find_crafting(&grid, None).map(|(id, _)| id).as_deref(), Some(id), "restored");

        // `clear_custom_recipes` is the per-match reset: it restores everything.
        disable_vanilla(id);
        clear_custom_recipes();
        assert!(disabled_vanilla().is_empty(), "the reset restores every hidden recipe");
        assert_eq!(find_crafting(&grid, None).map(|(id, _)| id).as_deref(), Some(id));
    }
}

#[cfg(test)]
mod suspicious_stew_tests {
    use super::*;
    use mc_protocol::item::DataComponent;

    /// The stew writer produces the typed `SuspiciousStewEffects` variant with the
    /// plain registry id (no +1), the shape the wire decoder and `/give` also produce.
    #[test]
    fn suspicious_stew_component_is_the_typed_variant() {
        let regeneration = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:regeneration").unwrap();
        let component = suspicious_stew_component(&[("minecraft:regeneration".into(), 160)]).unwrap();
        assert_eq!(component, DataComponent::SuspiciousStewEffects(vec![(regeneration, 160)]));
    }

    #[test]
    fn unknown_effect_yields_no_component() {
        assert!(suspicious_stew_component(&[("minecraft:not_an_effect".into(), 160)]).is_none());
    }
}

#[cfg(test)]
mod repair_and_pick_all_26_3_tests {
    use super::*;
    use mc_data::item::Item;
    use mc_data::math::BlockPos;
    use mc_protocol::item::DataComponent;

    fn tool(name: &str, count: i32, damage: i32) -> ItemStack {
        let mut s = ItemStack { item: Item::from_name(name).expect("item"), count, patch: Default::default() };
        if damage > 0 {
            s.patch.set_named("damage", DataComponent::Int(damage));
        }
        s
    }

    fn pair_input(a: ItemStack, b: ItemStack) -> CraftInput {
        let mut cells = vec![a, b];
        cells.resize(9, crate::empty_stack());
        positioned_input(3, 3, &cells).expect("3x3 pair input")
    }

    #[test]
    fn undamaged_pair_combines_and_stays_undamaged() {
        // `canCombine` asks only `has(DAMAGE)`, which every durable
        // item has (prototype `minecraft:damage: 0`). Iron swords: max 250, remaining 250+250+12 = 512,
        // so `setDamageValue(max(250 - 512, 0))` leaves 0 damage.
        let input = pair_input(tool("minecraft:iron_sword", 1, 0), tool("minecraft:iron_sword", 1, 0));
        let (a, b) = repair_matches(&input).expect("two fresh swords combine");
        let out = repair_assemble(a, b);
        assert_eq!(crate::damage(&out), 0);
        assert_eq!(out.count, 1);
    }

    #[test]
    fn a_stack_of_two_does_not_combine() {
        // `canCombine` requires `getCount() == 1` on both stacks.
        let input = pair_input(tool("minecraft:iron_sword", 2, 10), tool("minecraft:iron_sword", 1, 10));
        assert!(repair_matches(&input).is_none());
    }

    #[test]
    fn assembled_repair_is_a_fresh_stack_of_the_first_item() {
        // `new ItemStack(first.getItem())`: an enchantment-free, component-free
        // stack. A `repair_cost` patch on the input does not carry over.
        let mut a = tool("minecraft:iron_sword", 1, 200);
        a.patch.set_named("repair_cost", DataComponent::Int(3));
        let b = tool("minecraft:iron_sword", 1, 200);
        let out = repair_assemble(&a, &b);
        assert!(crate::patched(&out, "repair_cost").is_none());
        // Iron sword max 250: remaining 50 + 50 + 250*5/100 = 112, so the damage is 250 - 112 = 138
        assert_eq!(crate::damage(&out), 138);
    }

    #[test]
    fn pick_all_skips_each_menus_own_result_slot() {
        let pos = BlockPos::new(0, 64, 0);
        // `SmithingMenu.canTakeItemForPickAll`: the result slot is excluded.
        let smithing = crate::menus::smithing_menu(pos, 1);
        assert!(!crate::menus::can_take_for_pick_all(&smithing, 3));
        assert!(crate::menus::can_take_for_pick_all(&smithing, 0));
        // `StonecutterMenu.canTakeItemForPickAll`.
        let stonecutter = crate::menus::stonecutter_menu(pos, 1);
        assert!(!crate::menus::can_take_for_pick_all(&stonecutter, 1));
        assert!(crate::menus::can_take_for_pick_all(&stonecutter, 0));
        // `CraftingMenu.canTakeItemForPickAll` excludes the result (slot 0); the grid may be picked.
        let crafting = crate::menus::crafting_menu(pos, 1);
        assert!(!crate::menus::can_take_for_pick_all(&crafting, 0));
        assert!(crate::menus::can_take_for_pick_all(&crafting, 1));
        // `LoomMenu` declares no override, so `AbstractContainerMenu`'s default `true` applies to its result.
        let loom = crate::menus::loom_menu(pos, 1);
        assert!(crate::menus::can_take_for_pick_all(&loom, 3));
    }

    #[test]
    fn indexed_crafting_matches_linear_scan_across_single_and_multi_item_inputs() {
        // 1) Exhaustive 1-item parity across every vanilla item.
        for id in 0..Item::count() {
            let s = ItemStack { item: Item(id as u16), count: 1, patch: Default::default() };
            let Some(inp) = positioned_input(1, 1, &[s]) else { continue };
            let fast = find_crafting(&inp, None).map(|(id, st)| (id, st.item, st.count));
            let slow = recipes()
                .iter()
                .find_map(|r| matches(r, &inp).map(|st| (r.id().to_string(), st.item, st.count)));
            assert_eq!(fast, slow, "1-item mismatch for {}", Item(id as u16).name());
        }
        // 2) Multi-item shaped/shapeless/repair spot checks.
        let plank = ItemStack { item: Item::from_name("minecraft:oak_planks").unwrap(), count: 1, patch: Default::default() };
        let stick = ItemStack { item: Item::from_name("minecraft:stick").unwrap(), count: 1, patch: Default::default() };
        let empty = ItemStack { item: Item::AIR, count: 0, patch: Default::default() };
        let pickaxe_grid = [
            plank.clone(), plank.clone(), plank.clone(),
            empty.clone(), stick.clone(), empty.clone(),
            empty.clone(), stick.clone(), empty.clone(),
        ];
        let inp = positioned_input(3, 3, &pickaxe_grid).unwrap();
        let fast = find_crafting(&inp, None).map(|(id, st)| (id, st.item, st.count));
        let slow = recipes()
            .iter()
            .find_map(|r| matches(r, &inp).map(|st| (r.id().to_string(), st.item, st.count)));
        assert_eq!(fast, slow);
        assert_eq!(fast.as_ref().unwrap().1, Item::from_name("minecraft:wooden_pickaxe").unwrap());
    }

    #[test]
    fn recipe_result_preserves_datapack_components_and_removals() {
        let cookie_json = serde_json::json!({
            "_id": "test:golden_cookie",
            "type": "minecraft:crafting_shaped",
            "category": "misc",
            "pattern": ["NGN", "BCB", "NDN"],
            "key": {
                "N": "minecraft:nether_wart",
                "G": "minecraft:gold_block",
                "B": "minecraft:blaze_powder",
                "C": "minecraft:cookie",
                "D": "minecraft:diamond_block"
            },
            "result": {
                "id": "minecraft:cookie",
                "count": 1,
                "components": {
                    "minecraft:custom_name": {
                        "text": "Golden Cookie",
                        "color": "gold",
                        "bold": true,
                        "italic": false
                    },
                    "minecraft:enchantment_glint_override": true,
                    "minecraft:custom_data": { "event": "cookie" },
                    "minecraft:food": {
                        "nutrition": 2,
                        "saturation": 0.4,
                        "can_always_eat": true
                    },
                    "minecraft:use_cooldown": {
                        "seconds": 15,
                        "cooldown_group": "test:golden_cookie"
                    }
                }
            }
        });
        let Recipe::Shaped { result, .. } = parse_recipe(&cookie_json).expect("cookie recipe parses") else {
            panic!("expected shaped recipe");
        };
        let stack = result.create();
        let expected_name = mc_protocol::text::Text::from_nbt(&mc_nbt::json_to_nbt(&serde_json::json!({
            "text": "Golden Cookie",
            "color": "gold",
            "bold": true,
            "italic": false
        })))
        .expect("styled text parses");
        assert_eq!(stack.patch.get_named("custom_name"), Some(&DataComponent::Component(Box::new(expected_name))));
        assert_eq!(stack.patch.get_named("enchantment_glint_override"), Some(&DataComponent::Bool(true)));
        match stack.patch.get_named("custom_data") {
            Some(DataComponent::Nbt(mc_nbt::Tag::Compound(c))) => {
                assert_eq!(c.get_str("event"), Some("cookie"));
            }
            other => panic!("expected custom_data compound, got {other:?}"),
        }
        assert_eq!(
            stack.patch.get_named("food"),
            Some(&DataComponent::Food { nutrition: 2, saturation: 0.4, can_always_eat: true }),
        );
        assert_eq!(
            stack.patch.get_named("use_cooldown"),
            Some(&DataComponent::UseCooldown {
                seconds: 15.0,
                cooldown_group: Some("test:golden_cookie".parse().unwrap()),
            }),
        );

        let removal_json = serde_json::json!({
            "_id": "test:inedible_cookie",
            "type": "minecraft:crafting_shapeless",
            "ingredients": ["minecraft:cookie"],
            "result": {
                "id": "minecraft:cookie",
                "components": { "!minecraft:food": {} }
            }
        });
        let Recipe::Shapeless { result, .. } = parse_recipe(&removal_json).expect("removal recipe parses") else {
            panic!("expected shapeless recipe");
        };
        let food_id = mc_protocol::item::component_id("food").expect("food component id");
        assert!(result.create().patch.removed().contains(&food_id));
    }

    #[test]
    fn smithing_transform_overlays_result_components_onto_base() {
        let json = serde_json::json!({
            "_id": "test:gilded_sword_smithing",
            "type": "minecraft:smithing_transform",
            "template": "minecraft:paper",
            "base": "minecraft:diamond_sword",
            "addition": "minecraft:gold_ingot",
            "result": {
                "id": "minecraft:netherite_sword",
                "components": {
                    "minecraft:enchantment_glint_override": true,
                    "minecraft:custom_data": { "tier": "gilded" },
                    "!minecraft:custom_name": {}
                }
            }
        });
        let recipe = parse_recipe(&json).expect("smithing recipe parses");
        let Recipe::SmithingTransform { result, .. } = recipe else {
            panic!("expected smithing transform");
        };
        let mut base = ItemStack {
            item: Item::from_name("minecraft:diamond_sword").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        base.patch.set_named(
            "custom_name",
            mc_protocol::item::DataComponent::Component(Box::new(mc_protocol::text::Text::literal("Old"))),
        );
        base.patch.set_named(
            "damage",
            mc_protocol::item::DataComponent::Int(12),
        );
        let out = result.with_input_patch(result.count, &base);
        assert_eq!(out.item.name(), "minecraft:netherite_sword");
        assert_eq!(out.patch.get_named("damage"), Some(&mc_protocol::item::DataComponent::Int(12)));
        assert_eq!(
            out.patch.get_named("enchantment_glint_override"),
            Some(&mc_protocol::item::DataComponent::Bool(true))
        );
        assert!(out.patch.get_named("custom_data").is_some());
        let name_id = mc_protocol::item::component_id("custom_name").expect("custom_name id");
        assert!(out.patch.removed().contains(&name_id));
    }
}
