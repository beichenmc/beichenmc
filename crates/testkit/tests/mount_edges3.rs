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

// ---------------------------------------------------------------------------
// Live-playtest horse regressions (repair-wave-2-2)
// ---------------------------------------------------------------------------

use beichen_player::entity::living::{MobVariant, SLOT_SADDLE};
use beichen_player::entity::store::ThrowableKind;
use mc_data::math::Vec3;
use mc_protocol::item::HashedStack;
use mc_protocol::packets::play_clientbound_world as wp2;
use mc_protocol::packets::play_serverbound as sb;

fn horse_saddle(srv: &TestServer, eid: i32) -> ItemStack {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.equipment[SLOT_SADDLE].clone(),
        _ => panic!("not a mob"),
    }
}

fn horse_body(srv: &TestServer, eid: i32) -> ItemStack {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.equipment[SLOT_BODY].clone(),
        _ => panic!("not a mob"),
    }
}

/// Summon a tamed, saddled, NoAI horse and have the player mount it through
/// the real `Interact` path. Returns the horse eid with the bot seated.
fn mount_tamed_horse(srv: &mut TestServer, c: &mut FakeClient, x: f64, z: f64) -> i32 {
    srv.tp(N, x - 1.0, 201.0, z);
    c.sync(srv, 4);
    let out = srv.cmd(&format!(
        "summon minecraft:horse {x} 201.0 {z} {{NoAI:1b,Tame:1b,equipment:{{saddle:{{id:\"minecraft:saddle\",count:1}}}}}}"
    ));
    assert!(out.contains("Summoned"), "summon horse: {out}");
    c.sync(srv, 2);
    let horse = find(srv, "minecraft:horse");
    c.interact_entity(srv, horse, 0);
    assert_eq!(srv.player(N).vehicle, Some(horse), "player rides the tamed saddled horse");
    c.sync(srv, 2);
    horse
}

/// (1b) `AbstractHorse.isTamed()` gates the saddle equip (`Horse.mobInteract`):
/// holding a saddle on an untamed horse rears (`makeMad`) instead of silently
/// consuming the saddle onto an illegal untamed mount.
#[test]
fn untamed_horse_holding_saddle_rears_and_never_equips() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 4.5, 201.0, 3.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:horse 5.5 201.0 3.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon horse: {out}");
    let horse = find(&srv, "minecraft:horse");
    c.sync(&mut srv, 2);
    srv.give(N, "saddle", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "saddle");

    let events = c.entity_events.len();
    c.interact_entity(&mut srv, horse, 0);

    assert!(
        horse_saddle(&srv, horse).is_empty(),
        "an untamed horse must not accept the saddle from `ItemStack.interactLivingEntity`"
    );
    assert_eq!(srv.count_item(N, "saddle"), 1, "the refused saddle stays in the player's hand");
    assert_eq!(srv.player(N).vehicle, None, "the untamed horse rears instead of mounting");
    assert!(
        c.entity_events[events..]
            .iter()
            .any(|&(e, id)| e == horse && id == mc_data::entity_event::TAMING_FAILED),
        "makeMad entity event 6 fired, events: {:?}",
        &c.entity_events[events..]
    );

    // Contrast: a TAME horse taking the same saddle equips it (the gate is the tame flag).
    let out = srv.cmd("summon minecraft:horse 6.5 201.0 3.5 {NoAI:1b,Tame:1b}");
    assert!(out.contains("Summoned"), "summon tamed horse: {out}");
    c.sync(&mut srv, 2);
    let tamed = srv.server.overworld().entities.iter()
        .filter(|e| e.kind.type_name() == "minecraft:horse" && !e.removed)
        .map(|e| e.eid)
        .find(|&eid| eid != horse)
        .expect("tamed horse");
    c.interact_entity(&mut srv, tamed, 0);
    assert_eq!(
        horse_saddle(&srv, tamed).item.name(),
        "minecraft:saddle",
        "a tamed horse equips the offered saddle"
    );
    assert_eq!(srv.count_item(N, "saddle"), 0, "the equipped saddle left the hand");
}

