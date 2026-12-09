//! BDS `1.26.66.1` (`2225`) `CraftingData` (`0x34`) recipe encoder & runtime vanilla recipe
//! projector.
//!
//! Emits all 8 typed recipe `VarUInt32` slices verified against live BDS `1.26.66.1` (`2225`):
//! 1. `Shaped`
//! 2. `Shapeless` (crafting, stonecutter, furnace, blast_furnace, smoker, campfire, soul_campfire)
//! 3. `Multi`
//! 4. `UserDataShapeless` (`crafting_transmute` dye/upgrade recipes)
//! 5. `ShapelessChemistry`
//! 6. `ShapedChemistry`
//! 7. `SmithingTransform`
//! 8. `SmithingTrim`
//! followed by `PotionRecipes`, `PotionContainerChangeRecipes`, `MaterialReducers`, and
//! `ClearRecipes`.
//!
//! Vanilla recipe tables (`menu/{recipes,stonecutting,cooking}.json`) are loaded at runtime via
//! `mc_data::resolve_asset_path` (no build-time asset embedding), projected into a single
//! `OnceLock`-cached [`BedrockRecipeRegistry`] holding both the pre-encoded `CraftingData` packet
//! and synchronized `recipe_network_id -> VanillaBedrockRecipe` verification records for
//! `CraftRecipeAuto`.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use mc_data::item::Item;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::mapping::{bedrock_item_color_meta, BedrockMappings};
use crate::proto::batch::RawBedrockPacket;
use crate::proto::io::BedrockWriter;
use crate::proto::packets::{BedrockItemStack, PKT_CRAFTING_DATA};

/// Maximum concrete Bedrock recipe expansions generated from a single Java recipe with
/// multi-item ingredients that do not map to a native BDS `item_tag`.
const MAX_EXPANSIONS_PER_RECIPE: usize = 32;

/// Descriptor kind for a single Bedrock `2225` `ItemDescriptorCount`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecipeIngredientKind {
    /// Empty cell in a shaped grid (`ItemDescriptorInvalid = 0`).
    Empty,
    /// Exact Bedrock item identifier + metadata (`ItemDescriptorDefault = 1`, `"name"`).
    Item {
        item_name: String,
        network_id: i16,
        /// Metadata / aux value (`0x7FFF` = wildcard any metadata).
        metadata: i16,
    },
    /// Native BDS item tag (`ItemDescriptorItemTag = 3`, wire variant clamped to `1`, `"item_tag"`).
    ItemTag(String),
}

/// One recipe ingredient referencing a Bedrock item, item tag, or empty cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeIngredient {
    pub kind: RecipeIngredientKind,
    pub count: i32,
}

impl RecipeIngredient {
    pub fn empty() -> Self {
        Self {
            kind: RecipeIngredientKind::Empty,
            count: 0,
        }
    }

    pub fn item(name: &str, network_id: i16, count: i32) -> Self {
        Self::item_with_meta(name, network_id, 0x7FFF, count)
    }

    pub fn item_with_meta(name: &str, network_id: i16, metadata: i16, count: i32) -> Self {
        Self {
            kind: RecipeIngredientKind::Item {
                item_name: name.to_string(),
                network_id,
                metadata,
            },
            count,
        }
    }

    pub fn item_tag(tag: &str, count: i32) -> Self {
        Self {
            kind: RecipeIngredientKind::ItemTag(tag.to_string()),
            count,
        }
    }

    /// Encode using BDS `1.26.40+` (`2225`) Cereal `ItemDescriptorCount` wire format
    /// (`gophertunnel/minecraft/protocol/writer.go::ItemDescriptorCount`).
    fn encode_v2225(&self, w: &mut BedrockWriter) {
        match &self.kind {
            RecipeIngredientKind::Empty => {
                w.write_var_u32(0); // ItemDescriptorInvalid
                w.write_var_i32(0x7FFF);
                w.write_var_i32(0);
            }
            RecipeIngredientKind::Item {
                item_name,
                network_id,
                metadata,
            } => {
                if item_name.is_empty() || *network_id == 0 {
                    w.write_var_u32(0);
                    w.write_var_i32(0x7FFF);
                    w.write_var_i32(0);
                } else {
                    w.write_var_u32(1); // ItemDescriptorDefault
                    w.write_string("name");
                    w.write_string(item_name);
                    w.write_var_i32(i32::from(*metadata));
                    w.write_var_i32(self.count);
                }
            }
            RecipeIngredientKind::ItemTag(tag) => {
                w.write_var_u32(1); // Wire variant clamped to ItemDescriptorDefault (1)
                w.write_string("item_tag");
                w.write_string(tag);
                w.write_var_i32(0x7FFF); // Aux wildcard written for non-Default descriptors
                w.write_var_i32(self.count);
            }
        }
    }
}

/// Encode `Optional<RecipeUnlockRequirement>` with `Context = 1` (`RecipeUnlockContextAlwaysUnlocked`)
/// so every recipe is immediately visible and clickable in the Bedrock Recipe Book.
#[inline]
fn encode_unlock_always_v2225(w: &mut BedrockWriter) {
    w.write_bool(true); // Optional present
    w.write_var_i32(1); // RecipeUnlockContextAlwaysUnlocked
    w.write_bool(false); // Ingredients slice present only when Context == None (0)
}

/// Encode a `BedrockItemStack` using Bedrock `2225` `ItemStack` (recipe output) wire format
/// (`VarInt32` network_id, `u16` count, `VarUInt32` metadata, `VarInt32` block_runtime_id, `itemUserData`).
fn encode_recipe_output_v2225(stack: &BedrockItemStack, is_shield: bool, w: &mut BedrockWriter) {
    w.write_var_i32(stack.network_id);
    w.write_u16_le(stack.count);
    w.write_var_u32(stack.metadata);
    w.write_var_i32(stack.block_runtime_id);
    if stack.network_id == 0 {
        w.write_var_u32(0);
    } else if is_shield {
        // i16(0 nbt_len) + u32(0 can_place) + u32(0 can_break) + i64(0 blocking_tick)
        w.write_bytes(&[0u8; 18]);
    } else {
        // i16(0 nbt_len) + u32(0 can_place) + u32(0 can_break)
        w.write_bytes(&[0u8; 10]);
    }
}

/// One shaped crafting recipe (2×2 or 3×3).
#[derive(Debug, Clone)]
pub struct ShapedRecipe {
    pub recipe_id: String,
    pub width: i32,
    pub height: i32,
    /// `width * height` row-major ingredients.
    pub inputs: Vec<RecipeIngredient>,
    pub outputs: Vec<BedrockItemStack>,
    pub uuid: Uuid,
    pub block: String, // e.g. "crafting_table"
    pub priority: i32,
    pub symmetric: bool,
    pub network_id: u32,
}

/// One shapeless recipe (crafting, stonecutter, cooking, or `UserDataShapeless`).
#[derive(Debug, Clone)]
pub struct ShapelessRecipe {
    pub recipe_id: String,
    pub inputs: Vec<RecipeIngredient>,
    pub outputs: Vec<BedrockItemStack>,
    pub uuid: Uuid,
    pub block: String,
    pub priority: i32,
    pub network_id: u32,
}

/// One smithing transform recipe (template + base + addition -> result).
#[derive(Debug, Clone)]
pub struct SmithingTransformRecipe {
    pub recipe_id: String,
    pub template: RecipeIngredient,
    pub base: RecipeIngredient,
    pub addition: RecipeIngredient,
    pub result: BedrockItemStack,
    pub block: String, // "smithing_table"
    pub network_id: u32,
}

/// One smithing armor trim recipe (template + base + addition -> trimmed armor).
#[derive(Debug, Clone)]
pub struct SmithingTrimRecipe {
    pub recipe_id: String,
    pub template: RecipeIngredient,
    pub base: RecipeIngredient,
    pub addition: RecipeIngredient,
    pub block: String, // "smithing_table"
    pub network_id: u32,
}

/// Collection of Bedrock recipes ready to serialize into `CraftingData` (`0x34`).
#[derive(Debug, Clone, Default)]
pub struct BedrockRecipeBook {
    pub shaped: Vec<ShapedRecipe>,
    pub shapeless: Vec<ShapelessRecipe>,
    pub user_data_shapeless: Vec<ShapelessRecipe>,
    pub smithing_transform: Vec<SmithingTransformRecipe>,
    pub smithing_trim: Vec<SmithingTrimRecipe>,
}

impl BedrockRecipeBook {
    /// Total number of recipes across all typed slices.
    pub fn total_recipes(&self) -> usize {
        self.shaped.len()
            + self.shapeless.len()
            + self.user_data_shapeless.len()
            + self.smithing_transform.len()
            + self.smithing_trim.len()
    }

    /// Encode as a BDS `1.26.66.1` (`2225+`) `CraftingData` (`0x34`) packet (8 typed recipe slices).
    pub fn encode_v2225(&self, clear_recipes: bool) -> RawBedrockPacket {
        self.encode_v2225_with_shield_id(clear_recipes, BedrockMappings::global().shield_network_id())
    }

