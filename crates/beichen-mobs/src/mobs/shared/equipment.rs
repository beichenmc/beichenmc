//! Default equipment for a fresh spawn: the armour roll `Mob.populateDefaultEquipmentSlots`
//! (`Mob`), the item table `Mob.getEquipmentForSlot` (`Mob`)
//! and the spawn-enchantment pass `Mob.populateDefaultEquipmentEnchantments`
//! (`Mob`) with `minecraft:mob_spawn_equipment`
//! (`VanillaEnchantmentProviders.MOB_SPAWN_EQUIPMENT`).

use beichen_player::entity::living::{
    MobData, SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE,
};
use beichen_player::entity::store::EntData;
use mc_protocol::item::{DataComponent, ItemStack};
use mc_rules::attributes::{self as attr, AttributeMap, EquipmentSlot as RuleSlot};

use crate::spawner::LegacyLootRng;

/// `Mob.EQUIPMENT_POPULATION_ORDER` (`Mob`), as indices into the
/// armour table: head 0, chest 1, legs 2, feet 3.
const ARMOUR: [[&str; 6]; 4] = [
    [
        "minecraft:leather_helmet",
        "minecraft:copper_helmet",
        "minecraft:golden_helmet",
        "minecraft:chainmail_helmet",
        "minecraft:iron_helmet",
        "minecraft:diamond_helmet",
    ],
    [
        "minecraft:leather_chestplate",
        "minecraft:copper_chestplate",
        "minecraft:golden_chestplate",
        "minecraft:chainmail_chestplate",
        "minecraft:iron_chestplate",
        "minecraft:diamond_chestplate",
    ],
    [
        "minecraft:leather_leggings",
        "minecraft:copper_leggings",
        "minecraft:golden_leggings",
        "minecraft:chainmail_leggings",
        "minecraft:iron_leggings",
        "minecraft:diamond_leggings",
    ],
    [
        "minecraft:leather_boots",
        "minecraft:copper_boots",
        "minecraft:golden_boots",
        "minecraft:chainmail_boots",
        "minecraft:iron_boots",
        "minecraft:diamond_boots",
    ],
];

/// `Mob.getEquipmentForSlot` (`Mob`) for the humanoid armour slots:
/// `slot` is 0 head, 1 chest, 2 legs, 3 feet; `armour_type` 0..=5 is leather,
/// copper, golden, chainmail, iron, diamond.
pub fn equipment_for_slot(slot: usize, armour_type: i32) -> Option<&'static str> {
    let tier = usize::try_from(armour_type).ok()?;
    ARMOUR.get(slot)?.get(tier).copied()
}

/// `Mob.populateDefaultEquipmentSlots` (`Mob`) for a fresh spawn (every
/// armour slot empty). Returns the names for head, chest, legs and feet.
/// `special` is `DifficultyInstance.getSpecialMultiplier()`; `hard` is the level
/// difficulty `HARD` (it sets the partial-set chance).
pub fn populate_default_armour(
    random: &mut mc_random::LegacyRandomSource,
    special: f32,
    hard: bool,
) -> [Option<&'static str>; 4] {
    let mut out = [None; 4];
    if random.next_float() < 0.15f32 * special {
        let mut armour_type = random.next_int_bound(3);
        for _ in 1..=3 {
            if random.next_float() < 0.1087f32 {
                armour_type += 1;
            }
        }
        let partial_chance = if hard { 0.1f32 } else { 0.25f32 };
        for (i, slot) in out.iter_mut().enumerate() {
            // `!first && random.nextFloat() < partialChance` → stop the set.
            if i > 0 && random.next_float() < partial_chance {
                break;
            }
            *slot = equipment_for_slot(i, armour_type);
        }
    }
    out
}

