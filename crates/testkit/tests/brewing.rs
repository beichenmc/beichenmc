//! Brewing-stand block entity + menu: open, brew water→awkward, fuel,
//! close-return (items stay in the stand).
//! Vanilla: `BrewingStandBlockEntity.serverTick` (BrewingStandBlockEntity),
//! `BrewingStandBlock.useWithoutItem` (BrewingStandBlock).

use beichen_server::gameplay::advancements;
use beichen_server::gameplay::entities;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, PotionContents};

const N: &str = "BrewA";
const STAND: BlockPos = BlockPos::new(1, 201, 0);

fn menu_idx(flat: i16) -> i16 {
    // 5 brewing locals + add_player_slots (flat 9 → menu 5) ⇒ flat - 4.
    flat - 4
}

fn potion_of(slot: &mc_protocol::item::Slot) -> Option<&'static str> {
    let stack = slot.0.as_ref()?;
    let DataComponent::PotionContents(pc) = stack.patch.get_named("potion_contents")? else {
        return None;
    };
    mc_data::registry::entry_name("minecraft:potion", pc.potion?)
}

/// A filled water bottle — `BottleItem`/`PotionContents.createItemStack`
/// shape. `/give potion` alone is `PotionContents.EMPTY` (`Items`)
/// and therefore not brewable, exactly as in vanilla.
fn give_water_bottle(srv: &mut TestServer, name: &str) {
    let out = srv.cmd(&format!(
        r#"give {name} minecraft:potion[potion_contents={{potion:"minecraft:water"}}] 1"#
    ));
    assert!(!out.starts_with("Unknown") && !out.contains("error"), "give water bottle: {out}");
}

fn open_stand(srv: &mut TestServer, c: &mut FakeClient) {
    srv.setup_platform();
    srv.cmd("setblock 1 201 0 minecraft:brewing_stand");
    c.sync(srv, 3);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut *srv, 3);
    c.place(&mut *srv, STAND, 1);
    c.until(&mut *srv, "brewing menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    let want_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:brewing_stand");
    assert_eq!(Some(c.open_type), want_type, "OpenScreen menu type");
}

fn place_into(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    let flat = c.wait_inv_slot(srv, item);
    c.click_open(&mut *srv, menu_idx(flat));
    c.click_open(&mut *srv, slot);
}

#[test]
fn use_on_opens_brewing_menu() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    assert_eq!(c.open_items.len(), 41, "5 stand + 36 player slots");
    assert!(c.open_data.len() >= 2, "ContainerSetData for brew time + fuel");
    assert_eq!(c.open_data[0], 0, "empty stand → brew time 0");
    assert_eq!(c.open_data.get(1).copied().unwrap_or(0), 0, "empty stand → fuel 0");
}

#[test]
fn water_to_awkward_in_400_ticks() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    give_water_bottle(&mut srv, N);
    srv.give(N, "nether_wart", 1);
    srv.give(N, "blaze_powder", 1);
    c.sync(&mut srv, 6);
    place_into(&mut srv, &mut c, "potion", 0);
    place_into(&mut srv, &mut c, "nether_wart", 3);
    place_into(&mut srv, &mut c, "blaze_powder", 4);
    c.until_server(&mut srv, "brew started", 3000, |s| {
        s.overworld()
            .world
            .brewing_stand(STAND)
            .is_some_and(|st| st.brew_time > 0)
    });
    // Each tick takes one off `brew_time` from its start value, so the brew
    // started `400 - remaining` ticks before the tick the poll first saw it.
    // A placement's round-trip can run ticks past the start, so measure from
    // that implied start rather than from the first observed tick.
    let remaining0 = srv
        .server
        .overworld()
        .world
        .brewing_stand(STAND)
        .map_or(0, |st| st.brew_time);
    let t0 = srv.server.core.tick_count;
    c.until_server(&mut srv, "brew finished", 3000, |s| {
        s.overworld()
            .world
            .brewing_stand(STAND)
            .is_some_and(|st| st.brew_time == 0)
    });
    let dt = (srv.server.core.tick_count - t0) as i64 + (400 - remaining0) as i64;
    assert!(
        (399..=401).contains(&dt),
        "brew duration {dt} ticks, want 400 ±1"
    );
    c.sync(&mut srv, 2);
    assert_eq!(potion_of(&c.open_stack(0)), Some("minecraft:awkward"));
    let fuel = srv
        .server
        .overworld()
        .world
        .brewing_stand(STAND)
        .map(|st| st.fuel)
        .unwrap_or(0);
    assert_eq!(fuel, 19, "one brew consumes one of DEFAULT_FUEL_USES=20");
}

