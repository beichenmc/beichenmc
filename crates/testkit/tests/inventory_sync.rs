//! P4 regression: shift-click / armor / offhand-swap click sync
//! (InventoryMenu.quickMoveStack routing + stateId/hash sync).
//!
//! Vanilla anchors: `InventoryMenu` (quick-move routing —
//! equipment goes ONLY to its own empty slot), `ServerGamePacketListenerImpl`
//! (remote claims before `broadcastChanges`; state-id check before the click).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "InvSync";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Item name in flat inventory slot `flat` of the client mirror.
fn item_at(c: &FakeClient, flat: usize) -> Option<&str> {
    c.inv.get(flat).and_then(|s| s.0.as_ref()).map(|s| s.item.name())
}

/// Shift-clicking a tool must move it within main/hotbar, never to the
/// offhand or an armor slot (the reported "pickaxe in offhand + ghost in
/// main inventory" bug was the blind first-empty-armor/offhand scan).
#[test]
fn shift_click_tool_hotbar_to_main() {
    let (mut srv, mut c) = boot();
    srv.give(N, "diamond_pickaxe", 1);
    c.until(&mut srv, "pickaxe in inventory", 400, |c| c.inv_slot("diamond_pickaxe").is_some());
    let src = c.inv_slot("diamond_pickaxe").expect("pickaxe in inv") as i16;

    c.shift_click(&mut srv, src);
    // The move is two slot updates (source cleared, target filled) that can
    // land on different pumps: wait for the settled state.
    c.until(&mut srv, "pickaxe moved", 400, |c| {
        c.inv_count("diamond_pickaxe") == 1
            && c.inv_slot("diamond_pickaxe").is_some_and(|d| d != src as usize)
    });

    // Pickaxe still exactly once, and NOT in offhand/armor.
    assert_eq!(c.inv_count("diamond_pickaxe"), 1);
    assert!(
        c.inv[45].0.is_none(),
        "offhand must stay empty, got {:?}",
        c.inv[45].0.as_ref().map(|s| s.item.name())
    );
    for flat in 5..9 {
        assert!(
            c.inv[flat].0.is_none(),
            "armor flat {flat} must stay empty, got {:?}",
            c.inv[flat].0.as_ref().map(|s| s.item.name())
        );
    }
    let dst = c.inv_slot("diamond_pickaxe").expect("pickaxe still present");
    assert_ne!(dst, src as usize, "shift-click must move the tool");
    assert!(
        (9..45).contains(&dst),
        "pickaxe must stay in main/hotbar, got flat {dst}"
    );
    assert_eq!(c.carried.0, None, "shift-click leaves the cursor empty");
    assert_eq!(srv.find_slot(N, "diamond_pickaxe"), Some(dst));
}

/// Shift-clicking armor equips it into its OWN empty armor slot
/// (helmet → flat 5), not the first empty armor slot.
#[test]
fn shift_click_armor_to_own_slot() {
    let (mut srv, mut c) = boot();
    srv.give(N, "diamond_helmet", 1);
    srv.give(N, "diamond_chestplate", 1);
    c.until(&mut srv, "armor in inventory", 400, |c| {
        c.inv_slot("diamond_helmet").is_some() && c.inv_slot("diamond_chestplate").is_some()
    });

    let helm = c.inv_slot("diamond_helmet").expect("helmet in inv") as i16;
    c.shift_click(&mut srv, helm);
    c.until(&mut srv, "helmet equipped", 400, |c| item_at(c, 5) == Some("minecraft:diamond_helmet"));
    assert_eq!(
        c.inv[5].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:diamond_helmet"),
        "helmet must land in flat 5 (head)"
    );

    let chest = c.inv_slot("diamond_chestplate").expect("chestplate in inv") as i16;
    c.shift_click(&mut srv, chest);
    c.until(&mut srv, "chestplate equipped", 400, |c| item_at(c, 6) == Some("minecraft:diamond_chestplate"));
    assert_eq!(
        c.inv[6].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:diamond_chestplate"),
        "chestplate must land in flat 6 (chest)"
    );
    assert!(c.inv[45].0.is_none(), "offhand must stay empty");
}

