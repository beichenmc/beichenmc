//! Container menus — port of `net.minecraft.world.inventory.*` (26.1).
//!
//! Core model: every menu is a flat `Vec<MenuSlot>`; each slot either backs
//! onto the player's flat 46-slot [`Inventory`] (`Backing::Inv`) or into
//! menu-local storage (`Backing::Local`, e.g. crafting grids, chest contents
//! snapshotted from block entities, anvil/smithing/enchant inputs).
//! `carried`, `remote_slots`, `remote_carried` and `data`/`remote_data`
//! mirror `AbstractContainerMenu` fields; the click engine
//! (`click::do_click`) is a line-level port of `AbstractContainerMenu.doClick`.
//!
//! Vanilla anchors: `AbstractContainerMenu`, `Slot`,
//! `InventoryMenu`, `ChestMenu`, `CraftingMenu`,
//! `EnchantmentMenu`, `ItemCombinerMenu`/`AnvilMenu`/`SmithingMenu`,
//! `RemoteSlot`/`ContainerSynchronizer` in `ServerPlayer`.

use mc_data::components as comp;
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, HashedStack, ItemStack, MerchantOffers, Slot};
use uuid::Uuid;

pub mod bundle;
pub mod container_component;
pub mod click;
pub mod cooking;
pub mod defaults;
pub mod inventory;
pub use inventory::{Inventory, SlotDirtyMask};
pub mod lectern;
pub mod beacon;
pub mod bedrock_stack;
pub mod brewing;
pub mod enchant;
pub mod hashops;
pub mod loom;
pub mod menus;
pub mod place;
pub mod recipebook;
pub mod recipes;
pub mod stacked;
pub mod stonecutting;

#[cfg(test)]
mod result_slot_tests;

/// Build every lazily-parsed table the gameplay path reads (item default
/// components, recipe books, fuel values, brewing mixes). Each is a `LazyLock`
/// whose first touch parses embedded JSON/SNBT on whichever thread asks: the
/// Meetups round start hit `defaults` from the tick thread (28 ms of SNBT parse
/// inside a 70-150 ms tick). The server calls this once on a side thread at boot.
pub fn prewarm() {
    let _ = &*defaults::ENCHANT_TAGS_JSON;
    let _ = defaults::for_item(mc_data::item::Item(0));
    let _ = stonecutting::recipes();
    let _ = recipes::recipes();
    recipebook::prewarm();
    let _ = cooking::recipes();
    let _ = cooking::fuel_values();
    let _ = &*brewing::VANILLA;
}

pub fn read_menu_asset(file: &str) -> Result<String, mc_data::DataError> {
    let path = mc_data::resolve_asset_path(
        &format!("menu/{file}"),
        Some(&format!("crates/beichen-menu/assets/{file}")),
    )?;
    std::fs::read_to_string(&path)
        .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", path.display())))
}

// ---------------------------------------------------------------------------
// ItemStack helpers ( semantics over our patch model)
// ---------------------------------------------------------------------------

/// Patched component value by name (patch only — defaults live on the item).
pub fn patched<'a>(stack: &'a ItemStack, name: &str) -> Option<&'a DataComponent> {
    stack.patch.get_named(name)
}

/// [`patched`] for a compile-time component id (`mc_data::components::*`): no name resolution.
pub fn patched_id(stack: &ItemStack, id: i32) -> Option<&DataComponent> {
    stack.patch.get(id)
}

/// `ItemStack.getOrDefault(MAX_STACK_SIZE)` — patch override else the item's
/// `getDefaultMaxStackSize` (`ItemStack.getMaxStackSize`).
pub fn max_stack_size(stack: &ItemStack) -> i32 {
    match patched_id(stack, comp::MAX_STACK_SIZE) {
        Some(DataComponent::Int(v)) => *v,
        _ => stack.item.max_stack_size() as i32,
    }
    .clamp(1, 99)
}

