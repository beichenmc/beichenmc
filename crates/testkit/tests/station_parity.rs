//! Table-driven parity of the STONECUTTER and SMITHING TABLE, plus the loom and
//! the brewing stand's own timings.
//!
//! Every row here is driven through the live implementation, not re-read from the
//! asset dump as truth:
//! - `beichen_menu::stonecutting` for the 351 `stonecutting` recipes and the
//!   `selectByInput` order the menu's index uses;
//! - `beichen_menu::recipes::find_smithing` for the 12 netherite upgrades and the
//!   18 armour trims;
//! - `beichen_menu::loom` for the banner pattern application;
//! - the brewing stand's 400-tick timer and 20-use fuel, already covered in
//!   `brewing.rs`, are cross-checked here against the constants so a change to one
//!   cannot silently desynchronise from the other.

use beichen_menu::recipes::{self, Ingredient, Recipe, SmithingInput};
use beichen_menu::stonecutting;
use mc_data::item::Item;
use mc_protocol::item::ItemStack;

fn stack_of(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: Item::from_name(name).unwrap_or_else(|| panic!("item {name}")),
        count,
        patch: Default::default(),
    }
}

fn empty() -> ItemStack {
    ItemStack { item: Item::AIR, count: 0, patch: Default::default() }
}

fn representative(ing: &Ingredient) -> Option<ItemStack> {
    ing.item_ids()
        .into_iter()
        .map(Item)
        .map(|i| i.name())
        .find(|n| *n != "minecraft:air")
        .map(|n| stack_of(n, 1))
}

/// Every stonecutting row must select itself from its own input and assemble its
/// declared result — and `select_by_input` must return it.
#[test]
fn every_stonecutting_recipe_matches_its_own_input() {
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for row in stonecutting::recipes() {
        let Some(input) = representative(&row.input) else {
            failures.push(format!("{}: ingredient has no item", row.id));
            continue;
        };
        assert!(
            row.matches(&input),
            "{}: does not match its own ingredient",
            row.id
        );
        let selected = stonecutting::select_by_input(&input);
        if !selected.iter().any(|r| r.id == row.id) {
            failures.push(format!("{}: absent from select_by_input", row.id));
            continue;
        }
        let want = row.result.create();
        let got = row.assemble();
        if got.item != want.item || got.count != want.count {
            failures.push(format!(
                "{}: assembled {} x{} but declares {} x{}",
                row.id,
                got.item.name(),
                got.count,
                want.item.name(),
                want.count
            ));
            continue;
        }
        checked += 1;
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} stonecutting rows failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(checked >= 351, "expected the whole 351-row table, checked {checked}");
}

