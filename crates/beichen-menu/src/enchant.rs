//! `EnchantmentMenu` / `AnvilMenu` / `GrindstoneMenu` result computation,
//! ported from `net.minecraft.world.inventory.*` + `EnchantmentHelper` (26.1).
//!
//! - RNG is `mc_random::LegacyRandomSource`.
//! - `enchantment_costs` — `EnchantmentMenu.slotsChanged` cost + clue
//!   computation (`EnchantmentHelper.getEnchantmentCost`).
//! - `apply_enchantment` — `EnchantmentMenu.clickMenuButton`
//!   `EnchantmentHelper.selectEnchantment`.
//! - `anvil_result` — `AnvilMenu.createResult`.
//! - `grindstone_result` — `GrindstoneMenu.createResult`
//!   (merge two same-item stacks: durability sum + 5% max bonus; otherwise
//!   disenchant: strip non-curse enchants).

use mc_data::item::Item;
use mc_nbt::Tag;
use mc_protocol::item::{DataComponent, ItemStack};
use mc_random::LegacyRandomSource;

use crate::{
    damage, enchant, enchantable, enchantments_for_crafting, empty_stack, is_damageable,
    max_damage, max_stack_size, patched, repair_cost, stacks_match,
};
use beichen_world::World;
// Enchanting table
// ---------------------------------------------------------------------------

/// Bookshelf count around `pos` (`EnchantingTableBlock.isValidBookShelf`):
/// a power provider at `offset` AND a power transmitter at `(offset.x/2, offset.y, offset.z/2)`.
pub fn bookshelves(world: &World, pos: mc_data::math::BlockPos) -> i32 {
    let mut count = 0;
    for (ox, oy, oz) in crate::bookshelf_offsets() {
        let shelf = mc_data::math::BlockPos { x: pos.x + ox, y: pos.y + oy, z: pos.z + oz };
        let mid = mc_data::math::BlockPos {
            x: pos.x + ox / 2,
            y: pos.y + oy,
            z: pos.z + oz / 2,
        };
        if mc_data::tags::block_contains("enchantment_power_provider", world.block_state(shelf).block().0)
            && mc_data::tags::block_contains("enchantment_power_transmitter", world.block_state(mid).block().0)
        {
            count += 1;
        }
    }
    count
}

/// `EnchantmentHelper.getEnchantmentCost` for one button.
fn enchantment_cost_at(random: &mut LegacyRandomSource, slot: i32, bookcases: i32, item: &ItemStack) -> i32 {
    if enchantable(item).is_none() {
        return 0;
    }
    let bookcases = bookcases.min(15);
    let selected = random.next_int_bound(8) + 1 + (bookcases >> 1) + random.next_int_bound(bookcases + 1);
    if slot == 0 {
        (selected / 3).max(1)
    } else if slot == 1 {
        selected * 2 / 3 + 1
    } else {
        selected.max(bookcases * 2)
    }
}

/// The `#minecraft:in_enchanting_table` enchantments in tag order, as
/// `(synced id, name)` — the stream `EnchantmentMenu.getEnchantmentList`
/// hands to `selectEnchantment`. The tag
/// table (`mc_data::tags`, the extractor's network order) is the same data
/// vanilla binds, so the weighted pick walks the same list.
fn in_enchanting_table(reg: &mc_rules::enchant::Enchantments) -> Vec<(i32, String)> {
    let Some(ids) = mc_data::tags::get("minecraft:enchantment", "in_enchanting_table") else {
        return Vec::new();
    };
    ids.iter()
        .filter_map(|id| reg.name_of(*id).map(|name| (*id, name.to_string())))
        .collect()
}

/// `EnchantmentMenu.slotsChanged` — costs + clue enchantment per button.
/// Returns `[cost0,cost1,cost2]` and `[(enchSyncedId, level); 3]` clues.
/// (`random.setSeed(seed)` once, then
/// sequential `getEnchantmentCost`; clues use `getEnchantmentList` which
/// reseeds with `seed + slot`.)
pub fn enchantment_costs(
    reg: &mc_rules::enchant::Enchantments,
    item: &ItemStack,
    shelves: i32,
    seed: i32,
) -> ([i32; 3], [(i32, i32); 3]) {
    // `EnchantmentMenu.slotsChanged` opens with `!itemStack.isEmpty() &&
    // itemStack.isEnchantable()`
    // every other
    // input zeroes the three costs and clears the clues. `isEnchantable` is
    // `has(ENCHANTABLE) && get(ENCHANTMENTS).isEmpty()`
    // `get`, so a patch that REMOVED the
    // component (`/give …!minecraft:enchantments`) makes the item
    // unenchantable too, which `is_enchantable` cannot tell from "absent,
    // default applies".
    let enchantments_removed = mc_protocol::item::component_id("minecraft:enchantments")
        .is_some_and(|id| item.patch.removed().contains(&id));
    if item.is_empty() || enchantments_removed || !crate::is_enchantable(item) {
        return ([0; 3], [(-1, -1); 3]);
    }
    let mut random = LegacyRandomSource::new(seed as i64);
    let mut costs = [0i32; 3];
    let mut clues = [(-1i32, -1i32); 3];
    for i in 0..3 {
        costs[i] = enchantment_cost_at(&mut random, i as i32, shelves, item);
        if costs[i] < i as i32 + 1 {
            costs[i] = 0;
        }
    }
    for i in 0..3 {
        if costs[i] <= 0 {
            continue;
        }
        // `EnchantmentMenu.slotsChanged`: the clue is `getEnchantmentList(slot)` (the offers the button
        // applies, book removal included), then `list.get(random.nextInt(size))` from the same source.
        let (list, mut r) = offer_list(reg, item, costs[i], seed, i as i32);
        if !list.is_empty() {
            let pick = r.next_int_bound(list.len() as i32) as usize;
            clues[i] = list[pick.min(list.len() - 1)];
        }
    }
    (costs, clues)
}

