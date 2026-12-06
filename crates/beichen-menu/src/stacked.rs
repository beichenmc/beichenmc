//! `StackedContents` — the bipartite ingredient matcher behind recipe-book
//! placement and `ShapelessRecipe.matches`
//! (`StackedContents`).
//!
//! The vanilla type is generic over the counted item key (`Holder<Item>` on
//! the server); here the key is the item registry id ([`Item`]), which is what
//! `Holder<Item>` compares by. Counts live in a sorted table so iteration order
//! is deterministic (vanilla's `Reference2IntOpenHashMap` fast-iteration order
//! is insertion order; no observable behaviour depends on it — only the
//! `canCraft` boolean and the picked stacks come out of `tryPick`).
//!
//! Vanilla anchors:
//! - `StackedContents.amounts` / `hasAtLeast` / `take` / `put`
//!   (`StackedContents`).
//! - `tryPick` / `tryPickAll` / `getResultUpperBound`.
//! - `RecipePicker` — the augmenting-path search over the
//!   ingredient × item bipartite graph, the bit-set layout, `tryPick` and the
//!   binary-search `tryPickAll`.

use mc_data::item::Item;

/// `StackedContents.IngredientInfo<T>` — "does this ingredient accept `item`".
pub trait IngredientInfo {
    fn accepts_item(&self, item: Item) -> bool;
}

impl IngredientInfo for crate::recipes::Ingredient {
    fn accepts_item(&self, item: Item) -> bool {
        match self {
            crate::recipes::Ingredient::Items(items) => items.contains(&item),
            crate::recipes::Ingredient::Tag(tag) => {
                item != Item::AIR && mc_data::tags::item_contains(tag, item.0)
            }
        }
    }
}

/// `StackedContents<T>` with `T = Item`.
#[derive(Clone, Debug, Default)]
pub struct StackedContents {
    /// `amounts` — item → count (`Reference2IntOpenHashMap`).
    amounts: Vec<(Item, i32)>,
}

impl StackedContents {
    pub fn new() -> Self {
        Self::default()
    }

    /// `StackedContents.clear`.
    pub fn clear(&mut self) {
        self.amounts.clear();
    }

    /// `StackedContents.account` → `put`.
    pub fn account(&mut self, item: Item, count: i32) {
        self.put(item, count);
    }

    /// `StackedContents.amounts.getInt(item)`.
    pub fn amount(&self, item: Item) -> i32 {
        self.amounts
            .iter()
            .find(|(i, _)| *i == item)
            .map_or(0, |(_, n)| *n)
    }

    /// The accounted `(item, count)` pairs, in account order (for tests and
    /// the `tryPick` output bookkeeping).
    pub fn entries(&self) -> &[(Item, i32)] {
        &self.amounts
    }

    fn has_at_least(&self, item: Item, count: i32) -> bool {
        self.amount(item) >= count
    }

    /// `take`: subtract, panicking the way vanilla's
    /// `IllegalStateException` does when the account is short.
    fn take(&mut self, item: Item, amount: i32) {
        let previous = self.add_to(item, -amount);
        assert!(previous >= amount, "Took {amount} items, but only had {previous}");
    }

    /// `put` → `amounts.addTo`: add, keeping the entry even at 0
    /// (fastutil keeps a 0 entry until it is removed; `getUniqueAvailable…`
    /// filters on `> 0`).
    fn add_to(&mut self, item: Item, count: i32) -> i32 {
        for e in self.amounts.iter_mut() {
            if e.0 == item {
                e.1 += count;
                return e.1 - count;
            }
        }
        self.amounts.push((item, count));
        count
    }

    fn put(&mut self, item: Item, count: i32) {
        self.add_to(item, count);
    }

    /// `StackedContents.tryPick`.
    pub fn try_pick(&mut self, ingredients: &[&dyn IngredientInfo], amount: i32, output: Option<&mut dyn FnMut(Item)>) -> bool {
        RecipePicker::new(self, ingredients).try_pick(amount, output)
    }

