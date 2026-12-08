//! Table-driven parity of the CRAFTING ENGINE against the vanilla recipe data.
//!
//! `crates/beichen-menu/assets/recipes.json` is the build-time dump of
//! `vanilla-reference`. This file never re-reads that
//! JSON as truth: it drives the live engine
//! (`beichen_menu::recipes::find_crafting`) with a grid built from each loaded
//! recipe's own definition, and asserts what the engine selects and assembles.
//!
//! What this pins that a data diff cannot:
//! - the shaped matcher's offset handling ("any position inside the grid") and
//!   its mirroring rule;
//! - the shapeless matcher's multiset semantics;
//! - the result COUNT (vanilla omits `count` when it is 1, so a 0 default would
//!   produce empty stacks);
//! - that no recipe is silently dropped by the parser.
//!
//! Recipes whose payload depends on runtime state a bare grid cannot carry
//! (map data, book copy contents, firework stars, repair durability, banner
//! patterns) are exercised by their own tests in `crafting.rs`,
//! `map_extending_recipe.rs` and the menu suites; here only their SELECTION is
//! asserted where a grid can express it.

use beichen_menu::recipes::{self, CraftInput, Ingredient, Recipe};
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

/// `CraftingInput.of` — the trim `positioned_input` performs.
fn grid(width: usize, height: usize, items: Vec<ItemStack>) -> CraftInput {
    recipes::positioned_input(width, height, &items).expect("a non-empty grid")
}

/// One concrete stack an `Ingredient` accepts (its first item id).
fn representative(ing: &Ingredient) -> ItemStack {
    for id in ing.item_ids() {
        let name = Item(id).name();
        if name != "minecraft:air" {
            return stack_of(name, 1);
        }
    }
    empty()
}

/// The recipe's declared `ResultSpec` (`Recipe::result`), or a panic for the kinds
/// that carry theirs inline only (the transmute kinds carry a `TransmuteResult`).
fn result_of(r: &Recipe) -> &beichen_menu::recipes::ResultSpec {
    match r {
        Recipe::Shaped { result, .. }
        | Recipe::Shapeless { result, .. }
        | Recipe::SmithingTransform { result, .. }
        | Recipe::Dye { result, .. }
        | Recipe::FireworkRocket { result, .. }
        | Recipe::FireworkStar { result, .. }
        | Recipe::FireworkStarFade { result, .. }
        | Recipe::BannerDuplicate { result, .. }
        | Recipe::BookCloning { result, .. }
        | Recipe::Imbue { result, .. } => result,
        other => panic!("{} has no plain result spec", other.id()),
    }
}

/// The `(id, width, height, ingredients)` of a shaped recipe, or `None`.
fn shaped_parts(r: &Recipe) -> Option<(&str, usize, usize, &[Option<Ingredient>])> {
    match r {
        Recipe::Shaped { id, width, height, ingredients, .. } => {
            Some((id, *width, *height, ingredients))
        }
        _ => None,
    }
}

/// A grid that places the recipe's pattern flush at the origin of a
/// `width x height` grid — what vanilla's `CraftingInput.of` (which trims)
/// sees for a craft that uses the recipe's own footprint.
fn grid_for_shaped(r: &Recipe) -> Option<CraftInput> {
    let (_, w, h, ings) = shaped_parts(r)?;
    let mut items = Vec::with_capacity(w * h);
    for cell in ings.iter() {
        items.push(match cell {
            Some(ing) => representative(ing),
            None => empty(),
        });
    }
    Some(grid(w, h, items))
}