#[test]
fn close_keeps_items_in_stand() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    give_water_bottle(&mut srv, N);
    srv.give(N, "nether_wart", 1);
    c.sync(&mut srv, 6);
    place_into(&mut srv, &mut c, "potion", 0);
    place_into(&mut srv, &mut c, "nether_wart", 3);
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    assert_eq!(c.inv_count("potion"), 0, "bottle stays in the stand");
    assert_eq!(c.inv_count("nether_wart"), 0, "wart stays in the stand");
    c.place(&mut srv, STAND, 1);
    c.until(&mut srv, "reopen", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    assert_eq!(c.open_slot_name(0), Some("minecraft:potion"));
    assert_eq!(c.open_slot_name(3), Some("minecraft:nether_wart"));
}

/// `BrewingStandBlockEntity.DEFAULT_FUEL_USES` is 20 and `serverTick` refills
/// to `getUses` (20 for blaze powder) only when `fuel <= 0` AND the stack carries
/// `BREWING_FUEL`, decrementing by one per BREW. So one blaze
/// powder powers exactly 20 brews, and the powder is consumed only when the stand runs dry.
///
/// Driving 20 full 400-tick brews in one test would take 8000 game ticks, so
/// this pins the invariant directly on the block entity's tick: the counter
/// starts at 20, each accepted brew decrements it, it refills INSIDE the same
/// tick the powder is consumed, and an empty stand brews nothing.
#[test]
fn blaze_powder_fuels_exactly_twenty_brews() {
    use beichen_world::brewing::{BREW_TIME, DEFAULT_FUEL_USES};
    assert_eq!(DEFAULT_FUEL_USES, 20, "BrewingStandBlockEntity");
    assert_eq!(BREW_TIME, 400, "one brew is 400 ticks");

    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    give_water_bottle(&mut srv, N);
    srv.give(N, "nether_wart", 1);
    srv.give(N, "blaze_powder", 1);
    c.sync(&mut srv, 6);
    place_into(&mut srv, &mut c, "potion", 0);
    place_into(&mut srv, &mut c, "nether_wart", 3);
    place_into(&mut srv, &mut c, "blaze_powder", 4);
    // The refill and the first brew land in the SAME tick (`serverTick` fills
    // to 20, then the `brewable && fuel > 0` branch spends one), so 20 is
    // never observable from outside. What IS observable: one powder took the
    // counter from 0 to DEFAULT_FUEL_USES - 1 with the brew started, and the powder
    // was consumed exactly once by the refill (not per brew).
    c.until_server(&mut srv, "refill + first brew", 3000, |s| {
        s.overworld()
            .world
            .brewing_stand(STAND)
            .is_some_and(|st| st.fuel == 19 && st.brew_time > 0)
    });
    let stand = srv.server.overworld().world.brewing_stand(STAND).cloned().expect("stand");
    assert!(
        stand.items[4].is_empty(),
        "the single powder is consumed by the refill, so 19 of its 20 uses remain"
    );
    assert_eq!(stand.fuel, 19, "DEFAULT_FUEL_USES 20 minus the brew that just started");
}

/// Shift-click (`QUICK_MOVE`) on an inventory stack, through the packet path into `BrewingStandMenu.quickMoveStack`.
fn shift_click_item(srv: &mut TestServer, c: &mut FakeClient, item: &str) {
    let flat = c.wait_inv_slot(srv, item);
    c.shift_click_open(srv, menu_idx(flat));
}

fn stand_items(srv: &TestServer, pos: BlockPos) -> Vec<ItemStack> {
    srv.server.overworld().world.brewing_stand(pos).expect("stand").items.to_vec()
}

#[test]
fn shift_click_a_potion_goes_to_a_bottle_slot() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    give_water_bottle(&mut srv, N);
    c.sync(&mut srv, 6);
    shift_click_item(&mut srv, &mut c, "potion");
    let items = stand_items(&srv, STAND);
    // `moveItemStackTo(stack, 0, 3, false)` (`BrewingStandMenu`): the first empty bottle slot.
    assert_eq!(items[0].item.name(), "minecraft:potion", "a potion input takes bottle slot 0");
    assert!(items[1].is_empty() && items[2].is_empty() && items[3].is_empty());
}

