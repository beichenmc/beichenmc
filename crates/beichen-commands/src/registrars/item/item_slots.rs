//! `ItemCommands` slot collections (26.3): the `SlotSource` tree a `slots` argument evaluates to,
//! the `SlotSelector` that decides which slots an operation takes, and the `ItemProvider` that
//! feeds `replace` / `fill` / `override`.
//!
//! Java: `world/item/slot/SlotCollection`, `world/item/slot/SlotSelector`,
//! `SlotSourceArgument`, `server/commands/item/ItemCommands`
//! (`ItemProvider`, `getSlotsFromProvider`, `applyModifier`).

use std::cell::Cell;
use std::rc::Rc;

use mc_data::math::BlockPos;
use beichen_menu::container_component::{self, ComponentMut, ContainerKind};
use beichen_world::item_provider::ItemProvider;
use mc_loot::{ContainerKind as LootContainerKind, ItemPredicate, LootContext, LootFunction, SlotSource};
use mc_protocol::item::ItemStack;

use crate::item_cmds::{
    block_container, not_a_container, read_block_slot, roll_container_loot_targets, set_one_entity_slot, slot_ids,
    slot_stack_of, write_block_slot,
};
use crate::CommandCtx;
use beichen_state::level::LevelId;

/// The thing a slot belongs to: an entity (`EntityItemAccessor`) or a block container
/// (`BlockItemAccessor`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Entity(i32),
    Block(LevelId, BlockPos),
}

/// One concrete slot of one target.
#[derive(Clone, Copy)]
pub(crate) struct Slot {
    pub(crate) target: Target,
    pub(crate) id: i32,
}

/// The parsed `slots` / `sourceSlots` argument (`SlotSourceArgument.Result`).
pub(crate) enum SlotSpec {
    /// A `SlotRanges` name (`SlotSourceArgument.parse`, first branch). Errors echo the name.
    Named { name: String, ids: Vec<i32> },
    /// A `slot_source` value, from the registry or inline SNBT. Errors are unnamed.
    Inline(SlotSource),
}

/// `SlotSourceArgument.parse`: a `SlotRanges` name first (`SlotRanges.tryRead`), then a
/// `slot_source` holder through `ResourceOrIdArgument` (`Registries.SLOT_SOURCE`, which ships
/// empty in 26.3, so every id is `no_such_element`), then the inline `SlotSources.DIRECT_CODEC`
/// form read from SNBT.
pub(crate) fn parse_spec(raw: &str) -> Result<SlotSpec, String> {
    if let Ok(ids) = slot_ids(raw) {
        return Ok(SlotSpec::Named { name: raw.to_string(), ids });
    }
    let failed = |msg: &dyn std::fmt::Display| {
        crate::lang_msg("argument.resource_or_id.failed_to_parse", &[&msg.to_string()])
    };
    if raw.parse::<mc_protocol::Identifier>().is_ok() {
        let full = if raw.contains(':') { raw.to_string() } else { format!("minecraft:{raw}") };
        return Err(crate::lang_msg(
            "argument.resource_or_id.no_such_element",
            &[&full, "minecraft:slot_source"],
        ));
    }
    let tag = mc_nbt::snbt::parse(raw).map_err(|e| failed(&e))?;
    let json = match &tag {
        mc_nbt::Tag::Compound(_) => mc_nbt::nbt_to_json(&tag),
        _ => return Err(failed(&format!("expected compound tag, got {}", tag.type_name()))),
    };
    mc_loot::parse_slot_source(&json).map(SlotSpec::Inline).map_err(|e| failed(&e))
}

