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

use beichen_server::gameplay::maps::{self, decoration, explorer::TraderExplorer};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_loot::{ExplorationMap, ExplorerMaps as _};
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

#[test]
fn buried_treasure_and_monument_maps_reach_holder_with_markers_and_colours() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.barrier(&mut srv);

    for (item_name, deco) in [
        ("minecraft:buried_treasure_map", &decoration::RED_X),
        ("minecraft:ocean_monument_map", &decoration::OCEAN_MONUMENT),
    ] {
        let id = maps::create(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            TARGET.0 as f64,
            TARGET.1 as f64,
            1,
            true,
            true,
        );
        let mut patch = DataComponentPatch::default();
        patch.set_named("map_id", DataComponent::MapId(id));
        let type_id = decoration::registry_id(deco);
        let entry = MapDecorationEntry { type_id, x: TARGET.0 as f64, z: TARGET.1 as f64, rotation: 180.0 };
        patch.set_named("map_decorations", DataComponent::MapDecorations(vec![("+".to_string(), entry)]));
        let item = Item::from_name(item_name).expect(item_name);
        let flat = srv.player(N).inventory.selected_flat();
        srv.player_mut(N).inventory.slots[flat] = Slot(Some(ItemStack { item, count: 1, patch }));
        c.barrier(&mut srv);
        srv.tick_n(4);
        c.barrier(&mut srv);

        let packets: Vec<MapItemData> =
            c.all::<MapItemData>().into_iter().filter(|p| p.map_id == id).collect();
        assert!(!packets.is_empty(), "{item_name}: holder must receive MapItemData");
        let marker = packets
            .iter()
            .filter_map(|p| p.decorations.as_ref())
            .flatten()
            .any(|d| d.type_id == type_id);
        assert!(marker, "{item_name}: target decoration must reach the client");
        assert!(
            packets.iter().any(|p| p.color_patch.is_some()),
            "{item_name}: colour patch must reach the client"
        );
    }
}

#[test]
fn buried_treasure_map_renders_water_outline_over_unloaded_chunks() {
    let mut srv = TestServer::with_profile("survival").expect("boot survival");
    let mut c = FakeClient::connect(&mut srv, N);
    c.barrier(&mut srv);

    let spec = ExplorationMap {
        destination: "#minecraft:on_treasure_maps".to_string(),
        decoration: "minecraft:red_x".to_string(),
        zoom: 1,
        search_radius: 50,
        skip_existing: false,
    };
    let item = Item::from_name("minecraft:buried_treasure_map").expect("buried_treasure_map");
    let stack = {
        let mut explorer = TraderExplorer {
            server: &mut srv.server,
            level: beichen_server::level::LevelId::OVERWORLD,
            origin: [0.0, 64.0, 0.0],
            source: maps::explorer::ExplorerMapSource::LootTable,
        };
        explorer
            .explorer_map(&spec, item)
            .expect("survival overworld should locate a buried treasure within 50 chunks")
    };
    assert_eq!(stack.item.name(), "minecraft:buried_treasure_map");
    let map_id = match stack.patch.get(mc_data::components::MAP_ID) {
        Some(DataComponent::MapId(id)) => *id,
        other => panic!("expected MAP_ID on treasure map, got {other:?}"),
    };

    // Before the player ever travels near the buried treasure (unloaded chunks),
    // render_biome_preview must have populated orange water / brown shoreline pixels.
    let non_zero_pixels = maps::data(&mut srv.server, map_id)
        .expect("saved map data")
        .colors
        .iter()
        .filter(|&&c| c != 0)
        .count();
    assert!(
        non_zero_pixels > 0,
        "unloaded-chunk buried treasure map must have a water/shoreline biome preview, got 0 coloured pixels"
    );

    // Handing the returned `minecraft:buried_treasure_map` to a player must deliver
    // both the RED_X decoration and the biome preview colours to their client.
    let flat = srv.player(N).inventory.selected_flat();
    srv.player_mut(N).inventory.slots[flat] = Slot(Some(stack));
    c.barrier(&mut srv);
    srv.tick_n(4);
    c.barrier(&mut srv);

    let packets: Vec<MapItemData> =
        c.all::<MapItemData>().into_iter().filter(|p| p.map_id == map_id).collect();
    assert!(!packets.is_empty(), "holder must receive MapItemData for buried_treasure_map");
    let red_x_id = decoration::registry_id(&decoration::RED_X);
    let saw_red_x = packets
        .iter()
        .filter_map(|p| p.decorations.as_ref())
        .flatten()
        .any(|d| d.type_id == red_x_id);
    assert!(saw_red_x, "RED_X decoration must be delivered on buried_treasure_map");
    assert!(
        packets.iter().any(|p| p.color_patch.is_some()),
        "water-outline colour patch must be delivered on buried_treasure_map"
    );
}

