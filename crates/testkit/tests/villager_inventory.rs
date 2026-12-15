//! Villager inventory pickup (`InventoryCarrier.pickUpItem`, `InventoryCarrier`)
//! gated by `Villager.wantsToPickUp` (`Villager`): an item is taken when it
//! is in `#minecraft:villager_picks_up` (every villager) or in the profession's
//! `requestedItems` (only the farmer's set, `VillagerProfession`), and
//! the inventory has room.
//!
//! Bone meal is the probe for the profession gate: the farmer requests it and it is
//! not in the pickup tag (`minecraft:bone_meal` is absent from `villager_picks_up`),
//! so only the farmer takes it. Wheat seeds are in the tag, so every villager takes
//! them.
//!
//! Also covered: the `Inventory` list across a restart (villager and wandering
//! trader), the `/item` slots 300+ (`AbstractVillager.getSlot`), a bread pickup
//! that feeds a breed (`Villager.canBreed`), the farmer's half-stack throw
//! (`TradeWithVillager.throwHalfStack`), and the zombie cure's
//! `dropPreservedEquipment` (`ZombieVillager.finishConversion`).

use std::path::{Path, PathBuf};

use beichen_player::entity::living::{MobVariant, SLOT_MAINHAND, SLOT_OFFHAND};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::zombie::conversion_tick;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::list_container::ListBackedContainer;
use mc_data::item::Item;
use mc_protocol::item::{DataComponent, ItemStack};

const N: &str = "Vill";

/// A villager of `profession` at (2,201,0) with `count` of `item` dropped on its feet.
fn villager_and_drop(profession: &str, item: &str, count: i32) -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(&format!(
        "summon minecraft:villager 2 201 0 {{CanPickUpLoot:1b,VillagerData:{{type:\"minecraft:plains\",profession:\"{profession}\",level:1}},Xp:1}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // An item with no `Item` is discarded on load (`ItemEntity`); the test sets the stack it wants below.
    let out = srv.cmd(r#"summon item 2 201 0 {Item:{id:"minecraft:stone",count:1}}"#);
    assert!(out.contains("Summoned"), "item summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Item { .. }))
        .map(|e| e.eid)
        .expect("item live");
    let e = srv.server.entity_of_mut(eid).expect("item");
    if let EntData::Item { stack, .. } = &mut e.data {
        stack.item = Item::from_name(item).expect("item");
        stack.count = count;
    }
    (srv, c)
}

/// `item` in the villager's inventory.
fn in_villager(srv: &TestServer, item: &str) -> i32 {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { inventory, .. } = &m.variant else { panic!("not a villager") };
    inventory.count_item(Item::from_name(item).expect("item"))
}

/// Item entities of `item` still lying in the world.
fn on_the_ground(srv: &TestServer, item: &str) -> usize {
    let item = Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item == item))
        .count()
}

#[test]
fn a_farmer_takes_the_seeds_it_requests() {
    let (mut srv, _c) = villager_and_drop("minecraft:farmer", "minecraft:wheat_seeds", 4);
    srv.tick_n(60);
    assert_eq!(in_villager(&srv, "minecraft:wheat_seeds"), 4, "the farmer picked up the seeds");
    assert_eq!(on_the_ground(&srv, "minecraft:wheat_seeds"), 0, "the item entity was consumed");
}

#[test]
fn a_farmer_takes_bone_meal_from_its_requested_items() {
    let (mut srv, _c) = villager_and_drop("minecraft:farmer", "minecraft:bone_meal", 4);
    srv.tick_n(60);
    assert_eq!(in_villager(&srv, "minecraft:bone_meal"), 4, "bone meal is a farmer's requested item");
    assert_eq!(on_the_ground(&srv, "minecraft:bone_meal"), 0);
}

#[test]
fn a_librarian_leaves_bone_meal_it_did_not_request() {
    let (mut srv, _c) = villager_and_drop("minecraft:librarian", "minecraft:bone_meal", 4);
    srv.tick_n(60);
    assert_eq!(in_villager(&srv, "minecraft:bone_meal"), 0, "bone meal is outside the librarian's set");
    assert_eq!(on_the_ground(&srv, "minecraft:bone_meal"), 1, "the bone meal stays on the ground");
}

#[test]
fn command_villagers_without_pickup_permission_leave_bread_on_the_ground() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    for (x, nbt) in [(2, ""), (6, " {}"), (10, " {CanPickUpLoot:0b}")] {
        assert!(srv.cmd(&format!("summon minecraft:villager {x} 201 0{nbt}")).contains("Summoned"));
        assert!(srv.cmd(&format!(
            "summon minecraft:item {x} 201 0 {{Item:{{id:\"minecraft:bread\",count:3}},Motion:[0.0,0.0,0.0]}}"
        )).contains("Summoned"));
    }
    srv.tick_n(20);
    assert_eq!(on_the_ground(&srv, "minecraft:bread"), 3);
}