/// A `SlotCollection` (`world/item/slot/SlotCollection`) built from a `SlotSource` against one target. The
/// variants are the collections `SlotCollection.of(SlotAccess)` (SlotCollection), `of(Collection)`
/// (`EMPTY` for zero slots), and `concat` build.
pub(crate) enum Col {
    /// `SlotCollection.EMPTY` (SlotCollection).
    Empty,
    /// Slots that exist on the target (`SlotCollection.of` / `Multiple`).
    Slots(Vec<Slot>),
    /// `SlotCollection.concat` / `Group`.
    Concat(Vec<Col>),
    /// `SlotCollection.Filtered`.
    Filter(Box<Col>, Rc<ItemPredicate>),
    /// `SlotCollection.Limited`.
    Limit(Box<Col>, usize),
    /// `ContentsSlotSource` (`FlatMapped`, `SlotCollection`): every stack of `parent`
    /// is opened as `kind`'s component, and the selected slots of its component are the members.
    Contents { parent: Box<Col>, kind: ContainerKind },
}

/// `ItemCommands.getSlotsFromProvider` (ItemCommands) / `SlotSource.provide`, for one target.
///
/// `Range` reads the `container` source only; `contents` and the non-container range sources
/// need the item-component write-back and loot-context slot providers that this port lacks, so
/// they fail rather than silently select nothing.
pub(crate) fn build(ctx: &CommandCtx, spec: &SlotSpec, target: Target, source: bool) -> Result<Col, String> {
    match spec {
        SlotSpec::Named { ids, .. } => container_slots(ctx, target, ids, source),
        SlotSpec::Inline(src) => build_source(ctx, src, target, source),
    }
}

fn build_source(ctx: &CommandCtx, src: &SlotSource, target: Target, source: bool) -> Result<Col, String> {
    match src {
        SlotSource::Empty => Ok(Col::Empty),
        SlotSource::Group(parts) => Ok(Col::Concat(
            parts
                .iter()
                .map(|p| build_source(ctx, p, target, source))
                .collect::<Result<_, _>>()?,
        )),
        SlotSource::Filtered { source: inner, filter } => Ok(Col::Filter(
            Box::new(build_source(ctx, inner, target, source)?),
            Rc::new((**filter).clone()),
        )),
        SlotSource::Limit { source: inner, limit } => Ok(Col::Limit(
            Box::new(build_source(ctx, inner, target, source)?),
            usize::try_from(*limit).unwrap_or(0),
        )),
        // `RangeSlotSource.provide` (`RangeSlotSource`): `source.get(context)` is a
        // `SlotProvider` → its `getSlotsFromRange`, else `SlotCollection.EMPTY`. The `/item` slot-source
        // context (`ItemCommands`, `COMMAND_SLOT_SOURCE`) carries `CONTAINER` (the target)
        // and `THIS_ENTITY` (the command's entity) only, so `container` and `this` resolve and every
        // other `LootContextArg` (`attacker`, `target_entity`, `block_entity`, …) is null → empty.
        SlotSource::Range { source: from, slots } => {
            let ids = slot_ids(slots)?;
            match from.as_str() {
                "container" => container_slots(ctx, target, &ids, source),
                "this" => match ctx.source_entity() {
                    Some(eid) => container_slots(ctx, Target::Entity(eid), &ids, source),
                    None => Ok(Col::Empty),
                },
                _ => Ok(Col::Empty),
            }
        }
        SlotSource::Contents { source: inner, component } => Ok(Col::Contents {
            parent: Box::new(build_source(ctx, inner, target, source)?),
            kind: component_kind(*component),
        }),
    }
}

/// The existing slots among `ids` on `target`. A block target must be a container
/// (`BlockItemAccessor`, `not_a_container` otherwise). Ids past the container's size and entity
/// slots that do not exist are skipped, as `getSlot` returning null is in Java.
fn container_slots(ctx: &CommandCtx, target: Target, ids: &[i32], source: bool) -> Result<Col, String> {
    let slots = match target {
        Target::Entity(pid) => ids
            .iter()
            .filter(|&&id| slot_stack_of(&*ctx.server, pid, id).is_some())
            .map(|&id| Slot { target, id })
            .collect(),
        Target::Block(level, pos) => {
            let container = block_container(&*ctx.server, level, pos)
                .ok_or_else(|| not_a_container(pos, source))?;
            ids.iter()
                .filter(|&&id| usize::try_from(id).is_ok_and(|i| i < container.size()))
                .map(|&id| Slot { target, id })
                .collect()
        }
    };
    Ok(Col::Slots(slots))
}

