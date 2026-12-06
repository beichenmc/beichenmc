//! `/enchant` through the server (`EnchantCommand`): the enchantment lands on the
//! main-hand item (`ItemStack.enchant`), and vanilla's refusals (`canEnchant`, exclusive sets,
//! the same enchantment twice, the level cap, empty hands, non-living targets) come back as
//! their translated messages.

use beichen_testkit::{FakeClient, TestServer};

const ENCHANTER: &str = "Enchanter";
const EMPTY: &str = "EmptyHand";

/// The enchantment list on the player's main-hand stack, as `(name, level)`.
fn held_enchantments(srv: &TestServer, name: &str) -> Vec<(String, i32)> {
    let slot = srv.player(name).inventory.main_hand();
    let stack = beichen_menu::slot_item(slot);
    let synced = mc_data::synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:enchantment")
        .expect("enchantment registry");
    beichen_menu::enchantments_for_crafting(&stack)
        .into_iter()
        .map(|(id, level)| (synced.entries[id as usize].to_string(), level))
        .collect()
}

#[test]
fn enchant_writes_the_main_hand_and_refuses_what_vanilla_refuses() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ENCHANTER);
    let mut e = FakeClient::connect(&mut srv, EMPTY);
    srv.tp(ENCHANTER, 0.5, 201.0, 0.5);
    srv.tp(EMPTY, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    e.sync(&mut srv, 4);
    srv.give(ENCHANTER, "diamond_sword", 1);
    srv.tick_n(2);

    // `sharpness 3`: the success line names the enchantment, roman level and target.
    let out = srv.cmd("enchant Enchanter sharpness 3");
    assert!(out.contains("Applied enchantment Sharpness III to Enchanter's item"), "{out}");
    assert_eq!(held_enchantments(&srv, ENCHANTER), vec![("minecraft:sharpness".to_string(), 3)]);

    // `isEnchantmentCompatible`: `Enchantment.areCompatible(a, a)` is false (`!enchantment.equals(other)`),
    // so the same enchantment cannot be applied again, not even at a higher level.
    let out = srv.cmd("enchant Enchanter sharpness 4");
    assert!(out.contains("Diamond Sword cannot support that enchantment"), "{out}");
    assert_eq!(held_enchantments(&srv, ENCHANTER), vec![("minecraft:sharpness".to_string(), 3)], "unchanged");

    // `canEnchant`: protection's supported items are armor, not a sword.
    let out = srv.cmd("enchant Enchanter protection 1");
    assert!(out.contains("Diamond Sword cannot support that enchantment"), "{out}");

    // `isEnchantmentCompatible`: smite is exclusive with sharpness.
    let out = srv.cmd("enchant Enchanter smite 1");
    assert!(out.contains("Diamond Sword cannot support that enchantment"), "{out}");
    assert_eq!(held_enchantments(&srv, ENCHANTER), vec![("minecraft:sharpness".to_string(), 3)], "nothing added");

    // The level cap (`commands.enchant.failed.level`): sharpness tops out at 5.
    let out = srv.cmd("enchant Enchanter sharpness 6");
    assert!(out.contains("higher than the maximum level"), "{out}");

    // Empty main hand: `commands.enchant.failed.itemless`.
    let out = srv.cmd("enchant EmptyHand sharpness 1");
    assert!(out.contains("is not holding any item"), "{out}");

    // Non-living target: `commands.enchant.failed.entity`.
    // A bare `/summon minecraft:item` is discarded on load (`ItemEntity`); a stack in NBT is a live entity.
    srv.cmd("summon minecraft:item 3 201 0 {Item:{id:\"minecraft:stone\",count:1},PickupDelay:100s}");
    srv.tick_n(2);
    let out = srv.cmd("enchant @e[type=item,limit=1] sharpness 1");
    assert!(out.contains("is not a valid entity for this command"), "{out}");

    // No targets at all: `commands.enchant.failed` ("Nothing changed").
    let out = srv.cmd("enchant @e[type=cow] sharpness 1");
    assert!(out.contains("Nothing changed"), "{out}");
}
