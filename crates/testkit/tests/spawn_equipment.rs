//! Spawn equipment (`Mob.populateDefaultEquipmentSlots` `Mob`, `populateDefaultEquipmentEnchantments`
//! `Mob`, `Zombie.finalizeSpawn` `Zombie`, `Drowned.finalizeSpawn` `Drowned`)
//! and the zombie/skeleton pick-up (`Mob.pickUpItem` `Mob`, `equipItemIfPossible` `Mob`).
//!
//! Every assertion reads what a connected client gets (`set_equipment`, through the viewer mirror), not the
//! server state alone, except the guaranteed-drop chance, which the wire never carries.

use beichen_player::entity::living::{SLOT_HEAD, SLOT_OFFHAND};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::summon_mob_raw;
use beichen_server::gameplay::passengers;
use beichen_server::gameplay::spawning::{finalize_spawn_for_reason, DifficultyInstance, GroupData};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_data::math::Vec3;
use mc_protocol::item::{DataComponent, ItemStack};

const N: &str = "SpawnEquipT";
/// Wire ordinals (`EquipmentSlot::to_ordinal`): offhand 1, feet 2, legs 3, chest 4, head 5.
const MAINHAND: i32 = 0;
const OFFHAND: i32 = 1;
const HEAD: i32 = 5;
const ARMOUR: std::ops::RangeInclusive<i32> = 2..=5;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // Creative: the zombies cannot hurt the player, and a creative player is never a pick-up target.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `DifficultyInstance` at the top of the scale: hard, the day and the local time past their caps, a full moon.
/// `special = 1.0` (`DifficultyInstance.getSpecialMultiplier`, `DifficultyInstance`).
fn high() -> DifficultyInstance {
    DifficultyInstance::new(3, 1_512_000, 3_600_000, 1.0)
}

/// Easy, a new chunk: `effective < 2`, so `special = 0` and no spawn equipment roll can succeed.
fn easy() -> DifficultyInstance {
    DifficultyInstance::new(1, 0, 0, 0.0)
}

fn stack(name: &str) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count: 1, patch: Default::default() }
}

fn summon(srv: &mut TestServer, kind: &str, at: Vec3) -> i32 {
    summon_mob_raw(&mut srv.server, beichen_world::LevelId::OVERWORLD, kind, at).expect("mob spawns")
}

/// The item a client shows in wire slot `ordinal` of mob `eid` (`None` when empty).
fn worn(c: &FakeClient, eid: i32, ordinal: i32) -> Option<ItemStack> {
    c.entities
        .get(&eid)?
        .equipment
        .iter()
        .find(|(o, _)| *o == ordinal)
        .and_then(|(_, s)| s.0.clone())
        .filter(|s| s.count > 0)
}

fn has_enchantments(stack: &ItemStack) -> bool {
    matches!(stack.patch.get_named("enchantments"), Some(DataComponent::Enchantments(v)) if !v.is_empty())
}

fn wears_armour(c: &FakeClient, eid: i32) -> bool {
    ARMOUR.clone().any(|o| worn(c, eid, o).is_some())
}

/// The number of enchanted items any of `eids` wears, as the client shows them.
fn enchanted_worn(c: &FakeClient, eids: &[i32]) -> usize {
    eids.iter()
        .flat_map(|&e| (0..=5).filter_map(move |o| worn(c, e, o)))
        .filter(has_enchantments)
        .count()
}

fn with_mob<R>(srv: &mut TestServer, eid: i32, f: impl FnOnce(&mut beichen_player::entity::living::MobData) -> R) -> R {
    let e = srv.server.entity_of_mut(eid).expect("entity");
    let EntData::Mob(m) = &mut e.data else { panic!("a mob") };
    f(m)
}

fn drop_chance(srv: &TestServer, eid: i32, slot: usize) -> f32 {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => m.living.drop_chances[slot],
        _ => panic!("a mob"),
    }
}

fn spawn_item(srv: &mut TestServer, at: Vec3, name: &str) -> i32 {
    let eid = beichen_server::gameplay::entities::spawn_item_entity(
        &mut srv.server,
        beichen_world::LevelId::OVERWORLD,
        at,
        stack(name),
    )
    .expect("item entity");
    // A dropped item is picked up after its delay (`ItemEntity.hasPickUpDelay`); the test drops with none.
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Item { pickup_delay, .. } = &mut e.data {
            *pickup_delay = 0;
        }
    }
    eid
}

