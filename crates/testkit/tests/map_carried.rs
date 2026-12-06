//! `MapItemSavedData.tickCarriedBy` (`MapItemSavedData`)
//! through a real held map: `MapItem.inventoryTick` runs it for every map a player holds
//! (`MapItem`), so a holder joins the map's viewers and gets its player marker on
//! the first tick, while the map keeps the viewer after the holder moves on.
//!
//! Timing: the holder is ticked with `tick_n` and the assertions read the server state
//! directly (`maps::data`), not packets, so they do not depend on client-side timing.

use beichen_server::gameplay::maps;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::DataComponent;

const N: &str = "Carrier";

/// The id of the filled map in the selected hotbar slot, if any.
fn held_map_id(srv: &TestServer, name: &str) -> Option<i32> {
    let slot = srv.player(name).inventory.selected_item();
    match slot.0.as_ref()?.patch.get_named("map_id")? {
        DataComponent::MapId(id) => Some(*id),
        _ => None,
    }
}

/// Hands `name` one filled map in the main hand (`EmptyMapItem`).
fn hold_filled_map(srv: &mut TestServer, c: &mut FakeClient, name: &str) -> i32 {
    srv.give(name, "map", 1);
    c.hold(srv, "map");
    c.sync(srv, 2);
    c.use_item(srv, 0);
    c.sync(srv, 2);
    held_map_id(srv, name).expect("the main hand holds a filled map")
}

#[test]
fn holder_joins_the_map_viewers_and_gets_its_marker() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The map is centred on the holder; pin its chunks so the test does not race unloading.
    srv.cmd("forceload add -64 -64 63 63");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 2.5, 201.0, -2.5);

    let id = hold_filled_map(&mut srv, &mut c, N);
    let eid = srv.player(N).eid;
    // One tick is enough: `inventory_tick` runs `tick_carried_by` before the sampler.
    srv.tick_n(2);

    let data = maps::data(&mut srv.server, id).expect("the held map has saved data");
    assert_eq!(data.carried_by_len(), 1, "the holder is the map's only viewer");
    let (viewer, name) = data.carried_by_at(0).expect("one viewer");
    assert_eq!(viewer, eid, "the viewer is the holder's entity");
    assert_eq!(&*name, N, "the viewer carries the holder's name");
    assert!(data.has_decoration(N), "the holder's player marker is on the map (tickCarriedBy)");
}
