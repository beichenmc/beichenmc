//! Active item-use state (`LivingEntity`, `ServerGamePacketListenerImpl`,
//! `ServerPlayer`):
//! - a second use press while the use runs keeps it: `startUsingItem` returns
//!   early on `!isUsingItem()` (`LivingEntity`);
//! - the use ends once its hand no longer holds the same item
//!   (`updatingUsingItem`, `LivingEntity`);
//! - a held-slot change ends a main-hand use (`handleSetCarriedItem`,
//!   `ServerGamePacketListenerImpl`), the off-hand swap ends any
//!   use (`handleSwapItemWithOffhand`), death ends it
//!   (`LivingEntity.die`, `LivingEntity`) and entering spectator ends
//!   it (`ServerPlayer.setGameMode`, `ServerPlayer`);
//! - the start flushes the used stack to the trackers only
//!   (`LivingEntity`), never to the user itself.

use beichen_server::gameplay::health;
use beichen_server::player::GAMEMODE_SPECTATOR;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::{EquipmentSlot, Slot};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "UseGuardBot";
const W: &str = "UseGuardWatch";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    let w = FakeClient::connect(&mut srv, W);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tp(W, 0.5, 201.0, 2.5);
    (srv, c, w)
}

/// A shield in the off hand (flat slot 45), ready to use.
fn shield_in_offhand(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "shield", 1);
    c.sync(srv, 4);
    c.to_offhand(srv, "shield");
    c.sync(srv, 2);
}

#[test]
fn second_press_keeps_the_running_use() {
    let (mut srv, mut c, _w) = boot();
    shield_in_offhand(&mut srv, &mut c);
    c.use_item(&mut srv, 1);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).use_item_stack.is_some(), "the shield use started");
    // Far below the shield's 72000-tick duration: a restart would push it back up.
    srv.player_mut(N).use_item_remaining = 1000;
    c.use_item(&mut srv, 1);
    c.sync(&mut srv, 2);
    let remaining = srv.player(N).use_item_remaining;
    assert!(
        remaining > 0 && remaining <= 1000,
        "a second press must not restart the use (remaining {remaining})"
    );
}

#[test]
fn offhand_use_ends_when_its_stack_is_gone() {
    let (mut srv, mut c, _w) = boot();
    shield_in_offhand(&mut srv, &mut c);
    c.use_item(&mut srv, 1);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).use_item_stack.is_some(), "the shield use started");
    srv.player_mut(N).inventory.slots[45] = Slot(None);
    srv.tick_n(2);
    assert!(
        srv.player(N).use_item_stack.is_none(),
        "the off-hand stack is gone, so the use ends (updatingUsingItem)"
    );
}

#[test]
fn held_slot_change_ends_a_main_hand_use() {
    let (mut srv, mut c, _w) = boot();
    srv.give(N, "shield", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "shield");
    c.sync(&mut srv, 2);
    let sel = srv.player(N).inventory.selected as usize;
    // Copy the shield into the next hotbar slot so the held item still matches
    // after the change: only the selection change may end the use.
    let copy = srv.player(N).inventory.slots[36 + sel].0.clone();
    let other = (sel + 1) % 9;
    srv.player_mut(N).inventory.slots[36 + other] = Slot(copy);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).use_item_stack.is_some(), "the main-hand shield use started");
    c.set_held(&mut srv, other as i16);
    c.sync_settled(&mut srv, 2);
    assert!(
        srv.player(N).use_item_stack.is_none(),
        "a held-slot change stops a main-hand use (handleSetCarriedItem)"
    );
}

#[test]
fn offhand_swap_ends_a_main_hand_use() {
    let (mut srv, mut c, _w) = boot();
    srv.give(N, "shield", 1);
    c.sync(&mut srv, 4);
    c.to_offhand(&mut srv, "shield");
    c.sync(&mut srv, 2);
    srv.give(N, "shield", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "shield");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).use_item_stack.is_some(), "the main-hand shield use started");
    c.swap_offhand(&mut srv);
    c.sync(&mut srv, 2);
    assert!(
        srv.player(N).use_item_stack.is_none(),
        "the off-hand swap stops any active use (handleSwapItemWithOffhand)"
    );
}

#[test]
fn entering_spectator_ends_an_offhand_use() {
    let (mut srv, mut c, _w) = boot();
    let eid = srv.eid(N);
    shield_in_offhand(&mut srv, &mut c);
    c.use_item(&mut srv, 1);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).use_item_stack.is_some(), "the shield use started");
    srv.server.set_gamemode(eid, GAMEMODE_SPECTATOR);
    c.sync(&mut srv, 2);
    assert!(
        srv.player(N).use_item_stack.is_none(),
        "entering spectator stops the use (ServerPlayer.setGameMode)"
    );
}

#[test]
fn death_ends_an_offhand_use() {
    let (mut srv, mut c, _w) = boot();
    let eid = srv.eid(N);
    shield_in_offhand(&mut srv, &mut c);
    c.use_item(&mut srv, 1);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).use_item_stack.is_some(), "the shield use started");
    health::kill_player(&mut srv.server, eid);
    srv.tick_n(1);
    assert!(
        srv.player(N).use_item_stack.is_none(),
        "death stops the use (LivingEntity.die)"
    );
}

#[test]
fn use_start_flushes_the_stack_to_trackers_only() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    shield_in_offhand(&mut srv, &mut c);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 1);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    let flushes: Vec<wp::SetEquipment> = w
        .all::<wp::SetEquipment>()
        .into_iter()
        .filter(|e| e.entity == eid)
        .collect();
    // `startUsingItem` sends one equipment entry to the trackers (`LivingEntity`).
    assert_eq!(flushes.len(), 1, "the watcher receives exactly the use-start flush");
    let start = &flushes[0];
    assert_eq!(start.slots.len(), 1, "the start flush carries one equipment entry");
    assert!(matches!(start.slots[0].slot, EquipmentSlot::OffHand), "the entry is the off-hand");
    assert!(start.slots[0].stack.0.is_some(), "the entry is the shield being used");
    assert!(
        c.all::<wp::SetEquipment>().iter().all(|e| e.entity != eid),
        "the user itself gets no equipment flush (LivingEntity)"
    );
}