/// (1a) `Entity.removePassenger`'s `boardingCooldown = 60` must never gate a
/// player: a dismounted or bucked-off player may remount immediately.
#[test]
fn dismount_and_taming_eject_never_arm_player_boarding_cooldown() {
    let (mut srv, mut c) = boot();
    let horse = mount_tamed_horse(&mut srv, &mut c, 5.5, 0.5);
    let pid = srv.eid(N);

    // Dismount path (`Entity.stopRiding` -> removeVehicle).
    beichen_server::gameplay::passengers::dismount(&mut srv.server, pid);
    assert_eq!(srv.player(N).vehicle, None, "dismount drops the link");
    assert_eq!(srv.player(N).boarding_cooldown, 0, "dismount leaves no 60-tick cooldown");
    // Mount path (`Entity.canRide`: !shift && boardingCooldown <= 0) directly.
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, horse),
        "a player may remount immediately after dismounting"
    );
    // Eject path (`Entity.ejectPassengers`).
    beichen_server::gameplay::passengers::eject_passengers(&mut srv.server, horse);
    assert_eq!(srv.player(N).vehicle, None, "eject drops the link");
    assert_eq!(srv.player(N).boarding_cooldown, 0, "eject leaves no 60-tick cooldown");
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, horse),
        "a player may remount immediately after being ejected"
    );

    // The real untamed bucking roll (`RunAroundLikeCrazyGoal`: temper 0 ->
    // roll fails -> modifyTemper(5), eject, makeMad) leaves the player free to
    // climb back on the next click.
    let out = srv.cmd("summon minecraft:horse 7.5 201.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon untamed horse: {out}");
    c.sync(&mut srv, 2);
    let wild = srv.server.overworld().entities.iter()
        .filter(|e| e.kind.type_name() == "minecraft:horse" && !e.removed)
        .map(|e| e.eid)
        .find(|&eid| eid != horse)
        .expect("wild horse");
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, wild),
        "an untamed horse can be mounted (the bucking roll then ejects)"
    );
    {
        let e = srv.server.entity_of_mut(wild).expect("wild horse");
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Horse { temper, .. } = &mut m.variant {
                *temper = 0;
            }
        }
    }
    for _ in 0..50 {
        beichen_server::gameplay::mobs::horse::taming_step(&mut srv.server, wild);
    }
    assert_eq!(srv.player(N).vehicle, None, "the failed taming roll bucked the player off");
    assert_eq!(srv.player(N).boarding_cooldown, 0, "the bucking eject leaves no cooldown");
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, wild),
        "the player can climb straight back onto the bucking horse"
    );

    // And through the packet `Interact` path after settling a tick.
    beichen_server::gameplay::passengers::dismount(&mut srv.server, pid);
    c.sync(&mut srv, 4);
    srv.tp(N, 6.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    c.interact_entity(&mut srv, wild, 0);
    assert_eq!(srv.player(N).vehicle, Some(wild), "Interact remounts on the very next click");
}