/// `Mob.populateDefaultEquipmentEnchantments` (`Mob`): the main hand
/// (`enchantSpawnedWeapon`, chance 0.25) then the humanoid armour head, chest, legs,
/// feet (`enchantSpawnedArmor`, chance 0.5), each scaled by `special`. A piece is
/// enchanted from `minecraft:mob_spawn_equipment` when `nextFloat() < chance * special`.
/// `gear` is `[main hand, head, chest, legs, feet]`.
///
/// NOTE: vanilla walks the armour slots in `EquipmentSlot.VALUES` order (`Mob`, enum order FEET,
/// LEGS, CHEST, HEAD), not head-first. The order here is the pre-existing port order; changing it also changes which
/// slot each `nextFloat`/provider draw lands on, and the change was reverted in `wt/mobparity2` because it has not
/// been measured against the oracle yet (no parity harness for `enchantItemFromProvider` ordering). Land it together
/// with such a harness.
pub fn enchant_spawn_equipment(
    gear: &mut [Option<ItemStack>; 5],
    random: &mut mc_random::LegacyRandomSource,
    special: f32,
) {
    for (i, slot) in gear.iter_mut().enumerate() {
        let chance = if i == 0 { 0.25f32 } else { 0.5f32 };
        // `enchantSpawnedEquipment`: an empty stack draws nothing.
        let Some(stack) = slot.as_mut() else { continue };
        if random.next_float() < chance * special {
            let mut rng = LegacyLootRng(&mut *random);
            mc_loot::enchant_item_from_provider(stack, "minecraft:mob_spawn_equipment", special, &mut rng);
        }
    }
}

/// `[main hand, head, chest, legs, feet]` for a spawn, built from item names.
pub fn gear_of(main_hand: Option<&str>, armour: [Option<&str>; 4]) -> [Option<ItemStack>; 5] {
    [
        main_hand.and_then(stack_of),
        armour[0].and_then(stack_of),
        armour[1].and_then(stack_of),
        armour[2].and_then(stack_of),
        armour[3].and_then(stack_of),
    ]
}

pub fn stack_of(name: &str) -> Option<ItemStack> {
    mc_data::item::Item::from_name(name).map(|item| ItemStack {
        item,
        count: 1,
        patch: Default::default(),
    })
}

/// The `equipment` payload of a spawn-data entry (`EquipmentTable.CODEC`, `EquipmentTable`): the loot
/// table id and the drop chance per slot. A bare `slot_drop_chances` number covers every slot
/// (`DROP_CHANCES_CODEC`, `createForAllSlots`); a compound names the slots. A slot with no chance keeps the mob's default.
pub fn read_equipment_table(equipment: &mc_nbt::Compound) -> Option<(String, [Option<f32>; 8])> {
    let table = equipment.get_str("loot_table")?.to_string();
    let mut chances: [Option<f32>; 8] = [None; 8];
    match equipment.get("slot_drop_chances") {
        Some(mc_nbt::Tag::Compound(map)) => {
            for (name, value) in map.iter() {
                if let (Some(slot), Some(v)) = (equipment_slot_index(name), value.as_f64()) {
                    chances[slot] = Some(v as f32);
                }
            }
        }
        Some(tag) => {
            if let Some(v) = tag.as_f64() {
                chances = [Some(v as f32); 8];
            }
        }
        None => {}
    }
    Some((table, chances))
}

/// `EquipmentSlot.getSerializedName` → the `living::SLOT_*` index (`EquipmentSlot`).
fn equipment_slot_index(name: &str) -> Option<usize> {
    Some(match name {
        "mainhand" => SLOT_MAINHAND,
        "offhand" => SLOT_OFFHAND,
        "feet" => SLOT_FEET,
        "legs" => SLOT_LEGS,
        "chest" => SLOT_CHEST,
        "head" => SLOT_HEAD,
        "body" => SLOT_BODY,
        "saddle" => SLOT_SADDLE,
        _ => return None,
    })
}

