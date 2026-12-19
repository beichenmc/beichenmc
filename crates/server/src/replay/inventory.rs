//! Versioned, display-only payload inside the existing interned ItemMetaEntry.
//! Every child contributes to its root's identity; no mutable per-slot lookup is
//! involved when restoring an older frame. Never serialize a raw patch or NBT.
use beichen_menu::defaults;
use mc_data::{components as c, item::Item};
use mc_protocol::item::{DataComponent as C, DataComponentPatch, ItemStack, ItemStackTemplate};
use mc_protocol::text::{Text, TextContent};
use serde::Serialize;

const MAX_DEPTH: usize = 4;
const MAX_CHILDREN: usize = 128;
const MAX_BYTES: usize = 24 * 1024;
const PREFIX: &str = "@i1:";

type Attribute = (&'static str, f64, &'static str, &'static str);

#[derive(Default, Serialize)]
struct Properties {
    #[serde(skip_serializing_if = "Option::is_none")]
    durability: Option<(i32, i32)>, // remaining, maximum
    #[serde(skip_serializing_if = "Option::is_none")]
    unbreakable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    glint: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    enchants: Vec<(&'static str, i32, bool)>, // name, level, stored
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lore: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    potion: Option<Potion>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attributes: Vec<Attribute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dye: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trim: Option<(&'static str, &'static str)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage: Option<Storage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limited: Option<bool>,
}

#[derive(Serialize)]
struct Potion {
    kind: Option<&'static str>,
    name: Option<String>,
    color: Option<i32>,
    effects: Vec<(&'static str, i32, i32)>,
}

#[derive(Serialize)]
struct Storage {
    // Bundle fullness is a fraction of capacity, not a count of occupied slots.
    fullness: Option<f64>,
    capacity: usize,
    entries: Vec<Child>,
}

#[derive(Serialize)]
struct Child {
    slot: usize,
    id: u16,
    key: &'static str,
    count: i32,
    #[serde(skip_serializing_if = "String::is_empty")]
    name: String,
    props: Properties,
}

fn clean(s: &str, limit: usize) -> String {
    s.trim().chars().take(limit).filter(|ch| {
        !ch.is_control() && !matches!(*ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }).collect()
}

// Do not expand arbitrary translation arguments, selectors, hover/click events
// or raw compounds. Bound traversal as well as output, including empty siblings.
fn display(text: &Text, limit: usize) -> String {
    fn append(text: &Text, out: &mut String, remaining: &mut usize, nodes: &mut usize) {
        *nodes -= 1;
        let s = match &text.content {
            TextContent::Text(s) => s.as_str(),
            TextContent::Translatable { key, fallback, args } if args.is_empty() => {
                mc_data::lang::en_us(key).or(fallback.as_deref()).unwrap_or("")
            }
            TextContent::Score { value: Some(s), .. } => s.as_str(),
            _ => "",
        };
        for ch in s.chars().take(*remaining) {
            *remaining -= 1;
            if !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                out.push(ch);
            }
        }
        for sibling in &text.extra {
            if *remaining == 0 || *nodes == 0 {
                break;
            }
            append(sibling, out, remaining, nodes);
        }
    }
    let mut out = String::new();
    let mut remaining = limit;
    let mut nodes = 64;
    append(text, &mut out, &mut remaining, &mut nodes);
    out
}

fn name(patch: &DataComponentPatch) -> String {
    match patch.get(c::CUSTOM_NAME).or_else(|| patch.get(c::ITEM_NAME)) {
        Some(C::Component(text)) => display(text, 64),
        _ => String::new(),
    }
}

fn trim_name(registry: &str, id: i32) -> &'static str {
    mc_data::synced::ALL.iter().find(|r| r.name == registry)
        .and_then(|r| r.entries.get(id as usize)).copied().unwrap_or("custom")
}

fn attributes(item: Item, patch: &DataComponentPatch) -> Vec<Attribute> {
    if let Some(C::AttributeModifiers(mods)) = patch.get(c::ATTRIBUTE_MODIFIERS) {
        return mods.iter().take(12).filter_map(|m| {
            let key = mc_data::registry::entry_name("minecraft:attribute", m.attribute)?;
            let op = *["add_value", "add_multiplied_base", "add_multiplied_total"].get(m.operation as usize)?;
            m.amount.is_finite().then_some((key, m.amount, op, m.slot.name()))
        }).collect();
    }
    if patch.removed().contains(&c::ATTRIBUTE_MODIFIERS) {
        return Vec::new();
    }
    let Some(list) = defaults::for_item(item).patch.get_list("minecraft:attribute_modifiers") else {
        return Vec::new();
    };
    list.iter().take(12).filter_map(|entry| {
        let m = entry.as_compound()?;
        Some((m.get_str("type")?, m.get("amount")?.as_f64()?, m.get_str("operation")?, m.get_str("slot").unwrap_or("any")))
    }).collect()
}

fn properties(item: Item, patch: &DataComponentPatch, depth: usize, left: &mut usize) -> Properties {
    let mut p = Properties::default();
    let present = |id| patch.get(id).is_some() || (!patch.removed().contains(&id) && defaults::has_id(item, id));
    let max = match patch.get(c::MAX_DAMAGE) {
        Some(C::Int(v)) => *v,
        _ if patch.removed().contains(&c::MAX_DAMAGE) => 0,
        _ => beichen_menu::default_int_id(item, c::MAX_DAMAGE),
    };
    if max > 0 && present(c::DAMAGE) {
        let damage = match patch.get(c::DAMAGE) {
            Some(C::Int(v)) => (*v).clamp(0, max),
            _ => 0,
        };
        p.durability = Some((max - damage, max));
    }
    if present(c::UNBREAKABLE) {
        p.unbreakable = Some(true);
    }
    for (id, stored) in [(c::ENCHANTMENTS, false), (c::STORED_ENCHANTMENTS, true)] {
        if let Some(C::Enchantments(list)) = patch.get(id) {
            for &(eid, level) in list.iter().take(12) {
                if let Some(&key) = super::enchant_entries().get(eid as usize) {
                    p.enchants.push((key, level, stored));
                }
            }
        }
    }
    p.glint = match patch.get(c::ENCHANTMENT_GLINT_OVERRIDE) {
        Some(C::Bool(value)) => Some(*value),
        _ if present(c::ENCHANTMENT_GLINT_OVERRIDE) => {
            defaults::for_item(item).patch.get_bool("minecraft:enchantment_glint_override")
        }
        _ if !p.enchants.is_empty() || item.name() == "minecraft:enchanted_golden_apple" => Some(true),
        _ => None,
    };
    if let Some(C::Lore(lines)) = patch.get(c::LORE) {
        p.lore = lines.iter().take(8).map(|line| display(line, 96)).collect();
    }
    if let Some(C::PotionContents(pc)) = patch.get(c::POTION_CONTENTS) {
        p.potion = Some(Potion {
            kind: pc.potion.and_then(|id| super::potion_entries().get(id as usize).copied()),
            name: pc.custom_name.as_deref().map(|s| clean(s, 64)),
            color: pc.custom_color,
            effects: pc.custom_effects.iter().take(8).filter_map(|e| {
                Some((mc_data::registry::entry_name("minecraft:mob_effect", e.effect)?, e.amplifier, e.duration))
            }).collect(),
        });
    }
    p.attributes = attributes(item, patch);
    if let Some(C::DyedColor(rgb)) = patch.get(c::DYED_COLOR) {
        p.dye = Some(*rgb & 0xffffff);
    }
    if let Some(C::ArmorTrim(trim)) = patch.get(c::TRIM) {
        p.trim = Some((trim_name("minecraft:trim_material", trim.material.entry_id()),
                       trim_name("minecraft:trim_pattern", trim.pattern.entry_id())));
    }
    // Vanilla clears an empty patch when it matches the item's empty default.
    // Explicit removals and unopened loot tables are not evidence of emptiness.
    let bundle = present(c::BUNDLE_CONTENTS);
    if bundle || (present(c::CONTAINER) && !present(c::CONTAINER_LOOT)) {
        if depth == MAX_DEPTH {
            p.limited = Some(true);
        } else {
            p.storage = if bundle {
                match patch.get(c::BUNDLE_CONTENTS) {
                    Some(C::ItemStackTemplates(items)) => storage(items.iter().enumerate(), true, 64, depth, left),
                    None => Some(Storage { fullness: Some(0.0), capacity: 64, entries: Vec::new() }),
                    _ => None,
                }
            } else {
                let size = if item.name().ends_with("shulker_box") { 27 } else { 0 };
                match patch.get(c::CONTAINER) {
                    Some(C::ContainerContents(slots)) if slots.len() <= 256 => {
                        let occupied = slots.iter().enumerate().filter_map(|(i, s)| Some((i, s.as_ref()?)));
                        storage(occupied, false, size.max(slots.len()), depth, left)
                    }
                    None => Some(Storage { fullness: None, capacity: size, entries: Vec::new() }),
                    _ => None,
                }
            };
            if p.storage.is_none() {
                p.limited = Some(true);
            }
        }
    }
    p
}

fn storage<'a>(items: impl Iterator<Item = (usize, &'a ItemStackTemplate)>, bundle: bool,
               capacity: usize, depth: usize, left: &mut usize) -> Option<Storage> {
    let mut entries = Vec::new();
    let mut used = 0.0;
    for (slot, child) in items {
        *left = left.checked_sub(1)?;
        if child.item <= 0 || child.item as usize >= Item::count() || child.count <= 0 {
            return None;
        }
        let item = Item(child.item as u16);
        let props = properties(item, &child.patch, depth + 1, left);
        if bundle {
            if props.limited.is_some() {
                return None;
            }
            let unit = match props.storage.as_ref().and_then(|s| s.fullness) {
                Some(nested) => nested + 1.0 / 16.0,
                None => {
                    let max = match child.patch.get(c::MAX_STACK_SIZE) {
                        Some(C::Int(n)) => (*n).clamp(1, 99),
                        _ => item.max_stack_size() as i32,
                    };
                    1.0 / f64::from(max.max(1))
                }
            };
            used += unit * f64::from(child.count);
        }
        entries.push(Child {
            slot, id: item.0, count: child.count, key: item.name().trim_start_matches("minecraft:"),
            name: name(&child.patch), props,
        });
    }
    Some(Storage { fullness: bundle.then_some(used), capacity, entries })
}