#[test]
fn every_villager_takes_the_pickup_tag() {
    // Wheat seeds are in `#villager_picks_up`, which `wantsToPickUp` checks for every
    // profession, so a librarian takes them too.
    let (mut srv, _c) = villager_and_drop("minecraft:librarian", "minecraft:wheat_seeds", 4);
    srv.tick_n(60);
    assert_eq!(in_villager(&srv, "minecraft:wheat_seeds"), 4, "the pickup tag applies to a librarian");
    assert_eq!(on_the_ground(&srv, "minecraft:wheat_seeds"), 0);
}

/// A dir under the system temp dir, removed on drop (the `villager.rs` shape).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-villinv-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The non-empty stacks of an entity's `SimpleContainer(8)` as `(item, count)`
/// in slot order (`InventoryCarrier`, `AbstractVillager.getInventory`).
fn inventory_of(srv: &TestServer, eid: i32) -> Vec<(String, i32)> {
    let e = srv.server.entity_of(eid).expect("entity live");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let inventory = match &m.variant {
        MobVariant::Villager { inventory, .. } | MobVariant::WanderingTrader { inventory, .. } => inventory,
        _ => panic!("no inventory"),
    };
    inventory
        .items()
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| (s.item.name().to_string(), s.count))
        .collect()
}

/// Total count of `item` in every item entity on the level (the dropped copies).
fn ground_count(srv: &TestServer, item: &str) -> i32 {
    let item = Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item == item => Some(stack.count),
            _ => None,
        })
        .sum()
}

/// Every live item entity's eid on the overworld.
fn item_eids(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Item { .. }))
        .map(|e| e.eid)
        .collect()
}

