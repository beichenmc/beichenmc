//! Brewing stand menu + potion brewing — port of
//! `BrewingStandMenu` and
//! `BrewingRecipe` (26.3). 26.3 has no
//! `PotionBrewing` class: the mixes are the `brewing` recipe table
//! (`recipe/brewing/*.json`, `assets/brewing.json`).
//!
//! `PotionBrewing` serves that table; `brewing_menu` is the `BrewingStandMenu`
//! slot layout over the `crate::menus` framework, and `quick_move_brewing` is its
//! `quickMoveStack`. The brewing-stand block entity (`beichen-world::brewing`)
//! ticks the brew timer / fuel and calls `PotionBrewing::mix`.

use std::sync::LazyLock;

use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};
use rustc_hash::FxHashMap;

use crate::click::{move_item_stack_to, MenuCtx};
use crate::menus::{add_player_slots, finish_open};
use crate::{empty_stack, slot_get, slot_may_place, slot_set, Menu, MenuKind, MenuSlot, SlotKind};

/// `PotionSlot.mayPlace` =
/// `PotionIngredient.isPotionInput(itemStack, recipeAccess)` over the brewing table.
pub fn potion_may_place_item(stack: &ItemStack) -> bool {
    VANILLA.is_potion_input(stack)
}

/// `FuelSlot.mayPlaceItem` =
/// `itemStack.has(DataComponents.BREWING_FUEL)`.
/// 26.3 replaced the `#minecraft:brewing_fuel` item tag with the
/// `minecraft:brewing_fuel` data component;
/// `blaze_powder` carries it by default (`new Item.Properties().brewingFuel(ContextIntProviders.BREWING_DEFAULT_USES)`).
pub fn fuel_may_place_item(stack: &ItemStack) -> bool {
    !stack.is_empty() && crate::has_component_id(stack, mc_data::components::BREWING_FUEL)
}

/// `ItemStack.get(POTION_CONTENTS)` fields: the patched component, else the item's prototype default
/// (`PotionContents.EMPTY` on the three potion classes), else none.
/// Returns `(potion entry id, custom name)`.
fn potion_fields(stack: &ItemStack) -> Option<(Option<i32>, Option<String>)> {
    match stack.patch.get(mc_data::components::POTION_CONTENTS) {
        Some(DataComponent::PotionContents(pc)) => Some((pc.potion, pc.custom_name.clone())),
        Some(_) => None,
        None => crate::has_component_id(stack, mc_data::components::POTION_CONTENTS).then_some((None, None)),
    }
}

/// `Potion.name()` of a registry potion: the `long_` and `strong_` variants are built with
/// their base potion's name (`LONG_SWIFTNESS` is `new Potion("swiftness", …)`), so the
/// name is the registry key without the namespace and that prefix. Holds for all 46 entries of the table.
pub fn potion_base_name(registry: &str) -> &str {
    let short = registry.strip_prefix("minecraft:").unwrap_or(registry);
    short.strip_prefix("long_").or_else(|| short.strip_prefix("strong_")).unwrap_or(short)
}

/// `PotionItem.getName`: `PotionContents.getName(descriptionId + ".effect.")` for the
/// potion classes (`ThrowablePotionItem extends PotionItem`). `PotionContents.getName` takes the
/// custom name, else `Potion.name()`, else `empty`. `None` for other items and for a stack without potion
/// contents, which keep their `ITEM_NAME`.
pub fn potion_item_name(stack: &ItemStack) -> Option<String> {
    let prefix = match stack.item.name() {
        "minecraft:potion" => "item.minecraft.potion.effect.",
        "minecraft:splash_potion" => "item.minecraft.splash_potion.effect.",
        "minecraft:lingering_potion" => "item.minecraft.lingering_potion.effect.",
        _ => return None,
    };
    let (potion, custom_name) = potion_fields(stack)?;
    let base = potion.and_then(|id| mc_data::registry::entry_name("minecraft:potion", id)).map(potion_base_name);
    let suffix = custom_name.or_else(|| base.map(str::to_owned)).unwrap_or_else(|| "empty".to_owned());
    let key = format!("{prefix}{suffix}");
    Some(mc_data::lang::en_us(&key).map(str::to_owned).unwrap_or(key))
}

/// The `BrewedPotionTrigger` payload of `PotionSlot.onTake`: a taken stack
/// with a `potion_contents` component raises `brewed_potion` with its potion's registry name, or `""` when the
/// contents hold no potion (`PotionContents.EMPTY`, which vanilla still reports). `None` for a stack without the
/// component (a plain glass bottle), which raises nothing.
pub fn brewed_potion_of(stack: &ItemStack) -> Option<String> {
    let (potion, _) = potion_fields(stack)?;
    let name = potion.and_then(|id| mc_data::registry::entry_name("minecraft:potion", id)).unwrap_or("");
    Some(name.to_owned())
}

/// `PotionContents.createItemStack`: a fresh
/// stack of `item` whose `potion_contents` is `new PotionContents(potion)`
/// (custom color/effects/name cleared).
fn create_item_stack(item: &str, potion: &str) -> ItemStack {
    let mut patch = DataComponentPatch::default();
    patch.set(mc_data::components::POTION_CONTENTS,
        DataComponent::PotionContents(mc_protocol::item::PotionContents {
            // Plain `minecraft:potion` entry id (`Potion.STREAM_CODEC` = holderRegistry).
            potion: mc_data::registry::protocol_id("minecraft:potion", potion),
            custom_color: None,
            custom_effects: Vec::new(),
            custom_name: None,
        }),
    );
    ItemStack {
        item: Item::from_name(item).expect("brewing output is a registered item"),
        count: 1,
        patch,
    }
}

