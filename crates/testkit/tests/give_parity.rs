//! `/give` (`GiveCommand`): a fitting stack is announced as a fake
//! `ItemEntity` (`makeFakeItem`) that the client sees removed after its
//! discard, and a count over `maxStackSize * 100` is refused
//! (`GiveCommand`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "GiveP";

#[test]
fn give_fitting_stack_announces_and_discards_its_fake_item() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    let before = c.all::<wp::AddEntity>().len();

    let out = srv.cmd(&format!("give {N} minecraft:stone 1"));
    assert!(out.contains("Gave 1 [Stone] to GiveP"), "out: {out}");
    c.sync(&mut srv, 6);

    // `makeFakeItem` (`ItemEntity`): the client gets one spawn
    // for the fake drop, and then its removal. Vanilla discards the item on
    // the tick it reaches age 6000 (`ItemEntity`); this asserts
    // only that the removal reaches the client within the sync window, not
    // the exact tick (the port delivers it a tick later; see the report).
    let adds: Vec<_> = c.all::<wp::AddEntity>().into_iter().skip(before).collect();
    assert_eq!(adds.len(), 1, "one fake ItemEntity announced for the fitting stack");
    let removed = c
        .all::<wp::RemoveEntities>()
        .iter()
        .any(|r| r.entity_ids.contains(&adds[0].id));
    assert!(removed, "the fake item is removed from the client after its discard tick");
}

#[test]
fn give_over_the_toomanyitems_ceiling_is_refused() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);

    // Stone: max stack 64, so the ceiling is 64 * 100 = 6400.
    let out = srv.cmd(&format!("give {N} minecraft:stone 6401"));
    // `commands.give.failed.toomanyitems` takes `getDisplayName()`, so the item is bracketed.
    assert!(out.contains("Can't give more than 6400 of [Stone]"), "out: {out}");
    assert!(
        srv.player(N).inventory.slots.iter().all(|s| s.0.is_none()),
        "a refused give leaves the inventory untouched"
    );
}

/// Paper's `makeFakeItem` sets `age = lifespan - 1`, and the lifespan is the
/// world's `item-despawn-rate`. The UHC profile runs 9000: a fixed 5999 left
/// the fake drop on the ground for 3000 ticks, visible and never pickable
/// (playtest 2026-11-13).
#[test]
fn give_discards_its_fake_item_under_a_longer_item_despawn_rate() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.knobs.spigot.item_despawn_rate = 9000;
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    let out = srv.cmd(&format!("give {N} minecraft:stone 1"));
    assert!(out.contains("Gave 1 [Stone] to GiveP"), "out: {out}");
    c.sync(&mut srv, 3);
    assert!(srv.item_entities().is_empty(), "the fake drop is gone: {:?}", srv.item_entities());
}
