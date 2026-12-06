//! Mount equipment and chest inventory round-trips, from the UHC audit:
//! - a player-equip stores exactly ONE item in the slot (`Equippable.equipOnTarget`,
//!   `Equippable`: `itemStack.split(1)`; `AbstractHorse.equipBodyArmor`,
//!   `AbstractHorse`: `consumeAndReturn(1, player)`), never the whole held stack;
//! - that equip also marks the slot's drop guaranteed (`Mob.setGuaranteedDrop`,
//!   `Mob`; `DropChances.withGuaranteedDrop`, `DropChances`), so the
//!   saddle/carpet/horse armour always drops (`Mob.dropCustomDeathLoot`, `Mob`,
//!   reads a chance above 1.0 as preserved and then ignores `killedByPlayer`);
//! - the equipment roll EMPTIES the live slot it dropped (`Mob`) and a menu on the
//!   corpse refuses clicks (`ServerGamePacketListenerImpl`,
//!   `AbstractMountInventoryMenu`), so a kill cannot hand the same gear out twice;
//! - the mount menu's two equipment slots are `ArmorSlot`s (`HorseInventoryMenu`,
//!   `ArmorSlot`): only a compatible single item may move in, and only the slot the
//!   click wrote becomes a guaranteed drop;
//! - `PREVENT_EQUIPMENT_DROP` reads the stack's ACTIVE enchantments
//!   (`EnchantmentHelper.has`, `EnchantmentHelper`), never `stored_enchantments`;
//! - a chested mount death spawns every storage item and the chest block itself
//!   (`AbstractHorse.dropEquipment`, `AbstractHorse`;
//!   `AbstractChestedHorse.dropEquipment`, `AbstractChestedHorse`), because
//!   `LivingEntity.dropAllDeathLoot` runs `dropEquipment` outside `shouldDropLoot`
//!   (`LivingEntity`);
//! - a copper golem's preserved equipment drops outside that gate too
//!   (`CopperGolem`, `Mob`).
//!
//! Every test below fails on the pre-fix tree by construction.

use beichen_player::entity::living::{MobVariant, SLOT_BODY, SLOT_SADDLE};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::{DataComponent, ItemStack};

const N: &str = "MountDrops";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find_tagged(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} tagged {tag} missing"))
}

fn equipment(srv: &TestServer, eid: i32, slot: usize) -> ItemStack {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.equipment[slot].clone(),
        _ => panic!("not a mob"),
    }
}

fn hand_count(srv: &TestServer, item: &str) -> i32 {
    let p = srv.player(N);
    let slot = 36 + p.inventory.selected as usize;
    p.inventory.slots[slot]
        .0
        .as_ref()
        .filter(|s| s.item.name() == item)
        .map(|s| s.count)
        .unwrap_or(0)
}

/// Count the dropped item entities of `item` (the death scatter is random, the count is not).
fn dropped(srv: &TestServer, item: &str) -> i32 {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } if stack.item.name() == item => Some(stack.count),
            _ => None,
        })
        .sum()
}

/// The cursor the player holds: the open menu's when one is open (vanilla keeps ONE carried
/// stack, mirrored into the inventory on every click), else the inventory's.
fn cursor(srv: &TestServer) -> Option<ItemStack> {
    let p = srv.player(N);
    p.open_menu
        .as_ref()
        .map(|m| m.carried.0.clone())
        .unwrap_or_else(|| p.inventory.carried.0.clone())
}

/// How many `item` the corpse still carries in its equipment slots (any slot).
fn on_corpse(srv: &TestServer, eid: i32, item: &str) -> i32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m
            .living
            .equipment
            .iter()
            .filter(|s| s.item.name() == item)
            .map(|s| s.count)
            .sum(),
        _ => panic!("not a mob"),
    }
}

/// How many `item` the chested mount still carries in its storage.
fn in_storage(srv: &TestServer, eid: i32, item: &str) -> i32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Donkey { items, .. } | MobVariant::Mule { items, .. }
            | MobVariant::Llama { items, .. } | MobVariant::TraderLlama { items, .. } => items
                .iter()
                .filter(|s| s.item.name() == item)
                .map(|s| s.count)
                .sum(),
            _ => 0,
        },
        _ => panic!("not a mob"),
    }
}