    /// Encode `CraftingData` (`0x34`) with an explicit `shield_network_id` (`0` if none).
    pub fn encode_v2225_with_shield_id(
        &self,
        clear_recipes: bool,
        shield_network_id: i32,
    ) -> RawBedrockPacket {
        let is_shield = |nid: i32| shield_network_id != 0 && nid == shield_network_id;
        let mut w = BedrockWriter::with_capacity(self.total_recipes() * 112 + 64);

        // 1. Shaped recipes
        w.write_var_u32(self.shaped.len() as u32);
        for r in &self.shaped {
            w.write_string(&r.recipe_id);
            w.write_var_i32(r.width);
            w.write_var_i32(r.height);
            w.write_var_u32(r.inputs.len() as u32);
            for inp in &r.inputs {
                inp.encode_v2225(&mut w);
            }
            w.write_var_u32(r.outputs.len() as u32);
            for out in &r.outputs {
                encode_recipe_output_v2225(out, is_shield(out.network_id), &mut w);
            }
            w.write_uuid(r.uuid);
            w.write_string(&r.block);
            w.write_var_i32(r.priority);
            w.write_bool(r.symmetric);
            encode_unlock_always_v2225(&mut w);
            w.write_var_u32(r.network_id);
        }

        // 2. Shapeless recipes
        w.write_var_u32(self.shapeless.len() as u32);
        for r in &self.shapeless {
            encode_shapeless_entry_v2225(r, is_shield, &mut w);
        }

        // 3. Multi recipes (empty)
        w.write_var_u32(0);

        // 4. UserDataShapeless recipes (bundle/shulker/harness dyeing, etc.)
        w.write_var_u32(self.user_data_shapeless.len() as u32);
        for r in &self.user_data_shapeless {
            encode_shapeless_entry_v2225(r, is_shield, &mut w);
        }

        // 5..=6. ShapelessChemistry, ShapedChemistry (empty)
        w.write_var_u32(0);
        w.write_var_u32(0);

        // 7. SmithingTransform recipes
        w.write_var_u32(self.smithing_transform.len() as u32);
        for r in &self.smithing_transform {
            w.write_string(&r.recipe_id);
            r.template.encode_v2225(&mut w);
            r.base.encode_v2225(&mut w);
            r.addition.encode_v2225(&mut w);
            encode_recipe_output_v2225(&r.result, is_shield(r.result.network_id), &mut w);
            w.write_string(&r.block);
            w.write_var_u32(r.network_id);
        }

        // 8. SmithingTrim recipes
        w.write_var_u32(self.smithing_trim.len() as u32);
        for r in &self.smithing_trim {
            w.write_string(&r.recipe_id);
            r.template.encode_v2225(&mut w);
            r.base.encode_v2225(&mut w);
            r.addition.encode_v2225(&mut w);
            w.write_string(&r.block);
            w.write_var_u32(r.network_id);
        }

        // PotionRecipes, PotionContainerChangeRecipes, MaterialReducers, ClearRecipes
        w.write_var_u32(0);
        w.write_var_u32(0);
        w.write_var_u32(0);
        w.write_bool(clear_recipes);

        RawBedrockPacket::new(PKT_CRAFTING_DATA, w.into_bytes())
    }
}

fn encode_shapeless_entry_v2225<F: Fn(i32) -> bool>(
    r: &ShapelessRecipe,
    is_shield: F,
    w: &mut BedrockWriter,
) {
    w.write_string(&r.recipe_id);
    w.write_var_u32(r.inputs.len() as u32);
    for inp in &r.inputs {
        inp.encode_v2225(w);
    }
    w.write_var_u32(r.outputs.len() as u32);
    for out in &r.outputs {
        encode_recipe_output_v2225(out, is_shield(out.network_id), w);
    }
    w.write_uuid(r.uuid);
    w.write_string(&r.block);
    w.write_var_i32(r.priority);
    encode_unlock_always_v2225(w);
    w.write_var_u32(r.network_id);
}

// ============================================================================
// Station & Server-Authoritative Recipe Lookup Types
// ============================================================================

/// Crafting station required to execute a vanilla recipe via `CraftRecipeAuto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipeStation {
    /// Fits in the 2×2 player inventory grid (also valid at a 3×3 crafting table).
    Inventory2x2,
    /// Requires a 3×3 crafting table (`width > 2 || height > 2 || shapeless_inputs > 4`).
    CraftingTable3x3,
    /// Requires a stonecutter menu.
    Stonecutter,
    /// Requires a smithing table menu.
    Smithing,
}

/// Server-authoritative vanilla recipe verification entry synchronized with
/// [`global_crafting_data_v2225`] by `recipe_network_id`.
#[derive(Debug, Clone)]
pub struct VanillaBedrockRecipe {
    /// Canonical Java 26.3 item identifier (e.g. `"minecraft:crafting_table"`).
    pub output_item: String,
    pub output_count: u16,
    pub station: RecipeStation,
    /// Required ingredient groups: each `(allowed_java_items, count)` requires `count`
    /// consumed items whose Java identifier belongs to `allowed_java_items`.
    pub required_ingredient_groups: Vec<(Vec<String>, i32)>,
}

/// Resolved core survival recipe metadata (legacy backward-compatible lookup).
#[derive(Debug, Clone)]
pub struct ResolvedBedrockRecipe {
    pub output_item: String,
    pub output_count: u16,
    pub required_ingredients: Vec<(String, i32)>,
}

/// Global cached Bedrock vanilla recipe registry: pre-encoded `CraftingData` (`2225`) packet
/// plus O(1) `recipe_network_id -> VanillaBedrockRecipe` verification map.
pub struct BedrockRecipeRegistry {
    pub crafting_data_v2225: RawBedrockPacket,
    pub by_network_id: FxHashMap<u32, VanillaBedrockRecipe>,
    pub total_recipes: usize,
    pub loaded_from_vanilla_json: bool,
}

static GLOBAL_VANILLA_RECIPES: OnceLock<BedrockRecipeRegistry> = OnceLock::new();

/// Return the process-global [`BedrockRecipeRegistry`], loading
/// `vanilla-data/menu/{recipes,stonecutting,cooking}.json` once at runtime via `mc-data`
/// (falling back to [`build_core_survival_recipes`] if menu assets are unavailable).
pub fn global_recipe_registry() -> &'static BedrockRecipeRegistry {
    GLOBAL_VANILLA_RECIPES.get_or_init(|| {
        let maps = BedrockMappings::global();
        build_vanilla_recipe_registry(maps)
    })
}

/// Return the pre-encoded protocol-`2225` `CraftingData` (`0x34`) packet containing all
/// projected vanilla recipes with canonical BDS `block_runtime_id`s.
pub fn global_crafting_data_v2225() -> &'static RawBedrockPacket {
    &global_recipe_registry().crafting_data_v2225
}

/// O(1) lookup of a `recipe_network_id` from [`global_crafting_data_v2225`] for
/// station-checked, tag-aware `CraftRecipeAuto` verification.
pub fn lookup_vanilla_recipe(recipe_network_id: u32) -> Option<&'static VanillaBedrockRecipe> {
    global_recipe_registry().by_network_id.get(&recipe_network_id)
}

// ============================================================================
// Runtime Vanilla Recipe Projection (`menu/{recipes,stonecutting,cooking}.json`)
// ============================================================================

/// Resolve a Java 26.3 `Item` to its canonical Bedrock output stack, carrying the real
/// BDS `block_runtime_id` from `maps` and bed/banner color metadata.
fn resolve_java_output_stack(
    maps: &BedrockMappings,
    java_item: Item,
    count: u16,
) -> Option<BedrockItemStack> {
    let entry = maps.java_item_entry(i32::from(java_item.0))?;
    let (reg_nid, _) = maps.bedrock_item_by_name(&entry.name)?;
    if entry.network_id == 0 || reg_nid != entry.network_id {
        return None;
    }
    let metadata = bedrock_item_color_meta(java_item.name()).unwrap_or(0);
    Some(BedrockItemStack {
        network_id: i32::from(entry.network_id),
        count,
        metadata,
        block_runtime_id: entry.block_runtime_id,
        extra_data: Vec::new(),
    })
}

/// Resolve a Bedrock item name to a `BedrockItemStack` carrying its real `block_runtime_id`.
fn resolve_bedrock_output_stack(
    maps: &BedrockMappings,
    bedrock_name: &str,
    count: u16,
) -> Option<BedrockItemStack> {
    let (network_id, block_runtime_id) = maps.bedrock_item_by_name(bedrock_name)?;
    if network_id == 0 {
        return None;
    }
    Some(BedrockItemStack {
        network_id: i32::from(network_id),
        count,
        metadata: 0,
        block_runtime_id,
        extra_data: Vec::new(),
    })
}

/// Map Java 26.3 item tags to verified live BDS `1.26.66.1` `item_tag` identifiers.
fn map_java_tag_to_bedrock_tag(java_tag: &str) -> Option<&'static str> {
    let bare = java_tag.strip_prefix("minecraft:").unwrap_or(java_tag);
    match bare {
        "planks" | "wooden_tool_materials" => Some("minecraft:planks"),
        "coals" => Some("minecraft:coals"),
        "logs" => Some("minecraft:logs"),
        "logs_that_burn" => Some("minecraft:logs_that_burn"),
        "wooden_slabs" => Some("minecraft:wooden_slabs"),
        "wool" => Some("minecraft:wool"),
        "stone_crafting_materials" => Some("minecraft:stone_crafting_materials"),
        "stone_tool_materials" => Some("minecraft:stone_tool_materials"),
        "soul_fire_base_blocks" => Some("minecraft:soul_fire_base_blocks"),
        "trim_materials" => Some("minecraft:trim_materials"),
        "trim_templates" => Some("minecraft:trim_templates"),
        "trimmable_armor" => Some("minecraft:trimmable_armors"),
        "eggs" => Some("minecraft:egg"),
        "mushrooms" => Some("minecraft:mushrooms_for_stew"),
        "metal_nuggets" => Some("minecraft:metal_nuggets"),
        "decorated_pot_sherds" => Some("minecraft:decorated_pot_sherds"),
        _ => None,
    }
}

