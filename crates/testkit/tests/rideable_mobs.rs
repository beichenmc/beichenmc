//! Rideable-mob slice: pig/strider rod steering and the horse-family
//! ride path (mount, jump command, boost, chest inventory).
//!
//! Vanilla anchors:
//! - `Pig.getControllingPassenger` (`Pig`) / `Strider`
//!   (`Strider`) — saddle + rod-holding first passenger.
//! - `Pig.mobInteract`/`Strider.mobInteract` ride branch
//!   (`Pig`, `Strider`).
//! - `ItemBasedSteering` (`ItemBasedSteering`) — `boost()` sets
//!   `DATA_BOOST_TIME = random(841) + 140`; the rod's
//!   `FoodOnAStickItem.use` (`FoodOnAStickItem`).
//! - `AbstractHorse.mobInteract` (`AbstractHorse`), the
//!   mount-inventory menu (`AbstractMountInventoryMenu`),
//!   `AbstractChestedHorse`'s `Items` round-trip
//!   (`AbstractChestedHorse`).
//! - `ServerGamePacketListenerImpl` `START_RIDING_JUMP`
//!   (`ServerGamePacketListenerImpl`) →
//!   `AbstractHorse.handleStartJump`/`onPlayerJump`
//!   (`AbstractHorse`).
//! - Ride motion is client-authoritative
//!   (`LivingEntity.travelRidden`, `LivingEntity`):
//!   the claims go through `ServerboundMoveVehicle`.
use beichen_player::entity::nbt::{entity_from_nbt, entity_to_nbt, EntityLoad};
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "RideT";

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

/// The `DATA_BOOST_TIME` values seen in this client's `set_entity_data`
/// stream for `eid` (index 18, Int — `Pig`).
fn seen_boost_times(c: &FakeClient, eid: i32) -> Vec<i32> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter_map(|it| match (it.index, it.value) {
            (18, EntityDataValue::Int(v)) => Some(v),
            _ => None,
        })
        .collect()
}

/// Every equine type round-trips `/summon` (with and without NBT) and
/// keeps its own `type_name` — the regression guard for the
/// per-name variant construction (mule/skeleton_horse/zombie_horse/
/// trader_llama must not alias onto donkey/horse/llama).
#[test]
fn summon_all_eight_equine_types() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 6.5);
    c.sync(&mut srv, 4);
    let mut before: Vec<i32> = Vec::new();
    for (i, t) in [
        "horse",
        "donkey",
        "mule",
        "skeleton_horse",
        "zombie_horse",
        "llama",
        "trader_llama",
        "camel",
    ]
    .iter()
    .enumerate()
    {
        let x = coord(i as f64 - 4.0);
        let out = srv.cmd(&format!("summon minecraft:{t} {x} 201.0 0.5 {{NoAI:1b}}"));
        assert!(out.contains("Summoned"), "{t}: {out}");
        let type_name = format!("minecraft:{t}");
        let eid = find_new(&srv, &before, &type_name);
        assert_eq!(
            srv.server.entity_of(eid).expect("entity").kind.type_name(),
            type_name,
            "{t} must keep its own type name"
        );
        before.push(eid);
    }
    // The NBT-less path (`summon_mob` → `MobData::new` + dims).
    let out = srv.cmd("summon minecraft:llama 0.5 201.0 3.5");
    assert!(out.contains("Summoned"), "{out}");
    let llama = find_new(&srv, &before, "minecraft:llama");
    let (w, h) = srv.server.entity_of(llama).expect("llama").kind.dims();
    assert!(
        (w - 0.9).abs() < 1e-6 && (h - 1.87).abs() < 1e-6,
        "llama dims 0.9x1.87, got {w}x{h}"
    );
}

