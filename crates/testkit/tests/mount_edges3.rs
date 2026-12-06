//! Adversarial mounts/vehicles edge cases from the UHC review, part 3: horse
//! armour durability, the boat bubble-column elevator, and the untamed llama's
//! `makeMad`.
//!
//! Vanilla anchors:
//! - `LivingEntity.doHurtEquipment` (`LivingEntity`) gates on
//!   `equippable.damageOnHurt()`; `Item.Properties.horseArmor` builds horse
//!   armour with `.setDamageOnHurt(false)` (`Item`), while
//!   `wolfArmor` leaves it at the default `true`.
//! - `AbstractBoat.onAboveBubbleColumn` (`AbstractBoat`) arms
//!   `bubbleTime = 60`; `tickBubbleColumn` then sets
//!   `y = 2.7` for a boat with a player (`0.6` otherwise) on the push-up
//!   column, or `y -= 0.7` + `ejectPassengers()` on the drag-down column.
//!   `LiquidBlock.tryScheduleBubbleBlockColumn` builds the column on
//!   `#enables_bubble_column_push_up` (soul sand) / `_drag_down` (magma).
//! - `AbstractChestedHorse.mobInteract` (`AbstractChestedHorse`)
//!   runs its `!isTamed()` arm before the chest and body-slot arms, and
//!   `Llama`/`TraderLlama` do not override `mobInteract` in 26.3 (no
//!   `mobInteract` in `Llama`), so an untamed llama rears at any held
//!   item instead of taking a rider.

use beichen_player::entity::living::SLOT_BODY;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};

const N: &str = "MountT3";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} missing"))
}

fn body(srv: &TestServer, eid: i32) -> ItemStack {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.equipment[SLOT_BODY].clone(),
        _ => panic!("not a mob"),
    }
}

fn damage_of(stack: &ItemStack) -> i32 {
    match stack.patch.get_named("damage") {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

fn item(name: &str) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(name).expect(name),
        count: 1,
        patch: DataComponentPatch::default(),
    }
}

/// `Item.Properties.horseArmor` sets `damage_on_hurt: false`
/// (`Item`), so `doHurtEquipment` (`LivingEntity`) never
/// charges horse armour durability. Before the fix the armor-piece builder
/// hardcoded `true`, so every hit wore the armour down.
#[test]
fn horse_armor_never_takes_durability_from_hits() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:horse 0.5 201.0 3.5 {NoAI:1b,Tame:1b}");
    assert!(out.contains("Summoned"), "summon horse: {out}");
    let horse = find(&srv, "minecraft:horse");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(horse).expect("horse").data {
        m.living.equipment[SLOT_BODY] = item("minecraft:iron_horse_armor");
    }
    srv.tick_n(2);
    assert_eq!(damage_of(&body(&srv, horse)), 0, "fresh armour");

    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:mob_attack");
    // Plenty of big hits: each would cost floor(damage/4) durability if the
    // piece were damage-on-hurt.
    for _ in 0..8 {
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, horse, &src, 12.0, None);
        srv.tick_n(1);
    }
    assert_eq!(
        damage_of(&body(&srv, horse)),
        0,
        "horse armour carries damage_on_hurt:false and never wears (Item)"
    );
}

/// The contrast that proves the switch is live: wolf armour leaves
/// `damage_on_hurt` at its default `true` (`Item`), so the same
/// hits DO charge it.
#[test]
fn wolf_armor_still_takes_durability_from_hits() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:wolf 0.5 201.0 3.5 {NoAI:1b,Tame:1b}");
    assert!(out.contains("Summoned"), "summon wolf: {out}");
    let wolf = find(&srv, "minecraft:wolf");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(wolf).expect("wolf").data {
        m.living.health = 20.0;
        m.living.equipment[SLOT_BODY] = item("minecraft:wolf_armor");
    }
    srv.tick_n(2);
    assert_eq!(damage_of(&body(&srv, wolf)), 0, "fresh wolf armour");

    // A wolf in armour absorbs the hit into the armour (`Wolf.actuallyHurt`,
    // `Wolf`) and charges it durability — so the armour visibly
    // changes while the horse's never did.
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:mob_attack");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, wolf, &src, 12.0, None);
    srv.tick_n(1);
    let after = damage_of(&body(&srv, wolf));
    assert!(
        after > 0,
        "wolf armour's damage_on_hurt is true, so it wears: got {after}"
    );
}

/// A boat over a soul-sand bubble column is launched upward. `onAboveBubbleColumn`
/// arms `bubbleTime = 60` (`AbstractBoat`), and `tickBubbleColumn`
/// broadcasts entity event 72 to the trackers (`AbstractBoat`). The 0.6
/// lift is applied server-side only without a driver: `handleBubbleColumnEffect`
/// runs only while `canSimulateMovement()` (`AbstractBoat`). This test
/// covers the empty-boat event broadcast.
#[test]
fn soul_sand_column_broadcasts_entity_event_72_for_a_boat() {
    let (mut srv, mut c) = boot();
    // A 1x1 column of still water on soul sand, at (4, 201..205, 4). The water is a flat 5x5 pool, not the bare column:
    // `Entity.isPushedByFluid` is true for a boat (default `Entity`; AbstractBoat does not override it), and a
    // bare column's top spreads flow sideways that carries the boat out of the column before the 60-tick countdown ends. A
    // flat pool has no flow gradient under the boat, and only the centre has soul sand, so only the centre is a column.
    srv.cmd("setblock 4 200 4 minecraft:soul_sand");
    srv.cmd("fill 2 201 2 6 205 6 minecraft:water");
    // Let the liquid schedule + build the column.
    srv.tick_n(60);
    assert_eq!(
        srv.block_name(BlockPos::new(4, 201, 4)),
        "minecraft:bubble_column",
        "soul sand under source water builds a bubble column"
    );

    let out = srv.cmd("summon minecraft:oak_boat 4.5 201.0 4.5 {}");
    assert!(out.contains("Summoned"), "summon boat: {out}");
    let boat = find(&srv, "minecraft:oak_boat");
    let events = c.entity_events.len();
    c.sync(&mut srv, 120);
    assert!(
        c.entity_events[events..].iter().any(|&(e, id)| e == boat && id == 72),
        "the column broadcasts entity event 72 to the trackers (AbstractBoat), saw {:?}",
        &c.entity_events[events..]
    );
}