#[derive(Clone, Debug)]
enum JsonIngredient {
    Tag(String),
    Items(Vec<Item>),
}

/// One resolved Bedrock wire option paired with the Java item names it represents.
#[derive(Clone, Debug)]
struct ProjectedIngredientOption {
    wire: RecipeIngredient,
    java_items: Vec<String>,
}

fn parse_json_ingredient(v: &serde_json::Value) -> Option<JsonIngredient> {
    match v {
        serde_json::Value::String(s) => {
            if let Some(tag) = s.strip_prefix('#') {
                let full = if tag.contains(':') {
                    tag.to_owned()
                } else {
                    format!("minecraft:{tag}")
                };
                Some(JsonIngredient::Tag(full))
            } else {
                let name = if s.contains(':') {
                    s.to_owned()
                } else {
                    format!("minecraft:{s}")
                };
                Item::from_name(&name).map(|i| JsonIngredient::Items(vec![i]))
            }
        }
        serde_json::Value::Array(arr) => {
            let mut items = Vec::with_capacity(arr.len());
            for elem in arr {
                if let serde_json::Value::String(s) = elem {
                    let name = if s.contains(':') {
                        s.to_owned()
                    } else {
                        format!("minecraft:{s}")
                    };
                    if let Some(item) = Item::from_name(&name) {
                        items.push(item);
                    }
                }
            }
            if items.is_empty() {
                None
            } else {
                Some(JsonIngredient::Items(items))
            }
        }
        serde_json::Value::Object(obj) => obj
            .get("item")
            .or_else(|| obj.get("tag"))
            .and_then(|val| val.as_str())
            .and_then(|s| parse_json_ingredient(&serde_json::Value::String(s.to_owned()))),
        _ => None,
    }
}

fn parse_json_result(v: &serde_json::Value) -> Option<(Item, u16)> {
    if let Some(name) = v.as_str() {
        let item = Item::from_name(name)?;
        return Some((item, 1));
    }
    let obj = v.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let item = Item::from_name(id)?;
    let count = obj
        .get("count")
        .and_then(|c| c.as_u64())
        .unwrap_or(1)
        .clamp(1, u64::from(u16::MAX)) as u16;
    Some((item, count))
}

fn resolve_tag_java_items(java_tag: &str) -> Vec<Item> {
    let Some(ids) = mc_data::tags::get("minecraft:item", java_tag) else {
        return Vec::new();
    };
    let mut items: Vec<Item> = ids
        .iter()
        .filter_map(|&raw| {
            let id = u16::try_from(raw).ok()?;
            if usize::from(id) < Item::count() {
                Some(Item(id))
            } else {
                None
            }
        })
        .collect();
    items.sort_by_key(|i| i.0);
    items.dedup_by_key(|i| i.0);
    items
}

fn project_ingredient_options(
    maps: &BedrockMappings,
    ing: &JsonIngredient,
) -> Vec<ProjectedIngredientOption> {
    match ing {
        JsonIngredient::Tag(java_tag) => {
            let items = resolve_tag_java_items(java_tag);
            if items.is_empty() {
                return Vec::new();
            }
            if let Some(bds_tag) = map_java_tag_to_bedrock_tag(java_tag) {
                let mut java_names: Vec<String> =
                    items.iter().map(|i| i.name().to_owned()).collect();
                java_names.sort();
                java_names.dedup();
                return vec![ProjectedIngredientOption {
                    wire: RecipeIngredient::item_tag(bds_tag, 1),
                    java_items: java_names,
                }];
            }
            project_concrete_items(maps, &items)
        }
        JsonIngredient::Items(items) => {
            if items.len() == 2 {
                let n0 = items[0].name();
                let n1 = items[1].name();
                if (n0 == "minecraft:coal" && n1 == "minecraft:charcoal")
                    || (n0 == "minecraft:charcoal" && n1 == "minecraft:coal")
                {
                    return vec![ProjectedIngredientOption {
                        wire: RecipeIngredient::item_tag("minecraft:coals", 1),
                        java_items: vec![
                            "minecraft:charcoal".to_owned(),
                            "minecraft:coal".to_owned(),
                        ],
                    }];
                }
            }
            project_concrete_items(maps, items)
        }
    }
}

fn project_concrete_items(
    maps: &BedrockMappings,
    items: &[Item],
) -> Vec<ProjectedIngredientOption> {
    // Group concrete Java items that map to the exact same Bedrock (name, metadata) descriptor.
    let mut order: Vec<(String, i16)> = Vec::new();
    let mut grouped: FxHashMap<(String, i16), (i16, Vec<String>)> = FxHashMap::default();
    for &item in items {
        let Some(entry) = maps.java_item_entry(i32::from(item.0)) else {
            continue;
        };
        if entry.network_id == 0
            || maps
                .bedrock_item_by_name(&entry.name)
                .is_none_or(|(reg_nid, _)| reg_nid != entry.network_id)
        {
            continue;
        }
        let meta = bedrock_item_color_meta(item.name())
            .map(|m| m as i16)
            .unwrap_or(0x7FFF);
        let key = (entry.name.clone(), meta);
        match grouped.get_mut(&key) {
            Some((_, names)) => {
                let jname = item.name().to_owned();
                if !names.contains(&jname) {
                    names.push(jname);
                }
            }
            None => {
                order.push(key.clone());
                grouped.insert(key, (entry.network_id, vec![item.name().to_owned()]));
            }
        }
    }
    order
        .into_iter()
        .filter_map(|key| {
            let (nid, mut java_items) = grouped.remove(&key)?;
            java_items.sort();
            Some(ProjectedIngredientOption {
                wire: RecipeIngredient::item_with_meta(&key.0, nid, key.1, 1),
                java_items,
            })
        })
        .collect()
}

fn consolidate_ingredient_groups(groups: Vec<(Vec<String>, i32)>) -> Vec<(Vec<String>, i32)> {
    let mut counts: BTreeMap<Vec<String>, i32> = BTreeMap::new();
    for (mut allowed, cnt) in groups {
        if allowed.is_empty() || cnt <= 0 {
            continue;
        }
        allowed.sort();
        allowed.dedup();
        *counts.entry(allowed).or_insert(0) += cnt;
    }
    let mut out: Vec<(Vec<String>, i32)> = counts.into_iter().collect();
    // Sort most-specific (single-item) groups before broad tags for deterministic matching.
    out.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
    out
}

fn cartesian_option_indices(lengths: &[usize], max_combos: usize) -> Vec<Vec<usize>> {
    if lengths.is_empty() || lengths.contains(&0) || max_combos == 0 {
        return Vec::new();
    }
    let mut combos: Vec<Vec<usize>> = vec![Vec::with_capacity(lengths.len())];
    for &len in lengths {
        let mut next = Vec::with_capacity((combos.len().saturating_mul(len)).min(max_combos));
        'outer: for base in &combos {
            for idx in 0..len {
                if next.len() >= max_combos {
                    break 'outer;
                }
                let mut row = base.clone();
                row.push(idx);
                next.push(row);
            }
        }
        combos = next;
    }
    combos
}

fn shrink_pattern(pattern: &[String]) -> Vec<Vec<char>> {
    let rows: Vec<Vec<char>> = pattern.iter().map(|r| r.chars().collect()).collect();
    let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if rows.is_empty() || max_cols == 0 {
        return Vec::new();
    }
    let mut top = rows.len();
    let mut bottom = 0usize;
    let mut left = max_cols;
    let mut right = 0usize;
    for (y, row) in rows.iter().enumerate() {
        for (x, &ch) in row.iter().enumerate() {
            if ch != ' ' {
                top = top.min(y);
                bottom = bottom.max(y + 1);
                left = left.min(x);
                right = right.max(x + 1);
            }
        }
    }
    if top >= bottom || left >= right {
        return Vec::new();
    }
    let mut shrunk = Vec::with_capacity(bottom - top);
    for row in &rows[top..bottom] {
        let mut out_row = Vec::with_capacity(right - left);
        for x in left..right {
            out_row.push(row.get(x).copied().unwrap_or(' '));
        }
        shrunk.push(out_row);
    }
    shrunk
}

fn is_pattern_symmetrical(grid: &[Vec<char>]) -> bool {
    for row in grid {
        let w = row.len();
        for x in 0..w / 2 {
            if row[x] != row[w - 1 - x] {
                return false;
            }
        }
    }
    true
}

struct RecipeBookBuilder {
    book: BedrockRecipeBook,
    by_network_id: FxHashMap<u32, VanillaBedrockRecipe>,
    used_ids: FxHashSet<String>,
    next_network_id: u32,
}

impl RecipeBookBuilder {
    fn new() -> Self {
        Self {
            book: BedrockRecipeBook::default(),
            by_network_id: FxHashMap::default(),
            used_ids: FxHashSet::default(),
            next_network_id: 1,
        }
    }

    fn alloc_network_id(&mut self) -> u32 {
        let id = self.next_network_id;
        self.next_network_id = self.next_network_id.saturating_add(1);
        id
    }

    fn alloc_unique_recipe_id(&mut self, base: &str) -> String {
        if self.used_ids.insert(base.to_owned()) {
            return base.to_owned();
        }
        let mut suffix = 2u32;
        loop {
            let candidate = format!("{base}_{suffix}");
            if self.used_ids.insert(candidate.clone()) {
                return candidate;
            }
            suffix += 1;
        }
    }

