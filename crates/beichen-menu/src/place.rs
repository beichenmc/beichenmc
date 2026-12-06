//! `PlaceRecipeHelper` + `ServerPlaceRecipe` — the recipe-book "place" action
//! (`PlaceRecipeHelper`,
//! `ServerPlaceRecipe`).
//!
//! `place_grid` walks the grid the way vanilla does (centring shrunk patterns,
//! skipping the empty cells) and hands each ingredient slot to a callback;
//! `try_place` is the server half: test the grid can be cleared, compute the
//! biggest craftable stack, clamp it to the ingredient stack sizes, clear the
//! grid and move items in.
//!
//! The menu side (`fillCraftSlotsStackedContents`, `clearCraftingContent`,
//! `recipeMatches`, the slot writes) is abstracted by [`CraftingMenuAccess`],
//! exactly like vanilla's inner interface (`ServerPlaceRecipe`).

use mc_data::item::Item;
use mc_protocol::item::ItemStack;

use crate::recipes::{Ingredient, Recipe};
use crate::stacked::{IngredientInfo, StackedContents};

/// `Inventory.isUsableForCrafting` (`Inventory`): not damaged, not enchanted, no custom
/// name. `accountSimpleStack` (`StackedItemContents`) gates on it, and so does
/// `TransientCraftingContainer.fillStackedContents` (`TransientCraftingContainer`).
pub fn usable_for_crafting(stack: &ItemStack) -> bool {
    if crate::is_damaged(stack) {
        return false;
    }
    // `isEnchanted()`: a non-empty `enchantments` map.
    let enchanted = match crate::patched_id(stack, mc_data::components::ENCHANTMENTS) {
        Some(mc_protocol::item::DataComponent::Enchantments(l)) => !l.is_empty(),
        _ => false,
    };
    !enchanted && !crate::has_component_id(stack, mc_data::components::CUSTOM_NAME)
}

/// The inventory half of `ServerPlaceRecipe`: the 36 `items` slots the
/// placement pulls from (`Inventory.findSlotMatchingCraftingIngredient`,
/// `Inventory`, and `removeItem`/`removeItemNoUpdate`), addressed
/// in vanilla `Inventory.items` index order (hotbar 0..8, main 9..35) over the
/// port's flat 46-slot container (`crate::inventory::Inventory::items_slot`).
pub struct InventoryView<'a> {
    pub inv: &'a mut crate::inventory::Inventory,
}

impl InventoryView<'_> {
    pub fn new(inv: &mut crate::inventory::Inventory) -> InventoryView<'_> {
        InventoryView { inv }
    }

    /// Flat container slot of vanilla `items` index `i`.
    fn flat(i: usize) -> usize {
        crate::inventory::Inventory::items_slot(i)
    }

    fn get(&self, i: usize) -> ItemStack {
        self.inv.slots[Self::flat(i)].0.clone().unwrap_or_else(crate::empty_stack)
    }

    fn set(&mut self, i: usize, stack: ItemStack) {
        let flat = Self::flat(i);
        self.inv.slots[flat] = crate::to_slot(stack);
        self.inv.dirty.insert(flat);
    }

    fn count(&self, i: usize) -> i32 {
        self.inv.slots[Self::flat(i)].0.as_ref().map_or(0, |s| s.count)
    }

    /// `Inventory.isUsableForCrafting` (`Inventory`), empty stacks excluded.
    fn usable(stack: &ItemStack) -> bool {
        !stack.is_empty() && usable_for_crafting(stack)
    }

    /// `Inventory.findSlotMatchingCraftingIngredient`.
    fn find_slot_matching(&self, item: Item, existing: &ItemStack) -> Option<usize> {
        (0..36usize).find(|&i| {
            let stack = self.get(i);
            !stack.is_empty()
                && stack.item == item
                && Self::usable(&stack)
                && (existing.is_empty() || crate::same_item_same_components(existing, &stack))
        })
    }

    /// `Inventory.getSlotWithRemainingSpace`.
    fn slot_with_remaining_space(&self, stack: &ItemStack) -> Option<usize> {
        (0..36usize).find(|&i| {
            let s = self.get(i);
            !s.is_empty()
                && crate::same_item_same_components(&s, stack)
                && crate::is_stackable(&s)
                && s.count < crate::max_stack_size(&s)
        })
    }

    /// `Inventory.getFreeSlot`.
    fn free_slot(&self) -> Option<usize> {
        (0..36usize).find(|&i| self.get(i).is_empty())
    }

    /// `Inventory.removeItem(slot, count)`.
    fn remove(&mut self, slot: usize, count: i32) -> ItemStack {
        let current = self.get(slot);
        let taken = current.count.min(count);
        let mut out = current;
        out.count = taken;
        let mut rest = self.get(slot);
        rest.count -= taken;
        self.set(slot, if rest.count <= 0 { crate::empty_stack() } else { rest });
        out
    }

    /// `Inventory.removeItemNoUpdate(slot)`.
    fn remove_no_update(&mut self, slot: usize) -> ItemStack {
        let taken = self.get(slot);
        self.set(slot, crate::empty_stack());
        taken
    }

    /// `Inventory.getNonEquipmentItems()` — the 36 `items` slots.
    fn non_equipment_items(&self) -> Vec<ItemStack> {
        (0..36usize).map(|i| self.get(i)).collect()
    }
}

