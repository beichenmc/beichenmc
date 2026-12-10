//! Lazily-parsed item default components (`Item.components` —
//! `DataComponents.COMMON` + per-item map). Each item's `components_snbt`
//! patch is parsed once into a compact record covering what the
//! inventory/menu code needs; the raw patch `Compound` is kept for
//! `has_component` and ad-hoc lookups.


use std::sync::{LazyLock, OnceLock};

/// Runtime-loaded resolved enchantment tag table (`enchant_tags.json`):
/// `tag-key → ["minecraft:name", …]`, keys are `minecraft:<path>`.
pub static ENCHANT_TAGS_JSON: LazyLock<&'static str> = LazyLock::new(|| {
    let text = crate::read_menu_asset("enchant_tags.json")
        .unwrap_or_else(|e| panic!("failed to load enchant_tags.json: {e}"));
    Box::leak(text.into_boxed_str())
});
use mc_data::item::Item;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::EquipmentSlot;

/// Parsed default components we care about.
#[derive(Debug)]
pub struct ItemDefaults {
    /// The parsed `DataComponentPatch` SNBT (empty compound when the item
    /// has no defaults).
    pub patch: Compound,
    /// `minecraft:enchantable.value`.
    pub enchantable: Option<i32>,
    /// `minecraft:equippable.slot` → EquipmentSlot.
    pub equippable_slot: Option<EquipmentSlot>,
    /// Registry ids (`mc_data::components`) of the components `patch` carries, sorted: the id-keyed answer to
    /// [`has`], built once per item so a hot `has_id` is a scan of a handful of integers, not two hashed
    /// string lookups.
    present: Box<[i32]>,
    /// `minecraft:enchantments` is absent from the defaults or an empty compound (see
    /// [`enchantments_empty_by_default`]).
    enchantments_empty: bool,
    /// `(component id, value)` for each default component with a numeric value (`max_damage`, `damage`,
    /// `repair_cost`, `max_stack_size`, …): the id-keyed answer to [`int`].
    ints: Box<[(i32, i32)]>,
}

/// Per-item lazy SNBT default cache: each item's `components_snbt` is parsed
/// on first access (wait-free `OnceLock`), avoiding ~3-5 MiB of eagerly parsed
/// SNBT `Compound` trees for untouched items.
static TABLE: LazyLock<Box<[OnceLock<ItemDefaults>]>> = LazyLock::new(|| {
    (0..Item::count()).map(|_| OnceLock::new()).collect::<Vec<_>>().into_boxed_slice()
});

/// Defaults for `item` (empty patch when the item has no components).
pub fn for_item(item: Item) -> &'static ItemDefaults {
    let idx = if (item.0 as usize) < TABLE.len() { item.0 as usize } else { 0 };
    TABLE[idx].get_or_init(|| parse(Item(idx as u16)))
}

/// Whether the item's *default* component set contains `name`
/// (`components_snbt` patch adds it; `!<name>` removals can't appear in
/// defaults — vanilla's default map only carries positive entries).
pub fn has(item: Item, name: &str) -> bool {
    let patch = &for_item(item).patch;
    if patch.get(name).is_some() {
        return true;
    }
    if !name.contains(':') {
        return mc_data::registry::with_minecraft_prefix(name, |full| patch.get(full).is_some());
    }
    false
}

/// Integer-valued default component (`damage`, `max_damage`, `repair_cost`,
/// `max_stack_size`, …). `None` when absent or non-int.
pub fn int(item: Item, name: &str) -> Option<i32> {
    let patch = &for_item(item).patch;
    patch
        .get(name)
        .or_else(|| mc_data::registry::with_minecraft_prefix(name, |full| patch.get(full)))
        .and_then(|t| t.as_f64().map(|v| v as i32))
}

/// [`has`] for a component id (`mc_data::components::*`): answered from the per-item id table.
pub fn has_id(item: Item, id: i32) -> bool {
    for_item(item).present.binary_search(&id).is_ok()
}

/// [`int`] for a component id (`mc_data::components::*`): answered from the per-item id table.
pub fn int_id(item: Item, id: i32) -> Option<i32> {
    for_item(item).ints.iter().find(|(i, _)| *i == id).map(|(_, v)| *v)
}

