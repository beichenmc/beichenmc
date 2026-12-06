//! Item wear on the server's durability paths (`ItemStack.hurtWithoutBreaking`, `ItemStack.hurtAndBreak`; the rules in
//! `mc_rules::durability`).
//!
//! A creative player's held item takes no wear: `processDurabilityChange` returns 0 when `hasInfiniteMaterials()`
//! (`ItemStack`), so `hurtWithoutBreaking` (`ItemStack`) changes nothing. A survival player's
//! item takes the damage, capped one short of breaking. A hit that reaches the maximum breaks the item: the slot is
//! cleared (`shrink(1)`, `ItemStack`).

use beichen_server::gameplay::health;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, Slot};

const N: &str = "WearBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    (srv, c)
}

/// The held slot's flat index: the selected hotbar slot.
fn held_slot(srv: &mut TestServer) -> usize {
    36 + srv.player_mut(N).inventory.selected as usize
}

/// Puts one `item` with `damage` in the held slot.
fn hold(srv: &mut TestServer, item: &str, damage: i32) {
    let item = Item::from_name(item).expect("item");
    let slot = held_slot(srv);
    let mut stack = ItemStack { item, count: 1, patch: DataComponentPatch::default() };
    stack.patch.set_named("damage", DataComponent::Int(damage));
    srv.player_mut(N).inventory.slots[slot] = Slot(Some(stack));
}

fn held(srv: &mut TestServer) -> Option<ItemStack> {
    let slot = held_slot(srv);
    srv.player_mut(N).inventory.slots[slot].0.clone()
}

fn damage_of(stack: &ItemStack) -> i32 {
    match stack.patch.get_named("damage") {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

#[test]
fn creative_held_item_takes_no_wear_without_breaking() {
    let (mut srv, _c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    hold(&mut srv, "minecraft:trident", 10);
    let eid = srv.eid(N);
    health::hurt_used_without_breaking(&mut srv.server, eid, 3);
    let stack = held(&mut srv).expect("still held");
    assert_eq!(damage_of(&stack), 10, "hasInfiniteMaterials: processDurabilityChange is 0 (ItemStack)");
}

#[test]
fn survival_held_item_takes_wear_capped_one_short_of_breaking() {
    let (mut srv, _c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    hold(&mut srv, "minecraft:trident", 248);
    let eid = srv.eid(N);
    health::hurt_used_without_breaking(&mut srv.server, eid, 100);
    let stack = held(&mut srv).expect("still held");
    assert_eq!(damage_of(&stack), 249, "min(damage + amount, max_damage - 1) (ItemStack)");
}

#[test]
fn survival_hurt_to_maximum_clears_the_held_slot() {
    let (mut srv, _c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    hold(&mut srv, "minecraft:diamond_sword", 1559);
    let eid = srv.eid(N);
    health::hurt_used_item(&mut srv.server, eid, 5);
    assert!(held(&mut srv).is_none(), "damage 1564 >= max 1561 breaks the sword (ItemStack)");
}