/// `ItemStack.getDamageValue` (`damage` component or 0).
pub fn damage(stack: &ItemStack) -> i32 {
    match patched_id(stack, comp::DAMAGE) {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

/// `ItemStack.getMaxDamage` — patch override else default `max_damage`.
pub fn max_damage(stack: &ItemStack) -> i32 {
    match patched_id(stack, comp::MAX_DAMAGE) {
        Some(DataComponent::Int(v)) => *v,
        _ => default_int_id(stack.item, comp::MAX_DAMAGE),
    }
}

/// `ItemStack.isDamageableItem`: has `max_damage`,
/// no `unbreakable`, has `damage`.
pub fn is_damageable(stack: &ItemStack) -> bool {
    has_component_id(stack, comp::MAX_DAMAGE)
        && !has_component_id(stack, comp::UNBREAKABLE)
        && has_component_id(stack, comp::DAMAGE)
}

/// `ItemStack.isDamaged`.
pub fn is_damaged(stack: &ItemStack) -> bool {
    is_damageable(stack) && damage(stack) > 0
}

/// `ItemStack.isStackable`.
pub fn is_stackable(stack: &ItemStack) -> bool {
    max_stack_size(stack) > 1 && (!is_damageable(stack) || !is_damaged(stack))
}

/// `ItemStack.isSameItem` (same item id, components ignored).
pub fn same_item(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item
}

/// `ItemStack.isSameItemSameComponents`
/// compare component
/// patches without sorting, allocating or copying either stack. The opaque
/// components (`DataComponentPatch::opaque`) are part of the component map
/// too: stacks that differ only in one never merge.
pub fn same_item_same_components(a: &ItemStack, b: &ItemStack) -> bool {
    if a.item != b.item {
        return false;
    }
    if a.patch.is_empty() && b.patch.is_empty() {
        return true;
    }
    a.patch.added().len() == b.patch.added().len()
        && a.patch.added().iter().all(|entry| b.patch.added().contains(entry))
        && a.patch.removed().len() == b.patch.removed().len()
        && a.patch.removed().iter().all(|id| b.patch.removed().contains(id))
        && a.patch.same_opaque(&b.patch)
}

/// Like [`same_item_same_components`], ignoring `minecraft:damage` (durability wear).
/// Used by equipment change sound/event hooks so armor durability loss on hit
/// does not re-trigger equip clink sounds (`LivingEntity.doHurtEquipment` mutates
/// durability in-place without invoking `LivingEntity.onEquipItem`).
pub fn same_item_same_components_ignoring_damage(a: &ItemStack, b: &ItemStack) -> bool {
    if a.item != b.item {
        return false;
    }
    let a_added = a.patch.added().iter().filter(|(id, _)| *id != comp::DAMAGE);
    let b_added = b.patch.added().iter().filter(|(id, _)| *id != comp::DAMAGE);
    if a_added.clone().count() != b_added.clone().count() {
        return false;
    }
    let a_rem = a.patch.removed().iter().filter(|id| **id != comp::DAMAGE);
    let b_rem = b.patch.removed().iter().filter(|id| **id != comp::DAMAGE);
    if a_rem.clone().count() != b_rem.clone().count() {
        return false;
    }
    a_added.clone().all(|entry| b.patch.added().contains(entry))
        && a_rem.clone().all(|id| b.patch.removed().contains(id))
        && a.patch.same_opaque(&b.patch)
}

/// Whether a component is present on the stack (patch-added, or patched-not-
/// removed + item default has it).
pub fn has_component(stack: &ItemStack, name: &str) -> bool {
    let Some(id) = mc_protocol::item::component_id(name) else {
        return false;
    };
    if stack.patch.added().iter().any(|(i, _)| *i == id) {
        return true;
    }
    if stack.patch.removed().contains(&id) {
        return false;
    }
    crate::defaults::has(stack.item, name)
}

/// [`has_component`] for a compile-time component id (`mc_data::components::*`): no name resolution.
pub fn has_component_id(stack: &ItemStack, id: i32) -> bool {
    if stack.patch.added().iter().any(|(i, _)| *i == id) {
        return true;
    }
    if stack.patch.removed().contains(&id) {
        return false;
    }
    crate::defaults::has_id(stack.item, id)
}

/// `repair_cost` component (patch or item default, default 0).
pub fn repair_cost(stack: &ItemStack) -> i32 {
    match patched_id(stack, comp::REPAIR_COST) {
        Some(DataComponent::Int(v)) => *v,
        _ => default_int_id(stack.item, comp::REPAIR_COST),
    }
}

/// `enchantable` component value (patch or item default). The component is `Enchantable(i32)`
/// not a bare `Int`: reading it as one made every patched item unenchantable.
pub fn enchantable(stack: &ItemStack) -> Option<i32> {
    if stack.patch.removed().contains(&comp::ENCHANTABLE) {
        return None;
    }
    match patched_id(stack, comp::ENCHANTABLE) {
        Some(DataComponent::Enchantable(v)) => Some(*v),
        None => defaults::enchantable(stack.item),
        _ => None,
    }
}

/// `ItemStack.isEnchantable`: enchantable component
/// present and the `enchantments` map empty.
pub fn is_enchantable(stack: &ItemStack) -> bool {
    if enchantable(stack).is_none() {
        return false;
    }
    if stack.patch.removed().contains(&comp::ENCHANTMENTS) {
        return false;
    }
    match patched_id(stack, comp::ENCHANTMENTS) {
        Some(DataComponent::Enchantments(l)) => l.is_empty(),
        Some(_) => false,
        None => defaults::enchantments_empty_by_default(stack.item),
    }
}

/// Stored enchantments (`stored_enchantments` on books) or `enchantments`
/// for everything else (`EnchantmentHelper.getEnchantmentsForCrafting` —
/// ItemStack route: stored if present-and-book else enchantments).
/// Returns plain `minecraft:enchantment` synced-registry `(id, level)` pairs
/// (what `ItemEnchantments.STREAM_CODEC` writes via `holderRegistry`).
pub fn enchantments_for_crafting(stack: &ItemStack) -> Vec<(i32, i32)> {
    // A stack with nothing patched has no enchantments to read; skip the item-name compare too.
    if stack.patch.added().is_empty() {
        return Vec::new();
    }
    if stack.item.name() == "minecraft:enchanted_book" {
        if let Some(DataComponent::Enchantments(l)) = patched_id(stack, comp::STORED_ENCHANTMENTS) {
            return l.clone();
        }
    }
    match patched_id(stack, comp::ENCHANTMENTS) {
        Some(DataComponent::Enchantments(l)) => l.clone(),
        _ => Vec::new(),
    }
}

/// `ItemStack.enchant` (`ItemEnchantments.Mutable.upgrade` — set/max).
/// `ench_id` is the plain `minecraft:enchantment` synced-registry index.
pub fn enchant(stack: &mut ItemStack, ench_id: i32, level: i32) {
    let component = if stack.item.name() == "minecraft:enchanted_book" {
        comp::STORED_ENCHANTMENTS
    } else {
        comp::ENCHANTMENTS
    };
    let cur = enchantments_for_crafting(stack);
    let mut map: Vec<(i32, i32)> = cur;
    match map.iter_mut().find(|(id, _)| *id == ench_id) {
        Some((_, l)) => *l = (*l).max(level),
        None => map.push((ench_id, level)),
    }
    stack.patch.set(component, DataComponent::Enchantments(map));
}

/// Component int default from the item's generated `components_snbt`.
pub fn default_int(item: Item, name: &str) -> i32 {
    defaults::int(item, name).unwrap_or(0)
}

/// [`default_int`] for a compile-time component id (`mc_data::components::*`).
pub fn default_int_id(item: Item, id: i32) -> i32 {
    defaults::int_id(item, id).unwrap_or(0)
}

/// `player.getEquipmentSlotForItem`:
/// `equippable.slot` when the component exists, else MAINHAND. Returns the
/// flat inventory slot the armor goes to (5..9 for head..feet, 45 offhand),
/// or None for non-armor targets.
pub fn equipment_slot_for(stack: &ItemStack) -> Option<EquipTarget> {
    let slot = equippable_slot_of(stack);
    match slot? {
        mc_protocol::item::EquipmentSlot::Head => Some(EquipTarget::Armor(0)),
        mc_protocol::item::EquipmentSlot::Chest => Some(EquipTarget::Armor(1)),
        mc_protocol::item::EquipmentSlot::Legs => Some(EquipTarget::Armor(2)),
        mc_protocol::item::EquipmentSlot::Feet => Some(EquipTarget::Armor(3)),
        mc_protocol::item::EquipmentSlot::OffHand => Some(EquipTarget::Offhand),
        _ => None,
    }
}

/// Where an equippable item wants to live in the player inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EquipTarget {
    /// Head..feet index 0..4 (flat slots 5..9).
    Armor(usize),
    Offhand,
}

impl EquipTarget {
    /// Flat inventory slot.
    pub fn flat(self) -> usize {
        match self {
            EquipTarget::Armor(i) => 5 + i,
            EquipTarget::Offhand => 45,
        }
    }
}

/// `Equippable.canBeEquippedBy` — `allowed_entities` holder-set check against
/// `minecraft:player`. `None` = everyone.
pub fn equippable_allowed_entities(stack: &ItemStack) -> bool {
    equippable_allows_entity(stack, "minecraft:player")
}

/// `Equippable.canBeEquippedBy(entity type)` for a stack.
pub fn equippable_allows_entity(stack: &ItemStack, entity_type: &str) -> bool {
    match patched_id(stack, comp::EQUIPPABLE) {
        Some(DataComponent::Equippable(e)) => allows_entity(&e.allowed_entities, entity_type),
        Some(_) => false,
        None => defaults::equippable_allows_entity(stack.item, entity_type),
    }
}

/// `Equippable.slot` of a stack (`ItemStack.get(EQUIPPABLE)`): the typed patch first, else the
/// item default. `None` when the stack is not equippable.
pub fn equippable_slot_of(stack: &ItemStack) -> Option<mc_protocol::item::EquipmentSlot> {
    match patched_id(stack, comp::EQUIPPABLE) {
        Some(DataComponent::Equippable(e)) => Some(e.slot),
        Some(_) => None,
        None => defaults::equippable_slot(stack.item),
    }
}

/// `Equippable.canBeSheared()` for a stack (`can_be_sheared`).
pub fn equippable_can_be_sheared(stack: &ItemStack) -> bool {
    match patched_id(stack, comp::EQUIPPABLE) {
        Some(DataComponent::Equippable(e)) => e.can_be_sheared,
        Some(_) => false,
        None => defaults::equippable_can_be_sheared(stack.item),
    }
}

/// `Equippable.damageOnHurt()` for a stack (`LivingEntity.doHurtEquipment`
/// consults it). Horse armour carries
/// `damage_on_hurt: false`, so a hit never wears it.
pub fn equippable_damage_on_hurt(stack: &ItemStack) -> bool {
    match patched_id(stack, comp::EQUIPPABLE) {
        Some(DataComponent::Equippable(e)) => e.damage_on_hurt,
        Some(_) => true,
        None => defaults::equippable_damage_on_hurt(stack.item),
    }
}

/// `Equippable.equipSound()` as a sound name, for a stack.
pub fn equippable_equip_sound(stack: &ItemStack) -> Option<String> {
    match patched_id(stack, comp::EQUIPPABLE) {
        Some(DataComponent::Equippable(e)) => sound_name(&e.equip_sound),
        Some(_) => None,
        None => defaults::equippable_sound(stack.item, "equip_sound"),
    }
}

/// `Equippable.shearingSound()` as a sound name, for a stack.
pub fn equippable_shearing_sound(stack: &ItemStack) -> Option<String> {
    match patched_id(stack, comp::EQUIPPABLE) {
        Some(DataComponent::Equippable(e)) => sound_name(&e.shearing_sound),
        Some(_) => None,
        None => defaults::equippable_sound(stack.item, "shearing_sound"),
    }
}

/// A sound event's name: a direct sound's identifier, or the `minecraft:sound_event` entry behind a
/// reference (the wire id is `entry + 1`, `SoundEvent::named`).
fn sound_name(sound: &mc_protocol::item::SoundEvent) -> Option<String> {
    match sound {
        mc_protocol::item::SoundEvent::Direct { name, .. } => Some(name.to_string()),
        mc_protocol::item::SoundEvent::Reference(id) => {
            mc_data::registry::entry_name("minecraft:sound_event", id - 1).map(str::to_string)
        }
    }
}

/// `Item.isValidRepairItem(armor, repair)`: the armor's `repairable.items` accept the repair stack.
pub fn is_valid_repair_item(armor: &ItemStack, repair: &ItemStack) -> bool {
    defaults::repairable_items(armor.item).iter().any(|r| defaults::ref_accepts_item(r, repair.item))
}

fn allows_entity(set: &Option<mc_protocol::item::HolderSet>, entity_type: &str) -> bool {
    use mc_protocol::item::HolderSet;
    let Some(set) = set else { return true };
    let Some(id) = mc_data::registry::protocol_id("minecraft:entity_type", entity_type) else {
        return false;
    };
    match set {
        // Direct list: plain entity_type entry ids (`holderSet` = holderRegistry).
        HolderSet::Direct(ids) => ids.contains(&id),
        // Named entity_type tag: resolve through the tag table.
        HolderSet::NamedTag(tag) => {
            let name = tag.to_string();
            mc_data::tags::sorted("minecraft:entity_type", &name)
                .is_some_and(|ids| u16::try_from(id).is_ok_and(|id| ids.binary_search(&id).is_ok()))
        }
    }
}

/// `ArmorSlot.mayPickup` — bound-curse check (`EnchantmentHelper.has(stack,
/// PREVENT_ARMOR_CHANGE)`). Vanilla 26.1 marks `minecraft:binding_curse`
/// with `prevent_armor_change` (generated enchantment data).
pub fn prevented_by_binding(stack: &ItemStack) -> bool {
    let binding_id = enchantment_synced_id("minecraft:binding_curse");
    let Some(binding_id) = binding_id else { return false };
    match patched_id(stack, comp::ENCHANTMENTS) {
        Some(DataComponent::Enchantments(l)) => l.iter().any(|(id, lvl)| *id == binding_id && *lvl > 0),
        _ => false,
    }
}

/// Synced registry id (network order index) of an enchantment by name.
pub fn enchantment_synced_id(name: &str) -> Option<i32> {
    let name = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
    mc_data::synced::REGISTRIES
        .iter()
        .find(|(reg, _)| *reg == "minecraft:enchantment")
        .and_then(|(_, entries)| entries.iter().position(|e| *e == name))
        .map(|i| i as i32)
}

// ---------------------------------------------------------------------------
// Remote slot tracking (`RemoteSlot`, remote slots of a menu)
// ---------------------------------------------------------------------------

/// `RemoteSlot` state — either a verbatim stack the client was told about
/// (`remoteStack`) or the client-claimed `HashedStack` (`remoteHash`).
/// `RemoteSlot`.
#[derive(Clone, Debug)]
pub enum RemoteSlot {
    /// No info — matches nothing (vanilla `Synchronized` starts null/null).
    Unknown,
    /// Server-forced stack (`force`): exact `ItemStack.matches` compare.
    Stack(ItemStack),
    /// Client-claimed hash (`receive`); `matches` via CRC32C component hash.
    /// Boxed so `RemoteSlot` stays compact (64 B instead of 80+ B across 46 slots/player).
    Hashed(Box<HashedStack>),
}

impl Default for RemoteSlot {
    fn default() -> Self {
        RemoteSlot::Unknown
    }
}

impl RemoteSlot {
    pub fn placeholder() -> Self {
        RemoteSlot::Unknown
    }

    /// `RemoteSlot.force`.
    pub fn force(&mut self, stack: &ItemStack) {
        *self = RemoteSlot::Stack(stack.clone());
    }

    /// `RemoteSlot.receive` — store the client's hashed claim.
    pub fn receive(&mut self, hash: &HashedStack) {
        *self = RemoteSlot::Hashed(Box::new(hash.clone()));
    }

    /// `RemoteSlot.Synchronized.matches`: exact when
    /// a forced stack is known, otherwise hash-compare via `hashops`, and
    /// **false while both are null**. `matches_stack` lifts it over the
    /// optional wire slot (`None` = `ItemStack.EMPTY`).
    ///
    /// `Synchronized` starts with `remoteStack == null && remoteHash == null`
    /// and `matches` returns false for *any* local stack, empty included — an
    /// empty remote is a different statement from "we never told the client".
    /// Only `RemoteSlot.PLACEHOLDER` (the
    /// pre-`setSynchronizer` state) matches everything. Treating `Unknown` as
    /// "matches empty" made every emptied slot whose remote was still `Unknown`
    /// look already-synced, so `broadcastChanges` skipped the send and the
    /// client kept the removed stack — the recipe-book ghost planks.
    pub fn matches_stack(&mut self, slot: &mc_protocol::item::Slot) -> bool {
        let matched = match (&*self, &slot.0) {
            (RemoteSlot::Unknown, _) => false,
            (RemoteSlot::Stack(s), Some(l)) => stacks_match(s, l),
            (RemoteSlot::Stack(s), None) => s.is_empty(),
            (RemoteSlot::Hashed(h), Some(l)) => hashops::hashed_matches(h, l),
            (RemoteSlot::Hashed(h), None) => hashops::hashed_matches(h, &empty_stack()),
        };
        // `RemoteSlot`: cache the
        // reconciled prediction once, never hash/allocate on subsequent ticks.
        if matched && matches!(self, RemoteSlot::Hashed(_)) {
            *self = RemoteSlot::Stack(slot.0.clone().unwrap_or_else(empty_stack));
        }
        matched
    }

    /// Record "the client now has this slot empty" — vanilla's
    /// `remoteSlots.get(i).force(ItemStack.EMPTY)`
    /// Distinct from [`Self::Unknown`]
    /// (never sent), which matches nothing.
    pub fn force_empty(&mut self) {
        *self = RemoteSlot::Stack(empty_stack());
    }
    pub fn matches(&self, local: &ItemStack) -> bool {
        match self {
            RemoteSlot::Unknown => false,
            RemoteSlot::Stack(s) => stacks_match(s, local),
            RemoteSlot::Hashed(h) => hashops::hashed_matches(h, local),
        }
    }
}

/// `EnchantingTableBlock.BOOKSHELF_OFFSETS`:
/// `|x|==2 || |z|==2` inside [-2..2]×[0..1]×[-2..2] — 64 offsets.
pub fn bookshelf_offsets() -> impl Iterator<Item = (i32, i32, i32)> {
    (-2..=2).flat_map(|x: i32| {
        (0..=1).flat_map(move |y: i32| {
            (-2..=2).filter_map(move |z: i32| (x.abs() == 2 || z.abs() == 2).then_some((x, y, z)))
        })
    })
}

/// `ItemStack.matches`: both empty, or same item + count + components.
pub fn stacks_match(a: &ItemStack, b: &ItemStack) -> bool {
    a.count == b.count && same_item_same_components(a, b)
}

/// `Slot(Option<ItemStack>)` helpers over our optional-stack encoding.
pub fn slot_item(slot: &Slot) -> ItemStack {
    slot.0.clone().unwrap_or_else(empty_stack)
}

/// The canonical empty stack (`ItemStack.EMPTY` — air item, count 0).
pub fn empty_stack() -> ItemStack {
    ItemStack { item: Item::AIR, count: 0, patch: Default::default() }
}

/// Stack → optional slot value (count<=0 or air ⇒ `None`).
pub fn to_slot(stack: ItemStack) -> Slot {
    if stack.is_empty() { Slot(None) } else { Slot(Some(stack)) }
}

/// `ItemStack.matches`:
/// copy a backing stack into a menu local only when its value changed.
pub fn update_slot(slot: &mut Slot, stack: &ItemStack) -> bool {
    let same = match slot.0.as_ref() {
        Some(current) => stacks_match(current, stack),
        None => stack.is_empty(),
    };
    if same {
        return false;
    }
    *slot = to_slot(stack.clone());
    true
}

/// `slot.split(n)` — shrink and return the split-off stack.
pub fn split(stack: &mut ItemStack, n: i32) -> ItemStack {
    let take = n.min(stack.count);
    let mut out = stack.clone();
    out.count = take;
    stack.count -= take;
    out
}

// ---------------------------------------------------------------------------
// Menu model
// ---------------------------------------------------------------------------

/// Per-slot placement/pickup rules (`Slot` subclass behavior).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    /// Plain `Slot` — place/pickup always allowed.
    Normal,
    /// `ResultSlot` — `mayPlace` false; `onTake` consumes crafting inputs
    /// (crafting result / stonecutter-style).
    CraftResult,
    /// `ItemCombinerMenu` result — `mayPlace` false; `mayPickup`/`onTake` are
    /// kind-specific (anvil XP cost gate, smithing consume-3).
    CombinerResult,
    /// `GrindstoneMenu` input slot: `mayPlace` = `isDamageableItem() || hasAnyEnchantments()`
    /// (56-57).
    GrindstoneInput,
    /// `ArmorSlot` — `mayPlace` = `isEquippableInSlot`, max stack 1,
    /// binding-curse pickup lock.
    Armor(usize),
    /// `HorseInventoryMenu`'s saddle/body `ArmorSlot` over
    /// `Mob.createEquipmentSlotContainer`: `mayPlace` = `isEquippableInSlot(stack, slot)`
    /// the stack's `equippable` targets this slot AND its `allowed_entities`
    /// accepts the mount — max stack 1, and `mayPickup`'s binding-curse lock
    /// (non-creative only).
    MountEquip(mc_protocol::item::EquipmentSlot),
    /// Offhand slot (accepts anything, `ItemCombinerMenu`/offhand).
    Offhand,
    /// Enchanting table item slot — max stack 1.
    EnchantItem,
    /// Lapis slot (`mayPlace` = lapis lazuli only).
    Lapis,
    /// Brewing stand bottle slot (`PotionSlot` — potion items + glass
    /// bottle, max stack 1).
    BrewingPotion,
    /// Brewing stand ingredient slot (`IngredientsSlot` — any
    /// `PotionBrewing.isIngredient` item).
    BrewingIngredient,
    /// Brewing stand fuel slot (`FuelSlot` — `ItemTags.BREWING_FUEL`).
    BrewingFuel,
    /// Smithing template/base/addition slot (`mayPlace` = property-set test).
    SmithingTemplate,
    SmithingBase,
    SmithingAddition,
    /// Furnace fuel slot (`FurnaceFuelSlot` — fuel table or bucket, buckets
    /// capped at 1).
    FurnaceFuel,
    /// Furnace result slot (`FurnaceResultSlot` — `mayPlace` false; taking
    /// awards the accumulated recipe XP).
    FurnaceResult,
    /// Shulker-box slot — shulker boxes may not be placed inside one
    /// (`ShulkerBoxSlot.mayPlace`).
    ShulkerBox,
    /// Stonecutter result slot — `mayPlace` false, taking consumes 1 input
    /// and refreshes the result.
    StonecutterResult,
    /// Loom banner slot (`BannerItem` only).
    LoomBanner,
    /// Loom dye slot (`ItemTags.LOOM_DYES` + `dye` component).
    LoomDye,
    /// Loom pattern slot (`ItemTags.LOOM_PATTERNS` + `provides_banner_patterns`).
    LoomPattern,
    /// Loom result slot — `mayPlace` false, taking consumes banner+dye.
    LoomResult,
    /// Cartography table result slot — `mayPlace` false.
    CartographyResult,
    /// Cartography map slot — `mayPlace` = has `map_id`.
    CartographyMap,
    /// Cartography additional slot — paper, map or glass pane.
    CartographyAdditional,
    /// `MerchantResultSlot` — `mayPlace` false; taking runs the trade
    MerchantResult,
    /// Beacon payment slot (`PaymentSlot.mayPlace` =
    /// `ItemTags.BEACON_PAYMENT_ITEMS`, max stack 1).
    BeaconPayment,
    /// Lectern book slot — `mayPlace` false; a pickup takes the
    /// book out of the lectern (`LecternBlockEntity.bookAccess.removeItem`).
    LecternBook,
    /// Template padding (`_` slots in InvSee++'s `templates.inventory`) —
    /// never holds an item, `mayPlace` false so quick-move/pickup cannot
    /// park a viewer's stack in a slot that mirrors nothing.
    Placeholder,
    /// `CrafterSlot`: `mayPlace` =
    /// `!menu.isSlotDisabled(index)` plus the plain `Slot` rule.
    CrafterSlot,
    /// `CrafterMenu` result (`NonInteractiveResultSlot`):
    /// `mayPlace` and `mayPickup` false; no `onTake`.
    CrafterResult,
}