/// A boat over a magma bubble column is dragged DOWN and its rider ejected:
/// `bubbleColumnDirectionIsDown` runs `ejectPassengers()` and broadcasts entity event 71,
/// then the server applies `y -= 0.7` (`AbstractBoat`).
#[test]
fn magma_column_drags_a_boat_down_and_ejects_the_rider() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 4 200 4 minecraft:magma_block");
    srv.cmd("fill 4 201 4 4 206 4 minecraft:water");
    srv.tick_n(60);
    assert_eq!(
        srv.block_name(BlockPos::new(4, 201, 4)),
        "minecraft:bubble_column",
        "magma under source water also builds a bubble column"
    );
    let col_state = srv.server.overworld().world.block_state(BlockPos::new(4, 201, 4));
    assert_eq!(
        col_state.property("drag"),
        Some("true"),
        "the magma column is the drag-down one"
    );

    // The water tops out at y 206, so a boat at 207 has its eye in air and can take the rider. A boat whose eye is in water
    // refuses a passenger (`AbstractBoat.canAddPassenger`, `AbstractBoat`); the drag then starts from the top
    // column cell, as the boat is moved into it after the mount.
    let out = srv.cmd("summon minecraft:oak_boat 4.5 207.0 4.5 {}");
    assert!(out.contains("Summoned"), "summon boat: {out}");
    let boat = find(&srv, "minecraft:oak_boat");
    let pid = srv.eid(N);
    let mounted = beichen_server::gameplay::passengers::mount(&mut srv.server, pid, boat);
    assert!(mounted, "the player mounts the boat before the magma column drags it down");
    srv.cmd("tp @e[type=minecraft:oak_boat,limit=1] 4.5 206.0 4.5");
    srv.tick_n(140);
    let rider = srv.player(N).vehicle;
    assert!(
        rider != Some(boat),
        "the drag-down column ejects the rider (AbstractBoat): {rider:?}"
    );
}

/// `Llama`/`TraderLlama` do not override `mobInteract` in 26.3 (no `mobInteract` in
/// `Llama`), so they inherit `AbstractChestedHorse.mobInteract`'s `!isTamed()` arm
/// (`AbstractChestedHorse`): an untamed llama rears (`makeMad`) at any held item
/// and never takes a rider.
#[test]
fn an_untamed_llama_makes_mad_instead_of_taking_a_rider() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:llama 0.5 201.0 3.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon llama: {out}");
    let llama = find(&srv, "minecraft:llama");
    // A non-food item in hand: every held item rears an untamed chested horse.
    srv.give(N, "diamond", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "diamond");
    let events = c.entity_events.len();
    c.interact_entity(&mut srv, llama, 0);
    assert_eq!(
        srv.player(N).vehicle,
        None,
        "an untamed llama rears instead of taking the rider"
    );
    assert!(
        c.entity_events[events..]
            .iter()
            .any(|&(e, id)| e == llama && id == mc_data::entity_event::TAMING_FAILED),
        "the untamed llama reaches makeMad, events: {:?}",
        &c.entity_events[events..]
    );
    assert!(
        !item_consumed(&srv),
        "makeMad does not consume the offered item"
    );
}

/// The same `AbstractChestedHorse.mobInteract` arm (`AbstractChestedHorse`), so an
/// untamed donkey refuses the rider on a non-food item too.
#[test]
fn an_untamed_donkey_makes_mad_instead() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:donkey 0.5 201.0 3.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon donkey: {out}");
    let donkey = find(&srv, "minecraft:donkey");
    srv.give(N, "diamond", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "diamond");
    c.interact_entity(&mut srv, donkey, 0);
    assert_eq!(
        srv.player(N).vehicle,
        None,
        "an untamed donkey rears instead of accepting a rider"
    );
    assert!(
        !item_consumed(&srv),
        "makeMad does not consume the offered item"
    );
}

fn item_consumed(srv: &TestServer) -> bool {
    srv.count_item(N, "diamond") == 0
}

/// `InventoryMenu`-independent sanity: the boat's launch value with no player
/// aboard is 0.6 (`AbstractBoat`), so an empty boat still rises.
#[test]
fn an_empty_boat_rises_on_the_column_too() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 4 200 4 minecraft:soul_sand");
    srv.cmd("fill 4 201 4 4 205 4 minecraft:water");
    srv.tick_n(60);
    let out = srv.cmd("summon minecraft:oak_boat 4.5 201.0 4.5 {}");
    assert!(out.contains("Summoned"), "summon boat: {out}");
    let boat = find(&srv, "minecraft:oak_boat");
    let y0 = srv.server.entity_of(boat).expect("boat").feet_pos().y;
    let mut rose = false;
    for _ in 0..120 {
        srv.tick_n(1);
        if srv.server.entity_of(boat).expect("boat").feet_pos().y > y0 + 0.8 {
            rose = true;
            break;
        }
    }
    assert!(
        rose,
        "an empty boat rises 0.6 per launch: from {y0} to {}",
        srv.server.entity_of(boat).expect("boat").feet_pos().y
    );
}