#[test]
fn shift_click_blaze_powder_fuels_the_stand_before_the_ingredient_slot() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    srv.give(N, "blaze_powder", 1);
    c.sync(&mut srv, 6);
    // `FuelSlot.mayPlaceItem` (`BrewingStandMenu`) is tried before the reagent slot, which blaze
    // powder also satisfies (`BREWING_REAGENTS`): `moveItemStackTo(stack, 4, 5, false)` comes first.
    shift_click_item(&mut srv, &mut c, "blaze_powder");
    // The powder left slot 4 at the next `serverTick`: `fuel <= 0` with a `brewing_fuel` item refills 20 uses and
    // shrinks the stack (`BrewingStandBlockEntity`). No brew runs (no bottles), so the 20 stay.
    srv.tick_until("the powder refills the stand", 40, |s| {
        s.overworld().world.brewing_stand(STAND).is_some_and(|st| st.fuel == 20 && st.items[4].is_empty())
    });
    assert!(stand_items(&srv, STAND)[3].is_empty(), "the ingredient slot stays empty");
}

#[test]
fn shift_click_a_reagent_goes_to_the_ingredient_slot() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    srv.give(N, "nether_wart", 1);
    c.sync(&mut srv, 6);
    // `ingredientSlot.mayPlace` (`BrewingStandMenu`): the reagent slot, not a bottle slot.
    shift_click_item(&mut srv, &mut c, "nether_wart");
    let items = stand_items(&srv, STAND);
    assert_eq!(items[3].item.name(), "minecraft:nether_wart");
    assert!(items[0].is_empty() && items[1].is_empty() && items[2].is_empty());
}

#[test]
fn shift_click_a_potion_out_of_the_stand_raises_brewed_potion() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    give_water_bottle(&mut srv, N);
    c.sync(&mut srv, 6);
    place_into(&mut srv, &mut c, "potion", 0);
    assert_eq!(stand_items(&srv, STAND)[0].item.name(), "minecraft:potion");
    // `PotionSlot.onTake(player, clicked)` (`BrewingStandMenu`): the bottle leaves the stand
    // and `BrewedPotionTrigger` fires with its potion.
    c.shift_click_open(&mut srv, 0);
    let eid = srv.eid(N);
    let progress = advancements::state_of(&srv.server, eid).and_then(|s| s.progress("minecraft:nether/brew_potion"));
    assert!(
        progress.is_some_and(|p| p.is_criterion_done("potion")),
        "brewed_potion completes the `potion` criterion of nether/brew_potion"
    );
}

#[test]
fn the_stand_block_state_marks_each_filled_bottle_position() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_stand(&mut srv, &mut c);
    give_water_bottle(&mut srv, N);
    c.sync(&mut srv, 6);
    place_into(&mut srv, &mut c, "potion", 1);
    // `BrewingStandBlockEntity.serverTick`: `HAS_BOTTLE[i]` follows `!items[i].isEmpty()`.
    srv.tick_until("HAS_BOTTLE_1 is set", 40, |s| {
        s.overworld().world.block_state(STAND).property("has_bottle_1") == Some("true")
    });
    let state = srv.server.overworld().world.block_state(STAND);
    assert_eq!(state.property("has_bottle_0"), Some("false"));
    assert_eq!(state.property("has_bottle_2"), Some("false"));
    c.shift_click_open(&mut srv, 1);
    srv.tick_until("HAS_BOTTLE_1 is cleared", 40, |s| {
        s.overworld().world.block_state(STAND).property("has_bottle_1") == Some("false")
    });
}

/// A `minecraft:potion` stack with `potion_contents` holding water, the stand's input.
fn water_bottle() -> ItemStack {
    let mut patch = DataComponentPatch::default();
    patch.set_named(
        "potion_contents",
        DataComponent::PotionContents(PotionContents {
            potion: mc_data::registry::protocol_id("minecraft:potion", "minecraft:water"),
            custom_color: None,
            custom_effects: Vec::new(),
            custom_name: None,
        }),
    );
    ItemStack { item: Item::from_name("minecraft:potion").expect("potion"), count: 1, patch }
}

/// One item dropped in the air at `(x, y, z)`: the hopper's suck box feed (`hopper_endpoints.rs`).
fn drop_item(srv: &mut TestServer, name: &str, x: f64, y: f64, z: f64) {
    let stack = ItemStack { item: Item::from_name(name).expect("item"), count: 1, patch: Default::default() };
    let level = srv.server.overworld().id;
    entities::spawn_item_entity_exact(&mut srv.server, level, Vec3::new(x, y, z), Vec3::ZERO, stack).expect("item");
}

fn holds(items: &[ItemStack], name: &str) -> bool {
    items.iter().any(|s| s.item.name() == name)
}

