//! `Fox.canHoldItem` and `Fox.pickUpItem` (`Fox`). A fox takes a food item into an empty mouth, or into a mouth
//! that holds a non-food item once its eating timer has started (`ticksSinceEaten > 0`); the item it was carrying is spat
//! out in front of it (`spitOutItem`, a 40-tick pickup delay). A fox that is already holding food takes no more food
//! (`!isConsumableFood(held)`), and a non-food offer is refused (`isConsumableFood(item)`).

use beichen_player::entity::living::{MobVariant, SLOT_MAINHAND};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

const FOOD: &str = "minecraft:apple";
const CARRIED: &str = "minecraft:stick";
const NOT_FOOD: &str = "minecraft:cobblestone";

fn item(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(name).expect("item"),
        count,
        patch: Default::default(),
    }
}

/// A fox at the floor centre holding `held`, with its eating timer set to `ticks`.
fn boot_fox(held: &str, ticks: i32) -> (TestServer, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    let fox = srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{CanPickUpLoot:1b}");
    let e = srv.server.overworld_mut().entities.get_mut(fox).expect("fox");
    if let EntData::Mob(m) = &mut e.data {
        m.living.equipment[SLOT_MAINHAND] = item(held, 1);
        if let MobVariant::Fox { ticks_since_eaten, .. } = &mut m.variant {
            *ticks_since_eaten = ticks;
        }
    }
    (srv, fox)
}

/// Drops one `name` at the fox's feet and runs the pickup window (the item's pickup delay is 10 ticks).
fn offer(srv: &mut TestServer, name: &str) {
    entities::spawn_item_entity(&mut srv.server, LevelId::OVERWORLD, Vec3::new(0.5, 201.0, 0.5), item(name, 1))
        .expect("offer");
    srv.tick_n(30);
}

fn mouth(srv: &TestServer, fox: i32) -> ItemStack {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == fox).expect("fox");
    match &e.data {
        EntData::Mob(m) => m.living.equipment[SLOT_MAINHAND].clone(),
        _ => panic!("not a mob"),
    }
}

fn ticks_of(srv: &TestServer, fox: i32) -> i32 {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == fox).expect("fox");
    match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Fox { ticks_since_eaten, .. } => *ticks_since_eaten,
            _ => panic!("not a fox"),
        },
        _ => panic!("not a mob"),
    }
}

/// The count of loose items named `name` in the overworld.
fn loose(srv: &TestServer, name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == name => Some(stack.count),
            _ => None,
        })
        .sum()
}

/// A fox that has started eating takes an apple into its mouth and spits out the stick it was carrying (Fox).
/// The eating timer restarts at the pickup.
#[test]
fn a_fox_that_started_eating_takes_new_food_and_spits_the_old() {
    let (mut srv, fox) = boot_fox(CARRIED, 5);
    srv.tick_n(2);
    offer(&mut srv, FOOD);
    assert_eq!(mouth(&srv, fox).item.name(), FOOD, "the mouth now holds the apple");
    assert_eq!(mouth(&srv, fox).count, 1, "the mouth holds one apple");
    assert_eq!(loose(&srv, CARRIED), 1, "the stick is spat out on the ground");
    assert_eq!(loose(&srv, FOOD), 0, "the apple left the ground");
    assert!(
        ticks_of(&srv, fox) < 30,
        "the eating timer restarted at the pickup (ticks {})",
        ticks_of(&srv, fox)
    );
}

/// A fox holding a non-food item refuses a non-food offer: canHoldItem needs the offer to be food once the timer runs
/// (Fox). The timer is already above zero by the pickup window, so the food test is what refuses it.
#[test]
fn a_fox_refuses_a_non_food_offer() {
    let (mut srv, fox) = boot_fox(CARRIED, 0);
    srv.tick_n(2);
    offer(&mut srv, NOT_FOOD);
    assert_eq!(mouth(&srv, fox).item.name(), CARRIED, "the mouth keeps the stick");
    assert_eq!(loose(&srv, NOT_FOOD), 1, "the cobblestone is still on the ground");
}

/// A fox already holding food takes no more food (`!isConsumableFood(held)`, Fox).
#[test]
fn a_fox_holding_food_takes_no_more_food() {
    let (mut srv, fox) = boot_fox(FOOD, 5);
    srv.tick_n(2);
    offer(&mut srv, FOOD);
    assert_eq!(mouth(&srv, fox).item.name(), FOOD, "the mouth keeps its apple");
    assert_eq!(loose(&srv, FOOD), 1, "the second apple stays on the ground");
}
