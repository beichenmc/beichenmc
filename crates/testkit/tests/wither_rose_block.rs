//! `WitherRoseBlock`
//! (`WitherRoseBlock`) over
//! `FlowerBlock`:
//! - `mayPlaceOn` (`WitherRoseBlock`): the
//!   `supports_wither_rose` soil tag (the vegetation soil plus netherrack,
//!   soul sand, soul soil); `VegetationBlock.updateShape`
//!   (`VegetationBlock`) pops it once the soil leaves.
//! - `entityInside`: outside PEACEFUL a living entity that is
//!   not invulnerable to the `wither` source gains
//!   `getBeeInteractionEffect` ( — the `WITHER` effect for 40
//!   ticks).

use beichen_server::gameplay::health::effect_id;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "RoseBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn rose_at(srv: &TestServer) -> bool {
    srv.player(N).effects.contains_key(&effect_id("minecraft:wither"))
}

#[test]
fn the_rose_survives_on_its_soil_tag_and_pops_off_it() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    for (i, soil) in ["minecraft:grass_block", "minecraft:netherrack", "minecraft:soul_sand", "minecraft:soul_soil"].iter().enumerate() {
        let x = 2 + i as i32;
        let floor = BlockPos::new(x, 200, 0);
        let cell = BlockPos::new(x, 201, 0);
        set(&mut srv, floor, named(soil));
        set(&mut srv, cell, named("minecraft:wither_rose"));
        let cell_state = srv.server.overworld().world.block_state(cell);
        {
            let ctx = srv.server.level_ctx(level);
            assert!(beichen_world::blocks::can_survive_state(&ctx, cell_state, cell), "the rose survives on {soil}");
        }
    }
    // Stone does not hold (`supports_wither_rose` excludes it).
    let floor = BlockPos::new(8, 200, 0);
    let cell = BlockPos::new(8, 201, 0);
    set(&mut srv, floor, named("minecraft:stone"));
    set(&mut srv, cell, named("minecraft:wither_rose"));
    let cell_state = srv.server.overworld().world.block_state(cell);
    let floor_state = srv.server.overworld().world.block_state(floor);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(!beichen_world::blocks::can_survive_state(&ctx, cell_state, cell), "no rose on stone");
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            cell,
            cell_state,
            0,
            floor,
            floor_state,
        );
        assert_eq!(out.block().name(), "minecraft:air", "the rose pops off stone");
    }
}

#[test]
fn standing_in_the_rose_withers_the_living_outside_peaceful() {
    let (mut srv, mut c) = boot();
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:grass_block"));
    set(&mut srv, BlockPos::new(2, 201, 0), named("minecraft:wither_rose"));
    srv.set_food(N, 6, 0.0);

    // Inside: the `WITHER` effect.
    srv.tp(N, 2.5, 201.2, 0.5);
    c.sync(&mut srv, 2);
    srv.tick_n(1);
    assert!(rose_at(&srv), "the rose withers the living inside");

    // A creative player is invulnerable to the `wither` source — exempt.
    srv.cmd(&format!("gamemode creative {N}"));
    srv.player_mut(N).effects.clear();
    srv.tick_n(1);
    assert!(!rose_at(&srv), "a creative player is immune");

    // PEACEFUL exempts everyone.
    srv.cmd(&format!("gamemode survival {N}"));
    srv.server.core.config.difficulty = "peaceful".to_string();
    srv.player_mut(N).effects.clear();
    srv.tick_n(1);
    assert!(!rose_at(&srv), "peaceful never withers");
    srv.server.core.config.difficulty = "normal".to_string();

    // Outside the rose nothing happens.
    srv.tp(N, 10.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.player_mut(N).effects.clear();
    srv.tick_n(2);
    assert!(!rose_at(&srv), "away from the rose nothing happens");
}