/// `EnchantmentMenu.getEnchantmentList`
/// `EnchantmentHelper.selectEnchantment`
///  over
/// the `#minecraft:in_enchanting_table`
///  stream, in tag order — the
/// shared core in
/// [`mc_rules::enchant::select_enchantment`], which also owns the
/// `getAvailableEnchantmentResults` applicability filter.
/// Returns `Vec<(synced_ench_id, level)>`.
pub fn select_enchantments(
    reg: &mc_rules::enchant::Enchantments,
    random: &mut LegacyRandomSource,
    item: &ItemStack,
    cost: i32,
) -> Vec<(i32, i32)> {
    let names: Vec<String> = in_enchanting_table(reg).into_iter().map(|(_, name)| name).collect();
    mc_rules::enchant::select_enchantment(
        reg,
        random,
        enchantable(item),
        item.item,
        item.item.name() == "minecraft:book",
        cost,
        &names,
    )
    .into_iter()
    .filter_map(|(name, level)| reg.id_of(&name).map(|id| (id, level)))
    .collect()
}

/// `EnchantmentMenu.getEnchantmentList`
/// the enchantments the seed selects for one button press, before the item
/// is touched. Exposed so the host can fire `EnchantItemEvent` with
/// `event.getEnchantsToAdd()`.
pub fn selected_enchantments(
    reg: &mc_rules::enchant::Enchantments,
    item: &ItemStack,
    cost: i32,
    seed: i32,
    button: i32,
) -> Vec<(i32, i32)> {
    offer_list(reg, item, cost, seed, button).0
}

/// `EnchantmentMenu.getEnchantmentList`: reseeded with `seed + slot`,
/// `selectEnchantment` over the table's enchantments, and a book keeps one of its offers
/// (`list.remove(random.nextInt(list.size()))` when there is more than one). Returns the offers and the
/// random source as the menu leaves it, so the clue pick continues from the same state.
fn offer_list(
    reg: &mc_rules::enchant::Enchantments,
    item: &ItemStack,
    cost: i32,
    seed: i32,
    slot: i32,
) -> (Vec<(i32, i32)>, LegacyRandomSource) {
    let mut random = LegacyRandomSource::new(seed.wrapping_add(slot) as i64);
    let mut list = select_enchantments(reg, &mut random, item, cost);
    if item.item.name() == "minecraft:book" && list.len() > 1 {
        let drop_i = random.next_int_bound(list.len() as i32) as usize;
        list.remove(drop_i.min(list.len() - 1));
    }
    (list, random)
}

/// Registry name of a synced enchantment id — for
/// `EnchantItemEvent.getEnchantsToAdd` keys
/// (`ItemEnchantments.STREAM_CODEC`'s id space).
pub fn enchantment_name(id: i32) -> Option<String> {
    mc_rules::enchant::active_registry().name_of(id).map(str::to_string)
}

/// `EnchantmentMenu.clickMenuButton` enchant application:
/// enchant `item` with an explicit `list` (`event.getEnchantsToAdd` after
/// `EnchantItemEvent`; book → enchanted_book). Returns the enchanted stack.
pub fn apply_enchantments(item: &ItemStack, list: &[(i32, i32)]) -> Option<ItemStack> {
    if list.is_empty() {
        return None;
    }
    let is_book = item.item.name() == "minecraft:book";
    let mut out = item.clone();
    if is_book {
        out.item = Item::from_name("minecraft:enchanted_book")?;
        // `transmuteCopy` — components carry over; move `enchantments` →
        // `stored_enchantments` handled by `enchant()` per-item routing.
    }
    for &(sid, lvl) in list {
        enchant(&mut out, sid, lvl);
    }
    Some(out)
}

/// `EnchantmentMenu.clickMenuButton` enchant application:
/// enchant `item` at `button` with `cost` (the data-slot value), shelves and
/// seed from menu data. Returns the enchanted stack (book → enchanted_book).
pub fn apply_enchantment(
    reg: &mc_rules::enchant::Enchantments,
    item: &ItemStack,
    cost: i32,
    seed: i32,
    button: i32,
) -> Option<ItemStack> {
    let list = selected_enchantments(reg, item, cost, seed, button);
    apply_enchantments(item, &list)
}

// ---------------------------------------------------------------------------
// Anvil — `AnvilMenu.createResult`
// ---------------------------------------------------------------------------

/// Result of the anvil computation.
pub struct AnvilResult {
    pub stack: ItemStack,
    /// `cost` data slot (XP levels).
    pub cost: i32,
    /// `repairItemCountCost` — number of repair materials consumed on take.
    pub repair_item_count_cost: i32,
    /// `onlyRenaming` — whether the operation is rename-only.
    pub only_renaming: bool,
}

/// `AnvilMenu.calculateIncreasedRepairCost`.
pub fn increased_repair_cost(base: i32) -> i32 {
    ((base as i64 * 2 + 1).min(i32::MAX as i64)) as i32
}

