//! `BundleItem` + `BundleContents` — `BundleItem`
//! and `BundleContents`.
//!
//! The component is the `minecraft:bundle_contents` template list (the wire
//! stream codec carries only the items — `BundleContents.STREAM_CODEC`,
//! `BundleContents`). The selected index is *not* serialized by
//! vanilla either: `Mutable.toImmutable()` keeps it in the server-side
//! `BundleContents` object only, so the port keeps it per flat inventory slot
//! ([`Inventory::bundle_selected`]) and ignores it for menu-local slots.
//!
//! Weight model (`BundleContents`): every item weighs
//! `1 / maxStackSize`, a nested bundle weighs its own weight plus `1/16`
//! (`BUNDLE_IN_BUNDLE_WEIGHT`), and the total must not overflow
//! (`"Excessive total bundle weight"`). A bundle holds at most weight 1
//! (`Fraction.ONE`). `BEEHIVE_WEIGHT` needs no arm: a beehive's
//! `max_stack_size` is 1, so the generic `1 / maxStackSize` already yields 1.

use mc_protocol::item::{DataComponent, ItemStack, ItemStackTemplate};

use crate::{empty_stack, is_stackable, max_stack_size, same_item_same_components};

/// `BundleContents.NO_SELECTED_ITEM_INDEX` (`BundleContents`).
pub const NO_SELECTED_ITEM_INDEX: i32 = -1;
/// `BundleContents.BUNDLE_IN_BUNDLE_WEIGHT` = 1/16.
const BUNDLE_IN_BUNDLE_WEIGHT: Fraction = Fraction { num: 1, den: 16 };
/// `BundleContents.MAX_SHOWN_GRID_ITEMS` (`BundleItem`).
pub const MAX_SHOWN_GRID_ITEMS: i32 = 12;
/// `BundleContents.OVERFLOWING_MAX_SHOWN_GRID_ITEMS` (`BundleItem`).
pub const OVERFLOWING_MAX_SHOWN_GRID_ITEMS: i32 = 11;

/// `org.apache.commons.lang3.math.Fraction` — the subset the weight math
/// needs, always normalized (commons-lang reduces in the constructor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fraction {
    pub num: i64,
    pub den: i64,
}

impl Fraction {
    pub const ZERO: Fraction = Fraction { num: 0, den: 1 };
    pub const ONE: Fraction = Fraction { num: 1, den: 1 };

    fn new(num: i64, den: i64) -> Option<Fraction> {
        if den == 0 {
            return None;
        }
        let (num, den) = if den < 0 { (-num, -den) } else { (num, den) };
        let g = gcd(num.unsigned_abs(), den as u64) as i64;
        let g = g.max(1);
        Some(Fraction { num: num / g, den: den / g })
    }

    /// `Fraction.getFraction(1, n)` — `None` when `n` is 0.
    pub fn unit(n: i64) -> Option<Fraction> {
        Self::new(1, n)
    }

    /// `Fraction.getFraction(n, 1)`.
    pub fn of_int(n: i64) -> Fraction {
        Fraction { num: n, den: 1 }
    }

    pub fn add(self, other: Fraction) -> Option<Fraction> {
        let num = self.num.checked_mul(other.den)?.checked_add(other.num.checked_mul(self.den)?)?;
        Fraction::new(num, self.den.checked_mul(other.den)?)
    }

    pub fn subtract(self, other: Fraction) -> Option<Fraction> {
        self.add(Fraction { num: -other.num, den: other.den })
    }

    /// `Fraction.multiplyBy(Fraction)`.
    pub fn multiply(self, other: Fraction) -> Option<Fraction> {
        Fraction::new(self.num.checked_mul(other.num)?, self.den.checked_mul(other.den)?)
    }

    /// `Fraction.divideBy(Fraction)`.
    pub fn divide(self, other: Fraction) -> Option<Fraction> {
        if other.num == 0 {
            return None;
        }
        Fraction::new(self.num.checked_mul(other.den)?, self.den.checked_mul(other.num)?)
    }

    /// `Fraction.intValue()` — integer truncation toward zero.
    pub fn int_value(self) -> i32 {
        (self.num / self.den) as i32
    }