/// (2) `Player.aiStep`'s pickup box is the vehicle union for a rider: items
/// and stuck arrows on the ground beside/under the horse are taken.
#[test]
fn a_rider_picks_up_items_and_arrows_from_the_ground() {
    let (mut srv, mut c) = boot();
    let horse = mount_tamed_horse(&mut srv, &mut c, 5.5, 0.5);
    let hpos = srv.server.entity_of(horse).expect("horse").feet_pos();
    let pid = srv.eid(N);

    // Item 1.55 blocks to the horse's +x side, on the ground: inside the
    // vehicle union box (horse half-width 0.698 + 1.0 = 1.698) but outside the
    // seated player's own box (0.3 + 1.0 = 1.3) and its inflated y range.
    let ix = hpos.x + 1.55;
    let out = srv.cmd(&format!(
        "summon minecraft:item {ix} 201.0 {z} {{Item:{{id:\"minecraft:diamond\",count:3}},PickupDelay:0s}}",
        z = hpos.z
    ));
    assert!(out.contains("Summoned"), "summon item: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.count_item(N, "diamond"),
        3,
        "the mounted rider picks up a ground item beside the horse"
    );

    // Stuck arrow at the same reach: inside horse+1, outside the player box.
    let arrow_x = hpos.x + 1.65;
    let out = srv.cmd(&format!(
        "summon arrow {arrow_x} 206.0 {z}",
        z = hpos.z
    ));
    assert!(out.contains("Summoned"), "summon arrow: {out}");
    srv.tick_n(1);
    let arrow = srv.server.overworld().entities.iter()
        .find(|e| matches!(e.data, EntData::Arrow { .. }) && !e.removed)
        .map(|e| e.eid)
        .expect("arrow entity");
    {
        let e = srv.server.entity_of_mut(arrow).expect("arrow");
        e.pos = Vec3::new(arrow_x, 201.25, hpos.z);
        e.vel = Vec3::default();
        if let EntData::Arrow { in_ground, in_ground_time, pickup, owner, life, .. } = &mut e.data {
            *in_ground = true;
            *in_ground_time = 7;
            *pickup = 1;
            *owner = Some(pid);
            *life = 0;
        }
    }
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.count_item(N, "arrow"),
        1,
        "the mounted rider picks up a stuck arrow beside the horse"
    );
    assert!(
        srv.server.entity_of(arrow).is_none_or(|e| e.removed),
        "the picked-up arrow entity is removed"
    );
}

/// Mount-inventory wire slot of a player flat slot inside a 0-column horse
/// menu: slots 0/1 are saddle/armor, player slots start at wire 2.
fn mount_wire(flat: usize) -> i16 {
    (2 + (flat - 9)) as i16
}

fn raw_click(c: &FakeClient, slot: i16) {
    c.send(
        sb::ContainerClick::ID,
        &sb::ContainerClick {
            container_id: c.open_id,
            state_id: c.open_state_id,
            slot_num: slot,
            button_num: 0,
            container_input: 0,
            changed_slots: Vec::new(),
            carried_item: HashedStack::Empty,
        },
    );
}

fn raw_move_vehicle(c: &FakeClient, target: Vec3) {
    c.send(
        sb::MoveVehicle::ID,
        &sb::MoveVehicle {
            position: target,
            y_rot: c.y_rot,
            x_rot: c.x_rot,
            on_ground: true,
        },
    );
}

fn slot_has(srv: &TestServer, flat: usize, name: &str) -> bool {
    srv.player(N).inventory.slots[flat]
        .0
        .as_ref()
        .is_some_and(|s| s.item.name() == name)
}

