//! Same-tick packet bursts against one target (audit BMC-21 / BMC-34).
//!
//! Vanilla resolves a packet's target through the level's live lookup
//! (`ServerGamePacketListenerImpl.handleAttack` / `handleInteract`
//!  → `ServerLevel.getEntityOrPart`), and `Entity.setRemoved`
//! (`Entity`) takes the entity out of that lookup in the same call
//! (`levelCallback.onRemove` → `PersistentEntitySectionManager.Callback.onRemove`
//!  → `stopTracking` → `EntityLookup.remove`). So the second
//! packet of a burst finds no target at all.
//!
//! Our Phase-1 event pump dispatches every queued packet before the Phase-6 dead-entity
//! sweep, so a target the first packet discarded is still in the store with `removed` set.
//! `combat::handle_attack` refuses it at the dispatch level (the vanilla "not found"), and the
//! destroy paths carry vanilla's own guards: `VehicleEntity.hurtServer`,
//! `BlockAttachedEntity.hurtServer`. Before the fix the burst duplicated the
//! vehicle, its contents and the item-frame item once per packet.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::vehicle::{boat, minecart};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "BurstBot";

/// A survival player with a netherite sword at `(x, 201, z)`, attack strength recharged.
fn boot_at(x: f64, z: f64) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "netherite_sword", 1);
    c.hold(&mut srv, "netherite_sword");
    srv.tp(N, x, 201.0, z);
    // 20+ ticks of the attack-strength ticker: a full-strength swing does 8 damage,
    // past `VehicleEntity.hurtServer`'s 40 accumulated-damage threshold at once.
    c.sync(&mut srv, 25);
    (srv, c)
}

fn boot() -> (TestServer, FakeClient) {
    boot_at(1.5, 2.0)
}

fn summon(srv: &mut TestServer, cmd: &str) {
    let out = srv.cmd(cmd);
    assert!(out.contains("Summoned"), "summon failed: {out}");
}

fn find_eid(srv: &TestServer, pred: impl Fn(&EntData) -> bool) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && pred(&e.data))
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("target entity missing"))
}

fn is_gone(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_none_or(|e| e.removed)
}

/// Live item entities of `item`, summed by stack count.
fn dropped_count(srv: &TestServer, item: &str) -> i32 {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item == want => Some(stack.count),
            _ => None,
        })
        .sum()
}

/// `n` `ServerboundAttackPacket`s for one target in ONE server tick. `TestServer::tick` waits
/// until every queued client packet is on the server before it runs, so all of them dispatch in
/// the same Phase-1 pump — before the dead-entity sweep can take the target out of the store.
fn attack_burst(srv: &mut TestServer, c: &mut FakeClient, eid: i32, n: usize) {
    for _ in 0..n {
        c.attack_queued(eid);
    }
    c.sync(srv, 1);
}

// ---------------------------------------------------------------------------
// BMC-21 — chest vehicles and their contents
// ---------------------------------------------------------------------------

/// Attacker position for the container tests: 5 blocks from the vehicle at z=0.5. Vehicle
/// contents spill with pickup delay 0 (`Containers.dropItemStack` builds a bare `ItemEntity`),
/// so a bot standing next to the vehicle can pick up part of the spill, and which part depends
/// on the random spill positions. Out of pickup reach, the 64 diamonds stay on the ground.
fn boot_container() -> (TestServer, FakeClient) {
    boot_at(1.5, 5.0)
}

