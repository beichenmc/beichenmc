//! `PlayerAdvancements` over the vanilla tree: award/revoke, the flushed update, the save file
//! round trip, and the selected tab.

use mc_advancements::{AdvancementTree, PlayerAdvancements};

const NOW: i64 = 1_792_218_605_000;

fn tree() -> &'static AdvancementTree {
    AdvancementTree::vanilla().expect("vanilla advancement data parses")
}

fn idx(t: &AdvancementTree, id: &str) -> usize {
    t.index_of(id).unwrap_or_else(|| panic!("{id} missing"))
}

#[test]
fn award_completes_root_and_flushes_a_reset_packet() {
    let t = tree();
    let root = idx(t, "minecraft:story/root");
    let mut pa = PlayerAdvancements::new(t);

    // A fresh player has nothing visible, so the first flush sends nothing (vanilla only sends a
    // packet with progress, additions or removals), but it still consumes the first-packet flag.
    assert!(pa.flush_dirty(t, true).is_none());
    assert!(pa.flush_dirty(t, true).is_none(), "nothing dirty, nothing sent");

    let out = pa.award(t, root, "crafting_table", NOW);
    assert!(out.granted && out.completed);
    assert!(pa.is_done(t, root));
    assert!(!pa.award(t, root, "crafting_table", NOW).granted, "second grant is a no-op");

    let upd = pa.flush_dirty(t, true).expect("completed root changes the packet");
    assert!(!upd.reset, "the reset flag was consumed by the empty first flush");
    assert!(upd.added.contains(&root), "a done root is shown");
    assert!(upd.progress.iter().any(|(id, p)| id == "minecraft:story/root" && p.is_criterion_done("crafting_table")));
    assert!(pa.is_visible("minecraft:story/root"));
    // The root's child is one step ahead of a done root, so it is shown too.
    assert!(pa.is_visible("minecraft:story/mine_stone"));
    assert!(pa.flush_dirty(t, true).is_none());
}

#[test]
fn revoke_hides_the_tab_again() {
    let t = tree();
    let root = idx(t, "minecraft:story/root");
    let mut pa = PlayerAdvancements::new(t);
    pa.flush_dirty(t, true);
    pa.award(t, root, "crafting_table", NOW);
    pa.flush_dirty(t, true);

    assert!(pa.revoke(t, root, "crafting_table"));
    assert!(!pa.is_done(t, root));
    assert!(!pa.revoke(t, root, "crafting_table"), "not done any more");
    let upd = pa.flush_dirty(t, false).expect("revoke is a change");
    assert!(upd.removed.contains(&"minecraft:story/root".to_string()));
    assert!(!pa.is_visible("minecraft:story/root"));
    assert!(!upd.show_advancements);
}

#[test]
fn save_file_round_trips_done_criteria_with_data_version() {
    let t = tree();
    let root = idx(t, "minecraft:story/root");
    let mine = idx(t, "minecraft:story/mine_stone");
    let mut pa = PlayerAdvancements::new(t);
    pa.award(t, root, "crafting_table", NOW);
    pa.award(t, mine, "get_stone", NOW + 5_000);

    let text = serde_json::to_string_pretty(&pa.to_save(t, 4_000)).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["DataVersion"], serde_json::json!(4_000));
    assert_eq!(value["minecraft:story/root"]["done"], serde_json::json!(true));
    assert_eq!(value["minecraft:story/root"]["criteria"]["crafting_table"], serde_json::json!("2026-10-17 06:30:05 +0000"));

    let back = PlayerAdvancements::from_save(t, &value).unwrap();
    assert!(back.is_done(t, root));
    assert!(back.is_done(t, mine));
    assert_eq!(
        back.progress("minecraft:story/mine_stone").unwrap().criterion("get_stone").unwrap().obtained,
        Some(NOW + 5_000)
    );
    // Unknown ids and DataVersion are skipped; untouched advancements are not saved.
    let untouched = idx(t, "minecraft:story/upgrade_tools");
    assert!(back.progress("minecraft:story/upgrade_tools").is_none());
    assert!(!back.is_done(t, untouched));
}

#[test]
fn unknown_advancement_ids_in_save_are_dropped() {
    let t = tree();
    let v = serde_json::json!({
        "DataVersion": 4000,
        "minecraft:not/real": {"criteria": {"x": "2026-10-17 06:30:05 +0000"}, "done": true}
    });
    let pa = PlayerAdvancements::from_save(t, &v).unwrap();
    assert!(pa.progress("minecraft:not/real").is_none());
}

#[test]
fn selected_tab_only_accepts_displayed_roots() {
    let t = tree();
    let root = idx(t, "minecraft:story/root");
    let child = idx(t, "minecraft:story/mine_stone");
    let mut pa = PlayerAdvancements::new(t);
    assert_eq!(pa.set_selected_tab(t, Some(child)), None, "a child is not a tab");
    assert_eq!(pa.set_selected_tab(t, Some(root)), Some(Some("minecraft:story/root".to_string())));
    assert_eq!(pa.set_selected_tab(t, Some(root)), None, "unchanged");
    assert_eq!(pa.selected_tab(), Some("minecraft:story/root"));
    assert_eq!(pa.set_selected_tab(t, None), Some(None), "closing the tab is a change");
}

#[test]
fn award_on_a_multi_criterion_advancement_completes_only_at_requirements() {
    let t = tree();
    // minecraft:recipes/brewing/golden_carrot: requirements [["has_the_recipe","has_gold_nugget"]].
    let gc = idx(t, "minecraft:recipes/brewing/golden_carrot");
    let mut pa = PlayerAdvancements::new(t);
    let first = pa.award(t, gc, "has_gold_nugget", NOW);
    assert!(first.granted && first.completed, "either criterion of an OR set completes it");
    let again = pa.award(t, gc, "has_the_recipe", NOW);
    assert!(again.granted && !again.completed, "already done: granted but not a new completion");
}

#[test]
fn consume_item_advancement_accepts_styled_custom_name_component() {
    let adv_json = serde_json::json!({
        "criteria": {
            "by_data": {
                "trigger": "minecraft:consume_item",
                "conditions": {
                    "item": {
                        "items": "minecraft:cookie",
                        "predicates": {
                            "minecraft:custom_data": { "event": "cookie" }
                        }
                    }
                }
            },
            "by_name": {
                "trigger": "minecraft:consume_item",
                "conditions": {
                    "item": {
                        "items": "minecraft:cookie",
                        "components": {
                            "minecraft:custom_name": {
                                "text": "Golden Cookie",
                                "color": "gold",
                                "bold": true,
                                "italic": false
                            }
                        }
                    }
                }
            }
        },
        "requirements": [["by_data", "by_name"]],
        "rewards": { "function": "test:consume/cookie" }
    });
    let adv = mc_advancements::Advancement::from_json(&adv_json).expect("advancement parses");
    let (built, warnings) = AdvancementTree::build_lenient(vec![("test:ate_cookie".into(), adv)]);
    assert!(warnings.is_empty(), "expected zero warnings, got {warnings:?}");
    assert!(built.get("test:ate_cookie").is_some());
}