/// C10 regression: opening a shipwreck treasure-map loot chest offloads
/// `findNearestMapStructure` + 128×128 biome preview off the tick thread,
/// returning a valid `buried_treasure_map` with `MAP_ID` immediately without
/// stalling the tick thread, then applying the completed biome preview colors
/// and `RED_X` target decoration on tick-thread drain and delivering them to
/// the player.
#[test]
fn shipwreck_loot_chest_explorer_map_generates_asynchronously_and_delivers() {
    use beichen_world::items_nbt;
    use mc_data::math::BlockPos;
    use mc_nbt::{Compound, Tag};

    let mut srv = TestServer::with_profile("survival").expect("boot survival");
    let mut c = FakeClient::connect(&mut srv, N);
    c.barrier(&mut srv);

    let chest_pos = BlockPos::new(0, 70, 0);
    srv.ensure_chunks(chest_pos, 1);
    srv.cmd("setblock 0 70 0 minecraft:chest");
    let mut be = Compound::new();
    be.insert("id", Tag::String("minecraft:chest".to_string()));
    be.insert("x", Tag::Int(chest_pos.x));
    be.insert("y", Tag::Int(chest_pos.y));
    be.insert("z", Tag::Int(chest_pos.z));
    be.insert(
        "LootTable",
        Tag::String("minecraft:chests/shipwreck_map".to_string()),
    );
    be.insert("LootTableSeed", Tag::Long(42));
    srv.server.overworld_mut().world.set_block_entity(chest_pos, be);

    let pid = srv.player(N).eid;
    let t0 = std::time::Instant::now();
    let unpacked = beichen_server::gameplay::chest_loot::unpack_loot_table(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        chest_pos,
        Some(pid),
    );
    let elapsed = t0.elapsed();
    assert!(unpacked, "shipwreck_map loot table must unpack");
    // Unpacking on the tick thread must NOT stall on structure locate + 16k biome noise samples.
    assert!(
        elapsed < std::time::Duration::from_millis(50),
        "async explorer map chest unpack took {:?}, expected non-blocking tick",
        elapsed
    );

    // Chest must immediately hold a buried_treasure_map carrying a valid MAP_ID.
    let be_after = srv
        .server
        .overworld()
        .world
        .block_entity(chest_pos)
        .expect("chest block entity")
        .clone();
    let slots = items_nbt::items_from_be(&be_after, 27);
    let map_stack = slots
        .iter()
        .find(|s| !s.is_empty() && s.item.name() == "minecraft:buried_treasure_map")
        .expect("shipwreck_map chest must contain a buried_treasure_map")
        .clone();
    let map_id = match map_stack.patch.get(mc_data::components::MAP_ID) {
        Some(DataComponent::MapId(id)) => *id,
        other => panic!("expected MAP_ID on async treasure map, got {other:?}"),
    };

    // Wait for the background worker to complete and drain onto MapItemSavedData.
    let drained = maps::explorer::wait_for_pending(
        &mut srv.server,
        std::time::Duration::from_secs(15),
    );
    assert!(drained >= 1, "expected async explorer map job to complete and drain");

    let saved = maps::data(&mut srv.server, map_id).expect("saved map data");
    let non_zero_pixels = saved.colors.iter().filter(|&&b| b != 0).count();
    assert!(
        non_zero_pixels > 0,
        "completed async explorer map must populate biome preview colors"
    );
    assert!(
        saved.has_decoration("+"),
        "completed async explorer map must populate '+' target decoration on MapItemSavedData"
    );

    // The stack inside the chest must also have been patched with MAP_DECORATIONS for persistence.
    let be_patched = srv
        .server
        .overworld()
        .world
        .block_entity(chest_pos)
        .expect("chest block entity");
    let patched_slots = items_nbt::items_from_be(be_patched, 27);
    let patched_stack = patched_slots
        .iter()
        .find(|s| !s.is_empty() && s.item.name() == "minecraft:buried_treasure_map")
        .expect("buried_treasure_map still in chest")
        .clone();
    assert!(
        matches!(
            patched_stack.patch.get(mc_data::components::MAP_DECORATIONS),
            Some(DataComponent::MapDecorations(list)) if list.iter().any(|(k, _)| k == "+")
        ),
        "chest map stack must be patched with '+' MAP_DECORATIONS for persistence"
    );

    // Handing the map to the player must deliver both RED_X decoration and color patch.
    let flat = srv.player(N).inventory.selected_flat();
    srv.player_mut(N).inventory.slots[flat] = Slot(Some(patched_stack));
    c.barrier(&mut srv);
    srv.tick_n(4);
    c.barrier(&mut srv);

    let packets: Vec<MapItemData> =
        c.all::<MapItemData>().into_iter().filter(|p| p.map_id == map_id).collect();
    assert!(!packets.is_empty(), "holder must receive MapItemData for async buried_treasure_map");
    let red_x_id = decoration::registry_id(&decoration::RED_X);
    assert!(
        packets
            .iter()
            .filter_map(|p| p.decorations.as_ref())
            .flatten()
            .any(|d| d.type_id == red_x_id),
        "RED_X decoration must reach the client"
    );
    assert!(
        packets.iter().any(|p| p.color_patch.is_some()),
        "water-outline colour patch must reach the client"
    );
}