fn drop_chance(srv: &TestServer, eid: i32, slot: usize) -> f32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.drop_chances[slot],
        _ => panic!("not a mob"),
    }
}

fn chest_bit(srv: &TestServer, eid: i32) -> Option<bool> {
    match srv.server.entity_of(eid)?.meta_value_at(19) {
        Some(mc_protocol::metadata::EntityDataValue::Boolean(v)) => Some(v),
        _ => None,
    }
}

fn item(name: &str) -> mc_data::item::Item {
    mc_data::item::Item::from_name(name).unwrap_or_else(|| panic!("{name} missing"))
}

fn enchantment_id(name: &str) -> i32 {
    mc_data::synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:enchantment")
        .unwrap()
        .entries
        .iter()
        .position(|entry| *entry == format!("minecraft:{name}"))
        .unwrap_or_else(|| panic!("{name} missing")) as i32
}

/// A stack carrying `stored_enchantments` (an enchanted book's contents).
fn stored_book(name: &str) -> ItemStack {
    let mut stack = ItemStack { item: item("minecraft:enchanted_book"), count: 1, patch: Default::default() };
    stack
        .patch
        .set_named("stored_enchantments", DataComponent::Enchantments(vec![(enchantment_id(name), 1)]));
    stack
}

/// A stack carrying an active `minecraft:enchantments` entry.
fn enchanted(name: &str) -> ItemStack {
    with_curse(name, "vanishing_curse")
}

/// A stack carrying one active curse: `vanishing_curse` (`PREVENT_EQUIPMENT_DROP`) or
/// `binding_curse` (`PREVENT_ARMOR_CHANGE`).
fn with_curse(name: &str, curse: &str) -> ItemStack {
    let mut stack = ItemStack { item: item(name), count: 1, patch: Default::default() };
    stack
        .patch
        .set_named("enchantments", DataComponent::Enchantments(vec![(enchantment_id(curse), 1)]));
    stack
}

/// Equip `stack` into the entity's `slot` the way a command/spawn does: the item is there, the
/// slot keeps the default drop chance.
fn put_on(srv: &mut TestServer, eid: i32, slot: usize, stack: ItemStack) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.equipment[slot] = stack;
        }
    }
}

/// The menu wire index of the player's selected hotbar slot (`add_player_slots` mirrors flat
/// 9..45 after the menu's own slots; a horse's menu has the two equipment slots only).
const HOTBAR_ZERO_SLOT: i16 = 29;

/// A held stack of 64 carpets equips ONE carpet into the llama's body slot and leaves 63 in the
/// hand (`Equippable.equipOnTarget`'s `split(1)`; `AbstractHorse.equipBodyArmor`'s
/// `consumeAndReturn(1, player)`). The pre-fix `equip_carpet` cloned the whole 64-stack into
/// `SLOT_BODY` while `use_player_item` consumed a single carpet, so the body slot held 64.
#[test]
fn a_held_carpet_stack_equips_exactly_one_on_a_llama() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:llama 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Strength:3,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:llama", "m");
    srv.give(N, "white_carpet", 64);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "white_carpet");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 2);

    let body = equipment(&srv, eid, SLOT_BODY);
    assert_eq!(body.item.name(), "minecraft:white_carpet", "the carpet reached the body slot");
    assert_eq!(body.count, 1, "the body slot takes one item, not the whole held stack");
    assert_eq!(hand_count(&srv, "minecraft:white_carpet"), 63, "the hand lost exactly one");

    // Behaviour of the guarantee: a non-player kill still drops the piece, whole and once.
    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    assert_eq!(dropped(&srv, "minecraft:white_carpet"), 1, "the equipped carpet drops once");
    assert_eq!(on_corpse(&srv, eid, "minecraft:white_carpet"), 0, "the corpse keeps no copy");
}