/// `ItemStack.getHoverName`: `getCustomName()` — `CUSTOM_NAME`, else a non-blank
/// written-book title — else `getItemName()` = `Item.getName(stack)`. The potion
/// classes override `Item.getName` with their potion name; every other item reads
/// `ITEM_NAME`, else its translated description (`Component.translatable(descriptionId)`).
fn hover_name(stack: &ItemStack) -> String {
    use mc_protocol::text::TextContent;
    if let Some(DataComponent::Component(t)) = crate::patched_id(stack, mc_data::components::CUSTOM_NAME) {
        if let TextContent::Text(s) = &t.content {
            if !s.is_empty() {
                return s.clone();
            }
        }
    }
    if let Some(DataComponent::WrittenBookContent(book)) = crate::patched_id(stack, mc_data::components::WRITTEN_BOOK_CONTENT) {
        if !book.title.raw.chars().all(char::is_whitespace) {
            return book.title.raw.clone();
        }
    }
    if let Some(name) = crate::brewing::potion_item_name(stack) {
        return name;
    }
    if let Some(DataComponent::Component(t)) = crate::patched_id(stack, mc_data::components::ITEM_NAME) {
        // `ITEM_NAME` as plain text when it is a literal component (styled names fall back below).
        if let TextContent::Text(s) = &t.content {
            if !s.is_empty() {
                return s.clone();
            }
        }
    }
    translated_item_name(&stack.item)
}

/// `Item.getDescriptionId()` (`block.` for a block item, else `item.`, plus the registry id) formatted through the
/// `en_us` table, the default `Language` the dedicated server formats with (`Language.loadDefault`): the text `Component.getString` gives for the untranslated-argument key.
fn translated_item_name(item: &mc_data::item::Item) -> String {
    let name = item.name();
    let path = name.replacen(':', ".", 1);
    let key = if mc_data::block::Block::from_name(name).is_some() {
        format!("block.{path}")
    } else {
        format!("item.{path}")
    };
    mc_data::lang::en_us(&key).map(str::to_string).unwrap_or(key)
}

/// `AnvilMenu.createResult` — merge `right` into `left` (repair materials,
/// same-item durability merge, enchantment merge from `enchantments` /
/// `stored_enchantments`), rename, cost + repair-cost computation.
/// `creative` maps to `player.hasInfiniteMaterials()` for the 40-cap.
use std::sync::atomic::{AtomicBool, Ordering};

static ENCHANTMENT_CLAMP_LEVELS: AtomicBool = AtomicBool::new(true);

/// Configure whether anvil combines clamp enchantment levels to vanilla `max_level`
/// (Purpur `settings.enchantment.clamp-levels`, default `true`).
pub fn set_enchantment_clamp_levels(clamp: bool) {
    ENCHANTMENT_CLAMP_LEVELS.store(clamp, Ordering::Relaxed);
}

/// Current Purpur `settings.enchantment.clamp-levels` flag.
pub fn enchantment_clamp_levels() -> bool {
    ENCHANTMENT_CLAMP_LEVELS.load(Ordering::Relaxed)
}