    /// `Fraction.floatValue()`.
    pub fn float_value(self) -> f32 {
        self.num as f32 / self.den as f32
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

/// `BundleItem` — every `minecraft:*bundle` item is one
/// (`BundleItem`, keyed off the `bundle_contents` default component).
pub fn is_bundle_name(name: &str) -> bool {
    name == "minecraft:bundle" || name.ends_with("_bundle")
}

/// `BundleItem` by item registry entry.
pub fn is_bundle(item: &mc_data::item::Item) -> bool {
    is_bundle_name(item.name())
}

/// The sounds a bundle click / use fires (`BundleItem`). The
/// random pitch is drawn by the host at play time
/// (`0.8F + level.getRandom().nextFloat() * 0.4F`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    /// `SoundEvents.BUNDLE_INSERT`, 0.8 volume, random pitch.
    Insert,
    /// `SoundEvents.BUNDLE_INSERT_FAIL`, 1.0 / 1.0.
    InsertFail,
    /// `SoundEvents.BUNDLE_REMOVE_ONE`, 0.8 volume, random pitch.
    RemoveOne,
    /// `SoundEvents.BUNDLE_DROP_CONTENTS`, 0.8 volume, random pitch,
    /// `SoundSource.PLAYERS`, at the player's block position.
    DropContents,
}

impl Sound {
    /// `SoundEvents.*BUNDLE*` registry names (`SoundEvents`).
    pub fn name(self) -> &'static str {
        match self {
            Sound::Insert => "minecraft:item.bundle.insert",
            Sound::InsertFail => "minecraft:item.bundle.insert_fail",
            Sound::RemoveOne => "minecraft:item.bundle.remove_one",
            Sound::DropContents => "minecraft:item.bundle.drop_contents",
        }
    }

    /// Fixed pitch, or `None` for the `0.8 + rand*0.4` forms.
    pub fn pitch(self) -> Option<f32> {
        match self {
            Sound::InsertFail => Some(1.0),
            _ => None,
        }
    }

    /// Volume.
    pub fn volume(self) -> f32 {
        match self {
            Sound::InsertFail => 1.0,
            _ => 0.8,
        }
    }
}

/// `ItemStack.get(DataComponents.BUNDLE_CONTENTS)`: the patch value wins,
/// otherwise the item default (`minecraft:bundle_contents: []`) — `Some(empty)`
/// for every bundle, `None` for anything else.
pub fn contents_of(stack: &ItemStack) -> Option<Vec<ItemStackTemplate>> {
    if stack.patch.removed().contains(&mc_data::components::BUNDLE_CONTENTS) {
        return None;
    }
    match stack.patch.get(mc_data::components::BUNDLE_CONTENTS) {
        Some(DataComponent::ItemStackTemplates(v)) => return Some(v.clone()),
        Some(_) => return None,
        None => {}
    }
    if is_bundle(&stack.item)
        && crate::defaults::for_item(stack.item)
            .patch
            .get("minecraft:bundle_contents")
            .is_some()
    {
        return Some(Vec::new());
    }
    None
}

/// Write the component back (`stack.set(DataComponents.BUNDLE_CONTENTS, …)`)
/// and drop it when the bundle is empty (`BundleContents.EMPTY` equals the
/// default `[]`, so the patch entry is removed: same effective stack, smaller
/// wire payload).
pub fn set_contents(stack: &mut ItemStack, items: &[ItemStackTemplate]) {
    if items.is_empty() {
        stack.patch.clear(mc_data::components::BUNDLE_CONTENTS);
    } else {
        stack
            .patch
            .set(mc_data::components::BUNDLE_CONTENTS, DataComponent::ItemStackTemplates(items.to_vec()));
    }
}

/// `ContainerComponentManipulators.BUNDLE_CONTENTS.setContents`
/// (`ContainerComponentManipulators`): `new BundleContents.Mutable(component)
/// .clearItems()`, then `tryInsert` every stack in order, then `toImmutable`. The
/// contents therefore respect the bundle weight limit; a stack that does not fit
/// (or a shulker box) is left out.
pub fn set_contents_from_stacks(stack: &ItemStack, items: &[ItemStack]) -> ItemStack {
    let mut out = stack.clone();
    let current = contents_of(stack).unwrap_or_default();
    let mut m = Mutable::new(&current);
    m.items.clear();
    m.weight = Fraction::ZERO;
    m.selected_item = NO_SELECTED_ITEM_INDEX;
    for item in items {
        let mut item = item.clone();
        m.try_insert(&mut item);
    }
    let contents = m.to_immutable();
    set_contents(&mut out, &contents);
    out
}

