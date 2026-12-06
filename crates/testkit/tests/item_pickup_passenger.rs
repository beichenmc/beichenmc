//! `ItemEntity.playerTouch` (`ItemEntity`) for a player who carries an entity passenger: a dropped item
//! with no pickup delay over the player's feet is taken (`TakeItemEntity` to the player, the item removed),
//! exactly as it is for a player with nothing mounted.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "ItemPk";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Drop a stone at the player's feet with no pickup delay, tick, and return the `TakeItemEntity` packets sent to
/// the client plus whether a stone item entity is still alive.
fn drop_stone_at_feet(srv: &mut TestServer, c: &mut FakeClient) -> (Vec<wp::TakeItemEntity>, bool) {
    c.clear_journal();
    srv.cmd("summon minecraft:item 0.5 201.0 0.5 {Item:{id:\"minecraft:stone\",count:1},PickupDelay:0s}");
    srv.tick_n(4);
    c.sync(srv, 4);
    let takes = c.all::<wp::TakeItemEntity>();
    let alive = srv.server.overworld().entities.iter().any(|e| {
        !e.removed && matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:stone")
    });
    (takes, alive)
}

#[test]
fn a_player_takes_a_dropped_item_at_their_feet() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    let (takes, alive) = drop_stone_at_feet(&mut srv, &mut c);
    assert!(takes.iter().any(|t| t.player_id == pid), "the player takes the item (TakeItemEntity to them)");
    assert!(!alive, "the taken item entity is removed");
}

#[test]
fn a_player_carrying_a_mob_passenger_still_takes_a_dropped_item_at_their_feet() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    // Mob hat passenger link: the rider's `vehicle` and the player's
    // `passengers` both name each other.
    let rider = srv.summon_eid("minecraft:zombie", 0.5, 203.0, 0.5, "{NoAI:1b}");
    if let Some(e) = srv.server.entity_of_mut(rider) {
        e.vehicle = Some(pid);
    }
    srv.player_mut(N).passengers.push(rider);
    srv.tick_n(2);

    let (takes, alive) = drop_stone_at_feet(&mut srv, &mut c);
    assert!(takes.iter().any(|t| t.player_id == pid), "a player with a passenger still takes the item");
    assert!(!alive, "the taken item entity is removed while a passenger rides the player");
}