/// Where a menu slot's stack lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backing {
    /// Index into `player.inventory.slots` (flat 0..46).
    Inv(usize),
    /// Index into `menu.locals`.
    Local(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct MenuSlot {
    pub backing: Backing,
    pub kind: SlotKind,
    /// Slot max stack override (`Slot.getMaxStackSize()`); 0 = default 99.
    pub max_stack: i32,
}

impl MenuSlot {
    pub const fn inv(i: usize) -> Self {
        MenuSlot { backing: Backing::Inv(i), kind: SlotKind::Normal, max_stack: 0 }
    }
    pub const fn local(i: usize, kind: SlotKind) -> Self {
        MenuSlot { backing: Backing::Local(i), kind, max_stack: 0 }
    }
    pub const fn local_max(i: usize, kind: SlotKind, max: i32) -> Self {
        MenuSlot { backing: Backing::Local(i), kind, max_stack: max }
    }
}

/// Menu variety — drives `slots_changed` recompute, `quick_move`,
/// result-slot `on_take`, `still_valid`, close handling.
#[derive(Clone, Debug)]
pub enum MenuKind {
    /// `InventoryMenu` (container 0 — the always-open player inventory).
    Player,
    /// `CraftingMenu` (3x3, opened on a crafting table).
    Crafting { pos: BlockPos },
    /// `ChestMenu` (generic 9xN; contents mirror the block entity NBT).
    /// `pos2` is the second half of a double chest (`CompoundContainer`
    /// container2 — slot split at 27).
    Chest { pos: BlockPos, pos2: Option<BlockPos>, rows: i32 },
    /// `EnchantmentMenu`.
    Enchant { pos: BlockPos },
    /// `AnvilMenu`.
    Anvil { pos: BlockPos },
    /// `SmithingMenu`.
    Smithing { pos: BlockPos },
    /// `GrindstoneMenu`.
    Grindstone { pos: BlockPos },
    /// `BrewingStandMenu`.
    Brewing { pos: BlockPos },
    /// `FurnaceMenu` / `BlastFurnaceMenu` / `SmokerMenu` — 3 slots + 4 data
    /// slots (`litTimeRemaining`, `litTotalTime`, `cookingTimer`,
    /// `cookingTotalTime`).
    Furnace { pos: BlockPos, kind: FurnaceKind },
    /// `ShulkerBoxMenu` (27 slots).
    Shulker { pos: BlockPos },
    /// `EnderChestMenu` — 27 slots backed by the player's `EnderItems`.
    EnderChest { pos: BlockPos },
    /// `ChestMenu`-shaped container backed by a vehicle entity
    /// (`AbstractChestBoat` / `MinecartChest`): the menu's local slots mirror
    /// the entity's `itemStacks` and are flushed back on click and close.
    EntityChest { entity: i32, rows: i32 },
    /// `HopperMenu` over a hopper minecart's five live slots
    /// (`MinecartHopper.createMenu`).
    EntityHopper { entity: i32 },
    /// `AbstractMountInventoryMenu` backed by a horse-family
    /// entity (`HorseInventoryMenu`/`LlamaInventoryMenu`):
    /// slot 0 = saddle, slot 1 = body armor, slots
    /// 2..2+storage = the mount inventory, then the
    /// player inventory. `mount_type` is the mount's entity type name, the
    /// `equippable.allowed_entities` check target of its two `ArmorSlot`s
    MountInventory { entity: i32, mount_type: &'static str },
    /// `StonecutterMenu` — input/result + selected-recipe data slot.
    Stonecutter { pos: BlockPos },
    /// `LoomMenu` — banner/dye/pattern/result + selected-pattern data slot.
    Loom { pos: BlockPos },
    /// `CartographyTableMenu` — map/additional/result + 2 data slots.
    Cartography { pos: BlockPos },
    /// Mode-owned generic 9xN GUI (UHC class picker, selector menus) — no
    /// block backing, always valid; clicks are intercepted by the mode.
    Gui { rows: i32 },
    /// Shared per-team inventory (`TeamInventoryScen`'s `/ti` GUI) — a
    /// `generic_9xN` menu whose `locals` ARE the team's stored inventory.
    /// Unlike `Gui`, clicks are NOT intercepted: the click engine moves
    /// items between the player inventory and the team inventory, and
    /// `handle_container_close` writes `locals` back to the team.
    TeamInventory { team: Uuid, rows: i32 },
    /// `MerchantMenu` over a trader entity
    /// (`entity_id`): payment slots 0/1 + result 2, then the player slots.
    Merchant { entity_id: i32 },
    /// `BeaconMenu`: one payment slot
    /// (`#beacon_payment_items`, max stack 1) + 3 data slots (levels
    /// primary / secondary effect ids).
    Beacon { pos: BlockPos },
    /// `LecternMenu`: the book slot + the page data slot. No player slots.
    Lectern { pos: BlockPos },
    /// `HopperMenu` (`HopperBlockEntity.HOPPER_CONTAINER_SIZE` = 5 slots).
    Hopper { pos: BlockPos },
    /// `DispenserMenu` (3x3). The dispenser and
    /// the dropper share it; the title follows the block
    /// (`container.dispenser` / `container.dropper`).
    Dispenser { pos: BlockPos },
    /// `CrafterMenu`: 3x3 `CrafterSlot` grid, the
    /// result local, data 0-8 the disabled mask and data 9 `triggered`.
    Crafter { pos: BlockPos },
    /// Free-placement `generic_9xN` menu with no block backing and no
    /// write-back — the UHC custom start-items editor
    /// (`CustomStartItemsEditor`): an `InventoryHolder` chest whose storage
    /// slots accept ordinary item movement (shift-click, number keys, cursor
    /// drops) while a few action slots stay protected. Unlike [`MenuKind::Gui`]
    /// clicks are NOT intercepted wholesale: the click engine moves items
    /// across `locals` and the player inventory, and the mode's
    /// `on_gui_click` answers per slot (`Cancel` for the action slots,
    /// `Allow` for everything else).
    FreeGui { rows: i32 },
}

/// Which furnace family a [`MenuKind::Furnace`] belongs to (picks the
/// recipe type the menu's fuel/input gates consult).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FurnaceKind {
    Furnace,
    BlastFurnace,
    Smoker,
}

impl FurnaceKind {
    /// `AbstractFurnaceMenu`'s `RecipeType`.
    pub fn cooking_kind(self) -> crate::cooking::CookingKind {
        match self {
            FurnaceKind::Furnace => crate::cooking::CookingKind::Smelting,
            FurnaceKind::BlastFurnace => crate::cooking::CookingKind::Blasting,
            FurnaceKind::Smoker => crate::cooking::CookingKind::Smoking,
        }
    }

    /// The block name this menu validates against.
    pub fn block_name(self) -> &'static str {
        match self {
            FurnaceKind::Furnace => "minecraft:furnace",
            FurnaceKind::BlastFurnace => "minecraft:blast_furnace",
            FurnaceKind::Smoker => "minecraft:smoker",
        }
    }
}