/// Horse armour reaches the body slot at all (`AbstractHorse.mobInteract`'s
/// `isEquippableInSlot(BODY)` arm): 26.3 keeps `#can_wear_horse_armor` on
/// `minecraft:entity_type`, so the old item-tag gate could never match and right-click did
/// nothing. The equipped piece is one item, from the same `equip_slot_one` split(1) the
/// carpet test covers, and it is a guaranteed drop.
#[test]
fn a_held_horse_armour_equips_exactly_one_on_a_horse() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    srv.give(N, "iron_horse_armor", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "iron_horse_armor");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 2);

    let body = equipment(&srv, eid, SLOT_BODY);
    assert_eq!(body.item.name(), "minecraft:iron_horse_armor", "the armour reached the body slot");
    assert_eq!(body.count, 1, "the body slot takes one item");
    assert_eq!(hand_count(&srv, "minecraft:iron_horse_armor"), 0, "the hand lost exactly one");

    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    assert_eq!(dropped(&srv, "minecraft:iron_horse_armor"), 1, "the equipped armour drops once");
    assert_eq!(on_corpse(&srv, eid, "minecraft:iron_horse_armor"), 0, "the corpse keeps no copy");
}

/// A player-placed saddle survives a non-player kill: `setGuaranteedDrop` leaves the slot
/// preserved (`chance 2.0 > 1.0`), which `Mob.dropCustomDeathLoot` reads as "drop it regardless
/// of `killedByPlayer`" (`Mob`). The pre-fix tree kept the default 0.085 chance and
/// deleted the saddle on any non-player death.
#[test]
fn a_player_placed_saddle_and_horse_armour_drop_on_a_non_player_kill() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    srv.give(N, "saddle", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "saddle");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 2);
    assert_eq!(
        equipment(&srv, eid, SLOT_SADDLE).item.name(),
        "minecraft:saddle",
        "the saddle is on the horse"
    );
    srv.give(N, "iron_horse_armor", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "iron_horse_armor");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 2);
    assert_eq!(
        equipment(&srv, eid, SLOT_BODY).item.name(),
        "minecraft:iron_horse_armor",
        "the armour is on the horse"
    );

    // No player in the damage source: `killedByPlayer` is false, so only the guaranteed
    // (preserved) roll can drop the two pieces.
    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    assert_eq!(dropped(&srv, "minecraft:saddle"), 1, "the player-placed saddle drops");
    assert_eq!(dropped(&srv, "minecraft:iron_horse_armor"), 1, "the player-placed armour drops");
}

/// A chested donkey's storage drops on death: `AbstractHorse.dropEquipment`
/// (`AbstractHorse`) spawns each `Items` stack and `AbstractChestedHorse.dropEquipment`
/// (`AbstractChestedHorse`) spawns the chest block and clears the flag. The pre-fix
/// `mobs::die` had no branch for `MobVariant::{Donkey,Mule,Llama,TraderLlama}`'s `items`, so the
/// diamonds, the ingots and the chest vanished.
#[test]
fn a_chested_donkeys_storage_and_chest_drop_on_death() {
    let (mut srv, mut c) = boot();
    srv.cmd(
        "summon minecraft:donkey 2.5 201.0 0.5 {NoAI:1b,Tame:1b,ChestedHorse:1b,\
         Items:[{Slot:0b,id:\"minecraft:diamond\",count:5},{Slot:1b,id:\"minecraft:gold_ingot\",count:3}],\
         Tags:[\"m\"]}",
    );
    // Let the client track the donkey: the metadata diff below is only sent to viewers.
    c.sync(&mut srv, 3);
    let eid = find_tagged(&srv, "minecraft:donkey", "m");
    assert_eq!(chest_bit(&srv, eid), Some(true), "the fixture loaded a chested donkey");
    assert_eq!(in_storage(&srv, eid, "minecraft:diamond"), 5, "the fixture loaded both stacks");

    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    // Conservation: every storage item exists exactly once, in the drops (the corpse keeps none).
    assert_eq!(
        dropped(&srv, "minecraft:diamond") + in_storage(&srv, eid, "minecraft:diamond"),
        5,
        "the storage stack drops whole"
    );
    assert_eq!(in_storage(&srv, eid, "minecraft:diamond"), 0, "the corpse storage empties");
    assert_eq!(dropped(&srv, "minecraft:gold_ingot"), 3, "the second storage stack drops");
    assert_eq!(dropped(&srv, "minecraft:chest"), 1, "the chest block itself drops");
    // `setChest(false)` dirties the synched bit (`AbstractChestedHorse`,
    // `SynchedEntityData`): the value alone would already read false on the server, so
    // the observable half is the queued metadata diff the next `set_entity_data` carries.
    assert_eq!(chest_bit(&srv, eid), Some(false), "the chest bit clears on the corpse");
    let queued = srv
        .server
        .entity_of_mut(eid)
        .and_then(|e| e.drain_meta_opt())
        .unwrap_or_default();
    assert!(
        queued.iter().any(|i| i.index == 19
            && i.value == mc_protocol::metadata::EntityDataValue::Boolean(false)),
        "the cleared chest bit is queued for the corpse's viewers: {queued:?}"
    );
}

