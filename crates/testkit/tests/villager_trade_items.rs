//! `TradeWithVillager` food/seed sharing (`TradeWithVillager`).
//!
//! The two villagers meet in IDLE/MEET through `InteractWith` (which fills
//! `INTERACTION_TARGET`), and `tick` then runs the hand-outs:
//!
//! - `body.hasExcessFood() && (isFarmer || target.wantsMoreFood())` →
//!   `throwHalfStack(body, FOOD_POINTS.keySet(), target)`;
//! - `isFarmer && countItem(WHEAT) > maxStackSize / 2` →
//!   `throwHalfStack(body, {WHEAT}, target)`;
//! - `!trades.isEmpty() && inventory.hasAnyOf(trades)` →
//!   `throwHalfStack(body, trades, target)`, where `trades` is the
//!   partner's `requestedItems` minus the villager's own.
//!
//! Both halves are `SimpleContainer` reads, so the inventory is the source of
//! truth, and the transfer is one `BehaviorUtils.throwItem` of the removed
//! count.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::list_container::ListBackedContainer;
use mc_data::item::Item;
use mc_protocol::item::ItemStack;

const N: &str = "Vill";

/// IDLE's `InteractWith(VILLAGER, 8, …)` and `TradeWithVillager` both run in
/// the idle window; two villagers side by side therefore meet within a few
/// hundred ticks.
const IDLE_TICKS: u32 = 1200;

fn in_villager(srv: &TestServer, eid: i32, item: &str) -> i32 {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { inventory, .. } = &m.variant else { panic!("not a villager") };
    inventory.count_item(Item::from_name(item).expect("item"))
}

fn give(srv: &mut TestServer, eid: i32, item: &str, count: i32) {
    let e = srv.server.entity_of_mut(eid).expect("villager");
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    if let MobVariant::Villager { inventory, .. } = &mut m.variant {
        inventory.add_item(&ItemStack {
            item: Item::from_name(item).expect("item"),
            count,
            patch: Default::default(),
        });
    }
}

/// Item entities on the level.
fn thrown(srv: &TestServer, item: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == item => Some(stack.count),
            _ => None,
        })
        .sum()
}

/// `item` in the observer player's inventory. The observer must stay off the
/// drop line (`pair`) so these tests never read a player pickup as a hand-out.
fn in_player(srv: &TestServer, item: &str) -> i32 {
    let item = Item::from_name(item).expect("item");
    srv.player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .filter(|st| st.item == item)
        .map(|st| st.count)
        .sum()
}

/// Two villagers of `(profession, food_level)` standing four blocks apart in
/// the idle window.
fn pair(first: &str, second: &str) -> (TestServer, FakeClient, i32, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // The observer stands 12.5 blocks off the villagers (the same fixture
    // `villager_inventory.rs` uses). `TradeWithVillager.throwHalfStack` sends
    // the stack at the partner (`TradeWithVillager`,
    // `BehaviorUtils.throwItem`) and it lands between the two villagers, so a
    // player standing there would swallow it: `ItemEntity.playerTouch`
    // (`ItemEntity`, reached through `Player.touch`,
    // `Player`) hands the stack to any player whose box the item
    // intersects once `pickupDelay` hits 0. That is vanilla, but it
    // empties the world of the item these tests assert on — the pickup moved
    // 20 of the 40 items into the player's inventory in a probe — so the
    // observer stays out of the villagers' reach.
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    srv.cmd("time set 11000");
    srv.cmd("gamerule random_tick_speed 0");
    for (x, profession) in [(4, first), (8, second)] {
        let out = srv.cmd(&format!(
            "summon minecraft:villager {x} 201 0 {{CanPickUpLoot:1b,VillagerData:{{type:\"minecraft:plains\",profession:\"{profession}\",level:1}},Xp:1}}"
        ));
        assert!(out.contains("Summoned"), "summon failed: {out}");
    }
    let mut ids: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .collect();
    ids.sort();
    assert_eq!(ids.len(), 2, "two villagers live");
    (srv, c, ids[0], ids[1])
}

#[test]
fn a_fed_farmer_shares_food_with_a_hungry_neighbour() {
    // The farmer has 40 bread (160 food points, `hasExcessFood` needs 24) and the
    // librarian has none (`wantsMoreFood` is < 12). `throwHalfStack` only moves
    // a stack above half its max size (`40 > 64 / 2`) or above 24, so the farmer
    // hands over `40 / 2 = 20`.
    let (mut srv, _c, farmer, librarian) = pair("minecraft:farmer", "minecraft:librarian");
    give(&mut srv, farmer, "minecraft:bread", 40);
    srv.tick_n(IDLE_TICKS);
    assert!(
        in_villager(&srv, farmer, "minecraft:bread") < 40,
        "the farmer gave bread away ({} left)",
        in_villager(&srv, farmer, "minecraft:bread")
    );
    // The thrown stack is picked up by the hungry neighbour (`#villager_picks_up`
    // carries bread) or still on the ground. The observer never takes it
    // (`ItemEntity.playerTouch`, `ItemEntity`), so the world's copy
    // is the villagers'.
    assert_eq!(in_player(&srv, "minecraft:bread"), 0, "fixture: the observer takes no bread");
    assert!(
        in_villager(&srv, librarian, "minecraft:bread") + thrown(&srv, "minecraft:bread") > 0,
        "the neighbour received or the world holds the thrown bread"
    );
}

#[test]
fn a_farmer_shares_its_wheat_surplus() {
    // A farmer with more than half a stack of wheat gives half of it away even
    // with no food points, to any profession.
    let (mut srv, _c, farmer, _other) = pair("minecraft:farmer", "minecraft:none");
    give(&mut srv, farmer, "minecraft:wheat", 40);
    srv.tick_n(IDLE_TICKS);
    assert!(
        in_villager(&srv, farmer, "minecraft:wheat") < 40,
        "the farmer shared its wheat ({} left)",
        in_villager(&srv, farmer, "minecraft:wheat")
    );
    assert_eq!(in_player(&srv, "minecraft:wheat"), 0, "fixture: the observer takes no wheat");
    assert!(
        thrown(&srv, "minecraft:wheat") > 0 || in_villager(&srv, _other, "minecraft:wheat") > 0,
        "the wheat left the farmer's bag"
    );
}