pub(super) fn extract(stack: &ItemStack) -> Option<(String, String, bool)> {
    let item = stack.item;
    if stack.patch.is_empty() && !defaults::has_id(item, c::MAX_DAMAGE)
        && !defaults::has_id(item, c::CONTAINER) && !defaults::has_id(item, c::BUNDLE_CONTENTS)
        && item.name() != "minecraft:enchanted_golden_apple"
        && !defaults::has_id(item, c::ENCHANTMENT_GLINT_OVERRIDE)
        && defaults::for_item(item).patch.get_list("minecraft:attribute_modifiers").is_none_or(|v| v.is_empty())
    {
        return None;
    }
    let custom = name(&stack.patch);
    let mut left = MAX_CHILDREN;
    let props = properties(item, &stack.patch, 0, &mut left);
    let glint = props.glint.unwrap_or(false);
    // Serialize directly into the bounded wire buffer. A partial container would
    // misrepresent missing cells as empty, so emit an explicit limit instead.
    let mut bytes = Vec::from(PREFIX.as_bytes());
    {
        use std::io::Write;
        struct Limited<'a>(&'a mut Vec<u8>);
        impl Write for Limited<'_> {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                if self.0.len() + data.len() > MAX_BYTES {
                    return Err(std::io::ErrorKind::WriteZero.into());
                }
                self.0.extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        if serde_json::to_writer(Limited(&mut bytes), &props).is_err() {
            bytes.truncate(PREFIX.len());
            bytes.extend_from_slice(br#"{"limited":true}"#);
        }
    }
    if bytes.len() == PREFIX.len() + 2 && custom.is_empty() {
        return None;
    }
    Some((custom, String::from_utf8(bytes).expect("JSON is UTF-8"), glint))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(key: &str) -> ItemStack {
        ItemStack { item: Item::from_name(key).unwrap(), count: 1, patch: Default::default() }
    }

    fn props(stack: &ItemStack) -> serde_json::Value {
        let (_, detail, _) = extract(stack).unwrap();
        serde_json::from_str(detail.strip_prefix(PREFIX).unwrap()).unwrap()
    }

    #[test]
    fn defaults_are_empty_but_removed_contents_are_not() {
        let mut bag = stack("minecraft:bundle");
        assert_eq!(props(&bag)["storage"]["fullness"], 0.0);
        bag.patch.remove(c::BUNDLE_CONTENTS);
        assert!(extract(&bag).is_none());
        let box_item = stack("minecraft:shulker_box");
        assert_eq!(props(&box_item)["storage"]["capacity"], 27);
        assert!(extract(&stack("minecraft:stone")).is_none());
    }

    #[test]
    fn nested_change_revises_stationary_box_without_compacting_slots() {
        let mut box_item = stack("minecraft:blue_shulker_box");
        let mut bag = stack("minecraft:bundle");
        let mut stone = stack("minecraft:stone");
        let template = beichen_menu::bundle::stack_to_template;
        let mut capture = |count| {
            stone.count = count;
            bag.patch.set(c::BUNDLE_CONTENTS, C::ItemStackTemplates(vec![template(&stone), template(&stack("minecraft:dirt"))]));
            box_item.patch.set(c::CONTAINER, C::ContainerContents(vec![None, None, Some(template(&bag))]));
            props(&box_item)
        };
        let before = capture(7);
        let after = capture(15);
        assert_ne!(before, after);
        assert_eq!(before, capture(7));
        let bag = &before["storage"]["entries"][0];
        assert_eq!(bag["slot"], 2);
        let inside = &bag["props"]["storage"];
        assert_eq!(inside["fullness"], 0.125);
        assert_eq!(inside["entries"][0]["count"], 7);
        assert_eq!(inside["entries"][1]["key"], "dirt");
    }

    #[test]
    fn durability_respects_patch_and_glint_override() {
        let mut sword = stack("minecraft:iron_sword");
        let full = props(&sword);
        assert!(full["durability"][0].as_i64().unwrap() > 0);
        sword.patch.set(c::MAX_DAMAGE, C::Int(100));
        sword.patch.set(c::DAMAGE, C::Int(15));
        sword.patch.set(c::ENCHANTMENTS, C::Enchantments(vec![(0, 2)]));
        sword.patch.set(c::ENCHANTMENT_GLINT_OVERRIDE, C::Bool(false));
        let p = props(&sword);
        assert_eq!(p["durability"], serde_json::json!([85, 100]));
        assert_eq!(p["glint"], false);
        assert_eq!(p["enchants"][0][1], 2);
    }

    #[test]
    fn names_lore_and_dye_are_display_only_and_bounded() {
        let mut armor = stack("minecraft:leather_chestplate");
        armor.patch.set(c::CUSTOM_NAME, C::Component(Box::new(Text::literal("Blue\n\u{202e}coat"))));
        armor.patch.set(c::LORE, C::Lore(vec![Text::literal("é".repeat(200)); 10]));
        armor.patch.set(c::DYED_COLOR, C::DyedColor(0x0033ff));
        let p = props(&armor);
        assert_eq!(extract(&armor).unwrap().0, "Bluecoat");
        assert_eq!(p["lore"].as_array().unwrap().len(), 8);
        assert_eq!(p["lore"][0], "é".repeat(96));
        assert_eq!(p["dye"], 0x0033ff);
    }

    #[test]
    fn oversized_tree_never_looks_empty_or_complete() {
        let mut bag = stack("minecraft:bundle");
        let child = beichen_menu::bundle::stack_to_template(&stack("minecraft:stone"));
        bag.patch.set(c::BUNDLE_CONTENTS, C::ItemStackTemplates(vec![child; MAX_CHILDREN + 1]));
        let p = props(&bag);
        assert_eq!(p["limited"], true);
        assert!(p.get("storage").is_none());
    }
}
