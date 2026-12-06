//! `BaseCoralWallFanBlock.updateShape` (BaseCoralWallFanBlock): a dead coral wall fan is a `BaseCoralWallFanBlock`
//! too (`DeadCoralWallFanBlock` extends it), so losing its support on the FACING side pops it to air. Its survival check is
//! `BaseCoralWallFanBlock.canSurvive` (BaseCoralWallFanBlock): the cell opposite FACING must be sturdy on the
//! FACING face. Only the live `CoralWallFanBlock` re-arms the die tick (CoralWallFanBlock).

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
fn dead_coral_wall_fan_pops_when_its_facing_support_is_removed() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    // A north-facing fan has its support on the south side: `pos.relative(facing.getOpposite())`.
    let fan = BlockPos::new(0, 201, -1);
    let support = BlockPos::new(0, 201, 0);

    assert!(srv.server.overworld_mut().world.set_block(support, state("minecraft:stone")));
    let dead_fan = set(set(state("minecraft:dead_tube_coral_wall_fan"), "facing", "north"), "waterlogged", "false");
    assert!(srv.server.overworld_mut().world.set_block(fan, dead_fan));
    assert_eq!(name_of(&srv, fan), "minecraft:dead_tube_coral_wall_fan", "the dead fan is placed");

    // A physics write removes the support, which sends the fan its south-side shape update.
    srv.server.set_block(lvl, support, BlockState::AIR, flags::UPDATE_ALL);
    srv.tick_n(2);
    assert_eq!(
        name_of(&srv, fan),
        "minecraft:air",
        "a dead coral wall fan pops to air once its FACING support is gone (BaseCoralWallFanBlock)"
    );
}