/// `HolderSet` of one registry, resolved at bootstrap to
/// sorted element ids: a `#tag` is the tag's members (`lookupTag`), a bare id a
/// one-element set, a list its ids.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HolderSet(Vec<i32>);

impl HolderSet {
    fn from_ids(mut ids: Vec<i32>) -> Self {
        ids.sort_unstable();
        ids.dedup();
        Self(ids)
    }

    /// `HolderSet.contains` on a registry element id.
    fn contains(&self, id: i32) -> bool {
        self.0.binary_search(&id).is_ok()
    }
}

/// `HolderSetCodec` decode for `registry`. `None` for a
/// shape the codec rejects, an unknown entry, or a `#tag` the generated tags lack. A list
/// holds ids only, so a `#tag` element is rejected.
fn parse_holder_set(registry: &str, v: &serde_json::Value) -> Option<HolderSet> {
    let ids = match v {
        serde_json::Value::String(s) => match s.strip_prefix('#') {
            Some(tag) => mc_data::tags::get(registry, tag)?.to_vec(),
            None => vec![mc_data::registry::protocol_id(registry, s)?],
        },
        serde_json::Value::Array(list) => list
            .iter()
            .map(|e| mc_data::registry::protocol_id(registry, e.as_str().filter(|s| !s.starts_with('#'))?))
            .collect::<Option<Vec<_>>>()?,
        _ => return None,
    };
    Some(HolderSet::from_ids(ids))
}

/// `Ingredient.CODEC`: a non-empty item holder set. The
/// constructor refuses an empty direct list and air in a direct list; a tag is
/// not a direct list, so its members are not checked for air.
fn parse_ingredient(v: &serde_json::Value) -> Option<HolderSet> {
    let set = parse_holder_set("minecraft:item", v)?;
    let is_tag = v.as_str().is_some_and(|s| s.starts_with('#'));
    if set.0.is_empty() || (!is_tag && set.contains(mc_data::item::Item::AIR.0 as i32)) {
        return None;
    }
    Some(set)
}

/// `PotionsPredicate` without `effects`: `potions` is the
/// accepted `minecraft:potion` set, and absent accepts any potion.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PotionsPredicate {
    potions: Option<HolderSet>,
}

impl PotionsPredicate {
    /// `SingleComponentItemPredicate.matches`
    /// over `PotionsPredicate.matches`, effects absent.
    /// The component counts as present when patched or defaulted (`has_component`).
    fn matches(&self, stack: &ItemStack) -> bool {
        if !crate::has_component_id(stack, mc_data::components::POTION_CONTENTS) {
            return false;
        }
        match &self.potions {
            None => true,
            Some(set) => potion_id(stack).is_some_and(|id| set.contains(id)),
        }
    }
}

/// `PotionIngredient`: an item ingredient plus the
/// optional `potion_contents` predicate.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PotionIngredient {
    item: HolderSet,
    potion_contents: Option<PotionsPredicate>,
}

impl PotionIngredient {
    /// `PotionIngredient.test`.
    fn test(&self, stack: &ItemStack) -> bool {
        if !self.item.contains(stack.item.0 as i32) {
            return false;
        }
        match &self.potion_contents {
            None => true,
            Some(predicate) => predicate.matches(stack),
        }
    }
}

/// `PotionIngredient.MAP_CODEC`: `item`, and the optional
/// `potion_contents`.
fn parse_potion_ingredient(v: &serde_json::Value) -> Option<PotionIngredient> {
    let item = parse_ingredient(v.get("item")?)?;
    let potion_contents = match v.get("potion_contents") {
        None => None,
        Some(pc) => Some(parse_potions_predicate(pc)?),
    };
    Some(PotionIngredient { item, potion_contents })
}

/// `PotionsPredicate.CODEC` without `effects`. The
/// effects half needs mob-effect predicates the table does not model, so it is refused.
fn parse_potions_predicate(v: &serde_json::Value) -> Option<PotionsPredicate> {
    if v.get("effects").is_some() {
        return None;
    }
    let potions = match v.get("potions") {
        None => None,
        Some(p) => Some(parse_holder_set("minecraft:potion", p)?),
    };
    Some(PotionsPredicate { potions })
}

/// The stack's `potion_contents.potion` as a `minecraft:potion` protocol id, read from the
/// patch. Every potion item's default is `PotionContents.EMPTY` (no potion), so the patch
/// is the whole value for these items.
fn potion_id(stack: &ItemStack) -> Option<i32> {
    match stack.patch.get(mc_data::components::POTION_CONTENTS) {
        Some(DataComponent::PotionContents(pc)) => pc.potion,
        _ => None,
    }
}

/// One `BrewingRecipe` (26.3 corpus `recipe/brewing/*.json`):
/// `input` and `reagent` are `PotionIngredient`s, and `output` an `ItemStackTemplate`
/// whose `potion_contents.potion` names the result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrewingRecipe {
    input: PotionIngredient,
    reagent: PotionIngredient,
    output_item: String,
    output_potion: String,
}