/// Template → stack (`ItemStackTemplate.create`).
pub fn template_to_stack(t: &ItemStackTemplate) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item(t.item.clamp(0, u16::MAX as i32) as u16),
        count: t.count,
        patch: t.patch.clone(),
    }
}

/// `ItemStackTemplate.fromNonEmptyStack`.
pub fn stack_to_template(stack: &ItemStack) -> ItemStackTemplate {
    ItemStackTemplate { item: stack.item.0 as i32, count: stack.count, patch: stack.patch.clone() }
}

/// `Item.canFitInsideContainerItems` (`Item`, `BlockItem`):
/// shulker boxes cannot nest inside a bundle.
pub fn can_fit_inside_container_items(item: &mc_data::item::Item) -> bool {
    let n = item.name();
    !(n == "minecraft:shulker_box" || n.ends_with("_shulker_box"))
}

/// `BundleContents.canItemBeInBundle` (`BundleContents`).
pub fn can_item_be_in_bundle(stack: &ItemStack) -> bool {
    !stack.is_empty() && can_fit_inside_container_items(&stack.item)
}

/// `BundleContents.getWeight`: a nested bundle weighs its own
/// weight plus `1/16`; everything else `1 / maxStackSize`.
pub(crate) fn item_weight(stack: &ItemStack) -> Option<Fraction> {
    if let Some(contents) = contents_of(stack) {
        let nested = content_weight(&contents)?;
        return nested.add(BUNDLE_IN_BUNDLE_WEIGHT);
    }
    Fraction::unit(max_stack_size(stack).max(1) as i64)
}

/// `BundleContents.computeContentWeight`.
fn content_weight(items: &[ItemStackTemplate]) -> Option<Fraction> {
    let mut weight = Fraction::ZERO;
    for t in items {
        let stack = template_to_stack(t);
        weight = weight.add(item_weight(&stack)?.multiply(Fraction::of_int(stack.count as i64))?)?;
    }
    Some(weight)
}

/// `getWeightSafe` (`BundleItem`): an arithmetic error degrades to
/// `Fraction.ONE`.
pub fn weight_safe(items: &[ItemStackTemplate]) -> Fraction {
    content_weight(items).unwrap_or(Fraction::ONE)
}

/// `BundleItem.getFullnessDisplay`.
pub fn fullness_display(stack: &ItemStack) -> f32 {
    weight_safe(&contents_of(stack).unwrap_or_default()).float_value()
}

/// `BundleContents.getNumberOfItemsToShow`.
pub fn number_of_items_to_show(items: &[ItemStackTemplate]) -> i32 {
    let n = items.len() as i32;
    let available = if n > MAX_SHOWN_GRID_ITEMS { OVERFLOWING_MAX_SHOWN_GRID_ITEMS } else { MAX_SHOWN_GRID_ITEMS };
    let on_non_full_row = n % 4;
    let empty_space = if on_non_full_row == 0 { 0 } else { 4 - on_non_full_row };
    n.min(available - empty_space)
}

/// `BundleContents.Mutable`.
#[derive(Clone, Debug)]
pub struct Mutable {
    pub items: Vec<ItemStack>,
    pub weight: Fraction,
    pub selected_item: i32,
}

impl Mutable {
    /// `new BundleContents.Mutable(contents)`: a weight error
    /// starts an empty bundle.
    pub fn new(contents: &[ItemStackTemplate]) -> Self {
        let Some(weight) = content_weight(contents) else {
            return Mutable { items: Vec::new(), weight: Fraction::ZERO, selected_item: NO_SELECTED_ITEM_INDEX };
        };
        Mutable {
            items: contents.iter().map(template_to_stack).collect(),
            weight,
            selected_item: NO_SELECTED_ITEM_INDEX,
        }
    }

    /// `findStackIndex`.
    fn find_stack_index(&self, item: &ItemStack) -> i32 {
        if !is_stackable(item) {
            return -1;
        }
        match self.items.iter().position(|s| same_item_same_components(s, item)) {
            Some(i) => i as i32,
            None => -1,
        }
    }