/// The audit's live repro: an `oak_chest_boat` holding 64 diamonds, ten `Attack` packets in one
/// burst. Vanilla destroys the boat on the first packet; packets 2..10 find no target. Exactly
/// one boat item and one 64-diamond spill.
#[test]
fn attack_burst_on_a_chest_boat_destroys_it_once() {
    let (mut srv, mut c) = boot_container();
    summon(
        &mut srv,
        "summon minecraft:oak_chest_boat 1.5 201.0 0.5 {Items:[{Slot:0b,id:\"minecraft:diamond\",count:64}]}",
    );
    srv.tick_n(1);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Boat(_)));
    assert_eq!(dropped_count(&srv, "minecraft:diamond"), 0, "the diamonds start inside the boat");
    assert_eq!(dropped_count(&srv, "minecraft:oak_chest_boat"), 0, "no boat item before the burst");

    attack_burst(&mut srv, &mut c, eid, 10);

    assert!(is_gone(&srv, eid), "the first packet destroys the chest boat");
    assert_eq!(dropped_count(&srv, "minecraft:oak_chest_boat"), 1, "ten packets drop ONE boat item");
    assert_eq!(dropped_count(&srv, "minecraft:diamond"), 64, "the container spills once, not ten times");
}

/// A `chest_minecart`: same burst, same single spill (`AbstractMinecartContainer.destroy`
///  → `chestVehicleDestroyed` `ContainerEntity`).
#[test]
fn attack_burst_on_a_chest_minecart_destroys_it_once() {
    let (mut srv, mut c) = boot_container();
    summon(
        &mut srv,
        "summon minecraft:chest_minecart 1.5 201.0 0.5 {Items:[{Slot:0b,id:\"minecraft:diamond\",count:64}]}",
    );
    srv.tick_n(1);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Minecart(_)));
    assert_eq!(dropped_count(&srv, "minecraft:diamond"), 0, "the diamonds start inside the cart");

    attack_burst(&mut srv, &mut c, eid, 10);

    assert!(is_gone(&srv, eid), "the first packet destroys the chest minecart");
    assert_eq!(dropped_count(&srv, "minecraft:chest_minecart"), 1, "ten packets drop ONE cart item");
    assert_eq!(dropped_count(&srv, "minecraft:diamond"), 64, "the container spills once");
}

/// A `hopper_minecart` is a container too (`HopperMinecart` is an `AbstractMinecartContainer`).
#[test]
fn attack_burst_on_a_hopper_minecart_destroys_it_once() {
    let (mut srv, mut c) = boot_container();
    summon(
        &mut srv,
        "summon minecraft:hopper_minecart 1.5 201.0 0.5 {Items:[{Slot:0b,id:\"minecraft:diamond\",count:64}]}",
    );
    srv.tick_n(1);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Minecart(_)));

    attack_burst(&mut srv, &mut c, eid, 10);

    assert!(is_gone(&srv, eid), "the first packet destroys the hopper minecart");
    assert_eq!(dropped_count(&srv, "minecraft:hopper_minecart"), 1, "one hopper-minecart item");
    assert_eq!(dropped_count(&srv, "minecraft:diamond"), 64, "the hopper spills once");
}

/// Every remaining cart variant an `Attack` packet can reach: one burst, one drop each
/// (`VehicleEntity.hurtServer` → `destroy`). `MinecartSpawner` and
/// `MinecartCommandBlock` inherit `AbstractMinecart.getDropItem` (`minecraft:minecart`).
#[test]
fn attack_burst_destroys_each_remaining_cart_variant_once() {
    for (summon_id, drop_item) in [
        ("minecraft:minecart", "minecraft:minecart"),
        ("minecraft:furnace_minecart", "minecraft:furnace_minecart"),
        ("minecraft:tnt_minecart", "minecraft:tnt_minecart"),
        ("minecraft:spawner_minecart", "minecraft:minecart"),
        ("minecraft:command_block_minecart", "minecraft:minecart"),
    ] {
        let (mut srv, mut c) = boot();
        summon(&mut srv, &format!("summon {summon_id} 1.5 201.0 0.5 {{}}"));
        srv.tick_n(1);
        let eid = find_eid(&srv, |d| matches!(d, EntData::Minecart(_) | EntData::MinecartTnt { .. }));

        attack_burst(&mut srv, &mut c, eid, 10);

        assert!(is_gone(&srv, eid), "{summon_id}: the first packet destroys the cart");
        assert_eq!(
            dropped_count(&srv, drop_item),
            1,
            "{summon_id}: ten packets drop ONE {drop_item}"
        );
    }
}