/// BLOCKER regression: a lethal hit drops the player-placed gear AND empties the live slot
/// (`Mob`), and the menu still open on the corpse refuses the click that follows in
/// the same event drain (`ServerGamePacketListenerImpl`,
/// `AbstractMountInventoryMenu`). Counting the world, the cursor and the corpse, the
/// saddle exists exactly once; the pre-fix tree dropped a clone and kept the live slot, so the
/// click took a second saddle onto the cursor.
#[test]
fn a_mount_menu_cannot_resell_the_gear_a_lethal_hit_dropped() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    srv.give(N, "saddle", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "saddle");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 2);
    assert_eq!(equipment(&srv, eid, SLOT_SADDLE).item.name(), "minecraft:saddle");

    // Sneak-open the mount menu and let the client see it.
    c.interact_entity_sneak(&mut srv, eid, 0);
    c.sync(&mut srv, 3);
    assert!(srv.player(N).open_menu.is_some(), "the mount menu is open");

    // The lethal hit happens in the world; the click packet follows in the next event drain,
    // still before the player tick's `close_if_invalid`.
    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 3);

    assert_eq!(dropped(&srv, "minecraft:saddle"), 1, "the death drop holds the one saddle");
    assert_eq!(cursor(&srv).map(|s| s.count).unwrap_or(0), 0, "the corpse's menu cannot take it");
    assert_eq!(on_corpse(&srv, eid, "minecraft:saddle"), 0, "the live slot was emptied with the drop");
    assert_eq!(hand_count(&srv, "minecraft:saddle"), 0, "the player owns no second saddle");
    assert!(
        srv.player(N).open_menu.is_none(),
        "the player tick closes the dead mount's menu"
    );
}

/// The other half of the blocker: `AbstractMountInventoryMenu.stillValid` refuses a dead mount, so
/// a piece that stays on the corpse (here an actively cursed saddle, which `PREVENT_EQUIPMENT_DROP`
/// keeps out of the drop) cannot be taken through the still-open menu either.
#[test]
fn a_dead_mounts_menu_refuses_clicks_even_when_the_gear_stays() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    put_on(&mut srv, eid, SLOT_SADDLE, enchanted("minecraft:saddle"));
    // A player equip gives the slot the preserved chance, as if put on through the menu.
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.drop_chances[SLOT_SADDLE] = 2.0;
        }
    }
    c.interact_entity_sneak(&mut srv, eid, 0);
    c.sync(&mut srv, 3);
    assert!(srv.player(N).open_menu.is_some(), "the mount menu is open");

    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    assert_eq!(dropped(&srv, "minecraft:saddle"), 0, "the curse keeps the saddle out of the drop");
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 3);

    assert_eq!(cursor(&srv).map(|s| s.count).unwrap_or(0), 0, "the dead mount's menu took nothing");
    assert_eq!(on_corpse(&srv, eid, "minecraft:saddle"), 1, "the saddle stays on the corpse");
}

/// `PREVENT_EQUIPMENT_DROP` is `EnchantmentHelper.has` over the ACTIVE `enchantments` component
/// (`EnchantmentHelper`): a Vanishing book's `stored_enchantments` are the
/// recipes it holds, so the book itself is an ordinary item and drops out of a mount's storage.
/// The pre-fix predicate matched stored enchantments and deleted the book.
#[test]
fn a_stored_vanishing_book_in_a_donkeys_chest_drops() {
    let (mut srv, _c) = boot();
    srv.cmd(
        "summon minecraft:donkey 2.5 201.0 0.5 {NoAI:1b,Tame:1b,ChestedHorse:1b,Tags:[\"m\"]}",
    );
    srv.tick_n(2);
    let eid = find_tagged(&srv, "minecraft:donkey", "m");
    let book = stored_book("vanishing_curse");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Donkey { items, .. } = &mut m.variant {
                if items.is_empty() {
                    items.push(book.clone());
                } else {
                    items[0] = book.clone();
                }
            }
        }
    }
    assert_eq!(in_storage(&srv, eid, "minecraft:enchanted_book"), 1, "the fixture holds the book");

    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    assert_eq!(
        dropped(&srv, "minecraft:enchanted_book") + in_storage(&srv, eid, "minecraft:enchanted_book"),
        1,
        "the stored-Vanishing book is conserved"
    );
    assert_eq!(dropped(&srv, "minecraft:enchanted_book"), 1, "the book drops out of the storage");
}