/// `EnchantingTableBlock.BOOKSHELF_OFFSETS`:
/// the 32 positions around the table a bookshelf can occupy.
pub const BOOKSHELF_OFFSETS: &[(i32, i32)] = &[
    // Vanilla generates this list programmatically; expanded form:
    // layer 0 and layer 1, ring of radius 2 minus blocked corners handled
    // by isValidBookShelf's path check.
];

/// One open (or the built-in inventory) menu — `AbstractContainerMenu` state.
#[derive(Clone, Debug)]
pub struct Menu {
    /// `containerId`.
    pub id: i32,
    pub kind: MenuKind,
    /// Transient identity of the block entities the menu's container captured
    /// (`Menu::bind_block_entities`): `Container.stillValidBlockEntity` compares the `BlockEntity`
    /// object identity, so a menu whose block entity a later write
    /// replaced is invalid even when the replacement is the same block kind. Index 0 is the menu's
    /// primary cell (`pos`), index 1 the second half of a double chest. `[None, None]` for menus
    /// with no block backing.
    pub block_entities: [Option<u64>; 2],
    /// Slot descriptors (`AbstractContainerMenu.slots` order — the wire order).
    pub slots: Vec<MenuSlot>,
    /// Menu-local item storage (grids, chest copies, combiner inputs/result).
    pub locals: Vec<Slot>,
    /// Raw `Items` snapshots of block-backed storage (two halves for a double
    /// chest). Unknown outer `None` differs from a known missing `Items` tag.
    /// Compare borrowed NBT before decoding; stable ticks neither allocate nor
    /// clone items. Arc keeps existing menu snapshots cheap on click write-back.
    pub backing_items: [Option<std::sync::Arc<Option<mc_nbt::Tag>>>; 2],
    /// `carried` — cursor stack owned by this menu.
    pub carried: Slot,
    /// `remoteSlots` — client's last known content per slot.
    pub remote_slots: Vec<RemoteSlot>,
    /// `remoteCarried`.
    pub remote_carried: RemoteSlot,
    /// `lastSlots` — server-side change detection snapshot for listeners;
    /// we only need it to know whether an input container changed.
    pub last_locals: Vec<Slot>,
    /// `stateId` (`AbstractContainerMenu.stateId`, wraps at 32767).
    pub state_id: i32,
    /// Data slot values (`dataSlots` — enchant costs/clues/seed, anvil cost).
    pub data: Vec<i32>,
    /// `remoteDataSlots` — last synced values.
    pub remote_data: Vec<i32>,
    /// Drag-session state (`quickcraftStatus`/`quickcraftType`/`quickcraftSlots`).
    pub qc_status: i32,
    pub qc_type: i32,
    /// `quickcraftSlots` — slot indices (insertion-ordered).
    pub qc_slots: Vec<usize>,
    /// Set by a server-side writer that changed the craft grid without a click write (recipe-book
    /// placement, `/item`, the creative slot set): the next `slots_changed` queues one result send
    /// (`CraftingMenu.slotsChanged` → `slotChangedCraftingGrid`). Click
    /// writes do not set it: each grid write notifies on its own (`menus::notify_craft_grid`).
    pub inputs_dirty: bool,
    /// Result sends queued by craft-grid notifications, in order: vanilla
    /// sends the slot-0 packet on every `slotChangedCraftingGrid`, empty or unchanged results included.
    /// The owner (the server) drains them before its `broadcastChanges` diff.
    pub pending_result_sends: Vec<Slot>,
    /// Suppress remote updates during `clicked` (`suppressRemoteUpdates`).
    pub suppress_remote: bool,
    /// `AnvilMenu`: player-supplied name (`itemName`).
    pub anvil_name: Option<String>,
    /// `AnvilMenu`: `onlyRenaming` + `repairItemCountCost`.
    pub only_renaming: bool,
    pub repair_item_count_cost: i32,
    /// `EnchantmentMenu` RNG seed state (`random` seeded per computation —
    /// we keep the seed source on the player via `enchantment_seed`).
    pub enchant_rng_state: u64,
    /// `StonecutterMenu.input` — the input *item* the recipe list was built
    /// for; the selection resets when it changes
    /// `u16::MAX` = none.
    pub selected_input_item: u16,
    /// `LoomMenu.selectablePatterns` — banner-pattern registry ids for the
    /// current pattern item, in `provides_banner_patterns` order.
    pub loom_patterns: Vec<i32>,
    /// `MerchantMenu` state — the trader's offer list snapshot
    /// (`MerchantContainer.itemStacks` + `activeOffer` + `selectionHint`).
    pub merchant: Option<MerchantState>,
    /// `CartographyTableMenu.lastSoundTime`: the game time of the last take sound. The take sound
    /// plays once per game tick per menu.
    pub cartography_sound_time: i64,
    /// Set by a cartography result take (`resultSlot.onTake`); the server glue plays the take sound
    /// and clears it.
    pub cartography_take_pending: bool,
    /// Set by a grindstone result take (`GrindstoneMenu.resultSlot.onTake`); the server glue emits
    /// `LevelEvent(1042)` and clears it (removing an item from input slots 0/1 does not set this).
    pub grindstone_take_pending: bool,
}