    /// `getMaxAmountToAdd` for `item` — the weight-limited insert size
    /// ( + `getWeight`).
    pub fn max_amount_for(&self, item: &ItemStack) -> i32 {
        match item_weight(item) {
            Some(w) => self.max_amount_to_add(w),
            None => 0,
        }
    }

    /// `getMaxAmountToAdd`.
    fn max_amount_to_add(&self, item_weight: Fraction) -> i32 {
        let Some(remaining) = Fraction::ONE.subtract(self.weight) else { return 0 };
        match remaining.divide(item_weight) {
            Some(v) => v.int_value().max(0),
            None => 0,
        }
    }

    /// `tryInsert`: inserts up to the free weight, newest stack
    /// first; returns the amount taken. `stack` is shrunk by that amount.
    pub fn try_insert(&mut self, stack: &mut ItemStack) -> i32 {
        if !can_item_be_in_bundle(stack) {
            return 0;
        }
        let Some(item_weight) = item_weight(stack) else { return 0 };
        let amount = stack.count.min(self.max_amount_to_add(item_weight));
        if amount == 0 {
            return 0;
        }
        let Some(add) = item_weight.multiply(Fraction::of_int(amount as i64)) else { return 0 };
        let Some(weight) = self.weight.add(add) else { return 0 };
        self.weight = weight;
        let index = self.find_stack_index(stack);
        if index != -1 {
            let removed = self.items.remove(index as usize);
            let mut merged = removed.clone();
            merged.count = removed.count + amount;
            stack.count -= amount;
            self.items.insert(0, merged);
        } else {
            let mut added = stack.clone();
            added.count = amount;
            stack.count -= amount;
            self.items.insert(0, added);
        }
        amount
    }

    /// `toggleSelectedItem`.
    pub fn toggle_selected_item(&mut self, selected: i32) {
        self.selected_item = if self.selected_item != selected && !self.outside_bounds(selected) {
            selected
        } else {
            NO_SELECTED_ITEM_INDEX
        };
    }

    /// `indexIsOutsideAllowedBounds`.
    fn outside_bounds(&self, selected: i32) -> bool {
        selected < 0 || selected as usize >= self.items.len()
    }

    /// `removeOne`: the selected entry (or the first).
    pub fn remove_one(&mut self) -> Option<ItemStack> {
        if self.items.is_empty() {
            return None;
        }
        let index = if self.outside_bounds(self.selected_item) { 0 } else { self.selected_item };
        let stack = self.items.remove(index as usize);
        if let Some(w) = item_weight(&stack)
            .and_then(|w| w.multiply(Fraction::of_int(stack.count as i64)))
            .and_then(|w| self.weight.subtract(w))
        {
            self.weight = w;
        }
        self.toggle_selected_item(NO_SELECTED_ITEM_INDEX);
        Some(stack)
    }

    /// `toImmutable`: non-empty templates in list order.
    pub fn to_immutable(&self) -> Vec<ItemStackTemplate> {
        self.items.iter().filter(|s| !s.is_empty()).map(stack_to_template).collect()
    }
}

/// `BundleItem.getSelectedItemIndex`.
pub fn selected_index(items: &[ItemStackTemplate], slot_selection: Option<i32>) -> i32 {
    let selected = slot_selection.unwrap_or(NO_SELECTED_ITEM_INDEX);
    if selected < 0 || selected as usize >= items.len() {
        NO_SELECTED_ITEM_INDEX
    } else {
        selected
    }
}

/// `BundleItem.toggleSelectedItem`: the stack's selection moves to
/// `selected`, or clears when it repeats / is out of bounds.
pub fn toggle_selected(slot_selection: Option<i32>, items_len: usize, selected: i32) -> Option<i32> {
    let outside = selected < 0 || selected as usize >= items_len;
    let current = slot_selection.unwrap_or(NO_SELECTED_ITEM_INDEX);
    if current != selected && !outside {
        Some(selected)
    } else {
        None
    }
}

/// `BundleItem.isBarVisible`.
pub fn is_bar_visible(stack: &ItemStack) -> bool {
    let w = weight_safe(&contents_of(stack).unwrap_or_default());
    w.num > 0
}

/// `BundleItem.getBarWidth`: `min(1 + mulAndTruncate(weight, 12), 13)`.
pub fn bar_width(stack: &ItemStack) -> i32 {
    let w = weight_safe(&contents_of(stack).unwrap_or_default());
    (1 + (w.num * 12 / w.den) as i32).min(13)
}