/// Drops `count` of `item` at block column (`x`, `z`) on floor level 201: the
/// `summon item` entity is the one the command adds, its stack then set to the
/// requested count (the same fixture `villager_and_drop` uses).
fn drop_at(srv: &mut TestServer, x: i32, z: i32, item: &str, count: i32) {
    let before = item_eids(srv);
    let out = srv.cmd(&format!(r#"summon item {x} 201 {z} {{Item:{{id:"minecraft:stone",count:1}}}}"#));
    assert!(out.contains("Summoned"), "item summon failed: {out}");
    let eid = item_eids(srv)
        .into_iter()
        .find(|e| !before.contains(e))
        .expect("the new item entity");
    let e = srv.server.entity_of_mut(eid).expect("item");
    if let EntData::Item { stack, .. } = &mut e.data {
        stack.item = Item::from_name(item).expect("item");
        stack.count = count;
    }
}

/// Two beds (head and foot) for the breeding pair at column `x`, as
/// `villager_breed.rs::bed` lays them.
fn bed(srv: &mut TestServer, x: i32) {
    srv.cmd(&format!("setblock {x} 201 0 minecraft:red_bed[part=head,facing=south]"));
    srv.cmd(&format!("setblock {x} 201 -1 minecraft:red_bed[part=foot,facing=south]"));
}

#[test]
fn villager_and_trader_inventories_survive_a_restart() {
    // `InventoryCarrier.writeInventoryToTag` / `readInventoryFromTag`
    // (`InventoryCarrier`): the `Inventory` list is the non-empty
    // stacks in slot order, and `AbstractVillager.addAdditionalSaveData`
    // (`AbstractVillager`) writes it for the villager and the
    // wandering trader alike.
    let dir = TempDir::new("restart");
    let world = dir.path().to_path_buf();
    let (villager, trader) = {
        let mut srv = TestServer::over_world(world.clone()).expect("boot");
        srv.setup_platform();
        let villager = srv.summon(
            "minecraft:villager",
            0.5,
            201.0,
            0.5,
            "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1},Inventory:[{id:\"minecraft:bread\",count:5},{id:\"minecraft:wheat_seeds\",count:2}]}",
        );
        let trader = srv.summon(
            "minecraft:wandering_trader",
            3.5,
            201.0,
            0.5,
            "{Inventory:[{id:\"minecraft:emerald\",count:7}]}",
        );
        srv.tick_n(2);
        assert_eq!(
            inventory_of(&srv, villager),
            vec![("minecraft:bread".into(), 5), ("minecraft:wheat_seeds".into(), 2)],
            "the villager loads its Inventory list"
        );
        assert_eq!(
            inventory_of(&srv, trader),
            vec![("minecraft:emerald".into(), 7)],
            "the trader loads its Inventory list"
        );
        let villager_uuid = srv.server.entity_of(villager).expect("villager").uuid;
        let trader_uuid = srv.server.entity_of(trader).expect("trader").uuid;
        // `MinecraftServer.stopServer` — entity chunks stored.
        srv.server.save_all();
        drop(srv);
        (villager_uuid, trader_uuid)
    };

    let mut srv = TestServer::over_world(world).expect("reboot");
    srv.setup_platform();
    srv.tick_n(4);
    let find = |uuid: uuid::Uuid| {
        srv.server
            .overworld()
            .entities
            .iter()
            .find(|e| e.uuid == uuid)
            .map(|e| e.eid)
            .expect("entity reloaded from its region file")
    };
    let villager = find(villager);
    let trader = find(trader);
    assert_eq!(
        inventory_of(&srv, villager),
        vec![("minecraft:bread".into(), 5), ("minecraft:wheat_seeds".into(), 2)],
        "the villager's inventory survives the restart"
    );
    assert_eq!(
        inventory_of(&srv, trader),
        vec![("minecraft:emerald".into(), 7)],
        "the trader's inventory survives the restart"
    );
}

#[test]
fn item_replace_reaches_the_villager_inventory_at_mob_inventory_slots() {
    // `AbstractVillager.getSlot` (`AbstractVillager`): slot 300 is
    // `inventory.getSlot(0)`, and `SlotRanges` names it `mob.inventory.0`
    // (`SlotRanges`, the `addSlotRange` with offset 300 and size 8). The
    // slot takes any item (`SimpleContainer.setItem`, no equipment-type gate),
    // so a sword goes into a villager slot where an armour slot would refuse it.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    let villager = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1},Tags:[\"slots\"]}",
    );
    srv.tick_n(2);
    let out = srv.cmd("item replace entity @e[type=villager,tag=slots,limit=1] mob.inventory.0 with minecraft:bread 3");
    assert!(!out.contains("No entity"), "the villager is the target: {out}");
    let out = srv.cmd("item replace entity @e[type=villager,tag=slots,limit=1] mob.inventory.1 with minecraft:diamond_sword 1");
    assert!(!out.contains("No entity"), "{out}");
    assert_eq!(
        inventory_of(&srv, villager),
        vec![("minecraft:bread".into(), 3), ("minecraft:diamond_sword".into(), 1)],
        "slots 300 and 301 hold the written stacks"
    );
    let out = srv.cmd("execute if items entity @e[type=villager,tag=slots,limit=1] mob.inventory.0 minecraft:bread");
    // `ExecuteCommand.countItems` sums the matching stacks' counts (`ExecuteCommand`): 3 bread.
    assert!(out.contains("Test passed. Count: 3"), "{out}");
}

#[test]
fn a_villager_picks_up_bread_from_the_ground_and_breeds_at_12_food_points() {
    // Three bread are 12 food points (`Villager.countFoodPointsInInventory`,
    // `Villager`, bread nutrition 4), so `canBreed`
    // accepts a `FoodLevel` 0 pair. The bread reaches the bags through
    // `Mob.aiStep`'s loot pass and `InventoryCarrier.pickUpItem`
    // (`InventoryCarrier`); `#villager_picks_up` carries bread.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("time set 11000");
    for x in [4, 6, 8] {
        bed(&mut srv, x);
    }
    for x in [4, 6] {
        let out = srv.cmd(&format!(
            "summon minecraft:villager {x} 201 3 {{CanPickUpLoot:1b,FoodLevel:0,VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}"
        ));
        assert!(out.contains("Summoned"), "summon failed: {out}");
    }
    drop_at(&mut srv, 4, 3, "minecraft:bread", 3);
    drop_at(&mut srv, 6, 3, "minecraft:bread", 3);
    srv.tick_n(40);

    let villagers: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .collect();
    assert_eq!(villagers.len(), 2, "two adults live");
    for eid in &villagers {
        assert_eq!(
            inventory_of(&srv, *eid),
            vec![("minecraft:bread".into(), 3)],
            "each villager picked its three bread off the ground"
        );
    }
    assert_eq!(ground_count(&srv, "minecraft:bread"), 0, "no bread left on the ground");

    srv.tick_n(600);
    let babies = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| match &e.data {
            EntData::Mob(m) => m.type_name() == "minecraft:villager" && m.age < 0,
            _ => false,
        })
        .count();
    assert_eq!(babies, 1, "the picked-up bread was enough to breed");
    for eid in &villagers {
        assert!(
            inventory_of(&srv, *eid).is_empty(),
            "the parents ate their bread (`eatAndDigestFood`, `Villager`)"
        );
    }
}

