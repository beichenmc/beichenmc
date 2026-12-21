//! Vehicle slice (plan M7): boats/rafts, chest boats, minecarts, and the
//! mount/dismount packet plumbing.
//!
//! Vanilla anchors:
//! - `BoatItem.use` → POV clip (`Fluid.ANY`) → `Boat`/`ChestBoat` spawn at the
//!   hit (`BoatItem`); `AbstractBoat.interact` mounts the player
//!   (`AbstractBoat`).
//! - `ServerGamePacketListenerImpl.handleMoveVehicle` accepts the
//!   client-claimed vehicle position after the moved-too-quickly / collision
//!   checks; `ClientboundSetPassengersPacket` is broadcast on every
//!   `ServerEntity.sendChanges` passenger diff (`ServerEntity`).
//! - Sneak dismount: `PlayerInput.shift` → `Entity.isShiftKeyDown` →
//!   `Player.rideTick`'s `stopRiding()` (`Player`; 26.2 keeps
//!   the shift state — 26.1.2 cleared it with `setShiftKeyDown(false)`).
//! - `OldMinecartBehavior.tick`/`moveAlongTrack` (`OldMinecartBehavior:
//!   56-90,117+`) rolls a cart downhill on unpowered slopes.
//! - `AbstractChestBoat` opens a 27-slot container on sneak-interact
//!   (`AbstractChestBoat` `interact` + `ChestMenu.threeRows`); its `Items`
//!   list round-trips through `addAdditionalSaveData`.
use beichen_player::entity::nbt::{entity_from_nbt, entity_to_nbt, EntityLoad};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "VehT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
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

fn entity_feet(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").feet_pos()
}

fn eids(srv: &TestServer) -> Vec<i32> {
    srv.server.overworld().entities.iter().map(|e| e.eid).collect()
}

/// A walled 7x7 water pool (stone ring at x/z=±4 holds the sources in);
/// water surface sits at y≈201.89, so a boat's eye (y≈202.4) reads air —
/// `AbstractBoat.canAddPassenger` (`AbstractBoat`) denies mounts
/// while the eye is in water, so the ring matters, not just the pool.
fn water_pool(srv: &mut TestServer) {
    srv.cmd("fill -4 201 -4 4 201 4 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:water");
    srv.cmd("fill -4 202 -4 4 202 4 minecraft:air");
}

/// Boat placement → mount → `move_vehicle` → sneak dismount, with the
/// `set_passengers` wire shape asserted at both ends.
#[test]
fn boat_place_mount_move_dismount() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 5.5);
    water_pool(&mut srv);
    c.sync(&mut srv, 6);

    // --- place the boat (`BoatItem.use`) --------------------------------
    srv.give(N, "oak_boat", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "oak_boat");
    // Eye at (0.5, 202.62, 5.5); the pool edge (surface y≈201.89) needs a
    // pitch below ~19° — a 12.6° look-down crosses the fluid inside the pool.
    c.look_at(&mut srv, Vec3 { x: 0.5, y: 201.0, z: 0.0 });
    let before = eids(&srv);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 3);
    let boat = find_new(&srv, &before, "minecraft:oak_boat");
    let boat_pos = entity_feet(&srv, boat);
    assert!(
        (boat_pos.z - 5.5).abs() > 0.3,
        "boat placed out over the pool, z={} (player z=5.5)",
        boat_pos.z
    );

    // --- mount (`AbstractBoat.interact` → `Entity.startRiding`) ----------
    // The boat spawns half-submerged and takes ~25 ticks of `floatBoat`'s
    // velocity-ramped buoyancy to lift its eye above the surface;
    // `canAddPassenger` denies mounts while `isEyeInFluid(WATER)`
    // (`AbstractBoat`).
    c.sync(&mut srv, 40);
    let peid = srv.eid(N);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(
        srv.player(N).vehicle,
        Some(boat),
        "player rides the boat"
    );
    let link = c.all::<wp::SetPassengers>();
    assert!(
        link.iter().any(|p| p.vehicle == boat && p.passengers == vec![peid]),
        "set_passengers(vehicle, [player]) seen: {link:?}"
    );

    // --- client-authoritative move (`handleMoveVehicle`) -----------------
    // `tickPlayer` captures `lastVehicle` once per tick — wait a beat so the
    // anchor registers, then send the claimed position one block north.
    c.sync(&mut srv, 2);
    let p0 = entity_feet(&srv, boat);
    c.move_vehicle(&mut srv, p0.x, p0.y, p0.z - 1.0, c.y_rot, 0.0);
    let p1 = entity_feet(&srv, boat);
    assert!(
        (p1.z - (p0.z - 1.0)).abs() < 0.25,
        "boat followed the claimed position: {p0:?} -> {p1:?}"
    );
    assert!(
        !c.saw::<wp::MoveVehicle>(),
        "no corrective move_vehicle (the claim was in range)"
    );

    // --- sneak dismount ---------------------------------------------------
    c.input_move(&mut srv, false, false, false, false, false, true, false);
    c.sync(&mut srv, 3);
    assert_eq!(srv.player(N).vehicle, None, "sneak dismounted the boat");
    // 26.2 `Player.rideTick` (`Player`) dropped the 26.1.2
    // `setShiftKeyDown(false)` after `stopRiding()`: the rider keeps the
    // shift state while the key is held.
    assert!(
        srv.player(N).input_shift,
        "shift state survives the sneak dismount (26.2 Player.rideTick)"
    );
    assert!(
        srv.player(N).shared_flag_bits & beichen_player::shared_flags::SHIFT != 0,
        "SNEAKING shared flag stays set while shift is held"
    );
    assert_eq!(
        srv.player(N).pose,
        beichen_player::pose::CROUCHING,
        "rider stays crouched after the sneak dismount"
    );
    c.input_move(&mut srv, false, false, false, false, false, false, false);
    assert_eq!(srv.player(N).vehicle, None, "sneak dismounted the boat");
    let unlink = c.all::<wp::SetPassengers>();
    assert!(
        unlink
            .iter()
            .any(|p| p.vehicle == boat && p.passengers.is_empty()),
        "set_passengers(vehicle, []) on dismount: {unlink:?}"
    );
}