/// (3)(e) A rider presses E (`OPEN_INVENTORY` -> MountScreenOpen), the menu
/// carries 2 equipment + 36 player slots (wire 2..=37), and every player slot
/// can be picked up/placed without snapping back — while stationary and while
/// the horse is moving (including a `MoveVehicle` + click in the same tick).
#[test]
fn mount_inventory_rearranges_player_slots_while_riding() {
    let (mut srv, mut c) = boot();
    let horse = mount_tamed_horse(&mut srv, &mut c, 5.5, 0.5);
    srv.give(N, "diamond", 3);
    c.sync(&mut srv, 4);
    let start_flat = srv.find_slot(N, "diamond").expect("diamond in player inventory");
    assert!((9..45).contains(&start_flat), "player inventory flat {start_flat}");

    // E on the tamed mount -> PlayerCommand(5) -> MountScreenOpen.
    c.player_command(&mut srv, 5, 0);
    c.until(&mut srv, "the mount screen opens", 50, |c| {
        c.open_id != 0 && c.open_items.len() == 38
    });
    let (cid, cols, entity) = c.mount_open.expect("MountScreenOpen arrives");
    assert_eq!(entity, horse, "MountScreenOpen names the ridden horse");
    assert_eq!(cols, 0, "a plain horse has 0 inventory columns");
    assert_eq!(cid, c.open_id, "MountScreenOpen container id is the active menu");
    assert_eq!(c.open_items.len(), 38, "2 equipment slots + 36 player slots");
    assert_eq!(
        srv.player(N).open_menu.as_ref().map(|m| m.id),
        Some(cid),
        "the server holds the mount inventory menu"
    );

    // Walk the diamonds through every player slot 2..=37, picking up and
    // placing through the real click path and confirming the server + client
    // mirrors agree after each move.
    let mut cur = start_flat;
    for next in (9..45).filter(|&f| f != start_flat) {
        assert!(slot_has(&srv, cur, "minecraft:diamond"), "stack starts at flat {cur}");
        c.click_open(&mut srv, mount_wire(cur));
        c.click_open(&mut srv, mount_wire(next));
        c.sync(&mut srv, 1);
        assert!(
            slot_has(&srv, next, "minecraft:diamond"),
            "wire {} (flat {next}) holds the moved diamonds",
            mount_wire(next)
        );
        assert!(
            srv.player(N).inventory.slots[cur].0.is_none(),
            "flat {cur} is empty after the move"
        );
        assert_eq!(
            srv.player(N).open_menu.as_ref().map(|m| m.id),
            Some(cid),
            "the mount menu stays open while rearranging player slots"
        );
        c.assert_inventory_synced(&srv);
        cur = next;
    }

    // Same-tick `MoveVehicle` + click: the menu must stay valid and the click
    // must land even while the horse moves between ticks.
    let mut feet = srv.server.entity_of(horse).expect("horse").feet_pos();
    for step in 0..4 {
        let next_flat = if step % 2 == 0 { 9 + 17 } else { 9 + 26 };
        let target = Vec3::new(feet.x + 0.5, feet.y, feet.z);
        raw_move_vehicle(&c, target);
        raw_click(&c, mount_wire(cur));
        c.barrier(&mut srv);
        feet = srv.server.entity_of(horse).expect("horse").feet_pos();
        assert!(
            (feet.x - target.x).abs() < 0.05,
            "the horse accepted the gallop step at {target:?}, at {feet:?}"
        );
        assert_eq!(
            srv.player(N).open_menu.as_ref().map(|m| m.id),
            Some(cid),
            "the mount menu survives a galloping tick"
        );
        let carried = srv
            .player(N)
            .open_menu
            .as_ref()
            .and_then(|m| m.carried.0.clone());
        assert!(
            carried.as_ref().is_some_and(|s| s.item.name() == "minecraft:diamond"),
            "the same-tick click picked the diamonds up while galloping: {carried:?}"
        );

        // Place them into another player slot in the next same-tick batch.
        let next_target = Vec3::new(feet.x + 0.5, feet.y, feet.z);
        raw_move_vehicle(&c, next_target);
        raw_click(&c, mount_wire(next_flat));
        c.barrier(&mut srv);
        // The raw send above skipped the fake client's local prediction: a real
        // client placing its whole carried stack predicts an empty cursor.
        c.carried = mc_protocol::item::Slot(None);
        feet = srv.server.entity_of(horse).expect("horse").feet_pos();
        assert!(
            slot_has(&srv, next_flat, "minecraft:diamond"),
            "the galloping place put the diamonds in flat {next_flat}"
        );
        cur = next_flat;
    }
    c.assert_inventory_synced(&srv);

    // Opening the mount menu with E while already moving in the same tick.
    c.close_menu(&mut srv);
    c.barrier(&mut srv);
    assert_eq!(srv.player(N).open_menu.as_ref().map(|m| m.id), None, "menu closed");
    let target = Vec3::new(feet.x + 0.6, feet.y, feet.z);
    raw_move_vehicle(&c, target);
    c.send(sb::PlayerCommand::ID, &sb::PlayerCommand { id: 0, action: 5, data: 0 });
    c.barrier(&mut srv);
    c.until(&mut srv, "mount screen re-opens while moving", 50, |c| c.open_id != 0);
    assert_eq!(
        srv.player(N).open_menu.as_ref().map(|m| m.id),
        Some(c.open_id),
        "E opens the mount menu on a moving horse"
    );
}

