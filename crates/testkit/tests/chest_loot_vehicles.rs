//! Chest vehicles and the `ContainerEntity` loot half: a chest minecart and
//! a chest boat with a pending `LootTable` roll it on the first access —
//! the menu open (with the opening player, firing `GENERATE_LOOT`), the
//! hurt/destroy path and `/kill` (`remove(RemovalReason.KILLED)` →
//! `Containers.dropContents`) — and never again. The save round-trip keeps
//! `LootTable`/`LootTableSeed` while the vehicle is unopened and `Items`
//! after.
//!
//! Vanilla anchors: `ContainerEntity` (`addChestVehicleSaveData`
//! / `readChestVehicleSaveData`), (`chestVehicleDestroyed`),
//!  (`unpackChestVehicleLootTable`),
//! `AbstractMinecartContainer`,
//! `AbstractChestBoat`, `LootTableTrigger`
//! (`CriteriaTriggers.GENERATE_LOOT`).

use beichen_player::entity::nbt::entity_to_nbt;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::advancements;
use beichen_server::gameplay::chest_loot;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

const N: &str = "LootVeh";
/// `BuiltInLootTables.SIMPLE_DUNGEON` — the worldgen chest table.
const DUNGEON: &str = "minecraft:chests/simple_dungeon";
/// A bastion table: opening it completes `nether/loot_bastion`'s
/// `loot_bastion_other` criterion (`player_generates_container_loot`).
const BASTION: &str = "minecraft:chests/bastion_other";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The live eid of the newest entity of `type_name` not in `before`.
fn find_new(srv: &TestServer, before: &[i32], type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("no {type_name} spawned"))
}

fn items_of(srv: &TestServer, eid: i32) -> Vec<ItemStack> {
    match &srv.server.entity_of(eid).unwrap_or_else(|| panic!("no entity {eid}")).data {
        EntData::Boat(b) => b.items.clone(),
        EntData::Minecart(c) => c.items.clone(),
        _ => panic!("entity {eid} is not a container vehicle"),
    }
}

/// `(item name, count)` of the non-empty stacks, in slot order.
fn contents(items: &[ItemStack]) -> Vec<(String, i32)> {
    items
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| (s.item.name().to_string(), s.count))
        .collect()
}

fn criterion_done(srv: &TestServer, eid: i32, id: &str, criterion: &str) -> bool {
    advancements::state_of(&srv.server, eid)
        .and_then(|s| s.progress(id))
        .is_some_and(|p| p.is_criterion_done(criterion))
}

/// Item entities dropped near `pos` (the destroy/`/kill` spill).
fn dropped_items(srv: &TestServer, pos: Vec3) -> Vec<ItemStack> {
    srv.item_entities()
        .into_iter()
        .filter(|(_, p)| {
            (p.x - pos.x).abs() < 1.5 && (p.y - pos.y).abs() < 2.0 && (p.z - pos.z).abs() < 1.5
        })
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } => Some(stack.clone()),
            _ => None,
        })
        .collect()
}

/// The `LootTable`/`LootTableSeed` pair stored on the vehicle's save tag.
fn tag_loot_table(tag: &mc_nbt::Compound) -> Option<(String, i64)> {
    tag.get_str("LootTable")
        .map(|t| (t.to_string(), tag.get_long("LootTableSeed").unwrap_or(0)))
}