pub fn anvil_result(
    reg: &mc_rules::enchant::Enchantments,
    left: &ItemStack,
    right: &ItemStack,
    item_name: &str,
    creative: bool,
) -> Option<AnvilResult> {
    // `EnchantmentHelper.canStoreEnchantments(input)` = `has(getComponentType)`
    // ( +:80-83): enchanted books keep their map
    // under `stored_enchantments`, every other item under `enchantments`
    // and `COMMON_ITEM_COMPONENTS` ships `enchantments` EMPTY on every item
    // so for non-books the component is only
    // absent when a `/give` patch explicitly removed it (`!enchantments`).
    // That is what lets vanilla rename dirt: the gate admits the input and
    // the enchantment-support check does the rejecting for book-less merges.
    let can_store = if left.item.name() == "minecraft:enchanted_book" {
        crate::has_component_id(left, mc_data::components::STORED_ENCHANTMENTS)
    } else {
        mc_protocol::item::component_id("minecraft:enchantments")
            .map(|id| {
                left.patch.added().iter().any(|(i, _)| *i == id)
                    || !left.patch.removed().contains(&id)
            })
            .unwrap_or(true)
    };
    if left.is_empty() || !can_store {
        return None;
    }
    let mut result = left.clone();
    let mut price: i64 = 0;
    let mut naming_cost: i64 = 0;
    let mut tax: i64 = repair_cost(left) as i64 + repair_cost(right) as i64;
    let mut repair_item_count_cost = 0;
    let mut only_renaming = false;

    // Enchantment map builder — `ItemEnchantments.Mutable` over
    // `enchantments_for_crafting(left)` (stored for books else enchantments).
    let mut ench: Vec<(i32, i32)> = enchantments_for_crafting(left);

    if !right.is_empty() {
        let using_book = crate::has_component_id(right, mc_data::components::STORED_ENCHANTMENTS);
        // `input.isValidRepairItem(addition)` — `repairable` items tag check.
        let is_repair = crate::defaults::repairable_items(left.item)
            .iter()
            .any(|r| crate::defaults::ref_accepts_item(r, right.item));
        if is_damageable(&result) && is_repair {
            let mut repair_amount = damage(&result).min(max_damage(&result) / 4);
            if repair_amount <= 0 {
                return Some(AnvilResult { stack: empty_stack(), cost: 0, repair_item_count_cost: 0, only_renaming: false });
            }
            let mut count = 0;
            while repair_amount > 0 && count < right.count {
                let new_damage = damage(&result) - repair_amount;
                set_damage(&mut result, new_damage);
                price += 1;
                count += 1;
                repair_amount = damage(&result).min(max_damage(&result) / 4);
            }
            repair_item_count_cost = count;
        } else {
            if !using_book && (left.item != right.item || !is_damageable(&result)) {
                return Some(AnvilResult { stack: empty_stack(), cost: 0, repair_item_count_cost: 0, only_renaming: false });
            }
            if is_damageable(&result) && !using_book {
                // Same-item durability merge: remaining1 + remaining2 + 12%.
                let r1 = max_damage(left) - damage(left);
                let r2 = max_damage(right) - damage(right);
                let additional = r2 + max_damage(&result) * 12 / 100;
                let remaining = r1 + additional;
                let mut result_damage = max_damage(&result) - remaining;
                if result_damage < 0 {
                    result_damage = 0;
                }
                if result_damage < damage(&result) {
                    set_damage(&mut result, result_damage);
                    price += 2;
                }
            }
            // Enchantment merge — `getEnchantmentsForCrafting(addition)`.
            let additional = enchantments_for_crafting(right);
            let mut any_compatible = false;
            let mut any_incompatible = false;
            for (sid, level_new) in additional {
                let name = reg.name_of(sid).unwrap_or("");
                let def = reg.get(name);
                let current = ench.iter().find(|(id, _)| *id == sid).map(|(_, l)| *l).unwrap_or(0);
                let mut level = if current == level_new { level_new + 1 } else { level_new.max(current) };
                // `enchantment.canEnchant(input)` — the shared
                // `is_supported_item`
                // the same
                // predicate the table and the loot functions use.
                let mut compatible = def.map(|d| d.is_supported_item(left.item)).unwrap_or(true);
                if creative || left.item.name() == "minecraft:enchanted_book" {
                    compatible = true;
                }
                for (other_sid, _) in ench.iter().filter(|(id, _)| *id != sid) {
                    let other_name = synced_enchantment_name(*other_sid).unwrap_or("");
                    if !reg.compatible(name, other_name) {
                        compatible = false;
                        price += 1;
                    }
                }
                if !compatible {
                    any_incompatible = true;
                } else {
                    any_compatible = true;
                    if let Some(d) = def {
                        if enchantment_clamp_levels() && level > d.max_level {
                            level = d.max_level;
                        }
                    }
                    upsert_ench(&mut ench, sid, level);
                    let mut fee = def.map(|d| d.anvil_cost).unwrap_or(1);
                    if using_book {
                        fee = (fee / 2).max(1);
                    }
                    price += fee as i64 * level as i64;
                    if left.count > 1 {
                        price = 40;
                    }
                }
            }
            if any_incompatible && !any_compatible {
                return Some(AnvilResult { stack: empty_stack(), cost: 0, repair_item_count_cost: 0, only_renaming: false });
            }
        }
    }

    // Rename (`itemName` blank → strip custom_name).
    if !item_name.trim().is_empty() {
        if item_name != hover_name(left) {
            naming_cost = 1;
            price += naming_cost;
            result.patch.set(mc_data::components::CUSTOM_NAME,
                DataComponent::Component(Box::new(mc_protocol::text::Text::literal(item_name))),
            );
        }
    } else if crate::has_component_id(left, mc_data::components::CUSTOM_NAME) {
        naming_cost = 1;
        price += naming_cost;
        result.patch.clear(mc_data::components::CUSTOM_NAME);
    }

    let final_price = if price <= 0 { 0 } else { (tax + price).clamp(0, i32::MAX as i64) as i32 };
    let mut cost = final_price;
    if price <= 0 {
        result = empty_stack();
    }
    if naming_cost == price && naming_cost > 0 {
        if cost >= 40 {
            cost = 39;
        }
        only_renaming = true;
    }
    if cost >= 40 && !creative {
        result = empty_stack();
    }
    if !result.is_empty() {
        let mut base_cost = repair_cost(&result).max(repair_cost(right));
        if naming_cost != price || naming_cost == 0 {
            base_cost = increased_repair_cost(base_cost);
        }
        if base_cost == 0 {
            result.patch.clear(mc_data::components::REPAIR_COST);
        } else {
            result.patch.set(mc_data::components::REPAIR_COST, DataComponent::Int(base_cost));
        }
        write_ench_map(&mut result, &ench);
    }
    let _ = &mut tax;
    Some(AnvilResult { stack: result, cost, repair_item_count_cost, only_renaming })
}

// ---------------------------------------------------------------------------
// Grindstone — `GrindstoneMenu.computeResult`
// ---------------------------------------------------------------------------

/// `GrindstoneMenu.computeResult`: neither input → empty; a count above 1 on either side → empty; one
/// input → its non-curse enchantments removed when it carries any (`hasAnyEnchantments`); two inputs →
/// `mergeItems`.
pub fn grindstone_result(top: &ItemStack, bottom: &ItemStack) -> Option<ItemStack> {
    if top.is_empty() && bottom.is_empty() {
        return None;
    }
    if top.count > 1 || bottom.count > 1 {
        return None;
    }
    if top.is_empty() || bottom.is_empty() {
        let single = if top.is_empty() { bottom } else { top };
        if !has_any_enchantments(single) {
            return None;
        }
        return Some(remove_non_curses(single.clone()));
    }
    merge_items(top, bottom)
}

