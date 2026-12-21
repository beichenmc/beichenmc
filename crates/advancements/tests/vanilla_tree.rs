//! The embedded vanilla 26.3 advancement set: every file parses, and the tree has vanilla's
//! roots, parents and layout invariants.

use mc_advancements::{Advancement, AdvancementTree, ADVANCEMENTS, VANILLA_TRIGGERS};

/// `data/minecraft/advancement/**/*.json` file count in 26.4 (26.3 had 1866).
const VANILLA_FILES: usize = 1919;
/// `recipes/**` files (all but the tab root), 26.3 had 1739.
const VANILLA_RECIPES: usize = 1791;
/// `data/minecraft/advancement/**` files that carry a `display` block (story/nether/end/adventure/husbandry).
const VANILLA_DISPLAYED: usize = 127;

fn tree() -> &'static AdvancementTree {
    AdvancementTree::vanilla().expect("vanilla advancement data parses")
}

#[test]
fn every_vanilla_file_parses() {
    assert_eq!(ADVANCEMENTS.len(), VANILLA_FILES, "embedded advancement count");
    let entries = mc_advancements::vanilla_entries().expect("every vanilla advancement parses");
    assert_eq!(entries.len(), VANILLA_FILES);
    assert_eq!(tree().len(), VANILLA_FILES);
}

#[test]
fn trigger_registry_has_vanilla_58() {
    // `CriteriaTriggers` registers 58 trigger types.
    assert_eq!(VANILLA_TRIGGERS.len(), 58);
    let mut sorted = VANILLA_TRIGGERS.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), 58, "trigger names are unique");
}

#[test]
fn every_criterion_predicate_parses() {
    // A criterion whose predicates the loot parser rejects loads as unmodelled (it never fires).
    // Every vanilla predicate parses now: the `location` biome and structure checks, the
    // `jukebox_playable` item predicate, the lightning and spyglass `type_specific` keys, the
    // `banner_patterns`/`item_name` components and the mob `components`/`damage` equipment.
    let t = tree();
    let mut unmodelled = Vec::new();
    for n in t.iter() {
        for (name, inst) in &n.triggers {
            if let Some(reason) = &inst.unmodelled {
                unmodelled.push(format!("{}:{name}: {reason}", n.id));
            }
        }
    }
    assert!(unmodelled.is_empty(), "criteria with unparsed predicates: {unmodelled:#?}");
}

#[test]
fn roots_are_the_six_vanilla_tabs() {
    let t = tree();
    let mut roots: Vec<&str> = t.roots().iter().map(|&i| t.node(i).id.as_str()).collect();
    roots.sort_unstable();
    assert_eq!(
        roots,
        [
            "minecraft:adventure/root",
            "minecraft:end/root",
            "minecraft:husbandry/root",
            "minecraft:nether/root",
            "minecraft:recipes/root",
            "minecraft:story/root",
        ]
    );
    for &r in t.roots() {
        assert!(t.node(r).parent.is_none(), "{} is a root", t.node(r).id);
        assert!(t.node(r).advancement.is_root());
    }
}

#[test]
fn parents_match_vanilla() {
    let t = tree();
    let parent_of = |id: &str| -> Option<&str> {
        let n = t.get(id).unwrap_or_else(|| panic!("{id} missing"));
        n.parent.map(|p| t.node(p).id.as_str())
    };
    assert_eq!(parent_of("minecraft:story/mine_stone"), Some("minecraft:story/root"));
    assert_eq!(parent_of("minecraft:nether/return_to_sender"), Some("minecraft:nether/root"));
    assert_eq!(parent_of("minecraft:end/kill_dragon"), Some("minecraft:end/root"));
    assert_eq!(parent_of("minecraft:recipes/brewing/golden_carrot"), Some("minecraft:recipes/root"));
    assert_eq!(parent_of("minecraft:adventure/kill_a_mob"), Some("minecraft:adventure/root"));
    assert_eq!(parent_of("minecraft:husbandry/tame_an_animal"), Some("minecraft:husbandry/root"));
    assert_eq!(parent_of("minecraft:story/root"), None);
}