    /// `StackedContents.tryPickAll`.
    pub fn try_pick_all(&mut self, ingredients: &[&dyn IngredientInfo], max_size: i32, output: Option<&mut dyn FnMut(Item)>) -> i32 {
        RecipePicker::new(self, ingredients).try_pick_all(max_size, output)
    }

    /// `getUniqueAvailableIngredientItems`: every item with a
    /// positive count that some ingredient accepts, in account order.
    fn unique_available_ingredient_items(&self, ingredients: &[&dyn IngredientInfo]) -> Vec<Item> {
        let mut out = Vec::new();
        for (item, count) in &self.amounts {
            if *count > 0 && any_ingredient_matches(ingredients, *item) {
                out.push(*item);
            }
        }
        out
    }

    /// `StackedContents.getResultUpperBound`: the smallest
    /// per-ingredient maximum over the available items.
    pub fn result_upper_bound(&self, ingredients: &[&dyn IngredientInfo]) -> i32 {
        let mut min = i32::MAX;
        'outer: for ingredient in ingredients {
            let mut max = 0;
            for (item, count) in &self.amounts {
                if *count > max {
                    if ingredient.accepts_item(*item) {
                        max = *count;
                    }
                    if max >= min {
                        continue 'outer;
                    }
                }
            }
            min = max;
            if min == 0 {
                break;
            }
        }
        min
    }
}

fn any_ingredient_matches(ingredients: &[&dyn IngredientInfo], item: Item) -> bool {
    ingredients.iter().any(|i| i.accepts_item(item))
}

/// `StackedContents.RecipePicker`.
struct RecipePicker<'a> {
    contents: &'a mut StackedContents,
    ingredients: &'a [&'a dyn IngredientInfo],
    ingredient_count: usize,
    items: Vec<Item>,
    item_count: usize,
    data: Bitset,
    path: Vec<usize>,
}