/// `GrindstoneMenu.mergeItems`: the same item only; durability is summed
/// with 5% of the max; a non-damageable pair stacks to 2 when it is stackable and `ItemStack.matches`.
fn merge_items(input: &ItemStack, additional: &ItemStack) -> Option<ItemStack> {
    if input.item != additional.item {
        return None;
    }
    let durability = max_damage(input).max(max_damage(additional));
    let remaining1 = max_damage(input) - damage(input);
    let remaining2 = max_damage(additional) - damage(additional);
    let remaining = remaining1 + remaining2 + durability * 5 / 100;
    let mut count = 1;
    if !is_damageable(input) {
        if max_stack_size(input) < 2 || !stacks_match(input, additional) {
            return None;
        }
        count = 2;
    }
    let mut new_item = input.clone();
    new_item.count = count;
    if is_damageable(&new_item) {
        new_item.patch.set(mc_data::components::MAX_DAMAGE, DataComponent::Int(durability));
        set_damage(&mut new_item, (durability - remaining).max(0));
    }
    merge_enchants_from(&mut new_item, additional);
    Some(remove_non_curses(new_item))
}

/// `GrindstoneMenu.mergeEnchantsFrom`: every enchantment of the second input is upgraded onto the target
/// (`ItemEnchantments.Mutable.upgrade`: the higher level, capped at 255), except a curse the target already has.
fn merge_enchants_from(target: &mut ItemStack, source: &ItemStack) {
    let mut map = enchantments_for_crafting(target);
    for (id, level) in enchantments_for_crafting(source) {
        let current = map.iter().find(|(i, _)| *i == id).map(|(_, l)| *l).unwrap_or(0);
        if is_curse(id) && current != 0 {
            continue;
        }
        upsert_ench(&mut map, id, current.max(level.min(255)));
    }
    write_ench_map(target, &map);
}

/// `GrindstoneMenu.removeNonCursesFrom`: keep only the curses, turn an emptied enchanted book back into a
/// book, and set the repair cost to `AnvilMenu.calculateIncreasedRepairCost` applied once per kept enchantment.
fn remove_non_curses(mut item: ItemStack) -> ItemStack {
    let kept: Vec<(i32, i32)> = enchantments_for_crafting(&item).into_iter().filter(|(id, _)| is_curse(*id)).collect();
    write_ench_map(&mut item, &kept);
    if item.item.name() == "minecraft:enchanted_book" && kept.is_empty() {
        item.item = Item::from_name("minecraft:book").expect("minecraft:book is an item");
    }
    let mut repair_cost = 0;
    for _ in 0..kept.len() {
        repair_cost = increased_repair_cost(repair_cost);
    }
    if repair_cost == 0 {
        item.patch.clear(mc_data::components::REPAIR_COST);
    } else {
        item.patch.set(mc_data::components::REPAIR_COST, DataComponent::Int(repair_cost));
    }
    item
}

/// `EnchantmentHelper.hasAnyEnchantments`: either enchantment component is non-empty.
pub(crate) fn has_any_enchantments(stack: &ItemStack) -> bool {
    ["enchantments", "stored_enchantments"].iter().any(|key| match patched(stack, key) {
        Some(DataComponent::Enchantments(list)) => !list.is_empty(),
        _ => false,
    })
}

/// `GrindstoneMenu.getExperienceFromItem`: the
/// sum of `Enchantment.getMinCost(level)` over the non-curse enchantments,
/// NOT the sum of the levels — min cost is `base + perLevelAboveFirst*(lvl-1)`,
/// so a Sharpness V contributes 1 + 4 = 5, not 5 by coincidence, and an
/// Efficiency III contributes 1 + 2*10 = 21 rather than 3.
pub fn grindstone_xp(enchantments: &mc_rules::enchant::Enchantments, stack: &ItemStack) -> i32 {
    enchantments_for_crafting(stack)
        .into_iter()
        .filter(|(id, _)| !is_curse(*id))
        .filter_map(|(id, lvl)| {
            let name = synced_enchantment_name(id)?;
            enchantments.get(name).map(|def| def.min_cost(lvl))
        })
        .sum()
}

/// `GrindstoneMenu.getExperienceAmount`: sum the
/// two inputs' amounts, then `ceil(amount / 2) + randInt(ceil(amount / 2))`.
/// Zero stays zero (no half-award for an empty pair).
pub fn grindstone_experience_amount(
    enchantments: &mc_rules::enchant::Enchantments,
    top: &ItemStack,
    bottom: &ItemStack,
    rand: &mut dyn FnMut(i32) -> i32,
) -> i32 {
    let amount = grindstone_xp(enchantments, top) + grindstone_xp(enchantments, bottom);
    if amount > 0 {
        let half = (amount as f64 / 2.0).ceil() as i32;
        half + rand(half)
    } else {
        0
    }
}

/// `EnchantmentTags.CURSE` membership of a synced enchantment id
/// (`#minecraft:curse`; and
/// `GrindstoneMenu.createResult` keep only these). The tag's element ids are
/// the synced registry ids, so membership is one lookup.
pub(crate) fn is_curse(entry_id: i32) -> bool {
    entry_id >= 0 && mc_data::tags::contains("minecraft:enchantment", "curse", entry_id as u16)
}

/// Synced-registry name for a plain `minecraft:enchantment` registry id (the
/// value `ItemEnchantments.STREAM_CODEC` writes via `holderRegistry`).
fn synced_enchantment_name(entry_id: i32) -> Option<&'static str> {
    mc_rules::enchant::active_registry().name_of(entry_id)
}

fn upsert_ench(map: &mut Vec<(i32, i32)>, id: i32, level: i32) {
    match map.iter_mut().find(|(i, _)| *i == id) {
        Some((_, l)) => *l = level,
        None => map.push((id, level)),
    }
}