/// `ServerPlaceRecipe.CraftingMenuAccess` (`ServerPlaceRecipe`).
pub trait CraftingMenuAccess {
    /// `fillCraftSlotsStackedContents`: account the grid contents.
    fn fill_craft_slots_stacked_contents(&self, contents: &mut StackedContents);
    /// `clearCraftingContent`: empty the grid (and the result slot).
    fn clear_crafting_content(&mut self);
    /// `Slot.getItem()` of a slot the placement clears (a grid cell, or a furnace result).
    fn grid_item(&self, grid: usize) -> ItemStack;
    /// `Slot.getItem()`/`set` for a slot the placement clears.
    fn set_grid_item(&mut self, grid: usize, stack: ItemStack);
}


/// `PlaceRecipeHelper.Output<T>` (`PlaceRecipeHelper`).
pub trait Output {
    /// `ingredient_index` is `PlacementInfo.EMPTY_SLOT` (-1) for an empty
    /// pattern cell; `ServerPlaceRecipe`'s lambda skips those.
    fn add_item_to_slot(&mut self, ingredient_index: i32, grid_index: usize, grid_x: usize, grid_y: usize);
}

/// `PlaceRecipeHelper.placeRecipe(gridW, gridH, recipe, entries, output)`
/// : a shaped recipe uses its own size, everything else fills the
/// whole grid.
pub fn place_recipe(
    grid_width: usize,
    grid_height: usize,
    recipe: &Recipe,
    entries: &[i32],
    output: &mut dyn Output,
) {
    match recipe {
        Recipe::Shaped { width, height, .. } => {
            place_recipe_sized(grid_width, grid_height, *width, *height, entries, output)
        }
        _ => place_recipe_sized(grid_width, grid_height, grid_width, grid_height, entries, output),
    }
}

/// `PlaceRecipeHelper.placeRecipe(gridW, gridH, recipeW, recipeH, entries, output)`
///  — the centring walk. `entries` are the
/// `slotsToIngredientIndex` values (`-1` = empty cell).
pub fn place_recipe_sized(
    grid_width: usize,
    grid_height: usize,
    recipe_width: usize,
    recipe_height: usize,
    entries: &[i32],
    output: &mut dyn Output,
) {
    // `Iterator<T> iterator = entries.iterator()` — the entry is consumed
    // inside the `addIngredientToSlot` branch only, so the `break` below (the
    // `totalRecipeWidthInGrid == gridXPos` tail) does not eat one.
    let mut cursor = 0usize;
    let mut grid_index = 0usize;
    let mut grid_y = 0usize;
    while grid_y < grid_height {
        let should_center_recipe = (recipe_height as f32) < grid_height as f32 / 2.0;
        let start_pos_center_recipe = mth_floor(grid_height as f32 / 2.0 - recipe_height as f32 / 2.0);
        if should_center_recipe && start_pos_center_recipe > grid_y {
            grid_index += grid_width;
            grid_y += 1;
        }
        for grid_x in 0..grid_width {
            // `if (!iterator.hasNext()) return;`
            if cursor >= entries.len() {
                return;
            }
            let should_center_recipe = (recipe_width as f32) < grid_width as f32 / 2.0;
            let start_pos_center_recipe = mth_floor(grid_width as f32 / 2.0 - recipe_width as f32 / 2.0);
            let mut total_recipe_width_in_grid = recipe_width;
            let mut add_ingredient_to_slot = grid_x < recipe_width;
            if should_center_recipe {
                total_recipe_width_in_grid = start_pos_center_recipe + recipe_width;
                add_ingredient_to_slot =
                    start_pos_center_recipe <= grid_x && grid_x < start_pos_center_recipe + recipe_width;
            }
            if add_ingredient_to_slot {
                let entry = entries[cursor];
                cursor += 1;
                output.add_item_to_slot(entry, grid_index, grid_x, grid_y);
            } else if total_recipe_width_in_grid == grid_x {
                grid_index += grid_width - grid_x;
                break;
            }
            grid_index += 1;
        }
        grid_y += 1;
    }
}

/// `placeRecipe` through the plan: shaped recipes use the pattern size
/// (converted to a `slotsToIngredientIndex` list already in `plan.entries`),
/// everything else fills the whole grid.
fn place_plan(grid_width: usize, grid_height: usize, plan: &PlacementPlan, output: &mut dyn Output) {
    match &plan.shaped {
        Some((w, h, _)) => place_recipe_sized(grid_width, grid_height, *w, *h, &plan.entries, output),
        None => place_recipe_sized(grid_width, grid_height, grid_width, grid_height, &plan.entries, output),
    }
}

