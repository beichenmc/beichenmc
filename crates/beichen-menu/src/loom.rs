//! Loom pattern/banner helpers — port of `LoomMenu`'s data half
//! (`LoomMenu`, 26.1): the selectable
//! pattern list for a pattern item, the banner's existing pattern layers and
//! the result stack.
//!
//! Component access: `dye` / `provides_banner_patterns` / `banner_patterns`
//! are read from the stack's patch first, then from the item's generated
//! default components (`defaults::for_item`), mirroring `ItemStack.get`.

use mc_data::item::Item;
use mc_nbt::Tag;
use mc_protocol::item::{DataComponent, ItemStack};

use crate::defaults;
use crate::empty_stack;

/// `DyeColor` idMapper id for a serialized name (`DyeColor.CODEC` names).
pub fn dye_name_to_id(name: &str) -> Option<i32> {
    Some(match name {
        "white" => 0,
        "orange" => 1,
        "magenta" => 2,
        "light_blue" => 3,
        "yellow" => 4,
        "lime" => 5,
        "pink" => 6,
        "gray" => 7,
        "light_gray" => 8,
        "cyan" => 9,
        "purple" => 10,
        "blue" => 11,
        "brown" => 12,
        "green" => 13,
        "red" => 14,
        "black" => 15,
        _ => return None,
    })
}

fn default_tag(item: Item, name: &str) -> Option<&'static Tag> {
    let patch = &defaults::for_item(item).patch;
    patch
        .get(name)
        .or_else(|| mc_data::registry::with_minecraft_prefix(name, |full| patch.get(full)))
}

/// `ItemStack.get(DataComponents.DYE)` — the dye color id.
pub fn dye_color(stack: &ItemStack) -> Option<i32> {
    if let Some(DataComponent::Dye(id)) = crate::patched_id(stack, mc_data::components::DYE) {
        return Some(*id);
    }
    match default_tag(stack.item, "dye")? {
        Tag::String(name) => dye_name_to_id(name),
        Tag::Int(id) => Some(*id),
        _ => None,
    }
}

/// Banner-pattern ids a holder-set SNBT value names (a `#tag` string or a
/// list of names).
fn pattern_ids_from_tag(tag: &Tag) -> Vec<i32> {
    let mut out = Vec::new();
    match tag {
        Tag::String(s) => {
            let tag_name = s.strip_prefix('#').unwrap_or(s);
            if let Some(ids) = mc_data::tags::get("minecraft:banner_pattern", tag_name) {
                out.extend(ids.iter().map(|i| *i));
            }
        }
        Tag::List(list) => {
            for e in list.iter() {
                if let Tag::String(name) = e {
                    let full = if name.contains(':') {
                        name.clone()
                    } else {
                        format!("minecraft:{name}")
                    };
                    if let Some(id) = mc_data::registry::protocol_id("minecraft:banner_pattern", &full) {
                        out.push(id);
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// `LoomMenu.getSelectablePatterns` (`LoomMenu`): an empty
/// pattern slot yields the `no_item_required` tag members, otherwise the
/// pattern item's `provides_banner_patterns` holder set.
pub fn selectable_patterns(pattern_item: &ItemStack) -> Vec<i32> {
    if pattern_item.is_empty() {
        return mc_data::tags::get("minecraft:banner_pattern", "no_item_required")
            .map(|ids| ids.iter().map(|i| *i).collect())
            .unwrap_or_default();
    }
    if let Some(tag) = default_tag(pattern_item.item, "provides_banner_patterns") {
        return pattern_ids_from_tag(tag);
    }
    // A patched override would live in the patch's SNBT form; the patch model
    // has no `provides_banner_patterns` variant, so only the default counts
    // (vanilla pattern items always carry it as a default).
    Vec::new()
}

/// `ItemStack.getOrDefault(DataComponents.BANNER_PATTERNS, EMPTY)` — the
/// banner's existing layers as `(pattern id, color id)`.
pub fn banner_layers(banner: &ItemStack) -> Vec<(i32, i32)> {
    if let Some(DataComponent::BannerPatterns(layers)) = crate::patched_id(banner, mc_data::components::BANNER_PATTERNS) {
        return layers.clone();
    }
    let Some(Tag::List(list)) = default_tag(banner.item, "banner_patterns") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in list.iter() {
        let Some(c) = e.as_compound() else { continue };
        let pattern = match c.get("pattern") {
            Some(Tag::String(name)) => {
                let full = if name.contains(':') {
                    name.clone()
                } else {
                    format!("minecraft:{name}")
                };
                mc_data::registry::protocol_id("minecraft:banner_pattern", &full)
            }
            Some(Tag::Int(id)) => Some(*id),
            _ => None,
        };
        let color = match c.get("color") {
            Some(Tag::String(name)) => dye_name_to_id(name),
            Some(Tag::Int(id)) => Some(*id),
            _ => None,
        };
        if let (Some(p), Some(col)) = (pattern, color) {
            out.push((p, col));
        }
    }
    out
}

/// `LoomMenu.setupResultSlot` (`LoomMenu`): a copy of the
/// banner with the selected pattern+color appended to its layers.
pub fn loom_result(
    banner: &ItemStack,
    dye: &ItemStack,
    pattern: i32,
    layers: &[(i32, i32)],
) -> ItemStack {
    let Some(color) = dye_color(dye) else { return empty_stack() };
    let mut result = banner.clone();
    result.count = 1;
    let mut new_layers = layers.to_vec();
    new_layers.push((pattern, color));
    result.patch.set(mc_data::components::BANNER_PATTERNS, DataComponent::BannerPatterns(new_layers));
    result
}