/// `SlotSelector` (`SlotSelector`). Every selector a command uses is a `TrackingSelector`
/// rooted at one shared counter (`SlotSelector.tracking`): filters add predicates, and a limit takes
/// the smaller bound, so `selectedCount` sees every selection across all targets.
#[derive(Clone)]
pub(crate) struct Selector {
    preds: Vec<Pred>,
    limit: usize,
    count: Rc<Cell<usize>>,
}

/// A `FilteringSelector` predicate: `NON_EMPTY_SLOTS` or an item predicate.
#[derive(Clone)]
enum Pred {
    NonEmpty,
    Loot(Rc<ItemPredicate>),
}

impl Pred {
    fn matches(&self, ctx: &CommandCtx, stack: &ItemStack) -> bool {
        match self {
            Pred::NonEmpty => !stack.is_empty(),
            Pred::Loot(p) => item_pred(ctx, p, stack),
        }
    }
}

impl Selector {
    /// `SlotSelector.tracking(ANY_SLOT, selectedCount)`.
    pub(crate) fn tracking(count: Rc<Cell<usize>>) -> Self {
        Self { preds: Vec::new(), limit: usize::MAX, count }
    }

    /// `SlotSelector.tracking(NON_EMPTY_SLOTS, selectedCount)`, used by `modify`.
    pub(crate) fn tracking_non_empty(count: Rc<Cell<usize>>) -> Self {
        Self { preds: vec![Pred::NonEmpty], limit: usize::MAX, count }
    }

    /// `SlotSelector.filter` on a tracking selector: the predicate joins the inner filter.
    fn filter(&self, pred: Pred) -> Self {
        let mut next = self.clone();
        next.preds.push(pred);
        next
    }

    /// `TrackingSelector.limit`: keeps the counter, takes the smaller limit.
    fn limit(&self, n: usize) -> Self {
        Self { limit: self.limit.min(n), ..self.clone() }
    }

    /// `TrackingSelector.trySelectSlot`: `selectedCount < limit && inner.trySelectSlot(stack)`,
    /// then count it.
    fn try_select(&self, ctx: &CommandCtx, stack: &ItemStack) -> bool {
        if self.count.get() >= self.limit || !self.preds.iter().all(|p| p.matches(ctx, stack)) {
            return false;
        }
        self.count.set(self.count.get() + 1);
        true
    }
}

/// `component_kind` for a loot `contents` source: `ContainerComponentManipulators` entry to the
/// session kind the menu crate writes.
fn component_kind(kind: LootContainerKind) -> ContainerKind {
    match kind {
        LootContainerKind::Container => ContainerKind::Container,
        LootContainerKind::BundleContents => ContainerKind::BundleContents,
        LootContainerKind::ChargedProjectiles => ContainerKind::ChargedProjectiles,
    }
}

/// A stack an operation writes through (`SlotAccess`): a live target slot, or an element of the
/// open component session it was selected from (`SimpleMutableContainer.modifySlots`,
/// `SimpleMutableContainer`).
pub(crate) enum Place<'a> {
    Slot(Slot),
    Item { session: &'a mut ComponentMut, index: usize },
}

impl Place<'_> {
    /// `SlotAccess.get`: a copy of the stack, `None` when the target slot no longer exists.
    fn get(&self, ctx: &CommandCtx) -> Option<ItemStack> {
        match self {
            Place::Slot(slot) => read_slot(ctx, *slot),
            Place::Item { session, index } => Some(session.item(*index).clone()),
        }
    }

    /// `SlotAccess.set`: whether the target accepted the stack.
    fn set(&mut self, ctx: &mut CommandCtx, stack: &ItemStack) -> bool {
        match self {
            Place::Slot(slot) => write_slot(ctx, *slot, stack),
            Place::Item { session, index } => session.set_item(*index, stack.clone()),
        }
    }

    /// `itemStack.set(...)` on the stack object (`ContainerComponentManipulator`): how a
    /// `contents` source writes its parent stack back after its component slots were visited.
    fn put_raw(&mut self, ctx: &mut CommandCtx, stack: ItemStack) {
        match self {
            Place::Slot(slot) => {
                write_slot(ctx, *slot, &stack);
            }
            Place::Item { session, index } => session.set_raw(*index, stack),
        }
    }
}