/// Pig: saddle + mount + `carrot_on_a_stick` boost (`FoodOnAStickItem.use`)
/// + a client-authoritative `move_vehicle` claim.
#[test]
fn pig_ride_boost_and_move() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);

    let out = srv.cmd(
        "summon minecraft:pig 0.5 201.0 0.5 {NoAI:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}",
    );
    assert!(out.contains("Summoned"), "{out}");
    let pig = find_new(&srv, &[], "minecraft:pig");
    let peid = srv.eid(N);

    // --- mount (`Pig.mobInteract` ride branch) ---------------------------
    c.interact_entity(&mut srv, pig, 0);
    assert_eq!(srv.player(N).vehicle, Some(pig), "player rides the pig");
    // The mount's `set_passengers` is flushed by the entity tracker later in
    // the tick: wait for it on the client view, then check its contents.
    c.until(&mut srv, "set_passengers reaches the client", 200, move |c| {
        c.all::<wp::SetPassengers>()
            .iter()
            .any(|p| p.vehicle == pig && p.passengers == vec![peid])
    });
    let link = c.all::<wp::SetPassengers>();
    assert!(
        link.iter().any(|p| p.vehicle == pig && p.passengers == vec![peid]),
        "set_passengers(pig, [player]) seen: {link:?}"
    );

    // --- rod + boost (`FoodOnAStickItem.use`) ---------------------------
    srv.give(N, "carrot_on_a_stick", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "carrot_on_a_stick");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);

    let (boost_time, boost_total, boosting) =
        beichen_server::gameplay::mobs::steer::boost_state(&srv.server, pig)
            .expect("pig steering state");
    assert!(boosting, "boost() must engage the steering");
    assert!(
        boost_time <= boost_total,
        "the boost counter ramps within the total, got {boost_time}/{boost_total}"
    );
    assert!(
        (140..981).contains(&boost_total),
        "DATA_BOOST_TIME = random(841) + 140, got {boost_total}"
    );
    // `DATA_BOOST_TIME` is pushed during dispatch and flushed to the entity
    // tracker later in the tick: wait for the client to see the synched value.
    c.until(&mut srv, "DATA_BOOST_TIME reaches the client", 200, move |c| {
        seen_boost_times(c, pig).contains(&boost_total)
    });
    assert!(
        seen_boost_times(&c, pig).contains(&boost_total),
        "the synched DATA_BOOST_TIME matches the server state: {:?} vs {boost_total}",
        seen_boost_times(&c, pig)
    );

    // --- client-authoritative move (`handleMoveVehicle`) -----------------
    c.sync(&mut srv, 2);
    let p0 = entity_feet(&srv, pig);
    c.move_vehicle(&mut srv, p0.x, p0.y, p0.z - 1.0, c.y_rot, 0.0);
    let p1 = entity_feet(&srv, pig);
    assert!(
        (p1.z - (p0.z - 1.0)).abs() < 0.25,
        "pig followed the claimed position: {p0:?} -> {p1:?}"
    );
    assert!(
        !c.saw::<wp::MoveVehicle>(),
        "no corrective move_vehicle (the claim was in range)"
    );
}

/// Horse: `Tameb` + saddle NBT → mount, `START_RIDING_JUMP` (action 3,
/// data 100) → `handleStartJump` + `onPlayerJump` (standing + pending
/// scale), and a raised-`Y` `move_vehicle` claim is accepted.
#[test]
fn horse_tame_saddle_ride_jump() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);

    let out = srv.cmd(
        "summon minecraft:horse 0.5 201.0 0.5 \
         {NoAI:1b,Tame:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}",
    );
    assert!(out.contains("Summoned"), "{out}");
    let horse = find_new(&srv, &[], "minecraft:horse");
    let peid = srv.eid(N);

    // The `Tame`/saddle NBT must have reached the variant + equipment.
    {
        let e = srv.server.entity_of(horse).expect("horse");
        let EntData::Mob(m) = &e.data else { panic!("not a mob") };
        let MobVariant::Horse { tame, .. } = &m.variant else {
            panic!("not a horse variant")
        };
        assert!(*tame, "Tame:1b loaded");
        assert!(
            !m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty(),
            "saddle equipment loaded"
        );
    }

    // --- mount -----------------------------------------------------------
    c.interact_entity(&mut srv, horse, 0);
    assert_eq!(srv.player(N).vehicle, Some(horse), "player rides the horse");
    let link = c.all::<wp::SetPassengers>();
    assert!(
        link.iter().any(|p| p.vehicle == horse && p.passengers == vec![peid]),
        "set_passengers(horse, [player]) seen: {link:?}"
    );

    // --- START_RIDING_JUMP (action 3, data 100) --------------------------
    c.player_command(&mut srv, 3, 100);
    assert_eq!(
        beichen_server::gameplay::mobs::horse::horse_jump_pending(&srv.server, horse),
        1.0,
        "data >= 90 → pending scale 1.0 (`PlayerRideableJumping`)"
    );
    // `handleStartJump` → `standIfPossible` sets the standing flag (bit 32,
    // metadata 18 — `AbstractHorse`). The flag is pushed in
    // dispatch and flushed to the entity tracker later in the tick: wait for it
    // on the client view.
    let standing_set = |c: &FakeClient| {
        c.all::<wp::SetEntityData>().into_iter().any(|m| {
            m.id == horse
                && m.items.iter().any(|it| {
                    matches!(
                        (it.index, &it.value),
                        (18, EntityDataValue::Byte(b)) if b & 32 != 0
                    )
                })
        })
    };
    c.until(&mut srv, "the standing flag reaches the client", 200, |c| standing_set(c));
    assert!(standing_set(&c), "standing flag set by handleStartJump");

    // --- raised-Y move claim is accepted ---------------------------------
    c.sync(&mut srv, 2);
    let p0 = entity_feet(&srv, horse);
    c.move_vehicle(&mut srv, p0.x, p0.y + 0.6, p0.z, c.y_rot, 0.0);
    let p1 = entity_feet(&srv, horse);
    assert!(
        p1.y > p0.y + 0.2,
        "horse accepted the raised-Y claim: {p0:?} -> {p1:?}"
    );
}