#[test]
fn tab_child_counts_match_vanilla() {
    let t = tree();
    let count = |id: &str| t.get(id).unwrap().children.len();
    assert_eq!(count("minecraft:story/root"), 1);
    assert_eq!(count("minecraft:nether/root"), 8);
    assert_eq!(count("minecraft:end/root"), 1);
    assert_eq!(count("minecraft:adventure/root"), 18);
    assert_eq!(count("minecraft:husbandry/root"), 13);
    assert_eq!(count("minecraft:recipes/root"), VANILLA_RECIPES);
}

#[test]
fn recipe_unlock_advancements_reward_their_recipe() {
    // `recipes/<category>/<name>`: hidden from the GUI, rewarding one recipe (`golden_carrot` →
    // `minecraft:golden_carrot`), requirements `has_the_recipe` OR-ed with an ingredient.
    let t = tree();
    let mut seen = 0;
    for n in t.iter() {
        if !n.id.starts_with("minecraft:recipes/") || n.id == "minecraft:recipes/root" {
            continue;
        }
        seen += 1;
        assert!(n.advancement.display.is_none(), "{} has no display", n.id);
        assert_eq!(n.advancement.rewards.recipes.len(), 1, "{} rewards one recipe", n.id);
    }
    assert_eq!(seen, VANILLA_RECIPES);
    let gc = t.get("minecraft:recipes/brewing/golden_carrot").unwrap();
    assert_eq!(gc.advancement.rewards.recipes, vec!["minecraft:golden_carrot".to_string()]);
}

#[test]
fn displayed_advancements_are_laid_out() {
    let t = tree();
    let displayed: Vec<_> = t.iter().filter(|n| n.advancement.display.is_some()).collect();
    assert_eq!(displayed.len(), VANILLA_DISPLAYED);
    for &r in t.roots() {
        let node = t.node(r);
        if node.advancement.display.is_none() {
            continue;
        }
        // Grid column = number of displayed proper ancestors (`TreeNodePosition` depth). Hidden
        // nodes are transparent: their displayed descendants sit one column under the nearest
        // displayed ancestor.
        let mut stack = vec![(r, 0i32)];
        let mut min_y = f32::INFINITY;
        while let Some((i, depth)) = stack.pop() {
            let n = t.node(i);
            let d = n.advancement.display.as_ref().unwrap();
            assert!(d.x.is_finite() && d.y.is_finite(), "{} placed", n.id);
            assert_eq!(d.x as i32, depth, "{} column", n.id);
            min_y = min_y.min(d.y);
            let mut pending: Vec<usize> = n.children.clone();
            while let Some(c) = pending.pop() {
                if t.node(c).advancement.display.is_some() {
                    stack.push((c, depth + 1));
                } else {
                    pending.extend(t.node(c).children.iter().copied());
                }
            }
        }
        assert!(min_y >= 0.0, "{} tab starts at y >= 0 (got {min_y})", node.id);
    }
}

#[test]
fn layout_is_deterministic() {
    let a = AdvancementTree::build(mc_advancements::vanilla_entries().unwrap()).unwrap();
    let b = AdvancementTree::build(mc_advancements::vanilla_entries().unwrap()).unwrap();
    for n in a.iter() {
        let other = b.get(&n.id).unwrap();
        assert_eq!(n.advancement, other.advancement, "{} identical", n.id);
    }
}

#[test]
fn rejects_unknown_trigger_and_unreferenced_criterion() {
    let unknown = serde_json::json!({
        "criteria": {"x": {"trigger": "minecraft:not_a_trigger"}}
    });
    let err = Advancement::from_json(&unknown).unwrap_err();
    assert!(err.0.contains("unknown trigger"), "{err}");

    let mismatch = serde_json::json!({
        "criteria": {"a": {"trigger": "minecraft:impossible"}},
        "requirements": [["b"]]
    });
    let err = Advancement::from_json(&mismatch).unwrap_err();
    assert!(err.0.contains("did not exactly match"), "{err}");

    let empty = serde_json::json!({"criteria": {}});
    assert!(Advancement::from_json(&empty).is_err());
}