    fn make_uuid(tag: u16, network_id: u32) -> Uuid {
        Uuid::from_u128(u128::from(network_id) | (u128::from(tag) << 112))
    }
}

fn read_runtime_menu_json(filename: &str) -> Option<Vec<serde_json::Value>> {
    let runtime_rel = format!("menu/{filename}");
    let dev_rel = format!("crates/beichen-menu/assets/{filename}");
    let path = mc_data::resolve_asset_path(&runtime_rel, Some(&dev_rel)).ok()?;
    let text = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str::<Vec<serde_json::Value>>(&text).ok()
}

/// Build the full vanilla [`BedrockRecipeRegistry`] from runtime `menu/*.json` files
/// (falling back to fixed core survival recipes when menu JSON assets are absent).
pub fn build_vanilla_recipe_registry(maps: &BedrockMappings) -> BedrockRecipeRegistry {
    // Ensure mc-data tables are ready when runtime assets exist.
    let mc_data_ready = mc_data::is_initialized() || mc_data::init_from_env().is_ok();
    if mc_data_ready
        && let Some(crafting_rows) = read_runtime_menu_json("recipes.json")
    {
        let stonecutting_rows = read_runtime_menu_json("stonecutting.json").unwrap_or_default();
        let cooking_rows = read_runtime_menu_json("cooking.json").unwrap_or_default();

        let mut b = RecipeBookBuilder::new();
        project_crafting_and_smithing_rows(maps, &crafting_rows, &mut b);
        project_stonecutting_rows(maps, &stonecutting_rows, &mut b);
        project_cooking_rows(maps, &cooking_rows, &mut b);

        if b.book.total_recipes() > 0 {
            let total_recipes = b.book.total_recipes();
            let crafting_data_v2225 =
                b.book.encode_v2225_with_shield_id(true, maps.shield_network_id());
            return BedrockRecipeRegistry {
                crafting_data_v2225,
                by_network_id: b.by_network_id,
                total_recipes,
                loaded_from_vanilla_json: true,
            };
        }
    }

    // Fallback: build core survival recipes with canonical block_runtime_ids from `maps`.
    let book = build_core_survival_recipes(maps);
    let mut by_network_id = FxHashMap::default();
    for r in &book.shaped {
        if let Some(first_out) = r.outputs.first()
            && let Some(out_name) = maps.java_item_name_by_bedrock_id(first_out.network_id as i16)
        {
            let station = if r.width <= 2 && r.height <= 2 {
                RecipeStation::Inventory2x2
            } else {
                RecipeStation::CraftingTable3x3
            };
            let groups = extract_core_groups(maps, &r.inputs);
            by_network_id.insert(
                r.network_id,
                VanillaBedrockRecipe {
                    output_item: out_name.to_owned(),
                    output_count: first_out.count,
                    station,
                    required_ingredient_groups: groups,
                },
            );
        }
    }
    for r in &book.shapeless {
        if let Some(first_out) = r.outputs.first()
            && let Some(out_name) = maps.java_item_name_by_bedrock_id(first_out.network_id as i16)
        {
            let station = if r.inputs.len() <= 4 {
                RecipeStation::Inventory2x2
            } else {
                RecipeStation::CraftingTable3x3
            };
            let groups = extract_core_groups(maps, &r.inputs);
            by_network_id.insert(
                r.network_id,
                VanillaBedrockRecipe {
                    output_item: out_name.to_owned(),
                    output_count: first_out.count,
                    station,
                    required_ingredient_groups: groups,
                },
            );
        }
    }
    let total_recipes = book.total_recipes();
    let crafting_data_v2225 = book.encode_v2225_with_shield_id(true, maps.shield_network_id());
    BedrockRecipeRegistry {
        crafting_data_v2225,
        by_network_id,
        total_recipes,
        loaded_from_vanilla_json: false,
    }
}

/// Build the full vanilla [`BedrockRecipeBook`] (useful for testing and inspection).
pub fn build_vanilla_recipe_book(maps: &BedrockMappings) -> BedrockRecipeBook {
    let mc_data_ready = mc_data::is_initialized() || mc_data::init_from_env().is_ok();
    if mc_data_ready
        && let Some(crafting_rows) = read_runtime_menu_json("recipes.json")
    {
        let stonecutting_rows = read_runtime_menu_json("stonecutting.json").unwrap_or_default();
        let cooking_rows = read_runtime_menu_json("cooking.json").unwrap_or_default();
        let mut b = RecipeBookBuilder::new();
        project_crafting_and_smithing_rows(maps, &crafting_rows, &mut b);
        project_stonecutting_rows(maps, &stonecutting_rows, &mut b);
        project_cooking_rows(maps, &cooking_rows, &mut b);
        if b.book.total_recipes() > 0 {
            return b.book;
        }
    }
    build_core_survival_recipes(maps)
}

fn project_crafting_and_smithing_rows(
    maps: &BedrockMappings,
    rows: &[serde_json::Value],
    b: &mut RecipeBookBuilder,
) {
    for row in rows {
        let Some(id) = row.get("_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(ty) = row.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        match ty {
            "minecraft:crafting_shaped" => project_shaped_row(maps, id, row, b),
            "minecraft:crafting_shapeless" => project_shapeless_row(maps, id, row, b),
            "minecraft:crafting_transmute" => project_transmute_row(maps, id, row, b),
            "minecraft:smithing_transform" => project_smithing_transform_row(maps, id, row, b),
            "minecraft:smithing_trim" => project_smithing_trim_row(maps, id, row, b),
            _ => {} // Special/custom recipes (repair, banner duplicate, fireworks, etc.) skipped
        }
    }
}

fn project_shaped_row(
    maps: &BedrockMappings,
    id: &str,
    row: &serde_json::Value,
    b: &mut RecipeBookBuilder,
) {
    let Some(pattern_arr) = row.get("pattern").and_then(|v| v.as_array()) else {
        return;
    };
    let pattern: Vec<String> = pattern_arr
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let grid = shrink_pattern(&pattern);
    let height = grid.len();
    let width = grid.first().map(Vec::len).unwrap_or(0);
    if width == 0 || height == 0 || width > 3 || height > 3 {
        return;
    }
    let Some(key_obj) = row.get("key").and_then(|v| v.as_object()) else {
        return;
    };
    let Some((out_item, out_count)) = row.get("result").and_then(parse_json_result) else {
        return;
    };
    let Some(out_stack) = resolve_java_output_stack(maps, out_item, out_count) else {
        return;
    };

    // Collect distinct non-space pattern keys in deterministic appearance order.
    let mut keys_order: Vec<char> = Vec::new();
    let mut key_options: Vec<Vec<ProjectedIngredientOption>> = Vec::new();
    for r in &grid {
        for &ch in r {
            if ch != ' ' && !keys_order.contains(&ch) {
                let mut key_str = [0u8; 4];
                let ks = ch.encode_utf8(&mut key_str);
                let Some(ing_val) = key_obj.get(ks) else {
                    return;
                };
                let Some(parsed) = parse_json_ingredient(ing_val) else {
                    return;
                };
                let opts = project_ingredient_options(maps, &parsed);
                if opts.is_empty() {
                    return;
                }
                keys_order.push(ch);
                key_options.push(opts);
            }
        }
    }

    let lengths: Vec<usize> = key_options.iter().map(Vec::len).collect();
    let combos = cartesian_option_indices(&lengths, MAX_EXPANSIONS_PER_RECIPE);
    let symmetric = is_pattern_symmetrical(&grid);
    let station = if width <= 2 && height <= 2 {
        RecipeStation::Inventory2x2
    } else {
        RecipeStation::CraftingTable3x3
    };
    let multi = combos.len() > 1;

    for (variant_idx, combo) in combos.into_iter().enumerate() {
        let mut inputs = Vec::with_capacity(width * height);
        let mut raw_groups: Vec<(Vec<String>, i32)> = Vec::new();
        for r in &grid {
            for &ch in r {
                if ch == ' ' {
                    inputs.push(RecipeIngredient::empty());
                } else {
                    let kpos = keys_order.iter().position(|&c| c == ch).unwrap();
                    let opt = &key_options[kpos][combo[kpos]];
                    inputs.push(opt.wire.clone());
                    raw_groups.push((opt.java_items.clone(), opt.wire.count));
                }
            }
        }
        let nid = b.alloc_network_id();
        let base_id = if multi {
            format!("{id}_v{variant_idx}")
        } else {
            id.to_owned()
        };
        let recipe_id = b.alloc_unique_recipe_id(&base_id);
        b.book.shaped.push(ShapedRecipe {
            recipe_id,
            width: width as i32,
            height: height as i32,
            inputs,
            outputs: vec![out_stack.clone()],
            uuid: RecipeBookBuilder::make_uuid(0xBC10, nid),
            block: "crafting_table".to_owned(),
            priority: 50,
            symmetric,
            network_id: nid,
        });
        b.by_network_id.insert(
            nid,
            VanillaBedrockRecipe {
                output_item: out_item.name().to_owned(),
                output_count: out_count,
                station,
                required_ingredient_groups: consolidate_ingredient_groups(raw_groups),
            },
        );
    }
}