fn thrown_potions(srv: &TestServer) -> Vec<(i32, ThrowableKind, Option<i32>, Vec3)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Throwable { kind, owner, .. }
                if matches!(kind, ThrowableKind::ThrownPotion | ThrowableKind::LingeringPotion) =>
            {
                Some((e.eid, *kind, *owner, e.pos))
            }
            _ => None,
        })
        .collect()
}

/// (4)(d) A rider throws splash and lingering potions, stationary and while
/// galloping (`MoveVehicle` + `UseItem` in the same tick), and right-clicking
/// the horse with a potion in hand is a PASS that consumes nothing and leaves
/// the mount/equipment untouched.
#[test]
fn throws_splash_and_lingering_potions_while_riding_and_galloping() {
    let (mut srv, mut c) = boot();
    let horse = mount_tamed_horse(&mut srv, &mut c, 5.5, 0.5);
    let pid = srv.eid(N);
    assert!(!srv.player(N).on_ground, "a rider is not standing on the ground");

    srv.give(N, "splash_potion", 1);
    srv.give(N, "lingering_potion", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "splash_potion");
    c.sync(&mut srv, 2);

    // (d) Right-click the horse while holding a splash potion: PASS.
    c.interact_entity_from_here(&mut srv, horse, 0);
    assert_eq!(srv.count_item(N, "splash_potion"), 1, "Interact on the mount does not consume the potion");
    assert_eq!(srv.player(N).vehicle, Some(horse), "the player remains seated");
    assert!(horse_body(&srv, horse).is_empty(), "no equipment change from the Interact");
    assert!(thrown_potions(&srv).is_empty(), "Interact alone throws nothing");

    // Stationary throw (splash).
    c.y_rot = 0.0;
    c.x_rot = -90.0;
    c.use_item(&mut srv, 0);
    assert_eq!(srv.count_item(N, "splash_potion"), 0, "the splash potion was consumed by the throw");
    let potions = thrown_potions(&srv);
    assert_eq!(potions.len(), 1, "one thrown potion entity spawned: {potions:?}");
    assert_eq!(potions[0].1, ThrowableKind::ThrownPotion);
    assert_eq!(potions[0].2, Some(pid), "the thrown potion carries the rider as owner");

    // Hold the lingering potion for the galloping throw.
    c.hold(&mut srv, "lingering_potion");
    c.sync(&mut srv, 2);

    // Same-tick gallop + throw: spawn uses the rider's NEW seat position,
    // not last tick's seat. Look straight up so x/z barely move after spawn.
    let feet = srv.server.entity_of(horse).expect("horse").feet_pos();
    let target = Vec3::new(feet.x + 0.8, feet.y, feet.z);
    raw_move_vehicle(&c, target);
    c.send(
        sb::UseItem::ID,
        &sb::UseItem { hand: 0, sequence: 1, y_rot: 0.0, x_rot: -90.0 },
    );
    c.barrier(&mut srv);
    let feet_after = srv.server.entity_of(horse).expect("horse").feet_pos();
    assert!(
        (feet_after.x - target.x).abs() < 0.05,
        "the gallop step was accepted: {feet_after:?} vs {target:?}"
    );
    assert_eq!(
        srv.count_item(N, "lingering_potion"),
        0,
        "the lingering potion was consumed by the same-tick galloping throw"
    );
    let potions = thrown_potions(&srv);
    let lingering = potions
        .iter()
        .find(|p| p.1 == ThrowableKind::LingeringPotion)
        .expect("a thrown lingering potion entity spawned");
    assert_eq!(lingering.2, Some(pid), "the lingering potion carries the rider as owner");
    assert!(
        (lingering.3.x - feet_after.x).abs() < 0.2,
        "the potion spawned at the rider's current seat x ({}) not a lagging one ({})",
        lingering.3.x,
        feet_after.x
    );
    assert!(
        (lingering.3.z - feet_after.z).abs() < 0.2,
        "the potion spawned at the rider's current seat z ({}) not a lagging one ({})",
        lingering.3.z,
        feet_after.z
    );
    assert!(
        lingering.3.y > feet_after.y + 2.5,
        "the potion spawns at the rider's eye height ({} vs feet {})",
        lingering.3.y,
        feet_after.y
    );

    // (d) Right-click the horse with the remaining lingering potion in hand.
    srv.give(N, "lingering_potion", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lingering_potion");
    c.sync(&mut srv, 2);
    let before = thrown_potions(&srv)
        .iter()
        .filter(|p| p.1 == ThrowableKind::LingeringPotion)
        .count();
    c.interact_entity_from_here(&mut srv, horse, 0);
    assert_eq!(srv.count_item(N, "lingering_potion"), 1, "Interact does not consume the lingering potion");
    assert_eq!(
        thrown_potions(&srv)
            .iter()
            .filter(|p| p.1 == ThrowableKind::LingeringPotion)
            .count(),
        before,
        "Interact spawns no potion"
    );
    assert_eq!(srv.player(N).vehicle, Some(horse), "the rider is still on the horse");
}

/// (1c) `AbstractHorse.DATA_ID_FLAGS` (metadata index 18, bit 0x02 = tamed) is
/// in the spawn metadata and pushed when `tameWithName` tames a wild horse.
#[test]
fn horse_tamed_flag_reaches_the_client_at_spawn_and_on_taming() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 4.5, 201.0, 3.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:horse 5.5 201.0 3.5 {NoAI:1b,Tame:1b}");
    assert!(out.contains("Summoned"), "summon tamed horse: {out}");
    let tamed = find(&srv, "minecraft:horse");
    c.sync(&mut srv, 4);
    let saw_tamed_flag = |c: &FakeClient, eid: i32| {
        c.all::<wp2::SetEntityData>().into_iter().any(|m| {
            m.id == eid
                && m.items.iter().any(|it| {
                    matches!((it.index, &it.value), (18, mc_protocol::metadata::EntityDataValue::Byte(b)) if b & 0x02 != 0)
                })
        })
    };
    assert!(
        saw_tamed_flag(&c, tamed),
        "the Tame:1b spawn metadata carries DATA_ID_FLAGS bit 0x02"
    );
    c.assert_entity_metadata_layout(tamed);

    // Wild horse: tame it through the real `tameWithName` call in the
    // RunAroundLikeCrazy roll (temper 100 guarantees `nextInt(100) < temper`).
    let out = srv.cmd("summon minecraft:horse 7.5 201.0 3.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon wild horse: {out}");
    c.sync(&mut srv, 2);
    let wild = srv.server.overworld().entities.iter()
        .filter(|e| e.kind.type_name() == "minecraft:horse" && !e.removed)
        .map(|e| e.eid)
        .find(|&eid| eid != tamed)
        .expect("wild horse");
    let pid = srv.eid(N);
    assert!(beichen_server::gameplay::passengers::mount(&mut srv.server, pid, wild));
    {
        let e = srv.server.entity_of_mut(wild).expect("wild horse");
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Horse { temper, .. } = &mut m.variant {
                *temper = 100;
            }
        }
    }
    for _ in 0..50 {
        beichen_server::gameplay::mobs::horse::taming_step(&mut srv.server, wild);
    }
    assert!(
        beichen_server::gameplay::mobs::horse::is_tamed(&srv.server, wild),
        "temper 100 makes the taming roll succeed"
    );
    c.sync(&mut srv, 4);
    assert!(
        saw_tamed_flag(&c, wild),
        "tameWithName pushes DATA_ID_FLAGS bit 0x02 to the client"
    );
}

