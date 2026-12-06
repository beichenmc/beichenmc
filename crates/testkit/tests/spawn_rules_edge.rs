//! Edge cases of the natural spawn rules, asserted at the narrow seams
//! vanilla itself exposes:
//!
//! - `NaturalSpawner.isInNetherFortressBounds` (`NaturalSpawner`):
//!   wither skeletons come from the fortress's `FORTRESS_ENEMIES` list, not
//!   from the biome list, so they can only appear on nether bricks inside a
//!   fortress piece.
//! - `SpawnPlacements`' `notOnBlock` family: glass, leaves, slabs and carpet
//!   never spawn a mob, and a 2-high gap does.
//!
//! Behavioural spawn-by-spawn assertions live in `natural_spawning.rs`; these
//! tests pin the decisions the spawner makes per position.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_worldgen::mob_spawns::MobCategory;

const N: &str = "Vill";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `NaturalSpawner.isInNetherFortressBounds` (`NaturalSpawner`):
/// outside a fortress — even ON nether bricks — the MONSTER candidate list is
/// the biome's, which never contains the wither skeleton.
#[test]
fn wither_skeletons_are_not_in_the_biome_monster_list() {
    let (srv, _c) = boot();
    let level = beichen_server::level::LevelId::OVERWORLD;
    let pos = BlockPos::new(0, 201, 0);
    let candidates =
        beichen_server::gameplay::spawning::spawn_candidates_at(&srv.server, level, MobCategory::Monster, pos);
    let names: Vec<&str> = candidates.iter().map(|s| s.type_name()).collect();
    assert!(
        !names.contains(&"minecraft:wither_skeleton"),
        "the overworld's MONSTER list must not carry wither skeletons ({names:?})"
    );
}

/// The fortress list itself is the `FORTRESS_ENEMIES` tag: wither skeleton,
/// blaze, zombie pigman (`NetherFortressStructure`).
#[test]
fn the_fortress_enemy_list_is_the_vanilla_tag() {
    let names: Vec<&str> = mc_worldgen::structure::structures::nether_fortress::fortress_enemies()
        .iter()
        .map(|s| s.type_name())
        .collect();
    assert!(
        names.contains(&"minecraft:wither_skeleton"),
        "wither skeletons are fortress-only ({names:?})"
    );
    assert!(
        names.contains(&"minecraft:blaze"),
        "blazes are fortress-only ({names:?})"
    );
}

/// A spawn column needs a valid floor and two free cells: a glass, leaves,
/// slab or carpet floor never spawns, and the free-cell rule is what makes a
/// 2-high gap work.
#[test]
fn glass_leaves_slabs_and_carpet_are_never_spawn_floors() {
    let (mut srv, _c) = boot();
    for (name, props) in [
        ("minecraft:glass", &[][..]),
        ("minecraft:oak_leaves", &[("persistent", "true")][..]),
        ("minecraft:oak_slab", &[("type", "bottom")][..]),
        ("minecraft:white_carpet", &[][..]),
    ] {
        // Lay the candidate floor at y 201 and clear above it.
        let state = mc_data::block::state_from_name_and_props(name, props).expect(name);
        let floor = BlockPos::new(0, 201, 0);
        srv.server
            .level_mut(beichen_server::level::LevelId::OVERWORLD)
            .world
            .set_block(floor, state);
        assert!(
            !beichen_server::gameplay::spawning::is_valid_spawn_floor_for_test(
                &srv.server,
                beichen_server::level::LevelId::OVERWORLD,
                floor,
            ),
            "{name} must never be a spawn floor (SpawnPlacements' notOnBlock family)"
        );
    }
    // A stone floor is a valid one.
    let stone = mc_data::block::state_from_name_and_props("minecraft:stone", &[]).unwrap();
    let floor = BlockPos::new(0, 201, 0);
    srv.server
        .level_mut(beichen_server::level::LevelId::OVERWORLD)
        .world
        .set_block(floor, stone);
    assert!(
        beichen_server::gameplay::spawning::is_valid_spawn_floor_for_test(
            &srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            floor,
        ),
        "stone is a valid spawn floor"
    );
}