#[test]
fn zombies_at_high_difficulty_wear_armour_at_the_vanilla_rate_and_some_is_enchanted() {
    let (mut srv, mut c) = boot();
    let at = Vec3::new(8.5, 201.0, 8.5);
    let diff = high();
    let eids: Vec<i32> = (0..200)
        .map(|_| {
            let eid = summon(&mut srv, "minecraft:zombie", at);
            // `Zombie.finalizeSpawn` (`Zombie`) as a natural spawn.
            finalize_spawn_for_reason(&mut srv.server, eid, &diff, None, "natural");
            eid
        })
        .collect();
    srv.tick_n(2);
    c.sync(&mut srv, 4);

    let armoured = eids.iter().filter(|&&e| wears_armour(&c, e)).count();
    assert!(
        (15..=50).contains(&armoured),
        "about 15% of 200 zombies wear armour at special 1.0, the client saw {armoured}"
    );
    // `enchantSpawnedArmor`: 0.5 * special per piece (`Mob`); some piece must carry an enchantment.
    let enchanted = enchanted_worn(&c, &eids);
    assert!(enchanted >= 1, "an armour piece is enchanted from mob_spawn_equipment, the client saw {enchanted}");
}

#[test]
fn easy_zombies_wear_no_spawn_armour_and_no_enchanted_gear() {
    let (mut srv, mut c) = boot();
    let at = Vec3::new(8.5, 201.0, 8.5);
    let diff = easy();
    let eids: Vec<i32> = (0..200)
        .map(|_| {
            let eid = summon(&mut srv, "minecraft:zombie", at);
            finalize_spawn_for_reason(&mut srv.server, eid, &diff, None, "natural");
            eid
        })
        .collect();
    srv.tick_n(2);
    c.sync(&mut srv, 4);

    // `special` is 0 on easy: the armour roll (`0.15 * special`) and both enchant rolls never succeed.
    let armoured = eids.iter().filter(|&&e| wears_armour(&c, e)).count();
    assert_eq!(armoured, 0, "no zombie wears armour on easy, the client saw {armoured}");
    let enchanted = enchanted_worn(&c, &eids);
    assert_eq!(enchanted, 0, "nothing is enchanted on easy, the client saw {enchanted}");
}

#[test]
fn a_cured_zombie_villager_rolls_no_spawn_equipment() {
    let (mut srv, mut c) = boot();
    let at = Vec3::new(8.5, 201.0, 8.5);
    let diff = high();
    // `Zombie.finalizeSpawn(…, CONVERSION, ZombieGroupData(false, true))` (`Zombie`): the equipment pass
    // is gated off (`Zombie`), at the same difficulty that gives a natural zombie armour.
    let group = || GroupData {
        zombie_baby: false,
        zombie_can_spawn_jockey: true,
        ageable_group_size: 0,
        llama_variant: None,
        horse_variant: None,
        spider_effect: None,
        tropical_variant: None,
        axolotl_variants: None,
    };
    let eids: Vec<i32> = (0..200)
        .map(|_| {
            let eid = summon(&mut srv, "minecraft:zombie", at);
            finalize_spawn_for_reason(&mut srv.server, eid, &diff, Some(group()), "conversion");
            eid
        })
        .collect();
    srv.tick_n(2);
    c.sync(&mut srv, 4);

    let armoured = eids.iter().filter(|&&e| wears_armour(&c, e)).count();
    assert_eq!(armoured, 0, "a conversion does not re-roll armour, the client saw {armoured}");
}