// ---------------------------------------------------------------------------
// Slice 3 edge cases: camel husk seats/screen, happy-ghast pickup reach,
// boat world-border placement, zero-second consumables
// ---------------------------------------------------------------------------

/// `CamelHusk` extends `Camel`, so its rider attachment is the camel's
/// (`mob_seat_offset`: `Camel.getPassengerAttachmentPoint`): facing north
/// (yRot 180) a standing adult seats the driver 2.0 above the feet and 0.5
/// towards -z.
#[test]
fn a_standing_camel_husk_seats_its_driver_at_the_camel_offset() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -6 200 -6 6 200 6 minecraft:stone");
    srv.cmd("fill -6 201 -6 6 206 6 minecraft:air");
    let out = srv.cmd("summon minecraft:camel_husk 0.5 201.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon camel husk: {out}");
    let husk = find(&srv, "minecraft:camel_husk");
    srv.server.entity_of_mut(husk).expect("camel_husk").y_rot = 180.0;
    // Past the 52-tick stand transition so the seat is the steady one.
    srv.tick_n(60);
    let pid = srv.eid(N);
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, husk),
        "the player mounts the camel husk"
    );
    srv.tick_n(1);
    assert_eq!(srv.player(N).vehicle, Some(husk), "the player is seated");
    let p = srv.player(N).pos;
    let c0 = srv.server.entity_of(husk).expect("camel_husk").feet_pos();
    assert!(
        (p.x - c0.x).abs() < 1e-5
            && (p.z - (c0.z - 0.5)).abs() < 1e-5
            && (p.y - (c0.y + 2.0)).abs() < 1e-5,
        "the camel husk seat is 2.0 up and 0.5 forward: feet {c0:?}, rider {p:?}"
    );
}