/// Chest boat: sneak-interact opens the 27-slot container, a deposit lands
/// in the entity's `Items`, and the list round-trips through `entity_to_nbt`
/// → `entity_from_nbt` (`AbstractChestBoat.addAdditionalSaveData`).
#[test]
fn chest_boat_inventory_persists() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    water_pool(&mut srv);
    c.sync(&mut srv, 6);

    let out = srv.cmd("summon minecraft:oak_chest_boat 0.5 202.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let boat = find_new(&srv, &[], "minecraft:oak_chest_boat");

    srv.give(N, "diamond", 3);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "diamond");

    c.interact_entity_sneak(&mut srv, boat, 0);
    assert_ne!(c.open_id, 0, "chest boat menu opened");
    // `ChestMenu.threeRows`: 27 container slots, then the 27+9 player grid —
    // hotbar slot 0 (the diamonds) is wire index 27 + 27 = 54. `click_open`
    // targets the chest menu (`container_id = open_id`), not the player
    // inventory that `move_slot`'s container-0 clicks address.
    c.click_open(&mut srv, 54);
    c.click_open(&mut srv, 0);
    if c.carried.0.is_some() {
        c.click_open(&mut srv, 54);
    }
    c.close_menu(&mut srv);

    let items = match &srv.server.entity_of(boat).expect("boat").data {
        EntData::Boat(b) => b.items.clone(),
        _ => panic!("not a boat"),
    };
    assert_eq!(
        items[0].item.name(),
        "minecraft:diamond",
        "deposited stack lives in slot 0: {items:?}"
    );
    assert_eq!(items[0].count, 3);

    // `AbstractChestBoat.addAdditionalSaveData` → `loadAdditional` round-trip.
    let ent = srv.server.entity_of(boat).expect("boat");
    let tag = entity_to_nbt(ent);
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("chest boat must load live")
    };
    let EntData::Boat(b2) = &loaded.data else {
        panic!("reload produced a non-boat")
    };
    assert_eq!(b2.items[0].item.name(), "minecraft:diamond");
    assert_eq!(b2.items[0].count, 3, "Items survive the NBT round-trip");
}

