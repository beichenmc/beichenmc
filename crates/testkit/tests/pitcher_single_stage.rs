//! `PitcherCropBlock.updateShape` (PitcherCropBlock): a single stage (age below the double threshold, `isDouble`
//! at PitcherCropBlock) pops only when `canSurvive` fails. The block above a single lower half is not part of
//! its survival, so a stone placed there leaves the single pitcher standing. Only double stages follow
//! `DoublePlantBlock.updateShape` (DoublePlantBlock), whose pair check pops a half whose pair is gone.

use beichen_testkit::TestServer;
use beichen_world::blocks::set;
use beichen_world::update::flags;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

fn state(name: &str) -> BlockState {
    Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or_else(|| panic!("block {name}"))
}

fn name_of(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

#[test]
fn single_pitcher_stage_survives_a_block_placed_above_it() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    let soil = BlockPos::new(0, 200, 0);
    let pitcher = BlockPos::new(0, 201, 0);
    let above = BlockPos::new(0, 202, 0);

    // Farmland is in `supports_crops`, so the lower half can stand on it.
    assert!(srv.server.overworld_mut().world.set_block(soil, state("minecraft:farmland")));
    let single = set(set(state("minecraft:pitcher_crop"), "age", "0"), "half", "lower");
    assert!(srv.server.overworld_mut().world.set_block(pitcher, single));
    assert_eq!(name_of(&srv, pitcher), "minecraft:pitcher_crop", "the single pitcher is placed");

    // A physics write places stone above the pitcher: a neighbour update in the UP direction.
    srv.server.set_block(lvl, above, state("minecraft:stone"), flags::UPDATE_ALL);
    srv.tick_n(2);
    assert_eq!(
        name_of(&srv, pitcher),
        "minecraft:pitcher_crop",
        "a single pitcher stage stays while canSurvive holds (PitcherCropBlock)"
    );
}
