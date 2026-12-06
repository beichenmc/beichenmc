//! `SnowLayerBlock.randomTick` (`SnowLayerBlock`): snow melts
//! when block light is above 11. The layers are dropped (`dropResources`),
//! the cell is removed (`removeBlock(pos, false)`), and a `BLOCK_DESTROY`
//! game event carries the snow state (`SnowLayerBlock`). Sky light
//! alone never melts it.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "SnowBot";

/// Snow next to a glowstone: block light 14 at the snow (`> 11`).
const LIT: BlockPos = BlockPos::new(2, 201, 0);
/// Snow under open sky, 9 blocks from the lamp: block light 6, sky 15.
const DARK: BlockPos = BlockPos::new(12, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

#[test]
fn snow_melts_on_block_light_only() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 201 0 minecraft:glowstone");
    srv.cmd("setblock 2 201 0 minecraft:snow[layers=3]");
    srv.cmd("setblock 12 201 0 minecraft:snow[layers=3]");
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // Block light 14 > 11: one random tick removes the layers.
    random_tick(&mut srv, LIT);
    assert_eq!(name_at(&srv, LIT), "minecraft:air", "lit snow melts on its random tick");

    // Sky light 15 does not count: 200 random ticks leave the snow alone.
    for _ in 0..200 {
        random_tick(&mut srv, DARK);
    }
    assert_eq!(name_at(&srv, DARK), "minecraft:snow", "sky-lit snow never melts (LightLayer.BLOCK)");
}