/// `menu/brewing.json`, loaded at runtime (`gen_recipes.js`).
static BREWING_JSON: LazyLock<&'static str> = LazyLock::new(|| {
    let text = crate::read_menu_asset("brewing.json")
        .unwrap_or_else(|e| panic!("failed to load brewing.json: {e}"));
    Box::leak(text.into_boxed_str())
});

/// `BrewingRecipe.MAP_CODEC` over one `brewing.json` row. The
/// output `ItemStackTemplate` is refused when it has `count` or any component besides
/// `potion_contents`, since the table models neither.
fn parse_row(v: &serde_json::Value) -> Option<BrewingRecipe> {
    let output = v.get("output")?;
    let components = output.get("components")?.as_object()?;
    if output.get("count").is_some() || components.len() != 1 {
        return None;
    }
    let potion = components.get("minecraft:potion_contents")?.get("potion")?.as_str()?;
    Some(BrewingRecipe {
        input: parse_potion_ingredient(v.get("input")?)?,
        reagent: parse_potion_ingredient(v.get("reagent")?)?,
        output_item: output.get("id")?.as_str()?.to_string(),
        output_potion: potion.to_string(),
    })
}

/// `PotionBrewing`'s 26.3 form: the `brewing` recipe table (`RecipeType.BREWING`).
/// `BrewingStandBlockEntity` asks it for `getRecipeFor(BrewingInput)`, the first recipe
/// whose `input` and `reagent` both test true. The shipped
/// table has no repeated (input, reagent) pair, so row order cannot change the match.
pub struct PotionBrewing {
    recipes: Vec<BrewingRecipe>,
    /// `RecipePropertySet.BREWING_INPUTS`: the union of every recipe's input item set,
    /// potion predicates ignored (`ingredient()`).
    input_items: HolderSet,
    /// `RecipePropertySet.BREWING_REAGENTS`: the union of every recipe's reagent item set
    reagent_items: HolderSet,
    /// Reagent item id → the table rows whose reagent set holds it, in table order (`candidates`).
    by_reagent: FxHashMap<i32, Vec<usize>>,
}

/// The server's brewing table. Vanilla builds it from the datapack in
/// `RecipeManager`; ours is static, so one lazily-built instance serves menus
/// and the brewing-stand block entity.
pub static VANILLA: LazyLock<PotionBrewing> = LazyLock::new(PotionBrewing::bootstrap);