impl<'a> RecipePicker<'a> {
    fn new(contents: &'a mut StackedContents, ingredients: &'a [&'a dyn IngredientInfo]) -> Self {
        let items = contents.unique_available_ingredient_items(ingredients);
        let ingredient_count = ingredients.len();
        let item_count = items.len();
        let mut picker = RecipePicker {
            contents,
            ingredients,
            ingredient_count,
            items,
            item_count,
            data: Bitset::new(),
            path: Vec::new(),
        };
        let bits = picker.visited_ingredient_count()
            + picker.visited_item_count()
            + picker.satisfied_count()
            + picker.connection_count()
            + picker.residual_count();
        picker.data = Bitset::new_sized(bits);
        picker.set_initial_connections();
        picker
    }

    fn set_initial_connections(&mut self) {
        for ingredient in 0..self.ingredient_count {
            for item in 0..self.item_count {
                if self.ingredients[ingredient].accepts_item(self.items[item]) {
                    self.set_connection(item, ingredient);
                }
            }
        }
    }

    /// `RecipePicker.tryPick`.
    fn try_pick(&mut self, capacity: i32, mut output: Option<&mut dyn FnMut(Item)>) -> bool {
        if capacity <= 0 {
            return true;
        }
        let mut satisfied_ingredient_count = 0usize;
        loop {
            let Some(path) = self.try_assigning_new_item(capacity) else {
                let is_valid_assignment = satisfied_ingredient_count == self.ingredient_count;
                let has_output = is_valid_assignment && output.is_some();
                self.clear_all_visited();
                self.clear_satisfied();
                for ingredient in 0..self.ingredient_count {
                    for item in 0..self.item_count {
                        if self.is_assigned(item, ingredient) {
                            self.unassign(item, ingredient);
                            self.contents.put(self.items[item], capacity);
                            if has_output {
                                if let Some(out) = output.as_mut() {
                                    let f: &mut dyn FnMut(Item) = &mut **out;
                                    f(self.items[item]);
                                }
                            }
                            break;
                        }
                    }
                }
                debug_assert!(self.residual_range_is_empty());
                return is_valid_assignment;
            };
            let assigned_item = path[0];
            self.contents.take(self.items[assigned_item], capacity);
            let satisfied_ingredient = path[path.len() - 1];
            self.set_satisfied(satisfied_ingredient);
            satisfied_ingredient_count += 1;
            for i in 0..path.len() - 1 {
                if is_path_index_item(i) {
                    let item = path[i];
                    let ingredient = path[i + 1];
                    self.assign(item, ingredient);
                } else {
                    let item = path[i + 1];
                    let ingredient = path[i];
                    self.unassign(item, ingredient);
                }
            }
        }
    }

    /// `RecipePicker.tryAssigningNewItem`.
    fn try_assigning_new_item(&mut self, capacity: i32) -> Option<Vec<usize>> {
        self.clear_all_visited();
        for item in 0..self.item_count {
            if self.contents.has_at_least(self.items[item], capacity) {
                if let Some(path) = self.find_new_item_assignment_path(item) {
                    return Some(path);
                }
            }
        }
        None
    }

    /// `findNewItemAssignmentPath` — the BFS/DFS walk along the
    /// alternating item/ingredient path, returning the path when it reaches an
    /// unsatisfied ingredient.
    fn find_new_item_assignment_path(&mut self, starting_item: usize) -> Option<Vec<usize>> {
        self.path.clear();
        self.visit_item(starting_item);
        self.path.push(starting_item);
        while !self.path.is_empty() {
            let path_length = self.path.len();
            if is_path_index_item(path_length - 1) {
                let item_to_assign = self.path[path_length - 1];
                for ingredient in 0..self.ingredient_count {
                    if !self.has_visited_ingredient(ingredient)
                        && self.has_connection(item_to_assign, ingredient)
                        && !self.is_assigned(item_to_assign, ingredient)
                    {
                        self.visit_ingredient(ingredient);
                        self.path.push(ingredient);
                        break;
                    }
                }
            } else {
                let last_assigned_ingredient = self.path[path_length - 1];
                if !self.is_satisfied(last_assigned_ingredient) {
                    return Some(self.path.clone());
                }
                for item in 0..self.item_count {
                    if !self.has_visited_item(item) && self.is_assigned(item, last_assigned_ingredient) {
                        debug_assert!(self.has_connection(item, last_assigned_ingredient));
                        self.visit_item(item);
                        self.path.push(item);
                        break;
                    }
                }
            }
            let new_length = self.path.len();
            if new_length == path_length {
                self.path.pop();
            }
        }
        None
    }

    /// `RecipePicker.tryPickAll`: binary search the largest
    /// `k ≤ maxSize` that `tryPick(k)` accepts, then re-run it with the output
    /// sink to record what was used.
    fn try_pick_all(&mut self, max_size: i32, mut output: Option<&mut dyn FnMut(Item)>) -> i32 {
        let mut min = 0;
        let mut max = max_size.min(self.contents.result_upper_bound(self.ingredients)) + 1;
        loop {
            let mid = (min + max) / 2;
            if self.try_pick(mid, None) {
                if max - min <= 1 {
                    if mid > 0 {
                        self.try_pick(mid, output.take());
                    }
                    return mid;
                }
                min = mid;
            } else {
                max = mid;
            }
        }
    }

    // --- bit-set layout ---

    fn visited_ingredient_offset(&self) -> usize {
        0
    }

    fn visited_ingredient_count(&self) -> usize {
        self.ingredient_count
    }

    fn visited_item_offset(&self) -> usize {
        self.visited_ingredient_offset() + self.visited_ingredient_count()
    }

    fn visited_item_count(&self) -> usize {
        self.item_count
    }

    fn satisfied_offset(&self) -> usize {
        self.visited_item_offset() + self.visited_item_count()
    }

    fn satisfied_count(&self) -> usize {
        self.ingredient_count
    }

    fn connection_offset(&self) -> usize {
        self.satisfied_offset() + self.satisfied_count()
    }

    fn connection_count(&self) -> usize {
        self.ingredient_count * self.item_count
    }

    fn residual_offset(&self) -> usize {
        self.connection_offset() + self.connection_count()
    }

    fn residual_count(&self) -> usize {
        self.ingredient_count * self.item_count
    }

    fn residual_range_is_empty(&self) -> bool {
        let (from, count) = (self.residual_offset(), self.residual_count());
        !(from..from + count).any(|i| self.data.get(i))
    }

    fn is_satisfied(&self, ingredient: usize) -> bool {
        self.data.get(self.satisfied_offset() + ingredient)
    }

    fn set_satisfied(&mut self, ingredient: usize) {
        let i = self.satisfied_offset() + ingredient;
        self.data.set(i);
    }

    fn clear_satisfied(&mut self) {
        self.clear_range(self.satisfied_offset(), self.satisfied_count());
    }

    fn set_connection(&mut self, item: usize, ingredient: usize) {
        let i = self.connection_offset() + item * self.ingredient_count + ingredient;
        self.data.set(i);
    }

    fn has_connection(&self, item: usize, ingredient: usize) -> bool {
        self.data.get(self.connection_offset() + item * self.ingredient_count + ingredient)
    }

    fn is_assigned(&self, item: usize, ingredient: usize) -> bool {
        self.data.get(self.residual_offset() + item * self.ingredient_count + ingredient)
    }

    fn assign(&mut self, item: usize, ingredient: usize) {
        let i = self.residual_offset() + item * self.ingredient_count + ingredient;
        debug_assert!(!self.data.get(i));
        self.data.set(i);
    }

    fn unassign(&mut self, item: usize, ingredient: usize) {
        let i = self.residual_offset() + item * self.ingredient_count + ingredient;
        debug_assert!(self.data.get(i));
        self.data.clear(i);
    }

    fn visit_ingredient(&mut self, ingredient: usize) {
        let i = self.visited_ingredient_offset() + ingredient;
        self.data.set(i);
    }

    fn has_visited_ingredient(&self, ingredient: usize) -> bool {
        self.data.get(self.visited_ingredient_offset() + ingredient)
    }

    fn visit_item(&mut self, item: usize) {
        let i = self.visited_item_offset() + item;
        self.data.set(i);
    }

    fn has_visited_item(&self, item: usize) -> bool {
        self.data.get(self.visited_item_offset() + item)
    }

    fn clear_all_visited(&mut self) {
        self.clear_range(self.visited_ingredient_offset(), self.visited_ingredient_count());
        self.clear_range(self.visited_item_offset(), self.visited_item_count());
    }

    fn clear_range(&mut self, offset: usize, count: usize) {
        for i in offset..offset + count {
            self.data.clear(i);
        }
    }
}

/// `isPathIndexItem`: even path positions hold items.
fn is_path_index_item(index: usize) -> bool {
    index % 2 == 0
}

/// A growable bit set (vanilla uses `java.util.BitSet` sized to the whole
/// layout up front; we grow on demand so `set` past the end is safe).
struct Bitset {
    words: Vec<u64>,
}

impl Bitset {
    fn new() -> Self {
        Self { words: Vec::new() }
    }

