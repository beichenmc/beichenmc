//! The 26.3 `ContainerComponent` family over `ItemStack` components: the
//! three implementors `ItemContainerContents` (`minecraft:container`),
//! `BundleContents` (`minecraft:bundle_contents`) and `ChargedProjectiles`
//! (`minecraft:charged_projectiles`), the `ContainerComponentManipulators`
//! kind table, and the mutable session (`ContainerComponent.Mutable`,
//! `SimpleMutableContainer`, `GrowableMutableContainer`) every slot operation
//! runs through.
//!
//! Vanilla anchors: `world/item/component/ContainerComponent`,
//! `SimpleMutableContainer`, `GrowableMutableContainer`,
//! `ItemContainerContents`, `BundleContents`,
//! `ChargedProjectiles`,
//! `level/storage/loot/ContainerComponentManipulators`.
//!
//! Writes go through the session; [`ComponentMut::commit`] writes the
//! component back and removes it when it is empty, which is what
//! `PatchedDataComponentMap.set` does for a value equal to the item default
//! (`EMPTY` for all three).

use mc_protocol::item::{DataComponent, ItemStack, ItemStackTemplate};

use beichen_world::item_provider::ItemProvider;

use crate::bundle::{self, Fraction};
use crate::{empty_stack, is_stackable, same_item_same_components};

/// `ItemContainerContents.MAX_SIZE` (`ItemContainerContents`).
pub const CONTAINER_MAX_SIZE: usize = 256;
/// `ChargedProjectiles.MAX_SIZE` (`ChargedProjectiles`).
pub const CHARGED_PROJECTILES_MAX_SIZE: usize = 1024;

/// `ContainerComponentManipulators` (`ContainerComponentManipulators`): the
/// three components that hold a list of stacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    /// `CONTAINER` — `minecraft:container` (`ItemContainerContents`).
    Container,
    /// `BUNDLE_CONTENTS` — `minecraft:bundle_contents` (`BundleContents`).
    BundleContents,
    /// `CHARGED_PROJECTILES` — `minecraft:charged_projectiles` (`ChargedProjectiles`).
    ChargedProjectiles,
}

impl ContainerKind {
    /// The component path (`minecraft:` dropped).
    pub fn component_name(self) -> &'static str {
        match self {
            ContainerKind::Container => "container",
            ContainerKind::BundleContents => "bundle_contents",
            ContainerKind::ChargedProjectiles => "charged_projectiles",
        }
    }

    /// `ContainerComponentManipulators.ALL_MANIPULATORS` lookup by component id. A bare path
    /// means `minecraft:` (`Identifier` default namespace); any other namespace is absent.
    pub fn for_component(id: &str) -> Option<ContainerKind> {
        let path = match id.split_once(':') {
            Some(("minecraft", path)) => path,
            Some(_) => return None,
            None => id,
        };
        match path {
            "container" => Some(ContainerKind::Container),
            "bundle_contents" => Some(ContainerKind::BundleContents),
            "charged_projectiles" => Some(ContainerKind::ChargedProjectiles),
            _ => None,
        }
    }

    /// Upper bound on the slot count (`canInsertNewSlots`, `ItemContainerContents`,
    /// `ChargedProjectiles`). A bundle is bounded by weight instead.
    fn max_size(self) -> usize {
        match self {
            ContainerKind::Container => CONTAINER_MAX_SIZE,
            ContainerKind::BundleContents => usize::MAX,
            ContainerKind::ChargedProjectiles => CHARGED_PROJECTILES_MAX_SIZE,
        }
    }
}

/// `ContainerComponent.itemCopies` (`ItemContainerContents`,
/// `BundleContents`, `ChargedProjectiles`): a copy of every
/// stack the component holds, holes as empty stacks. An absent component holds
/// nothing (`ComponentSlotCollection.itemCopies`, `ContainerComponentManipulator`).
pub fn items(stack: &ItemStack, kind: ContainerKind) -> Vec<ItemStack> {
    match kind {
        ContainerKind::Container => match crate::patched_id(stack, mc_data::components::CONTAINER) {
            Some(DataComponent::ContainerContents(slots)) => slots
                .iter()
                .map(|t| t.as_ref().map_or_else(empty_stack, bundle::template_to_stack))
                .collect(),
            _ => Vec::new(),
        },
        ContainerKind::BundleContents => bundle::contents_of(stack)
            .unwrap_or_default()
            .iter()
            .map(bundle::template_to_stack)
            .collect(),
        ContainerKind::ChargedProjectiles => match crate::patched_id(stack, mc_data::components::CHARGED_PROJECTILES) {
            Some(DataComponent::ItemStackTemplates(items)) => {
                items.iter().map(bundle::template_to_stack).collect()
            }
            _ => Vec::new(),
        },
    }
}