/// The active-enchantment side: a saddle carrying `vanishing_curse` in its real `enchantments`
/// component carries `PREVENT_EQUIPMENT_DROP`, so `Mob.dropCustomDeathLoot` skips it even though
/// its slot is preserved (`Mob`). The pre-fix roll never consulted the effect.
#[test]
fn an_actively_cursed_equipment_piece_stays_on_the_corpse() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    srv.tick_n(2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    put_on(&mut srv, eid, SLOT_SADDLE, enchanted("minecraft:saddle"));
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.drop_chances[SLOT_SADDLE] = 2.0;
        }
    }

    // A player kill too: `killedByPlayer` is not the gate the curse overrides.
    let killer = srv.eid(N);
    hurt_mob(
        &mut srv.server,
        eid,
        &mk_simple_source("minecraft:player_attack"),
        1000.0,
        Some(killer),
    );
    assert_eq!(dropped(&srv, "minecraft:saddle"), 0, "the cursed saddle never drops");
    assert_eq!(on_corpse(&srv, eid, "minecraft:saddle"), 1, "the cursed saddle stays on the corpse");
}

/// The mount menu's two equipment slots are `ArmorSlot`s: a compatible piece moves in, gets
/// `setGuaranteedDrop` (`Mob.setTheItem`, `Mob`) because the click WROTE that slot,
/// and drops to a non-player kill. A bulk ordinary stack is refused by
/// `ArmorSlot.mayPlace`/`getMaxStackSize` (`ArmorSlot`), so the body slot stays empty.
#[test]
fn a_valid_menu_equip_is_guaranteed_and_a_bulk_stack_is_refused() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    srv.give(N, "iron_horse_armor", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "iron_horse_armor");
    c.sync(&mut srv, 2);
    c.interact_entity_sneak(&mut srv, eid, 0);
    c.sync(&mut srv, 3);
    assert!(srv.player(N).open_menu.is_some(), "the mount menu is open");

    // Pick the armour off the hotbar onto the cursor, then place it in the body slot.
    c.click_open(&mut srv, HOTBAR_ZERO_SLOT);
    c.click_open(&mut srv, 1);
    c.sync(&mut srv, 2);
    assert_eq!(
        equipment(&srv, eid, SLOT_BODY).item.name(),
        "minecraft:iron_horse_armor",
        "the menu put the armour on"
    );
    assert_eq!(equipment(&srv, eid, SLOT_BODY).count, 1, "one item, not a stack");

    // Leave the menu (the write-back runs per click; the gear is on the mount now).
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    assert_eq!(
        dropped(&srv, "minecraft:iron_horse_armor"),
        1,
        "a menu equip is a guaranteed drop"
    );

    // A bulk ordinary stack cannot enter either equipment slot.
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    srv.give(N, "dirt", 64);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "dirt");
    c.sync(&mut srv, 2);
    c.interact_entity_sneak(&mut srv, eid, 0);
    c.sync(&mut srv, 3);
    c.click_open(&mut srv, HOTBAR_ZERO_SLOT);
    c.click_open(&mut srv, 1);
    c.sync(&mut srv, 2);
    assert!(
        equipment(&srv, eid, SLOT_BODY).is_empty(),
        "the body slot refuses an ordinary bulk stack"
    );
    assert_eq!(
        cursor(&srv).map(|s| (s.item.name().to_string(), s.count)),
        Some(("minecraft:dirt".to_string(), 64)),
        "the refused stack stays on the cursor"
    );
}