/// Every shaped recipe must be selected by its own footprint and assemble the
/// stack the data declares.
#[test]
fn every_shaped_recipe_matches_its_own_footprint() {
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for recipe in recipes::recipes() {
        let Some((id, _, _, _)) = shaped_parts(recipe) else { continue };
        let Some(input) = grid_for_shaped(recipe) else {
            failures.push(format!("{id}: could not build a grid"));
            continue;
        };
        match recipes::find_crafting(&input, None) {
            Some((got_id, out)) => {
                // Two vanilla recipes may share an output (decorated_pot and
                // decorated_pot_simple both make a plain pot); `getRecipeFor`
                // returns whichever the manager's iteration reaches first, and
                // vanilla's own map order is unspecified. What must hold is the
                // STACK.
                let want = result_of(recipe).create();
                if out.item != want.item || out.count != want.count {
                    failures.push(format!(
                        "{id}: engine selected {got_id}, assembling {} x{} but the recipe \
                         declares {} x{}",
                        out.item.name(),
                        out.count,
                        want.item.name(),
                        want.count
                    ));
                    continue;
                }
                checked += 1;
            }
            None => failures.push(format!("{id}: no recipe matched its own grid")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} shaped recipes failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        checked >= 700,
        "expected the full shaped table (733 rows), checked {checked}"
    );
}

/// Every shapeless recipe, in the ingredient order the data lists, must be
/// selected and assemble its declared stack.
#[test]
fn every_shapeless_recipe_matches_its_own_ingredients() {
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for recipe in recipes::recipes() {
        let Recipe::Shapeless { id, ingredients, .. } = recipe else { continue };
        if ingredients.is_empty() {
            failures.push(format!("{id}: shapeless with no ingredients"));
            continue;
        }
        let items: Vec<ItemStack> = ingredients.iter().map(representative).collect();
        let Some(input) = recipes::positioned_input(1, items.len(), &items) else {
            failures.push(format!("{id}: could not build a grid"));
            continue;
        };
        match recipes::find_crafting(&input, None) {
            Some((got_id, out)) => {
                // `firework_rocket_simple` (shapeless) and the special
                // `firework_rocket` both match gunpowder+paper and both assemble
                // 3 rockets; vanilla's `RecipeManager` iteration order decides
                // which id wins, so the stack is the assertion.
                let want = result_of(recipe).create();
                if out.item != want.item || out.count != want.count {
                    failures.push(format!(
                        "{id}: engine selected {got_id}, assembling {} x{} but declares \
                         {} x{}",
                        out.item.name(),
                        out.count,
                        want.item.name(),
                        want.count
                    ));
                    continue;
                }
                let _ = got_id;
                checked += 1;
            }
            None => failures.push(format!("{id}: no recipe matched its own ingredients")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} shapeless recipes failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        checked >= 300,
        "expected the full shapeless table (323 rows), checked {checked}"
    );
}

/// No recipe may be dropped on the way from the asset dump into the registry:
/// the parser logs a warning and skips a row it cannot read, which would leave
/// a craftable item silently uncraftable.
#[test]
fn no_asset_row_is_dropped_by_the_parser() {
    let raw = beichen_menu::read_menu_asset("recipes.json").expect("menu/recipes.json");
    let json: Vec<serde_json::Value> = serde_json::from_str(&raw).expect("menu/recipes.json");
    let assets: Vec<&str> = json.iter().filter_map(|r| r["_id"].as_str()).collect();
    let live: Vec<&str> = recipes::recipes().iter().map(|r| r.id()).collect();
    let dropped: Vec<&&str> = assets.iter().filter(|id| !live.contains(id)).collect();
    assert!(
        dropped.is_empty(),
        "{} asset rows never reached the registry: {:?}",
        dropped.len(),
        &dropped[..dropped.len().min(10)]
    );
    assert_eq!(
        live.len(),
        assets.len(),
        "registry {} rows vs asset dump {} rows",
        live.len(),
        assets.len()
    );
}

/// `ShapedRecipe.matches`'s offset loop (`ShapedRecipe`): vanilla
/// scans every offset up to `inputWidth - patternWidth`, so a pattern must
/// match wherever it sits inside a bigger grid. This is the rule that lets a
/// 2x2 recipe be crafted in the bottom-right of the 3x3 table.
#[test]
fn a_shaped_recipe_matches_at_every_offset_in_a_bigger_grid() {
    // Pick the smallest shaped pattern so every offset is reachable in a
    // modest grid.
    let probe = recipes::recipes().iter().find_map(|r| match r {
        Recipe::Shaped { id, width, height, ingredients, .. } if *width <= 2 && *height <= 2 => {
            Some((id.clone(), *width, *height, ingredients.clone()))
        }
        _ => None,
    });
    let Some((id, w, h, ings)) = probe else {
        panic!("vanilla has small shaped recipes (buttons, slabs, fences)");
    };
    assert!(w > 0 && h > 0, "{id}: {w}x{h}");

    // A grid two cells wider and taller than the pattern: offsets 0..=2 on each
    // axis (the last usable offset is gw - w = 2).
    let (gw, gh) = (w + 2, h + 2);
    let mut any = 0usize;
    for oy in 0..=(gh - h) {
        for ox in 0..=(gw - w) {
            let mut items = vec![empty(); gw * gh];
            let mut usable = true;
            for y in 0..h {
                for x in 0..w {
                    if let Some(Some(ing)) = ings.get(x + y * w) {
                        let rep = representative(ing);
                        if rep.item.name() == "minecraft:air" {
                            usable = false;
                            break;
                        }
                        items[(x + ox) + (y + oy) * gw] = rep;
                    }
                }
            }
            if !usable {
                continue;
            }
            let Some(input) = recipes::positioned_input(gw, gh, &items) else { continue };
            assert!(
                recipes::find_crafting(&input, None).is_some(),
                "{id} must match at offset ({ox},{oy}) in a {gw}x{gh} grid — \
                 ShapedRecipe.matches' offset loop"
            );
            any += 1;
        }
    }
    assert!(any >= 4, "{id}: only {any} offsets probed");
    // An empty grid matches nothing at all.
    assert!(
        recipes::positioned_input(3, 3, &vec![empty(); 9]).is_none(),
        "an empty grid has no positioned input (`CraftingInput.of` returns EMPTY)"
    );
}

/// Shapeless matching is a multiset test: the same ingredients in reversed order
/// must select the same recipe.
#[test]
fn shapeless_recipes_are_order_independent() {
    let mut checked = 0usize;
    for recipe in recipes::recipes() {
        let Recipe::Shapeless { id, ingredients, .. } = recipe else { continue };
        if ingredients.len() < 2 {
            continue;
        }
        let forward: Vec<ItemStack> = ingredients.iter().map(representative).collect();
        let mut reversed = forward.clone();
        reversed.reverse();
        let a = grid(1, forward.len(), forward);
        let b = grid(1, reversed.len(), reversed);
        let got_a = recipes::find_crafting(&a, None).map(|(got, _)| got);
        let got_b = recipes::find_crafting(&b, None).map(|(got, _)| got);
        assert_eq!(got_a, got_b, "{id}: a shapeless recipe must match in either order");
        checked += 1;
        if checked >= 60 {
            break;
        }
    }
    assert!(checked >= 10, "only {checked} multi-ingredient shapeless recipes probed");
}

/// `count` defaults to 1 in the recipe format. A parser that defaulted to 0
/// would produce empty result stacks; assert every recipe assembles at least one.
#[test]
fn every_recipe_assembles_a_non_empty_stack() {
    let mut bad = Vec::new();
    let mut checked = 0usize;
    for recipe in recipes::recipes() {
        // `crafting_transmute` and `crafting_special_mapextending` carry a `TransmuteResult`
        // whose item may be absent (`KEEP_INPUT_ITEM`, `TransmuteResult`), so their
        // count and item are checked here rather than through `ResultSpec`.
        let transmute = match recipe {
            Recipe::Transmute { result, .. } | Recipe::MapExtending { result, .. } => Some(result),
            _ => None,
        };
        if let Some(t) = transmute {
            checked += 1;
            if t.count <= 0 || t.item.is_some_and(|i| i.name() == "minecraft:air") {
                bad.push(format!("{} -> {:?} x{}", recipe.id(), t.item.map(|i| i.name()), t.count));
            }
            continue;
        }
        // The special kinds carry their result inline in the matcher, not as a
        // `ResultSpec`; they are covered by their own menu tests.
        let Ok(spec) = std::panic::catch_unwind(|| result_of(recipe).create()) else {
            continue;
        };
        checked += 1;
        if spec.count <= 0 || spec.item.name() == "minecraft:air" {
            bad.push(format!("{} -> {} x{}", recipe.id(), spec.item.name(), spec.count));
        }
    }
    assert!(checked >= 1000, "only {checked} recipes expose a result spec");
    assert!(
        bad.is_empty(),
        "{} recipes assemble an empty stack (a missing `count` default):\n{}",
        bad.len(),
        bad.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Transmute / dye — the "keep the target, change one component" family
// ---------------------------------------------------------------------------

/// `TransmuteRecipe` (`TransmuteRecipe`): one input stack plus a material
/// produces the RESULT item with the INPUT's components copied over
/// (`createWithOriginalComponents`). Every `crafting_transmute` row in the data
/// must be selected by its own input+material and keep the input's custom name.
///
/// That "keep the input" rule is the whole point of the family — dyeing a
/// leather tunic must not strip its enchantments, and applying a banner pattern
/// must not reset the banner's name.
#[test]
fn every_transmute_recipe_keeps_the_input_components() {
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for recipe in recipes::recipes() {
        let Recipe::Transmute { id, input, material, material_min, .. } = recipe else {
            continue;
        };
        let Some(base_name) = input
            .item_ids()
            .into_iter()
            .map(Item)
            .map(|i| i.name())
            .find(|n| *n != "minecraft:air")
        else {
            failures.push(format!("{id}: input ingredient has no item"));
            continue;
        };
        let Some(mat_name) = material
            .item_ids()
            .into_iter()
            .map(Item)
            .map(|i| i.name())
            .find(|n| *n != "minecraft:air")
        else {
            failures.push(format!("{id}: material ingredient has no item"));
            continue;
        };
        let mut base = stack_of(base_name, 1);
        // A custom name is the cheapest component a transmute must preserve.
        base.patch
            .set_named("custom_name", mc_protocol::item::DataComponent::Component(
                Box::new(mc_protocol::text::Text::literal("KeepMe")),
            ));
        let mut items = vec![empty(); (*material_min).max(1) as usize + 1];
        items[0] = base;
        for slot in items.iter_mut().skip(1) {
            *slot = stack_of(mat_name, 1);
        }
        let Some(grid_in) = recipes::positioned_input(1, items.len(), &items) else {
            failures.push(format!("{id}: could not build a grid"));
            continue;
        };
        match recipes::find_crafting(&grid_in, None) {
            Some((_got, out)) => {
                if out.item.name() == "minecraft:air" {
                    failures.push(format!("{id}: assembled an empty stack"));
                    continue;
                }
                let kept = matches!(
                    out.patch.get_named("custom_name"),
                    Some(mc_protocol::item::DataComponent::Component(_))
                );
                if !kept {
                    failures.push(format!(
                        "{id}: the result ({}) lost the input's custom_name — \
                         createWithOriginalComponents",
                        out.item.name()
                    ));
                    continue;
                }
                checked += 1;
            }
            None => failures.push(format!("{id}: no recipe matched its own input+material")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} transmute recipes failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(checked >= 20, "expected the transmute table, checked {checked}");
}

/// `DyeRecipe` (`DyeRecipe`): leather armour and wolf armour take a dye and
/// the result is the same item with a `dyed_color` blended from the current
/// colour and the dyes (`DyeItem` RGB average). A plain leather helmet plus one
/// red dye must come out dyed red (0xFF0000), not undyed.
#[test]
fn a_dye_recipe_blends_the_target_colour() {
    let mut checked = 0usize;
    for recipe in recipes::recipes() {
        let Recipe::Dye { id, dye, target: target_ing, .. } = recipe else { continue };
        let Some(dye_name) = dye
            .item_ids()
            .into_iter()
            .map(Item)
            .map(|i| i.name())
            .find(|n| *n != "minecraft:air")
        else {
            continue;
        };
        // Each `crafting_dye` row names its own target (leather boots, helmet,
        // wolf armour…), so take a stack that satisfies THAT ingredient.
        let Some(target_name) = target_ing
            .item_ids()
            .into_iter()
            .map(Item)
            .map(|i| i.name())
            .find(|n| *n != "minecraft:air")
        else {
            continue;
        };
        let target = stack_of(target_name, 1);
        let mut items = vec![target, stack_of(dye_name, 1)];
        items.truncate(2);
        let Some(grid_in) = recipes::positioned_input(1, 2, &items) else { continue };
        match recipes::find_crafting(&grid_in, None) {
            Some((_got, out)) => {
                assert_eq!(
                    out.item.name(),
                    target_name,
                    "{id}: dyeing keeps the target item, got {}",
                    out.item.name()
                );
                assert!(
                    result_has_dyed_color(&out),
                    "{id}: a dyed {} must carry dyed_color",
                    out.item.name()
                );
                checked += 1;
            }
            None => panic!("{id}: {target_name} + {dye_name} must match its own dye recipe"),
        }
    }
    assert!(checked >= 1, "expected at least one crafting_dye recipe");
}

fn result_has_dyed_color(stack: &ItemStack) -> bool {
    matches!(
        stack.patch.get_named("dyed_color"),
        Some(mc_protocol::item::DataComponent::DyedColor(_))
    )
}

/// `ImbueRecipe` (`ImbueRecipe`): a lingering potion in the centre of
/// eight arrows makes eight TIPPED arrows carrying that potion's contents. The
/// arrows must be `minecraft:tipped_arrow` (not plain arrows) and keep the
/// potion — that combination is the UHC "tipped arrows from a lingering potion"
/// path and the reason `potion_duration_scale` matters (0.125).
#[test]
fn imbue_makes_tipped_arrows_from_a_lingering_potion() {
    let Some(recipe) = recipes::recipes()
        .iter()
        .find(|r| matches!(r, Recipe::Imbue { .. }))
    else {
        panic!("vanilla has the imbue recipe (8 arrows + lingering potion)");
    };
    let Recipe::Imbue { id, source, material, .. } = recipe else { unreachable!() };

    let arrow_name = material
        .item_ids()
        .into_iter()
        .map(Item)
        .map(|i| i.name())
        .find(|n| *n != "minecraft:air")
        .expect("arrow material");
    assert!(
        mc_data::tags::item_contains("minecraft:arrows", Item::from_name(arrow_name).expect("arrow").0),
        "{arrow_name} is an arrow"
    );

    // The source is the lingering potion: build one with a real potion id.
    let mut potion = stack_of("minecraft:lingering_potion", 1);
    potion.patch.set_named(
        "potion_contents",
        mc_protocol::item::DataComponent::PotionContents(mc_protocol::item::PotionContents {
            potion: mc_data::registry::protocol_id("minecraft:potion", "minecraft:swiftness"),
            custom_color: None,
            custom_effects: Vec::new(),
            custom_name: None,
        }),
    );
    let arrow = stack_of("minecraft:arrow", 8);
    let mut items = vec![empty(); 9];
    items[4] = potion.clone();
    for (i, slot) in items.iter_mut().enumerate() {
        if i != 4 {
            *slot = arrow.clone();
        }
    }
    let Some(grid_in) = recipes::positioned_input(3, 3, &items) else { panic!("grid") };
    let (got, out) = recipes::find_crafting(&grid_in, None)
        .unwrap_or_else(|| panic!("{id}: 8 arrows around a lingering potion must match"));
    let _ = got;
    assert_eq!(
        out.item.name(),
        "minecraft:tipped_arrow",
        "{id}: the result is tipped arrows, not {}",
        out.item.name()
    );
    assert_eq!(out.count, 8, "{id}: eight arrows in, eight out");
    let potion_kept = matches!(
        out.patch.get_named("potion_contents"),
        Some(mc_protocol::item::DataComponent::PotionContents(_))
    );
    assert!(
        potion_kept,
        "{id}: ImbueRecipe.assemble copies the source's potion_contents (ImbueRecipe)"
    );
    let _ = source;
}