/// `BundleContents.getStackedWeight(ItemStack)` (`BundleContents`), `None`
/// on an arithmetic error.
fn stacked_weight(stack: &ItemStack) -> Option<Fraction> {
    bundle::item_weight(stack)?.multiply(Fraction::of_int(stack.count as i64))
}

/// `BundleContents.Mutable.getWeightWithAddedItems` (`BundleContents`): the weight
/// after adding `stack`, `None` when it cannot go in or the bundle would exceed weight 1.
fn weight_with_added(weight: Fraction, stack: &ItemStack) -> Option<Fraction> {
    if !bundle::can_item_be_in_bundle(stack) {
        return None;
    }
    let new = weight.add(stacked_weight(stack)?)?;
    // `compareTo(Fraction.ONE) <= 0`; both are normalized with a positive denominator.
    (new.num <= new.den).then_some(new)
}

/// A mutable session over one component: `asMutable()` of the item's component, with the
/// `ContainerComponent.Mutable` operations. The owner runs its whole operation on it and then
/// calls [`ComponentMut::commit`], as `ComponentSlotCollection` does
/// (`ContainerComponentManipulator`).
#[derive(Clone, Debug)]
pub struct ComponentMut {
    kind: ContainerKind,
    items: Vec<ItemStack>,
    /// `BundleContents.Mutable.weight` (bundles only; zero otherwise).
    weight: Fraction,
    /// `BundleContents.Mutable.needsFlattening`.
    needs_flattening: bool,
}

impl ComponentMut {
    /// `asMutable()`: `ItemContainerContents.asMutable`,
    /// `BundleContents.asMutable` (a bundle whose weight overflows opens empty),
    /// `ChargedProjectiles.asMutable`.
    pub fn open(stack: &ItemStack, kind: ContainerKind) -> Self {
        if kind == ContainerKind::BundleContents {
            let m = bundle::Mutable::new(&bundle::contents_of(stack).unwrap_or_default());
            return ComponentMut { kind, items: m.items, weight: m.weight, needs_flattening: false };
        }
        ComponentMut { kind, items: items(stack, kind), weight: Fraction::ZERO, needs_flattening: false }
    }

    /// `size()` of the mutable list.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The stack at `index` (`SimpleMutableContainer.items.get`).
    pub fn item(&self, index: usize) -> &ItemStack {
        &self.items[index]
    }

    /// Replaces the stack at `index` in place, with no weight or flattening update. Vanilla
    /// writes a nested container's stack object directly (`itemStack.set(...)` in
    /// `ContainerComponentManipulator`), so this matches it.
    pub fn set_raw(&mut self, index: usize, stack: ItemStack) {
        self.items[index] = stack;
    }

    /// `setItem` (`SimpleMutableContainer`; bundles: `BundleContents.Mutable.setItem`,
    /// `BundleContents`). `false` when a bundle would overflow.
    pub fn set_item(&mut self, index: usize, stack: ItemStack) -> bool {
        if self.kind != ContainerKind::BundleContents {
            self.items[index] = stack;
            return true;
        }
        let current = &self.items[index];
        let adjusted = if current.is_empty() {
            Some(self.weight)
        } else {
            stacked_weight(current).and_then(|w| self.weight.subtract(w))
        };
        let Some(adjusted) = adjusted else { return false };
        let new_weight = if stack.is_empty() { Some(adjusted) } else { weight_with_added(adjusted, &stack) };
        let Some(new_weight) = new_weight else { return false };
        self.items[index] = stack;
        self.weight = new_weight;
        self.needs_flattening = true;
        true
    }