/// `MinecartTNT.destroy` (`MinecartTNT`): a hit on a cart still
/// moving at `getDeltaMovement().horizontalDistanceSqr() >= 0.009999999776482582`
///  primes the fuse instead of `VehicleEntity.destroy`'s drop.
#[test]
fn melee_on_a_rolling_tnt_minecart_primes_it() {
    let (mut srv, mut c) = boot();
    summon(&mut srv, "summon minecraft:tnt_minecart 1.5 201.0 0.5 {}");
    srv.tick_n(1);
    let eid = find_eid(&srv, |d| matches!(d, EntData::MinecartTnt { .. }));
    // `horizontalDistanceSqr` = 0.04, past the 0.009999999776482582 threshold.
    srv.server.entity_of_mut(eid).expect("cart").vel = Vec3::new(0.2, 0.0, 0.0);
    c.clear_journal();
    attack_burst(&mut srv, &mut c, eid, 10);

    assert!(!is_gone(&srv, eid), "a primed cart is not destroyed");
    assert_eq!(
        dropped_count(&srv, "minecraft:tnt_minecart"),
        0,
        "a rolling cart drops no tnt_minecart item"
    );
    let fuse = match &srv.server.entity_of(eid).expect("cart").data {
        EntData::MinecartTnt { fuse, .. } => *fuse,
        _ => panic!("not a TNT cart"),
    };
    assert!(fuse >= 0, "the fuse is running: {fuse}");
    assert!(
        c.all::<wp::EntityEvent>()
            .iter()
            .any(|e| e.entity_id == eid && e.event_id == 70),
        "prime event 70 reaches the client"
    );
}

/// The stationary, non-igniting hit keeps `VehicleEntity.destroy`'s drop
/// (`MinecartTNT` → `getDropItem`): one cart item.
#[test]
fn melee_on_a_stationary_tnt_minecart_drops_it() {
    let (mut srv, mut c) = boot();
    summon(&mut srv, "summon minecraft:tnt_minecart 1.5 201.0 0.5 {}");
    srv.tick_n(2);
    let eid = find_eid(&srv, |d| matches!(d, EntData::MinecartTnt { .. }));
    attack_burst(&mut srv, &mut c, eid, 10);

    assert!(is_gone(&srv, eid), "a stationary hit destroys the cart");
    assert_eq!(
        dropped_count(&srv, "minecraft:tnt_minecart"),
        1,
        "one tnt_minecart item"
    );
}

/// The destroy paths themselves (`destroy_boat` / `destroy_minecart` are public and called from
/// fire, lava, cactus and explosion damage as well as from the melee path): a second call for an
/// already-destroyed vehicle drops nothing, and `Containers.dropContents`' in-place
/// `split` (`Containers`) leaves the port's item vector empty.
#[test]
fn destroying_a_chest_boat_or_cart_twice_drops_once() {
    let (mut srv, _c) = boot_container();
    summon(
        &mut srv,
        "summon minecraft:oak_chest_boat 1.5 201.0 0.5 {Items:[{Slot:0b,id:\"minecraft:diamond\",count:64}]}",
    );
    summon(
        &mut srv,
        "summon minecraft:chest_minecart 4.5 201.0 0.5 {Items:[{Slot:0b,id:\"minecraft:emerald\",count:32}]}",
    );
    srv.tick_n(1);
    let boat_eid = find_eid(&srv, |d| matches!(d, EntData::Boat(_)));
    let cart_eid = find_eid(&srv, |d| matches!(d, EntData::Minecart(_)));

    boat::destroy_boat(&mut srv.server, boat_eid, true);
    boat::destroy_boat(&mut srv.server, boat_eid, true);
    minecart::destroy_minecart(&mut srv.server, cart_eid);
    minecart::destroy_minecart(&mut srv.server, cart_eid);
    srv.tick_n(1);

    assert_eq!(dropped_count(&srv, "minecraft:oak_chest_boat"), 1, "one boat item for two destroys");
    assert_eq!(dropped_count(&srv, "minecraft:diamond"), 64, "the boat's contents spill once");
    assert_eq!(dropped_count(&srv, "minecraft:chest_minecart"), 1, "one cart item for two destroys");
    assert_eq!(dropped_count(&srv, "minecraft:emerald"), 32, "the cart's contents spill once");
}