impl Col {
    /// The block containers whose slots this collection holds, once each. `SlotCollection` only holds
    /// slots the container has, so an empty selection names no container.
    pub(crate) fn block_targets(&self) -> Vec<Target> {
        let mut out: Vec<Target> = Vec::new();
        self.collect_block_targets(&mut out);
        out
    }

    fn collect_block_targets(&self, out: &mut Vec<Target>) {
        match self {
            Col::Empty => {}
            Col::Slots(slots) => {
                for slot in slots {
                    if matches!(slot.target, Target::Block(..)) && !out.contains(&slot.target) {
                        out.push(slot.target);
                    }
                }
            }
            Col::Concat(parts) => parts.iter().for_each(|part| part.collect_block_targets(out)),
            Col::Filter(inner, _) | Col::Limit(inner, _) => inner.collect_block_targets(out),
            Col::Contents { parent, .. } => parent.collect_block_targets(out),
        }
    }

    /// `SlotCollection.size()` reads stacks for `Filtered` (`SlotCollection`) and
    /// `FlatMapped`, which stream `itemCopies()`; the plain `of(...)`/`concat`/`Limited`
    /// variants only count their slots.
    pub(crate) fn size_reads_items(&self) -> bool {
        match self {
            Col::Empty | Col::Slots(_) => false,
            Col::Filter(..) | Col::Contents { .. } => true,
            Col::Concat(parts) => parts.iter().any(Col::size_reads_items),
            Col::Limit(inner, _) => inner.size_reads_items(),
        }
    }

    /// [`Self::item_copies`] for a caller that may write: a pending loot table on any block container
    /// in the collection is rolled first (`RandomizableContainerBlockEntity.getItem`,
    /// `RandomizableContainerBlockEntity`; `DecoratedPotBlockEntity.getTheItem`).
    pub(crate) fn read_items(&self, ctx: &mut CommandCtx) -> Vec<ItemStack> {
        roll_container_loot_targets(ctx, &self.block_targets());
        self.item_copies(&*ctx)
    }

    /// `SlotCollection.replaceSlotItems`: EMPTY (SlotCollection), `of(SlotAccess)` and
    /// `of(Collection)`, with `concat` summing its parts. Each selected slot takes the
    /// provider's next item, and the count of successful writes is returned. A slot is only selected while the
    /// provider has items left, so the provider is not consumed past the last slot.
    pub(crate) fn replace(&self, ctx: &mut CommandCtx, items: &mut Provider, sel: &Selector) -> usize {
        // The selector reads each slot (`SlotAccess.get`), so a pending container rolls first; an
        // empty selection names no container and stays pending.
        roll_container_loot_targets(ctx, &self.block_targets());
        match self {
            Col::Empty => 0,
            Col::Slots(slots) => {
                let mut changed = 0;
                for &slot in slots {
                    if !items.has_next() {
                        break;
                    }
                    let Some(current) = read_slot(ctx, slot) else { continue };
                    if sel.try_select(ctx, &current) {
                        let next = items.next();
                        if write_slot(ctx, slot, &next) {
                            changed += 1;
                        }
                    }
                }
                changed
            }
            Col::Concat(parts) => parts.iter().map(|p| p.replace(ctx, items, sel)).sum(),
            Col::Filter(col, pred) => col.replace(ctx, items, &sel.filter(Pred::Loot(pred.clone()))),
            Col::Limit(col, n) => col.replace(ctx, items, &sel.limit(*n)),
            Col::Contents { parent, kind } => {
                // `FlatMapped.replaceSlotItems` (`SlotCollection`): every parent stack is
                // visited with the any-slot selector, and its component takes the replacement.
                let mut changed = 0;
                // The consumer cannot fail: a replace writes no command error.
                let _ = parent.visit(ctx, &Selector::tracking(Rc::new(Cell::new(0))), &mut |ctx, mut place| {
                    if items.has_next() {
                        if let Some(mut stack) = place.get(ctx) {
                            let mut session = ComponentMut::open(&stack, *kind);
                            changed += session.replace_slot_items(&mut *items, &mut |s| sel.try_select(&*ctx, s));
                            session.commit(&mut stack);
                            place.put_raw(ctx, stack);
                        }
                    }
                    Ok(())
                });
                changed
            }
        }
    }