/// Write the enchantment map back: `stored_enchantments` for
/// `enchanted_book`, `enchantments` otherwise. When empty, clear the patch
/// override so the item reverts to its prototype default (`{}`) without
/// recording a `!enchantments` removal marker.
fn write_ench_map(stack: &mut ItemStack, map: &[(i32, i32)]) {
    let comp = if stack.item.name() == "minecraft:enchanted_book" {
        mc_data::components::STORED_ENCHANTMENTS
    } else {
        mc_data::components::ENCHANTMENTS
    };
    if map.is_empty() {
        stack.patch.clear(comp);
    } else {
        stack.patch.set(comp, DataComponent::Enchantments(map.to_vec()));
    }
}

fn set_damage(stack: &mut ItemStack, v: i32) {
    stack.patch.set(mc_data::components::DAMAGE, DataComponent::Int(v.max(0)));
}

/// Whether a smithing template item is acceptable in the template slot —
/// routed through the smithing recipe property sets.
pub fn is_template(stack: &ItemStack) -> bool {
    crate::recipes::smithing_property_test(stack, crate::recipes::SmithingProp::Template)
}

/// `Tag` helper — read a compound tag's int.
#[allow(dead_code)]
fn tag_int(t: &Tag) -> Option<i32> {
    t.as_f64().map(|v| v as i32)
}

#[cfg(test)]
mod anvil_diff_tests {
    use super::*;
    use mc_protocol::item::{DataComponent, DataComponentPatch};

    fn item(name: &str) -> ItemStack {
        ItemStack { item: mc_data::item::Item::from_name(name).expect(name), count: 1, patch: DataComponentPatch::default() }
    }

    /// `anvil_diff` scenario `sword_sharp5_book`: a diamond sword plus an
    /// `enchanted_book[stored_enchantments={sharpness:5}]`. Vanilla's row is
    /// `enchantments=[{id:33, level:5}]`, `repair_cost=1`, `cost=5`.
    #[test]
    fn sword_with_a_sharpness_five_book() {
        let reg = mc_rules::enchant::registry();
        let sharp = reg.id_of("minecraft:sharpness").expect("sharpness is registered");
        assert_eq!(sharp, 33, "Enchantment.STREAM_CODEC id of sharpness is 33");

        let left = item("minecraft:diamond_sword");
        let mut right = item("minecraft:enchanted_book");
        right
            .patch
            .set_named("stored_enchantments", DataComponent::Enchantments(vec![(sharp, 5)]));

        let out = anvil_result(reg, &left, &right, "", false).expect("anvil accepts the pair");
        let ench = match out.stack.patch.get_named("enchantments") {
            Some(DataComponent::Enchantments(l)) => l.clone(),
            other => panic!("no enchantments component: {other:?}"),
        };
        assert_eq!(ench, vec![(33, 5)]);
        assert_eq!(out.cost, 5);
        // `AnvilMenu` bumps `repair_cost` for a non-rename operation
        // (`calculateIncreasedRepairCost`): max(0,0)+1 -> 1.
        assert_eq!(
            out.stack.patch.get_named("repair_cost"),
            Some(&DataComponent::Int(1)),
            "repair_cost"
        );
    }

    /// `AnvilMenu.createResult`: an unnamed item's hover name is its translated name, so naming a diamond
    /// sword "Diamond Sword" is no rename. A name that differs from it is one (cost 1, custom name set).
    #[test]
    fn renaming_to_the_translated_name_of_an_unnamed_item_is_no_rename() {
        let reg = mc_rules::enchant::registry();
        let left = item("minecraft:diamond_sword");
        let same = anvil_result(reg, &left, &empty_stack(), "Diamond Sword", false).expect("anvil accepts the item");
        assert_eq!(same.cost, 0, "the name is the hover name, so no naming cost");
        assert!(same.stack.patch.get_named("custom_name").is_none());

        let other = anvil_result(reg, &left, &empty_stack(), "diamond sword", false).expect("anvil accepts the item");
        assert_eq!(other.cost, 1, "a different spelling is a rename");
        assert!(other.stack.patch.get_named("custom_name").is_some());
    }