#[test]
fn a_farmer_throws_exactly_half_of_a_full_wheat_stack() {
    // `TradeWithVillager.tick` (`TradeWithVillager`): a farmer with
    // more than half a stack of wheat (`countItem(WHEAT) > 64 / 2`) throws
    // `count / 2` of its first wheat stack, so 64 wheat hands 32 away in one
    // throw. The next throw needs the 32 left to be above half again, so the
    // first drop is the only one this test reads.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    srv.cmd("time set 11000");
    srv.cmd("gamerule random_tick_speed 0");
    let farmer = srv.summon(
        "minecraft:villager",
        4.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:farmer\",level:1},Xp:1}",
    );
    let partner = srv.summon(
        "minecraft:villager",
        8.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1},Xp:1}",
    );
    {
        let e = srv.server.entity_of_mut(farmer).expect("farmer");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        if let MobVariant::Villager { inventory, .. } = &mut m.variant {
            inventory.add_item(&ItemStack {
                item: Item::from_name("minecraft:wheat").expect("wheat"),
                count: 64,
                patch: Default::default(),
            });
        }
    }
    let wheat_held = |srv: &TestServer, eid: i32| -> i32 {
        inventory_of(srv, eid)
            .iter()
            .filter(|(name, _)| name == "minecraft:wheat")
            .map(|(_, count)| *count)
            .sum()
    };
    assert_eq!(wheat_held(&srv, farmer), 64, "fixture: a full stack of wheat");

    // Step until the farmer's wheat first drops; the throw is a single
    // `BehaviorUtils.throwItem` of half the stack (`TradeWithVillager`).
    let mut first_drop = None;
    for _ in 0..2400 {
        srv.tick_n(1);
        let held = wheat_held(&srv, farmer);
        if held < 64 {
            first_drop = Some(held);
            break;
        }
    }
    assert_eq!(first_drop, Some(32), "the farmer's first throw is half its 64-wheat stack");

    // Nothing is lost: the farmer, the partner and the ground hold all 64 (the
    // partner may pick the wheat up and hand some back, `trades` being the
    // farmer's requested items).
    srv.tick_n(200);
    let total = wheat_held(&srv, farmer) + wheat_held(&srv, partner) + ground_count(&srv, "minecraft:wheat");
    assert_eq!(total, 64, "the thrown wheat is conserved across farmer, partner and ground");
}

#[test]
fn a_zombie_cure_moves_binding_gear_into_the_villager_inventory_and_drops_preserved_gear() {
    // `ZombieVillager.finishConversion` → `dropPreservedEquipment(level, stack ->
    // !PREVENT_ARMOR_CHANGE)` (`ZombieVillager`, `Mob`):
    // a binding-cursed stack goes into the villager's `SimpleContainer` at
    // `slot.getIndex() + 300` (mainhand → 300), and a stack whose drop chance is
    // above 1.0 (`DropChances.isPreserved`, `DropChances`) is spawned at
    // the feet. The mainhand is slot index 0, the offhand index 1
    // (`EquipmentSlot`).
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let zv = srv.summon(
        "minecraft:zombie_villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    let binding = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:binding_curse")
        .expect("binding curse") as i32;
    {
        let e = srv.server.entity_of_mut(zv).expect("zombie villager");
        let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else {
            panic!("not a mob")
        };
        let mut cursed = ItemStack {
            item: Item::from_name("minecraft:diamond_sword").expect("sword"),
            count: 1,
            patch: Default::default(),
        };
        cursed.patch.set_named("enchantments", DataComponent::Enchantments(vec![(binding, 1)]));
        mob.living.equipment[SLOT_MAINHAND] = cursed;
        mob.living.equipment[SLOT_OFFHAND] = ItemStack {
            item: Item::from_name("minecraft:iron_sword").expect("sword"),
            count: 1,
            patch: Default::default(),
        };
        mob.living.drop_chances[SLOT_OFFHAND] = 2.0;
        if let MobVariant::ZombieVillager { conversion_time, .. } = &mut mob.variant {
            *conversion_time = 1;
        }
    }
    // The timer runs out on the next conversion tick (`ZombieVillager.tick`).
    conversion_tick(&mut srv.server, zv);

    let cured = srv.server.entity_of(zv).expect("entity still live");
    assert_eq!(cured.kind.type_name(), "minecraft:villager", "the zombie villager was cured");
    assert_eq!(
        inventory_of(&srv, zv),
        vec![("minecraft:diamond_sword".into(), 1)],
        "the binding-cursed sword is kept in the villager's slot 300"
    );
    assert_eq!(ground_count(&srv, "minecraft:iron_sword"), 1, "the preserved offhand sword is dropped at the feet");
    assert_eq!(ground_count(&srv, "minecraft:diamond_sword"), 0, "the cursed sword never hits the ground");
}