/// `enchantable` default (`{value: int}`).
pub fn enchantable(item: Item) -> Option<i32> {
    for_item(item).enchantable
}

/// `enchantments` exists in defaults and is empty (`isEnchantable` needs
/// the component present *and* empty — all vanilla enchantables ship
/// `"minecraft:enchantments": {}`).
pub fn enchantments_empty_by_default(item: Item) -> bool {
    for_item(item).enchantments_empty
}

/// `equippable.slot` → our `EquipmentSlot` (name-keyed).
pub fn equippable_slot(item: Item) -> Option<EquipmentSlot> {
    for_item(item).equippable_slot
}

/// `equippable.allowed_entities` — absent ⇒ `true` (any entity can wear it).
pub fn equippable_allows_player(item: Item) -> bool {
    equippable_allows_entity(item, "minecraft:player")
}

/// `Equippable.canBeEquippedBy(entity type)`: the `allowed_entities`
/// holder set against `entity_type`; absent ⇒ `true`.
pub fn equippable_allows_entity(item: Item, entity_type: &str) -> bool {
    let patch = &for_item(item).patch;
    let Some(c) = patch.get_compound("minecraft:equippable") else { return true };
    let Some(allowed) = c.get("allowed_entities") else { return true };
    holder_set_contains(allowed, entity_type, "minecraft:entity_type")
}

/// `equippable.damage_on_hurt` (`Equippable.damageOnHurt`, codec default
/// `true` per `Equippable.Builder`): wolf armour omits it and so takes
/// durability, while horse armour sets it to `false`
/// and must never wear from a hit.
pub fn equippable_damage_on_hurt(item: Item) -> bool {
    match equippable(item).and_then(|c| c.get("damage_on_hurt")) {
        Some(Tag::Byte(v)) => *v != 0,
        Some(_) => true,
        None => true,
    }
}

/// `equippable.can_be_sheared` (`Equippable.canBeSheared`); absent ⇒ `false`.
pub fn equippable_can_be_sheared(item: Item) -> bool {
    matches!(equippable(item).and_then(|c| c.get("can_be_sheared")), Some(Tag::Byte(v)) if *v != 0)
}