/// `MinecartHopper.createMenu` returns `HopperMenu` over the cart's five
/// slots (`MinecartHopper`; `HopperMenu`). A
/// `generic_9x1` window invents four local slots whose contents are discarded
/// by the five-slot vehicle write-back.
#[test]
fn hopper_minecart_menu_has_five_slots_and_loses_nothing() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let out = srv.cmd("summon minecraft:hopper_minecart 1.5 201.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:hopper_minecart");
    srv.give(N, "diamond", 1);
    let flat = c.wait_inv_slot(&mut srv, "diamond");

    c.interact_entity(&mut srv, cart, 0);
    assert_ne!(c.open_id, 0, "hopper minecart menu opened");
    let slot_count = c.open_items.len();
    let container_slots = slot_count - 36;
    let source = if flat >= 36 {
        container_slots + 27 + (flat - 36) as usize
    } else {
        container_slots + (flat - 9) as usize
    };

    // Slot 8 is a phantom container slot in the broken nine-slot window. In
    // HopperMenu it is an ordinary player-inventory slot and must survive.
    c.click_open(&mut srv, source as i16);
    c.click_open(&mut srv, 8);
    c.close_menu(&mut srv);

    let cart_count = match &srv.server.entity_of(cart).expect("cart").data {
        EntData::Minecart(cart) => cart
            .items
            .iter()
            .filter(|stack| stack.item.name() == "minecraft:diamond")
            .map(|stack| stack.count)
            .sum::<i32>(),
        _ => panic!("not a minecart"),
    };
    assert_eq!(cart_count + srv.count_item(N, "diamond"), 1, "closing the hopper cart lost the diamond");
    assert_eq!(slot_count, 41, "HopperMenu has five container slots plus 36 player slots");
    assert_eq!(
        c.open_type,
        mc_data::registry::protocol_id("minecraft:menu", "minecraft:hopper").expect("hopper menu type"),
        "hopper minecart uses the hopper window type",
    );
    // `Entity.getDisplayName` (`Entity`), not `container.hopper`.
    assert_eq!(
        c.open_title,
        mc_protocol::Text::translatable("entity.minecraft.hopper_minecart"),
        "the hopper cart window carries the entity's name",
    );
}

/// `OldMinecartBehavior.moveAlongTrack` — a cart placed on an ascending rail
/// rolls downhill under gravity on unpowered track.
#[test]
fn minecart_rolls_down_slope() {
    let (mut srv, _c) = boot();
    // Staircase: rail at (0,202,2) on a stone step, rail at (0,201,1) one
    // block lower — vanilla `RailState.place` resolves (0,201,1) to
    // `ascending_south` (verified on the vanilla oracle: `execute if block
    // … rail[shape=ascending_south]`). The cart goes on the *slope* cell:
    // a cart summoned on the flat top rail stays put (oracle-checked).
    srv.cmd("setblock 0 200 2 minecraft:stone");
    srv.cmd("setblock 0 200 1 minecraft:stone");
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 200 -1 minecraft:stone");
    srv.cmd("setblock 0 200 -2 minecraft:stone");
    srv.cmd("setblock 0 201 2 minecraft:stone");
    srv.cmd("setblock 0 202 2 minecraft:rail");
    srv.cmd("setblock 0 201 1 minecraft:rail");
    srv.cmd("setblock 0 201 0 minecraft:rail");
    srv.cmd("setblock 0 201 -1 minecraft:rail");
    srv.cmd("setblock 0 201 -2 minecraft:rail");
    let out = srv.cmd("summon minecraft:minecart 0.5 201.1 1.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:minecart");
    let p0 = entity_feet(&srv, cart);
    assert!((p0.y - 201.0).abs() < 0.2, "cart starts on the slope rail: {p0:?}");
    srv.tick_n(60);
    let p1 = entity_feet(&srv, cart);
    assert!(
        p1.z < p0.z - 0.5,
        "cart rolled downhill (-z): {p0:?} -> {p1:?}"
    );
}

/// Mount/dismount a rideable minecart — the same `set_passengers` wiring as
/// the boat test, on the `AbstractMinecart.interact` path.
#[test]
fn minecart_mount_dismount() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let out = srv.cmd("summon minecraft:minecart 0.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:minecart");
    let peid = srv.eid(N);

    c.interact_entity(&mut srv, cart, 0);
    assert_eq!(srv.player(N).vehicle, Some(cart), "player rides the cart");
    assert!(
        c.all::<wp::SetPassengers>()
            .iter()
            .any(|p| p.vehicle == cart && p.passengers == vec![peid])
    );
    c.input_move(&mut srv, false, false, false, false, false, true, false);
    c.sync(&mut srv, 3);
    assert_eq!(srv.player(N).vehicle, None, "sneak dismounted the cart");
}