/// `Mob.equip(lootTable, dropChances)` (`Mob`) for a live store mob. `EquipmentUser.equip`
/// (`EquipmentUser`) rolls the table with the `EQUIPMENT` params (`Mob.createEquipmentParams`,
/// `Mob`: ORIGIN and THIS_ENTITY), places each stack by `resolveSlot` (`EquipmentUser`),
/// limits the armour, body and saddle stacks to one (`EquipmentSlot.limit`, `EquipmentSlot`) and sets the
/// slot's drop chance when the table names one. A missing table does nothing (`table != LootTable.EMPTY`).
pub fn equip_from_table(server: &mut beichen_state::ServerState, eid: i32, table_name: &str, chances: [Option<f32>; 8]) {
    let tables = server.core().loot_tables.clone();
    let Some(table) = tables.get(table_name) else { return };
    let Some(info) = crate::mobs::mob_entity_info(server, eid) else { return };
    let origin = server.entity_of(eid).map(|e| {
        let p = e.feet_pos();
        [p.x, p.y, p.z]
    });
    let level = server.entity_level(eid);
    let enchantments = server.core().enchantments.clone();
    let sequence = tables.named_random_sequence(table_name);
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let rolled = {
        let ctx = mc_loot::LootContext {
            this_entity: Some(&info),
            origin,
            item_modifiers: Some(&server.core().item_modifiers),
            predicates: Some(&server.core().predicates),
            raining: Some(raining),
            thundering: Some(thundering),
            day_time: Some(day_time),
            ..Default::default()
        };
        mc_loot::eval_table_with_tables_and_enchantments(
            table,
            &ctx,
            Some(&tables),
            &enchantments,
            &mut stream.rng(),
        )
    };
    server.put_loot_stream(level, stream);
    let mut inserted: Vec<usize> = Vec::new();
    for mut stack in rolled {
        if stack.is_empty() {
            continue;
        }
        // `resolveSlot`: an equippable stack goes to its slot, anything else to the main hand; a slot already filled
        // by this roll takes no second stack.
        let slot = match beichen_menu::equippable_slot_of(&stack) {
            Some(s) => protocol_slot_index(s),
            None => SLOT_MAINHAND,
        };
        if inserted.contains(&slot) {
            continue;
        }
        if slot >= SLOT_FEET {
            stack.count = stack.count.min(1);
        }
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            mob.living.equipment[slot] = stack;
            if let Some(chance) = chances[slot] {
                mob.living.drop_chances[slot] = chance;
            }
        }
        inserted.push(slot);
    }
    crate::mobs::broadcast_mob_equipment(server, eid);
}

/// `EquipmentSlot` (protocol) → the `living::SLOT_*` index the mob's equipment array uses.
fn protocol_slot_index(slot: mc_protocol::item::EquipmentSlot) -> usize {
    use mc_protocol::item::EquipmentSlot as E;
    match slot {
        E::MainHand => SLOT_MAINHAND,
        E::OffHand => SLOT_OFFHAND,
        E::Feet => SLOT_FEET,
        E::Legs => SLOT_LEGS,
        E::Chest => SLOT_CHEST,
        E::Head => SLOT_HEAD,
        E::Body => SLOT_BODY,
        E::Saddle => SLOT_SADDLE,
    }
}

