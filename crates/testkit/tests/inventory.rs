//! inventory.js in-process: give counts, slot move via clicks, carried
//! (cursor) pickup+place, armor equip, tossStack drop + walk-back pickup.
//! Baseline `inventory.json`: give counts, move_slot 10, click_place
//! `3@20`, torso equip, drop→0→5.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "InvA";

#[test]
fn give_move_click_equip() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // --- give + count (baseline: 10 diamonds, 5 iron) ---
    srv.give(N, "diamond", 10);
    srv.give(N, "iron_ingot", 5);
    c.until(&mut srv, "diamonds and iron in the mirror", 3000, |c| {
        c.inv_count("diamond") == 10 && c.inv_count("iron_ingot") == 5
    });
    assert_eq!(c.inv_count("diamond"), 10, "client mirror");
    assert_eq!(srv.count_item(N, "diamond"), 10, "server view");
    assert_eq!(c.inv_count("iron_ingot"), 5);

    // --- moveSlotItem: move the diamond stack to flat slot 10 ---
    let src = c.inv_slot("diamond").expect("diamond in inv") as i16;
    c.move_slot(&mut srv, src, 10);
    assert_eq!(
        c.inv_slot("diamond"),
        Some(10),
        "diamond should sit at flat slot 10"
    );
    assert_eq!(c.inv_count("diamond"), 10, "stack preserved");

    // --- clickWindow pickup + place (baseline: gold at slot 20) ---
    srv.give(N, "gold_ingot", 3);
    c.until(&mut srv, "gold in the mirror", 3000, |c| c.inv_count("gold_ingot") == 3);
    let g = c.inv_slot("gold_ingot").expect("gold in inv") as i16;
    c.click(&mut srv, g);
    assert_eq!(
        c.carried_name(),
        Some("minecraft:gold_ingot"),
        "cursor should hold gold"
    );
    c.click(&mut srv, 20);
    let gold = c.inv_slot("gold_ingot");
    assert_eq!(gold, Some(20), "gold placed at flat 20, got {gold:?}");
    assert_eq!(c.inv_count("gold_ingot"), 3);

    // --- equip chestplate via clicks (baseline torso = diamond_chestplate) ---
    srv.give(N, "diamond_chestplate", 1);
    c.until(&mut srv, "chestplate in the mirror", 3000, |c| c.inv_slot("diamond_chestplate").is_some());
    c.equip_armor(&mut srv, "diamond_chestplate", 6);
    let torso = &srv.player(N).inventory.slots[6].0;
    assert_eq!(
        torso.as_ref().map(|s| s.item.name()),
        Some("minecraft:diamond_chestplate")
    );
}

#[test]
fn toss_drop_and_walkback_pickup() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.cmd("clear InvA");
    srv.give(N, "iron_ingot", 5);
    c.until(&mut srv, "iron in the mirror", 3000, |c| c.inv_count("iron_ingot") == 5);
    assert_eq!(c.inv_count("iron_ingot"), 5);

    let slot = c.inv_slot("iron_ingot").expect("iron") as i16;
    c.toss_stack(&mut srv, slot);
    assert_eq!(srv.count_item(N, "iron_ingot"), 0, "stack dropped");

    // A thrown item entity exists (drop_entity_spawned >= 1).
    assert!(!srv.item_entities().is_empty(), "no item entity after toss");

    // Walk onto it → 40-tick thrower pickup delay, then auto-collect.
    // Track the live position — the thrown item slides for ~10 ticks.
    for _ in 0..100 {
        let Some((_, dp)) = srv.item_entities().first().copied() else { break };
        c.move_to(&mut srv, dp.x, 201.0, dp.z, true);
        if srv.count_item(N, "iron_ingot") == 5 {
            break;
        }
    }
    assert_eq!(
        srv.count_item(N, "iron_ingot"),
        5,
        "dropped stack never picked back up"
    );
}

/// `GiveCommand.run` splits the requested count into `min(maxStackSize,
/// remaining)` stacks (`GiveCommand`): a max-stack-1 item occupies
/// one slot per unit, a stackable one fills whole stacks first. An
/// over-max stack in a single slot is a state vanilla never produces and
/// mineflayer's `transfer` then mis-counts.
#[test]
fn give_splits_by_max_stack_size() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "GivS");
    srv.tp("GivS", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.cmd("give GivS minecraft:potion 3");
    c.sync(&mut srv, 4);
    let potion_slots: Vec<&mc_protocol::item::Slot> = c
        .inv
        .iter()
        .filter(|s| s.0.as_ref().is_some_and(|i| i.item.name() == "minecraft:potion"))
        .collect();
    assert_eq!(potion_slots.len(), 3, "3 bottles → 3 slots, not one count-3 stack");
    for s in &potion_slots {
        assert_eq!(s.0.as_ref().unwrap().count, 1, "max_stack_size 1 respected");
    }
    assert_eq!(srv.count_item("GivS", "potion"), 3);

    srv.cmd("give GivS minecraft:stone 100");
    c.sync(&mut srv, 4);
    let stone: Vec<i32> = c
        .inv
        .iter()
        .filter_map(|s| s.0.as_ref().filter(|i| i.item.name() == "minecraft:stone").map(|i| i.count))
        .collect();
    assert_eq!(stone.len(), 2, "100 stone → 64 + 36");
    assert_eq!(stone.iter().sum::<i32>(), 100);
    assert!(stone.iter().all(|n| *n <= 64), "no over-max stack: {stone:?}");
}