/// `Mth.floor(float)`.
fn mth_floor(v: f32) -> usize {
    v.floor().max(0.0) as usize
}

/// The placement data `ServerPlaceRecipe` needs from a recipe: its
/// `PlacementInfo` (ingredients + grid-slot map) and, for shaped recipes, the
/// pattern size `PlaceRecipeHelper` lays out.
#[derive(Clone, Debug)]
pub struct PlacementPlan {
    pub ingredients: Vec<Ingredient>,
    /// `PlacementInfo.slotsToIngredientIndex` (-1 = empty cell).
    pub entries: Vec<i32>,
    /// `Some((width, height, cells))` for a `ShapedRecipe`
    /// (`PlaceRecipeHelper` uses the pattern size); `None` = the full grid.
    pub shaped: Option<(usize, usize, Vec<Option<Ingredient>>)>,
}

impl PlacementPlan {
    /// `Recipe.placementInfo()` as a plan; `None` for special recipes.
    pub fn of_recipe(recipe: &Recipe) -> Option<Self> {
        let info = crate::recipebook::placement_info(recipe)?;
        let shaped = match recipe {
            Recipe::Shaped { width, height, ingredients, .. } => Some((*width, *height, ingredients.clone())),
            _ => None,
        };
        Some(Self { ingredients: info.ingredients, entries: info.slots_to_ingredient_index, shaped })
    }
}

/// `RecipeBookMenu.PostPlaceAction` (`RecipeBookMenu`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostPlaceAction {
    Nothing,
    PlaceGhostRecipe,
}

/// The result of [`try_place`].
#[derive(Clone, Debug, PartialEq)]
pub struct PlaceOutcome {
    pub action: PostPlaceAction,
    /// `amountToCraft` actually placed (0 for the ghost path).
    pub amount: i32,
    /// What `Inventory.placeItemBackInInventory` could not fit while clearing the grid.
    /// Vanilla drops it with `Prediction.SERVER_ONLY` (`ServerPlaceRecipe`,
    /// `Inventory`), so the caller must drop each stack.
    pub dropped: Vec<ItemStack>,
}

/// `ServerPlaceRecipe.placeRecipe` + `tryPlaceRecipe` for a recipe.
#[allow(clippy::too_many_arguments)]
pub fn try_place(
    menu: &mut dyn CraftingMenuAccess,
    inventory: &mut InventoryView<'_>,
    recipe: &Recipe,
    grid_width: usize,
    grid_height: usize,
    grid_slots: usize,
    slots_to_clear: &[usize],
    use_max_items: bool,
    allow_dropping_items_to_clear: bool,
) -> PlaceOutcome {
    let Some(plan) = PlacementPlan::of_recipe(recipe) else {
        return PlaceOutcome { action: PostPlaceAction::Nothing, amount: 0, dropped: Vec::new() };
    };
    try_place_plan(
        menu,
        inventory,
        &plan,
        grid_width,
        grid_height,
        grid_slots,
        slots_to_clear,
        use_max_items,
        allow_dropping_items_to_clear,
    )
}

/// The plan-driven half of [`try_place`] — also used by the cooking menus,
/// whose recipes are not `Recipe` variants (their plan is the single input).
#[allow(clippy::too_many_arguments)]
pub fn try_place_plan(
    menu: &mut dyn CraftingMenuAccess,
    inventory: &mut InventoryView<'_>,
    plan: &PlacementPlan,
    grid_width: usize,
    grid_height: usize,
    grid_slots: usize,
    slots_to_clear: &[usize],
    use_max_items: bool,
    allow_dropping_items_to_clear: bool,
) -> PlaceOutcome {
    let mut dropped = Vec::new();
    if plan.entries.is_empty() {
        return PlaceOutcome { action: PostPlaceAction::Nothing, amount: 0, dropped };
    }
    if !allow_dropping_items_to_clear && !test_clear_grid(inventory, grid_slots, menu) {
        return PlaceOutcome { action: PostPlaceAction::Nothing, amount: 0, dropped };
    }
    let mut available = StackedContents::new();
    fill_inventory(&mut available, inventory);
    menu.fill_craft_slots_stacked_contents(&mut available);
    let can_craft = {
        let refs: Vec<&dyn IngredientInfo> = plan.ingredients.iter().map(|i| i as &dyn IngredientInfo).collect();
        available.try_pick(&refs, 1, None)
    };
    if !can_craft {
        clear_grid(menu, inventory, slots_to_clear, &mut dropped);
        return PlaceOutcome { action: PostPlaceAction::PlaceGhostRecipe, amount: 0, dropped };
    }
    let amount = place(menu, inventory, plan, grid_width, grid_height, grid_slots, slots_to_clear, use_max_items, &mut dropped);
    PlaceOutcome { action: PostPlaceAction::Nothing, amount, dropped }
}