fn project_shapeless_row(
    maps: &BedrockMappings,
    id: &str,
    row: &serde_json::Value,
    b: &mut RecipeBookBuilder,
) {
    let Some(ing_arr) = row.get("ingredients").and_then(|v| v.as_array()) else {
        return;
    };
    if ing_arr.is_empty() || ing_arr.len() > 9 {
        return;
    }
    let Some((out_item, out_count)) = row.get("result").and_then(parse_json_result) else {
        return;
    };
    let Some(out_stack) = resolve_java_output_stack(maps, out_item, out_count) else {
        return;
    };

    let mut per_slot_opts: Vec<Vec<ProjectedIngredientOption>> = Vec::with_capacity(ing_arr.len());
    for ing_val in ing_arr {
        let Some(parsed) = parse_json_ingredient(ing_val) else {
            return;
        };
        let opts = project_ingredient_options(maps, &parsed);
        if opts.is_empty() {
            return;
        }
        per_slot_opts.push(opts);
    }

    let lengths: Vec<usize> = per_slot_opts.iter().map(Vec::len).collect();
    let combos = cartesian_option_indices(&lengths, MAX_EXPANSIONS_PER_RECIPE);
    let station = if ing_arr.len() <= 4 {
        RecipeStation::Inventory2x2
    } else {
        RecipeStation::CraftingTable3x3
    };
    let multi = combos.len() > 1;

    for (variant_idx, combo) in combos.into_iter().enumerate() {
        let mut inputs = Vec::with_capacity(per_slot_opts.len());
        let mut raw_groups: Vec<(Vec<String>, i32)> = Vec::with_capacity(per_slot_opts.len());
        for (slot_idx, &opt_idx) in combo.iter().enumerate() {
            let opt = &per_slot_opts[slot_idx][opt_idx];
            inputs.push(opt.wire.clone());
            raw_groups.push((opt.java_items.clone(), opt.wire.count));
        }
        let nid = b.alloc_network_id();
        let base_id = if multi {
            format!("{id}_v{variant_idx}")
        } else {
            id.to_owned()
        };
        let recipe_id = b.alloc_unique_recipe_id(&base_id);
        b.book.shapeless.push(ShapelessRecipe {
            recipe_id,
            inputs,
            outputs: vec![out_stack.clone()],
            uuid: RecipeBookBuilder::make_uuid(0xBC11, nid),
            block: "crafting_table".to_owned(),
            priority: 50,
            network_id: nid,
        });
        b.by_network_id.insert(
            nid,
            VanillaBedrockRecipe {
                output_item: out_item.name().to_owned(),
                output_count: out_count,
                station,
                required_ingredient_groups: consolidate_ingredient_groups(raw_groups),
            },
        );
    }
}

fn project_transmute_row(
    maps: &BedrockMappings,
    id: &str,
    row: &serde_json::Value,
    b: &mut RecipeBookBuilder,
) {
    let (min_mat, max_mat) = match row.get("material_count") {
        Some(serde_json::Value::Object(o)) => (
            o.get("min").and_then(|v| v.as_i64()).unwrap_or(1),
            o.get("max").and_then(|v| v.as_i64()).unwrap_or(8),
        ),
        Some(serde_json::Value::Number(n)) => {
            let v = n.as_i64().unwrap_or(1);
            (v, v)
        }
        _ => (1, 1),
    };
    if min_mat != 1 || max_mat != 1 {
        return;
    }
    let Some(input_ing) = row.get("input").and_then(parse_json_ingredient) else {
        return;
    };
    let Some(mat_ing) = row.get("material").and_then(parse_json_ingredient) else {
        return;
    };
    let Some((out_item, out_count)) = row.get("result").and_then(parse_json_result) else {
        return;
    };
    let Some(out_stack) = resolve_java_output_stack(maps, out_item, out_count) else {
        return;
    };

    let input_opts = project_ingredient_options(maps, &input_ing);
    let mat_opts = project_ingredient_options(maps, &mat_ing);
    if input_opts.is_empty() || mat_opts.is_empty() {
        return;
    }

    let combos = cartesian_option_indices(
        &[input_opts.len(), mat_opts.len()],
        MAX_EXPANSIONS_PER_RECIPE,
    );
    let multi = combos.len() > 1;

    for (variant_idx, combo) in combos.into_iter().enumerate() {
        let inp = &input_opts[combo[0]];
        let mat = &mat_opts[combo[1]];
        // Skip trivial no-op self-dye (e.g. dyeing red_shulker_box with red_dye -> red_shulker_box).
        if inp.java_items.len() == 1 && inp.java_items[0] == out_item.name() {
            continue;
        }
        let nid = b.alloc_network_id();
        let base_id = if multi {
            format!("{id}_v{variant_idx}")
        } else {
            id.to_owned()
        };
        let recipe_id = b.alloc_unique_recipe_id(&base_id);
        let raw_groups = vec![
            (inp.java_items.clone(), inp.wire.count),
            (mat.java_items.clone(), mat.wire.count),
        ];
        b.book.user_data_shapeless.push(ShapelessRecipe {
            recipe_id,
            inputs: vec![inp.wire.clone(), mat.wire.clone()],
            outputs: vec![out_stack.clone()],
            uuid: RecipeBookBuilder::make_uuid(0xBC12, nid),
            block: "crafting_table".to_owned(),
            priority: 50,
            network_id: nid,
        });
        b.by_network_id.insert(
            nid,
            VanillaBedrockRecipe {
                output_item: out_item.name().to_owned(),
                output_count: out_count,
                station: RecipeStation::Inventory2x2,
                required_ingredient_groups: consolidate_ingredient_groups(raw_groups),
            },
        );
    }
}

fn project_smithing_transform_row(
    maps: &BedrockMappings,
    id: &str,
    row: &serde_json::Value,
    b: &mut RecipeBookBuilder,
) {
    let Some(base_ing) = row.get("base").and_then(parse_json_ingredient) else {
        return;
    };
    let Some((out_item, out_count)) = row.get("result").and_then(parse_json_result) else {
        return;
    };
    let Some(out_stack) = resolve_java_output_stack(maps, out_item, out_count) else {
        return;
    };

    let empty_opt = || {
        vec![ProjectedIngredientOption {
            wire: RecipeIngredient::empty(),
            java_items: Vec::new(),
        }]
    };
    let tmpl_opts = row
        .get("template")
        .and_then(parse_json_ingredient)
        .map(|i| project_ingredient_options(maps, &i))
        .unwrap_or_else(empty_opt);
    let base_opts = project_ingredient_options(maps, &base_ing);
    let add_opts = row
        .get("addition")
        .and_then(parse_json_ingredient)
        .map(|i| project_ingredient_options(maps, &i))
        .unwrap_or_else(empty_opt);

    let combos = cartesian_option_indices(
        &[tmpl_opts.len(), base_opts.len(), add_opts.len()],
        MAX_EXPANSIONS_PER_RECIPE,
    );
    let multi = combos.len() > 1;

    for (variant_idx, combo) in combos.into_iter().enumerate() {
        let tmpl = &tmpl_opts[combo[0]];
        let base = &base_opts[combo[1]];
        let add = &add_opts[combo[2]];
        let nid = b.alloc_network_id();
        let base_id = if multi {
            format!("{id}_v{variant_idx}")
        } else {
            id.to_owned()
        };
        let recipe_id = b.alloc_unique_recipe_id(&base_id);
        let mut raw_groups = Vec::new();
        for opt in [tmpl, base, add] {
            if !opt.java_items.is_empty() && opt.wire.count > 0 {
                raw_groups.push((opt.java_items.clone(), opt.wire.count));
            }
        }
        b.book.smithing_transform.push(SmithingTransformRecipe {
            recipe_id,
            template: tmpl.wire.clone(),
            base: base.wire.clone(),
            addition: add.wire.clone(),
            result: out_stack.clone(),
            block: "smithing_table".to_owned(),
            network_id: nid,
        });
        b.by_network_id.insert(
            nid,
            VanillaBedrockRecipe {
                output_item: out_item.name().to_owned(),
                output_count: out_count,
                station: RecipeStation::Smithing,
                required_ingredient_groups: consolidate_ingredient_groups(raw_groups),
            },
        );
    }
}

/// Project a vanilla `minecraft:smithing_trim` recipe into Bedrock `CraftingData` for
/// recipe-book / smithing-table UI discovery.
///
/// Like furnace/cooking rows, smithing-trim rows are intentionally NOT inserted into
/// `by_network_id` (`lookup_vanilla_recipe`): a trim recipe has no static output item
/// (its output equals the player's base armor stack with the selected trim component
/// applied), so actual crafting is executed by the smithing-table slot handler rather
/// than fixed-output `CraftRecipeAuto`.
fn project_smithing_trim_row(
    maps: &BedrockMappings,
    id: &str,
    row: &serde_json::Value,
    b: &mut RecipeBookBuilder,
) {
    let Some(tmpl_ing) = row.get("template").and_then(parse_json_ingredient) else {
        return;
    };
    let Some(base_ing) = row.get("base").and_then(parse_json_ingredient) else {
        return;
    };
    let Some(add_ing) = row.get("addition").and_then(parse_json_ingredient) else {
        return;
    };
    let tmpl_opts = project_ingredient_options(maps, &tmpl_ing);
    let base_opts = project_ingredient_options(maps, &base_ing);
    let add_opts = project_ingredient_options(maps, &add_ing);

    let combos = cartesian_option_indices(
        &[tmpl_opts.len(), base_opts.len(), add_opts.len()],
        MAX_EXPANSIONS_PER_RECIPE,
    );
    let multi = combos.len() > 1;
    for (variant_idx, combo) in combos.into_iter().enumerate() {
        let nid = b.alloc_network_id();
        let base_id = if multi {
            format!("{id}_v{variant_idx}")
        } else {
            id.to_owned()
        };
        let recipe_id = b.alloc_unique_recipe_id(&base_id);
        b.book.smithing_trim.push(SmithingTrimRecipe {
            recipe_id,
            template: tmpl_opts[combo[0]].wire.clone(),
            base: base_opts[combo[1]].wire.clone(),
            addition: add_opts[combo[2]].wire.clone(),
            block: "smithing_table".to_owned(),
            network_id: nid,
        });
    }
}

