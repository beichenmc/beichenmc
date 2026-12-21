//! `/clear` and `execute if|unless items` through the server, with every form of the
//! `ItemPredicateArgument` grammar (`ComponentPredicateParser`): `*`, `id`, `#tag`,
//! `!`, `|`, `,`, bare components, `count`, and component `=` values. The messages are the
//! vanilla `en_us` strings (`ClearInventoryCommands`, `ExecuteCommand`).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ClearCmd";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Ten stone and five dirt, the stock most cases start from.
fn stocked() -> (TestServer, FakeClient) {
    let (mut srv, c) = boot();
    srv.give(N, "stone", 10);
    srv.give(N, "dirt", 5);
    (srv, c)
}

#[test]
fn clear_removes_the_named_item_and_reports_the_count() {
    let (mut srv, _c) = stocked();
    let out = srv.cmd(&format!("clear {N} minecraft:stone"));
    assert!(out.contains("Removed 10 item(s) from player ClearCmd"), "{out}");
    let out = srv.cmd(&format!("clear {N} minecraft:stone"));
    assert!(out.contains("No items were found on player ClearCmd"), "{out}");
    // Dirt was not part of the predicate.
    let out = srv.cmd(&format!("clear {N} minecraft:dirt"));
    assert!(out.contains("Removed 5 item(s) from player ClearCmd"), "{out}");
}

#[test]
fn clear_without_an_item_argument_clears_everything() {
    let (mut srv, _c) = stocked();
    let out = srv.cmd(&format!("clear {N}"));
    assert!(out.contains("Removed 15 item(s) from player ClearCmd"), "{out}");
    assert!(srv.cmd(&format!("clear {N}")).contains("No items were found on player ClearCmd"));
}

#[test]
fn max_count_is_a_budget_shared_across_the_slots_and_zero_only_counts() {
    let (mut srv, _c) = boot();
    srv.give(N, "stone", 74); // 64 + 10 across two stacks
    let out = srv.cmd(&format!("clear {N} minecraft:stone 0"));
    assert!(out.contains("Found 74 matching item(s) on player ClearCmd"), "{out}");
    let out = srv.cmd(&format!("clear {N} minecraft:stone 20"));
    assert!(out.contains("Removed 20 item(s) from player ClearCmd"), "{out}");
    let out = srv.cmd(&format!("clear {N} minecraft:stone 0"));
    assert!(out.contains("Found 54 matching item(s) on player ClearCmd"), "{out}");
}

#[test]
fn clear_test_mode_counts_without_removing() {
    let (mut srv, _c) = stocked();
    let out = srv.cmd(&format!("clear {N} minecraft:stone 0"));
    assert!(out.contains("Found 10 matching item(s) on player ClearCmd"), "{out}");
    assert!(srv.cmd(&format!("clear {N} minecraft:stone")).contains("Removed 10 item(s)"));
}

#[test]
fn clear_feedback_names_only_the_targets_that_matched() {
    let (mut srv, _c) = boot();
    let mut other = FakeClient::connect(&mut srv, "ClearOther");
    srv.tp("ClearOther", 0.5, 201.0, 0.5);
    other.sync(&mut srv, 4);
    srv.give(N, "stone", 10);
    // `CommandResponseTracker.NON_ZERO` (`ClearInventoryCommands`): the one target that
    // matched is named, even with two targets.
    let out = srv.cmd("clear @a minecraft:stone");
    assert!(out.contains("Removed 10 item(s) from player ClearCmd"), "{out}");
    // `CommandResponseTracker.ANY` on the zero path: the target count.
    let out = srv.cmd("clear @a minecraft:stone");
    assert!(out.contains("No items were found on 2 players"), "{out}");
    srv.give(N, "stone", 3);
    srv.give("ClearOther", "stone", 4);
    let out = srv.cmd("clear @a minecraft:stone 0");
    assert!(out.contains("Found 7 matching item(s) on 2 players"), "{out}");
}

#[test]
fn star_and_tag_select_by_type() {
    let (mut srv, _c) = boot();
    srv.give(N, "oak_log", 3);
    srv.give(N, "stone", 2);
    assert!(srv.cmd(&format!("clear {N} #minecraft:logs")).contains("Removed 3 item(s)"));
    assert!(srv.cmd(&format!("clear {N} *")).contains("Removed 2 item(s)"));
}

