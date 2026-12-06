//! `BannerBlock.canSurvive` (BannerBlock) is `level.getBlockState(pos.below()).isSolid()`, and `BannerBlock.updateShape`
//! (BannerBlock) pops the banner to air when the neighbour below is a DOWN update and the banner can no longer
//! survive. A standing banner on a solid block stands; losing that block pops it.

use beichen_testkit::TestServer;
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
fn standing_banner_pops_when_the_block_below_is_removed() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    let support = BlockPos::new(0, 201, 0);
    let banner = BlockPos::new(0, 202, 0);

    assert!(srv.server.overworld_mut().world.set_block(support, state("minecraft:stone")));
    assert!(srv.server.overworld_mut().world.set_block(banner, state("minecraft:lime_banner")));
    assert_eq!(name_of(&srv, banner), "minecraft:lime_banner", "the standing banner is placed");

    // A physics write removes the support, which sends the banner its DOWN shape update.
    srv.server.set_block(lvl, support, BlockState::AIR, flags::UPDATE_ALL);
    srv.tick_n(2);
    assert_eq!(
        name_of(&srv, banner),
        "minecraft:air",
        "the standing banner pops once the block below is not solid (BannerBlock)"
    );
}