/// An unrelated click must not turn pre-existing (command/spawn) gear into player-owned gear:
/// only the equipment slot the click actually wrote is promoted (`Mob.setTheItem`,
/// `Mob`). The pre-fix write-back promoted both slots on every click.
#[test]
fn an_unrelated_menu_click_leaves_pre_existing_gear_alone() {
    let (mut srv, mut c) = boot();
    srv.cmd(
        "summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"],\
         equipment:{saddle:{id:\"minecraft:saddle\",count:1},\
         body:{id:\"minecraft:iron_horse_armor\",count:1}}}",
    );
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    assert_eq!(equipment(&srv, eid, SLOT_BODY).item.name(), "minecraft:iron_horse_armor");
    let saddle_before = drop_chance(&srv, eid, SLOT_SADDLE);
    let body_before = drop_chance(&srv, eid, SLOT_BODY);

    c.interact_entity_sneak(&mut srv, eid, 0);
    c.sync(&mut srv, 3);
    assert!(srv.player(N).open_menu.is_some(), "the mount menu is open");
    // An empty hotbar slot: the cursor stays empty and nothing moves.
    c.click_open(&mut srv, HOTBAR_ZERO_SLOT);
    c.sync(&mut srv, 2);

    assert_eq!(drop_chance(&srv, eid, SLOT_SADDLE), saddle_before, "the saddle slot is untouched");
    assert_eq!(drop_chance(&srv, eid, SLOT_BODY), body_before, "the body slot is untouched");
    assert_eq!(equipment(&srv, eid, SLOT_BODY).item.name(), "minecraft:iron_horse_armor");
}

/// `HorseInventoryMenu`'s saddle and body slots are `ArmorSlot`s (`HorseInventoryMenu`),
/// so `ArmorSlot.mayPickup` (`ArmorSlot`) applies to them too: a stack carrying
/// `minecraft:prevent_armor_change` (`minecraft:binding_curse`) cannot be taken by a non-creative
/// player, while creative may. The pre-fix `slot_may_pickup` applied the lock only to
/// `SlotKind::Armor` and left `SlotKind::MountEquip` on the plain `Slot.mayPickup`, so a bound
/// saddle came out of a mount's menu in survival.
#[test]
fn a_binding_cursed_saddle_cannot_be_taken_from_a_mounts_menu() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    // A command/datapack saddle: the anvil cannot produce one from the vanilla item set, but a
    // `/give` saddle with the enchantments component is exactly what the server holds.
    put_on(&mut srv, eid, SLOT_SADDLE, with_curse("minecraft:saddle", "binding_curse"));

    c.interact_entity_sneak(&mut srv, eid, 0);
    c.sync(&mut srv, 3);
    assert!(srv.player(N).open_menu.is_some(), "the mount menu is open");

    // Survival: the bound saddle stays in the mount's saddle slot.
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert_eq!(
        equipment(&srv, eid, SLOT_SADDLE).item.name(),
        "minecraft:saddle",
        "survival cannot take the bound saddle out of the mount's menu"
    );
    assert!(cursor(&srv).is_none(), "the refused saddle never reaches the cursor");

    // Creative: `mayPickup`'s creative arm lets it out.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 2);
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        equipment(&srv, eid, SLOT_SADDLE).is_empty(),
        "creative takes the bound saddle"
    );
    assert_eq!(
        cursor(&srv).map(|s| s.item.name().to_string()).as_deref(),
        Some("minecraft:saddle"),
        "the saddle is on the creative player's cursor"
    );

    // The lock is the curse, not the slot: a plain saddle is takeable in survival.
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:horse", "m");
    put_on(&mut srv, eid, SLOT_SADDLE, ItemStack { item: item("minecraft:saddle"), count: 1, patch: Default::default() });
    c.interact_entity_sneak(&mut srv, eid, 0);
    c.sync(&mut srv, 3);
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(equipment(&srv, eid, SLOT_SADDLE).is_empty(), "a plain saddle comes out in survival");
    assert_eq!(
        cursor(&srv).map(|s| s.item.name().to_string()).as_deref(),
        Some("minecraft:saddle"),
        "the plain saddle is on the cursor"
    );
}