/// `equippable.equip_sound` / `equippable.shearing_sound` (`Equippable.equipSound()` /
/// `shearingSound()`) as a sound name; absent ⇒ `None`.
pub fn equippable_sound(item: Item, key: &str) -> Option<String> {
    match equippable(item)?.get(key)? {
        Tag::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// `repairable.items` — list of item ids / `#tag` refs.
pub fn repairable_items(item: Item) -> Vec<String> {
    let Some(c) = for_item(item).patch.get_compound("minecraft:repairable") else {
        return Vec::new();
    };
    let Some(t) = c.get("items") else { return Vec::new() };
    holder_set_strings(t).unwrap_or_default()
}

/// `provides_trim_material` → material identifier.
pub fn provides_trim_material(item: Item) -> Option<String> {
    for_item(item)
        .patch
        .get("minecraft:provides_trim_material")
        .and_then(|t| match t {
            Tag::String(s) => Some(s.clone()),
            _ => None,
        })
}

/// `equippable` compound (for ad-hoc reads like `dispensable`).
pub fn equippable(item: Item) -> Option<&'static Compound> {
    for_item(item).patch.get_compound("minecraft:equippable")
}


/// Decode a HolderSet-ish NBT value (`"#tag"`, `"id"`, or `[..]`) into a
/// list of reference strings.
pub fn holder_set_strings(tag: &Tag) -> Option<Vec<String>> {
    match tag {
        Tag::String(s) => Some(vec![s.clone()]),
        Tag::List(l) => {
            let mut out = Vec::new();
            for t in l.iter() {
                if let Tag::String(s) = t {
                    out.push(s.clone());
                } else {
                    return None;
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// Whether a `#tag`-or-id reference admits `item` (ingredient-style).
pub fn ref_accepts_item(reference: &str, item: Item) -> bool {
    if let Some(tag) = reference.strip_prefix('#') {
        mc_data::tags::item_contains(tag, item.0)
    } else {
        Item::from_name(reference) == Some(item)
            || (!reference.contains(':')
                && Item::from_name(&format!("minecraft:{reference}")) == Some(item))
    }
}

/// Whether `holder_set` contains element `name` (`registry` = the tag
/// registry for `#` refs).
pub fn holder_set_contains(tag: &Tag, name: &str, registry: &str) -> bool {
    let Some(refs) = holder_set_strings(tag) else { return false };
    refs.iter().any(|r| ref_contains(r, name, registry))
}

/// One HolderSet element ("minecraft:player", "#minecraft:tag", …) vs a
/// target registry entry name.
fn ref_contains(reference: &str, name: &str, registry: &str) -> bool {
    if let Some(tag) = reference.strip_prefix('#') {
        let Some(target_id) = mc_data::registry::protocol_id(registry, name) else {
            return false;
        };
        mc_data::tags::sorted(registry, tag)
            .is_some_and(|ids| ids.binary_search(&(target_id as u16)).is_ok())
    } else {
        reference == name
            || (!reference.contains(':')
                && reference == name.strip_prefix("minecraft:").unwrap_or(name))
    }
}

fn parse(item: Item) -> ItemDefaults {
    let patch = match item.components_snbt().map(mc_nbt::snbt::parse) {
        Some(Ok(Tag::Compound(c))) => c,
        _ => Compound::new(),
    };
    let enchantable = patch
        .get_compound("minecraft:enchantable")
        .and_then(|c| c.get("value"))
        .and_then(|t| t.as_f64().map(|v| v as i32));
    let equippable_slot = patch
        .get_compound("minecraft:equippable")
        .and_then(|c| c.get_str("slot"))
        .and_then(|name| {
            Some(match name {
                "mainhand" => EquipmentSlot::MainHand,
                "offhand" => EquipmentSlot::OffHand,
                "feet" => EquipmentSlot::Feet,
                "legs" => EquipmentSlot::Legs,
                "chest" => EquipmentSlot::Chest,
                "head" => EquipmentSlot::Head,
                "body" => EquipmentSlot::Body,
                "saddle" => EquipmentSlot::Saddle,
                _ => return None,
            })
        });
    let mut present = Vec::new();
    let mut ints = Vec::new();
    for (key, tag) in patch.iter() {
        if let Some(id) = mc_protocol::item::component_id(key) {
            present.push(id);
            if let Some(v) = tag.as_f64() {
                ints.push((id, v as i32));
            }
        }
    }
    present.sort_unstable();
    present.dedup();
    let enchantments_empty = match patch.get_compound("minecraft:enchantments") {
        Some(c) => c.iter().next().is_none(),
        None => true,
    };
    ItemDefaults {
        patch,
        enchantable,
        equippable_slot,
        present: present.into_boxed_slice(),
        ints: ints.into_boxed_slice(),
        enchantments_empty,
    }
}

#[cfg(test)]
mod id_table_tests {
    use super::*;

    /// The per-item id tables answer exactly what the name-keyed lookups do, for every item and every component
    /// in the registry (bare and namespaced spelling).
    #[test]
    fn id_lookups_equal_name_lookups_for_every_item_and_component() {
        let mut present = 0usize;
        let mut ints = 0usize;
        for i in 0..Item::count() {
            let item = Item(i as u16);
            for id in 0..mc_data::components::COUNT as i32 {
                let full = mc_data::components::name(id).unwrap();
                let bare = full.strip_prefix("minecraft:").unwrap();
                let by_name = has(item, bare);
                assert_eq!(has(item, full), by_name, "{full} on {}", item.name());
                assert_eq!(has_id(item, id), by_name, "{full} on {}", item.name());
                assert_eq!(int_id(item, id), int(item, bare), "{full} int on {}", item.name());
                assert_eq!(int(item, full), int(item, bare), "{full} int spelling on {}", item.name());
                present += usize::from(by_name);
                ints += usize::from(int_id(item, id).is_some());
            }
        }
        // The tables are not trivially empty.
        assert!(present > 1000, "default components found: {present}");
        assert!(ints > 100, "numeric default components found: {ints}");
        assert_eq!(int_id(Item::from_name("minecraft:diamond_sword").unwrap(), mc_data::components::MAX_DAMAGE), Some(1561));
        assert!(has_id(Item::from_name("minecraft:diamond_sword").unwrap(), mc_data::components::DAMAGE));
        assert!(!has_id(Item::from_name("minecraft:stone").unwrap(), mc_data::components::MAX_DAMAGE));
    }
}