/// `Pillager.enchantSpawnedWeapon` (`Pillager`): the `Mob` weapon pass
/// (`enchant_spawn_equipment`), then `nextInt(300) == 0` enchants a crossbow main hand
/// from `minecraft:pillager_spawn_crossbow`. The 1-in-300 draw happens whether or not a
/// crossbow is held.
pub fn enchant_pillager_crossbow(
    gear: &mut [Option<ItemStack>; 5],
    random: &mut mc_random::LegacyRandomSource,
    special: f32,
) {
    enchant_spawn_equipment(gear, random, special);
    if random.next_int_bound(300) == 0 {
        if let Some(stack) = gear[0].as_mut() {
            if stack.item == mc_data::item::Item::from_name("minecraft:crossbow").expect("crossbow") {
                let mut rng = LegacyLootRng(&mut *random);
                mc_loot::enchant_item_from_provider(
                    stack,
                    "minecraft:pillager_spawn_crossbow",
                    special,
                    &mut rng,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pick-up: `Mob.pickUpItem` (`Mob`) with `equipItemIfPossible` (`Mob`), for the
// zombie and skeleton families. A mob with `canPickUpLoot` takes a dropped item it `wantsToPickUp` when the
// item fits a slot and beats what the mob wears there. A taken item is guaranteed to drop
// (`setGuaranteedDrop`, `Mob`).

/// The mob types this port gives the generic pick-up: the zombie family (`Zombie` and its subclasses) and the
/// skeleton family (`AbstractSkeleton`, `WitherSkeleton`). Other types keep their own pick-up.
pub fn picks_up_equipment(type_name: &str) -> bool {
    matches!(
        type_name,
        "minecraft:zombie"
            | "minecraft:husk"
            | "minecraft:drowned"
            | "minecraft:zombie_villager"
            | "minecraft:zombified_piglin"
            | "minecraft:skeleton"
            | "minecraft:stray"
            | "minecraft:bogged"
            | "minecraft:wither_skeleton"
    )
}

/// `ItemStack.isEmpty`.
fn is_empty(stack: &ItemStack) -> bool {
    stack.count <= 0 || stack.item.0 == 0
}

/// `Mob.isArmor` slots: head, chest, legs, feet.
fn is_armour_slot(slot: usize) -> bool {
    matches!(slot, SLOT_HEAD | SLOT_CHEST | SLOT_LEGS | SLOT_FEET)
}

/// `EquipmentSlot` → the living-equipment index.
fn living_index(slot: mc_protocol::item::EquipmentSlot) -> usize {
    use mc_protocol::item::EquipmentSlot as S;
    match slot {
        S::MainHand => SLOT_MAINHAND,
        S::OffHand => SLOT_OFFHAND,
        S::Feet => SLOT_FEET,
        S::Legs => SLOT_LEGS,
        S::Chest => SLOT_CHEST,
        S::Head => SLOT_HEAD,
        S::Body => SLOT_BODY,
        S::Saddle => SLOT_SADDLE,
    }
}

/// Effective `minecraft:equippable` slot for a stack, honoring patch overrides and removals.
fn equippable_slot_of(stack: &ItemStack) -> Option<mc_protocol::item::EquipmentSlot> {
    if let Some(DataComponent::Equippable(eq)) = stack.patch.get(mc_data::components::EQUIPPABLE) {
        return Some(eq.slot);
    }
    if stack.patch.removed().contains(&mc_data::components::EQUIPPABLE) {
        return None;
    }
    beichen_menu::defaults::for_item(stack.item).equippable_slot
}

/// `LivingEntity.getEquipmentSlotForItem` (`LivingEntity`): the item's `minecraft:equippable`
/// slot, else the main hand.
fn slot_for(stack: &ItemStack) -> usize {
    equippable_slot_of(stack).map_or(SLOT_MAINHAND, living_index)
}

/// `LivingEntity.isEquippableInSlot` (`LivingEntity`): an item without an equippable component
/// goes only in the main hand.
fn equippable_in(stack: &ItemStack, slot: usize) -> bool {
    match equippable_slot_of(stack) {
        None => slot == SLOT_MAINHAND,
        Some(s) => living_index(s) == slot,
    }
}

/// `Item` tag membership by name (`ItemStack.is(tag)`).
fn item_in_tag(name: &str, tag: &str) -> bool {
    let Some(id) = mc_data::registry::protocol_id("minecraft:item", name) else { return false };
    mc_data::tags::get("minecraft:item", tag).is_some_and(|ids| ids.contains(&id))
}

/// `EquipmentSlot.limit` (`EquipmentSlot`): armour slots take one item, the hands take the stack.
fn taken_count(slot: usize, stack: &ItemStack) -> i32 {
    if is_armour_slot(slot) {
        stack.count.min(1)
    } else {
        stack.count
    }
}

/// The rules-crate slot for an attribute modifier's slot group.
fn rule_slot(slot: usize) -> RuleSlot {
    match slot {
        SLOT_HEAD => RuleSlot::Head,
        SLOT_CHEST => RuleSlot::Chest,
        SLOT_LEGS => RuleSlot::Legs,
        SLOT_FEET => RuleSlot::Feet,
        SLOT_OFFHAND => RuleSlot::Offhand,
        SLOT_BODY => RuleSlot::Body,
        _ => RuleSlot::Mainhand,
    }
}

/// The stack's attribute modifiers: its patch override, empty when removed, else the item's default `attribute_modifiers`.
fn item_modifiers(stack: &ItemStack) -> Vec<attr::ItemModifier> {
    if stack.patch.get(mc_data::components::ATTRIBUTE_MODIFIERS).is_some() {
        return beichen_combat::health::stack_attribute_modifiers(stack);
    }
    if stack.patch.removed().contains(&mc_data::components::ATTRIBUTE_MODIFIERS) {
        return Vec::new();
    }
    match beichen_menu::defaults::for_item(stack.item).patch.get("minecraft:attribute_modifiers") {
        Some(tag) => attr::parse_attribute_modifiers(tag),
        None => Vec::new(),
    }
}

/// `Mob.getApproximateAttributeWith` (`Mob`): the mob's base value for `name` (0 when it has no
/// such attribute) with the item's modifiers for `slot` applied.
fn approximate(mob: &MobData, stack: &ItemStack, name: &str, slot: usize) -> f64 {
    let Some(def) = attr::by_name(name) else { return 0.0 };
    let base = mob.living.attributes.base_value(name);
    let mut map = AttributeMap::living();
    map.ensure(def).set_base_value(base);
    attr::apply_item_modifiers(&mut map, &item_modifiers(stack), rule_slot(slot));
    map.value_now(def.name)
}

/// `Item.components` `enchantments` count (`ItemEnchantments.size`).
fn enchant_count(stack: &ItemStack) -> usize {
    match stack.patch.get(mc_data::components::ENCHANTMENTS) {
        Some(DataComponent::Enchantments(v)) => v.len(),
        _ => 0,
    }
}

/// `Mob.canReplaceEqualItem` (`Mob`): more enchantments, else less damage, else a custom name the
/// current item lacks.
fn can_replace_equal(new: &ItemStack, cur: &ItemStack) -> bool {
    let (ne, ce) = (enchant_count(new), enchant_count(cur));
    if ne != ce {
        return ne > ce;
    }
    let (nd, cd) = (beichen_menu::damage(new), beichen_menu::damage(cur));
    if nd != cd {
        return nd < cd;
    }
    let named = |s: &ItemStack| s.patch.get(mc_data::components::CUSTOM_NAME).is_some();
    named(new) && !named(cur)
}

/// `Mob.getPreferredWeaponType` (`Mob`) — null by default; the
/// overrides this port's pick-up path can reach: `Piglin` (adults only,
/// `Piglin` → `ItemTags.PIGLIN_PREFERRED_WEAPONS`), `AbstractSkeleton`
/// (`AbstractSkeleton` → `SKELETON_PREFERRED_WEAPONS`; `WitherSkeleton`
/// re-overrides to null), `Drowned` (`Drowned` → `DROWNED_PREFERRED_WEAPONS`)
/// and `Pillager` (`Pillager` → `PILLAGER_PREFERRED_WEAPONS`).
fn preferred_weapon_tag(mob: &MobData) -> Option<&'static str> {
    match mob.type_name() {
        "minecraft:piglin" if !mob.variant.is_baby() => Some("piglin_preferred_weapons"),
        "minecraft:skeleton" | "minecraft:stray" | "minecraft:bogged" => {
            Some("skeleton_preferred_weapons")
        }
        "minecraft:drowned" => Some("drowned_preferred_weapons"),
        // `#frostbite_preferred_weapons` (`ItemTags`) is `{ice_ball}`.
        "minecraft:frostbite" => Some("frostbite_preferred_weapons"),
        "minecraft:pillager" => Some("pillager_preferred_weapons"),
        _ => None,
    }
}


/// `Mob.canReplaceCurrentItem` (`Mob`) over `compareArmor` / `compareWeapons`
/// (`Mob`, `Drowned`), with `Piglin.canReplaceCurrentItem`
/// (`Piglin`): a bound current piece stays on (the piglin applies the
/// `PREVENT_ARMOR_CHANGE` check to every slot, not just armour), then a "wanted" item
/// — loved, or in `PIGLIN_PREFERRED_WEAPONS` for an adult — always wins a not-wanted
/// one and never loses to one.
fn can_replace_current(mob: &MobData, new: &ItemStack, cur: &ItemStack, slot: usize) -> bool {
    if is_empty(cur) {
        return true;
    }
    if mob.type_name() == "minecraft:drowned" && cur.item.name() == "minecraft:nautilus_shell" {
        return false;
    }
    if mob.type_name() == "minecraft:piglin" {
        // `EnchantmentHelper.has(current, PREVENT_ARMOR_CHANGE)` (`Piglin`).
        if beichen_menu::prevented_by_binding(cur) {
            return false;
        }
        let preferred = preferred_weapon_tag(mob);
        let wanted = |s: &ItemStack| {
            mc_ai::brain_sensing::is_loved_item(s.item)
                || preferred.is_some_and(|tag| item_in_tag(s.item.name(), tag))
        };
        let (nw, cw) = (wanted(new), wanted(cur));
        if nw != cw {
            return nw;
        }
    }
    if is_armour_slot(slot) {
        // `compareArmor` (`Mob`): a bound piece stays on.
        if beichen_menu::prevented_by_binding(cur) {
            return false;
        }
        let (nd, od) = (approximate(mob, new, "minecraft:armor", slot), approximate(mob, cur, "minecraft:armor", slot));
        if nd != od {
            return nd > od;
        }
        let (nt, ot) = (
            approximate(mob, new, "minecraft:armor_toughness", slot),
            approximate(mob, cur, "minecraft:armor_toughness", slot),
        );
        if nt != ot {
            return nt > ot;
        }
        can_replace_equal(new, cur)
    } else if slot == SLOT_MAINHAND {
        // `compareWeapons` (`Mob`): the mob's
        // `getPreferredWeaponType` tag always beats the attribute compare.
        if let Some(tag) = preferred_weapon_tag(mob) {
            let (np, cp) = (item_in_tag(new.item.name(), tag), item_in_tag(cur.item.name(), tag));
            if np != cp {
                return np;
            }
        }
        let (na, oa) = (
            approximate(mob, new, "minecraft:attack_damage", slot),
            approximate(mob, cur, "minecraft:attack_damage", slot),
        );
        if na != oa {
            return na > oa;
        }
        can_replace_equal(new, cur)
    } else {
        false
    }
}

/// `Mob.canReplaceCurrentItem(newItem)` (`Mob`): the piece in the new item's
/// `getEquipmentSlotForItem` slot against [`can_replace_current`]. Used by the
/// piglin pickup predicate for items that are neither loved, food nor nuggets.
pub(crate) fn can_replace_current_item(mob: &MobData, new: &ItemStack) -> bool {
    let slot = slot_for(new);
    can_replace_current(mob, new, &mob.living.equipment[slot], slot)
}

/// `canHoldItem` and `wantsToPickUp` for the types in [`picks_up_equipment`]: `Zombie.canHoldItem`
/// (`Zombie`: an egg is refused by a baby passenger), `WitherSkeleton.canHoldItem`
/// (`WitherSkeleton`), `Zombie.wantsToPickUp` (`Zombie`: no glow ink sac),
/// `ZombifiedPiglin.wantsToPickUp` (`ZombifiedPiglin`), `Drowned.wantsToPickUp`
/// (`Drowned`), `AbstractSkeleton.wantsToPickUp` (`AbstractSkeleton`).
pub fn wants_to_pick_up(mob: &MobData, is_passenger: bool, stack: &ItemStack) -> bool {
    let name = stack.item.name();
    let ty = mob.type_name();
    let zombie = matches!(
        ty,
        "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned" | "minecraft:frostbite" | "minecraft:zombie_villager" | "minecraft:zombified_piglin"
    );
    let can_hold = if zombie {
        !(item_in_tag(name, "minecraft:eggs") && mob.variant.is_baby() && is_passenger)
    } else if ty == "minecraft:wither_skeleton" {
        !item_in_tag(name, "minecraft:wither_skeleton_disliked_weapons")
    } else {
        true
    };
    if !can_hold {
        return false;
    }
    match ty {
        "minecraft:zombified_piglin" => true,
        "minecraft:drowned" => !item_in_tag(name, "minecraft:spears") && name != "minecraft:glow_ink_sac",
        "minecraft:zombie" | "minecraft:husk" | "minecraft:frostbite" | "minecraft:zombie_villager" => name != "minecraft:glow_ink_sac",
        _ => !item_in_tag(name, "minecraft:spears"),
    }
}

/// `Mob.equipItemIfPossible` (`Mob`): the item enters its slot
/// (armour: one piece; a fallback to the main hand when the armour does not beat the worn piece), the replaced
/// item drops when `max(nextFloat - 0.1, 0.0F) < dropChance` (`Mob`), the taken piece is guaranteed
/// to drop (`setItemSlotAndDropWhenKilled`, `Mob`) and `persistenceRequired = true`.
/// Returns the count equipped (vanilla's `toEquip` count), 0 when the item was refused. `stack` is the taken
/// copy; the caller handles the item entity's shrink.
pub fn equip_item_if_possible(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32, stack: &ItemStack) -> i32 {
    if !beichen_gameplay_world::entity_events::pickup_allowed(server, eid, item_eid) {
        return 0;
    }
    equip_inner(server, eid, stack)
}

/// `equipItemIfPossible` on a stack whose pickup already passed
/// [`beichen_gameplay_world::entity_events::pickup_allowed`] and whose item entity is
/// already shrunk/discarded — `PiglinAi.pickUpItem` (`PiglinAi`) and
/// `PiglinAi.stopHoldingOffHandItem` (`PiglinAi`) consume the stack
/// before the equip attempt, so a second event check could not see the item
/// entity. [`equip_item_if_possible`] is the `Mob.pickUpItem` entry, which
/// owns that gate.
pub fn equip_taken_stack(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) -> i32 {
    equip_inner(server, eid, stack)
}

fn equip_inner(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) -> i32 {
    let (level, feet, slot, current, can_replace, drop_chance, taken) = {
        let Some(e) = server.entity_of(eid) else { return 0 };
        let EntData::Mob(mob) = &e.data else { return 0 };
        let mut slot = slot_for(stack);
        if !equippable_in(stack, slot) {
            return 0;
        }
        let mut current = mob.living.equipment[slot].clone();
        let mut can_replace = can_replace_current(mob, stack, &current, slot);
        // `if (slot.isArmor() && !canReplace)`: fall back to the main hand (`Mob`).
        if is_armour_slot(slot) && !can_replace {
            slot = SLOT_MAINHAND;
            current = mob.living.equipment[SLOT_MAINHAND].clone();
            can_replace = is_empty(&current);
        }
        (
            e.level,
            e.feet_pos(),
            slot,
            current,
            can_replace,
            mob.living.drop_chances[slot],
            taken_count(slot, stack),
        )
    };
    if !can_replace {
        return 0;
    }
    // `if (!current.isEmpty() && Math.max(random.nextFloat() - 0.1F, 0.0F) < dropChance)`: the draw only
    // happens for a non-empty current piece.
    let drop_current = !is_empty(&current) && {
        let Some(e) = server.entity_of_mut(eid) else { return 0 };
        (e.random.next_f32() - 0.1).max(0.0) < drop_chance
    };
    if drop_current && beichen_gameplay_world::entity_events::allowed(server,
        beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &current })
    {
        // `Mob.pickUpItem` → `spawnAtLocation(level, current)` (`Mob`): the feet, no scatter, pickup delay 10.
        crate::entities::spawn_item_ctor(server, level, feet, 10, current);
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            // `setItemSlotAndDropWhenKilled` (`Mob`) and `persistenceRequired = true`.
            mob.living.equipment[slot] = ItemStack { count: taken, ..stack.clone() };
            mob.living.drop_chances[slot] = 2.0;
            mob.persistence_required = true;
        }
    }
    taken
}

/// `Mob.pickUpItem` (`Mob`) → `equipItemIfPossible` (`Mob`): the item enters its slot
/// (armour: one piece; a fallback to the main hand when the armour does not beat the worn piece). The replaced
/// item drops when `max(nextFloat - 0.1, 0) < dropChance` (`Mob`), the taken piece is guaranteed to
/// drop (`setItemSlotAndDropWhenKilled`, `Mob`), and the item entity loses the taken count
/// (`take`, `Mob`).
pub fn pick_up_item(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32) {
    let Some(stack) = server.entity_of(item_eid).and_then(|e| match &e.data {
        EntData::Item { stack, .. } => Some(stack.clone()),
        _ => None,
    }) else {
        return;
    };
    if is_empty(&stack) {
        return;
    }
    let is_passenger = server.entity_of(eid).map(|e| e.vehicle.is_some()).unwrap_or(false);
    let wants = server.entity_of(eid).is_some_and(|e| match &e.data {
        EntData::Mob(mob) => wants_to_pick_up(mob, is_passenger, &stack),
        _ => false,
    });
    if !wants {
        return;
    }
    let taken = equip_item_if_possible(server, eid, item_eid, &stack);
    if taken <= 0 {
        return;
    }
    // `LivingEntity.handleEquipmentChanges` (`LivingEntity`): the viewers see the new piece.
    crate::mobs::broadcast_mob_equipment(server, eid);
    // `onItemPickup` runs before the item entity shrinks (`Mob`).
    let thrower = beichen_gameplay_world::advancements::item_thrower(server, item_eid);
    beichen_gameplay_world::advancements::item_picked_up(server, eid, &stack, thrower);
    let remaining = stack.count - taken;
    if remaining <= 0 {
        crate::entities::remove_entity_with_cause(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
    } else if let Some(e) = server.entity_of_mut(item_eid) {
        if let EntData::Item { stack, .. } = &mut e.data {
            stack.count = remaining;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::item::{DataComponentPatch, EquipmentSlot, Equippable, SoundEvent};

    fn test_equippable(slot: EquipmentSlot) -> Equippable {
        Equippable {
            slot,
            equip_sound: SoundEvent::named("minecraft:item.armor.equip_generic"),
            asset_id: None,
            camera_overlay: None,
            allowed_entities: None,
            dispensable: true,
            swappable: true,
            damage_on_hurt: true,
            equip_on_interact: false,
            can_be_sheared: false,
            shearing_sound: SoundEvent::named("minecraft:item.shears.snip"),
        }
    }

    #[test]
    fn equippable_patch_override_and_removal_control_slot() {
        // An arbitrary item with an explicit `equippable` patch equips into that slot.
        let mut custom_hat = ItemStack {
            item: mc_data::item::Item(1),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        custom_hat.patch.set(
            mc_data::components::EQUIPPABLE,
            DataComponent::Equippable(test_equippable(EquipmentSlot::Head)),
        );
        assert_eq!(slot_for(&custom_hat), SLOT_HEAD);
        assert!(equippable_in(&custom_hat, SLOT_HEAD));
        assert!(!equippable_in(&custom_hat, SLOT_MAINHAND));

        // Removing `equippable` forces the item back to mainhand even if it had a default slot.
        let mut stripped = ItemStack {
            item: mc_data::item::Item(1),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        stripped.patch.remove(mc_data::components::EQUIPPABLE);
        assert_eq!(slot_for(&stripped), SLOT_MAINHAND);
        assert!(equippable_in(&stripped, SLOT_MAINHAND));
        assert!(!equippable_in(&stripped, SLOT_HEAD));
    }

    #[test]
    fn removed_attribute_modifiers_returns_empty() {
        let mut stripped = ItemStack {
            item: mc_data::item::Item(1),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        stripped.patch.remove(mc_data::components::ATTRIBUTE_MODIFIERS);
        assert!(item_modifiers(&stripped).is_empty());
    }
}
