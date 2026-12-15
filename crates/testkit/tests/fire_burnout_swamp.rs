//! A fire burns its neighbours out faster where `INCREASED_FIRE_BURNOUT` holds
//! (`FireBlock`): the swamp and the jungle set it, so each of the fire's six
//! neighbour chances drops by 50. The attribute is read at the fire's position from the live
//! world's biome, so a `fillbiome` changes it.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::fire;
use mc_data::math::BlockPos;

#[test]
fn a_fire_in_a_swamp_burns_its_neighbours_out_faster_than_on_the_plains() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _client = FakeClient::connect(&mut srv, "Fire");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.ensure_chunks(BlockPos::new(30, 200, 30), 2);
    // 26.4 stores biomes per block, not in quart cells. Paint the fire's own layer.
    srv.cmd("fillbiome -4 201 -4 4 201 4 minecraft:swamp");
    srv.cmd("fillbiome 26 201 26 34 201 34 minecraft:plains");

    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    let in_swamp = fire::increased_burnout_at(&ctx, BlockPos::new(0, 201, 0));
    let on_plains = fire::increased_burnout_at(&ctx, BlockPos::new(30, 201, 30));
    assert!(in_swamp, "the swamp sets INCREASED_FIRE_BURNOUT");
    assert!(!on_plains, "the plains do not set it");
    // east, west, below, above, north, south: the vanilla chances, minus 50 in the swamp.
    assert_eq!(fire::burnout_chances(in_swamp), [250, 250, 200, 200, 250, 250]);
    assert_eq!(fire::burnout_chances(on_plains), [300, 300, 250, 250, 300, 300]);
}