    /// The slot walk every operation shares (`SlotCollection.modifySlots`: EMPTY, `of(SlotAccess)`,
    /// `of(Collection)`, `concat`): `f` is called on each
    /// selected slot in order, and `sel` decides which are selected. A `Contents` node opens each
    /// stack its parent selects as a session, walks its selected component slots, then writes the
    /// stack back (`ComponentSlotCollection.modifySlots`, `ContainerComponentManipulator`).
    fn visit(
        &self,
        ctx: &mut CommandCtx,
        sel: &Selector,
        f: &mut dyn FnMut(&mut CommandCtx, Place<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        // `modifySlots` reads each selected slot for its selector, so a pending container rolls first.
        roll_container_loot_targets(ctx, &self.block_targets());
        match self {
            Col::Empty => Ok(()),
            Col::Slots(slots) => {
                for &slot in slots {
                    let Some(current) = read_slot(ctx, slot) else { continue };
                    if sel.try_select(ctx, &current) {
                        f(ctx, Place::Slot(slot))?;
                    }
                }
                Ok(())
            }
            Col::Concat(parts) => {
                for part in parts {
                    part.visit(ctx, sel, f)?;
                }
                Ok(())
            }
            Col::Filter(col, pred) => col.visit(ctx, &sel.filter(Pred::Loot(pred.clone())), f),
            Col::Limit(col, n) => col.visit(ctx, &sel.limit(*n), f),
            Col::Contents { parent, kind } => {
                parent.visit(ctx, &Selector::tracking(Rc::new(Cell::new(0))), &mut |ctx, mut place| {
                    let Some(mut stack) = place.get(ctx) else { return Ok(()) };
                    let mut session = ComponentMut::open(&stack, *kind);
                    session.flatten();
                    let mut index = 0;
                    while index < session.len() {
                        if sel.try_select(&*ctx, session.item(index)) {
                            f(ctx, Place::Item { session: &mut session, index })?;
                        }
                        index += 1;
                    }
                    session.commit(&mut stack);
                    place.put_raw(ctx, stack);
                    Ok(())
                })
            }
        }
    }

    /// `SlotCollection.modifySlots` (SlotCollection) with `ItemCommands.CountingModifier`
    /// (`CountingModifier`):
    /// each selected slot takes the modifier's result (`applyModifier` on a copy), and the count of
    /// writes the target accepted is returned.
    pub(crate) fn modify(&self, ctx: &mut CommandCtx, func: &LootFunction, sel: &Selector) -> Result<usize, String> {
        let mut changed = 0;
        self.visit(ctx, sel, &mut |ctx, mut place| {
            let Some(current) = place.get(ctx) else { return Ok(()) };
            let out = apply_function(ctx, func, current)?;
            if place.set(ctx, &out) {
                changed += 1;
            }
            Ok(())
        })?;
        Ok(changed)
    }

    /// `SlotCollection.itemCopies` (SlotCollection): a copy of every item the
    /// collection holds, in order (empty stacks included), filtered and limited as the collection is.
    pub(crate) fn item_copies(&self, ctx: &CommandCtx) -> Vec<ItemStack> {
        match self {
            Col::Empty => Vec::new(),
            Col::Slots(slots) => slots.iter().filter_map(|&slot| read_slot(ctx, slot)).collect(),
            Col::Concat(parts) => parts.iter().flat_map(|p| p.item_copies(ctx)).collect(),
            Col::Filter(col, pred) => {
                col.item_copies(ctx).into_iter().filter(|s| item_pred(ctx, pred, s)).collect()
            }
            Col::Limit(col, n) => col.item_copies(ctx).into_iter().take(*n).collect(),
            Col::Contents { parent, kind } => parent
                .item_copies(ctx)
                .iter()
                .flat_map(|stack| container_component::items(stack, *kind))
                .collect(),
        }
    }
}

/// `ItemCommands.ItemProvider` (`ItemProvider.of`, `cycle`, `orElseProvide`).
pub(crate) enum Provider {
    /// `ItemProvider.of(items)`: each item once, then exhausted.
    Array { items: Vec<ItemStack>, pos: usize },
    /// `ItemProvider.cycle(items)`: repeats the items forever (`fill`).
    Cycled { items: Vec<ItemStack>, pos: usize },
    /// `orElseProvide(EMPTY)`: the inner provider, then empty stacks forever (`override`).
    /// `using` is `FallbackItemProvider.isUsingFallback` (`ItemProvider`): once the
    /// fallback is in use, the inner provider is not consulted again.
    Fallback { inner: Box<Provider>, fallback: ItemStack, using: bool },
}

impl Provider {
    pub(crate) fn of(items: Vec<ItemStack>) -> Self {
        Provider::Array { items, pos: 0 }
    }