fn project_stonecutting_rows(
    maps: &BedrockMappings,
    rows: &[serde_json::Value],
    b: &mut RecipeBookBuilder,
) {
    for row in rows {
        let Some(id) = row.get("_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(ing) = row.get("ingredient").and_then(parse_json_ingredient) else {
            continue;
        };
        let Some((out_item, out_count)) = row.get("result").and_then(parse_json_result) else {
            continue;
        };
        let Some(out_stack) = resolve_java_output_stack(maps, out_item, out_count) else {
            continue;
        };
        let opts = project_ingredient_options(maps, &ing);
        let multi = opts.len() > 1;
        for (variant_idx, opt) in opts.into_iter().take(MAX_EXPANSIONS_PER_RECIPE).enumerate() {
            let nid = b.alloc_network_id();
            let base_id = if multi {
                format!("{id}_sc_v{variant_idx}")
            } else {
                format!("{id}_sc")
            };
            let recipe_id = b.alloc_unique_recipe_id(&base_id);
            b.book.shapeless.push(ShapelessRecipe {
                recipe_id,
                inputs: vec![opt.wire.clone()],
                outputs: vec![out_stack.clone()],
                uuid: RecipeBookBuilder::make_uuid(0xBC13, nid),
                block: "stonecutter".to_owned(),
                priority: 0,
                network_id: nid,
            });
            b.by_network_id.insert(
                nid,
                VanillaBedrockRecipe {
                    output_item: out_item.name().to_owned(),
                    output_count: out_count,
                    station: RecipeStation::Stonecutter,
                    required_ingredient_groups: consolidate_ingredient_groups(vec![(
                        opt.java_items,
                        opt.wire.count,
                    )]),
                },
            );
        }
    }
}

fn project_cooking_rows(
    maps: &BedrockMappings,
    rows: &[serde_json::Value],
    b: &mut RecipeBookBuilder,
) {
    for row in rows {
        let Some(id) = row.get("_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let blocks: &[&str] = match row.get("type").and_then(|v| v.as_str()) {
            Some("minecraft:smelting") => &["furnace"],
            Some("minecraft:blasting") => &["blast_furnace"],
            Some("minecraft:smoking") => &["smoker"],
            Some("minecraft:campfire_cooking") => &["campfire", "soul_campfire"],
            _ => continue,
        };
        let Some(ing) = row.get("ingredient").and_then(parse_json_ingredient) else {
            continue;
        };
        let Some((out_item, out_count)) = row.get("result").and_then(parse_json_result) else {
            continue;
        };
        let Some(out_stack) = resolve_java_output_stack(maps, out_item, out_count) else {
            continue;
        };
        let opts = project_ingredient_options(maps, &ing);
        for &block in blocks {
            for (variant_idx, opt) in opts.iter().take(MAX_EXPANSIONS_PER_RECIPE).enumerate() {
                let nid = b.alloc_network_id();
                let base_id = if opts.len() > 1 {
                    format!("{id}_{block}_v{variant_idx}")
                } else {
                    format!("{id}_{block}")
                };
                let recipe_id = b.alloc_unique_recipe_id(&base_id);
                // Cooking recipes are intentionally NOT inserted into `by_network_id`:
                // furnaces smelt server-side and must never be instant-crafted via CraftRecipeAuto.
                b.book.shapeless.push(ShapelessRecipe {
                    recipe_id,
                    inputs: vec![opt.wire.clone()],
                    outputs: vec![out_stack.clone()],
                    uuid: RecipeBookBuilder::make_uuid(0xBC14, nid),
                    block: block.to_owned(),
                    priority: 50,
                    network_id: nid,
                });
            }
        }
    }
}

fn extract_core_groups(
    maps: &BedrockMappings,
    inputs: &[RecipeIngredient],
) -> Vec<(Vec<String>, i32)> {
    let mut raw = Vec::new();
    for inp in inputs {
        match &inp.kind {
            RecipeIngredientKind::Item {
                item_name,
                network_id,
                ..
            } if !item_name.is_empty() && inp.count > 0 => {
                let jname = maps
                    .java_item_name_by_bedrock_id(*network_id)
                    .unwrap_or(item_name.as_str())
                    .to_owned();
                raw.push((vec![jname], inp.count));
            }
            _ => {}
        }
    }
    consolidate_ingredient_groups(raw)
}

// ============================================================================
// Core Survival Fallback Recipe Table (Zero-Asset Environments & Legacy Lookup)
// ============================================================================