    /// `ItemStack.getHoverName`: a book's written title and a block item's `block.` description are the hover names.
    #[test]
    fn hover_name_reads_title_then_translated_description() {
        let mut book = item("minecraft:writable_book");
        assert_eq!(hover_name(&book), "Book and Quill");
        book.patch.set_named("custom_name", DataComponent::Component(Box::new(mc_protocol::text::Text::literal("Gift"))));
        assert_eq!(hover_name(&book), "Gift");
        assert_eq!(hover_name(&item("minecraft:stone")), "Stone");
        // `PotionItem.getName` names a potion by its `Potion.name()`, not by `ITEM_NAME`.
        let mut potion = item("minecraft:potion");
        potion.patch.set_named(
            "potion_contents",
            DataComponent::PotionContents(mc_protocol::item::PotionContents {
                potion: mc_data::registry::protocol_id("minecraft:potion", "minecraft:long_swiftness"),
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            }),
        );
        assert_eq!(hover_name(&potion), "Potion of Swiftness");
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;
    use mc_protocol::item::DataComponentPatch;

    fn item(name: &str) -> ItemStack {
        ItemStack {
            item: mc_data::item::Item::from_name(name).expect(name),
            count: 1,
            patch: DataComponentPatch::default(),
        }
    }

    /// `ItemStack.isEnchantable`: the component is
    /// present AND the `enchantments` map is empty. `slotsChanged`
    ///  zeroes the three costs and clears the
    /// clues for anything else, so an item that already carries enchantments
    /// can never be offered another one (row 25: the wooden spear that ended
    /// with Lunge I + Smite I + Knockback I).
    #[test]
    fn an_enchanted_item_gets_no_offers() {
        let reg = mc_rules::enchant::registry();
        let mut sword = item("minecraft:diamond_sword");
        enchant(&mut sword, reg.id_of("minecraft:sharpness").expect("sharpness"), 1);

        let (costs, clues) = enchantment_costs(reg, &sword, 15, 42);
        assert_eq!(costs, [0, 0, 0], "an already-enchanted item offers nothing");
        assert_eq!(clues, [(-1, -1); 3], "and no clue enchantment");

        // The same item without enchantments does offer (15 shelves -> 30+).
        let (costs, _) = enchantment_costs(reg, &item("minecraft:diamond_sword"), 15, 42);
        assert!(costs[2] >= 30, "an enchantable sword offers, got {costs:?}");
    }

    /// A plain `book` is enchantable (`enchantable: 1`) and still gets offers
    /// after the first enchant would have been applied to it: the book is
    /// transmuted to `enchanted_book`, which is NOT enchantable.
    #[test]
    fn a_book_is_enchantable_once() {
        let reg = mc_rules::enchant::registry();
        let book = item("minecraft:book");
        assert!(crate::is_enchantable(&book));
        let (costs, _) = enchantment_costs(reg, &book, 15, 7);
        assert!(costs.iter().any(|c| *c > 0), "a book shows offers, got {costs:?}");

        let out = select_enchantments(reg, &mut LegacyRandomSource::new(7), &book, costs[2])
            .first()
            .copied();
        assert!(out.is_some(), "the book's offer selects an enchantment");
        let enchanted = apply_enchantments(&book, &[out.unwrap()]).expect("book -> enchanted_book");
        assert_eq!(enchanted.item.name(), "minecraft:enchanted_book");
        assert!(!crate::is_enchantable(&enchanted), "an enchanted book is not enchantable");
        assert_eq!(enchantment_costs(reg, &enchanted, 15, 7).0, [0, 0, 0]);
    }

    /// `getAvailableEnchantmentResults` filters on `Enchantment.isPrimaryItem`
    /// every enchantment the table selects
    /// is primary for the item, over many seeds and costs — the class behind
    /// row 25's golden boots with Sharpness IV.
    #[test]
    fn table_offers_only_primary_enchantments() {
        let reg = mc_rules::enchant::registry();
        for item_name in [
            "minecraft:diamond_sword",
            "minecraft:golden_boots",
            "minecraft:wooden_spear",
            "minecraft:bow",
            "minecraft:fishing_rod",
            "minecraft:diamond_helmet",
        ] {
            let stack = item(item_name);
            let mut offered = 0;
            for seed in 0..200i64 {
                for cost in [8, 16, 24, 32, 40] {
                    for (id, level) in
                        select_enchantments(reg, &mut LegacyRandomSource::new(seed), &stack, cost)
                    {
                        let name = reg.name_of(id).expect("selected id is a registry entry");
                        let def = reg.get(name).expect("definition");
                        assert!(
                            def.is_primary_item(stack.item),
                            "seed {seed} cost {cost}: {item_name} was offered {name} {level}, but primary_items {:?} does not accept it",
                            def.primary_items
                        );
                        offered += 1;
                    }
                }
            }
            assert!(offered > 0, "{item_name} produced offers");
        }
    }

    /// The two pairs the bug sheet reports, through the table's own selector:
    /// lunge (a spear enchantment) never appears on a sword, and sharpness
    /// never appears on boots.
    #[test]
    fn lunge_and_sharpness_stay_in_their_item_classes() {
        let reg = mc_rules::enchant::registry();
        let lunge = reg.id_of("minecraft:lunge").expect("lunge");
        let sharp = reg.id_of("minecraft:sharpness").expect("sharpness");
        let mut sword_offers = 0;
        let mut boots_offers = 0;
        for seed in 0..500i64 {
            let sword = item("minecraft:diamond_sword");
            for (id, level) in
                select_enchantments(reg, &mut LegacyRandomSource::new(seed), &sword, 30)
            {
                assert_ne!(id, lunge, "seed {seed}: lunge {level} on a diamond sword");
                sword_offers += 1;
            }
            let boots = item("minecraft:golden_boots");
            for (id, level) in
                select_enchantments(reg, &mut LegacyRandomSource::new(seed), &boots, 30)
            {
                assert_ne!(id, sharp, "seed {seed}: sharpness {level} on golden boots");
                boots_offers += 1;
            }
        }
        assert!(sword_offers > 0 && boots_offers > 0, "both sweeps produced offers");
    }

    /// The preview clue of every priced button is one of the enchantments that
    /// button applies: `slotsChanged` picks the clue from `getEnchantmentList`
    /// and `clickMenuButton` applies that same list, so the two may never
    /// diverge (a preview naming an enchantment the click does not grant).
    /// Sweeps low shelf counts too, where the level-1 button's cost is tiny.
    #[test]
    fn every_clue_is_among_the_enchantments_its_button_applies() {
        let reg = mc_rules::enchant::registry();
        let mut checked = 0usize;
        for item_name in [
            "minecraft:diamond_pickaxe",
            "minecraft:book",
            "minecraft:diamond_sword",
            "minecraft:bow",
        ] {
            let stack = item(item_name);
            for seed in 0..120i32 {
                for shelves in [0, 1, 5, 15] {
                    let (costs, clues) = enchantment_costs(reg, &stack, shelves, seed);
                    for button in 0..3 {
                        if costs[button] <= 0 || clues[button].0 < 0 {
                            continue;
                        }
                        let applied =
                            selected_enchantments(reg, &stack, costs[button], seed, button as i32);
                        assert!(
                            applied.contains(&clues[button]),
                            "{item_name} seed {seed} shelves {shelves} button {button}: clue {:?} not in applied {applied:?}",
                            clues[button]
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 100, "the sweep must actually price clues, got {checked}");
    }

    /// Regression: disenchanting an item in a grindstone must clear the `enchantments`
    /// patch override back to the prototype default (`{}`) rather than recording
    /// `!minecraft:enchantments`, so the item can be re-enchanted in an enchanting table
    /// and reused in an anvil.
    #[test]
    fn grindstone_disenchanted_item_can_be_re_enchanted_and_used_in_anvil() {
        let reg = mc_rules::enchant::registry();
        let sharp = reg.id_of("minecraft:sharpness").expect("sharpness");
        let mut sword = item("minecraft:diamond_sword");
        enchant(&mut sword, sharp, 1);

        let disenchanted = grindstone_result(&sword, &empty_stack()).expect("grindstone accepts enchanted sword");
        assert!(
            disenchanted.patch.removed().is_empty(),
            "disenchanting must not add `!enchantments`: {:?}",
            disenchanted.patch
        );
        assert!(crate::is_enchantable(&disenchanted));
        let (costs, clues) = enchantment_costs(reg, &disenchanted, 15, 42);
        assert!(costs.iter().all(|&c| c > 0), "re-enchanting must show offers, got {costs:?}");
        assert!(clues.iter().all(|&(id, lvl)| id >= 0 && lvl > 0), "clues must be populated, got {clues:?}");

        let renamed = anvil_result(reg, &disenchanted, &empty_stack(), "Blade", false)
            .expect("anvil accepts disenchanted sword");
        assert_eq!(renamed.cost, 1);
        assert!(!renamed.stack.is_empty());
    }

    /// Regression: merging two damaged unenchanted tools in a grindstone must not add
    /// `!minecraft:enchantments` to the result.
    #[test]
    fn grindstone_merged_unenchanted_tools_stay_enchantable() {
        let reg = mc_rules::enchant::registry();
        let mut a = item("minecraft:diamond_sword");
        let mut b = item("minecraft:diamond_sword");
        set_damage(&mut a, 100);
        set_damage(&mut b, 100);

        let merged = grindstone_result(&a, &b).expect("grindstone merges two damaged swords");
        assert!(merged.patch.removed().is_empty(), "merge must not record removals: {:?}", merged.patch);
        let (costs, _) = enchantment_costs(reg, &merged, 15, 42);
        assert!(costs.iter().all(|&c| c > 0), "merged sword must still get offers, got {costs:?}");
        assert!(anvil_result(reg, &merged, &empty_stack(), "Merged", false).is_some());
    }

    /// Regression: renaming or repairing an unenchanted item in an anvil calls `write_ench_map`
    /// with an empty list; it must keep the item enchantable and reusable in an anvil (including
    /// when clearing a custom name back to default).
    #[test]
    fn anvil_renamed_or_repaired_unenchanted_item_stays_enchantable() {
        let reg = mc_rules::enchant::registry();
        let sword = item("minecraft:diamond_sword");
        let renamed = anvil_result(reg, &sword, &empty_stack(), "Excalibur", false)
            .expect("anvil renames unenchanted sword");
        assert!(
            renamed.stack.patch.removed().is_empty(),
            "anvil rename must not record removals: {:?}",
            renamed.stack.patch
        );
        let (costs, _) = enchantment_costs(reg, &renamed.stack, 15, 42);
        assert!(costs.iter().all(|&c| c > 0), "renamed sword must get offers, got {costs:?}");

        // Clearing the custom name in an anvil also leaves no `!custom_name` or `!enchantments`.
        let cleared = anvil_result(reg, &renamed.stack, &empty_stack(), "", false)
            .expect("anvil clears custom_name");
        assert!(
            cleared.stack.patch.removed().is_empty(),
            "clearing custom_name must not record removals: {:?}",
            cleared.stack.patch
        );
        let (costs2, _) = enchantment_costs(reg, &cleared.stack, 15, 42);
        assert!(costs2.iter().all(|&c| c > 0), "un-renamed sword must still get offers, got {costs2:?}");
    }

    /// Regression: disenchanting an enchanted book produces a clean `minecraft:book` that stacks
    /// with normal books and can be enchanted again.
    #[test]
    fn grindstone_disenchanted_book_stacks_with_plain_book_and_is_enchantable() {
        let reg = mc_rules::enchant::registry();
        let sharp = reg.id_of("minecraft:sharpness").expect("sharpness");
        let mut book = item("minecraft:enchanted_book");
        enchant(&mut book, sharp, 1);

        let disenchanted = grindstone_result(&book, &empty_stack()).expect("grindstone disenchants book");
        assert_eq!(disenchanted.item.name(), "minecraft:book");
        assert!(
            disenchanted.patch.is_empty(),
            "disenchanted book should have an empty patch, got {:?}",
            disenchanted.patch
        );
        assert!(crate::same_item_same_components(&disenchanted, &item("minecraft:book")));
        let (costs, _) = enchantment_costs(reg, &disenchanted, 15, 7);
        assert!(costs.iter().any(|&c| c > 0), "disenchanted book must get offers, got {costs:?}");
    }
}