#[test]
fn negation_and_alternatives_join_tests_inside_brackets() {
    let (mut srv, _c) = stocked();
    // `!count=10` keeps the stone; `count=10|count=5` then takes what is left.
    assert!(srv.cmd(&format!("clear {N} *[!count=10]")).contains("Removed 5 item(s)"));
    assert!(srv.cmd(&format!("clear {N} *[count=10|count=5]")).contains("Removed 10 item(s)"));
    srv.give(N, "stone", 10);
    srv.give(N, "dirt", 5);
    // `|` and `!` only join tests: a type cannot be an alternative or negated.
    let out = srv.cmd(&format!("clear {N} minecraft:stone|minecraft:dirt"));
    assert!(!out.contains("Removed"), "{out}");
    let out = srv.cmd(&format!("clear {N} !minecraft:stone"));
    assert!(!out.contains("Removed"), "{out}");
    assert!(srv.cmd(&format!("clear {N} *[count=10|count=5]")).contains("Removed 15 item(s)"));
}

#[test]
fn count_bounds_and_and_conditions_select_by_stack_size() {
    let (mut srv, _c) = stocked();
    // Exact count: stone holds 10, dirt 5.
    assert!(srv.cmd(&format!("clear {N} *[count=10]")).contains("Removed 10 item(s)"));
    // Bounds: the remaining dirt (5) is at most 5, and nothing is at least 6.
    assert!(srv.cmd(&format!("clear {N} *[count={{min:6}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[count={{max:5}}]")).contains("Removed 5 item(s)"));
}

#[test]
fn comma_conditions_are_anded_and_bang_negates_a_count() {
    let (mut srv, _c) = stocked();
    assert!(srv.cmd(&format!("clear {N} *[count=10,minecraft:max_stack_size=16]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[count=10,minecraft:max_stack_size=64]")).contains("Removed 10 item(s)"));
    assert!(srv.cmd(&format!("clear {N} *[!count=10]")).contains("Removed 5 item(s)"));
}

#[test]
fn bare_component_tests_presence_including_item_defaults() {
    let (mut srv, _c) = stocked();
    srv.give(N, "iron_sword", 1);
    // Every item has a default max stack size; only the sword has a max damage.
    assert!(srv.cmd(&format!("clear {N} *[minecraft:max_damage]")).contains("Removed 1 item(s)"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:max_stack_size]")).contains("Removed 15 item(s)"));
}

#[test]
fn component_equals_compares_the_decoded_value() {
    let (mut srv, _c) = stocked();
    assert!(srv.cmd(&format!("clear {N} *[minecraft:max_stack_size=16]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:max_stack_size=64]")).contains("Removed 15 item(s)"));
}

#[test]
fn unknown_names_and_malformed_values_fail_and_remove_nothing() {
    let (mut srv, _c) = stocked();
    assert!(srv.cmd(&format!("clear {N} minecraft:nope")).contains("Unknown item 'minecraft:nope'"));
    assert!(srv.cmd(&format!("clear {N} #minecraft:nope")).contains("Unknown item tag 'minecraft:nope'"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:nope=1]")).contains("Unknown item component 'minecraft:nope'"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:nope]")).contains("Unknown item component 'minecraft:nope'"));
    // Syntax errors are reported and nothing is removed.
    let out = srv.cmd(&format!("clear {N} *[!!count=1]"));
    assert!(!out.contains("Removed"), "{out}");
    let out = srv.cmd(&format!("clear {N} minecraft:stone["));
    assert!(!out.contains("Removed"), "{out}");
    assert!(srv.cmd(&format!("clear {N} minecraft:stone")).contains("Removed 10 item(s)"));
}