    fn new_sized(bits: usize) -> Self {
        Self { words: vec![0; bits.div_ceil(64)] }
    }

    fn get(&self, i: usize) -> bool {
        self.words.get(i / 64).is_some_and(|w| w & (1 << (i % 64)) != 0)
    }

    fn set(&mut self, i: usize) {
        if self.words.len() <= i / 64 {
            self.words.resize(i / 64 + 1, 0);
        }
        self.words[i / 64] |= 1 << (i % 64);
    }

    fn clear(&mut self, i: usize) {
        if let Some(w) = self.words.get_mut(i / 64) {
            *w &= !(1 << (i % 64));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> Item {
        Item::from_name(name).unwrap()
    }

    fn ing(items: &[&str]) -> crate::recipes::Ingredient {
        crate::recipes::Ingredient::Items(items.iter().map(|n| item(n)).collect())
    }

    /// `canCraft` for a shapeless recipe over `amount` crafts: each ingredient
    /// needs one item per craft out of the accounted pool.
    fn can_craft(contents: &mut StackedContents, ingredients: &[crate::recipes::Ingredient], amount: i32) -> bool {
        let refs: Vec<&dyn IngredientInfo> = ingredients.iter().map(|i| i as &dyn IngredientInfo).collect();
        contents.try_pick(&refs, amount, None)
    }

    fn can_craft_with_output(
        contents: &mut StackedContents,
        ingredients: &[crate::recipes::Ingredient],
        amount: i32,
        out: &mut Vec<Item>,
    ) -> bool {
        let refs: Vec<&dyn IngredientInfo> = ingredients.iter().map(|i| i as &dyn IngredientInfo).collect();
        contents.try_pick(&refs, amount, Some(&mut |i| out.push(i)))
    }

    #[test]
    fn accounts_and_clears() {
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 4);
        c.account(item("minecraft:stick"), 2);
        c.account(item("minecraft:oak_planks"), 1);
        assert_eq!(c.amount(item("minecraft:oak_planks")), 5);
        assert_eq!(c.amount(item("minecraft:diamond")), 0);
        c.clear();
        assert_eq!(c.amount(item("minecraft:oak_planks")), 0);
    }

    /// A successful `tryPick` is a *test*: it reports which item fills each
    /// ingredient and restores the account (`StackedContents` —
    /// every `take` is balanced by a `put` on the way out).
    #[test]
    fn try_pick_reports_and_restores() {
        let plank = ing(&["minecraft:oak_planks"]);
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 4);
        let mut picked = Vec::new();
        assert!(can_craft_with_output(&mut c, &[plank.clone()], 1, &mut picked));
        assert_eq!(picked, vec![item("minecraft:oak_planks")], "one report per ingredient");
        assert_eq!(c.amount(item("minecraft:oak_planks")), 4, "the account is restored");
        // An account of 0 cannot fill the slot.
        let mut c = StackedContents::new();
        assert!(!can_craft(&mut c, &[plank], 1));
    }