/// `BundleItem.getItemBarColor`/`getBarColor`: full bar
/// (>= 1) is red, otherwise blue.
pub fn bar_color(stack: &ItemStack) -> i32 {
    let w = weight_safe(&contents_of(stack).unwrap_or_default());
    if w.num >= w.den {
        ARGB_FULL_BAR
    } else {
        ARGB_BAR
    }
}

/// `ARGB.colorFromFloat(1.0, 1.0, 0.33, 0.33)` (`BundleItem`).
pub const ARGB_FULL_BAR: i32 = 0xFFFF_5454u32 as i32;
/// `ARGB.colorFromFloat(1.0, 0.44, 0.53, 1.0)`.
pub const ARGB_BAR: i32 = 0xFF70_87FFu32 as i32;

/// The `removeOne` "nothing to take" stack.
pub fn no_stack() -> ItemStack {
    empty_stack()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(name: &str, count: i32) -> ItemStack {
        let item = mc_data::item::Item::from_name(name).expect(name);
        ItemStack { item, count, patch: Default::default() }
    }

    /// `computeContentWeight`: 8 stone weigh `8 * 1/64` = 1/8.
    #[test]
    fn weight_is_one_over_max_stack_times_count() {
        let items = vec![stack_to_template(&stack("minecraft:stone", 8))];
        assert_eq!(weight_safe(&items), Fraction { num: 1, den: 8 });
        assert_eq!(fullness_display(&stack("minecraft:bundle", 1)), 0.0);
        let mut bundle = stack("minecraft:bundle", 1);
        set_contents(&mut bundle, &items);
        assert!((fullness_display(&bundle) - 0.125).abs() < 1e-6);
        assert_eq!(bar_width(&bundle), 2);
    }

    /// A nested bundle adds `1/16` on top of its own contents.
    #[test]
    fn nested_bundle_adds_one_sixteenth() {
        let mut inner = stack("minecraft:bundle", 1);
        set_contents(&mut inner, &[stack_to_template(&stack("minecraft:stone", 64))]);
        let inner_weight = item_weight(&inner).expect("weight");
        // 64 stone = 1, plus 1/16.
        assert_eq!(inner_weight, Fraction { num: 17, den: 16 });
    }

    /// `tryInsert` fills up to weight 1 and reports the amount taken.
    #[test]
    fn insert_stops_at_full_weight() {
        let mut m = Mutable::new(&[]);
        let mut stone = stack("minecraft:stone", 64);
        assert_eq!(m.try_insert(&mut stone), 64);
        assert_eq!(stone.count, 0, "stack drained");
        let mut more = stack("minecraft:stone", 64);
        assert_eq!(m.try_insert(&mut more), 0, "bundle already full");
        assert_eq!(m.to_immutable().len(), 1);
    }

    /// Shulker boxes never fit (`BlockItem.canFitInsideContainerItems`).
    #[test]
    fn shulker_boxes_do_not_fit() {
        assert!(!can_item_be_in_bundle(&stack("minecraft:shulker_box", 1)));
        assert!(can_item_be_in_bundle(&stack("minecraft:stone", 1)));
    }

    /// `removeOne` takes the selected entry and clears the selection.
    #[test]
    fn remove_one_follows_the_selected_index() {
        let mut m = Mutable::new(&[]);
        m.try_insert(&mut stack("minecraft:stone", 1));
        m.try_insert(&mut stack("minecraft:dirt", 1));
        // Newest first: index 0 is dirt, index 1 is stone.
        m.toggle_selected_item(1);
        let taken = m.remove_one().expect("one removed");
        assert_eq!(taken.item.name(), "minecraft:stone");
        assert_eq!(m.selected_item, NO_SELECTED_ITEM_INDEX);
    }

    /// Emptying a bundle clears the `bundle_contents` patch override without recording
    /// `!minecraft:bundle_contents` in `removed`.
    #[test]
    fn emptying_bundle_preserves_prototype_component() {
        let mut b = stack("minecraft:bundle", 1);
        set_contents(&mut b, &[stack_to_template(&stack("minecraft:stone", 1))]);
        set_contents(&mut b, &[]);
        assert!(b.patch.is_empty(), "empty bundle should revert to empty patch: {:?}", b.patch);
        assert_eq!(contents_of(&b), Some(Vec::new()));
    }
}