// ---------------------------------------------------------------------------
// BMC-34 — item frames
// ---------------------------------------------------------------------------

/// An empty frame: the first packet kills it and drops the frame item, packets 2..10 find a
/// discarded frame (`BlockAttachedEntity.hurtServer` kills and drops only
/// `if (!this.isRemoved())`).
#[test]
fn attack_burst_on_an_empty_item_frame_drops_one_frame_item() {
    let (mut srv, mut c) = boot_at(3.5, 3.0);
    summon(&mut srv, "summon minecraft:item_frame 3.5 201.5 5.5 {Facing:4b}");
    srv.tick_n(1);
    let eid = find_eid(&srv, |d| matches!(d, EntData::ItemFrame { .. }));

    attack_burst(&mut srv, &mut c, eid, 10);

    assert!(is_gone(&srv, eid), "the first packet breaks the empty frame");
    assert_eq!(dropped_count(&srv, "minecraft:item_frame"), 1, "ten packets drop ONE frame item");
}

/// A filled frame: the first packet drops the framed item and keeps the frame (`ItemFrame.hurtServer`
///  `shouldDamageDropItem` branch), the second breaks and drops the frame, and the rest
/// find it discarded.
#[test]
fn attack_burst_on_a_filled_item_frame_drops_item_and_frame_once() {
    let (mut srv, mut c) = boot_at(3.5, 3.0);
    summon(
        &mut srv,
        "summon minecraft:item_frame 3.5 201.5 5.5 {Facing:4b,Item:{id:\"minecraft:diamond\",count:1}}",
    );
    srv.tick_n(1);
    let eid = find_eid(&srv, |d| matches!(d, EntData::ItemFrame { .. }));

    attack_burst(&mut srv, &mut c, eid, 10);

    assert!(is_gone(&srv, eid), "the second packet breaks the emptied frame");
    assert_eq!(dropped_count(&srv, "minecraft:diamond"), 1, "the framed item drops once");
    assert_eq!(dropped_count(&srv, "minecraft:item_frame"), 1, "the frame item drops once");
}

// ---------------------------------------------------------------------------
// The dispatch gate itself
// ---------------------------------------------------------------------------

/// The dispatch-level gate alone: an arrow takes no `isRemoved` guard of its own, so every packet
/// that reaches `combat::attack_core` after the first discards it broadcasts another
/// `ENTITY_EVENT` 3 (the poof). Vanilla's second packet resolves no target, so the viewer sees
/// exactly one.
#[test]
fn attack_burst_on_an_arrow_sends_one_death_event() {
    let (mut srv, mut c) = boot();
    summon(&mut srv, "summon minecraft:arrow 1.5 201.5 0.5 {Pickup:0b}");
    srv.tick_n(2);
    let eid = find_eid(&srv, |d| matches!(d, EntData::Arrow { .. }));
    c.clear_journal();

    attack_burst(&mut srv, &mut c, eid, 10);

    let deaths = c
        .all::<wp::EntityEvent>()
        .into_iter()
        .filter(|e| e.entity_id == eid && e.event_id == 3)
        .count();
    assert_eq!(deaths, 1, "ten packets, one discard: {deaths} death events");
    assert!(is_gone(&srv, eid), "the first packet kills the arrow");
}