    /// Two ingredients that accept the same item are distinct slots: two
    /// planks satisfy both (a 1×2 pattern of planks is a pressure plate), but
    /// with one plank the bipartite match fails.
    #[test]
    fn shared_item_ingredients_need_two_slots() {
        let a = ing(&["minecraft:oak_planks"]);
        let b = ing(&["minecraft:oak_planks"]);
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 2);
        assert!(can_craft(&mut c, &[a.clone(), b.clone()], 1));
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 1);
        assert!(!can_craft(&mut c, &[a, b], 1), "one plank cannot fill two slots");
    }

    /// The augmenting path matters when the first item only fits the second
    /// ingredient: item `diamond` accepts {stick}, and the tags overlap.
    #[test]
    fn augmenting_path_reassigns() {
        // Ingredient 0 accepts planks and sticks; ingredient 1 accepts only
        // planks. With 1 plank + 1 stick the greedy pick takes the plank for
        // ingredient 0 and then fails; the augmenting path must move it.
        let wide = ing(&["minecraft:oak_planks", "minecraft:stick"]);
        let only_planks = ing(&["minecraft:oak_planks"]);
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 1);
        c.account(item("minecraft:stick"), 1);
        assert!(can_craft(&mut c, &[wide.clone(), only_planks.clone()], 1));
        // The account is untouched either way.
        assert_eq!(c.amount(item("minecraft:oak_planks")), 1);
        assert_eq!(c.amount(item("minecraft:stick")), 1);
        // Reverse the ingredient order: the greedy pass still needs the path.
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 1);
        c.account(item("minecraft:stick"), 1);
        assert!(can_craft(&mut c, &[only_planks, wide], 1));
        // The plank-only ingredient must end up with the plank: the sink
        // reports the item per ingredient in ingredient order.
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 1);
        c.account(item("minecraft:stick"), 1);
        let plank_only = ing(&["minecraft:oak_planks"]);
        let either = ing(&["minecraft:oak_planks", "minecraft:stick"]);
        let mut picked = Vec::new();
        assert!(can_craft_with_output(&mut c, &[plank_only, either], 1, &mut picked));
        assert_eq!(picked, vec![item("minecraft:oak_planks"), item("minecraft:stick")]);
    }

    /// `tryPickAll` returns the biggest craftable stack: 10 planks + 4 sticks
    /// allow 4 sticks-worth of any-stick recipe? — use oak planks: a crafting
    /// table needs 4 planks, so 10 planks allow 2 tables; `tryPickAll` with
    /// the table's four-plank shape must report 2 and consume 8 planks.
    #[test]
    fn try_pick_all_counts_stacks() {
        let four: Vec<crate::recipes::Ingredient> = (0..4).map(|_| ing(&["minecraft:oak_planks"])).collect();
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 10);
        let refs: Vec<&dyn IngredientInfo> = four.iter().map(|i| i as &dyn IngredientInfo).collect();
        let mut used = 0;
        let n = c.try_pick_all(&refs, i32::MAX, Some(&mut |_| used += 1));
        assert_eq!(n, 2, "10 planks make two 4-plank crafts");
        assert_eq!(used, 4, "the sink reports one pick per ingredient");
        assert_eq!(c.amount(item("minecraft:oak_planks")), 10, "restored after the pick");
        // Bound the search: max_size 1 reports 1.
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 10);
        let refs: Vec<&dyn IngredientInfo> = four.iter().map(|i| i as &dyn IngredientInfo).collect();
        assert_eq!(c.try_pick_all(&refs, 1, None), 1);
    }

    /// `getResultUpperBound`: the rarest ingredient caps the result.
    #[test]
    fn result_upper_bound_is_the_rarest_ingredient() {
        let plank = ing(&["minecraft:oak_planks"]);
        let stick = ing(&["minecraft:stick"]);
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 40);
        c.account(item("minecraft:stick"), 3);
        let refs: Vec<&dyn IngredientInfo> = [&plank, &stick].map(|i| i as &dyn IngredientInfo).into_iter().collect();
        assert_eq!(c.result_upper_bound(&refs), 3);
        // A missing ingredient caps at 0.
        c.clear();
        c.account(item("minecraft:oak_planks"), 40);
        let refs: Vec<&dyn IngredientInfo> = [&plank, &stick].map(|i| i as &dyn IngredientInfo).into_iter().collect();
        assert_eq!(c.result_upper_bound(&refs), 0);
    }

    /// A tag ingredient accepts every member; a zero-count item never fills a
    /// slot even when an ingredient would accept it.
    #[test]
    fn tag_ingredients_and_empty_stacks() {
        let planks = crate::recipes::Ingredient::Tag("minecraft:planks".into());
        let mut c = StackedContents::new();
        c.account(item("minecraft:birch_planks"), 2);
        assert!(can_craft(&mut c, &[planks.clone(), planks.clone()], 1));
        let mut c = StackedContents::new();
        c.account(item("minecraft:birch_planks"), 0);
        assert!(!can_craft(&mut c, &[planks], 1), "a zero account has nothing to give");
    }

    /// `capacity <= 0` short-circuits true without touching the account
    /// .
    #[test]
    fn zero_capacity_is_vacuously_true() {
        let plank = ing(&["minecraft:oak_planks"]);
        let mut c = StackedContents::new();
        assert!(can_craft(&mut c, &[plank], 0));
        assert!(can_craft(&mut c, &[], 0));
    }

    /// A failed pick also leaves the account alone (the restore loop runs on
    /// both branches of `tryPick`).
    #[test]
    fn failed_pick_leaves_the_account_alone() {
        let two_planks: Vec<crate::recipes::Ingredient> = (0..2).map(|_| ing(&["minecraft:oak_planks"])).collect();
        let mut c = StackedContents::new();
        c.account(item("minecraft:oak_planks"), 3);
        let refs: Vec<&dyn IngredientInfo> = two_planks.iter().map(|i| i as &dyn IngredientInfo).collect();
        assert!(!c.try_pick(&refs, 2, None), "3 planks cannot supply 2 crafts of 2");
        assert_eq!(c.amount(item("minecraft:oak_planks")), 3);
    }
}