impl PotionBrewing {
    /// Loads `assets/brewing.json` (the `RecipeManager` build). The table is a
    /// generated corpus invariant, so a row that does not parse is a generator bug.
    pub fn bootstrap() -> Self {
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&BREWING_JSON).expect("brewing.json is a JSON array");
        let recipes: Vec<BrewingRecipe> = rows
            .iter()
            .map(parse_row)
            .collect::<Option<Vec<_>>>()
            .expect("every brewing.json row matches BrewingRecipe");
        let input_items = HolderSet::from_ids(
            recipes.iter().flat_map(|r| r.input.item.0.iter().copied()).collect(),
        );
        let reagent_items = HolderSet::from_ids(
            recipes.iter().flat_map(|r| r.reagent.item.0.iter().copied()).collect(),
        );
        // The reagent index: a lookup tests only the rows `reagent.test` can accept for its item.
        let mut by_reagent: FxHashMap<i32, Vec<usize>> = FxHashMap::default();
        for (row, recipe) in recipes.iter().enumerate() {
            for &item in &recipe.reagent.item.0 {
                by_reagent.entry(item).or_default().push(row);
            }
        }
        Self { recipes, input_items, reagent_items, by_reagent }
    }

    /// `BREWING_REAGENTS.test`: the ingredient slot.
    pub fn is_ingredient(&self, ingredient: &ItemStack) -> bool {
        self.reagent_items.contains(ingredient.item.0 as i32)
    }

    /// `PotionIngredient.isPotionInput`: the
    /// `BREWING_INPUTS` set, or the `#minecraft:brewing_potion_inputs` item tag
    /// (`potion`, `splash_potion`, `lingering_potion`, `glass_bottle`).
    pub fn is_potion_input(&self, stack: &ItemStack) -> bool {
        if stack.is_empty() {
            return false;
        }
        self.input_items.contains(stack.item.0 as i32)
            || mc_data::tags::item_contains("minecraft:brewing_potion_inputs", stack.item.0)
    }

    /// The recipe `BrewingRecipe.matches` accepts for (source, ingredient):
    /// `input.test(source) && reagent.test(ingredient)`.
    fn find(&self, source: &ItemStack, ingredient: &ItemStack) -> Option<&BrewingRecipe> {
        if source.is_empty() {
            return None;
        }
        self.candidates(ingredient)
            .iter()
            .map(|&row| &self.recipes[row])
            .find(|r| r.input.test(source) && r.reagent.test(ingredient))
    }

    /// The rows whose reagent set holds the ingredient's item, in table order. `reagent.test` can
    /// accept no other row, so a lookup never walks the rest of the table.
    fn candidates(&self, ingredient: &ItemStack) -> &[usize] {
        match self.by_reagent.get(&(ingredient.item.0 as i32)) {
            Some(rows) => rows,
            None => &[],
        }
    }

    /// `BrewingRecipe.matches` for some row: the stand's `isBrewable` test
    /// (`BrewingStandBlockEntity.isBrewable`, quick-check `getRecipeFor`).
    pub fn has_mix(&self, source: &ItemStack, ingredient: &ItemStack) -> bool {
        self.find(source, ingredient).is_some()
    }

    /// `BrewingRecipe.assemble` of the matching row.
    /// The source is returned unchanged when no row matches
    /// (`BrewingStandBlockEntity.doBrew`).
    pub fn mix(&self, ingredient: &ItemStack, source: &ItemStack) -> ItemStack {
        match self.find(source, ingredient) {
            Some(r) => create_item_stack(&r.output_item, &r.output_potion),
            None => source.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// `BrewingStandMenu`
// ---------------------------------------------------------------------------

/// `BrewingStandMenu` factory: bottle slots
/// 0-2 (`PotionSlot`, max stack 1), ingredient 3 (`IngredientsSlot`), fuel 4
/// (`FuelSlot`), then the 36 standard player slots; 4 data slots — 0 = brew
/// ticks, 1 = fuel, 2 = total brew ticks, 3 = total fuel (`checkContainerDataCount`,; `addDataSlots`).
///
/// Slot screen coordinates (56/79/102, 51/58/51; 79,17; 17,17) are not kept
/// on `MenuSlot` — the wire layout is client-derived, same as every other
/// menu in this crate.
pub fn brewing_menu(pos: BlockPos, id: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local_max(0, SlotKind::BrewingPotion, 1));
    menu.slots.push(MenuSlot::local_max(1, SlotKind::BrewingPotion, 1));
    menu.slots.push(MenuSlot::local_max(2, SlotKind::BrewingPotion, 1));
    menu.slots.push(MenuSlot::local(3, SlotKind::BrewingIngredient));
    menu.slots.push(MenuSlot::local(4, SlotKind::BrewingFuel));
    add_player_slots(&mut menu);
    finish_open(&mut menu, MenuKind::Brewing { pos }, id, 5, 4);
    menu
}

/// `BrewingStandMenu.getBrewingTicks`
/// data slot 0.
pub fn get_brewing_ticks(menu: &Menu) -> i32 {
    menu.data.first().copied().unwrap_or(0)
}

/// `BrewingStandMenu.getFuel` — data
/// slot 1.
pub fn get_fuel(menu: &Menu) -> i32 {
    menu.data.get(1).copied().unwrap_or(0)
}

/// `BrewingStandMenu.getTotalBrewingTicks`
/// data slot 2.
pub fn get_total_brewing_ticks(menu: &Menu) -> i32 {
    menu.data.get(2).copied().unwrap_or(0)
}

/// `BrewingStandMenu.getTotalFuel` — data
/// slot 3.
pub fn get_total_fuel(menu: &Menu) -> i32 {
    menu.data.get(3).copied().unwrap_or(0)
}

/// `BrewingStandMenu.quickMoveStack`:
/// fuel → slot 4 (ingredient as fallback), ingredient → slot 3, bottle
/// slots 0-2, otherwise the main-row/hotbar shuffle; local slots → player
/// inventory backwards.
///
/// The fuel branch returns before the common tail in vanilla and relies on
/// `stack` aliasing the source slot; with our by-value stacks the (possibly
/// partial) leftover is written back explicitly.
pub fn quick_move_brewing(ctx: &mut MenuCtx, menu: &mut Menu, index: usize) -> ItemStack {
    let mut stack = slot_get(menu, ctx.inv, index);
    if stack.is_empty() {
        return stack;
    }
    let clicked = stack.clone();
    if index >= 5 {
        // `(slotIndex < 0 || slotIndex > 2) && slotIndex != 3 && slotIndex != 4`
        // — player inventory / hotbar sources.
        if fuel_may_place_item(&clicked) {
            if move_item_stack_to(ctx, menu, &mut stack, 4, 5, false) {
                slot_set(menu, ctx.inv, index, stack);
                return empty_stack();
            }
            if slot_may_place(menu, 3, &stack) && !move_item_stack_to(ctx, menu, &mut stack, 3, 4, false) {
                return empty_stack();
            }
        } else if slot_may_place(menu, 3, &stack) {
            if !move_item_stack_to(ctx, menu, &mut stack, 3, 4, false) {
                return empty_stack();
            }
        } else if potion_may_place_item(&clicked) {
            if !move_item_stack_to(ctx, menu, &mut stack, 0, 3, false) {
                return empty_stack();
            }
        } else if (5..32).contains(&index) {
            if !move_item_stack_to(ctx, menu, &mut stack, 32, 41, false) {
                return empty_stack();
            }
        } else if (32..41).contains(&index) {
            if !move_item_stack_to(ctx, menu, &mut stack, 5, 32, false) {
                return empty_stack();
            }
        } else if !move_item_stack_to(ctx, menu, &mut stack, 5, 41, false) {
            return empty_stack();
        }
    } else {
        if !move_item_stack_to(ctx, menu, &mut stack, 5, 41, true) {
            return empty_stack();
        }
        // `slot.onQuickCraft(stack, clicked)` — the `Slot` default hook is a
        // no-op and none of the brewing slots override it.
    }
    if stack.is_empty() {
        slot_set(menu, ctx.inv, index, empty_stack());
    } else {
        slot_set(menu, ctx.inv, index, stack.clone());
    }
    if stack.count == clicked.count {
        return empty_stack();
    }
    // `slot.onTake(player, clicked)`: the copy from before the move,
    // since a fully moved stack is already empty here and `PotionSlot.onTake` reads its potion.
    let _ = crate::menus::on_take(ctx, menu, index, &clicked);
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::Inventory;
    use crate::menus::quick_move;
    use crate::slot_max_stack;
    use crate::to_slot;

    /// `MenuCtx` requires a `&World`, but the brewing quick-move path never
    /// reads it (`moveItemStackTo` touches only menu + inventory); open a
    /// throwaway world in the temp dir for the tests that need a ctx.
    fn test_world(tag: &str) -> beichen_world::World {
        let dir = std::env::temp_dir().join(format!("beichen-menu-brewing-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        beichen_world::World::open(dir, None).expect("open test world")
    }

    fn test_ctx<'a>(inv: &'a mut Inventory, world: &'a beichen_world::World) -> MenuCtx<'a> {
        MenuCtx {
            inv,
            world,
            maps: None,
            creative: false,
            enchantments: mc_rules::enchant::registry(),
            spectator: false,
            xp_level: 0,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
            bundle_sounds: Vec::new(),
        }
    }

    fn item(name: &str, count: i32) -> ItemStack {
        ItemStack {
            item: Item::from_name(name).expect("test item"),
            count,
            patch: DataComponentPatch::default(),
        }
    }

    fn potion_bottle(kind: &str, potion: &str) -> ItemStack {
        let mut stack = item(kind, 1);
        stack.patch.set_named(
            "potion_contents",
            DataComponent::PotionContents(mc_protocol::item::PotionContents {
                potion: mc_data::registry::protocol_id("minecraft:potion", potion),
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            }),
        );
        stack
    }

    fn potion_of(stack: &ItemStack) -> Option<&'static str> {
        let DataComponent::PotionContents(pc) = stack.patch.get_named("potion_contents")? else {
            return None;
        };
        mc_data::registry::entry_name("minecraft:potion", pc.potion?)
    }

    /// The `recipe/brewing/*.json` files of the 26.3 corpus must be served by the table in both
    /// directions. `brew_parity.rs` walks the generated `assets/brewing.json`; this reads the
    /// vanilla directory itself, so a stale generator output fails here. The recipe corpus guard
    /// in `recipes.rs` skips that directory (its `is_file` gate), so this test is its counterpart.
    #[test]
    fn every_vanilla_brewing_recipe_file_is_served_by_the_table() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = [
            root.join(".vanilla/generated/data/minecraft/recipe/brewing"),
            root.join(".vanilla-cache").join(mc_data::GAME_VERSION).join("generated/data/minecraft/recipe/brewing"),
        ]
        .into_iter()
        .find(|p| p.is_dir())
        .expect("vanilla brewing corpus missing (run `cargo run -p beichen-vanilla-extract -- extract --accept-eula`)");
        let pb = PotionBrewing::bootstrap();
        let mut corpus: Vec<BrewingRecipe> = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("read brewing corpus dir") {
            let path = entry.expect("readable directory entry").path();
            let text = std::fs::read_to_string(&path).expect("readable brewing recipe");
            let json: serde_json::Value = serde_json::from_str(&text).expect("brewing recipe is JSON");
            corpus.push(parse_row(&json).unwrap_or_else(|| panic!("{} matches no BrewingRecipe", path.display())));
        }
        assert_eq!(corpus.len(), pb.recipes.len(), "the table holds exactly the corpus brewing recipes");
        let unserved: Vec<&BrewingRecipe> = corpus.iter().filter(|r| !pb.recipes.contains(r)).collect();
        let unlisted: Vec<&BrewingRecipe> = pb.recipes.iter().filter(|r| !corpus.contains(r)).collect();
        assert!(unserved.is_empty(), "corpus brewing recipes the table does not serve: {unserved:?}");
        assert!(unlisted.is_empty(), "table brewing recipes the corpus lacks: {unlisted:?}");
    }

    #[test]
    fn water_bottle_and_nether_wart_brew_awkward() {
        let pb = PotionBrewing::bootstrap();
        let out = pb.mix(
            &item("minecraft:nether_wart", 1),
            &potion_bottle("minecraft:potion", "minecraft:water"),
        );
        assert_eq!(out.item.name(), "minecraft:potion");
        assert_eq!(potion_of(&out), Some("minecraft:awkward"));
    }

    /// The reagent index changes which rows a lookup walks, never which row it returns: for every
    /// (source, ingredient) pair the table names, the indexed lookup equals the linear first match.
    #[test]
    fn indexed_lookup_matches_the_linear_table_scan() {
        let pb = PotionBrewing::bootstrap();
        let stacks = |ids: Vec<i32>| -> Vec<ItemStack> {
            ids.into_iter()
                .map(|id| ItemStack { item: Item(id as u16), count: 1, patch: DataComponentPatch::default() })
                .collect()
        };
        let sources = stacks(pb.recipes.iter().flat_map(|r| r.input.item.0.iter().copied()).collect());
        let ingredients = stacks(pb.recipes.iter().flat_map(|r| r.reagent.item.0.iter().copied()).collect());
        for ingredient in &ingredients {
            for source in &sources {
                let linear = pb.recipes.iter().find(|r| r.input.test(source) && r.reagent.test(ingredient));
                assert_eq!(pb.find(source, ingredient), linear, "source {source:?}, ingredient {ingredient:?}");
            }
        }
    }

    /// The index keeps a lookup off the rest of the table: every row it omits is one whose reagent
    /// set lacks the ingredient's item, so `reagent.test` rejects it anyway.
    #[test]
    fn reagent_index_omits_only_rows_that_reject_the_ingredient() {
        let pb = PotionBrewing::bootstrap();
        let wart = item("minecraft:nether_wart", 1);
        let rows = pb.candidates(&wart);
        assert!(rows.len() < pb.recipes.len(), "the index narrows the walk ({} of {})", rows.len(), pb.recipes.len());
        for (row, recipe) in pb.recipes.iter().enumerate() {
            if !rows.contains(&row) {
                assert!(!recipe.reagent.test(&wart), "row {row} accepts nether wart but is not indexed");
            }
        }
    }

    /// Microbench, run by hand: `cargo test -p beichen-menu brewing_lookup_cost -- --ignored --nocapture`.
    /// The table walk the reagent index replaced (`linear`, the pre-index `find`) against the indexed
    /// `find`, over every (ingredient, source) pair the table names; the same pairs drive both sides.
    #[test]
    #[ignore]
    fn brewing_lookup_cost() {
        use std::hint::black_box;
        let pb = PotionBrewing::bootstrap();
        let stacks = |ids: Vec<i32>| -> Vec<ItemStack> {
            ids.into_iter()
                .map(|id| ItemStack { item: Item(id as u16), count: 1, patch: DataComponentPatch::default() })
                .collect()
        };
        let sources = stacks(pb.recipes.iter().flat_map(|r| r.input.item.0.iter().copied()).collect());
        let ingredients = stacks(pb.recipes.iter().flat_map(|r| r.reagent.item.0.iter().copied()).collect());
        let linear = |source: &ItemStack, ingredient: &ItemStack| {
            pb.recipes.iter().find(|r| r.input.test(source) && r.reagent.test(ingredient)).is_some()
        };
        let pairs = ingredients.len() * sources.len();
        const ROUNDS: usize = 4;
        let t = std::time::Instant::now();
        for _ in 0..ROUNDS {
            for ingredient in &ingredients {
                for source in &sources {
                    black_box(linear(black_box(source), black_box(ingredient)));
                }
            }
        }
        let before = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..ROUNDS {
            for ingredient in &ingredients {
                for source in &sources {
                    black_box(pb.has_mix(black_box(source), black_box(ingredient)));
                }
            }
        }
        let after = t.elapsed();
        let per = |d: std::time::Duration| d.as_nanos() as f64 / (ROUNDS * pairs) as f64;
        println!(
            "brewing lookup over {pairs} pairs x {ROUNDS} rounds: linear {:.1} ns/lookup, indexed {:.1} ns/lookup",
            per(before),
            per(after)
        );
    }

    #[test]
    fn bare_potion_default_is_empty_not_water() {
        // `Items.POTION`'s default `potion_contents` is `PotionContents.EMPTY`
        // a plain `/give potion` is NOT brewable; only a
        // filled bottle (component with `potion:"minecraft:water"`) is.
        let pb = PotionBrewing::bootstrap();
        let plain = item("minecraft:potion", 1);
        assert_eq!(potion_id(&plain), None);
        assert!(!pb.has_mix(&plain, &item("minecraft:nether_wart", 1)));
    }

    /// `HolderSetCodec` tag form: `#minecraft:brewing_potion_inputs`
    /// expands to the tag's members, the same set `is_potion_input` reads.
    #[test]
    fn ingredient_tag_expands_to_its_members() {
        let set = parse_ingredient(&serde_json::json!("#minecraft:brewing_potion_inputs")).expect("tag parses");
        let id = |name: &str| Item::from_name(name).expect("registered item").0 as i32;
        assert!(set.contains(id("minecraft:potion")));
        assert!(set.contains(id("minecraft:glass_bottle")));
        assert!(!set.contains(id("minecraft:stick")));
        let members = mc_data::tags::get("minecraft:item", "minecraft:brewing_potion_inputs").expect("tag exists");
        assert_eq!(set.0.len(), members.len());
    }

    /// Single-id and list forms of `HolderSetCodec`.
    #[test]
    fn ingredient_single_id_and_list_hold_the_listed_items() {
        let id = |name: &str| Item::from_name(name).expect("registered item").0 as i32;
        let single = parse_ingredient(&serde_json::json!("minecraft:nether_wart")).expect("single id parses");
        assert_eq!(single.0, vec![id("minecraft:nether_wart")]);
        let list = parse_ingredient(&serde_json::json!(["minecraft:sugar", "minecraft:glowstone_dust"]))
            .expect("list parses");
        assert!(list.contains(id("minecraft:sugar")));
        assert!(list.contains(id("minecraft:glowstone_dust")));
        assert!(!list.contains(id("minecraft:nether_wart")));
    }

    /// `Ingredient` refuses an empty list and air in a direct list.
    /// A `#tag` inside a list is not a holder-set element.
    #[test]
    fn ingredient_refuses_empty_air_tag_in_list_and_unknown_names() {
        for bad in [
            serde_json::json!([]),
            serde_json::json!("minecraft:air"),
            serde_json::json!(["minecraft:air"]),
            serde_json::json!(["#minecraft:beds"]),
            serde_json::json!("#minecraft:no_such_tag"),
            serde_json::json!("minecraft:no_such_item"),
        ] {
            assert!(parse_ingredient(&bad).is_none(), "{bad} must be refused");
        }
    }

    /// `PotionsPredicate.matches`: a `potions` list accepts
    /// only the listed potion ids, and the item must be in the ingredient set too.
    #[test]
    fn potion_contents_potions_list_gates_by_potion_id() {
        let pi = parse_potion_ingredient(&serde_json::json!({
            "item": "minecraft:potion",
            "potion_contents": { "potions": ["minecraft:swiftness", "minecraft:awkward"] }
        }))
        .expect("predicate parses");
        assert!(pi.test(&potion_bottle("minecraft:potion", "minecraft:swiftness")));
        assert!(pi.test(&potion_bottle("minecraft:potion", "minecraft:awkward")));
        assert!(!pi.test(&potion_bottle("minecraft:potion", "minecraft:water")));
        assert!(!pi.test(&item("minecraft:potion", 1)), "a potion with no potion is not in the list");
        assert!(!pi.test(&potion_bottle("minecraft:splash_potion", "minecraft:swiftness")));
    }

    /// `potion_contents: {}` is a presence check:
    /// the component must be patched or defaulted, so an item without it does not match.
    #[test]
    fn empty_potion_contents_requires_the_component() {
        let pi = parse_potion_ingredient(&serde_json::json!({
            "item": ["minecraft:glass_bottle", "minecraft:potion"],
            "potion_contents": {}
        }))
        .expect("predicate parses");
        assert!(pi.test(&item("minecraft:potion", 1)), "the default EMPTY component is present");
        assert!(!pi.test(&item("minecraft:glass_bottle", 1)), "a bottle has no potion_contents");
    }

    /// `PotionsPredicate.effects` needs mob-effect predicates the table does not model.
    #[test]
    fn potion_contents_effects_is_refused_at_parse() {
        let v = serde_json::json!({
            "item": "minecraft:potion",
            "potion_contents": { "effects": [] }
        });
        assert!(parse_potion_ingredient(&v).is_none());
    }

    /// `PotionIngredient.isPotionInput`: the input set or the tag.
    #[test]
    fn potion_input_is_the_input_union_or_the_tag() {
        for name in ["minecraft:potion", "minecraft:splash_potion", "minecraft:lingering_potion", "minecraft:glass_bottle"] {
            assert!(VANILLA.is_potion_input(&item(name, 1)), "{name} is a brewing input");
        }
        assert!(!VANILLA.is_potion_input(&item("minecraft:stick", 1)));
        assert!(!VANILLA.is_potion_input(&item("minecraft:nether_wart", 1)));
    }

    #[test]
    fn awkward_potion_and_sugar_brew_swiftness() {
        let pb = PotionBrewing::bootstrap();
        let awkward = potion_bottle("minecraft:potion", "minecraft:awkward");
        assert!(pb.has_mix(&awkward, &item("minecraft:sugar", 1)));
        let out = pb.mix(&item("minecraft:sugar", 1), &awkward);
        assert_eq!(out.item.name(), "minecraft:potion");
        assert_eq!(potion_of(&out), Some("minecraft:swiftness"));
    }

    #[test]
    fn swiftness_and_glowstone_brew_strong_swiftness() {
        let pb = PotionBrewing::bootstrap();
        let out = pb.mix(
            &item("minecraft:glowstone_dust", 1),
            &potion_bottle("minecraft:potion", "minecraft:swiftness"),
        );
        assert_eq!(out.item.name(), "minecraft:potion");
        assert_eq!(potion_of(&out), Some("minecraft:strong_swiftness"));
    }

    #[test]
    fn gunpowder_converts_bottle_to_splash() {
        let pb = PotionBrewing::bootstrap();
        let source = potion_bottle("minecraft:potion", "minecraft:swiftness");
        assert!(pb.has_mix(&source, &item("minecraft:gunpowder", 1)));
        let out = pb.mix(&item("minecraft:gunpowder", 1), &source);
        assert_eq!(out.item.name(), "minecraft:splash_potion");
        assert_eq!(potion_of(&out), Some("minecraft:swiftness"));
    }

    #[test]
    fn dragon_breath_converts_splash_to_lingering() {
        let pb = PotionBrewing::bootstrap();
        let source = potion_bottle("minecraft:splash_potion", "minecraft:swiftness");
        assert!(pb.has_mix(&source, &item("minecraft:dragon_breath", 1)));
        let out = pb.mix(&item("minecraft:dragon_breath", 1), &source);
        assert_eq!(out.item.name(), "minecraft:lingering_potion");
        assert_eq!(potion_of(&out), Some("minecraft:swiftness"));
    }

    #[test]
    fn invalid_brewing_inputs_are_rejected_by_their_slot() {
        let menu = brewing_menu(BlockPos::new(0, 64, 0), 1);
        // Ingredient slot (`IngredientsSlot.mayPlace` = `PotionBrewing.isIngredient`):
        // a stick is in no mix table.
        assert!(!slot_may_place(&menu, 3, &item("minecraft:stick", 1)));
        assert!(slot_may_place(&menu, 3, &item("minecraft:nether_wart", 1)));
        // Blaze powder is a potion ingredient (strength start mix) as well as
        // the fuel.
        assert!(slot_may_place(&menu, 3, &item("minecraft:blaze_powder", 1)));
        // Fuel slot: `itemStack.has(DataComponents.BREWING_FUEL)`
        // which 26.3 gives `blaze_powder` alone.
        assert!(slot_may_place(&menu, 4, &item("minecraft:blaze_powder", 1)));
        assert!(!slot_may_place(&menu, 4, &item("minecraft:sugar", 1)));
        // Bottle slots: potions + glass bottles only, capped at 1.
        assert!(slot_may_place(
            &menu,
            0,
            &potion_bottle("minecraft:potion", "minecraft:water")
        ));
        assert!(slot_may_place(&menu, 0, &item("minecraft:glass_bottle", 16)));
        assert!(!slot_may_place(&menu, 0, &item("minecraft:nether_wart", 1)));
        assert_eq!(slot_max_stack(&menu, 0, &item("minecraft:glass_bottle", 16)), 1);
    }

    #[test]
    fn brewing_menu_layout_has_four_data_slots() {
        let mut menu = brewing_menu(BlockPos::new(0, 64, 0), 7);
        assert_eq!(menu.id, 7);
        assert!(matches!(menu.kind, MenuKind::Brewing { .. }));
        assert_eq!(menu.locals.len(), 5);
        assert_eq!(menu.data.len(), 4);
        assert_eq!(menu.slots.len(), 41);
        assert_eq!(menu.slots[0].kind, SlotKind::BrewingPotion);
        assert_eq!(menu.slots[3].kind, SlotKind::BrewingIngredient);
        assert_eq!(menu.slots[4].kind, SlotKind::BrewingFuel);
        assert_eq!(get_brewing_ticks(&menu), 0);
        assert_eq!(get_fuel(&menu), 0);
        menu.data[0] = 400;
        menu.data[1] = 20;
        assert_eq!(get_brewing_ticks(&menu), 400);
        assert_eq!(get_fuel(&menu), 20);
        menu.data[2] = 400;
        menu.data[3] = 20;
        assert_eq!(get_total_brewing_ticks(&menu), 400);
        assert_eq!(get_total_fuel(&menu), 20);
    }

    #[test]
    fn quick_move_routes_player_items_to_brewing_slots() {
        let world = test_world("quickmove");
        let mut inv = Inventory::default();
        let mut menu = brewing_menu(BlockPos::new(1, 64, 1), 1);

        // Blaze powder (menu slot 5 = main row flat 9) → fuel slot 4 (fuel
        // wins over the ingredient fallback).
        inv.slots[9] = to_slot(item("minecraft:blaze_powder", 1));
        // Water bottle (menu slot 6) → first free bottle slot (0).
        inv.slots[10] = to_slot(potion_bottle("minecraft:potion", "minecraft:water"));
        // Nether wart (menu slot 7) → ingredient slot 3.
        inv.slots[11] = to_slot(item("minecraft:nether_wart", 2));

        {
            let mut ctx = test_ctx(&mut inv, &world);
            let _ = quick_move(&mut ctx, &mut menu, 5);
            let _ = quick_move(&mut ctx, &mut menu, 6);
            let _ = quick_move(&mut ctx, &mut menu, 7);
        }

        assert_eq!(slot_get(&menu, &inv, 4).item.name(), "minecraft:blaze_powder");
        assert_eq!(slot_get(&menu, &inv, 4).count, 1);
        assert!(slot_get(&menu, &inv, 5).is_empty());
        assert_eq!(potion_of(&slot_get(&menu, &inv, 0)), Some("minecraft:water"));
        assert!(slot_get(&menu, &inv, 6).is_empty());
        assert_eq!(slot_get(&menu, &inv, 3).item.name(), "minecraft:nether_wart");
        assert_eq!(slot_get(&menu, &inv, 3).count, 2);
        assert!(slot_get(&menu, &inv, 7).is_empty());

        // A bottle slot routes back into the player inventory backwards
        // (last free player slot, 40 = hotbar 8).
        {
            let mut ctx = test_ctx(&mut inv, &world);
            let _ = quick_move(&mut ctx, &mut menu, 0);
        }
        assert!(slot_get(&menu, &inv, 0).is_empty());
        assert_eq!(potion_of(&slot_get(&menu, &inv, 40)), Some("minecraft:water"));
    }

    /// `PotionItem.getName` reads `Potion.name()` (the base name), not the registry key: `long_swiftness` is
    /// `new Potion("swiftness", …)`, so the hover name is "Potion of Swiftness".
    #[test]
    fn potion_item_name_is_the_base_potion_name() {
        assert_eq!(potion_base_name("minecraft:long_swiftness"), "swiftness");
        assert_eq!(potion_base_name("minecraft:strong_harming"), "harming");
        assert_eq!(potion_base_name("minecraft:water"), "water");
        assert_eq!(potion_item_name(&potion_bottle("minecraft:potion", "minecraft:long_swiftness")).as_deref(), Some("Potion of Swiftness"));
        assert_eq!(potion_item_name(&potion_bottle("minecraft:splash_potion", "minecraft:strong_harming")).as_deref(), Some("Splash Potion of Harming"));
        assert_eq!(potion_item_name(&item("minecraft:potion", 1)).as_deref(), Some("Uncraftable Potion"), "PotionContents.EMPTY default");
        assert_eq!(potion_item_name(&item("minecraft:glass_bottle", 1)), None, "not a PotionItem");
    }

    /// `PotionSlot.onTake` raises `brewed_potion` for any stack with potion_contents, the empty default included;
    /// a plain glass bottle has none.
    #[test]
    fn brewed_potion_payload_follows_the_potion_contents_component() {
        assert_eq!(brewed_potion_of(&potion_bottle("minecraft:potion", "minecraft:long_swiftness")).as_deref(), Some("minecraft:long_swiftness"));
        assert_eq!(brewed_potion_of(&item("minecraft:potion", 1)).as_deref(), Some(""));
        assert_eq!(brewed_potion_of(&item("minecraft:glass_bottle", 1)), None);
    }
}
