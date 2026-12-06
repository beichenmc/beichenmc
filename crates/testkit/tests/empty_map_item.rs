//! `EmptyMapItem` (`EmptyMapItem`) — one use turns an empty
//! map into a fresh `minecraft:filled_map` carrying a new `map_id`
//! (`MapItem.create` `MapItem`: centered on the player's
//! block XZ, `scale = 0`, `trackPosition = true`,
//! `unlimitedTracking = false`) and consumes one; the emptied hand is
//! transformed into the map (`heldItemTransformedTo`), otherwise the map
//! goes to the inventory / drops. Map ids come from the persisted
//! `MapIndex` (`MapIndex`). `MapItem` rendering (colors,
//! decorations, updates) is B5 S03.

use beichen_server::gameplay::maps::MapStore;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::DataComponent;

const N: &str = "MapBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 2.5, 201.0, -2.5);
    (srv, c)
}

/// `(slot, map_id)` of every `minecraft:filled_map` in the inventory.
fn map_stacks(srv: &TestServer) -> Vec<(usize, i32)> {
    srv.player(N)
        .inventory
        .slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let s = s.0.as_ref()?;
            if s.item.name() != "minecraft:filled_map" {
                return None;
            }
            match s.patch.get_named("map_id") {
                Some(DataComponent::MapId(id)) => Some((i, *id)),
                _ => None,
            }
        })
        .collect()
}

#[test]
fn empty_map_use_creates_fresh_filled_maps_with_sequential_ids() {
    let (mut srv, mut c) = boot();
    srv.give(N, "map", 2);
    c.hold(&mut srv, "map");
    c.sync(&mut srv, 2);
    assert_eq!(srv.count_item(N, "map"), 2);
    let dir = srv.server.overworld().world.dir.clone();
    let (px, pz) = {
        let p = srv.player(N);
        (p.pos.x.floor() as i32, p.pos.z.floor() as i32)
    };

    // Use 1: one empty map consumed; a second empty map still fills the
    // hand, so the filled map is added to the inventory
    // (`EmptyMapItem`).
    c.use_item(&mut srv, 0);
    assert_eq!(srv.count_item(N, "map"), 1, "one empty map consumed");
    let maps = map_stacks(&srv);
    assert_eq!(maps.len(), 1, "one filled map handed over: {maps:?}");
    assert_eq!(maps[0].1, 0, "the first map id is 0");

    // `MapItem.create(serverLevel, getBlockX, getBlockZ, (byte)0, true,
    // false)` (`MapItem`).
    let d = beichen_server::gameplay::maps::data(&mut srv.server, 0).expect("map 0 data");
    // `createFresh` snaps the origin to the `128 << scale` grid cell's centre
    // (`MapItemSavedData`): for scale 0 that is `floor((x+64)/128)*128 + 0`.
    let snapped = |v: i32| ((v as f64 + 64.0) / 128.0).floor() as i32 * 128;
    assert_eq!((d.x_center, d.z_center), (snapped(px), snapped(pz)), "centre snapped to the 128 grid");
    assert_eq!(d.scale, 0);
    assert!(d.tracking_position, "trackPosition=true");
    assert!(!d.unlimited_tracking && !d.locked);

    // Use 2: the emptied hand is transformed into the map
    // (`SUCCESS.heldItemTransformedTo`, `EmptyMapItem`).
    c.use_item(&mut srv, 0);
    assert_eq!(srv.count_item(N, "map"), 0, "the hand's empty map consumed");
    let maps = map_stacks(&srv);
    assert_eq!(maps.len(), 2, "two filled maps now: {maps:?}");
    assert!(maps.iter().any(|(_, id)| *id == 1), "second map id is 1: {maps:?}");

    // `MapIndex` persists under `data/minecraft/maps/` (`MapIndex
    //  Java`): a fresh store over the same world dir keeps
    // counting ids and reloads map data.
    // Vanilla writes saved data on the save path (`SavedDataStorage.save`), not at
    // creation: flush it the way autosave/shutdown does before reloading from disk.
    beichen_server::gameplay::maps::save_dirty(&mut srv.server);
    // The save is queued on the fs-writer: drain it before reading the files back.
    beichen_world::fswriter::drain();
    let mut store = MapStore::default();
    assert_eq!(
        store.data(&dir, 0).map(|d| (d.x_center, d.z_center)),
        Some((snapped(px), snapped(pz))),
        "map 0 reloads from disk"
    );
    assert_eq!(
        store.create_fresh(&dir, 0.0, 0.0, 0, true, false, "minecraft:overworld"),
        2,
        "the id counter survives a reload"
    );
}