/// `Minecart.interact` (Minecart, 26.3): a successful mount is
/// `SUCCESS_SERVER`; a click on an occupied cart is `PASS`.
#[test]
fn minecart_interact_results_match_26_3() {
    use beichen_server::gameplay::{mobs::interact::InteractionResult, vehicle::interact::vehicle_interact};
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let out = srv.cmd("summon minecraft:minecart 0.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:minecart");
    let peid = srv.eid(N);
    assert_eq!(
        vehicle_interact(&mut srv.server, peid, cart, 0),
        InteractionResult::SuccessServer,
        "a successful mount is SUCCESS_SERVER"
    );
    assert_eq!(srv.player(N).vehicle, Some(cart), "player rides the cart");
    assert_eq!(
        vehicle_interact(&mut srv.server, peid, cart, 0),
        InteractionResult::Pass,
        "a click on an occupied cart is PASS"
    );
}

/// `AbstractBoat.pushAndBoard` (`AbstractBoat`): a nearby
/// `LivingEntity` that fits boards an empty boat (`addNewPassengers =
/// !controllingPassengerIsPlayer`), broadcasting `set_passengers`.
#[test]
fn boat_mob_auto_boards() {
    let (mut srv, _c) = boot();
    water_pool(&mut srv);
    let out = srv.cmd("summon minecraft:oak_boat 0.5 202.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let boat = find_new(&srv, &[], "minecraft:oak_boat");
    // NoAI: the cow must not wander out of the boarding box before the tick.
    let out = srv.cmd("summon minecraft:cow 0.5 202.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let cow = find_new(&srv, &[boat], "minecraft:cow");
    srv.tick_n(6);
    let passengers = srv
        .server
        .entity_of(boat)
        .expect("boat")
        .passengers
        .clone();
    assert!(
        passengers.contains(&cow),
        "cow boarded the empty boat: {passengers:?}"
    );
}

/// `AbstractBoat.pushAndBoard` boards the cow; `AbstractBoat.positionRider`
/// (`AbstractBoat`) then sets its body and head yaw to the boat's
/// (`clampRotation`) while the boat has a free seat.
#[test]
fn a_boarded_cow_takes_the_boat_yaw() {
    let (mut srv, _c) = boot();
    water_pool(&mut srv);
    let out = srv.cmd("summon minecraft:oak_boat 0.5 202.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let boat = find_new(&srv, &[], "minecraft:oak_boat");
    srv.server.entity_of_mut(boat).expect("boat").y_rot = 90.0;
    let out = srv.cmd("summon minecraft:cow 0.5 202.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let cow = find_new(&srv, &[boat], "minecraft:cow");
    srv.tick_n(6);
    let passengers = srv.server.entity_of(boat).expect("boat").passengers.clone();
    assert!(passengers.contains(&cow), "cow boarded the boat: {passengers:?}");
    let cow_yaw = srv.server.entity_of(cow).expect("cow").y_rot;
    assert!((cow_yaw - 90.0).abs() < 1e-3, "cow yaw {cow_yaw} follows the boat's 90");
}

/// Whether two yaws name the same direction, modulo 360.
fn same_angle(a: f32, b: f32) -> bool {
    let d = (a - b).rem_euclid(360.0);
    d < 1e-3 || 360.0 - d < 1e-3
}

/// A full boat offsets its `Animal` riders (`AbstractBoat.calculatePassengerBodyYRot`,
/// `AbstractBoat`): 90 degrees off the boat's yaw on even ids and
/// 270 on odd ids.
#[test]
fn a_full_boat_offsets_its_animal_riders_by_id_parity() {
    let (mut srv, _c) = boot();
    water_pool(&mut srv);
    let out = srv.cmd("summon minecraft:oak_boat 0.5 202.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let boat = find_new(&srv, &[], "minecraft:oak_boat");
    srv.server.entity_of_mut(boat).expect("boat").y_rot = 90.0;
    let out = srv.cmd("summon minecraft:cow 0.4 202.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let first = find_new(&srv, &[boat], "minecraft:cow");
    let out = srv.cmd("summon minecraft:cow 0.6 202.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let second = find_new(&srv, &[boat, first], "minecraft:cow");
    srv.tick_n(8);
    let passengers = srv.server.entity_of(boat).expect("boat").passengers.clone();
    assert_eq!(passengers.len(), 2, "both cows boarded: {passengers:?}");
    for cow in [first, second] {
        let want = 90.0 + if cow % 2 == 0 { 90.0 } else { 270.0 };
        let got = srv.server.entity_of(cow).expect("cow").y_rot;
        assert!(same_angle(got, want), "cow {cow} yaw {got} is not {want}");
    }
}

/// `minecraft:can_turn_in_boats` (breeze only,
/// `data/minecraft/tags/entity_type/can_turn_in_boats.json`) skips the turn and
/// the clamp of `AbstractBoat.positionRider` (`AbstractBoat`).
#[test]
fn a_breeze_rider_keeps_its_own_yaw() {
    let (mut srv, _c) = boot();
    water_pool(&mut srv);
    let out = srv.cmd("summon minecraft:oak_boat 0.5 202.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let boat = find_new(&srv, &[], "minecraft:oak_boat");
    srv.server.entity_of_mut(boat).expect("boat").y_rot = 90.0;
    let out = srv.cmd("summon minecraft:breeze 0.5 202.0 0.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let breeze = find_new(&srv, &[boat], "minecraft:breeze");
    srv.server.entity_of_mut(breeze).expect("breeze").y_rot = 200.0;
    srv.tick_n(6);
    let passengers = srv.server.entity_of(boat).expect("boat").passengers.clone();
    assert!(passengers.contains(&breeze), "breeze boarded the boat: {passengers:?}");
    let yaw = srv.server.entity_of(breeze).expect("breeze").y_rot;
    assert_eq!(yaw, 200.0, "a breeze keeps its own yaw in a boat");
}

/// `Entity.setRemoved` stops every passenger (`Entity`), whatever the removal reason: a rider of a
/// removed minecart is dismounted at a spot beside the cart, and the viewers and the rider get `SetPassengers(cart, [])`.
#[test]
fn a_removed_minecart_dismounts_its_rider() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let out = srv.cmd("summon minecraft:minecart 0.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:minecart");
    c.interact_entity(&mut srv, cart, 0);
    assert_eq!(srv.player(N).vehicle, Some(cart), "player rides the cart");
    c.sync(&mut srv, 2);

    c.clear_journal();
    srv.server.remove_entity(cart);
    c.sync(&mut srv, 3);

    assert_eq!(srv.player(N).vehicle, None, "the rider is no longer riding the removed cart");
    let unlink = c.all::<wp::SetPassengers>();
    assert!(
        unlink.iter().any(|p| p.vehicle == cart && p.passengers.is_empty()),
        "SetPassengers(cart, []) reaches the rider: {unlink:?}"
    );
    let feet = srv.player(N).pos;
    let beside = ((feet.x - 0.5).powi(2) + (feet.z - 0.5).powi(2)).sqrt();
    assert!(beside < 2.0, "the dismount spot is beside the cart, the rider is at {feet:?}");
    assert!((feet.y - 201.0).abs() < 1.0, "the dismount spot is on the floor, the rider is at {feet:?}");
}

/// Dry stone floor at y=200 with open air above it, so a boat on it has nothing but the floor under it.
fn dry_floor(srv: &mut TestServer) {
    srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 205 3 minecraft:air");
}

/// A boat is solid to a walking player: the hull is a collider in the player's move (`Entity.move` →
/// `Entity.collide`, `Entity`), so the walk stops at it. A client claim that would step through the hull is
/// rejected and the player is teleported back (`ServerGamePacketListenerImpl.handleMovePlayer`). The oak boat is
/// 1.375 wide (`AbstractBoat`), so its hull reaches 0.6875 from the centre; the player's box is 0.6 wide, so its centre
/// cannot pass 0.5 + 0.6875 + 0.3 = 1.4875 on the way in.
#[test]
fn a_player_walking_into_a_boat_is_stopped_by_its_hull() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    srv.tp(N, 0.5, 201.0, 4.5);
    c.sync(&mut srv, 4);
    c.clear_journal();

    // Quarter-block steps at a walking pace, north into the hull (one big claim would be a speed check instead).
    let mut z = 4.5;
    for _ in 0..16 {
        z -= 0.25;
        c.move_to(&mut srv, 0.5, 201.0, z, true);
        c.sync(&mut srv, 2);
    }
    assert!(srv.server.entity_of(boat).is_some_and(|e| !e.removed), "the boat is still there");
    let stop = srv.player(N).pos.z;
    let boat_pos = srv.server.entity_of(boat).map(|e| e.pos);
    assert!(stop >= 1.4875 - 0.01, "the player stops at the hull's edge, not inside it: z {stop}, boat at {boat_pos:?}");
    assert!(
        !c.all::<wp::PlayerPosition>().is_empty(),
        "the claim that walked into the hull is corrected by a position packet"
    );
}

/// `Entity.hasExactlyOnePlayerPassenger` counts every player in the tree under the vehicle, nested riders included, so the
/// `RootVehicle` save (`player_persist::save_root_vehicle`) and the quit-time unload (`unload_quitter_entities`) agree:
/// a boat carrying one player directly and a second on its donkey has two players, and is neither saved nor unloaded.
#[test]
fn exactly_one_player_passenger_counts_nested_riders() {
    use beichen_server::gameplay::passengers;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut ca = FakeClient::connect(&mut srv, "RvA");
    let mut cb = FakeClient::connect(&mut srv, "RvB");
    srv.tp("RvA", 0.5, 201.0, 0.5);
    srv.tp("RvB", 3.5, 201.0, 0.5);
    ca.sync(&mut srv, 8);
    cb.sync(&mut srv, 8);
    let boat = srv.summon_plain("minecraft:oak_boat", 0.5, 201.0, 0.5);
    let donkey = srv.summon_plain("minecraft:donkey", 0.5, 201.0, 0.5);
    let (a, b) = (srv.eid("RvA"), srv.eid("RvB"));

    assert!(passengers::mount(&mut srv.server, a, boat), "player A boards the boat");
    assert!(passengers::has_exactly_one_player_passenger(&srv.server, boat), "one direct player rider");
    assert!(passengers::mount(&mut srv.server, donkey, boat), "the donkey boards the boat");
    assert!(passengers::mount(&mut srv.server, b, donkey), "player B rides the donkey");
    assert_eq!(passengers::self_and_passengers(&srv.server, boat).len(), 4, "boat, donkey and both players");
    assert!(
        !passengers::has_exactly_one_player_passenger(&srv.server, boat),
        "a second player nested on the donkey makes two players under the boat"
    );
    passengers::detach(&mut srv.server, b);
    assert!(
        passengers::has_exactly_one_player_passenger(&srv.server, boat),
        "once the nested rider leaves only player A remains"
    );
}

/// Ridden boat `fall_distance` tracking (`AbstractBoat.checkFallDamage` via
/// `handleMoveVehicle`): accumulates while descending in air, resets to 0 on
/// ground landing without destroying the boat or hurting the rider, and resets
/// to 0 when descending into/over water.
#[test]
fn ridden_boat_tracks_fall_distance_and_resets_on_land_and_water() {
    let (mut srv, mut c) = boot();
    // Stone floor at y=200, clear air above up to y=215.
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 215 4 minecraft:air");
    srv.tp(N, 0.5, 210.0, 0.5);
    c.sync(&mut srv, 4);

    let boat = srv.summon_plain("minecraft:oak_boat", 0.5, 210.0, 0.5);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(N).vehicle, Some(boat), "player rides the boat");
    c.sync(&mut srv, 2);

    let start_hp = srv.player(N).health;
    c.on_ground = false;

    // Descend in air in 0.4-block steps (stays within move-vehicle tolerance).
    let mut y = 210.0;
    for _ in 0..5 {
        y -= 0.4;
        c.move_vehicle(&mut srv, 0.5, y, 0.5, c.y_rot, 0.0);
    }
    let fall_mid = srv.server.entity_of(boat).expect("boat").fall_distance;
    assert!(
        (fall_mid - 2.0).abs() < 1e-6,
        "ridden boat accumulated fall_distance while airborne: {fall_mid}"
    );
    let last_yd = match &srv.server.entity_of(boat).expect("boat").data {
        EntData::Boat(b) => b.last_yd,
        _ => panic!("expected boat"),
    };
    assert!(
        (last_yd - (-0.4)).abs() < 1e-6,
        "last_yd tracks client_delta.y: {last_yd}"
    );

    // Land on the stone floor at y=201.0 (step down in chunks so moved-wrongly doesn't snap back).
    while y > 201.4 {
        y -= 0.4;
        c.move_vehicle(&mut srv, 0.5, y, 0.5, c.y_rot, 0.0);
    }
    c.on_ground = true;
    c.move_vehicle(&mut srv, 0.5, 201.0, 0.5, c.y_rot, 0.0);
    c.sync(&mut srv, 2);

    let boat_ent = srv.server.entity_of(boat).expect("boat still exists");
    assert!(!boat_ent.removed, "boat must not break on fall landing");
    assert_eq!(boat_ent.fall_distance, 0.0, "fall_distance resets on landing");
    assert_eq!(srv.player(N).health, start_hp, "rider takes no fall damage in a boat");
    assert_eq!(srv.player(N).vehicle, Some(boat), "rider stays in the boat");

    // Now test water reset: teleport boat+rider up over a water pool and descend over water.
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:water");
    c.sync(&mut srv, 1);
    if let Some(e) = srv.server.entity_of_mut(boat) {
        let half_y = e.kind.dims().1 as f64 / 2.0;
        e.pos = Vec3::new(0.5, 205.0 + half_y, 0.5);
        e.on_ground = false;
        e.fall_distance = 0.0;
    }
    c.sync(&mut srv, 2);
    c.on_ground = false;
    c.move_vehicle(&mut srv, 0.5, 204.5, 0.5, c.y_rot, 0.0);
    assert!(
        (srv.server.entity_of(boat).expect("boat").fall_distance - 0.5).abs() < 1e-6,
        "fall_distance accumulates in air above water"
    );
    // Move to y=202.0 where block below (y=201) is water -> below_water resets fall_distance.
    for next_y in [204.0, 203.5, 203.0, 202.5, 202.0] {
        c.move_vehicle(&mut srv, 0.5, next_y, 0.5, c.y_rot, 0.0);
    }
    assert_eq!(
        srv.server.entity_of(boat).expect("boat").fall_distance,
        0.0,
        "fall_distance resets when water is below"
    );
}

#[test]
fn summon_minecart_on_rail_and_above_stone_keeps_spawn_height() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "CartSummon");
    srv.tick_n(2);
    // Solid stone platform at y=200; rails at y=201 for z=-2, 0, 4; clear stone top for z=2.
    srv.cmd("fill 0 200 -4 4 200 6 minecraft:stone");
    srv.cmd("fill 0 201 -4 4 205 6 minecraft:air");
    srv.cmd("setblock 2 201 -2 minecraft:rail");
    srv.cmd("setblock 2 201 0 minecraft:rail");
    srv.cmd("setblock 2 201 2 minecraft:stone");
    srv.cmd("setblock 2 201 4 minecraft:rail");

    assert!(srv.cmd("summon minecraft:furnace_minecart 2 201 -2").contains("Summoned"));
    let furnace = find_new(&srv, &[], "minecraft:furnace_minecart");
    assert!(srv.cmd("summon minecraft:minecart 2 201 0").contains("Summoned"));
    let rail_cart = find_new(&srv, &[furnace], "minecraft:minecart");
    assert!(srv.cmd("summon minecraft:minecart 2 202 2").contains("Summoned"));
    let stone_cart = find_new(&srv, &[furnace, rail_cart], "minecraft:minecart");
    assert!(srv.cmd("summon minecraft:tnt_minecart 2 201 4").contains("Summoned"));
    let tnt_cart = find_new(&srv, &[furnace, rail_cart, stone_cart], "minecraft:tnt_minecart");

    srv.tick_n(8);

    let furnace_y = srv.server.entity_of(furnace).expect("furnace").feet_pos().y;
    let rail_y = srv.server.entity_of(rail_cart).expect("rail cart").feet_pos().y;
    let stone_y = srv.server.entity_of(stone_cart).expect("stone cart").feet_pos().y;
    let tnt_y = srv.server.entity_of(tnt_cart).expect("tnt cart").feet_pos().y;

    assert!((furnace_y - 201.0625).abs() < 0.01, "control furnace_minecart y={furnace_y}");
    assert!((rail_y - 201.0625).abs() < 0.01, "summoned minecart on rail sank to y={rail_y}");
    assert!((stone_y - 202.0).abs() < 0.01, "summoned minecart above stone sank to y={stone_y}");
    assert!((tnt_y - 201.0625).abs() < 0.01, "summoned tnt_minecart on rail sank to y={tnt_y}");
}