/// `recipeMatches`: does the grid already hold this plan's ingredients?
/// `ShapedRecipe.matches` / `ShapelessRecipe.matches` expressed on the
/// placement data (`ShapedRecipePattern.matches`, `ShapelessRecipe`).
fn grid_matches(menu: &dyn CraftingMenuAccess, plan: &PlacementPlan, grid_width: usize, grid_height: usize) -> bool {
    let items: Vec<mc_protocol::item::ItemStack> = (0..grid_width * grid_height).map(|i| menu.grid_item(i)).collect();
    let Some(input) = crate::recipes::positioned_input(grid_width, grid_height, &items) else {
        return false;
    };
    match &plan.shaped {
        Some((w, h, cells)) => {
            let count = cells.iter().filter(|c| c.is_some()).count();
            if input.ingredient_count != count || input.width != *w || input.height != *h {
                return false;
            }
            for y in 0..*h {
                for x in 0..*w {
                    let expected = &cells[x + y * w];
                    let actual = &input.items[x + y * input.width];
                    let ok = match expected {
                        Some(i) => i.test(actual),
                        None => actual.is_empty(),
                    };
                    if !ok {
                        return false;
                    }
                }
            }
            true
        }
        None => crate::recipes::ingredients_match(&plan.ingredients, &input),
    }
}

/// Account the player's inventory (`Inventory.fillStackedContents`,
/// `Inventory` → `accountSimpleStack`).
fn fill_inventory(contents: &mut StackedContents, inventory: &InventoryView<'_>) {
    for stack in inventory.non_equipment_items() {
        if InventoryView::usable(&stack) {
            contents.account(stack.item, crate::max_stack_size(&stack).min(stack.count));
        }
    }
}

/// `ServerPlaceRecipe.clearGrid`: every slot to clear goes back
/// to the inventory, then the menu empties its crafting content. What does
/// not fit is pushed to `dropped`.
fn clear_grid(menu: &mut dyn CraftingMenuAccess, inventory: &mut InventoryView<'_>, slots_to_clear: &[usize], dropped: &mut Vec<ItemStack>) {
    for &slot in slots_to_clear {
        let stack = menu.grid_item(slot);
        if stack.is_empty() {
            continue;
        }
        if let Some(overflow) = place_item_back_in_inventory(inventory, stack.clone()) {
            dropped.push(overflow);
        }
        menu.set_grid_item(slot, stack);
    }
    menu.clear_crafting_content();
}

/// `Inventory.placeItemBackInInventory(stack, false)`: top up
/// partial stacks, then free slots. Returns what does not fit; vanilla
/// drops it at the player's feet (`Inventory`).
fn place_item_back_in_inventory(inventory: &mut InventoryView<'_>, mut stack: ItemStack) -> Option<ItemStack> {
    while !stack.is_empty() {
        let slot = inventory
            .slot_with_remaining_space(&stack)
            .or_else(|| inventory.free_slot());
        let Some(slot) = slot else {
            return Some(stack);
        };
        let current = inventory.get(slot);
        let space = crate::max_stack_size(&stack) - current.count;
        let take = space.min(stack.count);
        if current.is_empty() {
            // `Inventory.addResource`'s empty-slot branch: the slot takes the
            // item itself (merging into an empty stack would keep the air item).
            let mut fresh = stack.clone();
            fresh.count = take;
            inventory.set(slot, fresh);
        } else {
            let mut merged = current;
            merged.count += take;
            inventory.set(slot, merged);
        }
        stack.count -= take;
    }
    None
}

/// `ServerPlaceRecipe.testClearGrid`.
fn test_clear_grid(inventory: &InventoryView<'_>, grid_slots: usize, menu: &dyn CraftingMenuAccess) -> bool {
    let mut free_slots: Vec<ItemStack> = Vec::new();
    let free_slots_in_inventory = inventory.non_equipment_items().iter().filter(|s| s.is_empty()).count();
    for slot in 0..grid_slots {
        let mut stack = menu.grid_item(slot);
        if stack.is_empty() {
            continue;
        }
        let slot_id = inventory.slot_with_remaining_space(&stack);
        if slot_id.is_none() && free_slots.len() <= free_slots_in_inventory {
            let mut consumed = false;
            for listed in free_slots.iter_mut() {
                if crate::same_item(listed, &stack)
                    && listed.count != crate::max_stack_size(listed)
                    && listed.count + stack.count <= crate::max_stack_size(listed)
                {
                    listed.count += stack.count;
                    stack.count = 0;
                    consumed = true;
                    break;
                }
            }
            if !consumed {
                if free_slots.len() >= free_slots_in_inventory {
                    return false;
                }
                free_slots.push(stack);
            }
        } else if slot_id.is_none() {
            return false;
        }
    }
    true
}