/// `CamelHusk` is always tamed (`Camel.isTamed` true), so the rider's E
/// (`OPEN_INVENTORY`) opens the mount screen like the other horse-family
/// mounts.
#[test]
fn camel_husk_open_inventory_opens_the_mount_screen() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill -6 200 -6 6 200 6 minecraft:stone");
    srv.cmd("fill -6 201 -6 6 206 6 minecraft:air");
    let out = srv.cmd("summon minecraft:camel_husk 0.5 201.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon camel husk: {out}");
    let husk = find(&srv, "minecraft:camel_husk");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let pid = srv.eid(N);
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, husk),
        "the player mounts the camel husk"
    );
    c.sync(&mut srv, 4);
    c.player_command(&mut srv, 5, 0);
    c.until(&mut srv, "the camel husk mount screen opens", 50, |c| c.open_id != 0);
    let (cid, cols, entity) = c.mount_open.expect("MountScreenOpen arrives for the camel husk");
    assert_eq!(entity, husk, "MountScreenOpen names the ridden camel husk");
    assert_eq!(cols, 0, "a camel has no storage columns");
    assert_eq!(
        srv.player(N).open_menu.as_ref().map(|m| m.id),
        Some(cid),
        "the server holds the camel husk mount inventory menu"
    );
}

/// `ItemEntity.playerTouch`'s player query covers a happy-ghast rider across
/// the whole vehicle union: the rider sits in the forward seat 4.6 blocks from
/// an item under the far edge of the 4-wide ghast box (beyond the old 4.0
/// query pad) and still takes it.
#[test]
fn a_happy_ghast_far_seat_rider_picks_up_an_item_under_the_vehicle() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:happy_ghast 0.5 201.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon happy ghast: {out}");
    let ghast = find(&srv, "minecraft:happy_ghast");
    srv.server.entity_of_mut(ghast).expect("happy_ghast").y_rot = 0.0;
    srv.tick_n(2);
    let pid = srv.eid(N);
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, ghast),
        "the player mounts the happy ghast"
    );
    srv.tick_n(2);
    assert_eq!(srv.player(N).vehicle, Some(ghast), "the player is seated");
    let seat = srv.player(N).pos;
    let g = srv.server.entity_of(ghast).expect("happy_ghast").feet_pos();
    assert!(
        (seat.x - g.x).abs() < 1e-5 && (seat.z - (g.z + 1.7)).abs() < 1e-5,
        "the first player takes the forward seat (0, 4, 1.7): ghast {g:?}, rider {seat:?}"
    );

    // Item on the ground at the far edge of the ghast's inflated pickup box
    // (ghast box z -2.0..2.0 inflated 1.0 -> -2.5; item at z - 2.9 is inside
    // the -2.5 edge by its 0.125 half-width) while 4.6 blocks from the
    // seated player (old query pad 4.0 missed it; the fixed 5.5 finds it).
    let ix = g.x;
    let iz = g.z - 2.9;
    let out = srv.cmd(&format!(
        "summon minecraft:item {ix:.3} 201.0 {iz:.3} {{Item:{{id:\"minecraft:diamond\",count:1}},PickupDelay:0s}}"
    ));
    assert!(out.contains("Summoned"), "summon item: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.count_item(N, "diamond"),
        1,
        "the far-seat happy ghast rider picks up the item under the vehicle"
    );
}