/// Build a core survival / UHC / PvP [`BedrockRecipeBook`] mapped dynamically against
/// `maps` (with real canonical BDS `block_runtime_id`s on every recipe output!).
pub fn build_core_survival_recipes(maps: &BedrockMappings) -> BedrockRecipeBook {
    let mut book = BedrockRecipeBook::default();
    let mut next_net_id = 1u32;

    // Core wood (shapeless)
    {
        let mut add_shapeless = |id: &str, inputs: &[&str], out_name: &str, out_count: u16| {
            let Some(out_stack) = resolve_bedrock_output_stack(maps, out_name, out_count) else {
                return;
            };
            let mut ings = Vec::with_capacity(inputs.len());
            for &inp in inputs {
                let Some((iid, _)) = maps.bedrock_item_by_name(inp) else {
                    return;
                };
                ings.push(RecipeIngredient::item(inp, iid, 1));
            }
            let nid = next_net_id;
            next_net_id += 1;
            book.shapeless.push(ShapelessRecipe {
                recipe_id: id.to_string(),
                inputs: ings,
                outputs: vec![out_stack],
                uuid: Uuid::from_u128(u128::from(nid) | (0xBC01u128 << 112)),
                block: "crafting_table".to_string(),
                priority: 1,
                network_id: nid,
            });
        };
        add_shapeless(
            "beichen:oak_planks",
            &["minecraft:oak_log"],
            "minecraft:oak_planks",
            4,
        );
        add_shapeless(
            "beichen:spruce_planks",
            &["minecraft:spruce_log"],
            "minecraft:spruce_planks",
            4,
        );
        add_shapeless(
            "beichen:birch_planks",
            &["minecraft:birch_log"],
            "minecraft:birch_planks",
            4,
        );
    }

    let mut add_shaped =
        |id: &str, width: i32, height: i32, grid: &[Option<&str>], out_name: &str, out_count: u16| {
            let Some(out_stack) = resolve_bedrock_output_stack(maps, out_name, out_count) else {
                return;
            };
            let mut ings = Vec::with_capacity(grid.len());
            for cell in grid {
                match cell {
                    Some(name) => {
                        let Some((iid, _)) = maps.bedrock_item_by_name(name) else {
                            return;
                        };
                        ings.push(RecipeIngredient::item(name, iid, 1));
                    }
                    None => ings.push(RecipeIngredient::empty()),
                }
            }
            let nid = next_net_id;
            next_net_id += 1;
            book.shaped.push(ShapedRecipe {
                recipe_id: id.to_string(),
                width,
                height,
                inputs: ings,
                outputs: vec![out_stack],
                uuid: Uuid::from_u128(u128::from(nid) | (0xBC02u128 << 112)),
                block: "crafting_table".to_string(),
                priority: 1,
                symmetric: true,
                network_id: nid,
            });
        };

    // Core utility & tools
    add_shaped(
        "beichen:sticks",
        1,
        2,
        &[Some("minecraft:oak_planks"), Some("minecraft:oak_planks")],
        "minecraft:stick",
        4,
    );
    add_shaped(
        "beichen:crafting_table",
        2,
        2,
        &[
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
        ],
        "minecraft:crafting_table",
        1,
    );
    add_shaped(
        "beichen:torch",
        1,
        2,
        &[Some("minecraft:coal"), Some("minecraft:stick")],
        "minecraft:torch",
        4,
    );
    add_shaped(
        "beichen:chest",
        3,
        3,
        &[
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            None,
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
        ],
        "minecraft:chest",
        1,
    );
    add_shaped(
        "beichen:furnace",
        3,
        3,
        &[
            Some("minecraft:cobblestone"),
            Some("minecraft:cobblestone"),
            Some("minecraft:cobblestone"),
            Some("minecraft:cobblestone"),
            None,
            Some("minecraft:cobblestone"),
            Some("minecraft:cobblestone"),
            Some("minecraft:cobblestone"),
            Some("minecraft:cobblestone"),
        ],
        "minecraft:furnace",
        1,
    );

    // Core swords & pickaxes (stone, iron, diamond)
    for (mat, mat_item, sword, pick) in [
        (
            "stone",
            "minecraft:cobblestone",
            "minecraft:stone_sword",
            "minecraft:stone_pickaxe",
        ),
        (
            "iron",
            "minecraft:iron_ingot",
            "minecraft:iron_sword",
            "minecraft:iron_pickaxe",
        ),
        (
            "diamond",
            "minecraft:diamond",
            "minecraft:diamond_sword",
            "minecraft:diamond_pickaxe",
        ),
    ] {
        add_shaped(
            &format!("beichen:{mat}_sword"),
            1,
            3,
            &[Some(mat_item), Some(mat_item), Some("minecraft:stick")],
            sword,
            1,
        );
        add_shaped(
            &format!("beichen:{mat}_pickaxe"),
            3,
            3,
            &[
                Some(mat_item),
                Some(mat_item),
                Some(mat_item),
                None,
                Some("minecraft:stick"),
                None,
                None,
                Some("minecraft:stick"),
                None,
            ],
            pick,
            1,
        );
    }

    // Golden apple, shield, bucket, bread
    add_shaped(
        "beichen:golden_apple",
        3,
        3,
        &[
            Some("minecraft:gold_ingot"),
            Some("minecraft:gold_ingot"),
            Some("minecraft:gold_ingot"),
            Some("minecraft:gold_ingot"),
            Some("minecraft:apple"),
            Some("minecraft:gold_ingot"),
            Some("minecraft:gold_ingot"),
            Some("minecraft:gold_ingot"),
            Some("minecraft:gold_ingot"),
        ],
        "minecraft:golden_apple",
        1,
    );
    add_shaped(
        "beichen:shield",
        3,
        3,
        &[
            Some("minecraft:oak_planks"),
            Some("minecraft:iron_ingot"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            Some("minecraft:oak_planks"),
            None,
            Some("minecraft:oak_planks"),
            None,
        ],
        "minecraft:shield",
        1,
    );
    add_shaped(
        "beichen:bucket",
        3,
        2,
        &[
            Some("minecraft:iron_ingot"),
            None,
            Some("minecraft:iron_ingot"),
            None,
            Some("minecraft:iron_ingot"),
            None,
        ],
        "minecraft:bucket",
        1,
    );
    add_shaped(
        "beichen:bread",
        3,
        1,
        &[
            Some("minecraft:wheat"),
            Some("minecraft:wheat"),
            Some("minecraft:wheat"),
        ],
        "minecraft:bread",
        1,
    );

    book
}

/// Look up a `recipe_network_id` from [`build_core_survival_recipes`] (cached once per process).
///
/// Kept for backward compatibility; prefer [`lookup_vanilla_recipe`] paired with
/// [`global_crafting_data_v2225`] for full vanilla crafting/stonecutting/smithing support.
pub fn lookup_core_survival_recipe(recipe_network_id: u32) -> Option<&'static ResolvedBedrockRecipe> {
    static CACHE: OnceLock<HashMap<u32, ResolvedBedrockRecipe>> = OnceLock::new();
    let table = CACHE.get_or_init(|| {
        let maps = BedrockMappings::global();
        let book = build_core_survival_recipes(maps);
        let mut out = HashMap::new();
        let mut insert_recipe = |nid: u32, inputs: &[RecipeIngredient], outputs: &[BedrockItemStack]| {
            let Some(first_out) = outputs.first() else {
                return;
            };
            let Some(out_name) = maps.java_item_name_by_bedrock_id(first_out.network_id as i16) else {
                return;
            };
            let mut req_counts: HashMap<String, i32> = HashMap::new();
            for inp in inputs {
                if let RecipeIngredientKind::Item {
                    item_name,
                    network_id,
                    ..
                } = &inp.kind
                    && !item_name.is_empty()
                    && inp.count > 0
                {
                    let jname = maps
                        .java_item_name_by_bedrock_id(*network_id)
                        .unwrap_or(item_name.as_str())
                        .to_owned();
                    *req_counts.entry(jname).or_insert(0) += inp.count;
                }
            }
            let mut required_ingredients: Vec<(String, i32)> = req_counts.into_iter().collect();
            required_ingredients.sort_by(|a, b| a.0.cmp(&b.0));
            out.insert(
                nid,
                ResolvedBedrockRecipe {
                    output_item: out_name.to_owned(),
                    output_count: first_out.count,
                    required_ingredients,
                },
            );
        };
        for r in &book.shaped {
            insert_recipe(r.network_id, &r.inputs, &r.outputs);
        }
        for r in &book.shapeless {
            insert_recipe(r.network_id, &r.inputs, &r.outputs);
        }
        out
    });
    table.get(&recipe_network_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::io::BedrockReader;

    fn read_descriptor(r: &mut BedrockReader<'_>) {
        let variant = r.read_var_u32().expect("descriptor variant");
        if variant == 0 {
            let _aux = r.read_var_i32().expect("invalid aux");
        } else {
            assert_eq!(variant, 1, "expected clamped descriptor variant 1");
            let kind = r.read_string(64).expect("descriptor kind");
            match kind.as_str() {
                "name" => {
                    let _name = r.read_string(256).expect("item name");
                    let _aux = r.read_var_i32().expect("item aux");
                }
                "item_tag" => {
                    let _tag = r.read_string(256).expect("item tag");
                    let _aux = r.read_var_i32().expect("tag aux");
                }
                other => panic!("unexpected descriptor kind: {other}"),
            }
        }
        let _count = r.read_var_i32().expect("descriptor count");
    }

    fn read_output_item(r: &mut BedrockReader<'_>) -> (i32, u16, u32, i32, usize) {
        let nid = r.read_var_i32().expect("output nid");
        let count = r.read_u16_le().expect("output count");
        let meta = r.read_var_u32().expect("output meta");
        let brid = r.read_var_i32().expect("output brid");
        let extra = r.read_bytes(1024).expect("output extra");
        (nid, count, meta, brid, extra.len())
    }

    fn read_unlock_req(r: &mut BedrockReader<'_>) {
        let present = r.read_bool().expect("unlock present");
        if present {
            let ctx = r.read_var_i32().expect("unlock ctx");
            let has_ings = r.read_bool().expect("unlock has_ings");
            assert_eq!(ctx, 1, "expected AlwaysUnlocked context 1");
            assert!(!has_ings);
        }
    }

    #[test]
    fn encodes_bds_2225_core_survival_recipe_book_with_nonzero_block_runtime_ids() {
        let maps = BedrockMappings::global();
        let book = build_core_survival_recipes(maps);
        assert!(book.shaped.len() >= 10, "expected >= 10 shaped recipes");
        assert!(book.shapeless.len() >= 3, "expected >= 3 shapeless recipes");

        for expected_block in [
            "beichen:crafting_table",
            "beichen:chest",
            "beichen:furnace",
            "beichen:torch",
        ] {
            let r = book
                .shaped
                .iter()
                .find(|r| r.recipe_id == expected_block)
                .unwrap_or_else(|| panic!("missing core recipe {expected_block}"));
            assert_ne!(
                r.outputs[0].block_runtime_id, 0,
                "{expected_block} output must carry non-zero block_runtime_id"
            );
        }
        let oak_planks = book
            .shapeless
            .iter()
            .find(|r| r.recipe_id == "beichen:oak_planks")
            .expect("oak_planks");
        assert_ne!(oak_planks.outputs[0].block_runtime_id, 0);

        let pkt = book.encode_v2225(true);
        assert_eq!(pkt.id, PKT_CRAFTING_DATA);
        let mut r = BedrockReader::new(&pkt.body);
        let shaped_count = r.read_var_u32().unwrap() as usize;
        assert_eq!(shaped_count, book.shaped.len());
    }

    #[test]
    fn full_vanilla_recipe_book_projects_all_categories_and_validates_wire_format() {
        let maps = BedrockMappings::global();
        let reg = global_recipe_registry();
        if !reg.loaded_from_vanilla_json {
            return;
        }
        let book = build_vanilla_recipe_book(maps);

        assert!(
            book.shaped.len() >= 800,
            "expected >= 800 shaped recipes, got {}",
            book.shaped.len()
        );
        assert!(
            book.shapeless.len() >= 1500,
            "expected >= 1500 shapeless/stonecutter/cooking recipes, got {}",
            book.shapeless.len()
        );
        assert!(
            !book.user_data_shapeless.is_empty(),
            "expected non-empty user_data_shapeless (transmute) recipes"
        );
        assert!(
            book.smithing_transform.len() >= 10,
            "expected >= 10 smithing_transform recipes, got {}",
            book.smithing_transform.len()
        );
        assert!(
            book.smithing_trim.len() >= 15,
            "expected >= 15 smithing_trim recipes, got {}",
            book.smithing_trim.len()
        );

        // Verify explicit non-zero canonical block_runtime_ids on key block outputs.
        let key_blocks = [
            "minecraft:crafting_table",
            "minecraft:oak_planks",
            "minecraft:chest",
            "minecraft:furnace",
            "minecraft:torch",
            "minecraft:cobblestone_stairs",
        ];
        for java_name in key_blocks {
            let item = Item::from_name(java_name).expect(java_name);
            let mapping = maps.java_item_entry(i32::from(item.0)).expect(java_name);
            assert_ne!(
                mapping.block_runtime_id, 0,
                "{java_name} mapping must have non-zero block_runtime_id"
            );
            let found = book
                .shaped
                .iter()
                .flat_map(|r| r.outputs.iter())
                .chain(book.shapeless.iter().flat_map(|r| r.outputs.iter()))
                .find(|st| st.network_id == i32::from(mapping.network_id))
                .unwrap_or_else(|| panic!("no recipe produces {java_name}"));
            assert_eq!(
                found.block_runtime_id, mapping.block_runtime_id,
                "recipe output for {java_name} must carry exact BDS block_runtime_id"
            );
            assert_ne!(
                found.block_runtime_id, 0,
                "recipe output for {java_name} must not have block_runtime_id == 0"
            );
        }

        // Verify unique non-zero network IDs and unique recipe_ids across all slices.
        let mut seen_nids = FxHashSet::default();
        let mut seen_rids = FxHashSet::default();
        for r in &book.shaped {
            assert_ne!(r.network_id, 0);
            assert!(seen_nids.insert(r.network_id), "dup nid {}", r.network_id);
            assert!(seen_rids.insert(r.recipe_id.clone()), "dup rid {}", r.recipe_id);
        }
        for r in book.shapeless.iter().chain(&book.user_data_shapeless) {
            assert_ne!(r.network_id, 0);
            assert!(seen_nids.insert(r.network_id), "dup nid {}", r.network_id);
            assert!(seen_rids.insert(r.recipe_id.clone()), "dup rid {}", r.recipe_id);
        }
        for r in &book.smithing_transform {
            assert_ne!(r.network_id, 0);
            assert!(seen_nids.insert(r.network_id), "dup nid {}", r.network_id);
            assert!(seen_rids.insert(r.recipe_id.clone()), "dup rid {}", r.recipe_id);
        }
        for r in &book.smithing_trim {
            assert_ne!(r.network_id, 0);
            assert!(seen_nids.insert(r.network_id), "dup nid {}", r.network_id);
            assert!(seen_rids.insert(r.recipe_id.clone()), "dup rid {}", r.recipe_id);
        }

        // Verify crafting_table lookup has Inventory2x2 + planks tag group (count 4),
        // and chest lookup has CraftingTable3x3 + planks tag group (count 8).
        let ct = book
            .shaped
            .iter()
            .find(|r| r.recipe_id == "minecraft:crafting_table")
            .expect("minecraft:crafting_table recipe");
        let ct_lookup = lookup_vanilla_recipe(ct.network_id).expect("lookup crafting_table");
        assert_eq!(ct_lookup.output_item, "minecraft:crafting_table");
        assert_eq!(ct_lookup.output_count, 1);
        assert_eq!(ct_lookup.station, RecipeStation::Inventory2x2);
        assert_eq!(ct_lookup.required_ingredient_groups.len(), 1);
        assert_eq!(ct_lookup.required_ingredient_groups[0].1, 4);
        assert!(
            ct_lookup.required_ingredient_groups[0]
                .0
                .contains(&"minecraft:birch_planks".to_string()),
            "crafting_table recipe must accept any plank variant"
        );

        let chest = book
            .shaped
            .iter()
            .find(|r| r.recipe_id == "minecraft:chest")
            .expect("minecraft:chest recipe");
        let chest_lookup = lookup_vanilla_recipe(chest.network_id).expect("lookup chest");
        assert_eq!(chest_lookup.station, RecipeStation::CraftingTable3x3);
        assert_eq!(chest_lookup.required_ingredient_groups[0].1, 8);

        // Verify cooking recipes are NOT craftable via lookup_vanilla_recipe.
        let smelt = book
            .shapeless
            .iter()
            .find(|r| r.block == "furnace")
            .expect("furnace recipe");
        assert!(
            lookup_vanilla_recipe(smelt.network_id).is_none(),
            "furnace recipes must not be exposed to CraftRecipeAuto"
        );

        // Decode entire global CraftingData packet back to exact EOF!
        let pkt = global_crafting_data_v2225();
        assert_eq!(pkt.id, PKT_CRAFTING_DATA);
        let mut rd = BedrockReader::new(&pkt.body);

        // 1. Shaped
        let n_shaped = rd.read_var_u32().unwrap() as usize;
        assert_eq!(n_shaped, book.shaped.len());
        for _ in 0..n_shaped {
            let _rid = rd.read_string(256).unwrap();
            let w = rd.read_var_i32().unwrap();
            let h = rd.read_var_i32().unwrap();
            let n_in = rd.read_var_u32().unwrap() as usize;
            assert_eq!(n_in, (w * h) as usize);
            for _ in 0..n_in {
                read_descriptor(&mut rd);
            }
            let n_out = rd.read_var_u32().unwrap() as usize;
            for _ in 0..n_out {
                let (nid, _cnt, _meta, _brid, extra_len) = read_output_item(&mut rd);
                if nid != 0 {
                    assert!(extra_len == 10 || extra_len == 18);
                }
            }
            let _uuid = rd.read_uuid().unwrap();
            let _blk = rd.read_string(64).unwrap();
            let _prio = rd.read_var_i32().unwrap();
            let _sym = rd.read_bool().unwrap();
            read_unlock_req(&mut rd);
            let _netid = rd.read_var_u32().unwrap();
        }
        // 2. Shapeless
        for expected_len in [book.shapeless.len(), 0, book.user_data_shapeless.len(), 0, 0] {
            let n = rd.read_var_u32().unwrap() as usize;
            assert_eq!(n, expected_len);
            for _ in 0..n {
                let _rid = rd.read_string(256).unwrap();
                let n_in = rd.read_var_u32().unwrap() as usize;
                for _ in 0..n_in {
                    read_descriptor(&mut rd);
                }
                let n_out = rd.read_var_u32().unwrap() as usize;
                for _ in 0..n_out {
                    read_output_item(&mut rd);
                }
                let _uuid = rd.read_uuid().unwrap();
                let _blk = rd.read_string(64).unwrap();
                let _prio = rd.read_var_i32().unwrap();
                read_unlock_req(&mut rd);
                let _netid = rd.read_var_u32().unwrap();
            }
        }
        // 7. SmithingTransform
        let n_st = rd.read_var_u32().unwrap() as usize;
        assert_eq!(n_st, book.smithing_transform.len());
        for _ in 0..n_st {
            let _rid = rd.read_string(256).unwrap();
            read_descriptor(&mut rd);
            read_descriptor(&mut rd);
            read_descriptor(&mut rd);
            read_output_item(&mut rd);
            let _blk = rd.read_string(64).unwrap();
            let _netid = rd.read_var_u32().unwrap();
        }
        // 8. SmithingTrim
        let n_tr = rd.read_var_u32().unwrap() as usize;
        assert_eq!(n_tr, book.smithing_trim.len());
        for _ in 0..n_tr {
            let _rid = rd.read_string(256).unwrap();
            read_descriptor(&mut rd);
            read_descriptor(&mut rd);
            read_descriptor(&mut rd);
            let _blk = rd.read_string(64).unwrap();
            let _netid = rd.read_var_u32().unwrap();
        }
        assert_eq!(rd.read_var_u32().unwrap(), 0); // PotionRecipes
        assert_eq!(rd.read_var_u32().unwrap(), 0); // PotionContainerChangeRecipes
        assert_eq!(rd.read_var_u32().unwrap(), 0); // MaterialReducers
        assert!(rd.read_bool().unwrap()); // ClearRecipes
        assert_eq!(rd.remaining(), 0, "expected exact EOF after CraftingData");
    }

    #[test]
    fn vanilla_recipes_have_no_unregistered_ingredients_or_outputs() {
        let maps = BedrockMappings::global();
        let book = build_vanilla_recipe_book(maps);
        let reg_names: FxHashSet<&str> = maps
            .item_registry
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        let check_ing = |rid: &str, ing: &RecipeIngredient| {
            if let RecipeIngredientKind::Item { item_name, .. } = &ing.kind {
                assert!(
                    maps.bedrock_item_by_name(item_name).is_some(),
                    "recipe {rid} references unregistered Bedrock item ingredient {item_name}"
                );
                if !reg_names.is_empty() {
                    assert!(
                        reg_names.contains(item_name.as_str()),
                        "recipe {rid} references ingredient {item_name} absent from BDS ItemRegistry"
                    );
                }
            }
        };
        for r in &book.shaped {
            assert!(
                r.inputs
                    .iter()
                    .any(|i| !matches!(i.kind, RecipeIngredientKind::Empty)),
                "shaped recipe {} has no non-empty ingredients",
                r.recipe_id
            );
            for inp in &r.inputs {
                check_ing(&r.recipe_id, inp);
            }
            for out in &r.outputs {
                assert_ne!(out.network_id, 0, "shaped recipe {} has air output", r.recipe_id);
                if r.block == "crafting_table" && maps.loaded_from_archive {
                    assert_ne!(
                        out.network_id, 1,
                        "crafting_table shaped recipe {} must not fall back to stone (nid=1)",
                        r.recipe_id
                    );
                }
            }
        }
        for r in book.shapeless.iter().chain(book.user_data_shapeless.iter()) {
            assert!(
                !r.inputs.is_empty(),
                "shapeless recipe {} has empty inputs",
                r.recipe_id
            );
            for inp in &r.inputs {
                assert!(
                    !matches!(inp.kind, RecipeIngredientKind::Empty),
                    "shapeless recipe {} contains empty ingredient",
                    r.recipe_id
                );
                check_ing(&r.recipe_id, inp);
            }
            if r.block == "crafting_table" && maps.loaded_from_archive {
                for out in &r.outputs {
                    assert_ne!(
                        out.network_id, 1,
                        "crafting_table shapeless recipe {} must not fall back to stone (nid=1)",
                        r.recipe_id
                    );
                }
            }
        }
        for r in &book.smithing_transform {
            check_ing(&r.recipe_id, &r.template);
            check_ing(&r.recipe_id, &r.base);
            check_ing(&r.recipe_id, &r.addition);
        }
        for r in &book.smithing_trim {
            check_ing(&r.recipe_id, &r.template);
            check_ing(&r.recipe_id, &r.base);
            check_ing(&r.recipe_id, &r.addition);
        }
    }
}