/// `ServerPlaceRecipe.placeRecipe`.
#[allow(clippy::too_many_arguments)]
fn place(
    menu: &mut dyn CraftingMenuAccess,
    inventory: &mut InventoryView<'_>,
    plan: &PlacementPlan,
    grid_width: usize,
    grid_height: usize,
    grid_slots: usize,
    slots_to_clear: &[usize],
    use_max_items: bool,
    dropped: &mut Vec<ItemStack>,
) -> i32 {
    let recipe_matches_placed = grid_matches(menu, plan, grid_width, grid_height);
    let mut available = StackedContents::new();
    fill_inventory(&mut available, inventory);
    menu.fill_craft_slots_stacked_contents(&mut available);
    let refs: Vec<&dyn IngredientInfo> = plan.ingredients.iter().map(|i| i as &dyn IngredientInfo).collect();
    let biggest_craftable_stack = available.try_pick_all(&refs, i32::MAX, None);
    if recipe_matches_placed {
        for slot in 0..grid_slots {
            let stack = menu.grid_item(slot);
            if !stack.is_empty()
                && crate::max_stack_size(&stack).min(biggest_craftable_stack) < stack.count + 1
            {
                return 0;
            }
        }
    }
    let amount_to_craft = calculate_amount_to_craft(inventory, menu, grid_slots, use_max_items, biggest_craftable_stack, recipe_matches_placed);
    let mut items_used_per_ingredient: Vec<Item> = Vec::new();
    let can = {
        let refs: Vec<&dyn IngredientInfo> = plan.ingredients.iter().map(|i| i as &dyn IngredientInfo).collect();
        let mut available = StackedContents::new();
        fill_inventory(&mut available, inventory);
        menu.fill_craft_slots_stacked_contents(&mut available);
        available.try_pick(&refs, amount_to_craft, Some(&mut |item| items_used_per_ingredient.push(item)))
    };
    if !can {
        return 0;
    }
    let mut adjusted = clamp_to_max_stack_size(amount_to_craft, &items_used_per_ingredient);
    if adjusted != amount_to_craft {
        items_used_per_ingredient.clear();
        let refs: Vec<&dyn IngredientInfo> = plan.ingredients.iter().map(|i| i as &dyn IngredientInfo).collect();
        let mut available = StackedContents::new();
        fill_inventory(&mut available, inventory);
        menu.fill_craft_slots_stacked_contents(&mut available);
        if !available.try_pick(&refs, adjusted, Some(&mut |item| items_used_per_ingredient.push(item))) {
            return 0;
        }
        adjusted = adjusted.max(0);
    }
    clear_grid(menu, inventory, slots_to_clear, dropped);
    let mut writer = GridWriter {
        inventory,
        menu,
        items_used_per_ingredient: &items_used_per_ingredient,
        remaining: adjusted,
        ok: true,
    };
    place_plan(grid_width, grid_height, plan, &mut writer);
    adjusted
}

/// `ServerPlaceRecipe.clampToMaxStackSize`.
fn clamp_to_max_stack_size(mut value: i32, items: &[Item]) -> i32 {
    for item in items {
        // `item.components().getOrDefault(MAX_STACK_SIZE, 1)`.
        value = value.min(item.max_stack_size() as i32);
    }
    value
}

/// `ServerPlaceRecipe.calculateAmountToCraft`.
fn calculate_amount_to_craft(
    _inventory: &InventoryView<'_>,
    menu: &dyn CraftingMenuAccess,
    grid_slots: usize,
    use_max_items: bool,
    biggest_craftable_stack: i32,
    recipe_matches_placed: bool,
) -> i32 {
    if use_max_items {
        return biggest_craftable_stack;
    }
    if recipe_matches_placed {
        let mut smallest = i32::MAX;
        for slot in 0..grid_slots {
            let stack = menu.grid_item(slot);
            if !stack.is_empty() && smallest > stack.count {
                smallest = stack.count;
            }
        }
        if smallest != i32::MAX {
            smallest += 1;
        }
        return smallest;
    }
    1
}

/// The lambda `ServerPlaceRecipe.placeRecipe` passes to `PlaceRecipeHelper`
/// : move `remaining` items of the picked ingredient into the
/// target grid slot.
struct GridWriter<'a, 'b, 'c> {
    inventory: &'a mut InventoryView<'b>,
    menu: &'a mut dyn CraftingMenuAccess,
    items_used_per_ingredient: &'c [Item],
    remaining: i32,
    ok: bool,
}

impl Output for GridWriter<'_, '_, '_> {
    fn add_item_to_slot(&mut self, ingredient_index: i32, grid_index: usize, _grid_x: usize, _grid_y: usize) {
        // `if (ingredientIndex != -1)`: the placement map's empty cells.
        if !self.ok || ingredient_index == -1 {
            return;
        }
        let Some(&item) = self.items_used_per_ingredient.get(ingredient_index as usize) else { return };
        let mut remaining = self.remaining;
        while remaining > 0 {
            remaining = move_item_to_grid(self.inventory, self.menu, grid_index, item, remaining);
            if remaining == -1 {
                self.ok = false;
                return;
            }
        }
    }
}

