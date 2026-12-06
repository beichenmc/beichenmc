//! `PlayerAdvancements` listens per trigger kind by `(tree index, criterion ordinal)`. The ordinal is the
//! criterion's position in `AdvancementNode::triggers` (name order), so the listener order and the
//! criteria handed back by `matching` must be exactly what the name-keyed listeners gave.

use mc_advancements::{AdvancementTree, PlayerAdvancements, TriggerKind};

fn tree() -> &'static AdvancementTree {
    AdvancementTree::vanilla().expect("vanilla advancement data parses")
}

#[test]
fn matching_yields_open_criteria_in_tree_then_name_order() {
    let tree = tree();
    let pa = PlayerAdvancements::new(tree);
    let hits = pa.matching(tree, TriggerKind::InventoryChanged, |_| true);
    assert!(!hits.is_empty(), "a fresh player listens to inventory_changed criteria");
    assert_eq!(hits.len(), pa.listener_count(TriggerKind::InventoryChanged));
    let mut sorted = hits.clone();
    sorted.sort_unstable();
    assert_eq!(hits, sorted, "vanilla order: tree index, then criterion name");
    for (idx, name) in &hits {
        assert!(tree.node(*idx).trigger(name).is_some(), "{name} is a criterion of node {idx}");
    }
}

#[test]
fn trigger_lookup_by_name_matches_list_position() {
    let tree = tree();
    for i in 0..tree.len() {
        let node = tree.node(i);
        for (pos, (name, inst)) in node.triggers.iter().enumerate() {
            let by_name = node.trigger(name).expect("every criterion is found by name");
            assert_eq!(by_name.kind, inst.kind, "{} {name} at {pos}", node.id);
        }
        assert!(node.trigger("no_such_criterion").is_none());
    }
}

#[test]
fn awarding_every_criterion_closes_the_listeners_of_that_advancement() {
    let tree = tree();
    let mut pa = PlayerAdvancements::new(tree);
    let (idx, _) = pa.matching(tree, TriggerKind::InventoryChanged, |_| true)[0];
    let names: Vec<String> = tree.node(idx).triggers.iter().map(|(n, _)| n.clone()).collect();
    let before = pa.listener_count(TriggerKind::InventoryChanged);
    for name in &names {
        pa.award(tree, idx, name, 0);
    }
    let after = pa.matching(tree, TriggerKind::InventoryChanged, |_| true);
    assert!(after.iter().all(|(i, _)| *i != idx), "a done advancement listens to nothing");
    assert!(pa.listener_count(TriggerKind::InventoryChanged) < before);
}

#[test]
fn recipe_index_preserves_open_matching_order_and_skips_unrelated_listeners() {
    use mc_advancements::Conditions;

    let recipe = "minecraft:chest";
    let tree = tree();
    let mut pa = PlayerAdvancements::new(tree);
    let expected = pa.matching(tree, TriggerKind::RecipeUnlocked, |inst| {
        matches!(&inst.conditions, Conditions::RecipeUnlocked { recipes, .. } if recipes.iter().any(|r| r == recipe))
    });
    assert!(!expected.is_empty());
    let mut visited = 0;
    let indexed = pa.matching_recipe(tree, recipe, |_| {
        visited += 1;
        true
    });
    assert_eq!(indexed, expected);
    assert_eq!(visited, expected.len(), "unrelated listeners never reach the predicate");
    assert!(pa.matching_recipe(tree, "minecraft:no_such_recipe", |_| panic!("unrelated listener")).is_empty());

    let (idx, criterion) = expected[0];
    assert!(pa.award(tree, idx, criterion, 0).granted);
    assert_eq!(pa.matching_recipe(tree, recipe, |_| true), expected[1..]);
    assert!(pa.revoke(tree, idx, criterion));
    assert_eq!(pa.matching_recipe(tree, recipe, |_| true), expected);
}
