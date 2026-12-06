//! The food table UHC runs on: nutrition, saturation and the per-food
//! `consumable` timings (`FoodProperties` / `Consumable` component,
//! `data/minecraft/components/…` and `item/*.json`).
//!
//! Values are vanilla's — from `FoodProperties`'s builder calls in
//! `Items` — and are asserted through the same accessors the eat path
//! reads (`mc_rules::food`), so a wrong table would heal the wrong amount.

use mc_rules::food;

/// `(nutrition, saturation grained, can_always_eat)` from the vanilla table.
fn props(name: &str) -> (i32, f32, bool) {
    food::food_properties(name).unwrap_or_else(|| panic!("{name} has food properties"))
}

/// The `food` item component's `consume_seconds` in ticks for a food
/// (`Consumable.consumeTicks`, `Consumable`).
fn eat_ticks(name: &str) -> i32 {
    let item = mc_data::item::Item::from_name(&format!("minecraft:{}", name.trim_start_matches("minecraft:")))
        .unwrap_or_else(|| panic!("{name} exists"));
    let parsed = mc_rules::consumables::parse_item_components(item);
    let c = parsed
        .consumable
        .unwrap_or_else(|| panic!("{name} has a consumable component"));
    mc_rules::consumables::consume_ticks(&c)
}

/// The UHC healing items' nutrition and saturation, straight from
/// `Items`'s `food(...)` calls.
#[test]
fn the_uhc_food_table_is_vanilla() {
    // (item, nutrition, saturation the bar gains = n * modifier * 2)
    let cases: &[(&str, i32, f32)] = &[
        // (item, nutrition, saturation modifier)
        ("minecraft:golden_apple", 4, 1.2),
        ("minecraft:enchanted_golden_apple", 4, 1.2),
        ("minecraft:golden_carrot", 6, 1.2),
        ("minecraft:cooked_beef", 8, 0.8),
        ("minecraft:cooked_porkchop", 8, 0.8),
        ("minecraft:cooked_mutton", 6, 0.8),
        ("minecraft:cooked_chicken", 6, 0.6),
        ("minecraft:cooked_rabbit", 5, 0.6),
        ("minecraft:cooked_cod", 5, 0.6),
        ("minecraft:bread", 5, 0.6),
        ("minecraft:baked_potato", 5, 0.6),
        ("minecraft:apple", 4, 0.3),
        ("minecraft:carrot", 3, 0.6),
        ("minecraft:beef", 3, 0.3),
        ("minecraft:porkchop", 3, 0.3),
        ("minecraft:chicken", 2, 0.3),
        ("minecraft:melon_slice", 2, 0.3),
        ("minecraft:sweet_berries", 2, 0.1),
        ("minecraft:glow_berries", 2, 0.1),
        ("minecraft:cod", 2, 0.1),
        ("minecraft:cookie", 2, 0.1),
        ("minecraft:mushroom_stew", 6, 0.6),
        ("minecraft:rabbit_stew", 10, 0.6),
        ("minecraft:beetroot_soup", 6, 0.6),
        ("minecraft:dried_kelp", 1, 0.3),
    ];
    for (item, nutrition, modifier) in cases {
        let (n, sat, _) = props(item);
        assert_eq!(n, *nutrition, "{item} nutrition");
        // `FoodConstants.saturationByModifier(nutrition, modifier)` =
        // `nutrition * modifier * 2` — the saturation the bar gains.
        let want = *nutrition as f32 * modifier * 2.0;
        assert!(
            (sat - want).abs() < 1e-6,
            "{item} saturation (got {sat}, want {want})"
        );
    }
}

/// The always-edible set: golden apples and chorus fruit are eaten at full
/// hunger, everything else is not (`FoodProperties.canAlwaysEat`).
#[test]
fn only_the_always_eat_foods_ignore_a_full_hunger_bar() {
    let always = [
        "minecraft:golden_apple",
        "minecraft:enchanted_golden_apple",
        "minecraft:chorus_fruit",
    ];
    for item in always {
        assert!(props(item).2, "{item} is always edible");
    }
    for item in [
        "minecraft:bread",
        "minecraft:cooked_beef",
        "minecraft:apple",
        "minecraft:golden_carrot",
        "minecraft:mushroom_stew",
    ] {
        assert!(!props(item).2, "{item} needs hunger");
    }
}

/// The eat duration: most foods take 32 ticks, the dried kelp 16
/// (`Consumable`'s `consume_seconds`, `Items`'s `.consumeSeconds`).
#[test]
fn the_eat_timings_are_vanilla() {
    for item in [
        "minecraft:bread",
        "minecraft:golden_apple",
        "minecraft:cooked_beef",
        "minecraft:apple",
    ] {
        assert_eq!(eat_ticks(item), 32, "{item} takes 1.6 s to eat");
    }
    assert_eq!(eat_ticks("minecraft:dried_kelp"), 16, "dried kelp is the fast food");
}

/// Chorus fruit teleports 8 blocks: `ChorusFruitItem` tries 16 random offsets
/// inside a 16x16 box (`ChorusFruitItem`'s `TELEPORT_RANGE` loop).
/// Chorus fruit's teleport: `ChorusFruitItem` tries 16 random offsets within
/// ±16 blocks (`ChorusFruitItem`), and the `consume_effects` driver in
/// `gameplay::consumables` reads those two constants.
#[test]
fn chorus_fruit_is_an_always_eat_teleporter() {
    let (nutrition, _sat, always) = props("minecraft:chorus_fruit");
    assert!(always, "chorus fruit is edible at full hunger");
    assert_eq!(nutrition, 4, "chorus fruit restores 4");
    // `TeleportRandomlyConsumeEffect`'s attempt budget
    // (`TeleportRandomlyConsumeEffect`), which the chorus fruit's
    // consume effect runs.
    assert_eq!(
        mc_rules::consumables::TELEPORT_RANDOMLY_ATTEMPTS, 16,
        "the teleport attempt budget"
    );
}