/// `ServerPlaceRecipe.moveItemToGrid`.
fn move_item_to_grid(
    inventory: &mut InventoryView<'_>,
    menu: &mut dyn CraftingMenuAccess,
    grid_index: usize,
    item: Item,
    count: i32,
) -> i32 {
    let item_in_target_slot = menu.grid_item(grid_index);
    let Some(inventory_slot) = inventory.find_slot_matching(item, &item_in_target_slot) else {
        return -1;
    };
    let inventory_count = inventory.count(inventory_slot);
    let taken = if count < inventory_count {
        inventory.remove(inventory_slot, count)
    } else {
        inventory.remove_no_update(inventory_slot)
    };
    let taken_count = taken.count;
    if item_in_target_slot.is_empty() {
        menu.set_grid_item(grid_index, taken);
    } else {
        let mut grown = item_in_target_slot;
        grown.count += taken_count;
        menu.set_grid_item(grid_index, grown);
    }
    count - taken_count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> Item {
        Item::from_name(name).unwrap()
    }

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack { item: item(name), count, patch: Default::default() }
    }

    /// A `CraftingMenuAccess` over a bare grid: index order = the crafting
    /// grid row-major. `recipe_matches` is a flag the tests set.
    struct Grid {
        items: Vec<ItemStack>,
    }

    impl Grid {
        fn new(n: usize) -> Self {
            Self { items: vec![crate::empty_stack(); n] }
        }
    }

    impl CraftingMenuAccess for Grid {
        fn fill_craft_slots_stacked_contents(&self, contents: &mut StackedContents) {
            for s in &self.items {
                if InventoryView::usable(s) {
                    contents.account(s.item, crate::max_stack_size(s).min(s.count));
                }
            }
        }
        fn clear_crafting_content(&mut self) {
            for s in &mut self.items {
                *s = crate::empty_stack();
            }
        }
        fn grid_item(&self, grid: usize) -> ItemStack {
            self.items.get(grid).cloned().unwrap_or_else(crate::empty_stack)
        }
        fn set_grid_item(&mut self, grid: usize, stack: ItemStack) {
            if grid < self.items.len() {
                self.items[grid] = stack;
            }
        }
    }

    struct Collector {
        slots: Vec<(i32, usize, usize, usize)>,
    }

    impl Output for Collector {
        fn add_item_to_slot(&mut self, ingredient: i32, grid: usize, x: usize, y: usize) {
            self.slots.push((ingredient, grid, x, y));
        }
    }

    fn shaped(id: &str, width: usize, height: usize, ingredients: Vec<Option<Ingredient>>) -> Recipe {
        let count = ingredients.iter().filter(|i| i.is_some()).count();
        Recipe::Shaped {
            id: id.into(),
            width,
            height,
            ingredients,
            ingredient_count: count,
            symmetrical: true,
            result: crate::recipes::ResultSpec {
                item: item("minecraft:crafting_table"),
                count: 1,
                patch: Default::default(),
            },
        }
    }

    fn ing(name: &str) -> Option<Ingredient> {
        Some(Ingredient::Items(vec![item(name)]))
    }

    /// A 1x1 recipe in a 2x2 grid lands bottom-right
    /// (`startPosCenterRecipe = floor(2/2 - 1/2) = 0`... vanilla only centres
    /// when `recipeSize < gridSize / 2`, and `1 < 1.0` is false, so a 1x1 in
    /// 2x2 is placed at (0,0)).
    #[test]
    fn one_by_one_in_two_by_two_is_top_left() {
        let recipe = shaped("t", 1, 1, vec![ing("minecraft:oak_planks")]);
        let mut c = Collector { slots: Vec::new() };
        place_recipe(2, 2, &recipe, &[0], &mut c);
        assert_eq!(c.slots, vec![(0, 0, 0, 0)]);
    }

    /// A 1x1 recipe in the 3x3 table is centred: `1 < 1.5` → offset 1, so the
    /// item goes to grid index 4 (the centre cell).
    #[test]
    fn one_by_one_in_three_by_three_is_centred() {
        let recipe = shaped("t", 1, 1, vec![ing("minecraft:oak_planks")]);
        let mut c = Collector { slots: Vec::new() };
        place_recipe(3, 3, &recipe, &[0], &mut c);
        assert_eq!(c.slots, vec![(0, 4, 1, 1)]);
    }

    /// The 2x2 crafting table (shaped 2x2) fills all four cells of a 2x2 grid
    /// and of the 3x3 grid's top-left block.
    #[test]
    fn two_by_two_pattern() {
        let recipe = shaped(
            "t",
            2,
            2,
            vec![ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks")],
        );
        let mut c = Collector { slots: Vec::new() };
        place_recipe(2, 2, &recipe, &[0, 1, 2, 3], &mut c);
        assert_eq!(c.slots, vec![(0, 0, 0, 0), (1, 1, 1, 0), (2, 2, 0, 1), (3, 3, 1, 1)]);
        // 3x3: `2 < 1.5` false → top-left, indices 0,1,3,4.
        let mut c = Collector { slots: Vec::new() };
        place_recipe(3, 3, &recipe, &[0, 1, 2, 3], &mut c);
        assert_eq!(c.slots, vec![(0, 0, 0, 0), (1, 1, 1, 0), (2, 3, 0, 1), (3, 4, 1, 1)]);
    }

    /// The boat pattern (`# #` / `###`) keeps its hole: the empty cell is -1
    /// and consumes no ingredient entry.
    #[test]
    fn holes_are_skipped() {
        let recipe = shaped(
            "boat",
            3,
            2,
            vec![
                ing("minecraft:oak_planks"),
                None,
                ing("minecraft:oak_planks"),
                ing("minecraft:oak_planks"),
                ing("minecraft:oak_planks"),
                ing("minecraft:oak_planks"),
            ],
        );
        let mut c = Collector { slots: Vec::new() };
        place_recipe(3, 3, &recipe, &[0, -1, 1, 2, 3, 4], &mut c);
        // `# #` / `###` in a 3x3 grid: row 0 has the hole at x=1.
        assert_eq!(c.slots[0], (0, 0, 0, 0));
        assert_eq!(c.slots[1], (-1, 1, 1, 0), "the -1 entry reaches the output as-is");
        assert_eq!(c.slots[2], (1, 2, 2, 0));
        assert_eq!(c.slots[3], (2, 3, 0, 1));
    }

    /// A shapeless recipe is treated as a full-grid pattern: every grid cell
    /// gets the next ingredient.
    #[test]
    fn shapeless_fills_the_whole_grid() {
        let recipe = Recipe::Shapeless {
            id: "s".into(),
            ingredients: vec![
                Ingredient::Items(vec![item("minecraft:oak_planks")]),
                Ingredient::Items(vec![item("minecraft:stick")]),
            ],
            result: crate::recipes::ResultSpec {
                item: item("minecraft:crafting_table"),
                count: 1,
                patch: Default::default(),
            },
        };
        let mut c = Collector { slots: Vec::new() };
        place_recipe(2, 2, &recipe, &[0, 1], &mut c);
        assert_eq!(c.slots, vec![(0, 0, 0, 0), (1, 1, 1, 0)]);
    }

    /// An inventory whose vanilla `items` slots 0.. hold `stacks`
    /// (hotbar-first order via `items_slot`).
    fn inventory_with(stacks: &[ItemStack]) -> crate::inventory::Inventory {
        let mut inv = crate::inventory::Inventory::default();
        for (i, stack) in stacks.iter().enumerate() {
            inv.slots[crate::inventory::Inventory::items_slot(i)] = crate::to_slot(stack.clone());
        }
        inv
    }

    fn count_at(inv: &crate::inventory::Inventory, vanilla_index: usize) -> i32 {
        inv.slots[crate::inventory::Inventory::items_slot(vanilla_index)].0.as_ref().map_or(0, |s| s.count)
    }

    /// A 2x2 planks recipe with four planks in the inventory: one craft is
    /// placed, four planks move into the grid.
    #[test]
    fn place_moves_items_into_the_grid() {
        let mut inv = inventory_with(&[stack("minecraft:oak_planks", 4)]);
        let mut grid = Grid::new(4);
        let recipe = shaped(
            "t",
            2,
            2,
            vec![ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks")],
        );
        let out = {
            let mut v = InventoryView::new(&mut inv);
            try_place(&mut grid, &mut v, &recipe, 2, 2, 4, &[0, 1, 2, 3], false, false)
        };
        assert_eq!(out.action, PostPlaceAction::Nothing);
        assert_eq!(out.amount, 1);
        assert_eq!(count_at(&inv, 0), 0);
        for cell in &grid.items {
            assert_eq!(cell.item, item("minecraft:oak_planks"));
            assert_eq!(cell.count, 1);
        }
    }

    /// Shift-placement uses the biggest craftable stack: 16 planks in a 2x2
    /// grid put 4 planks in each of the four cells (a 4-craft stack).
    #[test]
    fn shift_uses_the_max_stack() {
        let mut inv = inventory_with(&[stack("minecraft:oak_planks", 16)]);
        let mut grid = Grid::new(4);
        let recipe = shaped(
            "t",
            2,
            2,
            vec![ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks")],
        );
        let out = {
            let mut v = InventoryView::new(&mut inv);
            try_place(&mut grid, &mut v, &recipe, 2, 2, 4, &[0, 1, 2, 3], true, false)
        };
        assert_eq!(out.amount, 4);
        assert_eq!(count_at(&inv, 0), 0);
        for cell in &grid.items {
            assert_eq!(cell.count, 4);
        }
    }

    /// Missing ingredients → the grid is cleared and the client shows the ghost
    /// recipe.
    #[test]
    fn missing_items_produce_the_ghost_recipe() {
        let mut inv = inventory_with(&[stack("minecraft:oak_planks", 2)]);
        let mut grid = Grid::new(4);
        // Something already in the grid must be pushed back to the inventory.
        grid.items[1] = stack("minecraft:diamond", 3);
        let recipe = shaped(
            "t",
            2,
            2,
            vec![ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks")],
        );
        let out = {
            let mut v = InventoryView::new(&mut inv);
            try_place(&mut grid, &mut v, &recipe, 2, 2, 4, &[0, 1, 2, 3], false, false)
        };
        assert_eq!(out.action, PostPlaceAction::PlaceGhostRecipe);
        assert_eq!(out.amount, 0);
        assert!(grid.items.iter().all(|s| s.is_empty()), "grid cleared for the ghost");
        assert_eq!(count_at(&inv, 0), 2, "planks untouched");
        assert_eq!(count_at(&inv, 1), 3, "the grid stack came back");
        assert_eq!(inv.slots[crate::inventory::Inventory::items_slot(1)].0.as_ref().unwrap().item, item("minecraft:diamond"));
    }

    /// `AbstractFurnaceMenu.handlePlacement` clears slot 0 and
    /// the result slot 2 through `ServerPlaceRecipe.clearGrid`: the
    /// result goes back to the inventory before the menu empties both. The
    /// furnace's one grid cell is slot 0, so the result is outside `grid_slots`.
    #[test]
    fn furnace_clear_returns_the_result_to_the_inventory() {
        let mut inv = inventory_with(&[]);
        let mut grid = Grid::new(3);
        grid.items[2] = stack("minecraft:iron_ingot", 2);
        let recipe = shaped("smelt", 1, 1, vec![ing("minecraft:coal")]);
        let plan = PlacementPlan::of_recipe(&recipe).expect("a plan for a shaped recipe");
        let out = {
            let mut v = InventoryView::new(&mut inv);
            try_place_plan(&mut grid, &mut v, &plan, 1, 1, 1, &[0, 2], false, false)
        };
        assert_eq!(out.action, PostPlaceAction::PlaceGhostRecipe);
        assert!(grid.items.iter().all(|s| s.is_empty()), "furnace slots cleared");
        assert_eq!(count_at(&inv, 0), 2, "the result came back");
        assert_eq!(inv.slots[crate::inventory::Inventory::items_slot(0)].0.as_ref().unwrap().item, item("minecraft:iron_ingot"));
        assert!(out.dropped.is_empty());
    }

    /// `testClearGrid` refuses when the inventory cannot take the grid back
    /// and dropping is not allowed (`allowDroppingItemsToClear = false`).
    #[test]
    fn full_inventory_blocks_the_placement() {
        let full = stack("minecraft:diamond", 64);
        let filler: Vec<ItemStack> = (0..36).map(|_| full.clone()).collect();
        let mut inv = inventory_with(&filler);
        let mut grid = Grid::new(4);
        grid.items[0] = stack("minecraft:iron_ingot", 1);
        let recipe = shaped("t", 1, 1, vec![ing("minecraft:oak_planks")]);
        let out = {
            let mut v = InventoryView::new(&mut inv);
            try_place(&mut grid, &mut v, &recipe, 2, 2, 4, &[0, 1, 2, 3], false, false)
        };
        assert_eq!(out.action, PostPlaceAction::Nothing);
        assert_eq!(out.amount, 0);
    }

    /// `ServerPlaceRecipe.clearGrid` hands what does not fit to
    /// `Inventory.placeItemBackInInventory` → `player.drop` (`Inventory`).
    /// The menu reports that overflow so the server can drop it.
    #[test]
    fn clear_overflow_is_reported_for_dropping() {
        let full = stack("minecraft:diamond", 64);
        let filler: Vec<ItemStack> = (0..36).map(|_| full.clone()).collect();
        let mut inv = inventory_with(&filler);
        let mut grid = Grid::new(4);
        grid.items[0] = stack("minecraft:iron_ingot", 3);
        let recipe = shaped("t", 1, 1, vec![ing("minecraft:oak_planks")]);
        let out = {
            let mut v = InventoryView::new(&mut inv);
            try_place(&mut grid, &mut v, &recipe, 2, 2, 4, &[0, 1, 2, 3], false, true)
        };
        assert_eq!(out.action, PostPlaceAction::PlaceGhostRecipe);
        assert_eq!(out.dropped, vec![stack("minecraft:iron_ingot", 3)]);
        assert!(grid.items.iter().all(|s| s.is_empty()), "grid cleared for the ghost");
    }

    /// An enchanted or named item is not usable for crafting
    /// (`Inventory.isUsableForCrafting`, `Inventory`).
    #[test]
    fn enchanted_items_are_not_ingredients() {
        let mut named = stack("minecraft:oak_planks", 4);
        named.patch.set_named("custom_name", mc_protocol::item::DataComponent::Component(Box::new(mc_protocol::text::Text::literal("x"))));
        let mut inv = inventory_with(&[named]);
        let mut grid = Grid::new(4);
        let recipe = shaped(
            "t",
            2,
            2,
            vec![ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks"), ing("minecraft:oak_planks")],
        );
        let out = {
            let mut v = InventoryView::new(&mut inv);
            try_place(&mut grid, &mut v, &recipe, 2, 2, 4, &[0, 1, 2, 3], false, false)
        };
        assert_eq!(out.action, PostPlaceAction::PlaceGhostRecipe);
    }
}