/// `Horse.mobInteract`/`ZombieHorse.mobInteract` (`Horse`,
/// `ZombieHorse`) send an untamed mount holding a non-food item to `makeMad` before
/// `super.mobInteract`, and `AbstractHorse.mobInteract`'s first gate
/// (`AbstractHorse`) sends babies to `Animal.mobInteract`: neither path equips body
/// armour. The pre-fix armour branch ran before both refusals.
#[test]
fn an_untamed_horse_and_a_foal_refuse_body_armour() {
    let (mut srv, mut c) = boot();
    // Untamed adult horse.
    srv.cmd("summon minecraft:horse 2.5 201.0 0.5 {NoAI:1b,Tags:[\"untamed\"]}");
    // Tamed foal.
    srv.cmd("summon minecraft:horse 3.5 201.0 0.5 {NoAI:1b,Tame:1b,Age:-24000,Tags:[\"foal\"]}");
    c.sync(&mut srv, 2);
    let untamed = find_tagged(&srv, "minecraft:horse", "untamed");
    let foal = find_tagged(&srv, "minecraft:horse", "foal");

    for (eid, what) in [(untamed, "an untamed horse"), (foal, "a foal")] {
        srv.give(N, "iron_horse_armor", 1);
        c.sync(&mut srv, 2);
        c.hold(&mut srv, "iron_horse_armor");
        c.sync(&mut srv, 2);
        c.interact_entity(&mut srv, eid, 0);
        c.sync(&mut srv, 2);
        assert!(
            equipment(&srv, eid, SLOT_BODY).is_empty(),
            "{what} takes no body armour"
        );
        assert_eq!(hand_count(&srv, "minecraft:iron_horse_armor"), 1, "{what} leaves the armour in hand");
        // Clear the hand for the next case.
        srv.cmd(&format!("clear {N} minecraft:iron_horse_armor"));
        c.sync(&mut srv, 2);
    }

    // A tamed adult still equips (`AbstractHorse`), so the refusal is the gates and
    // not a broken path.
    let adult = {
        srv.cmd("summon minecraft:horse 4.5 201.0 0.5 {NoAI:1b,Tame:1b,Tags:[\"adult\"]}");
        c.sync(&mut srv, 2);
        find_tagged(&srv, "minecraft:horse", "adult")
    };
    srv.give(N, "iron_horse_armor", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "iron_horse_armor");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, adult, 0);
    c.sync(&mut srv, 2);
    assert_eq!(
        equipment(&srv, adult, SLOT_BODY).item.name(),
        "minecraft:iron_horse_armor",
        "a tamed adult takes the armour"
    );
}

/// A llama's carpet is body-slot equipment through the stack's `equippable` component
/// (`Equippable.llamaSwag`: slot BODY, allowed entities LLAMA/TRADER_LLAMA,
/// `Equippable`), not a `_carpet` name suffix: moss and pale moss carpets have no
/// `equippable` component (`Items`) and are not llama equipment. The pre-fix suffix
/// check put a moss carpet on the llama.
#[test]
fn llama_carpets_need_the_body_equippable_component() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:llama 2.5 201.0 0.5 {NoAI:1b,Tame:1b,Strength:3,Tags:[\"m\"]}");
    c.sync(&mut srv, 2);
    let eid = find_tagged(&srv, "minecraft:llama", "m");

    for carpet in ["moss_carpet", "pale_moss_carpet"] {
        srv.give(N, carpet, 1);
        c.sync(&mut srv, 2);
        c.hold(&mut srv, carpet);
        c.sync(&mut srv, 2);
        c.interact_entity(&mut srv, eid, 0);
        c.sync(&mut srv, 2);
        assert!(
            equipment(&srv, eid, SLOT_BODY).is_empty(),
            "{carpet} has no equippable component, so the body slot stays empty"
        );
        assert_eq!(hand_count(&srv, &format!("minecraft:{carpet}")), 1, "{carpet} stays in hand");
        srv.cmd(&format!("clear {N} minecraft:{carpet}"));
        c.sync(&mut srv, 2);
    }
}

