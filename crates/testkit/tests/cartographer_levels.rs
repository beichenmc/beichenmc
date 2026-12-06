//! Cartographer explorer-map offers by level, through the real villager path: a summoned
//! cartographer at level N draws `cartographer/level_N` (`Villager.updateTrades`,
//! `Villager`; `merchant::ensure_offers`), and each explorer trade runs
//! `ExplorationMapFunction` from the villager (`merchant::draw_trade_sets`).
//!
//! Trade data (26.2, `VillagerTrades`): level 2 offers the basic explorer maps
//! (`registerBasicExplorerMapTrades`, : taiga/snowy/savanna/plains/desert village,
//! swamp hut, jungle temple). The ocean monument and trial chamber maps are level 3
//! (`CARTOGRAPHER_3_EMERALD_AND_COMPASS_OCEAN_EXPLORER_MAP`, `..._TRIAL_CHAMBER_MAP`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::maps::{self, decoration};
use beichen_server::gameplay::merchant;
use beichen_server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::{DataComponent, ItemStack};

const N: &str = "CartB";

/// The `type_id`s of an explorer offer's `map_decorations` target entry.
fn target_decoration_ids(stack: &ItemStack) -> Vec<i32> {
    match stack.patch.get_named("map_decorations") {
        Some(DataComponent::MapDecorations(list)) => list.iter().map(|(_, e)| e.type_id).collect(),
        _ => Vec::new(),
    }
}

/// The newest villager (the one just summoned).
fn newest_villager(server: &Server) -> i32 {
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .max()
        .expect("a villager is live")
}

/// Summons a cartographer of `level` beside the player and fills its offers.
fn cartographer_offers(srv: &mut TestServer, c: &mut FakeClient, level: i32) -> Vec<ItemStack> {
    let out = srv.cmd(&format!(
        "summon minecraft:villager 0 201 2 {{VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:cartographer\",level:{level}}}}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(2);
    c.sync(srv, 2);
    let vid = newest_villager(&srv.server);
    merchant::ensure_offers(&mut srv.server, vid);
    let e = srv.server.entity_of(vid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { offers, level: got, .. } = &mob.variant else { panic!("not a villager") };
    assert_eq!(*got, level, "the summoned cartographer is level {level}");
    offers.iter().map(|o| o.result.clone()).collect()
}

/// The explorer-map offer results (filled maps carrying a target decoration).
fn explorer_results(results: &[ItemStack]) -> Vec<&ItemStack> {
    results
        .iter()
        .filter(|s| s.item.name() == "minecraft:filled_map" && !target_decoration_ids(s).is_empty())
        .collect()
}

fn boot() -> (TestServer, FakeClient) {
    // `vanilla-generate` (seed 20260930, `source = "generate"`): the explorer maps need the
    // generator's structure starts (`TraderExplorer::explorer_map` returns None without one).
    let mut srv = TestServer::with_profile("vanilla-generate").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// Every level-2 search is cold: the village and temple candidates from spawn are full jigsaw
/// layouts (`JigsawStructure.findGenerationPoint` → `JigsawPlacement.addPieces`, vanilla's
/// `canCreateStructure`), which takes minutes in a debug build. The assertion is release-only and
/// runs with `--release --ignored`.
#[ignore = "worldgen-heavy: cold village and temple searches; run with --release --ignored"]
#[test]
fn level_two_cartographer_offers_the_village_and_hut_explorer_maps() {
    let (mut srv, mut c) = boot();
    let level_two = [
        decoration::TAIGA_VILLAGE.name,
        decoration::SWAMP_HUT.name,
        decoration::SNOWY_VILLAGE.name,
        decoration::SAVANNA_VILLAGE.name,
        decoration::PLAINS_VILLAGE.name,
        decoration::JUNGLE_TEMPLE.name,
        decoration::DESERT_VILLAGE.name,
    ]
    .map(|name| decoration::registry_id(decoration::by_name(name).expect("built-in decoration")));

    let mut seen = Vec::new();
    for _ in 0..8 {
        let results = cartographer_offers(&mut srv, &mut c, 2);
        for stack in explorer_results(&results) {
            for id in target_decoration_ids(stack) {
                seen.push(id);
                assert!(level_two.contains(&id), "level-2 explorer decoration {id} is a level-2 trade's");
            }
            // The offer's map is a real datum at the overworld (`ExplorationMapFunction` → `MapItem.create`).
            let map_id = match stack.patch.get_named("map_id") {
                Some(DataComponent::MapId(id)) => *id,
                _ => panic!("explorer map without map_id"),
            };
            assert!(maps::data(&mut srv.server, map_id).is_some(), "the offered map has saved data");
        }
    }
    assert!(!seen.is_empty(), "8 level-2 cartographers offer at least one explorer map");
}

/// Cold ocean-monument and trial-chamber searches from spawn: release-only, as the level-2 test.
#[ignore = "worldgen-heavy: cold ocean and trial searches; run with --release --ignored"]
#[test]
fn level_three_cartographer_offers_the_ocean_or_trial_explorer_map() {
    let (mut srv, mut c) = boot();
    let ocean = decoration::registry_id(decoration::by_name(decoration::OCEAN_MONUMENT.name).expect("ocean monument"));
    let trial = decoration::registry_id(decoration::by_name(decoration::TRIAL_CHAMBERS.name).expect("trial chambers"));

    let mut found = Vec::new();
    for _ in 0..12 {
        let results = cartographer_offers(&mut srv, &mut c, 3);
        for stack in explorer_results(&results) {
            found.extend(target_decoration_ids(stack));
        }
    }
    assert!(
        found.iter().any(|id| *id == ocean || *id == trial),
        "level-3 cartographers offer the ocean monument or trial chamber map, got decorations {found:?}"
    );
}