    /// `canInsertNewSlots`.
    pub fn can_insert_new_slots(&self) -> bool {
        match self.kind {
            ContainerKind::BundleContents => self.weight.num < self.weight.den,
            _ => self.items.len() < self.kind.max_size(),
        }
    }

    /// `addSlotWithItem` (`GrowableMutableContainer`), with the bundle
    /// (`BundleContents`) and charged-projectile (`ChargedProjectiles`)
    /// overrides. `false` when the provider cannot supply a stack that fits.
    pub fn add_slot_with_item(&mut self, provider: &mut dyn ItemProvider) -> bool {
        match self.kind {
            ContainerKind::Container => self.push_next(provider),
            ContainerKind::ChargedProjectiles => provider.find_next_non_empty() && self.push_next(provider),
            ContainerKind::BundleContents => {
                if !provider.find_next_non_empty() {
                    return false;
                }
                let Some(peeked) = provider.peek_item() else { return false };
                let Some(new_weight) = weight_with_added(self.weight, &peeked) else { return false };
                if self.push_next(provider) {
                    self.weight = new_weight;
                    self.needs_flattening = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    fn push_next(&mut self, provider: &mut dyn ItemProvider) -> bool {
        match provider.next_item() {
            Some(stack) => {
                self.items.push(stack);
                true
            }
            None => false,
        }
    }

    /// `BundleContents.Mutable.mergeIdenticalStacks` (`BundleContents`): drops empty
    /// stacks and merges equal ones into the later slot. Only bundles can need it.
    pub fn flatten(&mut self) {
        if self.kind != ContainerKind::BundleContents || !self.needs_flattening {
            return;
        }
        let mut index = 0;
        while index < self.items.len() {
            if self.items[index].is_empty() {
                self.items.remove(index);
                continue;
            }
            match self.find_same_after(index) {
                Some(target) => {
                    // `items.set(stackIndex, itemStack.copyWithCount(mergedCount))` then
                    // `items.remove(index--)`: the earlier stack's copy lands at the later index.
                    let mut merged = self.items[index].clone();
                    merged.count = self.items[index].count + self.items[target].count;
                    self.items[target] = merged;
                    self.items.remove(index);
                }
                None => index += 1,
            }
        }
        self.needs_flattening = false;
    }

    /// `findStackIndexWithinRange(itemStack, index + 1, size)` (`BundleContents`).
    fn find_same_after(&self, index: usize) -> Option<usize> {
        let stack = &self.items[index];
        if !is_stackable(stack) {
            return None;
        }
        (index + 1..self.items.len()).find(|&i| same_item_same_components(&self.items[i], stack))
    }

    /// `replaceSlotItems` (`SimpleMutableContainer`; `GrowableMutableContainer`;
    /// bundles merge first, `BundleContents`). `select` is the slot selector's
    /// `trySelectSlot`: it sees each stack in order, and `ItemStack.EMPTY` for each slot growth.
    /// Returns the number of successful writes.
    pub fn replace_slot_items(
        &mut self,
        provider: &mut dyn ItemProvider,
        select: &mut dyn FnMut(&ItemStack) -> bool,
    ) -> usize {
        self.flatten();
        let mut ok = 0;
        let mut index = 0;
        while index < self.items.len() && provider.has_next() {
            if select(&self.items[index]) {
                if let Some(next) = provider.next_item() {
                    if self.set_item(index, next) {
                        ok += 1;
                    }
                }
            }
            index += 1;
        }
        let empty = empty_stack();
        while provider.has_next() && self.can_insert_new_slots() && select(&empty) && self.add_slot_with_item(provider) {
            ok += 1;
        }
        ok
    }

    /// `toImmutable()` followed by `itemStack.set(type, …)`: merges a bundle, then writes the
    /// component. Container: `ItemContainerContents.fromItems`, a dense list up to the
    /// last non-empty stack. Bundle: non-empty stacks in order (`BundleContents`).
    /// Charged projectiles: non-empty stacks (`ChargedProjectiles`). An empty value
    /// removes the component.
    pub fn commit(mut self, stack: &mut ItemStack) {
        self.flatten();
        let value = match self.kind {
            ContainerKind::Container => {
                let slots: Vec<Option<ItemStackTemplate>> = match self.items.iter().rposition(|s| !s.is_empty()) {
                    Some(last) => self.items[..=last]
                        .iter()
                        .map(|s| (!s.is_empty()).then(|| bundle::stack_to_template(s)))
                        .collect(),
                    None => Vec::new(),
                };
                (!slots.is_empty()).then_some(DataComponent::ContainerContents(slots))
            }
            ContainerKind::BundleContents | ContainerKind::ChargedProjectiles => {
                let templates: Vec<ItemStackTemplate> = self
                    .items
                    .iter()
                    .filter(|s| !s.is_empty())
                    .map(bundle::stack_to_template)
                    .collect();
                (!templates.is_empty()).then_some(DataComponent::ItemStackTemplates(templates))
            }
        };
        let name = self.kind.component_name();
        match value {
            Some(v) => {
                stack.patch.set_named(name, v);
            }
            None => {
                stack.patch.clear_named(name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_world::item_provider::ArrayItemProvider;

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack { item: mc_data::item::Item::from_name(name).expect("test item"), count, patch: Default::default() }
    }

    #[test]
    fn kind_names_follow_the_manipulator_table() {
        assert_eq!(ContainerKind::for_component("minecraft:container"), Some(ContainerKind::Container));
        assert_eq!(ContainerKind::for_component("bundle_contents"), Some(ContainerKind::BundleContents));
        assert_eq!(ContainerKind::for_component("minecraft:charged_projectiles"), Some(ContainerKind::ChargedProjectiles));
        assert_eq!(ContainerKind::for_component("other:container"), None);
        assert_eq!(ContainerKind::for_component("minecraft:chest"), None);
    }

    /// `ItemContainerContents.fromItems` keeps holes up to the last stack, and an empty result
    /// removes the component (`PatchedDataComponentMap.set` with the default `EMPTY`).
    #[test]
    fn container_grows_through_the_provider_and_commits_dense() {
        let mut chest = stack("minecraft:chest", 1);
        let mut m = ComponentMut::open(&chest, ContainerKind::Container);
        assert!(m.is_empty());
        let mut provider = ArrayItemProvider::of(vec![stack("minecraft:stone", 2)]);
        let mut select_all = |_: &ItemStack| true;
        assert_eq!(m.replace_slot_items(&mut provider, &mut select_all), 1);
        m.commit(&mut chest);
        let Some(DataComponent::ContainerContents(slots)) = chest.patch.get_named("container") else {
            panic!("container written");
        };
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].as_ref().map(|t| t.count), Some(2));

        let mut m = ComponentMut::open(&chest, ContainerKind::Container);
        assert_eq!(m.len(), 1);
        m.set_item(0, empty_stack());
        m.commit(&mut chest);
        assert!(chest.patch.get_named("container").is_none());
        assert!(chest.patch.removed().is_empty(), "empty container reverts to default without `!container`");
    }

    /// A full bundle (weight 1) refuses growth: `canInsertNewSlots` is false and `addSlotWithItem`
    /// would overflow (`BundleContents`).
    #[test]
    fn full_bundle_refuses_new_slots() {
        let mut bundle_stack = stack("minecraft:bundle", 1);
        bundle::set_contents(&mut bundle_stack, &[bundle::stack_to_template(&stack("minecraft:stone", 64))]);
        let mut m = ComponentMut::open(&bundle_stack, ContainerKind::BundleContents);
        assert_eq!(m.len(), 1);
        assert!(!m.can_insert_new_slots());
        let mut provider = ArrayItemProvider::of(vec![stack("minecraft:stone", 1)]);
        assert!(!m.add_slot_with_item(&mut provider));
    }

    /// `mergeIdenticalStacks` drops empties and merges equal stacks into the later slot with the
    /// summed count (`BundleContents`).
    #[test]
    fn bundle_flatten_merges_identical_stacks() {
        let bundle_stack = stack("minecraft:bundle", 1);
        let mut m = ComponentMut::open(&bundle_stack, ContainerKind::BundleContents);
        m.items = vec![stack("minecraft:stone", 1), stack("minecraft:stone", 2)];
        m.needs_flattening = true;
        m.flatten();
        assert_eq!(m.len(), 1);
        assert_eq!(m.item(0).count, 3);
    }
}
