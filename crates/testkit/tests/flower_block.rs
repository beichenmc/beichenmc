//! `FlowerBlock` (`FlowerBlock`) — the
//! six remaining simple flowers (blue orchid, golden dandelion, the four
//! tulips):
//! - `VegetationBlock.canSurvive/updateShape`
//!   (`VegetationBlock`): `supports_vegetation` below, air
//!   as soon as the support leaves.
//! - `SuspiciousEffectHolder.getSuspiciousEffects`
//!   (`FlowerBlock`; `SuspiciousEffectHolder`): the
//!   stew entries built at registration (`makeEffectList` —
//!   `Mth.floor(seconds * 20)`), consumed by the generated
//!   `suspicious_stew_from_<holder>` recipes
//!   (`beichen_menu::recipes::suspicious_effects`).

use beichen_menu::recipes::suspicious_effects;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const FLOWERS: [&str; 6] = [
    "minecraft:blue_orchid",
    "minecraft:golden_dandelion",
    "minecraft:orange_tulip",
    "minecraft:pink_tulip",
    "minecraft:red_tulip",
    "minecraft:white_tulip",
];

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, "FlowerBot");
    srv.tp("FlowerBot", 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

#[test]
fn the_flowers_survive_on_vegetation_soil_and_pop_off_it() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    for (i, flower) in FLOWERS.iter().enumerate() {
        let x = 2 + i as i32;
        let floor = BlockPos::new(x, 200, 0);
        let cell = BlockPos::new(x, 201, 0);
        // Grass holds (`supports_vegetation`).
        srv.server.overworld_mut().world.set_block(floor, named("minecraft:grass_block"));
        srv.server.overworld_mut().world.set_block(cell, named(flower));
        let cell_state = srv.server.overworld().world.block_state(cell);
        {
            let ctx = srv.server.level_ctx(level);
            assert!(beichen_world::blocks::can_survive_state(&ctx, cell_state, cell), "{flower} survives on grass");
            let out = beichen_world::blocks::update_shape(&mut srv.server.level_ctx(level), cell, cell_state, 0, floor, named("minecraft:grass_block"));
            assert_eq!(out.block().name(), *flower, "{flower} stays while supported");
        }
        // Stone does not hold (`VegetationBlock.canSurvive`).
        srv.server.overworld_mut().world.set_block(floor, named("minecraft:stone"));
        let cell_state = srv.server.overworld().world.block_state(cell);
        let floor_state = srv.server.overworld().world.block_state(floor);
        {
            let ctx = srv.server.level_ctx(level);
            assert!(!beichen_world::blocks::can_survive_state(&ctx, cell_state, cell), "{flower} leaves stone");
            let out = beichen_world::blocks::update_shape(&mut srv.server.level_ctx(level), cell, cell_state, 0, floor, floor_state);
            assert_eq!(out.block().name(), "minecraft:air", "{flower} pops off stone");
        }
    }
}

#[test]
fn the_stew_effects_match_the_vanilla_registrations() {
    // `FlowerBlock` + the registration rows
    // (`Blocks` — SATURATION 0.35F = 7 ticks;
    //  — the tulips WEAKNESS 7.0F = 140 ticks). The embedded
    // recipe table is vanilla's own `suspicious_stew_from_<holder>` output.
    for flower in ["minecraft:blue_orchid", "minecraft:golden_dandelion"] {
        assert_eq!(
            suspicious_effects(flower),
            Some(&[("minecraft:saturation".to_string(), 7)][..]),
            "{flower} stews into Saturation (7 ticks)"
        );
    }
    for flower in [
        "minecraft:orange_tulip",
        "minecraft:pink_tulip",
        "minecraft:red_tulip",
        "minecraft:white_tulip",
    ] {
        assert_eq!(
            suspicious_effects(flower),
            Some(&[("minecraft:weakness".to_string(), 140)][..]),
            "{flower} stews into Weakness (140 ticks)"
        );
    }
}