#[test]
fn defaults_follow_vanilla_codec() {
    // `DisplayInfo.CODEC` defaults: frame task, show_toast/announce_to_chat true, hidden false;
    // `AdvancementRewards.EMPTY`; requirements default to allOf(criteria).
    let v = serde_json::json!({
        "criteria": {"a": {"trigger": "minecraft:impossible"}, "b": {"trigger": "minecraft:impossible"}},
        "display": {
            "icon": {"id": "minecraft:stone"},
            "title": {"translate": "t"},
            "description": {"translate": "d"}
        }
    });
    let adv = Advancement::from_json(&v).unwrap();
    let d = adv.display.as_ref().unwrap();
    assert_eq!(d.frame, mc_advancements::AdvancementType::Task);
    assert!(d.show_toast && d.announce_to_chat && !d.hidden);
    assert_eq!(d.icon.count, 1);
    assert_eq!(adv.rewards, Default::default());
    assert_eq!(adv.requirements.groups, vec![vec!["a".to_string()], vec!["b".to_string()]]);
    assert!(adv.parent.is_none());
}

#[test]
fn display_accepts_literal_and_styled_text_components() {
    let v = serde_json::json!({
        "criteria": {"a": {"trigger": "minecraft:impossible"}},
        "display": {
            "icon": {"id": "minecraft:cookie"},
            "title": {"text": "Custom Tab", "color": "gold", "bold": true},
            "description": "Plain description"
        }
    });
    let adv = Advancement::from_json(&v).expect("styled display parses");
    let d = adv.display.as_ref().unwrap();
    assert_eq!(d.title.to_plain(), "Custom Tab");
    assert_eq!(d.description.to_plain(), "Plain description");
}

/// Every criterion of the vanilla tree whose trigger the server never raises: a registry key the
/// port does not model (an `Unmodelled` criterion with no predicate reason) or a criterion whose
/// predicates the loot parser rejects (`TriggerInstance::unmodelled`).
fn blocking_triggers(n: &mc_advancements::AdvancementNode) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    for (name, inst) in &n.triggers {
        let key = n.advancement.criteria.get(name).map(|c| c.trigger.clone()).unwrap_or_default();
        if inst.unmodelled.is_some() {
            missing.push(format!("{key} (predicate)"));
        } else if !inst.kind.is_listened() {
            missing.push(key);
        }
    }
    missing.sort();
    missing.dedup();
    missing
}

/// How many of the 1688 vanilla advancements are fully obtainable: every criterion has a wired
/// trigger — a modelled kind wired for dispatch (`TriggerKind::is_listened`) whose predicates
/// parse. This is the registry-level check; a kind can be dispatchable while its server call site
/// is still missing (reported by the server-side worker).
/// 1865 of 1866 are; the 1 that is not is `recipes/root` (`impossible`). `bullseye` became
/// obtainable when `target_hit` was ported (`TargetBlockTrigger`, 2026-10-24);
/// `crafters_crafting_crafters` became obtainable when `crafter_recipe_crafted` was wired
/// (`CrafterBlock`, 2026-11-09).
/// `spear_many_mobs` is obtainable: the spear charge raises `spear_mobs` (`KineticWeapon`,
/// `gameplay/spear.rs`). `hero_of_the_village` is obtainable: the raid victory trigger (`Raid`) is wired.
#[test]
fn fully_obtainable_advancements() {
    let t = tree();
    let mut obtainable = 0;
    let mut blocked: Vec<(String, Vec<String>)> = Vec::new();
    for n in t.iter() {
        let missing = blocking_triggers(n);
        if missing.is_empty() {
            obtainable += 1;
        } else {
            blocked.push((n.id.clone(), missing));
        }
    }
    // 26.4: 1919 files, 1 blocked by `minecraft:impossible` (`blocked` below).
    assert_eq!(obtainable, 1918, "fully obtainable advancements");
    assert_eq!(blocked.len(), 1, "blocked advancements");
    assert_eq!(
        blocked,
        vec![
            // `adventure/bullseye` (`target_hit`) is obtainable since the 2026-10-24 port, and
            // `adventure/crafters_crafting_crafters` since the 2026-11-09 crafter trigger port.
            ("minecraft:recipes/root".to_string(), vec!["minecraft:impossible".to_string()]),
        ],
    );
}

