//! `VineBlock.getUpdatedState` (VineBlock): a vine's UP face holds while `isAcceptableNeighbour(above, DOWN)`,
//! which is `MultifaceBlock.canAttachTo` (MultifaceBlock): the neighbour must be full on that face in its
//! block-support shape or its collision shape. The chorus flower overrides only `getBlockSupportShape`
//! (ChorusFlowerBlock), a 14-wide column, so its collision shape is the default full block and its top face holds
//! the vine. A horizontal neighbour update reruns the vine's updated state and must keep it.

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
fn vine_under_a_chorus_flower_keeps_its_up_face_on_a_side_update() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    let vine = BlockPos::new(0, 201, 0);
    let flower = BlockPos::new(0, 202, 0);
    let side = BlockPos::new(1, 201, 0);

    assert!(srv.server.overworld_mut().world.set_block(flower, set(state("minecraft:chorus_flower"), "age", "4")));
    assert!(srv.server.overworld_mut().world.set_block(vine, set(state("minecraft:vine"), "up", "true")));
    assert_eq!(name_of(&srv, vine), "minecraft:vine", "the vine is placed");

    // A physics write beside the vine sends it a horizontal shape update.
    srv.server.set_block(lvl, side, state("minecraft:stone"), flags::UPDATE_ALL);
    srv.tick_n(2);
    assert_eq!(
        name_of(&srv, vine),
        "minecraft:vine",
        "the chorus flower's collision shape is full, so the vine's UP face holds (MultifaceBlock)"
    );
}