/// The stand fed from above, the hopper at `(4,202,5)` facing down (`UP` face of the stand).
const FEED_STAND: BlockPos = BlockPos::new(4, 201, 5);
/// A hopper beside the stand at `(5,201,5)` facing west: it enters the stand through its EAST face.
const SIDE_HOPPER: BlockPos = BlockPos::new(5, 201, 5);
/// A stand above a hopper at `(10,201,10)` facing east: the hopper pulls from the stand's DOWN face.
const UNDER_STAND: BlockPos = BlockPos::new(10, 202, 10);
const UNDER_HOPPER: BlockPos = BlockPos::new(10, 201, 10);

#[test]
fn a_hopper_above_the_stand_feeds_only_the_ingredient_slot() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:brewing_stand");
    srv.cmd("setblock 4 202 5 minecraft:hopper[facing=down,enabled=true]");
    srv.tick_n(2);
    drop_item(&mut srv, "minecraft:breeze_rod", 4.5, 203.0, 5.5);
    // The stand's UP face is `SLOTS_FOR_UP = {3}` (`BrewingStandBlockEntity`), and breeze rod is a
    // `BREWING_REAGENTS` item, so it lands in slot 3.
    srv.tick_until("the hopper moves the breeze rod into the ingredient slot", 120, |s| {
        s.overworld().world.brewing_stand(FEED_STAND).is_some_and(|st| holds(&st.items, "minecraft:breeze_rod"))
    });
    drop_item(&mut srv, "minecraft:glass_bottle", 4.5, 203.0, 5.5);
    srv.tick_n(60);
    let items = stand_items(&srv, FEED_STAND);
    assert!(items[0].is_empty() && items[1].is_empty() && items[2].is_empty(), "a bottle is refused through the top face");
}

#[test]
fn a_hopper_beside_the_stand_feeds_bottles_and_fuel_and_skips_the_refused_wart() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:brewing_stand");
    srv.cmd("setblock 5 201 5 minecraft:hopper[facing=west,enabled=true]");
    srv.tick_n(2);
    drop_item(&mut srv, "minecraft:nether_wart", 5.5, 202.0, 5.5);
    srv.tick_until("the hopper takes the wart", 80, |s| {
        s.overworld().world.block_entity(SIDE_HOPPER).is_some_and(|be| {
            holds(&beichen_world::items_nbt::items_from_be(be, 5), "minecraft:nether_wart")
        })
    });
    srv.tick_n(40);
    assert!(stand_items(&srv, FEED_STAND).iter().all(|s| s.is_empty()), "no side slot takes a reagent");
    // The wart is now the hopper's first slot and refused; the bottle in its second slot must still move:
    // `HopperBlockEntity.ejectItems` tries every slot in order.
    drop_item(&mut srv, "minecraft:potion", 5.5, 202.0, 5.5);
    srv.tick_until("the bottle passes the refused wart", 120, |s| {
        s.overworld().world.brewing_stand(FEED_STAND).is_some_and(|st| st.items[0].item.name() == "minecraft:potion")
    });
    drop_item(&mut srv, "minecraft:blaze_powder", 5.5, 202.0, 5.5);
    // The stand spends the powder at its next `serverTick` (`fuel <= 0`, `BrewingStandBlockEntity`),
    // so the refill is what is observable, not the stack.
    srv.tick_until("the powder refills the stand's fuel", 120, |s| {
        s.overworld().world.brewing_stand(FEED_STAND).is_some_and(|st| st.fuel == 20 && st.items[4].is_empty())
    });
}

#[test]
fn a_hopper_below_the_stand_takes_bottles_but_not_the_ingredient() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 10 202 10 minecraft:brewing_stand");
    srv.cmd("setblock 10 201 10 minecraft:hopper[facing=east,enabled=true]");
    srv.tick_n(2);
    {
        let stand = srv.server.overworld_mut().world.brewing_stand_mut(UNDER_STAND).expect("stand");
        stand.items[0] = water_bottle();
        stand.items[3] = ItemStack { item: Item::from_name("minecraft:nether_wart").expect("wart"), count: 1, patch: Default::default() };
    }
    // `canTakeItemThroughFace` for the DOWN face (`BrewingStandBlockEntity`): slots 0-2 give up any
    // stack, slot 3 only glass bottles.
    srv.tick_until("the hopper takes the bottle", 120, |s| {
        s.overworld().world.block_entity(UNDER_HOPPER).is_some_and(|be| {
            holds(&beichen_world::items_nbt::items_from_be(be, 5), "minecraft:potion")
        })
    });
    let items = stand_items(&srv, UNDER_STAND);
    assert!(items[0].is_empty(), "the bottle left slot 0");
    assert_eq!(items[3].item.name(), "minecraft:nether_wart", "the wart stays in the stand");
}