/// `AbstractChestedHorse.mobInteract` (`AbstractChestedHorse`) runs its
/// `!isTamed()` arm BEFORE the chest and body-slot arms, and neither `Llama` nor `TraderLlama`
/// overrides `mobInteract` in 26.3 (no `mobInteract` in `Llama`/`TraderLlama`), so an
/// untamed llama of either species rears (`makeMad`, SUCCESS) at ANY held item — a carpet
/// included — and is never mounted. The pre-fix `item_interact` returned `None` for the untamed
/// llama, so `mob_interact` fell through to `doPlayerRide` and mounted the player.
#[test]
fn an_untamed_llama_makes_mad_at_a_held_carpet_and_never_mounts() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:llama 2.5 201.0 0.5 {NoAI:1b,Strength:3,Tags:[\"wild\"]}");
    srv.cmd("summon minecraft:trader_llama 4.5 201.0 0.5 {NoAI:1b,Strength:3,Tags:[\"wild_trader\"]}");
    c.sync(&mut srv, 2);

    for (kind, tag) in [("minecraft:llama", "wild"), ("minecraft:trader_llama", "wild_trader")] {
        let eid = find_tagged(&srv, kind, tag);
        srv.give(N, "white_carpet", 1);
        c.sync(&mut srv, 2);
        c.hold(&mut srv, "white_carpet");
        c.sync(&mut srv, 2);
        let events = c.entity_events.len();
        c.interact_entity(&mut srv, eid, 0);
        c.sync(&mut srv, 2);

        assert!(
            c.entity_events[events..]
                .iter()
                .any(|&(e, id)| e == eid && id == mc_data::entity_event::TAMING_FAILED),
            "{kind}: the untamed mount rears (makeMad) at a held carpet, events: {:?}",
            &c.entity_events[events..]
        );
        assert_eq!(srv.player(N).vehicle, None, "{kind}: an untamed mount never takes the rider");
        assert!(
            equipment(&srv, eid, SLOT_BODY).is_empty(),
            "{kind}: the refused carpet stays out of the body slot"
        );
        assert_eq!(hand_count(&srv, "minecraft:white_carpet"), 1, "{kind}: the carpet stays in hand");
        srv.cmd(&format!("clear {N} minecraft:white_carpet"));
        c.sync(&mut srv, 2);
    }

    // The contrast: a TAMED adult llama equips the carpet (`super.mobInteract`'s body arm)
    // without rearing, so the refusal above is the tame gate and not a broken equip path.
    srv.cmd("summon minecraft:llama 6.5 201.0 0.5 {NoAI:1b,Tame:1b,Strength:3,Tags:[\"tamed\"]}");
    c.sync(&mut srv, 2);
    let tamed = find_tagged(&srv, "minecraft:llama", "tamed");
    srv.give(N, "white_carpet", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "white_carpet");
    c.sync(&mut srv, 2);
    let events = c.entity_events.len();
    c.interact_entity(&mut srv, tamed, 0);
    c.sync(&mut srv, 2);
    assert_eq!(
        equipment(&srv, tamed, SLOT_BODY).item.name(),
        "minecraft:white_carpet",
        "a tamed adult llama takes the carpet"
    );
    assert_eq!(hand_count(&srv, "minecraft:white_carpet"), 0, "the hand lost exactly one");
    assert!(
        !c.entity_events[events..]
            .iter()
            .any(|&(e, id)| e == tamed && id == mc_data::entity_event::TAMING_FAILED),
        "a tamed llama does not rear at equipment"
    );
}

/// `CopperGolem.dropEquipment` (`CopperGolem`) runs `dropPreservedEquipment`
/// (`Mob`) OUTSIDE `shouldDropLoot`: the poppy the golem keeps in its antenna slot
/// (equipment slot SADDLE, `setGuaranteedDrop` on offer) drops even with `doMobLoot` off and a
/// non-player killer. The pre-fix hunk only set the chance, so the ordinary loot gate swallowed
/// the drop.
#[test]
fn a_copper_golems_preserved_antenna_drops_outside_the_loot_gate() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule mob_drops false");
    srv.cmd("summon minecraft:copper_golem 2.5 201.0 0.5 {NoAI:1b,Tags:[\"m\"]}");
    srv.tick_n(2);
    let eid = find_tagged(&srv, "minecraft:copper_golem", "m");
    // The state `OfferFlowerGoal` leaves (`OfferFlowerGoal`): the poppy in the antenna
    // slot with a guaranteed drop.
    put_on(
        &mut srv,
        eid,
        SLOT_SADDLE,
        ItemStack { item: item("minecraft:poppy"), count: 1, patch: Default::default() },
    );
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.drop_chances[SLOT_SADDLE] = 2.0;
        }
    }

    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
    assert_eq!(dropped(&srv, "minecraft:poppy"), 1, "the preserved antenna drops with doMobLoot off");
    assert_eq!(on_corpse(&srv, eid, "minecraft:poppy"), 0, "the antenna slot empties with the drop");
}