/// Shift-clicking armor when its slot is occupied falls back to hotbar↔main,
/// never to a different armor slot or the offhand.
#[test]
fn shift_click_armor_occupied_falls_back() {
    let (mut srv, mut c) = boot();
    srv.give(N, "diamond_helmet", 1);
    c.until(&mut srv, "helmet in inventory", 400, |c| c.inv_slot("diamond_helmet").is_some());
    let helm = c.inv_slot("diamond_helmet").expect("helmet") as i16;
    c.shift_click(&mut srv, helm);
    c.until(&mut srv, "helmet equipped", 400, |c| item_at(c, 5) == Some("minecraft:diamond_helmet"));
    assert_eq!(
        c.inv[5].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:diamond_helmet")
    );

    // Second helmet, head slot now occupied → must land in main/hotbar.
    srv.give(N, "diamond_helmet", 1);
    c.until(&mut srv, "second helmet in inventory", 400, |c| c.inv_count("diamond_helmet") == 2);
    let before: Vec<usize> = c.inv.iter().enumerate()
        .filter_map(|(i, s)| s.0.as_ref().is_some_and(|it| it.item.name() == "minecraft:diamond_helmet").then_some(i))
        .collect();
    assert_eq!(before.len(), 2, "two helmets present, got {before:?}");
    let src = *before.iter().find(|i| **i != 5).expect("second helmet outside armor") as i16;
    c.shift_click(&mut srv, src);
    c.until(&mut srv, "second helmet moved", 400, |c| {
        c.inv_count("diamond_helmet") == 2 && c.inv[src as usize].0.is_none()
    });
    assert_eq!(
        c.inv[5].0.as_ref().map(|s| (s.item.name(), s.count)),
        Some(("minecraft:diamond_helmet", 1)),
        "equipped helmet untouched"
    );
    assert!(c.inv[45].0.is_none(), "offhand must stay empty");
    assert_eq!(c.inv_count("diamond_helmet"), 2);
    // The moved helmet is in main/hotbar, not stacked onto the armor slot
    // (armor max stack is 1) and not in another armor slot.
    for flat in [6, 7, 8] {
        assert!(c.inv[flat].0.is_none(), "armor flat {flat} must stay empty");
    }
}

/// SWAP with the offhand (button 40): shield swaps into the offhand with no
/// duplication, and a second SWAP on the same slot restores it.
#[test]
fn offhand_swap_roundtrip() {
    let (mut srv, mut c) = boot();
    srv.give(N, "shield", 1);
    c.until(&mut srv, "shield in inventory", 400, |c| c.inv_slot("shield").is_some());
    let src = c.inv_slot("shield").expect("shield in inv") as i16;

    c.swap_click(&mut srv, src, 40);
    c.until(&mut srv, "shield in offhand", 400, |c| {
        item_at(c, 45) == Some("minecraft:shield") && c.inv_count("shield") == 1
    });
    assert_eq!(
        c.inv[45].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:shield"),
        "shield must move to the offhand"
    );
    assert_eq!(c.inv_count("shield"), 1, "no duplication on swap");
    assert_eq!(srv.find_slot(N, "shield"), Some(45));

    // Swap back on the same slot.
    c.swap_click(&mut srv, src, 40);
    c.until(&mut srv, "shield back in its slot", 400, |c| {
        c.inv[45].0.is_none() && item_at(c, src as usize) == Some("minecraft:shield")
    });
    assert!(c.inv[45].0.is_none(), "offhand empty after swap-back");
    assert_eq!(
        c.inv[src as usize].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:shield"),
        "shield back in its original slot"
    );
    assert_eq!(c.inv_count("shield"), 1);
}

/// Number-key SWAP (button 0..8): swaps the clicked slot with the hotbar
/// slot, exactly like vanilla `inventory.getItem(buttonNum)`.
#[test]
fn hotbar_number_swap() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 4);
    // Put gold in hotbar slot 0 (flat 36) and a sword elsewhere: number-swap
    // the sword's slot with button 0.
    srv.give(N, "gold_ingot", 5);
    c.until(&mut srv, "gold in inventory", 400, |c| c.inv_slot("gold_ingot").is_some());
    let gold = c.inv_slot("gold_ingot").expect("gold") as i16;
    // Move gold explicitly to flat 36 via pickup/place.
    c.click(&mut srv, gold);
    c.until(&mut srv, "gold picked up", 400, |c| c.carried.0.is_some());
    c.click(&mut srv, 36);
    c.until(&mut srv, "gold in hotbar 0", 400, |c| item_at(c, 36) == Some("minecraft:gold_ingot"));
    c.sync(&mut srv, 2);
    assert_eq!(
        c.inv[36].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:gold_ingot"),
        "setup: gold in hotbar slot 0"
    );
    srv.give(N, "diamond_sword", 1);
    c.until(&mut srv, "sword in inventory", 400, |c| c.inv_slot("diamond_sword").is_some());
    let sword = c.inv.iter().enumerate()
        .find(|(i, s)| *i != 36 && s.0.as_ref().is_some_and(|it| it.item.name() == "minecraft:diamond_sword"))
        .map(|(i, _)| i as i16)
        .expect("sword outside hotbar 0");
    c.swap_click(&mut srv, sword, 0);
    c.until(&mut srv, "sword swapped into hotbar 0", 400, |c| {
        item_at(c, 36) == Some("minecraft:diamond_sword")
            && item_at(c, sword as usize) == Some("minecraft:gold_ingot")
    });
    assert_eq!(
        c.inv[36].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:diamond_sword"),
        "sword must land in hotbar slot 0"
    );
    assert_eq!(
        c.inv[sword as usize].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:gold_ingot"),
        "gold displaced to the sword's old slot"
    );
    assert_eq!(c.inv_count("diamond_sword"), 1);
    assert_eq!(c.inv_count("gold_ingot"), 5);
}
