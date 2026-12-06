//! An explorer map handed over by a trade reaches the holder's client with its colours and its
//! target marker (playtest 2026-11-14 row 10: villager explorer maps show a blank map and no
//! structure marker).
//!
//! `ExplorationMapFunction.run` (`ExplorationMapFunction`) makes the offered stack
//! carry `map_id` and the `+` target decoration in `map_decorations`; `MapItem.create` and
//! `renderBiomePreviewMap` fill the datum. This test builds that stack the same way (the
//! trade's search is a cold worldgen search, covered by `cartographer_levels`), gives it to the
//! player's main hand, and checks what the client receives: the marker in the decoration list
//! (`MapItemSavedData.getUpdatePacket`, `MapItemSavedData`) and a colour patch.

use beichen_server::gameplay::maps::{self, decoration};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, MapDecorationEntry, Slot};
use mc_protocol::packets::map_item::MapItemData;

const N: &str = "Explorer";
/// The structure the map points at: the `abandoned_camp` target.
const TARGET: (i32, i32) = (96, 64);

#[test]
fn trade_explorer_map_reaches_the_holder_with_marker_and_colours() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.barrier(&mut srv);

    // `MapItem.create(level, x, z, zoom, true, true)` at the structure (`ExplorationMapFunction`).
    let id = maps::create(&mut srv.server, beichen_server::level::LevelId::OVERWORLD, TARGET.0 as f64, TARGET.1 as f64, 2, true, true);
    // `addTargetDecoration` (`MapItemSavedData`): the item's own `+` icon.
    let mut patch = DataComponentPatch::default();
    patch.set_named("map_id", DataComponent::MapId(id));
    let type_id = decoration::registry_id(&decoration::ABANDONED_CAMP);
    let entry = MapDecorationEntry { type_id, x: TARGET.0 as f64, z: TARGET.1 as f64, rotation: 180.0 };
    patch.set_named("map_decorations", DataComponent::MapDecorations(vec![("+".to_string(), entry)]));
    let item = Item::from_name("minecraft:filled_map").expect("filled_map");
    let flat = srv.player(N).inventory.selected_flat();
    srv.player_mut(N).inventory.slots[flat] = Slot(Some(ItemStack { item, count: 1, patch }));
    c.barrier(&mut srv);
    srv.tick_n(4);
    c.barrier(&mut srv);

    let packets: Vec<MapItemData> = c.all::<MapItemData>().into_iter().filter(|p| p.map_id == id).collect();
    assert!(!packets.is_empty(), "the holder receives the map's data packet");
    let marker = packets
        .iter()
        .filter_map(|p| p.decorations.as_ref())
        .flatten()
        .any(|d| d.type_id == type_id);
    assert!(marker, "the structure marker reaches the client in the decoration list");
    assert!(
        packets.iter().any(|p| p.color_patch.is_some()),
        "the colour patch reaches the client (the map is not blank)"
    );
}