/// `MerchantMenu`'s trader-facing state (`MerchantContainer` +
/// `MerchantResultSlot`).
#[derive(Clone, Debug)]
pub struct MerchantState {
    /// The trader entity the menu is bound to (`MenuKind::Merchant.entity_id`).
    pub entity_id: i32,
    /// `merchant.getOffers()` snapshot (the entity owns the live list; the
    /// server writes the trade back after each take).
    pub offers: MerchantOffers,
    /// `MerchantContainer.selectionHint`.
    pub selection_hint: i32,
    /// `MerchantContainer.activeOffer` — index into `offers`.
    pub active_offer: Option<usize>,
    /// `MerchantContainer.futureXp`.
    pub future_xp: i32,
    /// `merchant.getVillagerXp()`.
    pub villager_xp: i32,
    /// `merchant.getVillagerLevel()`.
    pub villager_level: i32,
    /// Ordered side effects of the clicks since the server last drained
    /// the log (`MerchantEvent`): a take (`Traded`) and each
    /// `MerchantContainer.updateSellItem` → `notifyTradeUpdated`
    /// (`TradeUpdated`). The server applies them in order, because the
    /// trader's `ambientSoundTime` throttle depends on the take that came
    /// before the sound.
    pub events: Vec<MerchantEvent>,
    /// `merchant.canRestock()`: `Villager` true,
    /// `WanderingTrader` false. Sent as the packet's `canRestock` flag.
    pub can_restock: bool,
    /// `merchant.showProgressBar()`.
    pub show_progress: bool,
 }