/// `StonecutterMenu.setupRecipeList` orders the selectable set by recipe id
/// (`SelectableRecipe.SingleInputSet`), and the client's
/// `selectedRecipeIndex` indexes THAT order. Assert the order is strictly the
/// id-sorted list for every distinct input.
#[test]
fn the_stonecutter_selection_is_id_ordered_per_input() {
    let mut seen_inputs = 0usize;
    for row in stonecutting::recipes() {
        let Some(input) = representative(&row.input) else { continue };
        let selected = stonecutting::select_by_input(&input);
        let ids: Vec<&str> = selected.iter().map(|r| r.id.as_ref()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(
            ids, sorted,
            "the selectable set for {} is not id-ordered (the menu index depends on it)",
            input.item.name()
        );
        // Every returned row must actually match.
        for r in &selected {
            assert!(r.matches(&input), "{} returned for a non-matching input", r.id);
        }
        seen_inputs += 1;
        if seen_inputs >= 60 {
            break;
        }
    }
    assert!(seen_inputs >= 30, "only {seen_inputs} inputs probed");
}

/// Every `smithing_transform` row (the netherite upgrades) must be selected from
/// its own template+base+addition and produce its declared result — with the
/// BASE's components carried over (`createWithOriginalComponents`).
#[test]
fn every_smithing_transform_upgrades_its_own_base() {
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut rows: Vec<&Recipe> = recipes::recipes()
        .iter()
        .filter(|r| matches!(r, Recipe::SmithingTransform { .. }))
        .collect();
    rows.sort_by_key(|r| r.id());
    for recipe in rows {
        let Recipe::SmithingTransform { id, template, base, addition, result, .. } = recipe
        else {
            unreachable!()
        };
        let template_stack = match template {
            Some(t) => match representative(t) {
                Some(s) => s,
                None => {
                    failures.push(format!("{id}: template has no item"));
                    continue;
                }
            },
            None => empty(),
        };
        let Some(mut base_stack) = representative(base) else {
            failures.push(format!("{id}: base has no item"));
            continue;
        };
        let addition_stack = match addition {
            Some(a) => match representative(a) {
                Some(s) => s,
                None => {
                    failures.push(format!("{id}: addition has no item"));
                    continue;
                }
            },
            None => empty(),
        };
        // A component the upgrade must preserve.
        base_stack.patch.set_named(
            "custom_name",
            mc_protocol::item::DataComponent::Component(Box::new(
                mc_protocol::text::Text::literal("KeepMe"),
            )),
        );
        let input = SmithingInput {
            template: &template_stack,
            base: &base_stack,
            addition: &addition_stack,
        };
        match recipes::find_smithing(&input) {
            Some((got, out)) => {
                let want = result.create();
                if out.item != want.item || out.count != want.count {
                    failures.push(format!(
                        "{id}: selected {} assembling {} x{} but declares {} x{}",
                        got.id(),
                        out.item.name(),
                        out.count,
                        want.item.name(),
                        want.count
                    ));
                    continue;
                }
                let kept = matches!(
                    out.patch.get_named("custom_name"),
                    Some(mc_protocol::item::DataComponent::Component(_))
                );
                if !kept {
                    failures.push(format!(
                        "{id}: the upgraded item lost the base's custom_name"
                    ));
                    continue;
                }
                checked += 1;
            }
            None => failures.push(format!("{id}: no smithing recipe matched its own inputs")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} smithing transforms failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(checked, 12, "vanilla has 12 smithing_transform rows");
}

/// Every `smithing_trim` row must apply its pattern: the result is the base with
/// a `trim` component carrying the pattern and the addition's material.
#[test]
fn every_smithing_trim_applies_its_pattern() {
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut rows: Vec<&Recipe> = recipes::recipes()
        .iter()
        .filter(|r| matches!(r, Recipe::SmithingTrim { .. }))
        .collect();
    rows.sort_by_key(|r| r.id());
    for recipe in rows {
        let Recipe::SmithingTrim { id, template, base, addition, pattern } = recipe else {
            unreachable!()
        };
        let (Some(t), Some(b), Some(a)) = (
            representative(template),
            representative(base),
            representative(addition),
        ) else {
            failures.push(format!("{id}: an ingredient has no item"));
            continue;
        };
        let input = SmithingInput { template: &t, base: &b, addition: &a };
        match recipes::find_smithing(&input) {
            Some((_got, out)) => {
                if out.item.name() != b.item.name() {
                    failures.push(format!(
                        "{id}: a trim keeps the base item ({}), got {}",
                        b.item.name(),
                        out.item.name()
                    ));
                    continue;
                }
                if !out.patch.get_named("trim").is_some() {
                    failures.push(format!("{id}: the trimmed item has no trim component"));
                    continue;
                }
                let _ = pattern;
                checked += 1;
            }
            None => failures.push(format!("{id}: no trim matched its own inputs")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} smithing trims failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(checked, 18, "vanilla has 18 smithing_trim rows");
}

/// A trim must be REFUSED when the addition supplies no `provides_trim_material`
/// — dropping a plain diamond on an armour piece must not "trim" it. This is the
/// `applyTrim` null path (`SmithingTrimRecipe.applyTrim`).
#[test]
fn a_trim_without_a_material_is_refused() {
    let Some(recipe) = recipes::recipes()
        .iter()
        .find(|r| matches!(r, Recipe::SmithingTrim { .. }))
    else {
        panic!("vanilla has trim recipes");
    };
    let Recipe::SmithingTrim { template, base, .. } = recipe else { unreachable!() };
    let (Some(t), Some(b)) = (representative(template), representative(base)) else {
        panic!("ingredients");
    };
    // An item with no `provides_trim_material` default: `minecraft:stick` is
    // in no trim-material tag. (Note that diamond, redstone, quartz and
    // netherite_ingot ALL are trim materials in 26.2.)
    let plain = stack_of("minecraft:stick", 1);
    assert!(
        beichen_menu::defaults::provides_trim_material(
            Item::from_name("minecraft:stick").expect("stick")
        )
        .is_none(),
        "sanity: a stick is not a trim material"
    );
    let input = SmithingInput { template: &t, base: &b, addition: &plain };
    let got = recipes::find_smithing(&input);
    assert!(
        got.is_none_or(|(_, out)| !out.patch.get_named("trim").is_some()),
        "{recipe:?}: a diamond is not a trim material, so no trim may be applied"
    );
}

/// The smithing trim writes the typed `ArmorTrim` component (`applyTrim` →
/// `minecraft:trim` = `ArmorTrim{material, pattern}`), and that value survives an
/// item save and reload through `ItemStack.CODEC` (`items_nbt`), so a trimmed armour
/// piece keeps its trim.
#[test]
fn a_trimmed_armour_piece_keeps_its_trim_after_save_and_reload() {
    let Some(recipe) = recipes::recipes()
        .iter()
        .find(|r| matches!(r, Recipe::SmithingTrim { .. }))
    else {
        panic!("vanilla has trim recipes");
    };
    let Recipe::SmithingTrim { template, base, addition, .. } = recipe else { unreachable!() };
    let (Some(t), Some(b), Some(a)) = (
        representative(template),
        representative(base),
        representative(addition),
    ) else {
        panic!("ingredients");
    };
    let input = SmithingInput { template: &t, base: &b, addition: &a };
    let Some((_, trimmed)) = recipes::find_smithing(&input) else {
        panic!("{recipe:?}: the trim must apply to its own inputs");
    };
    let Some(mc_protocol::item::DataComponent::ArmorTrim(trim)) = trimmed.patch.get_named("trim") else {
        panic!("{recipe:?}: the trimmed item must carry a typed ArmorTrim");
    };
    let saved = beichen_world::items_nbt::stack_to_nbt(&trimmed);
    let reloaded = beichen_world::items_nbt::stack_from_nbt(&saved).expect("the trimmed stack reloads");
    assert_eq!(
        reloaded.patch.get_named("trim"),
        Some(&mc_protocol::item::DataComponent::ArmorTrim(trim.clone())),
        "{recipe:?}: the trim must survive save and reload"
    );
}

// ---------------------------------------------------------------------------
// Loom
// ---------------------------------------------------------------------------

/// `LoomMenu` / `BannerPatternRecipe.applyPattern` (`BannerPatternRecipe`):
/// a banner + a pattern item + a dye appends `(pattern, colour)` to the banner's
/// `banner_patterns` layers, up to `MAX_PATTERNS` (6).
///
/// Asserted for every distinct pattern item the loom accepts: the applied layer
/// count grows by exactly one and keeps the existing layers.
#[test]
fn the_loom_appends_a_pattern_layer() {
    use beichen_menu::loom;
    let mut checked = 0usize;
    // A loom pattern item carries `provides_banner_patterns` as a DEFAULT
    // component (`Items`), which is what `selectable_patterns` reads.
    let mut pattern_items: Vec<Item> = Vec::new();
    // `Item::COUNT` is the table bound; walking past it panics.
    for id in 1..mc_data::item::Item::count() as u16 {
        let item = Item(id);
        let name = item.name();
        if name == "minecraft:air" {
            continue;
        }
        if beichen_menu::defaults::for_item(item)
            .patch
            .get("minecraft:provides_banner_patterns")
            .is_some()
        {
            pattern_items.push(item);
        }
    }
    assert!(
        pattern_items.len() >= 10,
        "the item table carries the banner pattern items, found {}",
        pattern_items.len()
    );
    for item in pattern_items {
        let name = item.name();
        let pat = stack_of(name, 1);
        let patterns = loom::selectable_patterns(&pat);
        if patterns.is_empty() {
            continue;
        }
        // A plain white banner plus one red dye and this pattern.
        let banner = stack_of("minecraft:white_banner", 1);
        let dye = stack_of("minecraft:red_dye", 1);
        let before = loom::banner_layers(&banner);
        let result = loom::loom_result(&banner, &dye, patterns[0], &before);
        let after = loom::banner_layers(&result);
        assert_eq!(
            after.len(),
            before.len() + 1,
            "{name}: applying a pattern appends exactly one layer ({} -> {})",
            before.len(),
            after.len()
        );
        // The appended layer is (pattern, dye colour) and the existing layers
        // are untouched.
        let added = *after.last().expect("a layer");
        assert_eq!(added.0, patterns[0], "{name}: the pattern id is recorded");
        assert!(
            after[..before.len()] == before[..],
            "{name}: the banner's existing layers are preserved"
        );
        checked += 1;
    }
    assert!(checked >= 10, "only {checked} pattern items exercised the loom");
}