    pub(crate) fn cycle(items: Vec<ItemStack>) -> Self {
        Provider::Cycled { items, pos: 0 }
    }

    pub(crate) fn or_empty(self) -> Self {
        Provider::Fallback { inner: Box::new(self), fallback: beichen_menu::empty_stack(), using: false }
    }

    fn has_next(&self) -> bool {
        match self {
            Provider::Array { items, pos } => *pos < items.len(),
            Provider::Cycled { items, .. } => !items.is_empty(),
            Provider::Fallback { .. } => true,
        }
    }

    /// Only called after `has_next` returned true.
    fn next(&mut self) -> ItemStack {
        match self {
            Provider::Array { items, pos } => {
                let stack = items[*pos].clone();
                *pos += 1;
                stack
            }
            Provider::Cycled { items, pos } => {
                let stack = items[*pos % items.len()].clone();
                *pos += 1;
                stack
            }
            Provider::Fallback { inner, fallback, using } => {
                if !*using {
                    if inner.has_next() {
                        return inner.next();
                    }
                    *using = true;
                }
                fallback.clone()
            }
        }
    }

    /// `ItemProvider.peek`: the next stack without consuming it, `None` where vanilla throws.
    fn peek(&mut self) -> Option<ItemStack> {
        match self {
            Provider::Array { items, pos } => items.get(*pos).cloned(),
            Provider::Cycled { items, pos } => (!items.is_empty()).then(|| items[*pos % items.len()].clone()),
            Provider::Fallback { inner, fallback, using } => {
                if !*using {
                    if inner.has_next() {
                        return inner.peek();
                    }
                    *using = true;
                }
                Some(fallback.clone())
            }
        }
    }

    /// `ItemProvider.findNext`: moves onto the first stack the predicate accepts.
    fn find_next(&mut self, predicate: &mut dyn FnMut(&ItemStack) -> bool) -> bool {
        match self {
            Provider::Array { items, pos } => match (*pos..items.len()).find(|&i| predicate(&items[i])) {
                Some(index) => {
                    *pos = index;
                    true
                }
                None => false,
            },
            Provider::Cycled { items, pos } => {
                let len = items.len();
                for offset in 0..len {
                    if predicate(&items[(*pos + offset) % len]) {
                        *pos += offset;
                        return true;
                    }
                }
                false
            }
            Provider::Fallback { inner, fallback, using } => {
                if *using {
                    return predicate(&*fallback);
                }
                if inner.find_next(predicate) {
                    return true;
                }
                if predicate(&*fallback) {
                    *using = true;
                    return true;
                }
                false
            }
        }
    }

    /// `ItemProvider.restart`: each target starts from the first item.
    pub(crate) fn restart(&mut self) {
        match self {
            Provider::Array { pos, .. } | Provider::Cycled { pos, .. } => *pos = 0,
            Provider::Fallback { inner, using, .. } => {
                inner.restart();
                *using = false;
            }
        }
    }
}

impl ItemProvider for Provider {
    fn has_next(&self) -> bool {
        Provider::has_next(self)
    }