/// One server-side effect a merchant menu click produced, in vanilla order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MerchantEvent {
    /// `MerchantResultSlot.onTake` took offer `index` — `notifyTrade(offer)`
    Traded(usize),
    /// `MerchantContainer.updateSellItem` reached `notifyTradeUpdated`
    /// `true` when the result holds a stack
    /// (`VILLAGER_YES` vs `VILLAGER_NO`).
    TradeUpdated(bool),
}

impl Menu {
    /// Mark menu slot `index` as locked (`SlotKind::Placeholder`): refuses placement,
    /// pickup, drag (`QUICK_CRAFT`), `PICKUP_ALL`, and `QUICK_MOVE` merging/insertion.
    pub fn lock_slot(&mut self, index: usize) {
        if let Some(slot) = self.slots.get_mut(index) {
            slot.kind = SlotKind::Placeholder;
        }
    }

    /// Mark every slot in `indices` as locked (`SlotKind::Placeholder`).
    pub fn lock_slots(&mut self, indices: &[usize]) {
        for &idx in indices {
            self.lock_slot(idx);
        }
    }

    /// Unlock a previously locked slot (`SlotKind::Placeholder` -> `SlotKind::Normal`).
    pub fn unlock_slot(&mut self, index: usize) {
        if let Some(slot) = self.slots.get_mut(index)
            && slot.kind == SlotKind::Placeholder
        {
            slot.kind = SlotKind::Normal;
        }
    }

    /// Whether menu slot `index` is locked (`SlotKind::Placeholder`).
    pub fn is_slot_locked(&self, index: usize) -> bool {
        self.slots
            .get(index)
            .is_some_and(|slot| slot.kind == SlotKind::Placeholder)
    }