/// Donkey: `ChestedHorseb` → sneak-interact opens the mount menu, a
/// deposit lands in the variant's `Items`, and the list round-trips
/// through `entity_to_nbt` → `entity_from_nbt`.
#[test]
fn donkey_chest_persists() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);

    let out = srv.cmd(
        "summon minecraft:donkey 0.5 201.0 0.5 {NoAI:1b,Tame:1b,ChestedHorse:1b}",
    );
    assert!(out.contains("Summoned"), "{out}");
    let donkey = find_new(&srv, &[], "minecraft:donkey");

    srv.give(N, "diamond", 3);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "diamond");

    // --- sneak-interact opens `AbstractMountInventoryMenu` ---------------
    c.interact_entity_sneak(&mut srv, donkey, 0);
    c.until(&mut srv, "the mount menu opens on the client", 200, |c| c.open_id != 0);
    assert_ne!(c.open_id, 0, "mount menu opened");
    assert_eq!(
        c.open_slot_name(0),
        None,
        "slot 0 is the empty saddle slot"
    );
    // Chested donkey → 5 columns x 3 = 15 storage slots; the player hotbar
    // starts at wire 2 + 15 + 27 = 44 (hotbar slot 0 holds the diamonds).
    c.click_open(&mut srv, 44);
    c.click_open(&mut srv, 2);
    // The cursor is server state; put the stack back if the deposit left one.
    if srv.player(N).inventory.carried.0.is_some() {
        c.click_open(&mut srv, 44);
    }
    c.close_menu(&mut srv);

    let items = match &srv.server.entity_of(donkey).expect("donkey").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Donkey { items, .. } => items.clone(),
            _ => panic!("not a donkey variant: {}", m.type_name()),
        },
        _ => panic!("not a mob"),
    };
    assert!(
        !items.is_empty() && items[0].item.name() == "minecraft:diamond",
        "deposited stack lives in storage slot 0: {items:?}"
    );
    assert_eq!(items[0].count, 3);

    // `AbstractChestedHorse.addAdditionalSaveData` → `readAdditionalSaveData`
    // round-trip (`AbstractChestedHorse`).
    let ent = srv.server.entity_of(donkey).expect("donkey");
    let tag = entity_to_nbt(ent);
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("donkey must load live")
    };
    let EntData::Mob(m2) = &loaded.data else {
        panic!("reload produced a non-mob")
    };
    let MobVariant::Donkey { items: items2, .. } = &m2.variant else {
        panic!("reload produced a non-donkey")
    };
    assert_eq!(items2[0].item.name(), "minecraft:diamond");
    assert_eq!(items2[0].count, 3, "Items survive the NBT round-trip");
}

/// Strider: saddle + mount + `warped_fungus_on_a_stick` boost.
#[test]
fn strider_ride_warped_fungus() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);

    let out = srv.cmd(
        "summon minecraft:strider 0.5 201.0 0.5 \
         {NoAI:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}",
    );
    assert!(out.contains("Summoned"), "{out}");
    let strider = find_new(&srv, &[], "minecraft:strider");
    let peid = srv.eid(N);

    c.interact_entity(&mut srv, strider, 0);
    assert_eq!(
        srv.player(N).vehicle,
        Some(strider),
        "player rides the strider"
    );
    // The mount's `set_passengers` is flushed by the entity tracker later in
    // the tick: wait for it on the client view, then check its contents.
    c.until(&mut srv, "set_passengers reaches the client", 200, move |c| {
        c.all::<wp::SetPassengers>()
            .iter()
            .any(|p| p.vehicle == strider && p.passengers == vec![peid])
    });
    let link = c.all::<wp::SetPassengers>();
    assert!(
        link.iter().any(|p| p.vehicle == strider && p.passengers == vec![peid]),
        "set_passengers(strider, [player]) seen: {link:?}"
    );

    srv.give(N, "warped_fungus_on_a_stick", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "warped_fungus_on_a_stick");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);

    let (boost_time, boost_total, boosting) =
        beichen_server::gameplay::mobs::steer::boost_state(&srv.server, strider)
            .expect("strider steering state");
    assert!(boosting, "boost() must engage the steering");
    assert!(
        boost_time <= boost_total,
        "the boost counter ramps within the total, got {boost_time}/{boost_total}"
    );
    assert!(
        (140..981).contains(&boost_total),
        "DATA_BOOST_TIME = random(841) + 140, got {boost_total}"
    );
    // `DATA_BOOST_TIME` is pushed during dispatch and flushed to the entity
    // tracker later in the tick: wait for the client to see the synched value.
    c.until(&mut srv, "DATA_BOOST_TIME reaches the client", 200, move |c| {
        seen_boost_times(c, strider).contains(&boost_total)
    });
    assert!(
        seen_boost_times(&c, strider).contains(&boost_total),
        "the synched DATA_BOOST_TIME matches the server state: {:?} vs {boost_total}",
        seen_boost_times(&c, strider)
    );
}
