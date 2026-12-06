//! `WeatheringCopperDoorBlock.randomTick` (`WeatheringCopperDoorBlock`): only the LOWER half runs
//! `changeOverTime`. The upper half returns before the once-a-day roll, so it draws nothing from the level RNG.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "CopperDoorBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let level = srv.server.overworld().id;
    let state = srv.server.overworld().world.block_state(pos);
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

#[test]
fn the_upper_half_draws_nothing_from_the_level_rng() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:copper_door[facing=north,half=upper,hinge=left,open=false,powered=false]");
    srv.server.overworld_mut().world_ticks.random = mc_random::LegacyRandomSource::new(7);
    let mut expected = mc_random::LegacyRandomSource::new(7);

    random_tick(&mut srv, pos);

    let name = srv.server.overworld().world.block_state(pos).block().name().to_string();
    assert_eq!(name, "minecraft:copper_door", "the upper half keeps its copper stage");
    let got = srv.server.overworld_mut().world_ticks.random.next_int_bound(1 << 20);
    assert_eq!(got, expected.next_int_bound(1 << 20), "no RNG draw before the lower-half check");
}