#[test]
fn execute_if_items_entity_counts_the_chosen_slot_range() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    srv.cmd(&format!("item replace entity {N} inventory.0 with minecraft:dirt 2"));
    srv.cmd(&format!("item replace entity {N} armor.head with minecraft:iron_helmet 1"));

    let out = srv.cmd(&format!("execute if items entity {N} hotbar.* minecraft:stone"));
    assert!(out.contains("Test passed. Count: 3"), "{out}");
    // Count 0 fails the tail-less `if`.
    let out = srv.cmd(&format!("execute if items entity {N} inventory.* minecraft:stone"));
    assert!(out.contains("Test failed"), "{out}");
    // `container.*` covers the hotbar and the main inventory.
    let out = srv.cmd(&format!("execute if items entity {N} container.* minecraft:dirt"));
    assert!(out.contains("Test passed. Count: 2"), "{out}");
    // `armor.*` spans the humanoid slots; the head holds the helmet.
    let out = srv.cmd(&format!("execute if items entity {N} armor.* minecraft:iron_helmet"));
    assert!(out.contains("Test passed. Count: 1"), "{out}");
    // `unless` passes on zero and fails with the count otherwise.
    let out = srv.cmd(&format!("execute unless items entity {N} hotbar.* minecraft:gold_ingot"));
    assert!(out.contains("Test passed"), "{out}");
    let out = srv.cmd(&format!("execute unless items entity {N} hotbar.* minecraft:stone"));
    assert!(out.contains("Test failed. Count: 3"), "{out}");
    // With `run`, the tail runs only when the condition holds.
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.* minecraft:stone run clear {N} minecraft:stone 0"));
    assert!(out.contains("Found 3 matching item(s) on player ClearCmd"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.* minecraft:gold_ingot run clear {N} minecraft:stone 0"));
    assert!(!out.contains("Found"), "{out}");
}

#[test]
fn execute_if_items_entity_applies_weapon_and_starred_predicates() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} weapon.mainhand with minecraft:iron_sword 1"));
    let out = srv.cmd(&format!("execute if items entity {N} weapon.* *[minecraft:max_damage]"));
    assert!(out.contains("Test passed. Count: 1"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} weapon.* *[!minecraft:max_damage]"));
    assert!(out.contains("Test failed"), "{out}");
}

#[test]
fn execute_if_items_block_counts_a_container_and_rejects_a_non_container() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 201 2 minecraft:chest");
    srv.cmd("item replace block 2 201 2 container.0 with minecraft:stone 4");
    let out = srv.cmd("execute if items block 2 201 2 container.* minecraft:stone");
    assert!(out.contains("Test passed. Count: 4"), "{out}");
    let out = srv.cmd("execute if items block 2 201 2 container.* minecraft:dirt");
    assert!(out.contains("Test failed"), "{out}");
    // The platform stone at y=200 is not a container.
    let out = srv.cmd("execute if items block 2 200 2 container.* minecraft:stone");
    assert!(out.contains("Source position 2, 200, 2 is not a container"), "{out}");
}

