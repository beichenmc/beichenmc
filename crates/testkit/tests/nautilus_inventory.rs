//! Nautilus sneak-open inventory (`AbstractNautilus`):
//! - `mobInteract`: a tame nautilus answers a sneaking right-click with
//!   `openCustomInventoryScreen` and SUCCESS, instead of riding;
//! - `openCustomInventoryScreen`: it opens only when no rider sits on it, or the
//!   player is the rider (`!isVehicle() || hasPassenger(player)`);
//! - `ServerPlayer.openNautilusInventory`: the mount-screen packet (container id, the nautilus's
//!   column count of 0, the nautilus's entity id) and the saddle/armor menu, with no storage.
//! - `ServerGamePacketListenerImpl` OPEN_INVENTORY: a rider's inventory key opens it too.

use beichen_menu::MenuKind;
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "NautInv";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn nautilus_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:nautilus" && !e.removed)
        .map(|e| e.eid)
        .expect("a nautilus")
}

/// A saddled nautilus, tamed by the player when `tame` (`NoAI` keeps it still).
fn saddled_nautilus(srv: &mut TestServer, c: &mut FakeClient, tame: bool) -> i32 {
    srv.cmd("summon minecraft:nautilus 4.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}");
    c.sync(srv, 2);
    let eid = nautilus_eid(srv);
    let uuid = srv.player(N).identity.uuid;
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("nautilus").data {
        if let MobVariant::Nautilus { tame: t, owner, .. } = &mut m.variant {
            *t = tame;
            *owner = tame.then_some(uuid);
        }
    }
    eid
}

/// The open mount menu's entity, if the server holds one for the player.
fn open_mount_entity(srv: &TestServer) -> Option<i32> {
    match srv.player(N).open_menu.as_ref().map(|m| &m.kind) {
        Some(MenuKind::MountInventory { entity, .. }) => Some(*entity),
        _ => None,
    }
}

/// A tame nautilus takes a sneaking right-click as the inventory key: the client gets the
/// mount-screen packet (no storage, so 0 columns) and the server holds the saddle/armor menu.
#[test]
fn a_sneaking_right_click_opens_a_tame_nautilus_inventory() {
    let (mut srv, mut c) = boot();
    let eid = saddled_nautilus(&mut srv, &mut c, true);
    c.input(&mut srv, false, true);
    c.interact_entity_sneak(&mut srv, eid, 0);
    let (cid, columns, entity) = c.mount_open.expect("a mount-screen packet arrives");
    assert_ne!(cid, 0, "the mount menu gets a container id");
    assert_eq!(columns, 0, "AbstractNautilus.getInventoryColumns is 0");
    assert_eq!(entity, eid, "the packet names the nautilus");
    assert_eq!(open_mount_entity(&srv), Some(eid), "the server holds the nautilus menu");
    assert_eq!(srv.player(N).vehicle, None, "a sneaking click opens the menu, it does not ride");
}

/// Without sneaking the same click mounts the tame nautilus (`doPlayerRide`), and
/// no inventory opens.
#[test]
fn a_plain_right_click_rides_the_nautilus_and_opens_nothing() {
    let (mut srv, mut c) = boot();
    let eid = saddled_nautilus(&mut srv, &mut c, true);
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(srv.player(N).vehicle, Some(eid), "the tame saddled nautilus takes the rider");
    assert!(c.mount_open.is_none(), "no inventory opens for a plain click");
    assert!(open_mount_entity(&srv).is_none());
}

/// An untamed nautilus does not open its inventory (`isTame() && isSecondaryUseActive()`).
#[test]
fn an_untamed_nautilus_does_not_open_on_a_sneaking_click() {
    let (mut srv, mut c) = boot();
    let eid = saddled_nautilus(&mut srv, &mut c, false);
    c.input(&mut srv, false, true);
    c.interact_entity_sneak(&mut srv, eid, 0);
    assert!(c.mount_open.is_none(), "an untamed nautilus has no inventory screen");
    assert!(open_mount_entity(&srv).is_none());
}

/// A rider's OPEN_INVENTORY command opens the rided nautilus's menu
/// (`ServerGamePacketListenerImpl`, `openCustomInventoryScreen` with the rider).
#[test]
fn a_rider_opens_the_nautilus_inventory_with_the_inventory_key() {
    let (mut srv, mut c) = boot();
    let eid = saddled_nautilus(&mut srv, &mut c, true);
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(srv.player(N).vehicle, Some(eid), "the player rides the nautilus");
    c.player_command(&mut srv, 5, 0);
    let (_, columns, entity) = c.mount_open.expect("the rider's inventory key opens the menu");
    assert_eq!(columns, 0);
    assert_eq!(entity, eid);
    assert_eq!(open_mount_entity(&srv), Some(eid));
}

/// Opening a mount menu while another is open closes that one first (`ServerPlayer.openNautilusInventory`,
/// `ServerPlayer`: `if (containerMenu != inventoryMenu) closeContainer()`): the new menu gets a
/// new container id, not the old one kept.
#[test]
fn opening_again_closes_the_open_menu_and_opens_a_fresh_one() {
    let (mut srv, mut c) = boot();
    let eid = saddled_nautilus(&mut srv, &mut c, true);
    c.input(&mut srv, false, true);
    c.interact_entity_sneak(&mut srv, eid, 0);
    let (first, _, _) = c.mount_open.expect("the first open");
    c.interact_entity_sneak(&mut srv, eid, 0);
    let (second, _, entity) = c.mount_open.expect("the second open");
    assert_ne!(first, second, "the second open closes the first menu and gets a new container id");
    assert_eq!(entity, eid);
    assert_eq!(srv.player(N).open_menu.as_ref().map(|m| m.id), Some(second), "the server holds the new menu");
}