#[test]
fn a_zombie_with_loot_pickup_takes_a_better_helmet_and_keeps_it_guaranteed() {
    let (mut srv, mut c) = boot();
    let taker_at = Vec3::new(4.5, 201.0, 4.5);
    let wearer_at = Vec3::new(14.5, 201.0, 4.5);
    let taker = summon(&mut srv, "minecraft:zombie", taker_at);
    let wearer = summon(&mut srv, "minecraft:zombie", wearer_at);
    with_mob(&mut srv, taker, |m| m.can_pick_up_loot = true);
    with_mob(&mut srv, wearer, |m| {
        m.can_pick_up_loot = true;
        m.living.equipment[SLOT_HEAD] = stack("minecraft:diamond_helmet");
    });
    let iron = spawn_item(&mut srv, taker_at, "minecraft:iron_helmet");
    let leather = spawn_item(&mut srv, wearer_at, "minecraft:leather_helmet");
    srv.tick_n(6);
    c.sync(&mut srv, 4);

    // `equipItemIfPossible`: an iron helmet (armour 2) beats an empty head (`compareArmor` with empty current).
    assert_eq!(
        worn(&c, taker, HEAD).map(|s| s.item.name()),
        Some("minecraft:iron_helmet"),
        "the client sees the taken helmet on the taker"
    );
    // `setItemSlotAndDropWhenKilled` → `setGuaranteedDrop` (`Mob`): drop chance 2.0.
    assert_eq!(drop_chance(&srv, taker, SLOT_HEAD), 2.0, "a picked-up helmet is guaranteed to drop");
    assert!(srv.server.entity_of(iron).is_none(), "the taken item entity is gone");

    // A leather helmet (armour 1) does not beat the diamond helmet (armour 3): the wearer keeps its own. The
    // refused armour then falls back to an empty main hand (`Mob`), where it is taken.
    assert_eq!(
        worn(&c, wearer, HEAD).map(|s| s.item.name()),
        Some("minecraft:diamond_helmet"),
        "the wearer keeps the better helmet"
    );
    assert_eq!(
        worn(&c, wearer, MAINHAND).map(|s| s.item.name()),
        Some("minecraft:leather_helmet"),
        "the refused leather helmet is held in the empty main hand"
    );
    assert!(srv.server.entity_of(leather).is_none(), "the taken leather helmet's item entity is gone");
}

#[test]
fn drowned_shells_at_high_difficulty_are_guaranteed_to_drop() {
    let (mut srv, mut c) = boot();
    let at = Vec3::new(8.5, 201.0, 8.5);
    let diff = high();
    let eids: Vec<i32> = (0..200)
        .map(|_| {
            let eid = summon(&mut srv, "minecraft:drowned", at);
            // `Drowned.finalizeSpawn` (`Drowned`): an empty offhand takes a nautilus shell at 3%.
            finalize_spawn_for_reason(&mut srv.server, eid, &diff, None, "natural");
            eid
        })
        .collect();
    srv.tick_n(2);
    c.sync(&mut srv, 4);

    let shelled: Vec<i32> = eids
        .iter()
        .copied()
        .filter(|&e| worn(&c, e, OFFHAND).map(|s| s.item.name()) == Some("minecraft:nautilus_shell"))
        .collect();
    // 3% of 200 is 6: the window covers the binomial spread.
    assert!((1..=20).contains(&shelled.len()), "about 3% of 200 drowned carry a shell, the client saw {}", shelled.len());
    for e in shelled {
        assert_eq!(drop_chance(&srv, e, SLOT_OFFHAND), 2.0, "a shell is guaranteed to drop");
    }
}

/// `Drowned.finalizeSpawn` (`Drowned`): a natural drowned that holds a trident rolls 50% for a
/// `zombie_nautilus` mount and rides it. A trident is the `nextFloat() > 0.9` arm of
/// `Drowned.populateDefaultEquipmentSlots` (`Drowned`, about 6% of drowned), so 400 natural
/// spawns hold about 25 tridents and ride about 12 nautiluses.
#[test]
fn natural_drowned_holding_a_trident_sometimes_ride_a_zombie_nautilus() {
    let (mut srv, _c) = boot();
    let at = Vec3::new(8.5, 201.0, 8.5);
    let diff = high();
    let drowned: Vec<i32> = (0..400)
        .map(|_| {
            let eid = summon(&mut srv, "minecraft:drowned", at);
            finalize_spawn_for_reason(&mut srv.server, eid, &diff, None, "natural");
            eid
        })
        .collect();
    // A baby drowned can take a chicken jockey from the zombie path, so only the nautilus mounts count.
    let nautiluses: Vec<i32> = drowned
        .iter()
        .filter_map(|&d| passengers::vehicle_of(&srv.server, d))
        .filter(|&r| srv.server.entity_of(r).is_some_and(|e| e.kind.type_name() == "minecraft:zombie_nautilus"))
        .collect();
    assert!(!nautiluses.is_empty(), "about 12 of 400 natural drowned ride a zombie nautilus, none did");
}