#[test]
fn damage_predicate_bounds_the_remaining_durability_and_the_damage() {
    // A damaged iron sword: max durability 250 (default), damage 10, so 240 durability left.
    let (mut srv, _c) = boot();
    srv.cmd(&format!("give {N} minecraft:iron_sword[minecraft:damage=10] 1"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:damage~{{durability:{{min:241}}}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:damage~{{damage:{{max:9}}}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:damage~{{durability:{{min:240}},damage:{{min:10}}}}]")).contains("Removed 1 item(s)"));
}

#[test]
fn custom_data_predicate_is_a_partial_match_and_empty_matches_everything() {
    let (mut srv, _c) = stocked();
    srv.cmd(&format!("give {N} minecraft:stick[minecraft:custom_data={{a:1,b:\"x\"}}] 1"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:custom_data~{{a:2}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:custom_data~{{a:1}}]")).contains("Removed 1 item(s)"));
    // The stock has no custom data: it counts as the empty compound, which every compound contains.
    assert!(srv.cmd(&format!("clear {N} *[!minecraft:custom_data~{{}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:custom_data~{{}}]")).contains("Removed 15 item(s)"));
}

#[test]
fn enchantments_predicate_matches_ids_and_levels() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("give {N} minecraft:diamond_sword[minecraft:enchantments={{\"minecraft:sharpness\":3}}] 1"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:enchantments~[{{enchantments:\"minecraft:looting\"}}]]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:enchantments~[{{enchantments:\"minecraft:sharpness\",levels:{{min:4}}}}]]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:enchantments~[{{enchantments:\"minecraft:sharpness\",levels:{{min:3}}}}]]")).contains("Removed 1 item(s)"));
}

#[test]
fn enchantments_predicate_without_ids_needs_an_enchantment_and_an_empty_list_needs_only_the_component() {
    let (mut srv, _c) = boot();
    srv.give(N, "stone", 2);
    srv.cmd(&format!("give {N} minecraft:diamond_sword[minecraft:enchantments={{\"minecraft:sharpness\":3}}] 1"));
    // The sword has a level-3 enchantment: a bounds-only predicate finds it.
    assert!(srv.cmd(&format!("clear {N} *[minecraft:enchantments~[{{levels:{{min:3}}}}]]")).contains("Removed 1 item(s)"));
    // Stone has no enchantments left to match, but it carries an empty default `enchantments`
    // component (items.json), which an empty predicate list matches as vanilla does.
    assert!(srv.cmd(&format!("clear {N} *[minecraft:enchantments~[{{enchantments:\"minecraft:sharpness\"}}]]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:enchantments~[]]")).contains("Removed 2 item(s)"));
}

#[test]
fn trim_predicate_matches_the_material_and_the_pattern() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("give {N} minecraft:iron_chestplate[minecraft:trim={{material:\"minecraft:gold\",pattern:\"minecraft:silence\"}}] 1"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:trim~{{material:\"minecraft:iron\"}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:trim~{{pattern:\"minecraft:silence\",material:\"minecraft:gold\"}}]")).contains("Removed 1 item(s)"));
}

#[test]
fn potion_contents_predicate_matches_one_potion_or_a_list() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("give {N} minecraft:potion[minecraft:potion_contents={{potion:\"minecraft:swiftness\"}}] 1"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:potion_contents~\"minecraft:healing\"]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:potion_contents~[\"minecraft:healing\",\"minecraft:swiftness\"]]")).contains("Removed 1 item(s)"));
}

#[test]
fn predicates_not_yet_implemented_and_malformed_values_are_reported_and_remove_nothing() {
    let (mut srv, _c) = stocked();
    srv.cmd(&format!("give {N} minecraft:music_disc_cat 1"));
    srv.cmd(&format!("give {N} minecraft:villager_spawn_egg[minecraft:villager/variant=\"minecraft:desert\"] 1"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:jukebox_playable~{{song:\"minecraft:13\"}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:jukebox_playable~{{song:\"minecraft:cat\"}}]")).contains("Removed 1 item(s)"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:villager/variant~\"minecraft:plains\"]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:villager/variant~[\"minecraft:plains\",\"minecraft:desert\"]]")).contains("Removed 1 item(s)"));
    let out = srv.cmd(&format!("clear {N} *[minecraft:damage~5]"));
    assert!(out.contains("Malformed 'minecraft:damage' predicate"), "{out}");
    let out = srv.cmd(&format!("clear {N} *[minecraft:custom_name~\"nope\"]"));
    assert!(out.contains("Unknown"), "{out}");
    assert!(srv.cmd(&format!("clear {N}")).contains("Removed 15 item(s)"));
}

/// `ItemEnchantments.CODEC` is `unboundedMap(Enchantment.CODEC, intRange(1,255))`
/// (`ItemEnchantments`): a flat id→level map. The `{levels:{…}}`
/// wrapper is the loot `EnchantmentPredicate` shape and vanilla's `/give`
/// rejects it, so an item it would have produced must not appear.
#[test]
fn give_rejects_the_levels_wrapper_and_out_of_range_levels() {
    let (mut srv, _c) = boot();
    let before = srv.cmd(&format!("clear {N} *"));
    let wrapped = srv.cmd(&format!(
        "give {N} minecraft:diamond_pickaxe[enchantments={{levels:{{\"minecraft:silk_touch\":1}}}}] 1"
    ));
    assert!(wrapped.contains("levels"), "the wrapper is rejected: {wrapped}");
    let high = srv.cmd(&format!(
        "give {N} minecraft:diamond_pickaxe[enchantments={{\"minecraft:silk_touch\":256}}] 1"
    ));
    assert!(high.contains("255"), "level 256 is out of the codec's 1..255: {high}");
    // Neither rejected give left an item behind.
    let after = srv.cmd(&format!("clear {N} *"));
    assert_eq!(after.trim(), before.trim(), "the inventory is unchanged: {after}");
}