    /// The built-in player inventory menu (container 0, `InventoryMenu`):
    /// result 0, 2x2 grid 1..5, armor 5..9, main 9..36, hotbar 36..45,
    /// offhand 45 — exactly `InventoryMenu`'s slot order.
    pub fn inventory() -> Self {
        let mut slots = Vec::with_capacity(46);
        // Result + 2x2 grid.
        slots.push(MenuSlot::local(0, SlotKind::CraftResult));
        for i in 1..5 {
            slots.push(MenuSlot::local(i, SlotKind::Normal));
        }
        // Armor (head..feet) — `ArmorSlot` with `EquipmentSlot` index.
        for i in 0..4 {
            slots.push(MenuSlot {
                backing: Backing::Inv(5 + i),
                kind: SlotKind::Armor(i),
                max_stack: 1,
            });
        }
        for i in 9..45 {
            slots.push(MenuSlot::inv(i));
        }
        slots.push(MenuSlot { backing: Backing::Inv(45), kind: SlotKind::Offhand, max_stack: 0 });
        Menu {
            id: 0,
            kind: MenuKind::Player,
            block_entities: [None, None],
            slots,
            // locals[0] = result, locals[1..5] = 2x2 grid.
            locals: vec![Slot::default(); 5],
            backing_items: [None, None],
            carried: Slot::default(),
            remote_slots: vec![RemoteSlot::Unknown; 46],
            remote_carried: RemoteSlot::Unknown,
            last_locals: vec![Slot::default(); 5],
            state_id: 0,
            data: Vec::new(),
            remote_data: Vec::new(),
            qc_status: 0,
            qc_type: 0,
            qc_slots: Vec::new(),
            inputs_dirty: false,
            pending_result_sends: Vec::new(),
            suppress_remote: false,
            anvil_name: None,
            only_renaming: false,
            repair_item_count_cost: 0,
            enchant_rng_state: 0,
            selected_input_item: u16::MAX,
            loom_patterns: Vec::new(),
            merchant: None,
            cartography_sound_time: i64::MIN,
            cartography_take_pending: false,
            grindstone_take_pending: false,
        }
    }

    /// The block-entity cells whose `BlockEntity` object identity the menu captures
    /// (`Container.stillValidBlockEntity`). Empty for a menu with no
    /// block entity of its own.
    fn block_entity_cells(&self) -> [Option<BlockPos>; 2] {
        match self.kind {
            MenuKind::Chest { pos, pos2, .. } => [Some(pos), pos2],
            MenuKind::Shulker { pos }
            | MenuKind::EnderChest { pos }
            | MenuKind::Hopper { pos }
            | MenuKind::Dispenser { pos }
            | MenuKind::Crafter { pos }
            | MenuKind::Furnace { pos, .. }
            | MenuKind::Brewing { pos }
            | MenuKind::Lectern { pos } => [Some(pos), None],
            _ => [None, None],
        }
    }

    /// Capture the block-entity identities at open (`Container.stillValidBlockEntity` compares the
    /// `BlockEntity` object,; `BlockEntity` instances are what
    /// `LevelChunk.setBlockState` removes on a replacement).
    pub fn bind_block_entities(&mut self, world: &beichen_world::World) {
        self.block_entities = [None, None];
        for (slot, pos) in self.block_entity_cells().into_iter().enumerate() {
            self.block_entities[slot] = pos.and_then(|p| world.block_entity_id(p));
        }
    }

    /// `Container.stillValidBlockEntity`'s identity half: every cell the
    /// menu captured must still hold the same block-entity object. True for menus with no block
    /// entity.
    pub fn block_entities_valid(&self, world: &beichen_world::World) -> bool {
        self.block_entity_cells().into_iter().enumerate().all(|(slot, pos)| match pos {
            Some(pos) => self.block_entities[slot].is_some_and(|id| world.block_entity_id(pos) == Some(id)),
            None => true,
        })
    }

    /// `getStateId` + `incrementStateId` (wraps at 32767).
    pub fn increment_state_id(&mut self) -> i32 {
        self.state_id = (self.state_id + 1) & 32767;
        self.state_id
    }

    /// `suppressRemoteUpdates` / `resumeRemoteUpdates`.
    pub fn suppress_remote_updates(&mut self) {
        self.suppress_remote = true;
    }
    pub fn resume_remote_updates(&mut self) {
        self.suppress_remote = false;
    }
    /// `setRemoteSlot` from the client's hashed claim.
    pub fn set_remote_slot(&mut self, idx: i32, hash: &mc_protocol::item::HashedStack) {
        if idx >= 0 && (idx as usize) < self.remote_slots.len() {
            self.remote_slots[idx as usize].receive(hash);
        }
    }
    /// `setRemoteCarried`.
    pub fn set_remote_carried(&mut self, hash: &mc_protocol::item::HashedStack) {
        self.remote_carried.receive(hash);
    }
    /// Snapshot wire state into remotes after a send (avoids immediate
    /// re-diff echo).
    pub fn mark_all_remote(&mut self, items: &[mc_protocol::item::Slot], carried: &mc_protocol::item::Slot, data: &[i32]) {
        for (i, s) in items.iter().enumerate() {
            if i < self.remote_slots.len() {
                match &s.0 {
                    Some(st) => self.remote_slots[i].force(st),
                    None => self.remote_slots[i].force_empty(),
                }
            }
        }
        match &carried.0 {
            Some(st) => self.remote_carried.force(st),
            None => self.remote_carried.force_empty(),
        }
        self.remote_data = data.to_vec();
    }
    /// Shallow clone for the two-phase borrow in click handling (grids are
    /// small; not a hot path).
    pub fn clone_for_borrow(&self) -> Self {
        self.clone()
    }
    /// `isValidSlotIndex`.
    pub fn is_valid_slot_index(&self, slot: i16) -> bool {
        slot == -1 || slot == -999 || (slot as i32) < self.slots.len() as i32
    }
}

/// Resolve a slot's current stack (the menu's `Slot.getItem`).
pub fn slot_get(menu: &Menu, inv: &Inventory, index: usize) -> ItemStack {
    match menu.slots[index].backing {
        Backing::Inv(i) => inv.slots[i].0.clone().unwrap_or_else(empty_stack),
        Backing::Local(i) => menu.locals[i].0.clone().unwrap_or_else(empty_stack),
    }
}

/// `Slot.set` without the container notification: writes through to the backing and marks the
/// player-inventory `dirty` set. A craft-grid write notifies the result only where vanilla's write
/// does, which the click engine does through
/// `menus::notify_craft_grid`; an in-place merge (`Slot.setChanged`) is a silent write.
pub fn slot_set(menu: &mut Menu, inv: &mut Inventory, index: usize, stack: ItemStack) {
    match menu.slots[index].backing {
        Backing::Inv(i) => {
            inv.slots[i] = to_slot(stack);
            inv.dirty.insert(i);
        }
        Backing::Local(i) => menu.locals[i] = to_slot(stack),
    }
}

/// `Slot.getMaxStackSize(stack)` — slot cap (default 99) min item max.
pub fn slot_max_stack(menu: &Menu, index: usize, stack: &ItemStack) -> i32 {
    let cap = menu.slots[index].max_stack;
    let cap = if cap == 0 { 99 } else { cap };
    // `FurnaceFuelSlot.getMaxStackSize`: buckets cap at 1
    if menu.slots[index].kind == SlotKind::FurnaceFuel && stack.item.name() == "minecraft:bucket" {
        return 1;
    }
    cap.min(max_stack_size(stack))
}