/// `BoatItem.use`'s collision check includes the world border
/// (`CollisionGetter.noBorderCollision` via `box_hits_border`): a boat box
/// overlapping the border wall is refused and the item is not consumed.
#[test]
fn boat_placement_is_refused_when_the_box_hits_the_world_border() {
    let (mut srv, mut c) = boot();
    // Border centred at (0.5, 0.5), size 21 -> east wall at x = 11.0.
    let out = srv.cmd("worldborder center 0 0");
    assert!(out.contains("0.50"), "worldborder center: {out}");
    let out = srv.cmd("worldborder set 21");
    assert!(out.contains("Set the world border"), "worldborder set: {out}");
    srv.tp(N, 9.0, 201.0, 5.0);
    c.sync(&mut srv, 4);
    srv.give(N, "oak_boat", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "oak_boat");
    // Aim at the top of (10, 200, 5): boat box x 9.8125..11.1875 crosses the
    // border wall at 11.0 while clear of blocks and the placing player.
    c.look_at(&mut srv, Vec3 { x: 10.5, y: 201.0, z: 5.5 });
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        srv.server
            .overworld()
            .entities
            .iter()
            .all(|e| e.removed || e.kind.type_name() != "minecraft:oak_boat"),
        "a boat box overlapping the world border is refused"
    );
    assert_eq!(srv.count_item(N, "oak_boat"), 1, "the refused boat is not consumed");

    // Widening the border removes the wall: the same click spawns the boat.
    srv.cmd("worldborder set 1000");
    c.look_at(&mut srv, Vec3 { x: 10.5, y: 201.0, z: 5.5 });
    c.sync(&mut srv, 1);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        srv.server
            .overworld()
            .entities
            .iter()
            .any(|e| !e.removed && e.kind.type_name() == "minecraft:oak_boat"),
        "with the border moved away the boat places"
    );
    assert_eq!(srv.count_item(N, "oak_boat"), 0, "the placed boat is consumed");
}

/// `Consumable.startConsuming` (`Consumable`): a consumable whose
/// `consume_seconds` rounds to zero ticks is eaten immediately instead of
/// holding a use with `use_item_remaining = 0` that decrements to -1.
#[test]
fn a_zero_second_consumable_is_eaten_immediately() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.player_mut(N).food_data.food_level = 10;
    srv.player_mut(N).food_data.saturation_level = 0.0;
    let out = srv.cmd(&format!("give {N} minecraft:apple[consumable={{consume_seconds:0.0f}}] 1"));
    assert!(!out.contains("rror"), "give zero-second apple: {out}");
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "apple");
    c.sync(&mut srv, 2);
    assert_eq!(srv.count_item(N, "apple"), 1, "the apple is in hand");

    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert_eq!(srv.count_item(N, "apple"), 0, "the zero-second consumable is consumed at once");
    assert!(
        srv.player(N).use_item_stack.is_none(),
        "no zero-remaining use is left running"
    );
    assert_eq!(
        srv.player(N).food_data.food_level,
        14,
        "the apple's nutrition applied (10 -> 14)"
    );
}