#[test]
fn command_slots_respect_vehicle_capacity_and_unpack_before_writing() {
    let (mut srv, _client) = boot();
    srv.cmd(&format!(r#"summon chest_minecart 0.5 201 2.5 {{LootTable:"{BASTION}",LootTableSeed:4242,Tags:["source"]}}"#));
    let cart = find_new(&srv, &[], "minecraft:chest_minecart");
    srv.cmd("item replace entity @e[tag=source] container.27 with diamond 3");
    assert!(chest_loot::entity_pending(&srv.server, cart).is_some());
    srv.cmd("item replace entity @e[tag=source] container.26 with diamond 3");
    assert!(chest_loot::entity_pending(&srv.server, cart).is_none());
    let rolled = items_of(&srv, cart);
    assert_eq!(rolled[26].count, 3);
    assert!(rolled[..26].iter().any(|s| !s.is_empty()));
    for (kind, last) in [("minecraft:hopper_minecart", 4), ("minecraft:oak_chest_boat", 26)] {
        srv.cmd(&format!("summon {kind} 3.5 201 2.5"));
        let target = find_new(&srv, &[], kind);
        srv.cmd(&format!("item replace entity @e[type={kind},limit=1] container.{last} from entity @e[tag=source,limit=1] container.26"));
        let items = items_of(&srv, target);
        assert_eq!(items.len(), last + 1);
        assert_eq!(items[last], rolled[26]);
    }
}

#[test]
fn chest_minecart_menu_rolls_its_loot_table_once() {
    let (mut srv, mut c) = boot();
    // Bastion table + fixed seed: the roll is deterministic, and opening it
    // fires `player_generates_container_loot` (loot_bastion_other).
    let out = srv.cmd(&format!(
        "summon minecraft:chest_minecart 0.5 201 2.5 {{LootTable:\"{BASTION}\",LootTableSeed:4242}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let cart = find_new(&srv, &[], "minecraft:chest_minecart");

    // Unopened: the save tag is `LootTable` + seed, no `Items`
    // (`addChestVehicleSaveData`, `ContainerEntity`).
    let tag = entity_to_nbt(srv.server.entity_of(cart).expect("cart"));
    assert_eq!(tag_loot_table(&tag), Some((BASTION.to_string(), 4242)), "pending table saved");
    assert!(tag.get("Items").is_none(), "an unopened chest cart writes no Items");
    assert_eq!(
        chest_loot::entity_pending(&srv.server, cart),
        Some((BASTION.to_string(), 4242)),
        "the table is pending until first access"
    );

    // `AbstractMinecartContainer.interact` → `interactWithContainerVehicle`
    // → `createMenu`: unpack with the opening player, then the menu sees the
    // rolled stacks.
    c.interact_entity(&mut srv, cart, 0);
    c.sync(&mut srv, 2);
    assert_ne!(c.open_id, 0, "the chest cart opened its menu");
    assert!(srv.player(N).open_menu.is_some(), "the menu is open server-side");
    assert_eq!(
        chest_loot::entity_pending(&srv.server, cart),
        None,
        "the pending table was cleared on open"
    );

    let items = items_of(&srv, cart);
    let rolled = contents(&items);
    assert!(!rolled.is_empty(), "the bastion table rolled at least one stack: {items:?}");
    // The menu mirrors the entity's 27 slots.
    for (slot, stack) in items.iter().enumerate().take(27) {
        let wire = c.open_slot_name(slot);
        assert_eq!(
            wire.map(str::to_string),
            (!stack.is_empty()).then(|| stack.item.name().to_string()),
            "menu slot {slot} mirrors the entity's rolled stack"
        );
    }

    // The save tag flipped: `Items` now, no table.
    let tag = entity_to_nbt(srv.server.entity_of(cart).expect("cart"));
    assert!(tag_loot_table(&tag).is_none(), "a rolled cart never saves a table");
    assert!(tag.get("Items").is_some(), "a rolled cart saves Items");

    // `CriteriaTriggers.GENERATE_LOOT.trigger(player, key)`
    // (`ContainerEntity`): `nether/loot_bastion`'s
    // `loot_bastion_other` criterion.
    let pel = srv.eid(N);
    assert!(
        criterion_done(&srv, pel, "minecraft:nether/loot_bastion", "loot_bastion_other"),
        "opening the bastion chest cart fires player_generates_container_loot"
    );

    // Re-opening never re-rolls: the same stacks, and no table comes back.
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, cart, 0);
    c.sync(&mut srv, 2);
    assert_eq!(contents(&items_of(&srv, cart)), rolled, "no re-roll on reopen");
    assert_eq!(chest_loot::entity_pending(&srv.server, cart), None, "still no table");
}

#[test]
fn reopening_a_chest_cart_with_its_menu_open_closes_it_and_opens_a_fresh_one() {
    // `ServerPlayer.openMenu` (`ServerPlayer`) closes the open menu before it builds the new one.
    // The write-back keeps the rolled stacks, and the second open gets a new container id.
    let (mut srv, mut c) = boot();
    let out = srv.cmd(&format!(
        "summon minecraft:chest_minecart 0.5 201 2.5 {{LootTable:\"{BASTION}\",LootTableSeed:4242}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let cart = find_new(&srv, &[], "minecraft:chest_minecart");

    c.interact_entity(&mut srv, cart, 0);
    c.sync(&mut srv, 2);
    let first = c.open_id;
    assert_ne!(first, 0, "the chest cart opened its menu");
    let rolled = contents(&items_of(&srv, cart));
    assert!(!rolled.is_empty(), "the bastion table rolled at least one stack");

    c.interact_entity(&mut srv, cart, 0);
    c.sync(&mut srv, 2);
    assert_ne!(c.open_id, first, "the second open closes the first menu and gets a new container id");
    assert_eq!(
        srv.player(N).open_menu.as_ref().map(|m| m.id),
        Some(c.open_id),
        "the server holds the new menu"
    );
    assert_eq!(contents(&items_of(&srv, cart)), rolled, "the write-back kept the stacks; no re-roll");
}

#[test]
fn chest_boat_menu_rolls_its_loot_table_once() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd(&format!(
        "summon minecraft:oak_chest_boat 0.5 201 2.5 {{LootTable:\"{DUNGEON}\",LootTableSeed:77}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let boat = find_new(&srv, &[], "minecraft:oak_chest_boat");
    let tag = entity_to_nbt(srv.server.entity_of(boat).expect("boat"));
    assert_eq!(tag_loot_table(&tag), Some((DUNGEON.to_string(), 77)), "pending table saved");
    assert!(tag.get("Items").is_none(), "unopened chest boat writes no Items");

    // `AbstractChestBoat.interact`: sneak skips the mount branch and opens
    // the container (`interactWithContainerVehicle`).
    c.interact_entity_sneak(&mut srv, boat, 0);
    c.sync(&mut srv, 2);
    assert_ne!(c.open_id, 0, "the chest boat opened its menu");
    assert_eq!(chest_loot::entity_pending(&srv.server, boat), None, "table cleared on open");
    let items = items_of(&srv, boat);
    let rolled = contents(&items);
    assert!(!rolled.is_empty(), "the dungeon table rolled at least one stack: {items:?}");
    for (slot, stack) in items.iter().enumerate().take(27) {
        let wire = c.open_slot_name(slot);
        assert_eq!(
            wire.map(str::to_string),
            (!stack.is_empty()).then(|| stack.item.name().to_string()),
            "menu slot {slot} mirrors the boat's rolled stack"
        );
    }
    let tag = entity_to_nbt(srv.server.entity_of(boat).expect("boat"));
    assert!(tag_loot_table(&tag).is_none() && tag.get("Items").is_some(), "rolled save tag");

    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    c.interact_entity_sneak(&mut srv, boat, 0);
    c.sync(&mut srv, 2);
    assert_eq!(contents(&items_of(&srv, boat)), rolled, "no re-roll on reopen");
}

#[test]
fn breaking_a_chest_minecart_spills_rolled_contents() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(&format!(
        "summon minecraft:chest_minecart 0.5 201 2.5 {{LootTable:\"{DUNGEON}\",LootTableSeed:9}}"
    ));
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:chest_minecart");
    let pos = srv.server.entity_of(cart).expect("cart").feet_pos();

    // `VehicleEntity.destroy` + `AbstractMinecartContainer.destroy`
    //  → the hurt path drops the cart item and `dropContents`
    // unpacks with no player first.
    beichen_server::gameplay::vehicle::minecart::destroy_minecart(&mut srv.server, cart);
    srv.tick_n(1);
    assert!(srv.server.entity_of(cart).is_none(), "the cart is removed");
    let dropped = dropped_items(&srv, pos);
    let names: Vec<String> = dropped.iter().map(|s| s.item.name().to_string()).collect();
    assert!(
        names.iter().any(|n| n == "minecraft:chest_minecart"),
        "the cart item dropped: {names:?}"
    );
    let looted: Vec<(String, i32)> = dropped
        .iter()
        .filter(|s| s.item.name() != "minecraft:chest_minecart")
        .map(|s| (s.item.name().to_string(), s.count))
        .collect();
    assert!(!looted.is_empty(), "the unopened table rolled into the spill: {names:?}");
}

#[test]
fn breaking_a_chest_boat_spills_rolled_contents() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(&format!(
        "summon minecraft:oak_chest_boat 0.5 201 2.5 {{LootTable:\"{DUNGEON}\",LootTableSeed:9}}"
    ));
    assert!(out.contains("Summoned"), "{out}");
    let boat = find_new(&srv, &[], "minecraft:oak_chest_boat");
    let pos = srv.server.entity_of(boat).expect("boat").feet_pos();

    // `AbstractChestBoat.destroy` → `chestVehicleDestroyed`.
    beichen_server::gameplay::vehicle::boat::destroy_boat(&mut srv.server, boat, true);
    srv.tick_n(1);
    assert!(srv.server.entity_of(boat).is_none(), "the boat is removed");
    let dropped = dropped_items(&srv, pos);
    let names: Vec<String> = dropped.iter().map(|s| s.item.name().to_string()).collect();
    assert!(
        names.iter().any(|n| n == "minecraft:oak_chest_boat"),
        "the boat item dropped: {names:?}"
    );
    let looted: Vec<(String, i32)> = dropped
        .iter()
        .filter(|s| s.item.name() != "minecraft:oak_chest_boat")
        .map(|s| (s.item.name().to_string(), s.count))
        .collect();
    assert!(!looted.is_empty(), "the unopened table rolled into the spill: {names:?}");
}

#[test]
fn kill_drops_a_chest_vehicles_contents_not_the_vehicle() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(&format!(
        "summon minecraft:chest_minecart 0.5 201 2.5 {{LootTable:\"{DUNGEON}\",LootTableSeed:31}}"
    ));
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:chest_minecart");
    let pos = srv.server.entity_of(cart).expect("cart").feet_pos();

    // `Entity.kill` (`Entity`) → `remove(KILLED)`; the minecart
    // container's `remove` drops its contents (`Containers.dropContents`),
    // which reads the pending table with no player. The cart item itself is
    // not dropped: `remove` never calls `destroy(level, source)`.
    let out = srv.cmd("kill @e[type=minecraft:chest_minecart]");
    assert!(!out.contains("No entity was found"), "kill matched: {out}");
    srv.tick_n(1);
    assert!(srv.server.entity_of(cart).is_none(), "the cart is removed");
    let dropped = dropped_items(&srv, pos);
    let names: Vec<String> = dropped.iter().map(|s| s.item.name().to_string()).collect();
    assert!(
        !names.iter().any(|n| n == "minecraft:chest_minecart"),
        "/kill does not drop the cart item: {names:?}"
    );
    assert!(!dropped.is_empty(), "the contents spilled: {names:?}");
}

/// `ContainerEntity.isChestVehicleStillValid` (`ContainerEntity`): a chest cart's menu closes when the
/// player leaves the 4.0 entity reach of the cart, and when the cart is removed.
#[test]
fn a_chest_cart_menu_closes_when_the_player_walks_away_and_when_the_cart_is_removed() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:chest_minecart 0.5 201 2.5");
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let cart = find_new(&srv, &[], "minecraft:chest_minecart");

    c.interact_entity(&mut srv, cart, 0);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_some(), "the cart is open");
    srv.tp(N, 12.5, 201.0, 2.5);
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_none(), "out of the 4.0 entity reach the cart's menu closes");

    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, cart, 0);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_some(), "the cart reopens in reach");
    srv.cmd("kill @e[type=minecraft:chest_minecart]");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_none(), "a removed cart closes its menu");
}