/// `Slot.mayPlace` dispatch (`SlotKind` behavior).
pub fn slot_may_place(menu: &Menu, index: usize, stack: &ItemStack) -> bool {
    match menu.slots[index].kind {
        SlotKind::CraftResult | SlotKind::CombinerResult | SlotKind::Placeholder | SlotKind::CrafterResult => false,
        // `CrafterSlot.mayPlace`: a disabled grid
        // slot refuses items; data slot `index` is 1 while it is disabled.
        SlotKind::CrafterSlot => menu.data.get(index).copied() != Some(1),
        SlotKind::Armor(i) => {
            // `isEquippableInSlot`: equippable comp must target this slot.
            equipment_slot_for(stack) == Some(EquipTarget::Armor(i))
                && equippable_allowed_entities(stack)
        }
        SlotKind::MountEquip(target) => {
            // `LivingEntity.isEquippableInSlot(stack, slot)`:
            // `equippable.slot == slot && equippable.canBeEquippedBy(mount type)`.
            let mount_type = match menu.kind {
                MenuKind::MountInventory { mount_type, .. } => mount_type,
                _ => return false,
            };
            equippable_slot_of(stack) == Some(target) && equippable_allows_entity(stack, mount_type)
        }
        SlotKind::Offhand => true,
        SlotKind::Normal => true,
        SlotKind::GrindstoneInput => is_damageable(stack) || enchant::has_any_enchantments(stack),
        SlotKind::EnchantItem => true,
        SlotKind::Lapis => stack.item.name() == "minecraft:lapis_lazuli",
        SlotKind::BrewingPotion => brewing::potion_may_place_item(stack),
        SlotKind::BrewingIngredient => brewing::VANILLA.is_ingredient(stack),
        SlotKind::BrewingFuel => brewing::fuel_may_place_item(stack),
        SlotKind::SmithingTemplate => recipes::smithing_property_test(stack, recipes::SmithingProp::Template),
        SlotKind::SmithingBase => recipes::smithing_property_test(stack, recipes::SmithingProp::Base),
        SlotKind::SmithingAddition => recipes::smithing_property_test(stack, recipes::SmithingProp::Addition),
        SlotKind::FurnaceFuel => {
            // `FurnaceFuelSlot.mayPlace`: fuel table or bucket
            crate::cooking::fuel_values().is_fuel(stack)
                || stack.item.name() == "minecraft:bucket"
        }
        SlotKind::FurnaceResult => false,
        SlotKind::ShulkerBox => {
            // `ShulkerBoxSlot.mayPlace`: `!(Block.byItem(item) instanceof
            // ShulkerBoxBlock)`.
            !is_shulker_box_item(stack)
        }
        SlotKind::StonecutterResult | SlotKind::LoomResult | SlotKind::CartographyResult => false,
        SlotKind::CartographyMap => has_component_id(stack, comp::MAP_ID),
        SlotKind::CartographyAdditional => {
            matches!(stack.item.name(), "minecraft:paper" | "minecraft:map" | "minecraft:glass_pane")
        }
        // `MerchantResultSlot.mayPlace` false.
        SlotKind::MerchantResult => false,
        // `PaymentSlot.mayPlace`.
        SlotKind::BeaconPayment => beacon::payment_may_place_item(stack),
        // `LecternBlockEntity.bookAccess.canPlaceItem` is false.
        SlotKind::LecternBook => false,
        SlotKind::LoomBanner => stack.item.name().ends_with("_banner") || stack.item.name() == "minecraft:banner",
        SlotKind::LoomDye => loom_dye_may_place(stack),
        SlotKind::LoomPattern => loom_pattern_may_place(stack),
    }
}

/// Any shulker box item (dyed variants included) — `Block.byItem(item)
/// instanceof ShulkerBoxBlock`.
pub fn is_shulker_box_item(stack: &ItemStack) -> bool {
    let n = stack.item.name();
    n == "minecraft:shulker_box" || n.ends_with("_shulker_box")
}

/// `LoomMenu.isDyeItem`: `ItemTags.LOOM_DYES`
/// the `dye` component (default component on dye items).
fn loom_dye_may_place(stack: &ItemStack) -> bool {
    mc_data::tags::item_contains("loom_dyes", stack.item.0) && has_component_id(stack, comp::DYE)
}

/// `LoomMenu.isPatternItem`: `ItemTags.LOOM_PATTERNS`
/// + the `provides_banner_patterns` component (default component on the
/// pattern items).
fn loom_pattern_may_place(stack: &ItemStack) -> bool {
    mc_data::tags::item_contains("loom_patterns", stack.item.0)
        && has_component_id(stack, comp::PROVIDES_BANNER_PATTERNS)
}

/// `Slot.mayPickup` dispatch.
pub fn slot_may_pickup(menu: &Menu, inv: &Inventory, index: usize, creative: bool, xp_level: i32) -> bool {
    match menu.slots[index].kind {
        SlotKind::Armor(_) | SlotKind::MountEquip(_) => {
            // `ArmorSlot.mayPickup`: bound items can't be removed outside
            // creative. `HorseInventoryMenu`'s saddle
            // and body slots are `ArmorSlot`s too.
            let item = slot_get(menu, inv, index);
            if item.is_empty() {
                return true; // mayPickup on empty slot: super.mayPickup → true
            }
            !creative && prevented_by_binding(&item) == false || creative
        }
        SlotKind::CombinerResult => {
            if let MenuKind::Anvil { .. } = menu.kind {
                // `AnvilMenu.mayPickup`: needs level ≥ cost and cost > 0.
                let cost = menu.data.first().copied().unwrap_or(0);
                (creative || xp_level >= cost) && cost > 0
            } else {
                true
            }
        }
        // `NonInteractiveResultSlot.mayPickup` = false;
        // `Placeholder` / locked GUI action slots and `LecternBook` (taken only via button 3)
        // must never yield their item via slot pickup.
        SlotKind::CrafterResult | SlotKind::Placeholder | SlotKind::LecternBook => false,
        _ => true,
    }
}

/// `Slot.allowModification`.
pub fn slot_allow_modification(menu: &Menu, inv: &Inventory, index: usize, creative: bool, xp_level: i32) -> bool {
    menus::slot_may_pickup_menu(menu, inv, index, xp_level, creative)
        && slot_may_place(menu, index, &slot_get(menu, inv, index))
}

/// `canItemQuickReplace`.
pub fn can_item_quick_replace(menu: &Menu, inv: &Inventory, index: usize, stack: &ItemStack, ignore_size: bool) -> bool {
    let cur = slot_get(menu, inv, index);
    if cur.is_empty() {
        return true;
    }
    same_item_same_components(stack, &cur)
        && cur.count + if ignore_size { 0 } else { stack.count } <= max_stack_size(stack)
}

/// `getQuickCraftPlaceCount`.
pub fn quickcraft_place_count(slots: usize, qc_type: i32, source: &ItemStack) -> i32 {
    match qc_type {
        0 => ((source.count as f32) / slots as f32).floor() as i32,
        1 => 1,
        2 => max_stack_size(source),
        _ => source.count,
    }
}