    fn restart(&mut self) {
        Provider::restart(self)
    }

    fn next_item(&mut self) -> Option<ItemStack> {
        Provider::has_next(self).then(|| Provider::next(self))
    }

    fn peek_item(&mut self) -> Option<ItemStack> {
        Provider::peek(self)
    }

    fn find_next(&mut self, predicate: &mut dyn FnMut(&ItemStack) -> bool) -> bool {
        Provider::find_next(self, predicate)
    }
}

/// The slot's current stack, read through the target (`SlotAccess.get`). `None` when the slot no
/// longer exists.
fn read_slot(ctx: &CommandCtx, slot: Slot) -> Option<ItemStack> {
    match slot.target {
        Target::Entity(pid) => slot_stack_of(&*ctx.server, pid, slot.id),
        Target::Block(level, pos) => read_block_slot(&*ctx.server, level, pos, slot.id, false).ok(),
    }
}

/// `SlotAccess.set`: whether the target accepted the stack.
fn write_slot(ctx: &mut CommandCtx, slot: Slot, stack: &ItemStack) -> bool {
    match slot.target {
        Target::Entity(pid) => set_one_entity_slot(&mut *ctx.server, pid, slot.id, stack),
        Target::Block(level, pos) => {
            write_block_slot(&mut *ctx.server, level, pos, slot.id, stack, true).is_ok()
        }
    }
}

/// `Predicate<ItemStack>` for a loot `ItemPredicate`, with the command's loot context.
fn item_pred(ctx: &CommandCtx, pred: &ItemPredicate, stack: &ItemStack) -> bool {
    let this_entity = ctx
        .source_entity()
        .and_then(|eid| ctx.server.player_entity_info(eid));
    let (x, y, z) = ctx.source_position();
    let modifiers = &ctx.server.core().item_modifiers;
    let bundle_fn = ctx.server.loot_bundle_set_contents_fn();
    let loot = LootContext {
        origin: Some([x, y, z]),
        this_entity: this_entity.as_ref(),
        item_modifiers: Some(modifiers),
        bundle_set_contents: Some(&bundle_fn),
        ..Default::default()
    };
    let mut rng = ctx.server.game_rng();
    mc_loot::item_predicate_matches(&loot, pred, stack, &mut rng)
}

/// `ItemCommands.applyModifier` (ItemCommands), with the function already resolved:
/// run it in the command context (`ORIGIN` = the source position, `THIS_ENTITY` = the source
/// entity), then limit the count to the item's max stack size.
pub(crate) fn apply_function(
    ctx: &CommandCtx,
    func: &LootFunction,
    stack: ItemStack,
) -> Result<ItemStack, String> {
    let tables = ctx.server.core().loot_tables.clone();
    let (x, y, z) = ctx.source_position();
    let this_entity = ctx
        .source_entity()
        .and_then(|eid| ctx.server.player_entity_info(eid));
    let modifiers = &ctx.server.core().item_modifiers;
    let predicates = &ctx.server.core().predicates;
    let bundle_fn = ctx.server.loot_bundle_set_contents_fn();
    let level = ctx.source_level();
    let loot = LootContext {
        origin: Some([x, y, z]),
        this_entity: this_entity.as_ref(),
        item_modifiers: Some(modifiers),
        predicates: Some(predicates),
        bundle_set_contents: Some(&bundle_fn),
        raining: Some(ctx.server.core().weather_rain),
        thundering: Some(ctx.server.core().weather_thunder),
        day_time: Some(ctx.server.level(level).world.level_dat.time_of_day),
        ..Default::default()
    };
    let enchantments = ctx.server.core().enchantments.clone();
    let mut rng = ctx.server.game_rng();
    let mut out = mc_loot::apply_item_modifier(func, stack, &loot, Some(&tables), &enchantments, &mut rng);
    out.count = out.count.min(i32::from(out.item.max_stack_size()));
    Ok(out)
}
